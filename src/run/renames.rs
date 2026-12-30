use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, ErrorKind};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use thiserror::Error;
use unicode_normalization::UnicodeNormalization;

use super::Event;
use super::live_photos::{comparable, without_suffix};
use crate::convert::{Failure, Outcome};
use crate::exec::{Exec, Interruption, Watched};
use crate::offer::Renamable;
use crate::plan::{Plan, SkipReason, Taken};
use crate::replace::rename;
use crate::scan::{Contents, Format, Location, ScannedFile};

/// How much of a photo's name is in that of its details from Google Takeout, before `.json`.
const TAKEOUT_NAME_LENGTH: usize = 46;

/// Why a file with the wrong extension keeps its name.
#[derive(Debug, Error)]
pub enum NameKept {
    #[error("a repair may still need it")]
    AwaitsRepair,
    #[error("another file has the same name, and may belong with it")]
    HasCompanion,
    #[error(
        "converto didn't confirm that it has a picture, and sound alone has a different extension"
    )]
    NoPictureSeen,
    #[error("the run stopped first")]
    NotReached,
    #[error("renaming it failed: {0}")]
    NotRenamed(io::Error),
    #[error("converto isn't sure what its extension should be")]
    NotSure,
    #[error("another file has the right name, or may need it")]
    Taken,
    #[error("its disk can't rename it without the risk of replacing another file")]
    Unsafe,
}

impl From<io::Error> for NameKept {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            ErrorKind::AlreadyExists => Self::Taken,
            ErrorKind::Unsupported => Self::Unsafe,
            _ => Self::NotRenamed(error),
        }
    }
}

/// The files with the wrong extension that haven't been converted. They're renamed only after every
/// conversion, so that none takes a name that a result was going to have.
#[derive(Default)]
pub struct Renames(Mutex<Followed>);

#[derive(Default)]
struct Followed {
    awaiting_repair: Vec<PathBuf>,
    candidates: BTreeMap<PathBuf, Candidate>,
}

struct Candidate {
    /// Whether what became of it lets it be renamed. Nothing until it has ended.
    allowed: Option<Result<(), NameKept>>,
    file: ScannedFile,
}

impl Renames {
    pub fn follow(&self, event: &Event) {
        let mut followed = self.followed();
        if let Event::Ended {
            outcome: Outcome::Failed(Failure::NotReplaced(_)),
            path,
        } = event
        {
            followed.awaiting_repair.push(path.clone());
        }
        match event {
            Event::Ended { outcome, path } if outcome.reports_misnamed() => {
                if let Some(candidate) = followed.candidates.get_mut(path) {
                    candidate.allowed = Some(check_outcome(&candidate.file, outcome));
                }
            }
            Event::Ended { path, .. } => drop(followed.candidates.remove(path)),
            Event::Misnamed(file) => {
                let candidate = Candidate {
                    allowed: None,
                    file: file.clone(),
                };
                followed.candidates.insert(file.path.clone(), candidate);
            }
            _ => {}
        }
    }

    pub fn is_empty(&self) -> bool {
        self.followed().candidates.is_empty()
    }

    /// Renames every file that can be, unless the run is interrupted, which losing their folder does
    /// too.
    pub fn make(
        &self,
        exec: &impl Exec,
        location: &Location,
        mut taken: Taken,
        send: impl Fn(Event),
    ) {
        let followed = mem::take(&mut *self.followed());
        for file in &followed.awaiting_repair {
            taken.reserve(file);
        }
        for (path, Candidate { allowed, file }) in followed.candidates {
            let Some(allowed) = allowed else {
                continue;
            };
            let renamed = corrected_path(&file).and_then(|name| {
                allowed?;
                if exec.interruption().is_some() {
                    return Err(NameKept::NotReached);
                }
                // Its folder is listed again each time, since a companion can arrive meanwhile.
                let renamed = Neighbours::default()
                    .check(&file, &name, &taken)
                    .and_then(|()| Ok(rename(&file, &name)?));
                if renamed.is_err() && !location.folder.is_there() {
                    exec.interrupt(Interruption::Lost(Watched::Target));
                    return Err(NameKept::NotReached);
                }
                renamed.map(|()| name)
            });
            send(Event::Renamed { path, renamed });
        }
    }

    fn followed(&self) -> MutexGuard<'_, Followed> {
        self.0.lock().expect("changing collections doesn't panic")
    }
}

/// Finds the name that each file with the wrong extension would get if it isn't converted, or why it
/// would keep its own.
pub fn preview_renames(
    plan: &Plan,
    misnamed: &[ScannedFile],
) -> impl Iterator<Item = (PathBuf, Result<PathBuf, NameKept>)> {
    let skipped: HashMap<_, _> = plan
        .skipped
        .iter()
        .map(|(path, reason)| (path, *reason))
        .collect();
    let tried = tried(plan);
    let mut neighbours = Neighbours::default();
    misnamed.iter().filter_map(move |file| {
        let allowed = match skipped.get(&file.path) {
            Some(reason) if !reason.reports_misnamed() => return None,
            Some(&reason) => check_skipped(file, reason),
            None if tried.contains(&file.path) => Ok(()),
            None => return None,
        };
        let name = corrected_path(file).and_then(|name| {
            allowed?;
            neighbours.check(file, &name, &plan.taken)?;
            Ok(name)
        });
        Some((file.path.clone(), name))
    })
}

pub fn renamable(plan: &Plan, misnamed: &[ScannedFile]) -> Renamable {
    let tried = tried(plan);
    let renames = preview_renames(plan, misnamed).filter(|(_, name)| name.is_ok());
    renames.fold(Renamable::default(), |found, (path, _)| Renamable {
        files: found.files + 1,
        may_be_converted: found.may_be_converted || tried.contains(&path),
    })
}

fn tried(plan: &Plan) -> HashSet<&PathBuf> {
    let images = plan.conversions.iter().map(|image| &image.original.path);
    let videos = plan.video_conversions.iter();
    images
        .chain(videos.map(|video| &video.original.path))
        .collect()
}

fn check_outcome(file: &ScannedFile, outcome: &Outcome) -> Result<(), NameKept> {
    match outcome {
        // What's left in the work folder can refer to it by name.
        Outcome::Failed(Failure::NotReplaced(_)) => Err(NameKept::AwaitsRepair),
        // Either can come before a downloaded video has been read.
        Outcome::Failed(Failure::File(_) | Failure::ToolUnusable(_)) if is_video(file) => {
            Err(NameKept::NoPictureSeen)
        }
        Outcome::Skipped(reason) => check_skipped(file, *reason),
        _ => Ok(()),
    }
}

fn check_skipped(file: &ScannedFile, reason: SkipReason) -> Result<(), NameKept> {
    match reason {
        SkipReason::AwaitsRepair => Err(NameKept::AwaitsRepair),
        SkipReason::LivePhoto
        | SkipReason::PossibleLivePhotoInCloud
        | SkipReason::PossibleLivePhotoUnread
        | SkipReason::PossibleLivePhotoWithoutFfprobe
        | SkipReason::ResultDiffers
        | SkipReason::ResultUnclear => Err(NameKept::HasCompanion),
        reason if is_video(file) && !reason.shows_video_track() => Err(NameKept::NoPictureSeen),
        _ => Ok(()),
    }
}

const fn is_video(file: &ScannedFile) -> bool {
    matches!(file.contents, Contents::Video(_))
}

fn corrected_path(file: &ScannedFile) -> Result<PathBuf, NameKept> {
    let format = file.misnamed_format();
    let extension = format.and_then(Format::usual_extension);
    Ok(file
        .path
        .with_extension(extension.ok_or(NameKept::NotSure)?))
}

/// The names of the files in each folder, as they're compared and as they're written.
#[derive(Default)]
struct Neighbours(HashMap<PathBuf, BTreeSet<(String, OsString)>>);

impl Neighbours {
    /// Checks that a file can have a name without taking it from another file or leaving one behind.
    fn check(&mut self, file: &ScannedFile, name: &Path, taken: &Taken) -> Result<(), NameKept> {
        match fs::symlink_metadata(name) {
            Ok(_) => return Err(NameKept::Taken),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if self.have_companion(file, name)? {
            return Err(NameKept::HasCompanion);
        }
        if !taken.can_rename(&file.path, name) {
            return Err(NameKept::Taken);
        }
        Ok(())
    }

    /// Whether another file has the same name apart from the extension, or one of the two names is the
    /// other with more after it, as in `photo.jpeg.xmp`. What goes with the new name counts too.
    fn have_companion(&mut self, file: &ScannedFile, new_name: &Path) -> io::Result<bool> {
        let folder = file.path.parent().unwrap_or(&file.path);
        if !self.0.contains_key(folder) {
            let names = list(folder)?;
            self.0.insert(folder.to_owned(), names);
        }
        let written = file.path.file_name().unwrap_or_default();
        let photos = [written, new_name.file_name().unwrap_or_default()];
        // Finder tags are in this file on some disks, and only macOS moves it with the other.
        if cfg!(target_os = "linux") {
            for photo in photos {
                let mut attributes = OsString::from("._");
                attributes.push(photo);
                if fs::symlink_metadata(file.path.with_file_name(attributes)).is_ok() {
                    return Ok(true);
                }
            }
        }

        let originals: Vec<_> = photos.into_iter().filter_map(unedited).collect();
        let mut described = photos
            .into_iter()
            .chain(originals.iter().map(OsString::as_os_str));
        if described.any(|photo| takeout_details(photo).any(|details| self.has(folder, details))) {
            return Ok(true);
        }
        let names = photos.map(comparable);
        let originals: Vec<_> = originals.iter().map(|name| comparable(name)).collect();
        let (base, _) = split_extension(&names[0]);
        let stem = without_suffix(base);
        let (shortest, _) = split_extension(originals.first().unwrap_or(&names[0]));
        let start = without_suffix(split_number(shortest).map_or(shortest, |(title, _)| title));
        let alike = self.0[folder]
            .range((start.to_owned(), OsString::new())..)
            .take_while(|(other, _)| other.starts_with(start));
        for (other, written_other) in alike {
            let goes_with = stem_of(other) == stem
                || other == base
                || names.iter().any(|name| extends(other, name))
                || split_extension(other).1 == ".JSON"
                    && originals.iter().any(|name| extends(other, name));
            if goes_with
                && written_other != written
                // A disk can list a file in another case or form of Unicode than it was given in.
                && !file.identity.is_at(&folder.join(written_other))?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn has(&self, folder: &Path, name: String) -> bool {
        let from_name = (name, OsString::new());
        let mut names = self.0[folder].range(&from_name..);
        names.next().is_some_and(|(other, _)| *other == from_name.0)
    }
}

/// Gives the names that a photo's details from Google Takeout could have if its own is a long one,
/// which Takeout cuts short, even partway through the extension.
fn takeout_details(photo: &OsStr) -> impl Iterator<Item = String> {
    let photo: String = photo.to_string_lossy().nfc().collect();
    let numbered = photo.rsplit_once('.').and_then(|(base, extension)| {
        let (title, number) = split_number(base)?;
        Some((format!("{title}.{extension}"), number.to_owned()))
    });
    let names = [Some((photo, String::new())), numbered];
    names.into_iter().flatten().map(|(name, number)| {
        let cut: String = name.chars().take(TAKEOUT_NAME_LENGTH).collect();
        comparable(format!("{cut}{number}.json").as_ref())
    })
}

/// Gives the name that the details from Google Takeout of a copy edited in Google Photos go by, as in
/// `photo(1).jpeg` for `photo-edited(1).jpeg`. The word is in the language of the account, and it's cut
/// short in a long name.
fn unedited(copy: &OsStr) -> Option<OsString> {
    let copy = copy.to_string_lossy();
    let (base, extension) = split_extension(&copy);
    let (title, number) = split_number(base).unwrap_or((base, ""));
    let (title, word) = title.rsplit_once('-')?;
    let is_word = !word.contains(|character: char| character.is_ascii_digit());
    is_word.then(|| format!("{title}{number}{extension}").into())
}

/// Whether one name is another with more after it, as in `photo.jpeg.xmp`.
fn extends(longer: &str, name: &str) -> bool {
    let (base, extension) = split_extension(name);
    let is_longer = longer.strip_prefix(base).is_some_and(|rest| {
        let rest = without_version(rest).strip_prefix(extension);
        rest.is_some_and(|rest| rest.starts_with('.'))
    });
    // Takeout puts the number of `photo(1).jpeg` later, as in `photo.jpeg(1).json`.
    let has_number = split_number(base).is_some_and(|(title, number)| {
        let rest = longer.strip_prefix(title);
        let rest = rest.and_then(|rest| rest.strip_prefix(extension));
        rest.is_some_and(|rest| rest.contains(number))
    });
    is_longer || has_number
}

/// Splits a name before the dot of its extension.
fn split_extension(name: &str) -> (&str, &str) {
    name.split_at(name.rfind('.').unwrap_or(name.len()))
}

/// Gives what a name has in common with that of the other half of a Live Photo.
fn stem_of(name: &str) -> &str {
    without_suffix(name.rsplit_once('.').map_or(name, |(base, _)| base))
}

/// Splits the number that a copy has from the rest of its name, as in `photo` and `(1)`.
fn split_number(base: &str) -> Option<(&str, &str)> {
    let (title, number) = base.split_at(base.rfind('(')?);
    let digits = number.strip_prefix('(')?.strip_suffix(')')?;
    digits.parse::<usize>().is_ok().then_some((title, number))
}

/// Removes the number that darktable adds for another version of its edits, as in
/// `photo_01.jpeg.xmp`.
fn without_version(rest: &str) -> &str {
    rest.strip_prefix('_').map_or(rest, |number| {
        number.trim_start_matches(|character: char| character.is_ascii_digit())
    })
}

/// Lists everything in a folder except other folders, and the edits that apps keep in folders there.
/// Links count even if they lead nowhere.
fn list(folder: &Path) -> io::Result<BTreeSet<(String, OsString)>> {
    let mut names = BTreeSet::new();
    for name in list_files(folder)? {
        names.insert((comparable(&name), name));
    }
    for edits in folders_of_edits(folder)? {
        for name in unless_missing(list_files(&folder.join(&edits)))? {
            names.insert((comparable(&name), edits.join(&name).into()));
        }
    }
    Ok(names)
}

fn list_files(folder: &Path) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            names.push(entry.file_name());
        }
    }
    Ok(names)
}

/// Gives where Nikon's apps and Capture One would keep the edits of a folder's photos, going from it.
fn folders_of_edits(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut folders = vec![PathBuf::from("NKSC_PARAM")];
    let capture_one = Path::new("CaptureOne");
    let entries = fs::read_dir(folder.join(capture_one)).and_then(Iterator::collect);
    let entries: Vec<fs::DirEntry> = unless_missing(entries)?;
    let names = entries.iter().map(fs::DirEntry::file_name);
    // Each version has its own, such as `Settings166`.
    let settings = names.filter(|name| name.to_string_lossy().starts_with("Settings"));
    folders.extend(settings.map(|name| capture_one.join(name)));
    Ok(folders)
}

fn unless_missing<T>(listed: io::Result<Vec<T>>) -> io::Result<Vec<T>> {
    match listed {
        Err(error) if matches!(error.kind(), ErrorKind::NotADirectory | ErrorKind::NotFound) => {
            Ok(Vec::new())
        }
        listed => listed,
    }
}
