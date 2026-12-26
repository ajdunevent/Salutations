//! Starting at login. Running with the window closed is the background
//! process's; it follows the setting from the settings file.
//!
//! The Background portal writes the autostart entry, which runs
//! Salutations with `--background` to start it without a window.

use gtk::prelude::*;
use gtk::{gio, glib};
use salutations_core::Settings;

/// Starts without showing the window.
pub const FLAG: &str = "--background";

/// Writes or removes the autostart entry; called when either switch
/// changes, since the portal may ask the user.
pub fn apply_autostart() {
    let settings = Settings::get();
    request_portal(settings.run_in_background && settings.autostart);
}

/// Asks the Background portal for autostart; the user may be asked once.
fn request_portal(autostart: bool) {
    glib::spawn_future_local(async move {
        let Ok(bus) = gio::bus_get_future(gio::BusType::Session).await else { return };
        let options = glib::VariantDict::new(None);
        options.insert_value("reason", &"Check for new mail with the window closed".to_variant());
        options.insert_value("autostart", &autostart.to_variant());
        options.insert_value("commandline", &vec!["salutations".to_string(), FLAG.to_string()].to_variant());
        let result = bus
            .call_future(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.Background",
                "RequestBackground",
                Some(&glib::Variant::tuple_from_iter(["".to_variant(), options.end()])),
                None,
                gio::DBusCallFlags::NONE,
                -1,
            )
            .await;
        if let Err(e) = result {
            glib::g_warning!("salutations", "Background portal: {}", e);
        }
    });
}
