//! Running engines. Sources that show the same display with the same delay share one.

use std::{
    io,
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use pii_guard_core::{Config, CoverReason, Frame};
use pii_guard_engine::{CaptureError, Engine, Output, StartError, State, Why};

use crate::{
    api::{Level, log},
    status::Status,
};

/// How often the settings file is read again.
const RELOAD: Duration = Duration::from_secs(1);
/// The pause before starting again after a problem.
const RETRY: Duration = Duration::from_secs(3);
/// An engine that has sent nothing for this long is replaced.
const STUCK: Duration = Duration::from_secs(5);
/// The shortest silence that covers the picture. Shorter ones happen on a busy computer.
const PATIENCE: Duration = Duration::from_millis(500);
/// How long the status keeps saying that a frame could not be checked, so that it stays readable.
const REMEMBER_UNCHECKED: Duration = Duration::from_secs(5);
/// How long the first frames may be unchecked, because they are older than the first reading.
const START_UP: Duration = Duration::from_secs(5);
/// How long OBS may wait for engines when it quits.
const QUIT: Duration = Duration::from_secs(3);

/// What a source asks for.
#[derive(Clone, PartialEq)]
pub struct Want {
    /// The main display when `None`.
    pub display: Option<String>,
    pub delay_ms: u32,
}

/// A running engine and its latest picture. It stops when the last source drops it.
pub struct Feed {
    want: Want,
    latest: Arc<Mutex<Latest>>,
    requests: Sender<Request>,
}

enum Request {
    ConfirmSafe,
    Stop,
}

struct Feeds {
    all: Vec<Running>,
    quitting: bool,
}

struct Running {
    display: Option<String>,
    feed: Weak<Feed>,
    /// Ends some time after the feed is dropped.
    thread: JoinHandle<()>,
}

static FEEDS: Mutex<Feeds> = Mutex::new(Feeds {
    all: Vec::new(),
    quitting: false,
});

impl Feed {
    /// Joins the feed that already shows this, or starts one. Returns right away, because
    /// starting an engine can take as long as the user needs to answer a permission dialog.
    pub fn open(want: &Want) -> Option<Arc<Self>> {
        let mut feeds = lock(&FEEDS);
        if feeds.quitting {
            return None;
        }
        let mut open = feeds.all.iter().filter_map(|old| old.feed.upgrade());
        if let Some(feed) = open.find(|feed| feed.want == *want) {
            return Some(feed);
        }

        feeds.all.retain(|running| !running.thread.is_finished());
        // Windows lets a program capture a display only once, so engines that are still stopping
        // have to be gone first.
        let stopping: Vec<_> = feeds
            .all
            .extract_if(.., |old| {
                old.feed.strong_count() == 0 && old.display == want.display
            })
            .collect();
        let latest = Arc::new(Mutex::new(Latest::new(Instant::now())));
        let (sender, requests) = mpsc::channel();
        let (thread_want, thread_latest) = (want.clone(), latest.clone());
        let thread = thread::Builder::new()
            .name("pii-guard".into())
            .spawn(move || {
                for old in stopping {
                    let _ = old.thread.join();
                }
                keep_running(&thread_want, &thread_latest, &requests);
            })
            .ok()?;
        let feed = Arc::new(Self {
            want: want.clone(),
            latest,
            requests: sender,
        });
        feeds.all.push(Running {
            display: want.display.clone(),
            feed: Arc::downgrade(&feed),
            thread,
        });
        Some(feed)
    }

    /// The picture to show now. `None` means that only a covered picture is safe.
    pub fn picture(&self) -> Option<Arc<Frame>> {
        lock(&self.latest).picture(Instant::now())
    }

    pub fn status(&self) -> Status {
        lock(&self.latest).status.clone()
    }

    pub fn confirm_safe(&self) {
        // Fails only when the engine is gone, and then there is nothing to confirm.
        let _ = self.requests.send(Request::ConfirmSafe);
    }
}

/// Stops every engine and waits for them, but not for long: OBS is quitting, and an engine may be
/// waiting for the user to answer a dialog.
pub fn stop_all() {
    let all = {
        let mut feeds = lock(&FEEDS);
        feeds.quitting = true;
        std::mem::take(&mut feeds.all)
    };
    for feed in all.iter().filter_map(|running| running.feed.upgrade()) {
        let _ = feed.requests.send(Request::Stop);
    }
    let started = Instant::now();
    while all.iter().any(|running| !running.thread.is_finished()) {
        if started.elapsed() > QUIT {
            log(Level::Warning, "An engine did not stop in time.");
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Runs engines, one after the other, until the feed is dropped.
fn keep_running(want: &Want, latest: &Arc<Mutex<Latest>>, requests: &Receiver<Request>) {
    let mut pause = Duration::ZERO;
    loop {
        match requests.recv_timeout(pause) {
            Ok(Request::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(Request::ConfirmSafe) | Err(RecvTimeoutError::Timeout) => {}
        }
        let run = AssertUnwindSafe(|| run_engine(want, latest, requests));
        match panic::catch_unwind(run).unwrap_or(Err(Status::Broken)) {
            Ok(()) => return,
            Err(problem) => {
                // On Linux this means that the user closed the desktop's dialog. Trying again
                // would open it again.
                let refused = problem == Status::NoCapture(CaptureError::PermissionNeeded);
                pause = if refused && cfg!(target_os = "linux") {
                    Duration::MAX
                } else {
                    RETRY
                };
                lock(latest).fail(problem);
            }
        }
    }
}

/// Runs one engine. Returns when the feed is dropped, or with the reason it can't go on.
fn run_engine(
    want: &Want,
    latest: &Arc<Mutex<Latest>>,
    requests: &Receiver<Request>,
) -> Result<(), Status> {
    let mut config = load(want)?;
    let sink = {
        let latest = latest.clone();
        move |output| {
            lock(&latest).accept(output, Instant::now());
            true
        }
    };
    let engine = Engine::start(config.clone(), want.display.clone(), Box::new(sink))
        .map_err(why_not_started)?;
    lock(latest).expect_frames(&config, Instant::now());
    log(
        Level::Normal,
        &format!(
            "Protecting {}, {} ms behind.",
            engine.display().name,
            config.delay_ms
        ),
    );

    loop {
        match requests.recv_timeout(RELOAD) {
            Ok(Request::ConfirmSafe) => engine.confirm_safe(),
            Ok(Request::Stop) | Err(RecvTimeoutError::Disconnected) => {
                drop(engine);
                log(Level::Normal, "Stopped.");
                return Ok(());
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if let Some(problem) = lock(latest).ended(Instant::now()) {
            return Err(problem);
        }
        let new = load(want)?;
        if new != config {
            engine.set_config(new.clone()).map_err(why_not_started)?;
            lock(latest).expect_frames(&new, Instant::now());
            log(Level::Normal, "The settings changed and were loaded again.");
            config = new;
        }
    }
}

/// The shared settings, with the source's own delay.
fn load(want: &Want) -> Result<Config, Status> {
    let mut config = Config::load().map_err(|e| {
        let outdated = e.kind() == io::ErrorKind::InvalidData;
        let hint = if outdated {
            "This plugin may need an update. "
        } else {
            ""
        };
        Status::Settings(format!("{hint}{e}"))
    })?;
    config.delay_ms = want.delay_ms;
    Ok(config)
}

fn why_not_started(error: StartError) -> Status {
    match error {
        StartError::Capture(e) => Status::NoCapture(e),
        StartError::Read(e) => Status::NoText(e),
    }
}

/// What the engine sent last.
struct Latest {
    frame: Option<Arc<Frame>>,
    arrived: Instant,
    /// How long the frame may stay on screen without a newer one.
    patience: Duration,
    status: Status,
    unchecked: Option<Instant>,
    /// When the first frame came, until one was checked.
    starting: Option<Instant>,
    has_checked: bool,
}

impl Latest {
    fn new(now: Instant) -> Self {
        Self {
            frame: None,
            arrived: now,
            patience: PATIENCE,
            status: Status::Starting,
            unchecked: None,
            starting: None,
            has_checked: false,
        }
    }

    fn expect_frames(&mut self, config: &Config, now: Instant) {
        self.arrived = now;
        // A few frames may be late or lost.
        self.patience = PATIENCE.max(Duration::from_secs(4) / config.fps.max(1));
        (self.starting, self.has_checked) = (None, false);
    }

    fn accept(&mut self, output: Output, now: Instant) {
        self.arrived = now;
        self.has_checked |= matches!(output.state, State::Protected { .. });
        self.status = match output.state {
            State::Stopped(error) => return self.fail(Status::NoCapture(error)),
            State::Starting { .. } => Status::Starting,
            State::Covered(Why::Unchecked)
                if !self.has_checked
                    && now.saturating_duration_since(*self.starting.get_or_insert(now))
                        < START_UP =>
            {
                Status::Starting
            }
            State::Covered(Why::Unchecked) => {
                self.unchecked = Some(now);
                Status::Unchecked
            }
            State::Covered(Why::CannotRead(error)) => Status::NoText(error),
            State::Covered(Why::WaitingForUser { clear }) => Status::WaitingForUser { clear },
            State::Protected { .. }
                if self
                    .unchecked
                    .is_some_and(|at| now.saturating_duration_since(at) < REMEMBER_UNCHECKED) =>
            {
                Status::Unchecked
            }
            State::Protected { covers } => Status::Working {
                whole_windows: covers
                    .iter()
                    .any(|c| matches!(c.reason, CoverReason::Window(_))),
            },
        };
        self.frame = Some(Arc::new(output.frame));
    }

    fn fail(&mut self, problem: Status) {
        self.frame = None;
        self.status = problem;
    }

    fn picture(&self, now: Instant) -> Option<Arc<Frame>> {
        let fresh = now.saturating_duration_since(self.arrived) <= self.patience;
        self.frame.clone().filter(|_| fresh)
    }

    /// Why the engine has to be replaced, if it has.
    fn ended(&self, now: Instant) -> Option<Status> {
        if let Status::NoCapture(_) = self.status {
            return Some(self.status.clone());
        }
        (now.saturating_duration_since(self.arrived) > STUCK).then_some(Status::Silent)
    }
}

/// A panic elsewhere must not stop the picture from being covered, so poisoning is ignored.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use pii_guard_core::Rect;

    use super::*;

    fn output(state: State) -> Output {
        let frame = Frame {
            captured: Instant::now(),
            width: 1,
            height: 1,
            desktop: Rect::new(0.0, 0.0, 1.0, 1.0),
            pixels: vec![0; 4],
        };
        Output {
            frame,
            state,
            windows: Vec::new(),
        }
    }

    fn checked() -> Output {
        output(State::Protected { covers: Vec::new() })
    }

    #[test]
    fn a_frame_is_only_shown_while_newer_ones_keep_coming() {
        let start = Instant::now();
        let mut latest = Latest::new(start);
        assert!(latest.picture(start).is_none());

        latest.accept(checked(), start);
        assert!(latest.picture(start + Duration::from_millis(500)).is_some());
        assert!(latest.picture(start + Duration::from_millis(501)).is_none());
    }

    #[test]
    fn a_low_frame_rate_does_not_cover_the_picture_between_frames() {
        let start = Instant::now();
        let mut latest = Latest::new(start);
        let config = Config {
            fps: 5,
            ..Config::default()
        };
        latest.expect_frames(&config, start);

        // Four frames of 200 ms each.
        latest.accept(checked(), start);
        assert!(latest.picture(start + Duration::from_millis(800)).is_some());
        assert!(latest.picture(start + Duration::from_millis(801)).is_none());
    }

    #[test]
    fn a_longer_delay_is_only_suggested_after_the_start() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let unchecked = || output(State::Covered(Why::Unchecked));
        let mut latest = Latest::new(start);

        latest.accept(unchecked(), at(0));
        assert!(latest.status == Status::Starting);
        latest.accept(checked(), at(300));
        latest.accept(unchecked(), at(600));
        assert!(latest.status == Status::Unchecked);

        // A computer that is too slow for the delay never gets further.
        latest.expect_frames(&Config::default(), at(1_000));
        latest.accept(unchecked(), at(1_000));
        assert!(latest.status == Status::Starting);
        latest.accept(unchecked(), at(6_000));
        assert!(latest.status == Status::Unchecked);
    }

    #[test]
    fn nothing_is_shown_after_capture_ends() {
        let start = Instant::now();
        let mut latest = Latest::new(start);
        latest.accept(checked(), start);

        let error = CaptureError::DisplayNotFound;
        latest.accept(output(State::Stopped(error.clone())), start);

        assert!(latest.picture(start).is_none());
        assert!(latest.ended(start) == Some(Status::NoCapture(error)));
    }
}
