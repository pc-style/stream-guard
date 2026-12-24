//! What the window server shows.

use std::{
    ffi::c_void,
    mem, process,
    ptr::{self, NonNull},
    sync::LazyLock,
};

use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_graphics::{
    CGWindowListCopyWindowInfo, CGWindowListOption, kCGMainMenuWindowLevel, kCGNullWindowID,
    kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerName,
    kCGWindowOwnerPID,
};
use pii_guard_core::Rect;

use super::{ax, text::hides};

/// The cursor and the dots that say a camera or a microphone is on are above this layer.
const ABOVE_EVERYTHING: i32 = i32::MAX - 100;

/// A window on the display.
#[derive(Clone, Debug)]
pub(super) struct Window {
    pub(super) id: u32,
    pub(super) pid: i32,
    pub(super) app: String,
    pub(super) frame: Rect,
    /// 0 for normal windows, more for what floats above them, less for the desktop.
    pub(super) layer: i32,
    /// Whether nothing shines through it.
    pub(super) opaque: bool,
    /// Windows in front of this one that nothing shines through.
    pub(super) behind: Vec<Rect>,
    /// Those of the same app. It can only say what is at a point that none of them hides.
    pub(super) behind_own: Vec<Rect>,
    /// The other windows of the same app in front of this one, except those that say themselves that
    /// they are see-through. Something may shine through at their round corners, but the app gives
    /// them as what is at a point, unless they let the mouse through.
    pub(super) floating_own: Vec<Rect>,
}

impl Window {
    /// The strip at the top of the screen, which the window server owns. The text in it belongs
    /// to the app in front.
    pub(super) fn is_menu_bar(&self) -> bool {
        self.layer == kCGMainMenuWindowLevel && self.belongs_to_window_server()
    }

    fn belongs_to_window_server(&self) -> bool {
        self.app == WINDOW_SERVER
    }
}

const WINDOW_SERVER: &str = "Window Server";

/// The windows that show on the display, front to back, and where the ones of this process are.
/// With `skip_own`, those are left out of the windows, and don't hide the ones behind them either.
/// `None` when the window server doesn't answer.
pub(super) fn windows(display: &Rect, skip_own: bool) -> Option<(Vec<Window>, Vec<Rect>)> {
    let this_process = i32::try_from(process::id()).ok();
    let list = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, kCGNullWindowID)?;
    // SAFETY: the list holds one dictionary per window, which `parse` checks again.
    let list = unsafe { &*ptr::from_ref(&*list).cast::<objc2_core_foundation::CFArray<CFType>>() };
    let mut windows: Vec<Window> = Vec::new();
    let mut opaque: Vec<(i32, Rect)> = Vec::new();
    let mut others: Vec<(i32, Rect)> = Vec::new();
    let mut own: Vec<Rect> = Vec::new();
    for info in list {
        let Some((mut window, alpha)) = parse(&info) else {
            continue;
        };
        if Some(window.pid) == this_process {
            own.push(window.frame);
            if skip_own {
                continue;
            }
        }
        if alpha <= 0.0 || window.frame.intersection(display).is_none() {
            continue;
        }
        // The window server draws the backdrop and the cursor itself, and there is no text in
        // them.
        if window.belongs_to_window_server()
            && (window.layer < 0 || window.layer > ABOVE_EVERYTHING)
        {
            continue;
        }
        if opaque.iter().any(|(_, front)| hides(front, &window.frame)) {
            continue;
        }
        window.behind = opaque.iter().map(|front| front.1).collect();
        let same_app = |fronts: &[(i32, Rect)]| {
            let own = fronts.iter().filter(|front| front.0 == window.pid);
            own.map(|front| front.1).collect()
        };
        (window.behind_own, window.floating_own) = (same_app(&opaque), same_app(&others));
        // Only normal windows, because overlays often forget to say that they are see-through.
        window.opaque = window.layer == 0 && alpha >= 1.0 && is_opaque(window.id);
        if window.opaque {
            opaque.push((window.pid, window.frame));
        } else if alpha >= 1.0 {
            others.push((window.pid, window.frame));
        }
        windows.push(window);
    }
    Some((windows, own))
}

/// Where a window is now. `None` when it is gone or the window server doesn't answer.
pub(super) fn frame_of(id: u32) -> Option<Rect> {
    let frames = places(CGWindowListOption::OptionIncludingWindow, id)?;
    frames
        .into_iter()
        .find(|place| place.0 == id)
        .map(|place| place.1)
}

/// Where each window on the display is. Much quicker than [`windows`].
pub(super) fn frames() -> Option<Vec<(u32, Rect)>> {
    places(CGWindowListOption::OptionOnScreenOnly, kCGNullWindowID)
}

fn places(option: CGWindowListOption, id: u32) -> Option<Vec<(u32, Rect)>> {
    let list = CGWindowListCopyWindowInfo(option, id)?;
    // SAFETY: as in `windows`.
    let list = unsafe { &*ptr::from_ref(&*list).cast::<objc2_core_foundation::CFArray<CFType>>() };
    // SAFETY: a constant string.
    let number = unsafe { kCGWindowNumber };
    let place = |info: CFRetained<CFType>| {
        let info = dictionary(&info)?;
        Some((whole(info, number)?.try_into().ok()?, bounds(info)?))
    };
    Some(list.iter().filter_map(place).collect())
}

/// Reads one entry of the list, and how visible the window is.
fn parse(info: &CFType) -> Option<(Window, f64)> {
    let info = dictionary(info)?;
    // SAFETY: these are constant strings.
    let (number, pid, name, layer, alpha) = unsafe {
        (
            kCGWindowNumber,
            kCGWindowOwnerPID,
            kCGWindowOwnerName,
            kCGWindowLayer,
            kCGWindowAlpha,
        )
    };
    let frame = bounds(info)?;
    let app = info
        .get(name)
        .and_then(|name| ax::text(&name).ok().flatten());
    let window = Window {
        id: whole(info, number)?.try_into().ok()?,
        pid: whole(info, pid)?.try_into().ok()?,
        app: app.unwrap_or_default(),
        frame,
        layer: whole(info, layer)?.try_into().ok()?,
        opaque: false,
        behind: Vec::new(),
        behind_own: Vec::new(),
        floating_own: Vec::new(),
    };
    let alpha = float(info, alpha).unwrap_or(1.0);
    // Apps park windows of one point somewhere to keep them alive.
    (frame.w > 1.0 && frame.h > 1.0).then_some((window, alpha))
}

fn bounds(info: &CFDictionary<CFString, CFType>) -> Option<Rect> {
    // SAFETY: a constant string.
    let bounds = info.get(unsafe { kCGWindowBounds })?;
    let bounds = dictionary(&bounds)?;
    let side = |name| float(bounds, &CFString::from_static_str(name));
    Some(Rect::new(
        side("X")?,
        side("Y")?,
        side("Width")?,
        side("Height")?,
    ))
}

fn dictionary(value: &CFType) -> Option<&CFDictionary<CFString, CFType>> {
    let dictionary = value.downcast_ref::<CFDictionary>()?;
    // SAFETY: the dictionaries of the window server have strings as keys and objects as values.
    Some(unsafe { &*ptr::from_ref(dictionary).cast() })
}

fn whole(info: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<i64> {
    number(info, key)?.as_i64()
}

fn float(info: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<f64> {
    number(info, key)?.as_f64()
}

fn number(info: &CFDictionary<CFString, CFType>, key: &CFString) -> Option<CFRetained<CFNumber>> {
    info.get(key)?.downcast().ok()
}

/// Whether the window server draws this window without letting anything behind it through. When
/// it doesn't say, the window counts as see-through, and the text behind it is covered as well.
fn is_opaque(window: u32) -> bool {
    type Connection = unsafe extern "C" fn() -> i32;
    type GetOpacity = unsafe extern "C" fn(i32, u32, *mut u32) -> i32;
    static FUNCTIONS: LazyLock<Option<(Connection, GetOpacity)>> = LazyLock::new(|| {
        let connection = ax::private_function(c"CGSMainConnectionID")?;
        let opacity = ax::private_function(c"CGSGetWindowOpacity")?;
        // SAFETY: the first takes nothing and returns a number. The second takes that number, a
        // window ID and a pointer to a `bool`, and returns an error code.
        Some(unsafe {
            (
                mem::transmute::<NonNull<c_void>, Connection>(connection),
                mem::transmute::<NonNull<c_void>, GetOpacity>(opacity),
            )
        })
    });
    let Some((connection, opacity)) = *FUNCTIONS else {
        return false;
    };
    // Larger than the `bool` that is written, and zero, so any other size is fine as well.
    let mut answer = 0_u32;
    // SAFETY: the pointer is valid for the write, and every window ID is allowed.
    let error = unsafe { opacity(connection(), window, &raw mut answer) };
    error == 0 && answer != 0
}
