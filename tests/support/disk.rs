use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

use crate::files::{text, tool};

/// A disk image, which macOS can create and mount without a password.
pub struct Disk {
    device: String,
}

impl Disk {
    pub fn mount(format: &str, image: &Path, at: &Path) -> Self {
        fs::create_dir_all(at).unwrap();
        let create = format!("create -quiet -size 20m -fs {format} -volname Photos");
        tool("hdiutil", &create.split(' ').collect::<Vec<_>>(), image);
        let output = Command::new("hdiutil")
            .args(["attach", "-nobrowse"])
            .arg(image)
            .arg("-mountpoint")
            .arg(at)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let device = text(&output.stdout).split_whitespace().next().unwrap();
        Self {
            device: device.to_owned(),
        }
    }
}

impl Drop for Disk {
    /// macOS first asks every program that watches disks, and waits 10 seconds for one that doesn't
    /// answer. That happens with the first disk on a new CI machine, and detaching can then fail.
    fn drop(&mut self) {
        const RETRIES: usize = 5;

        let detach = ["detach", "-force"];
        for _ in 0..RETRIES {
            let output = Command::new("hdiutil")
                .args(detach)
                .arg(&self.device)
                .output()
                .unwrap();
            if output.status.success() {
                return;
            }
            thread::sleep(Duration::from_secs(1));
        }
        tool("hdiutil", &detach, Path::new(&self.device));
    }
}
