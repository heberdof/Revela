//! The command palette: Ctrl+K opens a search box over the top of the window. What it finds is read from
//! the window as it is (its actions and their keys, the looks, the presets, the sections and controls of
//! the panel), so a new action shows up by itself; typing narrows the list, Enter runs the first line.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::{gio, glib, prelude::*};
use gtk4 as gtk;
use serde::{Deserialize, Serialize};

use crate::i18n::gettext;
use crate::{Ui, library, simple};

/// How many of the last uses are kept: our own design, enough for what a person does in a sitting.
const RECENTS: usize = 10;

/// One line of the palette.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// What [`run`] takes: `action:`, `look:`, `preset:` or `panel:`, then the thing's own name.
    pub id: String,
    /// In the person's language.
    pub name: String,
    /// Other words that find it (what a section holds, the family of a look).
    pub keywords: String,
    /// What kind of thing it is, or the section it belongs to.
    pub group: String,
    /// The key that does the same, as it reads on a button; empty when there is none.
    pub shortcut: String,
}

/// The text as the search reads it: lower case, without accents (the Latin letters of Portuguese,
/// Spanish and English; shortcut: other scripts are only lower-cased, add their marks if Revela is ever
/// translated to a language that has them).
pub fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

/// How well one word of the query fits an entry: 0 the name starts with it, 1 a word of the name does,
/// 2 it is somewhere in the name, 3 it is only in the keywords; `None` when it is nowhere.
fn fit(word: &str, name: &str, keywords: &str) -> Option<u8> {
    if name.starts_with(word) {
        Some(0)
    } else if name
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with(word))
    {
        Some(1)
    } else if name.contains(word) {
        Some(2)
    } else if keywords.contains(word) {
        Some(3)
    } else {
        None
    }
}

/// The entries that answer `query`, as places in `entries`, best first: every word of the query must be
/// found (without accents, as a piece of a word); the closer to the start of the name the better; what was
/// used last comes first among equals; the order of the list decides the rest. An empty query is the whole
/// list with the last used on top.
pub fn search(entries: &[Entry], query: &str, recents: &[String]) -> Vec<usize> {
    let words: Vec<String> = fold(query).split_whitespace().map(str::to_owned).collect();
    let recent = |e: &Entry| recents.iter().position(|r| *r == e.id).unwrap_or(usize::MAX);
    let mut found: Vec<(u8, usize, usize)> = entries
        .iter()
        .enumerate()
        .filter_map(|(at, e)| {
            let (name, keywords) = (fold(&e.name), fold(&e.keywords));
            let worst = words
                .iter()
                .map(|w| fit(w, &name, &keywords))
                .collect::<Option<Vec<_>>>()?
                .into_iter()
                .max()
                .unwrap_or(0);
            Some((worst, recent(e), at))
        })
        .collect();
    found.sort_unstable();
    found.into_iter().map(|(_, _, at)| at).collect()
}

/// `recents` with `id` put first, the others after it in order, no more than [`RECENTS`].
pub fn pushed(recents: &[String], id: &str) -> Vec<String> {
    std::iter::once(id.to_owned())
        .chain(recents.iter().filter(|r| *r != id).cloned())
        .take(RECENTS)
        .collect()
}

#[derive(Serialize, Deserialize, Default)]
struct Config {
    #[serde(default)]
    recent: Vec<String>,
}

/// What was used last, newest first; nothing when there is no file or it is broken.
pub fn load_recents(file: &Path) -> Vec<String> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| toml::from_str::<Config>(&t).ok())
        .unwrap_or_default()
        .recent
}

fn save_recents(file: &Path, recent: &[String]) -> std::io::Result<()> {
    library::write_whole(
        file,
        toml::to_string(&Config {
            recent: recent.to_vec(),
        })
        .expect("a list of words serialises")
        .as_bytes(),
    )
}

type Lister = Box<dyn Fn() -> Vec<Entry>>;
type Runner = Box<dyn Fn(&str)>;

/// The palette's box, over the window; what it lists and does is the window's (see [`wire`]).
pub struct Palette {
    pub root: gtk::Box,
    entry: gtk::SearchEntry,
    list: gtk::ListBox,
    scroll: gtk::ScrolledWindow,
    entries: RefCell<Vec<Entry>>,
    /// The places in `entries` the list shows, in its order.
    shown: RefCell<Vec<usize>>,
    recents: RefCell<Vec<String>>,
    file: PathBuf,
    list_now: RefCell<Option<Lister>>,
    run: RefCell<Option<Runner>>,
}

impl Palette {
    /// `file` is where the last uses are kept.
    pub fn new(file: PathBuf) -> Rc<Palette> {
        let entry = gtk::SearchEntry::new();
        entry.set_placeholder_text(Some(&gettext(
            "Buscar um comando, look, predefinição ou controle…",
        )));
        // with large letters the box asks for the room that its hint takes; with the usual ones that is less than it has
        // (our own design)
        entry.set_max_width_chars(46);
        entry.update_property(&[gtk::accessible::Property::Label(&gettext("Paleta de comandos"))]);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_activate_on_single_click(true);
        // the focus stays in the box: the keys that walk the list are the box's own
        list.set_focusable(false);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(360)
            .child(&list)
            .build();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("paleta");
        root.set_halign(gtk::Align::Center);
        root.set_valign(gtk::Align::Start);
        root.set_width_request(520);
        root.append(&entry);
        root.append(&scroll);
        root.set_visible(false);
        let p = Rc::new(Palette {
            root,
            entry,
            list,
            scroll,
            entries: RefCell::new(vec![]),
            shown: RefCell::new(vec![]),
            recents: RefCell::new(load_recents(&file)),
            file,
            list_now: RefCell::new(None),
            run: RefCell::new(None),
        });

        let weak = Rc::downgrade(&p);
        p.entry.connect_search_changed(move |_| {
            if let Some(p) = weak.upgrade() {
                p.refill();
            }
        });
        let weak = Rc::downgrade(&p);
        p.entry.connect_activate(move |_| {
            if let Some(p) = weak.upgrade() {
                p.activate();
            }
        });
        let weak = Rc::downgrade(&p);
        p.list.connect_row_activated(move |_, row| {
            if let Some(p) = weak.upgrade() {
                p.run_at(row.index() as usize);
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&p);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(p) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            match key {
                gtk::gdk::Key::Escape => p.close(),
                gtk::gdk::Key::Down => p.go(1),
                gtk::gdk::Key::Up => p.go(-1),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        p.entry.add_controller(keys);
        // clicking elsewhere closes it
        let focus = gtk::EventControllerFocus::new();
        let weak = Rc::downgrade(&p);
        focus.connect_leave(move |_| {
            if let Some(p) = weak.upgrade() {
                // after the click that left is handled: the row a click lands on must still run
                glib::idle_add_local_once(move || {
                    if p.entry.has_focus() || p.entry.is_focus() {
                        return;
                    }
                    p.close();
                });
            }
        });
        p.entry.add_controller(focus);
        p
    }

    /// What the palette lists (read when it opens) and what it does with a line.
    pub fn hooks(&self, list_now: impl Fn() -> Vec<Entry> + 'static, run: impl Fn(&str) + 'static) {
        *self.list_now.borrow_mut() = Some(Box::new(list_now));
        *self.run.borrow_mut() = Some(Box::new(run));
    }

    pub fn is_open(&self) -> bool {
        self.root.is_visible()
    }

    /// Opens it on an empty search, or closes it when it is open.
    pub fn toggle(&self) {
        if self.is_open() {
            self.close();
            return;
        }
        *self.entries.borrow_mut() = self.list_now.borrow().as_ref().map(|f| f()).unwrap_or_default();
        self.entry.set_text("");
        self.root.set_visible(true);
        self.refill();
        self.entry.grab_focus();
    }

    pub fn close(&self) {
        if self.root.is_visible() {
            self.root.set_visible(false);
            self.entry.set_text("");
        }
    }

    /// Types `text` in the box, as the person would.
    #[cfg(test)]
    pub fn set_query(&self, text: &str) {
        self.entry.set_text(text);
        self.refill();
    }

    /// The names the list shows, in its order.
    #[cfg(test)]
    pub fn names(&self) -> Vec<String> {
        let entries = self.entries.borrow();
        self.shown
            .borrow()
            .iter()
            .map(|&at| entries[at].name.clone())
            .collect()
    }

    /// The ids the list shows, in its order.
    #[cfg(test)]
    pub fn ids(&self) -> Vec<String> {
        let entries = self.entries.borrow();
        self.shown
            .borrow()
            .iter()
            .map(|&at| entries[at].id.clone())
            .collect()
    }

    fn refill(&self) {
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        let entries = self.entries.borrow();
        let found = search(&entries, self.entry.text().as_str(), &self.recents.borrow());
        for &at in &found {
            let e = &entries[at];
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            let name = gtk::Label::new(Some(&e.name));
            name.set_xalign(0.0);
            name.set_hexpand(true);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            line.append(&name);
            for text in [&e.group, &e.shortcut] {
                if !text.is_empty() {
                    let l = gtk::Label::new(Some(text));
                    l.add_css_class("pouco");
                    line.append(&l);
                }
            }
            self.list.append(&line);
        }
        // a click on a line must not take the focus from the box, or the box would close before it runs
        for at in 0..found.len() as i32 {
            if let Some(row) = self.list.row_at_index(at) {
                row.set_focusable(false);
            }
        }
        *self.shown.borrow_mut() = found;
        if let Some(first) = self.list.row_at_index(0) {
            self.list.select_row(Some(&first));
        }
    }

    /// Walks the selection `by` lines, stopping at the ends, and keeps it in view.
    fn go(&self, by: i32) {
        let now = self.list.selected_row().map_or(-1, |r| r.index());
        let to = (now + by).clamp(0, (self.shown.borrow().len() as i32 - 1).max(0));
        let Some(row) = self.list.row_at_index(to) else {
            return;
        };
        self.list.select_row(Some(&row));
        if let Some(b) = row.compute_bounds(&self.list) {
            let adj = self.scroll.vadjustment();
            let (top, bottom) = (f64::from(b.y()), f64::from(b.y() + b.height()));
            if top < adj.value() {
                adj.set_value(top);
            } else if bottom > adj.value() + adj.page_size() {
                adj.set_value(bottom - adj.page_size());
            }
        }
    }

    /// Runs the selected line (Enter).
    pub fn activate(&self) {
        if let Some(row) = self.list.selected_row() {
            self.run_at(row.index() as usize);
        }
    }

    fn run_at(&self, at: usize) {
        let Some(id) = self
            .shown
            .borrow()
            .get(at)
            .map(|&e| self.entries.borrow()[e].id.clone())
        else {
            return;
        };
        let recent = pushed(&self.recents.borrow(), &id);
        // shortcut: a failed write only loses the memory of what was used, so it is not told.
        let _ = save_recents(&self.file, &recent);
        *self.recents.borrow_mut() = recent;
        self.close();
        if let Some(f) = &*self.run.borrow() {
            f(&id);
        }
    }
}

/// The actions the window has, in the order the palette lists them: name, text, and the key that is not an
/// accelerator (the window reads its keys itself). An action of the window that is not here is listed
/// by its own name, so a new one is found at once and only waits for its words.
fn action_words() -> Vec<(&'static str, String, String)> {
    vec![
        ("open", gettext("Abrir foto"), "".into()),
        ("export", gettext("Exportar"), "".into()),
        ("undo", gettext("Desfazer"), "".into()),
        ("redo", gettext("Refazer"), "".into()),
        ("copy-edits", gettext("Copiar ajustes…"), "".into()),
        ("paste-edits", gettext("Colar ajustes"), "".into()),
        ("save-preset", gettext("Guardar como predefinição…"), "".into()),
        ("crop", gettext("Recortar e endireitar"), "R".into()),
        ("zoom-toggle", gettext("Mover e ampliar"), "Z".into()),
        ("zoom-in", gettext("Ampliar"), "".into()),
        ("zoom-out", gettext("Reduzir"), "".into()),
        ("zoom-fit", gettext("Ajustar à janela"), "".into()),
        ("zoom-100", gettext("Tamanho real"), "".into()),
        ("split", gettext("Vista dividida"), "Y".into()),
        ("compare", gettext("Antes e depois"), gettext("Espaço")),
        ("clipping", gettext("Aviso de clipping"), "J".into()),
        ("waveform", gettext("Forma de onda"), "W".into()),
        ("masks", gettext("Máscaras"), "M".into()),
        ("healing", gettext("Corretivo"), "Q".into()),
        (
            "mask-linear",
            gettext("Nova máscara: Gradiente linear"),
            "".into(),
        ),
        ("mask-radial", gettext("Nova máscara: Radial"), "".into()),
        ("mask-brush", gettext("Nova máscara: Pincel"), "".into()),
        ("mask-sky", gettext("Nova máscara: Céu"), "".into()),
        ("mask-person", gettext("Nova máscara: Pessoa"), "".into()),
        ("mask-subject", gettext("Nova máscara: Assunto"), "".into()),
        (
            "upright-level",
            gettext("Perspectiva automática: Nível"),
            "".into(),
        ),
        (
            "upright-vertical",
            gettext("Perspectiva automática: Vertical"),
            "".into(),
        ),
        (
            "upright-full",
            gettext("Perspectiva automática: Completa"),
            "".into(),
        ),
        ("view-library", gettext("Biblioteca"), "G".into()),
        ("view-develop", gettext("Revelar"), "".into()),
        ("mode-simple", gettext("Simples"), "".into()),
        ("mode-pro", gettext("Pro"), "".into()),
        ("cull", gettext("Cull"), "C".into()),
        ("compare-many", gettext("Compare"), "Shift C".into()),
        ("survey", gettext("Survey"), "N".into()),
        ("proof-window", gettext("Prova de papel…"), "".into()),
        ("proof", gettext("Prova de papel"), "".into()),
        ("subject-mask", gettext("Máscara Assunto"), "".into()),
        ("about", gettext("Sobre o Revela"), "".into()),
    ]
}

/// What an action needs to be of use now: false hides it.
fn fits_now(ui: &Rc<Ui>, name: &str) -> bool {
    let (in_library, photo) = (crate::in_library(ui), ui.state.borrow().photo.is_some());
    match name {
        "palette" => false,
        "view-library" => !in_library,
        "view-develop" => in_library && photo,
        "mode-simple" => !in_library && ui.mode.get() == simple::Mode::Pro,
        "mode-pro" => !in_library && ui.mode.get() == simple::Mode::Simple,
        "survey" => in_library,
        "mask-subject" => photo && !in_library && ui.masks.subject.get(),
        "export" | "copy-edits" | "paste-edits" | "save-preset" | "cull" | "compare-many" => {
            in_library || photo
        }
        "undo" | "redo" | "zoom-in" | "zoom-out" | "zoom-fit" | "zoom-100" | "zoom-toggle" | "crop"
        | "split" | "compare" | "clipping" | "waveform" | "proof" | "masks" | "healing" | "mask-linear"
        | "mask-radial" | "mask-brush" | "mask-sky" | "mask-person" | "upright-level"
        | "upright-vertical" | "upright-full" => photo && !in_library,
        _ => true,
    }
}

/// The key of an action as it reads on a button: its accelerator when it has one, else the key the window
/// reads by itself.
fn shortcut_of(ui: &Rc<Ui>, name: &str, own: &str) -> String {
    let accel = ui
        .window
        .application()
        .and_then(|a| a.accels_for_action(&format!("win.{name}")).first().cloned());
    match accel.and_then(|a| gtk::accelerator_parse(&a)) {
        Some((key, mods)) => gtk::accelerator_get_label(key, mods).to_string(),
        None => own.to_owned(),
    }
}

/// Everything the palette can do right now, in the order it lists them.
pub fn entries(ui: &Rc<Ui>) -> Vec<Entry> {
    let mut out = vec![];
    let words = action_words();
    let mut names: Vec<String> = ui.window.list_actions().iter().map(|n| n.to_string()).collect();
    names.sort_by_key(|n| words.iter().position(|(w, _, _)| w == n).unwrap_or(usize::MAX));
    for name in names {
        if !ui.window.is_action_enabled(&name) || !fits_now(ui, &name) {
            continue;
        }
        let (text, own) = words
            .iter()
            .find(|(w, _, _)| *w == name)
            .map_or((name.clone(), String::new()), |(_, t, k)| (t.clone(), k.clone()));
        out.push(Entry {
            id: format!("action:{name}"),
            name: text,
            keywords: String::new(),
            group: String::new(),
            shortcut: shortcut_of(ui, &name, &own),
        });
    }
    let on_photo = !crate::in_library(ui) && ui.state.borrow().photo.is_some();
    if !on_photo {
        return out;
    }
    for l in revela_ajustes::looks() {
        let family = revela_ajustes::FAMILIES
            .iter()
            .find(|(id, _)| *id == l.family)
            .map(|(_, n)| gettext(*n))
            .unwrap_or_default();
        out.push(Entry {
            id: format!("look:{}", l.id),
            name: gettext(&l.name),
            keywords: family,
            group: gettext("Look"),
            shortcut: String::new(),
        });
    }
    for (path, p) in ui.presets.borrow().iter() {
        if let Some(file) = path.file_name() {
            out.push(Entry {
                id: format!("preset:{}", file.to_string_lossy()),
                name: p.name.clone(),
                keywords: String::new(),
                group: gettext("Predefinição"),
                shortcut: String::new(),
            });
        }
    }
    for t in &ui.targets {
        out.push(Entry {
            id: format!("panel:{}", t.id),
            name: t.name.clone(),
            keywords: t.keywords.clone(),
            group: if t.name == t.section {
                gettext("Seção")
            } else {
                t.section.clone()
            },
            shortcut: String::new(),
        });
    }
    out
}

/// Does what a line of the palette says.
pub fn run(ui: &Rc<Ui>, id: &str) {
    let Some((kind, rest)) = id.split_once(':') else {
        return;
    };
    match kind {
        "action" => gio::prelude::ActionGroupExt::activate_action(&ui.window, rest, None),
        "look" => crate::pick_look(ui, Some(rest.to_owned()), false),
        "preset" => {
            let at = ui
                .presets
                .borrow()
                .iter()
                .position(|(p, _)| p.file_name().is_some_and(|n| n.to_string_lossy() == rest));
            if let Some(at) = at {
                crate::copy::apply_preset(ui, at);
            }
        }
        "panel" => reveal(ui, rest),
        _ => {}
    }
}

/// Opens the panel's section `id` names (and the control, when it names one), brings it into view, and
/// leaves the focus on the control. The Simple mode has no panel: it goes to the Pro first.
fn reveal(ui: &Rc<Ui>, id: &str) {
    let Some(t) = ui.targets.iter().find(|t| t.id == id) else {
        return;
    };
    if ui.state.borrow().cropping.is_some() {
        crate::end_crop(ui, true);
    }
    if ui.mode.get() == simple::Mode::Simple {
        crate::set_mode(ui, simple::Mode::Pro);
    }
    ui.crop.tabs.set_visible_child_name("revelar");
    t.expander.set_expanded(true);
    let widget = t.widget.clone();
    // once the layout has the section open (and, after the Simple mode, the panel shown)
    glib::timeout_add_local_once(Duration::from_millis(80), move || {
        scroll_to(&widget);
        if widget.is::<gtk::Scale>() {
            widget.grab_focus();
        }
    });
}

/// Scrolls the panel so `widget` is near its top.
pub fn scroll_to(widget: &gtk::Widget) {
    let Some(sw) = widget
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
    else {
        return;
    };
    let Some(inner) = sw
        .child()
        .and_then(|c| c.downcast::<gtk::Viewport>().ok())
        .and_then(|v| v.child())
    else {
        return;
    };
    let Some(at) = widget.compute_point(&inner, &gtk::graphene::Point::zero()) else {
        return;
    };
    let adj = sw.vadjustment();
    adj.set_value((f64::from(at.y()) - 12.0).clamp(0.0, (adj.upper() - adj.page_size()).max(0.0)));
}

/// A section or a control of the panel the palette can take the person to.
pub struct Target {
    /// Its place in the list of the window's targets.
    pub id: String,
    pub name: String,
    pub keywords: String,
    pub section: String,
    pub expander: gtk::Expander,
    pub widget: gtk::Widget,
}

/// The palette's accelerator and action, and what it lists and does.
pub fn wire(ui: &Rc<Ui>) {
    let a = gio::SimpleAction::new("palette", None);
    let weak = Rc::downgrade(ui);
    a.connect_activate(move |_, _| {
        if let Some(ui) = weak.upgrade() {
            ui.palette.toggle();
        }
    });
    ui.window.add_action(&a);
    let (w1, w2) = (Rc::downgrade(ui), Rc::downgrade(ui));
    ui.palette.hooks(
        move || w1.upgrade().map(|ui| entries(&ui)).unwrap_or_default(),
        move |id| {
            if let Some(ui) = w2.upgrade() {
                run(&ui, id);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(id: &str, name: &str, keywords: &str) -> Entry {
        Entry {
            id: id.into(),
            name: name.into(),
            keywords: keywords.into(),
            group: String::new(),
            shortcut: String::new(),
        }
    }

    fn list() -> Vec<Entry> {
        vec![
            e("a", "Exportar", ""),
            e("b", "Exposição", ""),
            e("c", "Cor", "Temperatura Matiz Saturação"),
            e("d", "HSL", "Saturação por cor"),
            e("e", "Saturação", ""),
            e("f", "Aviso de clipping", ""),
        ]
    }

    fn names(entries: &[Entry], found: Vec<usize>) -> Vec<&str> {
        found.into_iter().map(|at| entries[at].name.as_str()).collect()
    }

    #[test]
    fn the_search_ignores_accents_and_finds_a_piece_of_a_word() {
        let l = list();
        assert_eq!(fold("Saturação · AÇÃO ñ"), "saturacao · acao n");
        assert_eq!(
            names(&l, search(&l, "saturacao", &[])),
            ["Saturação", "Cor", "HSL"],
            "the name first, then what only the words hold"
        );
        assert_eq!(names(&l, search(&l, "exp", &[])), ["Exportar", "Exposição"]);
        assert_eq!(names(&l, search(&l, "SATUR", &[]))[0], "Saturação");
        assert_eq!(
            names(&l, search(&l, "clip", &[])),
            ["Aviso de clipping"],
            "a word inside the name"
        );
        assert_eq!(
            names(&l, search(&l, "de clip", &[])),
            ["Aviso de clipping"],
            "every word must be found"
        );
        assert!(search(&l, "xyz", &[]).is_empty());
    }

    #[test]
    fn what_was_used_last_comes_first_among_equals_and_leads_an_empty_search() {
        let l = list();
        let recents = vec!["b".to_owned(), "a".to_owned()];
        assert_eq!(names(&l, search(&l, "exp", &recents)), ["Exposição", "Exportar"]);
        assert_eq!(
            names(&l, search(&l, "", &recents)),
            [
                "Exposição",
                "Exportar",
                "Cor",
                "HSL",
                "Saturação",
                "Aviso de clipping"
            ]
        );
        // a recent line that fits worse does not climb over a better fit
        assert_eq!(names(&l, search(&l, "satur", &["c".to_owned()]))[0], "Saturação");
    }

    #[test]
    fn the_recents_keep_ten_newest_first_without_repeats() {
        let mut r: Vec<String> = vec![];
        for i in 0..12 {
            r = pushed(&r, &format!("x{i}"));
        }
        assert_eq!((r.len(), r[0].as_str(), r[9].as_str()), (10, "x11", "x2"));
        let r = pushed(&r, "x5");
        assert_eq!((r.len(), r[0].as_str(), r[1].as_str()), (10, "x5", "x11"));
        assert_eq!(r.iter().filter(|s| *s == "x5").count(), 1);
    }

    #[test]
    fn the_recents_are_kept_in_a_file_and_a_broken_file_means_none() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a").join("recentes.toml");
        assert!(load_recents(&file).is_empty());
        save_recents(&file, &["action:export".into(), "look:x".into()]).unwrap();
        assert_eq!(load_recents(&file), ["action:export", "look:x"]);
        std::fs::write(&file, "{{").unwrap();
        assert!(load_recents(&file).is_empty());
    }
}
