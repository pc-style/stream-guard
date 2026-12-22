//! Follows the desktop's choice of light or dark. The window toolkit only knows it on Windows and
//! macOS. Linux desktops tell it through the settings portal.

use std::thread;

use eframe::egui;
use zbus::{
    blocking, proxy,
    zvariant::{OwnedValue, Value},
};

const NAMESPACE: &str = "org.freedesktop.appearance";
const KEY: &str = "color-scheme";

/// What the setting is when the user prefers dark. The others are no preference and light.
const DARK: u32 = 1;

#[proxy(
    interface = "org.freedesktop.portal.Settings",
    default_service = "org.freedesktop.portal.Desktop",
    default_path = "/org/freedesktop/portal/desktop",
    gen_async = false
)]
trait Portal {
    /// Older portals only have this one. It wraps the value once more.
    fn read(&self, namespace: &str, key: &str) -> zbus::Result<OwnedValue>;

    #[zbus(signal)]
    fn setting_changed(&self, namespace: &str, key: &str, value: OwnedValue) -> zbus::Result<()>;
}

/// Stays light on desktops without the portal.
pub fn follow(ctx: egui::Context) {
    ctx.set_theme(egui::Theme::Light);
    let follow = move || -> zbus::Result<()> {
        let bus = blocking::Connection::session()?;
        let portal = PortalProxy::new(&bus)?;
        // Before asking, so that a change right after the answer can't be missed.
        let changes = portal.receive_setting_changed()?;
        apply(&ctx, &portal.read(NAMESPACE, KEY)?.into());
        for change in changes {
            let change = change.args()?;
            if change.namespace == NAMESPACE && change.key == KEY {
                apply(&ctx, &change.value.clone().into());
            }
        }
        Ok(())
    };
    // Without an answer it stays light.
    let _ = thread::Builder::new().name("theme".into()).spawn(follow);
}

fn apply(ctx: &egui::Context, value: &Value<'_>) {
    let value = match value {
        Value::Value(inner) => inner,
        value => value,
    };
    let is_dark = value.downcast_ref::<u32>() == Ok(DARK);
    ctx.set_theme(if is_dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    ctx.request_repaint();
}
