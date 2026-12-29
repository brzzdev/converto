use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::files::text;
use crate::tools::{assert_no_warnings, output_of};

/// One program on CI machines looks at every disk, and took 11 seconds over a test's.
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// Held while an image is created and mounted, because macOS once hung with four at once.
static MOUNTING: Mutex<()> = Mutex::new(());

/// A disk image, which macOS can create and mount without a password.
pub struct Disk {
    device: String,
}

impl Disk {
    pub fn mount(format: &str, image: &Path, at: &Path) -> Self {
        let _mounting = MOUNTING.lock().unwrap_or_else(PoisonError::into_inner);
        fs::create_dir_all(at).unwrap();
        create(format, image);
        let mut attach = Command::new("diskutil");
        attach.args(["image", "attach", "--nobrowse", "--mountPoint"]);
        let output = attach.args([at, image]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let device = text(&output.stdout).split_whitespace().next().unwrap();
        // Ejects it even if there's a warning.
        let disk = Self {
            device: device.to_owned(),
        };
        assert_no_warnings(&attach, &output);
        disk
    }
}

fn create(format: &str, image: &Path) {
    /// `EX_USAGE` in `sysexits.h`.
    const USAGE_ERROR: i32 = 64;

    let mut create = Command::new("diskutil");
    create
        .args(["image", "create", "blank", "--size", "20m", "--fs", format])
        .args(["--volumeName", "Photos"]);
    let output = output_of(create.arg(image));
    if output.status.code() == Some(USAGE_ERROR) {
        create_on_macos_15(format, image);
        return;
    }
    assert!(output.status.success(), "{output:?}");
}

/// Uses `hdiutil`, since `diskutil` has no `--fs` there. `hdiutil` attaches the image to format it. If
/// another program is looking at the disk as it detaches, it deletes the image and fails.
fn create_on_macos_15(format: &str, image: &Path) {
    let start = Instant::now();
    loop {
        let mut create = Command::new("hdiutil");
        create
            .args(["create", "-size", "20m", "-fs", format])
            .args(["-volname", "Photos"]);
        let output = output_of(create.arg(image));
        if output.status.success() {
            return;
        }
        let busy = text(&output.stderr).contains("Resource busy");
        assert!(busy && start.elapsed() < LONGEST_WAIT, "{output:?}");
    }
}

impl Drop for Disk {
    /// A disk stays busy while another program looks at it, even once its folder is unmounted.
    fn drop(&mut self) {
        let start = Instant::now();
        loop {
            let mut eject = Command::new("diskutil");
            let output = eject.args(["eject", "force", &self.device]).output();
            let output = output.unwrap();
            if output.status.success() {
                // A second panic would end every other test too.
                if !thread::panicking() {
                    assert_no_warnings(&eject, &output);
                }
                return;
            }
            assert!(start.elapsed() < LONGEST_WAIT, "{output:?}");
        }
    }
}
