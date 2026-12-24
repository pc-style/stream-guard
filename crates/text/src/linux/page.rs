//! Checks where the text of a Chromium page really is.
//!
//! When a page moves something with a CSS `transform` alone, Chromium draws it in the new place but
//! goes on reporting the old one, for as long as nothing else happens to it. Asking what is at a
//! point helps in two ways:
//!
//! - The page looks at its real layout, and reports the place of what it finds there again, but not
//!   of what that is in. So asking at many points finds what has moved, unless its contents fill it.
//! - The page's answer comes later. Until then Chromium gives its last answer, when the point is
//!   inside of that, and otherwise a guess from the places it knows, which proves nothing. So the
//!   way to learn what is at a text is to ask at a point known to show something large behind it,
//!   wait until Chromium gives that for the text as well, and then wait for the text's own answer.
//!
//! That takes 10 to 20 ms per text. A text that was confirmed stays where it is for as long as the X
//! server says that nothing was painted there. Otherwise it can be recognised by its pixels.

use std::{
    collections::{HashMap, HashSet},
    iter, mem,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use async_io::Timer;
use futures_util::future::{join, join_all, join3};
use pii_guard_core::Rect;

use super::{
    app::{self, Contents, Piece},
    bus::{ACCESSIBLE, Bus, COMPONENT, Element, Failure, Reference},
    look::{self, Picture},
    role,
    windows::{Desktop, Shown},
};
use crate::{
    painted::Painted,
    scrolled::{
        self, NEXT, Places, can_have_scrolled_under, closest_to, has_scrolled_under, next_to,
        that_stayed,
    },
};

/// How many points to ask at when something was painted, and how far apart they may be. Each takes
/// about 0.1 ms, or more on a busy computer, and what shows for a moment is missed when readings
/// take long. The next reading asks at others.
const POINTS: f64 = 50.0;
const APART: (f64, f64) = (12.0, 160.0);

/// How many times as many to ask at when something has to be found.
const MORE: f64 = 6.0;

/// How many times further apart they are across than down. Lines of text are wide and low.
const WIDER: f64 = 8.0;

/// How long the page takes to answer when it isn't busy.
const ANSWER: Duration = Duration::from_millis(3);

/// How long to wait for the text's own answer.
const PATIENCE: Duration = Duration::from_millis(25);

/// For how long the page has to go on confirming a text that wasn't where Chromium said. While the
/// page is slow, an old answer can pass for that once.
const DOUBT: Duration = Duration::from_millis(200);

/// How far a text may be seen from where Chromium had it.
const SLACK: f64 = 2.0;

/// How often to look again for a text that moves while it is being located.
const ATTEMPTS: usize = 2;

/// How many times to look everywhere in the page for a text that isn't where Chromium says.
const TRIES: u32 = 4;

/// What a text looks like counts as known when it was the same twice, this long apart. The screen
/// can show the page as it was a moment ago.
const SURE_AFTER: Duration = Duration::from_millis(200);

/// How long the page has to go on confirming a new text, or one that wasn't where Chromium said,
/// before what shows there counts as what it looks like. A wrong answer can make the page seem to
/// confirm it behind something else, and then nothing gets painted there when it moves away.
const PROVEN_AFTER: Duration = Duration::from_secs(1);

/// How long a text that turns up may have come from the side after another one did.
const SLIDE: Duration = Duration::from_millis(500);

/// How often to confirm where a text behind another window is, and how long to do so per reading.
const AGAIN: Duration = Duration::from_secs(1);
const CONFIRM_WITHIN: Duration = Duration::from_millis(50);

/// How long a text can go without a reading that looks for it, as when one runs out of time. In more
/// than that, someone can pick up a row of a list and scroll its old place under a bar.
const UNWATCHED: Duration = Duration::from_millis(500);

/// How long to remember a text nobody asks for.
const FORGET: Duration = Duration::from_secs(5);

/// The largest part of a field to compare, in pixels.
const LARGEST_LOOK: (f64, f64) = (400.0, 60.0);

/// The least room a letter needs, in square pixels.
const SMALLEST_LETTER: f64 = 40.0;

/// How far from its edge something shows itself and neither its border nor its text, in pixels.
const EDGE: f64 = 3.0;

type Point = (i32, i32);

/// A web page, or a page inside another one.
#[derive(Clone)]
pub(super) struct Document {
    pub element: Element,
    /// In the units Chromium reports, like all places in this file unless they say otherwise.
    pub frame: Rect,
}

/// The pages in one window, and what is known about their texts.
#[derive(Default)]
pub(super) struct Pages {
    documents: Vec<Document>,
    /// Where the window is.
    origin: (f64, f64),
    /// Its element, and where Chromium said it was when the latest reading began.
    window: Option<(Element, Rect)>,
    /// Points that show something large, and what that is.
    marks: Vec<Mark>,
    texts: HashMap<Element, Known>,
    /// The parts of texts that a caller asked for in the reading before, and in this one.
    secrets: [HashSet<(Element, Span)>; 2],
    /// What was located during this reading already.
    located: HashMap<(Element, Span), Vec<Rect>>,
    /// Where in the window those texts begin, in the reading before and in this one.
    starts: [HashMap<(Element, Span), (f64, f64)>; 2],
    /// Where in the window all texts of the latest reading are.
    places: Rc<Places<Element>>,
    /// The same for the reading before.
    places_before: Rc<Places<Element>>,
    /// Those that stayed in their place since the reading before, when others moved.
    stayed: Places<Element>,
    /// When one of them moved sideways last, where to, and how far to the right.
    slid: Option<(Instant, Rect, f64)>,
    /// How long this reading took to confirm places.
    confirming: Duration,
    /// Whether something wasn't where it was said to be, and hasn't been found.
    lost: bool,
    /// How many times to ask again when the page confirms something, because that can be the answer to
    /// an older question.
    again: u32,
    /// Whether the whole window is covered in this reading because of that.
    is_covered: bool,
    /// Where in this reading the texts can be that are behind another part of the page.
    pub(super) vague: Vec<Rect>,
    /// The parts of the window that the pages have to be asked about.
    painted: Painted,
    /// Counts the rounds of points, so that each uses others.
    round: u32,
}

#[derive(Clone)]
struct Mark {
    point: Point,
    shown: Element,
    frame: Rect,
}

/// What can be over a text where Chromium says it is.
enum Over {
    /// A part of the page that it was scrolled under. When the text isn't anywhere else either, it
    /// is somewhere in these areas.
    Bar(Vec<Rect>),
    /// Nothing that it can have scrolled under. So the page has moved it, or lets the mouse through.
    Nothing,
}

/// What the page shows of a text.
enum Parts {
    /// Both ends, so all of it is there.
    Ends,
    Some,
}

struct Known {
    /// Everything it is in, up to the innermost page. `None` for Chromium's own buttons and
    /// fields.
    inside: Option<Vec<Element>>,
    /// What parts of it look like, by start and length.
    looks: HashMap<Span, Look>,
    /// How many times in a row it wasn't where Chromium said, and when that was last.
    misses: (u32, Option<Instant>),
    /// Whether the page itself has said where all of it is.
    is_confirmed: bool,
    /// Whether it wasn't where Chromium said. Then the page has to confirm it for a while, and
    /// `shown_since` is when it began to.
    is_doubtful: bool,
    shown_since: Option<Instant>,
    /// The same for both its ends.
    whole_since: Option<Instant>,
    /// Where all texts in the window were in the last reading that has it in such a place.
    found: Option<Rc<Places<Element>>>,
    /// When a reading last looked for it.
    watched: Instant,
    /// Whether it was seen where Chromium didn't have it, and the page hasn't confirmed both its ends
    /// for a while since. Then the page may have moved it, and what was found before says nothing
    /// about where it is.
    is_apart: bool,
    /// Whether it is behind another part of the page, such as a bar at the top.
    is_behind: bool,
    /// Whether nothing has proven what it looks like since it was first seen, or since it wasn't
    /// where Chromium said.
    needs_proof: bool,
    used: Instant,
}

impl Known {
    fn new(inside: Option<Vec<Element>>, now: Instant) -> Self {
        Self {
            inside,
            looks: HashMap::new(),
            misses: (0, None),
            is_confirmed: false,
            is_doubtful: false,
            shown_since: None,
            whole_since: None,
            found: None,
            watched: now,
            is_apart: false,
            is_behind: false,
            needs_proof: true,
            used: now,
        }
    }

    fn forget_found(&mut self) {
        (self.is_confirmed, self.found) = (false, None);
        self.confirm(None, Instant::now());
    }

    /// Takes note of what the page has of it where Chromium says. Returns whether that is certain.
    fn confirm(&mut self, shown: Option<Parts>, now: Instant) -> bool {
        if !matches!(shown, Some(Parts::Ends)) {
            self.whole_since = None;
        } else if now - *self.whole_since.get_or_insert(now) >= DOUBT {
            self.is_apart = false;
        }
        if shown.is_none() {
            (self.is_doubtful, self.shown_since) = (true, None);
            self.lose();
            return false;
        }
        let since = *self.shown_since.get_or_insert(now);
        self.is_doubtful &= now - since < DOUBT;
        !self.is_doubtful
    }

    /// Takes note that it isn't where Chromium says. What it looked like since then proves nothing.
    fn lose(&mut self) {
        self.needs_proof = true;
        self.looks.retain(|_, look| look.is_proven);
    }

    /// Takes note of what a part of it looks like where the page has just confirmed it. When it is
    /// new or was lost, that only counts once it shows the same picture as before, or the page has
    /// gone on confirming it for a while.
    fn learn(&mut self, part: Span, mut look: Look) {
        let before = self.looks.get(&part);
        let same = before.filter(|before| before.pictures == look.pictures);
        // Without a picture, or with one in which nothing shows, nothing looks as before.
        let as_before = same.filter(|before| before.is_proven && look.is_clear());
        let lasts = same.filter(|before| !self.needs_proof || !before.is_proven);
        look.since = as_before
            .or(lasts)
            .map_or(look.confirmed, |before| before.since);
        look.is_sure = look.is_clear() && look.confirmed - look.since >= SURE_AFTER;
        look.is_proven =
            !self.needs_proof || as_before.is_some() || look.confirmed - look.since >= PROVEN_AFTER;
        self.needs_proof &= !look.is_proven;
        self.looks.insert(part, look);
    }
}

/// Where a part of a text starts, and its length.
type Span = (usize, usize);

/// What showed where a text was confirmed to be.
struct Look {
    /// In the window, in screen pixels.
    places: Vec<Rect>,
    /// `None` when another window was in front, or when it didn't stay the same.
    pictures: Option<Vec<Picture>>,
    /// Whether nothing was painted there since. Then the text can't have moved.
    is_untouched: bool,
    confirmed: Instant,
    since: Instant,
    is_sure: bool,
    /// Whether it is certainly what the text looks like. Only then can it vouch for where the text is.
    is_proven: bool,
    used: Instant,
}

impl Look {
    /// Whether it can be told apart from an empty place.
    fn is_clear(&self) -> bool {
        let pictures = self.pictures.as_ref();
        pictures.is_some_and(|all| all.iter().all(Picture::is_clear))
    }
}

/// A part of a piece to look for.
struct Part<'a> {
    piece: &'a Piece,
    range: Range<usize>,
}

impl Pages {
    /// Takes over what a new reading says about the pages in the window.
    pub fn update(&mut self, window: &Rect, contents: &mut Contents) {
        self.documents = mem::take(&mut contents.documents);
        self.origin = contents.origin;
        self.window = contents.window.take();
        let page = self.page().unwrap_or_default();
        let is_in_page = |piece: &&Piece| {
            let place = piece.placement.undone(&piece.frame);
            page.intersection(&place).is_some()
        };
        let mut places = Places::new();
        for piece in contents.pieces.iter().filter(is_in_page) {
            let now = piece.frame.moved(-window.x, -window.y);
            let before = self.places.get(&piece.element);
            let shift = before.and_then(|before| sideways((before.x, before.y), (now.x, now.y)));
            if let Some(shift) = shift {
                self.slid = Some((Instant::now(), piece.frame, shift));
            }
            places.insert(piece.element.clone(), now);
        }
        self.stayed = that_stayed(&self.places, &places);
        self.places_before = mem::replace(&mut self.places, Rc::new(places));
        self.texts.retain(|_, text| {
            text.looks.retain(|_, look| look.used.elapsed() < FORGET);
            text.used.elapsed() < FORGET
        });
    }

    /// Forgets what was only true during the last reading.
    pub fn start_reading(&mut self) {
        for (element, text) in &mut self.texts {
            // Nobody picks it up while it is out of view.
            if text.watched.elapsed() >= UNWATCHED && self.places.contains_key(element) {
                text.forget_found();
            }
        }
        self.again = 2;
        self.is_covered = false;
        self.vague.clear();
        self.confirming = Duration::ZERO;
        self.located.clear();
        self.secrets = [mem::take(&mut self.secrets[1]), HashSet::new()];
        self.starts = [mem::take(&mut self.starts[1]), HashMap::new()];
    }

    /// Has the pages report again what is in the painted parts of the window. Nothing can have
    /// moved elsewhere. This helps the next reading, because waiting for it before this one could
    /// miss what shows for a moment.
    pub async fn refresh(&mut self, bus: &Bus) {
        let painted = self.painted.recent(Instant::now());
        let (x, y) = self.origin;
        let Some(page) = self.page() else {
            return;
        };
        let areas: Vec<Rect> = if self.lost {
            vec![page]
        } else {
            let parts = painted.iter().map(|part| part.moved(x, y));
            parts.filter_map(|part| part.intersection(&page)).collect()
        };
        if areas.is_empty() {
            return;
        }
        let count = if mem::take(&mut self.lost) {
            MORE * POINTS
        } else {
            POINTS
        };
        self.round = self.round.wrapping_add(1);
        let size: f64 = areas.iter().map(|area| area.w * area.h).sum();
        let apart = (size / count).sqrt().clamp(APART.0, APART.1);
        let (across, down) = (apart * WIDER.sqrt(), apart / WIDER.sqrt());
        // The fractions of these multiples fill a square evenly, however many there are.
        let shift = |factor: f64| (f64::from(self.round) * factor).fract();
        let (shift_x, shift_y) = (shift(0.754_877_666), shift(0.569_840_291));
        let grid = |from: f64, to: f64, step: f64, shift: f64| {
            let first = ((from / step - shift).ceil() + shift) * step;
            iter::successors(Some(first), move |at| Some(at + step)).take_while(move |&at| at < to)
        };
        let mut points = Vec::new();
        for area in areas {
            for y in grid(area.y, area.bottom(), down, shift_y) {
                let row = grid(area.x, area.right(), across, shift_x);
                points.extend(row.map(|x| (x as i32, y as i32)));
            }
        }
        // Also when nothing in the grid fits into a small part, because this has the page send all
        // it held back. It sends each answer when it gets the next question.
        points.extend([(page.x as i32 + 1, page.y as i32 + 1); 3]);
        for point in points {
            if let Some(document) = self.document_at(point) {
                let (x, y) = point;
                // When this connection is gone, the next reading says so.
                let _ = bus
                    .tell(document, COMPONENT, "GetAccessibleAtPoint", &(x, y, 0u32))
                    .await;
            }
        }
    }

    /// Asks what is at these points, only for the effect it has on the page, and waits for that.
    async fn ask(&mut self, bus: &Bus, mut points: Vec<Point>) {
        self.again = self.again.max(1);
        // The page sends each answer when it gets the next question.
        points.extend(points.last().copied());
        points.extend(points.last().copied());
        join_all(points.into_iter().map(async |point| {
            if let Some(document) = self.document_at(point) {
                at(bus, document, point).await;
            }
        }))
        .await;
        Timer::after(ANSWER).await;
    }

    /// Where the window shows pages. Those inside of another one are a part of it.
    fn page(&self) -> Option<Rect> {
        let frames = self.documents.iter().map(|document| document.frame);
        frames.reduce(|a, b| a.hull(&b))
    }

    /// The innermost page at a point.
    fn document_at(&self, point: Point) -> Option<&Element> {
        let around = self.documents.iter().filter(|d| contains(&d.frame, point));
        let area = |document: &&Document| document.frame.w * document.frame.h;
        around
            .min_by(|a, b| area(a).total_cmp(&area(b)))
            .map(|document| &document.element)
    }

    /// Everything an element is in, up to the innermost page. `None` when it is in no page, and an
    /// error when nobody can say.
    async fn around(
        &mut self,
        bus: &Bus,
        element: &Element,
    ) -> Result<Option<Vec<Element>>, Failure> {
        const DEEPEST: usize = 256;
        let now = Instant::now();
        if let Some(known) = self.texts.get_mut(element) {
            known.used = now;
            return Ok(known.inside.clone());
        }
        let is_page = |element: &Element| self.documents.iter().any(|d| d.element == *element);
        let mut inside = Vec::new();
        let mut next = parent(bus, element).await?;
        while let Some(above) = next {
            if inside.len() == DEEPEST {
                return Err(Failure::Broken);
            }
            next = if is_page(&above) {
                None
            } else {
                parent(bus, &above).await?
            };
            inside.push(above);
        }
        let inside = inside.last().is_some_and(is_page).then_some(inside);
        self.texts
            .insert(element.clone(), Known::new(inside.clone(), now));
        Ok(inside)
    }

    /// Whether all texts that were located in earlier readings and show in this one can be located
    /// again. A text that can't makes the whole window unreadable for now.
    pub async fn finds_known(
        &mut self,
        bus: &Bus,
        desktop: &Desktop,
        window: &Shown,
        pieces: &[Piece],
    ) -> bool {
        let mut known = Vec::new();
        for piece in pieces {
            let own = self.secrets[0].iter();
            let own = own.filter(|secret| secret.0 == piece.element);
            known.extend(own.cloned().map(|secret| (piece, secret)));
        }
        let mut is_covered = false;
        for (piece, (_, (start, length))) in &known {
            let range = *start..start + length;
            self.locate_once(bus, desktop, window, piece, range).await;
            // The page can move the others as well while one of them is missing.
            is_covered |= mem::take(&mut self.is_covered);
        }
        if is_covered {
            let known = known.into_iter().map(|(_, secret)| secret);
            self.secrets[1].extend(known);
            self.is_covered = true;
        }
        !is_covered
    }

    /// Where a part of a text really is on screen. All of `window` when the page doesn't confirm
    /// what Chromium says.
    pub async fn locate(
        &mut self,
        bus: &Bus,
        desktop: &Desktop,
        window: &Shown,
        piece: &Piece,
        range: Range<usize>,
    ) -> Option<Vec<Rect>> {
        let secret = (piece.element.clone(), (range.start, range.len()));
        self.secrets[1].insert(secret);
        self.locate_once(bus, desktop, window, piece, range).await
    }

    async fn locate_once(
        &mut self,
        bus: &Bus,
        desktop: &Desktop,
        window: &Shown,
        piece: &Piece,
        range: Range<usize>,
    ) -> Option<Vec<Rect>> {
        let done = (piece.element.clone(), (range.start, range.len()));
        if let Some(places) = self.located.get(&done) {
            return Some(places.clone());
        }
        let mut still = self.unmoved(desktop, window, piece, done.1);
        if still.is_some() {
            self.note_found(&piece.element);
        }
        if still.is_none() && self.can_wait(&piece.element, done.1) {
            let range = range.clone();
            let places = Part { piece, range }.places(bus, &window.frame).await;
            still = places.filter(|places| self.was_at(window, &piece.element, done.1, places));
        }
        if let Some(places) = still {
            self.watch(&piece.element);
            if let Some(first) = places.first() {
                let start = corner(first, &window.frame);
                self.starts[1].insert(done.clone(), start);
            }
            self.located.insert(done, places.clone());
            return Some(places);
        }
        let started = Instant::now();
        let mut places = self.locate_now(bus, desktop, window, piece, range).await?;
        self.confirming += started.elapsed();
        if !self.is_covered
            && let Some(shift) = self.unseen_shift(bus, window, piece, &done, &places).await
        {
            // Some animations go a little too far and come back.
            let reach = f64::from(look::REACH);
            for place in &mut places {
                let left = (place.x + shift.min(0.0) - reach).max(window.frame.x);
                let right = (place.right() + shift.max(0.0) + reach).min(window.frame.right());
                (place.x, place.w) = (left, right - left);
            }
        }
        self.located.insert(done, places.clone());
        Some(places)
    }

    /// How far to the right a text may show that moves sideways, as notifications do, before the
    /// next reading or, when this is the first that saw it, since the one before. A caller only
    /// expects that of what scrolls up and down.
    async fn unseen_shift(
        &mut self,
        bus: &Bus,
        window: &Shown,
        piece: &Piece,
        part: &(Element, Span),
        places: &[Rect],
    ) -> Option<f64> {
        let start = corner(places.first()?, &window.frame);
        let before = self.starts[0].get(part).copied();
        self.starts[1].insert(part.clone(), start);
        // It can get faster, or have started a moment ago.
        let ahead = |shift: f64| 3.0 * shift;
        let seen = before.and_then(|before| sideways(before, start));
        if seen.is_some() {
            return seen.map(ahead);
        }
        // Compared with the page, because the window may be moving as well.
        let page = self.texts.get(&piece.element)?.inside.as_ref()?.last()?;
        let page_then = self.documents.iter().find(|d| d.element == *page)?.frame;
        let own = app::extents(bus, &piece.element, false);
        let (page_now, own) = join(app::extents(bus, page, false), own).await;
        let (page_now, own) = (page_now.ok()?, own.ok()?);
        // Only what is inside the window was read.
        let own = own.intersection(&page_now)?;
        let read = piece.placement.undone(&piece.frame);
        let read = read.intersection(&page_then)?;
        let since_read = sideways(corner(&read, &page_then), corner(&own, &page_now));
        if before.is_some() {
            return since_read.map(ahead);
        }
        // It may have been missed while something next to it was seen moving.
        let recent = self.slid.filter(|(at, near, _)| {
            let near = near.inflated(look::REACH.into());
            at.elapsed() < SLIDE && (near.y..near.bottom()).contains(&piece.frame.y)
        });
        let shift = since_read.or(recent.map(|(.., shift)| shift))?;
        // It can have come from outside of the window.
        Some(-shift.signum() * window.frame.w)
    }

    async fn locate_now(
        &mut self,
        bus: &Bus,
        desktop: &Desktop,
        window: &Shown,
        piece: &Piece,
        range: Range<usize>,
    ) -> Option<Vec<Rect>> {
        let key = (range.start, range.len());
        let is_new = !self.texts.contains_key(&piece.element);
        let part = Part { piece, range };
        let inside = match self.around(bus, &piece.element).await {
            Ok(Some(inside)) => inside,
            Ok(None) => {
                // Chromium's own buttons and fields are where they say.
                let places = app::locate(bus, piece, part.range).await;
                return Some(places.unwrap_or_else(|| vec![piece.frame]));
            }
            Err(_) if bus.has_lost(&piece.element).await => return Some(vec![piece.frame]),
            Err(_) => {
                self.is_covered = true;
                return Some(rows(&window.frame));
            }
        };
        if self.is_hopeless(&piece.element) {
            self.is_covered = true;
            return Some(rows(&window.frame));
        }
        // For a text that can't be asked about anymore. If it is gone, it was where it was read when
        // the reading before found it, or when this is the first that saw it.
        let was_found = self.starts[0].contains_key(&(piece.element.clone(), key));
        let last_place = async || {
            if (was_found || is_new) && bus.has_lost(&piece.element).await {
                vec![piece.frame]
            } else {
                rows(&window.frame)
            }
        };
        let Some(mut places) = part.places(bus, &window.frame).await else {
            return Some(last_place().await);
        };
        if !self.is_covered {
            self.watch(&piece.element);
        }
        let mut path: Option<Rect> = None;
        for _ in 0..ATTEMPTS {
            // It was in the page when it was read, so it has just been scrolled out.
            let is_out = places.iter().all(|place| {
                let place = piece.placement.undone(place);
                self.page()
                    .is_some_and(|page| page.intersection(&place).is_none())
            });
            if is_out || self.is_covered {
                return Some(places);
            }
            // A label is recognised by its button, since its own place is not known exactly.
            let seen = if role::is_labelled_beside(piece.role) {
                vec![piece.frame]
            } else {
                places.clone()
            };
            let look = desktop.look(window, &seen);
            let moved = self.moved(
                (desktop, window),
                &piece.element,
                key,
                &seen,
                look.as_deref(),
            );
            if let Some((right, down)) = moved {
                let is_there = (right, down) == (0.0, 0.0);
                let text = self.texts.get(&piece.element);
                let mut is_apart = text.is_some_and(|text| text.is_apart);
                if is_there && is_apart {
                    // The page can have scrolled to where it holds a row that is being dragged.
                    self.confirm(bus, window, &inside, &part, &places).await;
                } else if !is_there && !is_apart {
                    let asked = (&part, &places[..]);
                    is_apart = !self.was_there(bus, window, asked, (right, down)).await;
                }
                if let Some(text) = self.texts.get_mut(&piece.element) {
                    if is_there {
                        text.misses = (0, None);
                        text.is_behind = false;
                        text.is_doubtful &= is_apart;
                    } else if is_apart {
                        text.is_apart = true;
                        text.confirm(None, Instant::now());
                    }
                }
                return Some(
                    places
                        .iter()
                        .map(|place| place.moved(right, down))
                        .collect(),
                );
            }
            // What is next to it gets reported again first.
            self.ask(bus, around(&places, &part)).await;
            let Some(mut now) = part.places(bus, &window.frame).await else {
                return Some(last_place().await);
            };
            let mut is_shown = false;
            if now == places {
                is_shown = self.confirm(bus, window, &inside, &part, &places).await;
                let Some(after) = part.places(bus, &window.frame).await else {
                    return Some(last_place().await);
                };
                now = after;
            }
            if now == places {
                if is_shown {
                    let same = desktop
                        .look(window, &seen)
                        .filter(|now| Some(now) == look.as_ref());
                    self.remember(bus, window, &piece.element, key, &seen, same)
                        .await;
                    return Some(places);
                }
                path = None;
                break;
            }
            let all = places.iter().chain(&now).chain(&path).copied();
            path = all.reduce(|a, b| a.hull(&b));
            places = now;
        }
        // Its place was reported anew each time, so it is only moving.
        if let Some(path) = path {
            if self.confirming < CONFIRM_WITHIN {
                self.confirm_moving(bus, window, &inside, &part).await;
            }
            return Some(rows(&path));
        }
        let over = self.over(bus, window, &inside, &part).await;
        let is_still = is_where_read(bus, window, piece).await;
        let areas = match over.filter(|_| is_still) {
            Some(Over::Bar(areas)) => Some(areas),
            Some(Over::Nothing) => {
                self.forget_found(&piece.element);
                None
            }
            None => None,
        };
        if let Some(text) = self.texts.get_mut(&piece.element) {
            text.is_behind = areas.is_some() && (text.is_behind || text.misses.0 >= TRIES);
            if text.is_behind {
                self.vague.extend(areas.into_iter().flatten());
                return Some(places);
            }
            text.misses = (text.misses.0 + 1, Some(Instant::now()));
            text.lose();
        }
        self.lost = true;
        self.is_covered = true;
        Some(rows(&window.frame))
    }

    /// What is over a text that doesn't show, if that is certain.
    async fn over(
        &mut self,
        bus: &Bus,
        window: &Shown,
        inside: &[Element],
        part: &Part<'_>,
    ) -> Option<Over> {
        let element = &part.piece.element;
        let text = self.texts.get(element)?;
        let then = text.found.clone().filter(|_| !text.is_apart)?;
        let (document, page) = (inside.last()?, self.page()?);
        let mut bars: Option<Rect> = None;
        let mut shown = None;
        for point in part.ends(bus, inside).await? {
            let mut front = self.shown_at(bus, document, element, point).await?;
            if front == *element {
                shown = Some(point);
                continue;
            }
            // Up to what the two have in common.
            let mut bar: Option<Rect> = None;
            while !inside.contains(&front) {
                let frame = app::extents(bus, &front, false).await;
                let above = parent(bus, &front).await;
                let (frame, above) = (frame.ok()?, above.ok()??);
                let all = bar.map_or(frame, |bar| bar.hull(&frame));
                // Behind something as large as the page, no search would find the text.
                if above == *element || all.w * all.h > page.w * page.h / 2.0 {
                    return Some(Over::Nothing);
                }
                bar = Some(all);
                front = above;
            }
            let bar = part.piece.placement.place(&bar.unwrap_or_default());
            let in_window = bar.moved(-window.frame.x, -window.frame.y);
            if !has_scrolled_under(element, &in_window, &then, &self.places) {
                let can = can_have_scrolled_under(element, &in_window, &then, &self.places);
                return (!can).then_some(Over::Nothing);
            }
            bars = Some(bars.map_or(bar, |bars| bars.hull(&bar)));
        }
        let (bar, places) = (bars?, self.places.clone());
        let areas = match shown {
            Some((x, y)) => {
                let size = app::extents(bus, element, false).await.ok()?;
                let area = scrolled::around((x.into(), y.into()), &size);
                let area = part.piece.placement.place(&area);
                vec![area.intersection(&window.frame)?]
            }
            None => scrolled::behind(&bar, &part.piece.placement.place(&page)),
        };
        let in_window = |area: &Rect| area.moved(-window.frame.x, -window.frame.y);
        let view = in_window(&part.piece.placement.place(&page));
        let next = next_to(element, &in_window(&bar), &view, &then, &places);
        let mut is_next = false;
        for (next, letter) in next.into_iter().take(NEXT) {
            let letter = letter.moved(window.frame.x, window.frame.y);
            let letter = part.piece.placement.undone(&letter);
            // A text that goes on in a second line can begin further to the right than its box. What
            // stands for a link or picture is larger than a letter.
            let first = app::character(bus, next, 0).await.ok();
            let first = first.filter(Rect::is_usable).map(|first| Rect {
                w: first.w.min(letter.w),
                h: first.h.min(letter.h),
                ..first
            });
            let point = middle(&first.unwrap_or(letter));
            // If not, the page may let the mouse through this one, and then also through the text.
            if !self.shows(bus, document, next, point).await {
                return None;
            }
            is_next = true;
        }
        is_next.then_some(Over::Bar(areas))
    }

    /// Asks the page about both ends of a text that moves. It may be behind a bar when it comes to
    /// rest, and then only this says that Chromium has it in the right place.
    async fn confirm_moving(
        &mut self,
        bus: &Bus,
        window: &Shown,
        inside: &[Element],
        part: &Part<'_>,
    ) {
        let (element, Some(document)) = (&part.piece.element, inside.last()) else {
            return;
        };
        for side in 0..2 {
            // Again for the second one, because it moves meanwhile.
            let Some(ends) = part.ends(bus, inside).await else {
                if let Some(text) = self.texts.get_mut(element) {
                    text.whole_since = None;
                }
                return;
            };
            let is_there = self.shows(bus, document, element, ends[side]).await;
            if !is_there {
                self.is_certain(element, None);
                return;
            }
        }
        if !self.is_certain(element, Some(Parts::Ends)) {
            return;
        }
        let text = self.texts.get_mut(element);
        let Some(text) = text.filter(|text| !text.is_apart) else {
            return;
        };
        text.is_confirmed = true;
        self.note_moving(bus, window, part.piece).await;
    }

    /// Notes where all texts are when this reading has one where the page confirmed it.
    fn note_found(&mut self, element: &Element) {
        let text = self.texts.get_mut(element);
        if let Some(text) = text.filter(|text| text.is_confirmed) {
            text.found = Some(self.places.clone());
        }
    }

    /// The same while the page moves.
    async fn note_moving(&mut self, bus: &Bus, window: &Shown, piece: &Piece) {
        let place = async |element: &Element| {
            let frame = app::extents(bus, element, false).await.ok()?;
            let frame = piece.placement.place(&frame).intersection(&window.frame)?;
            Some(frame.moved(-window.frame.x, -window.frame.y))
        };
        if self.stayed.is_empty() {
            return;
        }
        let others = closest_to(&piece.element, &self.places);
        let before = place(&piece.element).await;
        let found = join_all(others.iter().map(&place)).await;
        let own = place(&piece.element).await;
        // It has moved on meanwhile, and nobody knows which of the others did.
        let Some(own) = own.filter(|_| own == before) else {
            return;
        };
        let mut places = self.stayed.clone();
        let found = others.into_iter().zip(found);
        places.extend(found.filter_map(|(other, place)| Some((other, place?))));
        places.insert(piece.element.clone(), own);
        if let Some(text) = self.texts.get_mut(&piece.element) {
            text.found = Some(Rc::new(places));
        }
    }

    fn watch(&mut self, element: &Element) {
        if let Some(text) = self.texts.get_mut(element) {
            text.watched = Instant::now();
        }
    }

    fn forget_found(&mut self, element: &Element) {
        if let Some(text) = self.texts.get_mut(element) {
            text.forget_found();
        }
    }

    /// Whether an element can't be confirmed however often one asks, as when the page lets the mouse
    /// through it. Then once in a while is enough. One that was confirmed can be behind a bar, and
    /// that only counts for as long as each reading looks for it.
    fn is_hopeless(&self, element: &Element) -> bool {
        const PAUSE: Duration = Duration::from_secs(1);
        self.texts.get(element).is_some_and(|text| {
            let (count, last) = text.misses;
            let is_recent = last.is_some_and(|last| last.elapsed() < PAUSE);
            count > TRIES && text.found.is_none() && text.shown_since.is_none() && is_recent
        })
    }

    /// Whether the page itself says that a text is where Chromium does.
    async fn confirm(
        &mut self,
        bus: &Bus,
        window: &Shown,
        inside: &[Element],
        part: &Part<'_>,
        places: &[Rect],
    ) -> bool {
        let piece = part.piece;
        let shown = self.shown(bus, inside, part, places).await;
        let mut is_whole = matches!(shown, Some(Parts::Ends));
        if !self.is_certain(&piece.element, shown) {
            return false;
        }
        if let Some(text) = self.texts.get_mut(&piece.element) {
            is_whole &= !text.is_apart;
            (text.misses, text.is_confirmed) = ((0, None), is_whole);
            text.is_behind &= !is_whole;
        }
        if is_whole && is_where_read(bus, window, piece).await {
            self.note_found(&piece.element);
        } else if is_whole {
            self.note_moving(bus, window, piece).await;
        }
        true
    }

    /// Which parts of a text show where Chromium says.
    async fn shown(
        &mut self,
        bus: &Bus,
        inside: &[Element],
        part: &Part<'_>,
        places: &[Rect],
    ) -> Option<Parts> {
        let (element, document) = (&part.piece.element, inside.last()?);
        if let Some(ends) = part.ends(bus, inside).await {
            for point in ends {
                if !self.shows(bus, document, element, point).await {
                    return None;
                }
            }
            return Some(Parts::Ends);
        }
        let started = Instant::now();
        for point in part.points(bus, places, inside).await {
            if self.shows(bus, document, element, point).await {
                return Some(Parts::Some);
            }
            if started.elapsed() >= 2 * PATIENCE {
                break;
            }
        }
        None
    }

    fn is_certain(&mut self, element: &Element, shown: Option<Parts>) -> bool {
        let text = self.texts.get_mut(element);
        text.is_some_and(|text| text.confirm(shown, Instant::now()))
    }

    /// Whether a field is where Chromium says.
    pub async fn confirms(
        &mut self,
        bus: &Bus,
        desktop: &Desktop,
        window: &Shown,
        piece: &Piece,
    ) -> bool {
        let Ok(inside) = self.around(bus, &piece.element).await else {
            return false;
        };
        let Some(document) = inside.as_ref().and_then(|inside| inside.last()) else {
            return true;
        };
        let place = Rect {
            w: piece.frame.w.min(LARGEST_LOOK.0),
            h: piece.frame.h.min(LARGEST_LOOK.1),
            ..piece.frame
        };
        let can_wait = self.unmoved(desktop, window, piece, (0, 0)).is_some()
            || self.can_wait(&piece.element, (0, 0));
        if can_wait && self.was_at(window, &piece.element, (0, 0), &[place]) {
            return true;
        }
        let look = desktop.look(window, &[place]);
        let moved = self.moved(
            (desktop, window),
            &piece.element,
            (0, 0),
            &[place],
            look.as_deref(),
        );
        if moved == Some((0.0, 0.0)) {
            return true;
        }
        let place_there = piece.placement.undone(&place);
        let inside = EDGE.min(place.w / 2.0);
        let point = (place_there.x + inside, place_there.y + place_there.h / 2.0);
        let point = (point.0 as i32, point.1 as i32);
        if !self.shows(bus, document, &piece.element, point).await {
            if let Some(text) = self.texts.get_mut(&piece.element) {
                text.lose();
            }
            self.lost = true;
            return false;
        }
        let same = desktop
            .look(window, &[place])
            .filter(|now| Some(now) == look.as_ref());
        self.remember(bus, window, &piece.element, (0, 0), &[place], same)
            .await;
        true
    }

    /// Whether the page itself says that this element is what shows at a point inside of it.
    async fn shows(
        &mut self,
        bus: &Bus,
        document: &Element,
        element: &Element,
        point: Point,
    ) -> bool {
        let shown = self.shown_at(bus, document, element, point).await;
        shown.as_ref() == Some(element)
    }

    /// What the page itself says is at a point inside of an element. The element for what is in it.
    async fn shown_at(
        &mut self,
        bus: &Bus,
        document: &Element,
        element: &Element,
        point: Point,
    ) -> Option<Element> {
        loop {
            let found = self.answer_at(bus, document, element, point).await?;
            if found != *element && !is_inside(bus, found.clone(), element).await {
                return Some(found);
            }
            if self.again == 0 {
                return Some(element.clone());
            }
            // An old answer can pass for the one to a mark, and then a late one for what shows here.
            // The page answers in order, so that can't happen time and again.
            self.again -= 1;
        }
    }

    /// The same, but when the page is slow, this can be a late answer.
    async fn answer_at(
        &mut self,
        bus: &Bus,
        document: &Element,
        element: &Element,
        point: Point,
    ) -> Option<Element> {
        let mark = self.mark(bus, document, element, point).await?;
        let started = Instant::now();
        while started.elapsed() < PATIENCE {
            let found = at(bus, document, point).await?;
            if found != mark {
                return Some(found);
            }
            Timer::after(ANSWER / 6).await;
        }
        // The page's answer must have come by now, so it was the same.
        Some(mark)
    }

    /// Makes something else than the element the last answer, one that Chromium also gives for
    /// `point`. Returns what that is.
    async fn mark(
        &mut self,
        bus: &Bus,
        document: &Element,
        element: &Element,
        point: Point,
    ) -> Option<Element> {
        const MOST: usize = 4;
        let known = self.marks.clone().into_iter().rev();
        let known = known.filter(|mark| mark.shown != *element);
        for mark in known.filter(|mark| contains(&mark.frame, point)) {
            let is_shown = |found: &Element| *found == mark.shown;
            if self
                .answers(bus, document, mark.point, point, is_shown)
                .await
                .is_some()
            {
                return Some(mark.shown);
            }
            self.marks.retain(|other| other.point != mark.point);
        }
        for mark in self.candidates(bus, document, element, point).await {
            let is_other = |found: &Element| found != element;
            let Some(shown) = self.answers(bus, document, mark, point, is_other).await else {
                continue;
            };
            // Once more, because that may have been a late answer to an earlier question.
            let is_shown = |found: &Element| *found == shown;
            if self
                .answers(bus, document, mark, point, is_shown)
                .await
                .is_none()
            {
                continue;
            }
            if let Ok(frame) = app::extents(bus, &shown, false).await {
                if self.marks.len() == MOST {
                    self.marks.remove(0);
                }
                self.marks.push(Mark {
                    point: mark,
                    shown: shown.clone(),
                    frame,
                });
            }
            return Some(shown);
        }
        None
    }

    /// What Chromium gives for `point` once the page was asked about `mark`, if that is as wanted.
    async fn answers(
        &self,
        bus: &Bus,
        document: &Element,
        mark: Point,
        point: Point,
        is_wanted: impl Fn(&Element) -> bool,
    ) -> Option<Element> {
        for wait in [1.5, 3.0, 5.0, 8.0] {
            join_all([mark; 3].map(|mark| at(bus, document, mark))).await;
            Timer::after(Duration::from_secs_f64(wait / 1000.0)).await;
            let found = at(bus, document, point).await.filter(&is_wanted);
            if found.is_some() {
                return found;
            }
        }
        None
    }

    /// Points that may show something large behind the element: the edges of everything around it.
    async fn candidates(
        &self,
        bus: &Bus,
        document: &Element,
        element: &Element,
        point: Point,
    ) -> Vec<Point> {
        const LEVELS: usize = 12;
        let frame = self.documents.iter().find(|d| d.element == *document);
        let corner = frame.map(|d| (d.frame.x as i32 + 1, d.frame.y as i32 + 1));
        let mut points = Vec::from_iter(corner);
        let mut above = Some(element.clone());
        for _ in 0..LEVELS {
            let Some(at) = above else { break };
            if let Ok(frame) = app::extents(bus, &at, false).await {
                let (left, right) = (frame.x as i32, frame.right() as i32);
                let (top, bottom) = (frame.y as i32, frame.bottom() as i32);
                points.extend(if at == *element {
                    [
                        (left - 3, point.1),
                        (right + 3, point.1),
                        (point.0, top - 2),
                        (point.0, bottom + 2),
                    ]
                } else {
                    [
                        (left + 1, point.1),
                        (right - 2, point.1),
                        (left + 1, top + 1),
                        (right - 2, bottom - 2),
                    ]
                });
            }
            if at == *document {
                break;
            }
            above = parent(bus, &at).await.ok().flatten();
        }
        points.retain(|&point| self.document_at(point).is_some());
        points
    }

    /// Whether these are the places where a part of an element was confirmed to be last.
    fn was_at(&self, window: &Shown, element: &Element, part: Span, places: &[Rect]) -> bool {
        let look = self.texts.get(element);
        let look = look.and_then(|text| text.looks.get(&part));
        look.is_some_and(|look| look.places == inside_of(window, places))
    }

    /// Whether it is enough that Chromium still says the same as when this was confirmed. That is so
    /// for a while when another window is in front of it. Should it come out from there, asking about
    /// what was painted most likely finds it.
    fn can_wait(&mut self, element: &Element, part: Span) -> bool {
        let look = self.texts.get_mut(element);
        let look = look.and_then(|text| {
            text.used = Instant::now();
            text.looks.get_mut(&part)
        });
        look.is_some_and(|look| {
            look.used = Instant::now();
            look.pictures.is_none()
                && look.is_proven
                && (look.confirmed.elapsed() < AGAIN || self.confirming > CONFIRM_WITHIN)
        })
    }

    /// Where a part of a piece was confirmed to be, if nothing was painted there since and it still
    /// looks the same.
    fn unmoved(
        &mut self,
        desktop: &Desktop,
        window: &Shown,
        piece: &Piece,
        part: Span,
    ) -> Option<Vec<Rect>> {
        let text = self.texts.get_mut(&piece.element)?;
        let look = text.looks.get_mut(&part)?;
        // The place of a label is not the one that was looked at.
        if !look.is_untouched || !look.is_proven || role::is_labelled_beside(piece.role) {
            return None;
        }
        let places = look.places.iter();
        let places: Vec<Rect> = places
            .map(|place| place.moved(window.inner.x, window.inner.y))
            .collect();
        if look.pictures.is_some() && desktop.look(window, &places) != look.pictures {
            return None;
        }
        look.is_sure = look.is_clear() && look.since.elapsed() >= SURE_AFTER;
        (text.used, look.used) = (Instant::now(), Instant::now());
        Some(places)
    }

    /// How far from these places a part of the element shows, going by what it looked like before.
    /// `None` when that says nothing. `there` is what shows right at these places.
    fn moved(
        &mut self,
        (desktop, window): (&Desktop, &Shown),
        element: &Element,
        part: Span,
        places: &[Rect],
        there: Option<&[Picture]>,
    ) -> Option<(f64, f64)> {
        let is_repeated = self.is_repeated(element, part);
        let look = self.texts.get_mut(element)?.looks.get_mut(&part)?;
        look.used = Instant::now();
        if !look.is_proven {
            return None;
        }
        let pictures = look.pictures.as_deref()?;
        let now = inside_of(window, places);
        let is_known = look.places == now;
        if is_same(pictures, there?) {
            // The same text in another row can be what shows here, unless Chromium noticed that the
            // rows moved.
            let is_it = look.is_untouched && is_known || look.is_sure && !(is_known && is_repeated);
            return is_it.then_some((0.0, 0.0));
        }
        if !look.is_sure || is_repeated {
            return None;
        }
        // Chromium's places are off while the window moves.
        let (right, down) = corner(look.places.first()?, now.first()?);
        let back: Vec<Rect> = places.iter().map(|p| p.moved(right, down)).collect();
        if inside_of(window, &back) == look.places
            && is_same(pictures, &desktop.look(window, &back)?)
        {
            return Some((right, down));
        }
        look::moved(pictures, &desktop.look(window, &look::around(places))?)
    }

    /// Whether Chromium has had a text where it was seen, `shift` away from `places`, since the reading
    /// before. When a page begins to scroll, the picture can be ahead of that, but not once the page has
    /// answered.
    async fn was_there(
        &mut self,
        bus: &Bus,
        window: &Shown,
        (part, places): (&Part<'_>, &[Rect]),
        (right, down): (f64, f64),
    ) -> bool {
        let piece = part.piece;
        let before = [&self.places_before, &self.places].map(|all| all.get(&piece.element));
        let before: Vec<Rect> = before.into_iter().flatten().copied().collect();
        let mut seen = None;
        for has_answered in [false, true] {
            if has_answered {
                self.ask(bus, around(places, part)).await;
            }
            let now = app::extents(bus, &piece.element, false).await.ok();
            let now = now.and_then(|now| piece.placement.place(&now).intersection(&window.frame));
            let Some(now) = now else { return false };
            let now = now.moved(-window.frame.x, -window.frame.y);
            let seen = seen.get_or_insert(now.moved(right, down));
            let path = before
                .iter()
                .fold(now, |path, place| path.hull(&at_corner(place, &now)));
            if path.inflated(SLACK).holds(seen) {
                return true;
            }
        }
        false
    }

    /// Whether another text that was located looks the same.
    fn is_repeated(&self, element: &Element, part: Span) -> bool {
        let own = self.texts.get(element);
        let Some(own) = own.and_then(|text| text.looks.get(&part)) else {
            return false;
        };
        let looks = self.texts.values().flat_map(|text| text.looks.values());
        looks.filter(|look| look.pictures == own.pictures).count() > 1
    }

    /// Notes what a part of an element looks like where it was confirmed to be.
    async fn remember(
        &mut self,
        bus: &Bus,
        window: &Shown,
        element: &Element,
        part: Span,
        places: &[Rect],
        pictures: Option<Vec<Picture>>,
    ) {
        // While the window moves, the place in it is wrong by how far it went since the reading
        // began.
        let mut is_still = false;
        if let Some((window, then)) = &self.window {
            is_still = app::extents(bus, window, false).await.ok() == Some(*then);
        }
        let Some(text) = self.texts.get_mut(element) else {
            return;
        };
        if !is_still {
            if let Some(look) = text.looks.get_mut(&part) {
                look.is_untouched = false;
            }
            return;
        }
        let now = Instant::now();
        let look = Look {
            places: inside_of(window, places),
            is_untouched: true,
            confirmed: now,
            is_sure: false,
            is_proven: false,
            pictures,
            since: now,
            used: now,
        };
        text.learn(part, look);
    }

    /// Takes note of what was painted in the window, given relative to it.
    pub fn painted(&mut self, parts: &[Rect]) {
        let all = parts.iter().copied().reduce(|a, b| a.hull(&b));
        // No text fits into a blinking cursor.
        let is_large = all.is_some_and(|all| all.w.min(all.h) >= SMALLEST_LETTER.sqrt());
        let looks = self.texts.values_mut().flat_map(|t| t.looks.values_mut());
        for look in looks {
            let is_hit = |place: &Rect| parts.iter().any(|p| p.intersection(place).is_some());
            // The server says nothing about painting behind another window. But a text that came out
            // from there was painted somewhere.
            look.is_untouched &= if look.pictures.is_some() {
                !look.places.iter().any(is_hit)
            } else {
                !is_large
            };
        }
        self.painted.add(parts, Instant::now());
    }
}

/// Places on the desktop as places in the window.
fn inside_of(window: &Shown, places: &[Rect]) -> Vec<Rect> {
    let places = places.iter();
    places
        .map(|place| place.moved(-window.inner.x, -window.inner.y))
        .collect()
}

fn is_same(known: &[Picture], there: &[Picture]) -> bool {
    known.len() == there.len() && known.iter().zip(there).all(|(a, b)| a.matches(b))
}

impl Part<'_> {
    /// Where it is on screen according to Chromium, or where the whole text is when that can't say.
    async fn places(&self, bus: &Bus, window: &Rect) -> Option<Vec<Rect>> {
        if let Some(places) = app::locate(bus, self.piece, self.range.clone()).await {
            return Some(places);
        }
        if !self.piece.fits_its_frame() {
            return Some(rows(window));
        }
        let mut element = self.piece.element.clone();
        let mut frame = app::extents(bus, &element, false).await.ok()?;
        if role::is_labelled_beside(self.piece.role) {
            // The label has no place of its own. It is inside of what is around both.
            let own = frame;
            let letters = self.piece.text.chars().count() as f64;
            while (frame.w - own.w) * frame.h < SMALLEST_LETTER * letters {
                element = parent(bus, &element).await.ok()??;
                frame = app::extents(bus, &element, false).await.ok()?;
            }
        }
        let frame = self.piece.placement.place(&frame);
        Some(frame.intersection(window).into_iter().collect())
    }

    /// Points in the first and the last letter of the whole text, when both show. One that moved by
    /// less than its length still shows at one of them, but not at the other.
    async fn ends(&self, bus: &Bus, inside: &[Element]) -> Option<[Point; 2]> {
        let locator = self.piece.locator.as_ref()?;
        if self.piece.role != role::STATIC {
            return None;
        }
        let frames = inside.iter().map(|outer| app::extents(bus, outer, false));
        let first = locator.first_letter(bus, self.piece, 0);
        let last = locator.last_letter(bus, self.piece);
        let (first, last, frames) = join3(first, last, join_all(frames)).await;
        let ends = [first?, last?].map(|letter| middle(&letter));
        let shows = |point: &Point| {
            let mut frames = frames.iter().flatten().filter(|frame| frame.is_usable());
            frames.all(|frame| contains(frame, *point))
        };
        ends.iter().all(shows).then_some(ends)
    }

    /// Points in it to ask at. For a text, that is where all of it begins, which moves with the
    /// rest, and where the part begins, in case the beginning doesn't show.
    async fn points(&self, bus: &Bus, places: &[Rect], inside: &[Element]) -> Vec<Point> {
        let piece = self.piece;
        let first = async {
            let locator = piece.locator.as_ref()?;
            locator.first_letter(bus, piece, 0).await
        };
        let frames = inside.iter().map(|outer| app::extents(bus, outer, false));
        let own = app::extents(bus, &piece.element, false);
        let (first, own, frames) = join3(first, own, join_all(frames)).await;
        let page = frames.last().and_then(|frame| frame.as_ref().ok()).copied();

        let mut spots = Vec::new();
        if piece.role != role::STATIC {
            // Chromium says nothing about text inside of a button and the like, only about the
            // button itself.
            let frame = own.unwrap_or_default();
            spots.push(Rect {
                w: frame.w.min(2.0 * EDGE),
                ..frame
            });
            spots.push(Rect {
                h: frame.h.min(2.0 * EDGE),
                ..frame
            });
            spots.push(frame);
        }
        spots.extend(first);
        spots.extend(places.first().map(|place| {
            let place = piece.placement.undone(place);
            Rect {
                w: place.w.min(place.h / 2.0),
                ..place
            }
        }));
        let spots = spots.into_iter().filter_map(|spot| {
            // Only a part of it can show, at the edge of something that scrolls.
            let frames = frames.iter().flatten();
            let visible = frames.fold(spot, |visible, frame| {
                visible.intersection(frame).unwrap_or(visible)
            });
            page.is_none_or(|page| page.intersection(&visible).is_some())
                .then_some(visible)
        });
        let points = spots.map(|spot| (spot.x + spot.w / 2.0, spot.y + spot.h / 2.0));
        let points: Vec<Point> = points.map(|(x, y)| (x as i32, y as i32)).collect();
        points
            .iter()
            .enumerate()
            .filter(|(i, point)| !points[..*i].contains(point))
            .map(|(_, &point)| point)
            .collect()
    }
}

fn middle(letter: &Rect) -> Point {
    let (x, y) = (letter.x + letter.w / 2.0, letter.y + letter.h / 2.0);
    (x as i32, y as i32)
}

/// Where a place begins inside of another one.
fn corner(place: &Rect, outer: &Rect) -> (f64, f64) {
    (place.x - outer.x, place.y - outer.y)
}

/// How far to the right something moved along its line, if it did by more than rounding. A text in
/// another line than before has been wrapped or scrolled.
fn sideways(before: (f64, f64), now: (f64, f64)) -> Option<f64> {
    let (right, down) = (now.0 - before.0, now.1 - before.1);
    (right.abs() > 1.5 && down.abs() <= 1.5).then_some(right)
}

/// An area as rows that each look like a line of text. A caller may not believe that a few letters
/// take up a whole window.
pub(super) fn rows(area: &Rect) -> Vec<Rect> {
    const HIGHEST: f64 = 64.0;
    let count = (area.h / HIGHEST).ceil().max(1.0);
    let height = area.h / count;
    let row = |row: u32| Rect::new(area.x, area.y + f64::from(row) * height, area.w, height);
    (0..count as u32).map(row).collect()
}

/// Points in these places and right next to them. What moved a little is still there. Those inside
/// come first, so that no late answer for them comes after one for the others.
fn around(places: &[Rect], part: &Part) -> Vec<Point> {
    let places = places.iter().map(|place| {
        let place = part.piece.placement.undone(place);
        (place, place.x + place.w / 2.0, place.y + place.h / 2.0)
    });
    let inside = places.clone().map(|(_, x, y)| (x, y));
    let next_to = places.flat_map(|(place, x, y)| {
        [
            (place.x - EDGE, y),
            (place.right() + EDGE, y),
            (x, place.y - 2.0),
            (x, place.y - 6.0),
            (x, place.bottom() + 2.0),
            (x, place.bottom() + 6.0),
        ]
    });
    let points = inside.chain(next_to);
    points.map(|(x, y)| (x as i32, y as i32)).collect()
}

/// What Chromium says is at a point.
async fn at(bus: &Bus, document: &Element, (x, y): Point) -> Option<Element> {
    let found: Reference = bus
        .call(document, COMPONENT, "GetAccessibleAtPoint", &(x, y, 0u32))
        .await
        .ok()?;
    Element::new(found)
}

async fn parent(bus: &Bus, element: &Element) -> Result<Option<Element>, Failure> {
    let above = bus.property(element, ACCESSIBLE, "Parent").await?;
    Ok(Element::new(above))
}

/// Whether a text is still where this reading has it. If not, the page moves, and the reading has
/// every text where it was at another moment.
async fn is_where_read(bus: &Bus, window: &Shown, piece: &Piece) -> bool {
    let now = app::extents(bus, &piece.element, false).await;
    let now = now.map(|now| piece.placement.place(&now).intersection(&window.frame));
    now == Ok(Some(piece.frame))
}

/// Whether an element is a part of another one, such as the text in a field.
async fn is_inside(bus: &Bus, mut element: Element, outer: &Element) -> bool {
    for _ in 0..4 {
        let Ok(Some(above)) = parent(bus, &element).await else {
            break;
        };
        if above == *outer {
            return true;
        }
        element = above;
    }
    false
}

/// As large as `size`, at the upper left corner of another place.
fn at_corner(place: &Rect, size: &Rect) -> Rect {
    Rect::new(place.x, place.y, size.w, size.h)
}

fn contains(frame: &Rect, (x, y): Point) -> bool {
    let (x, y) = (f64::from(x), f64::from(y));
    (frame.x..frame.right()).contains(&x) && (frame.y..frame.bottom()).contains(&y)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The page may show one end long before the other.
    #[test]
    fn trusts_a_text_seen_elsewhere_once_both_ends_showed_for_a_while() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut text = Known::new(None, start);
        text.is_apart = true;
        text.confirm(None, start);

        assert!(!text.confirm(Some(Parts::Some), start));
        // Its place is certain by now, so the cover can go there.
        assert!(text.confirm(Some(Parts::Some), at(210)));
        text.confirm(Some(Parts::Ends), at(220));
        text.confirm(Some(Parts::Ends), at(419));
        assert!(text.is_apart);
        // One end is hidden for a moment.
        text.confirm(Some(Parts::Some), at(425));
        text.confirm(Some(Parts::Ends), at(430));
        text.confirm(Some(Parts::Ends), at(629));
        assert!(text.is_apart);
        text.confirm(Some(Parts::Ends), at(630));
        assert!(!text.is_apart);
    }

    /// A wrong answer can confirm a lost text behind a bar. Then the bar must not become its look,
    /// or the text could leave without anything being painted where it was thought to be.
    #[test]
    fn what_shows_where_a_text_is_confirmed_only_counts_once_that_lasts() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let look = |shade: Option<u8>, ms| Look {
            places: vec![Rect::new(10.0, 10.0, 4.0, 1.0)],
            pictures: shade.map(|shade| {
                vec![Picture {
                    width: 4,
                    pixels: vec![shade, 255, shade, 255],
                }]
            }),
            is_untouched: true,
            confirmed: at(ms),
            since: at(ms),
            is_sure: false,
            is_proven: false,
            used: at(ms),
        };
        let is_proven = |text: &Known| text.looks.get(&(0, 4)).is_some_and(|look| look.is_proven);
        let (text_shade, bar_shade) = (Some(0), Some(40));

        let mut text = Known::new(None, start);
        text.learn((0, 4), look(text_shade, 0));
        assert!(!is_proven(&text), "the first answer can be wrong");
        text.learn((0, 4), look(text_shade, 1000));
        assert!(
            is_proven(&text),
            "the page has gone on confirming it for a second"
        );
        text.confirm(None, at(1100));
        text.learn((0, 4), look(text_shade, 1200));
        assert!(is_proven(&text), "it looks as it did before it was lost");

        text.confirm(None, at(1300));
        text.learn((0, 4), look(bar_shade, 1400));
        assert!(!is_proven(&text));
        // The page answers right again, and wrong once more much later.
        text.confirm(None, at(1600));
        text.learn((0, 4), look(bar_shade, 2500));
        assert!(!is_proven(&text), "one wrong answer must not last");
        text.learn((0, 4), look(bar_shade, 3400));
        assert!(!is_proven(&text));
        text.learn((0, 4), look(bar_shade, 3500));
        assert!(is_proven(&text));

        // While the place changes, or another window is in front, there is no picture.
        let mut text = Known::new(None, start);
        text.learn((0, 4), look(None, 0));
        text.learn((0, 4), look(None, 1000));
        assert!(is_proven(&text));
        text.confirm(None, at(1100));
        text.learn((0, 4), look(None, 1200));
        assert!(
            !is_proven(&text),
            "without a picture, nothing looks as before"
        );
        text.learn((0, 4), look(bar_shade, 1300));
        text.learn((0, 4), look(bar_shade, 2200));
        assert!(
            !is_proven(&text),
            "the time since the loss counts, not since before"
        );
        text.learn((0, 4), look(bar_shade, 2300));
        assert!(is_proven(&text));
    }
}
