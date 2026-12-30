//! Puts the look of [`crate::look`] on the windows and follows the settings of KoemaOS (the theme and
//! the accessibility options, in the folder `koema` of the configuration) and the desktop's own light
//! and dark as they change with the windows open. The way Onda does it, kept to what Revela needs: one
//! sheet for the whole display, and the classes of each window.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use gtk::{gio, glib, prelude::*};
use gtk4 as gtk;

use crate::look::{self, Look};

thread_local! {
    static PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    static CURRENT: Cell<Option<Look>> = const { Cell::new(None) };
    /// The size of the text on GTK's settings was put there by us, and hides the desktop's.
    static DPI_IS_OURS: Cell<bool> = const { Cell::new(false) };
    /// The look is being taken in: what changes on GTK's settings meanwhile is our own doing.
    static APPLYING: Cell<bool> = const { Cell::new(false) };
}

/// The folder of KoemaOS's own settings, which Revela only reads.
fn koema_dir() -> PathBuf {
    // In a Flatpak the config folder is the app's own; the computer's ~/.config/koema is shown read-only
    // (xdg-config/koema in its finish-args).
    // shortcut: a computer with its own XDG_CONFIG_HOME is not followed here; read the Flatpak's
    // host-config variable if anyone uses one.
    if std::env::var_os("FLATPAK_ID").is_some() {
        return glib::home_dir().join(".config").join("koema");
    }
    glib::user_config_dir().join("koema")
}

/// Whether the desktop prefers the dark look, for where there is no KoemaOS to say.
fn desktop_is_dark() -> bool {
    gtk::Settings::default()
        .is_some_and(|s| s.gtk_interface_color_scheme() == gtk::InterfaceColorScheme::Dark)
}

/// The look the settings ask for now (the desktop's light and dark where there are none).
pub fn current_look() -> Look {
    look::read(&koema_dir(), desktop_is_dark())
}

/// Loads the sheet on the display and follows the settings from here on. Once, at start-up.
pub fn start() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let provider = gtk::CssProvider::new();
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    PROVIDER.set(Some(provider));
    apply(&current_look());
    if let Some(settings) = gtk::Settings::default() {
        // not at once: [`apply`] sets these two and says them again, and GTK never comes out of that while it is still
        // telling of the change; what comes of it is not another change
        let changed = || {
            if !APPLYING.get() {
                glib::idle_add_local_once(|| apply(&current_look()));
            }
        };
        settings.connect_gtk_interface_color_scheme_notify(move |_| changed());
        settings.connect_gtk_xft_dpi_notify(move |_| changed());
    }
    if let Ok(monitor) = gio::File::for_path(koema_dir())
        .monitor_directory(gio::FileMonitorFlags::NONE, None::<&gio::Cancellable>)
    {
        monitor.connect_changed(|_, _, _, _| apply(&current_look()));
        // lives as long as the program
        std::mem::forget(monitor);
    }
}

/// Takes the look in: the sheet, the classes of the windows, light or dark, the size of the text and
/// whether anything animates.
fn apply(look: &Look) {
    if APPLYING.replace(true) {
        return;
    }
    let mut look = *look;
    // before the sheet, which takes the size from it
    if let Some(settings) = gtk::Settings::default() {
        if look.text_of_desktop {
            if DPI_IS_OURS.replace(false) {
                settings.reset_property("gtk-xft-dpi");
            }
            look.text_scale = scale_of(settings.gtk_xft_dpi());
        } else {
            DPI_IS_OURS.set(true);
            let dpi = (NORMAL_DPI * look.text_scale).round() as i32;
            if settings.gtk_xft_dpi() != dpi {
                settings.set_gtk_xft_dpi(dpi);
            }
        }
    }
    let look = &look;
    CURRENT.set(Some(*look));
    PROVIDER.with_borrow(|p| {
        if let Some(p) = p {
            p.load_from_string(&(look::css(look) + &crate::cores::css()));
        }
    });
    for window in gtk::Window::list_toplevels() {
        if window.has_css_class("revela") {
            dress(&window);
        }
    }
    if let Some(settings) = gtk::Settings::default() {
        let scheme = if look.dark {
            gtk::InterfaceColorScheme::Dark
        } else {
            gtk::InterfaceColorScheme::Light
        };
        // setting it again, even to the same value, tells whoever follows it, who applies the look
        // again: only a change is set
        if settings.gtk_interface_color_scheme() != scheme {
            settings.set_gtk_interface_color_scheme(scheme);
        }
        // the frame is all ours: a theme installed on the system draws its own controls under our
        // sheet (thick slider tracks, a dark variant over the light look), so GTK's own theme is used
        if settings.gtk_theme_name().as_deref() != Some("Default") {
            settings.set_gtk_theme_name(Some("Default"));
        }
        settings.set_gtk_enable_animations(look.animates());
        // said after the sheet, even when it is the same: a text that was hidden when the sheet changed keeps its old
        // size until then
        settings.notify("gtk-xft-dpi");
    }
    APPLYING.set(false);
}

/// The text's size at 100%, as `gtk-xft-dpi` counts it: 96 dots per inch, in 1024ths.
const NORMAL_DPI: f64 = 96.0 * 1024.0;

/// How many times larger than usual the desktop asks the text to be. Nothing said is the usual size; the limits
/// are those of GNOME's own `text-scaling-factor`.
fn scale_of(dpi: i32) -> f64 {
    if dpi <= 0 {
        1.0
    } else {
        (f64::from(dpi) / NORMAL_DPI).clamp(0.5, 3.0)
    }
}

/// The classes of the look on a window (a dialog too, when it is made).
pub fn dress(window: &impl IsA<gtk::Widget>) {
    let Some(look) = CURRENT.get() else { return };
    for class in ["escuro", "claro"] {
        window.remove_css_class(class);
    }
    for class in look::classes(&look) {
        window.add_css_class(class);
    }
}

/// The buttons of the window as the system lays them out, without the program's icon: the name of the
/// program is in the bar already.
pub fn window_buttons() -> Option<String> {
    gtk::Settings::default()
        .and_then(|s| s.gtk_decoration_layout())
        .map(|l| without_icon(&l))
}

fn without_icon(layout: &str) -> String {
    layout
        .split(':')
        .map(|side| {
            side.split(',')
                .filter(|b| b.trim() != "icon")
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_leaves_the_layout_and_the_buttons_stay_where_they_are() {
        assert_eq!(
            without_icon("icon:minimize,maximize,close"),
            ":minimize,maximize,close"
        );
        assert_eq!(without_icon("close,icon:"), "close:");
        assert_eq!(without_icon("menu:close"), "menu:close");
    }
}
