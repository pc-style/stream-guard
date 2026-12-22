//! Shows what the reader gets from the windows on this screen, without printing their text.
//!
//! ```text
//! cargo run --release -p pii-guard-text --example read -- [--display X,Y,W,H] [WORD]
//! ```
//!
//! With a word, it also prints where each occurrence of that word sits. Without `--display`, it
//! reads everything right of and below the main display's top-left corner.

use std::{env, process::ExitCode, thread, time::Duration};

use pii_guard_core::{Content, ReadRequest, Rect, TextReader, WindowReading};

/// Together long enough to see a window go from warming up to readable, or to having no text.
const PASSES: usize = 8;
const PAUSE: Duration = Duration::from_millis(750);
const BUDGET: Duration = Duration::from_millis(500);

const USAGE: &str = "usage: read [--display X,Y,W,H] [WORD]";

fn main() -> ExitCode {
    let Some((display, word)) = arguments() else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    if !pii_guard_text::has_permission() {
        eprintln!("Not allowed to read other apps' text yet. Asking the system for permission.");
        pii_guard_text::request_permission();
        return ExitCode::FAILURE;
    }
    let mut reader = match pii_guard_text::reader() {
        Ok(reader) => reader,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };

    let request = ReadRequest {
        display,
        skip_own_windows: false,
        budget: BUDGET,
        painted: None,
    };
    for pass in 1..=PASSES {
        match reader.read(&request) {
            Ok(reading) => {
                let ms = (reading.finished - reading.started).as_secs_f64() * 1000.0;
                println!("pass {pass}: {} windows, {ms:.1} ms", reading.windows.len());
                for window in &reading.windows {
                    show(window, word.as_deref(), reader.as_mut());
                }
            }
            Err(error) => println!("pass {pass}: {error}"),
        }
        thread::sleep(PAUSE);
    }
    ExitCode::SUCCESS
}

/// The display to read and the word to look for. `None` when the arguments make no sense.
fn arguments() -> Option<(Rect, Option<String>)> {
    let mut display = Rect::new(0.0, 0.0, 16384.0, 16384.0);
    let mut word = None;
    let mut arguments = env::args().skip(1);
    while let Some(argument) = arguments.next() {
        if argument == "--display" {
            let numbers = arguments
                .next()?
                .split(',')
                .map(|number| number.trim().parse().ok())
                .collect::<Option<Vec<f64>>>()?;
            let [x, y, w, h] = numbers[..] else {
                return None;
            };
            display = Rect::new(x, y, w, h);
        } else if word.is_none() && !argument.is_empty() && !argument.starts_with("--") {
            word = Some(argument);
        } else {
            return None;
        }
    }
    display.is_usable().then_some((display, word))
}

fn show(window: &WindowReading, word: Option<&str>, reader: &mut dyn TextReader) {
    let place = place(&window.frame);
    let runs = match &window.content {
        Content::Text(runs) => runs,
        Content::Unreadable(reason) => {
            println!("  {} at {place}: unreadable, {reason:?}", window.app);
            return;
        }
    };
    let passwords = runs.iter().filter(|run| run.password).count();
    println!(
        "  {} at {place}: {} runs, {passwords} of them passwords",
        window.app,
        runs.len()
    );
    let Some(word) = word else { return };
    for run in runs {
        for (start, found) in run.text.match_indices(word) {
            match reader.locate(run.id, start..start + found.len()) {
                Some(rects) if rects.is_empty() => println!("    found, but scrolled out of view"),
                Some(rects) => {
                    let rects: Vec<_> = rects.iter().map(self::place).collect();
                    println!("    found at {}", rects.join(" and "));
                }
                None => println!(
                    "    found, but only its element can be placed: {}",
                    self::place(&run.frame)
                ),
            }
        }
    }
}

/// A rectangle as `X,Y,W,H`, the same form `--display` takes.
fn place(rect: &Rect) -> String {
    format!("{:.0},{:.0},{:.0},{:.0}", rect.x, rect.y, rect.w, rect.h)
}
