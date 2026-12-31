use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::iter;
use std::ops;

use super::{
    Compression, Coordinates, DIGITAL_CINEMA_GAMMA, Dimensions, Extra, Features, Image, JxlColours,
    JxlCurve, MetadataKind, Motion, NAMED_PRIMARIES, NAMED_WHITES, Orientation, Range,
    grey_gets_black_edge, read_array,
};

const CODESTREAM_SIGNATURE: [u8; 2] = [0xFF, 0x0A];
const CONTAINER_SIGNATURE: [u8; 12] = *b"\0\0\0\x0CJXL \r\n\x87\n";
/// Has to follow the signature.
const FILE_TYPE: [u8; 20] = *b"\0\0\0\x14ftypjxl \0\0\0\0jxl ";

/// The kind of box that ISO's base media format leaves for anyone's own use, told apart by a UUID.
const OWN_BOX: [u8; 4] = *b"uuid";
/// 93df59cc-8b24-4349-9e79-0ac41c787c6e, which converto puts in the lossless results of TIFFs and BMPs.
/// Changing it would leave those that have it open to lossy conversion.
const MARK: [u8; 16] = 0x93df_59cc_8b24_4349_9e79_0ac4_1c78_7c6e_u128.to_be_bytes();

/// More than the fields before a picture's colours take, unless it has thousands of channels.
const LONGEST_HEADER: u64 = 64 * 1024;

const PART_NUMBER_LENGTH: u64 = 4;
/// Of a box that isn't extremely long.
const HEADER_LENGTH: usize = 8;

/// Box lengths that mean something else.
const TO_END_OF_FILE: u32 = 0;
const LONG: u32 = 1;

const ALPHA: u32 = 0;
const SPOT_COLOUR: u32 = 2;
const COLOUR_FILTER: u32 = 5;

/// Whole numbers need about this many bits to hold what a floating-point number of any size can.
const FLOATING_POINT: u32 = 32;

/// `cjxl` repacks no others.
const BITS_OF_JPEG: u32 = 8;

const GREY: u32 = 1;
const BT_709_CURVE: u32 = 1;
const DIGITAL_CINEMA_CURVE: u32 = 17;
/// Linear, PQ, and HLG.
const OTHER_CURVES: [u32; 3] = [8, 16, 18];
const SRGB_CURVE: u32 = 13;
/// As close to sRGB's curve as a gamma can be, in ten-millionths.
const SRGB_GAMMA: u32 = 4_545_455;
const XYB: u32 = 2;

/// Marks a white point or primary colours given as coordinates instead of by name.
const CUSTOM: u32 = 2;

pub fn is_signature(start: &[u8]) -> bool {
    start.starts_with(&CODESTREAM_SIGNATURE) || start.starts_with(&CONTAINER_SIGNATURE)
}

pub fn read_header(reader: &mut (impl Read + Seek)) -> io::Result<Option<Image>> {
    let boxes = read_boxes(reader)?;
    Ok(boxes.image().map(|(image, _)| image))
}

/// Gives nothing for a description that converto doesn't know.
pub fn read_colours(reader: &mut (impl Read + Seek)) -> io::Result<Option<JxlColours>> {
    let boxes = read_boxes(reader)?;
    Ok(boxes.image().and_then(|(_, colours)| colours))
}

/// Adds up the boxes that hold metadata every result keeps.
pub fn metadata_size(reader: &mut (impl Read + Seek)) -> io::Result<u64> {
    let metadata = read_boxes(reader)?.metadata;
    Ok(metadata
        .iter()
        .map(|(_, place)| place.end - place.start)
        .sum())
}

/// Reads the metadata of a file that was encoded without compressing it.
pub fn read_metadata(reader: &mut (impl Read + Seek)) -> io::Result<Vec<(MetadataKind, Vec<u8>)>> {
    let mut metadata = Vec::new();
    for (kind, place) in read_boxes(reader)?.metadata {
        reader.seek(SeekFrom::Start(place.start))?;
        if kind == MetadataKind::Exif {
            let offset = read_array(reader)?.map_or(0, u32::from_be_bytes);
            reader.seek_relative(offset.into())?;
        }
        let left = place.end.saturating_sub(reader.stream_position()?);
        let mut contents = Vec::new();
        reader.by_ref().take(left).read_to_end(&mut contents)?;
        metadata.push((kind, contents));
    }
    Ok(metadata)
}

/// Reads the first two packets of XMP. There should be only one. Each comes without its contents if
/// it's compressed.
pub fn read_xmp(reader: &mut (impl Read + Seek)) -> io::Result<Vec<Option<Vec<u8>>>> {
    let boxes = read_boxes(reader)?;
    let mut packets = Vec::new();
    for place in boxes.xmp {
        let Some(place) = place else {
            packets.push(None);
            continue;
        };
        let mut packet = Vec::new();
        reader.seek(SeekFrom::Start(place.start))?;
        reader
            .by_ref()
            .take(place.end - place.start)
            .read_to_end(&mut packet)?;
        packets.push(Some(packet));
    }
    Ok(packets)
}

/// Whether the JPEG that an exact repack was made from has bytes that are no part of its picture or
/// its other contents. Damage can leave them over.
pub fn has_spare_bytes_in_jpeg(reader: &mut (impl Read + Seek)) -> io::Result<bool> {
    const BITS: u32 = 6;
    const END_OF_IMAGE: u32 = 0x19;
    const LONGEST_LIST: u64 = 16 * 1024;
    const SPARE_BYTES: u32 = 0x3F;

    let Some(place) = read_boxes(reader)?.restoration else {
        return Ok(false);
    };
    let mut restoration = Vec::new();
    reader.seek(SeekFrom::Start(place.start))?;
    reader
        .take(LONGEST_LIST.min(place.end - place.start))
        .read_to_end(&mut restoration)?;
    let mut bits = Bits::new(&restoration);
    let _is_grey = bits.flag();
    // It lists the JPEG's markers in order, and what's between them.
    Ok(iter::from_fn(|| bits.number(BITS))
        .take_while(|&marker| marker != END_OF_IMAGE)
        .any(|marker| marker == SPARE_BYTES))
}

/// Adds XMP. Gives nothing if the file isn't a container.
pub fn with_xmp(file: Vec<u8>, xmp: &[u8]) -> Option<Vec<u8>> {
    with_box(file, *b"xml ", xmp)
}

/// Adds the mark of a lossless result of a TIFF or BMP, in a container if there isn't one yet.
pub fn with_mark(mut file: Vec<u8>) -> Option<Vec<u8>> {
    if file.starts_with(&CODESTREAM_SIGNATURE) {
        let length = u32::try_from(HEADER_LENGTH + file.len()).ok()?;
        let start = [
            &CONTAINER_SIGNATURE[..],
            &FILE_TYPE,
            &length.to_be_bytes(),
            b"jxlc",
        ];
        file.splice(..0, start.concat());
    }
    with_box(file, OWN_BOX, &MARK)
}

/// Adds a box just after those that have to come first. Gives nothing if it isn't a container.
fn with_box(mut file: Vec<u8>, new_kind: [u8; 4], contents: &[u8]) -> Option<Vec<u8>> {
    const COME_FIRST: [&[u8; 4]; 3] = [b"JXL ", b"ftyp", b"jxll"];

    if !file.starts_with(&CONTAINER_SIGNATURE) {
        return None;
    }
    let mut start = 0;
    let mut kind = file.get(4..HEADER_LENGTH)?;
    while COME_FIRST.iter().any(|first| *first == kind) {
        let length = u32::from_be_bytes(*file.get(start..)?.first_chunk()?);
        start += (length as usize).max(HEADER_LENGTH);
        kind = file.get(start + 4..start + HEADER_LENGTH)?;
    }
    let length = u32::try_from(HEADER_LENGTH + contents.len()).ok()?;
    let new = [&length.to_be_bytes(), &new_kind[..], contents].concat();
    file.splice(start..start, new);
    Some(file)
}

/// Replaces what says how to restore the JPEG that a file was repacked from with what another file says.
/// Gives nothing if either doesn't say.
pub fn with_restoration_of(mut file: Vec<u8>, other: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let find = |file: &[u8]| -> io::Result<_> {
        let place = read_boxes(&mut Cursor::new(file))?.restoration;
        Ok(place.and_then(|place| {
            let start = usize::try_from(place.start)
                .ok()?
                .checked_sub(HEADER_LENGTH)?;
            Some(start..usize::try_from(place.end).ok()?.min(file.len()))
        }))
    };
    let (Some(replaced), Some(wanted)) = (find(&file)?, find(other)?) else {
        return Ok(None);
    };
    file.splice(replaced, other[wanted].iter().copied());
    Ok(Some(file))
}

/// Makes an exact repack say that it has 10 bits a channel, although its JPEG has 8. That changes neither
/// the pixels nor the JPEG that it restores. Gives nothing if it isn't an exact repack.
pub fn with_more_bits_named(mut repack: Vec<u8>) -> io::Result<Option<Vec<u8>>> {
    const TEN_BITS: u8 = 1;

    let boxes = read_boxes(&mut Cursor::new(&repack))?;
    let place = boxes.place_of_bit_depth();
    let (Some(place), Some(_)) = (place, boxes.restoration) else {
        return Ok(None);
    };
    let Some(byte) = repack.get_mut(place / 8) else {
        return Ok(None);
    };
    *byte |= TEN_BITS << (place % 8);
    Ok(Some(repack))
}

/// What a container holds. A file can also be a codestream with no container around it.
#[derive(Default)]
struct Boxes {
    /// The start of the codestream, which can be whole or in several parts.
    codestream: Vec<u8>,
    codestream_start: Option<u64>,
    has_gain_map: bool,
    has_mark: bool,
    /// Where the contents of each box of metadata are.
    metadata: Vec<(MetadataKind, ops::Range<u64>)>,
    /// Where it says how to restore the JPEG that it was made from.
    restoration: Option<ops::Range<u64>>,
    /// Where the first two packets of XMP are, or nothing for one that's compressed.
    xmp: Vec<Option<ops::Range<u64>>>,
}

impl Boxes {
    /// Counts the bits before the one that tells 10 bits a channel from 8, if it has 8.
    fn place_of_bit_depth(&self) -> Option<usize> {
        const IS_FLOATING_POINT: usize = 1;

        let mut bits = Bits::new(self.codestream.strip_prefix(&CODESTREAM_SIGNATURE)?);
        let layout = bits.layout()?;
        if layout.is_all_default || layout.motion == Motion::Animated {
            return None;
        }
        let place = bits.position + IS_FLOATING_POINT;
        let start = usize::try_from(self.codestream_start?).ok()? + CODESTREAM_SIGNATURE.len();
        (bits.bit_depth()? == BITS_OF_JPEG).then_some(start * 8 + place)
    }

    fn image(&self) -> Option<(Image, Option<JxlColours>)> {
        let header = self.codestream.strip_prefix(&CODESTREAM_SIGNATURE)?;
        Bits::new(header).image(self)
    }
}

fn read_boxes(reader: &mut (impl Read + Seek)) -> io::Result<Boxes> {
    let mut boxes = Boxes::default();
    let is_bare = read_array(reader)? == Some(CODESTREAM_SIGNATURE);
    if is_bare {
        reader.rewind()?;
        reader
            .take(LONGEST_HEADER)
            .read_to_end(&mut boxes.codestream)?;
        return Ok(boxes);
    }

    let file_end = reader.seek(SeekFrom::End(0))?;
    let mut start = 0;
    while start < file_end {
        reader.seek(SeekFrom::Start(start))?;
        let Some([s1, s2, s3, s4, mut kind @ ..]) = read_array::<8>(reader)? else {
            break;
        };
        let mut contents = start + 8;
        let end = match u32::from_be_bytes([s1, s2, s3, s4]) {
            TO_END_OF_FILE => file_end,
            LONG => {
                let Some(length) = read_array(reader)? else {
                    break;
                };
                contents += 8;
                start.saturating_add(u64::from_be_bytes(length))
            }
            length => start + u64::from(length),
        };
        let is_compressed = kind == *b"brob";
        if is_compressed {
            // A compressed box starts with the kind it had before.
            kind = read_array(reader)?.unwrap_or(kind);
        }
        if kind == *b"jxlp" {
            contents += PART_NUMBER_LENGTH;
        }
        // A box can't be shorter than its own header.
        if end < contents {
            break;
        }
        if kind == *b"xml " && boxes.xmp.len() < 2 {
            boxes.xmp.push((!is_compressed).then_some(contents..end));
        }
        match &kind {
            b"Exif" => boxes.metadata.push((MetadataKind::Exif, contents..end)),
            b"jbrd" => {
                // `djxl` goes by the first.
                boxes.restoration.get_or_insert(contents..end);
            }
            b"jhgm" => boxes.has_gain_map = true,
            &OWN_BOX => {
                reader.seek(SeekFrom::Start(contents))?;
                boxes.has_mark |= read_array(reader)? == Some(MARK);
            }
            b"xml " => boxes.metadata.push((MetadataKind::Xmp, contents..end)),
            b"jxlc" | b"jxlp" => {
                boxes.codestream_start.get_or_insert(contents);
                reader.seek(SeekFrom::Start(contents))?;
                let missing = LONGEST_HEADER - boxes.codestream.len() as u64;
                reader
                    .by_ref()
                    .take(missing.min(end - contents))
                    .read_to_end(&mut boxes.codestream)?;
            }
            _ => {}
        }
        start = end;
    }
    Ok(boxes)
}

/// Reads fields from the lowest bit of each byte up, as the JPEG XL codestream packs them.
struct Bits<'a> {
    bytes: &'a [u8],
    position: usize,
}

struct Colours {
    compression: Compression,
    described: Option<JxlColours>,
    features: Features,
    has_premultiplied_opacity: bool,
    needs_rgb: bool,
}

/// What a file says about its colours.
struct Description {
    /// Nothing if converto doesn't know it.
    colours: Option<JxlColours>,
    is_grey: bool,
    loses_colours_as_webp: bool,
    /// How bright they can be.
    range: Range,
}

/// What a file says before its colours.
struct Layout {
    has_more_fields: bool,
    is_all_default: bool,
    motion: Motion,
    orientation: Orientation,
    stored: Dimensions,
}

struct ExtraChannel {
    bits: u32,
    is_premultiplied: bool,
    kind: u32,
}

/// A number stored as an offset and the bits to add to it.
type Choice = (u32, u32);

const ANY_SIDE: [Choice; 4] = [(1, 9), (1, 13), (1, 18), (1, 30)];
const COORDINATE: [Choice; 4] = [(0, 19), (524_288, 19), (1_048_576, 20), (2_097_152, 21)];
const FLOATING_POINT_BITS: [Choice; 4] = [(32, 0), (16, 0), (24, 0), (1, 6)];
const INTEGER_BITS: [Choice; 4] = [(8, 0), (10, 0), (12, 0), (1, 6)];
const NAMED: [Choice; 4] = [(0, 0), (1, 0), (2, 4), (18, 6)];
const PREVIEW_SIDE: [Choice; 4] = [(1, 6), (65, 8), (321, 10), (1345, 12)];
const PREVIEW_SIDE_IN_BLOCKS: [Choice; 4] = [(16, 0), (32, 0), (1, 5), (33, 9)];

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn number(&mut self, bits: u32) -> Option<u32> {
        let mut number = 0;
        for index in 0..bits {
            let byte = self.bytes.get(self.position / 8)?;
            number |= u32::from(byte >> (self.position % 8) & 1) << index;
            self.position += 1;
        }
        Some(number)
    }

    fn flag(&mut self) -> Option<bool> {
        self.number(1).map(|bit| bit == 1)
    }

    fn one_of(&mut self, choices: [Choice; 4]) -> Option<u32> {
        let (offset, bits) = choices[self.number(2)? as usize];
        self.number(bits).map(|number| offset + number)
    }

    /// Reads the fields before the number of bits a channel. In an animation, others come before that, and
    /// a header with nothing but defaults leaves it out.
    fn layout(&mut self) -> Option<Layout> {
        let mut layout = Layout {
            has_more_fields: false,
            is_all_default: false,
            motion: Motion::Still,
            orientation: Orientation::UPRIGHT,
            stored: self.size()?,
        };
        layout.is_all_default = self.flag()?;
        layout.has_more_fields = !layout.is_all_default && self.flag()?;
        if layout.has_more_fields {
            layout.orientation = Orientation::from_tag(self.number(3)? + 1)?;
            let has_intrinsic_size = self.flag()?;
            if has_intrinsic_size {
                self.size()?;
            }
            let has_preview = self.flag()?;
            if has_preview {
                self.skip_preview_size()?;
            }
            if self.flag()? {
                layout.motion = Motion::Animated;
            }
        }
        Some(layout)
    }

    fn image(&mut self, boxes: &Boxes) -> Option<(Image, Option<JxlColours>)> {
        let Layout {
            has_more_fields,
            is_all_default,
            motion,
            orientation,
            stored,
        } = self.layout()?;
        let mut colours = Colours {
            compression: Compression::Lossy,
            described: Some(JxlColours::SRGB),
            features: Features::PLAIN,
            has_premultiplied_opacity: false,
            needs_rgb: false,
        };
        // An animation's own fields come next, and nothing after them is needed.
        if motion == Motion::Animated {
            colours.compression = Compression::PossiblyLossless;
            colours.described = None;
        } else if !is_all_default {
            colours = self.colours(stored, boxes.restoration.is_some())?;
            let has_hdr_brightness = has_more_fields && self.has_hdr_brightness()?;
            // The profile itself is compressed.
            if colours.described == Some(JxlColours::Profile) && has_hdr_brightness {
                colours.features.range = Range::High;
            }
        }
        if boxes.restoration.is_some() {
            colours.compression = Compression::RepackedJpeg;
        }
        if boxes.has_gain_map {
            colours.features.extra = Some(Extra::Picture);
        }
        // `djxl` gives only the last of each kind.
        if [MetadataKind::Exif, MetadataKind::Xmp]
            .iter()
            .any(|kind| boxes.metadata.iter().filter(|(it, _)| it == kind).count() > 1)
        {
            colours.features.extra = Some(Extra::LostMetadata);
        }

        let image = Image::JpegXl {
            compression: colours.compression,
            dimensions: stored.displayed(orientation),
            features: colours.features,
            has_premultiplied_opacity: colours.has_premultiplied_opacity,
            is_marked: boxes.has_mark,
            motion,
            needs_rgb: colours.needs_rgb,
            orientation,
        };
        Some((image, colours.described))
    }

    fn size(&mut self) -> Option<Dimensions> {
        let is_small = self.flag()?;
        let side = |bits: &mut Self| {
            if is_small {
                Some((bits.number(5)? + 1) * 8)
            } else {
                bits.one_of(ANY_SIDE)
            }
        };
        let height = side(self)?;
        let (numerator, denominator) = match self.number(3)? {
            0 => {
                let width = side(self)?;
                return Some(Dimensions { height, width });
            }
            1 => (1, 1),
            2 => (12, 10),
            3 => (4, 3),
            4 => (3, 2),
            5 => (16, 9),
            6 => (5, 4),
            _ => (2, 1),
        };
        let width = u64::from(height) * numerator / denominator;
        Some(Dimensions {
            height,
            width: width.try_into().ok()?,
        })
    }

    fn skip_preview_size(&mut self) -> Option<()> {
        let side = if self.flag()? {
            PREVIEW_SIDE_IN_BLOCKS
        } else {
            PREVIEW_SIDE
        };
        self.one_of(side)?;
        if self.number(3)? == 0 {
            self.one_of(side)?;
        }
        Some(())
    }

    fn colours(&mut self, stored: Dimensions, is_repacked_jpeg: bool) -> Option<Colours> {
        let named_bits = self.bit_depth()?;
        // The file may name more, after `with_more_bits_named`.
        let bits_per_channel = if is_repacked_jpeg {
            BITS_OF_JPEG
        } else {
            named_bits
        };
        let _fits_16_bit_buffers = self.flag()?;
        let extra_channels = self.one_of([(0, 0), (1, 0), (2, 4), (1, 12)])?;
        let mut extra = None;
        let mut has_premultiplied_opacity = false;
        let mut has_transparency = false;
        for index in 0..extra_channels {
            let ExtraChannel {
                bits,
                is_premultiplied,
                kind,
            } = self.extra_channel()?;
            has_premultiplied_opacity |= is_premultiplied;
            has_transparency |= kind == ALPHA;
            // Other formats hold one alpha channel, no deeper than the colours.
            let is_usual_alpha = index == 0 && kind == ALPHA && bits <= bits_per_channel;
            if !is_usual_alpha {
                extra = Some(Extra::Picture);
            }
        }
        // Only lossy encoding turns the colours into XYB.
        let is_xyb = self.flag()?;
        let Description {
            colours,
            is_grey,
            loses_colours_as_webp,
            range,
        } = self.description()?;
        Some(Colours {
            compression: if is_xyb {
                Compression::Lossy
            } else {
                Compression::PossiblyLossless
            },
            described: colours,
            features: Features {
                bits_per_channel,
                extra,
                loses_colours_as_webp,
                range,
                ..Features::PLAIN
            },
            has_premultiplied_opacity,
            needs_rgb: is_grey
                && (has_transparency || grey_gets_black_edge(stored, bits_per_channel)),
        })
    }

    /// Whether the brightest level is what `cjxl` gives colours with an HDR curve.
    fn has_hdr_brightness(&mut self) -> Option<bool> {
        /// 10,000 nits, as a half-precision number.
        const OF_PQ: u32 = 0x70E2;
        /// 1,000 nits.
        const OF_HLG: u32 = 0x63D0;
        let all_default = self.flag()?;
        Some(!all_default && [OF_HLG, OF_PQ].contains(&self.number(16)?))
    }

    fn bit_depth(&mut self) -> Option<u32> {
        let is_floating_point = self.flag()?;
        if !is_floating_point {
            return self.one_of(INTEGER_BITS);
        }
        let _bits = self.one_of(FLOATING_POINT_BITS)?;
        let _exponent_bits = self.number(4)?;
        Some(FLOATING_POINT)
    }

    /// `djxl` writes a profile for any unusual curve, often with a gamma, which `cwebp` applies as well.
    /// macOS shows the other curves differently by name and by profile.
    fn description(&mut self) -> Option<Description> {
        let all_default = self.flag()?;
        if all_default {
            return Some(Description {
                colours: Some(JxlColours::SRGB),
                is_grey: false,
                loses_colours_as_webp: false,
                range: Range::Standard,
            });
        }
        let has_profile = self.flag()?;
        let space = self.one_of(NAMED)?;
        let is_grey = space == GREY;
        if has_profile || space == XYB {
            return Some(Description {
                colours: has_profile.then_some(JxlColours::Profile),
                is_grey,
                loses_colours_as_webp: has_profile && is_grey,
                range: Range::Standard,
            });
        }
        let white = self.points(NAMED_WHITES)?;
        let coordinates = if is_grey {
            None
        } else {
            let primaries = self.points(NAMED_PRIMARIES)?;
            Some(Coordinates { primaries, white })
        };
        let is_known =
            white != [0; 2] && coordinates.is_none_or(|points| points.primaries != [0; 6]);
        let described = |curve| is_known.then_some(JxlColours::Described { coordinates, curve });
        let is_gamma = self.flag()?;
        if is_gamma {
            let gamma = self.number(24)?;
            return Some(Description {
                // It's stored in ten-millionths.
                colours: described(JxlCurve::Gamma((gamma + 50) / 100)),
                is_grey,
                loses_colours_as_webp: gamma.abs_diff(SRGB_GAMMA) > SRGB_GAMMA / 20,
                range: Range::Standard,
            });
        }
        let curve = self.one_of(NAMED)?;
        Some(Description {
            colours: match curve {
                BT_709_CURVE => described(JxlCurve::Bt709),
                DIGITAL_CINEMA_CURVE => described(JxlCurve::Gamma(DIGITAL_CINEMA_GAMMA)),
                SRGB_CURVE => described(JxlCurve::Srgb),
                curve if OTHER_CURVES.contains(&curve) => described(JxlCurve::Other),
                _ => None,
            },
            is_grey,
            loses_colours_as_webp: curve != SRGB_CURVE,
            range: Range::of_curve(curve),
        })
    }

    /// Reads a white point or primary colours. An unknown name or a negative coordinate gives zeros,
    /// which match nothing real.
    fn points<const N: usize>(&mut self, named: [(u32, [u32; N]); 3]) -> Option<[u32; N]> {
        let name = self.one_of(NAMED)?;
        if name != CUSTOM {
            let points = named.into_iter().find(|(number, _)| *number == name);
            return Some(points.map_or([0; N], |(_, points)| points));
        }
        let mut points = [0; N];
        let mut has_negative = false;
        for point in &mut points {
            // In millionths, with the lowest bit for the sign.
            let stored = self.one_of(COORDINATE)?;
            has_negative |= stored % 2 == 1;
            *point = (stored / 2 + 5) / 10;
        }
        Some(if has_negative { [0; N] } else { points })
    }

    fn extra_channel(&mut self) -> Option<ExtraChannel> {
        let all_default = self.flag()?;
        if all_default {
            return Some(ExtraChannel {
                bits: 8,
                is_premultiplied: false,
                kind: ALPHA,
            });
        }
        let kind = self.one_of(NAMED)?;
        let bits = self.bit_depth()?;
        let _scale = self.one_of([(0, 0), (3, 0), (4, 0), (1, 3)])?;
        let name_length = self.one_of([(0, 0), (0, 4), (16, 5), (48, 10)])?;
        for _ in 0..name_length {
            self.number(8)?;
        }
        let mut is_premultiplied = false;
        match kind {
            ALPHA => is_premultiplied = self.flag()?,
            SPOT_COLOUR => {
                for _ in 0..4 {
                    self.number(16)?;
                }
            }
            COLOUR_FILTER => {
                self.one_of([(1, 0), (0, 2), (3, 4), (19, 8)])?;
            }
            _ => {}
        }
        Some(ExtraChannel {
            bits,
            is_premultiplied,
            kind,
        })
    }
}
