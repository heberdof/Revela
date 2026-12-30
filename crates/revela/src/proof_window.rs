//! The paper proof in the window: the choice and what comes of it (the table sent to the render thread,
//! the name in the bar under the photo, the menu's switch) and the small window where it is made. The
//! arithmetic is `proof.rs`.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use gtk4 as gtk;
use gtk4::{gio, glib};

use crate::Ui;
use crate::i18n::gettext;
use crate::proof::{self, Intent, Kind, Loaded, Output, Settings};

struct State {
    /// `prova.toml`.
    file: PathBuf,
    settings: Settings,
    /// The profile of the settings, when it could be read.
    loaded: Option<Loaded>,
    /// Why the profile cannot be used, for the window to say.
    problem: Option<String>,
}

/// What `file` remembers, with the profile read again.
fn read(file: PathBuf) -> State {
    let mut settings = Settings::load(&file);
    let (mut loaded, mut problem) = (None, None);
    if let Some(path) = settings.profile.clone() {
        match proof::load(&path) {
            Ok(l) => loaded = Some(l),
            Err(e) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                problem = Some(format!(
                    "{} {e}",
                    gettext("O perfil {nome} não pôde ser usado: a prova ficou desligada.")
                        .replace("{nome}", &name)
                ));
            }
        }
    }
    if loaded.is_none() {
        settings.on = false;
    }
    State {
        file,
        settings,
        loaded,
        problem,
    }
}

/// What the window keeps of the proof.
pub struct Proof {
    state: RefCell<State>,
    /// The name of the profile, in the bar under the photo, while the proof is on.
    pub note: gtk::Label,
    /// The small window, while it is open.
    window: RefCell<Option<Rc<Window>>>,
}

impl Proof {
    /// What `file` remembers. A profile that is gone from the disk (or is no longer fit) leaves the proof off,
    /// and the window says why.
    pub fn new(file: PathBuf) -> Proof {
        let state = read(file);
        let note = gtk::Label::new(None);
        note.add_css_class("info-foto");
        note.set_visible(false);
        note.set_ellipsize(gtk::pango::EllipsizeMode::End);
        Proof {
            state: RefCell::new(state),
            note,
            window: RefCell::new(None),
        }
    }

    /// The proof is on, with a profile.
    pub fn on(&self) -> bool {
        let s = self.state.borrow();
        s.settings.on && s.loaded.is_some()
    }

    /// The profile the export can convert to (the proof's, on or off) with the intent chosen.
    pub fn output(&self) -> Option<Output> {
        let s = self.state.borrow();
        s.loaded.clone().map(|profile| Output {
            profile,
            intent: s.settings.intent,
        })
    }

    #[cfg(test)]
    pub fn settings(&self) -> Settings {
        self.state.borrow().settings.clone()
    }
}

/// The window's actions: the small window and the switch.
pub fn add_actions(ui: &Rc<Ui>) {
    let open = gio::SimpleAction::new("proof-window", None);
    let weak = Rc::downgrade(ui);
    open.connect_activate(move |_, _| {
        if let Some(ui) = weak.upgrade() {
            open_window(&ui);
        }
    });
    ui.window.add_action(&open);
    let switch = gio::SimpleAction::new_stateful("proof", None, &false.to_variant());
    let weak = Rc::downgrade(ui);
    switch.connect_activate(move |_, _| {
        if let Some(ui) = weak.upgrade() {
            let on = !ui.proof.on();
            set_on(&ui, on);
        }
    });
    ui.window.add_action(&switch);
}

/// Sends the table (or none) to the render thread, writes the profile's name in the bar, sets the switch
/// and asks for a new picture. Called when the profile or an option changes, and once at the start.
pub fn apply(ui: &Rc<Ui>) {
    let (lut, name, loaded) = {
        let mut s = ui.proof.state.borrow_mut();
        let mut lut = None;
        if s.settings.on
            && let Some(l) = &s.loaded
        {
            match proof::table(l, &s.settings) {
                Ok(t) => lut = Some(t),
                Err(e) => {
                    s.problem = Some(e);
                    s.settings.on = false;
                }
            }
        }
        (
            lut,
            s.loaded.as_ref().map(|l| l.name.clone()).unwrap_or_default(),
            s.loaded.is_some(),
        )
    };
    let on = lut.is_some();
    ui.state.borrow().worker.set_proof(lut);
    ui.proof.note.set_visible(on);
    ui.proof.note.set_text(&if on {
        gettext("Prova de papel: {perfil}").replace("{perfil}", &name)
    } else {
        String::new()
    });
    if let Some(a) = ui
        .window
        .lookup_action("proof")
        .and_downcast::<gio::SimpleAction>()
    {
        a.set_state(&on.to_variant());
        a.set_enabled(loaded);
    }
    if let Some(w) = ui.proof.window.borrow().as_ref() {
        w.sync(ui);
    }
    crate::request(ui);
}

fn save(ui: &Rc<Ui>) {
    let s = ui.proof.state.borrow();
    let _ = s.settings.save(&s.file);
}

/// Turns the proof on or off; it needs a profile.
pub fn set_on(ui: &Rc<Ui>, on: bool) {
    {
        let mut s = ui.proof.state.borrow_mut();
        s.settings.on = on && s.loaded.is_some();
    }
    save(ui);
    apply(ui);
}

/// Makes the profile at `path` the proof's and turns the proof on; the sentence for the person when the file
/// cannot be used (the proof stays as it was).
pub fn use_profile(ui: &Rc<Ui>, path: &Path) -> Result<(), String> {
    let loaded = proof::load(path)?;
    {
        let mut s = ui.proof.state.borrow_mut();
        s.settings.choose(path);
        s.settings.on = true;
        s.loaded = Some(loaded);
        s.problem = None;
    }
    save(ui);
    apply(ui);
    Ok(())
}

/// The options the window's controls set, for the flow tests that have no pointer.
#[cfg(test)]
pub fn set_options(ui: &Rc<Ui>, intent: Intent, paper: bool, gamut: bool) {
    change(ui, |s| (s.intent, s.paper, s.gamut) = (intent, paper, gamut));
}

fn change(ui: &Rc<Ui>, f: impl FnOnce(&mut Settings)) {
    f(&mut ui.proof.state.borrow_mut().settings);
    save(ui);
    apply(ui);
}

/// The controls of the small window.
struct Window {
    dialog: gtk::Window,
    recent: gtk::DropDown,
    status: gtk::Label,
    intent: gtk::DropDown,
    paper: gtk::CheckButton,
    gamut: gtk::CheckButton,
    on: gtk::CheckButton,
    /// True while the controls are set from the code, so they do not count as the person's choices.
    quiet: Cell<bool>,
}

impl Window {
    /// Shows the proof's state in the controls.
    fn sync(&self, ui: &Rc<Ui>) {
        self.quiet.set(true);
        let s = ui.proof.state.borrow();
        let names: Vec<String> = s
            .settings
            .recent
            .iter()
            .map(|p| {
                proof::load(p).map(|l| l.name).unwrap_or_else(|_| {
                    p.file_stem()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
            })
            .collect();
        self.recent.set_model(Some(&gtk::StringList::new(
            &names.iter().map(String::as_str).collect::<Vec<_>>(),
        )));
        let current = s
            .settings
            .profile
            .as_ref()
            .and_then(|p| s.settings.recent.iter().position(|r| r == p));
        self.recent
            .set_selected(current.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32));
        self.recent.set_sensitive(!names.is_empty());
        self.status.set_text(&match (&s.loaded, &s.problem) {
            (_, Some(p)) => p.clone(),
            (Some(l), None) => format!("{} ({})", l.name, if l.kind == Kind::Cmyk { "CMYK" } else { "RGB" }),
            (None, None) => gettext("Nenhum perfil escolhido. O Revela não traz perfis: escolha o arquivo .icc ou .icm do papel e da impressora."),
        });
        self.intent.set_selected(match s.settings.intent {
            Intent::Perceptual => 0,
            Intent::Relative => 1,
        });
        self.paper.set_active(s.settings.paper);
        self.gamut.set_active(s.settings.gamut);
        self.on.set_active(s.settings.on && s.loaded.is_some());
        self.on.set_sensitive(s.loaded.is_some());
        self.quiet.set(false);
    }
}

/// The file the person picks: a profile (`.icc` or `.icm`), which must pass the checks.
fn choose_file(ui: &Rc<Ui>, parent: &gtk::Window) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&gettext("Perfis de cor ICC")));
    for ext in ["icc", "icm", "ICC", "ICM"] {
        filter.add_suffix(ext);
    }
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title(gettext("Escolher o perfil de cor"))
        .modal(true)
        .filters(&filters)
        .build();
    let ui = ui.clone();
    dialog.open(Some(parent), gio::Cancellable::NONE, move |r| {
        let Some(path) = r.ok().and_then(|f| f.path()) else {
            return;
        };
        if let Err(e) = use_profile(&ui, &path) {
            // the old profile stays; the window says why the new one was refused
            ui.proof.state.borrow_mut().problem = Some(e);
            apply(&ui);
        }
    });
}

/// Opens the small window (or brings the open one forward).
/// The proof window when it is open, for the flow's picture of it.
#[cfg(test)]
pub fn dialog(ui: &Rc<Ui>) -> Option<gtk::Window> {
    ui.proof.window.borrow().as_ref().map(|open| open.dialog.clone())
}

pub fn open_window(ui: &Rc<Ui>) {
    if let Some(open) = ui.proof.window.borrow().as_ref() {
        open.dialog.present();
        return;
    }
    let dialog = gtk::Window::builder()
        .transient_for(&ui.window)
        .title(gettext("Prova de papel"))
        .resizable(false)
        .build();
    crate::dress_dialog(&dialog, true);
    // the ring of the keyboard is for the controls: see `.exportar` in the style sheet
    dialog.add_css_class("exportar");
    let grid = gtk::Grid::builder()
        .row_spacing(10)
        .column_spacing(14)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    grid.set_focusable(false);
    let label = |text: String| {
        let l = gtk::Label::new(Some(&text));
        l.set_xalign(0.0);
        l
    };
    let recent = gtk::DropDown::from_strings(&[]);
    recent.set_hexpand(true);
    let pick = gtk::Button::with_label(&gettext("Escolher arquivo…"));
    let profile_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    profile_row.append(&recent);
    profile_row.append(&pick);
    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.set_wrap(true);
    status.set_max_width_chars(46);
    status.add_css_class("info-foto");
    let intent = gtk::DropDown::from_strings(&[&gettext("Perceptual"), &gettext("Relativa")]);
    let paper = gtk::CheckButton::with_label(&gettext("Simular o papel e a tinta"));
    let gamut = gtk::CheckButton::with_label(&gettext("Mostrar as cores fora do papel"));
    let on = gtk::CheckButton::with_label(&gettext("Prova de papel"));
    grid.attach(&label(gettext("Perfil de cor")), 0, 0, 1, 1);
    grid.attach(&profile_row, 1, 0, 1, 1);
    grid.attach(&status, 1, 1, 1, 1);
    grid.attach(&label(gettext("Encaixe das cores")), 0, 2, 1, 1);
    grid.attach(&intent, 1, 2, 1, 1);
    grid.attach(&paper, 0, 3, 2, 1);
    grid.attach(&gamut, 0, 4, 2, 1);
    grid.attach(&on, 0, 5, 2, 1);
    let close = gtk::Button::with_label(&gettext("Fechar"));
    close.set_halign(gtk::Align::End);
    grid.attach(&close, 0, 6, 2, 1);
    dialog.set_child(Some(&grid));
    let view = Rc::new(Window {
        dialog: dialog.clone(),
        recent,
        status,
        intent,
        paper,
        gamut,
        on,
        quiet: Cell::new(false),
    });
    view.sync(ui);

    let w = view.clone();
    let ui2 = ui.clone();
    view.recent.connect_selected_notify(move |d| {
        if w.quiet.get() {
            return;
        }
        let path = ui2
            .proof
            .state
            .borrow()
            .settings
            .recent
            .get(d.selected() as usize)
            .cloned();
        if let Some(path) = path
            && let Err(e) = use_profile(&ui2, &path)
        {
            ui2.proof.state.borrow_mut().problem = Some(e);
            apply(&ui2);
        }
    });
    let (w, ui2) = (view.clone(), ui.clone());
    view.intent.connect_selected_notify(move |d| {
        if !w.quiet.get() {
            change(&ui2, |s| {
                s.intent = if d.selected() == 0 {
                    Intent::Perceptual
                } else {
                    Intent::Relative
                }
            });
        }
    });
    let (w, ui2) = (view.clone(), ui.clone());
    view.paper.connect_toggled(move |c| {
        if !w.quiet.get() {
            change(&ui2, |s| s.paper = c.is_active());
        }
    });
    let (w, ui2) = (view.clone(), ui.clone());
    view.gamut.connect_toggled(move |c| {
        if !w.quiet.get() {
            change(&ui2, |s| s.gamut = c.is_active());
        }
    });
    let (w, ui2) = (view.clone(), ui.clone());
    view.on.connect_toggled(move |c| {
        if !w.quiet.get() {
            set_on(&ui2, c.is_active());
        }
    });
    let (ui2, parent) = (ui.clone(), dialog.clone());
    pick.connect_clicked(move |_| choose_file(&ui2, &parent));
    close.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| dialog.close()
    ));
    let ui2 = ui.clone();
    dialog.connect_close_request(move |_| {
        *ui2.proof.window.borrow_mut() = None;
        glib::Propagation::Proceed
    });
    *ui.proof.window.borrow_mut() = Some(view);
    dialog.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_that_is_gone_leaves_the_proof_off_and_says_why() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("prova.toml");
        Settings {
            profile: Some(d.path().join("sumiu.icc")),
            on: true,
            ..Default::default()
        }
        .save(&file)
        .unwrap();
        let s = read(file.clone());
        assert!(!s.settings.on && s.loaded.is_none());
        assert!(
            s.problem.as_deref().is_some_and(|p| p.contains("sumiu.icc")),
            "{:?}",
            s.problem
        );
        // a profile that is there opens on, as it was left
        let icc = d.path().join("papel.icc");
        std::fs::write(&icc, crate::proof::tests::paper_profile()).unwrap();
        Settings {
            profile: Some(icc),
            on: true,
            ..Default::default()
        }
        .save(&file)
        .unwrap();
        let s = read(file);
        assert!(s.settings.on && s.loaded.is_some() && s.problem.is_none());
    }
}
