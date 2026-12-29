use std::io::{self, BufRead, Seek};
use std::ops::RangeInclusive;

use super::{
    END_OF_IMAGE, START_OF_SCAN, next_marker, none_if_cut_short, read_segment, segment_length,
};

const EVERY_COEFFICIENT: RangeInclusive<usize> = 0..=63;

/// Whether the scans add up to the whole picture. A JPEG without an end marker passes.
pub fn has_every_scan(reader: &mut (impl BufRead + Seek)) -> io::Result<bool> {
    Ok(none_if_cut_short(check_scans(reader).map(Some))?.unwrap_or(true))
}

fn check_scans(reader: &mut (impl BufRead + Seek)) -> io::Result<bool> {
    let mut components: Vec<Component> = Vec::new();
    let mut is_progressive = false;
    loop {
        let marker = next_marker(reader)?;
        if marker == END_OF_IMAGE {
            return Ok(components.iter().all(Component::is_whole));
        }
        let length = segment_length(reader)?;
        match marker {
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                let frame = read_segment(reader, length)?;
                is_progressive = marker & 0b11 == 0b10;
                components = frame
                    .get(6..)
                    .unwrap_or_default()
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|&[name, ..]| Component::new(name))
                    .collect();
            }
            START_OF_SCAN => {
                let scan = read_segment(reader, length)?;
                let Some((_, [.., first, last, bits])) = scan.split_first() else {
                    return Ok(false);
                };
                let part = if is_progressive {
                    Part {
                        bits_before: bits >> 4,
                        bits_left: bits & 0b1111,
                        coefficients: (*first).into()..=(*last).into(),
                    }
                } else {
                    Part {
                        bits_before: 0,
                        bits_left: 0,
                        coefficients: EVERY_COEFFICIENT,
                    }
                };
                let names: Vec<_> = scan[1..scan.len() - 3].iter().step_by(2).collect();
                for (position, name) in names.iter().enumerate() {
                    // Components can share a name, and then come in the frame's order.
                    let namesakes = names[..position].iter().filter(|other| *other == name);
                    let component = components
                        .iter_mut()
                        .filter(|component| component.name == **name)
                        .nth(namesakes.count());
                    if !component.is_some_and(|component| component.add(&part)) {
                        return Ok(false);
                    }
                }
            }
            _ => reader.seek_relative(length)?,
        }
    }
}

/// What one scan holds of each of its components.
struct Part {
    /// How many low bits were still missing before it, or none if it's the first.
    bits_before: u8,
    bits_left: u8,
    coefficients: RangeInclusive<usize>,
}

struct Component {
    /// How many low bits each coefficient still misses, once a scan has started it.
    bits_left: [Option<u8>; 64],
    name: u8,
}

impl Component {
    const fn new(name: u8) -> Self {
        Self {
            bits_left: [None; 64],
            name,
        }
    }

    /// Fails if a scan that comes before this one is missing.
    fn add(&mut self, part: &Part) -> bool {
        let has_average = part.coefficients.contains(&0) || self.bits_left[0].is_some();
        let Some(coefficients) = self.bits_left.get_mut(part.coefficients.clone()) else {
            return false;
        };
        let follows = coefficients
            .iter()
            .all(|bits| bits.unwrap_or(0) == part.bits_before);
        coefficients.fill(Some(part.bits_left));
        has_average && follows
    }

    fn is_whole(&self) -> bool {
        self.bits_left.iter().all(|&bits| bits == Some(0))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn a_jpeg_is_whole_only_with_all_its_scans_in_order() {
        const BASELINE: u8 = 0xC0;
        const PROGRESSIVE: u8 = 0xC2;
        const FIRST_LEVELS: [u8; 3] = [0, 0, 0x01];
        const LAST_BIT_OF_LEVELS: [u8; 3] = [0, 0, 0x10];
        const DETAIL: [u8; 3] = [1, 63, 0];
        const EVERYTHING: [u8; 3] = [0, 63, 0];
        let is_whole = |frame: u8, scans: &[(&[u8], [u8; 3])]| {
            let mut jpeg = vec![0xFF, 0xD8, 0xFF, frame, 0, 14];
            jpeg.extend([8, 0, 8, 0, 8, 2, 1, 0x11, 0, 2, 0x11, 0]);
            for (components, part) in scans {
                let count = u8::try_from(components.len()).unwrap();
                jpeg.extend([0xFF, START_OF_SCAN, 0, 6 + 2 * count, count]);
                jpeg.extend(components.iter().flat_map(|&component| [component, 0]));
                jpeg.extend(part);
                jpeg.extend([0x12, 0xFF, 0]);
            }
            jpeg.extend([0xFF, END_OF_IMAGE]);
            has_every_scan(&mut Cursor::new(jpeg)).unwrap()
        };
        let scans: [(&[u8], _); 4] = [
            (&[1, 2], FIRST_LEVELS),
            (&[1], DETAIL),
            (&[2], DETAIL),
            (&[1, 2], LAST_BIT_OF_LEVELS),
        ];

        assert!(is_whole(PROGRESSIVE, &scans));
        for missing in 0..scans.len() {
            let mut rest = scans.to_vec();
            rest.remove(missing);
            assert!(!is_whole(PROGRESSIVE, &rest), "without scan {missing}");
        }
        let [levels, detail, others @ ..] = scans;
        assert!(!is_whole(
            PROGRESSIVE,
            &[&[detail, levels], &others[..]].concat()
        ));

        assert!(is_whole(BASELINE, &[(&[1, 2], EVERYTHING)]));
        assert!(is_whole(
            BASELINE,
            &[(&[1], EVERYTHING), (&[2], EVERYTHING)]
        ));
        assert!(!is_whole(BASELINE, &[(&[1], EVERYTHING)]));
    }
}
