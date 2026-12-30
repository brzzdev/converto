use std::io::{self, Read, Seek, SeekFrom};

use super::exif::{self, ByteOrder};
use super::{BmpProblem, Contents, Dimensions, Image};

/// Every length that the second header can have.
const HEADER_LENGTHS: [u32; 8] = [12, 16, 40, 52, 56, 64, 108, 124];
/// Those that start with the same fields, and that `ffmpeg` reads.
const USUAL_HEADER_LENGTHS: [usize; 4] = [
    SHORT_HEADER,
    HEADER_WITH_MASKS,
    HEADER_WITH_COLOURS,
    LONGEST_HEADER,
];
const SHORT_HEADER: usize = 40;
const HEADER_WITH_MASKS: usize = 56;
const HEADER_WITH_COLOURS: usize = 108;
const LONGEST_HEADER: usize = 124;

/// Where each field starts in the file.
const FILE_SIZE: usize = 2;
const PIXELS_START: usize = 10;
const SECOND_HEADER: usize = 14;
const WIDTH: usize = 18;
const HEIGHT: usize = 22;
const PLANES: usize = 26;
const BITS_PER_PIXEL: usize = 28;
const COMPRESSION: usize = 30;
const PIXELS_LENGTH: usize = 34;
const HORIZONTAL_RESOLUTION: usize = 38;
const VERTICAL_RESOLUTION: usize = 42;
const COLOURS_USED: usize = 46;
const COLOUR_MASKS: usize = 54;
const OPACITY_MASK: usize = 66;
const COLOUR_SPACE: usize = 70;
const CALIBRATION_END: usize = 122;

/// How many bytes each colour of a palette takes.
const COLOUR_LENGTH: usize = 4;
/// Far more than any scanner has, and few enough to give per inch as a fraction.
const MOST_PER_METRE: u32 = 10_000_000;

/// An ordinary BMP, with every part of it inside the file.
pub struct Bmp {
    pub channels: Channels,
    pub dimensions: Dimensions,
    pub pixels_start: u64,
    /// How many bytes each row takes, with the unused ones at its end.
    pub row_length: u32,
    pub rows: Rows,
    /// In pixels per metre, across and down.
    resolution: Option<[u32; 2]>,
}

pub enum Channels {
    /// Which of these colours each pixel has, in this many bits.
    Palette {
        bits: u32,
        colours: Vec<[u8; 3]>,
    },
    Rgb,
    RgbWithOpacity,
    /// With a byte after each colour that means nothing.
    RgbWithSpare,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rows {
    FirstRowFirst,
    LastRowFirst,
}

pub fn is_signature(header: &[u8]) -> bool {
    let length = ByteOrder::Little.read_u32(header, SECOND_HEADER);
    header.starts_with(b"BM") && length.is_some_and(|length| HEADER_LENGTHS.contains(&length))
}

pub fn read_header(file: &mut (impl Read + Seek)) -> io::Result<Contents> {
    Ok(match read(file)? {
        Err(problem) => Contents::UnsuitableBmp(problem),
        Ok(bmp) => Contents::Image(Image::Bmp {
            dimensions: bmp.dimensions,
            has_opacity: matches!(bmp.channels, Channels::RgbWithOpacity),
        }),
    })
}

pub fn read(file: &mut (impl Read + Seek)) -> io::Result<Result<Bmp, BmpProblem>> {
    const LONGEST_PALETTE: usize = 256 * COLOUR_LENGTH;

    let file_length = file.seek(SeekFrom::End(0))?;
    file.rewind()?;
    let mut start = Vec::new();
    file.take((SECOND_HEADER + LONGEST_HEADER + LONGEST_PALETTE) as u64)
        .read_to_end(&mut start)?;
    Ok(parse(&start, file_length))
}

/// Gives what a result has no other place for as EXIF data.
pub fn read_exif(file: &mut (impl Read + Seek)) -> io::Result<Result<Option<Vec<u8>>, BmpProblem>> {
    let bmp = read(file)?;
    Ok(bmp.map(|bmp| bmp.resolution.map(exif::with_resolution)))
}

/// Accepts only what's known to be decoded exactly.
fn parse(start: &[u8], file_length: u64) -> Result<Bmp, BmpProblem> {
    let fields = Fields(start);
    let header_end = fields.check_header(file_length)?;
    let bits = fields.short(BITS_PER_PIXEL)?.into();
    let (channels, details_end) = fields.channels(bits, header_end)?;

    let height = fields.long(HEIGHT)?.cast_signed();
    let width = fields.long(WIDTH)?.cast_signed();
    require(height != 0 && width > 0, BmpProblem::Unusual)?;
    let dimensions = Dimensions {
        height: height.unsigned_abs(),
        width: width.unsigned_abs(),
    };
    require(dimensions.fit_in_ffmpeg(), BmpProblem::TooLarge)?;

    let row_length = (dimensions.width * bits).div_ceil(32) * 4;
    let pixels_length = u64::from(row_length) * u64::from(dimensions.height);
    let pixels_start = u64::from(fields.long(PIXELS_START)?);
    let pixels_end = pixels_start + pixels_length;
    // Some programs leave this as 0.
    let said_length = u64::from(fields.long(PIXELS_LENGTH)?);
    let last_end = pixels_end.max(pixels_start + said_length);
    require(last_end <= file_length, BmpProblem::CutShort)?;
    let before_pixels = pixels_start.checked_sub(details_end as u64);
    let unused = before_pixels.ok_or(BmpProblem::Unusual)? + (file_length - pixels_end);
    // There would be room for another picture.
    require(unused < pixels_length, BmpProblem::Unusual)?;

    Ok(Bmp {
        channels,
        dimensions,
        pixels_start,
        resolution: fields.resolution()?,
        row_length,
        rows: if height > 0 {
            Rows::LastRowFirst
        } else {
            Rows::FirstRowFirst
        },
    })
}

fn require(is_met: bool, problem: BmpProblem) -> Result<(), BmpProblem> {
    if is_met { Ok(()) } else { Err(problem) }
}

/// The start of a file, which holds everything but the pixels.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn short(&self, place: usize) -> Result<u16, BmpProblem> {
        let number = ByteOrder::Little.read_u16(self.0, place);
        number.ok_or(BmpProblem::CutShort)
    }

    fn long(&self, place: usize) -> Result<u32, BmpProblem> {
        let number = ByteOrder::Little.read_u32(self.0, place);
        number.ok_or(BmpProblem::CutShort)
    }

    /// Gives where the second header ends.
    fn check_header(&self, file_length: u64) -> Result<usize, BmpProblem> {
        let length = self.long(SECOND_HEADER)? as usize;
        let is_usual = USUAL_HEADER_LENGTHS.contains(&length);
        require(is_usual, BmpProblem::Unusual)?;
        let end = SECOND_HEADER + length;
        require(self.0.len() >= end, BmpProblem::CutShort)?;
        let said_length = u64::from(self.long(FILE_SIZE)?);
        require(file_length >= said_length, BmpProblem::CutShort)?;
        // `ffmpeg` would take any more for another picture.
        require(file_length == said_length, BmpProblem::Unusual)?;
        require(self.short(PLANES)? == 1, BmpProblem::Unusual)?;
        let has_colour_space = length >= HEADER_WITH_COLOURS;
        require(
            !has_colour_space || self.has_usual_colours()?,
            BmpProblem::ColourDetails,
        )?;
        Ok(end)
    }

    /// Whether they're sRGB, or not described at all.
    fn has_usual_colours(&self) -> Result<bool, BmpProblem> {
        const CALIBRATED: u32 = 0;
        const SRGB: u32 = u32::from_be_bytes(*b"sRGB");
        const USUAL_FOR_WINDOWS: u32 = u32::from_be_bytes(*b"Win ");

        Ok(match self.long(COLOUR_SPACE)? {
            CALIBRATED => {
                let numbers = &self.0[COLOUR_SPACE..CALIBRATION_END];
                numbers.iter().all(|&byte| byte == 0)
            }
            space => [SRGB, USUAL_FOR_WINDOWS].contains(&space),
        })
    }

    /// Gives where the masks or palette end too.
    fn channels(&self, bits: u32, header_end: usize) -> Result<(Channels, usize), BmpProblem> {
        const UNCOMPRESSED: u32 = 0;
        const MASKS: u32 = 3;
        const RED_GREEN_AND_BLUE: [u32; 3] = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF];
        const LAST_BYTE: u32 = 0xFF00_0000;

        let compression = self.long(COMPRESSION)?;
        let is_known = [UNCOMPRESSED, MASKS].contains(&compression);
        require(is_known, BmpProblem::Compression)?;
        // Even without a palette, there can be colours that suit an old screen.
        let suggestions_length = self.long(COLOURS_USED)? as usize * COLOUR_LENGTH;
        Ok(match (bits, compression) {
            (1 | 4 | 8, UNCOMPRESSED) => {
                let colours = self.palette(bits, header_end)?;
                let end = header_end + colours.len() * COLOUR_LENGTH;
                (Channels::Palette { bits, colours }, end)
            }
            (16, _) => return Err(BmpProblem::SixteenBits),
            (24, UNCOMPRESSED) => (Channels::Rgb, header_end + suggestions_length),
            (32, UNCOMPRESSED) => (Channels::RgbWithSpare, header_end + suggestions_length),
            (32, MASKS) => {
                for (place, mask) in (COLOUR_MASKS..).step_by(4).zip(RED_GREEN_AND_BLUE) {
                    require(self.long(place)? == mask, BmpProblem::Unusual)?;
                }
                if header_end < OPACITY_MASK {
                    return Ok((Channels::RgbWithSpare, OPACITY_MASK + suggestions_length));
                }
                let channels = match self.long(OPACITY_MASK)? {
                    0 => Channels::RgbWithSpare,
                    LAST_BYTE => Channels::RgbWithOpacity,
                    _ => return Err(BmpProblem::Unusual),
                };
                (channels, header_end + suggestions_length)
            }
            _ => return Err(BmpProblem::Unusual),
        })
    }

    fn palette(&self, bits: u32, start: usize) -> Result<Vec<[u8; 3]>, BmpProblem> {
        let most = 1 << bits;
        let count = match self.long(COLOURS_USED)? {
            0 => most,
            count => count,
        };
        require(count <= most, BmpProblem::Unusual)?;
        let end = start + count as usize * COLOUR_LENGTH;
        let colours = self.0.get(start..end).ok_or(BmpProblem::CutShort)?;
        let (colours, _) = colours.as_chunks::<COLOUR_LENGTH>();
        let colours = colours
            .iter()
            .map(|&[blue, green, red, _]| [red, green, blue]);
        Ok(colours.collect())
    }

    fn resolution(&self) -> Result<Option<[u32; 2]>, BmpProblem> {
        let resolution = [
            self.long(HORIZONTAL_RESOLUTION)?,
            self.long(VERTICAL_RESOLUTION)?,
        ];
        if resolution == [0, 0] {
            return Ok(None);
        }
        let is_usual = |per_metre| (1..=MOST_PER_METRE).contains(per_metre);
        require(resolution.iter().all(is_usual), BmpProblem::Unusual)?;
        Ok(Some(resolution))
    }
}
