# Run installed tools instead of building encoders in

converto encodes by running the `ffmpeg`, `cjxl`, and `cwebp` the user has installed, and decodes HEIC with `heif-dec`. It links no encoder. Video needs `ffmpeg` whatever we do, since nothing else we found reads, decodes, encodes, and writes whole video files, so building in only the image encoders would save image-only users an install at the cost of a second way of running encoders.

## Considered Options

- **Build in the image encoders.** `libwebp-sys` matched `cwebp`'s sizes exactly. For JPEG XL, `jpegxl-rs` is GPL-3, and the pure-Rust `jixel` did well but was seven months old with one maintainer.
- **Link FFmpeg.** The Rust bindings still need FFmpeg installed, and tie the binary to its major version. Linking x265 would also put converto under GPL terms.
- **Decode HEIC with `ffmpeg` or `sips`.** `ffmpeg` merges HEIC tiles only from 8.1, and cut a row off images with an odd height. `sips` exists only on macOS.

## Consequences

- Exit code 0 doesn't prove a complete result: `ffmpeg` returned it for a video that was cut short. converto has to check each output itself.
- What converto can offer depends on the user's `ffmpeg`. Fedora's own build, for example, has no H.265 encoder.
