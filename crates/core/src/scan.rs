use std::{
    collections::{HashMap, HashSet, hash_map::RandomState},
    hash::BuildHasher,
    iter, mem,
    ops::Range,
};

use crate::{
    Content, Cover, CoverReason, CoverSet, Detector, Drift, Found, Kind, Reading, Rect, Run, RunId,
    SeenWindow, Unreadable, WindowReading,
};

// Gaps between two pieces of text on one line, in line heights. A space is about 0.2 wide in most
// fonts and 0.5 in fixed-width ones.
/// Up to this, there is no space in between.
const TOUCHING: f64 = 0.15;
/// Up to this, there is one space in between. Wider gaps separate columns and table cells.
const SPACE: f64 = 0.75;
/// The widest gap inside something shown in groups, like a card number in four boxes.
const GROUPS: f64 = 2.0;

/// Stands in for a position that nobody could tell. Larger than any desktop.
const EVERYWHERE: Rect = Rect::new(-1e6, -1e6, 2e6, 2e6);

/// The most letters that a line may gain between two readings and still count as typed.
const MOST_TYPED: usize = 16;

/// The most lines whose beginning is located in case someone types there. When more than this many
/// are new, it wasn't typing.
const MOST_STARTS: usize = 4;

/// What editors put behind the cursor by themselves when something is opened in front of it.
const CLOSING: [char; 6] = ['"', '\'', '`', ')', ']', '}'];

/// Turns readings into covers.
///
/// Apps often split one line into many runs, as code editors do for colours. The scanner joins
/// runs that sit on the same line before it looks for secrets, then maps each find back to the
/// runs it came from.
///
/// It also notices typing, by comparing each window with the reading before. A secret that is
/// being typed is on screen long before it is complete, so then its beginning counts as well.
#[derive(Default)]
pub struct Scanner {
    /// Random for each scanner, so a cover's key says nothing about its secret.
    keys: RandomState,
    /// By window.
    typing: HashMap<u64, Typing>,
}

/// What is remembered of a window's text until the next reading. Only keyed hashes, so that no
/// text is kept.
#[derive(Default)]
struct Typing {
    /// Several can say the same.
    lines: HashMap<u64, Vec<Line>>,
    /// What a line with a secret says after its last letters are deleted, and the line itself.
    shortened: HashMap<u64, u64>,
    /// The places where someone is typing what may become a secret.
    unfinished: HashSet<u64>,
}

struct Line {
    /// Stands for its element and everything else in there.
    place: Option<u64>,
    /// Where its first letter is. `None` when nobody asked or the app can't say.
    start: Option<Rect>,
    covers: Vec<Cover>,
}

/// A line of the current reading.
struct NewLine {
    piece: usize,
    range: Range<usize>,
    hash: u64,
    /// Whether the reading before didn't have it.
    is_new: bool,
    /// The hash it had in the reading before, when it was typed or shortened since.
    edited: Option<u64>,
}

impl Scanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// What must be covered according to `reading`. `locate` says where a part of a run sits, as
    /// [`TextReader::locate`](crate::TextReader::locate) does.
    pub fn scan(
        &mut self,
        reading: &Reading,
        detector: &Detector,
        locate: &mut dyn FnMut(RunId, Range<usize>) -> Option<Vec<Rect>>,
    ) -> CoverSet {
        let mut covers = Vec::new();
        let mut out_of_view = Vec::new();
        let mut edited = Vec::new();
        self.typing
            .retain(|id, _| reading.windows.iter().any(|window| window.id == *id));
        for (depth, window) in reading.windows.iter().enumerate() {
            match &window.content {
                Content::Unreadable(why) => {
                    self.cover_unreadable(window, *why, &reading.windows[..depth], &mut covers);
                }
                Content::Text(runs) => {
                    let rows = rows(runs);
                    WindowScan {
                        window,
                        runs,
                        detector,
                        keys: &self.keys,
                        typing: self.typing.entry(window.id).or_default(),
                        locate,
                        pieces: pieces(runs),
                        tallest: rows.iter().map(|(_, frame)| frame.h).fold(0.0, f64::max),
                        rows,
                        covered: vec![Vec::new(); runs.len()],
                        wholes: HashMap::new(),
                        covers: &mut covers,
                        out_of_view: &mut out_of_view,
                        edited: &mut edited,
                    }
                    .scan();
                }
            }
        }
        CoverSet {
            started: reading.started,
            asked: reading.started,
            finished: reading.finished,
            windows: seen_windows(reading),
            covers,
            out_of_view,
            edited,
            strayed: Vec::new(),
        }
    }

    /// Covers a whole window, except where a window in `front` hides it.
    fn cover_unreadable(
        &self,
        window: &WindowReading,
        why: Unreadable,
        front: &[WindowReading],
        covers: &mut Vec<Cover>,
    ) {
        covers.extend(visible_parts(window, front).into_iter().map(|rect| Cover {
            rect: grown(rect),
            reason: CoverReason::Window(why),
            window: window.id,
            app: window.app.clone(),
            key: self.keys.hash_one((window.id, "window")),
            element: None,
        }));
    }
}

impl CoverSet {
    /// Adds the places where the secrets of some windows went after `reading`.
    pub fn stray(&mut self, reading: &Reading, drifts: &[Drift]) {
        for (depth, window) in reading.windows.iter().enumerate() {
            let Some(drift) = drifts.iter().find(|drift| drift.window == window.id) else {
                continue;
            };
            // What was behind other windows only shows where these end.
            let visible = visible_parts(window, &reading.windows[..depth]);
            let all = [usable_or(window.frame, EVERYWHERE)];
            for (secrets, parts) in [(&self.covers, &all[..]), (&self.out_of_view, &visible)] {
                for cover in secrets.iter().filter(|cover| cover.window == window.id) {
                    let way = drift.applied(&cover.rect);
                    let parts = parts.iter().filter_map(|part| part.intersection(&way));
                    self.strayed.extend(parts.map(|rect| Cover {
                        rect,
                        ..cover.clone()
                    }));
                }
            }
        }
    }
}

/// The parts of a window that no window in `front` hides.
fn visible_parts(window: &WindowReading, front: &[WindowReading]) -> Vec<Rect> {
    let mut visible = vec![usable_or(window.frame, EVERYWHERE)];
    // A window without text of its own may be a transparent overlay that hides nothing, even when
    // the system says otherwise.
    let hides = |w: &&WindowReading| w.frame.is_usable() && has_text(w);
    for solid in front.iter().filter(hides).flat_map(|w| &w.solid) {
        visible = visible.iter().flat_map(|part| part.minus(solid)).collect();
    }
    visible
}

fn seen_windows(reading: &Reading) -> Vec<SeenWindow> {
    let windows = reading.windows.iter().enumerate();
    windows
        .map(|(depth, window)| SeenWindow {
            id: window.id,
            app: window.app.clone(),
            frame: window.frame,
            desktop: window
                .is_desktop
                .then(|| visible_parts(window, &reading.windows[..depth])),
            unreadable: match window.content {
                Content::Text(_) => None,
                Content::Unreadable(why) => Some(why),
            },
        })
        .collect()
}

/// A run with text, and how far it is from the one before it.
struct Piece {
    run: usize,
    /// Infinite when they don't share a line.
    gap: f64,
}

/// A part of one piece.
struct Part {
    piece: usize,
    range: Range<usize>,
    /// Where it sits, if it shows. `None` when nobody asked yet or the app can't say.
    rects: Option<Vec<Rect>>,
}

struct WindowScan<'a> {
    window: &'a WindowReading,
    runs: &'a [Run],
    detector: &'a Detector,
    keys: &'a RandomState,
    typing: &'a mut Typing,
    locate: &'a mut dyn FnMut(RunId, Range<usize>) -> Option<Vec<Rect>>,
    /// Every run with visible text, in reading order.
    pieces: Vec<Piece>,
    /// Every run that shows something and where, from top to bottom.
    rows: Vec<(usize, Rect)>,
    /// The height of the tallest of them.
    tallest: f64,
    /// The parts of each run that have covers already, and which of `covers` those are.
    covered: Vec<Vec<(Range<usize>, Range<usize>)>>,
    /// What stands for the element and the text of each run that has covers.
    wholes: HashMap<usize, Option<u64>>,
    covers: &'a mut Vec<Cover>,
    out_of_view: &'a mut Vec<Cover>,
    edited: &'a mut Vec<Cover>,
}

impl WindowScan<'_> {
    fn scan(mut self) {
        for (i, run) in self.runs.iter().enumerate() {
            if let Some(kind) = self.whole_secret(run) {
                self.cover_whole(i, kind);
            }
        }
        self.find_across_pieces();
        self.find_within_pieces();
        for cell in self.chunks(0..self.pieces.len(), SPACE) {
            self.cover_value_named_by(cell);
        }
        let lines = self.find_typed();
        self.tell_copies_apart();
        self.remember_lines(lines);
    }

    /// Finds the beginnings of secrets that are being typed.
    ///
    /// The same text can be ordinary when nobody types it, such as the `deploy@host` of a shell's
    /// prompt. Something was typed when a line is one of the reading before with a few letters
    /// more in one place. It stays a secret in the making until something else follows it, or
    /// until typing goes on in another line. What was typed into a field labelled "Your email" is
    /// one in any case. Returns all lines.
    fn find_typed(&mut self) -> Vec<NewLine> {
        let mut hashes = HashSet::new();
        let mut lines = Vec::new();
        let mut found = Vec::new();
        let mut typed_lines = 0;
        for piece in 0..self.pieces.len() {
            let label = self.runs[self.pieces[piece].run].label.as_deref();
            let field = label.and_then(personal_label);
            let field = field.filter(|&kind| self.detector.hides(kind));
            let text = self.text(piece);
            let mut from = 0;
            for line in text.split('\n') {
                let start = from;
                from += line.len() + 1;
                if line.trim().is_empty() {
                    continue;
                }
                let hash = self.line_hash(line);
                let is_new = hashes.insert(hash) && !self.typing.lines.contains_key(&hash);
                let mut edited = self.typing.shortened.get(&hash).copied();
                edited = edited.filter(|_| is_new);
                let range = start..start + line.len();
                if !is_new && self.typing.unfinished.is_empty() {
                    lines.push(NewLine {
                        piece,
                        range,
                        hash,
                        is_new,
                        edited,
                    });
                    continue;
                }
                for (i, cursor) in cursors(line).enumerate() {
                    let before = is_new.then(|| self.before_typing(line, cursor)).flatten();
                    let before = before.map(|(end, hash)| {
                        edited.get_or_insert(hash);
                        end
                    });
                    // The first one is the end of the line.
                    typed_lines += usize::from(i == 0 && before.is_some());
                    let unfinished = match field {
                        Some(kind) if i == 0 => Some(Found {
                            range: 0..cursor,
                            kind,
                        }),
                        _ => self.detector.find_unfinished(&line[..cursor]),
                    };
                    let Some(Found { range, kind }) = unfinished else {
                        continue;
                    };
                    let is_typed = before.is_some_and(|before| before > range.start);
                    // The same however much of the secret is there.
                    let first = line[range.start..].chars().next();
                    let place = (&line[..range.start], first, &line[cursor..]);
                    let place = self.keys.hash_one(place);
                    if is_typed || self.typing.unfinished.contains(&place) {
                        let range = start + range.start..start + range.end;
                        let stays = is_typed || field.is_some();
                        found.push((stays, place, piece, Found { range, kind }));
                    }
                }
                lines.push(NewLine {
                    piece,
                    range,
                    hash,
                    is_new,
                    edited,
                });
            }
        }
        self.typing.unfinished.clear();
        for (stays, place, piece, Found { range, kind }) in found {
            if stays || typed_lines == 0 {
                self.typing.unfinished.insert(place);
                self.cover_text(piece, range, kind);
            }
        }
        lines
    }

    /// An element that holds a secret twice doesn't say which of the two a cover is for. One of them
    /// can be out of view.
    fn tell_copies_apart(&mut self) {
        let mut copies: HashMap<(u64, Option<u64>), usize> = HashMap::new();
        for cover in self.covers.iter().chain(self.out_of_view.iter()) {
            *copies.entry((cover.key, cover.element)).or_default() += 1;
        }
        for cover in self.covers.iter_mut().chain(self.out_of_view.iter_mut()) {
            if copies[&(cover.key, cover.element)] > 1 {
                cover.element = None;
            }
        }
    }

    /// Notes the lines for the next reading, and which covers belong to a line that was edited in its
    /// place since the last one.
    fn remember_lines(&mut self, lines: Vec<NewLine>) {
        let before = mem::take(&mut self.typing.lines);
        self.typing.shortened.clear();
        let new = lines.iter().filter(|line| line.is_new).count();
        // Those that were asked for before can be typed on after a break.
        let mut more = MOST_STARTS.saturating_sub(new);
        for line in lines {
            let NewLine {
                piece, range, hash, ..
            } = line;
            let run = self.pieces[piece].run;
            let same = |hash: u64| before.get(&hash).into_iter().flatten();
            let is_wanted = if line.is_new {
                new <= MOST_STARTS
            } else {
                more > 0 && same(hash).any(|line| line.start.is_some())
            };
            let start = is_wanted.then(|| self.start_of(piece, range.clone()));
            let start = start.flatten();
            more -= usize::from(is_wanted && !line.is_new);

            let covered = self.covered[run].iter();
            let covered =
                covered.filter(|(part, _)| part.start < range.end && range.start < part.end);
            let covers = covered.flat_map(|(_, covers)| &self.covers[covers.clone()]);
            let covers: Vec<Cover> = covers.cloned().collect();
            let Run { element, text, .. } = &self.runs[run];
            let rest = (&text[..range.start], &text[range.end..]);
            // Only a few lines have a start, and the rest of a run can be long.
            let place = element.filter(|_| start.is_some());
            let place = place.map(|element| self.keys.hash_one((element, rest)));
            // The corner of a text field stays where it is while the lines in it scroll, and letters
            // can go on to the next row while the line is typed.
            let is_here = |old: &&Line| {
                let Some((before, now)) = old.start.zip(start) else {
                    return false;
                };
                let is_beside = |c: &Cover| {
                    c.rect.y <= now.y && c.rect.bottom() >= now.bottom() && c.rect.h < 2.0 * now.h
                };
                place.is_some()
                    && old.place == place
                    && (before.x - now.x).abs() <= 1.0
                    && (before.y - now.y).abs() <= 1.0
                    && old.covers.iter().chain(&covers).all(is_beside)
            };
            if let Some(old) = line.edited.and_then(|hash| same(hash).find(is_here)) {
                self.edited
                    .extend(old.covers.iter().chain(&covers).cloned());
            }
            if !covers.is_empty() {
                let line = &self.runs[run].text[range];
                let ends = cursors(line).flat_map(|cursor| shorter(line, cursor));
                let shortened = ends.map(|line| (self.line_hash(&line), hash));
                let shortened: Vec<_> = shortened.collect();
                self.typing.shortened.extend(shortened);
            }
            let line = Line {
                place,
                start,
                covers,
            };
            self.typing.lines.entry(hash).or_default().push(line);
        }
    }

    /// Where the first letter of a line is. `None` when the app can't say for sure.
    fn start_of(&mut self, piece: usize, line: Range<usize>) -> Option<Rect> {
        let run = &self.runs[self.pieces[piece].run];
        run.element?;
        let text = run.text[line.clone()].trim_start();
        let at = line.end - text.len();
        let first = text.chars().next()?.len_utf8();
        let rects = self.place(piece, at..at + first)?;
        let is_known = !self.is_anywhere(&rects);
        rects.first().copied().filter(|_| is_known)
    }

    /// How much of the line in front of the cursor was there in the reading before, when the line
    /// was typed on at the cursor since then. Also gives the hash of that line.
    fn before_typing(&self, line: &str, cursor: usize) -> Option<(usize, u64)> {
        let mut before = shorter(line, cursor).map(|before| {
            let end = cursor - (line.len() - before.len());
            (end, self.line_hash(&before))
        });
        before.find(|(_, hash)| self.typing.lines.contains_key(hash))
    }

    fn line_hash(&self, line: &str) -> u64 {
        // Web pages show a space at the end of a line as another kind of space until something
        // follows it.
        if line.contains('\u{a0}') {
            self.keys.hash_one(line.replace('\u{a0}', " "))
        } else {
            self.keys.hash_one(line)
        }
    }

    /// Covers a part of one piece, without spaces around it.
    fn cover_text(&mut self, piece: usize, range: Range<usize>, kind: Kind) {
        let text = &self.text(piece)[range.clone()];
        let start = range.start + text.len() - text.trim_start().len();
        let secret = text.trim().to_owned();
        let part = Part {
            piece,
            range: start..start + secret.len(),
            rects: None,
        };
        self.cover_parts(kind, &secret, vec![part]);
    }

    /// Splits `pieces` where a gap is wider than `limit`.
    fn chunks(&self, pieces: Range<usize>, limit: f64) -> Vec<Range<usize>> {
        let mut start = pieces.start;
        let chunks = self.pieces[pieces].chunk_by(|_, next| next.gap <= limit);
        chunks
            .map(|chunk| {
                let range = start..start + chunk.len();
                start = range.end;
                range
            })
            .collect()
    }

    /// The kind of secret a run holds when all of it is secret, whatever its text looks like.
    fn whole_secret(&self, run: &Run) -> Option<Kind> {
        let masked = run.password || is_masked(&run.text);
        let label = run.label.as_deref().filter(|_| !run.text.trim().is_empty());
        let named = label.map(secrets_in_label).unwrap_or_default();
        let mut kinds = masked.then_some(Kind::Password).into_iter().chain(named);
        kinds.find(|&kind| self.detector.hides(kind))
    }

    /// The secrets in a text: those the detector knows, and codes that only their name gives away.
    fn find(&self, text: &str) -> Vec<Found> {
        let mut found = self.detector.find(text);
        let codes = codes_after_names(text).into_iter();
        found.extend(codes.filter(|code| self.detector.hides(code.kind)));
        found
    }

    /// Finds secrets in the joined text of the window.
    fn find_across_pieces(&mut self) {
        let whole = 0..self.pieces.len();
        let mut pending = vec![whole];
        while let Some(pieces) = pending.pop() {
            let (text, starts) = self.join(pieces.clone(), false);
            let mut cuts = Vec::new();
            for found in self.find(&text) {
                let mut parts = self.parts(&found, pieces.start, &starts);
                if parts.len() > 1 {
                    for part in &mut parts {
                        part.rects = self.place(part.piece, part.range.clone());
                    }
                }
                let apart = parts
                    .windows(2)
                    .filter(|pair| !self.belong_together(pair, found.kind));
                let apart: Vec<usize> = apart.map(|pair| pair[1].piece).collect();
                if apart.is_empty() {
                    self.cover_parts(found.kind, &text[found.range], parts);
                }
                cuts.extend(apart);
            }
            // Frames can be wider than their text, so two table cells can look like one word.
            // Now that the real positions are known, look again without crossing those gaps.
            for line in self.chunks(pieces, GROUPS) {
                let cuts = cuts
                    .iter()
                    .filter(|&&cut| line.start <= cut && cut <= line.end);
                let mut start = line.start;
                for &cut in cuts.clone() {
                    pending.push(start..cut);
                    start = cut;
                }
                if cuts.count() > 0 {
                    pending.push(start..line.end);
                }
            }
            pending.retain(|pieces| !pieces.is_empty());
        }
    }

    /// Finds secrets inside one piece that text from its neighbours hides, as a digit in front of a
    /// card number does.
    fn find_within_pieces(&mut self) {
        let whole = 0..self.pieces.len();
        let (text, starts) = self.join(whole.clone(), true);
        if text == self.join(whole, false).0 {
            return;
        }
        for found in self.find(&text) {
            let parts = self.parts(&found, 0, &starts);
            if parts.len() == 1 {
                self.cover_parts(found.kind, &text[found.range], parts);
            }
        }
    }

    /// Whether two neighbouring parts are close enough to be one secret.
    fn belong_together(&self, pair: &[Part], kind: Kind) -> bool {
        let (piece, next) = (pair[0].piece, pair[1].piece);
        // The whole window stands for a place that isn't known, so it says nothing about a gap.
        let [before, after] = [0, 1].map(|i| pair[i].rects.as_deref().unwrap_or_default());
        let is_known = !self.is_anywhere(before) && !self.is_anywhere(after);
        let located = before.last().zip(after.first());
        let located = located.filter(|_| is_known);
        let gap = located.map_or(self.pieces[next].gap, |(a, b)| gap(a, a.h, b, b.h));
        match kind {
            // These have a checksum, so a match is no coincidence.
            Kind::PaymentCard | Kind::Iban => gap <= GROUPS,
            _ if !self.has_space_before(next) => gap <= 2.0 * TOUCHING,
            // The rules for these know where a line may break.
            Kind::Key | Kind::Password => true,
            // A phrase can continue on the next line.
            Kind::Phrase => {
                let frame = |piece: usize| self.runs[self.pieces[piece].run].frame;
                let (a, b) = located.map_or((frame(piece), frame(next)), |(a, b)| (*a, *b));
                gap <= GROUPS || (b.y - a.bottom()).abs() < a.h
            }
            Kind::Email | Kind::Phone | Kind::Pesel | Kind::IpAddress => gap <= SPACE,
        }
    }

    /// The text of some pieces, and where each one starts in it. With `apart`, words and numbers
    /// that touch across pieces are kept from becoming one.
    fn join(&self, pieces: Range<usize>, apart: bool) -> (String, Vec<usize>) {
        let mut text = String::new();
        let mut starts = Vec::with_capacity(pieces.len());
        for piece in pieces.clone() {
            if piece > pieces.start {
                let before = self.text(piece - 1).trim_end().chars().next_back();
                let after = self.text(piece).trim_start().chars().next();
                let both =
                    |test: fn(char) -> bool| before.is_some_and(test) && after.is_some_and(test);
                text.push_str(if self.pieces[piece].gap > GROUPS {
                    "\n"
                } else if apart && both(char::is_numeric) {
                    "\nx\n"
                } else if self.has_whitespace_before(piece) {
                    ""
                } else if self.pieces[piece].gap > TOUCHING
                    || apart && both(|c| c.is_alphanumeric() || "@._%+-/=~".contains(c))
                {
                    " "
                } else {
                    ""
                });
            }
            starts.push(text.len());
            text.push_str(self.text(piece));
        }
        (text, starts)
    }

    fn has_space_before(&self, piece: usize) -> bool {
        self.pieces[piece].gap > TOUCHING || self.has_whitespace_before(piece)
    }

    fn has_whitespace_before(&self, piece: usize) -> bool {
        self.text(piece).starts_with(char::is_whitespace)
            || self.text(piece - 1).ends_with(char::is_whitespace)
    }

    fn text(&self, piece: usize) -> &str {
        &self.runs[self.pieces[piece].run].text
    }

    /// The parts of a find in joined text that starts with piece `first`.
    fn parts(&self, found: &Found, first: usize, starts: &[usize]) -> Vec<Part> {
        let skipped = starts
            .partition_point(|&start| start <= found.range.start)
            .saturating_sub(1);
        let mut parts = Vec::new();
        for (piece, &start) in (first..).zip(starts).skip(skipped) {
            if start >= found.range.end {
                break;
            }
            let text = self.text(piece);
            let range = found.range.start.max(start)..found.range.end.min(start + text.len());
            if range.start < range.end {
                let range = range.start - start..range.end - start;
                if !text[range.clone()].trim().is_empty() {
                    parts.push(Part {
                        piece,
                        range,
                        rects: None,
                    });
                }
            }
        }
        parts
    }

    /// Where a part of a run sits, if it shows. `None` when the app can't say.
    fn place(&mut self, piece: usize, range: Range<usize>) -> Option<Vec<Rect>> {
        let run = &self.runs[self.pieces[piece].run];
        let characters = run.text[range.clone()].trim().chars().count() as f64;
        let rects = (self.locate)(run.id, range)?;
        if rects.is_empty() {
            return Some(rects);
        }
        // Even the narrowest letters are wider than a tenth of their height. Some apps answer with
        // the place of the text cursor.
        let fits: f64 = rects.iter().map(|rect| rect.w / (0.1 * rect.h)).sum();
        let is_wide_enough = fits >= characters || rects.iter().any(|rect| self.is_all(rect));
        (rects.iter().all(Rect::is_usable) && is_wide_enough).then_some(rects)
    }

    fn is_covered(&self, run: usize, range: &Range<usize>) -> bool {
        let mut covered = self.covered[run].iter();
        covered.any(|(c, _)| c.start <= range.start && c.end >= range.end)
    }

    fn cover_parts(&mut self, kind: Kind, secret: &str, parts: Vec<Part>) {
        let is_single = parts.len() == 1;
        for part in parts {
            let run = self.pieces[part.piece].run;
            if self.is_covered(run, &part.range) {
                continue;
            }
            let rects = if is_single {
                self.place(part.piece, part.range.clone())
            } else {
                part.rects
            };
            self.cover(run, part.range, kind, secret, rects);
        }
    }

    fn cover_whole(&mut self, run: usize, kind: Kind) {
        let Run { id, text, .. } = &self.runs[run];
        let whole = 0..text.len();
        if self.is_covered(run, &whole) {
            return;
        }
        // The text can be somewhere else than its element. That matters for passwords too, because
        // Edge can show one without telling anyone.
        let rects = match (self.locate)(*id, whole.clone()) {
            Some(rects) if rects.is_empty() => Some(rects),
            Some(rects) if self.is_anywhere(&rects) => Some(vec![self.window.frame]),
            _ => None,
        };
        self.cover(run, whole, kind, text, rects);
    }

    /// Whether a text at `rects` can be anywhere in the window. Some readers give that as rows.
    fn is_anywhere(&self, rects: &[Rect]) -> bool {
        let all = rects.iter().copied().reduce(|a, b| a.hull(&b));
        all.is_some_and(|all| self.is_all(&all))
    }

    /// Whether this is the whole window. Rows of it don't add up to exactly its height.
    fn is_all(&self, rect: &Rect) -> bool {
        rect.inflated(0.5).holds(&self.window.frame)
    }

    /// Covers a part of a run at `rects`, or the whole run when these are unknown.
    fn cover(
        &mut self,
        run: usize,
        range: Range<usize>,
        kind: Kind,
        secret: &str,
        rects: Option<Vec<Rect>>,
    ) {
        let frame = self.runs[run].frame;
        // Text outside its own element has moved since it was read, or the app is wrong about one
        // of the two.
        let outside = |rect: &Rect| frame.is_usable() && rect.intersection(&frame).is_none();
        let is_known = rects.as_ref().is_some_and(|r| !r.iter().any(outside));
        let mut rects = rects.unwrap_or_default();
        let around = usable_or(frame, usable_or(self.window.frame, EVERYWHERE));
        if !is_known {
            rects.push(around);
        }
        let key = self.keys.hash_one((self.window.id, kind, secret));
        let Run { element, text, .. } = &self.runs[run];
        let whole = self.wholes.entry(run);
        let whole = *whole.or_insert_with(|| element.map(|e| self.keys.hash_one((e, text))));
        let cover = |rect| Cover {
            rect: grown(rect),
            reason: CoverReason::Secret(kind),
            window: self.window.id,
            app: self.window.app.clone(),
            key,
            element: whole,
        };
        if rects.is_empty() {
            self.out_of_view.push(cover(around));
        }
        let first = self.covers.len();
        self.covers.extend(rects.into_iter().map(cover));
        self.covered[run].push((range, first..self.covers.len()));
    }

    /// Covers the value next to a name such as "Password", when `cell` is or holds one.
    fn cover_value_named_by(&mut self, cell: Range<usize>) {
        let hidden = |scan: &Self, text: &str| {
            secret_named_by(text).filter(|&kind| scan.detector.hides(kind))
        };
        let (text, _) = self.join(cell.clone(), false);
        if let Some(kind) = hidden(self, &text) {
            let frames = cell.map(|piece| self.runs[self.pieces[piece].run].frame);
            if let Some(frame) = frames.reduce(|a, b| a.hull(&b)) {
                self.cover_neighbours(&frame, kind);
            }
            return;
        }
        if cell.len() < 2 {
            return;
        }
        for piece in cell.clone() {
            let Some(kind) = hidden(self, self.text(piece)) else {
                continue;
            };
            let rest = piece + 1..cell.end;
            // "PIN: 4821", where the value has runs of its own.
            if self.text(piece).trim_end().ends_with([':', '=']) && !rest.is_empty() {
                let end = (rest.start + 1..rest.end).find(|&next| self.has_space_before(next));
                let value = rest.start..end.unwrap_or(rest.end);
                if can_be_value(&self.join(value.clone(), false).0) {
                    value.for_each(|piece| self.cover_whole(self.pieces[piece].run, kind));
                }
                continue;
            }
            if piece > cell.start && self.text_gap(piece) <= SPACE {
                continue;
            }
            let gap = if rest.is_empty() {
                f64::INFINITY
            } else {
                self.text_gap(rest.start)
            };
            if gap > SPACE {
                self.cover_neighbours(&self.runs[self.pieces[piece].run].frame, kind);
            } else if gap > TOUCHING
                && !self
                    .join(rest.clone(), false)
                    .0
                    .trim()
                    .contains(char::is_whitespace)
            {
                // "Password hunter2", but not "Password must be changed".
                rest.for_each(|piece| self.cover_whole(self.pieces[piece].run, kind));
            }
        }
    }

    /// Covers the value to the right of a name, and what is under it when the name stands alone
    /// or heads a column.
    fn cover_neighbours(&mut self, name: &Rect, kind: Kind) {
        if !name.is_usable() {
            return;
        }
        let slack = 0.3 * name.h;
        let right = self
            .beside(name)
            .filter(|(_, r)| r.x >= name.right() - slack);
        let right = right
            .min_by(|a, b| a.1.x.total_cmp(&b.1.x))
            // Far away, text in another part of the window can be at almost the same height.
            .filter(|(_, r)| r.x - name.right() <= 10.0 * name.h || level(r, name));
        if let Some((run, _)) = right {
            self.cover_value(run, kind);
        }

        let left = self.left_of(name);
        let mut alone = right.is_none();
        let mut bottom = name.bottom();
        let below = self.rows.partition_point(|(_, r)| r.y < bottom - slack);
        for row in below..self.rows.len() {
            let (run, frame) = self.rows[row];
            let gap = (frame.y - bottom) / name.h;
            // Some cells in a column can be empty.
            if gap > 6.0 {
                break;
            }
            // A value under its name can be indented.
            let indent = if alone { 2.0 * name.h } else { 0.0 };
            if frame.x >= name.right() + indent || frame.right() <= name.x {
                continue;
            }
            // The rows of a table line up on the left too.
            let is_row = left.is_some_and(|head| {
                self.left_of(&frame)
                    .filter(|cell| cell.y > head.y)
                    .is_some_and(|cell| {
                        let near = |a: f64, b: f64| (a - b).abs() < name.h;
                        near(head.x, cell.x)
                            || near(head.right(), cell.right())
                            || near(head.x + head.right(), cell.x + cell.right())
                    })
            });
            if is_row || (alone && gap <= 1.5) {
                self.cover_value(run, kind);
            }
            if is_row {
                bottom = frame.bottom();
            }
            alone = false;
        }
    }

    /// The runs in the same row as `rect`.
    fn beside(&self, rect: &Rect) -> impl Iterator<Item = (usize, Rect)> {
        let rect = *rect;
        let from = self
            .rows
            .partition_point(|(_, r)| r.y + self.tallest < rect.y);
        let rows = self.rows[from..].iter().copied();
        rows.take_while(move |(_, r)| r.y < rect.bottom())
            .filter(move |(_, r)| {
                let shared = r.bottom().min(rect.bottom()) - r.y.max(rect.y);
                shared >= r.h.min(rect.h) / 2.0
            })
    }

    /// The nearest text to the left in the same row. Numbers don't count: they are line numbers
    /// or row numbers.
    fn left_of(&self, rect: &Rect) -> Option<Rect> {
        self.beside(rect)
            .filter(|(_, r)| r.right() <= rect.x + 0.3 * rect.h && level(r, rect))
            .max_by(|a, b| a.1.right().total_cmp(&b.1.right()))
            .filter(|(i, _)| {
                let text = self.runs[*i].text.trim();
                text.contains(|c: char| !c.is_ascii_digit())
            })
            .map(|(_, r)| r)
    }

    /// Covers a run and everything written together with it, if that can be a value.
    fn cover_value(&mut self, run: usize, kind: Kind) {
        // A run without a piece is an empty password field, which is covered already.
        let Ok(piece) = self.pieces.binary_search_by_key(&run, |piece| piece.run) else {
            return;
        };
        let mut value = piece..piece + 1;
        while value.start > 0 && self.text_gap(value.start) <= SPACE {
            value.start -= 1;
        }
        while value.end < self.pieces.len() && self.text_gap(value.end) <= SPACE {
            value.end += 1;
        }
        if can_be_value(&self.join(value.clone(), false).0) {
            value.for_each(|piece| self.cover_whole(self.pieces[piece].run, kind));
        }
    }

    /// How far the text of a piece is from the text of the one before it. Asks the app, because
    /// frames can be wider than their text.
    fn text_gap(&mut self, piece: usize) -> f64 {
        let frame_gap = self.pieces[piece].gap;
        if frame_gap > SPACE {
            return frame_gap;
        }
        let before = self.place(piece - 1, 0..self.text(piece - 1).len());
        let after = self.place(piece, 0..self.text(piece).len());
        let [before, after] = [&before, &after].map(|r| r.as_deref().unwrap_or_default());
        if let (Some(a), Some(b)) = (before.last(), after.first()) {
            return gap(a, a.h, b, b.h);
        }
        // Two words don't touch, so these are cells whose frames do.
        let two_words = self.text(piece - 1).ends_with(char::is_alphanumeric)
            && self.text(piece).starts_with(char::is_alphanumeric);
        if two_words && frame_gap <= TOUCHING {
            f64::INFINITY
        } else {
            frame_gap
        }
    }
}

fn rows(runs: &[Run]) -> Vec<(usize, Rect)> {
    let shown = |run: &Run| run.frame.is_usable() && (run.password || !run.text.trim().is_empty());
    let runs = runs.iter().enumerate().filter(|(_, run)| shown(run));
    let mut rows: Vec<(usize, Rect)> = runs.map(|(i, run)| (i, run.frame)).collect();
    rows.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));
    rows
}

fn pieces(runs: &[Run]) -> Vec<Piece> {
    let mut pieces: Vec<Piece> = Vec::new();
    for (run, next) in runs.iter().enumerate() {
        if next.text.trim().is_empty() {
            continue;
        }
        let gap = pieces.last().map_or(f64::INFINITY, |last| {
            let last = &runs[last.run];
            let gap = gap(
                &last.frame,
                line_height(last),
                &next.frame,
                line_height(next),
            );
            // The frame of a cell or a button says little about where its text is.
            if gap <= SPACE && (is_loose(last) || is_loose(next)) {
                1.0
            } else {
                gap
            }
        });
        pieces.push(Piece { run, gap });
    }
    pieces
}

/// The gap between the end of `a` and the start of `b` in line heights, given the height of one
/// line in each. Infinite when they don't share a line.
fn gap(a: &Rect, a_line: f64, b: &Rect, b_line: f64) -> f64 {
    if !a.is_usable() || !b.is_usable() {
        return f64::INFINITY;
    }
    // `a` ends on its last line, and `b` starts on its first.
    let shared = a.bottom().min(b.y + b_line) - b.y.max(a.bottom() - a_line);
    if shared < a_line.min(b_line) / 2.0 {
        return f64::INFINITY;
    }
    // Either can be on the left, because some languages are written from right to left.
    (b.x - a.right()).max(a.x - b.right()).max(0.0) / a_line.max(b_line)
}

/// Whether two frames line up at the top, the middle or the bottom, as cells in one row do.
fn level(a: &Rect, b: &Rect) -> bool {
    let near = |a_y: f64, b_y: f64| (a_y - b_y).abs() <= 0.2 * a.h.min(b.h);
    near(a.y, b.y) || near(a.bottom(), b.bottom()) || near(a.y + a.h / 2.0, b.y + b.h / 2.0)
}

/// The height of one line of a run that may take several. A character takes up about 0.5 by 1.3
/// times the font size, line spacing included.
fn line_height(run: &Run) -> f64 {
    let area = run.frame.w * run.frame.h / run.text.chars().count().max(1) as f64;
    (area * 1.3 / 0.5).sqrt().min(run.frame.h)
}

/// Whether a run's frame is wider than its text can be.
fn is_loose(run: &Run) -> bool {
    run.frame.w > (0.65 * run.text.chars().count() as f64 + 0.4) * line_height(run)
}

fn usable_or(rect: Rect, fallback: Rect) -> Rect {
    if rect.is_usable() { rect } else { fallback }
}

/// A little larger, for rounding and for letters that reach out of their box.
fn grown(rect: Rect) -> Rect {
    rect.inflated((0.1 * rect.h).clamp(2.0, 6.0))
}

fn has_text(window: &WindowReading) -> bool {
    let Content::Text(runs) = &window.content else {
        return false;
    };
    let mut runs = runs.iter().filter(|run| run.frame.is_usable());
    runs.any(|run| run.text.contains(char::is_alphanumeric))
}

/// Whether the text is only the dots or stars that stand in for a password.
fn is_masked(text: &str) -> bool {
    let text = text.trim();
    text.chars().count() >= 4 && text.chars().all(|c| "•●⬤∙*".contains(c))
}

/// Whether text next to a name can be its value. A sentence can't, and neither can a dash in an
/// empty cell or a line between columns.
fn can_be_value(text: &str) -> bool {
    let is_sign = text.trim().chars().count() == 1 && !text.contains(char::is_alphanumeric);
    let words = || text.split_whitespace();
    let is_sentence =
        words().count() >= 6 && words().any(|word| word.ends_with(['.', ',', '?', '!', ';', ':']));
    !is_sign && !is_sentence
}

/// The longest text that can be a name, in bytes.
const MAX_NAME: usize = 40;

/// The kinds of secret that the label of a field names. Labels can be sentences, such as "Enter
/// your password again".
fn secrets_in_label(label: &str) -> Vec<Kind> {
    let words = words(label);
    (0..words.len())
        .filter_map(|i| secret_word(&words, i))
        .collect()
}

/// Where in a line someone may be typing a secret. First its end, then the end of each word that
/// can be part of one.
fn cursors(line: &str) -> impl Iterator<Item = usize> {
    const TELLING: [char; 4] = ['@', '_', '-', '+'];
    let end = line.len();
    let mut at = 0;
    let words = line
        .split_inclusive(|c: char| c.is_whitespace() || CLOSING.contains(&c) || ",;".contains(c));
    let ends = words.filter_map(move |part| {
        let start = at;
        at += part.len();
        let word = part.trim_end_matches(|c: char| {
            c.is_whitespace() || CLOSING.contains(&c) || ".,;:!?".contains(c)
        });
        let telling = word.contains(|c: char| c.is_ascii_digit() || TELLING.contains(&c));
        telling.then_some(start + word.len())
    });
    iter::once(end).chain(ends.filter(move |&at| at != end))
}

/// The line without the last letters in front of the cursor: one less, then two less and so on. Some
/// of it always stays.
fn shorter(line: &str, cursor: usize) -> impl Iterator<Item = String> {
    let (typed, rest) = line.split_at(cursor);
    let ends = typed.char_indices().rev().map(|(end, _)| end);
    let ends = ends.take(MOST_TYPED).filter(|end| *end > 0);
    ends.map(move |end| [&typed[..end], rest].concat())
}

/// The kind of personal text that a field is for, such as "Your email address". Fields that have
/// more to do with something else, such as "Email subject", have other words in their label.
fn personal_label(label: &str) -> Option<Kind> {
    const WORDS: &str = "email emails e mail address phone telephone tel mobile cell number no iban \
        pesel card credit debit payment bank account login username user name your my the a an or \
        and enter type please new work home business personal contact billing recovery primary \
        confirm confirmation repeat again optional required adres twój podaj numer telefon \
        telefonu komórka karty konta lub i";
    let words = words(label);
    let has = |list: &str| words.iter().any(|word| is_one_of(list, word));
    let kind = if has("email emails mail") {
        Kind::Email
    } else if has("phone telephone tel mobile telefon telefonu komórka") {
        Kind::Phone
    } else if has("iban") {
        Kind::Iban
    } else if has("pesel") {
        Kind::Pesel
    } else if has("card karty") && has("number no numer") {
        Kind::PaymentCard
    } else {
        return None;
    };
    words
        .iter()
        .all(|word| is_one_of(WORDS, word))
        .then_some(kind)
}

/// The kind of secret whose name is all of this text, such as "Database password:". Stricter than
/// for labels, because this can be any text on screen.
fn secret_named_by(text: &str) -> Option<Kind> {
    // Buttons and links that are about a secret but don't sit next to one.
    const ACTIONS: &str = "add change copy create delete edit forgot generate get hide manage \
        regenerate remove reset reveal revoke rotate save set show update use view";
    let text = text.trim().trim_end_matches([':', '=', '*', ' ']);
    if text.len() > MAX_NAME || !text.ends_with(char::is_alphanumeric) {
        return None;
    }
    let words = words(text);
    if words.len() > 4 || is_one_of(ACTIONS, words.first()?) {
        return None;
    }
    // "Pin" is also a common button.
    if words.iter().any(|word| word == "pin") && !text.contains("PIN") {
        return None;
    }
    secret_at_end(&words)
}

/// Numbers and dots written after the name of a secret, such as "PIN: 4821" and "Password: ••••••".
/// Without the name they could be anything, so the detector leaves them out.
fn codes_after_names(text: &str) -> Vec<Found> {
    let separates = |c: char| c.is_whitespace() || ":=\"'".contains(c);
    let mut found = Vec::new();
    let mut start = 0;
    for part in text.split_inclusive(separates) {
        let word = part.trim_end_matches(|c| separates(c) || ".,;)".contains(c));
        let is_number = word.len() >= 3 && word.bytes().all(|b| b.is_ascii_digit());
        if is_number
            || ["••••", "●●●●", "****"]
                .iter()
                .any(|dots| word.contains(dots))
        {
            // The line before can be about something else.
            let line = text[..start].rsplit('\n').next().unwrap_or_default();
            let name = line.trim_end_matches(separates);
            let name = &name[name.floor_char_boundary(name.len().saturating_sub(MAX_NAME))..];
            if let Some(kind) = secret_at_end(&words(name)) {
                let range = start..start + word.len();
                found.push(Found { range, kind });
            }
        }
        start += part.len();
    }
    found
}

/// The kind of secret that the last words name, as in "Your PIN code is".
fn secret_at_end(words: &[String]) -> Option<Kind> {
    let (last, before) = words.split_last()?;
    let skip = || is_one_of("code is", last).then(|| secret_at_end(before));
    secret_word(words, before.len()).or_else(|| skip().flatten())
}

/// The kind of secret that the word at `i` names, together with the word before it.
fn secret_word(words: &[String], i: usize) -> Option<Kind> {
    const PASSWORDS: &str = "password passwd pwd passcode passphrase pin hasło haslo";
    const KEYS: &str = "access account activation admin api app auth decryption deploy encryption \
        license master private product recovery secret security service shared signing ssh stream \
        webhook";
    const LOGINS: &str = "admin database db email mail root smtp";

    let before = i.checked_sub(1).map_or("", |before| words[before].as_str());
    // Digits as in "password2" and "CVV2".
    match words[i].trim_end_matches(|c: char| c.is_ascii_digit()) {
        word if is_one_of(PASSWORDS, word) => Some(Kind::Password),
        "pass" if is_one_of(LOGINS, before) => Some(Kind::Password),
        "code" if is_one_of("recovery backup", before) => Some(Kind::Password),
        "token" | "secret" | "apikey" => Some(Kind::Key),
        "key" if is_one_of(KEYS, before) => Some(Kind::Key),
        "api" if before == "klucz" => Some(Kind::Key),
        "phrase" if is_one_of("recovery seed", before) => Some(Kind::Key),
        "cvv" | "cvc" => Some(Kind::PaymentCard),
        "code" if before == "security" => Some(Kind::PaymentCard),
        _ => None,
    }
}

fn is_one_of(list: &str, word: &str) -> bool {
    list.split(' ').any(|item| item == word)
}

/// The words of a text in lower case. "DB_PASSWORD" and "dbPassword" are both two words.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut after_lower = false;
    for c in text.chars() {
        if !c.is_alphanumeric() || (after_lower && c.is_uppercase()) {
            words.push(std::mem::take(&mut word));
        }
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        }
        after_lower = c.is_lowercase();
    }
    words.push(word);
    words.retain(|word| !word.is_empty());
    words
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// Text on this screen is 8 wide and 16 high per character.
    #[derive(Default)]
    struct Screen {
        runs: Vec<Run>,
        /// Where each run's text starts. Frames can be larger.
        at: Vec<(f64, f64)>,
        /// What the app answers instead of the right positions.
        answer: Option<Option<Vec<Rect>>>,
    }

    impl Screen {
        /// Text whose frame fits it exactly.
        fn text(self, x: f64, y: f64, text: &str) -> Self {
            self.cell(text_rect(x, y, text), 0.0, text)
        }

        /// Text inside a larger frame.
        fn cell(mut self, frame: Rect, padding: f64, text: &str) -> Self {
            self.at.push((frame.x + padding, frame.y + padding));
            self.runs.push(Run {
                id: RunId(self.runs.len() as u32),
                text: text.to_owned(),
                frame,
                password: false,
                label: None,
                element: None,
            });
            self
        }

        fn label(mut self, label: &str) -> Self {
            self.runs.last_mut().unwrap().label = Some(label.to_owned());
            self
        }

        fn element(mut self, element: u64) -> Self {
            self.runs.last_mut().unwrap().element = Some(element);
            self
        }

        fn password(mut self) -> Self {
            self.runs.last_mut().unwrap().password = true;
            self
        }

        fn answers(mut self, answer: Option<Vec<Rect>>) -> Self {
            self.answer = Some(answer);
            self
        }

        fn covers(&self) -> Vec<Cover> {
            self.covers_hiding(&Kind::ALL)
        }

        fn covers_hiding(&self, kinds: &[Kind]) -> Vec<Cover> {
            self.scan(&mut Scanner::new(), 1, WINDOW, kinds)
        }

        fn scan(&self, scanner: &mut Scanner, id: u64, frame: Rect, hide: &[Kind]) -> Vec<Cover> {
            self.set(scanner, id, frame, hide).covers
        }

        fn set(&self, scanner: &mut Scanner, id: u64, frame: Rect, hide: &[Kind]) -> CoverSet {
            let detector = Detector::new(&hide.iter().copied().collect(), &["Ada Moss".to_owned()]);
            let window = window(id, frame, Content::Text(self.runs.clone()));
            let mut locate = |RunId(id): RunId, range: Range<usize>| {
                self.answer.clone().unwrap_or_else(|| {
                    let (x, y) = self.at[id as usize];
                    let text = &self.runs[id as usize].text;
                    let x = x + 8.0 * text[..range.start].chars().count() as f64;
                    Some(vec![text_rect(x, y, &text[range])])
                })
            };
            scanner.scan(&reading(vec![window]), &detector, &mut locate)
        }
    }

    const WINDOW: Rect = Rect::new(0.0, 0.0, 1000.0, 800.0);

    fn text_rect(x: f64, y: f64, text: &str) -> Rect {
        Rect::new(x, y, 8.0 * text.chars().count() as f64, 16.0)
    }

    fn window(id: u64, frame: Rect, content: Content) -> WindowReading {
        WindowReading {
            id,
            app: "App".to_owned(),
            frame,
            solid: vec![frame],
            is_desktop: false,
            content,
        }
    }

    fn reading(windows: Vec<WindowReading>) -> Reading {
        let now = Instant::now();
        Reading {
            started: now,
            finished: now,
            windows,
        }
    }

    fn unreadable(id: u64, frame: Rect) -> WindowReading {
        window(id, frame, Content::Unreadable(Unreadable::NoText))
    }

    fn covers_of(windows: Vec<WindowReading>) -> Vec<Cover> {
        let detector = Detector::new(&Kind::ALL.into(), &[]);
        Scanner::new()
            .scan(&reading(windows), &detector, &mut |_, _| None)
            .covers
    }

    /// Whether one cover hides all of `rect` and a little around it.
    fn hides(covers: &[Cover], rect: Rect) -> bool {
        covers
            .iter()
            .any(|c| c.rect.intersection(&rect.inflated(1.0)) == Some(rect.inflated(1.0)))
    }

    fn touches(covers: &[Cover], rect: Rect) -> bool {
        covers.iter().any(|c| c.rect.intersection(&rect).is_some())
    }

    fn kinds(covers: &[Cover]) -> Vec<CoverReason> {
        covers.iter().map(|c| c.reason).collect()
    }

    #[test]
    fn finds_a_secret_split_into_runs() {
        let covers = Screen::default()
            .text(0.0, 0.0, "to = ")
            .text(40.0, 0.0, "ada")
            .text(64.0, 0.0, "@")
            .text(72.0, 0.0, "example.com")
            .text(160.0, 0.0, ";")
            .covers();
        assert_eq!(kinds(&covers), [CoverReason::Secret(Kind::Email); 3]);
        assert!(covers.iter().all(|c| c.key == covers[0].key));
        assert!(hides(&covers, text_rect(40.0, 0.0, "ada")));
        assert!(hides(&covers, text_rect(64.0, 0.0, "@")));
        assert!(hides(&covers, text_rect(72.0, 0.0, "example.com")));
        assert!(!touches(&covers, text_rect(0.0, 0.0, "to =")));
    }

    #[test]
    fn finds_a_secret_split_after_a_wrapped_paragraph() {
        // The paragraph's last line ends with "ada", where the next run starts.
        let paragraph = "Write about anything you like and then send it all to ada";
        let covers = Screen::default()
            .cell(Rect::new(0.0, 0.0, 240.0, 32.0), 0.0, paragraph)
            .text(216.0, 16.0, "@example.com")
            .answers(None)
            .covers();
        assert!(hides(&covers, text_rect(216.0, 16.0, "@example.com")));
        assert!(hides(&covers, Rect::new(0.0, 0.0, 240.0, 32.0)));
    }

    #[test]
    fn does_not_join_columns() {
        // As one line, this is a phone number.
        let row = |gap: f64| {
            Screen::default()
                .text(0.0, 0.0, "555")
                .text(24.0 + gap, 0.0, "123")
                .text(48.0 + 2.0 * gap, 0.0, "4567")
                .covers()
        };
        assert_eq!(kinds(&row(8.0)), [CoverReason::Secret(Kind::Phone); 3]);
        assert_eq!(row(16.0), []);
        assert_eq!(row(100.0), []);
    }

    #[test]
    fn does_not_join_columns_of_paragraphs() {
        let left =
            "The first column of this page says a few things and then it ends with the number 555";
        let right =
            "123 4567 is how the second column of this page begins and it goes on for a while";
        let covers = Screen::default()
            .cell(Rect::new(0.0, 0.0, 200.0, 64.0), 0.0, left)
            .cell(Rect::new(212.0, 0.0, 200.0, 64.0), 0.0, right)
            .answers(None)
            .covers();
        assert_eq!(covers, []);
    }

    #[test]
    fn does_not_join_cells_with_wide_frames() {
        let row = || {
            Screen::default()
                .cell(Rect::new(0.0, 0.0, 64.0, 20.0), 2.0, "555")
                .cell(Rect::new(68.0, 0.0, 64.0, 20.0), 2.0, "123")
                .cell(Rect::new(136.0, 0.0, 64.0, 20.0), 2.0, "4567")
        };
        assert_eq!(row().covers(), []);
        assert_eq!(row().answers(None).covers(), []);

        // Only the position of the text shows that these are two cells.
        let covers = Screen::default()
            .cell(Rect::new(0.0, 0.0, 40.0, 32.0), 8.0, "ada")
            .cell(Rect::new(40.0, 0.0, 128.0, 32.0), 8.0, "bo@example.com")
            .covers();
        assert_eq!(covers.len(), 1);
        assert!(hides(&covers, text_rect(48.0, 8.0, "bo@example.com")));
    }

    #[test]
    fn joins_a_card_number_in_four_boxes() {
        let covers = Screen::default()
            .text(0.0, 0.0, "4111")
            .text(56.0, 0.0, "1111")
            .text(112.0, 0.0, "1111")
            .text(168.0, 0.0, "1111")
            .covers();
        assert_eq!(kinds(&covers), [CoverReason::Secret(Kind::PaymentCard); 4]);
    }

    #[test]
    fn neighbours_do_not_hide_a_secret_inside_one_run() {
        let secret = "ada@example.com";
        let covers = Screen::default()
            .text(0.0, 0.0, "x@")
            .text(16.0, 0.0, secret)
            .text(136.0, 0.0, "@")
            .covers();
        assert!(hides(&covers, text_rect(16.0, 0.0, secret)));

        let card = "4111 1111 1111 1111";
        let covers = Screen::default()
            .text(0.0, 0.0, "77")
            .text(16.0, 0.0, card)
            .text(168.0, 0.0, "9")
            .covers();
        assert!(hides(&covers, text_rect(16.0, 0.0, card)));
    }

    #[test]
    fn keeps_what_the_text_before_a_run_says_about_it() {
        // Only the word in front shows that this is a version and not an address.
        let covers = Screen::default()
            .text(0.0, 0.0, "version")
            .text(64.0, 0.0, "=")
            .text(72.0, 0.0, "203.0.113.7")
            .covers();
        assert_eq!(covers, []);
    }

    #[test]
    fn finds_a_private_key_with_a_run_per_line() {
        let row = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2";
        let screen = Screen::default()
            .text(0.0, 0.0, &["-----BEGIN PRIV", "ATE KEY-----"].concat())
            .text(0.0, 20.0, row)
            .text(0.0, 40.0, row)
            .text(0.0, 60.0, &["-----END PRIV", "ATE KEY-----"].concat())
            .text(0.0, 80.0, "Nothing here");
        let covers = screen.covers();
        assert!(hides(&covers, text_rect(0.0, 20.0, row)));
        assert!(hides(&covers, text_rect(0.0, 40.0, row)));
        assert!(!touches(&covers, text_rect(0.0, 80.0, "Nothing here")));
    }

    #[test]
    fn covers_the_value_next_to_its_name() {
        let covers = |name: &str| {
            Screen::default()
                .text(0.0, 0.0, "User")
                .text(300.0, 0.0, "ada")
                .text(0.0, 40.0, name)
                .text(300.0, 40.0, "violet sky")
                .text(0.0, 80.0, "Plan")
                .text(300.0, 80.0, "Basic")
                .covers()
        };
        for name in [
            "Password",
            "API key:",
            "DB_PASSWORD",
            "Hasło",
            "PIN",
            "Access token",
        ] {
            let covers = covers(name);
            assert_eq!(covers.len(), 1, "{name}");
            assert!(
                hides(&covers, text_rect(300.0, 40.0, "violet sky")),
                "{name}"
            );
        }
        for name in [
            "Forgot password?",
            "Change password",
            "Pin",
            "Password policy",
            "Tokens",
        ] {
            assert_eq!(covers(name), [], "{name}");
        }
        assert_eq!(
            kinds(&covers("CVV")),
            [CoverReason::Secret(Kind::PaymentCard)]
        );

        let row = |y: f64| {
            Screen::default()
                .text(0.0, 0.0, "Password")
                .text(700.0, y, "violet sky")
        };
        assert_eq!(row(2.0).covers().len(), 1);
        // Not in the same row, but in another part of the window.
        assert_eq!(row(6.0).covers(), []);
        assert_eq!(row(2.0).covers_hiding(&[Kind::Key]), []);
    }

    #[test]
    fn covers_the_value_in_the_run_after_its_name() {
        let covers = |name: &str, x: f64, rest: &str| {
            Screen::default()
                .text(0.0, 0.0, name)
                .text(x, 0.0, rest)
                .covers()
        };
        assert!(hides(
            &covers("PIN:", 40.0, "4821"),
            text_rect(40.0, 0.0, "4821")
        ));
        assert!(hides(
            &covers("Secret:", 64.0, "blue harbor"),
            text_rect(64.0, 0.0, "blue harbor")
        ));
        assert!(hides(
            &covers("Token", 48.0, "violet"),
            text_rect(48.0, 0.0, "violet")
        ));
        assert_eq!(covers("Token", 48.0, "is stored safely"), []);
        assert_eq!(covers("token", 40.0, ".kind"), []);
    }

    #[test]
    fn covers_a_code_after_its_name_in_one_run() {
        let covers = |text: &str| Screen::default().text(0.0, 0.0, text).covers();
        for (name, code) in [
            ("PIN: ", "4821"),
            ("Your PIN code is ", "4821"),
            ("Card 12/29, CVV ", "123"),
            ("Security code: ", "123"),
            ("Password: ", "••••••••"),
        ] {
            let found = covers(&[name, code].concat());
            assert_eq!(found.len(), 1, "{name}");
            let x = 8.0 * name.chars().count() as f64;
            assert!(hides(&found, text_rect(x, 0.0, code)), "{name}");
            assert!(
                !touches(&found, text_rect(0.0, 0.0, name.trim_end())),
                "{name}"
            );
        }
        for text in [
            "PIN: 12",
            "Room: 4821",
            "Max tokens: 4096",
            "Rating: ****",
            "token\n4821",
        ] {
            assert_eq!(covers(text), [], "{text}");
        }
        let pin = Screen::default().text(0.0, 0.0, "PIN: 4821");
        assert_eq!(pin.covers_hiding(&[Kind::Key]), []);
    }

    #[test]
    fn covers_the_value_in_a_cell_whose_frame_touches_its_name() {
        let row = || {
            Screen::default()
                .cell(Rect::new(0.0, 0.0, 80.0, 32.0), 8.0, "Password")
                .cell(Rect::new(80.0, 0.0, 80.0, 32.0), 8.0, "violet")
        };
        assert!(hides(&row().covers(), Rect::new(80.0, 0.0, 80.0, 32.0)));
        assert!(hides(
            &row().answers(None).covers(),
            Rect::new(80.0, 0.0, 80.0, 32.0)
        ));
    }

    #[test]
    fn covers_the_value_under_its_name() {
        let screen = |value: &str| {
            Screen::default()
                .text(0.0, 0.0, "Password")
                .text(0.0, 24.0, value)
                .text(0.0, 48.0, "Last changed in May")
        };
        let covers = screen("violet").covers();
        assert_eq!(covers.len(), 1);
        assert!(hides(&covers, text_rect(0.0, 24.0, "violet")));
        assert_eq!(screen("Pick a long one, with a few digits.").covers(), []);

        let indented = Screen::default()
            .text(0.0, 0.0, "PIN")
            .text(40.0, 20.0, "4821")
            .text(0.0, 40.0, "Seat")
            .text(40.0, 60.0, "14C")
            .covers();
        assert_eq!(indented.len(), 1);
        assert!(hides(&indented, text_rect(40.0, 20.0, "4821")));
    }

    #[test]
    fn covers_a_column_under_its_name() {
        let mut screen = Screen::default()
            .text(0.0, 0.0, "User")
            .text(200.0, 0.0, "Password")
            .text(400.0, 0.0, "Plan");
        let rows = [
            (40.0, "ada", "violet"),
            (80.0, "bo", ""),
            (120.0, "cy", "teal"),
        ];
        for (y, user, secret) in rows {
            screen = screen
                .text(0.0, y, user)
                .text(200.0, y, secret)
                .text(400.0, y, "Basic");
        }
        let covers = screen.text(200.0, 200.0, "Help").covers();
        assert!(hides(&covers, text_rect(200.0, 40.0, "violet")));
        assert!(hides(&covers, text_rect(200.0, 120.0, "teal")));
        for (y, _, _) in rows {
            assert!(!touches(&covers, Rect::new(0.0, y, 100.0, 16.0)));
            assert!(!touches(&covers, text_rect(400.0, y, "Basic")));
        }
        assert!(!touches(&covers, text_rect(200.0, 200.0, "Help")));
    }

    #[test]
    fn covers_fields_with_a_secret_name() {
        let field = Rect::new(100.0, 0.0, 200.0, 30.0);
        let covers = |label: &str, hidden: &[Kind]| {
            Screen::default()
                .cell(field, 8.0, "violet")
                .label(label)
                .covers_hiding(hidden)
        };
        for (label, kind) in [
            ("Enter your password again", Kind::Password),
            ("PIN", Kind::Password),
            ("apiKey", Kind::Key),
            ("Client secret", Kind::Key),
            ("CVV2", Kind::PaymentCard),
        ] {
            let found = covers(label, &[kind]);
            assert_eq!(kinds(&found), [CoverReason::Secret(kind)], "{label}");
            assert!(hides(&found, field));
            let others: Vec<Kind> = Kind::ALL.into_iter().filter(|k| *k != kind).collect();
            assert_eq!(covers(label, &others), [], "{label}");
        }
        assert_eq!(covers("Spinner speed", &Kind::ALL), []);
    }

    #[test]
    fn covers_password_fields_whole() {
        let field = Rect::new(100.0, 0.0, 200.0, 30.0);
        for text in ["violet", "••••••", ""] {
            let screen = Screen::default().cell(field, 8.0, text).password();
            assert!(hides(&screen.covers(), field));
        }
        // Dots alone give away how long a password is.
        let dots = |text: &str| Screen::default().cell(field, 8.0, text).covers();
        assert!(hides(&dots("••••••"), field));
        assert_eq!(dots("•••"), []);
        let shown = Screen::default().cell(field, 8.0, "violet").password();
        assert_eq!(shown.covers_hiding(&[Kind::Email]), []);
    }

    #[test]
    fn covers_more_when_the_position_is_unknown() {
        let frame = Rect::new(10.0, 10.0, 400.0, 60.0);
        let good = Rect::new(20.0, 20.0, 120.0, 16.0);
        let screen =
            |frame| Screen::default().cell(frame, 10.0, "Write to ada@example.com about it today");
        for bad in [
            None,
            Some(vec![good, Rect::new(0.0, 0.0, 0.0, 0.0)]),
            Some(vec![Rect::new(f64::NAN, 0.0, 10.0, 10.0)]),
            Some(vec![Rect::new(0.0, 0.0, f64::INFINITY, 16.0)]),
            // The text cursor.
            Some(vec![Rect::new(20.0, 20.0, 1.0, 16.0)]),
        ] {
            let covers = screen(frame).answers(bad.clone()).covers();
            assert!(hides(&covers, frame), "{bad:?}");
            // Without a frame either, the whole window, and without that everything.
            let unknown = screen(Rect::default()).answers(bad);
            assert!(hides(&unknown.covers(), WINDOW));
            let everything = unknown.scan(&mut Scanner::new(), 1, Rect::default(), &Kind::ALL);
            assert!(hides(
                &everything,
                Rect::new(-20000.0, -20000.0, 40000.0, 40000.0)
            ));
        }
        // It doesn't show, but may be coming into view.
        let hidden = screen(frame).answers(Some(vec![]));
        let set = hidden.set(&mut Scanner::new(), 1, WINDOW, &Kind::ALL);
        assert_eq!(set.covers, []);
        assert_eq!(set.out_of_view.len(), 1);
        // One cover for each line, and nothing more.
        let second = Rect::new(20.0, 40.0, 40.0, 16.0);
        let covers = screen(frame).answers(Some(vec![good, second])).covers();
        assert_eq!(covers.len(), 2);
        assert!(hides(&covers, good) && hides(&covers, second));
        // The text moved since it was read, so either place can be right.
        let moved = Rect::new(20.0, 300.0, 120.0, 16.0);
        let covers = screen(frame).answers(Some(vec![moved])).covers();
        assert!(hides(&covers, moved) && hides(&covers, frame));
    }

    #[test]
    fn covers_unreadable_windows_except_behind_readable_ones() {
        let back = Rect::new(0.0, 0.0, 400.0, 400.0);
        let front = Rect::new(200.0, 0.0, 400.0, 400.0);
        let text = |text: &str| Content::Text(Screen::default().text(300.0, 100.0, text).runs);
        let covers = covers_of(vec![window(1, front, text("Notes")), unreadable(2, back)]);
        assert_eq!(kinds(&covers), [CoverReason::Window(Unreadable::NoText)]);
        assert!(hides(&covers, Rect::new(0.0, 0.0, 199.0, 400.0)));
        assert!(!touches(&covers, Rect::new(210.0, 0.0, 390.0, 400.0)));

        // These could be transparent, or their place is unknown.
        let nowhere = Rect::new(f64::NAN, 0.0, 400.0, 400.0);
        for overlay in [
            window(1, front, Content::Text(Vec::new())),
            window(1, front, text(" ")),
            window(1, nowhere, text("Notes")),
        ] {
            assert!(hides(&covers_of(vec![overlay, unreadable(2, back)]), back));
        }
        assert!(hides(
            &covers_of(vec![unreadable(2, back), window(1, front, text("Notes"))]),
            back
        ));
        // What is behind shows through its lowest part.
        let solid = Rect::new(200.0, 0.0, 400.0, 300.0);
        let see_through = WindowReading {
            solid: vec![solid],
            ..window(1, front, text("Notes"))
        };
        let covers = covers_of(vec![see_through, unreadable(2, back)]);
        assert!(hides(&covers, Rect::new(200.0, 301.0, 199.0, 98.0)));
        assert!(!touches(&covers, solid.inflated(-10.0)));
    }

    #[test]
    fn lists_the_open_windows() {
        let place = Rect::new(0.0, 0.0, 400.0, 400.0);
        let panel = WindowReading {
            is_desktop: true,
            ..window(1, WINDOW, Content::Text(Vec::new()))
        };
        let windows = vec![
            panel,
            unreadable(2, place),
            window(3, WINDOW, Content::Text(vec![])),
        ];
        let detector = Detector::new(&Kind::ALL.into(), &[]);
        let set = Scanner::new().scan(&reading(windows), &detector, &mut |_, _| None);
        let seen = |id, frame, unreadable| SeenWindow {
            id,
            app: "App".to_owned(),
            frame,
            desktop: (id == 1).then(|| vec![frame]),
            unreadable,
        };
        assert_eq!(
            set.windows,
            [
                seen(1, WINDOW, None),
                seen(2, place, Some(Unreadable::NoText)),
                seen(3, WINDOW, None)
            ]
        );
        assert!(set.covers.iter().all(|cover| cover.window == 2));
    }

    #[test]
    fn never_cuts_covers_for_secrets() {
        let front = window(
            1,
            WINDOW,
            Content::Text(Screen::default().text(0.0, 0.0, "Notes").runs),
        );
        let secret = Screen::default().text(300.0, 100.0, "ada@example.com").runs;
        let covers = covers_of(vec![front, window(2, WINDOW, Content::Text(secret))]);
        assert!(hides(&covers, text_rect(300.0, 100.0, "ada@example.com")));
    }

    #[test]
    fn keys_follow_a_secret_and_differ_between_scanners() {
        let at = |x: f64, text: &str| Screen::default().text(x, 0.0, text);
        let mut scanner = Scanner::new();
        let mut key =
            |screen: &Screen, id: u64| screen.scan(&mut scanner, id, WINDOW, &Kind::ALL)[0].key;
        let first = key(&at(0.0, "ada@example.com"), 1);
        assert_eq!(key(&at(50.0, "ada@example.com"), 1), first);
        assert_ne!(key(&at(0.0, "bo@example.com"), 1), first);
        assert_ne!(key(&at(0.0, "ada@example.com"), 2), first);
        assert_ne!(at(0.0, "ada@example.com").covers()[0].key, first);
    }

    /// What is covered in the last of these readings of one window, a line of text each.
    fn after_typing(readings: &[&str]) -> Vec<Cover> {
        let screens = readings
            .iter()
            .map(|text| Screen::default().text(0.0, 0.0, text));
        last_covers(screens)
    }

    fn last_covers(screens: impl IntoIterator<Item = Screen>) -> Vec<Cover> {
        let mut scanner = Scanner::new();
        let screens = screens.into_iter();
        let covers = screens.map(|screen| screen.scan(&mut scanner, 1, WINDOW, &Kind::ALL));
        covers.last().unwrap()
    }

    #[test]
    fn covers_an_address_while_it_is_typed() {
        let start = "Write to jordan";
        let covers = after_typing(&[start, "Write to jordan.sa", "Write to jordan.sample@"]);
        assert_eq!(kinds(&covers), [CoverReason::Secret(Kind::Email)]);
        assert!(hides(&covers, text_rect(72.0, 0.0, "jordan.sample@")));
        assert!(!touches(&covers, text_rect(0.0, 0.0, "Write to")));

        // Also after a pause, a correction, inside quotes and in front of other words.
        for readings in [
            &[start, "Write to jordan@ex", "Write to jordan@ex"][..],
            &[start, "Write to jordan@ex", "Write to jordan@"],
            &["to = \"jo\"", "to = \"jordan@\""],
            &["Ask jo about it", "Ask jordan@e about it"],
        ] {
            assert_eq!(after_typing(readings).len(), 1, "{readings:?}");
        }
    }

    #[test]
    fn covers_numbers_and_keys_while_they_are_typed() {
        let key = ["gh", "p_"].concat();
        for (before, after, kind) in [
            ("5555 5555", "5555 5555 5", Kind::PaymentCard),
            ("5555 5", "5555 55", Kind::PaymentCard),
            // What a web page shows after a space was typed at the end.
            ("5555\u{a0}", "5555 5", Kind::PaymentCard),
            ("5555555", "55555555", Kind::PaymentCard),
            ("DE89 37", "DE89 370", Kind::Iban),
            ("+48 60", "+48 601", Kind::Phone),
            ("601 234", "601 234 5", Kind::Phone),
            ("tel. 60", "tel. 601", Kind::Phone),
            ("0227080", "02270803", Kind::Pesel),
            (&key, &[&key, "a"].concat(), Kind::Key),
        ] {
            let covers = after_typing(&[before, after]);
            assert_eq!(kinds(&covers), [CoverReason::Secret(kind)], "{after}");
            // Nobody typed these.
            assert_eq!(after_typing(&[after, after]), [], "{after}");
            assert_eq!(after_typing(&["", after]), [], "{after}");
        }
        for (before, after) in [
            ("In 202", "In 2026"),
            ("12 00", "12 000"),
            ("const size = 52428", "const size = 524288"),
            ("2026-12-2", "2026-12-22"),
            ("v1.2.", "v1.2.3"),
        ] {
            assert_eq!(after_typing(&[before, after]), [], "{after}");
        }
    }

    #[test]
    fn leaves_ordinary_text_alone_while_something_is_typed() {
        for text in [
            "deploy@host:~$ ",
            "git@github.com:me/x ",
            "npm i left@1.2.3 ",
        ] {
            let typed = [text, "l"].concat();
            assert_eq!(after_typing(&[text, &typed]), [], "{typed}");
        }
        // Once the version is there, this is no address.
        assert_eq!(after_typing(&["npm i left", "npm i left@"]).len(), 1);
        assert_eq!(after_typing(&["left", "left@", "left@1"]), []);
        // Nor when it is followed by something else.
        assert_eq!(
            after_typing(&["ssh de", "ssh de@host", "ssh de@host -v"]),
            []
        );
        // What appears at once wasn't typed.
        assert_eq!(after_typing(&["$ hostname", "deploy@host"]), []);
        assert_eq!(
            after_typing(&["Connected to ", "Connected to deploy@host"]),
            []
        );
    }

    #[test]
    fn what_is_typed_is_finished_when_typing_goes_on_elsewhere() {
        let screen = |first: &str, second: &str| {
            let screen = Screen::default().text(0.0, 0.0, first);
            screen.text(0.0, 40.0, second)
        };
        let typed = || {
            vec![
                screen("ssh deploy", "$"),
                screen("ssh deploy@host", "$"),
                screen("ssh deploy@host", "$"),
            ]
        };
        assert_eq!(last_covers(typed()).len(), 1);
        let mut later = typed();
        later.push(screen("ssh deploy@host", "$ l"));
        assert_eq!(last_covers(later), []);
    }

    #[test]
    fn tells_which_secrets_were_edited_in_their_place() {
        // The covers of both readings, and those that count as edited.
        let scan = |before: Screen, after: Screen| {
            let mut scanner = Scanner::new();
            let mut scan = |screen: Screen| screen.set(&mut scanner, 1, WINDOW, &Kind::ALL);
            let (before, after) = (scan(before), scan(after));
            assert_eq!(before.edited, []);
            ([before.covers, after.covers].concat(), after.edited)
        };
        let line = |y: f64, text: &str| Screen::default().text(0.0, y, text).element(7);
        for (before, after, count) in [
            ("Call +48 60", "Call +48 601", 1),
            ("To ada@example.com", "To ada@example.comp", 2),
            ("To ada@example.com", "To ada@example.co", 2),
            ("To ada@example.com", "To ada", 1),
            ("To ada@example.com now", "To ada@ now", 1),
        ] {
            let (covers, edited) = scan(line(0.0, before), line(0.0, after));
            assert_eq!(covers.len(), count, "{after}");
            assert_eq!(edited, covers, "{after}");
        }
        // Frames of text fields stay where they are while the text in them scrolls.
        let field = |scrolled: f64, text: &str| {
            let frame = Rect::new(0.0, 0.0, 400.0, 400.0);
            Screen::default().cell(frame, scrolled, text).element(7)
        };
        let unsure = |text: &str| Screen::default().text(0.0, 0.0, text);
        for (before, after) in [
            // Moved as well.
            (line(0.0, "Call +48 60"), line(40.0, "Call +48 601")),
            (line(0.0, "To ada@example.com"), line(40.0, "To ada")),
            (field(0.0, "Call +48 60"), field(40.0, "Call +48 601")),
            (field(40.0, "To ada@example.com"), field(0.0, "To ada")),
            // Another row of a list took the place of the first one.
            (
                line(0.0, "To ada"),
                line(0.0, "To ada@example.com").element(8),
            ),
            (
                line(0.0, "Hi\nTo ada"),
                line(0.0, "Ada\nTo ada@example.com"),
            ),
            // Nobody checked where these are.
            (unsure("Call +48 60"), unsure("Call +48 601")),
            // Nobody typed these.
            (line(0.0, ""), line(0.0, "To ada@example.com")),
            (line(0.0, "To ada@example.com"), line(0.0, "Sent")),
            (
                line(0.0, "To ada@example.com"),
                line(0.0, "To ada@example.com"),
            ),
        ] {
            let (covers, edited) = scan(before, after);
            assert!(!covers.is_empty());
            assert_eq!(edited, []);
        }
    }

    #[test]
    fn what_went_on_to_the_next_row_was_not_edited_in_its_place() {
        let edited = |row: f64| {
            let mut scanner = Scanner::new();
            let detector = Detector::new(&Kind::ALL.into(), &[]);
            let mut edited = 0;
            for text in ["Some text ada", "Some text ada@example.com"] {
                let screen = Screen::default().text(0.0, 0.0, text).element(7);
                let window = window(1, WINDOW, Content::Text(screen.runs));
                let mut locate = |_, range: Range<usize>| {
                    let y = if range.start == 0 { 0.0 } else { row };
                    Some(vec![text_rect(0.0, y, &text[range])])
                };
                let set = scanner.scan(&reading(vec![window]), &detector, &mut locate);
                edited = set.edited.len();
            }
            edited
        };
        assert_eq!((edited(0.0), edited(16.0)), (1, 0));
    }

    #[test]
    fn covers_where_a_secret_strayed_as_far_as_it_showed_there() {
        let mut drift = Drift {
            window: 1,
            ..Drift::default()
        };
        // First cut off at the top of the page, then further down than it was read.
        let read = Rect::new(0.0, 300.0, 120.0, 16.0);
        drift.add(&read, &Rect::new(0.0, 100.0, 120.0, 6.0));
        drift.add(&read, &Rect::new(0.0, 340.0, 120.0, 16.0));
        assert_eq!((drift.up, drift.down), (210.0, 40.0));
        assert_eq!((drift.left, drift.right), (0.0, 0.0));

        // Two windows are in front of it, one above the other, with a gap at 200 to 220.
        let screen = Screen::default().text(0.0, 300.0, "ada@example.com");
        let front = |id: u64, y: f64, h: f64| {
            let note = Screen::default().text(500.0, y, "A note").runs;
            window(id, Rect::new(0.0, y, 1000.0, h), Content::Text(note))
        };
        let page = window(1, WINDOW, Content::Text(screen.runs));
        let reading = reading(vec![front(2, 0.0, 200.0), front(3, 220.0, 580.0), page]);
        let detector = Detector::new(&Kind::ALL.into(), &[]);
        let mut set = Scanner::new().scan(&reading, &detector, &mut |_, _| Some(vec![]));
        assert_eq!((set.covers.len(), set.out_of_view.len()), (0, 1));
        set.stray(&reading, &[drift]);
        let rows = set.strayed.iter().map(|c| (c.rect.y, c.rect.bottom()));
        assert_eq!(rows.collect::<Vec<_>>(), [(200.0, 220.0)]);

        // Once it is out of view, nobody knows how far the others went.
        drift.add_gone(&read, &Rect::new(0.0, 100.0, 120.0, 1.0));
        assert!(drift.applied(&read).y < WINDOW.y);
        assert_eq!((drift.down, drift.left, drift.right), (40.0, 0.0, 0.0));
    }

    #[test]
    fn a_line_can_be_typed_on_after_a_break() {
        let mut scanner = Scanner::new();
        let mut edited = |text: &str| {
            let screen = Screen::default().text(0.0, 0.0, text).element(7);
            screen.set(&mut scanner, 1, WINDOW, &Kind::ALL).edited.len()
        };
        let counts = ["To ad", "To ada", "To ada", "To ada", "To ada@example.com"].map(&mut edited);
        assert_eq!(counts, [0, 0, 0, 0, 1]);
    }

    #[test]
    fn an_element_with_two_copies_does_not_say_which_one_a_cover_is_for() {
        let elements = |text: &str| {
            let covers = Screen::default().text(0.0, 0.0, text).element(7).covers();
            covers
                .iter()
                .map(|c| c.element.is_some())
                .collect::<Vec<_>>()
        };
        assert_eq!(elements("To ada@example.com"), [true]);
        assert_eq!(
            elements("From ada@example.com to ada@example.com"),
            [false, false]
        );
        // One of them is scrolled out of view.
        let mut asked = 0;
        let text = "From ada@example.com to ada@example.com";
        let screen = Screen::default().text(0.0, 0.0, text).element(7);
        let detector = Detector::new(&Kind::ALL.into(), &[]);
        let window = window(1, WINDOW, Content::Text(screen.runs));
        let set = Scanner::new().scan(&reading(vec![window]), &detector, &mut |_, _| {
            asked += 1;
            let place = text_rect(40.0, 0.0, "ada@example.com");
            Some((asked == 1).then_some(place).into_iter().collect())
        });
        assert_eq!((set.covers.len(), set.out_of_view.len()), (1, 1));
        assert_eq!(set.covers[0].element, None);
    }

    #[test]
    fn covers_the_window_when_a_secret_can_be_anywhere_in_it() {
        let long =
            "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ".repeat(3);
        let field = Rect::new(100.0, 0.0, 200.0, 30.0);
        let screens = [
            Screen::default().cell(field, 8.0, &long),
            Screen::default()
                .cell(field, 8.0, "violet")
                .label("Password"),
            Screen::default().cell(field, 8.0, "").password(),
        ];
        for screen in screens {
            assert!(!hides(&screen.covers(), WINDOW.inflated(-1.0)));
            let covers = screen.answers(Some(vec![WINDOW])).covers();
            assert!(hides(&covers, WINDOW.inflated(-1.0)));
        }
    }

    /// The heights of these rows add up to a little less than the height of the window.
    #[test]
    fn covers_the_window_when_a_password_can_be_in_any_row_of_it() {
        let frame = Rect::new(0.0, 0.0, 1000.0, 670.0);
        let height = frame.h / 11.0;
        let rows = (0..11).map(|row| Rect::new(0.0, f64::from(row) * height, 1000.0, height));
        let covers = Screen::default()
            .cell(Rect::new(100.0, 0.0, 200.0, 30.0), 8.0, "")
            .password()
            .answers(Some(rows.collect()))
            .scan(&mut Scanner::new(), 1, frame, &Kind::ALL);
        assert!(hides(&covers, frame.inflated(-1.0)));
    }

    /// Some readers give the window as rows, and the last row is far from the first.
    #[test]
    fn joins_a_secret_that_can_be_anywhere_in_the_window() {
        let rows = [0.0, 400.0].map(|y| Rect::new(0.0, y, 1000.0, 400.0));
        let covers = Screen::default()
            .text(0.0, 0.0, "ada@")
            .text(32.0, 0.0, "example.com")
            .answers(Some(rows.into()))
            .covers();
        assert!(rows.iter().all(|row| hides(&covers, row.inflated(-1.0))));
    }

    #[test]
    fn covers_what_is_typed_into_a_field_for_an_address() {
        let field = |label: &str, text: &str| Screen::default().text(0.0, 0.0, text).label(label);
        let covers =
            |label: &str, texts: &[&str]| last_covers(texts.iter().map(|text| field(label, text)));
        for (label, kind) in [
            ("Your email", Kind::Email),
            ("E-mail address *", Kind::Email),
            ("Phone number", Kind::Phone),
            ("Card number", Kind::PaymentCard),
        ] {
            let covers = covers(label, &["4", "42"]);
            assert_eq!(kinds(&covers), [CoverReason::Secret(kind)], "{label}");
        }
        assert_eq!(covers("Email subject", &["j", "jo"]), []);
        // Chosen rather than typed.
        assert_eq!(covers("Email", &["Weekly", "Never"]), []);
    }

    #[test]
    fn finds_a_phrase_that_continues_on_the_next_line() {
        let covers = Screen::default()
            .text(400.0, 0.0, "for Ada")
            .text(0.0, 20.0, "Moss, with")
            .covers();
        assert!(hides(&covers, text_rect(432.0, 0.0, "Ada")));
        assert!(hides(&covers, text_rect(0.0, 20.0, "Moss")));
    }
}
