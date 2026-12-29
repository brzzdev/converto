use std::ops::Range;

use super::Orientation;

const ENTRY_LENGTH: usize = 12;
/// The orientation tag, stored as one 16-bit number.
const ORIENTATION: [u16; 2] = [0x0112, 3];

/// What marks EXIF data in a JPEG, and in a WebP from some encoders.
pub const PREFIX: &[u8] = b"Exif\0\0";

/// Reads the rotation tag from the TIFF structure that EXIF data is stored in. One that's cut short
/// counts for nothing.
pub fn orientation(tiff: &[u8]) -> Orientation {
    whole_orientation_value(tiff)
        .and_then(|(order, value)| order.read_u16(tiff, value.start))
        .and_then(|tag| Orientation::from_tag(tag.into()))
        .unwrap_or(Orientation::UPRIGHT)
}

/// Whether there's a rotation tag that isn't cut short, whatever it says.
pub fn has_orientation(tiff: &[u8]) -> bool {
    whole_orientation_value(tiff).is_some()
}

/// Changes every rotation tag to say that the picture is upright.
pub fn reset_orientation(tiff: &mut [u8]) {
    let Some((order, values)) = orientation_values(tiff) else {
        return;
    };
    let values: Vec<_> = values.collect();
    for value in values {
        if let Some(value) = tiff.get_mut(value) {
            value.copy_from_slice(&match order {
                ByteOrder::Big => 1_u16.to_be_bytes(),
                ByteOrder::Little => 1_u16.to_le_bytes(),
            });
        }
    }
}

/// Whether any EXIF data in a photo of any format has the identifier of a Live Photo, which Apple
/// keeps among details of its own.
pub fn names_live_photo(photo: &[u8]) -> bool {
    const CONTENT_IDENTIFIER: u16 = 0x0011;
    const START: &[u8] = b"Apple iOS\0\0\x01";
    photo
        .windows(START.len())
        .enumerate()
        .filter(|(_, bytes)| *bytes == START)
        .any(|(start, _)| {
            let (order, details) = match photo[start + START.len()..].split_first_chunk() {
                Some((b"II", details)) => (ByteOrder::Little, details),
                Some((b"MM", details)) => (ByteOrder::Big, details),
                _ => return false,
            };
            let count = order.read_u16(details, 0).unwrap_or_default();
            (0..usize::from(count))
                .map(|index| 2 + index * ENTRY_LENGTH)
                .any(|entry| order.read_u16(details, entry) == Some(CONTENT_IDENTIFIER))
        })
}

/// Whether this starts as EXIF data should.
#[must_use]
pub fn is_exif(tiff: &[u8]) -> bool {
    ByteOrder::of(tiff).is_some()
}

/// macOS follows the last one, if there are several.
fn whole_orientation_value(tiff: &[u8]) -> Option<(ByteOrder, Range<usize>)> {
    let (order, values) = orientation_values(tiff)?;
    let value = values.last()?;
    (tiff.len() >= value.start + 4).then_some((order, value))
}

fn orientation_values(tiff: &[u8]) -> Option<(ByteOrder, impl Iterator<Item = Range<usize>>)> {
    let order = ByteOrder::of(tiff)?;
    let [tag, kind] = ORIENTATION;
    let values = find_entries(tiff, tag)?
        .filter(move |entry| {
            order.read_u16(tiff, entry + 2) == Some(kind)
                && order.read_u32(tiff, entry + 4) == Some(1)
        })
        .map(|entry| entry + 8..entry + 10);
    Some((order, values))
}

/// Finds where each of a tag's entries starts in the first directory of a TIFF structure.
pub fn find_entries(tiff: &[u8], tag: u16) -> Option<impl Iterator<Item = usize>> {
    let order = ByteOrder::of(tiff)?;
    let directory = usize::try_from(order.read_u32(tiff, 4)?).ok()?;
    let entries = usize::from(order.read_u16(tiff, directory)?);
    let entries = (0..entries)
        .map(move |index| directory + 2 + index * ENTRY_LENGTH)
        .filter(move |&entry| order.read_u16(tiff, entry) == Some(tag));
    Some(entries)
}

#[derive(Clone, Copy)]
pub enum ByteOrder {
    Big,
    Little,
}

impl ByteOrder {
    pub fn of(tiff: &[u8]) -> Option<Self> {
        match tiff.get(..4)? {
            b"II*\0" => Some(Self::Little),
            b"MM\0*" => Some(Self::Big),
            _ => None,
        }
    }

    pub fn read_u16(self, tiff: &[u8], offset: usize) -> Option<u16> {
        let bytes = *tiff.get(offset..)?.first_chunk()?;
        Some(match self {
            Self::Big => u16::from_be_bytes(bytes),
            Self::Little => u16::from_le_bytes(bytes),
        })
    }

    pub fn read_u32(self, tiff: &[u8], offset: usize) -> Option<u32> {
        let bytes = *tiff.get(offset..)?.first_chunk()?;
        Some(match self {
            Self::Big => u32::from_be_bytes(bytes),
            Self::Little => u32::from_le_bytes(bytes),
        })
    }
}
