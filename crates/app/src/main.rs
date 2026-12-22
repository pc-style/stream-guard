//! The PII Guard app: a window with the protected picture and the controls for it.

// Otherwise Windows opens a console next to the window.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod app_icons;
mod apps_page;
mod around;
mod guard;
mod hide_page;
mod lucide;
mod permissions_page;
mod picture;
mod recording;
mod rows;
mod settings;
mod sidebar;
mod theme;
#[cfg(target_os = "linux")]
mod theme_linux;
mod widgets;

use std::{
    error::Error,
    io::{self, Write},
    panic,
    process::{self, ExitCode},
    sync::Arc,
};

use eframe::{
    NativeOptions, Renderer,
    egui::{ThemePreference, ViewportBuilder},
};

use guard::Guard;

const NAME: &str = "PII Guard";

fn main() -> ExitCode {
    // The standard message can quote the text that was being searched.
    panic::set_hook(Box::new(|info| {
        let place = info.location().map(ToString::to_string).unwrap_or_default();
        let _ = writeln!(
            io::stderr(),
            "PII Guard has a bug at {place}. Please report it."
        );
    }));

    let result = panic::catch_unwind(run).unwrap_or_else(|_| Err("it stopped unexpectedly".into()));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            report(&format!("PII Guard can’t open its window: {e}"));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let icon = if cfg!(target_os = "macos") {
        // The app's bundle has one with the margins that the Dock expects.
        Default::default()
    } else {
        eframe::icon_data::from_png_bytes(include_bytes!("../icons/pii-guard-256.png"))?
    };
    let options = NativeOptions {
        viewport: ViewportBuilder::default()
            // Desktops on Linux find the app's entry by this.
            .with_app_id("dev.pcstyle.piiguard")
            .with_title(NAME)
            .with_icon(icon)
            .with_inner_size([1080.0, 720.0])
            .with_min_inner_size([960.0, 600.0]),
        renderer: Renderer::Glow,
        centered: true,
        ..Default::default()
    };
    let create: eframe::AppCreator<'_> = Box::new(|cc| {
        theme::install(&cc.egui_ctx);
        cc.egui_ctx.set_theme(ThemePreference::System);
        #[cfg(target_os = "linux")]
        theme_linux::follow(cc.egui_ctx.clone());
        // The keys for this change the size of everything, which nobody expects here.
        cc.egui_ctx.options_mut(|options| {
            options.zoom_with_keyboard = false;
            // The time counts from one frame to another, so on a slow computer a click would seem
            // too long to be one, and nothing would happen.
            options.input_options.max_click_duration = f64::INFINITY;
            options.input_options.max_double_click_delay = 0.5;
        });

        let guard = Arc::new(Guard::new(cc.egui_ctx.clone())?);
        let closing = guard.clone();
        // The installer asks the app to end like this, and so does a desktop that shuts down.
        ctrlc::set_handler(move || {
            closing.close();
            process::exit(0);
        })?;
        Ok(Box::new(app::App::new(cc, guard)))
    });
    eframe::run_native(NAME, options, create)?;
    Ok(())
}

/// Tells why there is no window.
#[cfg(not(windows))]
fn report(problem: &str) {
    let _ = writeln!(io::stderr(), "{problem}");
}

/// Tells why there is no window. Nobody sees the error output of a program without a console.
#[cfg(windows)]
fn report(problem: &str) {
    use windows::{
        Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
        core::HSTRING,
    };
    // SAFETY: both strings end with a zero and outlive the call.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(problem),
            &HSTRING::from(NAME),
            MB_OK | MB_ICONERROR,
        )
    };
}
