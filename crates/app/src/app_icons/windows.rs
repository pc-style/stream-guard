use std::{ffi::c_void, mem::size_of};

use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
            DeleteObject, GetDIBits, HBITMAP,
        },
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        UI::{
            Shell::SHDefExtractIconW,
            WindowsAndMessaging::{
                DestroyIcon, GetIconInfo, GetWindowThreadProcessId, HICON, ICONINFO,
            },
        },
    },
    core::{HRESULT, PCWSTR, PWSTR},
};

use super::{Picture, SIZE};

/// The longest path that Windows has, with the zero at its end.
const LONGEST_PATH: usize = 32768;

/// The first icon in the file of the program that the window belongs to.
pub(super) fn icon(window: u64) -> Option<Picture> {
    let program = program(HWND(window as usize as *mut c_void))?;
    let mut icon = HICON::default();
    // SAFETY: the path ends with a zero, and `icon` outlives the call.
    let result =
        unsafe { SHDefExtractIconW(PCWSTR(program.as_ptr()), 0, 0, Some(&mut icon), None, SIZE) };
    // It also succeeds, with another code, when the file has no icon.
    if result != HRESULT(0) || icon.is_invalid() {
        return None;
    }
    let picture = pixels(icon);
    // SAFETY: the icon is ours, and nothing uses it any more.
    let _ = unsafe { DestroyIcon(icon) };
    picture
}

/// The path of the program, with a zero at its end.
fn program(window: HWND) -> Option<Vec<u16>> {
    let mut process = 0;
    // SAFETY: accepts any handle, and `process` outlives the call.
    unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
    // SAFETY: a plain call. The handle is closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process) }.ok()?;
    let path = path_of(process);
    // SAFETY: the handle is ours, and nothing uses it any more.
    let _ = unsafe { CloseHandle(process) };
    path
}

fn path_of(process: HANDLE) -> Option<Vec<u16>> {
    let mut path = vec![0; LONGEST_PATH];
    let mut length = (path.len() - 1) as u32;
    // SAFETY: there is room for `length` characters, and one more that stays zero.
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )
    }
    .ok()?;
    path.truncate(length as usize + 1);
    Some(path)
}

fn pixels(icon: HICON) -> Option<Picture> {
    let mut info = ICONINFO::default();
    // SAFETY: the icon is valid, and `info` outlives the call.
    unsafe { GetIconInfo(icon, &mut info) }.ok()?;
    let picture = bitmap(info.hbmColor);
    for bitmap in [info.hbmColor, info.hbmMask] {
        // SAFETY: `GetIconInfo` made both for us, and nothing uses them any more.
        let _ = unsafe { DeleteObject(bitmap.into()) };
    }
    picture
}

fn bitmap(bitmap: HBITMAP) -> Option<Picture> {
    // Old icons with only black and white have none.
    if bitmap.is_invalid() {
        return None;
    }
    let mut format = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE as i32,
            // Negative means from the top down.
            biHeight: -(SIZE as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
    // SAFETY: a plain call. The context is deleted below.
    let context = unsafe { CreateCompatibleDC(None) };
    // SAFETY: `pixels` has room for `SIZE` rows in this format, and everything outlives the call.
    let rows = unsafe {
        GetDIBits(
            context,
            bitmap,
            0,
            SIZE,
            Some(pixels.as_mut_ptr().cast()),
            &mut format,
            DIB_RGB_COLORS,
        )
    };
    // SAFETY: the context is ours, and nothing uses it any more.
    let _ = unsafe { DeleteDC(context) };
    if rows != SIZE as i32 {
        return None;
    }
    // From BGRA.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    // Icons without transparency leave it at zero everywhere.
    if pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0) {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
    }
    Some(Picture {
        width: SIZE,
        height: SIZE,
        pixels,
    })
}
