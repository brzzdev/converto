use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::Sender;
use std::thread;

use thiserror::Error;

use crate::cli::Choices;
use crate::convert::{Failure, Outcome, convert, convert_video};
use crate::exec::Exec;
use crate::plan::{Destination, EarlierFile, Plan, SkipReason, plan, would_read_video};
use crate::replace::{WorkFolder, WorkFolderError};
use crate::scan::{
    Image, ScanError, Scanned, ScannedFile, UnreadableFolder, Video, check_results,
    read_video_edits, scan,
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
    target: &Path,
    home: Option<&Path>,
    choices: Choices,
    events: &Sender<Event>,
) -> Result<(), RunError> {
    let mut found = Vec::new();
    let (files, destination) = match scan(target, choices.subfolders, home)? {
        Scanned::File(file) => {
            let folder = file.path.parent().unwrap_or(Path::new("/")).to_owned();
            (vec![file], Destination::Beside(folder))
        }
        Scanned::Folder(folder) => {
            let destination = Destination::Separate {
                originals: folder.path.clone(),
                results: folder.results.clone(),
            };
            found.push(Event::FolderScanned(FoundFolder {
                choices,
                closed_folders: folder.closed_folders,
                path: folder.path,
                repositories: folder.repositories,
                results: folder.results,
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
    // Nobody is listening only if reporting has already failed.
    let send = |event| {
        let _ = events.send(event);
    };
    if plan.conversions.is_empty() && plan.video_conversions.is_empty() {
        found.into_iter().for_each(send);
        return Ok(());
    }

    check_installed(exec, &needed(&plan.conversions))?;
    let work_folder = WorkFolder::open(destination.folder(), destination.originals())?;
    found.into_iter().for_each(send);
    thread::scope(|scope| {
        scope.spawn(|| {
            for conversion in plan.video_conversions {
                let path = conversion.original.path.clone();
                let outcome = convert_video(exec, conversion, &work_folder);
                send(Event::Ended { outcome, path });
            }
        });
        work_together(plan.conversions, images_at_once(cores), |conversion| {
            let path = conversion.original.path.clone();
            let outcome = convert(exec, conversion, &work_folder);
            send(Event::Ended { outcome, path });
        });
    });
    Ok(())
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
