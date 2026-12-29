use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::files::{text, tool};

/// A disk image, which macOS can create and mount without a password.
pub struct Disk {
    device: String,
}

impl Disk {
    pub fn mount(format: &str, image: &Path, at: &Path) -> Self {
        fs::create_dir_all(at).unwrap();
        create(format, image);
        let output = Command::new("diskutil")
            .args(["image", "attach", "--nobrowse", "--mountPoint"])
            .args([at, image])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let device = text(&output.stdout).split_whitespace().next().unwrap();
        Self {
            device: device.to_owned(),
        }
    }
}

fn create(format: &str, image: &Path) {
    /// `EX_USAGE` in `sysexits.h`.
    const UNKNOWN_OPTION: i32 = 64;

    let output = Command::new("diskutil")
        .args(["image", "create", "blank", "--size", "20m", "--fs", format])
        .args(["--volumeName", "Photos"])
        .arg(image)
        .output()
        .unwrap();
    if output.status.code() == Some(UNKNOWN_OPTION) {
        // On macOS 15, `diskutil` has no `--fs`, and `hdiutil` isn't deprecated yet.
        let create = [
            "create", "-size", "20m", "-fs", format, "-volname", "Photos",
        ];
        tool("hdiutil", &create, image);
        return;
    }
    assert!(output.status.success(), "{output:?}");
}

impl Drop for Disk {
    /// A disk stays busy while another program looks at it, even once its folder is unmounted. One on
    /// CI machines looks at every disk, and took 11 seconds over these.
    fn drop(&mut self) {
        const LONGEST_WAIT: Duration = Duration::from_secs(60);

        let start = Instant::now();
        loop {
            let output = Command::new("diskutil")
                .args(["eject", "force", &self.device])
                .output()
                .unwrap();
            if output.status.success() {
                return;
            }
            assert!(start.elapsed() < LONGEST_WAIT, "{output:?}");
        }
    }
}
