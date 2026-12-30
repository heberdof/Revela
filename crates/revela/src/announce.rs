//! What the screen reader is told without the person going to look for it.

use gtk::glib::translate::{ToGlibPtr, from_glib_full};
use gtk::prelude::*;
use gtk4 as gtk;

/// Has the screen reader say `text`, where there is one to say it. GTK's own `announce` is not to be called without this.
///
/// With no accessibility bus GTK gives each widget the context of its own tests, which has no function to announce with,
/// and GTK 4.24 calls it all the same: the program ends there. Only the context that talks to the bus is asked to.
pub fn announce(from: &impl IsA<gtk::Accessible>, text: &str, priority: gtk::AccessibleAnnouncementPriority) {
    if context(from).is_some_and(|c| c.type_().name() == "GtkAtSpiContext") {
        from.announce(text, priority);
    }
}

/// What GTK tells the screen reader of the widget through. Not `at_context()` of the bindings, which takes it for granted:
/// with `GTK_A11Y=none` there is none.
fn context(of: &impl IsA<gtk::Accessible>) -> Option<gtk::ATContext> {
    unsafe {
        from_glib_full(gtk::ffi::gtk_accessible_get_at_context(
            of.as_ref().to_glib_none().0,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// Run by the test below, in an environment of its own.
    #[test]
    #[ignore = "it opens a window: run by a_window_that_nobody_listens_to_stays"]
    fn a_window_that_announces() {
        gtk::init().unwrap();
        let window = gtk::Window::new();
        window.present();
        let end = Instant::now() + Duration::from_secs(1);
        while Instant::now() < end {
            gtk::glib::MainContext::default().iteration(false);
        }
        assert!(window.is_mapped());
        println!("CONTEXT {:?}", context(&window).map(|c| c.type_().name()));
        announce(
            &window,
            "said to nobody",
            gtk::AccessibleAnnouncementPriority::High,
        );
        println!("STAYED");
    }

    #[test]
    fn a_window_that_nobody_listens_to_stays() {
        // a display of its own, in memory; the path of its socket must be short (108 characters at most)
        let own = std::path::PathBuf::from(format!("/tmp/ra.{}", std::process::id()));
        std::fs::create_dir(&own).unwrap();
        let clean = |program: &std::ffi::OsStr| {
            let mut c = Command::new(program);
            c.env_clear()
                .env("PATH", "/usr/bin")
                .env("HOME", &own)
                .env("XDG_RUNTIME_DIR", &own);
            c
        };
        let server = clean("gtk4-broadwayd".as_ref())
            .arg(format!("--unixsocket={}", own.join("http").display()))
            .arg(":7")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut server) = server else {
            let _ = std::fs::remove_dir_all(&own);
            println!("SKIPPED: it needs gtk4-broadwayd, which comes with GTK");
            return;
        };
        let end = Instant::now() + Duration::from_secs(20);
        while !own.join("broadway8.socket").exists() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut went = vec![];
        // with no bus to be found, with accessibility turned off, and with the kind GTK may be made without
        for a11y in [None, Some("none"), Some("accesskit")] {
            let mut c = clean(std::env::current_exe().unwrap().as_os_str());
            c.args([
                "--ignored",
                "--exact",
                "announce::tests::a_window_that_announces",
                "--nocapture",
            ])
            .env("GDK_BACKEND", "broadway")
            .env("BROADWAY_DISPLAY", ":7")
            .env("GSK_RENDERER", "cairo")
            .env("GDK_DEBUG", "no-portals")
            .env("GSETTINGS_BACKEND", "memory")
            .env("DBUS_SESSION_BUS_ADDRESS", "disabled:");
            a11y.map(|v| c.env("GTK_A11Y", v));
            let o = c.output().unwrap();
            let said = String::from_utf8_lossy(&o.stdout).into_owned();
            println!(
                "{a11y:?}: {}\n{said}{}",
                o.status,
                String::from_utf8_lossy(&o.stderr)
            );
            went.push((a11y, o.status.success() && said.contains("STAYED"), said));
        }
        let _ = server.kill();
        let _ = server.wait();
        let _ = std::fs::remove_dir_all(&own);
        for (a11y, stayed, _) in &went {
            assert!(stayed, "GTK_A11Y {a11y:?}: the window did not stay");
        }
        // it is the context that cannot announce which was tried
        assert!(went[0].2.contains("GtkTestATContext"), "{}", went[0].2);
    }
}
