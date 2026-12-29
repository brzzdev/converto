use std::io::{self, ErrorKind, Read, Seek, SeekFrom};

use super::Edits;

const HEADER_LENGTH: u64 = 8;
pub const SOUND: [u8; 4] = *b"soun";

/// What the first box can be in a MOV file from before there were brands.
const UNBRANDED_BOXES: [&[u8]; 6] = [b"free", b"mdat", b"moov", b"pnot", b"skip", b"wide"];

/// The brands of MP4 and MOV video. Photos, music, and raw photos have others.
const VIDEO_BRANDS: [&[u8]; 21] = [
    b"CAEP", b"M4V ", b"M4VH", b"M4VP", b"MSNV", b"XAVC", b"av01", b"avc1", b"caqv", b"dash",
    b"dby1", b"f4v ", b"hev1", b"hvc1", b"mmp4", b"mp41", b"mp42", b"mp71", b"niko", b"pana",
    b"qt  ",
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

/// Finds out how a file's edits change what its tracks play.
pub fn read_edits(file: &mut (impl Read + Seek)) -> io::Result<Edits> {
    for movie in all_of(b"moov", boxes(file)?) {
        let children = boxes_in(file, movie)?;
        if children.iter().any(|child| child.kind == *b"cmov") {
            return Ok(Edits::Unreadable);
        }
        for track in all_of(b"trak", children) {
            if would_lose_edits(file, track)? {
                return Ok(Edits::Special);
            }
        }
    }
    Ok(Edits::Ordinary)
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

pub fn boxes(file: &mut (impl Read + Seek)) -> io::Result<Vec<Mp4Box>> {
    let length = file.seek(SeekFrom::End(0))?;
    boxes_between(file, 0, length)
}

pub fn boxes_in(file: &mut (impl Read + Seek), parent: Mp4Box) -> io::Result<Vec<Mp4Box>> {
    let length = file.seek(SeekFrom::End(0))?;
    let end = parent.end.min(length);
    let mut boxes = boxes_between(file, parent.contents, end)?;
    // One that claims to be longer would take in what follows its parent.
    for found in &mut boxes {
        found.end = found.end.min(end);
    }
    Ok(boxes)
}

fn boxes_between(
    file: &mut (impl Read + Seek),
    mut start: u64,
    end: u64,
) -> io::Result<Vec<Mp4Box>> {
    let mut boxes = Vec::new();
    while end.saturating_sub(start) >= HEADER_LENGTH {
        file.seek(SeekFrom::Start(start))?;
        let [s1, s2, s3, s4, kind @ ..] = read_array::<8>(file)?;
        let size = match u32::from_be_bytes([s1, s2, s3, s4]) {
            0 => end - start,
            1 => match read_array(file) {
                Err(error) if error.kind() == ErrorKind::UnexpectedEof => break,
                size => u64::from_be_bytes(size?),
            },
            size => size.into(),
        };
        if size < HEADER_LENGTH {
            break;
        }
        let found = Mp4Box {
            contents: file.stream_position()?,
            end: start.saturating_add(size),
            kind,
            start,
        };
        boxes.push(found);
        start = found.end;
    }
    Ok(boxes)
}

fn read_array<const N: usize>(file: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}
