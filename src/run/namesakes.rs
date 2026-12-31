use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::folder;
use crate::plan::Namesakes;
use crate::scan::ScannedFile;

/// Finds every original that some files could be mistaken for, among those files and any others
/// beside them.
pub fn find(files: &[ScannedFile]) -> Namesakes {
    let mut namesakes = Namesakes::default();
    for file in files {
        namesakes.add(file);
    }
    let scanned: HashSet<_> = files.iter().map(|file| file.path.as_path()).collect();
    let folders: HashSet<_> = scanned.iter().filter_map(|path| path.parent()).collect();
    let others: Vec<_> = folders
        .into_iter()
        .flat_map(list)
        .filter(|path| !scanned.contains(path.as_path()))
        .filter(|path| namesakes.share_a_name_with(path) && !is_among(files, path))
        .collect();
    for path in others {
        if let Ok(file) = ScannedFile::read_again(path.clone()) {
            namesakes.add(&file);
            continue;
        }
        let metadata = fs::symlink_metadata(&path).ok();
        let metadata = metadata.filter(Metadata::is_file);
        if let Some(modified) = metadata.and_then(|metadata| metadata.modified().ok()) {
            namesakes.add_unopened(&path, modified);
        }
    }
    namesakes
}

fn list(folder: &Path) -> Vec<PathBuf> {
    let entries = folder::list(folder).into_iter().flatten().flatten();
    entries.map(|entry| entry.path).collect()
}

/// Whether a path leads to one of some files. A disk can list a file in another case or form of
/// Unicode than the target was given in.
fn is_among(files: &[ScannedFile], path: &Path) -> bool {
    let identify = |path: &Path| {
        let metadata = fs::symlink_metadata(path).ok()?;
        Some((metadata.dev(), metadata.ino()))
    };
    let [file] = files else {
        return false;
    };
    identify(&file.path) == identify(path)
}
