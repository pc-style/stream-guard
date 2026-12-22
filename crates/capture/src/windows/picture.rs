//! Turns desktop images from the graphics card into frame pixels. No system calls, so all of it
//! can be tested on any system.

/// A desktop image as the graphics card stores it: never rotated, and rows can be padded.
pub(crate) struct Surface<'a> {
    pub bytes: &'a [u8],
    /// Bytes from the start of one row to the next.
    pub pitch: usize,
    pub width: usize,
    pub height: usize,
    pub format: Format<'a>,
}

#[derive(Clone, Copy)]
pub(crate) enum Format<'a> {
    Bgra8,
    /// Linear RGBA half floats, which HDR displays use, and the table from [`srgb_table`].
    HalfFloat(&'a [u8]),
}

impl Format<'_> {
    pub fn pixel_bytes(self) -> usize {
        match self {
            Self::Bgra8 => 4,
            Self::HalfFloat(_) => 8,
        }
    }
}

/// How far the surface must be turned clockwise to look like the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Turn {
    None,
    Quarter,
    Half,
    ThreeQuarters,
}

impl Turn {
    /// Converts a size between the surface and the desktop, in either direction.
    pub fn size(self, (width, height): (u32, u32)) -> (u32, u32) {
        match self {
            Self::None | Self::Half => (width, height),
            Self::Quarter | Self::ThreeQuarters => (height, width),
        }
    }
}

/// The size of a frame that is at most `max_height` tall and keeps the desktop's shape.
pub(crate) fn frame_size((width, height): (u32, u32), max_height: u32) -> (u32, u32) {
    let max_height = max_height.max(1);
    if height <= max_height {
        return (width, height);
    }
    let (w, h, max) = (u64::from(width), u64::from(height), u64::from(max_height));
    // Never more than `width`, so it fits.
    let scaled = ((w * max + h / 2) / h).max(1) as u32;
    (scaled, max_height)
}

/// How often an image can be halved before it is smaller than the size it is needed in.
pub(crate) fn halvings(from: (u32, u32), to: (u32, u32)) -> u32 {
    (1..32)
        .take_while(|n| from.0 >> n >= to.0.max(1) && from.1 >> n >= to.1.max(1))
        .count() as u32
}

/// The frame of the given size that shows `surface`, as packed BGRA.
pub(crate) fn frame_pixels(surface: &Surface, turn: Turn, size: (u32, u32)) -> Vec<u8> {
    let (width, height) = turn.size(size);
    turned(
        shrunk(surface, width as usize, height as usize),
        width as usize,
        turn,
    )
}

/// Averages the source pixels that each pixel of the smaller picture covers.
fn shrunk(surface: &Surface, width: usize, height: usize) -> Vec<u8> {
    let mut converted = vec![0; surface.width * 4];
    let mut out = Vec::with_capacity(width * height * 4);
    if (surface.width, surface.height) == (width, height) {
        for y in 0..height {
            out.extend_from_slice(surface.row(y, &mut converted));
        }
    } else {
        let columns = shares(surface.width, width);
        let mut sums = vec![[0.0; 4]; surface.width];
        for rows in shares(surface.height, height) {
            sums.fill([0.0; 4]);
            for (y, share) in rows {
                let row = surface.row(y, &mut converted);
                // One flat loop, which the compiler turns into much faster code than a nested one.
                for (sum, &value) in sums.as_flattened_mut().iter_mut().zip(row) {
                    *sum += f32::from(value) * share;
                }
            }
            for cells in &columns {
                // Half a step more, so that cutting off the fraction rounds to the nearest.
                let mut pixel = [0.5; 4];
                for &(x, share) in cells {
                    for (total, sum) in pixel.iter_mut().zip(sums[x]) {
                        *total += sum * share;
                    }
                }
                out.extend(pixel.map(|value: f32| value as u8));
            }
        }
    }
    // The desktop's alpha has no meaning, and a program that blends the frame would use it.
    for alpha in out.iter_mut().skip(3).step_by(4) {
        *alpha = 255;
    }
    out
}

/// For each line of the smaller picture, the source lines it covers and how much each counts.
fn shares(from: usize, to: usize) -> Vec<Vec<(usize, f32)>> {
    // Measured in units of 1/`to` of a source line, so every edge is a whole number.
    (0..to)
        .map(|line| {
            let (start, end) = (line * from, (line + 1) * from);
            (start / to..end.div_ceil(to))
                .map(|source| {
                    let overlap = end.min((source + 1) * to) - start.max(source * to);
                    (source, overlap as f32 / from as f32)
                })
                .collect()
        })
        .collect()
}

impl Surface<'_> {
    /// A row as BGRA, converted into `converted` when the surface holds something else.
    fn row<'b>(&'b self, y: usize, converted: &'b mut [u8]) -> &'b [u8] {
        let row = &self.bytes[y * self.pitch..][..self.width * self.format.pixel_bytes()];
        let Format::HalfFloat(table) = self.format else {
            return row;
        };
        let (to, _) = converted.as_chunks_mut::<4>();
        let (from, _) = row.as_chunks::<8>();
        for (to, &[r0, r1, g0, g1, b0, b1, ..]) in to.iter_mut().zip(from) {
            let value = |low, high| table[usize::from(u16::from_le_bytes([low, high]))];
            *to = [value(b0, b1), value(g0, g1), value(r0, r1), 255];
        }
        converted
    }
}

fn turned(pixels: Vec<u8>, width: usize, turn: Turn) -> Vec<u8> {
    if turn == Turn::None {
        return pixels;
    }
    let (right, bottom) = (width - 1, pixels.len() / 4 / width - 1);
    let (out_width, out_height) = match turn {
        Turn::None | Turn::Half => (right + 1, bottom + 1),
        Turn::Quarter | Turn::ThreeQuarters => (bottom + 1, right + 1),
    };
    let mut out = Vec::with_capacity(pixels.len());
    for y in 0..out_height {
        for x in 0..out_width {
            let (from_x, from_y) = match turn {
                Turn::None => (x, y),
                Turn::Quarter => (y, bottom - x),
                Turn::Half => (right - x, bottom - y),
                Turn::ThreeQuarters => (right - y, x),
            };
            out.extend_from_slice(&pixels[(from_y * width + from_x) * 4..][..4]);
        }
    }
    out
}

/// The sRGB value for every possible half float, where `white` is the brightness of plain white.
/// Brighter parts of HDR pictures come out white.
pub(crate) fn srgb_table(white: f32) -> Vec<u8> {
    (0..=u16::MAX)
        .map(|bits| {
            let light = (half_to_f32(bits) / white).clamp(0.0, 1.0);
            let srgb = if light <= 0.003_130_8 {
                light * 12.92
            } else {
                1.055 * light.powf(1.0 / 2.4) - 0.055
            };
            // Not a number becomes 0.
            (srgb * 255.0 + 0.5) as u8
        })
        .collect()
}

fn half_to_f32(bits: u16) -> f32 {
    let fraction = f32::from(bits & 0x3ff) / 1024.0;
    let size = match i32::from((bits >> 10) & 0x1f) {
        0 => fraction * 2f32.powi(-14),
        31 if fraction == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        exponent => (1.0 + fraction) * 2f32.powi(exponent - 15),
    };
    if bits & 0x8000 == 0 { size } else { -size }
}

/// What the mouse pointer looks like.
pub(crate) struct Pointer {
    width: i64,
    inks: Vec<Ink>,
}

/// What one pixel of the pointer does to the picture below it.
#[derive(Clone, Copy)]
enum Ink {
    Paint { bgr: [u8; 3], alpha: u8 },
    Invert([u8; 3]),
}

impl Ink {
    fn over(self, below: [u8; 3]) -> [u8; 3] {
        let mut out = below;
        for (out, ink) in out.iter_mut().zip(match self {
            Self::Paint { bgr, .. } | Self::Invert(bgr) => bgr,
        }) {
            *out = match self {
                Self::Paint { alpha, .. } => {
                    let (ink, below, alpha) = (u32::from(ink), u32::from(*out), u32::from(alpha));
                    // Never more than 255.
                    ((ink * alpha + below * (255 - alpha) + 127) / 255) as u8
                }
                Self::Invert(_) => *out ^ ink,
            };
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PointerKind {
    /// One bit per pixel: a mask of what to keep, and below it a mask of what to invert.
    Monochrome,
    Color,
    /// Alpha says whether a pixel replaces the picture or inverts it.
    MaskedColor,
}

impl Pointer {
    /// `None` when the size doesn't match the data.
    pub fn new(
        kind: PointerKind,
        (width, height): (usize, usize),
        pitch: usize,
        bytes: &[u8],
    ) -> Option<Self> {
        let height = match kind {
            PointerKind::Monochrome => height / 2,
            PointerKind::Color | PointerKind::MaskedColor => height,
        };
        let paint = |bgr, alpha| Ink::Paint { bgr, alpha };
        let mut inks = Vec::new();
        for y in 0..height {
            for x in 0..width {
                inks.push(if kind == PointerKind::Monochrome {
                    let bit = |row: usize| {
                        let byte = bytes.get(row * pitch + x / 8)?;
                        Some(byte & (0x80 >> (x % 8)) != 0)
                    };
                    match (bit(y)?, bit(y + height)?) {
                        (true, false) => paint([0; 3], 0),
                        (true, true) => Ink::Invert([255; 3]),
                        (false, false) => paint([0; 3], 255),
                        (false, true) => paint([255; 3], 255),
                    }
                } else {
                    let &[b, g, r, a] = bytes.get(y * pitch + x * 4..)?.first_chunk()?;
                    let bgr = [b, g, r];
                    match (kind, a) {
                        (PointerKind::Color, alpha) => paint(bgr, alpha),
                        (_, 0) => paint(bgr, 255),
                        _ => Ink::Invert(bgr),
                    }
                });
            }
        }
        Some(Self {
            width: width as i64,
            inks,
        })
    }

    /// Draws the pointer with its top left corner at `at`, in desktop pixels from the display's
    /// own corner. A frame pixel that covers several desktop pixels gets their average.
    pub fn draw(&self, pixels: &mut [u8], size: (u32, u32), desktop: (u32, u32), at: (i32, i32)) {
        let height = self.inks.len() as i64 / self.width.max(1);
        let columns = Reach::new(at.0, self.width, size.0, desktop.0);
        let rows = Reach::new(at.1, height, size.1, desktop.1);
        for y in rows.frame() {
            for x in columns.frame() {
                let start = (y * i64::from(size.0) + x) as usize * 4;
                let Some(&[b, g, r]) = pixels.get(start..).and_then(|p| p.first_chunk()) else {
                    return;
                };
                let mut totals = [0; 3];
                let mut count = 0;
                for row in rows.desktop(y) {
                    for column in columns.desktop(x) {
                        let color =
                            if (0..height).contains(&row) && (0..self.width).contains(&column) {
                                self.inks[(row * self.width + column) as usize].over([b, g, r])
                            } else {
                                [b, g, r]
                            };
                        for (total, value) in totals.iter_mut().zip(color) {
                            *total += u32::from(value);
                        }
                        count += 1;
                    }
                }
                for (pixel, total) in pixels[start..].iter_mut().zip(totals) {
                    // Never more than 255. `count` isn't 0, because frames are never enlarged.
                    *pixel = ((total + count / 2) / count) as u8;
                }
            }
        }
    }
}

/// Where the pointer reaches along one axis.
struct Reach {
    at: i64,
    length: i64,
    frame: i64,
    desktop: i64,
}

impl Reach {
    fn new(at: i32, length: i64, frame: u32, desktop: u32) -> Self {
        Self {
            at: at.into(),
            length,
            frame: frame.into(),
            desktop: desktop.into(),
        }
    }

    /// The frame pixels the pointer can touch.
    fn frame(&self) -> std::ops::Range<i64> {
        let first = (self.at * self.frame).div_euclid(self.desktop);
        let last = ((self.at + self.length) * self.frame).div_euclid(self.desktop);
        first.max(0)..(last + 1).min(self.frame)
    }

    /// The desktop pixels that frame pixel `line` shows, counted from the pointer's corner.
    fn desktop(&self, line: i64) -> std::ops::Range<i64> {
        let edge = |line: i64| line * self.desktop / self.frame - self.at;
        edge(line)..edge(line + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gray pixels, with bytes after each row that must not show up.
    fn gray(rows: &[&[u8]]) -> (Vec<u8>, usize) {
        let mut bytes = Vec::new();
        for row in rows {
            bytes.extend(row.iter().flat_map(|&v| [v, v, v, 0]));
            bytes.extend([99; 12]);
        }
        (bytes, rows[0].len() * 4 + 12)
    }

    fn frame(rows: &[&[u8]], turn: Turn, size: (u32, u32)) -> Vec<u8> {
        let (bytes, pitch) = gray(rows);
        let surface = Surface {
            bytes: &bytes,
            pitch,
            width: rows[0].len(),
            height: rows.len(),
            format: Format::Bgra8,
        };
        let pixels = frame_pixels(&surface, turn, size);
        assert!(pixels.iter().skip(3).step_by(4).all(|&alpha| alpha == 255));
        pixels.into_iter().step_by(4).collect()
    }

    // Microsoft's sample puts surface pixel (x, y) of a display rotated by 90 degrees at
    // (surface height - 1 - y, x), and by 270 degrees at (y, surface width - 1 - x).
    #[test]
    fn rotated_displays_come_out_upright() {
        let rows: &[&[u8]] = &[&[1, 2, 3], &[4, 5, 6]];
        assert_eq!(frame(rows, Turn::None, (3, 2)), [1, 2, 3, 4, 5, 6]);
        assert_eq!(frame(rows, Turn::Quarter, (2, 3)), [4, 1, 5, 2, 6, 3]);
        assert_eq!(frame(rows, Turn::Half, (3, 2)), [6, 5, 4, 3, 2, 1]);
        assert_eq!(frame(rows, Turn::ThreeQuarters, (2, 3)), [3, 6, 2, 5, 1, 4]);
    }

    #[test]
    fn smaller_frames_average_what_each_pixel_covers() {
        // Each pixel covers one and a half: (0 + 90 / 2) / 1.5 and (90 / 2 + 240) / 1.5.
        assert_eq!(frame(&[&[0, 90, 240]], Turn::None, (2, 1)), [30, 190]);
        assert_eq!(frame(&[&[0], &[90], &[240]], Turn::None, (1, 2)), [30, 190]);
        // The surface lies on its side, so its height becomes the frame's width.
        let rows: &[&[u8]] = &[&[10, 20, 50, 60], &[30, 40, 70, 80]];
        assert_eq!(frame(rows, Turn::Quarter, (1, 2)), [25, 65]);
    }

    #[test]
    fn frames_keep_their_shape_and_never_grow() {
        assert_eq!(frame_size((1920, 1080), 1080), (1920, 1080));
        assert_eq!(frame_size((1920, 1081), 1080), (1918, 1080));
        assert_eq!(frame_size((3840, 2160), 1080), (1920, 1080));
        assert_eq!(frame_size((1080, 1920), 1080), (608, 1080));
        assert_eq!(frame_size((800, 600), 1080), (800, 600));
    }

    #[test]
    fn halving_stops_before_the_image_is_too_small() {
        assert_eq!(halvings((3840, 2160), (1920, 1080)), 1);
        assert_eq!(halvings((3838, 2160), (1920, 1080)), 0);
        assert_eq!(halvings((3840, 2158), (1920, 1080)), 0);
        assert_eq!(halvings((7680, 4320), (1920, 1080)), 2);
        assert_eq!(halvings((1920, 1080), (1920, 1080)), 0);
    }

    #[test]
    fn hdr_white_and_colors_match_a_normal_display() {
        // Red 1.25, green 2.5, blue 10, then red -1, green not a number, blue 0. White is 2.5.
        let halves: [u16; 8] = [0x3d00, 0x4100, 0x4900, 0, 0xbc00, 0x7e00, 0, 0];
        let bytes: Vec<u8> = halves.into_iter().flat_map(u16::to_le_bytes).collect();
        let table = srgb_table(2.5);
        let surface = Surface {
            bytes: &bytes,
            pitch: 16,
            width: 2,
            height: 1,
            format: Format::HalfFloat(&table),
        };
        // Half of the light is 188 in sRGB.
        assert_eq!(
            frame_pixels(&surface, Turn::None, (2, 1)),
            [255, 255, 188, 255, 0, 0, 0, 255]
        );
    }

    #[test]
    fn pointer_is_scaled_with_the_frame_and_cut_off_at_its_edge() {
        let white = [255; 4].repeat(4);
        let pointer = Pointer::new(PointerKind::Color, (2, 2), 8, &white).unwrap();

        // The desktop is twice as large. The pointer covers a quarter of each of four pixels.
        let mut pixels = [0, 0, 0, 255].repeat(9);
        pointer.draw(&mut pixels, (3, 3), (6, 6), (1, 1));
        let blue: Vec<u8> = pixels.iter().copied().step_by(4).collect();
        assert_eq!(blue, [64, 64, 0, 64, 64, 0, 0, 0, 0]);

        let mut pixels = [0, 0, 0, 255].repeat(4);
        pointer.draw(&mut pixels, (2, 2), (2, 2), (-1, 1));
        let blue: Vec<u8> = pixels.iter().copied().step_by(4).collect();
        assert_eq!(blue, [0, 0, 255, 0]);
    }

    #[test]
    fn pointers_can_invert_the_picture() {
        let draw = |pointer: Pointer, width: u32| {
            let mut pixels = [10, 20, 30, 255].repeat(width as usize);
            pointer.draw(&mut pixels, (width, 1), (width, 1), (0, 0));
            pixels
        };
        // Keep, invert, black, white.
        let masks = [0b1100_0000, 0b0101_0000];
        let mono = Pointer::new(PointerKind::Monochrome, (4, 2), 1, &masks).unwrap();
        assert_eq!(
            draw(mono, 4),
            [
                10, 20, 30, 255, 245, 235, 225, 255, 0, 0, 0, 255, 255, 255, 255, 255
            ]
        );
        let masked = [1, 2, 3, 0, 255, 0, 255, 255];
        let masked = Pointer::new(PointerKind::MaskedColor, (2, 1), 8, &masked).unwrap();
        assert_eq!(draw(masked, 2), [1, 2, 3, 255, 245, 20, 225, 255]);
    }

    #[test]
    fn a_pointer_with_missing_data_is_refused() {
        assert!(Pointer::new(PointerKind::Color, (2, 2), 8, &[0; 15]).is_none());
        assert!(Pointer::new(PointerKind::Monochrome, (8, 4), 1, &[0; 3]).is_none());
    }
}
