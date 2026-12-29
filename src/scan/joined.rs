use std::io::{self, BufReader, ErrorKind, Read, Seek, SeekFrom};

use super::Container;
use super::container::{ASF_SIGNATURE, FLV_SIGNATURE};

/// Whether another whole video follows the first in a WMV or FLV, which `ffmpeg` never gets to.
pub fn has_several_videos(file: impl Read + Seek, container: Container) -> io::Result<bool> {
    let mut file = BufReader::new(file);
    let found = match container {
        Container::Asf => has_several_in_asf(&mut file),
        Container::Flv => has_several_in_flv(&mut file),
        _ => return Ok(false),
    };
    match found {
        // Neither says how many parts it has, so this is how both end.
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => Ok(false),
        found => found,
    }
}

fn has_several_in_asf(file: &mut BufReader<impl Read + Seek>) -> io::Result<bool> {
    const HEADER_LENGTH: u64 = 24;

    let mut start = 0_u64;
    loop {
        file.seek(SeekFrom::Start(start))?;
        let mut name = [0; ASF_SIGNATURE.len()];
        file.read_exact(&mut name)?;
        if start > 0 && name == ASF_SIGNATURE {
            return Ok(true);
        }
        let mut length = [0; 8];
        file.read_exact(&mut length)?;
        let length = u64::from_le_bytes(length);
        if length < HEADER_LENGTH {
            return Ok(false);
        }
        start = start.saturating_add(length);
    }
}

fn has_several_in_flv(file: &mut BufReader<impl Read + Seek>) -> io::Result<bool> {
    const HEADER_LENGTH: i64 = 9;
    /// Follows the header and every tag.
    const PREVIOUS_LENGTH: i64 = 4;
    /// How much of a tag comes after its length and before what that counts.
    const REST_OF_TAG_HEADER: i64 = 7;

    file.seek_relative(HEADER_LENGTH + PREVIOUS_LENGTH)?;
    loop {
        let mut start = [0; 4];
        file.read_exact(&mut start)?;
        if start == FLV_SIGNATURE {
            return Ok(true);
        }
        let [_, l1, l2, l3] = start;
        let length = i64::from(u32::from_be_bytes([0, l1, l2, l3]));
        file.seek_relative(REST_OF_TAG_HEADER + length + PREVIOUS_LENGTH)?;
    }
}
