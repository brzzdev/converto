use std::io::{self, Read, Seek, SeekFrom};
use std::ops::RangeInclusive;

use super::exif::{self, ByteOrder};
use super::{Format, brands};

const TIFF_SIGNATURES: [&[u8]; 4] = [b"II*\0", b"II+\0", b"MM\0*", b"MM\0+"];
/// Those that photo editors and scanning or mapping programs give an ordinary TIFF.
const ORDINARY_PRIVATE_TAGS: [u16; 15] = [
    33432, // Copyright
    33550, // GeoTIFF's scale
    33723, // IPTC
    33922, // GeoTIFF's tie points
    34264, // GeoTIFF's transformation
    34377, // Photoshop's resources
    34665, // EXIF
    34675, // Colour profile
    34735, // GeoTIFF's keys
    34736, // GeoTIFF's numbers
    34737, // GeoTIFF's text
    34853, // GPS
    37724, // Photoshop's layers
    42112, // GDAL's metadata
    42113, // GDAL's empty value
];
/// Those of raw photos that aren't stored as TIFF or in boxes.
const RAW_SIGNATURES: [(&[u8], Format); 8] = [
    (b"FOVb", Format::X3f),
    (b"FUJIFILMCCD-RAW", Format::Raf),
    (b"II\x1A\0\0\0HEAPCCDR", Format::Crw),
    (b"IIRO", Format::Orf),
    (b"IIRS", Format::Orf),
    // Panasonic's and Leica's, which have several extensions.
    (b"IIU\0", Format::Raw),
    (b"MMOR", Format::Orf),
    (b"\0MRM", Format::Mrw),
];
/// Every length a BMP's second header can have.
const BMP_HEADER_LENGTHS: [u32; 8] = [12, 16, 40, 52, 56, 64, 108, 124];
const AVIF_BRANDS: [&[u8; 4]; 2] = [b"avif", b"avis"];
const CANON_BRAND: [u8; 4] = *b"crx ";
/// How a Canon raw photo says near its start what wrote it. A Canon raw video has the same brand, but
/// says `CanonCRM` instead.
const CR3_WRITER: &[u8] = b"CNCVCanonCR3";

/// Names the format of a file that starts as a raw photo, TIFF, BMP, or AVIF does.
pub fn identify(header: &[u8], file: &mut (impl Read + Seek)) -> io::Result<Option<Format>> {
    if TIFF_SIGNATURES
        .iter()
        .any(|signature| header.starts_with(signature))
    {
        return identify_tiff(header, file).map(Some);
    }
    let mut raw = RAW_SIGNATURES.into_iter();
    if let Some((_, format)) = raw.find(|(signature, _)| header.starts_with(signature)) {
        return Ok(Some(format));
    }
    let brands = brands(header);
    Ok(if is_bmp(header) {
        Some(Format::Bmp)
    } else if brands.iter().any(|brand| AVIF_BRANDS.contains(&brand)) {
        Some(Format::Avif)
    } else if brands.contains(&CANON_BRAND)
        && header
            .windows(CR3_WRITER.len())
            .any(|bytes| bytes == CR3_WRITER)
    {
        Some(Format::Cr3)
    } else {
        None
    })
}

/// Goes by the first directory. That of a raw photo can describe an ordinary picture, but also says
/// which camera took it, where its other pictures are, or something that only raw photos have.
fn identify_tiff(header: &[u8], file: &mut (impl Read + Seek)) -> io::Result<Format> {
    const DNG_VERSION: u16 = 0xC612;
    const FIRST_PRIVATE_TAG: u16 = 0x8000;
    const MAKE: u16 = 0x010F;
    const OTHER_PICTURES: u16 = 0x014A;
    const PHOTOMETRIC_INTERPRETATION: u16 = 0x0106;
    /// The kinds of colour before those that only raw photos have.
    const ORDINARY_COLOURS: RangeInclusive<u16> = 0..=10;

    // A DNG can be a BigTIFF too, whose directories are stored in another way.
    let Some(order) = ByteOrder::of(header) else {
        return Ok(Format::RawOrTiff);
    };
    let Some(directory) = read_first_directory(header, order, file)? else {
        return Ok(Format::RawOrTiff);
    };
    let (entries, _) = directory[2..].as_chunks::<{ exif::ENTRY_LENGTH }>();
    let mut tags = entries.iter().filter_map(|entry| order.read_u16(entry, 0));
    if tags.clone().any(|tag| tag == DNG_VERSION) {
        return Ok(Format::Dng);
    }
    let may_be_raw = tags.any(|tag| {
        [MAKE, OTHER_PICTURES].contains(&tag)
            || (tag >= FIRST_PRIVATE_TAG && !ORDINARY_PRIVATE_TAGS.contains(&tag))
    });
    let has_ordinary_colours = entries
        .iter()
        .find(|entry| order.read_u16(*entry, 0) == Some(PHOTOMETRIC_INTERPRETATION))
        .and_then(|entry| order.read_u16(entry, 8))
        .is_some_and(|colours| ORDINARY_COLOURS.contains(&colours));
    Ok(if has_ordinary_colours && !may_be_raw {
        Format::Tiff
    } else {
        Format::RawOrTiff
    })
}

/// Gives nothing if it's cut short.
fn read_first_directory(
    header: &[u8],
    order: ByteOrder,
    file: &mut (impl Read + Seek),
) -> io::Result<Option<Vec<u8>>> {
    let Some(start) = order.read_u32(header, 4) else {
        return Ok(None);
    };
    file.seek(SeekFrom::Start(start.into()))?;
    let mut directory = Vec::new();
    file.by_ref().take(2).read_to_end(&mut directory)?;
    let Some(entries) = order.read_u16(&directory, 0) else {
        return Ok(None);
    };
    let length = usize::from(entries) * exif::ENTRY_LENGTH;
    file.take(length as u64).read_to_end(&mut directory)?;
    Ok((directory.len() == 2 + length).then_some(directory))
}

fn is_bmp(header: &[u8]) -> bool {
    header.starts_with(b"BM")
        && header
            .get(14..)
            .and_then(<[u8]>::first_chunk)
            .is_some_and(|length| BMP_HEADER_LENGTHS.contains(&u32::from_le_bytes(*length)))
}
