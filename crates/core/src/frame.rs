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
