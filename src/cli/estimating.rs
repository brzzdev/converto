use super::ImageFormat;
use crate::estimate::{Estimates, Saving};
use crate::offer::Tally;
use crate::report::{bytes, files};
use crate::terminal::text::spinner;

pub const LITTLE_OR_NOTHING: &str = "saves little or nothing";

/// What there is to show of how much each format saves.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Estimating {
    /// Nothing if too little could be measured.
    Done(Option<Estimates>),
    Measuring {
        /// Goes up while it's drawn, to show that something is happening.
        frame: usize,
    },
}

/// What's shown beside a format.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Shown {
    LittleOrNothing,
    Measuring,
    Range { saving: String, size: String },
}

impl Shown {
    /// What to say about it once it's been chosen.
    pub fn saving(&self) -> Option<String> {
        match self {
            Self::LittleOrNothing => Some(LITTLE_OR_NOTHING.to_owned()),
            Self::Measuring => None,
            Self::Range { saving, .. } => Some(saving.clone()),
        }
    }
}

impl Estimating {
    pub fn beside(&self, format: ImageFormat) -> Option<Shown> {
        let estimates = match self {
            Self::Done(estimates) => estimates.as_ref()?,
            Self::Measuring { .. } => return Some(Shown::Measuring),
        };
        let about = if estimates.are_rough {
            "roughly"
        } else {
            "about"
        };
        Some(match estimates.saving(format)? {
            Saving::LittleOrNothing => Shown::LittleOrNothing,
            Saving::Range { percent, size } => Shown::Range {
                saving: format!("saves {} to {}%", percent.start(), percent.end()),
                size: match (*size.start(), *size.end()) {
                    (0, most) => {
                        let (number, unit) = rounded(most);
                        format!("under {number} {unit}")
                    }
                    (least, most) => format!("{about} {}", size_range(least, most)),
                },
            },
        })
    }

    /// Says how much to make of the estimates for some images.
    pub fn describe(&self, images: Tally) -> String {
        let estimates = match self {
            Self::Done(estimates) => estimates.as_ref(),
            Self::Measuring { frame } => {
                let what = if images.files == 1 {
                    "the image"
                } else {
                    "a few images"
                };
                return format!(
                    "{} Trying {what} to see how much each choice saves",
                    spinner(*frame)
                );
            }
        };
        let animations = estimates.map_or(Tally::default(), |estimates| estimates.animations);
        let still = Tally {
            bytes: images.bytes - animations.bytes,
            files: images.files - animations.files,
        };
        let left_out = files(animations.files, "animation");
        match estimates {
            None if still.files == 1 => {
                "This image takes too long to try, so there's no estimate.".to_owned()
            }
            None => "These images take too long to try, so there's no estimate.".to_owned(),
            Some(_) if still.files == 0 && animations.files == 1 => {
                "There's no estimate for the animation.".to_owned()
            }
            Some(_) if still.files == 0 => "There's no estimate for animations.".to_owned(),
            Some(estimates) if estimates.savings.is_empty() => {
                "The images that were tried save such different amounts that there's no estimate."
                    .to_owned()
            }
            Some(estimates) if estimates.are_rough => {
                let from = if still.files == 1 {
                    "only one image"
                } else {
                    "only a few images"
                };
                let left_out = match animations.files {
                    0 => String::new(),
                    _ => format!(", leaving out {left_out}"),
                };
                format!("A rough estimate, from {from}{left_out}.")
            }
            Some(_) => {
                let still = bytes(still.bytes);
                match animations.files {
                    0 => format!("The images take up {still} now."),
                    _ => format!("Leaving out {left_out}, the images take up {still} now."),
                }
            }
        }
    }
}

fn size_range(least: u64, most: u64) -> String {
    let (least, least_unit) = rounded(least);
    let (most, most_unit) = rounded(most);
    if least_unit == most_unit {
        format!("{least} to {most} {most_unit}")
    } else {
        format!("{least} {least_unit} to {most} {most_unit}")
    }
}

/// Rounds a size to two figures, and gives the number and its unit.
fn rounded(size: u64) -> (String, String) {
    let step = 10_u64.pow(size.checked_ilog10().unwrap_or(0).saturating_sub(1));
    let text = bytes((size + step / 2) / step * step);
    let (number, unit) = text.split_once(' ').expect("a size has a unit");
    let number = number.strip_suffix(".0").unwrap_or(number);
    (number.to_owned(), unit.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_range_has_two_figures_and_names_a_unit_once_if_both_share_it() {
        for (least, most, expected) in [
            (393_000_000, 648_000_000, "390 to 650 MB"),
            (996_000_000, 1_249_000_000, "1 to 1.2 GB"),
            (851_000_000, 1_250_000_000, "850 MB to 1.3 GB"),
            (12_345_678, 45_678, "12 MB to 46 kB"),
            (7, 85, "7 to 85 bytes"),
        ] {
            assert_eq!(size_range(least, most), expected);
        }
    }
}
