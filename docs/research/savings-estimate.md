# Estimating image savings before a run

Research for [ticket 19](https://github.com/brzzdev/converto/issues/19). Measured on 28 December 2026 with libjxl 0.13.0 and libwebp 1.6.0 on an M4 Max. The settings behind each choice are in [image-encoding.md](image-encoding.md).

## Short answer

Yes: a useful estimate for all three choices takes about 5 seconds, whatever the size of the folder.

A prototype with a 5-second limit was tried six times on each folder. The error is the difference from the real saving, in percentage points:

| Folder | Files measured | WebP, median / worst | Lossy JXL, median / worst | Lossless JXL, median / worst |
| --- | --- | --- | --- | --- |
| Mixed, 240 files | 13 to 21 | 3.1 / 10.4 | 2.3 / 12.3 | 1.6 / 3.3 |
| Mixed, 2400 files | 7 to 24 | 4.1 / 5.0 | 0.8 / 5.9 | 1.5 / 6.5 |
| Mixed, 24 files | 1 to 4 | 2.6 / 10.5 | 3.7 / 8.8 | 7.3 / 15.6 |
| Photos, 80 files | all | 1.0 / 1.0 | 0.5 / 0.5 | 0.0 / 0.0 |
| Screenshots, 100 files | all | 1.5 / 1.5 | 1.7 / 1.7 | 1.4 / 1.4 |

One of the six tries on the 24-file folder measured a single file and gave no estimate, so that row covers five.

The method that worked:

1. List the files and their sizes.
2. Draw files at random, with the chance of being drawn in proportion to size in bytes.
3. Encode each drawn file at low effort. For an image over 2 megapixels, encode four 512-pixel tiles instead and scale up by area. Transcode a JPEG whole for lossless JPEG XL.
4. Cap each result at the original's size, since a larger result is skipped.
5. Average the savings, and stop at the time limit.
6. If every file was measured, add up the results instead of averaging.

Show each saving as a rounded range, such as "saves about 75 to 85%".

## Folders used

Each file was encoded once in full for every choice, and those sizes are the truth that estimates are compared with.

| Set | Files | Size | WebP saves | Lossy JXL saves | Lossless JXL saves |
| --- | --- | --- | --- | --- | --- |
| Mixed: a random draw of JPEG, PNG, WebP, and HEIC | 240 | 1259 MB | 76.4% | 81.5% | 24.7% |
| Photos: one folder of JPEGs | 80 | 26 MB | 64.9% | 65.7% | 24.9% |
| Screenshots: PNG | 100 | 79 MB | 90.8% | 88.5% | 43.0% |

WebP is the smaller of quality 90 and lossless. Lossy JPEG XL is the smaller of distance 1 and lossless. All savings are after skips. Skips barely moved the total here: 11 mixed files were skipped for WebP, and ignoring that would change its saving by 0.1 points. They would matter more in a folder that is already well compressed.

The 2400-file folder is the mixed set listed ten times. The 24-file folder is a random subset of it. Animated images were left out.

## How to choose the sample

These figures come from 3000 simulated samples each, using the full encodes. Each cell is the median error / the error that 90% of samples stay under, in points.

**Mixed set:**

| How files are chosen | Files | WebP | Lossy JXL | Lossless JXL |
| --- | --- | --- | --- | --- |
| At random | 10 | 12.1 / 35.7 | 9.4 / 30.3 | 5.3 / 11.2 |
| At random | 30 | 6.3 / 19.2 | 4.9 / 17.0 | 4.0 / 7.3 |
| At random, split by format | 10 | 5.6 / 12.8 | 4.5 / 10.8 | 8.0 / 19.0 |
| At random, split by format | 30 | 4.0 / 9.3 | 2.8 / 6.7 | 4.7 / 11.6 |
| **In proportion to bytes** | 10 | 5.1 / 12.1 | 4.2 / 9.5 | 1.9 / 4.6 |
| **In proportion to bytes** | 30 | 1.7 / 4.3 | 1.4 / 3.5 | 0.7 / 1.7 |

**Screenshots:** ten files at random gave a 90% error of 16 points for WebP and 29 for lossy JPEG XL. Ten in proportion to bytes gave 3 and 5.

**Photos:** the method made no difference. Ten files gave 90% errors of 3.5 to 4.6 points for the lossy choices, and 0.5 for lossless.

Bytes matter because a few large files hold most of a mixed folder. The largest 10 of the 240 held 57% of the bytes. In the photo folder, the largest tenth held only 12%. A plain random sample misses the large files, and is then badly wrong.

The error depends on the number of files measured and hardly at all on the size of the folder. That is why 2400 files took no longer than 240.

A fixed percentage per format, with no encoding, isn't good enough for the lossy choices. JPEGs saved 61% with lossy JPEG XL in the mixed set and 66% in the photo folder, and the middle 80% of files in the mixed set ran from 21% to 76%. It would do for lossless JPEG XL on JPEGs, which saved 25 to 26% in both.

## Cheaper stand-ins

Size and CPU time against the full encode, as totals over the set:

| Stand-in | Set | Size | CPU |
| --- | --- | --- | --- |
| Lossy JXL, effort 4 for 7 | JPEG | 0.99 to 1.07 | 0.09 to 0.14 |
| | PNG screenshots | 1.08 | 0.16 |
| | PNG, mixed | 1.47 | 0.13 |
| Lossless JXL, effort 3 for 7 | JPEG | 1.00 | 1.0 |
| | PNG | 1.17 to 1.19 | 0.18 to 0.29 |
| WebP quality 90, `-m 2` for `-m 6 -sharp_yuv` | all | 0.93 to 1.03 | 0.10 to 0.26 |
| WebP lossless, `-z 1` for `-z 6` | PNG | 1.03 to 1.05 | 0.41 to 0.43 |
| Four 512 px tiles at full settings | JPEG, lossy choices | 0.96 to 1.01 | 0.05 to 0.09 |
| | PNG, all choices | 0.94 to 1.04 | 0.06 to 0.33 |
| One centre tile of 512 px | mixed | 0.89 to 1.74 | 0.03 to 0.13 |
| Centre quarter of the image | mixed | 1.09 to 1.33 | 0.21 to 0.30 |
| Half-size image, scaled up | screenshots | 1.15 to 1.50 | 0.28 to 0.30 |

- **Low effort is a good stand-in**, with a steady correction. Dividing PNG results by 1.18 for lossless JPEG XL and 1.05 for lossy, and by 1.04 for lossless WebP, was enough here.
- **Four spread-out tiles are the best stand-in for large images.** A centre crop reads high, because subjects sit in the middle. Shrinking reads high, because it packs detail into fewer pixels.
- For one file, four tiles are often 20 to 40% off. That averages out across files, so tiles suit a folder total and not a per-file figure.
- **Lossless transcoding of a JPEG has no crop**, but it is fast: 3 CPU seconds for all 80 photos.
- **Count the metadata.** An early prototype left out EXIF and colour profiles. It overstated WebP's saving on the photo folder by 6.7 points, because those outputs are small.

The table's corrections came from the same files they were tested on.

## Time

The prototype ran eight single-threaded encoders at once, as separate processes, at a load average of about 12.

| Folder | 3 s limit | 5 s limit | 10 s limit |
| --- | --- | --- | --- |
| Mixed, 240 files: files measured | 9 to 16 | 13 to 21 | 13 to 42 |
| Mixed, 240 files: worst error, any choice | 11 | 12 | 7 |
| Mixed, 2400 files: files measured | 7 to 13 | 7 to 24 | 17 to 73 |
| Mixed, 2400 files: worst error, any choice | 10 | 7 | 6 |
| Photos, 80 files | done in 1.3 s | same | same |
| Screenshots, 100 files: worst error, any choice | 3 | 2, done in 4.4 s | same |

- **Tens of files:** usually all measured, in a second or two for ordinary photos.
- **Hundreds and thousands:** the limit decides the time. Reading the size and first 4 KiB of 2520 cached files took 0.09 s, so listing is not the bottleneck on a local disk. A cold or network disk wasn't tested.
- **A few large files can hold everything up, and skew the result.** Two PNGs held 74% of the bytes in the 24-file folder, which took 8.8 s to finish. With every file measured, lossy and lossless JPEG XL were still 5 points off, because no averaging hides the stand-in's error on two files.

**Full effort on the tiles** was tried as a variant, keeping low effort for small files. It measured fewer files (10 to 16 of the mixed 240 in 5 seconds), and was no more accurate at that limit. At 3 seconds it was clearly worse. It did remove the low-effort error on lossy JPEG XL: the fully measured 24-file folder went from 5.5 points off to 0.2, and the average error on the mixed 240 at 10 seconds went from 2.6 points low to 0.3. So low effort suits a short limit, and full effort suits a longer one.

**Recommended limit: 5 seconds**, with the estimate shown as soon as it is ready. Going to 10 seconds mostly narrowed the range. CPU use was about 38 seconds, so a gentle mode should use fewer encoders and accept a wider range.

Simulated with the same method, 20 CPU seconds gave 90% errors on the mixed set of 14 points for WebP and 12 for lossy JPEG XL. 40 seconds gave 9 and 7, and 80 seconds gave 5 and 4.

## Showing the uncertainty

The spread of the sampled savings gives a range for free: the average, plus or minus twice the standard deviation divided by the square root of the number of draws. The prototype never went below ±3 points.

- In simulation, that range held the real saving 79 to 100% of the time once at least seven files had been measured.
- It is too narrow in two cases: with about five files (as low as 64% of the time on screenshots), and when one file dominates the folder. In the 24-file folder it missed on lossy and lossless JPEG XL even with every file measured.

Suggested rules:

- Show a range rounded to the nearest 5%, never narrower than ±5 points. Use "about".
- Show the saving as a size too, such as "1.2 GB to about 250 MB", and round that as well.
- Mark the estimate as rough if fewer than five files were measured, or if the range is wider than ±15 points.
- Show no figure if fewer than two files were measured, unless that was the whole folder.
- Don't call a winner between lossy JPEG XL and WebP when their ranges overlap. On the photo folder they were within a point of each other.
- Show the real saving in the summary, so an estimate that was off is visible.

## Not established

- How this does on other people's folders. All the files came from one collection, and corrections and results share it.
- The cost on a cold disk, a network folder, or a machine with fewer cores.
- A correction for low effort and tiles combined. The prototype reused the whole-file corrections, and its average error on the mixed folders ran from 6.4 points low to 3.3 points high.
- Animated images, which can take minutes each. The estimate should leave them out and say so.
- The prototype started a process for every encode. Built-in encoders may fit in more files.
