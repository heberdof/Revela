//! Copying and pasting edits between photos, and the person's own presets: the list of sections, the
//! shortcuts' work and the notice of a batch with its "Desfazer".

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};

use gtk::{glib, prelude::*};
use gtk4 as gtk;

use revela_ajustes::{Edits, EditsFile, Found, Pasted, Preset, Section, Shape};

use crate::i18n::{gettext, ngettext};
use crate::{Ui, library_view, untold};

/// Where the last choice of sections is kept, as the strip's choice is.
fn choice_file() -> PathBuf {
    glib::user_config_dir().join("revela").join("copiar.toml")
}

/// One file for each preset, so they can be copied to another computer.
pub fn presets_dir() -> PathBuf {
    library_view::data_dir().join("predefinicoes")
}

fn name_of(s: Section) -> String {
    match s {
        Section::Light => gettext("Luz"),
        Section::Colour => gettext("Cor"),
        Section::Curve => gettext("Curva"),
        Section::Hsl => gettext("HSL"),
        Section::Grading => gettext("Color grading"),
        Section::Detail => gettext("Detalhe"),
        Section::Lens => gettext("Lente"),
        Section::Effects => gettext("Efeitos"),
        Section::Look => gettext("Look"),
        Section::Crop => gettext("Recorte e endireitar"),
        Section::Masks => gettext("Máscaras"),
        Section::Healing => gettext("Corretivo"),
    }
}

/// Tells the person something short: on the Library's line, or over the photo in Revelar.
fn say(ui: &Rc<Ui>, text: &str) {
    if crate::in_library(ui) {
        ui.library.say(text)
    } else {
        crate::show_notice(ui, text)
    }
}

/// Which of the masks found by the program `from` has: of the sky, of the people, of a subject.
fn has_found(from: &Edits) -> (bool, bool, bool) {
    let has = |kind| {
        from.masks
            .iter()
            .any(|m| matches!(m.shape, Shape::Map { of, .. } if of == kind))
    };
    (has(Found::Sky), has(Found::Person), has(Found::Subject))
}

/// What is said when masks found by the program stay behind: a map is of the photo it was found in, and finding
/// another's takes the card and the photo itself, which a paste over many photos does not open.
fn found_stays(from: &Edits) -> String {
    match has_found(from) {
        (_, _, true) => gettext(
            "As máscaras encontradas pelo Revela não foram junto: cada uma só vale na foto em que foi encontrada.",
        ),
        (_, false, _) => {
            gettext("As máscaras de céu não foram junto: cada uma só vale na foto em que foi encontrada.")
        }
        (false, true, _) => {
            gettext("As máscaras de pessoa não foram junto: cada uma só vale na foto em que foi encontrada.")
        }
        (true, true, _) => gettext(
            "As máscaras de céu e de pessoa não foram junto: cada uma só vale na foto em que foi encontrada.",
        ),
    }
}

/// The same after a paste, which leaves the masks of the photo that receives alone when it has none to bring.
fn found_stayed(from: &Edits) -> String {
    match revela_ajustes::no_mask_travels(from) {
        true => format!(
            "{} {}",
            found_stays(from),
            gettext("As máscaras que já havia no destino ficaram como estavam.")
        ),
        false => found_stays(from),
    }
}

/// The Cull, the Compare and the Survey have no copying of their own.
fn elsewhere(ui: &Rc<Ui>) -> bool {
    crate::in_cull(ui) || crate::in_compare(ui) || crate::in_survey(ui)
}

/// Gives `then` the edits of the photo that copying or a preset takes from: the open one in Revelar, the one selected in the
/// Library (and no other number of photos), if it is still the one selected when they are read.
pub fn source(ui: &Rc<Ui>, then: impl FnOnce(&Rc<Ui>, Edits) + 'static) {
    if elsewhere(ui) {
        return;
    }
    if !crate::in_library(ui) {
        if ui.state.borrow().photo.is_none() {
            return;
        }
        crate::settle(ui);
        let edits = ui.state.borrow().history.current().clone();
        return then(ui, edits);
    }
    let chosen = ui.library.selected_paths();
    let [photo] = chosen.as_slice() else {
        return say(
            ui,
            &gettext("Selecione uma só foto na grade: são os ajustes dela que valem."),
        );
    };
    let asked = ui.copying.get() + 1;
    ui.copying.set(asked);
    let (tx, rx) = async_channel::bounded(1);
    let (path, data) = (photo.clone(), library_view::data_dir());
    // by the photo, and not by its folder, where a photo that opens may wait for its turn
    let began = ui.readers.read(photo, move || {
        let _ = tx.send_blocking(EditsFile::new(&path, &data).load().map_err(|_| ()));
    });
    let weak = Rc::downgrade(ui);
    glib::MainContext::default().spawn_local(async move {
        let read = rx.recv().await;
        let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
            return;
        };
        let there = crate::in_library(&ui) && ui.library.selected_paths() == chosen;
        if ui.copying.get() != asked || !there {
            return;
        }
        match (began, read) {
            (Ok(()), Ok(Ok(edits))) => then(&ui, edits.unwrap_or_default()),
            _ => say(
                &ui,
                &gettext("Os ajustes guardados desta foto não puderam ser lidos."),
            ),
        }
    });
}

/// A window taller than the `screen` it opens on scrolls its list, and what is around it stays in sight; one that fits
/// stays whole.
///
/// shortcut: a bar of the desktop is not in the count (a program is not told of it), leave it room if it ever covers one.
pub fn fit(scroll: &gtk::ScrolledWindow, screen: i32) {
    let (Some(window), Some(list)) = (scroll.root(), scroll.child()) else {
        return;
    };
    let whole = window.measure(gtk::Orientation::Vertical, -1).1;
    if whole <= screen {
        return;
    }
    let list = list.measure(gtk::Orientation::Vertical, -1).1;
    // a twentieth of the screen is left around it (our own design)
    scroll.set_max_content_height((list - (whole - screen) - screen / 20).max(1));
    // a bar that is to be there has its room asked for, else it covers the end of the longest name
    scroll.set_vscrollbar_policy(gtk::PolicyType::Always);
}

/// A small window of the look of Export and About: a text, a name, the sections to tick, and the two
/// buttons. `done` gets the name and the sections ticked.
#[allow(clippy::too_many_arguments)]
fn dialog(
    ui: &Rc<Ui>,
    title: String,
    ok: String,
    text: Option<String>,
    name: Option<String>,
    sections: Option<Vec<Section>>,
    danger: bool,
    done: impl Fn(&Rc<Ui>, String, Vec<Section>) + 'static,
) -> gtk::Window {
    let window = gtk::Window::builder()
        .transient_for(&ui.window)
        .modal(true)
        .title(&title)
        .resizable(false)
        .build();
    crate::dress_dialog(&window, true);
    let page = gtk::Box::new(gtk::Orientation::Vertical, 10);
    page.set_margin_top(18);
    page.set_margin_bottom(18);
    page.set_margin_start(18);
    page.set_margin_end(18);
    if let Some(text) = text {
        let l = gtk::Label::new(Some(&text));
        l.set_wrap(true);
        l.set_max_width_chars(40);
        l.set_xalign(0.0);
        page.append(&l);
    }
    let entry = name.map(|n| {
        let l = gtk::Label::new(Some(&gettext("Nome")));
        l.set_xalign(0.0);
        let e = gtk::Entry::new();
        e.set_text(&n);
        e.set_activates_default(true);
        e.set_width_chars(30);
        e.update_property(&[gtk::accessible::Property::Label(&gettext("Nome"))]);
        page.append(&l);
        page.append(&e);
        e
    });
    let boxes: Vec<(Section, gtk::CheckButton)> = sections
        .map(|ticked| {
            let l = gtk::Label::new(Some(&gettext("Seções")));
            l.set_xalign(0.0);
            page.append(&l);
            let list = gtk::Box::new(gtk::Orientation::Vertical, 10);
            let scroll = gtk::ScrolledWindow::builder()
                .child(&list)
                .hscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_width(true)
                .propagate_natural_height(true)
                .overlay_scrolling(false)
                .build();
            scroll.connect_realize(glib::clone!(
                #[weak]
                ui,
                move |scroll| {
                    let on = ui
                        .window
                        .surface()
                        .and_then(|s| s.display().monitor_at_surface(&s));
                    if let Some(on) = on {
                        fit(scroll, on.geometry().height());
                    }
                }
            ));
            page.append(&scroll);
            Section::ALL
                .into_iter()
                .map(|s| {
                    let b = gtk::CheckButton::with_label(&name_of(s));
                    b.set_active(ticked.contains(&s));
                    list.append(&b);
                    (s, b)
                })
                .collect()
        })
        .unwrap_or_default();
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label(&gettext("Cancelar"));
    let go = gtk::Button::with_label(&ok);
    go.add_css_class(if danger {
        "destructive-action"
    } else {
        "suggested-action"
    });
    buttons.append(&cancel);
    buttons.append(&go);
    page.append(&buttons);
    window.set_child(Some(&page));
    window.set_default_widget(Some(&go));
    // the button waits for a name and for at least one section
    let refresh = {
        let (entry, boxes, go) = (entry.clone(), boxes.clone(), go.clone());
        Rc::new(move || {
            let named = entry.as_ref().is_none_or(|e| !e.text().trim().is_empty());
            go.set_sensitive(named && (boxes.is_empty() || boxes.iter().any(|(_, b)| b.is_active())));
        })
    };
    refresh();
    if let Some(e) = &entry {
        let r = refresh.clone();
        e.connect_changed(move |_| r());
        e.grab_focus();
    }
    for (_, b) in &boxes {
        let r = refresh.clone();
        b.connect_toggled(move |_| r());
    }
    cancel.connect_clicked(glib::clone!(
        #[weak]
        window,
        move |_| window.close()
    ));
    let ui = ui.clone();
    go.connect_clicked(glib::clone!(
        #[weak]
        window,
        move |_| {
            let name = entry
                .as_ref()
                .map(|e| e.text().trim().to_owned())
                .unwrap_or_default();
            let ticked = boxes
                .iter()
                .filter(|(_, b)| b.is_active())
                .map(|(s, _)| *s)
                .collect();
            window.close();
            done(&ui, name, ticked);
        }
    ));
    window
}

/// Ctrl+Shift+C: the list of sections, to copy the edits of the photo.
pub fn copy_dialog(ui: &Rc<Ui>, then: impl FnOnce(gtk::Window) + 'static) {
    source(ui, |ui, edits| then(copy_list(ui, edits)));
}

fn copy_list(ui: &Rc<Ui>, edits: Edits) -> gtk::Window {
    dialog(
        ui,
        gettext("Copiar ajustes"),
        gettext("Copiar"),
        None,
        None,
        Some(revela_ajustes::load_choice(&choice_file())),
        false,
        move |ui, _, sections| {
            // shortcut: a failure to write the choice is not told; the copy still works for this session.
            let _ = revela_ajustes::save_choice(&choice_file(), &sections);
            copy(ui, edits.clone(), sections);
        },
    )
}

/// Keeps `edits` and the `sections` to paste in memory.
pub fn copy(ui: &Rc<Ui>, edits: Edits, sections: Vec<Section>) {
    *ui.copied.borrow_mut() = Some((edits, sections));
}

/// Ctrl+Shift+V: the sections copied go to the selected photos of the Library (one or a batch), or to
/// the open photo in Revelar.
pub fn paste(ui: &Rc<Ui>) {
    if elsewhere(ui) {
        return;
    }
    let Some((from, sections)) = ui.copied.borrow().clone() else {
        say(
            ui,
            &gettext("Nada foi copiado ainda: Ctrl+Shift+C copia os ajustes de uma foto."),
        );
        return;
    };
    if crate::in_library(ui) {
        let photos: Vec<PathBuf> = ui.library.selected_items().into_iter().map(|i| i.path).collect();
        if photos.is_empty() {
            say(ui, &gettext("Selecione as fotos que vão receber os ajustes."));
            return;
        }
        paste_batch(ui, &photos, &from, &sections);
        return;
    }
    if ui.state.borrow().photo.is_none() {
        return;
    }
    crate::end_crop(ui, false);
    crate::settle(ui);
    let now = ui.state.borrow().history.current().clone();
    let pasted = revela_ajustes::paste(&from, &now, &sections);
    if pasted != now {
        crate::changed(ui, pasted);
        crate::settle(ui);
        crate::set_sliders(ui);
    }
    // should the edits not be written, that is said later and takes the place of this
    if revela_ajustes::leaves_maps(&from, &sections) {
        say(ui, &found_stayed(&from));
    }
}

/// Pastes into the photos and keeps what they had, for the "Desfazer" of the notice.
pub fn paste_batch(ui: &Rc<Ui>, photos: &[PathBuf], from: &Edits, sections: &[Section]) {
    if ui.closed.get() {
        return;
    }
    // before they are read, which waits for it: those that could not be written are pasted over, and not lost
    for photo in photos {
        crate::write_again(ui, Some(photo));
    }
    // what the notice there is would undo is no longer the last thing done, nor is what it says what was just asked
    ui.undo_batch.take();
    ui.pastes.borrow_mut().said = None;
    if !ui.export_bar.running() {
        ui.bar.set_visible(false);
    }
    let (all, data) = (photos.to_vec(), library_view::data_dir());
    let paste = Arc::new((from.clone(), sections.to_vec()));
    let mut on_screen = None;
    let each = photos.iter().map(|photo| {
        let (photo, data, paste) = (photo.clone(), data.clone(), paste.clone());
        if let Some((_, before, went)) =
            give(ui, &photo, |now| revela_ajustes::paste(&paste.0, now, &paste.1))
        {
            // not the window's own, which knows what is changed after this: that is kept aside when it is undone
            let file = EditsFile::new(&photo, &data);
            on_screen = Some((file.clone(), before.clone()));
            return Box::new(move || {
                let _ = file.load();
                let went = went.try_recv().ok()?;
                let in_data = went.is_some_and(|went| went.starts_with(&data));
                if in_data {
                    // as below: the window may have said it of what was there before
                    untold::note(untold::What::Edits, &photo);
                }
                Some(Pasted {
                    in_data,
                    file,
                    before,
                })
            }) as Each<Pasted>;
        }
        let work = move || {
            let Some(pasted) = revela_ajustes::paste_onto(&photo, &data, &paste.0, &paste.1) else {
                crate::complain(format_args!("nothing was pasted into {}", photo.display()));
                return None;
            };
            if pasted.in_data {
                // the bar gives a count, and each of them says it when it opens
                untold::note(untold::What::Edits, &photo);
            }
            Some(pasted)
        };
        Box::new(work) as Each<Pasted>
    });
    let each = each.collect();
    in_turn(ui, photos, each, move |ui, pasted| {
        let done = pasted.iter().map(|p| p.file.photo().to_owned()).collect();
        let failed = without(&all, &done);
        ui.pastes.borrow_mut().ended(&done, &failed, vec![]);
        // the photo on the screen has the paste even when the disk did not take it
        let only_there = on_screen.filter(|(file, _)| failed.contains(&file.photo()));
        tell_pasted(ui, pasted, only_there, !failed.is_empty(), &paste.0, &paste.1);
        !failed.is_empty()
    });
}

/// The photo open in Revelar, when it is this `photo`, takes what `to` makes of its edits at once, as one step of its history,
/// so what the person changes from there on goes over that. Its file, the edits it had, and where they went, which is there once
/// what is asked of the photo after this has its turn; nothing when they could not be written, which the window says too.
fn give(
    ui: &Rc<Ui>,
    photo: &Path,
    to: impl FnOnce(&Edits) -> Edits,
) -> Option<(EditsFile, Edits, mpsc::Receiver<Option<PathBuf>>)> {
    let file = {
        let st = ui.state.borrow();
        st.file.clone().filter(|_| st.photo.as_deref() == Some(photo))?
    };
    crate::end_crop(ui, false);
    crate::settle(ui);
    let (before, lacking) = {
        let mut st = ui.state.borrow_mut();
        let before = st.history.current().clone();
        let now = to(&before);
        let lacking = now
            .masks
            .iter()
            .any(|mask| crate::found::lacks(mask, &st.maps, st.points_moved));
        if now != before {
            st.history.set(now);
        }
        (before, lacking)
    };
    let (tx, rx) = mpsc::channel();
    crate::write_and_tell(ui, move |went| {
        if let Ok(went) = went {
            let _ = tx.send(went.clone());
        }
    });
    crate::show_edits(ui);
    if lacking {
        bring_maps(ui, &file);
    }
    Some((file, before, rx))
}

/// Reads, away from the window, the maps of the masks that came back to the open photo, which was opened without them.
fn bring_maps(ui: &Rc<Ui>, file: &EditsFile) {
    let (tx, rx) = async_channel::bounded(1);
    let (edits, size, moved) = {
        let st = ui.state.borrow();
        (st.history.current().clone(), st.size, st.points_moved)
    };
    let its = file.clone();
    revela_ajustes::later(file.photo(), move || {
        let _ = tx.send_blocking(crate::found::maps_of(&its, &edits, size, moved));
    });
    let (weak, opening) = (Rc::downgrade(ui), ui.opening.get());
    glib::MainContext::default().spawn_local(async move {
        let (Ok(maps), Some(ui)) = (rx.recv().await, weak.upgrade()) else {
            return;
        };
        if ui.closed.get() || ui.opening.get() != opening {
            return;
        }
        {
            let mut st = ui.state.borrow_mut();
            let new: Vec<_> = maps
                .into_iter()
                .filter(|(id, _)| st.maps.iter().all(|(had, _)| had != id))
                .collect();
            st.maps.extend(new);
        }
        crate::show_edits(&ui);
    });
}

/// Of `all` the photos, the ones that are not among those `done`.
fn without<'a>(all: &'a [PathBuf], done: &HashSet<PathBuf>) -> Vec<&'a Path> {
    let left = all.iter().filter(|photo| !done.contains(*photo));
    left.map(PathBuf::as_path).collect()
}

/// What the bar has to say of the pastes, which end after others were asked for, or an export begun.
#[derive(Default)]
pub struct Told {
    /// The photos not pasted into, until they are or the bar is closed.
    not_pasted: Vec<PathBuf>,
    /// The photos that did not go back to what they were, until they are pasted into or the bar is closed.
    not_back: Vec<PathBuf>,
    /// What it says, or is to say when the export there is ends.
    said: Option<String>,
}

impl Told {
    /// These photos were `done`, and these were not.
    fn ended(&mut self, done: &HashSet<PathBuf>, not_pasted: &[&Path], not_back: Vec<&Path>) {
        for (list, new) in [
            (&mut self.not_pasted, not_pasted),
            (&mut self.not_back, &not_back[..]),
        ] {
            list.retain(|p| !done.contains(p) && !new.contains(&p.as_path()));
            list.extend(new.iter().map(|p| p.to_path_buf()));
        }
    }

    /// A sentence for each of the two, with the names on a line of their own.
    fn failures(&self) -> Vec<String> {
        let mut all = vec![];
        for (list, said) in [
            (
                &self.not_pasted,
                ngettext(
                    "{n} não pôde ser gravada.",
                    "{n} não puderam ser gravadas.",
                    self.not_pasted.len() as u32,
                ),
            ),
            (
                &self.not_back,
                gettext("{n} fotos não puderam voltar como estavam."),
            ),
        ] {
            if !list.is_empty() {
                let names = crate::names_of(list.iter().map(PathBuf::as_path));
                all.push(format!(
                    "{}\n{names}\n",
                    said.replace("{n}", &list.len().to_string())
                ));
            }
        }
        all
    }
}

/// The names have a line of their own, and what comes after them begins another.
fn joined(sentences: &[String]) -> String {
    sentences.join(" ").replace("\n ", "\n").trim_end().to_owned()
}

/// Says on the bar what came of a paste, or of one undone; when some `failed`, aloud too: it may be why the window stays.
/// An export that goes on keeps the bar, and this is said with its end.
fn tell_on_the_bar(ui: &Rc<Ui>, text: String, failed: bool) {
    if failed {
        // work may be lost: what is typed next must not cut it
        crate::say_aloud(&ui.window, &text, gtk::AccessibleAnnouncementPriority::High);
    }
    if !ui.export_bar.running() {
        ui.bar_text.set_text(&text);
        ui.export_bar.mode(&ui.bar_undo, crate::batch_export::Mode::Paste);
        ui.bar_undo.set_visible(!ui.undo_batch.borrow().is_empty());
        ui.bar.set_visible(true);
    }
    ui.pastes.borrow_mut().said = Some(text);
}

/// The edits of this photo are on the disk as they are on the screen, whatever was said of them before.
pub fn written(ui: &Ui, photo: &Path) {
    let mut told = ui.pastes.borrow_mut();
    told.not_pasted.retain(|p| p != photo);
    told.not_back.retain(|p| p != photo);
}

/// The person closed the bar, and what it said with it; not what an export keeps from being said.
pub fn bar_closed(ui: &Ui) {
    if !ui.export_bar.running() {
        ui.pastes.take();
    }
}

/// The bar is for an export now: of what it said of the pastes, only what failed is said again.
pub fn export_begins(ui: &Ui) {
    let mut told = ui.pastes.borrow_mut();
    if told.failures().is_empty() {
        told.said = None;
    }
}

/// The export says how it went, and under that is what came of the pastes meanwhile.
pub fn export_ended(ui: &Ui) {
    if let Some(said) = &ui.pastes.borrow().said {
        ui.bar_text.set_text(&format!("{}\n{said}", ui.bar_text.text()));
        ui.bar_undo.set_visible(!ui.undo_batch.borrow().is_empty());
    }
}

/// What is done with one photo; `None` when it could not be.
type Each<T> = Box<dyn FnOnce() -> Option<T> + Send>;

/// Does `each` with its photo, in order, after what was asked for before, away from the window, and then tells it what was
/// done; `told` gives whether some could not be.
fn in_turn<T: Send + 'static>(
    ui: &Rc<Ui>,
    photos: &[PathBuf],
    each: Vec<Each<T>>,
    told: impl FnOnce(&Rc<Ui>, Vec<T>) -> bool + 'static,
) {
    // a change, after which the window does not close by itself
    ui.stayed.set(0);
    // with no end to it: the work is done here when the system gives no thread for it
    let (tx, rx) = async_channel::unbounded();
    for (photo, work) in photos.iter().zip(each) {
        let tx = tx.clone();
        revela_ajustes::later(photo, move || {
            if let Some(done) = work() {
                let _ = tx.send_blocking(done);
            }
        });
    }
    drop(tx);
    ui.writing.set(ui.writing.get() + 1);
    let weak = Rc::downgrade(ui);
    glib::MainContext::default().spawn_local(async move {
        let mut done = vec![];
        while let Ok(one) = rx.recv().await {
            done.push(one);
        }
        let Some(ui) = weak.upgrade() else { return };
        ui.writing.set(ui.writing.get() - 1);
        if ui.closed.get() {
            return;
        }
        let failed = told(&ui, done);
        crate::after_a_write(&ui, failed, false);
    });
}

/// The notice of a paste: how many photos took it, and what else there is to say.
fn tell_pasted(
    ui: &Rc<Ui>,
    pasted: Vec<Pasted>,
    only_there: Option<(EditsFile, Edits)>,
    failed: bool,
    from: &Edits,
    sections: &[Section],
) {
    let n = pasted.len();
    let mut text = if n == 1 {
        gettext("Ajustes colados em 1 foto")
    } else {
        gettext("Ajustes colados em {n} fotos").replace("{n}", &n.to_string())
    };
    // the count has no full stop of its own, and each sentence after it has
    let mut rest = vec![];
    let in_data: Vec<&Path> = pasted
        .iter()
        .filter(|p| p.in_data)
        .map(|p| p.file.photo())
        .collect();
    match in_data.len() {
        0 => {}
        _ if n == 1 => rest.push(gettext(
            "A pasta dela não aceita gravação: os ajustes ficam guardados neste computador.",
        )),
        of => {
            let said = gettext(
                "Em {n} delas, a pasta não aceita gravação: os ajustes ficam guardados neste computador.",
            );
            let names = crate::names_of(in_data.into_iter());
            rest.push(format!("{}\n{names}\n", said.replace("{n}", &of.to_string())));
        }
    }
    rest.extend(ui.pastes.borrow().failures());
    if revela_ajustes::leaves_maps(from, sections) {
        rest.push(found_stayed(from));
    }
    if !rest.is_empty() {
        text = format!("{text}. {}", joined(&rest));
    }
    ui.undo_batch.replace(
        pasted
            .into_iter()
            .map(|p| (p.file, p.before))
            .chain(only_there)
            .collect(),
    );
    tell_on_the_bar(ui, text, failed);
}

/// The notice's "Desfazer": every photo of the last batch gets the edits it had.
pub fn undo_batch(ui: &Rc<Ui>) {
    let before = ui.undo_batch.take();
    ui.bar.set_visible(false);
    bar_closed(ui);
    if before.is_empty() {
        return;
    }
    let photos: Vec<PathBuf> = before.iter().map(|(f, _)| f.photo().to_owned()).collect();
    // what is still being changed goes to the disk first, to be kept aside too
    crate::settle(ui);
    let each = before.into_iter().map(|(file, edits)| {
        let own = {
            let st = ui.state.borrow();
            st.file
                .clone()
                .filter(|_| st.photo.as_deref() == Some(file.photo()))
        };
        if let Some(own) = own {
            let (pasted, edits) = (file.clone(), edits.clone());
            revela_ajustes::later(file.photo(), move || {
                // how it went is told by the write of the window, right after
                let _ = revela_ajustes::give_back(&pasted, &edits);
                let _ = own.load();
            });
        }
        if let Some((file, _, went)) = give(ui, file.photo(), |_| edits.clone()) {
            return Box::new(move || {
                went.try_recv().ok()?;
                Some(file.photo().to_owned())
            }) as Each<PathBuf>;
        }
        Box::new(move || {
            let back = revela_ajustes::give_back(&file, &edits);
            if !back {
                crate::complain(format_args!(
                    "the paste was not undone in {}",
                    file.photo().display()
                ));
            }
            back.then(|| file.photo().to_owned())
        }) as Each<PathBuf>
    });
    let all = photos.clone();
    let each = each.collect();
    in_turn(ui, &photos, each, move |ui, back| {
        let back = back.into_iter().collect();
        let failed = without(&all, &back);
        if !failed.is_empty() {
            let text = {
                let mut told = ui.pastes.borrow_mut();
                told.ended(&HashSet::new(), &[], failed.clone());
                joined(&told.failures())
            };
            tell_on_the_bar(ui, text, true);
        }
        !failed.is_empty()
    });
}

// ----- the presets ------------------------------------------------------------------------------------

/// "Guardar como predefinição…": the name and the sections, the crop not ticked at first.
pub fn save_preset_dialog(ui: &Rc<Ui>, then: impl FnOnce(gtk::Window) + 'static) {
    source(ui, |ui, edits| then(preset_list(ui, edits)));
}

fn preset_list(ui: &Rc<Ui>, edits: Edits) -> gtk::Window {
    let first = Section::ALL.into_iter().filter(|s| s.ticked_at_first()).collect();
    dialog(
        ui,
        gettext("Guardar como predefinição"),
        gettext("Guardar"),
        None,
        Some(String::new()),
        Some(first),
        false,
        move |ui, name, sections| {
            save_preset(ui, &name, &edits, &sections);
        },
    )
}

pub fn save_preset(ui: &Rc<Ui>, name: &str, edits: &Edits, sections: &[Section]) {
    let preset = Preset::new(name, edits, sections);
    if preset.sections.is_empty() {
        say(
            ui,
            &match has_found(edits) {
                (_, _, true) => gettext(
                    "A predefinição não foi guardada: esta foto só tem máscaras encontradas pelo Revela, e cada uma só vale na foto em que foi encontrada.",
                ),
                (_, false, _) => gettext(
                    "A predefinição não foi guardada: esta foto só tem máscaras de céu, e cada uma só vale na foto em que foi encontrada.",
                ),
                (false, true, _) => gettext(
                    "A predefinição não foi guardada: esta foto só tem máscaras de pessoa, e cada uma só vale na foto em que foi encontrada.",
                ),
                (true, true, _) => gettext(
                    "A predefinição não foi guardada: esta foto só tem máscaras de céu e de pessoa, e cada uma só vale na foto em que foi encontrada.",
                ),
            },
        );
        return;
    }
    if revela_ajustes::save_preset(&presets_dir(), None, &preset).is_err() {
        say(ui, &gettext("A predefinição não pôde ser guardada."));
    } else if revela_ajustes::leaves_maps(edits, sections) {
        let rest = if revela_ajustes::no_mask_travels(edits) {
            format!(" {}", gettext("Esta predefinição não mexe nas máscaras."))
        } else {
            String::new()
        };
        say(ui, &format!("{}{rest}", found_stays(edits)));
    }
    reload_presets(ui);
}

/// Reads the presets again and shows them in the column of looks.
pub fn reload_presets(ui: &Rc<Ui>) {
    let presets = revela_ajustes::load_presets(&presets_dir());
    let names: Vec<String> = presets.iter().map(|(_, p)| p.name.clone()).collect();
    *ui.presets.borrow_mut() = presets;
    ui.looks.set_presets(&names);
    crate::thumbnails(ui);
}

/// A click on a preset: its sections, with the exact values, as one step of the history.
pub fn apply_preset(ui: &Rc<Ui>, at: usize) {
    let Some(preset) = ui.presets.borrow().get(at).map(|(_, p)| p.clone()) else {
        return;
    };
    if ui.state.borrow().photo.is_none() {
        return;
    }
    crate::end_crop(ui, false);
    crate::settle(ui);
    let now = ui.state.borrow().history.current().clone();
    let applied = preset.apply(&now);
    if applied != now {
        crate::changed(ui, applied);
        crate::settle(ui);
        crate::set_sliders(ui);
    }
}

pub fn rename_dialog(ui: &Rc<Ui>, at: usize) -> Option<gtk::Window> {
    let (file, preset) = ui.presets.borrow().get(at).cloned()?;
    Some(dialog(
        ui,
        gettext("Renomear predefinição"),
        gettext("Renomear"),
        None,
        Some(preset.name.clone()),
        None,
        false,
        move |ui, name, _| {
            rename(ui, &file, &preset, &name);
        },
    ))
}

pub fn rename(ui: &Rc<Ui>, file: &Path, preset: &Preset, name: &str) {
    let renamed = Preset {
        name: name.trim().to_owned(),
        ..preset.clone()
    };
    if revela_ajustes::save_preset(&presets_dir(), Some(file), &renamed).is_err() {
        say(ui, &gettext("A predefinição não pôde ser renomeada."));
    }
    reload_presets(ui);
}

pub fn delete_dialog(ui: &Rc<Ui>, at: usize) -> Option<gtk::Window> {
    let (file, preset) = ui.presets.borrow().get(at).cloned()?;
    let text =
        gettext("Apagar a predefinição {nome}? O arquivo dela é apagado, e isso não pode ser desfeito.")
            .replace("{nome}", &preset.name);
    Some(dialog(
        ui,
        gettext("Apagar predefinição"),
        gettext("Apagar"),
        Some(text),
        None,
        None,
        true,
        move |ui, _, _| delete(ui, &file),
    ))
}

/// Deletes the one file of the preset.
pub fn delete(ui: &Rc<Ui>, file: &Path) {
    if std::fs::remove_file(file).is_err() {
        say(ui, &gettext("A predefinição não pôde ser apagada."));
    }
    reload_presets(ui);
}
