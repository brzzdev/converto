use std::fs::{self, File};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::files::text;
use crate::tools::assert_no_warnings;

/// How long to give one command, and how long to keep trying a busy disk. A slow Mac once took 35 seconds
/// to create, attach, and eject an image.
const LONGEST_WAIT: Duration = Duration::from_secs(180);

/// What the first command to hang was. Later tests mount nothing, or each would wait for its own to hang.
static HUNG: OnceLock<String> = OnceLock::new();

/// A disk image, which macOS can create and mount without a password.
pub struct Disk {
    device: String,
    image: PathBuf,
}

impl Disk {
    pub fn mount(format: &str, image: &Path, at: &Path) -> Self {
        fs::create_dir_all(at).unwrap();
        let turn = Turn::take();
        if let Some(hung) = HUNG.get() {
            panic!("an earlier command hung: {hung}");
        }
        create(&turn, format, image);
        let image = fs::canonicalize(image).unwrap();
        let mut attach = Command::new("diskutil");
        attach.args(["image", "attach", "--nobrowse", "--mountPoint"]);
        let output = turn.run(attach.args([at, &image]));
        // Ejecting the disk takes a turn of its own.
        drop(turn);
        assert!(output.status.success(), "{attach:?}: {output:?}");
        let device = text(&output.stdout).split_whitespace().next().unwrap();
        // Ejects it even if there's a warning.
        let disk = Self {
            device: device.to_owned(),
            image,
        };
        assert_no_warnings(&attach, &output);
        disk
    }

    /// A disk stays busy while another program looks at it, even once its folder is unmounted.
    fn eject(&self) {
        let turn = Turn::take();
        let start = Instant::now();
        let mut failure = None;
        while self.is_attached(&turn) {
            assert!(start.elapsed() < LONGEST_WAIT, "{failure:?}");
            let mut eject = Command::new("diskutil");
            let output = turn.run(eject.args(["eject", "force", &self.device]));
            if output.status.success() {
                assert_no_warnings(&eject, &output);
                return;
            }
            failure = Some(output);
        }
        assert!(
            failure.is_some(),
            "the disk's number isn't its own any more"
        );
    }

    /// Whether the device is still this image's, since macOS gives its number to another disk once it's free.
    fn is_attached(&self, turn: &Turn) -> bool {
        let mut info = Command::new("hdiutil");
        let output = turn.run(info.arg("info"));
        assert!(output.status.success(), "{}", text(&output.stderr));
        is_at(&self.device, &self.image, text(&output.stdout))
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let ejected = panic::catch_unwind(AssertUnwindSafe(|| self.eject()));
        let Err(failure) = ejected else { return };
        let Self { device, image } = self;
        eprintln!(
            "{image:?} was at {device} and may still be attached. `hdiutil info` says whether that number is still its own."
        );
        // A second panic would end every other test too.
        if !thread::panicking() {
            panic::resume_unwind(failure);
        }
    }
}

/// The only one on this Mac that may use its disk images, because macOS once hung with four being mounted
/// at once.
struct Turn(File);

impl Turn {
    /// Waits for as long as others take. macOS ends a turn if its test run and the command it left are gone.
    fn take() -> Self {
        // Every test run can open it, and nothing replaces it.
        let shared = File::open("/usr/sbin/diskutil").unwrap();
        shared.lock().unwrap();
        Self(shared)
    }

    /// Runs a command that keeps the turn and its time limit even if the test run is stopped.
    fn run(&self, command: &mut Command) -> Output {
        /// How long a command has to end once it's told to.
        const LONGEST_END: Duration = Duration::from_secs(10);

        let seconds = LONGEST_WAIT.as_secs().try_into().unwrap();
        command.stdin(self.0.try_clone().unwrap());
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        // SAFETY: `alarm` can be called between `fork` and `exec`.
        unsafe {
            command.pre_exec(move || {
                libc::alarm(seconds);
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        let (sender, ended) = mpsc::channel();
        thread::spawn(move || sender.send(child.wait_with_output()));
        ended
            .recv_timeout(LONGEST_WAIT + LONGEST_END)
            .ok()
            .map(Result::unwrap)
            .filter(|output| output.status.signal() != Some(libc::SIGALRM))
            .unwrap_or_else(|| {
                let hung = format!("{command:?} didn't end within {LONGEST_WAIT:?}");
                HUNG.get_or_init(|| hung.clone());
                panic!("{hung}")
            })
    }
}

impl Drop for Turn {
    /// Ends it even if a command that didn't end still has the file open.
    fn drop(&mut self) {
        self.0.unlock().unwrap();
    }
}

fn create(turn: &Turn, format: &str, image: &Path) {
    /// `EX_USAGE` in `sysexits.h`.
    const USAGE_ERROR: i32 = 64;

    let mut create = Command::new("diskutil");
    create
        .args(["image", "create", "blank", "--size", "20m", "--fs", format])
        .args(["--volumeName", "Photos"])
        .arg(image);
    let output = turn.run(&mut create);
    assert_no_warnings(&create, &output);
    if output.status.code() == Some(USAGE_ERROR) {
        create_on_macos_15(turn, format, image);
        return;
    }
    assert!(output.status.success(), "{output:?}");
}

/// Uses `hdiutil`, since `diskutil` has no `--fs` there. `hdiutil` attaches the image to format it. If
/// another program is looking at the disk as it detaches, it deletes the image and fails.
fn create_on_macos_15(turn: &Turn, format: &str, image: &Path) {
    let start = Instant::now();
    loop {
        let mut create = Command::new("hdiutil");
        create
            .args(["create", "-size", "20m", "-fs", format])
            .args(["-volname", "Photos"])
            .arg(image);
        let output = turn.run(&mut create);
        if output.status.success() {
            assert_no_warnings(&create, &output);
            return;
        }
        let busy = text(&output.stderr).contains("Resource busy");
        assert!(busy && start.elapsed() < LONGEST_WAIT, "{output:?}");
    }
}

/// Reads what `hdiutil info` prints, which has a section for each image.
fn is_at(device: &str, image: &Path, info: &str) -> bool {
    let image = image.to_str().unwrap();
    let paths = [image, image.trim_start_matches("/private")];
    info.split("\n====").any(|section| {
        let is_image = section
            .lines()
            .filter_map(|line| line.strip_prefix("image-path")?.split_once(": "))
            .any(|(_, path)| paths.contains(&path));
        let mut first_words = section.lines().filter_map(|l| l.split_whitespace().next());
        is_image && first_words.any(|word| word == device)
    })
}

#[test]
fn a_number_that_another_image_now_has_is_no_longer_this_disks() {
    let ours = Path::new("/private/var/folders/T/ours/stick.dmg");
    let info = "\
framework       : 710.60.3
driver          : 710.60.3
images          : 2
================================================
image-path      : /private/var/folders/T/ours/stick.dmg
image-alias     : /private/var/folders/T/ours/stick.dmg
image-type      : read/write disk image
framework name  : DiskImages2
/dev/disk6\tGUID_partition_scheme\t
/dev/disk6s1\t7C3457EF-0000-11AA-AA11-00306543ECAC\t
/dev/disk7\tEF57347C-0000-11AA-AA11-00306543ECAC\t
/dev/disk7s1\t41504653-0000-11AA-AA11-00306543ECAC\t/private/var/folders/T/ours/Holiday
================================================
image-path      : /private/var/folders/T/theirs/stick.dmg
image-alias     : /private/var/folders/T/theirs/stick.dmg
image-type      : read/write disk image
framework name  : DiskImages2
/dev/disk8\tGUID_partition_scheme\t
/dev/disk8s1\t7C3457EF-0000-11AA-AA11-00306543ECAC\t
/dev/disk9\tEF57347C-0000-11AA-AA11-00306543ECAC\t
/dev/disk9s1\t41504653-0000-11AA-AA11-00306543ECAC\t/private/var/folders/T/theirs/Holiday
";

    assert!(is_at("/dev/disk6", ours, info));
    assert!(!is_at("/dev/disk8", ours, info));
}
