use std::io::{self, Read, Seek, SeekFrom};

use super::{Dimensions, Features, Image, Motion, Orientation, Range, exif, read_array};

pub const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1A\n";

const CHECKSUM_LENGTH: i64 = 4;
/// Where the first chunk ends, which every PNG has.
const HEADER_END: usize = 33;
/// Set in the kind of pixels that a PNG has, unless they're grey.
const HAS_COLOURS: u8 = 1 << 1;
/// What the text chunks start with that every result keeps.
const KEPT_KEYWORDS: [&[u8]; 3] = [
    b"Raw profile type exif\0",
    b"Raw profile type xmp\0",
    b"XML:com.adobe.xmp\0",
];
const LONGEST_KEYWORD: u32 = 80;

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

    /// Whether they're sRGB, but described only by a gamma.
    fn are_srgb_by_gamma(&self) -> bool {
        !self.gammas.is_empty()
            && self.gammas.iter().all(|&gamma| is_gamma_of_srgb(gamma))
            && !self.has_profile
            && !self.is_srgb
            && self.numbers.is_empty()
            && !self.has_unusual_coordinates()
    }

    fn has_unusual_coordinates(&self) -> bool {
        const SRGB: [u32; 8] = [
            31_270, 32_900, 64_000, 33_000, 30_000, 60_000, 15_000, 6_000,
        ];
        /// Leaves out the colours of analogue television, which differ by 1,000.
        const TOLERANCE: u32 = 500;
        self.coordinates.iter().any(|coordinates| {
            let (coordinates, _) = coordinates.as_chunks();
            coordinates
                .iter()
                .zip(SRGB)
                .any(|(bytes, usual)| u32::from_be_bytes(*bytes).abs_diff(usual) > TOLERANCE)
        })
    }
}

/// Goes by the difference that `cwebp` ignores.
fn is_gamma_of_srgb(gamma: u32) -> bool {
    const SRGB: u32 = 45_455;
    gamma.abs_diff(SRGB) <= SRGB / 20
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
        is_srgb_by_gamma: colours.are_srgb_by_gamma(),
        motion: if frames > 1 {
            Motion::Animated
        } else {
            Motion::Still
        },
        orientation,
    }))
}
