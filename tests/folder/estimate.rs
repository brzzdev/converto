use std::fs;
use std::io;
use std::ops::ControlFlow;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use clap::Parser;
use converto::cli::{Choices, Cli, Flags, ImageFormat};
use converto::estimate::{Estimates, Saving};
use converto::exec::{Ending, Exec, Installed, Interruption, Stop};
use converto::measure::{Candidate, Sampling, measure};
use converto::memory::Memory;
use converto::offer::{Choose, Offer};
use converto::replace::SystemTrash;
use converto::run::{RunError, run};
use converto::scan::{Contents, ImageGroup, Scanned, Subfolders, Target};
use rustix::process::Pid;

use super::converto;
use super::interruption::{LONGEST_WAIT, wait_until_ended};
use crate::files::{DETAILED, FLAT, Folder, text};
use crate::lettering::LETTERING;

const SEED: u64 = 51;

/// Asks for an estimate before it lets the run start.
struct Estimating<'a> {
    choices: Choices,
    estimates: Option<Estimates>,
    stop: &'a Stop,
}

impl Choose for &mut Estimating<'_> {
    fn flags(&self) -> Flags {
        self.choices.into()
    }

    fn choose(&mut self, offer: &Offer) -> Result<Option<Choices>, RunError> {
        self.estimates =
            (offer.estimate_images)(ImageGroup::Others, &[ImageFormat::Jxl], SEED, self.stop);
        let is_interrupted = offer.exec.interruption().is_some();
        Ok((!is_interrupted).then_some(self.choices))
    }
}

/// Runs the real tools, except for those that measure. Each of those starts another that never ends
/// by itself, and says its ID.
struct NeverMeasured {
    installed: Installed,
    started: Sender<Pid>,
}

impl Exec for NeverMeasured {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        self.installed.run(command, on_output)
    }

    fn run_with_input(
        &self,
        _: Command,
        input: &[u8],
        stop: &Stop,
        _: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        let mut command = Command::new("sh");
        command.args(["-c", "tail -f /dev/null & echo $!; wait"]);
        let said = &mut |id: &[u8]| {
            let id = text(id).trim().parse().unwrap();
            self.started.send(Pid::from_raw(id).unwrap()).unwrap();
            ControlFlow::Continue(())
        };
        self.installed.run_with_input(command, input, stop, said)
    }

    fn kill_running(&self) {
        self.installed.kill_running();
    }

    fn interrupt(&self, interruption: Interruption) {
        self.installed.interrupt(interruption);
    }

    fn interruption(&self) -> Option<Interruption> {
        self.installed.interruption()
    }
}

fn run_after_estimating(exec: &impl Exec, target: &Path, stop: &Stop) -> Option<Estimates> {
    let target = target.to_str().unwrap();
    let flags = "--only images --images jxl --originals keep --mode fast";
    let cli = Cli::try_parse_from(["converto", target].into_iter().chain(flags.split(' ')));
    let mut estimating = Estimating {
        choices: cli.unwrap().choices().unwrap(),
        estimates: None,
        stop,
    };
    let trash = SystemTrash::new(Arc::default(), None, None);
    let (events, _received) = mpsc::channel();
    run(
        exec,
        &trash,
        Path::new(target),
        None,
        Memory::of_this_computer(),
        &mut estimating,
        &events,
    )
    .unwrap();
    estimating.estimates
}

pub fn measure_within(
    limit: Duration,
    exec: &impl Exec,
    formats: &[ImageFormat],
    folder: &Path,
) -> Option<Estimates> {
    let target = Target::find(folder, None).unwrap();
    let Scanned::Folder(folder) = target.scan(Subfolders::Included).unwrap() else {
        panic!("it isn't a folder");
    };
    let candidates = folder.files.into_iter().map(|file| match file.contents {
        Contents::Image(image) => Candidate {
            formats: formats.to_vec(),
            image,
            path: file.path,
            size: file.stamp.size,
        },
        other => panic!("{other:?}"),
    });
    let sampling = Sampling {
        files_at_once: 2,
        limit,
        seed: SEED,
    };
    let candidates: Vec<_> = candidates.collect();
    measure(exec, &candidates, formats, sampling, &Stop::default())
}

#[test]
fn an_estimate_holds_what_the_run_then_saves() {
    let folder = Folder::new();
    // Only parts of it are tried, and any part is much like the rest.
    let large = format!("{DETAILED},tile=8x8");
    let as_jpeg = ["-frames:v", "1", "-q:v", "2"];
    folder.generate(&large, &as_jpeg, "Holiday/large.jpg");
    folder.png(DETAILED, "Holiday/small.png");
    folder.png(FLAT, "Holiday/small flat.png");
    folder.jpeg("2", "Holiday/photo.jpg");
    folder.jpeg("31", "Holiday/shrunk already.jpg");
    // Saves something only if repeated shapes are stored once, which an older `cjxl` isn't asked to do.
    folder.png(LETTERING, "Screenshots/letters.png");

    for name in ["Holiday", "Screenshots"] {
        let originals = folder.path(name);
        let estimates = measure_within(
            LONGEST_WAIT,
            &Installed::default(),
            &[ImageFormat::Jxl],
            &originals,
        );
        converto(&originals);

        let results = folder.path(&format!("{name} (converted)"));
        let (mut before, mut after) = (0, 0);
        for original in fs::read_dir(&originals).unwrap() {
            let original = original.unwrap().path();
            let size = original.metadata().unwrap().len();
            let result = original.with_extension("jxl");
            let result = results.join(result.file_name().unwrap());
            before += size;
            after += fs::metadata(result).map_or(size, |result| result.len());
        }
        let saved = 100 - after * 100 / before;
        let estimates = estimates.unwrap();
        match estimates.saving(ImageFormat::Jxl) {
            Some(Saving::Range { percent, size }) => {
                assert!(percent.contains(&saved), "{saved}% isn't in {percent:?}");
                assert!(size.contains(&after), "{after} isn't in {size:?}");
            }
            Some(Saving::LittleOrNothing) if name == "Screenshots" => assert_eq!(saved, 0),
            _ => panic!("{estimates:?}"),
        }
    }
}

#[test]
fn measuring_can_be_cut_short_without_leaving_a_tool_behind_or_holding_up_the_run() {
    let cut_short = |interruption: Option<Interruption>| {
        let folder = Folder::new();
        folder.png(DETAILED, "Holiday/beach.png");
        let (started, starts) = mpsc::channel();
        let exec = NeverMeasured {
            installed: Installed::default(),
            started,
        };
        let (exec, stop) = (&exec, &Stop::default());
        let (estimates, tool) = thread::scope(|scope| {
            let cutting = scope.spawn(move || {
                let tool = starts.recv().unwrap();
                match interruption {
                    Some(interruption) => exec.interrupt(interruption),
                    None => stop.cut_short(),
                }
                tool
            });
            let estimates = run_after_estimating(exec, &folder.path("Holiday"), stop);
            (estimates, cutting.join().unwrap())
        });
        assert_eq!(estimates, None);
        wait_until_ended(&[tool]);
        folder.path("Holiday (converted)/beach.jxl").exists()
    };

    let has_run = cut_short(None);
    assert!(has_run);
    let has_run = cut_short(Some(Interruption::CtrlC));
    assert!(!has_run);
}

#[test]
fn measuring_ends_once_its_time_is_up() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let (started, _starts) = mpsc::channel();
    let exec = NeverMeasured {
        installed: Installed::default(),
        started,
    };

    let estimates = measure_within(
        Duration::from_millis(100),
        &exec,
        &[ImageFormat::Jxl],
        &folder.path("Holiday"),
    );

    assert_eq!(estimates, None);
}
