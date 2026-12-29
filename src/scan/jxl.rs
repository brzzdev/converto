use std::io::{self, Read, Seek, SeekFrom};
use std::ops;

use super::{
    Compression, Dimensions, Extra, Features, Image, Motion, Orientation, Range, read_array,
};

const CODESTREAM_SIGNATURE: [u8; 2] = [0xFF, 0x0A];
const CONTAINER_SIGNATURE: [u8; 12] = *b"\0\0\0\x0CJXL \r\n\x87\n";

/// More than the fields before a picture's colours take, unless it has thousands of channels.
const LONGEST_HEADER: u64 = 64 * 1024;

const PART_NUMBER_LENGTH: u64 = 4;

/// Box lengths that mean something else.
const TO_END_OF_FILE: u32 = 0;
const LONG: u32 = 1;

const ALPHA: u32 = 0;
const SPOT_COLOUR: u32 = 2;
const COLOUR_FILTER: u32 = 5;

/// Whole numbers need about this many bits to hold what a floating-point number of any size can.
const FLOATING_POINT: u32 = 32;

const GREY: u32 = 1;
const SRGB_CURVE: u32 = 13;
/// As close to sRGB's curve as a gamma can be, in ten-millionths.
const SRGB_GAMMA: u32 = 4_545_455;
const XYB: u32 = 2;

/// Marks a white point or primary colours given as coordinates instead of by name.
const CUSTOM: u32 = 2;

pub fn is_signature(start: &[u8]) -> bool {
    start.starts_with(&CODESTREAM_SIGNATURE) || start.starts_with(&CONTAINER_SIGNATURE)
}

pub fn read_header(reader: &mut (impl Read + Seek)) -> io::Result<Option<Image>> {
    let boxes = read_boxes(reader)?;
    Ok(boxes
        .codestream
        .strip_prefix(&CODESTREAM_SIGNATURE)
        .and_then(|header| Bits::new(header).image(&boxes)))
}

/// Adds up the boxes that hold metadata every result keeps.
pub fn metadata_size(reader: &mut (impl Read + Seek)) -> io::Result<u64> {
    Ok(read_boxes(reader)?.metadata_size)
}

/// Reads the first two packets of XMP. There should be only one. Each comes without its contents if
/// it's compressed.
pub fn read_xmp(reader: &mut (impl Read + Seek)) -> io::Result<Vec<Option<Vec<u8>>>> {
    let boxes = read_boxes(reader)?;
    let mut packets = Vec::new();
    for place in boxes.xmp {
        let Some(place) = place else {
            packets.push(None);
            continue;
        };
        let mut packet = Vec::new();
        reader.seek(SeekFrom::Start(place.start))?;
        reader
            .by_ref()
            .take(place.end - place.start)
            .read_to_end(&mut packet)?;
        packets.push(Some(packet));
    }
    Ok(packets)
}

/// Adds a box of XMP just after those that have to come first. Gives nothing if it isn't a container.
pub fn with_xmp(mut file: Vec<u8>, xmp: &[u8]) -> Option<Vec<u8>> {
    const COME_FIRST: [&[u8; 4]; 3] = [b"JXL ", b"ftyp", b"jxll"];
    const HEADER_LENGTH: usize = 8;

    if !file.starts_with(&CONTAINER_SIGNATURE) {
        return None;
    }
    let mut start = 0;
    let mut kind = file.get(4..HEADER_LENGTH)?;
    while COME_FIRST.iter().any(|first| *first == kind) {
        let length = u32::from_be_bytes(*file.get(start..)?.first_chunk()?);
        start += (length as usize).max(HEADER_LENGTH);
        kind = file.get(start + 4..start + HEADER_LENGTH)?;
    }
    let length = u32::try_from(HEADER_LENGTH + xmp.len()).ok()?;
    let xmp = [&length.to_be_bytes(), &b"xml "[..], xmp].concat();
    file.splice(start..start, xmp);
    Some(file)
}

/// What a container holds. A file can also be a codestream with no container around it.
#[derive(Default)]
struct Boxes {
    /// The start of the codestream, which can be whole or in several parts.
    codestream: Vec<u8>,
    has_gain_map: bool,
    has_restorable_jpeg: bool,
    metadata_size: u64,
    /// Where the first two packets of XMP are, or nothing for one that's compressed.
    xmp: Vec<Option<ops::Range<u64>>>,
}

fn read_boxes(reader: &mut (impl Read + Seek)) -> io::Result<Boxes> {
    let mut boxes = Boxes::default();
    let is_bare = read_array(reader)? == Some(CODESTREAM_SIGNATURE);
    if is_bare {
        reader.rewind()?;
        reader
            .take(LONGEST_HEADER)
            .read_to_end(&mut boxes.codestream)?;
        return Ok(boxes);
    }

    let file_end = reader.seek(SeekFrom::End(0))?;
    let mut start = 0;
    while start < file_end {
        reader.seek(SeekFrom::Start(start))?;
        let Some([s1, s2, s3, s4, mut kind @ ..]) = read_array::<8>(reader)? else {
            break;
        };
        let mut contents = start + 8;
        let end = match u32::from_be_bytes([s1, s2, s3, s4]) {
            TO_END_OF_FILE => file_end,
            LONG => {
                let Some(length) = read_array(reader)? else {
                    break;
                };
                contents += 8;
                start.saturating_add(u64::from_be_bytes(length))
            }
            length => start + u64::from(length),
        };
        let is_compressed = kind == *b"brob";
        if is_compressed {
            // A compressed box starts with the kind it had before.
            kind = read_array(reader)?.unwrap_or(kind);
        }
        if kind == *b"jxlp" {
            contents += PART_NUMBER_LENGTH;
        }
        // A box can't be shorter than its own header.
        if end < contents {
            break;
        }
        if kind == *b"xml " && boxes.xmp.len() < 2 {
            boxes.xmp.push((!is_compressed).then_some(contents..end));
        }
        match &kind {
            b"Exif" | b"xml " => boxes.metadata_size += end - contents,
            b"jbrd" => boxes.has_restorable_jpeg = true,
            b"jhgm" => boxes.has_gain_map = true,
            b"jxlc" | b"jxlp" => {
                reader.seek(SeekFrom::Start(contents))?;
                let missing = LONGEST_HEADER - boxes.codestream.len() as u64;
                reader
                    .by_ref()
                    .take(missing.min(end - contents))
                    .read_to_end(&mut boxes.codestream)?;
            }
            _ => {}
        }
        start = end;
    }
    Ok(boxes)
}

/// Reads fields from the lowest bit of each byte up, as the JPEG XL codestream packs them.
struct Bits<'a> {
    bytes: &'a [u8],
    position: usize,
}

struct Colours {
    compression: Compression,
    features: Features,
}

struct ExtraChannel {
    bits: u32,
    kind: u32,
}

/// A number stored as an offset and the bits to add to it.
type Choice = (u32, u32);

const ANY_SIDE: [Choice; 4] = [(1, 9), (1, 13), (1, 18), (1, 30)];
const COORDINATE: [Choice; 4] = [(0, 19), (524_288, 19), (1_048_576, 20), (2_097_152, 21)];
const FLOATING_POINT_BITS: [Choice; 4] = [(32, 0), (16, 0), (24, 0), (1, 6)];
const INTEGER_BITS: [Choice; 4] = [(8, 0), (10, 0), (12, 0), (1, 6)];
const NAMED: [Choice; 4] = [(0, 0), (1, 0), (2, 4), (18, 6)];
const PREVIEW_SIDE: [Choice; 4] = [(1, 6), (65, 8), (321, 10), (1345, 12)];
const PREVIEW_SIDE_IN_BLOCKS: [Choice; 4] = [(16, 0), (32, 0), (1, 5), (33, 9)];

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn number(&mut self, bits: u32) -> Option<u32> {
        let mut number = 0;
        for index in 0..bits {
            let byte = self.bytes.get(self.position / 8)?;
            number |= u32::from(byte >> (self.position % 8) & 1) << index;
            self.position += 1;
        }
        Some(number)
    }

    fn flag(&mut self) -> Option<bool> {
        self.number(1).map(|bit| bit == 1)
    }

    fn one_of(&mut self, choices: [Choice; 4]) -> Option<u32> {
        let (offset, bits) = choices[self.number(2)? as usize];
        self.number(bits).map(|number| offset + number)
    }

    fn image(&mut self, boxes: &Boxes) -> Option<Image> {
        let stored = self.size()?;
        let mut colours = Colours {
            compression: Compression::Lossy,
            features: Features::PLAIN,
        };
        let mut orientation = Orientation::UPRIGHT;
        let mut motion = Motion::Still;

        let all_default = self.flag()?;
        if !all_default && self.flag()? {
            orientation = Orientation::from_tag(self.number(3)? + 1)?;
            let has_intrinsic_size = self.flag()?;
            if has_intrinsic_size {
                self.size()?;
            }
            let has_preview = self.flag()?;
            if has_preview {
                self.skip_preview_size()?;
            }
            if self.flag()? {
                motion = Motion::Animated;
            }
        }
        // An animation's own fields come next, and nothing after them is needed.
        if motion == Motion::Animated {
            colours.compression = Compression::PossiblyLossless;
        } else if !all_default {
            colours = self.colours()?;
        }
        if boxes.has_restorable_jpeg {
            colours.compression = Compression::RepackedJpeg;
        }
        if boxes.has_gain_map {
            colours.features.extra = Some(Extra::Picture);
        }

        Some(Image::JpegXl {
            compression: colours.compression,
            dimensions: stored.displayed(orientation),
            features: colours.features,
            motion,
        })
    }

    fn size(&mut self) -> Option<Dimensions> {
        let is_small = self.flag()?;
        let side = |bits: &mut Self| {
            if is_small {
                Some((bits.number(5)? + 1) * 8)
            } else {
                bits.one_of(ANY_SIDE)
            }
        };
        let height = side(self)?;
        let (numerator, denominator) = match self.number(3)? {
            0 => {
                let width = side(self)?;
                return Some(Dimensions { height, width });
            }
            1 => (1, 1),
            2 => (12, 10),
            3 => (4, 3),
            4 => (3, 2),
            5 => (16, 9),
            6 => (5, 4),
            _ => (2, 1),
        };
        let width = u64::from(height) * numerator / denominator;
        Some(Dimensions {
            height,
            width: width.try_into().ok()?,
        })
    }

    fn skip_preview_size(&mut self) -> Option<()> {
        let side = if self.flag()? {
            PREVIEW_SIDE_IN_BLOCKS
        } else {
            PREVIEW_SIDE
        };
        self.one_of(side)?;
        if self.number(3)? == 0 {
            self.one_of(side)?;
        }
        Some(())
    }

    fn colours(&mut self) -> Option<Colours> {
        let bits_per_channel = self.bit_depth()?;
        let _fits_16_bit_buffers = self.flag()?;
        let extra_channels = self.one_of([(0, 0), (1, 0), (2, 4), (1, 12)])?;
        let mut extra = None;
        for index in 0..extra_channels {
            let ExtraChannel { bits, kind } = self.extra_channel()?;
            // Other formats hold one alpha channel, no deeper than the colours.
            let is_usual_alpha = index == 0 && kind == ALPHA && bits <= bits_per_channel;
            if !is_usual_alpha {
                extra = Some(Extra::Picture);
            }
        }
        // Only lossy encoding turns the colours into XYB.
        let is_xyb = self.flag()?;
        let (range, loses_colours_as_webp) = self.range_and_loss_as_webp()?;
        Some(Colours {
            compression: if is_xyb {
                Compression::Lossy
            } else {
                Compression::PossiblyLossless
            },
            features: Features {
                bits_per_channel,
                extra,
                loses_colours_as_webp,
                range,
            },
        })
    }

    fn bit_depth(&mut self) -> Option<u32> {
        let is_floating_point = self.flag()?;
        if !is_floating_point {
            return self.one_of(INTEGER_BITS);
        }
        let _bits = self.one_of(FLOATING_POINT_BITS)?;
        let _exponent_bits = self.number(4)?;
        Some(FLOATING_POINT)
    }

    /// Reads how bright the colours can be, and whether they'd change in a WebP. `djxl` writes a profile
    /// for any unusual curve, often with a gamma, which `cwebp` applies as well. macOS shows the other
    /// curves differently by name and by profile.
    fn range_and_loss_as_webp(&mut self) -> Option<(Range, bool)> {
        let all_default = self.flag()?;
        if all_default {
            return Some((Range::Standard, false));
        }
        let has_profile = self.flag()?;
        let space = self.one_of(NAMED)?;
        if has_profile || space == XYB {
            return Some((Range::Standard, has_profile && space == GREY));
        }
        let has_custom_white = self.one_of(NAMED)? == CUSTOM;
        if has_custom_white {
            self.skip_points(1)?;
        }
        let has_custom_primaries = space != GREY && self.one_of(NAMED)? == CUSTOM;
        if has_custom_primaries {
            self.skip_points(3)?;
        }
        let is_gamma = self.flag()?;
        if is_gamma {
            let gamma = self.number(24)?;
            let is_unusual = gamma.abs_diff(SRGB_GAMMA) > SRGB_GAMMA / 20;
            return Some((Range::Standard, is_unusual));
        }
        let curve = self.one_of(NAMED)?;
        Some((Range::of_curve(curve), curve != SRGB_CURVE))
    }

    fn skip_points(&mut self, points: u32) -> Option<()> {
        for _ in 0..points * 2 {
            self.one_of(COORDINATE)?;
        }
        Some(())
    }

    fn extra_channel(&mut self) -> Option<ExtraChannel> {
        let all_default = self.flag()?;
        if all_default {
            return Some(ExtraChannel {
                bits: 8,
                kind: ALPHA,
            });
        }
        let kind = self.one_of(NAMED)?;
        let bits = self.bit_depth()?;
        let _scale = self.one_of([(0, 0), (3, 0), (4, 0), (1, 3)])?;
        let name_length = self.one_of([(0, 0), (0, 4), (16, 5), (48, 10)])?;
        for _ in 0..name_length {
            self.number(8)?;
        }
        match kind {
            ALPHA => {
                self.flag()?;
            }
            SPOT_COLOUR => {
                for _ in 0..4 {
                    self.number(16)?;
                }
            }
            COLOUR_FILTER => {
                self.one_of([(1, 0), (0, 2), (3, 4), (19, 8)])?;
            }
            _ => {}
        }
        Some(ExtraChannel { bits, kind })
    }
}
