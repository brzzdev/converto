use std::io::{self, Write};

use crate::random::Random;
use crate::scan::{Dimensions, Orientation};

/// Longer than any header the decoders write.
const LONGEST_HEADER: usize = 256;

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

    pub fn write_upright(
        &self,
        orientation: Orientation,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let stored = self.header.dimensions;
        let upright = stored.displayed(orientation);
        let pixels = &self.bytes[self.header.length..];
        let pixel_length = self.header.bytes_per_pixel;

        write_header_for(&self.bytes[..self.header.length], upright, output)?;
        for row in 0..upright.height {
            for column in 0..upright.width {
                let (column, row) = orientation.stored_pixel(column, row, stored);
                let index = row as usize * stored.width as usize + column as usize;
                output.write_all(&pixels[index * pixel_length..][..pixel_length])?;
            }
        }
        Ok(())
    }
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

        let bytes_per_sample = if value("MAXVAL")? > 255 { 2 } else { 1 };
        Some(Self {
            bytes_per_pixel: value("DEPTH")? as usize * bytes_per_sample,
            dimensions: Dimensions {
                height: value("HEIGHT")?,
                width: value("WIDTH")?,
            },
            length,
        })
    }

    fn file_length(&self) -> u64 {
        self.length as u64 + self.dimensions.pixels() * self.bytes_per_pixel as u64
    }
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
