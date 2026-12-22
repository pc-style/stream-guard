//! The parts of reading text that need no system calls.

use std::{
    ops::Range,
    time::{Duration, Instant},
};

use pii_guard_core::Rect;

/// More lines than a secret has. A layout that needs more is one we don't understand.
const MOST_LINES: usize = 16;

/// How long the amount of text must stay the same before it counts as complete. Safari's first
/// answer about a page held 1 piece of text, and the next one 22.
const SETTLE: Duration = Duration::from_millis(150);

/// Text that is still growing after this long is a page that keeps loading more.
pub(super) const WARM_UP: Duration = Duration::from_secs(3);

/// Where the characters in `range` start, and where the last one ends, counted in UTF-16 units
/// as macOS does. `None` when `range` isn't a part of `text` or is empty.
pub(super) fn utf16_stops(text: &str, range: Range<usize>) -> Option<Vec<usize>> {
    let part = text.get(range.clone())?;
    let mut at = text.get(..range.start)?.encode_utf16().count();
    let mut stops = vec![at];
    for character in part.chars() {
        at += character.len_utf16();
        stops.push(at);
    }
    (stops.len() > 1).then_some(stops)
}

/// The part of `text` between two places counted in UTF-16 units, and where it really starts.
pub(super) fn utf16_part(text: &str, from: usize, to: usize) -> (usize, &str) {
    let mut at = 0;
    let mut start = None;
    let mut end = text.len();
    for (byte, character) in text.char_indices() {
        if at >= to {
            end = byte;
            break;
        }
        if start.is_none() && at + character.len_utf16() > from {
            start = Some((at, byte));
        }
        at += character.len_utf16();
    }
    let (offset, start) = start.unwrap_or((at, end));
    (offset, &text[start..end])
}

/// Where a piece of text sits, one rectangle per line. `stops` comes from [`utf16_stops`], and
/// `bounds` asks the app for the rectangle around a range.
///
/// Apps answer with one rectangle around all lines, and a few with only the first line. So the
/// end of each line is looked up character by character, and a line always includes both ends.
pub(super) fn lines(
    stops: &[usize],
    mut bounds: impl FnMut(Range<usize>) -> Option<Rect>,
) -> Option<Vec<Rect>> {
    let last = stops.len().checked_sub(2)?;
    let mut place =
        |from: usize, to: usize| bounds(stops[from]..stops[to + 1]).filter(Rect::is_usable);
    let end = place(last, last)?;
    let mut lines = Vec::new();
    let mut first = 0;
    while lines.len() < MOST_LINES {
        let start = place(first, first)?;
        let (mut on, mut off) = if share_line(&start, &end) {
            (last, last + 1)
        } else {
            (first, last)
        };
        while off - on > 1 {
            let middle = on + (off - on) / 2;
            // A character without a place, such as a space where a line wraps, goes to the line
            // before it.
            if place(middle, middle).is_none_or(|rect| share_line(&start, &rect)) {
                on = middle;
            } else {
                off = middle;
            }
        }
        let line = place(first, on)?.hull(&start);
        lines.push(match on {
            _ if on == last => line.hull(&end),
            _ => place(on, on).map_or(line, |rect| line.hull(&rect)),
        });
        if on == last {
            return Some(lines);
        }
        first = on + 1;
    }
    None
}

fn share_line(a: &Rect, b: &Rect) -> bool {
    a.bottom().min(b.bottom()) - a.y.max(b.y) >= a.h.min(b.h) / 2.0
}

/// What a piece of text is to the element it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    /// Text the element draws itself.
    Own,
    /// The text of an element that has others inside it, such as a rich text editor.
    Contents,
    /// A title or description. Apps often build it from the text inside the element.
    Name,
}

/// Which pieces only repeat what the pieces inside them say. Covering such a piece would hide a
/// whole link or editor, although the exact place is known. Pieces come in reading order, so the
/// ones inside an element follow it.
pub(super) fn repeats(pieces: &[(Origin, &str, Rect)]) -> Vec<bool> {
    let squeezed: Vec<String> = pieces
        .iter()
        .map(|(_, text, _)| text.split_whitespace().collect())
        .collect();
    let repeat = |i: usize| {
        let (origin, _, frame) = &pieces[i];
        if *origin == Origin::Own {
            return false;
        }
        let around = frame.inflated(2.0);
        let inside = (i + 1..pieces.len())
            .take_while(|&j| contains(&around, &pieces[j].2))
            .filter(|&j| pieces[j].0 == Origin::Own);
        let mut joined = String::new();
        let mut all_known = true;
        for j in inside {
            joined.push_str(&squeezed[j]);
            all_known &= squeezed[i].contains(&squeezed[j]);
        }
        // An editor also reports what is scrolled out of view, so its text can be longer than
        // what the pieces inside it show.
        let scrolled = *origin == Origin::Contents && !joined.is_empty() && all_known;
        scrolled || joined.contains(&squeezed[i])
    };
    (0..pieces.len()).map(repeat).collect()
}

/// How far to the right something moved along its line, if it did by more than rounding. A text in
/// another line than before has been wrapped or scrolled.
pub(super) fn sideways(before: (f64, f64), now: (f64, f64)) -> f64 {
    let (right, down) = (now.0 - before.0, now.1 - before.1);
    if right.abs() > 1.5 && down.abs() <= 1.5 {
        right
    } else {
        0.0
    }
}

/// Where a text that moved `shift` to the right since the last reading shows between that one and
/// the next. A caller only expects such movement of what scrolls up and down.
pub(super) fn along(place: &Rect, shift: f64, window: &Rect) -> Rect {
    // It can get faster, or have started a moment ago.
    let (back, ahead) = (-shift, 3.0 * shift);
    let left = (place.x + back.min(ahead).min(0.0)).max(window.x);
    let right = (place.right() + back.max(ahead).max(0.0)).min(window.right());
    Rect {
        x: left,
        w: (right - left).max(place.w),
        ..*place
    }
}

/// Whether `inner` lies in `outer`.
pub(super) fn contains(outer: &Rect, inner: &Rect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.right() >= inner.right()
        && outer.bottom() >= inner.bottom()
}

/// Whether a window at `front` hides everything at `behind`. The corners don't count, because
/// windows have round ones.
pub(super) fn hides(front: &Rect, behind: &Rect) -> bool {
    /// The largest corners that macOS draws, and a little more.
    const CORNER: f64 = 30.0;
    let wide = Rect::new(front.x, front.y + CORNER, front.w, front.h - 2.0 * CORNER);
    let tall = Rect::new(front.x + CORNER, front.y, front.w - 2.0 * CORNER, front.h);
    behind.is_usable()
        && [wide, tall]
            .iter()
            .any(|r| r.is_usable() && contains(r, behind))
}

/// Decides when the text of a new window or page is complete.
#[derive(Debug)]
pub(super) struct Settling {
    pub(super) since: Instant,
    /// The amount of text, and when it was first seen.
    last: Option<(usize, Instant)>,
    done: bool,
}

impl Settling {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            since: now,
            last: None,
            done: false,
        }
    }

    /// Takes the number of pieces of text found at `now`, and says whether that is all of it.
    pub(super) fn is_done(&mut self, count: usize, now: Instant) -> bool {
        if self.done || count == 0 {
            return self.done;
        }
        match self.last {
            Some((before, at)) if count <= before + before / 10 => {
                self.done = now.saturating_duration_since(at) >= SETTLE;
            }
            _ => self.last = Some((count, now)),
        }
        self.done |= now.saturating_duration_since(self.since) >= WARM_UP;
        self.done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lays out text in lines of `width` characters, each 10 wide and 20 high, and answers as
    /// browsers do: with one rectangle around everything.
    fn grid(width: usize) -> impl Fn(Range<usize>) -> Option<Rect> {
        move |range| {
            range
                .map(|i| {
                    Rect::new(
                        (i % width) as f64 * 10.0,
                        (i / width) as f64 * 20.0,
                        10.0,
                        20.0,
                    )
                })
                .reduce(|a, b| a.hull(&b))
        }
    }

    #[test]
    fn counts_in_utf16_units() {
        // "é" is 2 bytes and 1 unit, "🔑" is 4 bytes and 2 units.
        let text = "é🔑ab";
        assert_eq!(utf16_stops(text, 6..8), Some(vec![3, 4, 5]));
        assert_eq!(utf16_stops(text, 2..7), Some(vec![1, 3, 4]));
        assert_eq!(utf16_stops(text, 3..7), None);
        assert_eq!(utf16_stops(text, 6..6), None);
        assert_eq!(utf16_stops(text, 6..9), None);
    }

    #[test]
    fn cuts_text_at_utf16_units() {
        // "é" is 1 unit and "🔑" is 2.
        let text = "é🔑ab";
        assert_eq!(utf16_part(text, 3, 4), (3, "a"));
        assert_eq!(utf16_part(text, 0, 100), (0, text));
        // Half a character counts as all of it.
        assert_eq!(utf16_part(text, 2, 4), (1, "🔑a"));
        assert_eq!(utf16_part(text, 0, 2), (0, "é🔑"));
        assert_eq!(utf16_part(text, 9, 12), (5, ""));
    }

    #[test]
    fn one_rectangle_per_line() {
        let stops: Vec<usize> = (4..=13).collect();
        assert_eq!(
            lines(&stops, grid(20)),
            Some(vec![Rect::new(40.0, 0.0, 90.0, 20.0)])
        );
        // Characters 4 to 12 in lines of 5: "4", "56789" and "10 11 12".
        assert_eq!(
            lines(&stops, grid(5)),
            Some(vec![
                Rect::new(40.0, 0.0, 10.0, 20.0),
                Rect::new(0.0, 20.0, 50.0, 20.0),
                Rect::new(0.0, 40.0, 30.0, 20.0),
            ])
        );
    }

    #[test]
    fn an_app_that_forgets_the_other_lines_is_not_believed() {
        let whole = grid(5);
        let first_line_only = |range: Range<usize>| {
            let line_end = (range.start / 5 + 1) * 5;
            whole(range.start..range.end.min(line_end))
        };
        let stops: Vec<usize> = (3..=8).collect();
        assert_eq!(
            lines(&stops, first_line_only),
            Some(vec![
                Rect::new(30.0, 0.0, 20.0, 20.0),
                Rect::new(0.0, 20.0, 30.0, 20.0),
            ])
        );
    }

    #[test]
    fn a_space_where_the_line_wraps_has_no_place() {
        let whole = grid(5);
        let with_gap = |range: Range<usize>| if range == (4..5) { None } else { whole(range) };
        let stops: Vec<usize> = (2..=8).collect();
        let lines = lines(&stops, with_gap).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1], Rect::new(0.0, 20.0, 30.0, 20.0));
    }

    #[test]
    fn unknown_places_are_reported() {
        let stops: Vec<usize> = (0..=4).collect();
        assert_eq!(lines(&stops, |_| None), None);
        assert_eq!(lines(&stops, |_| Some(Rect::default())), None);
        // Vertical text puts every character on its own line.
        let stops: Vec<usize> = (0..=40).collect();
        assert_eq!(lines(&stops, grid(1)), None);
    }

    #[test]
    fn names_that_repeat_the_text_inside_are_dropped() {
        let link = Rect::new(0.0, 0.0, 200.0, 20.0);
        let left = Rect::new(0.0, 0.0, 90.0, 20.0);
        let right = Rect::new(100.0, 0.0, 100.0, 20.0);
        let pieces = [
            (Origin::Name, "Mail ana@example.com", link),
            (Origin::Own, "Mail", left),
            (Origin::Own, "ana@example.com", right),
        ];
        assert_eq!(repeats(&pieces), [true, false, false]);
        // The same text next to the link doesn't show what the link says.
        let below = Rect::new(0.0, 40.0, 200.0, 20.0);
        let pieces = [
            (Origin::Name, "ana@example.com", link),
            (Origin::Own, "ana@example.com", below),
        ];
        assert_eq!(repeats(&pieces), [false, false]);
        // An address that only the name holds stays.
        let pieces = [
            (Origin::Name, "Ana, ana@example.com", link),
            (Origin::Own, "Ana", left),
        ];
        assert_eq!(repeats(&pieces), [false, false]);
    }

    #[test]
    fn only_editors_may_know_more_than_they_show() {
        let editor = Rect::new(0.0, 0.0, 200.0, 100.0);
        let line = Rect::new(0.0, 0.0, 200.0, 20.0);
        let shown = (Origin::Own, "second line", line);
        let text = "first line\nsecond line\nthird line";
        assert_eq!(
            repeats(&[(Origin::Contents, text, editor), shown]),
            [true, false]
        );
        assert_eq!(
            repeats(&[(Origin::Name, text, editor), shown]),
            [false, false]
        );
        let unit = (Origin::Own, "EUR", line);
        assert_eq!(
            repeats(&[(Origin::Contents, "4242", editor), unit]),
            [false, false]
        );
        assert_eq!(repeats(&[(Origin::Contents, "4242", editor)]), [false]);
    }

    #[test]
    fn a_text_that_slides_is_covered_all_the_way() {
        let window = Rect::new(0.0, 0.0, 1000.0, 600.0);
        let place = Rect::new(700.0, 50.0, 200.0, 20.0);
        // It came in from the right, and goes on to the left.
        let shift = sideways((1000.0, 50.0), (700.0, 50.0));
        assert_eq!(
            along(&place, shift, &window),
            Rect::new(0.0, 50.0, 1000.0, 20.0)
        );
        assert_eq!(
            along(&place, 50.0, &window),
            Rect::new(650.0, 50.0, 350.0, 20.0)
        );
        // Scrolling, another line and rounding don't count.
        assert_eq!(sideways((700.0, 90.0), (700.0, 50.0)), 0.0);
        assert_eq!(sideways((20.0, 30.0), (700.0, 50.0)), 0.0);
        assert_eq!(sideways((701.0, 50.0), (700.0, 50.0)), 0.0);
        assert_eq!(along(&place, 0.0, &window), place);
    }

    #[test]
    fn round_corners_hide_nothing() {
        let front = Rect::new(0.0, 0.0, 800.0, 600.0);
        assert!(hides(&front, &Rect::new(5.0, 100.0, 200.0, 20.0)));
        assert!(!hides(&front, &Rect::new(5.0, 5.0, 200.0, 20.0)));
        assert!(!hides(&front, &Rect::new(700.0, 100.0, 200.0, 20.0)));
        assert!(!hides(&front, &Rect::default()));
    }

    #[test]
    fn text_settles_when_it_stops_growing() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut page = Settling::new(start);
        assert!(!page.is_done(1, at(0)));
        assert!(!page.is_done(22, at(160)));
        assert!(!page.is_done(22, at(309)));
        assert!(page.is_done(22, at(310)));
        assert!(page.is_done(90, at(320)));

        // Nothing at all never counts as complete, but endless growth does.
        let mut empty = Settling::new(start);
        assert!(!empty.is_done(0, at(5000)));
        let mut endless = Settling::new(start);
        assert!(!endless.is_done(100, at(2000)));
        assert!(!endless.is_done(200, at(2999)));
        assert!(endless.is_done(400, at(3000)));
    }
}
