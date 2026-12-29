use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use super::planner::Planner;
use crate::cli::{Cloud, Flags, ImageFormat, Only, Originals, VideoFormat};
use crate::exec::Exec;
use crate::measure::Candidate;
use crate::offer::{Found, Tally};
use crate::plan::{Conversion, Destination, Taken, VideoConversion};
use crate::scan::{Kind, ScannedFile};
use crate::threads::map_together;
use crate::tools::ToolError;

/// Where a run can put its results.
pub struct Places {
    /// The target, or the folder it's in if it's a single file.
    pub folder: PathBuf,
    pub is_for_one_file: bool,
    /// Where the results go if originals are kept.
    pub results: PathBuf,
}

impl Places {
    pub fn destination(&self, originals: Originals) -> Destination {
        match originals {
            Originals::Delete | Originals::Trash => Destination::InPlace {
                folder: self.folder.clone(),
                is_for_one_file: self.is_for_one_file,
            },
            Originals::Keep if self.is_for_one_file => Destination::Beside(self.folder.clone()),
            Originals::Keep => Destination::Separate {
                originals: self.folder.clone(),
                results: self.results.clone(),
            },
        }
    }
}

/// The originals that something would convert, with how large each is.
type Convertible = BTreeMap<PathBuf, u64>;

/// The videos that a format would convert.
struct ConvertibleVideos {
    /// How many pixels are in each frame of the largest, if there's any telling.
    largest: Option<u64>,
    sizes: Convertible,
}

/// What each choice of format would convert, whatever is chosen after it.
pub struct Prospects<'a, E> {
    destinations: Vec<Destination>,
    flags: Flags,
    images: Vec<(ImageFormat, Vec<Conversion>)>,
    /// Images that are only in the cloud, and could be converted once they're downloaded.
    images_in_cloud: Vec<ScannedFile>,
    planner: &'a Planner<'a, 'a, E>,
    videos: RefCell<HashMap<VideoFormat, ConvertibleVideos>>,
}

impl<'a, E: Exec> Prospects<'a, E> {
    /// Plans the images with every format that can still be chosen.
    pub fn find(
        planner: &'a Planner<'a, 'a, E>,
        flags: Flags,
        destinations: Vec<Destination>,
    ) -> Self {
        let formats = ImageFormat::OFFERED.into_iter();
        let formats: Vec<_> = formats
            .filter(|_| flags.include(Kind::Image))
            .filter(|&format| flags.images.is_none_or(|chosen| chosen == format))
            .collect();
        let ways = formats.iter().flat_map(|&format| {
            destinations
                .iter()
                .map(move |destination| (format, destination))
        });
        let plans = map_together(ways.collect(), planner.at_once, |(format, destination)| {
            let choices = Flags {
                cloud: flags.cloud.or(Some(Cloud::Download)),
                images: Some(format),
                only: Some(Only::Images),
                ..flags
            };
            let plan = planner.plan(choices.settle(), destination, &Taken::default());
            (plan.conversions, plan.downloads)
        });
        let mut plans = plans.into_iter();
        let mut in_cloud = BTreeMap::new();
        let images = formats.into_iter().map(|format| {
            let mut conversions = Vec::new();
            for (planned, downloads) in plans.by_ref().take(destinations.len()) {
                let downloads = downloads.into_iter();
                in_cloud.extend(downloads.map(|file| (file.path.clone(), file)));
                conversions.extend(planned);
            }
            (format, conversions)
        });
        let images = images.collect();
        Self {
            destinations,
            flags,
            images,
            images_in_cloud: in_cloud.into_values().collect(),
            planner,
            videos: RefCell::default(),
        }
    }

    /// Every image that at least one format would convert.
    pub fn candidates(&self) -> Vec<Candidate> {
        candidates_among(self.images.iter().flat_map(|(_, conversions)| conversions))
    }

    /// Counts every video, because telling which of them would be converted takes tools.
    pub fn found(&self) -> Found {
        let images = self.images.iter().flat_map(|(_, conversions)| conversions);
        let images = images.map(|conversion| &conversion.original);
        let choices = self.flags.settle();
        let videos = self
            .destinations
            .iter()
            .flat_map(|destination| self.planner.videos(choices, destination));
        let videos_in_cloud = self
            .planner
            .videos_in_cloud(choices)
            .filter(|_| choices.cloud != Some(Cloud::Leave));
        Found {
            cloud_images: count(&sizes(&self.images_in_cloud)),
            cloud_videos: count(&sizes(videos_in_cloud)),
            images: count(&sizes(images)),
            videos: count(&sizes(videos)),
        }
    }

    pub fn check_image_tools(
        &self,
        format: ImageFormat,
        cloud: Option<Cloud>,
    ) -> Result<(), ToolError> {
        let downloads = match cloud {
            Some(Cloud::Download) => self.images_in_cloud.as_slice(),
            Some(Cloud::Leave) | None => &[],
        };
        let conversions = self.images_for(format);
        self.planner
            .check_image_tools(conversions, downloads, format)
    }

    pub fn count_images(&self, format: ImageFormat) -> Tally {
        let conversions = self.images_for(format).iter();
        count(&sizes(conversions.map(|conversion| &conversion.original)))
    }

    /// Finds the videos that any of these formats would convert, whether or not `ffmpeg` can write
    /// them.
    pub fn read_videos(&self, formats: &[VideoFormat]) -> Result<Tally, ToolError> {
        self.planner.check_video_readers()?;
        let mut found = Convertible::new();
        for &format in formats {
            let mut videos = self.videos.borrow_mut();
            found.extend(
                videos
                    .entry(format)
                    .or_insert_with(|| self.convertible_videos(format))
                    .sizes
                    .clone(),
            );
        }
        Ok(count(&found))
    }

    /// Gives how many pixels are in each frame of the largest video that a format would convert, out
    /// of those that have been read.
    pub fn largest_video(&self, format: VideoFormat) -> Option<u64> {
        let videos = self.videos.borrow();
        videos.get(&format)?.largest
    }

    fn images_for(&self, format: ImageFormat) -> &[Conversion] {
        let mut images = self.images.iter();
        images
            .find(|(planned, _)| *planned == format)
            .map_or(&[], |(_, conversions)| conversions)
    }

    fn convertible_videos(&self, format: VideoFormat) -> ConvertibleVideos {
        let choices = Flags {
            only: Some(Only::Videos),
            videos: Some(format),
            ..self.flags
        };
        let plans = self.destinations.iter().map(|destination| {
            let taken = &Taken::default();
            self.planner.plan(choices.settle(), destination, taken)
        });
        let conversions: Vec<_> = plans.flat_map(|plan| plan.video_conversions).collect();
        ConvertibleVideos {
            largest: largest(&conversions),
            sizes: sizes(conversions.iter().map(|conversion| &conversion.original)),
        }
    }
}

/// Gives how many pixels are in each frame of the largest video, if there's any telling.
pub fn largest(videos: &[VideoConversion]) -> Option<u64> {
    let pixels = videos.iter().map(VideoConversion::pixels);
    pixels.max().filter(|&pixels| pixels > 0)
}

/// Finds the images that some conversions start from, in the order of their paths.
pub fn candidates_among<'a>(
    conversions: impl IntoIterator<Item = &'a Conversion>,
) -> Vec<Candidate> {
    let mut candidates: BTreeMap<_, Candidate> = BTreeMap::new();
    for Conversion {
        format,
        image,
        original,
        ..
    } in conversions
    {
        let candidate = candidates
            .entry(&original.path)
            .or_insert_with(|| Candidate {
                formats: Vec::new(),
                image: *image,
                path: original.path.clone(),
                size: original.stamp.size,
            });
        // It can be planned once for each place that its result could go.
        if !candidate.formats.contains(format) {
            candidate.formats.push(*format);
        }
    }
    candidates.into_values().collect()
}

pub fn count_candidates(candidates: &[Candidate]) -> Tally {
    Tally {
        bytes: candidates.iter().map(|candidate| candidate.size).sum(),
        files: candidates.len(),
    }
}

fn sizes<'a>(files: impl IntoIterator<Item = &'a ScannedFile>) -> Convertible {
    files
        .into_iter()
        .map(|file| (file.path.clone(), file.stamp.size))
        .collect()
}

fn count(files: &Convertible) -> Tally {
    Tally {
        bytes: files.values().sum(),
        files: files.len(),
    }
}
