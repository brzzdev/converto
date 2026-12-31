use std::io::{self, BufRead, ErrorKind, Write};

use crate::random::Random;
use crate::scan::{Dimensions, MisreadCurve, Orientation};

mod bmp;
mod exact;
mod tiff;

pub use bmp::read_bmp;
pub use exact::{ExactComparison, check_png, read_png};
pub use tiff::read_tiff;

/// Longer than any header the decoders write.
const LONGEST_HEADER: usize = 256;

/// Where a pixel with every channel holds how opaque it is.
const ALPHA: usize = 3;

const BLOCK_SIDE: usize = 32;

/// Larger pictures are cut into tiles.
const MOST_PIXELS_KEPT_WHOLE: u64 = 2_000_000;
const TILES: u32 = 4;
const TILE_SIDE: u32 = 512;

/// Counts a decoder's output as it arrives, to tell whether every pixel came out.
#[derive(Default)]
pub struct Measure {
    length: u64,
    start: Vec<u8>,
}

impl Measure {
    pub fn add(&mut self, bytes: &[u8]) {
        let wanted = LONGEST_HEADER.saturating_sub(self.start.len());
        self.start
            .extend_from_slice(&bytes[..wanted.min(bytes.len())]);
        self.length += bytes.len() as u64;
    }

    /// Gives nothing if any pixels are missing.
    pub fn dimensions(&self) -> Option<Dimensions> {
        Header::parse(&self.start)
            .filter(|header| header.file_length() == self.length)
            .map(|header| header.dimensions)
    }
}

/// Parts of a picture that stand for all of it, each a picture of its own.
pub struct Tiles {
    pub pams: Vec<Vec<u8>>,
    /// How many pixels are in the tiles.
    pub pixels: u64,
    /// How many pixels are in the picture they were cut from.
    pub pixels_in_all: u64,
}

/// Cuts tiles out of a decoder's output as it arrives, so that a large picture never has to be held
/// whole.
pub struct Cutter {
    cutting: Option<(Header, Vec<Tile>)>,
    /// How many bytes of pixels have arrived.
    length: u64,
    /// Decides where the tiles are.
    random: Random,
    /// The start of the output, until it holds the whole header.
    start: Vec<u8>,
}

struct Tile {
    area: Area,
    pam: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Area {
    dimensions: Dimensions,
    left: u32,
    top: u32,
}

impl Cutter {
    pub const fn new(random: Random) -> Self {
        Self {
            cutting: None,
            length: 0,
            random,
            start: Vec::new(),
        }
    }

    pub fn add(&mut self, bytes: &[u8]) {
        if self.cutting.is_some() {
            self.add_pixels(bytes);
            return;
        }
        self.start.extend_from_slice(bytes);
        let Some(header) = Header::parse(&self.start) else {
            return;
        };
        let start = std::mem::take(&mut self.start);
        let (header_text, pixels) = start.split_at(header.length);
        let tiles = areas(header.dimensions, &mut self.random)
            .into_iter()
            .map(|area| {
                let mut pam = Vec::new();
                write_header_for(header_text, area.dimensions, &mut pam)
                    .expect("writing to memory doesn't fail");
                Tile { area, pam }
            });
        self.cutting = Some((header, tiles.collect()));
        self.add_pixels(pixels);
    }

    fn add_pixels(&mut self, bytes: &[u8]) {
        let start = self.length;
        let end = start + bytes.len() as u64;
        self.length = end;
        let Some((header, tiles)) = &mut self.cutting else {
            return;
        };
        let pixel = header.bytes_per_pixel as u64;
        let row = u64::from(header.dimensions.width) * pixel;
        for Tile { area, pam } in tiles {
            let top = u64::from(area.top);
            let bottom = top + u64::from(area.dimensions.height);
            let left = u64::from(area.left) * pixel;
            let right = left + u64::from(area.dimensions.width) * pixel;
            for number in top.max(start / row)..bottom.min(end.div_ceil(row)) {
                let from = (number * row + left).clamp(start, end) - start;
                let to = (number * row + right).clamp(start, end) - start;
                let part = usize::try_from(from).ok().zip(usize::try_from(to).ok());
                let (from, to) = part.expect("both are places in a slice");
                pam.extend_from_slice(&bytes[from..to]);
            }
        }
    }

    /// Gives nothing if any pixels are missing.
    pub fn finish(self) -> Option<Tiles> {
        let (header, tiles) = self.cutting?;
        if header.length as u64 + self.length != header.file_length() {
            return None;
        }
        Some(Tiles {
            pixels: tiles.iter().map(|tile| tile.area.dimensions.pixels()).sum(),
            pixels_in_all: header.dimensions.pixels(),
            pams: tiles.into_iter().map(|tile| tile.pam).collect(),
        })
    }
}

/// A whole decoded picture, with its pixels as they were stored.
pub struct Picture {
    bytes: Vec<u8>,
    header: Header,
}

impl Picture {
    /// Gives nothing if any pixels are missing.
    pub fn parse(bytes: Vec<u8>) -> Option<Self> {
        let header = Header::parse(&bytes)?;
        (header.file_length() == bytes.len() as u64).then_some(Self { bytes, header })
    }

    /// Gives red, green, blue, and alpha with 16 bits each.
    fn pixel(&self, column: u32, row: u32) -> [u16; 4] {
        self.header.with_every_channel(self.stored(column, row))
    }

    fn stored(&self, column: u32, row: u32) -> &[u8] {
        let index = row as usize * self.header.dimensions.width as usize + column as usize;
        let start = self.header.length + index * self.header.bytes_per_pixel;
        &self.bytes[start..][..self.header.bytes_per_pixel]
    }

    pub fn write_upright(
        &self,
        orientation: Orientation,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let stored = self.header.dimensions;
        let upright = stored.displayed(orientation);

        write_header_for(&self.bytes[..self.header.length], upright, output)?;
        for row in 0..upright.height {
            for column in 0..upright.width {
                let (column, row) = orientation.stored_pixel(column, row, stored);
                output.write_all(self.stored(column, row))?;
            }
        }
        Ok(())
    }
}

/// Splits a decoder's output into whole pixels as it arrives.
#[derive(Default)]
struct Pixels {
    count: u64,
    header: Option<Header>,
    unfinished: Vec<u8>,
}

impl Pixels {
    /// Gives those that were finished by some more output.
    fn add(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.unfinished.extend_from_slice(bytes);
        if self.header.is_none() {
            self.header = Header::parse(&self.unfinished);
            let length = self.header.as_ref().map_or(0, |header| header.length);
            self.unfinished.drain(..length);
        }
        let Some(header) = &self.header else {
            return Vec::new();
        };
        let count = self.unfinished.len() / header.bytes_per_pixel;
        self.count += count as u64;
        let rest = self.unfinished.split_off(count * header.bytes_per_pixel);
        std::mem::replace(&mut self.unfinished, rest)
    }

    /// Gives nothing if any are missing.
    fn dimensions(&self) -> Option<Dimensions> {
        let dimensions = self.header.as_ref()?.dimensions;
        (self.count == dimensions.pixels() && self.unfinished.is_empty()).then_some(dimensions)
    }
}

/// Turns a decoder's grey output into red, green, and blue as it arrives, because macOS draws some grey
/// JPEG XLs wrongly. It can also convert another curve to sRGB's, with 16 bits a channel.
pub struct Converter<W> {
    /// Nothing if no levels are to change.
    curve: Option<MisreadCurve>,
    /// What each level becomes.
    levels: Vec<u16>,
    output: W,
    pixels: Pixels,
}

impl<W: Write> Converter<W> {
    pub fn new(curve: Option<MisreadCurve>, output: W) -> Self {
        Self {
            curve,
            levels: Vec::new(),
            output,
            pixels: Pixels::default(),
        }
    }

    pub fn add(&mut self, bytes: &[u8]) -> io::Result<()> {
        let pixels = self.pixels.add(bytes);
        let Some(header) = &self.pixels.header else {
            return Ok(());
        };
        let largest = if self.curve.is_some() {
            u16::MAX
        } else {
            // `cjxl` makes much larger files of red, green, and blue with only 1 or 2 bits each.
            header.largest.max(u8::MAX.into())
        };
        if self.levels.is_empty() {
            self.levels = match self.curve {
                Some(curve) => levels_on_srgb_curve(header.largest, curve),
                None => (0..=header.largest)
                    .map(|level| scaled(level, header.largest, largest))
                    .collect(),
            };
            header.write_as_rgb(largest, &mut self.output)?;
        }
        let unused = size_of::<u16>() - bytes_per_level(largest);
        let copies = if header.is_grey() { 3 } else { 1 };
        for pixel in pixels.chunks_exact(header.bytes_per_pixel) {
            for (channel, level) in header.levels(pixel).enumerate() {
                if header.is_alpha(channel) {
                    let alpha = scaled(level, header.largest, largest);
                    self.output.write_all(&alpha.to_be_bytes()[unused..])?;
                    continue;
                }
                let converted = self.levels[usize::from(level)].to_be_bytes();
                for _ in 0..copies {
                    self.output.write_all(&converted[unused..])?;
                }
            }
        }
        Ok(())
    }

    /// Gives nothing if any pixels are missing.
    pub fn finish(mut self) -> io::Result<Option<W>> {
        self.output.flush()?;
        Ok(self.pixels.dimensions().map(|_| self.output))
    }
}

/// Gives what every level becomes, up to the largest.
fn levels_on_srgb_curve(largest: u16, curve: MisreadCurve) -> Vec<u16> {
    const LINEAR_BELOW: f64 = 0.003_130_8;
    let mut nearest = 0_u16;
    let levels = (0..=largest).map(|level| {
        let light = light_on(curve, f64::from(level) / f64::from(largest));
        let encoded = if light <= LINEAR_BELOW {
            12.92 * light
        } else {
            1.055 * light.powf(1.0 / 2.4) - 0.055
        };
        while f64::from(nearest) + 0.5 <= encoded * f64::from(u16::MAX) {
            nearest += 1;
        }
        nearest
    });
    levels.collect()
}

fn light_on(curve: MisreadCurve, level: f64) -> f64 {
    match curve {
        MisreadCurve::Bt709 if level < 0.081 => level / 4.5,
        MisreadCurve::Bt709 => ((level + 0.099) / 1.099).powf(1.0 / 0.45),
        MisreadCurve::Gamma(gamma) => level.powf(100_000.0 / f64::from(gamma)),
    }
}

/// Tells whether every part of a result has the colours and the opacity of the pixels it was made from.
/// Lossy encoding changes single pixels a lot, but hardly the average of some in the way that `cjxl`
/// stores colours.
pub struct Comparison<R> {
    blocks: Vec<Block>,
    compared: usize,
    expected: R,
    expected_header: Header,
    /// How much light each level on sRGB's curve stands for.
    light: Vec<f64>,
    opacity_matches: bool,
    result: Pixels,
}

/// How a result's pixels in one square differ, added up.
#[derive(Clone, Copy, Default)]
struct Block {
    mixes: [f64; 3],
    pixels: f64,
}

impl<R: BufRead> Comparison<R> {
    pub fn new(mut expected: R) -> io::Result<Self> {
        let mut start = Vec::new();
        let expected_header = loop {
            if expected.read_until(b'\n', &mut start)? == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            if let Some(header) = Header::parse(&start) {
                break header;
            }
        };
        Ok(Self {
            blocks: Vec::new(),
            compared: 0,
            expected,
            expected_header,
            light: (0..=u16::MAX).map(light_on_srgb_curve).collect(),
            opacity_matches: true,
            result: Pixels::default(),
        })
    }

    pub fn add(&mut self, bytes: &[u8]) -> io::Result<()> {
        let pixels = self.result.add(bytes);
        let Some(header) = &self.result.header else {
            return Ok(());
        };
        if header.dimensions != self.expected_header.dimensions {
            return Ok(());
        }
        let height = header.dimensions.height as usize;
        let width = header.dimensions.width as usize;
        let columns = blocks_along(width);
        self.blocks
            .resize(columns * blocks_along(height), Block::default());
        let mut expected = vec![0; self.expected_header.bytes_per_pixel];
        for pixel in pixels.chunks_exact(header.bytes_per_pixel) {
            self.expected.read_exact(&mut expected)?;
            let [expected, result] = [
                self.expected_header.with_every_channel(&expected),
                header.with_every_channel(pixel),
            ];
            // `cjxl` keeps every pixel's opacity.
            self.opacity_matches &= expected[ALPHA].abs_diff(result[ALPHA]) <= u16::MAX / 255;
            let opacity = f64::from(expected[ALPHA]) / f64::from(u16::MAX);
            let [expected, result] =
                [expected, result].map(|levels| mixes_on_cube_root(levels, &self.light));
            let row = block_at(self.compared / width, height);
            let column = block_at(self.compared % width, width);
            let block = &mut self.blocks[row * columns + column];
            let mixes = expected.into_iter().zip(result);
            for (total, (expected, result)) in block.mixes.iter_mut().zip(mixes) {
                *total += (result - expected) * opacity;
            }
            block.pixels += 1.0;
            self.compared += 1;
        }
        Ok(())
    }

    pub fn matches(&self) -> bool {
        // Lossy encoding moved the least suitable pictures by up to 4.7, 0.5, and 6.5 steps.
        const BRIGHTNESS: f64 = 5.0 / 255.0;
        const RED_AGAINST_GREEN: f64 = 1.0 / 255.0;
        const BLUE: f64 = 8.0 / 255.0;
        let has_compared_all = self.compared as u64 == self.expected_header.dimensions.pixels();
        has_compared_all
            && self.opacity_matches
            && self.blocks.iter().all(|block| {
                let [reddish, greenish, blueish] = block.mixes.map(|total| total / block.pixels);
                reddish.abs().max(greenish.abs()) <= BRIGHTNESS
                    && (reddish - greenish).abs() <= RED_AGAINST_GREEN
                    && blueish.abs() <= BLUE
            })
    }
}

/// The last block of a side takes what's left over, or would be too small to average.
fn blocks_along(side: usize) -> usize {
    (side / BLOCK_SIDE).max(1)
}

fn block_at(pixel: usize, side: usize) -> usize {
    (pixel / BLOCK_SIDE).min(blocks_along(side) - 1)
}

fn light_on_srgb_curve(level: u16) -> f64 {
    let encoded = f64::from(level) / f64::from(u16::MAX);
    if encoded <= 0.040_45 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

/// Mixes a colour's light as `cjxl` does for sRGB's primaries, which is close enough for any others.
fn mixes_on_cube_root([red, green, blue, _]: [u16; 4], light: &[f64]) -> [f64; 3] {
    const LEAST: f64 = 0.0038;
    const MIXES: [[f64; 3]; 3] = [
        [0.3, 0.622, 0.078],
        [0.23, 0.692, 0.078],
        [0.243, 0.205, 0.552],
    ];
    let [red, green, blue] = [red, green, blue].map(|level| light[usize::from(level)]);
    MIXES.map(|[of_red, of_green, of_blue]| {
        (of_red * red + of_green * green + of_blue * blue + LEAST).cbrt()
    })
}

/// Finds the parts of a picture that stand for all of it: every pixel of a small one, and otherwise
/// four tiles, spread over both sides if both have room. Each is somewhere at random in its part,
/// because the middles hold more detail than the edges.
fn areas(picture: Dimensions, random: &mut Random) -> Vec<Area> {
    if picture.pixels() <= MOST_PIXELS_KEPT_WHOLE {
        return vec![Area {
            dimensions: picture,
            left: 0,
            top: 0,
        }];
    }
    let Dimensions { height, width } = picture;
    let (columns, rows) = if width.min(height) >= 2 * TILE_SIDE {
        (2, 2)
    } else if width > height {
        (TILES, 1)
    } else {
        (1, TILES)
    };
    let dimensions = Dimensions {
        height: height.min(TILE_SIDE),
        width: width.min(TILE_SIDE),
    };
    let places = (0..rows).flat_map(|row| (0..columns).map(move |column| (column, row)));
    places
        .map(|(column, row)| Area {
            dimensions,
            left: place_in_part(column, columns, width, dimensions.width, random),
            top: place_in_part(row, rows, height, dimensions.height, random),
        })
        .collect()
}

/// Splits a side into equal parts, and finds where a tile in one starts.
fn place_in_part(part: u32, parts: u32, side: u32, tile: u32, random: &mut Random) -> u32 {
    let length = side / parts;
    let room = length.saturating_sub(tile);
    let moved = u32::try_from(random.below(u64::from(room) + 1)).expect("it's within the side");
    (part * length + moved).min(side - tile)
}

/// Writes a picture's header with another size.
fn write_header_for(header: &[u8], size: Dimensions, output: &mut impl Write) -> io::Result<()> {
    for line in str::from_utf8(header)
        .expect("a parsed header is text")
        .lines()
    {
        match line.split_once(' ') {
            Some(("WIDTH", _)) => writeln!(output, "WIDTH {}", size.width)?,
            Some(("HEIGHT", _)) => writeln!(output, "HEIGHT {}", size.height)?,
            _ => writeln!(output, "{line}")?,
        }
    }
    Ok(())
}

struct Header {
    bytes_per_pixel: usize,
    dimensions: Dimensions,
    /// The level that stands for white, or for opaque.
    largest: u16,
    length: usize,
}

impl Header {
    fn parse(start: &[u8]) -> Option<Self> {
        const END: &[u8] = b"ENDHDR\n";
        let start = &start[..start.len().min(LONGEST_HEADER)];
        let length = start.windows(END.len()).position(|bytes| bytes == END)? + END.len();
        let text = str::from_utf8(&start[..length]).ok()?;
        let value = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.trim().parse::<u32>().ok())
        };

        let largest = value("MAXVAL")
            .and_then(|largest| u16::try_from(largest).ok())
            .filter(|&largest| largest > 0)?;
        let depth = value("DEPTH").filter(|depth| (1..=4).contains(depth))?;
        Some(Self {
            bytes_per_pixel: depth as usize * bytes_per_level(largest),
            dimensions: Dimensions {
                height: value("HEIGHT")?,
                width: value("WIDTH")?,
            },
            largest,
            length,
        })
    }

    const fn channels(&self) -> usize {
        self.bytes_per_pixel / bytes_per_level(self.largest)
    }

    const fn is_grey(&self) -> bool {
        self.channels() < 3
    }

    /// Whether a channel, counted from 0, comes after the grey or the red, green, and blue.
    const fn is_alpha(&self, channel: usize) -> bool {
        channel % 2 == 1 && channel + 1 == self.channels()
    }

    fn levels(&self, pixel: &[u8]) -> impl Iterator<Item = u16> {
        pixel
            .chunks_exact(bytes_per_level(self.largest))
            .map(|bytes| {
                bytes
                    .iter()
                    .fold(0, |level, &byte| level << 8 | u16::from(byte))
            })
    }

    /// Gives red, green, blue, and alpha with 16 bits each, whichever of them a pixel has.
    fn with_every_channel(&self, pixel: &[u8]) -> [u16; 4] {
        let mut levels = [u16::MAX; 4];
        for (level, stored) in levels.iter_mut().zip(self.levels(pixel)) {
            *level = scaled(stored, self.largest, u16::MAX);
        }
        match (self.channels(), levels) {
            (1, [grey, ..]) => [grey, grey, grey, u16::MAX],
            (2, [grey, alpha, ..]) => [grey, grey, grey, alpha],
            _ => levels,
        }
    }

    fn write_as_rgb(&self, largest: u16, output: &mut impl Write) -> io::Result<()> {
        let Dimensions { height, width } = self.dimensions;
        let (channels, kind) = if self.channels() % 2 == 0 {
            (4, "RGB_ALPHA")
        } else {
            (3, "RGB")
        };
        write!(
            output,
            "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH {channels}\nMAXVAL {largest}\nTUPLTYPE {kind}\nENDHDR\n"
        )
    }

    fn file_length(&self) -> u64 {
        self.length as u64 + self.dimensions.pixels() * self.bytes_per_pixel as u64
    }
}

fn scaled(level: u16, largest: u16, new_largest: u16) -> u16 {
    let [level, largest, new_largest] = [level, largest, new_largest].map(u32::from);
    let scaled = (level * new_largest + largest / 2) / largest;
    u16::try_from(scaled).unwrap_or(u16::MAX)
}

const fn bytes_per_level(largest: u16) -> usize {
    if largest > 255 { 2 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture whose every pixel says which row and column it's in.
    fn picture(width: u32, height: u32) -> Vec<u8> {
        let header = format!(
            "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 2\nMAXVAL 65535\nTUPLTYPE GRAYSCALE_ALPHA\nENDHDR\n"
        );
        let pixels = (0..height).flat_map(|row| {
            (0..width).flat_map(move |column| {
                let numbers = [row, column].map(|number| u16::try_from(number).unwrap());
                numbers.into_iter().flat_map(u16::to_be_bytes)
            })
        });
        header.into_bytes().into_iter().chain(pixels).collect()
    }

    #[test]
    fn tiles_are_the_same_parts_of_a_picture_however_its_bytes_arrive() {
        let whole = picture(3000, 1200);
        let cut = |length| {
            let mut cutter = Cutter::new(Random(0));
            whole.chunks(length).for_each(|bytes| cutter.add(bytes));

            cutter.finish().unwrap()
        };
        for length in [7, 65_536, whole.len()] {
            let tiles = cut(length);

            assert_eq!(tiles.pams, cut(1000).pams);
            assert_eq!(tiles.pixels, 4 * 512 * 512);
            assert_eq!(tiles.pixels_in_all, 3000 * 1200);
            for (tile, [top_edge, left_edge]) in
                tiles
                    .pams
                    .iter()
                    .zip([[0, 0], [0, 1500], [600, 0], [600, 1500]])
            {
                let header = Header::parse(tile).unwrap();
                assert_eq!(header.file_length(), tile.len() as u64);
                let pixels = &tile[header.length..];
                let number = |at: usize| u16::from_be_bytes([pixels[at], pixels[at + 1]]);
                let (top, left) = (number(0), number(2));
                assert!((top_edge..=top_edge + 600 - 512).contains(&top), "{top}");
                assert!(
                    (left_edge..=left_edge + 1500 - 512).contains(&left),
                    "{left}"
                );
                let last = [top + 511, left + 511].map(u16::to_be_bytes).concat();
                assert!(pixels.ends_with(&last));
            }
        }
        let mut cut_short = Cutter::new(Random(0));
        cut_short.add(&whole[..whole.len() - 1]);
        assert!(cut_short.finish().is_none());
    }

    #[test]
    fn tiles_fit_a_long_picture_and_a_small_one_stays_whole() {
        let sizes = |width, height| {
            let areas = areas(Dimensions { height, width }, &mut Random(0));
            let sizes = areas.iter().map(|area| {
                assert!(area.left + area.dimensions.width <= width);
                assert!(area.top + area.dimensions.height <= height);
                (area.dimensions.width, area.dimensions.height)
            });
            sizes.collect::<Vec<_>>()
        };

        assert_eq!(sizes(300, 9000), [(300, 512); 4]);
        assert_eq!(sizes(2001, 1000), [(512, 512); 4]);
        assert_eq!(sizes(2000, 1000), [(2000, 1000)]);
    }
}
