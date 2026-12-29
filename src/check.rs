use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::scan::Dimensions;

const LARGEST_PERCENTAGE_OF_ORIGINAL: u128 = 90;

/// A result that reaches the required saving, but hasn't passed the other checks.
#[derive(Debug)]
pub struct Candidate {
    result: PathBuf,
}

impl Candidate {
    /// Gives nothing if the result falls short of the required saving.
    #[must_use]
    pub fn new(result: &Path, result_size: u64, original_size: u64) -> Option<Self> {
        let is_small_enough = u128::from(result_size) * 100
            <= u128::from(original_size) * LARGEST_PERCENTAGE_OF_ORIGINAL;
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
        facts
            .attributes_copied
            .map_err(FailedCheck::AttributesNotCopied)?;
        Ok(Checked {
            result: self.result,
        })
    }
}

/// What was found out about an original and its result, with a reason for whatever went wrong.
#[derive(Clone, Debug)]
pub struct Facts {
    pub attributes_copied: Result<(), String>,
    pub encoding_failure: Option<String>,
    pub original_dimensions: Dimensions,
    pub original_is_complete: bool,
    pub original_is_unchanged: bool,
    /// Nothing if the result decoded without an error but had pixels missing.
    pub result_dimensions: Result<Option<Dimensions>, String>,
}

/// A result that passed every check. Only this module can make one.
#[derive(Debug)]
pub struct Checked {
    result: PathBuf,
}

impl Checked {
    #[must_use]
    pub fn result(&self) -> &Path {
        &self.result
    }
}

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum FailedCheck {
    #[error("its dates, permissions, or tags couldn't be copied: {0}")]
    AttributesNotCopied(String),
    #[error(
        "the result is {} × {} pixels instead of {} × {}",
        result.width, result.height, original.width, original.height
    )]
    Dimensions {
        original: Dimensions,
        result: Dimensions,
    },
    #[error("{0}")]
    Encoding(String),
    #[error("the result has pixels missing")]
    Incomplete,
    #[error("it changed while it was being converted")]
    OriginalChanged,
    #[error("it's damaged: the end of the picture is missing")]
    OriginalCutShort,
    #[error("the result couldn't be read back: {0}")]
    Unreadable(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_may_be_at_most_90_percent_of_its_original() {
        let result = Path::new("photo.jxl");

        assert!(Candidate::new(result, 900, 1000).is_some());
        assert!(Candidate::new(result, 901, 1000).is_none());
    }

    #[test]
    fn any_doubt_fails_a_result() {
        let size = Dimensions {
            height: 2,
            width: 3,
        };
        let sound = Facts {
            attributes_copied: Ok(()),
            encoding_failure: None,
            original_dimensions: size,
            original_is_complete: true,
            original_is_unchanged: true,
            result_dimensions: Ok(Some(size)),
        };
        let check = |facts| {
            let candidate = Candidate::new(Path::new("photo.jxl"), 1, 10).unwrap();
            candidate.check(facts).is_ok()
        };
        assert!(check(sound.clone()));

        for doubtful in [
            Facts {
                attributes_copied: Err("the disk is full".to_owned()),
                ..sound.clone()
            },
            Facts {
                encoding_failure: Some("an attempt failed".to_owned()),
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
                result_dimensions: Ok(Some(Dimensions {
                    height: 3,
                    width: 2,
                })),
                ..sound.clone()
            },
        ] {
            assert!(!check(doubtful.clone()), "{doubtful:?}");
        }
    }
}
