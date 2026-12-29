use std::ffi::OsString;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::cli::Choices;
use crate::scan::{Contents, Extension, Image, Ink, Motion, ScannedFile};

const JPEG_XL_EXTENSION: &str = "jxl";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Step {
    Convert(Conversion),
    Skip(SkipReason),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Conversion {
    pub image: Image,
    pub original: ScannedFile,
    pub result: PathBuf,
}

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum SkipReason {
    #[error("it's animated, and the animation would be lost")]
    Animated,
    #[error("it's a CMYK JPEG, which cjxl can't read")]
    Cmyk,
    #[error("it's damaged")]
    Damaged,
    #[error("it's an image, and this run only converts videos")]
    ImagesLeftOut,
    #[error("“{}” is already there", .0.display())]
    ResultExists(PathBuf),
    #[error("its extension isn't a common one for images or videos")]
    UnfamiliarExtension,
    #[error("converto can't convert this kind of file")]
    Unsupported,
}

pub fn plan(file: ScannedFile, choices: Choices, exists: impl Fn(&Path) -> bool) -> Step {
    let image = match convertible_image(&file, choices) {
        Ok(image) => image,
        Err(reason) => return Step::Skip(reason),
    };

    let result = kept_beside(&file.path, JPEG_XL_EXTENSION);
    if exists(&result) {
        let name = result.file_name().unwrap_or_default().into();
        return Step::Skip(SkipReason::ResultExists(name));
    }
    Step::Convert(Conversion {
        image,
        original: file,
        result,
    })
}

fn convertible_image(file: &ScannedFile, choices: Choices) -> Result<Image, SkipReason> {
    if file.contents == Contents::Unsupported {
        return Err(SkipReason::Unsupported);
    }
    if choices.images.is_none() {
        return Err(SkipReason::ImagesLeftOut);
    }
    if file.extension == Extension::Unfamiliar {
        return Err(SkipReason::UnfamiliarExtension);
    }
    match file.contents {
        Contents::Damaged => Err(SkipReason::Damaged),
        Contents::Image(Image::Jpeg { ink: Ink::Cmyk, .. }) => Err(SkipReason::Cmyk),
        Contents::Image(Image::Png {
            motion: Motion::Animated,
            ..
        }) => Err(SkipReason::Animated),
        Contents::Image(image) => Ok(image),
        Contents::Unsupported => Err(SkipReason::Unsupported),
    }
}

/// Where a single file's result goes when its original is kept: `clip (converted).mp4`.
fn kept_beside(original: &Path, extension: &str) -> PathBuf {
    let mut name = OsString::from(original.file_stem().unwrap_or_default());
    name.push(" (converted).");
    name.push(extension);
    original.with_file_name(name)
}
