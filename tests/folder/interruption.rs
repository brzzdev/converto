use std::env;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{self, Child, Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, WaitOptions, kill_process, waitpid};

#[cfg(target_os = "macos")]
use crate::files::text;
use crate::files::{DETAILED, Folder};
use crate::videos::{CLIP, H264};

const CHOICES: &str = "--images jxl --videos h265 --originals keep --mode fast";
const ENCODERS: [&str; 2] = ["cjxl", "ffmpeg"];
const LONGEST_WAIT: Duration = Duration::from_secs(60);
const PHOTOS: [&str; 3] = ["Holiday/1.png", "Holiday/2.png", "Holiday/3.png"];

/// A run of the finished program on photos and a video, killed with its encoders if a test ends
/// before it does. The encoders don't end by themselves until they're let through.
struct Run {
    child: Child,
    folder: Folder,
    originals: Vec<(PathBuf, Vec<u8>)>,
}

impl Run {
    /// Starts a run, and waits until it's encoding both a photo and the video.
    fn start(launcher: &[&str]) -> Self {
        let folder = Folder::new();
        let h264: Vec<_> = H264.split(' ').collect();
        let originals = PHOTOS.map(|photo| folder.png(DETAILED, photo));
        let originals = originals
            .into_iter()
            .chain([folder.generate(CLIP, &h264, "Holiday/clip.mp4")])
            .map(|path| (path.clone(), fs::read(path).unwrap()))
            .collect();
        let path = hold_encoders(&folder);
        let screen = File::create(folder.path("screen")).unwrap();

        let program = [launcher, &[env!("CARGO_BIN_EXE_converto")]].concat();
        let child = Command::new(program[0])
            .args(&program[1..])
            .arg(folder.path("Holiday"))
            .args(CHOICES.split(' '))
            .env("PATH", path)
            // Bash takes its options from this, and would end the watcher at its first failure.
            .env("SHELLOPTS", "errexit")
            // A process whose whole group is orphaned, as it may be in CI, can't be paused.
            .process_group(0)
            .stderr(screen.try_clone().unwrap())
            .stdout(screen)
            .spawn()
            .unwrap();
        let run = Self {
            child,
            folder,
            originals,
        };
        for encoder in ENCODERS {
            let started = run.folder.path(&format!("{encoder} started"));
            wait_until("each encoder starts", || started.exists());
        }
        run
    }

    fn id(&self) -> Pid {
        Pid::from_child(&self.child)
    }

    fn send(&self, signal: Signal) {
        kill_process(self.id(), signal).unwrap();
    }

    fn pause(&self) {
        self.send(Signal::TSTP);
        let how = WaitOptions::UNTRACED | WaitOptions::NOHANG;
        wait_until("the run pauses", || {
            let changed = waitpid(Some(self.id()), how).unwrap();
            changed.is_some_and(|(_, status)| status.stopped())
        });
    }

    fn let_encoders_through(&self) {
        fs::remove_file(self.folder.path("hold")).unwrap();
    }

    fn end(&mut self) -> ExitStatus {
        let mut ended = None;
        wait_until("the run ends", || {
            ended = self.child.try_wait().unwrap();
            ended.is_some()
        });
        ended.unwrap()
    }

    /// Finds every encoder that the run has started.
    fn encoders(&self) -> Vec<Pid> {
        fs::read_dir(self.folder.path("encoders"))
            .unwrap()
            .map(|entry| {
                let id = entry.unwrap().file_name();
                Pid::from_raw(id.to_str().unwrap().parse().unwrap()).unwrap()
            })
            .collect()
    }

    fn screen(&self) -> String {
        fs::read_to_string(self.folder.path("screen")).unwrap()
    }

    fn assert_originals_untouched(&self) {
        for (path, original) in &self.originals {
            let bytes = fs::read(path).unwrap();
            assert!(bytes == *original, "{} changed", path.display());
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let folder = self.folder.0.path().to_str().unwrap();
        for encoder in self.encoders() {
            // Another program may have been given the ID of an encoder that has ended.
            if command(encoder).contains(folder) {
                let _ = kill_process(encoder, Signal::KILL);
            }
        }
    }
}

/// Puts encoders first on the path that, for a result, note their process ID, start it, and wait to be
/// let through, or for the tests to end, before they become the real ones.
fn hold_encoders(folder: &Folder) -> String {
    let path = env::var("PATH").unwrap();
    let tools = folder.path("tools");
    fs::create_dir(folder.path("encoders")).unwrap();
    fs::create_dir(&tools).unwrap();
    File::create(folder.path("hold")).unwrap();
    for encoder in ENCODERS {
        let real = env::split_paths(&path)
            .map(|place| place.join(encoder))
            .find(|place| place.is_file())
            .expect("every encoder is installed");
        let script = format!(
            r#"#!/bin/sh
for arg in "$@"; do
  case $arg in */.converto/*) result=$arg ;; esac
done
if [ -n "$result" ] && [ -e '{folder}/hold' ]; then
  echo partial > "$result"
  : > '{folder}/encoders/'$$
  : > '{folder}/{encoder} started'
  while [ -e '{folder}/hold' ] && kill -0 {tests}; do sleep 0.05 & wait; done
fi
exec '{real}' "$@"
"#,
            folder = folder.0.path().display(),
            real = real.display(),
            tests = process::id(),
        );
        fs::write(tools.join(encoder), script).unwrap();
        fs::set_permissions(tools.join(encoder), Permissions::from_mode(0o755)).unwrap();
    }
    format!("{}:{path}", tools.display())
}

fn wait_until(event: &str, mut happened: impl FnMut() -> bool) {
    let start = Instant::now();
    while !happened() {
        assert!(start.elapsed() < LONGEST_WAIT, "waited too long: {event}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait_until_ended(processes: &[Pid]) {
    wait_until("every process ends", || {
        processes
            .iter()
            .all(|&id| matches!(state(id), None | Some('Z')))
    });
}

/// Gives the letter that `ps` shows, or nothing once the process is gone.
#[cfg(target_os = "macos")]
fn state(process: Pid) -> Option<char> {
    let id = process.as_raw_nonzero().to_string();
    let ps = Command::new("ps").args(["-o", "stat=", "-p", &id]).output();
    text(&ps.unwrap().stdout).chars().next()
}

#[cfg(target_os = "linux")]
fn state(process: Pid) -> Option<char> {
    let stat = fs::read_to_string(format!("/proc/{}/stat", process.as_raw_nonzero()));
    stat.ok()?.rsplit(") ").next()?.chars().next()
}

#[cfg(target_os = "macos")]
fn command(process: Pid) -> String {
    let id = process.as_raw_nonzero().to_string();
    let show = ["-ww", "-o", "command=", "-p", &id];
    let ps = Command::new("ps").args(show).output().unwrap();
    text(&ps.stdout).to_string()
}

#[cfg(target_os = "linux")]
fn command(process: Pid) -> String {
    let command = fs::read(format!("/proc/{}/cmdline", process.as_raw_nonzero()));
    String::from_utf8_lossy(&command.unwrap_or_default()).into_owned()
}

#[cfg(target_os = "macos")]
fn keep_awake_helper(run: &Run) -> Pid {
    let id = run.id().as_raw_nonzero().to_string();
    let find = ["-P", &id, "-f", "^/usr/bin/caffeinate -i -w "];
    let found = Command::new("pgrep").args(find).output().unwrap();
    let helper = text(&found.stdout).trim().parse().unwrap();
    Pid::from_raw(helper).unwrap()
}

#[test]
fn a_force_kill_leaves_no_encoder_running_even_if_the_run_is_paused() {
    // Whatever adopts the encoders decides whether Linux continues them once converto has died. It
    // doesn't for a parent in the same terminal session, such as the shell of a container.
    #[cfg(target_os = "linux")]
    rustix::process::set_child_subreaper(Some(rustix::process::getpid())).unwrap();

    for is_paused in [false, true] {
        let mut run = Run::start(&[]);
        #[cfg(target_os = "macos")]
        let keep_awake_helper = keep_awake_helper(&run);
        if is_paused {
            run.pause();
        }

        run.send(Signal::KILL);

        assert_eq!(run.end().signal(), Some(9));
        wait_until_ended(&run.encoders());
        #[cfg(target_os = "macos")]
        wait_until_ended(&[keep_awake_helper]);
        run.assert_originals_untouched();
    }
}

#[test]
fn an_interrupted_run_tidies_up_and_ends_through_the_same_signal() {
    for (signal, cause) in [
        (Signal::HUP, Some("the terminal was closed")),
        (Signal::INT, None),
        (Signal::TERM, Some("asked to quit")),
    ] {
        let mut run = Run::start(&[]);

        run.send(signal);

        assert_eq!(run.end().signal(), Some(signal.as_raw()));
        wait_until_ended(&run.encoders());
        run.assert_originals_untouched();
        assert!(!run.folder.path("Holiday (converted)").exists());
        let screen = run.screen();
        assert!(screen.contains("0 failed, 0 skipped, 4 not reached"));
        assert!(screen.contains("Run converto on this folder again"));
        let given = ["the terminal was closed", "asked to quit"]
            .into_iter()
            .find(|cause| screen.contains(cause));
        assert_eq!(given, cause, "{screen}");
    }
}

#[test]
fn a_paused_run_stops_its_encoders_until_it_continues() {
    let mut run = Run::start(&[]);

    run.pause();

    wait_until("every encoder is paused", || {
        let states: Vec<_> = run.encoders().into_iter().map(state).collect();
        states.iter().all(|&state| state == Some('T'))
    });

    run.send(Signal::CONT);
    run.let_encoders_through();

    assert_eq!(run.end().code(), Some(0), "{}", run.screen());
    assert!(run.screen().contains("4 converted"));
}

#[test]
fn a_run_told_to_outlive_its_terminal_does() {
    let mut run = Run::start(&["nohup"]);

    run.send(Signal::HUP);
    run.let_encoders_through();

    assert_eq!(run.end().code(), Some(0), "{}", run.screen());
    assert!(run.screen().contains("4 converted"));
}
