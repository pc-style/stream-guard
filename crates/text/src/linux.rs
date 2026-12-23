//! Reads window text through AT-SPI, and finds the windows through X11.

use std::{
    collections::HashMap,
    env,
    ops::Range,
    process,
    time::{Duration, Instant},
};

use futures_util::future::join_all;
use pii_guard_core::{
    Content, ReadError, ReadRequest, Reading, Rect, Run, RunId, TextReader, Unreadable, Vague,
    WindowReading,
};
use x11rb::protocol::xproto::Window as WindowId;
use zbus::{names::OwnedUniqueName, zvariant::OwnedObjectPath};

#[path = "linux/app.rs"]
mod app;
#[path = "linux/bus.rs"]
mod bus;
#[path = "linux/look.rs"]
mod look;
#[path = "linux/page.rs"]
mod page;
#[path = "linux/role.rs"]
mod role;
#[path = "linux/windows.rs"]
mod windows;

use app::{App, Contents, Page, Piece};
use bus::{Bus, Failure, before};
use page::Pages;
use windows::{Desktop, Shown, Window};

/// How long an app may take to connect to the accessibility bus and fill its window, before a
/// window without text counts as one that has none.
const START_UP: Duration = Duration::from_secs(5);

/// How long a web page's text must stay the same size before it counts as complete.
const SETTLED_FOR: Duration = Duration::from_millis(150);

/// Pages that never stop changing count as complete after this.
const SETTLE_AT_MOST: Duration = Duration::from_secs(2);

/// How long an app may take to say where a secret is.
const LOCATE_WITHIN: Duration = Duration::from_millis(150);

/// How long to spend per reading on making sure that fields are where Chromium says.
const CHECK_FIELDS_WITHIN: Duration = Duration::from_millis(100);

/// How long to spend on asking Chromium to update its pages. It takes about 1 ms.
const REFRESH_WITHIN: Duration = Duration::from_millis(20);

/// How often to start over when a window changes while it is being read.
const ATTEMPTS: usize = 4;

pub(crate) fn reader() -> Result<Box<dyn TextReader>, ReadError> {
    if env::var_os("WAYLAND_DISPLAY").is_some() {
        return Err(ReadError::Unavailable(
            "Wayland doesn't tell apps where windows are. Log in to an X11 session instead".into(),
        ));
    }
    let desktop = Desktop::connect().map_err(ReadError::Unavailable)?;
    let bus = Bus::connect()
        .map_err(|error| ReadError::Unavailable(format!("no accessibility bus: {error}")))?;
    Ok(Box::new(Reader {
        desktop,
        bus,
        apps: HashMap::new(),
        watched: HashMap::new(),
        pages: HashMap::new(),
        pieces: Vec::new(),
    }))
}

/// Linux has no such permission.
pub(crate) fn has_permission() -> bool {
    true
}

pub(crate) fn request_permission() {}

struct Reader {
    desktop: Desktop,
    bus: Bus,
    apps: HashMap<OwnedUniqueName, App>,
    watched: HashMap<WindowId, Watched>,
    /// The web pages in the windows of Chromium apps.
    pages: HashMap<WindowId, Pages>,
    /// Where the runs of the latest reading came from, in the order of their ids. `None` for
    /// titles, which no app can place.
    pieces: Vec<Option<Source>>,
}

/// A piece, and the window it was read from.
struct Source {
    window: Shown,
    piece: Piece,
}

/// What earlier readings said about a window.
struct Watched {
    /// When the window, or the page in it, was first seen.
    since: Instant,
    page: Option<OwnedObjectPath>,
    /// The number of pieces and bytes, and when they last changed.
    size: ((usize, usize), Instant),
    settled: bool,
}

/// What came of reading one window.
enum Outcome {
    Read(Contents),
    /// Its app isn't on the accessibility bus, or says nothing about this window.
    Unknown,
    /// It changed while being read.
    Changed,
    /// Its app gave an answer that makes no sense, or far too long.
    Broken,
    TimedOut,
}

impl TextReader for Reader {
    fn read(&mut self, request: &ReadRequest) -> Result<Reading, ReadError> {
        let started = Instant::now();
        let deadline = started + request.budget;
        let skipped = request.skip_own_windows.then(process::id);

        self.note_painted();
        for pages in self.pages.values_mut() {
            pages.start_reading();
        }
        let mut outcomes: HashMap<WindowId, Outcome> = HashMap::new();
        let mut windows = Vec::new();
        for _ in 0..ATTEMPTS {
            windows = self
                .desktop
                .windows(&request.display, skipped)
                .map_err(|error| ReadError::Unavailable(format!("X11: {error}")))?;
            let missing: Vec<Window> = windows
                .iter()
                .filter(|window| !matches!(outcomes.get(&window.id), Some(Outcome::Read(_))))
                .cloned()
                .collect();
            if missing.is_empty() {
                break;
            }
            outcomes.extend(self.read_windows(&missing, deadline)?);
            let changed = windows
                .iter()
                .any(|window| matches!(outcomes.get(&window.id), Some(Outcome::Changed)));
            if !changed || Instant::now() >= deadline {
                break;
            }
        }

        self.pieces.clear();
        self.watched
            .retain(|id, _| windows.iter().any(|window| window.id == *id));
        self.pages
            .retain(|id, _| windows.iter().any(|window| window.id == *id));
        let check_until = deadline.min(Instant::now() + CHECK_FIELDS_WITHIN);
        let has_stage = windows.last().is_some_and(|window| window.is_stage);
        let mut windows: Vec<WindowReading> = windows
            .into_iter()
            .map(|window| {
                let outcome = outcomes.remove(&window.id).unwrap_or(Outcome::Unknown);
                let read = self.judge(&window, outcome);
                let content = match read.and_then(|pieces| self.recheck(&window, pieces, deadline))
                {
                    Ok(pieces) => Content::Text(self.runs(&window, pieces, check_until)),
                    Err(reason) => Content::Unreadable(reason),
                };
                WindowReading {
                    id: window.id.into(),
                    app: window.app,
                    frame: window.frame,
                    solid: window.solid,
                    is_desktop: window.is_stage,
                    content,
                }
            })
            .collect();
        // The stage is listed last, but it is in front of everything.
        if has_stage {
            windows.rotate_right(1);
        }
        let finished = Instant::now();
        self.note_painted();
        self.refresh_pages(&windows);
        Ok(Reading {
            started,
            finished,
            windows,
        })
    }

    fn locate(&mut self, run: RunId, range: Range<usize>) -> Option<Vec<Rect>> {
        let source = self.pieces.get(usize::try_from(run.0).ok()?)?.as_ref()?;
        let (bus, piece, window) = (&self.bus, &source.piece, &source.window);
        let deadline = Instant::now() + LOCATE_WITHIN;
        if piece.is_chromium {
            let pages = self.pages.entry(window.id).or_default();
            let place = pages.locate(bus, &self.desktop, window, piece, range);
            let places = bus.run(before(deadline, place)).flatten();
            let places = places.filter(|places| *places != page::rows(&window.frame));
            let places = places.unwrap_or_else(|| vec![window.frame]);
            // It was in view when it was read.
            return Some(places).filter(|places| !places.is_empty());
        }
        let places = bus
            .run(before(deadline, app::locate(bus, piece, range)))
            .flatten()
            .filter(|places| !places.is_empty());
        // The element's own place is no use when its text is somewhere else.
        if places.is_none() && !piece.fits_its_frame() {
            return Some(vec![window.frame]);
        }
        places
    }

    fn vague(&self) -> Vec<Vague> {
        let pages = self.pages.iter();
        let vague = pages.flat_map(|(&id, pages)| {
            let window = id.into();
            pages.vague.iter().map(move |&area| Vague { window, area })
        });
        vague.collect()
    }
}

impl Reader {
    /// Takes note of what was painted in the windows with web pages.
    fn note_painted(&mut self) {
        let windows: Vec<WindowId> = self.pages.keys().copied().collect();
        for (window, parts) in self.desktop.painted(&windows) {
            if let Some(pages) = self.pages.get_mut(&window) {
                pages.painted(&parts);
            }
        }
    }

    /// Has Chromium notice what moved in its pages, where something was painted.
    fn refresh_pages(&mut self, windows: &[WindowReading]) {
        let bus = &self.bus;
        let refreshed = self.pages.iter_mut().filter_map(|(id, pages)| {
            let window = windows.iter().find(|w| w.id == u64::from(*id))?;
            // An app that doesn't answer has enough to do.
            let is_late = matches!(window.content, Content::Unreadable(Unreadable::TimedOut));
            (!is_late).then(|| pages.refresh(bus))
        });
        let deadline = Instant::now() + REFRESH_WITHIN;
        bus.run(before(deadline, join_all(refreshed)));
    }

    fn read_windows(
        &mut self,
        windows: &[Window],
        deadline: Instant,
    ) -> Result<HashMap<WindowId, Outcome>, ReadError> {
        let (bus, apps) = (&self.bus, &mut self.apps);
        bus.run(async {
            let listed = match before(deadline, bus.apps()).await {
                Some(Ok(listed)) => listed,
                _ => {
                    return Err(ReadError::Unavailable(
                        "the accessibility service doesn't answer".into(),
                    ));
                }
            };
            apps.retain(|name, _| listed.iter().any(|root| root.app == *name));
            let new = listed
                .into_iter()
                .filter(|root| !apps.contains_key(&root.app))
                .collect::<Vec<_>>();
            let new = join_all(new.into_iter().map(|root| App::new(bus, root)));
            for app in before(deadline, new).await.into_iter().flatten().flatten() {
                apps.insert(app.root.app.clone(), app);
            }

            let mut outcomes: HashMap<WindowId, Outcome> = windows
                .iter()
                .map(|window| (window.id, Outcome::Unknown))
                .collect();
            let reads = apps.values_mut().filter_map(|app| {
                let own: Vec<Window> = windows
                    .iter()
                    .filter(|window| window.process == Some(app.process))
                    .cloned()
                    .collect();
                (!own.is_empty()).then_some((app, own))
            });
            let reads = reads.map(async |(app, own)| {
                let result = before(deadline, app.read(bus, &own)).await;
                (own, result)
            });
            for (own, mut result) in join_all(reads).await {
                for window in own {
                    let outcome = match &mut result {
                        Some(Ok(contents)) => match contents.remove(&window.id) {
                            Some(contents) => Outcome::Read(contents),
                            None => Outcome::Unknown,
                        },
                        Some(Err(Failure::Refused)) => Outcome::Changed,
                        Some(Err(Failure::Broken)) => Outcome::Broken,
                        None => Outcome::TimedOut,
                    };
                    outcomes.insert(window.id, outcome);
                }
            }
            Ok(outcomes)
        })
    }

    /// Whether the window's text can be relied on, given what was seen of it so far.
    fn judge(&mut self, window: &Window, outcome: Outcome) -> Result<Vec<Piece>, Unreadable> {
        let now = Instant::now();
        let watched = self.watched.entry(window.id).or_insert(Watched {
            since: now,
            page: None,
            size: ((0, 0), now),
            settled: false,
        });
        let mut contents = match outcome {
            Outcome::Read(contents) => contents,
            Outcome::Unknown if now - watched.since < START_UP => {
                return Err(Unreadable::WarmingUp);
            }
            Outcome::Unknown => return Err(Unreadable::NoText),
            Outcome::Changed | Outcome::Broken => return Err(Unreadable::Failed),
            Outcome::TimedOut => return Err(Unreadable::TimedOut),
        };
        if contents.hides_text {
            return Err(Unreadable::NoText);
        }
        if !contents.documents.is_empty() {
            self.pages
                .entry(window.id)
                .or_default()
                .update(&window.frame, &mut contents);
        }
        let (page, page_has_text) = match contents.page {
            Page::None => (None, true),
            Page::Missing => (None, false),
            Page::Shown { document, has_text } => (Some(document), has_text),
        };
        if page != watched.page {
            watched.page = page;
            watched.since = now;
            watched.settled = false;
        }
        // The stage is empty while a window fills the screen.
        if contents.pieces.is_empty() && !window.is_stage || !page_has_text {
            watched.settled = false;
            return Err(if now - watched.since < START_UP {
                Unreadable::WarmingUp
            } else {
                Unreadable::NoText
            });
        }
        // Everything but a web page is described by the app as soon as it shows.
        if watched.page.is_some() && !watched.settled {
            let bytes = contents.pieces.iter().map(|piece| piece.text.len()).sum();
            let size = (contents.pieces.len(), bytes);
            if watched.size.0 != size {
                watched.size = (size, now);
            }
            watched.settled =
                now - watched.size.1 >= SETTLED_FOR || now - watched.since >= SETTLE_AT_MOST;
            if !watched.settled {
                return Err(Unreadable::WarmingUp);
            }
        }
        Ok(contents.pieces)
    }

    /// Makes sure that the secrets of earlier readings are where Chromium says now.
    fn recheck(
        &mut self,
        window: &Window,
        pieces: Vec<Piece>,
        deadline: Instant,
    ) -> Result<Vec<Piece>, Unreadable> {
        let (bus, desktop, shown) = (&self.bus, &self.desktop, window.shown());
        let Some(pages) = self.pages.get_mut(&window.id) else {
            return Ok(pieces);
        };
        let check = pages.finds_known(bus, desktop, &shown, &pieces);
        match bus.run(before(deadline, check)) {
            Some(true) => Ok(pieces),
            Some(false) => Err(Unreadable::Failed),
            None => Err(Unreadable::TimedOut),
        }
    }

    /// Whether a field that is covered as a whole is where it says. Text gets checked when it is
    /// located.
    fn confirms(&mut self, window: &Window, piece: &Piece, deadline: Instant) -> bool {
        let is_covered_whole = piece.role == role::PASSWORD_TEXT || piece.label.is_some();
        let Some(pages) = self.pages.get_mut(&window.id) else {
            return true;
        };
        // With many fields, the rest has to wait for a later reading.
        !is_covered_whole
            || Instant::now() >= deadline
            || self
                .bus
                .run(before(
                    deadline,
                    pages.confirms(&self.bus, &self.desktop, &window.shown(), piece),
                ))
                .unwrap_or(true)
    }

    /// Numbers the pieces of a window, starting with the title that the window manager draws.
    fn runs(&mut self, window: &Window, mut pieces: Vec<Piece>, check_until: Instant) -> Vec<Run> {
        for piece in &mut pieces {
            if !self.confirms(window, piece, check_until) {
                piece.frame = window.frame;
            }
        }
        let title = window
            .title_bar()
            .filter(|_| !window.title.trim().is_empty())
            .map(|frame| (window.title.clone(), frame, false, None, None));
        let pieces = pieces.into_iter().map(|piece| {
            let password = piece.role == role::PASSWORD_TEXT;
            let (text, label) = (piece.text.clone(), piece.label.clone());
            (text, piece.frame, password, label, Some(piece))
        });
        title
            .into_iter()
            .chain(pieces)
            .map(|(text, frame, password, label, piece)| {
                let id = RunId(self.pieces.len() as u32);
                self.pieces.push(piece.map(|piece| Source {
                    window: window.shown(),
                    piece,
                }));
                Run {
                    id,
                    text,
                    frame,
                    password,
                    label,
                    element: None,
                }
            })
            .collect()
    }
}
