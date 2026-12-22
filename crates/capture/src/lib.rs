//! Grabs frames of a display.

use std::fmt;

use pii_guard_core::{Frame, Rect};

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform;

#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    /// Stays the same across restarts, so it can be saved.
    pub id: String,
    pub name: String,
    pub desktop: Rect,
}

#[derive(Clone, Debug)]
pub struct Options {
    /// The main display when `None`.
    pub display_id: Option<String>,
    pub fps: u32,
    /// Frames taller than this are scaled down, keeping their shape.
    pub max_height: u32,
    pub cursor: bool,
}

/// Receives frames on a capture thread. An error means capture has ended.
pub type FrameSink = Box<dyn FnMut(Result<Frame, CaptureError>) + Send>;

/// A running capture, which stops when dropped.
///
/// It sends frames at the requested rate even while the screen is still, because the delay and
/// the covers are timed by frames. It only gives an earlier picture a new capture time when the
/// system has confirmed that nothing changed since.
pub struct Capture(platform::Capture);

impl Capture {
    pub fn start(options: &Options, sink: FrameSink) -> Result<Self, CaptureError> {
        platform::Capture::start(options, sink).map(Self)
    }

    pub fn display(&self) -> &Display {
        self.0.display()
    }

    /// Whether this process's own windows are missing from the frames. When they aren't, a
    /// preview on the same display shows up in its own picture.
    pub fn leaves_out_own_windows(&self) -> bool {
        self.0.leaves_out_own_windows()
    }
}

pub fn displays() -> Result<Vec<Display>, CaptureError> {
    platform::displays()
}

pub fn has_permission() -> bool {
    platform::has_permission()
}

/// Asks the system for permission, or opens the settings page where the user can give it.
pub fn request_permission() {
    platform::request_permission()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureError {
    PermissionNeeded,
    DisplayNotFound,
    Failed(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PermissionNeeded => {
                f.write_str("PII Guard needs permission to record the screen")
            }
            Self::DisplayNotFound => f.write_str("That display isn't connected"),
            Self::Failed(reason) => write!(f, "Screen capture stopped: {reason}"),
        }
    }
}

impl std::error::Error for CaptureError {}
