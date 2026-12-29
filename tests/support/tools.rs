use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::files::text;

/// What tools print although nothing is wrong, without the part where `ffmpeg` names what printed it.
const HARMLESS: &[&str] = &[
    // Before JPEG XL 0.12, for a test that wants only the pixels.
    "./lib/extras/enc/pnm.cc:33: PNM encoder ignoring metadata - use a different codec",
    // Version 8.0 gives this at the end of every Opus track.
    "Error parsing Opus packet header.",
    // The last fragment of a test file ends when its video does, as `ffmpeg` guesses.
    "Estimating the duration of the last packet in a fragment, consider setting the duration field in AVPacket instead.",
    // The guess is right.
    "Guessed Channel Layout: mono",
    // Only decoding it would need another decoder, and it's copied.
    "Ignoring unsupported WebM alpha channel side data; use the libvpx-vp9 decoder to decode it.",
    // The usual place for H.264 and MPEG-2, and no test looks at it.
    "Input has no chroma sample location, assuming left",
    // The option for one track is there to override the option for them all.
    "Multiple -codec/-c/-acodec/-vcodec/-scodec/-dcodec options specified for stream 0, only the last option '-codec:v:0 libsvtav1' will be used.",
    "Multiple -codec/-c/-acodec/-vcodec/-scodec/-dcodec options specified for stream 0, only the last option '-codec:v:0 libx265' will be used.",
    "Multiple -codec/-c/-acodec/-vcodec/-scodec/-dcodec options specified for stream 2, only the last option '-codec:v:1 copy' will be used.",
    "Multiple -codec/-c/-acodec/-vcodec/-scodec/-dcodec options specified for stream 3, only the last option '-codec:v:1 copy' will be used.",
    // Converting a test picture's colours is slower on some processors.
    "No accelerated colorspace conversion found from yuv420p to bgr24.",
    "No accelerated colorspace conversion found from yuv420p to bgr8.",
    "No accelerated colorspace conversion found from yuv420p to bgra.",
    "No accelerated colorspace conversion found from yuv420p to rgb24.",
    "No accelerated colorspace conversion found from yuv420p to rgb48be.",
    // A test needs a track that converto refuses.
    "Stream 1, codec flac, is muxed as a private data stream and may not be recognized upon reading.",
    // It reads this again in another way, which works.
    "UDTA parsing failed retrying raw",
    // Chapters, fonts, and TTML subtitles are only copied.
    "Unsupported codec with id 94232 for input stream 1",
    "Unsupported codec with id 98304 for input stream 5",
    "Unsupported codec with id 98304 for input stream 7",
    "Unsupported codec with id 98314 for input stream 3",
    // Cover art has no times.
    "stream 0, timescale not set",
    // Neither a small picture nor a computer with few processors can encode parts at the same time.
    "x265 [warning]: No thread pool allocated, --lookahead-slices disabled",
    "x265 [warning]: Source height < 720p; disabling lookahead-slices",
    "x265 [warning]: Too few rows/columns, --wpp disabled",
];

/// A tool that prints its warnings. `ffmpeg` leaves out a repeated one unless it's told not to.
pub fn tool_command(name: &str) -> Command {
    let mut command = Command::new(name);
    if matches!(name, "ffmpeg" | "ffprobe") {
        command.args(["-v", "repeat+warning"]).env("SVT_LOG", "2");
    }
    command
}

pub fn tool(name: &str, args: &[&str], last: &Path) {
    report(name, args, last);
}

/// Whatever a tool writes to standard output.
pub fn report(name: &str, args: &[&str], last: &Path) -> String {
    read(tool_command(name).args(args).arg(last))
}

/// Runs a command that has to succeed, and gives its standard output.
pub fn read(command: &mut Command) -> String {
    let output = output_of(command);
    assert!(
        output.status.success(),
        "{command:?} failed: {}",
        text(&output.stderr)
    );
    text(&output.stdout).to_owned()
}

/// Runs a command that may fail, but not succeed with a warning.
pub fn output_of(command: &mut Command) -> Output {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("{command:?} did not start: {error}"));
    if output.status.success() {
        let result = command.get_args().last().map(Path::new);
        let folder = command.get_current_dir().unwrap_or(Path::new(""));
        let result = result.map(|result| folder.join(result));
        let warnings = warnings(result.as_deref(), text(&output.stderr));
        assert!(warnings.is_empty(), "{command:?} warned: {warnings:#?}");
    }
    output
}

/// The lines that a tool printed and that aren't known to be harmless.
pub fn warnings(result: Option<&Path>, printed: &str) -> Vec<String> {
    printed
        .lines()
        .map(without_source)
        .filter(|line| !line.is_empty() && !HARMLESS.contains(line))
        .filter(|line| !result.is_some_and(|result| says_saved(line, result)))
        .map(str::to_owned)
        .collect()
}

/// `webpmux` can't be told not to say so.
fn says_saved(line: &str, result: &Path) -> bool {
    let name = result.file_name().unwrap_or_default().to_string_lossy();
    fs::metadata(result).is_ok_and(|file| {
        line.starts_with("Saved file ") && line.ends_with(&format!("{name} ({} bytes)", file.len()))
    })
}

/// Leaves out names such as `[mp4 @ 0x7f8a5c004080]`, whose number is never the same.
fn without_source(mut line: &str) -> &str {
    while let Some((source, rest)) = line.split_once("] ")
        && source.starts_with('[')
        && source.contains(" @ 0x")
    {
        line = rest;
    }
    line.trim()
}
