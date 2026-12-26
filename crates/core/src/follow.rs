//! Follows secrets from frame to frame by what they look like.

use std::{
    collections::HashMap,
    ops::RangeInclusive,
    time::{Duration, Instant},
};

use crate::{
    Cover, Frame,
    fill::{ALIKE, Area, CONTRAST, Grey, Way, brightness, contrast},
};

/// How wide the parts of a text are that get compared on their own.
const PART: usize = 64;

/// The window and the key of a cover.
pub(crate) type Name = (u64, u64);

pub(crate) fn name(cover: &Cover) -> Name {
    (cover.window, cover.key)
}

/// What secrets look like where a reading has them. A picture between two readings can then be
/// covered where the text really is, and not everywhere it may have been.
///
/// This only says where one more cover goes. A wrong place is no leak, because the text stays covered
/// where readings found it, and everywhere else it may be is filled from pictures that viewers may
/// see.
#[derive(Default)]
pub(crate) struct Follower {
    known: HashMap<Name, Look>,
}

struct Look {
    cover: Cover,
    size: (usize, usize),
    /// The brightness of its pixels, row by row.
    values: Vec<u8>,
    contrast: f32,
    telling: Telling,
    /// Where it was last, and when. A page can show the same secret several times.
    places: Vec<Area>,
    seen: Instant,
}

/// The part of a row with the most to see. It rules out most places.
struct Telling {
    row: usize,
    x: (usize, usize),
    /// How much it may differ.
    most: u32,
}

impl Follower {
    /// Takes note of what each secret looks like. `resting` are those of which all places in this
    /// picture are known, and this returns the places of each that is inside it as a whole. One that is
    /// known already doesn't change with a picture from later than `now`.
    pub fn learn(
        &mut self,
        frame: &Frame,
        resting: &[Cover],
        now: Instant,
    ) -> HashMap<Name, Vec<Area>> {
        /// How long to look for one that readings lost. In more time than that, it has gone.
        const FORGET: Duration = Duration::from_secs(5);
        let is_recent = |look: &Look| now.saturating_duration_since(look.seen) < FORGET;
        self.known.retain(|_, look| is_recent(look));
        let mut all: HashMap<Name, Vec<Area>> = HashMap::new();
        for cover in resting {
            let place = Area::under(&cover.rect, frame);
            all.entry(name(cover)).or_default().extend(place);
        }
        // A part of one says too little about where all of it is later.
        for cover in resting {
            if !frame.desktop.holds(&cover.rect) {
                all.remove(&name(cover));
            }
        }
        for cover in resting {
            let name = name(cover);
            if frame.captured > now && self.known.contains_key(&name) {
                continue;
            }
            let Some(places) = all.get(&name) else {
                continue;
            };
            // What it looked like before says nothing when it can't be recognised now.
            match Look::new(frame, cover, places, now) {
                Some(look) => self.known.insert(name, look),
                None => self.known.remove(&name),
            };
        }
        all
    }

    pub fn knows(&self, name: Name) -> bool {
        self.known.contains_key(&name)
    }

    pub fn last_seen(&self, name: Name) -> Option<Instant> {
        self.known.get(&name).map(|look| look.seen)
    }

    /// Forgets what a secret looks like, because that is somewhere else as well.
    pub fn forget(&mut self, name: Name) {
        self.known.remove(&name);
    }

    /// Forgets all secrets for which this is true. It gets to know where each was when its look was
    /// learned, and when it was seen last.
    pub fn forget_all(&mut self, is_wrong: impl Fn(&Cover, Instant) -> bool) {
        self.known
            .retain(|_, look| !is_wrong(&look.cover, look.seen));
    }

    /// Takes note of what a secret looks like that shows in a frame between two readings.
    pub fn meet(&mut self, cover: &Cover, place: Area, frame: &Frame) {
        if let Some(look) = Look::new(frame, cover, &[place], frame.captured) {
            self.known.insert(name(cover), look);
        }
    }

    /// Whether a secret looks as it did before in the only places it can be in. `None` when that can't be
    /// compared.
    pub fn confirm(
        &mut self,
        name: Name,
        places: &[Area],
        frame: &Frame,
        grey: &Grey,
        limit: f32,
    ) -> Option<bool> {
        let look = self.known.get_mut(&name)?;
        let is_whole = |place: &Area| (place.x.1 - place.x.0, place.y.1 - place.y.0) == look.size;
        if places.len() != look.places.len() || !places.iter().all(is_whole) {
            return None;
        }
        let off = |place: &Area| -> u32 {
            let rows = (place.y.0..place.y.1).flat_map(|y| grey.row(place.x, y));
            let pairs = look.values.iter().zip(rows);
            pairs.map(|(a, b)| u32::from(a.abs_diff(*b))).sum()
        };
        let off: u32 = places.iter().map(off).sum();
        let is_there = off as f32 <= look.most() as f32 * limit / ALIKE;
        if is_there {
            (look.places, look.seen) = (places.to_vec(), frame.captured);
        }
        Some(is_there)
    }

    /// The secrets that were in a window not long ago.
    pub fn in_window(&self, window: u64) -> impl Iterator<Item = Name> {
        let all = self.known.keys().copied();
        all.filter(move |name| name.0 == window)
    }

    /// The covers for a secret, if it looks as it did before and shows as a whole. `areas` are those
    /// it may be in, and `limit` how much it may differ. When it is there several times, all have to have moved the same way.
    pub fn find(
        &mut self,
        name: Name,
        frame: &Frame,
        grey: &Grey,
        areas: &[Area],
        limit: f32,
    ) -> Option<Vec<(Cover, Area)>> {
        /// How far to look around where it was last, in pixels.
        const NEAR: isize = 96;
        /// How exact places are.
        const EXACT: isize = 6;
        let look = self.known.get_mut(&name)?;
        let (width, height) = (look.size.0 as isize, look.size.1 as isize);
        let first = look.places[0];
        let (x, y) = (first.x.0 as isize, first.y.0 as isize);
        // Most of what moves goes straight up or down, or to the side.
        let mut ranges = vec![
            (0..=0, 0..=0),
            (0..=0, -y..=grey.height as isize - y),
            (-x..=grey.width as isize - x, 0..=0),
            (-NEAR..=NEAR, -NEAR..=NEAR),
        ];
        for area in areas {
            // When it is as wide or as high as the text, it says where that went.
            let (from, to) = (area.x.0 as isize, area.x.1 as isize);
            let (top, bottom) = (area.y.0 as isize, area.y.1 as isize);
            let is_column = to - from <= width + 4 * EXACT;
            let is_row = bottom - top <= height + 4 * EXACT;
            if is_column || is_row {
                ranges.push((
                    from - EXACT - x..=(to - width).max(from) + EXACT - x,
                    top - EXACT - y..=(bottom - height).max(top) + EXACT - y,
                ));
            }
        }
        let is_same = |way: Way| {
            let mut places = (0..look.places.len()).map(|i| look.place(i, way, grey));
            let has_all = |place: &Area| look.has_all_letters(place, grey);
            limit >= ALIKE || places.all(|place| place.as_ref().is_some_and(has_all))
        };
        let mut best = None;
        for (right, down) in ranges {
            best = look.search(grey, right, &down, best);
            if best.is_some_and(|(off, way)| off < look.most() / 3 && is_same(way)) {
                break;
            }
        }
        let most = look.most() as f32 * limit / ALIKE;
        let (_, way) = best.filter(|(off, way)| *off as f32 <= most && is_same(*way))?;
        let places = (0..look.places.len()).map(|i| look.place(i, way, grey));
        let places: Vec<Area> = places.collect::<Option<_>>()?;
        // An empty place is about as far off as this allows.
        let shows = |area: &Area| 2.0 * grey.contrast(area) > look.contrast;
        if !places.iter().all(shows) {
            return None;
        }
        if !places
            .iter()
            .all(|place| areas.iter().any(|area| area.and(place).is_some()))
        {
            return None;
        }
        (look.places, look.seen) = (places, frame.captured);
        let cover = |area: &Area| {
            (
                Cover {
                    rect: area.covered(frame),
                    ..look.cover.clone()
                },
                *area,
            )
        };
        Some(look.places.iter().map(cover).collect())
    }
}

/// How much something differs, and which way it went.
type Match = (u32, Way);

impl Look {
    /// `None` when there is too little to see.
    fn new(frame: &Frame, cover: &Cover, places: &[Area], seen: Instant) -> Option<Self> {
        /// Larger ones are windows, not text.
        const LARGEST: usize = 100_000;
        let place = places.first().filter(|place| place.size() <= LARGEST)?;
        let size = (place.x.1 - place.x.0, place.y.1 - place.y.0);
        let is_same = |a: &Area| (a.x.1 - a.x.0, a.y.1 - a.y.0) == size;
        let values = brightness(frame, place);
        let all = contrast(values.chunks_exact(size.0), values.len());
        let mut telling = None;
        for (row, values) in values.chunks_exact(size.0).enumerate() {
            for (i, part) in values.chunks(PART).enumerate() {
                let own = contrast([part].into_iter(), part.len());
                if telling.as_ref().is_none_or(|(most, _)| own > *most) {
                    let x = (i * PART, i * PART + part.len());
                    let most = (1.3 * ALIKE * (own + 1.0) * part.len() as f32) as u32;
                    telling = Some((own, Telling { row, x, most }));
                }
            }
        }
        let (_, telling) = telling?;
        (all > CONTRAST && places.iter().all(is_same)).then(|| Self {
            cover: cover.clone(),
            size,
            contrast: all,
            telling,
            values,
            places: places.to_vec(),
            seen,
        })
    }

    fn search(
        &self,
        grey: &Grey,
        right: RangeInclusive<isize>,
        down: &RangeInclusive<isize>,
        mut best: Option<Match>,
    ) -> Option<Match> {
        for down in down.clone() {
            for right in right.clone() {
                let most = best.map_or(self.most(), |best| best.0);
                let off = self.difference(grey, (right, down), most);
                best = off.map(|off| (off, (right, down))).or(best);
            }
        }
        best
    }

    /// Whether each letter of it is there. Numbers in a list can differ in only one digit, and something in
    /// front of the text can be a large part of what it looks like. A cursor can blink at its ends.
    fn has_all_letters(&self, place: &Area, grey: &Grey) -> bool {
        const LETTER: usize = 12;
        const CURSOR: usize = 4;
        /// The same letters were below 0.1, and different ones above 0.18.
        const SAME: f32 = 0.15;
        let end = self.size.0.saturating_sub(CURSOR);
        (CURSOR..end).step_by(LETTER).all(|from| {
            let to = (from + LETTER).min(end);
            let own = self.values.chunks_exact(self.size.0);
            let own = own.map(|row| &row[from..to]);
            let there =
                (place.y.0..place.y.1).map(|y| grey.row((place.x.0 + from, place.x.0 + to), y));
            let pairs = own.clone().flatten().zip(there.flatten());
            let off: u32 = pairs.map(|(a, b)| u32::from(a.abs_diff(*b))).sum();
            let size = (to - from) * self.size.1;
            off as f32 <= SAME * (contrast(own, size) + 1.0) * size as f32
        })
    }

    /// The most that it may differ altogether.
    fn most(&self) -> u32 {
        let size = self.values.len() * self.places.len();
        (ALIKE * (self.contrast + 1.0) * size as f32) as u32
    }

    /// How much it differs from what is there when it went that way, unless that is `most` or more.
    fn difference(&self, grey: &Grey, way: Way, most: u32) -> Option<u32> {
        let off = |place: &Area, row: usize, (from, to): (usize, usize)| -> u32 {
            let own = &self.values[row * self.size.0..][from..to];
            let there = grey.row((place.x.0 + from, place.x.0 + to), place.y.0 + row);
            let pairs = own.iter().zip(there);
            pairs.map(|(a, b)| u32::from(a.abs_diff(*b))).sum()
        };
        let mut sum = 0;
        for i in 0..self.places.len() {
            let place = self.place(i, way, grey)?;
            let Telling {
                row,
                x,
                most: least,
            } = self.telling;
            if off(&place, row, x) > least {
                return None;
            }
            for row in 0..self.size.1 {
                sum += off(&place, row, (0, self.size.0));
                if sum >= most {
                    return None;
                }
            }
        }
        Some(sum)
    }

    fn place(&self, i: usize, (right, down): Way, grey: &Grey) -> Option<Area> {
        let place = &self.places[i];
        let x = place.x.0.checked_add_signed(right)?;
        let y = place.y.0.checked_add_signed(down)?;
        let (to, bottom) = (x + self.size.0, y + self.size.1);
        (to <= grey.width && bottom <= grey.height).then_some(Area {
            x: (x, to),
            y: (y, bottom),
        })
    }
}
