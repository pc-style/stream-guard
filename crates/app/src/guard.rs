//! Runs the engine for the window, and decides what happens to each frame it hands out.
//!
//! Starting the engine can take ten seconds and stopping it one, so a worker thread does both. The
//! window only ever takes a lock that nobody holds for long.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use eframe::egui;
use pii_guard_core::{Config, Cover, SeenWindow, paint_all};
use pii_guard_engine::{Display, Engine, Output, State, Why};

use crate::{
    picture::{Pictures, Shrinker, Wanted},
    recording::{Outcome, Recording},
    settings,
};

/// What the window shows. Replaced as a whole, so that its parts always belong together.
#[derive(Clone, PartialEq)]
pub struct View {
    pub status: Status,
    pub curtain: Curtain,
    pub pictures: Option<Pictures>,
    /// The windows on the shared display, front to back. Kept while a frame can't be checked, so
    /// that the list doesn't blink.
    pub windows: Vec<SeenWindow>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// With the reason, unless the user stopped it.
    Stopped(Option<String>),
    /// The engine is being set up.
    Preparing,
    /// The first frame is still being held back.
    Starting {
        seconds: u64,
    },
    Protected {
        covers: Vec<Cover>,
    },
    Covered(Why),
}

impl Status {
    pub fn is_running(&self) -> bool {
        !matches!(self, Self::Stopped(_))
    }
}

/// Whether the user has covered everything.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Curtain {
    Open,
    Closed,
    /// Open, but the picture is still at a time when it was closed.
    Opening {
        seconds: u64,
    },
}

/// Something to tell the user once.
#[derive(Clone, PartialEq)]
pub enum Notice {
    Saved,
    Problem(String),
}

pub struct Guard {
    shared: Arc<Shared>,
    commands: Sender<Command>,
}

enum Command {
    Start { run: u64, display: Option<String> },
    Stop,
    Settings(Config),
    ConfirmSafe,
}

struct Shared {
    ctx: egui::Context,
    live: Mutex<Live>,
}

struct Live {
    /// Goes up whenever the user starts or stops. Whatever an earlier run still sends is ignored.
    run: u64,
    view: View,
    /// Frames captured before this stay covered, and all of them while it is `None`. Uncovering
    /// is only meant for what is on the screen now, but the next frames are from before that.
    clear_from: Option<Instant>,
    /// When the picture on show was captured.
    shown: Option<Instant>,
    /// Known once the engine has started.
    display: Option<Display>,
    wanted: Option<Wanted>,
    own_window: Option<u64>,
    recording: Option<(u64, Recording)>,
    recordings: u64,
    /// Videos that are being completed.
    finishing: Vec<JoinHandle<()>>,
    notice: Option<Notice>,
}

impl Live {
    fn hides(&self, captured: Instant) -> bool {
        self.clear_from.is_none_or(|from| captured < from)
    }

    fn curtain(&self) -> Curtain {
        match (self.clear_from, self.shown) {
            (None, _) => Curtain::Closed,
            (Some(from), Some(shown)) if shown < from => Curtain::Opening {
                seconds: whole_seconds(from - shown),
            },
            _ => Curtain::Open,
        }
    }

    fn finish_recording(&mut self) {
        self.finishing.retain(|thread| !thread.is_finished());
        if let Some((_, recording)) = self.recording.take() {
            self.finishing.push(recording.finish());
        }
    }

    /// Forgets everything about the run so far.
    fn begin(&mut self, status: Status) {
        self.run += 1;
        self.shown = None;
        self.display = None;
        self.view = View {
            status,
            curtain: self.curtain(),
            pictures: None,
            windows: Vec::new(),
        };
    }
}

impl Guard {
    /// Fails when the system has no room for another thread.
    pub fn new(ctx: egui::Context) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            ctx,
            live: Mutex::new(Live {
                run: 0,
                view: View {
                    status: Status::Stopped(None),
                    curtain: Curtain::Open,
                    pictures: None,
                    windows: Vec::new(),
                },
                clear_from: Some(Instant::now()),
                shown: None,
                display: None,
                wanted: None,
                own_window: None,
                recording: None,
                recordings: 0,
                finishing: Vec::new(),
                notice: None,
            }),
        });
        let (commands, waiting) = mpsc::channel();
        thread::Builder::new().name("engine".into()).spawn({
            let shared = shared.clone();
            move || work(&shared, waiting)
        })?;
        Ok(Self { shared, commands })
    }

    pub fn view(&self) -> View {
        self.shared.lock().view.clone()
    }

    /// The display that is protected now.
    pub fn display(&self) -> Option<Display> {
        self.shared.lock().display.clone()
    }

    pub fn start(&self, display: Option<String>) {
        let mut live = self.shared.lock();
        live.clear_from = Some(Instant::now());
        live.notice = None;
        self.send_start(live, display);
    }

    /// Goes on with another display. A recording continues, and what was covered stays covered.
    pub fn switch(&self, display: Option<String>) {
        self.send_start(self.shared.lock(), display);
    }

    fn send_start(&self, mut live: MutexGuard<'_, Live>, display: Option<String>) {
        live.begin(Status::Preparing);
        self.send(Command::Start {
            run: live.run,
            display,
        });
    }

    pub fn stop(&self) {
        let mut live = self.shared.lock();
        live.begin(Status::Stopped(None));
        live.finish_recording();
        self.send(Command::Stop);
    }

    /// Covers everything from the next frame on. That frame was captured one delay ago, so the
    /// last seconds before the click stay hidden too.
    pub fn cover(&self) {
        let mut live = self.shared.lock();
        live.clear_from = None;
        live.view.curtain = Curtain::Closed;
    }

    pub fn uncover(&self) {
        let mut live = self.shared.lock();
        live.clear_from = Some(Instant::now());
        live.view.curtain = live.curtain();
    }

    /// The user says that no private text is left on the screen.
    pub fn confirm_safe(&self) {
        self.send(Command::ConfirmSafe);
    }

    /// Takes new settings, also on other threads.
    pub fn settings_sink(&self) -> impl Fn(Config) + Send + 'static {
        let commands = self.commands.clone();
        move |config| {
            let _ = commands.send(Command::Settings(config));
        }
    }

    fn send(&self, command: Command) {
        // Only fails when the worker is gone, and with it the engine.
        let _ = self.commands.send(command);
    }

    pub fn want(&self, wanted: Wanted, own_window: Option<u64>) {
        let mut live = self.shared.lock();
        live.wanted = Some(wanted);
        live.own_window = own_window;
    }

    pub fn record(&self, fps: u32) {
        let mut live = self.shared.lock();
        if live.recording.is_some() || !live.view.status.is_running() {
            return;
        }
        live.recordings += 1;
        let number = live.recordings;
        let shared = self.shared.clone();
        match Recording::start(fps, move |outcome| shared.recorded(number, outcome)) {
            Ok(recording) => {
                live.recording = Some((number, recording));
                live.notice = None;
            }
            Err(problem) => live.notice = Some(Notice::Problem(problem)),
        }
    }

    pub fn finish_recording(&self) {
        self.shared.lock().finish_recording();
    }

    /// How long the current video is.
    pub fn recorded(&self) -> Option<Duration> {
        let live = self.shared.lock();
        live.recording.as_ref().map(|(_, r)| r.length())
    }

    pub fn notice(&self) -> Option<Notice> {
        self.shared.lock().notice.clone()
    }

    pub fn forget_notice(&self) {
        self.shared.lock().notice = None;
    }

    /// Stops, and waits until the video is complete.
    pub fn close(&self) {
        self.stop();
        let finishing = std::mem::take(&mut self.shared.lock().finishing);
        for thread in finishing {
            let _ = thread.join();
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Live> {
        // Whatever panicked, showing the last state is no worse than showing none.
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Called with every frame, on a thread of the engine. Returns whether the user may see it.
    fn show(&self, run: u64, shrinker: &mut Shrinker, mut output: Output) -> bool {
        let (hidden, wanted, own_window) = {
            let live = self.lock();
            if live.run != run {
                return false;
            }
            let hidden = live.hides(output.frame.captured);
            (hidden, live.wanted, live.own_window)
        };
        if hidden {
            paint_all(&mut output.frame);
        }
        let frame = Arc::new(output.frame);
        let shows_windows = !hidden && matches!(output.state, State::Protected { .. });
        let own_window = own_window.filter(|_| shows_windows);
        let pictures = wanted
            .and_then(|wanted| shrinker.pictures(&frame, &output.windows, own_window, &wanted));

        let mut live = self.lock();
        // The user may have stopped or covered everything since. The next frame knows.
        if live.run != run || live.hides(frame.captured) && !hidden {
            return false;
        }
        let is_filler = matches!(output.state, State::Starting { .. });
        if let Some((_, recording)) = &mut live.recording {
            recording.add(&frame, is_filler);
        }
        live.shown = Some(frame.captured);
        let status = match output.state {
            State::Starting { ready_in } => Status::Starting {
                seconds: whole_seconds(ready_in),
            },
            State::Protected { covers } => Status::Protected { covers },
            State::Covered(why) => Status::Covered(why),
            State::Stopped(reason) => {
                self.end(live, reason.to_string());
                return false;
            }
        };
        let is_checked = matches!(
            status,
            Status::Protected { .. } | Status::Covered(Why::WaitingForUser { .. })
        );
        let view = View {
            windows: if is_checked {
                output.windows
            } else {
                live.view.windows.clone()
            },
            status,
            curtain: live.curtain(),
            pictures,
        };
        if view != live.view {
            live.view = view;
            drop(live);
            self.ctx.request_repaint();
        }
        !hidden
    }

    /// Protection has ended by itself.
    fn end(&self, mut live: MutexGuard<'_, Live>, reason: String) {
        live.begin(Status::Stopped(Some(reason.replace('\'', "’"))));
        live.finish_recording();
        drop(live);
        self.ctx.request_repaint();
    }

    fn end_run(&self, run: u64, reason: String) {
        let live = self.lock();
        if live.run == run {
            self.end(live, reason);
        }
    }

    /// A video is complete, or could not go on.
    fn recorded(&self, number: u64, outcome: Outcome) {
        let mut live = self.lock();
        live.recording.take_if(|(current, _)| *current == number);
        live.notice = Some(match outcome {
            Ok(_) => Notice::Saved,
            Err(problem) => Notice::Problem(problem),
        });
        drop(live);
        self.ctx.request_repaint();
    }
}

/// The engine's sink. Reports it when the engine lets go of it without a last word, as after a
/// panic.
struct Sink {
    shared: Arc<Shared>,
    run: u64,
    shrinker: Shrinker,
    /// A failed start has its own reason, and then there was no output.
    used: bool,
}

impl Sink {
    fn show(&mut self, output: Output) -> bool {
        self.used = true;
        self.shared.show(self.run, &mut self.shrinker, output)
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        if self.used {
            let reason = "Protection ended without a reason. Please report it.";
            self.shared.end_run(self.run, reason.into());
        }
    }
}

fn work(shared: &Arc<Shared>, waiting: Receiver<Command>) {
    let mut engine: Option<Engine> = None;
    for command in waiting {
        match command {
            Command::Start { run, display } => {
                // Some systems allow only one capture of a display.
                engine = None;
                if shared.lock().run != run {
                    continue;
                }
                engine = match start(shared, run, display) {
                    Ok(started) => Some(started),
                    Err(reason) => {
                        shared.end_run(run, reason);
                        None
                    }
                };
            }
            Command::Stop => engine = None,
            Command::Settings(config) => {
                if let Some(engine) = &engine {
                    // When this fails, the engine stops and says why with its last frame.
                    let _ = engine.set_config(config);
                }
            }
            Command::ConfirmSafe => {
                if let Some(engine) = &engine {
                    engine.confirm_safe();
                }
            }
        }
    }
}

fn start(shared: &Arc<Shared>, run: u64, display: Option<String>) -> Result<Engine, String> {
    // The page with the settings has the whole message, and room for it.
    let config = settings::load().map_err(|_| "Your settings can’t be read")?;
    let mut sink = Sink {
        shared: shared.clone(),
        run,
        shrinker: Shrinker::default(),
        used: false,
    };
    let sink = move |output: Output| sink.show(output);
    let engine = Engine::start(config, display, Box::new(sink)).map_err(|e| e.to_string())?;
    let mut live = shared.lock();
    if live.run == run {
        live.display = Some(engine.display().clone());
    }
    Ok(engine)
}

/// Rounded up, so that nothing is ever ready "in 0 seconds".
fn whole_seconds(time: Duration) -> u64 {
    time.as_secs_f64().ceil().max(1.0) as u64
}
