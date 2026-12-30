# Run installed tools instead of building encoders in

converto encodes by running the `ffmpeg`, `cjxl`, and `cwebp` the user has installed, and decodes HEIC with `heif-dec` on macOS and Linux. It links no encoder. We found nothing outside FFmpeg that reads, decodes, encodes, and writes whole video files, and running the user's copy is the simplest way to depend on it. Building in only the image encoders would save image-only users an install, but add a second way of running encoders.

## Considered Options

- **Build in the image encoders.** `libwebp-sys` matched `cwebp`'s sizes exactly. For JPEG XL, building libjxl in needs CMake and a C++ compiler, and the `jpegxl-rs` wrapper is GPL-3. The pure-Rust `jixel` did well but was seven months old with one maintainer.
- **Link FFmpeg.** Linked dynamically, it must still be installed, and the binary is tied to its major version. Linked statically, every target needs its own build of FFmpeg and its encoders. Either way, distributing converto linked to an FFmpeg that includes x265 brings converto under the GPL.
- **Decode HEIC with `ffmpeg` or `sips`.** `ffmpeg` merges HEIC tiles only from 8.1, and cut a row off images with an odd height. `sips` exists only on macOS.

## Consequences

- Exit code 0 doesn't prove a complete result: `ffmpeg` and `cjxl` returned it for files that were cut short. converto has to check for damage itself.
- A whole result can still have the wrong pixels: `cjxl` cut the levels of PNGs with an `sBIT` chunk. converto compares a lossless JPEG XL with its PNG, and links the `png` crate to read that, because `cjxl` is the only installed tool that reads every PNG exactly.
- `ffmpeg` decoded some TIFFs wrongly with exit code 0, above all tiled ones. converto accepts only the plainest kinds, and links the `tiff` crate as a second decoder. It skips a TIFF if the two disagree, and compares a lossless result with what the crate read.
- `ffmpeg` can also miss that the end of a BMP is gone. converto checks the length first, accepts only the plainest kinds, and has a small decoder of its own to compare with in the same way, because those kinds take so little to read.
- What converto can offer depends on the user's `ffmpeg`: Fedora's own build has no x265.
