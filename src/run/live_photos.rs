use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rustix::fs::FileType;
use unicode_normalization::UnicodeNormalization;

use crate::exec::Exec;
use crate::folder;
use crate::plan::SkipReason;
use crate::scan::{self, Container, Contents, Extension, Kind, ScannedFile, Unread};
use crate::threads::work_together;
use crate::tools::live_photo::{CONTENT_IDENTIFIER, is_half};

/// What `icloudpd`, which downloads from iCloud Photos, adds to the name of a HEIC's video.
const ICLOUDPD_SUFFIX: &str = "_HEVC";
/// The other extension of a MOV, which converto doesn't convert.
const QUICKTIME: &str = "qt";

/// Photos and videos in one folder with the same name. A file that could be either is in both.
#[derive(Default)]
struct Namesakes {
    movies: HashSet<PathBuf>,
    photos: HashSet<PathBuf>,
}

/// Finds which files are, or could be, half of a Live Photo, going by every file beside them and not
/// only those that were scanned.
pub fn find(
    exec: &impl Exec,
    files: &[ScannedFile],
    at_once: usize,
) -> BTreeMap<PathBuf, SkipReason> {
    let mut folders: HashMap<&Path, Vec<&ScannedFile>> = HashMap::new();
    for file in files {
        folders.entry(folder_of(file)).or_default().push(file);
    }
    let mut halves = BTreeMap::new();
    let mut pairs = Vec::new();
    for (folder, files) in folders {
        if let Ok(listed) = list(folder, |_| true) {
            pairs.extend(find_pairs(&listed, &files));
            continue;
        }
        halves.extend(
            files
                .into_iter()
                .filter(|file| {
                    file.contents.is_picture()
                        || file.is_only_in_cloud()
                        || is_movie(&file.path, Some(file.contents))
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
    halves.into_inner().expect("adding to a map doesn't panic")
}

/// Looks again beside one file, whose other half may have arrived since.
pub fn find_beside(exec: &impl Exec, file: &ScannedFile) -> Option<SkipReason> {
    let name_of_file = name(&file.path);
    let name_of_file = without_suffix(&name_of_file);
    let shares_name = |path: &Path| without_suffix(&name(path)) == name_of_file;
    let mut looked_at = Vec::new();
    loop {
        let Ok(mut listed) = list(folder_of(file), shares_name) else {
            return Some(SkipReason::PossibleLivePhotoUnread);
        };
        listed.sort_unstable();
        let reason = find_pairs(&listed, &[file])
            .iter()
            .filter_map(|pair| reason_to_leave_alone(exec, pair))
            .min();
        // An original with the same name can go to the Trash while it's being read here.
        if reason != Some(SkipReason::PossibleLivePhotoUnread) || listed == looked_at {
            return reason;
        }
        looked_at = listed;
    }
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
    let short_name = |path: &Path| without_suffix(&name(path)).to_owned();
    let short_names: HashSet<_> = files.iter().map(|file| short_name(&file.path)).collect();
    // Telling what a file is can take opening it, so this leaves out those that can't be in a pair.
    let namesakes = listed
        .iter()
        .filter(|path| short_names.contains(&short_name(path)));
    let paths: HashSet<_> = scanned.keys().copied().chain(namesakes).collect();
    let paths = paths.into_iter().map(|path| {
        let scanned = scanned.get(path).copied();
        (path, scanned.or_else(|| look_inside(path)))
    });
    let (movies, others): (Vec<_>, Vec<_>) =
        paths.partition(|(path, contents)| is_movie(path, *contents));
    let unknown = others
        .iter()
        .filter(|(path, contents)| is_unknown(path, *contents));

    let mut names: HashMap<_, Namesakes> = HashMap::new();
    for (movie, _) in movies.iter().chain(unknown) {
        let name = name(movie);
        let name_of_photo = name.strip_suffix(ICLOUDPD_SUFFIX).map(str::to_owned);
        for name in name_of_photo.into_iter().chain([name]) {
            names
                .entry(name)
                .or_default()
                .movies
                .insert((*movie).clone());
        }
    }
    for &(path, contents) in &others {
        let Some(namesakes) = names.get_mut(&name(path)) else {
            continue;
        };
        let is_photo = Extension::of(path) == Extension::Common(Kind::Image)
            || contents.is_some_and(|contents| contents.is_picture())
            || is_unknown(path, contents);
        if is_photo {
            namesakes.photos.insert(path.clone());
        }
    }
    names
        .into_values()
        .filter(|names| !names.photos.is_empty() && names.photos != names.movies)
        .filter(|names| {
            let mut pair = names.movies.iter().chain(&names.photos);
            pair.any(|path| scanned.contains_key(path))
        })
        .collect()
}

/// Gives a name without its extension, in one case and form of Unicode.
fn name(path: &Path) -> String {
    comparable(path.file_stem().unwrap_or_default())
}

/// Gives a name in one case and form of Unicode.
pub(super) fn comparable(name: &OsStr) -> String {
    let name = name.to_string_lossy();
    if name.is_ascii() {
        return name.to_ascii_uppercase();
    }
    // Only both changes give the same for every form of a letter, such as a Greek sigma or a German ẞ.
    name.to_lowercase().to_uppercase().nfc().collect()
}

pub(super) fn without_suffix(name: &str) -> &str {
    name.strip_suffix(ICLOUDPD_SUFFIX).unwrap_or(name)
}

pub(super) fn list(folder: &Path, is_wanted: impl Fn(&Path) -> bool) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in folder::list(folder)? {
        let entry = entry?;
        if !is_wanted(Path::new(&entry.name)) {
            continue;
        }
        let kind = entry.file_type()?;
        // Opening a pipe would wait for ever.
        if kind == FileType::RegularFile || (kind == FileType::Symlink && entry.path.is_file()) {
            files.push(entry.path);
        }
    }
    Ok(files)
}

/// Finds what a file holds, but doesn't open it if that would download it. Gives nothing if it
/// can't be read.
pub(super) fn look_inside(path: &Path) -> Option<Contents> {
    match Unread::check(path).ok()? {
        Some(Unread::OnlyInCloud) => Some(Contents::Unread(Unread::OnlyInCloud)),
        Some(Unread::SeveralHardLinks) | None => scan::identify(path).ok(),
    }
}

/// Goes by the contents of a file if they're known, whatever its extension says.
fn is_movie(path: &Path, contents: Option<Contents>) -> bool {
    match contents {
        Some(Contents::Video(_)) => true,
        Some(contents) if contents.is_picture() => false,
        _ => {
            Extension::of(path) == Extension::Common(Kind::Video)
                || path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case(QUICKTIME))
        }
    }
}

/// Whether nothing tells what a file is, because it has no extension and is only in the cloud.
fn is_unknown(path: &Path, contents: Option<Contents>) -> bool {
    Extension::of(path) == Extension::Missing
        && contents == Some(Contents::Unread(Unread::OnlyInCloud))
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
        .filter_map(|movie| reason_in_movie(exec, movie))
        .min()
}

fn reason_in_movie(exec: &impl Exec, movie: &Path) -> Option<SkipReason> {
    let container = match scan::identify(movie) {
        Ok(Contents::Video(container)) => container,
        Ok(_) => Container::Mp4,
        Err(_) => return Some(SkipReason::PossibleLivePhotoUnread),
    };
    let lacks_identifier = || {
        container != Container::Mp4
            || scan::mov_lacks(movie, CONTENT_IDENTIFIER).unwrap_or_default()
    };
    match is_half(exec, container, movie) {
        Ok(Some(true)) => Some(SkipReason::LivePhoto),
        Ok(Some(false)) if lacks_identifier() => None,
        Ok(None) => Some(SkipReason::PossibleLivePhotoWithoutFfprobe),
        Ok(Some(false)) | Err(_) => Some(SkipReason::PossibleLivePhotoUnread),
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::known_folder::Identity;
    use crate::scan::{Format, Stamp};

    const IN_CLOUD: Contents = Contents::Unread(Unread::OnlyInCloud);

    fn are_paired(files: &[(&str, Contents)]) -> bool {
        let files = files.iter().map(|&(name, contents)| {
            let path = Path::new("/Trip").join(name);
            ScannedFile {
                contents,
                extension: Extension::of(&path),
                identity: Identity::of(Path::new("/")).unwrap(),
                path,
                stamp: Stamp {
                    modified: SystemTime::UNIX_EPOCH,
                    size: 1,
                },
            }
        });
        let files: Vec<_> = files.collect();
        !find_pairs(&[], &files.iter().collect::<Vec<_>>()).is_empty()
    }

    #[test]
    fn a_cloud_only_file_without_an_extension_could_be_either_half() {
        let photo = Contents::UnsupportedImage(Format::Bmp);
        let video = Contents::Video(Container::Mp4);

        for (one, other, may_be_pair) in [
            (("IMG_1", photo), ("IMG_1.MOV", IN_CLOUD), true),
            (("IMG_1.dat", photo), ("IMG_1.MOV", IN_CLOUD), true),
            (("IMG_1", IN_CLOUD), ("IMG_1.MOV", video), true),
            (("IMG_1", IN_CLOUD), ("IMG_1.HEIC", photo), true),
            (("IMG_1.HEIC", photo), ("IMG_1.qt", IN_CLOUD), true),
            (("IMG_1.AAE", IN_CLOUD), ("IMG_1.MOV", video), false),
            (("IMG_1", IN_CLOUD), ("IMG_2.MOV", video), false),
        ] {
            assert_eq!(are_paired(&[one, other]), may_be_pair, "{one:?}, {other:?}");
        }
    }
}
