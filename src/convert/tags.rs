use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Cursor, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::plan::video::ResultContainer;
use crate::scan::mp4::{self, Mp4Box};
use crate::scan::{Container, Language, Video};

/// The type and language of a value in a tag, which come before the value itself.
const BEFORE_VALUE: usize = 8;
/// The types of picture that `ffmpeg` can copy, which are JPEG, PNG, and BMP.
const COPIED_PICTURES: [u32; 3] = [13, 14, 27];
const COVER_ART: &[u8] = b"com.apple.quicktime.artwork";
/// Boxes of a movie's user data that hold nothing, or whose tags get to the result in other ways.
const LEFT_BEHIND_BY_MOVIES: [&[u8; 4]; 15] = [
    b"XMP_", b"chpl", b"free", b"meta", b"skip", b"\xA9ART", b"\xA9alb", b"\xA9day", b"\xA9enc",
    b"\xA9gen", b"\xA9grp", b"\xA9lyr", b"\xA9nam", b"\xA9too", b"\xA9wrt",
];
const LEFT_BEHIND_BY_TRACKS: [&[u8; 4]; 3] = [b"free", b"name", b"skip"];

/// The tags that `ffmpeg` writes to an MP4 itself, where players look for them.
const WRITTEN_BY_FFMPEG: [&str; 30] = [
    "album",
    "album_artist",
    "artist",
    "comment",
    "compatible_brands",
    "compilation",
    "composer",
    "copyright",
    "creation_time",
    "date",
    "description",
    "disc",
    "encoder",
    "episode_id",
    "episode_sort",
    "gapless_playback",
    "genre",
    "grouping",
    "hd_video",
    "keywords",
    "lyrics",
    "major_brand",
    "media_type",
    "minor_version",
    "network",
    "season_number",
    "show",
    "synopsis",
    "title",
    "track",
];
const UTF_8: u32 = 1;
/// A description of the file as XML, which Adobe's software writes.
const XMP: &str = "xmp";
/// Marks the box that holds XMP in an MP4.
const XMP_ID: [u8; 16] = [
    0xBE, 0x7A, 0xCF, 0xCB, 0x97, 0xA9, 0x42, 0xE8, 0x9C, 0x71, 0x99, 0x94, 0x91, 0xE3, 0xAF, 0xAC,
];

const SUBTITLES: [u8; 4] = *b"sbtl";

/// A tag's name, and its value as Apple's software stores it.
type AppleTag = (Vec<u8>, Vec<u8>);

/// Adds what `ffmpeg` can't write to an MP4 it made, such as where a phone was, the boxes that
/// cameras describe themselves in, and languages in full.
pub fn add_details(
    original: &Path,
    container: Container,
    result: &Path,
    video: &Video,
) -> io::Result<()> {
    let tags = &video.tags;
    let mut result = File::options().read(true).write(true).open(result)?;
    let length = result.seek(SeekFrom::End(0))?;
    let unexpected = |file| {
        let problem = format!("the {file} has an unusual layout");
        io::Error::new(ErrorKind::InvalidData, problem)
    };
    // Nothing else moves if the box that's growing is the last one.
    let movie = mp4::last_box(&mut result)?
        .filter(|last| last.kind == *b"moov" && last.end == length)
        .ok_or_else(|| unexpected("result"))?;

    let (mut grown, original_apple_tags) = match container {
        Container::Mp4 => {
            let mut original = BufReader::new(File::open(original)?);
            let original_movie = mp4::all_of(b"moov", mp4::boxes(&mut original)?)
                .next()
                .ok_or_else(|| unexpected("original"))?;
            keep_headers(&mut result, movie, &mut original, original_movie)?;
            let covers = read_covers(&mut result, movie)?;
            (
                with_details(
                    &mut result,
                    movie,
                    &mut original,
                    original_movie,
                    &mut video.languages(),
                )?,
                read_apple_tags(&mut original, original_movie, &covers)?,
            )
        }
        _ => (
            with_languages(&mut result, movie, &mut video.languages())?,
            Vec::new(),
        ),
    };
    let apple_tags = apple_tags(original_apple_tags, tags)?;
    if !apple_tags.is_empty() {
        grown.extend(meta_box(&apple_tags)?);
    }
    result.seek(SeekFrom::Start(movie.start))?;
    result.write_all(&mp4_box(*b"moov", &[&grown])?)?;
    if let Some(xmp) = tags.get(XMP) {
        result.write_all(&mp4_box(*b"uuid", &[&XMP_ID, xmp.as_bytes()])?)?;
    }
    Ok(())
}

/// Overwrites what `ffmpeg` changes in the headers of a result: dates that differ from the whole
/// video's or were left out because `ffprobe` misread them, and where subtitles go in the picture.
fn keep_headers(
    result: &mut File,
    movie: Mp4Box,
    original: &mut BufReader<File>,
    original_movie: Mp4Box,
) -> io::Result<()> {
    let mut pairs = matching_tracks(result, movie, original, original_movie)?;
    pairs.push(Pair {
        kind: None,
        original: original_movie,
        result: movie,
    });
    for pair in pairs {
        for path in [&[b"mvhd"][..], &[b"tkhd"], &[b"mdia", b"mdhd"]] {
            let headers = mp4::at_path(result, pair.result, path)?;
            let originals = mp4::at_path(original, pair.original, path)?;
            for (header, original_header) in headers.into_iter().zip(originals) {
                let mut contents = mp4::read_contents(result, header)?;
                let original_contents = mp4::read_contents(original, original_header)?;
                let dates = mp4::read_dates(&original_contents)?;
                if dates[0] != 0 {
                    mp4::write_dates(&mut contents, dates)?;
                }
                if pair.kind == Some(SUBTITLES) && header.kind == *b"tkhd" {
                    let place = mp4::find_place(&original_contents)?;
                    let result_place = mp4::find_place(&contents)?;
                    contents[result_place].copy_from_slice(&original_contents[place]);
                }
                result.seek(SeekFrom::Start(header.contents))?;
                result.write_all(&contents)?;
            }
        }
    }
    Ok(())
}

/// A movie or track of a result, and the one it was made from.
struct Pair {
    kind: Option<[u8; 4]>,
    original: Mp4Box,
    result: Mp4Box,
}

fn matching_tracks(
    result: &mut File,
    movie: Mp4Box,
    original: &mut BufReader<File>,
    original_movie: Mp4Box,
) -> io::Result<Vec<Pair>> {
    let mut originals = tracks(original, original_movie)?;
    let mut matching = Vec::new();
    for (kind, result) in tracks(result, movie)? {
        if let Some(number) = originals.iter().position(|(found, _)| *found == kind) {
            let (_, original) = originals.remove(number);
            matching.push(Pair {
                kind,
                original,
                result,
            });
        }
    }
    Ok(matching)
}

/// Reads what's in the box of a movie, with the language of each track in full.
fn with_languages<'a>(
    result: &mut File,
    parent: Mp4Box,
    languages: &mut impl Iterator<Item = &'a Language>,
) -> io::Result<Vec<u8>> {
    let mut contents = Vec::new();
    for child in mp4::boxes_in(result, parent)? {
        let child_contents = match &child.kind {
            b"mdia" | b"trak" => with_languages(result, child, languages)?,
            _ => mp4::read_contents(result, child)?,
        };
        contents.extend(mp4_box(child.kind, &[&child_contents])?);
    }
    if parent.kind == *b"mdia" {
        contents.extend(language_box(languages.next())?);
    }
    Ok(contents)
}

/// Writes a track's language in full, if it's known.
fn language_box(language: Option<&Language>) -> io::Result<Vec<u8>> {
    let in_full = language.and_then(|language| language.in_full.as_ref());
    in_full.map_or_else(
        || Ok(Vec::new()),
        |in_full| mp4_box(*b"elng", &[&[0; 4], in_full.as_bytes(), &[0]]),
    )
}

/// Reads what's in the box of a movie or track, with whatever only the original's has.
fn with_details<'a>(
    result: &mut File,
    parent: Mp4Box,
    original: &mut BufReader<File>,
    original_parent: Mp4Box,
    languages: &mut impl Iterator<Item = &'a Language>,
) -> io::Result<Vec<u8>> {
    let is_track = original_parent.kind == *b"trak";
    let left_behind = if is_track {
        &LEFT_BEHIND_BY_TRACKS[..]
    } else {
        &LEFT_BEHIND_BY_MOVIES
    };
    let originals = mp4::boxes_in(original, original_parent)?;
    let tracks = matching_tracks(result, parent, original, original_parent)?;
    let mut contents = Vec::new();
    let mut user_data = Vec::new();
    for child in mp4::boxes_in(result, parent)? {
        if child.kind == *b"udta" {
            user_data.extend(mp4::read_contents(result, child)?);
            continue;
        }
        let mut child_contents = match tracks.iter().find(|track| track.result == child) {
            Some(track) => with_details(result, child, original, track.original, languages)?,
            None => mp4::read_contents(result, child)?,
        };
        if child.kind == *b"mdia" {
            child_contents.extend(language_box(languages.next())?);
        }
        contents.extend(mp4_box(child.kind, &[&child_contents])?);
    }

    for child in originals {
        match &child.kind {
            b"udta" => {
                for detail in mp4::boxes_in(original, child)? {
                    if !left_behind.contains(&&detail.kind) {
                        user_data.extend(copy(original, detail)?);
                    }
                }
            }
            b"meta" if is_track => contents.extend(copy(original, child)?),
            b"uuid" => contents.extend(copy(original, child)?),
            _ => {}
        }
    }
    if !user_data.is_empty() {
        contents.extend(mp4_box(*b"udta", &[&user_data])?);
    }
    Ok(contents)
}

fn copy(file: &mut BufReader<File>, found: Mp4Box) -> io::Result<Vec<u8>> {
    mp4_box(found.kind, &[&mp4::read_contents(file, found)?])
}

/// Finds a movie's tracks and what each holds, as its handler. Both files have those of a kind in the
/// same order. Subtitles go by several handlers, and chapters can share one with them.
fn tracks(
    file: &mut (impl Read + Seek),
    movie: Mp4Box,
) -> io::Result<Vec<(Option<[u8; 4]>, Mp4Box)>> {
    let mut chapters = Vec::new();
    for list in mp4::at_path(file, movie, &[b"trak", b"tref", b"chap"])? {
        chapters.extend(mp4::read_contents(file, list)?);
    }
    let mut tracks = Vec::new();
    for track in mp4::at_path(file, movie, &[b"trak"])? {
        let id = mp4::track_id(file, track)?;
        let holds_chapters = id.is_some_and(|id| chapters.chunks(4).any(|chapter| chapter == id));
        let kind = match mp4::handler(file, track)? {
            _ if holds_chapters => Some(*b"chap"),
            Some([b's', b'u', b'b', b't'] | [b't', b'e', b'x', b't']) => Some(SUBTITLES),
            handler => handler,
        };
        tracks.push((kind, track));
    }
    Ok(tracks)
}

/// Gives every tag that Apple's software can read, or that `ffmpeg` doesn't write. They go in one box
/// laid out as Apple does it, because its software doesn't read the one `ffmpeg` makes.
fn apple_tags(
    mut found: Vec<AppleTag>,
    tags: &BTreeMap<String, String>,
) -> io::Result<Vec<AppleTag>> {
    let is_written_by_ffmpeg = |name: &str| {
        let is_written = |written: &&str| name.eq_ignore_ascii_case(written);
        WRITTEN_BY_FFMPEG.iter().any(is_written) || name == XMP
    };
    found.retain(|(name, _)| !str::from_utf8(name).is_ok_and(is_written_by_ffmpeg));
    let has = |name: &str| found.iter().any(|(found, _)| found == name.as_bytes());
    let mut others = Vec::new();
    for (name, value) in tags {
        let apple_name = apple_name(name);
        let has_apple_name =
            has(apple_name) || (apple_name != name && tags.contains_key(apple_name));
        if !is_written_by_ffmpeg(name) && !has_apple_name && !repeats_in_a_language(name, tags) {
            let data = mp4_box(*b"data", &[&UTF_8.to_be_bytes(), &[0; 4], value.as_bytes()])?;
            others.push((apple_name.as_bytes().to_owned(), data));
        }
    }
    found.extend(others);
    Ok(found)
}

/// Whether a result would lose cover art that `ffmpeg` can't copy, such as a HEIC. An MP4 still gets
/// any in Apple's tags.
pub fn would_lose_cover_art(
    original: &Path,
    container: Container,
    result_container: ResultContainer,
) -> io::Result<bool> {
    if container != Container::Mp4 {
        return Ok(false);
    }
    let mut original = BufReader::new(File::open(original)?);
    let movies = mp4::all_of(b"moov", mp4::boxes(&mut original)?);
    for movie in movies {
        let mut pictures = read_covers(&mut original, movie)?;
        if result_container == ResultContainer::Mkv {
            for (name, value) in read_apple_tags(&mut original, movie, &[])? {
                if name == COVER_ART {
                    let mut value = Cursor::new(value);
                    for data in mp4::boxes(&mut value)? {
                        pictures.push(mp4::read_contents(&mut value, data)?);
                    }
                }
            }
        }
        let is_lost = |picture: &Vec<u8>| picture.len() > BEFORE_VALUE && !is_copied(picture);
        if pictures.iter().any(is_lost) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_copied(value: &[u8]) -> bool {
    let mut kinds = COPIED_PICTURES.iter();
    kinds.any(|kind| value.starts_with(&kind.to_be_bytes()))
}

/// Reads the cover art outside Apple's tags, which is where `ffmpeg` writes it, each with its type.
fn read_covers(file: &mut (impl Read + Seek), movie: Mp4Box) -> io::Result<Vec<Vec<u8>>> {
    let mut covers = Vec::new();
    for meta in find_tags(file, movie)? {
        for list in mp4::all_of(b"ilst", mp4::boxes_in_meta(file, meta)?) {
            for cover in mp4::at_path(file, list, &[b"covr", b"data"])? {
                covers.push(mp4::read_contents(file, cover)?);
            }
        }
    }
    Ok(covers)
}

fn find_tags(file: &mut (impl Read + Seek), movie: Mp4Box) -> io::Result<Vec<Mp4Box>> {
    let mut metas = mp4::at_path(file, movie, &[b"meta"])?;
    metas.extend(mp4::at_path(file, movie, &[b"udta", b"meta"])?);
    Ok(metas)
}

/// Reads the pictures in a tag that aren't among a result's covers. `ffmpeg` corrects a wrong type.
fn read_other_pictures(
    file: &mut BufReader<File>,
    tag: Mp4Box,
    covers: &[Vec<u8>],
) -> io::Result<Vec<u8>> {
    let mut others = Vec::new();
    for data in mp4::boxes_in(file, tag)? {
        let value = mp4::read_contents(file, data)?;
        let is_same = |cover: &Vec<u8>| cover.get(BEFORE_VALUE..) == value.get(BEFORE_VALUE..);
        if !is_copied(&value) || !covers.iter().any(is_same) {
            others.extend(mp4_box(data.kind, &[&value])?);
        }
    }
    Ok(others)
}

/// Reads the tags already laid out as Apple does it, whose values can be numbers. Leaves out cover
/// art that the result has.
fn read_apple_tags(
    file: &mut BufReader<File>,
    movie: Mp4Box,
    covers: &[Vec<u8>],
) -> io::Result<Vec<AppleTag>> {
    let mut tags: Vec<AppleTag> = Vec::new();
    for meta in find_tags(file, movie)? {
        let earlier = tags.len();
        let children = mp4::boxes_in_meta(file, meta)?;
        let mut names = Vec::new();
        for keys in mp4::all_of(b"keys", children.clone()) {
            for key in mp4::boxes_in(file, mp4::after(keys, mp4::BEFORE_LIST))? {
                names.push(mp4::read_contents(file, key)?);
            }
        }
        for list in mp4::all_of(b"ilst", children) {
            for value in mp4::boxes_in(file, list)? {
                let number = u32::from_be_bytes(value.kind) as usize;
                let Some(name) = number.checked_sub(1).and_then(|index| names.get(index)) else {
                    continue;
                };
                if name == COVER_ART {
                    let others = read_other_pictures(file, value, covers)?;
                    if !others.is_empty() {
                        tags.push((name.clone(), others));
                    }
                    continue;
                }
                // One box can give a tag in several languages, but two boxes only repeat it.
                if tags[..earlier].iter().all(|(found, _)| found != name) {
                    tags.push((name.clone(), mp4::read_contents(file, value)?));
                }
            }
        }
    }
    Ok(tags)
}

/// Whether a tag such as `make-eng` says the same as `make`.
fn repeats_in_a_language(name: &str, tags: &BTreeMap<String, String>) -> bool {
    name.rsplit_once('-')
        .is_some_and(|(plain, _)| tags.get(plain).is_some_and(|value| *value == tags[name]))
}

/// The name Apple's software knows a tag by, for those that older cameras and Android phones write
/// under others.
fn apple_name(name: &str) -> &str {
    match name.to_ascii_lowercase().as_str() {
        "location" => "com.apple.quicktime.location.ISO6709",
        "make" => "com.apple.quicktime.make",
        "model" => "com.apple.quicktime.model",
        _ => name,
    }
}

fn meta_box(tags: &[AppleTag]) -> io::Result<Vec<u8>> {
    let mut names = Vec::new();
    let mut values = Vec::new();
    for (number, (name, value)) in (1_u32..).zip(tags) {
        names.extend(mp4_box(*b"mdta", &[name])?);
        values.extend(mp4_box(number.to_be_bytes(), &[value])?);
    }
    let count = u32::try_from(tags.len()).map_err(io::Error::other)?;
    mp4_box(
        *b"meta",
        &[
            &mp4_box(*b"hdlr", &[&[0; 8], b"mdta", &[0; 13]])?,
            &mp4_box(*b"keys", &[&[0; 4], &count.to_be_bytes(), &names])?,
            &mp4_box(*b"ilst", &[&values])?,
        ],
    )
}

fn mp4_box(kind: [u8; 4], contents: &[&[u8]]) -> io::Result<Vec<u8>> {
    let contents = contents.concat();
    let size = u32::try_from(contents.len() + 8).map_err(io::Error::other)?;
    Ok([&size.to_be_bytes(), &kind, &contents[..]].concat())
}
