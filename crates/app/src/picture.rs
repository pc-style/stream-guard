//! Makes the small pictures that the window shows out of a protected frame.

use std::sync::Arc;

use eframe::egui::{Color32, ColorImage};
use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use pii_guard_core::{Frame, Rect, SeenWindow};

/// What the window has room for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wanted {
    /// The size to show all of the display at.
    pub whole: [usize; 2],
    /// The view of the chosen app. It may reach past the edges of the display.
    pub part: Option<(Rect, [usize; 2])>,
    /// Drawn where this app's own window is.
    pub own_window: Color32,
}

/// The pictures, and the parts of the desktop they show.
#[derive(Clone, PartialEq)]
pub struct Pictures {
    pub desktop: Rect,
    pub whole: Arc<ColorImage>,
    pub part: Option<Part>,
}

#[derive(Clone, PartialEq)]
pub struct Part {
    /// The view that was asked for.
    pub view: Rect,
    /// What the picture shows of it, which is less when it reaches past the display.
    pub area: Rect,
    /// The size of a pixel of the frame on the desktop.
    pub pixel: f64,
    pub picture: Arc<ColorImage>,
}

#[derive(Default)]
pub struct Shrinker(Resizer);

impl Shrinker {
    /// `None` when the frame is empty or nothing is wanted yet.
    ///
    /// Where the frame shows the window with this id, the pictures show a plain colour. The
    /// window would otherwise contain itself again and again, and each new picture in it would
    /// lead to the next.
    pub fn pictures(
        &mut self,
        frame: &Frame,
        windows: &[SeenWindow],
        own_window: Option<u64>,
        wanted: &Wanted,
    ) -> Option<Pictures> {
        let own = own_parts(windows, own_window);
        let color = wanted.own_window;
        let mut picture = |area: Rect, size: [usize; 2]| {
            let mut pixels = self.shrink(frame, &area, size)?;
            for part in &own {
                fill(&mut pixels, size, &area, part, color);
            }
            Some(Arc::new(ColorImage::new(size, pixels)))
        };
        Some(Pictures {
            desktop: frame.desktop,
            whole: picture(frame.desktop, wanted.whole)?,
            part: wanted.part.and_then(|(view, size)| {
                let area = view.intersection(&frame.desktop)?;
                let pixels =
                    |size: usize, share: f64| ((size as f64 * share).round() as usize).max(1);
                let size = [
                    pixels(size[0], area.w / view.w),
                    pixels(size[1], area.h / view.h),
                ];
                Some(Part {
                    view,
                    area,
                    pixel: frame.desktop.w / f64::from(frame.width),
                    picture: picture(area, size)?,
                })
            }),
        })
    }

    fn shrink(&mut self, frame: &Frame, area: &Rect, size: [usize; 2]) -> Option<Vec<Color32>> {
        let desktop = &frame.desktop;
        let (across, down) = (
            f64::from(frame.width) / desktop.w,
            f64::from(frame.height) / desktop.h,
        );
        let source =
            ImageRef::new(frame.width, frame.height, &frame.pixels, PixelType::U8x4).ok()?;
        let mut target = Image::new(size[0] as u32, size[1] as u32, PixelType::U8x4);
        let (x, y) = ((area.x - desktop.x) * across, (area.y - desktop.y) * down);
        let options = ResizeOptions::new()
            .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
            .use_alpha(false)
            // Rounding must not reach past the last pixel.
            .crop(
                x,
                y,
                (area.w * across).min(f64::from(frame.width) - x),
                (area.h * down).min(f64::from(frame.height) - y),
            );
        self.0.resize(&source, &mut target, &options).ok()?;
        let pixels = target.buffer().as_chunks().0.iter();
        Some(
            pixels
                .map(|&[b, g, r, _]| Color32::from_rgb(r, g, b))
                .collect(),
        )
    }
}

/// The parts of this app's window that no other window hides.
fn own_parts(windows: &[SeenWindow], own: Option<u64>) -> Vec<Rect> {
    let Some(at) = windows.iter().position(|w| Some(w.id) == own) else {
        return Vec::new();
    };
    windows[..at]
        .iter()
        .fold(vec![windows[at].frame], |parts, front| {
            parts
                .iter()
                .flat_map(|part| part.minus(&front.frame))
                .collect()
        })
}

/// Paints over `part` in a picture of `area`.
fn fill(
    pixels: &mut [Color32],
    [width, height]: [usize; 2],
    area: &Rect,
    part: &Rect,
    color: Color32,
) {
    // Outwards, because the pixels at the edge are mixed with what is inside.
    let span = |start: f64, length: f64, origin: f64, size: f64, count: usize| {
        let scale = count as f64 / size;
        let from = ((start - origin) * scale).floor() - 1.0;
        let to = ((start + length - origin) * scale).ceil() + 1.0;
        from.clamp(0.0, count as f64) as usize..to.clamp(0.0, count as f64) as usize
    };
    let columns = span(part.x, part.w, area.x, area.w, width);
    for row in span(part.y, part.h, area.y, area.h, height) {
        pixels[row * width + columns.start..row * width + columns.end].fill(color);
    }
}
