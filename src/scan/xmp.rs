use std::fmt::Write;
use std::ops::Range;

use roxmltree::{Document, Node};

use super::{Orientation, extra};

pub const EMPTY: &[u8] = b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
    <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"/></x:xmpmeta>";
const ORIENTATION: &str = "tiff:Orientation";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

#[derive(Clone, Copy)]
pub enum Namespace {
    DublinCore,
    IptcCore,
    Photoshop,
    Xmp,
}

impl Namespace {
    const ALL: [Self; 4] = [Self::DublinCore, Self::IptcCore, Self::Photoshop, Self::Xmp];

    const fn prefix(self) -> &'static str {
        match self {
            Self::DublinCore => "dc",
            Self::IptcCore => "Iptc4xmpCore",
            Self::Photoshop => "photoshop",
            Self::Xmp => "xmp",
        }
    }

    const fn uri(self) -> &'static str {
        match self {
            Self::DublinCore => "http://purl.org/dc/elements/1.1/",
            Self::IptcCore => "http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/",
            Self::Photoshop => "http://ns.adobe.com/photoshop/1.0/",
            Self::Xmp => "http://ns.adobe.com/xap/1.0/",
        }
    }
}

pub struct Property {
    pub name: &'static str,
    pub namespace: Namespace,
    pub value: Value,
}

pub enum Value {
    /// Text in a language that isn't given.
    AnyLanguage(String),
    Ordered(Vec<String>),
    Text(String),
    Unordered(Vec<String>),
}

/// The XMP of a picture, which properties can be added to without changing what's there.
pub struct Packet<'a> {
    /// What every description has to say that it's about.
    about: String,
    /// The namespace and name of every property.
    names: Vec<(String, String)>,
    /// Where the element that holds every description is.
    rdf: Range<usize>,
    text: &'a str,
}

impl<'a> Packet<'a> {
    /// Gives nothing if the XMP isn't laid out as its standard says.
    pub fn read(xmp: &'a [u8]) -> Option<Self> {
        let text = str::from_utf8(xmp).ok().filter(|xmp| says_utf_8(xmp))?;
        let document = Document::parse(text).ok()?;
        let mut all_rdf = document
            .descendants()
            .filter(|node| node.has_tag_name((RDF, "RDF")));
        let rdf = all_rdf.next().filter(|_| all_rdf.next().is_none())?;

        let mut about = "";
        let mut names = Vec::new();
        for description in rdf.children().filter(Node::is_element) {
            if !description.has_tag_name((RDF, "Description")) {
                return None;
            }
            // Any other attribute of RDF's own would name what it's about in another way.
            let mut own_attributes = description
                .attributes()
                .filter(|attribute| attribute.namespace() == Some(RDF));
            if own_attributes.any(|attribute| attribute.name() != "about") {
                return None;
            }
            // Old software left out the namespace.
            let subject = description
                .attribute((RDF, "about"))
                .or_else(|| description.attribute("about"))
                .unwrap_or_default();
            if about.is_empty() {
                about = subject;
            }
            if ![about, ""].contains(&subject) {
                return None;
            }
            let attributes = description
                .attributes()
                .map(|attribute| (attribute.namespace(), attribute.name()));
            let elements = description
                .children()
                .filter(Node::is_element)
                .map(|property| (property.tag_name().namespace(), property.tag_name().name()));
            names.extend(attributes.chain(elements).map(|(namespace, name)| {
                (namespace.unwrap_or_default().to_owned(), name.to_owned())
            }));
        }
        Some(Self {
            about: about.to_owned(),
            names,
            rdf: rdf.range(),
            text,
        })
    }

    pub fn has(&self, namespace: Namespace, name: &str) -> bool {
        self.names
            .iter()
            .any(|(uri, found)| uri == namespace.uri() && found == name)
    }

    /// Copies the packet, with a description of its own for some properties that it doesn't have.
    pub fn with(&self, properties: &[Property]) -> Vec<u8> {
        let description = describe(&self.about, properties);
        let rdf = &self.text[self.rdf.clone()];
        let (rdf, end) = if let Some(start_tag) = rdf.strip_suffix("/>") {
            let name = start_tag[1..]
                .split(|c: char| c.is_ascii_whitespace())
                .next()
                .unwrap_or_default();
            (format!("{start_tag}>"), format!("</{name}>"))
        } else {
            let (contents, end) = rdf.split_at(rdf.rfind("</").unwrap_or(rdf.len()));
            (contents.to_owned(), end.to_owned())
        };
        let before = &self.text[..self.rdf.start];
        let after = &self.text[self.rdf.end..];
        [before, &rdf, &description, &end, after]
            .concat()
            .into_bytes()
    }
}

/// Reads the rotation, which is upright if there's none. Gives nothing if it's unclear.
pub fn orientation(xmp: &[u8]) -> Option<Orientation> {
    const NAMESPACE: &str = "http://ns.adobe.com/tiff/1.0/";
    let xmp = String::from_utf8_lossy(xmp);
    let xmp = xmp.trim_end_matches('\0');
    let is_utf_16 = xmp.contains('\0');
    let xmp = xmp.replace('\0', "").replace("</tiff:Orientation>", "");
    let values: Vec<_> = extra::values(&xmp, ORIENTATION).collect();
    let prefixes = extra::values(&xmp, "xmlns:tiff");
    let has_other_prefix = xmp.matches(NAMESPACE).count() > prefixes.count();
    // Some apps can't read a rotation in these.
    let is_unusual = (is_utf_16 || has_other_prefix) && xmp.contains("Orientation");
    if is_unusual || values.len() < xmp.matches(ORIENTATION).count() {
        return None;
    }
    let mut found = values.into_iter().map(|value| {
        let tag = value.parse::<char>().ok()?.to_digit(10)?;
        Some(Orientation::from_tag(tag).unwrap_or(Orientation::UPRIGHT))
    });
    let first = found.next().unwrap_or(Some(Orientation::UPRIGHT))?;
    found.all(|next| next == Some(first)).then_some(first)
}

/// Whether apps could turn a picture by its XMP in another way than its EXIF data says. All of them
/// follow the EXIF data of a JPEG or WebP, if that gives a rotation.
pub fn makes_rotation_unclear(xmp: &[u8], in_exif: Option<Orientation>) -> bool {
    orientation(xmp).is_none_or(|in_xmp| in_exif.is_none() && in_xmp != Orientation::UPRIGHT)
}

/// Changes every rotation that's clear to say that the picture is upright.
pub fn reset_orientation(xmp: &mut [u8]) {
    for end in ORIENTATION.len()..xmp.len() {
        let (before, after) = xmp.split_at_mut(end);
        if !before.ends_with(ORIENTATION.as_bytes()) {
            continue;
        }
        let is_before_value = |byte: &&u8| byte.is_ascii_whitespace() || b"=\"'>".contains(byte);
        let start = after.iter().take_while(is_before_value).count();
        if let [tag @ b'2'..=b'8', next, ..] = &mut after[start..]
            && !next.is_ascii_digit()
        {
            *tag = b'1';
        }
    }
}

/// Whether a packet leaves out its encoding, which then has to be UTF-8, or says the same itself.
fn says_utf_8(xmp: &str) -> bool {
    let declaration = xmp
        .trim_start_matches('\u{FEFF}')
        .strip_prefix("<?xml")
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_whitespace()))
        .and_then(|rest| rest.split_once("?>"))
        .map(|(declaration, _)| declaration.to_ascii_lowercase());
    declaration.is_none_or(|text| {
        !text.contains("encoding") || text.contains("\"utf-8\"") || text.contains("'utf-8'")
    })
}

fn describe(about: &str, properties: &[Property]) -> String {
    let mut xml = format!(
        "<rdf:Description xmlns:rdf=\"{RDF}\" rdf:about=\"{}\"",
        escape(about)
    );
    for namespace in Namespace::ALL {
        let _ = write!(xml, " xmlns:{}=\"{}\"", namespace.prefix(), namespace.uri());
    }
    xml.push('>');
    for property in properties {
        let name = format!("{}:{}", property.namespace.prefix(), property.name);
        let value = match &property.value {
            Value::AnyLanguage(text) => format!(
                "<rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt>",
                escape(text)
            ),
            Value::Ordered(items) => list("rdf:Seq", items),
            Value::Text(text) => escape(text),
            Value::Unordered(items) => list("rdf:Bag", items),
        };
        let _ = write!(xml, "<{name}>{value}</{name}>");
    }
    xml.push_str("</rdf:Description>");
    xml
}

fn list(kind: &str, items: &[String]) -> String {
    let mut xml = format!("<{kind}>");
    for item in items {
        let _ = write!(xml, "<rdf:li>{}</rdf:li>", escape(item));
    }
    let _ = write!(xml, "</{kind}>");
    xml
}

/// Whether XML can hold a character, even an escaped one.
pub const fn is_allowed(character: char) -> bool {
    matches!(character, '\t' | '\n' | '\r' | ' '..='\u{FFFD}' | '\u{10000}'..)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
