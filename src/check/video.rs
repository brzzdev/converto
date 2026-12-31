use std::collections::BTreeSet;
use std::time::Duration;

use super::{Candidate, Checked, Efficiency, FailedCheck};
use crate::scan::{
    AudioTrack, ColourLabels, Colours, FrameTimes, Span, Text, Timeline, Video, VideoTrack,
};

/// How every result stores its picture: 4:2:0 in 10 bits.
pub const PIXEL_FORMAT: &str = "yuv420p10le";
/// How far apart the last frames may be shown. They matched exactly in both formats, at constant and
/// variable frame rates.
pub const LAST_FRAME_TOLERANCE: Duration = Duration::from_millis(1);
/// How far the length of the last frame may be off.
const LAST_LENGTH_TOLERANCE: Duration = Duration::from_millis(50);
/// How many of the original's longest gap between frames the picture may start early or late by. An
/// AVI says when a frame is decoded, which can be a frame or two before it's shown.
const LONGEST_GAPS_TOLERANCE: u32 = 2;
/// How far from when its original does the picture may start.
const PICTURE_START_TOLERANCE: Duration = Duration::from_millis(50);
/// How many samples from when its original does copied sound may start or end. It matched exactly,
/// apart from the 1,024 that an encoder adds before the sound, which some files count and others
/// don't.
const AUDIO_TOLERANCE: f64 = 4096.0;
/// How far from when its original does a copied track of subtitles may start or end.
pub const SUBTITLE_TOLERANCE: Duration = Duration::from_millis(50);

/// How far over the limit a prediction must be to rule out a video. Predictions for moving pictures
/// ran up to 15% high.
const PREDICTION_TOLERANCE_PERCENTAGE: u128 = 15;

/// The size of parts of a video's picture, before and after encoding them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SampleSizes {
    pub encoded: u64,
    pub original: u64,
}

impl SampleSizes {
    /// Whether the whole video would shrink too little if it shrank as much as these did.
    #[must_use]
    pub fn rule_out(self, original: Efficiency) -> bool {
        let limit = original.largest_percentage_of_original();
        u128::from(self.encoded) * 100 * 100
            > u128::from(self.original) * limit * (100 + PREDICTION_TOLERANCE_PERCENTAGE)
    }
}

/// What was found out about a video and its result, with a reason for whatever went wrong.
#[derive(Clone, Debug)]
pub struct VideoFacts {
    pub attributes_copied: Result<(), String>,
    /// The codec that the result was meant to have.
    pub codec: &'static str,
    /// How the result has to label its colours.
    pub colours: ColourLabels,
    /// The types of HDR data that the result has to have.
    pub hdr_data: BTreeSet<String>,
    /// Whether every frame of the result has Dolby Vision data, if the original has any.
    pub keeps_dolby_vision: bool,
    pub original: (Video, Timeline),
    pub original_is_unchanged: bool,
    pub result: Result<(Video, Timeline, ColourLabels), String>,
    /// Found before the result was read back.
    pub result_checksum: u64,
}

impl Candidate {
    pub fn check_video(self, facts: VideoFacts) -> Result<Checked, FailedCheck> {
        if !facts.original_is_unchanged {
            return Err(FailedCheck::OriginalChanged);
        }
        let (original, original_timeline) = facts.original;
        let (result, result_timeline, result_colours) =
            facts.result.map_err(FailedCheck::Unreadable)?;
        let (original_track, result_track) = check_tracks(&original, &result, facts.codec)?;
        check_colours(&facts.colours, &result_colours)?;
        check_hdr(&facts.hdr_data, result_track)?;
        if !facts.keeps_dolby_vision || compatibility(original_track) != compatibility(result_track)
        {
            return Err(FailedCheck::DolbyVision);
        }
        let original_times = Times::of(&original, &original_timeline);
        let result_times = Times::of(&result, &result_timeline);
        if !original_times
            .zip(result_times)
            .is_some_and(|(original, result)| original.are_kept_by(&result))
        {
            return Err(FailedCheck::Duration);
        }
        // Every frame that `ffmpeg` decodes becomes one of the result's.
        if result_timeline.frame_times.count < original_timeline.frame_times.count {
            return Err(FailedCheck::Frames);
        }
        facts
            .attributes_copied
            .map_err(FailedCheck::AttributesNotCopied)?;
        Ok(Checked {
            result: self.result,
            result_checksum: facts.result_checksum,
        })
    }
}

/// Gives the picture tracks.
fn check_tracks<'a>(
    original: &'a Video,
    result: &'a Video,
    codec: &str,
) -> Result<(&'a VideoTrack, &'a VideoTrack), FailedCheck> {
    let pictures = match (&original.video_tracks[..], &result.video_tracks[..]) {
        ([original], [result]) if result.codec.as_deref() == Some(codec) => {
            check_picture(original, result)?;
            (original, result)
        }
        _ => return Err(FailedCheck::Tracks),
    };

    let has_same_audio = original
        .audio_tracks
        .iter()
        .map(audio_format)
        .eq(result.audio_tracks.iter().map(audio_format));
    let mut tracks = original.audio_tracks.iter().zip(&result.audio_tracks);
    let has_same_layouts = tracks.all(|(original, result)| {
        original.layout == result.layout
            || original.layout.is_none()
            || (result.layout.is_none() && original.has_usual_layout())
    });
    if !has_same_audio || !has_same_layouts {
        return Err(FailedCheck::Audio);
    }

    let subtitles = original.subtitle_tracks.iter().map(|track| &track.codec);
    if !subtitles.eq(result.subtitle_tracks.iter().map(|track| &track.codec)) {
        return Err(FailedCheck::Subtitles);
    }

    let covers = original.cover_art.iter().map(|cover| &cover.codec);
    if !covers.eq(result.cover_art.iter().map(|cover| &cover.codec))
        || original.attachments.len() != result.attachments.len()
    {
        return Err(FailedCheck::CoverArt);
    }
    let languages = |video: &'a Video| {
        let languages = video.languages();
        languages.map(|language| (language.known_code(), &language.in_full))
    };
    if !languages(original).eq(languages(result)) {
        return Err(FailedCheck::Languages);
    }
    if original.chapters != result.chapters {
        return Err(FailedCheck::Chapters);
    }
    Ok(pictures)
}

fn audio_format(track: &AudioTrack) -> (Option<&str>, Option<u32>, Option<&str>) {
    (
        track.codec.as_deref(),
        track.channels,
        track.sample_rate.as_deref(),
    )
}

/// When each track is played, counted from the start of the first one, because a recording's clock
/// needn't start at zero but its result's does.
struct Times {
    copied: Vec<CopiedTimes>,
    frames: FrameTimes,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CopiedKind {
    Sound,
    Subtitles,
}

struct CopiedTimes {
    kind: CopiedKind,
    /// Nothing for a track that plays nothing.
    span: Option<Span>,
    texts: Vec<Text>,
    tolerance: Duration,
    /// How many subtitles have no length, which might show for no time at all.
    without_length: usize,
}

/// How far apart two of the same sound can start or end, unless its details are missing.
#[must_use]
pub fn sound_tolerance(track: &AudioTrack) -> Option<Duration> {
    let samples_a_second: f64 = track.sample_rate.as_ref()?.parse().ok()?;
    Duration::try_from_secs_f64(AUDIO_TOLERANCE / samples_a_second).ok()
}

impl Times {
    fn of(video: &Video, timeline: &Timeline) -> Option<Self> {
        let start = timeline.start(video);
        let copied = |index, tolerance, kind| CopiedTimes {
            kind,
            span: timeline.spans.get(&index).map(|span| Span {
                end: span.end - start,
                last: span.last - start,
                start: span.start - start,
            }),
            texts: timeline
                .texts
                .get(&index)
                .into_iter()
                .flatten()
                .map(|text| Text {
                    end: text.end - start,
                    start: text.start - start,
                    ..*text
                })
                .collect(),
            tolerance,
            without_length: match kind {
                CopiedKind::Sound => 0,
                CopiedKind::Subtitles => timeline.without_length.get(&index).copied().unwrap_or(0),
            },
        };
        let mut all_copied = Vec::new();
        for track in &video.audio_tracks {
            let tolerance = sound_tolerance(track)?;
            all_copied.push(copied(track.index, tolerance, CopiedKind::Sound));
        }
        for track in &video.subtitle_tracks {
            all_copied.push(copied(
                track.index,
                SUBTITLE_TOLERANCE,
                CopiedKind::Subtitles,
            ));
        }
        Some(Self {
            copied: all_copied,
            frames: FrameTimes {
                first: timeline.frame_times.first - start,
                ..timeline.frame_times
            },
        })
    }

    fn are_kept_by(&self, result: &Self) -> bool {
        let (original, result_frames) = (self.frames, result.frames);
        let first_tolerance =
            (original.longest_gap * LONGEST_GAPS_TOLERANCE).max(PICTURE_START_TOLERANCE);
        // Some files, such as transport streams, don't give the length. `ffmpeg` then guesses one that's
        // no longer than a gap between frames.
        let last_length_tolerance = if original.last_length.is_zero() {
            original.longest_gap.max(LAST_LENGTH_TOLERANCE)
        } else {
            LAST_LENGTH_TOLERANCE
        };

        original.first_to_last.abs_diff(result_frames.first_to_last) <= LAST_FRAME_TOLERANCE
            && original.last_length.abs_diff(result_frames.last_length) <= last_length_tolerance
            && between(original.first, result_frames.first) <= first_tolerance
            && self
                .copied
                .iter()
                .zip(&result.copied)
                .all(|(original, result)| original.is_kept_by(result))
    }
}

impl CopiedTimes {
    fn is_kept_by(&self, result: &Self) -> bool {
        if result.without_length > self.without_length || !self.has_same_texts(result) {
            return false;
        }
        let (Some(original), Some(result)) = (self.span, result.span) else {
            return self.span.is_none() && result.span.is_none();
        };
        let is_close = |original, result| between(original, result) <= self.tolerance;
        // Containers can divide sound into other packets, or not say how long the last one lasts.
        is_close(original.start, result.start)
            && (is_close(original.end, result.end)
                || (self.kind == CopiedKind::Sound && is_close(original.last, result.last)))
    }

    fn has_same_texts(&self, result: &Self) -> bool {
        let is_same = |(original, result): (&Text, &Text)| {
            original.size == result.size
                && between(original.start, result.start) <= self.tolerance
                && between(original.end, result.end) <= self.tolerance
        };
        self.texts.len() == result.texts.len() && self.texts.iter().zip(&result.texts).all(is_same)
    }
}

fn between(first: i64, last: i64) -> Duration {
    Duration::from_micros(first.abs_diff(last))
}

fn check_picture(original: &VideoTrack, result: &VideoTrack) -> Result<(), FailedCheck> {
    let (Some(original_size), Some(result_size)) = (original.dimensions, result.dimensions) else {
        return Err(FailedCheck::Incomplete);
    };
    if original_size != result_size {
        return Err(FailedCheck::Dimensions {
            original: original_size,
            result: result_size,
        });
    }
    if original.rotation != result.rotation || original.pixel_shape != result.pixel_shape {
        return Err(FailedCheck::Turned);
    }
    Ok(())
}

fn check_colours(original: &ColourLabels, result: &ColourLabels) -> Result<(), FailedCheck> {
    let without_range = |labels: &ColourLabels| {
        [&labels.container, &labels.picture].map(|colours| Colours {
            range: None,
            ..colours.clone()
        })
    };
    // Players go by the picture's, which the result may give even if the original doesn't.
    let range = &original.picture.range;
    let has_other_range = range.is_some() && *range != result.picture.range;
    if has_other_range || without_range(original) != without_range(result) {
        return Err(FailedCheck::Colours);
    }
    Ok(())
}

fn check_hdr(hdr_data: &BTreeSet<String>, result: &VideoTrack) -> Result<(), FailedCheck> {
    let result = &result.storage;
    // An encoder without 10-bit support makes `ffmpeg` fall back to 8-bit.
    let has_same_depth = result.pixel_format.as_deref() == Some(PIXEL_FORMAT);
    if !has_same_depth || !hdr_data.is_subset(&result.side_data) {
        return Err(FailedCheck::Colours);
    }
    Ok(())
}

fn compatibility(track: &VideoTrack) -> Option<u32> {
    track.dolby_vision.map(|data| data.compatibility)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::scan::{CoverArt, Dimensions, DolbyVision, Storage, SubtitleTrack};

    const MINUTE: i64 = 60_000_000;

    fn storage() -> Storage {
        Storage {
            colours: Colours {
                range: Some("tv".to_owned()),
                transfer: Some("arib-std-b67".to_owned()),
                ..Colours::default()
            },
            pixel_format: Some("yuv420p10le".to_owned()),
            side_data: ["Mastering display metadata".to_owned()].into(),
            ..Storage::default()
        }
    }

    fn labels() -> ColourLabels {
        ColourLabels {
            container: storage().colours,
            picture: storage().colours,
        }
    }

    fn video(codec: &str) -> (Video, Timeline) {
        let audio_track = |index| AudioTrack {
            channels: Some(2),
            codec: Some("aac".to_owned()),
            index,
            layout: Some("stereo".to_owned()),
            sample_rate: Some("48000".to_owned()),
            ..AudioTrack::default()
        };
        let video = Video {
            attachments: vec![4],
            audio_tracks: vec![audio_track(1), audio_track(2)],
            chapters: ["One", "Two"].map(str::to_owned).to_vec(),
            cover_art: vec![CoverArt {
                codec: Some("png".to_owned()),
                index: 5,
                ..CoverArt::default()
            }],
            subtitle_tracks: vec![SubtitleTrack {
                codec: Some("subrip".to_owned()),
                index: 3,
                ..SubtitleTrack::default()
            }],
            track_count: 6,
            video_tracks: vec![VideoTrack {
                codec: Some(codec.to_owned()),
                dimensions: Some(Dimensions {
                    height: 1080,
                    width: 1920,
                }),
                dolby_vision: Some(DolbyVision {
                    compatibility: 4,
                    has_second_layer: false,
                    profile: 8,
                }),
                rotation: Some([0, 65536, -65536, 0]),
                storage: storage(),
                ..VideoTrack::default()
            }],
            ..Video::default()
        };
        let span = Span {
            end: MINUTE,
            last: MINUTE,
            start: 0,
        };
        let texts = [0, MINUTE / 2].map(|start| Text {
            end: start + MINUTE / 2,
            size: 7,
            start,
        });
        let timeline = Timeline {
            frame_times: FrameTimes {
                count: 1500,
                first: 0,
                first_to_last: Duration::from_millis(59_960),
                last_length: Duration::from_millis(40),
                longest_gap: Duration::from_millis(40),
            },
            spans: (0..4).map(|index| (index, span)).collect(),
            texts: [(3, texts.into())].into(),
            track_count: 6,
            without_length: [(3, 1)].into(),
            ..Timeline::default()
        };
        (video, timeline)
    }

    fn check(facts: VideoFacts) -> bool {
        let result = Path::new("clip.mp4");
        let candidate = Candidate::new(result, 1, 10, Efficiency::Ordinary).unwrap();
        candidate.check_video(facts).is_ok()
    }

    fn sound() -> VideoFacts {
        let (result, timeline) = video("hevc");
        VideoFacts {
            attributes_copied: Ok(()),
            codec: "hevc",
            colours: labels(),
            hdr_data: storage().side_data,
            keeps_dolby_vision: true,
            original: video("h264"),
            original_is_unchanged: true,
            result: Ok((result, timeline, labels())),
            result_checksum: 0,
        }
    }

    fn last_length_with_a_pause(length: Duration) -> VideoFacts {
        let mut facts = sound();
        let original = &mut facts.original.1.frame_times;
        original.last_length = length;
        original.longest_gap = Duration::from_secs(4);
        facts
    }

    #[test]
    fn any_doubt_fails_a_video() {
        let changed = |change: &dyn Fn(&mut Video, &mut Timeline)| {
            let (mut result, mut timeline) = video("hevc");
            change(&mut result, &mut timeline);
            VideoFacts {
                result: Ok((result, timeline, labels())),
                ..sound()
            }
        };
        let relabelled = |change: &dyn Fn(&mut ColourLabels)| {
            let (result, timeline) = video("hevc");
            let mut colours = labels();
            change(&mut colours);
            VideoFacts {
                result: Ok((result, timeline, colours)),
                ..sound()
            }
        };
        let moved = |index: usize, change: &dyn Fn(&mut Span)| {
            changed(&|_, timeline| change(timeline.spans.get_mut(&index).unwrap()))
        };
        assert!(check(sound()));
        assert!(check(changed(&|_, timeline| {
            timeline.frame_times.last_length = Duration::from_millis(80);
        })));
        assert!(check(last_length_with_a_pause(Duration::ZERO)));

        for doubtful in vec![
            last_length_with_a_pause(Duration::from_secs(7)),
            VideoFacts {
                attributes_copied: Err("the disk is full".to_owned()),
                ..sound()
            },
            VideoFacts {
                keeps_dolby_vision: false,
                ..sound()
            },
            VideoFacts {
                original_is_unchanged: false,
                ..sound()
            },
            VideoFacts {
                result: Err("moov atom not found".to_owned()),
                ..sound()
            },
            changed(&|result, _| result.video_tracks[0].codec = Some("h264".to_owned())),
            changed(&|_, timeline| timeline.frame_times.count -= 1),
            changed(&|_, timeline| {
                timeline.frame_times.first_to_last -= Duration::from_millis(40);
            }),
            changed(&|_, timeline| {
                timeline.frame_times.last_length = Duration::from_millis(140);
            }),
            moved(1, &|sound| {
                sound.end -= 100_000;
                sound.last -= 100_000;
            }),
            moved(2, &|sound| sound.start += 100_000),
            moved(3, &|subtitles| subtitles.end -= 100_000),
            changed(&|_, timeline| timeline.texts.clear()),
            changed(&|_, timeline| timeline.texts.get_mut(&3).unwrap()[0].start += 100_000),
            changed(&|_, timeline| timeline.texts.get_mut(&3).unwrap()[0].end -= 100_000),
            changed(&|_, timeline| timeline.texts.get_mut(&3).unwrap()[0].size -= 1),
            changed(&|_, timeline| timeline.frame_times.first += 100_000),
            changed(&|_, timeline| {
                timeline.spans.remove(&2);
            }),
            changed(&|_, timeline| {
                timeline.without_length.insert(3, 2);
            }),
            changed(&|result, _| result.attachments.clear()),
            changed(&|result, _| result.audio_tracks.truncate(1)),
            changed(&|result, _| result.audio_tracks[0].channels = Some(1)),
            changed(&|result, _| result.audio_tracks[0].layout = Some("mono".to_owned())),
            changed(&|result, _| result.chapters[1].clear()),
            changed(&|result, _| result.cover_art.clear()),
            changed(&|result, _| result.subtitle_tracks.clear()),
            changed(&|result, _| {
                result.subtitle_tracks[0].language.code = Some("por".to_owned());
            }),
            changed(&|result, _| {
                result.subtitle_tracks[0].language.in_full = Some("pt-BR".to_owned());
            }),
            changed(&|result, _| result.video_tracks.clear()),
            changed(&|result, _| result.video_tracks[0].dolby_vision = None),
            changed(&|result, _| result.video_tracks[0].rotation = None),
            relabelled(&|colours| colours.container.transfer = Some("bt709".to_owned())),
            relabelled(&|colours| colours.picture = Colours::default()),
            relabelled(&|colours| colours.picture.range = Some("pc".to_owned())),
            changed(&|result, _| {
                result.video_tracks[0].storage.pixel_format = Some("yuv420p".to_owned());
            }),
            changed(&|result, _| result.video_tracks[0].storage.side_data.clear()),
            changed(&|result, _| {
                result.video_tracks[0].dimensions = Some(Dimensions {
                    height: 1920,
                    width: 1080,
                });
            }),
        ] {
            assert!(!check(doubtful.clone()), "{doubtful:?}");
        }
    }

    #[test]
    fn samples_rule_out_a_video_only_if_they_miss_its_limit_by_more_than_15_percent() {
        let are_too_large = |encoded, efficiency| {
            let sizes = SampleSizes {
                encoded,
                original: 1000,
            };
            sizes.rule_out(efficiency)
        };

        assert!(!are_too_large(1035, Efficiency::Ordinary));
        assert!(are_too_large(1036, Efficiency::Ordinary));
        assert!(!are_too_large(575, Efficiency::Efficient));
        assert!(are_too_large(576, Efficiency::Efficient));
    }
}
