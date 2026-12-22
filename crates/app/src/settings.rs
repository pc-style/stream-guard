//! Keeps the settings on the screen the same as the ones in the file.

use std::{
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread,
    time::Duration,
};

use eframe::egui;
use pii_guard_core::Config;

/// How soon a change made by the command line or by OBS shows up.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

type Change = Box<dyn FnOnce(&mut Config) + Send>;

#[derive(Clone, PartialEq)]
pub struct Saved {
    /// The settings in the file, or why they can't be read.
    pub config: Result<Config, String>,
    /// Why the last change could not be saved.
    pub problem: Option<String>,
}

pub struct Settings {
    changes: Sender<Change>,
    saved: Arc<Mutex<Saved>>,
}

impl Settings {
    /// `changed` is called on another thread with every new version of the settings.
    pub fn open(ctx: egui::Context, changed: impl Fn(Config) + Send + 'static) -> Self {
        let first = Saved {
            config: load(),
            problem: None,
        };
        let saved = Arc::new(Mutex::new(first.clone()));
        let (changes, wanted) = mpsc::channel::<Change>();
        let shared = saved.clone();
        // Saving waits for the disk, so it can't happen while the window is being drawn.
        let work = move || {
            let mut now = first;
            loop {
                let next = match wanted.recv_timeout(LOOK_AGAIN) {
                    Ok(change) => apply(change),
                    Err(RecvTimeoutError::Timeout) => Saved {
                        config: load(),
                        problem: now.problem.clone(),
                    },
                    Err(RecvTimeoutError::Disconnected) => return,
                };
                if next == now {
                    continue;
                }
                if let Ok(config) = &next.config
                    && next.config != now.config
                {
                    changed(config.clone());
                }
                now = next.clone();
                *shared.lock().unwrap_or_else(PoisonError::into_inner) = next;
                ctx.request_repaint();
            }
        };
        // Without the thread nothing can be changed, and the switches stay as they are.
        let _ = thread::Builder::new().name("settings".into()).spawn(work);
        Self { changes, saved }
    }

    pub fn saved(&self) -> Saved {
        self.saved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn change(&self, change: impl FnOnce(&mut Config) + Send + 'static) {
        // Fails only when the thread is gone.
        let _ = self.changes.send(Box::new(change));
    }
}

/// Loads again first, because another program may have saved in the meantime.
fn apply(change: Change) -> Saved {
    let before = load();
    let Ok(mut config) = before.clone() else {
        return Saved {
            config: before,
            problem: None,
        };
    };
    change(&mut config);
    match config.save() {
        Ok(()) => Saved {
            config: Ok(config),
            problem: None,
        },
        Err(e) => Saved {
            config: before,
            problem: Some(format!("Your settings can’t be saved: {e}")),
        },
    }
}

pub fn load() -> Result<Config, String> {
    Config::load().map_err(|e| format!("Your settings can’t be read: {e}"))
}
