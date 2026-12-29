use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Cursor, ErrorKind};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use crate::check::Efficiency;
use crate::cli::ImageFormat;
use crate::estimate::{Draws, Estimates, Savings, share};
use crate::exec::{Exec, Stop};
use crate::offer::Tally;
use crate::plan::SkipReason;
use crate::random::Random;
use crate::scan::{self, Image, JxlReading, Unread};
use crate::tools::pam::Converter;
use crate::tools::sample::{Encoding, PngStdout, Reader, Sample, Sampler, Tiles};
use crate::tools::{Tool, ToolFailure, jxl};

/// How long to spend on an estimate that someone waits for.
pub const LONGEST: Duration = Duration::from_secs(5);

/// An image that some of the formats would convert.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Candidate {
    /// The formats that would convert it. It stays as it is with the others.
    pub formats: Vec<ImageFormat>,
    pub image: Image,
    pub path: PathBuf,
    pub size: u64,
}

/// How to go about measuring.
#[derive(Clone, Copy, Debug)]
pub struct Sampling {
    pub files_at_once: usize,
    pub limit: Duration,
    /// Decides which files are drawn, and which parts of them are measured.
    pub seed: u64,
}

/// Estimates how much formats save on the images of one run, and measures them only once unless that
/// was cut short.
pub struct Estimator<'a, E> {
    candidates: Vec<Candidate>,
    exec: &'a E,
    files_at_once: usize,
    kept: Mutex<Option<Kept>>,
}

struct Kept {
    estimates: Option<Estimates>,
    formats: Vec<ImageFormat>,
}

impl<'a, E: Exec> Estimator<'a, E> {
    #[must_use]
    pub const fn new(exec: &'a E, files_at_once: usize, candidates: Vec<Candidate>) -> Self {
        Self {
            candidates,
            exec,
            files_at_once,
            kept: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn candidates(&self) -> &[Candidate] {
        &self.candidates
    }

    /// Gives nothing if too little could be measured.
    pub fn estimate(&self, formats: &[ImageFormat], seed: u64, stop: &Stop) -> Option<Estimates> {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kept) = &*kept
            && formats.iter().all(|format| kept.formats.contains(format))
        {
            return kept.estimates.clone();
        }
        let sampling = Sampling {
            files_at_once: self.files_at_once,
            limit: LONGEST,
            seed,
        };
        let estimates = measure(self.exec, &self.candidates, formats, sampling, stop);
        if !stop.was_cut_short() {
            *kept = Some(Kept {
                estimates: estimates.clone(),
                formats: formats.to_vec(),
            });
        }
        estimates
    }
}

/// Estimates how much each format saves on some images, by encoding parts of those drawn at random
/// until it's stopped, its time is up, or the rest hardly matter. Leaves out animations. Every tool
/// has ended by the time it returns. Gives nothing if it measured too little.
pub fn measure(
    exec: &impl Exec,
    candidates: &[Candidate],
    formats: &[ImageFormat],
    sampling: Sampling,
    stop: &Stop,
) -> Option<Estimates> {
    let (animations, still): (Vec<_>, Vec<_>) = candidates
        .iter()
        .partition(|candidate| candidate.image.is_animated_gif());
    let animations = Tally {
        bytes: animations.iter().map(|animation| animation.size).sum(),
        files: animations.len(),
    };
    if still.is_empty() {
        return (animations.files > 0).then(|| Estimates {
            animations,
            are_rough: false,
            savings: Vec::new(),
        });
    }

    let sizes = still.iter().map(|candidate| candidate.size);
    let progress = Mutex::new(Progress {
        draws: Draws::new(sizes, sampling.seed),
        measured: BTreeMap::new(),
        working: sampling.files_at_once,
    });
    let has_heic = still
        .iter()
        .any(|candidate| matches!(candidate.image, Image::Heic { .. }));
    let measurer = Measurer {
        finds_patches_cheaply: formats.contains(&ImageFormat::Jxl)
            && jxl::finds_patches_cheaply(exec),
        formats,
        png_stdout: has_heic.then(PngStdout::new).and_then(Result::ok),
        sampler: Sampler { exec, stop },
    };
    thread::scope(|scope| {
        for _ in 0..sampling.files_at_once {
            scope.spawn(|| {
                while let Some(file) = next(&progress, stop) {
                    let Ok(savings) =
                        measurer.measure(still[file], sampling.seed.wrapping_add(file as u64))
                    else {
                        break;
                    };
                    lock(&progress).measured.insert(file, savings);
                }
                let mut progress = lock(&progress);
                progress.working -= 1;
                if progress.working == 0 {
                    stop.finish();
                }
            });
        }
        stop.finish_within(sampling.limit);
        exec.kill_running();
    });
    let Progress {
        draws, measured, ..
    } = progress
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    let estimates = draws.estimate(formats, &measured)?;
    Some(Estimates {
        animations,
        ..estimates
    })
}

struct Progress {
    draws: Draws,
    measured: BTreeMap<usize, Savings>,
    /// How many threads are still measuring.
    working: usize,
}

fn lock(progress: &Mutex<Progress>) -> MutexGuard<'_, Progress> {
    progress.lock().unwrap_or_else(PoisonError::into_inner)
}

fn next(progress: &Mutex<Progress>, stop: &Stop) -> Option<usize> {
    if stop.is_stopped() {
        return None;
    }
    lock(progress).draws.next_new()
}

/// Why a file wasn't measured, rather than found to save nothing.
struct Unfinished;

struct Measurer<'a, E> {
    /// Whether the installed `cjxl` does.
    finds_patches_cheaply: bool,
    formats: &'a [ImageFormat],
    /// Only there if some image is a HEIC, and it could be created.
    png_stdout: Option<PngStdout>,
    sampler: Sampler<'a, E>,
}

impl<E: Exec> Measurer<'_, E> {
    fn measure(&self, candidate: &Candidate, seed: u64) -> Result<Savings, Unfinished> {
        let stays_as_it_is = vec![0; self.formats.len()];
        // Reading one that has moved to the cloud since the scan would download it.
        if !matches!(Unread::check(&candidate.path), Ok(None)) {
            return Ok(stays_as_it_is);
        }
        let extra = match candidate.image {
            Image::Jpeg { .. } => scan::jpeg_extra(&candidate.path),
            _ => Ok(None),
        };
        let Ok(extra) = extra else {
            return Ok(stays_as_it_is);
        };
        let formats = self.formats.iter().copied();
        let formats: Vec<_> = formats
            .filter(|format| {
                let skipped = extra.and_then(|extra| SkipReason::for_extra(extra, *format));
                candidate.formats.contains(format) && skipped.is_none()
            })
            .collect();
        let mut subject = Subject {
            candidate,
            measurer: self,
            pixels: Pixels::NotDecoded,
            reader: Reader::for_formats(&candidate.image, &formats),
            seed,
            sizes: Vec::new(),
        };
        let savings = self.formats.iter().map(|format| {
            if !formats.contains(format) {
                return Ok(0);
            }
            let mut sizes = Vec::new();
            for encoding in Encoding::candidates(&candidate.image, *format) {
                let size = subject.size_of(encoding)?;
                sizes.extend(size.map(|size| (encoding, size)));
            }
            if self.finds_patches_cheaply
                && let Some(encoding) = Encoding::worth_adding(&candidate.image, *format, &sizes)
            {
                let size = subject.size_of(encoding)?;
                sizes.extend(size.map(|size| (encoding, size)));
            }
            let smallest = sizes.into_iter().map(|(_, size)| size).min();
            let largest = Efficiency::of(&candidate.image).largest_result(candidate.size);
            let kept = smallest.filter(|&size| size <= largest);
            Ok(kept.map_or(0, |size| share(candidate.size - size, candidate.size)))
        });
        savings.collect()
    }
}

/// An image that's being measured, with what's known of it so far.
struct Subject<'a, E> {
    candidate: &'a Candidate,
    measurer: &'a Measurer<'a, E>,
    pixels: Pixels,
    reader: Reader,
    /// Decides where its tiles are.
    seed: u64,
    /// Formats can share an encoding.
    sizes: Vec<(Encoding, Option<u64>)>,
}

enum Pixels {
    Decoded {
        metadata_size: u64,
        tiles: Tiles,
    },
    NotDecoded,
    /// The tools can't read them.
    Refused,
}

impl<E: Exec> Subject<'_, E> {
    /// Finds about how large a result would be, or nothing if there wouldn't be one.
    fn size_of(&mut self, encoding: Encoding) -> Result<Option<u64>, Unfinished> {
        let mut sizes = self.sizes.iter();
        if let Some((_, size)) = sizes.find(|(measured, _)| *measured == encoding) {
            return Ok(*size);
        }
        let size = if encoding.needs_original() {
            let original = Sample::Original(&self.candidate.path);
            unless_refused(self.measurer.sampler.encoded_size(encoding, original))?
        } else {
            self.size_from_tiles(encoding)?
        };
        self.sizes.push((encoding, size));
        Ok(size)
    }

    fn size_from_tiles(&mut self, encoding: Encoding) -> Result<Option<u64>, Unfinished> {
        if matches!(self.pixels, Pixels::NotDecoded) {
            self.pixels = unless_refused(self.decode())?.unwrap_or(Pixels::Refused);
        }
        let is_webp = matches!(encoding, Encoding::Webp(_));
        // `cwebp` reads some originals that `cjxl` refuses.
        if is_webp && self.reader == Reader::Cjxl && matches!(self.pixels, Pixels::Refused) {
            self.reader = Reader::Cwebp;
            self.pixels = unless_refused(self.decode())?.unwrap_or(Pixels::Refused);
        }
        if !is_webp && self.reader == Reader::Cwebp {
            return Ok(None);
        }
        let Pixels::Decoded {
            metadata_size,
            tiles,
        } = &self.pixels
        else {
            return Ok(None);
        };
        let new_converter = || match self.candidate.image {
            Image::Png {
                jxl_reading: JxlReading::Misread { curve, .. },
                ..
            } if !is_webp => Some(Converter::new(Some(curve), Vec::new())),
            image if !is_webp && image.is_unseen_in_jxl() => Some(Converter::new(None, Vec::new())),
            _ => None,
        };
        let mut size = 0;
        for pam in &tiles.pams {
            let converted = new_converter().map(|mut converter| {
                let written = converter.add(pam).and_then(|()| converter.finish());
                let whole = written.expect("writing to memory doesn't fail");
                whole.expect("a tile has every pixel")
            });
            let tile = Sample::InMemory(converted.as_ref().unwrap_or(pam));
            let tile = self.measurer.sampler.encoded_size(encoding, tile);
            let Some(tile) = unless_refused(tile)? else {
                return Ok(None);
            };
            size += tile;
        }
        Ok(Some(
            size * tiles.pixels_in_all / tiles.pixels.max(1) + metadata_size,
        ))
    }

    fn decode(&self) -> Result<Pixels, ToolFailure> {
        let Candidate { image, path, .. } = self.candidate;
        let Measurer {
            png_stdout,
            sampler,
            ..
        } = self.measurer;
        let decoded;
        let (pixels, metadata_size) = if matches!(image, Image::Heic { .. }) {
            let Some(png_stdout) = png_stdout else {
                return Err(ToolFailure::NotRun {
                    source: ErrorKind::NotFound.into(),
                    tool: Tool::HeifDec,
                });
            };
            decoded = sampler.decode_heic(path, png_stdout)?;
            let metadata_size = scan::metadata_size(&mut Cursor::new(&decoded), image);
            (Sample::InMemory(&decoded), metadata_size)
        } else {
            let metadata_size = File::open(path)
                .and_then(|file| scan::metadata_size(&mut BufReader::new(file), image));
            let copy = match image {
                Image::Png { .. } => scan::png_for_jxl(path, *image),
                _ => Ok(None),
            };
            let pixels = match copy {
                Ok(Some(png)) => {
                    decoded = png;
                    Sample::InMemory(&decoded)
                }
                Ok(None) => Sample::Original(path),
                Err(_) => return Ok(Pixels::Refused),
            };
            (pixels, metadata_size)
        };
        let Ok(metadata_size) = metadata_size else {
            return Ok(Pixels::Refused);
        };
        Ok(Pixels::Decoded {
            metadata_size,
            tiles: sampler.cut_tiles(image, pixels, self.reader, Random(self.seed))?,
        })
    }
}

/// Tells a tool that can't use a file from one that didn't get to its end.
fn unless_refused<T>(result: Result<T, ToolFailure>) -> Result<Option<T>, Unfinished> {
    match result {
        Err(
            ToolFailure::DamagedOriginal
            | ToolFailure::Failed { .. }
            | ToolFailure::Unreadable { .. },
        ) => Ok(None),
        Err(ToolFailure::NotRun { .. } | ToolFailure::Stopped { .. }) => Err(Unfinished),
        Ok(value) => Ok(Some(value)),
    }
}
