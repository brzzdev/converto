use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;

use crate::cli::ImageFormat;
use crate::offer::Tally;
use crate::random::Random;

/// Savings are shares of an original's size, counted in millionths.
const WHOLE: u64 = 1_000_000;
const PERCENT: u64 = WHOLE / 100;

/// How far an estimate may always be out, whatever the savings that were measured say.
const SMALLEST_MARGIN: u64 = 5 * PERCENT;
const ROUNDED_TO: u64 = 5 * PERCENT;
/// The most points between the ends of a range that still says something. One that's wider can't tell
/// a format that saves a lot from one that saves little.
const WIDEST: u64 = 40 * PERCENT;
/// The most that counts as little. A range as narrow as they come reaches no higher if it starts at 0.
const LITTLE: u64 = 10 * PERCENT;
/// Fewer measured files than this give only a rough estimate.
const FEWEST_FOR_CONFIDENCE: usize = 5;
/// Draws in a row that give no new file, after which the rest hold too few bytes to matter.
const MOST_REPEATS: usize = 10_000;

/// How much each format would save, going by some of the images.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Estimates {
    /// Those that were left out.
    pub animations: Tally,
    /// Whether too few files were measured to say more than roughly.
    pub are_rough: bool,
    /// Leaves out any format whose saving could be almost anything, and has none at all if there were
    /// only animations.
    pub savings: Vec<(ImageFormat, Saving)>,
}

impl Estimates {
    #[must_use]
    pub fn saving(&self, format: ImageFormat) -> Option<&Saving> {
        let mut savings = self.savings.iter();
        savings.find_map(|(measured, saving)| (*measured == format).then_some(saving))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Saving {
    LittleOrNothing,
    Range {
        percent: RangeInclusive<u64>,
        /// How many bytes the images would take up.
        size: RangeInclusive<u64>,
    },
}

impl Saving {
    /// Rounds a saving that may be out by a margin, on images of a size in all. Gives nothing if that
    /// leaves too wide a range to be useful.
    fn new(saving: u64, margin: u64, bytes: u64) -> Option<Self> {
        let margin = margin.max(SMALLEST_MARGIN);
        let rounded = |share: u64| (share + ROUNDED_TO / 2) / ROUNDED_TO * ROUNDED_TO;
        let least = rounded(saving.saturating_sub(margin));
        let most = rounded(saving + margin).min(WHOLE);
        if most - least > WIDEST {
            return None;
        }
        if least == 0 && most <= LITTLE {
            return Some(Self::LittleOrNothing);
        }
        let left_after = |saving| bytes_in_share(bytes, WHOLE - saving);
        Some(Self::Range {
            percent: least / PERCENT..=most / PERCENT,
            size: left_after(most)..=left_after(least),
        })
    }
}

/// What was measured of one file, for each format.
pub type Savings = Vec<u64>;

/// How much of a size some of it is.
#[must_use]
pub fn share(part: u64, size: u64) -> u64 {
    let share = u128::from(part) * u128::from(WHOLE) / u128::from(size.max(1));
    u64::try_from(share).unwrap_or(WHOLE)
}

fn bytes_in_share(bytes: u64, share: u64) -> u64 {
    let part = u128::from(bytes) * u128::from(share) / u128::from(WHOLE);
    u64::try_from(part).unwrap_or(u64::MAX)
}

/// Draws files at random in proportion to their sizes. A file can be drawn again.
pub struct Draws {
    drawn: Vec<usize>,
    /// Where each file ends if they're all laid end to end.
    ends: Vec<u64>,
    is_drawn: Vec<bool>,
    random: Random,
}

impl Draws {
    #[must_use]
    pub fn new(sizes: impl IntoIterator<Item = u64>, seed: u64) -> Self {
        let ends: Vec<_> = sizes
            .into_iter()
            .scan(0, |end, size| {
                *end += size;
                Some(*end)
            })
            .collect();
        Self {
            drawn: Vec::new(),
            is_drawn: vec![false; ends.len()],
            ends,
            random: Random(seed),
        }
    }

    /// Draws until a file comes up for the first time, and gives its index. Gives nothing once the
    /// rest hardly matter.
    pub fn next_new(&mut self) -> Option<usize> {
        if self.is_drawn.iter().all(|&is_drawn| is_drawn) {
            return None;
        }
        for _ in 0..MOST_REPEATS {
            let place = self.random.below(*self.ends.last()?);
            let file = self.ends.partition_point(|&end| end <= place);
            self.drawn.push(file);
            if !self.is_drawn[file] {
                self.is_drawn[file] = true;
                return Some(file);
            }
        }
        None
    }

    /// Estimates how much each format saves, given what was measured of some of the files that were
    /// drawn. Gives nothing if that's too little to go by.
    ///
    /// Leaving out only the files that took too long would lean towards the quick ones, so draws
    /// count only up to the first file that wasn't measured. If more files come after it than before,
    /// it was much slower than the rest, and those before it say too little about files like it.
    #[must_use]
    pub fn estimate(
        &self,
        formats: &[ImageFormat],
        measured: &BTreeMap<usize, Savings>,
    ) -> Option<Estimates> {
        let bytes = *self.ends.last()?;
        let counted: Vec<_> = self
            .drawn
            .iter()
            .map_while(|file| Some((file, measured.get(file)?)))
            .collect();
        let files: BTreeSet<_> = counted.iter().map(|(file, _)| file).collect();
        let files = files.len();
        let has_everything = files == self.ends.len();
        if files < 2 && !has_everything {
            return None;
        }
        let savings = formats.iter().enumerate().filter_map(|(number, &format)| {
            let (saving, margin) = if has_everything {
                let saved = measured.iter().map(|(&file, savings)| {
                    let start = file.checked_sub(1).map_or(0, |before| self.ends[before]);
                    bytes_in_share(self.ends[file] - start, savings[number])
                });
                (share(saved.sum(), bytes), 0)
            } else {
                let savings = counted.iter().map(|(_, savings)| savings[number]);
                mean_and_margin(&savings.collect::<Vec<_>>())
            };
            Some((format, Saving::new(saving, margin, bytes)?))
        });
        Some(Estimates {
            animations: Tally::default(),
            are_rough: files < FEWEST_FOR_CONFIDENCE || measured.len() - files > files,
            savings: savings.collect(),
        })
    }
}

/// Gives the average, and twice its standard error.
fn mean_and_margin(savings: &[u64]) -> (u64, u64) {
    let count = savings.len() as u64;
    let mean = savings.iter().sum::<u64>() / count.max(1);
    let squares: u64 = savings
        .iter()
        .map(|&saving| saving.abs_diff(mean).pow(2))
        .sum();
    let variance = squares / count.saturating_sub(1).max(1);
    (mean, 2 * (variance / count.max(1)).isqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(percent: RangeInclusive<u64>, size: RangeInclusive<u64>) -> Saving {
        Saving::Range { percent, size }
    }

    #[test]
    fn a_range_is_rounded_to_5_percent_and_left_out_if_it_is_too_wide() {
        for (saving, margin, expected) in [
            (80, 0, Some(range(75..=85, 150..=250))),
            (78, 1, Some(range(75..=85, 150..=250))),
            (77, 1, Some(range(70..=80, 200..=300))),
            (50, 12, Some(range(40..=60, 400..=600))),
            (96, 0, Some(range(90..=100, 0..=100))),
            (8, 0, Some(range(5..=15, 850..=950))),
            (7, 0, Some(Saving::LittleOrNothing)),
            (0, 0, Some(Saving::LittleOrNothing)),
            (12, 12, Some(range(0..=25, 750..=1000))),
            (50, 20, Some(range(30..=70, 300..=700))),
            (50, 23, None),
            (30, 29, None),
        ] {
            let range = Saving::new(saving * PERCENT, margin * PERCENT, 1000);
            assert_eq!(range, expected, "{saving} ± {margin}");
        }
    }

    #[test]
    fn a_few_large_files_count_for_as_much_as_they_hold() {
        const LARGE: usize = 10;
        const LARGE_SIZE: u64 = 9_000;
        const SMALL: usize = 1_000;
        // The large files hold 90% of the bytes, and save 80%. The small ones save nothing.
        let sizes = (0..LARGE + SMALL).map(|file| if file < LARGE { LARGE_SIZE } else { 10 });
        let formats = [ImageFormat::Jxl];
        for seed in 0..50 {
            let mut draws = Draws::new(sizes.clone(), seed);
            let measured: BTreeMap<_, _> = std::iter::from_fn(|| draws.next_new())
                .take(LARGE + 5)
                .map(|file| (file, vec![if file < LARGE { 800_000 } else { 0 }]))
                .collect();

            let estimates = draws.estimate(&formats, &measured).unwrap();

            let Some(Saving::Range { percent, .. }) = estimates.saving(ImageFormat::Jxl) else {
                panic!("nothing saved with seed {seed}");
            };
            assert!(percent.contains(&72), "{percent:?} with seed {seed}");
            assert!(!estimates.are_rough);
        }
    }

    #[test]
    fn a_large_file_that_took_too_long_leaves_no_confident_estimate_from_the_rest() {
        const LARGE: usize = 0;
        // The large file holds a quarter of the bytes.
        let sizes = (0..=30).map(|file| if file == LARGE { 100 } else { 10 });
        for seed in 0..50 {
            let mut draws = Draws::new(sizes.clone(), seed);
            let measured = std::iter::from_fn(|| draws.next_new())
                .filter(|&file| file != LARGE)
                .map(|file| (file, vec![WHOLE / 5]))
                .collect();

            let estimates = draws.estimate(&[ImageFormat::Jxl], &measured);

            assert!(
                estimates.is_none_or(|estimates| estimates.are_rough),
                "seed {seed}"
            );
        }
    }

    #[test]
    fn files_too_small_to_come_up_do_not_keep_the_draws_going() {
        let mut draws = Draws::new([1, u64::MAX / 2, 1], 0);

        assert_eq!(draws.next_new(), Some(1));
        assert_eq!(draws.next_new(), None);
    }

    #[test]
    fn a_folder_measured_whole_adds_up_and_too_little_gives_no_estimate() {
        let formats = [ImageFormat::Jxl];
        let mut draws = Draws::new([100, 900], 0);
        while draws.next_new().is_some() {}
        let one = BTreeMap::from([(0, vec![WHOLE / 2])]);
        let both = BTreeMap::from([(0, vec![WHOLE / 2]), (1, vec![0])]);
        assert_eq!(draws.estimate(&formats, &one), None);
        assert_eq!(draws.estimate(&formats, &BTreeMap::new()), None);

        let estimates = draws.estimate(&formats, &both).unwrap();

        assert!(estimates.are_rough);
        assert_eq!(
            estimates.saving(ImageFormat::Jxl),
            Some(&Saving::LittleOrNothing)
        );
        let mut draws = Draws::new([100], 0);
        assert_eq!(draws.next_new(), Some(0));
        let only = draws.estimate(&formats, &one).unwrap();
        assert_eq!(
            only.saving(ImageFormat::Jxl),
            Some(&range(45..=55, 45..=55))
        );
    }
}
