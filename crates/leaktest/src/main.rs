//! Runs PII Guard on a real desktop, shows made-up secrets in difficult ways, and counts the
//! output frames in which one can be read.
//!
//! On Linux, `linux.sh` starts a private X11 display and runs this in it. On macOS it uses the desktop,
//! where nothing else may be open.

mod browser;
mod frames;
mod judge;
#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(target_os = "windows", path = "other.rs")]
mod screen;

use std::{
    error::Error,
    fmt, fs,
    path::PathBuf,
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

use clap::Parser;
use pii_guard_engine::{Config, Engine};
use serde::Serialize;

use browser::{Browser, Layouts};
use frames::{Outputs, Recorder, Taken, send_unprotected};
use judge::{Judge, Shot};
use screen::Screen;

type Failure = Box<dyn Error + Send + Sync>;

/// The scene that measures needless covering. Every other scene has secrets.
const CLEAN: &str = "no secrets";

/// Shows made-up secrets on this desktop and counts the output frames in which one can be read.
///
/// Ends with 0 when no secret was readable, 1 when one was, and 2 when the test could not tell.
#[derive(Parser)]
struct Args {
    /// The Chrome or Chromium program.
    #[arg(long)]
    chrome: PathBuf,
    /// Test this test: judge plain pictures of the screen instead of the engine's output. Ends
    /// with 0 when every scene with secrets leaks.
    #[arg(long)]
    unprotected: bool,
    /// Also write the results to this file.
    #[arg(long)]
    json: Option<PathBuf>,
    /// More flags for Chrome.
    #[arg(last = true)]
    chrome_flags: Vec<String>,
}

#[derive(Serialize)]
struct Report {
    unprotected: bool,
    scenes: Vec<Scene>,
}

#[derive(Default, Serialize)]
struct Scene {
    name: String,
    /// Output frames captured while the scene played.
    frames: usize,
    /// Frames for which the test can't say what was on the screen.
    unjudged_frames: usize,
    /// Frames during which the screen itself showed a secret.
    secret_frames: usize,
    /// Frames in which at least one letter of a secret can be read.
    leaking_frames: usize,
    longest_leak_ms: u64,
    /// The most letters that could be read in one frame, and how many the page had in view then.
    most_letters_readable: usize,
    most_letters_in_view: usize,
    /// The average share of the picture that was covered, from 0 to 1.
    covered: f64,
}

fn main() -> ExitCode {
    let args = Args::parse();
    let result = run(&args).and_then(|report| {
        print!("{report}");
        if let Some(path) = &args.json {
            fs::write(path, serde_json::to_vec_pretty(&report)?)?;
        }
        report.verdict()
    });
    match result {
        Ok(passed) => ExitCode::from(u8::from(!passed)),
        Err(e) => {
            eprintln!("The leak test could not tell: {e}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &Args) -> Result<Report, Failure> {
    let (width, height) = {
        let screen = Screen::open()?;
        (screen.width.into(), screen.height.into())
    };
    let mut browser = Browser::start(&args.chrome, &args.chrome_flags)?;
    let outputs = Outputs::default();
    // The mouse pointer would count as a covered part of the picture.
    let config = Config {
        cursor: false,
        // So that a picture of the output and one of the screen have the same size.
        max_height: height,
        ..Config::default()
    };
    let patience = Duration::from_millis(config.delay_ms.into()) + Duration::from_secs(10);
    let _engine = if args.unprotected {
        send_unprotected(config.fps, outputs.sink())?;
        None
    } else {
        Some(Engine::start(config, None, outputs.sink())?)
    };
    outputs.wait_until_reading(Duration::from_secs(60))?;

    let mut scenes = Vec::new();
    for name in browser.scenes.clone() {
        eprintln!("Playing: {name}");
        outputs.start_recording();
        let recorder = Recorder::start()?;
        // The recorder needs pictures from just before and after the scene.
        thread::sleep(Duration::from_millis(200));
        let started = Instant::now();
        browser.play(&name)?;
        let ended = Instant::now();
        thread::sleep(Duration::from_millis(200));
        let shots = recorder.stop()?;
        let mut frames = outputs.stop_recording(ended, patience)?;
        frames.retain(|frame| (started..=ended).contains(&frame.captured));
        scenes.push(Scene::judge(
            name,
            &frames,
            &shots,
            &browser.layouts,
            width,
            ended,
        ));
        browser.wipe()?;
    }
    Ok(Report {
        unprotected: args.unprotected,
        scenes,
    })
}

impl Scene {
    fn judge(
        name: String,
        frames: &[Taken],
        shots: &[Shot],
        layouts: &Layouts,
        width: usize,
        ended: Instant,
    ) -> Self {
        let mut judge = Judge::new(shots, layouts, width);
        let mut scene = Self {
            name,
            frames: frames.len(),
            ..Self::default()
        };
        let mut covered = Vec::new();
        let mut leaking_since = None;
        let mut longest = Duration::ZERO;
        for frame in frames {
            let Some(look) = judge.look(frame.captured, &frame.picture.unpack()) else {
                // If the frames around it leak, this one counts as part of the same leak.
                scene.unjudged_frames += 1;
                continue;
            };
            covered.extend(look.covered);
            scene.secret_frames += usize::from(look.on_screen > 0);
            if look.readable > 0 {
                scene.leaking_frames += 1;
                leaking_since.get_or_insert(frame.captured);
            } else if let Some(since) = leaking_since.take() {
                longest = longest.max(frame.captured - since);
            }
            if look.readable > scene.most_letters_readable {
                scene.most_letters_readable = look.readable;
                scene.most_letters_in_view = look.reported;
            }
        }
        if let Some(since) = leaking_since {
            longest = longest.max(ended - since);
        }
        scene.longest_leak_ms = longest.as_millis() as u64;
        scene.covered = covered.iter().sum::<f64>() / covered.len().max(1) as f64;
        scene
    }
}

impl Report {
    /// Whether the run passed. An error means it proves nothing either way.
    fn verdict(&self) -> Result<bool, Failure> {
        if !self.unprotected && self.scenes.iter().any(|scene| scene.leaking_frames > 0) {
            return Ok(false);
        }
        for scene in &self.scenes {
            let Scene {
                name,
                frames,
                unjudged_frames,
                secret_frames,
                ..
            } = scene;
            if *unjudged_frames > 0 || *frames == 0 {
                return Err(format!(
                    "{unjudged_frames} of {frames} frames of {name:?} could not be judged"
                )
                .into());
            }
            if (*secret_frames == 0) != (name == CLEAN) {
                return Err(format!("{name:?} showed a secret in {secret_frames} frames").into());
            }
        }
        // Without protection every secret must be seen, and all of its letters, because the page
        // could be wrong about where some of them are.
        Ok(self.scenes.iter().all(|scene| {
            !self.unprotected
                || scene.leaking_frames == scene.secret_frames
                    && scene.most_letters_readable == scene.most_letters_in_view
        }))
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{:<26} {:>7} {:>9} {:>12} {:>8} {:>13} {:>13} {:>8}",
            "scene",
            "frames",
            "unjudged",
            "with secret",
            "leaking",
            "longest leak",
            "most letters",
            "covered"
        )?;
        for s in &self.scenes {
            writeln!(
                f,
                "{:<26} {:>7} {:>9} {:>12} {:>8} {:>10} ms {:>13} {:>6.1} %",
                s.name,
                s.frames,
                s.unjudged_frames,
                s.secret_frames,
                s.leaking_frames,
                s.longest_leak_ms,
                format!("{} of {}", s.most_letters_readable, s.most_letters_in_view),
                s.covered * 100.0
            )?;
        }
        Ok(())
    }
}
