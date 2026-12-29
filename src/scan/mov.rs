use std::io::{self, Read, Seek, SeekFrom};

use super::mp4;

pub fn lacks(reader: &mut (impl Read + Seek), detail: &[u8]) -> io::Result<bool> {
    let file_length = reader.seek(SeekFrom::End(0))?;
    for found in mp4::boxes(reader)? {
        if found.end > file_length {
            return Ok(false);
        }
        if found.kind != *b"moov" {
            continue;
        }
        if found.end - found.start > mp4::LARGEST_MOVIE {
            return Ok(false);
        }
        let contents = mp4::read_contents(reader, found)?;
        if contents.windows(detail.len()).any(|name| name == detail) {
            return Ok(false);
        }
    }
    Ok(true)
}
