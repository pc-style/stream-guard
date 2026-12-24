//! The thread that reads the screen's text and turns it into covers.

use std::{
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc,
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use pii_guard_core::{
    Config, Content, Detector, ReadError, ReadRequest, Reading, Rect, RunId, Scanner, WindowReading,
};

use crate::{MakeReader, Shared, ignore_poison};

/// The shortest and longest pause between two readings. In between, the pause is as long as the
/// reading took, so that reading takes up at most about half of the time.
///
/// Reading costs the other app as much as it costs this one. Measured with Chrome on Linux, for
/// both together: a page with 36 pieces of text takes 20 ms to read, and pausing for 50 ms
/// brings the load from 70 % of one core down to 25 %. A page with 269 pieces and 100 secrets
/// takes 120 ms, and pausing as long brings it from 103 % to about 55 %. Longer pauses save
/// little more, and what appears and goes away again during one is never noticed.
const PAUSE: (Duration, Duration) = (Duration::from_millis(50), Duration::from_millis(250));

/// The longest pause with this delay. With a short one there is less time for the reading that
/// checks a frame.
pub(crate) fn longest_pause(delay: Duration) -> Duration {
    (delay / 8).clamp(PAUSE.0, PAUSE.1)
}

/// How long to wait before trying again with a new reader.
const RETRY: Duration = Duration::from_secs(1);

/// Starts reading, and waits until the reader exists.
pub(crate) fn start(
    shared: Arc<Shared>,
    make_reader: MakeReader,
    patience: Duration,
) -> Result<(), ReadError> {
    let (started, result) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("pii-guard-reading".into())
        .spawn(move || run(&shared, &make_reader, started))
        .map_err(|e| ReadError::Unavailable(e.to_string()))?;
    result
        .recv_timeout(patience)
        .unwrap_or_else(|_| Err(ReadError::Unavailable("it doesn't answer".into())))
}

fn run(shared: &Shared, make_reader: &MakeReader, started: SyncSender<Result<(), ReadError>>) {
    let mut started = Some(started);
    loop {
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            read_until_failure(shared, make_reader, &mut started)
        }));
        let error = match result {
            Ok(Ok(())) => return,
            Ok(Err(error)) => error,
            Err(_) => ReadError::Unavailable("reading failed unexpectedly".into()),
        };
        if let Some(started) = started.take() {
            let _ = started.send(Err(error));
            return;
        }
        shared.lock().reading_failed(error);
        let (pipeline, _) = ignore_poison(shared.changed.wait_timeout_while(
            shared.lock(),
            RETRY,
            |p| !p.stopping,
        ));
        if pipeline.stopping {
            return;
        }
    }
}

/// Reads until the engine stops, or until the reader fails and has to be replaced.
fn read_until_failure(
    shared: &Shared,
    make_reader: &MakeReader,
    started: &mut Option<SyncSender<Result<(), ReadError>>>,
) -> Result<(), ReadError> {
    let mut reader = make_reader()?;
    if let Some(started) = started.take() {
        let _ = started.send(Ok(()));
    }
    let mut pause = Duration::ZERO;
    let mut was_still = false;
    let mut current: Option<(u64, Detector, Scanner)> = None;
    loop {
        let rules = current.as_ref().map(|c| c.0);
        let Some(job) = next_job(shared, pause, rules, was_still) else {
            return Ok(());
        };
        was_still = job.request.painted.as_ref().is_some_and(Vec::is_empty);
        let (_, detector, scanner) = match current.take() {
            Some(same) if same.0 == job.rules => current.insert(same),
            _ => current.insert((
                job.rules,
                Detector::new(&job.config.hide, &job.config.phrases),
                Scanner::new(),
            )),
        };

        let began = Instant::now();
        let reading = reader.read(&job.request)?;
        let locating = Instant::now();
        let mut set = scanner.scan(&reading, detector, &mut |run, range| {
            // Hundreds of secrets must not hold up the next reading. The elements of the rest may
            // have moved without the app noticing, so their whole window is covered.
            if locating.elapsed() > job.request.budget / 2 {
                return window_of(&reading, run).map(|frame| vec![frame]);
            }
            reader.locate(run, range)
        });
        set.moved = reader.moved();
        set.vague = reader.vague();
        // The secrets were located after the reading finished, so they may have moved by then.
        set.finished += locating.elapsed();
        set.asked = began;
        let delay = Duration::from_millis(job.config.delay_ms.into());
        // Not since `set.started`. A reader that takes over an earlier answer goes back to when it
        // got that.
        pause = began.elapsed().clamp(PAUSE.0, longest_pause(delay));
        let places = reader.places();
        let mut pipeline = shared.lock();
        pipeline.places(places);
        pipeline.reading(job.rules, set);
    }
}

fn window_of(reading: &Reading, run: RunId) -> Option<Rect> {
    let holds = |window: &&WindowReading| match &window.content {
        Content::Text(runs) => runs.iter().any(|r| r.id == run),
        Content::Unreadable(_) => false,
    };
    reading
        .windows
        .iter()
        .find(holds)
        .map(|window| window.frame)
}

struct Job {
    rules: u64,
    config: Config,
    request: ReadRequest,
}

/// Waits for the pause to be over and for something to read. A change of `rules` ends the pause
/// early. So does the first change of a still screen, because what shows for a moment could be gone
/// again after the pause. `None` when the engine is stopping.
fn next_job(shared: &Shared, pause: Duration, rules: Option<u64>, was_still: bool) -> Option<Job> {
    let (mut pipeline, _) = ignore_poison(shared.changed.wait_timeout_while(
        shared.lock(),
        pause,
        |p| !p.stopping && Some(p.rules) == rules && !(was_still && p.is_painted()),
    ));
    loop {
        if pipeline.stopping {
            return None;
        }
        if let Some(request) = pipeline.request() {
            return Some(Job {
                rules: pipeline.rules,
                config: pipeline.config.clone(),
                request,
            });
        }
        pipeline = ignore_poison(shared.changed.wait(pipeline));
    }
}
