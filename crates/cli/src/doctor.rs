//! `pii-guard doctor`

use std::{
    env, fs, io,
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use pii_guard_capture::{Capture, CaptureError, Display, Options};
use pii_guard_core::{
    Config, Content, Detector, Kind, ReadError, ReadRequest, Reading, Unreadable,
};

use crate::{BAD, GOOD, NO, Outcome, WARNING, YES, app_name, print};

pub const HELP: &str = "\
You can paste the whole report into a bug report.

Exit codes:
  0  PII Guard can work here, though it may have to cover some apps completely
  1  Something stops PII Guard from working. The report says what to do
  2  The check itself went wrong";

const READINGS: usize = 4;
const PAUSE: Duration = Duration::from_millis(500);
/// How long to wait for apps that are still building their text. Browsers take several seconds.
const PATIENCE: Duration = Duration::from_secs(12);
const FIRST_PICTURE: Duration = Duration::from_secs(10);

const TRY_AGAIN: &str = "Run this again. If it keeps failing, please report it.";
const NO_DISPLAY: &str = if cfg!(target_os = "linux") {
    "Run this in an X11 desktop session on this computer."
} else {
    "Run this in a desktop session on this computer."
};
const AFTER_DIALOG: &str = if cfg!(target_os = "macos") {
    "Turn it on in System Settings for the app you are typing in, such as Terminal. \
     Then restart that app and run this again."
} else {
    "Answer the system's dialog, then run this again."
};

pub fn doctor(ask_permission: bool) -> Outcome {
    print(&format!(
        "PII Guard {} on {}\n\n",
        env!("CARGO_PKG_VERSION"),
        system()
    ))?;
    let mut works = true;

    let config = crate::config().or_else(|e| {
        works = false;
        // The file's path holds the user's name, and this report may be made public.
        let home = env::home_dir().unwrap_or_default().display().to_string();
        let e = if home.is_empty() {
            e
        } else {
            e.replace(&home, "~")
        };
        bad(&e, "Fix the file, or delete it to start again.").map(|()| Config::default())
    })?;

    let can_read = pii_guard_text::has_permission();
    let can_capture = pii_guard_capture::has_permission();
    let permissions: [(bool, &str, fn()); 2] = [
        (
            can_read,
            "read the text of other apps",
            pii_guard_text::request_permission,
        ),
        (
            can_capture,
            "capture the screen",
            pii_guard_capture::request_permission,
        ),
    ];
    for (allowed, what, request) in permissions {
        if allowed {
            good(&format!("PII Guard may {what}"))?;
            continue;
        }
        works = false;
        let advice = if ask_permission {
            request();
            AFTER_DIALOG
        } else {
            "To ask for permission, run: pii-guard doctor --ask-permission"
        };
        bad(&format!("PII Guard may not {what}"), advice)?;
    }

    let displays = match pii_guard_capture::displays() {
        Ok(displays) if !displays.is_empty() => displays,
        // Reported above.
        Err(CaptureError::PermissionNeeded) if !can_capture => Vec::new(),
        other => {
            works = false;
            let reason = other
                .err()
                .map_or("No display was found".into(), |e| e.to_string());
            bad(&reason, NO_DISPLAY)?;
            Vec::new()
        }
    };

    // Capturing also tells which display is the main one.
    let mut main = None;
    if can_capture && !displays.is_empty() {
        match first_picture(&config) {
            Ok((display, picture)) => {
                good(&picture)?;
                main = Some(display);
            }
            Err(e) => {
                works = false;
                bad(&e.to_string(), TRY_AGAIN)?;
            }
        }
    }

    if let Some(display) = main.as_ref().or(displays.first())
        && can_read
        && let Err(e) = read_apps(display, &config)?
    {
        works = false;
        bad(&e.to_string(), TRY_AGAIN)?;
    }

    if !displays.is_empty() {
        print("\nDisplays:\n")?;
    }
    for display in &displays {
        let is_main = main.as_ref().is_some_and(|main| main.id == display.id);
        print(&format!(
            "  {} ({} × {}), ID {}{}\n",
            display.name,
            display.desktop.w,
            display.desktop.h,
            display.id,
            if is_main { ", main display" } else { "" }
        ))?;
    }

    print(&if works {
        format!(
            "\n{GOOD}PII Guard can work on this computer.{GOOD:#} \
             It hides the whole window of anything marked \"covered\".\n"
        )
    } else {
        format!("\n{BAD}PII Guard can't work on this computer yet.{BAD:#}\n")
    })?;
    Ok(if works { YES } else { NO })
}

fn good(result: &str) -> io::Result<()> {
    print(&format!("{GOOD}ok{GOOD:#}       {result}\n"))
}

fn covered(result: &str, advice: &str) -> io::Result<()> {
    print(&format!(
        "{WARNING}covered{WARNING:#}  {result}\n         {advice}\n"
    ))
}

fn bad(result: &str, advice: &str) -> io::Result<()> {
    print(&format!(
        "{BAD}problem{BAD:#}  {result}\n         {advice}\n"
    ))
}

fn system() -> String {
    let output = |program: &str, args: &[&str]| {
        let output = Command::new(program).args(args).output().ok()?;
        Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let version = match env::consts::OS {
        "macos" => {
            output("sw_vers", &["-productVersion"]).map(|version| format!("macOS {version}"))
        }
        "windows" => output("cmd", &["/C", "ver"]),
        _ => fs::read_to_string("/etc/os-release").ok().and_then(|file| {
            let name = file
                .lines()
                .find_map(|line| line.strip_prefix("PRETTY_NAME="))?;
            // The desktop decides which interfaces PII Guard has to use.
            let desktop = ["XDG_SESSION_TYPE", "XDG_CURRENT_DESKTOP"]
                .map(|name| env::var(name).unwrap_or_else(|_| "unknown".into()))
                .join(", ");
            Some(format!("{} ({desktop})", name.trim_matches('"')))
        }),
    };
    let version = version.unwrap_or_else(|| env::consts::OS.into());
    format!("{version}, {}", env::consts::ARCH)
}

/// Captures one picture of the main display.
fn first_picture(config: &Config) -> Result<(Display, String), CaptureError> {
    let options = Options {
        display_id: None,
        fps: config.fps,
        max_height: config.max_height,
        cursor: config.cursor,
    };
    let (sender, frames) = mpsc::channel();
    let capture = Capture::start(
        &options,
        Box::new(move |frame| {
            // Only the first one is awaited.
            let _ = sender.send(frame);
        }),
    )?;
    let started = Instant::now();
    let frame = frames
        .recv_timeout(FIRST_PICTURE)
        .map_err(|_| CaptureError::Failed("no picture arrived".into()))??;
    let picture = format!(
        "The main display can be captured ({} × {} pixels, first picture after {:.0?})",
        frame.width,
        frame.height,
        started.elapsed()
    );
    Ok((capture.display().clone(), picture))
}

struct App {
    name: String,
    windows: usize,
    pieces: usize,
    /// When all its windows could be read for the first time.
    ready: Option<Duration>,
    /// How many windows can't be read, and why the first of them can't.
    blocked: Option<(usize, Unreadable)>,
}

/// Reads the display a few times and reports on each app. Only the counts are kept.
fn read_apps(display: &Display, config: &Config) -> io::Result<Result<(), ReadError>> {
    let request = ReadRequest {
        display: display.desktop,
        skip_own_windows: true,
        // What the engine allows, so that an app that is too slow for it shows up here.
        budget: Duration::from_millis(u64::from(config.delay_ms) / 4).min(Duration::from_secs(1)),
        painted: None,
    };
    let mut apps: Vec<App> = Vec::new();
    let mut times = Vec::new();
    let begun = Instant::now();
    let mut read = || -> Result<(), ReadError> {
        let mut reader = pii_guard_text::reader()?;
        loop {
            let reading = reader.read(&request)?;
            times.push(reading.finished - reading.started);
            note(
                &mut apps,
                &reading,
                reading.finished.saturating_duration_since(begun),
            );
            let waiting = apps
                .iter()
                .any(|app| matches!(app.blocked, Some((_, Unreadable::WarmingUp))));
            if times.len() >= READINGS && !(waiting && begun.elapsed() < PATIENCE) {
                return Ok(());
            }
            thread::sleep(PAUSE);
        }
    };
    if let Err(e) = read() {
        return Ok(Err(e));
    }

    let fastest = times.iter().min().copied().unwrap_or_default();
    let slowest = times.iter().max().copied().unwrap_or_default();
    good(&format!(
        "The main display was read {} times, in {fastest:.0?} to {slowest:.0?} each",
        times.len()
    ))?;
    if apps.is_empty() {
        covered(
            "No open apps were found on this display",
            "Open the apps you want to show and run this again.",
        )?;
    }
    // The report may be made public, so even what the user chose to show is left out.
    let detector = Detector::new(&Kind::ALL.into(), &config.phrases);
    for app in &apps {
        let name = app_name(&app.name, &detector);
        match app.blocked {
            None => good(&format!(
                "{name}: can be read (pieces of text: {}, ready after {:.1?})",
                app.pieces,
                app.ready.unwrap_or_default()
            ))?,
            Some((blocked, why)) => {
                let (problem, advice) = explain(why);
                covered(
                    &format!("{name}: {problem} (windows: {blocked} of {})", app.windows),
                    advice,
                )?;
            }
        }
    }
    Ok(Ok(()))
}

fn note(apps: &mut Vec<App>, reading: &Reading, after: Duration) {
    // An app that was closed in the meantime is no longer visible.
    apps.retain(|app| reading.windows.iter().any(|w| w.app == app.name));
    for app in apps.iter_mut() {
        (app.windows, app.pieces, app.blocked) = (0, 0, None);
    }
    for window in &reading.windows {
        let at = apps
            .iter()
            .position(|app| app.name == window.app)
            .unwrap_or_else(|| {
                apps.push(App {
                    name: window.app.clone(),
                    windows: 0,
                    pieces: 0,
                    ready: None,
                    blocked: None,
                });
                apps.len() - 1
            });
        let app = &mut apps[at];
        app.windows += 1;
        match &window.content {
            Content::Text(runs) => app.pieces += runs.len(),
            Content::Unreadable(why) => {
                let (count, first) = app.blocked.unwrap_or((0, *why));
                app.blocked = Some((count + 1, first));
            }
        }
    }
    for app in apps.iter_mut().filter(|app| app.blocked.is_none()) {
        app.ready.get_or_insert(after);
    }
}

fn explain(why: Unreadable) -> (&'static str, &'static str) {
    match why {
        Unreadable::NoText if cfg!(target_os = "linux") => (
            "doesn't share its text",
            "If it is a browser or an app built like one, such as VS Code or Discord, close it \
             and start it with the option --force-renderer-accessibility.",
        ),
        Unreadable::NoText => (
            "doesn't share its text",
            "Look in the app's settings for accessibility or screen reader support and turn it on.",
        ),
        Unreadable::WarmingUp => (
            "is still preparing its text",
            "Leave it open for a minute and run this again.",
        ),
        Unreadable::TimedOut => (
            "took too long to answer",
            "Close tabs and documents you don't need in it and run this again.",
        ),
        Unreadable::Failed => (
            "didn't answer properly",
            "Restart the app and run this again.",
        ),
    }
}
