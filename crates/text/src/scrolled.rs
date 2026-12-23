//! Whether a text went behind something because its page scrolled.

use std::{collections::HashMap, hash::Hash};

use pii_guard_core::Rect;

/// Where the texts of a page are in its window, in one reading.
pub(crate) type Places<T> = HashMap<T, Rect>;

/// How far apart two places may be that count as the same.
const SLACK: f64 = 1.5;

/// How many of the texts [`next_to`] another one to ask about. Some can be in a button, for which
/// the page doesn't name them.
pub(crate) const NEXT: usize = 3;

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
    if !can_have_scrolled_under(text, bar, then, now) {
        return false;
    }
    let Some((right, down)) = shift(text, then, now) else {
        return false;
    };
    let along = that_moved((right, down), then, now).map(|(_, place)| *place);
    along.reduce(|a, b| a.hull(&b)).is_some_and(|along| {
        if down.abs() >= right.abs() {
            along.h > bar.h
        } else {
            along.w > bar.w
        }
    })
}

/// The texts that scrolled along with `text` and show next to `bar` in `page`, the closest first,
/// each with the place of its first letter. When the
/// page has all of them let the mouse through, as while one of them is dragged, it can move `text`
/// out of there and nothing it says would show that.
pub(crate) fn next_to<'a, T: Eq + Hash>(
    text: &T,
    bar: &Rect,
    page: &Rect,
    then: &Places<T>,
    now: &'a Places<T>,
) -> Vec<(&'a T, Rect)> {
    let Some((by, own)) = shift(text, then, now).zip(now.get(text)) else {
        return Vec::new();
    };
    let shown = that_moved(by, then, now)
        .filter(|(_, place)| page.holds(place) && place.intersection(bar).is_none());
    let mut shown: Vec<(&T, Rect)> = shown.map(|(of, place)| (of, *place)).collect();
    let far = |place: &Rect| (place.x - own.x).abs() + (place.y - own.y).abs();
    shown.sort_by(|(_, a), (_, b)| far(a).total_cmp(&far(b)));
    /// Letters are hardly smaller, and rows hardly lower.
    const LETTER: (f64, f64) = (6.0, 20.0);
    let first_letter = |place: Rect| Rect {
        w: place.w.min(LETTER.0),
        h: place.h.min(LETTER.1),
        ..place
    };
    let shown = shown.into_iter();
    shown.map(|(of, place)| (of, first_letter(place))).collect()
}

/// Where all of a text of this size can be when the page shows it at a point. The page may have moved
/// it by less than its size, and then it still shows there.
pub(crate) fn around((x, y): (f64, f64), size: &Rect) -> Rect {
    Rect::new(x - size.w, y - size.h, 2.0 * size.w, 2.0 * size.h)
}

fn shift<T: Eq + Hash>(of: &T, then: &Places<T>, now: &Places<T>) -> Option<(f64, f64)> {
    let (from, to) = (then.get(of)?, now.get(of)?);
    Some((to.x - from.x, to.y - from.y))
}

/// All texts that moved this far, and where they are now.
fn that_moved<'a, T: Eq + Hash>(
    by: (f64, f64),
    then: &Places<T>,
    now: &'a Places<T>,
) -> impl Iterator<Item = (&'a T, &'a Rect)> {
    let is_it = move |(x, y): (f64, f64)| (x - by.0).abs().max((y - by.1).abs()) <= SLACK;
    now.iter()
        .filter(move |(of, _)| shift(*of, then, now).is_some_and(is_it))
}

/// Whether `text` has another place than `then`, and something in `bar` stayed where it was. If not,
/// the page doesn't show the text although nothing scrolled in front of it. So the page has moved
/// it, or it lets the mouse through now.
pub(crate) fn can_have_scrolled_under<T: Eq + Hash>(
    text: &T,
    bar: &Rect,
    then: &Places<T>,
    now: &Places<T>,
) -> bool {
    let has_stayed = |of: &T| {
        let (right, down) = shift(of, then, now)?;
        Some(right.abs().max(down.abs()) <= SLACK)
    };
    let bar = bar.inflated(SLACK);
    let mut in_bar = now.iter().filter(|(_, place)| bar.holds(place));
    has_stayed(text) == Some(false) && in_bar.any(|(of, _)| has_stayed(of) == Some(true))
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
    const VIEW: Rect = Rect::new(0.0, 0.0, 600.0, 400.0);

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

    /// The page shows something else in the place of a text. That is nothing new behind a bar.
    #[test]
    fn a_text_that_left_its_place_did_not_scroll() {
        let can = |bar, now| can_have_scrolled_under(&"secret", &bar, &page(0.0), &now);
        assert!(can(BAR, page(105.0)));
        assert!(!can(BAR, page(0.0)));
        // Behind another line, that scrolled along.
        assert!(!can(Rect::new(20.0, 45.0, 300.0, 16.0), page(105.0)));
        // Even if too little moved along to be sure.
        let mut alone = page(0.0);
        alone.insert("secret", Rect::new(20.0, 12.0, 300.0, 16.0));
        assert!(can(BAR, alone));
    }

    #[test]
    fn what_scrolled_along_and_shows_is_next_to_it() {
        let next = |now: &Places<&'static str>| {
            let next = next_to(&"secret", &BAR, &VIEW, &page(0.0), now).into_iter();
            Vec::from_iter(next.map(|(text, _)| *text))
        };
        // The bar still hides a part of line 4.
        assert_eq!(next(&page(115.0)), ["line 5"]);
        let mut after = page(105.0);
        assert_eq!(next(&after), ["line 4", "line 5"]);
        after.insert("line 4", Rect::new(20.0, 64.0, 300.0, 16.0));
        assert_eq!(next(&after), ["line 5"]);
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
