use std::fs::File;
use std::io::{BufReader, ErrorKind};
use std::path::Path;

use png::{DecodeOptions, Decoder, DecodingError, Limits, Reader, Transformations};

use super::{ALPHA, Header, Picture, Pixels, levels_on_srgb_curve};
use crate::scan::{Dimensions, Orientation};

/// Fails if any part of a PNG is damaged or missing. Takes hardly any memory.
pub fn check_png(path: &Path) -> Result<(), DecodingError> {
    let mut reader = open_png(path, Transformations::IDENTITY)?;
    while reader.next_row()?.is_some() {}
    reader.finish()
}

/// Reads every pixel of a PNG as it's stored, without `cjxl` or anything that it uses.
pub fn read_png(path: &Path) -> Result<Picture, DecodingError> {
    let mut reader = open_png(path, Transformations::EXPAND)?;
    let too_large = || DecodingError::IoError(ErrorKind::OutOfMemory.into());
    let length = reader.output_buffer_size().ok_or_else(too_large)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).map_err(|_| too_large())?;
    bytes.resize(length, 0);
    let info = reader.next_frame(&mut bytes)?;

    let largest = match info.bit_depth {
        png::BitDepth::Sixteen => u16::MAX,
        _ => u8::MAX.into(),
    };
    Ok(Picture {
        bytes,
        header: Header {
            bytes_per_pixel: info.color_type.samples() * super::bytes_per_level(largest),
            dimensions: Dimensions {
                height: info.height,
                width: info.width,
            },
            largest,
            length: 0,
        },
    })
}

fn open_png(
    path: &Path,
    transformations: Transformations,
) -> Result<Reader<BufReader<File>>, DecodingError> {
    /// More than one row of any picture that `cjxl` reads takes.
    const MOST_BESIDE_PIXELS: usize = 64 * 1024 * 1024;

    let mut options = DecodeOptions::default();
    options.set_ignore_adler32(false);
    options.set_ignore_iccp_chunk(true);
    options.set_ignore_text_chunk(true);
    options.set_skip_ancillary_crc_failures(false);
    let mut decoder = Decoder::new_with_options(BufReader::new(File::open(path)?), options);
    decoder.set_limits(Limits {
        bytes: MOST_BESIDE_PIXELS,
    });
    decoder.set_transformations(transformations);
    let reader = decoder.read_info()?;
    let palette = reader.info().palette.as_deref().unwrap_or_default();
    if !palette.len().is_multiple_of(3) {
        // `png` panics when it looks up a colour that's cut short.
        return Err(DecodingError::IoError(ErrorKind::InvalidData.into()));
    }
    Ok(reader)
}

/// Tells whether a result has exactly the pixels that it should.
pub struct ExactComparison {
    /// What each level becomes, if the pixels were to be converted.
    curve: Option<Vec<u16>>,
    is_same: bool,
    orientation: Orientation,
    original: Picture,
    result: Pixels,
}

impl ExactComparison {
    /// Takes a gamma in hundred-thousandths, if it was to be converted to sRGB's curve.
    pub fn new(original: Picture, orientation: Orientation, gamma: Option<u32>) -> Self {
        Self {
            curve: gamma.map(|gamma| levels_on_srgb_curve(u16::MAX, gamma)),
            is_same: true,
            orientation,
            original,
            result: Pixels::default(),
        }
    }

    pub fn add(&mut self, bytes: &[u8]) {
        let start = self.result.count;
        let pixels = self.result.add(bytes);
        let Some(header) = &self.result.header else {
            return;
        };
        let stored = self.original.header.dimensions;
        let upright = stored.displayed(self.orientation);
        if header.dimensions != upright || self.result.count > upright.pixels() {
            self.is_same = false;
        }
        if !self.is_same {
            return;
        }
        let width = u64::from(upright.width);
        for (place, pixel) in (start..).zip(pixels.chunks_exact(header.bytes_per_pixel)) {
            let [column, row] = [place % width, place / width]
                .map(|place| u32::try_from(place).expect("it's within a side"));
            let (column, row) = self.orientation.stored_pixel(column, row, stored);
            let mut expected = self.original.pixel(column, row);
            if let Some(curve) = &self.curve {
                for level in &mut expected[..ALPHA] {
                    *level = curve[usize::from(*level)];
                }
            }
            self.is_same &= expected == header.with_every_channel(pixel);
        }
    }

    pub fn is_same(&self) -> bool {
        self.is_same && self.result.dimensions().is_some()
    }
}
