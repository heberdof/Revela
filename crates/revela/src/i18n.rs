//! The words on the screen: written in Brazilian Portuguese in the code and translated through
//! gettext, with Revela's own domain (`po/en.po` and `po/es.po`).

pub use gettextrs::{gettext, ngettext, pgettext};

pub const DOMAIN: &str = "revela";

/// Starts the translations: the language is the session's, the compiled catalogues are under
/// `REVELA_LOCALEDIR`, else the system's.
pub fn init() {
    use gettextrs::{LocaleCategory, bind_textdomain_codeset, bindtextdomain, setlocale, textdomain};
    let dir = std::env::var_os("REVELA_LOCALEDIR")
        .map_or_else(|| "/usr/share/locale".into(), std::path::PathBuf::from);
    // SAFETY: called once at the start, before any thread reads the locale.
    unsafe { setlocale(LocaleCategory::LcAll, "") };
    let _ = bindtextdomain(DOMAIN, dir);
    let _ = bind_textdomain_codeset(DOMAIN, "UTF-8");
    let _ = textdomain(DOMAIN);
}
