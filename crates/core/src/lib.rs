//! Finding private text and covering it in delayed frames. See `docs/architecture.md`.

mod buffer;
mod config;
mod cover;
mod detect;
mod fill;
mod follow;
mod frame;
mod geometry;
mod pages;
mod paint;
mod reading;
mod scan;
mod timeline;

pub use buffer::{DelayBuffer, HeldFrame};
pub use config::{Config, DuplicatePhrase, OnSecret};
pub use cover::{Cover, CoverReason, CoverSet, SeenWindow};
pub use detect::{Detector, Found, Kind};
pub use fill::{Ahead, Filler, Loose};
pub use frame::Frame;
pub use geometry::Rect;
pub use pages::Sight;
pub use paint::{paint_all, paint_covers, paint_matched};
pub use reading::{
    Content, Moved, Places, ReadError, ReadRequest, Reading, Run, RunId, TextReader, Unreadable,
    Vague, WindowReading,
};
pub use scan::Scanner;
pub use timeline::{Timeline, Verdict};
