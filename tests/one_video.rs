use std::env;
use std::fs::{self, File};
use std::io::{self, Write};
use std::ops::ControlFlow;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, mpsc};

use clap::Parser;
use converto::cli::Cli;
use converto::convert::{Outcome, Stage};
use converto::exec::{Ending, Exec, Installed};
use converto::memory::Memory;
use converto::replace::SystemTrash;
use converto::run::Event;

use crate::files::{Folder, cut_short, text};
use crate::tools::{installed, report, tool};
use crate::videos::{CLIP, H264};

#[path = "one_video/tracks.rs"]
mod tracks;

const X265: &str = "-c:v libx265 -tag:v hvc1 -x265-params log-level=warning";
pub const HLG: &str = "arib-std-b67";
const PQ: &str = "smpte2084";
const LABEL_AS_BT709: &str =
    "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv";
/// The screen a video was made on, and its light levels, as x265 takes them.
const HDR10_DETAILS: &str = ":master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50)\
     :max-cll=1000,400";
/// Where an MP4 describes a picture in H.265.
const H265_DESCRIPTION: [&str; 7] = ["moov", "trak", "mdia", "minf", "stbl", "stsd", "hvc1"];
const H265_FRAME_START: [u8; 6] = [0, 0, 0, 1, 0x46, 1];
const H265_UNIT_START: [u8; 4] = [0, 0, 0, 1];
/// One frame's Dolby Vision data in H.265, written by `ffmpeg` from made-up values.
const DOLBY_VISION_DATA: [u8; 125] = [
    0x7C, 0x01, 0x19, 0x08, 0x09, 0x08, 0x40, 0x61, 0x36, 0x50, 0x6F, 0x00, 0x3F, 0xF8, 0x01, 0xFF,
    0xC0, 0x0F, 0xFF, 0xD0, 0x00, 0x00, 0x08, 0x00, 0x00, 0x06, 0x80, 0x00, 0x00, 0x40, 0x00, 0x00,
    0x34, 0x00, 0x00, 0x03, 0x02, 0x00, 0x00, 0x03, 0x01, 0xC9, 0x59, 0x80, 0x00, 0x0D, 0x7A, 0x89,
    0x59, 0xBE, 0x7F, 0x3A, 0xC7, 0x09, 0x59, 0x91, 0x32, 0x80, 0x00, 0x00, 0x40, 0x00, 0x00, 0x03,
    0x02, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x07, 0x0D, 0x88, 0x90, 0xC0, 0x61,
    0x82, 0x97, 0x8C, 0x23, 0x81, 0x45, 0x00, 0x00, 0x03, 0x00, 0x69, 0x8F, 0x96, 0xBF, 0xFF, 0xC0,
    0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x18, 0x08, 0x1F, 0x60, 0x38, 0x54,
    0x80, 0x30, 0x08, 0x00, 0x41, 0x09, 0x99, 0x80, 0xE1, 0x21, 0x29, 0xEB, 0x80,
];
/// One frame's HDR10+ data in H.265, with made-up values.
const HDR10_PLUS_DATA: [u8; 27] = [
    0x4E, 0x01, 0x04, 0x16, 0xB5, 0x00, 0x3C, 0x00, 0x01, 0x04, 0x01, 0x40, 0x00, 0x0C, 0x82, 0x22,
    0xE3, 0x11, 0x73, 0x88, 0xBA, 0xB0, 0xD4, 0x40, 0x01, 0x00, 0x80,
];

impl Folder {
    /// Generates a clip from a test picture and any other inputs.
    fn clip(&self, args: &str, name: &str) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let start = ["-y", "-f", "lavfi", "-i", CLIP];
        let args: Vec<_> = start.into_iter().chain(args.split_whitespace()).collect();
        tool("ffmpeg", &args, &path);
        path
    }

    /// Generates an HDR clip in H.265, with units added to the start and end of each frame.
    fn hdr_clip(
        &self,
        transfer: &str,
        details: &str,
        [start, end]: [&[u8]; 2],
        name: &str,
    ) -> PathBuf {
        let raw = self.clip(
            &format!(
                "-vf format=yuv420p10le,setparams=color_primaries=bt2020:color_trc={transfer}\
                 :colorspace=bt2020nc:range=tv \
                 -c:v libx265 -crf 1 -x265-params log-level=warning:aud=1:bframes=0{details}"
            ),
            "frames.hevc",
        );
        let bytes = fs::read(&raw).unwrap();
        let starts = bytes
            .windows(H265_FRAME_START.len())
            .enumerate()
            .filter(|(_, window)| *window == H265_FRAME_START)
            .map(|(start, _)| start);
        let ends = starts.clone().skip(1).chain([bytes.len()]);
        let unit = |unit: &[u8]| {
            if unit.is_empty() {
                Vec::new()
            } else {
                [&H265_UNIT_START, unit].concat()
            }
        };
        let frames = starts.zip(ends).flat_map(|(from, to)| {
            let (delimiter, frame) = bytes[from..to].split_at(H265_FRAME_START.len() + 1);
            [delimiter, &unit(start), frame, &unit(end)].concat()
        });
        fs::write(&raw, frames.collect::<Vec<_>>()).unwrap();

        self.wrapped(&raw, "-tag:v hvc1", name)
    }

    /// Puts raw video that has no times of its own in a container.
    fn wrapped(&self, raw: &Path, options: &str, name: &str) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let raw = raw.to_str().unwrap();
        let args = format!("-y -framerate 10 -i {raw} -c copy -bsf:v setts=ts=N/(10*TB) {options}");
        let args: Vec<_> = args.split_whitespace().collect();
        tool("ffmpeg", &args, &path);
        path
    }

    pub fn dolby_vision_clip(
        &self,
        transfer: &str,
        details: &str,
        kind: [u8; 3],
        name: &str,
    ) -> PathBuf {
        let path = self.hdr_clip(transfer, details, [&[], &DOLBY_VISION_DATA], name);
        insert(&path, &H265_DESCRIPTION, &dolby_vision_configuration(kind));
        path
    }

    fn remuxed(&self, video: &Path, name: &str) -> PathBuf {
        let path = self.path(name);
        let video = video.to_str().unwrap();
        let args = ["-y", "-i", video, "-c", "copy"];
        tool(
            "ffmpeg",
            &[&args[..], &["-strict", "unofficial"]].concat(),
            &path,
        );
        path
    }

    /// Copies a video with a filter that changes what its frames say, but not its container.
    fn refiltered(&self, video: &Path, filter: &str, name: &str) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let video = video.to_str().unwrap();
        let args = format!("-y -i {video} -c copy -tag:v hvc1 -bsf:v {filter}");
        tool("ffmpeg", &args.split(' ').collect::<Vec<_>>(), &path);
        path
    }
}

/// Adds an empty box to an MP4, which changes nothing but the size.
fn pad_to(video: &Path, size: u64) {
    let padding = u32::try_from(size - fs::metadata(video).unwrap().len()).unwrap();
    let mut file = File::options().append(true).open(video).unwrap();
    file.write_all(&padding.to_be_bytes()).unwrap();
    file.write_all(b"free").unwrap();
    file.write_all(&vec![0; padding as usize - 8]).unwrap();
}

fn converto(target: &Path, format: &str) -> Output {
    converto_with_tools_in(&env::var("PATH").unwrap(), target, &["--videos", format])
}

fn converto_with_tools_in(path: &str, target: &Path, flags: &[&str]) -> Output {
    let kind = if flags.contains(&"--images") {
        "images"
    } else {
        "videos"
    };
    Command::new(env!("CARGO_BIN_EXE_converto"))
        .arg(target)
        .args(["--only", kind, "--originals", "keep", "--mode", "fast"])
        .args(flags)
        .env("PATH", path)
        .output()
        .unwrap()
}

fn probe(entries: &str, video: &Path) -> String {
    let args = ["-of", "default=nw=1", "-show_entries", entries];
    report("ffprobe", &args, video)
}

/// Leaves out an unknown language, which only MP4 writes down.
fn sorted_details(entries: &str, video: &Path) -> String {
    let details = probe(entries, video);
    let mut lines: Vec<_> = details
        .lines()
        .filter(|line| *line != "TAG:language=und")
        .collect();
    lines.sort_unstable();
    lines.join("\n")
}

/// Writes each fraction as a number, since containers divide theirs differently.
fn hdr_details(video: &Path) -> Vec<String> {
    let entries = "stream_side_data=blue_x,blue_y,dv_bl_signal_compatibility_id,dv_profile,\
        green_x,green_y,max_average,max_content,max_luminance,min_luminance,red_x,red_y,\
        side_data_type,white_point_x,white_point_y";
    let as_number = |line: &str| {
        let (name, value) = line.split_once('=')?;
        let (top, bottom) = value.split_once('/')?;
        let number = top.parse::<f64>().ok()? / bottom.parse::<f64>().ok()?;
        Some(format!("{name}={number}"))
    };
    sorted_details(entries, video)
        .lines()
        .map(|line| as_number(line).unwrap_or_else(|| line.to_owned()))
        .collect()
}

/// The time each frame is shown.
fn frame_times(video: &Path) -> Vec<String> {
    let args = "-select_streams v:0 -of csv=p=0 -show_entries frame=pts_time";
    let args: Vec<_> = args.split(' ').collect();
    report("ffprobe", &args, video)
        .lines()
        .map(|line| line.trim_end_matches(',').to_owned())
        .collect()
}

/// A hash of the packets in each track of a kind, which change if it's encoded again.
fn hashes(kind: &str, video: &Path) -> Vec<String> {
    let args = ["-i", video.to_str().unwrap()];
    let map = format!("0:{kind}");
    let copy = ["-map", &map, "-c", "copy", "-f", "streamhash"];
    report("ffmpeg", &[&args[..], &copy].concat(), Path::new("-"))
        .lines()
        .filter(|line| !line.starts_with('#'))
        // A transport stream has numbers of its own after the hash.
        .map(|line| line.split(", S=").next().unwrap().to_owned())
        .collect()
}

/// A `dvvC` box, for a profile, the format it also plays as, and a second layer or none.
fn dolby_vision_configuration([profile, compatibility, layer]: [u8; 3]) -> [u8; 32] {
    const LEVEL: u8 = 1;

    let mut configuration = [0; 32];
    configuration[..10].copy_from_slice(b"\0\0\0\x20dvvC\x01\0");
    configuration[10] = profile << 1;
    configuration[11] = LEVEL << 3 | 0b101 | layer << 1;
    configuration[12] = compatibility << 4;
    configuration
}

/// Puts a box at the end of the one that a path of kinds leads to.
fn insert(video: &Path, path: &[&str], new: &[u8]) {
    let mut bytes = fs::read(video).unwrap();
    let mut start = 0;
    let mut end = 0;
    for kind in path {
        let found = bytes[start..]
            .windows(4)
            .position(|name| name == kind.as_bytes());
        start += found.unwrap();
        let size = &mut bytes[start - 4..start];
        let old = u32::from_be_bytes(size.try_into().unwrap());
        size.copy_from_slice(&(old + u32::try_from(new.len()).unwrap()).to_be_bytes());
        end = start - 4 + old as usize;
    }
    bytes.splice(end..end, new.iter().copied());
    fs::write(video, bytes).unwrap();
}

/// Overwrites part of the list of edits of a track, counting back from its end.
fn change_last_edit(video: &Path, track: usize, from_end: usize, new: &[u8]) {
    let mut bytes = fs::read(video).unwrap();
    let lists = bytes.windows(4).enumerate();
    let (list, _) = lists
        .filter(|(_, name)| name == b"elst")
        .nth(track)
        .unwrap();
    let size = u32::from_be_bytes(bytes[list - 4..list].try_into().unwrap());
    let start = list - 4 + size as usize - from_end;
    bytes[start..start + new.len()].copy_from_slice(new);
    fs::write(video, bytes).unwrap();
}

fn rename_codec(video: &Path) {
    let mut bytes = fs::read(video).unwrap();
    let description = bytes.windows(4).position(|name| name == b"stsd").unwrap();
    let codec = bytes[description..]
        .windows(4)
        .position(|name| name == b"avc1");
    let start = description + codec.unwrap();
    bytes[start..start + 4].copy_from_slice(b"zzzz");
    fs::write(video, bytes).unwrap();
}

#[test]
fn a_video_keeps_its_audio_and_details_in_either_format() {
    let folder = Folder::new();
    // Frames at uneven times with a long gap, two audio tracks, and the tags of an iPhone.
    let upright = folder.clip(
        &format!(
            "-f lavfi -i sine=duration=1 -f lavfi -i sine=440:duration=1 -map 0 -map 1 -map 2 \
             -vf settb=1/600,setpts=N*60+mod(N*N*7\\,40)+gte(N\\,9)*600,\
             setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709 -fps_mode passthrough -enc_time_base 1/600 \
             {H264} -c:a aac \
             -metadata:s:a:1 language=fra -metadata creation_time=2024-06-01T10:20:30Z \
             -metadata com.apple.quicktime.creationdate=2024-06-01T11:20:30+0100 \
             -metadata com.apple.quicktime.location.ISO6709=+51.5074-000.1278+011.000/ \
             -metadata com.apple.quicktime.make=Apple -metadata com.apple.quicktime.model=iPhone \
             -movflags use_metadata_tags"
        ),
        "upright.mov",
    );
    let original = folder.path("clip.MOV");
    let turn = ["-display_rotation", "90", "-i", upright.to_str().unwrap()];
    let copy =
        "-map 0 -c copy -metadata creation_time=2024-06-01T10:20:30Z -movflags use_metadata_tags";
    let args: Vec<_> = turn.into_iter().chain(copy.split(' ')).collect();
    tool("ffmpeg", &args, &original);
    let before = fs::read(&original).unwrap();
    let details = "format_tags=com.apple.quicktime.creationdate,\
        com.apple.quicktime.location.ISO6709,com.apple.quicktime.make,com.apple.quicktime.model\
        :stream=color_primaries,color_space,color_transfer,height,width\
        :stream_side_data=rotation:stream_tags=creation_time,language";
    let expected = sorted_details(details, &original);
    for detail in [
        "=+51.5074-000.1278+011.000/",
        "=Apple",
        "=iPhone",
        "=90",
        "=fra",
        "transfer=bt709",
    ] {
        assert!(expected.contains(detail), "{expected}");
    }

    for (format, stored_as) in [
        (
            "h265",
            "codec_name=hevc\ncodec_tag_string=hvc1\npix_fmt=yuv420p10le\n",
        ),
        (
            "av1",
            "codec_name=av1\ncodec_tag_string=av01\npix_fmt=yuv420p10le\n",
        ),
    ] {
        let output = converto(&original, format);

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let notices = text(&output.stderr);
        assert!(notices.starts_with("Found 1 video ("), "{notices}");
        assert_eq!(notices.lines().count(), 1, "{notices}");
        let result = folder.path("clip (converted).mp4");
        assert!(
            probe("stream=codec_name,codec_tag_string,pix_fmt", &result).starts_with(stored_as)
        );
        assert_eq!(sorted_details(details, &result), expected);
        // Where Apple's software looks, unlike the box of tags that `ffmpeg` writes itself.
        let bytes = fs::read(&result).unwrap();
        assert!(bytes.windows(12).any(|name| name == b"meta\0\0\0\x21hdlr"));
        assert_eq!(frame_times(&result), frame_times(&original));
        assert_eq!(hashes("a", &result), hashes("a", &original));
        assert_eq!(fs::read(&original).unwrap(), before);
        assert!(!folder.path(".converto").exists());
        fs::remove_file(result).unwrap();
    }
}

#[test]
fn a_last_frame_is_shown_for_as_long_as_in_the_original() {
    let folder = Folder::new();
    // It's also shown for longer than the pause partway through.
    let held = folder.clip(
        &format!(
            "-vf setpts=PTS+gt(N\\,4)*2/TB -fps_mode passthrough {H264} -bf 0 \
             -bsf:v setts=duration=if(eq(N\\,9)\\,5/TB\\,DURATION)"
        ),
        "Clips/held.mp4",
    );
    folder.remuxed(&held, "Clips/held-in-mkv.mkv");
    let edited = |milliseconds: u32, name: &str| {
        let video = folder.clip(&format!("{H264} -movie_timescale 1000"), name);
        change_last_edit(&video, 0, 12, &milliseconds.to_be_bytes());
    };
    edited(10_000, "Clips/held-by-edit.mp4");
    edited(910, "Clips/trimmed.mp4");
    // Its last frame is decoded before others. Without an edit, the picture starts two frames late, so
    // it's shown from 0.2 to 5.9 seconds.
    folder.clip(
        &format!(
            "{H264} -x264-params b-adapt=0:bframes=2 -movflags empty_moov+frag_keyframe \
             -bsf:v setts=pts=PTS:duration=if(eq(N\\,9)\\,5/TB\\,DURATION)"
        ),
        "Clips/held-without-edit.mp4",
    );
    // It's decoded last here, and the length of the track leaves out the pause just before it.
    folder.clip(
        &format!(
            "-frames:v 8 -vf setpts=PTS+gt(N\\,6)*4/TB -fps_mode passthrough {H264} \
             -x264-params b-adapt=0:bframes=2 -movflags empty_moov+delay_moov+frag_keyframe \
             -bsf:v setts=pts=PTS:duration=if(eq(N\\,7)\\,7/TB\\,DURATION)"
        ),
        "Clips/held-after-pause.mp4",
    );
    // Streaming services index the fragments, by when they're shown.
    folder.clip(
        &format!("-frames:v 8 {H264} -x264-params b-adapt=0:bframes=2 -movflags dash"),
        "Clips/indexed.mp4",
    );
    // Either the last frame is decoded just before the pause, or the first ones are out of order across
    // it.
    for (last_before_pause, options, name) in [
        (
            5,
            "-use_editlist 0 -movflags negative_cts_offsets",
            "paused-late",
        ),
        (
            1,
            "-movflags empty_moov+delay_moov+frag_keyframe",
            "paused-early",
        ),
    ] {
        folder.clip(
            &format!(
                "-vf setpts=PTS+gt(N\\,{last_before_pause})*4/TB -fps_mode passthrough \
                 {H264} -x264-params b-adapt=0:bframes=2 {options}"
            ),
            &format!("Clips/{name}.mp4"),
        );
    }

    for format in ["av1", "h265"] {
        let output = converto(&folder.path("Clips"), format);

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        for (name, seconds) in [
            ("held-after-pause.mp4", 11.7),
            ("held-by-edit.mp4", 10.0),
            ("held-in-mkv.mkv", 7.9),
            ("held-without-edit.mp4", 5.7),
            ("held.mp4", 7.9),
            ("indexed.mp4", 0.8),
            ("paused-early.mp4", 5.0),
            ("paused-late.mp4", 5.0),
            ("trimmed.mp4", 0.91),
        ] {
            let result = folder.path("Clips (converted)").join(name);
            let length = probe("format=duration", &result);
            let length: f64 = length
                .trim()
                .strip_prefix("duration=")
                .unwrap()
                .parse()
                .unwrap();
            assert!(
                (length - seconds).abs() < 0.01,
                "{name} in {format}: {length}"
            );
        }
        let ordinary = folder.path("Clips (converted)/indexed.mp4");
        let rate = probe("stream=avg_frame_rate", &ordinary);
        assert_eq!(rate, "avg_frame_rate=10/1\n", "{format}");
        fs::remove_dir_all(folder.path("Clips (converted)")).unwrap();
    }
}

#[test]
fn ordinary_tags_and_names_stay_where_players_look_for_them() {
    let folder = Folder::new();
    let original = folder.clip(
        &format!(
            "-f lavfi -i sine=duration=1 {H264} -c:a aac \
             -metadata title=Party -metadata creation_time=2024-06-01T10:20:30Z \
             -metadata:s:v title=Wide -metadata:s:a title=Commentary"
        ),
        "clip.mp4",
    );

    assert_eq!(converto(&original, "h265").status.code(), Some(0));

    let result = folder.path("clip (converted).mp4");
    let tags = "format_tags=creation_time,title:stream_tags=creation_time,name";
    assert_eq!(probe(tags, &result), probe(tags, &original));
    let bytes = fs::read(result).unwrap();
    assert!(bytes.windows(4).any(|name| name == b"\xA9nam"));
}

/// Checks that every video in `Clips` is skipped, for these reasons and in these numbers.
fn assert_skipped(folder: &Folder, reasons: &[&str]) {
    let output = converto(&folder.path("Clips"), "h265");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let summary = text(&output.stdout);
    for reason in reasons {
        assert!(
            summary.contains(&format!("  {reason}")),
            "{reason}: {summary}"
        );
    }
    assert!(!folder.path("Clips (converted)").exists());
}

#[test]
fn a_trimmed_video_keeps_the_frames_that_can_be_shown() {
    let folder = Folder::new();
    let whole = folder.clip(
        &format!("-r 30 {X265}:keyint=8:min-keyint=8:open-gop=1 -crf 1"),
        "whole.mp4",
    );
    let original = folder.path("clip.mp4");
    let from = ["-ss", "0.4", "-i", whole.to_str().unwrap()];
    let args = "-c copy -avoid_negative_ts make_zero";
    let args: Vec<_> = from.into_iter().chain(args.split(' ')).collect();
    tool("ffmpeg", &args, &original);

    let output = converto(&original, "h265");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let [original, result] =
        [original, folder.path("clip (converted).mp4")].map(|path| frame_times(&path).len());
    assert_eq!(result, original);
}

#[test]
fn details_kept_in_less_common_places_survive() {
    let folder = Folder::new();
    let original = folder.clip(
        &format!(
            "{H264} -metadata creation_time=2024-06-01T10:20:30Z -metadata make=Canon \
             -metadata com.apple.quicktime.make=Canon -movflags use_metadata_tags"
        ),
        "clip.mp4",
    );
    let mut bytes = fs::read(&original).unwrap();
    // Leaves the date in the track alone.
    let movie = bytes.windows(4).position(|name| name == b"mvhd").unwrap();
    bytes[movie + 8..movie + 12].fill(0);
    let tag = bytes.windows(13).position(|name| name == b"creation_time");
    bytes[tag.unwrap()..][..13].copy_from_slice(b"unknown__time");
    // The box where Adobe's software describes the video.
    let description =
        b"\0\0\0\x27uuid\xBE\x7A\xCF\xCB\x97\xA9\x42\xE8\x9C\x71\x99\x94\x91\xE3\xAF\xAC\
        <x:xmpmeta/>\0\0\0";
    bytes.extend(description);
    fs::write(&original, bytes).unwrap();
    assert_eq!(probe("format_tags=creation_time", &original), "");
    // How Canon, a phone, and Android describe a camera, in ways that `ffprobe` doesn't report.
    let canon =
        b"\0\0\0\x1Euuid\x85\xC0\xB6\x87\x82\x0F\x11\xE0\x81\x11\xF4\xCE\x46\x2B\x6A\x48Canon\0";
    let lens = b"\0\0\0\x10metalens\0\0\0\0";
    let track_notes = b"\0\0\0\x1Budta\0\0\0\x13\xA9cmt\0\x07\x55\xC4MyNotes";
    let nikon = b"\0\0\0\x0DNCDTNikon";
    let language = b"\0\0\0\x12elng\0\0\0\0pt-BR\0";
    let frame_rate = b"\0\0\0\x14data\0\0\0\x17\0\0\0\0\x43\x70\0\0";
    let phone = [
        &b"\0\0\0\x7Cmeta\0\0\0\x21hdlr\0\0\0\0\0\0\0\0mdta"[..],
        &[0; 13],
        b"\0\0\0\x2Fkeys\0\0\0\0\0\0\0\x01\0\0\0\x1Fmdtacom.android.capture.fps",
        b"\0\0\0\x24ilst\0\0\0\x1C\0\0\0\x01",
        frame_rate,
    ]
    .concat();
    insert(&original, &["moov", "udta"], nikon);
    insert(&original, &["moov", "trak", "mdia"], language);
    insert(
        &original,
        &["moov", "trak"],
        &[&lens[..], track_notes].concat(),
    );
    insert(&original, &["moov"], &[&canon[..], &phone].concat());

    assert_eq!(converto(&original, "h265").status.code(), Some(0));

    let result = folder.path("clip (converted).mp4");
    assert_eq!(
        probe(
            "format_tags=com.apple.quicktime.make,creation_time",
            &result
        ),
        "TAG:creation_time=2024-06-01T10:20:30.000000Z\nTAG:com.apple.quicktime.make=Canon\n"
    );
    let bytes = fs::read(result).unwrap();
    for detail in [
        &b"<x:xmpmeta/>"[..],
        canon,
        lens,
        track_notes,
        nikon,
        language,
        frame_rate,
    ] {
        assert!(
            bytes.windows(detail.len()).any(|part| part == detail),
            "{detail:?}"
        );
    }
}

#[test]
fn a_video_that_would_lose_something_is_skipped_with_the_reason() {
    let folder = Folder::new();
    let clip = |args: &str, name: &str| folder.clip(args, &format!("Clips/{name}"));
    clip(
        &format!("-vf setfield=tff {H264} -flags +ildct+ilme -x264-params weightp=0"),
        "interlaced.mp4",
    );
    clip("-c:v libx264 -pix_fmt yuv422p", "422.mp4");
    clip("-c:v libx264 -pix_fmt yuv444p", "444.mp4");
    clip("-c:v ffv1 -pix_fmt yuv420p12le", "12-bit.mkv");
    clip(&format!("-map 0 -map 0 {H264}"), "two-pictures.mp4");
    clip("-vf scale=127:96 -c:v mpeg4 -threads 1", "odd.mp4");
    clip("-f lavfi -i sine=duration=1 -map 1 -c:a aac", "sound.mp4");
    rename_codec(&clip(H264, "undecodable.mp4"));
    cut_short(&clip(H264, "cut-short.mp4"));

    // These only show in the frames themselves.
    let [plain, small, fuller_colour, wide_pixels, on_its_side] = [
        "-pix_fmt yuv420p",
        "-vf scale=64:64 -pix_fmt yuv420p",
        "-pix_fmt yuv422p",
        "-vf setsar=2 -pix_fmt yuv420p",
        "-pix_fmt yuv420p -bsf:v h264_metadata=display_orientation=insert:rotate=90",
    ]
    .map(|args| {
        let stream = folder.clip(&format!("{args} -c:v libx264 -bf 0"), "clip.h264");
        fs::read(stream).unwrap()
    });
    let picture = plain.windows(4).position(|start| start == b"\0\0\x01\x65");
    let (settings, pictures) = plain.split_at(picture.unwrap());
    let captions = b"\0\0\x01\x06\x04\x0E\xB5\0\x31GA94\x03\x41\xFF\xFC\x94\x2C\xFF\x80";
    let active_format = b"\0\0\x01\x06\x04\x09\xB5\0\x31DTG1\x41\xF9\x80";
    for (stream, name) in [
        (
            [settings, active_format, pictures].concat(),
            "active-format.mp4",
        ),
        ([&plain[..], &small].concat(), "resized.mp4"),
        ([&plain[..], &fuller_colour].concat(), "recoloured.mp4"),
        ([settings, captions, pictures].concat(), "captions.mp4"),
        // An MP4 would give the shape of the first pixels for them all.
        ([&plain[..], &wide_pixels].concat(), "stretched.ts"),
        ([&plain[..], &on_its_side].concat(), "turned.mp4"),
    ] {
        let path = folder.path("clip.h264");
        fs::write(&path, stream).unwrap();
        folder.wrapped(&path, "", &format!("Clips/{name}"));
    }

    assert_skipped(
        &folder,
        &[
            "1 interlaced",
            "4 with colours that aren't stored as 8-bit or 10-bit 4:2:0",
            "1 with several video tracks",
            "1 with Active Format Description",
            "1 with closed captions in the picture",
            "1 with an odd width or height, which H.265 can't store but recent versions of AV1's \
             encoder can (SVT-AV1 3 and later)",
            "1 with no video track",
            "1 with a picture size that changes partway",
            "2 with pixel shapes or rotations that change or disagree",
            "1 that the installed ffmpeg can't decode",
            "1 that ffprobe can't read",
        ],
    );
}

#[test]
fn hdr_and_special_pictures_that_would_lose_something_are_skipped_with_the_reason() {
    let folder = Folder::new();
    let hdr10 = folder.hdr_clip(PQ, "", [&[], &[]], "hdr10.mp4");
    for (filter, name) in [
        ("transfer_characteristics=1", "two-transfers.mp4"),
        ("colour_primaries=1", "two-primaries.mp4"),
    ] {
        folder.refiltered(
            &hdr10,
            &format!("hevc_metadata={filter}"),
            &format!("Clips/{name}"),
        );
    }
    // The container's light levels are 4000 and 800.
    let two_light_levels =
        folder.hdr_clip(PQ, HDR10_DETAILS, [&[], &[]], "Clips/two-light-levels.mp4");
    insert(
        &two_light_levels,
        &H265_DESCRIPTION,
        b"\0\0\0\x0Cclli\x0F\xA0\x03\x20",
    );
    folder.hdr_clip(PQ, "", [&HDR10_PLUS_DATA, &[]], "Clips/hdr10-plus.mp4");
    folder.dolby_vision_clip(PQ, "", [5, 0, 0], "Clips/profile-5.mp4");
    folder.dolby_vision_clip(PQ, "", [7, 6, 1], "Clips/dual-layer.mp4");
    folder.dolby_vision_clip(PQ, "", [8, 1, 0], "Clips/unknown-screen.mp4");
    folder.hdr_clip(HLG, "", [&[], &DOLBY_VISION_DATA], "Clips/undescribed.mp4");
    let transparent = folder.path("Clips/transparent.mov");
    fs::write(&transparent, include_bytes!("files/transparent-h265.mov")).unwrap();
    folder.remuxed(&transparent, "Clips/transparent.ts");
    // It turns transparent partway, and only its frames say so.
    let mut partly_transparent = fs::read(folder.clip(X265, "clip.hevc")).unwrap();
    let raw = folder.remuxed(&transparent, "transparent.hevc");
    partly_transparent.extend(fs::read(&raw).unwrap());
    fs::write(&raw, partly_transparent).unwrap();
    folder.wrapped(&raw, "", "Clips/partly-transparent.mp4");
    folder.clip(
        "-vf format=yuva420p -c:v libvpx-vp9 -crf 32 -b:v 0 -deadline realtime",
        "Clips/transparent.webm",
    );
    // `ffmpeg` capitalises the tag that says so when it copies it.
    folder.remuxed(
        &folder.path("Clips/transparent.webm"),
        "Clips/transparent-copy.webm",
    );
    folder.clip(
        "-c:v libx264 -pix_fmt yuv420p -x264-params frame-packing=3",
        "Clips/stereo.mp4",
    );

    assert_skipped(
        &folder,
        &[
            "1 in HDR10+",
            "3 in a kind of Dolby Vision that would be lost",
            "1 in Dolby Vision without the screen it was made on, which H.265 needs but AV1 doesn't",
            "3 with colours or HDR details that change partway, or disagree",
            "6 with a transparent, stereo",
        ],
    );
}

#[test]
fn hdr_and_dolby_vision_survive_in_either_format() {
    const DETAILS: [&str; 14] = [
        "blue_x=0.15",
        "blue_y=0.06",
        "green_x=0.265",
        "green_y=0.69",
        "max_average=400",
        "max_content=1000",
        "max_luminance=1000",
        "min_luminance=0.005",
        "red_x=0.68",
        "red_y=0.32",
        "side_data_type=Content light level metadata",
        "side_data_type=Mastering display metadata",
        "white_point_x=0.3127",
        "white_point_y=0.329",
    ];
    /// Some of the values in `DOLBY_VISION_DATA`.
    const FRAME: &str = "rpu_type=2\nsource_max_pq=3079\nsource_diagonal=42\n";

    let folder = Folder::new();
    let hdr10 = folder.hdr_clip(PQ, HDR10_DETAILS, [&[], &[]], "hdr10.mp4");
    // `ffprobe` calls a colour numbered 0 `reserved`, and one numbered 2 `unknown`.
    let unlabelled = "hevc_metadata=colour_primaries=0:transfer_characteristics=2\
        :matrix_coefficients=2";
    let only_in_container = folder.refiltered(&hdr10, unlabelled, "container.mp4");
    let only_in_frames = folder.path("frames.mp4");
    let mut bytes = fs::read(&hdr10).unwrap();
    let label = bytes.windows(8).position(|name| name == b"colrnclx");
    let primaries = label.unwrap() + 8;
    bytes[primaries..primaries + 2].fill(0);
    fs::write(&only_in_frames, bytes).unwrap();
    // Gives the details on its first frame only.
    let h264 = folder.clip(
        "-vf format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=smpte2084\
         :colorspace=bt2020nc:range=tv -c:v libx264 -crf 1 -x264-params mastering-display=\
         G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50):cll=1000,400",
        "h264.mp4",
    );
    // As on many discs.
    let unknown_light = HDR10_DETAILS.replace("1000,400", "0,0");
    let unknown_light = folder.hdr_clip(PQ, &unknown_light, [&[], &[]], "unlit.mp4");
    let unknown_light = folder.remuxed(&unknown_light, "light.mkv");
    let light_levels = [
        "max_average=400",
        "max_content=1000",
        "side_data_type=Content light level metadata",
    ];
    let screen_only: Vec<_> = DETAILS
        .into_iter()
        .filter(|detail| !light_levels.contains(detail))
        .collect();
    let hlg = folder.hdr_clip(HLG, "", [&[], &[]], "hlg.mp4");
    let dolby_vision_1 = folder.dolby_vision_clip(PQ, HDR10_DETAILS, [8, 1, 0], "8.1.mp4");
    let dolby_vision_in_mkv = folder.remuxed(&dolby_vision_1, "mkv.mkv");
    let dolby_vision_4 = folder.dolby_vision_clip(HLG, "", [8, 4, 0], "8.4.mp4");

    for (original, transfer, details, compatibility) in [
        (hdr10, PQ, &DETAILS[..], None),
        (only_in_container, PQ, &DETAILS, None),
        (only_in_frames, PQ, &DETAILS, None),
        (h264, PQ, &DETAILS, None),
        (unknown_light, PQ, &screen_only, None),
        (hlg, HLG, &[], None),
        (dolby_vision_1, PQ, &DETAILS, Some(1)),
        (dolby_vision_in_mkv, PQ, &DETAILS, Some(1)),
        (dolby_vision_4, HLG, &[], Some(4)),
    ] {
        for (format, profile) in [("h265", 8), ("av1", 10)] {
            let output = converto(&original, format);

            assert_eq!(output.status.code(), Some(0), "{output:?}");
            let stem = original.file_stem().unwrap().to_str().unwrap();
            let extension = original.extension().unwrap().to_str().unwrap();
            let result = folder.path(&format!("{stem} (converted).{extension}"));
            assert_eq!(
                probe(
                    "stream=color_primaries,color_range,color_space,color_transfer",
                    &result
                ),
                format!(
                    "color_range=tv\ncolor_space=bt2020nc\ncolor_transfer={transfer}\n\
                     color_primaries=bt2020\n"
                ),
                "{stem} {format}"
            );
            let dolby_vision = compatibility.map(|compatibility| {
                [
                    format!("dv_bl_signal_compatibility_id={compatibility}"),
                    format!("dv_profile={profile}"),
                    "side_data_type=DOVI configuration record".to_owned(),
                ]
            });
            let mut expected: Vec<_> = details.iter().map(ToString::to_string).collect();
            expected.extend(dolby_vision.into_iter().flatten());
            expected.sort_unstable();
            assert_eq!(hdr_details(&result), expected, "{stem} {format}");
            let frames = probe(
                "frame_side_data=rpu_type,source_diagonal,source_max_pq",
                &result,
            );
            let frame_count = if compatibility.is_some() { 10 } else { 0 };
            assert_eq!(frames, FRAME.repeat(frame_count), "{stem} {format}");
            fs::remove_file(result).unwrap();
        }
    }
}

/// The average brightness and colour of each quarter of every frame, out of 1023, as it's stored.
fn stored_colours(video: &Path) -> Vec<u16> {
    let raw = video.with_extension("yuv");
    let filter = format!("{LABEL_AS_BT709},scale=2:2:flags=area,format=yuv444p10le");
    let args = ["-y", "-i", video.to_str().unwrap(), "-vf", &filter];
    tool("ffmpeg", &args, &raw);
    let bytes = fs::read(raw).unwrap();
    let (levels, _) = bytes.as_chunks();
    levels.iter().copied().map(u16::from_le_bytes).collect()
}

#[test]
fn a_video_whose_first_frames_only_lack_a_label_is_labelled_throughout() {
    let folder = Folder::new();
    let [unlabelled, labelled] = ["null", LABEL_AS_BT709].map(|label| {
        let args = format!("-vf scale=1280:720,{label} {H264} -bf 0");
        fs::read(folder.clip(&args, "clip.h264")).unwrap()
    });
    let stream = folder.path("clip.h264");
    fs::write(&stream, [unlabelled, labelled].concat()).unwrap();
    // Otherwise `ffmpeg` drops the second half's own label.
    let original = folder.wrapped(&stream, "-tag:v avc3", "clip.mp4");
    let labels = "frame=color_primaries,color_range,color_space,color_transfer";
    let unlabelled = "color_range=unknown\ncolor_space=unknown\ncolor_primaries=unknown\n\
        color_transfer=unknown\n";
    let bt709 = "color_range=tv\ncolor_space=bt709\ncolor_primaries=bt709\ncolor_transfer=bt709\n";
    assert_eq!(
        probe(labels, &original),
        [unlabelled.repeat(10), bt709.repeat(10)].concat()
    );
    let expected = stored_colours(&original);

    for format in ["h265", "av1"] {
        let output = converto(&original, format);

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let result = folder.path("clip (converted).mp4");
        assert!(result.exists(), "{output:?}");
        assert_eq!(probe(labels, &result), bt709.repeat(20), "{format}");
        let colours = stored_colours(&result);
        assert_eq!(colours.len(), expected.len(), "{format}");
        let mut pairs = colours.iter().zip(&expected);
        // Four are one step of the original's 8 bits.
        let is_close = |(one, other): (&u16, &u16)| one.abs_diff(*other) <= 4;
        assert!(pairs.all(is_close), "{format}: {colours:?} {expected:?}");
        fs::remove_file(result).unwrap();
    }
}

/// What the container says about the colours of a video, and then what its first frame does.
fn colour_labels(video: &Path) -> [String; 2] {
    let labels = "color_primaries,color_space,color_transfer";
    let container = ["-nofind_stream_info", "-show_entries"];
    let frame = ["-read_intervals", "%+#1", "-show_entries"];
    [(&container[..], "stream"), (&frame, "frame")].map(|(args, section)| {
        let start = ["-of", "default=nw=1", "-select_streams", "V:0"];
        let entries = format!("{section}={labels}");
        report("ffprobe", &[&start, args, &[&entries]].concat(), video)
    })
}

#[test]
fn a_video_keeps_two_colour_labels_that_disagree() {
    let folder = Folder::new();
    // Its last frame is held, which takes another filter that changes the encoded picture.
    let args = format!(
        "-vf {LABEL_AS_BT709} {X265}:bframes=0 -crf 1 \
         -bsf:v setts=duration=if(eq(N\\,9)\\,5/TB\\,DURATION)"
    );
    let labelled = folder.clip(&args, "bt709.mp4");
    let relabel =
        "hevc_metadata=colour_primaries=5:transfer_characteristics=6:matrix_coefficients=6";
    let mp4 = folder.refiltered(&labelled, relabel, "mp4.mp4");
    let container = "color_space=bt709\ncolor_transfer=bt709\ncolor_primaries=bt709\n";
    let picture = "color_space=smpte170m\ncolor_primaries=bt470bg\ncolor_transfer=smpte170m\n";
    let mov = folder.refiltered(&labelled, relabel, "mov.mov");
    let mkv = folder.refiltered(&labelled, relabel, "mkv.mkv");
    let partial = folder.path("partial.mp4");
    let mut bytes = fs::read(&mp4).unwrap();
    let label = bytes.windows(8).position(|name| name == b"colrnclx");
    // Its primaries and transfer, which leaves the matrix.
    bytes[label.unwrap() + 8..][..4].copy_from_slice(b"\0\x02\0\x02");
    fs::write(&partial, bytes).unwrap();
    let only_matrix = "color_space=bt709\ncolor_transfer=unknown\ncolor_primaries=unknown\n";
    let unlabel =
        "hevc_metadata=colour_primaries=2:transfer_characteristics=2:matrix_coefficients=2";
    let unlabelled = folder.refiltered(&labelled, unlabel, "unlabelled.mp4");
    let nothing = "color_space=unknown\ncolor_primaries=unknown\ncolor_transfer=unknown\n";

    for (original, result, container, picture) in [
        (mp4, "mp4 (converted).mp4", container, picture),
        (mov, "mov (converted).mp4", container, picture),
        (mkv, "mkv (converted).mkv", container, picture),
        (partial, "partial (converted).mp4", only_matrix, picture),
        (unlabelled, "unlabelled (converted).mp4", container, nothing),
    ] {
        let expected = [container, picture];
        let result = folder.path(result);
        assert_eq!(colour_labels(&original), expected, "{original:?}");
        for format in ["h265", "av1"] {
            let output = converto(&original, format);

            assert_eq!(output.status.code(), Some(0), "{output:?}");
            assert!(result.exists(), "{output:?}");
            assert_eq!(colour_labels(&result), expected, "{original:?} {format}");
            let length = probe("format=duration", &result);
            assert!(
                length.starts_with("duration=5.9"),
                "{original:?} {format}: {length}"
            );
            fs::remove_file(&result).unwrap();
        }
    }
}

#[test]
fn a_motion_jpeg_without_a_label_is_labelled_as_macos_shows_it() {
    let folder = Folder::new();
    let picture = "color_space=bt470bg\ncolor_primaries=unknown\ncolor_transfer=unknown\n";
    let nothing = "color_space=unknown\ncolor_transfer=unknown\ncolor_primaries=unknown\n";

    // Quick Look showed each of these originals as it shows a result with these primaries.
    for (name, size, result, primaries) in [
        ("clip.mov", "720:480", "clip (converted).mp4", "smpte170m"),
        ("large.avi", "720:480", "large (converted).mp4", "bt709"),
        ("pal.avi", "704:576", "pal (converted).mp4", "bt470bg"),
        ("small.avi", "640:576", "small (converted).mp4", "smpte170m"),
    ] {
        let container = format!(
            "color_space=smpte170m\ncolor_transfer=smpte170m\ncolor_primaries={primaries}\n"
        );
        let args = format!("-vf scale={size}:out_range=pc,format=yuv420p -c:v mjpeg -q:v 1");
        let original = folder.clip(&args, name);
        assert_eq!(colour_labels(&original), [nothing, picture], "{name}");

        let output = converto(&original, "h265");

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let result = folder.path(result);
        assert!(result.exists(), "{output:?}");
        assert_eq!(colour_labels(&result), [&container, picture], "{name}");
    }
}

#[test]
fn a_video_that_only_says_how_bright_its_colours_go_converts() {
    let folder = Folder::new();
    let args = format!("-vf scale=out_range=pc,format=yuv420p,setparams=range=pc {X265} -crf 1");
    let original = folder.clip(&args, "clip.mp4");
    let labels = "frame=color_primaries,color_range";
    let expected = "color_range=pc\ncolor_primaries=unknown\n".repeat(10);
    assert_eq!(probe(labels, &original), expected);

    let output = converto(&original, "h265");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let result = folder.path("clip (converted).mp4");
    assert!(result.exists(), "{output:?}");
    assert_eq!(probe(labels, &result), expected);
}

#[test]
fn a_video_whose_full_range_is_only_in_its_container_is_skipped() {
    let folder = Folder::new();
    let unlabelled = "setparams=color_primaries=unknown:color_trc=unknown:colorspace=unknown\
        :range=unknown";
    let stream = folder.clip(&format!("-vf {unlabelled} {H264} -bf 0"), "clip.h264");
    let label = "-color_primaries bt709 -color_range pc -color_trc bt709 -colorspace bt709";
    let original = folder.wrapped(&stream, label, "clip.mp4");

    let output = converto(&original, "h265");

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let reason = "are given in two different ways";
    assert!(text(&output.stdout).contains(reason), "{output:?}");
}

#[test]
fn a_result_with_dolby_vision_data_missing_fails() {
    let folder = Folder::new();
    let original = folder.dolby_vision_clip(HLG, "", [8, 4, 0], "clip.mp4");
    let tools = tools_without_ffmpeg(&folder);
    symlink(installed("ffprobe"), tools.join("ffprobe")).unwrap();
    // Encodes as usual, then takes the data out of the frames.
    let real = installed("ffmpeg");
    let forgetful = format!(
        "real={}\n\
         case \"$*\" in *-dolbyvision*) ;; *) exec $real \"$@\";; esac\n\
         $real \"$@\" || exit\n\
         for result; do :; done\n\
         $real -v repeat+warning -i \"$result\" -c copy -bsf:v filter_units=remove_types=62 -tag:v hvc1 \
         -strict unofficial -f mp4 \"$result.new\" && /bin/mv \"$result.new\" \"$result\"",
        real.display()
    );
    write_script(&tools.join("ffmpeg"), &forgetful);

    let flags = ["--videos", "h265"];
    let output = converto_with_tools_in(tools.to_str().unwrap(), &original, &flags);

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let reason = "the result doesn't have Dolby Vision data for every frame";
    assert!(text(&output.stdout).contains(reason), "{output:?}");
    assert!(!folder.path("clip (converted).mp4").exists());
}

#[test]
fn a_video_is_skipped_if_its_edits_would_be_lost() {
    let folder = Folder::new();
    let sound = format!("-f lavfi -i sine=duration=1 -map 1 -map 0 -c:a aac {H264}");
    // An edit ends with its speed, after where it starts. One that only waits starts at -1.
    let slowed = folder.clip(&sound, "slowed.mp4");
    change_last_edit(&slowed, 0, 4, &[0, 0, 0x80, 0]);
    let commentary = folder.clip(
        &format!("-f lavfi -i sine=duration=1 -map 0 -map 1 -map 1 -c:a aac {H264}"),
        "commentary.mp4",
    );
    change_last_edit(&commentary, 2, 4, &[0, 0, 0x80, 0]);
    let late = |name: &str| folder.clip(&format!("-itsoffset 0.5 {sound}"), name);
    let joined = late("joined.mp4");
    change_last_edit(&joined, 0, 20, &[0; 4]);
    let delayed_and_cut = late("delayed-and-cut.mp4");
    change_last_edit(&delayed_and_cut, 0, 8, &10_000_i32.to_be_bytes());
    let waits_at_end = late("waits-at-end.mp4");
    change_last_edit(&waits_at_end, 0, 20, &[0; 4]);
    change_last_edit(&waits_at_end, 0, 8, &(-1_i32).to_be_bytes());
    // `ffmpeg` ignores most edits of a streamed video, and of one with a track that holds nothing.
    let streamed = |delay: &str, name: &str| {
        let format = "-movflags empty_moov+delay_moov+frag_keyframe -movie_timescale 1000";
        folder.clip(&format!("{sound} -vf setpts=PTS+{delay}/TB {format}"), name)
    };
    let streamed_twice = streamed("0.5", "streamed-twice.mp4");
    let first_half = [500_u32.to_be_bytes(), 2048_u32.to_be_bytes(), [0, 1, 0, 0]].concat();
    change_last_edit(&streamed_twice, 1, 24, &first_half.repeat(2));
    let streamed_without_start = streamed("0", "streamed-without-start.mp4");
    change_last_edit(&streamed_without_start, 1, 8, &8192_i32.to_be_bytes());
    let streamed_without_end = streamed("0", "streamed-without-end.mp4");
    change_last_edit(&streamed_without_end, 1, 12, &500_u32.to_be_bytes());
    let only_late = late("only-late.mp4");

    assert!(text(&converto(&only_late, "h265").stdout).contains("became"));
    for original in [
        slowed,
        commentary,
        joined,
        delayed_and_cut,
        waits_at_end,
        streamed_twice,
        streamed_without_start,
        streamed_without_end,
    ] {
        let output = converto(&original, "h265");
        assert!(
            text(&output.stdout).contains("skipped, because an editing app changed its speed"),
            "{output:?}"
        );
    }
}

#[test]
fn av1_keeps_an_odd_width_and_height() {
    let folder = Folder::new();
    let original = folder.clip(
        "-vf scale=127:95,setsar=1 -c:v mpeg4 -q:v 1 -threads 1",
        "clip.mp4",
    );

    let output = converto(&original, "av1");

    // SVT-AV1 can only store an odd size from version 3.
    if text(&output.stdout).contains("Source Width must be even") {
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        return;
    }
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let size = probe("stream=height,width", &folder.path("clip (converted).mp4"));
    assert_eq!(size, "width=127\nheight=95\n");
}

#[test]
fn a_damaged_video_fails_and_is_left_as_it_was() {
    let folder = Folder::new();
    // Any damage shows in the checksum that each frame has, and not always otherwise.
    let scrambled = folder.clip(&format!("{X265}:hash=1 -crf 1"), "scrambled.mp4");
    let mut bytes = fs::read(&scrambled).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle..middle + 400]
        .iter_mut()
        .for_each(|byte| *byte ^= 0x5A);
    fs::write(&scrambled, &bytes).unwrap();
    // Otherwise the result can be too large before the damage is reached.
    pad_to(&scrambled, bytes.len() as u64 * 10);
    // Ends with a whole frame, so `ffmpeg` sees nothing wrong with it.
    let cut_off = folder.clip(&format!("{H264} -bf 0 -movflags faststart"), "cut-off.mp4");
    let starts = report(
        "ffprobe",
        &["-of", "csv=p=0", "-show_entries", "packet=pos"],
        &cut_off,
    );
    let last = starts.lines().last().unwrap().trim_end_matches(',');
    let mut bytes = fs::read(&cut_off).unwrap();
    bytes.truncate(last.parse().unwrap());
    fs::write(&cut_off, bytes).unwrap();
    // Loses half of its only large frame. With several threads, `ffmpeg` has finished with that
    // frame before it notices.
    let half_lost = folder.generate(
        "color=gray:size=128x96:rate=5:duration=3,noise=alls=100:enable='eq(n,6)'",
        &[
            "-c:v",
            "libx264",
            "-crf",
            "1",
            "-pix_fmt",
            "yuv420p",
            "-x264-params",
            "b-adapt=0:bframes=3:scenecut=0:slices=2",
        ],
        "half-lost.mp4",
    );
    let frames = report(
        "ffprobe",
        &["-of", "csv=p=0", "-show_entries", "packet=size,pos"],
        &half_lost,
    );
    let (_, start) = frames
        .lines()
        .filter_map(|line| {
            let mut numbers = line.split(',').map(str::parse::<usize>);
            Some((numbers.next()?.unwrap(), numbers.next()?.unwrap()))
        })
        .max()
        .unwrap();
    let mut bytes = fs::read(&half_lost).unwrap();
    let first_half = u32::from_be_bytes(bytes[start..start + 4].try_into().unwrap());
    // Calls the second half filler, which decoders pass over.
    bytes[start + 4 + first_half as usize + 4] = 12;
    fs::write(&half_lost, bytes).unwrap();

    for original in [scrambled, cut_off, half_lost] {
        let before = fs::read(&original).unwrap();
        let output = converto(&original, "h265");

        assert_eq!(output.status.code(), Some(3), "{output:?}");
        assert!(text(&output.stdout).contains("failed"), "{output:?}");
        assert_eq!(fs::read(&original).unwrap(), before);
        let stem = original.file_stem().unwrap().to_str().unwrap();
        assert!(!folder.path(&format!("{stem} (converted).mp4")).exists());
    }
}

#[test]
fn a_file_with_several_videos_in_it_is_skipped() {
    let folder = Folder::new();
    for (args, extension) in [
        (H264, "avi"),
        (H264, "flv"),
        (H264, "mkv"),
        (H264, "mp4"),
        // Doesn't say how long it is, as when a recording is streamed.
        (&format!("{H264} -live 1"), "live.mkv"),
        ("-c:v wmv2 -q:v 1", "wmv"),
        (
            "-c:v libx264 -crf 1 -pix_fmt yuv420p -movflags empty_moov+frag_keyframe",
            "streamed.mp4",
        ),
    ] {
        let video = folder.clip(args, &format!("Clips/clip.{extension}"));
        fs::write(&video, fs::read(&video).unwrap().repeat(2)).unwrap();
    }

    let avi = fs::read(folder.clip(H264, "clip.avi")).unwrap();
    let frames = avi.windows(4).position(|name| name == b"movi").unwrap();
    // What's there instead of a length if a recording was streamed, or never finished.
    for (name, unknown) in [("streamed", 0xFF), ("unfinished", 0)] {
        let mut avi = avi.clone();
        for length in [4, frames - 4] {
            avi[length..length + 4].fill(unknown);
        }
        fs::write(folder.path(&format!("Clips/{name}.avi")), avi.repeat(2)).unwrap();
    }

    let mp4 = fs::read(folder.clip(H264, "clip.mp4")).unwrap();
    let mpeg = "-c:v mpeg2video -maxrate 9M -bufsize 1835k -threads 1";
    let mpeg = fs::read(folder.clip(mpeg, "clip.mpg")).unwrap();
    // One whose length could be the name of a box in an MP4.
    let mut long_avi = avi;
    long_avi[4..8].copy_from_slice(b"0123");
    for (name, second) in [("avi", long_avi), ("mpg", mpeg)] {
        let mixed = [&mp4[..], &second].concat();
        fs::write(folder.path(&format!("Clips/{name}.mp4")), mixed).unwrap();
    }

    let reason = "11 with several videos in one file, where ffmpeg can miss some";
    assert_skipped(&folder, &[reason]);
}

#[test]
fn damaged_sound_fails_a_video_unless_a_recording_starts_or_ends_there() {
    let folder = Folder::new();
    let sound = "-f lavfi -i anoisesrc=duration=1:amplitude=0.3 -c:a aac";
    let whole = folder.clip(&format!("{sound} {H264}"), "whole.mp4");
    let packets = report(
        "ffprobe",
        &[
            "-select_streams",
            "a",
            "-of",
            "csv=p=0",
            "-show_entries",
            "packet=size,pos",
        ],
        &whole,
    );
    let packets: Vec<Vec<usize>> = packets
        .lines()
        .map(|line| line.split(',').flat_map(str::parse).collect())
        .collect();
    let last = packets.len() - 1;
    // An edit hides the first, which is silence that the encoder added.
    for (name, damaged, converts) in [
        ("middle", vec![20], false),
        ("several", (20..35).collect(), false),
        ("start", vec![1, 2], false),
        ("ends", vec![1, last], true),
    ] {
        let mut bytes = fs::read(&whole).unwrap();
        for packet in damaged {
            let [size, start] = packets[packet][..] else {
                panic!("{packets:?}");
            };
            bytes[start..start + size]
                .iter_mut()
                .for_each(|byte| *byte ^= 0x5A);
        }
        let original = folder.path(&format!("{name}.mp4"));
        fs::write(&original, bytes).unwrap();

        let output = converto(&original, "h265");

        let status = if converts { 0 } else { 3 };
        assert_eq!(output.status.code(), Some(status), "{name}: {output:?}");
        let result = folder.path(&format!("{name} (converted).mp4"));
        assert_eq!(result.exists(), converts, "{name}: {output:?}");
    }

    // Says nothing about the sound, although it succeeds.
    let tools = tools_without_ffmpeg(&folder);
    symlink(installed("ffprobe"), tools.join("ffprobe")).unwrap();
    let real = installed("ffmpeg");
    let silent = format!(
        "case \"$*\" in *-reinit_filter*) ;; *) exec {} \"$@\";; esac",
        real.display()
    );
    write_script(&tools.join("ffmpeg"), &silent);
    let flags = ["--videos", "h265"];
    let output = converto_with_tools_in(tools.to_str().unwrap(), &whole, &flags);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
}

#[test]
fn a_date_before_1970_is_never_changed() {
    const DATE: [u8; 4] = 1_767_323_045_u32.to_be_bytes();

    let folder = Folder::new();
    let date = "creation_time=1960-01-02T03:04:05Z";
    let sound = "-f lavfi -i sine=duration=1";
    let original = |codec: &str| {
        folder.clip(
            &format!("{sound} {H264} -c:a {codec} -metadata {date} -metadata:s {date}"),
            &format!("{codec}.mov"),
        )
    };
    // When each is created and modified, for the movie, its two tracks, and what they hold.
    let count_dates = |video: &Path| {
        let bytes = fs::read(video).unwrap();
        bytes.windows(4).filter(|bytes| *bytes == DATE).count()
    };

    let becomes_mp4 = original("aac");
    assert_eq!(count_dates(&becomes_mp4), 10);
    assert_eq!(converto(&becomes_mp4, "h265").status.code(), Some(0));
    assert_eq!(count_dates(&folder.path("aac (converted).mp4")), 10);

    let becomes_mkv = original("libmp3lame");
    assert_eq!(converto(&becomes_mkv, "h265").status.code(), Some(0));
    let result = folder.path("libmp3lame (converted).mkv");
    assert_eq!(probe("format_tags=creation_time", &result), "");
}

#[test]
fn a_video_that_already_compresses_well_has_to_halve() {
    let folder = Folder::new();
    for (args, name, summary) in [
        (H264, "ordinary", "became"),
        (X265, "efficient", "wasn't shrinking enough"),
    ] {
        let original = folder.clip(args, &format!("{name}.mp4"));
        let unpadded = fs::copy(&original, folder.path("trial.mp4")).unwrap();
        pad_to(&folder.path("trial.mp4"), unpadded * 10);
        assert_eq!(
            converto(&folder.path("trial.mp4"), "h265").status.code(),
            Some(0)
        );
        let result = folder.path("trial (converted).mp4");
        let result_size = fs::metadata(&result).unwrap().len();
        fs::remove_file(result).unwrap();
        let original_size = unpadded.max(result_size) * 10 / 7;
        assert!(result_size * 10 > original_size * 5 || name == "ordinary");
        pad_to(&original, original_size);

        let output = converto(&original, "h265");

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(text(&output.stdout).contains(summary), "{output:?}");
    }
}

/// Runs the real tools, and notes how each encode of a whole video ended.
#[derive(Default)]
struct Watched {
    encodes: Mutex<Vec<Ending>>,
}

impl Exec for Watched {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        let writes_a_result = command.get_program() == "ffmpeg"
            && command
                .get_args()
                .last()
                .is_some_and(|last| Path::new(last).is_absolute());
        let ending = Installed::default().run(command, on_output)?;
        if writes_a_result {
            self.encodes.lock().unwrap().push(ending.clone());
        }
        Ok(ending)
    }
}

#[test]
fn a_video_that_would_not_shrink_enough_is_given_up_on_early() {
    let finished = Ending::Finished {
        errors: String::new(),
    };
    let folder = Folder::new();
    let moving = "testsrc2=rate=5:size=64x64";
    // As in a slideshow, whose key frames are most of its size. The picture changes at every key
    // frame, which is once in every sample.
    let still = "mandelbrot=rate=1/6:size=320x240:start_scale=0.4:end_scale=0.2:end_pts=4,fps=5";

    for (name, picture, seconds, quality, converts, encodes) in [
        ("long-and-hopeless", moving, "21", "34", false, vec![]),
        (
            "short-and-hopeless",
            moving,
            "1",
            "34",
            false,
            vec![Ending::Stopped],
        ),
        ("long", moving, "21", "1", true, vec![finished.clone()]),
        ("long-and-still", still, "21", "21", true, vec![finished]),
    ] {
        let original = folder.generate(
            picture,
            &[
                "-t", seconds, "-c:v", "libx264", "-crf", quality, "-g", "30", "-pix_fmt",
                "yuv420p",
            ],
            &format!("{name}.mp4"),
        );
        let before = fs::read(&original).unwrap();
        let flags = "--only videos --videos h265 --originals keep --mode fast";
        let args = ["converto", original.to_str().unwrap()];
        let cli = Cli::try_parse_from(args.into_iter().chain(flags.split(' '))).unwrap();
        let exec = Watched::default();
        let (events, received) = mpsc::channel();

        converto::run::run(
            &exec,
            &SystemTrash::new(Arc::default(), None, None),
            &cli.target,
            None,
            Memory::of_this_computer(),
            cli.choices().unwrap(),
            &events,
        )
        .unwrap();

        drop(events);
        let mut outcome = None;
        let mut stages = Vec::new();
        for event in received {
            match event {
                Event::Ended { outcome: ended, .. } => outcome = Some(ended),
                Event::Progressed { stage, .. } => stages.push(stage),
                _ => {}
            }
        }
        let outcome = outcome.expect("the target is a file");
        assert_eq!(stages.contains(&Stage::Sampling), seconds == "21", "{name}");
        assert_eq!(stages.contains(&Stage::Checking), converts, "{name}");
        let is_encoded = stages.iter().any(|stage| {
            matches!(stage, Stage::Encoding { encoded_frames, frames, .. }
                if encoded_frames == frames)
        });
        assert!(is_encoded || !converts, "{name}: {stages:?}");
        let is_as_expected = match outcome {
            Outcome::Converted { .. } => converts,
            Outcome::Dropped { .. } => !converts,
            _ => false,
        };
        assert!(is_as_expected, "{name}: {outcome:?}");
        assert_eq!(*exec.encodes.lock().unwrap(), encodes, "{name}");
        let result = folder.path(&format!("{name} (converted).mp4"));
        assert_eq!(result.exists(), converts);
        assert!(!folder.path(".converto").exists());
        assert_eq!(fs::read(&original).unwrap(), before);
    }
}

/// Makes a folder of links to installed tools, apart from `ffmpeg` and `ffprobe`.
fn tools_without_ffmpeg(folder: &Folder) -> PathBuf {
    let tools = folder.path("tools");
    fs::create_dir(&tools).unwrap();
    for name in ["cjxl", "djxl"] {
        symlink(installed(name), tools.join(name)).unwrap();
    }
    tools
}

fn write_script(path: &Path, script: &str) {
    fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn only_a_run_with_videos_needs_a_recent_ffmpeg() {
    let folder = Folder::new();
    let video = folder.clip(H264, "Mixed/clip.mp4");
    folder.jpeg("2", "Mixed/photo.jpg");
    let mixed = folder.path("Mixed");
    let tools = tools_without_ffmpeg(&folder);
    let path = tools.to_str().unwrap();

    let missing = converto_with_tools_in(path, &video, &["--videos", "h265"]);
    write_script(
        &tools.join("ffmpeg"),
        "echo 'ffmpeg version 6.1.1-3ubuntu5 Copyright (c) 2000-2023 the FFmpeg developers'\n\
         echo 'built with gcc 13 (Ubuntu 13.2.0-23ubuntu3)'",
    );
    let too_old = converto_with_tools_in(path, &video, &["--videos", "h265"]);
    let images = converto_with_tools_in(path, &mixed, &["--images", "jxl"]);

    for (output, problem) in [
        (missing, "`ffmpeg` isn't installed"),
        (too_old, "version 6.1"),
    ] {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let error = text(&output.stderr);
        assert!(
            error.contains(problem) && error.contains("`--only images`"),
            "{error}"
        );
    }
    assert_eq!(images.status.code(), Some(0), "{images:?}");
    assert!(folder.path("Mixed (converted)/photo.jxl").exists());
    assert!(text(&images.stdout).contains("✓      1  converted"));
}

#[test]
fn a_format_that_ffmpeg_has_no_encoder_for_is_a_wrong_command() {
    let folder = Folder::new();
    let video = folder.clip(H264, "clip.mp4");
    let tools = tools_without_ffmpeg(&folder);
    symlink(installed("ffprobe"), tools.join("ffprobe")).unwrap();
    // As in Fedora's own build.
    let real = installed("ffmpeg");
    let without_x265 = format!(
        "case \"$*\" in *-encoders*) {0} \"$@\" | /usr/bin/grep -v libx265;; *) exec {0} \"$@\";; esac",
        real.display()
    );
    write_script(&tools.join("ffmpeg"), &without_x265);
    let path = tools.to_str().unwrap();

    let h265 = converto_with_tools_in(path, &video, &["--videos", "h265"]);
    assert_eq!(h265.status.code(), Some(2), "{h265:?}");
    assert!(text(&h265.stderr).contains("without `libx265`"), "{h265:?}");
    assert!(!folder.path("clip (converted).mp4").exists());

    let av1 = converto_with_tools_in(path, &video, &["--videos", "av1"]);
    assert_eq!(av1.status.code(), Some(0), "{av1:?}");

    let unconvertible = folder.clip("-c:v libx264 -pix_fmt yuv444p", "444.mp4");
    let skipped = converto_with_tools_in(path, &unconvertible, &["--videos", "h265"]);
    assert_eq!(skipped.status.code(), Some(0), "{skipped:?}");
}
