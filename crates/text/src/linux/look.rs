//! Recognises something on the screen by its pixels.

use pii_guard_core::Rect;

/// How far something may be from where it was expected, in pixels in each direction. Text that
/// moves is on the screen a moment earlier or later than in the app's answers.
pub(super) const REACH: i32 = 64;

/// Less contrast than this is no text that anyone can read, and anything could look like it.
const FAINTEST: f64 = 12.0;

/// How bright each pixel of an area is, row by row.
#[derive(Clone, PartialEq)]
pub(super) struct Picture {
    pub width: usize,
    pub pixels: Vec<u8>,
}

impl Picture {
    fn rows(&self) -> std::slice::ChunksExact<'_, u8> {
        self.pixels.chunks_exact(self.width.max(1))
    }

    fn contrast(&self) -> f64 {
        let (darkest, brightest) = (self.pixels.iter().min(), self.pixels.iter().max());
        darkest
            .zip(brightest)
            .map_or(0.0, |(a, b)| f64::from(b - a))
    }

    pub fn is_clear(&self) -> bool {
        self.contrast() >= FAINTEST
    }

    /// Whether the other picture is the same, except that it can be dimmed, as pages are behind a
    /// dialog. A single different digit makes a difference.
    pub fn matches(&self, other: &Self) -> bool {
        if self == other {
            return true;
        }
        if self.width != other.width || self.pixels.len() != other.pixels.len() || !other.is_clear()
        {
            return false;
        }
        let count = self.pixels.len() as f64;
        let mean = |picture: &Self| {
            let sum: f64 = picture.pixels.iter().map(|&pixel| f64::from(pixel)).sum();
            sum / count
        };
        let (mean, other_mean) = (mean(self), mean(other));
        let pairs = || {
            let pairs = self.pixels.iter().zip(&other.pixels);
            pairs.map(|(&a, &b)| (f64::from(a) - mean, f64::from(b) - other_mean))
        };
        let slope =
            pairs().map(|(a, b)| a * b).sum::<f64>() / pairs().map(|(a, _)| a * a).sum::<f64>();
        let tolerance = 2.0 + 0.08 * other.contrast();
        slope > 0.0 && pairs().all(|(a, b)| (b - slope * a).abs() <= tolerance)
    }

    /// Whether this is what shows in `area`, with its corner `right` and `down` from that of the
    /// area.
    fn is_in(&self, area: &Self, right: usize, down: usize) -> bool {
        let there = |row: usize| {
            let start = (down + row) * area.width + right;
            area.pixels.get(start..start + self.width)
        };
        let height = self.pixels.len() / self.width.max(1);
        // The first rows are often empty, so they say little.
        there(height / 2) == self.rows().nth(height / 2)
            && self
                .rows()
                .enumerate()
                .all(|(row, pixels)| there(row) == Some(pixels))
    }
}

/// How far all of these pictures have moved together, when `areas` show the screen up to
/// [`REACH`] around where they were expected. The smallest distance, if there are several.
pub(super) fn moved(pictures: &[Picture], areas: &[Picture]) -> Option<(f64, f64)> {
    let fits = pictures.iter().zip(areas).all(|(picture, area)| {
        let around = 2 * REACH as usize;
        let height = |picture: &Picture| picture.pixels.len() / picture.width.max(1);
        area.width == picture.width + around && height(area) == height(picture) + around
    });
    if pictures.len() != areas.len() || !fits {
        return None;
    }
    let is_at = |x: i32, y: i32| {
        let (right, down) = ((x + REACH) as usize, (y + REACH) as usize);
        let mut pairs = pictures.iter().zip(areas);
        pairs.all(|(picture, area)| picture.is_in(area, right, down))
    };
    (0..=REACH).find_map(|far| {
        let sides = (-far..=far).flat_map(|along| {
            [(along, -far), (along, far), (-far, along), (far, along)].into_iter()
        });
        let mut sides = sides;
        sides
            .find(|&(x, y)| is_at(x, y))
            .map(|(x, y)| (x.into(), y.into()))
    })
}

/// The areas to look at for [`moved`].
pub(super) fn around(places: &[Rect]) -> Vec<Rect> {
    places
        .iter()
        .map(|place| place.inflated(REACH.into()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 40 by 10 pixels with a dark bar for each letter, as far from the left as its number.
    fn word(bars: [usize; 4]) -> Picture {
        let is_dark = |x: usize| bars.iter().any(|&bar| (bar..bar + 2).contains(&x));
        let row = (0..40).map(|x| if is_dark(x) { 30 } else { 240 });
        Picture {
            width: 40,
            pixels: row.cycle().take(400).collect(),
        }
    }

    fn changed(picture: &Picture, change: impl Fn(u8) -> u8) -> Picture {
        Picture {
            width: picture.width,
            pixels: picture.pixels.iter().map(|&pixel| change(pixel)).collect(),
        }
    }

    #[test]
    fn a_text_is_known_when_dimmed_but_not_when_one_letter_differs() {
        let known = word([2, 10, 20, 30]);
        assert!(known.matches(&changed(&known, |pixel| pixel / 2)));
        assert!(!known.matches(&word([2, 10, 20, 31])));
        // Hidden behind something that lets nothing through, or nearly nothing.
        assert!(!known.matches(&changed(&known, |_| 128)));
        assert!(!known.matches(&changed(&known, |pixel| 128 + pixel / 30)));
        // The page in dark mode is another picture.
        assert!(!known.matches(&changed(&known, |pixel| 255 - pixel)));
    }

    #[test]
    fn a_text_is_found_as_far_away_as_was_looked() {
        let known = word([2, 10, 20, 30]);
        let around = 2 * REACH as usize;
        let area = |right: usize, down: usize| {
            let width = 40 + around;
            let mut pixels = vec![240; width * (10 + around)];
            for (row, letters) in known.rows().enumerate() {
                let start = (down + row) * width + right;
                pixels[start..start + 40].copy_from_slice(letters);
            }
            [Picture { width, pixels }]
        };
        let text = std::slice::from_ref(&known);
        assert_eq!(moved(text, &area(64, 64)), Some((0.0, 0.0)));
        assert_eq!(moved(text, &area(0, 128)), Some((-64.0, 64.0)));
        assert_eq!(moved(text, &area(69, 61)), Some((5.0, -3.0)));
        assert_eq!(moved(&[word([2, 10, 20, 31])], &area(64, 64)), None);
    }
}
