use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, Metadata};
use std::io::{self, ErrorKind, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::fs::{CWD, RenameFlags, renameat_with};
use thiserror::Error;

#[cfg(target_os = "macos")]
use super::acl::Acl;
use super::{
    Opened, PRIVATE_FOLDER, create_private_file, is_unsupported, remove_placeholder,
    write_folder_to_disk, write_to_disk,
};
use crate::folder;
use crate::known_folder::{KnownFolder, goes_through_link};
use crate::scan::{Stamp, is_only_in_cloud};

const ASIDE_NAME: &str = "result.aside";
const ORIGINAL_NAME: &str = "original";
/// For a tool that goes by the extension.
pub const PNG_NAME: &str = "result.png";
const RECORD_NAME: &str = "record";
pub const RESULT_NAME: &str = "result";
const TRIAL_NAME: &str = "trial";
const TRIED_NAME: &str = "tried";
const UNFINISHED_RECORD_NAME: &str = "record.new";

const RECORD_VERSION: &[u8] = b"1";
const RECORD_SEPARATOR: u8 = 0;

/// What disks round dates down to once they're unmounted, in nanoseconds: exFAT, then HFS+, then
/// FAT.
const DATE_STEPS: [i128; 3] = [10_000_000, 1_000_000_000, 2_000_000_000];

/// How often to read a file that changes meanwhile.
pub const READS: usize = 3;
const READ_SIZE: usize = 64 * 1024;

/// A folder in the work folder for one result, and for its original while the two change places.
#[derive(Debug)]
pub struct Slot {
    folder: KnownFolder,
    path: PathBuf,
    result: PathBuf,
    /// The folder that the work folder is in, which records give paths from.
    root: PathBuf,
}

impl Slot {
    /// Creates a slot with an empty file for its result, which only its owner can read.
    pub fn create(root: &Path, path: PathBuf, result_name: &str) -> io::Result<Self> {
        DirBuilder::new().mode(PRIVATE_FOLDER).create(&path)?;
        let slot = Self {
            result: path.join(result_name),
            ..Self::at(root, path)
        };
        slot.create_result().inspect_err(|_| slot.clear())?;
        Ok(slot)
    }

    fn create_result(&self) -> io::Result<()> {
        let created = create_private_file(&self.result)?;
        #[cfg(target_os = "macos")]
        Acl::clear(&created)?;
        drop(created);
        Ok(())
    }

    pub fn at(root: &Path, path: PathBuf) -> Self {
        Self {
            folder: KnownFolder::new(&path),
            result: path.join(RESULT_NAME),
            path,
            root: root.to_owned(),
        }
    }

    /// Fails if the slot can't be reached any more, though what's in it may still be on its disk.
    pub fn check_reachable(&self) -> io::Result<()> {
        self.folder.check()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The folder that its record gives paths from.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn record(&self) -> PathBuf {
        self.path.join(RECORD_NAME)
    }

    /// The files that a repair goes by, whether or not they're there.
    pub fn files(&self) -> [PathBuf; 4] {
        let result = self.result.clone();
        [self.record(), self.original(), aside(&result), result]
    }

    /// Where an original waits to be deleted.
    pub fn original(&self) -> PathBuf {
        self.path.join(ORIGINAL_NAME)
    }

    /// Gives nothing only if it's certain that no original is there.
    pub fn moved_original(&self) -> Option<PathBuf> {
        (!matches!(self.has_original(), Ok(false))).then(|| self.original())
    }

    /// Whether an original is there, even if the slot's path leads elsewhere by now.
    pub fn has_original(&self) -> io::Result<bool> {
        self.folder.has(ORIGINAL_NAME)
    }

    /// Whether a finished result is there, even if the slot's path leads elsewhere by now.
    pub fn has_result(&self) -> io::Result<bool> {
        self.folder.has(RESULT_NAME)
    }

    /// Whether a result that was being moved back is there, even if the slot's path leads elsewhere
    /// by now.
    pub fn has_aside(&self) -> io::Result<bool> {
        self.folder.has(ASIDE_NAME)
    }

    pub fn result(&self) -> &Path {
        &self.result
    }

    /// Whether the slot's disk needs an empty file to claim each name that a file is moved to.
    pub fn needs_placeholders(&self) -> io::Result<bool> {
        let trial = self.path.join(TRIAL_NAME);
        let moved = self.path.join(TRIED_NAME);
        // A link there would lead to another file.
        for path in [&trial, &moved] {
            let _ = fs::remove_file(path);
        }
        File::create_new(&trial)?;
        let tried = renameat_with(CWD, &trial, CWD, &moved, RenameFlags::NOREPLACE);
        for path in [trial, moved] {
            let _ = fs::remove_file(path);
        }
        Ok(tried.is_err_and(|error| is_unsupported(&error.into())))
    }

    /// Whether a recorded path still leads somewhere in the folder that it's recorded from. A link
    /// put there since may lead out of it, or to a folder in it that converto leaves alone.
    pub fn is_inside_root(&self, path: &Path) -> bool {
        path.parent()
            .filter(|folder| !goes_through_link(folder))
            .and_then(|folder| fs::canonicalize(folder).ok())
            .is_some_and(|folder| folder.starts_with(&self.root))
    }

    /// Records where the original and the finished result belong, and waits until the original and
    /// the record would survive a power cut. The result already has to.
    pub fn write_record(&self, record: &Record) -> io::Result<()> {
        let unfinished = self.path.join(UNFINISHED_RECORD_NAME);
        fs::write(&unfinished, record.encode(&self.root)?)?;
        write_to_disk(&unfinished)?;
        write_to_disk(&record.original)?;
        fs::rename(unfinished, self.path.join(RECORD_NAME))?;
        for folder in self.path.ancestors() {
            write_folder_to_disk(folder)?;
            if folder == self.root {
                break;
            }
        }
        Ok(())
    }

    /// Gives nothing if neither the original nor the result had moved yet.
    pub fn read_record(&self) -> io::Result<Option<Record>> {
        let unreadable = || io::Error::other("its record can't be read");
        let path = self.record();
        let opened = fs::symlink_metadata(&path).and_then(|metadata| {
            if metadata.is_file() {
                open_on_disk(&path)
            } else {
                Err(unreadable())
            }
        });
        let mut record = match opened {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if self.folder.has(RECORD_NAME)? {
                    return Err(error);
                }
                return Ok(None);
            }
            opened => opened?,
        };
        let mut bytes = Vec::new();
        record.read_to_end(&mut bytes)?;
        Record::decode(&bytes, &self.root)
            .map(Some)
            .ok_or_else(unreadable)
    }

    /// Deletes the slot and what converto put in it, other than an original. Anything else that's
    /// in the slot keeps it there.
    pub fn clear(&self) {
        if !self.folder.is_there() {
            return;
        }
        for name in [
            PNG_NAME,
            RESULT_NAME,
            TRIAL_NAME,
            TRIED_NAME,
            UNFINISHED_RECORD_NAME,
        ] {
            let _ = fs::remove_file(self.path.join(name));
        }
        for entry in folder::list(&self.path).into_iter().flatten().flatten() {
            if is_numbered_png(&entry.name) {
                let _ = fs::remove_file(entry.path);
            }
        }
        for path in [aside(&self.result), self.original()] {
            let _ = remove_placeholder(&path);
        }
        // Without its record, an original would never be put back.
        if matches!(self.has_original(), Ok(false)) {
            let _ = fs::remove_file(self.path.join(RECORD_NAME));
        }
        let _ = fs::remove_dir(&self.path);
    }
}

/// Whether `heif-dec` would give this name to one of several pictures.
fn is_numbered_png(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix("result-")?.strip_suffix(".png"))
        .is_some_and(|number| number.parse::<usize>().is_ok())
}

/// Where an original and its result belong, and what tells each apart from any other file.
#[derive(Debug)]
pub struct Record {
    pub destination: PathBuf,
    pub original: PathBuf,
    pub original_checksum: u64,
    pub original_stamp: Stamp,
    pub result_checksum: u64,
    pub result_stamp: Stamp,
}

impl Record {
    /// Whether a path has the original, whole.
    pub fn has_original_at(&self, path: &Path) -> io::Result<bool> {
        has_whole(self.original_stamp, self.original_checksum, path)
    }

    /// Whether a path has the result, whole.
    pub fn has_result_at(&self, path: &Path) -> io::Result<bool> {
        has_whole(self.result_stamp, self.result_checksum, path)
    }

    fn encode(&self, root: &Path) -> io::Result<Vec<u8>> {
        let relative = |path: &Path| {
            let path = path.strip_prefix(root).map_err(io::Error::other)?;
            Ok::<_, io::Error>(path.as_os_str().as_bytes().to_owned())
        };
        let fields = [
            RECORD_VERSION.to_owned(),
            relative(&self.original)?,
            self.original_stamp.size.to_string().into(),
            nanoseconds(self.original_stamp.modified).to_string().into(),
            self.original_checksum.to_string().into(),
            relative(&self.destination)?,
            self.result_stamp.size.to_string().into(),
            nanoseconds(self.result_stamp.modified).to_string().into(),
            self.result_checksum.to_string().into(),
        ];
        Ok(fields
            .into_iter()
            .flat_map(|field| field.into_iter().chain([RECORD_SEPARATOR]))
            .collect())
    }

    fn decode(bytes: &[u8], root: &Path) -> Option<Self> {
        let mut fields = bytes.split(|&byte| byte == RECORD_SEPARATOR);
        if fields.next()? != RECORD_VERSION {
            return None;
        }
        let mut file = || {
            let path = inside(root, fields.next()?)?;
            let size = str::from_utf8(fields.next()?).ok()?.parse().ok()?;
            let modified = str::from_utf8(fields.next()?).ok()?.parse().ok()?;
            let modified = time(modified)?;
            let checksum = str::from_utf8(fields.next()?).ok()?.parse().ok()?;
            Some((path, Stamp { modified, size }, checksum))
        };
        let (original, original_stamp, original_checksum) = file()?;
        let (destination, result_stamp, result_checksum) = file()?;
        let is_whole = fields.next()?.is_empty() && fields.next().is_none();
        is_whole.then_some(Self {
            destination,
            original,
            original_checksum,
            original_stamp,
            result_checksum,
            result_stamp,
        })
    }
}

/// Where a result goes while it's moved back into its slot. Only an empty file with this name is
/// ever deleted, because another program's could be moved there by mistake.
pub fn aside(result: &Path) -> PathBuf {
    result.with_file_name(ASIDE_NAME)
}

#[derive(Debug, Error)]
#[error("{} is only in the cloud, so it has to be downloaded first", .0.display())]
struct OnlyInCloud(PathBuf);

/// The file that has to be downloaded first, if that's why something failed.
pub fn file_to_download(error: &io::Error) -> Option<&Path> {
    let OnlyInCloud(file) = error.get_ref()?.downcast_ref()?;
    Some(file)
}

/// Fails if opening a file would download it.
pub fn check_on_disk(path: &Path) -> io::Result<()> {
    refuse_only_in_cloud(&fs::metadata(path)?, path)
}

fn refuse_only_in_cloud(metadata: &Metadata, path: &Path) -> io::Result<()> {
    if is_only_in_cloud(metadata) {
        return Err(io::Error::other(OnlyInCloud(path.to_owned())));
    }
    Ok(())
}

/// Opens a file to read, unless that would download it.
pub fn open_on_disk(path: &Path) -> io::Result<File> {
    check_on_disk(path)?;
    File::open(path)
}

/// A power cut can leave a file with the right size and date but without its contents.
fn has_whole(stamp: Stamp, expected: u64, path: &Path) -> io::Result<bool> {
    if !is_at(stamp, path)? {
        return Ok(false);
    }
    let opened = Opened::new(path)?;
    // Another program can replace it while it's read.
    Ok(opened.checksum()? == expected && opened.is_unchanged_at(path)? && is_at(stamp, path)?)
}

/// Finds the FNV-1a checksum of a file, which stays the same from one version of converto to the
/// next.
pub fn checksum(path: &Path) -> io::Result<u64> {
    Ok(Contents::read(&open_on_disk(path)?, path)?.checksum)
}

/// What a file had in it for as long as it took to read.
#[derive(Debug)]
pub struct Contents {
    pub checksum: u64,
    state: State,
}

impl Contents {
    /// Reads a file again if it changes meanwhile, which can be only in its attributes, such as when
    /// a program that syncs it adds one. Fails if it keeps changing, or if reading it would
    /// download it, whatever was true when it was opened.
    pub fn read(file: &File, path: &Path) -> io::Result<Self> {
        for _ in 0..READS {
            refuse_only_in_cloud(&file.metadata()?, path)?;
            let state = State::of(file)?;
            let checksum = checksum_once(file)?;
            if State::of(file)? == state {
                return Ok(Self { checksum, state });
            }
        }
        Err(kept_changing())
    }

    /// Whether nothing is known to have changed in a file since it was read.
    pub fn are_still_in(&self, file: &File) -> io::Result<bool> {
        Ok(State::of(file)? == self.state)
    }
}

pub fn kept_changing() -> io::Error {
    io::Error::other("another program kept changing it while it was checked")
}

/// What changes with any edit, even one that keeps the size and modification date. Some disks don't
/// keep the date of the last change of any kind, and then it always looks the same.
#[derive(Debug, Eq, PartialEq)]
pub struct State {
    changed: (i64, i64),
    modified: (i64, i64),
    size: u64,
}

impl State {
    pub fn of(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            size: metadata.size(),
        })
    }
}

fn checksum_once(file: &File) -> io::Result<u64> {
    const START: u64 = 0xCBF2_9CE4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01B3;

    let mut buffer = vec![0; READ_SIZE];
    let mut checksum = START;
    let mut position = 0;
    loop {
        match file.read_at(&mut buffer, position) {
            Ok(0) => return Ok(checksum),
            Ok(length) => {
                position += length as u64;
                for &byte in &buffer[..length] {
                    checksum = (checksum ^ u64::from(byte)).wrapping_mul(PRIME);
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Finds a recorded path, unless it leads out of the folder that it's recorded from.
fn inside(root: &Path, path: &[u8]) -> Option<PathBuf> {
    let path = PathBuf::from(OsString::from_vec(path.to_owned()));
    let is_inside = path
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    (is_inside && path.file_name().is_some()).then(|| root.join(path))
}

/// Counts from 1970, before which a date is negative.
fn nanoseconds(time: SystemTime) -> i128 {
    let signed = |duration: Duration| i128::try_from(duration.as_nanos()).unwrap_or(i128::MAX);
    match time.duration_since(UNIX_EPOCH) {
        Ok(since) => signed(since),
        Err(error) => -signed(error.duration()),
    }
}

fn time(nanoseconds: i128) -> Option<SystemTime> {
    const PER_SECOND: u128 = 1_000_000_000;
    let distance = nanoseconds.unsigned_abs();
    let distance = Duration::new(
        u64::try_from(distance / PER_SECOND).ok()?,
        u32::try_from(distance % PER_SECOND).ok()?,
    );
    if nanoseconds < 0 {
        UNIX_EPOCH.checked_sub(distance)
    } else {
        UNIX_EPOCH.checked_add(distance)
    }
}

/// Whether a path has the very file that a stamp was read from.
pub fn is_at(stamp: Stamp, path: &Path) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        found => found?,
    };
    let found = nanoseconds(metadata.modified()?);
    let recorded = nanoseconds(stamp.modified);
    let is_rounded_to = |step| found == recorded.div_euclid(step) * step;
    let is_same_date = found == recorded || DATE_STEPS.into_iter().any(is_rounded_to);
    Ok(metadata.is_file() && metadata.len() == stamp.size && is_same_date)
}

pub fn is_there(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_known_by_its_date_or_what_a_disk_rounds_that_down_to() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let second = Duration::from_secs(1);
        let recorded = UNIX_EPOCH + Duration::new(1_000_000_001, 987_654_321);
        let stamp = Stamp {
            modified: recorded,
            size: 0,
        };

        for (date, is_same) in [
            (recorded, true),
            (UNIX_EPOCH + Duration::new(1_000_000_001, 980_000_000), true),
            (UNIX_EPOCH + 1_000_000_001 * second, true),
            (UNIX_EPOCH + 1_000_000_000 * second, true),
            (recorded + second, false),
            (UNIX_EPOCH + 1_000_000_002 * second, false),
            (recorded - second, false),
        ] {
            file.as_file().set_modified(date).unwrap();
            assert_eq!(is_at(stamp, file.path()).unwrap(), is_same, "{date:?}");
        }
    }

    #[test]
    fn whatever_is_out_of_reach_in_a_slot_is_not_missing() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("1-0");
        let slot = Slot::create(folder.path(), path.clone(), RESULT_NAME).unwrap();
        assert!(slot.read_record().unwrap().is_none());
        for name in [ORIGINAL_NAME, RECORD_NAME] {
            fs::write(path.join(name), "whole").unwrap();
        }

        fs::rename(&path, folder.path().join("elsewhere")).unwrap();

        assert!(slot.read_record().is_err());
        assert!(slot.has_original().unwrap());
        assert!(slot.has_result().unwrap());
    }

    #[test]
    fn a_record_is_read_back_as_it_was_written_or_not_at_all() {
        let root = Path::new("/Holiday");
        let record = Record {
            destination: root.join("June/one\ntwo.jxl"),
            original: root.join("June/one\ntwo.jpg"),
            original_checksum: 67,
            original_stamp: Stamp {
                modified: UNIX_EPOCH - Duration::new(5, 7),
                size: 1234,
            },
            result_checksum: 89,
            result_stamp: Stamp {
                modified: UNIX_EPOCH + Duration::new(5, 7),
                size: 567,
            },
        };
        let written = record.encode(root).unwrap();

        let read = Record::decode(&written, root).unwrap();
        assert_eq!(read.destination, record.destination);
        assert_eq!(read.original, record.original);
        assert_eq!(read.original_checksum, record.original_checksum);
        assert_eq!(read.original_stamp, record.original_stamp);
        assert_eq!(read.result_checksum, record.result_checksum);
        assert_eq!(read.result_stamp, record.result_stamp);
        for length in 0..written.len() {
            assert!(Record::decode(&written[..length], root).is_none());
        }

        for outside in ["/etc/hosts", "../hosts", ""] {
            assert!(inside(root, outside.as_bytes()).is_none(), "{outside}");
        }
    }
}
