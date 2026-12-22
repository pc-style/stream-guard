//! Takes pictures of a macOS screen. Only the system can do that, in the one way that the product
//! uses as well, so a fault in the capture itself goes unnoticed here.

use std::{
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use pii_guard_capture::{Capture, CaptureError, Options};
use pii_guard_core::Frame;

use crate::Failure;

/// Longer than the first picture takes.
const START: Duration = Duration::from_secs(5);

pub struct Screen {
    pub width: u16,
    pub height: u16,
    _capture: Capture,
    frames: Receiver<Result<Frame, CaptureError>>,
    latest: Vec<u8>,
}

impl Screen {
    pub fn open() -> Result<Self, Failure> {
        let displays = pii_guard_capture::displays().map_err(|e| format!("{e:?}"))?;
        let main = displays.first().ok_or("there is no display")?;
        // In points, so that a square of the marker is as large as the page says.
        let (width, height) = (main.desktop.w as u16, main.desktop.h as u16);
        let options = Options {
            display_id: Some(main.id.clone()),
            fps: 60,
            max_height: height.into(),
            cursor: false,
        };
        let (sender, frames) = mpsc::channel();
        let sink = Box::new(move |frame| {
            // The other side only ends together with the capture.
            let _ = sender.send(frame);
        });
        let capture = Capture::start(&options, sink).map_err(|e| format!("{e:?}"))?;
        let mut screen = Self {
            width,
            height,
            _capture: capture,
            frames,
            latest: Vec::new(),
        };
        screen
            .grab_change(START)?
            .ok_or("the system sends no pictures")?;
        Ok(screen)
    }

    /// The whole screen as soon as something is drawn, with the time of the change, or `None` when
    /// nothing was within `limit`.
    pub fn grab_change(&mut self, limit: Duration) -> Result<Option<(Instant, Vec<u8>)>, Failure> {
        let until = Instant::now() + limit;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let frame = match self.frames.recv_timeout(left) {
                Ok(frame) => frame.map_err(|e| format!("{e:?}"))?,
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => return Err("the capture ended".into()),
            };
            if frame.pixels != self.latest {
                self.latest = frame.pixels;
                return Ok(Some((frame.captured, self.latest.clone())));
            }
        }
    }

    /// The whole screen now, as BGRA with no padding.
    pub fn grab(&mut self) -> Result<Vec<u8>, Failure> {
        while self.grab_change(Duration::ZERO)?.is_some() {}
        Ok(self.latest.clone())
    }
}
