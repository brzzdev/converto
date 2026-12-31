use std::io::{self, BufRead, ErrorKind, Read, Seek};

use super::{
    Coordinates, Dimensions, Extra, Features, Image, Ink, JpegColours, MetadataWithIptc,
    Orientation, Range, are_near, describes_rgb, exif, extra, icc, iptc, mpf, xmp,
};

mod damage;

pub use damage::has_every_scan;

pub const SIGNATURE: [u8; 3] = [0xFF, 0xD8, 0xFF];

const APP1: u8 = 0xE1;
const APP2: u8 = 0xE2;
const APP3: u8 = 0xE3;
const APP13: u8 = 0xED;
const END_OF_IMAGE: u8 = 0xD9;
const EXTENDED_XMP_PREFIX: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const GAIN_MAP_PREFIX: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";
const INDEX_PREFIX: &[u8] = b"MPF\0";
const PHOTOSHOP_PREFIX: &[u8] = b"Photoshop 3.0\0";
/// Followed by the number of a part of a profile, from 1, how many parts there are, and the part.
const PROFILE_PREFIX: &[u8] = b"ICC_PROFILE\0";
const START_OF_SCAN: u8 = 0xDA;
const THERMAL_PREFIXES: [&[u8]; 2] = [b"FLIR\0", b"PARROT\0"];

/// What the segments start with that hold metadata every result keeps.
const KEPT_PREFIXES: [&[u8]; 3] = [exif::PREFIX, PROFILE_PREFIX, xmp::PREFIX];

/// How every known use of APP3 starts, except thermal pictures, which have no mark of their own.
const APP3_PREFIXES: [&[u8]; 6] = [
    b"Exif\0",
    b"META\0",
    b"Meta\0",
    b"Stim\0",
    b"_JPSJPS_",
    b"\xFF\xD8\xFF\xDB",
];

pub fn read_header(reader: &mut (impl BufRead + Seek)) -> io::Result<Option<Image>> {
    none_if_cut_short(read_segments_before_scan(reader))
}

pub fn read_extra(reader: &mut (impl BufRead + Seek)) -> io::Result<Option<Extra>> {
    none_if_cut_short(find_extra(reader))
}

pub fn reaches_end_marker(reader: &mut (impl BufRead + Seek)) -> io::Result<bool> {
    Ok(none_if_cut_short(skip_to_end_marker(reader).map(Some))?.is_some())
}

/// Prefers the XMP of the JPEG XL that the JPEG was restored from, if there's any. Each packet comes
/// without its contents if it's compressed.
pub fn read_metadata(
    reader: &mut (impl BufRead + Seek),
    packets_in_jxl: Vec<Option<Vec<u8>>>,
) -> io::Result<MetadataWithIptc> {
    let mut details = none_if_cut_short(read_details(reader).map(Some))?.unwrap_or_default();
    let keeps_own = match packets_in_jxl[..] {
        [] => true,
        // The JPEG got its own from there.
        [None] => !details.packets.is_empty(),
        _ => details.packets.len() > 1,
    };
    if !keeps_own {
        // An empty packet counts as one that can't be read.
        let packets = packets_in_jxl.into_iter().map(Option::unwrap_or_default);
        details.packets = packets.collect();
    }
    Ok(MetadataWithIptc {
        xmp_with_iptc: details.xmp_with_iptc(),
        exif: details.exif.into_iter().next(),
        xmp: details.packets.into_iter().next(),
    })
}

/// Adds up the segments that hold metadata every result keeps, and what it takes to keep IPTC as XMP.
pub fn metadata_size(reader: &mut (impl BufRead + Seek)) -> io::Result<u64> {
    let details = read_details(reader)?;
    let grown = details.xmp_with_iptc().ok().flatten();
    let added = grown.map_or(0, |grown| {
        grown.len() - details.packets.first().map_or(0, Vec::len)
    });
    Ok(details.kept_size + added as u64)
}

pub fn with_profile(mut jpeg: Vec<u8>, profile: &[u8]) -> Vec<u8> {
    const START_LENGTH: usize = 2;
    const ONLY_PART: &[u8] = &[1, 1];
    let contents = [PROFILE_PREFIX, ONLY_PART, profile].concat();
    let length = u16::try_from(contents.len() + 2).expect("the profile fits in one segment");
    let segment = [&[0xFF, APP2], &length.to_be_bytes()[..], &contents].concat();
    jpeg.splice(START_LENGTH..START_LENGTH, segment);
    jpeg
}

fn skip_to_end_marker(reader: &mut (impl BufRead + Seek)) -> io::Result<()> {
    while next_marker(reader)? != END_OF_IMAGE {
        let length = segment_length(reader)?;
        reader.seek_relative(length)?;
    }
    Ok(())
}

fn find_extra(reader: &mut (impl BufRead + Seek)) -> io::Result<Option<Extra>> {
    let mut details = Details::default();
    let mut extra = None;
    let mut thumbnails = Vec::new();
    let mut before_scan = None;
    loop {
        let marker = next_marker(reader)?;
        if marker == END_OF_IMAGE {
            break;
        }
        if marker == START_OF_SCAN {
            before_scan.get_or_insert((details.orientation(), details.packets.len()));
        }
        let length = segment_length(reader)?;
        if !matches!(marker, APP1..=APP3 | APP13) {
            reader.seek_relative(length)?;
            continue;
        }
        let start = reader.stream_position()? + INDEX_PREFIX.len() as u64;
        let segment = read_segment(reader, length)?;
        details.add(marker, &segment);
        extra = extra.max(extra_in_segment(marker, &segment));
        if marker != APP2 {
            continue;
        }
        let listed = segment
            .strip_prefix(INDEX_PREFIX)
            .and_then(mpf::read_index)
            .unwrap_or_default();
        thumbnails.extend(
            listed
                .into_iter()
                .filter(|picture| picture.is_thumbnail)
                .map(|picture| start + picture.range.start..start + picture.range.end),
        );
    }

    let end = reader.stream_position()?;
    let mut contents = Vec::new();
    reader.read_to_end(&mut contents)?;
    let after_end = extra::after_end(&contents, |offset| {
        let position = end + offset as u64;
        thumbnails.iter().any(|range| range.contains(&position))
    });
    // Apps look for a rotation only before the pixels, but `cjxl` follows one that comes later.
    let has_late_rotation = before_scan.is_some_and(|(followed, packets)| {
        followed.unwrap_or(Orientation::UPRIGHT)
            != details.orientation().unwrap_or(Orientation::UPRIGHT)
            || details.is_turned_by_xmp(packets)
    });
    let late_rotation = has_late_rotation.then_some(Extra::UnclearRotation);
    let extra = extra.max(after_end).max(details.extended_metadata());
    Ok(extra.max(late_rotation))
}

fn extra_in_segment(marker: u8, segment: &[u8]) -> Option<Extra> {
    let starts_with_any =
        |prefixes: &[&[u8]]| prefixes.iter().any(|prefix| segment.starts_with(prefix));
    match marker {
        APP1 if starts_with_any(&THERMAL_PREFIXES) => Some(Extra::Picture),
        APP1 if segment.starts_with(EXTENDED_XMP_PREFIX) => Some(Extra::ExtendedMetadata),
        APP1 => extra::in_xmp(segment.strip_prefix(xmp::PREFIX)?),
        APP2 if segment.starts_with(GAIN_MAP_PREFIX) => Some(Extra::Picture),
        APP2 => {
            let listed = mpf::read_index(segment.strip_prefix(INDEX_PREFIX)?);
            let has_picture =
                listed.is_none_or(|listed| listed.iter().any(|picture| !picture.is_thumbnail));
            has_picture.then_some(Extra::Picture)
        }
        APP3 if !starts_with_any(&APP3_PREFIXES) => Some(Extra::Picture),
        _ => None,
    }
}

fn read_segments_before_scan(reader: &mut (impl BufRead + Seek)) -> io::Result<Option<Image>> {
    let mut details = Details::default();
    let mut extra = None;
    let mut frame = None;
    loop {
        let marker = next_marker(reader)?;
        if marker == END_OF_IMAGE {
            return Ok(None);
        }
        let length = segment_length(reader)?;
        match marker {
            START_OF_SCAN => break,
            APP1..=APP3 | APP13 => {
                let segment = read_segment(reader, length)?;
                details.add(marker, &segment);
                extra = extra.max(extra_in_segment(marker, &segment));
            }
            // C4, C8, and CC share the frame headers' range but mean something else.
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                let [bits, h1, h2, w1, w2, components] = read_array(reader)?;
                reader.seek_relative(length - 6)?;
                frame = Some((
                    Dimensions {
                        height: u16::from_be_bytes([h1, h2]).into(),
                        width: u16::from_be_bytes([w1, w2]).into(),
                    },
                    components,
                    u32::from(bits),
                ));
            }
            _ => reader.seek_relative(length)?,
        }
    }

    let extra = extra.max(details.extended_metadata());
    let extra = extra.max(details.xmp_with_iptc().err());
    let has_profile = !details.profile_parts.is_empty();
    let is_damaged = has_profile && details.has_damaged_profile();
    let has_risky_profile = has_profile && !icc::can_be_kept_in_jxl(&details.profile);
    let has_unusual_profile = has_profile && !describes_rgb(&details.profile);
    let has_replaced_profile = has_risky_profile && details.colours() != JpegColours::AsUsual;
    let extra = extra.max(is_damaged.then_some(Extra::DamagedProfile));
    let is_unclear = details.is_turned_by_xmp(0);
    let extra = extra.max(is_unclear.then_some(Extra::UnclearRotation));
    let orientation = details.orientation().unwrap_or(Orientation::UPRIGHT);
    Ok(
        frame.map(|(stored, components, bits_per_channel)| Image::Jpeg {
            colours: match components {
                // macOS ignores a profile for RGB beside grey, but a result would follow it. Its own HDR
                // profiles are exceptions, but only byte for byte.
                1 if has_profile
                    && !has_risky_profile
                    && !has_unusual_profile
                    && !icc::has_curve_of_srgb(&details.profile) =>
                {
                    JpegColours::Other
                }
                3 if has_unusual_profile || has_replaced_profile => JpegColours::Other,
                3 if !has_profile => details.colours(),
                _ => JpegColours::AsUsual,
            },
            dimensions: stored.displayed(orientation),
            features: Features {
                bits_per_channel,
                extra,
                has_risky_profile,
                loses_colours_as_webp: has_unusual_profile,
                range: Range::of_profile(&details.profile),
            },
            ink: match components {
                1 => Ink::Grey,
                4 => Ink::Cmyk,
                _ => Ink::Colour,
            },
            orientation,
        }),
    )
}

/// What a JPEG's segments say about its picture, as far as a result can keep it.
#[derive(Default)]
struct Details {
    /// Up to two different ones. There should be only one.
    exif: Vec<Vec<u8>>,
    /// How much there is of the metadata that every result keeps.
    kept_size: u64,
    /// Up to two different packets of XMP. There should be only one.
    packets: Vec<Vec<u8>>,
    /// Joined, because one that's too long for a segment carries on in the next.
    photoshop_resources: Vec<u8>,
    /// Its parts, joined in the order that they come in, as macOS joins them.
    profile: Vec<u8>,
    /// The number of each part, and how many parts it says there are.
    profile_parts: Vec<[u8; 2]>,
}

impl Details {
    fn add(&mut self, marker: u8, mut segment: &[u8]) {
        if let Some(packet) = segment.strip_prefix(xmp::PREFIX) {
            segment = &segment[..xmp::PREFIX.len() + xmp::without_padding(packet).len()];
        }
        if [APP1, APP2].contains(&marker)
            && KEPT_PREFIXES
                .iter()
                .any(|prefix| segment.starts_with(prefix))
        {
            self.kept_size += segment.len() as u64;
        }
        match marker {
            APP1 => {
                for (prefix, found) in [
                    (exif::PREFIX, &mut self.exif),
                    (xmp::PREFIX, &mut self.packets),
                ] {
                    let contents = segment.strip_prefix(prefix).map(<[u8]>::to_vec);
                    let is_new = |new: &Vec<u8>| !new.is_empty() && !found.contains(new);
                    if found.len() < 2 {
                        found.extend(contents.filter(is_new));
                    }
                }
            }
            APP2 => {
                if let Some([number, count, part @ ..]) = segment.strip_prefix(PROFILE_PREFIX) {
                    self.profile.extend(part);
                    self.profile_parts.push([*number, *count]);
                }
            }
            APP13 => {
                let resources = segment.strip_prefix(PHOTOSHOP_PREFIX);
                self.photoshop_resources
                    .extend_from_slice(resources.unwrap_or_default());
            }
            _ => {}
        }
    }

    /// How macOS draws the picture if it follows no profile.
    fn colours(&self) -> JpegColours {
        /// How far off macOS still takes them for ones that it knows, in hundred-thousandths.
        const TOLERANCE: u32 = 10;
        const TOLERANCE_OF_WHITE: u32 = 50;
        const USUAL_GAMMA: u32 = 220_000;

        let exif = self.exif.first();
        let exif::Calibration {
            gamma,
            primaries,
            white,
        } = exif.map_or_else(Default::default, |exif| exif::calibration(exif));
        let (Some(gamma), Some(primaries), Some(white)) = (gamma, primaries, white) else {
            // It takes from the XMP whatever the EXIF data lacks, but goes by nothing less than all three.
            let has_all = (gamma.is_some() || self.has_in_xmp("Gamma"))
                && (primaries.is_some() || self.has_in_xmp("PrimaryChromaticities"))
                && (white.is_some() || self.has_in_xmp("WhitePoint"));
            return if has_all {
                JpegColours::Other
            } else {
                JpegColours::AsUsual
            };
        };
        let are_those_of = |known: Coordinates| {
            are_near(&gamma, &[USUAL_GAMMA], TOLERANCE)
                && are_near(&primaries, &known.primaries, TOLERANCE)
                && are_near(&white, &known.white, TOLERANCE_OF_WHITE)
        };
        if are_those_of(Coordinates::ADOBE_RGB) {
            JpegColours::AdobeRgb
        } else if are_those_of(Coordinates::SRGB) {
            JpegColours::AsUsual
        } else {
            JpegColours::Other
        }
    }

    fn has_damaged_profile(&self) -> bool {
        let are_in_order = (1..)
            .zip(&self.profile_parts)
            .all(|(place, part)| part.map(usize::from) == [place, self.profile_parts.len()]);
        !are_in_order || icc::is_damaged(&self.profile)
    }

    fn has_in_xmp(&self, name: &str) -> bool {
        self.packets.iter().any(|packet| {
            // In UTF-16, half the bytes are zeros.
            let xmp = String::from_utf8_lossy(packet).replace('\0', "");
            xmp.contains(name)
        })
    }

    /// The rotation in the EXIF data, if it gives one.
    fn orientation(&self) -> Option<Orientation> {
        // Only in a JPEG does macOS follow a rotation tag that's missing the padding at its end.
        let tiff = [&self.exif.first()?[..], &[0; 2]].concat();
        exif::has_orientation(&tiff).then(|| exif::orientation(&tiff))
    }

    /// Whether any packet of XMP from the one at an index on could turn the picture. Apps follow EXIF
    /// data instead, if that gives a rotation.
    fn is_turned_by_xmp(&self, start: usize) -> bool {
        let mut packets = self.packets.iter().skip(start);
        self.orientation().is_none()
            && packets.any(|packet| xmp::orientation(packet) != Some(Orientation::UPRIGHT))
    }

    fn extended_metadata(&self) -> Option<Extra> {
        (self.exif.len() > 1 || self.packets.len() > 1).then_some(Extra::ExtendedMetadata)
    }

    fn xmp_with_iptc(&self) -> Result<Option<Vec<u8>>, Extra> {
        iptc::add_to_xmp(&self.photoshop_resources, None, &self.packets)
    }
}

fn read_details(reader: &mut (impl BufRead + Seek)) -> io::Result<Details> {
    let mut details = Details::default();
    loop {
        let marker = next_marker(reader)?;
        if marker == END_OF_IMAGE {
            return Ok(details);
        }
        let length = segment_length(reader)?;
        if [APP1, APP2, APP13].contains(&marker) {
            details.add(marker, &read_segment(reader, length)?);
        } else {
            reader.seek_relative(length)?;
        }
    }
}

/// Finds the next marker that isn't a restart marker, passing over any image data before it.
fn next_marker(reader: &mut impl BufRead) -> io::Result<u8> {
    loop {
        reader.skip_until(0xFF)?;
        let mut byte = 0xFF;
        while byte == 0xFF {
            [byte] = read_array(reader)?;
        }
        match byte {
            // An escaped FF, a reserved marker, restart markers, and the start of the image.
            0x00 | 0x01 | 0xD0..=0xD8 => {}
            marker => return Ok(marker),
        }
    }
}

/// The length of a segment's contents, without the two bytes that give the length itself.
fn segment_length(reader: &mut impl Read) -> io::Result<i64> {
    let length = i64::from(u16::from_be_bytes(read_array(reader)?));
    Ok((length - 2).max(0))
}

fn read_segment(reader: &mut impl Read, length: i64) -> io::Result<Vec<u8>> {
    let mut segment = Vec::new();
    reader
        .take(length.unsigned_abs())
        .read_to_end(&mut segment)
        .map(|_| segment)
}

fn read_array<const N: usize>(reader: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn none_if_cut_short<T>(result: io::Result<Option<T>>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => Ok(None),
        other => other,
    }
}
