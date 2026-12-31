use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};

use super::{
    Contents, Dimensions, Extra, Features, Image, ImageColours, Orientation, Range, describes_rgb,
    extra, icc, read_box_header,
};

/// Those of single photos, of animations, and of any picture stored the same way.
const BRANDS: [&[u8; 4]; 11] = [
    b"heic", b"heim", b"heis", b"heix", b"hevc", b"hevm", b"hevs", b"hevx", b"mif1", b"mif2",
    b"msf1",
];

const EXIF: [u8; 4] = *b"Exif";
const GRID: [u8; 4] = *b"grid";
const HEVC: [u8; 4] = *b"hvc1";
const METADATA_KINDS: [[u8; 4]; 3] = [EXIF, MIME, *b"uri "];
const MIME: [u8; 4] = *b"mime";

const ALPHA_KINDS: [&[u8]; 2] = [
    b"urn:mpeg:hevc:2015:auxid:1",
    b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha",
];
const XMP_TYPE: &[u8] = b"application/rdf+xml";

/// `cjxl` and `cwebp` leave out any over 8 MB, so this keeps well clear of that.
const MOST_METADATA: u64 = 4_000_000;

const XMP_BOX: &[u8] = b"\xBE\x7A\xCF\xCB\x97\xA9\x42\xE8\x9C\x71\x99\x94\x91\xE3\xAF\xAC";

/// Where the colour and brightness depths are in an HEVC configuration, less 8 in their lowest bits.
const BIT_DEPTHS: std::ops::Range<usize> = 17..19;

pub fn is_brand(brand: [u8; 4]) -> bool {
    BRANDS.contains(&&brand)
}

pub fn read_header(reader: &mut (impl Read + Seek)) -> io::Result<Contents> {
    let file_length = reader.seek(SeekFrom::End(0))?;
    reader.rewind()?;
    let mut extra = None;
    let mut has_xmp_box = false;
    let mut meta = None;

    let mut start = 0;
    while let Some((mut length, kind)) = read_box_header(reader)? {
        // A length of 0 means that the box runs to the end, and so does whatever isn't a box.
        if length < 8 {
            length = file_length - start;
        }
        match &kind {
            b"free" | b"mdat" | b"skip" | b"wide" => {}
            b"ftyp" if start == 0 => {}
            // A whole video follows the photo.
            b"ftyp" | b"mpvd" => {
                extra = Some(Extra::Video);
                break;
            }
            b"meta" => {
                let mut contents = Vec::new();
                let end = start.saturating_add(length);
                let left = end.saturating_sub(reader.stream_position()?);
                reader.by_ref().take(left).read_to_end(&mut contents)?;
                meta = Some(contents);
            }
            b"moov" => return Ok(Contents::AnimatedHeic),
            _ => {
                reader.seek(SeekFrom::Start(start))?;
                let mut contents = Vec::new();
                reader.by_ref().take(length).read_to_end(&mut contents)?;
                extra = extra.max(extra::after_end(&contents, |_| false));
                has_xmp_box |=
                    &kind == b"uuid" && contents.windows(XMP_BOX.len()).any(|id| id == XMP_BOX);
            }
        }
        start = start.saturating_add(length);
        if start >= file_length {
            break;
        }
        reader.seek(SeekFrom::Start(start))?;
    }

    let Some(meta) = meta.as_deref().and_then(Meta::parse) else {
        return Ok(Contents::Damaged);
    };
    if !meta.is_whole(file_length) {
        return Ok(Contents::Damaged);
    }
    for item in meta.items.values().filter(|item| item.is_xmp()) {
        let xmp = meta.read(item, reader)?;
        // `heif-dec` stops at the first zero, as in UTF-16.
        let is_cut_short = xmp
            .iter()
            .skip_while(|&&byte| byte != 0)
            .any(|&byte| byte != 0);
        if item.is_compressed || is_cut_short {
            return Ok(Contents::UnsupportedHeic);
        }
        extra = extra.max(extra::in_xmp(&xmp));
    }
    let contents = meta.contents(extra);
    // Some of its metadata would be left out.
    let loses_metadata = has_xmp_box || !meta.has_simple_metadata();
    let is_plain = matches!(contents, Contents::Image(image) if image.features().extra.is_none());
    if is_plain && loses_metadata {
        return Ok(Contents::UnsupportedHeic);
    }
    Ok(contents)
}

/// Describes every item in a file: pictures, parts of pictures, and metadata.
struct Meta<'a> {
    has_xml_box: bool,
    inline_data: &'a [u8],
    items: HashMap<u32, Item<'a>>,
    primary: u32,
    references: Vec<Reference>,
}

#[derive(Default)]
struct Item<'a> {
    content_type: &'a [u8],
    is_compressed: bool,
    is_hidden: bool,
    kind: [u8; 4],
    location: Location,
    properties: Vec<Part<'a>>,
}

impl Item<'_> {
    fn is_metadata(&self) -> bool {
        METADATA_KINDS.contains(&self.kind) && !self.content_type.starts_with(b"image/")
    }

    fn is_xmp(&self) -> bool {
        self.kind == MIME && self.content_type == XMP_TYPE
    }
}

#[derive(Default)]
struct Location {
    /// Each part's offset and length, where a length of 0 means all that's left.
    extents: Vec<(u64, u64)>,
    place: Place,
}

impl Location {
    /// Whether its parts add up to more than a length, or one of them doesn't say how long it is.
    fn is_longer(&self, length: u64) -> bool {
        let lengths = self.extents.iter().map(|&(_, length)| length);
        lengths.clone().any(|length| length == 0) || lengths.sum::<u64>() > length
    }
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Place {
    File,
    Inline,
    #[default]
    Other,
}

struct Reference {
    from: u32,
    kind: [u8; 4],
    to: Vec<u32>,
}

/// A box inside another.
#[derive(Clone, Copy)]
struct Part<'a> {
    contents: &'a [u8],
    kind: [u8; 4],
}

impl<'a> Meta<'a> {
    fn parse(contents: &'a [u8]) -> Option<Self> {
        let mut fields = Fields(contents);
        fields.version()?;
        let parts = parts(fields.0)?;
        let find = |kind: &[u8; 4]| {
            parts
                .iter()
                .find(|part| part.kind == *kind)
                .map(|part| part.contents)
        };

        let mut items = read_items(find(b"iinf")?)?;
        read_locations(find(b"iloc")?, &mut items)?;
        read_properties(find(b"iprp")?, &mut items)?;
        let mut primary = Fields(find(b"pitm")?);
        let version = primary.version()?;
        Some(Self {
            has_xml_box: [b"bxml", b"xml "]
                .into_iter()
                .any(|kind| find(kind).is_some()),
            inline_data: find(b"idat").unwrap_or_default(),
            items,
            primary: primary.item_number(version > 0)?,
            references: find(b"iref").map_or(Some(Vec::new()), read_references)?,
        })
    }

    /// Whether every item is where the file says it is.
    fn is_whole(&self, file_length: u64) -> bool {
        self.items.values().all(|item| {
            let end = match item.location.place {
                Place::File => file_length,
                Place::Inline => self.inline_data.len() as u64,
                Place::Other => return true,
            };
            item.location.extents.iter().all(|&(offset, length)| {
                offset
                    .checked_add(length)
                    .is_some_and(|extent_end| extent_end <= end)
            })
        })
    }

    fn read(&self, item: &Item, reader: &mut (impl Read + Seek)) -> io::Result<Vec<u8>> {
        let mut contents = Vec::new();
        for &(offset, length) in &item.location.extents {
            let length = if length == 0 { u64::MAX } else { length };
            match item.location.place {
                Place::File => {
                    reader.seek(SeekFrom::Start(offset))?;
                    reader.by_ref().take(length).read_to_end(&mut contents)?;
                }
                Place::Inline => {
                    let mut data = io::Cursor::new(self.inline_data);
                    data.set_position(offset);
                    data.take(length).read_to_end(&mut contents)?;
                }
                Place::Other => {}
            }
        }
        Ok(contents)
    }

    fn contents(&self, extra: Option<Extra>) -> Contents {
        let picture = self.parts_of_picture();
        let is_supported = picture.iter().all(|number| {
            let kind = self.items.get(number).map(|item| item.kind);
            kind == Some(HEVC) || (kind == Some(GRID) && *number == self.primary)
        });
        // `heif-dec` leaves colours darkened where they were multiplied by their transparency.
        let is_premultiplied = self
            .references
            .iter()
            .any(|reference| reference.kind == *b"prem" && picture.contains(&reference.from));
        if !is_supported
            || is_premultiplied
            || self.has_oblong_pixels(&picture)
            || self.has_limited_range(&picture)
            || self.has_unusual_profile(&picture)
        {
            return Contents::UnsupportedHeic;
        }
        let Some(dimensions) = self.dimensions() else {
            return Contents::Damaged;
        };
        let Some(bits_per_channel) = self.bits_per_channel(&picture) else {
            return Contents::Damaged;
        };
        let known = self.belonging_to_picture();
        // `heif-dec` would round off transparency that's deeper than the colours.
        if self.bits_per_channel(&known) > Some(bits_per_channel) {
            return Contents::UnsupportedHeic;
        }

        let has_another_picture = self.items.iter().any(|(number, item)| {
            // `heif-dec` takes a tile that isn't hidden for a picture of its own.
            let is_shown_tile = !item.is_hidden
                && self
                    .references
                    .iter()
                    .any(|reference| reference.kind == *b"dimg" && reference.to.contains(number));
            !item.is_metadata() && (is_shown_tile || !known.contains(number))
        });
        let extra = extra.max(has_another_picture.then_some(Extra::Picture));
        let (colours, range) = self.colours(&picture);
        Contents::Image(Image::Heic {
            colours,
            dimensions,
            features: Features {
                bits_per_channel,
                extra,
                has_risky_profile: !self.profiles(&picture).all(icc::can_be_kept_in_jxl),
                // It could only store them as a profile, which `heif-dec` doesn't make from numbers.
                loses_colours_as_webp: matches!(colours, ImageColours::Numbered { .. }),
                range,
            },
            has_exif: self.items.values().any(|item| item.kind == EXIF),
            has_xmp: self.items.values().any(Item::is_xmp),
        })
    }

    /// Whether the main picture has at most one piece of EXIF data and one of XMP, both linked to it
    /// and of an ordinary size.
    fn has_simple_metadata(&self) -> bool {
        let is_linked = |number: u32| {
            self.references.iter().any(|reference| {
                reference.kind == *b"cdsc"
                    && reference.from == number
                    && reference.to.contains(&self.primary)
            })
        };
        let exif = self.items.iter().filter(|(_, item)| item.kind == EXIF);
        let xmp = self.items.iter().filter(|(_, item)| item.is_xmp());
        let is_repeated = exif.clone().count() > 1 || xmp.clone().count() > 1;
        !self.has_xml_box
            && !is_repeated
            && exif
                .chain(xmp)
                .all(|(&number, item)| is_linked(number) && !item.location.is_longer(MOST_METADATA))
    }

    /// Whether pixels are shown wider or taller than they are, which `heif-dec` passes over.
    fn has_oblong_pixels(&self, picture: &[u32]) -> bool {
        picture
            .iter()
            .flat_map(|&number| self.properties(number, *b"pasp"))
            .any(|mut fields| fields.u32() != fields.u32())
    }

    /// Whether black and white are said to be stored as less than the darkest and lightest values.
    /// `heif-dec` believes it, but some cameras say so when it isn't true of the pixels.
    fn has_limited_range(&self, picture: &[u32]) -> bool {
        const FULL_RANGE: u8 = 1 << 7;
        const NUMBERS_LENGTH: usize = 6;
        picture
            .iter()
            .flat_map(|&number| self.properties(number, *b"colr"))
            .filter_map(|fields| fields.0.strip_prefix(b"nclx")?.get(NUMBERS_LENGTH))
            .any(|range| range & FULL_RANGE == 0)
    }

    /// Whether a colour profile is for something other than the RGB pixels that `heif-dec` writes, is
    /// damaged, or is too large to keep.
    fn has_unusual_profile(&self, picture: &[u32]) -> bool {
        self.profiles(picture).any(|profile| {
            profile.len() as u64 > MOST_METADATA
                || !describes_rgb(profile)
                || icc::is_damaged(profile)
        })
    }

    fn profiles(&self, picture: &[u32]) -> impl Iterator<Item = &'a [u8]> {
        picture
            .iter()
            .flat_map(|&number| self.properties(number, *b"colr"))
            .filter_map(|mut fields| {
                let kind = fields.array()?;
                [*b"prof", *b"rICC"].contains(&kind).then_some(fields.0)
            })
    }

    /// The main picture, followed by the tiles that it's made of.
    fn parts_of_picture(&self) -> Vec<u32> {
        let tiles = self
            .references
            .iter()
            .filter(|reference| reference.kind == *b"dimg" && reference.from == self.primary)
            .flat_map(|reference| &reference.to);
        [self.primary].iter().chain(tiles).copied().collect()
    }

    /// Everything that the main picture is made of, with its transparency and thumbnails.
    fn belonging_to_picture(&self) -> HashSet<u32> {
        let mut known = HashSet::from([self.primary]);
        loop {
            let known_before = known.len();
            for Reference { from, kind, to } in &self.references {
                match kind {
                    b"dimg" if known.contains(from) => known.extend(to),
                    b"auxl" if !self.is_transparency(*from) => {}
                    b"auxl" | b"thmb" if to.iter().any(|number| known.contains(number)) => {
                        known.insert(*from);
                    }
                    _ => {}
                }
            }
            if known.len() == known_before {
                return known;
            }
        }
    }

    fn is_transparency(&self, number: u32) -> bool {
        self.properties(number, *b"auxC")
            .any(|mut fields| fields.version().is_some() && ALPHA_KINDS.contains(&fields.text()))
    }

    /// The size as displayed, after the changes that apply to the main picture, in their order.
    fn dimensions(&self) -> Option<Dimensions> {
        let mut stored = self.properties(self.primary, *b"ispe").next()?;
        stored.version()?;
        let width = stored.u32()?;
        let height = stored.u32()?;
        let mut size = Dimensions { height, width };
        for part in &self.items.get(&self.primary)?.properties {
            let mut fields = Fields(part.contents);
            match &part.kind {
                b"clap" => {
                    let width = fields.rounded_fraction()?;
                    let height = fields.rounded_fraction()?;
                    size = Dimensions { height, width };
                }
                b"irot" => {
                    let is_sideways = fields.u8()? & 1 == 1;
                    if is_sideways {
                        size = size.displayed(Orientation::QUARTER_TURN);
                    }
                }
                _ => {}
            }
        }
        Some(size)
    }

    fn bits_per_channel<'n>(&self, items: impl IntoIterator<Item = &'n u32>) -> Option<u32> {
        items
            .into_iter()
            .flat_map(|&number| self.properties(number, *b"hvcC"))
            .filter_map(|fields| fields.0.get(BIT_DEPTHS))
            .flatten()
            .map(|depth| u32::from(depth & 0b111) + 8)
            .max()
    }

    /// A profile decides the colours even if there are numbers too.
    fn colours(&self, picture: &[u32]) -> (ImageColours, Range) {
        let mut colours = ImageColours::Undescribed;
        let mut range = Range::Standard;
        let described = picture
            .iter()
            .flat_map(|&number| self.properties(number, *b"colr"));
        for mut fields in described {
            match &fields.array().unwrap_or_default() {
                b"nclx" => {
                    let (Some(primaries), Some(curve)) = (fields.u16(), fields.u16()) else {
                        continue;
                    };
                    range = range.max(Range::of_curve(curve.into()));
                    if colours == ImageColours::Undescribed {
                        colours = ImageColours::numbered(primaries, curve);
                    }
                }
                b"prof" | b"rICC" => {
                    range = range.max(Range::of_profile(fields.0));
                    colours = ImageColours::Profile;
                }
                _ => {}
            }
        }
        (colours, range)
    }

    fn properties(&self, number: u32, kind: [u8; 4]) -> impl Iterator<Item = Fields<'a>> {
        self.items
            .get(&number)
            .into_iter()
            .flat_map(|item| &item.properties)
            .filter(move |part| part.kind == kind)
            .map(|part| Fields(part.contents))
    }
}

fn read_items(contents: &[u8]) -> Option<HashMap<u32, Item<'_>>> {
    let mut fields = Fields(contents);
    if fields.version()? == 0 {
        fields.u16()?;
    } else {
        fields.u32()?;
    }
    parts(fields.0)?
        .into_iter()
        .filter(|part| part.kind == *b"infe")
        .map(|part| {
            let mut fields = Fields(part.contents);
            let [version, _, _, flags] = fields.array()?;
            if version < 2 {
                return None;
            }
            let number = fields.item_number(version > 2)?;
            let _protection = fields.u16()?;
            let mut item = Item {
                is_hidden: flags & 1 == 1,
                kind: fields.array()?,
                ..Item::default()
            };
            if item.kind == MIME {
                let _name = fields.text();
                item.content_type = fields.text();
                item.is_compressed = !fields.text().is_empty();
            }
            Some((number, item))
        })
        .collect()
}

fn read_locations(contents: &[u8], items: &mut HashMap<u32, Item>) -> Option<()> {
    let mut fields = Fields(contents);
    let version = fields.version()?;
    let [sizes, more_sizes] = fields.array()?;
    let count = fields.item_number(version > 1)?;
    for _ in 0..count {
        let number = fields.item_number(version > 1)?;
        let place = if version == 0 {
            Place::File
        } else {
            match fields.u16()? & 0xF {
                0 => Place::File,
                1 => Place::Inline,
                _ => Place::Other,
            }
        };
        let _file = fields.u16()?;
        let base = fields.number(more_sizes >> 4)?;
        let extent_count = fields.u16()?;
        let mut extents = Vec::new();
        for _ in 0..extent_count {
            if version > 0 {
                fields.number(more_sizes & 0xF)?;
            }
            let offset = base.checked_add(fields.number(sizes >> 4)?)?;
            extents.push((offset, fields.number(sizes & 0xF)?));
        }
        if let Some(item) = items.get_mut(&number) {
            item.location = Location { extents, place };
        }
    }
    Some(())
}

/// Reads the properties, and which items have each one.
fn read_properties<'a>(contents: &'a [u8], items: &mut HashMap<u32, Item<'a>>) -> Option<()> {
    let boxes = parts(contents)?;
    let list = boxes.iter().find(|part| part.kind == *b"ipco")?;
    let properties = parts(list.contents)?;
    for owners in boxes.iter().filter(|part| part.kind == *b"ipma") {
        let mut fields = Fields(owners.contents);
        let [version, _, _, flags] = fields.array()?;
        let has_long_places = flags & 1 == 1;
        for _ in 0..fields.u32()? {
            let number = fields.item_number(version > 0)?;
            for _ in 0..fields.u8()? {
                // The highest bit says whether the property is essential.
                let place = if has_long_places {
                    usize::from(fields.u16()? & 0x7FFF)
                } else {
                    usize::from(fields.u8()? & 0x7F)
                };
                // They're counted from 1, and 0 means none.
                let property = place.checked_sub(1).map(|index| properties.get(index));
                if let (Some(property), Some(item)) = (property, items.get_mut(&number)) {
                    item.properties.push(*property?);
                }
            }
        }
    }
    Some(())
}

fn read_references(contents: &[u8]) -> Option<Vec<Reference>> {
    let mut fields = Fields(contents);
    let has_long_numbers = fields.version()? > 0;
    parts(fields.0)?
        .into_iter()
        .map(|part| {
            let mut fields = Fields(part.contents);
            let from = fields.item_number(has_long_numbers)?;
            let count = fields.u16()?;
            let to = (0..count)
                .map(|_| fields.item_number(has_long_numbers))
                .collect::<Option<_>>()?;
            Some(Reference {
                from,
                kind: part.kind,
                to,
            })
        })
        .collect()
}

/// Splits the contents of a box into the boxes inside it. Gives nothing if one is cut short.
fn parts(mut contents: &[u8]) -> Option<Vec<Part<'_>>> {
    let mut parts = Vec::new();
    while !contents.is_empty() {
        let mut fields = Fields(contents);
        let mut length = u64::from(fields.u32()?);
        let kind = fields.array()?;
        if length == 1 {
            length = fields.number(8)?;
        }
        let end = match length {
            0 => contents.len(),
            _ => usize::try_from(length).ok()?,
        };
        let start = contents.len() - fields.0.len();
        parts.push(Part {
            contents: contents.get(start..end)?,
            kind,
        });
        contents = &contents[end..];
    }
    Some(parts)
}

/// Reads fields in turn, giving nothing at the end.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (array, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*array)
    }

    fn u8(&mut self) -> Option<u8> {
        self.array().map(u8::from_be_bytes)
    }

    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_be_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_be_bytes)
    }

    fn number(&mut self, length: u8) -> Option<u64> {
        match length {
            0 => Some(0),
            4 => self.u32().map(u64::from),
            8 => self.array().map(u64::from_be_bytes),
            _ => None,
        }
    }

    fn item_number(&mut self, is_long: bool) -> Option<u32> {
        if is_long {
            self.u32()
        } else {
            self.u16().map(u32::from)
        }
    }

    /// Reads a width or height stored as one number over another.
    fn rounded_fraction(&mut self) -> Option<u32> {
        let numerator = u64::from(self.u32()?);
        let denominator = u64::from(self.u32()?);
        let rounded = (numerator + denominator / 2).checked_div(denominator)?;
        rounded.try_into().ok()
    }

    /// Reads up to the next zero, and passes over it.
    fn text(&mut self) -> &'a [u8] {
        let mut halves = self.0.splitn(2, |&byte| byte == 0);
        let text = halves.next().unwrap_or_default();
        self.0 = halves.next().unwrap_or_default();
        text
    }

    /// Reads a box's version, and passes over its flags.
    fn version(&mut self) -> Option<u8> {
        self.array().map(|[version, _, _, _]| version)
    }
}
