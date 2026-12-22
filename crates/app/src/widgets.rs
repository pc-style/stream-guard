//! The controls of the window. Each one tells the accessibility interface what it is and what it
//! says, which people with a screen reader need, and so does PII Guard: on Windows and Linux it
//! reads its own window like any other, and would cover it without this.

use eframe::egui::{
    self, Align2, Color32, Context, CornerRadius, Event, Frame, Id, Margin, Pos2, Rect, RectAlign,
    Response, Sense, Shadow, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, WidgetInfo,
    accesskit::{HasPopup, Role},
    epaint::Shape,
    pos2, vec2,
};

use crate::{
    lucide::{self, Icon},
    theme::{BODY, BODY_MEDIUM, Palette, SMALL, SMALL_MEDIUM, Type, palette},
};

/// Paints text at a place, and says it to the accessibility interface. Returns the space it took.
pub fn text(
    ui: &mut Ui,
    at: Pos2,
    align: Align2,
    style: Type,
    color: Color32,
    text: &str,
    width: f32,
) -> Rect {
    paragraph(ui, at, align, style, color, text, width, 1)
}

/// Like [`text`], in several rows if needed.
#[expect(
    clippy::too_many_arguments,
    reason = "all of them differ at every call"
)]
pub fn paragraph(
    ui: &mut Ui,
    at: Pos2,
    align: Align2,
    style: Type,
    color: Color32,
    text: &str,
    width: f32,
    rows: usize,
) -> Rect {
    let galley = style.layout(ui.painter(), text, color, width, rows);
    let rect = align.anchor_size(at, galley.size());
    ui.painter().galley(rect.min, galley, color);
    let response = ui.allocate_rect(rect, Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    rect
}

/// How wide a text is in one row.
pub fn width(ui: &Ui, style: Type, text: &str) -> f32 {
    let galley = style.layout(ui.painter(), text, Color32::WHITE, f32::INFINITY, 1);
    galley.size().x
}

fn keyboard_id() -> Id {
    Id::unique("uses keyboard")
}

/// Notes whether the user is getting around with the keyboard. Called once in every frame.
pub fn watch_keyboard(ctx: &Context) {
    let (clicked, typed) = ctx.input(|input| {
        let mut events = input.events.iter();
        let typed = events.any(|event| matches!(event, Event::Key { pressed: true, .. }));
        (input.pointer.any_pressed(), typed)
    });
    if clicked || typed {
        ctx.data_mut(|data| data.insert_temp(keyboard_id(), !clicked));
    }
}

fn uses_keyboard(ui: &Ui) -> bool {
    ui.data(|data| data.get_temp(keyboard_id()))
        .unwrap_or(false)
}

/// Shows where the keyboard is. A click doesn't need that.
fn focus_ring(ui: &Ui, response: &Response, radius: u8) {
    if response.has_focus() && uses_keyboard(ui) {
        ring(ui, response.rect, radius);
    }
}

fn ring(ui: &Ui, rect: Rect, radius: u8) {
    ui.painter().rect_stroke(
        rect.expand(1.0),
        CornerRadius::same(radius + 1),
        Stroke::new(2.0, palette(ui).accent),
        StrokeKind::Outside,
    );
}

#[derive(Clone, Copy, Default)]
pub struct Button<'a> {
    pub label: &'a str,
    /// What it does, if the label doesn't say it.
    pub name: Option<&'a str>,
    pub is_primary: bool,
    pub is_disabled: bool,
    pub is_small: bool,
    pub mark: Option<Mark>,
}

/// A small shape in front of a label.
#[derive(Clone, Copy)]
pub enum Mark {
    /// Recording can start.
    Dot,
    /// Recording can stop.
    Square,
}

impl Button<'_> {
    pub fn width(&self, ui: &Ui) -> f32 {
        width(ui, self.style(), self.label) + if self.is_small { 22.0 } else { 26.0 }
    }

    fn style(&self) -> Type {
        if self.is_small {
            SMALL_MEDIUM
        } else {
            BODY_MEDIUM
        }
    }

    pub fn show(self, ui: &mut Ui, id: impl egui::AsIdSalt, rect: Rect) -> Response {
        let p = palette(ui);
        let sense = if self.is_disabled {
            Sense::hover()
        } else {
            Sense::click()
        };
        ui.advance_cursor_after_rect(rect);
        let response = ui.interact(rect, ui.make_persistent_id(id), sense);
        response.widget_info(|| {
            let name = self.name.unwrap_or(self.label);
            WidgetInfo::labeled(Role::Button, !self.is_disabled, name)
        });

        let is_down = response.is_pointer_button_down_on();
        let (fill, line, color) = if self.is_disabled {
            (Color32::TRANSPARENT, p.button_line, p.faint)
        } else if self.is_primary {
            let fill = if response.hovered() && !is_down {
                p.accent_hover
            } else {
                p.accent
            };
            (fill, fill, p.on_accent)
        } else if is_down {
            (p.hover, p.button_line, p.text)
        } else if response.hovered() {
            (p.button_hover, p.button_line, p.text)
        } else {
            (p.button, p.button_line, p.text)
        };
        let radius = if self.is_small { 6 } else { 7 };
        ui.painter().rect(
            rect,
            radius,
            fill,
            Stroke::new(1.0, line),
            StrokeKind::Inside,
        );

        let galley = self
            .style()
            .layout(ui.painter(), self.label, color, rect.width() - 8.0, 1);
        let shift = if self.mark.is_some() { 7.5 } else { 0.0 };
        let center = rect.center() + vec2(shift, 0.0);
        let place = Align2::CENTER_CENTER.anchor_size(center, galley.size());
        if let Some(mark) = self.mark {
            let center = pos2(place.left() - 11.0, center.y);
            let color = if self.is_disabled { p.faint } else { p.record };
            match mark {
                Mark::Dot => ui.painter().circle_filled(center, 4.0, color),
                Mark::Square => ui.painter().rect_filled(
                    Rect::from_center_size(center, vec2(8.0, 8.0)),
                    2,
                    color,
                ),
            };
        }
        ui.painter().galley(place.min, galley, color);
        focus_ring(ui, &response, radius);
        response
    }
}

/// A square button with only an icon.
pub fn icon_button(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    rect: Rect,
    icon: &Icon,
    name: &str,
) -> Response {
    let p = palette(ui);
    ui.advance_cursor_after_rect(rect);
    let response = ui.interact(rect, ui.make_persistent_id(id), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    let color = if response.hovered() || response.has_focus() {
        p.text
    } else {
        p.muted
    };
    if response.is_pointer_button_down_on() {
        ui.painter().rect_filled(rect, 6, p.selected);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, 6, p.hover);
    }
    icon.paint(ui.painter(), rect.center(), 14.0, color);
    focus_ring(ui, &response, 6);
    response
}

/// One of several things to look at, such as a page or an app. Its content is painted by the
/// caller on top.
pub fn row(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    rect: Rect,
    radius: u8,
    is_selected: bool,
    hover: Color32,
    name: &str,
) -> Response {
    let p = palette(ui);
    ui.advance_cursor_after_rect(rect);
    let response = ui.interact(rect, ui.make_persistent_id(id), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_selected(is_selected));
    let fill = if is_selected || response.is_pointer_button_down_on() {
        Some(p.selected)
    } else {
        response.hovered().then_some(hover)
    };
    if let Some(fill) = fill {
        ui.painter().rect_filled(rect, radius, fill);
    }
    focus_ring(ui, &response, radius);
    response
}

/// Whether a row of choices takes one of them or any number.
#[derive(Clone, Copy, PartialEq)]
pub enum Choice {
    Any,
    One,
}

/// A box to tick with its label. Returns whether the user clicked it.
pub fn choice(
    ui: &mut Ui,
    rect: Rect,
    kind: Choice,
    is_on: bool,
    label: &str,
    detail: &str,
    end: &str,
) -> bool {
    let p = palette(ui);
    ui.advance_cursor_after_rect(rect);
    let response = ui.interact(rect, ui.make_persistent_id(label), Sense::click());
    response.widget_info(|| {
        let role = match kind {
            Choice::Any => Role::CheckBox,
            Choice::One => Role::RadioButton,
        };
        let parts = [label, detail, end];
        let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
        WidgetInfo::selected(role, true, is_on, parts.join(", "))
    });

    let square = Rect::from_center_size(pos2(rect.left() + 8.0, rect.center().y), vec2(16.0, 16.0));
    let radius = match kind {
        Choice::Any => 4,
        Choice::One => 8,
    };
    let line = if is_on {
        p.accent
    } else if response.hovered() {
        p.muted
    } else {
        p.faint
    };
    let fill = if is_on { p.accent } else { p.field };
    ui.painter().rect(
        square,
        radius,
        fill,
        Stroke::new(1.0, line),
        StrokeKind::Inside,
    );
    match (is_on, kind) {
        (true, Choice::Any) => {
            let corners = [vec2(-3.6, -0.2), vec2(-1.0, 2.4), vec2(3.8, -2.6)];
            let line = corners.map(|corner| square.center() + corner).to_vec();
            ui.painter().line(line, Stroke::new(1.75, p.on_accent));
        }
        (true, Choice::One) => {
            ui.painter()
                .circle_filled(square.center(), 3.0, p.on_accent);
        }
        _ => {}
    }
    if response.is_pointer_button_down_on() {
        ui.painter().rect_stroke(
            square.expand(1.0),
            radius + 1,
            Stroke::new(2.0, p.selected),
            StrokeKind::Outside,
        );
    }

    let galley = SMALL.layout(ui.painter(), end, p.muted, rect.width() / 2.0, 1);
    let gap = if end.is_empty() { 0.0 } else { 8.0 };
    let right = rect.right() - galley.size().x;
    let top = |height: f32| rect.center().y - height / 2.0;
    ui.painter()
        .galley(pos2(right, top(galley.size().y)), galley, p.muted);
    let left = square.right() + 11.0;
    let galley = BODY.layout(ui.painter(), label, p.text, right - gap - left, 1);
    let after = left + galley.size().x + 8.0;
    ui.painter()
        .galley(pos2(left, top(galley.size().y)), galley, p.text);
    if !detail.is_empty() && after < right {
        let galley = SMALL.layout(ui.painter(), detail, p.muted, right - gap - after, 1);
        ui.painter()
            .galley(pos2(after, top(galley.size().y)), galley, p.muted);
    }
    if response.has_focus() && uses_keyboard(ui) {
        ring(ui, square, radius);
    }
    response.clicked()
}

/// The height of a value in the sidebar, and how far its text is from its edge.
const VALUE_HEIGHT: f32 = 28.0;
const VALUE_PADDING: f32 = 8.0;

/// The value of a setting with an icon behind it, which can be clicked. `left` is where the text
/// starts, in the middle of the row.
pub fn value(
    ui: &mut Ui,
    id: Id,
    left: Pos2,
    width: f32,
    label: &str,
    text: &str,
    icon: &Icon,
) -> Response {
    let p = palette(ui);
    let galley = BODY.layout(ui.painter(), text, p.text, width - 20.0 - VALUE_PADDING, 1);
    let rect = Rect::from_min_size(
        left - vec2(VALUE_PADDING, VALUE_HEIGHT / 2.0),
        vec2(galley.size().x + VALUE_PADDING + 28.0, VALUE_HEIGHT),
    );
    ui.advance_cursor_after_rect(rect);
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{label}: {text}")));
    if response.is_pointer_button_down_on() || egui::Popup::menu(&response).is_open() {
        ui.painter().rect_filled(rect, 6, p.selected);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, 6, p.side_hover);
    }
    let top = left.y - galley.size().y / 2.0;
    ui.painter().galley(pos2(left.x, top), galley, p.text);
    icon.paint(
        ui.painter(),
        pos2(rect.right() - 14.5, left.y),
        13.0,
        p.muted,
    );
    focus_ring(ui, &response, 6);
    response
}

/// A [`value`] with a list to choose from. Returns the number of a newly chosen option.
pub fn select(
    ui: &mut Ui,
    left: Pos2,
    max_width: f32,
    label: &str,
    text: &str,
    options: &[String],
    chosen: Option<usize>,
) -> Option<usize> {
    let p = palette(ui);
    let id = ui.make_persistent_id(label);
    let response = value(ui, id, left, max_width, label, text, &lucide::CHEVRON_DOWN);
    let popup = egui::Popup::menu(&response);
    let is_open = popup.is_open();
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_has_popup(HasPopup::Menu);
        node.set_expanded(is_open);
    });
    let widest = options
        .iter()
        .map(|option| width(ui, BODY, option))
        .fold(0.0, f32::max);
    let size = vec2((widest + 48.0).max(response.rect.width()), VALUE_HEIGHT);

    let mut picked = None;
    popup
        .align(RectAlign::TOP_START)
        .align_alternatives(&[RectAlign::BOTTOM_START])
        .gap(4.0)
        .width(size.x)
        .frame(menu_frame(p, ui.visuals().dark_mode))
        .show(|ui| {
            for (i, option) in options.iter().enumerate() {
                let (_, rect) = ui.allocate_space(size);
                let is_chosen = chosen == Some(i);
                let item = ui.interact(rect, ui.make_persistent_id(i), Sense::click());
                item.widget_info(|| {
                    WidgetInfo::selected(Role::MenuItemRadio, true, is_chosen, option)
                });
                if !is_open_before(ui, id)
                    && uses_keyboard(ui)
                    && (is_chosen || chosen.is_none() && i == 0)
                {
                    item.request_focus();
                }
                if item.hovered() || item.has_focus() {
                    ui.painter().rect_filled(rect, 5, p.selected);
                }
                let galley = BODY.layout(ui.painter(), option, p.text, f32::INFINITY, 1);
                let top = rect.center().y - galley.size().y / 2.0;
                ui.painter()
                    .galley(pos2(rect.left() + 10.0, top), galley, p.text);
                if is_chosen {
                    let center = pos2(rect.right() - 15.0, rect.center().y);
                    lucide::CHECK.paint(ui.painter(), center, 14.0, p.text);
                }
                if item.clicked() {
                    picked = (!is_chosen).then_some(i);
                    ui.close();
                }
            }
            ui.data_mut(|data| data.insert_temp(id, true));
        });
    if !is_open {
        ui.data_mut(|data| data.remove::<bool>(id));
    } else if !egui::Popup::menu(&response).is_open() && uses_keyboard(ui) {
        response.request_focus();
    }
    picked
}

/// Whether a menu was already open in the last frame.
fn is_open_before(ui: &Ui, id: Id) -> bool {
    ui.data(|data| data.get_temp::<bool>(id)).unwrap_or(false)
}

fn menu_frame(p: &Palette, is_dark: bool) -> Frame {
    Frame::new()
        .fill(if is_dark { p.button } else { p.background })
        .stroke(Stroke::new(1.0, p.button_line))
        .corner_radius(8)
        .inner_margin(Margin::same(4))
        .shadow(Shadow {
            offset: [0, 6],
            blur: 20,
            spread: 0,
            color: Color32::from_black_alpha(if is_dark { 90 } else { 30 }),
        })
}

/// A field for a phrase.
///
/// Every program that covers private text covers what is typed here, because the field says that it
/// holds a password. Nothing else could know that a new phrase is private before it is saved.
/// `is_masked` is for when passwords aren't covered.
pub fn phrase_field(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    content: &mut String,
    hint: &str,
    name: &str,
    is_masked: bool,
) -> Response {
    let p = palette(ui);
    let frame = ui.painter().add(Shape::Noop);
    let builder = UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 0.0)));
    let response = ui
        .scope_builder(builder, |ui| {
            let field = TextEdit::singleline(content)
                .id(id)
                .font(BODY.font())
                .text_color(p.text)
                .hint_text(egui::RichText::new(hint).font(BODY.font()).color(p.faint))
                .password(is_masked)
                .frame(Frame::NONE)
                .margin(Margin::ZERO)
                .desired_width(f32::INFINITY)
                .align(Align2::LEFT_CENTER)
                .min_size(vec2(0.0, rect.height()));
            ui.add(field)
        })
        .inner
        .accessible_name(name);
    ui.ctx()
        .accesskit_node_builder(id, |node| node.set_role(Role::PasswordInput));
    ui.painter().set(
        frame,
        egui::epaint::RectShape::new(
            rect,
            7,
            p.field,
            Stroke::new(1.0, p.button_line),
            StrokeKind::Inside,
        ),
    );
    if response.has_focus() {
        ring(ui, rect, 7);
    }
    response
}

/// A line between rows.
pub fn rule(ui: &Ui, left: f32, right: f32, y: f32) {
    let rect = Rect::from_min_max(pos2(left, y - 1.0), pos2(right, y));
    ui.painter().rect_filled(rect, 0, palette(ui).line);
}
