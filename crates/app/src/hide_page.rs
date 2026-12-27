//! The settings for what counts as private.

use std::collections::BTreeSet;

use eframe::egui::{Align2, Id, Key, Pos2, Rect, ScrollArea, Ui, pos2, vec2};
use pii_guard_core::{Config, Cover, CoverReason, DuplicatePhrase, Kind, OnSecret};

use crate::{
    app::App,
    guard::{Status, View},
    lucide,
    rows::{kind_name, masked},
    settings::Saved,
    theme::{BODY, SMALL, TITLE, palette},
    widgets::{Button, Choice, choice, icon_button, paragraph, phrase_field, rule, text},
};

const PADDING: f32 = 28.0;
const GAP: f32 = 44.0;
const LINE: f32 = 38.0;
/// A wider column would put a box far from its count.
const WIDEST: f32 = 460.0;

/// What the user is doing with the phrases.
#[derive(Default)]
pub struct Editing {
    /// The phrase being typed into the field for new ones.
    new: String,
    /// The phrase that is readable, as it is saved and as it was changed.
    open: Option<(String, String)>,
    /// Why the last phrase wasn't taken.
    problem: Option<&'static str>,
}

impl Editing {
    /// Hides what was readable.
    pub fn close(&mut self) {
        self.open = None;
        self.problem = None;
    }
}

pub fn show(app: &mut App, ui: &mut Ui, view: &View, saved: &Saved) {
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        let area = ui.max_rect();
        let width = ((area.width() - 2.0 * PADDING - GAP) / 2.0).min(WIDEST);
        let left = pos2(area.left() + PADDING, area.top());
        let config = match &saved.config {
            Ok(config) => config,
            Err(problem) => return unreadable(app, ui, left, problem),
        };
        let bottom = kinds(app, ui, left, width, config, view);
        // The gap has nothing else in it, and the longest of these needs some of it in a small window.
        on_secret(
            app,
            ui,
            pos2(left.x, bottom + 4.0),
            width + GAP - 16.0,
            config,
        );
        phrases(app, ui, left + vec2(width + GAP, 0.0), width, config);
        ui.add_space(18.0);
    });
}

/// Paints a heading, and returns where the content below it starts.
fn heading(ui: &mut Ui, at: Pos2, title: &str) -> f32 {
    let middle = pos2(at.x, at.y + 30.0);
    text(
        ui,
        middle,
        Align2::LEFT_CENTER,
        TITLE,
        palette(ui).text,
        title,
        340.0,
    );
    at.y + 52.0
}

fn unreadable(app: &mut App, ui: &mut Ui, at: Pos2, problem: &str) {
    let top = heading(ui, at, "What to hide");
    let color = palette(ui).text;
    let rect = paragraph(
        ui,
        pos2(at.x, top),
        Align2::LEFT_TOP,
        BODY,
        color,
        problem,
        480.0,
        8,
    );
    let button = Button {
        label: "Open folder",
        ..Default::default()
    };
    let size = vec2(button.width(ui), 32.0);
    let place = Rect::from_min_size(pos2(at.x, rect.bottom() + 12.0), size);
    if button.show(ui, "folder", place).clicked()
        && let Ok(path) = Config::path()
        && let Some(folder) = path.parent()
    {
        app.open(folder);
    }
}

fn kinds(app: &App, ui: &mut Ui, at: Pos2, width: f32, config: &Config, view: &View) -> f32 {
    let mut top = heading(ui, at, "What to hide");
    let covers: &[Cover] = match &view.status {
        Status::Protected { covers } => covers,
        _ => &[],
    };
    for kind in Kind::ALL {
        let rect = Rect::from_min_size(pos2(at.x, top), vec2(width, LINE));
        let secrets: BTreeSet<u64> = covers
            .iter()
            .filter(|cover| cover.reason == CoverReason::Secret(kind) && !app.is_own(cover.window))
            .map(|cover| cover.key)
            .collect();
        let count = match secrets.len() {
            0 => String::new(),
            count => format!("{count} covered"),
        };
        let detail = match kind {
            Kind::Pesel => "Polish ID",
            Kind::Iban => "IBAN",
            Kind::Key => "and access tokens",
            _ => "",
        };
        let is_on = config.hide.contains(&kind);
        if choice(
            ui,
            rect,
            Choice::Any,
            is_on,
            kind_name(kind, true),
            detail,
            &count,
        ) {
            app.settings.change(move |config| {
                if is_on {
                    config.hide.remove(&kind);
                } else {
                    config.hide.insert(kind);
                }
            });
        }
        top = rect.bottom();
        if kind != Kind::ALL[Kind::ALL.len() - 1] {
            rule(ui, rect.left(), rect.right(), top);
        }
    }
    top
}

fn on_secret(app: &App, ui: &mut Ui, at: Pos2, width: f32, config: &Config) {
    let mut top = heading(ui, at, "When private text appears");
    for (option, label, detail) in [
        (
            OnSecret::CoverSecret,
            "Cover the text",
            "and around it while it moves",
        ),
        (
            OnSecret::CoverOnlySecret,
            "Cover only the text",
            "can leak while it moves",
        ),
        (
            OnSecret::CoverPicture,
            "Cover the whole picture",
            "until you show it again",
        ),
    ] {
        let rect = Rect::from_min_size(pos2(at.x, top), vec2(width, 32.0));
        if choice(
            ui,
            rect,
            Choice::One,
            config.on_secret == option,
            label,
            detail,
            "",
        ) {
            app.settings.change(move |config| config.on_secret = option);
        }
        top = rect.bottom();
    }
    if config.on_secret != OnSecret::CoverPicture
        && choice(
            ui,
            Rect::from_min_size(pos2(at.x, top + 4.0), vec2(width, 32.0)),
            Choice::Any,
            config.match_background,
            "Match background",
            "experimental",
            "",
        )
    {
        app.settings
            .change(|config| config.match_background = !config.match_background);
    }
}

fn phrases(app: &mut App, ui: &mut Ui, at: Pos2, width: f32, config: &Config) {
    let p = palette(ui);
    let mut top = heading(ui, at, kind_name(Kind::Phrase, true));
    if let Some(problem) = app.editing.problem {
        let at = pos2(at.x + width, at.y + 31.0);
        text(
            ui,
            at,
            Align2::RIGHT_CENTER,
            SMALL,
            p.muted,
            problem,
            width - 130.0,
        );
    }
    // Fields for phrases are covered like passwords, which the user may have switched off.
    let is_masked = !config.hide.contains(&Kind::Password);

    let add = Button {
        label: "Add",
        ..Default::default()
    };
    let wide = add.width(ui);
    let rect = Rect::from_min_size(pos2(at.x, top), vec2(width - wide - 8.0, 32.0));
    let id = Id::unique("new phrase");
    let hint = "Name, street, client";
    let field = phrase_field(
        ui,
        id,
        rect,
        &mut app.editing.new,
        hint,
        "New phrase",
        is_masked,
    );
    let entered = field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
    let place = Rect::from_min_size(pos2(rect.right() + 8.0, top), vec2(wide, 32.0));
    if add.show(ui, "add", place).clicked() || entered {
        let phrase = app.editing.new.clone();
        // The change is made again on what is in the file by then.
        match config.clone().add_phrase(&phrase) {
            Ok(true) => {
                app.settings.change(move |config| {
                    let _ = config.add_phrase(&phrase);
                });
                app.editing.new.clear();
                app.editing.problem = None;
            }
            Ok(false) => app.editing.problem = Some("Type a word or a phrase first"),
            Err(DuplicatePhrase) => app.editing.problem = Some("Already in the list"),
        }
        field.request_focus();
    }
    if field.changed() {
        app.editing.problem = None;
    }
    top = rect.bottom() + 6.0;

    for (i, phrase) in config.phrases.iter().enumerate() {
        let rect = Rect::from_min_size(pos2(at.x, top), vec2(width, LINE));
        let is_open = app
            .editing
            .open
            .as_ref()
            .is_some_and(|(open, _)| open == phrase);
        ui.push_id(phrase, |ui| {
            if is_open {
                open_phrase(app, ui, rect, i, config, is_masked);
            } else {
                closed_phrase(app, ui, rect, i, phrase);
            }
        });
        top = rect.bottom();
        if i + 1 < config.phrases.len() {
            rule(ui, rect.left(), rect.right(), top);
        }
    }
}

/// Where the button at the end of a row is, and the one before it.
fn buttons(rect: Rect) -> [Rect; 2] {
    let last = pos2(rect.right() - 8.0, rect.center().y);
    [last, last - vec2(28.0, 0.0)].map(|center| Rect::from_center_size(center, vec2(28.0, 28.0)))
}

fn closed_phrase(app: &mut App, ui: &mut Ui, rect: Rect, number: usize, phrase: &str) {
    let p = palette(ui);
    let [last, first] = buttons(rect);
    let at = pos2(rect.left(), rect.center().y);
    text(
        ui,
        at,
        Align2::LEFT_CENTER,
        BODY,
        p.text,
        &masked(phrase),
        200.0,
    );
    let number = number + 1;
    let name = format!("Show or change phrase {number}");
    if icon_button(ui, "show", first, &lucide::EYE, &name).clicked() {
        app.editing.open = Some((phrase.to_owned(), phrase.to_owned()));
        app.editing.problem = None;
        ui.memory_mut(|memory| memory.request_focus(Id::unique("open phrase")));
    }
    remove(app, ui, last, number, phrase);
}

fn remove(app: &mut App, ui: &mut Ui, rect: Rect, number: usize, phrase: &str) {
    if icon_button(
        ui,
        "remove",
        rect,
        &lucide::X,
        &format!("Remove phrase {number}"),
    )
    .clicked()
    {
        let phrase = phrase.to_owned();
        app.editing.close();
        app.settings
            .change(move |config| config.phrases.retain(|other| *other != phrase));
    }
}

fn open_phrase(
    app: &mut App,
    ui: &mut Ui,
    rect: Rect,
    number: usize,
    config: &Config,
    is_masked: bool,
) {
    let Some((original, mut edited)) = app.editing.open.clone() else {
        return;
    };
    let is_changed = edited.trim() != original;
    let save = Button {
        label: "Save",
        is_small: true,
        ..Default::default()
    };
    let [last, first] = buttons(rect);
    let end = if is_changed {
        last.left() - save.width(ui) - 2.0
    } else {
        first.left()
    };
    let place = Rect::from_min_max(
        pos2(rect.left(), rect.top() + 5.0),
        pos2(end - 8.0, rect.bottom() - 6.0),
    );
    let id = Id::unique("open phrase");
    let label = format!("Phrase {}", number + 1);
    let field = phrase_field(ui, id, place, &mut edited, "", &label, is_masked);
    // Asked before, because asking inside `input` would wait for itself.
    let left = field.lost_focus();
    let pressed = |key| left && ui.input(|input| input.key_pressed(key));
    let (entered, escaped) = (pressed(Key::Enter), pressed(Key::Escape));
    if field.changed() {
        app.editing.problem = None;
    }

    let mut wants_save = entered;
    let mut wants_close = escaped;
    if is_changed {
        let top = rect.center().y - 14.0;
        let place = Rect::from_min_size(pos2(end, top), vec2(save.width(ui), 28.0));
        wants_save |= save.show(ui, "save", place).clicked();
    } else {
        let name = format!("Hide phrase {}", number + 1);
        wants_close |= icon_button(ui, "show", first, &lucide::EYE_OFF, &name).clicked();
    }

    if wants_save && is_changed {
        match config.clone().edit_phrase(number, &edited) {
            Ok(true) => {
                let edited = edited.clone();
                app.settings.change(move |config| {
                    // It may be at another place in the file by now.
                    let at = config.phrases.iter().position(|other| *other == original);
                    if let Some(at) = at {
                        let _ = config.edit_phrase(at, &edited);
                    }
                });
                wants_close = true;
            }
            Ok(false) => app.editing.problem = Some("Type a word or a phrase first"),
            Err(DuplicatePhrase) => app.editing.problem = Some("Already in the list"),
        }
    } else if wants_save {
        wants_close = true;
    }
    if wants_close {
        app.editing.close();
        return;
    }
    let phrase = config.phrases[number].clone();
    app.editing.open = Some((phrase.clone(), edited));
    remove(app, ui, last, number + 1, &phrase);
}
