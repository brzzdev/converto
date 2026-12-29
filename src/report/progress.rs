use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::convert::{Outcome, Stage};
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
    pub const fn new(images: Tally, videos: Tally) -> Self {
        Self {
            images: BatchProgress::new(Kind::Image, images),
            videos: BatchProgress::new(Kind::Video, videos),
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
    pub ended: usize,
    pub failed: usize,
    pub kind: Kind,
    pub planned: Tally,
    pub saved: u64,
    /// How much of the files that have ended was encoded. A file can end without being encoded in
    /// full, which says nothing about how long the rest will take.
    encoded_bytes: u64,
    /// How long those files took, added up even if they were encoded at the same time.
    encoding_time: Duration,
    ended_bytes: u64,
    /// The most files that have been active at once.
    most_active: usize,
    started: Option<Duration>,
    /// How long videos took before they were encoded, such as to try samples.
    time_before_encoding: Duration,
}

impl BatchProgress {
    const fn new(kind: Kind, planned: Tally) -> Self {
        Self {
            active: Vec::new(),
            encoded_bytes: 0,
            encoding_time: Duration::ZERO,
            ended: 0,
            ended_bytes: 0,
            failed: 0,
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
        let before_encoding = match self.active.first() {
            Some(file) if self.is_yet_to_encode(file) => now.saturating_sub(file.started),
            _ => Duration::ZERO,
        };
        let spent = now
            .saturating_sub(self.started?)
            .saturating_sub(self.time_before_encoding + before_encoding);
        let encoded = u128::from(self.encoded_bytes + self.active_encoded_bytes());
        if spent < VIDEOS_SETTLE || encoded == 0 {
            return None;
        }
        let left = u128::from(self.planned.bytes.saturating_sub(self.bytes_behind()));
        let left = spent.as_millis() * left / encoded;
        u64::try_from(left).ok().map(Duration::from_millis)
    }

    fn active_encoded_bytes(&self) -> u64 {
        self.active.iter().map(ActiveFile::encoded_bytes).sum()
    }

    fn is_yet_to_encode(&self, file: &ActiveFile) -> bool {
        self.kind == Kind::Video && matches!(file.stage, None | Some(Stage::Sampling))
    }

    fn start(&mut self, path: PathBuf, size: u64, now: Duration) {
        self.started.get_or_insert(now);
        self.active.push(ActiveFile {
            path,
            size,
            stage: None,
            started: now,
        });
        self.most_active = self.most_active.max(self.active.len());
    }

    fn move_on(&mut self, path: &Path, stage: Stage, now: Duration) {
        let Some(index) = self.find(path) else {
            return;
        };
        let was_yet_to_encode = self.is_yet_to_encode(&self.active[index]);
        self.active[index].stage = Some(stage);
        if was_yet_to_encode && !self.is_yet_to_encode(&self.active[index]) {
            self.time_before_encoding += now.saturating_sub(self.active[index].started);
        }
    }

    fn end(&mut self, path: &Path, outcome: &Outcome, now: Duration) {
        let Some(index) = self.find(path) else {
            return;
        };
        let file = self.active.remove(index);
        if self.is_yet_to_encode(&file) {
            self.time_before_encoding += now.saturating_sub(file.started);
        }
        let encoded_bytes = match (self.kind, outcome) {
            (_, Outcome::NotReached) => return,
            (_, Outcome::Skipped(_)) => 0,
            (Kind::Image, _) => file.size,
            (Kind::Video, _) => file.encoded_bytes(),
        };
        if encoded_bytes > 0 {
            self.encoded_bytes += encoded_bytes;
            self.encoding_time += now.saturating_sub(file.started);
        }
        self.ended += 1;
        self.ended_bytes += file.size;
        match outcome {
            Outcome::Converted {
                original_size,
                result_size,
                ..
            } => self.saved += original_size.saturating_sub(*result_size),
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
    started: Duration,
}

impl ActiveFile {
    fn encoded_bytes(&self) -> u64 {
        match self.stage {
            None | Some(Stage::Sampling) => 0,
            Some(Stage::Checking) => self.size,
            Some(Stage::Encoding { length, position }) => {
                share_of_time(self.size, position, length)
            }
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

pub fn share_of_time(whole: u64, position: Duration, length: Duration) -> u64 {
    let milliseconds = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
    share(whole, milliseconds(position), milliseconds(length))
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
        let mut progress = Progress::new(batch, Tally::default());
        progress.end(
            Path::new("skipped beforehand"),
            &Outcome::Skipped(SkipReason::Damaged),
            seconds(0),
        );
        for (name, outcome) in [
            ("no room", Outcome::Skipped(SkipReason::NoRoom)),
            ("dropped", Outcome::Dropped { original_size: 10 }),
            (
                "failed",
                Outcome::Failed(Failure::Check(FailedCheck::OriginalCutShort)),
            ),
            ("not reached", Outcome::NotReached),
        ] {
            let path = Path::new(name);
            progress.start(Kind::Image, path.into(), 10, seconds(0));
            progress.end(path, &outcome, seconds(1));
        }

        let images = &progress.images;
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
        let mut progress = Progress::new(images, Tally::default());
        for (name, size) in [("small.jpg", 20), ("large.jpg", 100)] {
            progress.start(Kind::Image, name.into(), size, seconds(0));
        }
        let dropped = Outcome::Dropped { original_size: 20 };
        progress.end(Path::new("small.jpg"), &dropped, seconds(10));
        progress.start(Kind::Image, "next.jpg".into(), 20, seconds(10));

        // At 2 bytes a second each, the large one needs 40 more seconds. Meanwhile, the other two at
        // its side need 10 and 30.
        assert_eq!(progress.time_left(seconds(10)), Some(seconds(40)));
        assert_eq!(progress.time_left(seconds(15)), Some(seconds(35)));
    }

    #[test]
    fn a_video_gives_a_time_once_it_has_encoded_for_long_enough_leaving_out_its_samples() {
        let videos = Tally {
            bytes: 400,
            files: 2,
        };
        let mut progress = Progress::new(Tally::default(), videos);
        let video = Path::new(VIDEO);
        let encoding = |position| Stage::Encoding {
            length: seconds(100),
            position: seconds(position),
        };
        progress.start(Kind::Video, video.into(), 200, seconds(0));
        progress.move_on(video, Stage::Sampling, seconds(0));
        assert_eq!(progress.time_left(seconds(500)), None);

        progress.move_on(video, encoding(0), seconds(1000));
        progress.move_on(video, encoding(50), seconds(1050));
        assert_eq!(progress.time_left(seconds(1050)), None);

        // A quarter of the batch in 100 seconds.
        assert_eq!(progress.time_left(seconds(1100)), Some(seconds(300)));
    }

    #[test]
    fn the_run_takes_as_long_as_its_slower_batch() {
        let batch = Tally {
            bytes: 200,
            files: 2,
        };
        let mut progress = Progress::new(batch, batch);
        let photo = Path::new("a.jpg");
        progress.start(Kind::Image, photo.into(), 100, seconds(0));
        progress.end(photo, &Outcome::Dropped { original_size: 100 }, seconds(10));
        progress.start(Kind::Video, VIDEO.into(), 100, seconds(0));

        assert_eq!(progress.images.time_left(seconds(10)), Some(seconds(10)));
        assert_eq!(progress.time_left(seconds(10)), None);

        progress.move_on(Path::new(VIDEO), Stage::Checking, seconds(0));

        assert_eq!(progress.time_left(seconds(60)), Some(seconds(60)));
    }
}
