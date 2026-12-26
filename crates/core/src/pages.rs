//! Keeps track of where secrets are in pages that scroll, also of those that are out of view.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use crate::{
    Cover, Frame, Rect, SeenWindow,
    fill::{ALIKE, Area, CONTRAST, Grey, Open, Way, open, ways},
    follow::{Follower, Name, name},
};

/// When the picture hasn't changed for this long where a reading has a secret, it is there. The places in
/// a reading are up to 520 ms old, and it can have started a while before the frame.
const STILL: Duration = Duration::from_millis(750);

/// The same as in the timeline: how much later than the picture a change can show up in the text, and how
/// much later than that the picture can have it.
const TEXT_BEHIND: Duration = Duration::from_millis(160);
const SHOWN_AFTER: Duration = Duration::from_millis(52);

/// How many pixels the place next to another secret can be off.
const FOLLOWED: f64 = 4.0;

/// How many pixels the size of a secret can be off from one reading to the next.
const ROUNDED: usize = 2;

/// Follows pages by how far most of what they show went from one frame to the next. A secret that was
/// never seen at rest is placed next to one of which the place is known, because readings say how far
/// apart they are. Readings alone can't place it, because they are up to half a second behind.
#[derive(Default)]
pub(crate) struct Pages {
    /// The top left corners of secrets in the last frame, also outside of it.
    corners: HashMap<Name, Corner>,
    /// How many pixels each secret took when nothing moved.
    sizes: HashMap<Name, Size>,
    /// Pixel brightness of lines placed in full in the previous frame.
    placed: HashMap<Name, Vec<u8>>,
    still: Vec<Still>,
    /// When the last reading without a secret started, and the first one with it.
    arrived: HashMap<Name, (Instant, Instant)>,
    /// Those that went from where all readings still have them.
    astray: HashSet<Name>,
    /// The last frame, unless nothing moved in that.
    last: Option<Grey>,
}

/// In parts of a pixel, because otherwise places that are found next to one another go astray.
type Corner = (f64, f64);

type Size = (usize, usize);

/// The place of a secret in each reading that has all of it once.
type Wholes = HashMap<Name, Vec<Option<Rect>>>;

/// What a frame shows where a reading has a secret, and since when.
struct Still {
    name: Name,
    area: Area,
    values: Vec<u8>,
    /// When that changed, and since when this is known.
    changes: Vec<Instant>,
    first: Instant,
}

impl Still {
    /// Whether what shows there now is the secret. `arrived` are the starts of the last reading without
    /// it and of the first one with it.
    fn is_sure(&self, now: Instant, arrived: Option<(Instant, Instant)>) -> bool {
        let last = self.changes.last().copied().unwrap_or(self.first);
        if now.saturating_duration_since(last) >= STILL {
            return true;
        }
        let Some((before, after)) = arrived else {
            return false;
        };
        // It didn't exist much longer than that, so it can't have been anywhere else before.
        let Some(from) = before.checked_sub(TEXT_BEHIND) else {
            return false;
        };
        let to = after + SHOWN_AFTER;
        let changes = self.changes.iter().filter(|time| **time > from).count();
        // Without a change, it came to a place behind something.
        self.first <= from && last <= to && now >= to && changes == 1
    }

    /// Whether something came to this place since it is known. If not, what shows there can be what the
    /// secret is behind.
    fn has_changed(&self) -> bool {
        self.changes.iter().any(|time| *time > self.first)
    }
}

/// What a reading knows about secrets.
pub struct Sight {
    pub started: Instant,
    /// Those of which it has the place.
    pub covers: Vec<Cover>,
    /// Those that are out of view, or anywhere in their window.
    pub away: Vec<Cover>,
}

impl Sight {
    fn has(&self, wanted: Name) -> bool {
        self.covers.iter().any(|cover| name(cover) == wanted)
    }

    fn is_away(&self, wanted: Name) -> bool {
        self.away.iter().any(|cover| name(cover) == wanted)
    }
}

/// A frame in which something moved.
pub(crate) struct Moving<'a> {
    pub frame: &'a Frame,
    pub grey: &'a Grey,
    /// What viewers saw last.
    pub seen: Option<&'a Grey>,
    pub windows: &'a [SeenWindow],
    /// Where each reading around the frame has the secrets.
    pub readings: &'a [Sight],
    /// Where readings can't tell whether one is behind something.
    pub vague: &'a [Cover],
    /// Every place that has a secret or may have one.
    pub all: &'a [(&'a Cover, Area)],
}

/// The places of a secret in a frame. None when it doesn't show.
pub(crate) type Spots = Vec<(Cover, Area)>;

impl Pages {
    /// Takes note of a frame in which nothing moved.
    pub fn rest(&mut self, places: &HashMap<Name, Vec<Area>>) {
        self.corners = corners(places);
        let single = places.iter().filter(|(_, places)| places.len() == 1);
        let size = |place: &Area| (place.x.1 - place.x.0, place.y.1 - place.y.0);
        self.sizes = single.map(|(name, all)| (*name, size(&all[0]))).collect();
        self.placed.clear();
        self.still.clear();
        self.arrived.clear();
        self.astray.clear();
        self.last = None;
    }

    /// Places all secrets apart from the `known` ones. Returns their places and the windows in which that
    /// failed for some.
    pub fn place(
        &mut self,
        moving: &Moving,
        known: &HashMap<Name, Vec<Area>>,
        follower: &mut Follower,
    ) -> (HashMap<Name, Spots>, HashSet<u64>) {
        if self.last.as_ref().is_some_and(|last| {
            (last.width, last.height) != (moving.grey.width, moving.grey.height)
        }) {
            *self = Self::default();
        }
        self.corners
            .retain(|name, _| !is_new(*name, moving.readings));
        let (wholes, smeared) = self.wholes(moving);
        let turned = self.turn(moving, known, &wholes);
        let mut all = self.wait(moving);
        all.retain(|name, _| !known.contains_key(name));
        let mut sure = corners(known);
        for (name, spots) in &all {
            let [(cover, area)] = spots.as_slice() else {
                continue;
            };
            let is_own = |s: &Still| s.name == *name && s.area == *area && s.has_changed();
            if self.still.iter().any(is_own) {
                follower.meet(cover, *area, moving.frame);
            }
            sure.insert(*name, corner(area));
        }
        self.corners.extend(&sure);
        self.astray.retain(|name| {
            let is_read = moving.readings.iter().any(|r| r.has(*name));
            is_read && !known.contains_key(name)
        });
        let mut lost = HashSet::new();
        for cover in moving.readings.iter().flat_map(|r| &r.covers) {
            let name = name(cover);
            if known.contains_key(&name) || all.contains_key(&name) {
                continue;
            }
            let way = turned.get(&name.0).copied();
            if way == Some((0, 0)) && smeared.contains(&name) {
                // Its window doesn't move, so it is what changes its size.
                lost.insert(name.0);
                continue;
            }
            let is_rooted = moving.readings.iter().all(|r| r.has(name));
            let mut stayed = || {
                let spots = unmoved(name, way, moving)?;
                // It isn't among the known ones, so it doesn't look as before there.
                if follower.knows(name) && self.has_changed(&spots, moving) {
                    self.astray.insert(name);
                }
                (!self.astray.contains(&name)).then_some(spots)
            };
            let spots = stayed();
            if self.astray.contains(&name) {
                lost.insert(name.0);
                continue;
            }
            if let Some(spots) = spots.clone().filter(|_| is_rooted) {
                all.insert(name, spots);
                continue;
            }
            if is_fixed(name, moving.readings) {
                self.corners.remove(&name);
                if is_new(name, moving.readings) {
                    continue;
                }
                if let Some(spots) = unmoved(name, Some((0, 0)), moving) {
                    all.insert(name, spots);
                    continue;
                }
            }
            let own = self.corners.get(&name).copied();
            let next_to =
                |others: &HashMap<Name, Corner>| beside(name, own, others, &wholes, moving);
            let place = next_to(&sure).or_else(|| next_to(&self.corners));
            let place = place.or_else(|| self.alone(name, &wholes, moving));
            let spots = match place {
                Some((corner, size)) => {
                    self.corners.insert(name, corner);
                    // Without window bounds we can't tell that a line has scrolled out of view.
                    let window = moving.windows.iter().find(|w| w.id == cover.window);
                    let Some(room) = window.and_then(|w| Area::under(&w.frame, moving.frame))
                    else {
                        lost.insert(name.0);
                        continue;
                    };
                    let place =
                        Area::at(rounded(corner), size, moving.frame).and_then(|a| a.and(&room));
                    place
                        .and_then(|area| self.show(cover, area, size, way, moving, follower))
                        .into_iter()
                        .collect()
                }
                None if way == Some((0, 0)) && is_new(name, moving.readings) => continue,
                None => match spots {
                    Some(spots) => spots,
                    None => {
                        lost.insert(name.0);
                        continue;
                    }
                },
            };
            all.insert(name, spots);
        }
        self.placed.retain(|name, _| all.contains_key(name));
        self.last = Some(moving.grey.clone());
        (all, lost)
    }

    /// Whether one of these places looks different from the last frame.
    fn has_changed(&self, spots: &Spots, moving: &Moving) -> bool {
        let Some(before) = self.last.as_ref().or(moving.seen) else {
            return false;
        };
        let places = spots.iter().map(|(_, area)| without_cursor(*area));
        let mut places = places.filter(|_| before.width == moving.grey.width);
        places.any(|place| before.cut_out(&place) != moving.grey.cut_out(&place))
    }

    /// The secrets for which the picture says that they are where a reading has them.
    fn wait(&mut self, moving: &Moving) -> HashMap<Name, Spots> {
        let now = moving.frame.captured;
        for pair in moving.readings.windows(2) {
            let [before, after] = pair else { continue };
            for cover in &after.covers {
                let name = name(cover);
                let is_old = before.has(name) || before.is_away(name);
                if !is_old && !self.arrived.contains_key(&name) {
                    self.arrived.insert(name, (before.started, after.started));
                }
            }
        }
        let is_near = |name: &Name| moving.readings.iter().any(|r| r.has(*name));
        self.arrived.retain(|name, _| is_near(name));

        let mut last = std::mem::take(&mut self.still);
        // Those of later readings as well, because it can be there already.
        for cover in moving.readings.iter().flat_map(|r| &r.covers) {
            let name = name(cover);
            let Some(area) = Area::under(&cover.rect, moving.frame) else {
                continue;
            };
            if self.still.iter().any(|s| (s.name, s.area) == (name, area)) {
                continue;
            }
            let values = moving.grey.cut_out(&without_cursor(area));
            let known = last.iter().position(|s| (s.name, s.area) == (name, area));
            let mut still = match known {
                Some(i) => last.swap_remove(i),
                None => Still {
                    name,
                    area,
                    values: Vec::new(),
                    changes: Vec::new(),
                    first: now,
                },
            };
            if still.values != values {
                still.changes.push(now);
                still.values = values;
            }
            self.still.push(still);
        }
        let mut spots: HashMap<Name, Spots> = HashMap::new();
        for cover in moving.readings.first().into_iter().flat_map(|r| &r.covers) {
            let area = Area::under(&cover.rect, moving.frame);
            let still = |s: &&Still| s.name == name(cover) && Some(s.area) == area;
            let still = self.still.iter().find(still);
            let arrived = self.arrived.get(&name(cover)).copied();
            if let Some(still) = still.filter(|still| still.is_sure(now, arrived)) {
                let spots = spots.entry(still.name).or_default();
                spots.push((cover.clone(), still.area));
            }
        }
        spots.retain(|_, spots| spots.iter().all(|(c, _)| shows(c, moving.vague)));
        // All of its places have to be known.
        let count = |name: Name| places_in(moving.readings, name).first().map_or(0, Vec::len);
        spots.retain(|name, spots| spots.len() == count(*name));
        spots
    }

    /// Where a secret went with its page when only a part of it shows, so that nothing can be compared.
    fn alone(&self, own: Name, wholes: &Wholes, moving: &Moving) -> Option<(Corner, Size)> {
        let corner = *self.corners.get(&own)?;
        let size = self.size(own, wholes, moving.frame)?;
        let window = moving.windows.iter().find(|w| w.id == own.0)?;
        let room = Area::under(&window.frame, moving.frame)?;
        let place = Area::at(rounded(corner), size, moving.frame);
        let place = place.and_then(|place| place.and(&room));
        let is_whole = place.is_some_and(|place| place.size() == size.0 * size.1);
        (!is_whole).then_some((corner, size))
    }

    /// How many pixels get painted for a secret.
    fn size(&self, own: Name, wholes: &Wholes, frame: &Frame) -> Option<Size> {
        let known = self.sizes.get(&own).copied();
        known.or_else(|| size(wholes.get(&own)?, frame))
    }

    /// At the edge of the page, a reading has only a part of a line, and that isn't its place. Neither is
    /// everywhere that it was while its window moved, which is larger in both directions. Also returns those
    /// that are larger in some reading.
    fn wholes(&self, moving: &Moving) -> (Wholes, HashSet<Name>) {
        let mut smeared = HashSet::new();
        let names = moving.readings.iter().flat_map(|r| &r.covers).map(name);
        let names: HashSet<Name> = names.collect();
        let mut whole = |name: Name| {
            let mut places = places_in(moving.readings, name);
            let all: Vec<Rect> = places.iter().flatten().copied().collect();
            let known = self.sizes.get(&name);
            let is_smeared = |rect: &Rect| {
                let mut others = all.iter();
                let now = size(&[Some(*rect)], moving.frame);
                let is_larger = known.zip(now).is_some_and(|(known, now)| {
                    now.0 > known.0 + ROUNDED && now.1 > known.1 + ROUNDED
                });
                is_larger || others.any(|other| other.w + 1.0 < rect.w && other.h + 1.0 < rect.h)
            };
            if all.iter().any(is_smeared) {
                smeared.insert(name);
            }
            for places in &mut places {
                places.retain(|rect| !is_smeared(rect));
            }
            let heights = places.iter().flatten().map(|rect| rect.h);
            let tallest = heights.fold(0.0, f64::max);
            let single = places.iter().map(|places| match places.as_slice() {
                [place] => Some(*place).filter(|place| place.h > tallest - 1.0),
                _ => None,
            });
            (name, single.collect())
        };
        let wholes = names.into_iter().map(&mut whole).collect();
        (wholes, smeared)
    }

    /// The part of a placed secret that shows.
    fn show(
        &mut self,
        cover: &Cover,
        place: Area,
        size: Size,
        way: Option<Way>,
        moving: &Moving,
        follower: &mut Follower,
    ) -> Option<(Cover, Area)> {
        let Moving { frame, grey, .. } = moving;
        let is_whole = place.size() == size.0 * size.1;
        let placed = self.placed.entry(name(cover)).or_default();
        let values = match is_whole {
            true => grey.cut_out(&place),
            false => Vec::new(),
        };
        let mut hidden = (0, 0);
        if way.is_some_and(|way| way != (0, 0))
            && let Some(before) = self.last.as_ref().or(moving.seen)
        {
            // What a reading has there doesn't belong to the page, such as text in a field.
            let own = moving.readings.iter().flat_map(|r| &r.covers);
            let mut own = own.filter(|c| name(c) == name(cover));
            let is_read = own.any(|c| {
                let read = Area::under(&c.rect, frame);
                read.is_some_and(|read| {
                    read.size() == place.size()
                        && is_same(self::corner(&read), self::corner(&place), FOLLOWED)
                })
            });
            if !is_read {
                hidden = still_rows(&place, grey, before);
            }
            // What goes along with the page is a part of it.
            if is_whole && values == *placed {
                follower.meet(cover, place, frame);
            }
        }
        *placed = values;
        let (top, bottom) = hidden;
        let y = (place.y.0 + top, place.y.1.saturating_sub(bottom));
        let place = (y.0 < y.1).then_some(Area { y, ..place })?;
        let cover = Cover {
            rect: place.covered(frame),
            ..cover.clone()
        };
        Some((cover, place))
    }

    /// Moves everything along with its page, and returns how far the page of each window went. Forgets
    /// what is in windows for which nothing says so.
    fn turn(
        &mut self,
        moving: &Moving,
        known: &HashMap<Name, Vec<Area>>,
        wholes: &Wholes,
    ) -> HashMap<u64, Way> {
        /// So many cells have to say the same.
        const AGREE: usize = 3;
        let Moving { frame, grey, .. } = moving;
        let before = self.last.as_ref().or(moving.seen);
        let before = before.filter(|b| (b.width, b.height) == (grey.width, grey.height));
        let way = |window: u64| -> Option<Way> {
            let before = before?;
            let own = moving.all.iter().filter(|(c, _)| c.window == window);
            let places: Vec<Area> = own.map(|(_, place)| *place).collect();
            let open = open(&places, &[], frame, grey);
            let says: Vec<&Open> = open.iter().filter(|o| o.contrast > CONTRAST).collect();
            let ways = ways(grey, before, &says);
            let is_still = |open: &&Open| {
                let then = before.cut_out(&open.cell);
                then == grey.cut_out(&open.cell)
            };
            let (still, moved): (Vec<&Open>, Vec<&Open>) =
                says.iter().partition(|open| is_still(open));
            // Pages can look alike from one part to the next, so nearly everything that was in view
            // before has to have gone the same way.
            let is_most = |count: usize, all: usize| 5 * count >= 4 * all;
            if !says.is_empty() && is_most(still.len(), says.len()) {
                return Some((0, 0));
            }
            let hull = moved.iter().map(|open| open.cell).reduce(Area::hull)?;
            let size = (grey.width, grey.height);
            let share = |way: &isize| {
                let was_there = |open: &&&Open| {
                    let then = open.cell.before((0, *way), size);
                    then.is_some_and(|then| hull.holds(&then))
                };
                let went =
                    |open: &&&Open| open.difference(grey, before, (0, *way), ALIKE).is_some();
                let old: Vec<&&Open> = moved.iter().filter(was_there).collect();
                let count = old.iter().copied().filter(went).count();
                (count >= AGREE && is_most(count, old.len())).then_some((count, *way))
            };
            let (_, way) = ways.iter().filter_map(share).max()?;
            Some((0, way))
        };
        let windows: HashSet<u64> = moving.all.iter().map(|(cover, _)| cover.window).collect();
        // A window that is dragged takes all of its secrets along.
        let now = corners(known);
        let along = |window: u64| -> Option<Way> {
            let own = now.iter().filter(|(name, _)| name.0 == window);
            let mut ways = own.filter_map(|(name, now)| {
                let then = self.corners.get(name)?;
                Some(rounded((now.0 - then.0, now.1 - then.1)))
            });
            let first = ways.next()?;
            ways.all(|way| way == first).then_some(first)
        };
        let turned = windows.into_iter();
        let turned = turned.filter_map(|w| Some((w, way(w).or_else(|| along(w))?)));
        let turned: HashMap<u64, Way> = turned.collect();
        self.corners.retain(|name, corner| {
            // Not everything in a window scrolls.
            let stayed = || {
                let mut places = places_in(moving.readings, *name).into_iter();
                if places.next()? != places.next()? {
                    return None;
                }
                let size = size(wholes.get(name)?, frame)?;
                let place = without_cursor(Area::at(rounded(*corner), size, frame)?);
                let is_still = before?.cut_out(&place) == grey.cut_out(&place);
                Some(is_still && grey.contrast(&place) > CONTRAST)
            };
            let Some(way) = turned.get(&name.0) else {
                return false;
            };
            if *way != (0, 0) && stayed() != Some(true) {
                *corner = (corner.0 + way.0 as f64, corner.1 + way.1 as f64);
            }
            true
        });
        turned
    }
}

/// The place without its ends, because a cursor can blink there.
fn without_cursor(area: Area) -> Area {
    const CURSOR: usize = 4;
    let x = (area.x.0 + CURSOR, area.x.1.saturating_sub(CURSOR));
    if x.0 < x.1 { Area { x, ..area } } else { area }
}

/// The top left corners of the secrets that are in one place only.
fn corners(places: &HashMap<Name, Vec<Area>>) -> HashMap<Name, Corner> {
    let single = places.iter().filter_map(|(name, places)| {
        let [place] = places.as_slice() else {
            return None;
        };
        Some((*name, corner(place)))
    });
    single.collect()
}

fn corner(place: &Area) -> Corner {
    (place.x.0 as f64, place.y.0 as f64)
}

fn rounded((x, y): Corner) -> Way {
    (x.round() as isize, y.round() as isize)
}

fn is_same(a: Corner, b: Corner, most: f64) -> bool {
    (a.0 - b.0).abs() <= most && (a.1 - b.1).abs() <= most
}

/// Where each reading has a secret.
fn places_in(readings: &[Sight], wanted: Name) -> Vec<Vec<Rect>> {
    let places = |reading: &Sight| {
        let own = reading.covers.iter().filter(|cover| name(cover) == wanted);
        own.map(|cover| cover.rect).collect()
    };
    readings.iter().map(places).collect()
}

/// Whether the picture shows a secret where a reading has it, as far as that can tell.
pub(crate) fn shows(cover: &Cover, vague: &[Cover]) -> bool {
    let mut other = vague.iter().filter(|v| v.window == cover.window);
    !other.any(|v| v.rect != cover.rect && v.rect.intersection(&cover.rect).is_some())
}

/// Whether a secret turned up around this frame. Where it did, it is covered already, and what is known
/// from before is about another page.
pub(crate) fn is_new(own: Name, readings: &[Sight]) -> bool {
    let first = readings.first();
    !first.is_some_and(|first| first.has(own) || first.is_away(own))
}

/// Whether a secret stays in one place while others in its window move, such as what someone types below
/// a chat.
fn is_fixed(own: Name, readings: &[Sight]) -> bool {
    let having: Vec<&Sight> = readings.iter().filter(|r| r.has(own)).collect();
    let places = |wanted: Name| {
        let places = having.iter().map(move |reading| {
            let own = reading.covers.iter().filter(|cover| name(cover) == wanted);
            own.map(|cover| cover.rect).collect::<Vec<Rect>>()
        });
        places.filter(|places| !places.is_empty())
    };
    let stays = |wanted: Name| {
        let mut places = places(wanted);
        let first = places.next();
        places.all(|places| Some(places) == first)
    };
    let mut others = having.iter().flat_map(|r| &r.covers).map(name);
    stays(own) && others.any(|other| other.0 == own.0 && other != own && !stays(other))
}

/// The places of a secret that readings only have in the same ones, if it was there in this frame.
fn unmoved(own: Name, way: Option<Way>, moving: &Moving) -> Option<Spots> {
    let places = places_in(moving.readings, own);
    let is_still = way == Some((0, 0));
    if is_still && places.first().is_some_and(Vec::is_empty) {
        // It is going to scroll into view.
        return Some(Vec::new());
    }
    let mut seen = places.iter().filter(|places| !places.is_empty());
    let first = seen.next()?;
    let is_same = seen.all(|places| places == first);
    if !is_same || !is_still && places.iter().any(Vec::is_empty) {
        return None;
    }
    let mut covers = moving.readings.iter().flat_map(|r| &r.covers);
    let cover = covers.find(|cover| name(cover) == own)?;
    let spots = first.iter().map(|rect| {
        let area = Area::under(rect, moving.frame)?;
        let rect = *rect;
        Some((
            Cover {
                rect,
                ..cover.clone()
            },
            area,
        ))
    });
    spots.collect()
}

/// How many pixels get painted for a secret at one of these places.
fn size(places: &[Option<Rect>], frame: &Frame) -> Option<Size> {
    let Rect { w, h, .. } = places.iter().flatten().next()?;
    // Away from the edges of the frame, which would cut it off.
    let (x, y) = (frame.desktop.x + 16.0, frame.desktop.y + 16.0);
    let area = Area::under(&Rect::new(x, y, *w, *h), frame)?;
    Some((area.x.1 - area.x.0, area.y.1 - area.y.0))
}

/// Where the top left corner of a secret is when that of another one in its window is known, and its size.
/// Most readings that have both have to have them equally far apart. Then they are in the same page, which
/// went by as a whole. What followed that until now is more exact, so `followed` stays when one of them agrees.
fn beside(
    own: Name,
    followed: Option<Corner>,
    others: &HashMap<Name, Corner>,
    wholes: &Wholes,
    moving: &Moving,
) -> Option<(Corner, Size)> {
    /// How far off places are, in points.
    const EXACT: f64 = 1.5;
    let frame = moving.frame;
    let mine = wholes.get(&own)?;
    let size = size(mine, frame)?;
    let others = others.iter().filter(|(o, _)| o.0 == own.0 && **o != own);
    // Text can stay where it is and later show up in a page that scrolls, such as a message that gets
    // sent. Then what is in that page later says nothing about now.
    let stays = mine.len() > 1 && mine[0].is_some() && mine[0] == mine[1];
    let told = others.filter_map(|(other, now)| {
        let theirs = wholes.get(other)?;
        if stays && theirs[0].is_none() {
            return None;
        }
        let pairs = theirs.iter().zip(mine);
        let pairs = pairs.filter_map(|(other, own)| Some(((*other)?, (*own)?)));
        let pairs: Vec<(Rect, Rect)> = pairs.collect();
        let apart = |(other, own): &(Rect, Rect)| (own.x - other.x, own.y - other.y);
        let same = |a: &(Rect, Rect)| {
            let same = |b: &&(Rect, Rect)| is_same(apart(a), apart(b), EXACT);
            pairs.iter().filter(same).collect::<Vec<_>>()
        };
        let most = pairs.iter().map(same).max_by_key(Vec::len)?;
        // When only one of the two moves, they aren't in the same page.
        let moves = |pairs: &[&(Rect, Rect)]| {
            let first = pairs[0].0;
            let mut others = pairs.iter();
            others.any(|(other, _)| !is_same((other.x, other.y), (first.x, first.y), EXACT))
        };
        let all: Vec<&(Rect, Rect)> = pairs.iter().collect();
        let is_apart = most.len() < pairs.len() && !moves(&all);
        if 2 * most.len() <= pairs.len() || moves(&all) && !moves(&most) || is_apart {
            return None;
        }
        let count = most.len() as f64;
        let average = |along: fn(Corner) -> f64| {
            let all = most.iter().map(|pair| along(apart(pair)));
            all.sum::<f64>() / count
        };
        let corner = (
            now.0 + average(|(x, _)| x) * f64::from(frame.width) / frame.desktop.w,
            now.1 + average(|(_, y)| y) * f64::from(frame.height) / frame.desktop.h,
        );
        Some((most.len(), *other, corner))
    });
    let told: Vec<(usize, Name, Corner)> = told.collect();
    let agrees = |own: &Corner| {
        told.iter()
            .any(|(_, _, told)| is_same(*own, *told, FOLLOWED))
    };
    let followed = followed.filter(agrees);
    let most = told
        .iter()
        .max_by_key(|(count, other, _)| (*count, *other))?;
    Some((followed.unwrap_or(most.2), size))
}

/// How many rows at the top and at the bottom of a place stayed the same while its page went by, when that
/// is most of it. Then it is behind something.
fn still_rows(place: &Area, now: &Grey, before: &Grey) -> (usize, usize) {
    let is_still = |y: &usize| now.row(place.x, *y) == before.row(place.x, *y);
    let half = (place.y.1 - place.y.0).div_ceil(2);
    let most = |count: usize| if count < half { 0 } else { count };
    let top = (place.y.0..place.y.1).take_while(is_still).count();
    let bottom = (place.y.0..place.y.1).rev().take_while(is_still).count();
    (most(top), most(bottom))
}
