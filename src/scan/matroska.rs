use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::ops::Range;

use flate2::Crc;

use super::{Description, Language, Video};

/// How many bytes a number can have.
pub const LONGEST_NUMBER: u32 = 8;
/// More than any real file takes to describe its tracks, chapters, or tags.
const LARGEST_PART: u64 = 1 << 26;

const CHAPTER: u32 = 0xB6;
const CHAPTER_ENABLED: u32 = 0x4598;
const CHAPTER_END: u32 = 0x92;
const CHAPTER_HIDDEN: u32 = 0x98;
const CHAPTER_ID: u32 = 0x73C4;
const CHAPTER_NAME: u32 = 0x80;
const CHAPTER_START: u32 = 0x91;
const CHAPTER_TEXT: u32 = 0x85;
const CHAPTER_TEXT_ID: u32 = 0x5654;
const CHAPTERS: u32 = 0x1043_A770;
const CLUSTER: u32 = 0x1F43_B675;
const CRC_32: u32 = 0xBF;
const EDITION: u32 = 0x45B9;
const EDITION_DEFAULT: u32 = 0x45DB;
const EDITION_HIDDEN: u32 = 0x45BD;
const EDITION_ID: u32 = 0x45BC;
const EDITION_ORDERED: u32 = 0x45DD;
const INFO: u32 = 0x1549_A966;
const LANGUAGE: u32 = 0x22_B59C;
const LANGUAGE_IN_FULL: u32 = 0x22_B59D;
const NEXT_SEGMENT: u32 = 0x3E_B923;
/// In a chapter that plays part of another file.
const OTHER_SEGMENT: u32 = 0x6E67;
const PADDING: u32 = 0xEC;
const PREVIOUS_SEGMENT: u32 = 0x3C_B923;
const SEEK_ENTRY: u32 = 0x4DBB;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const SEGMENT: u32 = 0x1853_8067;
const SEGMENT_ID: u32 = 0x73A4;
const TAG: u32 = 0x7373;
const TAG_DETAIL: u32 = 0x67C8;
const TAG_IS_DEFAULT: u32 = 0x4484;
const TAG_NAME: u32 = 0x45A3;
const TAG_TEXT: u32 = 0x4487;
const TAGS: u32 = 0x1254_C367;
const TARGET: u32 = 0x63C0;
const TARGET_ATTACHMENT: u32 = 0x63C6;
const TARGET_CHAPTER: u32 = 0x63C4;
const TARGET_EDITION: u32 = 0x63C9;
const TARGET_LEVEL: u32 = 0x68CA;
const TARGET_TRACK: u32 = 0x63C5;
const TITLE: u32 = 0x7BA9;
const TRACK: u32 = 0xAE;
const TRACK_KIND: u32 = 0x83;
const TRACKS: u32 = 0x1654_AE6B;

/// The level of a film, an episode, or an album. A season or a series has a higher one.
const LEVEL_OF_FILE: u64 = 50;

/// Text that goes with a picture, such as descriptions, which `ffprobe` calls subtitles.
const METADATA: u64 = 33;
const PICTURE: u64 = 1;
const SOUND: u64 = 2;
const SUBTITLES: u64 = 17;

/// The parts worth reading in every file, all of them small.
const WANTED: [u32; 4] = [CHAPTERS, INFO, SEEK_HEAD, TRACKS];
/// Only read where they're needed, since a problem in them says nothing about the rest.
const WITH_TAGS: [u32; 2] = [SEEK_HEAD, TAGS];
/// Whatever a result says about its chapters too, or that says nothing about them.
const KEPT_WITH_CHAPTERS: [u32; 9] = [
    CHAPTER_END,
    CHAPTER_ID,
    CHAPTER_NAME,
    CHAPTER_START,
    CHAPTER_TEXT_ID,
    CRC_32,
    EDITION_DEFAULT,
    EDITION_ID,
    PADDING,
];

/// Takes as many bytes as the start of an element for a language.
const BETWEEN_LANGUAGES: &str = "----";

/// How a file refers to others, by an ID that each has.
#[derive(Default)]
pub struct Links {
    pub id: Option<Vec<u8>>,
    pub others: Vec<Vec<u8>>,
}

pub fn describe_video(video: &mut Video, file: &mut (impl Read + Seek)) -> io::Result<()> {
    match describe(video, file) {
        Err(error) if is_damage(&error) => {
            video.description = Description::Damaged;
            Ok(())
        }
        described => described,
    }
}

fn describe(video: &mut Video, file: &mut (impl Read + Seek)) -> io::Result<()> {
    let parts = read_parts(file, &WANTED)?;
    // `ffprobe` leaves out any that start before the one listed before them, and gives a tag's title
    // in place of a chapter's own.
    video.description = if ordinary_chapters(&parts)?.as_ref() != Some(&video.chapters) {
        Description::UnusualChapters
    } else if links(&parts)?.others.is_empty() {
        Description::Ordinary
    } else {
        Description::Linked
    };
    video.title = own_title(&parts)?;
    if video.title.is_none() {
        video.title = title_in_tags(&read_parts(file, &WITH_TAGS)?)?;
    }
    let languages = languages(&parts)?;
    let audio_tracks = video.audio_tracks.iter_mut();
    let subtitle_tracks = video.subtitle_tracks.iter_mut();
    let video_tracks = video.video_tracks.iter_mut();
    for (kind, tracks) in [
        (
            PICTURE,
            Vec::from_iter(video_tracks.map(|track| &mut track.language)),
        ),
        (
            SOUND,
            audio_tracks.map(|track| &mut track.language).collect(),
        ),
        (
            SUBTITLES,
            subtitle_tracks.map(|track| &mut track.language).collect(),
        ),
    ] {
        let found = languages.iter().filter(|(found, _)| *found == kind);
        // `ffprobe` can leave out a track that it doesn't know.
        if found.clone().count() != tracks.len() {
            video.unidentified_tracks += 1;
            continue;
        }
        for (language, (_, found)) in tracks.into_iter().zip(found) {
            language.clone_from(found);
        }
    }
    Ok(())
}

pub fn is_cut_short(file: &mut (impl Read + Seek)) -> io::Result<bool> {
    let length = file.seek(SeekFrom::End(0))?;
    let size = enter_segment(file)?;
    let start = file.stream_position()?;
    Ok(size.is_some_and(|size| start.saturating_add(size) > length))
}

pub fn read_links(file: &mut (impl Read + Seek)) -> io::Result<Links> {
    links(&read_parts(file, &WANTED)?)
}

/// Both forms of a language as one if they differ, since `ffmpeg` can't write the full one apart.
pub fn join_language(language: &Language) -> Option<String> {
    let Language { code, in_full } = language;
    if in_full.is_none() || in_full == code {
        return code.clone();
    }
    let in_full = in_full.as_ref()?;
    let code = code.as_deref().unwrap_or("und");
    Some(format!("{code}{BETWEEN_LANGUAGES}{in_full}"))
}

/// Turns each language that `join_language` wrote into two elements, which take up the same space.
pub fn split_languages(file: &mut (impl Read + Seek + Write)) -> io::Result<()> {
    let element = |id: u32, language: &str| {
        let size = u8::try_from(language.len()).map_err(|_| malformed())?;
        let [_, id @ ..] = id.to_be_bytes();
        Ok::<_, io::Error>([&id[..], &[0x80 | size], language.as_bytes()].concat())
    };
    for mut part in read_parts(file, &WANTED)? {
        if part.id != TRACKS {
            continue;
        }
        let mut has_changed = false;
        for language in part.at_path(&[TRACK, LANGUAGE])? {
            let joined = String::from_utf8_lossy(&part.contents[language.contents]);
            let Some((code, in_full)) = joined.split_once(BETWEEN_LANGUAGES) else {
                continue;
            };
            let both = [
                element(LANGUAGE, code)?,
                element(LANGUAGE_IN_FULL, in_full)?,
            ]
            .concat();
            let place = &mut part.contents[language.whole];
            if place.len() != both.len() {
                return Err(malformed());
            }
            place.copy_from_slice(&both);
            has_changed = true;
        }
        if !has_changed {
            continue;
        }
        if let Some(checksum) = part.at_path(&[CRC_32])?.into_iter().next() {
            let mut crc = Crc::new();
            crc.update(&part.contents[checksum.contents.end..]);
            let new = crc.sum().to_le_bytes();
            let old = part.contents[checksum.contents].first_chunk_mut();
            *old.ok_or_else(malformed)? = new;
        }
        file.seek(SeekFrom::Start(part.start))?;
        file.write_all(&part.contents)?;
    }
    Ok(())
}

/// Finds the kind and language of each track. `ffprobe` can give a tag in place of the language.
fn languages(parts: &[Part]) -> io::Result<Vec<(u64, Language)>> {
    /// What a track is in if it doesn't say.
    const DEFAULT: &[u8] = b"eng";

    let mut languages = Vec::new();
    for part in parts.iter().filter(|part| part.id == TRACKS) {
        for track in part.at_path(&[TRACK])? {
            let details = elements(&part.contents, track.contents)?;
            let find = |id| part.find(&details, id);
            let kind = match find(TRACK_KIND).map_or_default(number) {
                METADATA => SUBTITLES,
                kind => kind,
            };
            let mut language = Language::read(find(LANGUAGE).unwrap_or(DEFAULT));
            if let Some(in_full) = find(LANGUAGE_IN_FULL) {
                language.add_in_full(in_full);
            }
            languages.push((kind, language));
        }
    }
    Ok(languages)
}

fn own_title(parts: &[Part]) -> io::Result<Option<Vec<u8>>> {
    for part in parts.iter().filter(|part| part.id == INFO) {
        for title in part.at_path(&[TITLE])? {
            let title = until_zero(&part.contents[title.contents]);
            if !title.is_empty() {
                return Ok(Some(title.to_owned()));
            }
        }
    }
    Ok(None)
}

/// Reads the title in the tags with the lowest level, since some apps put a file's own below that of
/// its album. A translation only counts if there's nothing else. It's empty if every title is for
/// something else, such as a whole series, which `ffprobe` can give instead.
fn title_in_tags(parts: &[Part]) -> io::Result<Option<Vec<u8>>> {
    let mut titles = Vec::new();
    for part in parts.iter().filter(|part| part.id == TAGS) {
        for tag in part.at_path(&[TAG])? {
            let details = elements(&part.contents, tag.contents)?;
            let level = part.level(&details)?;
            let is_own = level.is_some_and(|level| level <= LEVEL_OF_FILE);
            for detail in details.iter().filter(|detail| detail.id == TAG_DETAIL) {
                let fields = elements(&part.contents, detail.contents.clone())?;
                let name = part.find(&fields, TAG_NAME).map(until_zero);
                let title = part.find(&fields, TAG_TEXT).map(until_zero);
                if name.is_some_and(|name| name.eq_ignore_ascii_case(b"title"))
                    && let Some(title) = title.filter(|title| !title.is_empty())
                {
                    let is_default = part.find(&fields, TAG_IS_DEFAULT);
                    let is_translation = is_default.is_some_and(|flag| number(flag) == 0);
                    titles.push(((!is_own, level, is_translation), title.to_owned()));
                }
            }
        }
    }
    let first = titles.into_iter().min_by_key(|(rank, _)| *rank);
    Ok(first.map(|((is_other, ..), title)| if is_other { Vec::new() } else { title }))
}

/// Reads the names of the chapters, unless a result would lose something about them.
fn ordinary_chapters(parts: &[Part]) -> io::Result<Option<Vec<String>>> {
    let mut editions = 0;
    let mut chapters = Vec::new();
    for part in parts.iter().filter(|part| part.id == CHAPTERS) {
        for edition in part.at_path(&[EDITION])? {
            editions += 1;
            let mut details = elements(&part.contents, edition.contents)?;
            for chapter in details.extract_if(.., |detail| detail.id == CHAPTER) {
                let details = elements(&part.contents, chapter.contents)?;
                if !part.are_kept(&details) {
                    return Ok(None);
                }
                let mut name = Vec::new();
                for display in details.iter().filter(|detail| detail.id == CHAPTER_NAME) {
                    let display = elements(&part.contents, display.contents.clone())?;
                    name.extend(
                        display
                            .into_iter()
                            .filter(|detail| detail.id == CHAPTER_TEXT),
                    );
                }
                chapters.push(match &name[..] {
                    [] => String::new(),
                    [name] => text(&part.contents[name.contents.clone()]),
                    _ => return Ok(None),
                });
            }
            if editions > 1 || !part.are_kept(&details) {
                return Ok(None);
            }
        }
    }
    Ok(Some(chapters))
}

fn links(parts: &[Part]) -> io::Result<Links> {
    let mut links = Links::default();
    for part in parts {
        let mut left = part.at_path(&[])?;
        while let Some(element) = left.pop() {
            let contents = &part.contents[element.contents.clone()];
            match (part.id, element.id) {
                (CHAPTERS, CHAPTER | EDITION) => {
                    left.extend(elements(&part.contents, element.contents)?);
                }
                (CHAPTERS, OTHER_SEGMENT) | (INFO, NEXT_SEGMENT | PREVIOUS_SEGMENT) => {
                    links.others.push(contents.to_owned());
                }
                (INFO, SEGMENT_ID) => links.id = Some(contents.to_owned()),
                _ => {}
            }
        }
    }
    Ok(links)
}

/// One of the parts that a file is made of, such as the list of its tracks.
struct Part {
    contents: Vec<u8>,
    id: u32,
    /// Where its contents start in the file.
    start: u64,
}

impl Part {
    /// Reads the contents of a part whose start has just been read.
    fn read(file: &mut (impl Read + Seek), id: u32, size: Option<u64>) -> io::Result<Self> {
        let size = size
            .filter(|size| *size <= LARGEST_PART)
            .ok_or_else(malformed)?;
        let start = file.stream_position()?;
        let mut contents = Vec::new();
        file.take(size).read_to_end(&mut contents)?;
        if contents.len() as u64 != size {
            return Err(malformed());
        }
        Ok(Self {
            contents,
            id,
            start,
        })
    }

    /// Finds the elements that a path of IDs leads to, or all of those directly in it for no path.
    fn at_path(&self, path: &[u32]) -> io::Result<Vec<Element>> {
        let mut found = elements(&self.contents, 0..self.contents.len())?;
        for (depth, id) in path.iter().enumerate() {
            found.retain(|element| element.id == *id);
            if depth + 1 < path.len() {
                let mut children = Vec::new();
                for parent in found {
                    children.extend(elements(&self.contents, parent.contents)?);
                }
                found = children;
            }
        }
        Ok(found)
    }

    fn find(&self, details: &[Element], id: u32) -> Option<&[u8]> {
        let detail = details.iter().find(|detail| detail.id == id)?;
        Some(&self.contents[detail.contents.clone()])
    }

    /// Reads the level that a tag with these details is for, unless it's only for a part of the file.
    fn level(&self, tag: &[Element]) -> io::Result<Option<u64>> {
        const PARTS_OF_FILE: [u32; 4] = [
            TARGET_ATTACHMENT,
            TARGET_CHAPTER,
            TARGET_EDITION,
            TARGET_TRACK,
        ];

        let mut level = LEVEL_OF_FILE;
        for target in tag.iter().filter(|detail| detail.id == TARGET) {
            let details = elements(&self.contents, target.contents.clone())?;
            let is_part = |detail: &Element| {
                PARTS_OF_FILE.contains(&detail.id)
                    && number(&self.contents[detail.contents.clone()]) != 0
            };
            if details.iter().any(is_part) {
                return Ok(None);
            }
            let given = self.find(&details, TARGET_LEVEL);
            if let Some(given) = given.filter(|given| !given.is_empty()) {
                level = number(given);
            }
        }
        Ok(Some(level))
    }

    /// Whether a result says the same about a chapter or edition with these details.
    fn are_kept(&self, details: &[Element]) -> bool {
        details.iter().all(|detail| {
            let contents = &self.contents[detail.contents.clone()];
            match detail.id {
                CHAPTER_ENABLED => contents.is_empty() || number(contents) == 1,
                CHAPTER_HIDDEN | EDITION_HIDDEN | EDITION_ORDERED => number(contents) == 0,
                id => KEPT_WITH_CHAPTERS.contains(&id),
            }
        })
    }
}

/// Reads the parts that describe a file. An index gives those after its picture and sound, if it has
/// one.
fn read_parts(file: &mut (impl Read + Seek), wanted: &[u32]) -> io::Result<Vec<Part>> {
    let length = file.seek(SeekFrom::End(0))?;
    enter_segment(file)?;
    let segment = file.stream_position()?;
    let mut parts: Vec<Part> = Vec::new();
    while file.stream_position()? < length {
        let (id, size) = read_start(file)?;
        // Without an index, or a size to skip, `ffmpeg` finds nothing after these either.
        let is_indexed = parts.iter().any(|part| part.id == SEEK_HEAD);
        if id == CLUSTER && (is_indexed || size.is_none()) {
            break;
        }
        if wanted.contains(&id) {
            parts.push(Part::read(file, id, size)?);
        } else {
            skip(file, size)?;
        }
    }

    let mut read = 0;
    while let Some(part) = parts.get(read) {
        read += 1;
        if part.id != SEEK_HEAD {
            continue;
        }
        for (id, position) in indexed(part)? {
            if !wanted.contains(&id) {
                continue;
            }
            let position = segment.saturating_add(position);
            // `ffmpeg` reads a file whose tags are missing.
            if position >= length && id != TAGS {
                return Err(malformed());
            }
            file.seek(SeekFrom::Start(position))?;
            // An index can be out of date.
            let Ok((found, size)) = read_start(file) else {
                continue;
            };
            let start = file.stream_position()?;
            if found == id && parts.iter().all(|part| part.start != start) {
                parts.push(Part::read(file, id, size)?);
            }
        }
    }
    Ok(parts)
}

/// Goes to the first part of a file, and gives the size of them all unless it's left open.
fn enter_segment(file: &mut (impl Read + Seek)) -> io::Result<Option<u64>> {
    file.rewind()?;
    loop {
        let (id, size) = read_start(file)?;
        if id == SEGMENT {
            return Ok(size);
        }
        skip(file, size)?;
    }
}

/// Reads which parts an index lists, and where each starts.
fn indexed(index: &Part) -> io::Result<Vec<(u32, u64)>> {
    let mut parts = Vec::new();
    for entry in index.at_path(&[SEEK_ENTRY])? {
        let details = elements(&index.contents, entry.contents)?;
        let find = |id| index.find(&details, id).map(number);
        let id = find(SEEK_ID).and_then(|id| u32::try_from(id).ok());
        parts.extend(id.zip(find(SEEK_POSITION)));
    }
    Ok(parts)
}

struct Element {
    contents: Range<usize>,
    id: u32,
    whole: Range<usize>,
}

fn elements(bytes: &[u8], within: Range<usize>) -> io::Result<Vec<Element>> {
    let mut found = Vec::new();
    let mut start = within.start;
    while start < within.end {
        let mut rest = &bytes[start..within.end];
        let (id, size) = read_start(&mut rest)?;
        let size = size.and_then(|size| usize::try_from(size).ok());
        let size = size.filter(|size| *size <= rest.len());
        let contents = within.end - rest.len();
        let end = contents + size.ok_or_else(malformed)?;
        found.push(Element {
            contents: contents..end,
            id,
            whole: start..end,
        });
        start = end;
    }
    Ok(found)
}

/// Reads an element's ID, and its size unless that's left open, as in a live recording.
fn read_start(file: &mut impl Read) -> io::Result<(u32, Option<u64>)> {
    const LONGEST_ID: u32 = 4;

    let (id, _) = read_number(file, LONGEST_ID)?;
    let id = u32::try_from(id).map_err(|_| malformed())?;
    Ok((id, read_size(file)?))
}

/// Reads the size of an element, unless it's left open.
pub fn read_size(file: &mut impl Read) -> io::Result<Option<u64>> {
    let (size, bits) = read_number(file, LONGEST_NUMBER)?;
    let size = size & !(1 << bits);
    let is_open = size == (1 << bits) - 1;
    Ok((!is_open).then_some(size))
}

/// Reads a number that starts with a mark of how many bytes it has, and gives how many bits come
/// after the mark.
pub fn read_number(file: &mut impl Read, longest: u32) -> io::Result<(u64, u32)> {
    let mut first = [0];
    file.read_exact(&mut first)?;
    let length = first[0].leading_zeros() + 1;
    if length > longest {
        return Err(malformed());
    }
    let mut rest = [0; 7];
    let rest = &mut rest[..length as usize - 1];
    file.read_exact(rest)?;
    Ok((number(&[&first, &*rest].concat()), 7 * length))
}

fn skip(file: &mut impl Seek, size: Option<u64>) -> io::Result<()> {
    let size = size.and_then(|size| i64::try_from(size).ok());
    file.seek_relative(size.ok_or_else(malformed)?)
}

fn number(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0, |number, byte| number << 8 | u64::from(*byte))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(until_zero(bytes)).into_owned()
}

/// Leaves out the zeros that text can end with, which aren't part of it.
fn until_zero(text: &[u8]) -> &[u8] {
    let end = text.iter().position(|byte| *byte == 0);
    &text[..end.unwrap_or(text.len())]
}

fn is_damage(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::InvalidData | ErrorKind::UnexpectedEof
    )
}

fn malformed() -> io::Error {
    let problem = "the size of an element is wrong, or part of the file is missing";
    io::Error::new(ErrorKind::InvalidData, problem)
}
