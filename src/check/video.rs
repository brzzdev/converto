use std::time::Duration;

use super::{Candidate, Checked, Efficiency, FailedCheck};
use crate::scan::{AudioTrack, FrameTimes, Video, VideoTrack};

/// How far apart the last frames may be shown. They matched exactly in both formats, at constant and
/// variable frame rates.
const LAST_FRAME_TOLERANCE: Duration = Duration::from_millis(1);
/// How many of the original's longest gap between frames the last frame's length may be off by.
/// `ffmpeg` guesses that length, and was off by up to one such gap.
const LONGEST_GAPS_TOLERANCE: u32 = 2;
/// How many samples the length of audio may be off by. Copied tracks matched exactly, apart from the
/// 1,024 that an encoder adds before the sound, which some files count and others don't.
const AUDIO_TOLERANCE: f64 = 4096.0;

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
    pub original: (Video, FrameTimes),
    pub original_is_unchanged: bool,
    pub result: Result<(Video, FrameTimes), String>,
}

impl Candidate {
    pub fn check_video(self, facts: VideoFacts) -> Result<Checked, FailedCheck> {
        if !facts.original_is_unchanged {
            return Err(FailedCheck::OriginalChanged);
        }
        let (original, original_times) = facts.original;
        let (result, result_times) = facts.result.map_err(FailedCheck::Unreadable)?;
        let (original_track, result_track) = check_tracks(&original, &result, facts.codec)?;
        check_picture(original_track, result_track)?;
        check_audio(&original.audio_tracks, &result.audio_tracks)?;
        let last_frames_match = original_times
            .first_to_last
            .abs_diff(result_times.first_to_last)
            <= LAST_FRAME_TOLERANCE;
        let last_lengths_match = original_times
            .last_length
            .abs_diff(result_times.last_length)
            <= original_times.longest_gap * LONGEST_GAPS_TOLERANCE;
        if !last_frames_match || !last_lengths_match {
            return Err(FailedCheck::Duration);
        }
        facts
            .attributes_copied
            .map_err(FailedCheck::AttributesNotCopied)?;
        Ok(Checked {
            result: self.result,
        })
    }
}

fn check_tracks<'a>(
    original: &'a Video,
    result: &'a Video,
    codec: &str,
) -> Result<(&'a VideoTrack, &'a VideoTrack), FailedCheck> {
    match (&original.video_tracks[..], &result.video_tracks[..]) {
        ([original], [result]) if result.codec.as_deref() == Some(codec) => Ok((original, result)),
        _ => Err(FailedCheck::Tracks),
    }
}

fn check_audio(original: &[AudioTrack], result: &[AudioTrack]) -> Result<(), FailedCheck> {
    let is_same = |(original, result): (&AudioTrack, &AudioTrack)| {
        original.codec == result.codec
            && original.channels == result.channels
            && original.sample_rate == result.sample_rate
    };
    if original.len() != result.len() || !original.iter().zip(result).all(is_same) {
        return Err(FailedCheck::Audio);
    }
    if !original.iter().zip(result).all(lasts_as_long) {
        return Err(FailedCheck::Duration);
    }
    Ok(())
}

fn lasts_as_long((original, result): (&AudioTrack, &AudioTrack)) -> bool {
    let samples_apart = || {
        let samples_a_second: f64 = original.sample_rate.as_ref()?.parse().ok()?;
        let apart = original.duration?.abs_diff(result.duration?);
        Some(apart.as_secs_f64() * samples_a_second)
    };
    samples_apart().is_some_and(|apart| apart <= AUDIO_TOLERANCE)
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::scan::Dimensions;

    const TIMES: FrameTimes = FrameTimes {
        first_to_last: Duration::from_millis(59_960),
        last_length: Duration::from_millis(40),
        longest_gap: Duration::from_millis(40),
    };

    fn video(codec: &str) -> Video {
        let duration = Some(Duration::from_mins(1));
        let audio_track = AudioTrack {
            channels: Some(2),
            codec: Some("aac".to_owned()),
            duration,
            sample_rate: Some("48000".to_owned()),
            ..AudioTrack::default()
        };
        Video {
            audio_tracks: vec![audio_track.clone(), audio_track],
            video_tracks: vec![VideoTrack {
                codec: Some(codec.to_owned()),
                dimensions: Some(Dimensions {
                    height: 1080,
                    width: 1920,
                }),
                rotation: Some([0, 65536, -65536, 0]),
                ..VideoTrack::default()
            }],
            ..Video::default()
        }
    }

    fn check(facts: VideoFacts) -> bool {
        let result = Path::new("clip.mp4");
        let candidate = Candidate::new(result, 1, 10, Efficiency::Ordinary).unwrap();
        candidate.check_video(facts).is_ok()
    }

    fn sound() -> VideoFacts {
        VideoFacts {
            attributes_copied: Ok(()),
            codec: "hevc",
            original: (video("h264"), TIMES),
            original_is_unchanged: true,
            result: Ok((video("hevc"), TIMES)),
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

    #[test]
    fn any_doubt_fails_a_video() {
        let changed = |change: &dyn Fn(&mut Video, &mut FrameTimes)| {
            let (mut result, mut times) = (video("hevc"), TIMES);
            change(&mut result, &mut times);
            VideoFacts {
                result: Ok((result, times)),
                ..sound()
            }
        };
        let seconds = |seconds| Some(Duration::from_secs_f64(seconds));
        assert!(check(sound()));
        assert!(check(changed(&|_, times| {
            times.last_length = Duration::from_millis(80);
        })));

        for doubtful in [
            VideoFacts {
                attributes_copied: Err("the disk is full".to_owned()),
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
            changed(&|result, _| *result = video("h264")),
            changed(&|_, times| times.first_to_last -= Duration::from_millis(40)),
            changed(&|_, times| times.last_length = Duration::from_millis(200)),
            changed(&|result, _| result.audio_tracks[1].duration = seconds(59.8)),
            changed(&|result, _| result.audio_tracks[1].duration = None),
            changed(&|result, _| result.audio_tracks.truncate(1)),
            changed(&|result, _| result.audio_tracks[0].channels = Some(1)),
            changed(&|result, _| result.video_tracks.clear()),
            changed(&|result, _| result.video_tracks[0].rotation = None),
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
}
