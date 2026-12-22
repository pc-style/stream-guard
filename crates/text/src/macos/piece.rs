//! A piece of text from one element, and where its parts sit.

use std::ops::Range;

use pii_guard_core::Rect;

use super::{
    ax::{self, Element, Limits},
    page::Page,
    text::{Origin, contains, hides, lines, utf16_part, utf16_stops},
};

/// How far a position may be off, in points. Browsers round to whole pixels.
const SLACK: f64 = 4.0;

/// A piece of text in a window. Places in the text are counted in UTF-16 units.
#[derive(Clone)]
pub(super) struct Piece {
    pub(super) element: Element,
    pub(super) origin: Origin,
    pub(super) text: String,
    /// Where `text` starts in all the text of the element.
    pub(super) offset: usize,
    /// The start and end of what is scrolled into view, when the app says so.
    pub(super) visible: Option<(usize, usize)>,
    /// The part of the element that shows.
    pub(super) frame: Rect,
    /// The element, also where it is scrolled out of view. Chrome leaves that out.
    pub(super) whole: Option<Rect>,
    pub(super) password: bool,
    pub(super) label: Option<String>,
    /// Whether the element is nothing but text, without a border around it.
    pub(super) is_text: bool,
    /// How far to the right it moved since the reading before.
    pub(super) shift: f64,
    /// Set when Chromium shows it in a page, because it can be wrong about where that is.
    pub(super) page: Option<Page>,
}

impl Piece {
    /// Where a part of the text sits now, one rectangle per line that shows. `None` when the app
    /// can't say or the text has changed. `front` holds the windows that hide parts of this one.
    pub(super) fn locate(
        &self,
        range: Range<usize>,
        front: &[Rect],
        limits: Limits,
    ) -> Option<Vec<Rect>> {
        // Apps only know the places in text that they draw as text.
        if self.origin == Origin::Name {
            return None;
        }
        let wanted = self.text.get(range.clone())?;
        let mut stops = utf16_stops(&self.text, range)?;
        stops.iter_mut().for_each(|stop| *stop += self.offset);
        let (first, last) = (*stops.first()?, *stops.last()?);

        let mut bounds = |part: Range<usize>| {
            let rect = self.element.bounds(part.start, part.end, limits);
            rect.ok().flatten()
        };
        let mut found = lines(&stops, &mut bounds);
        if let (None, Some((start, end))) = (&found, self.visible) {
            // Terminals can't place what is scrolled out of view.
            stops.retain(|stop| (start..=end).contains(stop));
            found = lines(&stops, &mut bounds);
        }
        // Asked last, so that the places are for this text and not for what replaced it.
        if !self.still_says(wanted, first, last, limits) {
            return None;
        }

        let scrolled_away = self
            .visible
            .is_some_and(|(start, end)| last <= start || first >= end);
        if found.is_none() && !scrolled_away {
            return None;
        }
        let mut rects = Vec::new();
        for rect in found.unwrap_or_default() {
            match rect.intersection(&self.frame) {
                Some(part) if front.iter().any(|window| hides(window, &part)) => {}
                Some(part) => rects.push(part),
                None if scrolled_away || self.covers(&rect, limits) => {}
                None => return None,
            }
        }
        Some(rects)
    }

    /// Where the first and the last letter of the whole text sit.
    pub(super) fn ends(&self, limits: Limits) -> (Option<Rect>, Option<Rect>) {
        // What is at a space around the text can be something else.
        let start = self.text.len() - self.text.trim_start().len();
        let end = self.text.trim_end().len();
        let Some(stops) = utf16_stops(&self.text, start..end.max(start)) else {
            return (None, None);
        };
        let place = |from: usize, to: usize| {
            let (from, to) = (self.offset + from, self.offset + to);
            let rect = self.element.bounds(from, to, limits).ok().flatten();
            rect.filter(Rect::is_usable)
        };
        let last = stops.len() - 1;
        (
            place(stops[0], stops[1]),
            place(stops[last - 1], stops[last]),
        )
    }

    /// Whether the element, including what is scrolled out of view, reaches as far as `rect`.
    /// Otherwise the element has moved, or the app is wrong about one of the two.
    fn covers(&self, rect: &Rect, limits: Limits) -> bool {
        if let Some(whole) = &self.whole
            && contains(&whole.inflated(SLACK), rect)
        {
            return true;
        }
        let end = self.offset + self.text.encode_utf16().count();
        let whole = self.element.bounds(0, end, limits).ok().flatten();
        whole.is_some_and(|whole| {
            let whole = whole.inflated(SLACK);
            contains(&whole, rect) && contains(&whole, &self.frame)
        })
    }

    fn still_says(&self, wanted: &str, first: usize, last: usize, limits: Limits) -> bool {
        match self.element.string(first, last, limits) {
            // An answer that differs can also mean that the app counts in another way for ranges
            // than for the whole text. Its places are wrong then, too.
            Ok(Some(now)) => now == wanted,
            Ok(None) => {
                let all = self.element.get("AXValue", limits).ok().flatten();
                let all = all.and_then(|value| ax::text(&value).ok().flatten());
                all.is_some_and(|all| utf16_part(&all, first, last).1 == wanted)
            }
            Err(_) => false,
        }
    }
}
