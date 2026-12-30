use super::Extra;
use super::xmp::{self, Namespace, Packet, Property, Value, is_allowed};

/// The usual kind of Photoshop's resources.
const KIND: [u8; 4] = *b"8BIM";
const IPTC: [u8; 2] = [0x04, 0x04];
const CODED_CHARACTER_SET: [u8; 2] = [1, 90];
const ESCAPE: u8 = 0x1B;
/// Chooses ASCII, which IPTC starts out with anyway.
const ASCII: &[u8] = &[ESCAPE, b'(', b'B'];
/// The control function that ISO 2022 gives to UTF-8.
const UTF_8: &[u8] = &[ESCAPE, b'%', b'G'];

/// Where the IPTC Photo Metadata Standard puts each field of the older format in XMP, by its number
/// in that format's second record. The date of digitising is only in Adobe's XMP Specification.
const FIELDS: [(u8, Namespace, &str, Form); 24] = [
    (4, Namespace::IptcCore, "IntellectualGenre", Form::Genre),
    (5, Namespace::DublinCore, "title", Form::AnyLanguage),
    (10, Namespace::Photoshop, "Urgency", Form::Text),
    (12, Namespace::IptcCore, "SubjectCode", Form::SubjectCodes),
    (15, Namespace::Photoshop, "Category", Form::Text),
    (
        20,
        Namespace::Photoshop,
        "SupplementalCategories",
        Form::Unordered,
    ),
    (25, Namespace::DublinCore, "subject", Form::Unordered),
    (40, Namespace::Photoshop, "Instructions", Form::Text),
    (
        55,
        Namespace::Photoshop,
        "DateCreated",
        Form::DateAndTime { time: 60 },
    ),
    (
        62,
        Namespace::Xmp,
        "CreateDate",
        Form::DateAndTime { time: 63 },
    ),
    (80, Namespace::DublinCore, "creator", Form::Ordered),
    (85, Namespace::Photoshop, "AuthorsPosition", Form::Text),
    (90, Namespace::Photoshop, "City", Form::Text),
    (92, Namespace::IptcCore, "Location", Form::Text),
    (95, Namespace::Photoshop, "State", Form::Text),
    (100, Namespace::IptcCore, "CountryCode", Form::Text),
    (101, Namespace::Photoshop, "Country", Form::Text),
    (
        103,
        Namespace::Photoshop,
        "TransmissionReference",
        Form::Text,
    ),
    (105, Namespace::Photoshop, "Headline", Form::Text),
    (110, Namespace::Photoshop, "Credit", Form::Text),
    (115, Namespace::Photoshop, "Source", Form::Text),
    (116, Namespace::DublinCore, "rights", Form::AnyLanguage),
    (120, Namespace::DublinCore, "description", Form::AnyLanguage),
    (122, Namespace::Photoshop, "CaptionWriter", Form::Text),
];

#[derive(Clone, Copy)]
enum Form {
    AnyLanguage,
    /// The time is in a field of its own.
    DateAndTime {
        time: u8,
    },
    Genre,
    Ordered,
    SubjectCodes,
    Text,
    Unordered,
}

impl Form {
    /// Gives the numbers of the fields that XMP has room for only one value of.
    fn single_fields(self, number: u8) -> impl Iterator<Item = u8> {
        let numbers = match self {
            Self::Ordered | Self::SubjectCodes | Self::Unordered => [None, None],
            Self::DateAndTime { time } => [Some(number), Some(time)],
            Self::AnyLanguage | Self::Genre | Self::Text => [Some(number), None],
        };
        numbers.into_iter().flatten()
    }
}

/// Adds the fields that a photo has only as IPTC, among Photoshop's resources or in a block of its own,
/// to its XMP. Gives nothing if there are none, or says what stops them from being added.
pub fn add_to_xmp(
    resources: &[u8],
    block: Option<&[u8]>,
    packets: &[Vec<u8>],
) -> Result<Option<Vec<u8>>, Extra> {
    let iptc = Iptc::find(resources, block).ok_or(Extra::IptcUnreadable)?;
    let mut fields = FIELDS
        .iter()
        .filter(|(number, ..)| iptc.values([2, *number]).next().is_some())
        .peekable();
    if fields.peek().is_none() {
        return Ok(None);
    }
    let packet = match packets {
        [] => Packet::read(xmp::EMPTY),
        [packet] => Packet::read(packet),
        _ => None,
    };
    let packet = packet.ok_or(Extra::IptcUnreadable)?;
    let mut properties = Vec::new();
    for &(number, namespace, name, form) in fields {
        if packet.texts(namespace, name).is_some() {
            continue;
        }
        if let Some(value) = iptc.value(number, form)? {
            properties.push(Property {
                name,
                namespace,
                value,
            });
        }
    }
    Ok((!properties.is_empty()).then(|| packet.with(&properties)))
}

/// Whether an original's XMP leaves out nothing that its IPTC says in the fields that both have. Fails if
/// the IPTC says something that XMP has no way to, such as with a field that repeats but has one place.
pub fn agrees_with_xmp(
    resources: &[u8],
    block: Option<&[u8]>,
    xmp: Option<&[u8]>,
) -> Result<bool, Extra> {
    let iptc = Iptc::find(resources, block).ok_or(Extra::IptcUnreadable)?;
    let packet = xmp.and_then(Packet::read);
    let mut agrees = true;
    for &(number, namespace, name, form) in &FIELDS {
        if form
            .single_fields(number)
            .any(|number| iptc.has_several(number))
        {
            return Err(Extra::IptcUnreadable);
        }
        let in_iptc = iptc.value(number, form)?;
        if let Form::DateAndTime { time } = form
            && !iptc.is_all_in(in_iptc.as_ref(), number, time)
        {
            return Err(Extra::IptcUnreadable);
        }
        let texts = packet
            .as_ref()
            .and_then(|packet| packet.texts(namespace, name));
        let Some(in_xmp) = texts else {
            continue;
        };
        let mut in_iptc = in_iptc.iter().flat_map(Value::texts);
        let is_in_xmp = |text: &String| {
            let mut in_xmp = in_xmp.iter().map(|text| text.trim());
            match form {
                // XMP can be more exact.
                Form::DateAndTime { .. } => {
                    in_xmp.any(|date| to_the_second(date).starts_with(text))
                }
                _ => in_xmp.any(|found| found == text.trim() || is_cut(text, found, number)),
            }
        };
        agrees &= in_iptc.all(is_in_xmp);
    }
    Ok(agrees)
}

/// Whether Photoshop's resources seem to have one with this number among them, readable or not.
pub fn has_resource(resources: &[u8], number: [u8; 2]) -> bool {
    let start = [&KIND[..], &number].concat();
    resources.windows(start.len()).any(|bytes| bytes == start)
}

#[derive(Clone, Copy)]
enum Encoding {
    Ascii,
    Unknown,
    Utf8,
}

#[derive(Default)]
struct Iptc<'a> {
    /// Each with the numbers of its record and itself.
    fields: Vec<([u8; 2], &'a [u8])>,
}

impl<'a> Iptc<'a> {
    /// Gives nothing if there's IPTC that can't be read, or two blocks that differ.
    fn find(resources: &'a [u8], block: Option<&'a [u8]>) -> Option<Self> {
        let mut blocks = if has_resource(resources, IPTC) {
            read_blocks(resources)?
        } else {
            Vec::new()
        };
        blocks.extend(block);
        blocks.dedup_by_key(|block| without_padding(block));
        match blocks[..] {
            [] => Some(Self::default()),
            [block] => Self::read(block),
            _ => None,
        }
    }

    fn read(mut block: &'a [u8]) -> Option<Self> {
        const IS_LONG: u16 = 0x8000;
        const MARKER: u8 = 0x1C;

        let mut fields = Vec::new();
        while !is_padding(block) {
            let (&[MARKER, record, number, l1, l2], mut rest) = block.split_first_chunk()? else {
                return None;
            };
            let mut length = usize::from(u16::from_be_bytes([l1, l2]));
            if length >= IS_LONG.into() {
                let digits;
                (digits, rest) = rest.split_at_checked(length - usize::from(IS_LONG))?;
                length = digits.iter().try_fold(0_usize, |length, &digit| {
                    length.checked_mul(256)?.checked_add(digit.into())
                })?;
            }
            let value;
            (value, block) = rest.split_at_checked(length)?;
            fields.push(([record, number], value));
        }
        Some(Self { fields })
    }

    /// Gives every value of a field that isn't blank, without the zeros that some software ends it
    /// with.
    fn values(&self, field: [u8; 2]) -> impl Iterator<Item = &'a [u8]> {
        self.fields
            .iter()
            .filter(move |(found, _)| *found == field)
            .map(|(_, value)| without_padding(value))
            .filter(|value| !value.trim_ascii().is_empty())
    }

    /// Whether a field has values that differ.
    fn has_several(&self, number: u8) -> bool {
        let mut values = self.values([2, number]);
        let first = values.next();
        values.any(|value| Some(value) != first)
    }

    /// Whether the form that XMP uses for a date and time has all of both.
    fn is_all_in(&self, moment: Option<&Value>, date: u8, time: u8) -> bool {
        let moment = moment.and_then(|moment| moment.texts().first());
        let moment = moment.map_or("", String::as_str);
        let (day, clock) = moment.split_once('T').unwrap_or((moment, ""));
        let day = format!("{:0<8}", day.replace('-', ""));
        let has_time = self.values([2, time]).next().is_some();
        self.values([2, date]).all(|date| date == day.as_bytes()) && has_time != clock.is_empty()
    }

    fn value(&self, number: u8, form: Form) -> Result<Option<Value>, Extra> {
        let encoding = self.encoding();
        let texts = || {
            self.values([2, number])
                .map(|value| decode(value, encoding))
                .collect::<Result<_, _>>()
        };
        // Fields that shouldn't repeat keep their first value, as do those with room for one in XMP.
        let first = |number| self.values([2, number]).next();
        let first_text = || {
            first(number)
                .map(|value| decode(value, encoding))
                .transpose()
        };
        Ok(match form {
            Form::AnyLanguage => first_text()?.map(Value::AnyLanguage),
            Form::DateAndTime { time } => match first(number) {
                Some(date) => date_in_xmp(date, first(time))?.map(Value::Text),
                None => None,
            },
            Form::Genre => first_text()?
                .map(|genre| without_number(&genre).to_owned())
                .filter(|genre| !genre.is_empty())
                .map(Value::Text),
            Form::Ordered => Some(Value::Ordered(texts()?)),
            Form::SubjectCodes => {
                let codes = self.values([2, number]).map(subject_code);
                let codes: Option<_> = codes.collect();
                Some(Value::Unordered(codes.ok_or(Extra::IptcUnreadable)?))
            }
            Form::Text => first_text()?.map(Value::Text),
            Form::Unordered => Some(Value::Unordered(texts()?)),
        })
    }

    fn encoding(&self) -> Encoding {
        let marker = self.values(CODED_CHARACTER_SET).next().unwrap_or_default();
        if marker == UTF_8 {
            return Encoding::Utf8;
        }
        match marker.strip_prefix(ASCII).unwrap_or(marker) {
            // Each of these markers adds characters to ASCII without changing any.
            [] | [ESCAPE, b'-'..=b'/', _] => Encoding::Ascii,
            _ => Encoding::Unknown,
        }
    }
}

/// Finds every block of IPTC among Photoshop's resources, which each have a kind, a number, a name, and
/// contents, padded to an even length.
fn read_blocks(mut resources: &[u8]) -> Option<Vec<&[u8]>> {
    const KINDS: [[u8; 4]; 5] = [KIND, *b"AgHg", *b"DCSR", *b"MeSa", *b"PHUT"];

    let mut blocks = Vec::new();
    while !is_padding(resources) {
        let (kind, rest) = resources.split_first_chunk()?;
        let (number, rest) = rest.split_first_chunk()?;
        let name_length = usize::from(*rest.first()?) + 1;
        let rest = rest.get(name_length.next_multiple_of(2)..)?;
        let (length, rest) = rest.split_first_chunk()?;
        let length = u32::from_be_bytes(*length) as usize;
        let contents = rest.get(..length)?;
        if !KINDS.contains(kind) {
            return None;
        }
        if *kind == KIND && *number == IPTC {
            blocks.push(contents);
        }
        resources = rest.get(length.next_multiple_of(2)..).unwrap_or_default();
    }
    Some(blocks)
}

fn is_padding(bytes: &[u8]) -> bool {
    bytes.iter().all(|&byte| byte == 0)
}

pub fn without_padding(bytes: &[u8]) -> &[u8] {
    let last = bytes.iter().rposition(|&byte| byte != 0);
    &bytes[..last.map_or(0, |last| last + 1)]
}

fn decode(value: &[u8], encoding: Encoding) -> Result<String, Extra> {
    match encoding {
        Encoding::Ascii if !value.is_ascii() => return Err(Extra::IptcEncoding),
        Encoding::Unknown => return Err(Extra::IptcEncoding),
        Encoding::Ascii | Encoding::Utf8 => {}
    }
    str::from_utf8(value)
        .ok()
        .filter(|text| text.chars().all(is_allowed))
        // XML would read these the same way.
        .map(|text| text.replace("\r\n", "\n").replace('\r', "\n"))
        .ok_or(Extra::IptcUnreadable)
}

/// XMP holds only the name of a genre such as `027:Actuality`.
fn without_number(genre: &str) -> &str {
    match genre.split_once(':') {
        Some((number, name)) if is_digits(number.as_bytes(), 3) => name,
        _ if is_digits(genre.as_bytes(), 3) => "",
        _ => genre,
    }
}

/// XMP holds only the code of a subject such as `IPTC:01002003:Subject:Matter:Detail`.
fn subject_code(subject: &[u8]) -> Option<String> {
    let code = subject
        .split(|&byte| byte == b':')
        .find(|part| is_digits(part, 8))?;
    String::from_utf8(code.to_vec()).ok()
}

/// Turns a date such as `19900127` and a time such as `133015+0100` into the form that XMP uses.
/// Zeros stand for a year, month, or day that isn't known.
fn date_in_xmp(date: &[u8], time: Option<&[u8]>) -> Result<Option<String>, Extra> {
    let date = str::from_utf8(date)
        .ok()
        .filter(|date| is_digits(date.as_bytes(), 8))
        .ok_or(Extra::IptcUnreadable)?;
    let (year, month, day) = (&date[..4], &date[4..6], &date[6..]);
    if month > "12" || day > "31" {
        return Err(Extra::IptcUnreadable);
    }
    Ok(match (year, month, day) {
        ("0000", ..) => None,
        (_, "00", _) => Some(year.to_owned()),
        (_, _, "00") => Some(format!("{year}-{month}")),
        _ => {
            let time = time.map_or(Some(String::new()), time_in_xmp);
            let time = time.ok_or(Extra::IptcUnreadable)?;
            Some(format!("{year}-{month}-{day}{time}"))
        }
    })
}

/// Whether a text is the start of a longer one, as much as a field has room for.
fn is_cut(text: &str, whole: &str, number: u8) -> bool {
    let limit = match number {
        15 | 100 => 3,
        5 | 25 | 101 => 64,
        116 => 128,
        40 | 105 => 256,
        120 => 2000,
        _ => 32,
    };
    let rest = whole.strip_prefix(text);
    let next = rest.and_then(|rest| rest.chars().next());
    text.len() <= limit && next.is_some_and(|next| text.len() + next.len_utf8() > limit)
}

/// Writes a date from XMP as `date_in_xmp` does.
fn to_the_second(date: &str) -> String {
    const LENGTH_WITHOUT_SECONDS: usize = 5;

    let Some((day, time)) = date.split_once('T') else {
        return date.to_owned();
    };
    let (clock, zone) = time.split_at(time.find(['+', '-', 'Z']).unwrap_or(time.len()));
    let (clock, _) = clock.split_once('.').unwrap_or((clock, ""));
    let seconds = if clock.len() == LENGTH_WITHOUT_SECONDS {
        ":00"
    } else {
        ""
    };
    let zone = if zone == "Z" { "+00:00" } else { zone };
    format!("{day}T{clock}{seconds}{zone}")
}

fn time_in_xmp(time: &[u8]) -> Option<String> {
    let (clock, zone) = time.split_at_checked(6)?;
    if !is_digits(clock, 6) {
        return None;
    }
    let clock = str::from_utf8(clock).ok()?;
    let (hour, minute, second) = (&clock[..2], &clock[2..4], &clock[4..]);
    if hour > "23" || minute > "59" || second > "59" {
        return None;
    }
    let zone = match zone {
        [] => String::new(),
        [b'+' | b'-', offset @ ..] if is_digits(offset, 4) => {
            let zone = str::from_utf8(zone).ok()?;
            format!("{}:{}", &zone[..3], &zone[3..])
        }
        _ => return None,
    };
    Some(format!("T{hour}:{minute}:{second}{zone}"))
}

fn is_digits(text: &[u8], length: usize) -> bool {
    text.len() == length && text.iter().all(u8::is_ascii_digit)
}
