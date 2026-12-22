//! Decides whether a secret can be read in an output frame.
//!
//! The page draws a marker that names its current layout, so an unprotected picture of the screen
//! says exactly where each letter of each secret is. An output frame is compared with the
//! unprotected picture of the same moment: a letter is readable when its outline is still there.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use crate::browser::Layouts;

/// How far the capture time of an output frame may be from the time the test saw the same picture.
const CLOCK_SLACK: Duration = Duration::from_millis(100);

/// A step in brightness between two neighbouring pixels that counts as part of an outline.
const OUTLINE: i32 = 40;

/// A letter's outline has at least this many steps. Less is background or a letter cut off.
const FEWEST_STEPS: usize = 4;

/// The side of one of the marker's squares, and the marker's place on the page.
const SQUARE: usize = 6;
const MARKER_AT: f32 = 8.0;

/// A picture kept compressed, because a scene has hundreds of them.
pub struct Packed(Vec<u8>);

impl Packed {
    pub fn new(pixels: &[u8]) -> Self {
        Self(lz4_flex::compress_prepend_size(pixels))
    }

    pub fn unpack(&self) -> Vec<u8> {
        lz4_flex::decompress_size_prepended(&self.0).expect("this program compressed it")
    }
}

/// An unprotected picture, and the time during which the screen looked like that.
pub struct Shot {
    pub first: Instant,
    pub last: Instant,
    pub picture: Packed,
}

/// What one output frame shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Letters of secrets that the page says are in view.
    pub reported: usize,
    /// How many of those the screen itself shows.
    pub on_screen: usize,
    /// How many can be read in the output frame.
    pub readable: usize,
    /// How much of the picture differs from the screen, from 0 to 1. `None` when the test missed
    /// the picture that the engine captured.
    pub covered: Option<f64>,
}

pub struct Judge<'a> {
    shots: &'a [Shot],
    layouts: &'a Layouts,
    width: usize,
    /// The pictures near the current output frame.
    near: BTreeMap<usize, (Vec<u8>, Option<Marker>)>,
}

impl<'a> Judge<'a> {
    pub fn new(shots: &'a [Shot], layouts: &'a Layouts, width: usize) -> Self {
        Self {
            shots,
            layouts,
            width,
            near: BTreeMap::new(),
        }
    }

    /// Looks at one output frame. `None` when nothing says what the screen showed at that moment.
    pub fn look(&mut self, captured: Instant, output: &[u8]) -> Option<Look> {
        let near: Vec<usize> = (0..self.shots.len())
            .filter(|&i| {
                let shot = &self.shots[i];
                shot.first <= captured + CLOCK_SLACK && captured <= shot.last + CLOCK_SLACK
            })
            .collect();
        self.near.retain(|i, _| near.contains(i));
        for &i in &near {
            self.near.entry(i).or_insert_with(|| {
                let pixels = self.shots[i].picture.unpack();
                let marker = Marker::find(&pixels, self.width);
                (pixels, marker)
            });
        }

        // When the marker is covered, the picture with the most pixels in common is the right
        // one: covers can only take pixels away from it.
        let shown = Marker::find(output, self.width);
        let best = self
            .near
            .values()
            .filter(|(pixels, marker)| {
                pixels.len() == output.len() && (shown.is_none() || *marker == shown)
            })
            .map(|(pixels, marker)| (same_pixels(pixels, output), pixels, marker))
            .max_by_key(|(same, ..)| *same);
        let (screen, marker, covered) = match best {
            Some((same, pixels, Some(marker))) => (
                pixels.as_slice(),
                *marker,
                Some(1.0 - same as f64 / (output.len() / 4) as f64),
            ),
            // The browser can draw twice in a few milliseconds, and the test may miss one of the
            // two. The marker still says where the letters are, and anything drawn there counts.
            _ => (output, shown?, None),
        };
        let secrets = self.layouts.get(&(marker.tab, marker.n))?;

        let reported = secrets.iter().flatten().count();
        let mut on_screen = 0;
        let mut readable = 0;
        for letter in secrets.iter().flatten() {
            let (steps, kept) = outline(screen, output, self.width, &marker, letter);
            if steps >= FEWEST_STEPS {
                on_screen += 1;
                // A third of a letter is often enough to guess it.
                readable += usize::from(kept * 3 >= steps);
            }
        }
        Some(Look {
            reported,
            on_screen,
            readable,
            covered,
        })
    }
}

fn same_pixels(a: &[u8], b: &[u8]) -> usize {
    let (a, _) = a.as_chunks::<4>();
    let (b, _) = b.as_chunks::<4>();
    // The fourth byte is unused, and may differ between two ways of capturing.
    a.iter().zip(b).filter(|(a, b)| a[..3] == b[..3]).count()
}

/// How many steps in brightness a letter has on the screen, and how many of them the output still
/// shows. Comparing steps instead of colours also catches text behind a see-through cover, and no
/// solid cover of any colour can pass for text.
fn outline(
    screen: &[u8],
    output: &[u8],
    width: usize,
    marker: &Marker,
    letter: &[f32; 4],
) -> (usize, usize) {
    let height = screen.len() / 4 / width;
    let left = marker.x as f32 - MARKER_AT + letter[0];
    let top = marker.y as f32 - MARKER_AT + letter[1];
    // A negative start becomes 0 in the conversion.
    let (x0, y0) = (left.round() as usize, top.round() as usize);
    let x1 = ((left + letter[2]).round() as usize).min(width);
    let y1 = ((top + letter[3]).round() as usize).min(height);

    let mut steps = 0;
    let mut kept = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let here = y * width + x;
            let right = (x + 1 < x1).then_some(here + 1);
            let below = (y + 1 < y1).then_some(here + width);
            for next in [right, below].into_iter().flatten() {
                let step = brightness(screen, next) - brightness(screen, here);
                if step.abs() >= OUTLINE {
                    steps += 1;
                    let shown = brightness(output, next) - brightness(output, here);
                    kept += usize::from(shown * step.signum() * 4 >= step.abs());
                }
            }
        }
    }
    (steps, kept)
}

fn brightness(pixels: &[u8], index: usize) -> i32 {
    let at = index * 4;
    let [b, g, r] = [pixels[at], pixels[at + 1], pixels[at + 2]].map(i32::from);
    (29 * b + 150 * g + 77 * r) >> 8
}

/// The row of squares that the page draws. It names the layout on screen and shows where the page is.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Marker {
    tab: u8,
    n: u16,
    x: usize,
    y: usize,
}

impl Marker {
    fn find(pixels: &[u8], width: usize) -> Option<Self> {
        let height = pixels.len() / 4 / width;
        let (pixels, _) = pixels.as_chunks::<4>();
        // Rows this far apart always meet the marker, whatever its place.
        (0..height).step_by(SQUARE).find_map(|y| {
            let row = &pixels[y * width..(y + 1) * width];
            let x = row.iter().position(is_magenta)?;
            let up = (0..y)
                .rev()
                .take_while(|&y| is_magenta(&pixels[y * width + x]))
                .count();
            Self::read(pixels, width, x, y - up)
        })
    }

    fn read(pixels: &[[u8; 4]], width: usize, x: usize, y: usize) -> Option<Self> {
        let square = |i: usize| {
            let x = x + i * SQUARE + SQUARE / 2;
            (x < width)
                .then(|| pixels.get((y + SQUARE / 2) * width + x))
                .flatten()
        };
        for (i, expected) in [is_magenta, is_green, is_magenta, is_green]
            .into_iter()
            .enumerate()
        {
            if !expected(square(i)?) {
                return None;
            }
        }
        let bits = |from: usize, size: usize| {
            (from..from + size).try_fold(0u32, |value, i| match square(4 + i)?[..3] {
                [0..60, 0..60, 0..60] => Some(value << 1),
                [200..=255, 200..=255, 200..=255] => Some(value << 1 | 1),
                _ => None,
            })
        };
        let (tab, n, check) = (bits(0, 2)?, bits(2, 16)?, bits(18, 6)?);
        ((n * 7 + tab * 13 + 29) % 64 == check).then_some(Self {
            tab: tab as u8,
            n: n as u16,
            x,
            y,
        })
    }
}

fn is_magenta(pixel: &[u8; 4]) -> bool {
    matches!(pixel, [200..=255, 0..60, 200..=255, _])
}

fn is_green(pixel: &[u8; 4]) -> bool {
    matches!(pixel, [0..60, 200..=255, 0..60, _])
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use super::*;

    const WIDTH: usize = 240;
    const HEIGHT: usize = 60;
    const PAPER: [u8; 4] = [255, 255, 255, 0];
    const INK: [u8; 4] = [30, 20, 10, 0];

    /// Where the page starts in these pictures.
    const PAGE: (usize, usize) = (10, 4);

    #[derive(Clone)]
    struct Picture(Vec<[u8; 4]>);

    impl Picture {
        /// A page with layout `n` and two letters, the first at `x` on the page. Each letter is
        /// an upright bar, 2 pixels wide and 12 high, so its outline has 24 steps, 2 in each row.
        fn page(n: u16, x: usize) -> Self {
            let mut picture = Self(vec![PAPER; WIDTH * HEIGHT]);
            let check = (u32::from(n) * 7 + 13 + 29) % 64;
            let bits = format!("01{n:016b}{check:06b}");
            let squares = [
                [255, 0, 255, 0],
                [0, 255, 0, 0],
                [255, 0, 255, 0],
                [0, 255, 0, 0],
            ]
            .into_iter()
            .chain(
                bits.chars()
                    .map(|bit| if bit == '1' { [255; 4] } else { [0; 4] }),
            );
            for (i, colour) in squares.enumerate() {
                let left = PAGE.0 + 8 + i * 6;
                picture.fill(left..left + 6, 12..18, colour);
            }
            for bar in [x + 2, x + 10] {
                picture.fill(PAGE.0 + bar..PAGE.0 + bar + 2, 34..46, INK);
            }
            picture
        }

        fn fill(&mut self, columns: Range<usize>, rows: Range<usize>, colour: [u8; 4]) {
            for y in rows {
                self.0[y * WIDTH + columns.start..y * WIDTH + columns.end].fill(colour);
            }
        }

        fn covered(mut self, columns: Range<usize>, rows: Range<usize>, colour: [u8; 4]) -> Self {
            self.fill(columns, rows, colour);
            self
        }
    }

    /// What the page reports for `Picture::page(_, x)`.
    fn letters(x: f32) -> Vec<Vec<[f32; 4]>> {
        vec![vec![[x, 30.0, 8.0, 12.0], [x + 8.0, 30.0, 8.0, 12.0]]]
    }

    /// Judges `output` when the screen showed the secret at 100, then 20 ms later at 140.
    fn look(output: &Picture) -> Option<Look> {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let shot = |picture: Picture, first, last| Shot {
            first: at(first),
            last: at(last),
            picture: Packed::new(picture.0.as_flattened()),
        };
        let shots = [
            shot(Picture::page(1, 100), 0, 20),
            shot(Picture::page(2, 140), 20, 40),
        ];
        let layouts = [(1, 100.0), (2, 140.0), (3, 180.0)]
            .map(|(n, x)| ((1, n), letters(x)))
            .into();
        Judge::new(&shots, &layouts, WIDTH).look(at(20), output.0.as_flattened())
    }

    fn readable(output: Picture) -> usize {
        look(&output).expect("the marker is known").readable
    }

    #[test]
    fn an_uncovered_secret_can_be_read() {
        let look = look(&Picture::page(1, 100)).unwrap();
        assert_eq!(
            look,
            Look {
                reported: 2,
                on_screen: 2,
                readable: 2,
                covered: Some(0.0)
            }
        );
    }

    #[test]
    fn a_solid_cover_of_any_colour_hides_it() {
        // The letters are at 110 to 126 on the screen.
        for colour in [INK, PAPER, [255, 92, 124, 255]] {
            assert_eq!(
                readable(Picture::page(1, 100).covered(108..128, 30..50, colour)),
                0
            );
        }
        assert_eq!(
            readable(Picture::page(1, 100).covered(108..118, 30..50, INK)),
            1
        );
    }

    #[test]
    fn a_third_of_a_letter_can_be_read() {
        // The letters are in rows 34 to 46, so 4 of 12 rows stay visible, then 3.
        assert_eq!(
            readable(Picture::page(1, 100).covered(108..128, 38..50, INK)),
            2
        );
        assert_eq!(
            readable(Picture::page(1, 100).covered(108..128, 37..50, INK)),
            0
        );
    }

    #[test]
    fn a_see_through_cover_hides_nothing() {
        let mut output = Picture::page(1, 100);
        for pixel in &mut output.0[30 * WIDTH..50 * WIDTH] {
            *pixel = pixel.map(|v| v / 2);
        }
        assert_eq!(readable(output), 2);
    }

    #[test]
    fn a_cover_left_behind_by_a_moving_secret_hides_nothing() {
        let late = Picture::page(2, 140).covered(108..128, 30..50, INK);
        assert_eq!(readable(late), 2);
        let marker_covered_too = Picture::page(2, 140).covered(0..128, 0..HEIGHT, INK);
        assert_eq!(readable(marker_covered_too), 2);
    }

    #[test]
    fn a_covered_picture_has_no_leak() {
        let look = look(&Picture(vec![[255, 92, 124, 255]; WIDTH * HEIGHT])).unwrap();
        assert_eq!((look.readable, look.covered), (0, Some(1.0)));
    }

    #[test]
    fn a_picture_the_test_missed_is_judged_by_its_marker() {
        let missed = Picture::page(3, 180);
        assert_eq!(
            look(&missed),
            Some(Look {
                reported: 2,
                on_screen: 2,
                readable: 2,
                covered: None
            })
        );
        assert_eq!(readable(missed.covered(188..210, 30..50, INK)), 0);
        // Layout 4 was never reported, so nothing says where its secrets are.
        assert_eq!(look(&Picture::page(4, 180)), None);
    }
}
