# Installed encoders or built-in ones?

Researched on 28 December 2026. Resolves the question in [issue 4](https://github.com/brzzdev/converto/issues/4). "Measured" means run on an Apple M4 Max with macOS 27.3.1; everything else was read from the linked source.

## Answer

**Recommendation: call installed `ffmpeg`, `cjxl`, and `cwebp`.**

- **Video has no practical built-in route.** The job needs a demuxer, decoders for whatever is in the folder, an encoder, and a muxer that carries audio and metadata over. FFmpeg is the only thing found that does all of it. Rust bindings still need the same FFmpeg installed, and tie the binary to its major version.
- **Images could be built in.** `libwebp-sys` compiles libwebp in 6 seconds and gave the same file sizes as `cwebp`. For JPEG XL, linking libjxl needs CMake. The pure-Rust `jixel` crate did well here, but it is seven months old and has one maintainer.
- **Building in only the images saves one install and adds a second way of running encoders.** `ffmpeg` would still be required for video. Calling all three tools needs no encoder crate, keeps the binary near 0.4 MB, and leaves x265's GPL code out of it.

Calling tools has one serious cost: **exit code 0 does not mean the whole file was converted.** `ffmpeg` returned 0 for a video cut to a third of its bytes, and wrote 2.6 of its 6 seconds. A partial result is also smaller, so it would pass a "keep it if it is smaller" check. converto must check the output itself.

## Rust crates

Versions, dates, licences, and dependencies come from the crates.io API. "Crates" is the number of locked packages other than the test program.

### JPEG XL

| Crate | Latest | Encodes | Licence | Build needs |
|---|---|---|---|---|
| [jpegxl-rs](https://crates.io/crates/jpegxl-rs) | 0.17.0, 2026-11-21 | Yes, through libjxl 0.13, JPEG transcoding included | GPL-3.0-or-later | Installed libjxl of at least the matching version, or CMake and a C++ compiler with `vendored` |
| [jxl-sys](https://crates.io/crates/jxl-sys) | 0.1.13, 2026-12-01 | Yes, raw libjxl bindings | MIT or Apache-2.0 | CMake, a C++ compiler, and libclang for bindgen |
| [jixel](https://crates.io/crates/jixel) | 0.6.1, 2026-12-28 | Yes, pure Rust: lossy, lossless, and JPEG transcoding | BSD-3-Clause or Apache-2.0 | Rust 1.94 |
| [jxl-encoder](https://crates.io/crates/jxl-encoder) | 0.4.1, 2026-12-22 | Yes, pure Rust: lossy, lossless, and JPEG transcoding behind a feature | AGPL-3.0 or commercial | Rust 1.93 |
| [zune-jpegxl](https://crates.io/crates/zune-jpegxl) | 0.5.5, 2026-12-23 | Described as a "modular" encoder; not tested | MIT, Apache-2.0, or Zlib | Rust 1.80 |
| [jxl](https://crates.io/crates/jxl), [jxl-oxide](https://crates.io/crates/jxl-oxide) | 0.8.0 and 0.12.6 | **Decode only** | BSD-3-Clause; MIT or Apache-2.0 | Rust |

- `jpegxl-rs` is GPL even though libjxl is BSD, so linking it affects converto's own licence.
- Its [build script](https://github.com/inflation/jpegxl-rs/blob/master/jpegxl-sys/build.rs) rejects an installed libjxl older than 0.13 when it uses `pkg-config`. That rules out current Debian stable and Ubuntu LTS packages.
- [jixel](https://github.com/awxkee/jixel) began in May 2026 as a port of libjxl-tiny and has had 60 releases. Its [CI](https://github.com/awxkee/jixel/blob/master/.github/workflows/build_push.yml) runs on Linux only, with no macOS job.

### WebP

| Crate | Latest | Encodes | Licence | Build needs |
|---|---|---|---|---|
| [libwebp-sys](https://crates.io/crates/libwebp-sys) | 0.14.5, 2026-11-28 | Yes, bundled libwebp 1.6.0 | MIT (libwebp is BSD) | [A C compiler; CMake is not needed](https://github.com/NoXF/libwebp-sys#readme) |
| [webp](https://crates.io/crates/webp) | 0.3.1, 2025-08-29 | Yes, safe wrapper over libwebp-sys | MIT or Apache-2.0 | As above |
| [image-webp](https://crates.io/crates/image-webp) | 0.2.5, 2026-12-02 | Yes, pure Rust; [lossy is new in 0.2.5](https://github.com/image-rs/image-webp/blob/main/CHANGES.md) | MIT or Apache-2.0 | Rust 1.80 |
| [zenwebp](https://crates.io/crates/zenwebp) | 0.6.0, 2026-12-28 | Yes, pure Rust; not tested | AGPL-3.0 or commercial, plus MIT or Apache-2.0 parts | Rust 1.93 |

### HEVC and AV1

| Crate | Latest | What it covers | Licence | Build needs |
|---|---|---|---|---|
| [ffmpeg-next](https://crates.io/crates/ffmpeg-next) | 9.1.0, 2026-11-11 | Everything the linked FFmpeg has; [maintenance mode](https://github.com/zmwangx/rust-ffmpeg#readme) | WTFPL, plus FFmpeg's licence | FFmpeg development files, `pkg-config`, libclang |
| [rsmpeg](https://crates.io/crates/rsmpeg) | 0.18.0, 2025-08-24 | The same idea, for FFmpeg 8.0 | MIT, plus FFmpeg's | As above |
| [ffmpeg-sidecar](https://crates.io/crates/ffmpeg-sidecar) | 2.7.1, 2026-11-27 | Runs the `ffmpeg` program and parses its output | MIT | None |
| [x265](https://crates.io/crates/x265), [x265-sys](https://crates.io/crates/x265-sys) | 0.1.1 (2023), 0.1.0 (2019) | Old x265 bindings | MIT; GPL-3.0 | x265 |
| [videotoolbox](https://crates.io/crates/videotoolbox) | 0.23.0, 2026-12-10 | Apple's HEVC encoder, macOS only; not tested | MIT or Apache-2.0 | Not checked |
| [heifer-hevc-enc](https://crates.io/crates/heifer-hevc-enc) | 1.11.0, 2026-12-26 | Pure-Rust HEVC for HEIF stills and image sequences | MIT or Apache-2.0 | Rust 1.88 |
| [rav1e](https://crates.io/crates/rav1e) | 0.8.1, 2025-06-16 | Pure-Rust AV1 encoder | BSD-2-Clause | NASM for x86 assembly |
| [shiguredo_svt_av1](https://crates.io/crates/shiguredo_svt_av1) | 2026.2.0, 2026-08-12 | SVT-AV1 bindings | Apache-2.0 | [Downloads a prebuilt library by default](https://github.com/shiguredo/svt-av1-rs#readme); from source needs Git, a C compiler, and NASM |
| [zenav1-svt](https://crates.io/crates/zenav1-svt) | 0.2.0, 2026-12-15 | Rust port of SVT-AV1; [refuses video outside a limited range](https://github.com/imazen/zenav1-svt#readme) | AGPL-3.0 or commercial | Rust 1.98 |

These encoder crates take raw frames. Apart from the FFmpeg ones, none opens an arbitrary video or copies its audio. No maintained x265 binding turned up in the crates.io searches.

## Builds measured

Release builds with thin LTO, one codegen unit, and stripped symbols. One-minute load averages were 17 to 41, so **elapsed times are noisy; CPU time is the better guide.**

| Test program | Crates | Elapsed | CPU | Binary | Needs at run time |
|---|---:|---:|---:|---:|---|
| Runs `ffmpeg`, reads progress | 0 | 2 s | 3 s | 0.41 MB | `ffmpeg` |
| libwebp-sys | 11 | 6 s | 14 s | 0.67 MB | Nothing |
| image-webp | 3 | 3 s | 4 s | 0.41 MB | Nothing |
| jixel | 4 | 103 s | 110 s | 7.10 MB | Nothing |
| jxl-encoder | 43 | 88 s | 135 s | 8.72 MB | Nothing |
| jpegxl-rs, installed libjxl | 24 | 6 s | 14 s | 0.38 MB | libjxl 0.13 |
| jpegxl-rs, `vendored` | 29 | failed | | | |
| rav1e, without its command-line features | 76 | 69 s | 43 s | 1.53 MB | Nothing |
| ffmpeg-next, installed FFmpeg | 30 | 19 s | 22 s | 0.34 MB | FFmpeg 9 libraries |

- The vendored libjxl build stopped with ``is `cmake` not installed?``. This Mac has no CMake, `pkg-config`, or NASM, and none was installed for the test. For scale, the crate's [CI test step](https://github.com/inflation/jpegxl-rs/actions/runs/52268982655) takes 126 s on macOS and 135 s on Ubuntu, and libjxl's own [static Linux `cjxl`](https://github.com/libjxl/libjxl/releases/tag/v0.13.0) is 7.8 MB.
- `ffmpeg-next` first failed because `pkg-config` was missing. It built once a small stand-in script supplied the same answers.
- That binary links `libavcodec.63.dylib` and six more versioned FFmpeg libraries. A new major FFmpeg would stop it starting until it is rebuilt. Running the `ffmpeg` program avoids that.
- Homebrew's encoder libraries give a rough idea of static size: x265 7.8 MB, SVT-AV1 3.1 MB, libavcodec 9.9 MB.

### Do the built-in image encoders match the tools?

Ten JPEG photos were scaled to at most 2048 pixels a side and encoded at four or five settings. Sizes were interpolated to equal scores. This is a small sample.

| Encoder | Against | Size at equal SSIMULACRA2 score of 80 | Mean CPU per encode |
|---|---|---:|---:|
| jixel | `cjxl` | 0.89 (0.82 to 1.02) | 0.41 s, against 1.22 s |
| jxl-encoder | `cjxl` | 0.98 (0.94 to 1.03), nine photos | 0.85 s, against 1.22 s |
| libwebp-sys | `cwebp` | 1.00, same size at every setting | 0.15 s, against 0.19 s |
| image-webp | `cwebp` | 2.30 at a score of 70, five photos; it rarely reached 80 | 0.06 s, against 0.19 s |

- **jixel's lead depends on the metric.** With Butteraugli it was level with `cjxl`: 0.99 at a maximum of 2.0, and 1.00 at a 3-norm of 0.8.
- The same distance setting means different things in the two. At 1.0, `jixel` scored lower and wrote smaller files, so settings tuned on `cjxl` would not carry over.
- Lossless JPEG transcoding on the ten originals left 78.3% of the bytes with `cjxl` and 77.7% with `jixel`. `djxl` rebuilt every `jixel` file into the exact original JPEG.
- `image-webp` lossy output is not good enough for this job today.

## Calling the tools

Measured with ffmpeg 9.1, cjxl 0.13.0, and cwebp 1.6.0 from Homebrew.

### Progress

`ffmpeg -nostdin -nostats -loglevel error -progress pipe:1` writes `key=value` blocks to standard output, [every 0.5 seconds by default](https://ffmpeg.org/ffmpeg.html), each ending in `progress=continue` or `progress=end`:

```text
frame=81
fps=0.00
stream_0_0_q=21.0
bitrate=3932.3kbits/s
total_size=1310768
out_time_us=2666667
out_time_ms=2666667
out_time=00:00:02.666667
dup_frames=0
drop_frames=0
speed=5.27x
progress=continue
```

- Percentage is `out_time_us` divided by the duration from `ffprobe`. `out_time_ms` holds the same microsecond value despite its name, and [can be `N/A`](https://code.ffmpeg.org/FFmpeg/FFmpeg/src/branch/master/fftools/ffmpeg.c).
- `cjxl` reports no progress, only a summary at the end. libjxl's `encode.h` showed no progress or cancel function either, so linking it would not help.
- `cwebp -progress` writes `[file]:  12 %` to standard error, separated by carriage returns.
- For images, counting finished files is enough.

### Errors

| Case | ffmpeg | cjxl | cwebp |
|---|---|---|---|
| Missing input | 254 | 1 | 1 |
| Not media | 183 | 1 | 1 |
| Output folder missing | 254 | 1 | 1 |
| Unknown encoder | 8 | n/a | n/a |
| Damaged video, bytes flipped | **0**; 183 with `-xerror -err_detect explode` | n/a | n/a |
| Video cut short, index at the front | **0**; 183 with `-xerror` | n/a | n/a |
| Cut-off JPEG | n/a | 1 when transcoding, **0 with `-j 0`** | 1 |
| Wider than 16,383 pixels | n/a | not tested | 1, and leaves an empty file |

- By default `ffmpeg` only fails for decoding errors when [more than two thirds of frames fail](https://ffmpeg.org/ffmpeg.html) (`-max_error_rate`, exit code 69). `-xerror` is stricter, but may reject old files with one harmless fault. How strict to be is a product decision.
- `ffmpeg` messages are specific: `Unknown encoder 'libnope'`, `moov atom not found`. `cjxl` is vague: a damaged PNG gives only `Getting pixel data failed.`
- **Text on standard error is not a failure signal.** SVT-AV1 prints about 20 information lines there even with `-loglevel error`. Setting `SVT_LOG=1` in the environment silenced them.
- Show the user the last lines of standard error. Don't build logic on `ffmpeg`'s exact numbers: many are system error codes cut to one byte.

### Cancelling

| Signal | ffmpeg | cjxl | cwebp |
|---|---|---|---|
| SIGINT or SIGTERM | Stops in 1.2 to 6.2 s, exits 255, **leaves a playable partial file** | Stops at once, no output file | Stops at once, leaves an empty file |
| SIGKILL | Stops at once, leaves an unplayable file | As above | As above |
| `q` on standard input | Stops in 1.3 to 3.1 s, **exits 0** with a partial file | n/a | n/a |

- Always write to a temporary name, and rename only after checks pass.
- Pass `-nostdin`, so a stray `q` can't end an encode that then looks successful.
- Ctrl+C in a terminal reaches the child too, unless it is started in [its own process group](https://doc.rust-lang.org/std/os/unix/process/trait.CommandExt.html#tymethod.process_group).
- The standard library has no signal handling. Cleaning up on Ctrl+C needs a small crate, such as [ctrlc](https://crates.io/crates/ctrlc) or [signal-hook](https://crates.io/crates/signal-hook).
- Since partial files are thrown away, killing the child outright is the simplest cancel.

### What converto must check

1. The exit code is 0.
2. The output exists, is not empty, and can be opened.
3. For video, the duration of the output's video stream matches the source. In the cut-short test the source header still said 6 seconds while the output held 2.6, so this catches it.
4. Only then, that it is smaller.

A test program using only the standard library ran `ffmpeg`, read progress from one pipe while a thread drained the other, and reported both success and the cut-short failure correctly.

### Input formats

From the tools' own help: `cjxl` reads JXL, PPM, PNM, PFM, PAM, PGX, PNG, APNG, GIF, JPEG, and EXR. `cwebp` reads WebP, JPEG, PNG, PNM, and TIFF, but not animated PNG or WebP. **Neither lists HEIC**, the usual iPhone photo format, and `cjxl` lists neither TIFF nor WebP. Built-in encoders have the same gap, since they take pixels. `cwebp` also drops metadata unless given `-metadata all`.

## What packages include

| System | ffmpeg | x265 | SVT-AV1 | `cjxl` | `cwebp` |
|---|---|---|---|---|---|
| [Homebrew](https://formulae.brew.sh/formula/ffmpeg) | 9.1 | Yes | Yes | `jpeg-xl` 0.13.0 | `webp` 1.6.0 |
| [Arch](https://archlinux.org/packages/extra/x86_64/ffmpeg/) | 9.1 | Yes | Yes | `libjxl` 0.13.0 | `libwebp-utils` 1.6.0 |
| [Debian 13](https://packages.debian.org/trixie/ffmpeg) | 7.1.5 | Yes | Yes | `libjxl-tools` 0.11.2 | `webp` 1.5.0 |
| [Ubuntu 26.04](https://packages.ubuntu.com/resolute/ffmpeg) | 8.0.1 | Yes | Yes | `libjxl-tools` 0.11.1 | `webp` 1.5.0 |
| [Ubuntu 24.04](https://packages.ubuntu.com/noble/ffmpeg) | 6.1.1 | Yes | Yes | `libjxl-tools` 0.7.0 | `webp` 1.3.2 |
| [Fedora](https://src.fedoraproject.org/rpms/ffmpeg/blob/rawhide/f/ffmpeg.spec) `ffmpeg-free` | 9.0.3 | **No** | Yes | `libjxl-utils` 0.11.2 | `libwebp-tools` 1.6.0 |
| Fedora with [RPM Fusion](https://github.com/rpmfusion/ffmpeg/blob/master/ffmpeg.spec) | 9.1 | Yes | Yes | As above | As above |

Fedora figures are for Rawhide. The x265 and SVT-AV1 entries for Debian and Ubuntu come from the dependencies of their libavcodec packages ([Debian 13](https://packages.debian.org/trixie/libavcodec61), [Ubuntu 26.04](https://packages.ubuntu.com/resolute/libavcodec62), [Ubuntu 24.04](https://packages.ubuntu.com/noble/libavcodec60)). No Linux package was run.

- **Fedora's own build can't write or read HEVC with FFmpeg's native codecs.** Its spec disables the H.264 and HEVC decoders and checks that x265 is off. Most phone video would need RPM Fusion's `ffmpeg`, which conflicts with `ffmpeg-free`.
- **Homebrew's standard `ffmpeg` has no JPEG XL or WebP encoder**, so it can't replace `cjxl` and `cwebp`. `ffmpeg-full` has both, but is not linked into the path by default.
- Ubuntu 22.04's ffmpeg 4.4 has [no `-crf` option for SVT-AV1](https://github.com/FFmpeg/FFmpeg/blob/n4.4.2/libavcodec/libsvtav1.c). [Version 6.1 does](https://github.com/FFmpeg/FFmpeg/blob/n6.1.1/libavcodec/libsvtav1.c), so Ubuntu 24.04 is a sensible floor.
- `cjxl` 0.7 already has [the distance, effort, thread, and JPEG transcoding options](https://github.com/libjxl/libjxl/blob/v0.7.0/tools/cjxl_main.cc).

converto should therefore ask `ffmpeg -encoders` what it has, not assume it from the version, and offer only formats that will work.

## Install steps

| Route | User on macOS | User on Linux | To build converto |
|---|---|---|---|
| Installed tools | `brew install ffmpeg jpeg-xl webp`, or one step if a formula [declares them as dependencies](https://docs.brew.sh/Formula-Cookbook) | Three packages, plus RPM Fusion on Fedora | Rust only |
| Tools for video, built-in images | `brew install ffmpeg` | One package, plus RPM Fusion on Fedora | Rust and a C compiler (libwebp) |
| Linked FFmpeg and libjxl | The same libraries, at matching major versions | The same, with matching versions | Also `pkg-config`, libclang, and development packages |
| Everything static | None | None | Also CMake and NASM on x86, and builds of FFmpeg, x265, SVT-AV1, and libjxl for each target |

The three Homebrew packages and their dependencies take about 333 MiB on this Mac.

## Licences and patents

This reports what the sources say. It is not legal advice.

**Copyright licences**

- **x265** is [GPL 2, or a paid commercial licence](https://x265.readthedocs.io/en/master/introduction.html).
- **FFmpeg** is LGPL 2.1 or later, but [if GPL parts are used, "the GPL applies to all of FFmpeg"](https://ffmpeg.org/legal.html). Homebrew's build turns those parts on and is GPL-3.0-or-later.
- **SVT-AV1** is [BSD 3-Clause Clear](https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/master/LICENSE.md), which grants no patent rights itself; those come from the AOM licence below. **libjxl** and **libwebp** are BSD-3-Clause.
- GPL 2 [covers a whole work based on the program when it is distributed](https://github.com/Multicorewareinc/x265/blob/master/COPYING), and requires source with binaries. It excludes "mere aggregation" and separate, independent works. So a binary with x265 linked in would carry GPL terms. A converto that ships no x265 or FFmpeg code and starts a program the user installed is a different case. The FSF's FAQ on running separate programs could not be reached to quote.

**Patents**

- **HEVC:** x265's authors say its licence does [not cover patents, and that you are responsible for licensing any needed](https://x265.readthedocs.io/en/master/introduction.html). Access Advance says it licenses [HEVC encoders in software](https://accessadvance.com/topic-what-do-we-license/). Asked about free downloads, it answers: ["In general, HEVC software downloaded by users requires a license. However, there are some situations wherein a license is not needed."](https://accessadvance.com/faq/) The former Via LA pool, [now run by an Access Advance subsidiary](https://www.via-la.com/licensing-2/hevc-vvc/hevc-vvc-license-fees), lists no fee for the first 100,000 units a year. That page does not say how it treats software.
- **AV1:** the Alliance for Open Media grants a [royalty-free patent licence](https://aomedia.org/license/patent-license/) from its licensors, to be included with any binary. It covers only their patents.
- **JPEG XL and WebP:** Google grants royalty-free patent licences for [libjxl](https://github.com/libjxl/libjxl/blob/main/PATENTS) and [libwebp](https://github.com/webmproject/libwebp/blob/main/PATENTS). Each ends if you bring a patent suit over that code.

Shipping an HEVC encoder raises the pool's question directly. Calling the user's own `ffmpeg` means converto distributes no encoder. Whether that settles it is a question for a lawyer.

## Not established

- Nothing was built or run on Linux: no container runtime was running.
- Size and build time of a vendored libjxl, or a fully static FFmpeg with x265 and SVT-AV1, were not measured.
- The `shiguredo_svt_av1`, `videotoolbox`, `zune-jpegxl`, `zenwebp`, and pure-Rust HEVC crates were not built.
- `jixel` was not tested on transparency, colour profiles, high bit depth, very large images, or damaged input.
- Encoder settings and output quality of the video encoders are outside this question.
