# Identifying a file from its contents

Research for [issue 5](https://github.com/brzzdev/converto/issues/5), measured on 28 December 2026 with macOS 27.3.1 (M4 Max), ffmpeg and ffprobe 9.1, cjxl 0.13.0, cwebp 1.6.0, `infer` 0.22.0, `file-format` 0.29.0, `image` 0.25.10, `imagesize` 0.15.0, and `mp4parse` 0.17.0.

## Answer

Read the header with a small reader of our own, and call `ffprobe` only for files whose header says they are a video container.

1. **Match a closed list of signatures** in the first 1 KiB. Anything not on the list is skipped as unsupported, and `ffprobe` never sees it.
2. **For images, read a little further** to tell still from animated, and lossy WebP from lossless. This only follows chunk lengths, with no decoding.
3. **For video containers, run `ffprobe` with the demuxer named**, for example `-f mov`, so that the file name cannot influence it. Accept the file as a video if it has a video stream that isn't an attached picture.
4. **Treat damage as an encoding result**, because headers of damaged files look fine. A zero exit code is not enough: see [Damaged files](#damaged-files).

In the test this gave the right format, the right still or animated answer, and the right audio or video answer for all 104 intact media files. It claimed none of the 14 files that were empty, junk, documents, or plain audio. Two raw photo look-alikes need a rule each: see [Raw photos](#raw-photos). The reader took about 90 non-blank lines and no dependencies. The JPEG XL header parser added 76 more, and converto may not need it.

If a dependency is preferred to our own signature list, `file-format` is the one to choose. It has no dependencies of its own and got 102 of 104 formats right, but steps 2 to 4 are still needed.

## How it was tested

The corpus is 199 synthetic files with known truth, made with ffmpeg, cjxl, cwebp, img2webp, webpmux, avifenc, heif-enc, sips, ImageMagick, and exiftool from generated test patterns:

- 104 intact media files, 67 images and 37 videos or audio in video containers. They include 27 renamed copies (21 with a wrong extension and 6 with none) and three names with `%03d`, `[1]`, or `{2}` in them.
- 16 files that are not convertible media: empty, all zeros, random bytes, HTML, text, SVG, PDF, PSD, ICO, AppleDouble, MP3, WAV, and two raw photo look-alikes.
- 79 damaged files: 55 truncated (to 50%, 98%, or 16 bytes) and 24 corrupt (random bytes in the middle, or the second half zeroed).

The WebP and JPEG XL labels were checked against `webpinfo` and `jxlinfo`. A read-only pass over 4,292 real files then read at most 64 KiB of each. A smaller set was copied to a temporary folder, read in full, and deleted.

The hand-written reader was corrected twice against this corpus (JPEG XL transcodes, and transport streams that start mid-packet), so its perfect score is not independent evidence. The real files are a better check. There it agreed with both `infer` and `file-format` on the format of every image and video. One real file was mislabelled: a MOV named `.mp4`.

## Detectors compared

Formats named correctly, over the 104 intact media files:

| Detector | Correct | Missed | Crates, itself included |
| --- | --- | --- | --- |
| Hand-written reader | 104 | none | 0 |
| `file-format`, all readers on | 102 | AVIF with a `mif1` major brand called HEIF; a transport stream starting mid-packet | 1 |
| `ffprobe` | 102 | the same AVIF called HEIC by its major brand; an MP4 named `clip%03d.jpg` read as an image sequence | external program |
| `infer` | 98 | HEIC sequence, 3GP, three transport streams, QuickTime with no `ftyp` box | 5 |
| `image::guess_format` | 42 | all JPEG XL and HEIC, animated AVIF, and every video | 101 with default features |

`ffprobe` reports Matroska and WebM as the same format, `matroska,webm`, which is counted as correct here. The `DocType` in the first 64 bytes separates them.

What each can say beyond the format:

| Question | `infer` | `file-format` | `image` decoders | `ffprobe` | Our reader |
| --- | --- | --- | --- | --- | --- |
| Animated GIF | no | no | yes, by decoding frames | yes, frame count | yes |
| Animated PNG | no | unreliable: missed one whose `acTL` wasn't the first chunk after `IHDR` | yes, but also for one-frame files | yes, but also for one-frame files | yes |
| Animated WebP | no | no | yes | yes | yes |
| Animated AVIF or HEIC | no | by major brand | no | yes, extra track | yes |
| Lossy or lossless WebP | no | no | `image-webp` only | indirectly, from the pixel format, stills only | yes |
| Audio-only MP4 | only as M4A | yes | no | yes | hands over to `ffprobe` |
| Audio-only MOV or WebM | no | no, calls them video | no | yes | hands over to `ffprobe` |

`mp4parse` also separated audio from video in every intact MP4 and MOV, but it covers no other container and brings 19 crates. As `ffprobe` will be needed for durations and codecs anyway, it earns nothing here.

### `ffprobe` must not be the first check

Given a `.jpg`, `.png`, or `.webp` name, `ffprobe` exited 0 and reported a video stream for all zeros, random bytes, an HTML page, an SVG, and an AppleDouble file. Its image demuxer scores a file on its extension alone, and scores a name such as `clip%03d.jpg` at the maximum as a numbered sequence ([img2dec.c](https://github.com/FFmpeg/FFmpeg/blob/n9.1/libavformat/img2dec.c#L155-L170)). Forcing the demuxer from the signature fixed this: `-f mov` read the MP4 inside `clip%03d.jpg` correctly, and the same held for `matroska`, `avi`, `mpegts`, `mpeg`, `asf`, and `flv`.

### Speed

The load average was 19 to 24 during the crate runs, and about 13 during the `ffprobe` run, so elapsed times are noisy. The crate figures are the fastest of three passes with files already cached, over 4,292 files, and include opening and reading each file.

| Detector | Read per file | All files | Per file |
| --- | --- | --- | --- |
| `image::guess_format` | 512 B | 56 ms | 13 µs |
| `infer` | 8 KiB | 62 ms | 14 µs |
| Hand-written reader | 64 KiB | 105 ms | 25 µs |
| `file-format` | 64 KiB | 112 ms | 26 µs |
| `ffprobe`, one process per file | as needed | not run on real files | 24 ms (22 ms CPU) |

The very first read of 1 KiB from every file took 0.7 seconds. So speed doesn't separate the crates, but `ffprobe` costs roughly a thousand times more per file. At 24 ms it would take about 100 seconds one at a time over 4,292 files, against about 3 seconds for the 117 videos among them.

## Telling similar files apart

**HEIC, AVIF, MP4, and MOV** all start with an `ftyp` box listing brands. Read the major brand and the whole compatible list, in this order:

1. `avif` or `avis` anywhere means AVIF. The specification requires one of them to be listed, and `avis` identifies an image sequence ([AVIF, Brands](https://aomediacodec.github.io/av1-avif/#brands-overview)).
2. `heic`, `heix`, `heim`, `heis`, `hevc`, `hevx`, or `mif1` anywhere means HEIC. With `hevc`, `hevx`, or `msf1` it is a sequence.
3. `crx ` is a Canon raw photo: skip it.
4. A major brand of `qt  ` means MOV, and anything else is MP4.

Checking only the major brand is what made two detectors call an AVIF a HEIC. QuickTime files may have no `ftyp`, as [Apple's specification](https://developer.apple.com/documentation/quicktime-file-format/file_type_compatibility_atom) makes it optional. They start with `moov`, `mdat`, `wide`, `free`, `skip`, or `pnot`: treat them as MOV.

**Still or animated:**

- **PNG:** an `acTL` chunk with more than one frame. It must come before the first `IDAT` ([PNG, acTL](https://www.w3.org/TR/png-3/#acTL-chunk)), so the walk stops there.
- **GIF:** a second image descriptor ([GIF89a, section 20](https://www.w3.org/Graphics/GIF/spec-gif89a.txt)). A looping extension proves nothing, as a one-frame GIF can carry one.
- **WebP:** more than one `ANMF` chunk ([container specification](https://developers.google.com/speed/webp/docs/riff_container)). The animation flag alone is also set in one-frame files.
- **AVIF and HEIC:** the sequence brands above.

A fixed prefix isn't enough for this. Within 64 KiB, 18 of 36 real GIFs and 15 of 458 real PNGs had no answer. Reading on by seeking past chunks answered all 36 GIFs and all 386 PNGs under 30 MB. The larger PNGs were not retried.

**Audio-only MP4:** the brands don't say, so it needs the track list. Cover art appears in `ffprobe` as a video stream with `attached_pic` set, so ignore those streams. Without this check ffmpeg happily wrote an audio-only output with exit code 0, when the video stream was mapped as optional.

## Lossy or lossless

**WebP can be told apart by its codec.** A `VP8 ` chunk is lossy and `VP8L` is lossless, in stills and in each animation frame, and one animation can mix the two. This was right for all WebP files tested. It describes the last encoding only: `cwebp -near_lossless` alters pixels and still writes `VP8L`, and a lossless WebP may hold a picture that was once a JPEG.

**JPEG XL can be proved lossy, but not lossless.** The header has one relevant bit, `xyb_encoded`:

- Set means lossy.
- Clear means lossless, a JPEG repacked without loss, or lossy compression that kept the original colour space. `cjxl -d 1 --disable_perceptual_optimizations` makes the last kind, and `jxlinfo` calls it "(possibly) lossless" ([jxlinfo.cc](https://github.com/libjxl/libjxl/blob/v0.13.0/tools/jxlinfo.cc#L171)).
- A `jbrd` box marks a repacked JPEG that can be restored. It can come after the first piece of the codestream, so scan every box. A JPEG repacked with `--allow_jpeg_reconstruction=0` has no such box, and looks lossless.

The bit parser agreed with `jxl-oxide`, an independent decoder with 39 crates, on that bit and on animation for all 2,450 real JPEG XL files. If converto simply skips files already in JPEG XL, it needs only the signature.

## Mislabelled files

None of the three encoders failed because of a wrong or missing extension.

| Tool | How it chooses a decoder | What to watch for |
| --- | --- | --- |
| cjxl | Contents only ([decode.cc](https://github.com/libjxl/libjxl/blob/v0.13.0/lib/extras/dec/decode.cc#L204)) | This build read JPEG, PNG, APNG, GIF, and JPEG XL. WebP, HEIC, AVIF, TIFF, and BMP failed with "Getting pixel data failed", whatever they were named |
| cwebp | Contents only ([image_dec.c](https://github.com/webmproject/libwebp/blob/v1.6.0/imageio/image_dec.c#L41)) | Reads JPEG, PNG, TIFF, and still WebP. GIF, HEIC, AVIF, JPEG XL, BMP, and animated WebP failed |
| ffmpeg | Contents, plus the extension for image names | Renamed videos all encoded, but so did JPEGs, as one-frame videos. A video under a `%03d.jpg` name failed to encode, though `ffprobe` read it once the demuxer was forced |

The likely cause of encode failures on mislabelled files is therefore choosing the encoder, or its options, from the extension: a WebP named `.jpg` sent to cjxl fails, and so does a HEIC. Choosing from the contents avoids it.

Three other results affect files whose names are correct:

- **cwebp turned an animated PNG into a still and exited 0.** Its help says animated PNG is unsupported, but it doesn't refuse one. converto must check for animation itself.
- **cjxl refused valid JPEGs in lossy mode when the first segment was a comment or Photoshop data.** It accepts only five values for the fourth byte: `DB`, `E0`, `E1`, `E2`, and `EE`. Repacking the same files without loss worked. One of 1,164 real JPEGs was affected, and failed the same way.
- **cjxl also refused the CMYK JPEG** in both modes, and so did cwebp.

## Damaged files

Damage mostly doesn't show before encoding. The header reader named the format of 78 of 79 damaged files as if they were fine (a WebM cut to 16 bytes was called Matroska), and `ffprobe` returned an error for only 8 of 79. Those were MP4 and MOV files that had lost their `moov` index, and files cut to 16 bytes.

Encoding catches more, but not everything:

| Encoder | Damaged inputs it accepted with exit code 0 |
| --- | --- |
| cjxl, default (JPEG repacked without loss) | none |
| cjxl, lossy from JPEG | 5 of the 7 damaged JPEGs, with no warning: all those cut to 50% or 98%, and the one with a zeroed half |
| cwebp | 2: lossy WebP with damaged data and an intact length |
| ffmpeg | 17 of the 22 damaged videos with more than 16 bytes |

An accepted damaged file is smaller, so a "keep it if it's smaller" rule would replace the original with a partial copy. These checks closed the gaps:

- **JPEG:** walk the segments and confirm that the image data reaches its end marker. This took 16 lines, caught all 7 damaged JPEGs, and passed all 60 real JPEGs tried. It ignores trailing data after the end marker. It proves the file isn't cut short, but altered bytes inside the image data can still get through.
- **Video:** treat any ffmpeg error output (`-v error`) as a failure. That caught all 17. `-xerror` alone caught 10, missing truncated Matroska and WebM. Comparing durations caught 5 of the 7 that `-xerror` missed. In the other two, 98% of the file was present and the output was only about 0.05 seconds short.
- **Lossy WebP:** nothing found the damage. `dwebp`, `webpinfo`, and the `image` crate all accepted both files too.

The strict video rule has a cost: 1 of 24 real videos decoded completely but printed an error about timestamps. That came from the null output used for the test, so it may not appear in a real encode.

## Raw photos

- **DNG and other TIFF-based raw files start with a TIFF signature.** Every detector called the test DNG a TIFF, and cwebp converted it with exit code 0. Accepting TIFF by signature alone risks replacing a raw photo with a small rendering of it. The simplest safe choice is to leave TIFF out of v1. Otherwise, require a `.tif` or `.tiff` extension as well, and reject files with a `DNGVersion` tag.
- **Canon CR3 is an MP4-style container.** An MP4 relabelled with CR3's brand was reported as a video by `ffprobe`. `file-format` recognised the brand.

Both look-alikes were synthetic, and no real raw file was tested.

A JPEG with an MP4 appended, as motion photos have, is identified as a JPEG. Lossless repacking with cjxl kept the video, while lossy cjxl and cwebp dropped it silently.

## What was not established

- Behaviour on real camera raw files, real motion photos, HDR gain maps, or HEIC photos from phones: 11 real HEIC files had only their first 64 KiB read.
- Whether the timestamp message above appears when encoding to MP4.
- How often AVIF files with a `mif1` major brand occur. The one tested was made by editing the brand.
- Linux and other encoder versions. A cjxl built with other libraries may read a different set of formats.
