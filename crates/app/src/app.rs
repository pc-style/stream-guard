//! The window: what is shown where, and what it remembers between frames.

use std::{ffi::OsStr, sync::Arc};

use eframe::{
    CreationContext,
    egui::{
        self, Context, Event, Key, RawInput, TextureHandle, TextureOptions, Ui, UiBuilder, Vec2,
        epaint::ColorImage,
    },
};
use pii_guard_core::{Kind, Rect, SeenWindow};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::{
    app_icons::AppIcons,
    apps_page,
    around::{Around, Lookout},
    guard::{Guard, View},
    hide_page::{self, Editing},
    permissions_page,
    picture::{Pictures, Wanted},
    rows::{self, Names},
    settings::Settings,
    sidebar,
    theme::palette,
    widgets,
};

/// How long the picture takes to move from one app to another.
const MOVE: f64 = 0.28;

/// How much of the desktop to show around an app, as a share of its width.
const MARGIN: f64 = 14.0 / 1280.0;

#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    Apps,
    Hide,
}

pub struct App {
    pub guard: Arc<Guard>,
    pub settings: Settings,
    lookout: Lookout,
    pub icons: AppIcons,
    own_window: Option<u64>,

    pub page: Page,
    /// The display that the user chose. The main one before that.
    pub display: Option<String>,
    /// The latest list of windows, front to back.
    pub windows: Vec<SeenWindow>,
    /// The app to look at, by the name it gives itself.
    pub chosen: Option<String>,
    /// The kind of secret under the pointer.
    pub hot: Option<Kind>,
    pub editing: Editing,
    /// Whether the mouse button that covered everything is still down.
    pub holds_cover: bool,
    /// Checks app names, and the phrases it was made for.
    names: Option<(Vec<String>, Names)>,

    pub camera: Option<Camera>,
    /// The pictures on the graphics card, and the ones they were made from.
    pub whole: Option<TextureHandle>,
    pub part: Option<TextureHandle>,
    uploaded: [Option<Arc<ColorImage>>; 2],
}

/// Where the picture of one app looks, and how it got there.
pub struct Camera {
    app: String,
    from: Rect,
    to: Rect,
    since: f64,
    size: Vec2,
}

impl Camera {
    fn view(&self, now: f64) -> Rect {
        let done = ((now - self.since) / MOVE).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - done).powi(3);
        let mix = |from: f64, to: f64| from + (to - from) * eased;
        Rect::new(
            mix(self.from.x, self.to.x),
            mix(self.from.y, self.to.y),
            mix(self.from.w, self.to.w),
            mix(self.from.h, self.to.h),
        )
    }
}

impl App {
    pub fn new(cc: &CreationContext<'_>, guard: Arc<Guard>) -> Self {
        let ctx = cc.egui_ctx.clone();
        let own_window = cc
            .window_handle()
            .ok()
            .and_then(|handle| match handle.as_raw() {
                #[cfg(target_os = "linux")]
                RawWindowHandle::Xlib(window) => Some(window.window),
                RawWindowHandle::Xcb(window) => Some(window.window.get().into()),
                RawWindowHandle::Win32(window) => Some(window.hwnd.get() as u64),
                // Capture leaves it out on macOS.
                _ => None,
            });
        Self {
            settings: Settings::open(ctx.clone(), guard.settings_sink()),
            guard,
            lookout: Lookout::new(ctx.clone()),
            icons: AppIcons::new(ctx),
            own_window,
            page: Page::Apps,
            display: None,
            windows: Vec::new(),
            chosen: None,
            hot: None,
            editing: Editing::default(),
            holds_cover: false,
            names: None,
            camera: None,
            whole: None,
            part: None,
            uploaded: [None, None],
        }
    }

    /// The display that is protected, or will be: the chosen one while it is connected, or else
    /// the main one.
    pub fn display_id(&self, around: &Around) -> Option<String> {
        // Some desktops ask the user themselves, who may choose another one there.
        if let Some(display) = self.guard.display() {
            return Some(display.id);
        }
        let displays = &around.displays;
        let chosen = displays
            .iter()
            .find(|display| Some(&display.id) == self.display.as_ref());
        // Its corner is where the desktop's coordinates start.
        let main = displays
            .iter()
            .find(|display| (display.desktop.x, display.desktop.y) == (0.0, 0.0));
        let display = chosen.or(main).or(displays.first())?;
        Some(display.id.clone())
    }

    /// Whether this is the window of this app.
    pub fn is_own(&self, window: u64) -> bool {
        Some(window) == self.own_window
    }

    pub fn is_chosen(&self, window: &SeenWindow) -> bool {
        Some(&window.app) == self.chosen.as_ref()
    }

    pub fn go_to(&mut self, page: Page) {
        self.page = page;
        self.editing.close();
    }

    /// Opens a page or a folder in the program that the system has for it.
    pub fn open(&self, what: impl AsRef<OsStr>) {
        // There is nothing better to offer when the system has no such program.
        let _ = open::that_detached(what);
    }

    /// Moves the picture to an app, `size` being the room for it.
    pub fn look_at(&mut self, ctx: &Context, app: &rows::App, size: Vec2) {
        let Some(display) = self.guard.display().map(|display| display.desktop) else {
            return;
        };
        let to = frame_around(&app.frames, &display, f64::from(size.x / size.y));
        let now = ctx.input(|input| input.time);
        let camera = match self.camera.take() {
            Some(camera) if camera.app == app.key => Camera { to, size, ..camera },
            Some(camera) => Camera {
                app: app.key.clone(),
                from: camera.view(now),
                to,
                since: now,
                size,
            },
            None => Camera {
                app: app.key.clone(),
                from: to,
                to,
                since: now - MOVE,
                size,
            },
        };
        if now - camera.since < MOVE {
            ctx.request_repaint();
        }
        self.camera = Some(camera);
    }

    /// Tells the engine thread which pictures to make for the next frame of the window.
    fn ask_for_pictures(&self, ui: &Ui, view: &View) {
        let scale = ui.ctx().pixels_per_point();
        let pixels =
            |size: Vec2| [size.x, size.y].map(|side| (side * scale).round().max(1.0) as usize);
        let whole = egui::Rect::from_min_size(egui::Pos2::ZERO, sidebar::PICTURE);
        let whole = match &view.pictures {
            Some(Pictures { desktop, .. }) => {
                sidebar::fit(egui::vec2(desktop.w as f32, desktop.h as f32), whole)
            }
            None => whole,
        };
        let now = ui.input(|input| input.time);
        self.guard.want(
            Wanted {
                whole: pixels(whole.size()),
                part: self
                    .camera
                    .as_ref()
                    .filter(|_| self.page == Page::Apps)
                    .map(|camera| (camera.view(now), pixels(camera.size))),
                own_window: palette(ui).hover,
            },
            self.own_window,
        );
    }

    fn upload(&mut self, ctx: &Context, view: &View) {
        let pictures = view.pictures.as_ref();
        let new = [
            pictures.map(|pictures| &pictures.whole),
            pictures.and_then(|pictures| Some(&pictures.part.as_ref()?.picture)),
        ];
        let textures = [&mut self.whole, &mut self.part];
        for ((new, old), texture) in new.into_iter().zip(&mut self.uploaded).zip(textures) {
            let is_same = match (new, &*old) {
                (Some(new), Some(old)) => Arc::ptr_eq(new, old),
                (None, None) => true,
                _ => false,
            };
            if is_same {
                continue;
            }
            *old = new.cloned();
            match (new, &mut *texture) {
                (Some(new), Some(texture)) => texture.set(new.clone(), TextureOptions::LINEAR),
                (Some(new), None) => {
                    *texture =
                        Some(ctx.load_texture("picture", new.clone(), TextureOptions::LINEAR));
                }
                (None, _) => *texture = None,
            }
        }
    }
}

/// The part of the desktop to show for windows at these places, with a shape of `ratio`.
fn frame_around(windows: &[Rect], display: &Rect, ratio: f64) -> Rect {
    let margin = display.w * MARGIN;
    let all = windows
        .iter()
        .filter_map(|window| window.intersection(display))
        .reduce(|all, window| all.hull(&window))
        .and_then(|all| all.inflated(margin).intersection(display))
        .unwrap_or(*display);
    let w = all.w.max(all.h * ratio);
    let h = w / ratio;
    // Stays on the display where it fits.
    let place = |middle: f64, length: f64, start: f64, size: f64| {
        if length >= size {
            start + (size - length) / 2.0
        } else {
            (middle - length / 2.0).clamp(start, start + size - length)
        }
    };
    Rect::new(
        place(all.x + all.w / 2.0, w, display.x, display.w),
        place(all.y + all.h / 2.0, h, display.y, display.h),
        w,
        h,
    )
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &Context, input: &mut RawInput) {
        // Holding one of these down would click a button again and again, which covers and shows
        // the picture in turns.
        let held = ctx.input(|input| input.keys_down.clone());
        input.events.retain(|event| {
            !matches!(event, Event::Key { key: key @ (Key::Enter | Key::Space), pressed: true, .. }
                if held.contains(key))
        });
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        widgets::watch_keyboard(ui.ctx());
        let view = self.guard.view();
        let around = self.lookout.around();
        let saved = self.settings.saved();
        let is_running = view.status.is_running();
        self.upload(ui.ctx(), &view);

        if is_running {
            if !view.windows.is_empty()
                || matches!(view.status, crate::guard::Status::Protected { .. })
            {
                self.windows.clone_from(&view.windows);
            }
        } else if let Some(windows) = &around.windows {
            self.windows.clone_from(windows);
        }
        let is_hidden = ui.input(|input| input.viewport().minimized == Some(true));
        let id = self.display_id(&around);
        let display = around
            .displays
            .iter()
            .find(|display| Some(&display.id) == id.as_ref());
        self.lookout.list_windows(
            display
                .filter(|_| !is_running && !is_hidden && self.page == Page::Apps)
                .map(|display| display.desktop),
        );

        let phrases = saved.config.as_ref().map(|config| config.phrases.clone());
        if self.names.is_none()
            || phrases
                .as_ref()
                .is_ok_and(|p| self.names.as_ref().is_some_and(|(old, _)| old != p))
        {
            let config = saved.config.clone().unwrap_or_default();
            self.names = Some((config.phrases.clone(), Names::new(&config)));
        }

        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0, palette(ui).background);
        let (side, main) = full.split_left_right_at_x(full.left() + sidebar::WIDTH);
        ui.scope_builder(UiBuilder::new().id_salt("side").max_rect(side), |ui| {
            sidebar::show(self, ui, &view, &around, &saved);
        });
        ui.scope_builder(UiBuilder::new().id_salt("main").max_rect(main), |ui| {
            ui.set_clip_rect(main);
            match self.page {
                Page::Hide => hide_page::show(self, ui, &view, &saved),
                Page::Apps if !is_running && !(around.can_read && around.can_capture) => {
                    permissions_page::show(ui, &around);
                }
                Page::Apps => {
                    if let Some((phrases, names)) = self.names.take() {
                        apps_page::show(self, ui, &view, &around, &names);
                        self.names = Some((phrases, names));
                    }
                }
            }
        });
        self.ask_for_pictures(ui, &view);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.guard.close();
    }
}
