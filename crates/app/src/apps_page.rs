//! The list of open apps, and what viewers see of the chosen one.

use eframe::egui::{
    Align2, Color32, Rect, ScrollArea, Sense, Stroke, StrokeKind, TextureHandle, Ui, UiBuilder,
    Vec2, epaint::RectShape, lerp, pos2, vec2,
};
use pii_guard_core::{Cover, CoverReason, Kind, ReadError, Unreadable};
use pii_guard_engine::Why;

use crate::{
    app::App,
    around::Around,
    guard::{Status, View},
    lucide,
    picture::Part,
    rows::{self, Names, kind_name, summary},
    sidebar::is_see_through,
    theme::{BODY, BODY_BOLD, SMALL, TITLE, Weight, palette},
    widgets::{paragraph, row, rule, text, width},
};

pub const LIST: f32 = 352.0;

/// The size of the picture of one app in the smallest window that has room for it.
const PICTURE: Vec2 = vec2(416.0, 274.0);
const LARGEST: f32 = 680.0;
const PADDING: f32 = 20.0;

/// The height of an app in the list. The same for all, so that none moves when another changes.
const ROW: f32 = 58.0;

pub fn show(app: &mut App, ui: &mut Ui, view: &View, around: &Around, names: &Names) {
    let area = ui.max_rect();
    let (list, one) = area.split_left_right_at_x(area.left() + LIST);
    ui.painter()
        .rect_filled(list.with_min_x(list.right() - 1.0), 0, palette(ui).line);

    let covers: &[Cover] = match &view.status {
        Status::Protected { covers } => covers,
        _ => &[],
    };
    let windows: Vec<_> = app
        .windows
        .iter()
        .filter(|w| !app.is_own(w.id))
        .cloned()
        .collect();
    let apps = rows::apps(&windows, covers);
    // The choice is kept while its app has no window, so that it comes back with the app.
    let chosen = apps
        .iter()
        .find(|row| Some(&row.key) == app.chosen.as_ref())
        .or(apps.first())
        .cloned();
    if app.chosen.is_none() {
        app.chosen = chosen.as_ref().map(|row| row.key.clone());
    }

    let builder = UiBuilder::new()
        .id_salt("list")
        .max_rect(list.with_max_x(list.right() - 1.0));
    ui.scope_builder(builder, |ui| {
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let left = ui.max_rect().left();
            let at = pos2(left + 22.0, ui.max_rect().top() + 30.0);
            text(
                ui,
                at,
                Align2::LEFT_CENTER,
                TITLE,
                palette(ui).text,
                "Open apps",
                300.0,
            );
            let mut top = at.y + 24.0;
            for entry in &apps {
                let is_chosen = chosen.as_ref().is_some_and(|c| c.key == entry.key);
                let at = pos2(left + 10.0, top);
                entry_row(app, ui, at, entry, is_chosen, view, names);
                top += ROW + 2.0;
            }
            if apps.is_empty()
                && let Some(why) = why_empty(view, around)
            {
                let at = pos2(left + 22.0, top + 6.0);
                paragraph(
                    ui,
                    at,
                    Align2::LEFT_TOP,
                    BODY,
                    palette(ui).muted,
                    &why,
                    306.0,
                    8,
                );
            }
            ui.add_space(10.0);
        });
    });

    if let Some(chosen) = chosen {
        let builder = UiBuilder::new().id_salt("one").max_rect(one);
        ui.scope_builder(builder, |ui| {
            ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| detail(app, ui, &chosen, view, covers, names));
        });
    } else {
        app.camera = None;
    }
}

fn why_empty(view: &View, around: &Around) -> Option<String> {
    match &view.status {
        Status::Stopped(_) => around.problem.clone(),
        Status::Protected { .. } => Some("No apps are open on this display".into()),
        Status::Covered(Why::CannotRead(e @ ReadError::Unavailable(_))) => Some(e.to_string()),
        _ => None,
    }
}

/// What a row says about its app: at the right, whether that stands out, and below the name.
fn describe(app: &rows::App, view: &View, fits: impl Fn(&str) -> bool) -> (String, bool, String) {
    match &view.status {
        Status::Protected { .. } => {}
        Status::Stopped(_) | Status::Covered(Why::WaitingForUser { .. } | Why::CannotRead(_)) => {
            return Default::default();
        }
        Status::Preparing | Status::Starting { .. } | Status::Covered(Why::Unchecked) => {
            return ("Reading".into(), false, String::new());
        }
    }
    if let Some((count, why)) = app.unreadable {
        let covered = match (count, app.frames.len().max(count)) {
            (1, 1) => "Window covered".into(),
            (count, all) if count == all => "Windows covered".into(),
            (1, _) => "1 window covered".into(),
            (count, _) => format!("{count} windows covered"),
        };
        return (covered, true, reason(why).into());
    }
    match app.covered() {
        0 => ("Nothing to cover".into(), false, String::new()),
        count => (format!("{count} covered"), false, summary(&app.found, fits)),
    }
}

fn reason(why: Unreadable) -> &'static str {
    match why {
        Unreadable::NoText => "Its text can’t be read",
        Unreadable::WarmingUp => "It’s still preparing its text",
        Unreadable::TimedOut => "It takes too long to answer",
        Unreadable::Failed => "It didn’t answer properly",
    }
}

/// What the user can do about it.
fn advice(why: Unreadable) -> &'static str {
    match why {
        Unreadable::NoText if cfg!(target_os = "linux") => {
            "If this is a browser or an app built like one, such as Discord or VS Code, close it and \
             start it with the option --force-renderer-accessibility."
        }
        Unreadable::NoText => {
            "Look in its settings for accessibility or screen reader support and switch that on."
        }
        Unreadable::WarmingUp => "This can take a few seconds after an app or a page opens.",
        Unreadable::TimedOut => "It helps to close tabs and documents you don’t need in it.",
        Unreadable::Failed => "If it stays like this, restart the app.",
    }
}

fn entry_row(
    app: &mut App,
    ui: &mut Ui,
    at: eframe::egui::Pos2,
    entry: &rows::App,
    is_chosen: bool,
    view: &View,
    names: &Names,
) {
    let p = palette(ui);
    let (right, stands_out, below) = describe(entry, view, |below| {
        width(ui, SMALL, below) <= LIST - 21.0 - 12.0 - 30.0 - 12.0 - 12.0
    });
    let rect = Rect::from_min_size(at, vec2(LIST - 21.0, ROW));
    let name = names.check(&entry.key);
    let shown = name.as_deref().unwrap_or_else(|other| other);
    let spoken = [shown, &right, &below];
    let spoken: Vec<&str> = spoken.into_iter().filter(|part| !part.is_empty()).collect();
    if row(
        ui,
        &entry.key,
        rect,
        8,
        is_chosen,
        p.hover,
        &spoken.join(", "),
    )
    .clicked()
    {
        app.chosen = Some(entry.key.clone());
    }

    let icon = Rect::from_center_size(pos2(rect.left() + 27.0, rect.center().y), vec2(30.0, 30.0));
    app_icon(app, ui, icon, entry, name.as_deref().ok());

    let left = icon.right() + 12.0;
    let edge = rect.right() - 12.0;
    // The name makes room for the line below it.
    let id = ui.scope_id().with(("below", &entry.key));
    let up = ui.ctx().animate_bool_with_time(id, !below.is_empty(), 0.12);
    let first = lerp(rect.center().y..=rect.top() + 19.0, up);
    let color = if stands_out { p.text } else { p.muted };
    let galley = SMALL.layout(ui.painter(), &right, color, 150.0, 1);
    let end = edge - galley.size().x;
    let top = first - galley.size().y / 2.0;
    ui.painter().galley(pos2(end, top), galley, color);
    let galley = BODY_BOLD.layout(ui.painter(), shown, p.text, end - 12.0 - left, 1);
    let top = first - galley.size().y / 2.0;
    ui.painter().galley(pos2(left, top), galley, p.text);
    if !below.is_empty() {
        let color = p.muted.gamma_multiply(up);
        let galley = SMALL.layout(ui.painter(), &below, color, edge - left, 1);
        ui.painter()
            .galley(pos2(left, rect.top() + 29.0), galley, color);
    }
}

/// The app's own icon, or a tile with its first letter. `name` is `None` when it can't be shown.
fn app_icon(app: &mut App, ui: &Ui, rect: Rect, entry: &rows::App, name: Option<&str>) {
    let p = palette(ui);
    if let Some(icon) = app.icons.get(ui.ctx(), &entry.key, entry.window) {
        let all = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().image(icon.id(), rect, all, Color32::WHITE);
        return;
    }
    let tile = rect.shrink(rect.width() * 0.04);
    ui.painter().rect(
        tile,
        tile.width() * 0.24,
        p.button,
        Stroke::new(1.0, p.button_line),
        StrokeKind::Inside,
    );
    let letter = name.and_then(|name| name.chars().find(|c| c.is_alphanumeric()));
    match letter {
        Some(letter) => {
            let style = crate::theme::Type {
                size: rect.width() * 0.5,
                weight: Weight::SemiBold,
            };
            let letter: String = letter.to_uppercase().collect();
            let galley = ui.painter().layout_no_wrap(letter, style.font(), p.muted);
            let place = Align2::CENTER_CENTER.anchor_size(tile.center(), galley.size());
            ui.painter().galley(place.min, galley, p.muted);
        }
        None => lucide::APP_WINDOW.paint(ui.painter(), tile.center(), rect.width() * 0.55, p.muted),
    }
}

fn detail(
    app: &mut App,
    ui: &mut Ui,
    chosen: &rows::App,
    view: &View,
    covers: &[Cover],
    names: &Names,
) {
    let p = palette(ui);
    let area = ui.max_rect();
    let left = area.left() + PADDING;
    let room = area.width() - 2.0 * PADDING;

    let name = names.check(&chosen.key);
    let icon = Rect::from_center_size(pos2(left + 12.0, area.top() + 30.0), vec2(24.0, 24.0));
    app_icon(app, ui, icon, chosen, name.as_deref().ok());
    let at = pos2(icon.right() + 11.0, icon.center().y);
    let shown = name.as_deref().unwrap_or_else(|other| other);
    text(
        ui,
        at,
        Align2::LEFT_CENTER,
        TITLE,
        p.text,
        shown,
        room - 35.0,
    );

    let width = room.min(LARGEST);
    let size = vec2(width, (width * PICTURE.y / PICTURE.x).round());
    let frame = Rect::from_min_size(pos2(left, area.top() + 56.0), size);
    ui.advance_cursor_after_rect(frame);
    let hot = app.hot.take();
    picture(app, ui, frame, chosen, view, covers, hot);

    let mut top = frame.bottom() + 12.0;
    if let Some((_, why)) = chosen.unreadable
        && matches!(view.status, Status::Protected { .. })
    {
        let at = pos2(left, top + 4.0);
        let rect = paragraph(
            ui,
            at,
            Align2::LEFT_TOP,
            BODY,
            p.muted,
            advice(why),
            width.min(400.0),
            5,
        );
        top = rect.bottom() + 8.0;
    }
    for (i, &(kind, count)) in chosen.found.iter().enumerate() {
        let rect = Rect::from_min_size(pos2(left, top), vec2(width, 36.0));
        let is_hovered = ui
            .interact(rect, ui.scope_id().with(kind), Sense::hover())
            .hovered();
        if is_hovered {
            ui.painter().rect_filled(rect, 0, p.hover);
            app.hot = Some(kind);
        }
        let at = pos2(rect.left() + 2.0, rect.center().y);
        text(
            ui,
            at,
            Align2::LEFT_CENTER,
            BODY,
            p.text,
            kind_name(kind, count > 1),
            300.0,
        );
        if count > 1 {
            let at = pos2(rect.right() - 2.0, rect.center().y);
            text(
                ui,
                at,
                Align2::RIGHT_CENTER,
                BODY,
                p.muted,
                &count.to_string(),
                80.0,
            );
        }
        if i + 1 < chosen.found.len() {
            rule(ui, rect.left(), rect.right(), rect.bottom());
        }
        top = rect.bottom();
    }
    ui.add_space(PADDING);
}

/// The part of the picture with the app's windows. Everything else in it is dimmed.
fn picture(
    app: &mut App,
    ui: &Ui,
    frame: Rect,
    chosen: &rows::App,
    view: &View,
    covers: &[Cover],
    hot: Option<Kind>,
) {
    let p = palette(ui);
    ui.painter().rect_filled(frame, 8, p.hover);
    let part = view
        .pictures
        .as_ref()
        .and_then(|pictures| pictures.part.as_ref());
    if let (Some(part), Some(texture)) = (part, &app.part) {
        let onto = Projection::new(part, frame);
        let place = onto.rect(&part.area);
        let radius = if (place.size() - frame.size()).abs().max_elem() < 1.0 {
            8
        } else {
            0
        };
        let painter = ui.painter_at(frame);
        painter.add(textured(texture, place, place, radius));
        if is_see_through(view) {
            painter.rect_filled(place, radius, p.dim);
            let covered = covers.iter().filter(|cover| {
                cover.app == chosen.key && matches!(cover.reason, CoverReason::Window(_))
            });
            // Covers are painted a little larger than they are.
            let covered = covered.map(|cover| cover.rect.inflated(3.0 * part.pixel));
            for bright in chosen.frames.iter().copied().chain(covered) {
                if let Some(bright) = bright.intersection(&part.area) {
                    painter.add(textured(texture, place, onto.rect(&bright), 5));
                }
            }
            for cover in covers.iter().filter(|cover| cover.app == chosen.key) {
                if matches!(cover.reason, CoverReason::Secret(kind) if Some(kind) == hot) {
                    let stroke = Stroke::new(2.0, p.text);
                    painter.rect_stroke(onto.rect(&cover.rect), 3, stroke, StrokeKind::Outside);
                }
            }
        }
    } else if !view.status.is_running() {
        let galley = BODY.layout(ui.painter(), "Not shared", p.muted, frame.width(), 1);
        let place = Align2::CENTER_CENTER.anchor_size(frame.center(), galley.size());
        ui.painter().galley(place.min, galley, p.muted);
    }
    ui.painter()
        .rect_stroke(frame, 8, Stroke::new(1.0, p.edge), StrokeKind::Inside);
    app.look_at(ui.ctx(), chosen, frame.size());
}

/// From the desktop to the window.
struct Projection {
    view: pii_guard_core::Rect,
    frame: Rect,
}

impl Projection {
    fn new(part: &Part, frame: Rect) -> Self {
        Self {
            view: part.view,
            frame,
        }
    }

    fn rect(&self, rect: &pii_guard_core::Rect) -> Rect {
        let scale = f64::from(self.frame.width()) / self.view.w;
        let from = vec2(
            ((rect.x - self.view.x) * scale) as f32,
            ((rect.y - self.view.y) * scale) as f32,
        );
        let size = vec2((rect.w * scale) as f32, (rect.h * scale) as f32);
        Rect::from_min_size(self.frame.min + from, size)
    }
}

/// The part of a picture that is in `shown`, when all of it fills `whole`.
fn textured(texture: &TextureHandle, whole: Rect, shown: Rect, radius: u8) -> RectShape {
    let uv = Rect::from_min_max(
        ((shown.min - whole.min) / whole.size()).to_pos2(),
        ((shown.max - whole.min) / whole.size()).to_pos2(),
    );
    RectShape::filled(shown, radius, Color32::WHITE).with_texture(texture.id(), uv)
}
