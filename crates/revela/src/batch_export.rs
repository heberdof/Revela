//! Exporting the photos selected in the Library: the folder, the work on its own thread, and the
//! progress, "Cancelar" and final notice in the bar under the views (the one the pasting also uses).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk4 as gtk;
use gtk::{gio, glib, prelude::*};

use crate::export::{self, Batch, Format, Report};
use crate::i18n::gettext;
use crate::{Ui, library_view};

/// The parts of the bar that belong to the export, and what the export in course needs from the window.
pub struct Bar {
    progress: gtk::ProgressBar,
    cancel: gtk::Button,
    folder: gtk::Button,
    failed: gtk::Button,
    /// The flag the thread looks at before each photo; there while a batch runs.
    running: RefCell<Option<Arc<AtomicBool>>>,
    /// Where the last batch wrote, and the photos it could not export with the reason.
    target: RefCell<PathBuf>,
    failures: RefCell<Vec<(PathBuf, String)>>,
}

/// What the shared bar is showing.
pub enum Mode {
    /// The notice of a paste, with its "Desfazer".
    Paste,
    Progress,
    Done,
}

impl Bar {
    pub fn new() -> Bar {
        let progress = gtk::ProgressBar::new();
        progress.set_valign(gtk::Align::Center);
        progress.set_size_request(220, -1);
        let button = |label: String| {
            let b = gtk::Button::with_label(&label);
            b.set_visible(false);
            b
        };
        progress.set_visible(false);
        Bar {
            progress,
            cancel: button(gettext("Cancelar")),
            folder: button(gettext("Abrir pasta")),
            failed: button(gettext("Ver as que falharam")),
            running: RefCell::new(None),
            target: RefCell::new(PathBuf::new()),
            failures: RefCell::new(Vec::new()),
        }
    }

    /// In the order they stand in the bar.
    pub fn widgets(&self) -> Vec<gtk::Widget> {
        vec![self.progress.clone().upcast(), self.cancel.clone().upcast(), self.folder.clone().upcast(), self.failed.clone().upcast()]
    }

    pub fn running(&self) -> bool {
        self.running.borrow().is_some()
    }

    /// Shows the parts of the bar that go with `mode`; at the end the buttons of the notice are set by `finish`.
    pub fn mode(&self, undo: &gtk::Button, mode: Mode) {
        undo.set_visible(matches!(mode, Mode::Paste));
        self.progress.set_visible(matches!(mode, Mode::Progress));
        self.cancel.set_visible(matches!(mode, Mode::Progress));
        self.folder.set_visible(false);
        self.failed.set_visible(false);
    }
}

/// The buttons of the bar.
pub fn wire(ui: &Rc<Ui>) {
    let bar = &ui.export_bar;
    let weak = Rc::downgrade(ui);
    bar.cancel.connect_clicked(move |b| {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(flag) = ui.export_bar.running.borrow().as_ref() {
            flag.store(true, Ordering::Relaxed);
        }
        b.set_sensitive(false);
        ui.bar_text.set_text(&gettext("Cancelando…"));
    });
    let weak = Rc::downgrade(ui);
    bar.folder.connect_clicked(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        let dir = gio::File::for_path(&*ui.export_bar.target.borrow());
        gtk::FileLauncher::new(Some(&dir)).launch(Some(&ui.window), gio::Cancellable::NONE, |_| {});
    });
    let weak = Rc::downgrade(ui);
    bar.failed.connect_clicked(move |_| {
        if let Some(ui) = weak.upgrade() {
            show_failures(&ui);
        }
    });
}

/// The folder to write to, then the export itself.
pub fn choose_folder(ui: &Rc<Ui>, photos: Vec<PathBuf>, format: Format, long_edge: Option<u32>, keep_gps: bool, color: Option<crate::export::Output>) {
    let ask = gtk::FileDialog::builder().title(gettext("Exportar para a pasta")).modal(true).build();
    if let Some(dir) = photos.first().and_then(|p| p.parent()) {
        ask.set_initial_folder(Some(&gio::File::for_path(dir)));
    }
    let ui = ui.clone();
    ask.select_folder(Some(&ui.window.clone()), gio::Cancellable::NONE, move |r| {
        let Some(dir) = r.ok().and_then(|f| f.path()) else { return };
        start(&ui, Batch { photos, dir, format, keep_gps, color }, long_edge);
    });
}

enum Msg {
    At(usize),
    Done(Report),
}

/// Runs the batch on a thread of its own, with its own render thread, so the photo open in Revelar is
/// left alone and the window keeps answering; the messages come back to the main loop.
pub fn start(ui: &Rc<Ui>, batch: Batch, long_edge: Option<u32>) {
    let cancel = Arc::new(AtomicBool::new(false));
    *ui.export_bar.running.borrow_mut() = Some(cancel.clone());
    *ui.export_bar.target.borrow_mut() = batch.dir.clone();
    ui.export_bar.failures.borrow_mut().clear();
    let total = batch.photos.len();
    ui.export_bar.cancel.set_sensitive(true);
    ui.export_bar.mode(&ui.bar_undo, Mode::Progress);
    ui.bar.set_visible(true);
    progress(ui, 0, total);
    let (tx, rx) = async_channel::unbounded();
    std::thread::spawn(move || {
        let report = match revela_render::Worker::start(|_| {}) {
            Ok(worker) => {
                let data = library_view::data_dir();
                export::run_batch(&batch, &cancel, |p| export::develop(&worker, &data, long_edge, p), |i| {
                    let _ = tx.send_blocking(Msg::At(i));
                })
            }
            Err(e) => Report { failed: batch.photos.iter().map(|p| (p.clone(), e.to_string())).collect(), ..Default::default() },
        };
        let _ = tx.send_blocking(Msg::Done(report));
    });
    let ui = ui.clone();
    glib::MainContext::default().spawn_local(async move {
        while let Ok(m) = rx.recv().await {
            match m {
                Msg::At(i) => progress(&ui, i, total),
                Msg::Done(report) => {
                    finish(&ui, report);
                    break;
                }
            }
        }
    });
}

/// "Exportando 12 de 100" while the 12th photo is being worked on.
fn progress(ui: &Rc<Ui>, at: usize, total: usize) {
    if ui.export_bar.cancel.is_sensitive() {
        ui.bar_text.set_text(&gettext("Exportando {i} de {n}").replace("{i}", &(at + 1).to_string()).replace("{n}", &total.to_string()));
    }
    ui.export_bar.progress.set_fraction(at as f64 / total.max(1) as f64);
}

fn finish(ui: &Rc<Ui>, report: Report) {
    let bar = &ui.export_bar;
    *bar.running.borrow_mut() = None;
    bar.mode(&ui.bar_undo, Mode::Done);
    let n = report.exported;
    let done = if n == 1 { gettext("1 foto exportada") } else { gettext("{n} fotos exportadas").replace("{n}", &n.to_string()) };
    let mut text = if report.cancelled { format!("{}. {done}", gettext("Exportação cancelada")) } else { done };
    let lost = report.failed.len();
    if lost > 0 {
        let sentence = if lost == 1 { gettext("1 não pôde ser exportada.") } else { gettext("{n} não puderam ser exportadas.").replace("{n}", &lost.to_string()) };
        text = format!("{text}. {sentence}");
    }
    ui.bar_text.set_text(&text);
    bar.folder.set_visible(n > 0);
    bar.failed.set_visible(lost > 0);
    *bar.failures.borrow_mut() = report.failed;
    ui.bar.set_visible(true);
}

/// Every photo that failed, with the reason.
fn show_failures(ui: &Rc<Ui>) {
    let dialog = gtk::Window::builder().transient_for(&ui.window).modal(true).title(gettext("Fotos que não foram exportadas")).default_width(520).default_height(320).build();
    crate::dress_dialog(&dialog, true);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 10);
    list.set_margin_top(14);
    list.set_margin_bottom(14);
    list.set_margin_start(18);
    list.set_margin_end(18);
    for (photo, why) in ui.export_bar.failures.borrow().iter() {
        let name = gtk::Label::new(Some(&photo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        name.set_xalign(0.0);
        name.set_selectable(true);
        let reason = gtk::Label::new(Some(why));
        reason.set_xalign(0.0);
        reason.set_wrap(true);
        reason.set_selectable(true);
        reason.add_css_class("dica");
        list.append(&name);
        list.append(&reason);
    }
    dialog.set_child(Some(&gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&list).build()));
    dialog.present();
}
