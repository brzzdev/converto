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
    let create = format!("image create blank --size 20m --fs {format} --volumeName Photos");
    let output = Command::new("diskutil")
        .args(create.split(' '))
        .arg(image)
        .output()
        .unwrap();
    if output.status.success() {
        return;
    }
    // `diskutil` can't choose a format on macOS 15, where `hdiutil` isn't deprecated yet.
    let create = format!("create -quiet -size 20m -fs {format} -volname Photos");
    tool("hdiutil", &create.split(' ').collect::<Vec<_>>(), image);
}

impl Drop for Disk {
    /// The folder is unmounted at once, but the disk stays busy while another program looks at it. One
    /// on CI machines looks at every disk, and took 11 seconds over these.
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
