# JPEG XL and WebP settings

Research for [ticket 2](https://github.com/brzzdev/converto/issues/2). Measured on 28 December 2026 with libjxl 0.13.0 and libwebp 1.6.0 on an M4 Max. It recommends settings and leaves the decision to [ticket 11](https://github.com/brzzdev/converto/issues/11).

## Short answer

Three choices are worth offering:

| Choice | JPEG input | Everything else |
| --- | --- | --- |
| Lossy JPEG XL | the smaller of `cjxl -j 0 -d 1 -e 7` and `cjxl -j 1 -d 0 -e 7` | the smaller of `cjxl -d 1 -e 7` and `cjxl -d 0 -e 7` |
| Lossless JPEG XL | `cjxl -j 1 -d 0 -e 7`, which can be turned back into the same JPEG file | `cjxl -d 0 -e 7` |
| WebP | `cwebp -q 90 -m 6 -sharp_yuv -metadata all` | the smaller of that and `cwebp -z 6 -metadata all` |

- **Lossy JPEG XL at distance 1 is the best default.** It took photos to 12% of their lossless JPEG XL size with a median SSIMULACRA 2 score of 86. WebP at quality 90 needed 15% and scored 80. WebP had to go to quality 95 and 24% to reach 84.
- **Lossless wins only on flat images**, mostly screenshots. It beat distance 1 on 17 of 32 screenshots and on 2 of 37 other images. Trying both and keeping the smaller cut the screenshot total by 13% against always using lossy.
- **There is a cheap predictor.** Count the pixels that differ from the pixel to their left. Under 7%, lossless was smaller on 16 of 19 images. Over 30%, it never was (36 images).
- **For JPEG input, lossless transcoding saved 23% with no quality loss and never grew a file.** Re-encoding the pixels at distance 1 saved 43%. WebP at quality 90 saved 28% once files that grew were skipped, so it gives up quality for little more than transcoding saves.
- **The worst silent losses are avoidable**: `cwebp` keeps only the first frame of an animated PNG, `cjxl -j 0` drops a JPEG's XMP, `cwebp` drops all metadata and the colour profile unless told otherwise, and Chromium ignores the rotation tag in a WebP. See [What is lost](#what-is-lost).

## How this was measured

**Quality matrix.** 69 images, each converted to 8-bit sRGB without a profile before anything else, so both encoders and the scorer saw the same pixels:

| Kind | Count | Source |
| --- | --- | --- |
| Photo | 14 | photos and wallpapers (JPEG and HEIC), halved in size to hide earlier compression, then a 1536 px centre crop |
| Wallpaper | 11 | PNG, 1536 px centre crop |
| Art | 12 | PNG avatars, generated art, and graphics, 1536 px centre crop |
| Screenshot | 16 | personal screenshots stored losslessly |
| Web page | 16 | fresh 2560×1600 captures of public pages: articles, documentation, code, a map, and photo pages |

The personal screenshots were kept losslessly in the first place, so they probably lean towards images where lossless does well. The web captures have no such bias.

JPEG XL was decoded to sRGB (`djxl --color_space=RGB_D65_SRG_Rel_SRG`) before scoring. Lossless output scored exactly 100 on every image, which confirms the comparison is sound.

**JPEG set.** 39 real JPEGs (17 photos, 14 wallpapers, 8 others; 81.5 MB) encoded whole, and scored on a centre crop against the decoded original.

**Survival tests.** Generated files, one per feature, passed through each encoder and read back with `exiftool`, `jxlinfo`, `webpmux`, and a pixel comparison.

[SSIMULACRA 2](https://github.com/cloudinary/ssimulacra2#readme) scores run up to 100. The tool describes 70 as high quality, 80 as impossible to tell from the original side by side at 1:1, 85 as impossible to tell in a flip test, and 90 as visually lossless. "p10" below is the score that 10% of images fell under. No person compared any of these images, so "faithful" here means "scores well".

CPU time is user plus system time. The machine was shared, with a load average between 11 and 66, so elapsed times are not reported.

## Lossy, near-lossless, and lossless

Size is the total for the kind as a percentage of lossless JPEG XL at effort 7. Each cell is size, then median score / p10.

| Setting | Photo | Wallpaper | Art | Screenshot | Web page |
| --- | --- | --- | --- | --- | --- |
| JXL `-d 0.5` | 24%, 91 / 88 | 28%, 92 / 90 | 33%, 92 / 90 | 44%, 94 / 89 | 64%, 89 / 88 |
| **JXL `-d 1`** | **12%, 86 / 79** | **17%, 90 / 85** | **23%, 89 / 82** | **37%, 91 / 89** | **50%, 88 / 86** |
| JXL `-d 1.5` | 7%, 81 / 70 | 13%, 87 / 80 | 17%, 87 / 75 | 31%, 89 / 86 | 41%, 87 / 84 |
| JXL `-d 2` | 5%, 78 / 61 | 10%, 83 / 76 | 14%, 84 / 67 | 27%, 87 / 83 | 36%, 85 / 82 |
| JXL `-d 1 -m 1` | 13%, 87 / 84 | 15%, 88 / 83 | 23%, 87 / 83 | 19%, 90 / 85 | 32%, 86 / 85 |
| WebP `-q 80` | 7%, 71 / 65 | 9%, 77 / 68 | 17%, 80 / 69 | 21%, 85 / 68 | 30%, 84 / 70 |
| WebP `-q 85` | 10%, 75 / 71 | 12%, 80 / 74 | 20%, 83 / 77 | 24%, 87 / 78 | 34%, 85 / 79 |
| **WebP `-q 90`** | **15%, 80 / 78** | **16%, 83 / 80** | **24%, 87 / 83** | **29%, 88 / 82** | **42%, 87 / 84** |
| WebP `-q 95` | 24%, 84 / 82 | 26%, 85 / 83 | 31%, 89 / 85 | 38%, 89 / 86 | 55%, 87 / 85 |
| WebP `-near_lossless 60` | 72%, 93 / 90 | 74%, 93 / 91 | 68%, 94 / 92 | 77%, 94 / 92 | 76%, 91 / 89 |
| WebP `-z 6` (lossless) | 105% | 107% | 100% | 91% | 100% |
| JXL `-d 0` (lossless) | 100% | 100% | 100% | 100% | 100% |

- Distance 1.5 is the point where the weakest tenth of photos drops to 70. Distance 1 keeps it at 79.
- The lowest single score at distance 1 was 73, and at WebP quality 90 it was 61, both on art. A fixed setting doesn't guarantee a fixed quality.
- Near-lossless WebP is not worth offering. For every kind, taking the smaller of quality 90 and near-lossless 60 gave the same total as quality 90 and plain lossless, to within 0.5%.
- **JPEG XL's modular mode (`-m 1`) at distance 1 is a strong option for screenshots.** It was 40% smaller than ordinary distance 1 across all 32, for a median score of 87 against 89. It was no smaller on photos. Adding it as a third candidate would cut the best-of-both screenshot total by 43%, and the web page total by 24%.
- Five images had real transparency. Lossy totals were 509 kB for JPEG XL at distance 1 and 417 kB for WebP at quality 90, against 3.26 MB and 3.16 MB lossless. Both encoders keep the alpha channel lossless by default ([`cjxl` help](https://github.com/libjxl/libjxl/blob/v0.13.0/tools/cjxl_main.cc), [`cwebp` manual](https://github.com/webmproject/libwebp/blob/v1.6.0/man/cwebp.1)), and a test file's alpha came back unchanged from both.

### When lossless is smaller

| Kind | JXL lossless beats `-d 1` | WebP lossless beats `-q 90` |
| --- | --- | --- |
| Photo | 0 of 14 | 0 of 14 |
| Wallpaper | 1 of 11 | 1 of 11 |
| Art | 1 of 12 | 0 of 12 |
| Screenshot | 7 of 16 | 6 of 16 |
| Web page | 10 of 16 | 10 of 16 |

The share of pixels that differ from their left neighbour, sampled on every third row, separates the two groups:

| Share that differ | Images | JXL lossless smaller | WebP lossless smaller |
| --- | --- | --- | --- |
| Under 5% | 11 | 9 | 9 |
| 5 to 7% | 8 | 7 | 7 |
| 7 to 10% | 4 | 2 | 1 |
| 10 to 30% | 10 | 1 | 0 |
| Over 30% | 36 | 0 | 0 |

Choosing by a 7% threshold alone made the total about 1% larger than trying both. Counting distinct colours did far worse, at 7 to 11% larger. The threshold was picked on the same 69 images it was tested on, so treat it as a guide. A safe use is to skip the lossless attempt above 30% and try both below it.

### Effort

| Change | Photos, wallpapers, and art | Screenshots and web pages |
| --- | --- | --- |
| Lossy JXL, effort 7 to 4 | same size, 0.6 points lower, **a tenth of the CPU** | 8% larger, 1 point lower, a tenth of the CPU |
| Lossy JXL, effort 7 to 9 | 1% smaller, same score, 3.4 times the CPU | 7% smaller, 3.3 times the CPU |
| Lossless JXL, effort 7 to 5 | 5% larger, half the CPU | 16% larger, 0.7 times the CPU |
| Lossless JXL, effort 7 to 9 | 2% smaller, 4.6 times the CPU | 10% smaller, 3.6 times the CPU |
| Lossless WebP, `-z 6` to `-z 9` | not tested enough | 6% smaller, 10 times the CPU |
| WebP `-q 90` without `-sharp_yuv` | 7% smaller, 1.1 points lower, 0.8 times the CPU | 3% smaller, 2.7 points lower, 0.6 times the CPU |

Effort 7 is a good default. Effort 4 is the obvious fast mode for lossy JPEG XL. Average CPU per 2.4-megapixel photo was 1.0 s at distance 1, 0.11 s at effort 4, 1.7 s for lossless JPEG XL, 0.36 s for WebP at quality 90, and 0.84 s for lossless WebP. The [effort guide](https://github.com/libjxl/libjxl/blob/v0.13.0/doc/encode_effort.md) says higher effort in lossy mode buys consistency more than size, which matches.

## Re-encoding an already lossy image

Totals for the 39 real JPEGs. "After skips" counts a file that didn't shrink at its original size.

| Setting | Size | After skips | Grew | Score against the JPEG, median / p10 |
| --- | --- | --- | --- | --- |
| JXL transcode, `-j 1 -d 0 -e 7` | 78% | 78% | 0 | identical |
| JXL transcode, effort 9 | 76% | 76% | 0 | identical |
| JXL `-j 0 -d 0.5` | 78% | 77% | 8 | 92 / 89 |
| **JXL `-j 0 -d 1`** | 57% | 57% | 2 | 88 / 82 |
| JXL `-j 0 -d 1.5` | 43% | 43% | 0 | 84 / 72 |
| WebP `-q 85` | 59% | 59% | 1 | 79 / 73 |
| WebP `-q 90` | 76% | 72% | 7 | 83 / 79 |

Transcoding produced between 66% and 88% of the original on every file. It was smaller than distance 1 on 7 of the 39. Taking the smaller of the two gives 56%. Effort 9 saved another 1.5 points for 11 times the CPU.

`djxl` rebuilt all eight test JPEGs byte for byte, including one with trailing data and one with an appended gain map.

To measure the cost of a second lossy pass, 14 photos were saved as JPEG at three qualities, re-encoded, and scored against the image before the JPEG:

| JPEG quality | Its own score | After JXL `-d 1`: score, size | After WebP `-q 90`: score, size |
| --- | --- | --- | --- |
| 75 | 71 | 70.7, **110%** | 67, **131%** |
| 85 | 78 | 77, 85% | 72, 97% |
| 95 | 87 | 82, 42% | 78, 50% |

A second pass at distance 1 costs 0.4 to 4 points. It pays only where the JPEG was high quality. A JPEG at quality 75 grows, so transcoding is the right answer there. A JPEG's quantisation tables hint at its quality before any encoding, but trying both is simple and always right.

## Whole folders

The three choices, applied to whole files and counting skipped files at their original size. The files were copies, and each set was drawn at random.

| Set | Files | Original | Lossy JXL saves | WebP saves | Lossless JXL saves |
| --- | --- | --- | --- | --- | --- |
| Mixed JPEG, PNG, WebP, and HEIC | 240 | 1259 MB | 81% | 76% | 25% |
| Its JPEGs | 173 | 432 MB | 61% | 52% | 26% |
| One folder of photos (JPEG) | 80 | 26 MB | 66% | 65% | 25% |
| Screenshots (PNG) | 100 | 79 MB | 88% | 91% | 43% |

Skipped files in the mixed set: 11 for WebP, 1 for lossless JPEG XL, and none for lossy. The screenshots had been stored losslessly before, so their lossless saving may be flattering.

## What each encoder can read

| Input | `cjxl` | `cwebp` |
| --- | --- | --- |
| PNG | yes | yes |
| Animated PNG | yes, as animation | **first frame only, exit 0, no warning** |
| JPEG | yes | yes |
| CMYK or arithmetic-coded JPEG | error | error for CMYK; arithmetic-coded works |
| Truncated JPEG | error | error |
| GIF | yes, as animation, with some failures | error; use `gif2webp` |
| WebP | error | yes; error if animated |
| JPEG XL | yes | error |
| TIFF | error | yes; first page only, with a warning |
| HEIC, AVIF, BMP | error | error |

This matches the format lists in [`decode.cc`](https://github.com/libjxl/libjxl/blob/v0.13.0/lib/extras/dec/decode.cc) and [`image_dec.c`](https://github.com/webmproject/libwebp/blob/v1.6.0/imageio/image_dec.c). Every error above came with a non-zero exit code.

- HEIC, AVIF, and BMP must be decoded for both encoders. TIFF must be decoded for `cjxl`, WebP for `cjxl`, and CMYK JPEG for both. PNG is the natural go-between.
- WebP is limited to [16383 pixels a side](https://developers.google.com/speed/webp/faq). `cwebp` fails with `BAD_DIMENSION` above that, and `cjxl` encoded the same 17000-pixel image.
- `cjxl` needs `-j 0` to use a distance with a JPEG. `-d 1` alone is an error.

## What is lost

"Silent" means exit code 0 and nothing printed.

| Feature | Lossy JXL | Lossless JXL | WebP |
| --- | --- | --- | --- |
| Animation (GIF) | kept; **loop count silently becomes endless** | same | kept by `gif2webp`, loop count included |
| Animation (animated PNG) | kept, but endless | kept, but endless | **silently lost** |
| Bit depth over 8 | kept | exact | **silently cut to 8** |
| HDR signalling (PNG `cICP`, PQ or HLG) | kept | kept | **silently lost, so the image looks wrong** |
| Gain map in a JPEG | **silently lost** | still in the rebuilt JPEG, but no JPEG XL gain map is written | **silently lost, though its XMP label remains** |
| ICC profile | becomes an equivalent built-in description where one exists | exact | kept with `-metadata all`, otherwise **silently lost** |
| Colour given only as PNG `gAMA` and `cHRM` | kept | kept | gamma applied, **primaries silently lost** |
| EXIF | kept | kept | kept with `-metadata all`, otherwise **silently lost** |
| XMP from PNG | kept | kept | same as EXIF |
| XMP from JPEG | **silently lost with `-j 0`** | kept | same as EXIF |
| IPTC from JPEG | **silently lost** | only in the rebuilt JPEG | **silently lost** |
| PNG text chunks | **silently lost** | **silently lost** | **silently lost** |
| Rotation tag | stored in the image itself, so it always applies | same | **kept as EXIF only, and Chromium ignores it** |
| Colour under fully transparent pixels | may change | exact | may change, even in lossless, unless `-exact` |

- **XMP.** The JPEG reader in `cjxl` [saves only the ICC and EXIF segments](https://github.com/libjxl/libjxl/blob/v0.13.0/lib/extras/dec/jpg.cc#L238-L239). Extracting the XMP first and passing `-x xmp=<file>` put it back in a test.
- **Loop count.** Neither the [GIF](https://github.com/libjxl/libjxl/blob/v0.13.0/lib/extras/dec/gif.cc) nor the [animated PNG](https://github.com/libjxl/libjxl/blob/v0.13.0/lib/extras/dec/apng.cc) reader in `cjxl` sets one. A GIF set to play three times came out endless.
- **Rotation.** JPEG XL treats orientation as [part of the image](https://github.com/libjxl/libjxl/blob/v0.13.0/doc/format_overview.md), and tells readers to ignore the EXIF copy. WebP has no such field. In Chromium 161 a rotated JPEG, PNG, and AVIF each displayed at 600×800, and the same picture as WebP displayed sideways at 800×600. For WebP, rotate the pixels and reset the tag before encoding.
- **Bit depth and HDR.** WebP is [8 bits a channel](https://developers.google.com/speed/webp/faq), and lossy WebP also halves colour resolution. `cwebp` calls [`png_set_strip_16`](https://github.com/webmproject/libwebp/blob/v1.6.0/imageio/pngdec.c#L302) without a message.
- **TIFF.** `cwebp` keeps ICC and XMP and warns that it can't read EXIF. ImageMagick's TIFF to PNG conversion dropped EXIF without a warning.
- **HEIC and AVIF decoders lose things too.** On a PQ AVIF, `avifdec` and macOS `sips` kept the HDR signalling in the PNG, and ImageMagick and `heif-convert` dropped it. On a rotated AVIF, `avifdec`, `heif-convert`, and ImageMagick all rotated the pixels and reset the tag correctly. A HEIC file can hold several images, such as a light and dark wallpaper pair, and a PNG holds only one. None of the 11 personal HEIC files had more than one.

### Animated GIF

Eight personal GIFs, 17.6 MB in total, keeping the original where the result was larger:

| Setting | Total after skips |
| --- | --- |
| `gif2webp -m 6` (lossless) | 87% |
| `cjxl -d 0 -e 7` | 90% |
| Smaller of `gif2webp` lossless and `-mixed -q 80` | 52% |
| Smaller of `cjxl -d 0` and `-d 1` | 79% |

- WebP is the better target for GIF. Lossy JPEG XL made some animations much larger, up to 4.7 times.
- `cjxl` failed on one of the eight with `GIF with dispose-to-0 is not supported`, so a fallback is needed.
- A 262-frame, 2000-pixel GIF took about 8 minutes in `gif2webp -mixed -m 6`. Animation needs a time limit or a lower effort.
- The quality of the lossy animations was not scored. Video formats were not compared.

## Recommended defaults

| Image | Lossy JPEG XL | WebP |
| --- | --- | --- |
| Photo or wallpaper as JPEG | smaller of transcode and `-j 0 -d 1`, with XMP added back | `-q 90 -m 6 -sharp_yuv`, rotated first |
| Photo or wallpaper as PNG or HEIC | `-d 1` | `-q 90 -m 6 -sharp_yuv` |
| Screenshot or flat graphic | smaller of `-d 1` and `-d 0`; consider `-d 1 -m 1` too | smaller of `-q 90` and `-z 6` |
| 16-bit or HDR | `-d 1` | leave alone |
| JPEG with a gain map | transcode only, or leave alone | leave alone |
| Animated | GIF: leave alone, or `-d 0` if smaller. PNG: as other images | GIF: `gif2webp`. PNG: leave alone |

Always pass `-metadata all` to `cwebp`.

## Not established

- Whether people agree with the scores. A short blind comparison at distance 1 and quality 90 would settle it.
- How real gain maps from phones behave. The JPEG tested here was assembled by hand, and there was no HEIC with a gain map to test.
- How many applications show JPEG XL's rebuilt-JPEG gain map, or honour WebP's EXIF rotation, beyond the Chromium build tested.
- Whether the 7% flatness threshold holds on other collections.
