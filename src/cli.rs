use std::path::PathBuf;

use clap::error::ErrorKind;
use clap::{CommandFactory, Error, Parser, ValueEnum};

use crate::scan::{ImageGroup, Kind, Subfolders};

mod asking;
mod command;
mod conversation;
pub(crate) mod estimating;
mod page;
mod questions;

pub(crate) use command::quoted;
pub use conversation::Conversation;

#[derive(Debug, Parser)]
#[command(about, arg_required_else_help = true, version)]
pub struct Cli {
    /// The folder or file to convert
    pub target: PathBuf,

    /// Leave cloud-only files alone, or download them
    #[arg(long, value_enum)]
    cloud: Option<Cloud>,

    /// Show what a run would do, without changing anything
    #[arg(long)]
    pub dry_run: bool,

    /// The format images become, apart from TIFFs and BMPs
    #[arg(long, value_enum)]
    images: Option<ImageFormat>,

    /// Leave files with the wrong extension as they are, or rename those that aren't converted
    #[arg(long, value_enum)]
    misnamed: Option<Misnamed>,

    /// How the run shares the computer with other work
    #[arg(long, value_enum)]
    mode: Option<Mode>,

    /// Leave out files in subfolders
    #[arg(long)]
    no_subfolders: bool,

    /// Convert only images or only videos
    #[arg(long, value_enum)]
    only: Option<Only>,

    /// What happens to originals once their results are ready
    #[arg(long, value_enum)]
    originals: Option<Originals>,

    /// The format TIFFs and BMPs become, which is jxl-lossless if it's left out
    #[arg(long, value_enum)]
    tiffs_and_bmps: Option<ImageFormat>,

    /// The format videos become
    #[arg(long, value_enum)]
    videos: Option<VideoFormat>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Cloud {
    Download,
    Leave,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum ImageFormat {
    Jxl,
    JxlLossless,
    Webp,
}

impl ImageFormat {
    pub const ALL: [Self; 3] = [Self::Jxl, Self::JxlLossless, Self::Webp];

    /// In the order they're offered, starting with the one to use if nobody is asked.
    #[must_use]
    pub const fn offered_for(group: ImageGroup) -> [Self; 3] {
        match group {
            ImageGroup::Others => [Self::Jxl, Self::Webp, Self::JxlLossless],
            ImageGroup::TiffsAndBmps => [Self::JxlLossless, Self::Jxl, Self::Webp],
        }
    }
}

/// What happens to files that have the wrong extension and aren't converted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum Misnamed {
    #[default]
    Leave,
    Rename,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum Mode {
    #[default]
    Fast,
    Gentle,
}

impl Mode {
    /// In the order they're offered.
    pub const OFFERED: [Self; 2] = [Self::Fast, Self::Gentle];
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Only {
    Images,
    Videos,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Originals {
    Delete,
    Keep,
    Trash,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, ValueEnum)]
pub enum VideoFormat {
    Av1,
    H265,
}

impl VideoFormat {
    /// In the order they're offered.
    pub const OFFERED: [Self; 2] = [Self::H265, Self::Av1];
}

/// The choices a run is made with. A kind of file with no format is left out of the run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Choices {
    /// Nothing if it wasn't chosen, which is only fine if no file is only in the cloud.
    pub cloud: Option<Cloud>,
    /// Apart from TIFFs and BMPs.
    pub images: Option<ImageFormat>,
    pub misnamed: Misnamed,
    pub mode: Mode,
    pub originals: Originals,
    pub subfolders: Subfolders,
    /// Nothing if it wasn't chosen.
    pub tiffs_and_bmps: Option<ImageFormat>,
    pub videos: Option<VideoFormat>,
}

impl Choices {
    #[must_use]
    pub const fn include(&self, kind: Kind) -> bool {
        match kind {
            Kind::Image => self.images.is_some(),
            Kind::Video => self.videos.is_some(),
        }
    }

    /// Nothing if images are left out.
    #[must_use]
    pub fn image_format(&self, group: ImageGroup) -> Option<ImageFormat> {
        let images = self.images?;
        let [default, ..] = ImageFormat::offered_for(group);
        Some(match group {
            ImageGroup::Others => images,
            ImageGroup::TiffsAndBmps => self.tiffs_and_bmps.unwrap_or(default),
        })
    }

    /// Whether nobody chose the format of a group, which gets its default one.
    #[must_use]
    pub const fn uses_default_format(&self, group: ImageGroup) -> bool {
        matches!(group, ImageGroup::TiffsAndBmps) && self.tiffs_and_bmps.is_none()
    }
}

/// The choices made so far, by flags and then by answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Flags {
    pub cloud: Option<Cloud>,
    /// Apart from TIFFs and BMPs.
    pub images: Option<ImageFormat>,
    pub misnamed: Option<Misnamed>,
    pub mode: Option<Mode>,
    pub only: Option<Only>,
    pub originals: Option<Originals>,
    pub subfolders: Subfolders,
    pub tiffs_and_bmps: Option<ImageFormat>,
    pub videos: Option<VideoFormat>,
}

impl Flags {
    #[must_use]
    pub fn include(&self, kind: Kind) -> bool {
        match kind {
            Kind::Image => self.only != Some(Only::Videos),
            Kind::Video => self.only != Some(Only::Images),
        }
    }

    #[must_use]
    pub const fn image_format(&self, group: ImageGroup) -> Option<ImageFormat> {
        match group {
            ImageGroup::Others => self.images,
            ImageGroup::TiffsAndBmps => self.tiffs_and_bmps,
        }
    }

    /// Fills in whatever is still open, which is only what makes no difference to the run, unless a
    /// file named as a TIFF or BMP turns out to be another kind of image once it's downloaded. That
    /// must not become lossy. The format for TIFFs and BMPs can make a difference, so it stays open.
    #[must_use]
    pub fn settle(self) -> Choices {
        let has_images = self.include(Kind::Image);
        let has_videos = self.include(Kind::Video);
        Choices {
            cloud: self.cloud,
            images: has_images.then(|| self.images.unwrap_or(ImageFormat::JxlLossless)),
            misnamed: self.misnamed.unwrap_or_default(),
            mode: self.mode.unwrap_or_default(),
            originals: self.originals.unwrap_or(Originals::Keep),
            subfolders: self.subfolders,
            tiffs_and_bmps: self.tiffs_and_bmps,
            videos: has_videos.then(|| self.videos.unwrap_or(VideoFormat::H265)),
        }
    }
}

impl From<Choices> for Flags {
    fn from(choices: Choices) -> Self {
        Self {
            cloud: choices.cloud,
            images: choices.images,
            misnamed: Some(choices.misnamed),
            mode: Some(choices.mode),
            only: match (choices.images, choices.videos) {
                (None, _) => Some(Only::Videos),
                (_, None) => Some(Only::Images),
                _ => None,
            },
            originals: Some(choices.originals),
            subfolders: choices.subfolders,
            tiffs_and_bmps: choices.tiffs_and_bmps,
            videos: choices.videos,
        }
    }
}

impl Cli {
    /// Reads the choices that the flags make, without looking at the target.
    pub fn flags(&self) -> Result<Flags, Error> {
        if let Some(conflict) = self.conflict() {
            return Err(usage_error(ErrorKind::ArgumentConflict, conflict));
        }
        Ok(Flags {
            cloud: self.cloud,
            images: self.images,
            misnamed: self.misnamed,
            mode: self.mode,
            only: self.only,
            originals: self.originals,
            subfolders: if self.no_subfolders {
                Subfolders::LeftOut
            } else {
                Subfolders::Included
            },
            tiffs_and_bmps: self.tiffs_and_bmps,
            videos: self.videos,
        })
    }

    /// Reads the choices from the flags if they leave none open.
    pub fn choices(&self) -> Result<Choices, Error> {
        let missing = self.missing_flags();
        if self.conflict().is_none() && !missing.is_empty() {
            return Err(usage_error(
                ErrorKind::MissingRequiredArgument,
                format!("these flags are needed too: {}", missing.join(", ")),
            ));
        }
        self.flags().map(Flags::settle)
    }

    fn conflict(&self) -> Option<&'static str> {
        match (self.only, self.images, self.videos) {
            (Some(Only::Images), _, Some(_)) => {
                Some("`--only images` can't be used with `--videos`")
            }
            (Some(Only::Videos), Some(_), _) => {
                Some("`--only videos` can't be used with `--images`")
            }
            (Some(Only::Videos), None, _) if self.tiffs_and_bmps.is_some() => {
                Some("`--only videos` can't be used with `--tiffs-and-bmps`")
            }
            _ => None,
        }
    }

    fn missing_flags(&self) -> Vec<&'static str> {
        let needs_images = self.only != Some(Only::Videos);
        let needs_videos = self.only != Some(Only::Images);
        let needs_mode = !self.dry_run;
        [
            (needs_images && self.images.is_none(), "--images"),
            (needs_videos && self.videos.is_none(), "--videos"),
            (self.originals.is_none(), "--originals"),
            (needs_mode && self.mode.is_none(), "--mode"),
        ]
        .into_iter()
        .filter_map(|(is_missing, flag)| is_missing.then_some(flag))
        .collect()
    }
}

fn usage_error(kind: ErrorKind, message: impl std::fmt::Display) -> Error {
    Cli::command().error(kind, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(flags: &str) -> Result<Choices, ErrorKind> {
        let args = ["converto", "photo.png"]
            .into_iter()
            .chain(flags.split_whitespace());
        Cli::try_parse_from(args)
            .and_then(|cli| cli.choices())
            .map_err(|error| error.kind())
    }

    #[test]
    fn only_leaves_out_the_other_kind_and_its_flag() {
        let images = choices("--only images --images jxl --originals keep --mode fast");
        let videos = choices("--only videos --videos av1 --originals trash --mode gentle");

        assert_eq!(
            images,
            Ok(Choices {
                cloud: None,
                images: Some(ImageFormat::Jxl),
                misnamed: Misnamed::Leave,
                mode: Mode::Fast,
                originals: Originals::Keep,
                subfolders: Subfolders::Included,
                tiffs_and_bmps: None,
                videos: None,
            })
        );
        assert_eq!(
            videos,
            Ok(Choices {
                cloud: None,
                images: None,
                misnamed: Misnamed::Leave,
                mode: Mode::Gentle,
                originals: Originals::Trash,
                subfolders: Subfolders::Included,
                tiffs_and_bmps: None,
                videos: Some(VideoFormat::Av1),
            })
        );
    }

    #[test]
    fn flags_that_are_missing_or_conflicting_are_refused() {
        use ErrorKind::{ArgumentConflict, MissingRequiredArgument};

        let complete = "--images jxl --videos h265 --originals keep --mode fast";
        assert!(choices(complete).is_ok());
        // Its mode makes no difference.
        assert!(choices("--images jxl --videos h265 --originals keep --dry-run").is_ok());

        for (flags, refusal) in [
            (
                "--videos h265 --originals keep --mode fast",
                MissingRequiredArgument,
            ),
            (
                "--images jxl --originals keep --mode fast",
                MissingRequiredArgument,
            ),
            (
                "--images jxl --videos h265 --mode fast",
                MissingRequiredArgument,
            ),
            (
                "--images jxl --videos h265 --originals keep",
                MissingRequiredArgument,
            ),
            (&format!("{complete} --only images"), ArgumentConflict),
            (&format!("{complete} --only videos"), ArgumentConflict),
            (
                "--only videos --tiffs-and-bmps jxl --videos h265 --originals keep --mode fast",
                ArgumentConflict,
            ),
        ] {
            assert_eq!(choices(flags), Err(refusal), "{flags}");
        }
    }
}
