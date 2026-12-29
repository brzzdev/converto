use std::io::{self, Read, Seek, SeekFrom};

use super::{Compression, Dimensions, Image, MetadataKind, Motion, Orientation, exif, read_array};

const EXIF_PREFIX: &[u8] = b"Exif\0\0";
const LOSSLESS_SIGNATURE: u8 = 0x2F;
const LOSSY_SIGNATURE: [u8; 3] = [0x9D, 0x01, 0x2A];
/// The size of a picture takes 14 bits a side.
const SIDE_MASK: u32 = 0x3FFF;

pub fn is_signature(start: &[u8]) -> bool {
    start.starts_with(b"RIFF") && start.get(8..12) == Some(b"WEBP")
}

pub fn read_header(reader: &mut (impl Read + Seek)) -> io::Result<Option<Image>> {
    let chunks = read_chunks(reader)?;
    let find = |kind: &[u8; 4]| chunks.iter().find(|chunk| chunk.kind == *kind);

    let (stored, compression, motion) = if find(b"ANMF").is_some() {
        let Some(canvas) = find(b"VP8X") else {
            return Ok(None);
        };
        let Some([_, _, _, _, w1, w2, w3, h1, h2, h3]) = canvas.read_start(reader)? else {
            return Ok(None);
        };
        let size = Dimensions {
            height: u32::from_le_bytes([h1, h2, h3, 0]) + 1,
            width: u32::from_le_bytes([w1, w2, w3, 0]) + 1,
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

    let orientation = match find(b"EXIF") {
        Some(chunk) => exif::orientation(without_prefix(&chunk.read(reader)?)),
        None => Orientation::UPRIGHT,
    };
    Ok(Some(Image::WebP {
        compression,
        dimensions: stored.displayed(orientation),
        motion,
        orientation,
    }))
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

/// Some encoders keep the prefix that marks EXIF data in a JPEG.
fn without_prefix(exif: &[u8]) -> &[u8] {
    exif.strip_prefix(EXIF_PREFIX).unwrap_or(exif)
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
