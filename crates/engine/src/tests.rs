use std::{
    collections::BTreeSet,
    ops::Range,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use pii_guard_capture::FrameSink;
use pii_guard_core::{
    Content, Cover, CoverReason, CoverSet, Detector, Kind, OnSecret, ReadRequest, Reading, Rect,
    Run, RunId, Scanner, TextReader, Timeline, Unreadable, Verdict, WindowReading,
};

use super::*;

/// Long enough for a busy machine. Only a failing test waits this long.
const PATIENCE: Duration = Duration::from_secs(20);

/// What every pixel of the made-up screen looks like. The covers' colour has none of these bytes.
const SCREEN: [u8; 4] = [1, 2, 3, 4];

const DESKTOP: Rect = Rect::new(0.0, 0.0, 200.0, 100.0);

/// How wide the made-up font is.
const CHARACTER: f64 = 4.0;

/// The address takes up x 46 to 110 and y 10 to 20, because the text starts at x 10, y 10.
const SECRET: &str = "Write to jane@example.com today";
const HARMLESS: &str = "Nothing to see here";

/// Pixels in the middle of the address, in the word before it, and far below it.
const ON_SECRET: (u32, u32) = (78, 15);
const BESIDE_SECRET: (u32, u32) = (20, 15);
const BELOW_SECRET: (u32, u32) = (78, 80);

enum Answer {
    Read(Reading),
    Fail(ReadError),
    Panic,
}

/// Answers each request with what the test sends, and hangs until it does.
struct ScriptedReader {
    asked: Sender<ReadRequest>,
    answers: Arc<Mutex<Receiver<Answer>>>,
    runs: Vec<Run>,
    /// How many milliseconds it takes to locate something.
    slowness: Arc<AtomicU64>,
}

impl TextReader for ScriptedReader {
    fn read(&mut self, request: &ReadRequest) -> Result<Reading, ReadError> {
        let _ = self.asked.send(request.clone());
        let answer = self.answers.lock().unwrap().recv();
        match answer {
            Ok(Answer::Read(reading)) => {
                self.runs = (reading.windows.iter())
                    .filter_map(|w| match &w.content {
                        Content::Text(runs) => Some(runs.clone()),
                        Content::Unreadable(_) => None,
                    })
                    .flatten()
                    .collect();
                Ok(reading)
            }
            Ok(Answer::Fail(error)) => Err(error),
            // Not `panic!`, which would fill the test's output with a backtrace.
            Ok(Answer::Panic) => std::panic::resume_unwind(Box::new("scripted")),
            Err(_) => Err(ReadError::Unavailable("the test is over".into())),
        }
    }

    fn locate(&mut self, run: RunId, range: Range<usize>) -> Option<Vec<Rect>> {
        thread::sleep(Duration::from_millis(self.slowness.load(SeqCst)));
        let frame = self.runs.iter().find(|r| r.id == run)?.frame;
        Some(vec![Rect::new(
            frame.x + range.start as f64 * CHARACTER,
            frame.y,
            range.len() as f64 * CHARACTER,
            frame.h,
        )])
    }
}

/// Stands in for a capture. The test sends the frames, through `Rig::capture`.
struct FakeCapture {
    display: Display,
    running: Arc<AtomicBool>,
}

impl FrameSource for FakeCapture {
    fn display(&self) -> &Display {
        &self.display
    }

    fn leaves_out_own_windows(&self) -> bool {
        true
    }
}

impl Drop for FakeCapture {
    fn drop(&mut self) {
        self.running.store(false, SeqCst);
    }
}

/// An engine whose screen and text come from the test. Times are milliseconds since a moment
/// long past, so every frame's delay is over when it is sent.
///
/// Readings are a second apart with frames halfway, because the timeline wants some time between
/// a frame and the readings that check it.
struct Rig {
    // Dropped first, while the reader still hangs.
    engine: Option<Engine>,
    capture: Arc<Mutex<Option<FrameSink>>>,
    capture_fails: Arc<AtomicBool>,
    slowness: Arc<AtomicU64>,
    asked: Receiver<ReadRequest>,
    answers: Sender<Answer>,
    outputs: Receiver<Output>,
    zero: Instant,
}

impl Rig {
    fn new(config: Config) -> Self {
        let (sender, outputs) = mpsc::channel();
        let sink = move |output| {
            let _ = sender.send(output);
            true
        };
        Self {
            outputs,
            ..Self::with_sink(config, Box::new(sink))
        }
    }

    /// `outputs` stays empty.
    fn with_sink(config: Config, sink: OutputSink) -> Self {
        let (ask, asked) = mpsc::channel();
        let (answers, script) = mpsc::channel();
        let script = Arc::new(Mutex::new(script));
        let slowness = Arc::new(AtomicU64::new(0));
        let slow = slowness.clone();
        let make_reader = move || {
            Ok(Box::new(ScriptedReader {
                asked: ask.clone(),
                answers: script.clone(),
                runs: Vec::new(),
                slowness: slow.clone(),
            }) as Box<dyn TextReader>)
        };

        let capture = Arc::new(Mutex::new(None));
        let capture_fails = Arc::new(AtomicBool::new(false));
        let (current, fails) = (capture.clone(), capture_fails.clone());
        let running = Arc::new(AtomicBool::new(false));
        let start_capture = move |_: &Options, frames: FrameSink| {
            if fails.load(SeqCst) {
                return Err(CaptureError::DisplayNotFound);
            }
            assert!(!running.swap(true, SeqCst), "two captures at once");
            *current.lock().unwrap() = Some(frames);
            Ok(Box::new(FakeCapture {
                display: Display {
                    id: "example".into(),
                    name: "Example".into(),
                    desktop: DESKTOP,
                },
                running: running.clone(),
            }) as Box<dyn FrameSource>)
        };

        let engine = Engine::start_with(
            config,
            None,
            Box::new(make_reader),
            Box::new(start_capture),
            sink,
        );
        Self {
            engine: Some(engine.unwrap()),
            capture,
            capture_fails,
            slowness,
            asked,
            answers,
            outputs: mpsc::channel().1,
            zero: Instant::now() - Duration::from_secs(60),
        }
    }

    fn engine(&self) -> &Engine {
        self.engine.as_ref().unwrap()
    }

    fn at(&self, ms: u64) -> Instant {
        self.zero + Duration::from_millis(ms)
    }

    fn send(&self, frame: Result<Frame, CaptureError>) {
        self.capture.lock().unwrap().as_mut().unwrap()(frame);
    }

    /// Sends a frame of the whole screen captured at `captured`.
    fn send_frame(&self, captured: Instant) {
        self.send(Ok(picture(captured, DESKTOP)));
    }

    /// The next output, after checking what must hold for all of them.
    fn output(&self) -> Output {
        let output = self.outputs.recv_timeout(PATIENCE).expect("no output");
        if !matches!(output.state, State::Protected { .. }) {
            assert!(
                is_covered(&output.frame),
                "shows the screen: {:?}",
                output.state
            );
        }
        output
    }

    /// Sends a frame and returns it as it came out.
    fn frame(&self, ms: u64) -> Output {
        self.send_frame(self.at(ms));
        let output = self.output();
        assert_eq!(output.frame.captured, self.at(ms));
        output
    }

    /// Waits until the reader is asked for the next reading, so the one before is in use.
    fn wait_until_asked(&self) -> ReadRequest {
        self.asked.recv_timeout(PATIENCE).expect("no request")
    }

    /// Lets the reader find one window that shows `content`.
    fn answer(&self, time: Range<u64>, rect: Rect, content: Content) {
        let reading = Reading {
            started: self.at(time.start),
            finished: self.at(time.end),
            windows: vec![WindowReading {
                id: 1,
                app: "Example".into(),
                frame: rect,
                solid: vec![rect],
                is_desktop: false,
                content,
            }],
        };
        self.answers.send(Answer::Read(reading)).unwrap();
    }

    /// Reads a window that fills the screen and shows `text`, and waits until that is in use.
    fn read(&self, time: Range<u64>, text: &str) {
        let run = Run {
            id: RunId(0),
            text: text.into(),
            frame: Rect::new(10.0, 10.0, text.len() as f64 * CHARACTER, 10.0),
            password: false,
            label: None,
            element: None,
        };
        self.answer(time, DESKTOP, Content::Text(vec![run]));
        self.wait_until_asked();
    }

    /// Sends the first frame, which nothing has checked, so that reading begins.
    fn begin(self) -> Self {
        assert_eq!(self.frame(0).state, State::Covered(Why::Unchecked));
        self.wait_until_asked();
        self
    }
}

fn config() -> Config {
    Config {
        delay_ms: 2000,
        ..Config::default()
    }
}

fn cover_picture() -> Config {
    Config {
        on_secret: OnSecret::CoverPicture,
        ..config()
    }
}

fn picture(captured: Instant, desktop: Rect) -> Frame {
    let (width, height) = (desktop.w as u32, desktop.h as u32);
    Frame {
        captured,
        width,
        height,
        desktop,
        pixels: SCREEN.repeat((width * height) as usize),
    }
}

fn is_covered(frame: &Frame) -> bool {
    assert_eq!(
        frame.pixels.len(),
        (frame.width * frame.height * 4) as usize
    );
    !frame.pixels.is_empty() && !frame.pixels.iter().any(|byte| SCREEN.contains(byte))
}

fn shows(frame: &Frame, (x, y): (u32, u32)) -> bool {
    let start = ((y * frame.width + x) * 4) as usize;
    frame.pixels[start..start + 4] == SCREEN
}

#[track_caller]
fn assert_only_secret_covered(output: &Output) {
    let State::Protected { covers } = &output.state else {
        panic!("not checked: {:?}", output.state);
    };
    assert!(
        covers
            .iter()
            .all(|c| c.reason == CoverReason::Secret(Kind::Email))
    );
    assert!(!shows(&output.frame, ON_SECRET));
    assert!(shows(&output.frame, BESIDE_SECRET));
    assert!(shows(&output.frame, BELOW_SECRET));
}

#[track_caller]
fn assert_nothing_covered(output: &Output) {
    assert_eq!(output.state, State::Protected { covers: Vec::new() });
    assert!(output.frame.pixels.chunks(4).all(|pixel| pixel == SCREEN));
}

#[test]
fn covers_a_secret_and_shows_the_rest() {
    let rig = Rig::new(config()).begin();
    rig.read(100..200, SECRET);
    rig.read(1100..1200, SECRET);
    assert_only_secret_covered(&rig.frame(500));
}

/// What shows during a pause and is gone again after it is never found.
#[test]
fn an_answer_from_before_the_reading_makes_the_pause_no_longer() {
    let rig = Rig::new(config()).begin();
    let pauses = (1..=5).map(|i| {
        let asked = Instant::now();
        rig.read(i * 1000..i * 1000 + 900, SECRET);
        asked.elapsed()
    });
    // The least of them, because the computer may be busy.
    assert!(pauses.min() < Some(reading::longest_pause(Duration::from_secs(2)) / 2));
}

/// By the time a secret has been located, it may have moved from where earlier frames show it.
#[test]
fn a_reading_lasts_until_its_secrets_are_located() {
    let rig = Rig::new(config()).begin();
    rig.slowness.store(300, SeqCst);
    rig.read(100..200, SECRET);
    rig.slowness.store(0, SeqCst);
    rig.read(1500..1600, SECRET);
    assert_eq!(rig.frame(450).state, State::Covered(Why::Unchecked));
    assert_only_secret_covered(&rig.frame(900));
}

/// Nobody asked where the other secrets are by then, and their elements may have moved.
#[test]
fn covers_the_window_when_locating_takes_too_long() {
    let text = format!("{SECRET} or joe@example.com");
    let rig = Rig::new(config()).begin();
    rig.read(100..200, &text);
    // More than half of the time a reading may take with this delay.
    rig.slowness.store(300, SeqCst);
    rig.read(1100..1200, &text);
    let output = rig.frame(650);
    for pixel in [ON_SECRET, BESIDE_SECRET, BELOW_SECRET] {
        assert!(!shows(&output.frame, pixel));
    }
}

/// The picture may have been taken a little after its capture time, when text that had just been
/// read had already moved.
#[test]
fn a_reading_that_is_only_just_late_enough_does_not_check_a_frame() {
    let rig = Rig::new(config()).begin();
    let mut timeline = Timeline::new();
    for time in [100..200, 1100..1200] {
        timeline.push(CoverSet {
            started: rig.at(time.start),
            asked: rig.at(time.start),
            finished: rig.at(time.end),
            windows: Vec::new(),
            covers: Vec::new(),
            out_of_view: Vec::new(),
            edited: Vec::new(),
            moved: Vec::new(),
            vague: Vec::new(),
        });
        rig.read(time, HARMLESS);
    }
    let checks = |ms: &u64| timeline.verdict(rig.at(*ms)) != Verdict::Unchecked;
    let last = (200..1100).rev().find(checks).unwrap();
    assert_eq!(rig.frame(last).state, State::Covered(Why::Unchecked));
    rig.read(2100..2200, HARMLESS);
    assert_nothing_covered(&rig.frame(last));
}

/// The worst case: a reading begins just too early to check a frame and takes as long as it may,
/// and so does the next.
#[test]
fn slow_readings_check_a_frame_before_its_delay_is_over() {
    for (delay_ms, expected) in [(1000, 221), (2000, 513), (10_000, 1000)] {
        let rig = Rig::new(Config {
            delay_ms,
            ..config()
        });
        rig.send_frame(rig.at(0));
        let budget = rig.wait_until_asked().budget;
        assert_eq!(budget.as_millis(), expected, "{delay_ms}");

        let delay = Duration::from_millis(delay_ms.into());
        let whole = budget * 3 / 2;
        let too_early = pipeline::EXPOSURE + Timeline::WAIT;
        let second = too_early + whole + reading::longest_pause(delay);
        assert!(second + whole <= delay, "{delay_ms}");
    }
}

/// The app's list of windows must be there even when nothing has to be covered.
#[test]
fn lists_the_windows_of_checked_frames() {
    let rig = Rig::new(config()).begin();
    rig.read(100..200, HARMLESS);
    let right_half = Rect::new(100.0, 0.0, 100.0, 100.0);
    rig.answer(
        1100..1200,
        right_half,
        Content::Unreadable(Unreadable::NoText),
    );
    rig.wait_until_asked();
    let window = |frame, unreadable| SeenWindow {
        id: 1,
        app: "Example".into(),
        frame,
        desktop: None,
        unreadable,
    };
    assert_eq!(rig.frame(400).windows, [window(DESKTOP, None)]);
    assert_eq!(
        rig.frame(800).windows,
        [window(right_half, Some(Unreadable::NoText))]
    );
    // Nothing has checked this one yet.
    assert_eq!(rig.frame(1500).windows, []);
}

#[test]
fn covers_everything_while_the_reader_hangs() {
    let rig = Rig::new(config()).begin();
    rig.read(100..200, HARMLESS);
    rig.read(1100..1200, HARMLESS);
    assert_nothing_covered(&rig.frame(650));
    // From here on, the reader doesn't answer.
    assert_eq!(rig.frame(1600).state, State::Covered(Why::Unchecked));
    assert_eq!(rig.frame(1700).state, State::Covered(Why::Unchecked));
}

/// What was on screen during a long gap is not known, also when reading works again.
#[test]
fn readings_far_apart_check_nothing_between_them() {
    let rig = Rig::new(config()).begin();
    rig.read(100..200, HARMLESS);
    rig.read(1700..1800, HARMLESS);
    assert_nothing_covered(&rig.frame(900));
    rig.read(4200..4300, HARMLESS);
    assert_eq!(rig.frame(3000).state, State::Covered(Why::Unchecked));
    // A single reading that took too long doesn't check what came after it either.
    rig.read(5000..7500, HARMLESS);
    rig.read(8500..8600, HARMLESS);
    assert_eq!(rig.frame(8000).state, State::Covered(Why::Unchecked));
    rig.read(9500..9600, HARMLESS);
    assert_nothing_covered(&rig.frame(9000));
}

fn recovers_after(answer: Answer, expected: impl Fn(&ReadError) -> bool) {
    let rig = Rig::new(config()).begin();
    rig.read(100..200, HARMLESS);
    rig.read(1100..1200, HARMLESS);
    assert_nothing_covered(&rig.frame(650));

    rig.answers.send(answer).unwrap();
    rig.wait_until_asked();
    match rig.frame(700).state {
        State::Covered(Why::CannotRead(error)) => assert!(expected(&error)),
        state => panic!("{state:?}"),
    }

    rig.read(2100..2200, HARMLESS);
    // The failed reading lies between this frame and the readings around it.
    assert_eq!(rig.frame(1600).state, State::Covered(Why::Unchecked));
    rig.read(3100..3200, HARMLESS);
    assert_nothing_covered(&rig.frame(2650));
}

#[test]
fn covers_everything_after_the_reader_fails() {
    recovers_after(Answer::Fail(ReadError::PermissionNeeded), |e| {
        *e == ReadError::PermissionNeeded
    });
}

#[test]
fn covers_everything_after_the_reader_panics() {
    recovers_after(Answer::Panic, |e| matches!(e, ReadError::Unavailable(_)));
}

#[test]
fn holds_frames_back_until_their_delay_is_over() {
    let delay = Duration::from_millis(400);
    let rig = Rig::new(Config {
        delay_ms: 400,
        ..config()
    });
    let captured = Instant::now();
    rig.send_frame(captured);
    let first = rig.output();
    match first.state {
        State::Starting { ready_in } => assert!(ready_in <= delay),
        // Only when this thread was held up for the whole delay.
        _ => assert!(captured.elapsed() >= delay),
    }
    assert!(first.frame.captured <= captured);
    while rig.output().frame.captured != captured {}
    assert!(captured.elapsed() >= delay);
}

#[test]
fn starting_is_covered_and_counts_down() {
    let rig = Rig::new(Config {
        delay_ms: 3_600_000,
        ..config()
    });
    // Captured a minute ago, so 59 of the 60 minutes are left.
    rig.send_frame(rig.at(0));
    let State::Starting { ready_in } = rig.output().state else {
        panic!("not starting");
    };
    let minutes = ready_in.as_secs_f64() / 60.0;
    assert!((58.0..=59.0).contains(&minutes), "{minutes}");
}

#[test]
fn new_settings_cover_everything_checked_with_the_old_ones() {
    let hide_nothing = Config {
        hide: BTreeSet::new(),
        ..config()
    };
    let rig = Rig::new(hide_nothing).begin();
    rig.read(100..200, SECRET);
    rig.read(1100..1200, SECRET);
    assert_nothing_covered(&rig.frame(650));

    // The reader is busy with a reading that began under the old settings.
    rig.engine().set_config(config()).unwrap();
    // The picture on show goes away without waiting for another frame.
    assert!(matches!(rig.output().state, State::Starting { .. }));
    assert_eq!(rig.frame(700).state, State::Covered(Why::Unchecked));
    rig.read(2100..2200, SECRET);
    rig.read(3100..3200, SECRET);
    assert_eq!(rig.frame(2650).state, State::Covered(Why::Unchecked));
    rig.read(4100..4200, SECRET);
    assert_only_secret_covered(&rig.frame(3500));
}

#[test]
fn new_capture_settings_replace_the_capture() {
    let rig = Rig::new(config()).begin();
    let mut old = rig.capture.lock().unwrap().take().unwrap();
    rig.engine()
        .set_config(Config {
            fps: 10,
            ..config()
        })
        .unwrap();
    assert!(matches!(rig.output().state, State::Starting { .. }));
    // Whatever the old capture still says is not about this one.
    old(Ok(picture(rig.at(100), DESKTOP)));
    old(Err(CaptureError::Failed("ended".into())));
    assert_eq!(rig.frame(200).state, State::Covered(Why::Unchecked));
}

#[test]
fn stops_when_capture_cannot_start_again() {
    let rig = Rig::new(config()).begin();
    rig.capture_fails.store(true, SeqCst);
    let error = CaptureError::DisplayNotFound;
    let new = Config {
        fps: 10,
        ..config()
    };
    assert_eq!(
        rig.engine().set_config(new),
        Err(StartError::Capture(error.clone()))
    );
    let mut output = rig.output();
    if matches!(output.state, State::Starting { .. }) {
        output = rig.output();
    }
    assert_eq!(output.state, State::Stopped(error));
    assert!(rig.outputs.recv_timeout(PATIENCE).is_err());
}

#[test]
fn covers_the_picture_until_the_user_says_it_is_safe() {
    let waiting = |clear| State::Covered(Why::WaitingForUser { clear });
    let rig = Rig::new(cover_picture()).begin();
    rig.read(100..200, HARMLESS);
    rig.read(1100..1200, HARMLESS);
    assert_nothing_covered(&rig.frame(650));

    rig.read(2100..2200, SECRET);
    assert_eq!(rig.frame(1650).state, waiting(false));
    // The secret is still on screen.
    rig.engine().confirm_safe();
    assert_eq!(rig.frame(1700).state, waiting(false));

    // It is gone from the screen, but not from the delay.
    rig.read(3100..3200, HARMLESS);
    rig.read(4100..4200, HARMLESS);
    assert_eq!(rig.frame(2650).state, waiting(false));
    rig.engine().confirm_safe();
    assert_eq!(rig.frame(2700).state, waiting(false));

    // Now it is, but it stays covered until the user says so.
    assert_eq!(rig.frame(3650).state, waiting(true));
    assert_eq!(rig.frame(3660).state, waiting(true));

    // A new secret on screen has not reached the viewers yet.
    rig.read(5100..5200, SECRET);
    rig.engine().confirm_safe();
    assert_eq!(rig.frame(3670).state, waiting(false));

    rig.read(6100..6200, HARMLESS);
    rig.read(7100..7200, HARMLESS);
    assert_eq!(rig.frame(6650).state, waiting(true));
    rig.engine().confirm_safe();
    assert_nothing_covered(&rig.frame(6660));
}

#[test]
fn does_not_accept_that_it_is_safe_while_the_reader_hangs() {
    let rig = Rig::new(Config {
        delay_ms: 30_000,
        ..cover_picture()
    })
    .begin();
    rig.read(100..200, SECRET);
    rig.read(1100..1200, HARMLESS);
    rig.read(2100..2200, HARMLESS);
    let waiting = |clear| State::Covered(Why::WaitingForUser { clear });
    assert_eq!(rig.frame(650).state, waiting(false));
    assert_eq!(rig.frame(1650).state, waiting(true));
    // This one stays in the delay, and no reading says what it shows.
    rig.send_frame(rig.at(50_000));
    rig.engine().confirm_safe();
    let state = rig.frame(1660).state;
    assert!(matches!(state, State::Covered(Why::WaitingForUser { .. })));
}

#[test]
fn other_settings_do_not_say_it_is_safe() {
    let rig = Rig::new(cover_picture()).begin();
    rig.read(100..200, SECRET);
    rig.read(1100..1200, SECRET);
    let state = rig.frame(650).state;
    assert!(matches!(state, State::Covered(Why::WaitingForUser { .. })));
    let phrases = vec!["blue heron".into()];
    rig.engine()
        .set_config(Config {
            phrases,
            ..cover_picture()
        })
        .unwrap();
    assert!(matches!(rig.output().state, State::Starting { .. }));
    for time in [2100..2200, 3100..3200, 4100..4200] {
        rig.read(time, HARMLESS);
    }
    assert_eq!(
        rig.frame(3650).state,
        State::Covered(Why::WaitingForUser { clear: true })
    );
}

#[test]
fn covers_an_unreadable_window_without_asking_the_user() {
    let rig = Rig::new(cover_picture()).begin();
    let right_half = Rect::new(100.0, 0.0, 100.0, 100.0);
    for time in [100..200, 1100..1200] {
        let content = Content::Unreadable(Unreadable::NoText);
        rig.answer(time, right_half, content);
        rig.wait_until_asked();
    }
    let output = rig.frame(650);
    assert!(matches!(output.state, State::Protected { .. }));
    assert!(!shows(&output.frame, (110, 50)));
    assert!(!shows(&output.frame, (199, 99)));
    assert!(shows(&output.frame, (90, 50)));
}

/// A secret moves from the top to the bottom, so everything in between is doubtful.
#[test]
fn a_later_frame_fills_doubtful_places_only_when_it_is_close() {
    let is_filled = |later: u64| {
        let zero = Instant::now();
        let at = |ms| zero + Duration::from_millis(ms);
        let mut pipeline = Pipeline::new(Config {
            delay_ms: 10_000,
            ..config()
        });
        for ms in [500, later] {
            pipeline.frame(picture(at(ms), DESKTOP), at(ms));
        }
        let rules = pipeline.rules;
        for (time, y) in [
            (0, 0.0),
            (1000, 80.0),
            (2000, 80.0),
            (3000, 80.0),
            (4000, 80.0),
        ] {
            let secret = Cover {
                rect: Rect::new(40.0, y, 60.0, 20.0),
                reason: CoverReason::Secret(Kind::Email),
                window: 1,
                app: "Example".into(),
                key: 1,
                element: None,
                anywhere: false,
            };
            let set = CoverSet {
                started: at(time),
                asked: at(time),
                finished: at(time + 10),
                windows: Vec::new(),
                covers: vec![secret],
                out_of_view: Vec::new(),
                edited: Vec::new(),
                moved: Vec::new(),
                vague: Vec::new(),
            };
            pipeline.reading(rules, set);
        }
        let next = pipeline.next(at(10_500)).unwrap();
        let output = next.paint(&mut Filler::default());
        assert_eq!(output.frame.captured, at(500));
        assert!(!shows(&output.frame, (60, 10)) && !shows(&output.frame, (60, 90)));
        shows(&output.frame, (60, 50))
    };
    assert!(is_filled(2000));
    assert!(!is_filled(2010));
}

/// Before and after a secret, two other lines are in its place, and each has a half of it.
#[test]
fn halves_of_two_lines_do_not_add_up_to_a_secret() {
    const ROOM: Rect = Rect::new(0.0, 0.0, 512.0, 288.0);
    const SECRET: &str = "12345678";
    const LETTER: usize = 16;
    let zero = Instant::now();
    let at = |ms| zero + Duration::from_millis(ms);
    let picture_of = |lines: &[(usize, &str)], ms| {
        let mut frame = picture(at(ms), ROOM);
        for (top, text) in lines {
            for (i, letter) in text.bytes().enumerate() {
                let shape = usize::from(letter) * 40_503;
                for (x, y) in (0..16).flat_map(|y| (0..12).map(move |x| (x, y))) {
                    if shape >> (y / 4 * 4 + x / 3) & 1 == 1 {
                        let pixel = (top + y) * ROOM.w as usize + 64 + i * LETTER + x;
                        frame.pixels[pixel * 4..][..4].fill(250);
                    }
                }
            }
        }
        frame
    };
    // How many of its letters show. Readings have it in its place from `noticed` until `gone`.
    let shown = |window: Rect, left_behind: &[(usize, &str)], noticed: u64, gone: u64| {
        let truth = picture_of(&[left_behind, &[(128, SECRET)]].concat(), 1200);
        let mut pipeline = Pipeline::new(config());
        let mut scanner = Scanner::new();
        let detector = Detector::new(&BTreeSet::from([Kind::Phrase]), &[SECRET.into()]);
        for frame in [
            picture_of(&[(32, SECRET), (128, "12340000")], 300),
            truth.clone(),
            picture_of(&[(224, SECRET), (128, "00005678")], 2100),
        ] {
            let captured = frame.captured;
            pipeline.frame(frame, captured);
        }
        for time in (0..3200).step_by(100) {
            let top = match time {
                _ if time < noticed => 32.0,
                _ if time < gone => 128.0,
                _ => 224.0,
            };
            let text = Rect::new(64.0, top, 128.0, 16.0);
            let run = Run {
                id: RunId(0),
                text: SECRET.into(),
                frame: text,
                password: false,
                label: None,
                element: None,
            };
            let reading = Reading {
                started: at(time),
                finished: at(time + 10),
                windows: vec![WindowReading {
                    id: 1,
                    app: "Example".into(),
                    frame: window,
                    solid: vec![window],
                    is_desktop: false,
                    content: Content::Text(vec![run]),
                }],
            };
            let set = scanner.scan(&reading, &detector, &mut |_, _| Some(vec![text]));
            assert_eq!(set.covers.len(), 1);
            pipeline.reading(pipeline.rules, set);
        }
        let mut filler = Filler::default();
        pipeline.next(at(2300)).unwrap().paint(&mut filler);
        let output = pipeline.next(at(3200)).unwrap().paint(&mut filler);
        assert_eq!(output.frame.captured, at(1200));
        let is_same = |i: &usize| {
            (128..144).all(|y| {
                let from = (y * ROOM.w as usize + 64 + i * LETTER) * 4;
                let letter = from..from + LETTER * 4;
                output.frame.pixels[letter.clone()] == truth.pixels[letter]
            })
        };
        (0..SECRET.len()).filter(is_same).count()
    };
    // A text can be as wide as its window, and its place is known all the same.
    for window in [ROOM, Rect::new(62.0, 0.0, 132.0, ROOM.h)] {
        // Something that looks like it is where it was, so its real place looks like an old one.
        assert_eq!(shown(window, &[(32, "12345679")], 1200, 1500), 0);
        // An app can be late to say that something has moved, and even later than with its text.
        assert_eq!(shown(window, &[], 1400, 1500), 0);
        assert_eq!(shown(window, &[], 1600, 1800), 0);
    }
}

/// As when the user of the app has it cover everything for a while.
#[test]
fn nothing_is_filled_with_a_picture_that_was_kept_back() {
    let is_filled = |may_see: bool| {
        let (sender, outputs) = mpsc::channel();
        let sink = move |output| {
            let _ = sender.send(output);
            may_see
        };
        let rig = Rig {
            outputs,
            ..Rig::with_sink(config(), Box::new(sink))
        };
        let rig = rig.begin();
        rig.read(100..200, HARMLESS);
        rig.read(1000..1100, HARMLESS);
        rig.read(2000..2100, SECRET);
        assert!(shows(&rig.frame(350).frame, BELOW_SECRET));
        // The secret can have come from anywhere below.
        let output = rig.frame(1500);
        assert!(!shows(&output.frame, ON_SECRET));
        shows(&output.frame, BELOW_SECRET)
    };
    assert!(is_filled(true));
    assert!(!is_filled(false));
}

#[test]
fn a_changed_display_needs_new_readings() {
    let rig = Rig::new(config()).begin();
    rig.read(100..200, HARMLESS);
    rig.read(1100..1200, HARMLESS);
    let wider = Rect::new(0.0, 0.0, 400.0, 100.0);
    let state = |ms| {
        rig.send(Ok(picture(rig.at(ms), wider)));
        rig.output().state
    };
    assert_eq!(state(650), State::Covered(Why::Unchecked));

    // The reader is busy with a reading of the old area, which says nothing about the new one.
    rig.answer(2100..2200, DESKTOP, Content::Text(Vec::new()));
    let request = rig.wait_until_asked();
    assert_eq!(request.display, wider);
    assert!(request.skip_own_windows);
    rig.read(3100..3200, HARMLESS);
    assert_eq!(state(2650), State::Covered(Why::Unchecked));
    rig.read(4100..4200, HARMLESS);
    assert_eq!(state(3650), State::Protected { covers: Vec::new() });
}

#[test]
fn a_slow_sink_gets_the_newest_frame_and_delays_no_reading() {
    let (sender, outputs) = mpsc::channel();
    let (resume, paused) = mpsc::channel::<()>();
    let sink = move |output| {
        let _ = sender.send(output);
        let _ = paused.recv();
        true
    };
    let rig = Rig {
        outputs,
        ..Rig::with_sink(config(), Box::new(sink))
    }
    .begin();

    // The sink doesn't return from its first call. These would wait for it if it held them up.
    for i in 1..=5 {
        rig.read(i * 1000..i * 1000 + 100, HARMLESS);
    }
    for ms in 3400..3600 {
        rig.send_frame(rig.at(ms));
    }
    resume.send(()).unwrap();
    let output = rig.output();
    assert_eq!(output.frame.captured, rig.at(3599));
    assert_nothing_covered(&output);
    drop(resume);
    assert!(
        rig.outputs
            .recv_timeout(Duration::from_millis(100))
            .is_err()
    );
}

#[test]
fn says_once_that_capture_has_ended() {
    let error = CaptureError::Failed("unplugged".into());
    for frames_before in [false, true] {
        let mut rig = Rig::new(config());
        if frames_before {
            rig = rig.begin();
        }
        rig.send(Err(error.clone()));
        let output = rig.output();
        assert_eq!(output.state, State::Stopped(error.clone()));
        assert_eq!((output.frame.width, output.frame.height), (200, 100));
        rig.send(Err(error.clone()));
        rig.send_frame(rig.at(100));
        // The engine is done with the sink.
        assert_eq!(
            rig.outputs.recv_timeout(PATIENCE).err(),
            Some(mpsc::RecvTimeoutError::Disconnected)
        );
        assert_eq!(
            rig.engine().set_config(cover_picture()),
            Err(StartError::Capture(error.clone()))
        );
    }
}

#[test]
fn dropping_waits_for_the_last_call_to_the_sink() {
    let (sender, entered) = mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let finished = calls.clone();
    let sink = move |_| {
        let _ = sender.send(());
        thread::sleep(Duration::from_millis(200));
        finished.fetch_add(1, SeqCst);
        true
    };
    let mut rig = Rig::with_sink(config(), Box::new(sink));
    rig.send_frame(rig.at(0));
    entered.recv_timeout(PATIENCE).unwrap();
    rig.engine = None;
    assert_eq!(calls.load(SeqCst), 1);
    rig.send_frame(rig.at(100));
    // Nothing is left that could call it.
    assert_eq!(
        entered.recv_timeout(PATIENCE),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

#[test]
fn can_be_dropped_inside_the_sink() {
    let (sender, entered) = mpsc::channel();
    let owner: Arc<Mutex<Option<Engine>>> = Arc::default();
    let in_sink = owner.clone();
    let sink = move |_| {
        drop(in_sink.lock().unwrap().take());
        let _ = sender.send(());
        true
    };
    let mut rig = Rig::with_sink(config(), Box::new(sink));
    *owner.lock().unwrap() = rig.engine.take();
    rig.send_frame(rig.at(0));
    entered.recv_timeout(PATIENCE).unwrap();
    assert!(owner.lock().unwrap().is_none());
    rig.send_frame(rig.at(100));
    assert_eq!(
        entered.recv_timeout(PATIENCE),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

#[test]
fn can_be_dropped_while_the_sink_waits_for_the_dropping_thread() {
    let (sender, entered) = mpsc::channel();
    let lock = Arc::new(Mutex::new(()));
    let in_sink = lock.clone();
    let sink = move |_| {
        let _ = sender.send(());
        drop(in_sink.lock());
        true
    };
    let mut rig = Rig::with_sink(config(), Box::new(sink));
    let held = lock.lock().unwrap();
    rig.send_frame(rig.at(0));
    entered.recv_timeout(PATIENCE).unwrap();
    rig.engine = None;
    rig.send_frame(rig.at(100));
    drop(held);
    assert_eq!(
        entered.recv_timeout(PATIENCE),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

#[test]
fn does_not_start_without_a_reader() {
    let engine = Engine::start_with(
        config(),
        None,
        Box::new(|| Err(ReadError::PermissionNeeded)),
        Box::new(|_, _| unreachable!("captures without a reader")),
        Box::new(|_| true),
    );
    assert_eq!(
        engine.err(),
        Some(StartError::Read(ReadError::PermissionNeeded))
    );
}
