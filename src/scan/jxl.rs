use std::io::{self, Read, Seek, SeekFrom};

use super::{Compression, Dimensions, Image, Motion, Orientation, read_array};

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

pub fn is_signature(start: &[u8]) -> bool {
    start.starts_with(&CODESTREAM_SIGNATURE) || start.starts_with(&CONTAINER_SIGNATURE)
}

pub fn read_header(reader: &mut (impl Read + Seek)) -> io::Result<Option<Image>> {
    Ok(read_codestream_start(reader)?
        .strip_prefix(&CODESTREAM_SIGNATURE)
        .and_then(|header| Bits::new(header).image()))
}

/// Reads the start of the codestream, which a container can hold whole or in several parts.
fn read_codestream_start(reader: &mut (impl Read + Seek)) -> io::Result<Vec<u8>> {
    let mut codestream = Vec::new();
    let is_bare = read_array(reader)? == Some(CODESTREAM_SIGNATURE);
    if is_bare {
        reader.rewind()?;
        reader.take(LONGEST_HEADER).read_to_end(&mut codestream)?;
        return Ok(codestream);
    }

    let file_end = reader.seek(SeekFrom::End(0))?;
    let mut start = 0;
    let mut wanted = LONGEST_HEADER;
    while start < file_end && wanted > 0 {
        reader.seek(SeekFrom::Start(start))?;
        let Some([s1, s2, s3, s4, kind @ ..]) = read_array::<8>(reader)? else {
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
        if kind == *b"jxlp" {
            contents += PART_NUMBER_LENGTH;
        }
        // A box can't be shorter than its own header.
        if end < contents {
            break;
        }
        if matches!(&kind, b"jxlc" | b"jxlp") {
            reader.seek(SeekFrom::Start(contents))?;
            let part = wanted.min(end - contents);
            wanted -= reader.by_ref().take(part).read_to_end(&mut codestream)? as u64;
        }
        start = end;
    }
    Ok(codestream)
}

/// Reads fields from the lowest bit of each byte up, as the JPEG XL codestream packs them.
struct Bits<'a> {
    bytes: &'a [u8],
    position: usize,
}

/// A number stored as an offset and the bits to add to it.
type Choice = (u32, u32);

const ANY_SIDE: [Choice; 4] = [(1, 9), (1, 13), (1, 18), (1, 30)];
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

    fn image(&mut self) -> Option<Image> {
        let stored = self.size()?;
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
        let is_lossy = all_default || (motion == Motion::Still && self.uses_lossy_colours()?);

        Some(Image::JpegXl {
            compression: if is_lossy {
                Compression::Lossy
            } else {
                Compression::PossiblyLossless
            },
            dimensions: stored.displayed(orientation),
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

    /// Reads up to the flag for XYB, the colour space that only lossy encoding uses.
    fn uses_lossy_colours(&mut self) -> Option<bool> {
        self.skip_bit_depth()?;
        let _fits_16_bit_buffers = self.flag()?;
        let extra_channels = self.one_of([(0, 0), (1, 0), (2, 4), (1, 12)])?;
        for _ in 0..extra_channels {
            self.skip_extra_channel()?;
        }
        self.flag()
    }

    fn skip_bit_depth(&mut self) -> Option<()> {
        let is_floating_point = self.flag()?;
        self.one_of([(0, 0), (0, 0), (0, 0), (1, 6)])?;
        if is_floating_point {
            self.number(4)?;
        }
        Some(())
    }

    fn skip_extra_channel(&mut self) -> Option<()> {
        let all_default = self.flag()?;
        if all_default {
            return Some(());
        }
        let kind = self.one_of([(0, 0), (1, 0), (2, 4), (18, 6)])?;
        self.skip_bit_depth()?;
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
        Some(())
    }
}
