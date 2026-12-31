use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use converto::check::FailedCheck;
use converto::convert::{Failure, Outcome};

use super::{
    DamagedAfterEncoding, XMP, XMP_START, append_box, assert_skipped, converto_to, exif, insert_at,
    jpeg_segment, metadata, run_with, xmp, xmp_segment,
};
use crate::files::Folder;
use crate::tools::tool;

pub const DC: &str = "http://purl.org/dc/elements/1.1/";
const IPTC_CORE: &str = "http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/";
pub const PHOTOSHOP: &str = "http://ns.adobe.com/photoshop/1.0/";
const TIFF: &str = "http://ns.adobe.com/tiff/1.0/";
pub const XMP_BASIC: &str = "http://ns.adobe.com/xap/1.0/";

/// XMP that holds nothing but a rating.
pub const RATING: &str = "xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmp:Rating=\"3\"/>";

pub const OTHER_CAPTION: &str = "xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\
        <dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">Another</rdf:li></rdf:Alt>\
        </dc:description></rdf:Description>";

pub const CAPTION: u8 = 120;
pub const CITY: u8 = 90;

const IS_UTF_8: ([u8; 2], &[u8]) = ([1, 90], b"\x1B%G");

pub fn iptc_block(fields: &[([u8; 2], &[u8])]) -> Vec<u8> {
    let mut block = Vec::new();
    for ([record, number], value) in fields {
        let length = u16::try_from(value.len()).unwrap().to_be_bytes();
        block.extend([&[0x1C, *record, *number], &length[..], value].concat());
    }
    block
}

pub fn iptc_segment(fields: &[([u8; 2], &[u8])]) -> Vec<u8> {
    let block = iptc_block(fields);
    let length = u32::try_from(block.len()).unwrap().to_be_bytes();
    let padding = &[0][..block.len() % 2];
    let caption_digest = b"8BIM\x04\x25\0\0\0\0\0\x100123456789ABCDEF";
    let start = b"8BIM\x04\x04\0\0";
    jpeg_segment(
        0xED,
        &[
            b"Photoshop 3.0\0",
            caption_digest,
            start,
            &length,
            &block,
            padding,
        ],
    )
}

/// The values of every property in some XMP, by namespace and name.
pub fn properties(xmp: &[u8]) -> BTreeMap<(String, String), Vec<String>> {
    const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    let document = roxmltree::Document::parse(str::from_utf8(xmp).unwrap()).unwrap();
    let mut properties = BTreeMap::new();
    for description in document
        .descendants()
        .filter(|node| node.has_tag_name((RDF, "Description")))
    {
        for attribute in description.attributes() {
            let key = (attribute.namespace().unwrap(), attribute.name());
            if key != (RDF, "about") {
                let values = vec![attribute.value().to_owned()];
                properties.insert((key.0.to_owned(), key.1.to_owned()), values);
            }
        }
        for property in description.children().filter(roxmltree::Node::is_element) {
            let name = property.tag_name();
            let texts = property.descendants().filter(roxmltree::Node::is_text);
            let values = texts.map(|node| node.text().unwrap().to_owned()).collect();
            let key = (name.namespace().unwrap().to_owned(), name.name().to_owned());
            assert_eq!(properties.insert(key, values), None);
        }
    }
    properties
}

pub fn expected(properties: &[(&str, &str, &[&str])]) -> BTreeMap<(String, String), Vec<String>> {
    properties
        .iter()
        .map(|(namespace, name, values)| {
            let values = values.iter().map(|&value| value.to_owned()).collect();
            (((*namespace).to_owned(), (*name).to_owned()), values)
        })
        .collect()
}

/// Inserts a segment where `cjxl` 0.13 accepts any kind, after the one that starts a JFIF file.
pub fn insert(jpeg: &Path, segment: &[u8]) {
    const END_OF_JFIF: usize = 20;
    insert_at(END_OF_JFIF, jpeg, segment);
}

/// Repacks a JPEG exactly, as `cjxl` does by default.
fn repack(jpeg: &Path) -> PathBuf {
    repack_with(&[], jpeg)
}

fn repack_with(options: &[&str], jpeg: &Path) -> PathBuf {
    let name = jpeg.file_stem().unwrap().to_str().unwrap();
    let repacked = jpeg.with_file_name(format!("{name}-repacked.jxl"));
    let args = ["--quiet", "-j", "1", "-d", "0", jpeg.to_str().unwrap()];
    tool("cjxl", &[options, &args].concat(), &repacked);
    repacked
}

fn assert_restores(jxl: &Path, original: &Path) {
    let restored = jxl.with_file_name("restored.jpg");
    tool("djxl", &["--quiet", jxl.to_str().unwrap()], &restored);
    assert!(fs::read(restored).unwrap() == fs::read(original).unwrap());
}

fn assert_results_have(original: &Path, expected: &BTreeMap<(String, String), Vec<String>>) {
    for format in ["jxl", "webp"] {
        let output = converto_to(format, original);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let stem = original.file_stem().unwrap().to_str().unwrap();
        let result = original.with_file_name(format!("{stem} (converted).{format}"));
        let found = properties(&metadata(&result, "xmp"));
        assert_eq!(&found, expected, "{stem} to {format}");
        fs::remove_file(result).unwrap();
    }
}

#[test]
fn details_that_a_jpeg_has_only_as_iptc_are_added_to_its_xmp_even_inside_a_jpeg_xl() {
    let folder = Folder::new();
    // At this quality, the smallest JPEG XL isn't an exact repack.
    let bare = folder.jpeg("2", "bare.jpg");
    insert(
        &bare,
        &iptc_segment(&[
            ([1, 90], b"\x1B(B"),
            ([2, 0], b"\0\x04"),
            ([2, 5], b"Kites"),
            ([2, 25], b"sky"),
            ([2, 25], b"wind & sun"),
            ([2, 55], b"20240600"),
            ([2, 62], b"20240605"),
            ([2, 63], b"101112+0100"),
            ([2, 80], b"A. Photographer"),
            ([2, 85], b"Staff"),
            ([2, 85], b"Freelance"),
            ([2, CITY], b"Whitby"),
            ([2, 92], b"West Cliff"),
            ([2, 95], b"North Yorkshire"),
            ([2, 101], b"England"),
            ([2, 110], b"The <Kite> Agency"),
            ([2, 116], b"\"Kite\" 2024"),
            ([2, CAPTION], b"A kite\rover the pier"),
        ]),
    );
    let from_bare = expected(&[
        (DC, "creator", &["A. Photographer"]),
        (DC, "description", &["A kite\nover the pier"]),
        (DC, "rights", &["\"Kite\" 2024"]),
        (DC, "subject", &["sky", "wind & sun"]),
        (DC, "title", &["Kites"]),
        (IPTC_CORE, "Location", &["West Cliff"]),
        (PHOTOSHOP, "AuthorsPosition", &["Staff"]),
        (PHOTOSHOP, "City", &["Whitby"]),
        (PHOTOSHOP, "Country", &["England"]),
        (PHOTOSHOP, "Credit", &["The <Kite> Agency"]),
        (PHOTOSHOP, "DateCreated", &["2024-06"]),
        (PHOTOSHOP, "State", &["North Yorkshire"]),
        (XMP_BASIC, "CreateDate", &["2024-06-05T10:11:12+01:00"]),
    ]);

    let rated = folder.jpeg("2", "rated.jpg");
    let caption = "Zoë’s kite".as_bytes();
    insert(&rated, &iptc_segment(&[IS_UTF_8, ([2, CAPTION], caption)]));
    let turned = format!("xmlns:tiff=\"{TIFF}\" tiff:Orientation=\"6\" {RATING}");
    insert(&rated, &xmp_segment(&turned));
    insert(&rated, &jpeg_segment(0xE1, &[b"Exif\0\0", &exif(6)]));
    let from_rated = expected(&[
        (DC, "description", &["Zoë’s kite"]),
        (TIFF, "Orientation", &["1"]),
        (XMP_BASIC, "Rating", &["3"]),
    ]);

    let captioned = folder.jpeg("2", "captioned.jpg");
    // This one isn't marked as UTF-8, but its place in the XMP is taken.
    let fields = [([2, CAPTION], caption), ([2, CITY], b"Whitby")];
    insert(&captioned, &iptc_segment(&fields));
    insert(&captioned, &xmp_segment(OTHER_CAPTION));
    let from_captioned = expected(&[
        (DC, "description", &["Another"]),
        (PHOTOSHOP, "City", &["Whitby"]),
    ]);

    let late = folder.jpeg("2", "late.jpg");
    let end = fs::read(&late).unwrap().len() - 2;
    insert_at(end, &late, &iptc_segment(&[([2, CITY], b"Whitby")]));
    insert_at(end, &late, &xmp_segment(OTHER_CAPTION));

    // Its XMP isn't in the JPEG inside.
    let packet = [
        b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF \
            xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description ",
        OTHER_CAPTION.as_bytes(),
        b"</rdf:RDF></x:xmpmeta>",
    ]
    .concat();
    let described = folder.path("described.jxl");
    fs::rename(repack(&bare), &described).unwrap();
    append_box(&described, *b"xml ", &packet);
    let mut from_described = from_bare.clone();
    from_described.extend(expected(&[(DC, "description", &["Another"])]));

    for (original, expected) in [
        (repack(&bare), from_bare.clone()),
        (repack(&rated), from_rated.clone()),
        (repack(&captioned), from_captioned.clone()),
        (described, from_described),
        (bare, from_bare),
        (rated, from_rated),
        (captioned, from_captioned.clone()),
        (late, from_captioned),
    ] {
        assert_results_have(&original, &expected);
    }
}

#[test]
fn zeros_at_the_end_of_a_jpegs_xmp_are_left_out_of_results() {
    let folder = Folder::new();
    let captioned = [([2, CAPTION], &b"A kite"[..])];
    let with_city = [captioned[0], ([2, CITY], b"Whitby")];
    for (name, fields, expected) in [
        (
            "complete.jpg",
            &captioned[..],
            expected(&[(DC, "description", &["Another"])]),
        ),
        (
            "without-city.jpg",
            &with_city,
            expected(&[
                (DC, "description", &["Another"]),
                (PHOTOSHOP, "City", &["Whitby"]),
            ]),
        ),
    ] {
        let original = folder.jpeg("2", name);
        insert(&original, &iptc_segment(fields));
        let zeros = [0; 1000];
        let packet = [XMP_START, &xmp(OTHER_CAPTION), &zeros];
        insert(&original, &jpeg_segment(0xE1, &packet));
        // Otherwise the XMP is compressed, and converto reads the JPEG's own instead.
        let repacked = repack_with(&["--compress_boxes=0"], &original);
        assert_results_have(&repacked, &expected);
        assert_results_have(&original, &expected);
    }
}

#[test]
fn an_exact_repack_gains_xmp_only_where_the_jpeg_can_still_be_restored() {
    /// At a low quality, its smallest JPEG XL is an exact repack.
    const LARGE: &str = "mandelbrot=size=960x720:start_scale=0.3";
    let folder = Folder::new();
    let args = ["-frames:v", "1", "-q:v", "8"];
    let photo = |name: &str| folder.generate(LARGE, &args, name);
    let caption = iptc_segment(&[([2, CAPTION], b"A kite")]);
    let bare = photo("bare.jpg");
    insert(&bare, &caption);
    let rated = photo("rated.jpg");
    insert(&rated, &caption);
    insert(&rated, &xmp_segment(RATING));
    let unmarked = photo("unmarked.jpg");
    insert(&unmarked, &iptc_segment(&[([2, CAPTION], b"Zo\xEB")]));

    for (original, format, xmp) in [
        (
            &bare,
            "jxl",
            Some(expected(&[(DC, "description", &["A kite"])])),
        ),
        (
            &bare,
            "jxl-lossless",
            Some(expected(&[(DC, "description", &["A kite"])])),
        ),
        (
            &rated,
            "jxl",
            Some(expected(&[(XMP_BASIC, "Rating", &["3"])])),
        ),
        (&unmarked, "jxl-lossless", None),
    ] {
        let output = converto_to(format, original);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let stem = original.file_stem().unwrap().to_str().unwrap();
        let result = folder.path(&format!("{stem} (converted).jxl"));
        assert_restores(&result, original);
        if let Some(xmp) = xmp {
            assert_eq!(properties(&metadata(&result, "xmp")), xmp, "{stem}");
        }
        fs::remove_file(result).unwrap();
    }
}

#[test]
fn a_jpeg_whose_iptc_cannot_be_copied_safely_is_skipped_with_a_reason() {
    const GARBLED: &str = "could garble them";
    const UNREADABLE: &str = "can't be read or copied safely";

    let folder = Folder::new();
    let utf_16 = ([1, 90], &b"\x1B%/L"[..]);
    let accented = ([2, CAPTION], "Zoë".as_bytes());
    let mut too_long = iptc_segment(&[([2, CAPTION], b"A kite")]);
    let start = too_long.len() - b"\0\x06A kite\0".len();
    too_long[start] = 0x7F;

    for (name, segment, reason) in [
        ("unmarked.jpg", iptc_segment(&[accented]), GARBLED),
        ("utf-16.jpg", iptc_segment(&[utf_16, accented]), GARBLED),
        (
            "not-utf-8.jpg",
            iptc_segment(&[IS_UTF_8, ([2, CAPTION], b"Zo\xEB")]),
            UNREADABLE,
        ),
        ("too-long.jpg", too_long, UNREADABLE),
    ] {
        let original = folder.jpeg("2", name);
        insert(&original, &segment);
        let repacked = repack(&original);
        let repacked = repacked.file_name().unwrap().to_str().unwrap();
        for format in ["jxl", "webp"] {
            assert_skipped(&folder, name, format, reason);
            assert_skipped(&folder, repacked, format, reason);
        }
    }

    let caption = iptc_segment(&[([2, CAPTION], b"A kite")]);
    let declaration = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>";
    let subjects = |first: &str| {
        let second = "rdf:about=\"b\"/>";
        vec![xmp_segment(&format!("{first}/><rdf:Description {second}"))]
    };
    for (name, packets) in [
        ("broken-xmp.jpg", vec![xmp_segment("<not closed/>")]),
        (
            "latin-1.jpg",
            vec![jpeg_segment(0xE1, &[XMP_START, declaration, XMP])],
        ),
        (
            "two-packets.jpg",
            vec![xmp_segment(RATING), jpeg_segment(0xE1, &[XMP_START, XMP])],
        ),
        (
            "zero-inside.jpg",
            vec![jpeg_segment(0xE1, &[XMP_START, XMP, b"\0\n"])],
        ),
        ("two-subjects.jpg", subjects("rdf:about=\"a\"")),
        ("old-subject.jpg", subjects("about=\"a\"")),
        ("other-subject.jpg", subjects("rdf:ID=\"a\"")),
    ] {
        let original = folder.jpeg("2", name);
        for segment in packets.iter().chain([&caption]) {
            insert(&original, segment);
        }
        assert_skipped(&folder, name, "jxl", UNREADABLE);
    }

    let captioned = folder.jpeg("2", "captioned.jpg");
    insert(&captioned, &caption);
    let hidden = repack(&captioned);
    // An empty Brotli stream.
    append_box(&hidden, *b"brob", b"xml \x06");
    let name = hidden.file_name().unwrap().to_str().unwrap();
    assert_skipped(&folder, name, "webp", UNREADABLE);
}

#[test]
fn a_result_without_the_details_that_were_added_to_its_xmp_fails() {
    let folder = Folder::new();
    let original = folder.jpeg("2", "photo.jpg");
    insert(&original, &iptc_segment(&[([2, CAPTION], b"A kite")]));
    let without_xmp = |result: &Path| {
        let mut bytes = fs::read(result).unwrap();
        let kind = bytes
            .windows(14)
            .position(|bytes| bytes == b"xml <x:xmpmeta");
        // An exact repack has none.
        if let Some(start) = kind {
            bytes[start..][..4].copy_from_slice(b"none");
            fs::write(result, bytes).unwrap();
        }
    };

    let repacked = repack(&original);

    for original in [original, repacked] {
        let outcome = run_with(&DamagedAfterEncoding(without_xmp), &original).unwrap();

        assert!(
            matches!(outcome, Outcome::Failed(Failure::Check(FailedCheck::Iptc))),
            "{outcome:?}"
        );
    }
    assert_eq!(folder.names(), ["photo-repacked.jxl", "photo.jpg"]);
}
