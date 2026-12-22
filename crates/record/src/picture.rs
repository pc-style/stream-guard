//! Turning frames into the pictures H.264 stores.

use std::io;

use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use pii_guard_core::Frame;
use rayon::prelude::*;

/// The most blocks of 16x16 pixels an H.264 picture can have, which 4096x2304 reaches.
const MOST_BLOCKS: usize = 36_864;
/// The longest side that common hardware decoders play.
const LONGEST_SIDE: usize = 4096;

const BLACK: u8 = 16;
const GREY: u8 = 128;

/// A picture with a full-size brightness plane, then a blue and a red plane of half the width and
/// height. Its colours are BT.709 with the limited range that video uses.
pub struct Picture {
    width: usize,
    height: usize,
    planes: Vec<u8>,
}

impl Picture {
    /// Converts a frame. The planes need an even width and height, so an odd last column or row is
    /// left out.
    pub fn new(frame: &Frame) -> io::Result<Self> {
        let row_bytes = frame.width as usize * 4;
        let (width, height) = (frame.width as usize & !1, frame.height as usize & !1);
        if width == 0 || height == 0 || frame.pixels.len() != row_bytes * frame.height as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the frame's size doesn't match its pixels",
            ));
        }
        let mut planes = vec![0; width * height * 3 / 2];
        let (luma, chroma) = planes.split_at_mut(width * height);
        let (blue, red) = chroma.split_at_mut(width * height / 4);
        let row = |y: usize| &frame.pixels[y * row_bytes..][..width * 4];

        luma.par_chunks_exact_mut(width)
            .enumerate()
            .for_each(|(y, luma)| {
                for (luma, pixel) in luma.iter_mut().zip(row(y).as_chunks().0) {
                    let [b, g, r] = channels(*pixel);
                    // The weights are fractions of 1 << 15, and adding half of that rounds.
                    *luma =
                        ((5983 * r + 20127 * g + 2032 * b + (16 << 15) + (1 << 14)) >> 15) as u8;
                }
            });
        let rows = blue
            .par_chunks_exact_mut(width / 2)
            .zip(red.par_chunks_exact_mut(width / 2));
        rows.enumerate().for_each(|(y, (blue, red))| {
            let above = row(2 * y).as_chunks::<4>().0.as_chunks::<2>().0;
            let below = row(2 * y + 1).as_chunks::<4>().0.as_chunks::<2>().0;
            for (((blue, red), above), below) in blue.iter_mut().zip(red).zip(above).zip(below) {
                let four = [above[0], above[1], below[0], below[1]].map(channels);
                let [b, g, r] = [0, 1, 2].map(|i| four.iter().map(|pixel| pixel[i]).sum::<i32>());
                // The sum of four pixels, so two more bits than above.
                let half = (128 << 17) + (1 << 16);
                *blue = ((14392 * b - 11094 * g - 3298 * r + half) >> 17) as u8;
                *red = ((14392 * r - 13072 * g - 1320 * b + half) >> 17) as u8;
            }
        });
        Ok(Self {
            width,
            height,
            planes,
        })
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub fn planes(&self) -> [&[u8]; 3] {
        let (luma, chroma) = self.planes.split_at(self.width * self.height);
        let (blue, red) = chroma.split_at(chroma.len() / 2);
        [luma, blue, red]
    }

    /// The size for a video that starts with this picture: its own, or the largest that H.264
    /// allows.
    pub fn video_size(&self) -> (usize, usize) {
        let longest = self.width.max(self.height) as f64;
        let mut scale = (LONGEST_SIDE as f64 / longest).min(1.0);
        loop {
            let (width, height) = self.scaled_size(scale);
            if width.div_ceil(16) * height.div_ceil(16) <= MOST_BLOCKS {
                return (width, height);
            }
            scale *= 0.999;
        }
    }

    fn scaled_size(&self, scale: f64) -> (usize, usize) {
        let even = |length: usize| ((length as f64 * scale).round() as usize & !1).max(2);
        (even(self.width), even(self.height))
    }

    /// Scales the picture to fit in the middle of a black one of this size.
    pub fn fit(self, (width, height): (usize, usize)) -> io::Result<Self> {
        if self.size() == (width, height) {
            return Ok(self);
        }
        let scale_x = width as f64 / self.width as f64;
        let scale_y = height as f64 / self.height as f64;
        let inner = self.scaled_size(scale_x.min(scale_y));
        // Half of what is left over, rounded down to an even number for the colour planes.
        let left = (width - inner.0) / 4 * 2;
        let top = (height - inner.1) / 4 * 2;

        let mut planes = vec![BLACK; width * height * 3 / 2];
        planes[width * height..].fill(GREY);
        let (luma, chroma) = planes.split_at_mut(width * height);
        let (blue, red) = chroma.split_at_mut(width * height / 4);
        // The colour planes have half the size, so everything about them is halved.
        for ((from, to), half) in self
            .planes()
            .into_iter()
            .zip([luma, blue, red])
            .zip([1, 2, 2])
        {
            let scaled = scale(
                from,
                (self.width / half, self.height / half),
                (inner.0 / half, inner.1 / half),
            )?;
            let rows = to.chunks_exact_mut(width / half).skip(top / half);
            for (to, from) in rows.zip(scaled.chunks_exact(inner.0 / half)) {
                to[left / half..][..from.len()].copy_from_slice(from);
            }
        }
        Ok(Self {
            width,
            height,
            planes,
        })
    }
}

fn scale(plane: &[u8], from: (usize, usize), to: (usize, usize)) -> io::Result<Vec<u8>> {
    let from = ImageRef::new(from.0 as u32, from.1 as u32, plane, PixelType::U8)
        .map_err(io::Error::other)?;
    let mut scaled = Image::new(to.0 as u32, to.1 as u32, PixelType::U8);
    // This filter keeps small text sharp.
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::CatmullRom));
    Resizer::new()
        .resize(&from, &mut scaled, &options)
        .map_err(io::Error::other)?;
    Ok(scaled.into_vec())
}

/// Blue, green and red. Shifting a whole pixel lets the compiler handle several at once.
fn channels(pixel: [u8; 4]) -> [i32; 3] {
    let pixel = u32::from_le_bytes(pixel);
    [0, 8, 16].map(|shift| (pixel >> shift & 0xff) as i32)
}
