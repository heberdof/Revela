//! Copying and pasting edits between photos, and the person's own presets: the list of sections, the
//! shortcuts' work and the notice of a batch with its "Desfazer".

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk4 as gtk;
use gtk::{glib, prelude::*};

use revela_ajustes::{Edits, EditsFile, Found, Preset, Section, Shape};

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
    if crate::in_library(ui) { ui.library.say(text) } else { crate::show_notice(ui, text) }
}

/// Which of the masks found by the program `from` has: of the sky, of the people, of a subject.
fn has_found(from: &Edits) -> (bool, bool, bool) {
    let has = |kind| from.masks.iter().any(|m| matches!(m.shape, Shape::Map { of, .. } if of == kind));
    (has(Found::Sky), has(Found::Person), has(Found::Subject))
}

/// What is said when masks found by the program stay behind: a map is of the photo it was found in, and finding
/// another's takes the card and the photo itself, which a paste over many photos does not open.
fn found_stays(from: &Edits) -> String {
    match has_found(from) {
        (_, _, true) => gettext("As máscaras encontradas pelo Revela não foram junto: cada uma só vale na foto em que foi encontrada."),
        (_, false, _) => gettext("As máscaras de céu não foram junto: cada uma só vale na foto em que foi encontrada."),
        (false, true, _) => gettext("As máscaras de pessoa não foram junto: cada uma só vale na foto em que foi encontrada."),
        (true, true, _) => gettext("As máscaras de céu e de pessoa não foram junto: cada uma só vale na foto em que foi encontrada."),
    }
}

/// The same after a paste, which leaves the masks of the photo that receives alone when it has none to bring.
fn found_stayed(from: &Edits) -> String {
    match revela_ajustes::no_mask_travels(from) {
        true => format!("{} {}", found_stays(from), gettext("As máscaras que já havia no destino ficaram como estavam.")),
        false => found_stays(from),
    }
}

/// The Cull, the Compare and the Survey have no copying of their own.
fn elsewhere(ui: &Rc<Ui>) -> bool {
    crate::in_cull(ui) || crate::in_compare(ui) || crate::in_survey(ui)
}

/// The edits of the photo that copying or a preset takes from: the open one in Revelar, the one selected
/// in the Library (and no other number of photos).
pub fn source(ui: &Rc<Ui>) -> Option<Edits> {
    if elsewhere(ui) {
        return None;
    }
    if crate::in_library(ui) {
        let chosen = ui.library.selected_items();
        let [one] = chosen.as_slice() else {
            say(ui, &gettext("Selecione uma só foto na grade: são os ajustes dela que valem."));
            return None;
        };
        return match EditsFile::new(&one.path, &library_view::data_dir()).load() {
            Ok(e) => Some(e.unwrap_or_default()),
            Err(_) => {
                say(ui, &gettext("Os ajustes guardados desta foto não puderam ser lidos."));
                None
            }
        };
    }
    ui.state.borrow().photo.as_ref()?;
    crate::settle(ui);
    Some(ui.state.borrow().history.current().clone())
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
    let window = gtk::Window::builder().transient_for(&ui.window).modal(true).title(&title).resizable(false).build();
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
            Section::ALL
                .into_iter()
                .map(|s| {
                    let b = gtk::CheckButton::with_label(&name_of(s));
                    b.set_active(ticked.contains(&s));
                    page.append(&b);
                    (s, b)
                })
                .collect()
        })
        .unwrap_or_default();
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label(&gettext("Cancelar"));
    let go = gtk::Button::with_label(&ok);
    go.add_css_class(if danger { "destructive-action" } else { "suggested-action" });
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
    cancel.connect_clicked(glib::clone!(#[weak] window, move |_| window.close()));
    let ui = ui.clone();
    go.connect_clicked(glib::clone!(#[weak] window, move |_| {
        let name = entry.as_ref().map(|e| e.text().trim().to_owned()).unwrap_or_default();
        let ticked = boxes.iter().filter(|(_, b)| b.is_active()).map(|(s, _)| *s).collect();
        window.close();
        done(&ui, name, ticked);
    }));
    window
}

/// Ctrl+Shift+C: the list of sections, to copy the edits of the photo.
pub fn copy_dialog(ui: &Rc<Ui>) -> Option<gtk::Window> {
    let edits = source(ui)?;
    Some(dialog(ui, gettext("Copiar ajustes"), gettext("Copiar"), None, None, Some(revela_ajustes::load_choice(&choice_file())), false, move |ui, _, sections| {
        // shortcut: a failure to write the choice is not told; the copy still works for this session.
        let _ = revela_ajustes::save_choice(&choice_file(), &sections);
        copy(ui, edits.clone(), sections);
    }))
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
        say(ui, &gettext("Nada foi copiado ainda: Ctrl+Shift+C copia os ajustes de uma foto."));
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
    // a change, after which the window does not close by itself
    ui.stayed.set(0);
    // before they are read, which waits for it: those that could not be written are pasted over, and not lost
    for photo in photos {
        crate::write_again(ui, Some(photo));
    }
    let batch = revela_ajustes::paste_into(photos, &library_view::data_dir(), from, sections);
    reload_open(ui, batch.before.iter().map(|(f, _)| f.photo()));
    let n = batch.before.len();
    let mut text = if n == 1 { gettext("Ajustes colados em 1 foto") } else { gettext("Ajustes colados em {n} fotos").replace("{n}", &n.to_string()) };
    // the count has no full stop of its own, and each sentence after it has
    let mut rest = vec![];
    // the bar gives a count, and each of them says it when it opens
    untold::note_all(untold::What::Edits, batch.in_data.iter().map(PathBuf::as_path));
    match batch.in_data.len() {
        0 => {}
        _ if n == 1 => rest.push(gettext("A pasta dela não aceita gravação: os ajustes ficam guardados neste computador.")),
        of => rest.push(gettext("Em {n} delas, a pasta não aceita gravação: os ajustes ficam guardados neste computador.").replace("{n}", &of.to_string())),
    }
    if batch.failed > 0 {
        rest.push(ngettext("{n} não pôde ser gravada.", "{n} não puderam ser gravadas.", batch.failed as u32).replace("{n}", &batch.failed.to_string()));
    }
    if revela_ajustes::leaves_maps(from, sections) {
        rest.push(found_stayed(from));
    }
    if !rest.is_empty() {
        text = format!("{text}. {}", rest.join(" "));
    }
    *ui.undo_batch.borrow_mut() = batch.before;
    ui.bar_text.set_text(&text);
    ui.export_bar.mode(&ui.bar_undo, crate::batch_export::Mode::Paste);
    ui.bar.set_visible(true);
}

/// The notice's "Desfazer": every photo of the last batch gets the edits it had.
pub fn undo_batch(ui: &Rc<Ui>) {
    let before = std::mem::take(&mut *ui.undo_batch.borrow_mut());
    let failed = revela_ajustes::restore(&before);
    reload_open(ui, before.iter().map(|(f, _)| f.photo()));
    ui.bar.set_visible(false);
    if failed > 0 {
        say(ui, &gettext("{n} fotos não puderam voltar como estavam.").replace("{n}", &failed.to_string()));
    }
}

/// The photo open in Revelar, when the batch touched it, takes the edits now on disk (as one step of its
/// history), so the next save does not undo the batch.
fn reload_open<'a>(ui: &Rc<Ui>, touched: impl Iterator<Item = &'a Path>) {
    let Some(open) = ui.state.borrow().photo.clone() else { return };
    if !touched.into_iter().any(|p| p == open) {
        return;
    }
    // by the window's own, which from there on knows them for read
    let Some(Ok(now)) = ui.state.borrow().file.as_ref().map(|f| f.load()) else { return };
    let now = now.unwrap_or_default();
    if now != *ui.state.borrow().history.current() {
        {
            let mut st = ui.state.borrow_mut();
            // shortcut: read on the interface thread, a few tenths of a second for a large photo, and only when the paste undone brings back a mask deleted since; move it to a thread if that is felt.
            if now.masks.iter().any(|m| crate::found::lacks(m, &st.maps, st.points_moved)) {
                let maps = crate::found::maps_of(&EditsFile::new(&open, &library_view::data_dir()), &now, st.size, st.points_moved);
                let new: Vec<_> = maps.into_iter().filter(|(id, _)| st.maps.iter().all(|(had, _)| had != id)).collect();
                st.maps.extend(new);
            }
            st.history.set(now);
        }
        crate::set_sliders(ui);
        crate::request(ui);
        crate::thumbnails(ui);
        crate::sync_source(ui);
    }
}

// ----- the presets ------------------------------------------------------------------------------------

/// "Guardar como predefinição…": the name and the sections, the crop not ticked at first.
pub fn save_preset_dialog(ui: &Rc<Ui>) -> Option<gtk::Window> {
    let edits = source(ui)?;
    let first = Section::ALL.into_iter().filter(|s| s.ticked_at_first()).collect();
    Some(dialog(ui, gettext("Guardar como predefinição"), gettext("Guardar"), None, Some(String::new()), Some(first), false, move |ui, name, sections| {
        save_preset(ui, &name, &edits, &sections);
    }))
}

pub fn save_preset(ui: &Rc<Ui>, name: &str, edits: &Edits, sections: &[Section]) {
    let preset = Preset::new(name, edits, sections);
    if preset.sections.is_empty() {
        say(ui, &match has_found(edits) {
            (_, _, true) => gettext("A predefinição não foi guardada: esta foto só tem máscaras encontradas pelo Revela, e cada uma só vale na foto em que foi encontrada."),
            (_, false, _) => gettext("A predefinição não foi guardada: esta foto só tem máscaras de céu, e cada uma só vale na foto em que foi encontrada."),
            (false, true, _) => gettext("A predefinição não foi guardada: esta foto só tem máscaras de pessoa, e cada uma só vale na foto em que foi encontrada."),
            (true, true, _) => gettext("A predefinição não foi guardada: esta foto só tem máscaras de céu e de pessoa, e cada uma só vale na foto em que foi encontrada."),
        });
        return;
    }
    if revela_ajustes::save_preset(&presets_dir(), None, &preset).is_err() {
        say(ui, &gettext("A predefinição não pôde ser guardada."));
    } else if revela_ajustes::leaves_maps(edits, sections) {
        let rest = if revela_ajustes::no_mask_travels(edits) { format!(" {}", gettext("Esta predefinição não mexe nas máscaras.")) } else { String::new() };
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
    let Some(preset) = ui.presets.borrow().get(at).map(|(_, p)| p.clone()) else { return };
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
    Some(dialog(ui, gettext("Renomear predefinição"), gettext("Renomear"), None, Some(preset.name.clone()), None, false, move |ui, name, _| {
        rename(ui, &file, &preset, &name);
    }))
}

pub fn rename(ui: &Rc<Ui>, file: &Path, preset: &Preset, name: &str) {
    let renamed = Preset { name: name.trim().to_owned(), ..preset.clone() };
    if revela_ajustes::save_preset(&presets_dir(), Some(file), &renamed).is_err() {
        say(ui, &gettext("A predefinição não pôde ser renomeada."));
    }
    reload_presets(ui);
}

pub fn delete_dialog(ui: &Rc<Ui>, at: usize) -> Option<gtk::Window> {
    let (file, preset) = ui.presets.borrow().get(at).cloned()?;
    let text = gettext("Apagar a predefinição {nome}? O arquivo dela é apagado, e isso não pode ser desfeito.").replace("{nome}", &preset.name);
    Some(dialog(ui, gettext("Apagar predefinição"), gettext("Apagar"), Some(text), None, None, true, move |ui, _, _| delete(ui, &file)))
}

/// Deletes the one file of the preset.
pub fn delete(ui: &Rc<Ui>, file: &Path) {
    if std::fs::remove_file(file).is_err() {
        say(ui, &gettext("A predefinição não pôde ser apagada."));
    }
    reload_presets(ui);
}
