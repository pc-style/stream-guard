//! Captures with DXGI desktop duplication.
//!
//! Duplication says explicitly that nothing changed, and fails when another desktop or mode takes
//! over. Windows.Graphics.Capture only goes quiet in all of these cases, so an earlier picture
//! could be repeated as if it were current.

#[path = "windows/displays.rs"]
mod displays;
#[path = "windows/picture.rs"]
mod picture;
#[path = "windows/source.rs"]
mod source;

use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{E_ACCESSDENIED, ERROR_SUCCESS, HANDLE},
    Graphics::Dxgi::DXGI_ERROR_SESSION_DISCONNECTED,
    System::{
        Power::{
            DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, HPOWERNOTIFY, POWERBROADCAST_SETTING,
            PowerSettingRegisterNotification, PowerSettingUnregisterNotification,
        },
        SystemServices::GUID_SESSION_DISPLAY_STATUS,
    },
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_POWERSETTINGCHANGE},
    },
};

use self::source::Source;
use crate::{CaptureError, Display, FrameSink, Options};

/// How long to keep trying when capture fails for a reason that should pass quickly, such as a
/// change of display mode or a reset of the graphics card.
const GIVE_UP: Duration = Duration::from_secs(10);

const RETRY: Duration = Duration::from_millis(500);

pub(crate) struct Capture {
    display: Display,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    pub(crate) fn start(options: &Options, mut sink: FrameSink) -> Result<Self, CaptureError> {
        let display = displays()?
            .into_iter()
            .find(|display| match &options.display_id {
                Some(id) => display.id == *id,
                // The corner of the main display is where the desktop's coordinates start.
                None => (display.desktop.x, display.desktop.y) == (0.0, 0.0),
            })
            .ok_or(CaptureError::DisplayNotFound)?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::Builder::new()
            .name("capture".into())
            .spawn({
                let (id, options, stop) = (display.id.clone(), options.clone(), stop.clone());
                move || {
                    if let Err(error) = run(&id, &options, &stop, &mut sink) {
                        sink(Err(error));
                    }
                }
            })
            .map_err(|error| CaptureError::Failed(error.to_string()))?;
        Ok(Self {
            display,
            stop,
            thread: Some(thread),
        })
    }

    pub(crate) fn display(&self) -> &Display {
        &self.display
    }

    /// Windows can hide a window from capture, but only from every program at once. This code
    /// also runs inside OBS, where the windows aren't ours to hide.
    pub(crate) fn leaves_out_own_windows(&self) -> bool {
        false
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            // When the sink itself drops the capture, waiting would never end. The thread then
            // stops as soon as the sink returns.
            if thread.thread().id() != thread::current().id() {
                // An error means that the sink panicked, and the thread has ended either way.
                let _ = thread.join();
            }
        }
    }
}

pub(crate) fn displays() -> Result<Vec<Display>, CaptureError> {
    let monitors = displays::monitors();
    Ok(monitors
        .into_iter()
        .map(|monitor| monitor.display)
        .collect())
}

pub(crate) fn has_permission() -> bool {
    true
}

pub(crate) fn request_permission() {}

/// Why there are no pictures right now.
enum Trouble {
    /// The screen shows something that apps can't see, such as the lock screen or a UAC prompt,
    /// or it is off. This lasts as long as the user wants.
    Away,
    /// This should pass quickly. If it doesn't, capture ends with this error.
    Broken(CaptureError),
}

impl Trouble {
    fn failed(reason: &str) -> Self {
        Self::Broken(CaptureError::Failed(reason.into()))
    }
}

impl From<windows::core::Error> for Trouble {
    fn from(error: windows::core::Error) -> Self {
        match error.code() {
            E_ACCESSDENIED | DXGI_ERROR_SESSION_DISCONNECTED => Self::Away,
            _ => Self::failed(&error.to_string()),
        }
    }
}

/// Sends frames until told to stop, or until capture can't go on.
fn run(
    display_id: &str,
    options: &Options,
    stop: &AtomicBool,
    sink: &mut FrameSink,
) -> Result<(), CaptureError> {
    // Windows only duplicates a display for threads that know about display scaling. This doesn't
    // touch the rest of the process.
    // SAFETY: a plain call with a constant.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let _display_power = DisplayPower::watch()?;

    let interval = Duration::from_secs(1) / options.fps.max(1);
    let mut next = Instant::now();
    let mut source: Option<Source> = None;
    let mut sent = None;
    let mut broken_since = None;
    while !stop.load(Relaxed) {
        let frame = match &mut source {
            // A display that is off keeps its last picture while the windows behind it change.
            // Windows reports that as "nothing changed", so the picture must not be used again.
            _ if DISPLAY_IS_OFF.load(Relaxed) => Err(Trouble::Away),
            Some(source) => source.next_frame(sent),
            None => Source::open(display_id, options).map(|opened| {
                source = Some(opened);
                None
            }),
        };
        match frame {
            Ok(frame) => {
                if let Some(frame) = frame {
                    broken_since = None;
                    sent = Some(frame.captured);
                    sink(Ok(frame));
                }
                let now = Instant::now();
                next = (next + interval).max(now);
                thread::sleep(next - now);
            }
            Err(trouble) => {
                match trouble {
                    Trouble::Away => broken_since = None,
                    Trouble::Broken(error) => {
                        let since: &mut Instant = broken_since.get_or_insert_with(Instant::now);
                        if since.elapsed() > GIVE_UP {
                            return Err(error);
                        }
                    }
                }
                // Losing a source is normal when the mode changes, and the next one often works.
                if source.take().is_none() {
                    thread::park_timeout(RETRY);
                }
            }
        }
    }
    Ok(())
}

/// Shared by every capture, because it is the same for all of them.
static DISPLAY_IS_OFF: AtomicBool = AtomicBool::new(false);

/// Keeps [`DISPLAY_IS_OFF`] up to date while it exists.
struct DisplayPower(HPOWERNOTIFY);

impl DisplayPower {
    fn watch() -> Result<Self, CaptureError> {
        let parameters = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(display_power_changed),
            ..Default::default()
        };
        let mut registration = std::ptr::null_mut();
        // SAFETY: with this flag, the recipient is a pointer to these parameters. The callback
        // uses no context, so nothing has to outlive the registration.
        let result = unsafe {
            PowerSettingRegisterNotification(
                &GUID_SESSION_DISPLAY_STATUS,
                DEVICE_NOTIFY_CALLBACK,
                HANDLE((&raw const parameters).cast_mut().cast()),
                &mut registration,
            )
        };
        if result != ERROR_SUCCESS {
            return Err(CaptureError::Failed(format!(
                "Windows doesn't say whether the display is on (error {})",
                result.0
            )));
        }
        Ok(Self(HPOWERNOTIFY(registration as isize)))
    }
}

impl Drop for DisplayPower {
    fn drop(&mut self) {
        // SAFETY: the registration is valid and is given up only once. If that fails, the callback
        // still only touches a static.
        let _ = unsafe { PowerSettingUnregisterNotification(self.0) };
    }
}

/// Windows calls this once right after registering, and then at every change.
unsafe extern "system" fn display_power_changed(
    _: *const c_void,
    event: u32,
    setting: *const c_void,
) -> u32 {
    if event == PBT_POWERSETTINGCHANGE && !setting.is_null() {
        // SAFETY: with this event, Windows passes a valid POWERBROADCAST_SETTING.
        let state = unsafe { (*setting.cast::<POWERBROADCAST_SETTING>()).Data[0] };
        // 0 is off, 1 is on and 2 is dimmed.
        DISPLAY_IS_OFF.store(state == 0, Relaxed);
    }
    ERROR_SUCCESS.0
}
