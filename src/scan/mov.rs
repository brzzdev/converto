use std::io::{self, Read, Seek, SeekFrom};

use super::read_box_header;

pub fn lacks(reader: &mut (impl Read + Seek), detail: &[u8]) -> io::Result<bool> {
    let file_length = reader.seek(SeekFrom::End(0))?;
    let mut start = reader.seek(SeekFrom::Start(0))?;
    while let Some((length, kind)) = read_box_header(reader)? {
        let end = match length {
            0 => file_length,
            _ => start.saturating_add(length),
        };
        if end < start + 8 || end > file_length {
            return Ok(false);
        }
        if kind == *b"moov" {
            let mut contents = Vec::new();
            reader
                .by_ref()
                .take(end - start)
                .read_to_end(&mut contents)?;
            if contents.windows(detail.len()).any(|name| name == detail) {
                return Ok(false);
            }
        }
        start = end;
        reader.seek(SeekFrom::Start(start))?;
    }
    Ok(true)
}
