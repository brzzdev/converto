use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, RwLock};
use std::{io, mem, thread};

use thiserror::Error;

use crate::cli::{Choices, Cloud, Flags, Misnamed, Originals, VideoFormat};
use crate::convert::{Failure, Outcome, PatchSearches, Stage, convert, convert_video};
use crate::exec::{Exec, Interruption, Watched};
use crate::folder;
use crate::known_folder::KnownFolder;
use crate::measure::Estimator;
use crate::memory::{LowMemory, Memory};
use crate::offer::{Choose, Found, LowSpace, Offer, Purpose, Renamable, Tally};
use crate::plan::{Destination, EarlierFile, Namesakes, Plan, SkipReason, Taken};
use crate::replace::{
    Claim, Removal, Repair, ReplaceError, Trash, WaitingRepair, WorkFolder, WorkFolderError,
    check_replaceable, check_results_can_go_in, find_left_above, has_work_folder, repair_left_in,
};
use crate::report;
use crate::scan::{
    Extension, ImageGroup, Kind, Location, READS_AT_ONCE, ScanError, Scanned, ScannedFile,
    ScannedFolder, Target, UnreadableFile, UnreadableFolder, check_results,
};
use crate::space::{Disk, Space};
use crate::threads::{cores, map_together, work_together};
use crate::tools::ToolError;

mod arrivals;
mod linked_videos;
mod live_photos;
mod namesakes;
mod planner;
mod preview;
mod prospects;
mod renames;

use arrivals::{Arrivals, Planned};
use planner::{Planner, Toolbox};
pub use preview::{Fate, Listing, Notice, Preview, preview};
use prospects::{Places, Prospects, largest};
pub use renames::NameKept;
use renames::{Renames, renamable};

const THREADS_PER_IMAGE: usize = 2;

#[derive(Debug)]
pub enum Event {
    Ended {
        outcome: Outcome,
        path: PathBuf,
    },
    /// Sent after every file has ended, with the folders in use. They may have disappeared by now.
    Finished(Location),
    /// Sent before any file ends, and only if the target is a folder.
    FolderScanned(FoundFolder),
    /// Sent after any repairs, if there may be something to convert.
    Found(Found),
    /// Sent last.
    Interrupted(Interruption),
    /// Sent once a run is ready to convert.
    MemoryIsLow(LowMemory),
    /// Sent before a file ends, if its extension is for another format than it's really in. It may
    /// still be converted.
    Misnamed(ScannedFile),
    /// Sent once a run is ready to convert, which it isn't if there's nothing to.
    Planned {
        /// The kinds with files that are only in the cloud, whose turns come after the others.
        downloads: Vec<Kind>,
        images: Tally,
        videos: Tally,
    },
    /// Sent as a file is downloaded, as a video moves on, and now and then while it's encoded.
    Progressed {
        path: PathBuf,
        stage: Stage,
    },
    /// Sent after every file has ended, for each with the wrong extension that wasn't converted, if
    /// those are to be renamed.
    Renamed {
        path: PathBuf,
        renamed: Result<PathBuf, NameKept>,
    },
    /// Sent before anything else, as each repair is made.
    Repaired(Repair),
    /// Sent just after what was found.
    SpaceIsLow(LowSpace),
    /// Sent for each file in a batch once there's room for it, or never will be, and again once one
    /// that was only in the cloud has been downloaded. A file that was skipped beforehand isn't in
    /// a batch.
    Started {
        kind: Kind,
        path: PathBuf,
        size: u64,
    },
}

#[derive(Debug)]
pub struct FoundFolder {
    pub choices: Choices,
    pub closed_folders: usize,
    /// How many files that could have been converted were left alone because they have several hard
    /// links.
    pub hard_linked: usize,
    pub path: PathBuf,
    pub repositories: usize,
    pub results: PathBuf,
    pub unreadable_folders: Vec<UnreadableFolder>,
}

impl FoundFolder {
    /// Gives those of its files that couldn't be read, but would have been converted, apart from the
    /// folder itself.
    fn new(
        folder: ScannedFolder,
        choices: Choices,
        results: PathBuf,
    ) -> (Self, Vec<UnreadableFile>) {
        let hard_linked = folder.hard_linked.into_iter();
        let found = Self {
            choices,
            closed_folders: folder.closed_folders,
            hard_linked: hard_linked.filter(|&kind| choices.include(kind)).count(),
            path: folder.path,
            repositories: folder.repositories,
            results,
            unreadable_folders: folder.unreadable_folders,
        };
        let mut unreadable_files = folder.unreadable_files;
        unreadable_files.retain(|file| choices.include(file.kind));
        (found, unreadable_files)
    }
}

/// A problem that stops the run.
#[derive(Debug, Error)]
pub enum RunError {
    #[error(
        "{} only in the cloud. Use `--cloud download` to download {}, or `--cloud leave` to leave {}",
        report::describe_in_cloud(*.0),
        if .0.files == 1 { "it" } else { "them" },
        if .0.files == 1 { "it" } else { "them" },
    )]
    CloudNotChosen(Tally),
    #[error(
        "the disk that {} is on has a Trash. Use `--originals trash` to move the originals there",
        .0.display()
    )]
    HasTrash(PathBuf),
    #[error("{} disappeared before anything was converted", .0.display())]
    Lost(PathBuf),
    #[error(
        "none of the image formats can be used here. {}",
        .0.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ")
    )]
    NoImageFormat(Vec<ToolError>),
    #[error(
        "the disk that {} is on has no Trash. Use `--originals keep` to leave the originals where \
         they are, or `--originals delete` to delete them for good",
        .0.display()
    )]
    NoTrash(PathBuf),
    #[error(
        "the installed `ffmpeg` was built without an encoder for H.265 or AV1. Install another \
         build, or leave videos out with `--only images`"
    )]
    NoVideoFormat,
    #[error(transparent)]
    Scan(#[from] ScanError),
    #[error("Stopped before anything was converted")]
    Stopped,
    #[error("the terminal couldn't be used: {0}")]
    Terminal(io::Error),
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error(transparent)]
    WorkFolder(#[from] WorkFolderError),
}

/// Repairs what a crash left, makes whatever choices are left, then converts the target, given the
/// user's home folder and the computer's memory. Sends events as it goes, but none about files if it
/// stops before converting.
pub fn run(
    exec: &impl Exec,
    trash: &impl Trash,
    target: &Path,
    home: Option<&Path>,
    memory: Memory,
    mut choose: impl Choose,
    events: &Sender<Event>,
) -> Result<(), RunError> {
    let renames = Renames::default();
    let send = |event| {
        renames.follow(&event);
        // Nobody is listening only if reporting has already failed.
        let _ = events.send(event);
    };
    let flags = choose.flags();
    exec.set_mode(flags.settle().mode);
    let (target_folder, results) =
        find_work_folder_places(target, home, |folder| trash.around(folder))?;
    let known_folder = KnownFolder::new(&target_folder);
    let known_results = find_results(None, flags.originals, &results);
    let _claim = Claim::take(&target_folder)?;
    let has_trash = |folder: &Path| trash.is_available(folder);
    let removing = find_removing(flags.originals, has_trash, &target_folder)?;
    let Some((target, waiting_repairs)) = repair_and_find(
        exec,
        target,
        home,
        &known_folder,
        &results,
        &mut choose,
        |repair| send(Event::Repaired(repair)),
    )?
    else {
        return Ok(());
    };
    let setting = Setting {
        home,
        known_folder,
        known_results,
        memory,
        purpose: Purpose::Convert,
        removing,
        results,
        waiting_repairs,
    };
    let on_found = |found, low_space: Option<LowSpace>| {
        send(Event::Found(found));
        low_space.map(Event::SpaceIsLow).map(send);
    };
    let tools = Toolbox::new(exec);
    let Some(prepared) = prepare(&tools, target, &mut choose, setting, on_found)? else {
        return Ok(());
    };
    let Prepared {
        choices,
        destination,
        folder,
        mut location,
        low_memory,
        misnamed,
        namesakes,
        mut plan,
        unreadable_files,
        ..
    } = prepared;
    let has_conversions = plan.has_conversions();
    if choices.misnamed == Misnamed::Rename {
        renames.remember_beside(misnamed.iter().chain(&plan.downloads));
    }
    let taken = mem::take(&mut plan.taken);
    let skipped = mem::take(&mut plan.skipped);
    let (images, videos) = turns(plan);
    let planned = describe_batches(&images, &videos, &unreadable_files);
    let found = known_beforehand(folder, misnamed, unreadable_files, skipped);
    if !has_conversions {
        found.for_each(send);
        if choices.misnamed == Misnamed::Rename && !renames.is_empty() {
            exec.begin_changes();
            finish(exec, choices, &renames, taken, location, send);
        }
        return Ok(());
    }

    exec.begin_changes();
    if exec.interruption().is_some() {
        return Err(RunError::Stopped);
    }
    unless_lost(&location, Ok::<_, RunError>(()))?;
    let work_folder = WorkFolder::open(destination.folder(), destination.originals());
    let work_folder = unless_lost(&location, work_folder)?;
    if choices.originals == Originals::Keep && location.results.is_none() {
        location.results = Some(KnownFolder::new(destination.folder()));
    }
    low_memory.map(Event::MemoryIsLow).map(send);
    send(planned);
    found.for_each(send);
    let shared = Shared::new(memory, destination.folder());
    let arrivals = Arrivals::new(&tools, choices, &destination, &namesakes, taken.clone());
    convert_all(
        &arrivals,
        &location,
        (images, videos),
        removal(choices.originals, trash).as_ref(),
        &shared,
        &work_folder,
        send,
    );
    finish(exec, choices, &renames, taken, location, send);
    Ok(())
}

fn finish(
    exec: &impl Exec,
    choices: Choices,
    renames: &Renames,
    taken: Taken,
    location: Location,
    send: impl Fn(Event) + Copy,
) {
    if choices.misnamed == Misnamed::Rename {
        renames.make(exec, &location, taken, send);
    }
    send(Event::Finished(location));
    if let Some(interruption) = exec.interruption() {
        send(Event::Interrupted(interruption));
    }
}

/// What files share while they're converted.
struct Shared<'a> {
    /// Held by every image, or alone by a video that needs the memory they'd take.
    converting_images: RwLock<()>,
    encoding_video: Mutex<()>,
    memory: Memory,
    space: Space<'a>,
}

impl<'a> Shared<'a> {
    fn new(memory: Memory, results: &'a Path) -> Self {
        Self {
            converting_images: RwLock::default(),
            encoding_video: Mutex::default(),
            memory,
            space: Space::new(results),
        }
    }

    /// Whether a file is a video that needs the memory that images would take.
    fn has_to_be_alone(&self, planned: &Planned) -> bool {
        let Planned::Video(video) = planned else {
            return false;
        };
        let images = images_at_once(cores());
        let memory = self.memory;
        !memory.fits_images_beside(video.format, video.pixels(), images)
    }
}

/// Takes the turns of the images several at a time, and those of the videos one by one beside them.
fn convert_all<E: Exec, T: Trash>(
    arrivals: &Arrivals<E>,
    location: &Location,
    (images, videos): (Vec<Turn>, Vec<Turn>),
    removal: Option<&Removal<T>>,
    shared: &Shared,
    work_folder: &WorkFolder,
    send: impl Fn(Event) + Copy + Send + Sync,
) {
    let exec = arrivals.exec;
    let reason_since = |original: &ScannedFile| live_photos::find_beside(exec, original);
    let patch_searches = PatchSearches::default();
    let take = |kind, turn: Turn| {
        let original = turn.original();
        let path = original.path.clone();
        let size = original.stamp.size;
        let start = || {
            let path = path.clone();
            send(Event::Started { kind, path, size });
        };
        let move_on = |stage| {
            let path = path.clone();
            send(Event::Progressed { path, stage });
        };
        let look = |file: &ScannedFile| {
            if file.misnamed_format().is_some() {
                send(Event::Misnamed(file.clone()));
            }
        };
        let is_here = !turn.is_download();
        let outcome = unless_interrupted(exec, location, || {
            let planned = match turn {
                Turn::Convert(planned) => *planned,
                Turn::Download(file) => {
                    match arrivals.bring(&shared.space, file, start, move_on, look) {
                        Err(outcome) => return outcome,
                        Ok(planned) => planned,
                    }
                }
            };
            // A download can turn out to be a video that was named as an image.
            let _only_video = matches!(planned, Planned::Video(_)).then(|| {
                let turn = shared.encoding_video.lock();
                turn.expect("converting a video doesn't panic")
            });
            // Waited for before any space is set aside, which the files it waits for may need.
            let _beside_images = matches!(planned, Planned::Image(_)).then(|| {
                let turn = shared.converting_images.read();
                turn.expect("converting a file doesn't panic")
            });
            let _alone = shared.has_to_be_alone(&planned).then(|| {
                let turn = shared.converting_images.write();
                turn.expect("converting a file doesn't panic")
            });
            let set_aside = shared.space.set_aside(planned.space_needed());
            if is_here {
                start();
            }
            if exec.interruption().is_some() {
                return Outcome::NotReached;
            }
            if set_aside.is_none() {
                return Outcome::Skipped(SkipReason::NoRoom);
            }
            match planned {
                Planned::Image(image) => convert(
                    exec,
                    image,
                    work_folder,
                    removal,
                    &patch_searches,
                    reason_since,
                ),
                Planned::Video(video) => {
                    let encoder = shared.memory.encoder(video.format, video.pixels());
                    convert_video(
                        exec,
                        video,
                        encoder,
                        work_folder,
                        removal,
                        reason_since,
                        &move_on,
                    )
                }
            }
        });
        send(Event::Ended { outcome, path });
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            for video in videos {
                take(Kind::Video, video);
            }
        });
        work_together(images, images_at_once(cores()), |image| {
            take(Kind::Image, image);
        });
    });
}

/// What to do with a file when its turn comes.
enum Turn {
    Convert(Box<Planned>),
    /// Downloads it first, and then converts it if it turns out to be worth it.
    Download(ScannedFile),
}

impl Turn {
    const fn is_download(&self) -> bool {
        matches!(self, Self::Download(_))
    }

    fn original(&self) -> &ScannedFile {
        match self {
            Self::Convert(planned) => planned.original(),
            Self::Download(file) => file,
        }
    }
}

/// Gives the turns of the images, and then of the videos, with those to download after the others.
fn turns(plan: Plan) -> (Vec<Turn>, Vec<Turn>) {
    let downloads = plan.downloads.into_iter();
    let (cloud_videos, cloud_images): (Vec<_>, Vec<_>) = downloads.partition(is_named_as_video);
    let here = |planned| Turn::Convert(Box::new(planned));
    let images = plan.conversions.into_iter().map(Planned::Image).map(here);
    let videos = plan.video_conversions.into_iter();
    let videos = videos.map(Planned::Video).map(here);
    let download = |files: Vec<_>| files.into_iter().map(Turn::Download);
    (
        images.chain(download(cloud_images)).collect(),
        videos.chain(download(cloud_videos)).collect(),
    )
}

fn is_named_as_video(file: &ScannedFile) -> bool {
    file.extension == Extension::Common(Kind::Video)
}

/// What's known before the target is scanned.
struct Setting<'a> {
    home: Option<&'a Path>,
    /// The target, or the folder it's in if it's a single file.
    known_folder: KnownFolder,
    /// Nothing if originals won't be kept, or until it's there.
    known_results: Option<KnownFolder>,
    memory: Memory,
    purpose: Purpose,
    /// How originals can give up their places. Not looked into if they're kept anyway.
    removing: Option<Result<Originals, WorkFolderError>>,
    /// Where the results go if originals are kept.
    results: PathBuf,
    waiting_repairs: Vec<WaitingRepair>,
}

/// One for each group of images, in the same order.
type Estimators<'a, E> = [Estimator<'a, E>; ImageGroup::ALL.len()];

/// Everything that's settled before a run changes any file.
struct Prepared<'a, E> {
    choices: Choices,
    destination: Destination,
    /// Have every image that at least one of the choices would have converted.
    estimators: Estimators<'a, E>,
    /// Nothing if the target is a file.
    folder: Option<FoundFolder>,
    location: Location,
    low_memory: Option<LowMemory>,
    /// Every file with the wrong extension, whatever becomes of it.
    misnamed: Vec<ScannedFile>,
    namesakes: Namesakes,
    plan: Plan,
    unreadable_files: Vec<UnreadableFile>,
}

/// Scans a target, makes the choices that are left, and plans every file, all without changing
/// anything. Gives nothing if the run was interrupted.
fn prepare<'a, E: Exec>(
    tools: &Toolbox<'a, E>,
    target: Target,
    choose: &mut impl Choose,
    setting: Setting,
    on_found: impl FnOnce(Found, Option<LowSpace>),
) -> Result<Option<Prepared<'a, E>>, RunError> {
    let Setting {
        home,
        known_folder,
        known_results,
        memory,
        purpose,
        removing,
        results,
        waiting_repairs,
    } = setting;
    let exec = tools.exec;
    let flags = choose.flags();
    let folder = known_folder.path().to_owned();
    let mut location = target.location(known_folder);
    choose.show_searching();
    let scanned = unless_lost(&location, target.scan(flags.subfolders))?;
    let (files, scanned_folder) = match scanned {
        Scanned::File(file) => (vec![file], None),
        Scanned::Folder(mut folder) => (mem::take(&mut folder.files), Some(folder)),
    };
    let places = Places {
        folder,
        is_for_one_file: scanned_folder.is_none(),
        results,
    };
    let known_results = find_results(known_results, flags.originals, &places.results);
    let namesakes = namesakes::find(&files);
    let planner = Planner::new(tools, &files, cores(), &namesakes);
    let planner = planner.around(&waiting_repairs);
    let misnamed = files.iter().filter(|file| file.misnamed_format().is_some());
    let misnamed: Vec<_> = misnamed.cloned().collect();
    let terms = Terms {
        keeping: check_keeping(flags.originals, &files, &places, home),
        memory,
        misnamed: &misnamed,
        purpose,
        removing,
    };
    let made = make_choices(choose, &planner, &places, &location, terms, on_found);
    let Some((choices, estimators)) = unless_lost(&location, made)? else {
        return Ok(None);
    };
    exec.set_mode(choices.mode);
    location.results = find_results(known_results, Some(choices.originals), &places.results);
    let destination = places.destination(choices.originals);
    let plan = plan_with_tools(&planner, choices, &destination, &Taken::default());
    let plan = if exec.interruption().is_some() {
        Err(RunError::Stopped)
    } else {
        plan.map_err(RunError::from)
    };
    let plan = unless_lost(&location, plan)?;
    if plan.has_conversions() {
        check_destination(&destination, &files, home)?;
    }
    let low_memory = choices.videos.and_then(|format| {
        find_low_memory(&planner, memory, format, largest(&plan.video_conversions))
    });
    let (folder, unreadable_files) = scanned_folder
        .map(|folder| FoundFolder::new(folder, choices, places.results))
        .unzip();
    Ok(Some(Prepared {
        choices,
        destination,
        estimators,
        folder,
        location,
        low_memory,
        misnamed,
        namesakes,
        plan,
        unreadable_files: unreadable_files.unwrap_or_default(),
    }))
}

/// What the choices depend on, apart from the files.
struct Terms<'a> {
    /// Whether originals can be kept.
    keeping: Result<(), RunError>,
    memory: Memory,
    misnamed: &'a [ScannedFile],
    purpose: Purpose,
    /// How originals can give up their places. Not looked into if originals are kept anyway.
    removing: Option<Result<Originals, WorkFolderError>>,
}

/// Shows what was found and makes the choices that are left, if there may be something to convert or
/// rename. Gives nothing if the run was interrupted.
fn make_choices<'a, E: Exec>(
    choose: &mut impl Choose,
    planner: &Planner<'a, '_, E>,
    places: &Places,
    location: &Location,
    terms: Terms,
    on_found: impl FnOnce(Found, Option<LowSpace>),
) -> Result<Option<(Choices, Estimators<'a, E>)>, RunError> {
    let Terms {
        keeping,
        memory,
        misnamed,
        purpose,
        removing,
    } = terms;
    let flags = choose.flags();
    let can_remove = matches!(removing, Some(Ok(_)));
    let ways = match (flags.originals, &removing) {
        (Some(chosen), _) => vec![chosen],
        (None, Some(Ok(removing))) => vec![Originals::Keep, *removing],
        (None, _) => vec![Originals::Keep],
    };
    let destinations = ways.into_iter().map(|way| places.destination(way));
    let prospects = Prospects::find(planner, flags, destinations.collect(), |group| {
        choose.image_formats(group)
    });
    let estimators = ImageGroup::ALL.map(|group| {
        let images = prospects.candidates(group);
        Estimator::new(planner.exec, images_at_once(cores()), images)
    });
    let found = prospects.found();
    let count_misnamed = |flags| count_misnamed(planner, places, misnamed, flags);
    if found.is_empty() && (flags.misnamed.is_some() || count_misnamed(flags)?.files == 0) {
        return Ok(Some((flags.settle(), estimators)));
    }
    let downloads = match flags.cloud {
        Some(Cloud::Download) => found.in_cloud().bytes,
        Some(Cloud::Leave) | None => 0,
    };
    let low_space = low_space(found.bytes() + downloads, places);
    if !found.is_empty() {
        on_found(found, low_space);
    }

    let choices = choose.choose(&Offer {
        check_image_tools: &|group, format, cloud| {
            prospects.check_image_tools(group, format, cloud)
        },
        check_video_tools: &|format| planner.check_video_tools(format),
        converts_marked_results: &|format| prospects.converts_marked_results(format),
        count_images: &|group, format| prospects.count_images(group, format),
        count_misnamed: &count_misnamed,
        estimate_images: &|group, formats, seed, stop| {
            estimators[group as usize].estimate(formats, seed, stop)
        },
        exec: planner.exec,
        find_low_memory: &|format| {
            find_low_memory(planner, memory, format, prospects.largest_video(format))
        },
        found,
        is_for_one_file: places.is_for_one_file,
        keeping: if can_remove || found.is_empty() {
            keeping
        } else {
            Ok(keeping?)
        },
        low_space,
        purpose,
        read_videos: &|formats| prospects.read_videos(formats),
        removing,
        results: &places.results,
        target: &location.path,
    })?;
    Ok(choices.map(|choices| (choices, estimators)))
}

fn count_misnamed<E: Exec>(
    planner: &Planner<E>,
    places: &Places,
    misnamed: &[ScannedFile],
    flags: Flags,
) -> Result<Renamable, ToolError> {
    if misnamed.is_empty() {
        return Ok(Renamable::default());
    }
    let choices = flags.settle();
    let destination = places.destination(choices.originals);
    let plan = plan_with_tools(planner, choices, &destination, &Taken::default())?;
    Ok(renamable(&plan, misnamed))
}

const fn can_keep(chosen: Option<Originals>) -> bool {
    matches!(chosen, None | Some(Originals::Keep))
}

/// Finds the folder for results, unless it's known already or originals won't be kept. It can be
/// created at any time before it's needed, even while a question is open.
fn find_results(
    known: Option<KnownFolder>,
    chosen: Option<Originals>,
    results: &Path,
) -> Option<KnownFolder> {
    if !can_keep(chosen) {
        return None;
    }
    known.or_else(|| KnownFolder::find(results))
}

/// Finds whether originals can be kept, unless something else was chosen.
fn check_keeping(
    chosen: Option<Originals>,
    files: &[ScannedFile],
    places: &Places,
    home: Option<&Path>,
) -> Result<(), RunError> {
    if !can_keep(chosen) {
        return Ok(());
    }
    check_destination(&places.destination(Originals::Keep), files, home)?;
    Ok(check_results_can_go_in(&places.results)?)
}

fn check_destination(
    destination: &Destination,
    files: &[ScannedFile],
    home: Option<&Path>,
) -> Result<(), ScanError> {
    let results = files.iter().map(|file| destination.folder_for(&file.path));
    let folders = results.chain([destination.folder().to_owned()]).collect();
    check_results(&folders, home)
}

/// Plans every file around some names, once the tools it takes have been checked.
fn plan_with_tools<E: Exec>(
    planner: &Planner<E>,
    choices: Choices,
    destination: &Destination,
    taken: &Taken,
) -> Result<Plan, ToolError> {
    if !planner.videos(choices, destination).is_empty() {
        planner.check_video_readers()?;
    }
    let plan = planner.plan(choices, destination, taken);
    if let Some(format) = choices.videos
        && (!plan.video_conversions.is_empty() || plan.downloads.iter().any(is_named_as_video))
    {
        planner.check_video_tools(format)?;
    }
    for group in ImageGroup::ALL {
        planner.check_group_tools(&plan, choices, group)?;
    }
    Ok(plan)
}

/// Finds the target's folder and the one for its results. A missing file has them too if there's a
/// work folder that it may be in, because a crash may have left it there. Refuses a target in the
/// Trash, where its results would go too.
fn find_work_folder_places(
    target: &Path,
    home: Option<&Path>,
    trash_around: impl Fn(&Path) -> Option<&Path>,
) -> Result<(PathBuf, PathBuf), ScanError> {
    let (folder, results) = find_folders(target, home)?;
    match trash_around(&folder) {
        Some(trash) => Err(ScanError::InTrash {
            target: target.to_owned(),
            trash: trash.to_owned(),
        }),
        None => Ok((folder, results)),
    }
}

fn find_folders(target: &Path, home: Option<&Path>) -> Result<(PathBuf, PathBuf), ScanError> {
    let missing = match Target::find(target, home) {
        Err(ScanError::Missing(missing)) => missing,
        found => {
            let found = found?;
            return Ok((found.folder().to_owned(), found.results()?));
        }
    };
    let folder = match target.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    match Target::find(folder, home) {
        Ok(found)
            if places_to_repair(found.folder(), found.folder())
                .into_iter()
                .any(may_need_repairs) =>
        {
            Ok((found.folder().to_owned(), found.folder().to_owned()))
        }
        _ => Err(ScanError::Missing(missing)),
    }
}

/// Whether a folder has a work folder, or can't be looked up to tell.
fn may_need_repairs(folder: &Path) -> bool {
    !matches!(has_work_folder(folder), Ok(false))
}

/// Where a target is if it's a single file, even if a crash displaced it.
fn target_file(target: &Path, target_folder: &Path) -> Option<PathBuf> {
    target.file_name().map(|name| target_folder.join(name))
}

/// Where earlier runs may have left something to repair before a target is converted.
fn places_to_repair<'a>(target_folder: &'a Path, results: &'a Path) -> Vec<&'a Path> {
    let mut places = find_left_above(target_folder);
    places.extend([target_folder, results]);
    places.dedup();
    places
}

/// Repairs what a crash left, then finds the target. Gives it with the repairs that wait for the user,
/// or nothing if it's missing but was reported.
fn repair_and_find(
    exec: &impl Exec,
    target: &Path,
    home: Option<&Path>,
    known_folder: &KnownFolder,
    results: &Path,
    choose: &mut impl Choose,
    mut on_repair: impl FnMut(Repair),
) -> Result<Option<(Target, Vec<WaitingRepair>)>, RunError> {
    let target_folder = known_folder.path();
    let places = places_to_repair(target_folder, results);
    if places.iter().copied().any(may_need_repairs) {
        choose.show_repairing();
    }
    let target_file = target_file(target, target_folder);
    let mut is_target_reported = false;
    let mut waiting_repairs = Vec::new();
    repair_left_in(exec, target_folder, &places, |repair| {
        is_target_reported |=
            repair.original().is_some() && repair.original() == target_file.as_deref();
        waiting_repairs.extend(repair.waiting().cloned());
        choose.show_repair(&repair);
        on_repair(repair);
    })?;
    if exec.interruption().is_some() {
        return Err(RunError::Stopped);
    }
    let found = find_after_repairs(target, home, known_folder, is_target_reported)?;
    Ok(found.map(|target| (target, waiting_repairs)))
}

/// Finds a target again, or gives nothing if it's missing but was reported.
fn find_after_repairs(
    target: &Path,
    home: Option<&Path>,
    known_folder: &KnownFolder,
    is_target_reported: bool,
) -> Result<Option<Target>, RunError> {
    if !known_folder.is_there() {
        return Err(RunError::Lost(known_folder.path().to_owned()));
    }
    match Target::find(target, home) {
        Err(ScanError::Missing(_)) if is_target_reported => Ok(None),
        found => Ok(Some(found?)),
    }
}

/// Finds how originals can give up their places, unless they're kept anyway. Refuses a choice that
/// can't work.
fn find_removing(
    chosen: Option<Originals>,
    has_trash: impl FnOnce(&Path) -> bool,
    target_folder: &Path,
) -> Result<Option<Result<Originals, WorkFolderError>>, RunError> {
    if chosen == Some(Originals::Keep) {
        return Ok(None);
    }
    let removing = check_replaceable(target_folder).map(|()| {
        if has_trash(target_folder) {
            Originals::Trash
        } else {
            Originals::Delete
        }
    });
    let Some(chosen) = chosen else {
        return Ok(Some(removing));
    };
    match (chosen, removing?) {
        (Originals::Delete, Originals::Trash) => Err(RunError::HasTrash(target_folder.to_owned())),
        (Originals::Trash, Originals::Delete) => Err(RunError::NoTrash(target_folder.to_owned())),
        (_, only) => Ok(Some(Ok(only))),
    }
}

const fn removal<T: Trash>(originals: Originals, trash: &T) -> Option<Removal<'_, T>> {
    match originals {
        Originals::Delete => Some(Removal::Delete),
        Originals::Keep => None,
        Originals::Trash => Some(Removal::Trash(trash)),
    }
}

/// Losing a folder explains any other error, and makes whatever was read from it unreliable.
fn unless_lost<T, E: Into<RunError>>(
    location: &Location,
    result: Result<T, E>,
) -> Result<T, RunError> {
    match location.lost() {
        None => result.map_err(Into::into),
        Some(Watched::Target) => Err(RunError::Lost(location.path.clone())),
        Some(lost) => Err(RunError::Lost(location.folder_of(lost).to_owned())),
    }
}

/// Says what's known about files before any is converted.
fn known_beforehand(
    folder: Option<FoundFolder>,
    misnamed: Vec<ScannedFile>,
    unreadable_files: Vec<UnreadableFile>,
    skipped: Vec<(PathBuf, SkipReason)>,
) -> impl Iterator<Item = Event> {
    let folder = folder.map(Event::FolderScanned).into_iter();
    folder
        .chain(misnamed.into_iter().map(Event::Misnamed))
        .chain(unreadable_files.into_iter().flat_map(fail_unread))
        .chain(skipped.into_iter().map(skip))
}

fn skip((path, reason): (PathBuf, SkipReason)) -> Event {
    let outcome = Outcome::Skipped(reason);
    Event::Ended { outcome, path }
}

fn fail_unread(file: UnreadableFile) -> [Event; 2] {
    let UnreadableFile { error, kind, path } = file;
    [
        Event::Started {
            kind,
            path: path.clone(),
            size: 0,
        },
        Event::Ended {
            outcome: Outcome::Failed(Failure::File(error)),
            path,
        },
    ]
}

fn describe_batches(
    images: &[Turn],
    videos: &[Turn],
    unreadable_files: &[UnreadableFile],
) -> Event {
    let batches = [(Kind::Image, images), (Kind::Video, videos)].into_iter();
    let to_download = batches.filter(|(_, turns)| turns.iter().any(Turn::is_download));
    Event::Planned {
        downloads: to_download.map(|(kind, _)| kind).collect(),
        images: batch(Kind::Image, images, unreadable_files),
        videos: batch(Kind::Video, videos, unreadable_files),
    }
}

fn batch(kind: Kind, turns: &[Turn], unreadable_files: &[UnreadableFile]) -> Tally {
    let unreadable = unreadable_files.iter().filter(|file| file.kind == kind);
    Tally {
        bytes: turns.iter().map(|turn| turn.original().stamp.size).sum(),
        files: turns.len() + unreadable.count(),
    }
}

/// Gives a warning if some originals take up more space than is free where their results go.
fn low_space(originals: u64, places: &Places) -> Option<LowSpace> {
    let Disk { free, .. } = Disk::around(&places.results)
        // The folder for the results may not be there yet, but it will be beside the originals.
        .or_else(|| Disk::around(&places.folder))?;
    (free < originals).then_some(LowSpace { free, originals })
}

/// Gives a warning if a video with this many pixels in each frame probably takes too much memory.
fn find_low_memory<E: Exec>(
    planner: &Planner<E>,
    memory: Memory,
    format: VideoFormat,
    largest: Option<u64>,
) -> Option<LowMemory> {
    let low = memory.shortage(format, largest?)?;
    let has_av1 = planner.check_video_tools(VideoFormat::Av1).is_ok();
    Some(LowMemory {
        needed_by_av1: low.needed_by_av1.filter(|_| has_av1),
        ..low
    })
}

/// Takes a file's turn, unless the run has been interrupted, which losing a folder does too. If that
/// happens partway, only a file whose result got as far as being put in place keeps its own outcome.
fn unless_interrupted(
    exec: &impl Exec,
    location: &Location,
    take: impl FnOnce() -> Outcome,
) -> Outcome {
    let stop_if = |lost: Option<Watched>| {
        if let Some(lost) = lost {
            exec.interrupt(Interruption::Lost(lost));
        }
        exec.interruption()
    };
    if stop_if(location.lost()).is_some() {
        return Outcome::NotReached;
    }
    let outcome = take();
    let interruption = match &outcome {
        // A lost disk can look like a reason to skip a file.
        Outcome::Skipped(_) if location.lost().is_none() => return outcome,
        Outcome::Converted { .. }
        | Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(_))) => {
            // A single file is out of its place even if its disk is still there.
            stop_if(location.lost_folder());
            return outcome;
        }
        _ => stop_if(location.lost()),
    };
    match (interruption, &outcome) {
        (None, _) => outcome,
        (
            Some(cause),
            Outcome::Failed(
                Failure::NotPutInPlace(_) | Failure::NotReplaced(ReplaceError::ResultNotMoved(_)),
            ),
        ) if !matches!(cause, Interruption::Lost(_)) => outcome,
        _ => Outcome::NotReached,
    }
}

fn images_at_once(cores: usize) -> usize {
    (cores / THREADS_PER_IMAGE).max(1)
}

/// Leaves out whatever can't be read, which costs a conversion but never a file, because nothing is
/// overwritten.
fn files_in(folder: &Path) -> Vec<EarlierFile> {
    let Ok(entries) = folder::list(folder) else {
        return Vec::new();
    };
    let files = map_together(entries.flatten().collect(), READS_AT_ONCE, |entry| {
        let metadata = entry.metadata().ok()?;
        (!metadata.is_dir()).then_some(EarlierFile {
            modified: metadata.modified().ok()?,
            name: entry.name.clone(),
        })
    });
    files.into_iter().flatten().collect()
}
