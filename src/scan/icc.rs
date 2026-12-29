const HEADER_LENGTH: usize = 128;
const OPTIONAL_TAGS: [[u8; 4]; 2] = [*b"chad", *b"cprt"];
/// Without them, macOS ignores the profile in a PNG.
const REQUIRED_TAGS: [[u8; 4]; 2] = [*b"desc", *b"wtpt"];

/// Those of Adobe RGB (1998), as red, green, and blue. Any that add up to white leave grey alone, but
/// with sRGB's or Display P3's, `cjxl` would store a plain gamma so that macOS misreads it.
const PRIMARIES: [([u8; 4], [i32; 3]); 3] = [
    (*b"rXYZ", [0x9C18, 0x4FA5, 0x04FC]),
    (*b"gXYZ", [0x348D, 0xA02C, 0x0F95]),
    (*b"bXYZ", [0x2631, 0x102F, 0xBE9C]),
];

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
    for (name, coordinates) in PRIMARIES {
        let coordinates = coordinates.map(i32::to_be_bytes);
        let tag = [b"XYZ \0\0\0\0", coordinates.as_flattened()].concat();
        tags.push((vec![name], tag));
    }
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

/// Whether macOS draws dark levels lighter than the profile says. It makes the curve at least as steep as
/// a sixteenth if that's written as an exponent alone, unless it's exactly 2.2.
pub fn has_lightened_curve(profile: &[u8]) -> bool {
    const EXEMPT: [u8; 4] = [0, 2, 0x33, 0x33];
    const EXPONENT_ALONE: &[u8] = b"para\0\0\0\0\0\0\0\0";
    curves(profile)
        .filter_map(|curve| curve.strip_prefix(EXPONENT_ALONE))
        .any(|exponent| !exponent.starts_with(&EXEMPT))
}

fn curves(profile: &[u8]) -> impl Iterator<Item = &[u8]> {
    [*b"bTRC", *b"gTRC", *b"kTRC", *b"rTRC"]
        .into_iter()
        .filter_map(|name| tag(profile, name))
}

/// Passes over a tag too short to say its own type, because macOS opens no picture whose profile has one.
fn tag(profile: &[u8], name: [u8; 4]) -> Option<&[u8]> {
    const SHORTEST: usize = 8;
    let (count, table) = profile.get(HEADER_LENGTH..)?.split_first_chunk()?;
    let count = usize::try_from(u32::from_be_bytes(*count)).ok()?;
    let (entries, _) = table.as_chunks::<12>();
    let entry = entries
        .iter()
        .take(count)
        .find(|entry| entry[..4] == name)?;
    let &[.., o1, o2, o3, o4, l1, l2, l3, l4] = entry;
    let start = usize::try_from(u32::from_be_bytes([o1, o2, o3, o4])).ok()?;
    let length = usize::try_from(u32::from_be_bytes([l1, l2, l3, l4])).ok()?;
    let tag = profile.get(start..)?.get(..length)?;
    (length >= SHORTEST).then_some(tag)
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

/// macOS draws greys too dark with BT.709's curve in an RGB profile, but not if the curve is written with
/// the two offsets that ICC allows, here of zero.
fn with_offsets(curve: &[u8]) -> Vec<u8> {
    match curve.strip_prefix(b"para\0\0\0\0\0\x03\0\0") {
        Some(numbers) => [b"para\0\0\0\0\0\x04\0\0", numbers, &[0; 8]].concat(),
        None => curve.to_vec(),
    }
}

/// Writes each tag's contents once, whatever number of names it has.
fn write(grey_header: &[u8], tags: &[(Vec<[u8; 4]>, Vec<u8>)]) -> Option<Vec<u8>> {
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

    let mut profile = [grey_header, &table, &contents].concat();
    profile[..4].copy_from_slice(&number(start + contents.len())?);
    // macOS opens no picture whose RGB profile is a printer's.
    profile[12..20].copy_from_slice(b"mntrRGB ");
    // The checksum, which is optional.
    profile[84..100].fill(0);
    Some(profile)
}
