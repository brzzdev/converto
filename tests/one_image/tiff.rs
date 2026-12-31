use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::Command;

use converto::convert::Outcome;
use converto::exec::{Ending, Exec, Installed};
use converto::plan::{BmpReason, SkipReason, TiffReason};

use super::iptc::{
    CAPTION, DC, OTHER_CAPTION, PHOTOSHOP, RATING, expected, iptc_block, properties,
};
use super::{
    Decoded, MARKED, XMP, assert_skipped, converto_by_default, converto_to, exif, metadata,
    run_with, xmp,
};
use crate::files::{Folder, cut_short, text};
use crate::tools::{read, tool};

/// A picture, with how `ffmpeg` names its channels in a TIFF and in a PAM.
#[derive(Clone, Copy)]
pub struct Picture {
    in_pam: &'static str,
    in_tiff: &'static str,
    source: &'static str,
}

const GREY: Picture = Picture {
    in_pam: "gray",
    in_tiff: "gray",
    source: "color=s=320x240,format=gray,geq=lum='mod(X+Y,256)'",
};
const GREY_16: Picture = Picture {
    in_pam: "gray16be",
    in_tiff: "gray16le",
    source: "color=s=320x240,format=gray16le,geq=lum='X*200+Y'",
};
pub const RGB: Picture = Picture {
    in_pam: "rgb24",
    in_tiff: "rgb24",
    source: "color=s=320x240,format=gbrp,geq=r='mod(X,256)':g='Y':b='mod(X+Y,256)'",
};
const RGB_WITH_MARK: Picture = Picture {
    source: MARKED,
    ..RGB
};
pub const RGB_16: Picture = Picture {
    in_pam: "rgb48be",
    in_tiff: "rgb48le",
    source: "color=s=320x240,format=gbrp16le,geq=r='X*200':g='Y*257':b='X+Y'",
};
/// Its first column has colours that nobody can see.
const TRANSPARENT: Picture = Picture {
    in_pam: "rgba",
    in_tiff: "rgba",
    source: "color=s=320x240,format=rgba,geq=r='mod(X,256)':g='Y':b='mod(X+Y,256)':a='mod(X,256)'",
};

const BYTES: u16 = 1;
const TEXT: u16 = 2;
const SHORT: u16 = 3;
const LONG: u16 = 4;
const FRACTION: u16 = 5;
const ANYTHING: u16 = 7;
const DOUBLE: u16 = 12;

const COMPRESSION: u16 = 259;
const COLOURS: u16 = 262;
const DESCRIPTION: u16 = 270;
const MAKE: u16 = 271;
const MODEL: u16 = 272;
const ORIENTATION: u16 = 274;
const STRIP_LENGTHS: u16 = 279;
pub const HORIZONTAL_RESOLUTION: u16 = 282;
pub const VERTICAL_RESOLUTION: u16 = 283;
pub const RESOLUTION_UNIT: u16 = 296;
const SOFTWARE: u16 = 305;
const TILE_WIDTH: u16 = 322;
const SMALLER_PICTURES: u16 = 330;
const EXTRA_SAMPLES: u16 = 338;
const SAMPLE_FORMAT: u16 = 339;
const XMP_PACKET: u16 = 700;
const MAP_SCALE: u16 = 33550;
const IPTC: u16 = 33723;
const PHOTOSHOP_RESOURCES: u16 = 34377;
const EXIF: u16 = 34665;
const PROFILE: u16 = 34675;
const GPS: u16 = 34853;
const EXIF_VERSION: u16 = 36864;
const DATE_TAKEN: u16 = 36867;
const CAMERA_DATA: u16 = 37500;
const LAYERS: u16 = 37724;
const COLOUR_SPACE: u16 = 40961;
const DNG_VERSION: u16 = 50706;

const LATITUDE_REFERENCE: u16 = 1;
const LATITUDE: u16 = 2;

/// What a directory holds: the type and contents of each tag.
pub type Tags = BTreeMap<u16, (u16, Vec<u8>)>;

impl Folder {
    pub fn tiff(&self, picture: Picture, compression: &str, name: &str) -> PathBuf {
        let args = [
            "-frames:v",
            "1",
            "-c:v",
            "tiff",
            "-pix_fmt",
            picture.in_tiff,
            "-compression_algo",
            compression,
            "-f",
            "image2",
        ];
        self.generate(picture.source, &args, name)
    }
}

/// Makes a TIFF of the pixels of a PNG, with a profile and a camera's make, turned by a tag. A grey one
/// has XMP, and any other has a caption that only IPTC has.
pub fn write_like(folder: &Folder, png: &Path, profile: &[u8], name: &str) {
    const QUARTER_TURN: u16 = 6;

    let path = folder.path(name);
    let args = ["-i", png.to_str().unwrap(), "-compression_algo", "raw"];
    tool("ffmpeg", &[&args[..], &["-update", "1"]].concat(), &path);
    let mut contents = fs::read(&path).unwrap();
    let caption = iptc_block(&[([2, CAPTION], b"A kite")]);
    let mut changed = directory_at(&contents, number_at(&contents, 4));
    changed.retain(|tag, _| {
        ![
            HORIZONTAL_RESOLUTION,
            VERTICAL_RESOLUTION,
            RESOLUTION_UNIT,
            SOFTWARE,
        ]
        .contains(tag)
    });
    changed.extend(tags(&[
        (MAKE, TEXT, b"Abc\0"),
        (ORIENTATION, SHORT, &QUARTER_TURN.to_le_bytes()),
        if name.starts_with("grey") {
            (XMP_PACKET, BYTES, XMP)
        } else {
            (IPTC, ANYTHING, &caption)
        },
        (PROFILE, ANYTHING, profile),
    ]));
    contents[..4].copy_from_slice(b"MM\0*");
    append_first_directory(&mut contents, &changed, 0);
    fs::write(path, contents).unwrap();
}

const fn length_of(kind: u16) -> usize {
    match kind {
        SHORT => 2,
        LONG => 4,
        DOUBLE | FRACTION => 8,
        _ => 1,
    }
}

fn tags(changes: &[(u16, u16, &[u8])]) -> Tags {
    let changes = changes.iter();
    changes
        .map(|&(tag, kind, contents)| (tag, (kind, contents.to_vec())))
        .collect()
}

/// Whether a TIFF is big-endian.
fn is_big(tiff: &[u8]) -> bool {
    tiff.starts_with(b"MM")
}

/// Changes little-endian contents to a TIFF's own order, or the other way round.
fn in_order_of(tiff: &[u8], kind: u16, contents: &[u8]) -> Vec<u8> {
    let length = match kind {
        FRACTION => 4,
        kind => length_of(kind),
    };
    let mut contents = contents.to_vec();
    if is_big(tiff) {
        contents.chunks_mut(length).for_each(<[u8]>::reverse);
    }
    contents
}

pub fn number(contents: &[u8]) -> usize {
    u32::from_le_bytes(contents.try_into().unwrap()) as usize
}

pub fn number_at(tiff: &[u8], place: usize) -> usize {
    number(&in_order_of(tiff, LONG, &tiff[place..][..4]))
}

fn long(number: usize) -> [u8; 4] {
    u32::try_from(number).unwrap().to_le_bytes()
}

/// Reads one directory of a TIFF, or of EXIF data that's stored in the same way.
pub fn directory_at(tiff: &[u8], start: usize) -> Tags {
    let short_at = |place: usize| {
        let bytes = in_order_of(tiff, SHORT, &tiff[place..][..2]);
        u16::from_le_bytes(bytes.try_into().unwrap())
    };
    let entries = (0..usize::from(short_at(start))).map(|index| start + 2 + index * 12);
    entries
        .map(|entry| {
            let kind = short_at(entry + 2);
            let length = number_at(tiff, entry + 4) * length_of(kind);
            let place = if length > 4 {
                number_at(tiff, entry + 8)
            } else {
                entry + 8
            };
            let contents = in_order_of(tiff, kind, &tiff[place..][..length]);
            (short_at(entry), (kind, contents))
        })
        .collect()
}

/// Adds a directory to the end of a TIFF, and gives its place.
fn append_directory(tiff: &mut Vec<u8>, tags: &Tags, next: usize) -> usize {
    tiff.resize(tiff.len().next_multiple_of(2), 0);
    let start = tiff.len();
    let short = |tiff: &[u8], number: u16| in_order_of(tiff, SHORT, &number.to_le_bytes());
    let mut values = Vec::new();
    tiff.extend(short(tiff, tags.len().try_into().unwrap()));
    for (tag, (kind, contents)) in tags {
        let mut value = in_order_of(tiff, *kind, contents);
        if value.len() > 4 {
            let place = start + 2 + tags.len() * 12 + 4 + values.len();
            values.extend(value);
            values.resize(values.len().next_multiple_of(2), 0);
            value = in_order_of(tiff, LONG, &long(place));
        }
        value.resize(4, 0);
        tiff.extend(short(tiff, *tag));
        tiff.extend(short(tiff, *kind));
        tiff.extend(in_order_of(
            tiff,
            LONG,
            &long(contents.len() / length_of(*kind)),
        ));
        tiff.extend(value);
    }
    tiff.extend(in_order_of(tiff, LONG, &long(next)));
    tiff.extend(values);
    start
}

fn append_first_directory(tiff: &mut Vec<u8>, tags: &Tags, next: usize) {
    let start = append_directory(tiff, tags, next);
    let start = in_order_of(tiff, LONG, &long(start));
    tiff[4..8].copy_from_slice(&start);
}

/// Gives a TIFF a new first directory, with these changes to its tags.
fn change(tiff: &mut Vec<u8>, changes: Tags, next: usize) {
    let mut tags = directory_at(tiff, number_at(tiff, 4));
    tags.extend(changes);
    append_first_directory(tiff, &tags, next);
}

/// Changes a TIFF from little-endian, if its levels are single bytes.
fn make_big_endian(tiff: &mut Vec<u8>) {
    let tags = directory_at(tiff, number_at(tiff, 4));
    tiff[..4].copy_from_slice(b"MM\0*");
    append_first_directory(tiff, &tags, 0);
}

/// The pixels of a picture, in the same layout as `djxl` gives those of a result.
fn as_pam(folder: &Folder, picture: Picture) -> Vec<u8> {
    let args = [
        "-frames:v",
        "1",
        "-c:v",
        "pam",
        "-pix_fmt",
        picture.in_pam,
        "-f",
        "image2",
    ];
    let pam = folder.generate(picture.source, &args, "expected.pam");
    let pixels = pixels_of(&pam);
    fs::remove_file(pam).unwrap();
    pixels
}

pub fn pixels_of(pam: &Path) -> Vec<u8> {
    const END_OF_HEADER: &[u8] = b"ENDHDR\n";
    let bytes = fs::read(pam).unwrap();
    let mut start = bytes.windows(END_OF_HEADER.len());
    let start = start.position(|bytes| bytes == END_OF_HEADER).unwrap();
    bytes[start + END_OF_HEADER.len()..].to_vec()
}

#[test]
fn ordinary_tiffs_become_jpeg_xls_with_exactly_the_same_pixels_unless_told_otherwise() {
    let folder = Folder::new();

    for (name, picture, compression) in [
        ("grey", GREY, "packbits"),
        ("grey-16", GREY_16, "raw"),
        ("rgb", RGB, "raw"),
        ("rgb-16", RGB_16, "deflate"),
        ("transparent", TRANSPARENT, "lzw"),
    ] {
        let original = folder.tiff(picture, compression, &format!("{name}.tif"));
        let expected = as_pam(&folder, picture);

        let output = converto_by_default(&original);

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let result = folder.path(&format!("{name} (converted).jxl"));
        let decoded = folder.path("decoded.pam");
        tool("djxl", &["--quiet", result.to_str().unwrap()], &decoded);
        assert!(pixels_of(&decoded) == expected, "{name}");
        #[cfg(target_os = "macos")]
        {
            let result = result.to_str().unwrap();
            let opened = folder.path(&format!("{name}.png"));
            // It succeeds even if it can't open the file.
            crate::tools::report("sips", &["-s", "format", "png", result, "--out"], &opened);
            assert!(opened.exists(), "{name}");
        }
    }
}

/// How far apart the levels of two decoded pictures are, on average.
pub fn difference(one: &[u8], other: &[u8]) -> f64 {
    assert_eq!(one.len(), other.len());
    let pairs = one.iter().zip(other);
    let sum: u32 = pairs
        .map(|(one, other)| u32::from(one.abs_diff(*other)))
        .sum();
    f64::from(sum) / f64::from(u32::try_from(one.len()).unwrap())
}

#[test]
fn a_tiff_becomes_a_lossy_result_that_looks_the_same_if_a_format_for_it_is_chosen() {
    const MOST_DIFFERENCE: f64 = 2.0;
    /// Smooth, so that lossy encoding hardly changes it.
    const SMOOTH: &str = "gradients=s=320x240:c0=0x204080:c1=0xC0A060:seed=7";

    let folder = Folder::new();
    let [deep, grey, rgb] = [RGB_16, GREY, RGB].map(|picture| Picture {
        source: SMOOTH,
        ..picture
    });
    let in_rgb = |picture: &Path| {
        let ppm = folder.path("rgb.ppm");
        let args = ["-i", picture.to_str().unwrap(), "-pix_fmt", "rgb24"];
        tool("ffmpeg", &[&args[..], &["-update", "1"]].concat(), &ppm);
        let contents = fs::read(&ppm).unwrap();
        fs::remove_file(ppm).unwrap();
        Decoded::from_ppm(&contents)
    };
    for (name, picture) in [("grey", grey), ("rgb", rgb)] {
        let original = folder.tiff(picture, "raw", &format!("{name}.tif"));
        let expected = in_rgb(&original);
        for format in ["jxl", "webp"] {
            let output = converto_to(format, &original);

            assert_eq!(output.status.code(), Some(0), "{output:?}");
            let result = folder.path(&format!("{name} (converted).{format}"));
            let decoded = if format == "jxl" {
                let described = read(Command::new("jxlinfo").arg(&result));
                assert!(described.contains("lossy"), "{name}: {described}");
                // Some versions of `djxl` can't write a grey picture as a PPM.
                let png = folder.path("decoded.png");
                tool("djxl", &["--quiet", result.to_str().unwrap()], &png);
                in_rgb(&png)
            } else {
                Decoded::new(&result)
            };
            assert_eq!(decoded.size(), expected.size());
            let difference = difference(&decoded.pixels, &expected.pixels);
            assert!(
                difference < MOST_DIFFERENCE,
                "{name} to {format}: {difference}"
            );
            fs::remove_file(result).unwrap();
        }
    }

    let deep = folder.tiff(deep, "raw", "deep.tif");
    assert_skipped(&folder, "deep.tif", "webp", "more than the 8 bits");
    assert_eq!(converto_to("jxl", &deep).status.code(), Some(0));
    let result = folder.path("deep (converted).jxl");
    let described = read(Command::new("jxlinfo").arg(result));
    assert!(described.contains("lossy"), "{described}");
    assert!(described.contains("16-bit"), "{described}");
}

#[test]
fn a_tiff_becomes_a_webp_whatever_macos_makes_of_its_profile_in_a_jpeg_xl_unless_that_is_for_grey()
{
    let folder = Folder::new();
    let mut for_printer = folder.profile("RGB_D65_DCI_Rel_SRG");
    for_printer[12..16].copy_from_slice(b"prtr");
    let for_grey = folder.profile("Gra_D65_Rel_g0.5");
    for (name, picture, profile) in [
        ("grey.tif", GREY, &for_grey),
        ("printer.tif", RGB, &for_printer),
    ] {
        let mut contents = generated(&folder, picture, "raw");
        change(&mut contents, tags(&[(PROFILE, ANYTHING, profile)]), 0);
        fs::write(folder.path(name), contents).unwrap();
    }

    assert_skipped(&folder, "grey.tif", "webp", "its colours are described");
    let output = converto_to("webp", &folder.path("printer.tif"));

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let result = folder.path("printer (converted).webp");
    assert!(metadata(&result, "icc") == for_printer);
}

#[test]
fn a_tiff_keeps_its_profile_date_place_captions_rotation_and_resolution() {
    let folder = Folder::new();
    let original = folder.tiff(RGB_WITH_MARK, "deflate", "scan.tif");
    let little = fs::read(&original).unwrap();
    let mut big = little.clone();
    make_big_endian(&mut big);
    let profile = folder.profile("RGB_D65_DCI_Rel_SRG");
    let taken = tags(&[(DATE_TAKEN, TEXT, b"2004:03:02 10:11:12\0")]);
    let place = tags(&[
        (LATITUDE_REFERENCE, TEXT, b"N\0"),
        (
            LATITUDE,
            FRACTION,
            &[54, 1, 29, 1, 10, 1].map(u32::to_le_bytes).concat(),
        ),
    ]);
    let copied = tags(&[
        (DESCRIPTION, TEXT, b"A kite\0"),
        (MAKE, TEXT, b"Abc\0"),
        (MODEL, TEXT, b"Scanner 9000\0"),
        (HORIZONTAL_RESOLUTION, FRACTION, &[88, 2, 0, 0, 1, 0, 0, 0]),
        (VERTICAL_RESOLUTION, FRACTION, &[88, 2, 0, 0, 1, 0, 0, 0]),
        (RESOLUTION_UNIT, SHORT, &[2, 0]),
        (SOFTWARE, TEXT, b"Scan\0"),
    ]);
    // IPTC has no room for the end of the credit, or for part of a second.
    let credit = "NASA, ESA, and the Hubble Heritage Team";
    let moment = "2004-03-02T10:11:12.34+01:00";
    let created =
        format!("xmlns:p=\"{PHOTOSHOP}\" p:Credit=\"{credit}\" p:DateCreated=\"{moment}\"/>");
    let iptc = iptc_block(&[
        ([2, 55], b"20040302"),
        ([2, 60], b"101112+0100"),
        ([2, 110], &credit.as_bytes()[..32]),
        ([2, CAPTION], b"A kite"),
    ]);
    for mut bytes in [little, big] {
        let exif = append_directory(&mut bytes, &taken, 0);
        let gps = append_directory(&mut bytes, &place, 0);
        let mut changes = copied.clone();
        changes.extend(tags(&[
            (ORIENTATION, SHORT, &[6, 0]),
            (XMP_PACKET, BYTES, &xmp(&created)),
            (IPTC, ANYTHING, &iptc),
            (EXIF, LONG, &long(exif)),
            (PROFILE, ANYTHING, &profile),
            (GPS, LONG, &long(gps)),
        ]));
        change(&mut bytes, changes, 0);
        fs::write(&original, &bytes).unwrap();

        for (format, extension) in [("jxl", "jxl"), ("jxl-lossless", "jxl"), ("webp", "webp")] {
            let output = converto_to(format, &original);

            assert_eq!(output.status.code(), Some(0), "{output:?}");
            let result = folder.path(&format!("scan (converted).{extension}"));
            let decoded = Decoded::new(&result);
            assert_eq!(decoded.size(), (240, 320), "{format}");
            assert_eq!(decoded.red_corners(), ["top right"], "{format}");
            let exif = metadata(&result, "exif");
            assert_eq!(is_big(&exif), is_big(&bytes));
            let mut found = directory_at(&exif, number_at(&exif, 4));
            let mut directory = |tag| directory_at(&exif, number(&found.remove(&tag).unwrap().1));
            assert_eq!(directory(EXIF), taken);
            assert_eq!(directory(GPS), place);
            // The picture has been turned instead.
            let (_, orientation) = found.remove(&ORIENTATION).unwrap();
            assert_eq!(orientation, [1, 0]);
            assert_eq!(found, copied);
            let xmp = expected(&[
                (DC, "description", &["A kite"]),
                (PHOTOSHOP, "Credit", &[credit]),
                (PHOTOSHOP, "DateCreated", &[moment]),
            ]);
            assert_eq!(properties(&metadata(&result, "xmp")), xmp, "{format}");
            assert!(metadata(&result, "icc") == profile, "{format}");
            fs::remove_file(result).unwrap();
        }
    }
}

#[test]
fn a_grey_tiff_keeps_a_printers_profile() {
    let folder = Folder::new();
    let original = folder.tiff(GREY, "deflate", "scan.tif");
    let mut profile = folder.profile("Gra_D65_Rel_g0.5");
    profile[12..16].copy_from_slice(b"prtr");
    let mut contents = fs::read(&original).unwrap();
    change(&mut contents, tags(&[(PROFILE, ANYTHING, &profile)]), 0);
    fs::write(&original, contents).unwrap();

    let output = converto_to("jxl", &original);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let result = folder.path("scan (converted).jxl");
    assert!(metadata(&result, "icc") == profile);
}

fn generated(folder: &Folder, picture: Picture, compression: &str) -> Vec<u8> {
    let path = folder.tiff(picture, compression, "photo.tif");
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    bytes
}

pub fn assert_skipped_unchanged(folder: &Folder, name: &str, contents: &[u8], reason: &str) {
    let path = folder.path(name);
    fs::write(&path, contents).unwrap();
    assert_skipped(folder, name, "jxl", reason);
    assert!(fs::read(&path).unwrap() == contents, "{name}");
    assert_eq!(folder.names(), [name]);
    fs::remove_file(path).unwrap();
}

/// What makes macOS draw a picture without a profile as Adobe RGB.
const ADOBE_RGB: &str = "xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\" \
    xmlns:exifEX=\"http://cipa.jp/exif/1.0/\" exifEX:Gamma=\"563/256\">\
    <tiff:WhitePoint><rdf:Seq><rdf:li>313/1000</rdf:li><rdf:li>329/1000</rdf:li></rdf:Seq>\
    </tiff:WhitePoint><tiff:PrimaryChromaticities><rdf:Seq><rdf:li>64/100</rdf:li>\
    <rdf:li>33/100</rdf:li><rdf:li>21/100</rdf:li><rdf:li>71/100</rdf:li>\
    <rdf:li>15/100</rdf:li><rdf:li>6/100</rdf:li></rdf:Seq></tiff:PrimaryChromaticities>\
    </rdf:Description>";

#[test]
fn tiffs_that_may_not_decode_exactly_are_skipped_unchanged() {
    const EXTRA_CHANNELS: &str = "extra channels, or opacity";
    const SEVERAL: &str = "several pages or pictures";

    let folder = Folder::new();
    let [rgb, transparent] =
        [RGB, TRANSPARENT].map(|picture| generated(&folder, picture, "deflate"));

    for (name, original, changes, reason) in [
        (
            "cmyk.tif",
            &transparent,
            (COLOURS, SHORT, &[5, 0][..]),
            "CMYK or other colours",
        ),
        (
            "dng.tif",
            &rgb,
            (DNG_VERSION, BYTES, &[1, 4, 0, 0]),
            "raw photo",
        ),
        (
            "float.tif",
            &rgb,
            (SAMPLE_FORMAT, SHORT, &[3, 0, 3, 0, 3, 0]),
            "whole numbers",
        ),
        (
            "jpeg-inside.tif",
            &rgb,
            (COMPRESSION, SHORT, &[7, 0]),
            "a JPEG inside",
        ),
        (
            "layers.tif",
            &rgb,
            (LAYERS, ANYTHING, b"Adobe Photoshop Document Data Block\0"),
            "layers",
        ),
        (
            "premultiplied.tif",
            &transparent,
            (EXTRA_SAMPLES, SHORT, &[1, 0]),
            EXTRA_CHANNELS,
        ),
        (
            "smaller.tif",
            &rgb,
            (SMALLER_PICTURES, LONG, &[8, 0, 0, 0]),
            SEVERAL,
        ),
        (
            "tiles.tif",
            &rgb,
            (TILE_WIDTH, SHORT, &[64, 0]),
            "stored in tiles",
        ),
        (
            "unexplained.tif",
            &transparent,
            (EXTRA_SAMPLES, SHORT, &[0, 0]),
            EXTRA_CHANNELS,
        ),
    ] {
        let mut contents = original.clone();
        change(&mut contents, tags(&[changes]), 0);
        assert_skipped_unchanged(&folder, name, &contents, reason);
    }
}

#[test]
fn tiffs_whose_details_or_colours_cannot_all_be_kept_are_skipped_unchanged() {
    const COLOURS: &str = "its colours are described";
    const DETAILS: &str = "details that converto can't be sure of keeping";
    const PROFILES: &str = "macOS may not open";

    let folder = Folder::new();
    let [grey, rgb] = [GREY, RGB].map(|picture| generated(&folder, picture, "deflate"));
    let exif = exif(1);
    let length = u32::try_from(exif.len()).unwrap().to_be_bytes();
    // ImageMagick can leave a PSD's EXIF data only here.
    let resources = [&b"8BIM\x04\x22\0\0"[..], &length, &exif].concat();
    let utf_16: Vec<_> = text(&xmp(RATING))
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();

    let mut printers = folder.profile("RGB_D65_DCI_Rel_SRG");
    let mut with_table = printers.clone();
    printers[12..16].copy_from_slice(b"prtr");
    let place = with_table.windows(4).position(|name| name == b"cprt");
    with_table[place.unwrap()..][..4].copy_from_slice(b"gamt");
    let mut without_curve = folder.profile("Gra_D65_Rel_g0.5");
    let place = without_curve.windows(4).position(|name| name == b"kTRC");
    without_curve[place.unwrap()..][..4].copy_from_slice(b"A2B0");
    let mut described = rgb.clone();
    let version = tags(&[(EXIF_VERSION, ANYTHING, b"0232")]);
    let details = append_directory(&mut described, &version, 0);
    change(&mut described, tags(&[(EXIF, LONG, &long(details))]), 0);
    let mut labelled = rgb.clone();
    let label = tags(&[(COLOUR_SPACE, SHORT, &[2, 0])]);
    let label = append_directory(&mut labelled, &label, 0);

    for (name, original, changes, reason) in [
        (
            "adobe-rgb.tif",
            &rgb,
            (XMP_PACKET, BYTES, &xmp(ADOBE_RGB)[..]),
            COLOURS,
        ),
        (
            "camera.tif",
            &rgb,
            (CAMERA_DATA, ANYTHING, b"Abc\0\x01\x02"),
            DETAILS,
        ),
        (
            "grey-table.tif",
            &grey,
            (PROFILE, ANYTHING, &without_curve),
            PROFILES,
        ),
        (
            "labelled.tif",
            &labelled,
            (EXIF, LONG, &long(label)),
            COLOURS,
        ),
        ("map.tif", &rgb, (MAP_SCALE, DOUBLE, &[0; 24]), DETAILS),
        (
            "photoshop.tif",
            &described,
            (PHOTOSHOP_RESOURCES, ANYTHING, &resources),
            DETAILS,
        ),
        (
            "printer.tif",
            &rgb,
            (PROFILE, ANYTHING, &printers),
            PROFILES,
        ),
        (
            "table.tif",
            &rgb,
            (PROFILE, ANYTHING, &with_table),
            PROFILES,
        ),
        ("utf-16.tif", &rgb, (XMP_PACKET, BYTES, &utf_16), DETAILS),
    ] {
        let mut contents = original.clone();
        change(&mut contents, tags(&[changes]), 0);
        assert_skipped_unchanged(&folder, name, &contents, reason);
    }
}

#[test]
fn tiffs_whose_iptc_says_more_than_a_result_would_are_skipped_unchanged() {
    const DIFFERS: &str = "differ between IPTC and XMP";
    const LONGER_KEYWORD: &str = "xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\
        <dc:subject><rdf:Bag><rdf:li>University of California, Berkeley <!---->Library</rdf:li></rdf:Bag>\
        </dc:subject></rdf:Description>";
    const UNREADABLE: &str = "can't be read or copied safely";

    let folder = Folder::new();
    let rgb = generated(&folder, RGB, "deflate");
    for (name, fields, packet, reason) in [
        (
            "captions.tif",
            &[([2, CAPTION], &b"A kite"[..])][..],
            OTHER_CAPTION,
            DIFFERS,
        ),
        (
            "caption-and-its-writers.tif",
            &[
                ([2, CAPTION], b"A kite"),
                ([2, 122], b"Abc"),
                ([2, 122], b"Def"),
            ],
            OTHER_CAPTION,
            UNREADABLE,
        ),
        (
            "job-titles.tif",
            &[([2, 85], b"Staff"), ([2, 85], b"Freelance")],
            RATING,
            UNREADABLE,
        ),
        (
            "keywords.tif",
            &[([2, 25], b"University of California, Berkeley")],
            LONGER_KEYWORD,
            DIFFERS,
        ),
        (
            "part-of-keyword.tif",
            &[([2, 25], b"Library")],
            LONGER_KEYWORD,
            DIFFERS,
        ),
        ("time.tif", &[([2, 60], b"101112+0100")], RATING, UNREADABLE),
    ] {
        let mut contents = rgb.clone();
        let changes = tags(&[
            (IPTC, ANYTHING, &iptc_block(fields)),
            (XMP_PACKET, BYTES, &xmp(packet)),
        ]);
        change(&mut contents, changes, 0);
        assert_skipped_unchanged(&folder, name, &contents, reason);
    }
}

#[test]
fn a_tiff_with_another_picture_is_skipped_unchanged_even_if_it_lists_only_one() {
    let folder = Folder::new();
    let rgb = generated(&folder, RGB, "raw");

    let mut pages = rgb.clone();
    let page = directory_at(&pages, number_at(&pages, 4));
    let second = append_directory(&mut pages, &page, 0);
    change(&mut pages, Tags::new(), second);
    assert_skipped_unchanged(&folder, "pages.tif", &pages, "several pages or pictures");

    let mut stack = rgb;
    stack.extend(as_pam(&folder, RGB));
    let mut described = stack.clone();
    let description = [b'a'; 4000];
    change(
        &mut described,
        tags(&[(DESCRIPTION, TEXT, &description)]),
        0,
    );
    for contents in [stack, described] {
        let reason = "can't be sure of decoding exactly";
        assert_skipped_unchanged(&folder, "stack.tif", &contents, reason);
    }
}

#[test]
fn a_tiff_that_is_cut_short_is_never_replaced() {
    let folder = Folder::new();
    let original = folder.tiff(RGB, "deflate", "scan.tif");
    let whole = fs::read(&original).unwrap();
    cut_short(&original);
    assert_skipped(&folder, "scan.tif", "jxl", "damaged");

    let (_, length) = &directory_at(&whole, number_at(&whole, 4))[&STRIP_LENGTHS];
    let shorter = long(number(length) * 3 / 4);
    let mut without_end = whole;
    change(
        &mut without_end,
        tags(&[(STRIP_LENGTHS, LONG, &shorter)]),
        0,
    );
    fs::write(&original, without_end).unwrap();
    assert_skipped(&folder, "scan.tif", "jxl", "it may be damaged");
}

/// Runs the real tools, except that `ffmpeg` gives one level of this file that's wrong.
struct Misreading<'a>(&'a Path);

impl Exec for Misreading<'_> {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        let is_decoding = command
            .get_args()
            .any(|arg| arg == "bmp_pipe" || arg == "tiff_pipe");
        let mut files = command.get_args().map(|arg| Path::new(arg).file_name());
        if !is_decoding || !files.any(|name| name == self.0.file_name()) {
            return Installed::default().run(command, on_output);
        }
        let mut output = Vec::new();
        let ending = Installed::default().run(command, &mut |bytes| {
            output.extend(bytes);
            ControlFlow::Continue(())
        })?;
        *output.last_mut().unwrap() ^= 1;
        let _ = on_output(&output);
        Ok(ending)
    }
}

#[test]
fn a_bmp_or_tiff_whose_two_decoders_disagree_is_skipped() {
    let folder = Folder::new();
    let bmp = folder.bmp("scan.bmp");
    let tiff = folder.tiff(RGB, "deflate", "scan.tif");

    for (original, reason) in [
        (bmp, SkipReason::Bmp(BmpReason::Decodings)),
        (tiff, SkipReason::Tiff(TiffReason::Decodings)),
    ] {
        let outcome = run_with(&Misreading(&original), &original).unwrap();

        assert!(
            matches!(outcome, Outcome::Skipped(found) if found == reason),
            "{outcome:?}"
        );
    }
    assert_eq!(folder.names(), ["scan.bmp", "scan.tif"]);
}
