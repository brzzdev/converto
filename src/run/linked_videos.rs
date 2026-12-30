use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use super::live_photos::{list, look_inside};
use crate::scan::matroska::{Links, read_links};
use crate::scan::{Container, Contents, Extension, Kind};
use crate::threads::map_together;

/// Finds which of some videos an MKV in the same folder refers to, going by every file there. Leaves
/// out any that can't be read, or are only in the cloud.
pub fn find<'a>(videos: impl Iterator<Item = &'a Path>, at_once: usize) -> HashSet<PathBuf> {
    // A disk can list a video in another case or form of Unicode than the target was given in, so
    // both of its paths count.
    let mut paths: BTreeSet<_> = videos.map(Path::to_owned).collect();
    let folders: BTreeSet<_> = paths.iter().filter_map(|video| video.parent()).collect();
    let listed: Vec<_> = folders.into_iter().flat_map(videos_in).collect();
    paths.extend(listed);
    let found = map_together(paths.into_iter().collect(), at_once, |video| {
        let is_mkv = matches!(
            look_inside(&video),
            Some(Contents::Video(Container::Matroska | Container::WebM))
        );
        let links = is_mkv.then(|| read(&video).ok()).flatten();
        (video, links.unwrap_or_default())
    });
    let mut wanted: HashMap<_, HashSet<_>> = HashMap::new();
    for (video, links) in &found {
        wanted
            .entry(video.parent())
            .or_default()
            .extend(&links.others);
    }
    let is_wanted = |(video, links): &&(PathBuf, Links)| {
        let id = links.id.as_ref();
        id.is_some_and(|id| wanted[&video.parent()].contains(id))
    };
    let linked = found.iter().filter(is_wanted);
    linked.map(|(video, _)| video.clone()).collect()
}

fn videos_in(folder: &Path) -> Vec<PathBuf> {
    let is_video = |path: &Path| Extension::of(path) == Extension::Common(Kind::Video);
    list(folder, is_video).unwrap_or_default()
}

fn read(video: &Path) -> io::Result<Links> {
    read_links(&mut BufReader::new(File::open(video)?))
}
