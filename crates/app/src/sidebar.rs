//! What is shared, and the controls for it.

use std::time::Duration;

use eframe::egui::{
    Align2, Color32, Id, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, epaint::RectShape, pos2,
    vec2,
};
use pii_guard_core::ReadError;
use pii_guard_engine::{Display, Why};

use crate::{
    app::{App, Page},
    around::Around,
    guard::{Curtain, Notice, Status, View},
    lucide, recording,
    settings::Saved,
    theme::{BODY, BODY_MEDIUM, COVER, OUTLINE, ROW, SMALL, STATE, palette},
    widgets::{Button, Mark, icon_button, paragraph, row, select, text, value},
};

pub const WIDTH: f32 = 272.0;

/// The largest size of the whole picture.
pub const PICTURE: Vec2 = vec2(240.0, 135.0);

const EDGE: f32 = 16.0;
const CONTENT: f32 = WIDTH - 2.0 * EDGE - 1.0;

const DELAYS: [u32; 5] = [1000, 2000, 3000, 5000, 10_000];

const SETUP_PAGE: &str = "https://stream-guard.pcstyle.dev/docs/obs/";

pub fn show(app: &mut App, ui: &mut Ui, view: &View, around: &Around, saved: &Saved) {
    let p = palette(ui);
    let area = ui.max_rect();
    let left = area.left() + EDGE;
    ui.painter().rect_filled(area, 0, p.side);
    ui.painter()
        .rect_filled(area.with_min_x(area.right() - 1.0), 0, p.line);

    let top = area.top() + EDGE;
    picture(app, ui, Rect::from_min_size(pos2(left, top), PICTURE), view);
    state(ui, pos2(left, top + 148.0), view, around, saved);
    controls(app, ui, pos2(left, top + 205.0), view, around, saved);
    pages(app, ui, pos2(left - 6.0, top + 299.0));
    let bottom = area.bottom() - 29.5;
    setup(app, ui, pos2(left, bottom - 92.0), around, saved);
    let pages_end = top + 299.0 + 66.0;
    notice(app, ui, pos2(left, bottom - 112.0), pages_end, saved);
}

/// The whole picture as it leaves this app. Clicking on a window in it chooses the app.
fn picture(app: &mut App, ui: &mut Ui, frame: Rect, view: &View) {
    let p = palette(ui);
    ui.painter().rect_filled(frame, 7, p.hover);
    if let (Some(pictures), Some(texture)) = (&view.pictures, &app.whole) {
        let desktop = pictures.desktop;
        let place = fit(vec2(desktop.w as f32, desktop.h as f32), frame);
        let radius = if place == frame { 7 } else { 0 };
        let shape = RectShape::filled(place, radius, Color32::WHITE).with_texture(
            texture.id(),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        );
        ui.painter().add(shape);

        if is_see_through(view) {
            let scale = place.width() / desktop.w as f32;
            let on_screen = |r: &pii_guard_core::Rect| {
                Rect::from_min_size(
                    place.min + vec2((r.x - desktop.x) as f32, (r.y - desktop.y) as f32) * scale,
                    vec2(r.w as f32, r.h as f32) * scale,
                )
            };
            // The list does the same for the keyboard.
            let response = ui.interact(place, ui.scope_id().with("picture"), Sense::CLICK);
            let under_pointer = response.hover_pos().and_then(|at| {
                let mut windows = app.windows.iter();
                windows.find(|window| on_screen(&window.frame).contains(at))
            });
            let hot = under_pointer
                .filter(|window| !app.is_own(window.id))
                .map(|window| window.app.clone());
            let painter = ui.painter_at(place);
            for window in app.windows.iter().filter(|w| w.frame.is_usable()) {
                let color = if app.page == Page::Apps && app.is_chosen(window) {
                    OUTLINE
                } else if hot.as_ref() == Some(&window.app) {
                    OUTLINE.gamma_multiply(0.5)
                } else {
                    continue;
                };
                let stroke = Stroke::new(1.9, color);
                painter.rect_stroke(on_screen(&window.frame), 2, stroke, StrokeKind::Middle);
            }
            if response.clicked() && hot.is_some() {
                app.chosen = hot;
                app.go_to(Page::Apps);
            }
        }
    }
    let reason = match &view.status {
        Status::Stopped(Some(reason)) => Some(reason.as_str()),
        _ => None,
    };
    if let Some(reason) = reason {
        let center = frame.center();
        paragraph(
            ui,
            center,
            Align2::CENTER_CENTER,
            SMALL,
            p.text,
            reason,
            208.0,
            6,
        );
    }
    ui.painter()
        .rect_stroke(frame, 7, Stroke::new(1.0, p.edge), StrokeKind::Inside);
}

/// The largest place in `frame` with the shape of `size`.
pub fn fit(size: Vec2, frame: Rect) -> Rect {
    let scale = (frame.width() / size.x).min(frame.height() / size.y);
    let place = Rect::from_center_size(frame.center(), size * scale);
    // Rounding must not leave a line of background along the edge.
    if (place.size() - frame.size()).abs().max_elem() < 1.0 {
        frame
    } else {
        place
    }
}

/// Whether the picture shows more than covers.
pub fn is_see_through(view: &View) -> bool {
    matches!(view.status, Status::Protected { .. }) && view.curtain == Curtain::Open
}

enum Light {
    On,
    Covered,
    Off,
}

fn state(ui: &mut Ui, at: Pos2, view: &View, around: &Around, saved: &Saved) {
    let p = palette(ui);
    let (title, detail, light) = describe(view, around, saved);
    let dot = pos2(at.x + 4.5, at.y + 11.0);
    match light {
        Light::On => {
            ui.painter().circle_filled(dot, 4.5, p.accent);
        }
        Light::Covered => {
            let square = Rect::from_center_size(dot, vec2(9.0, 9.0));
            ui.painter().rect_filled(square, 2.5, *COVER);
        }
        Light::Off => {
            ui.painter()
                .circle_stroke(dot, 3.5, Stroke::new(1.5, p.faint));
        }
    }
    let title_at = pos2(at.x + 17.0, dot.y);
    text(
        ui,
        title_at,
        Align2::LEFT_CENTER,
        STATE,
        p.text,
        title,
        CONTENT - 17.0,
    );
    let detail_at = pos2(at.x, at.y + 33.0);
    text(
        ui,
        detail_at,
        Align2::LEFT_CENTER,
        SMALL,
        p.muted,
        &detail,
        CONTENT,
    );
}

fn describe(view: &View, around: &Around, saved: &Saved) -> (&'static str, String, Light) {
    const COVERED: &str = "Everything covered";
    let covered = |detail: &str| (COVERED, detail.to_owned(), Light::Covered);
    match (&view.status, view.curtain) {
        (Status::Stopped(_), _) => {
            let missing = !around.can_read || !around.can_capture;
            let detail = if missing {
                "It needs your permission first"
            } else {
                "Nothing is captured"
            };
            ("Stopped", detail.into(), Light::Off)
        }
        (Status::Preparing, _) => ("Starting", "Connecting to your apps".into(), Light::Covered),
        (_, Curtain::Closed) => covered("Until you show it again"),
        (Status::Starting { seconds }, _) => (
            "Starting",
            format!("The picture appears in {}", seconds_text(*seconds as f64)),
            Light::Covered,
        ),
        (Status::Covered(Why::Unchecked), _) => covered("The screen wasn’t read in time"),
        (Status::Covered(Why::CannotRead(ReadError::PermissionNeeded)), _) => {
            covered("Accessibility is switched off")
        }
        (Status::Covered(Why::CannotRead(_)), _) => covered("Your apps’ text can’t be read"),
        (Status::Covered(Why::WaitingForUser { clear: false }), _) => {
            covered("Close or hide the private text first")
        }
        (Status::Covered(Why::WaitingForUser { clear: true }), _) => {
            covered("The private text is gone")
        }
        (Status::Protected { .. }, Curtain::Opening { seconds }) => covered(&format!(
            "The picture is back in {}",
            seconds_text(seconds as f64)
        )),
        (Status::Protected { .. }, Curtain::Open) => {
            let delay = saved.config.as_ref().map(|config| config.delay_ms);
            let detail = delay.map_or(String::new(), |delay| {
                format!("{} behind your screen", delay_text(delay))
            });
            ("Protected", detail, Light::On)
        }
    }
}

fn seconds_text(seconds: f64) -> String {
    format!("{seconds} second{}", if seconds == 1.0 { "" } else { "s" })
}

fn delay_text(ms: u32) -> String {
    seconds_text(f64::from(ms) / 1000.0)
}

fn controls(app: &mut App, ui: &mut Ui, at: Pos2, view: &View, around: &Around, saved: &Saved) {
    let is_running = view.status.is_running();
    let half = (CONTENT - 8.0) / 2.0;
    let place =
        |x: f32, y: f32, width: f32| Rect::from_min_size(at + vec2(x, y), vec2(width, 32.0));

    // Only the user can say that the screen is safe again.
    let waiting = match view.status {
        Status::Covered(Why::WaitingForUser { clear }) => Some(clear),
        _ => None,
    };
    let is_closed = view.curtain == Curtain::Closed;
    let shows_again = is_running && (is_closed || waiting.is_some());
    let button = Button {
        label: if shows_again {
            "Show again"
        } else {
            "Cover everything"
        },
        is_primary: shows_again,
        is_disabled: !is_running || (!is_closed && waiting == Some(false)),
        ..Default::default()
    };
    let response = button.show(ui, "cover", place(0.0, 0.0, CONTENT));
    // Someone who clicks several times to cover must not show everything with one of the clicks.
    let in_a_hurry = response.double_clicked() || response.triple_clicked();
    if response.is_pointer_button_down_on() && !shows_again {
        // Covering doesn't wait for the end of the click, which must not show everything again.
        app.guard.cover();
        app.holds_cover = true;
        ui.ctx().request_repaint();
    } else if response.clicked() && !app.holds_cover && !in_a_hurry {
        if is_closed {
            app.guard.uncover();
        } else if waiting.is_some() {
            app.guard.confirm_safe();
        } else {
            app.guard.cover();
        }
        ui.ctx().request_repaint();
    }
    app.holds_cover &= ui.input(|input| input.pointer.any_down());

    let button = Button {
        label: if is_running { "Stop" } else { "Start" },
        is_primary: !is_running,
        is_disabled: !is_running && !(around.can_read && around.can_capture),
        ..Default::default()
    };
    if button.show(ui, "run", place(0.0, 40.0, half)).clicked() {
        if is_running {
            app.guard.stop();
        } else {
            app.guard.start(app.display_id(around));
            if saved.config.is_err() {
                app.go_to(Page::Hide);
            }
        }
        ui.ctx().request_repaint();
    }

    let recorded = app.guard.recorded();
    let label = recorded.map(clock);
    let button = Button {
        label: label.as_deref().unwrap_or("Record"),
        name: recorded.is_some().then_some("Stop recording"),
        is_disabled: !is_running,
        mark: Some(if recorded.is_some() {
            Mark::Square
        } else {
            Mark::Dot
        }),
        ..Default::default()
    };
    if button
        .show(ui, "record", place(half + 8.0, 40.0, half))
        .clicked()
    {
        if recorded.is_some() {
            app.guard.finish_recording();
        } else {
            // The file may have become unreadable while the engine runs.
            let config = saved.config.clone().unwrap_or_default();
            app.guard.record(config.fps);
        }
        ui.ctx().request_repaint();
    }
    if let Some(length) = recorded {
        // When the next second begins.
        let rest = 1_000_000_000 - length.subsec_nanos();
        ui.ctx()
            .request_repaint_after(Duration::from_nanos(rest.into()));
    }
}

fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn pages(app: &mut App, ui: &mut Ui, at: Pos2) {
    let p = palette(ui);
    let entries = [
        (Page::Apps, "Open apps", &lucide::APP_WINDOW),
        (Page::Hide, "What to hide", &lucide::EYE_OFF),
    ];
    for (i, (page, name, icon)) in entries.into_iter().enumerate() {
        let rect = Rect::from_min_size(at + vec2(0.0, i as f32 * 34.0), vec2(CONTENT + 12.0, 32.0));
        let is_shown = app.page == page;
        if row(ui, name, rect, 7, is_shown, p.side_hover, name).clicked() {
            app.go_to(page);
        }
        let (style, color) = if is_shown {
            (BODY_MEDIUM, p.text)
        } else {
            (BODY, p.muted)
        };
        icon.paint(
            ui.painter(),
            pos2(rect.left() + 18.0, rect.center().y),
            16.0,
            color,
        );
        let galley = style.layout(ui.painter(), name, color, 180.0, 1);
        let top = rect.center().y - galley.size().y / 2.0;
        ui.painter()
            .galley(pos2(rect.left() + 36.0, top), galley, color);
    }
}

fn setup(app: &mut App, ui: &mut Ui, at: Pos2, around: &Around, saved: &Saved) {
    let p = palette(ui);
    let column = 72.0;
    let width = CONTENT - column;
    let line = |i: f32| at.y + 14.0 + i * 32.0;
    for (i, name) in ["Display", "Delay", "OBS"].into_iter().enumerate() {
        let at = pos2(at.x, line(i as f32));
        text(ui, at, Align2::LEFT_CENTER, BODY, p.muted, name, column);
    }
    let left = |i: f32| pos2(at.x + column, line(i));

    let chosen = app.display_id(around);
    let position = around
        .displays
        .iter()
        .position(|display| Some(&display.id) == chosen.as_ref());
    let names: Vec<String> = around.displays.iter().map(display_name).collect();
    match (position, names.as_slice()) {
        (Some(at), [_, _, ..]) => {
            if let Some(new) = select(
                ui,
                left(0.0),
                width,
                "Display",
                &names[at],
                &names,
                position,
            ) {
                app.display = Some(around.displays[new].id.clone());
                if app.guard.view().status.is_running() {
                    app.guard.switch(app.display.clone());
                }
            }
        }
        // Nothing to choose from.
        (Some(at), _) => {
            text(
                ui,
                left(0.0),
                Align2::LEFT_CENTER,
                BODY,
                p.text,
                &names[at],
                width,
            );
        }
        (None, _) => {
            text(
                ui,
                left(0.0),
                Align2::LEFT_CENTER,
                BODY,
                p.text,
                "None found",
                width,
            );
        }
    }

    if let Ok(config) = &saved.config {
        let mut delays = DELAYS.to_vec();
        if !delays.contains(&config.delay_ms) {
            delays.push(config.delay_ms);
            delays.sort_unstable();
        }
        let names: Vec<String> = delays.iter().map(|&delay| delay_text(delay)).collect();
        let now = delay_text(config.delay_ms);
        let position = delays.iter().position(|&delay| delay == config.delay_ms);
        if let Some(new) = select(ui, left(1.0), width, "Delay", &now, &names, position) {
            let delay = delays[new];
            app.settings.change(move |config| config.delay_ms = delay);
        }
    } else {
        text(
            ui,
            left(1.0),
            Align2::LEFT_CENTER,
            BODY,
            p.text,
            "Unknown",
            width,
        );
    }

    let plugin = if around.has_obs_plugin {
        "Plugin installed"
    } else {
        "Get the plugin"
    };
    let id = Id::unique("obs");
    if value(
        ui,
        id,
        left(2.0),
        width,
        "OBS",
        plugin,
        &lucide::ARROW_UP_RIGHT,
    )
    .clicked()
    {
        app.open(SETUP_PAGE);
    }
}

fn display_name(display: &Display) -> String {
    let Display { name, desktop, .. } = display;
    // Some systems only have a lower case word for it.
    let mut letters = name.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    let name: String = first.chain(letters).collect();
    format!("{name}, {} × {}", desktop.w, desktop.h)
}

/// News that needs no answer, right above the settings. `at` is its bottom left corner, and `top`
/// is where the room for it begins.
fn notice(app: &mut App, ui: &mut Ui, at: Pos2, top: f32, saved: &Saved) {
    let p = palette(ui);
    let problem = match (app.guard.notice(), &saved.problem) {
        (Some(Notice::Problem(problem)), _) => Some(problem),
        (_, Some(problem)) => Some(problem.clone()),
        (Some(Notice::Saved), None) => {
            let y = at.y - 14.0;
            text(
                ui,
                pos2(at.x, y),
                Align2::LEFT_CENTER,
                SMALL,
                p.text,
                "Video saved",
                90.0,
            );
            let button = Button {
                label: "Open folder",
                is_small: true,
                ..Default::default()
            };
            let wide = button.width(ui);
            let right = at.x + CONTENT - 26.0;
            let rect = Rect::from_min_size(pos2(right - wide, y - 14.0), vec2(wide, 28.0));
            if button.show(ui, "folder", rect).clicked()
                && let Ok(folder) = recording::folder()
            {
                app.open(folder);
            }
            let rect = Rect::from_center_size(pos2(at.x + CONTENT - 8.0, y), vec2(28.0, 28.0));
            if icon_button(ui, "close", rect, &lucide::X, "Close").clicked() {
                app.guard.forget_notice();
            }
            None
        }
        (None, None) => None,
    };
    if let Some(problem) = problem {
        let align = Align2::LEFT_BOTTOM;
        let rows = ((at.y - top) / ROW).clamp(1.0, 6.0) as usize;
        paragraph(ui, at, align, SMALL, p.text, &problem, CONTENT, rows);
    }
}
