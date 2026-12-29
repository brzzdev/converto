use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::Sender;
use std::thread;

use thiserror::Error;

use crate::cli::{Choices, Originals};
use crate::convert::{Failure, Outcome, convert, convert_video};
use crate::exec::{Exec, Interruption};
use crate::plan::{Destination, EarlierFile, Plan, SkipReason, plan, would_read_video};
use crate::replace::{
    Claim, Removal, Repair, ReplaceError, Trash, WorkFolder, WorkFolderError, check_replaceable,
    has_work_folder, repair_left_in,
};
use crate::scan::{
    Image, ScanError, Scanned, ScannedFile, Target, UnreadableFolder, Video, check_results,
    read_video_edits,
};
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
    Interrupted(Interruption),
    /// Sent before anything else, as each repair is made.
    Repaired(Repair),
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
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error(transparent)]
    WorkFolder(#[from] WorkFolderError),
}

/// Repairs what a crash left, then converts the target, given the user's home folder. Sends an event
/// as each repair is made and each file ends, or only the repairs if it stops before converting.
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
    let _claim = Claim::take(&target_folder)?;
    let removal = choose_removal(choices.originals, trash, &target_folder)?;
    let is_target_reported = repair(exec, target, &target_folder, &results, send)?;
    if exec.interruption().is_some() {
        return Ok(());
    }
    let target = match Target::find(target, home) {
        Err(ScanError::Missing(_)) if is_target_reported => return Ok(()),
        found => found?,
    };

    let in_place = |is_for_one_file| {
        removal.as_ref().map(|_| Destination::InPlace {
            folder: target_folder.clone(),
            is_for_one_file,
        })
    };
    let mut found = Vec::new();
    let (files, destination) = match target.scan(choices.subfolders)? {
        Scanned::File(file) => {
            let destination =
                in_place(true).unwrap_or_else(|| Destination::Beside(target_folder.clone()));
            (vec![file], destination)
        }
        Scanned::Folder(folder) => {
            let destination = in_place(false).unwrap_or_else(|| Destination::Separate {
                originals: target_folder.clone(),
                results: results.clone(),
            });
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
            (folder.files, destination)
        }
    };

    let results = files.iter().map(|file| destination.folder_for(&file.path));
    let folders = results.chain([destination.folder().to_owned()]).collect();
    check_results(&folders, home)?;

    let cores = thread::available_parallelism().map_or(1, usize::from);
    let plan = plan_around_tools(exec, &files, choices, &destination, cores)?;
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
    let work_folder = WorkFolder::open(destination.folder(), destination.originals())?;
    found.into_iter().for_each(send);
    let removal = removal.as_ref();
    let reason_since = |original: &ScannedFile| live_photos::find_beside(exec, original);
    thread::scope(|scope| {
        scope.spawn(|| {
            for conversion in plan.video_conversions {
                let path = conversion.original.path.clone();
                let convert =
                    || convert_video(exec, conversion, &work_folder, removal, reason_since);
                let outcome = unless_interrupted(exec, convert);
                send(Event::Ended { outcome, path });
            }
        });
        work_together(plan.conversions, images_at_once(cores), |conversion| {
            let path = conversion.original.path.clone();
            let convert = || convert(exec, conversion, &work_folder, removal, reason_since);
            let outcome = unless_interrupted(exec, convert);
            send(Event::Ended { outcome, path });
        });
    });
    if let Some(interruption) = exec.interruption() {
        send(Event::Interrupted(interruption));
    }
    Ok(())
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

/// Repairs what a crash left, and gives whether that included the target itself.
fn repair(
    exec: &impl Exec,
    target: &Path,
    target_folder: &Path,
    results: &Path,
    send: impl Fn(Event),
) -> Result<bool, WorkFolderError> {
    let mut places = vec![target_folder, results];
    places.dedup();
    let target_file = target.file_name().map(|name| target_folder.join(name));
    let mut is_target_reported = false;
    repair_left_in(exec, &places, |repair| {
        is_target_reported |=
            repair.original().is_some() && repair.original() == target_file.as_deref();
        send(Event::Repaired(repair));
    })?;
    Ok(is_target_reported)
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

/// Converts a file unless the run has been interrupted. If that happens partway, only a file whose
/// result got as far as being put in place keeps its own outcome.
fn unless_interrupted(exec: &impl Exec, convert: impl FnOnce() -> Outcome) -> Outcome {
    if exec.interruption().is_some() {
        return Outcome::NotReached;
    }
    match convert() {
        outcome @ (Outcome::Converted { .. }
        | Outcome::Failed(
            Failure::NotPutInPlace(_)
            | Failure::NotReplaced(ReplaceError::Displaced(_) | ReplaceError::ResultNotMoved(_)),
        )
        | Outcome::Skipped(_)) => outcome,
        _ if exec.interruption().is_some() => Outcome::NotReached,
        outcome => outcome,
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
