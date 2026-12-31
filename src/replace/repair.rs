use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::process::getuid;
use thiserror::Error;

#[cfg(target_os = "macos")]
use super::acl::Acl;
#[cfg(target_os = "macos")]
use super::slot::open_on_disk;
use super::slot::{
    Record, Slot, aside, check_on_disk, checksum, file_to_download, is_at, is_there,
};
use super::{
    LOCK_NAME, Opened, Placement, WORK_FOLDER_NAME, WorkFolder, WorkFolderError, check_writable,
    damaged_result, delete_original, is_empty_file, remove_placeholder, rename_without_overwriting,
    up_to_top_of_disk, write_folder_above_to_disk, write_folder_to_disk,
};
use crate::exec::Exec;
use crate::folder;
use crate::known_folder::Identity;
use crate::scan::keeps_identities;

/// What the Trash may have that an original still needs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InTrash {
    Nothing,
    OnlyGoodCopy,
    /// The same file as an original that's in its place, as a power cut can leave on FAT and exFAT.
    /// Emptying the Trash would then damage it.
    SameFile,
}

/// What was done about something that an earlier run left in its work folder.
#[derive(Debug)]
pub enum Repair {
    /// Unfinished results were deleted, whose originals had never moved, or ones that another run
    /// had made again and put in place since.
    Cleared {
        work_folder: PathBuf,
    },
    /// A power cut left one file with two names, so that deleting either could damage the other.
    /// Everything stays where it is.
    ListedTwice {
        in_trash: InTrash,
        /// Whether the disk could tell that from two files that are the same.
        is_certain: bool,
        original: PathBuf,
        places: [PathBuf; 2],
    },
    /// The original is in its place, but the Trash may have the same file.
    MayShareTrash {
        original: PathBuf,
    },
    /// Everything stays where it is.
    NotMade {
        in_trash: InTrash,
        kept: Vec<PathBuf>,
        /// Nothing if there's no telling which original it was.
        original: Option<PathBuf>,
        reason: io::Error,
        /// Where the result may be if it isn't among what was kept.
        result: Option<PathBuf>,
    },
    /// The original was deleted, with its result in place.
    OriginalDeleted {
        original: PathBuf,
        result: PathBuf,
    },
    OriginalPutBack {
        original: PathBuf,
    },
    /// The result was deleted, with its original in place.
    ResultDiscarded {
        original: PathBuf,
    },
    ResultPutInPlace {
        original: PathBuf,
        result: PathBuf,
    },
    /// Everything stays where it is.
    Waiting(WaitingRepair),
}

/// A repair that can't be made until the user has done something.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WaitingRepair {
    pub in_trash: InTrash,
    /// Where the original and its result belong. Nothing if there's no telling which original it was.
    pub places: Option<[PathBuf; 2]>,
    /// The folder that the original is in, or in a subfolder of.
    pub root: PathBuf,
    pub waits_for: WaitsFor,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WaitsFor {
    /// Files that are only in the cloud, and would have to be read.
    Download(Vec<PathBuf>),
    /// A file that's in the way.
    Move(PathBuf),
}

impl WaitingRepair {
    /// Finds whether the user can do something about what a repair stopped at.
    fn of(error: &io::Error, slot: &Slot, record: Option<&Record>) -> Option<Self> {
        let waits_for = if let Some(file) = file_to_download(error) {
            WaitsFor::Download(files_to_download(file, slot, record))
        } else {
            WaitsFor::Move(file_in_the_way(error)?.to_owned())
        };
        // No disk that can list a file twice has files that are only in the cloud.
        let may_be_listed_twice = || matches!(waits_for, WaitsFor::Move(_));
        Some(Self {
            in_trash: in_trash(slot, record, may_be_listed_twice),
            places: record.map(|record| [record.original.clone(), record.destination.clone()]),
            root: slot.root().to_owned(),
            waits_for,
        })
    }

    /// Finds whether a work folder can't be used because its lock has to be downloaded first.
    fn of_lock(root: &Path, error: &WorkFolderError) -> Option<Self> {
        let WorkFolderError::Unusable { source, .. } = error else {
            return None;
        };
        let lock = file_to_download(source)?;
        Some(Self {
            in_trash: InTrash::OnlyGoodCopy,
            places: None,
            root: root.to_owned(),
            waits_for: WaitsFor::Download(vec![lock.to_owned()]),
        })
    }

    /// Whether it may need a file to stay as it is until it's made.
    #[must_use]
    pub fn may_need(&self, file: &Path) -> bool {
        match &self.places {
            Some(places) => places.iter().any(|place| place == file),
            None => file.starts_with(&self.root),
        }
    }

    #[must_use]
    pub fn original(&self) -> Option<&Path> {
        self.places.as_ref().map(|[original, _]| original.as_path())
    }
}

/// Finds everything to download at once, with the file that a repair stopped at.
fn files_to_download(stopped_at: &Path, slot: &Slot, record: Option<&Record>) -> Vec<PathBuf> {
    let in_place = record.into_iter().flat_map(|record| {
        [
            (record.original_stamp, &record.original),
            (record.result_stamp, &record.destination),
        ]
    });
    let in_place = in_place.filter(|(stamp, place)| matches!(is_at(*stamp, place), Ok(true)));
    let mut files: Vec<_> = slot
        .files()
        .into_iter()
        .chain(in_place.map(|(_, place)| place.clone()))
        .filter(|file| check_on_disk(file).is_err_and(|error| file_to_download(&error).is_some()))
        .collect();
    if !files.iter().any(|file| file == stopped_at) {
        files.push(stopped_at.to_owned());
    }
    files
}

impl Repair {
    /// Whether nothing is left of it for a later run.
    #[must_use]
    pub const fn is_made(&self) -> bool {
        !matches!(
            self,
            Self::ListedTwice { .. } | Self::NotMade { .. } | Self::Waiting(_)
        )
    }

    #[must_use]
    pub const fn in_trash(&self) -> InTrash {
        match self {
            Self::ListedTwice { in_trash, .. } | Self::NotMade { in_trash, .. } => *in_trash,
            Self::MayShareTrash { .. } => InTrash::SameFile,
            Self::Cleared { .. }
            | Self::OriginalDeleted { .. }
            | Self::OriginalPutBack { .. }
            | Self::ResultDiscarded { .. }
            | Self::ResultPutInPlace { .. } => InTrash::Nothing,
            Self::Waiting(waiting) => waiting.in_trash,
        }
    }

    #[must_use]
    pub const fn waiting(&self) -> Option<&WaitingRepair> {
        match self {
            Self::Waiting(waiting) => Some(waiting),
            _ => None,
        }
    }

    /// Gives nothing if there's no telling which original it was, or there were several.
    #[must_use]
    pub fn original(&self) -> Option<&Path> {
        match self {
            Self::Cleared { .. } => None,
            Self::ListedTwice { original, .. }
            | Self::MayShareTrash { original }
            | Self::OriginalDeleted { original, .. }
            | Self::OriginalPutBack { original }
            | Self::ResultDiscarded { original }
            | Self::ResultPutInPlace { original, .. } => Some(original),
            Self::NotMade { original, .. } => original.as_deref(),
            Self::Waiting(waiting) => waiting.original(),
        }
    }
}

/// What an earlier run left in its work folder, for the next one to repair or clear.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LeftBehind {
    /// An original that may be out of its place, or have an unused result.
    Original {
        can_be_repaired: bool,
        path: PathBuf,
    },
    /// A work folder that a run couldn't use, so that nothing in it could be repaired.
    UnusableWorkFolder(PathBuf),
    Waiting(WaitingRepair),
    /// Anything else in a work folder.
    WorkFolder(PathBuf),
}

impl LeftBehind {
    #[must_use]
    pub const fn waiting(&self) -> Option<&WaitingRepair> {
        match self {
            Self::Waiting(waiting) => Some(waiting),
            _ => None,
        }
    }

    #[must_use]
    pub fn original(&self) -> Option<&Path> {
        match self {
            Self::Original { path, .. } => Some(path),
            Self::UnusableWorkFolder(_) | Self::WorkFolder(_) => None,
            Self::Waiting(waiting) => waiting.original(),
        }
    }
}

pub fn has_work_folder(folder: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(folder.join(WORK_FOLDER_NAME)) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if matches!(error.kind(), ErrorKind::NotADirectory | ErrorKind::NotFound) => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Finds the folders above a target's own where a run left something that may belong in the target's.
/// Looks only in work folders of the same user, because others could put anything in theirs.
#[must_use]
pub fn find_left_above(target_folder: &Path) -> Vec<&Path> {
    let has_own_work_folder = |folder: &Path| {
        fs::symlink_metadata(folder.join(WORK_FOLDER_NAME))
            .is_ok_and(|found| found.uid() == getuid().as_raw())
    };
    up_to_top_of_disk(target_folder)
        .skip(1)
        .filter(|folder| has_own_work_folder(folder))
        .filter(|folder| {
            !entries_for(target_folder, folder).is_ok_and(|entries| entries.is_empty())
        })
        .collect()
}

/// Repairs what earlier runs left for a target in the work folders of some folders. Changes nothing if
/// another run is using any of them. An interruption stops it only between repairs.
pub fn repair_left_in(
    exec: &impl Exec,
    target_folder: &Path,
    folders: &[&Path],
    mut on_repair: impl FnMut(Repair),
) -> Result<(), WorkFolderError> {
    let folders: Vec<_> = folders
        .iter()
        .map(|folder| (folder, has_work_folder(folder)))
        .filter(|(_, has_one)| !matches!(has_one, Ok(false)))
        .collect();
    if folders.is_empty() {
        return Ok(());
    }
    exec.begin_changes();
    let mut left = Vec::new();
    let mut unusable = Vec::new();
    for (folder, has_one) in folders {
        let path = folder.join(WORK_FOLDER_NAME);
        let opened = has_one
            .map_err(|source| WorkFolderError::Unusable {
                path: path.clone(),
                source,
            })
            .and_then(|_| WorkFolder::open_existing(folder));
        match opened {
            Ok(work_folder) => left.push(work_folder),
            Err(error @ WorkFolderError::InUse(_)) => return Err(error),
            Err(error) => unusable.push((folder, path, error)),
        }
    }

    for (folder, path, error) in unusable {
        // An empty one has nothing to repair.
        if entries_for(target_folder, folder).is_ok_and(|entries| entries.is_empty()) {
            continue;
        }
        if let Some(waiting) = WaitingRepair::of_lock(folder, &error) {
            on_repair(Repair::Waiting(waiting));
            continue;
        }
        on_repair(Repair::NotMade {
            in_trash: InTrash::OnlyGoodCopy,
            kept: vec![path],
            original: None,
            reason: io::Error::other(error),
            result: None,
        });
    }
    for work_folder in left {
        repair_all(exec, target_folder, &work_folder, &mut on_repair);
    }
    exec.end_changes();
    Ok(())
}

/// Finds what [`repair_left_in`] would repair or clear, and changes nothing. Fails only if another
/// run is using any of the work folders.
pub fn find_left_in(
    target_folder: &Path,
    folders: &[&Path],
) -> Result<Vec<LeftBehind>, WorkFolderError> {
    let mut left = Vec::new();
    for folder in folders {
        if matches!(has_work_folder(folder), Ok(false)) {
            continue;
        }
        let checked = match WorkFolder::check_existing(folder) {
            Err(error @ WorkFolderError::InUse(_)) => return Err(error),
            checked => checked,
        };
        let path = folder.join(WORK_FOLDER_NAME);
        let entries = match entries_for(target_folder, folder) {
            Ok(entries) if checked.is_ok() || entries.is_empty() => entries,
            _ => {
                let waiting = checked
                    .err()
                    .and_then(|error| WaitingRepair::of_lock(folder, &error));
                left.push(
                    waiting.map_or(LeftBehind::UnusableWorkFolder(path), LeftBehind::Waiting),
                );
                continue;
            }
        };
        let mut has_others = false;
        for entry in entries {
            if !matches!(is_slot(&entry), Ok(true)) {
                has_others = true;
                continue;
            }
            let slot = Slot::at(folder, entry);
            let (record, foreseen) = match slot.read_record() {
                Ok(Some(record)) => {
                    let foreseen = foresee(&slot, &record);
                    (Some(record), foreseen)
                }
                Ok(None) => (None, Err(unfamiliar_contents())),
                Err(error) => (None, Err(error)),
            };
            let stopped_at = foreseen.as_ref().err();
            let waiting =
                stopped_at.and_then(|error| WaitingRepair::of(error, &slot, record.as_ref()));
            if let Some(waiting) = waiting {
                left.push(LeftBehind::Waiting(waiting));
                continue;
            }
            let Some(record) = record else {
                has_others = true;
                continue;
            };
            if matches!(foreseen, Ok(false)) {
                continue;
            }
            left.push(LeftBehind::Original {
                can_be_repaired: foreseen.is_ok(),
                path: record.original,
            });
        }
        if has_others {
            left.push(LeftBehind::WorkFolder(path));
        }
    }
    Ok(left)
}

fn repair_all(
    exec: &impl Exec,
    target_folder: &Path,
    work_folder: &WorkFolder,
    on_repair: &mut impl FnMut(Repair),
) {
    let path = &work_folder.path;
    let entries = match entries_for(target_folder, &work_folder.parent) {
        Ok(entries) => entries,
        Err(error) => return on_repair(unread(path.clone(), error)),
    };
    let mut has_cleared = false;
    for entry in entries {
        if exec.interruption().is_some() {
            return;
        }
        if let Err(error) = work_folder.folder.check() {
            on_repair(unread(entry, error));
            continue;
        }
        match is_slot(&entry) {
            Ok(true) => {}
            Ok(false) => {
                on_repair(unfamiliar(entry, InTrash::OnlyGoodCopy));
                continue;
            }
            Err(error) => {
                on_repair(unread(entry, error));
                continue;
            }
        }
        let slot = Slot::at(&work_folder.parent, entry);
        let repair = repair(&slot, path);
        let is_done = repair.as_ref().is_none_or(Repair::is_made);
        match repair {
            Some(Repair::Cleared { .. }) if has_cleared => {}
            Some(repair) => {
                has_cleared |= matches!(repair, Repair::Cleared { .. });
                on_repair(repair);
            }
            None => {}
        }
        if is_done && !matches!(is_there(slot.path()), Ok(false)) {
            on_repair(unfamiliar(slot.path().to_owned(), InTrash::Nothing));
        }
    }
}

fn unread(kept: PathBuf, reason: io::Error) -> Repair {
    Repair::NotMade {
        in_trash: InTrash::OnlyGoodCopy,
        kept: vec![kept],
        original: None,
        reason,
        result: None,
    }
}

fn unfamiliar(kept: PathBuf, in_trash: InTrash) -> Repair {
    Repair::NotMade {
        in_trash,
        kept: vec![kept],
        original: None,
        reason: unfamiliar_contents(),
        result: None,
    }
}

fn unfamiliar_contents() -> io::Error {
    io::Error::other("converto didn't put everything there")
}

/// Lists what's in a work folder by name, without the lock and whatever macOS adds by itself.
fn entries(work_folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut entries = Vec::new();
    for entry in folder::list(work_folder)? {
        let entry = entry?;
        if entry.name != LOCK_NAME && !entry.name.as_bytes().starts_with(b".") {
            entries.push(entry.path);
        }
    }
    entries.sort();
    Ok(entries)
}

/// Lists what's in the work folder of a folder. If that's above the target's own, leaves out what's
/// known to belong elsewhere, where another run may be converting.
fn entries_for(target_folder: &Path, folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut entries = entries(&folder.join(WORK_FOLDER_NAME))?;
    let is_above = folder != target_folder && target_folder.starts_with(folder);
    if is_above {
        entries.retain(|entry| {
            matches!(is_slot(entry), Ok(true))
                && may_belong_in(target_folder, &Slot::at(folder, entry.clone()))
        });
    }
    Ok(entries)
}

fn may_belong_in(target_folder: &Path, slot: &Slot) -> bool {
    match slot.read_record() {
        Ok(None) => false,
        Ok(Some(record)) => {
            let original_folder = record.original.parent().map(fs::canonicalize);
            matches!(original_folder, Some(Ok(found)) if found.starts_with(target_folder))
        }
        Err(_) => true,
    }
}

fn is_slot(entry: &Path) -> io::Result<bool> {
    let is_number = |part: &str| part.parse::<usize>().is_ok();
    let is_named_as_one = entry
        .file_name()
        .and_then(OsStr::to_str)
        .and_then(|name| name.split_once('-'))
        .is_some_and(|(process, number)| is_number(process) && is_number(number));
    Ok(is_named_as_one && fs::symlink_metadata(entry)?.is_dir())
}

/// Repairs one slot. Gives nothing if its run had only the slot itself left to clear.
fn repair(slot: &Slot, work_folder: &Path) -> Option<Repair> {
    let not_made = |record: Option<Record>, reason: io::Error| {
        if let Some(waiting) = WaitingRepair::of(&reason, slot, record.as_ref()) {
            return Some(Repair::Waiting(waiting));
        }
        let is_left = |path: &Path| !matches!(is_there(path), Ok(false));
        let mut kept: Vec<_> = [slot.original(), slot.result().to_owned()]
            .into_iter()
            .filter(|path| is_left(path))
            .collect();
        if kept.is_empty() {
            kept.push(slot.path().to_owned());
        }
        let in_trash = in_trash(slot, record.as_ref(), || may_list_twice(slot));
        let is_kept = is_left(slot.result());
        let is_lost = !is_left(slot.path());
        let (original, result) = record
            .map(|record| {
                let is_elsewhere =
                    matches!(is_at(record.result_stamp, &record.destination), Ok(false));
                let may_be_in_place = !is_kept && (is_lost || !is_elsewhere);
                (
                    record.original,
                    may_be_in_place.then_some(record.destination),
                )
            })
            .unzip();
        Some(Repair::NotMade {
            in_trash,
            kept,
            original,
            reason,
            result: result.flatten(),
        })
    };

    let record = match slot.read_record() {
        Ok(Some(record)) => record,
        Ok(None) => {
            if let Err(error) = slot.check_reachable() {
                return not_made(None, error);
            }
            if matches!(slot.has_original(), Ok(false)) {
                slot.clear();
                return Some(Repair::Cleared {
                    work_folder: work_folder.to_owned(),
                });
            }
            let reason = io::Error::other("there's no record of where it belongs");
            return not_made(None, reason);
        }
        Err(error) => return not_made(None, error),
    };
    match listed_twice(slot, &record) {
        Ok(None) => {}
        Ok(Some((places, is_certain))) => {
            return Some(Repair::ListedTwice {
                in_trash: in_trash(slot, Some(&record), || true),
                is_certain,
                original: record.original,
                places,
            });
        }
        Err(error) => return not_made(Some(record), error),
    }
    match put_right(slot, &record) {
        Ok(repair) => {
            slot.clear();
            repair
        }
        Err(error) => not_made(Some(record), error),
    }
}

#[derive(Debug, Error)]
#[error("{} is in the way", .0.display())]
struct InTheWay(PathBuf);

/// The file that has to be moved first, if that's why a repair failed.
fn file_in_the_way(error: &io::Error) -> Option<&Path> {
    let InTheWay(file) = error.get_ref()?.downcast_ref()?;
    Some(file)
}

/// Names the place that a file couldn't be moved to, if that failed because it's taken.
fn name_if_taken(place: &Path, error: io::Error) -> io::Error {
    if error.kind() == ErrorKind::AlreadyExists {
        return io::Error::other(InTheWay(place.to_owned()));
    }
    error
}

/// A record doesn't say how its original was to give up its place, so any that's missing may be there.
fn in_trash(
    slot: &Slot,
    record: Option<&Record>,
    may_be_listed_twice: impl FnOnce() -> bool,
) -> InTrash {
    let is_whole_at =
        |path: &Path| record.is_some_and(|record| matches!(record.has_original_at(path), Ok(true)));
    if is_whole_at(&slot.original()) {
        return InTrash::Nothing;
    }
    if !record.is_some_and(|record| is_whole_at(&record.original)) {
        return InTrash::OnlyGoodCopy;
    }
    if may_be_listed_twice() {
        InTrash::SameFile
    } else {
        InTrash::Nothing
    }
}

/// Whether a power cut may leave the slot's disk listing one file in two places. This misses FAT and
/// exFAT on Linux, which need no placeholders.
fn may_list_twice(slot: &Slot) -> bool {
    slot.needs_placeholders().unwrap_or(true)
}

/// Finds a file that has two of the names it could be moved between. Disks such as FAT and exFAT
/// give a moved file its new name before they remove the old one, and both then lead to the same
/// contents. Gives whether that's certain, because some disks can't tell it from two files that are
/// the same.
fn listed_twice(slot: &Slot, record: &Record) -> io::Result<Option<([PathBuf; 2], bool)>> {
    let result = slot.result();
    let aside = aside(result);
    for (stamp, waiting, place) in [
        (record.original_stamp, &slot.original(), &record.original),
        (record.result_stamp, &result.to_owned(), &record.destination),
        (record.result_stamp, &aside, &record.destination),
        (record.result_stamp, &aside, &result.to_owned()),
    ] {
        if !is_at(stamp, waiting)? || !is_at(stamp, place)? {
            continue;
        }
        let is_certain = Identity::of(waiting)?.is_at(place)?;
        if !is_certain && are_separate(waiting, place) {
            continue;
        }
        return Ok(Some(([waiting.clone(), place.clone()], is_certain)));
    }
    Ok(None)
}

/// Whether two files with different numbers are known not to be one.
fn are_separate(one: &Path, other: &Path) -> bool {
    keeps_identities(one).unwrap_or(false)
        || matches!((checksum(one), checksum(other)), (Ok(one), Ok(other)) if one != other)
}

/// Makes sure that either the original or its result is in place. The slot can be cleared once
/// this succeeds.
fn put_right(slot: &Slot, record: &Record) -> io::Result<Option<Repair>> {
    remove_placeholder(&slot.original())?;
    remove_placeholder(slot.result())?;
    let aside = aside(slot.result());
    remove_placeholder(&aside)?;
    if !is_there(slot.result())? && record.has_result_at(&aside)? {
        rename_without_overwriting(&aside, slot.result())?;
    }
    let has_original = slot.has_original()?;
    let has_result = slot.has_result()?;
    slot.check_reachable()?;
    if !has_original && !has_result {
        if is_there(&aside)? {
            return Err(unfamiliar_contents());
        }
        // An earlier repair may have failed to flush what it moved there.
        if record.has_result_at(&record.destination)? {
            write_folder_above_to_disk(&record.destination)?;
            let may_share_trash = matches!(record.has_original_at(&record.original), Ok(true))
                && may_list_twice(slot);
            return Ok(may_share_trash.then(|| Repair::MayShareTrash {
                original: record.original.clone(),
            }));
        }
        if record.has_original_at(&record.original)? {
            write_folder_above_to_disk(&record.original)?;
            return Ok(None);
        }
        return Err(io::Error::other(
            "neither it nor its result is where it belongs, whole",
        ));
    }
    let places = [&record.original, &record.destination];
    if !places.iter().all(|place| slot.is_inside_root(place)) {
        return Err(io::Error::other(
            "the folder it was in is gone, or leads somewhere else now",
        ));
    }
    let needs_placeholders = slot.needs_placeholders()?;
    if needs_placeholders {
        for place in places {
            remove_placeholder(place)?;
        }
    }

    if has_original {
        return finish_or_put_back(slot, record).map(Some);
    }
    if is_at(record.original_stamp, &record.original)? {
        write_folder_above_to_disk(&record.original)?;
    }
    if record.has_original_at(&record.original)? {
        check_result_unedited(slot, record)?;
        let original = record.original.clone();
        return Ok(Some(if needs_placeholders {
            Repair::MayShareTrash { original }
        } else {
            Repair::ResultDiscarded { original }
        }));
    }
    // Another run made the same result since, so this one is spare.
    if record.has_result_at(&record.destination)? {
        write_folder_above_to_disk(&record.destination)?;
        check_result_unedited(slot, record)?;
        return Ok(Some(Repair::Cleared {
            work_folder: slot.root().join(WORK_FOLDER_NAME),
        }));
    }
    if is_there(&record.original)? {
        return Err(io::Error::other(
            "the file in its place now isn't the one that was converted, or is damaged",
        ));
    }
    if !record.has_result_at(slot.result())? {
        return Err(damaged_result());
    }
    let placement = Placement::recorded(record, slot, slot.result())?;
    placement
        .put()
        .map_err(|error| name_if_taken(&record.destination, error.into()))?;
    placement.settle(None)?;
    Ok(Some(Repair::ResultPutInPlace {
        original: record.original.clone(),
        result: record.destination.clone(),
    }))
}

/// Whether [`repair`] may have more to do than clear the slot. Fails if the repair would, as far as
/// that shows without changing anything. An empty file in either place counts as someone's, though it
/// only claims a name on a disk that needs those.
fn foresee(slot: &Slot, record: &Record) -> io::Result<bool> {
    let Record {
        destination,
        original,
        result_stamp,
        ..
    } = record;
    let can_go_to = |place: &Path| {
        let folder = place.parent();
        if folder.is_none_or(|folder| check_writable(folder).is_err()) {
            return Ok(false);
        }
        match is_there(place) {
            Ok(true) if !is_empty_file(place) => Err(io::Error::other(InTheWay(place.to_owned()))),
            is_taken => Ok(matches!(is_taken, Ok(false))),
        }
    };

    if listed_twice(slot, record)?.is_some() {
        return Err(unfamiliar_contents());
    }
    let waiting = slot.original();
    let aside = aside(slot.result());
    if [&waiting, slot.result(), &aside]
        .into_iter()
        .any(is_empty_file)
    {
        check_writable(slot.path())?;
    }
    let has_original = slot.has_original()? && !is_empty_file(&waiting);
    let has_aside = slot.has_aside()? && !is_empty_file(&aside);
    let has_result = slot.has_result()? && !is_empty_file(slot.result());
    let is_result_aside = !has_result && record.has_result_at(&aside)?;
    let result = if is_result_aside {
        &aside
    } else {
        slot.result()
    };
    if !has_original && !has_result && !is_result_aside {
        if !has_aside && record.has_result_at(destination)? {
            return Ok(matches!(record.has_original_at(original), Ok(true)));
        }
        if !has_aside && record.has_original_at(original)? {
            return Ok(false);
        }
        return Err(unfamiliar_contents());
    }
    check_writable(slot.path())?;
    if ![original, destination]
        .into_iter()
        .all(|place| slot.is_inside_root(place))
    {
        return Err(unfamiliar_contents());
    }

    let is_result_unedited = || Ok::<_, io::Error>(!has_result || is_unedited(record, result)?);
    let is_possible = if !has_original {
        if record.has_original_at(original)? || record.has_result_at(destination)? {
            is_result_unedited()?
        } else {
            !is_there(original)? && record.has_result_at(result)? && can_go_to(destination)?
        }
    } else if !record.has_original_at(&waiting)? {
        false
    } else if is_at(*result_stamp, destination)? {
        record.has_result_at(destination)? && !has_result && !has_aside
    } else {
        let has_whole_result = match record.has_result_at(result) {
            Err(error) if file_to_download(&error).is_some() => return Err(error),
            found => matches!(found, Ok(true)),
        };
        (has_whole_result && matches!(can_go_to(destination), Ok(true)))
            || (is_result_unedited()? && can_go_to(original)?)
    };
    if is_possible {
        Ok(true)
    } else {
        Err(unfamiliar_contents())
    }
}

/// Fails if another program has edited a result that's about to be deleted, which it can do through a
/// file that it opened while the result was in place.
fn check_result_unedited(slot: &Slot, record: &Record) -> io::Result<()> {
    if slot.has_result()? && !is_unedited(record, slot.result())? {
        return Err(io::Error::other("its result was edited"));
    }
    Ok(())
}

/// Goes by a result's size and date, which are too little to delete one that's only in the cloud.
fn is_unedited(record: &Record, result: &Path) -> io::Result<bool> {
    if !is_at(record.result_stamp, result)? {
        return Ok(false);
    }
    check_on_disk(result)?;
    Ok(true)
}

fn finish_or_put_back(slot: &Slot, record: &Record) -> io::Result<Repair> {
    let waiting = slot.original();
    let changed = || io::Error::other("the original is damaged, or has changed");
    if !record.has_original_at(&waiting)? {
        slot.check_reachable()?;
        return Err(changed());
    }
    let original = Opened::new(&waiting)?;
    let already_put = if is_at(record.result_stamp, &record.destination)? {
        let placement = Placement::recorded(record, slot, &record.destination)?;
        if !placement.is_put()? {
            return Err(damaged_result());
        }
        // Deleting one name of a file that a disk lists twice can damage the other.
        if slot.has_result()? || slot.has_aside()? {
            return Err(io::Error::other(
                "its result is in its place, but in the work folder too",
            ));
        }
        Some(placement)
    } else {
        None
    };
    let placed = put_result_in_place(slot, record, already_put, &original);
    let Err(not_placed) = placed else {
        delete_original(original, &waiting)?;
        return Ok(Repair::OriginalDeleted {
            original: record.original.clone(),
            result: record.destination.clone(),
        });
    };
    let put_back = rename_without_overwriting(&waiting, &record.original)
        .and_then(|()| write_folder_above_to_disk(&record.original));
    // The result may still take the place that its original couldn't, once it's been downloaded.
    if file_to_download(&not_placed).is_some() {
        return Err(not_placed);
    }
    if let Err(error) = put_back {
        // A result with its original's name may be what's there.
        if matches!(is_at(record.result_stamp, &record.original), Ok(true)) {
            return Err(not_placed);
        }
        check_result_unedited(slot, record)?;
        return Err(name_if_taken(&record.original, error));
    }
    if !record.has_original_at(&record.original)? {
        return Err(changed());
    }
    check_result_unedited(slot, record)?;
    Ok(Repair::OriginalPutBack {
        original: record.original.clone(),
    })
}

/// Puts a result in place while its original waits, or finishes doing so. If that fails, leaves the
/// place free for the original where it can.
fn put_result_in_place<'a>(
    slot: &'a Slot,
    record: &'a Record,
    already_put: Option<Placement<'a>>,
    original: &Opened,
) -> io::Result<()> {
    let waiting = slot.original();
    let placement = if let Some(placement) = already_put {
        placement
    } else {
        if !record.has_result_at(slot.result())? {
            return Err(damaged_result());
        }
        write_folder_to_disk(slot.path())?;
        let placement = Placement::recorded(record, slot, slot.result())?;
        placement.put()?;
        placement
    };
    #[cfg(target_os = "macos")]
    placement.write_acl(Acl::read(&open_on_disk(&waiting)?)?.as_ref())?;
    Ok(placement.settle(Some((original, &waiting, record.original_checksum)))?)
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::exec::Installed;
    use crate::scan::Stamp;

    /// Marks a file as only in the cloud, and makes any attempt to open it fail.
    fn evict(file: &Path) {
        fs::set_permissions(file, Permissions::from_mode(0o1000)).unwrap();
    }

    fn download(file: &Path) {
        fs::set_permissions(file, Permissions::from_mode(0o600)).unwrap();
    }

    fn names(folder: &Path) -> Vec<PathBuf> {
        let mut names = Vec::new();
        for entry in folder::list(folder).unwrap() {
            let path = entry.unwrap().path;
            if path.is_dir() {
                names.extend(self::names(&path));
            } else {
                names.push(path);
            }
        }
        names.sort();
        names
    }

    fn next_run(folder: &Path) -> Vec<Repair> {
        let mut repairs = Vec::new();
        repair_left_in(&Installed::default(), folder, &[folder], |repair| {
            repairs.push(repair);
        })
        .unwrap();
        repairs
    }

    const ASIDE: &str = ".converto/1-0/result.aside";
    const LOCK: &str = ".converto/lock";
    const ORIGINAL: &str = ".converto/1-0/original";
    const PHOTO: &str = "photo.jpg";
    const RECORD: &str = ".converto/1-0/record";
    const RESULT: &str = ".converto/1-0/result";
    const RESULT_IN_PLACE: &str = "photo.jxl";

    #[test]
    fn a_repair_waits_for_files_that_are_only_in_the_cloud_and_opens_none() {
        // Where a crash left the original and its result, which files are only in the cloud, and
        // what is left once they're here.
        for (original, result, in_cloud, repaired) in [
            (Some(PHOTO), RESULT, &[PHOTO][..], PHOTO),
            (Some(PHOTO), RESULT, &[RESULT], PHOTO),
            (Some(PHOTO), RESULT, &[RESULT, PHOTO], PHOTO),
            (Some(ORIGINAL), RESULT, &[ORIGINAL], RESULT_IN_PLACE),
            (Some(ORIGINAL), RESULT, &[LOCK], RESULT_IN_PLACE),
            (Some(ORIGINAL), RESULT, &[RECORD], RESULT_IN_PLACE),
            (
                Some(ORIGINAL),
                RESULT,
                &[RECORD, ORIGINAL, RESULT],
                RESULT_IN_PLACE,
            ),
            (
                Some(ORIGINAL),
                RESULT_IN_PLACE,
                &[ORIGINAL],
                RESULT_IN_PLACE,
            ),
            (
                Some(ORIGINAL),
                RESULT_IN_PLACE,
                &[RESULT_IN_PLACE],
                RESULT_IN_PLACE,
            ),
            (None, ASIDE, &[ASIDE], RESULT_IN_PLACE),
            (None, RESULT, &[RESULT], RESULT_IN_PLACE),
            (None, RESULT_IN_PLACE, &[RESULT_IN_PLACE], RESULT_IN_PLACE),
        ] {
            let case = format!("{original:?} {result} {in_cloud:?}");
            let folder = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(folder.path()).unwrap();
            leave(&root, "", original, result);
            if in_cloud == [LOCK] {
                fs::write(root.join(LOCK), "").unwrap();
            }
            let in_cloud: Vec<_> = in_cloud.iter().map(|name| root.join(name)).collect();
            for file in &in_cloud {
                evict(file);
            }
            let before = names(&root);

            let waiting = foresee_and_wait(&root, &case);
            assert_eq!(
                waiting.waits_for,
                WaitsFor::Download(in_cloud.clone()),
                "{case}"
            );
            assert_eq!(names(&root), before, "{case}");

            for file in &in_cloud {
                download(file);
            }
            let repairs = next_run(&root);
            assert!(repairs.iter().all(Repair::is_made), "{case}: {repairs:?}");
            assert_eq!(names(&root), [root.join(repaired)], "{case}");
        }
    }

    #[test]
    fn a_run_on_a_subfolder_waits_for_a_record_above_that_is_only_in_the_cloud() {
        let folder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(folder.path()).unwrap();
        let june = root.join("June");
        fs::create_dir(&june).unwrap();
        leave(&root, "June", None, RESULT);
        evict(&root.join(RECORD));

        let left = find_left_in(&june, &find_left_above(&june)).unwrap();

        let [LeftBehind::Waiting(waiting)] = &left[..] else {
            panic!("{left:?}");
        };
        assert!(waiting.may_need(&june.join(PHOTO)));
    }

    #[test]
    fn an_original_goes_back_if_it_can_while_its_result_waits_to_be_downloaded() {
        for (newer, left_while_waiting, repaired) in [
            (None, [RESULT, PHOTO], (PHOTO, "the original")),
            // The original can't go back, but its result can still take its own place.
            (
                Some("a newer photo"),
                [ORIGINAL, RESULT],
                (RESULT_IN_PLACE, "the result"),
            ),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(folder.path()).unwrap();
            let [result, photo] = [RESULT, PHOTO].map(|name| root.join(name));
            leave(&root, "", Some(ORIGINAL), RESULT);
            if let Some(newer) = newer {
                fs::write(&photo, newer).unwrap();
            }
            evict(&result);

            let waiting = foresee_and_wait(&root, "");
            assert_eq!(
                waiting.waits_for,
                WaitsFor::Download(vec![result.clone()]),
                "{newer:?}"
            );
            let left = names(&root);
            let is_left = |name| left.contains(&root.join(name));
            assert!(left_while_waiting.into_iter().all(is_left), "{left:?}");

            download(&result);
            let repairs = next_run(&root);
            assert!(repairs.iter().all(Repair::is_made), "{repairs:?}");
            let (name, contents) = repaired;
            assert_eq!(fs::read(root.join(name)).unwrap(), contents.as_bytes());
            if let Some(newer) = newer {
                assert_eq!(fs::read(&photo).unwrap(), newer.as_bytes());
            }
            assert!(!root.join(WORK_FOLDER_NAME).exists(), "{newer:?}");
        }
    }

    #[test]
    fn a_repair_never_follows_a_link_that_took_the_place_of_a_folder() {
        for original in [Some(ORIGINAL), None] {
            let folder = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(folder.path()).unwrap();
            let june = root.join("June");
            let library = root.join("Photos.photoslibrary");
            fs::create_dir(&june).unwrap();
            leave(&root, "June", original, RESULT);
            fs::rename(&june, &library).unwrap();
            symlink(&library, &june).unwrap();
            let before = names(&root);

            let foreseen = find_left_in(&root, &[&root]).unwrap();
            let repairs = next_run(&root);

            assert!(
                matches!(
                    foreseen[..],
                    [LeftBehind::Original {
                        can_be_repaired: false,
                        ..
                    }]
                ),
                "{foreseen:?}"
            );
            let [Repair::NotMade { kept, .. }] = &repairs[..] else {
                panic!("{repairs:?}");
            };
            let waiting = original.into_iter().chain([RESULT]);
            assert!(
                kept.iter()
                    .eq(&waiting.map(|name| root.join(name)).collect::<Vec<_>>())
            );
            assert_eq!(names(&root), before);
        }
    }

    /// Gives what a repair waits for, once a preview has said the same.
    fn foresee_and_wait(root: &Path, case: &str) -> WaitingRepair {
        let foreseen = find_left_in(root, &[root]).unwrap();
        let repairs = next_run(root);
        let [LeftBehind::Waiting(foreseen)] = &foreseen[..] else {
            panic!("{case}: {foreseen:?}");
        };
        let [Repair::Waiting(waiting)] = &repairs[..] else {
            panic!("{case}: {repairs:?}");
        };
        assert_eq!(foreseen, waiting, "{case}");
        waiting.clone()
    }

    /// Leaves an original and its result where a crash could have, with a record of both.
    fn leave(root: &Path, folder: &str, original: Option<&str>, result: &str) {
        let slot = root.join(WORK_FOLDER_NAME).join("1-0");
        fs::create_dir_all(&slot).unwrap();
        let slot = Slot::at(root, slot);
        let [photo, converted] = [PHOTO, RESULT_IN_PLACE].map(|name| root.join(folder).join(name));
        fs::write(&photo, "the original").unwrap();
        fs::write(&converted, "the result").unwrap();
        let stamp = |path: &Path| Stamp::of(&fs::metadata(path).unwrap()).unwrap();
        let record = Record {
            destination: converted.clone(),
            original: photo.clone(),
            original_checksum: checksum(&photo).unwrap(),
            original_stamp: stamp(&photo),
            result_checksum: checksum(&converted).unwrap(),
            result_stamp: stamp(&converted),
        };
        slot.write_record(&record).unwrap();
        fs::rename(converted, root.join(result)).unwrap();
        match original {
            Some(place) => fs::rename(photo, root.join(place)).unwrap(),
            None => fs::remove_file(photo).unwrap(),
        }
    }
}
