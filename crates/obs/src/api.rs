//! The part of libobs this plugin uses, found at run time in the OBS process.
//!
//! Checked against the headers of OBS 30.2.3, 31.0.0, 32.2.2 and 33.0.3, where all of it has the
//! same layout and signatures.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_longlong, c_void},
    marker::{PhantomData, PhantomPinned},
    ptr,
    sync::OnceLock,
};

use libloading::Library;
use pii_guard_core::Frame;

/// The oldest OBS this plugin supports, as `obs_module_ver` reports it. OBS refuses plugins that
/// name a newer version than its own, so this must not follow the newest release.
pub const OLDEST_OBS: u32 = 30 << 24 | 2 << 16;

macro_rules! opaque {
    ($($name:ident)*) => {$(
        /// Owned by libobs and only used through pointers.
        #[repr(C)]
        pub struct $name {
            _data: [u8; 0],
            _not_send: PhantomData<(*mut u8, PhantomPinned)>,
        }
    )*};
}

opaque!(ObsSource ObsData ObsProperties ObsProperty);

pub type OnClick = unsafe extern "C" fn(*mut ObsProperties, *mut ObsProperty, *mut c_void) -> bool;

/// The start of `struct obs_source_info`. OBS gets the size of this struct with it and treats the
/// fields after it as empty. A larger size than its own would make it refuse the source.
#[repr(C)]
pub struct SourceInfo {
    pub id: *const c_char,
    pub kind: c_int,
    pub output_flags: u32,
    pub get_name: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
    pub create: Option<unsafe extern "C" fn(*mut ObsData, *mut ObsSource) -> *mut c_void>,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    pub get_width: Unused,
    pub get_height: Unused,
    pub get_defaults: Option<unsafe extern "C" fn(*mut ObsData)>,
    pub get_properties: Option<unsafe extern "C" fn(*mut c_void) -> *mut ObsProperties>,
    pub update: Option<unsafe extern "C" fn(*mut c_void, *mut ObsData)>,
    pub activate: Unused,
    pub deactivate: Unused,
    pub show: Option<unsafe extern "C" fn(*mut c_void)>,
    pub hide: Option<unsafe extern "C" fn(*mut c_void)>,
    pub video_tick: Option<unsafe extern "C" fn(*mut c_void, f32)>,
    /// From `video_render` to `audio_mix`.
    pub unused: [Unused; 21],
    pub icon: c_int,
}

/// A callback or pointer this plugin leaves empty.
pub type Unused = Option<unsafe extern "C" fn()>;

pub const SOURCE_TYPE_INPUT: c_int = 0;
/// `OBS_SOURCE_VIDEO | OBS_SOURCE_ASYNC`
pub const ASYNC_VIDEO: u32 = 1 | 1 << 2;
pub const ICON_DESKTOP_CAPTURE: c_int = 6;

/// `struct obs_source_frame2`
#[repr(C)]
struct SourceFrame {
    data: [*const u8; 8],
    linesize: [u32; 8],
    width: u32,
    height: u32,
    timestamp: u64,
    format: c_int,
    range: c_int,
    color_matrix: [f32; 16],
    color_range_min: [f32; 3],
    color_range_max: [f32; 3],
    flip: bool,
    flags: u8,
    trc: u8,
}

/// Ignores the fourth byte, so a picture can never be see-through.
const FORMAT_BGRX: c_int = 8;
const RANGE_FULL: c_int = 2;

const COMBO_TYPE_LIST: c_int = 2;
const COMBO_FORMAT_STRING: c_int = 3;
const TEXT_INFO: c_int = 3;

#[derive(Clone, Copy)]
#[repr(i32)]
pub enum Level {
    Normal = 0,
    Warning = 1,
    Error = 2,
}

macro_rules! functions {
    ($($name:ident: fn($($arg:ty),*) $(-> $out:ty)?;)*) => {
        struct Functions {
            /// Takes a C format string and its arguments.
            blog: unsafe extern "C" fn(c_int, *const c_char, ...),
            $($name: unsafe extern "C" fn($($arg),*) $(-> $out)?,)*
        }

        impl Functions {
            /// # Safety
            ///
            /// `obs` must be libobs 30.2 or newer.
            unsafe fn find(obs: &Library) -> Result<Self, libloading::Error> {
                // SAFETY: the caller promises that this is libobs, where these names have these
                // signatures. The pointers outlive `obs` because OBS never unloads libobs.
                unsafe {
                    Ok(Self {
                        blog: *obs.get("blog")?,
                        $($name: *obs.get(stringify!($name))?,)*
                    })
                }
            }
        }
    };
}

functions! {
    obs_register_source_s: fn(*const SourceInfo, usize);
    obs_source_preload_video2: fn(*mut ObsSource, *const SourceFrame);
    obs_source_show_preloaded_video: fn(*mut ObsSource);
    obs_source_update_properties: fn(*mut ObsSource);
    obs_data_get_string: fn(*mut ObsData, *const c_char) -> *const c_char;
    obs_data_get_int: fn(*mut ObsData, *const c_char) -> c_longlong;
    obs_data_set_default_int: fn(*mut ObsData, *const c_char, c_longlong);
    obs_properties_create: fn() -> *mut ObsProperties;
    obs_properties_add_list: fn(*mut ObsProperties, *const c_char, *const c_char, c_int, c_int)
        -> *mut ObsProperty;
    obs_property_list_add_string: fn(*mut ObsProperty, *const c_char, *const c_char) -> usize;
    obs_properties_add_int: fn(*mut ObsProperties, *const c_char, *const c_char, c_int, c_int, c_int)
        -> *mut ObsProperty;
    obs_property_int_set_suffix: fn(*mut ObsProperty, *const c_char);
    obs_properties_add_text: fn(*mut ObsProperties, *const c_char, *const c_char, c_int)
        -> *mut ObsProperty;
    obs_property_text_set_info_type: fn(*mut ObsProperty, c_int);
    obs_properties_add_button2: fn(*mut ObsProperties, *const c_char, *const c_char, OnClick, *mut c_void)
        -> *mut ObsProperty;
}

static FUNCTIONS: OnceLock<Functions> = OnceLock::new();

/// Finds libobs in this process. Nothing else here does anything before this succeeds.
pub fn connect() -> Result<(), libloading::Error> {
    #[cfg(unix)]
    let obs: Library = libloading::os::unix::Library::this().into();
    #[cfg(windows)]
    let obs: Library = libloading::os::windows::Library::open_already_loaded("obs.dll")?.into();
    // SAFETY: only OBS loads this plugin, and the names are only found in libobs.
    let functions = unsafe { Functions::find(&obs)? };
    // OBS loads a plugin once. If it ever did so again, it would find the same functions.
    let _ = FUNCTIONS.set(functions);
    Ok(())
}

pub fn log(level: Level, message: &str) {
    let Some(obs) = FUNCTIONS.get() else { return };
    let level = match level {
        Level::Normal => 300,
        Level::Warning => 200,
        Level::Error => 100,
    };
    // SAFETY: "%s" takes one C string, and both strings live until the call returns.
    unsafe { (obs.blog)(level, c"[PII Guard] %s".as_ptr(), text(message).as_ptr()) }
}

/// Registers a source type. Only valid inside `obs_module_load`.
pub fn register(info: &SourceInfo) {
    let Some(obs) = FUNCTIONS.get() else { return };
    // SAFETY: `info` starts like `obs_source_info`, and OBS copies no more than the given size.
    unsafe { (obs.obs_register_source_s)(info, size_of::<SourceInfo>()) }
}

/// One source in the user's scenes.
#[derive(Clone, Copy)]
pub struct Handle(*mut ObsSource);

// SAFETY: OBS locks inside the functions used here, which it documents for use on any thread.
unsafe impl Send for Handle {}

impl Handle {
    /// # Safety
    ///
    /// `source` must stay valid for as long as the handle is used.
    pub unsafe fn new(source: *mut ObsSource) -> Self {
        Self(source)
    }

    /// Replaces the picture right away. Call it from one thread at a time.
    ///
    /// This is the way OBS's own media source shows its first frame. It leaves out the queue
    /// behind `obs_source_output_video`, for three reasons: the queue adds delay, emptying it
    /// leaves the last picture in video memory until the next one is drawn, and OBS's "Video
    /// Delay (Async)" filter keeps old frames from it and shows them after a stop.
    ///
    /// Returns false, and changes nothing, when the pixels don't match the frame's size.
    #[must_use]
    pub fn show(self, frame: &Frame) -> bool {
        let Some(obs) = FUNCTIONS.get() else {
            return false;
        };
        let Some(linesize) = frame.width.checked_mul(4) else {
            return false;
        };
        let bytes = (linesize as usize).checked_mul(frame.height as usize);
        if frame.pixels.is_empty() || bytes != Some(frame.pixels.len()) {
            return false;
        }
        let mut picture = SourceFrame {
            data: [ptr::null(); 8],
            linesize: [0; 8],
            width: frame.width,
            height: frame.height,
            // Only the queue and sound use it.
            timestamp: 0,
            format: FORMAT_BGRX,
            range: RANGE_FULL,
            color_matrix: [0.0; 16],
            color_range_min: [0.0; 3],
            color_range_max: [0.0; 3],
            flip: false,
            flags: 0,
            trc: 0,
        };
        picture.data[0] = frame.pixels.as_ptr();
        picture.linesize[0] = linesize;
        // SAFETY: the source is valid, and OBS copies `height` lines of `linesize` bytes before
        // the first call returns, which the check above found to be there.
        unsafe {
            (obs.obs_source_preload_video2)(self.0, &picture);
            (obs.obs_source_show_preloaded_video)(self.0);
        }
        true
    }

    /// Makes an open properties window ask for the properties again.
    pub fn refresh_properties(self) {
        if let Some(obs) = FUNCTIONS.get() {
            // SAFETY: the source is valid.
            unsafe { (obs.obs_source_update_properties)(self.0) }
        }
    }
}

/// The settings OBS saves with a source.
pub struct Settings(*mut ObsData);

impl Settings {
    /// # Safety
    ///
    /// `data` must stay valid for as long as this is used.
    pub unsafe fn new(data: *mut ObsData) -> Self {
        Self(data)
    }

    pub fn string(&self, name: &CStr) -> String {
        let Some(obs) = FUNCTIONS.get() else {
            return String::new();
        };
        // SAFETY: the settings are valid. OBS returns a C string that lives until they change,
        // which can't happen before it is copied here, or null.
        unsafe {
            let value = (obs.obs_data_get_string)(self.0, name.as_ptr());
            if value.is_null() {
                return String::new();
            }
            CStr::from_ptr(value).to_string_lossy().into_owned()
        }
    }

    pub fn number(&self, name: &CStr) -> i64 {
        let Some(obs) = FUNCTIONS.get() else { return 0 };
        // SAFETY: the settings are valid.
        unsafe { (obs.obs_data_get_int)(self.0, name.as_ptr()) }
    }

    pub fn set_default_number(&self, name: &CStr, value: i64) {
        if let Some(obs) = FUNCTIONS.get() {
            // SAFETY: the settings are valid.
            unsafe { (obs.obs_data_set_default_int)(self.0, name.as_ptr(), value) }
        }
    }
}

/// What the properties window of a source shows.
pub struct Properties {
    obs: &'static Functions,
    list: *mut ObsProperties,
}

impl Properties {
    pub fn new() -> Option<Self> {
        let obs = FUNCTIONS.get()?;
        // SAFETY: it takes nothing, and may be called at any time.
        let list = unsafe { (obs.obs_properties_create)() };
        Some(Self { obs, list })
    }

    /// Adds a drop-down list. Each choice is a label and the value it saves.
    pub fn choice(&self, name: &CStr, label: &str, choices: &[(String, String)]) {
        let (name, label) = (name.as_ptr(), text(label));
        // SAFETY: OBS made `self.list`, accepts a null property, and copies the strings.
        unsafe {
            let property = (self.obs.obs_properties_add_list)(
                self.list,
                name,
                label.as_ptr(),
                COMBO_TYPE_LIST,
                COMBO_FORMAT_STRING,
            );
            for (label, value) in choices {
                let (label, value) = (text(label), text(value));
                (self.obs.obs_property_list_add_string)(property, label.as_ptr(), value.as_ptr());
            }
        }
    }

    pub fn number(&self, name: &CStr, label: &str, range: (i32, i32), step: i32, unit: &str) {
        let (name, label, unit) = (name.as_ptr(), text(label), text(unit));
        // SAFETY: OBS made `self.list`, accepts a null property, and copies the strings.
        unsafe {
            let property = (self.obs.obs_properties_add_int)(
                self.list,
                name,
                label.as_ptr(),
                range.0,
                range.1,
                step,
            );
            (self.obs.obs_property_int_set_suffix)(property, unit.as_ptr());
        }
    }

    pub fn note(&self, name: &CStr, message: &str, level: Level) {
        let (name, message) = (name.as_ptr(), text(message));
        // SAFETY: OBS made `self.list`, accepts a null property, and copies the strings.
        unsafe {
            let property =
                (self.obs.obs_properties_add_text)(self.list, name, message.as_ptr(), TEXT_INFO);
            (self.obs.obs_property_text_set_info_type)(property, level as c_int);
        }
    }

    /// Adds a button. `click` gets the pointer that the source's `create` returned.
    pub fn button(&self, name: &CStr, label: &str, click: OnClick) {
        let (name, label) = (name.as_ptr(), text(label));
        // SAFETY: OBS made `self.list`, accepts a null property, and copies the strings.
        unsafe {
            (self.obs.obs_properties_add_button2)(
                self.list,
                name,
                label.as_ptr(),
                click,
                ptr::null_mut(),
            );
        }
    }

    /// OBS frees the properties it gets from a source.
    pub fn into_raw(self) -> *mut ObsProperties {
        self.list
    }
}

fn text(message: &str) -> CString {
    CString::new(message.replace('\0', "")).unwrap_or_default()
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use std::mem::offset_of;

    use super::*;

    /// The numbers were printed by a C program built with OBS's headers.
    #[test]
    fn structs_match_the_c_headers() {
        assert_eq!(offset_of!(SourceInfo, output_flags), 12);
        assert_eq!(offset_of!(SourceInfo, create), 24);
        assert_eq!(offset_of!(SourceInfo, get_defaults), 56);
        assert_eq!(offset_of!(SourceInfo, update), 72);
        assert_eq!(offset_of!(SourceInfo, show), 96);
        assert_eq!(offset_of!(SourceInfo, video_tick), 112);
        assert_eq!(offset_of!(SourceInfo, icon), 288);

        assert_eq!(offset_of!(SourceFrame, linesize), 64);
        assert_eq!(offset_of!(SourceFrame, timestamp), 104);
        assert_eq!(offset_of!(SourceFrame, format), 112);
        assert_eq!(offset_of!(SourceFrame, color_range_max), 196);
        assert_eq!(offset_of!(SourceFrame, trc), 210);
        assert_eq!(size_of::<SourceFrame>(), 216);
    }
}
