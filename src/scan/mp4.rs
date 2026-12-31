use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::ops::Range;

use super::container::identify;
use super::{Description, EditTimes, Video};

const HEADER_LENGTH: u64 = 8;
/// The most that a file can take to describe its tracks. A whole day of video needs less.
pub const LARGEST_MOVIE: u64 = 1 << 28;
/// More than any real file has in one place, and few enough to keep in memory.
const MOST_BOXES: usize = 1 << 20;
/// The length of a version, and of how many boxes follow it.
pub const BEFORE_LIST: u64 = 8;
/// How much of a picture or sound format comes before the boxes in it.
const BEFORE_BOXES_OF_PICTURE: u64 = 78;
const BEFORE_BOXES_OF_SOUND: u64 = 28;
/// The length of a header's version and flags.
const BEFORE_DATES: usize = 4;
const PICTURE: [u8; 4] = *b"vide";
pub const SOUND: [u8; 4] = *b"soun";

/// What the first box can be in a MOV file from before there were brands.
const UNBRANDED_BOXES: [&[u8]; 6] = [b"free", b"mdat", b"moov", b"pnot", b"skip", b"wide"];

/// What else a whole MP4 or MOV can be made of.
const OTHER_BOXES: [&[u8]; 17] = [
    b"PICT", b"emsg", b"etyp", b"ftyp", b"imda", b"meco", b"meta", b"mfra", b"moof", b"otyp",
    b"pdin", b"prft", b"sidx", b"ssix", b"styp", b"udta", b"uuid",
];

/// The brands of MP4 and MOV video. Photos, music, and raw photos have others.
const VIDEO_BRANDS: [&[u8]; 24] = [
    b"CAEP", b"M4V ", b"M4VH", b"M4VP", b"MSNV", b"XAVC", b"av01", b"avc1", b"caqv", b"cmfc",
    b"dash", b"dby1", b"f4v ", b"hev1", b"hvc1", b"mmp4", b"mp41", b"mp42", b"mp71", b"msdh",
    b"niko", b"pana", b"piff", b"qt  ",
];
/// What the brands of MP4 and 3GP start with when they have a version number.
const VERSIONED_VIDEO_BRANDS: [&[u8]; 2] = [b"3g", b"iso"];

/// One of the boxes that an MP4 file is made of, which can hold others.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Mp4Box {
    pub contents: u64,
    /// Past the end of the file if the file was cut short.
    pub end: u64,
    pub kind: [u8; 4],
    pub start: u64,
}

pub fn is_video(signature: &[u8]) -> bool {
    let (Some(kind), brand) = (signature.get(4..8), signature.get(8..12)) else {
        return false;
    };
    if kind != b"ftyp" {
        return UNBRANDED_BOXES.contains(&kind);
    }
    brand.is_some_and(|brand| {
        VIDEO_BRANDS.contains(&brand)
            || VERSIONED_VIDEO_BRANDS
                .iter()
                .any(|start| brand.starts_with(start))
    })
}

/// Whether a file is what `ffmpeg` writes as an MP4, with a picture in it. MOV and 3GP have other
/// brands.
pub fn is_from_ffmpeg(file: &mut (impl Read + Seek)) -> io::Result<bool> {
    let [_, _, _, _, kind @ ..] = read_array::<12>(file)?;
    if !kind.starts_with(b"ftypiso") {
        return Ok(false);
    }
    for movie in all_of(b"moov", boxes(file)?) {
        for track in at_path(file, movie, &[b"trak"])? {
            if handler(file, track)? == Some(PICTURE) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether the last of the picture and sound is missing.
pub fn is_cut_short(file: &mut (impl Read + Seek)) -> io::Result<bool> {
    let length = file.seek(SeekFrom::End(0))?;
    let last = last_box(file)?;
    Ok(last.is_some_and(|last| last.kind == *b"mdat" && last.end > length))
}

pub fn describe_video(video: &mut Video, file: &mut (impl Read + Seek)) -> io::Result<()> {
    video.description = read_description(file)?;
    if video.description == Description::Damaged {
        return Ok(());
    }
    let languages = read_languages(file)?;
    let audio_tracks = video.audio_tracks.iter_mut();
    let subtitle_tracks = video.subtitle_tracks.iter_mut();
    let video_tracks = video.video_tracks.iter_mut();
    for (number, language) in audio_tracks
        .map(|track| (track.number, &mut track.language))
        .chain(subtitle_tracks.map(|track| (track.number, &mut track.language)))
        .chain(video_tracks.map(|track| (track.number, &mut track.language)))
    {
        if let Some(in_full) = number.and_then(|number| languages.get(&number)) {
            language.add_in_full(in_full);
        }
    }
    Ok(())
}

/// Finds the language of each track that has one in full, by the track's number.
fn read_languages(file: &mut (impl Read + Seek)) -> io::Result<BTreeMap<u32, Vec<u8>>> {
    const VERSION_LENGTH: usize = 4;
    /// Apple's old codes for languages that `ffprobe` doesn't give, or not in full, or gets wrong.
    const MACINTOSH: [(u16, &str); 25] = [
        (5, "sv"),
        (19, "zh-Hant"),
        (33, "zh-Hans"),
        (34, "nl-BE"),
        (35, "ga"),
        (49, "az-Cyrl"),
        (50, "az-Arab"),
        (57, "mn-Mong"),
        (58, "mn-Cyrl"),
        (83, "ms-Latn"),
        (84, "ms-Arab"),
        (138, "jv-Latn"),
        (139, "su-Latn"),
        (140, "gl"),
        (141, "af"),
        (142, "br"),
        (143, "iu"),
        (144, "gd"),
        (145, "gv"),
        (146, "ga-Latg"),
        (147, "to"),
        (148, "grc"),
        (149, "kl"),
        (150, "az-Latn"),
        (151, "nn"),
    ];

    let mut languages = BTreeMap::new();
    for movie in all_of(b"moov", boxes(file)?) {
        for track in at_path(file, movie, &[b"trak"])? {
            let Some(number) = track_id(file, track)? else {
                continue;
            };
            let number = u32::from_be_bytes(number);
            for header in at_path(file, track, &[b"mdia", b"mdhd"])? {
                let contents = read_contents(file, header)?;
                let start = if contents.first() == Some(&1) { 32 } else { 20 };
                let code = contents.get(start..).and_then(<[u8]>::first_chunk);
                let code = code.map(|code| u16::from_be_bytes(*code));
                if let Some((_, language)) = MACINTOSH.iter().find(|(old, _)| code == Some(*old)) {
                    languages.insert(number, language.as_bytes().to_owned());
                }
            }
            for language in at_path(file, track, &[b"mdia", b"elng"])? {
                let contents = read_contents(file, language)?;
                let label = contents.get(VERSION_LENGTH..).unwrap_or_default();
                languages.insert(number, label.to_owned());
            }
        }
    }
    Ok(languages)
}

/// Finds out whether a file describes its tracks in a way that a result can keep.
fn read_description(file: &mut (impl Read + Seek)) -> io::Result<Description> {
    match describe(file) {
        Err(error) if error.kind() == ErrorKind::InvalidData => Ok(Description::Damaged),
        described => described,
    }
}

fn describe(file: &mut (impl Read + Seek)) -> io::Result<Description> {
    let found = boxes(file)?;
    let movies: Vec<_> = found
        .iter()
        .filter(|found| found.kind == *b"moov")
        .collect();
    let is_too_large = |movie: &&Mp4Box| movie.end - movie.start > LARGEST_MOVIE;
    if movies.is_empty() || movies.iter().any(is_too_large) {
        return Err(malformed());
    }
    let mut is_compressed = false;
    let mut is_edited = false;
    let mut is_encrypted = false;
    let mut is_in_fragments = false;
    let mut is_reshaped = false;
    let has_several_videos = movies.len() > 1 || has_another_video(file, &found)?;
    let mut has_samples = false;
    let mut are_edits_followed = true;
    for movie in movies {
        let children = boxes_in(file, *movie)?;
        is_compressed |= children.iter().any(|child| child.kind == *b"cmov");
        is_in_fragments |= children.iter().any(|child| child.kind == *b"mvex");
        let mut numbers = BTreeSet::new();
        for track in all_of(b"trak", children) {
            // Otherwise the edits of one could be taken for another's.
            if track_id(file, track)?.is_some_and(|number| !numbers.insert(number)) {
                return Err(malformed());
            }
            are_edits_followed &= has_times(file, track)?;
            is_edited |= would_lose_edits(file, track)?
                || (!are_edits_followed && has_several_edits(file, track)?);
            let formats = check_formats(file, track)?;
            is_encrypted |= formats.are_encrypted;
            is_reshaped |= formats.change_pixel_shape;
            has_samples |= has_own_samples(file, track)?;
        }
    }
    if is_in_fragments && !has_several_videos {
        check_fragments(file, &found, has_samples)?;
    }
    check_boxes(file, found)?;

    Ok(if has_several_videos {
        Description::SeveralVideos
    } else if is_compressed {
        Description::Compressed
    } else if is_encrypted {
        Description::Encrypted
    } else if is_edited {
        Description::Edited
    } else if is_reshaped {
        Description::DifferentPixelShapes
    } else {
        Description::Ordinary
    })
}

/// Fails if any of the fragments are missing. `ffmpeg` leaves them out without an error.
fn check_fragments(
    file: &mut (impl Read + Seek),
    found: &[Mp4Box],
    has_samples_before: bool,
) -> io::Result<()> {
    let length = file.seek(SeekFrom::End(0))?;
    let last = found.last().ok_or_else(malformed)?;
    // Each has a description and what it describes, and either can come first.
    let count = |kind: &[u8; 4]| found.iter().filter(|found| found.kind == *kind).count();
    let described = count(b"moof") + usize::from(has_samples_before);
    if last.end != length || count(b"mdat") < described.max(1) {
        return Err(malformed());
    }
    file.seek(SeekFrom::End(-12))?;
    if read_array(file)? == *b"mfro" && last.kind != *b"mfra" {
        return Err(malformed());
    }

    let is_fragment = |start: &u64| {
        let place = found.binary_search_by_key(start, |found| found.start);
        place.is_ok_and(|place| found[place].kind == *b"moof")
    };
    for &index in found {
        let is_whole = match &index.kind {
            b"mfra" => {
                let mut is_whole = true;
                for track in all_of(b"tfra", boxes_in(file, index)?) {
                    let starts = indexed_starts(&read_index(file, track)?)?;
                    is_whole &= starts.iter().all(is_fragment);
                }
                is_whole
            }
            // Where the other parts end is no help, since `ffmpeg` can write them wrongly.
            b"sidx" => {
                let indexed_length = indexed_length(&read_index(file, index)?)?;
                index.end.saturating_add(indexed_length) <= length
            }
            _ => continue,
        };
        if !is_whole {
            return Err(malformed());
        }
    }
    Ok(())
}

/// Whether a track has any picture or sound outside fragments.
fn has_own_samples(file: &mut (impl Read + Seek), track: Mp4Box) -> io::Result<bool> {
    for kind in [b"stsz", b"stz2"] {
        for sizes in at_path(file, track, &[b"mdia", b"minf", b"stbl", kind])? {
            if number(&read_start(file, sizes, 12)?, 8..12)? > 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn read_index(file: &mut (impl Read + Seek), index: Mp4Box) -> io::Result<Vec<u8>> {
    /// Enough for about a million fragments.
    const LARGEST_INDEX: u64 = 1 << 24;

    if index.end - index.start > LARGEST_INDEX {
        return Err(malformed());
    }
    read_contents(file, index)
}

/// Finds how far after a `sidx` the last part that it lists ends.
fn indexed_length(index: &[u8]) -> io::Result<u64> {
    const PART_LENGTH: usize = 12;
    /// The top bit says what kind of part it is.
    const LENGTH_BITS: u64 = 0x7fff_ffff;

    let (before_first, parts) = match index.first() {
        Some(0) => (16..20, 24),
        _ => (20..28, 32),
    };
    let mut length = number(index, before_first)?;
    let count = number(index, parts - 2..parts)?;
    for part in (parts..).step_by(PART_LENGTH).take(as_count(count)?) {
        length = length.saturating_add(number(index, part..part + 4)? & LENGTH_BITS);
    }
    Ok(length)
}

/// Finds where each fragment that a `tfra` lists starts.
fn indexed_starts(index: &[u8]) -> io::Result<Vec<u64>> {
    const BEFORE_FRAGMENTS: usize = 16;

    // Each has a time, where it starts, and three numbers whose lengths are given by two bits each.
    let time_length = if index.first() == Some(&1) { 8 } else { 4 };
    let lengths = number(index, 8..12)?;
    let numbers_length: u64 = [0, 2, 4]
        .iter()
        .map(|shift| ((lengths >> shift) & 3) + 1)
        .sum();
    let fragment_length = 2 * time_length + as_count(numbers_length)?;
    let count = as_count(number(index, 12..16)?)?;
    (BEFORE_FRAGMENTS..)
        .step_by(fragment_length)
        .take(count)
        .map(|fragment| number(index, fragment + time_length..fragment + 2 * time_length))
        .collect()
}

fn number(contents: &[u8], place: Range<usize>) -> io::Result<u64> {
    let bytes = contents.get(place).ok_or_else(malformed)?;
    Ok(bytes
        .iter()
        .fold(0, |number, &byte| number << 8 | u64::from(byte)))
}

fn as_count(number: u64) -> io::Result<usize> {
    usize::try_from(number).map_err(|_| malformed())
}

/// Fails if any box that describes a track or a tag doesn't fit where it is. `ffmpeg` passes over it
/// and whatever follows it there, mostly without an error.
fn check_boxes(file: &mut (impl Read + Seek), mut unchecked: Vec<Mp4Box>) -> io::Result<()> {
    while let Some(parent) = unchecked.pop() {
        let children = match &parent.kind {
            b"dinf" | b"edts" | b"mdia" | b"minf" | b"moof" | b"moov" | b"mvex" | b"stbl"
            | b"traf" | b"trak" | b"tref" | b"udta" => boxes_in(file, parent)?,
            b"dref" | b"keys" => {
                boxes_in(file, after(parent, BEFORE_LIST))?;
                continue;
            }
            b"ilst" => {
                for tag in boxes_in(file, parent)? {
                    if tag.kind != *b"free" {
                        boxes_in(file, tag)?;
                    }
                }
                continue;
            }
            b"meta" => boxes_in_meta(file, parent)?,
            _ => continue,
        };
        unchecked.extend(children);
        if unchecked.len() > MOST_BOXES {
            return Err(malformed());
        }
    }
    Ok(())
}

/// Whether a video of another kind follows, whose start reads as a box.
fn has_another_video(file: &mut (impl Read + Seek), boxes: &[Mp4Box]) -> io::Result<bool> {
    for found in boxes {
        let kind = &found.kind[..];
        // One of 442 bytes starts with the signature of an MPEG.
        if UNBRANDED_BOXES.contains(&kind) || OTHER_BOXES.contains(&kind) {
            continue;
        }
        file.seek(SeekFrom::Start(found.start))?;
        if identify(&super::read_start(file)?).is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What the formats of a track say about it.
struct Formats {
    /// Whether any only says how to decrypt another. `ffprobe` names the other.
    are_encrypted: bool,
    /// Whether the parts of a picture that an editing app joined have pixels of different shapes.
    /// `ffmpeg` goes by the last one for them all.
    change_pixel_shape: bool,
}

/// Checks the boxes in each format of a track.
fn check_formats(file: &mut (impl Read + Seek), track: Mp4Box) -> io::Result<Formats> {
    const APPLE_ENCRYPTED: [[u8; 4]; 2] = [*b"drmi", *b"drms"];

    let kind = handler(file, track)?;
    let mut are_encrypted = false;
    let mut pixel_shapes = Vec::new();
    for list in at_path(file, track, &[b"mdia", b"minf", b"stbl", b"stsd"])? {
        let list_version = read_start(file, list, 1)?;
        for format in boxes_in(file, after(list, BEFORE_LIST))? {
            are_encrypted |=
                format.kind.starts_with(b"enc") || APPLE_ENCRYPTED.contains(&format.kind);
            let details = read_start(file, format, BEFORE_BOXES_OF_PICTURE)?;
            let before_boxes = match kind {
                Some(PICTURE) if !has_palette(&details) => BEFORE_BOXES_OF_PICTURE,
                // An MP4 whose list has a version adds nothing to its sound.
                Some(SOUND) if list_version == [0] => match details.get(8..10) {
                    Some([0, 1]) => BEFORE_BOXES_OF_SOUND + 16,
                    Some([0, 2]) => BEFORE_BOXES_OF_SOUND + 36,
                    _ => BEFORE_BOXES_OF_SOUND,
                },
                Some(SOUND) => BEFORE_BOXES_OF_SOUND,
                _ => continue,
            };
            let boxes = boxes_in(file, after(format, before_boxes))?;
            if kind == Some(PICTURE) {
                pixel_shapes.push(pixel_shape(file, boxes)?);
            }
        }
    }
    let differ = |pair: &[(u64, u64)]| pair[0].0 * pair[1].1 != pair[1].0 * pair[0].1;
    Ok(Formats {
        are_encrypted,
        change_pixel_shape: pixel_shapes.windows(2).any(differ),
    })
}

/// The shape of the pixels in a picture format, from the boxes in it.
fn pixel_shape(file: &mut (impl Read + Seek), boxes: Vec<Mp4Box>) -> io::Result<(u64, u64)> {
    const SQUARE: (u64, u64) = (1, 1);

    let Some(shape) = all_of(b"pasp", boxes).next() else {
        return Ok(SQUARE);
    };
    let shape = read_start(file, shape, 8)?;
    Ok((number(&shape, 0..4)?, number(&shape, 4..8)?))
}

/// Whether a list of colours comes before the boxes in a picture format, as in some old MOVs.
fn has_palette(details: &[u8]) -> bool {
    matches!(details.get(74..), Some([_, depth, 0, 0]) if depth & 0x1f <= 8)
}

/// Whether `ffmpeg` would drop some of a track's edits. It ignores their speed and a wait at the end.
/// It can't join parts of sound that it copies, or cut the start of sound that it also delays.
fn would_lose_edits(file: &mut (impl Read + Seek), track: Mp4Box) -> io::Result<bool> {
    const NORMAL_SPEED: [u8; 4] = [0, 1, 0, 0];

    let edits = read_track_edits(file, track)?;
    let parts: Vec<_> = edits.iter().filter(|edit| !edit.is_wait()).collect();
    if parts.iter().any(|part| part.speed != NORMAL_SPEED)
        || edits.last().is_some_and(Edit::is_wait)
    {
        return Ok(true);
    }
    match handler(file, track)? {
        Some(PICTURE) => return Ok(false),
        Some(SOUND) => {}
        // Two packets would then have the same time, which a copy can't keep.
        _ => return Ok(parts.len() > 1 && parts.iter().any(|part| part.length == 0)),
    }
    let is_delayed = parts.len() < edits.len();
    // An encoder adds a little before the sound, which every file cuts. Apple's adds the most.
    let longest_padding = (ticks_a_second(file, track, &[b"mdia", b"mdhd"])? / 10).max(2112);
    let is_cut = parts.iter().any(|part| part.start > longest_padding);
    Ok(parts.len() > 1 || (is_delayed && is_cut))
}

/// Whether `ffmpeg` can follow all of a track's edits. It takes a track that doesn't say when anything
/// plays for a sign of fragments, and follows few edits of it and any after it.
fn has_times(file: &mut (impl Read + Seek), track: Mp4Box) -> io::Result<bool> {
    let lists = at_path(file, track, &[b"mdia", b"minf", b"stbl", b"stts"])?;
    let mut has_times = !lists.is_empty();
    for list in lists {
        has_times &= number(&read_start(file, list, 8)?, 4..8)? > 0;
    }
    Ok(has_times)
}

/// Whether a track's edits do more than wait once and show one part.
fn has_several_edits(file: &mut (impl Read + Seek), track: Mp4Box) -> io::Result<bool> {
    Ok(match &read_track_edits(file, track)?[..] {
        [] | [_] => false,
        [first, _] => !first.is_wait(),
        _ => true,
    })
}

/// Finds when each track with edits plays, by its number.
pub fn read_edit_times(file: &mut (impl Read + Seek)) -> io::Result<BTreeMap<u32, EditTimes>> {
    let mut times = BTreeMap::new();
    for movie in all_of(b"moov", boxes(file)?) {
        let ticks_a_second = i128::from(ticks_a_second(file, movie, &[b"mvhd"])?.max(1));
        for track in all_of(b"trak", boxes_in(file, movie)?) {
            let edits = read_track_edits(file, track)?;
            let Some(number) = track_id(file, track)? else {
                continue;
            };
            if edits.is_empty() {
                continue;
            }
            let microseconds =
                |ticks: i128| i64::try_from(ticks * 1_000_000 / ticks_a_second).unwrap_or(i64::MAX);
            let waits = edits.iter().take_while(|edit| edit.is_wait());
            let start = microseconds(waits.map(|edit| i128::from(edit.length)).sum());
            let mut stops = Vec::new();
            let mut ticks = 0;
            for (place, edit) in edits.iter().enumerate() {
                if edit.length == 0 && !edit.is_wait() {
                    break;
                }
                ticks += i128::from(edit.length);
                if !edit.is_wait() && edits.get(place + 1).is_none_or(Edit::is_wait) {
                    stops.push(microseconds(ticks));
                }
            }
            times.insert(u32::from_be_bytes(number), EditTimes { start, stops });
        }
    }
    Ok(times)
}

/// Whether `ffprobe` takes the date that it gives for the whole video to count from 1970, as some
/// cameras do, although an MP4's should count from 1904. It could be either, so a date before 1970
/// comes out wrong.
pub fn has_misread_date(file: &mut (impl Read + Seek)) -> io::Result<bool> {
    const SECONDS_UNTIL_1970: u64 = 2_082_844_800;

    for movie in all_of(b"moov", boxes(file)?) {
        let mut headers = at_path(file, movie, &[b"mvhd"])?;
        // Some cameras give the date only to the tracks.
        headers.extend(at_path(file, movie, &[b"trak", b"mdia", b"mdhd"])?);
        for header in headers {
            let [created, _] = read_dates(&read_contents(file, header)?)?;
            if created != 0 {
                return Ok(created < SECONDS_UNTIL_1970);
            }
        }
    }
    Ok(false)
}

/// Reads when a movie or track was created and modified, from the header of either.
pub fn read_dates(header: &[u8]) -> io::Result<[u64; 2]> {
    let length = date_length(header);
    let start = BEFORE_DATES + length;
    Ok([
        number(header, BEFORE_DATES..start)?,
        number(header, start..start + length)?,
    ])
}

/// Overwrites what [`read_dates`] reads, apart from a date that this kind of header has no room for.
pub fn write_dates(header: &mut [u8], dates: [u64; 2]) -> io::Result<()> {
    let length = date_length(header);
    for (position, date) in dates.into_iter().enumerate() {
        let start = BEFORE_DATES + position * length;
        let field = header.get_mut(start..start + length);
        let bytes = date.to_be_bytes();
        let (left_out, written) = bytes.split_at(bytes.len() - length);
        if left_out.iter().all(|&byte| byte == 0) {
            field.ok_or_else(malformed)?.copy_from_slice(written);
        }
    }
    Ok(())
}

/// Finds which part of a track's header says where it goes in the picture, and its size there.
pub fn find_place(header: &[u8]) -> io::Result<Range<usize>> {
    const LENGTH: usize = 44;

    // After two dates, a length that takes as much, and 28 bytes of other things.
    let start = 28 + 3 * date_length(header);
    let place = start..start + LENGTH;
    header.get(place.clone()).ok_or_else(malformed)?;
    Ok(place)
}

fn date_length(header: &[u8]) -> usize {
    if header.first() == Some(&1) { 8 } else { 4 }
}

struct Edit {
    /// In ticks of the whole video's clock.
    length: u64,
    speed: [u8; 4],
    start: i64,
}

impl Edit {
    const fn is_wait(&self) -> bool {
        self.start == -1
    }
}

fn read_track_edits(file: &mut (impl Read + Seek), track: Mp4Box) -> io::Result<Vec<Edit>> {
    let mut edits = Vec::new();
    let lists = at_path(file, track, &[b"edts", b"elst"])?;
    if lists.len() > 1 {
        return Err(malformed());
    }
    for list in lists {
        let contents = read_contents(file, list)?;
        let Some((&[version, _, _, _, c1, c2, c3, c4], entries)) = contents.split_first_chunk()
        else {
            continue;
        };
        // Each has how long it lasts, where it starts, and its speed.
        let time_length = if version == 1 { 8 } else { 4 };
        let count = u32::from_be_bytes([c1, c2, c3, c4]);
        for entry in entries
            .chunks_exact(2 * time_length + 4)
            .take(count as usize)
        {
            let (times, speed) = entry.split_at(2 * time_length);
            let start = &times[time_length..];
            edits.push(Edit {
                length: number(times, 0..time_length)?,
                speed: speed.try_into().map_err(io::Error::other)?,
                start: match *start {
                    [s1, s2, s3, s4] => i32::from_be_bytes([s1, s2, s3, s4]).into(),
                    _ => i64::from_be_bytes(start.try_into().map_err(io::Error::other)?),
                },
            });
        }
    }
    Ok(edits)
}

/// Finds what a track holds, such as `SOUND`.
pub fn handler(file: &mut (impl Read + Seek), track: Mp4Box) -> io::Result<Option<[u8; 4]>> {
    let Some(handler) = at_path(file, track, &[b"mdia", b"hdlr"])?.pop() else {
        return Ok(None);
    };
    Ok(read_contents(file, handler)?
        .get(8..12)
        .and_then(|kind| kind.try_into().ok()))
}

/// Finds the number that other tracks refer to a track by.
pub fn track_id(file: &mut (impl Read + Seek), track: Mp4Box) -> io::Result<Option<[u8; 4]>> {
    let Some(header) = at_path(file, track, &[b"tkhd"])?.pop() else {
        return Ok(None);
    };
    let contents = read_contents(file, header)?;
    let start = if contents.first() == Some(&1) { 20 } else { 12 };
    Ok(contents
        .get(start..start + 4)
        .and_then(|id| id.try_into().ok()))
}

/// How many ticks are in a second of the clock that a header describes.
fn ticks_a_second(
    file: &mut (impl Read + Seek),
    parent: Mp4Box,
    header: &[&[u8; 4]],
) -> io::Result<i64> {
    let Some(header) = at_path(file, parent, header)?.pop() else {
        return Ok(0);
    };
    let contents = read_contents(file, header)?;
    let start = if contents.first() == Some(&1) { 20 } else { 12 };
    let ticks = contents.get(start..start + 4);
    Ok(ticks
        .and_then(|ticks| ticks.try_into().ok())
        .map_or(0, |ticks| u32::from_be_bytes(ticks).into()))
}

/// Finds the boxes that a path of kinds leads to.
pub fn at_path(
    file: &mut (impl Read + Seek),
    parent: Mp4Box,
    path: &[&[u8; 4]],
) -> io::Result<Vec<Mp4Box>> {
    let mut found = vec![parent];
    for kind in path {
        let mut children = Vec::new();
        for parent in found {
            children.extend(all_of(kind, boxes_in(file, parent)?));
            if children.len() > MOST_BOXES {
                return Err(malformed());
            }
        }
        found = children;
    }
    Ok(found)
}

/// Reads as much of a box as the file has.
pub fn read_contents(file: &mut (impl Read + Seek), found: Mp4Box) -> io::Result<Vec<u8>> {
    read_start(file, found, u64::MAX)
}

/// Reads the first of a box's contents, or all of them if there are fewer.
fn read_start(file: &mut (impl Read + Seek), found: Mp4Box, length: u64) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(found.contents))?;
    let mut contents = Vec::new();
    file.take(found.end.saturating_sub(found.contents).min(length))
        .read_to_end(&mut contents)?;
    Ok(contents)
}

pub fn all_of(kind: &[u8; 4], boxes: Vec<Mp4Box>) -> impl Iterator<Item = Mp4Box> {
    boxes.into_iter().filter(move |found| found.kind == *kind)
}

pub fn last_box(file: &mut (impl Read + Seek)) -> io::Result<Option<Mp4Box>> {
    Ok(boxes(file)?.pop())
}

/// Finds the boxes that a file is made of. Only the last can run past its end.
pub fn boxes(file: &mut (impl Read + Seek)) -> io::Result<Vec<Mp4Box>> {
    let length = file.seek(SeekFrom::End(0))?;
    boxes_between(file, 0, length)
}

/// Fails if the parent runs past the end of the file, or anything in it past the end of the parent.
pub fn boxes_in(file: &mut (impl Read + Seek), parent: Mp4Box) -> io::Result<Vec<Mp4Box>> {
    let length = file.seek(SeekFrom::End(0))?;
    if parent.end > length {
        return Err(malformed());
    }
    let boxes = boxes_between(file, parent.contents, parent.end)?;
    let end = boxes.last().map_or(parent.contents, |last| last.end);
    if end > parent.end {
        return Err(malformed());
    }
    // Some MOVs end a list with zeros, but anything else is part of a header.
    let rest = Mp4Box {
        contents: end,
        ..parent
    };
    if read_contents(file, rest)?.iter().any(|&byte| byte != 0) {
        return Err(malformed());
    }
    Ok(boxes)
}

/// Finds the boxes in one that starts with a version in an MP4, but not in a MOV.
pub fn boxes_in_meta(file: &mut (impl Read + Seek), meta: Mp4Box) -> io::Result<Vec<Mp4Box>> {
    const VERSION_LENGTH: u64 = 4;

    match boxes_in(file, meta) {
        Ok(children) if children.iter().any(|child| child.kind == *b"hdlr") => Ok(children),
        _ => boxes_in(file, after(meta, VERSION_LENGTH)),
    }
}

/// The same box without the first of its contents.
pub const fn after(parent: Mp4Box, length: u64) -> Mp4Box {
    Mp4Box {
        contents: parent.contents + length,
        ..parent
    }
}

fn boxes_between(
    file: &mut (impl Read + Seek),
    mut start: u64,
    end: u64,
) -> io::Result<Vec<Mp4Box>> {
    const LONG_HEADER_LENGTH: u64 = 16;

    let mut boxes = Vec::new();
    while end.saturating_sub(start) >= HEADER_LENGTH {
        if boxes.len() == MOST_BOXES {
            return Err(malformed());
        }
        let left = end - start;
        file.seek(SeekFrom::Start(start))?;
        let [s1, s2, s3, s4, kind @ ..] = read_array::<8>(file)?;
        let (header_length, size) = match u32::from_be_bytes([s1, s2, s3, s4]) {
            0 => (HEADER_LENGTH, left),
            1 if left < LONG_HEADER_LENGTH => return Err(malformed()),
            1 => (LONG_HEADER_LENGTH, u64::from_be_bytes(read_array(file)?)),
            size => (HEADER_LENGTH, size.into()),
        };
        if size < header_length {
            return Err(malformed());
        }
        let found = Mp4Box {
            contents: start + header_length,
            end: start.saturating_add(size),
            kind,
            start,
        };
        boxes.push(found);
        start = found.end;
    }
    Ok(boxes)
}

fn malformed() -> io::Error {
    let problem = "the size of a box is wrong, or part of the file is missing";
    io::Error::new(ErrorKind::InvalidData, problem)
}

fn read_array<const N: usize>(file: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn sized(size: u32, kind: [u8; 4], contents: &[u8]) -> Vec<u8> {
        [&size.to_be_bytes(), &kind, contents].concat()
    }

    fn whole(kind: [u8; 4], contents: &[u8]) -> Vec<u8> {
        sized(u32::try_from(contents.len() + 8).unwrap(), kind, contents)
    }

    fn long(size: u64) -> Vec<u8> {
        [&sized(1, *b"free", &size.to_be_bytes())[..], &[0; 16]].concat()
    }

    #[test]
    fn a_box_of_the_wrong_size_is_damage_wherever_it_is() {
        let describe = |file: Vec<u8>| read_description(&mut Cursor::new(file)).unwrap();
        let with_box = |path: &[&[u8; 4]], found: &[u8]| {
            let mut contents = found.to_vec();
            for kind in path.iter().rev() {
                contents = whole(**kind, &contents);
            }
            describe([contents, whole(*b"mdat", &[])].concat())
        };

        for path in [
            &[b"moov"][..],
            &[b"moov", b"trak"],
            &[b"moov", b"trak", b"mdia", b"minf", b"stbl"],
            &[b"moov", b"udta"],
            &[b"moov", b"udta", b"ilst", b"name"],
            &[b"moov", b"trak", b"mdia", b"minf", b"dinf"],
        ] {
            for sound in [sized(0, *b"free", &[1; 20]), long(32), vec![0; 4]] {
                assert_eq!(with_box(path, &sound), Description::Ordinary, "{path:?}");
            }
            for wrong in [
                sized(2, *b"free", &[0; 20]),
                sized(7, *b"free", &[0; 20]),
                sized(29, *b"free", &[0; 20]),
                sized(u32::MAX, *b"free", &[0; 20]),
                sized(1, *b"free", &[]),
                vec![0, 0, 0, 28, b'f'],
                long(0),
                long(15),
                long(33),
                long(u64::MAX),
            ] {
                let description = with_box(path, &wrong);
                assert_eq!(description, Description::Damaged, "{path:?} {wrong:?}");
            }
        }
        let movie = whole(*b"moov", &[]);
        for wrong in [sized(2, *b"free", &[0; 20]), long(15)] {
            let description = describe([&movie[..], &wrong].concat());
            assert_eq!(description, Description::Damaged, "{wrong:?}");
        }
    }

    #[test]
    fn a_box_of_the_wrong_size_is_damage_in_any_format() {
        // The version of the list, what the track holds, and what comes before the boxes.
        let sound = |version: u8, length: usize| {
            let mut details = vec![0; length];
            details[9] = version;
            details
        };
        let picture = |colours: [u8; 4]| [&[0; 74][..], &colours].concat();
        let is_damaged = |list_version: u8, kind: &[u8; 4], details: &[u8], found: &[u8]| {
            let format = whole(*b"some", &[details, found].concat());
            let list = [&[list_version, 0, 0, 0, 0, 0, 0, 1], &format[..]].concat();
            let list = whole(*b"stbl", &whole(*b"stsd", &list));
            let handler = whole(*b"hdlr", &[&[0; 8], &kind[..]].concat());
            let media = [handler, whole(*b"minf", &list)].concat();
            let track = whole(*b"trak", &whole(*b"mdia", &media));
            let file = whole(*b"moov", &track);
            read_description(&mut Cursor::new(file)).unwrap() == Description::Damaged
        };

        for (list_version, kind, details) in [
            (0, b"vide", picture([0, 24, 255, 255])),
            (0, b"soun", sound(0, 28)),
            (0, b"soun", sound(1, 44)),
            (0, b"soun", sound(2, 64)),
            (1, b"soun", sound(1, 28)),
        ] {
            let sized = |size| sized(size, *b"chan", &[1; 12]);
            assert!(!is_damaged(list_version, kind, &details, &sized(20)));
            assert!(is_damaged(list_version, kind, &details, &sized(3)));
            assert!(is_damaged(list_version, kind, &details, &sized(21)));
        }
        let palette = [0, 0, 0, 2, 255, 255, 0, 0, 0, 0, 0, 0];
        assert!(!is_damaged(0, b"vide", &picture([0, 8, 0, 0]), &palette));
    }

    #[test]
    fn joined_parts_with_pixels_of_different_shapes_are_noticed() {
        const IN_24_BITS: [u8; 4] = [0, 24, 0xff, 0xff];

        let format = |shape: Option<[u8; 2]>| {
            let shape =
                shape.map(|[width, height]| whole(*b"pasp", &[0, 0, 0, width, 0, 0, 0, height]));
            whole(
                *b"avc1",
                &[&[0; 74], &IN_24_BITS[..], &shape.unwrap_or_default()].concat(),
            )
        };
        let differ = |shapes: &[Option<[u8; 2]>]| {
            let formats: Vec<_> = shapes.iter().copied().flat_map(format).collect();
            let list = whole(*b"stsd", &[&[0; 8], &formats[..]].concat());
            let handler = whole(*b"hdlr", &[&[0; 8], &b"vide"[..]].concat());
            let list = whole(*b"minf", &whole(*b"stbl", &list));
            let track = whole(*b"trak", &whole(*b"mdia", &[handler, list].concat()));
            let movie = whole(*b"moov", &track);
            let description = read_description(&mut Cursor::new(movie)).unwrap();
            description == Description::DifferentPixelShapes
        };

        assert!(differ(&[Some([1, 1]), Some([2, 1])]));
        assert!(differ(&[None, Some([4, 3])]));
        assert!(!differ(&[None, Some([1, 1])]));
        assert!(!differ(&[Some([4, 3]), Some([8, 6])]));
    }

    #[test]
    fn a_missing_fragment_is_damage_whichever_order_each_is_in() {
        let fragments = whole(*b"mvex", &[]);
        let movie = whole(*b"moov", &fragments);
        let moof = whole(*b"moof", &[]);
        let mdat = whole(*b"mdat", &[1; 4]);
        // Two parts of 20 bytes, then a fragment that starts at the end of the movie.
        let sidx = {
            let mut contents = vec![0; 48];
            contents[23] = 2;
            contents[27] = 20;
            contents[39] = 20;
            whole(*b"sidx", &contents)
        };
        let mfra = {
            let mut fragments = vec![0; 27];
            fragments[15] = 1;
            fragments[23] = u8::try_from(movie.len()).unwrap();
            let fragments = whole(*b"tfra", &fragments);
            let end = whole(*b"mfro", &[0, 0, 0, 0, 0, 0, 0, 59]);
            whole(*b"mfra", &[fragments, end].concat())
        };
        let with_samples = {
            let mut contents = whole(*b"stsz", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1]);
            for kind in [b"stbl", b"minf", b"mdia", b"trak"] {
                contents = whole(*kind, &contents);
            }
            whole(*b"moov", &[fragments, contents].concat())
        };
        let hiding = |hidden: &[&[u8]]| whole(*b"mdat", &hidden.concat());

        for (is_damaged, parts) in [
            (false, vec![&moof, &mdat, &moof, &mdat]),
            (false, vec![&mdat, &moof, &mdat, &moof]),
            (false, vec![&sidx, &moof, &mdat, &moof, &mdat]),
            (false, vec![&moof, &mdat, &mfra]),
            (true, vec![]),
            (true, vec![&moof, &mdat, &moof]),
            (true, vec![&moof, &mdat, &moof[..4].to_vec()]),
            (true, vec![&sidx, &moof, &mdat]),
            (true, vec![&with_samples, &mdat, &moof, &mdat, &moof]),
            (false, vec![&with_samples, &mdat, &moof, &mdat]),
            (true, vec![&mdat, &moof, &mfra]),
            (true, vec![&moof, &hiding(&[&mfra])]),
        ] {
            let is_whole = parts.first() == Some(&&with_samples);
            let mut file = if is_whole { vec![] } else { movie.clone() };
            for part in &parts {
                file.extend(*part);
            }
            let description = read_description(&mut Cursor::new(file)).unwrap();
            assert_eq!(description == Description::Damaged, is_damaged, "{parts:?}");
        }
    }

    #[test]
    fn edits_that_ffmpeg_would_ignore_are_lost() {
        const WAIT: (u32, i32) = (500, -1);
        const WHOLE: (u32, i32) = (3000, 0);

        let track = |sample_count: u8, edits: &[(u32, i32)]| {
            let mut list = vec![0; 4];
            list.extend(u32::try_from(edits.len()).unwrap().to_be_bytes());
            for (length, start) in edits {
                list.extend([length.to_be_bytes(), start.to_be_bytes(), [0, 1, 0, 0]].concat());
            }
            let sizes = [&[0; 11][..], &[sample_count]].concat();
            let times = whole(*b"stts", &[&[0; 7][..], &[sample_count]].concat());
            let samples = [whole(*b"stsz", &sizes), times].concat();
            let media = whole(*b"minf", &whole(*b"stbl", &samples));
            let edits = whole(*b"edts", &whole(*b"elst", &list));
            whole(*b"trak", &[edits, whole(*b"mdia", &media)].concat())
        };
        let empty = track(0, &[WHOLE]);

        for (is_lost, tracks) in [
            (false, vec![track(9, &[WHOLE, WHOLE]), empty.clone()]),
            (false, vec![empty.clone(), track(9, &[WAIT, WHOLE])]),
            (true, vec![empty.clone(), track(9, &[WHOLE, WHOLE])]),
            (true, vec![empty.clone(), track(9, &[WAIT, WAIT, WHOLE])]),
            (true, vec![track(9, &[(0, 0), WHOLE])]),
        ] {
            let movie = whole(*b"moov", &tracks.concat());
            let description = read_description(&mut Cursor::new(movie)).unwrap();
            assert_eq!(description == Description::Edited, is_lost, "{tracks:?}");
        }
    }
}
