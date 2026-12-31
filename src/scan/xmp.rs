use std::fmt::Write;
use std::ops::Range;
use std::slice;

use roxmltree::{Document, Node};

use super::{Orientation, UnclearRotation, extra, iptc};

pub const EMPTY: &[u8] = b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
    <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"/></x:xmpmeta>";
/// What marks XMP in a JPEG.
pub const PREFIX: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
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

impl Value {
    pub fn texts(&self) -> &[String] {
        match self {
            Self::AnyLanguage(text) | Self::Text(text) => slice::from_ref(text),
            Self::Ordered(texts) | Self::Unordered(texts) => texts,
        }
    }
}

/// The XMP of a picture, which properties can be added to without changing what's there.
pub struct Packet<'a> {
    /// What every description has to say that it's about.
    about: String,
    /// The namespace, name, and texts of every property.
    properties: Vec<(String, String, Vec<String>)>,
    /// Where the element that holds every description is.
    rdf: Range<usize>,
    text: &'a str,
}

impl<'a> Packet<'a> {
    /// Gives nothing if the XMP isn't laid out as its standard says, apart from any zeros at its end.
    pub fn read(xmp: &'a [u8]) -> Option<Self> {
        let xmp = without_padding(xmp);
        let text = str::from_utf8(xmp).ok().filter(|xmp| says_utf_8(xmp))?;
        let document = Document::parse(text).ok()?;
        let mut all_rdf = document
            .descendants()
            .filter(|node| node.has_tag_name((RDF, "RDF")));
        let rdf = all_rdf.next().filter(|_| all_rdf.next().is_none())?;

        let mut about = "";
        let mut properties = Vec::new();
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
            let attributes = description.attributes().map(|attribute| {
                let texts = vec![attribute.value().to_owned()];
                (attribute.namespace(), attribute.name(), texts)
            });
            let elements = description
                .children()
                .filter(Node::is_element)
                .map(|property| {
                    let name = property.tag_name();
                    let is_item = |node: &Node| node.has_tag_name((RDF, "li"));
                    let items = property.descendants().filter(is_item);
                    let mut texts: Vec<_> = items.map(whole_text).collect();
                    if texts.is_empty() {
                        texts.push(whole_text(property));
                    }
                    (name.namespace(), name.name(), texts)
                });
            let found = attributes.chain(elements);
            properties.extend(found.map(|(namespace, name, texts)| {
                let namespace = namespace.unwrap_or_default();
                (namespace.to_owned(), name.to_owned(), texts)
            }));
        }
        Some(Self {
            about: about.to_owned(),
            properties,
            rdf: rdf.range(),
            text,
        })
    }

    /// Gives every text of a property, or nothing if there's no such property.
    pub fn texts(&self, namespace: Namespace, name: &str) -> Option<&[String]> {
        self.properties
            .iter()
            .find(|(uri, found, _)| uri == namespace.uri() && found == name)
            .map(|(.., texts)| &texts[..])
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

/// Joins the parts that a comment splits a text into.
fn whole_text(node: Node) -> String {
    let texts = node.descendants().filter(Node::is_text);
    texts.filter_map(|text| text.text()).collect()
}

/// Leaves out the zeros that some software ends XMP with. Any others can mean that it's in UTF-16, where
/// the last one can be half a character.
#[must_use]
pub fn without_padding(xmp: &[u8]) -> &[u8] {
    let unpadded = iptc::without_padding(xmp);
    if unpadded.contains(&0) { xmp } else { unpadded }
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

/// Changes every rotation to say that the picture is upright.
pub fn reset_orientation(xmp: &mut [u8]) -> Result<(), UnclearRotation> {
    for end in ORIENTATION.len()..xmp.len() {
        let (before, after) = xmp.split_at_mut(end);
        if !before.ends_with(ORIENTATION.as_bytes()) {
            continue;
        }
        if let [b'=', b'"' | b'\'', tag @ b'2'..=b'8', b'"' | b'\'', ..]
        | [b'>', tag @ b'2'..=b'8', b'<', ..] = after
        {
            *tag = b'1';
        }
    }
    match orientation(xmp) {
        Some(Orientation::UPRIGHT) => Ok(()),
        _ => Err(UnclearRotation),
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
