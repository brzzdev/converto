use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use super::{files_in, live_photos};
use crate::cli::{Choices, VideoFormat};
use crate::exec::Exec;
use crate::plan::{Conversion, Destination, Plan, SkipReason, plan, would_read_video};
use crate::scan::{Image, ScannedFile, Video, read_video_edits};
use crate::tools::{Tool, ToolError, check_installed, ffmpeg, ffprobe, heif, needed};

/// Plans the same files with different choices, and finds out what each one needs only once.
pub struct Planner<'a, E> {
    exec: &'a E,
    files: &'a [ScannedFile],
    /// Whether the installed `heif-dec` can.
    decodes_heic: OnceCell<bool>,
    installed: RefCell<HashSet<Tool>>,
    /// Files that are, or could be, half of a Live Photo.
    live_photos: BTreeMap<PathBuf, SkipReason>,
    /// What each video holds, or nothing if it can't be read.
    videos: RefCell<HashMap<PathBuf, Option<Video>>>,
    writable: RefCell<HashSet<VideoFormat>>,
}

impl<'a, E: Exec> Planner<'a, E> {
    pub fn new(exec: &'a E, files: &'a [ScannedFile], at_once: usize) -> Self {
        Self {
            exec,
            files,
            decodes_heic: OnceCell::new(),
            installed: RefCell::default(),
            live_photos: live_photos::find(exec, files, at_once),
            videos: RefCell::default(),
            writable: RefCell::default(),
        }
    }

    /// Plans every file. Videos can be read only once their tools have been checked.
    pub fn plan(&self, choices: Choices, destination: &Destination) -> Plan {
        let mut left_alone = self.live_photos.clone();
        loop {
            let plan = plan(
                self.files.to_vec(),
                choices,
                &left_alone,
                destination,
                files_in,
                |path, container| {
                    let mut videos = self.videos.borrow_mut();
                    let read = || {
                        let video = ffprobe::read(self.exec, container, path).ok()?;
                        let edits = read_video_edits(path, container).ok()?;
                        Some(Video { edits, ..video })
                    };
                    let video = videos.entry(path.to_owned()).or_insert_with(read);
                    video.clone()
                },
            );
            let heics = plan.conversions.iter().filter(|heic| is_heic(heic));
            let heics: Vec<_> = heics
                .map(|heic| (heic.original.path.clone(), SkipReason::NoHeicDecoder))
                .collect();
            // Any problem with the tool itself is for whoever checks the tools.
            if heics.is_empty() || self.decodes_heic().unwrap_or(true) {
                return plan;
            }
            // Another file, even another HEIC, may now have the name that one of these would have
            // had.
            left_alone.extend(heics);
        }
    }

    /// The files that a run would read as videos.
    pub fn videos(&self, choices: Choices, destination: &Destination) -> Vec<&'a ScannedFile> {
        self.files
            .iter()
            .filter(|file| !self.live_photos.contains_key(&file.path))
            .filter(|file| would_read_video(file, choices, destination))
            .collect()
    }

    /// Checks every tool that some images need.
    pub fn check_image_tools(&self, conversions: &[Conversion]) -> Result<(), ToolError> {
        if conversions.iter().any(is_heic) {
            self.decodes_heic()?;
        }
        self.check_installed(&needed(conversions))
    }

    pub fn check_video_tools(&self, format: VideoFormat) -> Result<(), ToolError> {
        self.check_installed(&ffmpeg::TOOLS)?;
        if !self.writable.borrow().contains(&format) {
            ffmpeg::check_encoder(self.exec, format)?;
            self.writable.borrow_mut().insert(format);
        }
        Ok(())
    }

    fn check_installed(&self, tools: &[Tool]) -> Result<(), ToolError> {
        for &tool in tools {
            if !self.installed.borrow().contains(&tool) {
                check_installed(self.exec, &[tool])?;
                self.installed.borrow_mut().insert(tool);
            }
        }
        Ok(())
    }

    fn decodes_heic(&self) -> Result<bool, ToolError> {
        if let Some(&decodes) = self.decodes_heic.get() {
            return Ok(decodes);
        }
        self.check_installed(&[Tool::HeifDec])?;
        let decodes = heif::can_decode(self.exec)?;
        Ok(*self.decodes_heic.get_or_init(|| decodes))
    }
}

fn is_heic(conversion: &Conversion) -> bool {
    matches!(conversion.image, Image::Heic { .. })
}
