use std::io::{self, BufReader, Read, Seek, SeekFrom};

use super::Container;
use super::container::{FLV_SIGNATURE, HEADER_LENGTH, identify};

/// Whether another whole video follows the first. `ffmpeg` never gets to it, or goes by the first
/// one's tracks. Leaves out MPEG, which is made to be joined.
pub fn has_several_videos(mut file: impl Read + Seek, container: Container) -> io::Result<bool> {
    let length = file.seek(SeekFrom::End(0))?;
    file.rewind()?;
    let mut file = BufReader::new(file);
    let mut start = 0_u64;
    let mut header = Vec::new();
    loop {
        header.clear();
        file.by_ref().take(HEADER_LENGTH).read_to_end(&mut header)?;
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

/// How long one of the parts that a file is made of is, if it says.
fn part_length(header: &[u8], container: Container) -> Option<u64> {
    match container {
        Container::Asf => {
            const LEAST: u64 = 24;

            let length = u64::from_le_bytes(array(header, 16)?);
            (length >= LEAST).then_some(length)
        }
        Container::Avi => {
            let length = u64::from(u32::from_le_bytes(array(header, 4)?));
            Some(8 + length.next_multiple_of(2))
        }
        Container::Flv => {
            /// Follows the header and every tag.
            const PREVIOUS_LENGTH: u64 = 4;
            const TAG_HEADER_LENGTH: u64 = 11;

            if header.starts_with(FLV_SIGNATURE) {
                let length = u32::from_be_bytes(array(header, 5)?);
                return Some(u64::from(length) + PREVIOUS_LENGTH);
            }
            let [_, l1, l2, l3] = array(header, 0)?;
            let length = u32::from_be_bytes([0, l1, l2, l3]);
            Some(TAG_HEADER_LENGTH + u64::from(length) + PREVIOUS_LENGTH)
        }
        Container::Matroska | Container::WebM => {
            let name_length = number_length(header, 0)?;
            let length = number_length(header, name_length)?;
            let bytes = header.get(name_length..name_length + length)?;
            let value = bytes
                .iter()
                .fold(0, |value, &byte| value << 8 | u64::from(byte));
            let largest = (1 << (7 * length)) - 1;
            // A live recording gives the largest, as it doesn't know.
            let value = Some(value & largest).filter(|&value| value != largest)?;
            Some(value + u64::try_from(name_length + length).ok()?)
        }
        Container::Mp4 | Container::MpegPs | Container::MpegTs => None,
    }
}

/// How many bytes a Matroska number takes up, from the zeros it starts with.
fn number_length(header: &[u8], start: usize) -> Option<usize> {
    let zeros = header.get(start)?.leading_zeros();
    usize::try_from(zeros + 1)
        .ok()
        .filter(|&length| length <= 8)
}

fn array<const N: usize>(header: &[u8], start: usize) -> Option<[u8; N]> {
    header.get(start..start + N)?.try_into().ok()
}
