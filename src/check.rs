use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::scan::{Animation, Dimensions, Image};

mod video;

pub use video::{
    LAST_FRAME_TOLERANCE, PIXEL_FORMAT, SUBTITLE_TOLERANCE, SampleSizes, VideoFacts,
    sound_tolerance,
};

/// How well an original's format compresses, which sets its required saving.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Efficiency {
    Efficient,
    Ordinary,
}

impl Efficiency {
    #[must_use]
    pub const fn of(image: &Image) -> Self {
        match image {
            Image::Heic { .. } => Self::Efficient,
            _ => Self::Ordinary,
        }
    }

    const fn largest_percentage_of_original(self) -> u128 {
        match self {
            Self::Efficient => 50,
            Self::Ordinary => 90,
        }
    }

    pub(crate) fn largest_result(self, original_size: u64) -> u64 {
        let size = u128::from(original_size) * self.largest_percentage_of_original() / 100;
        u64::try_from(size).expect("a result is never allowed to be larger than its original")
    }
}

/// A result that reaches the required saving, but hasn't passed the other checks.
#[derive(Debug)]
pub struct Candidate {
    result: PathBuf,
}

impl Candidate {
    /// Gives nothing if the result falls short of the required saving.
    #[must_use]
    pub fn new(
        result: &Path,
        result_size: u64,
        original_size: u64,
        original: Efficiency,
    ) -> Option<Self> {
        let is_small_enough = result_size <= original.largest_result(original_size);
        is_small_enough.then(|| Self {
            result: result.to_owned(),
        })
    }

    pub fn check(self, facts: Facts) -> Result<Checked, FailedCheck> {
        if !facts.original_is_unchanged {
            return Err(FailedCheck::OriginalChanged);
        }
        if !facts.original_is_complete {
            return Err(FailedCheck::OriginalCutShort);
        }
        if let Some(reason) = facts.encoding_failure {
            return Err(FailedCheck::Encoding(reason));
        }
        let Some(result) = facts.result_dimensions.map_err(FailedCheck::Unreadable)? else {
            return Err(FailedCheck::Incomplete);
        };
        if result != facts.original_dimensions {
            return Err(FailedCheck::Dimensions {
                original: facts.original_dimensions,
                result,
            });
        }
        if facts.orientation == Likeness::Different {
            return Err(FailedCheck::Turned);
        }
        if facts.colours == Likeness::Different {
            return Err(FailedCheck::Colours);
        }
        if facts.pixels == Likeness::Different {
            return Err(FailedCheck::Pixels);
        }
        if facts.restored_jpeg == Likeness::Different {
            return Err(FailedCheck::Restoration);
        }
        if let Some(animations) = facts.animations {
            animations.check()?;
        }
        if !facts.has_added_xmp {
            return Err(FailedCheck::Iptc);
        }
        facts
            .attributes_copied
            .map_err(FailedCheck::AttributesNotCopied)?;
        Ok(Checked {
            result: self.result,
            result_checksum: facts.result_checksum,
        })
    }
}

/// How a result compares with what it should be. One that wasn't compared counts as the same.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Likeness {
    Different,
    Same,
}

impl Likeness {
    pub(crate) const fn of(is_same: bool) -> Self {
        if is_same { Self::Same } else { Self::Different }
    }
}

/// What was found out about an original and its result, with a reason for whatever went wrong.
#[derive(Clone, Debug)]
pub struct Facts {
    /// Nothing if the original isn't animated.
    pub animations: Option<Animations>,
    pub attributes_copied: Result<(), String>,
    /// Compared only if the original's pixels had to be converted first.
    pub colours: Likeness,
    pub encoding_failure: Option<String>,
    /// Whether the result has every field that was to be added to its XMP.
    pub has_added_xmp: bool,
    pub original_dimensions: Dimensions,
    pub original_is_complete: bool,
    pub original_is_unchanged: bool,
    /// How the result says to turn its pixels, compared with how they need to be.
    pub orientation: Likeness,
    /// Compared only for some lossless results.
    pub pixels: Likeness,
    /// Compared only for exact repacks.
    pub restored_jpeg: Likeness,
    /// Found before the result was read back.
    pub result_checksum: u64,
    /// Nothing if the result decoded without an error but had pixels missing.
    pub result_dimensions: Result<Option<Dimensions>, String>,
}

/// An original's animation and its result's, or nothing for one that couldn't be read as animated.
#[derive(Clone, Debug)]
pub struct Animations {
    pub original: Option<Animation>,
    pub result: Option<Animation>,
}

impl Animations {
    fn check(self) -> Result<(), FailedCheck> {
        let (Some(original), Some(result)) = (self.original, self.result) else {
            return Err(FailedCheck::Frames);
        };
        if !keeps_frames(&original.frames, &result.frames) {
            return Err(FailedCheck::Frames);
        }
        if result.plays != original.plays {
            return Err(FailedCheck::Repeats);
        }
        Ok(())
    }
}

/// Whether each frame of a result shows for as long as its original did. `gif2webp` joins a frame
/// that looks the same as the one before it onto that one, so a frame may stand for several.
fn keeps_frames(original: &[u32], result: &[u32]) -> bool {
    let is_animated = result.len() > 1;
    let mut originals = original.iter().map(|&shown| u64::from(shown));
    let all_match = result.iter().map(|&shown| u64::from(shown)).all(|shown| {
        let mut joined = 0;
        while joined < shown {
            let Some(next) = originals.next() else {
                return false;
            };
            joined += next;
        }
        shown > 0 && joined == shown
    });
    is_animated && all_match && originals.next().is_none()
}

/// A result that passed every check. Only this module can make one.
#[derive(Debug)]
pub struct Checked {
    result: PathBuf,
    result_checksum: u64,
}

impl Checked {
    #[must_use]
    pub fn result(&self) -> &Path {
        &self.result
    }

    #[must_use]
    pub const fn result_checksum(&self) -> u64 {
        self.result_checksum
    }
}

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum FailedCheck {
    #[error("its dates, permissions, or tags couldn't be copied: {0}")]
    AttributesNotCopied(String),
    #[error("the result's audio tracks aren't the same")]
    Audio,
    #[error("the result's chapters aren't the same")]
    Chapters,
    #[error("the result's colours or HDR details aren't the same")]
    Colours,
    #[error("the result's cover art or attached files aren't the same")]
    CoverArt,
    #[error(
        "the result is {} × {} pixels instead of {} × {}",
        result.width, result.height, original.width, original.height
    )]
    Dimensions {
        original: Dimensions,
        result: Dimensions,
    },
    #[error("the result doesn't have Dolby Vision data for every frame")]
    DolbyVision,
    #[error("the result doesn't last as long")]
    Duration,
    #[error("{0}")]
    Encoding(String),
    #[error("the result's frames don't match the original's")]
    Frames,
    #[error("the result has pixels missing")]
    Incomplete,
    #[error("the result is missing the caption or other details from the original's IPTC")]
    Iptc,
    #[error("the result's tracks aren't in the same languages")]
    Languages,
    #[error("the result couldn't be marked as lossless, so a later run could make it lossy")]
    Mark,
    #[error("it changed while it was being converted")]
    OriginalChanged,
    #[error("it's damaged: the end of the picture is missing")]
    OriginalCutShort,
    #[error("the result's pixels aren't the same, although it should be lossless")]
    Pixels,
    #[error("the result doesn't repeat as many times as the original")]
    Repeats,
    #[error(
        "the same JPEG can't be restored from the result, although it should be an exact repack"
    )]
    Restoration,
    #[error("the result's subtitles aren't the same")]
    Subtitles,
    #[error("the result has the wrong tracks")]
    Tracks,
    #[error("the result is turned or stretched differently")]
    Turned,
    #[error("the result couldn't be read back: {0}")]
    Unreadable(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Orientation;

    #[test]
    fn a_result_may_be_at_most_90_percent_of_its_original_or_half_of_an_efficient_one() {
        let is_enough = |result_size, original| {
            Candidate::new(Path::new("photo.jxl"), result_size, 1000, original).is_some()
        };

        assert!(is_enough(900, Efficiency::Ordinary));
        assert!(!is_enough(901, Efficiency::Ordinary));
        assert!(is_enough(500, Efficiency::Efficient));
        assert!(!is_enough(501, Efficiency::Efficient));
    }

    #[test]
    fn any_doubt_fails_a_result() {
        let size = Dimensions {
            height: 2,
            width: 3,
        };
        let animation = Animation {
            frames: vec![100, 50, 70],
            plays: 1,
        };
        let sound = Facts {
            animations: Some(Animations {
                original: Some(animation.clone()),
                result: Some(animation.clone()),
            }),
            attributes_copied: Ok(()),
            colours: Likeness::Same,
            encoding_failure: None,
            has_added_xmp: true,
            original_dimensions: size,
            original_is_complete: true,
            original_is_unchanged: true,
            orientation: Likeness::Same,
            pixels: Likeness::Same,
            restored_jpeg: Likeness::Same,
            result_checksum: 0,
            result_dimensions: Ok(Some(size)),
        };
        let check = |facts| {
            let result = Path::new("photo.jxl");
            let candidate = Candidate::new(result, 1, 10, Efficiency::Ordinary).unwrap();
            candidate.check(facts).is_ok()
        };
        let animated = |result| Facts {
            animations: Some(Animations {
                original: Some(animation.clone()),
                result,
            }),
            ..sound.clone()
        };
        let frames = |frames: &[u32]| {
            animated(Some(Animation {
                frames: frames.to_vec(),
                ..animation.clone()
            }))
        };
        assert!(check(sound.clone()));
        assert!(check(frames(&[150, 70])), "identical frames may be joined");

        for doubtful in [
            animated(None),
            animated(Some(Animation {
                plays: 0,
                ..animation.clone()
            })),
            frames(&[]),
            frames(&[220]),
            frames(&[100, 0, 50, 70]),
            frames(&[100, 50]),
            frames(&[100, 50, 70, 70]),
            frames(&[100, 120, 70]),
            frames(&[110, 110]),
            Facts {
                attributes_copied: Err("the disk is full".to_owned()),
                ..sound.clone()
            },
            Facts {
                colours: Likeness::Different,
                ..sound.clone()
            },
            Facts {
                encoding_failure: Some("an attempt failed".to_owned()),
                ..sound.clone()
            },
            Facts {
                has_added_xmp: false,
                ..sound.clone()
            },
            Facts {
                original_is_complete: false,
                ..sound.clone()
            },
            Facts {
                original_is_unchanged: false,
                ..sound.clone()
            },
            Facts {
                result_dimensions: Err("it's truncated".to_owned()),
                ..sound.clone()
            },
            Facts {
                result_dimensions: Ok(None),
                ..sound.clone()
            },
            Facts {
                result_dimensions: Ok(Some(size.displayed(Orientation::QUARTER_TURN))),
                ..sound.clone()
            },
        ] {
            assert!(!check(doubtful.clone()), "{doubtful:?}");
        }
    }
}
