//! What the engine knows, and the decision what each output may show.
//!
//! Nothing here waits, starts threads or asks for the time.

use std::{
    collections::VecDeque,
    mem,
    time::{Duration, Instant},
};

use pii_guard_core::{
    Ahead, Config, Cover, CoverReason, CoverSet, DelayBuffer, Filler, Frame, Loose, OnSecret,
    Places, ReadError, ReadRequest, Rect, SeenWindow, Timeline, Verdict, paint_all, paint_covers,
};

use crate::{CaptureError, Display, Output, State, Why, reading::longest_pause};

/// Holds two seconds of 1080p at 30 fps even when nothing in the picture can be compressed.
const MAX_BUFFER_BYTES: usize = 512 * 1024 * 1024;

/// The least and the most time a reading gets for its text, however long the delay is. What
/// appears and goes away again between two readings is never noticed, so they must not be far
/// apart.
const BUDGET: (Duration, Duration) = (Duration::from_millis(50), Duration::from_secs(1));

/// Readings that finished further apart than this say too little about the time between them.
/// More than the longest reading and pause take, so only a reader that got stuck reaches it.
const LONGEST_GAP: Duration = Duration::from_secs(2);

/// How long after its capture time a frame's pixels may have been copied. Capture takes the time
/// before it asks the system for the picture.
pub(crate) const EXPOSURE: Duration = Duration::from_millis(50);

/// More painted parts than this count as one large one.
const MOST_PARTS: usize = 500;

/// How much earlier than its own delay allows a frame may help to fill another one. A secret that is
/// being typed there has that much less time to be recognised.
const AHEAD: Duration = Duration::from_millis(1500);

/// How long after its delay a frame may still be waiting for the sink and be checked.
const LATEST_RELEASE: Duration = Duration::from_secs(1);

pub(crate) struct Pipeline {
    pub(crate) config: Config,
    /// Goes up whenever readings that have already begun stop being valid.
    pub(crate) rules: u64,
    /// Which capture is current. Frames from an earlier one are ignored.
    pub(crate) capture: u64,
    pub(crate) leaves_out_own_windows: bool,
    /// The last output has been sent, or the engine is being dropped.
    pub(crate) stopping: bool,
    /// Why capture ended.
    pub(crate) ended: Option<CaptureError>,

    buffer: DelayBuffer,
    /// The newest frame whose delay is over. It waits here while the sink is busy, so that the
    /// buffer keeps moving.
    ready: Option<Frame>,
    /// No frame has come out of the buffer since it was last emptied.
    filling: bool,
    /// Whether to send a covered picture while filling.
    placeholder_due: bool,
    /// The size and desktop area of the newest frame.
    size: (u32, u32),
    desktop: Rect,
    newest_frame: Option<Instant>,
    /// The parts of the desktop that were painted since the last reading began.
    painted: Vec<Rect>,
    /// The time that viewers are at.
    shown: Option<Instant>,
    /// Later frames that may help to fill this one, and how much of them is covered.
    looked_at: VecDeque<(Instant, f64)>,

    timeline: Timeline,
    read_error: Option<ReadError>,
    last_reading: Option<Instant>,
    waiting_for_user: bool,
}

impl Pipeline {
    pub(crate) fn new(config: Config) -> Self {
        Self {
            buffer: new_buffer(&config),
            config,
            rules: 0,
            capture: 0,
            leaves_out_own_windows: false,
            stopping: false,
            ended: None,
            ready: None,
            filling: true,
            placeholder_due: false,
            size: (0, 0),
            desktop: Rect::default(),
            newest_frame: None,
            painted: Vec::new(),
            shown: None,
            looked_at: VecDeque::new(),
            timeline: Timeline::new(),
            read_error: None,
            last_reading: None,
            waiting_for_user: false,
        }
    }

    /// What to read now. `None` until the first frame says which part of the desktop it shows.
    pub(crate) fn request(&mut self) -> Option<ReadRequest> {
        self.desktop.is_usable().then(|| ReadRequest {
            display: self.desktop,
            skip_own_windows: self.leaves_out_own_windows,
            budget: self.budget(),
            painted: Some(mem::take(&mut self.painted)),
        })
    }

    /// Whether anything was painted since the last reading began.
    pub(crate) fn is_painted(&self) -> bool {
        !self.painted.is_empty()
    }

    /// How long a reading may take, so that every frame is checked before its delay is over.
    ///
    /// A frame is checked by a reading that starts some time after it. If another had just begun
    /// then, two readings and the pause between them have to fit. Finding out where the secrets
    /// are may add half of the budget to each.
    fn budget(&self) -> Duration {
        let delay = self.delay();
        let taken = EXPOSURE + Timeline::WAIT + longest_pause(delay);
        (delay.saturating_sub(taken) / 3).clamp(BUDGET.0, BUDGET.1)
    }

    /// Gives the last output a size when capture ends before the first frame.
    pub(crate) fn set_display(&mut self, display: &Display) {
        if self.newest_frame.is_none() {
            self.size = (display.desktop.w as u32, display.desktop.h as u32);
        }
    }

    pub(crate) fn frame(&mut self, frame: Frame, now: Instant) {
        self.release(now);
        if frame.desktop != self.desktop {
            // The readings so far left out whatever was outside the old area.
            self.desktop = frame.desktop;
            self.rules += 1;
            self.forget_readings();
        }
        self.size = (frame.width, frame.height);
        self.newest_frame = Some(frame.captured);
        self.placeholder_due = true;
        let painted = self.buffer.push(frame);
        self.painted.extend(painted);
        if self.painted.len() > MOST_PARTS {
            let all = self.painted.drain(..).reduce(|a, b| a.hull(&b));
            self.painted.extend(all);
        }
    }

    /// Takes the covers of a reading that began under `rules`.
    pub(crate) fn reading(&mut self, rules: u64, set: CoverSet) {
        if rules != self.rules {
            return;
        }
        self.read_error = None;
        let too_long_since = |t: Instant| set.finished.saturating_duration_since(t) > LONGEST_GAP;
        if self.last_reading.is_some_and(too_long_since) {
            self.forget_readings();
        }
        if too_long_since(set.started) {
            return;
        }

        self.last_reading = Some(set.finished);
        // Counted from the reading rather than from the oldest frame, so that a sink that never
        // returns can't make this grow.
        if let Some(oldest) = set.started.checked_sub(self.delay() + LATEST_RELEASE) {
            self.timeline.forget_before(oldest);
        }
        self.timeline.push(set);
    }

    /// Takes note of where the windows were, whatever the rules.
    pub(crate) fn places(&mut self, places: Vec<Places>) {
        self.timeline.note_places(places);
    }

    pub(crate) fn reading_failed(&mut self, error: ReadError) {
        self.forget_readings();
        self.read_error = Some(error);
    }

    /// Starts over with new settings. Frames that are still waiting are dropped, because all of
    /// them would have to be covered.
    pub(crate) fn set_config(&mut self, config: Config) {
        if config.on_secret != OnSecret::CoverPicture {
            self.waiting_for_user = false;
        }
        self.buffer = new_buffer(&config);
        self.config = config;
        self.ready = None;
        self.filling = true;
        // Without waiting for a frame, because what viewers see now was checked with the old
        // settings.
        self.placeholder_due = true;
        self.rules += 1;
        self.forget_readings();
        self.read_error = None;
    }

    pub(crate) fn confirm_safe(&mut self) {
        if self.is_clear() {
            self.waiting_for_user = false;
        }
    }

    /// Also lets go of the frames now, because a reading thread that hangs may keep the rest of
    /// this in memory.
    pub(crate) fn stop(&mut self) {
        self.stopping = true;
        self.ready = None;
        self.buffer.clear();
    }

    /// The next output, if there is one at `now`.
    pub(crate) fn next(&mut self, now: Instant) -> Option<Next> {
        if self.stopping {
            return None;
        }
        if let Some(error) = self.ended.clone() {
            self.stop();
            return Some(self.placeholder(State::Stopped(error), now));
        }
        self.release(now);
        if let Some(frame) = self.ready.take() {
            let starts = mem::take(&mut self.filling);
            self.shown = Some(frame.captured);
            let (mut state, windows) = self.judge(frame.captured);
            let (mut rough, mut doubtful) = (Vec::new(), Vec::new());
            if let State::Protected { covers } = &mut state {
                (*covers, rough, doubtful) = self.sort(frame.captured, mem::take(covers));
            }
            let resting = self.resting(frame.captured);
            let is_known = rough.is_empty() && doubtful.is_empty();
            let loose = self.loose(frame.captured, &mut doubtful);
            let loose = loose.map(|places| Loose {
                places,
                readings: self.timeline.sights(frame.captured),
            });
            let ahead = (!is_known).then(|| self.look_ahead(frame.captured));
            return Some(Next {
                starts,
                frame,
                state,
                windows,
                rough,
                doubtful,
                loose,
                resting,
                ahead: ahead.flatten(),
            });
        }
        if self.filling && self.placeholder_due {
            self.placeholder_due = false;
            let ready_in = self
                .due()
                .map_or(self.delay(), |due| due.saturating_duration_since(now));
            return Some(self.placeholder(State::Starting { ready_in }, now));
        }
        None
    }

    /// When the next frame's delay is over.
    pub(crate) fn due(&self) -> Option<Instant> {
        self.buffer.oldest()?.checked_add(self.delay())
    }

    fn delay(&self) -> Duration {
        Duration::from_millis(self.config.delay_ms.into())
    }

    fn release(&mut self, now: Instant) {
        if let Some(frame) = self.buffer.pop_ready(now) {
            self.ready = Some(frame);
        }
    }

    /// What to show of a frame, and the windows in it when it is checked.
    fn judge(&mut self, captured: Instant) -> (State, Vec<SeenWindow>) {
        match self.verdict(captured) {
            Verdict::Checked(covers) => {
                if self.config.on_secret == OnSecret::CoverPicture && covers.iter().any(is_secret) {
                    self.waiting_for_user = true;
                }
                let state = if self.waiting_for_user {
                    State::Covered(self.waiting())
                } else {
                    State::Protected { covers }
                };
                (state, self.timeline.windows(captured))
            }
            Verdict::Unchecked => {
                let why = match &self.read_error {
                    Some(error) => Why::CannotRead(error.clone()),
                    None if self.waiting_for_user => self.waiting(),
                    None => Why::Unchecked,
                };
                (State::Covered(why), Vec::new())
            }
        }
    }

    /// The covers of a checked frame that are in the place of a secret, those that are around one in a
    /// window that moved, and those that are only where one may have been.
    fn sort(&self, captured: Instant, covers: Vec<Cover>) -> (Vec<Cover>, Vec<Cover>, Vec<Cover>) {
        let mut located = self.timeline.located(captured);
        let later = self.timeline.located(captured + EXPOSURE).into_iter();
        let new = later.filter(|cover| !located.contains(cover));
        located.extend(new.collect::<Vec<_>>());
        let is_located = |cover: &Cover| {
            let mut same = located.iter().filter(|other| other.key == cover.key);
            same.any(|other| other.rect.holds(&cover.rect))
        };
        let doubtful = covers.into_iter().filter(|cover| !is_located(cover));
        let doubtful = doubtful.collect();
        let first = self.timeline.carried(captured);
        let last = self.timeline.carried(captured + EXPOSURE);
        let is_rough = |cover: &Cover| {
            let find =
                |all: &[(u64, bool)]| all.iter().find(|(id, _)| *id == cover.window).copied();
            find(&first)
                .zip(find(&last))
                .is_some_and(|((_, a), (_, b))| a || b)
        };
        let (rough, located) = located.into_iter().partition(is_rough);
        (located, rough, doubtful)
    }

    /// Finds the later frame that shows the most, and its covers. Only frames count in which the
    /// place of everything is known by now. A secret can still turn up of which the beginning shows
    /// there already.
    fn look_ahead(&mut self, captured: Instant) -> Option<Ahead> {
        let last = self.looked_at.back().map_or(captured, |(time, _)| *time);
        let latest = captured + AHEAD;
        let new = self.buffer.times();
        let new = new.filter(|&time| time > last && time <= latest);
        let new: Vec<Instant> = new
            .filter(|&time| self.timeline.is_settled(time + EXPOSURE))
            .collect();
        for time in new {
            let covered = match self.verdict(time) {
                Verdict::Checked(covers) => covers.iter().map(|c| c.rect.w * c.rect.h).sum(),
                Verdict::Unchecked => f64::INFINITY,
            };
            self.looked_at.push_back((time, covered));
        }
        self.looked_at.retain(|(time, _)| *time > captured);
        let near = self.looked_at.iter().filter(|(time, _)| *time <= latest);
        let &(time, _) = near.min_by(|a, b| a.1.total_cmp(&b.1))?;
        match self.verdict(time) {
            Verdict::Checked(covers) => Some(Ahead {
                held: self.buffer.peek(time)?,
                covers,
                resting: self.resting(time),
                windows: self.timeline.windows(time),
            }),
            Verdict::Unchecked => None,
        }
    }

    /// Takes out the doubtful places of a frame that don't have to be covered. `None` when all do.
    fn loose(&self, captured: Instant, doubtful: &mut Vec<Cover>) -> Option<Vec<Cover>> {
        if self.config.on_secret != OnSecret::CoverOnlySecret {
            return None;
        }
        #[cfg(target_os = "linux")]
        {
            let mut checked = std::collections::HashSet::new();
            for cover in doubtful.iter() {
                if checked.insert(cover.window)
                    && !self.timeline.can_track_page(captured, cover.window)
                {
                    return None;
                }
            }
        }
        let mut suspected = self.timeline.suspected(captured);
        suspected.extend(self.timeline.suspected(captured + EXPOSURE));
        let loose = doubtful.extract_if(.., |cover| !suspected.contains(cover));
        Some(loose.collect())
    }

    /// The secrets of which all places in a frame are known, whenever during its exposure it was
    /// copied.
    fn resting(&self, captured: Instant) -> Vec<Cover> {
        let last = self.timeline.resting(captured + EXPOSURE);
        let mut first = self.timeline.resting(captured);
        first.retain(|cover| last.contains(cover));
        first
    }

    /// What to cover in a frame, whenever during its exposure it was copied.
    fn verdict(&self, captured: Instant) -> Verdict {
        let first = self.timeline.verdict(captured);
        let last = self.timeline.verdict(captured + EXPOSURE);
        match (first, last) {
            (Verdict::Checked(mut covers), Verdict::Checked(more)) => {
                for cover in more {
                    if !covers.contains(&cover) {
                        covers.push(cover);
                    }
                }
                Verdict::Checked(covers)
            }
            _ => Verdict::Unchecked,
        }
    }

    fn waiting(&self) -> Why {
        Why::WaitingForUser {
            clear: self.is_clear(),
        }
    }

    /// Whether everything from what viewers see now up to the newest frame is known to have no
    /// secrets.
    fn is_clear(&self) -> bool {
        let (Some(shown), Some(last_reading), Some(newest_frame)) =
            (self.shown, self.last_reading, self.newest_frame)
        else {
            return false;
        };
        // A frame's covers include every secret that has turned up since, so those of the oldest
        // frame tell about the whole delay.
        let clean = matches!(
            self.verdict(shown),
            Verdict::Checked(covers) if !covers.iter().any(is_secret)
        );
        clean && newest_frame.saturating_duration_since(last_reading) <= LONGEST_GAP
    }

    fn forget_readings(&mut self) {
        self.timeline.clear();
        self.looked_at.clear();
        self.last_reading = None;
    }

    /// A covered picture that was never captured, for when there is no frame to show.
    fn placeholder(&mut self, state: State, now: Instant) -> Next {
        let time = now.checked_sub(self.delay()).unwrap_or(now);
        // A longer delay must not turn back the time of a recording.
        let captured = self.shown.map_or(time, |shown| shown.max(time));
        self.shown = Some(captured);
        let (width, height) = self.size;
        Next {
            starts: true,
            frame: Frame {
                captured,
                width,
                height,
                desktop: self.desktop,
                pixels: vec![0; width as usize * height as usize * 4],
            },
            state,
            windows: Vec::new(),
            rough: Vec::new(),
            doubtful: Vec::new(),
            loose: None,
            resting: Vec::new(),
            ahead: None,
        }
    }
}

/// The next output before it is painted. Painting takes a while, so that happens without holding up
/// capture.
pub(crate) struct Next {
    /// Whether nothing before this was checked with the same settings.
    starts: bool,
    frame: Frame,
    state: State,
    windows: Vec<SeenWindow>,
    /// Around the secrets in windows that moved.
    rough: Vec<Cover>,
    /// Places that have to be covered unless the filler finds out what is there.
    doubtful: Vec<Cover>,
    /// Where secrets may have moved, when the settings leave that uncovered.
    loose: Option<Loose>,
    resting: Vec<Cover>,
    /// A later frame, for the filler.
    ahead: Option<Ahead>,
}

impl Next {
    /// The only place that makes an output, so nothing leaves unpainted.
    pub(crate) fn paint(self, filler: &mut Filler) -> Output {
        let Self {
            starts,
            mut frame,
            mut state,
            windows,
            rough,
            doubtful,
            loose,
            resting,
            ahead,
        } = self;
        if starts {
            filler.forget();
        }
        match &mut state {
            State::Protected { covers } => {
                *covers = filler.fill(
                    &mut frame,
                    [mem::take(covers), rough, doubtful],
                    loose,
                    &resting,
                    ahead,
                    &windows,
                );
                paint_covers(&mut frame, covers);
                filler.show(&frame, covers);
            }
            State::Starting { .. } | State::Covered(_) | State::Stopped(_) => {
                paint_all(&mut frame);
                filler.forget();
            }
        }
        Output {
            frame,
            state,
            windows,
        }
    }
}

fn new_buffer(config: &Config) -> DelayBuffer {
    DelayBuffer::new(
        Duration::from_millis(config.delay_ms.into()),
        MAX_BUFFER_BYTES,
    )
}

fn is_secret(cover: &Cover) -> bool {
    matches!(cover.reason, CoverReason::Secret(_))
}
