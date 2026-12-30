use std::io::{self, BufReader, Read, Seek, SeekFrom};

use super::container::{FLV_SIGNATURE, identify};
use super::{Container, read_start};

/// Whether another whole video follows the first. `ffmpeg` never gets to it, or goes by the first
/// one's tracks. Leaves out MPEG, which is made to be joined.
pub fn has_several_videos(mut file: impl Read + Seek, container: Container) -> io::Result<bool> {
    let length = file.seek(SeekFrom::End(0))?;
    file.rewind()?;
    let mut file = BufReader::new(file);
    let mut start = 0_u64;
    loop {
        let header = read_start(&mut file)?;
        if start > 0 && identify(&header).is_some() {
            return Ok(true);
        }
        let Some(part) = part_length(&header, container) else {
            return Ok(false);
        };
        start = start.saturating_add(part);
        if start >= length {
            return Ok(false);
        }
        // Keeps what's already read, since an FLV has a part for every frame.
        file.seek_relative(part.cast_signed() - i64::try_from(header.len()).unwrap_or_default())?;
    }
}

/// How long one of the parts that a file is made of is. Where a recording didn't know, gives how
/// far in the parts of that part start.
fn part_length(header: &[u8], container: Container) -> Option<u64> {
    match container {
        Container::Asf => {
            const LEAST: u64 = 24;

            let length = u64::from_le_bytes(*header.get(16..)?.first_chunk()?);
            (length >= LEAST).then_some(length)
        }
        Container::Avi => {
            const BEFORE_PARTS: u64 = 12;

            let holds_parts = header.starts_with(b"RIFF") || header.starts_with(b"LIST");
            match u32::from_le_bytes(*header.get(4..)?.first_chunk()?) {
                0 | u32::MAX if holds_parts => Some(BEFORE_PARTS),
                length => Some(8 + u64::from(length).next_multiple_of(2)),
            }
        }
        Container::Flv => {
            /// Follows the header and every tag.
            const PREVIOUS_LENGTH: u64 = 4;
            const TAG_HEADER_LENGTH: u64 = 11;

            if header.starts_with(FLV_SIGNATURE) {
                let length = u32::from_be_bytes(*header.get(5..)?.first_chunk()?);
                return Some(u64::from(length) + PREVIOUS_LENGTH);
            }
            let [_, l1, l2, l3] = *header.first_chunk()?;
            let length = u32::from_be_bytes([0, l1, l2, l3]);
            Some(TAG_HEADER_LENGTH + u64::from(length) + PREVIOUS_LENGTH)
        }
        Container::Matroska | Container::WebM => {
            let name_length = number_length(header)?;
            let after_name = header.get(name_length..)?;
            let length = number_length(after_name)?;
            let bytes = after_name.get(..length)?;
            let value = bytes
                .iter()
                .fold(0, |value, &byte| value << 8 | u64::from(byte));
            let unknown = (1 << (7 * length)) - 1;
            let value = value & unknown;
            let after_header = if value == unknown { 0 } else { value };
            Some(u64::try_from(name_length + length).ok()? + after_header)
        }
        Container::Mp4 | Container::MpegPs | Container::MpegTs => None,
    }
}

/// How many bytes a Matroska number takes up, from the zeros it starts with.
fn number_length(header: &[u8]) -> Option<usize> {
    let zeros = header.first()?.leading_zeros();
    usize::try_from(zeros + 1)
        .ok()
        .filter(|&length| length <= 8)
}
