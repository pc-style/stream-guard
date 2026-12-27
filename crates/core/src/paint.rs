use std::{ops::Range, sync::LazyLock};

use crate::{Cover, CoverReason, Frame, Rect};

/// Opaque slate (#A4AFC3) in BGRA. It can be told from both white and near-black, and it is rarely
/// the colour of a selection, an error or an empty area.
const COLOUR: [u8; 4] = [0xC3, 0xAF, 0xA4, 0xFF];

/// The lines of the pattern (#B7C0D0) in BGRA.
const LINE: [u8; 4] = [0xD0, 0xC0, 0xB7, 0xFF];

/// The size of the pattern, in frame pixels.
const TILE: usize = 12;

/// Faint circles that overlap, like the print inside bank envelopes, so that a cover can't be
/// mistaken for part of an app. It stays in place when a cover moves, and it says nothing about
/// what is under it. The website draws the same one.
static PATTERN: LazyLock<[[[u8; 4]; TILE]; TILE]> = LazyLock::new(|| {
    let circles = [
        (6.0, 6.0),
        (0.0, 0.0),
        (12.0, 0.0),
        (0.0, 12.0),
        (12.0, 12.0),
    ];
    std::array::from_fn(|y| {
        std::array::from_fn(|x| {
            // How much of a line, one pixel wide and 5.5 from a centre, runs through this pixel.
            let line = |(cx, cy): (f64, f64)| {
                let distance = (x as f64 + 0.5 - cx).hypot(y as f64 + 0.5 - cy);
                (1.0 - (distance - 5.5).abs()).clamp(0.0, 1.0)
            };
            let strength = circles.map(line).into_iter().fold(0.0, f64::max);
            std::array::from_fn(|i| {
                let (from, to) = (f64::from(COLOUR[i]), f64::from(LINE[i]));
                (from + (to - from) * strength).round() as u8
            })
        })
    })
});

/// How far text can spread past its own pixels when a frame is scaled down, in frame pixels.
///
/// Lanczos-3, the widest filter in common use, mixes everything within 3 pixels of a pixel's
/// centre, which is 2.5 pixels from its edge. Bicubic needs 1.5 and bilinear 0.5.
///
/// This is added to every cover, because a frame doesn't say whether it was scaled down. A
/// Retina display captured at half size has one pixel per point, just like a frame that was
/// never scaled.
const BLEED: f64 = 2.5;

/// Covers parts of the frame with an opaque pattern. Blurring can be undone, so nothing is blurred.
///
/// Covers the whole frame when a position is unknown: when a cover or `frame.desktop` is
/// unusable, or when the pixel data doesn't match the frame's size.
pub fn paint_covers(frame: &mut Frame, covers: &[Cover]) {
    if !is_whole(frame) || !frame.desktop.is_usable() {
        return paint_all(frame);
    }
    for cover in covers {
        let Some((columns, rows)) = pixels_under(&cover.rect, frame) else {
            return paint_all(frame);
        };
        fill(frame, columns, rows);
    }
}

/// Match flat backgrounds without ever sampling the private pixels. Paint every cover first:
/// the strip just above one secret may itself contain another secret.
pub fn paint_matched(frame: &mut Frame, covers: &[Cover]) {
    paint_covers(frame, covers);
    if !is_whole(frame) || !frame.desktop.is_usable() {
        return;
    }
    let width = frame.width as usize;
    let mut patches = Vec::new();
    for cover in covers {
        let Some((mut xs, ys)) = pixels_under(&cover.rect, frame) else {
            return; // Already covered the whole frame.
        };
        if xs.is_empty()
            || ys.is_empty()
            || cover.anywhere
            || !matches!(cover.reason, CoverReason::Secret(_))
        {
            continue;
        }
        // Keep the left edge steady as someone types. Never round down, even at the screen edge.
        xs.end = width.min(xs.start.saturating_add(xs.len().next_multiple_of(64)));
        let mut samples = Vec::with_capacity(32);
        for y in [
            ys.start.checked_sub(1),
            (ys.end < frame.height as usize).then_some(ys.end),
        ]
        .into_iter()
        .flatten()
        {
            for i in 0..16 {
                let x = xs.start + xs.len() * (2 * i + 1) / 32;
                let at = (y * width + x) * 4;
                let [b, g, r, _] = frame.pixels[at..at + 4].try_into().unwrap();
                samples.push([b, g, r, 255]);
            }
        }
        samples.sort_unstable();
        let background = samples.get(samples.len() / 2).copied().filter(|colour| {
            samples.iter().filter(|s| *s == colour).count() * 4 >= samples.len() * 3
        });
        patches.push((xs, ys, background));
    }
    for (xs, ys, background) in patches {
        if let Some(colour) = background {
            for y in ys {
                let row = &mut frame.pixels[(y * width + xs.start) * 4..(y * width + xs.end) * 4];
                row.as_chunks_mut::<4>().0.fill(colour);
            }
        } else {
            fill(frame, xs, ys);
        }
    }
}

/// Covers the whole frame.
pub fn paint_all(frame: &mut Frame) {
    if is_whole(frame) {
        fill(frame, 0..frame.width as usize, 0..frame.height as usize);
    } else {
        for (byte, colour) in frame.pixels.iter_mut().zip(COLOUR.iter().cycle()) {
            *byte = *colour;
        }
    }
}

/// Whether there is exactly one pixel of data for each pixel of the frame.
pub(crate) fn is_whole(frame: &Frame) -> bool {
    let size = (frame.width as usize).checked_mul(frame.height as usize);
    size.and_then(|n| n.checked_mul(4)) == Some(frame.pixels.len())
}

/// Paints these columns and rows, which are inside the frame.
fn fill(frame: &mut Frame, columns: Range<usize>, rows: Range<usize>) {
    let width = frame.width as usize;
    for row in rows {
        let mut tile = PATTERN[row % TILE];
        tile.rotate_left(columns.start % TILE);
        let start = row * width;
        let line = &mut frame.pixels[(start + columns.start) * 4..(start + columns.end) * 4];
        for part in line.as_chunks_mut().0.chunks_mut(TILE) {
            part.copy_from_slice(&tile[..part.len()]);
        }
    }
}

/// The place for which exactly these columns and rows are painted. Fewer than five get more.
pub(crate) fn covered_by_paint(columns: Range<usize>, rows: Range<usize>, frame: &Frame) -> Rect {
    let along = |pixels: Range<usize>, origin: f64, size: f64, count: u32| {
        let scale = size / f64::from(count);
        let (from, to) = (pixels.start as f64 + BLEED, pixels.end as f64 - BLEED);
        // Not to the edge of a pixel, where rounding could add another one.
        let (from, to) = (from + 0.1, to - 0.1);
        let middle = (from + to) / 2.0;
        let (from, to) = (from.min(middle - 0.1), to.max(middle + 0.1));
        (origin + from * scale, (to - from) * scale)
    };
    let desktop = &frame.desktop;
    let (x, w) = along(columns, desktop.x, desktop.w, frame.width);
    let (y, h) = along(rows, desktop.y, desktop.h, frame.height);
    Rect::new(x, y, w, h)
}

/// The columns and rows to paint for `rect`. `None` when its position is unknown.
pub(crate) fn pixels_under(rect: &Rect, frame: &Frame) -> Option<(Range<usize>, Range<usize>)> {
    if !rect.is_usable() {
        return None;
    }
    let desktop = &frame.desktop;
    Some((
        span(rect.x, rect.w, desktop.x, desktop.w, frame.width)?,
        span(rect.y, rect.h, desktop.y, desktop.h, frame.height)?,
    ))
}

/// The pixels that `length` desktop units from `start` touch along one axis of a frame, rounded
/// outwards. Empty when they are outside it. `None` when the numbers are too large to convert.
fn span(start: f64, length: f64, origin: f64, size: f64, pixels: u32) -> Option<Range<usize>> {
    let end = start + length;
    // Checked before adding the bleed: what is outside the frame was never mixed into it.
    if end <= origin || start >= origin + size {
        return Some(0..0);
    }
    let pixels = f64::from(pixels);
    let from = (start - origin) * pixels / size - BLEED;
    let to = (end - origin) * pixels / size + BLEED;
    if !from.is_finite() || !to.is_finite() {
        return None;
    }
    Some(from.floor().clamp(0.0, pixels) as usize..to.ceil().clamp(0.0, pixels) as usize)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::{CoverReason, Unreadable};

    /// No byte matches the cover's, so an unpainted byte can't pass for a painted one.
    const SCREEN: [u8; 4] = [1, 2, 3, 4];

    fn frame(width: u32, height: u32, desktop: Rect) -> Frame {
        Frame {
            captured: Instant::now(),
            width,
            height,
            desktop,
            pixels: SCREEN.repeat((width * height) as usize),
        }
    }

    fn cover(x: f64, y: f64, w: f64, h: f64) -> Cover {
        Cover {
            rect: Rect::new(x, y, w, h),
            reason: CoverReason::Window(Unreadable::Failed),
            app: "Example".into(),
            window: 0,
            key: 0,
            element: None,
            anywhere: true,
        }
    }

    #[test]
    fn matched_covers_hide_width_and_replace_every_private_pixel() {
        for background in [[255; 4], [22, 18, 16, 255]] {
            let mut picture = frame(160, 40, Rect::new(0., 0., 160., 40.));
            let mut secret = cover(13., 10., 12., 10.);
            secret.reason = CoverReason::Secret(crate::Kind::Email);
            secret.anywhere = false;
            for (length, end) in [(12., 74), (58., 74), (59., 138), (146., 160)] {
                secret.rect.w = length;
                picture.pixels.as_chunks_mut::<4>().0.fill(background);
                for row in &mut picture.pixels.as_chunks_mut::<640>().0[7..23] {
                    row[10 * 4..].fill(0);
                }
                paint_matched(&mut picture, std::slice::from_ref(&secret));
                for row in &picture.pixels.as_chunks::<640>().0[7..23] {
                    assert_eq!(row[..end * 4], background.repeat(end));
                    assert!(row[end * 4..].iter().all(|&b| b == 0));
                }
            }
        }
    }

    #[test]
    fn matched_covers_use_the_pattern_when_the_background_is_unclear() {
        let mut picture = frame(100, 40, Rect::new(0., 0., 100., 40.));
        let mut secret = cover(13., 10., 12., 10.);
        secret.reason = CoverReason::Secret(crate::Kind::Key);
        secret.anywhere = false;
        // A second secret occupies the strip above this one. Its colour must not escape.
        let above = cover(13., 0., 58., 4.);
        paint_matched(&mut picture, &[secret, above]);
        assert_covered(&picture, 10..74, 0..23);
    }

    /// Checks every pixel: covered inside the given columns and rows, untouched outside them.
    #[track_caller]
    fn assert_covered(frame: &Frame, columns: Range<u32>, rows: Range<u32>) {
        for (i, pixel) in frame.pixels.as_chunks().0.iter().enumerate() {
            let (x, y) = (i as u32 % frame.width, i as u32 / frame.width);
            let inside = columns.contains(&x) && rows.contains(&y);
            let expected = if inside {
                PATTERN[y as usize % TILE][x as usize % TILE]
            } else {
                SCREEN
            };
            assert_eq!(*pixel, expected, "pixel {x},{y}");
        }
    }

    #[test]
    fn every_pixel_of_a_cover_is_opaque() {
        assert!(PATTERN.iter().flatten().all(|pixel| pixel[3] == 255));
    }

    /// 0.4 pixels per unit across and 2/3 down, on a display left of and above the main one.
    #[test]
    fn converts_each_axis_with_its_own_scale_and_origin() {
        let mut frame = frame(100, 60, Rect::new(-300.0, -130.0, 250.0, 90.0));
        paint_covers(&mut frame, &[cover(-213.0, -97.0, 61.0, 17.0)]);
        // Across: 87 * 0.4 = 34.8, less 2.5 is 32.3. 148 * 0.4 = 59.2, plus 2.5 is 61.7.
        // Down: 33 * 2/3 = 22, less 2.5 is 19.5. 50 * 2/3 = 33.3, plus 2.5 is 35.8.
        assert_covered(&frame, 32..62, 19..36);
    }

    /// A Retina display at full size has two pixels per unit. The bleed stays in pixels.
    #[test]
    fn converts_when_there_are_more_pixels_than_units() {
        let mut frame = frame(80, 60, Rect::new(0.0, 0.0, 40.0, 30.0));
        paint_covers(&mut frame, &[cover(10.25, 7.0, 5.0, 4.5)]);
        // Across: 20.5 - 2.5 = 18 exactly, and 30.5 + 2.5 = 33 exactly.
        // Down: 14 - 2.5 = 11.5, and 23 + 2.5 = 25.5.
        assert_covered(&frame, 18..33, 11..26);
    }

    #[test]
    fn clips_covers_that_cross_an_edge() {
        // Half a pixel per unit across, a quarter down.
        let desktop = Rect::new(-70.0, 30.0, 140.0, 200.0);
        for (cover, columns, rows) in [
            // Left: ends 13 units in, 6.5 + 2.5 = 9.
            (cover(-90.0, 70.0, 33.0, 41.0), 0..9, 7..23),
            // Right: starts 117 units in, 58.5 - 2.5 = 56.
            (cover(47.0, 70.0, 99.0, 41.0), 56..70, 7..23),
            // Top: ends 22 units down, 5.5 + 2.5 = 8.
            (cover(-40.0, 11.0, 20.0, 41.0), 12..28, 0..8),
            // Bottom: starts 187 units down, 46.75 - 2.5 = 44.25.
            (cover(-40.0, 217.0, 20.0, 41.0), 12..28, 44..50),
            // All four at once.
            (cover(-500.0, -500.0, 1000.0, 1000.0), 0..70, 0..50),
        ] {
            let mut frame = frame(70, 50, desktop);
            paint_covers(&mut frame, &[cover]);
            assert_covered(&frame, columns, rows);
        }
    }

    /// Text on the next display was never mixed into this one, so touching covers paint nothing.
    #[test]
    fn a_cover_outside_the_frame_paints_nothing() {
        let mut frame = frame(70, 50, Rect::new(-70.0, 30.0, 140.0, 200.0));
        let outside = [
            cover(-90.0, 70.0, 20.0, 41.0),
            cover(70.0, 70.0, 20.0, 41.0),
            cover(-40.0, 10.0, 20.0, 20.0),
            cover(-40.0, 230.0, 20.0, 41.0),
        ];
        paint_covers(&mut frame, &outside);
        assert_covered(&frame, 0..0, 0..0);

        // A tenth of a unit inside the left edge: 0.05 + 2.5 = 2.55.
        paint_covers(&mut frame, &[cover(-90.0, 70.0, 20.1, 41.0)]);
        assert_covered(&frame, 0..3, 7..23);
    }

    #[test]
    fn an_unknown_position_covers_the_whole_frame() {
        let desktop = Rect::new(0.0, 0.0, 70.0, 50.0);
        for unknown in [
            cover(9.0, 9.0, 0.0, 5.0),
            cover(9.0, 9.0, 5.0, -5.0),
            cover(f64::NAN, 9.0, 5.0, 5.0),
            cover(9.0, 9.0, f64::INFINITY, 5.0),
            // Finite, but too large to convert.
            cover(9.0, 9.0, f64::MAX, 5.0),
        ] {
            let mut frame = frame(70, 50, desktop);
            paint_covers(&mut frame, &[cover(20.0, 20.0, 5.0, 5.0), unknown]);
            assert_covered(&frame, 0..70, 0..50);
        }

        for desktop in [Rect::default(), Rect::new(f64::NAN, 0.0, 70.0, 50.0)] {
            let mut frame = frame(70, 50, desktop);
            paint_covers(&mut frame, &[cover(20.0, 20.0, 5.0, 5.0)]);
            assert_covered(&frame, 0..70, 0..50);
        }
    }

    /// Without the right amount of data, nobody knows which pixel belongs where.
    #[test]
    fn pixel_data_of_the_wrong_length_is_covered_to_its_last_byte() {
        let whole = 70 * 50 * 4;
        for length in [0, 3, 1000, whole - 1, whole + 4] {
            let mut frame = frame(70, 50, Rect::new(0.0, 0.0, 70.0, 50.0));
            frame.pixels.resize(length, 1);
            paint_covers(&mut frame, &[cover(20.0, 20.0, 5.0, 5.0)]);
            let covered = COLOUR.iter().cycle().take(length);
            assert!(frame.pixels.iter().eq(covered), "{length} bytes");
        }

        // A size whose byte count doesn't fit in 64 bits.
        let mut frame = frame(1, 1, Rect::new(0.0, 0.0, 70.0, 50.0));
        (frame.width, frame.height) = (u32::MAX, u32::MAX);
        paint_covers(&mut frame, &[]);
        assert_eq!(frame.pixels, COLOUR);
    }
}
