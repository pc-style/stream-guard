use std::time::Instant;

use crate::{Kind, Moved, Rect, Unreadable, Vague};

/// A part of the desktop that viewers must not see.
#[derive(Clone, Debug, PartialEq)]
pub struct Cover {
    pub rect: Rect,
    pub reason: CoverReason,
    /// The window it is in, as [`WindowReading::id`](crate::WindowReading::id).
    pub window: u64,
    pub app: String,
    /// The same for the same secret in the same window across readings, so its cover can follow
    /// it. A keyed hash, so the secret can't be recovered from it.
    pub key: u64,
    /// Stands for the element that shows the secret and all of its text. `None` when nobody knows, or
    /// when that text holds the secret more than once and doesn't say which one this is.
    pub element: Option<u64>,
    /// Whether nobody knows where in the window the text is. Then such covers fill all of it.
    pub anywhere: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoverReason {
    Secret(Kind),
    Window(Unreadable),
}

/// Everything one reading says must be covered.
#[derive(Clone, Debug)]
pub struct CoverSet {
    pub started: Instant,
    /// When this reading was asked for. `started` is earlier when it uses an older answer of an app
    /// again.
    pub asked: Instant,
    pub finished: Instant,
    /// The windows that were open, front to back.
    pub windows: Vec<SeenWindow>,
    pub covers: Vec<Cover>,
    /// The secrets that don't show, because they are scrolled away or behind another window. Their
    /// windows are covered when a frame can't wait for a reading that would know if they do by then.
    pub out_of_view: Vec<Cover>,
    /// The covers of this reading and the one before for secrets that someone typed or deleted in
    /// between. The text around them stayed where it was, so these didn't come from anywhere else.
    pub edited: Vec<Cover>,
    /// What moved while the secrets of this reading were located.
    pub moved: Vec<Moved>,
    /// Where some of them can be apart from their places.
    pub vague: Vec<Vague>,
}

/// A window that was open when a frame was checked.
#[derive(Clone, Debug, PartialEq)]
pub struct SeenWindow {
    pub id: u64,
    pub app: String,
    pub frame: Rect,
    /// For a part of the desktop, such as a panel or the wallpaper, where no other window hides it.
    /// `None` for the windows of apps.
    pub desktop: Option<Vec<Rect>>,
    /// `Some` when its text can't be read, so the whole window is covered.
    pub unreadable: Option<Unreadable>,
}
