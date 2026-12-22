//! Lists the windows on screen. Nothing here sends a message to another app, so nothing can hang.

use std::{
    collections::HashSet,
    ffi::{OsStr, OsString, c_void},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    thread,
};

use pii_guard_core::{ReadError, ReadRequest, Rect, Unreadable};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, RECT},
        Graphics::Dwm::{
            DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWINDOWATTRIBUTE, DwmGetWindowAttribute,
        },
        Security::{
            GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
            TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
        },
        System::Threading::{
            GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
            PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::{
                EnumWindows, FindWindowExW, GWL_EXSTYLE, GWL_STYLE, GetClassNameW,
                GetDesktopWindow, GetLayeredWindowAttributes, GetShellWindow,
                GetWindowDisplayAffinity, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
                IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible,
                LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, LWA_COLORKEY, WDA_EXCLUDEFROMCAPTURE,
                WS_CAPTION, WS_EX_LAYERED, WS_EX_TRANSPARENT,
            },
        },
    },
    core::{BOOL, HSTRING, Owned, PCWSTR, PWSTR},
};

/// The kind of window that store apps draw in. The Start menu, search and notifications are store
/// apps too, and theirs stand alone.
const STORE_WINDOW: &str = "Windows.UI.Core.CoreWindow";
const UNKNOWN_APP: &str = "Unknown app";
/// Classic Outlook. It is reported to crash when its whole tree is requested at once, and nothing
/// is documented to be safe. The new Outlook is another program, `olk.exe`.
const OUTLOOK: &str = "outlook.exe";

/// How often to start over when windows close while they are being listed.
const MAX_WALKS: usize = 5;

/// A window that viewers can see.
#[derive(Clone)]
pub(super) struct Window {
    pub key: Key,
    pub app: String,
    /// The file of the program, if it is known.
    pub program: Option<PathBuf>,
    pub frame: Rect,
    /// Whether the system gives it a title.
    pub has_title: bool,
    /// Whether it is a Firefox window. Those hold a page even before they say so.
    pub is_firefox: bool,
    /// Whether it is a window of Chrome, or of an app built with Electron.
    pub is_chromium: bool,
    /// Whether what is behind it can show through.
    pub see_through: bool,
    /// Whether it lies over most of the display and lets clicks through. Covering such a window
    /// for having no text would hide the whole picture for as long as it is there.
    pub is_overlay: bool,
    /// Whether the process that draws the desktop owns it.
    pub is_shell: bool,
    /// Why there is no point in reading it.
    pub blocked: Option<Unreadable>,
}

impl Window {
    /// Whether it is a part of the desktop. Those name everything they show, so one without text is
    /// only a background. The windows of File Explorer belong to the same process, but have a title.
    pub(super) fn is_desktop(&self) -> bool {
        self.is_shell && !self.has_title
    }
}

/// Identifies a window for as long as it exists. Windows reuses handles, but rarely for another
/// process.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Key {
    handle: isize,
    process: u32,
}

impl Key {
    pub(super) fn handle(self) -> HWND {
        HWND(self.handle as *mut c_void)
    }

    pub(super) fn id(self) -> u64 {
        self.handle as u64
    }

    pub(super) fn still_exists(self) -> bool {
        // SAFETY: both calls accept any handle, and `process` outlives the second one.
        unsafe {
            IsWindow(Some(self.handle())).as_bool() && process_of(self.handle()) == self.process
        }
    }
}

/// The windows that show on the display, front to back.
///
/// Runs on a thread of its own, because positions depend on the DPI setting of the thread that
/// asks for them, and the caller's thread belongs to the host.
pub(super) fn visible_windows(request: &ReadRequest) -> Result<Vec<Window>, ReadError> {
    let failed = |what: &str| ReadError::Unavailable(format!("Windows could not {what}"));
    thread::scope(|scope| {
        let list = || {
            use_physical_pixels();
            list(request).map_err(|_| failed("list the open windows"))
        };
        thread::Builder::new()
            .name("pii-guard-windows".into())
            .spawn_scoped(scope, list)
            .map_err(|_| failed("start a thread"))?
            .join()
            .unwrap_or_else(|_| Err(failed("list the open windows")))
    })
}

/// Makes this thread see real pixels on every monitor, whatever the process does. Only for
/// threads of our own.
pub(super) fn use_physical_pixels() {
    // SAFETY: only changes the calling thread. Every caller runs on a thread this crate started.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

pub(super) fn rect(r: RECT) -> Rect {
    let [left, top, right, bottom] = [r.left, r.top, r.right, r.bottom].map(f64::from);
    Rect::new(left, top, right - left, bottom - top)
}

/// The class name of a window, which says what kind of window it is.
pub(super) fn class_name(window: HWND) -> String {
    let mut name = [0; 256];
    // SAFETY: the wrapper passes the length of `name`. Any handle is accepted.
    let length = unsafe { GetClassNameW(window, &mut name) };
    String::from_utf16_lossy(&name[..usize::try_from(length).unwrap_or(0)])
}

fn list(request: &ReadRequest) -> windows::core::Result<Vec<Window>> {
    // SAFETY: neither call has preconditions.
    let (own_process, shell) = unsafe { (GetCurrentProcessId(), process_of(GetShellWindow())) };
    let own_level = integrity_level(unsafe { GetCurrentProcess() });
    let windows = top_level_windows()?.into_iter().filter_map(|window| {
        let process = process_of(window);
        if (request.skip_own_windows && process == own_process) || !is_shown(window) {
            return None;
        }
        // Without a position, assume the worst.
        let frame = frame(window).unwrap_or(request.display);
        let shown = frame.intersection(&request.display)?;

        let class = class_name(window);
        // Store apps are drawn by their own process, inside a frame that belongs to another one.
        let app_process = match class.as_str() {
            "ApplicationFrameWindow" => store_app_process(window).unwrap_or(process),
            _ => process,
        };
        let (program, level) = inspect(app_process);
        let name = program.as_deref().and_then(Path::file_stem);
        let is_outlook = program
            .as_deref()
            .and_then(Path::file_name)
            .is_some_and(|name| name.eq_ignore_ascii_case(OUTLOOK));
        // SAFETY: these calls accept any handle.
        let (style, extended_style, is_hung) = unsafe {
            (
                GetWindowLongW(window, GWL_STYLE) as u32,
                GetWindowLongW(window, GWL_EXSTYLE) as u32,
                IsHungAppWindow(window).as_bool(),
            )
        };
        let is_layered = extended_style & WS_EX_LAYERED.0 != 0;
        let is_overlay = is_layered
            && extended_style & WS_EX_TRANSPARENT.0 != 0
            && 2.0 * shown.w * shown.h > request.display.w * request.display.h;
        // Windows keeps normal programs from asking programs with more rights for their text, and
        // what comes back can be incomplete. Not knowing the rights counts as more rights.
        let may_ask = matches!((level, own_level), (Some(theirs), Some(ours)) if theirs <= ours);
        let blocked = if !may_ask {
            Some(Unreadable::Failed)
        } else if is_outlook {
            Some(Unreadable::NoText)
        } else {
            is_hung.then_some(Unreadable::TimedOut)
        };
        Some(Window {
            key: Key {
                handle: window.0 as isize,
                process,
            },
            app: name
                .map_or(UNKNOWN_APP.into(), OsStr::to_string_lossy)
                .into(),
            program,
            frame,
            has_title: style & WS_CAPTION.0 == WS_CAPTION.0,
            is_firefox: class == "MozillaWindowClass",
            is_chromium: class.starts_with("Chrome_WidgetWin"),
            // The Start menu and notifications are often larger than what they draw.
            see_through: (is_layered && opacity(window) != Some(u8::MAX)) || class == STORE_WINDOW,
            is_overlay,
            is_shell: process == shell && shell != 0,
            blocked,
        })
    });
    Ok(windows.collect())
}

/// Every top-level window, front to back.
///
/// `EnumWindows` takes one consistent look, but leaves out the Start menu and search. Going from
/// window to window finds those too, but can miss some when the order changes on the way. So this
/// does both.
fn top_level_windows() -> windows::core::Result<Vec<HWND>> {
    let mut snapshot: Vec<HWND> = Vec::new();
    // SAFETY: `add_window` only runs during this call, while `snapshot` is alive and not used by
    // anything else.
    unsafe { EnumWindows(Some(add_window), LPARAM(&raw mut snapshot as isize))? };

    let mut windows = walk_windows();
    // Put what the walk missed behind the window it follows.
    let mut next = 0;
    for window in snapshot {
        match windows.iter().position(|&w| w == window) {
            Some(at) => next = at + 1,
            None => {
                windows.insert(next, window);
                next += 1;
            }
        }
    }
    Ok(windows)
}

/// SAFETY: `windows` must point to a `Vec<HWND>` that nothing else uses during the call.
unsafe extern "system" fn add_window(window: HWND, windows: LPARAM) -> BOOL {
    // SAFETY: guaranteed by the caller.
    unsafe { (*(windows.0 as *mut Vec<HWND>)).push(window) };
    true.into()
}

fn walk_windows() -> Vec<HWND> {
    // SAFETY: has no preconditions.
    let desktop = unsafe { GetDesktopWindow() };
    let mut found = Vec::new();
    for _ in 0..MAX_WALKS {
        found.clear();
        let mut seen = HashSet::new();
        let is_complete = loop {
            let last = found.last().copied();
            // SAFETY: no strings are passed, and a handle that is no longer valid gives an error.
            match unsafe { FindWindowExW(Some(desktop), last, PCWSTR::null(), PCWSTR::null()) } {
                // Seen before means that windows changed places.
                Ok(window) if !seen.insert(window.0) => break false,
                Ok(window) => found.push(window),
                // Either there are no more, or the last one closed and the way on is lost.
                // SAFETY: accepts any handle.
                Err(_) => break last.is_none() || unsafe { IsWindow(last) }.as_bool(),
            }
        };
        if is_complete {
            break;
        }
    }
    found
}

fn is_shown(window: HWND) -> bool {
    // SAFETY: these calls accept any handle.
    if unsafe { !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() } {
        return false;
    }
    // Cloaked windows are on another virtual desktop, or belong to a suspended app.
    let is_cloaked = window_attribute::<u32>(window, DWMWA_CLOAKED).is_some_and(|why| why != 0);
    !is_cloaked && opacity(window) != Some(0) && !is_left_out_of_captures(window)
}

/// Whether the app keeps the window out of captures, so that viewers see what is behind it.
///
/// Windows that turn black in captures instead (`WDA_MONITOR`) don't count. They do hide what is
/// behind them, and reading them like any other can only cover some of the black.
fn is_left_out_of_captures(window: HWND) -> bool {
    let mut affinity = 0;
    // SAFETY: `affinity` is valid for writes during the call. Any handle is accepted.
    let known = unsafe { GetWindowDisplayAffinity(window, &mut affinity) };
    known.is_ok() && affinity == WDA_EXCLUDEFROMCAPTURE.0
}

fn frame(window: HWND) -> Option<Rect> {
    // Without the shadow and the invisible borders, and always in real pixels.
    let visible = window_attribute(window, DWMWA_EXTENDED_FRAME_BOUNDS).map(rect);
    visible.filter(Rect::is_usable).or_else(|| {
        let mut bounds = RECT::default();
        // SAFETY: `bounds` is valid for writes during the call.
        unsafe { GetWindowRect(window, &mut bounds) }.ok()?;
        Some(rect(bounds))
    })
}

fn window_attribute<T: WindowAttribute>(window: HWND, which: DWMWINDOWATTRIBUTE) -> Option<T> {
    let mut value = T::default();
    // SAFETY: `value` is valid for writes of the size passed, and `WindowAttribute` types accept
    // any bytes.
    unsafe {
        DwmGetWindowAttribute(
            window,
            which,
            (&raw mut value).cast(),
            size_of::<T>() as u32,
        )
    }
    .ok()?;
    Some(value)
}

/// Plain numbers that the window manager can write into.
trait WindowAttribute: Copy + Default {}
impl WindowAttribute for u32 {}
impl WindowAttribute for RECT {}

/// How opaque a layered window is as a whole. `None` when only some of its pixels are, or when
/// the app hasn't said.
fn opacity(window: HWND) -> Option<u8> {
    let mut alpha = 0;
    let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS::default();
    // SAFETY: both are valid for writes during the call. It fails for windows without layers.
    unsafe { GetLayeredWindowAttributes(window, None, Some(&mut alpha), Some(&mut flags)) }.ok()?;
    if flags.0 & LWA_COLORKEY.0 != 0 {
        return None;
    }
    Some(if flags.0 & LWA_ALPHA.0 != 0 {
        alpha
    } else {
        u8::MAX
    })
}

/// The process that owns a window, or 0 when the window is gone.
fn process_of(window: HWND) -> u32 {
    let mut process = 0;
    // SAFETY: `process` is valid for writes during the call. Any handle is accepted.
    unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
    process
}

/// The process that draws a store app inside its frame.
fn store_app_process(frame: HWND) -> Option<u32> {
    let class = HSTRING::from(STORE_WINDOW);
    // SAFETY: `class` ends with a zero and outlives the call.
    let app = unsafe { FindWindowExW(Some(frame), None, &class, PCWSTR::null()) };
    app.ok().map(process_of)
}

/// The file of the program that a process runs, and its integrity level.
fn inspect(process: u32) -> (Option<PathBuf>, Option<u32>) {
    // SAFETY: the handle is new and belongs to this function, which closes it at the end.
    let handle = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).map(|h| Owned::new(h))
    };
    let Ok(handle) = handle else {
        return (None, None);
    };
    let mut path = [0; 1024];
    let mut length = path.len() as u32;
    // SAFETY: `length` says how much room `path` has, and both outlive the call.
    let named = unsafe {
        let path = PWSTR(path.as_mut_ptr());
        QueryFullProcessImageNameW(*handle, PROCESS_NAME_WIN32, path, &mut length)
    };
    let program = named
        .ok()
        .and_then(|()| path.get(..length as usize))
        .map(|path| OsString::from_wide(path).into());
    (program, integrity_level(*handle))
}

/// How much a process is trusted. Programs running as administrator are above normal ones.
/// `None` when the process won't say, which those with more rights than this one often don't.
fn integrity_level(process: HANDLE) -> Option<u32> {
    // Room for the label and the longest possible identifier behind it, aligned for pointers.
    let mut label = [0u64; 16];
    // SAFETY: `token` is valid for writes, and then belongs to this function, which closes it.
    // `label` is valid for writes of the size passed. On success it starts with a
    // `TOKEN_MANDATORY_LABEL` that points to an identifier inside `label`, and the index of its
    // last part is below the count that the identifier itself gives.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let token = Owned::new(token);
        let size = size_of_val(&label) as u32;
        let buffer = label.as_mut_ptr().cast();
        GetTokenInformation(*token, TokenIntegrityLevel, Some(buffer), size, &mut 0).ok()?;
        let id = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let last = (*GetSidSubAuthorityCount(id)).checked_sub(1)?;
        Some(*GetSidSubAuthority(id, u32::from(last)))
    }
}
