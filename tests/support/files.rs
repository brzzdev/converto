use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use converto::exec::{Ending, Exec, Installed};
use tempfile::TempDir;

/// A picture that shrinks most when it's encoded as lossy.
pub const DETAILED: &str = "mandelbrot=size=320x240:start_scale=0.3";
/// A picture that shrinks most when it's encoded as lossless.
pub const FLAT: &str = "testsrc2=size=320x240";

pub struct Folder(pub TempDir);

impl Folder {
    pub fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// Generates a file, creating the folders above it.
    pub fn generate(&self, picture: &str, encoder_args: &[&str], name: &str) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut args = vec!["-v", "error", "-f", "lavfi", "-i", picture];
        args.extend(encoder_args);
        tool("ffmpeg", &args, &path);
        path
    }

    pub fn png(&self, picture: &str, name: &str) -> PathBuf {
        self.generate(
            picture,
            &["-frames:v", "1", "-c:v", "png", "-f", "image2"],
            name,
        )
    }

    pub fn jpeg(&self, quality: &str, name: &str) -> PathBuf {
        let args = [
            "-frames:v",
            "1",
            "-c:v",
            "mjpeg",
            "-q:v",
            quality,
            "-f",
            "image2",
        ];
        self.generate(DETAILED, &args, name)
    }
}

pub fn tool(name: &str, args: &[&str], last: &Path) {
    let output = Command::new(name)
        .args(args)
        .arg(last)
        .output()
        .unwrap_or_else(|error| panic!("{name} did not start: {error}"));
    assert!(
        output.status.success(),
        "{name} {args:?} failed: {}",
        text(&output.stderr)
    );
}

pub fn text(bytes: &[u8]) -> &str {
    str::from_utf8(bytes).unwrap()
}

pub fn cut_short(path: &Path) {
    let bytes = fs::read(path).unwrap();
    fs::write(path, &bytes[..bytes.len() * 9 / 10]).unwrap();
}

/// Runs the real tools, except for one that isn't installed.
pub struct Without(pub &'static str);

impl Exec for Without {
    fn run(&self, command: Command, on_output: &mut dyn FnMut(&[u8])) -> io::Result<Ending> {
        if command.get_program() == self.0 {
            return Err(io::ErrorKind::NotFound.into());
        }
        Installed.run(command, on_output)
    }
}
