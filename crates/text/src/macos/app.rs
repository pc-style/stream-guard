//! One app: which of its elements belongs to which window, and what those windows show.

use std::{
    collections::HashMap,
    mem,
    path::Path,
    sync::LazyLock,
    time::{Duration, Instant},
};

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSRunningApplication;
use objc2_core_graphics::kCGDesktopWindowLevel;
use pii_guard_core::{Rect, Unreadable};

use super::{
    ax::{self, Element, Limits, Names, Stop},
    changes,
    page::{self, Page},
    piece::Piece,
    screen::Window,
    text::{Settling, WARM_UP, contains, sideways},
    walk::{Found, is_same_place, walk},
};

/// How long a window may still show what it said last after its app has closed it. Menus fade out.
const FADE: Duration = Duration::from_millis(500);

/// Larger than any icon in the menu bar. One that nobody describes can show text.
const TALLEST_ICON: f64 = 50.0;

/// How long Safari may take to add a new page to its elements.
const PAGE_APPEARS: Duration = Duration::from_secs(1);

/// How long apps and windows that no longer show are remembered.
pub(super) const FORGET: Duration = Duration::from_secs(60);

/// How often to make sure that an app still describes its pages. Another program that turned that
/// on turns it off for everyone when it closes.
///
/// Chromium starts only when nobody has set its switch for two seconds. The app and the OBS source
/// may both be setting it, so this must be more than twice as long.
const ASK_AGAIN: Duration = Duration::from_secs(5);

/// How long an app may take to turn its accessibility support off again.
const RESTORE: Duration = Duration::from_millis(100);

/// How far apart two positions of the same thing may be, in points.
const SLACK: f64 = 3.0;

/// What matters about how an app was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Built on Electron, which has a switch of its own for apps like this one.
    Electron,
    /// Chrome and the browsers and apps made from it.
    Chromium,
    /// VS Code and the editors made from it. The lines they paint are hidden from everyone who
    /// asks. Switching their accessibility on would only change how the editor looks.
    VsCode,
    /// Its windows show pages, which take a moment to appear.
    Safari,
    /// Draws the menu bar since macOS 27.
    MenuBar,
    /// Another part of the desktop. These describe everything they show, and often keep an empty
    /// window over the whole screen.
    Desktop,
    Other,
}

pub(super) struct App {
    pid: i32,
    element: Element,
    kind: Kind,
    /// When the app was last asked to describe its pages.
    asked: Option<Instant>,
    /// The switch that this reader turned on, to turn off again.
    switched_on: Option<&'static str>,
    /// How many readings in a row it took too long for.
    strikes: u32,
    /// Elements that hold a lot.
    large: Vec<Element>,
    windows: HashMap<u32, Known>,
    /// Counts the readings of pages, so that each asks at other points.
    round: u32,
}

/// What earlier readings found out about a window.
struct Known {
    /// When it was last on the display.
    seen: Instant,
    root: Option<Element>,
    /// The web pages in the window. Other pages have to settle again.
    pages: Vec<Element>,
    /// Where the window shows them.
    page_area: Option<Rect>,
    /// Whether something in them wasn't where the app said.
    lost: bool,
    /// Where in the window the texts in them were, also those out of view.
    corners: HashMap<Element, (f64, f64)>,
    /// Whether they had all finished loading.
    loaded: bool,
    settling: Settling,
    last: Option<Last>,
}

/// What a window showed when it was last read in full.
struct Last {
    read_at: Instant,
    frame: Rect,
    behind: Vec<Rect>,
    /// The latest change that the app had reported by then.
    changes: Option<u64>,
    pieces: Vec<Piece>,
}

/// How to read, the same for all apps.
pub(super) struct Job {
    pub(super) display: Rect,
    /// Where the windows of this process are.
    pub(super) own: Vec<Rect>,
    pub(super) deadline: Instant,
    pub(super) budget: Duration,
    /// How long an answer about a window without changes may be used again.
    pub(super) reuse: Duration,
    /// The parts of the display that were painted a moment ago, when that is known.
    pub(super) painted: Option<Vec<Rect>>,
}

pub(super) struct Answer {
    pub(super) window: u32,
    /// When the app was asked, which is earlier than this reading for a window without changes.
    pub(super) read_at: Instant,
    pub(super) content: Result<Vec<Piece>, Unreadable>,
}

impl Job {
    fn is_painted(&self, area: &Rect) -> bool {
        let parts = self.painted.as_ref();
        parts.is_none_or(|parts| parts.iter().any(|part| part.intersection(area).is_some()))
    }
}

impl App {
    pub(super) fn new(pid: i32) -> Self {
        Self {
            pid,
            element: Element::application(pid),
            kind: kind(pid),
            asked: None,
            switched_on: None,
            strikes: 0,
            large: Vec::new(),
            windows: HashMap::new(),
            round: 0,
        }
    }

    fn is_chromium(&self) -> bool {
        matches!(self.kind, Kind::Electron | Kind::Chromium)
    }

    pub(super) fn draws_menu_bar(&self) -> bool {
        self.kind == Kind::MenuBar
    }

    /// Tells the app which of its elements a window shows, when that is known already.
    pub(super) fn set_root(&mut self, window: u32, root: Element) {
        let known = self.known(window);
        if known.root.as_ref() != Some(&root) {
            known.root = Some(root);
            known.last = None;
        }
    }

    /// Notes that something in a window isn't where the app said, so that the next reading looks for it.
    pub(super) fn lose(&mut self, window: u32) {
        let known = self.known(window);
        known.lost = true;
        known.last = None;
    }

    fn known(&mut self, window: u32) -> &mut Known {
        self.windows.entry(window).or_insert_with(|| Known {
            seen: Instant::now(),
            root: None,
            pages: Vec::new(),
            page_area: None,
            lost: false,
            corners: HashMap::new(),
            loaded: false,
            settling: Settling::new(Instant::now()),
            last: None,
        })
    }

    /// Notes which windows show on the display now. The others are remembered for a while, so that
    /// the text of a window that was only hidden doesn't have to settle again.
    pub(super) fn keep(&mut self, windows: &[Window]) {
        let now = Instant::now();
        self.windows.retain(|id, known| {
            if windows.iter().any(|window| window.id == *id) {
                known.seen = now;
            } else {
                // It can come back with other text.
                known.last = None;
            }
            now.saturating_duration_since(known.seen) < FORGET
        });
    }

    /// Reads those of the app's windows that show on the display.
    pub(super) fn read(&mut self, windows: &[Window], job: &Job) -> Vec<Answer> {
        self.keep(windows);
        let mut answers = Vec::new();
        let mut left = Vec::new();
        for window in windows {
            match self.known_answer(window, job) {
                Some(answer) => answers.push(answer),
                None => left.push(window),
            }
        }
        if left.is_empty() {
            return answers;
        }

        // One call gets at most half of the time, so a page that hangs leaves some for the other
        // windows. An app that keeps hanging gets less, so that it doesn't slow down every reading.
        // Every fourth time it gets the full time again, in case it is only slow.
        let limits = Limits {
            deadline: job.deadline,
            call: job.budget / 2 / (1 << (self.strikes % 4)),
        };
        let ready = self
            .wake(limits)
            .and_then(|()| self.find_roots(&left, limits));
        let mut timed_out = false;
        // Reading a window can turn up the element of another one, such as its sheet. So the
        // windows without an element have to wait.
        for is_last_round in [false, true] {
            for window in mem::take(&mut left) {
                let read_at = Instant::now();
                let answer = |content| Answer {
                    window: window.id,
                    read_at,
                    content,
                };
                let root = ready.and_then(|()| self.root(window, is_last_round, job, limits));
                let answer = match root {
                    Ok(Some(root)) => self.read_window(&root, window, windows, job, limits),
                    Ok(None) if !is_last_round => {
                        left.push(window);
                        continue;
                    }
                    Ok(None) => match self.fading(window) {
                        Some(last) => last,
                        // An empty window over the whole screen, such as the one that waits for
                        // notifications.
                        None if self.kind == Kind::Desktop
                            && window.layer > 0
                            && contains(&window.frame, &job.display) =>
                        {
                            answer(Ok(vec![]))
                        }
                        None => answer(Err(Unreadable::NoText)),
                    },
                    Err(stop) => answer(Err(stop.into())),
                };
                timed_out |= matches!(answer.content, Err(Unreadable::TimedOut));
                answers.push(answer);
            }
        }
        self.strikes = if timed_out {
            self.strikes.wrapping_add(1)
        } else {
            0
        };
        answers
    }

    /// What a window shows, when that is clear without asking the app.
    fn known_answer(&self, window: &Window, job: &Job) -> Option<Answer> {
        let now = Instant::now();
        let answer = |content| Answer {
            window: window.id,
            read_at: now,
            content,
        };
        if self.kind == Kind::Desktop && window.layer <= kCGDesktopWindowLevel {
            // The wallpaper.
            return Some(answer(Ok(vec![])));
        }
        if self.kind == Kind::VsCode && window.layer == 0 {
            return Some(answer(Err(Unreadable::NoText)));
        }
        let last = self.windows.get(&window.id)?.last.as_ref()?;
        let is_unchanged = last.changes.is_some()
            && last.changes == changes::latest(self.pid)
            && last.frame == window.frame
            && last.behind == window.behind
            && now.saturating_duration_since(last.read_at) < job.reuse
            // Chromium doesn't report everything that moves.
            && !(self.is_chromium() && job.is_painted(&window.frame));
        is_unchanged.then(|| last.answer(window))
    }

    /// What a window said last, when its app has just closed it.
    fn fading(&self, window: &Window) -> Option<Answer> {
        let last = self.windows.get(&window.id)?.last.as_ref()?;
        (last.read_at.elapsed() < FADE).then(|| last.answer(window))
    }

    /// Asks a browser to describe its pages, which it only does when someone wants to know.
    /// Something else can switch that off again.
    fn wake(&mut self, limits: Limits) -> Result<(), Stop> {
        let switch = match self.kind {
            _ if self.asked.is_some_and(|at| at.elapsed() < ASK_AGAIN) => return Ok(()),
            Kind::Electron => "AXManualAccessibility",
            // Also makes window managers move its windows slowly. Without it, Chrome gives text
            // but no places in it, so a secret would hide the whole paragraph around it.
            Kind::Chromium => "AXEnhancedUserInterface",
            _ => return Ok(()),
        };
        let is_on = match self.element.get(switch, limits) {
            Err(Stop::TimedOut) => return Err(Stop::TimedOut),
            // Its switch always reads off.
            _ if self.kind == Kind::Electron => self.places_letters(limits),
            Ok(value) => value.and_then(|value| ax::truth(&value)) == Some(true),
            Err(_) => false,
        };
        if !is_on {
            // Noted first, because an app that answers too late may still have done it.
            self.switched_on = Some(switch);
            if self.element.set(switch, true, limits) == Err(Stop::TimedOut) {
                return Err(Stop::TimedOut);
            }
        }
        // An app that refuses is read as it is.
        self.asked = Some(Instant::now());
        Ok(())
    }

    /// Whether the app says where in a page's text its letters are, as far as the last readings
    /// found one.
    fn places_letters(&self, limits: Limits) -> bool {
        let read = self.windows.values().filter_map(|w| w.last.as_ref());
        let mut pieces = read.flat_map(|last| &last.pieces);
        let text = pieces.find(|p| p.is_text && p.page.is_some() && p.text.trim().len() > 1);
        text.is_some_and(|text| {
            let first = text.end(false, limits);
            first.is_some_and(|first| first.w < text.frame.w)
        })
    }

    /// Finds the elements of windows that are new.
    fn find_roots(&mut self, windows: &[&Window], limits: Limits) -> Result<(), Stop> {
        // The role isn't used, but asking for it makes Chrome start describing its windows.
        static APP: LazyLock<Names> =
            LazyLock::new(|| Names::new(&["AXWindows", "AXChildren", "AXRole"]));
        let mut missing = windows.to_vec();
        missing.retain(|window| self.known(window.id).root.is_none());
        if missing.is_empty() {
            return Ok(());
        }
        let values = self.element.get_all(&APP, limits)?;
        let mut candidates = values.elements(0).unwrap_or_default();
        for child in values.elements(1).unwrap_or_default() {
            if !candidates.contains(&child) {
                candidates.push(child);
            }
        }
        candidates.retain(|candidate| {
            let mut known = self.windows.values();
            !known.any(|known| known.root.as_ref() == Some(candidate))
        });

        let mut others = Vec::new();
        for candidate in candidates {
            if missing.is_empty() {
                return Ok(());
            }
            let (id, look) = match look(&candidate, limits) {
                Ok(found) => found,
                Err(Stop::TimedOut) => return Err(Stop::TimedOut),
                // One that has just closed, or a broken one. Its window stays without an element.
                Err(_) => continue,
            };
            let place = missing.iter().position(|window| match (id, &look.frame) {
                (Some(id), _) => id == window.id,
                (None, Some(frame)) => is_same_place(frame, &window.frame),
                (None, None) => false,
            });
            match place {
                Some(place) => self.set_root(missing.remove(place).id, candidate),
                None => others.push((candidate, look)),
            }
        }
        if self.kind == Kind::Desktop {
            // The Dock has one window over the whole screen, and the Finder one part for the
            // desktops of all screens.
            for (candidate, look) in others {
                let place = missing.iter().position(|window| {
                    look.role != "AXMenuBar"
                        && look.frame.is_some_and(|frame| {
                            contains(&window.frame, &frame) || contains(&frame, &window.frame)
                        })
                });
                if let Some(place) = place {
                    self.set_root(missing.remove(place).id, candidate);
                }
            }
        }
        Ok(())
    }

    /// The element of a window. `search` also looks for it on the screen.
    fn root(
        &mut self,
        window: &Window,
        search: bool,
        job: &Job,
        limits: Limits,
    ) -> Result<Option<Element>, Stop> {
        let known = self.known(window.id).root.clone();
        if known.is_some() || !search {
            return Ok(known);
        }
        let mut root = hit(window, limits, |x, y| self.element.at(x, y, limits))?;
        if root.is_none() && window.layer != 0 {
            // On macOS 26, Control Center owns the windows of all the icons in the menu bar, but
            // the elements belong to the apps that put them there.
            root = hit(window, limits, |x, y| on_screen(x, y, &job.own, limits))?;
        }
        self.known(window.id).root.clone_from(&root);
        Ok(root)
    }

    fn read_window(
        &mut self,
        root: &Element,
        window: &Window,
        windows: &[Window],
        job: &Job,
        limits: Limits,
    ) -> Answer {
        let is_chromium = self.is_chromium();
        let known = self.known(window.id);
        // Also set until the reading succeeds, because the next one gets other painted parts.
        let is_lost = mem::replace(&mut known.lost, true);
        if let Some(frame) = known.page_area.filter(|_| is_chromium) {
            let app = self.element.clone();
            self.round = self.round.wrapping_add(1);
            let page = Page { app, frame };
            let painted = job.painted.as_deref().filter(|_| !is_lost);
            page::refresh(&page, painted, &window.behind, self.round, limits);
        }
        // Both before the first call, so that a change during the reading counts as one after it.
        let read_at = Instant::now();
        let changes = changes::latest(self.pid);
        let found = walk(
            root,
            window,
            windows,
            &job.display,
            is_chromium.then_some(&self.element),
            limits,
            &mut self.large,
        );
        let content = match found {
            Ok(mut found) => {
                for (id, element) in mem::take(&mut found.others) {
                    self.known(id).root.get_or_insert(element);
                }
                if is_chromium {
                    self.known(window.id).note_shifts(window, &mut found);
                }
                self.judge(window, found, read_at, job)
            }
            Err(Stop::Gone) => {
                self.known(window.id).root = None;
                if let Some(last) = self.fading(window) {
                    return last;
                }
                Err(Unreadable::Failed)
            }
            Err(stop) => Err(stop.into()),
        };
        let known = self.known(window.id);
        known.lost = content.is_err();
        known.last = content.as_ref().ok().map(|pieces| Last {
            read_at,
            frame: window.frame,
            behind: window.behind.clone(),
            changes,
            pieces: pieces.clone(),
        });
        Answer {
            window: window.id,
            read_at,
            content,
        }
    }

    /// Whether what was found is all that the window shows, given what was seen of it so far.
    fn judge(
        &mut self,
        window: &Window,
        found: Found,
        now: Instant,
        job: &Job,
    ) -> Result<Vec<Piece>, Unreadable> {
        let kind = self.kind;
        let known = self.known(window.id);
        let pages: Vec<Element> = found.pages.iter().map(|p| p.element.clone()).collect();
        let loaded = found.pages.iter().all(|page| page.loaded);
        let areas = found.pages.iter().map(|page| page.frame);
        known.page_area = areas.reduce(|a, b| a.hull(&b));
        if known.pages != pages || (known.loaded && !loaded) {
            known.pages = pages;
            known.settling = Settling::new(now);
        }
        known.loaded = loaded;
        let age = now.saturating_duration_since(known.settling.since);
        let waited = age >= WARM_UP;

        let main_page = found.pages.iter().max_by(|a, b| a.area.total_cmp(&b.area));
        let has_main_text = match main_page {
            Some(page) => page.has_text,
            // These draw nearly everything as a page. Without one, it isn't there yet.
            None => match kind {
                Kind::Electron => window.layer != 0,
                Kind::Chromium => !found.is_standard,
                _ => true,
            },
        };
        if found.pieces.is_empty() || !has_main_text {
            // A notification can turn up before its text does.
            let is_plain = window.frame.h <= TALLEST_ICON || contains(&window.frame, &job.display);
            return match (kind, waited) {
                (Kind::Desktop | Kind::MenuBar, _) if window.layer != 0 && is_plain => {
                    Ok(found.pieces)
                }
                (_, true) => Err(Unreadable::NoText),
                (_, false) => Err(Unreadable::WarmingUp),
            };
        }
        let is_unfinished = !loaded || found.pages.iter().any(|page| !page.has_text);
        // Safari's start page never gets an element, so the wait for one has to end.
        let may_get_page = kind == Kind::Safari && window.layer == 0 && found.pages.is_empty();
        if (is_unfinished && !waited) || (may_get_page && age < PAGE_APPEARS) {
            return Err(Unreadable::WarmingUp);
        }
        // Menus and notifications come with all of their text, and are gone before a wait is over.
        let needs_to_settle = window.layer == 0
            || !found.pages.is_empty()
            || matches!(kind, Kind::Electron | Kind::Chromium);
        if needs_to_settle && !known.settling.is_done(found.pieces.len(), now) {
            return Err(Unreadable::WarmingUp);
        }
        Ok(found.pieces)
    }
}

impl Known {
    /// Notes how far each text in the pages moved sideways since the last reading.
    fn note_shifts(&mut self, window: &Window, found: &mut Found) {
        let inside = |(x, y): (f64, f64)| (x - window.frame.x, y - window.frame.y);
        let mut corners = HashMap::new();
        for piece in found.pieces.iter_mut().filter(|piece| piece.page.is_some()) {
            let now = inside((piece.frame.x, piece.frame.y));
            if let Some(before) = self.corners.get(&piece.element) {
                piece.shift = sideways(*before, now);
            }
            corners.insert(piece.element.clone(), now);
        }
        let hidden = mem::take(&mut found.hidden).into_iter();
        corners.extend(hidden.map(|(element, corner)| (element, inside(corner))));
        self.corners = corners;
    }
}

impl Drop for App {
    /// Leaves the app as it was.
    fn drop(&mut self) {
        if let Some(switch) = self.switched_on {
            let limits = Limits {
                deadline: Instant::now() + RESTORE,
                call: RESTORE,
            };
            // An app that has quit or hangs can't be helped.
            let _ = self.element.set(switch, false, limits);
        }
    }
}

impl Last {
    fn answer(&self, window: &Window) -> Answer {
        Answer {
            window: window.id,
            read_at: self.read_at,
            content: Ok(self.pieces.clone()),
        }
    }
}

/// What it takes to match an element with a window.
struct Look {
    role: String,
    frame: Option<Rect>,
    parent: Option<Element>,
}

fn look_at(element: &Element, limits: Limits) -> Result<Look, Stop> {
    static LOOK: LazyLock<Names> =
        LazyLock::new(|| Names::new(&["AXRole", "AXPosition", "AXSize", "AXParent"]));
    let values = element.get_all(&LOOK, limits)?;
    Ok(Look {
        role: values.text(0)?.unwrap_or_default(),
        frame: values.frame(1, 2),
        parent: values.element(3),
    })
}

fn look(element: &Element, limits: Limits) -> Result<(Option<u32>, Look), Stop> {
    Ok((element.window_id(limits)?, look_at(element, limits)?))
}

/// What any app shows at a point. `own` holds the windows of this process, which can't be asked.
pub(super) fn on_screen(
    x: f64,
    y: f64,
    own: &[Rect],
    limits: Limits,
) -> Result<Option<Element>, Stop> {
    let point = Rect::new(x, y, 0.0, 0.0);
    if own.iter().any(|window| contains(window, &point)) {
        return Ok(None);
    }
    Element::on_screen(x, y, limits)
}

/// Finds the element of a window that its app doesn't list, such as a menu. `at` says what is at a
/// point on the screen.
fn hit(
    window: &Window,
    limits: Limits,
    at: impl Fn(f64, f64) -> Result<Option<Element>, Stop>,
) -> Result<Option<Element>, Stop> {
    /// Parts of the width and height. The first can be behind another window of the same app.
    const POINTS: [(f64, f64); 4] = [(0.5, 0.5), (0.5, 0.1), (0.1, 0.5), (0.9, 0.9)];
    let frame = &window.frame;
    for (across, down) in POINTS {
        let (x, y) = (frame.x + across * frame.w, frame.y + down * frame.h);
        match at(x, y).and_then(|element| window_around(element, window, limits)) {
            Ok(None) | Err(Stop::Gone | Stop::Ours) => {}
            result => return result,
        }
    }
    Ok(None)
}

/// The outermost element around `next` that is inside the window, when it stands for all of it.
fn window_around(
    mut next: Option<Element>,
    window: &Window,
    limits: Limits,
) -> Result<Option<Element>, Stop> {
    /// Popovers have an arrow and a shadow around them that belong to the window only.
    const MARGIN: f64 = 30.0;
    /// More steps from a menu item to its menu than any app needs.
    const STEPS: usize = 50;
    let mut root = None;
    for _ in 0..STEPS {
        let Some(element) = next else { break };
        let look = look_at(&element, limits)?;
        if look.role == "AXApplication" {
            break;
        }
        if let Some(frame) = look.frame {
            // What a menu or popover hangs below is elsewhere.
            if !contains(&window.frame.inflated(SLACK), &frame) {
                break;
            }
            root = Some((element, frame));
        }
        next = look.parent;
    }
    let Some((root, frame)) = root else {
        return Ok(None);
    };
    let is_same = match root.window_id(limits)? {
        Some(id) if id == window.id => true,
        // An icon in the menu bar has a window of its own in its app, and another on the screen.
        Some(_) => window.layer != 0 && is_same_place(&frame, &window.frame),
        None => contains(&frame.inflated(MARGIN), &window.frame),
    };
    Ok(is_same.then_some(root))
}

fn kind(pid: i32) -> Kind {
    let (id, path) = autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid);
        let id = app.as_ref().and_then(|app| app.bundleIdentifier());
        let path = app
            .and_then(|app| app.bundleURL())
            .and_then(|url| url.path());
        (
            id.map(|id| id.to_string()),
            path.map(|path| path.to_string()),
        )
    });
    let (Some(id), Some(path)) = (id, path) else {
        return Kind::Other;
    };
    if path.starts_with("/System/") {
        match id.as_str() {
            "com.apple.MenuBarAgent" => return Kind::MenuBar,
            "com.apple.WindowManager"
            | "com.apple.controlcenter"
            | "com.apple.dock"
            | "com.apple.finder"
            | "com.apple.notificationcenterui" => return Kind::Desktop,
            id if id.starts_with("com.apple.wallpaper") => return Kind::Desktop,
            _ => {}
        }
    }
    if matches!(
        id.as_str(),
        "com.apple.Safari" | "com.apple.SafariTechnologyPreview"
    ) {
        return Kind::Safari;
    }
    let contents = Path::new(&path).join("Contents");
    if contents.join("Resources/app/out/vs").is_dir() {
        return Kind::VsCode;
    }
    let frameworks = contents.join("Frameworks");
    if frameworks.join("Electron Framework.framework").exists() {
        return Kind::Electron;
    }
    // The second is a web app that Chrome installed.
    let mut frameworks = frameworks.read_dir().into_iter().flatten().flatten();
    if frameworks.any(|entry| {
        entry
            .path()
            .join("Resources/chrome_100_percent.pak")
            .exists()
    }) || contents.join("MacOS/app_mode_loader").exists()
    {
        return Kind::Chromium;
    }
    Kind::Other
}
