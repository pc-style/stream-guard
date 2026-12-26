use std::{
    collections::{
        HashMap, HashSet, VecDeque,
        hash_map::Entry::{Occupied, Vacant},
    },
    ops::RangeInclusive,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{Cover, CoverReason, CoverSet, Moved, Places, Rect, SeenWindow, pages::Sight};

/// How far a secret may have scrolled when nothing says how far. Larger than any desktop.
const ANY_DISTANCE: f64 = 100_000.0;

/// How long before its picture a change can show up in the text. Chrome was up to 31 ms early
/// while it had a lot to paint, and a compositor adds a refresh or two, of 33 ms each at 30 Hz.
const TEXT_AHEAD: Duration = Duration::from_millis(100);

/// How long after its picture a change can show up in the text. Chromium sends changed text at
/// most every 150 ms, and then it has to arrive. A frame isn't checked before a reading has
/// started after this.
const TEXT_BEHIND: Duration = Duration::from_millis(160);

/// The same for places. Chromium sends them at most every 500 ms while a page scrolls, and they
/// were up to 503 ms late. When a frame leaves the buffer and no reading has started after this,
/// every window with a secret is covered.
const PLACES_BEHIND: Duration = Duration::from_millis(520);

/// How far outside its frame a window may show something. Frames are rounded, and some leave out
/// the window's border.
const BORDER: f64 = 4.0;

/// How long before and after its capture time a frame can show a window where the system had it.
/// While Chrome dragged its window on a Mac, it was from 24 ms before to 2 ms after, also with a
/// busy processor. But macOS 27 can hold back a change on a still screen, and the frame with the
/// next one then comes under its time. The capture accepts pixels that are up to 50 ms newer.
const SHOWN_BEFORE: Duration = Duration::from_millis(40);
const SHOWN_AFTER: Duration = Duration::from_millis(52);

/// Places of windows noted further apart than this say too little about where they were between.
const NOTED_APART: Duration = Duration::from_millis(30);

/// How far from where it was while its window stood still a reader may locate a secret while the
/// window moves, and the secret still counts as moving along. On a Mac, Chrome's places were up to
/// about 50 points off then, because it answers for its own idea of where its window is.
const CARRIED: f64 = 64.0;

/// How much of a window can be its own bars above or beside what scrolls, such as the tabs and the
/// address of a browser.
const BARS: f64 = 0.25;

/// Recent readings, matched to frames by time.
///
/// A frame shows the screen between two readings, so it gets the covers of both and everything
/// a secret may have passed over on the way from one to the other. The text an app reports and
/// the picture of it don't change at the same moment, so the two are the last reading that is
/// certainly older than the frame and the first that is certainly newer, and those in between
/// count as well.
///
/// What turns round between two readings goes further than either of them saw. How far follows
/// from its speed. What moves on right after it turned up has no speed yet, so it may have been
/// anywhere above, below or beside its place. When nothing in a window is left of what was covered
/// before, other secrets may have passed in between, so then the whole window is covered. The same
/// goes for a window that couldn't be read for a while, unless it looks the same afterwards.
///
/// A secret that turns up for the first time also covers its place in every older frame, because
/// its beginning may have been visible there before it was recognised.
#[derive(Default)]
pub struct Timeline {
    readings: VecDeque<Entry>,
    /// How the covers of each window move.
    tracks: HashMap<u64, Track>,
    /// The windows that the latest reading couldn't read.
    unread: HashMap<u64, Unread>,
    /// Where the windows were between two moments, oldest first. Places that stay the same are
    /// shared.
    places: VecDeque<Noted>,
    /// The covers of each window in the latest reading during which it stood still, of those that
    /// were forgotten.
    still: HashMap<u64, Inside>,
}

/// When the system was asked where the windows were, when it answered, and their frames.
type Noted = (Instant, Instant, Arc<[(u64, Rect)]>);

/// The covers of a window that only moved around a frame, where the window was then.
struct Carried {
    covers: Vec<Cover>,
    vague: Vec<Cover>,
    /// Whether the window was in more than one place around the frame.
    is_rough: bool,
}

/// The covers of a window in one reading, relative to the window.
struct Inside {
    frame: Rect,
    covers: Vec<Cover>,
    vague: Vec<Cover>,
    out_of_view: Vec<Cover>,
}

impl Inside {
    /// `None` when the reading doesn't have the window at a known place with the size of `size`.
    fn of(reading: &Entry, id: u64, size: &Rect) -> Option<Self> {
        let window = reading.windows.iter().find(|w| w.id == id)?;
        let frame = window.frame;
        let is_same_size = (frame.w - size.w).abs() < 0.5 && (frame.h - size.h).abs() < 0.5;
        if window.desktop.is_some() || !frame.is_usable() || !is_same_size {
            return None;
        }
        let inside = |covers: &[Cover]| -> Option<Vec<Cover>> {
            let mut inside = Vec::new();
            for cover in covers.iter().filter(|c| c.window == id) {
                if !cover.rect.is_usable() {
                    return None;
                }
                inside.push(Cover {
                    rect: cover.rect.moved(-frame.x, -frame.y),
                    ..cover.clone()
                });
            }
            inside.sort_by(|a, b| {
                (a.key.cmp(&b.key))
                    .then(a.rect.y.total_cmp(&b.rect.y))
                    .then(a.rect.x.total_cmp(&b.rect.x))
            });
            Some(inside)
        };
        Some(Self {
            frame,
            covers: inside(&reading.covers)?,
            vague: inside(&reading.vague)?,
            out_of_view: inside(&reading.out_of_view)?,
        })
    }

    /// Whether the reader found the window moving, so that all of it is doubtful.
    fn is_moving(&self) -> bool {
        let all = Rect::new(0.0, 0.0, self.frame.w, self.frame.h);
        self.vague
            .iter()
            .any(|vague| is_alike(&vague.rect, &all, 0.5))
    }

    fn is_same(&self, other: &Self) -> bool {
        let lists = [&self.covers, &self.vague, &self.out_of_view];
        let others = [&other.covers, &other.vague, &other.out_of_view];
        lists.iter().zip(others).all(|(a, b)| are_alike(a, b, 0.5))
    }

    /// The same secrets as `still`, which was read while the window stood still, each in nearly
    /// the same place or anywhere in the window.
    fn is_near(&self, still: &Self) -> bool {
        let all = Rect::new(0.0, 0.0, self.frame.w, self.frame.h);
        let vague = self.vague.iter().filter(|v| !is_alike(&v.rect, &all, 0.5));
        let vague: Vec<Cover> = vague.cloned().collect();
        let covers = |covers: &[Cover]| -> Vec<Cover> {
            let mut covers = covers.to_vec();
            covers.sort_by_key(|cover| cover.key);
            covers
        };
        let (mine, theirs) = (covers(&self.covers), covers(&still.covers));
        let is_near = |(a, b): (&Cover, &Cover)| {
            a.key == b.key && (a.anywhere || is_alike(&a.rect, &b.rect, CARRIED))
        };
        mine.len() == theirs.len()
            && mine.iter().zip(&theirs).all(is_near)
            && are_alike(&vague, &still.vague, CARRIED)
            && are_alike(&self.out_of_view, &still.out_of_view, CARRIED)
    }
}

fn are_alike(a: &[Cover], b: &[Cover], slack: f64) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            a.key == b.key && a.anywhere == b.anywhere && is_alike(&a.rect, &b.rect, slack)
        })
}

fn is_alike(a: &Rect, b: &Rect, slack: f64) -> bool {
    let sides = a.ways_to(b);
    sides.iter().all(|side| side.abs() <= slack)
}

/// A window that can't be read at the moment.
struct Unread {
    /// The start of the first reading that couldn't read it.
    since: Instant,
    /// The secrets that the reading before that saw in it.
    covers: Vec<Cover>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// The frame is checked. Cover these and it can be shown.
    Checked(Vec<Cover>),
    /// There is no reading that is certainly newer than the frame, or none that is older.
    Unchecked,
}

/// A reading, and what changed since the one before it.
struct Entry {
    started: Instant,
    asked: Instant,
    finished: Instant,
    windows: Vec<SeenWindow>,
    covers: Vec<Cover>,
    out_of_view: Vec<Cover>,
    /// Where the secrets of some of the covers can be as well.
    vague: Vec<Cover>,
    moved: Vec<Moved>,
    /// How far each cover moved since the reading before. Zero when that is only a guess.
    shifts: Vec<Shift>,
    /// Everywhere the covers of this reading and the one before may have been between the two.
    paths: Vec<Cover>,
    /// Places where a secret turned up without having scrolled there.
    arrivals: Vec<Cover>,
    /// Secrets that turned up because someone typed on or shortened one that was covered before.
    retyped: Vec<Cover>,
    /// One cover of each window in which secrets may have been anywhere since the reading before.
    unsure: Vec<Cover>,
}

impl Timeline {
    /// How long after a frame a reading must start to check it.
    pub const WAIT: Duration = TEXT_BEHIND;

    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a reading. Readings arrive in the order they started.
    pub fn push(&mut self, set: CoverSet) {
        let covers = without_repeats(set.covers);
        let vague = set.vague.iter().filter_map(|vague| {
            let is_there = |c: &&Cover| {
                c.window == vague.window
                    && !is_window(c)
                    && c.rect.intersection(&vague.area).is_some()
            };
            let secret = covers.iter().find(is_there)?;
            Some(Cover {
                rect: vague.area,
                ..secret.clone()
            })
        });
        let mut entry = Entry {
            vague: vague.collect(),
            started: set.started,
            asked: set.asked,
            finished: set.finished,
            windows: set.windows,
            shifts: vec![Shift::default(); covers.len()],
            covers,
            out_of_view: set.out_of_view,
            moved: set.moved,
            paths: Vec::new(),
            arrivals: Vec::new(),
            retyped: Vec::new(),
            unsure: Vec::new(),
        };
        // The first reading has nothing to be compared with, and no frame before it is checked.
        if let Some(before) = self.readings.back() {
            entry.compare(before, &set.edited);
            entry.go_on(before);
        }
        for turn in self.follow(&entry) {
            // It may have turned at any time since it was first seen where it turned.
            let recent = self.readings.iter_mut().rev();
            for reading in recent.take_while(|r| r.started >= turn.since) {
                reading.stretch(&turn);
            }
            entry.stretch(&turn);
        }
        self.doubt(&mut entry);
        self.still
            .retain(|id, _| entry.windows.iter().any(|w| w.id == *id));
        self.readings.push_back(entry);
    }

    /// Takes note of where the windows were. See [`crate::TextReader::places`].
    pub fn note_places(&mut self, places: Vec<Places>) {
        for Places {
            asked,
            answered,
            windows,
        } in places
        {
            let last = self.places.back();
            if last.is_some_and(|(last, _, _)| asked < *last) {
                continue;
            }
            let same = last.filter(|(_, _, last)| **last == *windows);
            let windows = same.map_or_else(|| Arc::from(windows), |(_, _, last)| Arc::clone(last));
            self.places.push_back((asked, answered, windows));
        }
    }

    /// Forgets every reading, for example after the settings changed. Where windows were stays
    /// true.
    pub fn clear(&mut self) {
        self.readings.clear();
        self.tracks.clear();
        self.unread.clear();
    }

    /// What to cover in a frame captured at `captured`. Ask when the frame leaves the buffer,
    /// because every reading until then can add a cover.
    pub fn verdict(&self, captured: Instant) -> Verdict {
        let first_from = |time| self.readings.iter().position(|r| r.started >= time);
        let before = self.first_needed(captured);
        let after = first_from(captured + TEXT_BEHIND);
        let (Some(before), Some(after)) = (before, after) else {
            return Verdict::Unchecked;
        };
        let settled = first_from(captured + PLACES_BEHIND);

        let mut covers = self.readings[before].covers.clone();
        let last = settled.unwrap_or(self.readings.len() - 1);
        if settled.is_none() {
            // A secret may have moved without any reading knowing. One that is missing from the
            // latest can be in view all the same, because that also follows from its place.
            let mut seen = HashSet::new();
            for reading in self.readings.range(before..=last) {
                let secrets = reading.covers.iter().filter(|c| !is_window(c));
                let secrets = secrets.chain(&reading.out_of_view);
                let secrets = secrets.filter(|c| seen.insert(c.window));
                let whole =
                    |cover| self.whole_window(cover, &reading.windows, before..=after, captured);
                covers.extend(secrets.flat_map(whole));
            }
        }
        let settled = settled.unwrap_or(self.readings.len());
        for reading in self.readings.range(before + 1..=last) {
            let whole =
                |cover| self.whole_window(cover, &reading.windows, before..=after, captured);
            covers.extend(reading.unsure.iter().flat_map(whole));
        }
        // A secret can move in there without any reading knowing.
        let vague = self.readings.range(before..=last).flat_map(|r| &r.vague);
        covers.extend(vague.cloned());
        for (i, reading) in self.readings.iter().enumerate().skip(before + 1) {
            if i <= after {
                covers.extend_from_slice(&reading.paths);
            } else if i <= settled {
                // The system itself says where windows are, without that wait.
                let paths = reading.paths.iter().filter(|c| !is_window(c));
                covers.extend(paths.filter(|c| self.has(after, c)).cloned());
            }
            if i > after {
                covers.extend_from_slice(&reading.arrivals);
                // Its end can have been deleted and typed again, and no reading may have seen it
                // before that. The first one with what was left can be newer than the frame.
                let was_there = |c: &&Cover| {
                    let mut old = self.readings.range(before..=after).flat_map(|r| &r.covers);
                    old.any(|old| old.window == c.window && !is_window(old) && is_edited(old, c))
                };
                covers.extend(reading.retyped.iter().filter(was_there).cloned());
            }
        }
        self.carry_along(&mut covers, before..=last, captured, true);
        Verdict::Checked(without_repeats(covers))
    }

    /// The covers of a checked frame that are where a reading found a secret which may be there in the
    /// frame. The others are for where one may have been.
    pub fn located(&self, captured: Instant) -> Vec<Cover> {
        let first_from = |time| self.readings.iter().position(|r| r.started >= time);
        let (Some(before), Some(after)) = (
            self.first_needed(captured),
            first_from(captured + TEXT_BEHIND),
        ) else {
            return Vec::new();
        };
        // Places can be later than the text, so a reading after the frame may still have an old one.
        let settled = first_from(captured + PLACES_BEHIND).unwrap_or(self.readings.len() - 1);
        let near = self.readings.range(before..=after).flat_map(|r| &r.covers);
        let late = self
            .readings
            .range(after + 1..=settled)
            .flat_map(|r| &r.covers);
        let later = self.readings.range(before + 1..).flat_map(|r| &r.arrivals);
        let mut located: Vec<Cover> = near
            .chain(late.chain(later).filter(|c| self.has(after, c)))
            .cloned()
            .collect();
        self.carry_along(&mut located, before..=settled, captured, false);
        located.retain(|cover| !cover.anywhere);
        without_repeats(located)
    }

    /// The windows in which nothing moved around a frame, apart from the window itself, and whether that
    /// did. Then what [`Self::located`] has for it holds everywhere that a secret may have been.
    pub fn carried(&self, captured: Instant) -> Vec<(u64, bool)> {
        let first_from = |time| self.readings.iter().position(|r| r.started >= time);
        let Some(before) = self.first_needed(captured) else {
            return Vec::new();
        };
        let settled = first_from(captured + PLACES_BEHIND).unwrap_or(self.readings.len() - 1);
        let around = before..=settled;
        let windows = self.readings[before].windows.iter().map(|w| w.id);
        let carried = windows.filter_map(|id| {
            let carried = self.carry(id, around.clone(), captured)?;
            Some((id, carried.is_rough))
        });
        carried.collect()
    }

    /// Linux can report the parts of a moving window at different times. A clipped line can also
    /// appear between two readings. Don't infer positions from neighbouring lines in either case.
    #[cfg(target_os = "linux")]
    fn can_track_page(&self, range: RangeInclusive<usize>, window: u64) -> bool {
        let first = &self.readings[*range.start()];
        let frame = |r: &Entry| r.windows.iter().find(|w| w.id == window).map(|w| w.frame);
        let Some(bounds) = frame(first) else {
            return false;
        };
        let own = |c: &&Cover| c.window == window;
        let lines = |r: &Entry| {
            let mut lines: Vec<_> = r
                .covers
                .iter()
                .filter(own)
                .map(|c| (c.key, c.rect.w.to_bits(), c.rect.h.to_bits()))
                .collect();
            lines.sort_unstable();
            lines
        };
        let initial = lines(first);
        self.readings.range(range).all(|r| {
            frame(r) == Some(bounds)
                && !r
                    .vague
                    .iter()
                    .filter(own)
                    .any(|c| is_alike(&c.rect, &bounds, 0.5))
                && lines(r) == initial
        })
    }

    /// Include the reading that settles the end of the exposure, even if it came late. Without it
    /// a secret reported outside the window may already have scrolled into view.
    pub fn sights(
        &self,
        captured: Instant,
        exposure: Duration,
        doubtful: &[Cover],
    ) -> Option<Vec<Sight>> {
        let before = self.first_needed(captured)?;
        let settled = self
            .readings
            .iter()
            .position(|r| r.started >= captured + exposure + PLACES_BEHIND)?;
        let last = self
            .readings
            .iter()
            .rposition(|r| r.started <= captured + PLACES_BEHIND + TEXT_BEHIND)?;
        let range = before..=last.max(settled);
        #[cfg(target_os = "linux")]
        {
            let mut checked = HashSet::new();
            for cover in doubtful {
                if checked.insert(cover.window) && !self.can_track_page(range.clone(), cover.window)
                {
                    return None;
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = doubtful;
        let sights = self.readings.range(range).map(|r| {
            let secrets = r.covers.iter().filter(|c| !is_window(c)).cloned();
            let (mut away, covers): (Vec<Cover>, _) = secrets.partition(|c| c.anywhere);
            away.extend_from_slice(&r.out_of_view);
            Sight {
                started: r.started,
                covers,
                away,
            }
        });
        Some(sights.collect())
    }

    /// The places in which readings say that a secret may be, however little moved. Those after a frame
    /// first found it there, so its beginning may have been there in the frame already, or they can't
    /// tell where it is behind something.
    pub fn suspected(&self, captured: Instant) -> Vec<Cover> {
        let Some(before) = self.first_needed(captured) else {
            return Vec::new();
        };
        let later = self.readings.range(before + 1..);
        let new = later.flat_map(|r| r.arrivals.iter().chain(&r.retyped));
        // All of a window is vague while it moves.
        let is_whole = |r: &Entry, vague: &Cover| {
            let same =
                |w: &SeenWindow| w.id == vague.window && is_alike(&vague.rect, &w.frame, 0.5);
            r.windows.iter().any(same)
        };
        let vague = self.readings.range(before..);
        let vague = vague.flat_map(|r| r.vague.iter().filter(|vague| !is_whole(r, vague)));
        new.chain(vague).cloned().collect()
    }

    /// Whether the reading at `index` has the secret of `cover` anywhere in its window, also out of
    /// view, or couldn't read that window.
    ///
    /// Text is at most `TEXT_BEHIND` late, so a secret that the first reading which started that long
    /// after a frame doesn't have was not in the frame. Where later readings have it says nothing
    /// about the frame, except that its beginning may have been typed there. That stays doubtful.
    fn has(&self, index: usize, cover: &Cover) -> bool {
        let reading = &self.readings[index];
        let same = |c: &Cover| c.window == cover.window && (c.key == cover.key || is_window(c));
        reading.covers.iter().chain(&reading.out_of_view).any(same)
    }

    /// The secrets that didn't move around `captured`: the last reading before it and the first one
    /// after it have them in the same places, and none that is near enough to matter has them
    /// anywhere else.
    pub fn resting(&self, captured: Instant) -> Vec<Cover> {
        let before = self.readings.iter().rfind(|r| r.finished <= captured);
        let after = self.readings.iter().find(|r| r.started >= captured);
        let (Some(before), Some(after)) = (before, after) else {
            return Vec::new();
        };
        let located = self.located(captured);
        let places = |covers: &[Cover], cover: &Cover| -> Vec<Rect> {
            let same = |c: &&Cover| (c.window, c.key) == (cover.window, cover.key);
            covers.iter().filter(same).map(|c| c.rect).collect()
        };
        let rests = |c: &&Cover| {
            let known = places(&after.covers, c);
            let near = places(&located, c);
            places(&before.covers, c) == known
                && near.iter().all(|place| known.contains(place))
                && known.iter().all(|place| near.contains(place))
        };
        after.covers.iter().filter(rests).cloned().collect()
    }

    /// Whether a reading has begun so long after a frame captured at `captured` that it knows all
    /// places in it, and no later one can still find that a window had turned round by then.
    pub fn is_settled(&self, captured: Instant) -> bool {
        let is_late = |r: &&Entry| r.started >= captured + PLACES_BEHIND;
        let (Some(settled), Some(last)) =
            (self.readings.iter().find(is_late), self.readings.back())
        else {
            return false;
        };
        // The next reading can begin at the same time as the last one, when both use the same older
        // answer of an app.
        let mut tracks = self.tracks.values();
        last.started > settled.started
            && tracks.all(|track| {
                track
                    .may_have_turned()
                    .is_none_or(|since| settled.started < since)
            })
    }

    /// The windows that were open at `captured`, front to back, from the reading closest to it, and
    /// where the system had them then. Parts of the desktop are left out.
    pub fn windows(&self, captured: Instant) -> Vec<SeenWindow> {
        let distance = |r: &&Entry| r.started.max(captured) - r.started.min(captured);
        let closest = self.readings.iter().min_by_key(distance);
        let windows = closest.into_iter().flat_map(|reading| &reading.windows);
        let places = self.places.iter().rfind(|(_, at, _)| *at <= captured);
        let places = places.filter(|(_, at, _)| captured - *at <= NOTED_APART);
        let place = |id: u64| {
            let places = places.map(|(_, _, places)| places.iter());
            places
                .into_iter()
                .flatten()
                .find(|(window, _)| *window == id)
        };
        let windows = windows
            .filter(|w| w.desktop.is_none())
            .map(|window| SeenWindow {
                frame: place(window.id).map_or(window.frame, |(_, frame)| *frame),
                ..window.clone()
            });
        windows.collect()
    }

    /// Drops readings that no frame captured at or after `oldest` can need.
    pub fn forget_before(&mut self, oldest: Instant) {
        if let Some(first) = self.first_needed(oldest) {
            for i in 0..first {
                let reading = &self.readings[i];
                for window in &reading.windows {
                    if let Some(inside) = self.still_in(reading, window.id, &window.frame) {
                        self.still.insert(window.id, inside);
                    }
                }
            }
            self.readings.drain(..first);
        }
        // The last place before a frame's time counts as well.
        let from = oldest.checked_sub(SHOWN_BEFORE);
        let older = |(_, at, _): &&Noted| from.is_some_and(|from| *at < from);
        let older = self.places.iter().take_while(older).count();
        self.places.drain(..older.saturating_sub(1));
    }

    /// Everywhere the system had a window while a frame captured at `captured` may show it, and how
    /// far it went at most from one note to the next. It can have gone that far past a note before it
    /// turned round. `None` when nobody noted that often enough.
    fn frames_around(&self, id: u64, captured: Instant) -> Option<(Vec<Rect>, f64)> {
        let from = captured.checked_sub(SHOWN_BEFORE)?;
        let first = self
            .places
            .iter()
            .rposition(|(_, answered, _)| *answered <= from)?;
        let to = captured + SHOWN_AFTER;
        let count = self
            .places
            .range(first..)
            .position(|(asked, _, _)| *asked >= to)?;
        let near: Vec<_> = self.places.range(first..=first + count).collect();
        if near
            .windows(2)
            .any(|pair| pair[1].1 - pair[0].0 > NOTED_APART)
        {
            return None;
        }
        let mut frames: Vec<Rect> = Vec::new();
        let mut step: f64 = 0.0;
        let mut last: Option<Rect> = None;
        for (_, _, places) in near {
            let (_, frame) = places.iter().find(|(window, _)| *window == id)?;
            // What is anchored elsewhere than the top left moves differently when it gets another size.
            let other_size =
                |last: &Rect| (last.w - frame.w).abs() >= 0.5 || (last.h - frame.h).abs() >= 0.5;
            if !frame.is_usable() || frames.first().is_some_and(other_size) {
                return None;
            }
            if let Some(last) = last.replace(*frame) {
                step = step
                    .max((frame.x - last.x).abs())
                    .max((frame.y - last.y).abs());
            }
            if !frames.contains(frame) {
                frames.push(*frame);
            }
        }
        Some((frames, step))
    }

    /// Moves the covers of the windows in which nothing but the window moved during the readings
    /// `around` a frame captured at `captured` to where the system had those windows then. Those
    /// readings had them elsewhere, and the paths between them lead along the way. `vague` says
    /// whether `covers` hold the vague places as well.
    fn carry_along(
        &self,
        covers: &mut Vec<Cover>,
        around: RangeInclusive<usize>,
        captured: Instant,
        vague: bool,
    ) {
        if self.places.is_empty() {
            return;
        }
        let readings = || self.readings.range(around.clone());
        let mut windows: Vec<u64> = covers.iter().map(|cover| cover.window).collect();
        windows.sort_unstable();
        windows.dedup();
        for id in windows {
            let Some(carried) = self.carry(id, around.clone(), captured) else {
                continue;
            };
            let all = readings().flat_map(|r| r.covers.iter().chain(&r.vague).chain(&r.paths));
            let old: Vec<&Cover> = all.filter(|cover| cover.window == id).collect();
            covers.retain(|cover| !old.contains(&cover));
            covers.extend(carried.covers);
            if vague {
                covers.extend(carried.vague);
            }
        }
    }

    /// The covers of a window in which nothing but the window moved during the readings `around` a
    /// frame, where the system had the window then.
    ///
    /// They come from the latest reading during which the window stood still, because only then do
    /// the app's places fit the window's. Every reading around the frame has to have the same,
    /// relative to the window. One during which the window moved only roughly, but it makes all of
    /// the window doubtful, so that nothing of it is shown from the frame itself. Only what
    /// `locate` noticed moving doesn't count.
    fn carry(&self, id: u64, around: RangeInclusive<usize>, captured: Instant) -> Option<Carried> {
        let (frames, step) = self.frames_around(id, captured)?;
        let size = frames.first()?;
        let mut recent = self.readings.range(..=*around.end()).rev();
        let anchor = recent.find_map(|reading| self.still_in(reading, id, size));
        let anchor = anchor.as_ref().or_else(|| self.still.get(&id))?;
        if (anchor.frame.w - size.w).abs() >= 0.5 || (anchor.frame.h - size.h).abs() >= 0.5 {
            return None;
        }
        let mut moved = false;
        for reading in self.readings.range(around) {
            let inside = Inside::of(reading, id, size)?;
            if reading.moved.iter().any(|moved| moved.window == id) {
                return None;
            }
            if inside.is_same(anchor) {
                continue;
            }
            let is_lost = inside.covers.iter().all(|cover| cover.anywhere);
            let is_still = self.stood_still(reading, id, &inside.frame);
            if !(inside.is_moving() || is_lost && !is_still) || !inside.is_near(anchor) {
                return None;
            }
            moved = true;
        }
        let carried = |covers: &[Cover]| -> Vec<Cover> {
            let carried = covers.iter().map(|cover| {
                let places = frames.iter().map(|f| cover.rect.moved(f.x, f.y));
                let rect = places.reduce(|a, b| a.hull(&b)).unwrap_or(cover.rect);
                Cover {
                    rect: rect.inflated(step),
                    ..cover.clone()
                }
            });
            carried.collect()
        };
        let mut vague = anchor.vague.clone();
        if moved && let Some(example) = anchor.covers.first() {
            vague.push(Cover {
                rect: Rect::new(0.0, 0.0, size.w, size.h).inflated(BORDER),
                ..example.clone()
            });
        }
        Some(Carried {
            covers: carried(&anchor.covers),
            vague: carried(&vague),
            is_rough: frames.len() > 1,
        })
    }

    /// The covers of a window with the size of `size` in a reading during which it stood still.
    fn still_in(&self, reading: &Entry, id: u64, size: &Rect) -> Option<Inside> {
        let inside = Inside::of(reading, id, size)?;
        let is_still = !inside.is_moving() && self.stood_still(reading, id, &inside.frame);
        is_still.then_some(inside)
    }

    /// Whether the system had a window at `frame` all the time while a reading read it.
    fn stood_still(&self, reading: &Entry, id: u64, frame: &Rect) -> bool {
        let first = self
            .places
            .iter()
            .rposition(|(_, answered, _)| *answered <= reading.started);
        let Some(first) = first else {
            return false;
        };
        let mut previous: Option<Instant> = None;
        for (asked, answered, places) in self.places.range(first..) {
            let is_gap = previous.is_some_and(|previous| *answered - previous > NOTED_APART);
            let place = places.iter().find(|(window, _)| *window == id);
            if is_gap || place.map(|place| place.1) != Some(*frame) {
                return false;
            }
            if *asked >= reading.finished {
                return true;
            }
            previous = Some(*asked);
        }
        false
    }

    /// Covers a whole window, everywhere it was in the readings around a frame. Nothing when it is
    /// in `later`, the windows of another reading, but wasn't open yet in any of those.
    fn whole_window(
        &self,
        example: &Cover,
        later: &[SeenWindow],
        around: RangeInclusive<usize>,
        captured: Instant,
    ) -> Vec<Cover> {
        let is_it = |w: &&SeenWindow| w.id == example.window;
        let around = self.readings.range(around).flat_map(|r| &r.windows);
        let around: Vec<&SeenWindow> = around.filter(is_it).collect();
        if around.is_empty() && later.iter().any(|w| is_it(&w)) {
            return Vec::new();
        }
        let frames = around.iter().filter(|w| w.desktop.is_none());
        let frames = frames.map(|w| w.frame).filter(Rect::is_usable);
        let mut whole = frames.reduce(|a, b| a.hull(&b));
        // Then it is known where it was meanwhile.
        if whole.is_some()
            && let Some((frames, step)) = self.frames_around(example.window, captured)
        {
            let frames = frames.into_iter().map(|frame| frame.inflated(step));
            whole = frames.reduce(|a, b| a.hull(&b));
        }
        // The wallpaper is as large as the screen. All of it would hide the windows in front.
        let desktop = around.iter().filter_map(|w| w.desktop.as_ref()).flatten();
        let mut rects: Vec<Rect> = desktop.copied().chain(whole).collect();
        rects.iter_mut().for_each(|r| *r = r.inflated(BORDER));
        if rects.is_empty() {
            rects.push(example.rect);
        }
        let cover = |rect| Cover {
            rect,
            ..example.clone()
        };
        rects.into_iter().map(cover).collect()
    }

    /// Marks the windows that this reading can't read.
    ///
    /// Places can be late, so what the readings before said about such a window was never
    /// confirmed. It is settled once the window can be read again and nothing in it has moved.
    fn doubt(&mut self, now: &mut Entry) {
        let before = self.readings.back().map_or(&[][..], |r| &r.covers);
        for window in now.covers.iter().filter(|c| is_window(c)) {
            let is_here = |c: &&Cover| c.window == window.window && !is_window(c);
            self.unread.entry(window.window).or_insert_with(|| Unread {
                since: now.started,
                covers: before.iter().filter(is_here).cloned().collect(),
            });
            if !now.unsure.iter().any(|c| c.window == window.window) {
                now.unsure.push(window.clone());
            }
        }
        self.unread.retain(|&window, unread| {
            let here = || now.covers.iter().filter(|c| c.window == window);
            if here().any(is_window) {
                return true;
            }
            let covers: Vec<Cover> = here().cloned().collect();
            let steps = pair(&unread.covers, &covers);
            let is_still = |step: &Option<Step>| step.is_some_and(|s| s.shift.is_still());
            if covers.len() == unread.covers.len() && steps.iter().all(is_still) {
                let readings = self.readings.iter_mut().rev();
                for reading in readings.take_while(|r| r.started >= unread.since) {
                    // What else is unsure has nothing to do with this.
                    let is_settled = |c: &Cover| c.window == window && is_window(c);
                    reading.unsure.retain(|c| !is_settled(c));
                }
            }
            false
        });
    }

    /// Follows the covers of each window to where they are now, and returns the windows in which
    /// they turned round.
    fn follow(&mut self, now: &Entry) -> Vec<Turn> {
        let mut windows: HashMap<u64, Vec<Cover>> = HashMap::new();
        for cover in now.covers.iter().filter(|c| c.rect.is_usable()) {
            windows.entry(cover.window).or_default().push(cover.clone());
        }
        let mut turns = Vec::new();
        for (window, covers) in windows {
            let frame = frame_of(&now.windows, window);
            let new = Track::new(covers, frame, now.started, now.asked);
            match self.tracks.entry(window) {
                Vacant(entry) => {
                    entry.insert(new);
                }
                Occupied(mut entry) => {
                    turns.extend(entry.get_mut().follow(new, now.finished));
                }
            }
        }
        // While no secret is in view, a window may still be moving.
        self.tracks
            .retain(|_, track| now.started - track.followed <= PLACES_BEHIND);
        turns
    }

    /// The first reading that matters to a frame captured at `captured`: the last one that is
    /// certainly older, or one that started earlier but took even longer.
    fn first_needed(&self, captured: Instant) -> Option<usize> {
        let is_older = |r: &&Entry| r.finished + TEXT_AHEAD < captured;
        let last = self.readings.iter().rfind(is_older)?;
        self.readings
            .iter()
            .position(|r| r.finished >= last.finished)
    }
}

impl Entry {
    /// Works out how the covers of `before` turned into the covers of this reading. Those that are
    /// in `edited` turned up or vanished in their place.
    fn compare(&mut self, before: &Entry, edited: &[Cover]) {
        let steps = pair(&before.covers, &self.covers);
        let scrolls = scrolls(&steps, &self.covers);
        let room = |cover: &Cover| {
            let frames = [&before.windows, &self.windows].map(|w| frame_of(w, cover.window));
            frames.into_iter().flatten().reduce(|a, b| a.hull(&b))
        };
        // Along which axes the other secrets in the window moved.
        let moved = |cover: &Cover| {
            let here = self.covers.iter().zip(&steps);
            let shifts = here.filter_map(|(c, step)| {
                let step = step.filter(|_| c.window == cover.window)?;
                Some(step.shift)
            });
            shifts.fold((false, false), |(x, y), shift| {
                (x || shift.0.abs() > 1.0, y || shift.1.abs() > 1.0)
            })
        };
        let dragged = |cover: &Cover| {
            let (from, to) = (&before.windows, &self.windows);
            let frames = frame_of(from, cover.window).zip(frame_of(to, cover.window));
            frames.map_or(Shift::default(), |(from, to)| Shift::between(&from, &to))
        };

        let mut gone: Vec<Option<&Cover>> = before.covers.iter().map(Some).collect();
        let mut new = Vec::new();
        for (cover, step) in self.covers.iter().zip(&steps) {
            match step {
                Some(step) => gone[step.from] = None,
                None => new.push(cover),
            }
        }
        let gone: Vec<&Cover> = gone.into_iter().flatten().collect();
        // A page may have scrolled past something that neither reading listed.
        let replaced = replaced(&before.covers, &self.covers);
        self.unsure.extend(replaced.into_iter().cloned());

        for (i, (cover, step)) in self.covers.iter().zip(&steps).enumerate() {
            let (paths, arrived) = match step {
                Some(step) => {
                    let from = &before.covers[step.from].rect;
                    let path = from.hull(&cover.rect);
                    let overlaps = from.intersection(&cover.rect).is_some();
                    let continues = before.shifts[step.from].is_along(step.shift);
                    if step.agreed || step.only_copy {
                        self.shifts[i] = step.shift;
                    }
                    if is_window(cover)
                        || step.shift.is_still()
                        || step.agreed
                        || step.same_element
                        || (step.only_copy && overlaps)
                    {
                        // Also for a jump across the screen: a smooth scroll or a dragged window
                        // passes through everything in between, and frames show that.
                        (vec![path], false)
                    } else {
                        // Perhaps not the same copy: one may have scrolled out while another
                        // scrolled in. Or a suggestion was picked, and it moved from the list to
                        // the field where its beginning was already visible.
                        let [column, _] = lines(path, room(cover));
                        (vec![column], !overlaps && !continues)
                    }
                }
                None => {
                    let came_from = scrolls.get(&cover.window).map(|scroll| scroll.back());
                    let dragged = dragged(cover).back();
                    let paths = if edited.contains(cover) {
                        vec![cover.rect.hull(&dragged.applied(&cover.rect))]
                    } else {
                        unseen_paths(cover, &gone, came_from, moved(cover), dragged, room(cover))
                    };
                    // Typed on or shortened where the reading before covered the rest, so its
                    // beginning wasn't visible before.
                    let was_covered = |old: &&Cover| edited.contains(*old) && is_edited(old, cover);
                    let is_retyped = edited.contains(cover) && gone.iter().any(was_covered);
                    if is_retyped {
                        self.retyped.push(cover.clone());
                    }
                    (paths, !is_retyped)
                }
            };
            self.paths.extend(paths.into_iter().map(|rect| Cover {
                rect,
                ..cover.clone()
            }));
            if arrived && !is_window(cover) {
                self.arrivals.push(cover.clone());
            }
        }
        // A bar that a secret can be behind goes along with its window. When that gets another
        // size, nothing says where the bar went.
        for cover in before.vague.iter().chain(&self.vague) {
            let frames = [&before.windows, &self.windows].map(|w| frame_of(w, cover.window));
            let is_resized =
                |(from, to): (Rect, Rect)| (from.w - to.w).abs().max((from.h - to.h).abs()) > 1.0;
            if frames[0].zip(frames[1]).is_some_and(is_resized) {
                self.unsure.push(cover.clone());
            }
        }
        let then = before.vague.iter().map(|c| (c, dragged(c)));
        let now = self.vague.iter().map(|c| (c, dragged(c).back()));
        for (cover, by) in then.chain(now).filter(|(_, by)| !by.is_still()) {
            self.paths.push(Cover {
                rect: cover.rect.hull(&by.applied(&cover.rect)),
                ..cover.clone()
            });
        }
        for cover in gone {
            let went_to = scrolls.get(&cover.window).copied();
            let dragged = dragged(cover);
            let paths = if edited.contains(cover) {
                vec![cover.rect.hull(&dragged.applied(&cover.rect))]
            } else {
                unseen_paths(cover, &new, went_to, moved(cover), dragged, room(cover))
            };
            self.paths.extend(paths.into_iter().map(|rect| Cover {
                rect,
                ..cover.clone()
            }));
        }
    }

    /// Looks at the windows in which something moved while the secrets of `before` were located.
    ///
    /// When this reading sees the same secrets at least as far away, they only went on, and the
    /// paths from one reading to the other lead along there. Otherwise the window has turned round.
    /// Nothing says how far it went, or what came into view there, so all of it is covered.
    fn go_on(&mut self, before: &Entry) {
        let windows: HashSet<u64> = before.moved.iter().map(|moved| moved.window).collect();
        for window in windows {
            let secrets = |entry: &Entry| -> Vec<Cover> {
                let all = entry.covers.iter().chain(&entry.out_of_view);
                let here = all.filter(|c| c.window == window && !is_window(c));
                here.filter(|c| c.rect.is_usable()).cloned().collect()
            };
            let (old, new) = (secrets(before), secrets(self));
            let Some(example) = old.first() else { continue };
            let mut shifts: Vec<Option<Shift>> = vec![None; old.len()];
            let mut others = Vec::new();
            for (step, cover) in pair(&old, &new).into_iter().zip(&new) {
                match step {
                    Some(step) if step.agreed || step.only_copy => {
                        shifts[step.from] = Some(step.shift);
                    }
                    _ => others.push(cover),
                }
            }
            let known = shifts.iter().flatten().copied();
            let furthest = known.max_by(|a, b| a.length().total_cmp(&b.length()));

            let moved = || before.moved.iter().filter(|moved| moved.window == window);
            let went_on = |shift: Shift, moved: &Moved| {
                let ways = moved.from.ways_to(&moved.to).into_iter();
                ways.zip(shift.ways())
                    .all(|(seen, went)| seen <= went + 1.0)
            };
            let confirmed = furthest.filter(|&furthest| {
                moved().all(|moved| {
                    let is_it = |c: &Cover| c.rect.intersection(&moved.from).is_some();
                    let own = old.iter().zip(&shifts).filter(|(c, _)| is_it(c));
                    let has_come_back = |(cover, shift): (&Cover, &Option<Shift>)| match shift {
                        // Or it is in view again after it was gone.
                        Some(shift) => moved.gone || !went_on(*shift, moved),
                        // Someone typed there meanwhile.
                        None => others.iter().any(|other| is_edited(cover, other)),
                    };
                    went_on(furthest, moved) && !own.into_iter().any(has_come_back)
                })
            });
            let Some(furthest) = confirmed else {
                self.unsure.push(example.clone());
                continue;
            };

            let frames = [&before.windows, &self.windows].map(|w| frame_of(w, window));
            let room = frames.into_iter().flatten().reduce(|a, b| a.hull(&b));
            // One that is hidden at either end may have shown on the way.
            for (cover, shift) in old.iter().zip(&shifts) {
                let to = shift.unwrap_or(furthest).applied(&cover.rect);
                self.paths.push(Cover {
                    rect: within(cover.rect.hull(&to), room, cover.rect),
                    ..cover.clone()
                });
            }
        }
    }

    /// Covers how far this reading's paths may have gone past a turn.
    fn stretch(&mut self, turn: &Turn) {
        let inside = |cover: &&mut Cover| cover.window == turn.window;
        let further = match turn.reach {
            Reach::Further(further) => further,
            Reach::Lines => {
                let secrets = self.covers.iter().filter(|c| !is_window(c));
                let known = secrets.filter(|c| c.window == turn.window && c.rect.is_usable());
                let lines = known.flat_map(|cover| {
                    lines(cover.rect, turn.view).map(|rect| Cover {
                        rect,
                        ..cover.clone()
                    })
                });
                self.paths.extend(lines);
                return;
            }
            Reach::Window => {
                let example = self.paths.iter().find(|c| c.window == turn.window);
                self.unsure.extend(example.cloned());
                return;
            }
        };
        let mut example = None;
        for path in self.paths.iter_mut().filter(inside) {
            example.get_or_insert_with(|| path.clone());
            // An unknown place stays unknown.
            if path.rect.is_usable() {
                let longer = path.rect.hull(&further.applied(&path.rect));
                path.rect = within(longer, turn.view, path.rect);
            }
        }
        if let Some((example, view)) = example.zip(turn.view) {
            let edges = edges(&view, further).into_iter();
            self.paths.extend(edges.map(|rect| Cover {
                rect,
                ..example.clone()
            }));
        }
    }
}

/// Where the covers of a window were the last time that was clear, and how they got there.
struct Track {
    covers: Vec<Cover>,
    /// `None` when it is unknown.
    frame: Option<Rect>,
    motion: Option<Motion>,
    /// Whether they replaced everything that was covered before.
    replaced_all: bool,
    /// When the last reading started that saw them somewhere else, the first that saw them here,
    /// and the latest that did.
    unseen: Instant,
    seen: Instant,
    followed: Instant,
    /// When the last two of these were asked for. Readings that use an older answer of another app
    /// can start together, although these covers were read one after the other.
    seen_asked: Instant,
    followed_asked: Instant,
}

impl Track {
    fn new(covers: Vec<Cover>, frame: Option<Rect>, started: Instant, asked: Instant) -> Self {
        Self {
            covers,
            frame,
            motion: None,
            replaced_all: false,
            unseen: started,
            seen: started,
            followed: started,
            seen_asked: asked,
            followed_asked: asked,
        }
    }

    /// Whether they were in one place for longer than places are late.
    fn has_rested(&self) -> bool {
        self.followed - self.seen > PLACES_BEHIND
    }

    /// The start of the first reading whose paths [`Self::follow`] may still find too short.
    fn may_have_turned(&self) -> Option<Instant> {
        let since = if self.motion.is_some() {
            self.seen
        } else {
            self.followed
        };
        (!self.has_rested()).then_some(since)
    }

    /// Goes on to `new`, from a reading that ended at `finished`.
    fn follow(&mut self, mut new: Track, finished: Instant) -> Option<Turn> {
        let steps = pair(&self.covers, &new.covers);
        let trusted = steps.iter().flatten().filter(|s| s.agreed || s.only_copy);
        let shift = trusted
            .map(|step| step.shift)
            .max_by(|a, b| a.length().total_cmp(&b.length()));
        let Some(shift) = shift.or_else(|| rough_shift(&self.covers, &new.covers)) else {
            new.replaced_all = !replaced(&self.covers, &new.covers).is_empty();
            *self = new;
            return None;
        };
        if shift.is_still() {
            self.followed = new.seen;
            self.followed_asked = new.seen_asked;
            return None;
        }

        let rested = self.has_rested();
        let last = self.motion.filter(|_| !rested);
        let (unseen, seen, asked) = match last {
            Some(_) => (self.unseen, self.seen, self.seen_asked),
            None => (self.followed, self.followed, self.followed_asked),
        };
        let motion = Motion {
            shift,
            speed: shift.over(new.seen_asked - asked),
            speed_before: last.map_or(Shift::default(), |last| last.speed),
            longest: finished - unseen,
        };
        let reach = match last {
            Some(last) => Reach::Further(motion.past_turn(&last)),
            None if rested => Reach::Further(Shift::default()),
            None if self.replaced_all => Reach::Window,
            None => Reach::Lines,
        };
        let is_turn = !matches!(reach, Reach::Further(further) if further.is_still());
        let turn = is_turn.then(|| Turn {
            window: new.covers[0].window,
            since: seen,
            reach,
            // When the window itself moves, nothing comes into view in it.
            view: new.frame.filter(|_| new.frame == self.frame),
        });

        new.motion = Some(motion);
        new.unseen = self.followed;
        *self = new;
        turn
    }
}

/// One movement of the covers of a window.
#[derive(Clone, Copy)]
struct Motion {
    shift: Shift,
    /// How far it moves in a second, and how far it did in the movement before. Never negative.
    speed: Shift,
    speed_before: Shift,
    /// The most time that this movement can have taken.
    longest: Duration,
}

impl Motion {
    /// How much further than the place between them something can have gone when `last` turned
    /// into this motion. Zero along each axis on which it didn't turn round. When it goes on along one
    /// axis and stops along the other, nothing says whether it turned there, so that counts as well.
    ///
    /// At a steady speed `v`, going `o` past the turn and back while covering a distance `d` in a
    /// time `t` means `v * t = d + 2 * o`. The turn can lie in either of the two motions.
    fn past_turn(&self, last: &Motion) -> Shift {
        let along = |axis: fn(&Shift) -> f64| {
            let (from, to) = (axis(&last.shift), axis(&self.shift));
            // What is where it was before can have turned round halfway.
            if from.abs() <= 1.0 || to.abs() > 1.0 && from * to > 0.0 {
                return 0.0;
            }
            let speeds = [&self.speed, &last.speed, &last.speed_before].map(axis);
            let speed = speeds.into_iter().fold(0.0, f64::max);
            let past =
                |time: Duration, distance: f64| (speed * time.as_secs_f64() - distance.abs()) / 2.0;
            let past = past(last.longest, from).max(past(self.longest, to));
            past.max(0.0).copysign(from)
        };
        Shift(along(|s| s.0), along(|s| s.1))
    }
}

/// How far something may have gone between two readings, besides from one place to the other.
enum Reach {
    /// This much further than the place where it turned.
    Further(Shift),
    /// Any distance up, down or sideways, because it had just turned up and nothing says how fast
    /// it was.
    Lines,
    /// Anywhere, together with secrets that no reading listed. It had just replaced everything
    /// that was covered before, so the page is moving very fast.
    Window,
}

/// A window whose movement turned round between two readings, or may have.
struct Turn {
    window: u64,
    /// The start of the reading that first saw the place where it turned.
    since: Instant,
    reach: Reach,
    /// The frame of the window when only what is in it moved. Then something may have come into
    /// view at its edges and left again before any reading listed it.
    view: Option<Rect>,
}

/// The edges of a window where new text comes in when what is in it moves by `shift`.
fn edges(window: &Rect, shift: Shift) -> Vec<Rect> {
    let mut edges = Vec::new();
    let Shift(x, y) = shift;
    if y < 0.0 {
        edges.push(Rect::new(window.x, window.bottom() + y, window.w, -y));
    } else if y > 0.0 {
        edges.push(Rect::new(window.x, window.y, window.w, BARS * window.h + y));
    }
    if x < 0.0 {
        edges.push(Rect::new(window.right() + x, window.y, -x, window.h));
    } else if x > 0.0 {
        edges.push(Rect::new(window.x, window.y, BARS * window.w + x, window.h));
    }
    let inside = |edge: Rect| edge.intersection(window).map(|edge| edge.inflated(BORDER));
    edges.into_iter().filter_map(inside).collect()
}

/// How far something moved, right and down.
#[derive(Clone, Copy, Default, PartialEq)]
struct Shift(f64, f64);

impl Shift {
    /// Between the middles. While text moves, its place may be reported larger on all sides.
    fn between(from: &Rect, to: &Rect) -> Self {
        let middle = |rect: &Rect| (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
        let (from, to) = (middle(from), middle(to));
        Self(to.0 - from.0, to.1 - from.1)
    }

    fn applied(self, to: &Rect) -> Rect {
        to.moved(self.0, self.1)
    }

    fn back(self) -> Self {
        Self(-self.0, -self.1)
    }

    /// How far this is in a second along each axis, when it took `time`.
    fn over(self, time: Duration) -> Self {
        // Two readings that start together say nothing about speed.
        let seconds = time.as_secs_f64().max(0.001);
        Self(self.0.abs() / seconds, self.1.abs() / seconds)
    }

    /// Whether this is no more than rounding.
    fn is_still(self) -> bool {
        self.0.abs() <= 1.0 && self.1.abs() <= 1.0
    }

    /// How far this is left, right, up and down.
    fn ways(self) -> [f64; 4] {
        [-self.0, self.0, -self.1, self.1].map(|by| by.max(0.0))
    }

    fn is_along(self, other: Self) -> bool {
        self.0 * other.0 + self.1 * other.1 > 0.0
    }

    fn length(self) -> f64 {
        self.0.hypot(self.1)
    }
}

/// A cover that is taken to be a cover of the reading before.
#[derive(Clone, Copy)]
struct Step {
    from: usize,
    to: usize,
    shift: Shift,
    /// How many covers of the same window could have moved the same way, including this one.
    votes: usize,
    /// Whether most of them did, and no other movement explains as much.
    agreed: bool,
    /// Whether both readings saw this secret in the same element with the same text, so this is
    /// where it went.
    same_element: bool,
    /// The same, or both saw it only once in the window. Then there is nothing to mix it up with, but
    /// it can be a new copy in place of the old one.
    only_copy: bool,
}

/// Finds out which cover of `new` was which cover of `old`.
///
/// When a secret is on screen several times, the nearest copy is often the wrong one: a scroll
/// can move one row close to where another row was. What scrolls moves together, so the movement
/// that explains the most covers goes first, and distance decides between equals.
///
/// Covers in an unknown place are never paired, so they count as new and as gone.
fn pair(old: &[Cover], new: &[Cover]) -> Vec<Option<Step>> {
    let mut old_copies: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut new_copies: HashMap<u64, usize> = HashMap::new();
    let mut old_total: HashMap<u64, usize> = HashMap::new();
    let mut new_total: HashMap<u64, usize> = HashMap::new();
    for (i, cover) in old.iter().enumerate().filter(|(_, c)| c.rect.is_usable()) {
        old_copies.entry(cover.key).or_default().push(i);
        *old_total.entry(cover.window).or_default() += 1;
    }
    for cover in new.iter().filter(|c| c.rect.is_usable()) {
        *new_copies.entry(cover.key).or_default() += 1;
        *new_total.entry(cover.window).or_default() += 1;
    }

    let mut steps = Vec::new();
    let mut votes: HashMap<(u64, i64, i64), usize> = HashMap::new();
    let whole = |shift: Shift| (shift.0.round() as i32 as i64, shift.1.round() as i32 as i64);
    for (to, cover) in new.iter().enumerate().filter(|(_, c)| c.rect.is_usable()) {
        let Some(copies) = old_copies.get(&cover.key) else {
            continue;
        };
        for &from in copies {
            let shift = Shift::between(&old[from].rect, &cover.rect);
            let (x, y) = whole(shift);
            *votes.entry((cover.window, x, y)).or_default() += 1;
            let same_element = cover.element.is_some() && old[from].element == cover.element;
            steps.push(Step {
                from,
                to,
                shift,
                votes: 0,
                agreed: false,
                same_element,
                only_copy: same_element || (copies.len() == 1 && new_copies[&cover.key] == 1),
            });
        }
    }
    // Apps round the position of each piece of text on its own, so allow one unit.
    let votes: HashMap<(u64, i64, i64), usize> = votes
        .keys()
        .map(|&(window, x, y)| {
            let near = (x - 1..=x + 1).flat_map(|x| (y - 1..=y + 1).map(move |y| (window, x, y)));
            ((window, x, y), near.filter_map(|key| votes.get(&key)).sum())
        })
        .collect();
    for step in &mut steps {
        let window = new[step.to].window;
        let (x, y) = whole(step.shift);
        step.votes = votes[&(window, x, y)];
        // With many copies, some movements match by chance.
        let total = old_total.get(&window).max(new_total.get(&window));
        step.agreed = step.votes >= 2 && total.is_some_and(|total| step.votes * 2 > *total);
    }
    steps.sort_by(|a, b| {
        b.same_element
            .cmp(&a.same_element)
            .then(b.votes.cmp(&a.votes))
            .then(a.shift.length().total_cmp(&b.shift.length()))
    });
    // Evenly spaced copies, as in a table, look the same whether they moved up or down.
    let mut agreed: HashMap<u64, Option<Shift>> = HashMap::new();
    for step in steps.iter().filter(|s| s.agreed) {
        let window = new[step.to].window;
        let first = agreed.entry(window).or_insert(Some(step.shift));
        if first.is_some_and(|f| (f.0 - step.shift.0).hypot(f.1 - step.shift.1) > 4.0) {
            *first = None;
        }
    }
    for step in &mut steps {
        let window = new[step.to].window;
        step.agreed &= agreed.get(&window).is_some_and(Option::is_some);
    }

    let mut taken = vec![false; old.len()];
    let mut paired: Vec<Option<Step>> = vec![None; new.len()];
    for step in steps {
        if !taken[step.from] && paired[step.to].is_none() {
            taken[step.from] = true;
            paired[step.to] = Some(step);
        }
    }
    paired
}

/// How far the covers moved on average, for when it isn't clear which one went where. While a page
/// updates its places, a reading can see a secret at the old one and at the new one.
fn rough_shift(old: &[Cover], new: &[Cover]) -> Option<Shift> {
    let average = |covers: &[Cover], key: u64| {
        let same = covers.iter().filter(|c| c.key == key);
        let sum = same.fold((0.0, 0.0, 0.0), |(x, y, count), c| {
            (
                x + c.rect.x + c.rect.w / 2.0,
                y + c.rect.y + c.rect.h / 2.0,
                count + 1.0,
            )
        });
        (sum.2 > 0.0).then(|| Rect::new(sum.0 / sum.2, sum.1 / sum.2, 0.0, 0.0))
    };
    let shifts = new
        .iter()
        .filter_map(|c| Some(Shift::between(&average(old, c.key)?, &average(new, c.key)?)));
    let shifts: Vec<Shift> = shifts.collect();
    let count = shifts.len() as f64;
    let sum = shifts
        .into_iter()
        .reduce(|a, b| Shift(a.0 + b.0, a.1 + b.1))?;
    Some(Shift(sum.0 / count, sum.1 / count))
}

/// How far each window scrolled, if the secrets in it agree on that.
fn scrolls(steps: &[Option<Step>], covers: &[Cover]) -> HashMap<u64, Shift> {
    let moved = || steps.iter().flatten().filter(|s| !s.shift.is_still());
    let mut scrolls = HashMap::new();
    for step in moved().filter(|s| s.agreed) {
        scrolls.insert(covers[step.to].window, step.shift);
    }
    // A reading takes time, so whatever was read last may have moved further than the rest.
    for step in moved().filter(|s| s.only_copy) {
        if let Some(scroll) = scrolls.get_mut(&covers[step.to].window)
            && step.shift.is_along(*scroll)
            && step.shift.length() > scroll.length()
        {
            *scroll = step.shift;
        }
    }
    scrolls
}

/// Where a cover may have been before it was first seen, or after it was last seen, up to the
/// neighbouring reading. `others` are the covers that only the other reading has. `scroll` points
/// the way this one came from or went. Without that, `moved` says whether anything else in the
/// window went sideways, and whether anything went up or down. `dragged` is how far the window
/// itself did, and `room` is where it was in both readings.
fn unseen_paths(
    cover: &Cover,
    others: &[&Cover],
    scroll: Option<Shift>,
    moved: (bool, bool),
    dragged: Shift,
    room: Option<Rect>,
) -> Vec<Rect> {
    let rect = cover.rect;
    if is_window(cover) || !rect.is_usable() {
        return vec![rect];
    }
    let others = || others.iter().filter(|o| o.window == cover.window);
    // It may have been in a window that the other reading couldn't read, and that window may
    // have moved. All of the window is covered, so what lies inside it needs no more.
    if others().any(|o| is_window(o)) {
        let path = others()
            .filter(|o| is_window(o) && o.rect.is_usable() && !o.rect.holds(&rect))
            .fold(rect, |path, window| path.hull(&window.rect));
        return vec![path];
    }
    if let Some(Shift(x, y)) = scroll {
        // Twice as far, because the secrets that showed it were read at other moments.
        let path = rect.hull(&rect.moved(2.0 * x, 2.0 * y));
        return vec![within(path, room, rect)];
    }
    let carried = rect.hull(&dragged.applied(&rect));
    // Text that is being typed or edited turns into another secret in the same line.
    if others().any(|o| is_edited(o, cover)) {
        return vec![carried];
    }
    let [column, row] = lines(carried, room);
    match moved {
        (false, true) => vec![column],
        (true, false) => vec![row],
        _ => vec![column, row],
    }
}

/// Where a window is. `None` when that is unknown.
fn frame_of(windows: &[SeenWindow], id: u64) -> Option<Rect> {
    let window = windows.iter().find(|window| window.id == id)?;
    Some(window.frame).filter(Rect::is_usable)
}

/// Everything above and below, and everything to both sides, for a secret that moved an unknown
/// distance inside `room`. Pages scroll, and messages slide in from the side.
fn lines(rect: Rect, room: Option<Rect>) -> [Rect; 2] {
    let far = 2.0 * ANY_DISTANCE;
    let column = Rect::new(rect.x, rect.y - ANY_DISTANCE, rect.w, rect.h + far);
    let row = Rect::new(rect.x - ANY_DISTANCE, rect.y, rect.w + far, rect.h);
    [column, row].map(|line| within(line, room, rect))
}

/// The part of a path inside the window it belongs to. Always includes `known`, where the secret
/// was seen.
fn within(path: Rect, room: Option<Rect>, known: Rect) -> Rect {
    match room {
        Some(room) => {
            let shown = path.intersection(&room.inflated(BORDER));
            known.hull(&shown.unwrap_or(known))
        }
        None => path,
    }
}

/// One cover of each window in which nothing is left of what was covered before.
fn replaced<'a>(before: &[Cover], now: &'a [Cover]) -> Vec<&'a Cover> {
    let mut examples: Vec<&Cover> = Vec::new();
    for cover in now {
        if !examples.iter().any(|e| e.window == cover.window) {
            examples.push(cover);
        }
    }
    examples.retain(|example| {
        let here = |cover: &&Cover| cover.window == example.window;
        let is_left = |old: &Cover| {
            let is_same = |c: &Cover| c.key == old.key || is_window(c) || is_edited(c, old);
            is_window(old) || now.iter().filter(here).any(is_same)
        };
        let mut old = before.iter().filter(here).peekable();
        old.peek().is_some() && !old.any(is_left)
    });
    examples
}

/// Whether two secrets are in the same line and overlap, as when one was typed on.
fn is_edited(a: &Cover, b: &Cover) -> bool {
    let (a, b) = (&a.rect, &b.rect);
    a.intersection(b).is_some() && Shift(a.y - b.y, a.h - b.h).is_still()
}

fn is_window(cover: &Cover) -> bool {
    matches!(cover.reason, CoverReason::Window(_))
}

/// Leaves out covers that lie inside another cover for the same thing. A known place stays when it
/// is inside of an unknown one.
fn without_repeats(mut covers: Vec<Cover>) -> Vec<Cover> {
    let area = |cover: &Cover| cover.rect.w * cover.rect.h;
    covers.sort_by(|a, b| a.key.cmp(&b.key).then(area(b).total_cmp(&area(a))));
    let mut kept: Vec<Cover> = Vec::with_capacity(covers.len());
    for cover in covers {
        let repeated = kept
            .iter()
            .rev()
            .take_while(|k| k.key == cover.key)
            .any(|k| k.rect.holds(&cover.rect) && (cover.anywhere || !k.anywhere));
        if !repeated {
            kept.push(cover);
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use std::slice;

    use super::*;
    use crate::{Kind, Unreadable, Vague};

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// Readings with the milliseconds at which they start and finish.
    fn timeline_at(zero: Instant, readings: &[(u64, u64, &[Cover])]) -> Timeline {
        timeline_with(zero, &[], readings)
    }

    fn timeline_with(
        zero: Instant,
        windows: &[SeenWindow],
        readings: &[(u64, u64, &[Cover])],
    ) -> Timeline {
        let mut timeline = Timeline::new();
        for (started, finished, covers) in readings {
            timeline.push(CoverSet {
                started: zero + ms(*started),
                asked: zero + ms(*started),
                finished: zero + ms(*finished),
                windows: windows.to_vec(),
                covers: covers.to_vec(),
                out_of_view: Vec::new(),
                edited: Vec::new(),
                moved: Vec::new(),
                vague: Vec::new(),
            });
        }
        timeline
    }

    /// What is covered around readings that are a second apart, so far that how early or late
    /// the text is makes no difference. One more reading before them says the same as the first,
    /// so everything starts at rest.
    struct Slow(Instant, Timeline);

    impl Slow {
        fn new(readings: &[&[Cover]]) -> Self {
            Self::with(&[], readings)
        }

        /// The secrets are in window 1, which stays at `frame`.
        fn inside(frame: Rect, readings: &[&[Cover]]) -> Self {
            Self::with(&[seen(1, frame)], readings)
        }

        fn with(windows: &[SeenWindow], readings: &[&[Cover]]) -> Self {
            let zero = Instant::now();
            let readings: Vec<_> = (0..)
                .step_by(1000)
                .zip(readings[..1].iter().chain(readings))
                .map(|(started, covers)| (started, started + 10, *covers))
                .collect();
            Self(zero + ms(1000), timeline_with(zero, windows, &readings))
        }

        /// In a frame captured during reading `i`.
        fn during(&self, i: u64) -> Vec<Rect> {
            rects(&self.1, self.0 + ms(i * 1000 + 5))
        }

        /// In a frame captured between reading `i` and the next.
        fn after(&self, i: u64) -> Vec<Rect> {
            rects(&self.1, self.0 + ms(i * 1000 + 400))
        }
    }

    fn seen(id: u64, frame: Rect) -> SeenWindow {
        SeenWindow {
            id,
            app: "Example".into(),
            frame,
            desktop: None,
            unreadable: None,
        }
    }

    /// A secret 100 wide and 16 high.
    fn secret(key: u64, x: f64, y: f64) -> Cover {
        wide_secret(key, x, y, 100.0)
    }

    fn wide_secret(key: u64, x: f64, y: f64, w: f64) -> Cover {
        Cover {
            rect: Rect::new(x, y, w, 16.0),
            reason: CoverReason::Secret(Kind::Email),
            window: 1,
            app: "Example".into(),
            key,
            element: None,
            anywhere: false,
        }
    }

    fn anywhere(key: u64, room: Rect) -> Cover {
        Cover {
            rect: room,
            anywhere: true,
            ..secret(key, 0.0, 0.0)
        }
    }

    fn window(key: u64, x: f64, y: f64) -> Cover {
        Cover {
            rect: Rect::new(x, y, 400.0, 300.0),
            reason: CoverReason::Window(Unreadable::TimedOut),
            window: 1,
            app: "Example".into(),
            key,
            element: None,
            anywhere: true,
        }
    }

    fn rects(timeline: &Timeline, captured: Instant) -> Vec<Rect> {
        let Verdict::Checked(covers) = timeline.verdict(captured) else {
            panic!("the frame should be checked");
        };
        let mut rects: Vec<Rect> = covers.iter().map(|c| c.rect).collect();
        rects.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
        rects
    }

    /// Whether one of the covers hides all of `rect`.
    fn hides(covers: &[Rect], rect: Rect) -> bool {
        covers.iter().any(|c| c.holds(&rect))
    }

    /// Whether any cover touches `rect`.
    fn touches(covers: &[Rect], rect: Rect) -> bool {
        covers.iter().any(|c| c.intersection(&rect).is_some())
    }

    /// Each reading finds another window open, which can't be read. That says nothing about frames
    /// from before it opened, so the covered windows show which readings a frame uses.
    fn four_windows(zero: Instant, times: [(u64, u64); 4]) -> Timeline {
        let mut timeline = Timeline::new();
        for (id, (started, finished)) in (0..).zip(times) {
            let cover = Cover {
                window: id,
                ..window(id, id as f64 * 500.0, 0.0)
            };
            timeline.push(CoverSet {
                started: zero + ms(started),
                asked: zero + ms(started),
                finished: zero + ms(finished),
                windows: vec![seen(id, cover.rect)],
                covers: vec![cover],
                out_of_view: Vec::new(),
                edited: Vec::new(),
                moved: Vec::new(),
                vague: Vec::new(),
            });
        }
        timeline
    }

    fn used(timeline: &Timeline, captured: Instant) -> Option<Vec<u64>> {
        match timeline.verdict(captured) {
            Verdict::Checked(covers) => Some(covers.iter().map(|c| c.key).collect()),
            Verdict::Unchecked => None,
        }
    }

    #[test]
    fn a_frame_uses_the_readings_around_it() {
        let zero = Instant::now();
        let timeline = four_windows(zero, [(0, 10), (200, 210), (400, 410), (600, 610)]);
        let used = |at| used(&timeline, zero + ms(at));

        // A reading is older than a frame when it finished more than 100 before it.
        assert_eq!(used(0), None);
        assert_eq!(used(110), None);
        assert_eq!(used(111), Some(vec![0, 1, 2]));
        // When the second reading starts, while it runs, and when it finishes.
        assert_eq!(used(200), Some(vec![0, 1, 2]));
        assert_eq!(used(205), Some(vec![0, 1, 2]));
        assert_eq!(used(210), Some(vec![0, 1, 2]));
        // A reading is newer than a frame when it started at least 160 after it.
        assert_eq!(used(240), Some(vec![0, 1, 2]));
        assert_eq!(used(241), Some(vec![0, 1, 2, 3]));
        assert_eq!(used(310), Some(vec![0, 1, 2, 3]));
        assert_eq!(used(311), Some(vec![1, 2, 3]));
        assert_eq!(used(440), Some(vec![1, 2, 3]));
        assert_eq!(used(441), None);
    }

    #[test]
    fn a_frame_uses_an_older_reading_that_took_longer_than_the_next() {
        let zero = Instant::now();
        let timeline = four_windows(zero, [(0, 10), (200, 500), (210, 220), (700, 710)]);
        assert_eq!(used(&timeline, zero + ms(320)), Some(vec![0, 1, 2, 3]));
        assert_eq!(used(&timeline, zero + ms(321)), Some(vec![1, 2, 3]));
    }

    /// The app scrolled at 890. The reading at 900 already knows, but the frame at 950 still
    /// shows the old picture.
    #[test]
    fn a_secret_is_covered_where_it_was_while_the_picture_is_late() {
        let zero = Instant::now();
        let (old, new) = ([secret(1, 0.0, 100.0)], [secret(1, 0.0, 600.0)]);
        let timeline = timeline_at(zero, &[(0, 10, &old), (900, 910, &new), (1200, 1210, &new)]);
        assert!(hides(&rects(&timeline, zero + ms(950)), old[0].rect));
        assert!(hides(&rects(&timeline, zero + ms(1010)), old[0].rect));
        assert!(!touches(&rects(&timeline, zero + ms(1011)), old[0].rect));
    }

    /// The picture scrolled at 890. The reading at 1000 doesn't know yet, but the frame at 900
    /// already shows the new places.
    #[test]
    fn a_secret_is_covered_where_it_went_while_the_text_is_late() {
        let zero = Instant::now();
        let old = [secret(1, 0.0, 300.0), secret(2, 0.0, 500.0)];
        let new = [secret(1, 0.0, 200.0), secret(2, 0.0, 400.0)];
        let readings: [(u64, u64, &[Cover]); 3] =
            [(0, 10, &old), (1000, 1010, &old), (1060, 1070, &new)];

        let covers = rects(&timeline_at(zero, &readings), zero + ms(900));
        assert!(new.iter().all(|c| hides(&covers, c.rect)));
        // Until the third reading arrives, nobody can know.
        let early = timeline_at(zero, &readings[..2]);
        assert_eq!(early.verdict(zero + ms(900)), Verdict::Unchecked);
    }

    /// The same, but the reading at 1060, which is late enough for text, is still too early for
    /// places.
    #[test]
    fn a_secret_is_covered_where_it_went_while_its_place_is_late() {
        let zero = Instant::now();
        let old = [secret(1, 0.0, 300.0), secret(2, 0.0, 500.0)];
        let new = [secret(1, 0.0, 200.0), secret(2, 0.0, 400.0)];
        let covers =
            |readings: &[(u64, u64, &[Cover])]| rects(&timeline_at(zero, readings), zero + ms(900));

        let late = covers(&[(0, 10, &old), (1060, 1070, &old), (1420, 1430, &new)]);
        assert!(new.iter().all(|c| hides(&late, c.rect)));
        // Still in the old places 520 after the frame, so that is where the frame shows them.
        let still = covers(&[
            (0, 10, &old),
            (1060, 1070, &old),
            (1420, 1430, &old),
            (1500, 1510, &new),
        ]);
        assert!(new.iter().all(|c| !touches(&still, c.rect)));
    }

    /// The page scrolled before the frame at 900. The reading at 1060 still has the old place, and
    /// the next ones can't read the window until the new one is known.
    #[test]
    fn a_window_that_could_not_be_read_is_covered_unless_nothing_moved() {
        let zero = Instant::now();
        let frame = Rect::new(0.0, 0.0, 800.0, 600.0);
        let old = [secret(1, 50.0, 100.0)];
        let new = [secret(1, 50.0, 400.0)];
        let unreadable = [window(9, 0.0, 0.0)];
        let covers = |old_until: u64, unread_at: u64, then: &[Cover]| {
            let readings: [(u64, u64, &[Cover]); 6] = [
                (0, 10, &old),
                (old_until, old_until + 10, &old),
                (unread_at, unread_at + 10, &unreadable),
                (unread_at + 50, unread_at + 60, &unreadable),
                (unread_at + 100, unread_at + 110, then),
                (unread_at + 300, unread_at + 310, then),
            ];
            let timeline = timeline_with(zero, &[seen(1, frame)], &readings);
            rects(&timeline, zero + ms(900))
        };
        assert!(hides(&covers(1060, 1200, &new), frame));
        assert!(hides(&covers(1060, 1200, &[]), frame));
        assert_eq!(covers(1060, 1200, &old), [old[0].rect]);
        // The first reading that started at least 520 after the frame is the last that counts.
        assert!(hides(&covers(1060, 1420, &new), frame));
        let passed = Rect::new(600.0, 300.0, 100.0, 16.0);
        assert!(!touches(&covers(1420, 1500, &new), passed));
    }

    /// The frame leaves the buffer before any reading starts that is late enough for places.
    #[test]
    fn a_window_with_a_secret_is_covered_when_no_reading_is_late_enough_for_places() {
        let zero = Instant::now();
        let frame = Rect::new(0.0, 0.0, 800.0, 600.0);
        let place = [secret(1, 50.0, 100.0)];
        let covers = |last: u64| {
            let readings: [(u64, u64, &[Cover]); 3] = [
                (0, 10, &place),
                (1060, 1070, &place),
                (last, last + 10, &place),
            ];
            let timeline = timeline_with(zero, &[seen(1, frame)], &readings);
            rects(&timeline, zero + ms(900))
        };
        assert!(hides(&covers(1419), frame));
        assert_eq!(covers(1420), [place[0].rect]);
    }

    #[test]
    fn a_secret_that_scrolls_a_little_is_covered_along_the_way() {
        let covers = Slow::new(&[
            &[secret(1, 50.0, 100.0)],
            &[secret(1, 50.0, 90.0)],
            &[secret(1, 50.0, 90.0)],
        ]);
        let hull = Rect::new(50.0, 90.0, 100.0, 26.0);
        assert_eq!(covers.after(0), [hull]);
        assert_eq!(covers.during(1), [hull]);
        assert_eq!(covers.after(1), [Rect::new(50.0, 90.0, 100.0, 16.0)]);
    }

    /// All copies scroll up by 90, which puts the second and third closer to another copy's old
    /// place than to their own.
    #[test]
    fn copies_of_a_secret_are_paired_by_their_shared_movement() {
        let covers = Slow::new(&[
            &[100.0, 220.0, 400.0].map(|y| secret(1, 0.0, y)),
            &[10.0, 130.0, 310.0].map(|y| secret(1, 0.0, y)),
        ]);
        assert_eq!(
            covers.after(0),
            [10.0, 130.0, 310.0].map(|y| Rect::new(0.0, y, 100.0, 106.0))
        );
    }

    /// Rows of a table with the same address in each. All of them moving down by 20 looks the
    /// same as moving up by 30, with one row leaving and another coming in.
    #[test]
    fn evenly_spaced_copies_are_covered_whichever_way_they_moved() {
        let rows = |first: f64| [0.0, 50.0, 100.0, 150.0].map(|y| secret(1, 0.0, first + y));
        let covers = Slow::new(&[&rows(100.0), &rows(120.0), &rows(120.0)]);
        for y in [100.0, 110.0, 135.0, 150.0, 185.0, 235.0, 270.0] {
            let row = Rect::new(0.0, y, 100.0, 16.0);
            assert!(hides(&covers.after(0), row), "{y}");
        }
        // Standing still, only the rows are covered.
        assert_eq!(covers.after(1), rows(120.0).map(|c| c.rect));
    }

    #[test]
    fn a_jump_across_the_screen_covers_everything_in_between() {
        let covers = Slow::new(&[
            &[secret(1, 0.0, 0.0)],
            &[secret(1, 0.0, 0.0)],
            &[secret(1, 600.0, 800.0)],
            &[secret(1, 600.0, 800.0)],
        ]);
        let halfway = Rect::new(300.0, 400.0, 100.0, 16.0);
        assert!(hides(&covers.after(1), halfway));
        // Only while it could have been moving.
        assert!(!touches(&covers.after(0), halfway));
        assert!(!touches(&covers.after(2), halfway));
    }

    /// Dragged left by 100 and by 20, then right by 80. At 100 a second it went on to 140 and came
    /// back to 180 before the third reading.
    #[test]
    fn what_turns_round_between_readings_is_covered_as_far_as_it_can_have_gone() {
        let at = [300.0, 200.0, 180.0, 260.0, 260.0].map(|x| [wide_secret(1, x, 50.0, 200.0)]);
        let covers = Slow::new(&at.each_ref().map(|c| c.as_slice()));
        let turn = Rect::new(140.0, 50.0, 200.0, 16.0);
        assert!(hides(&covers.after(1), turn));
        assert!(hides(&covers.after(2), turn));
        // 100 a second for the 2.01 seconds from the start of the first of these readings to the
        // end of the last, less the 20 it is known to have gone, there and back.
        let [path] = covers.after(2)[..] else {
            panic!("more than one path");
        };
        assert!((path.x - 89.5).abs() < 0.001 && path.right() == 460.0);
        // Before that it only went left, and in the end it stands still.
        assert_eq!(covers.after(0), [Rect::new(200.0, 50.0, 300.0, 16.0)]);
        assert_eq!(covers.after(3), [at[4][0].rect]);
    }

    /// Dragged by 100 along both axes, then on along one of them. Along the other it went on by 50 as
    /// well and came back, so two readings have it at the same height or nearly so.
    #[test]
    fn what_turns_round_while_it_goes_on_along_the_other_axis_is_covered() {
        for off in [0.0, 1.0, -1.0] {
            let at = [
                (300.0, 300.0),
                (200.0, 400.0),
                (100.0, 400.0 + off),
                (0.0, 300.0),
            ];
            let down = at.map(|(x, y)| [secret(1, x, y)]);
            let covers = Slow::new(&down.each_ref().map(|c| c.as_slice())).after(1);
            assert!(
                hides(&covers, Rect::new(150.0, 449.0, 100.0, 16.0)),
                "{off}"
            );
            let right = at.map(|(x, y)| [secret(1, y, x)]);
            let covers = Slow::new(&right.each_ref().map(|c| c.as_slice())).after(1);
            assert!(
                hides(&covers, Rect::new(449.0, 150.0, 100.0, 16.0)),
                "{off}"
            );
        }
    }

    /// The page jumps by more than a line. The address moves with its element, unless it is
    /// another copy that came into view while the first one left.
    #[test]
    fn a_secret_is_followed_with_its_element() {
        let window = Rect::new(0.0, 0.0, 800.0, 600.0);
        let shown_by = |element: u64, y: f64| Cover {
            element: Some(element),
            ..secret(1, 50.0, y)
        };
        let covers = |to: &[Cover]| Slow::inside(window, &[&[shown_by(7, 300.0)], to]).after(0);
        let path = Rect::new(50.0, 200.0, 100.0, 116.0);
        let further = Rect::new(50.0, 500.0, 100.0, 16.0);

        assert_eq!(covers(&[shown_by(7, 200.0)]), [path]);
        assert!(hides(&covers(&[shown_by(8, 200.0)]), further));
    }

    /// Pushes readings of a window with two secrets, the first at `y`. Each has the milliseconds at
    /// which it starts, is asked for and finishes.
    fn scrolled(zero: Instant, readings: &[(u64, u64, u64, f64)]) -> Timeline {
        let mut timeline = Timeline::new();
        for &(started, asked, finished, y) in readings {
            timeline.push(CoverSet {
                started: zero + ms(started),
                asked: zero + ms(asked),
                finished: zero + ms(finished),
                windows: vec![seen(1, Rect::new(0.0, 0.0, 800.0, 600.0))],
                covers: vec![secret(1, 50.0, y), secret(2, 50.0, y + 30.0)],
                out_of_view: Vec::new(),
                edited: Vec::new(),
                moved: Vec::new(),
                vague: Vec::new(),
            });
        }
        timeline
    }

    /// Another app's answer was used again, so these readings start almost together. The page
    /// went up by 40 in 90 ms and then down by 30, which is no reason to cover all of the window.
    #[test]
    fn readings_that_start_together_do_not_make_a_turn_look_faster() {
        let zero = Instant::now();
        let readings = [
            (0, 0, 10, 300.0),
            (900, 900, 910, 300.0),
            (901, 990, 1000, 260.0),
            (902, 1070, 1080, 290.0),
            (1700, 1700, 1710, 290.0),
        ];
        let covers = rects(&scrolled(zero, &readings), zero + ms(950));
        assert!(hides(&covers, Rect::new(50.0, 250.0, 100.0, 60.0)));
        assert!(!touches(&covers, Rect::new(50.0, 100.0, 100.0, 16.0)));
    }

    /// The page went up by 1 per ms, turned at 1250 and came back. The readings saw the secrets
    /// right after they started, and then took long to finish.
    #[test]
    fn a_reading_that_ends_late_does_not_make_a_turn_look_slower() {
        let zero = Instant::now();
        let readings = [
            (0, 0, 10, 300.0),
            (1000, 1000, 1010, 300.0),
            (1060, 1060, 1260, 240.0),
            (1460, 1460, 1660, 260.0),
            (1860, 1860, 1870, 260.0),
        ];
        let covers = rects(&scrolled(zero, &readings), zero + ms(1250));
        assert!(hides(&covers, Rect::new(50.0, 50.0, 100.0, 16.0)));
    }

    /// Reading for two seconds before scrolling back is no turn: it had come to rest.
    #[test]
    fn what_rested_before_it_turned_went_no_further() {
        let at = [300.0, 200.0, 200.0, 200.0, 260.0].map(|x| [secret(1, x, 50.0)]);
        let covers = Slow::new(&at.each_ref().map(|c| c.as_slice()));
        assert_eq!(covers.after(3), [Rect::new(200.0, 50.0, 160.0, 16.0)]);
    }

    /// The same movement as above, but up and down inside a window that stands still. What comes
    /// into view at the bottom leaves again before the next reading.
    #[test]
    fn what_a_scroll_shows_while_it_turns_is_covered_at_the_edge() {
        let rows = |y: f64| [secret(1, 50.0, y), secret(2, 50.0, y + 30.0)];
        let at = [200.0, 100.0, 80.0, 160.0, 160.0].map(rows);
        let window = Rect::new(0.0, 0.0, 800.0, 300.0);
        let covers = Slow::inside(window, &at.each_ref().map(|c| c.as_slice()));
        let edge = Rect::new(0.0, 209.5, 800.0, 90.5);
        assert!(hides(&covers.after(1), edge) && hides(&covers.after(2), edge));
        let peeked = Rect::new(600.0, 250.0, 100.0, 16.0);
        assert!(!touches(&covers.after(0), peeked) && !touches(&covers.after(3), peeked));
    }

    /// Scrolled up by 100, by 20, then down by 80. Halfway through the third reading the page
    /// updated its places, so it has some secrets twice.
    #[test]
    fn a_turn_is_noticed_when_a_reading_saw_both_places() {
        let rows = |y: f64| vec![secret(1, 50.0, y), secret(2, 50.0, y + 30.0)];
        let both = [rows(180.0), rows(260.0)].concat();
        let zero = Instant::now();
        let timeline = timeline_with(
            zero,
            &[seen(1, Rect::new(0.0, 0.0, 800.0, 400.0))],
            &[
                (0, 10, &rows(300.0)),
                (200, 210, &rows(200.0)),
                (400, 410, &rows(180.0)),
                (600, 610, &both),
                (800, 810, &rows(260.0)),
                (1000, 1010, &rows(260.0)),
            ],
        );
        // Something came into view at the bottom meanwhile.
        let peeked = Rect::new(600.0, 370.0, 100.0, 16.0);
        assert!(hides(&rects(&timeline, zero + ms(350)), peeked));
    }

    /// The page scrolled further than its window is high, or another page opened.
    #[test]
    fn a_window_is_covered_while_everything_in_it_is_replaced() {
        let window = Rect::new(0.0, 0.0, 800.0, 400.0);
        let old = [secret(1, 50.0, 100.0), secret(2, 50.0, 200.0)];
        let new = [secret(3, 50.0, 150.0), secret(4, 50.0, 250.0)];
        let passed = Rect::new(600.0, 300.0, 100.0, 16.0);
        let covers = Slow::inside(window, &[&old, &old, &new, &new]);
        let hidden = [0, 1, 2].map(|i| hides(&covers.after(i), passed));
        assert_eq!(hidden, [false, true, false]);

        // One of them is still there, or another one is in its line.
        let some_left = [new[0].clone(), secret(2, 50.0, 20.0)];
        let edited = [secret(3, 50.0, 100.0), secret(4, 50.0, 200.0)];
        for next in [&some_left, &edited] {
            let covers = Slow::inside(window, &[&old, next]);
            assert!(!touches(&covers.after(0), passed));
        }
    }

    /// A message slides in from the right and out again.
    #[test]
    fn a_secret_that_slides_in_or_out_is_covered_to_both_sides() {
        let window = Rect::new(0.0, 0.0, 800.0, 400.0);
        let message = [secret(1, 600.0, 50.0)];
        let covers = Slow::inside(window, &[&[], &message, &message, &[], &[]]);
        let sliding = Rect::new(690.0, 50.0, 100.0, 16.0);
        let hidden = [0, 1, 2, 3].map(|i| hides(&covers.after(i), sliding));
        assert_eq!(hidden, [true, false, true, false]);
    }

    /// Only one other secret moved, which doesn't say how far the page scrolled, but which way. Its
    /// place is reported larger while it moves, which is no movement.
    #[test]
    fn a_new_secret_is_covered_along_the_way_that_another_moved() {
        let window = Rect::new(0.0, 0.0, 800.0, 400.0);
        let new = secret(2, 50.0, 300.0);
        let above = Rect::new(50.0, 20.0, 100.0, 16.0);
        let beside = Rect::new(690.0, 300.0, 100.0, 16.0);
        for (x, y, hidden) in [(0.0, 10.0, [true, false]), (10.0, 0.0, [false, true])] {
            let old = [secret(1, 200.0, 100.0)];
            let mut moved = secret(1, 200.0 + x, 100.0 + y);
            moved.rect = moved.rect.inflated(3.0);
            let covers = Slow::inside(window, &[&old, &[moved, new.clone()]]).after(0);
            assert_eq!([above, beside].map(|r| hides(&covers, r)), hidden);
        }
    }

    /// Nothing says how fast secrets were moving that have just turned up, so they may go anywhere
    /// and come back before a reading finds them in another place.
    #[test]
    fn what_moves_on_right_after_it_turned_up_may_have_been_anywhere() {
        let zero = Instant::now();
        let window = Rect::new(0.0, 0.0, 800.0, 400.0);
        let covers = |before: &[Cover], moved: u64| {
            let readings: [(u64, u64, &[Cover]); 6] = [
                (0, 10, before),
                (300, 310, &[secret(1, 50.0, 100.0)]),
                (moved - 100, moved - 90, &[secret(1, 50.0, 100.0)]),
                (moved, moved + 10, &[secret(1, 50.0, 110.0)]),
                (moved + 200, moved + 210, &[secret(1, 50.0, 110.0)]),
                (moved + 500, moved + 510, &[secret(1, 50.0, 110.0)]),
            ];
            let timeline = timeline_with(zero, &[seen(1, window)], &readings);
            // The reading at 300 is the last that is older than this frame.
            rects(&timeline, zero + ms(moved - 100))
        };
        let further = Rect::new(50.0, 300.0, 100.0, 16.0);
        let elsewhere = Rect::new(600.0, 300.0, 100.0, 16.0);

        // The first secret in the window.
        assert!(hides(&covers(&[], 900), further));
        assert!(!touches(&covers(&[], 900), elsewhere));
        // After a scroll so fast that it replaced everything, others may have passed as well.
        let other = [secret(2, 50.0, 200.0)];
        assert!(hides(&covers(&other, 900), window));
        // Places are at most 520 late, so by then it had come to rest.
        for before in [&[][..], &other] {
            assert_eq!(covers(before, 930), [Rect::new(50.0, 100.0, 100.0, 26.0)]);
        }
    }

    /// The window moves with what is in it.
    #[test]
    fn only_the_places_around_a_frame_are_located() {
        let room = Rect::new(0.0, 0.0, 800.0, 600.0);
        let [a, b, c] = [100.0, 200.0, 300.0].map(|y| [secret(1, 50.0, y)]);
        // One copy of it can be anywhere in the window, and another one is somewhere in that place.
        let other = secret(1, 50.0, 500.0);
        let both = [anywhere(1, room), other.clone()];
        let zero = Instant::now();
        let readings: [(u64, u64, &[Cover]); 4] = [
            (0, 10, &a),
            (1000, 1010, &b),
            (2000, 2010, &c),
            (3000, 3010, &both),
        ];
        let timeline = timeline_with(zero, &[seen(1, room)], &readings);
        let located = |at| -> Vec<Rect> {
            let located = timeline.located(zero + ms(at));
            located.iter().map(|c| c.rect).collect()
        };
        assert_eq!(located(400), [a[0].rect, b[0].rect]);
        assert_eq!(located(1400), [b[0].rect, c[0].rect]);
        // The reading at 1000 can still have an old place.
        assert_eq!(located(500), [a[0].rect, b[0].rect, c[0].rect]);
        assert_eq!(located(2400), [c[0].rect, other.rect]);
        // Everything on the way is covered all the same.
        assert!(hides(
            &rects(&timeline, zero + ms(500)),
            a[0].rect.hull(&b[0].rect)
        ));
    }

    #[test]
    fn a_secret_rests_when_the_readings_around_a_frame_agree_on_all_its_places() {
        let room = Rect::new(0.0, 0.0, 800.0, 600.0);
        let still = secret(1, 50.0, 100.0);
        let (from, to) = (secret(2, 50.0, 200.0), secret(2, 50.0, 230.0));
        let copies = [secret(3, 50.0, 300.0), secret(3, 50.0, 400.0)];
        let whole = anywhere(4, room);
        let [one, two] = copies.clone();
        let zero = Instant::now();
        let first = [still.clone(), from, one.clone(), whole.clone()];
        let second = [still.clone(), to.clone(), one.clone(), two.clone(), whole];
        let readings: [(u64, u64, &[Cover]); 3] = [
            (0, 10, &first),
            (1000, 1010, &second),
            (2000, 2010, &second),
        ];
        let timeline = timeline_with(zero, &[seen(1, room)], &readings);
        let resting = |at| timeline.resting(zero + ms(at));
        // One moved, one has a second place, and one can be anywhere in the window.
        assert_eq!(resting(500), slice::from_ref(&still));
        assert_eq!(resting(1500), [still, to, one, two]);
        // Nothing says yet that they stayed there.
        assert!(resting(2500).is_empty());

        // An app can be late to say that something has moved, so the next reading matters as well.
        let moved = [secret(1, 50.0, 130.0)];
        let first = [secret(1, 50.0, 100.0)];
        let readings: [(u64, u64, &[Cover]); 4] = [
            (0, 10, &first),
            (200, 210, &first),
            (300, 310, &moved),
            (1000, 1010, &moved),
        ];
        let timeline = timeline_with(zero, &[seen(1, room)], &readings);
        assert!(timeline.resting(zero + ms(120)).is_empty());
    }

    /// Without a reading that knows where behind the bar the secret is.
    #[test]
    fn a_secret_behind_a_bar_can_be_anywhere_there() {
        let bar = Rect::new(0.0, 0.0, 800.0, 90.0);
        let (above, below) = (secret(1, 50.0, 40.0), secret(1, 50.0, 300.0));
        let zero = Instant::now();
        let mut timeline = Timeline::new();
        let mut read = |at: u64, covers: &[Cover], window: u64| {
            timeline.push(CoverSet {
                started: zero + ms(at),
                asked: zero + ms(at),
                finished: zero + ms(at + 10),
                windows: vec![seen(1, HERE)],
                covers: covers.to_vec(),
                out_of_view: Vec::new(),
                edited: Vec::new(),
                moved: Vec::new(),
                vague: vec![Vague { window, area: bar }],
            });
        };
        // Something else is behind the bar at first, and the bar of another window at the end.
        read(0, slice::from_ref(&below), 1);
        read(1000, slice::from_ref(&below), 1);
        read(2000, slice::from_ref(&above), 1);
        read(3000, slice::from_ref(&above), 1);
        read(4000, slice::from_ref(&below), 1);
        read(5000, slice::from_ref(&below), 1);
        read(6000, slice::from_ref(&above), 2);
        read(7000, slice::from_ref(&above), 2);
        let is_covered = |at| hides(&rects(&timeline, zero + ms(at)), bar);
        // Also between the readings before and after.
        let covered = [400, 1500, 2500, 3500, 4500, 5500, 6400].map(is_covered);
        assert_eq!(covered, [false, true, true, true, false, false, false]);
        // It says nothing about where the secret is.
        let located = timeline.located(zero + ms(2500));
        assert!(located.contains(&above) && located.iter().all(|c| c.rect != bar));
    }

    #[test]
    fn a_bar_with_a_secret_behind_it_is_dragged_along() {
        let zero = Instant::now();
        let mut timeline = Timeline::new();
        for (at, down) in [(0, 0.0), (1000, 0.0), (2000, 200.0), (3000, 200.0)] {
            let bar = Rect::new(0.0, 100.0 + down, 800.0, 90.0);
            timeline.push(CoverSet {
                started: zero + ms(at),
                asked: zero + ms(at),
                finished: zero + ms(at + 10),
                windows: vec![seen(1, Rect::new(0.0, 100.0 + down, 800.0, 600.0))],
                covers: vec![secret(1, 50.0, 140.0 + down)],
                out_of_view: Vec::new(),
                edited: Vec::new(),
                moved: Vec::new(),
                vague: vec![Vague {
                    window: 1,
                    area: bar,
                }],
            });
        }
        let way = Rect::new(0.0, 100.0, 800.0, 290.0);
        let is_covered = |at| hides(&rects(&timeline, zero + ms(at)), way);
        assert_eq!([400, 1500, 2700].map(is_covered), [false, true, false]);
    }

    /// Its middle stays where it is, and the bar goes along with its upper edge.
    #[test]
    fn a_window_with_a_secret_behind_a_bar_is_covered_while_it_is_resized() {
        let zero = Instant::now();
        let mut timeline = Timeline::new();
        for (at, y, h) in [
            (0, 100.0, 1000.0),
            (1000, 100.0, 1000.0),
            (2000, 300.0, 600.0),
            (3000, 300.0, 600.0),
        ] {
            timeline.push(CoverSet {
                started: zero + ms(at),
                asked: zero + ms(at),
                finished: zero + ms(at + 10),
                windows: vec![seen(1, Rect::new(0.0, y, 800.0, h))],
                covers: vec![secret(1, 50.0, y + 40.0)],
                out_of_view: Vec::new(),
                edited: Vec::new(),
                moved: Vec::new(),
                vague: vec![Vague {
                    window: 1,
                    area: Rect::new(0.0, y, 800.0, 90.0),
                }],
            });
        }
        let between = Rect::new(400.0, 200.0, 300.0, 90.0);
        let is_covered = |at| hides(&rects(&timeline, zero + ms(at)), between);
        assert_eq!([400, 1500, 2700].map(is_covered), [false, true, false]);
    }

    #[test]
    fn nothing_is_added_to_the_covers_of_a_settled_frame() {
        let room = Rect::new(0.0, 0.0, 800.0, 600.0);
        // The page goes down and up again at different speeds, and rests in between.
        let mut y = 300.0;
        let steps = [
            40.0, 40.0, -10.0, -90.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 120.0, -120.0, 60.0, 0.0,
            -60.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ];
        let secrets = steps.map(|step| {
            y += step;
            [secret(1, 50.0, y), secret(2, 90.0, y + 60.0)]
        });
        // Every so many readings start together, because they use the same older answer of an app.
        for (pause, together) in [(90u64, 1), (170, 1), (260, 1), (530, 1), (90, 2), (170, 3)] {
            let zero = Instant::now();
            let starts = |i: u64| ms(i / together * together * pause);
            let end = (steps.len() as u64 - 1) / together * together * pause;
            let mut settled: HashMap<u64, Vec<Rect>> = HashMap::new();
            let mut timeline = Timeline::new();
            for (i, secrets) in (0..).zip(&secrets) {
                timeline.push(CoverSet {
                    started: zero + starts(i),
                    asked: zero + ms(i * pause),
                    finished: zero + ms(i * pause + 40),
                    windows: vec![seen(1, room)],
                    covers: secrets.to_vec(),
                    out_of_view: Vec::new(),
                    edited: Vec::new(),
                    moved: Vec::new(),
                    vague: Vec::new(),
                });
                for at in (200..end).step_by(10) {
                    let captured = zero + ms(at);
                    if timeline.is_settled(captured) {
                        let covers = rects(&timeline, captured);
                        let before = settled.entry(at).or_insert_with(|| covers.clone());
                        assert_eq!(*before, covers, "{at} ms, {together} every {pause} ms");
                    }
                }
            }
            // It doesn't take for ever.
            let last = settled.keys().max().unwrap();
            let longest = 520 + 2 * pause * together;
            assert!(last + longest >= end, "{together} every {pause} ms");
        }
    }

    #[test]
    fn a_dragged_window_takes_its_secrets_along() {
        let drag = |at: &[(f64, bool)]| {
            let zero = Instant::now();
            let mut timeline = Timeline::new();
            for (i, &(x, has_secret)) in at.iter().enumerate() {
                let started = zero + ms(i as u64 * 1000);
                let covers = has_secret.then(|| wide_secret(1, x, 50.0, 200.0));
                timeline.push(CoverSet {
                    started,
                    asked: started,
                    finished: started + ms(10),
                    windows: vec![seen(1, Rect::new(x, 0.0, 400.0, 300.0))],
                    covers: covers.into_iter().collect(),
                    out_of_view: Vec::new(),
                    edited: Vec::new(),
                    moved: Vec::new(),
                    vague: Vec::new(),
                });
            }
            Slow(zero, timeline)
        };
        // It turned at 140, outside every frame of the window that was read.
        let turned = drag(&[300.0, 200.0, 180.0, 260.0].map(|x| (x, true))).after(1);
        assert!(hides(&turned, Rect::new(140.0, 50.0, 200.0, 16.0)));
        // Nothing comes into view at its edges.
        assert!(!touches(&turned, Rect::new(500.0, 100.0, 100.0, 100.0)));

        // The secret appears on the way from 100 to 300, somewhere in the window.
        let new = drag(&[(100.0, false), (300.0, true)]).after(0);
        assert!(hides(&new, Rect::new(100.0, 200.0, 200.0, 16.0)));
    }

    #[test]
    fn an_unknown_distance_ends_at_the_edges_of_the_window() {
        let window = Rect::new(0.0, 60.0, 800.0, 300.0);
        let covers = Slow::inside(window, &[&[], &[secret(1, 50.0, 100.0)]]);
        // And 4 further, for the border.
        let column = Rect::new(50.0, 56.0, 100.0, 308.0);
        let row = Rect::new(-4.0, 100.0, 808.0, 16.0);
        assert_eq!(covers.after(0), [column, row]);
        // An app can show something outside its window.
        let covers = Slow::inside(window, &[&[], &[secret(1, 50.0, 400.0)]]);
        assert!(hides(&covers.after(0), Rect::new(50.0, 60.0, 100.0, 356.0)));
    }

    /// What is in one window moves up, which says nothing about the other window of the same app.
    #[test]
    fn two_windows_of_one_app_are_kept_apart() {
        let row = |key: u64, y: f64| secret(key, 0.0, y);
        let new = Cover {
            window: 2,
            ..secret(3, 600.0, 500.0)
        };
        let covers = Slow::new(&[
            &[row(1, 100.0), row(2, 200.0)],
            &[row(1, 60.0), row(2, 160.0), new],
        ]);
        let covers = covers.after(0);
        for y in [300.0, 700.0] {
            assert!(hides(&covers, Rect::new(600.0, y, 100.0, 16.0)), "{y}");
        }
    }

    #[test]
    fn lists_the_windows_of_the_closest_reading() {
        let zero = Instant::now();
        let mut timeline = Timeline::new();
        assert_eq!(timeline.windows(zero), []);
        for (id, started) in [(1, 0), (2, 100)] {
            timeline.push(CoverSet {
                started: zero + ms(started),
                asked: zero + ms(started),
                finished: zero + ms(started + 10),
                windows: vec![seen(id, Rect::new(0.0, 0.0, 10.0, 10.0))],
                covers: Vec::new(),
                out_of_view: Vec::new(),
                edited: Vec::new(),
                moved: Vec::new(),
                vague: Vec::new(),
            });
        }
        let at = |time| timeline.windows(zero + ms(time))[0].id;
        assert_eq!([at(0), at(49), at(51), at(100), at(500)], [1, 1, 2, 2, 2]);
    }

    /// Notifications are drawn by the desktop, which is no window to the user.
    #[test]
    fn covers_all_of_the_desktop_while_the_place_of_its_secret_can_be_late() {
        let screen = Rect::new(0.0, 0.0, 800.0, 600.0);
        let desktop = [SeenWindow {
            desktop: Some(vec![screen]),
            ..seen(1, screen)
        }];
        let place: &[Cover] = &[secret(1, 50.0, 100.0)];
        let zero = Instant::now();
        let mut readings = vec![(0, 10, place), (1000, 1010, place), (1400, 1410, place)];
        let checked = |readings: &[_]| {
            let timeline = timeline_with(zero, &desktop, readings);
            assert_eq!(timeline.windows(zero), []);
            rects(&timeline, zero + ms(1200))
        };
        assert!(hides(&checked(&readings), screen));
        readings.push((1800, 1810, place));
        assert!(!hides(&checked(&readings), screen));
    }

    #[test]
    fn covers_the_desktop_only_where_no_window_hides_it() {
        let front = Rect::new(200.0, 0.0, 600.0, 600.0);
        let visible = Rect::new(0.0, 0.0, 200.0, 600.0);
        let desktop = SeenWindow {
            desktop: Some(vec![visible]),
            ..seen(1, Rect::new(0.0, 0.0, 800.0, 600.0))
        };
        let file: &[Cover] = &[secret(1, 50.0, 100.0)];
        let zero = Instant::now();
        let readings = [(0, 10, file), (1000, 1010, file), (1400, 1410, file)];
        let timeline = timeline_with(zero, &[seen(2, front), desktop], &readings);
        let covers = rects(&timeline, zero + ms(1200));
        assert!(hides(&covers, visible));
        assert!(!touches(&covers, front.inflated(-BORDER)));
    }

    #[test]
    fn covers_the_window_while_a_secret_may_have_come_into_view() {
        let window = Rect::new(0.0, 0.0, 800.0, 600.0);
        let zero = Instant::now();
        let covers = |last: u64| {
            let mut timeline = Timeline::new();
            for started in [0, 1000, 1400, last] {
                timeline.push(CoverSet {
                    started: zero + ms(started),
                    asked: zero + ms(started),
                    finished: zero + ms(started + 10),
                    windows: vec![seen(1, window)],
                    covers: Vec::new(),
                    out_of_view: vec![secret(1, 50.0, 100.0)],
                    edited: Vec::new(),
                    moved: Vec::new(),
                    vague: Vec::new(),
                });
            }
            rects(&timeline, zero + ms(1200))
        };
        assert!(hides(&covers(1700), window));
        // Chromium must have said by then where it was.
        assert_eq!(covers(1720), []);
    }

    #[test]
    fn a_new_secret_is_covered_in_every_waiting_frame() {
        let place = [secret(1, 50.0, 100.0)];
        let covers = Slow::new(&[&[], &[], &[], &place, &place]);
        for i in 0..4 {
            assert!(hides(&covers.after(i), place[0].rect), "{i}");
        }
    }

    /// The reading at 400 is the first that started late enough after the frame at 200, and it doesn't
    /// have the address. So it wasn't in that frame, and later readings say nothing about where.
    #[test]
    fn a_secret_that_turned_up_after_a_frame_is_only_doubtful_there() {
        let room = Rect::new(0.0, 0.0, 800.0, 600.0);
        let new = secret(2, 50.0, 300.0);
        let below = Rect::new(50.0, 500.0, 100.0, 16.0);
        let zero = Instant::now();
        let located = |timeline: &Timeline, at| -> Vec<Rect> {
            timeline
                .located(zero + ms(at))
                .iter()
                .map(|c| c.rect)
                .collect()
        };
        let then = |second: &[Cover]| {
            let readings: Vec<(u64, u64, &[Cover])> = [0, 200, 400, 600, 800, 1000]
                .into_iter()
                .map(|at| {
                    (
                        at,
                        at + 10,
                        if at == 400 {
                            second
                        } else if at < 600 {
                            &[][..]
                        } else {
                            slice::from_ref(&new)
                        },
                    )
                })
                .collect();
            timeline_with(zero, &[seen(1, room)], &readings)
        };
        let timeline = then(&[]);
        // Its beginning may have been typed there, so it stays covered where it is.
        assert!(hides(&rects(&timeline, zero + ms(200)), new.rect));
        assert_eq!(located(&timeline, 200), []);
        // Nothing says where it came from, but not in that frame.
        assert!(!touches(&rects(&timeline, zero + ms(200)), below));
        // The reading at 600 is the first one late enough for the frame at 450.
        assert_eq!(located(&timeline, 450), [new.rect]);
        assert!(touches(&rects(&timeline, zero + ms(450)), below));

        // A window that the reading at 400 couldn't read may have had it.
        let timeline = then(&[window(9, 0.0, 0.0)]);
        assert_eq!(located(&timeline, 200), [new.rect]);
    }

    /// Someone types on an address after its beginning was found. What is typed later wasn't there
    /// before, but the beginning was visible before anything found it.
    #[test]
    fn what_is_typed_on_is_covered_only_from_the_reading_before() {
        let room = Rect::new(0.0, 0.0, 800.0, 600.0);
        let short = wide_secret(1, 50.0, 100.0, 40.0);
        let long = wide_secret(2, 50.0, 100.0, 60.0);
        let zero = Instant::now();
        let mut timeline = Timeline::new();
        for (started, covers, edited) in [
            (0, vec![], vec![]),
            (500, vec![], vec![]),
            (1500, vec![short.clone()], vec![short.clone()]),
            (2500, vec![long.clone()], vec![short.clone(), long.clone()]),
            (3500, vec![long.clone()], vec![]),
        ] {
            timeline.push(CoverSet {
                started: zero + ms(started),
                asked: zero + ms(started),
                finished: zero + ms(started + 10),
                windows: vec![seen(1, room)],
                covers,
                out_of_view: Vec::new(),
                edited,
                moved: Vec::new(),
                vague: Vec::new(),
            });
        }
        let typed_on = Rect::new(95.0, 100.0, 15.0, 16.0);
        for at in [200, 600, 1200] {
            let covers = rects(&timeline, zero + ms(at));
            assert!(hides(&covers, short.rect), "{at}");
            // Between the readings at 500 and 1500, more can have been there and deleted again.
            assert_eq!(touches(&covers, typed_on), at > 500, "{at}");
            let located = timeline.located(zero + ms(at));
            assert!(
                !located.iter().any(|c| touches(&[c.rect], typed_on)),
                "{at}"
            );
        }
        assert!(hides(&rects(&timeline, zero + ms(2000)), long.rect));
    }

    /// The end of an address is deleted right after a frame and typed again later. No reading saw it
    /// before that.
    #[test]
    fn what_was_deleted_and_typed_again_is_covered_before_that() {
        let room = Rect::new(0.0, 0.0, 800.0, 600.0);
        let short = wide_secret(1, 50.0, 100.0, 40.0);
        let long = wide_secret(2, 50.0, 100.0, 60.0);
        let zero = Instant::now();
        // The frame is at 1000. The first reading that knows all places in it starts at 1550. What is
        // left can be found long before the frame, right before it or right after it.
        let found = [0, 950, 1050];
        for (found, again) in found.into_iter().flat_map(|f| [(f, 1300), (f, 1700)]) {
            let mut timeline = Timeline::new();
            for started in (0..=3000).step_by(50) {
                let covers = match started {
                    _ if started < found => Vec::new(),
                    _ if started < again => vec![short.clone()],
                    _ => vec![long.clone()],
                };
                let edited = match started {
                    _ if started == again => vec![short.clone(), long.clone()],
                    _ if started == found => vec![short.clone()],
                    _ => Vec::new(),
                };
                timeline.push(CoverSet {
                    started: zero + ms(started),
                    asked: zero + ms(started),
                    finished: zero + ms(started + 10),
                    windows: vec![seen(1, room)],
                    covers,
                    out_of_view: Vec::new(),
                    edited,
                    moved: Vec::new(),
                    vague: Vec::new(),
                });
            }
            let covers = rects(&timeline, zero + ms(1000));
            assert!(
                hides(&covers, long.rect),
                "found at {found}, typed again at {again}"
            );
            // It may not have been there, so what looks as before still shows.
            let located = timeline.located(zero + ms(1000));
            assert!(
                located.iter().all(|c| c.rect == short.rect),
                "{found}, {again}"
            );
        }
    }

    /// The address is also in the page's header, so its key is nothing new. It is first found in
    /// a list of suggestions, and picking it moves it to the field where it was being typed.
    #[test]
    fn a_secret_picked_from_a_list_is_covered_where_it_was_typed() {
        let header = secret(1, 600.0, 10.0);
        let suggested = [header.clone(), secret(1, 50.0, 140.0)];
        let picked = [header.clone(), secret(1, 50.0, 100.0)];
        let covers = Slow::new(&[&[header], &suggested, &suggested, &picked]);
        for i in 0..3 {
            assert!(hides(&covers.after(i), picked[1].rect), "{i}");
        }
    }

    #[test]
    fn a_vanished_secret_stays_covered_until_a_later_reading_misses_it() {
        let place = [secret(1, 50.0, 100.0)];
        let covers = Slow::new(&[&place, &[], &[]]);
        assert!(hides(&covers.after(0), place[0].rect));
        assert!(hides(&covers.during(1), place[0].rect));
        assert_eq!(covers.after(1), []);
    }

    /// A smooth scroll shows the secret between the edge of the page and where it is first or
    /// last seen.
    #[test]
    fn a_secret_that_scrolls_in_or_out_is_covered_up_to_the_edge() {
        let place = [secret(1, 50.0, 500.0)];
        let covers = Slow::new(&[&[], &place, &place, &[], &[]]);
        let above = Rect::new(50.0, 100.0, 100.0, 16.0);
        let below = Rect::new(50.0, 700.0, 100.0, 16.0);
        for moving in [covers.after(0), covers.after(2)] {
            assert!(hides(&moving, above) && hides(&moving, below));
        }
        for resting in [covers.after(1), covers.after(3)] {
            assert!(!touches(&resting, above) && !touches(&resting, below));
        }
    }

    /// The rest of the list moves up by 40, so the new row came from below and the lost one left
    /// at the top. Nothing in between has to be covered.
    #[test]
    fn a_row_that_scrolls_in_with_others_is_covered_only_where_it_came_from() {
        let covers = Slow::new(&[
            &[1, 2, 3, 4].map(|i| secret(i, 0.0, 100.0 * i as f64)),
            &[2, 3, 4, 5].map(|i| secret(i, 0.0, 100.0 * i as f64 - 40.0)),
        ]);
        assert_eq!(
            covers.after(0),
            [
                // Out at the top: from 100, twice 40 up.
                Rect::new(0.0, 20.0, 100.0, 96.0),
                Rect::new(0.0, 160.0, 100.0, 56.0),
                Rect::new(0.0, 260.0, 100.0, 56.0),
                Rect::new(0.0, 360.0, 100.0, 56.0),
                // In at the bottom: from 460, twice 40 down.
                Rect::new(0.0, 460.0, 100.0, 96.0),
            ]
        );
    }

    /// Every letter makes it another secret. That must not look like scrolling.
    #[test]
    fn typing_on_covers_only_the_line() {
        let covers = Slow::new(&[
            &[wide_secret(1, 50.0, 100.0, 80.0)],
            &[wide_secret(2, 50.0, 100.0, 88.0)],
        ]);
        assert!(hides(&covers.after(0), Rect::new(50.0, 100.0, 88.0, 16.0)));
        assert!(!touches(
            &covers.after(0),
            Rect::new(0.0, 0.0, 1000.0, 100.0)
        ));
        assert!(!touches(
            &covers.after(0),
            Rect::new(0.0, 116.0, 1000.0, 1000.0)
        ));
    }

    /// What is covered in a frame from right after a reading that located secret 1 at `y`. `read` and `next` are the covers of that reading and the next one, and
    /// what was out of view.
    fn after_a_move(read: [&[Cover]; 2], y: f64, gone: bool, next: [&[Cover]; 2]) -> Vec<Rect> {
        let zero = Instant::now();
        let from = read.concat().iter().find(|c| c.key == 1).unwrap().rect;
        let moved = Moved {
            window: 1,
            from,
            to: Rect { y, ..from },
            gone,
        };
        let mut timeline = Timeline::new();
        for started in [0, 500, 1000, 1100, 1700] {
            let [covers, out_of_view] = if started > 1000 { next } else { read };
            timeline.push(CoverSet {
                started: zero + ms(started),
                asked: zero + ms(started),
                finished: zero + ms(started + 40),
                windows: vec![seen(1, HERE)],
                covers: covers.to_vec(),
                out_of_view: out_of_view.to_vec(),
                edited: Vec::new(),
                moved: Vec::from_iter((started == 1000).then_some(moved)),
                vague: Vec::new(),
            });
        }
        rects(&timeline, zero + ms(1050))
    }

    const HERE: Rect = Rect::new(0.0, 0.0, 800.0, 600.0);

    /// Its element is known.
    fn followed(key: u64, x: f64, y: f64) -> Cover {
        Cover {
            element: Some(key),
            ..secret(key, x, y)
        }
    }

    #[test]
    fn a_page_that_moved_on_after_a_reading_is_covered_only_along_the_way() {
        let read = [followed(1, 50.0, 300.0)];
        let next = [followed(1, 50.0, 150.0)];
        assert_eq!(
            after_a_move([&read, &[]], 200.0, false, [&next, &[]]),
            [Rect::new(50.0, 150.0, 100.0, 166.0)]
        );
    }

    /// Something that no reading listed may have come into view at the bottom.
    #[test]
    fn a_page_that_came_back_after_a_reading_is_covered() {
        let a = |y: f64| followed(1, 50.0, y);
        let b = |y: f64| followed(2, 300.0, y);
        for (seen, next) in [
            (200.0, vec![a(300.0)]),
            (200.0, vec![a(250.0)]),
            (200.0, vec![a(400.0)]),
            (200.0, vec![]),
            // The rest of the window isn't in the same list.
            (200.0, vec![a(300.0), b(350.0)]),
            // A letter was typed there as well.
            (200.0, vec![wide_secret(3, 50.0, 300.0, 108.0), b(350.0)]),
            (200.0, vec![b(500.0)]),
        ] {
            let covers = after_a_move([&[a(300.0), b(500.0)], &[]], seen, false, [&next, &[]]);
            assert!(hides(&covers, HERE), "{next:?}");
        }
    }

    #[test]
    fn a_secret_that_went_out_of_view_after_a_reading_says_little_about_the_rest() {
        let read = [followed(1, 50.0, 30.0), followed(2, 300.0, 500.0)];
        let covers = |next: &[Cover]| after_a_move([&read, &[]], 5.0, true, [next, &[]]);
        let below = Rect::new(400.0, 520.0, 400.0, 80.0);
        assert!(!touches(&covers(&[followed(2, 300.0, 300.0)]), below));
        assert!(hides(&covers(&[followed(2, 300.0, 500.0)]), HERE));
        // It is back, so the page has turned round.
        let back = [followed(1, 50.0, 4.0), followed(2, 300.0, 474.0)];
        assert!(hides(&covers(&back), HERE));
    }

    /// Both places are behind another window, but not everything between them.
    #[test]
    fn a_hidden_secret_that_moved_on_is_covered_along_the_way() {
        let secrets = |by: f64| {
            [
                followed(2, 300.0, 500.0 - by),
                followed(1, 50.0, 300.0 - by),
            ]
        };
        let (read, next) = (secrets(0.0), secrets(150.0));
        let covers = after_a_move(
            [&read[..1], &read[1..]],
            290.0,
            false,
            [&next[..1], &next[1..]],
        );
        assert!(hides(&covers, Rect::new(50.0, 150.0, 100.0, 166.0)));
        assert!(!hides(&covers, HERE));
    }

    /// Two rows show the same address. The upper one goes behind another window, and the lower one
    /// comes out from behind one where the upper one was.
    #[test]
    fn a_secret_that_moved_on_is_not_mixed_up_with_a_hidden_copy() {
        let row = |element: u64, y: f64| Cover {
            element: Some(element),
            ..secret(1, 50.0, y)
        };
        let covers = after_a_move(
            [&[row(1, 300.0)], &[row(2, 450.0)]],
            200.0,
            false,
            [&[row(2, 300.0)], &[row(1, 150.0)]],
        );
        assert!(hides(&covers, Rect::new(50.0, 150.0, 100.0, 166.0)));
        assert!(!hides(&covers, HERE));
    }

    /// The app still gave the old place 250 ms after the page had moved, and then no answer at all.
    #[test]
    fn a_page_that_came_back_while_it_was_unreadable_is_covered() {
        let zero = Instant::now();
        let there = followed(1, 50.0, 300.0);
        let unreadable = Cover {
            rect: HERE,
            ..window(9, 0.0, 0.0)
        };
        let mut timeline = Timeline::new();
        for started in [0, 800, 1250, 1450, 1650, 2300, 3000] {
            let moved = Moved {
                window: 1,
                from: there.rect,
                to: there.rect.moved(0.0, -100.0),
                gone: false,
            };
            let cover = if started == 1450 { &unreadable } else { &there };
            timeline.push(CoverSet {
                started: zero + ms(started),
                asked: zero + ms(started),
                finished: zero + ms(started + 40),
                windows: vec![seen(1, HERE)],
                covers: vec![Cover {
                    window: 1,
                    ..cover.clone()
                }],
                out_of_view: Vec::new(),
                edited: Vec::new(),
                moved: Vec::from_iter((started == 1250).then_some(moved)),
                vague: Vec::new(),
            });
        }
        assert!(hides(&rects(&timeline, zero + ms(1000)), HERE));
        assert_eq!(rects(&timeline, zero + ms(2450)), [there.rect]);
    }

    /// The first letters that look like a secret turn up as suddenly as a message that slides in.
    #[test]
    fn what_was_typed_or_deleted_is_covered_only_in_its_place() {
        let window = Rect::new(0.0, 0.0, 800.0, 400.0);
        let zero = Instant::now();
        let place = secret(1, 50.0, 100.0);
        let there = vec![place.clone()];
        for (before, now) in [(vec![], there.clone()), (there.clone(), vec![])] {
            let covers = |edited: &[Cover]| {
                let mut timeline = Timeline::new();
                for (started, covers, edited) in [
                    (0, &before, &[][..]),
                    (1000, &now, edited),
                    (2000, &now, &[]),
                ] {
                    timeline.push(CoverSet {
                        started: zero + ms(started),
                        asked: zero + ms(started),
                        finished: zero + ms(started + 10),
                        windows: vec![seen(1, window)],
                        covers: covers.clone(),
                        out_of_view: Vec::new(),
                        edited: edited.to_vec(),
                        moved: Vec::new(),
                        vague: Vec::new(),
                    });
                }
                rects(&timeline, zero + ms(900))
            };
            assert_eq!(covers(&there), [place.rect]);
            assert!(hides(&covers(&[]), Rect::new(50.0, 300.0, 100.0, 16.0)));
        }
    }

    #[test]
    fn an_unreadable_window_that_moved_is_covered_along_the_way() {
        let covers = Slow::new(&[&[], &[], &[window(9, 0.0, 0.0)], &[window(9, 600.0, 400.0)]]);
        assert_eq!(covers.after(2), [Rect::new(0.0, 0.0, 1000.0, 700.0)]);
        // Nobody types a window, so it isn't covered before it was there.
        assert_eq!(covers.after(0), []);
    }

    /// The window was dragged right while only one of the readings could read it.
    #[test]
    fn a_secret_is_covered_between_its_place_and_the_unreadable_window() {
        let readable: &[Cover] = &[secret(1, 50.0, 100.0)];
        let unreadable: &[Cover] = &[window(9, 300.0, 0.0)];
        for readings in [[readable, unreadable], [unreadable, readable]] {
            let covers = Slow::new(&readings).after(0);
            assert!(hides(&covers, Rect::new(190.0, 100.0, 100.0, 16.0)));
        }
    }

    /// Painting covers the whole picture for such a place, so it must not turn into a known one.
    #[test]
    fn an_unknown_place_stays_unknown() {
        for unknown in [Rect::new(f64::NAN, 0.0, 10.0, 10.0), Rect::default()] {
            let lost = Cover {
                rect: unknown,
                ..secret(1, 0.0, 0.0)
            };
            let known = [secret(1, 50.0, 100.0)];
            let covers = Slow::new(&[&known, &[lost], &known]);
            for covers in [covers.after(0), covers.during(1), covers.after(1)] {
                assert!(covers.iter().any(|r| !r.is_usable()));
            }
        }
    }

    #[test]
    fn forgetting_keeps_what_the_oldest_frame_needs() {
        let zero = Instant::now();
        let mut timeline = four_windows(zero, [(0, 10), (200, 210), (400, 410), (600, 610)]);
        // The second reading finished 100 before the frame, so it may not be older than it.
        timeline.forget_before(zero + ms(310));
        assert_eq!(used(&timeline, zero + ms(310)), Some(vec![0, 1, 2, 3]));

        timeline.forget_before(zero + ms(311));
        assert_eq!(used(&timeline, zero + ms(310)), None);
        assert_eq!(used(&timeline, zero + ms(311)), Some(vec![1, 2, 3]));
    }

    #[test]
    fn nothing_is_checked_after_clearing() {
        let mut covers = Slow::new(&[&[], &[]]);
        assert_eq!(covers.after(0), []);
        covers.1.clear();
        assert_eq!(covers.1.verdict(covers.0 + ms(400)), Verdict::Unchecked);
    }

    /// Apps choose their own names, and may change them while running.
    #[test]
    fn a_secret_is_followed_when_its_app_changes_its_name() {
        let renamed = Cover {
            app: "Example - 1 new message".into(),
            ..secret(1, 50.0, 90.0)
        };
        let covers = Slow::new(&[&[secret(1, 50.0, 100.0)], &[renamed]]);
        assert_eq!(covers.after(0), [Rect::new(50.0, 90.0, 100.0, 26.0)]);
    }

    /// A window 800 wide that stands at x 0, is dragged to x 400 from 100 to 500 ms, and stands
    /// there again. The system notes where it is every 5 ms, and one reading starts every 100 ms.
    /// Readings while it moves have the secret about where the window was, and doubt all of it.
    fn dragged(zero: Instant, place: impl Fn(u64) -> Option<Rect>) -> Timeline {
        let x = |t: u64| t.clamp(100, 500) as f64 - 100.0;
        let frame = |t: u64| Rect::new(x(t), 0.0, 800.0, 600.0);
        let mut timeline = Timeline::new();
        for at in (0..1200).step_by(5) {
            let windows = place(at).map(|frame| (1, frame)).into_iter().collect();
            let at = zero + ms(at);
            timeline.note_places(vec![Places {
                asked: at,
                answered: at,
                windows,
            }]);
        }
        for started in (0..1200).step_by(100) {
            let window = frame(started);
            let is_moving = (100..500).contains(&started);
            let vague = is_moving.then_some(Vague {
                window: 1,
                area: window,
            });
            timeline.push(CoverSet {
                started: zero + ms(started),
                asked: zero + ms(started),
                finished: zero + ms(started + 20),
                windows: vec![seen(1, window)],
                covers: vec![secret(1, window.x + 100.0, 100.0)],
                out_of_view: Vec::new(),
                edited: Vec::new(),
                moved: Vec::new(),
                vague: vague.into_iter().collect(),
            });
        }
        timeline
    }

    #[test]
    fn covers_move_along_with_a_dragged_window() {
        let zero = Instant::now();
        let x = |t: u64| t.clamp(100, 500) as f64 - 100.0;
        let timeline = dragged(zero, |t| Some(Rect::new(x(t), 0.0, 800.0, 600.0)));
        // At 300 the window is at 200, so the secret is at 300.
        let covers = rects(&timeline, zero + ms(300));
        assert!(hides(&covers, Rect::new(300.0, 100.0, 100.0, 16.0)));
        // Readings had the window further left, but it can't be there in this frame.
        assert!(!touches(&covers, Rect::new(60.0, 400.0, 10.0, 10.0)));
        assert!(!touches(&covers, Rect::new(120.0, 100.0, 10.0, 16.0)));
        let located = timeline.located(zero + ms(300));
        assert!(
            located
                .iter()
                .any(|c| c.rect.holds(&Rect::new(300.0, 100.0, 100.0, 16.0)))
        );
    }

    /// The first frame after the screen stood still can have pixels that are 50 ms newer than its
    /// time says.
    #[test]
    fn the_edge_of_a_dragged_window_is_covered_in_a_frame_that_is_newer_than_its_time() {
        let zero = Instant::now();
        let x = |t: u64| t.clamp(100, 500) as f64 - 100.0;
        let timeline = dragged(zero, |t| Some(Rect::new(x(t), 0.0, 800.0, 600.0)));
        let edge = Rect::new(x(350) + 800.0 - 18.0, 300.0, 18.0, 16.0);
        assert!(hides(&rects(&timeline, zero + ms(300)), edge));
    }

    #[test]
    fn a_dragged_window_is_covered_where_it_may_have_been_when_places_are_unsure() {
        let zero = Instant::now();
        let x = |t: u64| t.clamp(100, 500) as f64 - 100.0;
        let old = Rect::new(60.0, 400.0, 10.0, 10.0);
        // Nobody noted where it was for a while.
        let late = dragged(zero, |t| {
            let frame = Rect::new(x(t), 0.0, 800.0, 600.0);
            (!(250..300).contains(&t)).then_some(frame)
        });
        assert!(touches(&rects(&late, zero + ms(300)), old));
        // It got another size meanwhile.
        let resized = dragged(zero, |t| {
            let width = if t < 280 { 800.0 } else { 820.0 };
            Some(Rect::new(x(t), 0.0, width, 600.0))
        });
        assert!(touches(&rects(&resized, zero + ms(300)), old));
        // It turned round between two notes, which the step between them allows for.
        let turned = dragged(zero, |t| {
            let x = if (295..300).contains(&t) {
                x(t) + 30.0
            } else {
                x(t)
            };
            Some(Rect::new(x, 0.0, 800.0, 600.0))
        });
        let covers = rects(&turned, zero + ms(300));
        assert!(hides(&covers, Rect::new(300.0, 100.0, 130.0, 16.0)));
        // It is shaken. The longest step starts where it had been before.
        let shaken = dragged(zero, |t| {
            let x = match t {
                290 | 300 => 200.0,
                295 => 250.0,
                305 => 300.0,
                310 => 280.0,
                315 => 260.0,
                320 => 240.0,
                _ => x(t),
            };
            Some(Rect::new(x, 0.0, 800.0, 600.0))
        });
        // The furthest place noted ends at 1100.
        let covers = rects(&shaken, zero + ms(300));
        assert!(hides(&covers, Rect::new(1100.0, 300.0, 95.0, 16.0)));
    }
}
