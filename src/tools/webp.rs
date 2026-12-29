use std::path::Path;
use std::process::Command;

use super::pam::{Measure, Picture};
use super::{Tool, ToolFailure, run};
use crate::exec::Exec;
use crate::scan::{AnimatedWebp, Dimensions, MetadataKind};

pub const TOOLS: [Tool; 3] = [Tool::Cwebp, Tool::Dwebp, Tool::Webpmux];

/// The most bits a channel that WebP can store.
pub const MOST_BITS_PER_CHANNEL: u32 = 8;

/// The most pixels a side that WebP can store.
pub const LONGEST_SIDE: u32 = 16_383;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Encoding {
    /// Lossless, and large, for a file that is only a step on the way to a result.
    Intermediate,
    Lossless,
    Lossy,
}

impl Encoding {
    /// The encodings to choose the smallest result from.
    pub const CANDIDATES: [Self; 2] = [Self::Lossy, Self::Lossless];

    const fn flags(self) -> &'static [&'static str] {
        match self {
            Self::Intermediate => &["-z", "0"],
            Self::Lossless => &["-z", "6"],
            Self::Lossy => &["-q", "90", "-m", "6", "-sharp_yuv"],
        }
    }
}

/// Encodes a JPEG, PNG, WebP, or PAM file, adding the metadata that `cwebp` wouldn't find in it.
pub fn encode<'a>(
    exec: &impl Exec,
    encoding: Encoding,
    source: &Path,
    metadata: impl IntoIterator<Item = (MetadataKind, &'a Path)>,
    result: &Path,
) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::Cwebp.command());
    command
        .arg(source)
        .arg("-o")
        .arg(result)
        .args(encoding.flags())
        .args(["-metadata", "all", "-mt", "-quiet"]);
    run(exec, Tool::Cwebp, command, &mut |_| {})?;

    // `webpmux` adds only one at a time.
    for (kind, contents) in metadata {
        let kind = match kind {
            MetadataKind::ColourProfile => "icc",
            MetadataKind::Exif => "exif",
            MetadataKind::Xmp => "xmp",
        };
        let mut command = Command::new(Tool::Webpmux.command());
        command
            .args(["-set", kind])
            .args([contents, result])
            .arg("-o")
            .arg(result);
        run(exec, Tool::Webpmux, command, &mut |_| {})?;
    }
    Ok(())
}

/// Decodes a whole file, and gives its size if every pixel came out.
pub fn decode(exec: &impl Exec, result: &Path) -> Result<Option<Dimensions>, ToolFailure> {
    let mut measure = Measure::default();
    decode_to_pam(exec, result, &mut |bytes| measure.add(bytes))?;
    Ok(measure.dimensions())
}

/// Decodes every frame of an animation, and gives its size if every pixel came out. `dwebp` reads
/// only still pictures, so each frame goes into a file of its own first.
pub fn decode_animation(
    exec: &impl Exec,
    result: &Path,
    contents: &AnimatedWebp,
    frame: &Path,
) -> Result<Option<Dimensions>, ToolFailure> {
    for (number, &size) in (1..).zip(&contents.frame_sizes) {
        let mut command = Command::new(Tool::Webpmux.command());
        command
            .args(["-get", "frame", &number.to_string()])
            .arg(result)
            .arg("-o")
            .arg(frame);
        run(exec, Tool::Webpmux, command, &mut |_| {})?;
        if decode(exec, frame)? != Some(size) {
            return Ok(None);
        }
    }
    Ok(Some(contents.dimensions))
}

/// Decodes the pixels as they are stored, whatever the rotation tag says.
pub fn decode_picture(exec: &impl Exec, source: &Path) -> Result<Picture, ToolFailure> {
    let mut pam = Vec::new();
    decode_to_pam(exec, source, &mut |bytes| pam.extend_from_slice(bytes))?;
    Picture::parse(pam).ok_or_else(|| ToolFailure::Failed {
        errors: "it left out some pixels".to_owned(),
        tool: Tool::Dwebp,
    })
}

/// Decodes to a PNG of the pixels alone, without metadata.
pub fn decode_to_png(exec: &impl Exec, source: &Path, png: &Path) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::Dwebp.command());
    command
        .arg(source)
        .arg("-o")
        .arg(png)
        .args(["-mt", "-quiet"]);
    run(exec, Tool::Dwebp, command, &mut |_| {})
}

fn decode_to_pam(
    exec: &impl Exec,
    source: &Path,
    on_output: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::Dwebp.command());
    command
        .arg(source)
        .args(["-pam", "-mt", "-quiet", "-o", "-"]);
    run(exec, Tool::Dwebp, command, on_output)
}
