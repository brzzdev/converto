use std::fmt::{self, Display, Formatter};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Command;

use thiserror::Error;

use crate::cli::ImageFormat;
use crate::exec::{Ending, Exec};
use crate::plan::Conversion;
use crate::scan::{Dimensions, Image};

pub mod jxl;
mod pam;
pub mod webp;

#[cfg(not(target_os = "macos"))]
const INSTALLING: &str = "https://github.com/brzzdev/converto#installing";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tool {
    Cjxl,
    Cwebp,
    Djxl,
    Dwebp,
    Webpmux,
}

impl Tool {
    const fn command(self) -> &'static str {
        match self {
            Self::Cjxl => "cjxl",
            Self::Cwebp => "cwebp",
            Self::Djxl => "djxl",
            Self::Dwebp => "dwebp",
            Self::Webpmux => "webpmux",
        }
    }

    #[cfg(target_os = "macos")]
    const fn formula(self) -> &'static str {
        match self {
            Self::Cjxl | Self::Djxl => "jpeg-xl",
            Self::Cwebp | Self::Dwebp | Self::Webpmux => "webp",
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
            Self::Cwebp | Self::Dwebp | Self::Webpmux => Version { major: 1, minor: 5 },
        }
    }

    const fn version_flag(self) -> &'static str {
        match self {
            Self::Cjxl | Self::Djxl => "--version",
            Self::Cwebp | Self::Dwebp | Self::Webpmux => "-version",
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
    /// Finds the first word such as `0.11` or `v0.11.1`.
    fn find(text: &str) -> Option<Self> {
        text.split_whitespace().find_map(|word| {
            let mut numbers = word.strip_prefix('v').unwrap_or(word).split('.');
            Some(Self {
                major: numbers.next()?.parse().ok()?,
                minor: numbers.next()?.parse().ok()?,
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
    #[error("`{tool}` isn't installed, and converto needs version {} or later. {}", tool.minimum(), tool.how_to_install())]
    Missing { tool: Tool },
    #[error("`{tool}` is version {found}, and converto needs {} or later. {}", tool.minimum(), tool.how_to_update())]
    TooOld { found: Version, tool: Tool },
    #[error("`{tool}` is installed but doesn't run: {reason}")]
    Unusable { reason: String, tool: Tool },
}

/// A tool that failed on one file.
#[derive(Debug, Error)]
pub enum ToolFailure {
    #[error("`{tool}` gave an error: {errors}")]
    Failed { errors: String, tool: Tool },
    #[error("`{tool}` couldn't be run: {source}")]
    NotRun { source: io::Error, tool: Tool },
}

/// The tools it takes to read every original, and to write its result and read it back.
#[must_use]
pub fn needed(conversions: &[Conversion]) -> Vec<Tool> {
    let any = |is_needed: fn(&Conversion) -> bool| conversions.iter().any(is_needed);
    let mut tools = Vec::new();
    if any(|to| to.format != ImageFormat::Webp || matches!(to.image, Image::JpegXl { .. })) {
        tools.extend(jxl::TOOLS);
    }
    if any(|to| to.format == ImageFormat::Webp || matches!(to.image, Image::WebP { .. })) {
        tools.extend(webp::TOOLS);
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

pub fn check_installed(exec: &impl Exec, tools: &[Tool]) -> Result<(), ToolError> {
    for &tool in tools {
        let mut output = Vec::new();
        let mut command = Command::new(tool.command());
        command.arg(tool.version_flag());
        let unusable = |reason| ToolError::Unusable { reason, tool };

        match exec.run(command, &mut |bytes| output.extend_from_slice(bytes)) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(ToolError::Missing { tool });
            }
            Err(error) => return Err(unusable(error.to_string())),
            Ok(Ending::Failed { errors }) => return Err(unusable(errors)),
            Ok(Ending::Finished) => {}
        }
        match Version::find(&String::from_utf8_lossy(&output)) {
            Some(found) if found < tool.minimum() => {
                return Err(ToolError::TooOld { found, tool });
            }
            // A development build may have no readable version.
            _ => {}
        }
    }
    Ok(())
}

fn run(
    exec: &impl Exec,
    tool: Tool,
    command: Command,
    on_output: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    match exec.run(command, on_output) {
        Err(source) => Err(ToolFailure::NotRun { source, tool }),
        Ok(Ending::Failed { errors }) => Err(ToolFailure::Failed {
            errors: errors
                .trim_end_matches('.')
                .lines()
                .collect::<Vec<_>>()
                .join(" "),
            tool,
        }),
        Ok(Ending::Finished) => Ok(()),
    }
}
