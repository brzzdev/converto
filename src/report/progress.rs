use std::ops::Add;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::convert::{OriginalPlace, Outcome, Stage};
use crate::offer::Tally;
use crate::scan::Kind;

/// How long images take to give a steady speed.
const IMAGES_SETTLE: Duration = Duration::from_secs(5);
/// Longer than for images, because one part of a video can take far longer than another.
const VIDEOS_SETTLE: Duration = Duration::from_secs(60);

/// How far a run has got. Each `now` is how long the run has been working, without any pauses.
#[derive(Debug)]
pub struct Progress {
    pub images: BatchProgress,
    pub videos: BatchProgress,
}

impl Progress {
    pub fn new(images: Tally, videos: Tally, downloads: &[Kind]) -> Self {
        let batch = |kind, planned| BatchProgress::new(kind, planned, downloads.contains(&kind));
        Self {
            images: batch(Kind::Image, images),
            videos: batch(Kind::Video, videos),
        }
    }

    pub fn start(&mut self, kind: Kind, path: PathBuf, size: u64, now: Duration) {
        let batch = match kind {
            Kind::Image => &mut self.images,
            Kind::Video => &mut self.videos,
        };
        batch.start(path, size, now);
    }

    pub fn move_on(&mut self, path: &Path, stage: Stage, now: Duration) {
        self.images.move_on(path, stage, now);
        self.videos.move_on(path, stage, now);
    }

    pub fn end(&mut self, path: &Path, outcome: &Outcome, now: Duration) {
        self.images.end(path, outcome, now);
        self.videos.end(path, outcome, now);
    }

    /// Gives nothing until there's enough to go on. The batches run at the same time, so the slower
    /// one decides.
    pub fn time_left(&self, now: Duration) -> Option<Duration> {
        let images = self.images.time_left(now)?;
        let videos = self.videos.time_left(now)?;
        Some(images.max(videos))
    }
}

#[derive(Debug)]
pub struct BatchProgress {
    pub active: Vec<ActiveFile>,
    /// Whether originals are kept, so that nothing is freed yet. Known once one is converted.
    pub are_originals_kept: bool,
    pub ended: usize,
    pub failed: usize,
    pub kind: Kind,
    pub planned: Tally,
    pub saved: u64,
    /// How long videos took to download.
    download_time: Duration,
    downloaded_bytes: u64,
    /// How much of the files that have ended was encoded. A file can end without being encoded in
    /// full, which says nothing about how long the rest will take.
    encoded_bytes: u64,
    /// How long those files took, added up even if they were encoded at the same time.
    encoding_time: Duration,
    ended_bytes: u64,
    /// How many videos have got as far as being encoded.
    files_encoded: u32,
    /// Whether some files have to be downloaded. Their turns come last, and the speed of the others
    /// says nothing about theirs.
    has_downloads: bool,
    /// The most files that have been active at once.
    most_active: usize,
    started: Option<Duration>,
    /// How long videos took before they were encoded, such as to try samples.
    time_before_encoding: Duration,
}

impl BatchProgress {
    const fn new(kind: Kind, planned: Tally, has_downloads: bool) -> Self {
        Self {
            active: Vec::new(),
            are_originals_kept: false,
            download_time: Duration::ZERO,
            downloaded_bytes: 0,
            encoded_bytes: 0,
            encoding_time: Duration::ZERO,
            ended: 0,
            ended_bytes: 0,
            failed: 0,
            files_encoded: 0,
            has_downloads,
            kind,
            most_active: 0,
            planned,
            saved: 0,
            started: None,
            time_before_encoding: Duration::ZERO,
        }
    }

    pub const fn is_over(&self) -> bool {
        self.ended >= self.planned.files
    }

    /// How much of the batch is behind it, out of `planned.bytes`.
    pub fn bytes_behind(&self) -> u64 {
        self.ended_bytes + self.active_encoded_bytes()
    }

    pub fn time_left(&self, now: Duration) -> Option<Duration> {
        if self.is_over() {
            return Some(Duration::ZERO);
        }
        match self.kind {
            Kind::Image => self.image_time_left(now),
            Kind::Video => self.video_time_left(now),
        }
    }

    /// Images don't say how far they've got, so this takes each to be going as fast as the ones that
    /// have ended did.
    fn image_time_left(&self, now: Duration) -> Option<Duration> {
        if now.saturating_sub(self.started?) < IMAGES_SETTLE || self.encoded_bytes == 0 {
            return None;
        }
        let time_for =
            |bytes: u128| bytes * self.encoding_time.as_millis() / u128::from(self.encoded_bytes);
        let not_started = self.active.iter().map(|file| file.size).sum::<u64>() + self.ended_bytes;
        let not_started = time_for(self.planned.bytes.saturating_sub(not_started).into());
        let active = self.active.iter().map(|file| {
            let spent = now.saturating_sub(file.started).as_millis();
            time_for(file.size.into()).saturating_sub(spent)
        });
        let longest = active.clone().max().unwrap_or_default();
        let at_once = u128::try_from(self.most_active).ok()?;
        let left = (not_started + active.sum::<u128>()) / at_once.max(1);
        u64::try_from(left.max(longest))
            .ok()
            .map(Duration::from_millis)
    }

    fn video_time_left(&self, now: Duration) -> Option<Duration> {
        let encoding = self.active.iter().filter(|file| !file.is_yet_to_encode());
        let encoding = encoding.filter(|file| self.tells_speed(file));
        let active_encoded: u64 = encoding.clone().map(ActiveFile::encoded_bytes).sum();
        let spent = encoding
            .map(|file| now.saturating_sub(file.started))
            .fold(self.encoding_time, Duration::add);
        let encoded = u128::from(self.encoded_bytes + active_encoded);
        if spent < VIDEOS_SETTLE || encoded == 0 {
            return None;
        }
        let left = u128::from(self.planned.bytes.saturating_sub(self.bytes_behind()));
        let left = spent.as_millis() * left / encoded;
        let left = Duration::from_millis(u64::try_from(left).ok()?);
        Some(left + self.time_left_before_encoding(now) + self.time_left_to_download(now))
    }

    /// Goes by how fast the videos before arrived, and those that are left are all to be downloaded
    /// once one has been.
    fn time_left_to_download(&self, now: Duration) -> Duration {
        let time_for = |bytes: u64| {
            (self.download_time.as_millis() * u128::from(bytes))
                .checked_div(self.downloaded_bytes.into())
                .and_then(|time| u64::try_from(time).ok())
                .map_or(Duration::ZERO, Duration::from_millis)
        };
        let active_bytes: u64 = self.active.iter().map(|file| file.size).sum();
        let not_started = self
            .planned
            .bytes
            .saturating_sub(self.ended_bytes + active_bytes);
        let downloading = self.active.iter().filter(|file| file.is_downloading());
        downloading
            .map(|file| time_for(file.size).saturating_sub(now.saturating_sub(file.started)))
            .fold(time_for(not_started), Duration::saturating_add)
    }

    /// Takes each video that's yet to be encoded to need as long before that as the others did.
    fn time_left_before_encoding(&self, now: Duration) -> Duration {
        let each = self.time_before_encoding.checked_div(self.files_encoded);
        let each = each.unwrap_or_default();
        let not_started = self
            .planned
            .files
            .saturating_sub(self.ended + self.active.len());
        let active = self.active.iter().filter(|file| file.is_yet_to_encode());
        active
            .map(|file| {
                if file.is_downloading() {
                    return each;
                }
                each.saturating_sub(now.saturating_sub(file.started))
            })
            .fold(
                each.saturating_mul(u32::try_from(not_started).unwrap_or(u32::MAX)),
                Duration::saturating_add,
            )
    }

    const fn tells_speed(&self, file: &ActiveFile) -> bool {
        file.was_downloaded || !self.has_downloads
    }

    fn active_encoded_bytes(&self) -> u64 {
        self.active.iter().map(ActiveFile::encoded_bytes).sum()
    }

    fn start(&mut self, path: PathBuf, size: u64, now: Duration) {
        self.started.get_or_insert(now);
        if let Some(index) = self.find(&path) {
            let file = &mut self.active[index];
            file.stage = None;
            file.was_downloaded = true;
            // The time that an image takes counts as a whole.
            if self.kind == Kind::Video {
                self.download_time += now.saturating_sub(file.started);
                self.downloaded_bytes += file.size;
                file.started = now;
            }
            return;
        }
        self.active.push(ActiveFile {
            path,
            size,
            stage: None,
            started: now,
            was_downloaded: false,
        });
        self.most_active = self.most_active.max(self.active.len());
    }

    fn move_on(&mut self, path: &Path, stage: Stage, now: Duration) {
        let Some(index) = self.find(path) else {
            return;
        };
        let file = &mut self.active[index];
        let was_yet_to_encode = file.is_yet_to_encode();
        file.stage = Some(stage);
        if was_yet_to_encode && !file.is_yet_to_encode() {
            let time_before = now.saturating_sub(file.started);
            file.started = now;
            if self.tells_speed(&self.active[index]) {
                self.files_encoded += 1;
                self.time_before_encoding += time_before;
            }
        }
    }

    fn end(&mut self, path: &Path, outcome: &Outcome, now: Duration) {
        let Some(index) = self.find(path) else {
            return;
        };
        let file = self.active.remove(index);
        let encoded_bytes = match (self.kind, outcome) {
            (_, Outcome::NotReached) => return,
            (_, Outcome::Skipped(_)) => 0,
            (Kind::Image, _) => file.size,
            (Kind::Video, _) => file.encoded_bytes(),
        };
        if encoded_bytes > 0 && self.tells_speed(&file) {
            self.encoded_bytes += encoded_bytes;
            self.encoding_time += now.saturating_sub(file.started);
        }
        self.ended += 1;
        self.ended_bytes += file.size;
        match outcome {
            Outcome::Converted {
                original_place,
                original_size,
                result_size,
                ..
            } => {
                self.are_originals_kept = *original_place == OriginalPlace::Kept;
                self.saved += original_size.saturating_sub(*result_size);
            }
            Outcome::Failed(_) => self.failed += 1,
            _ => {}
        }
    }

    fn find(&self, path: &Path) -> Option<usize> {
        self.active.iter().position(|file| file.path == path)
    }
}

#[derive(Debug)]
pub struct ActiveFile {
    pub path: PathBuf,
    pub stage: Option<Stage>,
    size: u64,
    /// When it started to be encoded, or started at all if it hasn't been yet or is an image. A video
    /// that had to be downloaded starts once it has been.
    started: Duration,
    was_downloaded: bool,
}

impl ActiveFile {
    const fn is_downloading(&self) -> bool {
        matches!(self.stage, Some(Stage::Downloading))
    }

    /// Images don't say, so it's true of them until they end.
    const fn is_yet_to_encode(&self) -> bool {
        matches!(
            self.stage,
            None | Some(Stage::Downloading | Stage::Sampling)
        )
    }

    fn encoded_bytes(&self) -> u64 {
        match self.stage {
            None | Some(Stage::Downloading | Stage::Sampling) => 0,
            Some(Stage::Checking) => self.size,
            Some(Stage::Encoding {
                encoded_frames,
                frames,
                ..
            }) => share(self.size, encoded_frames, frames),
        }
    }
}

/// Takes the share of a whole that a part is of a total, or none if there's no total.
pub fn share(whole: u64, part: u64, total: u64) -> u64 {
    let share = (u128::from(whole) * u128::from(part.min(total)))
        .checked_div(total.into())
        .unwrap_or_default();
    u64::try_from(share).unwrap_or(whole)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::FailedCheck;
    use crate::convert::Failure;
    use crate::plan::SkipReason;

    const VIDEO: &str = "a.mov";

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn a_file_counts_only_if_it_is_in_the_batch_and_whatever_its_outcome() {
        let batch = Tally {
            bytes: 100,
            files: 4,
        };
        let mut progress = Progress::new(batch, Tally::default(), &[]);
        progress.end(
            Path::new("skipped beforehand"),
            &Outcome::Skipped(SkipReason::Damaged),
            seconds(0),
        );
        for (name, outcome) in [
            ("no room", Outcome::Skipped(SkipReason::NoRoom)),
            (
                "dropped",
                Outcome::Dropped {
                    original_size: 10,
                    result_size: None,
                },
            ),
            (
                "failed",
                Outcome::Failed(Failure::Check(FailedCheck::OriginalCutShort)),
            ),
            ("not reached", Outcome::NotReached),
        ] {
            let path = Path::new(name);
            // One that's downloaded first starts twice.
            progress.start(Kind::Image, path.into(), 10, seconds(0));
            progress.move_on(path, Stage::Downloading, seconds(0));
            progress.start(Kind::Image, path.into(), 10, seconds(0));
            progress.end(path, &outcome, seconds(1));
        }

        let images = &progress.images;
        assert!(images.active.is_empty(), "{:?}", images.active);
        assert_eq!((images.ended, images.failed), (3, 1));
        assert_eq!((images.bytes_behind(), images.saved), (30, 0));
        assert!(!images.is_over());
    }

    #[test]
    fn the_time_for_images_counts_down_while_a_large_one_is_encoded() {
        let images = Tally {
            bytes: 200,
            files: 4,
        };
        let mut progress = Progress::new(images, Tally::default(), &[]);
        for (name, size) in [("small.jpg", 20), ("large.jpg", 100)] {
            progress.start(Kind::Image, name.into(), size, seconds(0));
        }
        let dropped = Outcome::Dropped {
            original_size: 20,
            result_size: None,
        };
        progress.end(Path::new("small.jpg"), &dropped, seconds(10));
        progress.start(Kind::Image, "next.jpg".into(), 20, seconds(10));

        // At 2 bytes a second each, the large one needs 40 more seconds. Meanwhile, the other two at
        // its side need 10 and 30.
        assert_eq!(progress.time_left(seconds(10)), Some(seconds(40)));
        assert_eq!(progress.time_left(seconds(15)), Some(seconds(35)));
    }

    #[test]
    fn images_to_download_give_a_time_only_once_one_of_them_has_ended() {
        let images = Tally {
            bytes: 400,
            files: 4,
        };
        let mut progress = Progress::new(images, Tally::default(), &[Kind::Image]);
        let dropped = Outcome::Dropped {
            original_size: 100,
            result_size: None,
        };
        let here = Path::new("here.jpg");
        progress.start(Kind::Image, here.into(), 100, seconds(0));
        progress.end(here, &dropped, seconds(10));
        assert_eq!(progress.time_left(seconds(10)), None);

        let away = Path::new("away.jpg");
        progress.start(Kind::Image, away.into(), 100, seconds(10));
        progress.move_on(away, Stage::Downloading, seconds(10));
        progress.start(Kind::Image, away.into(), 100, seconds(60));
        progress.end(away, &dropped, seconds(70));
        assert_eq!(progress.time_left(seconds(70)), Some(seconds(120)));

        let failed = Path::new("failed.jpg");
        progress.start(Kind::Image, failed.into(), 100, seconds(70));
        progress.move_on(failed, Stage::Downloading, seconds(70));
        let failure = Outcome::Failed(Failure::Check(FailedCheck::OriginalChanged));
        progress.end(failed, &failure, seconds(70));
        assert_eq!(progress.time_left(seconds(70)), Some(seconds(60)));
    }

    #[test]
    fn the_time_to_download_videos_goes_by_their_size() {
        let videos = Tally {
            bytes: 300,
            files: 2,
        };
        let mut progress = Progress::new(Tally::default(), videos, &[Kind::Video]);
        let video = Path::new(VIDEO);
        progress.start(Kind::Video, video.into(), 100, seconds(0));
        progress.move_on(video, Stage::Downloading, seconds(0));
        progress.start(Kind::Video, video.into(), 100, seconds(500));
        progress.move_on(video, Stage::Checking, seconds(500));

        // The other is twice as large, so it takes 1000 seconds to download, and 200 to encode.
        assert_eq!(progress.time_left(seconds(600)), Some(seconds(1200)));

        let dropped = Outcome::Dropped {
            original_size: 100,
            result_size: None,
        };
        progress.end(video, &dropped, seconds(600));
        progress.start(Kind::Video, "b.mov".into(), 200, seconds(600));
        progress.move_on(Path::new("b.mov"), Stage::Downloading, seconds(600));
        assert_eq!(progress.time_left(seconds(900)), Some(seconds(900)));
        // It takes longer than expected, but encoding it still comes after.
        assert_eq!(progress.time_left(seconds(2000)), Some(seconds(200)));
    }

    #[test]
    fn videos_give_a_time_once_one_has_encoded_for_long_enough_with_time_for_samples_to_come() {
        let videos = Tally {
            bytes: 400,
            files: 2,
        };
        let mut progress = Progress::new(Tally::default(), videos, &[]);
        let video = Path::new(VIDEO);
        let encoding = |encoded_frames| Stage::Encoding {
            encoded_frames,
            frames: 100,
            length: seconds(4),
        };
        progress.start(Kind::Video, video.into(), 200, seconds(0));
        progress.move_on(video, Stage::Sampling, seconds(0));
        assert_eq!(progress.time_left(seconds(500)), None);

        progress.move_on(video, encoding(0), seconds(1000));
        progress.move_on(video, encoding(50), seconds(1050));
        assert_eq!(progress.time_left(seconds(1050)), None);

        // A quarter of the batch in 100 seconds, and the other video needs its own 1000 first.
        assert_eq!(progress.time_left(seconds(1100)), Some(seconds(1300)));
    }

    #[test]
    fn the_run_takes_as_long_as_its_slower_batch() {
        let batch = Tally {
            bytes: 200,
            files: 2,
        };
        let mut progress = Progress::new(batch, batch, &[]);
        let photo = Path::new("a.jpg");
        progress.start(Kind::Image, photo.into(), 100, seconds(0));
        progress.end(
            photo,
            &Outcome::Dropped {
                original_size: 100,
                result_size: None,
            },
            seconds(10),
        );
        progress.start(Kind::Video, VIDEO.into(), 100, seconds(0));

        assert_eq!(progress.images.time_left(seconds(10)), Some(seconds(10)));
        assert_eq!(progress.time_left(seconds(10)), None);

        progress.move_on(Path::new(VIDEO), Stage::Checking, seconds(0));

        assert_eq!(progress.time_left(seconds(60)), Some(seconds(60)));
    }
}
