use std::io::{self, Read, Seek, SeekFrom};

use super::{Animation, Dimensions, Features, Image, MetadataKind, Motion, Range, icc, read_array};

const EXTENSION: u8 = 0x21;
const FRAME: u8 = 0x2C;
const TRAILER: u8 = 0x3B;

const APPLICATION: u8 = 0xFF;
const FRAME_CONTROL: u8 = 0xF9;

/// A frame's pixels start with the size of the codes that they're packed into.
const CODE_SIZE_LENGTH: i64 = 1;
const SIGNATURE_LENGTH: u64 = 6;

/// How long browsers and `gif2webp` show a frame that asks for `LONGEST_IGNORED` or less.
const DEFAULT_MILLISECONDS: u32 = 100;
const LONGEST_IGNORED: u32 = 10;

/// XMP is followed by bytes that lead any reader that takes it for blocks to its end.
const XMP_PADDING: usize = 257;

pub fn is_signature(start: &[u8]) -> bool {
    start.starts_with(b"GIF87a") || start.starts_with(b"GIF89a")
}

pub fn read_header(reader: &mut (impl Read + Seek)) -> io::Result<Option<Image>> {
    Ok(Gif::read(reader)?.map(|gif| Image::Gif {
        dimensions: gif.dimensions,
        features: gif.profile().map_or(Features::PLAIN, |profile| Features {
            has_risky_profile: icc::is_risky_beside_rgb(profile),
            range: Range::of_profile(profile),
            ..Features::PLAIN
        }),
        motion: if gif.animation.frames.len() > 1 {
            Motion::Animated
        } else {
            Motion::Still
        },
    }))
}

pub fn read_animation(reader: &mut (impl Read + Seek)) -> io::Result<Option<Animation>> {
    Ok(Gif::read(reader)?.map(|gif| gif.animation))
}

pub fn read_metadata(reader: &mut (impl Read + Seek)) -> io::Result<Vec<(MetadataKind, Vec<u8>)>> {
    Ok(Gif::read(reader)?.map_or_else(Vec::new, |gif| gif.metadata))
}

struct Gif {
    animation: Animation,
    dimensions: Dimensions,
    metadata: Vec<(MetadataKind, Vec<u8>)>,
}

impl Gif {
    /// Gives nothing if the file is damaged or ends early.
    fn read(reader: &mut (impl Read + Seek)) -> io::Result<Option<Self>> {
        reader.seek(SeekFrom::Start(SIGNATURE_LENGTH))?;
        let Some([w1, w2, h1, h2, flags, _, _]) = read_array(reader)? else {
            return Ok(None);
        };
        reader.seek_relative(colour_table_length(flags))?;

        let mut gif = Self {
            animation: Animation {
                frames: Vec::new(),
                plays: 1,
            },
            dimensions: Dimensions {
                height: u16::from_le_bytes([h1, h2]).into(),
                width: u16::from_le_bytes([w1, w2]).into(),
            },
            metadata: Vec::new(),
        };
        let mut milliseconds = 0;
        while let Some([kind]) = read_array(reader)? {
            match kind {
                EXTENSION => {
                    let Some([label]) = read_array(reader)? else {
                        break;
                    };
                    let Some(blocks) = read_blocks(reader)? else {
                        break;
                    };
                    let Some((first, rest)) = blocks.split_first() else {
                        continue;
                    };
                    match (label, first.as_slice()) {
                        (APPLICATION, name) => gif.read_application(name, rest),
                        (FRAME_CONTROL, &[_, d1, d2, _]) => {
                            milliseconds = u32::from(u16::from_le_bytes([d1, d2])) * 10;
                        }
                        _ => {}
                    }
                }
                FRAME => {
                    let Some([_, _, _, _, _, _, _, _, flags]) = read_array(reader)? else {
                        break;
                    };
                    reader.seek_relative(colour_table_length(flags) + CODE_SIZE_LENGTH)?;
                    if read_blocks(reader)?.is_none() {
                        break;
                    }
                    if milliseconds <= LONGEST_IGNORED {
                        milliseconds = DEFAULT_MILLISECONDS;
                    }
                    gif.animation.frames.push(milliseconds);
                    milliseconds = 0;
                }
                TRAILER if !gif.animation.frames.is_empty() => return Ok(Some(gif)),
                _ => break,
            }
        }
        Ok(None)
    }

    fn profile(&self) -> Option<&[u8]> {
        let mut metadata = self.metadata.iter();
        let profile = metadata.find(|(kind, _)| *kind == MetadataKind::ColourProfile);
        profile.map(|(_, profile)| &profile[..])
    }

    fn read_application(&mut self, name: &[u8], blocks: &[Vec<u8>]) {
        let (kind, contents) = match name {
            b"ANIMEXTS1.0" | b"NETSCAPE2.0" => {
                if let Some(&[1, r1, r2, ..]) = blocks.first().map(Vec::as_slice) {
                    // A GIF stores how often it plays again after the first time.
                    self.animation.plays = match u16::from_le_bytes([r1, r2]) {
                        0 => 0,
                        repeats => repeats.saturating_add(1),
                    };
                }
                return;
            }
            b"ICCRGBG1012" => (MetadataKind::ColourProfile, blocks.concat()),
            b"XMP DataXMP" => (MetadataKind::Xmp, join_xmp(blocks)),
            _ => return,
        };
        let is_first = self.metadata.iter().all(|(other, _)| *other != kind);
        if is_first && !contents.is_empty() {
            self.metadata.push((kind, contents));
        }
    }
}

/// XMP isn't really split into blocks, so what looks like the length of one is part of the text.
fn join_xmp(blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut xmp = Vec::new();
    for block in blocks {
        xmp.push(u8::try_from(block.len()).expect("a block's length is stored in one byte"));
        xmp.extend_from_slice(block);
    }
    xmp.truncate(xmp.len().saturating_sub(XMP_PADDING));
    xmp
}

fn colour_table_length(flags: u8) -> i64 {
    const HAS_TABLE: u8 = 0x80;
    if flags & HAS_TABLE == 0 {
        return 0;
    }
    3 * (2 << (flags & 7))
}

/// Gives nothing if the file ends first.
fn read_blocks(reader: &mut impl Read) -> io::Result<Option<Vec<Vec<u8>>>> {
    let mut blocks = Vec::new();
    while let Some([length]) = read_array(reader)? {
        if length == 0 {
            return Ok(Some(blocks));
        }
        let mut block = Vec::new();
        reader.take(length.into()).read_to_end(&mut block)?;
        blocks.push(block);
    }
    Ok(None)
}
