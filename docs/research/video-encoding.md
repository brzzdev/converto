# How H.265 and AV1 compare

Research for [ticket 3](https://github.com/brzzdev/converto/issues/3), measured on 28 December 2026 on an M4 Max running macOS 27.3.1. It gathers facts for the decisions in tickets [9](https://github.com/brzzdev/converto/issues/9), [12](https://github.com/brzzdev/converto/issues/12), and [13](https://github.com/brzzdev/converto/issues/13), and settles none of them.

## Short answer

- **Size and quality:** SVT-AV1 preset 6 and x265 `slow` make files of about the same size at the same quality. On nine ordinary samples, AV1 at CRF 30 came to 30% of the source size and H.265 at CRF 23 to 31%, with average scores of 94.7 and 94.6.
- **Speed:** for that same result AV1 used 109 seconds of CPU time against 619, a little under a fifth.
- **Apple's hardware encoder** is 3 times faster than SVT-AV1 in elapsed time and uses almost no CPU, but its files were a median 68% larger than x265's at the same score on those samples. It makes H.265 only. Apple lists no AV1 encoder on any Mac checked.
- **Playback:** H.265 plays on far more Apple devices. AV1 needs an M3, an A17 Pro, or something newer.
- **Containers:** write MP4 for either codec. Tag H.265 as `hvc1`, because FFmpeg's default tag doesn't open in Apple software.
- **Already efficient sources:** leave H.265, AV1, and VP9 files alone by default. Re-encoding them at the default settings costs 2 to 6 points of quality, and saved little unless it cost more.
- **Prediction:** three 2-second samples predicted the final size to within 15%, well enough to abandon hopeless encodes.

### Recommended defaults

| | AV1 | H.265 | H.265, fast |
| --- | --- | --- | --- |
| Encoder | SVT-AV1 | x265 | VideoToolbox |
| Settings | `-preset 6 -crf 30` | `-preset slow -crf 23` | `-q:v 55 -bf 3 -profile:v main10` |
| Pixel format | `yuv420p10le` | `yuv420p10le` | `p010le` |
| Tag | automatic (`av01`) | `-tag:v hvc1` | `-tag:v hvc1` |
| Total size, nine samples | 30% | 31% | 56%, measured without `-bf 3` |
| Average score | 94.7 | 94.6 | 93.7 |

Both software settings are a balance, not a guarantee: the worst of the nine samples scored 87.6 with AV1 and 88.2 with H.265. A "higher quality" option at AV1 CRF 20 or x265 CRF 18 raised the average to about 96.4, but nearly doubled the output, and made four or five of the nine files larger than their originals.

Offer both codecs. AV1 is the better choice when everything that must play the file is recent, since it reaches the same size for much less work. H.265 is the safe choice when any older Apple device, or an Apple TV, has to play it.

### Leave alone or refuse

| Source | Recommendation | Why |
| --- | --- | --- |
| H.265, AV1, or VP9 | Leave alone by default | Quality falls every time, and the saving is small or absent |
| Predicted size over about 115% of the original | Leave alone | It won't be smaller |
| Interlaced | Refuse in v1 | AV1 can't signal it, and deinterlacing changes the video |
| Dolby Vision | Refuse in v1 | By default the dynamic metadata is dropped without an error |
| HDR10+ | Refuse in v1 | None of FFmpeg's three encoder wrappers carries it |
| 4:2:2, 4:4:4, 12-bit, alpha, stereo, or spatial video | Refuse in v1 | The defaults above would discard something, and these paths are untested here |
| Data tracks other than timecode | Refuse, or warn and list them | Matroska rejects them |

Plain HDR10 and HLG are safe to convert, and so are variable frame rate and rotation, with the flags given below.

## How it was measured

- **Tools:** FFmpeg 9.1, SVT-AV1 4.3.0, x265 4.4, libvmaf 3.2.1.
- **Uncompressed clips:** six freely available 1080p clips of 130 frames from the [AOM test set](https://media.xiph.org/video/aomctc/test_set/). CrowdRun covers high motion, OldTownCross film grain, PedestrianArea ordinary content, RitualDance fast 10-bit motion, and MeridianTalk and SolLevanteFace HDR10. Their licences vary, and some forbid commercial or derivative use, so don't redistribute them or add them to CI without checking.
- **Ordinary samples:** 117 personal files, 1.04 GB in all: 94 MP4 and 4 MOV, all H.264, and 19 WebM, all VP8. Every one is SDR and progressive. Eight files at 10 Mb/s or more hold 74% of the bytes. Twelve excerpts of 3 to 7 seconds were prepared, and ten were encoded. One has an odd width that failed in both H.265 encoders, so the totals use nine.
- **Score:** VMAF in its "no enhancement gain" mode, which [Netflix provides for comparing encoders](https://github.com/Netflix/vmaf/blob/master/resource/doc/models_v0.md). It runs to 100, though a copy of a sample scored against itself reached only 97.5 to 100. For ordinary samples the reference is the original file, so the score says how much *extra* was lost.
- **Second score:** XPSNR, in decibels, which weights errors by how visible they should be.
- **Matched quality:** each encoder ran at three settings. Sizes were compared by interpolating between them over the range of scores both reached.
- **Timing:** other work was running, with load averages of about 15 to 60, so elapsed times are noisy. CPU time is user plus system time and is steadier. It leaves out work done inside the media engine.

Nobody watched the results. All quality claims here rest on scores.

## Size, speed, and quality

### Uncompressed clips

Size relative to x265 `slow` at the same quality. The first figure matches VMAF, the second XPSNR. Negative is smaller.

| Clip | SVT-AV1 preset 6 | VideoToolbox |
| --- | --- | --- |
| CrowdRun, high motion | +4% / +72% | +51% / +108% |
| OldTownCross, film grain | −43% / +33% | +319% / +139% |
| PedestrianArea, ordinary | −11% / −4% | +72% / +110% |
| RitualDance, fast 10-bit | −2% / +23% | +46% / +68% |
| MeridianTalk, HDR10 | n/a / −17% | n/a / +164% |
| SolLevanteFace, HDR10 | n/a / +28% | n/a / +31% |

The two scores agree that VideoToolbox is well behind. They disagree about AV1 on grain and heavy motion, where XPSNR favours x265. So "AV1 is smaller" isn't a safe promise: "about the same size, for much less CPU" is.

HDR rows give XPSNR only. [Netflix says](https://github.com/Netflix/vmaf/blob/master/resource/doc/models_v1.md) scoring HDR with an SDR model is "not meaningful", and libvmaf 3.2.1 ships no HDR model.

### Ordinary samples

Totals for nine excerpts, 1,421 frames of mixed sizes. "Larger" counts outputs at least as big as their source.

| Encoder | Setting | Size | Average score | Larger | CPU time | Elapsed |
| --- | --- | --- | --- | --- | --- | --- |
| x265 `slow` | CRF 18 | 58% | 96.5 | 5 of 9 | 706 s | 77 s |
| x265 `slow` | CRF 23 | 31% | 94.6 | 3 of 9 | 619 s | 68 s |
| x265 `slow` | CRF 28 | 16% | 90.8 | 1 of 9 | 565 s | 59 s |
| SVT-AV1 preset 6 | CRF 20 | 58% | 96.3 | 4 of 9 | 108 s | 15 s |
| SVT-AV1 preset 6 | CRF 30 | 30% | 94.7 | 1 of 9 | 109 s | 15 s |
| SVT-AV1 preset 6 | CRF 40 | 14% | 91.0 | 1 of 9 | 112 s | 17 s |
| VideoToolbox | 55 | 56% | 93.7 | 5 of 9 | 7 s | 5 s |
| VideoToolbox | 65 | 94% | 96.1 | 7 of 9 | 7 s | 5 s |

At a matched VMAF score, VideoToolbox files were 30% to 478% larger than x265's. The worst case was a screen recording.

The saving depends mostly on how generously the source was encoded. With AV1 at CRF 30, two 1080p60 H.264 samples at 17 to 22 Mb/s fell to 11% and 13%. A 1080p sample at 3 Mb/s came out at 99%, a 720p sample at 1 Mb/s at 85%, and a 360p VP8 sample at 0.3 Mb/s at 216%.

### Presets and options

On the uncompressed clips, at matched VMAF:

- **x265 `medium`** was 25% to 28% larger than `slow` on two clips, for roughly a third of the CPU time. That is still two to three times SVT-AV1 preset 6.
- **SVT-AV1 preset 4** was 10% to 15% smaller than preset 6 on three clips, for 1.3 to 1.7 times the CPU time.
- **SVT-AV1 preset 8** was 10% to 57% larger than preset 6, for about half to two-thirds of the CPU time.
- **SVT-AV1 `tune=0`**, meant for the eye rather than PSNR, was larger by VMAF and smaller by XPSNR on all three clips. The [default is 1](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/v4.3.0/Docs/Parameters.md). Without a viewing test there's no reason to change it.
- **VideoToolbox with `-bf 3`** saved 2% to 17% at setting 55 on four clips with no loss of score. FFmpeg [turns B-frames off](https://github.com/FFmpeg/FFmpeg/blob/n9.1/libavcodec/videotoolboxenc.c) unless asked. Adding `-spatial_aq 1 -prio_speed 0` changed nothing.

SVT-AV1's authors call [presets 4 to 6](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/v4.3.0/Docs/CommonQuestions.md) a balance commonly used at home. They put the cost of 10-bit output at about 5% in size and say it can be slightly more faithful. Everything here was encoded in 10-bit.

Leave film grain synthesis off. The same guide says its denoising can delete very fine detail, and it replaces the real grain with invented grain. That sits badly with "visually faithful".

VideoToolbox's quality setting works [only on Apple silicon](https://github.com/FFmpeg/FFmpeg/blob/n9.1/libavcodec/videotoolboxenc.c), so an Intel Mac would need a bitrate target.

Memory at 1080p was about 2.3 GB for x265 `slow`, 1.9 GB for SVT-AV1, and 0.2 to 0.3 GB for VideoToolbox. The 2552×1620 sample took 4.1 GB with x265.

## What special video needs to survive

Checked with tiny synthetic files, by reading back the metadata. This shows that the fields are present, not that the picture looks right on a screen.

| Feature | Result | What to do |
| --- | --- | --- |
| HDR10 | Transfer function, mastering display, and light levels survived all three encoders | Encode in 10-bit |
| HLG | Transfer function survived all three | Encode in 10-bit |
| Dolby Vision 8.1 | All three dropped it by default and still reported success | Refuse, or see below |
| Variable frame rate | Timestamps identical through all three | Never force a constant rate: that turned 61 frames into 90 |
| Rotation | By default FFmpeg turns the pixels and swaps width and height | `-noautorotate` keeps the original pixels and the rotation flag, in MP4, MKV, and WebM |
| Interlacing | All three encoded without complaint | Refuse |
| Odd width or height | x265 refused, and VideoToolbox failed or lost a column; SVT-AV1 kept it | For H.265, pad by one pixel or refuse |

**Dolby Vision** can be kept. x265 kept profile 8.1 with `-dolbyvision 1 -strict unofficial` and a VBV limit, and failed without that limit. SVT-AV1 kept it as profile 10.1 with the first two flags. FFmpeg [can't encode profile 7's enhancement layer](https://github.com/FFmpeg/FFmpeg/blob/n9.1/libavcodec/dovi_rpuenc.c). The test used one [public sample](https://github.com/quietvoid/dovi_tool/tree/main/assets/hevc_tests). HLG-based Dolby Vision, profile 8.4, wasn't tested.

**HDR10+** wasn't tested. FFmpeg's [x265](https://github.com/FFmpeg/FFmpeg/blob/n9.1/libavcodec/libx265.c), [SVT-AV1](https://github.com/FFmpeg/FFmpeg/blob/n9.1/libavcodec/libsvtav1.c), and [VideoToolbox](https://github.com/FFmpeg/FFmpeg/blob/n9.1/libavcodec/videotoolboxenc.c) wrappers contain no code that reads it.

**Interlacing:** the [AV1 specification](https://aomediacodec.github.io/av1-spec/) never mentions it. H.265 supports it through [x265's `--interlace`](https://bitbucket.org/multicoreware/x265_git/src/Release_4.1/doc/reST/cli.rst), which needs separate fields as input. Apple's [streaming rules](https://developer.apple.com/documentation/http-live-streaming/hls-authoring-specification-for-apple-devices) require deinterlacing.

## Containers and other tracks

| | MP4 | MOV | MKV | WebM |
| --- | --- | --- | --- | --- |
| H.265 | Yes | Yes | Yes | No |
| AV1 | Yes | No (FFmpeg refuses) | Yes | Yes |
| Opens in Apple's media framework | Yes | Yes | No | No |

So an AV1 copy of a `.mov` has to become `.mp4`, and a `.webm` becomes `.mp4` if it should preview on a Mac. Use MKV only when the source has tracks that MP4 can't hold.

- **Audio:** copy it, don't re-encode. AAC, ALAC, FLAC, Opus, and PCM all played from MP4. **Vorbis is a trap:** FFmpeg copies it into MP4 and reports success, but Apple's framework can't open the result. Twelve of the 19 WebM samples have Vorbis audio. Convert it to AAC or Opus, or keep the file in WebM or MKV.
- **Subtitles:** copying SRT into MP4 fails. Converting to `mov_text` works, and kept the language and "forced" flag. WebM takes only WebVTT. Image-based subtitles have no text to convert, so they need MKV (not tested).
- **Chapters:** survived in MP4, MKV, and WebM, and Apple's framework saw them in MP4.
- **Cover art:** survived in MP4. In MKV it became an ordinary video track.
- **Creation date:** [dropped by default](https://github.com/FFmpeg/FFmpeg/blob/n9.1/fftools/ffmpeg_mux_init.c). `-map_metadata 0` keeps it.
- **Location, camera make, and Apple's creation date:** lost by default when going from MOV to MP4. They survived with `-map_metadata 0 -movflags use_metadata_tags`.
- **Timecode:** survived in MP4 and MOV. Matroska rejects data tracks and the whole encode fails.

## Playback on Apple devices

Tested headlessly on this Mac with AVFoundation, which QuickTime Player is built on, and with Quick Look thumbnails, which Finder uses. QuickTime Player itself wasn't opened.

| File | Opens | Thumbnail |
| --- | --- | --- |
| H.265 in MP4 or MOV, tagged `hvc1` | Yes | Yes |
| H.265 in MP4, tagged `hev1` (FFmpeg's default) | No | No |
| AV1 in MP4, 8-bit or 10-bit, AAC or Opus | Yes | Yes |
| VP9 in MP4 | No | No |
| H.265 or AV1 in MKV, or AV1 in WebM | No | No |

Apple's streaming rules also [prefer `hvc1` to `hev1`](https://developer.apple.com/documentation/http-live-streaming/hls-authoring-specification-for-apple-devices).

**AV1 decoding, from Apple's own specifications:**

- **Listed:** [iPhone 15 Pro](https://support.apple.com/en-us/111829), [iPhone 16](https://support.apple.com/en-us/121029), Macs with [M3](https://support.apple.com/en-us/117735) and [M3 Pro or Max](https://support.apple.com/en-us/117736), and iPads with [M4](https://www.apple.com/newsroom/2024/05/apple-introduces-m4-chip/).
- **Not listed:** [iPhone 15](https://support.apple.com/en-us/111831), [MacBook Air M2](https://support.apple.com/en-us/111867), [2023 MacBook Pro M2 Pro or Max](https://support.apple.com/en-us/111340), and [Apple TV 4K, third generation](https://support.apple.com/en-us/111839). All of them list H.265.

In 2023 an Apple engineer said iOS 17 would decode AV1 in software [for still images only](https://mailarchive.ietf.org/arch/msg/hls-interest/yGhxnphS6jYWmHHa14BZMk2sB8o/). Whether an M1 or M2 Mac on current macOS opens AV1 in QuickTime wasn't tested, so assume not.

**AV1 encoding:** this Mac's encoder list has hardware H.265 and no AV1. Apple's current [MacBook Pro specifications](https://www.apple.com/macbook-pro/specs/) list "AV1 decode" and don't mention AV1 encoding.

## Re-encoding efficient video

Two uncompressed clips were encoded once as H.265, AV1, or VP9, then again at the recommended settings. Scores compare each result with the uncompressed clip.

| First encode | Clip | Score | Then AV1: size, score | Then H.265: size, score |
| --- | --- | --- | --- | --- |
| H.265 | PedestrianArea | 96.0 | −17%, 93.4 | −8%, 93.9 |
| AV1 | PedestrianArea | 95.8 | −3%, 93.7 | +5%, 93.9 |
| VP9 | PedestrianArea | 95.5 | −20%, 93.4 | −9%, 93.6 |
| H.265 | CrowdRun | 92.0 | +37%, 89.9 | −17%, 87.9 |
| AV1 | CrowdRun | 96.7 | +1%, 94.6 | −41%, 91.1 |
| VP9 | CrowdRun | 96.8 | −1%, 94.6 | −44%, 90.8 |

The large savings are quality being thrown away: those rows lose 4 to 6 points.

Running the same AV1 encode four times over shows the cost of repeated runs. PedestrianArea scored 97.2, 95.3, 93.8, then 92.5, and the three later passes together saved only 13%. CrowdRun went from 98.1 to 93.4 and saved 8%. Skipping files already in a target codec prevents this.

**An untested exception:** recent phones and cameras record H.265 with fast hardware encoders at high bitrates. Hardware H.265 was well behind software in these tests, so such files may shrink usefully. No sample had one, so a rule based on codec alone could leave real space on the table. An `--include-efficient` style override, or a bitrate threshold, needs a test on such files first.

## Predicting the final size

Six files, up to 30 seconds each, were encoded in full with SVT-AV1 preset 8 at CRF 30. Three 2-second samples, taken 20%, 50%, and 80% of the way in, were then used to predict each result.

| Source | Actual | Scaled by source bytes | Scaled by duration |
| --- | --- | --- | --- |
| 1080p60 H.264, 20 Mb/s | 10% | 9% | 10% |
| 1080p30 H.264, 5 Mb/s | 33% | 36% | 40% |
| 1080p60 H.264, 6 Mb/s | 46% | 52% | 39% |
| 1080p30 H.264, 15 Mb/s | 56% | 50% | 51% |
| 960×954 H.264, 0.6 Mb/s | 98% | 106% | 121% |
| 640×360 VP8, 0.3 Mb/s | 325% | 342% | 368% |

- **Best method:** divide the sample outputs by the source bytes in the same stretches, then apply that ratio to the whole video track. Errors ran from −10% to +15%. Scaling by duration ran from −14% to +24%.
- **Cost:** sampling took 22% to 28% of the CPU time of these short encodes. It's a fixed 6 seconds of video, so it's trivial for a long file and not worth doing for one under about 20 seconds.
- **Suggested rule:** abandon above about 115% predicted, and encode everything else. That would have dropped only the hopeless file. Between 85% and 115% the prediction can't tell.
- **An exact check on top:** stop any encode once its output passes the original's size. It can no longer win.

## What this couldn't establish

- **How the results look.** No viewing test was done. A few side-by-side checks, especially of grain and dark scenes, should come before the defaults are fixed.
- **4K.** The largest sample was 2552×1620.
- **Phone-recorded HDR, Dolby Vision 8.4, HDR10+, and high-bitrate camera H.265.** No samples were available.
- **Behaviour on other Macs, iPhones, Linux, and Intel.** Everything ran on one M4 Max.
- **VideoToolbox settings between 55 and 65,** and the recommended `-bf 3` beyond the four clips it was tried on.

FFmpeg 9.1's `xpsnr` filter also gave nonsense, 3 to 8 dB, on three of the ordinary samples when run at 10-bit. On the two that were checked, 8-bit input or `-cpuflags 0` gave normal values, which points to a fault in its ARM code. It appeared to depend on frame width. Those XPSNR scores were discarded. If converto ever checks quality itself, it shouldn't rely on that filter at 10-bit on Apple silicon.
