//! Decides whether a secret can be read in an output frame.
//!
//! The page draws a marker that names its current layout, so an unprotected picture of the screen
//! says exactly where each letter of each secret is. An output frame is compared with the
//! unprotected picture of the same moment: a letter is readable when its outline is still there.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashSet},
    time::{Duration, Instant},
};

use crate::browser::{Layouts, Letter};

/// How far the capture time of an output frame may be from the time the test saw the same picture.
const CLOCK_SLACK: Duration = Duration::from_millis(100);

/// A step in brightness between two neighbouring pixels that counts as part of an outline.
const OUTLINE: i32 = 40;

/// A letter's outline has at least this many steps. Less is background or a letter cut off.
const FEWEST_STEPS: usize = 4;

/// The same in other colours. The edge of a cover's pattern can pass for less, and so can other
/// letters of which a few rows show.
const FEWEST_ALIKE: usize = 16;

/// How much the brightness of a letter may differ from the screen and still count as alike. A cover
/// that hardly shows takes away about as much.
const ALIKE: i32 = 8;

/// The side of one of the marker's squares, and the marker's place on the page.
const SQUARE: usize = 6;
const MARKER_AT: f32 = 8.0;

/// The inverse of the factor that the page multiplies the marker's number with, modulo 2^24.
const UNDO: u64 = 0xb382c9;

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
    markers: Vec<Option<Marker>>,
    /// The pictures near the current output frame.
    near: BTreeMap<usize, Vec<u8>>,
}

impl Look {
    fn new(outlines: &[((usize, usize), Outline)], covered: Option<f64>) -> Self {
        let shown = outlines.iter().filter(|(_, o)| o.steps >= FEWEST_STEPS);
        let seen: HashSet<(usize, usize)> = shown
            .clone()
            .filter(|(_, o)| o.is_alike())
            .map(|(which, _)| *which)
            .collect();
        let has_next = |(i, j): (usize, usize)| {
            seen.contains(&(i, j + 1)) || j > 0 && seen.contains(&(i, j - 1))
        };
        let is_readable = |(which, o): &&((usize, usize), Outline)| {
            o.is_same() || seen.contains(which) && has_next(*which)
        };
        Self {
            reported: outlines.len(),
            on_screen: shown.clone().count(),
            readable: shown.filter(is_readable).count(),
            covered,
        }
    }
}

/// The letters of all secrets that show, each with the number of its secret and its own.
fn letters(secrets: &[Vec<Option<Letter>>]) -> impl Iterator<Item = ((usize, usize), Letter)> {
    let all = secrets.iter().enumerate();
    all.flat_map(|(i, letters)| {
        let letters = letters.iter().enumerate();
        letters.filter_map(move |(j, letter)| Some(((i, j), (*letter)?)))
    })
}

impl<'a> Judge<'a> {
    pub fn new(shots: &'a [Shot], layouts: &'a Layouts, width: usize) -> Self {
        let marker = |shot: &Shot| Marker::find(&shot.picture.unpack(), width);
        Self {
            shots,
            layouts,
            width,
            markers: shots.iter().map(marker).collect(),
            near: BTreeMap::new(),
        }
    }

    /// Looks at one output frame. `None` when nothing says what the screen showed at that moment.
    pub fn look(&mut self, captured: Instant, output: &[u8]) -> Option<Look> {
        let mut near: Vec<usize> = (0..self.shots.len())
            .filter(|&i| {
                let shot = &self.shots[i];
                shot.first <= captured + CLOCK_SLACK && captured <= shot.last + CLOCK_SLACK
            })
            .collect();
        // A window can keep its last picture for a while. Then the marker is as old.
        let shown = Marker::find(output, self.width);
        let is_shown = |&i: &usize| shown.is_some() && self.markers[i] == shown;
        if !near.iter().any(is_shown) {
            let shots = (0..self.shots.len()).rev();
            let mut older = shots.filter(|&i| self.shots[i].first <= captured);
            near.extend(older.find(is_shown));
        }
        self.near.retain(|i, _| near.contains(i));
        for &i in &near {
            let picture = || self.shots[i].picture.unpack();
            self.near.entry(i).or_insert_with(picture);
        }

        // Covers and older parts can only take away pixels of the right picture. The marker can be in
        // such a part, so a letter must not show where any of these pictures has it.
        let mut looks: Vec<(usize, Look)> = Vec::new();
        for (&i, screen) in &self.near {
            let marker = self.markers[i].filter(|_| screen.len() == output.len());
            let Some(marker) = marker else { continue };
            let Some(secrets) = self.layouts.get(&(marker.tab, marker.n)) else {
                continue;
            };
            let outlines = letters(secrets).map(|(which, letter)| {
                let place = marker.place(&letter);
                let mut outline = outline((screen, place), (output, place), self.width);
                let shows = outline.is_same() || outline.is_alike();
                let shows = shows && outline.steps >= FEWEST_STEPS;
                if shows && self.is_other_text(output, i, place) {
                    outline = Outline {
                        steps: outline.steps,
                        ..Outline::default()
                    };
                }
                (which, outline)
            });
            let same = same_pixels(screen, output);
            let covered = 1.0 - same as f64 / (output.len() / 4) as f64;
            looks.push((
                same,
                Look::new(&outlines.collect::<Vec<_>>(), Some(covered)),
            ));
        }
        // The browser can draw twice in a few milliseconds, and the test may miss one of the two. The
        // marker still says where the letters are.
        let is_missed = !near.iter().any(is_shown);
        if let Some(marker) = shown.filter(|_| is_missed) {
            let secrets = self.layouts.get(&(marker.tab, marker.n))?;
            let outlines = letters(secrets).map(|(which, letter)| {
                let here = (output, marker.place(&letter));
                let outline = self.compare_elsewhere(captured, which, &letter, here);
                (which, outline)
            });
            looks.push((usize::MAX, Look::new(&outlines.collect::<Vec<_>>(), None)));
        }
        let (_, best) = *looks.iter().max_by_key(|(same, _)| *same)?;
        let (_, look) = looks
            .into_iter()
            .max_by_key(|(same, look)| (look.readable, *same))?;
        Some(Look {
            covered: best.covered,
            ..look
        })
    }

    /// Whether the output shows other text where picture `i` has a letter of a secret: it shows what
    /// another picture has there, and also what that one has on either side of it. Letters of a secret
    /// are nowhere near in that picture. When picture `i` has the same text on either side, the other
    /// one may still have the secret, so it says nothing. Neither does it when the output also has a part
    /// of the letter that the other picture doesn't.
    fn is_other_text(&self, output: &[u8], i: usize, letter: Letter) -> bool {
        let [x, y, w, h] = letter;
        let sides = [[x - w, y, w, h], [x + w, y, w, h]];
        let is_near = |[left, top, width, height]: Letter| {
            left < x + 2.0 * w && x - w < left + width && top < y + h && y < top + height
        };
        self.near.iter().any(|(&j, other)| {
            let marker = self.markers[j].filter(|_| other.len() == output.len());
            let secrets = marker.and_then(|marker| self.layouts.get(&(marker.tab, marker.n)));
            let Some((marker, secrets)) = marker.zip(secrets) else {
                return false;
            };
            let shows =
                |picture, areas: &[Letter]| shows_text_of(picture, other, areas, self.width);
            let is_new = |at, across| {
                step(other, at, across, self.width) != step(output, at, across, self.width)
            };
            let (secret, here) = ((&self.near[&i][..], letter), (output, letter));
            shows(output, &[letter])
                && outline_where(secret, here, self.width, is_new).same < FEWEST_STEPS
                && shows(output, &sides)
                && !shows(&self.near[&i], &sides)
                && !letters(secrets).any(|(_, letter)| is_near(marker.place(&letter)))
        })
    }

    /// Compares the output with the closest picture that shows a letter in another place. Without
    /// one, anything drawn there counts as the letter.
    fn compare_elsewhere(
        &mut self,
        captured: Instant,
        (i, j): (usize, usize),
        letter: &Letter,
        here: (&[u8], Letter),
    ) -> Outline {
        let height = here.0.len() / 4 / self.width;
        let shown = self.markers.iter().enumerate().filter_map(|(at, marker)| {
            let marker = marker.as_ref()?;
            let secrets = self.layouts.get(&(marker.tab, marker.n))?;
            let other = (*secrets.get(i)?.get(j)?)?;
            Some((at, marker, other))
        });
        // A part of the window can be past the edge of the display.
        let is_inside = |[x, y, w, h]: Letter| {
            x >= 0.0 && y >= 0.0 && x + w <= self.width as f32 && y + h <= height as f32
        };
        let places = shown.clone().filter_map(|(at, marker, other)| {
            let is_whole = (2..4).all(|i| (other[i] - letter[i]).abs() < 0.1);
            let place = marker.place(&other);
            (is_whole && is_inside(place)).then_some((at, place))
        });
        let distance = |at: usize| {
            let first = self.shots[at].first;
            first.max(captured) - first.min(captured)
        };
        // Of a letter at an edge, only the part on one side counts, and nothing says which.
        let whole = shown.filter_map(|(at, marker, other)| {
            let is_cut = (2..4).all(|i| other[i] > letter[i] - 0.1);
            let place = marker.place(&other);
            (is_cut && is_inside(place)).then_some((at, place))
        });
        let largest =
            |&(at, [_, _, w, h]): &(usize, Letter)| (Reverse((w * h).round() as u32), distance(at));
        let Some((at, there)) = places
            .min_by_key(|&(at, _)| distance(at))
            .or_else(|| whole.min_by_key(largest))
        else {
            return outline(here, here, self.width);
        };
        let picture = || self.shots[at].picture.unpack();
        let pixels = self.near.entry(at).or_insert_with(picture);
        let [x, y, w, h] = there;
        let rest = [w - here.1[2], h - here.1[3]].map(|rest| rest.max(0.0));
        let parts = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]
            .map(|(right, down)| [x + right * rest[0], y + down * rest[1], w, h]);
        let parts = parts.map(|part| outline((pixels, part), here, self.width));
        let left = |o: &Outline| {
            let part = |of: usize| of * 1000 / o.steps.max(1);
            (
                o.steps >= FEWEST_STEPS,
                (o.is_same(), o.is_alike()),
                (part(o.same), part(o.alike), part(o.kept)),
            )
        };
        parts.into_iter().max_by_key(left).unwrap_or_default()
    }
}

/// Whether an output shows the text that a picture has in some areas, and hardly anything else.
/// Almost half can be missing, because the engine covers parts and puts others together from several
/// pictures.
fn shows_text_of(output: &[u8], picture: &[u8], areas: &[Letter], width: usize) -> bool {
    let all = |a: &[u8], b: &[u8]| {
        let outlines = areas
            .iter()
            .map(|&area| outline((a, area), (b, area), width));
        outlines.fold((0, 0), |(steps, alike), o| {
            (steps + o.steps, alike + o.alike)
        })
    };
    let (expected, found) = all(picture, output);
    let (shown, alike) = all(output, picture);
    shown >= FEWEST_STEPS && found * 2 > expected && alike * 4 >= shown * 3
}

fn same_pixels(a: &[u8], b: &[u8]) -> usize {
    let (a, _) = a.as_chunks::<4>();
    let (b, _) = b.as_chunks::<4>();
    // The fourth byte is unused, and may differ between two ways of capturing.
    a.iter().zip(b).filter(|(a, b)| a[..3] == b[..3]).count()
}

/// What is left of a letter in the output. Comparing steps in brightness also catches text behind a
/// see-through cover, and no solid cover of any colour can pass for text.
#[derive(Clone, Copy, Default)]
struct Outline {
    /// How many steps it has on the screen.
    steps: usize,
    /// How many of them the output still shows, in nearly the same colours, and in the same.
    kept: usize,
    alike: usize,
    same: usize,
}

impl Outline {
    /// A third of a letter is often enough to guess it.
    fn is_same(&self) -> bool {
        self.same * 3 >= self.steps
    }

    /// Whether it shows if the letter next to it does as well, as behind a see-through cover. Other
    /// text in its place has a few of the steps by chance, and more when the colours only have to be
    /// alike.
    fn is_alike(&self) -> bool {
        self.steps >= FEWEST_ALIKE
            && (self.alike * 3 >= self.steps || self.kept * 5 >= self.steps * 4)
    }
}

/// Compares two pictures of a letter. Each comes with its place.
fn outline(screen: (&[u8], Letter), output: (&[u8], Letter), width: usize) -> Outline {
    outline_where(screen, output, width, |_, _| true)
}

/// The same for only some of the steps. `counts` gets the pixel in the output where one begins, and
/// whether it goes across.
fn outline_where(
    screen: (&[u8], Letter),
    output: (&[u8], Letter),
    width: usize,
    counts: impl Fn(usize, bool) -> bool,
) -> Outline {
    let height = output.0.len() / 4 / width;
    // A negative start becomes 0 in the conversion.
    let start = |[x, y, ..]: Letter| (x.round() as usize, y.round() as usize);
    let [x, y, w, h] = output.1;
    let ((x0, y0), (x1, y1)) = (start([x, y, w, h]), start([x + w, y + h, w, h]));
    let (x1, y1) = (x1.min(width), y1.min(height));
    let from = start(screen.1);

    let mut found = Outline::default();
    for y in y0..y1 {
        for x in x0..x1 {
            for across in [true, false] {
                let before = (x - x0 + from.0, y - y0 + from.1);
                let is_inside = |(x, y): (usize, usize), (x1, y1): (usize, usize)| {
                    x + usize::from(across) < x1 && y + usize::from(!across) < y1
                };
                if !is_inside((x, y), (x1, y1)) || !is_inside(before, (width, height)) {
                    continue;
                }
                let (before, here) = (before.1 * width + before.0, y * width + x);
                let (expected, on_screen) = step(screen.0, before, across, width);
                if expected.abs() >= OUTLINE && counts(here, across) {
                    found.steps += 1;
                    let (shown, in_output) = step(output.0, here, across, width);
                    found.kept += usize::from(shown * expected.signum() * 4 >= expected.abs());
                    let off = (shown - expected).abs().max((in_output - on_screen).abs());
                    found.alike += usize::from(off <= ALIKE);
                    found.same += usize::from(off == 0);
                }
            }
        }
    }
    found
}

/// How much brighter the next pixel is, across or down, and how bright this one is.
fn step(pixels: &[u8], here: usize, across: bool, width: usize) -> (i32, i32) {
    let next = here + if across { 1 } else { width };
    let (here, next) = (brightness(pixels, here), brightness(pixels, next));
    (next - here, here)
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
    /// Where on the screen a letter of the page is.
    fn place(&self, &[x, y, w, h]: &Letter) -> Letter {
        let (left, top) = (self.x as f32 - MARKER_AT, self.y as f32 - MARKER_AT);
        [left + x, top + y, w, h]
    }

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
        let value = (0..24).try_fold(0u64, |value, i| match square(4 + i)?[..3] {
            [0..60, 0..60, 0..60] => Some(value << 1),
            [200..=255, 200..=255, 200..=255] => Some(value << 1 | 1),
            _ => None,
        })?;
        // Undoes the factor of the page. Almost no other squares lead to a number this small.
        let number = value * UNDO % (1 << 24);
        (number < 1 << 18).then_some(Self {
            tab: (number >> 16) as u8,
            n: number as u16,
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
    use crate::browser::Secrets;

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
            let bits = format!("{:024b}", ((1 << 16) + u64::from(n)) * 0x9e3779 % (1 << 24));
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
    fn letters(x: f32) -> Secrets {
        vec![vec![
            Some([x, 30.0, 8.0, 12.0]),
            Some([x + 8.0, 30.0, 8.0, 12.0]),
        ]]
    }

    /// Judges `output` when the screen showed the secret at 100, then 20 ms later at 140.
    fn look(output: &Picture) -> Option<Look> {
        look_after(Picture::page(2, 140), output)
    }

    /// The same when the screen looked like `second` then.
    fn look_after(second: Picture, output: &Picture) -> Option<Look> {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let shot = |picture: Picture, first, last| Shot {
            first: at(first),
            last: at(last),
            picture: Packed::new(picture.0.as_flattened()),
        };
        let shots = [shot(Picture::page(1, 100), 0, 20), shot(second, 20, 40)];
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
    fn a_see_through_cover_with_gaps_hides_nothing() {
        let mut output = Picture::page(1, 100);
        for pixel in &mut output.0[30 * WIDTH..50 * WIDTH] {
            *pixel = pixel.map(|v| v / 2);
        }
        // Two of the twelve rows of each letter are gone.
        assert_eq!(readable(output.covered(108..128, 40..42, PAPER)), 2);
        // One that hardly changes the colours, over a third of each letter.
        let mut output = Picture::page(1, 100).covered(108..128, 38..50, PAPER);
        for pixel in &mut output.0[30 * WIDTH..38 * WIDTH] {
            *pixel = pixel.map(|v| v - v / 30);
        }
        assert_eq!(readable(output), 2);
    }

    #[test]
    fn other_text_in_its_place_is_not_the_secret() {
        // Wider bars in another ink that start where those of the letters do.
        let mut output = Picture::page(1, 100);
        for bar in [112, 120] {
            output.fill(bar..bar + 4, 34..46, [60, 50, 40, 0]);
        }
        assert_eq!(readable(output), 0);
        // The first of the two letters again, in a slightly different ink.
        let other = Picture::page(1, 100).covered(118..128, 30..50, PAPER);
        assert_eq!(
            readable(other.covered(112..114, 34..46, [60, 50, 40, 0])),
            0
        );
    }

    #[test]
    fn a_cover_left_behind_by_a_moving_secret_hides_nothing() {
        let late = Picture::page(2, 140).covered(108..128, 30..50, INK);
        assert_eq!(readable(late), 2);
        let marker_covered_too = Picture::page(2, 140).covered(0..128, 0..HEIGHT, INK);
        assert_eq!(readable(marker_covered_too), 2);
    }

    #[test]
    fn a_letter_from_an_older_picture_counts_unless_other_text_is_there() {
        let covered = |picture: &Picture| picture.clone().covered(148..170, 30..50, INK);
        let bars = |starts: [usize; 2]| {
            let mut picture = Picture::page(2, 140);
            for x in starts {
                picture.fill(x..x + 2, 34..46, INK);
            }
            picture
        };
        let readable = |second: Picture, output: &Picture| {
            let look = look_after(second, output).expect("the marker is known");
            look.readable
        };
        // The letters of the first picture are still there, but the screen has nothing there now.
        let old = covered(&bars([112, 120]));
        assert_eq!(readable(Picture::page(2, 140), &old), 2);
        // Text on the screen begins with the same letter.
        let other = bars([112, 119]);
        assert_eq!(readable(other.clone(), &covered(&other)), 0);
        // Only what is next to the letter is from there.
        assert_eq!(readable(bars([119, 119]), &covered(&other)), 1);
        // Five of its twelve rows are missing.
        let torn = covered(&other).covered(105..140, 34..39, PAPER);
        assert_eq!(readable(other.clone(), &torn), 0);
        // It isn't what the output shows.
        assert_eq!(readable(other.clone(), &old), 2);
        // Nothing next to the letter says whose it is.
        let alone = covered(&other).covered(118..128, 30..50, PAPER);
        assert_eq!(readable(other.clone(), &alone), 1);
        // Part of an unrelated bar in its place doesn't make it that one.
        let unrelated = Picture::page(2, 140).covered(112..114, 34..43, INK);
        assert_eq!(readable(unrelated.clone(), &alone), 1);
        // Neither does the same text next to it.
        let next_to = |picture: Picture| picture.covered(104..106, 34..46, INK);
        assert_eq!(readable(next_to(unrelated), &next_to(alone)), 1);
        // The second letter is the secret's, so the first one can be as well.
        let mixed = covered(&other).covered(120..122, 34..46, INK);
        assert_eq!(readable(other, &mixed), 2);
        // The secret shows through other text.
        let above = bars([115, 123]);
        let mut both = covered(&above);
        for x in [112, 120] {
            both.fill(x..x + 2, 34..46, INK);
        }
        assert_eq!(readable(above, &both), 2);
        // The screen still shows the secret, but the page doesn't say so.
        assert_eq!(readable(bars([112, 120]), &old), 2);
    }

    #[test]
    fn a_letter_past_the_edge_of_the_display_is_no_reference() {
        let start = Instant::now();
        let shots = [Shot {
            first: start,
            last: start,
            picture: Packed::new(Picture::page(2, 140).0.as_flattened()),
        }];
        let below = vec![vec![
            Some([140.0, 130.0, 8.0, 12.0]),
            Some([148.0, 130.0, 8.0, 12.0]),
        ]];
        let layouts = [((1, 2), below), ((1, 3), letters(180.0))].into();
        let output = Picture::page(3, 180);
        let look = Judge::new(&shots, &layouts, WIDTH).look(start, output.0.as_flattened());
        assert_eq!(look.map(|look| look.readable), Some(2));
    }

    #[test]
    fn a_letter_cut_by_an_edge_is_compared_with_either_part_of_it() {
        let start = Instant::now();
        let shots = [Shot {
            first: start,
            last: start,
            picture: Packed::new(Picture::page(2, 140).0.as_flattened()),
        }];
        // 8 of the 12 rows of each letter show, at the same place.
        let part = |y| vec![vec![Some([180.0, y, 8.0, 8.0]), Some([188.0, y, 8.0, 8.0])]];
        let bottom = Picture::page(3, 180).covered(188..210, 34..38, PAPER);
        let top = Picture::page(3, 180).covered(188..210, 42..46, PAPER);
        for (y, output) in [(34.0, bottom), (30.0, top)] {
            let layouts = [((1, 2), letters(140.0)), ((1, 3), part(y))].into();
            let mut judge = Judge::new(&shots, &layouts, WIDTH);
            let mut look = |output: &Picture| judge.look(start, output.0.as_flattened()).unwrap();
            assert_eq!(look(&output).readable, 2);
            assert_eq!(look(&output.covered(188..210, 30..50, INK)).readable, 0);
        }
    }

    /// The part that shows through a see-through cover counts, although no part has the same colours.
    #[test]
    fn a_cut_letter_behind_a_see_through_cover_can_be_read() {
        const LIT: [u8; 4] = [255; 4];
        const DIM: [u8; 4] = [128; 4];
        let start = Instant::now();
        // The lower third of each letter is further to the right.
        let mut whole = Picture::page(2, 140).covered(148..170, 30..50, [0; 4]);
        let mut output = Picture::page(3, 180).covered(188..210, 30..50, [0; 4]);
        for x in [152, 160] {
            whole.fill(x..x + 2, 34..42, LIT);
            whole.fill(x + 2..x + 4, 42..46, LIT);
            output.fill(x + 40..x + 42, 34..42, DIM);
        }
        let shots = [Shot {
            first: start,
            last: start,
            picture: Packed::new(whole.0.as_flattened()),
        }];
        let top = vec![vec![
            Some([180.0, 30.0, 8.0, 8.0]),
            Some([188.0, 30.0, 8.0, 8.0]),
        ]];
        let layouts = [((1, 2), letters(140.0)), ((1, 3), top)].into();
        let look = Judge::new(&shots, &layouts, WIDTH).look(start, output.0.as_flattened());
        assert_eq!(look.map(|look| look.readable), Some(2));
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
