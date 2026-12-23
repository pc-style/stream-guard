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
        if is_upright((right, down)) {
            along.h > bar.h
        } else {
            along.w > bar.w
        }
    })
}

/// The texts that scrolled along with `text` and show next to `bar` in `page`, the closest first,
/// each with the place of its first letter. When the page has one of them let the mouse through, as
/// while a row of a list is dragged, it can move `text` out of there and nothing it says would show
/// that. The numbers beside such rows stay as they are, so only what is in line with `text` counts.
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
    let is_in_line = |place: &Rect| {
        if is_upright(by) {
            place.x < own.right() && own.x < place.right()
        } else {
            place.y < own.bottom() && own.y < place.bottom()
        }
    };
    let shown = that_moved(by, then, now)
        .filter(|(_, place)| page.holds(place) && place.intersection(bar).is_none())
        .filter(|(_, place)| is_in_line(place));
    let mut shown: Vec<(&T, Rect)> = shown.map(|(of, place)| (of, *place)).collect();
    shown.sort_by(|(_, a), (_, b)| gap(a, own).total_cmp(&gap(b, own)));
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

/// How far apart two places are, across and down. The rows of a list are closer to each other than to
/// the numbers beside them.
fn gap(a: &Rect, b: &Rect) -> f64 {
    let across = a.x.max(b.x) - a.right().min(b.right());
    let down = a.y.max(b.y) - a.bottom().min(b.bottom());
    across.max(0.0) + down.max(0.0)
}

/// The texts closest to another one. While a page moves, a reading has every text where it was at
/// another moment, so these have to be looked up again together with that one.
pub(crate) fn closest_to<T: Clone + Eq + Hash>(text: &T, places: &Places<T>) -> Vec<T> {
    /// Enough to reach further than a bar is high.
    const MOST: usize = 32;
    let Some(own) = places.get(text) else {
        return Vec::new();
    };
    let mut others: Vec<_> = places.iter().filter(|(of, _)| *of != text).collect();
    others.sort_by(|(_, a), (_, b)| gap(a, own).total_cmp(&gap(b, own)));
    others
        .into_iter()
        .take(MOST)
        .map(|(of, _)| of.clone())
        .collect()
}

/// The texts that stayed where they were between two readings while the page moved others.
pub(crate) fn that_stayed<T: Clone + Eq + Hash>(then: &Places<T>, now: &Places<T>) -> Places<T> {
    let stayed = that_moved((0.0, 0.0), then, now);
    let stayed: Places<T> = stayed.map(|(of, place)| (of.clone(), *place)).collect();
    let known = now.keys().filter(|of| then.contains_key(of)).count();
    if stayed.len() < known {
        stayed
    } else {
        Places::new()
    }
}

/// Where all of a text of this size can be when the page shows it at a point. The page may have moved
/// it by less than its size, and then it still shows there.
pub(crate) fn around((x, y): (f64, f64), size: &Rect) -> Rect {
    Rect::new(x - size.w, y - size.h, 2.0 * size.w, 2.0 * size.h)
}

/// Where a text can be that went behind `bar` with both ends. The page may have moved it from there
/// under another bar beside it, and then only that one shows. So this is as wide as the `page`, or
/// as high when it scrolled sideways.
pub(crate) fn behind<T: Eq + Hash>(
    text: &T,
    bar: &Rect,
    page: &Rect,
    then: &Places<T>,
    now: &Places<T>,
) -> Rect {
    if shift(text, then, now).is_none_or(is_upright) {
        Rect::new(page.x, bar.y, page.w, bar.h)
    } else {
        Rect::new(bar.x, page.y, bar.w, page.h)
    }
}

/// Whether something moved up or down rather than sideways.
fn is_upright((right, down): (f64, f64)) -> bool {
    down.abs() >= right.abs()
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

    /// Rows can be dragged while the numbers beside them stay, so those don't count.
    #[test]
    fn only_what_is_in_line_is_next_to_it() {
        let turned = |page: Places<&'static str>| -> Places<&'static str> {
            let turn = |r: Rect| Rect::new(r.y, r.x, r.h, r.w);
            page.into_iter().map(|(of, r)| (of, turn(r))).collect()
        };
        let page = |scroll: f64| {
            let mut page = page(scroll);
            for (number, y) in [("4.", 150.0), ("5.", 180.0), ("a", 152.0)] {
                page.insert(number, Rect::new(4.0, y - scroll, 12.0, 16.0));
            }
            page
        };
        let (then, now) = (page(0.0), page(105.0));
        let next = next_to(&"secret", &BAR, &VIEW, &then, &now).into_iter();
        assert_eq!(
            Vec::from_iter(next.map(|(of, _)| *of)),
            ["line 4", "line 5"]
        );
        // The same for a page that scrolls sideways.
        let (bar, view) = (
            Rect::new(0.0, 0.0, 40.0, 600.0),
            Rect::new(0.0, 0.0, 400.0, 600.0),
        );
        let (then, now) = (turned(then), turned(now));
        let next = next_to(&"secret", &bar, &view, &then, &now).into_iter();
        assert_eq!(
            Vec::from_iter(next.map(|(of, _)| *of)),
            ["line 4", "line 5"]
        );
    }

    #[test]
    fn the_lines_around_a_text_are_closest_to_it() {
        // Lines 2 and 4 are just as close.
        assert_eq!(closest_to(&"secret", &page(0.0))[2], "beside it");
    }

    #[test]
    fn a_text_behind_a_bar_can_be_behind_one_beside_it() {
        let bar = Rect::new(0.0, 0.0, 250.0, 40.0);
        let area = behind(&"secret", &bar, &VIEW, &page(0.0), &page(105.0));
        assert_eq!(area, Rect::new(0.0, 0.0, 600.0, 40.0));
        let mut aside = page(0.0);
        aside.insert("secret", Rect::new(-80.0, 120.0, 300.0, 16.0));
        let column = Rect::new(0.0, 100.0, 100.0, 200.0);
        let area = behind(&"secret", &column, &VIEW, &page(0.0), &aside);
        assert_eq!(area, Rect::new(0.0, 0.0, 100.0, 400.0));
    }

    #[test]
    fn what_stays_while_the_page_scrolls_is_known() {
        let stayed = that_stayed(&page(0.0), &page(30.0));
        assert_eq!(Vec::from_iter(stayed.keys()), [&"title"]);
        // Nothing says what would stay.
        assert!(that_stayed(&page(30.0), &page(30.0)).is_empty());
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
