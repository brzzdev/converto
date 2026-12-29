use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::check::{Candidate, Facts, FailedCheck};
use crate::exec::Exec;
use crate::plan::{Conversion, SkipReason};
use crate::replace::{self, Unfinished, WorkFolder};
use crate::scan::{self, Image, Stamp};
use crate::tools::ToolFailure;
use crate::tools::jxl::{self, Encoding};

#[derive(Debug)]
pub enum Outcome {
    Converted {
        original_size: u64,
        result: PathBuf,
        result_size: u64,
    },
    Dropped {
        original_size: u64,
    },
    Failed(Failure),
    Skipped(SkipReason),
}

#[derive(Debug, Error)]
pub enum Failure {
    #[error(transparent)]
    Check(#[from] FailedCheck),
    #[error("a file couldn't be read or written: {0}")]
    File(#[from] io::Error),
    #[error("the result couldn't be put in place: {0}")]
    NotPutInPlace(io::Error),
    #[error(transparent)]
    Tool(#[from] ToolFailure),
}

pub fn convert(exec: &impl Exec, conversion: Conversion, work_folder: &WorkFolder) -> Outcome {
    encode_and_check(exec, conversion, work_folder).unwrap_or_else(Outcome::Failed)
}

fn encode_and_check(
    exec: &impl Exec,
    conversion: Conversion,
    work_folder: &WorkFolder,
) -> Result<Outcome, Failure> {
    let Conversion {
        image,
        original,
        result: destination,
    } = conversion;
    // It may have been moved there since the scan.
    if scan::is_only_in_cloud(&original.path)? {
        return Ok(Outcome::Skipped(SkipReason::OnlyInCloud));
    }
    let encoded = encode_smallest(exec, &image, &original.path, work_folder)?;
    let result = encoded.file.path();
    let Some(candidate) = Candidate::new(result, encoded.size, original.stamp.size) else {
        return Ok(Outcome::Dropped {
            original_size: original.stamp.size,
        });
    };

    let result_dimensions = jxl::decode(exec, result).map_err(|failure| failure.to_string());
    let original_is_complete = match image {
        Image::Jpeg { .. } => scan::jpeg_reaches_end_marker(&original.path)?,
        Image::Png { .. } => true,
    };
    let attributes_copied =
        replace::copy_attributes(&original.path, result).map_err(|error| error.to_string());
    let facts = Facts {
        attributes_copied,
        encoding_failure: encoded.other_failure.map(|failure| failure.to_string()),
        original_dimensions: image.dimensions(),
        original_is_complete,
        original_is_unchanged: Stamp::read(&original.path)? == original.stamp,
        result_dimensions,
    };
    let checked = candidate.check(facts)?;

    replace::put_in_place(&checked, &original.path, &destination)
        .map_err(Failure::NotPutInPlace)?;
    Ok(Outcome::Converted {
        original_size: original.stamp.size,
        result: destination,
        result_size: encoded.size,
    })
}

struct Encoded {
    file: Unfinished,
    /// Why another encoding of the same original failed, if it shouldn't have.
    other_failure: Option<ToolFailure>,
    size: u64,
}

fn encode_smallest(
    exec: &impl Exec,
    image: &Image,
    original: &Path,
    work_folder: &WorkFolder,
) -> Result<Encoded, Failure> {
    let mut smallest: Option<(Unfinished, u64)> = None;
    let mut other_failure = None;
    for encoding in Encoding::candidates(image) {
        let file = work_folder.create_unfinished()?;
        if let Err(failure) = jxl::encode(exec, encoding, original, file.path()) {
            if !encoding.may_be_refused() {
                other_failure = Some(failure);
            }
            continue;
        }
        let size = fs::metadata(file.path())?.len();
        if smallest.as_ref().is_none_or(|(_, other)| size < *other) {
            smallest = Some((file, size));
        }
    }

    let Some((file, size)) = smallest else {
        let failure = other_failure.expect("one candidate is never excused for being refused");
        return Err(failure.into());
    };
    Ok(Encoded {
        file,
        other_failure,
        size,
    })
}
