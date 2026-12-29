use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use tempfile::TempDir;

/// A picture that shrinks most when it's encoded as lossy.
///
/// It's drawn smaller and enlarged, so that it takes about as few bits for each pixel as [`LARGE_DETAILED`].
pub const DETAILED: &str = "mandelbrot=size=80x60:start_scale=0.3,scale=160:120";
/// A picture that shrinks most when it's encoded as lossless.
pub const FLAT: &str = "testsrc2=size=320x240";
/// As [`DETAILED`], for a test that depends on how much is saved or how long encoding takes.
pub const LARGE_DETAILED: &str = "mandelbrot=size=320x240:start_scale=0.3";

/// A file's contents, once the first test to need it has generated it.
type Generated = Arc<OnceLock<Vec<u8>>>;

/// What every file generated so far holds, by the arguments it was generated with.
static GENERATED: LazyLock<Mutex<HashMap<String, Generated>>> = LazyLock::new(Mutex::default);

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
        let mut args = vec!["-y", "-v", "error", "-f", "lavfi", "-i", picture];
        args.extend(encoder_args);
        let recipe = format!("{args:?} {:?}", path.extension());
        let made = Arc::clone(GENERATED.lock().unwrap().entry(recipe).or_default());
        let contents = made.get_or_init(|| {
            tool("ffmpeg", &args, &path);
            fs::read(&path).unwrap()
        });
        fs::write(&path, contents).unwrap();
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
        self.jpeg_of(DETAILED, quality, name)
    }

    pub fn large_jpeg(&self, quality: &str, name: &str) -> PathBuf {
        self.jpeg_of(LARGE_DETAILED, quality, name)
    }

    fn jpeg_of(&self, picture: &str, quality: &str, name: &str) -> PathBuf {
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
        self.generate(picture, &args, name)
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
