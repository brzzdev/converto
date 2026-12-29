use std::fs::{self, File};
#[cfg(target_os = "macos")]
use std::mem::MaybeUninit;
use std::os::unix::fs::symlink;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{self, Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, WaitOptions, getpid, kill_process, waitpid};

use super::path_with_tools_after;
#[cfg(target_os = "macos")]
use super::space::take_up;
#[cfg(target_os = "macos")]
use crate::disk::Disk;
#[cfg(target_os = "macos")]
use crate::files::text;
use crate::files::{DETAILED, Folder};
#[cfg(target_os = "macos")]
use crate::tools::output_of;
use crate::tools::read;
use crate::videos::{CLIP, H264};

const CHOICES: &str = "--images jxl --videos h265 --originals keep";
const ENCODERS: [&str; 2] = ["cjxl", "ffmpeg"];
#[cfg(target_os = "macos")]
const UTILITY: i32 = 20;
pub const LONGEST_WAIT: Duration = Duration::from_secs(60);
const PHOTOS: [&str; 3] = ["1.png", "2.png", "3.png"];

/// A run of the finished program on photos and a video, killed with its encoders if a test ends
/// before it does. The encoders don't end by themselves until they're let through.
pub struct Run {
    child: Child,
    pub folder: Folder,
    /// The name and contents of each.
    originals: Vec<(String, Vec<u8>)>,
    target: PathBuf,
}

impl Run {
    /// Starts a run, and waits until it's encoding both a photo and the video.
    fn start(launcher: &[&str], mode: &str) -> Self {
        let folder = Folder::new();
        let screen = File::create(folder.path("screen")).unwrap();
        Self::start_showing_on(screen.try_clone().unwrap(), screen, folder, launcher, mode)
    }

    /// Starts a run that writes to files or a terminal.
    pub fn start_showing_on(
        output: File,
        progress: File,
        folder: Folder,
        launcher: &[&str],
        mode: &str,
    ) -> Self {
        let target = folder.path("Holiday");
        fs::create_dir(&target).unwrap();
        Self::start_with(target, folder, launcher, mode, output, progress)
    }

    /// Starts a run on an empty folder, with a folder for everything else that the run needs.
    #[cfg(target_os = "macos")]
    fn start_on(target: PathBuf, folder: Folder, launcher: &[&str], mode: &str) -> Self {
        let screen = File::create(folder.path("screen")).unwrap();
        let output = screen.try_clone().unwrap();
        Self::start_with(target, folder, launcher, mode, output, screen)
    }

    fn start_with(
        target: PathBuf,
        folder: Folder,
        launcher: &[&str],
        mode: &str,
        output: File,
        progress: File,
    ) -> Self {
        let photo = fs::read(folder.png(DETAILED, "original.png")).unwrap();
        let h264: Vec<_> = H264.split(' ').collect();
        let video = fs::read(folder.generate(CLIP, &h264, "original.mp4")).unwrap();
        let originals: Vec<_> = PHOTOS
            .map(|name| (name.to_owned(), photo.clone()))
            .into_iter()
            .chain([("clip.mp4".to_owned(), video)])
            .collect();
        for (name, contents) in &originals {
            fs::write(target.join(name), contents).unwrap();
        }
        let path = hold_encoders(&folder);

        let program = [launcher, &[env!("CARGO_BIN_EXE_converto")]].concat();
        let mut command = Command::new(program[0]);
        command
            .args(&program[1..])
            .arg(&target)
            .args(CHOICES.split(' '))
            .args(["--mode", mode])
            .env("PATH", path)
            // Bash takes its options from this, and would end the watcher at its first failure.
            .env("SHELLOPTS", "errexit")
            .env("TERM", "xterm")
            // A process whose whole group is orphaned, as it may be in CI, can't be paused.
            .process_group(0)
            .stdin(Stdio::null())
            .stderr(progress)
            .stdout(output);
        // A shell script that starts the tests with `&` makes them ignore Ctrl+C.
        // SAFETY: `signal` can be called between `fork` and `exec`.
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        let run = Self {
            child: command.spawn().unwrap(),
            folder,
            originals,
            target,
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

    pub fn send(&self, signal: Signal) {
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

    pub fn let_encoders_through(&self) {
        fs::remove_file(self.folder.path("hold")).unwrap();
    }

    pub fn end(&mut self) -> ExitStatus {
        self.end_while(|| {})
    }

    pub fn end_while(&mut self, mut meanwhile: impl FnMut()) -> ExitStatus {
        let mut ended = None;
        wait_until("the run ends", || {
            meanwhile();
            ended = self.child.try_wait().unwrap();
            ended.is_some()
        });
        ended.unwrap()
    }

    /// Finds every encoder that the run has started.
    fn encoders(&self) -> Vec<Pid> {
        encoders_held(&self.folder)
    }

    pub fn screen(&self) -> String {
        fs::read_to_string(self.folder.path("screen")).unwrap()
    }

    fn assert_originals_untouched(&self) {
        self.assert_originals_are_in(&self.target);
    }

    fn assert_originals_are_in(&self, folder: &Path) {
        for (name, original) in &self.originals {
            let bytes = fs::read(folder.join(name)).unwrap();
            assert!(bytes == *original, "{name} changed");
        }
    }

    fn assert_stopped_without(&mut self, lost: &str) {
        assert_eq!(self.end().code(), Some(1), "{}", self.screen());
        wait_until_ended(&self.encoders());
        let screen = self.screen();
        assert!(screen.contains("\n\n  ■      4  not reached\n"), "{screen}");
        assert!(screen.contains(&format!("{lost} disappeared")), "{screen}");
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
pub fn hold_encoders(folder: &Folder) -> String {
    fs::create_dir(folder.path("encoders")).unwrap();
    File::create(folder.path("hold")).unwrap();
    let before = format!(
        r#"for arg in "$@"; do
  case $arg in */.converto/*) result=$arg ;; esac
done
if [ -n "$result" ] && [ -e '{folder}/hold' ]; then
  echo partial > "$result"
  : > '{folder}/encoders/'$$
  : > "{folder}/$tool started"
  while [ -e '{folder}/hold' ] && kill -0 {tests}; do sleep 0.05 & wait; done
fi"#,
        folder = folder.0.path().display(),
        tests = process::id(),
    );
    path_with_tools_after(&before, &ENCODERS, folder)
}

/// Finds every encoder that was held.
pub fn encoders_held(folder: &Folder) -> Vec<Pid> {
    fs::read_dir(folder.path("encoders"))
        .unwrap()
        .map(|entry| {
            let id = entry.unwrap().file_name();
            Pid::from_raw(id.to_str().unwrap().parse().unwrap()).unwrap()
        })
        .collect()
}

pub fn wait_until(event: &str, mut happened: impl FnMut() -> bool) {
    let start = Instant::now();
    while !happened() {
        assert!(start.elapsed() < LONGEST_WAIT, "waited too long: {event}");
        thread::sleep(Duration::from_millis(5));
    }
}

pub fn wait_until_ended(processes: &[Pid]) {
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
    let ps = output_of(Command::new("ps").args(["-o", "stat=", "-p", &id]));
    text(&ps.stdout).chars().next()
}

#[cfg(target_os = "linux")]
fn state(process: Pid) -> Option<char> {
    let stat = fs::read_to_string(format!("/proc/{}/stat", process.as_raw_nonzero()));
    stat.ok()?.rsplit(") ").next()?.chars().next()
}

/// Gives the priority that its policy starts it from, whatever it has used since.
#[cfg(target_os = "macos")]
fn policy(process: Pid) -> i32 {
    let mut info = MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = size_of::<libc::proc_taskinfo>().try_into().unwrap();
    let id = process.as_raw_nonzero().get();
    // SAFETY: `info` has room for `size` bytes.
    let filled = unsafe {
        libc::proc_pidinfo(
            id,
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    assert_eq!(filled, size);
    // SAFETY: it was just filled in.
    unsafe { info.assume_init() }.pti_priority
}

/// Gives its processor policy's number and its disk class.
#[cfg(target_os = "linux")]
fn policy(process: Pid) -> (i32, String) {
    const FIELDS_AFTER_NAME: usize = 38;
    let id = process.as_raw_nonzero().to_string();
    let stat = fs::read_to_string(format!("/proc/{id}/stat")).unwrap();
    let after_name = stat.rsplit(") ").next().unwrap();
    let processor = after_name.split(' ').nth(FIELDS_AFTER_NAME).unwrap();
    let disk = read(Command::new("ionice").args(["-p", &id]));
    (processor.parse().unwrap(), disk.trim().to_owned())
}

pub fn gives_way(process: Pid) -> bool {
    #[cfg(target_os = "linux")]
    let gentle = (libc::SCHED_IDLE, "idle".to_owned());
    #[cfg(target_os = "macos")]
    let gentle = UTILITY;
    policy(process) == gentle
}

#[cfg(target_os = "macos")]
fn command(process: Pid) -> String {
    let id = process.as_raw_nonzero().to_string();
    let show = ["-ww", "-o", "command=", "-p", &id];
    let ps = output_of(Command::new("ps").args(show));
    text(&ps.stdout).to_owned()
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
    let found = read(Command::new("pgrep").args(find));
    let helper = found.trim().parse().unwrap();
    Pid::from_raw(helper).unwrap()
}

#[test]
fn a_force_kill_leaves_no_encoder_running_even_if_the_run_is_paused() {
    // Whatever adopts the encoders decides whether Linux continues them once converto has died. It
    // doesn't for a parent in the same terminal session, such as the shell of a container.
    #[cfg(target_os = "linux")]
    rustix::process::set_child_subreaper(Some(rustix::process::getpid())).unwrap();

    for (mode, is_paused) in [
        ("fast", false),
        ("fast", true),
        ("gentle", false),
        ("gentle", true),
    ] {
        let mut run = Run::start(&[], mode);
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
    for (signal, cause, mode) in [
        (Signal::HUP, Some("the terminal was closed"), "fast"),
        (Signal::INT, None, "fast"),
        (Signal::INT, None, "gentle"),
        (Signal::TERM, Some("asked to quit"), "fast"),
    ] {
        let mut run = Run::start(&[], mode);

        run.send(signal);

        assert_eq!(run.end().signal(), Some(signal.as_raw()));
        wait_until_ended(&run.encoders());
        run.assert_originals_untouched();
        assert!(!run.folder.path("Holiday (converted)").exists());
        let screen = run.screen();
        assert!(screen.contains("\n\n  ■      4  not reached\n"), "{screen}");
        assert!(screen.contains("Run converto on this folder again"));
        let given = ["the terminal was closed", "asked to quit"]
            .into_iter()
            .find(|cause| screen.contains(cause));
        assert_eq!(given, cause, "{screen}");
    }
}

#[test]
fn a_paused_run_stops_its_encoders_until_it_continues() {
    for mode in ["fast", "gentle"] {
        let mut run = Run::start(&[], mode);

        run.pause();

        wait_until("every encoder is paused", || {
            let states: Vec<_> = run.encoders().into_iter().map(state).collect();
            states.iter().all(|&state| state == Some('T'))
        });

        run.send(Signal::CONT);
        run.let_encoders_through();

        assert_eq!(run.end().code(), Some(0), "{}", run.screen());
        assert!(run.screen().contains("4  converted"));
    }
}

#[test]
fn a_run_told_to_outlive_its_terminal_does() {
    let mut run = Run::start(&["nohup"], "fast");

    run.send(Signal::HUP);
    run.let_encoders_through();

    assert_eq!(run.end().code(), Some(0), "{}", run.screen());
    assert!(run.screen().contains("4  converted"));
}

#[test]
fn only_a_gentle_encoder_gives_way_to_other_work() {
    let fast = Run::start(&[], "fast");
    wait_until("the fast encoders have the policy of this test", || {
        let own = policy(getpid());
        fast.encoders().into_iter().all(|id| policy(id) == own)
    });

    let run = Run::start(&[], "gentle");
    wait_until("the gentle encoders give way", || {
        run.encoders().into_iter().all(gives_way)
    });
}

#[test]
fn a_run_stops_early_if_its_target_disappears() {
    let mut run = Run::start(&[], "fast");
    let elsewhere = run.folder.path("Elsewhere");

    fs::rename(&run.target, &elsewhere).unwrap();
    run.let_encoders_through();

    run.assert_stopped_without("Holiday");
    run.assert_originals_are_in(&elsewhere);
}

#[test]
fn a_run_stops_early_if_another_folder_takes_the_place_of_the_one_for_its_results() {
    let folder = Folder::new();
    let disk = folder.path("Disk");
    fs::create_dir(&disk).unwrap();
    symlink(&disk, folder.path("Holiday (converted)")).unwrap();
    let screen = File::create(folder.path("screen")).unwrap();
    let output = screen.try_clone().unwrap();
    let mut run = Run::start_showing_on(output, screen, folder, &[], "fast");

    fs::rename(&disk, run.folder.path("Elsewhere")).unwrap();
    fs::create_dir(&disk).unwrap();
    run.let_encoders_through();

    run.assert_stopped_without("Holiday (converted)");
    run.assert_originals_untouched();
    assert_eq!(fs::read_dir(&disk).unwrap().count(), 0);
}

#[cfg(target_os = "macos")]
#[test]
fn a_run_stops_early_if_its_disk_is_detached() {
    let stick = Folder::new();
    let target = stick.path("Holiday");
    let disk = Disk::mount("APFS", &stick.path("stick.dmg"), &target);
    let mut run = Run::start_on(target, Folder::new(), &[], "fast");

    drop(disk);
    run.let_encoders_through();

    run.assert_stopped_without("Holiday");
}

#[cfg(target_os = "macos")]
#[test]
fn a_file_whose_disk_fills_up_while_it_is_encoded_fails_and_leaves_nothing_behind() {
    let stick = Folder::new();
    let target = stick.path("Holiday");
    let _disk = Disk::mount("APFS", &stick.path("stick.dmg"), &target);
    let mut run = Run::start_on(target, Folder::new(), &[], "fast");

    take_up(u64::MAX, &run.target.join("filler"));
    run.let_encoders_through();

    assert_eq!(run.end().code(), Some(3), "{}", run.screen());
    let screen = run.screen();
    assert!(screen.contains("No space left on device"), "{screen}");
    run.assert_originals_untouched();
    assert!(!run.target.join("Holiday (converted)").exists());
}
