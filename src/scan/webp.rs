use std::io::{self, Read, Seek, SeekFrom, Write};

use super::{
    AnimatedWebp, Animation, Compression, Dimensions, Extra, Features, Image, MetadataKind, Motion,
    Orientation, Range, UnclearRotation, exif, icc, read_array, xmp,
};

const LOSSLESS_SIGNATURE: u8 = 0x2F;
const LOSSY_SIGNATURE: [u8; 3] = [0x9D, 0x01, 0x2A];
const HAS_TRANSPARENCY: u8 = 0x10;
/// Clears a frame's part of the canvas before the next one.
const IS_CLEARED: u8 = 1;
/// The size of a picture takes 14 bits a side.
const SIDE_MASK: u32 = 0x3FFF;

pub fn is_signature(start: &[u8]) -> bool {
    start.starts_with(b"RIFF") && start.get(8..12) == Some(b"WEBP")
}

pub fn read_header(reader: &mut (impl Read + Seek)) -> io::Result<Option<Image>> {
    let chunks = read_chunks(reader)?;
    let find = |kind: &[u8; 4]| chunks.iter().find(|chunk| chunk.kind == *kind);

    let (stored, compression, motion) = if find(b"ANMF").is_some() {
        let Some(size) = read_canvas_size(reader, &chunks)? else {
            return Ok(None);
        };
        (size, Compression::PossiblyLossless, Motion::Animated)
    } else if let Some(lossy) = find(b"VP8 ") {
        let Some([_, _, _, s1, s2, s3, w1, w2, h1, h2]) = lossy.read_start(reader)? else {
            return Ok(None);
        };
        if [s1, s2, s3] != LOSSY_SIGNATURE {
            return Ok(None);
        }
        let size = Dimensions {
            height: u32::from_le_bytes([h1, h2, 0, 0]) & SIDE_MASK,
            width: u32::from_le_bytes([w1, w2, 0, 0]) & SIDE_MASK,
        };
        (size, Compression::Lossy, Motion::Still)
    } else if let Some(lossless) = find(b"VP8L") {
        let Some([LOSSLESS_SIGNATURE, s1, s2, s3, s4]) = lossless.read_start(reader)? else {
            return Ok(None);
        };
        let size = u32::from_le_bytes([s1, s2, s3, s4]);
        let size = Dimensions {
            height: (size >> 14 & SIDE_MASK) + 1,
            width: (size & SIDE_MASK) + 1,
        };
        (size, Compression::PossiblyLossless, Motion::Still)
    } else {
        return Ok(None);
    };

    let mut orientation = None;
    if let Some(chunk) = find(b"EXIF") {
        let contents = chunk.read(reader)?;
        let tiff = without_prefix(&contents);
        orientation = exif::has_orientation(tiff).then(|| exif::orientation(tiff));
    }
    let mut features = Features::PLAIN;
    if let Some(chunk) = find(b"ICCP") {
        let profile = chunk.read(reader)?;
        features.range = Range::of_profile(&profile);
        features.extra = icc::is_damaged(&profile).then_some(Extra::DamagedProfile);
        features.has_risky_profile = icc::is_risky_beside_rgb(&profile);
    }
    if orientation.is_none() {
        for chunk in chunks.iter().filter(|chunk| chunk.kind == *b"XMP ") {
            if xmp::orientation(&chunk.read(reader)?) != Some(Orientation::UPRIGHT) {
                features.extra = Some(Extra::UnclearRotation);
            }
        }
    }
    let orientation = orientation.unwrap_or(Orientation::UPRIGHT);
    Ok(Some(Image::WebP {
        compression,
        dimensions: stored.displayed(orientation),
        features,
        motion,
        orientation,
    }))
}

pub fn read_animation(reader: &mut (impl Read + Seek)) -> io::Result<Option<AnimatedWebp>> {
    let chunks = read_chunks(reader)?;
    let Some(dimensions) = read_canvas_size(reader, &chunks)? else {
        return Ok(None);
    };
    let Some(settings) = chunks.iter().find(|chunk| chunk.kind == *b"ANIM") else {
        return Ok(None);
    };
    let Some([_, _, _, _, p1, p2]) = settings.read_start(reader)? else {
        return Ok(None);
    };

    let mut frames = Vec::new();
    let mut frame_sizes = Vec::new();
    for chunk in chunks.iter().filter(|chunk| chunk.kind == *b"ANMF") {
        let Some(start) = chunk.read_start(reader)? else {
            return Ok(None);
        };
        let [_, _, _, _, _, _, w1, w2, w3, h1, h2, h3, d1, d2, d3] = start;
        frames.push(u32::from_le_bytes([d1, d2, d3, 0]));
        frame_sizes.push(size_in_animation([w1, w2, w3], [h1, h2, h3]));
    }
    if frames.is_empty() {
        return Ok(None);
    }
    Ok(Some(AnimatedWebp {
        animation: Animation {
            frames,
            plays: u16::from_le_bytes([p1, p2]),
        },
        dimensions,
        frame_sizes,
    }))
}

fn read_canvas_size(
    reader: &mut (impl Read + Seek),
    chunks: &[Chunk],
) -> io::Result<Option<Dimensions>> {
    let Some(canvas) = chunks.iter().find(|chunk| chunk.kind == *b"VP8X") else {
        return Ok(None);
    };
    let start = canvas.read_start(reader)?;
    Ok(start
        .map(|[_, _, _, _, w1, w2, w3, h1, h2, h3]| size_in_animation([w1, w2, w3], [h1, h2, h3])))
}

/// Animations store each side as one less than it is.
fn size_in_animation([w1, w2, w3]: [u8; 3], [h1, h2, h3]: [u8; 3]) -> Dimensions {
    Dimensions {
        height: u32::from_le_bytes([h1, h2, h3, 0]) + 1,
        width: u32::from_le_bytes([w1, w2, w3, 0]) + 1,
    }
}

pub fn read_metadata(reader: &mut (impl Read + Seek)) -> io::Result<Vec<(MetadataKind, Vec<u8>)>> {
    let mut found = Vec::new();
    for chunk in read_chunks(reader)? {
        let kind = match &chunk.kind {
            b"EXIF" => MetadataKind::Exif,
            b"ICCP" => MetadataKind::ColourProfile,
            b"XMP " => MetadataKind::Xmp,
            _ => continue,
        };
        let mut contents = chunk.read(reader)?;
        if kind == MetadataKind::Exif {
            contents = without_prefix(&contents).to_vec();
        }
        if !contents.is_empty() {
            found.push((kind, contents));
        }
    }
    Ok(found)
}

pub fn reset_orientation(
    file: &mut (impl Read + Seek + Write),
) -> io::Result<Result<(), UnclearRotation>> {
    for chunk in read_chunks(file)? {
        if ![*b"EXIF", *b"XMP "].contains(&chunk.kind) {
            continue;
        }
        let mut contents = chunk.read(file)?;
        if chunk.kind == *b"EXIF" {
            let tiff = contents.len() - without_prefix(&contents).len();
            exif::reset_orientation(&mut contents[tiff..]);
        } else {
            let reset = xmp::reset_orientation(&mut contents);
            if reset.is_err() {
                return Ok(reset);
            }
        }
        file.seek(SeekFrom::Start(chunk.start))?;
        file.write_all(&contents)?;
    }
    Ok(Ok(()))
}

/// Without this, macOS draws the bare canvas black. `gif2webp` looks only at the pixels in each frame.
pub fn mark_bare_canvas(file: &mut (impl Read + Seek + Write)) -> io::Result<()> {
    let chunks = read_chunks(file)?;
    let Some(header) = chunks.iter().find(|chunk| chunk.kind == *b"VP8X") else {
        return Ok(());
    };
    let (Some([flags]), Some(canvas)) =
        (header.read_start(file)?, read_canvas_size(file, &chunks)?)
    else {
        return Ok(());
    };
    if !shows_bare_canvas(file, &chunks, canvas)? {
        return Ok(());
    }
    file.seek(SeekFrom::Start(header.start))?;
    file.write_all(&[flags | HAS_TRANSPARENCY])
}

/// Whether any of an animation's canvas is left bare beside or between its frames, whatever their own
/// pixels are.
fn shows_bare_canvas(
    reader: &mut (impl Read + Seek),
    chunks: &[Chunk],
    canvas: Dimensions,
) -> io::Result<bool> {
    let mut bare = Some(Area {
        left: 0,
        size: canvas,
        top: 0,
    });
    for chunk in chunks.iter().filter(|chunk| chunk.kind == *b"ANMF") {
        let Some(start) = chunk.read_start::<16>(reader)? else {
            return Ok(false);
        };
        let number_at =
            |place| u32::from_le_bytes([start[place], start[place + 1], start[place + 2], 0]);
        let frame = Area {
            left: number_at(0) * 2,
            size: Dimensions {
                height: number_at(9) + 1,
                width: number_at(6) + 1,
            },
            top: number_at(3) * 2,
        };
        if bare.is_some_and(|bare| !frame.covers(bare)) {
            return Ok(true);
        }
        bare = (start[15] & IS_CLEARED != 0).then_some(frame);
    }
    Ok(false)
}

#[derive(Clone, Copy)]
struct Area {
    left: u32,
    size: Dimensions,
    top: u32,
}

impl Area {
    const fn covers(self, other: Self) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.left + self.size.width >= other.left + other.size.width
            && self.top + self.size.height >= other.top + other.size.height
    }
}

fn without_prefix(exif: &[u8]) -> &[u8] {
    exif.strip_prefix(exif::PREFIX).unwrap_or(exif)
}

struct Chunk {
    kind: [u8; 4],
    length: u32,
    start: u64,
}

impl Chunk {
    fn read(&self, reader: &mut (impl Read + Seek)) -> io::Result<Vec<u8>> {
        reader.seek(SeekFrom::Start(self.start))?;
        let mut contents = Vec::new();
        reader
            .take(self.length.into())
            .read_to_end(&mut contents)
            .map(|_| contents)
    }

    fn read_start<const N: usize>(
        &self,
        reader: &mut (impl Read + Seek),
    ) -> io::Result<Option<[u8; N]>> {
        reader.seek(SeekFrom::Start(self.start))?;
        read_array(reader)
    }
}

fn read_chunks(reader: &mut (impl Read + Seek)) -> io::Result<Vec<Chunk>> {
    let mut chunks = Vec::new();
    reader.rewind()?;
    let Some([_, _, _, _, l1, l2, l3, l4, _, _, _, _]) = read_array(reader)? else {
        return Ok(chunks);
    };
    let end = 8 + u64::from(u32::from_le_bytes([l1, l2, l3, l4]));

    let mut start = 12;
    while start < end {
        let Some([k1, k2, k3, k4, length @ ..]) = read_array::<8>(reader)? else {
            break;
        };
        let length = u32::from_le_bytes(length);
        chunks.push(Chunk {
            kind: [k1, k2, k3, k4],
            length,
            start: start + 8,
        });
        start += 8 + u64::from(length).next_multiple_of(2);
        reader.seek(SeekFrom::Start(start))?;
    }
    Ok(chunks)
}
