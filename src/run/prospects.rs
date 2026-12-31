use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use super::planner::Planner;
use crate::cli::{Cloud, Flags, ImageFormat, Only, Originals, VideoFormat};
use crate::exec::Exec;
use crate::measure::Candidate;
use crate::offer::{Found, Tally};
use crate::plan::{Conversion, Destination, Taken, VideoConversion};
use crate::scan::{Format, ImageGroup, ScannedFile};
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
    images: Vec<Conversion>,
    /// Images that are only in the cloud, and could be converted once they're downloaded.
    images_in_cloud: Vec<ScannedFile>,
    planner: &'a Planner<'a, 'a, E>,
    videos: RefCell<HashMap<VideoFormat, ConvertibleVideos>>,
}

impl<'a, E: Exec> Prospects<'a, E> {
    /// Plans the images with every pair of formats that can still be chosen, because an image can take
    /// a name that one from the other group would have had.
    pub fn find(
        planner: &'a Planner<'a, 'a, E>,
        flags: Flags,
        destinations: Vec<Destination>,
        image_formats: impl Fn(ImageGroup) -> Vec<ImageFormat>,
    ) -> Self {
        let [formats, formats_for_tiffs_and_bmps] = ImageGroup::ALL.map(|group| {
            let mut formats = image_formats(group);
            if !planner.may_have(group) {
                formats.truncate(1);
            }
            formats
        });
        let mut ways = Vec::new();
        for images in formats {
            for &tiffs_and_bmps in &formats_for_tiffs_and_bmps {
                let to_way = |destination| (images, tiffs_and_bmps, destination);
                ways.extend(destinations.iter().map(to_way));
            }
        }
        let plans = map_together(
            ways,
            planner.at_once,
            |(images, tiffs_and_bmps, destination)| {
                let choices = Flags {
                    cloud: flags.cloud.or(Some(Cloud::Download)),
                    images: Some(images),
                    only: Some(Only::Images),
                    tiffs_and_bmps: Some(tiffs_and_bmps),
                    ..flags
                };
                let plan = planner.plan(choices.settle(), destination, &Taken::default());
                (plan.conversions, plan.downloads)
            },
        );
        let mut in_cloud = BTreeMap::new();
        let mut images = Vec::new();
        for (conversions, downloads) in plans {
            let downloads = downloads.into_iter();
            in_cloud.extend(downloads.map(|file| (file.path.clone(), file)));
            images.extend(conversions);
        }
        let mut prospects = Self {
            destinations,
            flags,
            images,
            images_in_cloud: in_cloud.into_values().collect(),
            planner,
            videos: RefCell::default(),
        };
        if flags.tiffs_and_bmps.is_none() {
            prospects.leave_out_tiffs_and_bmps_without_tools();
        }
        prospects
    }

    /// Leaves out TIFFs and BMPs if a tool that their default format needs is missing, because a run
    /// without a choice for them skips them then.
    fn leave_out_tiffs_and_bmps_without_tools(&mut self) {
        const GROUP: ImageGroup = ImageGroup::TiffsAndBmps;
        let [default, ..] = ImageFormat::offered_for(GROUP);
        let cloud = self.flags.cloud.or(Some(Cloud::Download));
        if self.check_image_tools(GROUP, default, cloud).is_ok() {
            return;
        }
        self.images.retain(|to| to.image.group() != GROUP);
        self.images_in_cloud
            .retain(|file| file.likely_group() != GROUP);
    }

    /// Every image of a group that at least one format would convert.
    pub fn candidates(&self, group: ImageGroup) -> Vec<Candidate> {
        candidates_among(self.conversions(group))
    }

    fn conversions(&self, group: ImageGroup) -> impl Iterator<Item = &Conversion> {
        let images = self.images.iter();
        images.filter(move |conversion| conversion.image.group() == group)
    }

    /// Counts every video, because telling which of them would be converted takes tools.
    pub fn found(&self) -> Found {
        let [images, tiffs_and_bmps] = ImageGroup::ALL.map(|group| {
            let conversions = self.conversions(group);
            count(&sizes(conversions.map(|conversion| &conversion.original)))
        });
        let [cloud_images, cloud_tiffs_and_bmps] =
            ImageGroup::ALL.map(|group| count(&sizes(self.group_in_cloud(group))));
        let cloud_jpeg_xls = self.images_in_cloud.iter();
        let marked = self.images.iter().filter(|to| to.image.is_marked());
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
            cloud_images,
            cloud_jpeg_xls: cloud_jpeg_xls
                .filter(|image| image.seems(Format::JpegXl))
                .count(),
            cloud_tiffs_and_bmps,
            cloud_videos: count(&sizes(videos_in_cloud)),
            images,
            marked_results: sizes(marked.map(|to| &to.original)).len(),
            tiffs_and_bmps,
            videos: count(&sizes(videos)),
        }
    }

    pub fn check_image_tools(
        &self,
        group: ImageGroup,
        format: ImageFormat,
        cloud: Option<Cloud>,
    ) -> Result<(), ToolError> {
        let downloads: Vec<_> = match cloud {
            Some(Cloud::Download) => self.group_in_cloud(group).collect(),
            Some(Cloud::Leave) | None => Vec::new(),
        };
        let conversions: Vec<_> = self.images_for(group, format).collect();
        self.planner
            .check_image_tools(&conversions, &downloads, format)
    }

    pub fn count_images(&self, group: ImageGroup, format: ImageFormat) -> Tally {
        let conversions = self.images_for(group, format);
        count(&sizes(conversions.map(|conversion| &conversion.original)))
    }

    pub fn count_marked_results(&self, format: ImageFormat) -> usize {
        let conversions = self.images_for(ImageGroup::TiffsAndBmps, format);
        let marked = conversions.filter(|to| to.image.is_marked());
        sizes(marked.map(|to| &to.original)).len()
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

    fn images_for(
        &self,
        group: ImageGroup,
        format: ImageFormat,
    ) -> impl Iterator<Item = &Conversion> {
        let conversions = self.conversions(group);
        conversions.filter(move |conversion| conversion.format == format)
    }

    fn group_in_cloud(&self, group: ImageGroup) -> impl Iterator<Item = &ScannedFile> {
        let images = self.images_in_cloud.iter();
        images.filter(move |image| image.likely_group() == group)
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
