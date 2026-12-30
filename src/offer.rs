use std::path::Path;

use crate::cli::{Choices, Cloud, Flags, ImageFormat, Originals, VideoFormat};
use crate::estimate::Estimates;
use crate::exec::{Exec, Stop};
use crate::memory::LowMemory;
use crate::replace::{LeftBehind, Repair, WorkFolderError};
use crate::run::RunError;
use crate::scan::Kind;
use crate::tools::ToolError;

/// Makes the choices of a run, some of which can depend on what was found.
pub trait Choose {
    /// The choices that are made already.
    fn flags(&self) -> Flags;

    /// Called before anything else, if an earlier run left something. Checking it can take a while.
    fn show_repairing(&mut self) {}

    /// Called before looking for files, which can take a while too.
    fn show_searching(&mut self) {}

    /// Called as each repair is made.
    fn show_repair(&mut self, _: &Repair) {}

    /// Called instead if it's only a preview, for each repair that a run would make.
    fn show_left_behind(&mut self, _: &LeftBehind) {}

    /// Makes the rest of the choices. Called only if there's something to convert or rename.
    /// Gives nothing if the run was interrupted.
    fn choose(&mut self, offer: &Offer) -> Result<Option<Choices>, RunError>;
}

impl Choose for Choices {
    fn flags(&self) -> Flags {
        (*self).into()
    }

    fn choose(&mut self, offer: &Offer) -> Result<Option<Choices>, RunError> {
        let cloud = offer.found.in_cloud();
        if self.cloud.is_none() && cloud.files > 0 {
            return Err(RunError::CloudNotChosen(cloud));
        }
        Ok(Some(*self))
    }
}

impl<T: Choose + ?Sized> Choose for Box<T> {
    fn flags(&self) -> Flags {
        (**self).flags()
    }

    fn show_repairing(&mut self) {
        (**self).show_repairing();
    }

    fn show_searching(&mut self) {
        (**self).show_searching();
    }

    fn show_repair(&mut self, repair: &Repair) {
        (**self).show_repair(repair);
    }

    fn show_left_behind(&mut self, left: &LeftBehind) {
        (**self).show_left_behind(left);
    }

    fn choose(&mut self, offer: &Offer) -> Result<Option<Choices>, RunError> {
        (**self).choose(offer)
    }
}

/// Estimates how much each of some formats would save on the images that were found, unless it's
/// stopped before it has enough to go by. The number decides which images it tries.
pub type EstimateImages<'a> = dyn Fn(&[ImageFormat], u64, &Stop) -> Option<Estimates> + Sync + 'a;

/// What a run can do with its target.
pub struct Offer<'a> {
    /// Finds whether every tool that a format needs for these images is installed, given what
    /// happens to those that are only in the cloud.
    pub check_image_tools: &'a dyn Fn(ImageFormat, Option<Cloud>) -> Result<(), ToolError>,
    /// Finds whether `ffmpeg` is installed and can write a format.
    pub check_video_tools: &'a dyn Fn(VideoFormat) -> Result<(), ToolError>,
    /// Counts the images that a format would convert, leaving out those that are only in the cloud.
    pub count_images: &'a dyn Fn(ImageFormat) -> Tally,
    /// Counts the files with the wrong extension that the choices so far could rename.
    pub count_misnamed: &'a dyn Fn(Flags) -> Result<Renamable, ToolError>,
    pub estimate_images: &'a EstimateImages<'a>,
    pub exec: &'a dyn Exec,
    /// Finds whether memory is low for the largest video that a format would convert, going by those
    /// that have been read.
    pub find_low_memory: &'a dyn Fn(VideoFormat) -> Option<LowMemory>,
    pub found: Found,
    pub is_for_one_file: bool,
    pub keeping: Result<(), RunError>,
    pub low_space: Option<LowSpace>,
    pub purpose: Purpose,
    /// Reads the videos that are here, and counts those that any of these formats would convert,
    /// whether or not `ffmpeg` can write them.
    pub read_videos: &'a dyn Fn(&[VideoFormat]) -> Result<Tally, ToolError>,
    /// How originals can give up their places. Not looked into if they're kept anyway.
    pub removing: Option<Result<Originals, WorkFolderError>>,
    /// Where the results go if originals are kept.
    pub results: &'a Path,
    pub target: &'a Path,
}

/// What the choices are for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Purpose {
    Convert,
    /// Only shows what a run would do, which its mode doesn't change.
    Preview,
}

/// The images that at least one choice would convert, and every video.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Found {
    /// Those that are only in the cloud, going by their extensions. None if they'll be left there
    /// anyway.
    pub cloud_images: Tally,
    pub cloud_videos: Tally,
    pub images: Tally,
    pub videos: Tally,
}

impl Found {
    #[must_use]
    pub const fn tally(&self, kind: Kind) -> Tally {
        match kind {
            Kind::Image => self.images,
            Kind::Video => self.videos,
        }
    }

    #[must_use]
    pub const fn tally_in_cloud(&self, kind: Kind) -> Tally {
        match kind {
            Kind::Image => self.cloud_images,
            Kind::Video => self.cloud_videos,
        }
    }

    /// Leaves out the files that are only in the cloud.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.images.bytes + self.videos.bytes
    }

    #[must_use]
    pub const fn in_cloud(&self) -> Tally {
        self.cloud_images.and(self.cloud_videos)
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.images.files + self.videos.files + self.in_cloud().files == 0
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Tally {
    pub bytes: u64,
    pub files: usize,
}

impl Tally {
    #[must_use]
    pub const fn and(self, other: Self) -> Self {
        Self {
            bytes: self.bytes + other.bytes,
            files: self.files + other.files,
        }
    }
}

/// Files with the wrong extension that a run could rename.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Renamable {
    pub files: usize,
    /// Whether the run tries to convert any of them, and then renames only those whose results it
    /// doesn't keep.
    pub may_be_converted: bool,
}

/// Less space is free than the originals take up.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LowSpace {
    pub free: u64,
    pub originals: u64,
}
