//! Collects the engine's output frames, and pictures of what the screen really shows.

use std::{
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use pii_guard_core::{CoverReason, Rect};
use pii_guard_engine::{Frame, Output, OutputSink, State};

use crate::{
    Failure,
    judge::{Packed, Shot},
    screen::Screen,
};

/// An output frame, waiting to be judged.
pub struct Taken {
    pub captured: Instant,
    pub picture: Packed,
}

/// Collects output frames.
#[derive(Clone, Default)]
pub struct Outputs(Arc<Mutex<Collected>>);

#[derive(Default)]
struct Collected {
    recording: bool,
    taken: Vec<Taken>,
    /// The newest state, and when its frame was captured.
    newest: Option<(Instant, State)>,
}

impl Outputs {
    pub fn sink(&self) -> OutputSink {
        let (sender, receiver) = mpsc::channel::<Output>();
        let this = self.clone();
        // Packing takes time that the engine's own thread should not lose.
        thread::spawn(move || {
            for Output { frame, state, .. } in receiver {
                let captured = frame.captured;
                let picture = this.lock().recording.then(|| Packed::new(&frame.pixels));
                let mut collected = this.lock();
                collected
                    .taken
                    .extend(picture.map(|picture| Taken { captured, picture }));
                collected.newest = Some((captured, state));
            }
        });
        Box::new(move |output| {
            // The other side only ends together with the program.
            let _ = sender.send(output);
            true
        })
    }

    pub fn start_recording(&self) {
        self.lock().recording = true;
    }

    /// Waits until every frame captured before `end` has arrived, and returns the recorded ones.
    pub fn stop_recording(&self, end: Instant, limit: Duration) -> Result<Vec<Taken>, Failure> {
        self.wait(limit, |captured, _| captured > end)
            .map_err(|state| format!("no more output frames; the last state was {state:?}"))?;
        let mut collected = self.lock();
        collected.recording = false;
        Ok(std::mem::take(&mut collected.taken))
    }

    /// Waits until the engine can read every window. Before that it covers whole windows, which
    /// says nothing about how well it finds secrets.
    pub fn wait_until_reading(&self, limit: Duration) -> Result<(), Failure> {
        self.wait(limit, |_, state| match state {
            State::Protected { covers } => covers
                .iter()
                .all(|cover| matches!(cover.reason, CoverReason::Secret(_))),
            _ => false,
        })
        .map_err(|state| {
            format!("the windows never became readable; the last state was {state:?}").into()
        })
    }

    /// Waits until the newest output is `ready`. The error is the last state seen.
    fn wait(
        &self,
        limit: Duration,
        ready: impl Fn(Instant, &State) -> bool,
    ) -> Result<(), Option<State>> {
        let until = Instant::now() + limit;
        loop {
            let collected = self.lock();
            match &collected.newest {
                Some((captured, state)) if ready(*captured, state) => return Ok(()),
                newest if Instant::now() >= until => {
                    return Err(newest.as_ref().map(|(_, state)| state.clone()));
                }
                _ => {}
            }
            drop(collected);
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn lock(&self) -> MutexGuard<'_, Collected> {
        self.0.lock().expect("no thread panics while it holds this")
    }
}

/// Records what the screen really shows.
pub struct Recorder {
    stop: Arc<AtomicBool>,
    watcher: JoinHandle<Result<Instant, Failure>>,
    packer: JoinHandle<Vec<(Instant, Packed)>>,
}

impl Recorder {
    pub fn start() -> Result<Self, Failure> {
        let mut screen = Screen::open()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        // Packing takes longer than the time between two changes, so it has its own thread.
        let (sender, receiver) = mpsc::channel();
        let watcher = thread::spawn(move || {
            sender.send((Instant::now(), screen.grab()?))?;
            while !stopped.load(Ordering::Relaxed) {
                if let Some(change) = screen.grab_change(Duration::from_millis(20))? {
                    sender.send(change)?;
                }
            }
            Ok(Instant::now())
        });
        let packer = thread::spawn(move || {
            receiver
                .into_iter()
                .map(|(at, pixels): (_, Vec<u8>)| (at, Packed::new(&pixels)))
                .collect()
        });
        Ok(Self {
            stop,
            watcher,
            packer,
        })
    }

    pub fn stop(self) -> Result<Vec<Shot>, Failure> {
        self.stop.store(true, Ordering::Relaxed);
        let ended = self
            .watcher
            .join()
            .map_err(|_| "watching the screen failed")??;
        let pictures = self
            .packer
            .join()
            .map_err(|_| "packing the pictures failed")?;
        // Each picture was on the screen until the next one.
        let ends: Vec<Instant> = pictures
            .iter()
            .skip(1)
            .map(|(at, _)| *at)
            .chain([ended])
            .collect();
        Ok(pictures
            .into_iter()
            .zip(ends)
            .map(|((first, picture), last)| Shot {
                first,
                last,
                picture,
            })
            .collect())
    }
}

/// Sends pictures of the screen as they are, in the engine's place, until the program ends.
pub fn send_unprotected(fps: u32, mut sink: OutputSink) -> Result<(), Failure> {
    let mut screen = Screen::open()?;
    let (width, height) = (screen.width.into(), screen.height.into());
    let desktop = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
    thread::spawn(move || {
        loop {
            let captured = Instant::now();
            // Without a picture the output stops, which the program reports.
            let Ok(pixels) = screen.grab() else { return };
            let frame = Frame {
                captured,
                width,
                height,
                desktop,
                pixels,
            };
            sink(Output {
                frame,
                state: State::Protected { covers: Vec::new() },
                windows: Vec::new(),
            });
            thread::sleep((Duration::from_secs(1) / fps).saturating_sub(captured.elapsed()));
        }
    });
    Ok(())
}
