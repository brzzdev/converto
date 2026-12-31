use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind, Write as _};
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{AtFlags, CWD, StatxFlags, statx};
use rustix::process::getuid;

use super::{FindTrash, TRASH, Trash, USER_TRASH_PREFIX, find_around};
use crate::exec::Installed;
use crate::replace::{Opened, PRIVATE_FOLDER, check_writable, rename_without_overwriting};

const FILES: &str = "files";
const INFO: &str = "info";
const INFO_EXTENSION: &str = ".trashinfo";
const STICKY: u32 = 0o1000;

/// The Trash that Linux desktops share.
///
/// See <https://specifications.freedesktop.org/trash/latest/>.
pub struct SystemTrash {
    home_trash: Option<PathBuf>,
}

impl SystemTrash {
    /// Finds the user's Trash, given their home folder and `XDG_DATA_HOME`.
    #[must_use]
    pub fn new(_: Arc<Installed>, home: Option<&Path>, data_home: Option<OsString>) -> Self {
        let data_home = data_home
            .map(PathBuf::from)
            .filter(|folder| folder.is_absolute())
            .or_else(|| Some(home?.join(".local/share")));
        Self {
            home_trash: data_home.map(|folder| folder.join("Trash")),
        }
    }

    fn find(&self, folder: &Path) -> io::Result<DiskTrash> {
        let disk = Disk::of(folder)?;
        if let Some(home_trash) = &self.home_trash
            && disk.holds(home_trash)
        {
            return DiskTrash::at(home_trash.clone(), None, disk).ok_or_else(no_trash);
        }

        let mut top = folder;
        while let Some(parent) = top.parent() {
            let above = Disk::of(parent)?;
            if above == disk {
                top = parent;
                continue;
            }
            // Desktops look only where a disk is mounted, and not in a Btrfs subvolume within it.
            if above.mount.is_some() && above.mount == disk.mount {
                return Err(no_trash());
            }
            break;
        }
        let user = getuid().as_raw();
        let shared = top.join(TRASH);
        let is_shared = fs::symlink_metadata(&shared)
            .is_ok_and(|metadata| metadata.is_dir() && metadata.mode() & STICKY != 0);
        [
            is_shared.then(|| shared.join(user.to_string())),
            Some(top.join(format!("{USER_TRASH_PREFIX}{user}"))),
        ]
        .into_iter()
        .flatten()
        .find_map(|trash| DiskTrash::at(trash, Some(top.to_owned()), disk))
        .ok_or_else(no_trash)
    }
}

impl FindTrash for SystemTrash {
    fn around<'a>(&self, folder: &'a Path) -> Option<&'a Path> {
        let on_disk = self.find(folder).ok().map(|trash| trash.path);
        let own = self.home_trash.clone().into_iter().chain(on_disk);
        // Its files can be elsewhere on the disk, through a link.
        find_around(folder, own.flat_map(|trash| [trash.join(FILES), trash]))
    }

    fn could_be_available(&self, folder: &Path) -> bool {
        self.find(folder).is_ok()
    }
}

impl Trash for SystemTrash {
    fn around<'a>(&self, folder: &'a Path) -> Option<&'a Path> {
        FindTrash::around(self, folder)
    }

    fn is_available(&self, folder: &Path) -> bool {
        self.could_be_available(folder)
    }

    fn put(&self, original: &Opened) -> io::Result<PathBuf> {
        let folder = original.path().parent();
        self.find(folder.ok_or(ErrorKind::InvalidFilename)?)?
            .put(original)
    }

    fn put_back(&self, trashed: &Path, original: &Path) -> io::Result<()> {
        rename_without_overwriting(trashed, original)?;
        if let Some(info) = info_for(trashed) {
            let _ = fs::remove_file(info);
        }
        Ok(())
    }
}

struct DiskTrash {
    path: PathBuf,
    /// The top of the disk, which paths are recorded from in any Trash but the home one.
    top: Option<PathBuf>,
}

impl DiskTrash {
    /// Gives nothing if files can't be moved there.
    fn at(path: PathBuf, top: Option<PathBuf>, disk: Disk) -> Option<Self> {
        let is_usable = [&path, &path.join(FILES), &path.join(INFO)]
            .into_iter()
            .all(|folder| is_own_folder_or_missing(folder) && disk.holds(folder));
        let can_be_written_to = [FILES, INFO]
            .into_iter()
            .all(|name| check_writable(nearest_existing(&path.join(name))).is_ok());
        (is_usable && can_be_written_to).then_some(Self { path, top })
    }

    fn put(&self, original: &Opened) -> io::Result<PathBuf> {
        let file = original.path();
        for folder in [FILES, INFO] {
            DirBuilder::new()
                .mode(PRIVATE_FOLDER)
                .recursive(true)
                .create(self.path.join(folder))?;
        }
        let description = self.describe(file)?;
        let name = file.file_name().ok_or(ErrorKind::InvalidFilename)?;
        let mut number = 1;
        loop {
            let trashed = self.path.join(FILES).join(numbered(name, number));
            let info = info_for(&trashed).ok_or(ErrorKind::InvalidFilename)?;
            match put_as(original, &trashed, &info, &description) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => number += 1,
                other => return other.map(|()| trashed),
            }
        }
    }

    fn describe(&self, file: &Path) -> io::Result<String> {
        let path = match &self.top {
            Some(top) => file.strip_prefix(top).map_err(io::Error::other)?,
            None => file,
        };
        Ok(format!(
            "[Trash Info]\nPath={}\nDeletionDate={}\n",
            percent_encoded(path),
            local_time(SystemTime::now())?,
        ))
    }
}

/// Moves a file to a name in the Trash. Its description has to be there first.
fn put_as(original: &Opened, trashed: &Path, info: &Path, description: &str) -> io::Result<()> {
    let mut created = File::create_new(info)?;
    created
        .write_all(description.as_bytes())
        .and_then(|()| original.check_movable())
        .and_then(|()| rename_without_overwriting(original.path(), trashed))
        .inspect_err(|_| {
            let _ = fs::remove_file(info);
        })
}

fn info_for(trashed: &Path) -> Option<PathBuf> {
    let mut name = trashed.file_name()?.to_owned();
    name.push(INFO_EXTENSION);
    Some(trashed.parent()?.with_file_name(INFO).join(name))
}

/// Cuts a name short if that leaves no room for the extension of its description.
fn numbered(name: &OsStr, number: usize) -> OsString {
    const LONGEST: usize = 255 - INFO_EXTENSION.len();

    let name = Path::new(name);
    let mut end = OsString::new();
    if number > 1 {
        end.push(format!(" {number}"));
    }
    if let Some(extension) = name.extension() {
        end.push(".");
        end.push(extension);
    }
    let stem = name.file_stem().unwrap_or_default().as_bytes();
    let mut length = stem.len().min(LONGEST.saturating_sub(end.len()));
    let is_inside_character = |byte: u8| byte & 0xC0 == 0x80;
    while length > 0 && stem.get(length).copied().is_some_and(is_inside_character) {
        length -= 1;
    }
    let mut numbered = OsStr::from_bytes(&stem[..length]).to_owned();
    numbered.push(end);
    numbered
}

fn no_trash() -> io::Error {
    io::Error::new(ErrorKind::Unsupported, "this disk has no Trash")
}

/// Tells mounts apart, because a file can't be moved between two of them even on one device.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Disk {
    device: u64,
    mount: Option<u64>,
}

impl Disk {
    fn of(folder: &Path) -> io::Result<Self> {
        let mount = statx(CWD, folder, AtFlags::empty(), StatxFlags::MNT_ID)
            .ok()
            .filter(|found| found.stx_mask & StatxFlags::MNT_ID.bits() != 0)
            .map(|found| found.stx_mnt_id);
        Ok(Self {
            device: fs::metadata(folder)?.dev(),
            mount,
        })
    }

    /// Whether a path is on this disk, or would be once it's created.
    fn holds(self, path: &Path) -> bool {
        Self::of(nearest_existing(path)).is_ok_and(|disk| disk == self)
    }
}

fn nearest_existing(path: &Path) -> &Path {
    path.ancestors()
        .find(|ancestor| fs::symlink_metadata(ancestor).is_ok())
        .unwrap_or(path)
}

fn is_own_folder_or_missing(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(metadata) => metadata.is_dir() && metadata.uid() == getuid().as_raw(),
        Err(error) => error.kind() == ErrorKind::NotFound,
    }
}

fn percent_encoded(path: &Path) -> String {
    let mut encoded = String::new();
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            write!(encoded, "%{byte:02X}").expect("writing to a string can't fail");
        }
    }
    encoded
}

fn local_time(time: SystemTime) -> io::Result<String> {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs()
        .try_into()
        .map_err(io::Error::other)?;
    let mut parts = MaybeUninit::uninit();
    // SAFETY: both pointers are valid, and `parts` is filled in unless the result is null.
    let parts = unsafe {
        if libc::localtime_r(&raw const seconds, parts.as_mut_ptr()).is_null() {
            return Err(io::Error::last_os_error());
        }
        parts.assume_init()
    };
    Ok(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        parts.tm_year + 1900,
        parts.tm_mon + 1,
        parts.tm_mday,
        parts.tm_hour,
        parts.tm_min,
        parts.tm_sec,
    ))
}
