use std::io::{self, Write};

use crate::scan::{Dimensions, Orientation};

/// Longer than any header the decoders write.
const LONGEST_HEADER: usize = 256;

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

        for line in str::from_utf8(&self.bytes[..self.header.length])
            .expect("a parsed header is text")
            .lines()
        {
            match line.split_once(' ') {
                Some(("WIDTH", _)) => writeln!(output, "WIDTH {}", upright.width)?,
                Some(("HEIGHT", _)) => writeln!(output, "HEIGHT {}", upright.height)?,
                _ => writeln!(output, "{line}")?,
            }
        }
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
        let Dimensions { height, width } = self.dimensions;
        let pixels = u64::from(height) * u64::from(width);
        self.length as u64 + pixels * self.bytes_per_pixel as u64
    }
}
