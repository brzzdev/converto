use std::ops::Range;

use super::exif::{ByteOrder, find_entries};

const ENTRIES: u16 = 0xB002;
const ENTRY_LENGTH: usize = 16;
const KIND: u32 = 0x00FF_0000;
const LARGE_THUMBNAIL: u32 = 0x0001_0000;

/// A picture that a JPEG's index lists after its main one.
pub struct Listed {
    pub is_thumbnail: bool,
    /// Where the picture is, counted from the start of the index.
    pub range: Range<u64>,
}

/// Reads the index that the MPF standard defines. Gives nothing if it can't be read.
pub fn read_index(index: &[u8]) -> Option<Vec<Listed>> {
    let order = ByteOrder::of(index)?;
    let entry = find_entries(index, ENTRIES)?.next()?;
    let length = usize::try_from(order.read_u32(index, entry + 4)?).ok()?;
    let start = usize::try_from(order.read_u32(index, entry + 8)?).ok()?;
    index
        .get(start..start.checked_add(length)?)?
        .as_chunks::<ENTRY_LENGTH>()
        .0
        .iter()
        .skip(1)
        .map(|entry| {
            let start = order.read_u32(entry, 8)?.into();
            Some(Listed {
                is_thumbnail: order.read_u32(entry, 0)? & KIND == LARGE_THUMBNAIL,
                range: start..start + u64::from(order.read_u32(entry, 4)?),
            })
        })
        .collect()
}
