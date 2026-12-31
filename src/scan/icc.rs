use std::ops::{Range, RangeInclusive};

use super::{MisreadCurve, ProfileReading, describes_rgb};

const HEADER_LENGTH: usize = 128;
const LAST_LEVEL: u8 = 255;
/// What comes before the five numbers of a power curve with a straight part at the start.
const SHORT_CURVE: &[u8] = b"para\0\0\0\0\0\x03\0\0";
/// H.273 has several for the same curve.
pub const NUMBERS_OF_BT_709S_CURVE: [u8; 4] = [1, 6, 14, 15];
const OPTIONAL_TAGS: [[u8; 4]; 2] = [*b"chad", *b"cprt"];
/// Without them, macOS ignores the profile in a PNG.
const REQUIRED_TAGS: [[u8; 4]; 2] = [*b"desc", *b"wtpt"];
/// The number that H.273 gives to sRGB's curve.
const SRGB: u8 = 13;

/// Those of Adobe RGB (1998), as red, green, and blue.
const PRIMARIES: [([u8; 4], [i32; 3]); 3] = [
    (*b"rXYZ", [0x9C18, 0x4FA5, 0x04FC]),
    (*b"gXYZ", [0x348D, 0xA02C, 0x0F95]),
    (*b"bXYZ", [0x2631, 0x102F, 0xBE9C]),
];

/// Makes a profile with the numbers of Adobe RGB (1998).
pub fn adobe_rgb() -> Vec<u8> {
    const COPYRIGHT: &[u8] = b"text\0\0\0\0No copyright, use freely\0";
    /// A gamma of 2 and 51/256.
    const CURVE: &[u8] = b"curv\0\0\0\0\0\0\0\x01\x02\x33";
    const NAME: &[u8] = b"Compatible with Adobe RGB (1998)\0";
    /// The name in other alphabets, of which there are none.
    const OTHER_NAMES: [u8; 78] = [0; 78];
    const WHITE: &[u8] = b"XYZ \0\0\0\0\0\0\xF3\x51\0\x01\0\0\0\x01\x16\xCC";

    let mut header = [0; HEADER_LENGTH];
    for (start, contents) in [
        (8, &b"\x02\x10"[..]),
        (20, b"XYZ "),
        (36, b"acsp"),
        // The white that every profile is measured against.
        (68, b"\0\0\xF6\xD6\0\x01\0\0\0\0\xD3\x2D"),
    ] {
        header[start..start + contents.len()].copy_from_slice(contents);
    }
    // With the length of the name.
    let description = [b"desc\0\0\0\0\0\0\0\x21", NAME, &OTHER_NAMES].concat();
    let mut tags = vec![
        (vec![*b"cprt"], COPYRIGHT.to_vec()),
        (vec![*b"desc"], description),
        (vec![*b"wtpt"], WHITE.to_vec()),
    ];
    tags.extend(primaries());
    tags.push((vec![*b"rTRC", *b"gTRC", *b"bTRC"], CURVE.to_vec()));
    write(&header, &tags).expect("its few tags are short")
}

/// Whether part of it is missing. macOS ignores a profile like that in most pictures, but `cjxl` doesn't,
/// and macOS can't open a JPEG XL that keeps one.
pub fn is_damaged(profile: &[u8]) -> bool {
    let is_whole = || {
        let length = usize::try_from(u32::from_be_bytes(*profile.first_chunk()?)).ok()?;
        let mut tags = tag_ranges(profile)?;
        Some(length <= profile.len() && tags.all(|(_, range)| range.end <= profile.len()))
    };
    !is_whole().unwrap_or(false)
}

/// Whether tables, rather than curves alone, turn its levels into colours or back. macOS draws a lossy
/// JPEG XL that keeps a profile like that in other colours.
pub fn has_tables(profile: &[u8]) -> bool {
    has_tables_to_colours(profile) || has_any(profile, &[*b"B2A0", *b"B2D0"])
}

fn has_tables_to_colours(profile: &[u8]) -> bool {
    has_any(profile, &[*b"A2B0", *b"A2B1"])
}

fn has_any(profile: &[u8], names: &[[u8; 4]]) -> bool {
    names.iter().any(|name| tag(profile, *name).is_some())
}

/// Whether macOS may not open a JPEG XL that keeps it, or it's for RGB and has tables.
pub fn is_risky_in_jxl(profile: &[u8]) -> bool {
    const TABLES: [&[u8]; 5] = [b"A2B", b"B2A", b"B2D", b"D2B", b"gamt"];
    if !can_be_kept_in_jxl(profile) {
        return true;
    }
    let is_table = |name: [u8; 4]| TABLES.iter().any(|table| name.starts_with(table));
    describes_rgb(profile)
        && tag_ranges(profile).is_some_and(|mut tags| tags.any(|(name, _)| is_table(name)))
}

/// Gives a profile that shows equal red, green, and blue as this one shows the same level of grey, or
/// nothing if it isn't a sound profile that describes a device's grey with a curve alone.
pub fn grey_as_rgb(profile: &[u8]) -> Option<Vec<u8>> {
    let header = profile.get(..HEADER_LENGTH)?;
    let is_for_device = [b"mntr", b"prtr", b"scnr"].contains(&header[12..16].as_array()?);
    let is_supported = is_for_device && &header[16..24] == b"GRAYXYZ ";
    if !is_supported || tag(profile, *b"A2B0").is_some() {
        return None;
    }

    let mut tags = Vec::new();
    for name in REQUIRED_TAGS {
        tags.push((vec![name], tag(profile, name)?.to_vec()));
    }
    for name in OPTIONAL_TAGS {
        tags.extend(tag(profile, name).map(|tag| (vec![name], tag.to_vec())));
    }
    // Any that add up to white leave grey alone, but with sRGB's or Display P3's, `cjxl` would store a
    // plain gamma so that macOS misreads it.
    tags.extend(primaries());
    let curve = whole_curve(tag(profile, *b"kTRC")?)?;
    tags.push((vec![*b"rTRC", *b"gTRC", *b"bTRC"], with_offsets(curve)));
    write(header, &tags)
}

/// Whether macOS draws a lossy JPEG XL that keeps the profile black, because its curve has an almost flat
/// part at the start, even one that ends at zero.
pub fn has_flat_start(profile: &[u8]) -> bool {
    /// In 65,536ths. macOS copes with ten of them, but not with two.
    const LEAST_SLOPE: i32 = 64;
    curves(profile).any(|curve| {
        let slope = curve.get(24..28).and_then(<[u8]>::as_array);
        let has_part_at_start = [b"para\0\0\0\0\0\x03", b"para\0\0\0\0\0\x04"]
            .iter()
            .any(|kind| curve.starts_with(*kind));
        has_part_at_start && slope.is_some_and(|slope| i32::from_be_bytes(*slope) < LEAST_SLOPE)
    })
}

/// Tells how macOS draws a picture with the profile, which `cjxl` describes with this curve.
pub fn reading(profile: &[u8], described: MisreadCurve) -> ProfileReading {
    /// macOS follows them instead of the curve, and draws only some of the rest as they say.
    const NUMBERS_OF_BT_709: &[u8] = &[1, 1];
    if let Some(numbers) = numbers(profile) {
        let are_of_bt_709 = numbers.starts_with(NUMBERS_OF_BT_709);
        return if are_of_bt_709 && described == MisreadCurve::Bt709 {
            ProfileReading::ByName
        } else {
            ProfileReading::Unknown
        };
    }
    let mut readings = curves(profile).map(|curve| reading_of_curve(curve, described));
    match readings.next() {
        Some(first) if readings.all(|reading| reading == first) => first,
        _ => ProfileReading::Unknown,
    }
}

fn reading_of_curve(curve: &[u8], described: MisreadCurve) -> ProfileReading {
    if is_lightened(curve) {
        return ProfileReading::Lightened;
    }
    match curve.strip_prefix(SHORT_CURVE) {
        Some(numbers) if described == MisreadCurve::Bt709 => {
            if is_known_as_bt_709(numbers) {
                ProfileReading::ByName
            } else {
                ProfileReading::Unknown
            }
        }
        _ => ProfileReading::AsWritten,
    }
}

/// Whether macOS opens a JPEG XL that keeps the profile. It opens a PNG with any of them.
pub fn can_be_kept_in_jxl(profile: &[u8]) -> bool {
    if is_damaged(profile) {
        return false;
    }
    let has_known_numbers = numbers(profile).is_none_or(|numbers| {
        matches!(numbers, [1 | 5 | 9 | 11 | 12, 1 | 6 | 8 | 13..=16 | 18, ..])
    });
    let has_known_version = matches!(profile[8], 2 | 4);
    has_known_numbers
        && has_known_version
        && has_sound_tags(profile)
        && has_known_conversion(profile)
}

/// Whether macOS may not open a JPEG XL made from RGB pixels beside the profile. One for grey is left out.
pub fn is_risky_beside_rgb(profile: &[u8]) -> bool {
    describes_rgb(profile) && !can_be_kept_in_jxl(profile)
}

/// Whether each tag that macOS reads the colours from is whole, and each table says that it takes and
/// gives as many numbers as its name calls for. In some printers' profiles, `gamt` doesn't.
fn has_sound_tags(profile: &[u8]) -> bool {
    /// How many numbers describe a colour apart from any device.
    const CONNECTING: u8 = 3;
    const LENGTH_OF_NUMBERS: usize = 12;
    const LENGTH_OF_PRIMARY: usize = 20;
    let device = if describes_rgb(profile) { 3 } else { 1 };
    let is_sound = |(name, range): ([u8; 4], Range<usize>)| {
        let Some(tag) = profile.get(range) else {
            return false;
        };
        let channels = match &name {
            // Apple's own curves, which macOS reads only in this form.
            b"aabg" | b"aagg" | b"aarg" => {
                return tag.starts_with(b"para") && whole_curve(tag).is_some();
            }
            b"bTRC" | b"gTRC" | b"kTRC" | b"rTRC" => return whole_curve(tag).is_some(),
            b"bXYZ" | b"gXYZ" | b"rXYZ" => return tag.len() >= LENGTH_OF_PRIMARY,
            b"cicp" => return tag.len() >= LENGTH_OF_NUMBERS,
            b"gamt" => [CONNECTING, 1],
            [b'A', b'2', b'B', _] => [device, CONNECTING],
            [b'B', b'2', b'A', _] => [CONNECTING, device],
            _ => return true,
        };
        tag.get(8..10) == Some(&channels)
    };
    tag_ranges(profile).is_some_and(|mut tags| tags.all(is_sound))
}

/// Whether macOS can turn its levels into colours, and back again unless it's for a camera or scanner.
fn has_known_conversion(profile: &[u8]) -> bool {
    let has = |names: &[[u8; 4]]| names.iter().all(|name| tag(profile, *name).is_some());
    let class = &profile[12..16];
    let connects_through = &profile[20..24];
    if !matches!(connects_through, b"Lab " | b"XYZ ") {
        return false;
    }
    if !describes_rgb(profile) {
        return matches!(class, b"mntr" | b"prtr" | b"scnr") && has(&[*b"kTRC"]);
    }

    let has_tables_both_ways = has(&[*b"A2B0", *b"B2A0"]);
    let has_curves = connects_through == b"XYZ "
        && has(&[*b"bTRC", *b"bXYZ", *b"gTRC", *b"gXYZ", *b"rTRC", *b"rXYZ"]);
    match class {
        b"mntr" => has_tables_both_ways || has_curves,
        b"prtr" | b"spac" => has_tables_both_ways,
        b"scnr" => has(&[*b"A2B0"]) || has_curves,
        _ => false,
    }
}

/// Whether macOS draws RGB in the same colours by the profile as by these numbers, which H.273 gives to
/// primary colours and a brightness curve.
pub fn says_the_same_as(profile: &[u8], [primaries, curve]: [u8; 2]) -> bool {
    /// Those of red, green, and blue, in 65,536ths.
    type Coordinates = [[i32; 3]; 3];
    const BT_709: Coordinates = [
        [0x6FA2, 0x38F5, 0x0390],
        [0x6299, 0xB785, 0x18DA],
        [0x24A0, 0x0F84, 0xB6CF],
    ];
    const BT_2020: Coordinates = [
        [0xAC69, 0x476F, -0x7F],
        [0x2A69, 0xACE3, 0x07AD],
        [0x2003, 0x0BAD, 0xCBFE],
    ];
    const DISPLAY_P3: Coordinates = [
        [0x83DF, 0x3DBF, -0x45],
        [0x4ABF, 0xB137, 0x0AB9],
        [0x2838, 0x110B, 0xC8B9],
    ];
    const TOLERANCE: u32 = 24;

    if let Some(&[own_primaries, own_curve, ..]) = numbers(profile) {
        let has_bt_709s_curve = |curve| NUMBERS_OF_BT_709S_CURVE.contains(&curve);
        return own_primaries == primaries
            && (own_curve == curve || (has_bt_709s_curve(own_curve) && has_bt_709s_curve(curve)));
    }
    let known = match primaries {
        1 => BT_709,
        9 => BT_2020,
        12 => DISPLAY_P3,
        _ => return false,
    };
    let mut pairs = [*b"rXYZ", *b"gXYZ", *b"bXYZ"].into_iter().zip(known);
    let has_primaries = pairs.all(|(name, known)| {
        let found = tag(profile, name).and_then(|tag| tag.get(8..20));
        found.is_some_and(|found| {
            let mut pairs = fixed_numbers(found).zip(known);
            pairs.all(|(found, known)| found.abs_diff(known) <= TOLERANCE)
        })
    });
    has_primaries && has_curve(profile, curve)
}

/// Whether macOS draws grey in the same levels by a profile for RGB as by sRGB's curve.
pub fn has_curve_of_srgb(profile: &[u8]) -> bool {
    match numbers(profile) {
        Some(numbers) => numbers.get(1) == Some(&SRGB),
        None => has_curve(profile, SRGB),
    }
}

/// Goes by the number that H.273 gives to the curve.
fn has_curve(profile: &[u8], number: u8) -> bool {
    const LINEAR: u8 = 8;
    const LINEAR_CURVE: PowerCurve = [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    const SRGB_CURVE: PowerCurve = [
        2.4,
        1.0 / 1.055,
        0.055 / 1.055,
        1.0 / 12.92,
        0.040_45,
        0.0,
        0.0,
    ];
    /// How much of a linear step the darkest step of sRGB's curve is.
    const DARKEST_STEP: f64 = 1.0 / 12.92;
    !has_tables_to_colours(profile)
        && curves(profile).all(|curve| match number {
            LINEAR => is_near(curve, &LINEAR_CURVE, DARKEST_STEP),
            SRGB => is_near(curve, &SRGB_CURVE, 1.0),
            _ => {
                NUMBERS_OF_BT_709S_CURVE.contains(&number)
                    && reading_of_curve(curve, MisreadCurve::Bt709) == ProfileReading::ByName
            }
        })
}

/// Whether a curve never strays from a known one by more than this many steps out of 255.
fn is_near(curve: &[u8], known: &PowerCurve, steps: f64) -> bool {
    (0..=LAST_LEVEL).all(|level| {
        let known_light = |level: f64| light_of_power(known, level / f64::from(LAST_LEVEL));
        let least = known_light((f64::from(level) - steps).max(0.0));
        let most = known_light(f64::from(level) + steps);
        light(curve, level).is_some_and(|light| (least..=most).contains(&light))
    })
}

/// The number that H.273 gives to its brightness curve, if the profile has it.
pub fn curve_number(profile: &[u8]) -> Option<u32> {
    let curve = numbers(profile)?.get(1)?;
    Some(u32::from(*curve))
}

/// Those that H.273 gives to primary colours and brightness curves, if the profile has them.
fn numbers(profile: &[u8]) -> Option<&[u8]> {
    tag(profile, *b"cicp").map(|tag| &tag[8..])
}

/// macOS makes a curve at least as steep as a sixteenth if it's written as an exponent alone, unless
/// that's exactly 2.2.
fn is_lightened(curve: &[u8]) -> bool {
    const EXEMPT: [u8; 4] = [0, 2, 0x33, 0x33];
    const EXPONENT_ALONE: &[u8] = b"para\0\0\0\0\0\0\0\0";
    curve
        .strip_prefix(EXPONENT_ALONE)
        .is_some_and(|exponent| !exponent.starts_with(&EXEMPT))
}

/// Whether macOS takes the numbers for BT.709's, which it does for few others.
fn is_known_as_bt_709(numbers: &[u8]) -> bool {
    /// In 65,536ths.
    const KNOWN: [RangeInclusive<i32>; 5] = [
        0x2_38E3..=0x2_38E5,
        0xE8E0..=0xE8F0,
        0x1710..=0x1720,
        0x38E3..=0x38E5,
        0x14BC..=0x14CC,
    ];
    KNOWN
        .iter()
        .zip(fixed_numbers(numbers))
        .all(|(known, number)| known.contains(&number))
}

/// Those that ICC writes in 65,536ths.
fn fixed_numbers(numbers: &[u8]) -> impl Iterator<Item = i32> {
    let (numbers, _) = numbers.as_chunks();
    numbers.iter().map(|number| i32::from_be_bytes(*number))
}

fn curves(profile: &[u8]) -> impl Iterator<Item = &[u8]> {
    [*b"bTRC", *b"gTRC", *b"kTRC", *b"rTRC"]
        .into_iter()
        .filter_map(|name| tag(profile, name))
}

/// Passes over a tag too short to say its own type, because macOS opens no picture whose profile has one.
fn tag(profile: &[u8], name: [u8; 4]) -> Option<&[u8]> {
    const SHORTEST: usize = 8;
    let (_, range) = tag_ranges(profile)?.find(|(found, _)| *found == name)?;
    profile.get(range).filter(|tag| tag.len() >= SHORTEST)
}

/// The name of each tag, and where it says that it is. Gives nothing if the list of them is cut short.
fn tag_ranges(profile: &[u8]) -> Option<impl Iterator<Item = ([u8; 4], Range<usize>)>> {
    let (count, table) = profile.get(HEADER_LENGTH..)?.split_first_chunk()?;
    let count = usize::try_from(u32::from_be_bytes(*count)).ok()?;
    let (entries, _) = table.as_chunks::<12>();
    Some(entries.get(..count)?.iter().map(|entry| {
        let &[n1, n2, n3, n4, o1, o2, o3, o4, l1, l2, l3, l4] = entry;
        let start = u32::from_be_bytes([o1, o2, o3, o4]) as usize;
        let length = u32::from_be_bytes([l1, l2, l3, l4]) as usize;
        ([n1, n2, n3, n4], start..start.saturating_add(length))
    }))
}

/// Gives nothing for a curve that's cut short, because macOS wouldn't open the picture.
fn whole_curve(tag: &[u8]) -> Option<&[u8]> {
    const START: usize = 12;
    let &[t1, t2, t3, t4, _, _, _, _, n1, n2, n3, n4] = tag.first_chunk::<START>()?;
    let length = match &[t1, t2, t3, t4] {
        b"curv" => usize::try_from(u32::from_be_bytes([n1, n2, n3, n4])).ok()? * 2,
        b"para" => [1, 3, 4, 5, 7].get(usize::from(u16::from_be_bytes([n1, n2])))? * 4,
        _ => return None,
    };
    tag.get(..START + length)
}

/// The numbers of a power curve with a straight part at the start, in the order that ICC gives them.
type PowerCurve = [f64; 7];

/// Gives how much light a level from 0 to 255 stands for, unless the curve is damaged.
fn light(curve: &[u8], level: u8) -> Option<f64> {
    let (kind, numbers) = whole_curve(curve)?.split_at_checked(12)?;
    let whole = f64::from(level) / f64::from(LAST_LEVEL);
    if kind.starts_with(b"para") {
        let numbers: Vec<_> = fixed_numbers(numbers)
            .map(|number| f64::from(number) / 65_536.0)
            .collect();
        let curve = match numbers[..] {
            [exponent] => [exponent, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            [exponent, scale, offset] => [exponent, scale, offset, 0.0, 0.0, 0.0, 0.0],
            [exponent, scale, offset, added] => [exponent, scale, offset, 0.0, 0.0, added, 0.0],
            [exponent, scale, offset, slope, start] => {
                [exponent, scale, offset, slope, start, 0.0, 0.0]
            }
            _ => *numbers.as_array()?,
        };
        return Some(light_of_power(&curve, whole));
    }

    let (points, _) = numbers.as_chunks();
    let point = |index: usize| Some(f64::from(u16::from_be_bytes(*points.get(index)?)));
    match points.len() {
        0 => Some(whole),
        1 => Some(whole.powf(point(0)? / 256.0)),
        count => {
            let place = usize::from(level) * (count - 1);
            let last_level = usize::from(LAST_LEVEL);
            let before = point(place / last_level)?;
            let after = point(place.div_ceil(last_level))?;
            let way = f64::from(u8::try_from(place % last_level).ok()?) / f64::from(LAST_LEVEL);
            Some((before + (after - before) * way) / f64::from(u16::MAX))
        }
    }
}

fn light_of_power(curve: &PowerCurve, level: f64) -> f64 {
    let [exponent, scale, offset, slope, start, added, added_at_start] = curve;
    if level >= *start {
        (scale * level + offset).max(0.0).powf(*exponent) + added
    } else {
        slope * level + added_at_start
    }
}

/// macOS draws greys too dark with BT.709's curve in an RGB profile, but not if the curve is written with
/// the two offsets that ICC allows, here of zero.
fn with_offsets(curve: &[u8]) -> Vec<u8> {
    match curve.strip_prefix(SHORT_CURVE) {
        Some(numbers) => [b"para\0\0\0\0\0\x04\0\0", numbers, &[0; 8]].concat(),
        None => curve.to_vec(),
    }
}

fn primaries() -> impl Iterator<Item = Tag> {
    PRIMARIES.into_iter().map(|(name, coordinates)| {
        let coordinates = coordinates.map(i32::to_be_bytes);
        let contents = [b"XYZ \0\0\0\0", coordinates.as_flattened()].concat();
        (vec![name], contents)
    })
}

/// The names of a tag, and its contents.
type Tag = (Vec<[u8; 4]>, Vec<u8>);

/// Writes each tag's contents once, whatever number of names it has.
fn write(header: &[u8], tags: &[Tag]) -> Option<Vec<u8>> {
    let number = |length: usize| Some(u32::try_from(length).ok()?.to_be_bytes());
    let count = tags.iter().map(|(names, _)| names.len()).sum();
    let mut table = number(count)?.to_vec();
    let mut contents = Vec::new();
    let start = HEADER_LENGTH + table.len() + count * 12;
    for (names, tag) in tags {
        for name in names {
            table.extend(name);
            table.extend(number(start + contents.len())?);
            table.extend(number(tag.len())?);
        }
        contents.extend(tag);
        contents.resize(contents.len().next_multiple_of(4), 0);
    }

    let mut profile = [header, &table, &contents].concat();
    profile[..4].copy_from_slice(&number(start + contents.len())?);
    // macOS opens no picture whose RGB profile is a printer's.
    profile[12..20].copy_from_slice(b"mntrRGB ");
    // The checksum, which is optional.
    profile[84..100].fill(0);
    Some(profile)
}
