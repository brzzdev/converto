use super::{Container, mp4};

/// Enough of a file for five packets of a transport stream, wherever in a packet it starts.
pub const HEADER_LENGTH: usize = 1024;

pub const ASF_SIGNATURE: [u8; 16] = [
    0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
];
pub const FLV_SIGNATURE: &[u8] = b"FLV\x01";
const MATROSKA_SIGNATURE: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
/// How far into a Matroska file its type can be.
const MATROSKA_HEADER_LENGTH: usize = 64;
const MPEG_PS_SIGNATURE: [u8; 4] = [0x00, 0x00, 0x01, 0xBA];
/// Broadcast, then Blu-ray and camcorders, then with error correction.
const MPEG_TS_PACKET_LENGTHS: [usize; 3] = [188, 192, 204];
const MPEG_TS_PACKETS: usize = 5;
const MPEG_TS_SYNC_BYTE: u8 = 0x47;

/// Names the video container that a file starts as.
pub fn identify(header: &[u8]) -> Option<Container> {
    if mp4::is_video(header) {
        Some(Container::Mp4)
    } else if header.starts_with(&MATROSKA_SIGNATURE) {
        identify_matroska(&header[..header.len().min(MATROSKA_HEADER_LENGTH)])
    } else if header.starts_with(b"RIFF") && header.get(8..12) == Some(b"AVI ") {
        Some(Container::Avi)
    } else if header.starts_with(&ASF_SIGNATURE) {
        Some(Container::Asf)
    } else if header.starts_with(FLV_SIGNATURE) {
        Some(Container::Flv)
    } else if header.starts_with(&MPEG_PS_SIGNATURE) {
        Some(Container::MpegPs)
    } else if is_transport_stream(header) {
        Some(Container::MpegTs)
    } else {
        None
    }
}

fn identify_matroska(header: &[u8]) -> Option<Container> {
    let names = |name: &[u8]| header.windows(name.len()).any(|bytes| bytes == name);
    if names(b"webm") {
        Some(Container::WebM)
    } else if names(b"matroska") {
        Some(Container::Matroska)
    } else {
        None
    }
}

/// A recording can start partway through a packet.
fn is_transport_stream(header: &[u8]) -> bool {
    MPEG_TS_PACKET_LENGTHS.into_iter().any(|length| {
        (0..length).any(|start| {
            (0..MPEG_TS_PACKETS)
                .all(|packet| header.get(start + packet * length) == Some(&MPEG_TS_SYNC_BYTE))
        })
    })
}
