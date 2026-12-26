//! Fills places that nobody can vouch for from pictures that viewers may see.

use std::{
    cell::OnceCell,
    cmp::Reverse,
    collections::{HashMap, HashSet},
    mem, ptr,
    rc::Rc,
    time::{Duration, Instant},
};

use crate::{
    Cover, Frame, HeldFrame, Rect, SeenWindow,
    follow::{Follower, Name, name},
    pages::{Moving, Pages, Sight, Spots, is_new, shows},
    paint::{covered_by_paint, is_whole, pixels_under},
};

/// Pictures are compared in cells of this many pixels.
const CELL: (usize, usize) = (64, 16);

/// Where that finds nothing, smaller and smaller ones do at the edges of what moves. What is left still
/// gets covered in cells of the size above, or its shape could show.
const FINE: [(usize, usize); 2] = [(16, 8), (16, 2)];

/// So many shades apart on average, nobody sees a difference in cells that small.
const FAINT: f32 = 24.0;

/// Pictures are compared by their brightness. A piece of something else that is as bright stands out
/// when its tint is further off than this many shades.
const TINT: i32 = 10;

/// How far the picture may have moved between two frames is tried for this many places at most.
const TRIES: usize = 4;

/// Two ways to move are enough for a page and a list in it.
const WAYS: usize = 2;

/// A window keeps its last picture when more than this part of it would be covered otherwise.
/// Later on, the last picture itself has large covers.
const MOST_COVERED: f64 = 0.2;

/// It goes on to do so until less than this is covered. With one limit, a page would stop and go on
/// with every other frame.
const FEW_COVERED: f64 = 0.15;

/// When this much is left after the first try, the smaller cells take too long and won't help.
const MOST_LEFT: f64 = 0.3;

/// How long it may do that.
const LONGEST: Duration = Duration::from_secs(3);

/// A cell that has to be covered again after less than this stays covered in between. What scrolls
/// by leaves other cells in every frame, and covers that come and go all the time are worse to look
/// at than slightly larger ones.
const HOLD: Duration = Duration::from_millis(300);

/// A secret can be so many pixels to the side of where readings have it.
const SIDEWAYS: usize = 100;

/// And so many above or below that when all readings have it at the same height.
const OFF_ROW: usize = 4;

const HAS_LAST: &str = "only a window with a last picture keeps that";

/// How far something moved from one picture to another, to the right and down.
pub(crate) type Way = (isize, isize);

/// Parts of places, each with the number of its place.
type Parts = Vec<(usize, Area)>;

/// Fills doubtful places of frames. The frames themselves only say how far the page in them has
/// scrolled, and where the secrets are. Every pixel that is filled in comes from a picture that
/// viewers may see, so a wrong guess can show an old part of a page but nothing that has to stay
/// hidden. Parts of several pictures could still add up to a secret that none of them shows, so
/// where a reading found one, nothing is filled.
///
/// A page can also scroll so fast that no such picture shows most of what goes by. Nobody can read
/// that either, so the window keeps its last picture until the page slows down.
#[derive(Default)]
pub struct Filler {
    /// What viewers saw last.
    seen: Option<Rc<Safe>>,
    /// The last one before something moved. While things move, parts get covered, and this still has
    /// them.
    whole: Option<Rc<Safe>>,
    /// A later frame, as they are going to see it.
    ahead: Option<Safe>,
    follower: Follower,
    pages: Pages,
    /// What the latest frame says about the next one.
    notes: Notes,
    /// Since when each window would have been covered too much.
    kept: HashMap<u64, Instant>,
    /// The last picture of each window that showed most of it. One that would be covered too much
    /// keeps that, and not a picture that has large covers itself.
    good: HashMap<u64, Rc<Safe>>,
    /// The cells that were covered a moment ago.
    left: HashMap<(usize, usize), Left>,
}

/// A cell with something left to cover.
struct Left {
    last: Instant,
    /// Whether that had stopped for a moment.
    came_back: bool,
}

/// A later frame, all that is covered in it, and the secrets of which the place in it is known.
pub struct Ahead {
    pub held: HeldFrame,
    pub covers: Vec<Cover>,
    pub resting: Vec<Cover>,
    /// Those in that frame.
    pub windows: Vec<SeenWindow>,
}

/// Where secrets may have moved, when that isn't covered as long as something else says where they are.
#[derive(Default)]
pub struct Loose {
    pub places: Vec<Cover>,
    /// The readings around the frame.
    pub readings: Vec<Sight>,
}

/// What was found out about a frame before viewers get to see it.
#[derive(Default)]
struct Notes {
    /// `None` when nothing was filled, or when a window kept its last picture.
    grey: Option<Grey>,
    /// Where the secrets are that were found in it.
    places: HashMap<Name, Vec<Area>>,
    /// What was filled in and is covered all the same, because of what is next to it.
    under: Vec<(Area, Vec<u8>)>,
    /// All covers that it needs, without those against flicker.
    needed: Option<Vec<Cover>>,
    /// How far most of it has moved.
    way: Way,
    /// Whether the place of everything in it was known without looking.
    is_still: bool,
    /// The windows in it, and those of which it shows most.
    windows: Vec<u64>,
    good: Vec<u64>,
    corners: Corners,
}

/// A picture that viewers may see, apart from what its covers hide.
struct Safe {
    /// Under covers, this has what viewers saw there before, or could have seen.
    frame: Frame,
    /// Those that it needs. Viewers may have seen larger ones.
    covers: Vec<Cover>,
    /// The parts under covers where there is no such thing.
    hidden: Vec<Area>,
    places: HashMap<Name, Vec<Area>>,
    /// The top left corner of each window in it.
    corners: Corners,
    grey: OnceCell<Grey>,
}

/// Where windows begin, in pixels from the top left of a picture.
type Corners = HashMap<u64, Way>;

impl Filler {
    /// Fills `doubtful` places of a frame, and returns everything that has to be covered in it, as
    /// `covers` do anyway. `ahead` is a later frame and all that is covered in it. `windows` are
    /// those in the frame, front to back.
    ///
    /// `rough` covers are in windows that moved, and hold everywhere that their secrets may be. When the
    /// frame shows how far the window went, only the exact places are covered.
    ///
    /// `loose` places are doubtful ones that aren't covered in windows in which every secret has an exact
    /// place, and then only those places are. In other windows, viewers get to see the last picture for a
    /// moment.
    ///
    /// `resting` are the secrets of which the place in it is known for sure. When the frame shows where
    /// another one is, that is covered as well.
    pub fn fill(
        &mut self,
        frame: &mut Frame,
        [mut covers, rough, mut doubtful]: [Vec<Cover>; 3],
        loose: Option<Loose>,
        resting: &[Cover],
        ahead: Option<Ahead>,
        windows: &[SeenWindow],
    ) -> Vec<Cover> {
        if self
            .seen
            .as_ref()
            .is_some_and(|seen| !seen.frame.is_like(frame))
        {
            self.forget();
        }
        self.notes = Notes::default();
        let is_exact = loose.is_some();
        if !is_exact {
            // A fallback frame breaks the sequence used to track scroll offsets.
            self.pages = Pages::default();
        }
        let Loose {
            places: mut loose,
            readings,
        } = loose.unwrap_or_default();
        let is_known = |covers: &[Cover]| areas(covers, frame).is_some();
        if ![&covers, &rough, &doubtful, &loose]
            .into_iter()
            .all(|covers| is_known(covers))
        {
            self.kept.clear();
            covers.extend(rough);
            covers.extend(doubtful);
            covers.extend(loose);
            return covers;
        }
        let mut resting = resting.to_vec();
        if is_exact {
            // What shows there could be what it is behind.
            resting.retain(|cover| shows(cover, &doubtful));
        }
        // Nothing else covers a secret that is found in the wrong place. The same text was below 0.2.
        let limit = if is_exact { ALIKE / 2.0 } else { ALIKE };
        let mut grey = None;
        if !loose.is_empty() {
            let grey = grey.insert(Grey::new(frame));
            // Readings can miss that a text moved. Then something else shows where they have it.
            resting.retain(|cover| {
                let Some(area) = Area::under(&cover.rect, frame) else {
                    return false;
                };
                let name = name(cover);
                self.follower.confirm(name, &[area], frame, grey, limit) != Some(false)
            });
        }
        self.notes.places = self.follower.learn(frame, &resting, frame.captured);
        self.look_ahead(ahead, frame.captured);
        self.notes.windows = windows.iter().map(|window| window.id).collect();
        self.notes.corners = corners(windows, frame);
        if doubtful.is_empty() && rough.is_empty() && loose.is_empty() {
            self.pages.rest(&self.notes.places);
            self.notes.is_still = true;
            self.notes.good.clone_from(&self.notes.windows);
            self.kept.clear();
            return covers;
        }
        let grey = grey.unwrap_or_else(|| Grey::new(frame));
        let dragged: HashSet<Name> = rough.iter().map(name).collect();
        let unsure = if is_exact { &mut loose } else { &mut doubtful };
        self.place(
            frame,
            &grey,
            &mut covers,
            rough,
            unsure,
            is_exact.then_some(limit),
        );
        let all: Vec<&Cover> = covers.iter().chain(&doubtful).chain(&loose).collect();
        let areas_of_all = all.iter().map(|cover| Area::under(&cover.rect, frame));
        let areas_of_all: Option<Vec<Area>> = areas_of_all.collect();
        let areas_of_all = areas_of_all.expect("all of them are in the frame");
        let all: Vec<(&Cover, Area)> = all.into_iter().zip(areas_of_all).collect();
        if let Some(first) = readings.first() {
            // What is behind something can look like that.
            self.follower.forget_all(|cover, seen| {
                let is_old = seen < first.started && is_new(name(cover), &readings);
                is_old || !shows(cover, &doubtful)
            });
        }
        let mut found = self.follow(frame, &grey, &all, windows, limit);
        if is_exact {
            // Pages can move far up or down between two readings, but nothing goes far to the side of all
            // of them.
            let is_near = |name: &Name, area: &Area| {
                let covers = readings.iter().flat_map(|r| &r.covers);
                let own = covers.filter(|c| self::name(c) == *name);
                let own: Vec<Area> = own.filter_map(|c| Area::under(&c.rect, frame)).collect();
                let Some(all) = own.iter().copied().reduce(Area::hull) else {
                    return true;
                };
                // While its window moves, a reading has everywhere that it was.
                let width = area.x.1 - area.x.0;
                let along = own
                    .iter()
                    .map(|then| then.x.0.max(then.x.1.saturating_sub(width)));
                let last = along.max().unwrap_or(all.x.0);
                // When all of them have it at one height, the page didn't go up or down either.
                let is_level = own.len() > 1 && own.iter().all(|then| then.y.0 == all.y.0);
                (all.x.0.saturating_sub(SIDEWAYS)..=last + SIDEWAYS).contains(&area.x.0)
                    && !(is_level && all.y.0.abs_diff(area.y.0) > OFF_ROW)
            };
            let is_wrong =
                |name: &Name, spots: &mut Spots| !spots.iter().all(|(_, area)| is_near(name, area));
            for (name, _) in found.extract_if(is_wrong) {
                self.follower.forget(name);
            }
        }
        for (name, spots) in &found {
            let places = spots.iter().map(|(_, area)| *area).collect();
            self.notes.places.insert(*name, places);
        }
        let mut lost = HashSet::new();
        if is_exact {
            let moving = Moving {
                frame,
                grey: &grey,
                seen: self.seen.as_deref().map(Safe::grey),
                windows,
                readings: &readings,
                vague: &doubtful,
                all: &all,
            };
            // Readings are too late to say where something is in a window that moves. What is around it
            // stays covered then.
            for name in dragged {
                self.notes.places.entry(name).or_default();
            }
            let known = &self.notes.places;
            let (placed, unplaced) = self.pages.place(&moving, known, &mut self.follower);
            lost = unplaced;
            // Nobody ever knew the places of these.
            let is_missing = |cover: &&Cover| cover.anywhere && !known.contains_key(&name(cover));
            lost.extend(loose.iter().filter(is_missing).map(|cover| cover.window));
            for (name, spots) in &placed {
                let places: Vec<Area> = spots.iter().map(|(_, area)| *area).collect();
                if !places.is_empty() {
                    self.notes.places.insert(*name, places);
                }
            }
            found.extend(placed);
            let moved: HashSet<u64> = loose.iter().map(|cover| cover.window).collect();
            // In the others, `covers` have every place already.
            lost.retain(|window| moved.contains(window));
            covers.retain(|cover| {
                let is_replaced = moved.contains(&cover.window) && !lost.contains(&cover.window);
                !(is_replaced && found.contains_key(&name(cover)))
            });
            found.retain(|name, _| moved.contains(&name.0));
            loose.retain(|cover| lost.contains(&cover.window));
            doubtful.append(&mut loose);
        }
        self.notes.places.retain(|_, places| !places.is_empty());
        covers.extend(found.into_values().flatten().map(|(cover, _)| cover));
        let known = areas(&covers, frame).zip(areas(&doubtful, frame));
        let (sure, places) = known.expect("all of them are in the frame");
        let ([left, needed], keeps) =
            self.fill_places(frame, grey, (&places, &sure), &doubtful, windows, &lost);
        let with = |left: Vec<(usize, Area)>| {
            let left = left.into_iter().map(|(i, area)| Cover {
                rect: area.covered(frame),
                ..doubtful[i].clone()
            });
            covers.iter().cloned().chain(left).collect::<Vec<Cover>>()
        };
        let (mut covers, mut needed) = (with(left), with(needed));
        // Later the page can show something else altogether. These pictures are large, too.
        self.good.retain(|window, good| {
            let since = self.kept.get(window).copied().unwrap_or(frame.captured);
            let is_brief = frame.captured.saturating_duration_since(since) < LONGEST;
            is_brief && since.saturating_duration_since(good.frame.captured) < LONGEST
        });
        for (window, area) in keeps {
            let seen = self.seen.clone().expect(HAS_LAST);
            let good = self
                .good
                .get(&window)
                .filter(|good| good.frame.is_like(frame));
            let last = good.cloned().unwrap_or(seen);
            let way = last.way_of(window, &self.notes.corners).unwrap_or_default();
            // What came into the frame meanwhile isn't in that picture.
            let then = area.shifted((-way.0, -way.1), frame);
            let shown = then.and_then(|then| then.shifted(way, frame));
            let example = doubtful.iter().find(|cover| cover.window == window);
            let example = example.expect("only doubtful windows keep their picture");
            for part in without(vec![area], shown.as_slice()) {
                let cover = Cover {
                    rect: part.covered(frame),
                    ..example.clone()
                };
                covers.push(cover.clone());
                needed.push(cover);
            }
            let Some(area) = shown else { continue };
            self.show_again(frame, &last, &area, way);
            covers = covers_again(frame, &last, &area, way, covers);
            needed = covers_again(frame, &last, &area, way, needed);
        }
        self.notes.needed = Some(needed);
        // What they cover is shown elsewhere or filled, and may be seen later.
        for (cover, area) in bridges(frame, &covers) {
            self.notes.under.push((area, cut_out(frame, &area)));
            covers.push(cover);
        }
        covers
    }

    /// Finds out how far windows went that moved, by what they look like. `rough` covers are for
    /// everywhere their secrets may be. Those become doubtful, and `covers` get the exact places. With a
    /// `limit`, the secrets have to look as they did before.
    fn place(
        &mut self,
        frame: &Frame,
        grey: &Grey,
        covers: &mut Vec<Cover>,
        rough: Vec<Cover>,
        doubtful: &mut Vec<Cover>,
        limit: Option<f32>,
    ) {
        let mut windows: HashMap<u64, Vec<Cover>> = HashMap::new();
        for cover in rough {
            windows.entry(cover.window).or_default().push(cover);
        }
        for (window, rough) in windows {
            let mut own = rough.clone();
            own.extend(doubtful.iter().filter(|c| c.window == window).cloned());
            let known = areas(&own, frame).zip(areas(covers, frame));
            let (places, sure) = known.expect("all of them are in the frame");
            let open = open(&places, &sure, frame, grey);
            let open: Vec<&Open> = open.iter().collect();
            // After a frame that shows an earlier picture again, only that one still says something.
            let good = self.good.get(&window);
            let sources =
                [self.whole.as_ref(), self.seen.as_ref(), good].map(|s| s.map(Rc::as_ref));
            let sources = sources.into_iter().chain([self.ahead.as_ref()]).flatten();
            let moved = sources
                .filter(|safe| safe.frame.is_like(frame))
                .find_map(|safe| {
                    let mut secrets: Vec<(&Cover, &Vec<Area>)> = Vec::new();
                    for cover in &rough {
                        if !secrets.iter().any(|(other, _)| name(other) == name(cover)) {
                            secrets.push((cover, safe.places.get(&name(cover))?));
                        }
                    }
                    let about = safe.way_of(window, &self.notes.corners)?;
                    let way = moved_near(grey, safe.grey(), &open, about)?;
                    let now = secrets.into_iter().map(|(cover, then)| {
                        let now = then.iter().filter_map(|area| area.shifted(way, frame));
                        let now: Vec<Area> = now.collect();
                        // The system knows about where the window was, so it can't be anywhere else.
                        let own = rough.iter().zip(&places);
                        let own = own.filter(|(other, _)| name(other) == name(cover));
                        let own: Vec<&Area> = own.map(|(_, place)| place).collect();
                        let is_inside = now
                            .iter()
                            .all(|area| own.iter().any(|place| place.holds(area)));
                        is_inside.then_some((cover, then, now))
                    });
                    now.collect::<Option<Vec<_>>>()
                });
            let is_there = |(cover, _, now): &(&Cover, &Vec<Area>, Vec<Area>)| {
                let own = limit.and_then(|limit| {
                    let name = name(cover);
                    self.follower.confirm(name, now, frame, grey, limit)
                });
                own != Some(false)
            };
            let moved = moved.filter(|secrets| secrets.iter().all(is_there));
            let Some(secrets) = moved else {
                covers.extend(rough);
                continue;
            };
            for (cover, then, now) in secrets {
                covers.extend(now.iter().map(|area| Cover {
                    rect: area.covered(frame),
                    ..cover.clone()
                }));
                // At the edge of the frame, only a part of it shows. That says too little about later
                // frames, but nothing else has to look for it in this one.
                let is_whole = now.len() == then.len()
                    && now.iter().zip(then).all(|(a, b)| a.size() == b.size());
                let known = if is_whole { now } else { Vec::new() };
                self.notes.places.insert(name(cover), known);
            }
            doubtful.extend(rough);
        }
    }

    /// Where the secrets are that readings found in more than one place or lost, if the frame says so.
    fn follow(
        &mut self,
        frame: &Frame,
        grey: &Grey,
        all: &[(&Cover, Area)],
        windows: &[SeenWindow],
        limit: f32,
    ) -> HashMap<Name, Spots> {
        /// Looking for more secrets than this takes too long.
        const MOST: usize = 8;
        let mut names: HashMap<Name, Vec<Area>> = HashMap::new();
        for (cover, area) in all {
            names.entry(name(cover)).or_default().push(*area);
            // As wide as the window, it stands for everything in there that may have moved.
            let is_wide = |w: &SeenWindow| w.id == cover.window && cover.rect.w >= w.frame.w;
            if windows.iter().any(is_wide) {
                for other in self.follower.in_window(cover.window) {
                    names.entry(other).or_default().push(*area);
                }
            }
        }
        names.retain(|name, _| !self.notes.places.contains_key(name) && self.follower.knows(*name));
        let mut names: Vec<(Name, Vec<Area>)> = names.into_iter().collect();
        names.sort_by_key(|(name, _)| Reverse(self.follower.last_seen(*name)));
        let found = names.into_iter().take(MOST).filter_map(|(name, areas)| {
            let places = self.follower.find(name, frame, grey, &areas, limit)?;
            Some((name, places))
        });
        found.collect()
    }

    /// Fills what can be filled. Returns what to cover, each part with the number of its place, first
    /// with and then without what is only covered against flicker, and the areas that have to keep
    /// their last picture. What is under the `sure` places doesn't matter.
    fn fill_places(
        &mut self,
        frame: &mut Frame,
        grey: Grey,
        (places, sure): (&[Area], &[Area]),
        doubtful: &[Cover],
        windows: &[SeenWindow],
        lost: &HashSet<u64>,
    ) -> ([Parts; 2], Vec<(u64, Area)>) {
        let mut open = open(places, sure, frame, &grey);
        let (seen, whole) = (self.seen.as_deref(), self.whole.as_deref());
        let is_seen = |safe: &Safe| seen.is_some_and(|seen| ptr::eq(seen, safe));
        let sources = [
            self.ahead.as_ref(),
            seen,
            whole.filter(|whole| !is_seen(whole)),
        ];
        let mut tried: Vec<(&Safe, Ways, f32)> = Vec::new();
        for safe in sources.into_iter().flatten() {
            if !safe.frame.is_like(frame) || open.iter().all(|open| open.parts.is_empty()) {
                continue;
            }
            let before = safe.grey();
            let ways = safe.ways(&grey, &open, &self.notes, doubtful);
            let found = open
                .iter()
                .map(|open| open.best(&grey, before, ways.of(open, doubtful), ALIKE));
            let found: Vec<Option<(f32, Way)>> = found.collect();
            let limit = limit(&open, &found);
            let mut count: HashMap<Way, usize> = HashMap::new();
            for (open, found) in open.iter_mut().zip(found) {
                if let Some((_, way)) = found.filter(|(off, _)| *off <= limit) {
                    open.fill(frame, safe, way);
                    if open.contrast > CONTRAST {
                        *count.entry(way).or_default() += 1;
                    }
                }
            }
            if is_seen(safe) {
                let most = count.into_iter().max_by_key(|(_, count)| *count);
                self.notes.way = most.map_or((0, 0), |(way, _)| way);
            }
            tried.push((safe, ways, limit));
        }

        // Without a last picture, there is nothing to keep.
        let has_last = seen.is_some_and(|seen| seen.frame.is_like(frame));
        let windows = if has_last { windows } else { &[] };
        let mut kept = HashMap::new();
        let mut keep = |frame: &Frame, left: &[(usize, Area)], most: f64| {
            let most = |window: u64| match self.kept.contains_key(&window) {
                _ if lost.contains(&window) => -1.0,
                true => FEW_COVERED,
                false => most,
            };
            let crowded = crowded(frame, doubtful, left, windows, most);
            let areas = crowded.into_iter().filter_map(|(window, areas)| {
                let since = self.kept.get(&window).copied();
                let since = since.unwrap_or(frame.captured);
                kept.insert(window, since);
                let is_brief = frame.captured.saturating_duration_since(since) < LONGEST;
                is_brief.then(|| areas.into_iter().map(move |area| (window, area)))
            });
            areas.flatten().collect::<Vec<(u64, Area)>>()
        };
        let left: Vec<(usize, Area)> = open.iter().flat_map(|o| o.parts.clone()).collect();
        let mut keeps = keep(frame, &left, MOST_LEFT);
        let kept_areas: Vec<Area> = keeps.iter().map(|(_, area)| *area).collect();
        for open in &mut open {
            open.leave_out(&kept_areas);
        }
        open.retain(|open| !open.parts.is_empty());
        // What is left where a picture looked the same was covered in that picture or outside of it.
        // That has the shape of covers, which viewers see anyway, and goes along with them.
        let mut matched = Vec::new();
        for open in open.iter_mut().filter(|open| open.matched) {
            open.origin = Some(matched.len());
            matched.push(open.parts.clone());
        }

        // The edges of what moves are inside of cells.
        for size in FINE {
            open = open
                .iter()
                .flat_map(|open| open.split(size, &grey))
                .collect();
            for open in &mut open {
                let faint = FAINT / (open.contrast + 1.0);
                let found = tried.iter().filter_map(|(safe, ways, limit)| {
                    let ways = ways.of(open, doubtful);
                    let (off, way) = open.best(&grey, safe.grey(), ways, limit.max(faint))?;
                    let has_tint = open.has_tint(frame, &safe.frame, way);
                    has_tint.then_some((off, *safe, way))
                });
                let mut found: Vec<(f32, &Safe, Way)> = found.collect();
                found.sort_by(|a, b| a.0.total_cmp(&b.0));
                for (_, safe, way) in found {
                    open.fill(frame, safe, way);
                }
            }
            open.retain(|open| !open.parts.is_empty());
        }

        // Smaller cells may still find all of it. Where they find only some, what is left could show
        // the shape of what is there, so all of it is covered.
        let mut is_left = vec![false; matched.len()];
        let mut cells: HashSet<(usize, usize)> = HashSet::new();
        for open in &open {
            match open.origin {
                Some(i) => is_left[i] = true,
                None => cells.extend(open.parts.iter().flat_map(|(_, area)| area.cells())),
            }
        }
        let exact = matched.into_iter().zip(is_left);
        let exact = exact.filter_map(|(parts, is_left)| is_left.then_some(parts));
        let exact: Vec<(usize, Area)> = exact.flatten().collect();
        let shapes = within(
            &tidied(exact.iter().map(|(_, area)| *area).collect()),
            places,
        );
        let mut needed = within(&merged(cells.iter().copied().collect()), places);
        needed.extend_from_slice(&shapes);
        keeps.extend(keep(frame, &needed, MOST_COVERED));
        self.kept = kept;
        let now = frame.captured;
        let last = seen.map(|seen| seen.frame.captured);
        let is_recent = |left: &Left| now.saturating_duration_since(left.last) < HOLD;
        self.left.retain(|_, left| is_recent(left));
        for &cell in &cells {
            let left = self.left.entry(cell).or_insert(Left {
                last: now,
                came_back: false,
            });
            left.came_back |= last.is_some_and(|last| left.last < last);
            left.last = now;
        }
        let covered = self.left.iter();
        let covered = covered.filter(|(_, left)| left.came_back || left.last == now);
        let mut left = within(&merged(covered.map(|(cell, _)| *cell).collect()), places);
        left.extend(shapes);
        // What is only covered because of what is next to it has been filled, and may be seen later.
        let mut unknown = runs(cells.into_iter().collect());
        unknown.extend(exact.into_iter().map(|(_, area)| area));
        let under = left.iter().map(|(_, area)| *area).collect();
        let kept_areas: Vec<Area> = keeps.iter().map(|(_, area)| *area).collect();
        let under = [&unknown, sure, &kept_areas]
            .into_iter()
            .fold(under, without);
        let is_good = |(window, _, share): &(&SeenWindow, Vec<Area>, f64)| {
            !self.kept.contains_key(&window.id) && *share <= FEW_COVERED
        };
        let good = shares(frame, doubtful, &left, windows)
            .into_iter()
            .filter(is_good);
        let good = good.map(|(window, _, _)| window.id).collect();
        self.notes.good = good;
        let under = under.into_iter().map(|area| (area, cut_out(frame, &area)));
        self.notes.under = under.collect();
        self.notes.grey = Some(grey);
        ([left, needed], keeps)
    }

    /// Shows a part of an earlier picture again, after its window went by `way`.
    fn show_again(&mut self, frame: &mut Frame, last: &Safe, area: &Area, way: Way) {
        // What viewers see doesn't match this frame anymore.
        self.notes.grey = None;
        self.notes.way = (0, 0);
        self.notes.places.clear();
        if let Some(then) = area.shifted((-way.0, -way.1), frame) {
            copy(frame, &last.frame, &then, way);
        }
    }

    /// Takes note of a picture that viewers get to see. `covers` are painted in it already.
    pub fn show(&mut self, frame: &Frame, covers: &[Cover]) {
        /// More parts than this take too long to go through.
        const MOST: usize = 200;
        let notes = mem::take(&mut self.notes);
        let before = self.seen.take().filter(|seen| seen.frame.is_like(frame));
        let Some(all) = areas(covers, frame) else {
            return;
        };
        let mut frame = frame.clone();
        for (area, pixels) in &notes.under {
            paste(&mut frame, area, pixels);
        }
        let under: Vec<Area> = notes.under.iter().map(|(area, _)| *area).collect();
        let open = without(all, &under);
        let mut hidden = open.clone();
        let mut old = Vec::new();
        if let Some(before) = before {
            for area in &open {
                let then = area.shifted((-notes.way.0, -notes.way.1), &frame);
                for part in without(then.into_iter().collect(), &before.hidden) {
                    if let Some(now) = part.shifted(notes.way, &frame) {
                        copy(&mut frame, &before.frame, &part, notes.way);
                        hidden = without(hidden, &[now]);
                        old.push(now);
                    }
                }
                if hidden.len() + old.len() > MOST {
                    hidden = open;
                    break;
                }
            }
        }
        let mut grey = notes.grey;
        for area in &old {
            if let Some(grey) = &mut grey {
                grey.renew(&frame, area);
            }
        }
        let seen = Rc::new(Safe {
            frame,
            covers: notes.needed.unwrap_or_else(|| covers.to_vec()),
            hidden,
            places: notes.places,
            corners: notes.corners,
            grey: grey.map_or_else(OnceCell::new, OnceCell::from),
        });
        if notes.is_still || self.whole.is_none() {
            self.whole = Some(seen.clone());
        }
        self.good.retain(|window, _| notes.windows.contains(window));
        for window in notes.good {
            self.good.insert(window, seen.clone());
        }
        self.seen = Some(seen);
    }

    /// Forgets everything, because other rules apply from now on.
    pub fn forget(&mut self) {
        *self = Self::default();
    }

    fn look_ahead(&mut self, ahead: Option<Ahead>, now: Instant) {
        let last = self.ahead.take();
        let Some(Ahead {
            held,
            covers,
            resting,
            windows,
        }) = ahead
        else {
            return;
        };
        let last = last.filter(|last| last.frame.captured == held.captured());
        let (frame, grey) = match last {
            Some(last) => (Some(last.frame), last.grey),
            None => (held.unpack(), OnceCell::new()),
        };
        self.ahead = frame.and_then(|frame| {
            let hidden = areas(&covers, &frame)?;
            Some(Safe {
                places: self.follower.learn(&frame, &resting, now),
                corners: corners(&windows, &frame),
                hidden,
                covers,
                frame,
                grey,
            })
        });
    }
}

/// All covers after a part of an earlier picture is shown again: in the area those of that picture,
/// which went by `way`, and `covers` around it.
fn covers_again(
    frame: &Frame,
    last: &Safe,
    area: &Area,
    way: Way,
    covers: Vec<Cover>,
) -> Vec<Cover> {
    let known = areas(&last.covers, frame).zip(areas(&covers, frame));
    let (then, now) = known.expect("all of them are in the frame");
    let part = |cover: &Cover, area: Area| Cover {
        rect: area.covered(frame),
        ..cover.clone()
    };
    let outside = covers.iter().zip(&now);
    let outside = outside.flat_map(|(cover, whole)| {
        let parts = whole.minus(area).into_iter();
        parts.map(|rest| part(cover, rest))
    });
    let inside = last.covers.iter().zip(&then);
    let inside = inside.filter_map(|(cover, whole)| {
        let now = whole.shifted(way, frame)?;
        Some(part(cover, now.and(area)?))
    });
    outside.chain(inside).collect()
}

/// Covers for the narrow strips between covers of a window. They look like cracks and show too little
/// to say anything. Each comes with what it paints.
fn bridges(frame: &Frame, covers: &[Cover]) -> Vec<(Cover, Area)> {
    /// Strips up to this many pixels wide.
    const NARROW: usize = 8;
    let Some(all) = areas(covers, frame) else {
        return Vec::new();
    };
    let is_narrow = |from: usize, to: usize| (1..=NARROW).contains(&to.saturating_sub(from));
    let own: Vec<(&Cover, Area)> = covers.iter().zip(all.iter().copied()).collect();
    let mut bridges = Vec::new();
    for (i, (cover, one)) in own.iter().enumerate() {
        let others = own[i + 1..]
            .iter()
            .filter(|(other, _)| other.window == cover.window);
        for (_, other) in others {
            let (top, bottom) = if one.y.0 <= other.y.0 {
                (one, other)
            } else {
                (other, one)
            };
            let (left, right) = if one.x.0 <= other.x.0 {
                (one, other)
            } else {
                (other, one)
            };
            let x = (one.x.0.max(other.x.0), one.x.1.min(other.x.1));
            let y = (one.y.0.max(other.y.0), one.y.1.min(other.y.1));
            let gap = if x.0 < x.1 && is_narrow(top.y.1, bottom.y.0) {
                Area {
                    x,
                    y: (top.y.1, bottom.y.0),
                }
            } else if y.0 < y.1 && is_narrow(left.x.1, right.x.0) {
                Area {
                    x: (left.x.1, right.x.0),
                    y,
                }
            } else {
                continue;
            };
            for part in without(vec![gap], &all) {
                let rect = part.covered(frame);
                bridges.push((
                    Cover {
                        rect,
                        ..(*cover).clone()
                    },
                    part,
                ));
            }
        }
    }
    bridges
}

/// How many pixels are in at least one of these.
fn size_together(areas: impl Iterator<Item = Area>) -> usize {
    let mut all: Vec<Area> = Vec::new();
    for area in areas {
        let mut new = vec![area];
        for other in all.iter().filter(|other| area.and(other).is_some()) {
            new = new.iter().flat_map(|part| part.minus(other)).collect();
        }
        all.extend(new);
    }
    all.iter().map(Area::size).sum()
}

/// Where covers get painted. `None` when a place is unknown, or when the frame is damaged.
fn areas(covers: &[Cover], frame: &Frame) -> Option<Vec<Area>> {
    if !is_whole(frame) || !frame.desktop.is_usable() {
        return None;
    }
    let areas = covers.iter().map(|cover| Area::under(&cover.rect, frame));
    areas.collect()
}

/// The windows of which more than `most` is `left` to cover, and their visible parts.
fn crowded(
    frame: &Frame,
    doubtful: &[Cover],
    left: &[(usize, Area)],
    windows: &[SeenWindow],
    most: impl Fn(u64) -> f64,
) -> Vec<(u64, Vec<Area>)> {
    let shares = shares(frame, doubtful, left, windows).into_iter();
    // One that can't be read stays covered, so its last picture would only get older.
    let is_crowded = |(window, _, share): &(&SeenWindow, Vec<Area>, f64)| {
        window.unreadable.is_none() && *share > most(window.id)
    };
    let crowded = shares.filter(is_crowded);
    crowded
        .map(|(window, visible, _)| (window.id, visible))
        .collect()
}

/// The visible parts of windows, and how much of them is `left` to cover.
fn shares<'a>(
    frame: &Frame,
    doubtful: &[Cover],
    left: &[(usize, Area)],
    windows: &'a [SeenWindow],
) -> Vec<(&'a SeenWindow, Vec<Area>, f64)> {
    let mut shares = Vec::new();
    let mut front: Vec<Area> = Vec::new();
    for window in windows.iter().filter(|window| window.desktop.is_none()) {
        let Some(whole) = Area::under(&window.frame, frame) else {
            continue;
        };
        let visible = without(vec![whole], &front);
        front.push(whole);
        let own = left
            .iter()
            .filter(|(i, _)| doubtful[*i].window == window.id);
        let own = own.flat_map(|(_, part)| visible.iter().filter_map(|area| area.and(part)));
        let covered = size_together(own);
        let size: usize = visible.iter().map(Area::size).sum();
        shares.push((window, visible, covered as f64 / size.max(1) as f64));
    }
    shares
}

impl Safe {
    fn grey(&self) -> &Grey {
        self.grey.get_or_init(|| Grey::new(&self.frame))
    }

    /// How the open cells may have gone since.
    fn ways(&self, now: &Grey, open: &[Open], notes: &Notes, doubtful: &[Cover]) -> Ways {
        let mut windows = HashMap::new();
        for &window in &notes.windows {
            let own = open
                .iter()
                .filter(|open| open.window(doubtful) == Some(window));
            let own: Vec<&Open> = own.collect();
            let way = self.way_of(window, &notes.corners);
            let way = way.and_then(|way| moved_near(now, self.grey(), &own, way));
            if let Some(way) = way.filter(|way| *way != (0, 0)) {
                windows.insert(window, way);
            }
        }
        // What went along with its window says nothing about how anything else went.
        let is_known = |open: &Open| {
            let way = open
                .window(doubtful)
                .and_then(|window| windows.get(&window));
            way.is_some_and(|way| open.difference(now, self.grey(), *way, ALIKE).is_some())
        };
        let rest: Vec<&Open> = open.iter().filter(|open| !is_known(open)).collect();
        let mut all: Vec<Way> = ways(now, self.grey(), &rest)
            .into_iter()
            .map(|way| (0, way))
            .collect();
        for (name, now) in &notes.places {
            let Some(then) = self.places.get(name) else {
                continue;
            };
            let off = |now: usize, then: usize| now as isize - then as isize;
            let (now, then) = (&now[0], &then[0]);
            let way = (off(now.x.0, then.x.0), off(now.y.0, then.y.0));
            if !all.contains(&way) && all.len() < 8 {
                all.push(way);
            }
        }
        Ways { all, windows }
    }

    /// How far the system says that a window went since.
    fn way_of(&self, window: u64, now: &Corners) -> Option<Way> {
        let (now, then) = (now.get(&window)?, self.corners.get(&window)?);
        Some((now.0 - then.0, now.1 - then.1))
    }
}

/// How things may have moved from one picture to another.
struct Ways {
    all: Vec<Way>,
    /// The ways of windows that went somewhere.
    windows: HashMap<u64, Way>,
}

impl Ways {
    /// Those that a cell may have gone, the most likely one first.
    fn of(&self, open: &Open, doubtful: &[Cover]) -> impl Iterator<Item = Way> {
        let own = open.window(doubtful);
        let own = own.and_then(|window| self.windows.get(&window).copied());
        own.into_iter().chain(self.all.iter().copied())
    }
}

/// How far a window went, if most of what there is to see in its cells says the same. The system said
/// `about` that far, but a picture can show a window where it was a moment before.
fn moved_near(now: &Grey, before: &Grey, own: &[&Open], about: Way) -> Option<Way> {
    /// How far off that can be, in pixels.
    const NEAR: isize = 48;
    /// So many cells are asked, and so many have to say the same.
    const ASKED: usize = 8;
    const AGREE: usize = 3;
    let says = own.iter().filter(|open| open.contrast > CONTRAST);
    let all: Vec<&Open> = says.copied().collect();
    let same = |open: &Open, way: Way| open.difference(now, before, way, ALIKE / 3.0).is_some();
    // Something in front of the window, such as the Dock, doesn't move along.
    let moved = all.iter().copied().filter(|open| !same(open, (0, 0)));
    let mut cells: Vec<&Open> = moved.collect();
    // Some of it can have changed without a move.
    let is_still = all.len() >= AGREE && 4 * cells.len() <= all.len();
    if is_still && (cells.is_empty() || about == (0, 0)) {
        return Some((0, 0));
    }
    cells.sort_unstable_by(|a, b| b.contrast.total_cmp(&a.contrast));
    // Next to each other, they may all be a part of something new.
    let apart = (cells.len() / ASKED).max(1);
    let cells: Vec<&Open> = cells.into_iter().step_by(apart).take(ASKED).collect();
    if cells.len() < AGREE {
        return None;
    }
    let mut near: Vec<Way> = (-NEAR..=NEAR)
        .flat_map(|x| (-NEAR..=NEAR).map(move |y| (x, y)))
        .collect();
    near.sort_unstable_by_key(|(x, y)| x * x + y * y);
    let mut most = None;
    for open in &cells {
        let near = near.iter().map(|(x, y)| (about.0 + x, about.1 + y));
        let Some((_, way)) = open.best(now, before, near, ALIKE / 3.0) else {
            continue;
        };
        let agree = cells.iter().filter(|open| same(open, way)).count();
        if agree >= AGREE && most.is_none_or(|(count, _)| agree > count) {
            most = Some((agree, way));
        }
        // The edge of something looks the same a bit further along it, so a few can be wrong together.
        if 2 * agree > cells.len() {
            break;
        }
    }
    most.map(|(_, way)| way)
}

fn corners(windows: &[SeenWindow], frame: &Frame) -> Corners {
    let desktop = &frame.desktop;
    let scale = (
        f64::from(frame.width) / desktop.w,
        f64::from(frame.height) / desktop.h,
    );
    let usable = windows.iter().filter(|window| window.frame.is_usable());
    let corner = |window: &SeenWindow| {
        let (x, y) = (window.frame.x - desktop.x, window.frame.y - desktop.y);
        let way = (
            (x * scale.0).round() as isize,
            (y * scale.1).round() as isize,
        );
        (window.id, way)
    };
    usable.map(corner).collect()
}

/// What is left of these without what is in `cuts`.
fn without(mut areas: Vec<Area>, cuts: &[Area]) -> Vec<Area> {
    for cut in cuts {
        if areas.iter().any(|area| area.and(cut).is_some()) {
            areas = areas.iter().flat_map(|area| area.minus(cut)).collect();
        }
    }
    areas
}

/// How much a cell may differ from another picture. When pictures aren't scaled, what moved looks
/// exactly the same, so other text must not pass for it.
fn limit(open: &[Open], found: &[Option<(f32, Way)>]) -> f32 {
    let says = open
        .iter()
        .zip(found)
        .filter(|(open, _)| open.contrast > CONTRAST);
    let mut off: Vec<f32> = says.filter_map(|(_, found)| Some((*found)?.0)).collect();
    if off.is_empty() {
        return ALIKE;
    }
    let middle = off.len() / 2;
    let (_, median, _) = off.select_nth_unstable_by(middle, f32::total_cmp);
    (3.0 * *median + 0.05).min(ALIKE)
}

/// Splits places into cells. What is under `sure` ones doesn't matter.
pub(crate) fn open(places: &[Area], sure: &[Area], frame: &Frame, grey: &Grey) -> Vec<Open> {
    let Some(all) = places.iter().copied().reduce(Area::hull) else {
        return Vec::new();
    };
    let mut open = Vec::new();
    for y in (all.y.0 / CELL.1 * CELL.1..all.y.1).step_by(CELL.1) {
        for x in (all.x.0 / CELL.0 * CELL.0..all.x.1).step_by(CELL.0) {
            let cell = Area {
                x: (x, (x + CELL.0).min(frame.width as usize)),
                y: (y, (y + CELL.1).min(frame.height as usize)),
            };
            let parts: Vec<(usize, Area)> = match places.iter().position(|p| p.holds(&cell)) {
                Some(i) => vec![(i, cell)],
                None => {
                    let parts = places.iter().enumerate();
                    parts
                        .filter_map(|(i, p)| Some((i, p.and(&cell)?)))
                        .collect()
                }
            };
            let mut new = Open {
                cell,
                contrast: 0.0,
                parts,
                matched: false,
                origin: None,
            };
            new.leave_out(sure);
            open.extend(new.narrowed(grey));
        }
    }
    open
}

/// A part of a picture, from the first pixel up to the one after the last.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Area {
    pub x: (usize, usize),
    pub y: (usize, usize),
}

impl Area {
    /// What gets painted for `rect`. `None` when that is unknown.
    pub fn under(rect: &Rect, frame: &Frame) -> Option<Self> {
        let (x, y) = pixels_under(rect, frame)?;
        Some(Self {
            x: (x.start, x.end),
            y: (y.start, y.end),
        })
    }

    /// The part inside the frame of an area with this top left corner.
    pub fn at(corner: Way, size: (usize, usize), frame: &Frame) -> Option<Self> {
        let along = |from: isize, size: usize, most: u32| {
            let new = |at: isize| at.clamp(0, most as isize) as usize;
            let (from, to) = (new(from), new(from + size as isize));
            (from < to).then_some((from, to))
        };
        Some(Self {
            x: along(corner.0, size.0, frame.width)?,
            y: along(corner.1, size.1, frame.height)?,
        })
    }

    /// The place to cover, so that this gets painted.
    pub fn covered(&self, frame: &Frame) -> Rect {
        covered_by_paint(self.x.0..self.x.1, self.y.0..self.y.1, frame)
    }

    pub fn size(&self) -> usize {
        (self.x.1 - self.x.0) * (self.y.1 - self.y.0)
    }

    pub fn hull(self, other: Self) -> Self {
        Self {
            x: (self.x.0.min(other.x.0), self.x.1.max(other.x.1)),
            y: (self.y.0.min(other.y.0), self.y.1.max(other.y.1)),
        }
    }

    /// The cells it is in.
    fn cells(&self) -> impl Iterator<Item = (usize, usize)> + use<> {
        let (x, y) = (self.x.0 / CELL.0..self.x.1.div_ceil(CELL.0), self.y);
        (y.0 / CELL.1..y.1.div_ceil(CELL.1)).flat_map(move |y| x.clone().map(move |x| (x, y)))
    }

    /// The same when this counts cells.
    fn in_pixels(&self) -> Self {
        Self {
            x: (self.x.0 * CELL.0, self.x.1 * CELL.0),
            y: (self.y.0 * CELL.1, self.y.1 * CELL.1),
        }
    }

    pub fn holds(&self, other: &Self) -> bool {
        self.x.0 <= other.x.0
            && self.x.1 >= other.x.1
            && self.y.0 <= other.y.0
            && self.y.1 >= other.y.1
    }

    pub fn and(&self, other: &Self) -> Option<Self> {
        let x = (self.x.0.max(other.x.0), self.x.1.min(other.x.1));
        let y = (self.y.0.max(other.y.0), self.y.1.min(other.y.1));
        (x.0 < x.1 && y.0 < y.1).then_some(Self { x, y })
    }

    /// What `cut` leaves of this.
    fn minus(&self, cut: &Self) -> Vec<Self> {
        let Some(hole) = self.and(cut) else {
            return vec![*self];
        };
        let parts = [
            Self {
                x: self.x,
                y: (self.y.0, hole.y.0),
            },
            Self {
                x: self.x,
                y: (hole.y.1, self.y.1),
            },
            Self {
                x: (self.x.0, hole.x.0),
                y: hole.y,
            },
            Self {
                x: (hole.x.1, self.x.1),
                y: hole.y,
            },
        ];
        parts
            .into_iter()
            .filter(|p| p.x.0 < p.x.1 && p.y.0 < p.y.1)
            .collect()
    }

    /// Where this is when everything goes by `way`, as far as that is inside the frame.
    fn shifted(&self, way: Way, frame: &Frame) -> Option<Self> {
        let along = |(from, to): (usize, usize), way: isize, size: u32| {
            let new = |at: usize| (at as isize + way).clamp(0, size as isize) as usize;
            (new(from) < new(to)).then(|| (new(from), new(to)))
        };
        Some(Self {
            x: along(self.x, way.0, frame.width)?,
            y: along(self.y, way.1, frame.height)?,
        })
    }

    /// Where this was in a picture from which everything went by `way`, if all of it was inside.
    pub fn before(&self, way: Way, (width, height): (usize, usize)) -> Option<Self> {
        let along = |(from, to): (usize, usize), way: isize, size: usize| {
            let (from, to) = (from.checked_add_signed(-way)?, to.checked_add_signed(-way)?);
            (to <= size).then_some((from, to))
        };
        Some(Self {
            x: along(self.x, way.0, width)?,
            y: along(self.y, way.1, height)?,
        })
    }
}

/// A cell with places that aren't filled yet, each with the number of the cover it is from.
pub(crate) struct Open {
    pub cell: Area,
    /// How far its pixels are from their average.
    pub contrast: f32,
    parts: Vec<(usize, Area)>,
    /// Whether a picture looked like it. What is left of it then was covered in that picture or
    /// outside of it.
    matched: bool,
    /// The cell of the first try that this is part of, when a picture looked like that.
    origin: Option<usize>,
}

/// How much cells may differ, compared with what there is to see in them. The same text stayed below
/// 0.45 in pages that were scrolled and then scaled down, and other text was above 0.75.
pub(crate) const ALIKE: f32 = 0.45;

impl Open {
    /// The window that it is in, if there is only one place in it.
    fn window(&self, doubtful: &[Cover]) -> Option<u64> {
        self.parts.first().map(|(i, _)| doubtful[*i].window)
    }

    /// How this cell may have moved here since `before`, and how much it differs then.
    fn best(
        &self,
        now: &Grey,
        before: &Grey,
        ways: impl Iterator<Item = Way>,
        limit: f32,
    ) -> Option<(f32, Way)> {
        let mut best: Option<(f32, Way)> = None;
        for way in ways {
            let limit = best.map_or(limit, |best| best.0);
            if let Some(difference) = self.difference(now, before, way, limit) {
                best = Some((difference, way));
                if difference == 0.0 {
                    break;
                }
            }
        }
        best
    }

    /// How much this cell differs from where it was before it went by `way`, unless that is more
    /// than `limit`.
    pub fn difference(&self, now: &Grey, before: &Grey, way: Way, limit: f32) -> Option<f32> {
        let old = self.cell.before(way, (before.width, before.height))?;
        let scale = (self.contrast + 1.0) * self.cell.size() as f32;
        let most = (limit * scale) as u32;
        let mut sum = 0;
        for (y, then) in (self.cell.y.0..self.cell.y.1).zip(old.y.0..) {
            let pairs = now.row(self.cell.x, y).iter().zip(before.row(old.x, then));
            sum += pairs.map(|(a, b)| u32::from(a.abs_diff(*b))).sum::<u32>();
            if sum > most {
                return None;
            }
        }
        Some(sum as f32 / scale)
    }

    /// Whether this cell has about the same tint as where it was before it went by `way`.
    fn has_tint(&self, now: &Frame, before: &Frame, way: Way) -> bool {
        let size = (before.width as usize, before.height as usize);
        let Some(old) = self.cell.before(way, size) else {
            return false;
        };
        let (now, then) = (colour(now, &self.cell), colour(before, &old));
        let off = [0, 1, 2].map(|i| now[i] - then[i]);
        let (least, most) = (off.iter().min(), off.iter().max());
        most.zip(least)
            .is_some_and(|(most, least)| most - least <= TINT)
    }

    /// Shows what viewers may see of another picture.
    fn fill(&mut self, frame: &mut Frame, safe: &Safe, way: Way) {
        self.matched = true;
        let size = (frame.width as usize, frame.height as usize);
        let mut left = Vec::new();
        for (i, part) in self.parts.drain(..) {
            let Some(before) = part.before(way, size) else {
                left.push((i, part));
                continue;
            };
            let mut rest = vec![part];
            for area in without(vec![before], &safe.hidden) {
                copy(frame, &safe.frame, &area, way);
                let area = area.shifted(way, frame).expect("it was inside this part");
                rest = without(rest, &[area]);
            }
            left.extend(rest.into_iter().map(|area| (i, area)));
        }
        self.parts = left;
    }

    /// The same without what lies around the places in it, so that covers next to them don't matter.
    /// `None` when there are none.
    fn narrowed(mut self, grey: &Grey) -> Option<Self> {
        let areas = self.parts.iter().map(|(_, area)| *area);
        self.cell = areas.reduce(Area::hull)?;
        self.contrast = grey.contrast(&self.cell);
        Some(self)
    }

    fn leave_out(&mut self, cuts: &[Area]) {
        for cut in cuts {
            if self.cell.and(cut).is_some() {
                let parts = self.parts.iter();
                let parts =
                    parts.flat_map(|(i, part)| part.minus(cut).into_iter().map(|p| (*i, p)));
                self.parts = parts.collect();
            }
        }
    }

    /// The same in smaller cells.
    fn split(&self, size: (usize, usize), grey: &Grey) -> Vec<Self> {
        let mut all = Vec::new();
        for y in (self.cell.y.0..self.cell.y.1).step_by(size.1) {
            for x in (self.cell.x.0..self.cell.x.1).step_by(size.0) {
                let cell = Area {
                    x: (x, (x + size.0).min(self.cell.x.1)),
                    y: (y, (y + size.1).min(self.cell.y.1)),
                };
                let parts = self.parts.iter();
                let parts = parts.filter_map(|(i, part)| Some((*i, part.and(&cell)?)));
                let new = Self {
                    cell,
                    contrast: 0.0,
                    parts: parts.collect(),
                    matched: false,
                    origin: self.origin,
                };
                all.extend(new.narrowed(grey));
            }
        }
        all
    }
}

/// The average colour of an area.
fn colour(frame: &Frame, area: &Area) -> [i32; 3] {
    let pixels: &[[u8; 4]] = frame.pixels.as_chunks().0;
    let rows = pixels.chunks_exact(frame.width as usize);
    let rows = rows.take(area.y.1).skip(area.y.0);
    let mut sums = [0; 3];
    for pixel in rows.flat_map(|row| &row[area.x.0..area.x.1]) {
        for (sum, value) in sums.iter_mut().zip(pixel) {
            *sum += i32::from(*value);
        }
    }
    sums.map(|sum| sum / area.size() as i32)
}

/// Copies an area of a picture to where it is after everything went by `way`.
fn copy(frame: &mut Frame, from: &Frame, area: &Area, way: Way) {
    let width = frame.width as usize;
    let left = area.x.0.strict_add_signed(way.0);
    for y in area.y.0..area.y.1 {
        let old = (y * width + area.x.0) * 4..(y * width + area.x.1) * 4;
        let new = (y.strict_add_signed(way.1) * width + left) * 4;
        frame.pixels[new..new + old.len()].copy_from_slice(&from.pixels[old]);
    }
}

/// The pixels of an area, row by row.
fn cut_out(frame: &Frame, area: &Area) -> Vec<u8> {
    let rows = frame.pixels.chunks_exact(frame.width as usize * 4);
    let rows = rows.take(area.y.1).skip(area.y.0);
    let parts = rows.map(|row| &row[area.x.0 * 4..area.x.1 * 4]);
    parts.collect::<Vec<_>>().concat()
}

fn paste(frame: &mut Frame, area: &Area, pixels: &[u8]) {
    let rows = frame.pixels.chunks_exact_mut(frame.width as usize * 4);
    let across = (area.x.1 - area.x.0) * 4;
    for (row, new) in rows.skip(area.y.0).zip(pixels.chunks_exact(across)) {
        row[area.x.0 * 4..area.x.1 * 4].copy_from_slice(new);
    }
}

/// The brightness of an area, evened out a little from row to row. When a picture was scaled down,
/// what scrolls comes out a little different in every place.
pub(crate) fn brightness(frame: &Frame, area: &Area) -> Vec<u8> {
    let (width, height) = (frame.width as usize, frame.height as usize);
    let pixels: &[[u8; 4]] = frame.pixels.as_chunks().0;
    let (from, to) = (area.y.0.saturating_sub(1), (area.y.1 + 1).min(height));
    let across = area.x.1 - area.x.0;
    let mut plain = vec![0; (to - from) * across];
    for (y, out) in (from..to).zip(plain.chunks_exact_mut(across.max(1))) {
        let row = &pixels[y * width + area.x.0..y * width + area.x.1];
        for (out, &[b, g, r, _]) in out.iter_mut().zip(row) {
            *out = ((29 * u16::from(b) + 150 * u16::from(g) + 77 * u16::from(r)) >> 8) as u8;
        }
    }
    let mut values = vec![0; area.size()];
    for (y, out) in (area.y.0..).zip(values.chunks_exact_mut(across.max(1))) {
        let row = |y: usize| &plain[(y - from) * across..(y - from + 1) * across];
        let (above, here) = (row(y.saturating_sub(1)), row(y));
        let below = row((y + 1).min(height - 1));
        for (((out, &a), &b), &c) in out.iter_mut().zip(above).zip(here).zip(below) {
            *out = ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) / 4) as u8;
        }
    }
    values
}

/// How far these are from their average.
pub(crate) fn contrast<'a>(rows: impl Iterator<Item = &'a [u8]> + Clone, count: usize) -> f32 {
    let sum = |row: &[u8]| row.iter().map(|&v| u32::from(v)).sum::<u32>();
    let mean = (rows.clone().map(sum).sum::<u32>() / count as u32) as u8;
    let off = rows.map(|row| {
        let off = row.iter().map(|&v| u32::from(v.abs_diff(mean)));
        off.sum::<u32>()
    });
    off.sum::<u32>() as f32 / count as f32
}

/// The brightness of a picture.
#[derive(Clone)]
pub(crate) struct Grey {
    pub width: usize,
    pub height: usize,
    values: Vec<u8>,
    /// How much there is to see in each row of each column of cells.
    detail: Vec<Vec<u8>>,
}

impl Grey {
    fn new(frame: &Frame) -> Self {
        let (width, height) = (frame.width as usize, frame.height as usize);
        let all = Area {
            x: (0, width),
            y: (0, height),
        };
        let mut grey = Self {
            width,
            height,
            values: brightness(frame, &all),
            detail: vec![vec![0; height]; width.div_ceil(CELL.0)],
        };
        grey.renew_detail(&all);
        grey
    }

    /// Takes over an area that has changed.
    fn renew(&mut self, frame: &Frame, area: &Area) {
        let new = brightness(frame, area);
        let across = area.x.1 - area.x.0;
        for (y, row) in (area.y.0..).zip(new.chunks_exact(across.max(1))) {
            self.values[y * self.width + area.x.0..][..across].copy_from_slice(row);
        }
        self.renew_detail(area);
    }

    fn renew_detail(&mut self, area: &Area) {
        for y in area.y.0..area.y.1 {
            for column in area.x.0 / CELL.0..area.x.1.div_ceil(CELL.0) {
                let from = column * CELL.0;
                let cell = &self.values[y * self.width..][from..(from + CELL.0).min(self.width)];
                let steps = cell.iter().zip(&cell[1..]);
                let steps: u32 = steps.map(|(a, b)| u32::from(a.abs_diff(*b))).sum();
                self.detail[column][y] = (4 * steps / cell.len() as u32).min(255) as u8;
            }
        }
    }

    pub fn row(&self, x: (usize, usize), y: usize) -> &[u8] {
        &self.values[y * self.width + x.0..y * self.width + x.1]
    }

    /// The pixels of an area, row by row.
    pub fn cut_out(&self, area: &Area) -> Vec<u8> {
        let rows = (area.y.0..area.y.1).map(|y| self.row(area.x, y));
        rows.collect::<Vec<_>>().concat()
    }

    /// How far the pixels of a cell are from their average.
    pub fn contrast(&self, area: &Area) -> f32 {
        let rows = (area.y.0..area.y.1).map(|y| self.row(area.x, y));
        contrast(rows, area.size())
    }
}

/// Less contrast than this in a cell says nothing.
pub(crate) const CONTRAST: f32 = 3.0;

/// How far down the open cells may have moved. Always tries not at all.
pub(crate) fn ways(now: &Grey, before: &Grey, open: &[&Open]) -> Vec<isize> {
    /// Less than this in a row says nothing.
    const DETAIL: u8 = 8;
    /// Fewer cells than this can look alike by chance.
    const CELLS: usize = 3;
    /// A higher picture shows the same larger, so not every place in it has to be tried.
    const HEIGHT: usize = 1080;
    let height = now.height;
    let scale = height.div_ceil(HEIGHT);
    let mut ways = vec![0];
    let says = |open: &&Open| open.contrast > CONTRAST && !open.parts.is_empty();
    let mut cells: Vec<&Open> = open.iter().copied().filter(says).collect();
    for _ in 0..WAYS {
        cells.retain(|cell| {
            ways.iter()
                .all(|&way| cell.difference(now, before, (0, way), ALIKE).is_none())
        });
        if cells.len() < CELLS {
            break;
        }
        // Every other row is enough.
        let apart = 2 * scale;
        let mut columns = vec![vec![0; height.div_ceil(apart)]; now.detail.len()];
        for Open { cell, .. } in &cells {
            let column = cell.x.0 / CELL.0;
            for y in (cell.y.0..cell.y.1).filter(|y| y % apart == 0) {
                let detail = now.detail[column][y];
                columns[column][y / apart] = if detail < DETAIL { 0 } else { detail };
            }
        }
        let part = |rows: &Vec<u8>, from: usize| -> Vec<u8> {
            rows.iter().skip(from).step_by(apart).copied().collect()
        };
        let before_columns: Vec<[Vec<u8>; 2]> = before
            .detail
            .iter()
            .map(|rows| [part(rows, 0), part(rows, scale)])
            .collect();
        let columns: Vec<_> = columns.iter().zip(&before_columns).collect();
        let columns: Vec<_> = columns
            .into_iter()
            .filter(|(now, _)| now.iter().any(|&d| d > 0))
            .collect();
        // Of a way of this many times `scale`.
        let score = |times: isize| -> u32 {
            // Row `y` was row `y - way`, so an odd number leads to the rows in between.
            let odd = times.rem_euclid(2) as usize;
            let back = (times + odd as isize) / 2;
            let of_column = |(now, before): &(&Vec<u8>, &[Vec<u8>; 2])| {
                let before = &before[odd];
                let now = &now[back.max(0) as usize..];
                let before = &before[((-back).max(0) as usize).min(before.len())..];
                let alike = |(&a, &b): (&u8, &u8)| {
                    u8::from(a > 0) & u8::from(a.abs_diff(b) <= a.max(b) / 4)
                };
                let mut sum = 0;
                for (now, before) in now.chunks(128).zip(before.chunks(128)) {
                    sum += u32::from(now.iter().zip(before).map(alike).sum::<u8>());
                }
                sum
            };
            columns.iter().map(of_column).sum()
        };
        let (most, one) = (((height - 1) / scale) as isize, scale as isize);
        let mut scores: Vec<(u32, isize)> = (-most..=most).map(|n| (score(n), n * one)).collect();
        scores.sort_unstable_by(|a, b| b.cmp(a));
        let mut tried: Vec<isize> = Vec::new();
        for (_, way) in scores.into_iter().take_while(|(score, _)| *score > 0) {
            if tried.len() < TRIES && tried.iter().all(|t| (t - way).abs() > 2 * one) {
                tried.push(way);
            }
        }
        // Rows of text look alike from line to line, so the cells decide.
        let found = |way: isize| {
            let alike = |cell: &&&Open| cell.difference(now, before, (0, way), ALIKE).is_some();
            cells.iter().step_by(scale * scale).filter(alike).count()
        };
        let near = tried.iter().flat_map(|&way| way - one..=way + one);
        let Some((CELLS.., way)) = near.map(|way| (found(way), way)).max() else {
            break;
        };
        ways.extend([way, way - 1, way + 1]);
    }
    ways
}

/// The same cells in pixels, with those next to each other in one area.
fn runs(mut cells: Vec<(usize, usize)>) -> Vec<Area> {
    cells.sort_unstable_by_key(|&(x, y)| (y, x));
    let runs = cells.chunk_by(|a, b| a.1 == b.1 && a.0 + 1 == b.0);
    let runs = runs.map(|run| Area {
        x: (run[0].0, run[run.len() - 1].0 + 1),
        y: (run[0].1, run[0].1 + 1),
    });
    runs.map(|run| run.in_pixels()).collect()
}

/// Puts cells together to few and simple shapes. Covering a little more does no harm, but many
/// small covers look broken, and which cells they are in could say what is there.
fn merged(mut cells: Vec<(usize, usize)>) -> Vec<Area> {
    /// As many cells as there can be between two lines or words.
    const GAP: usize = 3;
    /// How many times as large as what is left in it a shape may be.
    const SPARSE: f64 = 1.5;
    cells.sort_unstable();
    // What scrolls by is lines of text, and the gaps between them would jump about.
    let gaps = cells
        .windows(2)
        .filter(|pair| pair[0].0 == pair[1].0 && pair[1].1 <= pair[0].1 + 1 + GAP);
    let gaps = gaps.flat_map(|pair| (pair[0].1 + 1..pair[1].1).map(|y| (pair[0].0, y)));
    let gaps: Vec<(usize, usize)> = gaps.collect();
    cells.extend(gaps);
    cells.sort_unstable_by_key(|&(x, y)| (y, x));
    // Each with how many of its cells are left.
    let mut shapes: Vec<(Area, usize)> = Vec::new();
    for (x, y) in cells {
        let (across, down) = ((x, x + 1), (y, y + 1));
        let (mut area, mut count) = (Area { x: across, y: down }, 1);
        while let Some(i) = shapes.iter().position(|(shape, other)| {
            let is_near = shape.x.0 <= area.x.1 + GAP
                && area.x.0 <= shape.x.1 + GAP
                && shape.y.0 <= area.y.1 + GAP
                && area.y.0 <= shape.y.1 + GAP;
            is_near && area.hull(*shape).size() as f64 <= SPARSE * (count + other) as f64
        }) {
            let (shape, other) = shapes.swap_remove(i);
            (area, count) = (area.hull(shape), count + other);
        }
        shapes.push((area, count));
    }
    shapes.iter().map(|(shape, _)| shape.in_pixels()).collect()
}

/// Puts areas that touch or nearly touch together where that covers little more, so that what cells
/// cut apart is one shape again.
fn tidied(mut areas: Vec<Area>) -> Vec<Area> {
    /// How far apart they may be.
    const NEAR: usize = 4;
    /// How many times as large as what is in it a shape may be.
    const SPARSE: f64 = 1.3;
    areas.sort_unstable_by_key(|area| (area.y.0, area.x.0));
    let mut shapes: Vec<(Area, usize)> = Vec::new();
    for area in areas {
        let (mut area, mut size) = (area, area.size());
        while let Some(i) = shapes.iter().position(|(shape, other)| {
            let is_near = shape.x.0 <= area.x.1 + NEAR
                && area.x.0 <= shape.x.1 + NEAR
                && shape.y.0 <= area.y.1 + NEAR
                && area.y.0 <= shape.y.1 + NEAR;
            let overlap = area.and(shape).map_or(0, |both| both.size());
            is_near && area.hull(*shape).size() as f64 <= SPARSE * (size + other - overlap) as f64
        }) {
            let (shape, other) = shapes.swap_remove(i);
            let overlap = area.and(&shape).map_or(0, |both| both.size());
            (area, size) = (area.hull(shape), size + other - overlap);
        }
        shapes.push((area, size));
    }
    shapes.into_iter().map(|(shape, _)| shape).collect()
}

/// The parts of shapes that are in one of the places, each with the number of that.
fn within(shapes: &[Area], places: &[Area]) -> Vec<(usize, Area)> {
    let mut all = Vec::new();
    for shape in shapes {
        let mut rest = vec![*shape];
        for (i, place) in places.iter().enumerate() {
            let own = rest.iter().filter_map(|part| part.and(place));
            all.extend(own.map(|part| (i, part)));
            rest = without(rest, &[*place]);
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::{CoverReason, DelayBuffer, Kind, paint_covers};

    const SIZE: (usize, usize) = (384, 256);
    const ALL: Rect = Rect::new(0.0, 0.0, SIZE.0 as f64, SIZE.1 as f64);

    /// Lines of made-up text, 20 pixels apart. Each `text` says something else.
    fn pixel(text: usize, x: usize, y: usize) -> [u8; 4] {
        let mut mix = (text * 1_000_000 + x / 3 * 1000 + y / 3) as u32;
        for factor in [0x85eb_ca6b, 0xc2b2_ae35] {
            mix = (mix ^ mix >> 15).wrapping_mul(factor);
        }
        let is_ink = (4..16).contains(&(y % 20)) && mix >> 31 == 1;
        if is_ink { [20, 20, 20, 0] } else { [250; 4] }
    }

    /// A page that is scrolled down by `scroll`.
    fn page(captured: Instant, text: usize, scroll: usize) -> Frame {
        let rows = (0..SIZE.1).flat_map(|y| (0..SIZE.0).map(move |x| (x, y)));
        Frame {
            captured,
            width: SIZE.0 as u32,
            height: SIZE.1 as u32,
            desktop: ALL,
            pixels: rows.flat_map(|(x, y)| pixel(text, x, y + scroll)).collect(),
        }
    }

    fn cover(rect: Rect) -> Cover {
        Cover {
            rect,
            reason: CoverReason::Secret(Kind::Email),
            window: 1,
            app: "Example".into(),
            key: 0,
            element: None,
            anywhere: false,
        }
    }

    fn window(frame: Rect) -> SeenWindow {
        SeenWindow {
            id: 1,
            app: "Example".into(),
            frame,
            desktop: None,
            unreadable: None,
        }
    }

    /// Fills a frame of which nothing is known, and paints what has to be covered in it.
    fn filled(filler: &mut Filler, mut frame: Frame, windows: &[SeenWindow]) -> Frame {
        let covers = filler.fill(
            &mut frame,
            [Vec::new(), Vec::new(), vec![cover(ALL)]],
            None,
            &[],
            None,
            windows,
        );
        paint_covers(&mut frame, &covers);
        filler.show(&frame, &covers);
        frame
    }

    /// Shows a page with a cover on it.
    fn shown(filler: &mut Filler, mut frame: Frame, covered: Rect) -> Frame {
        let covers = [cover(covered)];
        paint_covers(&mut frame, &covers);
        filler.show(&frame, &covers);
        frame
    }

    fn at(frame: &Frame, x: usize, y: usize) -> &[u8] {
        &frame.pixels[(y * SIZE.0 + x) * 4..][..4]
    }

    #[test]
    fn a_page_that_scrolled_shows_what_viewers_saw_before() {
        let mut filler = Filler::default();
        let now = Instant::now();
        shown(
            &mut filler,
            page(now, 1, 0),
            Rect::new(130.0, 122.0, 90.0, 16.0),
        );

        // Something else turns up in the page meanwhile.
        let mut frame = page(now, 1, 40);
        let new = (256..320, 160..176);
        for y in new.1.clone() {
            for x in new.0.clone() {
                frame.pixels[(y * SIZE.0 + x) * 4..][..4].copy_from_slice(&pixel(2, x, y));
            }
        }
        let frame = filled(&mut filler, frame, &[]);

        let shows = |x, y| at(&frame, x, y) == pixel(1, x, y + 40);
        for y in 0..SIZE.1 {
            for x in 0..SIZE.0 {
                let was_covered = (130..220).contains(&x) && (82..98).contains(&y);
                let is_new = new.0.contains(&x) && new.1.contains(&y);
                let has_come_in = y >= SIZE.1 - 40;
                let is_pattern = at(&frame, x, y)[3] == 0xFF;
                if was_covered || is_new || has_come_in {
                    // There is nothing between two lines.
                    let is_blank = !(4..16).contains(&(y % 20)) && at(&frame, x, y) == [250; 4];
                    assert!(is_pattern || is_blank, "{x},{y} shows");
                } else {
                    assert!(is_pattern || shows(x, y), "{x},{y} is wrong");
                }
            }
        }
        // Nearly all of the rest does show.
        assert!((0..64).all(|y| (0..SIZE.0).all(|x| shows(x, y))));
        assert!((112..144).all(|y| (0..SIZE.0).all(|x| shows(x, y))));
    }

    #[test]
    fn a_window_keeps_its_last_picture_while_it_goes_by_too_fast() {
        let mut filler = Filler::default();
        let now = Instant::now();
        let covered = Rect::new(20.0, 42.0, 90.0, 16.0);
        let last = shown(&mut filler, page(now, 1, 0), covered);

        let left = [window(Rect::new(0.0, 0.0, 192.0, 256.0))];
        for (text, after) in [(2, 30), (3, 1500), (4, 3000)] {
            let frame = page(now + Duration::from_millis(after), text, 0);
            let frame = filled(&mut filler, frame, &left);
            for y in 0..SIZE.1 {
                assert!((0..192).all(|x| at(&frame, x, y) == at(&last, x, y)));
            }
            // The desktop next to it doesn't.
            let ink = (4..16).flat_map(|y| (200..SIZE.0).map(move |x| (x, y)));
            assert!(ink.into_iter().any(|(x, y)| at(&frame, x, y)[3] == 0xFF));
        }

        // Not for ever.
        let frame = page(now + Duration::from_millis(3100), 5, 0);
        let frame = filled(&mut filler, frame, &left);
        let ink = (4..16).flat_map(|y| (0..192).map(move |x| (x, y)));
        assert!(ink.into_iter().all(|(x, y)| at(&frame, x, y)[3] == 0xFF));
    }

    #[test]
    fn a_window_keeps_a_picture_with_few_covers_unless_that_is_old() {
        let windows = [window(ALL)];
        // About a sixth of the window can't be filled, which is not enough to keep a picture.
        let strip = cover(Rect::new(0.0, 0.0, ALL.w, ALL.h / 6.0));
        for (after, kept) in [(500, 1), (4000, 2)] {
            let mut filler = Filler::default();
            let now = Instant::now();
            let mut step = |after: u64, text: usize, doubtful: Vec<Cover>| {
                let mut frame = page(now + Duration::from_millis(after), text, 0);
                let covers = filler.fill(
                    &mut frame,
                    [Vec::new(), Vec::new(), doubtful],
                    None,
                    &[],
                    None,
                    &windows,
                );
                paint_covers(&mut frame, &covers);
                filler.show(&frame, &covers);
                frame
            };
            step(0, 1, Vec::new());
            step(after - 100, 2, vec![strip.clone()]);
            let frame = step(after, 3, vec![cover(ALL)]);
            let below = (128..SIZE.1).flat_map(|y| (0..SIZE.0).map(move |x| (x, y)));
            let differs = |(x, y): &(usize, usize)| at(&frame, *x, *y) != pixel(kept, *x, *y);
            assert_eq!(below.filter(differs).count(), 0, "after {after} ms");
            // Nothing is kept for longer than it can be used.
            step(after + 3100, 4, vec![cover(ALL)]);
            assert!(filler.good.is_empty(), "after {after} ms");
        }
    }

    #[test]
    fn covers_that_come_back_do_not_flicker() {
        let mut filler = Filler::default();
        let now = Instant::now();
        shown(&mut filler, page(now, 1, 0), Rect::new(0.0, 0.0, 8.0, 8.0));
        let mut is_covered = |after: u64, has_new_text: bool| {
            let mut frame = page(now + Duration::from_millis(after), 1, 0);
            if has_new_text {
                for (x, y) in (100..116).flat_map(|y| (128..192).map(move |x| (x, y))) {
                    frame.pixels[(y * SIZE.0 + x) * 4..][..4].copy_from_slice(&pixel(2, x, y));
                }
            }
            let frame = filled(&mut filler, frame, &[]);
            (128..192).all(|x| at(&frame, x, 108)[3] == 0xFF)
        };
        // Once can be a mistake, but the second time is a pattern.
        let new_text = [true, false, true, false, true, false];
        let covered = (1..).zip(new_text).map(|(i, new)| is_covered(33 * i, new));
        let covered: Vec<bool> = covered.collect();
        assert_eq!(covered, [true, false, true, true, true, true]);
        assert!(!is_covered(1000, false));
    }

    #[test]
    fn what_is_covered_twice_counts_once() {
        let area = |x: (usize, usize), y: (usize, usize)| Area { x, y };
        let all = [
            area((0, 30), (0, 100)),
            area((10, 40), (50, 150)),
            area((10, 40), (50, 150)),
            area((0, 40), (90, 110)),
            area((60, 70), (0, 10)),
        ];
        let is_in = |x: usize, y: usize| {
            let holds = |a: &Area| (a.x.0..a.x.1).contains(&x) && (a.y.0..a.y.1).contains(&y);
            all.iter().any(holds)
        };
        let count = (0..200).flat_map(|y| (0..100).map(move |x| (x, y)));
        let count = count.filter(|&(x, y)| is_in(x, y)).count();
        assert_eq!(size_together(all.into_iter()), count);
    }

    /// A row of a list, with a text in it.
    fn draw_row(frame: &mut Frame, text: usize, top: usize) {
        for y in top..(top + 32).min(SIZE.1) {
            for x in 16..368 {
                let edge = y == top || y == top + 31;
                let own = if (10..22).contains(&(y - top)) && (32..200).contains(&x) {
                    pixel(text, x, y - top + 14)
                } else {
                    [if edge { 200 } else { 250 }; 4]
                };
                frame.pixels[(y * SIZE.0 + x) * 4..][..4].copy_from_slice(&own);
            }
        }
    }

    /// Where the text of a row is, apart from its first word.
    fn text_in_row(top: usize) -> Rect {
        Rect::new(80.0, top as f64 + 8.0, 122.0, 16.0)
    }

    #[test]
    fn a_cover_follows_a_dragged_secret() {
        let mut filler = Filler::default();
        let now = Instant::now();
        let list = |after: u64, own: usize| {
            let mut frame = page(now + Duration::from_millis(after), 0, 0);
            frame.pixels.fill(240);
            for (text, top) in [(1, 8), (2, 48), (3, 88), (4, 128), (5, 168)] {
                draw_row(&mut frame, text, top);
            }
            draw_row(&mut frame, 9, own);
            frame
        };
        let start = cover(text_in_row(8));
        let mut frame = list(0, 8);
        let resting = [start.clone()];
        let covers = vec![start.clone()];
        let covers = filler.fill(
            &mut frame,
            [covers, Vec::new(), Vec::new()],
            None,
            &resting,
            None,
            &[],
        );
        paint_covers(&mut frame, &covers);
        filler.show(&frame, &covers);

        // Readings only know that it is somewhere in the window.
        let mut top = 8;
        for after in 1..=30 {
            top += 5;
            let truth = list(after * 33, top);
            let mut frame = truth.clone();
            let doubtful = vec![cover(ALL)];
            let covers = vec![start.clone()];
            let covers = filler.fill(
                &mut frame,
                [covers, Vec::new(), doubtful],
                None,
                &[],
                None,
                &[window(ALL)],
            );
            paint_covers(&mut frame, &covers);
            filler.show(&frame, &covers);

            let is_covered = |x: usize, y: usize| at(&frame, x, y)[3] == 0xFF;
            let own = (top + 10..top + 22).flat_map(|y| (80..200).map(move |x| (x, y)));
            assert!(own.into_iter().all(|(x, y)| is_covered(x, y)), "at {top}");
            let count = (0..SIZE.1).flat_map(|y| (0..SIZE.0).map(move |x| (x, y)));
            let count = count.filter(|&(x, y)| is_covered(x, y)).count();
            // The text, and the place where the readings have it.
            assert!(count < 8000, "{count} pixels are covered at {top}");
            // The word next to it shows, so the row can be followed as well.
            let word = (top + 10..top + 22).flat_map(|y| (32..72).map(move |x| (x, y)));
            let differs = word.filter(|&(x, y)| at(&frame, x, y) != at(&truth, x, y));
            assert!(differs.count() < 20, "the row looks different at {top}");
        }
    }

    /// A window with lines of text, where its top left corner is at `x` and `y`.
    fn window_at(captured: Instant, (left, top): (usize, usize)) -> Frame {
        let mut frame = page(captured, 0, 0);
        frame.pixels.fill(240);
        for (y, x) in
            (top..top + 160).flat_map(|y| (left..(left + 200).min(SIZE.0)).map(move |x| (y, x)))
        {
            let own = pixel(1, x - left, y - top);
            frame.pixels[(y * SIZE.0 + x) * 4..][..4].copy_from_slice(&own);
        }
        frame
    }

    /// Drags a window with a secret. The system says that it is `off` pixels further right than the
    /// picture shows, and `rough` is how far around its place the secret may be. `along` is where its left
    /// edge is in each frame. With `is_exact`, only the secret gets covered. Returns how many pixels were
    /// covered in each frame.
    fn drag(off: usize, rough: f64, along: impl Fn(usize) -> usize, is_exact: bool) -> Vec<usize> {
        let mut filler = Filler::default();
        let now = Instant::now();
        let secret =
            |(x, y): (usize, usize)| Rect::new(x as f64 + 60.0, y as f64 + 42.0, 90.0, 16.0);
        let whole = |(x, y): (usize, usize)| Rect::new(x as f64, y as f64, 200.0, 160.0);
        let start = (along(0), 20);
        let mut frame = window_at(now, start);
        let covers = vec![cover(secret(start))];
        let resting = covers.clone();
        let windows = [window(whole(start))];
        let covers = filler.fill(
            &mut frame,
            [covers, Vec::new(), Vec::new()],
            None,
            &resting,
            None,
            &windows,
        );
        paint_covers(&mut frame, &covers);
        filler.show(&frame, &covers);

        let mut counts = Vec::new();
        for step in 1..=12 {
            let place = (along(step), 20 + 5 * step);
            let mut frame = window_at(now + Duration::from_millis(33 * step as u64), place);
            let around = vec![cover(secret(place).inflated(rough))];
            let doubtful = vec![cover(whole(place).inflated(rough))];
            let windows = [window(whole((place.0 + off, place.1)))];
            let (doubtful, loose) = match is_exact {
                true => {
                    let places = doubtful;
                    let readings = Vec::new();
                    (Vec::new(), Some(Loose { places, readings }))
                }
                false => (doubtful, None),
            };
            let covers = filler.fill(
                &mut frame,
                [Vec::new(), around, doubtful],
                loose,
                &[],
                None,
                &windows,
            );
            paint_covers(&mut frame, &covers);
            filler.show(&frame, &covers);
            let is_covered = |x: usize, y: usize| at(&frame, x, y)[3] == 0xFF;
            let own = secret(place);
            let (x, y) = (own.x as usize, own.y as usize);
            let own = (y..y + 16).flat_map(|y| (x..(x + 90).min(SIZE.0)).map(move |x| (x, y)));
            assert!(
                own.into_iter().all(|(x, y)| is_covered(x, y)),
                "step {step}"
            );
            let all = (0..SIZE.1).flat_map(|y| (0..SIZE.0).map(move |x| (x, y)));
            counts.push(all.filter(|&(x, y)| is_covered(x, y)).count());
        }
        counts
    }

    /// A page scrolls down and back up, with a secret in every fourth line or so. Readings are late, and
    /// say where those are in whole pixels.
    #[test]
    fn covers_stay_on_the_secrets_of_a_page_that_scrolls_for_long() {
        const EVERY: f64 = 80.4;
        let mut filler = Filler::default();
        let now = Instant::now();
        let time = |step: usize| now + Duration::from_millis(33 * step as u64);
        let scroll = |step: usize| match step.saturating_sub(5) {
            step @ ..60 => 7 * step,
            step => 7 * (120 - step),
        };
        let secrets = |scroll: usize| {
            let visible = |key: u64| {
                let y = EVERY * key as f64 + 40.0 - scroll as f64;
                let rect = Rect::new(60.0, y, 90.0, 18.0);
                let is_visible = y >= 0.0 && y + 18.0 <= SIZE.1 as f64;
                is_visible.then_some((key, rect))
            };
            (0..12).filter_map(visible).collect::<Vec<_>>()
        };
        let named = |(key, rect): (u64, Rect)| Cover { key, ..cover(rect) };
        let reading = |step: usize| Sight {
            started: time(step),
            covers: secrets(scroll(step.saturating_sub(4)))
                .into_iter()
                .map(|(key, rect)| {
                    // The page can move on while it is read.
                    let off = (step / 4 + key as usize) % 3;
                    let y = rect.y.round() + off as f64 / 2.0;
                    named((key, Rect::new(rect.x, y, rect.w, rect.h)))
                })
                .collect(),
            away: Vec::new(),
        };
        for step in 0..100 {
            let mut frame = page(time(step), 0, scroll(step));
            // Text never looks exactly the same twice, so what new secrets look like stays unknown.
            for pixel in frame.pixels.as_chunks_mut::<4>().0 {
                pixel[1] = pixel[1].saturating_add((step % 2 * 3) as u8);
            }
            let own: Vec<Cover> = secrets(scroll(step)).into_iter().map(named).collect();
            let is_resting = step <= 5;
            let readings: Vec<Sight> = (step.saturating_sub(4)..step + 16)
                .filter(|step| step % 4 == 0)
                .map(reading)
                .collect();
            // Anywhere up or down.
            let loose = readings.iter().flat_map(|r| &r.covers).map(|cover| Cover {
                rect: Rect::new(cover.rect.x, 0.0, cover.rect.w, SIZE.1 as f64),
                ..cover.clone()
            });
            let loose = Loose {
                places: if is_resting {
                    Vec::new()
                } else {
                    loose.collect()
                },
                readings,
            };
            let covers = if is_resting { own.clone() } else { Vec::new() };
            let resting = covers.clone();
            let covers = filler.fill(
                &mut frame,
                [covers, Vec::new(), Vec::new()],
                Some(loose),
                &resting,
                None,
                &[window(ALL)],
            );
            paint_covers(&mut frame, &covers);
            filler.show(&frame, &covers);
            for cover in &own {
                let y = cover.rect.y as usize;
                let shown = (y..y + 18).filter(|y| at(&frame, 100, *y)[3] != 0xFF);
                assert_eq!(shown.count(), 0, "step {step}, {}", cover.key);
            }
            let all = (0..SIZE.1).filter(|y| at(&frame, 100, *y)[3] == 0xFF);
            assert!(all.count() <= 4 * 28, "step {step}");
        }
    }

    /// Someone types an address below a chat when a message arrives there. Then the chat moves up, and
    /// the field with the address doesn't.
    #[test]
    fn what_someone_types_stays_covered_while_the_page_above_it_moves() {
        const FIELD: usize = 200;
        let mut filler = Filler::default();
        let now = Instant::now();
        let time = |step: usize| now + Duration::from_millis(33 * step as u64);
        let scroll = |step: usize| if step < 14 { 0 } else { 36 };
        let named = |key, y: usize, w| Cover {
            key,
            ..cover(Rect::new(60.0, y as f64, w, 18.0))
        };
        let secrets = |step: usize| {
            // With its last letter, it is another one.
            let typed = match step {
                ..8 => named(8, FIELD, 80.0),
                _ => named(9, FIELD, 90.0),
            };
            let up = scroll(step);
            let mut all = vec![named(1, 80 - up, 90.0), named(2, 140 - up, 90.0), typed];
            if up > 0 {
                all.push(named(3, 176 - up, 90.0));
            }
            all
        };
        for step in 0..32 {
            let mut frame = page(time(step), 0, scroll(step));
            let below = page(time(step), 1, 0);
            let from = (FIELD - 20) * SIZE.0 * 4;
            frame.pixels[from..].copy_from_slice(&below.pixels[from..]);
            let is_resting = step < 6;
            let readings = (step.saturating_sub(4)..step + 16).filter(|step| step % 4 == 0);
            let readings = readings.map(|step| Sight {
                started: time(step),
                covers: secrets(step.saturating_sub(2)),
                away: Vec::new(),
            });
            let readings: Vec<Sight> = readings.collect();
            let covers = match is_resting {
                true => secrets(step),
                false => readings.iter().flat_map(|r| r.covers.clone()).collect(),
            };
            let resting = if is_resting {
                covers.clone()
            } else {
                Vec::new()
            };
            let mut places = Vec::new();
            if !is_resting {
                places.push(named(1, 0, SIZE.0 as f64));
            }
            let covers = filler.fill(
                &mut frame,
                [covers, Vec::new(), Vec::new()],
                Some(Loose { places, readings }),
                &resting,
                None,
                &[window(ALL)],
            );
            paint_covers(&mut frame, &covers);
            filler.show(&frame, &covers);
            let end = if step < 8 { 140 } else { 150 };
            let shown = (60..end).filter(|x| at(&frame, *x, FIELD + 8)[3] != 0xFF);
            assert_eq!(shown.count(), 0, "step {step}");
        }
    }

    #[test]
    fn only_the_secret_in_a_dragged_window_is_covered() {
        // The picture can be a moment older than what the system says.
        for off in [0, 12] {
            let counts = drag(off, 24.0, |step| 20 + 9 * step, false);
            assert!(
                counts.iter().all(|count| *count < 3000),
                "{off}: {counts:?}"
            );
        }
    }

    /// A list scrolls by exactly one row. Its rows only differ in one letter, so where the secret was, there
    /// is now something that looks nearly the same.
    #[test]
    fn a_text_that_differs_in_one_letter_is_not_taken_for_the_secret() {
        let list = |captured: Instant, first: usize| {
            let mut frame = page(captured, 0, 0);
            for (y, x) in (0..SIZE.1).flat_map(|y| (0..SIZE.0).map(move |x| (y, x))) {
                let is_own = (138..147).contains(&x);
                let text = if is_own { first + y / 20 + 1 } else { 0 };
                let own = if (60..150).contains(&x) {
                    pixel(text, x, y % 20)
                } else {
                    [250; 4]
                };
                frame.pixels[(y * SIZE.0 + x) * 4..][..4].copy_from_slice(&own);
            }
            frame
        };
        let secret = |first: usize| Rect::new(60.0, (100 - 20 * first) as f64, 90.0, 20.0);
        let mut filler = Filler::default();
        let now = Instant::now();
        for step in 0..=8 {
            let first = usize::from(step > 5);
            let time = |step: u64| now + Duration::from_millis(33 * step);
            let mut frame = list(time(step), first);
            let reading = |at: u64, first: usize| Sight {
                started: time(at),
                covers: vec![cover(secret(first))],
                away: Vec::new(),
            };
            let resting = if step < 5 {
                vec![cover(secret(0))]
            } else {
                Vec::new()
            };
            let column = Rect::new(60.0, 0.0, 90.0, SIZE.1 as f64);
            let places = if step < 5 {
                Vec::new()
            } else {
                vec![cover(column)]
            };
            let readings = vec![reading(4, 0), reading(12, 1)];
            let covers = filler.fill(
                &mut frame,
                [resting.clone(), Vec::new(), Vec::new()],
                Some(Loose { places, readings }),
                &resting,
                None,
                &[window(ALL)],
            );
            paint_covers(&mut frame, &covers);
            filler.show(&frame, &covers);
            let y = secret(first).y as usize + 10;
            assert!(
                (60..150).all(|x| at(&frame, x, y)[3] == 0xFF),
                "step {step}"
            );
            let above = at(&frame, 100, 30)[3];
            assert_ne!(above, 0xFF, "step {step}: only the secret is covered");
        }
    }

    /// More and more of a secret shows, so readings have it in several sizes, but each of its places is
    /// known. Something else moves in another window.
    #[test]
    fn a_window_in_which_every_place_is_known_keeps_moving() {
        let mut filler = Filler::default();
        let now = Instant::now();
        let time = |step: u64| now + Duration::from_millis(33 * step);
        let secret = |step: u64| {
            let grown = step.saturating_sub(2) as f64;
            cover(Rect::new(
                60.0,
                40.0,
                40.0 + 6.0 * grown,
                10.0 + 2.0 * grown,
            ))
        };
        let (left, right) = (
            Rect::new(0.0, 0.0, 192.0, 256.0),
            Rect::new(192.0, 0.0, 192.0, 256.0),
        );
        let other = |rect: Rect| Cover {
            window: 2,
            key: 9,
            ..cover(rect)
        };
        let windows = [
            window(left),
            SeenWindow {
                id: 2,
                ..window(right)
            },
        ];
        for step in 0..8 {
            let truth = page(time(step), step as usize, 0);
            let mut frame = truth.clone();
            let is_resting = step < 2;
            let row = other(Rect::new(210.0, 100.0, 90.0, 16.0));
            let covers = vec![secret(step), row.clone()];
            let resting = if is_resting {
                covers.clone()
            } else {
                Vec::new()
            };
            let places = if is_resting {
                Vec::new()
            } else {
                vec![other(Rect::new(210.0, 60.0, 90.0, 80.0))]
            };
            let readings = [step.saturating_sub(1), step + 1].map(|at| Sight {
                started: time(at),
                covers: vec![secret(at), row.clone()],
                away: Vec::new(),
            });
            let readings = Vec::from(readings);
            let covers = filler.fill(
                &mut frame,
                [covers, Vec::new(), Vec::new()],
                Some(Loose { places, readings }),
                &resting,
                None,
                &windows,
            );
            paint_covers(&mut frame, &covers);
            filler.show(&frame, &covers);
            let own = secret(step).rect;
            for (x, y) in (0..256).flat_map(|y| (0..192).map(move |x| (x, y))) {
                let (left, top) = (x as f64, y as f64);
                let is_own =
                    left >= own.x && left < own.right() && top >= own.y && top < own.bottom();
                let is_near = own
                    .inflated(12.0)
                    .intersection(&Rect::new(left, top, 1.0, 1.0));
                if is_own {
                    assert_eq!(at(&frame, x, y)[3], 0xFF, "step {step}: {x}, {y}");
                } else if is_near.is_none() {
                    assert_eq!(at(&frame, x, y), at(&truth, x, y), "step {step}: {x}, {y}");
                }
            }
        }
    }

    #[test]
    fn a_secret_that_comes_back_over_the_edge_is_covered_as_a_whole() {
        drag(0, 24.0, |step| SIZE.0 - 140 - 9 * step, true);
    }

    #[test]
    fn what_has_to_stay_hidden_never_shows() {
        /// Marks what nobody may see. The filler doesn't look at this byte.
        const SECRET: u8 = 0xEE;
        let state = Cell::new(0u64);
        let random = |below: usize| {
            let next = state.get().wrapping_mul(0x5851_f42d_4c95_7f2d);
            state.set(next.wrapping_add(1));
            (state.get() >> 33) as usize % below
        };
        let now = Instant::now();
        // With these, each rule about what viewers may see is broken when it is left out. From 200 on,
        // some covers are rows close together, as where a column of secrets scrolls. From 300 on, the
        // system says that the window moves, and what is known about its secrets is rough.
        for round in [100, 102, 200, 201, 203, 1000, 1006, 1022] {
            let is_stacked = (200..300).contains(&round);
            let is_dragged = round >= 300;
            state.set(round);
            let mut filler = Filler::default();
            let (mut scroll, mut top) = (random(100), random(200));
            for step in 0..10 {
                let captured = now + Duration::from_millis(33 * step as u64 + 10_000 * round);
                scroll += random(3) * random(12);
                top = (top + random(3) * random(9)) % 220;
                let draw = |later: usize| {
                    let captured = captured + Duration::from_millis(later as u64);
                    let mut frame = page(captured, 1 + random(20) / 19, scroll + later / 9);
                    if random(4) == 0 {
                        // Something else looks the same.
                        draw_row(&mut frame, 9, random(200));
                    }
                    draw_row(&mut frame, 9, top);
                    frame
                        .pixels
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .for_each(|p| p[3] = 0);
                    frame
                };
                let (mut frame, mut later) = (draw(0), draw(random(2) * 90));
                let place = cover(text_in_row(top));
                let some = |most: usize| -> Vec<Cover> {
                    let rect = || {
                        if is_stacked && random(2) == 0 {
                            let (row, gap) = (8 + random(12), random(10));
                            let y = random(12) * (row + gap);
                            let size = (40 + random(200), row);
                            return Rect::new(
                                80.0 + random(9) as f64,
                                y as f64,
                                size.0 as f64,
                                size.1 as f64,
                            );
                        }
                        let (x, y) = (random(SIZE.0), random(SIZE.1));
                        let size = (10 + random(300), 10 + random(120));
                        Rect::new(x as f64, y as f64, size.0 as f64, size.1 as f64)
                    };
                    let mut all: Vec<Cover> = (0..random(most)).map(|_| cover(rect())).collect();
                    all.iter_mut()
                        .for_each(|cover| cover.key = random(3) as u64);
                    all
                };
                let (mut covers, mut doubtful) = (some(3), some(4));
                let (mut ahead, resting) = (some(5), random(3) > 0);
                if resting {
                    covers.push(place.clone());
                } else if random(2) == 0 {
                    // Readings lost it.
                    doubtful.push(cover(ALL));
                } else {
                    // They have it in two places.
                    let other = cover(text_in_row(random(200)));
                    covers.extend([place.clone(), other]);
                }
                ahead.push(place.clone());
                let mut rough = Vec::new();
                let mut room = ALL;
                if is_dragged {
                    let around = place.rect.inflated(random(40) as f64);
                    rough = vec![Cover {
                        rect: around,
                        ..place.clone()
                    }];
                    rough.extend(some(2));
                    if random(3) == 0 {
                        covers.clear();
                    }
                    room = ALL.moved(random(9) as f64 * 4.0, top as f64);
                }
                let hide = |frame: &mut Frame, covers: &[&[Cover]]| {
                    for area in areas(&covers.concat(), frame).unwrap() {
                        for y in area.y.0..area.y.1 {
                            for x in area.x.0..area.x.1 {
                                frame.pixels[(y * SIZE.0 + x) * 4 + 3] = SECRET;
                            }
                        }
                    }
                };
                hide(&mut frame, &[&covers, &rough, &doubtful]);
                hide(&mut later, &[&ahead]);
                let mut buffer = DelayBuffer::new(Duration::ZERO, usize::MAX);
                buffer.push(later.clone());
                let ahead = Ahead {
                    held: buffer.peek(later.captured).unwrap(),
                    covers: ahead,
                    resting: vec![place.clone()],
                    windows: vec![window(room)],
                };
                let ahead = (random(2) == 0).then_some(ahead);
                // When an app is late to say that something has moved, this is wrong.
                let rests = match random(4) {
                    0 => cover(text_in_row(random(200))),
                    _ => place,
                };
                let resting: Vec<Cover> = resting.then_some(rests).into_iter().collect();
                let windows = [window(room)];
                let windows = &windows[..random(2)];
                let covers = filler.fill(
                    &mut frame,
                    [covers, rough, doubtful],
                    None,
                    &resting,
                    ahead,
                    windows,
                );
                paint_covers(&mut frame, &covers);
                filler.show(&frame, &covers);
                let shown = frame.pixels.as_chunks::<4>().0;
                assert!(
                    shown.iter().all(|p| p[3] != SECRET),
                    "round {round}, step {step}"
                );
                // What it keeps of the picture is filled from later.
                let seen = filler.seen.as_ref().map(|seen| &seen.frame.pixels);
                let seen = seen
                    .into_iter()
                    .flat_map(|pixels| pixels.as_chunks::<4>().0);
                assert!(
                    seen.into_iter().all(|p| p[3] != SECRET),
                    "round {round}, step {step}: kept"
                );
            }
        }
    }

    #[test]
    fn nothing_is_filled_without_a_picture_that_viewers_may_see() {
        let mut filler = Filler::default();
        let now = Instant::now();
        let is_covered =
            |frame: Frame| frame.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 0xFF);
        assert!(is_covered(filled(
            &mut filler,
            page(now, 1, 0),
            &[window(ALL)]
        )));

        shown(
            &mut filler,
            page(now, 1, 0),
            Rect::new(20.0, 42.0, 90.0, 16.0),
        );
        filler.forget();
        assert!(is_covered(filled(
            &mut filler,
            page(now, 1, 0),
            &[window(ALL)]
        )));

        // The place of a cover in the last picture is unknown.
        shown(&mut filler, page(now, 1, 0), Rect::default());
        assert!(is_covered(filled(
            &mut filler,
            page(now, 1, 0),
            &[window(ALL)]
        )));
    }
}
