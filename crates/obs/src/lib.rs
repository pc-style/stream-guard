//! The PII Guard source for OBS Studio.
//!
//! OBS loads this library and calls the `obs_module_*` functions below.

mod api;
mod feed;
mod source;
mod status;

use std::{
    ffi::{c_char, c_void},
    panic::{self, AssertUnwindSafe},
};

use api::{Level, log};

/// Runs `f` so that a panic can't reach OBS, which would end it. The panic hook has logged it.
fn guard<T>(f: impl FnOnce() -> T) -> Option<T> {
    panic::catch_unwind(AssertUnwindSafe(f)).ok()
}

/// OBS requires this. The pointer is only needed for translations and data files.
#[unsafe(no_mangle)]
pub extern "C" fn obs_module_set_pointer(_module: *mut c_void) {}

#[unsafe(no_mangle)]
pub extern "C" fn obs_module_ver() -> u32 {
    api::OLDEST_OBS
}

#[unsafe(no_mangle)]
pub extern "C" fn obs_module_load() -> bool {
    guard(|| {
        // The standard message can quote text from the screen. This only affects this library,
        // which has its own copy of the standard library.
        panic::set_hook(Box::new(|info| {
            let place = info.location().map(ToString::to_string).unwrap_or_default();
            log(Level::Error, &format!("Please report this bug: {place}"));
        }));
        // Without libobs there is no log to write to. OBS says that the plugin did not load.
        if api::connect().is_err() {
            return false;
        }
        api::register(&source::INFO);
        log(
            Level::Normal,
            concat!("Version ", env!("CARGO_PKG_VERSION")),
        );
        true
    })
    .unwrap_or(false)
}

#[unsafe(no_mangle)]
pub extern "C" fn obs_module_unload() {
    guard(feed::stop_all);
}

#[unsafe(no_mangle)]
pub extern "C" fn obs_module_name() -> *const c_char {
    c"PII Guard".as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn obs_module_description() -> *const c_char {
    c"Shows a display with private text covered".as_ptr()
}
