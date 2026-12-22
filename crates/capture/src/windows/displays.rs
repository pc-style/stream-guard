//! Which displays there are, and where.

use pii_guard_core::Rect;
use windows::{
    Win32::{
        Devices::Display::{
            DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
            DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
            DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
            GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
        },
        Foundation::ERROR_SUCCESS,
        Graphics::Gdi::{
            DEVMODEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS,
            ENUM_DISPLAY_SETTINGS_FLAGS, EnumDisplayDevicesW, EnumDisplaySettingsExW,
        },
        UI::WindowsAndMessaging::EDD_GET_DEVICE_INTERFACE_NAME,
    },
    core::PCWSTR,
};

use crate::Display;

pub(crate) struct Monitor {
    pub display: Display,
    /// What Windows calls the display right now, such as `\\.\DISPLAY1`. This can change at any
    /// restart, so it is only an id when Windows has nothing better.
    pub device: DeviceName,
}

pub(crate) type DeviceName = [u16; 32];

pub(crate) fn monitors() -> Vec<Monitor> {
    let targets = targets();
    let mut monitors = Vec::new();
    for screen in devices(PCWSTR::null(), 0) {
        let device = screen.DeviceName;
        let Some(desktop) = desktop(&device) else {
            continue;
        };
        let mut add = |id: String, name: String| {
            let id = if id.is_empty() { text(&device) } else { id };
            let name = if name.is_empty() { text(&device) } else { name };
            monitors.push(Monitor {
                display: Display { id, name, desktop },
                device,
            });
        };
        let connected = devices(PCWSTR(device.as_ptr()), EDD_GET_DEVICE_INTERFACE_NAME);
        if connected.is_empty() {
            add(String::new(), String::new());
        }
        for monitor in connected {
            let id = text(&monitor.DeviceID);
            // Often "Generic PnP Monitor", so the name the monitor gives itself is better.
            let name = targets
                .iter()
                .find(|target| text(&target.monitorDevicePath) == id)
                .map(|target| text(&target.monitorFriendlyDeviceName))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| text(&monitor.DeviceString));
            add(id, name);
        }
    }
    monitors
}

/// Where a display is on the desktop, in physical pixels whatever the process's DPI mode is.
pub(crate) fn desktop(device: &DeviceName) -> Option<Rect> {
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: `device` ends with a zero, because Windows wrote it as a string that fits, and
    // `dmSize` tells Windows how much of `mode` it may write.
    let position = unsafe {
        EnumDisplaySettingsExW(
            PCWSTR(device.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
            ENUM_DISPLAY_SETTINGS_FLAGS(0),
        )
        .ok()
        .ok()?;
        // For displays, this is the part of the union that Windows fills in.
        mode.Anonymous1.Anonymous2.dmPosition
    };
    let desktop = Rect::new(
        position.x.into(),
        position.y.into(),
        mode.dmPelsWidth.into(),
        mode.dmPelsHeight.into(),
    );
    desktop.is_usable().then_some(desktop)
}

/// How bright an HDR display shows plain white, where 1 is 80 nits.
pub(crate) fn plain_white(display_id: &str) -> Option<f32> {
    let target = targets()
        .into_iter()
        .find(|target| text(&target.monitorDevicePath) == display_id)?;
    let mut level = DISPLAYCONFIG_SDR_WHITE_LEVEL {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
            ..target.header
        },
        ..Default::default()
    };
    // SAFETY: the header is the start of a struct of the type and size it names.
    let result = unsafe { DisplayConfigGetDeviceInfo((&raw mut level).cast()) };
    (result == 0 && level.SDRWhiteLevel > 0).then(|| level.SDRWhiteLevel as f32 / 1000.0)
}

/// The monitors in use, with their own names. Empty when Windows won't say, as in remote sessions.
fn targets() -> Vec<DISPLAYCONFIG_TARGET_DEVICE_NAME> {
    let (mut path_count, mut mode_count) = (0, 0);
    // SAFETY: both pointers are valid for writing.
    let result = unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
    };
    if result != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
    // SAFETY: the counts are the lengths of the two arrays, and Windows writes no more than that.
    let result = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    };
    if result != ERROR_SUCCESS {
        return Vec::new();
    }
    paths.truncate(path_count as usize);
    paths
        .iter()
        .filter_map(|path| {
            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            // SAFETY: the header is the start of a struct of the type and size it names.
            let result = unsafe { DisplayConfigGetDeviceInfo((&raw mut target).cast()) };
            (result == 0).then_some(target)
        })
        .collect()
}

/// The screens that are part of the desktop, or the monitors that are active on one screen.
fn devices(screen: PCWSTR, flags: u32) -> Vec<DISPLAY_DEVICEW> {
    (0..)
        .map_while(|index| {
            let mut device = DISPLAY_DEVICEW {
                cb: size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            // SAFETY: `screen` is null or a string that ends with a zero, and `cb` tells Windows
            // how much of `device` it may write.
            let found = unsafe { EnumDisplayDevicesW(screen, index, &mut device, flags) };
            found.as_bool().then_some(device)
        })
        // For monitors the same bit is called DISPLAY_DEVICE_ACTIVE.
        .filter(|device| device.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0 != 0)
        .collect()
}

pub(crate) fn text(wide: &[u16]) -> String {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}
