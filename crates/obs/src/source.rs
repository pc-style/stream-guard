//! The "PII Guard" source.

use std::{
    ffi::{CStr, c_char, c_void},
    panic,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use pii_guard_core::{Config, Frame, Rect, paint_all};

use crate::{
    api::{
        ASYNC_VIDEO, Handle, ICON_DESKTOP_CAPTURE, Level, ObsData, ObsProperties, ObsProperty,
        ObsSource, Properties, SOURCE_TYPE_INPUT, Settings, SourceInfo, log,
    },
    feed::{Feed, Want, lock},
    guard,
    status::Status,
};

const DISPLAY: &CStr = c"display";
const DELAY: &CStr = c"delay_ms";
/// The delays an engine accepts, in milliseconds.
const DELAYS: (i32, i32) = (1000, 10_000);
const USUAL_DELAY: u32 = 2000;

/// How long the user must leave the settings alone before an engine starts, so that dragging a
/// slider doesn't start one for every step.
const SETTLE: Duration = Duration::from_millis(500);
/// The least time between two updates of an open properties window.
const REFRESH: Duration = Duration::from_secs(1);

pub const INFO: SourceInfo = SourceInfo {
    id: c"pii_guard".as_ptr(),
    kind: SOURCE_TYPE_INPUT,
    output_flags: ASYNC_VIDEO,
    get_name: Some(get_name),
    create: Some(create),
    destroy: Some(destroy),
    get_width: None,
    get_height: None,
    get_defaults: Some(get_defaults),
    get_properties: Some(get_properties),
    update: Some(update),
    activate: None,
    deactivate: None,
    show: Some(show),
    hide: Some(hide),
    video_tick: Some(video_tick),
    unused: [None; 21],
    icon: ICON_DESKTOP_CAPTURE,
};

/// What `create` gives to OBS. OBS calls most callbacks on its graphics thread, but asks for the
/// properties on the thread of its windows.
struct Source(Mutex<Inner>);

struct Inner {
    handle: Handle,
    want: Want,
    /// When `want` last changed.
    changed: Instant,
    visible: bool,
    feed: Option<Arc<Feed>>,
    on_screen: OnScreen,
    size: (u32, u32),
    /// The last status that was looked at, and since when.
    told: (Status, Instant),
}

enum OnScreen {
    Nothing,
    Covered,
    /// Kept, so that a new frame can't get the same address.
    Frame(Arc<Frame>),
}

impl Inner {
    /// Shows the newest safe picture. OBS calls this before it draws each of its own frames, so
    /// whatever is decided here is what viewers see next.
    fn tick(&mut self) {
        if self.visible && self.feed.is_none() && self.changed.elapsed() >= SETTLE {
            self.feed = Feed::open(&self.want);
        }
        let Some(frame) = self.feed.as_ref().and_then(|feed| feed.picture()) else {
            return self.cover();
        };
        if matches!(&self.on_screen, OnScreen::Frame(old) if Arc::ptr_eq(old, &frame)) {
            return;
        }
        if self.handle.show(&frame) {
            self.size = (frame.width, frame.height);
            self.on_screen = OnScreen::Frame(frame);
        } else {
            self.cover();
        }
    }

    /// Replaces the picture with a covered one of the same size, so that the scene keeps its
    /// layout.
    fn cover(&mut self) {
        if matches!(self.on_screen, OnScreen::Covered) {
            return;
        }
        let (width, height) = self.size;
        let mut frame = Frame {
            captured: Instant::now(),
            width,
            height,
            desktop: Rect::new(0.0, 0.0, width.into(), height.into()),
            pixels: vec![0; width as usize * height as usize * 4],
        };
        paint_all(&mut frame);
        if self.handle.show(&frame) {
            self.on_screen = OnScreen::Covered;
        }
    }

    fn stop(&mut self) {
        self.feed = None;
        self.cover();
    }

    fn status(&self) -> Status {
        match &self.feed {
            Some(feed) => feed.status(),
            None if self.visible => Status::Starting,
            None => Status::Hidden,
        }
    }

    /// Whether an open properties window has to show another status now. That closes an open list in
    /// it, so it only happens for what the user has to do something about.
    fn has_news(&mut self) -> bool {
        let status = self.status();
        let (old, since) = &self.told;
        if *old == status || since.elapsed() < REFRESH {
            return false;
        }
        let (level, text) = status.describe();
        if matches!(
            (old.describe().0, level),
            (Level::Error, _) | (_, Level::Error)
        ) {
            log(level, &text);
        }
        let is_news = old.needs_user() || status.needs_user();
        self.told = (status, Instant::now());
        is_news
    }
}

fn wanted(settings: &Settings) -> Want {
    let delay = settings
        .number(DELAY)
        .clamp(DELAYS.0.into(), DELAYS.1.into());
    Want {
        display: Some(settings.string(DISPLAY)).filter(|id| !id.is_empty()),
        delay_ms: delay as u32,
    }
}

/// Runs `f` on the source that `create` returned. The picture is covered if `f` panics.
///
/// # Safety
///
/// `data` must be null or come from `create`, and not have been given to `destroy`.
unsafe fn with(data: *mut c_void, f: impl FnOnce(&mut Inner)) {
    // SAFETY: `create` made the pointer from a `Box<Source>`, which lives until `destroy`.
    let Some(source) = (unsafe { data.cast::<Source>().as_ref() }) else {
        return;
    };
    if guard(|| f(&mut lock(&source.0))).is_none() {
        guard(|| lock(&source.0).stop());
    }
}

unsafe extern "C" fn get_name(_: *mut c_void) -> *const c_char {
    c"PII Guard".as_ptr()
}

unsafe extern "C" fn create(settings: *mut ObsData, source: *mut ObsSource) -> *mut c_void {
    let create = || {
        // SAFETY: OBS keeps the source alive until after `destroy`, and the settings until this
        // callback returns.
        let (handle, settings) = unsafe { (Handle::new(source), Settings::new(settings)) };
        let now = Instant::now();
        Box::new(Source(Mutex::new(Inner {
            handle,
            want: wanted(&settings),
            changed: now,
            visible: false,
            feed: None,
            on_screen: OnScreen::Nothing,
            size: (1920, 1080),
            told: (Status::Hidden, now),
        })))
    };
    guard(create).map_or(std::ptr::null_mut(), |source| Box::into_raw(source).cast())
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    if !data.is_null() {
        // SAFETY: `create` made the pointer from a `Box<Source>`, and OBS destroys a source once,
        // when no other callback is running.
        guard(|| drop(unsafe { Box::from_raw(data.cast::<Source>()) }));
    }
}

unsafe extern "C" fn get_defaults(settings: *mut ObsData) {
    guard(|| {
        // SAFETY: OBS keeps the settings alive until this callback returns.
        let settings = unsafe { Settings::new(settings) };
        // Settings that can't be read keep the source covered, whatever the delay is.
        let delay = Config::load().map_or(USUAL_DELAY, |config| config.delay_ms);
        settings.set_default_number(DELAY, delay.into());
    });
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut ObsData) {
    // SAFETY: OBS keeps the settings alive until this callback returns, and `data` is from
    // `create`.
    unsafe {
        let settings = Settings::new(settings);
        with(data, |source| {
            let want = wanted(&settings);
            if want != source.want {
                source.want = want;
                source.changed = Instant::now();
                source.stop();
            }
        });
    }
}

unsafe extern "C" fn show(data: *mut c_void) {
    // SAFETY: `data` is from `create`.
    unsafe { with(data, |source| source.visible = true) }
}

unsafe extern "C" fn hide(data: *mut c_void) {
    // SAFETY: `data` is from `create`.
    unsafe {
        with(data, |source| {
            source.visible = false;
            source.stop();
        });
    }
}

unsafe extern "C" fn video_tick(data: *mut c_void, _seconds: f32) {
    let mut refresh = None;
    // SAFETY: `data` is from `create`.
    unsafe {
        with(data, |source| {
            source.tick();
            if source.has_news() {
                refresh = Some(source.handle);
            }
        });
    }
    // Scripts can listen for this and change the source, so the source must not be locked.
    if let Some(handle) = refresh {
        guard(|| handle.refresh_properties());
    }
}

unsafe extern "C" fn get_properties(data: *mut c_void) -> *mut ObsProperties {
    // SAFETY: `data` is null or from `create`.
    let source = unsafe { data.cast::<Source>().as_ref() };
    guard(|| {
        let (want, status) = match source {
            Some(source) => {
                let source = lock(&source.0);
                (Some(source.want.clone()), source.status())
            }
            None => (None, Status::Hidden),
        };
        properties(want.and_then(|want| want.display), &status)
    })
    .flatten()
    .unwrap_or(std::ptr::null_mut())
}

fn properties(chosen: Option<String>, status: &Status) -> Option<*mut ObsProperties> {
    let properties = Properties::new()?;

    let displays = panic::catch_unwind(pii_guard_engine::displays);
    let displays = displays.ok().and_then(Result::ok).unwrap_or_default();
    let mut choices = vec![("Main display".to_owned(), String::new())];
    choices.extend(
        displays
            .into_iter()
            .map(|display| (display.name, display.id)),
    );
    if let Some(chosen) = chosen
        && !choices.iter().any(|(_, id)| *id == chosen)
    {
        choices.push(("The display you chose (not connected)".to_owned(), chosen));
    }
    properties.choice(DISPLAY, "Display", &choices);
    properties.number(DELAY, "Delay", DELAYS, 100, " ms");

    let (level, text) = status.describe();
    properties.note(c"status", &text, level);
    if *status == (Status::WaitingForUser { clear: true }) {
        properties.button(c"confirm_safe", "Show the picture again", confirm_safe);
    }

    if let Ok(path) = Config::path() {
        let path = path.display();
        let text = format!("What to hide and your own phrases are set in this file:\n{path}");
        properties.note(c"shared_settings", &text, Level::Normal);
    }
    Some(properties.into_raw())
}

unsafe extern "C" fn confirm_safe(
    _: *mut ObsProperties,
    _: *mut ObsProperty,
    data: *mut c_void,
) -> bool {
    // SAFETY: OBS passes the pointer from `create`.
    unsafe {
        with(data, |source| {
            if let Some(feed) = &source.feed {
                feed.confirm_safe();
            }
        });
    }
    false
}
