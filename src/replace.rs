#[cfg(target_os = "macos")]
mod acl;

use std::fs::{self, DirBuilder, File, FileTimes, Metadata, Permissions, TryLockError};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use rustix::fs::{Access, CWD, FileType, RenameFlags, access, renameat_with};
use rustix::io::Errno;
use thiserror::Error;

use crate::check::Checked;
use crate::folder;
use crate::known_folder::{Identity, KnownFolder, goes_through_link};
use crate::scan::{ScannedFile, Stamp, Unread, is_only_in_cloud};
#[cfg(target_os = "macos")]
use acl::Acl;

mod repair;
mod slot;
mod trash;

pub use repair::{
    InTrash, LeftBehind, Repair, WaitingRepair, WaitsFor, find_left_in, has_work_folder,
    repair_left_in,
};
pub use slot::checksum;
use slot::{
    Contents, READS, Record, Slot, State, check_on_disk, is_there, kept_changing, open_on_disk,
};
pub use trash::{FindTrash, SystemTrash, Trash};

/// Where macOS keeps the extended attributes of Finder's file on disks that have none, such as exFAT.
const FINDER_FILE_ATTRIBUTES_NAME: &str = "._.DS_Store";
const FINDER_FILE_NAME: &str = ".DS_Store";
const LOCK_ATTEMPTS: u32 = 100;
const LOCK_NAME: &str = "lock";
const LOCK_WAIT: Duration = Duration::from_millis(10);
const PRIVATE_FILE: u32 = 0o600;
const PRIVATE_FOLDER: u32 = 0o700;
const WORK_FOLDER_NAME: &str = ".converto";

#[derive(Debug, Error)]
pub enum WorkFolderError {
    #[error("another run is using {}, so wait for it to end", .0.display())]
    InUse(PathBuf),
    #[error("{} can't be written to, so its originals can't be replaced: {source}", path.display())]
    NotWritable { path: PathBuf, source: io::Error },
    #[error("{} couldn't be created: {source}", path.display())]
    ParentNotCreated { path: PathBuf, source: io::Error },
    #[error("{} couldn't be used as a work folder: {source}", path.display())]
    Unusable { path: PathBuf, source: io::Error },
}

/// Keeps other runs off a target, and off every folder above or below it, until it's dropped,
/// wherever each would put its work folder.
#[derive(Debug)]
pub struct Claim {
    /// Locked for as long as they're open: the target's folder alone, and those above it shared with
    /// runs on other folders in them. Leaves out any that can't be locked, where only the work
    /// folder's own lock is left.
    folders: Vec<File>,
}

impl Claim {
    /// Claims the folder that a target is, or is in. Goes no further up than its disk, because a run
    /// on a folder above that never enters it.
    pub fn take(target_folder: &Path) -> Result<Self, WorkFolderError> {
        let mut claim = Self {
            folders: Vec::new(),
        };
        let disk_of = |folder| fs::metadata(folder).map(|found| found.dev()).ok();
        let disk = disk_of(target_folder);
        for folder in target_folder.ancestors() {
            if disk_of(folder) != disk {
                break;
            }
            let Ok(opened) = File::open(folder) else {
                continue;
            };
            let hold = if folder == target_folder {
                Hold::Alone
            } else {
                Hold::Shared
            };
            match lock_unless_held(&opened, hold, || thread::sleep(LOCK_WAIT)) {
                Ok(()) => claim.folders.push(opened),
                Err(TryLockError::Error(_)) => {}
                Err(TryLockError::WouldBlock) => {
                    return Err(WorkFolderError::InUse(folder.to_owned()));
                }
            }
        }
        Ok(claim)
    }

    /// Refuses a folder that [`Self::take`] would, and claims it only for as long as that takes.
    pub fn check(target_folder: &Path) -> Result<(), WorkFolderError> {
        Self::take(target_folder).map(drop)
    }
}

impl Drop for Claim {
    /// A command that's just starting shares the locks, so closing the folders may not release them.
    fn drop(&mut self) {
        for folder in &self.folders {
            let _ = folder.unlock();
        }
    }
}

/// The hidden folder where results are built, which only one run can use at a time. Dropping it
/// removes it if nothing but Finder's own file is left in it, and its parent too if that was created
/// with it and is empty.
#[derive(Debug)]
pub struct WorkFolder {
    files_named: AtomicUsize,
    folder: KnownFolder,
    /// Locked for as long as it's open.
    lock: Option<File>,
    parent: PathBuf,
    parent_is_new: bool,
    path: PathBuf,
}

impl WorkFolder {
    /// Creates a work folder, and the folder it goes in if that isn't there, with the permissions
    /// of the folder the originals are in.
    pub fn open(parent: &Path, originals: &Path) -> Result<Self, WorkFolderError> {
        let parent_is_new = create_folder_like(originals, parent).map_err(|source| {
            WorkFolderError::ParentNotCreated {
                path: parent.to_owned(),
                source,
            }
        })?;
        let mut work_folder = Self::open_existing(parent).inspect_err(|_| {
            if parent_is_new {
                remove_if_empty(&parent.join(WORK_FOLDER_NAME));
                remove_if_empty(parent);
            }
        })?;
        work_folder.parent_is_new = parent_is_new;
        Ok(work_folder)
    }

    /// Refuses a place that [`Self::open`] would, as far as that shows without creating anything.
    pub fn check(parent: &Path) -> Result<(), WorkFolderError> {
        check_results_can_go_in(parent)?;
        if matches!(is_there(&parent.join(WORK_FOLDER_NAME)), Ok(false)) {
            return Ok(());
        }
        Self::check_existing(parent)
    }

    fn check_existing(parent: &Path) -> Result<(), WorkFolderError> {
        let path = parent.join(WORK_FOLDER_NAME);
        let unusable = |source| WorkFolderError::Unusable {
            path: path.clone(),
            source,
        };
        check_writable(parent)
            .and_then(|()| check_folder(&path))
            .map_err(unusable)?;
        let lock = match open_lock(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            opened => opened.map_err(unusable)?,
        };
        check_is_lock(&lock).map_err(unusable)?;
        if is_locked(&lock) {
            return Err(WorkFolderError::InUse(path));
        }
        Ok(())
    }

    /// Opens the work folder in a folder that's already there.
    fn open_existing(parent: &Path) -> Result<Self, WorkFolderError> {
        let path = parent.join(WORK_FOLDER_NAME);
        Ok(Self {
            files_named: AtomicUsize::new(0),
            lock: Some(lock(parent, &path)?),
            folder: KnownFolder::new(&path),
            parent: parent.to_owned(),
            parent_is_new: false,
            path,
        })
    }

    /// Creates an empty file for a result to be written to, which only its owner can read.
    pub fn create_unfinished(&self) -> io::Result<Unfinished> {
        self.create(slot::RESULT_NAME)
    }

    pub fn create_unfinished_png(&self) -> io::Result<Unfinished> {
        self.create(slot::PNG_NAME)
    }

    fn create(&self, name: &str) -> io::Result<Unfinished> {
        loop {
            self.folder.check()?;
            let number = self.files_named.fetch_add(1, Ordering::Relaxed);
            let path = self.path.join(format!("{}-{number}", process::id()));
            match Slot::create(&self.parent, path, name) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                other => {
                    return other.map(|slot| Unfinished {
                        is_needed: false,
                        slot,
                    });
                }
            }
        }
    }
}

impl Drop for WorkFolder {
    fn drop(&mut self) {
        if !self.folder.is_there() {
            // A command that's just starting shares the lock, so closing it may not release it.
            let _ = self.lock.as_ref().map(File::unlock);
            return;
        }
        let _ = fs::remove_file(self.path.join(LOCK_NAME));
        // NFS keeps a deleted file in its folder until it's closed.
        drop(self.lock.take());
        if has_only_finder_file(&self.path).unwrap_or(false) {
            for name in [FINDER_FILE_NAME, FINDER_FILE_ATTRIBUTES_NAME] {
                let _ = fs::remove_file(self.path.join(name));
            }
        }
        remove_if_empty(&self.path);
        if self.parent_is_new {
            remove_if_empty(&self.parent);
        }
    }
}

/// A file in the work folder, whose name is never used again. Dropping it deletes it, unless it
/// has been put in place or is still needed.
#[derive(Debug)]
pub struct Unfinished {
    /// Whether its original may be out of place.
    is_needed: bool,
    slot: Slot,
}

impl Unfinished {
    #[must_use]
    pub fn path(&self) -> &Path {
        self.slot.result()
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if !self.is_needed {
            self.slot.clear();
        }
    }
}

/// How an original gives up its place.
pub enum Removal<'a, T> {
    /// It waits in the work folder until its result is in place and on the disk, and is then
    /// deleted for good.
    Delete,
    Trash(&'a T),
}

impl<T: Trash> Removal<'_, T> {
    /// Moves an original out of its place, and gives where it went.
    fn take_out(&self, original: &Opened, slot: &Slot) -> io::Result<PathBuf> {
        match self {
            Self::Delete => {
                let waiting = slot.original();
                original.check_movable()?;
                rename_without_overwriting(original.path(), &waiting)?;
                Ok(waiting)
            }
            Self::Trash(trash) => trash.put(original),
        }
    }

    /// Checks that an original that was moved out is safe where it went.
    fn check_taken_out(&self, original: &Opened, moved: &Path) -> io::Result<()> {
        let is_unchanged = match self {
            Self::Delete => original.is_unchanged_at(moved),
            Self::Trash(_) => original.seems_unchanged_at(moved),
        };
        if !is_unchanged? {
            return Err(io::Error::other("the original changed at the last moment"));
        }
        match self {
            Self::Delete => write_folder_above_to_disk(moved),
            // macOS may not let converto open the Trash.
            Self::Trash(_) => Ok(()),
        }
    }

    fn put_back(&self, moved: &Path, original: &Path) -> io::Result<()> {
        match self {
            Self::Delete => rename_without_overwriting(moved, original),
            Self::Trash(trash) => trash.put_back(moved, original),
        }
    }
}

#[derive(Debug, Error)]
pub enum ReplaceError {
    /// At least one copy isn't in its place.
    #[error(transparent)]
    Displaced(Displaced),
    #[error("it couldn't be moved to the work folder: {0}")]
    NotSetAside(io::Error),
    #[error("it couldn't be moved to the Trash: {0}")]
    NotTrashed(io::Error),
    /// The original is in its place.
    #[error("the result couldn't be put in place: {0}")]
    ResultNotMoved(io::Error),
}

#[derive(Debug, Error)]
pub enum Displaced {
    /// The original, or a newer version of it, is in its place, but may be only partly written.
    #[error(
        "the result couldn't be put in place ({result_error}). The original is in its place, but \
         it changed after it was converted, so the result was kept. It is {}",
        result.display()
    )]
    Edited {
        result: PathBuf,
        result_error: io::Error,
    },
    #[error(
        "it couldn't be moved out of the way ({source}), and converto can't tell whether it's still \
         in its place.{} A file there may be a newer version of it. Its result is {}",
        original.as_ref().map_or_else(String::new, |original| {
            format!(" It may be {} now.", original.display())
        }),
        result.display()
    )]
    Missing {
        /// Where it may be instead, if there's a file there.
        original: Option<PathBuf>,
        result: PathBuf,
        source: io::Error,
    },
    #[error(
        "its result is in place, {}, but the original couldn't be deleted ({source}). The original \
         is now {}",
        result.display(), original.display()
    )]
    NotDeleted {
        original: PathBuf,
        result: PathBuf,
        source: io::Error,
    },
    #[error(
        "it couldn't be found again after it was moved to the Trash. A file at {} may be a newer \
         version of it, or another with the same name. Its result is {}",
        trashed.display(), result.display()
    )]
    NotFound { result: PathBuf, trashed: PathBuf },
    #[error(
        "the result couldn't be put in place ({result_error}), and then the original couldn't be \
         put back ({original_error}). The original is now {}, and the result is {}",
        original.display(), result.display()
    )]
    NotPutBack {
        original: PathBuf,
        original_error: io::Error,
        result: PathBuf,
        result_error: io::Error,
    },
    /// The original is in its place, but checking that it's whole would download it.
    #[error(
        "the result couldn't be put in place ({result_error}). The original is in its place, but \
         it's only in the cloud, where converto can't check it, so the result was kept. Download \
         {}, then run converto again. The result is {}",
        original.display(), result.display()
    )]
    OnlyInCloud {
        original: PathBuf,
        result: PathBuf,
        result_error: io::Error,
    },
    /// The original is in its place. Another program had opened the result while that was in place
    /// too, and saved to it since.
    #[error(
        "the result couldn't stay in place ({result_error}). The original is back in its place, but \
         the result was edited meanwhile, so it was kept. It is {}",
        result.display()
    )]
    ResultEdited {
        result: PathBuf,
        result_error: io::Error,
    },
    #[error(
        "its folder disappeared while it was being moved ({source}). It's either {}, or {}. Its \
         result is {}",
        original.display(),
        waiting.as_ref().map_or_else(
            || "in the Trash".to_owned(),
            |waiting| waiting.display().to_string(),
        ),
        result.display()
    )]
    OutOfReach {
        original: PathBuf,
        result: PathBuf,
        source: io::Error,
        /// Where it may be instead, if that isn't known only to the Trash.
        waiting: Option<PathBuf>,
    },
}

/// Moves an original out, then its result into its place. If the second step fails, the original
/// is put back.
///
/// Both places are recorded first, for a later run to repair whatever a crash leaves. From then on,
/// nothing deletes the result until it, or the very file it was made from, is known to be in place
/// and unchanged.
pub fn replace(
    removal: &Removal<'_, impl Trash>,
    checked: &Checked,
    mut file: Unfinished,
    opened: Opened,
    original_checksum: u64,
    destination: &Path,
) -> Result<(), ReplaceError> {
    let original = opened.path().to_owned();
    let original = original.as_path();
    let placement =
        Placement::prepare(checked, original, destination).map_err(ReplaceError::ResultNotMoved)?;
    file.slot
        .write_record(&placement.record(&opened, original_checksum))
        .map_err(ReplaceError::ResultNotMoved)?;

    let not_moved_out = |error| match removal {
        Removal::Delete => ReplaceError::NotSetAside(error),
        Removal::Trash(_) => ReplaceError::NotTrashed(error),
    };
    let folder = KnownFolder::new(original.parent().unwrap_or(original));
    folder
        .check()
        .and_then(|()| file.slot.check_reachable())
        .map_err(not_moved_out)?;
    file.is_needed = true;
    let moved = match removal.take_out(&opened, &file.slot) {
        Ok(moved) => moved,
        Err(result_error)
            if opened.is_known_at(original) && !opened.is_known_whole(original_checksum) =>
        {
            let result = file.path().to_owned();
            return Err(ReplaceError::Displaced(kept_beside(
                &opened,
                result,
                result_error,
            )));
        }
        Err(error) if opened.is_known_at(original) => {
            file.is_needed = false;
            return Err(not_moved_out(error));
        }
        Err(source) => {
            return Err(ReplaceError::Displaced(displaced_partway(
                removal, &file, original, &folder, source,
            )));
        }
    };

    let placed = removal
        .check_taken_out(&opened, &moved)
        .and_then(|()| file.slot.check_reachable())
        .map_err(|result_error| NotPlaced {
            result: file.path().to_owned(),
            result_error,
        })
        .and_then(|()| placement.put())
        .and_then(|()| placement.settle(Some((&opened, &moved, original_checksum))));
    match (placed, removal) {
        (Err(not_placed), _) => Err(put_back(
            removal,
            (&opened, original_checksum),
            &folder,
            moved,
            not_placed,
            &placement,
            &mut file,
        )),
        (Ok(()), Removal::Delete) => {
            delete_original(opened, &moved).map_err(|source| {
                ReplaceError::Displaced(Displaced::NotDeleted {
                    original: moved,
                    result: destination.to_owned(),
                    source,
                })
            })?;
            file.is_needed = false;
            Ok(())
        }
        (Ok(()), Removal::Trash(_)) => {
            file.is_needed = false;
            Ok(())
        }
    }
}

/// Says where an original may be if moving it out failed, but it can't be found in its place.
fn displaced_partway(
    removal: &Removal<'_, impl Trash>,
    file: &Unfinished,
    original: &Path,
    folder: &KnownFolder,
    source: io::Error,
) -> Displaced {
    let is_deleting = matches!(removal, Removal::Delete);
    let result = file.path().to_owned();
    if folder.is_there() {
        return Displaced::Missing {
            original: file.slot.moved_original().filter(|_| is_deleting),
            result,
            source,
        };
    }
    Displaced::OutOfReach {
        original: original.to_owned(),
        result,
        source,
        waiting: is_deleting.then(|| file.slot.original()),
    }
}

/// Gives an original its place again after its result couldn't take it, and says how that went.
fn put_back(
    removal: &Removal<'_, impl Trash>,
    (opened, original_checksum): (&Opened, u64),
    folder: &KnownFolder,
    moved: PathBuf,
    NotPlaced {
        result,
        result_error,
    }: NotPlaced,
    placement: &Placement,
    file: &mut Unfinished,
) -> ReplaceError {
    let original = opened.path();
    // Looked up before the folder is checked, because it can't be found once its disk is gone.
    let is_where_it_went = matches!(removal, Removal::Delete) || opened.is_known_at(&moved);
    if let Err(original_error) = folder.check() {
        return ReplaceError::Displaced(Displaced::NotPutBack {
            original: moved,
            original_error,
            result,
            result_error,
        });
    }
    // Another program can save a new version just before the move, or overwrite it in the Trash.
    // Only the first can happen in the work folder, and that version belongs in the place too.
    if !is_where_it_went {
        return ReplaceError::Displaced(Displaced::NotFound {
            result,
            trashed: moved,
        });
    }
    let was_put_back = removal.put_back(&moved, original);
    let flushed = write_folder_above_to_disk(original);
    if was_put_back.is_ok() && opened.is_known_whole(original_checksum) {
        let is_in_work_folder = result != placement.destination;
        let is_edited = !matches!(placement.opened.is_edited(), Ok(false));
        if is_in_work_folder && is_edited {
            return ReplaceError::Displaced(Displaced::ResultEdited {
                result,
                result_error,
            });
        }
        let is_on_disk = matches!(placement.opened.is_only_in_cloud(), Ok(false));
        file.is_needed = flushed.is_err() || (is_in_work_folder && !is_on_disk);
        return ReplaceError::ResultNotMoved(result_error);
    }
    if let Err(source) = folder.check() {
        return ReplaceError::Displaced(Displaced::OutOfReach {
            original: original.to_owned(),
            result,
            source,
            waiting: Some(moved),
        });
    }
    if let Err(original_error) = was_put_back {
        return ReplaceError::Displaced(Displaced::NotPutBack {
            original: moved,
            original_error,
            result,
            result_error,
        });
    }
    if matches!(removal, Removal::Trash(_)) && !opened.is_known_at(original) {
        return ReplaceError::Displaced(Displaced::NotFound {
            result,
            trashed: moved,
        });
    }
    ReplaceError::Displaced(kept_beside(opened, result, result_error))
}

/// Says why a result was kept beside an original that's in its place but not known to be whole.
fn kept_beside(original: &Opened, result: PathBuf, result_error: io::Error) -> Displaced {
    if matches!(original.is_only_in_cloud(), Ok(true)) {
        return Displaced::OnlyInCloud {
            original: original.path().to_owned(),
            result,
            result_error,
        };
    }
    Displaced::Edited {
        result,
        result_error,
    }
}

/// A file that's followed wherever it moves, because it's kept open.
#[derive(Debug)]
pub struct Opened {
    file: File,
    path: PathBuf,
    stamp: Stamp,
    state: State,
}

impl Opened {
    pub fn new(path: &Path) -> io::Result<Self> {
        let file = open_on_disk(path)?;
        Ok(Self {
            stamp: Stamp::of(&file.metadata()?)?,
            state: State::of(&file)?,
            file,
            path: path.to_owned(),
        })
    }

    /// Where it was when it was opened.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Its size and modification date when it was opened.
    #[must_use]
    pub fn stamp(&self) -> Stamp {
        self.stamp
    }

    /// Whether it's the very file that was found by a scan.
    pub fn is_still(&self, scanned: &ScannedFile) -> io::Result<bool> {
        scanned.is_still(&self.file.metadata()?)
    }

    /// As [`Self::is_unchanged`], and whether it has stayed in its place all along, which matters to
    /// what was read by name. Changing only its attributes looks the same as moving it away and back.
    pub fn is_untouched(&self) -> io::Result<bool> {
        Ok(self.is_unchanged()? && State::of(&self.file)? == self.state)
    }

    /// Whether no other program has edited, moved, replaced, or deleted it, or put a link in the
    /// place of a folder above it.
    pub fn is_unchanged(&self) -> io::Result<bool> {
        Ok(!goes_through_link(&self.path) && self.seems_unchanged_at(&self.path)?)
    }

    /// Finds the checksum of its contents, wherever it is now.
    pub fn checksum(&self) -> io::Result<u64> {
        Ok(self.read()?.checksum)
    }

    fn read(&self) -> io::Result<Contents> {
        Contents::read(&self.file, &self.path)
    }

    fn is_unchanged_at(&self, path: &Path) -> io::Result<bool> {
        Ok(self.is_at(path)? && !self.is_edited()?)
    }

    fn seems_unchanged_at(&self, path: &Path) -> io::Result<bool> {
        Ok(self.seems_at(path)? && !self.is_edited()?)
    }

    fn is_known_at(&self, path: &Path) -> bool {
        matches!(self.seems_at(path), Ok(true))
    }

    /// Whether it's in its place with the contents that a checksum was found for. A link that leads
    /// there doesn't make it any less whole.
    fn is_known_whole(&self, checksum: u64) -> bool {
        self.checksum().is_ok_and(|found| found == checksum)
            && matches!(self.seems_unchanged_at(&self.path), Ok(true))
    }

    /// Fails if it's no longer fit to be moved, whatever was true before it was converted.
    pub fn check_movable(&self) -> io::Result<()> {
        if !self.is_unchanged()? {
            return Err(io::Error::other("it changed just before"));
        }
        match Unread::check(&self.path)? {
            None => Ok(()),
            Some(Unread::OnlyInCloud) => Err(io::Error::other("it went to the cloud just before")),
            Some(Unread::SeveralHardLinks) => {
                Err(io::Error::other("it gained a hard link just before"))
            }
        }
    }

    fn is_at(&self, path: &Path) -> io::Result<bool> {
        let metadata = self.file.metadata()?;
        // Read again each time, because an empty file on exFAT is given another inode as it moves.
        Ok(metadata.nlink() > 0 && Identity::from(&metadata).is_at(path)?)
    }

    /// Whether it's at a path, or at least in the same folder if the path can't be looked up, as in
    /// a locked Trash. Another file may have the path then, so this is never enough to delete it.
    fn seems_at(&self, path: &Path) -> io::Result<bool> {
        self.is_at(path).or_else(
            |error| match (self.current_path()?.parent(), path.parent()) {
                (Some(current), Some(folder)) => {
                    Identity::from(&fs::metadata(current)?).is_at(&fs::canonicalize(folder)?)
                }
                _ => Err(error),
            },
        )
    }

    #[cfg(target_os = "linux")]
    fn current_path(&self) -> io::Result<PathBuf> {
        use std::os::fd::AsRawFd;

        fs::read_link(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
    }

    #[cfg(target_os = "macos")]
    fn current_path(&self) -> io::Result<PathBuf> {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let path = rustix::fs::getpath(&self.file)?;
        Ok(OsString::from_vec(path.into_bytes()).into())
    }

    fn is_only_in_cloud(&self) -> io::Result<bool> {
        Ok(is_only_in_cloud(&self.file.metadata()?))
    }

    fn is_edited(&self) -> io::Result<bool> {
        Ok(Stamp::of(&self.file.metadata()?)? != self.stamp)
    }
}

fn damaged_result() -> io::Error {
    io::Error::other("its result is damaged, or has changed")
}

/// Deletes an original that waited in the work folder, once its result has settled in its place.
fn delete_original(original: Opened, waiting: &Path) -> io::Result<()> {
    if !original.is_unchanged_at(waiting)? {
        return Err(io::Error::other("it has changed since it was converted"));
    }
    fs::remove_file(waiting)?;
    // NFS keeps a deleted file in its folder until it's closed.
    drop(original);
    // Its record goes next, which has to outlast it.
    let _ = write_folder_above_to_disk(waiting);
    Ok(())
}

/// Finds a taken name before the original is moved out. The original's own name is free by the time
/// its result needs it.
fn refuse_taken(destination: &Path, original: &Path) -> io::Result<()> {
    let taken = match fs::symlink_metadata(destination) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    let original = fs::symlink_metadata(original)?;
    if Identity::from(&taken) == Identity::from(&original) {
        return Ok(());
    }
    Err(ErrorKind::AlreadyExists.into())
}

/// Waits until a file's contents would survive a power cut.
pub fn write_to_disk(file: &Path) -> io::Result<()> {
    flush(&open_on_disk(file)?)
}

/// Waits until the names in a folder would survive a power cut.
fn write_folder_to_disk(folder: &Path) -> io::Result<()> {
    let folder = File::open(folder)?;
    match flush(&folder) {
        // Some disks, such as those on a network, can only be flushed whole.
        Err(error) if is_unsupported(&error) => flush_whole_disk(&folder),
        other => other,
    }
}

#[cfg(target_os = "linux")]
fn flush_whole_disk(folder: &File) -> io::Result<()> {
    Ok(rustix::fs::syncfs(folder)?)
}

#[cfg(target_os = "macos")]
fn flush_whole_disk(folder: &File) -> io::Result<()> {
    use std::ffi::c_int;
    use std::os::fd::AsRawFd;

    const FULLY: c_int = 0x01;
    const WAIT: c_int = 0x02;

    unsafe extern "C" {
        fn fsync_volume_np(file: c_int, flags: c_int) -> c_int;
    }

    // SAFETY: the folder stays open for as long as this takes.
    match unsafe { fsync_volume_np(folder.as_raw_fd(), FULLY | WAIT) } {
        0 => Ok(()),
        -1 => Err(io::Error::last_os_error()),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}

fn flush(file: &File) -> io::Result<()> {
    match file.sync_all() {
        // Not every disk supports the fuller flush that macOS uses here. After any other error, a
        // second flush would succeed without writing anything.
        Err(error) if is_unsupported(&error) => Ok(rustix::fs::fsync(file)?),
        other => other,
    }
}

fn write_folder_above_to_disk(path: &Path) -> io::Result<()> {
    write_folder_to_disk(path.parent().ok_or(ErrorKind::InvalidFilename)?)
}

/// Moves a result to its destination, creating the folders above it. Fails if anything is already
/// there.
pub fn put_in_place(
    checked: &Checked,
    file: &Unfinished,
    original: &Path,
    destination: &Path,
) -> io::Result<()> {
    let placement = Placement::prepare(checked, original, destination)?;
    file.slot.check_reachable()?;
    create_folders_above(original, destination)?;
    Ok(placement.put()?)
}

/// A result about to be moved, with all it still needs from its original, which may move first.
struct Placement<'a> {
    /// Written only after the move, because it can forbid moving or deleting.
    #[cfg(target_os = "macos")]
    acl: Option<Acl>,
    checksum: u64,
    destination: &'a Path,
    opened: Opened,
    result: &'a Path,
}

struct NotPlaced {
    /// Where the result is now, or was last.
    result: PathBuf,
    result_error: io::Error,
}

impl From<NotPlaced> for io::Error {
    fn from(not_placed: NotPlaced) -> Self {
        not_placed.result_error
    }
}

impl<'a> Placement<'a> {
    /// Fails if the destination is taken, unless that's by the original, or if the result isn't whole.
    fn prepare(checked: &'a Checked, original: &Path, destination: &'a Path) -> io::Result<Self> {
        refuse_taken(destination, original)?;
        let placement = Self {
            #[cfg(target_os = "macos")]
            acl: Acl::read(&open_on_disk(original)?)?,
            checksum: checked.result_checksum(),
            destination,
            opened: Opened::new(checked.result())?,
            result: checked.result(),
        };
        placement.check_result()?;
        Ok(placement)
    }

    fn check_result(&self) -> io::Result<()> {
        let is_whole = self.opened.checksum()? == self.checksum;
        if !self.opened.is_at(self.result)? {
            // Another program's file would be deleted with the work folder under this name.
            let aside = slot::aside(self.result);
            rename_without_overwriting(self.result, &aside)?;
            return Err(io::Error::other(format!(
                "another file took its name in the work folder. That file is {}",
                aside.display()
            )));
        }
        if !is_whole || self.opened.is_edited()? {
            return Err(damaged_result());
        }
        Ok(())
    }

    fn record(&self, original: &Opened, original_checksum: u64) -> Record {
        Record {
            destination: self.destination.to_owned(),
            original: original.path().to_owned(),
            original_checksum,
            original_stamp: original.stamp(),
            result_checksum: self.checksum,
            result_stamp: self.opened.stamp(),
        }
    }

    /// Finds the result that a crash left, in its place or waiting for it.
    fn recorded(record: &'a Record, slot: &'a Slot, now_at: &Path) -> io::Result<Self> {
        Ok(Self {
            #[cfg(target_os = "macos")]
            acl: None,
            checksum: record.result_checksum,
            destination: &record.destination,
            opened: Opened::new(now_at)?,
            result: slot.result(),
        })
    }

    /// Whether the file in the result's place is the result, and still as converto left it.
    fn is_put(&self) -> io::Result<bool> {
        Ok(self.opened.checksum()? == self.checksum
            && self.opened.is_unchanged_at(self.destination)?)
    }

    /// Moves the result. If a later step fails, the result is moved back.
    fn put(&self) -> Result<(), NotPlaced> {
        rename_without_overwriting(self.result, self.destination).map_err(|result_error| {
            NotPlaced {
                result: self.result.to_owned(),
                result_error,
            }
        })?;
        #[cfg(target_os = "macos")]
        self.write_acl(self.acl.as_ref())?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn write_acl(&self, acl: Option<&Acl>) -> Result<(), NotPlaced> {
        let Some(acl) = acl else {
            return Ok(());
        };
        acl.write(&self.opened.file)
            .map_err(|error| self.take_back(error, rename_without_overwriting))
    }

    /// Waits until the result, once moved, would survive a power cut. Then checks that it's still
    /// whole, and so is its original, given where that is now and its checksum. If not, moves the
    /// result back, so that its original can return.
    fn settle(&self, original: Option<(&Opened, &Path, u64)>) -> Result<(), NotPlaced> {
        flush(&self.opened.file)
            .and_then(|()| write_folder_above_to_disk(self.destination))
            .and_then(|()| self.check_both(original))
            .map_err(|error| self.take_back(error, rename_without_overwriting))
    }

    /// Checks one copy again if it may have changed while the other was read.
    fn check_both(&self, original: Option<(&Opened, &Path, u64)>) -> io::Result<()> {
        for _ in 0..READS {
            let result = self.opened.read()?;
            if result.checksum != self.checksum || !self.opened.is_unchanged_at(self.destination)? {
                return Err(damaged_result());
            }
            if let Some((opened, path, checksum)) = original {
                let contents = opened.read()?;
                if contents.checksum != checksum || !opened.seems_unchanged_at(path)? {
                    return Err(io::Error::other("the original changed at the last moment"));
                }
            }
            if result.are_still_in(&self.opened.file)?
                && self.opened.is_unchanged_at(self.destination)?
            {
                return Ok(());
            }
        }
        Err(kept_changing())
    }

    /// Moves the result back out, but never a file that another program has put in its place or
    /// edited there.
    fn take_back(
        &self,
        result_error: io::Error,
        rename: impl Fn(&Path, &Path) -> io::Result<()>,
    ) -> NotPlaced {
        let not_placed = |result: &Path, result_error| NotPlaced {
            result: result.to_owned(),
            result_error,
        };

        let aside = slot::aside(self.result);
        if !matches!(self.is_put(), Ok(true)) {
            let message = format!(
                "{result_error}, so whatever is at {} now was left there",
                self.destination.display()
            );
            return not_placed(self.destination, io::Error::other(message));
        }
        if rename(self.destination, &aside).is_err() {
            return not_placed(self.destination, result_error);
        }
        let is_known_at = |path| matches!(self.opened.is_at(path), Ok(true));
        if is_known_at(&aside) {
            let result = rename(&aside, self.result).map_or(&*aside, |()| self.result);
            return not_placed(result, result_error);
        }
        if rename(&aside, self.destination).is_ok() {
            return not_placed(self.destination, result_error);
        }
        let message = format!(
            "{result_error}, and a file that another program saved there is now {}",
            aside.display()
        );
        not_placed(self.destination, io::Error::other(message))
    }
}

/// Gives a file another name in the folder it's in, if it's still the one that was scanned. Fails if
/// anything already has that name, or if its disk couldn't tell.
pub fn rename(file: &ScannedFile, to: &Path) -> io::Result<()> {
    let opened = Opened::new(&file.path)?;
    if !opened.is_still(file)? {
        return Err(io::Error::other("it changed after it was read"));
    }
    opened.check_movable()?;
    rename_and_check(&file.path, to, rename_exclusively).map_err(|error| {
        if is_unsupported(&error) {
            ErrorKind::Unsupported.into()
        } else {
            error
        }
    })
}

fn rename_without_overwriting(from: &Path, to: &Path) -> io::Result<()> {
    match rename_and_check(from, to, rename_exclusively) {
        Err(error) if is_unsupported(&error) => {
            rename_over_placeholder(from, to, |from, to| fs::rename(from, to))
        }
        other => other,
    }
}

fn rename_exclusively(from: &Path, to: &Path) -> io::Result<()> {
    Ok(renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?)
}

/// Finds a file that was moved after all, because a network disk can report a failure when only its
/// answer was lost.
fn rename_and_check(
    from: &Path,
    to: &Path,
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let identity = Identity::from(&fs::symlink_metadata(from)?);
    rename(from, to).or_else(|error| match (identity.is_at(from), identity.is_at(to)) {
        (Ok(false), Ok(true)) => Ok(()),
        _ => Err(error),
    })
}

/// Copies the group, permissions, dates, and extended attributes, with the creation date on macOS.
pub fn copy_attributes(original: &Path, result: &Path) -> io::Result<()> {
    let original = open_on_disk(original)?;
    check_on_disk(result)?;
    let result = File::options().write(true).open(result)?;
    let metadata = original.metadata()?;

    copy_extended_attributes(&original, &result)?;
    set_group_and_mode(&result, metadata.gid(), metadata.mode())?;
    let times = FileTimes::new().set_modified(metadata.modified()?);
    #[cfg(target_os = "macos")]
    let times = std::os::macos::fs::FileTimesExt::set_created(times, metadata.created()?);
    result.set_times(times)
}

/// Refuses a target whose originals couldn't be moved out of it.
pub fn check_replaceable(folder: &Path) -> Result<(), WorkFolderError> {
    check_writable(folder).map_err(|source| WorkFolderError::NotWritable {
        path: folder.to_owned(),
        source,
    })
}

/// Refuses a place for results that couldn't be created or written to. Creates nothing.
pub fn check_results_can_go_in(results: &Path) -> Result<(), WorkFolderError> {
    if results.is_dir() {
        return check_writable(results).map_err(|source| WorkFolderError::Unusable {
            path: results.join(WORK_FOLDER_NAME),
            source,
        });
    }
    let parent = results.parent().unwrap_or(results);
    let is_taken = fs::symlink_metadata(results).is_ok();
    let checked = if is_taken {
        Err(ErrorKind::AlreadyExists.into())
    } else {
        check_writable(parent)
    };
    checked.map_err(|source| WorkFolderError::ParentNotCreated {
        path: results.to_owned(),
        source,
    })
}

fn check_writable(folder: &Path) -> io::Result<()> {
    Ok(access(folder, Access::WRITE_OK | Access::EXEC_OK)?)
}

/// Creates the folders above a result, each with the permissions of the one above its original.
fn create_folders_above(original: &Path, result: &Path) -> io::Result<()> {
    let (Some(originals), Some(results)) = (original.parent(), result.parent()) else {
        return Ok(());
    };
    if results.is_dir() {
        return Ok(());
    }
    create_folders_above(originals, results)?;
    create_folder_like(originals, results).map(|_| ())
}

/// Creates a folder that only its original's readers can read, and gives whether it wasn't there.
fn create_folder_like(original: &Path, folder: &Path) -> io::Result<bool> {
    if folder.is_dir() {
        return Ok(false);
    }
    let original = fs::metadata(original)?;
    match DirBuilder::new().mode(PRIVATE_FOLDER).create(folder) {
        // Another conversion or run got there first.
        Err(error) if error.kind() == ErrorKind::AlreadyExists && folder.is_dir() => {
            return Ok(false);
        }
        other => other?,
    }
    File::open(folder)
        .and_then(|created| {
            set_group_and_mode(&created, original.gid(), original.mode() | PRIVATE_FOLDER)
        })
        .inspect_err(|_| remove_if_empty(folder))?;
    Ok(true)
}

fn set_group_and_mode(result: &File, group: u32, mode: u32) -> io::Result<()> {
    let has_group = result.metadata()?.gid() == group || fchown(result, None, Some(group)).is_ok();
    let mode = if has_group {
        mode
    } else {
        mode_for_another_group(mode)
    };
    result.set_permissions(Permissions::from_mode(mode))
}

/// Lets a group that the original isn't in do no more than everyone can.
fn mode_for_another_group(mode: u32) -> u32 {
    const GROUP: u32 = 0o070;
    const SET_GROUP: u32 = 0o2000;

    let everyone_as_group = (mode & 0o007) << 3;
    mode & !(GROUP | SET_GROUP) | (mode & everyone_as_group)
}

fn lock(parent: &Path, work_folder: &Path) -> Result<File, WorkFolderError> {
    let in_use = || WorkFolderError::InUse(work_folder.to_owned());
    let unusable = |source| WorkFolderError::Unusable {
        path: work_folder.to_owned(),
        source,
    };

    check_writable(parent)
        .and_then(|()| create_folder(work_folder))
        .map_err(unusable)?;
    let path = work_folder.join(LOCK_NAME);
    let lock = match File::create_new(&path) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => open_lock(work_folder),
        created => created,
    };
    let lock = lock.map_err(|error| match error.kind() {
        // The run that was using the folder removed it as it ended.
        ErrorKind::NotFound => in_use(),
        _ => unusable(error),
    })?;
    let locked = check_is_lock(&lock).map_err(unusable)?;
    lock_unless_held(&lock, Hold::Alone, || thread::sleep(LOCK_WAIT)).map_err(
        |error| match error {
            TryLockError::Error(error) => {
                // This disk has no locks, so no other run can be using the folder.
                let _ = fs::remove_file(&path);
                remove_if_empty(work_folder);
                unusable(error)
            }
            TryLockError::WouldBlock => in_use(),
        },
    )?;

    // A run deletes the lock as it ends, and holding a deleted one keeps nobody out.
    match fs::metadata(&path) {
        Ok(current) if Identity::from(&current) == Identity::from(&locked) => {}
        _ => return Err(in_use()),
    }
    Ok(lock)
}

fn open_lock(work_folder: &Path) -> io::Result<File> {
    let path = work_folder.join(LOCK_NAME);
    check_on_disk(&path)?;
    // NFS shares a lock only through a file that's open for reading, and holds one alone only
    // through one that's open for writing.
    File::options().read(true).write(true).open(path)
}

fn check_is_lock(lock: &File) -> io::Result<Metadata> {
    let metadata = lock.metadata()?;
    if metadata.len() > 0 {
        let message = format!("its file “{LOCK_NAME}” isn't converto's");
        return Err(io::Error::other(message));
    }
    Ok(metadata)
}

#[derive(Clone, Copy)]
enum Hold {
    Alone,
    Shared,
}

/// Locks a file unless another run holds it. A preview holds a lock for only an instant, so any lock
/// is worth another look.
fn lock_unless_held(lock: &File, hold: Hold, mut wait: impl FnMut()) -> Result<(), TryLockError> {
    let mut was_held_alone = false;
    for _ in 0..LOCK_ATTEMPTS {
        let tried = match hold {
            Hold::Alone => lock.try_lock(),
            Hold::Shared => lock.try_lock_shared(),
        };
        let Err(TryLockError::WouldBlock) = tried else {
            return tried;
        };
        let is_held_alone = is_locked(lock);
        if is_held_alone && was_held_alone {
            return tried;
        }
        was_held_alone = is_held_alone;
        wait();
    }
    Err(TryLockError::WouldBlock)
}

/// Whether another run holds a lock alone, which this shares only for as long as it takes to find out.
fn is_locked(lock: &File) -> bool {
    match lock.try_lock_shared() {
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
        Ok(()) => {
            // Closing it isn't enough if a command that's just starting shares it.
            let _ = lock.unlock();
            false
        }
    }
}

fn remove_if_empty(folder: &Path) {
    let _ = fs::remove_dir(folder);
}

fn has_only_finder_file(folder: &Path) -> io::Result<bool> {
    let mut has_finder_file = false;
    for entry in folder::list(folder)? {
        let entry = entry?;
        let is_finder_file = entry.name == FINDER_FILE_NAME;
        let is_expected = is_finder_file || entry.name == FINDER_FILE_ATTRIBUTES_NAME;
        if !is_expected || entry.file_type()? != FileType::RegularFile {
            return Ok(false);
        }
        has_finder_file |= is_finder_file;
    }
    Ok(has_finder_file)
}

fn create_folder(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(PRIVATE_FOLDER).create(path) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => check_folder(path),
        other => other,
    }
}

/// Refuses anything but a folder that can be written to.
fn check_folder(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(Errno::EXIST.into());
    }
    check_writable(path)
}

fn create_private_file(path: &Path) -> io::Result<File> {
    File::options()
        .create_new(true)
        .mode(PRIVATE_FILE)
        .write(true)
        .open(path)
}

fn is_unsupported(error: &io::Error) -> bool {
    [
        Errno::INVAL,
        Errno::NOSYS,
        Errno::NOTSUP,
        Errno::NOTTY,
        Errno::OPNOTSUPP,
    ]
    .map(Some)
    .contains(&Errno::from_io_error(error))
}

/// For disks that can't refuse to overwrite, such as exFAT: creating a file can, and claims the
/// name. Another program can still replace the empty file just before the move, and lose its own.
/// Copying into it instead would avoid that, but a crash would leave a partial result in place.
fn rename_over_placeholder(
    from: &Path,
    to: &Path,
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    File::create_new(to)?;
    rename_and_check(from, to, rename).inspect_err(|error| {
        // After any other error, the file that was moved could be the one that's there.
        let was_refused = matches!(
            error.kind(),
            ErrorKind::CrossesDevices
                | ErrorKind::PermissionDenied
                | ErrorKind::ReadOnlyFilesystem
                | ErrorKind::StorageFull
        );
        if was_refused {
            let _ = remove_placeholder(to);
        }
    })
}

/// Deletes the empty file that claimed a name, but nothing that has taken its place since.
fn remove_placeholder(path: &Path) -> io::Result<()> {
    if is_empty_file(path) {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn is_empty_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() == 0)
}

#[cfg(target_os = "linux")]
fn copy_extended_attributes(original: &File, result: &File) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use xattr::FileExt;

    const ACL: &str = "system.posix_acl_access";

    let names: Vec<_> = match original.list_xattr() {
        Err(error) if error.kind() == ErrorKind::Unsupported => return Ok(()),
        other => other?.collect(),
    };
    // A folder can give new files an ACL that the original doesn't have.
    if !names.iter().any(|name| name == ACL) && result.list_xattr()?.any(|name| name == ACL) {
        result.remove_xattr(ACL)?;
    }
    for name in names {
        // The system labels files by where they are, and refuses most changes to a label.
        if name.as_bytes().starts_with(b"security.") {
            continue;
        }
        let value = original.get_xattr(&name)?;
        // Setting some system attributes is refused even when nothing would change.
        if result.get_xattr(&name)? == value {
            continue;
        }
        if let Some(value) = value {
            result.set_xattr(&name, &value)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn copy_extended_attributes(original: &File, result: &File) -> io::Result<()> {
    use rustix::fs::{CopyfileFlags, copyfile_state_alloc, copyfile_state_free, fcopyfile};

    let state = copyfile_state_alloc()?;
    // SAFETY: `state` was allocated above, and is freed once, after its only use.
    let (copied, freed) = unsafe {
        (
            fcopyfile(original, result, state, CopyfileFlags::XATTR),
            copyfile_state_free(state),
        )
    };
    copied.and(freed).map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::{Candidate, Efficiency, Facts, Likeness};
    use crate::scan::Dimensions;

    /// Has each original go to the cloud just as it would be moved.
    struct EvictsOriginal;

    impl Trash for EvictsOriginal {
        fn is_available(&self, _: &Path) -> bool {
            true
        }

        fn put(&self, original: &Opened) -> io::Result<PathBuf> {
            evict(original.path())?;
            original.check_movable()?;
            unreachable!("a file that's only in the cloud isn't movable");
        }
    }

    /// Has a result go to the cloud, and its name taken, once its original has moved.
    struct EvictsResult {
        destination: PathBuf,
        result: PathBuf,
        trashed: PathBuf,
    }

    impl Trash for EvictsResult {
        fn is_available(&self, _: &Path) -> bool {
            true
        }

        fn put(&self, original: &Opened) -> io::Result<PathBuf> {
            fs::rename(original.path(), &self.trashed)?;
            evict(&self.result)?;
            fs::write(&self.destination, "someone else's")?;
            Ok(self.trashed.clone())
        }
    }

    fn evict(path: &Path) -> io::Result<()> {
        fs::set_permissions(path, Permissions::from_mode(0o1000))
    }

    /// Replaces a photo with `photo.jxl` beside it, given what makes a Trash for the result's path.
    fn replace_photo<T: Trash>(
        photo: &Path,
        trash: impl FnOnce(&Path) -> T,
    ) -> Result<(), ReplaceError> {
        let root = photo.parent().unwrap();
        fs::write(photo, "the original").unwrap();
        let opened = Opened::new(photo).unwrap();
        let original_checksum = opened.checksum().unwrap();
        let work_folder = WorkFolder::open(root, root).unwrap();
        let unfinished = work_folder.create_unfinished().unwrap();
        fs::write(unfinished.path(), "the result").unwrap();
        let size = Dimensions {
            height: 1,
            width: 1,
        };
        let facts = Facts {
            animations: None,
            attributes_copied: Ok(()),
            colours: Likeness::Same,
            encoding_failure: None,
            has_added_xmp: true,
            original_dimensions: size,
            original_is_complete: true,
            original_is_unchanged: true,
            orientation: Likeness::Same,
            pixels: Likeness::Same,
            restored_jpeg: Likeness::Same,
            result_checksum: checksum(unfinished.path()).unwrap(),
            result_dimensions: Ok(Some(size)),
        };
        let candidate = Candidate::new(unfinished.path(), 10, 100, Efficiency::Ordinary);
        let trash = trash(unfinished.path());

        replace(
            &Removal::Trash(&trash),
            &candidate.unwrap().check(facts).unwrap(),
            unfinished,
            opened,
            original_checksum,
            &photo.with_extension("jxl"),
        )
    }

    #[test]
    fn a_result_is_kept_if_its_original_goes_to_the_cloud_at_the_last_moment() {
        let folder = tempfile::tempdir().unwrap();
        let photo = fs::canonicalize(folder.path()).unwrap().join("photo.jpg");

        let replaced = replace_photo(&photo, |_| EvictsOriginal);

        let Err(ReplaceError::Displaced(Displaced::OnlyInCloud {
            original, result, ..
        })) = replaced
        else {
            panic!("{replaced:?}");
        };
        assert_eq!(original, photo);
        assert_eq!(fs::read(result).unwrap(), b"the result");
    }

    #[test]
    fn a_result_that_goes_to_the_cloud_before_it_is_put_in_place_is_kept_with_its_record() {
        let folder = tempfile::tempdir().unwrap();
        let photo = fs::canonicalize(folder.path()).unwrap().join("photo.jpg");
        let mut waiting = PathBuf::new();

        let replaced = replace_photo(&photo, |result| {
            result.clone_into(&mut waiting);
            EvictsResult {
                destination: photo.with_extension("jxl"),
                result: result.to_owned(),
                trashed: folder.path().join("trashed.jpg"),
            }
        });

        assert!(
            matches!(replaced, Err(ReplaceError::ResultNotMoved(_))),
            "{replaced:?}"
        );
        assert_eq!(fs::read(&photo).unwrap(), b"the original");
        assert!(waiting.exists());
        assert!(waiting.with_file_name("record").exists());
    }

    #[test]
    fn a_file_is_kept_if_the_disk_reports_a_failure_after_moving_it() {
        let folder = tempfile::tempdir().unwrap();
        let from = folder.path().join("from");
        let to = folder.path().join("to");
        fs::write(&from, "the only copy").unwrap();

        // What a network disk gives if its first answer was lost, as the BUGS in rename(2) say.
        let moved = rename_over_placeholder(&from, &to, |from, to| {
            fs::rename(from, to)?;
            fs::rename(from, to)
        });

        assert!(moved.is_ok(), "{moved:?}");
        assert_eq!(fs::read(to).unwrap(), b"the only copy");
    }

    #[test]
    fn a_run_waits_for_a_preview_to_let_go_of_a_lock_but_not_for_another_run() {
        let folder = tempfile::tempdir().unwrap();
        let open = || File::open(folder.path()).unwrap();
        let preview = open();
        preview.lock_shared().unwrap();

        let run = open();
        lock_unless_held(&run, Hold::Alone, || preview.unlock().unwrap()).unwrap();

        for hold in [Hold::Alone, Hold::Shared] {
            let mut waits = 0;
            let refused = lock_unless_held(&open(), hold, || waits += 1);
            assert!(matches!(refused, Err(TryLockError::WouldBlock)));
            assert_eq!(waits, 1);
        }
    }

    #[test]
    fn a_refused_move_leaves_nothing_at_its_destination() {
        let folder = tempfile::tempdir().unwrap();
        let from = folder.path().join("from");
        let to = folder.path().join("to");
        fs::write(&from, "the only copy").unwrap();

        let refused = rename_over_placeholder(&from, &to, |_, _| Err(Errno::XDEV.into()));

        assert!(refused.is_err());
        assert!(from.exists());
        assert!(!to.exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_saved_over_a_result_is_never_taken_back_in_its_place() {
        let folder = tempfile::tempdir().unwrap();
        let result = folder.path().join("1-0");
        let destination = folder.path().join("photo.jxl");
        let saved = folder.path().join("saved");

        for is_just_before_the_move in [false, true] {
            fs::write(&result, "a result").unwrap();
            fs::write(&saved, "someone else's").unwrap();
            let placement = Placement {
                acl: None,
                checksum: checksum(&result).unwrap(),
                destination: &destination,
                opened: Opened::new(&result).unwrap(),
                result: &result,
            };
            fs::rename(&result, &destination).unwrap();
            let save = || {
                if saved.exists() {
                    fs::rename(&saved, &destination).unwrap();
                }
            };
            if !is_just_before_the_move {
                save();
            }

            placement.take_back(ErrorKind::PermissionDenied.into(), |from, to| {
                save();
                rename_without_overwriting(from, to)
            });

            assert_eq!(fs::read(&destination).unwrap(), b"someone else's");
            assert_eq!(folder::list(folder.path()).unwrap().count(), 1);
            fs::remove_file(&destination).unwrap();
        }
    }

    #[test]
    fn an_original_edited_or_replaced_while_it_waits_is_never_deleted() {
        let folder = tempfile::tempdir().unwrap();
        let waiting = folder.path().join("original");
        let edit = || fs::write(&waiting, "an edit").unwrap();
        let replace = || {
            fs::rename(&waiting, folder.path().join("backup")).unwrap();
            fs::write(&waiting, "the original").unwrap();
        };

        for meanwhile in [&edit as &dyn Fn(), &replace] {
            fs::write(&waiting, "the original").unwrap();
            let opened = Opened::new(&waiting).unwrap();
            meanwhile();

            assert!(delete_original(opened, &waiting).is_err());
            assert!(waiting.exists());
        }
    }

    #[test]
    fn another_group_can_do_no_more_than_everyone() {
        for (original, result) in [
            (0o640, 0o600),
            (0o644, 0o644),
            (0o775, 0o755),
            (0o2770, 0o700),
        ] {
            assert_eq!(mode_for_another_group(original), result, "{original:o}");
        }
    }
}
