use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use unicode_normalization::UnicodeNormalization;

use super::work_together;
use crate::exec::Exec;
use crate::plan::SkipReason;
use crate::scan::{self, Container, Contents, Extension, Kind, ScannedFile, Unread};
use crate::tools::live_photo::{CONTENT_IDENTIFIER, is_half};

/// What `icloudpd`, which downloads from iCloud Photos, adds to the name of a HEIC's video.
const ICLOUDPD_SUFFIX: &str = "_HEVC";

/// Photos and videos in one folder with the same name.
#[derive(Default)]
struct Namesakes {
    movies: HashSet<PathBuf>,
    photos: HashSet<PathBuf>,
}

/// What was beside the scanned files when they were first looked through for Live Photos.
#[derive(Default)]
pub struct FirstLook(HashSet<PathBuf>);

impl FirstLook {
    /// Looks again for the other half of a file, among only what has arrived since.
    pub fn reason_since(&self, exec: &impl Exec, file: &ScannedFile) -> Option<SkipReason> {
        let Ok(mut listed) = list(folder_of(file)) else {
            return Some(SkipReason::PossibleLivePhotoUnread);
        };
        listed.retain(|path| !self.0.contains(path));
        find_pairs(&listed, &[file])
            .iter()
            .filter_map(|pair| reason_to_leave_alone(exec, pair))
            .min()
    }
}

/// Finds which files are, or could be, half of a Live Photo, going by every file beside them and not
/// only those that were scanned.
pub fn find(
    exec: &impl Exec,
    files: &[ScannedFile],
    at_once: usize,
) -> (BTreeMap<PathBuf, SkipReason>, FirstLook) {
    let mut folders: HashMap<&Path, Vec<&ScannedFile>> = HashMap::new();
    for file in files {
        folders.entry(folder_of(file)).or_default().push(file);
    }
    let mut first_look = FirstLook::default();
    let mut halves = BTreeMap::new();
    let mut pairs = Vec::new();
    for (folder, files) in folders {
        if let Ok(listed) = list(folder) {
            pairs.extend(find_pairs(&listed, &files));
            first_look.0.extend(listed);
            continue;
        }
        halves.extend(
            files
                .into_iter()
                .filter(|file| {
                    file.contents.is_picture() || is_movie(&file.path, Some(file.contents))
                })
                .map(|file| (file.path.clone(), SkipReason::PossibleLivePhotoUnread)),
        );
    }

    let halves = Mutex::new(halves);
    work_together(pairs, at_once, |pair| {
        let Some(reason) = reason_to_leave_alone(exec, &pair) else {
            return;
        };
        let pair = pair.movies.into_iter().chain(pair.photos);
        halves
            .lock()
            .expect("adding to a map doesn't panic")
            .extend(pair.map(|half| (half, reason)));
    });
    let halves = halves.into_inner().expect("adding to a map doesn't panic");
    (halves, first_look)
}

fn folder_of(file: &ScannedFile) -> &Path {
    file.path.parent().unwrap_or(Path::new("/"))
}

/// Pairs scanned files with those listed beside them. A disk can list a file in another case or form
/// of Unicode than the target was given in, so both of its paths count.
fn find_pairs(listed: &[PathBuf], files: &[&ScannedFile]) -> Vec<Namesakes> {
    let scanned: HashMap<_, _> = files
        .iter()
        .map(|file| (&file.path, file.contents))
        .collect();
    let paths: HashSet<_> = scanned.keys().copied().chain(listed).collect();
    let (movies, others): (Vec<_>, Vec<_>) = paths
        .into_iter()
        .partition(|path| is_movie(path, scanned.get(path).copied()));

    let mut names: HashMap<_, Namesakes> = HashMap::new();
    for movie in movies {
        let name = name(movie);
        let name_of_photo = name.strip_suffix(ICLOUDPD_SUFFIX).map(str::to_owned);
        for name in name_of_photo.into_iter().chain([name]) {
            names.entry(name).or_default().movies.insert(movie.clone());
        }
    }
    for path in others {
        let Some(namesakes) = names.get_mut(&name(path)) else {
            continue;
        };
        let is_photo = Extension::of(path) == Extension::Common(Kind::Image)
            || scanned
                .get(path)
                .map_or_else(|| is_picture(path), Contents::is_picture);
        if is_photo {
            namesakes.photos.insert(path.clone());
        }
    }
    names
        .into_values()
        .filter(|names| !names.photos.is_empty())
        .filter(|names| {
            let mut pair = names.movies.iter().chain(&names.photos);
            pair.any(|path| scanned.contains_key(path))
        })
        .collect()
}

/// Gives a name without its extension, in one case and form of Unicode.
fn name(path: &Path) -> String {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    // Unlike lowercase, uppercase is the same for every form of a letter, such as a Greek sigma.
    name.to_uppercase().nfc().collect()
}

fn list(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        // Opening a pipe would wait for ever.
        if kind.is_file() || (kind.is_symlink() && entry.path().is_file()) {
            files.push(entry.path());
        }
    }
    Ok(files)
}

/// Goes by the contents of a file whose extension doesn't tell, but not if that would download it.
fn is_picture(path: &Path) -> bool {
    matches!(
        Unread::check(path),
        Ok(None | Some(Unread::SeveralHardLinks))
    ) && scan::is_picture(path).unwrap_or_default()
}

fn is_movie(path: &Path, scanned: Option<Contents>) -> bool {
    match scanned {
        Some(Contents::Video(_)) => true,
        Some(contents) if contents.is_picture() => false,
        _ => Extension::of(path) == Extension::Common(Kind::Video),
    }
}

/// Goes by whether either half has the identifier that Apple gives to both.
fn reason_to_leave_alone(exec: &impl Exec, pair: &Namesakes) -> Option<SkipReason> {
    for half in pair.movies.iter().chain(&pair.photos) {
        match Unread::check(half) {
            Ok(None | Some(Unread::SeveralHardLinks)) => {}
            Ok(Some(Unread::OnlyInCloud)) => return Some(SkipReason::PossibleLivePhotoInCloud),
            Err(_) => return Some(SkipReason::PossibleLivePhotoUnread),
        }
    }
    for photo in &pair.photos {
        match scan::names_live_photo(photo) {
            Ok(false) => {}
            Ok(true) => return Some(SkipReason::LivePhoto),
            Err(_) => return Some(SkipReason::PossibleLivePhotoUnread),
        }
    }
    pair.movies
        .iter()
        .filter(|movie| {
            // Apple writes only MOVs, which programs rename or rewrite as an MP4.
            !matches!(scan::container(movie), Ok(Some(container)) if container != Container::Mp4)
        })
        .filter_map(|movie| match is_half(exec, movie) {
            Ok(Some(true)) => Some(SkipReason::LivePhoto),
            Ok(Some(false)) if scan::mov_lacks(movie, CONTENT_IDENTIFIER).unwrap_or_default() => {
                None
            }
            Ok(None) => Some(SkipReason::PossibleLivePhotoWithoutFfprobe),
            Ok(Some(false)) | Err(_) => Some(SkipReason::PossibleLivePhotoUnread),
        })
        .min()
}
