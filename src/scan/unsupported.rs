use super::{Format, brands};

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
const AVIF_BRANDS: [&[u8; 4]; 2] = [b"avif", b"avis"];
const CANON_BRAND: [u8; 4] = *b"crx ";
/// How a Canon raw photo says near its start what wrote it. A Canon raw video has the same brand, but
/// says `CanonCRM` instead.
const CR3_WRITER: &[u8] = b"CNCVCanonCR3";

/// Names what starts as an AVIF or a raw photo that isn't stored as TIFF.
pub fn identify(header: &[u8]) -> Option<Format> {
    // Some of these are only letters, which text can start with too.
    if header.contains(&0) {
        let mut raw = RAW_SIGNATURES.into_iter();
        if let Some((_, format)) = raw.find(|(signature, _)| header.starts_with(signature)) {
            return Some(format);
        }
    }
    let mut brands = brands(header);
    if brands.clone().any(|brand| AVIF_BRANDS.contains(&&brand)) {
        Some(Format::Avif)
    } else if brands.any(|brand| brand == CANON_BRAND)
        && header
            .windows(CR3_WRITER.len())
            .any(|bytes| bytes == CR3_WRITER)
    {
        Some(Format::Cr3)
    } else {
        None
    }
}
