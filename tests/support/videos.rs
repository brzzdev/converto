pub const CLIP: &str = "testsrc2=duration=1:rate=10:size=128x96";
/// Encodes at a quality high enough for any result to be much smaller.
pub const H264: &str = "-c:v libx264 -crf 1 -pix_fmt yuv420p";
