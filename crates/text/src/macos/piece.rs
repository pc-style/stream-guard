//! A piece of text from one element, and where its parts sit.

use std::ops::Range;

use pii_guard_core::Rect;

use super::{
    ax::{self, Element, Limits},
    page::{Check, Now, Page},
    text::{Origin, contains, hides, lines, utf16_part, utf16_stops},
};

/// How far a position may be off, in points. Browsers round to whole pixels.
const SLACK: f64 = 4.0;

/// Smaller parts of a page show no text. Chrome shrinks what is scrolled out of view to a pixel at
/// the edge, and pages hide text for screen readers in such a box.
pub(super) const SPECK: f64 = 2.0;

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
    /// Where else the element was since it was read, and whether it was in view there.
    pub(super) trail: Vec<(Rect, bool)>,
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

    /// Where a part of the text sits now, as one rectangle that the app gives in a single answer.
    /// For when its places change from one answer to the next, as while the window moves.
    pub(super) fn locate_at_once(&self, range: Range<usize>, limits: Limits) -> Option<Rect> {
        if self.origin == Origin::Name {
            return None;
        }
        let wanted = self.text.get(range.clone())?;
        let stops = utf16_stops(&self.text, range)?;
        let (first, last) = (self.offset + stops.first()?, self.offset + stops.last()?);
        let rect = self.element.bounds(first, last, limits).ok().flatten()?;
        (rect.is_usable() && self.still_says(wanted, first, last, limits)).then_some(rect)
    }

    /// Takes over where the element is now, because a page can scroll on after it was read.
    pub(super) fn follow(&mut self, limits: Limits) -> Now {
        let (Some(page), Some(whole)) = (&self.page, &mut self.whole) else {
            return Now::Same;
        };
        let now = Now::of(&self.element, page, whole, limits);
        if matches!(now, Now::Moved | Now::Away) {
            self.trail.push((*whole, now == Now::Moved));
        }
        if let (Now::Moved, Some(shown)) = (&now, whole.intersection(&page.frame)) {
            self.frame = shown;
        }
        now
    }

    /// The same as [`Self::locate`] for something that moves, but where it was when the element was
    /// at `from`. `None` also when that isn't clear, and an error when the app doesn't say any more
    /// where the element is.
    pub(super) fn locate_at(
        &mut self,
        from: &Rect,
        range: Range<usize>,
        front: &[Rect],
        limits: Limits,
    ) -> Result<Option<Vec<Rect>>, Check> {
        const TRIES: usize = 3;
        for _ in 0..TRIES {
            let places = self.locate(range.clone(), &[], limits);
            match self.follow(limits) {
                Now::Same => {}
                Now::Moved => continue,
                Now::Away => return Ok(None),
                Now::Unknown => return Err(Check::Lost),
            }
            // It showed when it was read, so without any place this isn't clear either.
            let places = places.filter(|places| !places.is_empty());
            let (Some(places), Some(now)) = (places, self.whole) else {
                return Ok(None);
            };
            // Another part of it is out of view, and nothing says how much on which side.
            if (now.w - from.w).abs() > 1.0 || (now.h - from.h).abs() > 1.0 {
                return Ok(None);
            }
            let back = |place: Rect| place.moved(from.x - now.x, from.y - now.y);
            let mut places: Vec<Rect> = places.into_iter().map(back).collect();
            places.retain(|place| !front.iter().any(|window| hides(window, place)));
            return Ok(Some(places));
        }
        Ok(None)
    }

    /// Where the first letter of the whole text sits, or the last one.
    pub(super) fn end(&self, last: bool, limits: Limits) -> Option<Rect> {
        // What is at a space around the text can be something else.
        let start = self.text.len() - self.text.trim_start().len();
        let end = self.text.trim_end().len();
        let stops = utf16_stops(&self.text, start..end.max(start))?;
        let from = if last { stops.len() - 2 } else { 0 };
        let (from, to) = (self.offset + stops[from], self.offset + stops[from + 1]);
        let rect = self.element.bounds(from, to, limits).ok().flatten();
        rect.filter(Rect::is_usable)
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
