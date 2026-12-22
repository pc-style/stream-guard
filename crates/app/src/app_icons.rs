//! The icons of other apps, as the system has them.

use std::{
    collections::HashMap,
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use fast_image_resize::{
    PixelType, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};

#[cfg(target_os = "linux")]
#[path = "app_icons/linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "app_icons/macos.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "app_icons/windows.rs"]
mod platform;

/// The size of an icon in pixels, which is enough for the largest one on a sharp screen.
const SIZE: u32 = 64;

/// An icon from the system: its size, and its pixels as RGBA, not premultiplied.
struct Picture {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

pub struct AppIcons {
    questions: Sender<(String, u64)>,
    answers: Receiver<(String, Option<ColorImage>)>,
    /// `None` while the system is being asked, and when it has none.
    known: HashMap<String, Option<TextureHandle>>,
}

impl AppIcons {
    pub fn new(ctx: egui::Context) -> Self {
        let (questions, waiting) = mpsc::channel::<(String, u64)>();
        let (found, answers) = mpsc::channel();
        // Asking can wait for another app. Without the thread, all apps get a letter.
        let _ = thread::Builder::new().name("icons".into()).spawn(move || {
            for (app, window) in waiting {
                let icon = platform::icon(window).and_then(|picture| shrink(&picture));
                if found.send((app, icon)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        Self {
            questions,
            answers,
            known: HashMap::new(),
        }
    }

    /// The icon of the app that this window belongs to. The first call for an app only asks.
    pub fn get(&mut self, ctx: &egui::Context, app: &str, window: u64) -> Option<TextureHandle> {
        for (app, icon) in self.answers.try_iter() {
            let icon = icon.map(|icon| ctx.load_texture("app icon", icon, TextureOptions::LINEAR));
            self.known.insert(app, icon);
        }
        if let Some(icon) = self.known.get(app) {
            return icon.clone();
        }
        self.known.insert(app.to_owned(), None);
        let _ = self.questions.send((app.to_owned(), window));
        None
    }
}

fn shrink(icon: &Picture) -> Option<ColorImage> {
    let source = ImageRef::new(icon.width, icon.height, &icon.pixels, PixelType::U8x4).ok()?;
    let mut target = Image::new(SIZE, SIZE, PixelType::U8x4);
    // Keeps the shape of the few icons that aren't square.
    let options = ResizeOptions::new().fit_into_destination(None);
    Resizer::new().resize(&source, &mut target, &options).ok()?;
    let size = [SIZE as usize; 2];
    let is_empty = target
        .buffer()
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| pixel[3] == 0);
    (!is_empty).then(|| ColorImage::from_rgba_unmultiplied(size, target.buffer()))
}
