use std::io::{self, Read, Seek, SeekFrom};

use super::{Dimensions, Features, Image, Motion, Orientation, Range, exif, read_array};

pub const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1A\n";

const CHECKSUM_LENGTH: i64 = 4;
/// Set in the kind of pixels that a PNG has, unless they're grey.
const HAS_COLOURS: u8 = 1 << 1;

pub fn read_exif(reader: &mut (impl Read + Seek)) -> io::Result<Option<Vec<u8>>> {
    reader.seek(SeekFrom::Start(SIGNATURE.len() as u64))?;
    while let Some([l1, l2, l3, l4, kind @ ..]) = read_array::<8>(reader)? {
        let length = u32::from_be_bytes([l1, l2, l3, l4]);
        if kind == *b"eXIf" && length > 0 {
            let mut tiff = Vec::new();
            reader.take(length.into()).read_to_end(&mut tiff)?;
            return Ok(Some(tiff));
        }
        reader.seek_relative(i64::from(length) + CHECKSUM_LENGTH)?;
    }
    Ok(None)
}

pub fn read_kinds(reader: &mut (impl Read + Seek)) -> io::Result<Vec<[u8; 4]>> {
    let mut kinds = Vec::new();
    reader.seek(SeekFrom::Start(SIGNATURE.len() as u64))?;
    while let Some([l1, l2, l3, l4, kind @ ..]) = read_array::<8>(reader)? {
        kinds.push(kind);
        let length = u32::from_be_bytes([l1, l2, l3, l4]);
        reader.seek_relative(i64::from(length) + CHECKSUM_LENGTH)?;
    }
    Ok(kinds)
}

pub fn read_header(reader: &mut (impl Read + Seek)) -> io::Result<Option<Image>> {
    let mut stored = None;
    let mut features = Features::PLAIN;
    let mut frames = 0;
    let mut is_grey = false;
    let mut orientation = Orientation::UPRIGHT;
    let mut reached_pixels = false;

    reader.seek(SeekFrom::Start(SIGNATURE.len() as u64))?;
    while let Some([l1, l2, l3, l4, kind @ ..]) = read_array::<8>(reader)? {
        let length = u32::from_be_bytes([l1, l2, l3, l4]);
        let mut read = 0;
        match &kind {
            b"IEND" => break,
            b"IDAT" => reached_pixels = true,
            b"IHDR" => {
                let Some([w1, w2, w3, w4, h1, h2, h3, h4, bits, kind]) = read_array(reader)? else {
                    break;
                };
                read = 10;
                is_grey = kind & HAS_COLOURS == 0;
                features.bits_per_channel = bits.into();
                stored = Some(Dimensions {
                    height: u32::from_be_bytes([h1, h2, h3, h4]),
                    width: u32::from_be_bytes([w1, w2, w3, w4]),
                });
            }
            b"acTL" if !reached_pixels => {
                let Some(count) = read_array(reader)? else {
                    break;
                };
                read = 4;
                frames = u32::from_be_bytes(count);
            }
            b"cICP" => {
                let Some([_primaries, curve]) = read_array(reader)? else {
                    break;
                };
                read = 2;
                features.range = Range::of_curve(curve.into());
            }
            b"iCCP" => features.has_grey_profile = is_grey,
            b"eXIf" => {
                let mut tiff = Vec::new();
                read = reader
                    .by_ref()
                    .take(length.into())
                    .read_to_end(&mut tiff)?
                    .try_into()
                    .unwrap_or(i64::MAX);
                orientation = exif::orientation(&tiff);
            }
            _ => {}
        }
        reader.seek_relative(i64::from(length) - read + CHECKSUM_LENGTH)?;
    }

    Ok(stored.map(|stored| Image::Png {
        dimensions: stored.displayed(orientation),
        features,
        motion: if frames > 1 {
            Motion::Animated
        } else {
            Motion::Still
        },
        orientation,
    }))
}
