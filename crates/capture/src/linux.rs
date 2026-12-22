use std::{
    env,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use pii_guard_core::Frame;

use crate::{CaptureError, Display, FrameSink, Options};

#[path = "linux/scale.rs"]
mod scale;
#[cfg(feature = "wayland")]
#[path = "linux/wayland.rs"]
mod wayland;
#[cfg(not(feature = "wayland"))]
#[path = "linux/no_wayland.rs"]
mod wayland;
#[path = "linux/x11.rs"]
mod x11;

/// Somewhere frames come from. It stays on the thread that opened it.
trait Source {
    fn display(&self) -> &Display;

    /// Lets time pass, and handles what the system sends meanwhile. May return early.
    fn wait(&mut self, time: Duration);

    /// The newest picture, or `None` while there hasn't been one. An error means there won't be
    /// another one.
    fn frame(&mut self) -> Result<Option<Frame>, CaptureError>;
}

pub(crate) struct Capture {
    display: Display,
    /// Dropping it tells the thread to stop.
    running: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    /// On Wayland this waits until the user has answered the system's dialog, if it shows one.
    pub(crate) fn start(options: &Options, sink: FrameSink) -> Result<Self, CaptureError> {
        let (running, stopped) = mpsc::channel();
        let (opened, display) = mpsc::channel();
        let options = options.clone();
        let thread = thread::Builder::new()
            .name("capture".into())
            .spawn(move || {
                if on_wayland() {
                    run(
                        wayland::Source::open(&options),
                        &options,
                        &opened,
                        &stopped,
                        sink,
                    );
                } else {
                    run(
                        x11::Source::open(&options),
                        &options,
                        &opened,
                        &stopped,
                        sink,
                    );
                }
            })
            .map_err(|error| CaptureError::Failed(format!("no thread to run on: {error}")))?;
        let display = display
            .recv()
            .unwrap_or_else(|_| Err(CaptureError::Failed("it ended while starting".into())))?;
        Ok(Self {
            display,
            running: Some(running),
            thread: Some(thread),
        })
    }

    pub(crate) fn display(&self) -> &Display {
        &self.display
    }

    /// X11 has no way to leave windows out, and the Wayland portal only shares whole screens.
    pub(crate) fn leaves_out_own_windows(&self) -> bool {
        false
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.running = None;
        // The sink may drop the capture when it gets an error. It runs on the capture thread,
        // which can't wait for itself, and checks for the stop before it calls the sink again.
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

fn run(
    source: Result<impl Source, CaptureError>,
    options: &Options,
    opened: &Sender<Result<Display, CaptureError>>,
    stopped: &Receiver<()>,
    mut sink: FrameSink,
) {
    let mut source = match source {
        Ok(source) => source,
        Err(error) => {
            let _ = opened.send(Err(error));
            return;
        }
    };
    let _ = opened.send(Ok(source.display().clone()));

    let interval = Duration::from_secs(1) / options.fps.max(1);
    let mut due = Instant::now();
    loop {
        loop {
            let left = due.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            source.wait(left);
        }
        let frame = source.frame().transpose();
        if stopped.try_recv() == Err(TryRecvError::Disconnected) {
            return;
        }
        if let Some(frame) = frame {
            let ended = frame.is_err();
            sink(frame);
            if ended {
                return;
            }
        }
        // After a delay, carry on from now instead of catching up in a burst.
        due = (due + interval).max(Instant::now());
    }
}

/// X11 programs run on Wayland too, but there they can't see the screen.
fn on_wayland() -> bool {
    env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
        || env::var_os("XDG_SESSION_TYPE").is_some_and(|kind| kind == "wayland")
}

pub(crate) fn displays() -> Result<Vec<Display>, CaptureError> {
    if on_wayland() {
        wayland::displays()
    } else {
        x11::displays()
    }
}

/// Always true: X11 has no such permission, and on Wayland starting a capture asks for it. When
/// this build can't capture Wayland, no permission would help, and the error says what does.
pub(crate) fn has_permission() -> bool {
    true
}

/// On Wayland, makes the next capture ask which screen to share instead of using the last one.
/// Does nothing when there is nothing to ask for.
pub(crate) fn request_permission() {
    if on_wayland() {
        wayland::forget_choice();
    }
}
