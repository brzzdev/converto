use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use tempfile::TempDir;

use crate::tools::tool;

/// A picture that shrinks most when it's encoded as lossy.
pub const DETAILED: &str = "mandelbrot=size=320x240:start_scale=0.3";
/// A picture that shrinks most when it's encoded as lossless.
pub const FLAT: &str = "testsrc2=size=320x240";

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
        let mut args = vec!["-y", "-f", "lavfi", "-i", picture];
        args.extend(encoder_args);
        // Otherwise `ffmpeg` expects to number its pictures.
        if encoder_args.contains(&"-frames:v")
            && path.extension().is_none_or(|extension| extension != "gif")
        {
            args.extend(["-update", "1"]);
        }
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

    /// With 24 bits a pixel.
    pub fn bmp(&self, name: &str) -> PathBuf {
        let args = [
            "-frames:v",
            "1",
            "-c:v",
            "bmp",
            "-pix_fmt",
            "bgr24",
            "-f",
            "image2",
        ];
        self.generate(FLAT, &args, name)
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

pub fn text(bytes: &[u8]) -> &str {
    str::from_utf8(bytes).unwrap()
}

pub fn cut_short(path: &Path) {
    let bytes = fs::read(path).unwrap();
    fs::write(path, &bytes[..bytes.len() * 9 / 10]).unwrap();
}
