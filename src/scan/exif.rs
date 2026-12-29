const ORIENTATION: u16 = 0x0112;
const ENTRY_LENGTH: usize = 12;

/// Reads the rotation tag from the TIFF structure that EXIF data is stored in.
pub fn orientation(tiff: &[u8]) -> Option<u16> {
    let read_u16: fn([u8; 2]) -> u16 = match tiff.get(..4)? {
        b"II*\0" => u16::from_le_bytes,
        b"MM\0*" => u16::from_be_bytes,
        _ => return None,
    };
    let u16_at = |offset: usize| {
        let bytes = tiff.get(offset..)?.first_chunk()?;
        Some(read_u16(*bytes))
    };

    let directory_bytes = *tiff.get(4..)?.first_chunk()?;
    let directory = if tiff.starts_with(b"II") {
        u32::from_le_bytes(directory_bytes)
    } else {
        u32::from_be_bytes(directory_bytes)
    };
    let directory = usize::try_from(directory).ok()?;

    let entries = usize::from(u16_at(directory)?);
    (0..entries)
        .map(|index| directory + 2 + index * ENTRY_LENGTH)
        .find(|&entry| u16_at(entry) == Some(ORIENTATION))
        .and_then(|entry| u16_at(entry + 8))
}
