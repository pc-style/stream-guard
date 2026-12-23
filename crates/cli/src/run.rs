//! `pii-guard run`

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    io::{self, IsTerminal},
    path::Path,
    process,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::Duration,
};

use pii_guard_core::{Config, CoverReason, Detector, OnSecret, ReadError};
use pii_guard_engine::{CaptureError, Engine, Output, StartError, State, Why};
use pii_guard_record::Recorder;

use crate::{FAILED, GOOD, Outcome, WARNING, YES, app_name, print};

pub const HELP: &str = "\
Nothing is shown on screen. Use --record to keep the protected picture.

Exit codes:
  0  You stopped it with Ctrl+C
  2  It could not start, or it stopped on its own. The reason is on standard error";

/// How long Ctrl+C or Enter may go unnoticed.
const TICK: Duration = Duration::from_millis(100);

/// What the user asked for while it runs.
#[derive(Default)]
struct Requests {
    stop: AtomicBool,
    show_again: AtomicBool,
}

pub fn run(config: Config, display: Option<String>, record: Option<&Path>) -> Outcome {
    if let Some(path) = record
        && path.exists()
    {
        return Err(format!("{} already exists. Choose another name.", path.display()).into());
    }
    let requests = Arc::new(Requests::default());
    let on_signal = requests.clone();
    ctrlc::set_handler(move || {
        // A second Ctrl+C gives up on finishing the video.
        if on_signal.stop.swap(true, SeqCst) {
            process::exit(FAILED.into());
        }
    })?;
    // Reading the terminal suspends a command that was started in the background, so it is only
    // done for the setting that needs it.
    let can_ask = config.on_secret == OnSecret::CoverPicture && io::stdin().is_terminal();
    if can_ask {
        let on_enter = requests.clone();
        thread::spawn(move || {
            while matches!(io::stdin().read_line(&mut String::new()), Ok(1..)) {
                on_enter.show_again.store(true, SeqCst);
            }
        });
    }

    let detector = Detector::new(&config.hide, &config.phrases);
    let fps = config.fps;
    let (sender, outputs) = mpsc::sync_channel(4);
    let sink = move |output: Output| {
        // Sending fails only when nobody is listening any more.
        if matches!(output.state, State::Stopped(_)) {
            let _ = sender.send(output);
        } else {
            // A video that can't be written fast enough loses frames. Waiting for it here would
            // hold up the protection.
            let _ = sender.try_send(output);
        }
        true
    };
    let engine = Engine::start(config, display, Box::new(sink)).map_err(|e| match e {
        StartError::Capture(CaptureError::PermissionNeeded)
        | StartError::Read(ReadError::PermissionNeeded) => {
            format!("{e}. To give it, run: pii-guard doctor --ask-permission")
        }
        StartError::Capture(CaptureError::DisplayNotFound) => {
            format!("{e}. To see the displays, run: pii-guard doctor")
        }
        e => e.to_string(),
    })?;
    print(&format!(
        "Protecting {}. Press Ctrl+C to stop.\n",
        engine.display().name
    ))?;

    let recording = record.map(|path| (path, fps));
    protect(&engine, outputs, recording, &requests, |state| {
        describe(state, &detector, can_ask)
    })?;
    Ok(YES)
}

/// Follows the engine until the user stops it. Owns `outputs`, so that the engine never waits for
/// a listener that is gone.
fn protect(
    engine: &Engine,
    outputs: Receiver<Output>,
    recording: Option<(&Path, u32)>,
    requests: &Requests,
    describe: impl Fn(&State) -> String,
) -> Result<(), Box<dyn Error>> {
    let video_problem = |e: io::Error| format!("The video can't be written: {e}");
    let mut recorder = recording
        .map(|(path, fps)| Recorder::start(path, fps))
        .transpose()
        .map_err(video_problem)?;
    let mut shown = String::new();
    let mut follow = || -> Result<(), Box<dyn Error>> {
        while !requests.stop.load(SeqCst) {
            if requests.show_again.swap(false, SeqCst) {
                engine.confirm_safe();
            }
            let output = match outputs.recv_timeout(TICK) {
                Ok(output) => output,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("Protection ended without a reason. Please report it.".into());
                }
            };
            if let State::Stopped(e) = &output.state {
                return Err(e.to_string().into());
            }
            let line = describe(&output.state);
            if line != shown {
                print(&format!("{line}\n"))?;
                shown = line;
            }
            // There is nothing to show yet while it starts.
            if let Some(recorder) = &mut recorder
                && !matches!(output.state, State::Starting { .. })
            {
                recorder.push(&output.frame).map_err(video_problem)?;
            }
        }
        Ok(())
    };
    let ended = follow();
    // Whatever ended it, keep the video so far.
    let saved = match (recorder, recording) {
        (Some(recorder), Some((path, _))) => recorder
            .finish()
            .map_err(|e| video_problem(e).into())
            .and_then(|()| Ok(print(&format!("Saved {}\n", path.display()))?)),
        _ => Ok(()),
    };
    ended.and(saved)
}

fn describe(state: &State, detector: &Detector, can_ask: bool) -> String {
    let covered = |why: &str| format!("{WARNING}Everything is covered.{WARNING:#} {why}");
    match state {
        State::Starting { .. } => covered("PII Guard is starting."),
        State::Protected { covers } if covers.is_empty() => {
            format!("{GOOD}Protected.{GOOD:#} Nothing to cover.")
        }
        State::Protected { covers } => {
            // One secret can have several covers, for example when it spans two lines.
            let mut keys: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
            for cover in covers {
                let app = app_name(&cover.app, detector);
                let what = match cover.reason {
                    CoverReason::Secret(kind) => format!("{} in {app}", kind.name()),
                    CoverReason::Window(_) => format!("the whole window of {app}"),
                };
                keys.entry(what).or_default().insert(cover.key);
            }
            let list: Vec<_> = keys
                .into_iter()
                .map(|(what, keys)| match keys.len() {
                    1 => what,
                    n => format!("{what} ({n} times)"),
                })
                .collect();
            format!("{GOOD}Protected.{GOOD:#} Covering: {}.", list.join(", "))
        }
        State::Covered(Why::Unchecked) => covered("The screen hasn't been checked in time."),
        State::Covered(Why::CannotRead(e)) => covered(&format!("{e}.")),
        State::Covered(Why::WaitingForUser { clear: false }) => {
            covered("There is private text on the screen. Close or hide it.")
        }
        State::Covered(Why::WaitingForUser { clear: true }) if can_ask => {
            covered("The private text is gone. Press Enter to show the picture again.")
        }
        State::Covered(Why::WaitingForUser { clear: true }) => {
            covered("The private text is gone. Restart PII Guard to show the picture again.")
        }
        State::Stopped(e) => e.to_string(),
    }
}
