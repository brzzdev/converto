use std::env;
use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::ops::ControlFlow;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::ffmpeg::Still;
use super::pam::Cutter;
pub use super::pam::Tiles;
use super::{Tool, ToolFailure, conclude, ffmpeg, gif, heif, jxl, webp};
use crate::cli::ImageFormat;
use crate::exec::{Exec, Stop};
use crate::plan::becomes_webp;
use crate::random::Random;
use crate::scan::Image;

/// Runs tools on originals and parts of them, with every result held in memory.
pub struct Sampler<'a, E> {
    pub exec: &'a E,
    pub stop: &'a Stop,
}

/// What a tool is given.
#[derive(Clone, Copy)]
pub enum Sample<'a> {
    InMemory(&'a [u8]),
    Original(&'a Path),
}

impl<'a> Sample<'a> {
    /// Gives the name that tools know it by, and what to put on their standard input.
    pub(super) fn name_and_input(self) -> (&'a Path, &'a [u8]) {
        match self {
            Self::InMemory(contents) => (Path::new("-"), contents),
            Self::Original(path) => (path, &[]),
        }
    }
}

/// What reads an original that no decoder does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reader {
    Cjxl,
    Cwebp,
}

impl Reader {
    /// Finds one that's sure to be installed if the tools for some formats are.
    #[must_use]
    pub fn for_formats(image: &Image, formats: &[ImageFormat]) -> Self {
        if formats.iter().all(|&format| becomes_webp(image, format)) {
            Self::Cwebp
        } else {
            Self::Cjxl
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Encoding {
    Gif(gif::Encoding),
    Jxl(jxl::Encoding),
    Webp(webp::Encoding),
}

impl Encoding {
    /// The encodings that a result in a format is the smallest of.
    #[must_use]
    pub fn candidates(image: &Image, format: ImageFormat) -> Vec<Self> {
        if !becomes_webp(image, format) {
            let candidates = jxl::Encoding::candidates(image, format).iter();
            return candidates.copied().map(Self::Jxl).collect();
        }
        if matches!(image, Image::Gif { .. }) {
            let candidates = gif::Encoding::candidates(format).iter();
            return candidates.copied().map(Self::Gif).collect();
        }
        webp::Encoding::CANDIDATES.map(Self::Webp).to_vec()
    }

    /// The encoding that may turn out smaller still, going by the sizes of the first ones.
    #[must_use]
    pub fn worth_adding(image: &Image, sizes: &[(Self, u64)]) -> Option<Self> {
        let sizes: Vec<_> = sizes
            .iter()
            .filter_map(|&(encoding, size)| match encoding {
                Self::Jxl(encoding) => Some((encoding, size)),
                Self::Gif(_) | Self::Webp(_) => None,
            })
            .collect();
        jxl::Encoding::worth_adding(image, &sizes).map(Self::Jxl)
    }

    /// Whether it depends on a whole original, rather than only on its pixels.
    #[must_use]
    pub const fn needs_original(self) -> bool {
        matches!(self, Self::Gif(_) | Self::Jxl(jxl::Encoding::ExactRepack))
    }
}

impl<E: Exec> Sampler<'_, E> {
    /// Decodes pixels, and keeps enough of them to stand for the rest.
    pub fn cut_tiles(
        &self,
        image: &Image,
        pixels: Sample<'_>,
        reader: Reader,
        random: Random,
    ) -> Result<Tiles, ToolFailure> {
        let mut cutter = Cutter::new(random);
        let on_pam = &mut |bytes: &[u8]| cutter.add(bytes);
        let tool = match image {
            Image::JpegXl { .. } => {
                jxl::decode_sample(self, pixels, on_pam)?;
                Tool::Djxl
            }
            Image::Bmp { has_opacity, .. } => {
                let still = Still::Bmp {
                    has_opacity: *has_opacity,
                };
                ffmpeg::decode_sample(self, still, pixels, on_pam)?;
                Tool::Ffmpeg
            }
            Image::Tiff { .. } => {
                ffmpeg::decode_sample(self, Still::Tiff, pixels, on_pam)?;
                Tool::Ffmpeg
            }
            Image::WebP { .. } => {
                webp::decode_sample(self, pixels, on_pam)?;
                Tool::Dwebp
            }
            _ if reader == Reader::Cwebp => {
                let webp = webp::encode_quickly(self, pixels)?;
                webp::decode_sample(self, Sample::InMemory(&webp), on_pam)?;
                Tool::Dwebp
            }
            _ => {
                let jxl = jxl::encode_quickly(self, pixels)?;
                jxl::decode_sample(self, Sample::InMemory(&jxl), on_pam)?;
                Tool::Djxl
            }
        };
        cutter.finish().ok_or_else(|| ToolFailure::Failed {
            errors: "it left out some pixels".to_owned(),
            tool,
        })
    }

    /// Finds how large a sample would be, without keeping the result.
    pub fn encoded_size(&self, encoding: Encoding, sample: Sample<'_>) -> Result<u64, ToolFailure> {
        let mut size = 0;
        let count = &mut |bytes: &[u8]| size += bytes.len() as u64;
        match encoding {
            Encoding::Gif(encoding) => gif::encode_sample(self, encoding, sample, count)?,
            Encoding::Jxl(encoding) => jxl::encode_sample(self, encoding, sample, count)?,
            Encoding::Webp(encoding) => webp::encode_sample(self, encoding, sample, count)?,
        }
        Ok(size)
    }

    /// Decodes a HEIC to a PNG.
    pub fn decode_heic(&self, original: &Path, stdout: &PngStdout) -> Result<Vec<u8>, ToolFailure> {
        let mut png = Vec::new();
        self.run(
            Tool::HeifDec,
            heif::decoding_to_png(original, &stdout.link),
            &[],
            &mut |bytes| png.extend_from_slice(bytes),
        )?;
        Ok(png)
    }

    pub(super) fn run(
        &self,
        tool: Tool,
        command: Command,
        input: &[u8],
        on_output: &mut dyn FnMut(&[u8]),
    ) -> Result<(), ToolFailure> {
        let on_output = &mut |bytes: &[u8]| {
            on_output(bytes);
            ControlFlow::Continue(())
        };
        let ending = self
            .exec
            .run_with_input(command, input, self.stop, on_output);
        conclude(tool, ending).map(drop)
    }
}

/// Another name for a tool's standard output. `heif-dec` writes only to a path that ends in a format's
/// extension.
pub struct PngStdout {
    /// Can't be written to, because `heif-dec` would put numbered files beside the link if there are
    /// several pictures.
    folder: PathBuf,
    link: PathBuf,
}

impl PngStdout {
    pub fn new() -> io::Result<Self> {
        static NUMBER: AtomicUsize = AtomicUsize::new(0);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let folder = env::temp_dir().join(format!("converto-{}-{number}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&folder)?;
        let link = folder.join("stdout.png");
        let stdout = Self { folder, link };
        symlink("/dev/stdout", &stdout.link)?;
        fs::set_permissions(&stdout.folder, Permissions::from_mode(0o500))?;
        Ok(stdout)
    }
}

impl Drop for PngStdout {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.folder, Permissions::from_mode(0o700));
        let _ = fs::remove_file(&self.link);
        let _ = fs::remove_dir(&self.folder);
    }
}
