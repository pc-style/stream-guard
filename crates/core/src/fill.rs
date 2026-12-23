//! Fills places that nobody can vouch for from pictures that viewers may see.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use crate::{
    Cover, Frame, HeldFrame, Rect, SeenWindow,
    paint::{covered_by_paint, is_whole, pixels_under},
};

/// Pictures are compared in cells of this many pixels.
const CELL: (usize, usize) = (64, 16);

/// How far the picture may have moved between two frames is tried for this many places at most.
const TRIES: usize = 4;

/// Two ways to move are enough for a page and a list in it.
const WAYS: usize = 2;

/// A window keeps its last picture when more than this part of it would be covered otherwise.
const MOST_COVERED: f64 = 0.2;

/// How long a window may keep its last picture.
const LONGEST: Duration = Duration::from_secs(3);

/// Fills doubtful places of frames. The frames themselves only say how far the page in them has
/// scrolled. Every pixel that is filled in comes from a picture that viewers may see, so a wrong
/// guess can show an old part of a page but nothing that has to stay hidden.
///
/// A page can also scroll so fast that no such picture shows most of what goes by. Nobody can read
/// that either, so the window keeps its last picture until the page slows down.
#[derive(Default)]
pub struct Filler {
    /// What viewers saw last.
    seen: Option<Safe>,
    /// A later frame, as they are going to see it.
    ahead: Option<Safe>,
    /// The brightness of the latest frame that had something to fill.
    grey: Option<Grey>,
    /// Since when each window would have been covered too much.
    kept: HashMap<u64, Instant>,
}

/// A picture that viewers may see, apart from what its covers hide.
struct Safe {
    frame: Frame,
    covers: Vec<Cover>,
    /// Where those get painted.
    hidden: Vec<Area>,
    grey: Option<Grey>,
}

impl Filler {
    /// Fills `doubtful` places of a frame, and returns everything that has to be covered in it, as
    /// `covers` do anyway. `ahead` is a later frame and all that is covered in it. `windows` are
    /// those in the frame, front to back.
    pub fn fill(
        &mut self,
        frame: &mut Frame,
        mut covers: Vec<Cover>,
        doubtful: Vec<Cover>,
        ahead: Option<(HeldFrame, Vec<Cover>)>,
        windows: &[SeenWindow],
    ) -> Vec<Cover> {
        let places = areas(&doubtful, frame).filter(|places| !places.is_empty());
        let Some(places) = places else {
            self.kept.clear();
            covers.extend(doubtful);
            return covers;
        };
        let left = self.fill_places(frame, &places, ahead);
        let keeps = self.windows_to_keep(frame, &doubtful, &left, windows);
        let left = left.into_iter().map(|(i, area)| Cover {
            rect: area.covered(frame),
            ..doubtful[i].clone()
        });
        covers.extend(left);
        for area in keeps {
            covers = self.keep(frame, &area, covers);
        }
        covers
    }

    /// Fills what can be filled, and returns the rest. Each part comes with the number of its place.
    fn fill_places(
        &mut self,
        frame: &mut Frame,
        places: &[Area],
        ahead: Option<(HeldFrame, Vec<Cover>)>,
    ) -> Vec<(usize, Area)> {
        self.look_ahead(ahead);
        let grey = self.grey.insert(Grey::new(frame));
        let mut open = open(places, frame, grey);
        for safe in [&mut self.ahead, &mut self.seen].into_iter().flatten() {
            if !safe.frame.is_like(frame) {
                continue;
            }
            let before = safe.grey.get_or_insert_with(|| Grey::new(&safe.frame));
            let ways = ways(grey, before, &open);
            let found: Vec<Option<isize>> = open
                .iter()
                .map(|open| open.way(grey, before, &ways))
                .collect();
            let found = without_specks(&open, found);
            for (open, way) in open.iter_mut().zip(found) {
                if let Some(way) = way {
                    open.fill(frame, &safe.frame, way, &safe.hidden);
                }
            }
        }
        merged(open)
    }

    /// The visible parts of the windows of which too much is `left` to cover.
    fn windows_to_keep(
        &mut self,
        frame: &Frame,
        doubtful: &[Cover],
        left: &[(usize, Area)],
        windows: &[SeenWindow],
    ) -> Vec<Area> {
        let mut kept = HashMap::new();
        let mut areas = Vec::new();
        let mut front: Vec<Area> = Vec::new();
        for window in windows.iter().filter(|window| window.desktop.is_none()) {
            let Some(whole) = Area::under(&window.frame, frame) else {
                continue;
            };
            let mut visible = vec![whole];
            for front in &front {
                visible = visible.iter().flat_map(|part| part.minus(front)).collect();
            }
            front.push(whole);
            let own = left
                .iter()
                .filter(|(i, _)| doubtful[*i].window == window.id);
            let own = own.flat_map(|(_, part)| visible.iter().filter_map(|area| area.and(part)));
            let covered = size_together(own);
            let size: usize = visible.iter().map(Area::size).sum();
            // One that can't be read stays covered, so its last picture would only get older.
            if window.unreadable.is_some() || covered as f64 <= MOST_COVERED * size as f64 {
                continue;
            }
            let since = self.kept.get(&window.id).copied();
            let since = since.unwrap_or(frame.captured);
            kept.insert(window.id, since);
            if frame.captured.saturating_duration_since(since) < LONGEST {
                areas.extend(visible);
            }
        }
        self.kept = kept;
        areas
    }

    /// Shows a part of the last picture again, with what was covered there. Returns all covers.
    fn keep(&mut self, frame: &mut Frame, area: &Area, covers: Vec<Cover>) -> Vec<Cover> {
        let seen = self.seen.as_ref().filter(|seen| seen.frame.is_like(frame));
        let Some((seen, now)) = seen.zip(areas(&covers, frame)) else {
            return covers;
        };
        // What viewers see doesn't match this frame anymore.
        self.grey = None;
        copy(frame, &seen.frame, area, 0);
        let part = |cover: &Cover, area: Area| Cover {
            rect: area.covered(frame),
            ..cover.clone()
        };
        let outside = covers.iter().zip(&now);
        let outside = outside.flat_map(|(cover, whole)| {
            let parts = whole.minus(area).into_iter();
            parts.map(|rest| part(cover, rest))
        });
        let inside = seen.covers.iter().zip(&seen.hidden);
        let inside = inside.filter_map(|(cover, whole)| Some(part(cover, whole.and(area)?)));
        outside.chain(inside).collect()
    }

    /// Takes note of a picture that viewers get to see. `covers` are painted in it already.
    pub fn show(&mut self, frame: &Frame, covers: &[Cover]) {
        self.seen = areas(covers, frame).map(|hidden| Safe {
            frame: frame.clone(),
            covers: covers.to_vec(),
            hidden,
            grey: self.grey.take(),
        });
    }

    /// Forgets everything, because other rules apply from now on.
    pub fn forget(&mut self) {
        *self = Self::default();
    }

    fn look_ahead(&mut self, ahead: Option<(HeldFrame, Vec<Cover>)>) {
        let last = self.ahead.take();
        let Some((held, covers)) = ahead else { return };
        let last = last.filter(|last| last.frame.captured == held.captured());
        let (frame, grey) = match last {
            Some(last) => (Some(last.frame), last.grey),
            None => (held.unpack(), None),
        };
        self.ahead = frame.and_then(|frame| {
            Some(Safe {
                hidden: areas(&covers, &frame)?,
                covers,
                frame,
                grey,
            })
        });
    }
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

/// Splits places into cells.
fn open(places: &[Area], frame: &Frame, grey: &Grey) -> Vec<Open> {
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
            if !parts.is_empty() {
                open.push(Open {
                    cell,
                    contrast: grey.contrast(&cell),
                    parts,
                });
            }
        }
    }
    open
}

/// A part of a picture, from the first pixel up to the one after the last.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    x: (usize, usize),
    y: (usize, usize),
}

impl Area {
    /// What gets painted for `rect`. `None` when that is unknown.
    fn under(rect: &Rect, frame: &Frame) -> Option<Self> {
        let (x, y) = pixels_under(rect, frame)?;
        Some(Self {
            x: (x.start, x.end),
            y: (y.start, y.end),
        })
    }

    /// The place to cover, so that this gets painted.
    fn covered(&self, frame: &Frame) -> Rect {
        covered_by_paint(self.x.0..self.x.1, self.y.0..self.y.1, frame)
    }

    fn size(&self) -> usize {
        (self.x.1 - self.x.0) * (self.y.1 - self.y.0)
    }

    fn hull(self, other: Self) -> Self {
        Self {
            x: (self.x.0.min(other.x.0), self.x.1.max(other.x.1)),
            y: (self.y.0.min(other.y.0), self.y.1.max(other.y.1)),
        }
    }

    fn holds(&self, other: &Self) -> bool {
        self.x.0 <= other.x.0
            && self.x.1 >= other.x.1
            && self.y.0 <= other.y.0
            && self.y.1 >= other.y.1
    }

    fn and(&self, other: &Self) -> Option<Self> {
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

    /// Where this was in a picture from which everything went down by `way`, if all of it was
    /// inside.
    fn before(&self, way: isize, height: usize) -> Option<Self> {
        let from = self.y.0.checked_add_signed(-way)?;
        let to = self.y.1.checked_add_signed(-way)?;
        (to <= height).then_some(Self {
            x: self.x,
            y: (from, to),
        })
    }
}

/// A cell with places that aren't filled yet, each with the number of the cover it is from.
struct Open {
    cell: Area,
    /// How far its pixels are from their average.
    contrast: f32,
    parts: Vec<(usize, Area)>,
}

/// How much cells may differ, compared with what there is to see in them. The same text stayed below
/// 0.45 in pages that were scrolled and then scaled down, and other text was above 0.75.
const ALIKE: f32 = 0.45;

impl Open {
    /// How this cell may have moved here since `before`.
    fn way(&self, now: &Grey, before: &Grey, ways: &[isize]) -> Option<isize> {
        let mut best: Option<(f32, isize)> = None;
        for &way in ways {
            let limit = best.map_or(ALIKE, |best| best.0);
            if let Some(difference) = self.difference(now, before, way, limit) {
                best = Some((difference, way));
                if difference == 0.0 {
                    break;
                }
            }
        }
        best.map(|(_, way)| way)
    }

    /// How much this cell differs from where it was before it went down by `way`, unless that is
    /// more than `limit`.
    fn difference(&self, now: &Grey, before: &Grey, way: isize, limit: f32) -> Option<f32> {
        let old = self.cell.before(way, before.height)?;
        let (width, height) = (self.cell.x.1 - self.cell.x.0, self.cell.y.1 - self.cell.y.0);
        let scale = (self.contrast + 1.0) * (width * height) as f32;
        let most = (limit * scale) as u32;
        let mut sum = 0;
        for (y, old) in (self.cell.y.0..self.cell.y.1).zip(old.y.0..) {
            let pairs = now
                .row(self.cell.x, y)
                .iter()
                .zip(before.row(self.cell.x, old));
            sum += pairs.map(|(a, b)| u32::from(a.abs_diff(*b))).sum::<u32>();
            if sum > most {
                return None;
            }
        }
        Some(sum as f32 / scale)
    }

    fn fill(&mut self, frame: &mut Frame, safe: &Frame, way: isize, hidden: &[Area]) {
        let height = frame.height as usize;
        let mut left = Vec::new();
        for (i, part) in self.parts.drain(..) {
            let Some(before) = part.before(way, height) else {
                left.push((i, part));
                continue;
            };
            let mut shown = vec![before];
            for hidden in hidden.iter().filter(|hidden| hidden.and(&before).is_some()) {
                shown = shown.iter().flat_map(|area| area.minus(hidden)).collect();
            }
            let mut rest = vec![part];
            for area in shown {
                copy(frame, safe, &area, way);
                let area = area.before(-way, height).expect("it was inside this part");
                rest = rest.iter().flat_map(|rest| rest.minus(&area)).collect();
            }
            left.extend(rest.into_iter().map(|area| (i, area)));
        }
        self.parts = left;
    }
}

/// Copies an area of a safe picture to where it is after everything went down by `way`.
fn copy(frame: &mut Frame, safe: &Frame, area: &Area, way: isize) {
    let width = frame.width as usize;
    for y in area.y.0..area.y.1 {
        let from = (y * width + area.x.0) * 4..(y * width + area.x.1) * 4;
        let to = (y.strict_add_signed(way) * width + area.x.0) * 4;
        frame.pixels[to..to + from.len()].copy_from_slice(&safe.pixels[from]);
    }
}

/// The brightness of a picture, evened out a little from row to row. When a picture was scaled down,
/// what scrolls comes out a little different in every place.
struct Grey {
    width: usize,
    height: usize,
    values: Vec<u8>,
    /// How much there is to see in each row of each column of cells.
    detail: Vec<Vec<u8>>,
}

impl Grey {
    fn new(frame: &Frame) -> Self {
        let (width, height) = (frame.width as usize, frame.height as usize);
        let grey = |&[b, g, r, _]: &[u8; 4]| {
            ((29 * u32::from(b) + 150 * u32::from(g) + 77 * u32::from(r)) >> 8) as u8
        };
        let plain: Vec<u8> = frame.pixels.as_chunks().0.iter().map(grey).collect();
        let mut values = plain.clone();
        for (y, out) in values.chunks_exact_mut(width).enumerate() {
            let row = |y: usize| &plain[y * width..(y + 1) * width];
            let (above, here) = (row(y.saturating_sub(1)), row(y));
            let below = row((y + 1).min(height - 1));
            for (((out, &a), &b), &c) in out.iter_mut().zip(above).zip(here).zip(below) {
                *out = ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) / 4) as u8;
            }
        }
        let mut detail = vec![Vec::with_capacity(height); width.div_ceil(CELL.0)];
        for row in values.chunks_exact(width) {
            for (cell, detail) in row.chunks(CELL.0).zip(&mut detail) {
                let steps = cell.iter().zip(&cell[1..]);
                let steps: u32 = steps.map(|(a, b)| u32::from(a.abs_diff(*b))).sum();
                detail.push((4 * steps / cell.len() as u32).min(255) as u8);
            }
        }
        Self {
            width,
            height,
            values,
            detail,
        }
    }

    fn row(&self, x: (usize, usize), y: usize) -> &[u8] {
        &self.values[y * self.width + x.0..y * self.width + x.1]
    }

    /// How far the pixels of a cell are from their average.
    fn contrast(&self, area: &Area) -> f32 {
        let count = ((area.x.1 - area.x.0) * (area.y.1 - area.y.0)) as u32;
        let rows = || (area.y.0..area.y.1).map(|y| self.row(area.x, y));
        let sum: u32 = rows()
            .map(|r| r.iter().map(|&v| u32::from(v)).sum::<u32>())
            .sum();
        let mean = (sum / count) as u8;
        let off = rows().map(|r| r.iter().map(|&v| u32::from(v.abs_diff(mean))).sum::<u32>());
        off.sum::<u32>() as f32 / count as f32
    }
}

/// Less contrast than this in a cell says nothing.
const CONTRAST: f32 = 3.0;

/// Leaves out what was found between cells where nothing was. An empty cell looks like any other
/// one, so the space between lines of text would show without the lines.
fn without_specks(open: &[Open], mut found: Vec<Option<isize>>) -> Vec<Option<isize>> {
    /// As many empty cells as there can be between two lines, and at the end of one.
    const GAP: (usize, usize) = (4, 4);
    let places: HashMap<(usize, usize), usize> = open
        .iter()
        .enumerate()
        .map(|(i, open)| ((open.cell.x.0 / CELL.0, open.cell.y.0 / CELL.1), i))
        .collect();
    let is_missing = |found: &[Option<isize>], at: (Option<usize>, Option<usize>)| {
        let at = at.0.zip(at.1).and_then(|at| places.get(&at));
        at.is_some_and(|&i| found[i].is_none() && !open[i].parts.is_empty())
    };
    for _ in 0..2 {
        let before = found.clone();
        for (i, cell) in open
            .iter()
            .enumerate()
            .filter(|(i, _)| before[*i].is_some())
        {
            let (x, y) = (cell.cell.x.0 / CELL.0, cell.cell.y.0 / CELL.1);
            let gap = if cell.contrast > CONTRAST {
                (1, 1)
            } else {
                GAP
            };
            let above = (1..=gap.0).any(|by| is_missing(&before, (Some(x), y.checked_sub(by))));
            let below = (1..=gap.0).any(|by| is_missing(&before, (Some(x), Some(y + by))));
            let left = (1..=gap.1).any(|by| is_missing(&before, (x.checked_sub(by), Some(y))));
            let right = (1..=gap.1).any(|by| is_missing(&before, (Some(x + by), Some(y))));
            if above && below || left && right {
                found[i] = None;
            }
        }
    }
    found
}

/// How far down the open cells may have moved. Always tries not at all.
fn ways(now: &Grey, before: &Grey, open: &[Open]) -> Vec<isize> {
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
    let mut cells: Vec<&Open> = open.iter().filter(says).collect();
    for _ in 0..WAYS {
        cells.retain(|cell| cell.way(now, before, &ways).is_none());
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
            let alike = |cell: &&&Open| cell.difference(now, before, way, ALIKE).is_some();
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

/// Joins what is left in neighbouring cells.
fn merged(open: Vec<Open>) -> Vec<(usize, Area)> {
    let parts = open.into_iter().flat_map(|open| open.parts);
    let mut parts: Vec<(usize, Area)> = parts.collect();
    parts.sort_by_key(|(i, area)| (*i, area.y, area.x));
    let mut rows: Vec<(usize, Area)> = Vec::new();
    for (i, area) in parts {
        match rows.last_mut() {
            Some((j, last)) if *j == i && last.y == area.y && last.x.1 == area.x.0 => {
                last.x.1 = area.x.1;
            }
            _ => rows.push((i, area)),
        }
    }
    rows.sort_by_key(|(i, area)| (*i, area.x, area.y));
    let mut all: Vec<(usize, Area)> = Vec::new();
    for (i, area) in rows {
        match all.last_mut() {
            Some((j, last)) if *j == i && last.x == area.x && last.y.1 == area.y.0 => {
                last.y.1 = area.y.1;
            }
            _ => all.push((i, area)),
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CoverReason, Kind, paint_covers};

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
        let covers = filler.fill(&mut frame, Vec::new(), vec![cover(ALL)], None, windows);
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
                    assert!(is_pattern, "{x},{y} shows");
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
