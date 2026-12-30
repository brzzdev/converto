use std::ops::Range;

use super::Orientation;

pub const ENTRY_LENGTH: usize = 12;
/// The tag that says where the directory of most details is.
pub const EXIF: u16 = 0x8769;
/// The tag that says where the directory about sharing files between devices is.
pub const INTEROPERABILITY: u16 = 0xA005;
/// The type of a value that's one 32-bit number over another.
const FRACTION: u16 = 5;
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
            value.copy_from_slice(&order.u16_bytes(1));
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

/// How EXIF data says that a picture's levels stand for colours, in hundred-thousandths.
#[derive(Default)]
pub struct Calibration {
    pub gamma: Option<[u32; 1]>,
    pub primaries: Option<[u32; 6]>,
    pub white: Option<[u32; 2]>,
}

/// Reads each part only from the directory where macOS looks for it.
pub fn calibration(tiff: &[u8]) -> Calibration {
    const GAMMA: u16 = 0xA500;
    const PRIMARIES: u16 = 0x013F;
    const WHITE: u16 = 0x013E;

    let read = || {
        let order = ByteOrder::of(tiff)?;
        let first = usize::try_from(order.read_u32(tiff, 4)?).ok()?;
        let exif = find_directory(tiff, order, first, EXIF);
        Some(Calibration {
            gamma: exif.and_then(|exif| read_fractions(tiff, order, exif, GAMMA)),
            primaries: read_fractions(tiff, order, first, PRIMARIES),
            white: read_fractions(tiff, order, first, WHITE),
        })
    };
    read().unwrap_or_default()
}

/// Whether there's a label for Adobe RGB, which macOS ignores but some other apps follow.
pub fn says_adobe_rgb(tiff: &[u8]) -> bool {
    const COLOUR_SPACE: u16 = 0xA001;
    const ADOBE_RGB: u16 = 2;
    const INDEX: u16 = 1;
    const ADOBE_RGB_INDEX: &[u8] = b"R03";

    let read = || {
        let order = ByteOrder::of(tiff)?;
        let first = usize::try_from(order.read_u32(tiff, 4)?).ok()?;
        let exif = find_directory(tiff, order, first, EXIF)?;
        let mut colour_spaces = find_entries_in(tiff, order, exif, COLOUR_SPACE)?;
        if colour_spaces.any(|entry| order.read_u16(tiff, entry + 8) == Some(ADOBE_RGB)) {
            return Some(true);
        }
        let interoperability = find_directory(tiff, order, exif, INTEROPERABILITY)?;
        let mut indexes = find_entries_in(tiff, order, interoperability, INDEX)?;
        Some(indexes.any(|entry| {
            let index = tiff.get(entry + 8..).unwrap_or_default();
            index.starts_with(ADOBE_RGB_INDEX)
        }))
    };
    read().unwrap_or_default()
}

/// Finds where a directory starts that another one has a tag for.
fn find_directory(tiff: &[u8], order: ByteOrder, directory: usize, tag: u16) -> Option<usize> {
    /// The types of number that say where it is.
    const PLACES: [u16; 2] = [4, 13];
    let is_place = |&entry: &usize| {
        let mut kinds = PLACES.iter();
        kinds.any(|&kind| has_form(tiff, order, entry, kind, 1))
    };
    let entry = find_entries_in(tiff, order, directory, tag)?.find(is_place)?;
    usize::try_from(order.read_u32(tiff, entry + 8)?).ok()
}

fn has_form(tiff: &[u8], order: ByteOrder, entry: usize, kind: u16, count: usize) -> bool {
    order.read_u16(tiff, entry + 2) == Some(kind)
        && order.read_u32(tiff, entry + 4) == u32::try_from(count).ok()
}

/// Gives nothing for numbers that macOS ignores. It follows the last ones, if there are several.
fn read_fractions<const N: usize>(
    tiff: &[u8],
    order: ByteOrder,
    directory: usize,
    tag: u16,
) -> Option<[u32; N]> {
    const FRACTION_LENGTH: usize = 8;
    const WHOLE: u64 = 100_000;

    let entry = find_entries_in(tiff, order, directory, tag)?
        .filter(|&entry| has_form(tiff, order, entry, FRACTION, N))
        .last()?;
    let start = usize::try_from(order.read_u32(tiff, entry + 8)?).ok()?;
    let mut numbers = [0; N];
    for (index, number) in numbers.iter_mut().enumerate() {
        let start = start + index * FRACTION_LENGTH;
        let above = u64::from(order.read_u32(tiff, start)?);
        let below = u64::from(order.read_u32(tiff, start + 4)?);
        let rounded = (above * WHOLE + below / 2).checked_div(below)?;
        *number = u32::try_from(rounded).unwrap_or(u32::MAX);
    }
    numbers.iter().any(|&number| number > 0).then_some(numbers)
}

/// Makes EXIF data that holds only a resolution, which is given in pixels per metre, across and down.
pub fn with_resolution(per_metre: [u32; 2]) -> Vec<u8> {
    const ENTRIES: [(u16, u16); 3] = [
        (0x011A, FRACTION), // Horizontal resolution
        (0x011B, FRACTION), // Vertical resolution
        (0x0128, SHORT),    // Unit of the resolution
    ];
    const SHORT: u16 = 3;
    const INCH: u32 = 2;
    const START: u32 = 8;
    /// After the directory's count, its entries, and where the next one would be.
    const FRACTIONS: u32 = START + 2 + 3 * 12 + 4;
    /// An inch is 127/5000 of a metre.
    const INCHES_IN_METRES: [u32; 2] = [127, 5000];

    let order = ByteOrder::Little;
    let mut exif = b"II*\0".to_vec();
    exif.extend(order.u32_bytes(START));
    exif.extend(order.u16_bytes(3));
    let values = [FRACTIONS, FRACTIONS + 8, INCH];
    for ((tag, kind), value) in ENTRIES.into_iter().zip(values) {
        exif.extend(order.u16_bytes(tag));
        exif.extend(order.u16_bytes(kind));
        exif.extend(order.u32_bytes(1));
        exif.extend(order.u32_bytes(value));
    }
    exif.extend(order.u32_bytes(0));
    let [above, below] = INCHES_IN_METRES;
    for per_metre in per_metre {
        exif.extend(order.u32_bytes(per_metre * above));
        exif.extend(order.u32_bytes(below));
    }
    exif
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
        .filter(move |&entry| has_form(tiff, order, entry, kind, 1))
        .map(|entry| entry + 8..entry + 10);
    Some((order, values))
}

/// Finds where each of a tag's entries starts in the first directory of a TIFF structure.
pub fn find_entries(tiff: &[u8], tag: u16) -> Option<impl Iterator<Item = usize>> {
    let order = ByteOrder::of(tiff)?;
    let directory = usize::try_from(order.read_u32(tiff, 4)?).ok()?;
    find_entries_in(tiff, order, directory, tag)
}

fn find_entries_in(
    tiff: &[u8],
    order: ByteOrder,
    directory: usize,
    tag: u16,
) -> Option<impl Iterator<Item = usize>> {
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

    pub const fn u16_bytes(self, number: u16) -> [u8; 2] {
        match self {
            Self::Big => number.to_be_bytes(),
            Self::Little => number.to_le_bytes(),
        }
    }

    pub const fn u32_bytes(self, number: u32) -> [u8; 4] {
        match self {
            Self::Big => number.to_be_bytes(),
            Self::Little => number.to_le_bytes(),
        }
    }
}
