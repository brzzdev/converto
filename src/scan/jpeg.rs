use std::io::{self, BufRead, ErrorKind, Read, Seek};

use super::{Dimensions, Image, Ink, exif};

pub const SIGNATURE: [u8; 3] = [0xFF, 0xD8, 0xFF];

const APP1: u8 = 0xE1;
const END_OF_IMAGE: u8 = 0xD9;
const EXIF_PREFIX: &[u8] = b"Exif\0\0";
const START_OF_SCAN: u8 = 0xDA;

pub fn read_header(reader: &mut (impl BufRead + Seek)) -> io::Result<Option<Image>> {
    none_if_cut_short(read_segments_before_scan(reader))
}

pub fn reaches_end_marker(reader: &mut (impl BufRead + Seek)) -> io::Result<bool> {
    Ok(none_if_cut_short(skip_to_end_marker(reader).map(Some))?.is_some())
}

fn skip_to_end_marker(reader: &mut (impl BufRead + Seek)) -> io::Result<()> {
    while next_marker(reader)? != END_OF_IMAGE {
        let length = segment_length(reader)?;
        reader.seek_relative(length)?;
    }
    Ok(())
}

fn read_segments_before_scan(reader: &mut (impl BufRead + Seek)) -> io::Result<Option<Image>> {
    let mut exif = None;
    let mut frame = None;
    loop {
        let marker = next_marker(reader)?;
        if marker == END_OF_IMAGE {
            return Ok(None);
        }
        let length = segment_length(reader)?;
        match marker {
            START_OF_SCAN => break,
            APP1 => {
                let mut segment = Vec::new();
                reader
                    .by_ref()
                    .take(length.unsigned_abs())
                    .read_to_end(&mut segment)?;
                if exif.is_none() && segment.starts_with(EXIF_PREFIX) {
                    exif = Some(segment);
                }
            }
            // C4, C8, and CC share the frame headers' range but mean something else.
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                let [_precision, h1, h2, w1, w2, components] = read_array(reader)?;
                reader.seek_relative(length - 6)?;
                frame = Some((
                    Dimensions {
                        height: u16::from_be_bytes([h1, h2]).into(),
                        width: u16::from_be_bytes([w1, w2]).into(),
                    },
                    components,
                ));
            }
            _ => reader.seek_relative(length)?,
        }
    }

    let orientation = exif.and_then(|exif| exif::orientation(&exif[EXIF_PREFIX.len()..]));
    Ok(frame.map(|(stored, components)| Image::Jpeg {
        dimensions: stored.displayed(orientation),
        ink: if components == 4 {
            Ink::Cmyk
        } else {
            Ink::GreyOrColour
        },
    }))
}

/// Finds the next marker that isn't a restart marker, passing over any image data before it.
fn next_marker(reader: &mut impl BufRead) -> io::Result<u8> {
    loop {
        reader.skip_until(0xFF)?;
        let mut byte = 0xFF;
        while byte == 0xFF {
            [byte] = read_array(reader)?;
        }
        match byte {
            // An escaped FF, a reserved marker, restart markers, and the start of the image.
            0x00 | 0x01 | 0xD0..=0xD8 => {}
            marker => return Ok(marker),
        }
    }
}

/// The length of a segment's contents, without the two bytes that give the length itself.
fn segment_length(reader: &mut impl Read) -> io::Result<i64> {
    let length = i64::from(u16::from_be_bytes(read_array(reader)?));
    Ok((length - 2).max(0))
}

fn read_array<const N: usize>(reader: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn none_if_cut_short<T>(result: io::Result<Option<T>>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => Ok(None),
        other => other,
    }
}
