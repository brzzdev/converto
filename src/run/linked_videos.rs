use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use super::live_photos::{list, look_inside};
use crate::scan::matroska::{Links, read_links};
use crate::scan::{Container, Contents, Extension, Kind};
use crate::threads::map_together;

/// Finds the MKVs that another one refers to, in each folder that has some of the given videos. Leaves
/// out any that can't be read, or are only in the cloud.
pub fn find<'a>(videos: impl Iterator<Item = &'a Path>, at_once: usize) -> HashSet<PathBuf> {
    let folders: BTreeSet<_> = videos.filter_map(Path::parent).collect();
    let neighbours = folders.into_iter().flat_map(videos_in).collect();
    let found = map_together(neighbours, at_once, |video: PathBuf| {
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
