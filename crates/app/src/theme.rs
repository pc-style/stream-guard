//! Colours and type.

use std::{
    sync::{Arc, LazyLock},
    time::Instant,
};

use eframe::egui::{
    self, Color32, FontData, FontDefinitions, FontFamily, FontId, Galley, Painter, Stroke, Theme,
    Ui, Visuals,
    epaint::text::{LayoutJob, TextFormat, TextWrapping},
    style::ScrollStyle,
};
use pii_guard_core::{Frame, Rect};

/// The colour that covers have in the picture.
pub static COVER: LazyLock<Color32> = LazyLock::new(|| {
    let mut frame = Frame {
        captured: Instant::now(),
        width: 1,
        height: 1,
        desktop: Rect::default(),
        pixels: vec![0; 4],
    };
    pii_guard_core::paint_all(&mut frame);
    match frame.pixels[..] {
        [b, g, r, _] => Color32::from_rgb(r, g, b),
        _ => Color32::GRAY,
    }
});

/// Marks the chosen app in the picture, whatever the colours of the window are.
pub const OUTLINE: Color32 = hex(0x3b5b8e);

pub struct Palette {
    pub background: Color32,
    pub side: Color32,
    pub line: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    pub hover: Color32,
    /// The same in the sidebar, where `hover` would be too close to the background.
    pub side_hover: Color32,
    pub selected: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub on_accent: Color32,
    pub button: Color32,
    pub button_line: Color32,
    pub button_hover: Color32,
    pub field: Color32,
    /// Laid over what surrounds the chosen app in the picture.
    pub dim: Color32,
    /// Around pictures, which can have the same colour as the window.
    pub edge: Color32,
    pub record: Color32,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

static LIGHT: Palette = Palette {
    background: hex(0xffffff),
    side: hex(0xf5f6f7),
    line: hex(0xe7e9ec),
    text: hex(0x1b1f25),
    muted: hex(0x68707b),
    faint: hex(0x9ba2ac),
    hover: hex(0xf3f4f6),
    side_hover: hex(0xebedf0),
    selected: hex(0xe7ecf3),
    accent: hex(0x3b5b8e),
    accent_hover: hex(0x3f6197),
    on_accent: hex(0xffffff),
    button: hex(0xffffff),
    button_line: hex(0xd8dce1),
    button_hover: hex(0xf7f8f9),
    field: hex(0xffffff),
    dim: Color32::from_rgba_premultiplied(189, 189, 189, 189),
    edge: Color32::from_black_alpha(31),
    record: hex(0xc9382c),
};

static DARK: Palette = Palette {
    background: hex(0x1a1c1f),
    side: hex(0x141618),
    line: hex(0x292c31),
    text: hex(0xe7e9ec),
    muted: hex(0x979ea8),
    faint: hex(0x6b727c),
    hover: hex(0x212428),
    side_hover: hex(0x212428),
    selected: hex(0x272e38),
    accent: hex(0x9db7df),
    accent_hover: hex(0xa6c2ec),
    on_accent: hex(0x141a24),
    button: hex(0x23262b),
    button_line: hex(0x373b42),
    button_hover: hex(0x2a2e34),
    field: hex(0x141618),
    dim: Color32::from_rgba_premultiplied(19, 21, 23, 189),
    edge: Color32::from_rgba_premultiplied(26, 26, 26, 26),
    record: hex(0xef6a5e),
};

pub fn palette(ui: &Ui) -> &'static Palette {
    if ui.visuals().dark_mode {
        &DARK
    } else {
        &LIGHT
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Weight {
    Regular,
    Medium,
    SemiBold,
}

impl Weight {
    fn family(self) -> FontFamily {
        match self {
            Self::Regular => FontFamily::Proportional,
            Self::Medium => FontFamily::Name("medium".into()),
            Self::SemiBold => FontFamily::Name("semibold".into()),
        }
    }
}

/// A style of text.
#[derive(Clone, Copy)]
pub struct Type {
    pub size: f32,
    pub weight: Weight,
}

const fn style(size: f32, weight: Weight) -> Type {
    Type { size, weight }
}

pub const BODY: Type = style(13.5, Weight::Regular);
pub const BODY_MEDIUM: Type = style(13.5, Weight::Medium);
pub const BODY_BOLD: Type = style(13.5, Weight::SemiBold);
pub const SMALL: Type = style(13.0, Weight::Regular);
pub const SMALL_MEDIUM: Type = style(13.0, Weight::Medium);
pub const STATE: Type = style(16.0, Weight::SemiBold);
pub const TITLE: Type = style(17.0, Weight::SemiBold);

/// The height of a line of body text.
pub const ROW: f32 = 20.0;

impl Type {
    pub fn font(self) -> FontId {
        FontId::new(self.size, self.weight.family())
    }

    /// Lays out text in at most `rows` rows. What doesn't fit ends in an ellipsis.
    pub fn layout(
        self,
        painter: &Painter,
        text: &str,
        color: Color32,
        width: f32,
        rows: usize,
    ) -> Arc<Galley> {
        let is_heading = self.size >= STATE.size;
        let format = TextFormat {
            font_id: self.font(),
            color,
            line_height: Some(if is_heading { 22.0 } else { ROW }),
            extra_letter_spacing: if is_heading { self.size * -0.01 } else { 0.0 },
            ..Default::default()
        };
        let mut job = LayoutJob::single_section(text.to_owned(), format);
        job.wrap = TextWrapping {
            max_width: width,
            max_rows: rows,
            break_anywhere: rows == 1,
            overflow_character: Some('…'),
        };
        painter.layout_job(job)
    }
}

/// Sets everything that egui's own parts, such as text fields and scroll bars, look at.
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::empty();
    let files: [(Weight, &str, &'static [u8]); 3] = [
        (
            Weight::Regular,
            "regular",
            include_bytes!("../fonts/WixMadeforText-Regular.ttf"),
        ),
        (
            Weight::Medium,
            "medium",
            include_bytes!("../fonts/WixMadeforText-Medium.ttf"),
        ),
        (
            Weight::SemiBold,
            "semibold",
            include_bytes!("../fonts/WixMadeforText-SemiBold.ttf"),
        ),
    ];
    for (weight, name, bytes) in files {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
        fonts.families.insert(weight.family(), vec![name.into()]);
    }
    fonts
        .families
        .insert(FontFamily::Monospace, vec!["regular".into()]);
    ctx.set_fonts(fonts);

    for (theme, palette) in [(Theme::Light, &LIGHT), (Theme::Dark, &DARK)] {
        ctx.style_mut_of(theme, |style| {
            let mut visuals = match theme {
                Theme::Light => Visuals::light(),
                Theme::Dark => Visuals::dark(),
            };
            visuals.override_text_color = Some(palette.text);
            visuals.weak_text_color = Some(palette.faint);
            visuals.panel_fill = palette.background;
            visuals.window_fill = palette.background;
            visuals.extreme_bg_color = palette.field;
            visuals.selection.bg_fill = palette.accent.gamma_multiply(0.28);
            visuals.selection.stroke = Stroke::new(1.0, palette.text);
            visuals.text_cursor.stroke = Stroke::new(1.5, palette.accent);
            // The handle of a scroll bar is painted with these.
            let widgets = &mut visuals.widgets;
            for widget in [
                &mut widgets.inactive,
                &mut widgets.hovered,
                &mut widgets.active,
            ] {
                widget.bg_fill = palette.faint;
                widget.fg_stroke.color = palette.faint;
            }
            style.visuals = visuals;
            style.spacing.item_spacing = egui::Vec2::ZERO;
            style.spacing.scroll = ScrollStyle {
                bar_width: 6.0,
                floating_width: 4.0,
                bar_outer_margin: 2.0,
                ..ScrollStyle::floating()
            };
            style.interaction.selectable_labels = false;
        });
    }
}
