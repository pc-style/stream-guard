//! Taking pictures of the screen isn't written for this system.

use std::time::{Duration, Instant};

use crate::Failure;

pub struct Screen {
    pub width: u16,
    pub height: u16,
}

impl Screen {
    pub fn open() -> Result<Self, Failure> {
        Err("the leak test only runs on Linux with X11 and on macOS".into())
    }

    pub fn grab_change(&mut self, _limit: Duration) -> Result<Option<(Instant, Vec<u8>)>, Failure> {
        Err("the leak test only runs on Linux with X11 and on macOS".into())
    }

    pub fn grab(&mut self) -> Result<Vec<u8>, Failure> {
        Err("the leak test only runs on Linux with X11 and on macOS".into())
    }
}
