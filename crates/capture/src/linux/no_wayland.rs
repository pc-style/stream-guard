//! Takes the place of `wayland.rs` in builds without the `wayland` feature.

use std::time::Duration;

use pii_guard_core::Frame;

use crate::{CaptureError, Display, Options};

/// Never exists, because it can't be opened.
pub(super) enum Source {}

impl super::Source for Source {
    fn display(&self) -> &Display {
        match *self {}
    }

    fn wait(&mut self, _: Duration) {
        match *self {}
    }

    fn frame(&mut self) -> Result<Option<Frame>, CaptureError> {
        match *self {}
    }
}

impl Source {
    pub(super) fn open(_: &Options) -> Result<Self, CaptureError> {
        Err(unsupported())
    }
}

pub(super) fn displays() -> Result<Vec<Display>, CaptureError> {
    Err(unsupported())
}

pub(super) fn forget_choice() {}

fn unsupported() -> CaptureError {
    let reason = "it doesn't work on Wayland. Log in to an X11 session instead";
    CaptureError::Failed(reason.into())
}
