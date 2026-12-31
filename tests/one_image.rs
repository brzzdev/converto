use std::fmt::Write as _;
use std::fs::{self, FileTimes, Permissions};
use std::io::{self, Read as _, Write as _};
use std::ops::{self, ControlFlow};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime};

use clap::Parser;
use converto::check::FailedCheck;
use converto::cli::Cli;
use converto::convert::{Failure, Outcome};
use converto::exec::{Ending, Exec, Installed, Interruption};
use converto::memory::Memory;
use converto::plan::SkipReason;
use converto::replace::SystemTrash;
use converto::run::{Event, RunError};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;

use crate::files::{DETAILED, FLAT, Folder, cut_short, text};
use crate::lettering::LETTERING;
use crate::missing::Without;
#[cfg(target_os = "macos")]
use crate::tools::output_of;
use crate::tools::{read, report, tool};

#[path = "one_image/bmp.rs"]
mod bmp;
#[path = "one_image/iptc.rs"]
pub mod iptc;
#[path = "one_image/tiff.rs"]
pub mod tiff;

const CHOICES: [&str; 6] = ["--only", "images", "--originals", "keep", "--mode", "fast"];

/// Five different pictures.
const CLIP: &str = "testsrc2=duration=1:rate=5:size=64x64";
/// A picture with a red corner at its top left.
const MARKED: &str = "mandelbrot=size=320x240:start_scale=0.3,drawbox=0:0:64:48:red:fill";

const XMP: &[u8] = b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF \
    xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"/></x:xmpmeta>";

/// Where an ICC profile says what it's for.
const CLASS: ops::Range<usize> = 12..16;

/// The type that the MPF standard gives to a thumbnail the size of a screen.
const LARGE_THUMBNAIL: u32 = 0x01_0002;

/// How a PNG says that its colours are HDR, using the PQ curve.
const PQ: &[u8] = &[9, 16, 0, 1];
/// The options that make `heif-enc` say the same.
const HEIC_PQ: [&str; 2] = ["--colour_primaries=9", "--transfer_characteristic=16"];

/// The coordinates of white, red, green, and blue in hundred-thousandths, as a PNG gives them.
const DISPLAY_P3: [u32; 8] = [31270, 32900, 68000, 32000, 26500, 69000, 15000, 6000];

impl Folder {
    /// Generates a picture with 16 bits a channel.
    fn deep_png(&self, picture: &str, name: &str) -> PathBuf {
        let args = ["-frames:v", "1", "-pix_fmt", "rgb48be"];
        self.generate(picture, &args, name)
    }

    /// Encodes pictures as a HEIC that's large enough for a result to be under half its size.
    fn heic(&self, options: &[&str], pictures: &[&Path], name: &str) -> PathBuf {
        let path = self.path(name);
        let pictures = pictures.iter().map(|picture| picture.to_str().unwrap());
        let args: Vec<_> = ["-q", "100"]
            .into_iter()
            .chain(options.iter().copied())
            .chain(pictures)
            .chain(["-o"])
            .collect();
        let progress = report("heif-enc", &args, &path);
        let mut lines = progress.split(['\n', '\r']);
        assert!(lines.all(|line| line.is_empty() || line.starts_with("encoding tile")));
        path
    }

    /// Makes an ICC profile for colours that are named as `cjxl` does.
    pub fn profile(&self, colours: &str) -> Vec<u8> {
        let grey = colours.starts_with("Gra");
        let format = if grey { "gray" } else { "rgb24" };
        let white = format!("color=white:s=64x64,format={format}");
        let white = self.generate(&white, &["-frames:v", "1", "-f", "image2"], "white.png");
        let encoded = self.path("white.jxl");
        let colours = format!("color_space={colours}");
        let args = ["--quiet", "-x", &colours, white.to_str().unwrap()];
        tool("cjxl", &args, &encoded);
        let profile = self.path("white.icc");
        let icc_out = format!("--icc_out={}", profile.display());
        let args = ["--quiet", &icc_out, encoded.to_str().unwrap()];
        tool("djxl", &args, &white);
        let contents = fs::read(&profile).unwrap();
        for file in [white, encoded, profile] {
            fs::remove_file(file).unwrap();
        }
        contents
    }

    fn names(&self) -> Vec<String> {
        names_in(self.0.path())
    }
}

fn converto(target: &Path) -> Output {
    converto_to("jxl", target)
}

fn converto_to(format: &str, target: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_converto"))
        .arg(target)
        .args(CHOICES)
        .args(["--images", format, "--tiffs-and-bmps", format])
        .output()
        .unwrap()
}

/// Converts a TIFF or BMP without choosing a format for it. The one for other images makes no
/// difference.
fn converto_by_default(original: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_converto"))
        .arg(original)
        .args(CHOICES)
        .args(["--images", "webp"])
        .output()
        .unwrap()
}

/// The pixels of a result, turned only as far as its own format says without the help of EXIF.
struct Decoded {
    height: usize,
    pixels: Vec<u8>,
    width: usize,
}

impl Decoded {
    fn new(result: &Path) -> Self {
        let decoded = result.with_extension("ppm");
        let name = result.to_str().unwrap();
        if result.extension().unwrap() == "webp" {
            tool("dwebp", &["-quiet", name, "-ppm", "-o"], &decoded);
        } else {
            tool("djxl", &["--quiet", name], &decoded);
        }
        let bytes = fs::read(&decoded).unwrap();
        fs::remove_file(decoded).unwrap();
        Self::from_ppm(&bytes)
    }

    fn by_ffmpeg(picture: &Path) -> Self {
        let ppm = picture.with_extension("ppm");
        let args = ["-i", picture.to_str().unwrap(), "-pix_fmt", "rgb24"];
        tool("ffmpeg", &[&args[..], &["-update", "1"]].concat(), &ppm);
        let contents = fs::read(&ppm).unwrap();
        fs::remove_file(ppm).unwrap();
        Self::from_ppm(&contents)
    }

    fn from_ppm(bytes: &[u8]) -> Self {
        let mut lines = bytes.splitn(4, |&byte| byte == b'\n');
        assert_eq!(lines.next(), Some(&b"P6"[..]));
        let (width, height) = text(lines.next().unwrap()).split_once(' ').unwrap();
        assert_eq!(lines.next(), Some(&b"255"[..]));
        Self {
            height: height.parse().unwrap(),
            pixels: lines.next().unwrap().to_vec(),
            width: width.parse().unwrap(),
        }
    }

    fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn red_corners(&self) -> Vec<&'static str> {
        let (right, bottom) = (self.width - 1, self.height - 1);
        [
            ("top left", 0, 0),
            ("top right", right, 0),
            ("bottom left", 0, bottom),
            ("bottom right", right, bottom),
        ]
        .into_iter()
        .filter(|&(_, column, row)| {
            let pixel = &self.pixels[(row * self.width + column) * 3..][..3];
            pixel[0] > 200 && pixel[1] < 60 && pixel[2] < 60
        })
        .map(|(corner, ..)| corner)
        .collect()
    }
}

/// EXIF data with a camera's make and a rotation tag.
pub fn exif(orientation: u8) -> Vec<u8> {
    let mut tiff = b"MM\0*\0\0\0\x08\0\x02\
        \x01\x0F\0\x02\0\0\0\x04Abc\0\
        \x01\x12\0\x03\0\0\0\x01\0?\0\0\
        \0\0\0\0"
        .to_vec();
    let value = tiff.iter().position(|&byte| byte == b'?').unwrap();
    tiff[value] = orientation;
    tiff
}

/// Reads EXIF data, XMP, or a colour profile, by the name that `webpmux` gives it.
fn metadata(result: &Path, kind: &str) -> Vec<u8> {
    let folder = tempfile::tempdir().unwrap();
    let png = folder.path().join("metadata.png");
    let webp = folder.path().join("metadata.webp");
    let extracted = folder.path().join("metadata");
    if result.extension().unwrap() == "webp" {
        fs::copy(result, &webp).unwrap();
    } else {
        // A JPEG XL's rotation tag means nothing until `djxl` applies it, so read what comes out.
        tool("djxl", &["--quiet", result.to_str().unwrap()], &png);
        let args = ["-quiet", "-metadata", "all", png.to_str().unwrap(), "-o"];
        tool("cwebp", &args, &webp);
    }
    tool(
        "webpmux",
        &["-get", kind, webp.to_str().unwrap(), "-o"],
        &extracted,
    );
    let contents = fs::read(extracted).unwrap();
    contents
        .strip_prefix(b"Exif\0\0")
        .unwrap_or(&contents)
        .to_vec()
}

/// Reads the EXIF data or XMP of a JPEG XL when it's too long for `cwebp`, from the lines of hexadecimal
/// digits that `djxl` writes in a PNG.
fn long_metadata(jxl: &Path, kind: &str) -> Vec<u8> {
    let keyword = format!("Raw profile type {kind}\0\0").into_bytes();
    let png = jxl.with_extension("png");
    tool("djxl", &["--quiet", jxl.to_str().unwrap()], &png);
    let bytes = fs::read(&png).unwrap();
    fs::remove_file(png).unwrap();
    let mut chunk = bytes.windows(keyword.len());
    let start = chunk.position(|bytes| bytes == keyword).unwrap() + keyword.len();
    let mut profile = String::new();
    let mut decoder = ZlibDecoder::new(&bytes[start..]);
    decoder.read_to_string(&mut profile).unwrap();
    let digits = profile.splitn(4, '\n').last().unwrap().replace('\n', "");
    let (digits, _) = digits.as_bytes().as_chunks::<2>();
    let bytes = digits
        .iter()
        .map(|digits| u8::from_str_radix(text(digits), 16));
    bytes.collect::<Result<_, _>>().unwrap()
}

pub fn jpeg_segment(marker: u8, contents: &[&[u8]]) -> Vec<u8> {
    let contents = contents.concat();
    let length = u16::try_from(contents.len() + 2).unwrap();
    [&[0xFF, marker], &length.to_be_bytes()[..], &contents].concat()
}

/// Puts boxes in a JPEG XL container, each with its kind and contents.
fn jxl_container(boxes: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut container = b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl ".to_vec();
    for (kind, contents) in boxes {
        let length = u32::try_from(contents.len() + 8).unwrap();
        container.extend([&length.to_be_bytes(), &kind[..], contents].concat());
    }
    container
}

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn png_checksum(checked: &[u8]) -> [u8; 4] {
    let checksum = checked.iter().fold(u32::MAX, |checksum, &byte| {
        (0..8).fold(checksum ^ u32::from(byte), |checksum, _| {
            (checksum >> 1) ^ (0xEDB8_8320 * (checksum & 1))
        })
    });
    (!checksum).to_be_bytes()
}

fn png_chunk(kind: &[u8], contents: &[u8]) -> Vec<u8> {
    let checked = [kind, contents].concat();
    let length = u32::try_from(contents.len()).unwrap();
    [&length.to_be_bytes()[..], &checked, &png_checksum(&checked)].concat()
}

/// Inserts a chunk just after a PNG's header.
pub fn insert_png_chunk(png: &Path, kind: &[u8], contents: &[u8]) {
    const END_OF_HEADER: usize = 33;
    let chunk = png_chunk(kind, contents);
    let mut bytes = fs::read(png).unwrap();
    bytes.splice(END_OF_HEADER..END_OF_HEADER, chunk);
    fs::write(png, bytes).unwrap();
}

/// Adds XMP after the pixels, where macOS doesn't let it change how a rotation in EXIF data counts.
fn append_xmp(png: &Path, xmp: &[u8]) {
    let itxt = [b"XML:com.adobe.xmp\0\0\0\0\0", xmp].concat();
    let mut bytes = fs::read(png).unwrap();
    let end = bytes.len() - png_chunk(b"IEND", &[]).len();
    bytes.splice(end..end, png_chunk(b"iTXt", &itxt));
    fs::write(png, bytes).unwrap();
}

fn points(points: [u32; 8]) -> Vec<u8> {
    points.map(u32::to_be_bytes).concat()
}

fn xmp(properties: &str) -> Vec<u8> {
    let xmp = str::from_utf8(XMP).unwrap().replace(
        "/></x:xmpmeta>",
        &format!("><rdf:Description {properties}</rdf:RDF></x:xmpmeta>"),
    );
    xmp.into_bytes()
}

fn xmp_segment(properties: &str) -> Vec<u8> {
    jpeg_segment(0xE1, &[b"http://ns.adobe.com/xap/1.0/\0", &xmp(properties)])
}

/// Adds a second picture to the end of a JPEG, listed in its index with one of the types that the
/// MPF standard defines.
fn add_listed_picture(jpeg: &Path, picture: &[u8], kind: u32) {
    const LENGTH_OF_INDEX: usize = 78;
    const START_OF_INDEX: usize = 10;

    let entry = |kind: u32, length: usize, offset: usize| {
        let [length, offset] = [length, offset].map(|number| u32::try_from(number).unwrap());
        [kind, length, offset, 0].map(u32::to_be_bytes).concat()
    };
    let length = fs::read(jpeg).unwrap().len() + LENGTH_OF_INDEX;
    let index = jpeg_segment(
        0xE2,
        &[
            b"MPF\0MM\0*\0\0\0\x08\0\x02",
            b"\xB0\x01\0\x04\0\0\0\x01\0\0\0\x02",
            b"\xB0\x02\0\x07\0\0\0\x20\0\0\0\x26",
            b"\0\0\0\0",
            &entry(0x2003_0000, length, 0),
            &entry(kind, picture.len(), length - START_OF_INDEX),
        ],
    );
    assert_eq!(index.len(), LENGTH_OF_INDEX);
    insert_after_start(jpeg, &index);
    append(jpeg, picture);
}

fn assert_skipped(folder: &Folder, name: &str, format: &str, reason: &str) {
    let output = converto_to(format, &folder.path(name));
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let summary = text(&output.stdout);
    assert!(summary.contains("skipped"), "{name} to {format}: {summary}");
    assert!(summary.contains(reason), "{name} to {format}: {summary}");
}

fn replace(path: &Path, old: &[u8], new: &[u8]) {
    let mut bytes = fs::read(path).unwrap();
    let start = bytes
        .windows(old.len())
        .position(|bytes| bytes == old)
        .unwrap();
    bytes.splice(start..start + old.len(), new.iter().copied());
    fs::write(path, bytes).unwrap();
}

/// Holds an ICC profile as a JPEG does.
pub fn profile_segment(profile: &[u8]) -> Vec<u8> {
    jpeg_segment(0xE2, &[b"ICC_PROFILE\0\x01\x01", profile])
}

/// Holds an ICC profile as a PNG does.
pub fn png_profile(profile: &[u8]) -> Vec<u8> {
    [b"profile\0\0", &zlib(profile)[..]].concat()
}

fn zlib(contents: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(contents).unwrap();
    encoder.finish().unwrap()
}

/// EXIF data as `ImageMagick` wrote it in a PNG before there was a chunk for it.
fn exif_as_text(tiff: &[u8]) -> Vec<u8> {
    as_text(&[b"Exif\0\0", tiff].concat())
}

fn as_text(contents: &[u8]) -> Vec<u8> {
    const DIGITS_PER_LINE: usize = 72;
    let mut text = format!("\nexif\n{:8}", contents.len());
    for (index, byte) in contents.iter().enumerate() {
        if index * 2 % DIGITS_PER_LINE == 0 {
            text.push('\n');
        }
        write!(text, "{byte:02x}").unwrap();
    }
    text.push('\n');
    text.into_bytes()
}

fn exif_text_chunk(text: &[u8]) -> (&'static [u8], Vec<u8>) {
    (b"tEXt", [b"Raw profile type exif\0", text].concat())
}

fn exif_compressed_text_chunk(text: &[u8]) -> (&'static [u8], Vec<u8>) {
    let contents = [b"Raw profile type exif\0\0", &zlib(text)[..]].concat();
    (b"zTXt", contents)
}

fn append(path: &Path, contents: &[u8]) {
    let mut bytes = fs::read(path).unwrap();
    bytes.extend(contents);
    fs::write(path, bytes).unwrap();
}

fn append_box(jxl: &Path, kind: [u8; 4], contents: &[u8]) {
    let length = u32::try_from(8 + contents.len()).unwrap().to_be_bytes();
    append(jxl, &[&length, &kind, contents].concat());
}

fn insert_after_start(jpeg: &Path, segment: &[u8]) {
    insert_at(2, jpeg, segment);
}

fn insert_at(position: usize, jpeg: &Path, segment: &[u8]) {
    let mut bytes = fs::read(jpeg).unwrap();
    bytes.splice(position..position, segment.iter().copied());
    fs::write(jpeg, bytes).unwrap();
}

#[test]
fn an_image_becomes_the_smaller_of_lossy_and_lossless_beside_an_untouched_original() {
    let folder = Folder::new();
    let originals = [
        (folder.png(DETAILED, "detailed.png"), "-j 0"),
        (folder.png(FLAT, "flat.png"), "-j 0"),
        (folder.jpeg("2", "photo.jpg"), "-j 1"),
    ];

    for (original, lossless_flag) in originals {
        let before = fs::read(&original).unwrap();
        let output = converto(&original);
        assert_eq!(output.status.code(), Some(0), "{output:?}");

        let stem = original.file_stem().unwrap().to_str().unwrap();
        let result = folder.path(&format!("{stem} (converted).jxl"));
        assert_eq!(Decoded::new(&result).size(), (320, 240));
        assert_eq!(fs::read(&original).unwrap(), before);
        assert!(text(&output.stdout).contains(&format!("{stem} (converted).jxl")));
        let notices = text(&output.stderr);
        assert!(notices.starts_with("Found 1 image ("), "{notices}");
        assert_eq!(notices.lines().count(), 1, "{notices}");

        let encoded_size = |settings: &str| {
            let encoded = folder.path("expected.jxl");
            let args: Vec<_> = settings
                .split(' ')
                .chain(["--quiet", original.to_str().unwrap()])
                .collect();
            tool("cjxl", &args, &encoded);
            fs::metadata(encoded).unwrap().len()
        };
        let lossy = encoded_size("-j 0 -q 90 -e 4");
        let lossless = encoded_size(&format!("{lossless_flag} -d 0 -e 7"));
        assert_eq!(fs::metadata(result).unwrap().len(), lossy.min(lossless));
    }
    assert!(!folder.path(".converto").exists());
}

#[test]
fn a_jpeg_that_cannot_be_encoded_as_lossy_or_may_be_damaged_is_repacked_exactly() {
    let folder = Folder::new();
    let refused = folder.jpeg("16", "refused.jpg");
    // `cjxl` 0.13 refuses this start. 0.11 accepts it, but at this quality the repack is smaller.
    insert_after_start(&refused, b"\xFF\xFE\x00\x05abc");
    let odd = format!("{DETAILED},crop=319:240,format=gray");
    let odd = folder.generate(&odd, &["-frames:v", "1"], "odd.png");
    let [encoded, refused_grey] = ["odd.jxl", "refused-grey.jpg"].map(|name| folder.path(name));
    tool("cjxl", &["--quiet", odd.to_str().unwrap()], &encoded);
    let args = ["--quiet", "-q", "70", encoded.to_str().unwrap()];
    tool("djxl", &args, &refused_grey);
    insert_after_start(&refused_grey, b"\xFF\xFE\x00\x05abc");
    let left_over = folder.jpeg("2", "left-over.jpg");
    let end = fs::read(&left_over).unwrap().len() - 2;
    insert_at(end, &left_over, &[0; 500]);

    for original in [refused, refused_grey, left_over] {
        assert_eq!(converto(&original).status.code(), Some(0));

        let name = original.file_stem().unwrap().to_str().unwrap();
        let restored = folder.path("restored.jpg");
        let result = folder.path(&format!("{name} (converted).jxl"));
        tool("djxl", &["--quiet", result.to_str().unwrap()], &restored);
        assert_eq!(
            fs::read(restored).unwrap(),
            fs::read(&original).unwrap(),
            "{name}"
        );
    }

    let repack = folder.path("left-over (converted).jxl");
    for format in ["jxl", "webp"] {
        let outcome = run_to(format, &Installed::default(), &repack).unwrap();
        assert!(
            matches!(outcome, Outcome::Skipped(SkipReason::DamagedJpeg)),
            "{format}: {outcome:?}"
        );
    }
}

#[test]
fn an_exact_repack_fails_if_its_jpeg_cannot_be_restored() {
    let folder = Folder::new();
    let original = folder.jpeg("2", "photo.jpg");
    let spoil_restoration = |repack: &Path| {
        let mut contents = fs::read(repack).unwrap();
        let kind = contents.windows(4).position(|kind| kind == b"jbrd");
        let start = kind.unwrap() - 4;
        let length = u32::from_be_bytes(*contents[start..].first_chunk().unwrap());
        contents[start + length as usize - 1] ^= 0xFF;
        fs::write(repack, contents).unwrap();
    };

    let exec = DamagedAfterEncoding(spoil_restoration);
    let outcome = run_to("jxl-lossless", &exec, &original).unwrap();

    assert!(
        matches!(
            outcome,
            Outcome::Failed(Failure::Check(FailedCheck::Restoration))
        ),
        "{outcome:?}"
    );
    assert_eq!(folder.names(), ["photo.jpg"]);
}

#[test]
fn a_webp_is_the_smaller_of_lossy_and_lossless() {
    let folder = Folder::new();
    for original in [
        folder.png(DETAILED, "detailed.png"),
        folder.png(FLAT, "flat.png"),
    ] {
        let output = converto_to("webp", &original);
        assert_eq!(output.status.code(), Some(0), "{output:?}");

        let encoded_size = |settings: &str| {
            let encoded = folder.path("expected.webp");
            let args: Vec<_> = settings
                .split(' ')
                .chain(["-quiet", original.to_str().unwrap(), "-o"])
                .collect();
            tool("cwebp", &args, &encoded);
            fs::metadata(encoded).unwrap().len()
        };
        let lossy = encoded_size("-q 90 -m 6 -sharp_yuv");
        let lossless = encoded_size("-z 6");
        let stem = original.file_stem().unwrap().to_str().unwrap();
        let result = folder.path(&format!("{stem} (converted).webp"));
        assert_eq!(fs::metadata(result).unwrap().len(), lossy.min(lossless));
    }
}

#[test]
fn lossless_jpeg_xl_keeps_every_pixel_and_a_whole_jpeg() {
    let folder = Folder::new();
    let png = folder.png(DETAILED, "from-png.png");
    insert_png_chunk(&png, b"sBIT", &[5, 6, 5]);
    let png_name = png.to_str().unwrap();
    let pixels = folder.path("pixels.webp");
    tool("cwebp", &["-quiet", "-z", "0", png_name, "-o"], &pixels);
    let pixels = Decoded::new(&pixels).pixels;
    let webp = folder.path("from-webp.webp");
    tool("cwebp", &["-quiet", "-z", "0", png_name, "-o"], &webp);
    let jpeg = folder.jpeg("2", "from-jpeg.jpg");

    for original in [&png, &webp, &jpeg] {
        let output = converto_to("jxl-lossless", original);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }

    for result in ["from-png (converted).jxl", "from-webp (converted).jxl"] {
        assert!(Decoded::new(&folder.path(result)).pixels == pixels);
    }
    let restored = folder.path("restored.jpg");
    let result = folder.path("from-jpeg (converted).jxl");
    tool("djxl", &["--quiet", result.to_str().unwrap()], &restored);
    assert_eq!(fs::read(restored).unwrap(), fs::read(jpeg).unwrap());
}

/// Reads how many frames an animated WebP has, and how many times it plays.
fn frames_and_plays(webp: &Path) -> (String, String) {
    let described = read(Command::new("webpmux").arg("-info").arg(webp));
    let value = |name: &str| {
        described
            .split_once(name)
            .unwrap_or_else(|| panic!("no {name} in {described}"))
            .1
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned()
    };
    (value("Number of frames: "), value("Loop Count : "))
}

#[test]
fn an_animated_gif_becomes_an_animated_webp_whichever_format_is_chosen() {
    /// Five pictures, each shown by two frames in a row.
    const PAUSING: &str = "testsrc2=duration=1:rate=5:size=64x64,fps=10";

    let folder = Folder::new();
    for (name, clip, loops, plays) in [
        ("endless", CLIP, "0", "0"),
        ("once", CLIP, "-1", "1"),
        ("repeated", PAUSING, "3", "4"),
    ] {
        let args = ["-loop", loops, "-gifflags", "-transdiff"];
        let original = folder.generate(clip, &args, &format!("{name}.gif"));
        let encoded_size = |settings: &[&str]| {
            let encoded = folder.path("expected.webp");
            let original = original.to_str().unwrap();
            tool(
                "gif2webp",
                &[settings, &["-quiet", original, "-o"]].concat(),
                &encoded,
            );
            fs::metadata(encoded).unwrap().len()
        };
        let lossless = encoded_size(&[]);
        let smallest = lossless.min(encoded_size(&["-mixed", "-q", "90", "-m", "4"]));

        for (format, size) in [
            ("jxl", smallest),
            ("jxl-lossless", lossless),
            ("webp", smallest),
        ] {
            let route = format!("{name} to {format}");
            let output = converto_to(format, &original);
            assert_eq!(output.status.code(), Some(0), "{route}: {output:?}");
            let result = folder.path(&format!("{name} (converted).webp"));
            assert!(result.exists(), "{route}: {output:?}");
            assert_eq!(
                frames_and_plays(&result),
                ("5".to_owned(), plays.to_owned()),
                "{route}"
            );
            assert_eq!(fs::metadata(&result).unwrap().len(), size, "{route}");
            fs::remove_file(result).unwrap();
        }
    }
}

#[test]
fn an_animated_gif_keeps_frames_that_are_nearly_the_same() {
    const FADING: &str = "nullsrc=duration=1:rate=10:size=64x64,\
        geq=lum=100+N:cb=128:cr=128,split[a][b];[a]palettegen[p];[b][p]paletteuse=dither=none";

    let folder = Folder::new();
    let original = folder.generate(FADING, &[], "fading.gif");

    let output = converto_to("webp", &original);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let (frames, _) = frames_and_plays(&folder.path("fading (converted).webp"));
    assert_eq!(frames, "10");
}

#[test]
fn a_still_gif_becomes_the_chosen_format_with_its_metadata() {
    let folder = Folder::new();
    let gif = folder.generate(FLAT, &["-frames:v", "1"], "still.gif");
    let ppm = folder.path("expected.ppm");
    let args = ["-i", gif.to_str().unwrap(), "-frames:v", "1"];
    tool("ffmpeg", &[&args[..], &["-update", "1"]].concat(), &ppm);
    let mut bytes = fs::read(&gif).unwrap();
    let xmp_padding: Vec<_> = [1].into_iter().chain((0..=u8::MAX).rev()).collect();
    let xmp = [b"\x21\xFF\x0BXMP DataXMP", XMP, &xmp_padding, b"\0"].concat();
    bytes.splice(bytes.len() - 1.., xmp.into_iter().chain(*b";"));
    fs::write(&gif, bytes).unwrap();
    let expected = Decoded::from_ppm(&fs::read(ppm).unwrap());

    for (format, extension) in [("jxl", "jxl"), ("jxl-lossless", "jxl"), ("webp", "webp")] {
        let output = converto_to(format, &gif);
        assert_eq!(output.status.code(), Some(0), "{format}: {output:?}");
        let result = folder.path(&format!("still (converted).{extension}"));
        assert!(result.exists(), "{format}: {output:?}");
        assert_eq!(metadata(&result, "xmp"), XMP, "{format}");
        let decoded = Decoded::new(&result);
        assert_eq!(decoded.size(), expected.size(), "{format}");
        if format == "jxl-lossless" {
            assert!(decoded.pixels == expected.pixels);
        }
        fs::remove_file(result).unwrap();
    }
}

#[test]
fn a_gif_stays_clear_wherever_its_frames_leave_the_canvas_bare() {
    /// Two pictures with no similar colours, and few enough for a GIF to keep them all.
    const PICTURES: &str = "mandelbrot=size=210x140:start_scale=0.3,trim=end_frame=2,format=rgba,\
        lutrgb=r='bitand(val,128)/2+32':g='bitand(val,128)/2+32':b='bitand(val,128)/2+32',\
        negate=components=r+g+b:enable=eq(n\\,1)";
    const WITH_MARGIN: &str = "pad=260:200:26:30:color=black@0";
    const SECOND_IS_SMALLER: &str = "drawbox=color=black@0:thickness=40:replace=1:enable=eq(n\\,1)";
    const FRAME_CONTROL: &[u8] = b"\x21\xF9\x04";
    /// Shows the bare canvas again where a frame was.
    const CLEARED_AFTERWARDS: u8 = 2 << 2;

    let folder = Folder::new();
    let gif = |layout, frames, name| {
        let picture = format!("{PICTURES},{layout},split[a][b];[a]palettegen[p];[b][p]paletteuse");
        folder.generate(&picture, &["-frames:v", frames], name)
    };
    gif(WITH_MARGIN, "2", "animated.gif");
    gif(WITH_MARGIN, "1", "still.gif");
    gif("null", "2", "covered.gif");
    let cleared = gif(SECOND_IS_SMALLER, "2", "cleared.gif");
    let mut bytes = fs::read(&cleared).unwrap();
    let mut windows = bytes.windows(FRAME_CONTROL.len());
    let control = windows.position(|window| window == FRAME_CONTROL).unwrap();
    bytes[control + FRAME_CONTROL.len()] = CLEARED_AFTERWARDS;
    fs::write(&cleared, bytes).unwrap();

    for (name, has_bare_canvas) in [
        ("animated", true),
        ("cleared", true),
        ("covered", false),
        ("still", true),
    ] {
        let output = converto_to("webp", &folder.path(&format!("{name}.gif")));

        assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");
        let result = folder.path(&format!("{name} (converted).webp"));
        let described = read(Command::new("webpmux").arg("-info").arg(&result));
        assert_eq!(
            described.contains("transparency"),
            has_bare_canvas,
            "{name}: {described}"
        );
        #[cfg(target_os = "macos")]
        if ["animated", "still"].contains(&name) {
            assert_eq!(first_pixel_on_macos(&result)[3], 0, "{name}");
        }
    }
}

/// The red, green, blue, and opacity that macOS draws the top left corner with.
#[cfg(target_os = "macos")]
fn first_pixel_on_macos(picture: &Path) -> [u8; 4] {
    let png = picture.with_extension("png");
    read(
        Command::new("sips")
            .args(["-s", "format", "png"])
            .arg(picture)
            .arg("--out")
            .arg(&png),
    );
    let pixels = png.with_extension("rgba");
    let args = ["-i", png.to_str().unwrap(), "-f", "rawvideo"];
    tool(
        "ffmpeg",
        &[&args[..], &["-pix_fmt", "rgba"]].concat(),
        &pixels,
    );
    *fs::read(pixels).unwrap().first_chunk().unwrap()
}

#[test]
fn every_route_keeps_metadata_and_turns_a_rotated_picture_upright() {
    const QUARTER_TURN: u8 = 6;
    // Photoshop also lists the metadata of the pictures that were pasted into this one.
    const TURNED: &str = "xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\" tiff:Orientation=\"6\">\
        <xmpMM:Pantry xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\"><rdf:Bag>\
        <rdf:li tiff:Orientation=\"3\"/></rdf:Bag></xmpMM:Pantry></rdf:Description>";

    let folder = Folder::new();
    let path = |name: &str| folder.path(name).to_str().unwrap().to_owned();

    let ppm = folder.generate(MARKED, &["-frames:v", "1"], "picture.ppm");
    let wide_gamut = folder.path("wide-gamut.jxl");
    let args = ["--quiet", "-d", "0", "-x", "color_space=DisplayP3"];
    tool(
        "cjxl",
        &[&args[..], &[ppm.to_str().unwrap()]].concat(),
        &wide_gamut,
    );
    let png = folder.path("png.png");
    let profile = folder.path("profile.icc");
    let icc_out = format!("--icc_out={}", profile.display());
    tool(
        "djxl",
        &["--quiet", &icc_out, wide_gamut.to_str().unwrap()],
        &png,
    );
    let profile = fs::read(profile).unwrap();
    let png_with_text = folder.path("text.png");
    fs::copy(&png, &png_with_text).unwrap();
    insert_png_chunk(&png, b"eXIf", &exif(QUARTER_TURN));
    let (kind, text) = exif_text_chunk(&exif_as_text(&exif(QUARTER_TURN)));
    insert_png_chunk(&png_with_text, kind, &text);
    append_xmp(&png, &xmp(TURNED));
    append_xmp(&png_with_text, &xmp(TURNED));

    let jpeg = folder.generate(MARKED, &["-frames:v", "1", "-q:v", "2"], "jpeg.jpg");
    for segment in [
        profile_segment(&profile),
        xmp_segment(TURNED),
        jpeg_segment(0xE1, &[b"Exif\0\0", &exif(QUARTER_TURN)]),
    ] {
        insert_after_start(&jpeg, &segment);
    }
    let args = [
        "-quiet",
        "-z",
        "0",
        "-metadata",
        "all",
        &path("jpeg.jpg"),
        "-o",
    ];
    tool("cwebp", &args, &folder.path("webp.webp"));
    tool(
        "cjxl",
        &["--quiet", "--lossless_jpeg=1", &path("jpeg.jpg")],
        &folder.path("jxl.jxl"),
    );

    // From a JPEG, `heif-enc` stores the rotation both in EXIF and as HEIC does, like a phone.
    folder.heic(&["--thumb=64"], &[&jpeg], "heic.heic");

    for (original, format) in [
        ("heic.heic", "jxl"),
        ("heic.heic", "webp"),
        ("jpeg.jpg", "jxl"),
        ("jpeg.jpg", "jxl-lossless"),
        ("jpeg.jpg", "webp"),
        ("jxl.jxl", "jxl"),
        ("jxl.jxl", "webp"),
        ("png.png", "jxl"),
        ("png.png", "jxl-lossless"),
        ("png.png", "webp"),
        ("text.png", "jxl"),
        ("text.png", "jxl-lossless"),
        ("text.png", "webp"),
        ("webp.webp", "jxl"),
        ("webp.webp", "jxl-lossless"),
        ("webp.webp", "webp"),
    ] {
        let route = format!("{original} to {format}");
        let output = converto_to(format, &folder.path(original));
        assert_eq!(output.status.code(), Some(0), "{route}: {output:?}");
        let stem = original.split('.').next().unwrap();
        let extension = format.trim_end_matches("-lossless");
        let result = folder.path(&format!("{stem} (converted).{extension}"));
        assert!(result.exists(), "{route}: {output:?}");

        let decoded = Decoded::new(&result);
        assert_eq!(decoded.size(), (240, 320), "{route}");
        assert_eq!(decoded.red_corners(), ["top right"], "{route}");
        assert_eq!(metadata(&result, "exif"), exif(1), "{route}");
        assert_eq!(metadata(&result, "icc"), profile, "{route}");
        // The JPEG couldn't be restored exactly if its XMP changed.
        let is_exact_repack = route == "jpeg.jpg to jxl-lossless";
        let expected = if is_exact_repack {
            TURNED.to_owned()
        } else {
            TURNED.replace("\"6\"", "\"1\"").replace("\"3\"", "\"1\"")
        };
        assert_eq!(metadata(&result, "xmp"), xmp(&expected), "{route}");
        fs::remove_file(result).unwrap();
    }
}

#[test]
fn every_rotation_tag_is_applied_wherever_a_png_has_it() {
    let folder = Folder::new();
    fs::create_dir(folder.path("rotated")).unwrap();
    let unturned = folder.png(MARKED, "unturned.png");
    let rotations = [
        (1, "top left", (320, 240)),
        (2, "top right", (320, 240)),
        (3, "bottom right", (320, 240)),
        (4, "bottom left", (320, 240)),
        (5, "top left", (240, 320)),
        (6, "top right", (240, 320)),
        (7, "bottom right", (240, 320)),
        (8, "bottom left", (240, 320)),
    ];
    for (tag, ..) in rotations {
        let text = exif_as_text(&exif(tag));
        for (kind, contents) in [
            (&b"eXIf"[..], exif(tag)),
            exif_compressed_text_chunk(&text),
            exif_text_chunk(&text),
        ] {
            let name = format!("rotated/{tag} {}.png", str::from_utf8(kind).unwrap());
            fs::copy(&unturned, folder.path(&name)).unwrap();
            insert_png_chunk(&folder.path(&name), kind, &contents);
        }
    }

    for format in ["jxl", "webp"] {
        let output = converto_to(format, &folder.path("rotated"));

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        for (tag, corner, size) in rotations {
            for kind in ["eXIf", "tEXt", "zTXt"] {
                let result = format!("rotated (converted)/{tag} {kind}.{format}");
                let decoded = Decoded::new(&folder.path(&result));
                assert_eq!(decoded.red_corners(), [corner], "{result}");
                assert_eq!(decoded.size(), size, "{result}");
            }
        }
        fs::remove_dir_all(folder.path("rotated (converted)")).unwrap();
    }
}

/// The rotations expected are those that macOS shows, and `cjxl` differs from it on some.
#[test]
fn a_png_with_unusual_exif_data_is_turned_as_macos_shows_it() {
    const EXIF_AS_UNICODE: &[u8] = b"Raw profile type exif\0\x01\0en\0Exif\0";
    const HALF_TURN: u8 = 3;
    const UPRIGHT: u8 = 1;

    let folder = Folder::new();
    fs::create_dir(folder.path("rotated")).unwrap();
    let unturned = fs::read(folder.png(MARKED, "unturned.png")).unwrap();
    let chunk = |(kind, contents): (&[u8], Vec<u8>)| png_chunk(kind, &contents);
    let text = |tag| chunk(exif_compressed_text_chunk(&exif_as_text(&exif(tag))));
    let rotated_exif = exif(HALF_TURN);
    let rotated_text = exif_as_text(&rotated_exif);
    let own_chunk = |tag| png_chunk(b"eXIf", &exif(tag));
    let oversized = [exif_as_text(&exif(HALF_TURN)), vec![b'\n'; 8_000_000]].concat();
    let oversized = chunk(exif_compressed_text_chunk(&oversized));
    let without_exif = chunk(exif_compressed_text_chunk(&exif_as_text(b"not EXIF")));
    let from_exiftool = [b"Raw profile type APP1\0", &rotated_text[..]].concat();
    let from_exiftool = png_chunk(b"tEXt", &from_exiftool);
    let rotated_text = zlib(&rotated_text);
    let from_imagemagick = [b"Raw profile type app1\0\0", &rotated_text[..]].concat();
    let from_imagemagick = png_chunk(b"zTXt", &from_imagemagick);
    let unicode = [EXIF_AS_UNICODE, &rotated_text[..]].concat();
    let unicode = png_chunk(b"iTXt", &unicode);
    let unusable = png_chunk(b"eXIf", &[b"Exif\0\0", &exif(UPRIGHT)[..]].concat());
    let repeated = [unusable, own_chunk(HALF_TURN), own_chunk(UPRIGHT)].concat();
    let cut_tag = png_chunk(b"eXIf", &rotated_exif[..rotated_exif.len() - 5]);

    let cases = [
        ("cut in its own chunk", cut_tag, vec![], "top left"),
        ("from ExifTool", from_exiftool, vec![], "top left"),
        ("from ImageMagick", from_imagemagick, vec![], "top left"),
        ("late", vec![], own_chunk(HALF_TURN), "top left"),
        ("late text", vec![], text(HALF_TURN), "top left"),
        ("oversized", oversized, vec![], "top left"),
        ("repeated", repeated, vec![], "bottom right"),
        ("text as Unicode", unicode, vec![], "bottom right"),
        (
            "text before another",
            [text(HALF_TURN), text(UPRIGHT)].concat(),
            vec![],
            "bottom right",
        ),
        (
            "text before its own chunk",
            [text(HALF_TURN), own_chunk(UPRIGHT)].concat(),
            vec![],
            "bottom right",
        ),
        (
            "text behind its own chunk",
            [own_chunk(UPRIGHT), text(HALF_TURN)].concat(),
            vec![],
            "bottom right",
        ),
        (
            "text without EXIF",
            [without_exif, own_chunk(HALF_TURN)].concat(),
            vec![],
            "bottom right",
        ),
    ];
    for (name, before_pixels, after_pixels, _) in &cases {
        const END_OF_HEADER: usize = 33;
        let (header, rest) = unturned.split_at(END_OF_HEADER);
        let (pixels, end) = rest.split_at(rest.len() - png_chunk(b"IEND", &[]).len());
        let png = [header, before_pixels, pixels, after_pixels, end].concat();
        fs::write(folder.path(&format!("rotated/{name}.png")), png).unwrap();
    }

    for format in ["jxl", "webp"] {
        let output = converto_to(format, &folder.path("rotated"));

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        for (name, .., corner) in &cases {
            let result = format!("rotated (converted)/{name}.{format}");
            let decoded = Decoded::new(&folder.path(&result));
            assert_eq!(decoded.red_corners(), [*corner], "{result}");
            // A JPEG XL keeps the tag, but nothing applies it again.
            let is_turned_again = format == "webp"
                && fs::read(folder.path(&result))
                    .unwrap()
                    .windows(rotated_exif.len())
                    .any(|bytes| bytes == rotated_exif);
            assert!(!is_turned_again, "{result}");
        }
        fs::remove_dir_all(folder.path("rotated (converted)")).unwrap();
    }
}

/// Of those skipped, macOS shows all but two in different ways up, depending on the app. A result
/// couldn't keep the rotation of the two PNGs that have it only in XMP.
#[test]
fn a_picture_with_different_rotations_in_exif_and_xmp_converts_only_if_no_app_follows_the_xmp() {
    const HALF_TURN: u8 = 3;
    const TURNED: &str = "tiff:Orientation=\"3\"/>";

    let folder = Folder::new();
    let originals = folder.path("originals");
    fs::create_dir(&originals).unwrap();
    let unturned = fs::read(folder.png(MARKED, "unturned.png")).unwrap();
    let (before_end, end) = unturned.split_at(unturned.len() - png_chunk(b"IEND", &[]).len());
    let own_chunk = png_chunk(b"eXIf", &exif(HALF_TURN));
    let xmp_chunk = |properties| {
        let itxt = [b"XML:com.adobe.xmp\0\0\0\0\0", &xmp(properties)[..]].concat();
        png_chunk(b"iTXt", &itxt)
    };
    for (name, before_pixels, after_pixels) in [
        (
            "both",
            [&own_chunk[..], &xmp_chunk(TURNED)].concat(),
            vec![],
        ),
        ("exif-after-pixels", xmp_chunk(TURNED), own_chunk.clone()),
        (
            "exif-beside-title",
            [&own_chunk[..], &xmp_chunk("dc:title=\"Kite\"/>")].concat(),
            vec![],
        ),
        ("xmp", xmp_chunk(TURNED), vec![]),
        ("xmp-after-pixels", vec![], xmp_chunk(TURNED)),
    ] {
        const END_OF_HEADER: usize = 33;
        let (header, pixels) = before_end.split_at(END_OF_HEADER);
        let png = [header, &before_pixels, pixels, &after_pixels, end].concat();
        fs::write(originals.join(format!("png-{name}.png")), png).unwrap();
    }
    for (name, tag, properties) in [
        ("both", Some(HALF_TURN), "tiff:Orientation=\"6\"/>"),
        ("title", None, "dc:title=\"Kite\"/>"),
        ("upright", None, "tiff:Orientation=\"1\"/>"),
        (
            "xmp",
            None,
            "><tiff:Orientation>3</tiff:Orientation></rdf:Description>",
        ),
    ] {
        let jpeg = folder.jpeg("2", &format!("originals/jpeg-{name}.jpg"));
        insert_after_start(&jpeg, &xmp_segment(properties));
        if let Some(tag) = tag {
            insert_after_start(&jpeg, &jpeg_segment(0xE1, &[b"Exif\0\0", &exif(tag)]));
        }
    }
    let turned = originals.join("jpeg-xmp.jpg");
    let args = [
        "-quiet",
        "-z",
        "0",
        "-metadata",
        "all",
        turned.to_str().unwrap(),
        "-o",
    ];
    tool("cwebp", &args, &originals.join("webp-xmp.webp"));

    for format in ["jxl", "jxl-lossless", "webp"] {
        let output = converto_to(format, &originals);

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let summary = text(&output.stdout);
        assert!(
            summary.contains("5 with metadata that isn't clear"),
            "{summary}"
        );
        let extension = if format == "webp" { "webp" } else { "jxl" };
        let results = folder.path("originals (converted)");
        assert_eq!(
            names_in(&results),
            [
                "jpeg-both",
                "jpeg-title",
                "jpeg-upright",
                "png-both",
                "png-xmp-after-pixels"
            ]
            .map(|name| format!("{name}.{extension}"))
        );
        if format == "webp" {
            let xmp = metadata(&results.join("png-xmp-after-pixels.webp"), "xmp");
            assert!(text(&xmp).contains("tiff:Orientation=\"1\""), "{xmp:?}");
        }
        fs::remove_dir_all(results).unwrap();
    }
}

/// `cjxl` passes over a rotation tag that nothing comes after, but macOS follows it.
#[test]
fn a_rotation_that_a_jpeg_xl_would_lose_fails() {
    const HALF_TURN: u8 = 3;

    let folder = Folder::new();
    let rotated_exif = exif(HALF_TURN);
    let ends_at_tag = &rotated_exif[..rotated_exif.len() - 4];
    let png = folder.png(DETAILED, "from-png.png");
    let jpeg = folder.jpeg("2", "from-jpeg.jpg");
    let webp = folder.path("from-webp.webp");
    insert_after_start(&jpeg, &jpeg_segment(0xE1, &[b"Exif\0\0", ends_at_tag]));
    let args = ["-quiet", "-z", "0", "-metadata", "all"];
    let args = [&args[..], &[jpeg.to_str().unwrap(), "-o"]].concat();
    tool("cwebp", &args, &webp);
    insert_png_chunk(&png, b"eXIf", ends_at_tag);
    let with_gamma = folder.path("with-gamma.png");
    fs::copy(&png, &with_gamma).unwrap();
    insert_png_chunk(&with_gamma, b"gAMA", &50_000_u32.to_be_bytes());

    for (original, format) in [
        (&jpeg, "jxl"),
        (&jpeg, "jxl-lossless"),
        (&png, "jxl"),
        (&with_gamma, "jxl"),
        (&webp, "jxl"),
    ] {
        let outcome = run_to(format, &Installed::default(), original).unwrap();

        assert!(
            matches!(
                outcome,
                Outcome::Failed(Failure::Check(FailedCheck::Turned))
            ),
            "{original:?} to {format}: {outcome:?}"
        );
        assert_eq!(
            folder.names(),
            [
                "from-jpeg.jpg",
                "from-png.png",
                "from-webp.webp",
                "with-gamma.png"
            ]
        );
    }
}

#[test]
fn contents_decide_the_type_whatever_the_extension() {
    let folder = Folder::new();
    folder.jpeg("2", "mislabelled.png");
    folder.jpeg("2", "bare");
    folder.jpeg("2", ".hidden.jpg");

    for name in ["mislabelled.png", "bare", ".hidden.jpg"] {
        let output = converto(&folder.path(name));
        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }

    assert_eq!(
        folder.names(),
        [
            ".hidden (converted).jxl",
            ".hidden.jpg",
            "bare",
            "bare (converted).jxl",
            "mislabelled (converted).jxl",
            "mislabelled.png",
        ]
    );
}

#[test]
fn files_that_cannot_be_converted_are_skipped_with_a_reason() {
    let folder = Folder::new();
    folder.generate(CLIP, &["-f", "apng"], "animated.png");
    let gif = folder.generate(CLIP, &[], "cut.gif");
    cut_short(&gif);
    fs::hard_link(folder.jpeg("2", "linked.jpg"), folder.path("other.jpg")).unwrap();
    fs::write(folder.path("notes.txt"), "not a picture").unwrap();
    folder.jpeg("2", "photo.bak");
    // Only the header is read, so changing its number of colours is enough.
    let cmyk = folder.jpeg("2", "print.jpg");
    let mut bytes = fs::read(&cmyk).unwrap();
    let frame = bytes
        .windows(2)
        .position(|marker| marker == [0xFF, 0xC0])
        .unwrap();
    bytes[frame + 9] = 4;
    fs::write(&cmyk, bytes).unwrap();
    // A length of 1 means that a longer one follows, and this one would wrap round to the start.
    let mut endless = jxl_container(&[]);
    let back_to_the_start = (endless.len() as u64).wrapping_neg();
    endless.extend(
        [
            &[0, 0, 0, 1],
            &b"free"[..],
            &back_to_the_start.to_be_bytes(),
        ]
        .concat(),
    );
    fs::write(folder.path("endless.jxl"), endless).unwrap();
    let names = folder.names();

    for (name, reason) in [
        ("animated.png", "animated"),
        ("cut.gif", "damaged"),
        ("endless.jxl", "damaged"),
        ("linked.jpg", "hard link"),
        ("notes.txt", "kind of file"),
        ("photo.bak", "extension"),
        ("print.jpg", "CMYK"),
    ] {
        let output = converto(&folder.path(name));
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let summary = text(&output.stdout);
        assert!(summary.contains("skipped"), "{summary}");
        assert!(summary.contains(reason), "{summary}");
    }
    assert_eq!(folder.names(), names);
}

#[test]
fn a_png_with_its_only_frame_beside_its_still_picture_is_skipped() {
    let folder = Folder::new();
    let png = folder.png(DETAILED, "picture.png");
    insert_png_chunk(&png, b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
    let mut bytes = fs::read(&png).unwrap();
    let end = bytes.len() - png_chunk(b"IEND", &[]).len();
    // Only the kind of this chunk is read, so the frame needs no contents.
    bytes.splice(end..end, png_chunk(b"fcTL", &[]));
    fs::write(&png, bytes).unwrap();

    for format in ["jxl", "jxl-lossless", "webp"] {
        assert_skipped(&folder, "picture.png", format, "animated");
    }
    assert_eq!(folder.names(), ["picture.png"]);
}

#[test]
fn files_that_suit_only_some_formats_are_skipped_for_the_others() {
    let folder = Folder::new();
    let png = folder.png(DETAILED, "picture.png");
    let png = png.to_str().unwrap();
    let gif = folder.generate(CLIP, &[], "clip.gif");
    let gif = gif.to_str().unwrap();
    let wide = folder.generate("color=size=16384x8", &["-frames:v", "1"], "wide.png");
    let wide_clip = "color=size=16384x8:rate=2:duration=1,hue=b=t*4";
    folder.generate(wide_clip, &[], "wide.gif");
    let widest = folder.generate("color=size=16383x8", &["-frames:v", "1"], "widest.png");
    let transparent = format!("{DETAILED},format=rgba,colorchannelmixer=aa=0.5");
    let transparent = folder.png(&transparent, "transparent.png");
    let transparent = transparent.to_str().unwrap();
    let deep = folder.deep_png(DETAILED, "deep.png");
    let hlg = folder.png(DETAILED, "hlg.png");
    insert_png_chunk(&hlg, b"cICP", &[9, 18, 0, 1]);
    let pq = folder.png(DETAILED, "pq.png");
    insert_png_chunk(&pq, b"cICP", PQ);
    let precise = folder.path("precise.pfm");
    let brighter_than_white = 4_f32.to_le_bytes().repeat(8 * 8 * 3);
    fs::write(
        &precise,
        [b"PF\n8 8\n-1.0\n", &brighter_than_white[..]].concat(),
    )
    .unwrap();
    folder.heic(
        &["--colour_primaries=12"],
        &[Path::new(png)],
        "by-number.heic",
    );
    folder.heic(&[], &[&deep], "deep.heic");
    folder.heic(&HEIC_PQ, &[&deep], "pq.heic");
    let [deep, hlg, pq, precise] = [&deep, &hlg, &pq, &precise].map(|path| path.to_str().unwrap());
    for (name, tool_name, args) in [
        (
            "animated.jxl",
            "cjxl",
            &["--quiet", "--container=0", gif][..],
        ),
        ("animated.webp", "gif2webp", &["-quiet", gif, "-o"]),
        ("deep.jxl", "cjxl", &["--quiet", "-d", "0", deep]),
        ("hlg.jxl", "cjxl", &["--quiet", "-d", "0", hlg]),
        ("lossless.jxl", "cjxl", &["--quiet", "-d", "0", png]),
        ("lossy.jxl", "cjxl", &["--quiet", "-d", "1", png]),
        ("lossy.webp", "cwebp", &["-quiet", png, "-o"]),
        ("pq.jxl", "cjxl", &["--quiet", "-d", "0", pq]),
        ("precise.jxl", "cjxl", &["--quiet", "-d", "0", precise]),
        (
            "premultiplied.jxl",
            "cjxl",
            &["--quiet", "-d", "0", "--premultiply=1", transparent],
        ),
    ] {
        tool(tool_name, args, &folder.path(name));
    }
    let animated = fs::read(folder.path("animated.jxl")).unwrap();
    let (start, rest) = animated.split_at(3);
    let parts = [
        (b"jxlp", &[&[0, 0, 0, 0], start].concat()[..]),
        (b"jxlp", &[&[0x80, 0, 0, 1], rest].concat()),
    ];
    fs::write(folder.path("animated in parts.jxl"), jxl_container(&parts)).unwrap();
    let names = folder.names();

    for (name, format, reason) in [
        ("animated in parts.jxl", "webp", "animated"),
        ("animated.jxl", "jxl", "animated"),
        ("animated.jxl", "webp", "animated"),
        ("animated.webp", "jxl", "animated"),
        ("animated.webp", "webp", "animated"),
        ("by-number.heic", "webp", "colours are described"),
        ("deep.heic", "webp", "more than the 8 bits"),
        ("deep.jxl", "webp", "more than the 8 bits"),
        ("deep.png", "webp", "more than the 8 bits"),
        ("hlg.jxl", "webp", "HDR"),
        ("hlg.png", "webp", "HDR"),
        ("lossless.jxl", "jxl-lossless", "already a JPEG XL"),
        ("lossy.jxl", "jxl", "efficient lossy format"),
        ("lossy.jxl", "webp", "efficient lossy format"),
        ("lossy.webp", "jxl", "efficient lossy format"),
        ("lossy.webp", "webp", "efficient lossy format"),
        ("pq.heic", "webp", "HDR"),
        ("pq.jxl", "webp", "HDR"),
        ("pq.png", "webp", "HDR"),
        ("precise.jxl", "jxl", "more precise"),
        ("precise.jxl", "webp", "more than the 8 bits"),
        ("premultiplied.jxl", "jxl", "multiplied by their opacity"),
        ("premultiplied.jxl", "webp", "multiplied by their opacity"),
        ("wide.gif", "jxl", "16,383 pixels"),
        ("wide.png", "webp", "16,383 pixels"),
    ] {
        assert_skipped(&folder, name, format, reason);
    }
    assert_eq!(folder.names(), names);

    for (original, format) in [(widest, "webp"), (wide, "jxl")] {
        let output = converto_to(format, &original);
        let summary = text(&output.stdout);
        assert!(!summary.contains("skipped"), "{format}: {summary}");
    }
}

#[test]
fn photos_whose_colours_a_webp_would_lose_are_skipped() {
    let gamma = |gamma: u32| gamma.to_be_bytes().to_vec();
    let folder = Folder::new();
    let grey_png = |name: &str| {
        let args = ["-frames:v", "1", "-pix_fmt", "gray"];
        folder.generate(DETAILED, &args, name)
    };
    let png = grey_png("grey.png");
    insert_png_chunk(&png, b"iCCP", b"grey\0\0");
    let jpeg = folder.jpeg("2", "grey.jpg");
    let grey_profile = folder.profile("Gra_D65_Rel_709");
    insert_after_start(&jpeg, &profile_segment(&grey_profile));
    let plain_grey = grey_png("plain grey.png");
    let plain = folder.png(DETAILED, "plain.png");
    for (name, picture, colours) in [
        ("bright.jxl", &plain, "RGB_D65_SRG_Rel_Lin"),
        ("brighter.jxl", &plain, "RGB_D65_SRG_Rel_g0.5555"),
        ("grey.jxl", &plain_grey, "Gra_D65_Rel_709"),
        ("usual.jxl", &plain, "RGB_D65_SRG_Rel_g0.4545"),
        ("wide.jxl", &plain, "RGB_D65_DCI_Rel_SRG"),
    ] {
        let colours = format!("color_space={colours}");
        let picture = picture.to_str().unwrap();
        let args = ["--quiet", "-d", "0", "-x", &colours, picture];
        tool("cjxl", &args, &folder.path(name));
    }
    // `djxl` writes both a profile and `cICP`, as macOS does.
    let wide = folder.path("wide.jxl");
    let args = ["--quiet", wide.to_str().unwrap()];
    tool("djxl", &args, &folder.path("wide-by-both.png"));
    let display_p3 = (b"cICP", vec![12, 13, 0, 1]);
    // macOS writes none beside its own `cICP`.
    let profile_without_numbers = |colours: &str| {
        let mut profile = folder.profile(colours);
        leave_out_numbers(&mut profile);
        (b"iCCP", png_profile(&profile))
    };
    for (name, chunks) in [
        ("by-number.png", &[(b"cICP", vec![12, 13, 0, 1])][..]),
        (
            "bright-with-profile.png",
            &[(b"gAMA", gamma(100_000)), (b"iCCP", b"rgb\0\0".to_vec())],
        ),
        (
            "bright-by-both.png",
            &[(b"gAMA", gamma(100_000)), (b"cICP", vec![1, 13, 0, 1])],
        ),
        (
            "other-curve.png",
            &[
                display_p3.clone(),
                profile_without_numbers("RGB_D65_DCI_Rel_Lin"),
            ],
        ),
        (
            "other-primaries.png",
            &[
                display_p3.clone(),
                profile_without_numbers("RGB_D65_202_Rel_SRG"),
            ],
        ),
        ("srgb-by-number.png", &[(b"cICP", vec![1, 13, 0, 1])]),
        (
            "wide-as-macos-writes-it.png",
            &[display_p3, profile_without_numbers("RGB_D65_DCI_Rel_SRG")],
        ),
    ] {
        let png = folder.png(DETAILED, name);
        for (kind, contents) in chunks {
            insert_png_chunk(&png, *kind, contents);
        }
    }

    for name in [
        "bright-by-both.png",
        "bright-with-profile.png",
        "bright.jxl",
        "brighter.jxl",
        "by-number.png",
        "grey.jpg",
        "grey.jxl",
        "grey.png",
        "other-curve.png",
        "other-primaries.png",
    ] {
        assert_skipped(&folder, name, "webp", "colours are described");
    }
    for name in [
        "plain grey.png",
        "plain.png",
        "srgb-by-number.png",
        "usual.jxl",
        "wide-as-macos-writes-it.png",
        "wide-by-both.png",
        "wide.jxl",
    ] {
        let output = converto_to("webp", &folder.path(name));
        assert!(text(&output.stdout).contains("became"), "{output:?}");
    }
}

#[test]
fn a_png_with_a_gamma_becomes_a_webp_only_if_macos_draws_it_as_srgb() {
    const NEAR_SRGB: [u32; 8] = [31270, 32900, 64400, 33000, 30000, 60000, 15000, 6000];
    const SRGB: [u32; 8] = [31270, 32900, 64000, 33000, 30000, 60000, 15000, 6000];

    let folder = Folder::new();
    let mut ignored_profile = folder.profile("RGB_D65_DCI_Rel_SRG");
    ignored_profile[CLASS].copy_from_slice(b"prtr");
    let ignored_profile = (b"iCCP", png_profile(&ignored_profile));
    let gamma = |gamma: u32| (b"gAMA", gamma.to_be_bytes().to_vec());
    let usual = gamma(45_455);
    let [near_srgb, srgb, wide] =
        [NEAR_SRGB, SRGB, DISPLAY_P3].map(|coordinates| (b"cHRM", points(coordinates)));
    for (name, chunks) in [
        ("almost-usual.png", &[gamma(45_440)][..]),
        ("bright.png", &[gamma(100_000)]),
        ("named.png", &[(b"sRGB", vec![0]), gamma(55_556)]),
        ("near-srgb.png", &[usual.clone(), near_srgb]),
        ("old-mac.png", &[gamma(55_556)]),
        ("steep.png", &[gamma(43_500)]),
        ("usual-with-coordinates.png", &[usual.clone(), srgb]),
        ("wide.png", &[usual.clone(), wide.clone()]),
        (
            "wide-with-ignored-profile.png",
            &[usual.clone(), wide.clone(), ignored_profile],
        ),
        ("coordinates-alone.png", &[wide]),
        ("usual.png", &[usual]),
    ] {
        let png = folder.png(DETAILED, name);
        for (kind, contents) in chunks {
            insert_png_chunk(&png, *kind, contents);
        }
    }

    for name in [
        "almost-usual.png",
        "bright.png",
        "near-srgb.png",
        "old-mac.png",
        "steep.png",
        "wide-with-ignored-profile.png",
        "wide.png",
    ] {
        assert_skipped(&folder, name, "webp", "colours are described");
    }
    for name in [
        "coordinates-alone.png",
        "named.png",
        "usual-with-coordinates.png",
        "usual.png",
    ] {
        let output = converto_to("webp", &folder.path(name));
        assert!(text(&output.stdout).contains("became"), "{output:?}");
    }
}

#[test]
fn photos_that_say_they_are_hdr_only_in_a_profile_never_become_webps() {
    const REASON: &str = "HDR, which a WebP can't store";

    let folder = Folder::new();
    let png = folder.png(DETAILED, "plain.png");
    let [hlg, pq, wide] = ["202_Rel_HLG", "202_Rel_PeQ", "DCI_Rel_SRG"]
        .map(|colours| folder.profile(&format!("RGB_D65_{colours}")));
    for (name, profile) in [("hlg", &hlg), ("pq", &pq), ("wide", &wide)] {
        let jpeg = folder.jpeg("2", &format!("{name}.jpg"));
        insert_after_start(&jpeg, &profile_segment(profile));
        let png = folder.png(DETAILED, &format!("{name}.png"));
        insert_png_chunk(&png, b"iCCP", &png_profile(profile));
    }
    tiff::write_like(&folder, &png, &pq, "pq.tif");
    folder.heic(&[], &[&folder.path("pq.jpg")], "pq.heic");
    let gif = folder.generate(CLIP, &[], "pq.gif");
    let blocks = pq.chunks(255).flat_map(|block| {
        let length = u8::try_from(block.len()).unwrap();
        [&[length], block].concat()
    });
    let profile = [
        &b"\x21\xFF\x0BICCRGBG1012"[..],
        &blocks.collect::<Vec<_>>(),
        b"\0",
    ]
    .concat();
    let mut bytes = fs::read(&gif).unwrap();
    bytes.splice(bytes.len() - 1.., profile.into_iter().chain(*b";"));
    fs::write(gif, bytes).unwrap();
    let path = |name: &str| folder.path(name).to_str().unwrap().to_owned();
    let (hlg, pq, wide) = (path("hlg.jpg"), path("pq.png"), path("wide.png"));
    let bright = ["--quiet", "-d", "0", "--intensity_target=400", &wide];
    let unlit = ["--quiet", "-d", "0", "--intensity_target=255", &pq];
    for (name, tool_name, args) in [
        ("lossless.jxl", "cjxl", &["--quiet", "-d", "0", &pq][..]),
        (
            "lossless.webp",
            "cwebp",
            &["-quiet", "-lossless", "-metadata", "icc", &pq, "-o"],
        ),
        (
            "repacked.jxl",
            "cjxl",
            &["--quiet", "--lossless_jpeg=1", &hlg],
        ),
        ("unlit.jxl", "cjxl", &unlit),
        ("wide.jxl", "cjxl", &bright),
    ] {
        tool(tool_name, args, &folder.path(name));
    }

    for (name, format) in [
        ("hlg.jpg", "webp"),
        ("hlg.png", "webp"),
        ("lossless.jxl", "webp"),
        ("lossless.webp", "webp"),
        ("pq.gif", "jxl"),
        ("pq.heic", "webp"),
        ("pq.jpg", "webp"),
        ("pq.png", "webp"),
        ("pq.tif", "webp"),
        ("repacked.jxl", "webp"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_converto"))
            .arg(folder.path(name))
            .args(CHOICES)
            .args(["--images", format, "--tiffs-and-bmps", format, "--dry-run"])
            .output()
            .unwrap();
        let summary = text(&output.stdout);
        assert!(summary.contains(REASON), "{name}: {summary}");
        assert_skipped(&folder, name, format, REASON);
    }
    // Its header says that it's no brighter than usual, so only a real run finds out.
    assert_skipped(&folder, "unlit.jxl", "webp", REASON);

    for (name, format) in [
        ("hlg.jpg", "jxl"),
        ("hlg.jpg", "jxl-lossless"),
        ("pq.png", "jxl"),
        ("pq.png", "jxl-lossless"),
        ("wide.jpg", "webp"),
        ("wide.jxl", "webp"),
        ("wide.png", "webp"),
    ] {
        let output = converto_to(format, &folder.path(name));
        assert!(text(&output.stdout).contains("became"), "{output:?}");
        let extension = format.trim_end_matches("-lossless");
        fs::remove_file(folder.path(&format!("{name} (converted).{extension}"))).unwrap();
    }
}

#[test]
fn jpeg_xl_keeps_hdr_and_colour_depth() {
    let folder = Folder::new();
    let png = folder.deep_png(FLAT, "photo.png");
    insert_png_chunk(&png, b"cICP", PQ);
    let detailed = folder.deep_png(DETAILED, "detailed.png");
    insert_png_chunk(&detailed, b"cICP", PQ);
    let jxl = folder.path("picture.jxl");
    let args = ["--quiet", "-d", "0", detailed.to_str().unwrap()];
    tool("cjxl", &args, &jxl);

    let options = [&["-L"], &HEIC_PQ[..]].concat();
    let heic = folder.heic(&options, &[&detailed], "phone.heic");

    for (original, format) in [
        (&heic, "jxl"),
        (&jxl, "jxl"),
        (&png, "jxl"),
        (&png, "jxl-lossless"),
    ] {
        let output = converto_to(format, original);
        assert_eq!(output.status.code(), Some(0), "{output:?}");

        let name = original.file_stem().unwrap().to_str().unwrap();
        let result = folder.path(&format!("{name} (converted).jxl"));
        let described = read(Command::new("jxlinfo").arg(&result));
        assert!(described.contains("16-bit"), "{format}: {described}");
        assert!(described.contains("PQ"), "{format}: {described}");
        fs::remove_file(result).unwrap();
    }
}

#[test]
fn a_png_that_macos_draws_as_srgb_keeps_no_other_description() {
    let folder = Folder::new();
    let coordinates = points(DISPLAY_P3);
    let profile = png_profile(&folder.profile("RGB_D65_DCI_Rel_SRG"));
    let grey_profile = png_profile(&folder.profile("Gra_D65_Rel_g0.5"));
    let profile = (&b"iCCP"[..], &profile[..]);
    let srgb = (&b"sRGB"[..], &[0][..]);
    // Each goes before the one above it.
    for (name, format, chunks) in [
        (
            "coordinates",
            "rgb24",
            &[(&b"cHRM"[..], &coordinates[..])][..],
        ),
        ("gamma", "rgb24", &[(b"gAMA", &45_455_u32.to_be_bytes())]),
        (
            "grey sRGB before a profile",
            "gray",
            &[(b"iCCP", &grey_profile), srgb],
        ),
        (
            "numbers after a profile",
            "rgb24",
            &[(b"cICP", &[1, 13, 0, 1]), profile],
        ),
        ("sRGB before a profile", "rgb24", &[profile, srgb]),
    ] {
        let args = ["-frames:v", "1", "-pix_fmt", format];
        let png = folder.generate(DETAILED, &args, &format!("{name}.png"));
        for (kind, contents) in chunks {
            insert_png_chunk(&png, kind, contents);
        }
        let output = converto_to("webp", &png);
        assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");
        let result = folder.path(&format!("{name} (converted).webp"));
        let webp = fs::read(&result).unwrap();
        assert!(!webp.windows(4).any(|kind| kind == b"ICCP"), "{name}");
        fs::remove_file(result).unwrap();

        for jxl in ["jxl", "jxl-lossless"] {
            let output = converto_to(jxl, &png);
            assert_eq!(output.status.code(), Some(0), "{output:?}");

            let result = folder.path(&format!("{name} (converted).jxl"));
            let described = read(Command::new("jxlinfo").arg(&result));
            // Once for the primary colours, unless it's grey, and once for the curve.
            let mentions = if format == "gray" { 1 } else { 2 };
            assert_eq!(described.matches("sRGB").count(), mentions, "{described}");
            fs::remove_file(result).unwrap();
        }
    }
}

#[test]
fn a_png_with_a_profile_before_its_srgb_chunk_keeps_the_profile() {
    let folder = Folder::new();
    let profile = folder.profile("RGB_D65_DCI_Rel_SRG");
    let png = folder.png(DETAILED, "picture.png");
    // The later one goes to the front.
    insert_png_chunk(&png, b"sRGB", &[0]);
    insert_png_chunk(&png, b"iCCP", &png_profile(&profile));
    let output = converto_to("webp", &png);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let result = folder.path("picture (converted).webp");
    assert_eq!(metadata(&result, "icc"), profile);
}

/// Writes a profile's gamma in the other way that ICC has. macOS draws dark levels lighter with the way
/// that `cjxl` writes it.
fn with_true_dark_levels(mut profile: Vec<u8>) -> Vec<u8> {
    const EXPONENT_ALONE: &[u8] = b"para\0\0\0\0\0\0\0\0";
    const ONE_LEVEL: &[u8] = b"curv\0\0\0\0\0\0\0\x01";
    let start = profile
        .windows(EXPONENT_ALONE.len())
        .position(|part| part == EXPONENT_ALONE)
        .unwrap();
    let curve = &mut profile[start..][..16];
    let exponent = [curve[13], curve[14], 0, 0];
    curve.copy_from_slice(&[ONE_LEVEL, &exponent].concat());
    profile
}

/// What macOS 27.3.1 draws for each level of the patches with one brightness curve.
type Shown = [(u8, f64); 6];

/// A gamma of 0.5, which a profile calls 2.
const GAMMA_OF_HALF: Shown = [
    (8, 3.2),
    (20, 18.1),
    (32, 33.9),
    (64, 71.0),
    (128, 137.5),
    (200, 205.7),
];

/// What macOS makes of BT.709's curve, wherever it knows it by name.
const GAMMA_OF_2_4: Shown = [
    (8, 0.8),
    (20, 7.2),
    (32, 19.7),
    (64, 53.4),
    (128, 121.0),
    (200, 197.0),
];

const GAMMA_OF_2_8: Shown = [
    (8, 0.0),
    (20, 2.4),
    (32, 9.6),
    (64, 39.5),
    (128, 106.3),
    (200, 188.6),
];

/// BT.709's curve as the standard has it.
const TRUE_CURVE: Shown = [
    (8, 20.2),
    (20, 35.6),
    (32, 47.8),
    (64, 79.2),
    (128, 139.8),
    (200, 205.8),
];

fn shown(curve: &Shown, level: u8) -> f64 {
    let (_, shown) = curve
        .iter()
        .find(|(measured, _)| *measured == level)
        .unwrap();
    *shown
}

/// Four patches of colour from left to right, each with its own opacity, as a decoder writes them.
struct Patches {
    channels: usize,
    largest: u16,
    name: &'static str,
    /// How many rows at the top have noise, which makes a lossless result larger than a lossy one.
    noisy_rows: usize,
}

impl Patches {
    const ALPHAS: [u8; 4] = [255, 128, 255, 64];
    const COLOURS: [[u8; 3]; 4] = [[200, 64, 20], [8, 128, 200], [32, 20, 128], [64, 200, 8]];
    const SIDE: usize = 64;

    fn png(&self, folder: &Folder, chunks: &[(&[u8], &[u8])]) -> PathBuf {
        let Self {
            channels, largest, ..
        } = *self;
        let mut row = Vec::new();
        for (patch, alpha) in Self::COLOURS.iter().zip(Self::ALPHAS) {
            let colours = if channels < 3 { &patch[..1] } else { patch };
            let levels = colours.iter().chain([&alpha]).take(channels);
            let bytes_per_level = if largest > 255 { 2 } else { 1 };
            let pixel: Vec<_> = levels
                .flat_map(|level| vec![*level; bytes_per_level])
                .collect();
            row.extend(pixel.repeat(Self::SIDE));
        }
        let kind = ["GRAYSCALE", "GRAYSCALE_ALPHA", "RGB", "RGB_ALPHA"][channels - 1];
        let header = format!(
            "P7\nWIDTH {}\nHEIGHT {}\nDEPTH {channels}\nMAXVAL {largest}\nTUPLTYPE {kind}\nENDHDR\n",
            Self::COLOURS.len() * Self::SIDE,
            Self::SIDE
        );
        let pam = folder.path("patches.pam");
        let mut pixels = row.repeat(Self::SIDE);
        let mut random = 1_u32;
        for level in &mut pixels[..row.len() * self.noisy_rows] {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *level ^= random.to_be_bytes()[0] % 8;
        }
        fs::write(&pam, [header.as_bytes(), &pixels].concat()).unwrap();
        let png = folder.path(&format!("{}.png", self.name));
        // Not compressed, so that any result is smaller.
        let args = [
            "-i",
            pam.to_str().unwrap(),
            "-compression_level",
            "0",
            "-update",
            "1",
        ];
        tool("ffmpeg", &args, &png);
        for (kind, contents) in chunks {
            insert_png_chunk(&png, kind, contents);
        }
        png
    }

    /// Reads the middle of each patch from a result, which a quarter turn put from top to bottom. The
    /// levels go up to 255.
    fn from_result(result: &Path, largest: u16) -> [Vec<f64>; 4] {
        const END_OF_HEADER: &[u8] = b"ENDHDR\n";
        let pam = result.with_extension("pam");
        tool("djxl", &["--quiet", result.to_str().unwrap()], &pam);
        let bytes = fs::read(&pam).unwrap();
        fs::remove_file(pam).unwrap();
        let mut places = bytes.windows(END_OF_HEADER.len());
        let end = places.position(|bytes| bytes == END_OF_HEADER).unwrap();
        let (header, pixels) = bytes.split_at(end + END_OF_HEADER.len());
        let header = text(header);
        assert!(header.contains("WIDTH 64\nHEIGHT 256\n"), "{header}");
        assert!(header.contains(&format!("MAXVAL {largest}\n")), "{header}");

        let bytes_per_pixel = pixels.len() / (4 * Self::SIDE * Self::SIDE);
        std::array::from_fn(|patch| {
            let row = patch * Self::SIDE + Self::SIDE / 2;
            let pixel = row * Self::SIDE + Self::SIDE / 2;
            let pixel = &pixels[pixel * bytes_per_pixel..][..bytes_per_pixel];
            if largest == 255 {
                return pixel.iter().copied().map(f64::from).collect();
            }
            let levels = pixel.as_chunks().0.iter();
            let levels = levels.map(|level| u16::from_be_bytes(*level));
            levels.map(|level| f64::from(level) / 257.0).collect()
        })
    }
}

#[test]
fn a_png_with_a_gamma_that_macos_misreads_looks_the_same_as_a_jpeg_xl() {
    const GAMMA: u32 = 50_000;
    const QUARTER_TURN: u8 = 6;

    let folder = Folder::new();
    let gamma = GAMMA.to_be_bytes();
    let exif_data = exif(QUARTER_TURN);
    let display_p3 = points(DISPLAY_P3);
    let clear_grey = &[0, 200][..];
    let clear_colour = &[0, 200, 0, 64, 0, 20][..];
    for (name, channels, largest, more) in [
        ("deep", 3, u16::MAX, None),
        ("grey", 1, 255, None),
        ("grey and see-through", 2, 255, None),
        (
            "grey with a clear level",
            1,
            255,
            Some((&b"tRNS"[..], clear_grey)),
        ),
        ("plain", 3, 255, None),
        ("see-through", 4, 255, None),
        ("wide", 3, 255, Some((b"cHRM", &display_p3))),
        ("with a clear colour", 3, 255, Some((b"tRNS", clear_colour))),
    ] {
        let patches = Patches {
            channels,
            largest,
            name,
            noisy_rows: 0,
        };
        let mut chunks = vec![(&b"eXIf"[..], &exif_data[..]), (b"gAMA", &gamma)];
        chunks.extend(more);
        let png = patches.png(&folder, &chunks);
        append_xmp(&png, XMP);

        let output = converto(&png);
        assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");

        let result = folder.path(&format!("{name} (converted).jxl"));
        let described = read(Command::new("jxlinfo").arg(&result));
        assert!(!described.to_lowercase().contains("gamma"), "{described}");
        assert_eq!(described.contains("P3"), name == "wide", "{described}");
        assert_eq!(metadata(&result, "exif"), exif(1), "{name}");
        assert_eq!(metadata(&result, "xmp"), XMP, "{name}");

        let has_clear_patch = more.is_some_and(|(kind, _)| kind == b"tRNS");
        // macOS shows nothing of a grey JPEG XL with transparency.
        let expected_channels = if has_clear_patch || channels % 2 == 0 {
            4
        } else {
            3
        };
        for (number, levels) in Patches::from_result(&result, u16::MAX)
            .into_iter()
            .enumerate()
        {
            assert_eq!(levels.len(), expected_channels, "{name}");
            let is_clear = has_clear_patch && number == 0;
            if let Some(alpha) = levels.get(3) {
                let expected = match channels {
                    2 | 4 => Patches::ALPHAS[number],
                    _ if is_clear => 0,
                    _ => 255,
                };
                assert!(
                    (alpha - f64::from(expected)).abs() < 0.5,
                    "{name}: {levels:?}"
                );
            }
            if is_clear {
                continue;
            }
            for (channel, level) in levels.iter().take(3).enumerate() {
                let original = Patches::COLOURS[number][if channels < 3 { 0 } else { channel }];
                let shown = shown(&GAMMA_OF_HALF, original);
                assert!((level - shown).abs() <= 1.0, "{name}: {number} {levels:?}");
            }
        }
    }
}

/// Makes a photo in every format with a gamma of 0.5 in its profile, turned by a tag.
fn write_photos_with_gamma(folder: &Folder) {
    const QUARTER_TURN: u8 = 6;

    let exif_data = exif(QUARTER_TURN);
    let path = |name: &str| folder.path(name).to_str().unwrap().to_owned();
    let [grey, monitor, wide] = [
        "Gra_D65_Rel_g0.5",
        "RGB_D65_0.655;0.332;0.29;0.62;0.149;0.055_Rel_g0.5",
        "RGB_D65_DCI_Rel_g0.5",
    ]
    .map(|colours| with_true_dark_levels(folder.profile(colours)));
    for (name, channels, largest, profile) in [
        ("deep", 3, u16::MAX, &wide),
        ("grey", 1, 255, &grey),
        ("monitor", 3, 255, &monitor),
        ("png", 3, 255, &wide),
        ("see-through", 4, 255, &wide),
    ] {
        let patches = Patches {
            channels,
            largest,
            name,
            noisy_rows: if channels == 4 { 8 } else { 0 },
        };
        let chunks = [
            (&b"eXIf"[..], &exif_data[..]),
            (b"iCCP", &png_profile(profile)),
        ];
        append_xmp(&patches.png(folder, &chunks), XMP);
    }
    let bare = Patches {
        channels: 3,
        largest: 255,
        name: "bare",
        noisy_rows: 0,
    };
    let bare = bare.png(folder, &[]);
    tiff::write_like(folder, &bare, &wide, "tiff.tif");
    let bare_grey = Patches {
        channels: 1,
        largest: 255,
        name: "bare grey",
        noisy_rows: 0,
    };
    tiff::write_like(folder, &bare_grey.png(folder, &[]), &grey, "grey tiff.tif");
    let jpeg = folder.path("jpeg.jpg");
    let args = ["-i", bare.to_str().unwrap(), "-q:v", "1", "-update", "1"];
    tool("ffmpeg", &args, &jpeg);
    for segment in [
        profile_segment(&wide),
        jpeg_segment(0xE1, &[b"http://ns.adobe.com/xap/1.0/\0", XMP]),
        jpeg_segment(0xE1, &[b"Exif\0\0", &exif_data]),
    ] {
        insert_after_start(&jpeg, &segment);
    }
    folder.heic(&[], &[&jpeg], "heic.heic");
    let args = [
        "-quiet",
        "-z",
        "0",
        "-metadata",
        "all",
        &path("jpeg.jpg"),
        "-o",
    ];
    tool("cwebp", &args, &folder.path("webp.webp"));
}

/// Hides a profile's numbers for its colours, which would count instead of its curve.
pub fn leave_out_numbers(profile: &mut [u8]) {
    let mut parts = profile.windows(4);
    let name = parts.position(|part| part == b"cicp").unwrap();
    profile[name..][..4].copy_from_slice(b"none");
}

/// Writes a curve in the longer way that ICC has, in which macOS doesn't know BT.709's by name.
fn with_long_curve(mut profile: Vec<u8>) -> Vec<u8> {
    const LENGTH: u32 = 40;
    const SHORT: &[u8] = b"para\0\0\0\0\0\x03\0\0";
    const TAGS: usize = 132;
    let start = profile
        .windows(SHORT.len())
        .position(|part| part == SHORT)
        .unwrap();
    let numbers = profile[start + SHORT.len()..][..20].to_vec();
    let end = u32::try_from(profile.len()).unwrap();
    let place = u32::try_from(start).unwrap().to_be_bytes();
    let count = usize::from(profile[TAGS - 1]);
    for entry in profile[TAGS..]
        .as_chunks_mut::<12>()
        .0
        .iter_mut()
        .take(count)
    {
        if entry[4..8] == place {
            entry[4..8].copy_from_slice(&end.to_be_bytes());
            entry[8..].copy_from_slice(&LENGTH.to_be_bytes());
        }
    }
    profile.extend([b"para\0\0\0\0\0\x04\0\0", &numbers[..], &[0; 8]].concat());
    profile[..4].copy_from_slice(&(end + LENGTH).to_be_bytes());
    profile
}

#[test]
fn a_heic_with_the_colours_of_an_old_dvd_keeps_the_gamma_that_macos_draws_it_with() {
    let folder = Folder::new();
    let png = folder.png(DETAILED, "picture.png");
    let options = ["--colour_primaries=6", "--transfer_characteristic=6"];
    let heic = folder.heic(&options, &[&png], "dvd.heic");

    assert_eq!(converto(&heic).status.code(), Some(0));

    let result = folder.path("dvd (converted).jxl");
    let described = read(Command::new("jxlinfo").arg(result));
    assert!(described.contains("0.5099"), "{described}");
}

/// Whether `jxlinfo` says so, in the words of 0.11 or 0.13.
fn names_srgb_curve(described: &str) -> bool {
    ["sRGB transfer function", "Transfer function: sRGB"]
        .iter()
        .any(|words| described.contains(words))
}

#[test]
fn a_photo_with_a_profile_that_macos_misreads_looks_the_same_as_a_jpeg_xl() {
    let folder = Folder::new();
    write_photos_with_gamma(&folder);
    for (original, channels) in [
        ("deep.png", 3),
        ("grey tiff.tif", 3),
        ("grey.png", 3),
        ("heic.heic", 3),
        ("jpeg.jpg", 3),
        ("monitor.png", 3),
        ("png.png", 3),
        ("see-through.png", 4),
        ("tiff.tif", 3),
        ("webp.webp", 3),
    ] {
        let output = converto(&folder.path(original));
        assert_eq!(output.status.code(), Some(0), "{original}: {output:?}");

        let (name, _) = original.split_once('.').unwrap();
        let result = folder.path(&format!("{name} (converted).jxl"));
        let described = read(Command::new("jxlinfo").arg(&result));
        assert!(described.contains("lossy"), "{original}: {described}");
        assert!(names_srgb_curve(&described), "{original}: {described}");
        assert_eq!(metadata(&result, "exif"), exif(1), "{original}");
        let xmp = metadata(&result, "xmp");
        if name == "tiff" {
            let caption = iptc::expected(&[(iptc::DC, "description", &["A kite"])]);
            assert_eq!(iptc::properties(&xmp), caption, "{original}");
        } else {
            assert_eq!(xmp, XMP, "{original}");
        }

        for (number, levels) in Patches::from_result(&result, u16::MAX)
            .into_iter()
            .enumerate()
        {
            assert_eq!(levels.len(), channels, "{original}");
            if let Some(alpha) = levels.get(3) {
                assert_eq!(*alpha, f64::from(Patches::ALPHAS[number]), "{original}");
            }
            for (channel, level) in levels.iter().take(3).enumerate() {
                let channel = if name.starts_with("grey") { 0 } else { channel };
                let original_level = Patches::COLOURS[number][channel];
                // Lossy encoding moves a dark level that's beside bright ones.
                if original_level < 32 {
                    continue;
                }
                let shown = shown(&GAMMA_OF_HALF, original_level);
                assert!(
                    (level - shown).abs() <= 2.0,
                    "{original}: {number} {levels:?}"
                );
            }
        }
    }
}

/// By number in a PNG, or in a profile.
#[test]
fn a_photo_with_a_video_curve_looks_the_same_as_a_jpeg_xl() {
    const PAL: [u32; 8] = [31270, 32900, 64000, 33000, 29000, 60000, 15000, 6000];

    let folder = Folder::new();
    let tagged = folder.profile("RGB_D65_SRG_Rel_709");
    let mut untagged = folder.profile("RGB_D65_DCI_Rel_709");
    leave_out_numbers(&mut untagged);
    let long = with_long_curve(untagged.clone());
    let [long, tagged, untagged] = [&long, &tagged, &untagged].map(|it| png_profile(it));
    let gamma_of_pal = 35_714_u32.to_be_bytes();
    let pal = points(PAL);
    let old_dvd = &[
        (&b"cICP"[..], &[5, 5, 0, 1][..]),
        (b"cHRM", &pal),
        (b"gAMA", &gamma_of_pal),
    ];
    for (name, channels, largest, chunks, curve) in [
        (
            "hd",
            3,
            255,
            &[(&b"cICP"[..], &[1, 1, 0, 1][..])][..],
            GAMMA_OF_2_4,
        ),
        (
            "hd, deep, and see-through",
            4,
            u16::MAX,
            &[(b"cICP", &[1, 1, 0, 1])],
            GAMMA_OF_2_4,
        ),
        ("long profile", 3, 255, &[(b"iCCP", &long)], TRUE_CURVE),
        ("old dvd", 3, 255, old_dvd, GAMMA_OF_2_8),
        ("profile", 3, 255, &[(b"iCCP", &untagged)], GAMMA_OF_2_4),
        (
            "tagged profile",
            3,
            255,
            &[(b"iCCP", &tagged)],
            GAMMA_OF_2_4,
        ),
        (
            "ultra-hd",
            3,
            u16::MAX,
            &[(b"cICP", &[9, 14, 0, 1])],
            GAMMA_OF_2_4,
        ),
    ] {
        let exif = exif(6);
        let mut all = vec![(&b"eXIf"[..], &exif[..])];
        all.extend(chunks);
        let patches = Patches {
            channels,
            largest,
            name,
            noisy_rows: 8,
        };
        let output = converto(&patches.png(&folder, &all));
        assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");

        let result = folder.path(&format!("{name} (converted).jxl"));
        let described = read(Command::new("jxlinfo").arg(&result));
        assert!(described.contains("lossy"), "{name}: {described}");
        assert!(names_srgb_curve(&described), "{name}: {described}");
        for (number, levels) in Patches::from_result(&result, u16::MAX)
            .into_iter()
            .enumerate()
        {
            if let Some(alpha) = levels.get(3) {
                assert_eq!(*alpha, f64::from(Patches::ALPHAS[number]), "{name}");
            }
            for (channel, level) in levels.iter().take(3).enumerate() {
                let original = Patches::COLOURS[number][channel];
                // Lossy encoding moves a dark level that's beside bright ones.
                if original < 32 {
                    continue;
                }
                assert!(
                    (level - shown(&curve, original)).abs() <= 2.0,
                    "{name}: {number} {levels:?}"
                );
            }
        }
    }
}

#[test]
fn a_photo_whose_profile_macos_draws_black_in_a_lossy_jpeg_xl_becomes_a_lossless_one() {
    /// The gamma, scale, offset, slope of the straight part, and where that ends, in 65,536ths.
    const PURE_GAMMA_OF_1_2: [u32; 5] = [0x1_3333, 0x1_0000, 0, 0, 0];
    const WITH_STRAIGHT_PART: &[u8] = b"para\0\0\0\0\0\x03\0\0";

    let folder = Folder::new();
    let mut profile = folder.profile("RGB_D65_DCI_Rel_SRG");
    let position = |wanted: &[u8]| {
        let mut parts = profile.windows(wanted.len());
        parts.position(|part| part == wanted).unwrap()
    };
    let curve = position(WITH_STRAIGHT_PART);
    let pure_gamma = PURE_GAMMA_OF_1_2.map(u32::to_be_bytes);
    profile[curve + WITH_STRAIGHT_PART.len()..][..20].copy_from_slice(pure_gamma.as_flattened());
    leave_out_numbers(&mut profile);
    // `cjxl` keeps only a profile whose primary colours, here before the curve, don't quite add up.
    profile[curve - 1] ^= 0x40;
    let patches = Patches {
        channels: 3,
        largest: 255,
        name: "photo",
        noisy_rows: 8,
    };
    let png = patches.png(&folder, &[(b"iCCP", &png_profile(&profile))]);

    assert_eq!(converto(&png).status.code(), Some(0));

    let result = folder.path("photo (converted).jxl");
    let described = read(Command::new("jxlinfo").arg(&result));
    assert!(described.contains("lossless"), "{described}");
}

/// EXIF data with a white of D65, some primary colours in hundredths, and a gamma in tenths.
fn exif_with_colours(primaries: [u32; 6], gamma: u32) -> Vec<u8> {
    let fractions = |numbers: &[u32], below: u32| {
        let numbers = numbers.iter().flat_map(|&above| [above, below]);
        numbers.flat_map(u32::to_be_bytes).collect::<Vec<_>>()
    };
    [
        &b"MM\0*\0\0\0\x08\0\x03\
            \x01\x3E\0\x05\0\0\0\x02\0\0\0\x44\
            \x01\x3F\0\x05\0\0\0\x06\0\0\0\x54\
            \x87\x69\0\x04\0\0\0\x01\0\0\0\x32\
            \0\0\0\0\
            \0\x01\
            \xA5\0\0\x05\0\0\0\x01\0\0\0\x84\
            \0\0\0\0"[..],
        &fractions(&[313, 329], 1000),
        &fractions(&primaries, 100),
        &fractions(&[gamma], 10),
    ]
    .concat()
}

fn exif_segment(tiff: &[u8]) -> Vec<u8> {
    jpeg_segment(0xE1, &[b"Exif\0\0", tiff])
}

/// macOS draws a JPEG like that in those colours, but no JPEG XL or WebP.
#[test]
fn a_jpeg_with_adobe_rgb_only_in_its_exif_data_keeps_its_colours() {
    /// In 65,536ths, as an ICC profile gives green.
    const GREEN: [i32; 3] = [0x348D, 0xA02C, 0x0F95];
    const ROUNDING: u32 = 16;

    let folder = Folder::new();
    let original = folder.jpeg("2", "photo.jpg");
    let exif = exif_with_colours([64, 33, 21, 71, 15, 6], 22);
    insert_after_start(&original, &exif_segment(&exif));

    for format in ["jxl", "jxl-lossless", "webp"] {
        let output = converto_to(format, &original);
        assert_eq!(output.status.code(), Some(0), "{format}: {output:?}");

        let (extension, _) = format.split_once('-').unwrap_or((format, ""));
        let result = folder.path(&format!("photo (converted).{extension}"));
        let profile = metadata(&result, "icc");
        let mut names = profile.windows(4);
        let green = names.position(|name| name == b"gXYZ").unwrap();
        let start = u32::from_be_bytes(*profile[green + 4..].first_chunk().unwrap()) as usize;
        let (numbers, _) = profile[start + 8..][..12].as_chunks();
        for (number, expected) in numbers.iter().zip(GREEN) {
            let difference = i32::from_be_bytes(*number).abs_diff(expected);
            assert!(difference <= ROUNDING, "{format}: {numbers:?}");
        }
        if format == "jxl-lossless" {
            let restored = folder.path("restored.jpg");
            tool("djxl", &["--quiet", result.to_str().unwrap()], &restored);
            assert!(fs::read(restored).unwrap() == fs::read(&original).unwrap());
        }
        fs::remove_file(result).unwrap();
    }
}

#[test]
fn a_jpeg_with_other_colours_in_its_metadata_is_skipped() {
    const IN_XMP: &str = "xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\" \
        xmlns:exifEX=\"http://cipa.jp/exif/1.0/\" exifEX:Gamma=\"22/10\">\
        <tiff:WhitePoint><rdf:Seq><rdf:li>313/1000</rdf:li><rdf:li>329/1000</rdf:li></rdf:Seq>\
        </tiff:WhitePoint><tiff:PrimaryChromaticities><rdf:Seq><rdf:li>64/100</rdf:li>\
        <rdf:li>33/100</rdf:li><rdf:li>21/100</rdf:li><rdf:li>71/100</rdf:li>\
        <rdf:li>15/100</rdf:li><rdf:li>6/100</rdf:li></rdf:Seq></tiff:PrimaryChromaticities>\
        </rdf:Description>";

    let folder = Folder::new();
    let display_p3 = exif_segment(&exif_with_colours([68, 32, 26, 69, 15, 6], 22));
    let gamma_of_1_8 = exif_segment(&exif_with_colours([64, 33, 30, 60, 15, 6], 18));
    let grey_profile = profile_segment(&folder.profile("Gra_D65_Rel_709"));
    for (name, segment) in [
        ("display-p3.jpg", display_p3),
        ("gamma.jpg", gamma_of_1_8),
        ("grey-profile.jpg", grey_profile),
        ("xmp.jpg", xmp_segment(IN_XMP)),
    ] {
        insert_after_start(&folder.jpeg("2", name), &segment);
        for format in ["jxl", "jxl-lossless", "webp"] {
            assert_skipped(&folder, name, format, "the chosen format can't store");
        }
    }

    let args = ["-frames:v", "1", "-pix_fmt", "gray"];
    let png = folder.generate(DETAILED, &args, "grey.png");
    let [jxl, grey] = ["grey.jxl", "grey.jpg"].map(|name| folder.path(name));
    let args = ["--quiet", "-x", "color_space=Gra_D65_Rel_709"];
    let args = [&args[..], &[png.to_str().unwrap()]].concat();
    tool("cjxl", &args, &jxl);
    // `djxl` gives it a grey profile.
    tool("djxl", &["--quiet", jxl.to_str().unwrap()], &grey);
    let output = converto(&grey);
    assert!(text(&output.stdout).contains("became"), "{output:?}");

    // macOS ignores a profile for RGB beside grey.
    let mut plain = fs::read(&grey).unwrap();
    remove_segment(&mut plain, [0xFF, 0xE2]);
    let profile_without_numbers = |colours: &str| {
        let mut profile = folder.profile(colours);
        leave_out_numbers(&mut profile);
        profile
    };
    let usual = profile_without_numbers("RGB_D65_DCI_Rel_SRG");
    for (name, profile) in [
        ("grey as rgb.jpg", usual.clone()),
        ("grey as chrome writes it.jpg", with_long_curve(usual)),
        (
            "grey as brighter rgb.jpg",
            profile_without_numbers("RGB_D65_SRG_Rel_Lin"),
        ),
    ] {
        let jpeg = folder.path(name);
        fs::write(&jpeg, &plain).unwrap();
        insert_after_start(&jpeg, &profile_segment(&profile));
    }
    for format in ["jxl", "jxl-lossless", "webp"] {
        let reason = "the chosen format can't store";
        assert_skipped(&folder, "grey as brighter rgb.jpg", format, reason);
    }
    for name in ["grey as chrome writes it.jpg", "grey as rgb.jpg"] {
        let output = converto(&folder.path(name));
        assert!(text(&output.stdout).contains("became"), "{output:?}");
    }
}

/// Puts a small table in a profile, under each new name in place of the tag with the old one.
fn with_table(mut profile: Vec<u8>, replacements: &[(&[u8; 4], &[u8; 4])]) -> Vec<u8> {
    const START_OF_TABLE: &[u8] = b"mft2\0\0\0\0\x03\x03\x02\0";
    const IDENTITY: [u32; 9] = [0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x1_0000];
    const ENTRIES: &[u8] = &[0, 3, 0, 2];
    /// In two straight parts, because `cjxl` has names for more usual ones.
    const CURVE: [u8; 6] = [0, 0, 0x20, 0, 0xFF, 0xFF];
    const LINES: &[u8] = &[0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF];
    /// What red, green, and blue add to a colour.
    const PRIMARIES: [[u16; 3]; 3] = [
        [0x37D0, 0x1C7A, 0x01C8],
        [0x3150, 0x5BC0, 0x0C6E],
        [0x1250, 0x07C2, 0x5B68],
    ];

    let corners = (0..8).flat_map(|corner| {
        let lit = move |primary: &usize| corner >> (2 - primary) & 1 == 1;
        [0, 1, 2].map(|part| {
            let lit = (0..3).filter(lit);
            lit.map(|primary| PRIMARIES[primary][part]).sum::<u16>()
        })
    });
    let corners: Vec<_> = corners.flat_map(u16::to_be_bytes).collect();
    let identity = IDENTITY.map(u32::to_be_bytes);
    let identity = identity.as_flattened();
    let table = [
        START_OF_TABLE,
        identity,
        ENTRIES,
        &CURVE.repeat(3),
        &corners,
        LINES,
    ]
    .concat();
    let place = [profile.len(), table.len()].map(|number| u32::try_from(number).unwrap());
    for (old, new) in replacements {
        let entry = [&new[..], place.map(u32::to_be_bytes).as_flattened()].concat();
        let mut names = profile.windows(4);
        let start = names.position(|name| name == *old).unwrap();
        profile[start..][..entry.len()].copy_from_slice(&entry);
    }
    profile.extend(table);
    // `libpng` refuses any other length.
    profile.resize(profile.len().next_multiple_of(4), 0);
    let length = u32::try_from(profile.len()).unwrap().to_be_bytes();
    profile[..4].copy_from_slice(&length);
    profile
}

/// macOS draws a lossy JPEG XL that keeps a profile like that in other colours.
#[test]
fn a_photo_whose_profile_is_made_of_tables_never_becomes_a_lossy_jpeg_xl() {
    /// Of sRGB's curve, in 65,536ths.
    const EXPONENT: [u8; 4] = [0, 2, 0x66, 0x66];

    let folder = Folder::new();
    let mut profile = folder.profile("RGB_D65_SRG_Rel_SRG");
    leave_out_numbers(&mut profile);
    let mut scanner = profile.clone();
    scanner[CLASS].copy_from_slice(b"scnr");
    // `cjxl` would describe a more usual curve by name, and leave out the profile.
    let mut unusual = profile.clone();
    let mut numbers = unusual.windows(4);
    let exponent = numbers.position(|number| number == EXPONENT).unwrap();
    unusual[exponent..][..4].copy_from_slice(&[0, 1, 0x80, 0]);

    for (name, profile) in [
        (
            "curves too",
            with_table(profile.clone(), &[(b"cprt", b"A2B0")]),
        ),
        ("only back", with_table(unusual, &[(b"cprt", b"B2A0")])),
        ("scanner", with_table(scanner, &[(b"rTRC", b"A2B0")])),
        (
            "screen",
            with_table(profile, &[(b"rTRC", b"A2B0"), (b"gTRC", b"B2A0")]),
        ),
    ] {
        let jpeg = folder.jpeg("2", &format!("{name}.jpg"));
        insert_after_start(&jpeg, &profile_segment(&profile));

        let output = converto(&jpeg);
        assert_eq!(output.status.code(), Some(0), "{name}: {output:?}");

        let result = folder.path(&format!("{name} (converted).jxl"));
        let described = read(Command::new("jxlinfo").arg(&result));
        assert!(described.contains("lossless"), "{name}: {described}");
    }
}

/// Only the colours of a JPEG XL whose primary colours have no name are drawn in the same way.
#[test]
fn a_png_with_a_profile_whose_dark_levels_macos_lightens_keeps_its_gamma() {
    let folder = Folder::new();
    for (name, colours, channels, is_lossy) in [
        ("grey", "Gra_D65_Rel_g0.41667", 1, true),
        ("wide", "RGB_D65_DCI_Rel_g0.41667", 3, false),
    ] {
        let profile = folder.profile(colours);
        let patches = Patches {
            channels,
            largest: 255,
            name,
            noisy_rows: 8,
        };
        let png = patches.png(&folder, &[(b"iCCP", &png_profile(&profile))]);
        assert_eq!(converto(&png).status.code(), Some(0), "{name}");

        let result = folder.path(&format!("{name} (converted).jxl"));
        let described = read(Command::new("jxlinfo").arg(&result));
        assert_eq!(described.contains("lossy"), is_lossy, "{described}");
        assert!(!names_srgb_curve(&described), "{described}");
    }
}

/// macOS shows nothing of a grey JPEG XL with transparency.
#[test]
fn a_grey_png_with_transparency_becomes_a_jpeg_xl_with_colours() {
    /// As an ICC profile holds it.
    const CURVE_OF_GAMMA_OF_HALF: &[u8] = b"para\0\0\0\0\0\0\0\0\0\x02\0\0";
    const QUARTER_TURN: u8 = 6;

    let folder = Folder::new();
    let mut profile = folder.profile("Gra_D65_Rel_g0.5");
    profile[CLASS].copy_from_slice(b"prtr");
    let profile = png_profile(&profile);

    let exif = exif(QUARTER_TURN);
    let clear = &[0, 200][..];
    let clear_and_deep = &[200, 200][..];
    for (name, channels, largest, more) in [
        ("clear level", 1, 255, Some((&b"tRNS"[..], clear))),
        (
            "clear level, deep",
            1,
            u16::MAX,
            Some((b"tRNS", clear_and_deep)),
        ),
        ("deep", 2, u16::MAX, None),
        ("fewer bits named", 2, 255, Some((b"sBIT", &[5, 5]))),
        ("plain", 2, 255, None),
        ("profile", 2, 255, Some((b"iCCP", &profile))),
    ] {
        let has_clear_patch = channels == 1;
        let patches = Patches {
            channels,
            largest,
            name,
            noisy_rows: 0,
        };
        let mut chunks = vec![(&b"eXIf"[..], &exif[..])];
        chunks.extend(more);
        let png = patches.png(&folder, &chunks);
        for format in ["jxl", "jxl-lossless"] {
            let route = format!("{name} to {format}");
            let output = converto_to(format, &png);
            assert_eq!(output.status.code(), Some(0), "{route}: {output:?}");

            let result = folder.path(&format!("{name} (converted).jxl"));
            let described = read(Command::new("jxlinfo").arg(&result));
            assert!(described.contains("RGB+Alpha"), "{route}: {described}");

            if name == "profile" {
                let profile = metadata(&result, "icc");
                // macOS opens no picture with a printer's profile for RGB.
                assert_eq!(&profile[CLASS], b"mntr", "{route}");
                let mut parts = profile.windows(CURVE_OF_GAMMA_OF_HALF.len());
                assert!(parts.any(|part| part == CURVE_OF_GAMMA_OF_HALF), "{route}");
            }

            let tolerance = if format == "jxl" { 1.0 } else { 0.0 };
            let results = Patches::from_result(&result, largest);
            for (number, levels) in results.into_iter().enumerate() {
                let original = f64::from(Patches::COLOURS[number][0]);
                let alpha = match number {
                    _ if !has_clear_patch => Patches::ALPHAS[number],
                    0 => 0,
                    _ => 255,
                };
                assert_eq!(levels[3], f64::from(alpha), "{route}: {number} {levels:?}");
                if alpha == 0 && format == "jxl" {
                    continue;
                }
                for channel in &levels[..3] {
                    assert!(
                        (channel - original).abs() <= tolerance,
                        "{route}: {number} {levels:?}"
                    );
                }
            }
            fs::remove_file(result).unwrap();
        }
    }
}

fn remove_segment(jpeg: &mut Vec<u8>, marker: [u8; 2]) {
    let start = jpeg.windows(2).position(|bytes| bytes == marker).unwrap();
    let length = u16::from_be_bytes([jpeg[start + 2], jpeg[start + 3]]);
    jpeg.drain(start..start + 2 + usize::from(length));
}

/// macOS draws the last column or row of a grey JPEG XL as black if there's an odd number of them, and no
/// more than 8 bits a channel.
#[test]
fn a_grey_picture_with_an_odd_side_gets_no_black_edge_on_macos() {
    const PROFILE_MARKER: [u8; 2] = [0xFF, 0xE2];

    let folder = Folder::new();
    let picture = |size: &str, pixels: &str, name: &str| {
        let source = format!("gradients=s={size}:c0=0x707070:c1=0xD0D0D0:seed=7");
        // Not compressed, so that any result is smaller.
        let compression = if Path::new(name).extension().unwrap() == "tif" {
            ["-compression_algo", "raw"]
        } else {
            ["-compression_level", "0"]
        };
        let args = ["-frames:v", "1", "-f", "image2", "-pix_fmt", pixels];
        folder.generate(&source, &[&args[..], &compression].concat(), name)
    };
    picture("201x101", "gray", "both.png");
    picture("201x101", "gray16be", "deep.png");
    picture("200x100", "gray", "even.png");
    picture("200x101", "gray", "height.png");
    picture("401x301", "gray", "larger.png");
    picture("201x101", "gray", "scan.tif");
    picture("201x100", "gray", "width.png");
    let [encoded, jpeg] = ["encoded.jxl", "profile.jpg"].map(|name| folder.path(name));
    // `sips` draws a larger one properly on most Macs, but Safari doesn't.
    let small = picture("201x199", "gray", "small.png");
    tool("cjxl", &["--quiet", small.to_str().unwrap()], &encoded);
    tool("djxl", &["--quiet", encoded.to_str().unwrap()], &jpeg);
    let mut bytes = fs::read(&jpeg).unwrap();
    remove_segment(&mut bytes, PROFILE_MARKER);
    fs::write(folder.path("photo.jpg"), bytes).unwrap();

    for (name, is_kept_grey) in [
        ("both.png", false),
        ("deep.png", true),
        ("even.png", true),
        ("height.png", false),
        ("larger.png", false),
        ("photo.jpg", false),
        ("profile.jpg", false),
        ("scan.tif", false),
        ("width.png", false),
    ] {
        let original = folder.path(name);
        let expected = Decoded::by_ffmpeg(&original);
        for format in ["jxl", "jxl-lossless"] {
            let route = format!("{name} to {format}");
            let output = converto_to(format, &original);
            assert_eq!(output.status.code(), Some(0), "{route}: {output:?}");

            let stem = original.file_stem().unwrap().to_str().unwrap();
            let result = folder.path(&format!("{stem} (converted).jxl"));
            let described = read(Command::new("jxlinfo").arg(&result));
            let is_repacked = described.contains("JPEG bitstream reconstruction");
            assert_eq!(
                is_repacked,
                name.ends_with("jpg") && format == "jxl-lossless",
                "{route}: {described}"
            );
            let is_grey = described.contains("Grayscale");
            assert_eq!(is_grey, is_kept_grey || is_repacked, "{route}: {described}");

            let result = result.to_str().unwrap();
            let mut drawings = vec![("djxl", vec!["--quiet", result], "drawn.pam")];
            if cfg!(target_os = "macos") {
                let args = vec!["-s", "format", "png", result, "--out"];
                drawings.push(("sips", args, "drawn.png"));
            }
            for (viewer, args, drawn) in drawings {
                let drawn = folder.path(drawn);
                report(viewer, &args, &drawn);
                let drawn = Decoded::by_ffmpeg(&drawn);
                assert_eq!(drawn.size(), expected.size(), "{route} by {viewer}");
                let mut pairs = drawn.pixels.iter().zip(&expected.pixels);
                let tolerance = if format == "jxl" || is_repacked {
                    24
                } else {
                    0
                };
                assert!(
                    pairs.all(|(drawn, expected)| drawn.abs_diff(*expected) <= tolerance),
                    "{route} by {viewer}"
                );
            }

            if is_repacked && name == "photo.jpg" {
                let output = converto_to("webp", Path::new(result));
                assert!(text(&output.stdout).contains("became"), "{output:?}");
            }
            fs::remove_file(result).unwrap();
        }
    }
}

#[test]
fn a_lossless_grey_jpeg_xl_with_transparency_becomes_a_lossy_one_with_colours() {
    let folder = Folder::new();
    let picture = format!("{DETAILED},format=rgba,colorchannelmixer=aa=0.5,format=ya8");
    let png = folder.generate(&picture, &["-frames:v", "1"], "photo.png");
    let original = folder.path("photo.jxl");
    let args = ["--quiet", "-d", "0", png.to_str().unwrap()];
    tool("cjxl", &args, &original);

    let output = converto(&original);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let result = folder.path("photo.jxl (converted).jxl");
    let described = read(Command::new("jxlinfo").arg(result));
    assert!(described.contains("RGB+Alpha"), "{described} {output:?}");
}

#[test]
fn a_png_with_a_gamma_is_skipped_only_if_macos_would_misread_it_even_so() {
    const LOWEST_READ_AS_SRGB: u32 = 45_445;
    const SRGB: [u32; 8] = [31270, 32900, 64000, 33000, 30000, 60000, 15000, 6000];
    let with = |index: usize, coordinate: u32| {
        let mut coordinates = DISPLAY_P3;
        coordinates[index] = coordinate;
        coordinates
    };
    let folder = Folder::new();
    for (name, gamma, coordinates) in [
        ("almost wide.png", 45_455, with(5, 68_900)),
        ("old mac.png", 55_556, DISPLAY_P3),
        ("impossible.png", 45_455, [0; 8]),
        ("print.png", 45_455, with(0, 34_570)),
        ("print from an old mac.png", 55_556, with(0, 34_570)),
        ("rounded.png", 45_455, with(2, 67_999)),
        ("srgb.png", LOWEST_READ_AS_SRGB, SRGB),
    ] {
        let png = folder.png(DETAILED, name);
        insert_png_chunk(&png, b"gAMA", &u32::to_be_bytes(gamma));
        insert_png_chunk(&png, b"cHRM", &points(coordinates));
    }

    let coordinates = "unusual primary colours or white";
    assert_skipped(&folder, "almost wide.png", "jxl", coordinates);
    assert_skipped(&folder, "impossible.png", "jxl", coordinates);
    assert_skipped(&folder, "print.png", "jxl", coordinates);
    assert_skipped(&folder, "print from an old mac.png", "jxl", coordinates);
    assert_skipped(&folder, "print.png", "jxl-lossless", coordinates);
    assert_skipped(&folder, "rounded.png", "jxl-lossless", "brightness curve");
    for (name, format) in [
        ("old mac.png", "jxl-lossless"),
        ("rounded.png", "jxl"),
        ("srgb.png", "jxl-lossless"),
    ] {
        let output = converto_to(format, &folder.path(name));
        assert!(text(&output.stdout).contains("became"), "{output:?}");
    }
}

#[test]
fn a_png_described_by_numbers_is_skipped_if_macos_ignores_them_and_would_draw_it_differently() {
    const NTSC: [u32; 8] = [31000, 31600, 67000, 33000, 21000, 71000, 14000, 8000];

    let folder = Folder::new();
    let gamma = 50_000_u32.to_be_bytes();
    let gamma_of_ntsc = 45_455_u32.to_be_bytes();
    let ntsc = points(NTSC);
    for (name, is_grey, chunks) in [
        ("dvd.png", false, &[(&b"cICP"[..], &[6, 6, 0, 1][..])][..]),
        ("grey hd.png", true, &[(b"cICP", &[1, 1, 0, 1])]),
        ("grey.png", true, &[(b"cICP", &[1, 13, 0, 1])]),
        ("grey hdr.png", true, &[(b"cICP", PQ)]),
        (
            "grey with a gamma.png",
            true,
            &[(b"cICP", &[1, 6, 0, 1]), (b"gAMA", &gamma)],
        ),
        (
            "grey with an unused gamma.png",
            true,
            &[(b"cICP", &[1, 13, 0, 1]), (b"gAMA", &gamma)],
        ),
        (
            "see-through grey hd.png",
            true,
            &[(b"cICP", &[1, 1, 0, 1]), (b"tRNS", &[0, 0])],
        ),
        ("hd.png", false, &[(b"cICP", &[1, 1, 0, 1])]),
        ("hdr as on a dvd.png", false, &[(b"cICP", &[5, 16, 0, 1])]),
        ("like srgb.png", false, &[(b"cICP", &[1, 6, 0, 1])]),
        (
            "like srgb with a gamma.png",
            false,
            &[(b"cICP", &[1, 6, 0, 1]), (b"gAMA", &gamma)],
        ),
        ("no primaries.png", false, &[(b"cICP", &[2, 1, 0, 1])]),
        (
            "described twice.png",
            false,
            &[
                (b"cICP", &[4, 4, 0, 1]),
                (b"cHRM", &ntsc),
                (b"gAMA", &gamma_of_ntsc),
            ],
        ),
        ("old tv.png", false, &[(b"cICP", &[1, 4, 0, 1])]),
    ] {
        let format = if is_grey { "gray" } else { "rgb24" };
        let args = ["-frames:v", "1", "-pix_fmt", format];
        let png = folder.generate(DETAILED, &args, name);
        for (kind, contents) in chunks {
            insert_png_chunk(&png, kind, contents);
        }
    }

    for name in [
        "dvd.png",
        "grey hd.png",
        "grey hdr.png",
        "grey with a gamma.png",
        "hdr as on a dvd.png",
        "like srgb with a gamma.png",
        "old tv.png",
    ] {
        for format in ["jxl", "jxl-lossless"] {
            assert_skipped(&folder, name, format, "macOS ignores");
        }
    }
    assert_skipped(&folder, "hd.png", "jxl-lossless", "brightness curve");
    for (name, format) in [
        ("described twice.png", "jxl-lossless"),
        ("grey.png", "jxl-lossless"),
        ("grey with an unused gamma.png", "jxl-lossless"),
        ("hd.png", "jxl"),
        ("like srgb.png", "jxl-lossless"),
        ("no primaries.png", "jxl-lossless"),
        ("see-through grey hd.png", "jxl-lossless"),
    ] {
        let output = converto_to(format, &folder.path(name));
        assert!(text(&output.stdout).contains("became"), "{output:?}");
    }
}

#[test]
fn a_photo_whose_profile_macos_refuses_in_a_jpeg_xl_is_skipped() {
    const UNSPECIFIED: [u8; 2] = [2, 2];

    let folder = Folder::new();
    let mut profile = folder.profile("RGB_D65_SRG_Rel_709");
    let mut parts = profile.windows(8);
    let numbers = parts.position(|part| part == b"cicp\0\0\0\0").unwrap() + 8;
    profile[numbers..][..2].copy_from_slice(&UNSPECIFIED);
    let jpeg = folder.jpeg("2", "photo.jpg");
    insert_after_start(&jpeg, &profile_segment(&profile));
    insert_png_chunk(
        &folder.png(DETAILED, "picture.png"),
        b"iCCP",
        &png_profile(&profile),
    );

    for name in ["photo.jpg", "picture.png"] {
        for format in ["jxl", "jxl-lossless"] {
            assert_skipped(&folder, name, format, "macOS may not open");
        }
    }

    let mut profile = folder.profile("RGB_D65_SRG_Rel_SRG");
    leave_out_numbers(&mut profile);
    let mut names = profile.windows(4);
    let length_of_curve = names.position(|name| name == b"rTRC").unwrap() + 8;
    profile[length_of_curve..][..4].copy_from_slice(&4_u32.to_be_bytes());
    let jpeg = folder.jpeg("2", "without-curve.jpg");
    insert_after_start(&jpeg, &profile_segment(&profile));
    let name = "without-curve.jpg";
    assert_skipped(&folder, name, "jxl-lossless", "macOS may not open");
}

#[test]
fn a_photo_with_a_printers_profile_that_macos_refuses_in_a_jpeg_xl_can_only_become_a_webp() {
    const REASON: &str = "macOS may not open";

    let folder = Folder::new();
    let mut profile = folder.profile("RGB_D65_SRG_Rel_SRG");
    leave_out_numbers(&mut profile);
    profile[CLASS].copy_from_slice(b"prtr");
    let tables = [(b"rTRC", b"A2B0"), (b"gTRC", b"B2A0"), (b"bTRC", b"gamt")];
    let with_tables = with_table(profile.clone(), &tables);
    for (name, profile) in [("curves", &profile), ("tables", &with_tables)] {
        let jpeg = folder.jpeg("2", &format!("{name}.jpg"));
        insert_after_start(&jpeg, &profile_segment(profile));
        let png = folder.png(DETAILED, &format!("{name}.png"));
        insert_png_chunk(&png, b"iCCP", &png_profile(profile));
    }

    let png = folder.path("curves.png");
    folder.heic(&[], &[&png], "curves.heic");
    let args = ["-quiet", "-lossless", "-metadata", "icc"];
    let args = [&args[..], &[png.to_str().unwrap(), "-o"]].concat();
    tool("cwebp", &args, &folder.path("curves.webp"));

    for name in [
        "curves.heic",
        "curves.jpg",
        "curves.png",
        "curves.webp",
        "tables.jpg",
        "tables.png",
    ] {
        for format in ["jxl", "jxl-lossless"] {
            assert_skipped(&folder, name, format, REASON);
        }
    }
    for name in ["curves.jpg", "curves.png", "tables.png"] {
        let output = converto_to("webp", &folder.path(name));
        assert!(text(&output.stdout).contains("became"), "{output:?}");
    }
}

#[test]
fn a_photo_whose_profile_is_cut_short_is_skipped() {
    const FORMATS: [&str; 3] = ["jxl", "jxl-lossless", "webp"];

    let folder = Folder::new();
    let whole = folder.profile("RGB_D65_DCI_Rel_SRG");
    let cut = &whole[..whole.len() - 10];
    let mut names = whole.windows(4);
    let place_of_copyright = names.position(|name| name == b"cprt").unwrap() + 4;
    let mut with_tag_past_end = whole.clone();
    with_tag_past_end[place_of_copyright..][..4].copy_from_slice(&1_000_000_u32.to_be_bytes());
    let (first, second) = whole.split_at(whole.len() / 2);
    let part =
        |number: u8, part: &[u8]| jpeg_segment(0xE2, &[b"ICC_PROFILE\0", &[number, 2], part]);
    let jpeg = |name: &str, segments: &[u8]| {
        let jpeg = folder.jpeg("2", name);
        insert_after_start(&jpeg, segments);
        jpeg
    };

    let cut_jpeg = jpeg("cut.jpg", &profile_segment(cut));
    jpeg("half.jpg", &part(1, first));
    jpeg("past-end.jpg", &profile_segment(&with_tag_past_end));
    let args = ["-quiet", "-lossless", "-metadata", "icc"];
    let args = [&args[..], &[cut_jpeg.to_str().unwrap(), "-o"]].concat();
    tool("cwebp", &args, &folder.path("cut.webp"));
    jpeg("twice.jpg", &profile_segment(&whole).repeat(2));
    let whole_jpeg = jpeg("whole.jpg", &profile_segment(&whole));
    let heic = folder.heic(&[], &[&whole_jpeg], "past-end.heic");
    replace(&heic, &whole, &with_tag_past_end);
    jpeg(
        "spare-bytes.jpg",
        &profile_segment(&[&whole[..], &[0; 50]].concat()),
    );
    jpeg("two-parts.jpg", &[part(1, first), part(2, second)].concat());

    for format in FORMATS {
        for name in ["cut.jpg", "half.jpg", "past-end.jpg", "twice.jpg"] {
            assert_skipped(&folder, name, format, "damaged");
        }
        assert_skipped(
            &folder,
            "past-end.heic",
            format,
            "would change how it looks",
        );
    }
    for format in ["jxl", "jxl-lossless"] {
        assert_skipped(&folder, "cut.webp", format, "damaged");
    }
    for name in ["spare-bytes.jpg", "two-parts.jpg"] {
        let output = converto(&folder.path(name));
        assert!(text(&output.stdout).contains("became"), "{output:?}");
    }
}

#[test]
fn a_result_whose_gamma_was_not_converted_properly_fails() {
    const WITH_GAMMA: &str = "RGB_D65_DCI_Rel_g0.41667";

    let folder = Folder::new();
    let unmarked = folder.png(FLAT, "unmarked.png");
    let original = folder.path("photo.png");
    fs::copy(&unmarked, &original).unwrap();
    insert_png_chunk(&original, b"cHRM", &points(DISPLAY_P3));
    insert_png_chunk(&original, b"gAMA", &41_667_u32.to_be_bytes());
    let with_profile = |profile: &[u8], name: &str| {
        let args = ["-frames:v", "1", "-q:v", "2"];
        let jpeg = folder.generate(FLAT, &args, name);
        insert_after_start(&jpeg, &profile_segment(profile));
        jpeg
    };
    let profile = with_true_dark_levels(folder.profile(WITH_GAMMA));
    let has_profile = with_profile(&profile, "profile.jpg");
    let video_profile = folder.profile("RGB_D65_SRG_Rel_709");
    let has_video_profile = with_profile(&video_profile, "video profile.jpg");
    let darker = folder.png("testsrc2=size=320x240,eq=brightness=-0.1", "darker.png");
    insert_png_chunk(&darker, b"iCCP", &png_profile(&profile));
    let names = folder.names();

    let encode_again = |source: &Path, colours: &str, result: &Path| {
        let colours = format!("color_space={colours}");
        let source = source.to_str().unwrap();
        tool(
            "cjxl",
            &["--quiet", "-d", "0", "-x", &colours, source],
            result,
        );
    };
    let keep_the_gamma = |result: &Path| {
        encode_again(&unmarked, WITH_GAMMA, result);
    };
    let leave_the_pixels = |result: &Path| {
        encode_again(&unmarked, "DisplayP3", result);
    };
    let lose_the_primaries = |result: &Path| {
        let pixels = result.with_extension("ppm");
        tool("djxl", &["--quiet", result.to_str().unwrap()], &pixels);
        encode_again(&pixels, "sRGB", result);
        fs::remove_file(pixels).unwrap();
    };
    let description = |result: &Path| read(Command::new("jxlinfo").arg(result));
    let leave_the_pixels_of_a_profile = |result: &Path| {
        if names_srgb_curve(&description(result)) {
            leave_the_pixels(result);
        }
    };
    // The file that the pixels are converted from is lossless, but isn't the JPEG repacked.
    let convert_other_pixels = |result: &Path| {
        let described = description(result);
        if described.contains("lossless") && !described.contains("JPEG bitstream") {
            let darker = darker.to_str().unwrap();
            tool("cjxl", &["--quiet", "-d", "0", darker], result);
        }
    };

    for (mistake, original, damage) in [
        (
            "keep the gamma",
            &original,
            &keep_the_gamma as &(dyn Fn(&Path) + Sync),
        ),
        ("leave the pixels", &original, &leave_the_pixels),
        ("lose the primaries", &original, &lose_the_primaries),
        (
            "leave the pixels of a profile",
            &has_profile,
            &leave_the_pixels_of_a_profile,
        ),
        ("convert other pixels", &has_profile, &convert_other_pixels),
        (
            "leave the pixels of a video profile",
            &has_video_profile,
            &leave_the_pixels_of_a_profile,
        ),
        (
            "convert other pixels of a video profile",
            &has_video_profile,
            &convert_other_pixels,
        ),
    ] {
        let outcome = run_with(&DamagedAfterEncoding(damage), original).unwrap();

        assert!(
            matches!(
                outcome,
                Outcome::Failed(Failure::Check(FailedCheck::Colours))
            ),
            "{mistake}: {outcome:?}"
        );
        assert_eq!(folder.names(), names);
    }
}

#[test]
fn a_lossy_result_whose_pixels_changed_before_they_were_converted_fails() {
    let folder = Folder::new();
    let png = folder.png(DETAILED, "photo.png");
    insert_png_chunk(&png, b"cICP", &[1, 1, 0, 1]);
    let darker = folder.png(&format!("{DETAILED},eq=brightness=-0.1"), "darker.png");
    let names = folder.names();
    // The file that the pixels are converted from still has the original's curve.
    let change_the_pixels = |result: &Path| {
        let described = read(Command::new("jxlinfo").arg(result));
        if !names_srgb_curve(&described) {
            let args = ["--quiet", "-d", "0", darker.to_str().unwrap()];
            tool("cjxl", &args, result);
        }
    };

    let outcome = run_with(&DamagedAfterEncoding(change_the_pixels), &png).unwrap();

    assert!(
        matches!(
            outcome,
            Outcome::Failed(Failure::Check(FailedCheck::Colours))
        ),
        "{outcome:?}"
    );
    assert_eq!(folder.names(), names);
}

#[test]
fn a_damaged_png_fails_in_every_format() {
    const END_CHUNK: usize = 12;
    let folder = Folder::new();
    let whole = fs::read(folder.png(DETAILED, "checksum.png")).unwrap();
    let end_of_pixels = whole.len() - END_CHUNK;

    let mut wrong_checksum = whole.clone();
    wrong_checksum[end_of_pixels - 1] ^= 1;

    let transparent = folder.path("transparency.png");
    fs::write(&transparent, &whole).unwrap();
    insert_png_chunk(&transparent, b"tRNS", &[0; 6]);
    let mut lost_transparency = fs::read(&transparent).unwrap();
    lost_transparency[50] ^= 1;

    let mut missing_rows = whole.clone();
    let height = u32::from_be_bytes(whole[20..24].try_into().unwrap());
    missing_rows[20..24].copy_from_slice(&(height * 3 / 2).to_be_bytes());
    let checksum = png_checksum(&missing_rows[12..29]);
    missing_rows[29..33].copy_from_slice(&checksum);

    for (name, damaged) in [
        ("checksum.png", &wrong_checksum[..]),
        ("end.png", &whole[..whole.len() - 1]),
        ("rows.png", &missing_rows),
        ("transparency.png", &lost_transparency),
    ] {
        let original = folder.path(name);
        fs::write(&original, damaged).unwrap();

        for format in ["jxl", "jxl-lossless", "webp"] {
            let outcome = run_to(format, &Installed::default(), &original).unwrap();
            assert!(
                matches!(outcome, Outcome::Failed(Failure::Damaged)),
                "{name} to {format}: {outcome:?}"
            );
        }
    }
    assert_eq!(
        folder.names(),
        ["checksum.png", "end.png", "rows.png", "transparency.png"]
    );
}

#[test]
fn a_lossless_result_with_a_single_wrong_pixel_fails() {
    let folder = Folder::new();
    let png = folder.png(FLAT, "from-png.png");
    let webp = folder.path("from-webp.webp");
    let args = ["-quiet", "-z", "0", png.to_str().unwrap(), "-o"];
    tool("cwebp", &args, &webp);
    let one_step_off = "geq=r='r(X,Y)':g='g(X,Y)':b='abs(b(X,Y)-eq(X,9)*eq(Y,7))'";
    let picture = format!("movie={},format=gbrp,{one_step_off}", png.display());
    let wrong = folder.png(&picture, "wrong.png");
    let change_a_pixel = |result: &Path| {
        let described = read(Command::new("jxlinfo").arg(result));
        if described.contains("(possibly) lossless") {
            let args = ["--quiet", "-d", "0", wrong.to_str().unwrap()];
            tool("cjxl", &args, result);
        }
    };

    for (original, format) in [
        (&png, "jxl"),
        (&png, "jxl-lossless"),
        (&webp, "jxl-lossless"),
    ] {
        let outcome = run_to(format, &DamagedAfterEncoding(change_a_pixel), original).unwrap();

        assert!(
            matches!(
                outcome,
                Outcome::Failed(Failure::Check(FailedCheck::Pixels))
            ),
            "{original:?} to {format}: {outcome:?}"
        );
        assert_eq!(
            folder.names(),
            ["from-png.png", "from-webp.webp", "wrong.png"]
        );
    }
}

#[test]
fn photos_with_another_picture_or_a_video_inside_are_skipped_for_every_format() {
    const DISPARITY: u32 = 0x02_0002;
    const UNDEFINED: u32 = 0;

    let folder = Folder::new();
    let small = folder.generate("color=size=16x16", &["-frames:v", "1"], "small.jpg");
    let small = fs::read(small).unwrap();
    let clip = "testsrc2=duration=1:rate=5:size=64x64";
    let video = folder.generate(clip, &["-c:v", "mpeg4", "-threads", "1"], "clip.mp4");
    let video = fs::read(video).unwrap();

    let photo = |name: &str| folder.jpeg("2", name);
    let with_xmp = |name: &str, properties: &str| {
        insert_after_start(&photo(name), &xmp_segment(properties));
    };
    with_xmp("gain-map-by-version.jpg", "hdrgm:Version=\"1.0\"/>");
    with_xmp(
        "gain-map-in-a-list.jpg",
        "><Container:Item Item:Semantic=\"Primary\"/>\
         <Container:Item Item:Semantic=\"GainMap\"/></rdf:Description>",
    );
    with_xmp("depth-in-xmp.jpg", "GDepth:Mime=\"image/png\"/>");
    let after_pixels = photo("depth-after-pixels.jpg");
    let mut bytes = fs::read(&after_pixels).unwrap();
    let end_marker = bytes.len() - 2;
    let xmp = xmp_segment("GDepth:Mime=\"image/png\"/>");
    bytes.splice(end_marker..end_marker, xmp);
    fs::write(&after_pixels, bytes).unwrap();
    insert_after_start(
        &photo("gain-map-by-standard.jpg"),
        &jpeg_segment(0xE2, &[b"urn:iso:std:iso:ts:21496:-1\0\0\0\0\0"]),
    );
    for (name, marker, contents) in [
        ("thermal-from-dji.jpg", 0xE3, &b"\x1C\x20\x1D\x20pixels"[..]),
        ("thermal-from-flir.jpg", 0xE1, b"FLIR\0\x01\0\0pixels"),
        ("thermal-from-parrot.jpg", 0xE1, b"PARROT\0II*\0pixels"),
    ] {
        insert_after_start(&photo(name), &jpeg_segment(marker, &[contents]));
    }
    add_listed_picture(&photo("listed.jpg"), &small, UNDEFINED);
    add_listed_picture(&photo("depth.jpg"), &small, DISPARITY);
    append(&photo("unlisted.jpg"), &small);
    append(&photo("depth-at-end.jpg"), b"DualShot_DepthMap_1pixels");
    let beside_thumbnail = photo("beside-thumbnail.jpg");
    add_listed_picture(&beside_thumbnail, &small, LARGE_THUMBNAIL);
    append(&beside_thumbnail, &small);

    with_xmp("motion-attribute.jpg", "GCamera:MotionPhoto=\"1\"/>");
    with_xmp(
        "motion-element.jpg",
        "><Camera:MotionPhoto>1</Camera:MotionPhoto></rdf:Description>",
    );
    with_xmp("motion-older.jpg", "GCamera:MicroVideo=\"1\"/>");
    append(&photo("motion-unmarked.jpg"), &video);
    let names = folder.names();

    for (name, reason) in [
        ("beside-thumbnail.jpg", "more than its main picture"),
        ("depth-after-pixels.jpg", "more than its main picture"),
        ("depth-at-end.jpg", "more than its main picture"),
        ("depth-in-xmp.jpg", "more than its main picture"),
        ("depth.jpg", "more than its main picture"),
        ("gain-map-by-standard.jpg", "more than its main picture"),
        ("gain-map-by-version.jpg", "more than its main picture"),
        ("gain-map-in-a-list.jpg", "more than its main picture"),
        ("listed.jpg", "more than its main picture"),
        ("motion-attribute.jpg", "motion photo"),
        ("motion-element.jpg", "motion photo"),
        ("motion-older.jpg", "motion photo"),
        ("motion-unmarked.jpg", "motion photo"),
        ("thermal-from-dji.jpg", "more than its main picture"),
        ("thermal-from-flir.jpg", "more than its main picture"),
        ("thermal-from-parrot.jpg", "more than its main picture"),
        ("unlisted.jpg", "more than its main picture"),
    ] {
        for format in ["jxl", "jxl-lossless", "webp"] {
            assert_skipped(&folder, name, format, reason);
        }
    }
    assert_eq!(folder.names(), names);
}

#[test]
fn photos_with_only_thumbnails_or_details_convert() {
    let folder = Folder::new();
    let small = folder.generate("color=size=16x16", &["-frames:v", "1"], "small.jpg");
    let small = fs::read(small).unwrap();

    let in_exif = folder.jpeg("2", "in-exif.jpg");
    let length = u32::try_from(small.len()).unwrap().to_be_bytes();
    let with_thumbnail = [
        b"Exif\0\0MM\0*\0\0\0\x08\0\0\0\0\0\x0E\0\x02\
          \x02\x01\0\x04\0\0\0\x01\0\0\0\x2C\
          \x02\x02\0\x04\0\0\0\x01",
        &length[..],
        b"\0\0\0\0",
        &small,
    ];
    insert_after_start(&in_exif, &jpeg_segment(0xE1, &with_thumbnail));
    let at_end = folder.jpeg("2", "at-end.jpg");
    add_listed_picture(&at_end, &small, LARGE_THUMBNAIL);
    let kodak = folder.jpeg("2", "kodak.jpg");
    insert_after_start(&kodak, &jpeg_segment(0xE1, &[b"Exif\0\0", &exif(6)]));
    insert_after_start(&kodak, &jpeg_segment(0xE3, &[b"Exif\0\0II*\0"]));
    let still = folder.jpeg("2", "still.jpg");
    insert_after_start(&still, &xmp_segment("GCamera:MotionPhoto=\"0\"/>"));

    for original in [in_exif, at_end, kodak, still] {
        let output = converto(&original);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let summary = text(&output.stdout);
        assert!(summary.contains("became"), "{summary}");
    }
}

#[test]
fn a_jpeg_with_more_xmp_than_one_segment_holds_converts_only_if_all_of_it_is_kept() {
    const LENGTH: usize = 100_000;

    let folder = Folder::new();
    let original = folder.jpeg("2", "described.jpg");
    let description = vec![b'x'; LENGTH];
    let length = u32::try_from(LENGTH).unwrap().to_be_bytes();
    for (part, offset) in description.chunks(60_000).zip([0_u32, 60_000]).rev() {
        let extension = [
            b"http://ns.adobe.com/xmp/extension/\0",
            &b"0123456789ABCDEF0123456789ABCDEF"[..],
            &length,
            &offset.to_be_bytes(),
            part,
        ];
        insert_after_start(&original, &jpeg_segment(0xE1, &extension));
    }
    insert_after_start(&original, &xmp_segment("dc:title=\"Kite\"/>"));

    for format in ["jxl", "webp"] {
        assert_skipped(
            &folder,
            "described.jpg",
            format,
            "XMP data that converto can't keep",
        );
    }

    let output = converto_to("jxl-lossless", &original);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let repacked = folder.path("described (converted).jxl");
    let restored = folder.path("restored.jpg");
    tool("djxl", &["--quiet", repacked.to_str().unwrap()], &restored);
    assert_eq!(fs::read(restored).unwrap(), fs::read(original).unwrap());

    for format in ["jxl", "webp"] {
        assert_skipped(
            &folder,
            "described (converted).jxl",
            format,
            "XMP data that converto can't keep",
        );
    }
}

#[test]
fn details_in_unusual_places_are_kept_or_the_photo_is_skipped() {
    /// More than macOS and the encoders read of XMP by themselves.
    const LONG: usize = 8_500_000;
    const LOST: &str = "XMP data that converto can't keep";
    const TOO_LONG: usize = 32_000_000;
    const TURNED: &str = "xmlns:t=\"http://ns.adobe.com/tiff/1.0/\" t:Orientation=\"6\"/>";
    const UNCLEAR: &str = "isn't clear about its rotation";
    const UPRIGHT: u8 = 1;

    let folder = Folder::new();
    let caption = xmp("dc:description=\"Kite\"/>");
    let late = folder.jpeg("2", "late.jpg");
    let before_end = fs::read(&late).unwrap().len() - 2;
    insert_at(before_end, &late, &xmp_segment("dc:description=\"Kite\"/>"));
    let late_exif = jpeg_segment(0xE1, &[b"Exif\0\0", &exif(UPRIGHT)]);
    insert_at(before_end, &late, &late_exif);
    let compressed = |name: &str, length: usize| {
        let png = folder.png(DETAILED, name);
        let padded = [&vec![b' '; length], &caption[..]].concat();
        let itxt = [b"XML:com.adobe.xmp\0\x01\0\0\0", &zlib(&padded)[..]].concat();
        insert_png_chunk(&png, b"iTXt", &itxt);
    };
    compressed("long.png", LONG);
    compressed("too-long.png", TOO_LONG);
    let uncompressed = folder.png(DETAILED, "too-long-uncompressed.png");
    append_xmp(
        &uncompressed,
        &[&vec![b' '; TOO_LONG], &caption[..]].concat(),
    );
    let on_one_line = folder.png(DETAILED, "one-line.png");
    let mut text = format!("\nxmp\n{:8}\n", caption.len());
    for byte in &caption {
        write!(text, "{byte:02x}").unwrap();
    }
    let ztxt = [b"Raw profile type xmp\0\0", &zlib(text.as_bytes())[..]].concat();
    insert_png_chunk(&on_one_line, b"zTXt", &ztxt);
    let turned = folder.jpeg("2", "turned-late.jpg");
    let late_exif = jpeg_segment(0xE1, &[b"Exif\0\0", &exif(3)]);
    insert_at(before_end, &turned, &late_exif);
    let turned_by_xmp = folder.jpeg("2", "turned-late-by-xmp.jpg");
    insert_at(before_end, &turned_by_xmp, &xmp_segment(TURNED));
    let turned_png = folder.png(DETAILED, "turned-late-by-xmp.png");
    append_xmp(&turned_png, &xmp(TURNED));
    let two_exifs = folder.jpeg("2", "two-exifs.jpg");
    for tag in [UPRIGHT, 0] {
        insert_after_start(&two_exifs, &jpeg_segment(0xE1, &[b"Exif\0\0", &exif(tag)]));
    }
    let two_packets = folder.jpeg("2", "two-packets.jpg");
    insert_after_start(&two_packets, &xmp_segment("dc:description=\"Kite\"/>"));
    insert_after_start(&two_packets, &xmp_segment("xmp:Rating=\"3\"/>"));

    for (name, format) in [
        ("late.jpg", "jxl"),
        ("late.jpg", "webp"),
        // Any WebP would be larger than this PNG, because it can't compress XMP.
        ("long.png", "jxl"),
        ("long.png", "jxl-lossless"),
        ("one-line.png", "jxl"),
        ("one-line.png", "jxl-lossless"),
        ("one-line.png", "webp"),
    ] {
        let output = converto_to(format, &folder.path(name));
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let (stem, _) = name.split_once('.').unwrap();
        let extension = format.trim_end_matches("-lossless");
        let result = folder.path(&format!("{stem} (converted).{extension}"));
        assert!(result.exists(), "{name} to {format}: {output:?}");
        let xmp = if name == "long.png" {
            long_metadata(&result, "xmp")
        } else {
            metadata(&result, "xmp")
        };
        assert!(xmp.trim_ascii_start() == caption, "{name} to {format}");
        if name == "late.jpg" {
            assert_eq!(metadata(&result, "exif"), exif(UPRIGHT), "{format}");
        }
        fs::remove_file(result).unwrap();
    }
    for (name, formats, reason) in [
        ("too-long.png", &["jxl", "jxl-lossless", "webp"][..], LOST),
        ("too-long-uncompressed.png", &["jxl"], LOST),
        ("turned-late.jpg", &["jxl", "jxl-lossless", "webp"], UNCLEAR),
        (
            "turned-late-by-xmp.jpg",
            &["jxl", "jxl-lossless", "webp"],
            UNCLEAR,
        ),
        (
            "turned-late-by-xmp.png",
            &["jxl", "jxl-lossless", "webp"],
            UNCLEAR,
        ),
        ("two-exifs.jpg", &["jxl", "webp"], LOST),
        ("two-packets.jpg", &["jxl", "webp"], LOST),
    ] {
        for format in formats {
            assert_skipped(&folder, name, format, reason);
        }
    }
}

#[test]
fn metadata_held_twice_or_as_long_text_is_kept_or_the_photo_is_skipped() {
    const LOST: &str = "EXIF or XMP data that converto can't keep";
    /// More than macOS and the encoders read by themselves, once it's written as digits.
    const LONG: usize = 4_200_000;
    const TOO_LONG: usize = 32_000_000;

    let folder = Folder::new();
    let caption = xmp("dc:description=\"Kite\"/>");
    let exif_data = exif(1);
    let edited = [&exif_data[..], b"edited"].concat();
    let long = [&exif_data[..], &vec![0; LONG]].concat();
    let too_long = [exif_as_text(&exif_data), vec![b'\n'; TOO_LONG]].concat();
    let text = exif_compressed_text_chunk(&exif_as_text(&exif_data));
    let mut cut = text.clone();
    cut.1.truncate(40);
    let app1 = |keyword: &[u8], prefix: &[u8], contents: &[u8]| {
        let text = as_text(&[prefix, contents].concat());
        (&b"tEXt"[..], [keyword, &text].concat())
    };
    let in_app1 = vec![
        app1(b"Raw profile type APP1\0", b"Exif\0\0", &exif_data),
        app1(
            b"Raw profile type app1\0",
            b"http://ns.adobe.com/xap/1.0/\0",
            &caption,
        ),
    ];
    let own_chunk = |tiff: &[u8]| (&b"eXIf"[..], tiff.to_vec());
    for (name, chunks) in [
        ("app1.png", in_app1),
        ("cut.png", vec![cut]),
        ("different.png", vec![text.clone(), own_chunk(&edited)]),
        (
            "long.png",
            vec![exif_compressed_text_chunk(&exif_as_text(&long))],
        ),
        (
            "prefixed.png",
            vec![own_chunk(&[b"Exif\0\0", &exif_data[..]].concat())],
        ),
        ("same.png", vec![text, own_chunk(&exif_data)]),
        ("too-long.png", vec![exif_compressed_text_chunk(&too_long)]),
    ] {
        let png = folder.png(DETAILED, name);
        for (kind, contents) in chunks {
            insert_png_chunk(&png, kind, &contents);
        }
    }
    let picture = folder.png(DETAILED, "picture.png");
    let args = ["--quiet", "-d", "0", "--container=1"];
    let args = [&args[..], &[picture.to_str().unwrap()]].concat();
    let exif_box = |tiff: &[u8]| [&[0; 4], tiff].concat();
    for (name, kind, boxes) in [
        (
            "two-exifs.jxl",
            *b"Exif",
            [exif_box(&exif_data), exif_box(&edited)],
        ),
        (
            "two-packets.jxl",
            *b"xml ",
            [caption.clone(), xmp("xmp:Rating=\"3\"/>")],
        ),
    ] {
        tool("cjxl", &args, &folder.path(name));
        for contents in boxes {
            append_box(&folder.path(name), kind, &contents);
        }
    }

    for (name, format) in [
        ("app1.png", "jxl"),
        ("app1.png", "webp"),
        // Any WebP would be larger than this PNG, because it can't compress EXIF data.
        ("long.png", "jxl"),
        ("prefixed.png", "jxl"),
        ("same.png", "jxl"),
        ("same.png", "webp"),
    ] {
        let output = converto_to(format, &folder.path(name));
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let result = folder.path(&name.replace(".png", &format!(" (converted).{format}")));
        assert!(result.exists(), "{name} to {format}: {output:?}");
        if name == "long.png" {
            assert!(long_metadata(&result, "exif").ends_with(&long));
        } else {
            assert_eq!(metadata(&result, "exif"), exif_data, "{name} to {format}");
        }
        if name == "app1.png" {
            assert_eq!(metadata(&result, "xmp"), caption, "{format}");
        }
        fs::remove_file(result).unwrap();
    }
    for name in [
        "cut.png",
        "different.png",
        "too-long.png",
        "two-exifs.jxl",
        "two-packets.jxl",
    ] {
        for format in ["jxl", "webp"] {
            assert_skipped(&folder, name, format, LOST);
        }
    }
}

#[test]
fn a_jpeg_xl_that_would_lose_another_picture_or_a_video_is_skipped() {
    let folder = Folder::new();
    let clip = "testsrc2=duration=1:rate=5:size=64x64";
    let video = folder.generate(clip, &["-c:v", "mpeg4", "-threads", "1"], "clip.mp4");
    let motion_photo = folder.jpeg("2", "motion.jpg");
    insert_after_start(&motion_photo, &xmp_segment("dc:title=\"Kite\"/>"));
    append(&motion_photo, &fs::read(video).unwrap());
    let header = "P7\nWIDTH 32\nHEIGHT 32\nDEPTH 4\nMAXVAL 255\n\
                  TUPLTYPE RGB\nTUPLTYPE Depth\nENDHDR\n";
    let depth = folder.path("depth.pam");
    fs::write(&depth, [header.as_bytes(), &[7; 32 * 32 * 4]].concat()).unwrap();
    let png = folder.png(DETAILED, "picture.png");
    for (source, name) in [
        (&motion_photo, "motion.jxl"),
        (&depth, "depth.jxl"),
        (&png, "gain-map.jxl"),
        (&png, "gain-map-compressed.jxl"),
    ] {
        let source = source.to_str().unwrap();
        let args = [
            "--quiet",
            "--lossless_jpeg=1",
            "-d",
            "0",
            "--compress_boxes=0",
            "--container=1",
            source,
        ];
        tool("cjxl", &args, &folder.path(name));
    }
    // An editor that takes the XMP out leaves a JPEG that can't be put back together.
    let mut edited = fs::read(folder.path("motion.jxl")).unwrap();
    let xmp = edited.windows(4).position(|kind| kind == b"xml ").unwrap();
    edited[xmp..xmp + 4].copy_from_slice(b"free");
    fs::write(folder.path("motion-edited.jxl"), edited).unwrap();
    append(&folder.path("gain-map.jxl"), b"\0\0\0\x0Cjhgmdata");
    append(
        &folder.path("gain-map-compressed.jxl"),
        b"\0\0\0\x10brobjhgmdata",
    );
    let names = folder.names();

    for (name, reason) in [
        ("depth.jxl", "more than its main picture"),
        ("gain-map-compressed.jxl", "more than its main picture"),
        ("gain-map.jxl", "more than its main picture"),
        ("motion-edited.jxl", "can't be restored"),
        ("motion.jxl", "motion photo"),
    ] {
        for format in ["jxl", "webp"] {
            assert_skipped(&folder, name, format, reason);
        }
    }
    assert_eq!(folder.names(), names);
}

#[test]
fn a_heic_that_would_lose_something_or_is_cut_short_is_skipped() {
    let folder = Folder::new();
    let clip = "testsrc2=duration=1:rate=5:size=64x64";
    let video = folder.generate(clip, &["-c:v", "mpeg4", "-threads", "1"], "clip.mp4");
    let video = fs::read(video).unwrap();
    let png = folder.png(DETAILED, "picture.png");
    let transparent = "color=red@0.5:size=320x240,format=rgba";
    let transparent = folder.png(transparent, "transparent.png");

    let photo = |name: &str| folder.heic(&[], &[&png], name);
    append(&photo("animated.heic"), b"\0\0\0\x08moov");
    cut_short(&photo("cut-short.heic"));
    append(&photo("motion-boxed.heic"), b"\0\0\0\x0Cmpvddata");
    append(&photo("motion.heic"), &video);
    folder.heic(&["--full_range_flag=0"], &[&png], "limited-range.heic");
    folder.heic(&["--pasp=2,1"], &[&png], "oblong.heic");
    folder.heic(&[], &[&png, &transparent], "two.heic");
    // A depth map is stored as transparency is, under another name.
    let depth = folder.heic(&[], &[&transparent], "depth.heic");
    replace(
        &depth,
        b"urn:mpeg:hevc:2015:auxid:1",
        b"urn:mpeg:hevc:2015:auxid:2",
    );
    let grey = folder.jpeg("2", "grey.jpg");
    let grey_profile = folder.profile("Gra_D65_Rel_709");
    insert_after_start(&grey, &profile_segment(&grey_profile));
    folder.heic(&[], &[&grey], "grey.heic");
    replace(&photo("undescribed.heic"), b"colr", b"free");
    let tiled = folder.heic(&["--cut-tiles=128"], &[&png], "tile-shown.heic");
    replace(&tiled, b"infe\x02\0\0\x01", b"infe\x02\0\0\0");
    let jpeg = folder.jpeg("2", "located.jpg");
    insert_after_start(&jpeg, &jpeg_segment(0xE1, &[b"Exif\0\0", &exif(1)]));
    let unlinked = folder.heic(&[], &[&jpeg], "unlinked-exif.heic");
    replace(&unlinked, b"cdsc", b"free");
    let xmp = b"\xBE\x7A\xCF\xCB\x97\xA9\x42\xE8\x9C\x71\x99\x94\x91\xE3\xAF\xAC";
    let length = u32::try_from(8 + xmp.len() + XMP.len()).unwrap();
    append(
        &photo("xmp-outside.heic"),
        &[&length.to_be_bytes()[..], b"uuid", xmp, XMP].concat(),
    );
    let long_length = [&b"\0\0\0\x01uuid\0\0\0\0"[..], &(length + 8).to_be_bytes()].concat();
    append(
        &photo("xmp-outside-long.heic"),
        &[&long_length[..], xmp, XMP].concat(),
    );
    replace(&photo("xmp-boxed.heic"), b"hdlr", b"xml ");
    let described = folder.png(DETAILED, "described.png");
    let itxt = [b"XML:com.adobe.xmp\0\0\0\0\0", XMP, &b" ".repeat(5_000_000)].concat();
    insert_png_chunk(&described, b"iTXt", &itxt);
    folder.heic(&[], &[&described], "xmp-huge.heic");
    let described = folder.png(DETAILED, "described-briefly.png");
    let itxt = [b"XML:com.adobe.xmp\0\0\0\0\0", XMP].concat();
    insert_png_chunk(&described, b"iTXt", &itxt);
    let wide = folder.heic(&[], &[&described], "xmp-utf-16.heic");
    replace(&wide, b"<x:", b"<\0:");
    let names = folder.names();

    for (name, reason) in [
        ("animated.heic", "animated"),
        ("cut-short.heic", "damaged"),
        ("depth.heic", "more than its main picture"),
        ("grey.heic", "would change"),
        ("limited-range.heic", "would change"),
        ("motion-boxed.heic", "motion photo"),
        ("motion.heic", "motion photo"),
        ("oblong.heic", "would change"),
        ("tile-shown.heic", "more than its main picture"),
        ("two.heic", "more than its main picture"),
        ("undescribed.heic", "what its colours are"),
        ("unlinked-exif.heic", "leave out some"),
        ("xmp-boxed.heic", "leave out some"),
        ("xmp-huge.heic", "leave out some"),
        ("xmp-outside-long.heic", "leave out some"),
        ("xmp-outside.heic", "leave out some"),
        ("xmp-utf-16.heic", "leave out some"),
    ] {
        for format in ["jxl", "webp"] {
            assert_skipped(&folder, name, format, reason);
        }
    }
    assert_eq!(folder.names(), names);
}

#[test]
fn a_heic_with_a_damaged_tile_or_unreadable_exif_fails() {
    let folder = Folder::new();
    let png = folder.png(DETAILED, "picture.png");
    let tiled = folder.heic(&["--cut-tiles=128"], &[&png], "tiled.heic");
    let mut bytes = fs::read(&tiled).unwrap();
    let pixels = bytes.windows(4).position(|kind| kind == b"mdat").unwrap() + 4;
    bytes[pixels..pixels + 4].fill(0xFF);
    fs::write(&tiled, bytes).unwrap();
    // The item starts with how far the EXIF data is from there.
    let jpeg = folder.jpeg("2", "located.jpg");
    insert_after_start(&jpeg, &jpeg_segment(0xE1, &[b"Exif\0\0", &exif(1)]));
    let located = folder.heic(&[], &[&jpeg], "located.heic");
    let mut bytes = fs::read(&located).unwrap();
    let mut items = bytes.windows(4).enumerate();
    let (tiff, _) = items.rfind(|(_, start)| start == b"MM\0*").unwrap();
    let prefix = if &bytes[tiff - 6..tiff] == b"Exif\0\0" {
        10
    } else {
        4
    };
    // `heif-dec` leaves this one out, and copies the other without understanding it.
    let garbled = folder.path("garbled.heic");
    let mut garbled_bytes = bytes.clone();
    garbled_bytes[tiff] = b'?';
    fs::write(&garbled, garbled_bytes).unwrap();
    bytes[tiff - prefix..][..4].fill(0xFF);
    fs::write(&located, bytes).unwrap();
    let names = folder.names();

    for original in [garbled, tiled, located] {
        let output = converto(&original);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
    }
    assert_eq!(folder.names(), names);
}

#[test]
fn a_heic_needs_a_result_of_half_its_size() {
    let folder = Folder::new();
    let png = folder.png(DETAILED, "picture.png");
    let original = folder.path("photo.heic");
    let args = ["-q", "70", png.to_str().unwrap(), "-o"];
    tool("heif-enc", &args, &original);
    let names = folder.names();

    let output = converto(&original);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(text(&output.stdout).contains("left as it was, because its result was only "));
    assert_eq!(folder.names(), names);
}

#[test]
fn a_result_that_saves_too_little_is_dropped_even_if_its_original_is_damaged() {
    let folder = Folder::new();
    let original = folder.generate(FLAT, &["-frames:v", "1", "-q:v", "31"], "photo.jpg");
    cut_short(&original);

    let output = converto(&original);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(text(&output.stdout).contains("photo.jpg was left as it was, because its result was "));
    assert_eq!(folder.names(), ["photo.jpg"]);
}

#[test]
fn a_damaged_jpeg_fails_as_a_webp() {
    const END_OF_IMAGE: &[u8] = b"\xFF\xD9";
    let folder = Folder::new();
    let whole = fs::read(folder.jpeg("2", "whole.jpg")).unwrap();
    let first_half = &whole[..whole.len() / 2];
    let zeros = vec![0; first_half.len()];

    for (name, contents) in [
        ("cut-short.jpg", first_half.to_vec()),
        ("gap.jpg", [first_half, END_OF_IMAGE].concat()),
        ("zeros.jpg", [first_half, &zeros, END_OF_IMAGE].concat()),
    ] {
        let original = folder.path(name);
        fs::write(&original, contents).unwrap();

        let outcome = run_to("webp", &Installed::default(), &original).unwrap();

        let Outcome::Failed(failure) = outcome else {
            panic!("{name}: {outcome:?}");
        };
        assert_eq!(
            failure.to_string(),
            "it's damaged: part of it is missing or can't be read",
            "{name}"
        );
    }
}

#[test]
fn a_jpeg_cut_short_fails() {
    let folder = Folder::new();
    let original = folder.jpeg("2", "photo.jpg");
    let repacked = folder.path("repacked.jxl");
    let args = [
        "--quiet",
        "--lossless_jpeg=1",
        "-d",
        "0",
        original.to_str().unwrap(),
    ];
    tool("cjxl", &args, &repacked);
    cut_short(&original);
    cut_short(&repacked);

    for (original, reason) in [
        (original, "the end of the picture is missing"),
        (repacked, "`djxl` gave an error"),
    ] {
        let output = converto(&original);
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        assert!(text(&output.stdout).contains(reason), "{output:?}");
    }
    assert_eq!(folder.names(), ["photo.jpg", "repacked.jxl"]);
}

#[test]
fn dates_permissions_and_extended_attributes_carry_over() {
    #[cfg(target_os = "macos")]
    const ATTRIBUTE: &str = "com.apple.metadata:_kMDItemUserTags";
    #[cfg(not(target_os = "macos"))]
    const ATTRIBUTE: &str = "user.comment";

    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    xattr::set(&original, ATTRIBUTE, b"holiday").unwrap();
    let day = Duration::from_hours(24);
    let times = FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + 9000 * day);
    #[cfg(target_os = "macos")]
    let times =
        std::os::macos::fs::FileTimesExt::set_created(times, SystemTime::UNIX_EPOCH + 8000 * day);
    let file = fs::File::options().write(true).open(&original).unwrap();
    file.set_times(times).unwrap();
    // Read-only, because copying has to work before the result becomes read-only too.
    fs::set_permissions(&original, Permissions::from_mode(0o440)).unwrap();

    assert_eq!(converto(&original).status.code(), Some(0));

    let result = folder.path("photo (converted).jxl");
    let before = fs::metadata(&original).unwrap();
    let after = fs::metadata(&result).unwrap();
    assert_eq!(after.permissions(), before.permissions());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    #[cfg(target_os = "macos")]
    assert_eq!(after.created().unwrap(), before.created().unwrap());
    let attribute = xattr::get(&result, ATTRIBUTE).unwrap();
    assert_eq!(attribute.as_deref(), Some(&b"holiday"[..]));
}

#[test]
fn a_folder_that_cannot_be_written_to_stops_the_run() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    let work_folder = folder.path(".converto");
    let stops = |locked: &Path| {
        fs::set_permissions(locked, Permissions::from_mode(0o555)).unwrap();
        let output = converto(&original);
        fs::set_permissions(locked, Permissions::from_mode(0o755)).unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(text(&output.stderr).contains(".converto"));
        assert_eq!(text(&output.stdout), "");
    };

    stops(folder.0.path());
    fs::create_dir(&work_folder).unwrap();
    stops(folder.0.path());
    stops(&work_folder);
}

#[cfg(target_os = "macos")]
#[test]
fn an_acl_that_forbids_deleting_carries_over_and_leaves_nothing_behind() {
    const RULE: &str = "group:everyone deny delete,writeattr,writeextattr";
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    let result = folder.path("photo (converted).jxl");
    tool("chmod", &["+a", RULE], &original);

    let output = converto(&original);

    let listing = output_of(Command::new("ls").arg("-le").arg(&result));
    // Otherwise the temporary folder couldn't be deleted either.
    let cleared =
        [&original, &result].map(|file| output_of(Command::new("chmod").arg("-N").arg(file)));
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        cleared.iter().all(|chmod| chmod.status.success()),
        "{cleared:?}"
    );
    let listing = text(&listing.stdout);
    assert!(listing.contains(RULE), "{listing}");
    assert_eq!(folder.names(), ["photo (converted).jxl", "photo.png"]);
}

#[test]
fn a_result_is_not_shared_with_people_its_original_is_not_shared_with() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    fs::set_permissions(&original, Permissions::from_mode(0o640)).unwrap();
    share_new_files_in(folder.0.path());

    assert_eq!(converto(&original).status.code(), Some(0));

    assert!(!has_acl(&folder.path("photo (converted).jxl")));
}

#[cfg(target_os = "macos")]
fn has_acl(file: &Path) -> bool {
    let listing = read(Command::new("ls").arg("-le").arg(file));
    listing.lines().count() > 1
}

#[cfg(target_os = "linux")]
fn has_acl(file: &Path) -> bool {
    xattr::get(file, "system.posix_acl_access")
        .unwrap()
        .is_some()
}

#[cfg(target_os = "macos")]
fn share_new_files_in(folder: &Path) {
    let rule = "group:everyone allow read,file_inherit,directory_inherit";
    tool("chmod", &["+a", rule], folder);
}

/// Sets `u::rwx,u:12345:r--,g::r--,m::r--,o::---` as the folder's default ACL.
#[cfg(target_os = "linux")]
fn share_new_files_in(folder: &Path) {
    const NO_ID: u32 = u32::MAX;
    const VERSION: u32 = 2;
    let entries: [(u16, u16, u32); 5] = [
        (0x01, 7, NO_ID),
        (0x02, 4, 12345),
        (0x04, 4, NO_ID),
        (0x10, 4, NO_ID),
        (0x20, 0, NO_ID),
    ];
    let mut acl = VERSION.to_le_bytes().to_vec();
    for (tag, permissions, id) in entries {
        acl.extend(tag.to_le_bytes());
        acl.extend(permissions.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    xattr::set(folder, "system.posix_acl_default", &acl).unwrap();
}

#[test]
fn a_missing_flag_is_reported_before_the_target_is_read() {
    let output = Command::new(env!("CARGO_BIN_EXE_converto"))
        .args(["no-such-file.png", "--images", "jxl", "--mode", "fast"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(text(&output.stdout), "");
    let errors = text(&output.stderr);
    assert!(errors.contains("--videos, --originals"), "{errors}");
}

#[test]
fn a_target_that_does_not_exist_is_a_mistake_in_the_command() {
    let output = converto(Path::new("no-such-file.png"));

    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).contains("no-such-file.png doesn't exist"));
}

/// Runs the real tools, then does some damage after an encoder has written its result.
struct DamagedAfterEncoding<F>(F);

impl<F: Fn(&Path) + Sync> Exec for DamagedAfterEncoding<F> {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        let result = command
            .get_args()
            .map(PathBuf::from)
            .filter(|path| path.ancestors().any(|folder| folder.ends_with(".converto")))
            // Until it's written, the result is an empty file.
            .find(|path| fs::metadata(path).is_ok_and(|metadata| metadata.len() == 0))
            .filter(|_| {
                ["cjxl", "cwebp", "gif2webp"]
                    .iter()
                    .any(|tool| command.get_program() == *tool)
            });
        let ending = Installed::default().run(command, on_output)?;
        if let Some(result) = result {
            self.0(&result);
        }
        Ok(ending)
    }
}

/// Adds the link when a tool is first asked for its version, which is after the scan.
struct LinkedBeforeEncoding<'a> {
    link: &'a Path,
    original: &'a Path,
}

impl Exec for LinkedBeforeEncoding<'_> {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        if !self.link.exists() {
            fs::hard_link(self.original, self.link)?;
        }
        Installed::default().run(command, on_output)
    }
}

/// Answers a question about a tool's version with what a real build prints.
struct Reports(&'static str);

impl Exec for Reports {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        if command
            .get_args()
            .any(|arg| arg == "--version" || arg == "-version")
        {
            let _ = on_output(self.0.as_bytes());
            return Ok(Ending::Finished {
                errors: String::new(),
            });
        }
        Installed::default().run(command, on_output)
    }
}

/// Runs the real tools, except that `heif-dec` has no decoder for HEIC.
struct WithoutHeicDecoder;

impl Exec for WithoutHeicDecoder {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        if command.get_args().any(|arg| arg == "--list-decoders") {
            let _ = on_output(
                b"AVIF decoders:\n- dav1d = dav1d v1.5.1\nHEIC decoders:\nJPEG decoders:\n\
                  - libjpeg = libjpeg-turbo\n",
            );
            return Ok(Ending::Finished {
                errors: String::new(),
            });
        }
        Installed::default().run(command, on_output)
    }
}

fn run_with(exec: &impl Exec, original: &Path) -> Result<Outcome, RunError> {
    run_to("jxl", exec, original)
}

fn run_to(format: &str, exec: &impl Exec, original: &Path) -> Result<Outcome, RunError> {
    let args = [
        "converto",
        original.to_str().unwrap(),
        "--images",
        format,
        "--tiffs-and-bmps",
        format,
    ];
    let cli = Cli::try_parse_from(args.into_iter().chain(CHOICES)).unwrap();
    let (events, received) = mpsc::channel();
    converto::run::run(
        exec,
        &SystemTrash::new(Arc::default(), None, None),
        &cli.target,
        None,
        Memory::of_this_computer(),
        cli.choices().unwrap(),
        &events,
    )?;
    drop(events);
    let ended = received.into_iter().find_map(|event| match event {
        Event::Ended { outcome, .. } => Some(outcome),
        _ => None,
    });
    Ok(ended.unwrap())
}

/// Runs the real tools, except that `cjxl` gives a version of its own, and can end differently once it
/// has stored repeated shapes only once.
struct WithPatches {
    ending: Option<Ending>,
    installed: Installed,
    version: &'static str,
}

impl Exec for WithPatches {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        if command.get_program() == "cjxl" && command.get_args().any(|arg| arg == "--version") {
            return Reports(self.version).run(command, on_output);
        }
        let has_patches = command.get_args().any(|arg| arg == "--patches=1");
        let ending = self.installed.run(command, on_output)?;
        let Some(other) = self.ending.clone().filter(|_| has_patches) else {
            return Ok(ending);
        };
        if other == Ending::Stopped {
            self.installed.interrupt(Interruption::CtrlC);
        }
        Ok(other)
    }

    fn interruption(&self) -> Option<Interruption> {
        self.installed.interruption()
    }
}

#[test]
fn repeated_shapes_are_stored_once_unless_cjxl_is_too_old_or_fails() {
    const NEW: &str = "cjxl v0.12.0 0.12.0 [_NEON_BF16_,NEON] {AppleClang 21.0.0.21000334}\n";
    const OLD: &str = "cjxl v0.11.2 0.11.2 [NEON_BF16,NEON]\n";

    let folder = Folder::new();
    let args = ["-frames:v", "1", "-compression_level", "0"];
    let letters = folder.generate(LETTERING, &args, "letters.png");
    // macOS would misread a lossy result with these colours, so only a lossless one is made.
    let wide_letters = folder.path("wide letters.png");
    fs::copy(&letters, &wide_letters).unwrap();
    let profile = png_profile(&folder.profile("RGB_D65_DCI_Rel_g0.41667"));
    insert_png_chunk(&wide_letters, b"iCCP", &profile);

    let encoded_size = |settings: &str, original: &Path| {
        let encoded = folder.path("expected.jxl");
        let args: Vec<_> = settings
            .split(' ')
            .chain(["--quiet", original.to_str().unwrap()])
            .collect();
        tool("cjxl", &args, &encoded);
        let size = fs::metadata(&encoded).unwrap().len();
        fs::remove_file(encoded).unwrap();
        size
    };
    let without = encoded_size("-d 0 -e 7", &letters);
    let with = encoded_size("-d 0 -e 7 --patches=1", &letters);
    let wide_with = encoded_size("-d 0 -e 7 --patches=1", &wide_letters);
    assert!(with < without / 2, "{with} of {without}");
    let failed = |errors: &str| {
        let errors = errors.to_owned();
        Some(Ending::Failed { errors })
    };
    let killed = failed("signal: 9 (SIGKILL)");
    let disk_is_full =
        failed("Could not write to file\nError: No space left on deviceCould not write jxl file.");

    for (original, format, version, ending, expected) in [
        (&letters, "jxl", NEW, None, Ok(with)),
        (&wide_letters, "jxl", NEW, None, Ok(wide_with)),
        (&letters, "jxl", NEW, killed, Ok(without)),
        (&letters, "jxl", NEW, disk_is_full, Err("Failed")),
        (
            &letters,
            "jxl",
            NEW,
            Some(Ending::Stopped),
            Err("NotReached"),
        ),
        (&letters, "jxl", OLD, None, Ok(without)),
        (&letters, "jxl-lossless", NEW, None, Ok(with)),
    ] {
        let route = format!("{original:?} to {format} with {version} and {ending:?}");
        let exec = WithPatches {
            ending,
            installed: Installed::default(),
            version,
        };

        let outcome = run_to(format, &exec, original).unwrap();

        let name = original.file_stem().unwrap().to_str().unwrap();
        let result = folder.path(&format!("{name} (converted).jxl"));
        let outcome = format!("{outcome:?}");
        match expected {
            Ok(size) => {
                let found = fs::metadata(&result).map(|result| result.len());
                assert_eq!(found.ok(), Some(size), "{route}: {outcome}");
                fs::remove_file(result).unwrap();
            }
            Err(ending) => assert!(outcome.starts_with(ending), "{route}: {outcome}"),
        }
        assert_eq!(
            folder.names(),
            ["letters.png", "wide letters.png"],
            "{route}"
        );
    }
}

#[test]
fn a_result_cut_short_by_a_tool_that_reports_success_fails() {
    let folder = Folder::new();
    let png = folder.png(DETAILED, "photo.png");
    let gif = folder.generate(CLIP, &[], "clip.gif");

    for (original, format) in [(&gif, "jxl"), (&png, "jxl"), (&png, "webp")] {
        let outcome = run_to(format, &DamagedAfterEncoding(cut_short), original).unwrap();

        assert!(
            matches!(
                outcome,
                Outcome::Failed(Failure::Check(FailedCheck::Unreadable(_)))
            ),
            "{outcome:?}"
        );
        assert_eq!(folder.names(), ["clip.gif", "photo.png"]);
    }
}

#[test]
fn a_result_cut_short_before_its_only_frame_fails() {
    /// An animated WebP of 64 × 64 pixels, up to where its first frame would start.
    const START_OF_ANIMATION: &[u8] = b"RIFF\0\x10\0\0WEBP\
        VP8X\x0A\0\0\0\x02\0\0\0\x3F\0\0\x3F\0\0\
        ANIM\x06\0\0\0\0\0\0\0\0\0";

    let folder = Folder::new();
    let gif = folder.generate("mandelbrot=size=64x64", &["-frames:v", "1"], "still.gif");
    let cut_before_frame = |result: &Path| fs::write(result, START_OF_ANIMATION).unwrap();

    let outcome = run_to("webp", &DamagedAfterEncoding(cut_before_frame), &gif).unwrap();

    assert!(
        matches!(
            outcome,
            Outcome::Failed(Failure::Check(FailedCheck::Unreadable(_)))
        ),
        "{outcome:?}"
    );
    assert_eq!(folder.names(), ["still.gif"]);
}

#[test]
fn an_original_that_changes_while_it_is_converted_fails() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    let edit = |_: &Path| {
        let mut bytes = fs::read(&original).unwrap();
        bytes.push(0);
        fs::write(&original, bytes).unwrap();
    };

    let outcome = run_with(&DamagedAfterEncoding(edit), &original).unwrap();

    assert!(
        matches!(
            outcome,
            Outcome::Failed(Failure::Check(FailedCheck::OriginalChanged))
        ),
        "{outcome:?}"
    );
    assert_eq!(folder.names(), ["photo.png"]);
}

#[test]
fn an_original_that_gains_a_hard_link_after_the_scan_is_skipped() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    let link = folder.path("link.png");

    let outcome = run_with(
        &LinkedBeforeEncoding {
            link: &link,
            original: &original,
        },
        &original,
    )
    .unwrap();

    assert!(
        matches!(outcome, Outcome::Skipped(SkipReason::SeveralHardLinks)),
        "{outcome:?}"
    );
    assert_eq!(folder.names(), ["link.png", "photo.png"]);
}

#[test]
fn a_file_that_takes_the_results_name_is_not_overwritten() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    let taken = folder.path("photo (converted).jxl");
    let take = |_: &Path| fs::write(&taken, "someone else's").unwrap();

    let outcome = run_with(&DamagedAfterEncoding(take), &original).unwrap();

    assert!(
        matches!(outcome, Outcome::Failed(Failure::NotPutInPlace(_))),
        "{outcome:?}"
    );
    assert_eq!(fs::read(&taken).unwrap(), b"someone else's");

    let output = converto(&original);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(folder.path("photo.png (converted).jxl").exists());
    assert_eq!(fs::read(&taken).unwrap(), b"someone else's");
}

#[test]
fn a_missing_tool_that_the_format_or_the_original_needs_stops_the_run() {
    let folder = Folder::new();
    let png = folder.png(DETAILED, "photo.png");
    let name = png.to_str().unwrap();
    let webp = folder.path("photo.webp");
    tool("cwebp", &["-quiet", "-z", "0", name, "-o"], &webp);
    let gif = folder.generate(CLIP, &[], "clip.gif");
    let still_gif = folder.generate(CLIP, &["-frames:v", "1"], "still.gif");
    let jxl = folder.path("photo.jxl");
    tool("cjxl", &["--quiet", "-d", "0", "-e", "1", name], &jxl);
    let heic = folder.heic(&[], &[&png], "photo.heic");
    let bmp = folder.bmp("photo.bmp");
    let tiff = folder.tiff(tiff::RGB, "deflate", "photo.tif");
    let names = folder.names();

    for (original, format, tool) in [
        (&gif, "jxl", "gif2webp"),
        (&gif, "jxl", "webpmux"),
        (&heic, "jxl", "heif-dec"),
        (&jxl, "webp", "djxl"),
        (&png, "jxl", "cjxl"),
        (&png, "jxl-lossless", "djxl"),
        (&png, "webp", "cwebp"),
        (&png, "webp", "webpmux"),
        (&still_gif, "webp", "gif2webp"),
        (&bmp, "jxl", "ffmpeg"),
        (&tiff, "jxl", "ffmpeg"),
        (&tiff, "webp", "ffmpeg"),
        (&webp, "jxl", "dwebp"),
    ] {
        let error = run_to(format, &Without(tool), original).unwrap_err();
        assert!(matches!(error, RunError::Tool(_)), "{error}");
        let message = error.to_string();
        assert!(
            message.contains(&format!("`{tool}` isn't installed")),
            "{message}"
        );
    }
    assert_eq!(folder.names(), names);
}

#[test]
fn a_gentle_run_says_that_a_missing_tool_is_not_installed() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");

    let output = Command::new(env!("CARGO_BIN_EXE_converto"))
        .arg(original)
        .args("--only images --images jxl --originals keep --mode gentle".split(' '))
        .env("PATH", folder.path("no tools"))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let message = text(&output.stderr);
    assert!(message.contains("`cjxl` isn't installed"), "{message}");
}

#[test]
fn an_outdated_tool_stops_the_run() {
    let folder = Folder::new();
    let png = folder.png(DETAILED, "photo.png");
    let heic = folder.heic(&[], &[&png], "photo.heic");
    let names = folder.names();

    for (original, format, reported, found, needed) in [
        (&heic, "jxl", "1.20.2\nlibheif: 1.20.2\n", "1.20", "1.21"),
        (
            &png,
            "jxl",
            "cjxl v0.7.0 [AVX2,SSE4,SSSE3,SSE2]\n",
            "0.7",
            "0.11",
        ),
        (&png, "webp", "1.3.0\nlibsharpyuv: 0.2.0\n", "1.3", "1.5"),
    ] {
        let error = run_to(format, &Reports(reported), original).unwrap_err();
        assert!(matches!(error, RunError::Tool(_)), "{error}");
        let message = error.to_string();
        assert!(
            message.contains(found) && message.contains(needed),
            "{message}"
        );
    }
    assert_eq!(folder.names(), names);
}

#[test]
fn a_heic_is_skipped_if_the_installed_heif_dec_cannot_decode_it() {
    let folder = Folder::new();
    let png = folder.png(DETAILED, "photo.png");
    let original = folder.heic(&[], &[&png], "photo.heic");
    let names = folder.names();

    let outcome = run_with(&WithoutHeicDecoder, &original).unwrap();

    assert!(
        matches!(outcome, Outcome::Skipped(SkipReason::NoHeicDecoder)),
        "{outcome:?}"
    );
    assert_eq!(folder.names(), names);
}

#[test]
fn a_tool_whose_version_cannot_be_read_is_used() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");

    let outcome = run_with(&Reports("cjxl [NEON]\n"), &original).unwrap();

    assert!(matches!(outcome, Outcome::Converted { .. }), "{outcome:?}");
}
