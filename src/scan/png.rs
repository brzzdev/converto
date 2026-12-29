use std::array;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::RangeInclusive;

use super::{
    Coordinates, D65, Dimensions, Features, Image, ImageColours, JxlReading, Motion,
    NAMED_PRIMARIES, NAMED_WHITES, Orientation, Range, are_near, exif, read_array,
};

pub const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1A\n";

const CHECKSUM_LENGTH: i64 = 4;
/// Where the first chunk ends, which every PNG has.
const HEADER_END: usize = 33;
/// Set in the kind of pixels that a PNG has, if each has its own transparency.
const HAS_ALPHA: u8 = 1 << 2;
/// Set in the kind of pixels that a PNG has, unless they're grey.
const HAS_COLOURS: u8 = 1 << 1;
/// What the text chunks start with that every result keeps.
const KEPT_KEYWORDS: [&[u8]; 3] = [
    b"Raw profile type exif\0",
    b"Raw profile type xmp\0",
    b"XML:com.adobe.xmp\0",
];
const LONGEST_KEYWORD: u32 = 80;

const SRGB_GAMMA: u32 = 45_455;

/// Every value that a PNG gives, even where a decoder would ignore a repeated or misplaced one. The
/// coordinates and gammas are in hundred-thousandths.
#[derive(Default)]
struct Colours {
    /// Each is the white point, then the red, green, and blue ones.
    coordinates: Vec<[u8; 32]>,
    gammas: Vec<u32>,
    has_profile: bool,
    is_srgb: bool,
    /// Those that H.273 gives to primary colours and brightness curves.
    numbers: Vec<[u8; 2]>,
}

impl Colours {
    fn change_in_webp(&self, is_grey: bool) -> bool {
        const SRGB_NUMBERS: [u8; 2] = [1, 13];
        // `cwebp` applies a gamma even if a profile or numbers replace it.
        let applies_gamma =
            !self.is_srgb && !self.gammas.iter().all(|&gamma| is_gamma_of_srgb(gamma));
        // macOS writes numbers beside a profile, and they describe the same colours.
        if self.has_profile {
            return is_grey || applies_gamma;
        }
        if !self.numbers.is_empty() {
            return applies_gamma || self.numbers.iter().any(|numbers| *numbers != SRGB_NUMBERS);
        }
        !self.is_srgb && self.has_unusual_coordinates()
    }

    /// Goes by where macOS draws a JPEG XL more than one step out of 255 away from its PNG.
    fn gamma_in_jxl(&self, is_grey: bool) -> JxlReading {
        /// How far from sRGB's a coordinate is before macOS tells them apart.
        const FROM_SRGB_POINT: u32 = 49;
        /// `cjxl` refuses any less, and calls those just above linear.
        const KEPT: RangeInclusive<u32> = 13..=99_899;
        const NAMED_AS_DIGITAL_CINEMA: RangeInclusive<u32> = 38_362..=38_561;
        const READ_AS_1_8: RangeInclusive<u32> = 55_472..=55_712;
        const READ_AS_SRGB: RangeInclusive<u32> = 45_445..=45_464;

        let is_described_otherwise = self.has_profile || self.is_srgb || !self.numbers.is_empty();
        if is_described_otherwise || self.gammas.is_empty() {
            return JxlReading::ReadProperly;
        }
        let coordinates = self.coordinates.first();
        let coordinates = coordinates.map_or(Coordinates::SRGB, split_points);
        let Coordinates { primaries, white } = coordinates;
        if self.gammas.iter().all(|gamma| READ_AS_SRGB.contains(gamma))
            && are_near(&white, &D65, FROM_SRGB_POINT)
            && (is_grey || are_near(&primaries, &Coordinates::SRGB.primaries, FROM_SRGB_POINT))
        {
            return JxlReading::OfSrgb;
        }
        // `cjxl` refuses a PNG with several.
        let &[gamma] = self.gammas.as_slice() else {
            return JxlReading::ReadProperly;
        };

        let name_of_primaries = if is_grey {
            None
        } else {
            points_with_name(NAMED_PRIMARIES, &primaries)
        };
        let name_of_white = points_with_name(NAMED_WHITES, &white);
        let as_named = Coordinates {
            primaries: name_of_primaries.unwrap_or(primaries),
            white: name_of_white.unwrap_or(white),
        };
        // macOS goes by the name of the primary colours alone.
        let ignores_white = name_of_primaries.is_some() && as_named.white != D65;
        let is_kept = coordinates.are_possible() && coordinates.look_the_same_as(&as_named);
        if !is_grey && (ignores_white || !is_kept) {
            return JxlReading::MisreadWithCoordinates;
        }

        let is_read_properly = !KEPT.contains(&gamma)
            || NAMED_AS_DIGITAL_CINEMA.contains(&gamma)
            || READ_AS_1_8.contains(&gamma)
            // Without a name, only the darkest tones of a steep curve change.
            || (gamma > *READ_AS_1_8.end() && name_of_primaries.is_none());
        if is_read_properly {
            return JxlReading::ReadProperly;
        }
        JxlReading::Misread {
            // Grey stays grey, whatever its coordinates.
            coordinates: if is_grey {
                Coordinates::SRGB
            } else {
                coordinates
            },
            gamma,
        }
    }

    /// What `cjxl` goes by. It can describe a gamma as a profile.
    fn described(&self, reading: JxlReading) -> ImageColours {
        if let Some(&[primaries, curve]) = self.numbers.first() {
            return ImageColours::numbered(primaries.into(), curve.into());
        }
        let is_standard = self.is_srgb || self.gammas.is_empty() || reading == JxlReading::OfSrgb;
        if is_standard && !self.has_profile {
            ImageColours::Standard
        } else {
            ImageColours::Profile
        }
    }

    fn has_unusual_coordinates(&self) -> bool {
        /// Leaves out the colours of analogue television, which differ by 1,000.
        const TOLERANCE: u32 = 500;
        self.coordinates.iter().any(|coordinates| {
            let Coordinates { primaries, white } = split_points(coordinates);
            !are_near(&white, &D65, TOLERANCE)
                || !are_near(&primaries, &Coordinates::SRGB.primaries, TOLERANCE)
        })
    }
}

/// Goes by the difference that `cwebp` ignores.
fn is_gamma_of_srgb(gamma: u32) -> bool {
    gamma.abs_diff(SRGB_GAMMA) <= SRGB_GAMMA / 20
}

/// Gives the points that `cjxl` would name, and so use, in place of these.
fn points_with_name<const N: usize>(
    named: [(u32, [u32; N]); 3],
    points: &[u32; N],
) -> Option<[u32; N]> {
    const FARTHEST: u32 = 100;
    let mut named = named.into_iter().map(|(_, named)| named);
    named.find(|named| are_near(points, named, FARTHEST))
}

/// They start with white.
fn split_points(points: &[u8; 32]) -> Coordinates {
    let coordinate = |index: usize| {
        let start = index * 4;
        u32::from_be_bytes(array::from_fn(|byte| points[start + byte]))
    };
    Coordinates {
        primaries: array::from_fn(|index| coordinate(index + 2)),
        white: array::from_fn(coordinate),
    }
}

pub fn mark_as_srgb(png: &mut Vec<u8>) {
    const CHUNK: [u8; 13] = *b"\0\0\0\x01sRGB\0\xAE\xCE\x1C\xE9";
    let end = HEADER_END.min(png.len());
    png.splice(end..end, CHUNK);
}

/// Adds up the chunks that hold metadata every result keeps.
pub fn metadata_size(reader: &mut (impl Read + Seek)) -> io::Result<u64> {
    let mut size = 0;
    reader.seek(SeekFrom::Start(SIGNATURE.len() as u64))?;
    while let Some([l1, l2, l3, l4, kind @ ..]) = read_array::<8>(reader)? {
        let length = u32::from_be_bytes([l1, l2, l3, l4]);
        let mut read = 0;
        let is_kept = match &kind {
            b"IEND" => break,
            b"eXIf" | b"iCCP" => true,
            b"iTXt" | b"tEXt" | b"zTXt" => {
                read = length.min(LONGEST_KEYWORD);
                let mut text = Vec::new();
                reader.take(read.into()).read_to_end(&mut text)?;
                KEPT_KEYWORDS
                    .iter()
                    .any(|keyword| text.starts_with(keyword))
            }
            _ => false,
        };
        if is_kept {
            size += u64::from(length);
        }
        reader.seek_relative(i64::from(length - read) + CHECKSUM_LENGTH)?;
    }
    Ok(size)
}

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
    let mut colours = Colours::default();
    let mut stored = None;
    let mut features = Features::PLAIN;
    let mut frames = 0;
    let mut has_transparency = false;
    let mut is_grey = false;
    let mut jxl_reading = JxlReading::ReadProperly;
    let mut orientation = Orientation::UPRIGHT;
    let mut reached_pixels = false;

    reader.seek(SeekFrom::Start(SIGNATURE.len() as u64))?;
    while let Some([l1, l2, l3, l4, kind @ ..]) = read_array::<8>(reader)? {
        let length = u32::from_be_bytes([l1, l2, l3, l4]);
        let mut read = 0;
        match &kind {
            b"IEND" => break,
            b"IDAT" if !reached_pixels => {
                reached_pixels = true;
                // `cjxl` ignores one that comes later.
                jxl_reading = match colours.gamma_in_jxl(is_grey) {
                    reading if !(is_grey && has_transparency) => reading,
                    reading @ JxlReading::Misread { .. } => reading,
                    reading => JxlReading::Unseen(colours.described(reading)),
                };
            }
            b"IHDR" => {
                let Some([w1, w2, w3, w4, h1, h2, h3, h4, bits, kind]) = read_array(reader)? else {
                    break;
                };
                read = 10;
                has_transparency = kind & HAS_ALPHA != 0;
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
            b"cHRM" => {
                colours.coordinates.extend(read_array(reader)?);
                read = 32;
            }
            b"cICP" => {
                let Some([primaries, curve]) = read_array(reader)? else {
                    break;
                };
                read = 2;
                colours.numbers.push([primaries, curve]);
                features.range = Range::of_curve(curve.into());
            }
            b"gAMA" => {
                let gamma = read_array(reader)?.map(u32::from_be_bytes);
                colours.gammas.extend(gamma);
                read = 4;
            }
            b"iCCP" => colours.has_profile = true,
            b"sRGB" if !reached_pixels => colours.is_srgb = true,
            b"tRNS" if !reached_pixels => has_transparency = true,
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

    features.loses_colours_as_webp = colours.change_in_webp(is_grey);
    Ok(stored.map(|stored| Image::Png {
        dimensions: stored.displayed(orientation),
        features,
        jxl_reading,
        motion: if frames > 1 {
            Motion::Animated
        } else {
            Motion::Still
        },
        orientation,
    }))
}
