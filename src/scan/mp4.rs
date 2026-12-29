use std::io::{self, ErrorKind, Read, Seek, SeekFrom};

use super::Description;

const HEADER_LENGTH: u64 = 8;
/// The most that a file can take to describe its tracks. A whole day of video needs less.
pub const LARGEST_MOVIE: u64 = 1 << 28;
/// The length of a version, and of how many boxes follow it.
pub const BEFORE_LIST: u64 = 8;
pub const SOUND: [u8; 4] = *b"soun";

/// What the first box can be in a MOV file from before there were brands.
const UNBRANDED_BOXES: [&[u8]; 6] = [b"free", b"mdat", b"moov", b"pnot", b"skip", b"wide"];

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

/// Whether the last of the picture and sound is missing.
pub fn is_cut_short(file: &mut (impl Read + Seek)) -> io::Result<bool> {
    let length = file.seek(SeekFrom::End(0))?;
    let last = last_box(file)?;
    Ok(last.is_some_and(|last| last.kind == *b"mdat" && last.end > length))
}

/// Finds out whether a file describes its tracks in a way that a result can keep.
pub fn read_description(file: &mut (impl Read + Seek)) -> io::Result<Description> {
    match describe(file) {
        Err(error) if error.kind() == ErrorKind::InvalidData => Ok(Description::Damaged),
        described => described,
    }
}

fn describe(file: &mut (impl Read + Seek)) -> io::Result<Description> {
    let length = file.seek(SeekFrom::End(0))?;
    let found = boxes(file)?;
    let movies: Vec<_> = all_of(b"moov", found.clone()).collect();
    let is_too_large = |movie: &Mp4Box| movie.end - movie.start > LARGEST_MOVIE;
    if movies.is_empty() || movies.iter().any(is_too_large) {
        return Err(malformed());
    }
    let has_mdat = found.iter().any(|found| found.kind == *b"mdat");
    let is_whole = found.last().is_some_and(|last| last.end <= length);
    check_boxes(file, found)?;

    let mut tracks = Vec::new();
    for movie in movies {
        let children = boxes_in(file, movie)?;
        let has = |kind: &[u8; 4]| children.iter().any(|child| child.kind == *kind);
        if has(b"cmov") {
            return Ok(Description::Compressed);
        }
        // `ffmpeg` leaves out the rest of a file in fragments without an error.
        let is_in_fragments = has(b"mvex");
        if is_in_fragments && !(has_mdat && is_whole) {
            return Err(malformed());
        }
        tracks.extend(all_of(b"trak", children));
    }
    for &track in &tracks {
        if is_encrypted(file, track)? {
            return Ok(Description::Encrypted);
        }
    }
    for track in tracks {
        if would_lose_edits(file, track)? {
            return Ok(Description::Edited);
        }
    }
    Ok(Description::Ordinary)
}

/// Fails if any box that describes a track or a tag doesn't fit where it is. `ffmpeg` passes over it
/// and whatever follows it there, mostly without an error.
fn check_boxes(file: &mut (impl Read + Seek), mut unchecked: Vec<Mp4Box>) -> io::Result<()> {
    /// The size of a picture and other details.
    const BEFORE_BOXES_OF_PICTURE: u64 = 78;

    while let Some(parent) = unchecked.pop() {
        let children = match &parent.kind {
            b"edts" | b"ilst" | b"mdia" | b"minf" | b"moof" | b"moov" | b"mvex" | b"stbl"
            | b"traf" | b"trak" | b"tref" | b"udta" => boxes_in(file, parent)?,
            b"meta" => boxes_in_meta(file, parent)?,
            b"keys" | b"stsd" => boxes_in(file, after(parent, BEFORE_LIST))?,
            b"av01" | b"avc1" | b"avc3" | b"dav1" | b"dva1" | b"dvav" | b"dvh1" | b"dvhe"
            | b"hev1" | b"hvc1" | b"mp4v" | b"vp08" | b"vp09" => {
                boxes_in(file, after(parent, BEFORE_BOXES_OF_PICTURE))?
            }
            _ => continue,
        };
        unchecked.extend(children);
    }
    Ok(())
}

/// Whether a track is in a format that only says how to decrypt another. `ffprobe` names the other.
fn is_encrypted(file: &mut (impl Read + Seek), track: Mp4Box) -> io::Result<bool> {
    const APPLE_FORMATS: [[u8; 4]; 2] = [*b"drmi", *b"drms"];

    for list in at_path(file, track, &[b"mdia", b"minf", b"stbl", b"stsd"])? {
        let formats = boxes_in(file, after(list, BEFORE_LIST))?;
        if formats
            .iter()
            .any(|format| format.kind.starts_with(b"enc") || APPLE_FORMATS.contains(&format.kind))
        {
            return Ok(true);
        }
    }
    Ok(false)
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
    if handler(file, track)? != Some(SOUND) {
        return Ok(false);
    }
    let is_delayed = parts.len() < edits.len();
    // An encoder adds a little before the sound, which every file cuts. Apple's adds the most.
    let longest_padding = (ticks_a_second(file, track)? / 10).max(2112);
    let is_cut = parts.iter().any(|part| part.start > longest_padding);
    Ok(parts.len() > 1 || (is_delayed && is_cut))
}

struct Edit {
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
    for list in at_path(file, track, &[b"edts", b"elst"])? {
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

/// How many ticks of a track's own clock are in a second.
fn ticks_a_second(file: &mut (impl Read + Seek), track: Mp4Box) -> io::Result<i64> {
    let Some(header) = at_path(file, track, &[b"mdia", b"mdhd"])?.pop() else {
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
        }
        found = children;
    }
    Ok(found)
}

/// Reads as much of a box as the file has.
pub fn read_contents(file: &mut (impl Read + Seek), found: Mp4Box) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(found.contents))?;
    let mut contents = Vec::new();
    file.take(found.end.saturating_sub(found.contents))
        .read_to_end(&mut contents)?;
    Ok(contents)
}

pub fn all_of(kind: &[u8; 4], boxes: Vec<Mp4Box>) -> impl Iterator<Item = Mp4Box> {
    boxes.into_iter().filter(move |found| found.kind == *kind)
}

/// Finds the last box, passing over anything after it that isn't one.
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
    if boxes.last().is_some_and(|last| last.end > parent.end) {
        return Err(malformed());
    }
    Ok(boxes)
}

/// Finds the boxes in one that starts with a version in an MP4, but not in a MOV.
pub fn boxes_in_meta(file: &mut (impl Read + Seek), meta: Mp4Box) -> io::Result<Vec<Mp4Box>> {
    const VERSION_LENGTH: u64 = 4;

    let children = boxes_in(file, meta);
    if let Ok(children) = &children
        && children.iter().any(|child| child.kind == *b"hdlr")
    {
        return Ok(children.clone());
    }
    boxes_in(file, after(meta, VERSION_LENGTH))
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
}
