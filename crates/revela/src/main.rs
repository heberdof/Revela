//! Revela: the window. One photo at a time, the develop panel, undo, and the edits saved on
//! their own.

mod announce;
mod batch_export;
mod compare;
mod copy;
mod cores;
mod crop_tool;
mod cull;
mod curve_editor;
mod double_click;
mod export;
mod found;
mod healing_tool;
mod i18n;
mod library;
mod library_view;
mod look;
mod looks_strip;
mod marking;
mod masks_tool;
mod palette;
mod proof;
mod proof_window;
mod reason;
mod scopes;
mod sequence;
mod simple;
mod strip;
mod survey;
mod theme;
mod told;
mod tool_bar;
mod under_photo;
mod untold;
mod view;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crop_tool::Cropping;
use gtk::{gdk, gio, glib, prelude::*};
use gtk4 as gtk;
use i18n::{gettext, ngettext, pgettext};
use revela_ajustes::{Crop, Edits, EditsFile, History, SaveError};
use revela_render::{Developed, Region, Request, View, Worker};
use sequence::Marked;

const APP_ID: &str = "org.koema.Revela";
/// A change becomes an undo step, and is written to the edits file, after this much quiet.
const SETTLE: Duration = Duration::from_millis(400);

struct Slider {
    scale: gtk::Scale,
    value: gtk::Label,
    get: Box<dyn Fn(&Edits) -> f32>,
    set: Box<dyn Fn(&mut Edits, f32)>,
    /// The value a double click puts back.
    default: f32,
    /// How the value reads beside the name.
    shown: fn(f32) -> String,
}

fn signed(v: f32) -> String {
    if v.abs() < 0.005 {
        "0".into()
    } else {
        format!("{v:+.2}")
    }
}

/// For controls that start at 0: no plus sign.
fn amount(v: f32) -> String {
    if v.abs() < 0.005 {
        "0".into()
    } else {
        format!("{v:.2}")
    }
}

fn pixels(v: f32) -> String {
    format!("{v:.1} px")
}

fn percent(v: f32) -> String {
    format!("{:.0}%", v * 100.0)
}

/// For controls that run from -100 to 100 on the bar.
fn hundred(v: f32) -> String {
    if v.abs() < 0.005 {
        "0".into()
    } else {
        format!("{:+.0}", v * 100.0)
    }
}

/// For controls that run from 0 to 100 on the bar.
fn hundred_up(v: f32) -> String {
    format!("{:.0}", v * 100.0)
}

fn degrees(v: f32) -> String {
    format!("{v:.0}°")
}

struct State {
    worker: Worker,
    photo: Option<PathBuf>,
    /// The photo asked for last, when it did not open: there is no other in its place.
    not_opened: Option<PathBuf>,
    /// The open photo's EXIF block, for the export.
    exif: Option<Vec<u8>>,
    file: Option<EditsFile>,
    history: History,
    /// The maps of the open photo's masks that could be had, with those of masks deleted since (for undo), and
    /// the names of the ones the render thread was given.
    maps: found::Maps,
    maps_sent: Option<Vec<String>>,
    /// When the card was last lost.
    lost_at: Option<std::time::Instant>,
    /// A picture came since the card last went.
    drawn: bool,
    /// The card has nothing on it since: the photo goes to it again before the next picture.
    lost: bool,
    /// The edits when the change still settling began.
    settling_from: Option<Edits>,
    settle_timer: Option<glib::SourceId>,
    serial: u64,
    /// True while the sliders are being set from the code, so they do not count as changes.
    quiet: bool,
    /// The view chosen with a tap of Space (original or edited) or Y (split).
    view: View,
    /// When Space went down, while it is held.
    space_down: Option<std::time::Instant>,
    /// The upright photo's size in pixels.
    size: (u32, u32),
    /// The crop being drawn, while the crop tool is open.
    cropping: Option<Cropping>,
    /// The zoomed-in view; `None` shows the whole picture fitted. Not an edit: not saved, not undone.
    zoom: Option<view::Zoom>,
    /// Where the pointer is over the photo, in the area's own units.
    pointer: Option<(f64, f64)>,
    /// The view when a pan began, while one is going.
    pan: Option<view::Zoom>,
    /// True once Space was used to pan, so letting it go does not switch the view.
    panned: bool,
    /// The open photo was developed with the camera's own lens correction.
    source_lens: bool,
    /// The camera's lens correction moved the points of the photo that is open.
    points_moved: bool,
    /// The open photo carries a lens calibration the camera's correction can use.
    lens_calibration: bool,
}

struct Ui {
    window: gtk::ApplicationWindow,
    curve: curve_editor::CurveEditor,
    /// The histogram or the waveform, with the triangles of the clipping warning.
    scopes: Rc<scopes::Scopes>,
    /// The sections and controls of the panel the palette goes to, and the palette itself.
    targets: Vec<palette::Target>,
    palette: Rc<palette::Palette>,
    picture: gtk::Picture,
    stack: gtk::Stack,
    notice: gtk::Label,
    title: gtk::Label,
    sliders: Vec<Slider>,
    looks: looks_strip::LooksStrip,
    /// The Simple mode's bar under the photo, and the columns it replaces.
    simple: simple::SimpleBar,
    left: gtk::Box,
    right: gtk::Box,
    mode: Cell<simple::Mode>,
    /// Simples and Pro, in the bar of the window.
    mode_buttons: [gtk::ToggleButton; 2],
    auto_button: gtk::Button,
    swatches: Vec<gtk::DrawingArea>,
    crop: CropTools,
    lens: LensTools,
    /// The masks' section and the handles drawn over the photo.
    masks: masks_tool::MaskTools,
    /// The healing tool's section and the outlines drawn over the photo.
    healing: healing_tool::HealingTools,
    /// Biblioteca and Revelar, the two views of the window.
    views: gtk::Stack,
    library: Rc<library_view::Library>,
    /// The thumbnails under the photo in Revelar, and the Cull over the window.
    strip: Rc<strip::Strip>,
    cull: Rc<cull::CullView>,
    /// The Compare and the Survey, over the window as the Cull is.
    compare: Rc<compare::CompareView>,
    survey: Rc<survey::SurveyView>,
    /// True when the Cull was started from the Library (and goes back to it).
    cull_from_library: Cell<bool>,
    /// The same for the Compare.
    compare_from_library: Cell<bool>,
    /// Counts the photos asked to open: a photo that arrives after a newer one was asked for is dropped.
    opening: Arc<Asked>,
    readers: Arc<Readers>,
    /// What the notice says of the photo that is slow to come.
    slow_said: RefCell<Option<String>>,
    /// The photo last asked for: on the screen, on its way to it, or one that did not open.
    asked_photo: RefCell<PathBuf>,
    /// The last of them that ended: while it is behind, the photo on the card is about to be another.
    arrived: Cell<u64>,
    /// This photo's edits went to the data folder, and that was said.
    told_elsewhere: Cell<bool>,
    /// The opening (see `opening`) in which that was read.
    edits_read: Cell<Option<u64>>,
    /// The folder of photos of which it was said that the marks went to the data folder: once, and not at each star. Only
    /// when the notice was there long enough to be read (see [`tell_marks`]).
    marks_told: RefCell<Vec<PathBuf>>,
    /// The folder the notice on the screen speaks of, until then, and the count of these notices.
    marks_telling: RefCell<Option<PathBuf>>,
    /// Of the edits too.
    notices_told: Cell<u32>,
    /// What the line under the views says of marks given out of Revelar, the last first (see [`tell_marks_below`]).
    marks_below: RefCell<Vec<MarksBelow>>,
    /// The line is being looked at, for what is to leave it.
    marks_watched: Cell<bool>,
    /// The copies of edits that could not be written, each with what they are of: said while they are the only place these
    /// are (see [`say_kept`]).
    copies: RefCell<Vec<(EditsFile, PathBuf)>>,
    /// The notice on the screen about what the card could not do; empty when there is none.
    card_told: RefCell<String>,
    /// What the notice and the line under the views say that the screen reader was already told (see [`announce`]).
    announced: RefCell<Vec<String>>,
    /// [`announce`] was asked for in this turn of the main loop.
    announcing: Cell<bool>,
    /// The sentences of that line; that of a copy also as the notice says it of a photo that is not on the screen.
    kept_said: RefCell<Vec<(String, Option<String>)>>,
    /// The exports of one photo not yet ended, each with what cancels it.
    exporting: RefCell<Vec<Arc<AtomicBool>>>,
    /// The question before closing with an export in progress.
    asking: RefCell<Option<gtk::Window>>,
    /// That question was answered: the window may go.
    answered: Cell<bool>,
    /// The window was closed: nothing of it writes edits or maps from here on.
    closed: Cell<bool>,
    /// The edits on their way to the disk, and that the window closes once they are there.
    writing: Cell<usize>,
    /// The photos with marks on their way.
    marking: RefCell<HashMap<PathBuf, marking::Going>>,
    /// What the screen reader is to say of the marks not written.
    marks_unheard: RefCell<Option<String>>,
    /// The marks that could not be written, of the photos the notice names.
    unmarked: RefCell<marking::Unmarked>,
    closing: Cell<bool>,
    /// The edits that could not be written, one of each photo.
    unsaved: RefCell<Vec<Unsaved>>,
    /// How many times in a row the window stayed because of them, with nothing changed since.
    stayed: Cell<u32>,
    /// Since the person last asked to close, something was not written that nothing keeps: it is only said, so the window does
    /// not close by itself.
    lost: Cell<bool>,
    /// The place of the photo that the last picture was asked for, with the monitor's scale, and the wait for a new one to
    /// stay as it is.
    asked_for: Cell<(i32, i32, i32)>,
    place_wait: RefCell<Option<glib::SourceId>>,
    /// The edits that lost to newer ones and are in a copy, for as long as that is said: until it is closed, the window is
    /// asked to close, or the same ones are changed and written, not those of the photo opened again. The window does not close by itself over it.
    overtaken: RefCell<Vec<EditsFile>>,
    /// That Vulkan draws by the processor here, in the line under the views until that is closed.
    slow: RefCell<Option<String>>,
    /// What the notice says of the photo that another took the place of, while its edits stay in this computer for that.
    swapped: RefCell<Option<(EditsFile, String)>>,
    /// Where it is said, under the views: in sight in all of them, and nothing else takes its place.
    kept_bar: gtk::Box,
    kept_text: gtk::Label,
    view_buttons: [gtk::ToggleButton; 2],
    /// The tools of the bar that are about the open photo: the Library has no use for them.
    develop_only: Vec<gtk::Widget>,
    /// The edits copied and the sections to paste; what each photo of the last batch had before it.
    copied: RefCell<Option<(Edits, Vec<revela_ajustes::Section>)>>,
    undo_batch: RefCell<Vec<(EditsFile, Edits)>>,
    /// What the bar has to say of the pastes.
    pastes: RefCell<copy::Told>,
    /// How many times the edits of a photo of the Library were asked for, to be copied: the last one counts.
    copying: Cell<u64>,
    /// The notice of a batch, under the views, with its "Desfazer".
    bar: gtk::Box,
    bar_text: gtk::Label,
    bar_undo: gtk::Button,
    /// The export of many photos: its progress, "Cancelar" and the notice at the end, in the same bar.
    export_bar: batch_export::Bar,
    export_button: gtk::Button,
    /// The paper proof: what the person chose and the name in the bar under the photo.
    proof: proof_window::Proof,
    /// The person's presets, each with its file.
    presets: RefCell<Vec<(PathBuf, revela_ajustes::Preset)>>,
    state: RefCell<State>,
}

type CropBar = (
    gtk::Scale,
    gtk::Label,
    fn(&Crop) -> f32,
    fn(&mut Crop, f32),
    fn(f32) -> String,
    f32,
);

/// The Lens section's controls that are not plain bars.
struct LensTools {
    camera: gtk::CheckButton,
    hint: gtk::Label,
    fringes_auto: gtk::Button,
}

/// The crop tool's controls in the panel and the frame drawn over the photo.
struct CropTools {
    start: gtk::Button,
    tools: gtk::Box,
    /// The tools scroll in this one when there is little room.
    scroll: gtk::ScrolledWindow,
    ratio: gtk::DropDown,
    flipped: std::cell::Cell<bool>,
    angle: gtk::Scale,
    /// Perspective, scale and aspect: the bar, its value, and how they read and write the crop.
    bars: Vec<CropBar>,
    /// Auto's three buttons (level, vertical, full) and the Guided perspective's.
    autos: [gtk::Button; 3],
    guided: gtk::ToggleButton,
    horizon: gtk::ToggleButton,
    turn: gtk::Button,
    mirror: gtk::Button,
    flip: gtk::Button,
    cancel: gtk::Button,
    done: gtk::Button,
    frame: gtk::DrawingArea,
    /// The tabs of the right column: the crop tool lives in one of them.
    tabs: gtk::Stack,
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("Revela {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    i18n::init();
    // whose the notices of the system are said to be
    glib::set_application_name("Revela");
    let app = gtk::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    app.connect_startup(|_| {
        theme::start();
    });
    app.connect_activate(|app| {
        let Some(ui) = start(app) else { return };
        show_view(&ui, true);
    });
    app.connect_open(|app, files, _| {
        let Some(ui) = start(app) else { return };
        if let Some(path) = files.first().and_then(|f| f.path()) {
            open(&ui, path);
        }
    });
    app.set_accels_for_action("win.open", &["<Control>o"]);
    app.set_accels_for_action("win.undo", &["<Control>z"]);
    app.set_accels_for_action("win.redo", &["<Control><Shift>z", "<Control>y"]);
    app.set_accels_for_action("win.export", &["<Control>e"]);
    app.set_accels_for_action("win.copy-edits", &["<Control><Shift>c"]);
    app.set_accels_for_action("win.paste-edits", &["<Control><Shift>v"]);
    app.set_accels_for_action(
        "win.zoom-in",
        &["<Control>plus", "<Control>equal", "<Control>KP_Add"],
    );
    app.set_accels_for_action("win.zoom-out", &["<Control>minus", "<Control>KP_Subtract"]);
    app.set_accels_for_action("win.zoom-fit", &["<Control>0", "<Control>KP_0"]);
    app.set_accels_for_action("win.zoom-100", &["<Control>1", "<Control>KP_1"]);
    app.set_accels_for_action("win.palette", &["<Control>k"]);
    app.set_accels_for_action("window.close", &["<Control>q"]);
    leave(run(&app, &std::env::args().collect::<Vec<_>>()))
}

/// The program, from the first window to the last.
fn run(app: &gtk::Application, args: &[String]) -> glib::ExitCode {
    let code = app.run_with_args(args);
    if !revela_ajustes::wait_for_writes() {
        complain(format_args!(
            "a disk did not answer for {} s; the program ends without what was still to be written there",
            revela_ajustes::LIMIT.as_secs()
        ));
    }
    let stuck = STUCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|t| !t.is_finished());
    if stuck || !found::finish() {
        eprintln!(
            "revela: the graphics card was still busy after {} s; the program ends without waiting for it",
            revela_render::END_WAIT.as_secs()
        );
    }
    code
}

/// Ends the process at once. The ordinary end would take the driver down under its own threads, which may still be
/// compiling shaders some time after a mask is ready, or under a thread it never gave back: it crashes or hangs.
fn leave(code: glib::ExitCode) -> ! {
    unsafe extern "C" {
        fn _exit(code: std::ffi::c_int) -> !;
    }
    // SAFETY: the C library's own, which std already links; it only ends the process.
    unsafe { _exit(code.get().into()) }
}

/// The drawing threads of windows closed that the card had not given back by then; it may have since.
static STUCK: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

#[cfg(test)]
fn build(app: &gtk::Application) -> Rc<Ui> {
    start(app).expect("a card")
}

#[cfg(test)]
thread_local! {
    /// What a test has the windows built from here on take for the answer of [`drawn_by_processor`].
    static PRETENDED: Cell<Option<bool>> = const { Cell::new(None) };
}

/// True when Vulkan draws by the processor here: what the window says and what it closes both ask this.
fn drawn_by_processor(worker: &Worker) -> bool {
    #[cfg(test)]
    if let Some(answer) = PRETENDED.get() {
        return answer;
    }
    worker.by_processor()
}

/// What the window says when Vulkan draws by the processor.
fn by_processor() -> String {
    gettext(
        "O Revela não encontrou uma placa de vídeo com Vulkan. Ele está usando o processador e pode ficar lento.",
    )
}

/// What the window says when there is no card to work with.
fn no_card_text(e: &revela_render::Error) -> String {
    let sentence = format!(
        "{} {}",
        gettext("O Revela precisa de uma placa de vídeo com Vulkan e não encontrou nenhuma."),
        gettext("Instale o driver Vulkan da sua placa de vídeo e abra o Revela de novo."),
    );
    reason::of_the_card(e).map_or(sentence.clone(), |why| format!("{sentence}\n{why}"))
}

/// A window of Revela; with no card there is only one that says so, and none to work in.
fn start(app: &gtk::Application) -> Option<Rc<Ui>> {
    let (done_tx, done_rx) = async_channel::unbounded::<Result<Developed, revela_render::Error>>();
    let worker = match Worker::start(move |d| {
        let _ = done_tx.send_blocking(d);
    }) {
        Ok(w) => w,
        Err(e) => {
            // Without a GPU there is nothing to show: say why, in the window itself.
            let window = gtk::ApplicationWindow::builder()
                .application(app)
                .title("Revela")
                .default_width(640)
                .default_height(240)
                .build();
            window.add_css_class("revela");
            theme::dress(&window);
            let label = gtk::Label::new(Some(&no_card_text(&e)));
            label.set_wrap(true);
            label.set_margin_top(24);
            label.set_margin_bottom(24);
            label.set_margin_start(24);
            label.set_margin_end(24);
            window.set_child(Some(&label));
            window.present();
            return None;
        }
    };

    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Revela")
        .default_width(1400)
        .default_height(900)
        .build();
    window.add_css_class("revela");
    theme::dress(&window);

    // No strip above the window: the bar of tools is the window's top edge, and the title bar that is
    // not shown leaves the window its own drawn edges.
    let no_strip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    no_strip.set_visible(false);
    window.set_titlebar(Some(&no_strip));
    let header = gtk::HeaderBar::new();
    header.add_css_class("moldura");
    // On the left the mark and Open; then the tools and the views, each group set apart by a space; on
    // the right Auto, undo and redo, and Export as the main button. The window's own buttons end it. Where that does not fit
    // the tools go to a second row (see [`tool_bar`]).
    let mark = gtk::Label::new(Some("Revela"));
    mark.add_css_class("marca-nome");
    let open_button = gtk::Button::with_label(&gettext("Abrir"));
    open_button.set_action_name(Some("win.open"));
    open_button.add_css_class("abrir");
    open_button.set_tooltip_text(Some(&format!("{} (Ctrl+O)", gettext("Abrir foto"))));
    // A button of the bar: an icon (or a drawing) with the name and the shortcut as its tip.
    let tool = |child: Option<&str>, action: &str, name: String, keys: &str| {
        let b = match child {
            Some(icon) => gtk::Button::from_icon_name(icon),
            None => gtk::Button::new(),
        };
        b.set_action_name(Some(action));
        b.set_tooltip_text(Some(&if keys.is_empty() {
            name.clone()
        } else {
            format!("{name} ({keys})")
        }));
        b.update_property(&[gtk::accessible::Property::Label(&name)]);
        b
    };
    let move_zoom = tool(
        Some("zoom-in-symbolic"),
        "win.zoom-toggle",
        gettext("Mover e ampliar"),
        "Z",
    );
    let crop_button = tool(None, "win.crop", gettext("Recortar e endireitar"), "R");
    crop_button.set_child(Some(&crop_tool::icon()));
    let split_button = tool(
        Some("view-dual-symbolic"),
        "win.split",
        gettext("Vista dividida"),
        "Y",
    );
    let compare_button = tool(
        Some("view-reveal-symbolic"),
        "win.compare",
        gettext("Antes e depois"),
        &gettext("Espaço"),
    );
    let group = |buttons: &[&gtk::Button]| {
        let g = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        g.add_css_class("grupo-barra");
        for b in buttons {
            g.append(*b);
        }
        g
    };
    let tools_group = group(&[&move_zoom, &crop_button]);
    let views_group = group(&[&split_button, &compare_button]);
    let auto_button = gtk::Button::with_label(&gettext("Auto"));
    auto_button.set_tooltip_text(Some(&gettext("Ajusta a luz e a cor pela foto (A)")));
    let undo = tool(
        Some("edit-undo-symbolic"),
        "win.undo",
        gettext("Desfazer"),
        "Ctrl+Z",
    );
    let redo = tool(
        Some("edit-redo-symbolic"),
        "win.redo",
        gettext("Refazer"),
        "Ctrl+Shift+Z",
    );
    // the two views of the window, side by side in one group
    let library_button = gtk::ToggleButton::with_label(&gettext("Biblioteca"));
    library_button.set_tooltip_text(Some(&format!(
        "{} (G)",
        gettext("Biblioteca: as fotos das pastas, em grade")
    )));
    let develop_button = gtk::ToggleButton::with_label(&gettext("Revelar"));
    develop_button.set_tooltip_text(Some(&gettext("Revelar: a foto aberta, para ajustar")));
    develop_button.set_group(Some(&library_button));
    develop_button.set_active(true);
    let switch = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    switch.add_css_class("grupo-barra");
    switch.append(&library_button);
    switch.append(&develop_button);
    // Simples and Pro: the two dresses of Revelar, in the same style as the two views
    let simple_button = gtk::ToggleButton::with_label(&gettext("Simples"));
    simple_button.set_tooltip_text(Some(&gettext(
        "Simples: a foto grande, com os looks e quatro barras",
    )));
    let pro_button = gtk::ToggleButton::with_label(&gettext("Pro"));
    pro_button.set_tooltip_text(Some(&gettext("Pro: todos os controles")));
    pro_button.set_group(Some(&simple_button));
    let mode_switch = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    // as in the groups with a hairline
    mode_switch.set_margin_top(8);
    mode_switch.set_margin_bottom(8);
    mode_switch.append(&simple_button);
    mode_switch.append(&pro_button);
    let export_button = gtk::Button::with_label(&gettext("Exportar"));
    export_button.set_action_name(Some("win.export"));
    export_button.set_tooltip_text(Some(&format!("{} (Ctrl+E)", gettext("Exportar"))));
    export_button.add_css_class("suggested-action");
    // the menu, after Export: what is not about the photo (the About window)
    let menu = gio::Menu::new();
    let edits_menu = gio::Menu::new();
    edits_menu.append(Some(&gettext("Copiar ajustes…")), Some("win.copy-edits"));
    edits_menu.append(Some(&gettext("Colar ajustes")), Some("win.paste-edits"));
    edits_menu.append(
        Some(&gettext("Guardar como predefinição…")),
        Some("win.save-preset"),
    );
    menu.append_section(None, &edits_menu);
    let proof_menu = gio::Menu::new();
    proof_menu.append(Some(&gettext("Prova de papel…")), Some("win.proof-window"));
    proof_menu.append(Some(&gettext("Prova de papel")), Some("win.proof"));
    menu.append_section(None, &proof_menu);
    let masks_menu = gio::Menu::new();
    masks_menu.append(Some(&gettext("Máscara Assunto")), Some("win.subject-mask"));
    menu.append_section(None, &masks_menu);
    menu.append(Some(&gettext("Sobre o Revela")), Some("win.about"));
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(&menu)
        .tooltip_text(gettext("Menu"))
        .build();
    menu_button.add_css_class("flat");
    if let Some(items) = menu_button.popover() {
        told::name_items(&items);
    }
    tool_bar::fill(
        &header,
        theme::window_buttons().as_deref(),
        &[mark.upcast_ref(), open_button.upcast_ref(), switch.upcast_ref()],
        &[
            mode_switch.upcast_ref(),
            tools_group.upcast_ref(),
            views_group.upcast_ref(),
        ],
        &[auto_button.upcast_ref(), undo.upcast_ref(), redo.upcast_ref()],
        &[export_button.upcast_ref(), menu_button.upcast_ref()],
    );

    let picture = gtk::Picture::new();
    picture.set_content_fit(gtk::ContentFit::Contain);
    picture.set_hexpand(true);
    picture.set_vexpand(true);
    let empty = gtk::Box::new(gtk::Orientation::Vertical, 14);
    empty.set_valign(gtk::Align::Center);
    let empty_label = gtk::Label::new(Some(&gettext("Abra uma foto para começar")));
    empty_label.add_css_class("vazio");
    // or a large text would make the window wider
    empty_label.set_wrap(true);
    empty_label.set_justify(gtk::Justification::Center);
    let empty_button = gtk::Button::with_label(&gettext("Abrir foto…"));
    empty_button.set_action_name(Some("win.open"));
    empty_button.set_halign(gtk::Align::Center);
    empty.append(&empty_label);
    empty.append(&empty_button);
    let stack = gtk::Stack::new();
    stack.add_named(&empty, Some("vazio"));
    stack.add_named(&picture, Some("foto"));
    let notice = gtk::Label::new(None);
    notice.set_wrap(true);
    // a path has no spaces to break it at, and a hyphen there would be read as part of it
    notice.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    let plain = gtk::pango::AttrList::new();
    plain.insert(gtk::pango::AttrInt::new_insert_hyphens(false));
    notice.set_attributes(Some(&plain));
    notice.set_visible(false);
    // what of it does not fit in the window is reached by scrolling, which has a stop of the keyboard only then
    let notice_scroll = gtk::ScrolledWindow::builder()
        .child(&notice)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_width(true)
        .propagate_natural_height(true)
        .overlay_scrolling(false)
        .build();
    notice_scroll.add_css_class("aviso");
    notice_scroll.update_relation(&[gtk::accessible::Relation::LabelledBy(&[notice.upcast_ref()])]);
    notice
        .bind_property("visible", &notice_scroll, "visible")
        .sync_create()
        .build();
    let long = notice_scroll.vadjustment();
    // not `focusable`: a scroller that is not that still stops the Tab that comes to it
    long.connect_changed(glib::clone!(
        #[weak]
        notice_scroll,
        move |a| notice_scroll.set_can_focus(a.upper() > a.page_size())
    ));
    // the arrows read it, where the window's own would leave it for another control
    let arrows = gtk::EventControllerKey::new();
    arrows.connect_key_pressed(glib::clone!(
        #[weak]
        notice_scroll,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, key, _, _| {
            let way = match key {
                gdk::Key::Up => gtk::ScrollType::StepUp,
                gdk::Key::Down => gtk::ScrollType::StepDown,
                _ => return glib::Propagation::Proceed,
            };
            notice_scroll.emit_by_name::<bool>("scroll-child", &[&way, &false]);
            glib::Propagation::Stop
        }
    ));
    notice_scroll.add_controller(arrows);
    // another message begins at its first line
    notice.connect_label_notify(move |_| long.set_value(0.0));
    let frame = gtk::DrawingArea::new();
    frame.set_visible(false);
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&stack));
    overlay.add_overlay(&frame);
    // the handles of the masks: drawn over the photo, never in the way of the pointer
    let mask_frame = gtk::DrawingArea::new();
    mask_frame.set_can_target(false);
    overlay.add_overlay(&mask_frame);
    // the outlines of the healing corrections, the same way
    let heal_frame = gtk::DrawingArea::new();
    heal_frame.set_can_target(false);
    overlay.add_overlay(&heal_frame);
    overlay.set_hexpand(true);
    overlay.set_vexpand(true);
    // under the photo, at the right: the file's name and size, quiet
    let info = gtk::Label::new(None);
    info.add_css_class("info-foto");
    info.set_halign(gtk::Align::End);
    info.set_ellipsize(gtk::pango::EllipsizeMode::Start);
    let surround = gtk::Box::new(gtk::Orientation::Vertical, 0);
    surround.add_css_class("fundo");
    surround.set_hexpand(true);
    surround.append(&overlay);
    let strip = strip::Strip::new(glib::user_config_dir().join("revela").join("faixa.toml"));
    surround.append(&strip.root);
    let tip = gtk::Label::new(Some(&gettext(
        "Dê um duplo clique numa barra para voltá-la ao padrão.",
    )));
    tip.add_css_class("info-foto");
    tip.set_xalign(0.0);
    tip.set_hexpand(true);
    tip.set_wrap(true);
    // it asks for this much and takes what is left: the name of the photo comes first (our own design)
    tip.set_max_width_chars(20);
    let proof = proof_window::Proof::new(glib::user_config_dir().join("revela").join("prova.toml"));
    let of_the_photo = gtk::Box::new(gtk::Orientation::Horizontal, under_photo::GAP);
    of_the_photo.set_halign(gtk::Align::End);
    of_the_photo.append(&proof.note);
    of_the_photo.append(&info);
    surround.append(&under_photo::new(&tip, &of_the_photo));

    // The right column: the histogram, fixed at the top, then the tabs Revelar and Recortar.
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 2);
    panel.add_css_class("painel");
    // The buttons that put a section back to its defaults, each with what the section holds.
    type Reset = fn(&mut Edits);
    let mut resets: Vec<(gtk::Button, Reset)> = vec![];
    let scopes = scopes::Scopes::new(glib::user_config_dir().join("revela").join("escopo.toml"));
    let mut targets: Vec<palette::Target> = vec![];
    let mut sliders = vec![];
    // The left column: the look's intensity at the top, then the looks (added below).
    let left = gtk::Box::new(gtk::Orientation::Vertical, 2);
    left.add_css_class("coluna-looks");
    let (scale, value) = slider_row(&left, &gettext("Intensidade"), 0.0, 1.0);
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.look.as_ref().map_or(1.0, |l| l.intensity)),
        set: Box::new(|e, v| {
            if let Some(l) = e.look.as_mut() {
                l.intensity = v;
            }
        }),
        default: 1.0,
        shown: percent,
    });
    let groups: [(
        String,
        Vec<(String, f64, f64, fn(&Edits) -> f32, fn(&mut Edits, f32))>,
    ); 2] = [
        (
            gettext("Luz"),
            vec![
                (
                    gettext("Exposição"),
                    -5.0,
                    5.0,
                    |e| e.exposure,
                    |e, v| e.exposure = v,
                ),
                (
                    gettext("Contraste"),
                    -1.0,
                    1.0,
                    |e| e.contrast,
                    |e, v| e.contrast = v,
                ),
                (
                    gettext("Altas luzes"),
                    -1.0,
                    1.0,
                    |e| e.highlights,
                    |e, v| e.highlights = v,
                ),
                (gettext("Sombras"), -1.0, 1.0, |e| e.shadows, |e, v| e.shadows = v),
                (gettext("Brancos"), -1.0, 1.0, |e| e.whites, |e, v| e.whites = v),
                (gettext("Pretos"), -1.0, 1.0, |e| e.blacks, |e, v| e.blacks = v),
            ],
        ),
        (
            gettext("Cor"),
            vec![
                (
                    gettext("Temperatura"),
                    -1.0,
                    1.0,
                    |e| e.temperature,
                    |e, v| e.temperature = v,
                ),
                (
                    pgettext("white balance", "Matiz"),
                    -1.0,
                    1.0,
                    |e| e.tint,
                    |e, v| e.tint = v,
                ),
                (
                    gettext("Vibração"),
                    -1.0,
                    1.0,
                    |e| e.vibrance,
                    |e, v| e.vibrance = v,
                ),
                (
                    gettext("Saturação"),
                    -1.0,
                    1.0,
                    |e| e.saturation,
                    |e, v| e.saturation = v,
                ),
            ],
        ),
    ];
    // The Auto button is in the bar; it is connected once the state exists.
    for (n, (group, rows)) in groups.into_iter().enumerate() {
        let (open, body, restore_button) = section(&group);
        let reset: fn(&mut Edits) = if n == 0 {
            |e| {
                let d = Edits::default();
                (
                    e.exposure,
                    e.contrast,
                    e.highlights,
                    e.shadows,
                    e.whites,
                    e.blacks,
                ) = (
                    d.exposure,
                    d.contrast,
                    d.highlights,
                    d.shadows,
                    d.whites,
                    d.blacks,
                );
            }
        } else {
            |e| {
                let d = Edits::default();
                (e.temperature, e.tint, e.vibrance, e.saturation) =
                    (d.temperature, d.tint, d.vibrance, d.saturation);
            }
        };
        resets.push((restore_button, reset));
        panel.append(&open);
        add_target(
            &mut targets,
            &open,
            &group,
            None,
            open.upcast_ref(),
            &rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>().join(" "),
        );
        for (j, (name, lo, hi, get, set)) in rows.into_iter().enumerate() {
            let (scale, value) = slider_row(&body, &name, lo, hi);
            add_target(
                &mut targets,
                &open,
                &group,
                Some(name.as_str()),
                scale.upcast_ref(),
                "",
            );
            if n == 1 && j < 2 {
                scale.add_css_class(["cor-temperatura", "cor-matiz"][j]);
            }
            sliders.push(Slider {
                scale,
                value,
                get: Box::new(get),
                set: Box::new(set),
                default: 0.0,
                shown: signed,
            });
        }
    }

    let (curve_open, curve_body, restore_button) = section(&gettext("Curva"));
    resets.push((restore_button, |e| e.curves = Edits::default().curves));
    panel.append(&curve_open);
    add_target(
        &mut targets,
        &curve_open,
        &gettext("Curva"),
        None,
        curve_open.upcast_ref(),
        "",
    );
    // The curve's changes reach the state through this cell, filled once the state exists.
    let late: Rc<RefCell<std::rc::Weak<Ui>>> = Rc::new(RefCell::new(std::rc::Weak::new()));
    let l = late.clone();
    let curve = curve_editor::CurveEditor::new(move |curves| {
        let Some(ui) = l.borrow().upgrade() else { return };
        let mut e = ui.state.borrow().history.current().clone();
        e.curves = curves;
        changed(&ui, e);
    });
    curve_body.append(&curve.root);
    curve_body.append(&hint(&gettext(
        "Arraste um ponto para movê-lo, ou um lugar vazio para criar outro. Duplo clique tira o ponto.",
    )));
    let l = late.clone();
    let presets = {
        let with = |f: fn(&Rc<Ui>, usize) -> Option<gtk::Window>| {
            let l = late.clone();
            Box::new(move |at: usize| {
                if let Some(w) = l.borrow().upgrade().and_then(|ui| f(&ui, at)) {
                    w.present();
                }
            }) as Box<dyn Fn(usize)>
        };
        let l = late.clone();
        looks_strip::PresetActions {
            apply: Box::new(move |at| {
                if let Some(ui) = l.borrow().upgrade() {
                    copy::apply_preset(&ui, at);
                }
            }),
            rename: with(copy::rename_dialog),
            delete: with(copy::delete_dialog),
        }
    };
    let looks = looks_strip::LooksStrip::new(
        move |id, browsing| {
            if let Some(ui) = l.borrow().upgrade() {
                pick_look(&ui, id, browsing);
            }
        },
        presets,
    );
    let l = late.clone();
    looks.on_leave(move || {
        if let Some(ui) = l.borrow().upgrade() {
            settle(&ui);
        }
    });

    // HSL: one control per band of colour, for the property chosen above them.
    let (hsl_open, hsl_body, restore_button) = section(&gettext("HSL"));
    resets.push((restore_button, |e| e.hsl = Edits::default().hsl));
    panel.append(&hsl_open);
    let props = [gettext("Matiz"), gettext("Saturação"), gettext("Luminância")];
    let hsl_mode = gtk::DropDown::from_strings(&props.iter().map(String::as_str).collect::<Vec<_>>());
    hsl_mode.update_property(&[gtk::accessible::Property::Label(&gettext("Propriedade do HSL"))]);
    hsl_body.append(&hsl_mode);
    let bands = [
        gettext("Vermelho"),
        gettext("Laranja"),
        gettext("Amarelo"),
        gettext("Verde"),
        gettext("Ciano"),
        gettext("Azul"),
        gettext("Roxo"),
        gettext("Magenta"),
    ];
    add_target(
        &mut targets,
        &hsl_open,
        &gettext("HSL"),
        None,
        hsl_open.upcast_ref(),
        &format!("{} {}", props.join(" "), bands.join(" ")),
    );
    let mut band_scales = vec![];
    for (i, name) in bands.iter().enumerate() {
        let (scale, value) = slider_row(&hsl_body, name, -1.0, 1.0);
        scale.add_css_class(&cores::hsl_class(0, i));
        band_scales.push(scale.clone());
        let (m1, m2) = (hsl_mode.clone(), hsl_mode.clone());
        sliders.push(Slider {
            scale,
            value,
            get: Box::new(move |e| {
                [e.hsl.hue, e.hsl.saturation, e.hsl.luminance][m1.selected().min(2) as usize][i]
            }),
            set: Box::new(move |e, v| hsl_row(e, m2.selected())[i] = v),
            default: 0.0,
            shown: signed,
        });
    }
    let l = late.clone();
    hsl_mode.connect_selected_notify(move |mode| {
        // each band's track shows what the chosen property does to its colour
        for (i, scale) in band_scales.iter().enumerate() {
            for p in 0..3 {
                scale.remove_css_class(&cores::hsl_class(p, i));
            }
            scale.add_css_class(&cores::hsl_class(mode.selected(), i));
        }
        if let Some(ui) = l.borrow().upgrade() {
            set_sliders(&ui);
        }
    });

    // Colour grading: a hue and a strength for each range of tones, a swatch of the colour
    // beside its name, then Balance and Blending.
    let (grading_open, grading_body, restore_button) = section(&gettext("Color grading"));
    resets.push((restore_button, |e| e.grading = Edits::default().grading));
    panel.append(&grading_open);
    add_target(
        &mut targets,
        &grading_open,
        &gettext("Color grading"),
        None,
        grading_open.upcast_ref(),
        &format!(
            "{} {} {} {} {}",
            gettext("Sombras"),
            gettext("Meios-tons"),
            gettext("Altas luzes"),
            gettext("Equilíbrio"),
            gettext("Mistura")
        ),
    );
    let mut swatches = vec![];
    for (i, name) in [gettext("Sombras"), gettext("Meios-tons"), gettext("Altas luzes")]
        .iter()
        .enumerate()
    {
        let (scale, value) = slider_row(&grading_body, name, 0.0, 360.0);
        scale.set_increments(1.0, 15.0);
        scale.set_has_origin(false);
        scale.add_css_class("cor-roda");
        let swatch = gtk::DrawingArea::builder()
            .content_width(14)
            .content_height(14)
            .valign(gtk::Align::Center)
            .build();
        let l = late.clone();
        swatch.set_draw_func(move |_, cr, w, h| {
            let Some(ui) = l.borrow().upgrade() else { return };
            let t = tints(ui.state.borrow().history.current())[i];
            let [r, g, b] = revela_render::oklch_to_srgb(0.72, 0.02 + 0.12 * t.strength, t.hue);
            cr.arc(
                w as f64 / 2.0,
                h as f64 / 2.0,
                w.min(h) as f64 / 2.0 - 1.0,
                0.0,
                std::f64::consts::TAU,
            );
            cr.set_source_rgb(r as f64, g as f64, b as f64);
            let _ = cr.fill();
        });
        if let Some(row) = value.parent().and_downcast::<gtk::Box>() {
            row.prepend(&swatch);
        }
        swatches.push(swatch);
        sliders.push(Slider {
            scale,
            value,
            get: Box::new(move |e| tints(e)[i].hue),
            set: Box::new(move |e, v| tint(e, i).hue = v),
            default: 0.0,
            shown: degrees,
        });
        let (scale, value) = slider_row(&grading_body, &gettext("Força"), 0.0, 1.0);
        sliders.push(Slider {
            scale,
            value,
            get: Box::new(move |e| tints(e)[i].strength),
            set: Box::new(move |e, v| tint(e, i).strength = v),
            default: 0.0,
            shown: amount,
        });
    }
    let (scale, value) = slider_row(&grading_body, &gettext("Equilíbrio"), -1.0, 1.0);
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.grading.balance),
        set: Box::new(|e, v| e.grading.balance = v),
        default: 0.0,
        shown: signed,
    });
    let (scale, value) = slider_row(&grading_body, &gettext("Mistura"), 0.0, 1.0);
    let blending = revela_ajustes::Grading::default().blending;
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.grading.blending),
        set: Box::new(|e, v| e.grading.blending = v),
        default: blending,
        shown: amount,
    });

    // Detail: sharpening and its radius, texture, clarity, dehaze, then noise reduction.
    let (detail_open, detail_body, restore_button) = section(&gettext("Detalhe"));
    resets.push((restore_button, |e| e.detail = Edits::default().detail));
    panel.append(&detail_open);
    let detail_names = [
        "Nitidez",
        "Raio",
        "Textura",
        "Claridade",
        "Neblina",
        "Redução de ruído",
        "Ruído de cor",
    ]
    .map(gettext);
    add_target(
        &mut targets,
        &detail_open,
        &gettext("Detalhe"),
        None,
        detail_open.upcast_ref(),
        &detail_names.join(" "),
    );
    let (scale, value) = slider_row(&detail_body, &gettext("Nitidez"), 0.0, 1.0);
    add_target(
        &mut targets,
        &detail_open,
        &gettext("Detalhe"),
        Some(gettext("Nitidez").as_str()),
        scale.upcast_ref(),
        "",
    );
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.detail.sharpening),
        set: Box::new(|e, v| e.detail.sharpening = v),
        default: 0.0,
        shown: amount,
    });
    let radius = revela_ajustes::Detail::default().radius;
    let (scale, value) = slider_row(&detail_body, &gettext("Raio"), 0.5, 3.0);
    add_target(
        &mut targets,
        &detail_open,
        &gettext("Detalhe"),
        Some(gettext("Raio").as_str()),
        scale.upcast_ref(),
        "",
    );
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.detail.radius),
        set: Box::new(|e, v| e.detail.radius = v),
        default: radius,
        shown: pixels,
    });
    let (scale, value) = slider_row(&detail_body, &gettext("Textura"), -1.0, 1.0);
    add_target(
        &mut targets,
        &detail_open,
        &gettext("Detalhe"),
        Some(gettext("Textura").as_str()),
        scale.upcast_ref(),
        "",
    );
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.detail.texture),
        set: Box::new(|e, v| e.detail.texture = v),
        default: 0.0,
        shown: signed,
    });
    let (scale, value) = slider_row(&detail_body, &gettext("Claridade"), -1.0, 1.0);
    add_target(
        &mut targets,
        &detail_open,
        &gettext("Detalhe"),
        Some(gettext("Claridade").as_str()),
        scale.upcast_ref(),
        "",
    );
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.detail.clarity),
        set: Box::new(|e, v| e.detail.clarity = v),
        default: 0.0,
        shown: signed,
    });
    let (scale, value) = slider_row(&detail_body, &gettext("Neblina"), -1.0, 1.0);
    add_target(
        &mut targets,
        &detail_open,
        &gettext("Detalhe"),
        Some(gettext("Neblina").as_str()),
        scale.upcast_ref(),
        "",
    );
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.detail.dehaze),
        set: Box::new(|e, v| e.detail.dehaze = v),
        default: 0.0,
        shown: signed,
    });
    let (scale, value) = slider_row(&detail_body, &gettext("Redução de ruído"), 0.0, 1.0);
    add_target(
        &mut targets,
        &detail_open,
        &gettext("Detalhe"),
        Some(gettext("Redução de ruído").as_str()),
        scale.upcast_ref(),
        "",
    );
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.detail.noise),
        set: Box::new(|e, v| e.detail.noise = v),
        default: 0.0,
        shown: amount,
    });
    let (scale, value) = slider_row(&detail_body, &gettext("Ruído de cor"), 0.0, 1.0);
    add_target(
        &mut targets,
        &detail_open,
        &gettext("Detalhe"),
        Some(gettext("Ruído de cor").as_str()),
        scale.upcast_ref(),
        "",
    );
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.detail.colour_noise),
        set: Box::new(|e, v| e.detail.colour_noise = v),
        default: 0.0,
        shown: amount,
    });

    // Lens: the camera's own correction, the distortion, the lens's vignette and the fringes.
    let (lens_open, lens_body, restore_button) = section(&gettext("Lente"));
    resets.push((restore_button, |e| e.lens = Edits::default().lens));
    panel.append(&lens_open);
    let lens_names = [
        gettext("Usar a correção da câmera"),
        gettext("Distorção"),
        gettext("Vinheta da lente"),
        gettext("Quantidade"),
        gettext("Ponto médio"),
        gettext("Franjas"),
        gettext("Roxo"),
        gettext("Verde"),
        gettext("Automático"),
    ];
    add_target(
        &mut targets,
        &lens_open,
        &gettext("Lente"),
        None,
        lens_open.upcast_ref(),
        &lens_names.join(" "),
    );
    let camera = check_in_a_column(&gettext("Usar a correção da câmera"));
    camera.add_css_class("controle");
    lens_body.append(&camera);
    add_target(
        &mut targets,
        &lens_open,
        &gettext("Lente"),
        Some(gettext("Usar a correção da câmera").as_str()),
        camera.upcast_ref(),
        &gettext("Correção da lente"),
    );
    let camera_hint = hint(&gettext("Esta foto não traz a correção da lente."));
    lens_body.append(&camera_hint);
    let lens0 = revela_ajustes::Lens::default();
    let (scale, value) = slider_row(&lens_body, &gettext("Distorção"), -1.0, 1.0);
    add_target(
        &mut targets,
        &lens_open,
        &gettext("Lente"),
        Some(gettext("Distorção").as_str()),
        scale.upcast_ref(),
        "",
    );
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.lens.distortion),
        set: Box::new(|e, v| e.lens.distortion = v),
        default: 0.0,
        shown: hundred,
    });
    lens_body.append(&caption(&gettext("Vinheta da lente")));
    let (scale, value) = slider_row(&lens_body, &gettext("Quantidade"), -1.0, 1.0);
    add_target(
        &mut targets,
        &lens_open,
        &gettext("Lente"),
        Some(gettext("Vinheta da lente").as_str()),
        scale.upcast_ref(),
        "",
    );
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.lens.vignette),
        set: Box::new(|e, v| e.lens.vignette = v),
        default: 0.0,
        shown: hundred,
    });
    let (scale, value) = slider_row(&lens_body, &gettext("Ponto médio"), 0.0, 1.0);
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.lens.midpoint),
        set: Box::new(|e, v| e.lens.midpoint = v),
        default: lens0.midpoint,
        shown: hundred_up,
    });
    lens_body.append(&caption(&gettext("Franjas")));
    let fringes_auto = gtk::Button::with_label(&gettext("Automático"));
    fringes_auto.set_tooltip_text(Some(&gettext("Mede as bordas da foto e escolhe quanto tirar")));
    lens_body.append(&fringes_auto);
    add_target(
        &mut targets,
        &lens_open,
        &gettext("Lente"),
        Some(format!("{}: {}", gettext("Franjas"), gettext("Automático")).as_str()),
        fringes_auto.upcast_ref(),
        &gettext("Aberração cromática"),
    );
    for (name, get, set) in [
        (
            gettext("Roxo"),
            (|e: &Edits| e.lens.purple) as fn(&Edits) -> f32,
            (|e: &mut Edits, v| e.lens.purple = v) as fn(&mut Edits, f32),
        ),
        (gettext("Verde"), |e| e.lens.green, |e, v| e.lens.green = v),
    ] {
        let (scale, value) = slider_row(&lens_body, &name, 0.0, 1.0);
        add_target(
            &mut targets,
            &lens_open,
            &gettext("Lente"),
            Some(format!("{} {}", gettext("Franjas"), name).as_str()),
            scale.upcast_ref(),
            "",
        );
        sliders.push(Slider {
            scale,
            value,
            get: Box::new(get),
            set: Box::new(set),
            default: 0.0,
            shown: hundred_up,
        });
    }
    let lens_tools = LensTools {
        camera,
        hint: camera_hint,
        fringes_auto,
    };

    // Effects: grain, then the vignette, each control with its own starting value.
    let (effects_open, effects_body, restore_button) = section(&gettext("Efeitos"));
    resets.push((restore_button, |e| {
        let d = Edits::default();
        (e.grain, e.vignette) = (d.grain, d.vignette);
    }));
    panel.append(&effects_open);
    add_target(
        &mut targets,
        &effects_open,
        &gettext("Efeitos"),
        None,
        effects_open.upcast_ref(),
        &[gettext("Grão"), gettext("Vinheta")].join(" "),
    );
    let grain0 = revela_ajustes::Grain::default();
    let vig0 = revela_ajustes::Vignette::default();
    type Get = fn(&Edits) -> f32;
    type Set = fn(&mut Edits, f32);
    let effects: [(String, f64, f64, Get, Set, f32, fn(f32) -> String); 5] = [
        (
            gettext("Grão"),
            0.0,
            1.0,
            |e| e.grain.amount,
            |e, v| e.grain.amount = v,
            grain0.amount,
            amount,
        ),
        (
            gettext("Tamanho do grão"),
            0.0,
            1.0,
            |e| e.grain.size,
            |e, v| e.grain.size = v,
            grain0.size,
            amount,
        ),
        (
            gettext("Vinheta"),
            -1.0,
            1.0,
            |e| e.vignette.amount,
            |e, v| e.vignette.amount = v,
            vig0.amount,
            signed,
        ),
        (
            gettext("Ponto médio"),
            0.0,
            1.0,
            |e| e.vignette.midpoint,
            |e, v| e.vignette.midpoint = v,
            vig0.midpoint,
            amount,
        ),
        (
            gettext("Suavidade"),
            0.0,
            1.0,
            |e| e.vignette.feather,
            |e, v| e.vignette.feather = v,
            vig0.feather,
            amount,
        ),
    ];
    for (name, lo, hi, get, set, default, shown) in effects {
        let (scale, value) = slider_row(&effects_body, &name, lo, hi);
        add_target(
            &mut targets,
            &effects_open,
            &gettext("Efeitos"),
            Some(name.as_str()),
            scale.upcast_ref(),
            "",
        );
        sliders.push(Slider {
            scale,
            value,
            get: Box::new(get),
            set: Box::new(set),
            default,
            shown,
        });
    }

    // The masks, made last so the places of the controls above stay in the list, then moved to the top of the panel.
    let masks = masks_tool::build(&panel, &mut sliders, &mut targets, &mut resets, mask_frame);
    panel.reorder_child_after(&masks.section, None::<&gtk::Widget>);
    // the healing right after them: the two tools that draw over the photo
    let healing = healing_tool::build(&panel, &mut sliders, &mut targets, &mut resets, heal_frame);
    panel.reorder_child_after(&healing.section, Some(&masks.section));

    // The Simple mode's bars: the same edits as the panel's, each on a scale of its own, after the
    // panel's so their places in the list stay.
    let l = late.clone();
    let simple = simple::SimpleBar::new(move |id| {
        if let Some(ui) = l.borrow().upgrade() {
            pick_look(&ui, id, false);
        }
    });
    let (scale, value) = slider_row(&simple.intensity, &gettext("Intensidade"), 0.0, 1.0);
    sliders.push(Slider {
        scale,
        value,
        get: Box::new(|e| e.look.as_ref().map_or(1.0, |l| l.intensity)),
        set: Box::new(|e, v| {
            if let Some(l) = e.look.as_mut() {
                l.intensity = v;
            }
        }),
        default: 1.0,
        shown: percent,
    });
    let bars: [(String, f64, f64, Get, Set); 4] = [
        (gettext("Luz"), -5.0, 5.0, |e| e.exposure, |e, v| e.exposure = v),
        (
            gettext("Contraste"),
            -1.0,
            1.0,
            |e| e.contrast,
            |e, v| e.contrast = v,
        ),
        (
            gettext("Cor"),
            -1.0,
            1.0,
            |e| e.temperature,
            |e, v| e.temperature = v,
        ),
        (
            gettext("Saturação"),
            -1.0,
            1.0,
            |e| e.saturation,
            |e, v| e.saturation = v,
        ),
    ];
    for (n, (name, lo, hi, get, set)) in bars.into_iter().enumerate() {
        let (scale, value) = slider_row(&simple.bars[n / 2], &name, lo, hi);
        if n == 2 {
            scale.add_css_class("cor-temperatura");
        }
        sliders.push(Slider {
            scale,
            value,
            get: Box::new(get),
            set: Box::new(set),
            default: 0.0,
            shown: signed,
        });
    }

    // the bar goes right under the photo, over the thumbnails' strip
    surround.insert_child_after(&simple.root, Some(&overlay));

    // Revelar scrolls; Recortar holds the crop tool, the same mode as before.
    let tabs = gtk::Stack::new();
    let develop_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&panel)
        .build();
    tabs.add_titled(&develop_scroll, Some("revelar"), &gettext("Revelar"));
    let crop_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    crop_box.add_css_class("painel");
    let crop = crop_panel(&crop_box, frame, tabs.clone());
    tabs.add_titled(&crop_box, Some("recortar"), &gettext("Recortar"));
    tabs.set_vexpand(true);
    let switcher = gtk::StackSwitcher::new();
    switcher.set_stack(Some(&tabs));
    switcher.set_halign(gtk::Align::Center);
    switcher.add_css_class("abas");
    scopes.root.set_margin_top(12);
    scopes.root.set_margin_start(12);
    scopes.root.set_margin_end(12);
    switcher.set_margin_top(10);
    switcher.set_margin_bottom(4);
    let right = gtk::Box::new(gtk::Orientation::Vertical, 0);
    right.add_css_class("painel-vidro");
    right.set_width_request(320);
    right.append(&scopes.root);
    right.append(&switcher);
    right.append(&tabs);

    left.append(&looks.root);
    left.append(&hint(&gettext(
        "Cada look muda o tom e a cor da foto. A Intensidade decide quanto.",
    )));
    left.set_width_request(204);
    let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    body.set_vexpand(true);
    body.append(&left);
    body.append(&surround);
    body.append(&right);
    // the notice is over the three columns, at the foot of the photo: beside the photo there may be no room for it
    let develop = gtk::Overlay::new();
    develop.set_child(Some(&body));
    develop.add_overlay(&notice_scroll);
    develop.connect_get_child_position(glib::clone!(
        #[strong]
        overlay,
        move |all, w| {
            let place = overlay.compute_bounds(all)?;
            let room = (place.width() as i32).max(NOTICE_WIDTH).min(all.width());
            let (min, natural, ..) = w.measure(gtk::Orientation::Horizontal, -1);
            let width = natural.min(room).max(min);
            let (_, height, ..) = w.measure(gtk::Orientation::Vertical, width);
            let height = height.min(all.height());
            let x = (place.x() + (place.width() - width as f32) / 2.0) as i32;
            let y = (place.y() + place.height()) as i32 - height;
            Some(gdk::Rectangle::new(
                x.min(all.width() - width).max(0),
                y.max(0),
                width,
                height,
            ))
        }
    ));
    let library = library_view::Library::new(&window);
    let views = gtk::Stack::new();
    views.set_vexpand(true);
    views.add_named(&develop, Some("revelar"));
    views.add_named(&library.root, Some("biblioteca"));
    let cull = cull::CullView::new();
    views.add_named(&cull.root, Some("cull"));
    let compare = compare::CompareView::new();
    views.add_named(&compare.root, Some("compare"));
    let survey = survey::SurveyView::new();
    views.add_named(&survey.root, Some("survey"));
    let develop_only: Vec<gtk::Widget> = [&mode_switch, &tools_group, &views_group]
        .map(|g| g.clone().upcast())
        .into_iter()
        .chain([
            auto_button.clone().upcast(),
            undo.clone().upcast(),
            redo.clone().upcast(),
            export_button.clone().upcast(),
        ])
        .collect();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&header);
    content.append(&views);
    // the edits that are in a copy, until it is read
    let kept_text = gtk::Label::new(None);
    kept_text.set_hexpand(true);
    kept_text.set_xalign(0.0);
    kept_text.set_wrap(true);
    kept_text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    kept_text.set_attributes(Some(&plain));
    let kept_close = close_button();
    let kept_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    kept_bar.add_css_class("rodape-grade");
    kept_bar.set_visible(false);
    // some six lines of it at once (our own design): a path may be long
    kept_bar.append(
        &gtk::ScrolledWindow::builder()
            .child(&kept_text)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(120)
            .build(),
    );
    kept_bar.append(&kept_close);
    content.append(&kept_bar);
    // the notice of a batch paste: what was done, and the way back
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bar.add_css_class("rodape-grade");
    bar.set_visible(false);
    let bar_text = gtk::Label::new(None);
    bar_text.set_hexpand(true);
    bar_text.set_xalign(0.0);
    bar_text.set_wrap(true);
    bar_text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    bar_text.set_attributes(Some(&plain));
    let bar_undo = gtk::Button::with_label(&gettext("Desfazer"));
    let bar_close = close_button();
    let export_bar = batch_export::Bar::new();
    bar.append(&bar_text);
    for w in export_bar.widgets() {
        bar.append(&w);
    }
    for w in [bar_undo.upcast_ref::<gtk::Widget>(), bar_close.upcast_ref()] {
        bar.append(w);
    }
    // beside a text of many lines
    for w in export_bar.widgets().iter().chain([
        bar_undo.upcast_ref(),
        bar_close.upcast_ref(),
        kept_close.upcast_ref(),
    ]) {
        w.set_valign(gtk::Align::Center);
    }
    content.append(&bar);
    // the command palette lies over the top of the window
    let palette = palette::Palette::new(glib::user_config_dir().join("revela").join("recentes.toml"));
    let over = gtk::Overlay::new();
    over.set_child(Some(&content));
    over.add_overlay(&palette.root);
    window.set_child(Some(&over));

    let ui = Rc::new(Ui {
        window: window.clone(),
        curve,
        scopes,
        targets,
        palette,
        picture,
        stack,
        notice,
        title: info,
        sliders,
        looks,
        simple,
        left,
        right,
        mode: Cell::new(simple::load_mode(&mode_file())),
        mode_buttons: [simple_button, pro_button],
        auto_button,
        swatches,
        crop,
        lens: lens_tools,
        masks,
        healing,
        views,
        library,
        strip,
        cull,
        compare,
        survey,
        cull_from_library: Cell::new(false),
        compare_from_library: Cell::new(false),
        opening: Arc::default(),
        asked_photo: Default::default(),
        exporting: Default::default(),
        asking: Default::default(),
        answered: Default::default(),
        closed: Default::default(),
        writing: Default::default(),
        closing: Default::default(),
        unsaved: Default::default(),
        stayed: Default::default(),
        lost: Default::default(),
        asked_for: Cell::default(),
        place_wait: RefCell::default(),
        slow: RefCell::new(drawn_by_processor(&worker).then(by_processor)),
        overtaken: Default::default(),
        swapped: Default::default(),
        kept_bar: kept_bar.clone(),
        kept_text,
        card_told: Default::default(),
        announced: RefCell::default(),
        announcing: Cell::new(false),
        kept_said: RefCell::default(),
        told_elsewhere: Cell::new(false),
        edits_read: Cell::new(None),
        marks_told: Default::default(),
        marks_telling: Default::default(),
        notices_told: Default::default(),
        marks_below: Default::default(),
        marks_watched: Default::default(),
        marking: Default::default(),
        marks_unheard: Default::default(),
        unmarked: Default::default(),
        copies: Default::default(),
        arrived: Cell::new(0),
        readers: Arc::default(),
        slow_said: RefCell::default(),
        view_buttons: [library_button, develop_button],
        develop_only,
        copied: RefCell::new(None),
        undo_batch: RefCell::new(Vec::new()),
        pastes: Default::default(),
        copying: Cell::new(0),
        bar: bar.clone(),
        bar_text,
        bar_undo: bar_undo.clone(),
        export_bar,
        export_button: export_button.clone(),
        proof,
        presets: RefCell::new(Vec::new()),
        state: RefCell::new(State {
            worker,
            photo: None,
            not_opened: None,
            exif: None,
            file: None,
            history: History::default(),
            maps: vec![],
            lost_at: None,
            drawn: true,
            lost: false,
            maps_sent: Some(vec![]),
            settling_from: None,
            settle_timer: None,
            serial: 0,
            quiet: false,
            view: View::Edited,
            space_down: None,
            size: (1, 1),
            cropping: None,
            zoom: None,
            source_lens: false,
            points_moved: false,
            lens_calibration: false,
            pointer: None,
            pan: None,
            panned: false,
        }),
    });

    *late.borrow_mut() = Rc::downgrade(&ui);
    if ui.slow.borrow().is_some() {
        say_kept(&ui);
    }
    let weak = Rc::downgrade(&ui);
    kept_close.connect_clicked(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.overtaken.take();
            ui.slow.take();
            // closed, it was read
            ui.copies
                .borrow_mut()
                .retain(|(file, kept)| in_notice(&ui, file, kept));
            for m in ui.marks_below.take() {
                marks_read(&ui, &m.refused);
            }
            say_kept(&ui);
        }
    });
    let weak = Rc::downgrade(&ui);
    bar_undo.connect_clicked(move |_| {
        if let Some(ui) = weak.upgrade() {
            copy::undo_batch(&ui);
        }
    });
    let weak = Rc::downgrade(&ui);
    bar_close.connect_clicked(move |_| {
        bar.set_visible(false);
        if let Some(ui) = weak.upgrade() {
            copy::bar_closed(&ui);
        }
    });
    batch_export::wire(&ui);
    copy::reload_presets(&ui);
    for (i, b) in ui.view_buttons.iter().enumerate() {
        let weak = Rc::downgrade(&ui);
        b.connect_toggled(move |b| {
            if let (true, Some(ui)) = (b.is_active(), weak.upgrade()) {
                show_view(&ui, i == 0);
            }
        });
    }
    let weak = Rc::downgrade(&ui);
    ui.library.on_mark(move |photos, change| {
        if let Some(ui) = weak.upgrade() {
            marking::give(&ui, photos, None, change);
        }
    });
    // what the notice says no more, or not where the person is, goes to the line
    let weak = Rc::downgrade(&ui);
    let say = move || {
        if let Some(ui) = weak.upgrade() {
            say_kept(&ui);
        }
    };
    ui.notice.connect_label_notify(glib::clone!(
        #[strong]
        say,
        move |_| say()
    ));
    ui.notice.connect_map(glib::clone!(
        #[strong]
        say,
        move |_| say()
    ));
    ui.notice.connect_unmap(move |_| say());
    let weak = Rc::downgrade(&ui);
    let tell = move || {
        if let Some(ui) = weak.upgrade() {
            announce(&ui);
        }
    };
    // the notice's words and its coming are followed above, by what writes the line
    ui.kept_bar.connect_map(glib::clone!(
        #[strong]
        tell,
        move |_| tell()
    ));
    ui.window.connect_is_active_notify(glib::clone!(
        #[strong]
        tell,
        move |_| tell()
    ));
    ui.notice.connect_visible_notify(move |_| tell());
    let weak = Rc::downgrade(&ui);
    ui.library.on_open(move |path| {
        if let Some(ui) = weak.upgrade() {
            // the strip walks what the grid shows, in its order
            ui.strip.set_items(ui.library.sequence(), &path);
            open_photo(&ui, path);
        }
    });
    let weak = Rc::downgrade(&ui);
    ui.strip.on_pick(move |path| {
        if let Some(ui) = weak.upgrade() {
            open_photo(&ui, path);
        }
    });
    for auto in [&ui.auto_button, &ui.simple.auto] {
        let weak = Rc::downgrade(&ui);
        auto.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                auto_apply(&ui);
            }
        });
    }
    for (b, mode) in ui
        .mode_buttons
        .iter()
        .zip([simple::Mode::Simple, simple::Mode::Pro])
    {
        let weak = Rc::downgrade(&ui);
        b.connect_toggled(move |b| {
            if let (true, Some(ui)) = (b.is_active(), weak.upgrade()) {
                set_mode(&ui, mode);
            }
        });
    }
    for (i, s) in ui.sliders.iter().enumerate() {
        let weak = Rc::downgrade(&ui);
        s.scale.connect_value_changed(move |scale| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.state.borrow().quiet {
                return;
            }
            let mut e = ui.state.borrow().history.current().clone();
            (ui.sliders[i].set)(&mut e, scale.value() as f32);
            changed(&ui, e);
        });
        // A double click puts the control back at its default.
        let scale = s.scale.clone();
        let default = s.default as f64;
        double_click::on_double_click(&s.scale, move |_, _| scale.set_value(default));
    }

    for (button, reset) in resets {
        let weak = Rc::downgrade(&ui);
        button.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                restore(&ui, reset);
            }
        });
    }
    connect_crop(&ui);
    connect_lens(&ui);
    masks_tool::connect(&ui);
    healing_tool::connect(&ui);
    let weak = Rc::downgrade(&ui);
    ui.scopes.on_clip(move || {
        if let Some(ui) = weak.upgrade() {
            request(&ui);
        }
    });
    let actions = [
        ("open", Box::new(|ui: &Rc<Ui>| choose(ui)) as Box<dyn Fn(&Rc<Ui>)>),
        ("undo", Box::new(|ui: &Rc<Ui>| step(ui, true))),
        ("redo", Box::new(|ui: &Rc<Ui>| step(ui, false))),
        (
            "export",
            Box::new(|ui: &Rc<Ui>| {
                export_dialog(ui);
            }),
        ),
        ("zoom-in", Box::new(|ui: &Rc<Ui>| zoom_by(ui, view::STEP))),
        ("zoom-out", Box::new(|ui: &Rc<Ui>| zoom_by(ui, 1.0 / view::STEP))),
        ("zoom-fit", Box::new(|ui: &Rc<Ui>| zoom_fit(ui))),
        ("zoom-100", Box::new(|ui: &Rc<Ui>| zoom_to(ui, |_| 1.0))),
        ("zoom-toggle", Box::new(|ui: &Rc<Ui>| zoom_toggle(ui))),
        ("crop", Box::new(|ui: &Rc<Ui>| toggle_crop(ui))),
        ("split", Box::new(|ui: &Rc<Ui>| toggle_view(ui, View::Split))),
        ("compare", Box::new(|ui: &Rc<Ui>| toggle_view(ui, View::Original))),
        ("about", Box::new(|ui: &Rc<Ui>| about(ui))),
        (
            "copy-edits",
            Box::new(|ui: &Rc<Ui>| {
                copy::copy_dialog(ui, |w| w.present());
            }),
        ),
        ("paste-edits", Box::new(|ui: &Rc<Ui>| copy::paste(ui))),
        (
            "save-preset",
            Box::new(|ui: &Rc<Ui>| {
                copy::save_preset_dialog(ui, |w| w.present());
            }),
        ),
        ("clipping", Box::new(|ui: &Rc<Ui>| ui.scopes.toggle_clip())),
        ("waveform", Box::new(|ui: &Rc<Ui>| ui.scopes.toggle_wave())),
        // the views and modes of the window, which the keys and the buttons reach too
        ("view-library", Box::new(|ui: &Rc<Ui>| show_view(ui, true))),
        ("view-develop", Box::new(|ui: &Rc<Ui>| show_view(ui, false))),
        (
            "mode-simple",
            Box::new(|ui: &Rc<Ui>| set_mode(ui, simple::Mode::Simple)),
        ),
        (
            "mode-pro",
            Box::new(|ui: &Rc<Ui>| set_mode(ui, simple::Mode::Pro)),
        ),
        (
            "cull",
            Box::new(|ui: &Rc<Ui>| press(ui, gdk::Key::c, gdk::ModifierType::empty())),
        ),
        (
            "compare-many",
            Box::new(|ui: &Rc<Ui>| press(ui, gdk::Key::C, gdk::ModifierType::SHIFT_MASK)),
        ),
        (
            "survey",
            Box::new(|ui: &Rc<Ui>| press(ui, gdk::Key::n, gdk::ModifierType::empty())),
        ),
        ("masks", Box::new(|ui: &Rc<Ui>| masks_tool::toggle(ui))),
        ("healing", Box::new(|ui: &Rc<Ui>| healing_tool::toggle(ui))),
        (
            "mask-linear",
            Box::new(|ui: &Rc<Ui>| masks_tool::add_action(ui, masks_tool::Kind::Linear)),
        ),
        (
            "mask-radial",
            Box::new(|ui: &Rc<Ui>| masks_tool::add_action(ui, masks_tool::Kind::Radial)),
        ),
        (
            "mask-brush",
            Box::new(|ui: &Rc<Ui>| masks_tool::add_action(ui, masks_tool::Kind::Brush)),
        ),
        (
            "mask-sky",
            Box::new(|ui: &Rc<Ui>| {
                masks_tool::add_action(ui, masks_tool::Kind::Found(revela_ajustes::Found::Sky))
            }),
        ),
        (
            "mask-person",
            Box::new(|ui: &Rc<Ui>| {
                masks_tool::add_action(ui, masks_tool::Kind::Found(revela_ajustes::Found::Person))
            }),
        ),
        (
            "mask-subject",
            Box::new(|ui: &Rc<Ui>| {
                masks_tool::add_action(ui, masks_tool::Kind::Found(revela_ajustes::Found::Subject))
            }),
        ),
        (
            "upright-level",
            Box::new(|ui: &Rc<Ui>| auto_perspective(ui, revela_ajustes::Perspective::Level)),
        ),
        (
            "upright-vertical",
            Box::new(|ui: &Rc<Ui>| auto_perspective(ui, revela_ajustes::Perspective::Vertical)),
        ),
        (
            "upright-full",
            Box::new(|ui: &Rc<Ui>| auto_perspective(ui, revela_ajustes::Perspective::Full)),
        ),
    ];
    for (name, f) in actions {
        let a = gio::SimpleAction::new(name, None);
        let weak = Rc::downgrade(&ui);
        a.connect_activate(move |_, _| {
            if let Some(ui) = weak.upgrade() {
                f(&ui)
            }
        });
        window.add_action(&a);
    }

    proof_window::add_actions(&ui);
    found::add_actions(&ui);

    // The photo's place decides the size developed. The window's own size is told before the place has the new one, and
    // the place changes by more than the window. This layer lies over the whole of it, also before the first photo.
    let weak = Rc::downgrade(&ui);
    ui.masks.frame.connect_resize(move |_, _, _| {
        if let Some(ui) = weak.upgrade() {
            place_changed(&ui);
        }
    });
    // on a monitor of another scale the same place has other pixels
    let weak = Rc::downgrade(&ui);
    window.connect_scale_factor_notify(move |_| {
        if let Some(ui) = weak.upgrade() {
            place_changed(&ui);
            // the looks' pictures too
            thumbnails(&ui);
        }
    });

    let weak = Rc::downgrade(&ui);
    glib::MainContext::default().spawn_local(async move {
        while let Ok(d) = done_rx.recv().await {
            let Some(ui) = weak.upgrade() else { break };
            match d {
                Ok(d) if d.serial == ui.state.borrow().serial => {
                    // the warning paints what is on the screen, only there: the edits and the export do not see it
                    let clip = ui.scopes.clip();
                    let bytes = glib::Bytes::from_owned(if clip.any() {
                        scopes::mark_clipping(&d.pixels, clip)
                    } else {
                        d.pixels
                    });
                    let tex = gdk::MemoryTexture::new(
                        d.width as i32,
                        d.height as i32,
                        gdk::MemoryFormat::R8g8b8a8,
                        &bytes,
                        d.width as usize * 4,
                    );
                    ui.state.borrow_mut().drawn = true;
                    ui.picture.set_paintable(Some(&tex));
                    ui.stack.set_visible_child_name("foto");
                    ui.scopes.set_data(d.histogram, d.waveform, d.clipped);
                    // the card has all it was given: what was said of it is no longer so
                    let told = if d.whole {
                        ui.card_told.take()
                    } else {
                        String::new()
                    };
                    if !told.is_empty() {
                        unsay(&ui, &told);
                    }
                }
                Ok(_) => {}
                Err(revela_render::Error::Lost) => card_lost(&ui),
                Err(e) => {
                    // the maps may be what did not fit: they are sent again with the next picture
                    ui.state.borrow_mut().maps_sent = None;
                    tell_card(&ui, &e);
                }
            }
        }
    });

    palette::wire(&ui);
    window.connect_close_request(glib::clone!(
        #[weak]
        ui,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_| {
            if batch_export::ask_before_closing(&ui) {
                // gone back from, it is no longer closing
                ui.closing.set(false);
                ui.stayed.set(0);
                return glib::Propagation::Stop;
            }
            settle(&ui);
            ui.overtaken.take();
            ui.lost.set(false);
            say_kept(&ui);
            if !ui.closing.get() {
                write_again(&ui, None);
            }
            // edits that cannot be kept are told while there is a window to tell it; asked again meanwhile, it goes at once,
            // and so it does when it stayed twice: a disk that never takes them does not hold it
            if ui.writing.get() > 0 && ui.stayed.get() < 2 && !ui.closing.replace(true) {
                return glib::Propagation::Stop;
            }
            close(&ui);
            glib::Propagation::Proceed
        }
    ));

    // Space: a tap switches between the original and the edit; held, it shows the original
    // until it is let go. Y: the two side by side. H: the histogram shown or hidden.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(&ui);
    keys.connect_key_pressed(move |_, key, _, mods| match weak.upgrade() {
        Some(ui) => on_key(&ui, key, mods),
        None => glib::Propagation::Proceed,
    });
    let weak = Rc::downgrade(&ui);
    keys.connect_key_released(move |_, key, _, _| {
        let Some(ui) = weak.upgrade() else { return };
        if key.to_lower() != gdk::Key::space {
            return;
        }
        {
            let mut st = ui.state.borrow_mut();
            let Some(down) = st.space_down.take() else { return };
            // A tap (shorter than this) switches; a longer hold only showed the original.
            if down.elapsed() < Duration::from_millis(300) && !st.panned {
                st.view = if st.view == View::Original {
                    View::Edited
                } else {
                    View::Original
                };
            }
        }
        request(&ui);
    });
    window.add_controller(keys);
    connect_zoom(&ui);

    // The window owns the state: everything else holds it weakly.
    let keep = ui.clone();
    window.connect_destroy(move |_| {
        let _ = &keep;
    });
    apply_mode(&ui);
    set_sliders(&ui);
    refresh_actions(&ui);
    proof_window::apply(&ui);
    window.present();
    Some(ui)
}

/// The window's keys, before the widget in focus sees them. In the Cull they mark and walk; in the
/// Library they are the Library's; in Revelar they are the develop's, with the arrows and the marks of
/// the strip.
fn on_key(ui: &Rc<Ui>, key: gdk::Key, mods: gdk::ModifierType) -> glib::Propagation {
    use glib::Propagation::{Proceed, Stop};
    // what is typed in the palette is the palette's
    if ui.palette.is_open() {
        return Proceed;
    }
    let plain = mods
        .difference(gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::LOCK_MASK)
        .is_empty();
    let lower = key.to_lower();
    // Shift+C is the Compare (C alone is the Cull); Caps Lock does not count as Shift
    let shift = mods.contains(gdk::ModifierType::SHIFT_MASK) && lower == gdk::Key::c;
    if in_compare(ui) {
        if !plain {
            return Proceed;
        }
        match (key, lower) {
            (gdk::Key::Escape, _) => end_compare(ui),
            _ if shift => end_compare(ui),
            (gdk::Key::Left, _) => ui.compare.step(-1),
            (gdk::Key::Right, _) => ui.compare.step(1),
            (_, gdk::Key::s) => ui.compare.swap(),
            (_, gdk::Key::z) => ui.compare.zoom_toggle(),
            _ => match library_view::key_change(key) {
                Some(change) => mark_one(ui, ui.compare.marked(), &change),
                None => return Proceed,
            },
        }
        return Stop;
    }
    if in_survey(ui) {
        if !plain {
            return Proceed;
        }
        match (key, lower) {
            (gdk::Key::Escape, _) | (_, gdk::Key::n) => end_survey(ui),
            (gdk::Key::Left, _) => ui.survey.go(survey::Dir::Left),
            (gdk::Key::Right, _) => ui.survey.go(survey::Dir::Right),
            (gdk::Key::Up, _) => ui.survey.go(survey::Dir::Up),
            (gdk::Key::Down, _) => ui.survey.go(survey::Dir::Down),
            (gdk::Key::Delete | gdk::Key::BackSpace, _) => ui.survey.take_out(),
            _ => match library_view::key_change(key) {
                Some(change) => mark_one(ui, ui.survey.current(), &change),
                None => return Proceed,
            },
        }
        return Stop;
    }
    if in_cull(ui) {
        if !plain {
            return Proceed;
        }
        match (key, lower) {
            (gdk::Key::Escape, _) | (_, gdk::Key::c) => end_cull(ui),
            (gdk::Key::Left, _) => ui.cull.go(-1),
            (gdk::Key::Right, _) => ui.cull.go(1),
            _ => match library_view::key_change(key) {
                Some(change) => {
                    mark_one(ui, ui.cull.current(), &change);
                    // before it is known whether the mark was written; the last photo stays
                    ui.cull.go(1);
                }
                None => return Proceed,
            },
        }
        return Stop;
    }
    // in the Library the keys are the Library's, and the ones of Revelar do not count
    if in_library(ui) {
        if plain && shift {
            let (items, start) = ui.library.cull_items();
            match start {
                Some(start) if items.len() > 1 => start_compare(ui, items, &start, true),
                _ => ui
                    .library
                    .say(&gettext("Para comparar, a grade precisa de ao menos duas fotos.")),
            }
            return Stop;
        }
        if plain && lower == gdk::Key::n {
            start_survey(ui, ui.library.selected_items());
            return Stop;
        }
        if plain && lower == gdk::Key::c {
            if let (items, Some(start)) = ui.library.cull_items() {
                start_cull(ui, items, &start, true);
            }
            return Stop;
        }
        let ours = ui.library.handle_key(key, mods);
        return if ours { Stop } else { Proceed };
    }
    // a name being typed in the list of masks takes its letters
    if masks_tool::typing(ui) {
        return Proceed;
    }
    if !plain {
        return Proceed;
    }
    if lower == gdk::Key::n && ui.state.borrow().cropping.is_none() {
        tell(
            ui,
            &gettext(
                "O Survey junta as fotos selecionadas na grade da Biblioteca: volte a ela (G) e selecione duas ou mais.",
            ),
        );
        return Stop;
    }
    if lower == gdk::Key::g {
        show_view(ui, true);
        return Stop;
    }
    // from a photo that did not open, only the strip goes on
    let strip = matches!(lower, gdk::Key::Left | gdk::Key::Right | gdk::Key::t)
        && ui.state.borrow().not_opened.is_some();
    if ui.state.borrow().photo.is_none() && !strip {
        return Proceed;
    }
    let cropping = ui.state.borrow().cropping.is_some();
    match lower {
        gdk::Key::space => {
            let first = ui.state.borrow().space_down.is_none();
            if first {
                ui.state.borrow_mut().space_down = Some(std::time::Instant::now());
                ui.state.borrow_mut().panned = false;
                request(ui);
            }
        }
        gdk::Key::y => toggle_view(ui, View::Split),
        gdk::Key::z => zoom_toggle(ui),
        gdk::Key::a => auto_apply(ui),
        gdk::Key::l if ui.mode.get() == simple::Mode::Simple => ui.simple.focus(),
        gdk::Key::l => ui.looks.focus(),
        gdk::Key::h => ui.scopes.root.set_visible(!ui.scopes.root.is_visible()),
        gdk::Key::j => ui.scopes.toggle_clip(),
        gdk::Key::w => ui.scopes.toggle_wave(),
        gdk::Key::r => toggle_crop(ui),
        gdk::Key::t => ui.strip.toggle(),
        gdk::Key::c if shift && !cropping => {
            let (items, open) = (ui.strip.items(), ui.state.borrow().photo.clone());
            match open {
                Some(open) if items.len() > 1 => start_compare(ui, items, &open, false),
                _ => show_notice(
                    ui,
                    &gettext("Para comparar, a faixa precisa de ao menos duas fotos."),
                ),
            }
        }
        gdk::Key::c if !cropping => {
            let (items, open) = (ui.strip.items(), ui.state.borrow().photo.clone());
            if let Some(open) = open {
                start_cull(ui, items, &open, false);
            }
        }
        gdk::Key::Return | gdk::Key::KP_Enter if cropping => end_crop(ui, true),
        gdk::Key::Escape if cropping => end_crop(ui, false),
        gdk::Key::Delete | gdk::Key::KP_Delete if cropping => guide_delete(ui),
        gdk::Key::Delete | gdk::Key::KP_Delete if !cropping && healing_tool::delete_chosen(ui) => {}
        gdk::Key::Delete | gdk::Key::KP_Delete if masks_tool::list_has_focus(ui) => {
            if let Some(i) = ui.masks.selected.get() {
                masks_tool::remove(ui, i);
            }
        }
        gdk::Key::m if !cropping => masks_tool::toggle(ui),
        gdk::Key::q if !cropping => healing_tool::toggle(ui),
        gdk::Key::o if !cropping => masks_tool::toggle_red(ui),
        _ if !cropping && masks_tool::size_key(key).is_some() && masks_tool::brush_active(ui) => {
            masks_tool::resize_brush(ui, masks_tool::size_key(key) == Some(true));
        }
        _ if !cropping && masks_tool::size_key(key).is_some() && healing_tool::size_active(ui) => {
            healing_tool::resize(ui, masks_tool::size_key(key) == Some(true));
        }
        // the strip's arrows, but not in the crop tool and not where the arrows are a control's own
        gdk::Key::Left | gdk::Key::Right => {
            if cropping || !arrows_are_ours(ui) {
                return Proceed;
            }
            if let Some(next) = ui.strip.neighbour(if lower == gdk::Key::Left { -1 } else { 1 }) {
                open_photo(ui, next);
            }
        }
        _ => match library_view::key_change(key) {
            Some(change) => mark_open(ui, &change),
            None => return Proceed,
        },
    }
    Stop
}

/// False when the widget in focus uses the arrows itself: a slider, a section's arrow, a list of choices,
/// a text field, the looks, the curve. The photo's own area and the buttons (the tabs among them) leave them to the strip.
fn arrows_are_ours(ui: &Rc<Ui>) -> bool {
    let mut at = gtk::prelude::GtkWindowExt::focus(&ui.window);
    while let Some(w) = at {
        if w.is::<gtk::Range>()
            || w.is::<gtk::Expander>()
            || w.is::<gtk::DropDown>()
            || w.is::<gtk::Editable>()
        {
            return false;
        }
        if w == *ui.looks.root.upcast_ref::<gtk::Widget>() || w == *ui.curve.root.upcast_ref::<gtk::Widget>()
        {
            return false;
        }
        at = w.parent();
    }
    true
}

/// A marking key in the Cull, the Compare or the Survey.
fn mark_one(ui: &Rc<Ui>, photo: Option<library::Item>, change: &library_view::Change) {
    let photo = photo.map(|i| (i.path, i.marks));
    marking::give(ui, photo.into_iter().collect(), None, change);
}

/// A marking key in Revelar: the open photo's marks change; the strip shows them. The photo stays (no advance outside the
/// Cull).
fn mark_open(ui: &Rc<Ui>, change: &library_view::Change) {
    let (photo, file) = {
        let st = ui.state.borrow();
        let (Some(photo), Some(file)) = (st.photo.clone(), st.file.clone()) else {
            return;
        };
        (photo, file)
    };
    let marks = ui.strip.marks_of(&photo).unwrap_or_default();
    marking::give(ui, vec![(photo, marks)], Some(file), change);
}

/// How the marks given in Revelar went, when the photo of `file` was the one of this `opening`. False when the notice does not
/// say it.
fn mark_went(
    ui: &Rc<Ui>,
    file: &EditsFile,
    opening: u64,
    went: Result<(revela_ajustes::Marks, Option<bool>), SaveError>,
    gone: &[PathBuf],
) -> bool {
    let path = file.photo();
    let still = ui.opening.get() == opening;
    match went {
        Ok((_, went)) => {
            // with the card back, the edits went to it with the mark
            let gone = |(f, kept): &(EditsFile, PathBuf)| f.is(file) && gone.contains(kept);
            if ui.copies.borrow().iter().any(gone) {
                ui.copies.borrow_mut().retain(|copy| !gone(copy));
                let swapped = ui.swapped.borrow_mut().take_if(|(f, _)| f.is(file));
                if let Some((_, said)) = swapped {
                    unsay(ui, &said);
                }
                say_kept(ui);
            }
            let Some(folder) = path.parent() else { return true };
            // the notice speaks of the photo on the screen
            let same = ui.asked_photo.borrow().parent() == Some(folder);
            if went == Some(false) {
                // no longer true
                if same {
                    unsay(ui, &marks_elsewhere());
                }
                ui.marks_below.borrow_mut().retain(|m| !m.is_of(folder));
                say_kept(ui);
            }
            // that the edits went there was read in this opening
            if went == Some(true) && !(still && ui.edits_read.get() == Some(opening)) {
                if !ui.marks_told.borrow().iter().any(|f| f == folder) {
                    untold::note(untold::What::Marks, path);
                }
                // the edits say it for both, or it is about to be another
                if same && ui.arrived.get() == ui.opening.get() && !ui.told_elsewhere.get() {
                    tell_marks(ui, Some(folder.to_owned()));
                }
            }
        }
        Err(SaveError::Swapped { kept }) => {
            let said = if still {
                swapped_is_in(&kept)
            } else {
                copy_of_another_is_in(file, &kept)
            };
            ui.copies.borrow_mut().retain(|(f, _)| !f.is(file));
            ui.copies.borrow_mut().push((file.clone(), kept));
            tell(ui, &said);
            ui.swapped.replace(Some((file.clone(), said)));
        }
        // of another photo, it is said with the others there are
        Err(_) if !still => return false,
        Err(e) => tell(
            ui,
            &format!(
                "{}\n{}",
                gettext("As marcas não puderam ser guardadas."),
                reason::of_a_write(&e)
            ),
        ),
    }
    true
}

/// A key pressed as the window reads it: what an action does that the keys already do.
fn press(ui: &Rc<Ui>, key: gdk::Key, mods: gdk::ModifierType) {
    on_key(ui, key, mods);
}

fn in_cull(ui: &Rc<Ui>) -> bool {
    ui.views.visible_child_name().as_deref() == Some("cull")
}

/// The longer side of the window in device pixels: what the Cull and the Compare make their pictures at.
fn window_side(ui: &Rc<Ui>) -> u32 {
    ui.window.width().max(ui.window.height()).max(0) as u32 * ui.window.scale_factor().max(1) as u32
}

/// Starts the Cull over `items` at `start`: over the window's work area, with the actions of Revelar off.
fn start_cull(ui: &Rc<Ui>, items: Vec<library::Item>, start: &Path, from_library: bool) {
    settle(ui);
    if !ui.cull.start(items, start, window_side(ui)) {
        return;
    }
    ui.cull_from_library.set(from_library);
    enter_mode(ui, "cull");
}

/// Shows the page `page` (the Cull, the Compare or the Survey) over the window's work area, with the
/// tools and actions of Revelar off.
fn enter_mode(ui: &Rc<Ui>, page: &str) {
    ui.views.set_visible_child_name(page);
    for w in &ui.develop_only {
        w.set_visible(false);
    }
    refresh_actions(ui);
    set_palette_enabled(ui, false);
    ui.window.set_title(Some("Revela"));
}

/// The palette's action works in the Library and in Revelar, not over them in the Cull, the Compare or the Survey.
fn set_palette_enabled(ui: &Rc<Ui>, on: bool) {
    if let Some(a) = ui
        .window
        .lookup_action("palette")
        .and_downcast::<gio::SimpleAction>()
    {
        a.set_enabled(on);
    }
    if !on {
        ui.palette.close();
    }
}

fn in_compare(ui: &Rc<Ui>) -> bool {
    ui.views.visible_child_name().as_deref() == Some("compare")
}

fn in_survey(ui: &Rc<Ui>) -> bool {
    ui.views.visible_child_name().as_deref() == Some("survey")
}

/// Shift+C: the Compare over `items`, the chosen photo `start`.
fn start_compare(ui: &Rc<Ui>, items: Vec<library::Item>, start: &Path, from_library: bool) {
    settle(ui);
    if !ui.compare.start(items, start, window_side(ui)) {
        return;
    }
    ui.compare_from_library.set(from_library);
    enter_mode(ui, "compare");
}

/// Ends the Compare without going anywhere: the marks given reach the strip. The chosen photo, if it was on.
fn stop_compare(ui: &Rc<Ui>) -> Option<PathBuf> {
    let (items, chosen) = ui.compare.stop()?;
    ui.strip.sync(&items);
    Some(chosen)
}

/// Esc or Shift+C: back to where the person was, the chosen photo selected in the Library or open in Revelar.
fn end_compare(ui: &Rc<Ui>) {
    let Some(chosen) = stop_compare(ui) else { return };
    if ui.compare_from_library.get() {
        ui.library.focus_on(chosen);
        show_view(ui, true);
    } else {
        show_view(ui, false);
        if ui.state.borrow().photo.as_deref() != Some(chosen.as_path()) {
            open_photo(ui, chosen);
        }
    }
}

/// N: the Survey over `items` (the photos selected in the Library); with fewer than two, a short notice.
fn start_survey(ui: &Rc<Ui>, items: Vec<library::Item>) {
    if items.len() < 2 {
        ui.library.say(&gettext(
            "Para ver as fotos juntas, selecione duas ou mais na grade.",
        ));
        return;
    }
    settle(ui);
    // The window less about 120 px for the bar of tools and the survey's own bar, near enough until the
    // mosaic has a size of its own (our own design); never under 100 px.
    let area = (
        ui.window.width() as f32,
        (ui.window.height() - 120).max(100) as f32,
    );
    if ui.survey.start(items, area) {
        enter_mode(ui, "survey");
    }
}

/// Ends the Survey without going anywhere: the photos that stayed in the mosaic.
fn stop_survey(ui: &Rc<Ui>) -> Option<Vec<library::Item>> {
    let items = ui.survey.stop()?;
    ui.strip.sync(&items);
    Some(items)
}

/// Esc or N: back to the Library with the photos that stayed in the mosaic selected.
fn end_survey(ui: &Rc<Ui>) {
    let Some(items) = stop_survey(ui) else { return };
    ui.library.select_on(items.into_iter().map(|i| i.path).collect());
    show_view(ui, true);
}

/// Ends the Cull without going anywhere: the marks given reach the strip. The last photo seen, if it was on.
fn stop_cull(ui: &Rc<Ui>) -> Option<PathBuf> {
    let (items, last) = ui.cull.stop()?;
    ui.strip.sync(&items);
    Some(last)
}

/// Esc or C: back to where the person was; in the Library with the last photo seen selected, in Revelar
/// at that photo.
fn end_cull(ui: &Rc<Ui>) {
    let Some(last) = stop_cull(ui) else { return };
    if ui.cull_from_library.get() {
        ui.library.focus_on(last);
        show_view(ui, true);
    } else {
        show_view(ui, false);
        if ui.state.borrow().photo.as_deref() != Some(last.as_path()) {
            open_photo(ui, last);
        }
    }
}

/// The window's actions that are about the open photo: see [`refresh_actions`].
const DEVELOP_ACTIONS: [&str; 16] = [
    "undo",
    "redo",
    "export",
    "zoom-in",
    "zoom-out",
    "zoom-fit",
    "zoom-100",
    "zoom-toggle",
    "crop",
    "split",
    "compare",
    "clipping",
    "waveform",
    "upright-level",
    "upright-vertical",
    "upright-full",
];

fn in_library(ui: &Rc<Ui>) -> bool {
    ui.views.visible_child_name().as_deref() == Some("biblioteca")
}

/// Shows the Library (`true`) or Revelar. Leaving Revelar settles the edits still waiting, so the Library
/// reads them.
fn show_view(ui: &Rc<Ui>, library: bool) {
    let want = if library { "biblioteca" } else { "revelar" };
    if ui.views.visible_child_name().as_deref() == Some(want)
        && ui.view_buttons[if library { 0 } else { 1 }].is_active()
    {
        return;
    }
    stop_cull(ui);
    stop_compare(ui);
    stop_survey(ui);
    if library {
        settle(ui);
    }
    ui.views
        .set_visible_child_name(if library { "biblioteca" } else { "revelar" });
    ui.view_buttons[if library { 0 } else { 1 }].set_active(true);
    for w in &ui.develop_only {
        w.set_visible(!library);
    }
    // the shortcuts of Revelar (Ctrl+Z, Ctrl+E, the zooms) must not work on the photo behind the grid
    refresh_actions(ui);
    set_palette_enabled(ui, true);
    if library {
        ui.export_button.set_visible(true);
        ui.window.set_title(Some("Revela"));
        ui.library.show();
    } else {
        set_title(ui, false);
    }
    // the bar showed Auto again: the Simple mode has its own
    apply_mode(ui);
}

/// Where the last mode is remembered.
fn mode_file() -> PathBuf {
    glib::user_config_dir().join("revela").join("modo.toml")
}

/// Simples or Pro, remembered. The edits, the history and the photo are the same in both; only what is
/// shown around the photo changes. The crop tool lives in the Pro's panel, so a crop goes with it.
fn set_mode(ui: &Rc<Ui>, mode: simple::Mode) {
    if ui.mode.get() == mode {
        return;
    }
    if mode == simple::Mode::Simple {
        end_crop(ui, true);
    }
    ui.mode.set(mode);
    if let Err(e) = simple::save_mode(&mode_file(), mode) {
        show_notice(
            ui,
            &format!(
                "{}\n{}",
                gettext("O modo escolhido não pôde ser guardado."),
                reason::of_the_system(&e)
            ),
        );
    }
    apply_mode(ui);
}

/// Shows what the mode in `ui.mode` asks for: the two columns of the Pro, or the Simple's bar.
fn apply_mode(ui: &Rc<Ui>) {
    let simple = ui.mode.get() == simple::Mode::Simple;
    ui.left.set_visible(!simple);
    ui.right.set_visible(!simple);
    ui.simple.root.set_visible(simple);
    ui.auto_button.set_visible(!simple && !in_library(ui));
    ui.mode_buttons[usize::from(!simple)].set_active(true);
    // the Simple's bars and the Pro's twin controls edit the same values: the mode shown takes them as they are now
    set_sliders(ui);
    // the photo's area changed: develop for the size it takes once laid out
    // shortcut: a fixed wait for the layout; hook the picture's size when more of the window moves.
    let weak = Rc::downgrade(ui);
    glib::timeout_add_local_once(Duration::from_millis(100), move || {
        if let Some(ui) = weak.upgrade() {
            request(&ui);
        }
    });
}

/// A look chosen, or none. From the arrows (`browsing`) the looks passed through make one step, ended
/// when the focus leaves the strip, however long the person stops at each.
fn pick_look(ui: &Rc<Ui>, id: Option<String>, browsing: bool) {
    let mut e = ui.state.borrow().history.current().clone();
    e.look = id.map(|id| revela_ajustes::LookChoice::new(&id));
    changed(ui, e);
    if browsing {
        if let Some(t) = ui.state.borrow_mut().settle_timer.take() {
            t.remove();
        }
    } else {
        settle(ui);
    }
    set_sliders(ui);
}

/// The view `to` (split, or the original), or back to the edited one when it is the view shown.
fn toggle_view(ui: &Rc<Ui>, to: View) {
    if ui.state.borrow().photo.is_none() {
        return;
    }
    {
        let mut st = ui.state.borrow_mut();
        st.view = if st.view == to { View::Edited } else { to };
    }
    request(ui);
}

/// R: opens the crop tool, or closes it keeping the crop.
fn toggle_crop(ui: &Rc<Ui>) {
    if ui.state.borrow().photo.is_none() {
        return;
    }
    if ui.state.borrow().cropping.is_some() {
        end_crop(ui, true)
    } else {
        begin_crop(ui)
    }
}

/// Puts what a section holds back to its defaults, as one step of the history.
fn restore(ui: &Rc<Ui>, reset: fn(&mut Edits)) {
    if ui.state.borrow().photo.is_none() {
        return;
    }
    // what was being changed is a step of its own
    settle(ui);
    let mut e = ui.state.borrow().history.current().clone();
    reset(&mut e);
    if e == *ui.state.borrow().history.current() {
        return;
    }
    changed(ui, e);
    settle(ui);
    set_sliders(ui);
}

/// A section of the panel: its small title with the button that puts its controls back to their
/// defaults, over the controls, which open and close with the title.
fn section(title: &str) -> (gtk::Expander, gtk::Box, gtk::Button) {
    let name = gtk::Label::new(Some(title));
    name.set_xalign(0.0);
    name.set_hexpand(true);
    name.add_css_class("grupo");
    let restore = gtk::Button::from_icon_name("view-refresh-symbolic");
    restore.add_css_class("restaurar");
    restore.set_tooltip_text(Some(&gettext("Restaurar esta seção")));
    restore.update_property(&[gtk::accessible::Property::Label(&format!(
        "{}: {}",
        gettext("Restaurar esta seção"),
        title
    ))]);
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    head.append(&name);
    head.append(&restore);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let open = gtk::Expander::new(None);
    open.set_label_widget(Some(&head));
    open.set_child(Some(&body));
    open.set_expanded(true);
    (open, body, restore)
}

fn choose(ui: &Rc<Ui>) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&gettext("Fotos")));
    for ext in revela_abrir::RAW_EXTENSIONS
        .iter()
        .chain(revela_abrir::COMMON_EXTENSIONS)
    {
        filter.add_suffix(ext);
    }
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title(gettext("Abrir foto"))
        .filters(&filters)
        .modal(true)
        .build();
    let ui = ui.clone();
    dialog.open(Some(&ui.window.clone()), gio::Cancellable::NONE, move |r| {
        if let Ok(path) = r.map(|f| f.path()) {
            if let Some(path) = path {
                open(&ui, path);
            }
        }
    });
}

/// A photo from outside the Library (a file manager, the command line, Ctrl+O): it opens, and the strip
/// is the photos of its own folder, by date, with the filters a Library starts with.
fn open(ui: &Rc<Ui>, path: PathBuf) {
    let path = std::path::absolute(&path).unwrap_or(path);
    open_photo(ui, path.clone());
    let serial = ui.opening.get();
    let (tx, rx) = async_channel::bounded(1);
    let (p, began) = (path.clone(), ui.library.given.now());
    let asked = on_a_thread(move || {
        let _ = tx.send_blocking(library::folder_sequence(
            &p,
            &library_view::cache(),
            &library_view::data_dir(),
        ));
    });
    let ui = ui.clone();
    glib::MainContext::default().spawn_local(async move {
        if let Err(e) = asked {
            // not the strip of the photo before
            ui.strip.set_items(vec![], &path);
            // under the photo, whose coming takes away what was said before it
            while ui.opening.get() == serial && ui.arrived.get() != serial {
                glib::timeout_future(found::LOOK_AGAIN).await;
            }
            if ui.opening.get() == serial && ui.state.borrow().not_opened.is_none() {
                tell_under(&ui, reason::of_a_folder(&e));
            }
            return;
        }
        let Ok(mut items) = rx.recv().await else { return };
        // another photo asked for meanwhile has its own strip
        if ui.opening.get() == serial {
            ui.library.given.over(began, &mut items);
            ui.strip.set_items(items, &path);
        }
    });
}

/// Opens the photo in Revelar, after writing the edits of the one it leaves.
fn open_photo(ui: &Rc<Ui>, path: PathBuf) {
    show_view(ui, false);
    bring(ui, path);
}

/// In the tests, the reader that panics, on the photos whose name says so: called by who reads, for it to panic as well
/// where nobody catches it.
fn panics_in_a_test(photo: &Path) {
    if cfg!(test)
        && photo
            .file_name()
            .is_some_and(|n| n.as_encoded_bytes().starts_with(b"panics"))
    {
        // without the line of a panic, which the script of the flows takes for a thread that died
        std::panic::resume_unwind(Box::new("the reader panicked"));
    }
}

/// What `read` makes of a photo, or what it said when it panicked: a library that panics on a damaged file must not take
/// the thread with it. That also goes to the program's output, as any panic does.
fn caught<T>(read: impl FnOnce() -> T) -> Result<T, String> {
    // nothing `read` was changing is used after it
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).map_err(|panic| {
        let said = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()));
        said.unwrap_or_else(|| "the reader stopped".into())
    })
}

/// The number of the last photo asked for, for who reads it to know that another was asked for since.
#[derive(Default)]
struct Asked(AtomicU64);

impl Asked {
    fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn set(&self, serial: u64) {
        self.0.store(serial, Ordering::Relaxed);
    }
}

/// In the tests, how many threads more the system has to give.
#[cfg(test)]
static THREADS_LEFT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

/// Takes one of what is `left`, if any is; `usize::MAX` has no end.
#[cfg(test)]
fn takes_one(left: &std::sync::atomic::AtomicUsize) -> bool {
    let one_less = |n: usize| {
        if n == usize::MAX {
            Some(n)
        } else {
            n.checked_sub(1)
        }
    };
    left.try_update(Ordering::Relaxed, Ordering::Relaxed, one_less)
        .is_ok()
}

/// Has `work` done on a thread of its own, or gives why the system refused the thread, which `std::thread::spawn` panics
/// at: nothing of `work` is done then.
fn on_a_thread(work: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    let thread = std::thread::Builder::new();
    #[cfg(test)]
    let thread = if takes_one(&THREADS_LEFT) {
        thread
    } else {
        // more than any address space has: the refusal is the system's own
        thread.stack_size(1 << 50)
    };
    thread.spawn(work).map(|_| ())
}

type Read = Box<dyn FnOnce() + Send>;

/// Who reads the photos asked for: threads of their own, a few for each folder. One whose card never answers holds the
/// others of its folder, and no other folder.
#[derive(Default)]
struct Readers(Mutex<HashMap<PathBuf, (usize, Option<Read>)>>);

impl Readers {
    /// Of one folder at the same time: the arrow pressed again before a RAW is read waits for nothing, and the arrow held
    /// on a card that does not answer leaves no more threads than these (our own design).
    // shortcut: a folder with this many reads that never end opens no other photo until the program starts again; count
    // them out after a time if a card is ever seen to come back without ending them
    const OF_A_FOLDER: usize = 4;

    /// Has `read` done in its turn, or not at all when another of the folder is asked for before the turn comes. An error
    /// when the system refuses the thread.
    fn read(self: &Arc<Self>, folder: &Path, read: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
        let mut folders = self.0.lock().unwrap();
        let (at_work, waits) = folders.entry(folder.into()).or_default();
        if *at_work == Self::OF_A_FOLDER {
            *waits = Some(Box::new(read));
            return Ok(());
        }
        let (readers, of) = (self.clone(), folder.to_path_buf());
        on_a_thread(move || {
            let mut next: Option<Read> = Some(Box::new(read));
            while let Some(read) = next {
                // one that panics leaves its place too
                let _ = caught(read);
                let mut folders = readers.0.lock().unwrap();
                let (at_work, waits) = folders.get_mut(&of).expect("counted when it began");
                next = waits.take();
                if next.is_none() {
                    *at_work -= 1;
                    if *at_work == 0 {
                        folders.remove(&of);
                    }
                }
            }
        })?;
        *at_work += 1;
        Ok(())
    }
}

/// How long a photo asked for takes before it is said to be slow (our own design).
const SLOW: Duration = Duration::from_secs(10);

/// Says that the photo of this opening is slow, if it is still waited for by then.
fn tell_when_slow(ui: &Rc<Ui>, serial: u64, path: &Path) {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let weak = Rc::downgrade(ui);
    glib::timeout_add_local_once(SLOW, move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.opening.get() != serial || ui.arrived.get() == serial {
            return;
        }
        let said = gettext("A foto {foto} está demorando a abrir. O disco ou o cartão de memória onde ela está pode não estar respondendo.")
            .replace("{foto}", &name);
        ui.slow_said.replace(Some(said.clone()));
        tell_under(&ui, said);
    });
}

/// The photo said to be slow is not waited for any more.
fn unsay_slow(ui: &Rc<Ui>) {
    if let Some(said) = ui.slow_said.take() {
        unsay(ui, &said);
    }
}

/// In the tests, the photos read from their files, in order.
#[cfg(test)]
static PHOTOS_READ: Mutex<Vec<PathBuf>> = Mutex::new(vec![]);

/// Reads the photo from its file, as `revela_abrir::open_with`: one on which it panics is one more that did not open.
fn read_photo(path: &Path, lens: bool) -> Result<revela_abrir::Photo, revela_abrir::Error> {
    #[cfg(test)]
    PHOTOS_READ.lock().unwrap().push(path.into());
    let read = || {
        panics_in_a_test(path);
        revela_abrir::open_with(path, lens)
    };
    caught(read).unwrap_or_else(|said| Err(revela_abrir::Error::Common(said)))
}

/// Brings the photo from its file, whichever view is shown.
fn bring(ui: &Rc<Ui>, path: PathBuf) {
    end_crop(ui, false);
    if ui.closed.get() {
        return;
    }
    settle(ui);
    // before they are read below, which waits for it
    write_again(ui, Some(&path));
    ui.stayed.set(0);
    found::forget(ui);
    ui.told_elsewhere.set(false);
    // marks are given one photo after the other: what is said of the folder waits to be read
    let stays = ui.marks_telling.borrow().as_deref() == path.parent() && says(ui, &marks_elsewhere());
    if stays {
        ui.notice.set_text(&marks_elsewhere());
    } else {
        ui.notice.set_visible(false);
    }
    ui.slow_said.take();
    // what this photo has to say may come before the turn ends, in the words of the one before
    forget_told(ui, stays.then(marks_elsewhere));
    ui.strip.select(&path);
    ui.asked_photo.replace(path.clone());
    let serial = ui.opening.get() + 1;
    ui.opening.set(serial);
    let (tx, rx) = async_channel::bounded(1);
    let p = path.clone();
    let data = glib::user_data_dir().join("revela");
    let at = data.clone();
    let asked = ui.opening.clone();
    // the camera's lens correction is a choice of the saved edits that changes how the file is opened
    let by_camera = |loaded: &Result<Option<Edits>, _>| matches!(loaded, Ok(Some(e)) if e.lens.camera);
    let began = ui.readers.read(path.parent().unwrap_or(&path), move || {
        let file = EditsFile::new(&p, &at);
        let loaded = file.load();
        file.clean(&loaded);
        // asked for while the card did not answer, and others after it: all of them read whole at once are a lot of memory
        if asked.get() != serial {
            return;
        }
        let _ = tx.send_blocking((read_photo(&p, by_camera(&loaded)), file, loaded));
    });
    tell_when_slow(ui, serial, &path);
    let ui = ui.clone();
    glib::MainContext::default().spawn_local(async move {
        let came = rx.recv().await;
        if ui.opening.get() != serial {
            return;
        }
        let Ok((result, file, loaded)) = came else {
            unsay_slow(&ui);
            ui.arrived.set(serial);
            if let Err(e) = began {
                leave_photo(&ui, path);
                let e = revela_abrir::Error::Common(e.to_string());
                tell_not_opened(&ui, &format!("{}\n{}", gettext("Não foi possível abrir a foto."), reason::of_a_photo(&e)));
            }
            return;
        };
        let camera = by_camera(&loaded);
        // the edits as they are now: the photo may have been the open one, or in a paste, and changed or undone meanwhile
        let mut read = (file, loaded, vec![], None);
        if let Ok(photo) = &result {
            let (size, moved) = (photo.upright(), photo.points_moved());
            loop {
                settle(&ui);
                let changes = revela_ajustes::changes();
                let (path, data) = (path.clone(), data.clone());
                let fresh = gio::spawn_blocking(move || {
                    let file = EditsFile::new(&path, &data);
                    let loaded = file.load();
                    let maps = loaded.as_ref().ok().and_then(Option::as_ref).map_or(vec![], |edits| found::maps_of(&file, edits, size, moved));
                    let untold = untold::waiting(&file);
                    (file, loaded, maps, untold)
                });
                let Ok(fresh) = fresh.await else { break };
                if ui.opening.get() != serial {
                    return;
                }
                read = fresh;
                if changes == revela_ajustes::changes() && ui.state.borrow().settling_from.is_none() {
                    break;
                }
            }
            if by_camera(&read.1) != camera {
                return bring(&ui, path);
            }
        }
        // begun on the photo before while this one was on its way: it goes with it
        end_crop(&ui, false);
        settle(&ui);
        unsay_slow(&ui);
        ui.arrived.set(serial);
        let (file, loaded, maps, untold) = read;
        match result {
            Ok(photo) => {
                let edits = match loaded {
                    Ok(e) => {
                        if file.edits_kept_aside() {
                            show_notice(&ui, &gettext("Os ajustes guardados desta foto não puderam ser lidos, e ela abre sem eles. O arquivo antigo foi guardado no mesmo lugar, com .unread no nome."));
                        }
                        e.unwrap_or_default()
                    }
                    Err(e) => {
                        let said = match &e {
                            revela_ajustes::LoadError::Newer { .. } | revela_ajustes::LoadError::NotReached { .. } => gettext("Os ajustes guardados desta foto não puderam ser lidos; ela abre sem eles, e o arquivo fica como está."),
                            revela_ajustes::LoadError::Unreadable { .. } => gettext("Os ajustes guardados desta foto não puderam ser lidos, e ela abre sem eles. Na primeira mudança, o arquivo antigo é guardado no mesmo lugar, com .unread no nome."),
                        };
                        show_notice(&ui, &format!("{said}\n{}", reason::of_the_edits(&e)));
                        Edits::default()
                    }
                };
                {
                    let mut st = ui.state.borrow_mut();
                    let scene = photo.kind == revela_abrir::Kind::Raw;
                    st.size = photo.upright();
                    st.points_moved = photo.points_moved();
                    st.maps = maps;
                    st.worker.set_photo(photo.width, photo.height, photo.orientation, photo.base_exposure, scene, photo.rgb);
                    // it is on the card, and what the one before did to that is not held against it
                    (st.lost, st.lost_at, st.drawn) = (false, None, true);
                    st.source_lens = photo.lens_corrected.is_some();
                    st.lens_calibration = photo.lens_calibration;
                    st.photo = Some(path.clone());
                    st.not_opened = None;
                    st.zoom = None;
                    st.exif = photo.exif;
                    st.file = Some(file);
                    st.history = History::new(edits);
                }
                ui.masks.selected.set(None);
                ui.healing.selected.set(None);
                // a search asked for while this one was opening is of the photo that was there
                found::forget(&ui);
                set_sliders(&ui);
                set_title(&ui, false);
                refresh_actions(&ui);
                request(&ui);
                thumbnails(&ui);
                found::tell_broken(&ui);
                tell_untold(&ui, untold);
            }
            Err(revela_abrir::Error::RawNotDeveloped { reason, preview }) => {
                leave_photo(&ui, path);
                let shown = preview.and_then(|bytes| gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok());
                let said = if shown.is_some() {
                    ui.picture.set_paintable(shown.as_ref());
                    ui.stack.set_visible_child_name("foto");
                    gettext("Este RAW não pode ser revelado. Mostrando só a prévia que vem dentro dele.")
                } else {
                    gettext("Este RAW não pode ser revelado.")
                };
                tell_not_opened(&ui, &format!("{said}\n{}", reason::of_a_raw(&reason)));
            }
            Err(e) => {
                leave_photo(&ui, path);
                tell_not_opened(&ui, &format!("{}\n{}", gettext("Não foi possível abrir a foto."), reason::of_a_photo(&e)));
            }
        }
    });
}

/// The export choices, then the file name (or, for the photos selected in the Library, the folder),
/// then the work on the render thread.
fn export_dialog(ui: &Rc<Ui>) -> Option<gtk::Window> {
    let batch = if in_library(ui) {
        let photos: Vec<PathBuf> = ui.library.selected_items().into_iter().map(|i| i.path).collect();
        if photos.len() < 2 {
            ui.library
                .say(&gettext("Selecione duas ou mais fotos para exportar de uma vez."));
            return None;
        }
        if ui.export_bar.running() {
            ui.library.say(&gettext("Uma exportação já está em andamento."));
            return None;
        }
        Some(photos)
    } else if ui.state.borrow().photo.is_none() {
        return None;
    } else {
        None
    };
    settle(ui);
    let title = match &batch {
        Some(p) => gettext("Exportar {n} fotos").replace("{n}", &p.len().to_string()),
        None => gettext("Exportar"),
    };
    let dialog = gtk::Window::builder()
        .transient_for(&ui.window)
        .modal(true)
        .title(title)
        .resizable(false)
        .build();
    dress_dialog(&dialog, true);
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
    let formats = [
        gettext("JPEG"),
        gettext("PNG, 16 bits"),
        gettext("TIFF, 16 bits"),
        gettext("PNG, 8 bits"),
        gettext("TIFF, 8 bits"),
    ];
    let format = gtk::DropDown::from_strings(&formats.iter().map(String::as_str).collect::<Vec<_>>());
    let quality = gtk::SpinButton::with_range(1.0, 100.0, 1.0);
    quality.set_value(92.0);
    let sizes = [
        gettext("Tamanho original"),
        gettext("Lado maior: 3840 px"),
        gettext("Lado maior: 2048 px"),
        gettext("Lado maior: 1080 px"),
    ];
    let size = gtk::DropDown::from_strings(&sizes.iter().map(String::as_str).collect::<Vec<_>>());
    let rows: [(String, gtk::Widget); 3] = [
        (gettext("Formato"), format.clone().upcast()),
        (gettext("Qualidade do JPEG"), quality.clone().upcast()),
        (gettext("Tamanho"), size.clone().upcast()),
    ];
    for (i, (name, w)) in rows.iter().enumerate() {
        let l = gtk::Label::new(Some(name));
        l.set_xalign(0.0);
        grid.attach(&l, 0, i as i32, 1, 1);
        grid.attach(w, 1, i as i32, 1, 1);
    }
    // the colours go out in sRGB, or in the profile of the paper proof when there is one
    let profile = ui.proof.output();
    let mut profiles = vec![gettext("sRGB (padrão)")];
    profiles.extend(profile.iter().map(|o| o.profile.name.clone()));
    let color = gtk::DropDown::from_strings(&profiles.iter().map(String::as_str).collect::<Vec<_>>());
    let color_label = gtk::Label::new(Some(&gettext("Perfil de cor")));
    color_label.set_xalign(0.0);
    grid.attach(&color_label, 0, 3, 1, 1);
    grid.attach(&color, 1, 3, 1, 1);
    let gps = gtk::CheckButton::with_label(&gettext("Manter localização (GPS)"));
    grid.attach(&gps, 0, 4, 2, 1);
    let cmyk_note = gtk::Label::new(Some(&gettext(
        "Um perfil CMYK só pode ser gravado em TIFF: JPEG e PNG não guardam as quatro tintas. Escolha TIFF ou o perfil sRGB.",
    )));
    cmyk_note.set_xalign(0.0);
    cmyk_note.set_wrap(true);
    cmyk_note.set_max_width_chars(44);
    cmyk_note.add_css_class("info-foto");
    cmyk_note.set_visible(false);
    grid.attach(&cmyk_note, 0, 5, 2, 1);
    let q = quality.clone();
    format.connect_selected_notify(move |f| q.set_sensitive(f.selected() == 0));
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    buttons.set_focusable(false);
    let cancel = gtk::Button::with_label(&gettext("Cancelar"));
    let go = gtk::Button::with_label(&if batch.is_some() {
        gettext("Escolher a pasta…")
    } else {
        gettext("Escolher onde salvar…")
    });
    go.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&go);
    grid.attach(&buttons, 0, 6, 2, 1);
    dialog.set_child(Some(&grid));
    // a CMYK profile goes in a TIFF only (the formats 2 and 4 of the list)
    let cmyk = profile
        .as_ref()
        .is_some_and(|o| o.profile.kind == proof::Kind::Cmyk);
    let fit = glib::clone!(
        #[weak]
        format,
        #[weak]
        color,
        #[weak]
        go,
        #[weak]
        cmyk_note,
        move || {
            let refused = cmyk && color.selected() == 1 && !matches!(format.selected(), 2 | 4);
            cmyk_note.set_visible(refused);
            go.set_sensitive(!refused);
        }
    );
    format.connect_selected_notify(glib::clone!(
        #[strong]
        fit,
        move |_| fit()
    ));
    color.connect_selected_notify(glib::clone!(
        #[strong]
        fit,
        move |_| fit()
    ));
    cancel.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| dialog.close()
    ));
    let ui2 = ui.clone();
    go.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| {
            let f = match format.selected() {
                0 => export::Format::Jpeg(quality.value() as u8),
                1 => export::Format::Png { sixteen: true },
                2 => export::Format::Tiff { sixteen: true },
                3 => export::Format::Png { sixteen: false },
                _ => export::Format::Tiff { sixteen: false },
            };
            let long_edge = [None, Some(3840), Some(2048), Some(1080)][size.selected().min(3) as usize];
            dialog.close();
            let out = if color.selected() == 1 {
                profile.clone()
            } else {
                None
            };
            match &batch {
                Some(photos) => {
                    batch_export::choose_folder(&ui2, photos.clone(), f, long_edge, gps.is_active(), out)
                }
                None => choose_target(&ui2, f, long_edge, gps.is_active(), out),
            }
        }
    ));
    dialog.present();
    Some(dialog)
}

fn choose_target(
    ui: &Rc<Ui>,
    format: export::Format,
    long_edge: Option<u32>,
    keep_gps: bool,
    color: Option<export::Output>,
) {
    let Some(photo) = ui.state.borrow().photo.clone() else {
        return;
    };
    let save = gtk::FileDialog::builder()
        .title(gettext("Exportar foto"))
        .initial_name(export::suggested_name(&photo, format))
        .modal(true)
        .build();
    if let Some(dir) = photo.parent() {
        save.set_initial_folder(Some(&gio::File::for_path(dir)));
    }
    let ui = ui.clone();
    save.save(Some(&ui.window.clone()), gio::Cancellable::NONE, move |r| {
        if let Some(target) = r.ok().and_then(|f| f.path()) {
            export_to(&ui, &photo, target, format, long_edge, keep_gps, color);
        }
    });
}

/// Exports `photo`, the one open when the name was asked for, to `target`, and says how it went. A file there now is replaced, as the person has agreed to;
/// one that comes meanwhile is not.
fn export_to(
    ui: &Rc<Ui>,
    photo: &Path,
    target: PathBuf,
    format: export::Format,
    long_edge: Option<u32>,
    keep_gps: bool,
    color: Option<export::Output>,
) {
    // it may have left while the name was being chosen: the card has another by now, or this one without its edits
    if ui.state.borrow().photo.as_deref() != Some(photo) {
        let said = gettext("A foto não pôde ser exportada.");
        // asked again, it is there already
        if !says(ui, &said) {
            tell_under(ui, said);
        }
        return;
    }
    let edits = ui.state.borrow().history.current().clone();
    let without = found::left_out(&edits, &ui.state.borrow().maps, ui.state.borrow().points_moved);
    let answer = ui.state.borrow().worker.export(edits, long_edge);
    let exif = ui.state.borrow().exif.clone();
    tell_export(ui, &gettext("Exportando…"));
    let replace = target.exists();
    // the window may be closed meanwhile: the program ends after the file is written
    let hold = ui.window.application().map(|app| app.hold());
    let cancel = Arc::new(AtomicBool::new(false));
    ui.exporting.borrow_mut().push(cancel.clone());
    ui.answered.set(false);
    let (tx, rx) = async_channel::bounded(1);
    let (c, refused) = (cancel.clone(), tx.clone());
    // shortcut: no progress bar and no cancel; the export takes a second or two, add them if large files make it longer.
    let asked = on_a_thread(move || {
        #[cfg(test)]
        batch_export::held(&c);
        let write = || match export::answer(&answer, &c, export::CARD_LIMIT) {
            // without the line of a panic, as the reader that panics in a test
            #[cfg(test)]
            Ok(_) if batch_export::PANICS.swap(false, std::sync::atomic::Ordering::Relaxed) => {
                std::panic::resume_unwind(Box::new("the writer panicked"))
            }
            Ok(picture) => export::write_unless(
                &c,
                &target,
                replace,
                &picture,
                format,
                exif.as_deref(),
                keep_gps,
                color.as_ref(),
            ),
            Err(e) => Err(e.said()),
        };
        // the window waits for an end, whatever this comes to
        let done = caught(write).unwrap_or_else(|said| Err(reason::technical(said)));
        let _ = tx.send_blocking(done);
    });
    if let Err(e) = asked {
        let _ = refused.try_send(Err(reason::of_the_system(&e)));
    }
    let ui = ui.clone();
    glib::MainContext::default().spawn_local(async move {
        let went = rx.recv().await;
        ui.exporting.borrow_mut().retain(|c| !Arc::ptr_eq(c, &cancel));
        batch_export::ended(&ui);
        let cancelled = cancel.load(std::sync::atomic::Ordering::Relaxed);
        let text = match went {
            Ok(Ok(target)) => {
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let done = format!("{} {name}", gettext("Exportada:"));
                without.map_or(done.clone(), |what| format!("{done}\n{what}"))
            }
            // by the person, whose window may have stayed
            Ok(Err(_)) if cancelled => gettext("Exportação cancelada"),
            Ok(Err(e)) => format!("{}\n{e}", gettext("A foto não pôde ser exportada.")),
            Err(_) => return,
        };
        if !cancelled {
            batch_export::tell_outside(&ui, &text);
        }
        drop(hold);
        tell_export(&ui, &text);
    });
}

/// Says how the export goes, under the edits that could not be written, if that is there.
fn tell_export(ui: &Rc<Ui>, text: &str) {
    if ui.state.borrow().not_opened.is_some() {
        return tell(ui, text);
    }
    let failed = ui
        .unsaved
        .borrow()
        .iter()
        .map(|u| u.said.clone())
        .find(|said| says(ui, said));
    show_notice(ui, &failed.map_or(text.into(), |said| format!("{said}\n{text}")));
}

fn changed(ui: &Rc<Ui>, e: Edits) {
    {
        let mut st = ui.state.borrow_mut();
        if st.settling_from.is_none() {
            st.settling_from = Some(st.history.current().clone());
        }
        st.history.preview(e);
        if let Some(t) = st.settle_timer.take() {
            t.remove();
        }
        let weak = Rc::downgrade(ui);
        st.settle_timer = Some(glib::timeout_add_local_once(SETTLE, move || {
            if let Some(ui) = weak.upgrade() {
                ui.state.borrow_mut().settle_timer = None;
                settle(&ui);
            }
        }));
    }
    set_values(ui);
    set_title(ui, true);
    request(ui);
    sync_source(ui);
}

/// The Lens section's switch changes the source: when the edits ask for the camera's correction (or no
/// longer do) the photo is opened again from its file and sent to the render thread, as opening is.
fn sync_source(ui: &Rc<Ui>) {
    let (want, other) = {
        let st = ui.state.borrow();
        let want = st.history.current().lens.camera;
        (want, st.lens_calibration && want != st.source_lens)
    };
    if other {
        read_again(ui, want);
    }
}

/// How soon the card may be lost again without that being said (our own design): a photo that does not fit would be
/// read and lost without end.
const LOST_AGAIN: Duration = Duration::from_secs(10);

/// The card went and is there again with nothing on it: the photo is read again from its file and sent to it.
fn card_lost(ui: &Rc<Ui>) {
    let again = {
        let mut st = ui.state.borrow_mut();
        (st.lost, st.maps_sent) = (true, None);
        let soon = st
            .lost_at
            .replace(std::time::Instant::now())
            .is_some_and(|t| t.elapsed() < LOST_AGAIN);
        // however long that took, a photo read again that was never drawn may be what brings it down
        !std::mem::replace(&mut st.drawn, false) || soon
    };
    if again {
        tell_card(ui, &revela_render::Error::Lost);
    } else {
        request(ui);
    }
}

/// Says that the card failed, over the edits that could not be written and where the edits or the marks are: that is still
/// so, and may not have been read yet.
fn tell_card(ui: &Rc<Ui>, e: &revela_render::Error) {
    if ui.state.borrow().not_opened.is_some() {
        // of the photo that left
        return;
    }
    let told = card_failed(e);
    let mut text = told.clone();
    let failed: Vec<String> = ui.unsaved.borrow().iter().map(|u| u.said.clone()).collect();
    for under in failed.into_iter().chain([edits_elsewhere(), marks_elsewhere()]) {
        // two photos may have failed for the same reason
        if says(ui, &under) && !text.contains(&under) {
            text = format!("{text}\n{under}");
        }
    }
    show_notice(ui, &text);
    ui.card_told.replace(told);
}

fn card_failed(e: &revela_render::Error) -> String {
    let sentence = gettext(
        "A placa de vídeo não deu conta da foto; a memória dela pode ter acabado. Feche outros programas que usam a placa e tente de novo.",
    );
    reason::of_the_card(e).map_or(sentence.clone(), |why| format!("{sentence}\n{why}"))
}

/// Reads the open photo again from its file, with the camera's lens correction or without it, and sends it to the
/// render thread.
fn read_again(ui: &Rc<Ui>, want: bool) {
    let (path, edits, had, maps_file) = {
        let mut st = ui.state.borrow_mut();
        let Some(path) = st.photo.clone() else { return };
        let maps_file = st
            .file
            .clone()
            .unwrap_or_else(|| EditsFile::new(&path, &library_view::data_dir()));
        (
            path,
            st.history.current().clone(),
            std::mem::replace(&mut st.source_lens, want),
            maps_file,
        )
    };
    let serial = ui.opening.get() + 1;
    ui.opening.set(serial);
    // another photo that was on its way is not waited for any more
    unsay_slow(ui);
    let (tx, rx) = async_channel::bounded(1);
    let (refused, asked) = (tx.clone(), ui.opening.clone());
    let folder = path.parent().unwrap_or(&path).to_path_buf();
    let began = ui.readers.read(&folder, move || {
        if asked.get() != serial {
            return;
        }
        let photo = read_photo(&path, want);
        // a map of the photo opened this way was left aside when it was opened the other
        let maps = photo.as_ref().map_or(vec![], |p| {
            found::maps_of(&maps_file, &edits, p.upright(), p.points_moved())
        });
        let _ = tx.send_blocking((photo, maps));
    });
    if let Err(e) = began {
        let _ = refused.try_send((Err(revela_abrir::Error::Common(e.to_string())), vec![]));
    }
    let ui = ui.clone();
    glib::MainContext::default().spawn_local(async move {
        let came = rx.recv().await;
        if ui.opening.get() != serial {
            return;
        }
        ui.arrived.set(serial);
        let Ok((result, maps)) = came else { return };
        match result {
            Ok(photo) => {
                {
                    let mut st = ui.state.borrow_mut();
                    for (id, map) in maps {
                        if st.maps.iter().all(|(had, _)| *had != id) {
                            st.maps.push((id, map));
                        }
                    }
                    let scene = photo.kind == revela_abrir::Kind::Raw;
                    st.size = photo.upright();
                    st.points_moved = photo.points_moved();
                    st.worker.set_photo(
                        photo.width,
                        photo.height,
                        photo.orientation,
                        photo.base_exposure,
                        scene,
                        photo.rgb,
                    );
                    // also when the card went again meanwhile: it goes on with its maps, and is not read once more
                    st.lost = false;
                }
                set_title(&ui, false);
                request(&ui);
                thumbnails(&ui);
                found::source_changed(&ui);
            }
            Err(e) => {
                ui.state.borrow_mut().source_lens = had;
                show_notice(
                    &ui,
                    &format!(
                        "{}\n{}",
                        gettext("Não foi possível abrir a foto."),
                        reason::of_a_photo(&e)
                    ),
                );
            }
        }
    });
}

/// `path` did not open: the photo before it leaves, with its name and its edits, or it would be taken for this one.
fn leave_photo(ui: &Rc<Ui>, path: PathBuf) {
    {
        let mut st = ui.state.borrow_mut();
        st.photo = None;
        st.not_opened = Some(path);
        st.file = None;
        st.exif = None;
        st.zoom = None;
        st.maps = Default::default();
        st.history = History::new(Edits::default());
        // a picture of it on its way comes to nothing
        st.serial += 1;
    }
    ui.masks.selected.set(None);
    ui.healing.selected.set(None);
    found::forget(ui);
    // as large as it was, or the panels beside it would change their width
    let empty = ui
        .picture
        .paintable()
        .map(|p| gdk::Paintable::new_empty(p.intrinsic_width(), p.intrinsic_height()));
    ui.picture.set_paintable(empty.as_ref());
    let blank = |n: usize| -> Vec<_> {
        (0..n)
            .map(|_| revela_render::Thumbnail {
                width: 3,
                height: 2,
                pixels: vec![0; 3 * 2 * 4],
            })
            .collect()
    };
    let ids = ui.looks.ids();
    ui.simple.set_pictures(&ids, &blank(ids.len()));
    ui.looks.set_pictures(blank(ids.len()));
    ui.looks.set_preset_pictures(blank(ui.presets.borrow().len()));
    ui.scopes
        .set_data(Default::default(), Default::default(), Default::default());
    set_sliders(ui);
    set_title(ui, false);
    refresh_actions(ui);
}

/// The camera's switch and the hint under it, as the open photo and its edits have them.
fn refresh_lens(ui: &Rc<Ui>) {
    let (photo, calibration, on) = {
        let st = ui.state.borrow();
        (
            st.photo.is_some(),
            st.lens_calibration,
            st.history.current().lens.camera,
        )
    };
    ui.state.borrow_mut().quiet = true;
    ui.lens.camera.set_active(on && calibration);
    ui.state.borrow_mut().quiet = false;
    ui.lens.camera.set_sensitive(photo && calibration);
    ui.lens.hint.set_visible(photo && !calibration);
    ui.lens.fringes_auto.set_sensitive(photo);
}

/// Wires the Lens section's switch and the fringes' Automático.
fn connect_lens(ui: &Rc<Ui>) {
    let weak = Rc::downgrade(ui);
    ui.lens.camera.connect_toggled(move |b| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.state.borrow().quiet {
            return;
        }
        let mut e = ui.state.borrow().history.current().clone();
        e.lens.camera = b.is_active();
        changed(&ui, e);
        settle(&ui);
    });
    let weak = Rc::downgrade(ui);
    ui.lens.fringes_auto.connect_clicked(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.state.borrow().photo.is_none() {
            return;
        }
        settle(&ui);
        let now = ui.state.borrow().history.current().clone();
        // shortcut: waits on the render thread, as Auto does; the measure is already made on opening.
        let Ok(edits) = ui.state.borrow().worker.fringes(now.clone()).recv() else {
            return;
        };
        if edits != now {
            changed(&ui, edits);
            settle(&ui);
            set_sliders(&ui);
        }
    });
}

/// The window goes: the change in progress is kept, and from there on it has no photo, so nothing still on its
/// way (a search, a photo opening, a timer, the notice of a paste) writes over what another window does.
fn close(ui: &Rc<Ui>) {
    settle(ui);
    ui.closed.set(true);
    found::forget(ui);
    ui.undo_batch.borrow_mut().clear();
    // a photo still opening is no longer the one waited for
    ui.opening.set(ui.opening.get() + 1);
    {
        let mut st = ui.state.borrow_mut();
        st.photo = None;
        st.file = None;
    }
    let its_own = |w: &gtk::Window| w.transient_for().as_ref() == Some(ui.window.upcast_ref());
    for dialog in gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Window>().ok())
        .filter(its_own)
    {
        dialog.destroy();
    }
    // the window and its state hold each other, so nothing is dropped: the card's thread is ended here
    ui.window.set_visible(false);
    // the disk and the card are waited for away from the loop, which goes on for the other windows, and for one opened
    // meanwhile; the program does not end before that
    let hold = ui.window.application().map(|app| app.hold());
    let thread = ui.state.borrow_mut().worker.end();
    #[cfg(test)]
    CLOSING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    glib::MainContext::default().spawn_local(async move {
        let stuck = gio::spawn_blocking(move || {
            revela_ajustes::wait_for_writes();
            let drawing = || thread.as_ref().is_some_and(|t| !t.is_finished());
            revela_render::wait_for(revela_render::END_WAIT, || !drawing() && !found::searching());
            thread.filter(|t| !t.is_finished())
        })
        .await;
        STUCK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(stuck.ok().flatten());
        #[cfg(test)]
        CLOSING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        drop(hold);
    });
}

/// The windows closed whose work is still waited for.
#[cfg(test)]
static CLOSING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Ends the change in progress: one undo step, and the edits on their way to the disk.
fn settle(ui: &Rc<Ui>) {
    {
        let mut st = ui.state.borrow_mut();
        if let Some(t) = st.settle_timer.take() {
            t.remove();
        }
        let Some(before) = st.settling_from.take() else {
            return;
        };
        st.history.commit(before);
    }
    write(ui);
    set_title(ui, false);
    refresh_actions(ui);
    thumbnails(ui);
}

/// Edits that could not be written, which their file has: they are written again when the window closes, or the photo is
/// opened again.
struct Unsaved {
    file: EditsFile,
    /// What was said of it.
    said: String,
}

/// Sends the edits as they are to the disk, which the window does not wait for; it says so if they cannot be written.
fn write(ui: &Rc<Ui>) {
    write_and_tell(ui, |_| {});
}

type Went = Result<Option<PathBuf>, SaveError>;

/// As [`write`]; `told` hears how it went, away from the window, unless later edits take the place of these first.
fn write_and_tell(ui: &Rc<Ui>, told: impl FnOnce(&Went) + Send + 'static) {
    // the photo these edits are of, if it is not about to be another
    let opened = (ui.arrived.get() == ui.opening.get()).then(|| ui.opening.get());
    let (file, edits) = {
        let st = ui.state.borrow();
        let Some(file) = &st.file else { return };
        (file.clone(), st.history.current().clone())
    };
    ui.stayed.set(0);
    // of the photo as it was opened before: these go on from what is on the screen
    let before = ui
        .unsaved
        .borrow_mut()
        .extract_if(.., |u| u.file.photo() == file.photo() && !u.file.is(&file))
        .next();
    if let Some(u) = before {
        // they may be on their way again
        u.file.forget_unsaved();
        unsay(ui, &u.said);
    }
    // a copy of these edits as they were does not have the change
    ui.copies.borrow_mut().retain(|(f, _)| !f.is(&file));
    say_kept(ui);
    send(ui, file, opened, |file, done| {
        file.save_later(&edits, move |went| {
            told(&went);
            done(went)
        })
    });
}

/// Sends again the edits that could not be written: those of `photo`, or all.
fn write_again(ui: &Rc<Ui>, photo: Option<&Path>) {
    let again: Vec<_> = ui
        .unsaved
        .borrow()
        .iter()
        .map(|u| u.file.clone())
        .filter(|f| photo.is_none_or(|p| p == f.photo()))
        .collect();
    for file in again {
        send(ui, file, None, |file, done| file.save_again_later(done));
    }
}

/// What was written by [`complain`].
#[cfg(test)]
static COMPLAINED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(vec![]);

/// Writes a line of what went wrong where who started the program reads it: the window may be closed by now.
fn complain(what: std::fmt::Arguments) {
    // not `eprintln!`, which panics when nobody reads that output: the window would not be told
    #[cfg(test)]
    COMPLAINED.lock().unwrap().push(what.to_string());
    let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("revela: {what}\n"));
}

type Done = Box<dyn FnOnce(Went) + Send>;

/// Follows a write of `file` asked for by `ask`.
fn send(ui: &Rc<Ui>, file: EditsFile, opened: Option<u64>, ask: impl FnOnce(&EditsFile, Done)) {
    let (tx, rx) = async_channel::bounded(1);
    let done: Done = Box::new(move |r| {
        // the window may be closed by now, with nobody left to tell
        if let Err(e) = &r {
            complain(format_args!("the edits were not saved: {e}"));
        }
        let _ = tx.send_blocking(r);
    });
    ask(&file, done);
    ui.writing.set(ui.writing.get() + 1);
    let weak = Rc::downgrade(ui);
    glib::MainContext::default().spawn_local(async move {
        let (went, Some(ui)) = (rx.recv().await, weak.upgrade()) else {
            return;
        };
        ui.writing.set(ui.writing.get() - 1);
        // by the window, and not a second try that found nothing to do
        let changed = opened.is_some() && matches!(went, Ok(Ok(_)));
        // nothing comes when later edits took the place of these, and it is theirs to say how it went
        if went.is_ok() {
            let before = ui.unsaved.borrow().iter().position(|u| u.file.is(&file));
            if let Some(u) = before.map(|at| ui.unsaved.borrow_mut().remove(at)) {
                unsay(&ui, &u.said);
            }
            // said again below when it is still so
            let swapped = ui.swapped.borrow_mut().take_if(|(f, _)| f.is(&file));
            if let Some((_, said)) = swapped {
                unsay(&ui, &said);
            }
        }
        if let Ok(Ok(_)) = &went {
            copy::written(&ui, file.photo());
        }
        // nor does it matter that edits failed which others took the place of since
        let went = went.unwrap_or(Ok(None)).or_else(|e| {
            if file.has_unsaved() || matches!(e, SaveError::Overtaken { .. } | SaveError::Swapped { .. }) {
                Err(e)
            } else {
                Ok(None)
            }
        });
        let failed = went.is_err();
        // changed since: these stay, or others of the photo lost
        let lost = matches!(went, Err(SaveError::Overtaken { .. }));
        if changed || lost || matches!(went, Ok(Some(_))) {
            ui.overtaken
                .borrow_mut()
                .retain(|f| !(f.is(&file) || lost && f.photo() == file.photo()));
            ui.copies.borrow_mut().retain(|(f, _)| !f.is(&file));
            say_kept(&ui);
        }
        match went {
            Err(SaveError::Overtaken { .. }) => {
                ui.overtaken.borrow_mut().push(file.clone());
                say_kept(&ui);
            }
            Err(e) => {
                // over a photo that is not theirs, whose they are is said
                let another = *ui.asked_photo.borrow() != file.photo();
                if let SaveError::Kept { kept, .. } | SaveError::Swapped { kept } = &e {
                    let mut copies = ui.copies.borrow_mut();
                    copies.retain(|(f, _)| !f.is(&file));
                    copies.push((file.clone(), kept.clone()));
                }
                let said = match &e {
                    // or it was, and the one that took its place was opened by the same path
                    SaveError::Swapped { kept }
                        if another
                            // the same path is on its way again
                            || opened.unwrap_or(ui.arrived.get()) != ui.opening.get()
                            || ui
                                .state
                                .borrow()
                                .file
                                .as_ref()
                                .is_some_and(|open| !open.is(&file)) =>
                    {
                        copy_of_another_is_in(&file, kept)
                    }
                    SaveError::Swapped { kept } => swapped_is_in(kept),
                    SaveError::Kept { kept, why } => {
                        let said = if another {
                            copy_of_another_is_in(&file, kept)
                        } else {
                            copy_is_in(kept)
                        };
                        format!("{said}\n{}", reason::of_a_write(why))
                    }
                    e => {
                        // the copy may have been made while the change was on its way
                        if opened.is_some() {
                            ui.copies.borrow_mut().retain(|(f, _)| !f.is(&file));
                        }
                        let said = if another {
                            gettext("Os ajustes de {foto} não puderam ser guardados.")
                                .replace("{foto}", &name_of(&file))
                        } else {
                            gettext("Os ajustes não puderam ser guardados.")
                        };
                        format!("{said}\n{}", reason::of_a_write(e))
                    }
                };
                let card = ui.card_told.borrow().clone();
                if !card.is_empty() && says(&ui, &card) {
                    // the card has not been well since: both are so; that the edits of this photo stay in this computer is
                    // not, by now
                    if !another {
                        unsay(&ui, &edits_elsewhere());
                    }
                    tell_under(&ui, said.clone());
                } else {
                    tell(&ui, &said);
                }
                if matches!(e, SaveError::Swapped { .. }) {
                    // nothing is left to write
                    ui.swapped.replace(Some((file, said)));
                } else {
                    ui.unsaved.borrow_mut().push(Unsaved { file, said });
                }
            }
            Ok(Some(path)) if path.starts_with(library_view::data_dir()) => {
                // written again, or as the next photo loads, it is of no opening
                let now = ui.arrived.get() == ui.opening.get()
                    && ui.state.borrow().photo.as_deref() == Some(file.photo());
                let opened = opened.or(now.then(|| ui.opening.get()));
                // no `return`: a window that waits for the disk is closed below
                if opened.is_none() || opened != ui.edits_read.get() {
                    untold::note(untold::What::Edits, file.photo());
                    // it speaks of the photo on the screen: another one opened meanwhile is not told of it, nor a window that went
                    // Said once in each opening, unless another notice took its place before it was read.
                    let replaced = ui.notice.is_visible() && !says(&ui, &edits_elsewhere());
                    if opened == Some(ui.opening.get()) && (replaced || !ui.told_elsewhere.get()) {
                        tell_edits_elsewhere(&ui, file.photo());
                    }
                }
            }
            // no longer true
            Ok(Some(path))
                if opened == Some(ui.opening.get()) && !path.starts_with(library_view::data_dir()) =>
            {
                unsay(&ui, &edits_elsewhere())
            }
            Ok(_) => {}
        }
        after_a_write(&ui, failed, true);
    });
}

/// A write ended: a window that waits for the disk closes, or stays when it `failed`, which the notice says or not.
fn after_a_write(ui: &Rc<Ui>, failed: bool, in_the_notice: bool) {
    if ui.closed.get() {
        return;
    }
    if failed && !in_the_notice {
        ui.lost.set(true);
    }
    if failed && ui.closing.replace(false) {
        // the window stays, with what was said of it in sight
        ui.stayed.set(ui.stayed.get() + 1);
        if in_the_notice {
            show_view(ui, false);
        }
        // said before the person asked to close: it is why the window is still there
        forget_told(ui, None);
    } else if ui.writing.get() == 0
        && (ui.closing.get()
            || ui.stayed.get() > 0
                && !ui.lost.get()
                && ui.overtaken.borrow().is_empty()
                && ui.copies.borrow().is_empty()
                && ui.unsaved.borrow().is_empty()
                && ui.state.borrow().settling_from.is_none())
    {
        // also when it stayed for edits whose later ones are written now, unless a slider is being moved
        ui.window.close();
    }
}

fn copy_is_in(kept: &Path) -> String {
    gettext("Os ajustes não puderam ser guardados. Uma cópia deles ficou em {path}.")
        .replace("{path}", &kept.to_string_lossy())
}

/// The same when another photo took the place of the one on the screen.
fn swapped_is_in(kept: &Path) -> String {
    gettext("O arquivo desta foto foi trocado por outro enquanto ela estava aberta. Os ajustes não foram gravados junto dele: uma cópia deles ficou em {caminho}.")
        .replace("{caminho}", &kept.to_string_lossy())
}

/// The same with the name of the photo, which is not the one on the screen.
fn copy_of_another_is_in(file: &EditsFile, kept: &Path) -> String {
    let said = gettext("Os ajustes de {foto} não puderam ser guardados. Uma cópia deles ficou em {path}.");
    fill(
        &said,
        &[("{foto}", &name_of(file)), ("{path}", &kept.to_string_lossy())],
    )
}

/// `text` with each of the `holes` filled in one pass: what fills one, as the name of a file, may read as another.
fn fill(text: &str, holes: &[(&str, &str)]) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while let Some((at, (hole, with))) = holes
        .iter()
        .filter_map(|h| Some((rest.find(h.0)?, h)))
        .min_by_key(|f| f.0)
    {
        out.push_str(&rest[..at]);
        out.push_str(with);
        rest = &rest[at + hole.len()..];
    }
    out + rest
}

fn name_of(file: &EditsFile) -> String {
    file.photo()
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The names of the first of the photos, and how many more there are.
fn names_of<'a>(photos: impl ExactSizeIterator<Item = &'a Path>) -> String {
    // so many names, for the line to stay low (our own design)
    const NAMED: usize = 3;
    let more = photos.len().saturating_sub(NAMED);
    let names: Vec<_> = photos
        .take(NAMED)
        .map(|p| p.file_name().unwrap_or_default().to_string_lossy())
        .collect();
    let names = names.join(", ");
    if more == 0 {
        return names;
    }
    gettext("{names} e mais {n}")
        .replace("{n}", &more.to_string())
        .replace("{names}", &names)
}

/// The notice says, where the person is, that a copy of the edits of `file` is in `kept`.
fn in_notice(ui: &Rc<Ui>, file: &EditsFile, kept: &Path) -> bool {
    ui.notice.is_mapped()
        && (says(ui, &copy_is_in(kept))
            || says(ui, &swapped_is_in(kept))
            || says(ui, &copy_of_another_is_in(file, kept)))
}

/// Writes the line under the views: the photos whose edits lost to newer ones and are in a copy, where the copies are that
/// the notice does not say, and that the marks of a folder stay in this computer. With none there is no line.
fn say_kept(ui: &Rc<Ui>) {
    let photos = ui.overtaken.borrow();
    let sentence = ngettext(
        "Esta foto foi mudada em outro lugar, e aquela mudança ficou. Os ajustes desta janela foram guardados no mesmo lugar, com .unread no nome.",
        "Estas fotos foram mudadas em outro lugar, e aquelas mudanças ficaram. Os ajustes desta janela foram guardados no mesmo lugar, com .unread no nome.",
        photos.len() as u32,
    );
    // which photo, always: another may come to the screen meanwhile
    let names = names_of(photos.iter().map(EditsFile::photo));
    let copies = (!photos.is_empty()).then(|| (format!("{sentence}\n{names}"), None));
    let elsewhere = ui
        .copies
        .borrow()
        .iter()
        .filter(|(file, kept)| !in_notice(ui, file, kept))
        .map(|(file, kept)| (copy_is_in(kept), Some(copy_of_another_is_in(file, kept))))
        .collect::<Vec<_>>();
    // two folders of the same name are one line
    let mut marks: Vec<String> = vec![];
    for text in ui.marks_below.borrow().iter().map(MarksBelow::text) {
        if !marks.contains(&text) {
            marks.push(text);
        }
    }
    let marks = marks.into_iter().map(|text| (text, None));
    let slow = ui.slow.borrow().clone().map(|text| (text, None));
    let said: Vec<_> = copies
        .into_iter()
        .chain(elsewhere)
        .chain(marks)
        .chain(slow)
        .collect();
    let lines: Vec<_> = said.iter().map(|(text, _)| text.as_str()).collect();
    ui.kept_text.set_text(&lines.join("\n"));
    ui.kept_bar.set_visible(!said.is_empty());
    ui.kept_said.replace(said);
    announce(ui);
}

/// The strip's pictures made again with the edits as they are now.
fn thumbnails(ui: &Rc<Ui>) {
    let st = ui.state.borrow();
    if st.photo.is_none() {
        return;
    }
    let (tx, rx) = async_channel::bounded(1);
    let edge = looks_strip::EDGE * ui.window.scale_factor().max(1) as u32;
    st.worker.thumbnails(
        st.history.current().clone(),
        ui.looks.ids(),
        edge,
        Box::new(move |t| {
            let _ = tx.send_blocking(t);
        }),
    );
    let weak = Rc::downgrade(ui);
    glib::MainContext::default().spawn_local(async move {
        let (Ok(Ok(pictures)), Some(ui)) = (rx.recv().await, weak.upgrade()) else {
            return;
        };
        if ui.state.borrow().photo.is_none() {
            return;
        }
        ui.simple.set_pictures(&ui.looks.ids(), &pictures);
        ui.looks.set_pictures(pictures);
    });
    // the person's presets, on this photo
    let presets = ui.presets.borrow();
    if presets.is_empty() {
        return;
    }
    let base = st.history.current();
    let variants = presets.iter().map(|(_, p)| p.apply(base)).collect();
    let (tx, rx) = async_channel::bounded(1);
    st.worker.variants(
        base.crop,
        variants,
        edge,
        Box::new(move |t| {
            let _ = tx.send_blocking(t);
        }),
    );
    let weak = Rc::downgrade(ui);
    glib::MainContext::default().spawn_local(async move {
        let (Ok(Ok(pictures)), Some(ui)) = (rx.recv().await, weak.upgrade()) else {
            return;
        };
        if ui.state.borrow().photo.is_none() {
            return;
        }
        ui.looks.set_preset_pictures(pictures);
    });
}

/// Auto: Light and Colour worked out from the photo, as one step of the history.
fn auto_apply(ui: &Rc<Ui>) {
    if ui.state.borrow().photo.is_none() || ui.state.borrow().cropping.is_some() {
        return;
    }
    settle(ui);
    let answer = {
        let st = ui.state.borrow();
        st.worker.auto(st.history.current().clone())
    };
    // shortcut: waits on the render thread (a develop or two at most); move to a channel like the export's if a photo ever makes it long.
    let Ok(edits) = answer.recv() else { return };
    if edits == *ui.state.borrow().history.current() {
        return;
    }
    changed(ui, edits);
    settle(ui);
    set_sliders(ui);
}

fn step(ui: &Rc<Ui>, back: bool) {
    end_crop(ui, false);
    settle(ui);
    let moved = {
        let mut st = ui.state.borrow_mut();
        if back {
            st.history.undo()
        } else {
            st.history.redo()
        }
    };
    if moved {
        write(ui);
        show_edits(ui);
    }
}

/// The history went to other edits, all at once: the window shows them.
fn show_edits(ui: &Rc<Ui>) {
    set_sliders(ui);
    refresh_actions(ui);
    request(ui);
    thumbnails(ui);
    sync_source(ui);
}

/// The place of the photo, and the scale of the monitor it is on.
fn place_now(ui: &Rc<Ui>) -> (i32, i32, i32) {
    (
        ui.masks.frame.width(),
        ui.masks.frame.height(),
        ui.window.scale_factor().max(1),
    )
}

/// Develops the photo again for the place it has now, once that has stopped changing.
fn place_changed(ui: &Rc<Ui>) {
    if let Some(wait) = ui.place_wait.take() {
        wait.remove();
    }
    let weak = Rc::downgrade(ui);
    // longer than from one step of a drag to the next, and too short to be waited for (our own design)
    let wait = glib::timeout_add_local_once(Duration::from_millis(150), move || {
        let Some(ui) = weak.upgrade() else { return };
        ui.place_wait.take();
        if ui.asked_for.get() != place_now(&ui) {
            request(&ui);
        }
    });
    ui.place_wait.replace(Some(wait));
}

fn request(ui: &Rc<Ui>) {
    // a photo on its way goes to the card by itself
    if ui.state.borrow().lost && ui.arrived.get() == ui.opening.get() {
        ui.state.borrow_mut().lost = false;
        let want = ui.state.borrow().source_lens;
        read_again(ui, want);
        return proof_window::apply(ui);
    }
    let mut st = ui.state.borrow_mut();
    if st.photo.is_none() {
        return;
    }
    st.serial += 1;
    // the maps the masks name, before the first picture that needs them
    let maps: found::Maps = found::maps_for(&st.maps, st.history.current(), st.points_moved);
    let names: Vec<String> = maps.iter().map(|m| m.0.clone()).collect();
    if st.maps_sent.as_ref() != Some(&names) {
        st.maps_sent = Some(names);
        st.worker.set_maps(maps);
    }
    let place = place_now(ui);
    ui.asked_for.set(place);
    let scale = place.2 as u32;
    // The size of its place once it has one; before that, the window's.
    let (w, h) = match (place.0, place.1) {
        (w, h) if w > 1 && h > 1 => (w, h),
        _ => (ui.window.default_width() - 300, ui.window.default_height()),
    };
    // Space held shows the original whatever the view.
    let view = if st.space_down.is_some() {
        View::Original
    } else {
        st.view
    };
    let mut edits = st.history.current().clone();
    // The zoom is kept inside the picture as it is now (an undo may have changed the crop).
    let (area, photo) = (
        (w.max(64) as f32 * scale as f32, h.max(64) as f32 * scale as f32),
        edits.crop.size(st.size.0, st.size.1),
    );
    st.zoom = st.zoom.and_then(|z| view::zoom(z.scale, z.centre, photo, area));
    let region = st.zoom.map(|z| {
        let v = view::visible(Some(z), photo, area);
        Region {
            rect: v.rect,
            width: v.size.0,
            height: v.size.1,
        }
    });
    // While the crop is drawn, the whole straightened photo shows under the frame.
    if let Some(c) = &st.cropping {
        edits.crop = Crop {
            rect: [0.0, 0.0, 1.0, 1.0],
            ..c.crop
        };
    }
    ui.masks.frame.queue_draw();
    ui.healing.frame.queue_draw();
    // the mask being edited shows in red, except under the crop tool's frame
    let overlay = if st.cropping.is_none() {
        ui.masks.overlay(ui.mode.get() == simple::Mode::Pro)
    } else {
        None
    };
    let req = Request {
        edits,
        max_w: w.max(64) as u32 * scale,
        max_h: h.max(64) as u32 * scale,
        serial: st.serial,
        view,
        region,
        overlay,
    };
    st.worker.develop(req);
    let cursor = match (st.zoom.is_some(), st.pan.is_some()) {
        _ if ui.masks.picking() => Some("crosshair"),
        (_, true) => Some("grabbing"),
        (true, false) => Some("grab"),
        _ => None,
    };
    ui.picture.set_cursor_from_name(cursor);
}

/// The photo's size (cropped) and the area's, both as the develop sees them, in pixels.
fn view_sizes(ui: &Rc<Ui>) -> Option<((f32, f32), (f32, f32))> {
    let st = ui.state.borrow();
    if st.photo.is_none() || st.cropping.is_some() {
        return None;
    }
    let scale = ui.window.scale_factor().max(1) as f32;
    let area = (
        ui.picture.width().max(64) as f32 * scale,
        ui.picture.height().max(64) as f32 * scale,
    );
    Some((st.history.current().crop.size(st.size.0, st.size.1), area))
}

/// Zooms to the scale `to` gives from the one now, around the pointer (or the middle).
fn zoom_to(ui: &Rc<Ui>, to: impl Fn(f32) -> f32) {
    let Some((photo, area)) = view_sizes(ui) else {
        return;
    };
    let sf = ui.window.scale_factor().max(1) as f64;
    {
        let mut st = ui.state.borrow_mut();
        let now = st.zoom.map_or(view::fit_scale(photo, area), |z| z.scale);
        let at = st.pointer.map_or((area.0 / 2.0, area.1 / 2.0), |(x, y)| {
            ((x * sf) as f32, (y * sf) as f32)
        });
        st.zoom = view::zoom_at(st.zoom, to(now), at, photo, area);
    }
    request(ui);
}

fn zoom_by(ui: &Rc<Ui>, factor: f32) {
    zoom_to(ui, |s| s * factor);
}

fn zoom_fit(ui: &Rc<Ui>) {
    if ui.state.borrow_mut().zoom.take().is_some() {
        request(ui);
    }
}

/// Z: from fit to 100% at the pointer, and back.
fn zoom_toggle(ui: &Rc<Ui>) {
    if ui.state.borrow().zoom.is_some() {
        zoom_fit(ui)
    } else {
        zoom_to(ui, |_| 1.0)
    }
}

/// The pointer, the wheel with Ctrl, and the drag (middle button, or Space held) on the photo.
fn connect_zoom(ui: &Rc<Ui>) {
    let motion = gtk::EventControllerMotion::new();
    let weak = Rc::downgrade(ui);
    motion.connect_motion(move |_, x, y| {
        if let Some(ui) = weak.upgrade() {
            ui.state.borrow_mut().pointer = Some((x, y));
        }
    });
    let weak = Rc::downgrade(ui);
    motion.connect_leave(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.state.borrow_mut().pointer = None;
        }
    });
    ui.picture.add_controller(motion);

    let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    let weak = Rc::downgrade(ui);
    wheel.connect_scroll(move |c, _, dy| {
        let Some(ui) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if !c.current_event_state().contains(gdk::ModifierType::CONTROL_MASK)
            || ui.state.borrow().cropping.is_some()
        {
            return glib::Propagation::Proceed;
        }
        // Scrolling down moves away.
        zoom_by(&ui, view::STEP.powf(-dy as f32));
        glib::Propagation::Stop
    });
    ui.picture.add_controller(wheel);

    let drag = gtk::GestureDrag::new();
    drag.set_button(0);
    let weak = Rc::downgrade(ui);
    drag.connect_drag_begin(move |g, _, _| {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut st = ui.state.borrow_mut();
            let space = st.space_down.is_some();
            match (g.current_button(), st.zoom) {
                (b, Some(z)) if b == gdk::BUTTON_MIDDLE || (b == gdk::BUTTON_PRIMARY && space) => {
                    st.pan = Some(z);
                    st.panned |= space;
                }
                _ => return,
            }
        }
        request(&ui);
    });
    let weak = Rc::downgrade(ui);
    drag.connect_drag_update(move |_, dx, dy| {
        let Some(ui) = weak.upgrade() else { return };
        let Some((photo, area)) = view_sizes(&ui) else {
            return;
        };
        let sf = ui.window.scale_factor().max(1) as f32;
        {
            let mut st = ui.state.borrow_mut();
            let Some(start) = st.pan else { return };
            let centre = (
                start.centre.0 - dx as f32 * sf / start.scale,
                start.centre.1 - dy as f32 * sf / start.scale,
            );
            st.zoom = view::zoom(start.scale, centre, photo, area);
        }
        request(&ui);
    });
    let weak = Rc::downgrade(ui);
    drag.connect_drag_end(move |_, _, _| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.state.borrow_mut().pan.take().is_some() {
            request(&ui);
        }
    });
    ui.picture.add_controller(drag);
}

/// A box to tick in a column at the side, whose text goes on to another line where it does not fit: a large text would
/// make the column, and the window, wider.
fn check_in_a_column(text: &str) -> gtk::CheckButton {
    let check = gtk::CheckButton::with_label(text);
    if let Some(label) = std::iter::successors(check.first_child(), |w| w.next_sibling())
        .find_map(|w| w.downcast::<gtk::Label>().ok())
    {
        label.set_wrap(true);
        label.set_xalign(0.0);
    }
    check
}

/// Centres the window's own buttons (GTK's `windowcontrols`) found under `widget` in the bar.
fn center_window_controls(widget: &gtk::Widget) {
    let mut child = widget.first_child();
    while let Some(c) = child {
        if c.css_name() == "windowcontrols" {
            c.set_valign(gtk::Align::Center);
        } else {
            center_window_controls(&c);
        }
        child = c.next_sibling();
    }
}

/// A window of Revela's own over the main one: the theme in force and the main window's bar, so its
/// close button is the same small square; the window's title in it, or nothing.
fn dress_dialog(dialog: &gtk::Window, with_title: bool) {
    dialog.add_css_class("revela");
    theme::dress(dialog);
    let header = gtk::HeaderBar::new();
    header.add_css_class("moldura");
    if !with_title {
        header.set_title_widget(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0)));
    }
    header.connect_map(|h| center_window_controls(h.upcast_ref()));
    dialog.set_titlebar(Some(&header));
}

/// The About window: the version, the licence, and FlashRaw, which is built into the program and whose
/// licence asks for its notice to go with it. Revela's own window, so every word is in its catalogues.
fn about(ui: &Rc<Ui>) {
    let dialog = gtk::Window::builder()
        .transient_for(&ui.window)
        .modal(true)
        .resizable(false)
        .title(gettext("Sobre o Revela"))
        .build();
    dress_dialog(&dialog, false);
    let page = gtk::Box::new(gtk::Orientation::Vertical, 6);
    page.add_css_class("sobre-pagina");
    let icon = gtk::Image::from_icon_name("org.koema.Revela");
    icon.set_pixel_size(96);
    let name = gtk::Label::new(Some("Revela"));
    name.add_css_class("marca-nome");
    let line = |text: &str, class: &str| {
        let l = gtk::Label::new(None);
        l.set_markup(text);
        l.set_wrap(true);
        l.set_max_width_chars(48);
        l.set_justify(gtk::Justification::Center);
        if !class.is_empty() {
            l.add_css_class(class);
        }
        l
    };
    page.append(&icon);
    page.append(&name);
    page.append(&line(env!("CARGO_PKG_VERSION"), "sobre"));
    page.append(&line(
        &gettext("Editor de fotos para arquivos RAW de câmera e para os formatos comuns de imagem."),
        "",
    ));
    page.append(&line("<a href=\"https://koemaos.com.br\">koemaos.com.br</a>", ""));
    let link = |url: &str, text: &str| format!("<a href=\"{url}\">{text}</a>");
    let gpl = link(
        "https://www.gnu.org/licenses/gpl-3.0.html",
        &gettext("GNU GPL, versão 3 ou posterior"),
    );
    page.append(&line(
        &format!(
            "© 2026 Koema Project. {}",
            gettext("Software livre, sob a {licença}, sem nenhuma garantia.").replace("{licença}", &gpl)
        ),
        "sobre",
    ));
    // the notice FlashRaw's licence asks for: its copyright line and its licences, as they are written
    let flashraw = link("https://github.com/ybouane/flashraw", "FlashRaw");
    page.append(&line(
        &format!(
            "{}\n© 2026 Yassine Bouanane and FlashRaw contributors, MIT OR Apache-2.0",
            gettext("Os arquivos RAW são lidos pelo {flashraw}.").replace("{flashraw}", &flashraw)
        ),
        "sobre",
    ));
    dialog.set_child(Some(&page));
    dialog.present();
}

fn set_sliders(ui: &Rc<Ui>) {
    let e = ui.state.borrow().history.current().clone();
    ui.state.borrow_mut().quiet = true;
    for s in &ui.sliders {
        s.scale.set_value((s.get)(&e) as f64);
    }
    ui.state.borrow_mut().quiet = false;
    ui.curve.set(&e.curves);
    ui.looks.select(e.look.as_ref().map(|l| l.id.as_str()));
    ui.simple.select(e.look.as_ref().map(|l| l.id.as_str()));
    refresh_lens(ui);
    masks_tool::sync(ui);
    healing_tool::sync(ui);
    set_values(ui);
}

fn set_values(ui: &Rc<Ui>) {
    let e = ui.state.borrow().history.current().clone();
    for s in &ui.sliders {
        let v = (s.get)(&e);
        s.value.set_text(&(s.shown)(v));
    }
    for w in &ui.swatches {
        w.queue_draw();
    }
}

fn set_title(ui: &Rc<Ui>, pending: bool) {
    let st = ui.state.borrow();
    let name = st
        .photo
        .as_deref()
        .or(st.not_opened.as_deref())
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned());
    let text = match (name, pending) {
        (Some(n), true) => format!("{n} •"),
        (Some(n), false) => n,
        (None, _) => "Revela".into(),
    };
    ui.window.set_title(Some(&text));
    let (w, h) = st.size;
    ui.title.set_text(&match (&st.photo, &st.not_opened) {
        (Some(_), _) => format!("{}\u{2003}{w} × {h} px", text.trim_end_matches(" •")),
        (None, Some(_)) => text,
        (None, None) => String::new(),
    });
    ui.title.set_visible(!ui.title.text().is_empty());
}

/// Turns on what can be done now: with no photo open its controls and buttons do nothing, and in the other views the
/// shortcuts must not work on the photo behind them.
fn refresh_actions(ui: &Rc<Ui>) {
    let has_photo = ui.state.borrow().photo.is_some();
    let page = ui.views.visible_child_name();
    for name in DEVELOP_ACTIONS {
        let on = match page.as_deref() {
            // of the photos selected there
            Some("biblioteca") => name == "export",
            // these two show and hide what is over the photo, and need none
            Some("revelar") => has_photo || matches!(name, "clipping" | "waveform"),
            _ => false,
        };
        if let Some(a) = ui.window.lookup_action(name).and_downcast::<gio::SimpleAction>() {
            a.set_enabled(on);
        }
    }
    for s in &ui.sliders {
        s.scale.set_sensitive(has_photo);
    }
    ui.curve.set_sensitive(has_photo);
    ui.looks.root.set_sensitive(has_photo);
    ui.simple.root.set_sensitive(has_photo);
    ui.auto_button.set_sensitive(has_photo);
    ui.crop.start.set_sensitive(has_photo);
}

/// Notes a section (`name` is `None`) or one of its controls for the command palette.
fn add_target(
    targets: &mut Vec<palette::Target>,
    expander: &gtk::Expander,
    section: &str,
    name: Option<&str>,
    widget: &gtk::Widget,
    keywords: &str,
) {
    // shortcut: the id is the place in the list, so what the palette remembered of the panel is lost when
    // a version adds a control before it; give them fixed names if that is ever missed.
    let id = targets.len().to_string();
    targets.push(palette::Target {
        id,
        name: name.unwrap_or(section).to_owned(),
        keywords: keywords.to_owned(),
        section: section.to_owned(),
        expander: expander.clone(),
        widget: widget.clone(),
    });
}

/// Closes one of the bars under the views.
fn close_button() -> gtk::Button {
    let b = gtk::Button::from_icon_name("window-close-symbolic");
    b.set_tooltip_text(Some(&gettext("Fechar")));
    b.update_property(&[gtk::accessible::Property::Label(&gettext("Fechar"))]);
    b
}

/// How wide the notice about the photo may be where the photo has less than this, over the panels beside it: lines of
/// some forty-five letters (our own design).
const NOTICE_WIDTH: i32 = 380;

fn show_notice(ui: &Rc<Ui>, text: &str) {
    ui.notice.set_text(text);
    ui.notice.set_visible(true);
}

/// Tells the screen reader what is new in the notice and in the line under the views, each message whole, once: when this
/// turn of the main loop ends, as a message may be taken away and put back in it. What passes from one to the other, and
/// what stays when another message leaves, was told; gone and there again, it is new.
fn announce(ui: &Rc<Ui>) {
    if ui.announcing.replace(true) {
        return;
    }
    let weak = Rc::downgrade(ui);
    glib::idle_add_local_once(move || {
        if let Some(ui) = weak.upgrade() {
            ui.announcing.set(false);
            announce_new(&ui);
        }
    });
}

/// Has the notice announced again even in the same words, but for what `stays` in it; the line under the views was told.
fn forget_told(ui: &Rc<Ui>, stays: Option<String>) {
    let line = ui.kept_said.borrow();
    ui.announced.borrow_mut().retain(|t| {
        stays.as_ref() == Some(t)
            || line
                .iter()
                .any(|(text, named)| text == t || named.as_ref() == Some(t))
    });
    announce(ui);
}

fn announce_new(ui: &Rc<Ui>) {
    let before = ui.announced.take();
    let was_told = |text: &str| before.iter().any(|b| without(b, text).is_some());
    // the screen reader speaks for the window in use: in another, it waits for this one
    let in_sight = |w: &gtk::Widget| ui.window.is_active() && w.is_mapped();
    let (mut told, mut new, mut there) = (vec![], vec![], vec![]);
    if ui.notice.is_visible() {
        there.push((in_sight(ui.notice.upcast_ref()), ui.notice.text().to_string()));
    }
    for (text, named) in ui.kept_said.borrow().iter() {
        if named.as_deref().is_some_and(was_told) {
            told.push(text.clone());
        } else {
            there.push((in_sight(ui.kept_bar.upcast_ref()), text.clone()));
        }
    }
    for b in &before {
        let mut rest = vec![];
        for (seen, text) in there {
            if let Some(others) = without(&text, b) {
                told.push(b.clone());
                rest.extend(others.into_iter().map(|text| (seen, text)));
            } else {
                rest.push((seen, text));
            }
        }
        there = rest;
    }
    for (seen, text) in there {
        if was_told(&text) {
            told.push(text);
        } else if seen {
            told.push(text.clone());
            new.push(text);
        }
    }
    ui.announced.replace(told);
    // work may be lost: what is typed next must not cut it
    let mut failed: Vec<_> = ui.unsaved.borrow().iter().map(|u| u.said.clone()).collect();
    for (file, kept) in ui.copies.borrow().iter() {
        failed.extend([copy_is_in(kept), copy_of_another_is_in(file, kept)]);
    }
    let (urgent, others): (Vec<_>, Vec<_>) = new
        .into_iter()
        .partition(|text| failed.iter().any(|f| without(text, f).is_some()));
    use gtk::AccessibleAnnouncementPriority::{High, Medium};
    for (priority, texts) in [(High, urgent), (Medium, others)] {
        if !texts.is_empty() {
            say_aloud(&ui.window, &texts.join("\n"), priority);
        }
    }
}

/// Has the screen reader say `text`.
fn say_aloud(window: &impl IsA<gtk::Accessible>, text: &str, priority: gtk::AccessibleAnnouncementPriority) {
    #[cfg(test)]
    ANNOUNCED.with_borrow_mut(|all| all.push((priority, text.to_owned())));
    // from the window: a label is not there for the screen reader until it has been looked for
    announce::announce(window, text, priority);
}

#[cfg(test)]
thread_local! {
    /// What the screen reader was told.
    static ANNOUNCED: RefCell<Vec<(gtk::AccessibleAnnouncementPriority, String)>> = const { RefCell::new(vec![]) };
}

/// As [`show_notice`], but under why the photo asked for did not open, while there is no other in its place.
fn tell(ui: &Rc<Ui>, text: &str) {
    if ui.state.borrow().not_opened.is_none() {
        show_notice(ui, text);
    } else if !says(ui, text) {
        tell_under(ui, text.into());
    }
}

/// Says that the edits of the open photo stay in this computer.
fn tell_edits_elsewhere(ui: &Rc<Ui>, photo: &Path) {
    ui.told_elsewhere.set(true);
    // it takes the place of the same said of the marks
    unsay(ui, &marks_elsewhere());
    tell_under(ui, edits_elsewhere());
    let (photo, opening) = (photo.to_owned(), ui.opening.get());
    when_read(ui, edits_elsewhere(), move |ui| {
        if ui.opening.get() == opening {
            ui.edits_read.set(Some(opening));
            // it says it for the photo's marks too
            untold::forget(|what, path| what != untold::What::Folder && path == photo);
        }
    });
}

fn edits_elsewhere() -> String {
    gettext("A pasta desta foto não aceita gravação: os ajustes dela ficam guardados neste computador.")
}

/// The photo just opened says where its edits or its marks are, when that was not read yet: that is what it has `waiting`.
fn tell_untold(ui: &Rc<Ui>, waiting: Option<untold::What>) {
    let Some(file) = ui.state.borrow().file.clone() else {
        return;
    };
    let folder = file.photo().parent().map(Path::to_owned);
    let changed_there = file.changed_there_since();
    if changed_there {
        tell_under(
            ui,
            gettext(
                "Os ajustes desta foto foram mudados em outro lugar, e são esses que aparecem. Os que estavam guardados neste computador continuam nele.",
            ),
        );
    }
    if file.others_are_kept() {
        tell_under(
            ui,
            gettext(
                "Os ajustes guardados neste computador são de outra versão desta foto, ou de outra foto com o mesmo nome, e por isso não aparecem.",
            ),
        );
    }
    match waiting {
        // of the ones here it is said just above that they are here
        Some(untold::What::Edits) if changed_there => {}
        Some(untold::What::Edits) => tell_edits_elsewhere(ui, file.photo()),
        Some(untold::What::Marks) => tell_marks(ui, folder),
        Some(untold::What::Folder) => tell_marks_below(
            ui,
            folder.map(|folder| Marked {
                folder,
                refused: true,
            }),
        ),
        None => {}
    }
}

/// The time that something is in front of the person. A window minimised, on another workspace or behind the lock screen is
/// still mapped: the desktop says that it is suspended (KWin), and GTK goes on counting frames, or asks it for none (Koema
/// Comp).
#[derive(Default)]
struct Seen(Option<(Instant, i64)>);

impl Seen {
    /// What there is of it since the last time, and asks for one more frame to know of the next.
    fn more(&mut self, shown: &impl IsA<gtk::Widget>) -> Duration {
        let suspended = shown
            .root()
            .and_downcast::<gtk::Window>()
            .is_some_and(|w| w.is_suspended());
        let Some(clock) = shown.frame_clock().filter(|_| shown.is_mapped() && !suspended) else {
            self.0 = None;
            return Duration::ZERO;
        };
        shown.queue_draw();
        self.since(Instant::now(), clock.frame_counter())
    }

    fn since(&mut self, now: Instant, frame: i64) -> Duration {
        match self.0 {
            Some((_, before)) if before == frame => Duration::ZERO,
            before => {
                self.0 = Some((now, frame));
                // a longer way from one frame to the next, and nobody was looking (our own design)
                before
                    .map(|(at, _)| now - at)
                    .filter(|way| *way <= Duration::from_secs(2))
                    .unwrap_or_default()
            }
        }
    }
}

/// Runs `then` once the notice said `text` in front of the person for [`READ_AFTER`]: under another view the time stops, and
/// with another notice in its place it never runs.
fn when_read(ui: &Rc<Ui>, text: String, then: impl FnOnce(&Rc<Ui>) + 'static) {
    let nth = ui.notices_told.get().wrapping_add(1);
    ui.notices_told.set(nth);
    let (weak, mut then) = (Rc::downgrade(ui), Some(then));
    let (mut there, mut seen) = (Duration::ZERO, Seen::default());
    glib::timeout_add_local(LOOKED_AT, move || {
        let Some(ui) = weak
            .upgrade()
            .filter(|ui| !ui.closed.get() && ui.notices_told.get() == nth && says(ui, &text))
        else {
            return glib::ControlFlow::Break;
        };
        there += seen.more(&ui.notice);
        if there < READ_AFTER {
            return glib::ControlFlow::Continue;
        }
        if let Some(then) = then.take() {
            then(&ui);
        }
        glib::ControlFlow::Break
    });
}

/// Where the marks of the photos of these folders are was read.
fn marks_read(ui: &Rc<Ui>, folders: &[PathBuf]) {
    let mut told = ui.marks_told.borrow_mut();
    for folder in folders {
        if !told.contains(folder) {
            told.push(folder.clone());
        }
    }
    untold::forget(|what, path| match what {
        untold::What::Edits => false,
        untold::What::Marks => folders.iter().any(|f| path.parent() == Some(f)),
        untold::What::Folder => folders.iter().any(|f| path == f),
    });
}

fn marks_elsewhere() -> String {
    gettext("A pasta desta foto não aceita gravação: as marcas dela ficam guardadas neste computador.")
}

/// How long the notice is there before it counts as read (our own design: its two lines, read without hurry).
/// Longer for the tests, whose photos take their time to open.
const READ_AFTER: Duration = Duration::from_secs(if cfg!(test) { 8 } else { 5 });

/// How often what waits to be read is looked at, and not at each way to another photo: keys, the pointer, a folder read
/// again, another view.
const LOOKED_AT: Duration = Duration::from_millis(200);

/// Says that the marks of the photos of `folder` stay in this computer, unless that was read already. Another notice in its
/// place before that, or another folder, and it is said again at the next mark there.
fn tell_marks(ui: &Rc<Ui>, folder: Option<PathBuf>) {
    let Some(folder) = folder else { return };
    // the notice says it of this folder
    ui.marks_below.borrow_mut().retain(|m| !m.is_of(&folder));
    say_kept(ui);
    if ui.marks_told.borrow().contains(&folder) || says(ui, &marks_elsewhere()) {
        return;
    }
    tell_elsewhere(
        ui,
        &gettext("As marcas não puderam ser guardadas."),
        marks_elsewhere(),
    );
    ui.marks_telling.replace(Some(folder.clone()));
    when_read(ui, marks_elsewhere(), move |ui| {
        marks_read(ui, &[folder]);
        ui.marks_telling.take();
    });
}

/// What the line under the views says of the marks given at once to one or more photos.
struct MarksBelow {
    /// The folder of each photo whose mark was refused there.
    refused: Vec<PathBuf>,
    /// The view the marks were given in.
    view: Option<glib::GString>,
    /// How long it has been there.
    there: Duration,
}

impl MarksBelow {
    /// It speaks of one photo, by the name of this folder.
    fn is_of(&self, folder: &Path) -> bool {
        matches!(&self.refused[..], [one] if one == folder)
    }

    fn text(&self) -> String {
        match &self.refused[..] {
            [folder] => gettext("A pasta {pasta} não aceita gravação: as marcas das fotos dela ficam guardadas neste computador.")
                .replace("{pasta}", &folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy()),
            of => gettext("Em {n} delas, a pasta não aceita gravação: as marcas ficam guardadas neste computador.").replace("{n}", &of.len().to_string()),
        }
    }
}

/// The same for the photos `marked` out of Revelar, on the line under the views. Said of one photo it has the name of the
/// folder, so it stays until it can have been read, whatever comes to the front: the Cull goes on at each mark, and the next
/// photo may be of another folder. Read, it leaves when no photo in front is of that folder, or with the next mark; and at
/// any time with a mark that the folder takes. Said of several it speaks of "them", and leaves with them.
fn tell_marks_below(ui: &Rc<Ui>, marked: impl IntoIterator<Item = Marked>) {
    let marked: Vec<_> = marked.into_iter().collect();
    if marked.is_empty() {
        // the marks are as they were
        return;
    }
    let (refused, taken): (Vec<_>, Vec<_>) = marked.into_iter().partition(|m| m.refused);
    let refused: Vec<_> = refused.into_iter().map(|m| m.folder).collect();
    let all_in = |folders: &[PathBuf], others: &[PathBuf]| folders.iter().all(|f| others.contains(f));
    let told = all_in(&refused, &ui.marks_told.borrow());
    for (n, folder) in refused.iter().enumerate() {
        if !refused[..n].contains(folder) && !ui.marks_told.borrow().contains(folder) {
            untold::note(untold::What::Folder, folder);
        }
    }
    {
        let mut below = ui.marks_below.borrow_mut();
        let same = |m: &MarksBelow| {
            m.refused.len().min(2) == refused.len().min(2)
                && all_in(&m.refused, &refused)
                && all_in(&refused, &m.refused)
        };
        below.retain(|m| {
            m.there < READ_AFTER
                && !taken.iter().any(|t| m.is_of(&t.folder))
                && (same(m)
                    || m.refused.len() == 1 && !(refused.len() > 1 && refused.contains(&m.refused[0])))
        });
        let view = ui.views.visible_child_name();
        match below.iter_mut().find(|m| same(m)) {
            // the time goes on
            Some(before) => (before.refused, before.view) = (refused, view),
            None if !told => below.insert(
                0,
                MarksBelow {
                    refused,
                    view,
                    there: Duration::ZERO,
                },
            ),
            None => {}
        }
    }
    say_kept(ui);
    if ui.marks_below.borrow().is_empty() || ui.marks_watched.replace(true) {
        return;
    }
    let weak = Rc::downgrade(ui);
    let mut seen = Seen::default();
    glib::timeout_add_local(LOOKED_AT, move || {
        let Some(ui) = weak.upgrade().filter(|ui| !ui.closed.get()) else {
            return glib::ControlFlow::Break;
        };
        // it asks for frames: not for a line that was read and stays
        let unread = ui.marks_below.borrow().iter().any(|m| m.there < READ_AFTER);
        let more = if unread {
            seen.more(&ui.kept_bar)
        } else {
            std::mem::take(&mut seen);
            Duration::ZERO
        };
        let (view, front) = (ui.views.visible_child_name(), in_front(&ui));
        let before = ui.marks_below.borrow().len();
        ui.marks_below.borrow_mut().retain_mut(|m| {
            let read = m.there >= READ_AFTER;
            let in_front = m.view == view
                && front.iter().any(|photo| {
                    photo
                        .parent()
                        .is_some_and(|folder| m.refused.iter().any(|f| f == folder))
                });
            if !in_front && (read || m.refused.len() > 1) {
                return false;
            }
            m.there += more;
            if !read && m.there >= READ_AFTER {
                marks_read(&ui, &m.refused);
            }
            true
        });
        let left = ui.marks_below.borrow().len();
        if left != before {
            say_kept(&ui);
        }
        if left == 0 {
            ui.marks_watched.set(false);
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
}

/// The photos that a mark given now, out of Revelar, would go to.
fn in_front(ui: &Rc<Ui>) -> Vec<PathBuf> {
    let one = if in_library(ui) {
        return ui.library.selected_paths();
    } else if in_cull(ui) {
        ui.cull.current()
    } else if in_compare(ui) {
        ui.compare.current()
    } else if in_survey(ui) {
        ui.survey.current()
    } else {
        None
    };
    one.map(|item| item.path).into_iter().collect()
}

/// True while the notice on the screen says `text`, alone or with something else.
fn says(ui: &Rc<Ui>, text: &str) -> bool {
    ui.notice.is_visible() && ui.notice.text().contains(text)
}

/// Says where something was kept, under what is there: that was said a moment ago (by a paste, by the opening) and may not
/// have been read. The failure to keep the same is `over`.
fn tell_elsewhere(ui: &Rc<Ui>, over: &str, text: String) {
    if ui.notice.text().starts_with(over) {
        show_notice(ui, &text)
    } else {
        tell_under(ui, text)
    }
}

/// Says it under what the notice says, if it is there.
fn tell_under(ui: &Rc<Ui>, mut text: String) {
    if ui.notice.is_visible() {
        text = format!("{}\n{text}", ui.notice.text());
    }
    show_notice(ui, &text);
}

/// Says why the photo asked for did not open, over what came while it was read, as of marks that were not written.
fn tell_not_opened(ui: &Rc<Ui>, why: &str) {
    // it is said again at the next mark in that folder
    unsay(ui, &marks_elsewhere());
    let came = ui.notice.is_visible().then(|| ui.notice.text());
    show_notice(ui, why);
    if let Some(came) = came {
        tell_under(ui, came.into());
    }
}

/// Takes away what was `told` and is no longer so; what else is said there, above or under it, stays.
fn unsay(ui: &Rc<Ui>, told: &str) {
    // what the card says may end in a line of its own: only what goes away is touched
    let Some(rest) = without(&ui.notice.text(), told) else {
        return;
    };
    if rest.is_empty() {
        ui.notice.set_visible(false)
    } else {
        ui.notice.set_text(&rest.join("\n"))
    }
}

/// What `text` says above and under the lines of `part`; `None` when it does not have them, whole and in a row.
fn without(text: &str, part: &str) -> Option<Vec<String>> {
    let text = format!("\n{text}\n");
    let (above, under) = text.split_once(&format!("\n{part}\n"))?;
    let rest = [
        above.strip_prefix('\n').unwrap_or_default(),
        under.strip_suffix('\n').unwrap_or_default(),
    ];
    Some(
        rest.into_iter()
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

/// The crop group of the panel: a button that opens the tool, and the tool's controls, shown
/// only while it is open.
fn crop_panel(panel: &gtk::Box, frame: gtk::DrawingArea, tabs: gtk::Stack) -> CropTools {
    let start = gtk::Button::with_label(&gettext("Recortar e endireitar"));
    start.set_tooltip_text(Some("R"));
    panel.append(&start);
    let tools = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let shapes = [
        gettext("Original"),
        gettext("Livre"),
        "1:1".into(),
        "4:5".into(),
        "3:2".into(),
        "16:9".into(),
    ];
    let ratio = gtk::DropDown::from_strings(&shapes.iter().map(String::as_str).collect::<Vec<_>>());
    ratio.set_hexpand(true);
    ratio.update_property(&[gtk::accessible::Property::Label(&gettext("Proporção"))]);
    let flip = gtk::Button::from_icon_name("object-flip-vertical-symbolic");
    flip.set_tooltip_text(Some(&gettext("Inverter a proporção")));
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.append(&ratio);
    row.append(&flip);
    tools.append(&row);
    let angle_label = gtk::Label::new(Some(&gettext("Endireitar")));
    angle_label.set_xalign(0.0);
    tools.append(&angle_label);
    let angle = gtk::Scale::with_range(gtk::Orientation::Horizontal, -45.0, 45.0, 0.1);
    angle.set_value(0.0);
    angle.update_property(&[gtk::accessible::Property::Label(&gettext("Endireitar"))]);
    tools.append(&angle);
    let horizon = gtk::ToggleButton::with_label(&gettext("Desenhar o horizonte"));
    horizon.set_tooltip_text(Some(&gettext(
        "Arraste ao longo de uma linha que deveria ficar reta",
    )));
    tools.append(&horizon);
    tools.append(&caption(&gettext("Perspectiva")));
    let mut bars: Vec<CropBar> = vec![];
    type Row = (
        String,
        f64,
        f64,
        fn(&Crop) -> f32,
        fn(&mut Crop, f32),
        fn(f32) -> String,
        f32,
    );
    let rows: [Row; 4] = [
        (
            gettext("Vertical"),
            -1.0,
            1.0,
            |c| c.vertical,
            |c, v| c.vertical = v,
            hundred,
            0.0,
        ),
        (
            gettext("Horizontal"),
            -1.0,
            1.0,
            |c| c.horizontal,
            |c, v| c.horizontal = v,
            hundred,
            0.0,
        ),
        (
            gettext("Escala"),
            0.5,
            1.5,
            |c| c.scale,
            |c, v| c.scale = v,
            percent,
            1.0,
        ),
        (
            pgettext("perspective", "Proporção"),
            -1.0,
            1.0,
            |c| c.aspect,
            |c, v| c.aspect = v,
            hundred,
            0.0,
        ),
    ];
    for (name, lo, hi, get, set, shown, default) in rows {
        let (scale, value) = slider_row(&tools, &name, lo, hi);
        if lo < 0.0 {
            scale.set_has_origin(false);
        } else {
            scale.add_mark(1.0, gtk::PositionType::Bottom, None);
        }
        bars.push((scale, value, get, set, shown, default));
    }
    let auto_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let auto_label = gtk::Label::new(Some(&gettext("Auto")));
    auto_label.set_xalign(0.0);
    auto_row.append(&auto_label);
    let autos = [gettext("Nível"), gettext("Vertical"), gettext("Completo")].map(|t| {
        let b = gtk::Button::with_label(&t);
        b.set_hexpand(true);
        auto_row.append(&b);
        b
    });
    autos[0].set_tooltip_text(Some(&gettext("Só o giro: endireita pelas linhas retas da foto")));
    autos[1].set_tooltip_text(Some(&gettext("O giro e a perspectiva vertical")));
    autos[2].set_tooltip_text(Some(&gettext("O giro e a perspectiva vertical e horizontal")));
    tools.append(&auto_row);
    let guided = gtk::ToggleButton::with_label(&gettext("Guiada"));
    guided.set_tooltip_text(Some(&gettext(
        "Arraste para desenhar até 4 linhas que deveriam ficar retas; Delete apaga a escolhida",
    )));
    tools.append(&guided);
    let turns = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let turn = gtk::Button::with_label(&gettext("Girar 90°"));
    let mirror = gtk::Button::with_label(&gettext("Espelhar"));
    turn.set_hexpand(true);
    mirror.set_hexpand(true);
    turns.append(&turn);
    turns.append(&mirror);
    tools.append(&turns);
    let ends = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let cancel = gtk::Button::with_label(&gettext("Cancelar"));
    let done = gtk::Button::with_label(&gettext("Aplicar"));
    done.add_css_class("suggested-action");
    cancel.set_hexpand(true);
    done.set_hexpand(true);
    ends.append(&cancel);
    ends.append(&done);
    // with little room the tools scroll and the two buttons stay: the window grew, and the line under
    // the views was cut
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&tools)
        .build();
    let whole = gtk::Box::new(gtk::Orientation::Vertical, 6);
    whole.set_visible(false);
    whole.append(&scroll);
    whole.append(&ends);
    panel.append(&whole);
    CropTools {
        start,
        tools: whole,
        scroll,
        ratio,
        flipped: std::cell::Cell::new(false),
        angle,
        bars,
        autos,
        guided,
        horizon,
        turn,
        mirror,
        flip,
        cancel,
        done,
        frame,
        tabs,
    }
}

/// Wires the crop tool: its buttons, the frame's drawing and the drags on it.
fn connect_crop(ui: &Rc<Ui>) {
    // The tabs are the crop tool's door too: Recortar opens it, Revelar closes it keeping the crop
    // drawn, as R does; Esc still drops it.
    let weak = Rc::downgrade(ui);
    ui.crop.tabs.connect_visible_child_name_notify(move |tabs| {
        let Some(ui) = weak.upgrade() else { return };
        let cropping = ui.state.borrow().cropping.is_some();
        match tabs.visible_child_name().as_deref() {
            Some("recortar") if !cropping => begin_crop(&ui),
            Some("revelar") if cropping => end_crop(&ui, true),
            _ => {}
        }
    });
    let t = &ui.crop;
    let on = |w: &gtk::Button, f: fn(&Rc<Ui>)| {
        let weak = Rc::downgrade(ui);
        w.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                f(&ui)
            }
        });
    };
    on(&t.start, begin_crop);
    on(&t.done, |ui| end_crop(ui, true));
    on(&t.cancel, |ui| end_crop(ui, false));
    on(&t.flip, |ui| {
        ui.crop.flipped.set(!ui.crop.flipped.get());
        reshape(ui);
    });
    on(&t.turn, |ui| {
        if let Some(c) = ui.state.borrow_mut().cropping.as_mut() {
            c.crop.turns = (c.crop.turns + 1) % 4;
            c.crop.rect = [0.0, 0.0, 1.0, 1.0];
        }
        // the lines drawn stay on their details, so the perspective they ask for is found again on the new canvas
        if ui
            .state
            .borrow()
            .cropping
            .as_ref()
            .is_some_and(|c| c.crop.guide_count > 0)
        {
            solve_guides(ui);
        }
        reshape(ui);
        request(ui);
    });
    on(&t.mirror, |ui| {
        if let Some(c) = ui.state.borrow_mut().cropping.as_mut() {
            // The picture flips, so the frame and the tilt flip with it.
            c.crop.mirror = !c.crop.mirror;
            c.crop.rect[0] = 1.0 - c.crop.rect[0] - c.crop.rect[2];
            c.crop.angle = -c.crop.angle;
            c.crop.horizontal = -c.crop.horizontal;
        }
        set_angle(ui);
        request(ui);
    });
    let weak = Rc::downgrade(ui);
    t.ratio.connect_selected_notify(move |_| {
        if let Some(ui) = weak.upgrade() {
            reshape(&ui);
        }
    });
    let weak = Rc::downgrade(ui);
    t.angle.connect_value_changed(move |s| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.state.borrow().quiet {
            return;
        }
        if let Some(c) = ui.state.borrow_mut().cropping.as_mut() {
            c.crop.angle = s.value() as f32;
        }
        refit(&ui);
        request(&ui);
    });
    let weak = Rc::downgrade(ui);
    t.horizon.connect_toggled(move |b| {
        if let Some(ui) = weak.upgrade() {
            if let Some(c) = ui.state.borrow_mut().cropping.as_mut() {
                c.horizon = b.is_active();
            }
            if b.is_active() {
                ui.crop.guided.set_active(false);
            }
        }
    });
    let weak = Rc::downgrade(ui);
    t.guided.connect_toggled(move |b| {
        if let Some(ui) = weak.upgrade() {
            if let Some(c) = ui.state.borrow_mut().cropping.as_mut() {
                c.guided = b.is_active();
                c.selected = None;
            }
            if b.is_active() {
                ui.crop.horizon.set_active(false);
            }
            ui.crop.frame.queue_draw();
        }
    });
    // the perspective, scale and aspect bars write into the crop being drawn, as the tilt does
    for (i, (scale, _, _, _, _, default)) in t.bars.iter().enumerate() {
        let weak = Rc::downgrade(ui);
        scale.connect_value_changed(move |s| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.state.borrow().quiet {
                return;
            }
            let (_, value, _, set, shown, _) = &ui.crop.bars[i];
            if let Some(c) = ui.state.borrow_mut().cropping.as_mut() {
                set(&mut c.crop, s.value() as f32);
            }
            value.set_text(&shown(s.value() as f32));
            refit(&ui);
            request(&ui);
        });
        let scale = scale.clone();
        let default = *default as f64;
        double_click::on_double_click(&scale.clone(), move |_, _| scale.set_value(default));
    }
    for (button, mode) in t.autos.iter().zip([
        revela_ajustes::Perspective::Level,
        revela_ajustes::Perspective::Vertical,
        revela_ajustes::Perspective::Full,
    ]) {
        let weak = Rc::downgrade(ui);
        button.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                auto_perspective(&ui, mode);
            }
        });
    }

    let weak = Rc::downgrade(ui);
    t.frame.set_draw_func(move |_, cr, w, h| {
        let Some(ui) = weak.upgrade() else { return };
        let st = ui.state.borrow();
        let Some(c) = &st.cropping else { return };
        let (cw, ch) = c.crop.canvas(st.size.0, st.size.1);
        let place = crop_tool::placed(w as f64, h as f64, cw, ch);
        crop_tool::draw(cr, &c.crop, place);
        if c.guided {
            crop_tool::draw_guides(
                cr,
                &c.crop,
                st.history.current().lens.distortion,
                st.size,
                place,
                c.selected,
            );
        }
        if let Some([x0, y0, x1, y1]) = c.line {
            cr.set_source_rgb(1.0, 0.85, 0.2);
            cr.set_line_width(2.0);
            cr.move_to(x0, y0);
            cr.line_to(x1, y1);
            let _ = cr.stroke();
        }
    });
    let drag = gtk::GestureDrag::new();
    let weak = Rc::downgrade(ui);
    drag.connect_drag_begin(move |_, x, y| {
        let Some(ui) = weak.upgrade() else { return };
        let place = frame_place(&ui);
        let distortion = ui.state.borrow().history.current().lens.distortion;
        let mut st = ui.state.borrow_mut();
        let size = st.size;
        let Some(c) = st.cropping.as_mut() else { return };
        if c.guided {
            match crop_tool::guide_hit(&c.crop, distortion, size, place, x, y) {
                Some(crop_tool::GuideHit::End(i, end)) => {
                    (c.selected, c.guide_drag) = (Some(i), Some((i, end, (x, y))))
                }
                Some(crop_tool::GuideHit::Line(i)) => c.selected = Some(i),
                None if (c.crop.guide_count as usize) < revela_ajustes::GUIDES => {
                    let p = crop_tool::guide_point(&c.crop, distortion, size, place, x, y);
                    let i = c.crop.guide_count as usize;
                    c.crop.guides[i] = [p[0], p[1], p[0], p[1]];
                    c.crop.guide_count += 1;
                    (c.selected, c.guide_drag) = (Some(i), Some((i, crop_tool::End::B, (x, y))));
                }
                None => c.selected = None,
            }
        } else if c.horizon {
            c.line = Some([x, y, x, y]);
        } else if let Some(g) = crop_tool::grab(&c.crop, place, x, y) {
            c.drag = Some((g, c.crop, (x, y)));
        }
    });
    let weak = Rc::downgrade(ui);
    drag.connect_drag_update(move |_, dx, dy| {
        let Some(ui) = weak.upgrade() else { return };
        let place = frame_place(&ui);
        let ratio = current_ratio(&ui);
        let distortion = ui.state.borrow().history.current().lens.distortion;
        {
            let mut st = ui.state.borrow_mut();
            let size = st.size;
            let Some(c) = st.cropping.as_mut() else { return };
            if let Some((i, end, from)) = c.guide_drag {
                let p = crop_tool::guide_point(&c.crop, distortion, size, place, from.0 + dx, from.1 + dy);
                let g = &mut c.crop.guides[i];
                match end {
                    crop_tool::End::A => (g[0], g[1]) = (p[0], p[1]),
                    crop_tool::End::B => (g[2], g[3]) = (p[0], p[1]),
                }
            } else if let Some(l) = c.line.as_mut() {
                l[2] = l[0] + dx;
                l[3] = l[1] + dy;
            } else if let Some((g, start, from)) = c.drag {
                if let Some(out) = crop_tool::dragged(&start, g, ratio, size, distortion, place, from, dx, dy)
                {
                    c.crop = out;
                }
            }
        }
        ui.crop.frame.queue_draw();
    });
    let weak = Rc::downgrade(ui);
    drag.connect_drag_end(move |_, _, _| {
        let Some(ui) = weak.upgrade() else { return };
        let place = frame_place(&ui);
        let distortion = ui.state.borrow().history.current().lens.distortion;
        let guided = {
            let mut st = ui.state.borrow_mut();
            let size = st.size;
            let Some(c) = st.cropping.as_mut() else { return };
            match c.guide_drag.take() {
                Some((i, _, _)) => {
                    // a slip of the hand is not a line
                    let g = c.crop.guides[i];
                    let a = crop_tool::guide_pixel(&c.crop, distortion, size, place, [g[0], g[1]]);
                    let b = crop_tool::guide_pixel(&c.crop, distortion, size, place, [g[2], g[3]]);
                    if (b.0 - a.0).hypot(b.1 - a.1) < crop_tool::SHORTEST_GUIDE {
                        crop_tool::remove_guide(&mut c.crop, i);
                        c.selected = None;
                    }
                    true
                }
                None => false,
            }
        };
        if guided {
            solve_guides(&ui);
        }
        let leveled = {
            let mut st = ui.state.borrow_mut();
            let Some(c) = st.cropping.as_mut() else { return };
            c.drag = None;
            match c.line.take() {
                // A short line is a slip, not a horizon.
                Some([x0, y0, x1, y1]) if (x1 - x0).hypot(y1 - y0) > 20.0 => {
                    c.crop.angle = crop_tool::level(c.crop.angle, x1 - x0, y1 - y0);
                    c.horizon = false;
                    true
                }
                _ => false,
            }
        };
        if leveled {
            ui.crop.horizon.set_active(false);
            set_angle(&ui);
            refit(&ui);
            request(&ui);
        }
        ui.crop.frame.queue_draw();
    });
    t.frame.add_controller(drag);
}

/// Where the canvas sits in the frame, as the picture shows it (fitted, centred).
fn frame_place(ui: &Rc<Ui>) -> (f64, f64, f64, f64) {
    let st = ui.state.borrow();
    let crop = st.cropping.as_ref().map(|c| c.crop).unwrap_or_default();
    let (cw, ch) = crop.canvas(st.size.0, st.size.1);
    crop_tool::placed(
        ui.crop.frame.width() as f64,
        ui.crop.frame.height() as f64,
        cw,
        ch,
    )
}

fn current_ratio(ui: &Rc<Ui>) -> Option<f32> {
    let st = ui.state.borrow();
    let crop = st.cropping.as_ref().map(|c| c.crop).unwrap_or_default();
    crop_tool::ratio_of(
        ui.crop.ratio.selected(),
        ui.crop.flipped.get(),
        crop.canvas(st.size.0, st.size.1),
    )
}

/// The frame made as large as its shape allows, then kept inside the straightened photo.
fn reshape(ui: &Rc<Ui>) {
    let ratio = current_ratio(ui);
    let k = ui.state.borrow().history.current().lens.distortion;
    {
        let mut st = ui.state.borrow_mut();
        let (w, h) = st.size;
        let Some(c) = st.cropping.as_mut() else { return };
        match ratio {
            Some(r) => c.crop.set_ratio(Some(r), w, h, k),
            // Free: keep the shape drawn, only pull it inside.
            None => c.crop.fit_inside(w, h, k),
        }
    }
    ui.crop.frame.queue_draw();
}

/// After a new tilt: the frame the person drew stays, only shrunk if it would show past the photo.
fn refit(ui: &Rc<Ui>) {
    let k = ui.state.borrow().history.current().lens.distortion;
    {
        let mut st = ui.state.borrow_mut();
        let (w, h) = st.size;
        let Some(c) = st.cropping.as_mut() else { return };
        c.crop.fit_inside(w, h, k);
    }
    ui.crop.frame.queue_draw();
}

/// The tilt and the perspective that stand the guide lines up, found anew from the lines (the answer does
/// not depend on where the bars were), then the frame pulled inside the photo.
fn solve_guides(ui: &Rc<Ui>) {
    let k = ui.state.borrow().history.current().lens.distortion;
    {
        let mut st = ui.state.borrow_mut();
        let (w, h) = st.size;
        let Some(c) = st.cropping.as_mut() else { return };
        if let Some(mut fit) = revela_ajustes::fit_guides(&c.crop, k, w, h) {
            fit.fit_inside(w, h, k);
            c.crop = fit;
        }
    }
    set_angle(ui);
    ui.crop.frame.queue_draw();
    request(ui);
}

/// Delete in the crop tool: takes the chosen guide line away.
fn guide_delete(ui: &Rc<Ui>) {
    let done = {
        let mut st = ui.state.borrow_mut();
        let Some(c) = st.cropping.as_mut() else { return };
        match (c.guided, c.selected.take()) {
            (true, Some(i)) => {
                crop_tool::remove_guide(&mut c.crop, i);
                true
            }
            _ => false,
        }
    };
    if done {
        solve_guides(ui);
    }
}

/// Auto perspective: the straight lines of the photo found and stood up, as far as `mode` goes. In the crop
/// tool it fills the bars; outside it, it is a step of the history of its own.
fn auto_perspective(ui: &Rc<Ui>, mode: revela_ajustes::Perspective) {
    if ui.state.borrow().photo.is_none() {
        return;
    }
    // the perspective is the Pro's: the Simple mode gains nothing
    set_mode(ui, simple::Mode::Pro);
    settle(ui);
    let cropping = ui.state.borrow().cropping.is_some();
    let mut now = ui.state.borrow().history.current().clone();
    if let Some(c) = &ui.state.borrow().cropping {
        now.crop = c.crop;
    }
    // shortcut: waits on the render thread, as Auto does; the lines come from a small copy, a few milliseconds.
    let Ok(out) = ui.state.borrow().worker.perspective(now.clone(), mode).recv() else {
        return;
    };
    if cropping {
        if let Some(c) = ui.state.borrow_mut().cropping.as_mut() {
            c.crop = out.crop;
        }
        set_angle(ui);
        ui.crop.frame.queue_draw();
        request(ui);
    } else if out != *ui.state.borrow().history.current() {
        changed(ui, out);
        settle(ui);
        set_sliders(ui);
    }
}

/// The tilt and the perspective bars set to the crop being drawn.
fn set_angle(ui: &Rc<Ui>) {
    let crop = ui
        .state
        .borrow()
        .cropping
        .as_ref()
        .map(|c| c.crop)
        .unwrap_or_default();
    ui.state.borrow_mut().quiet = true;
    ui.crop.angle.set_value(crop.angle as f64);
    for (scale, value, get, _, shown, _) in &ui.crop.bars {
        scale.set_value(get(&crop) as f64);
        value.set_text(&shown(get(&crop)));
    }
    ui.state.borrow_mut().quiet = false;
}

fn begin_crop(ui: &Rc<Ui>) {
    if ui.state.borrow().photo.is_none() || ui.state.borrow().cropping.is_some() {
        return;
    }
    // the crop tool is in the Pro's panel
    set_mode(ui, simple::Mode::Pro);
    let crop = ui.state.borrow().history.current().crop;
    // The crop tool works on the fitted picture.
    ui.state.borrow_mut().zoom = None;
    ui.state.borrow_mut().cropping = Some(Cropping {
        crop,
        drag: None,
        horizon: false,
        line: None,
        guided: false,
        selected: None,
        guide_drag: None,
    });
    // A photo not cropped yet starts with its own shape; a cropped one keeps the shape it has.
    ui.crop.flipped.set(false);
    ui.crop.ratio.set_selected(if crop.is_identity() { 0 } else { 1 });
    set_angle(ui);
    ui.crop.horizon.set_active(false);
    ui.crop.guided.set_active(false);
    ui.crop.start.set_visible(false);
    ui.crop.tabs.set_visible_child_name("recortar");
    ui.crop.tools.set_visible(true);
    // from the first tool, wherever the last time ended
    ui.crop.scroll.vadjustment().set_value(0.0);
    ui.crop.frame.set_visible(true);
    request(ui);
}

/// Closes the crop tool, keeping the crop drawn (one undo step) or dropping it.
fn end_crop(ui: &Rc<Ui>, keep: bool) {
    let Some(c) = ui.state.borrow_mut().cropping.take() else {
        return;
    };
    ui.crop.tools.set_visible(false);
    ui.crop.start.set_visible(true);
    ui.crop.tabs.set_visible_child_name("revelar");
    ui.crop.frame.set_visible(false);
    let mut e = ui.state.borrow().history.current().clone();
    if keep && e.crop != c.crop {
        e.crop = c.crop;
        changed(ui, e);
        settle(ui);
    } else {
        request(ui);
    }
}

/// The name of a group of controls inside a section.
fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("grupo");
    label.set_xalign(0.0);
    label.set_margin_top(8);
    label
}

/// What a test does with no card: it fails, unless the environment says this machine has none on purpose;
/// then it is skipped, and says so. An error of any other kind is a card that failed, and fails the test.
#[cfg(test)]
fn no_card(e: &revela_render::Error) {
    assert!(
        matches!(e, revela_render::Error::NoGpu(_)),
        "not for want of a card: {e}"
    );
    assert!(
        std::env::var_os("REVELA_TESTS_WITHOUT_CARD").is_some(),
        "this test needs a card: {e}"
    );
    // not by `eprintln!`: what that says of a test that passes is not shown
    let _ = std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!("skipped, this machine has no card: {e}\n"),
    );
}

/// A short line that explains, under what it explains.
fn hint(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("dica");
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_max_width_chars(40);
    label
}

/// A labelled control with its value beside the name, added to the panel.
fn slider_row(panel: &gtk::Box, name: &str, lo: f64, hi: f64) -> (gtk::Scale, gtk::Label) {
    // one line, as the eye reads it: the name, the bar, the value
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("controle");
    let label = gtk::Label::new(Some(name));
    label.set_xalign(0.0);
    label.set_width_chars(11);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let value = gtk::Label::new(Some("0"));
    value.add_css_class("valor");
    value.set_xalign(1.0);
    value.set_width_chars(5);
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, lo, hi, 0.01);
    scale.set_value(0.0);
    scale.set_hexpand(true);
    if lo < 0.0 {
        // a control around zero has no fill from its left end, only a tick at zero
        scale.set_has_origin(false);
        scale.add_mark(0.0, gtk::PositionType::Bottom, None);
    }
    scale.update_property(&[gtk::accessible::Property::Label(name)]);
    row.append(&label);
    row.append(&scale);
    row.append(&value);
    panel.append(&row);
    (scale, value)
}

/// The HSL values of one property: 0 hue, 1 saturation, 2 luminance.
fn hsl_row(e: &mut Edits, property: u32) -> &mut [f32; 8] {
    match property {
        0 => &mut e.hsl.hue,
        1 => &mut e.hsl.saturation,
        _ => &mut e.hsl.luminance,
    }
}

/// The grading tint of one range of tones: 0 shadows, 1 midtones, 2 highlights.
fn tint(e: &mut Edits, range: usize) -> &mut revela_ajustes::Tint {
    let g = &mut e.grading;
    [&mut g.shadows, &mut g.midtones, &mut g.highlights]
        .into_iter()
        .nth(range)
        .expect("three ranges")
}

fn tints(e: &Edits) -> [revela_ajustes::Tint; 3] {
    [e.grading.shadows, e.grading.midtones, e.grading.highlights]
}

#[cfg(test)]
mod seen {
    use super::*;

    #[test]
    fn only_the_time_with_frames_counts() {
        let (start, mut seen) = (Instant::now(), Seen::default());
        let mut at = |ms, frame| seen.since(start + Duration::from_millis(ms), frame).as_millis();
        assert_eq!(
            [at(0, 1), at(200, 2), at(400, 2), at(1200, 3)],
            [0, 200, 0, 1000],
            "a slow display counts whole"
        );
        assert_eq!(
            [at(1400, 3), at(60_000, 3), at(60_200, 4), at(60_400, 5)],
            [0, 0, 0, 200],
            "a minute minimised does not"
        );
    }
}

#[cfg(test)]
mod filled {
    use super::*;

    /// A photo may be called as a hole of the sentence: the name and the path are said as they are.
    #[test]
    fn the_name_of_the_photo_is_no_hole() {
        for name in ["a{foto}.jpg", "a{path}.jpg", "{path}{foto}.jpg"] {
            let (photo, data) = (Path::new("/fotos").join(name), Path::new("/dados"));
            let kept = data.join(name).with_extension("jpg.unread");
            let said = copy_of_another_is_in(&EditsFile::new(&photo, data), &kept);
            assert_eq!(
                said,
                format!(
                    "Os ajustes de {name} não puderam ser guardados. Uma cópia deles ficou em {}.",
                    kept.display()
                )
            );
        }
    }
}
