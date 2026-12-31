use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use super::{files_in, is_named_as_video, linked_videos, live_photos};
use crate::cli::{Choices, ImageFormat, VideoFormat};
use crate::exec::Exec;
use crate::plan::{
    Around, Conversion, Destination, Namesakes, Plan, SkipReason, Taken, kind_to_download, plan,
    would_read_video,
};
use crate::replace::WaitingRepair;
use crate::scan::{
    Container, Contents, Description, Image, ImageGroup, Kind, READS_AT_ONCE, ScannedFile, Unread,
    Video, describe_video, has_misread_date, kind_of_result,
};
use crate::threads::{map_together, work_together};
use crate::tools::ffmpeg::CREATION_TIME;
use crate::tools::{
    Tool, ToolError, check_installed, ffmpeg, ffprobe, heif, needed, needed_after_download,
};

/// The extensions of files that only `heif-dec` can read.
const HEIC_EXTENSIONS: [&str; 3] = ["heic", "heif", "hif"];

/// Finds out what the installed tools can do, each only once.
pub struct Toolbox<'e, E> {
    /// Whether the installed `heif-dec` can.
    decodes_heic: Mutex<Option<bool>>,
    pub exec: &'e E,
    installed: Mutex<HashSet<Tool>>,
    writable: Mutex<HashSet<VideoFormat>>,
}

impl<'e, E: Exec> Toolbox<'e, E> {
    pub fn new(exec: &'e E) -> Self {
        Self {
            decodes_heic: Mutex::default(),
            exec,
            installed: Mutex::default(),
            writable: Mutex::default(),
        }
    }

    fn check_installed(&self, tools: &[Tool]) -> Result<(), ToolError> {
        for &tool in tools {
            if !is_known(&self.installed, &tool) {
                check_installed(self.exec, tool)?;
                add(&self.installed, tool);
            }
        }
        Ok(())
    }

    fn check_encoder(&self, format: VideoFormat) -> Result<(), ToolError> {
        if !is_known(&self.writable, &format) {
            ffmpeg::check_encoder(self.exec, format)?;
            add(&self.writable, format);
        }
        Ok(())
    }

    fn decodes_heic(&self) -> Result<bool, ToolError> {
        let mut known = self
            .decodes_heic
            .lock()
            .expect("a panic while checking ends the run too");
        if let Some(decodes) = *known {
            return Ok(decodes);
        }
        self.check_installed(&[Tool::HeifDec])?;
        let decodes = heif::can_decode(self.exec)?;
        *known = Some(decodes);
        Ok(decodes)
    }
}

fn is_known<T: Eq + Hash>(known: &Mutex<HashSet<T>>, item: &T) -> bool {
    let known = known.lock().expect("looking in a set doesn't panic");
    known.contains(item)
}

fn add<T: Eq + Hash>(known: &Mutex<HashSet<T>>, item: T) {
    let mut known = known.lock().expect("adding to a set doesn't panic");
    known.insert(item);
}

/// Plans the same files with different choices, and finds out what each one needs only once.
pub struct Planner<'e, 'f, E> {
    pub at_once: usize,
    pub exec: &'e E,
    files: &'f [ScannedFile],
    /// Files that are, or could be, half of a Live Photo, and any that a waiting repair may need.
    left_alone: BTreeMap<PathBuf, SkipReason>,
    namesakes: &'f Namesakes,
    /// Where a waiting repair may still put a file.
    reserved: Vec<PathBuf>,
    /// The kind of original that each earlier result could be from, or nothing if it isn't one.
    results: Mutex<HashMap<PathBuf, Option<Kind>>>,
    tools: &'f Toolbox<'e, E>,
    /// Folders where nothing can go, because a waiting repair may need any name in them.
    unsettled: Vec<PathBuf>,
    /// What each video holds, or nothing if it can't be read.
    videos: Mutex<HashMap<PathBuf, Option<Video>>>,
}

impl<'e, 'f, E: Exec> Planner<'e, 'f, E> {
    pub fn new(
        tools: &'f Toolbox<'e, E>,
        files: &'f [ScannedFile],
        at_once: usize,
        namesakes: &'f Namesakes,
    ) -> Self {
        let exec = tools.exec;
        Self {
            at_once,
            exec,
            files,
            left_alone: live_photos::find(exec, files, at_once),
            namesakes,
            reserved: Vec::new(),
            results: Mutex::default(),
            tools,
            unsettled: Vec::new(),
            videos: Mutex::default(),
        }
    }

    /// Leaves alone every file that some repairs may still need, and the names they'd give back.
    pub fn around(mut self, waiting: &[WaitingRepair]) -> Self {
        let files = self.files.iter().map(|file| &file.path);
        let needed = files.filter(|file| waiting.iter().any(|repair| repair.may_need(file)));
        self.left_alone
            .extend(needed.map(|file| (file.clone(), SkipReason::AwaitsRepair)));
        self.reserved = waiting
            .iter()
            .filter_map(|repair| repair.places.clone())
            .flatten()
            .collect();
        let unsettled = waiting.iter().filter(|repair| repair.places.is_none());
        self.unsettled = unsettled.map(|repair| repair.root.clone()).collect();
        self
    }

    /// Plans every file around some names. Videos can be read only once their readers have been
    /// checked.
    pub fn plan(&self, choices: Choices, destination: &Destination, taken: &Taken) -> Plan {
        self.read_videos(&self.videos(choices, destination));
        let mut taken = taken.clone();
        self.reserved.iter().for_each(|file| taken.reserve(file));
        let mut left_alone = self.left_alone.clone();
        let is_unsettled = |file: &&ScannedFile| {
            let folder = destination.folder_for(&file.path);
            self.unsettled.iter().any(|root| folder.starts_with(root))
        };
        let blocked = self.files.iter().filter(is_unsettled);
        left_alone.extend(blocked.map(|file| (file.path.clone(), SkipReason::AwaitsRepair)));
        // One may have gone to the cloud since the scan, such as while a question was open.
        let videos = self.videos(choices, destination).into_iter();
        left_alone.extend(videos.filter_map(|video| {
            let unread = Unread::check(&video.path).ok()??;
            Some((video.path.clone(), unread.into()))
        }));
        loop {
            let plan = plan(
                self.files.to_vec(),
                choices,
                destination,
                Around {
                    left_alone: &left_alone,
                    namesakes: self.namesakes,
                    taken: taken.clone(),
                },
                files_in,
                |files| self.identify_results(files),
                |path, _| self.known_videos().get(path).cloned().flatten(),
            );
            let heics = plan.conversions.iter().filter(|heic| is_heic(heic));
            let heics: Vec<_> = heics
                .map(|heic| &heic.original)
                .chain(plan.downloads.iter().filter(|file| seems_heic(file)))
                .map(|heic| (heic.path.clone(), SkipReason::NoHeicDecoder))
                .collect();
            // A problem with the tool itself is no reason to skip a file.
            let decodes_heics = heics.is_empty() || self.tools.decodes_heic().unwrap_or(true);
            let without_tools = self.tiffs_and_bmps_without_tools(&plan, choices);
            if decodes_heics && without_tools.is_empty() {
                return plan;
            }
            // Another file, even another of these, may now have the name that one of them would have
            // had.
            left_alone.extend(without_tools);
            if !decodes_heics {
                left_alone.extend(heics);
            }
        }
    }

    /// The TIFFs and BMPs in a plan, if nobody chose a format for them and a tool that they need is
    /// missing.
    fn tiffs_and_bmps_without_tools(
        &self,
        plan: &Plan,
        choices: Choices,
    ) -> Vec<(PathBuf, SkipReason)> {
        const GROUP: ImageGroup = ImageGroup::TiffsAndBmps;
        if choices.tiffs_and_bmps.is_some() || self.check_group_tools(plan, choices, GROUP).is_ok()
        {
            return Vec::new();
        }
        let conversions = conversions_in(plan, GROUP);
        conversions
            .map(|conversion| &conversion.original)
            .chain(downloads_in(plan, GROUP))
            .map(|file| (file.path.clone(), SkipReason::NoTools))
            .collect()
    }

    /// Finds the kind of original that each file could be the result of. Leaves out any that can't be
    /// read, which costs a conversion but never a file, because nothing is overwritten.
    fn identify_results(&self, files: Vec<PathBuf>) -> HashMap<PathBuf, Kind> {
        // Held while they're read, so that plans made at the same time don't read them again.
        let known = self.results.lock();
        let mut known = known.expect("reading a file doesn't panic");
        let unknown = files.iter().filter(|file| !known.contains_key(*file));
        let read = map_together(unknown.cloned().collect(), READS_AT_ONCE, |file| {
            let kind = kind_of_result(&file).ok().flatten();
            (file, kind)
        });
        known.extend(read);
        files
            .into_iter()
            .filter_map(|file| known[&file].map(|kind| (file, kind)))
            .collect()
    }

    /// Whether there are images of a group, or files that could be.
    pub fn may_have(&self, group: ImageGroup) -> bool {
        self.files.iter().any(|file| match &file.contents {
            Contents::Image(image) => image.group() == group,
            _ => file.likely_group() == group,
        })
    }

    /// The files that a run would read as videos.
    pub fn videos(&self, choices: Choices, destination: &Destination) -> Vec<&'f ScannedFile> {
        self.files
            .iter()
            .filter(|file| !self.left_alone.contains_key(&file.path))
            .filter(|file| would_read_video(file, choices, destination))
            .collect()
    }

    /// The videos that are only in the cloud and could be downloaded, including any that have been
    /// converted already.
    pub fn videos_in_cloud(&self, choices: Choices) -> impl Iterator<Item = &'f ScannedFile> {
        self.files
            .iter()
            .filter(|file| !self.left_alone.contains_key(&file.path))
            .filter(move |file| kind_to_download(file, choices) == Some(Kind::Video))
    }

    /// Reads the ones that weren't read yet.
    fn read_videos(&self, files: &[&ScannedFile]) {
        let unread: Vec<_> = {
            let known = self.known_videos();
            let files = files.iter().filter_map(|file| match file.contents {
                Contents::Video(container) => Some((file.path.clone(), container)),
                _ => None,
            });
            files
                .filter(|(path, _)| !known.contains_key(path))
                .collect()
        };
        let exec = self.exec;
        let mkvs = unread.iter().filter_map(|(path, container)| {
            matches!(container, Container::Matroska | Container::WebM).then_some(&**path)
        });
        let linked = linked_videos::find(mkvs, self.at_once);
        let read = Mutex::new(Vec::new());
        work_together(unread, self.at_once, |(path, container)| {
            let mut video = read_video(exec, container, &path);
            if let Some(video) = &mut video
                && video.description == Description::Ordinary
                && linked.contains(&path)
            {
                video.description = Description::Linked;
            }
            let mut read = read.lock().expect("adding to a list doesn't panic");
            read.push((path, video));
        });
        let read = read.into_inner().expect("adding to a list doesn't panic");
        self.known_videos().extend(read);
    }

    fn known_videos(&self) -> MutexGuard<'_, HashMap<PathBuf, Option<Video>>> {
        let known = self.videos.lock();
        known.expect("nothing panics while holding it")
    }

    /// Checks what a plan takes for the images of a group.
    pub fn check_group_tools(
        &self,
        plan: &Plan,
        choices: Choices,
        group: ImageGroup,
    ) -> Result<(), ToolError> {
        let Some(format) = choices.image_format(group) else {
            return Ok(());
        };
        let conversions: Vec<_> = conversions_in(plan, group).collect();
        let downloads: Vec<_> = downloads_in(plan, group).collect();
        self.check_image_tools(&conversions, &downloads, format)
    }

    /// Checks every tool that some images need, and that some more would need to become a format once
    /// they're downloaded.
    pub fn check_image_tools(
        &self,
        conversions: &[&Conversion],
        downloads: &[&ScannedFile],
        format: ImageFormat,
    ) -> Result<(), ToolError> {
        if conversions.iter().any(|image| is_heic(image))
            || downloads.iter().any(|file| seems_heic(file))
        {
            self.tools.decodes_heic()?;
        }
        self.tools.check_installed(&needed(conversions))?;
        let needed = needed_after_download(downloads, format);
        self.tools.check_installed(&needed)
    }

    /// Checks what reading a video takes, whatever becomes of it.
    pub fn check_video_readers(&self) -> Result<(), ToolError> {
        self.tools.check_installed(&ffmpeg::TOOLS)
    }

    pub fn check_video_tools(&self, format: VideoFormat) -> Result<(), ToolError> {
        self.check_video_readers()?;
        self.tools.check_encoder(format)
    }
}

fn read_video(exec: &impl Exec, container: Container, path: &Path) -> Option<Video> {
    // It can have moved to the cloud while the questions were being answered.
    if !matches!(Unread::check(path), Ok(None)) {
        return None;
    }
    let mut video = ffprobe::read(exec, container, path).ok()?;
    describe_video(&mut video, path, container).ok()?;
    if video.description == Description::Ordinary && has_misread_date(path, container).ok()? {
        video.tags.remove(CREATION_TIME);
    }
    Some(video)
}

fn conversions_in(plan: &Plan, group: ImageGroup) -> impl Iterator<Item = &Conversion> {
    let conversions = plan.conversions.iter();
    conversions.filter(move |conversion| conversion.image.group() == group)
}

fn downloads_in(plan: &Plan, group: ImageGroup) -> impl Iterator<Item = &ScannedFile> {
    let images = plan
        .downloads
        .iter()
        .filter(|file| !is_named_as_video(file));
    images.filter(move |image| image.likely_group() == group)
}

fn is_heic(conversion: &Conversion) -> bool {
    matches!(conversion.image, Image::Heic { .. })
}

fn seems_heic(file: &ScannedFile) -> bool {
    let mut extensions = HEIC_EXTENSIONS.iter();
    extensions.any(|extension| file.has_extension(extension))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::SystemTime;

    use super::super::renames::preview_renames;
    use super::*;
    use crate::cli::{Misnamed, Mode, Originals};
    use crate::exec::Installed;
    use crate::known_folder::Identity;
    use crate::replace::{InTrash, WaitsFor};
    use crate::scan::{
        Dimensions, Extension, Features, JxlReading, Motion, Orientation, Stamp, Subfolders,
    };

    #[test]
    fn a_waiting_repair_keeps_every_file_and_name_that_it_may_need() {
        const PNG: Contents = Contents::Image(Image::Png {
            dimensions: Dimensions {
                height: 1,
                width: 1,
            },
            features: Features::PLAIN,
            has_needless_numbers: false,
            has_unused_profile: false,
            jxl_reading: JxlReading::ReadProperly,
            motion: Motion::Still,
            orientation: Orientation::UPRIGHT,
        });
        let choices = Choices {
            cloud: None,
            images: Some(ImageFormat::Jxl),
            misnamed: Misnamed::Leave,
            mode: Mode::Fast,
            originals: Originals::Trash,
            subfolders: Subfolders::Included,
            tiffs_and_bmps: Some(ImageFormat::JxlLossless),
            videos: None,
        };
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let in_place = Destination::InPlace {
            folder: folder.to_owned(),
            is_for_one_file: false,
        };
        // An earlier run replaced originals where this one's results would go.
        let separate = Destination::Separate {
            originals: folder.join("Originals"),
            results: folder.to_owned(),
        };
        fs::create_dir(folder.join("Originals")).unwrap();
        let file = |name| ScannedFile {
            contents: PNG,
            extension: Extension::Common(Kind::Image),
            identity: Identity::of(Path::new("/")).unwrap(),
            path: folder.join(name),
            stamp: Stamp {
                modified: SystemTime::UNIX_EPOCH,
                size: 1,
            },
        };
        let places = ["photo.png", "photo.jxl"].map(|name| folder.join(name));
        let exec = Installed::default();
        let tools = Toolbox::new(&exec);

        // The places aren't known if their record is only in the cloud.
        for (destination, places, names, results) in [
            (
                &in_place,
                Some(&places),
                ["photo.png", "photo.jpg"],
                [None, Some("photo.jpg.jxl")],
            ),
            (&in_place, None, ["photo.png", "photo.jpg"], [None, None]),
            (
                &separate,
                Some(&places),
                ["Originals/other.png", "Originals/photo.jpg"],
                [Some("other.jxl"), Some("photo.jpg.jxl")],
            ),
            (
                &separate,
                None,
                ["Originals/other.png", "Originals/photo.jpg"],
                [None, None],
            ),
        ] {
            let files = names.map(file);
            let waiting = WaitingRepair {
                in_trash: InTrash::OnlyGoodCopy,
                places: places.cloned(),
                root: folder.to_owned(),
                waits_for: WaitsFor::Download(vec![folder.join(".converto/1-0/result")]),
            };
            let namesakes = Namesakes::default();
            let planner = Planner::new(&tools, &files, 1, &namesakes).around(&[waiting]);
            let plan = planner.plan(choices, destination, &Taken::default());

            let result = |file: &ScannedFile| {
                let mut images = plan.conversions.iter();
                images.find_map(|image| (image.original == *file).then(|| image.result.clone()))
            };
            let results = results.map(|name| name.map(|name| folder.join(name)));
            assert_eq!(files.each_ref().map(result), results, "{names:?}");
            let mut skipped = plan.skipped.iter();
            assert!(skipped.all(|(_, reason)| *reason == SkipReason::AwaitsRepair));

            // In place, the second is a PNG that would be renamed to the first if it isn't converted.
            if destination == &in_place {
                let mut names = preview_renames(&plan, &files[1..]);
                assert!(names.all(|(_, name)| name.is_err()));
            }
        }
    }
}
