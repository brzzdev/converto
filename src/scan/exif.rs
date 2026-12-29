use std::ops::Range;

use super::Orientation;

const ENTRY_LENGTH: usize = 12;
/// The orientation tag, stored as one 16-bit number.
const ORIENTATION: [u16; 2] = [0x0112, 3];

/// Reads the rotation tag from the TIFF structure that EXIF data is stored in.
pub fn orientation(tiff: &[u8]) -> Orientation {
    ByteOrder::of(tiff)
        .and_then(|order| order.read_u16(tiff, orientation_value(tiff)?.start))
        .and_then(|tag| Orientation::from_tag(tag.into()))
        .unwrap_or(Orientation::UPRIGHT)
}

/// Changes the rotation tag, if there is one, to say that the picture is upright.
pub fn reset_orientation(tiff: &mut [u8]) {
    let Some(order) = ByteOrder::of(tiff) else {
        return;
    };
    if let Some(value) = orientation_value(tiff).and_then(|value| tiff.get_mut(value)) {
        value.copy_from_slice(&match order {
            ByteOrder::Big => 1_u16.to_be_bytes(),
            ByteOrder::Little => 1_u16.to_le_bytes(),
        });
    }
}

fn orientation_value(tiff: &[u8]) -> Option<Range<usize>> {
    let order = ByteOrder::of(tiff)?;
    let directory = usize::try_from(order.read_u32(tiff, 4)?).ok()?;
    let entries = usize::from(order.read_u16(tiff, directory)?);
    (0..entries)
        .map(|index| directory + 2 + index * ENTRY_LENGTH)
        .find(|&entry| {
            [order.read_u16(tiff, entry), order.read_u16(tiff, entry + 2)] == ORIENTATION.map(Some)
                && order.read_u32(tiff, entry + 4) == Some(1)
        })
        .map(|entry| entry + 8..entry + 10)
}

#[derive(Clone, Copy)]
enum ByteOrder {
    Big,
    Little,
}

impl ByteOrder {
    fn of(tiff: &[u8]) -> Option<Self> {
        match tiff.get(..4)? {
            b"II*\0" => Some(Self::Little),
            b"MM\0*" => Some(Self::Big),
            _ => None,
        }
    }

    fn read_u16(self, tiff: &[u8], offset: usize) -> Option<u16> {
        let bytes = *tiff.get(offset..)?.first_chunk()?;
        Some(match self {
            Self::Big => u16::from_be_bytes(bytes),
            Self::Little => u16::from_le_bytes(bytes),
        })
    }

    fn read_u32(self, tiff: &[u8], offset: usize) -> Option<u32> {
        let bytes = *tiff.get(offset..)?.first_chunk()?;
        Some(match self {
            Self::Big => u32::from_be_bytes(bytes),
            Self::Little => u32::from_le_bytes(bytes),
        })
    }
}
