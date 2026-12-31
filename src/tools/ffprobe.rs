use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::str::FromStr;
use std::time::Duration;

use serde::Deserialize;

use super::ffmpeg::CREATION_TIME;
use super::{Lines, Tool, ToolFailure, run, run_without_errors};
use crate::check::SUBTITLE_TOLERANCE;
use crate::exec::Exec;
use crate::scan::{
    AudioTrack, ColourLabels, Colours, Container, CoverArt, Dimensions, DolbyVision, FrameKind,
    FrameTimes, Frames, Language, Rotation, Span, Storage, SubtitleTrack, Text, Timeline, Video,
    VideoTrack,
};

/// The type of the hidden track that an MP4 keeps its chapters' titles in.
const CHAPTER_TITLES: &str = "text";
/// The types of tracks that no player shows, such as motion, places, and timecodes in an MP4. The
/// numbers are the interactive services of a broadcast.
const HIDDEN_DATA_TAGS: [&str; 13] = [
    "[11][0][0][0]",
    "[13][0][0][0]",
    "[5][0][0][0]",
    "camm",
    "dbgi",
    "djmd",
    "fdsc",
    "gpmd",
    "mebx",
    "mett",
    "rtmd",
    "rtp ",
    "tmcd",
];
/// The same, where the codec tells and not the type.
const HIDDEN_DATA_CODECS: [&str; 5] = ["dvd_nav_packet", "epg", "klv", "scte_35", "timed_id3"];
const DISPLAY_MATRIX: &str = "Display Matrix";
const DOLBY_VISION: &str = "DOVI configuration record";
/// How a square pixel is written, or one whose shape isn't known.
const ORDINARY_PIXEL_SHAPES: [&str; 3] = ["0:1", "1:1", "N/A"];
const WANTED: &str = "chapter=start_time\
    :chapter_tags=title\
    :format_tags\
    :stream=channel_layout,channels,codec_name,codec_tag_string,codec_type,color_primaries,\
color_range,color_space,color_transfer,duration,field_order,height,id,index,pix_fmt,sample_aspect_ratio,sample_rate,width\
    :stream_disposition=attached_pic,timed_thumbnails\
    :stream_tags=alpha_mode,creation_time,filename,language,mimetype,name,title\
    :stream_side_data=displaymatrix,dv_bl_signal_compatibility_id,dv_profile,el_present_flag,\
side_data_type";
const FRAMES: &str = "frame=best_effort_timestamp_time,color_primaries,color_range,color_space,\
color_transfer,duration_time,height,interlaced_frame,pix_fmt,sample_aspect_ratio,width\
    :frame_side_data=displaymatrix,side_data_type";
/// The numbers in [`STILL_HDR_DATA`](crate::scan::STILL_HDR_DATA).
const HDR_DETAILS: &str = "blue_x,blue_y,green_x,green_y,max_average,max_content,max_luminance,\
min_luminance,red_x,red_y,white_point_x,white_point_y";
/// How an MP4 stores subtitles that are only text.
pub(super) const MP4_TEXT: &str = "mov_text";
/// An MP4 ends a subtitle with one that has no text, only the length of it. Other subtitles don't
/// have that length, so this can be a whole one.
pub(super) const EMPTY_TEXT: usize = 2;
const PACKETS: &str = "packet=dts_time,duration_time,flags,pos,pts_time,size,stream_index\
    :packet_side_data=skip_samples:format=nb_streams";
const MATRIX: &str = "displaymatrix";
const SIDE_DATA_TYPE: &str = "side_data_type";
/// Names for a number that has no meaning. A label full of zeros gives `gbr`, which no 4:2:0 picture can
/// be in.
const UNKNOWN: [&str; 3] = ["gbr", "reserved", "unknown"];

impl Container {
    /// The name that `ffmpeg` and `ffprobe` read it by.
    pub(super) const fn format(self) -> &'static str {
        match self {
            Self::Asf => "asf",
            Self::Avi => "avi",
            Self::Flv => "flv",
            Self::Matroska | Self::WebM => "matroska",
            Self::Mp4 => "mov",
            Self::MpegPs => "mpeg",
            Self::MpegTs => "mpegts",
        }
    }
}

/// Reads what a video holds, without decoding it. Ignores errors that don't stop `ffprobe`, because
/// it gives one for a sound video that uses a track for its chapters.
pub fn read(exec: &impl Exec, container: Container, video: &Path) -> Result<Video, ToolFailure> {
    let mut command = command(container);
    if container == Container::Mp4 {
        command.args(["-export_xmp", "1"]);
    }
    read_report(exec, command, video)
}

/// Reads how the container describes a video's colours and HDR. A decoder can ignore it, and
/// `read` gives it only from some versions of `ffprobe`.
pub fn read_container_storage(
    exec: &impl Exec,
    container: Container,
    video: &Path,
) -> Result<Storage, ToolFailure> {
    let mut command = command(container);
    command.arg("-nofind_stream_info");
    let video = read_report(exec, command, video)?;
    let track = video.video_tracks.into_iter().next();
    Ok(track.map_or_default(|track| track.storage))
}

fn read_report(exec: &impl Exec, mut command: Command, video: &Path) -> Result<Video, ToolFailure> {
    command
        .args(["-of", "json"])
        .args(["-show_entries", &format!("{WANTED},{HDR_DETAILS}")])
        .arg(video);

    let mut report = Vec::new();
    run(exec, Tool::Ffprobe, command, &mut |bytes| {
        report.extend_from_slice(bytes);
    })?;
    serde_json::from_slice(&report)
        .map(Report::into_video)
        .map_err(|error| ToolFailure::Unreadable {
            reason: error.to_string(),
            tool: Tool::Ffprobe,
        })
}

/// Reads the frames of the first video track that are shown, by decoding all of it.
pub fn read_frames(
    exec: &impl Exec,
    container: Container,
    video: &Path,
) -> Result<Frames, ToolFailure> {
    let mut command = command(container);
    // Otherwise it decodes on one thread.
    command.args(["-threads", "0"]);
    // Unlike a lowercase one, this passes over cover art.
    command.args(["-select_streams", "V:0"]);
    if container == Container::Mp4 {
        // Otherwise frames that don't give a range get the container's.
        command.args(["-color_range", "0"]);
    }
    let mut kinds = BTreeSet::new();
    let mut times = Vec::new();
    let wanted = format!("{FRAMES},{HDR_DETAILS}");
    read_lines(exec, command, &wanted, video, |line| {
        kinds.extend(frame_kind(line));
        if line.starts_with("frame|") {
            let shown = microseconds(line, "best_effort_timestamp_time");
            times.push(shown.map(|shown| (shown, length(line))));
        }
    })?;
    let count = u64::try_from(times.len()).unwrap_or(u64::MAX);
    let times: Option<Vec<_>> = times.into_iter().collect();
    Ok(Frames {
        count,
        kinds,
        times: times.map(FrameTimes::new),
    })
}

/// Reads how a video's colours are labelled in its container and in its first frame.
pub fn read_colour_labels(
    exec: &impl Exec,
    container: Container,
    video: &Path,
) -> Result<ColourLabels, ToolFailure> {
    let mut command = command(container);
    command.args(["-select_streams", "V:0", "-read_intervals", "%+#1"]);
    let mut picture = None;
    read_lines(exec, command, FRAMES, video, |line| {
        if picture.is_none() {
            picture = frame_kind(line).map(|kind| kind.storage.colours);
        }
    })?;
    Ok(ColourLabels {
        container: read_container_storage(exec, container, video)?.colours,
        picture: picture.unwrap_or_default(),
    })
}

/// Finds when every packet of a video is played, without decoding any. That's enough for the frames
/// of a result, but some of an original's may be left out when it's decoded.
pub fn read_timeline(
    exec: &impl Exec,
    container: Container,
    file: &Path,
    video: &Video,
) -> Result<Timeline, ToolFailure> {
    let picture = video.video_tracks.first().map(|track| track.index);
    let texts: BTreeSet<_> = video
        .subtitle_tracks
        .iter()
        .filter(|track| track.codec.as_deref() == Some(MP4_TEXT))
        .map(|track| track.index)
        .collect();
    let mut frame_times = Vec::new();
    let mut last_delay = None;
    let mut text_lengths: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut timeline = Timeline::default();
    read_lines(exec, command(container), PACKETS, file, |line| {
        if let Some(count) = number(line, "nb_streams") {
            timeline.track_count = count;
        }
        if let Some(packet) = packet(line) {
            if picture == Some(packet.track) {
                let decoded = microseconds(line, "dts_time");
                timeline.decoding_start = timeline.decoding_start.or(decoded);
                if !packet.is_hidden {
                    frame_times.push((packet.start, packet.duration));
                    last_delay = decoded.map(|decoded| packet.start - decoded);
                }
            }
            let is_text = texts.contains(&packet.track);
            // Where edits join two parts, one can start before the length of the last one is over.
            if !packet.is_hidden
                && let Some(shown) = timeline.texts.get_mut(&packet.track)
                && let Some(last) = shown.last_mut()
            {
                last.end = last.end.min(packet.start);
            }
            // One that's hidden still counts, since `ffmpeg` shows the text after it too early.
            if is_text && packet.size <= EMPTY_TEXT && !packet.is_hidden {
                return;
            }
            add_packet(&mut timeline, &packet);
            if is_text && !packet.is_hidden {
                // Edits can show the same one again.
                text_lengths
                    .entry((packet.track, packet.position))
                    .or_default()
                    .push(packet.duration);
                timeline.texts.entry(packet.track).or_default().push(Text {
                    end: packet.end(),
                    size: packet.size,
                    start: packet.start,
                });
            }
        }
    })?;
    let is_decoded_last = frame_times.last() == frame_times.iter().max();
    timeline.last_frame_delay = last_delay.filter(|_| is_decoded_last);
    timeline.frame_times = FrameTimes::new(frame_times);
    for (track, shown) in &timeline.texts {
        if let Some(end) = shown.iter().map(|text| text.end).max()
            && let Some(span) = timeline.spans.get_mut(track)
        {
            span.end = end;
        }
    }

    if texts.is_empty() {
        return Ok(timeline);
    }
    let without_texts: BTreeSet<_> = texts
        .into_iter()
        .filter(|index| !timeline.texts.contains_key(index))
        .collect();
    // `ffmpeg` hides an empty subtitle in a track that was never filled, which loses nothing.
    timeline
        .hidden
        .retain(|track, _| !without_texts.contains(track));
    // With its edits ignored, a track shows any text that they hide, and how long each one lasts.
    // `ffmpeg` can give one the wrong length after an edit.
    let mut command = command(container);
    command.args(["-ignore_editlist", "1", "-select_streams", "s"]);
    read_lines(exec, command, PACKETS, file, |line| {
        let Some(packet) = packet(line) else {
            return;
        };
        if packet.size > EMPTY_TEXT && without_texts.contains(&packet.track) {
            let hidden = timeline.hidden.entry(packet.track).or_default();
            hidden.packets_before_start += 1;
        }
        let is_misread = |length: &i64| {
            Duration::from_micros(length.abs_diff(packet.duration)) > SUBTITLE_TOLERANCE
        };
        let lengths = text_lengths.get(&(packet.track, packet.position));
        if lengths.is_some_and(|lengths| lengths.iter().any(is_misread)) {
            *timeline.without_length.entry(packet.track).or_default() += 1;
        }
    })?;
    Ok(timeline)
}

/// Whether any of a track's sound can't be decoded without an error, apart from a packet at either
/// end, since a recording can start or stop partway through one.
pub fn has_damaged_sound(
    exec: &impl Exec,
    container: Container,
    video: &Path,
    index: usize,
) -> Result<bool, ToolFailure> {
    /// `ffprobe` only takes the number of this level.
    const ERRORS: &str = "16";
    const PACKETS_WITH_FRAMES: &str =
        "packet=size:packet_side_data=skip_samples:frame=nb_samples:log=level";

    let mut command = command(container);
    command
        .args(["-select_streams", &index.to_string()])
        .args(["-of", "compact", "-show_entries", PACKETS_WITH_FRAMES])
        .args(["-show_log", ERRORS])
        .arg(video);
    let mut lines = Lines::default();
    let mut sound = DecodedSound::default();
    run(exec, Tool::Ffprobe, command, &mut |bytes| {
        lines.read(bytes, |line| sound.read(&String::from_utf8_lossy(line)));
    })?;
    Ok(sound.is_damaged())
}

/// Which packets of a track of sound gave any without an error.
#[derive(Default)]
struct DecodedSound {
    frame_length: u64,
    /// How many samples are left out at the start, which can be whole packets.
    hidden_samples: u64,
    is_decoded: Vec<bool>,
}

impl DecodedSound {
    /// Reads a line for a packet, for a frame that it gave, or for an error about that frame.
    fn read(&mut self, line: &str) {
        if line.starts_with("packet|") {
            if self.is_decoded.is_empty() {
                self.hidden_samples = hidden_samples(line);
            }
            self.is_decoded.push(false);
            return;
        }
        let Some(is_decoded) = self.is_decoded.last_mut() else {
            return;
        };
        if let Some(length) = number(line, "nb_samples") {
            *is_decoded = true;
            self.frame_length = self.frame_length.max(length);
        }
        // On the frame's line in version 7.1 of `ffprobe`, and later on a line of its own.
        if line.split('|').any(|name| name == "log") {
            *is_decoded = false;
        }
    }

    fn is_damaged(&self) -> bool {
        let mut packets = self.is_decoded.iter();
        let (Some(first), Some(last)) = (
            packets.clone().position(|is_decoded| *is_decoded),
            packets.rposition(|is_decoded| *is_decoded),
        ) else {
            return true;
        };
        let hidden = self.hidden_samples / self.frame_length.max(1);
        let after_last = self.is_decoded.len() - 1 - last;
        first as u64 > hidden + 1 || after_last > 1 || self.is_decoded[first..last].contains(&false)
    }
}

fn read_lines(
    exec: &impl Exec,
    mut command: Command,
    wanted: &str,
    video: &Path,
    mut read_line: impl FnMut(&str),
) -> Result<(), ToolFailure> {
    command
        .args(["-of", "compact", "-show_entries", wanted])
        .arg(video);
    let mut lines = Lines::default();
    run_without_errors(exec, Tool::Ffprobe, command, &mut |bytes| {
        lines.read(bytes, |line| read_line(&String::from_utf8_lossy(line)));
    })
}

/// A piece of a track, with its times in microseconds.
struct Packet {
    duration: i64,
    /// How many samples to leave out from here on, which can go past this packet.
    hidden_samples: u64,
    is_hidden: bool,
    /// Where it starts in the file.
    position: Option<u64>,
    size: usize,
    start: i64,
    track: usize,
}

impl Packet {
    const fn end(&self) -> i64 {
        self.start.saturating_add(self.duration)
    }
}

fn packet(line: &str) -> Option<Packet> {
    const HIDDEN: char = 'D';
    let line = line.strip_prefix("packet|")?;
    Some(Packet {
        duration: length(line),
        hidden_samples: hidden_samples(line),
        is_hidden: field(line, "flags")?.contains(HIDDEN),
        position: number(line, "pos"),
        size: number(line, "size")?,
        // Some containers give a packet's place in the file, but not when it's shown.
        start: microseconds(line, "pts_time").or_else(|| microseconds(line, "dts_time"))?,
        track: number(line, "stream_index")?,
    })
}

fn hidden_samples(line: &str) -> u64 {
    line.split('|')
        .find_map(|field| field.split_once("skip_samples=")?.1.parse().ok())
        .unwrap_or_default()
}

/// How long a frame or packet lasts, which not every container says.
fn length(line: &str) -> i64 {
    microseconds(line, "duration_time").unwrap_or_default()
}

fn microseconds(line: &str, name: &str) -> Option<i64> {
    in_microseconds(field(line, name)?)
}

fn in_microseconds(seconds: &str) -> Option<i64> {
    // They always have six decimal places.
    seconds.replace('.', "").parse().ok()
}

fn add_packet(timeline: &mut Timeline, packet: &Packet) {
    if packet.duration == 0 && !packet.is_hidden {
        *timeline.without_length.entry(packet.track).or_default() += 1;
    }
    let span = timeline.spans.get_mut(&packet.track);
    let hidden = timeline.hidden.entry(packet.track).or_default();
    if span.is_none() {
        hidden.samples_before_start += packet.hidden_samples;
        // Otherwise, what's left out comes before the start of the video.
        hidden.is_delayed |= packet.hidden_samples > 0 && packet.start > 0;
    }
    if packet.is_hidden {
        if span.is_some() {
            hidden.has_later_packets = true;
        } else {
            hidden.packets_before_start += 1;
        }
        return;
    }
    let start = packet.start;
    let end = packet.end();
    let Some(span) = span else {
        let last = start;
        timeline
            .spans
            .insert(packet.track, Span { end, last, start });
        return;
    };
    span.end = span.end.max(end);
    span.last = span.last.max(start);
    span.start = span.start.min(start);
}

fn frame_kind(line: &str) -> Option<FrameKind> {
    let line = line.strip_prefix("frame|")?;
    let known = |name| {
        field(line, name)
            .filter(|value| !UNKNOWN.contains(value))
            .map(str::to_owned)
    };
    // Such as `side_datum/content_light_level_metadata:max_content=1000`.
    let (types, details): (Vec<_>, Vec<_>) = line
        .split('|')
        .filter_map(|field| field.strip_prefix("side_datum/")?.split_once(':'))
        .filter_map(|(_, field)| field.split_once('='))
        .partition(|&(name, _)| name == SIDE_DATA_TYPE);
    Some(FrameKind {
        dimensions: Dimensions {
            height: number(line, "height")?,
            width: number(line, "width")?,
        },
        is_interlaced: field(line, "interlaced_frame") != Some("0"),
        pixel_shape: unusual_pixel_shape(field(line, "sample_aspect_ratio").map(str::to_owned)),
        // Where a frame has several, `ffmpeg` goes by the first.
        rotation: details
            .iter()
            .find(|(name, _)| *name == MATRIX)
            .and_then(|(_, matrix)| rotation(&matrix.replace("\\n", " "))),
        storage: Storage {
            colours: Colours {
                matrix: known("color_space"),
                primaries: known("color_primaries"),
                range: known("color_range"),
                transfer: known("color_transfer"),
            },
            hdr_details: details
                .into_iter()
                .filter(|(name, _)| *name != MATRIX)
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
            pixel_format: known("pix_fmt"),
            side_data: types.into_iter().map(|(_, kind)| kind.to_owned()).collect(),
        },
    })
}

fn number<T: FromStr>(line: &str, name: &str) -> Option<T> {
    field(line, name)?.parse().ok()
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split('|')
        .find_map(|field| field.strip_prefix(name)?.strip_prefix('='))
}

fn command(container: Container) -> Command {
    let mut command = Command::new(Tool::Ffprobe.command());
    command.args(["-v", "error", "-f", container.format()]);
    command
}

#[derive(Deserialize)]
struct Report {
    #[serde(default)]
    chapters: Vec<Chapter>,
    #[serde(default)]
    format: Format,
    #[serde(default)]
    streams: Vec<Stream>,
}

#[derive(Deserialize)]
struct Chapter {
    start_time: String,
    #[serde(default)]
    tags: ChapterTags,
}

#[derive(Default, Deserialize)]
struct ChapterTags {
    /// An MKV's tag for a chapter is in capitals.
    #[serde(alias = "TITLE", default)]
    title: String,
}

#[derive(Default, Deserialize)]
struct Format {
    #[serde(default)]
    tags: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Stream {
    channel_layout: Option<String>,
    channels: Option<u32>,
    codec_name: Option<String>,
    codec_tag_string: Option<String>,
    codec_type: Option<String>,
    color_primaries: Option<String>,
    color_range: Option<String>,
    color_space: Option<String>,
    color_transfer: Option<String>,
    #[serde(default)]
    disposition: Disposition,
    duration: Option<String>,
    field_order: Option<String>,
    height: Option<u32>,
    id: Option<String>,
    index: usize,
    pix_fmt: Option<String>,
    sample_aspect_ratio: Option<String>,
    sample_rate: Option<String>,
    #[serde(default)]
    side_data_list: Vec<SideData>,
    #[serde(default)]
    tags: StreamTags,
    width: Option<u32>,
}

#[derive(Default, Deserialize)]
struct Disposition {
    #[serde(default)]
    attached_pic: u32,
    #[serde(default)]
    timed_thumbnails: u32,
}

#[derive(Default, Deserialize)]
struct StreamTags {
    #[serde(alias = "ALPHA_MODE")]
    alpha_mode: Option<String>,
    creation_time: Option<String>,
    filename: Option<String>,
    language: Option<String>,
    mimetype: Option<String>,
    name: Option<String>,
    title: Option<String>,
}

impl StreamTags {
    fn language(&self) -> Language {
        let label = self.language.as_deref();
        label.map_or_default(|label| Language::read(label.as_bytes()))
    }

    /// An MP4 keeps a track's name apart from its title.
    fn track_name(self) -> Option<String> {
        self.name.or(self.title)
    }
}

#[derive(Deserialize)]
struct SideData {
    displaymatrix: Option<String>,
    #[serde(default)]
    dv_bl_signal_compatibility_id: u32,
    #[serde(default)]
    dv_profile: u32,
    #[serde(default)]
    el_present_flag: u32,
    #[serde(flatten)]
    hdr_details: BTreeMap<String, serde_json::Value>,
    #[serde(default, rename = "side_data_type")]
    kind: String,
}

impl Report {
    fn into_video(self) -> Video {
        let mut video = Video {
            has_cut_chapters: self
                .chapters
                .iter()
                .any(|chapter| chapter.start_time.starts_with('-')),
            chapters: self
                .chapters
                .into_iter()
                .map(|chapter| chapter.tags.title)
                .collect(),
            tags: self.format.tags,
            track_count: self.streams.len(),
            ..Video::default()
        };
        let mut chapter_tracks: usize = 0;
        for stream in self.streams {
            // Some cameras give the date only to the tracks.
            if let Some(created) = &stream.tags.creation_time {
                let created = created.clone();
                video
                    .tags
                    .entry(CREATION_TIME.to_owned())
                    .or_insert(created);
            }
            match stream.codec_type.as_deref() {
                Some("attachment") => video.attachments.push(stream.index),
                // The number of channels stays unknown if `ffprobe` found no sound to go by.
                Some("audio") if stream.channels.unwrap_or(0) > 0 => {
                    video.audio_tracks.push(stream.into_audio_track());
                }
                Some("data") | None if stream.is_hidden_data() => video.hidden_tracks += 1,
                Some("data") if !video.chapters.is_empty() && stream.has_tag(CHAPTER_TITLES) => {
                    chapter_tracks += 1;
                }
                Some("subtitle") => video.subtitle_tracks.push(stream.into_subtitle_track()),
                Some("video") if stream.is_cover_art() => {
                    video.cover_art.push(stream.into_cover_art());
                }
                Some("video") => video.video_tracks.push(stream.into_video_track()),
                _ => video.unidentified_tracks += 1,
            }
        }
        // `ffprobe` only gives the chapters of one of them.
        video.unidentified_tracks += chapter_tracks.saturating_sub(1);
        video
    }
}

impl Stream {
    fn has_tag(&self, tag: &str) -> bool {
        self.codec_tag_string.as_deref() == Some(tag)
    }

    /// Whether it's data that `ffprobe` knows. It calls sound and subtitles data too if it can't
    /// tell what they are.
    fn is_hidden_data(&self) -> bool {
        let has_codec = |codec: &&str| self.codec_name.as_deref() == Some(*codec);
        HIDDEN_DATA_TAGS.iter().any(|tag| self.has_tag(tag))
            || HIDDEN_DATA_CODECS.iter().any(has_codec)
    }

    /// Pictures for a video's chapters are marked as cover art too.
    const fn is_cover_art(&self) -> bool {
        self.disposition.attached_pic != 0 && self.disposition.timed_thumbnails == 0
    }

    fn into_audio_track(self) -> AudioTrack {
        AudioTrack {
            channels: self.channels,
            codec: self.codec_name,
            index: self.index,
            language: self.tags.language(),
            layout: known(self.channel_layout),
            name: self.tags.track_name(),
            number: track_number(self.id.as_deref()),
            sample_rate: self.sample_rate,
        }
    }

    fn into_cover_art(self) -> CoverArt {
        CoverArt {
            codec: self.codec_name,
            file_name: self.tags.filename,
            index: self.index,
            media_type: self.tags.mimetype,
            name: self.tags.title,
        }
    }

    fn into_subtitle_track(self) -> SubtitleTrack {
        SubtitleTrack {
            codec: self.codec_name,
            index: self.index,
            language: self.tags.language(),
            name: self.tags.track_name(),
            number: track_number(self.id.as_deref()),
        }
    }

    fn into_video_track(self) -> VideoTrack {
        let (matrices, others): (Vec<_>, Vec<_>) = self
            .side_data_list
            .into_iter()
            .partition(|data| data.kind == DISPLAY_MATRIX);
        let is_transparent = self
            .tags
            .alpha_mode
            .as_ref()
            .is_some_and(|mode| mode != "0");
        VideoTrack {
            codec: self.codec_name,
            dimensions: self
                .height
                .zip(self.width)
                .map(|(height, width)| Dimensions { height, width }),
            dolby_vision: others
                .iter()
                .find(|data| data.kind == DOLBY_VISION)
                .map(|data| DolbyVision {
                    compatibility: data.dv_bl_signal_compatibility_id,
                    has_second_layer: data.el_present_flag != 0,
                    profile: data.dv_profile,
                }),
            field_order: self.field_order,
            is_transparent,
            index: self.index,
            language: self.tags.language(),
            length: self.duration.as_deref().and_then(in_microseconds),
            name: self.tags.track_name(),
            number: track_number(self.id.as_deref()),
            pixel_shape: unusual_pixel_shape(self.sample_aspect_ratio),
            rotation: matrices
                .iter()
                .find_map(|data| rotation(data.displaymatrix.as_deref()?)),
            storage: Storage {
                colours: Colours {
                    matrix: known(self.color_space),
                    primaries: known(self.color_primaries),
                    range: known(self.color_range),
                    transfer: known(self.color_transfer),
                },
                hdr_details: others
                    .iter()
                    .flat_map(|data| &data.hdr_details)
                    .map(|(name, value)| {
                        let text = value.as_str().map(str::to_owned);
                        (name.clone(), text.unwrap_or_else(|| value.to_string()))
                    })
                    .collect(),
                pixel_format: self.pix_fmt,
                side_data: others.into_iter().map(|data| data.kind).collect(),
            },
        }
    }
}

/// An MP4's own number for a track.
fn track_number(id: Option<&str>) -> Option<u32> {
    u32::from_str_radix(id?.strip_prefix("0x")?, 16).ok()
}

fn known(name: Option<String>) -> Option<String> {
    name.filter(|name| !UNKNOWN.contains(&name.as_str()))
}

fn unusual_pixel_shape(shape: Option<String>) -> Option<String> {
    shape.filter(|shape| !ORDINARY_PIXEL_SHAPES.contains(&shape.as_str()))
}

/// Reads a matrix printed as three numbered rows of three.
fn rotation(matrix: &str) -> Option<Rotation> {
    let numbers: Vec<i64> = matrix
        .split_whitespace()
        .filter(|word| !word.ends_with(':'))
        .map_while(|word| word.parse().ok())
        .collect();
    match numbers[..] {
        [a, b, _, c, d, ..] => Some([a, b, c, d]),
        _ => None,
    }
}
