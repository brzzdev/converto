use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::Sender;
use std::thread;

use thiserror::Error;

use crate::cli::{Choices, Originals};
use crate::convert::{Failure, Outcome, convert, convert_video};
use crate::exec::{Exec, Interruption};
use crate::known_folder::KnownFolder;
use crate::plan::{Destination, EarlierFile, Plan, SkipReason, plan, would_read_video};
use crate::replace::{
    Claim, Removal, Repair, ReplaceError, Trash, WorkFolder, WorkFolderError, check_replaceable,
    has_work_folder, repair_left_in,
};
use crate::scan::{
    Image, Location, ScanError, Scanned, ScannedFile, Target, UnreadableFolder, Video,
    check_results, read_video_edits,
};
use crate::space::{Disk, Space};
use crate::tools::{Tool, ToolError, check_installed, ffmpeg, ffprobe, heif, needed};

mod live_photos;

const THREADS_PER_IMAGE: usize = 2;

#[derive(Debug)]
pub enum Event {
    Ended {
        outcome: Outcome,
        path: PathBuf,
    },
    /// Sent before any file ends, and only if the target is a folder.
    FolderScanned(FoundFolder),
    /// Sent last.
    Interrupted {
        cause: Interruption,
        /// The target can disappear after another cause has already stopped the run.
        is_target_lost: bool,
    },
    /// Sent before anything else, as each repair is made.
    Repaired(Repair),
    /// Sent before any file ends, if the originals take up more space than is free.
    SpaceIsLow {
        free: u64,
        originals: u64,
    },
}

#[derive(Debug)]
pub struct FoundFolder {
    pub choices: Choices,
    pub closed_folders: usize,
    pub path: PathBuf,
    pub repositories: usize,
    pub results: PathBuf,
    pub unreadable_folders: Vec<UnreadableFolder>,
}

/// A problem that stops the run.
#[derive(Debug, Error)]
pub enum RunError {
    #[error(
        "the disk that {} is on has a Trash. Use `--originals trash` to move the originals there",
        .0.display()
    )]
    HasTrash(PathBuf),
    #[error(
        "the disk that {} is on has no Trash. Use `--originals keep` to leave the originals where \
         they are, or `--originals delete` to delete them for good",
        .0.display()
    )]
    NoTrash(PathBuf),
    #[error(transparent)]
    Scan(#[from] ScanError),
    #[error("{} disappeared before anything was converted", .0.display())]
    TargetLost(PathBuf),
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error(transparent)]
    WorkFolder(#[from] WorkFolderError),
}

/// Repairs what a crash left, then converts the target, given the user's home folder. Sends an event
/// as each repair is made and each file ends, or only the repairs and a warning if it stops before
/// converting.
pub fn run(
    exec: &impl Exec,
    trash: &impl Trash,
    target: &Path,
    home: Option<&Path>,
    choices: Choices,
    events: &Sender<Event>,
) -> Result<(), RunError> {
    // Nobody is listening only if reporting has already failed.
    let send = |event| {
        let _ = events.send(event);
    };
    let (target_folder, results) = find_work_folder_places(target, home)?;
    let known_folder = KnownFolder::new(&target_folder);
    let _claim = Claim::take(&target_folder)?;
    let removal = choose_removal(choices.originals, trash, &target_folder)?;
    let Some(target) = repair_and_find(exec, target, home, &known_folder, &results, send)? else {
        return Ok(());
    };
    let location = target.location(known_folder);
    let mut found = Vec::new();
    let scanned = unless_lost(&location, target.scan(choices.subfolders))?;
    let is_for_one_file = matches!(scanned, Scanned::File(_));
    let destination = match (&removal, is_for_one_file) {
        (Some(_), _) => Destination::InPlace {
            folder: target_folder,
            is_for_one_file,
        },
        (None, true) => Destination::Beside(target_folder),
        (None, false) => Destination::Separate {
            originals: target_folder,
            results: results.clone(),
        },
    };
    let files = match scanned {
        Scanned::File(file) => vec![file],
        Scanned::Folder(folder) => {
            found.push(Event::FolderScanned(FoundFolder {
                choices,
                closed_folders: folder.closed_folders,
                path: folder.path,
                repositories: folder.repositories,
                results,
                unreadable_folders: folder.unreadable_folders,
            }));
            let unreadable_files = folder.unreadable_files.into_iter();
            found.extend(
                unreadable_files
                    .filter(|file| choices.include(file.kind))
                    .map(|file| Event::Ended {
                        outcome: Outcome::Failed(Failure::File(file.error)),
                        path: file.path,
                    }),
            );
            folder.files
        }
    };

    let results = files.iter().map(|file| destination.folder_for(&file.path));
    let folders = results.chain([destination.folder().to_owned()]).collect();
    check_results(&folders, home)?;

    let cores = thread::available_parallelism().map_or(1, usize::from);
    let plan = plan_around_tools(exec, &files, choices, &destination, cores);
    let plan = unless_lost(&location, plan)?;
    let low_space = low_space(&plan, &destination);
    found.extend(plan.skipped.into_iter().map(|(path, reason)| Event::Ended {
        outcome: Outcome::Skipped(reason),
        path,
    }));
    if plan.conversions.is_empty() && plan.video_conversions.is_empty() {
        found.into_iter().for_each(send);
        return Ok(());
    }

    check_installed(exec, &needed(&plan.conversions))?;
    exec.begin_changes();
    if exec.interruption().is_some() {
        return Ok(());
    }
    low_space.map(send);
    let work_folder = WorkFolder::open(destination.folder(), destination.originals());
    let work_folder = unless_lost(&location, work_folder)?;
    found.into_iter().for_each(send);
    let removal = removal.as_ref();
    let reason_since = |original: &ScannedFile| live_photos::find_beside(exec, original);
    let space = Space::new(destination.folder());
    thread::scope(|scope| {
        scope.spawn(|| {
            for conversion in plan.video_conversions {
                let path = conversion.original.path.clone();
                let needed = conversion.space_needed();
                let convert =
                    || convert_video(exec, conversion, &work_folder, removal, reason_since);
                let outcome = convert_if_possible(exec, &location, &space, needed, convert);
                send(Event::Ended { outcome, path });
            }
        });
        work_together(plan.conversions, images_at_once(cores), |conversion| {
            let path = conversion.original.path.clone();
            let needed = conversion.space_needed();
            let convert = || convert(exec, conversion, &work_folder, removal, reason_since);
            let outcome = convert_if_possible(exec, &location, &space, needed, convert);
            send(Event::Ended { outcome, path });
        });
    });
    exec.interruption()
        .map(|cause| interrupted(cause, &location))
        .map(send);
    Ok(())
}

fn interrupted(cause: Interruption, location: &Location) -> Event {
    Event::Interrupted {
        cause,
        is_target_lost: cause == Interruption::TargetLost || !location.folder.is_there(),
    }
}

/// Finds the target's folder and the one for its results. A missing file has them too if there's a
/// work folder where it would be, because a crash may have left it in there.
fn find_work_folder_places(
    target: &Path,
    home: Option<&Path>,
) -> Result<(PathBuf, PathBuf), ScanError> {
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
        Ok(found) if !matches!(has_work_folder(found.folder()), Ok(false)) => {
            Ok((found.folder().to_owned(), found.folder().to_owned()))
        }
        _ => Err(ScanError::Missing(missing)),
    }
}

/// Repairs what a crash left in the target's folder and the one for its results, then finds the
/// target. Gives nothing if the run was interrupted, or the target is missing but was reported.
fn repair_and_find(
    exec: &impl Exec,
    target: &Path,
    home: Option<&Path>,
    known_folder: &KnownFolder,
    results: &Path,
    send: impl Fn(Event),
) -> Result<Option<Target>, RunError> {
    let target_folder = known_folder.path();
    let mut places = vec![target_folder, results];
    places.dedup();
    let target_file = target.file_name().map(|name| target_folder.join(name));
    let mut is_target_reported = false;
    repair_left_in(exec, &places, |repair| {
        is_target_reported |=
            repair.original().is_some() && repair.original() == target_file.as_deref();
        send(Event::Repaired(repair));
    })?;
    if exec.interruption().is_some() {
        return Ok(None);
    }
    if !known_folder.is_there() {
        return Err(RunError::TargetLost(target_folder.to_owned()));
    }
    match Target::find(target, home) {
        Err(ScanError::Missing(_)) if is_target_reported => Ok(None),
        found => Ok(Some(found?)),
    }
}

/// Finds how originals give up their places, if they do.
fn choose_removal<'a, T: Trash>(
    originals: Originals,
    trash: &'a T,
    target_folder: &Path,
) -> Result<Option<Removal<'a, T>>, RunError> {
    let removal = match originals {
        Originals::Delete => Removal::Delete,
        Originals::Keep => return Ok(None),
        Originals::Trash => Removal::Trash(trash),
    };
    check_replaceable(target_folder)?;
    match (&removal, trash.is_available(target_folder)) {
        (Removal::Delete, true) => Err(RunError::HasTrash(target_folder.to_owned())),
        (Removal::Trash(_), false) => Err(RunError::NoTrash(target_folder.to_owned())),
        _ => Ok(Some(removal)),
    }
}

/// Losing the target explains any other error, and makes whatever was read from it unreliable.
fn unless_lost<T, E: Into<RunError>>(
    location: &Location,
    result: Result<T, E>,
) -> Result<T, RunError> {
    if location.is_lost() {
        return Err(RunError::TargetLost(location.path.clone()));
    }
    result.map_err(Into::into)
}

/// Gives a warning if the originals take up more space than is free where the results go.
fn low_space(plan: &Plan, destination: &Destination) -> Option<Event> {
    let images = plan.conversions.iter().map(|image| &image.original);
    let videos = plan.video_conversions.iter().map(|video| &video.original);
    let originals = images.chain(videos).map(|file| file.stamp.size).sum();
    let Disk { free, .. } = Disk::around(destination.folder())
        // The folder for the results may not be there yet, but it will be beside the originals.
        .or_else(|| Disk::around(destination.originals()))?;
    (free < originals).then_some(Event::SpaceIsLow { free, originals })
}

/// Converts a file if it fits, unless the run has been interrupted, which losing the target does
/// too. If that happens partway, only a file whose result got as far as being put in place keeps its
/// own outcome.
fn convert_if_possible(
    exec: &impl Exec,
    location: &Location,
    space: &Space,
    space_needed: u64,
    convert: impl FnOnce() -> Outcome,
) -> Outcome {
    let stop_if = |is_lost: bool| {
        if is_lost {
            exec.interrupt(Interruption::TargetLost);
        }
        exec.interruption()
    };
    if stop_if(location.is_lost()).is_some() {
        return Outcome::NotReached;
    }
    let outcome = match space.set_aside(space_needed) {
        Some(_set_aside) => convert(),
        None => Outcome::Skipped(SkipReason::NoRoom),
    };
    let interruption = match &outcome {
        // A lost disk can look like a reason to skip a file.
        Outcome::Skipped(_) if !location.is_lost() => return outcome,
        Outcome::Converted { .. }
        | Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(_))) => {
            // A single file is out of its place even if its disk is still there.
            stop_if(!location.folder.is_there());
            return outcome;
        }
        _ => stop_if(location.is_lost()),
    };
    match (interruption, &outcome) {
        (None, _) => outcome,
        (
            Some(cause),
            Outcome::Failed(
                Failure::NotPutInPlace(_) | Failure::NotReplaced(ReplaceError::ResultNotMoved(_)),
            ),
        ) if cause != Interruption::TargetLost => outcome,
        _ => Outcome::NotReached,
    }
}

/// Plans every file, leaving out Live Photos and whatever the installed tools can't read.
fn plan_around_tools(
    exec: &impl Exec,
    files: &[ScannedFile],
    choices: Choices,
    destination: &Destination,
    cores: usize,
) -> Result<Plan, RunError> {
    let mut left_alone = live_photos::find(exec, files, cores);
    let mut others = files
        .iter()
        .filter(|file| !left_alone.contains_key(&file.path));
    let has_videos = others.any(|file| would_read_video(file, choices, destination));
    if let Some(format) = choices.videos.filter(|_| has_videos) {
        check_installed(exec, &ffmpeg::TOOLS)?;
        ffmpeg::check_encoder(exec, format)?;
    }

    loop {
        let read_video = |path: &Path, container| {
            let video = ffprobe::read(exec, container, path).ok()?;
            let edits = read_video_edits(path, container).ok()?;
            Some(Video { edits, ..video })
        };
        let plan = plan(
            files.to_vec(),
            choices,
            &left_alone,
            destination,
            files_in,
            read_video,
        );
        let heics: Vec<_> = plan
            .conversions
            .iter()
            .filter(|conversion| matches!(conversion.image, Image::Heic { .. }))
            .map(|conversion| (conversion.original.path.clone(), SkipReason::NoHeicDecoder))
            .collect();
        if heics.is_empty() {
            return Ok(plan);
        }
        check_installed(exec, &[Tool::HeifDec])?;
        if heif::can_decode(exec)? {
            return Ok(plan);
        }
        // Another file, even another HEIC, may now have the name that one of these would have had.
        left_alone.extend(heics);
    }
}

fn work_together<T: Send>(items: Vec<T>, at_once: usize, work: impl Fn(T) + Sync) {
    let workers = at_once.min(items.len());
    let waiting = Mutex::new(items.into_iter());
    let next = || {
        let mut waiting = waiting.lock().expect("taking the next one doesn't panic");
        waiting.next()
    };
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some(item) = next() {
                    work(item);
                }
            });
        }
    });
}

fn images_at_once(cores: usize) -> usize {
    (cores / THREADS_PER_IMAGE).max(1)
}

/// Leaves out whatever can't be read, which costs a conversion but never a file, because nothing is
/// overwritten.
fn files_in(folder: &Path) -> Vec<EarlierFile> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            (!metadata.is_dir()).then_some(EarlierFile {
                modified: metadata.modified().ok()?,
                name: entry.file_name(),
            })
        })
        .collect()
}
