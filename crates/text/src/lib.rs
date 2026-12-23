//! Reads the text of visible windows through the system's accessibility interface.

use pii_guard_core::{ReadError, TextReader};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod painted;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod scrolled;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform;

/// Creates the reader for this system. Call it on the thread that will use the reader.
pub fn reader() -> Result<Box<dyn TextReader>, ReadError> {
    platform::reader()
}

/// Whether the system lets this process read other apps' text.
pub fn has_permission() -> bool {
    platform::has_permission()
}

/// Asks the system for that permission, or opens the settings page where the user can give it.
pub fn request_permission() {
    platform::request_permission()
}
