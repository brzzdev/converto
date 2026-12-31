use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::arrivals::space_needed;
use super::planner::Toolbox;
use super::prospects::{candidates_among, count_candidates};
use super::renames::{NameKept, preview_renames};
use super::{
    Estimators, FoundFolder, Prepared, RunError, Setting, cores, find_after_repairs, find_removing,
    find_results, find_work_folder_places, images_at_once, may_need_repairs, prepare, target_file,
    unless_lost,
};
use crate::cli::{Choices, Misnamed};
use crate::convert::Failure;
use crate::estimate::Estimates;
use crate::exec::{Exec, Stop};
use crate::known_folder::KnownFolder;
use crate::measure::Estimator;
use crate::memory::{LowMemory, Memory};
use crate::offer::{Choose, Found, LowSpace, Purpose, Tally};
use crate::plan::{Conversion, Plan, SkipReason};
use crate::replace::{Claim, FindTrash, LeftBehind, WorkFolder, find_left_in};
use crate::scan::{Format, ImageGroup, Location};
use crate::space::{Disk, Room};

/// What a run would do, and what it takes to estimate how much that saves.
pub struct Preview<'a, E> {
    estimators: Estimators<'a, E>,
    pub listing: Listing,
    location: Location,
}

/// What a run would do with every file it considers, by name.
#[derive(Debug)]
pub struct Listing {
    pub choices: Choices,
    pub files: Vec<(PathBuf, Fate)>,
    /// Nothing if the target is a file.
    pub folder: Option<FoundFolder>,
    /// The images of each group that would be converted, in the groups' order.
    pub images: [Tally; ImageGroup::ALL.len()],
    /// Whether any TIFF or BMP would become lossless only because nobody chose a format for it.
    pub lossless_by_default: bool,
    /// How many of those images are the lossless results of TIFFs or BMPs.
    pub marked_results: usize,
    /// What each file with the wrong extension really is, whatever would become of it.
    pub misnamed: BTreeMap<PathBuf, Format>,
    /// The name that each of those would get if it isn't converted, or why it would keep its own.
    /// Empty if they're to be left as they are.
    pub renames: BTreeMap<PathBuf, Result<PathBuf, NameKept>>,
    /// How many videos would be converted.
    pub videos: usize,
}

impl Listing {
    #[must_use]
    pub fn has_images(&self) -> bool {
        self.images.iter().any(|images| images.files > 0)
    }
}

/// What a run would do with a file, before it has tried to convert it.
#[derive(Debug)]
pub enum Fate {
    /// Its result would have this path.
    Become(PathBuf),
    /// Only then could it be planned.
    Download,
    Fail(Failure),
    /// It would stay in the cloud.
    Leave,
    Skip(SkipReason),
}

/// Something to say before the files are listed.
#[derive(Clone, Debug)]
pub enum Notice {
    Found(Found),
    LeftBehind(LeftBehind),
    MemoryIsLow(LowMemory),
    SpaceIsLow(LowSpace),
}

impl<E: Exec> Preview<'_, E> {
    /// Estimates how much each group of images would shrink, in the groups' order, unless that's
    /// known from making the choices. The number decides which of them it tries.
    pub fn estimate_images(
        &self,
        seed: u64,
    ) -> Result<[Option<Estimates>; ImageGroup::ALL.len()], RunError> {
        let estimates = ImageGroup::ALL.map(|group| {
            let format = self.listing.choices.image_format(group)?;
            self.estimators[group as usize].estimate(&[format], seed, &Stop::default())
        });
        unless_lost(&self.location, Ok::<_, RunError>(estimates))
    }
}

/// Finds what [`super::run`] would do, and stops for the same reasons, but changes nothing. Gives
/// nothing if it was interrupted, or a repair would have to settle where the target is first.
pub fn preview<'a, E: Exec>(
    exec: &'a E,
    trash: &impl FindTrash,
    target: &Path,
    home: Option<&Path>,
    memory: Memory,
    mut choose: impl Choose,
    mut on_notice: impl FnMut(Notice),
) -> Result<Option<Preview<'a, E>>, RunError> {
    let flags = choose.flags();
    exec.set_mode(flags.settle().mode);
    let (target_folder, results) =
        find_work_folder_places(target, home, |folder| trash.around(folder))?;
    let known_folder = KnownFolder::new(&target_folder);
    let known_results = find_results(None, flags.originals, &results);
    Claim::check(&target_folder)?;
    let has_trash = |folder: &Path| trash.could_be_available(folder);
    let removing = find_removing(flags.originals, has_trash, &target_folder)?;

    let mut work_folder_places = vec![target_folder.as_path(), &results];
    work_folder_places.dedup();
    if work_folder_places
        .iter()
        .any(|folder| may_need_repairs(folder))
    {
        choose.show_repairing();
    }
    let left_behind = find_left_in(&work_folder_places)?;
    let target_file = target_file(target, &target_folder);
    let mut originals = left_behind.iter().filter_map(LeftBehind::original);
    let is_target_reported = originals.any(|original| Some(original) == target_file.as_deref());
    let waiting = left_behind.iter().filter_map(LeftBehind::waiting);
    let waiting_repairs = waiting.cloned().collect();
    for left in left_behind {
        choose.show_left_behind(&left);
        on_notice(Notice::LeftBehind(left));
    }
    let found = find_after_repairs(target, home, &known_folder, is_target_reported)?;
    let Some(target) = found else {
        return Ok(None);
    };

    let setting = Setting {
        home,
        known_folder,
        known_results,
        memory,
        purpose: Purpose::Preview,
        removing,
        results,
        waiting_repairs,
    };
    let on_found = |found, low_space: Option<LowSpace>| {
        on_notice(Notice::Found(found));
        low_space.map(Notice::SpaceIsLow).map(&mut on_notice);
    };
    let Some(prepared) = prepare(&Toolbox::new(exec), target, &mut choose, setting, on_found)?
    else {
        return Ok(None);
    };
    if prepared.plan.has_conversions() {
        if exec.interruption().is_some() {
            return Err(RunError::Stopped);
        }
        let checked = WorkFolder::check(prepared.destination.folder());
        unless_lost(&prepared.location, checked)?;
    }
    prepared.low_memory.map(Notice::MemoryIsLow).map(on_notice);
    Ok(Some(settle(exec, prepared)))
}

/// Settles what becomes of each file, from what was planned and how much space is free.
fn settle<'a, E: Exec>(exec: &'a E, prepared: Prepared<'a, E>) -> Preview<'a, E> {
    let Prepared {
        choices,
        destination,
        estimators,
        folder,
        location,
        misnamed,
        plan,
        unreadable_files,
        ..
    } = prepared;
    // The folder for results may not be there yet, but would be on the same disk.
    let disk = Disk::around(destination.folder()).or_else(|| Disk::around(destination.originals()));
    let has_room = |disk: Option<Disk>, needed| {
        disk.is_none_or(|disk| disk.room_for(needed, 0) == Room::Enough)
    };
    let fits = |needed| has_room(disk, needed);
    let disk_of_originals = Disk::around(destination.originals());
    let fate = |needed, result| {
        if fits(needed) {
            Fate::Become(result)
        } else {
            Fate::Skip(SkipReason::NoRoom)
        }
    };
    let renames = if choices.misnamed == Misnamed::Rename {
        preview_renames(&plan, &misnamed).collect()
    } else {
        BTreeMap::new()
    };
    let Plan {
        mut conversions,
        downloads,
        skipped,
        mut video_conversions,
        ..
    } = plan;
    let images = conversions.iter().map(|image| {
        let fate = fate(image.space_needed(), image.result.clone());
        (image.original.path.clone(), fate)
    });
    let videos = video_conversions.iter().map(|video| {
        let fate = fate(video.space_needed(), video.result.clone());
        (video.original.path.clone(), fate)
    });
    // Each one stays, so there's less room for the next.
    let mut downloaded: u64 = 0;
    let mut lossless_by_default = false;
    let downloads = downloads.into_iter().map(|file| {
        let fits = fits(space_needed(&file).saturating_add(downloaded))
            && has_room(
                disk_of_originals,
                file.stamp.size.saturating_add(downloaded),
            );
        if !fits {
            return (file.path, Fate::Skip(SkipReason::NoRoom));
        }
        downloaded += file.stamp.size;
        lossless_by_default |= choices.leaves_format_unchosen(file.likely_group());
        (file.path, Fate::Download)
    });
    let skipped = skipped.into_iter().map(|(path, reason)| {
        let fate = match reason {
            SkipReason::OnlyInCloud => Fate::Leave,
            reason => Fate::Skip(reason),
        };
        (path, fate)
    });
    let unreadable = unreadable_files.into_iter();
    let unreadable = unreadable.map(|file| (file.path, Fate::Fail(Failure::File(file.error))));
    let mut files: Vec<_> = images
        .chain(videos)
        .chain(downloads)
        .chain(skipped)
        .chain(unreadable)
        .collect();
    files.sort_by(|(one, _), (other, _)| one.cmp(other));

    conversions.retain(|image| fits(image.space_needed()));
    lossless_by_default |= conversions.iter().any(|image| image.is_format_unchosen);
    video_conversions.retain(|video| fits(video.space_needed()));
    let estimators = settle_estimators(exec, estimators, &conversions);
    Preview {
        listing: Listing {
            choices,
            files,
            folder,
            images: estimators
                .each_ref()
                .map(|estimator| count_candidates(estimator.candidates())),
            lossless_by_default,
            marked_results: count_marked(&estimators),
            misnamed: misnamed
                .into_iter()
                .filter_map(|file| file.misnamed_format().map(|format| (file.path, format)))
                .collect(),
            renames,
            videos: video_conversions.len(),
        },
        location,
        estimators,
    }
}

fn count_marked<E: Exec>(estimators: &Estimators<'_, E>) -> usize {
    let candidates = estimators.iter().flat_map(Estimator::candidates);
    candidates.filter(|image| image.image.is_marked()).count()
}

/// Gives each group's estimator the images that would be converted, unless it has them already.
fn settle_estimators<'a, E: Exec>(
    exec: &'a E,
    mut estimators: Estimators<'a, E>,
    conversions: &[Conversion],
) -> Estimators<'a, E> {
    for (group, estimator) in ImageGroup::ALL.into_iter().zip(&mut estimators) {
        let images = conversions.iter();
        let converted = candidates_among(images.filter(|image| image.image.group() == group));
        // Those that were tried while asking may include some that the chosen format leaves alone.
        let tried = estimator.candidates().iter().map(|image| &image.path);
        if !converted.iter().map(|image| &image.path).eq(tried) {
            *estimator = Estimator::new(exec, images_at_once(cores()), converted);
        }
    }
    estimators
}
