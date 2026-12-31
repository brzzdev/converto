use std::array;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::RangeInclusive;

use flate2::read::ZlibDecoder;

use super::{
    Coordinates, D65, Dimensions, Extra, Features, Image, ImageColours, JxlCurve, JxlReading,
    LostMetadata, MisreadCurve, Motion, Orientation, PngMetadata, Range, are_near, exif,
    grey_gets_black_edge, icc, read_array, xmp,
};

pub const PROFILE: [u8; 4] = *b"iCCP";
pub const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1A\n";

const CHECKSUM_LENGTH: i64 = 4;
/// Where the first chunk ends, which every PNG has.
const HEADER_END: usize = 33;
/// Set in the kind of pixels that a PNG has, if each has its own transparency.
const HAS_ALPHA: u8 = 1 << 2;
/// Set in the kind of pixels that a PNG has, unless they're grey.
const HAS_COLOURS: u8 = 1 << 1;
/// Text that can hold either EXIF data or XMP, as a JPEG's `APP1` segments can.
const APP1_KEYWORDS: [&[u8]; 2] = [b"Raw profile type APP1\0", b"Raw profile type app1\0"];
const EXIF_KEYWORD: &[u8] = b"Raw profile type exif\0";
/// What the text chunks start with that every result keeps.
const KEPT_KEYWORDS: [&[u8]; 5] = [
    APP1_KEYWORDS[0],
    APP1_KEYWORDS[1],
    EXIF_KEYWORD,
    b"Raw profile type xmp\0",
    XMP_KEYWORD,
];
const LONGEST_KEYWORD: u32 = 80;
/// macOS and `cjxl` ignore any that's longer, compressed or not.
const LONGEST_FOLLOWED_TEXT: u32 = 8_000_000;
/// The most to read of EXIF data or XMP, because a small chunk could expand to fill the memory.
const LONGEST_KEPT_TEXT: u32 = 32_000_000;

/// More than any profile takes, because a small chunk could expand to fill the memory.
const LONGEST_PROFILE: u64 = 32_000_000;

const SRGB_GAMMA: u32 = 45_455;
const XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp\0";

/// Numbers that H.273 gives to primary colours or to a brightness curve.
const BT_709: u8 = 1;
const BT_2020: u8 = 9;
const DISPLAY_P3: u8 = 12;
const GAMMA_OF_2_2: u8 = 4;
const NTSC: u8 = 4;
const SRGB: u8 = 13;
const SRGB_NUMBERS: [u8; 2] = [BT_709, SRGB];

#[derive(Clone, Copy, Default)]
struct Channels {
    are_grey: bool,
    get_black_edge_if_grey: bool,
    have_transparency: bool,
}

impl Channels {
    /// Whether macOS would draw them wrongly in a JPEG XL, unless they're stored as RGB.
    const fn need_rgb(self) -> bool {
        self.are_grey && (self.have_transparency || self.get_black_edge_if_grey)
    }
}

/// Every value that a PNG gives, even where a decoder would ignore a repeated or misplaced one, except
/// for numbers that macOS ignores for their place or length. The coordinates and gammas are in
/// hundred-thousandths.
#[derive(Default)]
struct Colours {
    /// Each is the white point, then the red, green, and blue ones.
    coordinates: Vec<[u8; 32]>,
    gammas: Vec<u32>,
    has_ignored_numbers: bool,
    is_srgb: bool,
    /// Whether a chunk says so before a profile, which macOS then ignores.
    is_srgb_before_profile: bool,
    /// Those that H.273 gives to primary colours and brightness curves.
    numbers: Vec<[u8; 2]>,
    /// As much of the first one as can be read.
    profile: Option<Vec<u8>>,
}

impl Colours {
    fn add_profile(&mut self, profile: Vec<u8>) {
        self.is_srgb_before_profile |= self.is_srgb;
        self.profile.get_or_insert(profile);
    }

    /// Tells whether there was one that macOS ignores because it goes by sRGB instead.
    fn leave_out_unused_profile(&mut self) -> bool {
        let is_unused = match self.numbers.first() {
            Some(&numbers) if are_followed(numbers) => numbers == SRGB_NUMBERS,
            _ => self.is_srgb_before_profile,
        };
        is_unused && self.profile.take().is_some()
    }

    fn range(&self) -> Range {
        let curves = self.numbers.iter().map(|&[_, curve]| curve.into());
        let of_profile = self.profile.as_deref().map(Range::of_profile);
        let ranges = curves.map(Range::of_curve).chain(of_profile);
        ranges.max().unwrap_or(Range::Standard)
    }

    fn change_in_webp(&self, is_grey: bool) -> bool {
        if is_grey && self.profile.is_some() {
            return true;
        }
        // `cwebp` applies a gamma even if a profile or numbers replace it.
        let applies_gamma =
            !self.is_srgb && !self.gammas.iter().all(|&gamma| is_gamma_of_srgb(gamma));
        let numbers = self.numbers.first().copied();
        let numbers = numbers.filter(|numbers| are_followed(*numbers));
        if let Some(profile) = self.followed_profile() {
            // macOS writes numbers beside a profile that says the same.
            let differs = numbers.is_some_and(|numbers| !icc::says_the_same_as(profile, numbers));
            return applies_gamma || differs;
        }
        if let Some(numbers) = numbers {
            return applies_gamma || numbers != SRGB_NUMBERS;
        }
        !self.is_drawn_as_srgb(is_grey)
    }

    fn reading_in_jxl(&self, channels: Channels) -> JxlReading {
        match self.reading_if_seen(channels) {
            reading if !channels.need_rgb() => reading,
            reading @ (JxlReading::Misread { .. } | JxlReading::MisreadOriginal) => reading,
            _ => JxlReading::NeedsRgb(self.described(channels)),
        }
    }

    /// Goes by where macOS draws a JPEG XL more than one step out of 255 away from its PNG.
    fn reading_if_seen(&self, channels: Channels) -> JxlReading {
        let Some(numbers) = self.useful_numbers(channels) else {
            return self.reading_without_numbers(channels.are_grey);
        };
        let [primaries, curve] = numbers;
        let is_followed = are_followed(numbers);
        let is_drawn_as_hdr =
            is_followed && !channels.are_grey && Range::of_curve(curve.into()) == Range::High;
        if is_drawn_as_hdr || self.are_repeated(numbers) {
            return JxlReading::ReadProperly;
        }

        let has_bt_709_curve = icc::NUMBERS_OF_BT_709S_CURVE.contains(&curve);
        if !channels.are_grey && is_followed && has_bt_709_curve {
            return JxlReading::Misread {
                coordinates: if primaries == BT_2020 {
                    Coordinates::BT_2020
                } else {
                    Coordinates::SRGB
                },
                curve: MisreadCurve::BT_709_AS_DRAWN,
            };
        }

        // macOS draws a grey PNG as sRGB if it follows the numbers, whatever they are.
        let is_drawn_as_known = is_followed || self.is_standard_without_numbers(channels.are_grey);
        // It draws BT.709's curve like sRGB's in a JPEG XL, but not in a grey one.
        let is_read_as_drawn = if channels.are_grey {
            let becomes_rgb = channels.need_rgb() && matches!(primaries, BT_709 | DISPLAY_P3);
            curve == SRGB || (becomes_rgb && has_bt_709_curve)
        } else {
            is_followed || (primaries == BT_709 && has_bt_709_curve)
        };
        if is_drawn_as_known && is_read_as_drawn {
            JxlReading::ReadProperly
        } else {
            JxlReading::MisreadOriginal
        }
    }

    /// Gives the numbers that describe the colours, unless [`Self::has_needless_numbers`].
    fn useful_numbers(&self, channels: Channels) -> Option<[u8; 2]> {
        let numbers = self.numbers.first().copied();
        numbers.filter(|_| !self.has_needless_numbers(channels))
    }

    const fn has_only_ignored_numbers(&self) -> bool {
        self.has_ignored_numbers && self.numbers.is_empty()
    }

    /// Whether `cjxl` does better without the numbers that describe the colours, and nothing is lost
    /// either. They can say nothing, or repeat the rest.
    fn has_needless_numbers(&self, channels: Channels) -> bool {
        let Some(&numbers) = self.numbers.first() else {
            return false;
        };
        let [primaries, curve] = numbers;
        if Range::of_curve(curve.into()) == Range::High {
            return false;
        }
        let have_meanings = matches!(primaries, 1 | 4..=12 | 22) && matches!(curve, 1 | 4..=18);
        // macOS reads a gamma of 2.2 properly beside primary colours that a JPEG XL has no name for.
        let are_read_properly = curve == GAMMA_OF_2_2
            && match primaries {
                NTSC => !channels.need_rgb(),
                5..=7 => !channels.are_grey,
                _ => false,
            };
        !have_meanings || (self.are_repeated(numbers) && !are_read_properly)
    }

    /// Whether a gamma and coordinates say the same as the numbers. `ffmpeg` writes both.
    fn are_repeated(&self, [primaries, curve]: [u8; 2]) -> bool {
        let gamma = match curve {
            GAMMA_OF_2_2 => SRGB_GAMMA,
            5 => 35_714,
            _ => return false,
        };
        let (primaries, white) = match primaries {
            BT_709 => (Coordinates::SRGB.primaries, D65),
            NTSC => (
                [67_000, 33_000, 21_000, 71_000, 14_000, 8_000],
                [31_000, 31_600],
            ),
            5 => ([64_000, 33_000, 29_000, 60_000, 15_000, 6_000], D65),
            6 | 7 => ([63_000, 34_000, 31_000, 59_500, 15_500, 7_000], D65),
            9 => (Coordinates::BT_2020.primaries, D65),
            12 => ([68_000, 32_000, 26_500, 69_000, 15_000, 6_000], D65),
            _ => return false,
        };
        self.profile.is_none()
            && !self.is_srgb
            && self.gammas == [gamma]
            && self.coordinates.first().map(split_points) == Some(Coordinates { primaries, white })
    }

    fn reading_without_numbers(&self, is_grey: bool) -> JxlReading {
        /// `cjxl` refuses any less, and calls those just above linear.
        const KEPT: RangeInclusive<u32> = 13..=99_899;
        const NAMED_AS_DIGITAL_CINEMA: RangeInclusive<u32> = 38_362..=38_561;

        if self.profile.is_some() {
            return JxlReading::DependsOnProfile;
        }
        if self.is_srgb || (self.gammas.is_empty() && self.coordinates.is_empty()) {
            return JxlReading::ReadProperly;
        }
        if self.is_drawn_as_srgb(is_grey) {
            return JxlReading::OfSrgb;
        }
        // `cjxl` refuses a PNG with several.
        let &[gamma] = self.gammas.as_slice() else {
            return JxlReading::ReadProperly;
        };

        let coordinates = self.first_coordinates();
        if !is_grey && !coordinates.are_possible() {
            return JxlReading::MisreadWithCoordinates;
        }
        match JxlReading::of(JxlCurve::Gamma(gamma), (!is_grey).then_some(coordinates)) {
            JxlReading::Misread { .. }
                if !KEPT.contains(&gamma) || NAMED_AS_DIGITAL_CINEMA.contains(&gamma) =>
            {
                JxlReading::ReadProperly
            }
            reading => reading,
        }
    }

    /// What `cjxl` goes by. It can describe a gamma as a profile.
    fn described(&self, channels: Channels) -> ImageColours {
        if let Some([primaries, curve]) = self.useful_numbers(channels) {
            return ImageColours::numbered(primaries.into(), curve.into());
        }
        if self.is_standard_without_numbers(channels.are_grey) {
            ImageColours::Standard
        } else {
            ImageColours::Profile
        }
    }

    /// macOS ignores the same profiles in a PNG as it refuses in a JPEG XL.
    fn followed_profile(&self) -> Option<&[u8]> {
        let profile = self.profile.as_deref();
        profile.filter(|profile| icc::can_be_kept_in_jxl(profile))
    }

    /// Whether `cjxl` goes by a profile that macOS ignores.
    fn has_risky_profile(&self, reading: JxlReading) -> bool {
        let goes_by_profile = matches!(
            reading,
            JxlReading::DependsOnProfile | JxlReading::NeedsRgb(ImageColours::Profile)
        );
        goes_by_profile && self.profile.is_some() && self.followed_profile().is_none()
    }

    fn is_standard_without_numbers(&self, is_grey: bool) -> bool {
        self.profile.is_none() && self.is_drawn_as_srgb(is_grey)
    }

    /// Whether macOS draws it as sRGB if it follows no numbers or profile. It ignores coordinates
    /// without a gamma.
    fn is_drawn_as_srgb(&self, is_grey: bool) -> bool {
        /// How far from sRGB's a coordinate is before macOS tells them apart.
        const FROM_SRGB_POINT: u32 = 49;
        const READ_AS_SRGB: RangeInclusive<u32> = 45_445..=45_464;

        if self.is_srgb || self.gammas.is_empty() {
            return true;
        }
        let Coordinates { primaries, white } = self.first_coordinates();
        self.gammas.iter().all(|gamma| READ_AS_SRGB.contains(gamma))
            && are_near(&white, &D65, FROM_SRGB_POINT)
            && (is_grey || are_near(&primaries, &Coordinates::SRGB.primaries, FROM_SRGB_POINT))
    }

    /// Gives sRGB's if there are none.
    fn first_coordinates(&self) -> Coordinates {
        let coordinates = self.coordinates.first();
        coordinates.map_or(Coordinates::SRGB, split_points)
    }
}

/// Whether macOS goes by the numbers rather than by anything else that describes the colours.
fn are_followed([primaries, curve]: [u8; 2]) -> bool {
    const LINEAR: u8 = 8;
    let is_hdr = Range::of_curve(curve.into()) == Range::High;
    match primaries {
        BT_709 => is_hdr || matches!(curve, BT_709 | LINEAR | SRGB),
        BT_2020 => is_hdr || matches!(curve, LINEAR | SRGB | 14 | 15),
        DISPLAY_P3 => is_hdr || matches!(curve, LINEAR | SRGB),
        _ => false,
    }
}

/// Goes by the difference that `cwebp` ignores.
fn is_gamma_of_srgb(gamma: u32) -> bool {
    gamma.abs_diff(SRGB_GAMMA) <= SRGB_GAMMA / 20
}

/// They start with white.
fn split_points(points: &[u8; 32]) -> Coordinates {
    let coordinate = |index: usize| {
        let start = index * 4;
        u32::from_be_bytes(array::from_fn(|byte| points[start + byte]))
    };
    Coordinates {
        primaries: array::from_fn(|index| coordinate(index + 2)),
        white: array::from_fn(coordinate),
    }
}

pub fn mark_as_srgb(png: &mut Vec<u8>) {
    const CHUNK: [u8; 13] = *b"\0\0\0\x01sRGB\0\xAE\xCE\x1C\xE9";
    let end = HEADER_END.min(png.len());
    png.splice(end..end, CHUNK);
}

pub fn without_chunks(png: &[u8], unwanted: &[[u8; 4]]) -> Vec<u8> {
    const LENGTH_KIND_AND_CHECKSUM: usize = 12;
    let (signature, mut chunks) = png.split_at(SIGNATURE.len().min(png.len()));
    let mut kept = signature.to_vec();
    while let Some(&[l1, l2, l3, l4, ref kind @ ..]) = chunks.first_chunk::<8>() {
        let length = u32::from_be_bytes([l1, l2, l3, l4]) as usize;
        let end = (length + LENGTH_KIND_AND_CHECKSUM).min(chunks.len());
        let (chunk, rest) = chunks.split_at(end);
        if !unwanted.contains(kind) {
            kept.extend_from_slice(chunk);
        }
        chunks = rest;
    }
    kept
}

/// Adds up the chunks that hold metadata every result keeps.
pub fn metadata_size(reader: &mut (impl Read + Seek)) -> io::Result<u64> {
    let mut size = 0;
    reader.seek(SeekFrom::Start(SIGNATURE.len() as u64))?;
    while let Some([l1, l2, l3, l4, kind @ ..]) = read_array::<8>(reader)? {
        let length = u32::from_be_bytes([l1, l2, l3, l4]);
        let mut read = 0;
        let is_kept = match &kind {
            b"IEND" => break,
            b"eXIf" | b"iCCP" => true,
            b"iTXt" | b"tEXt" | b"zTXt" => {
                read = length.min(LONGEST_KEYWORD);
                let mut text = Vec::new();
                reader.take(read.into()).read_to_end(&mut text)?;
                KEPT_KEYWORDS
                    .iter()
                    .any(|keyword| text.starts_with(keyword))
            }
            _ => false,
        };
        if is_kept {
            size += u64::from(length);
        }
        reader.seek_relative(i64::from(length - read) + CHECKSUM_LENGTH)?;
    }
    Ok(size)
}

/// What a PNG says about its picture, beside what its colours are.
pub struct Details {
    /// Which way up each packet of XMP says it is, if that's clear. Leaves out any that macOS ignores.
    in_xmp: Vec<Option<Orientation>>,
    /// What a result keeps. Its rotation is the one that `NSImage` follows: from the first text chunk
    /// before the pixels that has any, or else from the first `eXIf` chunk, if that comes before them
    /// too. `ImageMagick` once wrote EXIF data as text, and `ExifTool` once wrote it after the pixels.
    pub metadata: PngMetadata,
}

/// Where EXIF data is. macOS prefers the later ones here.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum ExifPlace {
    Unfollowed,
    OwnChunk,
    FollowedText,
}

pub fn read_details(reader: &mut (impl Read + Seek)) -> io::Result<Result<Details, LostMetadata>> {
    let mut decompressed = Vec::new();
    let mut exif = None;
    let mut in_xmp = Vec::new();
    let mut reached_pixels = false;
    let mut xmp = None;
    reader.seek(SeekFrom::Start(SIGNATURE.len() as u64))?;
    while let Some([l1, l2, l3, l4, kind @ ..]) = read_array::<8>(reader)? {
        let length = u32::from_be_bytes([l1, l2, l3, l4]);
        reached_pixels |= kind == *b"IDAT";
        let read = match &kind {
            b"eXIf" => length,
            b"iTXt" | b"tEXt" | b"zTXt" => length.min(LONGEST_KEYWORD),
            _ => 0,
        };
        let mut chunk = Vec::new();
        reader.by_ref().take(read.into()).read_to_end(&mut chunk)?;
        let keyword = KEPT_KEYWORDS.iter().find(|it| chunk.starts_with(it));
        let left = length - read;
        if keyword.is_none() || length > LONGEST_KEPT_TEXT {
            reader.seek_relative(i64::from(left) + CHECKSUM_LENGTH)?;
        } else {
            reader.by_ref().take(left.into()).read_to_end(&mut chunk)?;
            reader.seek_relative(CHECKSUM_LENGTH)?;
        }

        if kind == *b"eXIf" {
            // macOS passes over one that starts as it would in a JPEG.
            let (place, mut tiff) = match chunk.strip_prefix(exif::PREFIX) {
                Some(tiff) => (ExifPlace::Unfollowed, tiff.to_vec()),
                None => (ExifPlace::OwnChunk, chunk),
            };
            if reached_pixels || place == ExifPlace::Unfollowed {
                exif::reset_orientation(&mut tiff);
            }
            if tiff.starts_with(b"II") || tiff.starts_with(b"MM") {
                let Ok(()) = add_exif(&mut exif, place, tiff) else {
                    return Ok(Err(LostMetadata));
                };
            }
            continue;
        }
        let Some(&keyword) = keyword else {
            continue;
        };
        let is_app1 = APP1_KEYWORDS.contains(&keyword);
        let mut read_text = |longest| {
            if length > LONGEST_KEPT_TEXT {
                return None;
            }
            let text = decode_text(kind, &chunk, keyword, longest, &mut decompressed)?;
            if keyword == XMP_KEYWORD {
                return Some(text.to_vec());
            }
            decode_digits(text)
        };
        let short = read_text(LONGEST_FOLLOWED_TEXT);
        let is_text_followed = matches!(exif, Some((ExifPlace::FollowedText, _)));
        let can_be_followed = short.is_some() && !is_app1 && !is_text_followed && !reached_pixels;
        let Some(contents) = short.or_else(|| read_text(LONGEST_KEPT_TEXT)) else {
            return Ok(Err(LostMetadata));
        };

        let packet = if is_app1 {
            contents.strip_prefix(xmp::PREFIX)
        } else {
            (keyword != EXIF_KEYWORD).then_some(&contents[..])
        };
        if let Some(packet) = packet {
            if can_be_followed {
                in_xmp.push(xmp::orientation(packet));
            }
            if packet.is_empty() {
                continue;
            }
            if xmp.get_or_insert_with(|| packet.to_vec()) != packet {
                return Ok(Err(LostMetadata));
            }
            continue;
        }
        let mut tiff = contents
            .strip_prefix(exif::PREFIX)
            .unwrap_or(&contents)
            .to_vec();
        let place = if can_be_followed && exif::has_orientation(&tiff) {
            ExifPlace::FollowedText
        } else if exif::is_exif(&tiff) {
            exif::reset_orientation(&mut tiff);
            ExifPlace::Unfollowed
        } else if is_app1 {
            return Ok(Err(LostMetadata));
        } else {
            continue;
        };
        let Ok(()) = add_exif(&mut exif, place, tiff) else {
            return Ok(Err(LostMetadata));
        };
    }

    let exif = exif.map(|(_, tiff)| tiff);
    Ok(Ok(Details {
        in_xmp,
        metadata: PngMetadata { exif, xmp },
    }))
}

/// Keeps the one that macOS follows first, unless they differ in more than their rotations.
fn add_exif(
    kept: &mut Option<(ExifPlace, Vec<u8>)>,
    place: ExifPlace,
    tiff: Vec<u8>,
) -> Result<(), LostMetadata> {
    if let Some((kept_place, kept)) = kept {
        let [upright, kept_upright] = [&tiff, &*kept].map(|tiff| {
            let mut tiff = tiff.clone();
            exif::reset_orientation(&mut tiff);
            tiff
        });
        if upright != kept_upright {
            return Err(LostMetadata);
        }
        if place <= *kept_place {
            return Ok(());
        }
    }
    *kept = Some((place, tiff));
    Ok(())
}

fn decode_text<'a>(
    kind: [u8; 4],
    chunk: &'a [u8],
    keyword: &[u8],
    longest: u32,
    decompressed: &'a mut Vec<u8>,
) -> Option<&'a [u8]> {
    const DEFLATE: u8 = 0;
    const END: usize = 1;

    let longest = longest as usize;
    let contents = chunk.strip_prefix(keyword)?;
    let (compression, mut text) = match &kind {
        b"iTXt" => {
            let (&[is_compressed, method], contents) = contents.split_first_chunk()?;
            let compression = match is_compressed {
                0 => None,
                1 => Some(method),
                _ => return None,
            };
            let mut parts = contents.splitn(3, |&byte| byte == b'\0');
            let (_language, _translated_keyword) = (parts.next()?, parts.next()?);
            (compression, parts.next()?)
        }
        b"zTXt" => {
            let (&method, text) = contents.split_first()?;
            (Some(method), text)
        }
        _ => (None, contents),
    };
    if let Some(method) = compression {
        if method != DEFLATE {
            return None;
        }
        let before_text = chunk.len() - text.len();
        let longest = longest.saturating_sub(before_text + END);
        decompressed.clear();
        let length = ZlibDecoder::new(text)
            .take(longest as u64 + 1)
            .read_to_end(decompressed)
            .ok()?;
        if length > longest {
            return None;
        }
        text = decompressed;
    } else if chunk.len() > longest {
        return None;
    }
    Some(text)
}

/// In its chunk, a profile comes after its name and how it's compressed.
fn read_profile(reader: &mut impl Read, length: u32) -> io::Result<Vec<u8>> {
    let mut chunk = Vec::new();
    reader.take(length.into()).read_to_end(&mut chunk)?;
    let mut parts = chunk.splitn(2, |&byte| byte == b'\0');
    let _name = parts.next();
    let mut profile = Vec::new();
    if let Some([_method, compressed @ ..]) = parts.next() {
        // Damage leaves whatever comes before it.
        let _ = ZlibDecoder::new(compressed)
            .take(LONGEST_PROFILE)
            .read_to_end(&mut profile);
    }
    Ok(profile)
}

/// The text is a name, how many bytes there are, and then each byte as two hexadecimal digits, on
/// lines of any length. Gives nothing if there are more digits than that.
fn decode_digits(text: &[u8]) -> Option<Vec<u8>> {
    let mut lines = text.strip_prefix(b"\n")?.splitn(3, |&byte| byte == b'\n');
    let (_name, length, digits) = (lines.next()?, lines.next()?, lines.next()?);
    let length: usize = str::from_utf8(length).ok()?.trim_start().parse().ok()?;
    let mut digits = digits
        .iter()
        .filter(|&&byte| byte != b'\n')
        .map(|&digit| char::from(digit).to_digit(16)?.try_into().ok());
    let mut contents = Vec::new();
    for _ in 0..length {
        let (high, low): (u8, u8) = (digits.next()??, digits.next()??);
        contents.push(high << 4 | low);
    }
    let has_more = digits.any(|digit| digit.is_some());
    (!has_more).then_some(contents)
}

pub fn read_kinds(reader: &mut (impl Read + Seek)) -> io::Result<Vec<[u8; 4]>> {
    let mut kinds = Vec::new();
    reader.seek(SeekFrom::Start(SIGNATURE.len() as u64))?;
    while let Some([l1, l2, l3, l4, kind @ ..]) = read_array::<8>(reader)? {
        kinds.push(kind);
        let length = u32::from_be_bytes([l1, l2, l3, l4]);
        reader.seek_relative(i64::from(length) + CHECKSUM_LENGTH)?;
    }
    Ok(kinds)
}

pub fn read_header(reader: &mut (impl Read + Seek)) -> io::Result<Option<Image>> {
    let mut colours = Colours::default();
    let mut stored = None;
    let mut features = Features::PLAIN;
    let mut channels = Channels::default();
    let mut has_details = false;
    let mut has_needless_numbers = false;
    let mut has_unused_profile = false;
    let mut jxl_reading = JxlReading::ReadProperly;
    let mut motion = Motion::Still;
    let mut reached_pixels = false;

    reader.seek(SeekFrom::Start(SIGNATURE.len() as u64))?;
    while let Some([l1, l2, l3, l4, kind @ ..]) = read_array::<8>(reader)? {
        let length = u32::from_be_bytes([l1, l2, l3, l4]);
        let mut read = 0;
        match &kind {
            b"IEND" => break,
            b"IDAT" if !reached_pixels => {
                reached_pixels = true;
                has_unused_profile = colours.leave_out_unused_profile();
                // macOS goes by what comes before the pixels.
                has_needless_numbers = colours.has_needless_numbers(channels);
                jxl_reading = colours.reading_in_jxl(channels);
            }
            b"IHDR" => {
                let Some([w1, w2, w3, w4, h1, h2, h3, h4, bits, kind]) = read_array(reader)? else {
                    break;
                };
                read = 10;
                let dimensions = Dimensions {
                    height: u32::from_be_bytes([h1, h2, h3, h4]),
                    width: u32::from_be_bytes([w1, w2, w3, w4]),
                };
                channels = Channels {
                    are_grey: kind & HAS_COLOURS == 0,
                    get_black_edge_if_grey: grey_gets_black_edge(dimensions, bits.into()),
                    have_transparency: kind & HAS_ALPHA != 0,
                };
                features.bits_per_channel = bits.into();
                stored = Some(dimensions);
            }
            b"acTL" if !reached_pixels => {
                let Some(count) = read_array(reader)? else {
                    break;
                };
                read = 4;
                if u32::from_be_bytes(count) > 1 {
                    motion = Motion::Animated;
                }
            }
            b"cHRM" => {
                colours.coordinates.extend(read_array(reader)?);
                read = 32;
            }
            // macOS ignores one like this, but `cjxl` doesn't.
            b"cICP" if reached_pixels || length != 4 => colours.has_ignored_numbers = true,
            b"cICP" => {
                colours.numbers.extend(read_array::<2>(reader)?);
                read = 2;
            }
            // One that comes before the pixels says that they're a frame themselves.
            b"fcTL" if reached_pixels => motion = Motion::Animated,
            b"gAMA" => {
                let gamma = read_array(reader)?.map(u32::from_be_bytes);
                colours.gammas.extend(gamma);
                read = 4;
            }
            b"iCCP" => {
                colours.add_profile(read_profile(reader, length)?);
                read = length.into();
            }
            b"sRGB" if !reached_pixels => colours.is_srgb = true,
            b"tRNS" if !reached_pixels => channels.have_transparency = true,
            b"eXIf" | b"iTXt" | b"tEXt" | b"zTXt" => has_details = true,
            _ => {}
        }
        reader.seek_relative(i64::from(length) - read + CHECKSUM_LENGTH)?;
    }

    let mut orientation = Orientation::UPRIGHT;
    if has_details {
        features.extra = match read_details(reader)? {
            Ok(Details { in_xmp, metadata }) => {
                if let Some(tiff) = metadata.exif {
                    orientation = exif::orientation(&tiff);
                }
                // Quick Look and Safari follow XMP instead of an `eXIf` chunk, even if it names no
                // rotation.
                let is_unclear = in_xmp.iter().any(|&in_xmp| in_xmp != Some(orientation));
                is_unclear.then_some(Extra::UnclearRotation)
            }
            Err(LostMetadata) => Some(Extra::LostMetadata),
        };
    }
    features.has_risky_profile = colours.has_risky_profile(jxl_reading);
    features.range = colours.range();
    features.loses_colours_as_webp = colours.change_in_webp(channels.are_grey);
    Ok(stored.map(|stored| Image::Png {
        dimensions: stored.displayed(orientation),
        features,
        has_needless_numbers: has_needless_numbers || colours.has_only_ignored_numbers(),
        has_unused_profile,
        jxl_reading,
        motion,
        orientation,
    }))
}
