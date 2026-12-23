use std::time::Instant;

use crate::Rect;

/// A captured picture: BGRA, 8 bits per channel, top row first, rows packed without padding.
#[derive(Clone)]
pub struct Frame {
    pub captured: Instant,
    pub width: u32,
    pub height: u32,
    /// The desktop area this picture shows.
    pub desktop: Rect,
    pub pixels: Vec<u8>,
}

impl Frame {
    /// Whether this shows the same part of the desktop, in the same size.
    pub(crate) fn is_like(&self, other: &Self) -> bool {
        (self.width, self.height, self.desktop) == (other.width, other.height, other.desktop)
    }
}
