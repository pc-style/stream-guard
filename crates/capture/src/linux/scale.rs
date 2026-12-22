/// Turns the system's pictures into the pixels of a frame, scaled down when they are too tall.
///
/// Every output pixel is the average of the area it covers, so thin strokes fade evenly instead
/// of disappearing, and nothing spreads further than one output pixel.
pub(super) struct Scaler {
    pub(super) from: (usize, usize),
    pub(super) width: usize,
    pub(super) height: usize,
    columns: Vec<Share>,
    rows: Vec<Share>,
    /// One input row's worth of weighted sums.
    sums: Vec<u16>,
}

/// The input pixels that one output pixel covers, along one axis.
struct Share {
    first: usize,
    /// How much of the output pixel each one fills, out of 256.
    weights: Vec<u16>,
}

/// A picture in memory, four bytes per pixel.
pub(super) struct Picture<'a> {
    pub(super) bytes: &'a [u8],
    /// Bytes from the start of one row to the start of the next.
    pub(super) stride: usize,
    /// Red, green, blue instead of blue, green, red. The fourth byte is ignored either way.
    pub(super) red_first: bool,
}

impl Scaler {
    pub(super) fn new(width: usize, height: usize, max_height: u32) -> Self {
        let to_height = height.min(max_height.max(1) as usize);
        let to_width = if to_height == height {
            width
        } else {
            ((width * to_height + height / 2) / height).max(1)
        };
        Self {
            from: (width, height),
            width: to_width,
            height: to_height,
            columns: shares(width, to_width),
            rows: shares(height, to_height),
            sums: vec![0; width * 4],
        }
    }

    /// `None` when the picture has fewer bytes than its size needs.
    pub(super) fn scale(&mut self, picture: &Picture) -> Option<Vec<u8>> {
        let (width, height) = self.from;
        let row_bytes = width * 4;
        if picture.stride < row_bytes
            || picture.bytes.len() < picture.stride * (height - 1) + row_bytes
        {
            return None;
        }
        let row = |y: usize| {
            let start = y * picture.stride;
            &picture.bytes[start..start + row_bytes]
        };
        let ordered = |[a, b, c, _]: [u8; 4]| {
            if picture.red_first {
                [c, b, a, 255]
            } else {
                [a, b, c, 255]
            }
        };

        let mut pixels = vec![0; self.width * self.height * 4];
        let lines = pixels.chunks_exact_mut(self.width * 4);
        if (self.width, self.height) == self.from {
            for (y, line) in lines.enumerate() {
                for (to, &from) in line.as_chunks_mut().0.iter_mut().zip(row(y).as_chunks().0) {
                    *to = ordered(from);
                }
            }
            return Some(pixels);
        }
        for (share, line) in self.rows.iter().zip(lines) {
            self.sums.fill(0);
            for (y, &weight) in (share.first..).zip(&share.weights) {
                for (sum, &byte) in self.sums.iter_mut().zip(row(y)) {
                    // The weights add up to 256, so this is at most 255 * 256.
                    *sum += u16::from(byte) * weight;
                }
            }
            let sums = self.sums.as_chunks::<4>().0;
            for (share, to) in self.columns.iter().zip(line.as_chunks_mut().0) {
                let mut total = [1 << 15; 4];
                for (sum, &weight) in sums[share.first..].iter().zip(&share.weights) {
                    for (total, &sum) in total.iter_mut().zip(sum) {
                        *total += u32::from(sum) * u32::from(weight);
                    }
                }
                *to = ordered(total.map(|total| (total >> 16) as u8));
            }
        }
        Some(pixels)
    }
}

/// How `from` input pixels are shared out over `to` output pixels, which are never more.
fn shares(from: usize, to: usize) -> Vec<Share> {
    // Measured in pieces of which an input pixel has `to` and an output pixel has `from`.
    (0..to)
        .map(|i| {
            let (start, end) = (i * from, (i + 1) * from);
            let first = start / to;
            // Rounding what has been filled so far, not each part, keeps the sum at 256.
            let filled = |upto: usize| ((upto.clamp(start, end) - start) * 256 + from / 2) / from;
            let weights = (first..end.div_ceil(to))
                .map(|x| (filled((x + 1) * to) - filled(x * to)) as u16)
                .collect();
            Share { first, weights }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scales a picture whose rows follow each other directly.
    fn scale(width: usize, height: usize, max_height: u32, bytes: &[u8]) -> Vec<u8> {
        Scaler::new(width, height, max_height)
            .scale(&Picture {
                bytes,
                stride: width * 4,
                red_first: false,
            })
            .expect("enough bytes")
    }

    #[test]
    fn is_at_most_the_maximum_height_and_never_enlarged() {
        for (max_height, expected) in [
            (2160, (1920, 1080)),
            (1080, (1920, 1080)),
            // 1920 * 1079 / 1080 = 1918.2
            (1079, (1918, 1079)),
            (720, (1280, 720)),
        ] {
            let scaler = Scaler::new(1920, 1080, max_height);
            assert_eq!(
                (scaler.width, scaler.height),
                expected,
                "at most {max_height}"
            );
        }
        assert_eq!(
            Scaler::new(1, 2000, 100).width,
            1,
            "a sliver keeps a column"
        );
    }

    /// Skipping rows would lose the line or keep it whole, depending on where it is.
    #[test]
    fn a_line_one_pixel_high_fades_to_half() {
        for line in 0..4 {
            let mut bytes = [0; 2 * 4 * 4];
            bytes[line * 8..][..8].fill(255);
            // Two pixels per row become one, and four rows become two.
            let mut expected = [0, 0, 0, 255, 0, 0, 0, 255];
            expected[line / 2 * 4..][..3].fill(128);
            assert_eq!(scale(2, 4, 2, &bytes), expected, "line {line}");
        }
    }

    #[test]
    fn a_pixel_on_a_border_counts_for_both_sides() {
        let row = [[0; 4], [90; 4], [240; 4]].concat();
        // The first covers all of 0 and half of 90, the second half of 90 and all of 240:
        // (2 * 0 + 90) / 3 = 30 and (90 + 2 * 240) / 3 = 190.
        let expected = [30, 30, 30, 255, 190, 190, 190, 255].repeat(2);
        assert_eq!(scale(3, 3, 2, &row.repeat(3)), expected);
    }

    #[test]
    fn reads_padded_rows_and_either_colour_order() {
        let bytes = [[1, 2, 3, 0], [9; 4], [4, 5, 6, 0]].concat();
        let read = |bytes, red_first| {
            Scaler::new(1, 2, 2).scale(&Picture {
                bytes,
                stride: 8,
                red_first,
            })
        };
        assert_eq!(read(&bytes, false), Some(vec![1, 2, 3, 255, 4, 5, 6, 255]));
        assert_eq!(read(&bytes, true), Some(vec![3, 2, 1, 255, 6, 5, 4, 255]));
        assert_eq!(
            read(&bytes[..11], false),
            None,
            "the last pixel isn't complete"
        );
    }
}
