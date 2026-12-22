//! The status line in the source's properties.

use std::env;

use pii_guard_engine::{CaptureError, ReadError};

use crate::api::Level;

#[derive(Clone, PartialEq)]
pub enum Status {
    Hidden,
    Starting,
    Working {
        whole_windows: bool,
    },
    Unchecked,
    WaitingForUser {
        clear: bool,
    },
    NoCapture(CaptureError),
    NoText(ReadError),
    /// The settings file can't be used, and why.
    Settings(String),
    /// The engine runs but sends nothing.
    Silent,
    /// The engine panicked.
    Broken,
}

impl Status {
    /// Whether nothing shows until the user does something.
    pub fn needs_user(&self) -> bool {
        matches!(self, Self::WaitingForUser { .. }) || matches!(self.describe().0, Level::Error)
    }

    /// What is wrong and what to do about it.
    pub fn describe(&self) -> (Level, String) {
        let (level, text) = match self {
            Self::Hidden => (
                Level::Normal,
                "Off, because no visible scene shows this source.",
            ),
            Self::Starting => (
                Level::Normal,
                "Starting. The picture appears after the delay.",
            ),
            Self::Working {
                whole_windows: false,
            } => (Level::Normal, "Working. Private text is covered."),
            Self::Working {
                whole_windows: true,
            } => (
                Level::Warning,
                "Working. A window is covered completely when its text can't be read.",
            ),
            Self::Unchecked => (
                Level::Warning,
                "The picture is covered when its text can't be read in time. If this keeps \
                 happening, set a longer delay.",
            ),
            Self::WaitingForUser { clear: false } => (
                Level::Warning,
                "Private text is on your screen, so everything is covered. Close it, and a button \
                 to show the picture again appears here.",
            ),
            Self::WaitingForUser { clear: true } => (
                Level::Warning,
                "The private text is gone. Press the button below to show the picture again.",
            ),
            Self::NoCapture(error) => return (Level::Error, no_capture(error)),
            Self::NoText(error) => return (Level::Error, no_text(error)),
            Self::Settings(reason) => {
                return (
                    Level::Error,
                    format!(
                        "Everything is covered, because your PII Guard settings can't be read. \
                         {reason}"
                    ),
                );
            }
            Self::Silent => (
                Level::Error,
                "The display sends no picture. Trying again. If this keeps happening, choose \
                 another display above.",
            ),
            Self::Broken => (
                Level::Error,
                "PII Guard has a bug and is starting again. Please report it with your OBS log.",
            ),
        };
        (level, text.into())
    }
}

fn no_capture(error: &CaptureError) -> String {
    match error {
        CaptureError::PermissionNeeded if cfg!(target_os = "macos") => {
            "OBS is not allowed to record the screen. Turn on OBS in System Settings > Privacy & \
             Security > Screen & System Audio Recording, then restart OBS."
                .into()
        }
        CaptureError::PermissionNeeded if cfg!(target_os = "linux") => {
            "You have not shared a screen. Hide this source, show it again, and choose a screen \
             when your desktop asks."
                .into()
        }
        CaptureError::DisplayNotFound => {
            "That display isn't connected. Connect it, or choose another one above.".into()
        }
        error => format!("{error}. Trying again."),
    }
}

fn no_text(error: &ReadError) -> String {
    match error {
        ReadError::PermissionNeeded if cfg!(target_os = "macos") => {
            "OBS is not allowed to read the text on your screen. Turn on OBS in System Settings > \
             Privacy & Security > Accessibility, or add it there with the plus button. Then \
             restart OBS."
                .into()
        }
        // Flatpak hides the bus that apps share their text on. On Wayland, that isn't the reason.
        _ if env::var_os("FLATPAK_ID").is_some() && env::var_os("WAYLAND_DISPLAY").is_none() => {
            "Flatpak keeps OBS from reading the text on your screen. To allow it, run this in a \
             terminal and restart OBS:\nflatpak override --user --filesystem=xdg-run/at-spi \
             com.obsproject.Studio"
                .into()
        }
        error => format!("{error}."),
    }
}
