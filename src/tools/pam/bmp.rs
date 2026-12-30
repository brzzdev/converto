use std::fs::File;
use std::io::{self, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

use super::{Header, Picture};
use crate::scan::{self, Bmp, BmpProblem, Channels, Rows};

/// Reads every pixel of a BMP, without `ffmpeg` or anything that it uses.
pub fn read_bmp(path: &Path) -> io::Result<Result<Picture, BmpProblem>> {
    let mut file = BufReader::new(File::open(path)?);
    match scan::read_bmp(&mut file)? {
        Err(problem) => Ok(Err(problem)),
        Ok(bmp) => read_pixels(&mut file, &bmp),
    }
}

fn read_pixels(
    file: &mut (impl Read + Seek),
    bmp: &Bmp,
) -> io::Result<Result<Picture, BmpProblem>> {
    let bytes_per_pixel = match bmp.channels {
        Channels::RgbWithOpacity => 4,
        Channels::Palette { .. } | Channels::Rgb | Channels::RgbWithSpare => 3,
    };
    let too_large = || io::Error::from(ErrorKind::OutOfMemory);
    let width = bmp.dimensions.width as usize;
    let length = (width * bytes_per_pixel)
        .checked_mul(bmp.dimensions.height as usize)
        .ok_or_else(too_large)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).map_err(|_| too_large())?;
    bytes.resize(length, 0);

    file.seek(SeekFrom::Start(bmp.pixels_start))?;
    let mut stored = vec![0; bmp.row_length as usize];
    let mut spare = None;
    for index in 0..bmp.dimensions.height as usize {
        file.read_exact(&mut stored)?;
        let row = match bmp.rows {
            Rows::FirstRowFirst => index,
            Rows::LastRowFirst => bmp.dimensions.height as usize - 1 - index,
        };
        let row = &mut bytes[row * width * bytes_per_pixel..][..width * bytes_per_pixel];
        if let Err(problem) = read_row(&stored, &bmp.channels, &mut spare, row) {
            return Ok(Err(problem));
        }
    }
    // `ffmpeg` takes these for opaque, and other apps for invisible.
    let is_invisible = matches!(bmp.channels, Channels::RgbWithOpacity)
        && bytes.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0);
    if is_invisible {
        return Ok(Err(BmpProblem::Opacity));
    }
    Ok(Ok(Picture {
        bytes,
        header: Header {
            bytes_per_pixel,
            dimensions: bmp.dimensions,
            largest: u8::MAX.into(),
            length: 0,
        },
    }))
}

/// Takes the byte after the picture's first colour once it's known, because every other has to match.
fn read_row(
    stored: &[u8],
    channels: &Channels,
    spare: &mut Option<u8>,
    row: &mut [u8],
) -> Result<(), BmpProblem> {
    match channels {
        Channels::Palette { bits, colours } => {
            let bits = *bits as usize;
            for (column, pixel) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let place = column * bits;
                let byte = stored[place / 8] << (place % 8);
                let index = usize::from(byte >> (8 - bits));
                *pixel = *colours.get(index).ok_or(BmpProblem::Unusual)?;
            }
        }
        Channels::Rgb => {
            let stored = stored.as_chunks::<3>().0;
            for (pixel, [blue, green, red]) in row.as_chunks_mut::<3>().0.iter_mut().zip(stored) {
                *pixel = [*red, *green, *blue];
            }
        }
        Channels::RgbWithOpacity => {
            let stored = stored.as_chunks::<4>().0;
            let pixels = row.as_chunks_mut::<4>().0.iter_mut();
            for (pixel, [blue, green, red, opacity]) in pixels.zip(stored) {
                *pixel = [*red, *green, *blue, *opacity];
            }
        }
        Channels::RgbWithSpare => {
            let stored = stored.as_chunks::<4>().0;
            let pixels = row.as_chunks_mut::<3>().0.iter_mut();
            for (pixel, [blue, green, red, last]) in pixels.zip(stored) {
                let is_unused = [0, u8::MAX].contains(last);
                if !is_unused || spare.get_or_insert(*last) != last {
                    return Err(BmpProblem::Opacity);
                }
                *pixel = [*red, *green, *blue];
            }
        }
    }
    Ok(())
}
