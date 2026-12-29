use super::brands;

const TIFF_SIGNATURES: [&[u8]; 4] = [b"II*\0", b"II+\0", b"MM\0*", b"MM\0+"];
/// Those of raw photos that aren't stored as TIFF or in boxes.
const RAW_SIGNATURES: [&[u8]; 8] = [
    b"FOVb",
    b"FUJIFILMCCD-RAW",
    b"II\x1A\0\0\0HEAPCCDR",
    b"IIRO",
    b"IIRS",
    b"IIU\0",
    b"MMOR",
    b"\0MRM",
];
/// Every length a BMP's second header can have.
const BMP_HEADER_LENGTHS: [u32; 8] = [12, 16, 40, 52, 56, 64, 108, 124];
/// Those of AVIF, then that of Canon's raw photos.
const BRANDS: [&[u8; 4]; 3] = [b"avif", b"avis", b"crx "];

/// Whether a file starts as a raw photo, TIFF, BMP, or AVIF does.
pub fn is_image(header: &[u8]) -> bool {
    TIFF_SIGNATURES
        .iter()
        .chain(&RAW_SIGNATURES)
        .any(|signature| header.starts_with(signature))
        || is_bmp(header)
        || brands(header).iter().any(|brand| BRANDS.contains(&brand))
}

fn is_bmp(header: &[u8]) -> bool {
    header.starts_with(b"BM")
        && header
            .get(14..)
            .and_then(<[u8]>::first_chunk)
            .is_some_and(|length| BMP_HEADER_LENGTHS.contains(&u32::from_le_bytes(*length)))
}
