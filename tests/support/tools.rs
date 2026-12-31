use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::files::text;

pub fn installed(name: &str) -> PathBuf {
    env::split_paths(&env::var_os("PATH").unwrap())
        .map(|folder| folder.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("{name} is not installed"))
}

/// What tools print although nothing is wrong, without the part where `ffmpeg` names what printed it.
const HARMLESS: &[&str] = &[
    // Before JPEG XL 0.12, for a test that wants only the pixels.
    "./lib/extras/enc/pnm.cc:33: PNM encoder ignoring metadata - use a different codec",
    // A result says by itself how long each track lasts.
    "Discarding stream metadata 'DURATION' because the stream is being re-encoded. Use '-keep_metadata DURATION' to keep it.",
    // It only names what encoded the original.
    "Discarding stream metadata 'vendor_id' because the stream is being re-encoded. Use '-keep_metadata vendor_id' to keep it.",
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
    // A virtual Mac has no hardware for scaling pictures, so `sips` does without.
    "IOServiceMatchingfailed for: AppleM2ScalerParavirtDriver",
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
    // That's a name inside version 2. The option for it is still `lp` in version 4, and does the same.
    "Svt[warn]: logical_processors will be deprecated in v3.0. Use level_of_parallelism instead. Input mapped to level_of_parallelism.",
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

/// Runs a tool that has nothing to say.
pub fn tool(name: &str, args: &[&str], last: &Path) {
    assert_eq!(report(name, args, last), "", "{name} {args:?}");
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
    assert_no_warnings(command, &output);
    output
}

pub fn assert_no_warnings(command: &Command, output: &Output) {
    if output.status.success() {
        let warnings = warnings(command, text(&output.stderr));
        assert!(warnings.is_empty(), "{command:?} warned: {warnings:#?}");
    }
}

/// The lines that a tool printed and that aren't known to be harmless.
pub fn warnings(command: &Command, printed: &str) -> Vec<String> {
    printed
        .lines()
        .map(without_source)
        .filter(|line| !line.is_empty() && !HARMLESS.contains(line))
        .filter(|line| !says_saved(command, line))
        .map(str::to_owned)
        .collect()
}

/// `webpmux` can't be told not to say so.
fn says_saved(command: &Command, line: &str) -> bool {
    let result = command.get_args().last().unwrap_or_default();
    line.strip_prefix(&format!("Saved file {} (", result.display()))
        .and_then(|rest| rest.strip_suffix(" bytes)"))
        .is_some_and(|size| size.parse::<u64>().is_ok())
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
