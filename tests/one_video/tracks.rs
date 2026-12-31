use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Output;

use super::{
    H264, assert_skipped, change_last_edit, converto_with_tools_in, frame_times, hashes, insert,
    installed, probe, tools_without_ffmpeg, write_script,
};
#[cfg(target_os = "macos")]
use crate::disk::Disk;
use crate::files::{FLAT, Folder, text};
use crate::tools::{report, tool};

const MPEG2: &str = "-c:v mpeg2video -q:v 1 -maxrate 9M -bufsize 1835k -threads 1";
const CLIP: &str = "-f lavfi -i testsrc2=duration=1:rate=10:size=128x96";
const SOUND: &str = "-f lavfi -i sine=duration=1";

/// Runs `ffmpeg` on arguments separated by spaces.
fn generate(args: &str, path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let args = format!("-y {args}");
    tool("ffmpeg", &args.split_whitespace().collect::<Vec<_>>(), path);
}

fn converto(target: &Path) -> Output {
    let output = super::converto(target, "h265");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    output
}

/// What `ffprobe` finds in the tracks of a kind.
fn probe_tracks(kind: &str, entries: &str, video: &Path) -> String {
    let args = ["-of", "default=nw=1", "-select_streams", kind];
    report(
        "ffprobe",
        &[&args[..], &["-show_entries", entries]].concat(),
        video,
    )
}

/// Moves an MP4's tags, cover art among them, ahead of its tracks, so that `ffprobe` lists it first.
fn move_tags_first(video: &Path) {
    let mut bytes = fs::read(video).unwrap();
    let start = |bytes: &[u8], kind: &[u8; 4]| {
        let name = bytes.windows(4).position(|name| name == kind);
        name.unwrap() - 4
    };
    let movie = start(&bytes, b"moov");
    let tracks = movie + start(&bytes[movie..], b"trak");
    let tags = movie + start(&bytes[movie..], b"udta");
    assert!(tracks < tags);
    let size = u32::from_be_bytes(*bytes[tags..].first_chunk().unwrap()) as usize;
    bytes[tracks..tags + size].rotate_right(size);
    fs::write(video, bytes).unwrap();
}

fn subtitles(folder: &Folder) -> PathBuf {
    let path = folder.path("subtitles.srt");
    let lines =
        "1\n00:00:00,200 --> 00:00:00,500\nHello\n\n2\n00:00:00,700 --> 00:00:00,900\nBye\n";
    fs::write(&path, lines).unwrap();
    path
}

fn chapters(folder: &Folder) -> PathBuf {
    let path = folder.path("chapters.txt");
    let chapter = |start, end, title| {
        format!("[CHAPTER]\nTIMEBASE=1/1000\nSTART={start}\nEND={end}\ntitle={title}\n")
    };
    let both = [chapter(0, 500, "One"), chapter(500, 1000, "Two")].concat();
    fs::write(&path, format!(";FFMETADATA1\n{both}")).unwrap();
    path
}

#[test]
fn every_container_becomes_an_mp4_unless_its_audio_needs_an_mkv() {
    let folder = Folder::new();
    let clips = [
        ("3gp", H264, "-c:a aac", "clip.3gp.mp4"),
        (
            "avi",
            "-c:v mpeg4 -q:v 1 -bf 2 -threads 1",
            "-c:a libmp3lame",
            "clip.avi.mkv",
        ),
        ("flv", H264, "-c:a aac", "clip.flv.mp4"),
        (
            "m2ts",
            H264,
            "-c:a ac3 -mpegts_m2ts_mode 1",
            "clip.m2ts.mp4",
        ),
        ("mkv", H264, "-c:a aac", "clip.mkv.mkv"),
        ("mov", H264, "-c:a pcm_s16be", "clip.mov.mp4"),
        ("mpg", MPEG2, "-c:a mp2", "clip.mpg.mkv"),
        ("ts", MPEG2, "-c:a eac3", "clip.ts.mp4"),
        ("vob", MPEG2, "-c:a ac3", "clip.vob.mp4"),
        (
            "webm",
            "-c:v libvpx -crf 4 -b:v 10M",
            "-c:a libopus -b:a 64k",
            "clip.webm.mp4",
        ),
        ("wmv", "-c:v wmv2 -q:v 1", "-c:a wmav2", "clip.wmv.mkv"),
    ];
    for (extension, picture, sound, _) in clips {
        generate(
            &format!("{CLIP} {SOUND} {picture} {sound}"),
            &folder.path(&format!("Clips/clip.{extension}")),
        );
    }

    let output = converto(&folder.path("Clips"));

    let summary = text(&output.stdout);
    assert!(summary.contains("✓     11  converted"), "{summary}");
    assert!(
        summary.contains("3 videos became MKV, which QuickTime can't open"),
        "{summary}"
    );
    for (extension, _, _, name) in clips {
        let original = folder.path(&format!("Clips/clip.{extension}"));
        let result = folder.path(&format!("Clips (converted)/{name}"));
        let container = probe("format=format_name", &result);
        assert_eq!(
            container.contains("matroska"),
            name.ends_with("mkv"),
            "{name}: {container}"
        );
        // FLV stores AAC packets as MP4 does.
        assert_eq!(hashes("a", &result), hashes("a", &original), "{name}");
        assert_eq!(frame_times(&result).len(), 10, "{name}");
    }
}

#[test]
fn an_mkv_keeps_every_track_chapter_cover_and_attachment() {
    let folder = Folder::new();
    let [subtitles, chapters] = [subtitles(&folder), chapters(&folder)];
    let cover = folder.png(FLAT, "cover.png");
    let small_cover = folder.jpeg("2", "small.jpg");
    let font = folder.path("font.ttf");
    fs::write(&font, "not much of a font").unwrap();
    let [subtitles, chapters, cover, small_cover, font] =
        [&subtitles, &chapters, &cover, &small_cover, &font].map(|path| path.to_str().unwrap());
    let original = folder.path("film.mkv");
    // No audio track is marked as the one to play first, and one subtitle track is forced.
    generate(
        &format!(
            "{CLIP} {SOUND} -f lavfi -i sine=440:duration=1 -i {subtitles} -i {chapters} \
             -map 0 -map 1 -map 2 -map 3 -map 3 -map_metadata 4 {H264} \
             -c:a:0 flac -c:a:1 alac -c:s:0 subrip -c:s:1 ass \
             -metadata:s:a:0 language=eng -metadata:s:a:1 language=fra -metadata:s:a:1 title=Commentary \
             -metadata:s:s:0 language=deu -metadata:s:s:1 title=Signs \
             -disposition:a:0 0 -disposition:a:1 comment \
             -disposition:s:0 0 -disposition:s:1 forced -default_mode passthrough \
             -attach {cover} -metadata:s:t:0 mimetype=image/png -metadata:s:t:0 filename=cover.png \
             -metadata:s:t:0 title=Front \
             -attach {small_cover} -metadata:s:t:1 mimetype=image/jpeg \
             -metadata:s:t:1 filename=small_cover.jpg \
             -attach {font} -metadata:s:t:2 mimetype=application/x-truetype-font \
             -metadata:s:t:2 filename=font.ttf"
        ),
        &original,
    );

    converto(&original);

    let result = folder.path("film (converted).mkv");
    for kind in ["a", "s", "t"] {
        let details = "stream=codec_name,codec_type\
             :stream_disposition=attached_pic,comment,default,forced\
             :stream_tags=filename,language,mimetype,title:chapter=start_time,end_time:chapter_tags=title";
        assert_eq!(
            probe_tracks(kind, details, &result),
            probe_tracks(kind, details, &original)
        );
    }
    let covers = "stream=codec_name\
        :stream_disposition=attached_pic:stream_tags=filename,mimetype,title";
    assert_eq!(
        probe_tracks("v", covers, &result),
        "codec_name=hevc\nDISPOSITION:attached_pic=0\n\
         codec_name=png\nDISPOSITION:attached_pic=1\nTAG:filename=cover.png\nTAG:mimetype=image/png\nTAG:title=Front\n\
         codec_name=mjpeg\nDISPOSITION:attached_pic=1\nTAG:filename=small_cover.jpg\nTAG:mimetype=image/jpeg\n"
    );
    for tracks in ["a", "s", "v:1", "v:2"] {
        assert_eq!(
            hashes(tracks, &result),
            hashes(tracks, &original),
            "{tracks}"
        );
    }
}

fn element(id: &[u8], contents: &[u8]) -> Vec<u8> {
    const EIGHT_BYTE_SIZE: u64 = 1 << 56;
    let size = EIGHT_BYTE_SIZE | contents.len() as u64;
    [id, &size.to_be_bytes(), contents].concat()
}

const TAGS: [u8; 4] = [0x12, 0x54, 0xC3, 0x67];

/// Generates an MKV with sets of chapters, which take the place of its tags.
fn with_chapters(folder: &Folder, editions: &[&[u8]], name: &str) -> PathBuf {
    const CHAPTERS: [u8; 4] = [0x10, 0x43, 0xA7, 0x70];
    let editions: Vec<_> = editions
        .iter()
        .flat_map(|edition| element(&[0x45, 0xB9], edition))
        .collect();
    with_in_place_of_tags(folder, "", &element(&CHAPTERS, &editions), name)
}

/// Generates an MKV with any other options, and puts an element in the place of its tags.
fn with_in_place_of_tags(folder: &Folder, options: &str, new: &[u8], name: &str) -> PathBuf {
    const PADDING: [u8; 1] = [0xEC];
    let path = folder.path(name);
    let comment = "x".repeat(1000);
    generate(
        &format!("{CLIP} {H264} {options} -metadata comment={comment}"),
        &path,
    );
    let mut bytes = fs::read(&path).unwrap();
    // The index comes first.
    let [indexed, tags, ..] = starts(&bytes, &TAGS)[..] else {
        panic!("{name} has no tags");
    };
    bytes[indexed..indexed + 4].copy_from_slice(&new[..4]);
    let size = u16::from_be_bytes(*bytes[tags + 4..].first_chunk().unwrap()) ^ 0x4000;
    let end = tags + 6 + usize::from(size);
    let left = end - tags - new.len() - element(&PADDING, &[]).len();
    let padding = element(&PADDING, &vec![0; left]);
    bytes[tags..end].copy_from_slice(&[new, &padding].concat());
    fs::write(&path, bytes).unwrap();
    path
}

/// Writes a chapter that starts a number of tenths of a second in, with any other details.
fn chapter(number: u8, tenths: u32, details: &[u8]) -> Vec<u8> {
    let start = (tenths * 100_000_000).to_be_bytes();
    let known = [element(&[0x73, 0xC4], &[number]), element(&[0x91], &start)];
    element(&[0xB6], &[&known.concat(), details].concat())
}

#[test]
fn an_mkv_keeps_its_own_title_whatever_its_tags_call_a_series() {
    const EPISODE: u8 = 50;
    const SERIES: u8 = 70;
    const SONG: u8 = 30;
    let folder = Folder::new();
    let tag = |level, titles: &[(&str, &str)]| {
        let targets = element(&[0x63, 0xC0], &element(&[0x68, 0xCA], &[level]));
        let titles = titles.iter().flat_map(|(language, title)| {
            let name = element(&[0x45, 0xA3], b"TITLE");
            let language = element(&[0x44, 0x7A], language.as_bytes());
            let value = element(&[0x44, 0x87], title.as_bytes());
            element(&[0x67, 0xC8], &[name, language, value].concat())
        });
        let contents = targets.into_iter().chain(titles);
        element(&[0x73, 0x73], &Vec::from_iter(contents))
    };
    let episode = tag(EPISODE, &[("eng", "Episode"), ("ita", "Episodio")]);
    let series = tag(SERIES, &[("und", "Series"), ("eng", "Series")]);
    let song = tag(SONG, &[("und", "Song")]);
    let album = tag(EPISODE, &[("und", "Album")]);
    let clips = [
        ("song", "", [song, album].concat(), "Song"),
        ("tagged", "", [episode, series.clone()].concat(), "Episode"),
        (
            "titled",
            "-metadata title=Episode",
            series.clone(),
            "Episode",
        ),
        ("untitled", "", series, ""),
    ];
    for (name, options, tags, _) in &clips {
        let tags = element(&TAGS, tags);
        with_in_place_of_tags(&folder, options, &tags, &format!("Clips/{name}.mkv"));
    }

    converto(&folder.path("Clips"));

    for (name, _, _, expected) in clips {
        let result = folder.path(&format!("Clips (converted)/{name}.mkv"));
        let title = probe("format_tags=title", &result);
        let title = title.trim_end().trim_start_matches("TAG:title=");
        assert_eq!(title, expected, "{name}");
    }
    let untitled = folder.path("Clips (converted)/untitled.mkv");
    assert!(!probe("format_tags", &untitled).contains("Series"));
}

#[test]
fn an_mkv_whose_chapters_would_change_is_skipped() {
    const LINKED: [u8; 2] = [0x6E, 0x67];
    let folder = Folder::new();
    let [one, two] = [chapter(1, 0, &[]), chapter(2, 5, &[])];
    let both = [&one[..], &two].concat();
    let ordered = [element(&[0x45, 0xDD], &[1]), both.clone()].concat();
    let backwards = [&one[..], &two, &chapter(3, 3, &[])].concat();
    let names = ["One", "Un"].map(|name| element(&[0x80], &element(&[0x85], name.as_bytes())));
    let editions: [(&str, &[&[u8]]); 7] = [
        ("backwards", &[&backwards]),
        ("hidden", &[&chapter(1, 0, &element(&[0x98], &[1]))]),
        ("linked", &[&chapter(1, 0, &element(&LINKED, &[7; 16]))]),
        ("named twice", &[&chapter(1, 0, &names.concat())]),
        ("nested", &[&chapter(1, 0, &two)]),
        ("ordered", &[&ordered]),
        ("several", &[&one, &both]),
    ];
    for (name, editions) in editions {
        with_chapters(&folder, editions, &format!("Clips/{name}.mkv"));
    }

    let reason = "7 with chapters that can't be copied, such as nested ones";
    assert_skipped(&folder, &[reason]);
}

/// Generates an opening, and an episode that plays it.
fn linked_videos(folder: &Folder) -> [PathBuf; 2] {
    const ID: [u8; 3] = [0x73, 0xA4, 0x90];
    let opening = folder.path("Clips/opening.mkv");
    generate(&format!("{CLIP} {H264}"), &opening);
    let bytes = fs::read(&opening).unwrap();
    let id = bytes.windows(3).position(|bytes| bytes == ID).unwrap() + ID.len();
    let linked = element(&[0x6E, 0x67], &bytes[id..id + 16]);
    let episode = with_chapters(folder, &[&chapter(1, 0, &linked)], "Clips/episode.mkv");
    [opening, episode]
}

#[test]
fn an_mkv_that_another_one_plays_is_skipped() {
    let folder = Folder::new();
    let [opening, _] = linked_videos(&folder);

    let alone = converto(&opening);

    let reason = "another MKV is played together with it";
    assert!(text(&alone.stdout).contains(reason), "{alone:?}");
    let reason = "1 played together with another MKV, such as an opening";
    assert_skipped(&folder, &[reason]);
}

#[cfg(target_os = "macos")]
#[test]
fn an_mkv_that_another_one_plays_is_skipped_on_a_disk_that_lists_its_name_differently() {
    let folder = Folder::new();
    let [opening, episode] = linked_videos(&folder);
    let stick = folder.path("Stick");
    let _disk = Disk::mount("ExFAT", &folder.path("stick.dmg"), &stick);
    let accented = stick.join("g\u{e9}n\u{e9}rique.mkv");
    fs::copy(opening, &accented).unwrap();
    fs::copy(episode, stick.join("episode.mkv")).unwrap();

    let output = converto(&accented);

    let reason = "another MKV is played together with it";
    assert!(text(&output.stdout).contains(reason), "{output:?}");
}

#[test]
fn a_wmv_with_sound_tracks_that_only_a_region_could_tell_apart_is_skipped() {
    let folder = Folder::new();
    generate(
        &format!(
            "{CLIP} {SOUND} -map 0 -map 1 -map 1 -c:v wmv2 -q:v 1 -c:a wmav2 \
             -metadata:s:a language=por"
        ),
        &folder.path("Clips/clip.wmv"),
    );

    assert_skipped(
        &folder,
        &["1 with sound tracks that may be in the same language"],
    );
}

#[test]
fn a_language_keeps_its_region_or_script_in_either_container() {
    let folder = Folder::new();
    let subtitles = subtitles(&folder);
    // Turns each language that's written as both forms into one element for each.
    let label = |video: &Path, languages: &[(&str, &str)]| {
        let mut bytes = fs::read(video).unwrap();
        for (code, in_full) in languages {
            let joined = format!("{code}----{in_full}");
            let start = bytes
                .windows(joined.len())
                .position(|bytes| bytes == joined.as_bytes());
            let start = start.unwrap() - 4;
            let both = mkv_language(code, in_full);
            bytes[start..start + both.len()].copy_from_slice(&both);
        }
        fs::write(video, bytes).unwrap();
    };
    let has = |video: &str, label: &[u8]| {
        let bytes = fs::read(folder.path(video)).unwrap();
        bytes.windows(label.len()).any(|bytes| bytes == label)
    };

    let chinese = [("chi", "zh-Hant"), ("chi", "zh-Hans")];
    let original = folder.path("film.mkv");
    generate(
        &format!(
            "{CLIP} -i {} -map 0 -map 1 -map 1 -map 1 {H264} -write_crc32 0 \
             -metadata:s:s:0 language=chi----zh-Hant -metadata:s:s:1 language=chi----zh-Hans \
             -metadata:s:s:2 language=fil----fil -metadata:s:s:0 LANGUAGX=chi",
            subtitles.display()
        ),
        &original,
    );
    label(&original, &chinese);
    label(&original, &[("fil", "fil")]);
    // `ffmpeg` can't write a tag with this name, which it reads in place of the language.
    let mut bytes = fs::read(&original).unwrap();
    let end_of_name = starts(&bytes, b"UAGX")[0];
    bytes[end_of_name..end_of_name + 4].copy_from_slice(b"UAGE");
    fs::write(&original, bytes).unwrap();
    converto(&original);
    for (code, in_full) in chinese {
        let language = mkv_language(code, in_full);
        assert!(has("film (converted).mkv", &language), "{in_full}");
    }
    let language = "stream_tags=language";
    assert_eq!(
        probe_tracks("s", language, &folder.path("film (converted).mkv")),
        "TAG:language=chi\nTAG:language=chi\nTAG:language=fil\n"
    );

    let original = folder.path("clip.webm");
    generate(
        &format!(
            "{CLIP} {SOUND} -map 0 -map 1 -map 1 -c:v libvpx -crf 4 -b:v 10M -c:a libopus \
             -b:a 64k -write_crc32 0 -metadata:s:a:0 language=por----pt-BR \
             -metadata:s:a:1 language=en_GB"
        ),
        &original,
    );
    label(&original, &[("por", "pt-BR")]);
    converto(&original);
    let mp4_language = b"\0\0\0\x12elng\0\0\0\0pt-BR\0";
    assert!(has("clip (converted).mp4", mp4_language));
    assert!(has(
        "clip (converted).mp4",
        b"\0\0\0\x12elng\0\0\0\0en_GB\0"
    ));

    // `ffmpeg` writes Apple's old code for traditional Chinese in a MOV.
    let original = folder.path("old.mov");
    generate(
        &format!("{CLIP} {SOUND} {H264} -c:a aac -metadata:s:a:0 language=chi"),
        &original,
    );
    converto(&original);
    assert!(has(
        "old (converted).mp4",
        b"\0\0\0\x14elng\0\0\0\0zh-Hant\0"
    ));

    let original = folder.path("song.mp4");
    generate(
        &format!(
            "{SOUND} {CLIP} {H264} -map 0 -map 1 -c:a libmp3lame -metadata:s:a:0 language=por"
        ),
        &original,
    );
    insert(&original, &["moov", "trak", "mdia"], mp4_language);
    converto(&original);
    let language = mkv_language("por", "pt-BR");
    assert!(has("song (converted).mkv", &language));
}

/// Both forms of a track's language, as an MKV stores them.
fn mkv_language(code: &str, in_full: &str) -> Vec<u8> {
    let element = |id: u8, text: &str| {
        let size = 0x80 | u8::try_from(text.len()).unwrap();
        [&[0x22, 0xB5, id, size], text.as_bytes()].concat()
    };
    [element(0x9C, code), element(0x9D, in_full)].concat()
}

#[test]
fn a_mov_keeps_its_subtitles_chapters_and_cover_art_in_either_container() {
    let folder = Folder::new();
    let [subtitles, chapters] = [subtitles(&folder), chapters(&folder)];
    let cover = folder.png(FLAT, "cover.png");
    let [subtitles, chapters, cover] =
        [&subtitles, &chapters, &cover].map(|path| path.to_str().unwrap());
    let details = "chapter=start_time,end_time:chapter_tags=title";

    let original = folder.path("with-subtitles.mp4");
    generate(
        &format!(
            "{CLIP} {SOUND} -i {subtitles} -i {cover} -i {chapters} -map 0 -map 1 -map 2 -map 3 \
             -map_metadata 4 {H264} -c:a aac -c:s mov_text -metadata:s:s:0 language=fra \
             -metadata location=+51.5007-000.1246/ \
             -c:v:1 copy -disposition:v:1 attached_pic"
        ),
        &original,
    );
    // Near the bottom of the picture, where some apps put them.
    let mut bytes = fs::read(&original).unwrap();
    let headers = starts(&bytes, b"tkhd");
    let down = headers[2] + 4 + 40 + 7 * 4;
    bytes[down..down + 4].copy_from_slice(&(70_u32 << 16).to_be_bytes());
    fs::write(&original, bytes).unwrap();
    let output = converto(&original);
    assert!(!text(&output.stdout).contains("hidden data"), "{output:?}");
    let result = folder.path("with-subtitles (converted).mp4");
    // The matrix that moves each track, and its size.
    let places = |video: &Path| {
        let bytes = fs::read(video).unwrap();
        let headers = starts(&bytes, b"tkhd").into_iter();
        let places = headers.map(|start| bytes[start + 44..start + 88].to_owned());
        places.collect::<Vec<_>>()
    };
    assert_eq!(places(&result)[..3], places(&original)[..3]);
    assert_eq!(probe(details, &result), probe(details, &original));
    let subtitle = "stream=codec_name:stream_tags=language";
    assert_eq!(
        probe_tracks("s", subtitle, &result),
        "codec_name=mov_text\nTAG:language=fra\n"
    );
    for tracks in ["a", "s", "v:1"] {
        assert_eq!(
            hashes(tracks, &result),
            hashes(tracks, &original),
            "{tracks}"
        );
    }

    // A MOV's chapters share a handler with its subtitles, whose label says who they're for.
    let original = folder.path("for-the-deaf.mov");
    generate(
        &format!(
            "{CLIP} {SOUND} -i {subtitles} -i {chapters} -map 2 -map 1 -map 0 -map_metadata 3 \
             {H264} -c:a aac -c:s mov_text"
        ),
        &original,
    );
    let label = b"\0\0\0\x3Eudta\0\0\0\x36tagcpublic.accessibility.describes-music-and-sound";
    insert(&original, &["moov", "trak"], label);
    converto(&original);
    let bytes = fs::read(folder.path("for-the-deaf (converted).mp4")).unwrap();
    let has = |track: &[u8], part: &[u8]| track.windows(part.len()).any(|found| found == part);
    let starts = bytes.windows(4).enumerate();
    let starts = starts.filter(|(_, name)| name == b"trak");
    let labelled: Vec<_> = starts
        .map(|(start, _)| {
            let size = u32::from_be_bytes(*bytes[start - 4..].first_chunk().unwrap());
            &bytes[start..start - 4 + size as usize]
        })
        .filter(|track| has(track, &label[16..]))
        .collect();
    assert_eq!(labelled.len(), 1);
    assert!(has(labelled[0], b"sbtl"));

    let original = folder.path("with-mp3.mp4");
    generate(
        &format!(
            "{CLIP} {SOUND} -i {cover} -i {chapters} -map 0 -map 1 -map 2 -map_metadata 3 {H264} \
             -c:a libmp3lame -c:v:1 copy -disposition:v:1 attached_pic"
        ),
        &original,
    );
    move_tags_first(&original);
    converto(&original);
    let result = folder.path("with-mp3 (converted).mkv");
    assert_eq!(probe(details, &result), probe(details, &original));
    assert_eq!(frame_times(&result).len(), 10);
    for (tracks, original_tracks) in [("a", "a"), ("v:1", "v:0")] {
        assert_eq!(
            hashes(tracks, &result),
            hashes(original_tracks, &original),
            "{tracks}"
        );
    }
    let is_cover = "stream_disposition=attached_pic";
    assert_eq!(
        probe_tracks("v:1", is_cover, &result),
        "DISPOSITION:attached_pic=1\n"
    );
}

fn mp4_box(kind: [u8; 4], contents: &[&[u8]]) -> Vec<u8> {
    let contents = contents.concat();
    let size = u32::try_from(contents.len() + 8).unwrap();
    [&size.to_be_bytes(), &kind[..], &contents].concat()
}

/// A picture as a tag's value, after its type.
fn picture_box(kind: u32, picture: &[u8]) -> Vec<u8> {
    mp4_box(*b"data", &[&kind.to_be_bytes(), &[0; 4], picture])
}

/// A movie's tags as Apple's software writes them, with only cover art.
fn apple_cover(pictures: &[u8]) -> Vec<u8> {
    let name = mp4_box(*b"mdta", &[b"com.apple.quicktime.artwork"]);
    mp4_box(
        *b"meta",
        &[
            &mp4_box(*b"hdlr", &[&[0; 8], b"mdta", &[0; 13]]),
            &mp4_box(*b"keys", &[&[0; 4], &1_u32.to_be_bytes(), &name]),
            &mp4_box(*b"ilst", &[&mp4_box(1_u32.to_be_bytes(), &[pictures])]),
        ],
    )
}

#[test]
fn cover_art_in_an_apple_tag_is_kept_once_or_its_video_is_skipped() {
    const JPEG: u32 = 13;
    /// How Apple's software stores a HEIC, which `ffmpeg` leaves out.
    const UNNAMED: u32 = 0;

    let folder = Folder::new();
    let jpeg = fs::read(folder.jpeg("2", "cover.jpg")).unwrap();
    let png = folder.png(FLAT, "cover.png");
    let tagged = folder.path("tagged.mov");
    generate(&format!("{CLIP} {H264}"), &tagged);
    let twice = folder.path("twice.mp4");
    generate(
        &format!(
            "{CLIP} {SOUND} -i {} -map 0 -map 1 -map 2 {H264} -c:a aac -c:v:1 copy \
             -disposition:v:1 attached_pic",
            png.display()
        ),
        &twice,
    );
    for (original, covers) in [(tagged, 1), (twice, 2)] {
        insert(
            &original,
            &["moov"],
            &apple_cover(&picture_box(JPEG, &jpeg)),
        );
        let expected = &hashes("v", &original)[1..];
        assert_eq!(expected.len(), covers);

        converto(&original);

        let name = original.file_stem().unwrap().to_str().unwrap();
        let result = folder.path(&format!("{name} (converted).mp4"));
        assert_eq!(&hashes("v", &result)[1..], expected, "{name}");
    }

    let heic = picture_box(UNNAMED, b"a HEIC");
    let both = apple_cover(&[&picture_box(JPEG, &jpeg)[..], &heic].concat());
    let original = folder.path("heic.mov");
    generate(&format!("{CLIP} {H264}"), &original);
    insert(&original, &["moov"], &both);
    converto(&original);
    let result = folder.path("heic (converted).mp4");
    let bytes = fs::read(&result).unwrap();
    assert!(bytes.windows(heic.len()).any(|part| part == heic));
    assert_eq!(starts(&bytes, &jpeg[..4]).len(), 1);

    let in_itunes_tags = mp4_box(
        *b"meta",
        &[
            &mp4_box(*b"hdlr", &[&[0; 8], b"mdirappl", &[0; 9]]),
            &mp4_box(*b"ilst", &[&mp4_box(*b"covr", &[&heic])]),
        ],
    );
    for (name, sound, tags) in [
        ("itunes", "aac", mp4_box(*b"udta", &[&in_itunes_tags])),
        ("needs-an-mkv", "libmp3lame", apple_cover(&heic)),
    ] {
        let original = folder.path(&format!("{name}.mov"));
        generate(&format!("{CLIP} {SOUND} {H264} -c:a {sound}"), &original);
        insert(&original, &["moov"], &tags);
        let output = converto(&original);
        let reason = "its cover art is in a format that converto can't copy";
        assert!(text(&output.stdout).contains(reason), "{name}: {output:?}");
    }
}

/// Generates an MP4 in fragments, as streaming services store them.
fn streamed(folder: &Folder, brand: &str, name: &str) -> PathBuf {
    let path = folder.path(name);
    generate(
        &format!(
            "{CLIP} {SOUND} {H264} -g 5 -c:a aac -metadata:s:a:0 language=fra \
             -movflags empty_moov+default_base_moof+frag_keyframe+global_sidx -brand {brand}"
        ),
        &path,
    );
    path
}

/// Finds where each box or element of a kind says so.
fn starts(bytes: &[u8], kind: &[u8]) -> Vec<usize> {
    let names = bytes.windows(4).enumerate();
    names
        .filter_map(|(start, name)| (name == kind).then_some(start))
        .collect()
}

#[test]
fn a_streamed_mp4_keeps_its_tracks_whatever_its_brand() {
    let folder = Folder::new();
    for brand in ["cmfc", "msdh", "piff"] {
        let original = streamed(&folder, brand, &format!("{brand}.mp4"));

        converto(&original);

        let result = folder.path(&format!("{brand} (converted).mp4"));
        assert_eq!(frame_times(&result), frame_times(&original));
        assert_eq!(hashes("a", &result), hashes("a", &original));
        let language = "stream_tags=language";
        assert_eq!(
            probe_tracks("a", language, &result),
            "TAG:language=fra\n",
            "{brand}"
        );
    }
}

#[test]
fn a_streamed_mp4_that_would_lose_something_is_skipped_with_the_reason() {
    let folder = Folder::new();
    let changed = |name: &str, change: &dyn Fn(&mut Vec<u8>)| {
        let path = streamed(&folder, "cmfc", &format!("Clips/{name}"));
        let mut bytes = fs::read(&path).unwrap();
        change(&mut bytes);
        fs::write(path, bytes).unwrap();
    };
    // `ffmpeg` stops there, and says nothing about the rest.
    changed("bad-fragment.mp4", &|bytes| {
        let fragment = starts(bytes, b"moof")[1];
        bytes[fragment - 4..fragment].copy_from_slice(&4_u32.to_be_bytes());
    });
    changed("cut-short.mp4", &|bytes| {
        let picture = starts(bytes, b"mdat")[1];
        bytes.truncate(picture + 100);
    });
    changed("cut-between-fragments.mp4", &|bytes| {
        let fragment = starts(bytes, b"moof")[1];
        bytes.truncate(fragment - 4);
    });
    changed("hidden-fragment.mp4", &|bytes| {
        let picture = starts(bytes, b"mdat")[0];
        let end = starts(bytes, b"mfra")[0];
        let length = u32::try_from(end - picture).unwrap();
        bytes[picture - 4..picture].copy_from_slice(&length.to_be_bytes());
    });
    changed("missing-picture.mp4", &|bytes| {
        let picture = starts(bytes, b"mdat")[1];
        bytes.truncate(picture - 4);
    });
    changed("only-a-header.mp4", &|bytes| {
        let fragment = starts(bytes, b"moof")[0];
        bytes.truncate(fragment - 4);
    });
    changed("encrypted-sound.mp4", &|bytes| {
        let format = starts(bytes, b"mp4a")[0];
        bytes[format..format + 4].copy_from_slice(b"enca");
    });

    assert_skipped(&folder, &["1 encrypted", "6 damaged"]);
}

/// Older versions of `ffmpeg` can't write one.
const STREAMED_TTML: &[u8] = include_bytes!("../files/streamed-ttml.mp4");

#[test]
fn streamed_subtitles_are_kept_unless_ffmpeg_cannot_tell_how_long_they_last() {
    let folder = Folder::new();
    let text = folder.path("text.mp4");
    generate(
        &format!(
            "{CLIP} -i {} {H264} -g 5 -c:s mov_text \
             -movflags empty_moov+default_base_moof+frag_keyframe",
            subtitles(&folder).display()
        ),
        &text,
    );
    let ttml = folder.path("ttml.mp4");
    fs::write(&ttml, STREAMED_TTML).unwrap();

    for original in [text, ttml] {
        let output = converto(&original);

        let name = original.file_stem().unwrap().to_str().unwrap();
        let result = folder.path(&format!("{name} (converted).mp4"));
        let lengths = probe_tracks("s", "packet=duration_time", &original);
        if lengths.starts_with("duration_time=N/A") {
            let reason = "the installed ffmpeg can't tell how long its subtitles last";
            assert!(super::text(&output.stdout).contains(reason), "{output:?}");
            assert!(!result.exists());
            continue;
        }
        assert_eq!(frame_times(&result), frame_times(&original));
        assert_eq!(hashes("s", &result), hashes("s", &original));
        // The hashes don't cover these.
        let without_length = |lengths: &str| lengths.matches("N/A").count();
        assert_eq!(
            without_length(&probe_tracks("s", "packet=duration_time", &result)),
            without_length(&lengths)
        );
    }
}

#[test]
fn streamed_subtitles_keep_their_times_when_the_picture_starts_later() {
    let folder = Folder::new();
    let original = folder.path("clip.mp4");
    // Without an edit, frames out of order make the picture start late.
    generate(
        &format!(
            "{CLIP} -i {} {H264} -bf 2 -c:s mov_text -movflags frag_keyframe",
            subtitles(&folder).display()
        ),
        &original,
    );

    let output = converto(&original);

    let result = folder.path("clip (converted).mp4");
    assert!(result.exists(), "{output:?}");
    let shown = |video: &Path| {
        let args = ["-i", video.to_str().unwrap()];
        let read = ["-map", "0:s", "-f", "srt"];
        report("ffmpeg", &[&args[..], &read].concat(), Path::new("-"))
    };
    assert_eq!(shown(&result), shown(&original));
}

#[test]
fn a_result_whose_last_subtitle_is_lost_or_cut_short_fails() {
    let folder = Folder::new();
    let subtitles = |name: &str, last: &str| {
        let path = folder.path(name);
        let first = "1\n00:00:00,200 --> 00:00:00,500\nHello\n\n";
        fs::write(&path, format!("{first}{last}")).unwrap();
        path
    };
    // In an MP4, a subtitle this short would have no text.
    let whole = subtitles("whole.srt", "2\n00:00:00,700 --> 00:00:00,900\nNo\n");
    let original = folder.path("clip.mkv");
    generate(
        &format!("{CLIP} -i {} {H264} -c:s subrip", whole.display()),
        &original,
    );
    let tools = tools_without_ffmpeg(&folder);
    symlink(installed("ffprobe"), tools.join("ffprobe")).unwrap();

    for damaged in [
        subtitles("lost.srt", ""),
        subtitles("cut-short.srt", "2\n00:00:00,700 --> 00:00:00,750\nNo\n"),
    ] {
        // Copies the subtitles as usual, then puts the damaged ones in their place.
        let forgetful = format!(
            "real={}\n\
             case \"$*\" in *0:s*) ;; *) exec $real \"$@\";; esac\n\
             $real \"$@\" || exit\n\
             for result; do :; done\n\
             $real -v repeat+warning -i \"$result\" -i {} -map 0:v -map 1 -c copy -f matroska \
             \"$result.new\" && /bin/mv \"$result.new\" \"$result\"",
            installed("ffmpeg").display(),
            damaged.display()
        );
        write_script(&tools.join("ffmpeg"), &forgetful);

        let flags = ["--videos", "h265"];
        let output = converto_with_tools_in(tools.to_str().unwrap(), &original, &flags);

        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let reason = "the result doesn't last as long";
        assert!(text(&output.stdout).contains(reason), "{output:?}");
        assert!(!folder.path("clip (converted).mkv").exists());
    }
}

/// Gives it a second before the start, and then the 900 ms that `subtitles` last.
fn delay_first_track(video: &Path) {
    replace_first_edit(video, &[(1000, -1), (900, 0)]);
}

/// Each new one is how many milliseconds it lasts, and where it starts in the track. That's in
/// microseconds for subtitles, or -1 to wait.
fn replace_first_edit(video: &Path, new: &[(u32, i32)]) {
    let mut edits = u32::try_from(new.len()).unwrap().to_be_bytes().to_vec();
    for (length, start) in new {
        edits.extend([length.to_be_bytes(), start.to_be_bytes(), [0, 1, 0, 0]].concat());
    }
    let added = vec![0; 12 * (new.len() - 1)];
    insert(video, &["moov", "trak", "edts", "elst"], &added);
    change_last_edit(video, 0, edits.len(), &edits);
}

#[test]
fn an_mp4_converts_with_an_empty_text_track_unless_an_edit_spoils_its_text() {
    let folder = Folder::new();
    let unused = folder.path("unused.vtt");
    fs::write(&unused, "WEBVTT\n").unwrap();
    let clip = |name: &str, maps: &str| {
        let path = folder.path(&format!("Clips/{name}.mp4"));
        let inputs = format!(
            "-i {} -i {}",
            unused.display(),
            subtitles(&folder).display()
        );
        let format = format!("{H264} -c:s mov_text -movie_timescale 1000");
        generate(&format!("{CLIP} {inputs} {maps} {format}"), &path);
        path
    };
    clip("beside", "-map 0 -map 1 -map 2");
    delay_first_track(&clip("delayed", "-map 1 -map 0"));
    clip("unused", "-map 0 -map 1");
    let edits = [
        // Hidden like the one empty subtitle in the others.
        ("hidden", vec![(0, 0)]),
        ("ends before any text", vec![(200, 0)]),
        // `ffmpeg` would show the first text too early.
        ("starts before the text", vec![(800, 100_000)]),
        // Some versions of `ffmpeg` give the first of these the length of the gap before it.
        ("shows a text twice", vec![(300, 200_000); 2]),
    ];
    for (name, edits) in edits {
        replace_first_edit(&clip(name, "-map 2 -map 0"), &edits);
    }

    let output = converto(&folder.path("Clips"));

    let result = |name| folder.path(&format!("Clips (converted)/{name}.mp4"));
    for name in ["beside", "delayed", "unused"] {
        assert!(result(name).exists(), "{name}: {output:?}");
    }
    for name in ["hidden", "ends before any text", "starts before the text"] {
        assert!(!result(name).exists(), "{name}: {output:?}");
    }
    let twice = result("shows a text twice");
    if twice.exists() {
        let times = probe_tracks("s", "packet=pts_time,duration_time", &twice);
        assert!(
            times.contains("pts_time=0.000000\nduration_time=0.300000\npts_time=0.300000\nduration_time=0.300000"),
            "{times}"
        );
    }
}

#[test]
fn delayed_subtitles_keep_their_times_or_the_video_is_skipped() {
    let folder = Folder::new();
    let original = folder.path("clip.mp4");
    generate(
        &format!(
            "{CLIP} -i {} -map 1 -map 0 {H264} -c:s mov_text -movie_timescale 1000",
            subtitles(&folder).display()
        ),
        &original,
    );
    delay_first_track(&original);
    let cut = folder.path("cut.mp4");
    fs::copy(&original, &cut).unwrap();
    // Ends partway through the last subtitle, but `ffmpeg` would show the whole of it.
    change_last_edit(&cut, 0, 12, &800_u32.to_be_bytes());
    let has_every_time = |video: &Path| {
        let times = probe_tracks("s", "packet=pts_time,duration_time", video);
        [
            "1.200000\nduration_time=0.300000",
            "1.700000\nduration_time=0.200000",
        ]
        .iter()
        .all(|time| times.contains(time))
    };

    let output = converto(&cut);

    assert!(
        super::text(&output.stdout).contains("skipped"),
        "{output:?}"
    );

    let output = converto(&original);

    let result = folder.path("clip (converted).mp4");
    if has_every_time(&original) {
        assert!(has_every_time(&result), "{output:?}");
        return;
    }
    let reason = "the installed ffmpeg can't tell how long its subtitles last";
    assert!(super::text(&output.stdout).contains(reason), "{output:?}");
    assert!(!result.exists());
}

#[test]
fn subtitles_that_would_count_from_the_wrong_time_are_skipped() {
    let folder = Folder::new();
    let mut bytes = STREAMED_TTML.to_vec();
    // A piece of a longer stream, whose picture and subtitles both start 5 seconds in.
    let clocks = [10_240, 1_000_000].into_iter().cycle();
    for (name, ticks_a_second) in starts(&bytes, b"tfdt").into_iter().zip(clocks) {
        let time = &mut bytes[name + 8..name + 16];
        let ticks = u64::from_be_bytes(time.try_into().unwrap());
        time.copy_from_slice(&(ticks + 5 * ticks_a_second).to_be_bytes());
    }
    fs::create_dir(folder.path("Clips")).unwrap();
    fs::write(folder.path("Clips/late.mp4"), bytes).unwrap();

    let reason = "1 with subtitles timed from before the video starts";
    assert_skipped(&folder, &[reason]);
}

#[test]
fn a_video_that_loses_hidden_data_says_so() {
    let folder = Folder::new();
    let original = folder.path("Clips/clip.mov");
    generate(
        &format!("{CLIP} {H264} -r 25 -metadata timecode=01:00:00:00"),
        &original,
    );
    // A phone's motion data, as far as `ffmpeg` can tell.
    let mut bytes = fs::read(&original).unwrap();
    while let Some(start) = bytes.windows(4).position(|name| name == b"tmcd") {
        bytes[start..start + 4].copy_from_slice(b"mebx");
    }
    fs::write(&original, bytes).unwrap();
    generate(
        &format!("{CLIP} {H264} -r 25 -metadata timecode=01:00:00:00"),
        &folder.path("Clips/timecode.mov"),
    );

    let one = converto(&original);
    let both = converto(&folder.path("Clips"));

    assert!(
        text(&one.stdout).contains("It lost a hidden data track, such as motion data."),
        "{one:?}"
    );
    assert!(
        text(&both.stdout).contains("1 video lost a hidden data track, such as motion data"),
        "{both:?}"
    );
}

#[test]
fn a_track_that_a_result_cannot_hold_rules_a_video_out() {
    let folder = Folder::new();
    let subtitles = subtitles(&folder);
    let subtitles = subtitles.to_str().unwrap();
    let cover = folder.png(FLAT, "cover.png");
    let clip = |args: &str, name: &str| generate(args, &folder.path(&format!("Clips/{name}")));

    clip(&format!("{CLIP} {SOUND} {H264} -c:a pcm_s8"), "8-bit.mov");
    // Only an MP4 can hold the subtitles, and only an MKV the audio.
    clip(
        &format!("{CLIP} {SOUND} -i {subtitles} {H264} -c:a libmp3lame -c:s mov_text"),
        "both.mp4",
    );
    clip(
        &format!(
            "{SOUND} -i {} -map 0 -map 1 -c:a aac -c:v copy -disposition:v attached_pic",
            cover.display()
        ),
        "song.mp4",
    );
    clip(&format!("{SOUND} -c:a aac -brand isom -f mp4"), "music.m4a");
    // Players would guess that the third speaker of a copy is a subwoofer.
    clip(
        &format!("{CLIP} {SOUND} {H264} -c:a pcm_s32le -af aformat=channel_layouts=3.0"),
        "centre-speaker.mov",
    );
    // `ffprobe` can't tell that this is sound.
    clip(&format!("{CLIP} {SOUND} {H264} -c:a flac"), "flac.ts");
    let parts = [1, 2].map(|channels| {
        let part = folder.path(&format!("{channels}.ts"));
        generate(
            &format!("{CLIP} {SOUND} {H264} -c:a aac -ac {channels}"),
            &part,
        );
        format!("file {}\n", part.display())
    });
    let list = folder.path("parts.txt");
    fs::write(&list, parts.concat()).unwrap();
    clip(
        &format!("-f concat -safe 0 -i {} -c copy", list.display()),
        "mono-then-stereo.ts",
    );
    // Sound that starts after `ffprobe` has stopped looking for tracks, and that the header leaves out.
    clip(
        "-f lavfi -i testsrc2=duration=10:rate=5:size=64x64 -itsoffset 9 -f lavfi -i sine=duration=1 \
         -map 0 -map 1 -c:v flv1 -c:a libmp3lame",
        "late.flv",
    );
    let late = folder.path("Clips/late.flv");
    let mut bytes = fs::read(&late).unwrap();
    assert_eq!(bytes[4], 0b101);
    bytes[4] = 0b001;
    fs::write(&late, bytes).unwrap();

    let output = converto(&folder.path("Clips"));

    let summary = text(&output.stdout);
    for reason in [
        "1 with audio in a format that can't be copied",
        "1 with audio that changes its format partway",
        "1 with audio for an unusual set of speakers",
        "1 with subtitles in a format that can't be copied",
        "1 with no video track",
        "2 with a track that ffmpeg can't identify",
    ] {
        assert!(summary.contains(reason), "{reason}: {summary}");
    }
    assert!(summary.contains("○      7  skipped"), "{summary}");
    assert!(!folder.path("Clips (converted)").exists());
}

#[test]
fn a_video_is_skipped_if_an_edit_cuts_into_a_track_that_a_copy_would_change() {
    let folder = Folder::new();
    let [subtitles, chapters] = [subtitles(&folder), chapters(&folder)];
    let [subtitles, chapters] = [&subtitles, &chapters].map(|path| path.to_str().unwrap());
    let clip = |args: &str, name: &str| generate(args, &folder.path(&format!("Clips/{name}")));

    // An MKV would play the half a second of sound that this hides.
    let whole = folder.path("whole.mp4");
    generate(&format!("{CLIP} {SOUND} {H264} -c:a libmp3lame"), &whole);
    clip(
        &format!("-ss 0.5 -i {} -c copy", whole.display()),
        "trimmed.mp4",
    );
    // Shorter than a packet, and than the silence that some encoders add.
    let whole = folder.path("whole.mov");
    generate(
        &format!("{CLIP} {SOUND} -map 0 -map 1 -map 1 {H264} -c:a:0 pcm_s16le -c:a:1 libmp3lame"),
        &whole,
    );
    clip(
        &format!("-ss 0.001 -i {} -map 0 -c copy", whole.display()),
        "barely-trimmed.mov",
    );
    // Edits that start partway through the first subtitle, the first chapter, and late sound.
    let whole = folder.path("subtitled.mp4");
    generate(
        &format!("{CLIP} {SOUND} -i {subtitles} {H264} -c:a aac -c:s mov_text"),
        &whole,
    );
    clip(
        &format!("-ss 0.3 -i {} -map 0 -c copy", whole.display()),
        "trimmed-subtitle.mp4",
    );
    clip(
        &format!("{CLIP} {SOUND} -i {chapters} {H264} -c:a aac"),
        "trimmed-chapter.mp4",
    );
    let instant = 100_i32.to_be_bytes();
    change_last_edit(&folder.path("Clips/trimmed-chapter.mp4"), 2, 8, &instant);
    clip(
        &format!("{CLIP} -itsoffset 0.2 {SOUND} {H264} -c:a pcm_s16le"),
        "late-and-trimmed.mov",
    );
    let short = 3_000_i32.to_be_bytes();
    change_last_edit(&folder.path("Clips/late-and-trimmed.mov"), 1, 8, &short);

    let output = converto(&folder.path("Clips"));

    let summary = text(&output.stdout);
    let reason = "5 with sound, subtitles, or chapters cut in a way that can't be copied";
    assert!(summary.contains(reason), "{summary}");
}
