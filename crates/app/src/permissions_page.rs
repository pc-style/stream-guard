//! What macOS has to allow before anything works.

use eframe::egui::{Align2, Rect, ScrollArea, Ui, pos2, vec2};

use crate::{
    around::Around,
    lucide,
    theme::{BODY, BODY_BOLD, SMALL, TITLE, palette},
    widgets::{Button, paragraph, rule, text},
};

pub fn show(ui: &mut Ui, around: &Around) {
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        let p = palette(ui);
        let area = ui.max_rect();
        let left = area.left() + 28.0;
        let width = (area.width() - 56.0).min(520.0);
        let at = pos2(left, area.top() + 30.0);
        text(
            ui,
            at,
            Align2::LEFT_CENTER,
            TITLE,
            p.text,
            "Two permissions first",
            width,
        );

        let permissions = [
            (
                "Accessibility",
                "To find private text in your windows",
                around.can_read,
                pii_guard_text::request_permission as fn(),
            ),
            (
                "Screen Recording",
                "To make the picture with that text covered",
                around.can_capture,
                pii_guard_capture::request_permission,
            ),
        ];
        let mut top = area.top() + 56.0;
        for (name, why, is_given, request) in permissions {
            let rect = Rect::from_min_size(pos2(left, top), vec2(width, 64.0));
            let at = pos2(left, rect.top() + 22.0);
            text(
                ui,
                at,
                Align2::LEFT_CENTER,
                BODY_BOLD,
                p.text,
                name,
                width - 120.0,
            );
            let at = pos2(left, rect.top() + 42.0);
            text(
                ui,
                at,
                Align2::LEFT_CENTER,
                SMALL,
                p.muted,
                why,
                width - 120.0,
            );
            if is_given {
                let at = pos2(rect.right(), rect.center().y);
                let said = text(ui, at, Align2::RIGHT_CENTER, BODY, p.muted, "Allowed", 90.0);
                let center = pos2(said.left() - 13.0, rect.center().y);
                lucide::CHECK.paint(ui.painter(), center, 16.0, p.accent);
            } else {
                let button = Button {
                    label: "Allow",
                    name: Some(&format!("Allow {name}")),
                    is_primary: true,
                    ..Default::default()
                };
                let size = vec2(button.width(ui).max(88.0), 32.0);
                let place = pos2(rect.right() - size.x, rect.center().y - 16.0);
                if button
                    .show(ui, name, Rect::from_min_size(place, size))
                    .clicked()
                {
                    request();
                }
            }
            top = rect.bottom();
            rule(ui, rect.left(), rect.right(), top);
        }

        let note = "Is a switch on, but nothing changes here? It may belong to an older version. \
                    Select PII Guard in that list, remove it with the minus button, and allow it \
                    again. Screen Recording may also need PII Guard to be opened again.";
        let at = pos2(left, top + 16.0);
        paragraph(
            ui,
            at,
            Align2::LEFT_TOP,
            BODY,
            p.muted,
            note,
            width.min(460.0),
            8,
        );
        ui.add_space(18.0);
    });
}
