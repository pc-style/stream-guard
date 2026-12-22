//! Looks around on a thread of its own: what the window shows about this computer.

use std::{
    env,
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::Duration,
};

use directories::BaseDirs;
use eframe::egui;
use pii_guard_core::{ReadRequest, Rect, SeenWindow, TextReader};
use pii_guard_engine::{CaptureError, Display};

/// Switches in the system's settings should show here soon after the user changes them.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// Enough for a slow app. Nothing waits for the answer.
const BUDGET: Duration = Duration::from_secs(1);

#[derive(Clone, Default, PartialEq)]
pub struct Around {
    pub displays: Vec<Display>,
    /// Why there are none.
    pub problem: Option<String>,
    pub can_read: bool,
    pub can_capture: bool,
    pub has_obs_plugin: bool,
    /// The windows on the display that was asked about, while protection is stopped.
    pub windows: Option<Vec<SeenWindow>>,
}

pub struct Lookout {
    questions: Sender<Option<Rect>>,
    asked: Option<Rect>,
    answer: Arc<Mutex<Around>>,
}

impl Lookout {
    pub fn new(ctx: egui::Context) -> Self {
        let mut first = Around::default();
        look(&mut first);
        let answer = Arc::new(Mutex::new(first.clone()));
        let (questions, waiting) = mpsc::channel();
        let shared = answer.clone();
        // Without the thread the first answer stays.
        let _ = thread::Builder::new()
            .name("lookout".into())
            .spawn(move || watch(&ctx, &shared, first, &waiting));
        Self {
            questions,
            asked: None,
            answer,
        }
    }

    pub fn around(&self) -> Around {
        self.answer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Lists the windows in this part of the desktop from now on, or no longer.
    pub fn list_windows(&mut self, display: Option<Rect>) {
        if self.asked != display {
            self.asked = display;
            let _ = self.questions.send(display);
        }
    }
}

fn watch(
    ctx: &egui::Context,
    shared: &Mutex<Around>,
    mut now: Around,
    questions: &Receiver<Option<Rect>>,
) {
    let mut display = None;
    let mut reader = None;
    loop {
        let mut next = now.clone();
        look(&mut next);
        next.windows = match display {
            Some(display) if next.can_read => windows(&mut reader, display),
            _ => {
                // It keeps connections to other apps.
                reader = None;
                None
            }
        };
        if next != now {
            now = next.clone();
            *shared.lock().unwrap_or_else(PoisonError::into_inner) = next;
            ctx.request_repaint();
        }
        match questions.recv_timeout(LOOK_AGAIN) {
            Ok(question) => display = question,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn look(around: &mut Around) {
    around.can_read = pii_guard_text::has_permission();
    around.can_capture = pii_guard_capture::has_permission();
    (around.displays, around.problem) = match pii_guard_engine::displays() {
        Ok(displays) => (displays, None),
        Err(CaptureError::Failed(reason)) => {
            let problem = format!("The screen can’t be captured: {reason}");
            (Vec::new(), Some(problem.replace('\'', "’")))
        }
        Err(_) => (Vec::new(), None),
    };
    around.has_obs_plugin = obs_plugin_places().iter().any(|place| place.exists());
}

/// Lists windows by reading them, because the reader knows best which windows count. What it read
/// is dropped here.
fn windows(reader: &mut Option<Box<dyn TextReader>>, display: Rect) -> Option<Vec<SeenWindow>> {
    if reader.is_none() {
        *reader = pii_guard_text::reader().ok();
    }
    let reading = reader.as_mut()?.read(&ReadRequest {
        display,
        skip_own_windows: true,
        budget: BUDGET,
        painted: None,
    });
    match reading {
        Ok(reading) => Some(
            reading
                .windows
                .into_iter()
                .filter(|window| !window.is_desktop)
                .map(|window| SeenWindow {
                    id: window.id,
                    app: window.app,
                    frame: window.frame,
                    desktop: None,
                    unreadable: None,
                })
                .collect(),
        ),
        Err(_) => {
            *reader = None;
            None
        }
    }
}

/// Where the installers put the OBS plugin.
fn obs_plugin_places() -> Vec<PathBuf> {
    const NAME: &str = "obs-studio/plugins/pii_guard_obs";
    let Some(dirs) = BaseDirs::new() else {
        return Vec::new();
    };
    if cfg!(target_os = "windows") {
        let shared = env::var_os("ProgramData").map(PathBuf::from);
        shared.into_iter().map(|folder| folder.join(NAME)).collect()
    } else if cfg!(target_os = "macos") {
        vec![dirs.config_dir().join(format!("{NAME}.plugin"))]
    } else {
        let flatpak = dirs.home_dir().join(".var/app/com.obsproject.Studio");
        [
            dirs.data_dir().to_owned(),
            dirs.config_dir().to_owned(),
            flatpak.join("data"),
            flatpak.join("config"),
        ]
        .map(|folder| folder.join(NAME))
        .into()
    }
}
