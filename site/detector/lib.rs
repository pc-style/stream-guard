//! Finds secrets in the text that visitors type into the website's demo.
//!
//! The page writes UTF-8 to [`reserve`]'s buffer and calls [`find`]. Nothing leaves the browser.

use std::sync::{LazyLock, Mutex, PoisonError};

use pii_guard_core::{Detector, Kind};

static DETECTOR: LazyLock<Detector> = LazyLock::new(|| Detector::new(&Kind::ALL.into(), &[]));
static TEXT: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static FOUND: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// A buffer for `bytes` bytes of text.
#[unsafe(no_mangle)]
pub extern "C" fn reserve(bytes: usize) -> *mut u8 {
    let mut text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    text.clear();
    text.resize(bytes, 0);
    text.as_mut_ptr()
}

/// The number of secrets in the buffer, then the start, end and [`Kind`] of each. The positions
/// count UTF-16 units, as JavaScript does.
#[unsafe(no_mangle)]
pub extern "C" fn find() -> *const u32 {
    let text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    let text = String::from_utf8_lossy(&text);
    let units = |end: usize| text[..end].encode_utf16().count() as u32;
    let secrets = DETECTOR.find(&text);

    let mut found = FOUND.lock().unwrap_or_else(PoisonError::into_inner);
    found.clear();
    found.push(secrets.len() as u32);
    for secret in secrets {
        found.extend([
            units(secret.range.start),
            units(secret.range.end),
            secret.kind as u32,
        ]);
    }
    found.as_ptr()
}
