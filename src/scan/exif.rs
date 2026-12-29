const ENTRY_LENGTH: usize = 12;
/// The orientation tag, stored as one 16-bit number.
const ORIENTATION: [u16; 2] = [0x0112, 3];

/// Reads the rotation tag from the TIFF structure that EXIF data is stored in.
pub fn orientation(tiff: &[u8]) -> Option<u16> {
    let is_little_endian = match tiff.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let u16_at = |offset: usize| {
        let bytes = *tiff.get(offset..)?.first_chunk()?;
        Some(if is_little_endian {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let u32_at = |offset: usize| {
        let bytes = *tiff.get(offset..)?.first_chunk()?;
        Some(if is_little_endian {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };

    let directory = usize::try_from(u32_at(4)?).ok()?;
    let entries = usize::from(u16_at(directory)?);
    (0..entries)
        .map(|index| directory + 2 + index * ENTRY_LENGTH)
        .find(|&entry| {
            [u16_at(entry), u16_at(entry + 2)] == ORIENTATION.map(Some)
                && u32_at(entry + 4) == Some(1)
        })
        .and_then(|entry| u16_at(entry + 8))
}
