use objc2::{AnyThread, rc::autoreleasepool};
use objc2_app_kit::{
    NSBitmapFormat, NSBitmapImageRep, NSCompositingOperation, NSDeviceRGBColorSpace,
    NSGraphicsContext, NSImage, NSRunningApplication,
};
use objc2_core_foundation::{CFDictionary, CFNumber, CFString, CFType};
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowOwnerPID};
use objc2_foundation::{NSPoint, NSRect, NSSize};

use super::{Picture, SIZE};

/// The icon of the app that the window belongs to, as the Dock shows it.
pub(super) fn icon(window: u64) -> Option<Picture> {
    let process = owner(u32::try_from(window).ok()?)?;
    autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(process)?;
        pixels(&*app.icon()?)
    })
}

fn owner(window: u32) -> Option<i32> {
    let windows = CGWindowListCopyWindowInfo(CGWindowListOption::OptionIncludingWindow, window)?;
    // SAFETY: the list holds a dictionary for each window, with strings as keys and objects as values.
    let windows = unsafe { windows.cast_unchecked::<CFDictionary<CFString, CFType>>() };
    let info = windows.get(0)?;
    // SAFETY: a constant of the system.
    let process = info.get(unsafe { kCGWindowOwnerPID })?;
    process.downcast_ref::<CFNumber>()?.as_i32()
}

/// Draws the image into memory.
fn pixels(image: &NSImage) -> Option<Picture> {
    let side = SIZE as isize;
    // SAFETY: with no planes given, it makes its own memory for this format.
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            side,
            side,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            NSBitmapFormat::empty(),
            side * 4,
            32,
        )
    }?;
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)?;
    // Belongs to this thread, so drawing here doesn't disturb the window.
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    let size = NSSize::new(SIZE.into(), SIZE.into());
    image.drawInRect_fromRect_operation_fraction(
        NSRect::new(NSPoint::ZERO, size),
        NSRect::ZERO,
        NSCompositingOperation::Copy,
        1.0,
    );
    NSGraphicsContext::restoreGraphicsState_class();

    let data = bitmap.bitmapData();
    if data.is_null() {
        return None;
    }
    // SAFETY: the bitmap was made with this many bytes, and it outlives the copy.
    let mut pixels =
        unsafe { std::slice::from_raw_parts(data, (SIZE * SIZE * 4) as usize) }.to_vec();
    // The system multiplies the colours with the transparency.
    for [r, g, b, a] in pixels.as_chunks_mut::<4>().0 {
        for color in [r, g, b] {
            let whole = u32::from(*color) * 255 + u32::from(*a) / 2;
            *color = whole.checked_div((*a).into()).unwrap_or(0).min(255) as u8;
        }
    }
    Some(Picture {
        width: SIZE,
        height: SIZE,
        pixels,
    })
}
