use std::fmt::{self, Display, Formatter};
use std::io::{self, ErrorKind};
use std::ops::ControlFlow;
use std::path::Path;
use std::process::Command;

use thiserror::Error;

use crate::cli::ImageFormat;
use crate::exec::{Ending, Exec};
use crate::plan::Conversion;
use crate::scan::{Dimensions, Format, Image, ScannedFile};

pub mod download;
pub mod ffmpeg;
pub mod ffprobe;
pub mod gif;
pub mod heif;
pub mod jxl;
pub mod live_photo;
pub(crate) mod pam;
pub mod sample;
pub mod webp;

#[cfg(not(target_os = "macos"))]
const INSTALLING: &str = "https://github.com/brzzdev/converto#installing";

/// Errors that say nothing about a video, since it holds everything it did before.
const HARMLESS_ERRORS: [&str; 2] = [
    // Version 8.0 gives this at the end of every Opus track.
    "Error parsing Opus packet header",
    "Referenced QT chapter track not found",
];

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Tool {
    Cjxl,
    Cwebp,
    Djxl,
    Dwebp,
    Ffmpeg,
    Ffprobe,
    Gif2webp,
    HeifDec,
    Webpmux,
}

impl Tool {
    const fn command(self) -> &'static str {
        match self {
            Self::Cjxl => "cjxl",
            Self::Cwebp => "cwebp",
            Self::Djxl => "djxl",
            Self::Dwebp => "dwebp",
            Self::Ffmpeg => "ffmpeg",
            Self::Ffprobe => "ffprobe",
            Self::Gif2webp => "gif2webp",
            Self::HeifDec => "heif-dec",
            Self::Webpmux => "webpmux",
        }
    }

    #[cfg(target_os = "macos")]
    const fn formula(self) -> &'static str {
        match self {
            Self::Cjxl | Self::Djxl => "jpeg-xl",
            Self::Cwebp | Self::Dwebp | Self::Gif2webp | Self::Webpmux => "webp",
            Self::Ffmpeg | Self::Ffprobe => "ffmpeg",
            Self::HeifDec => "libheif",
        }
    }

    #[cfg(target_os = "macos")]
    fn how_to_install(self) -> String {
        format!("Install it with `brew install {}`.", self.formula())
    }

    #[cfg(target_os = "macos")]
    fn how_to_update(self) -> String {
        format!("Update it with `brew upgrade {}`.", self.formula())
    }

    #[cfg(not(target_os = "macos"))]
    fn how_to_install(self) -> String {
        format!("How to install `{self}`: {INSTALLING}")
    }

    #[cfg(not(target_os = "macos"))]
    fn how_to_update(self) -> String {
        format!("How to update `{self}`: {INSTALLING}")
    }

    const fn minimum(self) -> Version {
        match self {
            Self::Cjxl | Self::Djxl => Version {
                major: 0,
                minor: 11,
            },
            Self::Cwebp | Self::Dwebp | Self::Gif2webp | Self::Webpmux => {
                Version { major: 1, minor: 5 }
            }
            Self::Ffmpeg | Self::Ffprobe => Version { major: 7, minor: 1 },
            Self::HeifDec => Version {
                major: 1,
                minor: 21,
            },
        }
    }

    /// How to do without it, as a sentence to follow another.
    const fn how_to_avoid(self) -> &'static str {
        match self {
            Self::Cjxl
            | Self::Cwebp
            | Self::Djxl
            | Self::Dwebp
            | Self::Gif2webp
            | Self::HeifDec
            | Self::Webpmux => "",
            Self::Ffmpeg => {
                " Or leave videos out with `--only images`, and BMPs and TIFFs with `--images webp`."
            }
            Self::Ffprobe => " Or leave videos out with `--only images`.",
        }
    }

    const fn version_flag(self) -> &'static str {
        match self {
            Self::Cjxl | Self::Djxl | Self::HeifDec => "--version",
            Self::Cwebp
            | Self::Dwebp
            | Self::Ffmpeg
            | Self::Ffprobe
            | Self::Gif2webp
            | Self::Webpmux => "-version",
        }
    }
}

impl Display for Tool {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.command())
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Version {
    major: u32,
    minor: u32,
}

impl Version {
    /// Finds the first word such as `0.11`, `v0.11.1`, `n7.1`, or `7.1-static` on the first line.
    /// `ffmpeg` gives the version of its compiler on the next.
    fn find(text: &str) -> Option<Self> {
        text.lines().next()?.split_whitespace().find_map(|word| {
            let mut numbers = word.trim_start_matches(['n', 'v']).split('.');
            let major = numbers.next()?.parse().ok()?;
            let minor = numbers.next()?;
            let digits = minor.find(|c: char| !c.is_ascii_digit());
            Some(Self {
                major,
                minor: minor[..digits.unwrap_or(minor.len())].parse().ok()?,
            })
        })
    }
}

impl Display for Version {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}", self.major, self.minor)
    }
}

/// A problem with a tool that stops the run.
#[derive(Debug, Error)]
pub enum ToolError {
    #[error("`{tool}` isn't installed, and converto needs version {} or later. {}{}", tool.minimum(), tool.how_to_install(), tool.how_to_avoid())]
    Missing { tool: Tool },
    #[error(
        "the installed `ffmpeg` was built without `{encoder}`, so it can't write {format}. Choose the other video format, or install another build"
    )]
    NoEncoder {
        encoder: &'static str,
        format: &'static str,
    },
    #[error("`{tool}` is version {found}, and converto needs {} or later. {}{}", tool.minimum(), tool.how_to_update(), tool.how_to_avoid())]
    TooOld { found: Version, tool: Tool },
    #[error("`{tool}` is installed but doesn't run: {reason}.{}", tool.how_to_avoid())]
    Unusable { reason: String, tool: Tool },
}

/// A tool that failed on one file.
#[derive(Debug, Error)]
pub enum ToolFailure {
    #[error("it's damaged: part of it is missing or can't be read")]
    DamagedOriginal,
    #[error("`{tool}` gave an error: {errors}")]
    Failed { errors: String, tool: Tool },
    #[error("`{tool}` couldn't be run: {source}")]
    NotRun { source: io::Error, tool: Tool },
    #[error("`{tool}` was stopped")]
    Stopped { tool: Tool },
    #[error("`{tool}` gave a report that converto can't read: {reason}")]
    Unreadable { reason: String, tool: Tool },
}

/// The tools it takes to read every original apart from HEIC, and to write its result and read it
/// back.
#[must_use]
pub fn needed(conversions: &[Conversion]) -> Vec<Tool> {
    let any = |is_needed: fn(&Conversion) -> bool| conversions.iter().any(is_needed);
    let mut tools = Vec::new();
    if any(|to| !to.becomes_webp() || matches!(to.image, Image::JpegXl { .. })) {
        tools.extend(jxl::TOOLS);
    }
    if any(|to| to.becomes_webp() || matches!(to.image, Image::WebP { .. })) {
        tools.extend(webp::TOOLS);
    }
    if any(Conversion::is_gif_to_webp) {
        tools.push(Tool::Gif2webp);
    }
    if any(|to| matches!(to.image, Image::Bmp { .. } | Image::Tiff { .. })) {
        tools.push(Tool::Ffmpeg);
    }
    tools
}

/// As [`needed`], but for images that are only in the cloud, going by their extensions.
#[must_use]
pub fn needed_after_download(images: &[ScannedFile], format: ImageFormat) -> Vec<Tool> {
    let any = |extension| images.iter().any(|image| image.has_extension(extension));
    let becomes_webp = format == ImageFormat::Webp;
    let mut tools = Vec::new();
    if images.is_empty() {
        return tools;
    }
    if !becomes_webp || any("jxl") {
        tools.extend(jxl::TOOLS);
    }
    if becomes_webp || any("gif") || any("webp") {
        tools.extend(webp::TOOLS);
    }
    if any("gif") {
        tools.push(Tool::Gif2webp);
    }
    let mut names = images.iter();
    if !becomes_webp && names.any(|image| image.seems(Format::Bmp) || image.seems(Format::Tiff)) {
        tools.push(Tool::Ffmpeg);
    }
    tools
}

/// Decodes a whole result, and gives its size as displayed if every pixel came out.
pub fn decode(
    exec: &impl Exec,
    format: ImageFormat,
    result: &Path,
) -> Result<Option<Dimensions>, ToolFailure> {
    match format {
        ImageFormat::Jxl | ImageFormat::JxlLossless => jxl::decode(exec, result),
        ImageFormat::Webp => webp::decode(exec, result),
    }
}

pub fn check_installed(exec: &impl Exec, tool: Tool) -> Result<(), ToolError> {
    match Version::find(&read_output(exec, tool, tool.version_flag())?) {
        Some(found) if found < tool.minimum() => Err(ToolError::TooOld { found, tool }),
        // A development build may have no readable version.
        _ => Ok(()),
    }
}

/// Runs a tool with a flag that makes it describe itself.
fn read_output(exec: &impl Exec, tool: Tool, flag: &str) -> Result<String, ToolError> {
    let mut output = Vec::new();
    let mut command = Command::new(tool.command());
    command.arg(flag);
    let unusable = |reason| ToolError::Unusable { reason, tool };

    let ending = exec.run(command, &mut |bytes| {
        output.extend_from_slice(bytes);
        ControlFlow::Continue(())
    });
    match ending {
        Err(error) if error.kind() == ErrorKind::NotFound => Err(ToolError::Missing { tool }),
        Err(error) => Err(unusable(error.to_string())),
        Ok(Ending::Failed { errors }) => Err(unusable(in_one_line(&errors))),
        Ok(Ending::Stopped) => Err(unusable("it was stopped".to_owned())),
        Ok(Ending::Finished { .. }) => Ok(String::from_utf8_lossy(&output).into_owned()),
    }
}

/// Passes over what a tool prints if it succeeds. [`run_without_errors`] is for when that means damage.
fn run(
    exec: &impl Exec,
    tool: Tool,
    command: Command,
    on_output: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    run_and_read_errors(exec, tool, command, on_output).map(drop)
}

/// Runs a tool, and gives what it wrote to standard error if it succeeded.
fn run_and_read_errors(
    exec: &impl Exec,
    tool: Tool,
    command: Command,
    on_output: &mut dyn FnMut(&[u8]),
) -> Result<String, ToolFailure> {
    run_until(exec, tool, command, &mut |bytes| {
        on_output(bytes);
        ControlFlow::Continue(())
    })
}

/// As [`run_and_read_errors`], but stops the tool if `on_output` breaks off.
fn run_until(
    exec: &impl Exec,
    tool: Tool,
    command: Command,
    on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
) -> Result<String, ToolFailure> {
    conclude(tool, exec.run(command, on_output))
}

fn conclude(tool: Tool, ending: io::Result<Ending>) -> Result<String, ToolFailure> {
    match ending {
        Err(source) => Err(ToolFailure::NotRun { source, tool }),
        Ok(Ending::Failed { errors }) => Err(ToolFailure::Failed {
            errors: in_one_line(&errors),
            tool,
        }),
        Ok(Ending::Finished { errors }) => {
            let errors: String = errors
                .split_inclusive('\n')
                .filter(|line| !HARMLESS_ERRORS.iter().any(|error| line.contains(error)))
                .collect();
            Ok(in_one_line(&errors))
        }
        Ok(Ending::Stopped) => Err(ToolFailure::Stopped { tool }),
    }
}

#[derive(Default)]
struct Lines {
    unfinished: Vec<u8>,
}

impl Lines {
    fn read(&mut self, bytes: &[u8], mut on_line: impl FnMut(&[u8])) {
        for &byte in bytes {
            if byte != b'\n' {
                self.unfinished.push(byte);
                continue;
            }
            on_line(&self.unfinished);
            self.unfinished.clear();
        }
    }
}

/// Runs a tool that can finish although it printed an error, which counts as failing.
fn run_without_errors(
    exec: &impl Exec,
    tool: Tool,
    command: Command,
    on_output: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    refuse_errors(tool, run_and_read_errors(exec, tool, command, on_output)?)
}

fn refuse_errors(tool: Tool, errors: String) -> Result<(), ToolFailure> {
    if !errors.is_empty() {
        return Err(ToolFailure::Failed { errors, tool });
    }
    Ok(())
}

/// Keeps only the start, since a damaged video can give an error for every frame.
fn in_one_line(errors: &str) -> String {
    const MOST_LINES: usize = 3;
    let lines: Vec<_> = errors.lines().take(MOST_LINES).collect();
    lines.join(" ").trim_end_matches('.').to_owned()
}
