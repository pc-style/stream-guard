//! Checks where the text of a Chromium page really is.
//!
//! `linux/page.rs` says what Chromium gets wrong about text that a page moves, and why asking what
//! is at a point helps. Here nothing says right away what was painted, only the captured pictures a
//! little later. So the page is asked about that before each reading. Each secret is confirmed when it is
//! located, unless nothing was painted there since the last time.

use std::{
    collections::HashMap,
    iter, mem,
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};

use pii_guard_core::Rect;

use super::{
    ax::{Element, Limits, Names, Stop},
    piece::{Piece, SPECK},
    turns::Turns,
};

/// At how many points to ask about what was painted, and for how long at most. What shows for a
/// moment is missed when readings take long. The next reading asks at others.
const LOOK: (f64, Duration) = (30.0, Duration::from_millis(10));

/// The same when something has to be found.
const SEARCH: (f64, Duration) = (150.0, Duration::from_millis(40));

/// How far apart the points may be, before [`WIDER`] counts.
const APART: (f64, f64) = (12.0, 160.0);

/// How many times further apart they are across than down. Lines of text are wide and low.
const WIDER: f64 = 8.0;

/// Every how many points the first round asks at one.
const STEPS: usize = 7;

/// How long the page takes to answer when it isn't busy.
const ANSWER: Duration = Duration::from_millis(3);

/// How long to wait for the text's own answer.
const PATIENCE: Duration = Duration::from_millis(25);

/// How often to check a point again at the place where the text has moved meanwhile. A page that
/// scrolls moves on with every picture, and a check can take a good part of the time between two.
const TRIES: usize = 6;

/// How long to wait until Chromium knows that the page has scrolled.
const NOTICES: Duration = Duration::from_millis(8);

/// How long to remember a text that no reading comes across anymore.
const FORGET: Duration = Duration::from_secs(5);

/// How far from its edge a button or field shows itself, in points.
const EDGE: f64 = 3.0;

type Point = (f64, f64);

/// The page that a piece is in.
#[derive(Clone)]
pub(super) struct Page {
    pub(super) app: Element,
    /// The part of the outermost page that shows.
    pub(super) frame: Rect,
}

/// Has the page report again what is in the parts that were painted, because Chromium doesn't notice
/// what a page moves with a CSS `transform` alone. Without `painted`, that can be anywhere.
pub(super) fn refresh(
    page: &Page,
    painted: Option<&[Rect]>,
    front: &[Rect],
    round: u32,
    limits: Limits,
) {
    let (count, longest) = if painted.is_some() { LOOK } else { SEARCH };
    let whole = [page.frame];
    let areas = painted.unwrap_or(&whole).iter();
    let areas: Vec<Rect> = areas.filter_map(|a| a.intersection(&page.frame)).collect();
    let size: f64 = areas.iter().map(|area| area.w * area.h).sum();
    let apart = (size / count).sqrt().clamp(APART.0, APART.1);
    let (across, down) = (apart * WIDER.sqrt(), apart / WIDER.sqrt());
    ask(page, &areas, front, (across, down), round, longest, limits);
}

/// Asks what is at evenly spread points, at others in each `round`. Returns which part of them there
/// was time for.
fn ask(
    page: &Page,
    areas: &[Rect],
    front: &[Rect],
    (across, down): (f64, f64),
    round: u32,
    longest: Duration,
    limits: Limits,
) -> f64 {
    let started = Instant::now();
    // The fractions of these multiples fill a square evenly, however many there are.
    let shift = |factor: f64| (f64::from(round) * factor).fract();
    let (shift_x, shift_y) = (shift(0.754_877_666), shift(0.569_840_291));
    let grid = |from: f64, to: f64, step: f64, shift: f64| {
        let first = ((from / step - shift).ceil() + shift) * step;
        iter::successors(Some(first), move |at| Some(at + step)).take_while(move |&at| at < to)
    };
    let mut points = Vec::new();
    for area in areas {
        for y in grid(area.y, area.bottom(), down, shift_y) {
            points.extend(grid(area.x, area.right(), across, shift_x).map(|x| (x, y)));
        }
    }
    points.retain(|point| !front.iter().any(|window| holds(window, *point)));
    if points.is_empty() {
        return 1.0;
    }
    let mut asked = 0;
    // Not one row after the other, because the time may only be enough for some of them.
    for step in 0..STEPS {
        for &(x, y) in points.iter().skip(step).step_by(STEPS) {
            if started.elapsed() >= longest {
                break;
            }
            asked += 1;
            // Only for the effect on the page. An app that doesn't answer is noticed when it is
            // read.
            let _ = page.app.at(x, y, limits);
        }
    }
    thread::sleep(ANSWER);
    f64::from(asked) / points.len() as f64
}

/// What helps to confirm places.
#[derive(Default)]
pub(super) struct Checks {
    /// Points that show something large, for making that the last answer.
    marks: Vec<Mark>,
    /// The things that were confirmed to be where Chromium says, for as long as nothing was painted
    /// that could mean they moved.
    confirmed: HashMap<Element, Confirmed>,
    /// The texts that are completely behind other windows. When the page moves one into view, asking
    /// at the points that were painted there finds it, unless it lets the mouse through. Such a text
    /// can't be confirmed, so each has to be confirmed once before it may wait for its turn.
    hidden: Turns<Element>,
    /// The texts that the page itself has said the place of, and when a reading last came across
    /// each.
    found: HashMap<Element, Instant>,
    /// Those that are behind another part of the page, such as a bar at the top. Each with how much
    /// of the page was searched for it since it is there, and the last reading that did so.
    behind: HashMap<Element, (f64, u32)>,
    /// The number of this reading, and what was painted not long before it.
    round: u32,
    painted: Option<Vec<Rect>>,
}

struct Confirmed {
    place: Rect,
    /// The windows in front, when they hide a part of it.
    front: Vec<Rect>,
    /// Where something is painted when it moves. What moves away from behind a window only shows at
    /// the place where it goes.
    watched: Vec<Rect>,
}

/// The windows in front of the one that a page is in.
#[derive(Clone, Copy)]
pub(super) struct Front<'a> {
    pub(super) all: &'a [Rect],
    /// Those of the same app. It can't say what is at a point that one of them hides.
    pub(super) own: &'a [Rect],
    /// The same, but something may shine through these, or the mouse may go through them.
    pub(super) floating: &'a [Rect],
    /// The window that the page is in.
    pub(super) window: u32,
}

impl Front<'_> {
    fn lets_ask(&self, page: &Page, point: Point, limits: Limits) -> bool {
        if self.own.iter().any(|window| holds(window, point)) {
            return false;
        }
        if !self.floating.iter().any(|window| holds(window, point)) {
            return true;
        }
        let found = at(page, point, limits).ok().flatten();
        let window = found.and_then(|found| found.window_id(limits).ok().flatten());
        window == Some(self.window)
    }
}

struct Mark {
    point: Point,
    shown: Element,
    frame: Rect,
}

impl Checks {
    /// Forgets the places where something was painted since the last reading.
    /// `recent` is what was painted a little earlier as well.
    pub(super) fn start_reading(&mut self, painted: Option<&[Rect]>, recent: Option<Vec<Rect>>) {
        let is_painted = |area: &Rect| {
            painted.is_none_or(|parts| parts.iter().any(|part| part.intersection(area).is_some()))
        };
        self.confirmed
            .retain(|_, known| !known.watched.iter().any(is_painted));

        self.hidden.start_reading(Instant::now());
        self.found.retain(|_, seen| seen.elapsed() < FORGET);
        // One that wasn't looked for in the last reading can have gone anywhere since.
        let last = self.round;
        self.behind.retain(|_, (_, round)| *round == last);
        self.round = last.wrapping_add(1);
        self.painted = recent;
    }

    /// The same as [`Self::confirm`] for a piece that is completely behind another window. One that
    /// was confirmed before and has to wait for its turn counts as confirmed.
    pub(super) fn confirm_hidden(
        &mut self,
        page: &Page,
        piece: &mut Piece,
        front: Front,
        limits: Limits,
    ) -> Check {
        if self.hidden.can_wait(&piece.element, Instant::now()) {
            return Check::There;
        }
        self.confirmed.remove(&piece.element);
        let places = [piece.frame];
        let check = self.confirm(page, piece, &places, front, limits);
        let is_there = check == Check::There;
        self.hidden
            .note(piece.element.clone(), is_there, Instant::now());
        check
    }

    fn is_confirmed(&self, element: &Element, place: &Rect, front: Front) -> bool {
        self.confirmed.get(element).is_some_and(|known| {
            known.place == *place && (known.front.is_empty() || known.front == front.all)
        })
    }

    fn remember(&mut self, page: &Page, element: &Element, place: Rect, front: Front) {
        let is_behind = self.behind.contains_key(element);
        // The picture of a letter can reach over its edge.
        const REACH: f64 = 2.0;
        let mut known = Confirmed {
            place,
            front: Vec::new(),
            watched: vec![place.inflated(REACH)],
        };
        let is_hidden = |window: &Rect| window.intersection(&known.watched[0]).is_some();
        if is_behind || front.all.iter().any(is_hidden) {
            let mut shown = vec![page.frame];
            for window in front.all {
                shown = shown.iter().flat_map(|part| part.minus(window)).collect();
            }
            known.watched.extend(shown);
            known.front = front.all.to_vec();
        }
        self.confirmed.insert(element.clone(), known);
    }

    /// Whether the page itself says that a piece is where Chromium does. `places` is where the part
    /// that matters was located. When the page scrolls meanwhile, the piece moves along.
    pub(super) fn confirm(
        &mut self,
        page: &Page,
        piece: &mut Piece,
        places: &[Rect],
        front: Front,
        limits: Limits,
    ) -> Check {
        if let Some(seen) = self.found.get_mut(&piece.element) {
            *seen = Instant::now();
        }
        if let Some((_, round)) = self.behind.get_mut(&piece.element) {
            *round = self.round;
        }
        // Text without a place of its own is covered with everything around it.
        if piece.whole.is_none() {
            return Check::There;
        }
        if self.is_confirmed(&piece.element, &piece.frame, front) {
            let is_behind = self.behind.contains_key(&piece.element);
            return if is_behind {
                Check::Behind
            } else {
                Check::There
            };
        }
        let is_text = piece.is_text && !places.is_empty();
        let corner = (piece.frame.x, piece.frame.y);
        let (mut is_there, mut is_whole) = (false, true);
        for side in 0..if is_text { 2 } else { 4 } {
            let mut tries = 0;
            loop {
                let shows = |point: &Point| {
                    holds(&page.frame, *point)
                        && holds(&piece.frame, *point)
                        && front.lets_ask(page, *point, limits)
                };
                let point = if is_text {
                    // A text that moved by less than its length still shows at one of its ends, but
                    // not at the other. Where an end is out of view, that of the part has to do.
                    let part = if side == 0 { 0.25 } else { 0.75 };
                    let point = piece.end(side == 1, limits).map(|end| part_of(&end, part));
                    let point = point.filter(shows);
                    is_whole &= point.is_some();
                    let of_part = if side == 0 {
                        places.first()
                    } else {
                        places.last()
                    };
                    let moved = (piece.frame.x - corner.0, piece.frame.y - corner.1);
                    let of_part = of_part.map(|end| part_of(&end.moved(moved.0, moved.1), part));
                    point.or_else(|| of_part.filter(shows))
                } else {
                    Some(sides(&piece.frame)[side]).filter(shows)
                };
                let Some(point) = point else { break };
                match self.shown_at(page, &piece.element, point, limits) {
                    Ok(Some(Shown::Itself)) => {
                        is_there = true;
                        break;
                    }
                    // Then the text is where the control has it, so the place of that is what
                    // counts.
                    Ok(Some(Shown::Control(control))) => {
                        let check = self.confirms_control(page, piece, &control, front, limits);
                        let mut check = check.unwrap_or(Check::Lost);
                        // The page can have scrolled while the control was checked.
                        if check == Check::There {
                            check = match piece.follow(limits) {
                                Now::Same | Now::Moved => Check::There,
                                Now::Away => Check::Away,
                                Now::Unknown => Check::Lost,
                            };
                        }
                        if check == Check::There && is_whole {
                            self.note_found(piece);
                            self.remember(page, &piece.element, piece.frame, front);
                        }
                        return check;
                    }
                    _ => {}
                }
                tries += 1;
                match notices(page, point, tries, limits, || piece.follow(limits)) {
                    Now::Moved => {}
                    Now::Away => return Check::Away,
                    Now::Same if is_text => {
                        let check = self.behind(page, piece, front, limits);
                        if check != Check::Lost {
                            self.remember(page, &piece.element, piece.frame, front);
                        }
                        return check;
                    }
                    Now::Same | Now::Unknown => return Check::Lost,
                }
            }
        }
        if is_there && is_whole {
            self.note_found(piece);
            self.remember(page, &piece.element, piece.frame, front);
        }
        // Behind such a window the page can't say anything about it, so Chromium has to be right.
        let is_behind = || front.floating.iter().any(|w| w.holds(&piece.frame));
        if is_there || is_behind() {
            Check::There
        } else {
            Check::Lost
        }
    }

    fn note_found(&mut self, piece: &Piece) {
        self.found.insert(piece.element.clone(), Instant::now());
        self.behind.remove(&piece.element);
    }

    /// Checks a text when something else shows at one of its ends. Another part of the page can be in
    /// front of it, such as a bar at the top. Then either the rest of the text shows where Chromium
    /// says, or it shows nowhere in the page.
    fn behind(&mut self, page: &Page, piece: &mut Piece, front: Front, limits: Limits) -> Check {
        let before = self.behind.remove(&piece.element);
        let Ok(Some((point, shows))) = self.in_front(page, piece, front, limits) else {
            return Check::Lost;
        };
        let mut searched = 1.0;
        if !shows {
            // One that lets the mouse through can't be found anywhere.
            if !self.found.contains_key(&piece.element) {
                return Check::Lost;
            }
            searched = self.search(page, piece, before.map(|b| b.0), front, limits);
            self.behind
                .insert(piece.element.clone(), (searched, self.round));
            // The page answers one question after the other, so then it has answered all of those.
            let answer = self.answer_at(page, &piece.element, point, limits);
            if !matches!(answer, Ok(Some(_))) {
                return Check::Lost;
            }
        }
        // By now Chromium knows where the text is, if the page found it.
        let now = notices(page, point, 0, limits, || piece.follow(limits));
        match now {
            Now::Same if shows => Check::There,
            Now::Same if searched >= 1.0 => Check::Behind,
            _ => Check::Lost,
        }
    }

    /// Asks about points that are so close together that one of them hits a text, if that shows.
    /// Returns which part of the page was searched by now, when it was `before` in the last reading.
    fn search(
        &self,
        page: &Page,
        piece: &Piece,
        before: Option<f64>,
        front: Front,
        limits: Limits,
    ) -> f64 {
        /// Less than the size of the text, because a part of it can be behind something.
        const PART: (f64, f64) = (0.8, 0.4);
        let size = piece.whole.unwrap_or(piece.frame);
        let line = piece.end(false, limits).map_or(size.h, |end| end.h);
        let apart = (size.w.min(page.frame.w) * PART.0, line * PART.1);
        let apart = (apart.0.max(APART.0), apart.1.max(4.0));
        let whole = [page.frame];
        let areas = match (&self.painted, before) {
            (Some(painted), Some(1.0..)) => painted,
            _ => &whole[..],
        };
        let areas = areas.iter().filter_map(|a| a.intersection(&page.frame));
        let areas: Vec<Rect> = areas.collect();
        let asked = ask(page, &areas, front.all, apart, self.round, SEARCH.1, limits);
        match before {
            Some(before) if before < 1.0 => before + asked,
            _ => asked,
        }
    }

    /// Whether another part of the page is in front of a text. Returns a point of the text, and
    /// whether the text shows there.
    fn in_front(
        &mut self,
        page: &Page,
        piece: &Piece,
        front: Front,
        limits: Limits,
    ) -> Result<Option<(Point, bool)>, Stop> {
        const DEEPEST: usize = 256;
        let mut around = Vec::new();
        let mut next = Look::at(&piece.element, limits)?.parent;
        while let Some(element) = next.filter(|_| around.len() < DEEPEST) {
            next = Look::at(&element, limits)?.parent;
            around.push(element);
        }
        let mut found_at = None;
        for (is_last, part) in [(false, 0.25), (false, 0.5), (true, 0.5), (true, 0.75)] {
            let point = piece.end(is_last, limits).map(|end| part_of(&end, part));
            let point = point.filter(|&point| {
                holds(&page.frame, point)
                    && holds(&piece.frame, point)
                    && front.lets_ask(page, point, limits)
            });
            let Some(point) = point else { continue };
            let Some(mut found) = self.answer_at(page, &piece.element, point, limits)? else {
                return Ok(None);
            };
            if shown(found.clone(), &piece.element, limits)?.is_some() {
                found_at = Some((point, true));
                continue;
            }
            // Then the text itself has gone.
            if around.contains(&found) {
                return Ok(None);
            }
            // Up to what the two have in common.
            while !around.contains(&found) {
                let look = Look::at(&found, limits)?;
                let size = look.frame.map_or(0.0, |frame| frame.w * frame.h);
                // Behind something as large as the page, no search would find the text.
                if size > page.frame.w * page.frame.h / 2.0 {
                    return Ok(None);
                }
                let Some(parent) = look.parent else {
                    return Ok(None);
                };
                found = parent;
            }
            found_at = found_at.or(Some((point, false)));
        }
        Ok(found_at)
    }

    /// Whether a link or button is where Chromium says.
    fn confirms_control(
        &mut self,
        page: &Page,
        piece: &mut Piece,
        control: &Element,
        front: Front,
        limits: Limits,
    ) -> Result<Check, Stop> {
        let Some(mut frame) = Look::at(control, limits)?.frame else {
            return Ok(Check::Lost);
        };
        if self.is_confirmed(control, &frame, front) {
            return Ok(Check::There);
        }
        let mut is_there = false;
        for side in 0..4 {
            let mut tries = 0;
            loop {
                let point = sides(&frame)[side];
                if !holds(&page.frame, point) || !front.lets_ask(page, point, limits) {
                    break;
                }
                let found = self.shown_at(page, control, point, limits)?;
                if matches!(found, Some(Shown::Itself)) {
                    is_there = true;
                    break;
                }
                tries += 1;
                // The text has to go along as far, or it can be anywhere.
                let mut goes_along = true;
                let follow = || {
                    let before = (frame, piece.whole);
                    let now = Now::of(control, page, &mut frame, limits);
                    if matches!(now, Now::Moved | Now::Away) {
                        goes_along &= piece.follow(limits) == now
                            && before.1.zip(piece.whole).is_some_and(|(from, to)| {
                                let ways = before.0.ways_to(&frame).into_iter();
                                let mut ways = ways.zip(from.ways_to(&to));
                                ways.all(|(control, text)| control <= text + 1.0)
                            });
                    }
                    now
                };
                match notices(page, point, tries, limits, follow) {
                    _ if !goes_along => return Ok(Check::Lost),
                    Now::Moved => {}
                    Now::Away => return Ok(Check::Away),
                    Now::Same | Now::Unknown => return Ok(Check::Lost),
                }
            }
        }
        if !is_there {
            return Ok(Check::Lost);
        }
        self.remember(page, control, frame, front);
        Ok(Check::There)
    }

    /// What the page itself says about a point inside of an element. `None` when that is neither
    /// this element nor a link or button around it.
    fn shown_at(
        &mut self,
        page: &Page,
        element: &Element,
        point: Point,
        limits: Limits,
    ) -> Result<Option<Shown>, Stop> {
        let found = self.answer_at(page, element, point, limits)?;
        found.map_or(Ok(None), |found| shown(found, element, limits))
    }

    /// What the page itself says is at a point inside of an element.
    fn answer_at(
        &mut self,
        page: &Page,
        element: &Element,
        point: Point,
        limits: Limits,
    ) -> Result<Option<Element>, Stop> {
        let Some(mark) = self.mark(page, element, point, limits)? else {
            return Ok(None);
        };
        let started = Instant::now();
        while started.elapsed() < PATIENCE {
            match at(page, point, limits)? {
                Some(found) if found == mark => thread::sleep(ANSWER / 6),
                found => return Ok(found),
            }
        }
        // The page's answer must have come by now, so it was the same.
        Ok(Some(mark))
    }

    /// Makes something else than the element the last answer, one that Chromium also gives for
    /// `point`. Returns what that is.
    fn mark(
        &mut self,
        page: &Page,
        element: &Element,
        point: Point,
        limits: Limits,
    ) -> Result<Option<Element>, Stop> {
        const MOST: usize = 4;
        for i in (0..self.marks.len()).rev() {
            let mark = &self.marks[i];
            if !holds(&mark.frame, point) || !holds(&page.frame, mark.point) {
                continue;
            }
            let is_shown = |found: &Element| Ok(*found == mark.shown);
            if let Some(shown) = answers(page, mark.point, point, limits, is_shown)? {
                return Ok(Some(shown));
            }
            self.marks.remove(i);
        }
        for candidate in candidates(page, element, point, limits)? {
            let is_other = |found: &Element| Ok(!is_in(found, element, limits)?);
            let Some(behind) = answers(page, candidate, point, limits, is_other)? else {
                continue;
            };
            // Once more, because that may have been a late answer to an earlier question.
            let is_shown = |found: &Element| Ok(*found == behind);
            if answers(page, candidate, point, limits, is_shown)?.is_none() {
                continue;
            }
            if let Some(frame) = Look::at(&behind, limits)?.frame {
                if self.marks.len() == MOST {
                    self.marks.remove(0);
                }
                self.marks.push(Mark {
                    point: candidate,
                    shown: behind.clone(),
                    frame,
                });
            }
            return Ok(Some(behind));
        }
        Ok(None)
    }
}

/// What came out of checking a place.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Check {
    There,
    /// It was there, and has scrolled out of view since it was read.
    Away,
    /// It doesn't show, because another part of the page is in front of it.
    Behind,
    /// It may be anywhere in the window.
    Lost,
}

/// Where Chromium has something now, compared with before.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Now {
    Same,
    Moved,
    /// Out of view.
    Away,
    /// It doesn't say.
    Unknown,
}

impl Now {
    /// Looks where an element is now, and changes `frame` to that.
    pub(super) fn of(element: &Element, page: &Page, frame: &mut Rect, limits: Limits) -> Self {
        let Ok(look) = Look::at(element, limits) else {
            return Self::Unknown;
        };
        let Some(now) = look.frame.or(look.nowhere) else {
            return Self::Unknown;
        };
        let before = mem::replace(frame, now);
        let shown = now.intersection(&page.frame);
        if !shown.is_some_and(|shown| shown.w > SPECK && shown.h > SPECK) {
            Self::Away
        } else if now == before {
            Self::Same
        } else {
            Self::Moved
        }
    }
}

/// Waits until Chromium has another place for something that wasn't at `point`. `follow` looks for
/// it. When the page has scrolled, it says so with its next answers.
fn notices(
    page: &Page,
    point: Point,
    tries: usize,
    limits: Limits,
    mut follow: impl FnMut() -> Now,
) -> Now {
    if tries == TRIES {
        return Now::Same;
    }
    let started = Instant::now();
    loop {
        let now = follow();
        let is_over = started.elapsed() >= NOTICES;
        if !matches!(now, Now::Same | Now::Unknown) || is_over || at(page, point, limits).is_err() {
            return now;
        }
        thread::sleep(ANSWER / 6);
    }
}

/// What Chromium gives for `point` once the page was asked about `mark`, if that is as wanted.
fn answers(
    page: &Page,
    mark: Point,
    point: Point,
    limits: Limits,
    is_wanted: impl Fn(&Element) -> Result<bool, Stop>,
) -> Result<Option<Element>, Stop> {
    for wait in [0.2, 1.0, 3.0, 8.0] {
        // The page sends each answer when it gets the next question.
        for _ in 0..3 {
            at(page, mark, limits)?;
        }
        thread::sleep(Duration::from_secs_f64(wait / 1000.0));
        if let Some(found) = at(page, point, limits)?
            && is_wanted(&found)?
        {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Points that may show something large behind the element: the edges of everything around it.
fn candidates(
    page: &Page,
    element: &Element,
    point: Point,
    limits: Limits,
) -> Result<Vec<Point>, Stop> {
    const LEVELS: usize = 6;
    let mut points = vec![(page.frame.x + 1.0, page.frame.y + 1.0)];
    let mut next = Some(element.clone());
    for level in 0..LEVELS {
        let Some(element) = next else { break };
        let look = Look::at(&element, limits)?;
        if let Some(frame) = look.frame {
            // Outside of the element, and just inside of what is around it.
            let inset = if level == 0 { -2.0 } else { 1.0 };
            points.extend([
                (frame.x + inset, point.1),
                (frame.right() - inset, point.1),
                (point.0, frame.y + inset),
                (point.0, frame.bottom() - inset),
            ]);
        }
        next = look.parent;
    }
    points.retain(|point| holds(&page.frame, *point));
    Ok(points)
}

fn at(page: &Page, (x, y): Point, limits: Limits) -> Result<Option<Element>, Stop> {
    page.app.at(x, y, limits)
}

/// What showed at a point inside of an element.
enum Shown {
    /// The element, or a part of it, such as the text in a field.
    Itself,
    /// A link or button around it. Chromium gives that for some of the text in them.
    Control(Element),
}

fn shown(found: Element, element: &Element, limits: Limits) -> Result<Option<Shown>, Stop> {
    if is_in(&found, element, limits)? {
        return Ok(Some(Shown::Itself));
    }
    let is_around = Look::at(&found, limits)?.is_control && is_in(element, &found, limits)?;
    Ok(is_around.then_some(Shown::Control(found)))
}

/// Whether an element is another one or a part of it.
fn is_in(element: &Element, outer: &Element, limits: Limits) -> Result<bool, Stop> {
    const LEVELS: usize = 8;
    let mut next = Some(element.clone());
    for _ in 0..LEVELS {
        let Some(element) = next else { break };
        if element == *outer {
            return Ok(true);
        }
        next = Look::at(&element, limits)?.parent;
    }
    Ok(false)
}

struct Look {
    is_control: bool,
    frame: Option<Rect>,
    /// Where it is when it has no width or height there.
    nowhere: Option<Rect>,
    parent: Option<Element>,
}

impl Look {
    fn at(element: &Element, limits: Limits) -> Result<Self, Stop> {
        static NAMES: LazyLock<Names> =
            LazyLock::new(|| Names::new(&["AXRole", "AXPosition", "AXSize", "AXParent"]));
        let values = element.get_all(&NAMES, limits)?;
        Ok(Self {
            is_control: matches!(
                values.text(0)?.as_deref(),
                Some("AXButton" | "AXCheckBox" | "AXLink" | "AXPopUpButton" | "AXRadioButton")
            ),
            frame: values.frame(1, 2),
            nowhere: values.nowhere(1, 2),
            parent: values.element(3),
        })
    }
}

/// Points just inside of each side.
fn sides(frame: &Rect) -> [Point; 4] {
    let (x, y) = part_of(frame, 0.5);
    let (across, down) = (EDGE.min(frame.w / 2.0), EDGE.min(frame.h / 2.0));
    [
        (frame.x + across, y),
        (frame.right() - across, y),
        (x, frame.y + down),
        (x, frame.bottom() - down),
    ]
}

/// The point at this part of the width and height.
fn part_of(rect: &Rect, part: f64) -> Point {
    (rect.x + part * rect.w, rect.y + part * rect.h)
}

fn holds(rect: &Rect, (x, y): Point) -> bool {
    (rect.x..rect.right()).contains(&x) && (rect.y..rect.bottom()).contains(&y)
}
