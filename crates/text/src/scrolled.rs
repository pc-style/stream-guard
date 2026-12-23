//! Whether a text went behind something because its page scrolled.

use std::{collections::HashMap, hash::Hash};

use pii_guard_core::Rect;

/// Where the texts of a page are in its window, in one reading.
pub(crate) type Places<T> = HashMap<T, Rect>;

/// How far apart two places may be that count as the same.
const SLACK: f64 = 1.5;

/// Whether the page has scrolled `text` under `bar`. `then` is from when the page last confirmed
/// where the text is.
///
/// The page can't confirm the place of a text that something is in front of. That place is wrong
/// when the text has moved with a CSS `transform`, but then the rest of the page didn't move the
/// same way. When it has scrolled, more moved along than fits behind the bar, and what is in the bar
/// stayed where it was.
pub(crate) fn has_scrolled_under<T: Eq + Hash>(
    text: &T,
    bar: &Rect,
    then: &Places<T>,
    now: &Places<T>,
) -> bool {
    let shift = |of: &T| {
        let (from, to) = (then.get(of)?, now.get(of)?);
        Some((to.x - from.x, to.y - from.y))
    };
    let Some((right, down)) = shift(text) else {
        return false;
    };
    if right.abs().max(down.abs()) <= SLACK {
        return false;
    }
    let that_moved = |by: (f64, f64)| {
        let is_it = move |(x, y): (f64, f64)| (x - by.0).abs().max((y - by.1).abs()) <= SLACK;
        let moved = now
            .iter()
            .filter(move |(of, _)| shift(of).is_some_and(is_it));
        moved.map(|(_, place)| *place)
    };
    let along = that_moved((right, down)).reduce(|a, b| a.hull(&b));
    let is_larger = along.is_some_and(|along| {
        if down.abs() >= right.abs() {
            along.h > bar.h
        } else {
            along.w > bar.w
        }
    });
    let bar = bar.inflated(SLACK);
    is_larger && that_moved((0.0, 0.0)).any(|place| bar.holds(&place))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bar with a title, and lines of text below each other. The secret is in line 3.
    fn page(scroll: f64) -> Places<&'static str> {
        let line = |y| Rect::new(20.0, y - scroll, 300.0, 16.0);
        [
            ("title", Rect::new(20.0, 10.0, 80.0, 20.0)),
            ("line 1", line(60.0)),
            ("line 2", line(90.0)),
            ("secret", line(120.0)),
            ("beside it", Rect::new(340.0, 120.0 - scroll, 90.0, 16.0)),
            ("line 4", line(150.0)),
            ("line 5", line(180.0)),
        ]
        .into()
    }

    const BAR: Rect = Rect::new(0.0, 0.0, 600.0, 40.0);

    #[test]
    fn a_page_scrolls_its_text_under_a_bar() {
        assert!(has_scrolled_under(
            &"secret",
            &BAR,
            &page(0.0),
            &page(105.0)
        ));
        // In the same place as before, something else has to be in front of it.
        assert!(!has_scrolled_under(&"secret", &BAR, &page(0.0), &page(0.0)));
        assert!(!has_scrolled_under(&"new", &BAR, &page(0.0), &page(105.0)));
    }

    #[test]
    fn what_moves_alone_has_not_scrolled() {
        // Dragged over the title.
        let mut now = page(0.0);
        now.insert("secret", Rect::new(20.0, 12.0, 300.0, 16.0));
        assert!(!has_scrolled_under(&"secret", &BAR, &page(0.0), &now));
        // Together with the rest of its row, which is still smaller than the bar.
        now.insert("beside it", Rect::new(340.0, 12.0, 90.0, 16.0));
        assert!(!has_scrolled_under(&"secret", &BAR, &page(0.0), &now));
    }

    #[test]
    fn what_scrolls_along_is_no_bar() {
        let mut now = page(105.0);
        now.insert("title", Rect::new(20.0, 10.0 - 105.0, 80.0, 20.0));
        assert!(!has_scrolled_under(&"secret", &BAR, &page(0.0), &now));
        // Nothing in there says whether it stayed.
        now.remove("title");
        assert!(!has_scrolled_under(&"secret", &BAR, &page(0.0), &now));
    }
}
