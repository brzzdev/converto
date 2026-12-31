use std::io::{self, Read, Seek, SeekFrom};
use std::ops::{self, RangeInclusive};

use super::exif::{self, ByteOrder, ENTRY_LENGTH, EXIF, INTEROPERABILITY};
use super::{
    Contents, Coordinates, Dimensions, Extra, Features, Format, Image, MetadataWithIptc,
    Orientation, Range, TiffProblem, colours_of, describes_rgb, extra, icc, iptc, xmp,
};

const SIGNATURES: [&[u8]; 4] = [b"II*\0", b"II+\0", b"MM\0*", b"MM\0+"];

const KIND_OF_PICTURE: u16 = 254;
const OLD_KIND_OF_PICTURE: u16 = 255;
const WIDTH: u16 = 256;
const HEIGHT: u16 = 257;
const BITS_PER_SAMPLE: u16 = 258;
const COMPRESSION: u16 = 259;
const COLOURS: u16 = 262;
const FILL_ORDER: u16 = 266;
const MAKE: u16 = 271;
const STRIP_OFFSETS: u16 = 273;
const ORIENTATION: u16 = 274;
const SAMPLES_PER_PIXEL: u16 = 277;
const ROWS_PER_STRIP: u16 = 278;
const STRIP_LENGTHS: u16 = 279;
const HORIZONTAL_RESOLUTION: u16 = 282;
const PLANES: u16 = 284;
const CURVES: u16 = 301;
const PREDICTOR: u16 = 317;
const WHITE: u16 = 318;
const PRIMARIES: u16 = 319;
const TILE_WIDTH: u16 = 322;
const OTHER_PICTURES: u16 = 330;
const EXTRA_SAMPLES: u16 = 338;
const SAMPLE_FORMAT: u16 = 339;
const BLACK_AND_WHITE: u16 = 532;
const XMP: u16 = 700;
const FIRST_PRIVATE_TAG: u16 = 0x8000;
const IPTC: u16 = 33723;
const PHOTOSHOP_RESOURCES: u16 = 34377;
const PROFILE: u16 = 34675;
const GPS: u16 = 34853;
const CAMERA_DATA: u16 = 37500;
const LAYERS: u16 = 37724;
const DNG_VERSION: u16 = 50706;

/// Those that say how the pixels are stored, or that a result keeps outside its EXIF data.
const NOT_COPIED: [u16; 23] = [
    KIND_OF_PICTURE,
    OLD_KIND_OF_PICTURE,
    WIDTH,
    HEIGHT,
    BITS_PER_SAMPLE,
    COMPRESSION,
    COLOURS,
    263, // How dots stood for grey
    FILL_ORDER,
    STRIP_OFFSETS,
    SAMPLES_PER_PIXEL,
    ROWS_PER_STRIP,
    STRIP_LENGTHS,
    280, // Lowest level
    281, // Highest level
    PLANES,
    PREDICTOR,
    EXTRA_SAMPLES,
    SAMPLE_FORMAT,
    XMP,
    IPTC,
    PHOTOSHOP_RESOURCES,
    PROFILE,
];
/// Those that change which colours the levels stand for, unless there's a profile.
const CALIBRATION: [u16; 4] = [CURVES, WHITE, PRIMARIES, BLACK_AND_WHITE];
/// Those that mean the same in EXIF data.
const COPIED: [u16; 28] = [
    269, // Name of the document
    270, // Description
    MAKE,
    272, // Model
    ORIENTATION,
    HORIZONTAL_RESOLUTION,
    283,   // Vertical resolution
    285,   // Name of the page
    286,   // Horizontal place on the page
    287,   // Vertical place on the page
    296,   // Unit of the resolution
    297,   // Number of the page
    305,   // Software
    306,   // Date
    315,   // Artist
    316,   // Computer
    18246, // Rating
    18249, // Rating in hundredths
    20752, // Unit of the resolution, from Windows
    20753, // Horizontal resolution, from Windows
    20754, // Vertical resolution, from Windows
    33432, // Copyright
    37510, // Comment
    40091, // Title, from Windows
    40092, // Comment, from Windows
    40093, // Author, from Windows
    40094, // Keywords, from Windows
    40095, // Subject, from Windows
];
/// Those that the EXIF standard defines for each directory of its own.
const EXIF_TAGS: [RangeInclusive<u16>; 15] = [
    33434..=33437,
    34850..=34869,
    36864..=36882,
    37121..=37122,
    37377..=37396,
    CAMERA_DATA..=CAMERA_DATA,
    37510..=37522,
    37888..=37893,
    40960..=INTEROPERABILITY,
    41483..=41495,
    41728..=41730,
    41985..=41996,
    42016..=42044,
    42080..=42082,
    42240..=42240,
];
const GPS_TAGS: RangeInclusive<u16> = 0..=31;
const INTEROPERABILITY_TAGS: [u16; 5] = [1, 2, 4096, 4097, 4098];
/// Those of photo editors, printing, and maps that never come from a raw photo.
const ORDINARY_PRIVATE_TAGS: [u16; 10] = [
    33550,  // GeoTIFF's scale
    33922,  // GeoTIFF's tie points
    34264,  // GeoTIFF's transformation
    34735,  // GeoTIFF's keys
    34736,  // GeoTIFF's numbers
    34737,  // GeoTIFF's text
    LAYERS, // Photoshop's
    42112,  // GDAL's metadata
    42113,  // GDAL's empty value
    50341,  // How to print it
];

/// The numbers of Photoshop's resources that can hold details, each with the tag that apps go by
/// instead if there is one.
const DETAILS_IN_RESOURCES: [([u8; 2], Option<u16>); 5] = [
    ([0x03, 0xED], Some(HORIZONTAL_RESOLUTION)),
    ([0x04, 0x0F], Some(PROFILE)),
    ([0x04, 0x22], None), // EXIF data
    ([0x04, 0x23], None), // More EXIF data
    ([0x04, 0x24], None), // XMP
];

pub fn is_signature(header: &[u8]) -> bool {
    SIGNATURES
        .iter()
        .any(|signature| header.starts_with(signature))
}

/// Goes by the first directory.
pub fn read_header(file: &mut (impl Read + Seek)) -> io::Result<Contents> {
    let mut tiff = match problem_apart(Tiff::open(file))? {
        Err(problem) => {
            let format = Format::RawOrTiff;
            return Ok(Contents::UnsuitableTiff { format, problem });
        }
        Ok(tiff) => tiff,
    };
    Ok(match problem_apart(tiff.picture())? {
        Err(problem) => Contents::UnsuitableTiff {
            format: tiff.first.likely_format(problem),
            problem,
        },
        Ok(image) => Contents::Image(image),
    })
}

pub fn read_metadata(
    file: &mut (impl Read + Seek),
) -> io::Result<Result<MetadataWithIptc, TiffProblem>> {
    problem_apart(Tiff::open(file).and_then(|mut tiff| tiff.metadata()))
}

pub fn read_profile(
    file: &mut (impl Read + Seek),
) -> io::Result<Result<Option<Vec<u8>>, TiffProblem>> {
    problem_apart(Tiff::open(file).and_then(|mut tiff| tiff.contents_of(PROFILE)))
}

/// Adds up the metadata that every result keeps, and what it takes to keep IPTC as XMP.
pub fn metadata_size(file: &mut (impl Read + Seek)) -> io::Result<u64> {
    let found =
        Tiff::open(file).and_then(|mut tiff| Ok((tiff.contents_of(PROFILE)?, tiff.metadata()?)));
    let Ok((profile, metadata)) = problem_apart(found)? else {
        return Ok(0);
    };
    let with_iptc = metadata.xmp_with_iptc.ok().flatten();
    let kept = [metadata.exif, profile, with_iptc.or(metadata.xmp)];
    let sizes = kept.iter().flatten().map(|contents| contents.len() as u64);
    Ok(sizes.sum())
}

type Reading<T> = Result<T, Refusal>;

enum Refusal {
    File(io::Error),
    Problem(TiffProblem),
}

impl From<Extra> for Refusal {
    fn from(extra: Extra) -> Self {
        Self::Problem(TiffProblem::Extra(extra))
    }
}

impl From<TiffProblem> for Refusal {
    fn from(problem: TiffProblem) -> Self {
        Self::Problem(problem)
    }
}

impl From<io::Error> for Refusal {
    fn from(error: io::Error) -> Self {
        Self::File(error)
    }
}

fn problem_apart<T>(reading: Reading<T>) -> io::Result<Result<T, TiffProblem>> {
    match reading {
        Err(Refusal::File(error)) => Err(error),
        Err(Refusal::Problem(problem)) => Ok(Err(problem)),
        Ok(found) => Ok(Ok(found)),
    }
}

fn require(is_met: bool, problem: TiffProblem) -> Reading<()> {
    if is_met {
        return Ok(());
    }
    Err(problem.into())
}

/// The types of value that the TIFF standard defines, by number.
mod kind {
    pub const BYTE: u16 = 1;
    const TEXT: u16 = 2;
    pub const SHORT: u16 = 3;
    pub const LONG: u16 = 4;
    const FRACTION: u16 = 5;
    const SIGNED_BYTE: u16 = 6;
    const ANYTHING: u16 = 7;
    const SIGNED_SHORT: u16 = 8;
    const SIGNED_LONG: u16 = 9;
    const SIGNED_FRACTION: u16 = 10;
    const FLOAT: u16 = 11;
    const DOUBLE: u16 = 12;
    pub const DIRECTORY: u16 = 13;

    pub const fn length(kind: u16) -> Option<u64> {
        match kind {
            BYTE | TEXT | SIGNED_BYTE | ANYTHING => Some(1),
            SHORT | SIGNED_SHORT => Some(2),
            LONG | SIGNED_LONG | FLOAT | DIRECTORY => Some(4),
            FRACTION | SIGNED_FRACTION | DOUBLE => Some(8),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct Entry {
    count: u32,
    kind: u16,
    tag: u16,
    /// What it holds if that fits, or else where that is.
    value: [u8; 4],
}

struct Directory {
    entries: Vec<Entry>,
    /// Where the next one is, or 0 for the last.
    next: u32,
}

impl Directory {
    fn find(&self, tag: u16) -> Option<Entry> {
        self.entries.iter().find(|entry| entry.tag == tag).copied()
    }

    fn has(&self, tag: u16) -> bool {
        self.find(tag).is_some()
    }

    fn has_repeats(&self) -> bool {
        let mut tags: Vec<_> = self.entries.iter().map(|entry| entry.tag).collect();
        tags.sort_unstable();
        tags.windows(2).any(|pair| pair[0] == pair[1])
    }

    fn is_known(tag: u16) -> bool {
        NOT_COPIED.contains(&tag)
            || CALIBRATION.contains(&tag)
            || COPIED.contains(&tag)
            || [EXIF, GPS].contains(&tag)
    }

    /// Goes by what raw photos have in their first directory, although some ordinary TIFFs do too.
    fn likely_format(&self, problem: TiffProblem) -> Format {
        if self.has(DNG_VERSION) {
            return Format::Dng;
        }
        let may_be_raw = self.entries.iter().any(|&Entry { tag, .. }| {
            [MAKE, OTHER_PICTURES].contains(&tag)
                || (tag >= FIRST_PRIVATE_TAG
                    && !Self::is_known(tag)
                    && !ORDINARY_PRIVATE_TAGS.contains(&tag))
        });
        if may_be_raw || problem == TiffProblem::RawPhoto {
            Format::RawOrTiff
        } else {
            Format::Tiff
        }
    }
}

struct Tiff<'a, R> {
    file: &'a mut R,
    first: Directory,
    length: u64,
    order: ByteOrder,
    /// Every part of the file that has been read, or holds the picture.
    used: Vec<ops::Range<u64>>,
}

impl<'a, R: Read + Seek> Tiff<'a, R> {
    fn open(file: &'a mut R) -> Reading<Self> {
        let length = file.seek(SeekFrom::End(0))?;
        let first = Directory {
            entries: Vec::new(),
            next: 0,
        };
        let mut tiff = Self {
            file,
            first,
            length,
            // Only until the header says.
            order: ByteOrder::Big,
            used: Vec::new(),
        };
        let header = tiff.read(0, 8)?;
        // A BigTIFF is stored in another way.
        tiff.order = ByteOrder::of(&header).ok_or(TiffProblem::Unusual)?;
        let start = tiff.order.read_u32(&header, 4).unwrap_or_default();
        tiff.first = tiff.directory(start)?;
        Ok(tiff)
    }

    fn read(&mut self, start: u32, length: u64) -> Reading<Vec<u8>> {
        let part = u64::from(start)..u64::from(start).saturating_add(length);
        require(part.end <= self.length, TiffProblem::CutShort)?;
        self.used.push(part);
        self.file.seek(SeekFrom::Start(start.into()))?;
        let mut bytes = Vec::new();
        self.file.take(length).read_to_end(&mut bytes)?;
        require(bytes.len() as u64 == length, TiffProblem::CutShort)?;
        Ok(bytes)
    }

    fn directory(&mut self, start: u32) -> Reading<Directory> {
        let order = self.order;
        let count = self.read(start, 2)?;
        let count = order.read_u16(&count, 0).unwrap_or_default();
        let length = usize::from(count) * ENTRY_LENGTH;
        let after_count = start.checked_add(2).ok_or(TiffProblem::CutShort)?;
        let bytes = self.read(after_count, length as u64 + 4)?;
        let (entries, _) = bytes[..length].as_chunks::<ENTRY_LENGTH>();
        let entries = entries.iter().filter_map(|entry| {
            Some(Entry {
                count: order.read_u32(entry, 4)?,
                kind: order.read_u16(entry, 2)?,
                tag: order.read_u16(entry, 0)?,
                value: *entry.last_chunk()?,
            })
        });
        Ok(Directory {
            entries: entries.collect(),
            next: order.read_u32(&bytes, length).unwrap_or_default(),
        })
    }

    fn contents(&mut self, entry: Entry) -> Reading<Vec<u8>> {
        let each = kind::length(entry.kind).ok_or(TiffProblem::Unusual)?;
        let length = u64::from(entry.count) * each;
        if let Some(value) = usize::try_from(length)
            .ok()
            .and_then(|length| entry.value.get(..length))
        {
            return Ok(value.to_vec());
        }
        let start = self.order.read_u32(&entry.value, 0).unwrap_or_default();
        self.read(start, length)
    }

    fn contents_of(&mut self, tag: u16) -> Reading<Option<Vec<u8>>> {
        let entry = self.first.find(tag);
        entry.map(|entry| self.contents(entry)).transpose()
    }

    fn numbers(&mut self, tag: u16) -> Reading<Option<Vec<u32>>> {
        let Some(entry) = self.first.find(tag) else {
            return Ok(None);
        };
        let order = self.order;
        let contents = self.contents(entry)?;
        let numbers = match entry.kind {
            kind::BYTE => contents.into_iter().map(u32::from).collect(),
            kind::SHORT => (0..contents.len())
                .step_by(2)
                .filter_map(|start| order.read_u16(&contents, start).map(u32::from))
                .collect(),
            kind::LONG => (0..contents.len())
                .step_by(4)
                .filter_map(|start| order.read_u32(&contents, start))
                .collect(),
            _ => return Err(TiffProblem::Unusual.into()),
        };
        Ok(Some(numbers))
    }

    /// Gives nothing if there's no such tag.
    fn number(&mut self, tag: u16) -> Reading<Option<u32>> {
        match self.numbers(tag)?.as_deref() {
            None => Ok(None),
            Some(&[number]) => Ok(Some(number)),
            Some(_) => Err(TiffProblem::Unusual.into()),
        }
    }

    fn required_number(&mut self, tag: u16) -> Reading<u32> {
        let number = self.number(tag)?;
        Ok(number.ok_or(TiffProblem::Unusual)?)
    }

    /// Accepts only what's known to be decoded exactly, and to keep every detail that matters.
    fn picture(&mut self) -> Reading<Image> {
        self.check_that_it_is_the_only_one()?;
        let pixels = self.pixels()?;
        let stored = self.stored_dimensions()?;
        require(stored.fit_in_ffmpeg(), TiffProblem::TooLarge)?;
        let stored_length = self.check_strips(stored, &pixels)?;
        let profile = self.check_colours(pixels.profile_is_for)?;
        let orientation = self.check_metadata()?;
        self.check_for_unlisted_pictures(stored_length)?;
        Ok(Image::Tiff {
            dimensions: stored.displayed(orientation),
            features: Features {
                bits_per_channel: pixels.bits_per_channel,
                has_risky_profile: profile.as_deref().is_some_and(icc::is_risky_in_jxl),
                loses_colours_as_webp: profile
                    .as_deref()
                    .is_some_and(|profile| !describes_rgb(profile)),
                range: profile
                    .as_deref()
                    .map_or(Range::Standard, Range::of_profile),
                ..Features::PLAIN
            },
            is_grey: pixels.are_grey,
            orientation,
        })
    }

    fn check_that_it_is_the_only_one(&mut self) -> Reading<()> {
        const FULL_SIZE: u32 = 1;
        /// The colours that only the sensors of cameras have, one or all of them for each pixel.
        const OF_SENSORS: [u32; 2] = [32803, 34892];

        let is_from_sensor = self
            .number(COLOURS)?
            .is_some_and(|colours| OF_SENSORS.contains(&colours));
        let is_raw = is_from_sensor || self.first.has(DNG_VERSION);
        require(!is_raw, TiffProblem::RawPhoto)?;
        require(!self.first.has_repeats(), TiffProblem::Unusual)?;
        let is_whole_picture = self.number(KIND_OF_PICTURE)?.unwrap_or_default() == 0
            && self.number(OLD_KIND_OF_PICTURE)?.unwrap_or(FULL_SIZE) == FULL_SIZE;
        let is_only_one =
            is_whole_picture && self.first.next == 0 && !self.first.has(OTHER_PICTURES);
        require(is_only_one, TiffProblem::SeveralPictures)?;
        require(!self.first.has(LAYERS), TiffProblem::Layers)
    }

    fn pixels(&mut self) -> Reading<Pixels> {
        const GREY_FROM_WHITE: u32 = 0;
        const GREY_FROM_BLACK: u32 = 1;
        const RGB: u32 = 2;
        const WHOLE_NUMBERS: u32 = 1;
        const NONE: u32 = 1;
        const LZW: u32 = 5;
        const DEFLATE: [u32; 2] = [8, 32946];
        const PACK_BITS: u32 = 32773;
        const UNCHANGED: u32 = 1;
        const DIFFERENCES: u32 = 2;
        const HIGHEST_BIT_FIRST: u32 = 1;
        const CHANNELS_TOGETHER: u32 = 1;
        /// Opacity that the colours haven't been multiplied by.
        const OPACITY: u32 = 2;

        let compression = self.number(COMPRESSION)?.unwrap_or(NONE);
        let can_have_differences = compression == LZW || DEFLATE.contains(&compression);
        let is_known = can_have_differences || [NONE, PACK_BITS].contains(&compression);
        require(is_known, TiffProblem::Compression)?;

        let (colour_channels, profile_is_for) = match self.required_number(COLOURS)? {
            GREY_FROM_BLACK => (1, Some(b"GRAY")),
            // A profile could be for the levels either as they're stored or as they're shown.
            GREY_FROM_WHITE => (1, None),
            RGB => (3, Some(b"RGB ")),
            _ => return Err(TiffProblem::Colours.into()),
        };
        let channels = self.number(SAMPLES_PER_PIXEL)?.unwrap_or(1);
        let extra_channels = self.numbers(EXTRA_SAMPLES)?.unwrap_or_default();
        let has_known_channels = match extra_channels[..] {
            [] => channels == colour_channels,
            // macOS would show nothing of grey with opacity.
            [OPACITY] => channels == 4 && colour_channels == 3,
            _ => false,
        };
        require(has_known_channels, TiffProblem::Channels)?;

        let bits = self.numbers(BITS_PER_SAMPLE)?.unwrap_or_default();
        let formats = self.numbers(SAMPLE_FORMAT)?.unwrap_or_default();
        let bits_per_channel = bits.first().copied().unwrap_or_default();
        let has_known_levels = [8, 16].contains(&bits_per_channel)
            && bits.iter().all(|&bits| bits == bits_per_channel)
            && formats.iter().all(|&format| format == WHOLE_NUMBERS);
        require(has_known_levels, TiffProblem::Levels)?;
        require(bits.len() == channels as usize, TiffProblem::Unusual)?;

        require(!self.first.has(TILE_WIDTH), TiffProblem::Tiles)?;
        let predictor = self.number(PREDICTOR)?.unwrap_or(UNCHANGED);
        let fill_order = self.number(FILL_ORDER)?.unwrap_or(HIGHEST_BIT_FIRST);
        let planes = self.number(PLANES)?.unwrap_or(CHANNELS_TOGETHER);
        let is_ordinary = fill_order == HIGHEST_BIT_FIRST
            && planes == CHANNELS_TOGETHER
            && (predictor == UNCHANGED || (predictor == DIFFERENCES && can_have_differences));
        require(is_ordinary, TiffProblem::Unusual)?;
        Ok(Pixels {
            are_grey: colour_channels == 1,
            bits_per_channel,
            bits_per_pixel: bits_per_channel * channels,
            is_compressed: compression != NONE,
            profile_is_for,
        })
    }

    fn stored_dimensions(&mut self) -> Reading<Dimensions> {
        let dimensions = Dimensions {
            height: self.required_number(HEIGHT)?,
            width: self.required_number(WIDTH)?,
        };
        require(dimensions.pixels() > 0, TiffProblem::Unusual)?;
        Ok(dimensions)
    }

    /// Gives how many bytes of them the picture takes up.
    fn check_strips(&mut self, stored: Dimensions, pixels: &Pixels) -> Reading<u64> {
        let rows = self.number(ROWS_PER_STRIP)?.unwrap_or(stored.height);
        require(rows > 0, TiffProblem::Unusual)?;
        let count = stored.height.div_ceil(rows) as usize;
        let starts = self.numbers(STRIP_OFFSETS)?.unwrap_or_default();
        let lengths = self.numbers(STRIP_LENGTHS)?.unwrap_or_default();
        let has_every_strip = starts.len() == count && lengths.len() == count;
        require(has_every_strip, TiffProblem::Unusual)?;

        let row_length = u64::from(stored.width) * u64::from(pixels.bits_per_pixel / 8);
        let mut rows_left = stored.height;
        let mut stored_length = 0;
        for (start, length) in starts.into_iter().zip(lengths) {
            let (start, mut length) = (u64::from(start), u64::from(length));
            require(start + length <= self.length, TiffProblem::CutShort)?;
            let rows_here = rows.min(rows_left);
            rows_left -= rows_here;
            // Decoders pass over anything after the last row, whatever it is.
            if !pixels.is_compressed {
                length = length.min(row_length * u64::from(rows_here));
            }
            self.used.push(start..start + length);
            stored_length += length;
        }
        Ok(stored_length)
    }

    /// Refuses a file with room for another picture that no directory lists, as some microscopes'
    /// software writes. Less than that can be what an editor no longer needs.
    fn check_for_unlisted_pictures(&mut self, stored_length: u64) -> Reading<()> {
        self.used.sort_unstable_by_key(|part| part.start);
        let mut unused = 0;
        let mut end = 0;
        for part in &self.used {
            unused += part.start.saturating_sub(end);
            end = end.max(part.end);
        }
        unused += self.length.saturating_sub(end);
        require(unused < stored_length, TiffProblem::Unusual)
    }

    /// Gives the profile, if there is one.
    fn check_colours(&mut self, profile_is_for: Option<&[u8; 4]>) -> Reading<Option<Vec<u8>>> {
        let Some(profile) = self.contents_of(PROFILE)? else {
            let are_usual = self.are_colours_usual()?;
            require(are_usual, TiffProblem::ColourDetails)?;
            return Ok(None);
        };
        if icc::is_damaged(&profile) {
            return Err(Extra::DamagedProfile.into());
        }
        let describes_pixels =
            profile_is_for.is_some_and(|colours| colours_of(&profile) == Some(colours));
        require(describes_pixels, TiffProblem::ColourDetails)?;
        Ok(Some(profile))
    }

    /// Whether a picture without a profile looks as it would with nothing to say what its colours are.
    fn are_colours_usual(&mut self) -> Reading<bool> {
        /// What macOS goes by if the XMP has them.
        const IN_XMP: [&str; 3] = [":Gamma", ":PrimaryChromaticities", ":WhitePoint"];
        const ADOBE_RGB: &str = "2";

        let xmp = self.contents_of(XMP)?.unwrap_or_default();
        let xmp = String::from_utf8_lossy(&xmp);
        let exif = self.exif()?.unwrap_or_default();
        if IN_XMP.iter().any(|name| xmp.contains(name))
            || extra::values(&xmp, "exif:ColorSpace").any(|value| value == ADOBE_RGB)
            || exif::says_adobe_rgb(&exif)
        {
            return Ok(false);
        }
        if !CALIBRATION.iter().any(|&tag| self.first.has(tag)) {
            return Ok(true);
        }
        if self.first.has(CURVES) || self.first.has(BLACK_AND_WHITE) {
            return Ok(false);
        }
        Ok(match exif::calibration(&exif) {
            exif::Calibration {
                gamma: None,
                primaries: Some(primaries),
                white: Some(white),
            } => Coordinates { primaries, white }.look_the_same_as(&Coordinates::SRGB),
            _ => false,
        })
    }

    /// Gives the rotation, if every detail can be kept.
    fn check_metadata(&mut self) -> Reading<Orientation> {
        let mut tags = self.first.entries.iter().map(|entry| entry.tag);
        require(tags.all(Directory::is_known), TiffProblem::Details)?;
        let resources = self.contents_of(PHOTOSHOP_RESOURCES)?.unwrap_or_default();
        let mut details = DETAILS_IN_RESOURCES.iter();
        let has_other_details = details.any(|&(number, tag)| {
            !tag.is_some_and(|tag| self.first.has(tag)) && iptc::has_resource(&resources, number)
        });
        require(!has_other_details, TiffProblem::Details)?;
        let MetadataWithIptc {
            xmp, xmp_with_iptc, ..
        } = self.metadata()?;
        xmp_with_iptc?;
        let block = self.contents_of(IPTC)?;
        let agrees = iptc::agrees_with_xmp(&resources, block.as_deref(), xmp.as_deref())?;
        require(agrees, TiffProblem::CaptionsDiffer)?;
        if let Some(extra) = xmp.as_deref().and_then(extra::in_xmp) {
            return Err(extra.into());
        }
        // Like other apps, macOS follows the tag if there is one, and otherwise the XMP.
        let Some(tag) = self.first.find(ORIENTATION) else {
            let is_turned =
                xmp.is_some_and(|xmp| xmp::orientation(&xmp) != Some(Orientation::UPRIGHT));
            if is_turned {
                return Err(Extra::UnclearRotation.into());
            }
            return Ok(Orientation::UPRIGHT);
        };
        let orientation = match (tag.kind, self.number(ORIENTATION)?) {
            (kind::SHORT, Some(number)) => Orientation::from_tag(number),
            _ => None,
        };
        Ok(orientation.ok_or(Extra::UnclearRotation)?)
    }

    fn metadata(&mut self) -> Reading<MetadataWithIptc> {
        let xmp = self.contents_of(XMP)?;
        let xmp = xmp.map(|xmp| iptc::without_padding(&xmp).to_vec());
        let xmp = xmp.filter(|xmp| !xmp.is_empty());
        // Anything else couldn't be checked, or have its rotation changed. UTF-16 can pass for UTF-8
        // with zeros in it.
        let is_utf_8 = |xmp: &Vec<u8>| str::from_utf8(xmp).is_ok() && !xmp.contains(&0);
        require(xmp.as_ref().is_none_or(is_utf_8), TiffProblem::Details)?;
        let resources = self.contents_of(PHOTOSHOP_RESOURCES)?.unwrap_or_default();
        let block = self.contents_of(IPTC)?;
        Ok(MetadataWithIptc {
            exif: self.exif()?,
            xmp_with_iptc: iptc::add_to_xmp(&resources, block.as_deref(), xmp.as_slice()),
            xmp,
        })
    }

    /// Makes EXIF data of what isn't about how the pixels are stored. A JPEG XL has no other place for
    /// the resolution.
    fn exif(&mut self) -> Reading<Option<Vec<u8>>> {
        let entries = self.first.entries.iter();
        let entries: Vec<_> = entries
            .filter(|entry| !NOT_COPIED.contains(&entry.tag))
            .copied()
            .collect();
        if entries.is_empty() {
            return Ok(None);
        }
        let copied = self.copy(entries)?;
        let mut exif = match self.order {
            ByteOrder::Big => b"MM\0*\0\0\0\x08",
            ByteOrder::Little => b"II*\0\x08\0\0\0",
        }
        .to_vec();
        self.write(copied, &mut exif)?;
        Ok(Some(exif))
    }

    fn copy(&mut self, mut entries: Vec<Entry>) -> Reading<Vec<Copied>> {
        entries.sort_by_key(|entry| entry.tag);
        let mut copied = Vec::new();
        let mut length = 0;
        for entry in entries {
            let contents = if [EXIF, GPS, INTEROPERABILITY].contains(&entry.tag) {
                self.copy_directory(entry)?
            } else {
                let is_place = entry.kind == kind::DIRECTORY;
                require(!is_place, TiffProblem::Details)?;
                CopiedContents::Value(self.contents(entry)?)
            };
            if let CopiedContents::Value(value) = &contents {
                // Tags that share a value could otherwise fill the memory with copies of it.
                length += value.len() as u64;
                require(length <= self.length, TiffProblem::Details)?;
                let can_be_copied = entry.tag != CAMERA_DATA || can_be_moved(value);
                require(can_be_copied, TiffProblem::Details)?;
            }
            copied.push(Copied { contents, entry });
        }
        Ok(copied)
    }

    fn copy_directory(&mut self, entry: Entry) -> Reading<CopiedContents> {
        let is_place = [kind::LONG, kind::DIRECTORY].contains(&entry.kind) && entry.count == 1;
        require(is_place, TiffProblem::Details)?;
        let start = self.order.read_u32(&entry.value, 0).unwrap_or_default();
        let directory = self.directory(start)?;
        // Any other could say where something is in the file, or lead round in circles.
        let mut tags = directory.entries.iter().map(|entry| entry.tag);
        let is_defined = |tag| match entry.tag {
            EXIF => tag != GPS && EXIF_TAGS.iter().any(|tags| tags.contains(&tag)),
            GPS => GPS_TAGS.contains(&tag),
            _ => INTEROPERABILITY_TAGS.contains(&tag),
        };
        let is_whole = directory.next == 0 && tags.all(is_defined);
        require(is_whole, TiffProblem::Details)?;
        Ok(CopiedContents::Directory(self.copy(directory.entries)?))
    }

    /// Adds a directory and everything in it to the end of some EXIF data.
    fn write(&self, copied: Vec<Copied>, exif: &mut Vec<u8>) -> Reading<()> {
        const NEXT_LENGTH: usize = 4;

        let number = |number: usize| u32::try_from(number).map_err(|_| TiffProblem::Details);
        let count = u16::try_from(copied.len()).map_err(|_| TiffProblem::Details)?;
        exif.extend(self.order.u16_bytes(count));
        let mut place = exif.len();
        exif.resize(place + copied.len() * ENTRY_LENGTH + NEXT_LENGTH, 0);
        for Copied { contents, entry } in copied {
            let mut value = entry.value;
            let end = number(exif.len().next_multiple_of(2))?;
            match contents {
                CopiedContents::Value(bytes) if bytes.len() <= value.len() => {}
                CopiedContents::Value(bytes) => {
                    value = self.order.u32_bytes(end);
                    exif.resize(end as usize, 0);
                    exif.extend(bytes);
                }
                CopiedContents::Directory(directory) => {
                    value = self.order.u32_bytes(end);
                    exif.resize(end as usize, 0);
                    self.write(directory, exif)?;
                }
            }
            let written = [
                &self.order.u16_bytes(entry.tag)[..],
                &self.order.u16_bytes(entry.kind),
                &self.order.u32_bytes(entry.count),
                &value,
            ];
            exif[place..place + ENTRY_LENGTH].copy_from_slice(&written.concat());
            place += ENTRY_LENGTH;
        }
        Ok(())
    }
}

struct Pixels {
    are_grey: bool,
    bits_per_channel: u32,
    bits_per_pixel: u32,
    is_compressed: bool,
    /// The colours that a profile would have to be for, by the name that profiles give them.
    profile_is_for: Option<&'static [u8; 4]>,
}

struct Copied {
    contents: CopiedContents,
    entry: Entry,
}

enum CopiedContents {
    Directory(Vec<Copied>),
    Value(Vec<u8>),
}

/// Whether a camera's own data still makes sense in another place. Most of it says where its parts are
/// from the start of the whole file, and that of a raw photo can hold the photo itself.
fn can_be_moved(camera_data: &[u8]) -> bool {
    camera_data.starts_with(b"Apple iOS\0")
}
