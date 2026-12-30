//! Exporting the photos selected in the Library: the folder, the work on its own thread, and the
//! progress, "Cancelar" and final notice in the bar under the views (the one the pasting also uses).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gtk::{gio, glib, prelude::*};
use gtk4 as gtk;

use crate::export::{self, Batch, Format, Report};
use crate::i18n::gettext;
use crate::{Ui, library_view};

/// The parts of the bar that belong to the export, and what the export in course needs from the window.
pub struct Bar {
    progress: gtk::ProgressBar,
    cancel: gtk::Button,
    folder: gtk::Button,
    pub failed: gtk::Button,
    /// The flag the thread looks at before each photo; there while a batch runs.
    running: RefCell<Option<Arc<AtomicBool>>>,
    /// Where the last batch wrote, and the photos it could not export with the reason.
    target: RefCell<PathBuf>,
    pub failures: RefCell<Vec<(PathBuf, String)>>,
    /// What the window with the list is called.
    title: RefCell<String>,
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
            title: Default::default(),
        }
    }

    /// In the order they stand in the bar.
    pub fn widgets(&self) -> Vec<gtk::Widget> {
        vec![
            self.progress.clone().upcast(),
            self.cancel.clone().upcast(),
            self.folder.clone().upcast(),
            self.failed.clone().upcast(),
        ]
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
pub fn choose_folder(
    ui: &Rc<Ui>,
    photos: Vec<PathBuf>,
    format: Format,
    long_edge: Option<u32>,
    keep_gps: bool,
    color: Option<crate::export::Output>,
) {
    let ask = gtk::FileDialog::builder()
        .title(gettext("Exportar para a pasta"))
        .modal(true)
        .build();
    if let Some(dir) = photos.first().and_then(|p| p.parent()) {
        ask.set_initial_folder(Some(&gio::File::for_path(dir)));
    }
    let ui = ui.clone();
    ask.select_folder(Some(&ui.window.clone()), gio::Cancellable::NONE, move |r| {
        let Some(dir) = r.ok().and_then(|f| f.path()) else {
            return;
        };
        start(
            &ui,
            Batch {
                photos,
                dir,
                format,
                keep_gps,
                color,
            },
            long_edge,
        );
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
    ui.answered.set(false);
    *ui.export_bar.target.borrow_mut() = batch.dir.clone();
    ui.export_bar.failures.borrow_mut().clear();
    crate::copy::export_begins(ui);
    let total = batch.photos.len();
    ui.export_bar.cancel.set_sensitive(true);
    ui.export_bar.mode(&ui.bar_undo, Mode::Progress);
    ui.bar.set_visible(true);
    progress(ui, 0, total);
    let (tx, rx) = async_channel::unbounded();
    let (photos, refused) = (batch.photos.clone(), tx.clone());
    let asked = crate::on_a_thread(move || {
        let report = export::reported(&batch.photos, || {
            // told each time the card is there again
            let back = Arc::new(AtomicUsize::new(0));
            let again = back.clone();
            let worker = revela_render::Worker::start(move |d| {
                if matches!(d, Err(revela_render::Error::Lost)) {
                    again.fetch_add(1, Ordering::Relaxed);
                }
            })
            .map_err(|e| crate::card_failed(&e))?;
            let data = library_view::data_dir();
            let mut card = export::Card::There(0);
            Ok(export::run_batch(
                &batch,
                &cancel,
                |p| {
                    #[cfg(test)]
                    held(&cancel);
                    export::once_the_card_is_back(
                        &cancel,
                        &mut card,
                        export::CARD_AWAY,
                        || back.load(Ordering::Relaxed),
                        || export::develop(&worker, &data, long_edge, &cancel, p),
                        || {
                            // the render thread looks for a card at each thing asked: this is nothing
                            worker.set_proof(None);
                            std::thread::sleep(std::time::Duration::from_secs(1));
                        },
                    )
                },
                |i| {
                    let _ = tx.send_blocking(Msg::At(i));
                },
            ))
        });
        let _ = tx.send_blocking(Msg::Done(report));
    });
    if let Err(e) = asked {
        let report = export::reported(&photos, || Err(crate::reason::of_the_system(&e)));
        let _ = refused.try_send(Msg::Done(report));
    }
    // the window may be closed meanwhile: the program ends after the last photo
    let hold = ui.window.application().map(|app| app.hold());
    let ui = ui.clone();
    glib::MainContext::default().spawn_local(async move {
        let _hold = hold;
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
        ui.bar_text.set_text(
            &gettext("Exportando {i} de {n}")
                .replace("{i}", &(at + 1).to_string())
                .replace("{n}", &total.to_string()),
        );
    }
    ui.export_bar
        .progress
        .set_fraction(at as f64 / total.max(1) as f64);
}

/// Asks whether to go on with an export in progress, or cancel it, before the window closes; false when there is
/// nothing to ask. Closing the question is going back.
pub fn ask_before_closing(ui: &Rc<Ui>) -> bool {
    if ui.answered.get() || !(ui.export_bar.running() || !ui.exporting.borrow().is_empty()) {
        return false;
    }
    if let Some(w) = &*ui.asking.borrow() {
        w.present();
        return true;
    }
    let window = gtk::Window::builder()
        .transient_for(&ui.window)
        .modal(true)
        .title(gettext("Há uma exportação em andamento"))
        .resizable(false)
        .build();
    crate::dress_dialog(&window, true);
    let page = gtk::Box::new(gtk::Orientation::Vertical, 16);
    page.set_margin_top(18);
    page.set_margin_bottom(18);
    page.set_margin_start(18);
    page.set_margin_end(18);
    let text = gtk::Label::new(Some(&gettext(
        "Se a exportação continuar, o Revela a termina sem janela. Se for cancelada, as fotos já exportadas ficam na pasta, e as outras não são exportadas.",
    )));
    text.set_wrap(true);
    text.set_max_width_chars(62);
    text.set_xalign(0.0);
    page.append(&text);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let back = gtk::Button::with_label(&gettext("Voltar"));
    let cancel = gtk::Button::with_label(&gettext("Cancelar a exportação e fechar"));
    cancel.add_css_class("destructive-action");
    let go_on = gtk::Button::with_label(&gettext("Continuar exportando e fechar"));
    go_on.add_css_class("suggested-action");
    for b in [&back, &cancel, &go_on] {
        buttons.append(b);
    }
    page.append(&buttons);
    window.set_child(Some(&page));
    window.set_default_widget(Some(&go_on));
    go_on.grab_focus();
    back.connect_clicked(glib::clone!(
        #[weak]
        window,
        move |_| window.close()
    ));
    for (b, cancelled) in [(cancel, true), (go_on, false)] {
        b.connect_clicked(glib::clone!(
            #[weak]
            ui,
            move |_| {
                if cancelled {
                    for c in ui
                        .exporting
                        .borrow()
                        .iter()
                        .chain(ui.export_bar.running.borrow().iter())
                    {
                        c.store(true, Ordering::Relaxed);
                    }
                }
                // the window may stay a while more, for the disk or because of it
                let asked = ui.asking.take();
                if let Some(w) = asked {
                    w.destroy();
                }
                ui.answered.set(true);
                ui.window.close();
            }
        ));
    }
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(glib::clone!(
        #[weak]
        window,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, key, _, _| {
            if key != gtk::gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            window.close();
            glib::Propagation::Stop
        }
    ));
    window.add_controller(keys);
    window.connect_close_request(glib::clone!(
        #[weak]
        ui,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_| {
            ui.asking.take();
            glib::Propagation::Proceed
        }
    ));
    window.present();
    ui.asking.replace(Some(window));
    true
}

/// An export ended: with none left there is nothing to ask, and the window stays, with how it went.
pub fn ended(ui: &Rc<Ui>) {
    if ui.export_bar.running() || !ui.exporting.borrow().is_empty() {
        return;
    }
    let asking = ui.asking.take();
    if let Some(w) = asking {
        w.destroy();
    }
}

/// Says in a notice of the system that an export ended, when its window was closed: there is no other place to say it.
pub fn tell_outside(ui: &Rc<Ui>, what: &str) {
    if !ui.closed.get() {
        return;
    }
    #[cfg(test)]
    TOLD.with_borrow_mut(|told| told.push(what.into()));
    let notice = gio::Notification::new(&gettext("A exportação terminou"));
    notice.set_body(Some(what));
    // the tests say nothing to whoever is at the computer
    if let Some(app) = gio::Application::default().filter(|_| !cfg!(test)) {
        app.send_notification(None, &notice);
    }
}

/// How many more photos the exports of the tests may begin: what is done while one is going does not depend on its time.
#[cfg(test)]
pub static MAY_BEGIN: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Waits until one more may begin, or the export is cancelled.
#[cfg(test)]
pub fn held(cancel: &AtomicBool) {
    while !crate::takes_one(&MAY_BEGIN) && !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The next photo exported alone panics, for the tests.
#[cfg(test)]
pub static PANICS: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    /// What was said outside the windows.
    pub static TOLD: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(vec![]) };
}

/// The sentences of the end of a batch, for the bar and for the system's notice.
fn how_it_went(report: &Report) -> String {
    let (n, lost) = (report.exported, report.failed.len());
    if n == 0 && lost > 0 && !report.cancelled {
        return if lost == 1 {
            gettext("A foto não pôde ser exportada.")
        } else {
            gettext("Nenhuma das {n} fotos pôde ser exportada.").replace("{n}", &lost.to_string())
        };
    }
    let done = if n == 1 {
        gettext("1 foto exportada")
    } else {
        gettext("{n} fotos exportadas").replace("{n}", &n.to_string())
    };
    let mut text = if report.cancelled {
        format!("{}. {done}", gettext("Exportação cancelada"))
    } else {
        done
    };
    if lost > 0 {
        let sentence = if lost == 1 {
            gettext("1 não pôde ser exportada.")
        } else {
            gettext("{n} não puderam ser exportadas.").replace("{n}", &lost.to_string())
        };
        text = format!("{text}. {sentence}");
    }
    let without = report.without.len();
    if without > 0 {
        let sentence = if without == 1 {
            gettext("1 saiu sem alguma máscara.")
        } else {
            gettext("{n} saíram sem alguma máscara.").replace("{n}", &without.to_string())
        };
        text = format!("{}. {sentence}", text.trim_end_matches('.'));
    }
    text
}

fn finish(ui: &Rc<Ui>, report: Report) {
    let bar = &ui.export_bar;
    *bar.running.borrow_mut() = None;
    ended(ui);
    bar.mode(&ui.bar_undo, Mode::Done);
    let text = how_it_went(&report);
    let (n, lost, without) = (report.exported, report.failed.len(), report.without.len());
    ui.bar_text.set_text(&text);
    // cancelled by the person, who knows
    if !report.cancelled {
        tell_outside(ui, &text);
    }
    bar.folder.set_visible(n > 0);
    bar.failed.set_visible(lost + without > 0);
    let (label, title) = match (lost > 0, without > 0) {
        (true, false) => (
            gettext("Ver as que falharam"),
            gettext("Fotos que não foram exportadas"),
        ),
        (false, _) => (
            gettext("Ver quais"),
            gettext("Fotos que saíram sem alguma máscara"),
        ),
        (true, true) => (
            gettext("Ver quais"),
            gettext("Fotos que não foram exportadas ou saíram sem alguma máscara"),
        ),
    };
    bar.failed.set_label(&label);
    *bar.title.borrow_mut() = title;
    *bar.failures.borrow_mut() = report.failed.into_iter().chain(report.without).collect();
    crate::copy::export_ended(ui);
    ui.bar.set_visible(true);
}

/// Every photo that failed, with the reason.
fn show_failures(ui: &Rc<Ui>) {
    let dialog = gtk::Window::builder()
        .transient_for(&ui.window)
        .modal(true)
        .title(&*ui.export_bar.title.borrow())
        .default_width(520)
        .default_height(320)
        .build();
    crate::dress_dialog(&dialog, true);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 10);
    list.set_margin_top(14);
    list.set_margin_bottom(14);
    list.set_margin_start(18);
    list.set_margin_end(18);
    for (photo, why) in ui.export_bar.failures.borrow().iter() {
        let name = gtk::Label::new(Some(
            &photo
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ));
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
    dialog.set_child(Some(
        &gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .build(),
    ));
    dialog.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many libraries have left this process since it began. One that is let go while another still holds it does not
    /// leave, and is not loaded again.
    fn left() -> u64 {
        // the start of what `dl_iterate_phdr` tells of each library (its manual page)
        #[repr(C)]
        struct Told {
            addr: usize,
            name: *const u8,
            headers: *const u8,
            count: u16,
            came: u64,
            left: u64,
        }
        unsafe extern "C" {
            fn dl_iterate_phdr(
                each: extern "C" fn(*const Told, usize, *mut u64) -> i32,
                into: *mut u64,
            ) -> i32;
        }
        extern "C" fn first(told: *const Told, size: usize, into: *mut u64) -> i32 {
            assert!(size >= size_of::<Told>());
            // SAFETY: both are valid during the call, and `size` says that these fields are there.
            unsafe { *into = (*told).left };
            1
        }
        let mut n = 0;
        // SAFETY: `first` writes only to `n`, and only during the call.
        unsafe { dl_iterate_phdr(first, &mut n) };
        n
    }

    /// A driver of NVIDIA's that leaves and is loaded again keeps a little of the process's thread storage each time, until
    /// there is none and it is not found any more. A lost card and an export beside a window do not come to that: the new
    /// connection is made before the old one is let go.
    #[test]
    #[ignore = "a measure, to be run alone: it counts the libraries of the whole process"]
    fn the_driver_stays_loaded_while_there_is_a_window() {
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = revela_render::Worker::start(move |d| {
            let _ = tx.send(matches!(d, Err(revela_render::Error::Lost)));
        })
        .unwrap();
        let before = left();
        for _ in 0..100 {
            worker.lose();
            assert!(
                rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap(),
                "lost"
            );
        }
        let lost = left() - before;
        for _ in 0..20 {
            drop(revela_render::Worker::start(|_| {}).unwrap());
        }
        let exports = left() - before - lost;
        drop(worker);
        // none, with a driver that never leaves, as Mesa's by the processor: then this measures nothing
        let closed = left() - before - lost - exports;
        println!(
            "left: {lost} in 100 lost cards, {exports} in 20 exports, {closed} with the last connection"
        );
        assert_eq!((lost, exports), (0, 0));
    }

    #[test]
    fn a_batch_with_nothing_exported_says_only_that() {
        let report = |exported, lost, cancelled| Report {
            exported,
            cancelled,
            failed: vec![("a.jpg".into(), String::new()); lost],
            ..Default::default()
        };
        for (report, said) in [
            (report(0, 3, false), "Nenhuma das 3 fotos pôde ser exportada."),
            (report(0, 1, false), "A foto não pôde ser exportada."),
            (
                report(2, 1, false),
                "2 fotos exportadas. 1 não pôde ser exportada.",
            ),
            (report(3, 0, false), "3 fotos exportadas"),
            (
                report(0, 2, true),
                "Exportação cancelada. 0 fotos exportadas. 2 não puderam ser exportadas.",
            ),
        ] {
            assert_eq!(how_it_went(&report), said);
        }
    }
}
