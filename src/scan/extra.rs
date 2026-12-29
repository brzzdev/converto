use super::Extra;

/// Names that belong to depth and gain maps, and appear in no other photo's XMP.
const PICTURE_NAMES: [&str; 4] = ["GDepth:", "GImage:", "HDRGainMap:", "hdrgm:"];

/// Finds what a photo's XMP says is stored with its main picture.
pub fn in_xmp(xmp: &[u8]) -> Option<Extra> {
    let xmp = String::from_utf8_lossy(xmp);
    let roles: Vec<_> = values(&xmp, ":Semantic").collect();
    let is_motion_photo = values(&xmp, ":MotionPhoto")
        .chain(values(&xmp, ":MicroVideo"))
        .any(|value| value == "1");
    if is_motion_photo || roles.contains(&"MotionPhoto") {
        return Some(Extra::Video);
    }
    let has_picture = roles.iter().any(|&role| role != "Primary")
        || PICTURE_NAMES.iter().any(|name| xmp.contains(name));
    has_picture.then_some(Extra::Picture)
}

/// Finds what is stored after the end of a photo's main picture, going by how each kind starts.
/// Pictures at offsets that `is_thumbnail` accepts are passed over.
pub fn after_end(contents: &[u8], is_thumbnail: impl Fn(usize) -> bool) -> Option<Extra> {
    const DEPTH_FROM_SAMSUNG: &[u8] = b"Shot_DepthMap_";
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF];
    const VIDEO_TYPE: &[u8] = b"ftyp";

    // The type follows a four-byte length, which is always short.
    let is_video = |start: &[u8]| start.starts_with(&[0, 0]) && start.get(4..8) == Some(VIDEO_TYPE);
    if contents.windows(8).any(is_video) {
        return Some(Extra::Video);
    }
    let has_depth = contents
        .windows(DEPTH_FROM_SAMSUNG.len())
        .any(|bytes| bytes == DEPTH_FROM_SAMSUNG);
    let has_picture = contents
        .windows(JPEG.len())
        .enumerate()
        .any(|(offset, bytes)| bytes == JPEG && !is_thumbnail(offset));
    (has_depth || has_picture).then_some(Extra::Picture)
}

/// Gives every value of an XMP property, whether it's stored as an attribute or an element.
fn values<'a>(xmp: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    xmp.split(name).skip(1).filter_map(|rest| {
        if let Some(element) = rest.strip_prefix('>') {
            return element.split('<').next().map(str::trim);
        }
        let quoted = rest.trim_start().strip_prefix('=')?.trim_start();
        let quote = quoted
            .chars()
            .next()
            .filter(|quote| "\"'".contains(*quote))?;
        quoted[1..].split(quote).next().map(str::trim)
    })
}
