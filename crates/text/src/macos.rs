//! Reads window text through the accessibility interface, and finds the windows through the window
//! server.

use std::{
    collections::{BTreeMap, HashMap},
    mem,
    ops::Range,
    process,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_application_services::{
    AXIsProcessTrusted, AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt,
};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFString, CFType};
use objc2_core_graphics::{kCGDockWindowLevel, kCGStatusWindowLevel};
use objc2_foundation::{NSURL, ns_string};
use pii_guard_core::{
    Content, Moved, Places, ReadError, ReadRequest, Reading, Rect, Run, RunId, TextReader,
    Unreadable, Vague, WindowReading,
};

#[path = "macos/app.rs"]
mod app;
#[path = "macos/ax.rs"]
mod ax;
#[path = "macos/changes.rs"]
mod changes;
#[path = "macos/page.rs"]
mod page;
#[path = "macos/piece.rs"]
mod piece;
#[path = "macos/screen.rs"]
mod screen;
#[path = "macos/text.rs"]
mod text;
#[path = "macos/turns.rs"]
mod turns;
#[path = "macos/walk.rs"]
mod walk;

use crate::painted::Painted;
use app::{Answer, App, FORGET, Job};
use ax::{Element, Limits};
use changes::Listener;
use page::{Check, Checks, Front};
use piece::Piece;
use screen::Window;
use text::hides;

/// How long a window whose app reports no changes may go without being read again. Some apps miss
/// changes, and a frame waits until everything in it was read after it, so this must stay well
/// below the delay. A quarter of a second still saves most of the work in apps that do nothing.
const REUSE: Duration = Duration::from_millis(250);

/// How long an app may take to say where a secret is, in total and for each question.
const LOCATE: (Duration, Duration) = (Duration::from_millis(150), Duration::from_millis(50));

/// How long to look for the app that the menu bar belongs to.
const MENU_BAR: Duration = Duration::from_millis(50);

/// Room for the deepest window. The system only sets aside what is used.
const STACK: usize = 16 << 20;

/// How often to note where the windows are. Asking the window server takes a fraction of a
/// millisecond, and a frame can show a window anywhere it went between two notes.
const NOTE_PLACES: Duration = Duration::from_millis(8);

/// The most places that wait to be taken. Nobody needs older ones.
const MOST_PLACES: usize = 1000;

pub(crate) fn reader() -> Result<Box<dyn TextReader>, ReadError> {
    if !is_allowed() {
        return Err(ReadError::PermissionNeeded);
    }
    let places = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let noted = (Arc::clone(&places), Arc::clone(&stop));
    thread::Builder::new()
        .name("pii-guard-places".into())
        .spawn(move || note_places(&noted.0, &noted.1))
        .map_err(|e| ReadError::Unavailable(e.to_string()))?;
    Ok(Box::new(Reader {
        places,
        stop,
        apps: HashMap::new(),
        listener: Listener::start(),
        latest: Vec::new(),
        shown: Vec::new(),
        checks: Checks::default(),
        painted: Painted::default(),
        elements: HashMap::new(),
        last_element: 0,
    }))
}

/// Since macOS 27.3, the permission can be for some apps only. This asks about all of them. Older
/// versions ignore the target.
pub(crate) fn has_permission() -> bool {
    let target = CFString::from_static_str("AXTrustedCheckOptionTargetBundleIdentifier");
    let everyone = CFString::from_static_str("*");
    is_trusted(false, &[(&target, &everyone)])
}

/// The system shows its question only once for each app, so this also opens the settings.
pub(crate) fn request_permission() {
    if is_trusted(true, &[]) && has_permission() {
        return;
    }
    autoreleasepool(|_| {
        let page = ns_string!(
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
        );
        if let Some(page) = NSURL::URLWithString(page) {
            NSWorkspace::sharedWorkspace().openURL(&page);
        }
    });
}

fn is_this_process(pid: i32) -> bool {
    u32::try_from(pid) == Ok(process::id())
}

fn is_allowed() -> bool {
    // SAFETY: has no requirements.
    unsafe { AXIsProcessTrusted() }
}

/// `prompt` says whether macOS may ask the user.
fn is_trusted(prompt: bool, others: &[(&CFString, &CFType)]) -> bool {
    // SAFETY: a constant of the system.
    let mut names = vec![unsafe { kAXTrustedCheckOptionPrompt }];
    let mut values: Vec<&CFType> = vec![CFBoolean::new(prompt)];
    for (name, value) in others {
        names.push(name);
        values.push(value);
    }
    let options = CFDictionary::<CFString, CFType>::from_slices(&names, &values);
    // SAFETY: the dictionary holds options with values of the types they need. Unknown ones are
    // ignored. Without the permission, macOS 15 and 26 crash when there is no `prompt`.
    unsafe { AXIsProcessTrustedWithOptions(Some(options.as_opaque())) }
}

struct Reader {
    /// Where the windows were since they were last taken.
    places: Arc<Mutex<Vec<Places>>>,
    /// Ends the thread that notes them.
    stop: Arc<AtomicBool>,
    apps: HashMap<i32, Watched>,
    listener: Listener,
    /// The pieces behind the runs of the latest reading, in the order of their ids, each with the
    /// place of its window in `shown`.
    latest: Vec<(Piece, usize)>,
    /// The windows of the latest reading.
    shown: Vec<Shown>,
    checks: Checks,
    painted: Painted,
    /// The numbers of the elements in the latest reading, and the last one that was given out.
    elements: HashMap<Element, u64>,
    last_element: u64,
}

struct Shown {
    id: u32,
    pid: i32,
    frame: Rect,
    /// The windows that hide a part of it, and those of the same app.
    behind: Vec<Rect>,
    behind_own: Vec<Rect>,
    floating_own: Vec<Rect>,
    /// Whether something in it isn't where its app says. Then nothing else in it is believed.
    lost: bool,
    moved: Vec<Moved>,
    vague: Vec<Vague>,
}

struct Watched {
    app: App,
    seen: Instant,
}

impl TextReader for Reader {
    fn read(&mut self, request: &ReadRequest) -> Result<Reading, ReadError> {
        let mut started = Instant::now();
        if !is_allowed() {
            return Err(ReadError::PermissionNeeded);
        }
        let listed = screen::windows(&request.display, request.skip_own_windows);
        let (mut windows, own) = listed.ok_or_else(|| {
            ReadError::Unavailable("the window server doesn't list its windows".into())
        })?;
        self.meet(&windows, started);
        if self
            .apps
            .values()
            .any(|watched| watched.app.draws_menu_bar())
        {
            windows.retain(|window| !window.is_menu_bar());
        }

        let mut groups: BTreeMap<i32, Vec<Window>> = BTreeMap::new();
        for window in &windows {
            // The windows of this process get no answer, so they count as unreadable.
            if !is_this_process(window.pid) {
                let pid = self.owner(window, &own, started);
                groups.entry(pid).or_default().push(window.clone());
            }
        }
        let job = Job {
            display: request.display,
            own,
            deadline: started + request.budget,
            budget: request.budget,
            reuse: REUSE.min(request.budget / 2),
            painted: request.painted.as_ref().map(|parts| {
                self.painted.add(parts, started);
                self.painted.recent(started)
            }),
        };
        let mut answers = self.ask(&groups, &job);
        // Where the windows went while they were read.
        let now = screen::frames().unwrap_or_default();

        self.latest.clear();
        self.shown.clear();
        let elements = mem::take(&mut self.elements);
        self.checks.start_reading(request.painted.as_deref());
        let mut readings = Vec::with_capacity(windows.len());
        for window in windows {
            let answer = answers.remove(&window.id);
            let content = answer.map_or(Err(Unreadable::Failed), |answer| {
                // Everything in a reading must have been on screen at or after its start.
                started = started.min(answer.read_at);
                answer.content
            });
            let content = match content {
                Ok(pieces) => {
                    self.checks.note_places(window.id, &pieces);
                    let now = now.iter().find(|(id, _)| *id == window.id);
                    let moved = now.map_or((0.0, 0.0), |(_, now)| {
                        (window.frame.x - now.x, window.frame.y - now.y)
                    });
                    Content::Text(self.runs(pieces, &elements, moved))
                }
                Err(reason) => Content::Unreadable(reason),
            };
            readings.push(WindowReading {
                id: window.id.into(),
                app: window.app,
                frame: window.frame,
                solid: window.opaque.then_some(window.frame).into_iter().collect(),
                // The wallpaper and its icons, the Dock, the menu bar and the icons in it.
                is_desktop: window.layer < 0
                    || (kCGDockWindowLevel..=kCGStatusWindowLevel).contains(&window.layer),
                content,
            });
            self.shown.push(Shown {
                id: window.id,
                pid: window.pid,
                frame: window.frame,
                behind: window.behind,
                behind_own: window.behind_own,
                floating_own: window.floating_own,
                lost: false,
                moved: Vec::new(),
                vague: Vec::new(),
            });
        }
        Ok(Reading {
            started,
            finished: Instant::now(),
            windows: readings,
        })
    }

    fn locate(&mut self, run: RunId, range: Range<usize>) -> Option<Vec<Rect>> {
        let (piece, window) = self.latest.get(usize::try_from(run.0).ok()?)?;
        let limits = Limits {
            deadline: Instant::now() + LOCATE.0,
            call: LOCATE.1,
        };
        let window = self.shown.get_mut(*window)?;
        let was_lost = window.lost;
        // The page can move the others as well while one of them is missing.
        if was_lost && !self.checks.knows(&piece.element) {
            return Some(vec![window.frame]);
        }
        // What is behind the windows of its own app isn't even read.
        let is_hidden = window.behind.iter().any(|front| hides(front, &piece.frame));
        // While the window moves, the page answers for wherever it has gone by then, so no check
        // can confirm a place, and two answers can be for two places of the window. Then nothing in
        // the window counts as known, and the secret is covered where the app says, as of the
        // window's place in this reading.
        if piece.page.is_some()
            && !is_hidden
            && let Some(before) = screen::frame_of(window.id)
            && before != window.frame
        {
            let place = piece.locate_at_once(range, limits);
            let after = screen::frame_of(window.id).unwrap_or(before);
            let (id, frame) = (window.id.into(), window.frame);
            window.vague.push(Vague {
                window: id,
                area: frame,
            });
            // The app answered for a place of the window between these two.
            let back = |place: &Rect, then: Rect| place.moved(frame.x - then.x, frame.y - then.y);
            return place.map(|place| vec![back(&place, before).hull(&back(&place, after))]);
        }
        let mut places = if is_hidden {
            Some(Vec::new())
        } else {
            piece.locate(range.clone(), &window.behind, limits)
        };
        if let Some(page) = &piece.page {
            let front = Front {
                all: &window.behind,
                own: &window.behind_own,
                floating: &window.floating_own,
                window: window.id,
            };
            // The page can scroll meanwhile.
            let mut now = piece.clone();
            let mut check = if is_hidden {
                self.checks.confirm_hidden(page, &mut now, front, limits)
            } else {
                let known = places.as_deref().unwrap_or_default();
                self.checks.confirm(page, &mut now, known, front, limits)
            };
            let from = piece.whole.filter(|_| !now.trail.is_empty());
            if let Some(from) = &from
                && check != Check::Lost
                && !is_hidden
            {
                // The first answer can be for any place on the way.
                match now.locate_at(from, range, &window.behind, limits) {
                    Ok(found) => places = found,
                    Err(lost) => check = lost,
                }
            }
            if was_lost {
                return Some(vec![window.frame]);
            }
            if check == Check::Lost {
                window.lost = true;
                if let Some(watched) = self.apps.get_mut(&window.pid) {
                    watched.app.lose(window.id);
                }
                return Some(vec![window.frame]);
            }
            let id = window.id.into();
            let areas = self.checks.can_be_in(&piece.element).iter();
            window
                .vague
                .extend(areas.map(|&area| Vague { window: id, area }));
            if let Some(from) = from {
                let moved = now.trail.iter().map(|&(to, in_view)| Moved {
                    window: id,
                    from,
                    to,
                    gone: !in_view,
                });
                window.moved.extend(moved);
            }
        }
        let frame = &window.frame;
        let along = |place: &Rect| text::along(place, piece.shift, frame);
        if piece.shift != 0.0 {
            return Some(match places {
                Some(places) if !places.is_empty() => places.iter().map(along).collect(),
                // It may be coming into view.
                _ => vec![along(&piece.frame)],
            });
        }
        places
    }

    fn moved(&self) -> Vec<Moved> {
        let windows = self.shown.iter();
        windows.flat_map(|window| &window.moved).copied().collect()
    }

    fn vague(&self) -> Vec<Vague> {
        let windows = self.shown.iter();
        windows.flat_map(|window| &window.vague).copied().collect()
    }

    fn places(&mut self) -> Vec<Places> {
        mem::take(&mut *self.places.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Notes where the windows are until `stop` is set.
fn note_places(places: &Mutex<Vec<Places>>, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        let asked = Instant::now();
        if let Some(frames) = screen::frames() {
            let answered = Instant::now();
            let windows = frames.into_iter().map(|(id, frame)| (id.into(), frame));
            let mut places = places.lock().unwrap_or_else(PoisonError::into_inner);
            if places.len() >= MOST_PLACES {
                places.drain(..MOST_PLACES / 2);
            }
            places.push(Places {
                asked,
                answered,
                windows: windows.collect(),
            });
        }
        thread::sleep(NOTE_PLACES);
    }
}

impl Reader {
    /// Gets to know the apps that own these windows, and forgets the ones that are gone.
    fn meet(&mut self, windows: &[Window], now: Instant) {
        for window in windows.iter().filter(|window| !is_this_process(window.pid)) {
            let watched = self.apps.entry(window.pid).or_insert_with(|| {
                self.listener.add(window.pid);
                Watched {
                    app: App::new(window.pid),
                    seen: now,
                }
            });
            watched.seen = now;
        }
        self.apps.retain(|&pid, watched| {
            let is_recent = now.saturating_duration_since(watched.seen) < FORGET;
            if !is_recent {
                self.listener.remove(pid);
            }
            is_recent
        });
    }

    /// The process that can say what is in a window. That is the one that owns it, except for the
    /// menu bar, which shows the menus of the app in front.
    fn owner(&mut self, window: &Window, own: &[Rect], now: Instant) -> i32 {
        if !window.is_menu_bar() {
            return window.pid;
        }
        let limits = Limits {
            deadline: now + MENU_BAR,
            call: MENU_BAR,
        };
        let Some((pid, menu_bar)) = menu_bar(&window.frame, own, limits) else {
            return window.pid;
        };
        let front = Window {
            pid,
            ..window.clone()
        };
        self.meet(&[front], now);
        if let Some(watched) = self.apps.get_mut(&pid) {
            watched.app.set_root(window.id, menu_bar);
        }
        pid
    }

    /// Reads all apps at the same time, so that a slow one doesn't hold up the others.
    fn ask(&mut self, groups: &BTreeMap<i32, Vec<Window>>, job: &Job) -> HashMap<u32, Answer> {
        thread::scope(|scope| {
            let threads: Vec<_> = self
                .apps
                .iter_mut()
                .filter_map(|(pid, watched)| {
                    let Some(windows) = groups.get(pid) else {
                        watched.app.keep(&[]);
                        return None;
                    };
                    // Without a thread or after a panic there are no answers, and the windows of
                    // this app count as unreadable.
                    thread::Builder::new()
                        .name("pii-guard-read".into())
                        .stack_size(STACK)
                        .spawn_scoped(scope, || watched.app.read(windows, job))
                        .ok()
                })
                .collect();
            threads
                .into_iter()
                .filter_map(|thread| thread.join().ok())
                .flatten()
                .map(|answer| (answer.window, answer))
                .collect()
        })
    }

    /// Numbers the pieces of a window. `elements` holds the numbers from the reading before.
    /// `moved` is how far the window went back while it was read.
    fn runs(
        &mut self,
        pieces: Vec<Piece>,
        elements: &HashMap<Element, u64>,
        moved: (f64, f64),
    ) -> Vec<Run> {
        let window = self.shown.len();
        pieces
            .into_iter()
            .map(|piece| {
                // A page says where its texts are for the place of the window at that moment.
                let frame = match piece.page {
                    Some(_) if piece.frame.is_usable() => {
                        piece.frame.hull(&piece.frame.moved(moved.0, moved.1))
                    }
                    _ => piece.frame,
                };
                let number = self.elements.entry(piece.element.clone());
                let number = *number.or_insert_with_key(|element| {
                    elements.get(element).copied().unwrap_or_else(|| {
                        self.last_element += 1;
                        self.last_element
                    })
                });
                let run = Run {
                    id: RunId(self.latest.len() as u32),
                    text: piece.text.clone(),
                    frame,
                    password: piece.password,
                    label: piece.label.clone(),
                    element: Some(number),
                };
                self.latest.push((piece, window));
                run
            })
            .collect()
    }
}

/// The menu bar at a place on the screen, and the app it belongs to.
fn menu_bar(frame: &Rect, own: &[Rect], limits: Limits) -> Option<(i32, Element)> {
    /// Right of the Apple logo, where the name of the app is.
    const FIRST_MENU: f64 = 60.0;
    let (x, y) = (frame.x + FIRST_MENU, frame.y + frame.h / 2.0);
    let mut element = app::on_screen(x, y, own, limits).ok()??;
    // From the title of a menu to the menu bar.
    for _ in 0..3 {
        let role = element.get("AXRole", limits).ok()??;
        if ax::text(&role).ok()?.as_deref() == Some("AXMenuBar") {
            return Some((element.pid()?, element));
        }
        let parent = element.get("AXParent", limits).ok()??;
        element = ax::element(&parent)?;
    }
    None
}
