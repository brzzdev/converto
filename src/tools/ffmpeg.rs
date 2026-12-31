use std::ffi::OsString;
use std::fmt::Display;
use std::ops::ControlFlow;
use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::ffprobe::{self, EMPTY_TEXT, MP4_TEXT};
use super::sample::{Sample, Sampler};
use super::{
    Lines, Tool, ToolError, ToolFailure, refuse_errors, run, run_and_read_errors, run_until,
    run_without_errors,
};
use crate::check::{LAST_FRAME_TOLERANCE, PIXEL_FORMAT, SampleSizes};
use crate::cli::VideoFormat;
use crate::exec::Exec;
use crate::memory::{Encoder, MemoryUse};
use crate::plan::video::ResultContainer;
use crate::scan::matroska::join_language;
use crate::scan::{AudioTrack, ColourLabels, Colours, Container, CoverArt, FrameTimes, Video};

pub const TOOLS: [Tool; 2] = [Tool::Ffmpeg, Tool::Ffprobe];

pub(crate) const CREATION_TIME: &str = "creation_time";
/// The most bits a second, and the size of a decoder's buffer, which x265 needs for Dolby Vision.
/// The highest limit of level 5.1, which 4K at 60 frames a second needs anyway. At CRF 20 a grainy
/// 1080p clip peaked at 12 Mb/s, and its quality stayed within 0.01 dB of having no limit.
const DOLBY_VISION_BIT_RATE_LIMIT: &str = "160M";
/// Decodes in one thread, which takes less memory but can slow the encoder down.
const ONE_THREAD: [&str; 2] = ["-threads", "1"];

/// The labels for colours that both encoders take, by the names that `ffprobe` gives them, with the
/// numbers that a video stores.
const MATRICES: [(&str, u8); 6] = [
    ("bt2020nc", 9),
    ("bt470bg", 5),
    ("bt709", 1),
    ("fcc", 4),
    ("smpte170m", 6),
    ("smpte240m", 7),
];
const PRIMARIES: [(&str, u8); 10] = [
    ("bt2020", 9),
    ("bt470bg", 5),
    ("bt470m", 4),
    ("bt709", 1),
    ("film", 8),
    ("smpte170m", 6),
    ("smpte240m", 7),
    ("smpte428", 10),
    ("smpte431", 11),
    ("smpte432", 12),
];
pub const SDR_TRANSFERS: [(&str, u8); 9] = [
    ("bt2020-10", 14),
    ("bt2020-12", 15),
    ("bt470bg", 5),
    ("bt470m", 4),
    ("bt709", 1),
    ("iec61966-2-1", 13),
    ("iec61966-2-4", 11),
    ("smpte170m", 6),
    ("smpte240m", 7),
];

/// The number that a video stores for colours that it doesn't label.
const UNKNOWN: u8 = 2;

impl VideoFormat {
    /// The name `ffprobe` gives the codec.
    #[must_use]
    pub const fn codec(self) -> &'static str {
        match self {
            Self::Av1 => "av1",
            Self::H265 => "hevc",
        }
    }

    const fn encoder(self) -> &'static str {
        match self {
            Self::Av1 => "libsvtav1",
            Self::H265 => "libx265",
        }
    }

    const fn flags(self) -> &'static [&'static str] {
        match self {
            Self::Av1 => &["-preset", "6", "-crf", "25"],
            // x265 has a log level of its own.
            Self::H265 => &[
                "-preset",
                "slow",
                "-crf",
                "20",
                "-x265-params",
                "log-level=error",
            ],
        }
    }

    /// None of them changes the result.
    const fn memory_flags(self, memory_use: MemoryUse) -> &'static [&'static str] {
        match (self, memory_use) {
            // How many frames it works on at once, from 1 to 6.
            (Self::Av1, MemoryUse::Sparing) => &["-svtav1-params", "lp=2"],
            _ => &[],
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Av1 => "AV1",
            Self::H265 => "H.265",
        }
    }
}

/// Checks that the installed `ffmpeg` can write a format.
pub fn check_encoder(exec: &impl Exec, format: VideoFormat) -> Result<(), ToolError> {
    let mut command = Command::new(Tool::Ffmpeg.command());
    command.args(["-hide_banner", "-encoders"]);

    let mut list = Vec::new();
    run(exec, Tool::Ffmpeg, command, &mut |bytes| {
        list.extend_from_slice(bytes);
    })
    .map_err(|failure| ToolError::Unusable {
        reason: failure.to_string(),
        tool: Tool::Ffmpeg,
    })?;
    let is_listed = String::from_utf8_lossy(&list)
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(format.encoder()));
    if !is_listed {
        return Err(ToolError::NoEncoder {
            encoder: format.encoder(),
            format: format.name(),
        });
    }
    Ok(())
}

/// Whether a track of AAC changes its sample rate, channels, or kind of AAC partway, found by
/// decoding it. Most containers describe those once for the whole track, so a copy would play the
/// rest wrongly. Fails if any of it is damaged.
pub fn aac_changes(
    exec: &impl Exec,
    container: Container,
    original: &Path,
    track: &AudioTrack,
) -> Result<bool, ToolFailure> {
    const CHANGE: &str = "Changing audio frame properties on the fly is not supported";

    let mut command = command();
    // Otherwise it adapts to a change.
    command.args(["-reinit_filter", "0"]);
    read_from(&mut command, container, original);
    command
        .args(["-map", &format!("0:{}", track.index)])
        .args(["-f", "framecrc", "pipe:1"]);
    let mut lines = Lines::default();
    let mut lengths = Vec::new();
    let ending = run_and_read_errors(exec, Tool::Ffmpeg, command, &mut |bytes| {
        lines.read(bytes, |line| lengths.extend(frame_length(line)));
    });
    let errors = match ending {
        Err(ToolFailure::Failed { errors, .. }) if errors.contains(CHANGE) => return Ok(true),
        other => other?,
    };
    // An error doesn't say which packet it's about.
    if !errors.is_empty() && ffprobe::has_damaged_sound(exec, container, original, track.index)? {
        return Err(ToolFailure::DamagedOriginal);
    }
    if lengths.is_empty() {
        return Err(ToolFailure::Unreadable {
            reason: "it has no sound in it".to_owned(),
            tool: Tool::Ffmpeg,
        });
    }
    Ok(length_changes(&lengths, container))
}

/// How many samples are in a decoded frame, from a line such as
/// `0, 1024, 1024, 1024, 4096, 0x99b65aac`.
fn frame_length(line: &[u8]) -> Option<u64> {
    let length = str::from_utf8(line).ok()?.split(',').nth(3)?;
    length.trim().parse().ok()
}

/// Whether AAC goes between its ordinary and high-efficiency kinds, which decode to frames of
/// different lengths. Some containers can cut the first and last frames short.
fn length_changes(lengths: &[u64], container: Container) -> bool {
    let differ = |lengths: &[u64]| lengths.windows(2).any(|pair| pair[0] != pair[1]);
    match (container, lengths) {
        (Container::Matroska | Container::Mp4 | Container::WebM, [first, middle @ .., last]) => {
            let is_longer = |usual| first.max(last) > usual;
            differ(middle) || middle.first().is_some_and(is_longer)
        }
        _ => differ(lengths),
    }
}

/// Copies the parameter sets that say how many layers each picture of an H.265 video has. They can
/// be in the container, in the picture itself, or both, and can change partway.
pub fn read_layer_counts(
    exec: &impl Exec,
    container: Container,
    original: &Path,
) -> Result<Vec<u8>, ToolFailure> {
    let mut command = command();
    read_from(&mut command, container, original);
    command
        .args(["-map", "0:V:0", "-c", "copy"])
        .args(["-bsf:v", "hevc_mp4toannexb,filter_units=pass_types=32"])
        .args(["-f", "data", "pipe:1"]);

    let mut stream = Vec::new();
    run_without_errors(exec, Tool::Ffmpeg, command, &mut |bytes| {
        stream.extend_from_slice(bytes);
    })?;
    Ok(stream)
}

/// Copies a picture out of a video.
pub fn extract_cover_art(
    exec: &impl Exec,
    container: Container,
    original: &Path,
    cover: &CoverArt,
    file: &Path,
) -> Result<(), ToolFailure> {
    let mut command = strict_command();
    read_from(&mut command, container, original);
    command
        .args(["-map", &format!("0:{}", cover.index)])
        .args(["-c", "copy", "-frames:v", "1", "-f", "rawvideo"])
        .arg(file);
    run_without_errors(exec, Tool::Ffmpeg, command, &mut |_| {})
}

/// How to describe a picture to the encoder.
#[derive(Clone, Copy, Debug)]
pub struct Picture<'a> {
    pub colours: &'a ColourLabels,
    pub is_dolby_vision: bool,
}

pub struct Request<'a> {
    pub container: Container,
    /// Files of the video's cover art, in the same order. Only an MKV needs them.
    pub cover_art: &'a [&'a Path],
    pub encoder: Encoder,
    pub frame_times: FrameTimes,
    /// In bytes.
    pub largest_size: u64,
    pub original: &'a Path,
    pub picture: Picture<'a>,
    pub result: &'a Path,
    pub result_container: ResultContainer,
    pub video: &'a Video,
}

#[derive(Debug)]
pub enum Encoding {
    Finished,
    /// Stopped early, leaving an incomplete result.
    TooLarge,
}

/// Encodes the picture and copies everything else but hidden data, stopping if the result passes its
/// largest size. Says how many frames are encoded, from none and then now and then.
pub fn encode(
    exec: &impl Exec,
    request: &Request,
    on_frames: impl Fn(u64),
) -> Result<Encoding, ToolFailure> {
    let Request {
        container,
        cover_art,
        encoder,
        frame_times,
        largest_size,
        original,
        picture,
        result,
        result_container,
        video,
    } = *request;
    let mut command = strict_command();
    command.args(["-progress", "pipe:1"]);
    // Otherwise `ffmpeg` can finish with a frame before it notices that the frame is damaged.
    command.args(ONE_THREAD);
    read_from(&mut command, container, original);
    command.args([
        "-map", "0:V:0", "-map", "0:a?", "-map", "0:s?", "-c", "copy",
    ]);
    encode_picture(&mut command, encoder, picture);
    let has_last_length = !frame_times.last_length.is_zero();
    let set_end = has_last_length.then(|| set_end(frame_times, result_container));
    // One list, because `ffmpeg` only goes by the last that it's given.
    let relabel = relabel(picture.colours, encoder.format);
    let filters: Vec<_> = relabel.into_iter().chain(set_end).collect();
    if !filters.is_empty() {
        command.args(["-bsf:v:0", &filters.join(",")]);
    }
    command
        // Changes nothing, but otherwise `ffmpeg` marks a track of each kind as the one to play.
        .args(["-disposition:v:0", "+0"])
        .args(["-map_metadata", "0"]);
    if let Some(created) = video.tags.get(CREATION_TIME) {
        // A file can have the date twice, which `ffmpeg` joins into one that it can't read.
        let created = created.split(';').next().unwrap_or_default();
        command.args(["-metadata", &format!("{CREATION_TIME}={created}")]);
    } else {
        // Otherwise `ffmpeg` copies one that was left out because it's wrong.
        let no_date = format!("{CREATION_TIME}=");
        command.args(["-metadata", &no_date, "-metadata:s", &no_date]);
    }
    if let Some(title) = &video.title {
        // Otherwise `ffmpeg` can copy the title of a whole series. An empty one leaves it out.
        let detail = OsString::from_vec([b"title=", &title[..]].concat());
        command.arg("-metadata").arg(detail);
        if title.is_empty() {
            // Those in a language, such as `TITLE-eng`, are for a whole series too.
            let is_title = |name: &&String| {
                name.split_once('-').is_some_and(|(name, language)| {
                    name.eq_ignore_ascii_case("title")
                        && [2, 3].contains(&language.len())
                        && language.bytes().all(|byte| byte.is_ascii_lowercase())
                })
            };
            for name in video.tags.keys().filter(is_title) {
                command.args(["-metadata", &format!("{name}=")]);
            }
        }
    }
    // The names of tracks are only written if they're given as titles.
    let pictures = video.video_tracks.iter().map(|track| track.name.as_ref());
    let sounds = video.audio_tracks.iter().map(|track| track.name.as_ref());
    let subtitles = video
        .subtitle_tracks
        .iter()
        .map(|track| track.name.as_ref());
    add_tags(&mut command, "title", "v", pictures);
    add_tags(&mut command, "title", "a", sounds);
    add_tags(&mut command, "title", "s", subtitles);
    match result_container {
        ResultContainer::Mkv => add_mkv_flags(&mut command, video, cover_art),
        ResultContainer::Mp4 => {
            add_mp4_flags(&mut command, video, encoder.format);
            // Otherwise `ffmpeg` leaves out a label with any gaps.
            if matches!(picture.colours.container.known_labels(), 1 | 2) {
                command.args(["-movflags", "+write_colr"]);
            }
        }
    }
    command.arg(result);

    on_frames(0);
    let mut lines = Lines::default();
    let mut is_too_large = false;
    let ending = run_until(exec, Tool::Ffmpeg, command, &mut |bytes| {
        lines.read(bytes, |line| {
            is_too_large |= progress(line, b"total_size=").is_some_and(|size| size > largest_size);
            // Its time would be no use, since that can go backwards, and includes the sound.
            if let Some(frames) = progress(line, b"frame=") {
                on_frames(frames);
            }
        });
        if is_too_large {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    match ending {
        Err(ToolFailure::Stopped { .. }) if is_too_large => Ok(Encoding::TooLarge),
        other => refuse_errors(Tool::Ffmpeg, other?).map(|()| Encoding::Finished),
    }
}

/// Encodes part of the picture without keeping it, and measures that part before and after. Gives
/// nothing if there's nothing to compare, such as where no frame starts.
pub fn encode_sample(
    exec: &impl Exec,
    encoder: Encoder,
    picture: Picture,
    container: Container,
    original: &Path,
    start: Duration,
    length: Duration,
) -> Result<Option<SampleSizes>, ToolFailure> {
    let read_sample = || {
        let mut command = command();
        command.args(["-ss", &start.as_secs_f64().to_string()]);
        if encoder.memory_use == MemoryUse::Sparing {
            command.args(ONE_THREAD);
        }
        read_from(&mut command, container, original);
        command
            .args(["-map", "0:V:0"])
            .args(["-t", &length.as_secs_f64().to_string()])
            .args(["-f", "framecrc"]);
        command
    };
    let mut encode = read_sample();
    encode_picture(&mut encode, encoder, picture);
    // Keeps the encoder's description of itself out of the picture, as in an MP4.
    encode.args(["-flags", "+global_header"]);
    // Not in the same command, which would hold every packet from the last key frame to the sample
    // in memory until the encoder starts.
    let mut copy = read_sample();
    copy.args(["-c", "copy"]);

    let mut results = Vec::new();
    read_packets(exec, encode, |packet| results.push(packet))?;
    let Some(first) = results.iter().map(|packet| packet.time).min() else {
        return Ok(None);
    };
    let mut copied = Vec::new();
    read_packets(exec, copy, |packet| {
        if packet.is_key || packet.time >= first {
            copied.push(packet);
        }
    })?;
    Ok(sample_sizes(&results, &copied))
}

/// Ignores errors that don't stop `ffmpeg`: a sound video can give some when read from partway.
fn read_packets(
    exec: &impl Exec,
    mut command: Command,
    mut on_packet: impl FnMut(Packet),
) -> Result<(), ToolFailure> {
    command.arg("pipe:1");
    let mut lines = Lines::default();
    run(exec, Tool::Ffmpeg, command, &mut |bytes| {
        lines.read(bytes, |line| {
            if let Some(packet) = Packet::read(&String::from_utf8_lossy(line)) {
                on_packet(packet);
            }
        });
    })
}

fn add_tags(
    command: &mut Command,
    tag: &str,
    kind: &str,
    values: impl Iterator<Item = Option<impl Display>>,
) {
    for (position, value) in values.enumerate() {
        if let Some(value) = value {
            command.args([
                format!("-metadata:s:{kind}:{position}"),
                format!("{tag}={value}"),
            ]);
        }
    }
}

fn add_mkv_flags(command: &mut Command, video: &Video, cover_art: &[&Path]) {
    for index in &video.attachments {
        command.args(["-map", &format!("0:{index}")]);
    }
    let pictures = video.video_tracks.iter().map(|track| &track.language);
    let sounds = video.audio_tracks.iter().map(|track| &track.language);
    let subtitles = video.subtitle_tracks.iter().map(|track| &track.language);
    add_tags(command, "language", "v", pictures.map(join_language));
    add_tags(command, "language", "a", sounds.map(join_language));
    add_tags(command, "language", "s", subtitles.map(join_language));
    // Copied like any other track, cover art would become an ordinary video.
    for (position, (cover, file)) in video.cover_art.iter().zip(cover_art).enumerate() {
        let position = video.attachments.len() + position;
        let (media_type, extension) = match cover.codec.as_deref().unwrap_or_default() {
            "mjpeg" => ("image/jpeg".to_owned(), "jpg"),
            codec => (format!("image/{codec}"), codec),
        };
        let media_type = cover.media_type.as_ref().unwrap_or(&media_type);
        let default_name = format!("cover.{extension}");
        let file_name = cover.file_name.as_ref().unwrap_or(&default_name);
        let detail = format!("-metadata:s:t:{position}");
        command
            .arg("-attach")
            .arg(file)
            .args([&detail, &format!("mimetype={media_type}")])
            .args([&detail, &format!("filename={file_name}")]);
        if let Some(name) = &cover.name {
            command.args([&detail, &format!("title={name}")]);
        }
    }
    command.args(["-default_mode", "passthrough", "-f", "matroska"]);
}

fn add_mp4_flags(command: &mut Command, video: &Video, format: VideoFormat) {
    for cover in &video.cover_art {
        command.args(["-map", &format!("0:{}", cover.index)]);
    }
    if format == VideoFormat::H265 {
        // Apple's software opens H.265 in an MP4 only with this tag.
        command.args(["-tag:v:0", "hvc1"]);
    }
    // `ffmpeg` writes an edit to hide a subtitle from before the start, but then misreads the times
    // of the rest. This leaves out one that's empty.
    let drop = format!(r"noise=drop=lt(pts\,0)*lte(size\,{EMPTY_TEXT})");
    for (position, track) in video.subtitle_tracks.iter().enumerate() {
        if track.codec.as_deref() == Some(MP4_TEXT) {
            command.args([&format!("-bsf:s:{position}"), &drop]);
        }
    }
    command.args(["-f", "mp4"]);
}

/// A picture that `ffmpeg` decodes.
#[derive(Clone, Copy)]
pub enum Still {
    Bmp { has_opacity: bool },
    Tiff,
}

/// Decodes the pixels as they're stored, whatever a rotation tag says.
pub fn decode(
    exec: &impl Exec,
    still: Still,
    path: &Path,
    on_pam: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    run_without_errors(exec, Tool::Ffmpeg, decoding_to_pam(still, path), on_pam)
}

pub fn decode_sample(
    sampler: &Sampler<'_, impl Exec>,
    still: Still,
    sample: Sample<'_>,
    on_pam: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    let (name, input) = sample.name_and_input();
    sampler.run(Tool::Ffmpeg, decoding_to_pam(still, name), input, on_pam)
}

fn decoding_to_pam(still: Still, path: &Path) -> Command {
    // Unless it's told, `ffmpeg` adds opacity to a BMP that has none.
    let (demuxer, channels) = match still {
        Still::Bmp { has_opacity: false } => ("bmp_pipe", Some("rgb24")),
        Still::Bmp { has_opacity: true } => ("bmp_pipe", Some("rgba")),
        Still::Tiff => ("tiff_pipe", None),
    };
    let mut command = strict_command();
    command
        .args(["-noautorotate", "-f", demuxer, "-i"])
        .arg(path);
    if let Some(channels) = channels {
        command.args(["-pix_fmt", channels]);
    }
    command.args(["-c:v", "pam", "-f", "image2pipe", "-"]);
    command
}

/// Refuses damage, which is otherwise let through without an error if it's only a wrong checksum in
/// H.265, or a frame that the decoder calls corrupt.
fn strict_command() -> Command {
    let mut command = command();
    command.args(["-y", "-err_detect", "crccheck", "-xerror"]);
    command
}

fn command() -> Command {
    let mut command = Command::new(Tool::Ffmpeg.command());
    command
        // Otherwise SVT-AV1 prints ordinary information as errors.
        .env("SVT_LOG", "1")
        .args(["-nostdin", "-v", "error"]);
    command
}

fn read_from(command: &mut Command, container: Container, original: &Path) {
    command
        .args(["-noautorotate", "-f", container.format(), "-i"])
        .arg(original);
}

/// Encodes the first track of a result, which may have cover art too.
fn encode_picture(command: &mut Command, encoder: Encoder, picture: Picture) {
    let Encoder { format, memory_use } = encoder;
    command
        .args(["-c:v:0", format.encoder()])
        .args(format.flags())
        .args(format.memory_flags(memory_use))
        .args(["-pix_fmt:v:0", PIXEL_FORMAT])
        // Keeps the time of every frame, for a variable frame rate.
        .args(["-fps_mode:v:0", "passthrough"])
        .args(["-enc_time_base:v:0", "demux"]);
    command.args(["-filter:v:0", &describe(&picture.colours.container)]);
    if picture.is_dolby_vision {
        command.args(["-dolbyvision:v:0", "1", "-strict", "unofficial"]);
        if format == VideoFormat::H265 {
            command
                .args(["-maxrate:v:0", DOLBY_VISION_BIT_RATE_LIMIT])
                .args(["-bufsize:v:0", DOLBY_VISION_BIT_RATE_LIMIT]);
        }
    }
}

/// A filter that labels every frame with these colours, because `ffmpeg` drops any that only the
/// container gives.
fn describe(colours: &Colours) -> String {
    let options = [
        ("color_primaries", &colours.primaries),
        ("color_trc", &colours.transfer),
        ("colorspace", &colours.matrix),
        ("range", &colours.range),
    ]
    .map(|(option, label)| format!("{option}={}", label.as_deref().unwrap_or("unknown")));
    format!("setparams={}", options.join(":"))
}

/// Whether a result can have two labels that differ.
#[must_use]
pub fn can_label_apart(ColourLabels { container, picture }: &ColourLabels) -> bool {
    [container, picture]
        .into_iter()
        .all(|colours| numbers(colours).is_some())
}

/// A filter that gives an encoded picture its own label, where that differs from the container's.
/// `ffmpeg` gives both places the encoder's.
fn relabel(
    ColourLabels { container, picture }: &ColourLabels,
    format: VideoFormat,
) -> Option<String> {
    if picture == container {
        return None;
    }
    let [matrix, primaries, transfer] =
        numbers(picture).expect("a video whose labels can't differ is skipped");
    let (filter, spelling) = match format {
        VideoFormat::Av1 => ("av1_metadata", "color"),
        VideoFormat::H265 => ("hevc_metadata", "colour"),
    };
    Some(format!(
        "{filter}=matrix_coefficients={matrix}:{spelling}_primaries={primaries}\
         :transfer_characteristics={transfer}"
    ))
}

/// The numbers that a video stores for its matrix, primaries, and transfer, if both encoders take
/// them.
fn numbers(colours: &Colours) -> Option<[u8; 3]> {
    let number_of = |label: &Option<String>, numbers: &[(&str, u8)]| {
        let Some(label) = label else {
            return Some(UNKNOWN);
        };
        let (_, number) = numbers.iter().find(|(name, _)| label == name)?;
        Some(*number)
    };
    Some([
        number_of(&colours.matrix, &MATRICES)?,
        number_of(&colours.primaries, &PRIMARIES)?,
        number_of(&colours.transfer, &SDR_TRANSFERS)?,
    ])
}

/// A filter that makes the picture end when its original's does, which can be partway through the
/// last frame. SVT-AV1 drops that frame's length.
fn set_end(frame_times: FrameTimes, container: ResultContainer) -> String {
    let last_start = frame_times.first_to_last;
    let end = (last_start + frame_times.last_length).as_secs_f64();
    let end = format!("round({end}/TB)");
    let before_last = last_start.saturating_sub(LAST_FRAME_TOLERANCE);
    let is_last = format!(r"gte((PTS-STARTPTS)*TB\,{})", before_last.as_secs_f64());
    let until_end = format!("{end}-PTS+STARTPTS");
    let length = match container {
        ResultContainer::Mkv => "DURATION".to_owned(),
        // Its length runs from when the first frame is decoded, and in H.265, the frame that's decoded
        // last can be shown before others.
        ResultContainer::Mp4 => {
            let last = frame_times.count.saturating_sub(1);
            format!(r"if(eq(N\,{last})\,max(1\,{end}-DTS+STARTDTS)\,DURATION)")
        }
    };
    // Without `pts`, the filter would show every frame when it's decoded.
    format!(r"setts=pts=PTS:duration=if({is_last}\,{until_end}\,min({length}\,{until_end}))")
}

/// Whether every frame of a result has Dolby Vision data, which makes its packet smaller when it's
/// taken out. Decoding would show the same, but take far longer.
pub fn has_dolby_vision_throughout(
    exec: &impl Exec,
    container: Container,
    result: &Path,
) -> Result<bool, ToolFailure> {
    let mut command = command();
    read_from(&mut command, container, result);
    command
        .args(["-map", "0:V:0", "-map", "0:V:0", "-c", "copy"])
        // Both filters write a packet out again, so that's never what makes it a different size.
        .args(["-bsf:v:0", "filter_units=pass_types=0-63"])
        .args(["-bsf:v:1", "dovi_rpu=strip=1"])
        .args(["-f", "framecrc", "pipe:1"]);

    let mut report = Vec::new();
    run_without_errors(exec, Tool::Ffmpeg, command, &mut |bytes| {
        report.extend_from_slice(bytes);
    })?;
    let (kept, stripped): (Vec<_>, Vec<_>) = String::from_utf8_lossy(&report)
        .lines()
        .filter_map(Packet::read)
        .partition(|packet| packet.stream == 0);
    Ok(!kept.is_empty()
        && kept.len() == stripped.len()
        && kept
            .iter()
            .zip(&stripped)
            .all(|(kept, stripped)| kept.size > stripped.size))
}

/// Reads a line of `ffmpeg`'s progress, such as `total_size=1234`.
fn progress(line: &[u8], name: &[u8]) -> Option<u64> {
    let number = line.strip_prefix(name)?;
    str::from_utf8(number).ok()?.trim().parse().ok()
}

/// Adds up the packets of a sample. Gives nothing if either list has none in it.
fn sample_sizes(encoded: &[Packet], original: &[Packet]) -> Option<SampleSizes> {
    let times = encoded.iter().map(|packet| packet.time);
    let (first, last) = (times.clone().min()?, times.max()?);

    // The original's packets start at an earlier key frame.
    let shown: Vec<_> = original
        .iter()
        .filter(|packet| (first..=last).contains(&packet.time))
        .collect();
    if shown.is_empty() {
        return None;
    }
    let mut original_size = shown.iter().map(|packet| packet.size).sum();
    // The encoded sample always opens with a key frame, most of the size of a still picture.
    if !shown
        .iter()
        .any(|packet| packet.is_key && packet.time == first)
    {
        let mut earlier = original.iter().filter(|packet| packet.time < first);
        original_size += earlier.rfind(|packet| packet.is_key)?.size;
    }
    Some(SampleSizes {
        encoded: encoded.iter().map(|packet| packet.size).sum(),
        original: original_size,
    })
}

struct Packet {
    is_key: bool,
    size: u64,
    stream: usize,
    /// When it's shown, or decoded if the container doesn't say, as for some in an AVI.
    time: i64,
}

impl Packet {
    /// Reads a line such as `1, 1024, 2048, 1024, 190, 0x99b65aac, F=0x0`. A key frame with no other
    /// flag leaves its flags out.
    fn read(line: &str) -> Option<Self> {
        const KEY: u32 = 1;
        const UNKNOWN_TIME: i64 = i64::MIN;

        let mut fields = line.split(',').map(str::trim);
        let stream = fields.next()?.parse().ok()?;
        let decoded = fields.next()?.parse().ok()?;
        let shown = fields.next()?.parse().ok()?;
        let size = fields.nth(1)?.parse().ok()?;
        let flags = fields
            .find_map(|field| u32::from_str_radix(field.strip_prefix("F=0x")?, 16).ok())
            .unwrap_or(KEY);
        Some(Self {
            is_key: flags & KEY != 0,
            size,
            stream,
            time: if shown == UNKNOWN_TIME {
                decoded
            } else {
                shown
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded, because the only encoder of high-efficiency AAC is Apple's.
    #[test]
    fn aac_that_becomes_high_efficiency_partway_is_noticed() {
        let changes = |container, report: &str| {
            let lengths: Vec<_> = report
                .lines()
                .filter_map(|line| frame_length(line.as_bytes()))
                .collect();
            length_changes(&lengths, container)
        };

        assert!(!changes(
            Container::Mp4,
            "#sample_rate 0: 48000\n\
             0,          0,          0,      896,     3584, 0x7cc5e918\n\
             0,        896,        896,     1024,     4096, 0xb265d8fd\n\
             0,       1920,       1920,     1024,     4096, 0xbb9627ba\n\
             0,      80768,      80768,      832,     3328, 0x06fc873c\n"
        ));
        assert!(changes(
            Container::MpegTs,
            "#sample_rate 0: 48000\n\
             0,          0,          0,     1024,     4096, 0x36cbf8f9\n\
             0,      48128,      48128,     1024,     4096, 0x42be36aa\n\
             0,      49152,      49152,     2048,     8192, 0xb285e7a9\n\
             0,      51072,      51072,     2048,     8192, 0xd31d99fb\n"
        ));
        // Only the first frame is high-efficiency, which no trim would lengthen.
        for container in [Container::Mp4, Container::MpegTs] {
            assert!(changes(
                container,
                "0,          0,          0,     2048,     8192, 0xb285e7a9\n\
                 0,       2048,       2048,     1024,     4096, 0x36cbf8f9\n\
                 0,       3072,       3072,     1024,     4096, 0x42be36aa\n"
            ));
        }
    }
}
