use std::collections::BTreeMap;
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
use crate::replace::{Claim, ReplaceError, Trash, WorkFolder, WorkFolderError, check_replaceable};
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
    /// Sent first, and only if the target is a folder.
    FolderScanned(FoundFolder),
    /// Sent last.
    Interrupted(Interruption),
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
        "the disk that {} is on has no Trash. Use `--originals keep` to leave the originals where \
         they are",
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

/// Sends nothing if it stops before converting.
pub fn run(
    exec: &impl Exec,
    trash: &impl Trash,
    target: &Path,
    home: Option<&Path>,
    choices: Choices,
    events: &Sender<Event>,
) -> Result<(), RunError> {
    let target = Target::find(target, home)?;
    let target_folder = target.folder().to_owned();
    let _claim = Claim::take(&target_folder)?;
    let trash = (choices.originals == Originals::Trash).then_some(trash);
    if let Some(trash) = trash {
        check_can_go_to(trash, &target_folder)?;
    }
    let results = target.results()?;
    for folder in [&target_folder, &results] {
        WorkFolder::check_unused(folder)?;
    }

    let mut found = Vec::new();
    let (files, destination) = match target.scan(choices.subfolders)? {
        Scanned::File(file) => {
            let destination = if trash.is_some() {
                Destination::InPlace {
                    folder: target_folder,
                    is_for_one_file: true,
                }
            } else {
                Destination::Beside(target_folder)
            };
            (vec![file], destination)
        }
        Scanned::Folder(folder) => {
            let destination = if trash.is_some() {
                Destination::InPlace {
                    folder: target_folder,
                    is_for_one_file: false,
                }
            } else {
                Destination::Separate {
                    originals: target_folder,
                    results: results.clone(),
                }
            };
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
    let (live_photos, first_look) = live_photos::find(exec, &files, cores);
    let plan = plan_around_tools(exec, &files, choices, live_photos, &destination)?;
    found.extend(plan.skipped.into_iter().map(|(path, reason)| Event::Ended {
        outcome: Outcome::Skipped(reason),
        path,
    }));
    // Nobody is listening only if reporting has already failed.
    let send = |event| {
        let _ = events.send(event);
    };
    if plan.conversions.is_empty() && plan.video_conversions.is_empty() {
        found.into_iter().for_each(send);
        return Ok(());
    }

    check_installed(exec, &needed(&plan.conversions))?;
    exec.begin_changes();
    if exec.interruption().is_some() {
        // Nothing has changed yet, so there's nothing to tidy up.
        return Ok(());
    }
    let work_folder = WorkFolder::open(destination.folder(), destination.originals())?;
    found.into_iter().for_each(send);
    let reason_since = |original: &ScannedFile| first_look.reason_since(exec, original);
    thread::scope(|scope| {
        scope.spawn(|| {
            for conversion in plan.video_conversions {
                let path = conversion.original.path.clone();
                let convert = || convert_video(exec, conversion, &work_folder, trash, reason_since);
                let outcome = unless_interrupted(exec, convert);
                send(Event::Ended { outcome, path });
            }
        });
        work_together(plan.conversions, images_at_once(cores), |conversion| {
            let path = conversion.original.path.clone();
            let convert = || convert(exec, conversion, &work_folder, trash, reason_since);
            let outcome = unless_interrupted(exec, convert);
            send(Event::Ended { outcome, path });
        });
    });
    if let Some(interruption) = exec.interruption() {
        send(Event::Interrupted(interruption));
    }
    Ok(())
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

fn check_can_go_to(trash: &impl Trash, originals: &Path) -> Result<(), RunError> {
    check_replaceable(originals)?;
    if !trash.is_available(originals) {
        return Err(RunError::NoTrash(originals.to_owned()));
    }
    Ok(())
}

/// Plans every file, leaving out whatever the installed tools can't read.
fn plan_around_tools(
    exec: &impl Exec,
    files: &[ScannedFile],
    choices: Choices,
    mut left_alone: BTreeMap<PathBuf, SkipReason>,
    destination: &Destination,
) -> Result<Plan, RunError> {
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
