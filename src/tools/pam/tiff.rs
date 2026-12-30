use std::fs::File;
use std::io::{BufReader, ErrorKind};
use std::path::Path;

use tiff::decoder::{Decoder, Limits};
use tiff::{ColorType, TiffError, TiffResult};

use super::{Header, Picture, bytes_per_level};
use crate::scan::Dimensions;

/// Reads every pixel of a TIFF as it's stored, without `ffmpeg` or anything that it uses.
pub fn read_tiff(path: &Path) -> TiffResult<Picture> {
    let mut decoder = Decoder::new(BufReader::new(File::open(path)?))?;
    let (width, height) = decoder.dimensions()?;
    let (channels, bits) = match decoder.colortype()? {
        ColorType::Gray(bits) => (1, bits),
        ColorType::RGB(bits) => (3, bits),
        ColorType::RGBA(bits) => (4, bits),
        _ => return Err(TiffError::LimitsExceeded),
    };
    let largest = match bits {
        8 => u8::MAX.into(),
        16 => u16::MAX,
        _ => return Err(TiffError::LimitsExceeded),
    };
    let bytes_per_pixel = channels * bytes_per_level(largest);

    let dimensions = Dimensions { height, width };
    let length = usize::try_from(dimensions.pixels())
        .ok()
        .and_then(|pixels| pixels.checked_mul(bytes_per_pixel))
        .ok_or(TiffError::LimitsExceeded)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| TiffError::IoError(ErrorKind::OutOfMemory.into()))?;
    bytes.resize(length, 0);
    // A scan can be one long strip.
    decoder = decoder.with_limits(Limits::unlimited());
    decoder.read_image_bytes(&mut bytes)?;
    if largest == u16::MAX {
        for level in bytes.as_chunks_mut().0 {
            *level = u16::from_ne_bytes(*level).to_be_bytes();
        }
    }
    Ok(Picture {
        bytes,
        header: Header {
            bytes_per_pixel,
            dimensions,
            largest,
            length: 0,
        },
    })
}
