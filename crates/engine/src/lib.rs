//! Runs capture, reading, detection and covering, and hands out protected frames.
//!
//! Three threads share one `Pipeline`: capture puts frames in, reading puts
//! covers in, and output takes protected frames out and calls the sink. None of them holds the
//! lock while it waits for another app or for the sink.

mod pipeline;
mod reading;
#[cfg(test)]
mod tests;

use std::{
    fmt,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        mpsc::{self, Receiver},
    },
    thread::{self, ThreadId},
    time::{Duration, Instant},
};

use pii_guard_capture::{Capture, FrameSink, Options};
use pii_guard_core::{Filler, TextReader};

pub use pii_guard_capture::{CaptureError, Display, displays};
pub use pii_guard_core::{
    Config, Cover, CoverReason, Frame, Kind, ReadError, Rect, SeenWindow, Unreadable,
};

use pipeline::{Next, Pipeline};

/// How long connecting to the system's accessibility interface may take.
const READER_START: Duration = Duration::from_secs(10);

/// How long dropping the engine waits for a call to the sink to return.
const LAST_CALL: Duration = Duration::from_secs(1);

/// Receives protected frames on an engine thread.
///
/// A slow sink gets fewer frames. It never delays the checks.
///
/// Returns whether viewers may see the picture. If not, no later one is filled with parts of it.
pub type OutputSink = Box<dyn FnMut(Output) -> bool + Send>;

/// A frame that is safe to show, and why it looks the way it does.
pub struct Output {
    /// Its capture time never goes backwards from one output to the next.
    pub frame: Frame,
    pub state: State,
    /// The windows in the reading this frame was checked with, front to back. Empty unless the
    /// frame is checked. Windows of this process are missing when capture leaves them out, and
    /// parts of the desktop when the system tells them apart.
    pub windows: Vec<SeenWindow>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// The delay buffer is filling, so there is nothing to show yet. The frame is covered.
    Starting { ready_in: Duration },
    /// The frame is checked. These parts of it are covered.
    Protected { covers: Vec<Cover> },
    /// The whole frame is covered.
    Covered(Why),
    /// Capture has ended. This is the last output, and its frame is covered.
    Stopped(CaptureError),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Why {
    /// No reading covers this frame's time.
    Unchecked,
    /// The screen's text can't be read at all.
    CannotRead(ReadError),
    /// A secret appeared, and the user chose to cover the whole picture until they say it is safe.
    /// `clear` is true once the screen has no secrets left.
    WaitingForUser { clear: bool },
}

/// A running engine, which stops when dropped.
///
/// It may be dropped anywhere, also inside the sink. Elsewhere, dropping waits for a call to the
/// sink that has already begun, and no other call follows. If that call waits for something the
/// dropping thread holds, such as a lock, dropping gives up after a second and the call ends
/// later.
pub struct Engine {
    shared: Arc<Shared>,
    display: Display,
    start_capture: StartCapture,
    /// `None` after it could not be started again.
    capture: Mutex<Option<Box<dyn FrameSource>>>,
    output_thread: ThreadId,
    /// Disconnected when the output thread is done.
    output_done: Mutex<Receiver<()>>,
}

impl Engine {
    pub fn start(
        config: Config,
        display_id: Option<String>,
        sink: OutputSink,
    ) -> Result<Self, StartError> {
        Self::start_with(
            config,
            display_id,
            Box::new(pii_guard_text::reader),
            Box::new(|options, sink| Ok(Box::new(Capture::start(options, sink)?))),
            sink,
        )
    }

    fn start_with(
        config: Config,
        display_id: Option<String>,
        make_reader: MakeReader,
        start_capture: StartCapture,
        sink: OutputSink,
    ) -> Result<Self, StartError> {
        let options = capture_options(&config, display_id);
        let shared = Arc::new(Shared {
            pipeline: Mutex::new(Pipeline::new(config)),
            changed: Condvar::new(),
        });
        let give_up = |error| {
            shared.stop();
            error
        };

        reading::start(shared.clone(), make_reader, READER_START)
            .map_err(|e| give_up(StartError::Read(e)))?;
        let capture = start_capture(&options, frame_sink(&shared, 0))
            .map_err(|e| give_up(StartError::Capture(e)))?;
        let display = capture.display().clone();
        {
            let mut pipeline = shared.lock();
            pipeline.leaves_out_own_windows = capture.leaves_out_own_windows();
            pipeline.set_display(&display);
        }

        let (done, output_done) = mpsc::channel();
        let output = thread::Builder::new()
            .name("pii-guard-output".into())
            .spawn({
                let shared = shared.clone();
                move || {
                    // Dropped after the sink, so nothing of the sink is left when it is gone.
                    let _done: mpsc::Sender<()> = done;
                    send_outputs(&shared, sink);
                }
            })
            .map_err(|e| give_up(StartError::Capture(CaptureError::Failed(e.to_string()))))?;

        Ok(Self {
            shared,
            display,
            start_capture,
            capture: Mutex::new(Some(capture)),
            output_thread: output.thread().id(),
            output_done: Mutex::new(output_done),
        })
    }

    pub fn display(&self) -> &Display {
        &self.display
    }

    /// Applies new settings. Frames captured before the change stay covered.
    ///
    /// When capture can't start again with them, the engine stops as if capture had ended.
    pub fn set_config(&self, config: Config) -> Result<(), StartError> {
        // Held throughout, so that two changes at once can't mix up their captures.
        let mut capture = ignore_poison(self.capture.lock());
        let restart = {
            let mut pipeline = self.shared.lock();
            if let Some(error) = &pipeline.ended {
                return Err(StartError::Capture(error.clone()));
            }
            if pipeline.config == config {
                return Ok(());
            }
            let options = capture_options(&config, Some(self.display.id.clone()));
            let old = &pipeline.config;
            let restart = (old.fps, old.max_height, old.cursor)
                != (config.fps, config.max_height, config.cursor);
            pipeline.set_config(config);
            restart.then(|| {
                pipeline.capture += 1;
                // Until the new capture says otherwise.
                pipeline.leaves_out_own_windows = false;
                (options, pipeline.capture)
            })
        };
        self.shared.changed.notify_all();
        let Some((options, id)) = restart else {
            return Ok(());
        };

        // The old one has to go first, because some systems allow only one capture of a display.
        // The pipeline must not be locked here: the old capture may be waiting to add a frame.
        *capture = None;
        match (self.start_capture)(&options, frame_sink(&self.shared, id)) {
            Ok(new) => {
                self.shared.lock().leaves_out_own_windows = new.leaves_out_own_windows();
                *capture = Some(new);
                Ok(())
            }
            Err(error) => {
                self.shared.lock().ended.get_or_insert(error.clone());
                self.shared.changed.notify_all();
                Err(StartError::Capture(error))
            }
        }
    }

    /// The user says the screen is safe again. Ignored while a secret is still visible.
    pub fn confirm_safe(&self) {
        self.shared.lock().confirm_safe();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.stop();
        *ignore_poison(self.capture.get_mut()) = None;
        if thread::current().id() != self.output_thread {
            let _ = ignore_poison(self.output_done.get_mut()).recv_timeout(LAST_CALL);
        }
        // The reading thread is not waited for, because another app may be holding it up. It
        // ends by itself and can't reach the sink.
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum StartError {
    Capture(CaptureError),
    Read(ReadError),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capture(e) => e.fmt(f),
            Self::Read(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for StartError {}

/// Creates the reader. Called on the thread that uses it.
type MakeReader = Box<dyn Fn() -> Result<Box<dyn TextReader>, ReadError> + Send>;

type StartCapture =
    Box<dyn Fn(&Options, FrameSink) -> Result<Box<dyn FrameSource>, CaptureError> + Send + Sync>;

/// A running capture, which stops when dropped.
trait FrameSource: Send {
    fn display(&self) -> &Display;
    fn leaves_out_own_windows(&self) -> bool;
}

impl FrameSource for Capture {
    fn display(&self) -> &Display {
        Capture::display(self)
    }

    fn leaves_out_own_windows(&self) -> bool {
        Capture::leaves_out_own_windows(self)
    }
}

struct Shared {
    pipeline: Mutex<Pipeline>,
    /// Notified when there may be something new to do.
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Pipeline> {
        ignore_poison(self.pipeline.lock())
    }

    fn stop(&self) {
        self.lock().stop();
        self.changed.notify_all();
    }
}

struct StopOnDrop(Arc<Shared>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// A panic on another thread can't make a frame look checked, because each frame is judged when
/// it leaves. So going on is safe, and stopping would freeze the picture.
fn ignore_poison<T>(result: Result<T, PoisonError<T>>) -> T {
    result.unwrap_or_else(PoisonError::into_inner)
}

fn capture_options(config: &Config, display_id: Option<String>) -> Options {
    Options {
        display_id,
        fps: config.fps,
        max_height: config.max_height,
        cursor: config.cursor,
    }
}

fn frame_sink(shared: &Arc<Shared>, capture: u64) -> FrameSink {
    let shared = shared.clone();
    Box::new(move |result| {
        let mut pipeline = shared.lock();
        if pipeline.capture != capture || pipeline.stopping || pipeline.ended.is_some() {
            return;
        }
        match result {
            Ok(frame) => pipeline.frame(frame, Instant::now()),
            Err(error) => pipeline.ended = Some(error),
        }
        drop(pipeline);
        shared.changed.notify_all();
    })
}

fn send_outputs(shared: &Arc<Shared>, mut sink: OutputSink) {
    // Also when the sink panics, so that reading doesn't go on for nobody.
    let _stop = StopOnDrop(shared.clone());
    let mut filler = Filler::default();
    while let Some(next) = next_output(shared) {
        if !sink(next.paint(&mut filler)) {
            filler.forget();
        }
    }
}

/// Waits for the next output. `None` when the engine is stopping.
fn next_output(shared: &Shared) -> Option<Next> {
    let mut pipeline = shared.lock();
    loop {
        let now = Instant::now();
        if let Some(next) = pipeline.next(now) {
            return Some(next);
        }
        if pipeline.stopping {
            return None;
        }
        pipeline = match pipeline.due() {
            Some(due) => {
                // Never zero, so that this can't spin.
                let wait = due
                    .saturating_duration_since(now)
                    .max(Duration::from_millis(1));
                ignore_poison(shared.changed.wait_timeout(pipeline, wait)).0
            }
            None => ignore_poison(shared.changed.wait(pipeline)),
        };
    }
}
