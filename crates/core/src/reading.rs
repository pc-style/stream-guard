use std::{
    fmt,
    ops::Range,
    time::{Duration, Instant},
};

use crate::Rect;

/// Reads the text that apps expose to the system. A reader stays on the thread that created it.
pub trait TextReader {
    /// Reads every window visible on the display.
    ///
    /// A window that can't be read in full is reported as [`Content::Unreadable`], never as
    /// partial text. An error means the windows themselves could not be listed.
    fn read(&mut self, request: &ReadRequest) -> Result<Reading, ReadError>;

    /// Where `range` of a run from the latest reading sits on screen, one rectangle per line. None
    /// at all when it doesn't show, because it is scrolled away or behind another window.
    /// `None` when the app can't say, or when the text changed since it was read. The frame of the
    /// whole window when the text may be somewhere else than its element.
    fn locate(&mut self, run: RunId, range: Range<usize>) -> Option<Vec<Rect>>;

    /// How far the text in some windows went after the latest reading, as far as `locate` noticed.
    /// `locate` itself gives the places where the text was read.
    fn drifts(&self) -> Vec<Drift> {
        Vec::new()
    }
}

/// How far text in a window went in each direction. Never negative.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Drift {
    /// The [`WindowReading::id`].
    pub window: u64,
    pub left: f64,
    pub right: f64,
    pub up: f64,
    pub down: f64,
}

impl Drift {
    /// Notes that something went from one place to another. Browsers cut off what is out of view, so
    /// the side that went furthest counts.
    pub fn add(&mut self, from: &Rect, to: &Rect) {
        let across = [to.x - from.x, to.right() - from.right()];
        let down = [to.y - from.y, to.bottom() - from.bottom()];
        self.left = across.iter().fold(self.left, |most, by| most.max(-by));
        self.right = across.into_iter().fold(self.right, f64::max);
        self.up = down.iter().fold(self.up, |most, by| most.max(-by));
        self.down = down.into_iter().fold(self.down, f64::max);
    }

    /// Notes that something went out of view at `to`, so how far the text around it went is unknown.
    pub fn add_gone(&mut self, from: &Rect, to: &Rect) {
        // Further than any window is large.
        const FAR: f64 = 100_000.0;
        let mut way = Self::default();
        way.add(from, to);
        let far = |by: f64| if by > 0.0 { FAR } else { 0.0 };
        self.left = self.left.max(far(way.left));
        self.right = self.right.max(far(way.right));
        self.up = self.up.max(far(way.up));
        self.down = self.down.max(far(way.down));
    }

    /// Everywhere that something at `rect` may have gone.
    pub fn applied(&self, rect: &Rect) -> Rect {
        Rect::new(
            rect.x - self.left,
            rect.y - self.up,
            rect.w + self.left + self.right,
            rect.h + self.up + self.down,
        )
    }
}

#[derive(Clone, Debug)]
pub struct ReadRequest {
    /// The desktop area being captured.
    pub display: Rect,
    /// Whether capture leaves out this process's own windows. When it can't, they must be read
    /// like any other window.
    pub skip_own_windows: bool,
    /// How long the whole reading may take. One slow app must not use up the time of the others.
    pub budget: Duration,
    /// The parts of the display that were painted since the last request, for readers that can't
    /// find out themselves. `None` when nobody knows.
    pub painted: Option<Vec<Rect>>,
}

#[derive(Clone, Debug)]
pub struct Reading {
    /// Taken before the first system call, so everything here was on screen at or after it.
    pub started: Instant,
    pub finished: Instant,
    /// Front to back.
    pub windows: Vec<WindowReading>,
}

#[derive(Clone, Debug)]
pub struct WindowReading {
    /// Stable for as long as the window exists.
    pub id: u64,
    pub app: String,
    pub frame: Rect,
    /// The parts of the screen where nothing behind this window can show. Only these take covers
    /// away from the windows behind it, so leave out what the system doesn't say.
    pub solid: Vec<Rect>,
    /// Whether this is a part of the desktop, such as the wallpaper, a panel or the dock, and
    /// not a window of an app the user opened. It is read and covered like any other window.
    pub is_desktop: bool,
    pub content: Content,
}

#[derive(Clone, Debug)]
pub enum Content {
    /// All the text the window shows, in reading order.
    Text(Vec<Run>),
    Unreadable(Unreadable),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreadable {
    /// The app exposes no text.
    NoText,
    /// The app is still building its text, as browsers do after the first request.
    WarmingUp,
    TimedOut,
    Failed,
}

/// A piece of text from one element.
#[derive(Clone)]
pub struct Run {
    pub id: RunId,
    pub text: String,
    /// The element's own rectangle, used when a range can't be located.
    pub frame: Rect,
    /// The system marks this element as a password field.
    pub password: bool,
    /// What the app calls this field, such as "API key".
    pub label: Option<String>,
    /// A number that the element had in the reading before as well, and no other element. `None` when
    /// the reader can't tell, or when `locate` takes the word of the app for where something is.
    pub element: Option<u64>,
}

/// Leaves out the text, so a stray debug log can't leak a secret.
impl fmt::Debug for Run {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Run")
            .field("id", &self.id)
            .field("bytes", &self.text.len())
            .field("frame", &self.frame)
            .field("password", &self.password)
            .finish_non_exhaustive()
    }
}

/// Identifies a run until the next call to [`TextReader::read`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RunId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    PermissionNeeded,
    Unavailable(String),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PermissionNeeded => {
                f.write_str("PII Guard needs permission to read the screen's text")
            }
            Self::Unavailable(reason) => write!(f, "The screen's text can't be read: {reason}"),
        }
    }
}

impl std::error::Error for ReadError {}
