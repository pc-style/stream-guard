//! Checks where the text of a Chromium page really is.
//!
//! `linux/page.rs` says what Chromium gets wrong about text that a page moves, and why asking what
//! is at a point helps. Here nothing says right away what was painted, only the captured pictures a
//! little later. So the page is asked about that before each reading. Each secret is confirmed when it is
//! located, unless nothing was painted there since the last time.

use std::{
    collections::HashMap,
    iter, mem,
    rc::Rc,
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
use crate::scrolled::{
    self, NEXT, Places, can_have_scrolled_under, closest_to, has_scrolled_under, next_to,
    that_stayed,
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

/// How long a text can go without the page confirming where it is, as while that scrolls fast. In
/// more than that, someone can pick up a row of a list and scroll its old place under a bar.
const UNCONFIRMED: Duration = Duration::from_millis(500);

/// How long to remember a text that no reading comes across anymore.
const FORGET: Duration = Duration::from_secs(5);

/// How far from its edge a button or field shows itself, in points.
const EDGE: f64 = 3.0;

/// Which part of its first and last letter to ask about to confirm a text.
const FIRST: f64 = 0.25;
const LAST: f64 = 0.75;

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
    let apart = (apart * WIDER.sqrt(), apart / WIDER.sqrt());
    let mut points = spread(&areas, front, apart, round);
    ask(page, &mut points, longest, limits);
}

/// Points that are evenly spread over some areas, others in each `round`. Leaves out what is behind
/// the windows in `front`.
fn spread(areas: &[Rect], front: &[Rect], (across, down): (f64, f64), round: u32) -> Vec<Point> {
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
    // Not one row after the other, because the time may only be enough for some of them.
    let rounds = (0..STEPS).flat_map(|step| points.iter().skip(step).step_by(STEPS));
    rounds.copied().collect()
}

/// Asks what is at these points, only for the effect that has on the page. Leaves those that there
/// was no time for.
fn ask(page: &Page, points: &mut Vec<Point>, longest: Duration, limits: Limits) {
    if points.is_empty() {
        return;
    }
    let started = Instant::now();
    let is_asked = |point: &&Point| {
        // An app that doesn't answer is noticed when it is read.
        started.elapsed() < longest && at(page, **point, limits).is_ok()
    };
    let asked = points.iter().take_while(is_asked).count();
    points.drain(..asked);
    thread::sleep(ANSWER);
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
    /// Where all texts in the pages of each window are, in this reading.
    places: HashMap<u32, Rc<Places<Element>>>,
    /// The same in the reading before.
    places_before: HashMap<u32, Rc<Places<Element>>>,
    /// The texts that the page itself has said the place of.
    found: HashMap<Element, Found>,
    /// Those that are behind another part of the page, such as a bar at the top.
    behind: HashMap<Element, Behind>,
    /// How many times to ask again when the page confirms something, because that can be the answer to
    /// an older question.
    again: u32,
    /// The number of this reading, and what was painted since the one before it.
    round: u32,
    painted: Option<Vec<Rect>>,
}

struct Found {
    /// When the page last confirmed its place, also behind something.
    confirmed: Instant,
    window: u32,
    /// Where all texts in the window were in the last reading that has this one where the page
    /// confirmed all of it.
    places: Rc<Places<Element>>,
}

/// The search for a text that is behind something, over several readings.
struct Behind {
    /// Where Chromium has the text, and what is in front of its last letter there.
    place: Rect,
    last: Option<Rect>,
    /// The points in the page that weren't asked about since something was last painted there.
    left: Vec<Point>,
    /// The last reading that went on with it.
    round: u32,
}

/// Something else than a text that shows at one of its ends.
struct InFront {
    shown: Element,
    point: Point,
    is_last: bool,
    /// A point where the text does show, at its other end.
    there: Option<Point>,
}

/// What the page confirmed about the place of something.
enum Seen {
    /// A text shows there at both ends.
    Whole,
    /// Something is in front of a text. All of it is in one of these areas.
    Within(Vec<Rect>),
    /// A link or button shows there.
    Control,
}

struct Confirmed {
    place: Rect,
    seen: Seen,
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
    pub(super) fn start_reading(&mut self, painted: Option<&[Rect]>) {
        let is_painted = |area: &Rect| {
            painted.is_none_or(|parts| parts.iter().any(|part| part.intersection(area).is_some()))
        };
        self.confirmed
            .retain(|_, known| !known.watched.iter().any(is_painted));

        self.hidden.start_reading(Instant::now());
        self.found.retain(|element, text| {
            // Nobody picks it up while it is out of view.
            let places = self.places.get(&text.window);
            let is_away = places.is_some_and(|places| !places.contains_key(element));
            text.confirmed.elapsed() < if is_away { FORGET } else { UNCONFIRMED }
        });
        // One that wasn't looked for in the last reading can have gone anywhere since.
        let last = self.round;
        self.behind.retain(|_, search| search.round == last);
        self.places_before = mem::take(&mut self.places);
        self.again = 2;
        self.round = last.wrapping_add(1);
        self.painted = painted.map(<[Rect]>::to_vec);
    }

    /// Takes note of what this reading says about the texts in the pages of a window.
    pub(super) fn note_places(&mut self, window: u32, pieces: &[Piece]) {
        let places = pieces.iter().filter_map(|piece| {
            let page = piece.page.as_ref()?.frame;
            let place = piece.whole?.moved(-page.x, -page.y);
            Some((piece.element.clone(), place))
        });
        self.places.insert(window, Rc::new(places.collect()));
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
            self.keep_found(&piece.element);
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

    fn remember(
        &mut self,
        page: &Page,
        element: &Element,
        (place, seen): (Rect, Seen),
        front: Front,
    ) {
        let is_behind = self.behind.contains_key(element);
        // The picture of a letter can reach over its edge.
        const REACH: f64 = 2.0;
        let mut known = Confirmed {
            place,
            seen,
            front: Vec::new(),
            watched: vec![place.inflated(REACH)],
        };
        // The page may have moved it anywhere in there, and only showed one end of it.
        if let Seen::Within(areas) = &known.seen {
            known.watched.extend(areas);
        }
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
        let check = self.check(page, piece, places, front, limits);
        if check != Check::Lost {
            self.keep_found(&piece.element);
        }
        check
    }

    fn check(
        &mut self,
        page: &Page,
        piece: &mut Piece,
        places: &[Rect],
        front: Front,
        limits: Limits,
    ) -> Check {
        if let Some(search) = self.behind.get_mut(&piece.element) {
            search.round = self.round;
        }
        // Text without a place of its own is covered with everything around it.
        if piece.whole.is_none() {
            return Check::There;
        }
        if self.is_confirmed(&piece.element, &piece.frame, front) {
            if matches!(self.confirmed[&piece.element].seen, Seen::Whole) {
                self.note_found(page, piece, front, limits);
            }
            return Check::There;
        }
        let is_text = piece.is_text && !places.is_empty();
        let corner = (piece.frame.x, piece.frame.y);
        let (mut there, mut has_ends) = (None, [true; 2]);
        for side in 0..if is_text { 2 } else { 4 } {
            let mut tries = 0;
            loop {
                let shows = |piece: &Piece, point: &Point| {
                    holds(&page.frame, *point)
                        && holds(&piece.frame, *point)
                        && front.lets_ask(page, *point, limits)
                };
                let point = if is_text {
                    // A text that moved by less than its length still shows at one of its ends, but
                    // not at the other. Where an end is out of view, that of the part has to do.
                    let part = if side == 0 { FIRST } else { LAST };
                    let end = |piece: &Piece| {
                        let point = piece.end(side == 1, limits).map(|end| part_of(&end, part));
                        point.filter(|point| shows(piece, point))
                    };
                    let mut point = end(piece);
                    // The page can have scrolled since the text was read.
                    if point.is_none() && piece.follow(limits) == Now::Moved {
                        point = end(piece);
                    }
                    has_ends[side] = point.is_some();
                    let of_part = if side == 0 {
                        places.first()
                    } else {
                        places.last()
                    };
                    let moved = (piece.frame.x - corner.0, piece.frame.y - corner.1);
                    let of_part = of_part.map(|end| part_of(&end.moved(moved.0, moved.1), part));
                    point.or_else(|| of_part.filter(|point| shows(piece, point)))
                } else {
                    Some(sides(&piece.frame)[side]).filter(|point| shows(piece, point))
                };
                let Some(point) = point else { break };
                let mut other = None;
                match self.shown_at(page, &piece.element, point, limits) {
                    Ok(Some(Shown::Itself)) => {
                        there = Some(point);
                        break;
                    }
                    Ok(Some(Shown::Other(shown))) => other = Some(shown),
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
                        if check == Check::There && has_ends == [true; 2] {
                            self.note_found(page, piece, front, limits);
                            self.remember(page, &piece.element, (piece.frame, Seen::Whole), front);
                        }
                        return check;
                    }
                    _ => {}
                }
                tries += 1;
                match notices(page, point, tries, limits, || piece.follow(limits)) {
                    Now::Moved => {}
                    Now::Away => return Check::Away,
                    Now::Same if is_text && let Some(shown) = other => {
                        let other = InFront {
                            shown,
                            point,
                            is_last: side == 1,
                            there,
                        };
                        let Some(areas) = self.behind(page, piece, other, front, limits) else {
                            return Check::Lost;
                        };
                        let seen = Seen::Within(areas);
                        self.remember(page, &piece.element, (piece.frame, seen), front);
                        return Check::There;
                    }
                    Now::Same | Now::Unknown => return Check::Lost,
                }
            }
        }
        if there.is_some() && has_ends == [true; 2] {
            self.note_found(page, piece, front, limits);
            self.remember(page, &piece.element, (piece.frame, Seen::Whole), front);
        }
        // Behind such a window the page can't say anything about it, so Chromium has to be right.
        let is_behind = || front.floating.iter().any(|w| w.holds(&piece.frame));
        if there.is_some() || is_behind() {
            Check::There
        } else {
            Check::Lost
        }
    }

    /// Where all of a confirmed text is, when that isn't exactly where Chromium says.
    pub(super) fn can_be_in(&self, element: &Element) -> &[Rect] {
        match self.confirmed.get(element).map(|known| &known.seen) {
            Some(Seen::Within(areas)) => areas,
            _ => &[],
        }
    }

    /// Whether an earlier reading has the text where the page confirmed it.
    pub(super) fn knows(&self, element: &Element) -> bool {
        self.found.contains_key(element)
    }

    fn keep_found(&mut self, element: &Element) {
        if let Some(text) = self.found.get_mut(element) {
            text.confirmed = Instant::now();
        }
    }

    fn note_found(&mut self, page: &Page, piece: &Piece, front: Front, limits: Limits) {
        self.behind.remove(&piece.element);
        let Some(places) = self.places.get(&front.window) else {
            return;
        };
        let places = if piece.trail.is_empty() {
            places.clone()
        } else {
            let before = self.places_before.get(&front.window);
            let stayed = before.map(|before| that_stayed(before, places));
            let stayed = stayed.filter(|stayed| !stayed.is_empty());
            let places = stayed.and_then(|stayed| moving(page, piece, stayed, places, limits));
            let Some(places) = places else { return };
            Rc::new(places)
        };
        let found = Found {
            confirmed: Instant::now(),
            window: front.window,
            places,
        };
        self.found.insert(piece.element.clone(), found);
    }

    /// Checks a text when something else shows at one of its ends. Returns the areas that it can be
    /// in, or `None` when that is anywhere.
    ///
    /// When the page shows the text itself at its other end, it is near there, whatever is in front
    /// of the rest of it. Something can slide off a text that no reading saw before, and nothing else
    /// says where that is.
    fn behind(
        &mut self,
        page: &Page,
        piece: &mut Piece,
        other: InFront,
        front: Front,
        limits: Limits,
    ) -> Option<Vec<Rect>> {
        let asked = other.point;
        let mut shows = None;
        if let Some(areas) = self.behind_bar(page, piece, other, front, limits, &mut shows) {
            return Some(areas);
        }
        // Once more, because the page can have moved it meanwhile.
        let point = shows?;
        let shown = self.shown_at(page, &piece.element, point, limits);
        if !matches!(shown, Ok(Some(Shown::Itself))) {
            return None;
        }
        let area = scrolled::around(point, &piece.whole?).intersection(&page.frame)?;
        let now = notices(page, asked, 0, limits, || piece.follow(limits));
        (now == Now::Same).then(|| vec![area])
    }

    /// The same for a text that the page has scrolled under another part of itself, such as a bar at
    /// the top. Then the text shows nowhere else in the page. `shows` becomes the point where the
    /// page shows the text, if it does at one end.
    fn behind_bar(
        &mut self,
        page: &Page,
        piece: &mut Piece,
        other: InFront,
        front: Front,
        limits: Limits,
        shows: &mut Option<Point>,
    ) -> Option<Vec<Rect>> {
        *shows = other.there;
        let before = self.behind.remove(&piece.element);
        let around = around(&piece.element, limits).ok()?;
        let bar = self.bar_over(page, piece, &around, other.shown, limits)?;
        let mut there = other.there;
        let last = before.as_ref().filter(|before| before.place == piece.frame);
        let mut last = last.and_then(|before| before.last);
        // The first letter was asked about before the last one.
        if !other.is_last && last.is_none() {
            let end = piece.end(true, limits).map(|end| part_of(&end, LAST));
            let end = end.filter(|&point| {
                holds(&page.frame, point)
                    && holds(&piece.frame, point)
                    && front.lets_ask(page, point, limits)
            });
            let shown = end.map(|end| self.shown_at(page, &piece.element, end, limits));
            match shown {
                Some(Ok(Some(Shown::Itself))) => {
                    there = end;
                    *shows = end;
                }
                Some(Ok(Some(Shown::Other(shown)))) => {
                    last = Some(self.bar_over(page, piece, &around, shown, limits)?);
                }
                Some(_) => return None,
                None => {}
            }
        }
        let found = self.found.get(&piece.element)?;
        let now = self.places.get(&front.window)?;
        let bars = || iter::once(bar).chain(last);
        let mut inside = bars().map(|bar| bar.moved(-page.frame.x, -page.frame.y));
        let (text, then) = (&piece.element, &found.places);
        if !inside
            .clone()
            .all(|bar| has_scrolled_under(text, &bar, then, now))
        {
            if piece.trail.is_empty()
                && !inside.all(|bar| can_have_scrolled_under(text, &bar, then, now))
            {
                self.found.remove(&piece.element);
            }
            return None;
        }
        let bar = bars().fold(bar, |all, bar| all.hull(&bar));
        let areas = match there {
            Some(point) => vec![scrolled::around(point, &piece.whole?).intersection(&page.frame)?],
            None => scrolled::behind(&bar, &page.frame),
        };
        let (then, now) = (then.clone(), now.clone());
        if !self.shows_next_to(page, text, &bar, (&then, &now), front, limits) {
            return None;
        }
        // The search can take several readings.
        self.keep_found(&piece.element);
        let mut is_searched = true;
        if there.is_none() {
            let before = before.map(|before| before.left);
            let mut left = self.to_search(page, piece, before, front, limits);
            if !left.is_empty() {
                self.again = 2;
            }
            ask(page, &mut left, SEARCH.1, limits);
            is_searched = left.is_empty();
            let search = Behind {
                place: piece.frame,
                last,
                left,
                round: self.round,
            };
            self.behind.insert(piece.element.clone(), search);
            // This waits until the page has answered all of those.
            let answer = self.answer_at(page, &piece.element, other.point, limits);
            if !matches!(answer, Ok(Some(_))) {
                return None;
            }
        }
        // By now Chromium knows where the text is, if the page found it.
        let now = notices(page, other.point, 0, limits, || piece.follow(limits));
        (now == Now::Same && is_searched).then_some(areas)
    }

    /// The [`bar`] that shows at one end of a text. When the page shows none there, the text has left
    /// that place.
    fn bar_over(
        &mut self,
        page: &Page,
        piece: &Piece,
        around: &[Element],
        shown: Element,
        limits: Limits,
    ) -> Option<Rect> {
        let bar = bar(page, around, shown, limits).ok()?;
        // What shows there says nothing about a text that has moved since it was read.
        if bar.is_none() && piece.trail.is_empty() {
            self.found.remove(&piece.element);
        }
        bar
    }

    /// Whether the page confirms the texts closest to one that is behind `bar`, of those that scrolled
    /// along. When something else shows there, the page may let the mouse through them, and then also
    /// through the text.
    fn shows_next_to(
        &mut self,
        page: &Page,
        text: &Element,
        bar: &Rect,
        (then, now): (&Places<Element>, &Places<Element>),
        front: Front,
        limits: Limits,
    ) -> bool {
        let (x, y) = (page.frame.x, page.frame.y);
        let (bar, view) = (bar.moved(-x, -y), page.frame.moved(-x, -y));
        let next = next_to(text, &bar, &view, then, now).into_iter();
        let mut is_next = false;
        for (next, letter) in next.take(NEXT) {
            // A text that goes on in a second line can begin further to the right than its box. The
            // space before a word has no width at the end of a line.
            let first = (0..2).find_map(|at| {
                let first = next.bounds(at, at + 1, limits).ok().flatten();
                first.filter(Rect::is_usable)
            });
            let point = part_of(&first.unwrap_or(letter.moved(x, y)), 0.5);
            if !front.lets_ask(page, point, limits) {
                continue;
            }
            // A link or button around it says nothing about the text in it.
            if !matches!(
                self.shown_at(page, next, point, limits),
                Ok(Some(Shown::Itself))
            ) {
                return false;
            }
            is_next = true;
        }
        is_next
    }

    /// The points to ask about to find a text wherever it shows. `before` holds those that are left
    /// from the last reading.
    fn to_search(
        &self,
        page: &Page,
        piece: &Piece,
        before: Option<Vec<Point>>,
        front: Front,
        limits: Limits,
    ) -> Vec<Point> {
        /// Less than the size of the text, because a part of it can be behind something.
        const PART: (f64, f64) = (0.8, 0.4);
        let size = piece.whole.unwrap_or(piece.frame);
        let line = piece.end(false, limits).map_or(size.h, |end| end.h);
        let apart = (size.w.min(page.frame.w) * PART.0, line * PART.1);
        let apart = (apart.0.max(APART.0), apart.1.max(4.0));
        let whole = [page.frame];
        let areas = match (&self.painted, &before) {
            (Some(painted), Some(_)) => painted,
            _ => &whole[..],
        };
        let areas = areas.iter().filter_map(|a| a.intersection(&page.frame));
        let areas: Vec<Rect> = areas.collect();
        let mut points = spread(&areas, front.all, apart, self.round);
        let is_left = |&point: &Point| {
            holds(&page.frame, point)
                && !areas.iter().chain(front.all).any(|area| holds(area, point))
        };
        points.extend(before.into_iter().flatten().filter(is_left));
        points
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
        self.remember(page, control, (frame, Seen::Control), front);
        Ok(Check::There)
    }

    /// What the page itself says about a point inside of an element.
    fn shown_at(
        &mut self,
        page: &Page,
        element: &Element,
        point: Point,
        limits: Limits,
    ) -> Result<Option<Shown>, Stop> {
        loop {
            let found = self.answer_at(page, element, point, limits)?;
            let shown = found
                .map(|found| shown(found, element, limits))
                .transpose()?;
            let is_there = matches!(shown, Some(Shown::Itself | Shown::Control(_)));
            if !is_there || self.again == 0 {
                return Ok(shown);
            }
            // An old answer can pass for the one to a mark, and then a late one for what shows here.
            // The page answers in order, so that can't happen time and again.
            self.again -= 1;
        }
    }

    /// What the page itself says is at a point inside of an element. When the page is slow, that can
    /// be a late answer.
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
            if mark.shown == *element
                || !holds(&mark.frame, point)
                || !holds(&page.frame, mark.point)
            {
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
    /// Something else.
    Other(Element),
    /// The element, or a part of it, such as the text in a field.
    Itself,
    /// A link or button around it. Chromium gives that for some of the text in them.
    Control(Element),
}

fn shown(found: Element, element: &Element, limits: Limits) -> Result<Shown, Stop> {
    if is_in(&found, element, limits)? {
        return Ok(Shown::Itself);
    }
    let is_around = Look::at(&found, limits)?.is_control && is_in(element, &found, limits)?;
    Ok(if is_around {
        Shown::Control(found)
    } else {
        Shown::Other(found)
    })
}

/// Where a confirmed text of a page that moves is, together with the closest others in `places`. That
/// reading has every text where it was at another moment. `stayed` holds those that don't move.
fn moving(
    page: &Page,
    piece: &Piece,
    mut stayed: Places<Element>,
    places: &Places<Element>,
    limits: Limits,
) -> Option<Places<Element>> {
    let place = |element: &Element| {
        let frame = Look::at(element, limits).ok()?.frame?;
        Some(frame.moved(-page.frame.x, -page.frame.y))
    };
    let before = place(&piece.element)?;
    let others = closest_to(&piece.element, places).into_iter();
    let others: Vec<_> = others.filter_map(|of| Some((place(&of)?, of))).collect();
    stayed.extend(others.into_iter().map(|(place, of)| (of, place)));
    stayed.insert(piece.element.clone(), before);
    // Otherwise it has moved on meanwhile, and nobody knows which of the others did.
    (place(&piece.element)? == before).then_some(stayed)
}

/// Everything an element is in.
fn around(element: &Element, limits: Limits) -> Result<Vec<Element>, Stop> {
    const DEEPEST: usize = 256;
    let mut around = Vec::new();
    let mut next = Look::at(element, limits)?.parent;
    while let Some(element) = next.filter(|_| around.len() < DEEPEST) {
        next = Look::at(&element, limits)?.parent;
        around.push(element);
    }
    Ok(around)
}

/// The place of the part of the page that `shown` is in and a text isn't. `around` is everything the
/// text is in. `None` when that holds what is shown, because then the text itself has gone, and when
/// it is so large that no search would find the text.
fn bar(
    page: &Page,
    around: &[Element],
    mut shown: Element,
    limits: Limits,
) -> Result<Option<Rect>, Stop> {
    let mut bar: Option<Rect> = None;
    while !around.contains(&shown) {
        let look = Look::at(&shown, limits)?;
        bar = look.frame.into_iter().chain(bar).reduce(|a, b| a.hull(&b));
        if bar.is_some_and(|bar| bar.w * bar.h > page.frame.w * page.frame.h / 2.0) {
            return Ok(None);
        }
        let Some(parent) = look.parent else {
            return Ok(None);
        };
        shown = parent;
    }
    Ok(bar)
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
