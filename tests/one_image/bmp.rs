use std::fs;

use super::tiff::{
    HORIZONTAL_RESOLUTION, RESOLUTION_UNIT, VERTICAL_RESOLUTION, assert_skipped_unchanged,
    difference, directory_at, number, number_at, pixels_of,
};
use super::{converto_by_default, converto_to, metadata};
use crate::files::Folder;
use crate::tools::tool;

/// Neither is a multiple of 8, so that every kind of row ends with some padding.
const WIDTH: u32 = 101;
const HEIGHT: u32 = 67;

const FILE_SIZE: usize = 2;
const HEIGHT_PLACE: usize = 22;
const PIXELS_LENGTH: usize = 34;
const RESOLUTION: usize = 38;
const COLOURS_USED: usize = 46;
/// Where the pixels start without a longer header, masks, or a palette.
const PIXELS_START: usize = 54;

/// How far the numbers that describe the colours are from there, in a longer header.
const AFTER_COLOUR_SPACE: usize = 20;

const SHORT_HEADER: u32 = 40;
const HEADER_WITH_COLOURS: u32 = 108;
const HEADER_WITH_PROFILE: u32 = 124;

const UNCOMPRESSED: u32 = 0;
const RUN_LENGTHS: u32 = 1;
const MASKS: u32 = 3;

const RED_LAST: [u32; 4] = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000];
const RED_FIRST: [u32; 4] = [0x0000_00FF, 0x0000_FF00, 0x00FF_0000, 0xFF00_0000];
const SRGB: [u8; 4] = *b"BGRs";
const PROFILE_INSIDE: [u8; 4] = *b"DEBM";

/// Red, green, blue, and opacity.
fn colour(column: u32, row: u32) -> [u8; 4] {
    [column * 2, row * 3, column + row, 40 + column].map(|level| u8::try_from(level).unwrap())
}

/// A colour as a BMP usually stores it, in one number.
fn packed([red, green, blue, last]: [u8; 4]) -> u32 {
    u32::from_le_bytes([blue, green, red, last])
}

fn with_last(column: u32, row: u32, last: u8) -> u32 {
    let [red, green, blue, _] = colour(column, row);
    packed([red, green, blue, last])
}

fn shade(index: u32) -> [u8; 4] {
    let index = u8::try_from(index).unwrap();
    [index.wrapping_mul(7), 255 - index, index / 2, 0]
}

fn palette(length: u32) -> Vec<u8> {
    let colours: Vec<_> = (0..length).map(|index| packed(shade(index))).collect();
    bytes_of(&colours)
}

fn bytes_of(numbers: &[u32]) -> Vec<u8> {
    numbers.iter().copied().flat_map(u32::to_le_bytes).collect()
}

fn put(bmp: &mut [u8], place: usize, contents: &[u8]) {
    bmp[place..place + contents.len()].copy_from_slice(contents);
}

/// Makes a BMP whose last row comes first. What follows the 40 bytes that every header has can be the
/// rest of a longer one, masks, or a palette.
fn bmp(
    [header_length, bits, compression]: [u32; 3],
    after_header: &[u8],
    pixel: impl Fn(u32, u32) -> u32,
) -> Vec<u8> {
    let mut pixels = Vec::new();
    for row in (0..HEIGHT).rev() {
        let values: Vec<_> = (0..WIDTH).map(|column| pixel(column, row)).collect();
        if bits >= 8 {
            let bytes = values.iter().flat_map(|value| {
                let bytes = value.to_le_bytes();
                bytes.into_iter().take(bits as usize / 8)
            });
            pixels.extend(bytes);
        } else {
            let in_byte = 8 / bits as usize;
            pixels.extend(values.chunks(in_byte).map(|values| {
                let values = (0..in_byte).map(|index| values.get(index).unwrap_or(&0));
                u8::try_from(values.fold(0, |byte, value| byte << bits | value)).unwrap()
            }));
        }
        pixels.resize(pixels.len().next_multiple_of(4), 0);
    }
    let start = u32::try_from(14 + 40 + after_header.len()).unwrap();
    let pixels_length = u32::try_from(pixels.len()).unwrap();
    let header = bytes_of(&[
        start + pixels_length,
        0,
        start,
        header_length,
        WIDTH,
        HEIGHT,
        1 | bits << 16,
        compression,
        pixels_length,
        0,
        0,
        0,
        0,
    ]);
    [b"BM", &header[..], after_header, &pixels].concat()
}

/// What a longer header adds, up to its end.
fn colour_details(header_length: u32, masks: [u32; 4], space: [u8; 4]) -> Vec<u8> {
    let mut details = [bytes_of(&masks), space.to_vec()].concat();
    details.resize(header_length as usize - 40, 0);
    details
}

fn ordinary() -> Vec<u8> {
    bmp([SHORT_HEADER, 24, UNCOMPRESSED], &[], |column, row| {
        packed(colour(column, row))
    })
}

fn pixels<const CHANNELS: usize>(colour: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let places = (0..HEIGHT).flat_map(|row| (0..WIDTH).map(move |column| (column, row)));
    places
        .flat_map(|(column, row)| colour(column, row).into_iter().take(CHANNELS))
        .collect()
}

#[test]
fn ordinary_bmps_become_jpeg_xls_with_exactly_the_same_pixels_unless_told_otherwise() {
    const COLOURS: u32 = 10;

    let folder = Folder::new();
    let rgb = pixels::<3>(colour);
    let mut first_row_first = bmp([SHORT_HEADER, 24, UNCOMPRESSED], &[], |column, row| {
        packed(colour(column, HEIGHT - 1 - row))
    });
    let upwards = -i32::try_from(HEIGHT).unwrap();
    put(&mut first_row_first, HEIGHT_PLACE, &upwards.to_le_bytes());

    let with_palette = |bits: u32, colours: u32| {
        let layout = [SHORT_HEADER, bits, UNCOMPRESSED];
        let index = move |column: u32, row: u32| (column + row * 3) % colours;
        let mut bmp = bmp(layout, &palette(colours), index);
        if colours < 1 << bits {
            put(&mut bmp, COLOURS_USED, &colours.to_le_bytes());
        }
        (bmp, pixels::<3>(|column, row| shade(index(column, row))))
    };
    let (two_colours, two_colour_pixels) = with_palette(1, 2);
    let (few_colours, few_colour_pixels) = with_palette(4, COLOURS);
    let (many_colours, many_colour_pixels) = with_palette(8, 36);
    let unused = |last| move |column, row| with_last(column, row, last);
    let transparent = colour_details(HEADER_WITH_COLOURS, RED_LAST, SRGB);

    for (name, contents, expected) in [
        ("24-bit", ordinary(), &rgb),
        ("downwards", first_row_first, &rgb),
        ("1-bit", two_colours, &two_colour_pixels),
        ("4-bit", few_colours, &few_colour_pixels),
        ("8-bit", many_colours, &many_colour_pixels),
        (
            "32-bit",
            bmp([SHORT_HEADER, 32, UNCOMPRESSED], &[], unused(0)),
            &rgb,
        ),
        (
            "32-bit-masks",
            bmp(
                [SHORT_HEADER, 32, MASKS],
                &bytes_of(&RED_LAST[..3]),
                unused(255),
            ),
            &rgb,
        ),
        (
            "transparent",
            bmp(
                [HEADER_WITH_COLOURS, 32, MASKS],
                &transparent,
                |column, row| packed(colour(column, row)),
            ),
            &pixels::<4>(colour),
        ),
    ] {
        let original = folder.path(&format!("{name}.bmp"));
        fs::write(&original, contents).unwrap();
        let output = converto_by_default(&original);

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let result = folder.path(&format!("{name} (converted).jxl"));
        let decoded = folder.path("decoded.pam");
        tool("djxl", &["--quiet", result.to_str().unwrap()], &decoded);
        assert!(pixels_of(&decoded) == *expected, "{name}");
    }
}

#[test]
fn a_bmp_becomes_a_lossy_result_that_looks_the_same_if_a_format_for_it_is_chosen() {
    const MOST_DIFFERENCE: f64 = 5.0;

    let folder = Folder::new();
    // Too irregular for a lossless result to be the smallest.
    let grainy = |column: u32, row: u32| {
        let place = column + row * WIDTH;
        let grain =
            u8::try_from(place.wrapping_mul(place).wrapping_mul(0x9E37_79B1) >> 28).unwrap();
        let [red, green, blue, opacity] = colour(column, row);
        [red + grain, green + grain, blue + grain, opacity]
    };
    let details = colour_details(HEADER_WITH_COLOURS, RED_LAST, SRGB);
    let layout = [HEADER_WITH_COLOURS, 32, MASKS];
    let contents = bmp(layout, &details, |column, row| packed(grainy(column, row)));
    let original = folder.path("logo.bmp");
    fs::write(&original, contents).unwrap();
    let expected = pixels::<4>(grainy);

    for format in ["jxl", "webp"] {
        let output = converto_to(format, &original);

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let result = folder.path(&format!("logo (converted).{format}"));
        let pam = folder.path("decoded.pam");
        let name = result.to_str().unwrap();
        if format == "jxl" {
            tool("djxl", &["--quiet", name], &pam);
        } else {
            tool("dwebp", &["-quiet", "-pam", name, "-o"], &pam);
        }
        let decoded = pixels_of(&pam);
        assert!(decoded != expected, "{format}");
        let difference = difference(&decoded, &expected);
        assert!(difference < MOST_DIFFERENCE, "{format}: {difference}");
        let opacity = |pixels: &[u8]| -> Vec<u8> {
            let pixels = pixels.as_chunks::<4>().0;
            pixels.iter().map(|pixel| pixel[3]).collect()
        };
        assert!(opacity(&decoded) == opacity(&expected), "{format}");
        fs::remove_file(result).unwrap();
    }
}

#[test]
fn a_bmp_keeps_its_resolution() {
    const PER_METRE: [u32; 2] = [11_811, 5906];
    const METRES_PER_INCH: f64 = 0.0254;
    const INCHES: [u8; 2] = [2, 0];

    let folder = Folder::new();
    let original = folder.path("scan.bmp");
    let mut contents = ordinary();
    put(&mut contents, RESOLUTION, &bytes_of(&PER_METRE));
    fs::write(&original, contents).unwrap();

    let output = converto_to("jxl", &original);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let exif = metadata(&folder.path("scan (converted).jxl"), "exif");
    let found = directory_at(&exif, number_at(&exif, 4));
    assert_eq!(found[&RESOLUTION_UNIT].1, INCHES);
    for (tag, per_metre) in [HORIZONTAL_RESOLUTION, VERTICAL_RESOLUTION]
        .into_iter()
        .zip(PER_METRE)
    {
        let (above, below) = found[&tag].1.split_at(4);
        let [above, below] = [above, below].map(|half| u32::try_from(number(half)).unwrap());
        let per_inch = f64::from(above) / f64::from(below);
        let expected = f64::from(per_metre) * METRES_PER_INCH;
        assert!((per_inch - expected).abs() < 1e-6, "{per_inch}");
    }
}

#[test]
fn bmps_that_may_not_decode_exactly_are_skipped_unchanged() {
    const COLOURS: &str = "its colours are described";
    const UNSURE: &str = "can't be sure of decoding exactly";

    let folder = Folder::new();
    let spare = |column, row| packed(colour(column, row));
    let run = |_, _| 0x0503;
    let layout = [SHORT_HEADER, 4, UNCOMPRESSED];
    let mut no_such_colour = bmp(layout, &palette(10), |column, _| column % 11);
    put(&mut no_such_colour, COLOURS_USED, &10_u32.to_le_bytes());
    let mut stack = ordinary();
    stack.extend_from_within(PIXELS_START..);
    let length = u32::try_from(stack.len()).unwrap().to_le_bytes();
    put(&mut stack, FILE_SIZE, &length);
    let mut calibrated = colour_details(HEADER_WITH_COLOURS, RED_LAST, [0; 4]);
    calibrated[AFTER_COLOUR_SPACE..].fill(1);
    let profile = colour_details(HEADER_WITH_PROFILE, RED_LAST, PROFILE_INSIDE);
    let opacity = colour_details(HEADER_WITH_COLOURS, RED_LAST, SRGB);
    let invisible = |column, row| with_last(column, row, 0);

    for (name, contents, reason) in [
        (
            "16-bit.bmp",
            bmp([SHORT_HEADER, 16, UNCOMPRESSED], &[], |column, row| {
                column << 5 | row
            }),
            "with 16 bits a pixel",
        ),
        (
            "calibrated.bmp",
            bmp([HEADER_WITH_COLOURS, 24, UNCOMPRESSED], &calibrated, spare),
            COLOURS,
        ),
        (
            "invisible.bmp",
            bmp([HEADER_WITH_COLOURS, 32, MASKS], &opacity, invisible),
            "may be opacity",
        ),
        ("no-such-colour.bmp", no_such_colour, UNSURE),
        (
            "opacity.bmp",
            bmp([SHORT_HEADER, 32, UNCOMPRESSED], &[], spare),
            "may be opacity",
        ),
        (
            "profile.bmp",
            bmp([HEADER_WITH_PROFILE, 24, UNCOMPRESSED], &profile, spare),
            COLOURS,
        ),
        (
            "red-first.bmp",
            bmp([SHORT_HEADER, 32, MASKS], &bytes_of(&RED_FIRST[..3]), spare),
            UNSURE,
        ),
        (
            "run-lengths.bmp",
            bmp([SHORT_HEADER, 8, RUN_LENGTHS], &palette(256), run),
            "run-length",
        ),
        ("stack.bmp", stack, UNSURE),
    ] {
        assert_skipped_unchanged(&folder, name, &contents, reason);
    }
}

#[test]
fn a_bmp_that_is_one_byte_short_is_never_replaced() {
    let folder = Folder::new();
    let mut without_end = ordinary();
    without_end.pop();
    let mut without_end_or_warning = without_end.clone();
    let length = u32::try_from(without_end.len()).unwrap().to_le_bytes();
    put(&mut without_end_or_warning, FILE_SIZE, &length);
    let mut without_note = ordinary();
    without_note.extend([0; 2]);
    let length = u32::try_from(without_note.len()).unwrap().to_le_bytes();
    put(&mut without_note, FILE_SIZE, &length);
    without_note.pop();

    let mut without_last_padding = ordinary();
    let pixels_length = u32::try_from(without_last_padding.len() - PIXELS_START).unwrap();
    let said = (pixels_length + 1).to_le_bytes();
    put(&mut without_last_padding, PIXELS_LENGTH, &said);

    for contents in [
        without_end,
        without_end_or_warning,
        without_last_padding,
        without_note,
    ] {
        assert_skipped_unchanged(&folder, "scan.bmp", &contents, "damaged");
    }
}
