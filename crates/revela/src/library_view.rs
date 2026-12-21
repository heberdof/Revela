//! The Library view: the folders at the left, the photos in a grid in the middle, the filters above
//! it and the size of the thumbnails below. The data and the cache are in [`crate::library`]; this file
//! only shows them. Thumbnails are made on other threads, and only for the tiles the grid has made (the
//! ones on the screen and the few around them).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use gtk::{gdk, gio, glib, prelude::*};
use gtk4 as gtk;
use revela_abrir::Kind;
use revela_ajustes::{EditsFile, Flag, Label, Marks};

use crate::i18n::gettext;
use crate::library::{self, Cache, Filter, FlagFilter, Item, Order, Thumb};

/// The size of a tile, in logical pixels: from the smallest that still shows a photo to the thumbnail's
/// own size ([`library::THUMB_EDGE`]). Our own design; 160 to begin with, a size that fits a few columns
/// in the window.
const TILE_MIN: f64 = 96.0;
const TILE_START: f64 = 160.0;

/// How long the folder is left alone after the last change before it is read again: a copy of many files
/// makes many changes. Our own design: long enough for a camera card's burst of files to settle, short
/// enough that a new photo shows at once.
const QUIET: Duration = Duration::from_millis(600);

/// The colour labels in the order of their keys and menu entries: name for the style and the menu.
pub(crate) const LABELS: [(Label, &str); 5] =
    [(Label::Red, "vermelho"), (Label::Yellow, "amarelo"), (Label::Green, "verde"), (Label::Blue, "azul"), (Label::Purple, "roxo")];

/// The widgets of one tile.
pub(crate) struct Tile {
    pub(crate) root: gtk::Box,
    frame: gtk::Overlay,
    pub(crate) picture: gtk::Image,
    stars: gtk::Label,
    flag: gtk::Label,
    label: gtk::Box,
    pub(crate) name: gtk::Label,
}

impl Tile {
    /// An empty tile: the picture with the marks over it, and the name under it.
    pub(crate) fn new() -> Tile {
        let picture = gtk::Image::new();
        picture.add_css_class("miniatura-foto");
        let stars = gtk::Label::new(None);
        stars.add_css_class("estrelas");
        stars.set_halign(gtk::Align::Start);
        stars.set_valign(gtk::Align::End);
        let flag = gtk::Label::new(None);
        flag.add_css_class("marca-escolha");
        let label = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        label.add_css_class("etiqueta-cor");
        label.set_valign(gtk::Align::Center);
        let marks = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        marks.set_halign(gtk::Align::End);
        marks.set_valign(gtk::Align::End);
        marks.append(&flag);
        marks.append(&label);
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&picture));
        overlay.add_overlay(&stars);
        overlay.add_overlay(&marks);
        let name = gtk::Label::new(None);
        name.add_css_class("nome-foto");
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        name.set_max_width_chars(14);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 2);
        root.add_css_class("miniatura");
        root.append(&overlay);
        root.append(&name);
        Tile { root, frame: overlay, picture, stars, flag, label, name }
    }

    /// Puts the photo's marks and name on the tile.
    pub(crate) fn show(&self, item: &Item) {
        let m = item.marks;
        self.stars.set_text(&"★".repeat(m.stars as usize));
        self.stars.set_visible(m.stars > 0);
        self.flag.set_text(match m.flag {
            Flag::Picked => "✓",
            Flag::Rejected => "✕",
            Flag::None => "",
        });
        self.flag.set_visible(m.flag != Flag::None);
        self.root.remove_css_class("rejeitada");
        self.root.remove_css_class("escolhida");
        match m.flag {
            Flag::Rejected => self.root.add_css_class("rejeitada"),
            Flag::Picked => self.root.add_css_class("escolhida"),
            Flag::None => {}
        }
        for (_, name) in LABELS {
            self.label.remove_css_class(&format!("etq-{name}"));
        }
        self.label.set_visible(m.label.is_some());
        if let Some((_, name)) = LABELS.iter().find(|(l, _)| Some(*l) == m.label) {
            self.label.add_css_class(&format!("etq-{name}"));
        }
        let name = item.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.name.set_text(&name);
        self.root.set_tooltip_text(Some(&name));
    }

    /// The picture's square. The frame holds the size before a thumbnail arrives, so that the grid knows how
    /// many columns fit from the first tile (an empty image measures nothing, and the grid would make them all).
    pub(crate) fn resize(&self, edge: i32) {
        self.picture.set_pixel_size(edge);
        self.frame.set_size_request(edge, edge);
    }
}

/// A tile the grid has made, and the photo it shows now.
struct Slot {
    row: gtk::ListItem,
    tile: Tile,
    path: RefCell<Option<PathBuf>>,
    /// True once the thumbnail is on the tile.
    has_picture: Cell<bool>,
}

pub(crate) struct Job {
    item: Item,
    cancel: Arc<AtomicBool>,
}

/// The threads that make thumbnails: the newest request first (what has just come into view), and a
/// request for a tile that has left the view is dropped.
pub(crate) struct Loader {
    queue: Arc<(Mutex<Vec<Job>>, Condvar)>,
}

impl Loader {
    pub(crate) fn start(cache: Cache, done: async_channel::Sender<(PathBuf, Option<Thumb>)>) -> Loader {
        let queue: Arc<(Mutex<Vec<Job>>, Condvar)> = Arc::default();
        // Half the cores, at most four: the window keeps the rest. Our own design.
        let workers = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 4));
        for _ in 0..workers {
            let (queue, cache, done) = (queue.clone(), cache.clone(), done.clone());
            std::thread::spawn(move || {
                loop {
                    let job = {
                        let (lock, wake) = &*queue;
                        let mut jobs = lock.lock().unwrap();
                        loop {
                            if let Some(job) = jobs.pop() {
                                break job;
                            }
                            jobs = wake.wait(jobs).unwrap();
                        }
                    };
                    if job.cancel.load(Ordering::Relaxed) {
                        continue;
                    }
                    let thumb = library::thumb(&cache, &job.item);
                    if done.send_blocking((job.item.path, thumb)).is_err() {
                        return;
                    }
                }
            });
        }
        Loader { queue }
    }

    pub(crate) fn ask(&self, item: Item, cancel: Arc<AtomicBool>) {
        let (lock, wake) = &*self.queue;
        lock.lock().unwrap().push(Job { item, cancel });
        wake.notify_one();
    }
}

/// What a window sets to hear of a photo opened from the grid.
type Opener = Box<dyn Fn(PathBuf)>;

/// What a menu action does, with the value it was given.
type Handler = Box<dyn Fn(&Rc<Library>, Option<&glib::Variant>)>;

pub struct Library {
    pub root: gtk::Box,
    window: gtk::Window,
    cache: Cache,
    data: PathBuf,
    config: PathBuf,
    /// The folders the person keeps in the Library.
    roots: RefCell<Vec<PathBuf>>,
    /// The folder shown: one of the roots or one under it.
    current: RefCell<Option<PathBuf>>,
    started: Cell<bool>,
    /// What the folder holds, and which of it the filters let through, in order.
    items: RefCell<Vec<Item>>,
    /// Where each photo is in `items`.
    by_path: RefCell<HashMap<PathBuf, usize>>,
    shown: RefCell<Vec<usize>>,
    order: Cell<Order>,
    filter: Cell<Filter>,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
    grid: gtk::GridView,
    pages: gtk::Stack,
    scroll: gtk::ScrolledWindow,
    /// True while a look at which tiles are in view is waiting, and how many times it has been put off.
    pass: Cell<bool>,
    pass_tries: Cell<u32>,
    folder_list: gtk::ListBox,
    /// The folder each row of the list stands for.
    rows: RefCell<Vec<PathBuf>>,
    remove_button: gtk::Button,
    status: gtk::Label,
    tile_size: Cell<i32>,
    cells: RefCell<Vec<Rc<Slot>>>,
    loader: Loader,
    pending: RefCell<HashMap<PathBuf, Arc<AtomicBool>>>,
    failed: RefCell<HashSet<PathBuf>>,
    monitors: RefCell<Vec<gio::FileMonitor>>,
    rescan: RefCell<Option<glib::SourceId>>,
    /// Counts the reads of the folder: an answer from an older one is dropped.
    generation: Cell<u64>,
    /// True while the code changes the list of folders, so it does not count as the person's choice.
    quiet: Cell<bool>,
    on_open: RefCell<Option<Opener>>,
    /// The photo to select when the folder is next laid out (see [`Library::focus_on`]).
    want: RefCell<Vec<PathBuf>>,
}

fn dropdown(options: &[String], tip: &str) -> gtk::DropDown {
    let d = gtk::DropDown::from_strings(&options.iter().map(String::as_str).collect::<Vec<_>>());
    d.set_tooltip_text(Some(tip));
    d.update_property(&[gtk::accessible::Property::Label(tip)]);
    d
}

/// The system's Pictures folder, unless it is the home folder itself (which the system answers when it
/// has none set): the whole home is not a library.
fn pictures() -> Option<PathBuf> {
    glib::user_special_dir(glib::UserDirectory::Pictures).filter(|p| p != &glib::home_dir())
}

impl Library {
    pub fn new(window: &impl IsA<gtk::Window>) -> Rc<Library> {
        let cache = cache();
        let (done_tx, done_rx) = async_channel::unbounded();
        let loader = Loader::start(cache.clone(), done_tx);

        // the folders, at the left
        let folder_list = gtk::ListBox::new();
        folder_list.set_selection_mode(gtk::SelectionMode::Single);
        folder_list.add_css_class("lista-pastas");
        let folders_scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&folder_list).build();
        let add_button = gtk::Button::with_label(&gettext("Acrescentar pasta…"));
        add_button.set_tooltip_text(Some(&gettext("Põe uma pasta de fotos na lista (nada é copiado)")));
        let remove_button = gtk::Button::with_label(&gettext("Tirar da lista"));
        remove_button.set_tooltip_text(Some(&gettext("Tira a pasta da lista; as fotos e os arquivos dela ficam onde estão")));
        let folder_buttons = gtk::Box::new(gtk::Orientation::Vertical, 2);
        folder_buttons.add_css_class("botoes-pastas");
        folder_buttons.append(&add_button);
        folder_buttons.append(&remove_button);
        let side = gtk::Box::new(gtk::Orientation::Vertical, 0);
        side.add_css_class("coluna-pastas");
        side.set_width_request(236);
        side.append(&folders_scroll);
        side.append(&folder_buttons);

        // the filters, above the grid
        let order = dropdown(&[gettext("Data da captura"), gettext("Nome")], &gettext("Ordem"));
        let mut stars = vec![gettext("Com ou sem estrelas")];
        stars.extend((1..=5).map(|n| format!("{} {}", "★".repeat(n), gettext("ou mais"))));
        let stars = dropdown(&stars, &gettext("Mínimo de estrelas"));
        let flag = dropdown(&[gettext("Sem as rejeitadas"), gettext("Todas"), gettext("Escolhidas"), gettext("Rejeitadas"), gettext("Sem marca")], &gettext("Marca de escolha"));
        let mut labels = vec![gettext("Qualquer etiqueta")];
        labels.extend([gettext("Vermelho"), gettext("Amarelo"), gettext("Verde"), gettext("Azul"), gettext("Roxo")]);
        let label = dropdown(&labels, &gettext("Etiqueta de cor"));
        let kind = dropdown(&[gettext("RAW e comuns"), gettext("Só RAW"), gettext("Só comuns")], &gettext("Tipo de arquivo"));
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bar.add_css_class("barra-filtros");
        for d in [&order, &stars, &flag, &label, &kind] {
            bar.append(d);
        }

        // the grid
        let store = gio::ListStore::new::<gtk::StringObject>();
        let selection = gtk::MultiSelection::new(Some(store.clone()));
        let factory = gtk::SignalListItemFactory::new();
        let grid = gtk::GridView::new(Some(selection.clone()), Some(factory.clone()));
        grid.add_css_class("grade-fotos");
        grid.set_enable_rubberband(true);
        // Our own design: room for a wide window of small tiles. A much higher cap made the grid bind every
        // tile of a folder at its first layout (it sizes the tiles before it has measured one), so it is kept low.
        grid.set_max_columns(24);


        let grid_scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).hexpand(true).child(&grid).build();
        let empty = gtk::Label::new(None);
        empty.add_css_class("vazio-grade");
        empty.set_wrap(true);
        empty.set_justify(gtk::Justification::Center);
        let pages = gtk::Stack::new();
        pages.add_named(&grid_scroll, Some("grade"));
        pages.add_named(&empty, Some("vazio"));

        // the foot: how many, and the size of the tiles
        let status = gtk::Label::new(None);
        status.add_css_class("dica");
        status.set_xalign(0.0);
        status.set_hexpand(true);
        let size = gtk::Scale::with_range(gtk::Orientation::Horizontal, TILE_MIN, library::THUMB_EDGE as f64, 8.0);
        size.set_value(TILE_START);
        size.set_draw_value(false);
        size.set_width_request(160);
        size.set_tooltip_text(Some(&gettext("Tamanho das miniaturas")));
        size.update_property(&[gtk::accessible::Property::Label(&gettext("Tamanho das miniaturas"))]);
        let foot = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        foot.add_css_class("rodape-grade");
        foot.append(&status);
        foot.append(&size);

        let middle = gtk::Box::new(gtk::Orientation::Vertical, 0);
        middle.set_hexpand(true);
        middle.append(&bar);
        middle.append(&pages);
        middle.append(&foot);
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.add_css_class("biblioteca");
        root.append(&side);
        root.append(&middle);

        let lib = Rc::new(Library {
            root,
            window: window.clone().upcast(),
            cache,
            data: data_dir(),
            config: glib::user_config_dir().join("revela").join("biblioteca.toml"),
            roots: RefCell::default(),
            current: RefCell::default(),
            started: Cell::new(false),
            items: RefCell::default(),
            by_path: RefCell::default(),
            shown: RefCell::default(),
            order: Cell::new(Order::default()),
            filter: Cell::new(Filter::default()),
            store,
            selection,
            grid,
            pages,
            scroll: grid_scroll,
            pass: Cell::new(false),
            pass_tries: Cell::new(0),
            folder_list,
            rows: RefCell::default(),
            remove_button,
            status,
            tile_size: Cell::new(TILE_START as i32),
            cells: RefCell::default(),
            loader,
            pending: RefCell::default(),
            failed: RefCell::default(),
            monitors: RefCell::default(),
            rescan: RefCell::default(),
            generation: Cell::new(0),
            quiet: Cell::new(false),
            on_open: RefCell::default(),
            want: RefCell::default(),
        });

        // what the grid makes for each photo
        let weak = Rc::downgrade(&lib);
        factory.connect_setup(move |_, obj| {
            let (Some(lib), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else { return };
            let tile = lib.make_tile(row);
            row.set_child(Some(&tile.root));
            lib.cells.borrow_mut().push(Rc::new(Slot { row: row.clone(), tile, path: RefCell::default(), has_picture: Cell::new(false) }));
        });
        let weak = Rc::downgrade(&lib);
        factory.connect_bind(move |_, obj| {
            let (Some(lib), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else { return };
            let Some(cell) = lib.cell_of(row) else { return };
            let path = row.item().and_downcast::<gtk::StringObject>().map(|s| PathBuf::from(s.string().as_str()));
            *cell.path.borrow_mut() = path;
            cell.has_picture.set(false);
            lib.fill(&cell);
            // Our own design: a little less than five frames, for the grid to lay its tiles out first
            lib.schedule_pass(80);
        });
        let weak = Rc::downgrade(&lib);
        factory.connect_unbind(move |_, obj| {
            let (Some(lib), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else { return };
            let Some(cell) = lib.cell_of(row) else { return };
            if let Some(path) = cell.path.borrow_mut().take()
                && let Some(cancel) = lib.pending.borrow_mut().remove(&path)
            {
                cancel.store(true, Ordering::Relaxed);
            }
            cell.has_picture.set(false);
            cell.tile.picture.clear();
        });
        let weak = Rc::downgrade(&lib);
        factory.connect_teardown(move |_, obj| {
            let (Some(lib), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else { return };
            lib.cells.borrow_mut().retain(|c| &c.row != row);
        });

        // the thumbnails that come back
        let weak = Rc::downgrade(&lib);
        glib::MainContext::default().spawn_local(async move {
            while let Ok((path, thumb)) = done_rx.recv().await {
                let Some(lib) = weak.upgrade() else { break };
                lib.pending.borrow_mut().remove(&path);
                match thumb {
                    Some(t) => {
                        let bytes = glib::Bytes::from_owned(t.rgba);
                        let tex = gdk::MemoryTexture::new(t.width as i32, t.height as i32, gdk::MemoryFormat::R8g8b8a8, &bytes, t.width as usize * 4);
                        let cells: Vec<Rc<Slot>> = lib.cells.borrow().clone();
                        for cell in cells.iter().filter(|c| c.path.borrow().as_deref() == Some(path.as_path())) {
                            cell.tile.picture.set_paintable(Some(&tex));
                            cell.has_picture.set(true);
                        }
                    }
                    None => {
                        lib.failed.borrow_mut().insert(path);
                    }
                }
            }
        });

        // the person's choices
        let weak = Rc::downgrade(&lib);
        lib.grid.connect_activate(move |_, pos| {
            if let Some(lib) = weak.upgrade() {
                lib.open_at(pos);
            }
        });
        let weak = Rc::downgrade(&lib);
        lib.selection.connect_selection_changed(move |_, _, _| {
            if let Some(lib) = weak.upgrade() {
                lib.update_status();
            }
        });
        let weak = Rc::downgrade(&lib);
        lib.folder_list.connect_row_selected(move |_, row| {
            let Some(lib) = weak.upgrade() else { return };
            if lib.quiet.get() {
                return;
            }
            let dir = row.and_then(|r| lib.rows.borrow().get(r.index() as usize).cloned());
            lib.show_folder(dir);
        });
        let weak = Rc::downgrade(&lib);
        add_button.connect_clicked(move |_| {
            if let Some(lib) = weak.upgrade() {
                lib.add_folder();
            }
        });
        let weak = Rc::downgrade(&lib);
        lib.remove_button.connect_clicked(move |_| {
            if let Some(lib) = weak.upgrade() {
                lib.remove_folder();
            }
        });
        let weak = Rc::downgrade(&lib);
        size.connect_value_changed(move |s| {
            let Some(lib) = weak.upgrade() else { return };
            lib.tile_size.set(s.value() as i32);
            for cell in lib.cells.borrow().iter() {
                cell.tile.resize(lib.tile_size.get());
            }
            lib.schedule_pass(100);
        });
        let weak = Rc::downgrade(&lib);
        let all = [order.clone(), stars.clone(), flag.clone(), label.clone(), kind.clone()];
        let refilter = Rc::new(move || {
            let Some(lib) = weak.upgrade() else { return };
            lib.order.set(if order.selected() == 1 { Order::Name } else { Order::Date });
            lib.filter.set(Filter {
                min_stars: stars.selected() as u8,
                flag: [FlagFilter::NotRejected, FlagFilter::All, FlagFilter::Picked, FlagFilter::Rejected, FlagFilter::Unmarked][(flag.selected() as usize).min(4)],
                label: label.selected().checked_sub(1).and_then(|i| LABELS.get(i as usize)).map(|(l, _)| *l),
                kind: [None, Some(Kind::Raw), Some(Kind::Common)][(kind.selected() as usize).min(2)],
            });
            lib.rebuild();
        });
        for d in all {
            let r = refilter.clone();
            d.connect_selected_notify(move |_| r());
        }
        // a scroll, or a change of the grid's length, brings other tiles into view
        let adj = lib.scroll.vadjustment();
        let weak = Rc::downgrade(&lib);
        adj.connect_value_changed(move |_| {
            if let Some(lib) = weak.upgrade() {
                lib.pass_tries.set(0);
                lib.schedule_pass(60);
            }
        });
        let weak = Rc::downgrade(&lib);
        adj.connect_changed(move |_| {
            if let Some(lib) = weak.upgrade() {
                lib.schedule_pass(60);
            }
        });
        lib.install_menu();
        lib
    }
}

impl Library {
    /// What the window does with a photo opened by a double click or Enter.
    pub fn on_open(&self, f: impl Fn(PathBuf) + 'static) {
        *self.on_open.borrow_mut() = Some(Box::new(f));
    }

    fn make_tile(self: &Rc<Self>, row: &gtk::ListItem) -> Tile {
        let tile = Tile::new();
        let root = tile.root.clone();
        // the right button: the menu of the photo, over the photos selected (the one under the pointer
        // joins them when it is not among them)
        let click = gtk::GestureClick::builder().button(3).build();
        let (weak, row, anchor) = (Rc::downgrade(self), row.clone(), root.downgrade());
        click.connect_pressed(move |g, _, x, y| {
            let (Some(lib), Some(tile)) = (weak.upgrade(), anchor.upgrade()) else { return };
            g.set_state(gtk::EventSequenceState::Claimed);
            let at = row.position();
            if !lib.selection.is_selected(at) {
                lib.selection.select_item(at, true);
            }
            let menu = gtk::PopoverMenu::from_model(Some(&context_menu()));
            menu.set_parent(&tile);
            menu.set_has_arrow(false);
            menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
            menu.connect_closed(|m| {
                let m = m.clone();
                glib::idle_add_local_once(move || m.unparent());
            });
            menu.popup();
        });
        root.add_controller(click);
        tile.resize(self.tile_size.get());
        tile
    }

    fn cell_of(&self, row: &gtk::ListItem) -> Option<Rc<Slot>> {
        self.cells.borrow().iter().find(|c| &c.row == row).cloned()
    }

    fn item_at(&self, path: &Path) -> Option<Item> {
        let at = *self.by_path.borrow().get(path)?;
        self.items.borrow().get(at).cloned()
    }

    fn set_items(&self, items: Vec<Item>) {
        *self.by_path.borrow_mut() = items.iter().enumerate().map(|(i, item)| (item.path.clone(), i)).collect();
        *self.items.borrow_mut() = items;
    }

    /// Puts the photo's marks, name and size on its tile.
    fn fill(&self, cell: &Slot) {
        let tile = &cell.tile;
        let path = cell.path.borrow();
        let item = path.as_deref().and_then(|p| self.item_at(p));
        let Some(item) = item else { return };
        tile.resize(self.tile_size.get());
        tile.show(&item);
    }

    fn refresh_cells(&self) {
        let cells: Vec<Rc<Slot>> = self.cells.borrow().clone();
        for cell in cells {
            if cell.path.borrow().is_some() {
                self.fill(&cell);
            }
        }
    }

    /// Looks, soon, at which tiles are in view and asks for the thumbnails they lack. The grid may make
    /// many more tiles than are in view (it makes them before it knows how tall they are), and the
    /// thumbnails are the costly part, so only the tiles in view or one screen from it are served.
    fn schedule_pass(self: &Rc<Self>, after_ms: u64) {
        if self.pass.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(after_ms), move || {
            let Some(lib) = weak.upgrade() else { return };
            lib.pass.set(false);
            lib.request_visible();
        });
    }

    fn request_visible(self: &Rc<Self>) {
        let screen = self.scroll.height() as f32;
        let want = self.tile_size.get();
        let mut waiting = false;
        let cells: Vec<Rc<Slot>> = self.cells.borrow().clone();
        for cell in cells {
            if cell.path.borrow().is_none() || cell.has_picture.get() {
                continue;
            }
            // a tile not yet at its own size has not been laid out: look again soon
            let bounds = cell.tile.root.compute_bounds(&self.scroll).filter(|_| cell.tile.root.height() >= want);
            let Some(b) = bounds else {
                waiting = true;
                continue;
            };
            if b.y() + b.height() > -screen && b.y() < 2.0 * screen {
                self.ask_thumb(&cell);
            }
        }
        // shortcut: gives up after 30 looks (3 s); a scroll or a resize starts them again
        if waiting && self.pass_tries.get() < 30 {
            self.pass_tries.set(self.pass_tries.get() + 1);
            self.schedule_pass(100);
        } else if !waiting {
            self.pass_tries.set(0);
        }
    }

    fn ask_thumb(&self, cell: &Slot) {
        let Some(path) = cell.path.borrow().clone() else { return };
        if self.pending.borrow().contains_key(&path) || self.failed.borrow().contains(&path) {
            return;
        }
        let Some(item) = self.item_at(&path) else { return };
        let cancel = Arc::new(AtomicBool::new(false));
        self.pending.borrow_mut().insert(path, cancel.clone());
        self.loader.ask(item, cancel);
    }

    // ----- the folders ------------------------------------------------------------------------------

    /// Called when the view comes on the screen: the first time it reads the list of folders; later it
    /// reads the folder again, to show the marks and the edits made meanwhile.
    pub fn show(self: &Rc<Self>) {
        if !self.started.replace(true) {
            *self.roots.borrow_mut() = library::load_folders(&self.config, pictures());
            self.rebuild_rows(None);
        } else if let Some(dir) = self.current.borrow().clone() {
            self.load(dir);
        }
        self.grid.grab_focus();
    }

    /// The list of folders at the left: each root, and under it the folders it holds. `keep` is the folder
    /// to leave selected, else the first.
    fn rebuild_rows(self: &Rc<Self>, keep: Option<PathBuf>) {
        self.quiet.set(true);
        while let Some(row) = self.folder_list.first_child() {
            self.folder_list.remove(&row);
        }
        let mut rows = vec![];
        for root in self.roots.borrow().iter() {
            let name = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
            let mut dirs = if root.is_dir() { library::folders(root) } else { vec![root.clone()] };
            if dirs.is_empty() {
                dirs.push(root.clone());
            }
            for dir in dirs {
                let depth = dir.strip_prefix(root).map_or(0, |r| r.components().count());
                let text = if depth == 0 {
                    if root.is_dir() { name.clone() } else { format!("{name} ({})", gettext("desconectada")) }
                } else {
                    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                };
                let label = gtk::Label::new(Some(&text));
                label.set_xalign(0.0);
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.set_margin_start(12 + 16 * depth as i32);
                label.add_css_class(if depth == 0 { "pasta-raiz" } else { "pasta" });
                if depth == 0 && !root.is_dir() {
                    label.add_css_class("desconectada");
                }
                let row = gtk::ListBoxRow::new();
                row.set_child(Some(&label));
                row.set_tooltip_text(Some(&dir.display().to_string()));
                self.folder_list.append(&row);
                rows.push(dir);
            }
        }
        let at = keep.and_then(|k| rows.iter().position(|r| *r == k)).or(if rows.is_empty() { None } else { Some(0) });
        *self.rows.borrow_mut() = rows;
        self.quiet.set(false);
        match at.and_then(|i| self.folder_list.row_at_index(i as i32)) {
            Some(row) => self.folder_list.select_row(Some(&row)),
            None => self.show_folder(None),
        }
    }

    fn show_folder(self: &Rc<Self>, dir: Option<PathBuf>) {
        *self.current.borrow_mut() = dir.clone();
        let is_root = dir.as_ref().is_some_and(|d| self.roots.borrow().contains(d));
        self.remove_button.set_sensitive(is_root);
        match dir {
            Some(dir) => self.load(dir),
            None => {
                self.generation.set(self.generation.get() + 1);
                self.set_items(vec![]);
                self.monitors.borrow_mut().clear();
                self.rebuild();
            }
        }
    }

    /// Reads the folder on another thread, then shows it.
    fn load(self: &Rc<Self>, dir: PathBuf) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        if self.items.borrow().is_empty() {
            self.status.set_text(&gettext("Lendo a pasta…"));
        }
        let (tx, rx) = async_channel::bounded(1);
        let (cache, data, d) = (self.cache.clone(), self.data.clone(), dir.clone());
        std::thread::spawn(move || {
            let _ = tx.send_blocking(library::scan(&d, &cache, &data));
        });
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let Ok(items) = rx.recv().await else { return };
            let Some(lib) = weak.upgrade() else { return };
            if lib.generation.get() != generation {
                return;
            }
            lib.set_items(items);
            lib.watch(&dir);
            lib.rebuild();
        });
    }

    /// Watches the folder and the ones under it: a photo that comes or goes shows or leaves by itself.
    fn watch(self: &Rc<Self>, root: &Path) {
        let mut monitors = vec![];
        for dir in library::folders(root) {
            let Ok(monitor) = gio::File::for_path(&dir).monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) else { continue };
            let (weak, root) = (Rc::downgrade(self), root.to_path_buf());
            monitor.connect_changed(move |_, file, other, event| {
                use gio::FileMonitorEvent as E;
                // a change that is still going on says nothing yet; ChangesDoneHint says it is over
                if !matches!(event, E::Created | E::Deleted | E::ChangesDoneHint | E::Moved | E::Renamed | E::MovedIn | E::MovedOut) {
                    return;
                }
                let touches = [Some(file), other].into_iter().flatten().filter_map(|f| f.path()).any(|p| library::concerns_photos(&root, &p));
                if let (true, Some(lib)) = (touches, weak.upgrade()) {
                    lib.schedule_rescan(root.clone());
                }
            });
            monitors.push(monitor);
        }
        *self.monitors.borrow_mut() = monitors;
    }

    fn schedule_rescan(self: &Rc<Self>, dir: PathBuf) {
        if let Some(id) = self.rescan.borrow_mut().take() {
            id.remove();
        }
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(QUIET, move || {
            let Some(lib) = weak.upgrade() else { return };
            lib.rescan.borrow_mut().take();
            if lib.current.borrow().as_deref() == Some(dir.as_path()) {
                // new folders get a row too
                lib.rebuild_rows(Some(dir.clone()));
            }
        });
        *self.rescan.borrow_mut() = Some(id);
    }

    fn add_folder(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder().title(gettext("Acrescentar pasta")).modal(true).build();
        let weak = Rc::downgrade(self);
        dialog.select_folder(Some(&self.window), gio::Cancellable::NONE, move |r| {
            let (Some(lib), Ok(file)) = (weak.upgrade(), r) else { return };
            let Some(path) = file.path() else { return };
            if !lib.roots.borrow().contains(&path) {
                lib.roots.borrow_mut().push(path.clone());
                lib.save_roots();
            }
            lib.rebuild_rows(Some(path));
        });
    }

    fn remove_folder(self: &Rc<Self>) {
        let Some(dir) = self.current.borrow().clone() else { return };
        self.roots.borrow_mut().retain(|r| *r != dir);
        self.save_roots();
        self.rebuild_rows(None);
    }

    fn save_roots(&self) {
        if let Err(e) = library::save_folders(&self.config, &self.roots.borrow()) {
            self.status.set_text(&format!("{} {e}", gettext("Não foi possível guardar a lista de pastas:")));
        }
    }

    // ----- the grid -------------------------------------------------------------------------------

    fn selected_paths(&self) -> Vec<PathBuf> {
        let shown = self.shown.borrow();
        let items = self.items.borrow();
        (0..self.selection.n_items()).filter(|&i| self.selection.is_selected(i)).filter_map(|i| shown.get(i as usize).map(|&k| items[k].path.clone())).collect()
    }

    /// Lays the photos out again: the filters and the order applied to what the folder holds. The tiles
    /// are left alone when the same photos are in the same places (the marks changed, not the list), and
    /// the selection stays with the same photos when they are not.
    fn rebuild(&self) {
        let selected = self.selected_paths();
        let shown = library::view(&self.items.borrow(), self.order.get(), &self.filter.get());
        let paths: Vec<String> = {
            let items = self.items.borrow();
            shown.iter().map(|&i| items[i].path.to_string_lossy().into_owned()).collect()
        };
        let old: Vec<glib::GString> = (0..self.store.n_items()).filter_map(|i| self.store.item(i).and_downcast::<gtk::StringObject>().map(|s| s.string())).collect();
        *self.shown.borrow_mut() = shown;
        // Only the stretch that differs is replaced, so the grid keeps its place and its selection when a
        // photo comes or goes.
        let prefix = old.iter().zip(&paths).take_while(|(a, b)| a.as_str() == b.as_str()).count();
        let suffix = old[prefix..].iter().rev().zip(paths[prefix..].iter().rev()).take_while(|(a, b)| a.as_str() == b.as_str()).count();
        if prefix + suffix < old.len() || prefix + suffix < paths.len() {
            let objects: Vec<gtk::StringObject> = paths[prefix..paths.len() - suffix].iter().map(|p| gtk::StringObject::new(p)).collect();
            self.store.splice(prefix as u32, (old.len() - prefix - suffix) as u32, &objects);
            let selected: HashSet<&std::ffi::OsStr> = selected.iter().map(|p| p.as_os_str()).collect();
            for (i, p) in paths.iter().enumerate().take(paths.len() - suffix).skip(prefix) {
                if selected.contains(std::ffi::OsStr::new(p)) {
                    self.selection.select_item(i as u32, false);
                }
            }
        }
        // what a tile shows may have changed even when the list did not
        self.refresh_cells();
        let nothing = paths.is_empty();
        let text = if self.current.borrow().is_none() {
            Some(gettext("Acrescente uma pasta para ver as fotos dela."))
        } else if nothing && self.items.borrow().is_empty() {
            Some(gettext("Nenhuma foto nesta pasta."))
        } else if nothing {
            Some(gettext("Nenhuma foto passa pelos filtros."))
        } else {
            None
        };
        if let (Some(text), Some(label)) = (&text, self.pages.child_by_name("vazio").and_downcast::<gtk::Label>()) {
            label.set_text(text);
        }
        self.pages.set_visible_child_name(if text.is_some() { "vazio" } else { "grade" });
        self.apply_focus();
        self.update_status();
    }

    fn update_status(&self) {
        let n = self.shown.borrow().len();
        let picked = (0..self.selection.n_items()).filter(|&i| self.selection.is_selected(i)).count();
        let photos = if n == 1 { gettext("1 foto") } else { gettext("{n} fotos").replace("{n}", &n.to_string()) };
        let text = match picked {
            0 => photos,
            1 => format!("{photos}, {}", gettext("1 selecionada")),
            m => format!("{photos}, {}", gettext("{n} selecionadas").replace("{n}", &m.to_string())),
        };
        self.status.set_text(&text);
    }

    fn open_at(&self, pos: u32) {
        let path = self.shown.borrow().get(pos as usize).map(|&i| self.items.borrow()[i].path.clone());
        if let (Some(path), Some(f)) = (path, self.on_open.borrow().as_ref()) {
            f(path);
        }
    }

    // ----- the marks -------------------------------------------------------------------------------

    /// Applies `change` to the marks of every selected photo and writes them at once.
    // shortcut: the marks are written on the interface thread, about 3 ms a photo (1.3 s for 486 at once in a
    // debug build); move the writes to a thread, with a note on the foot, if people select thousands.
    fn mark(&self, change: impl Fn(&mut Marks)) {
        let mut failed = 0;
        for path in self.selected_paths() {
            let Some(at) = self.by_path.borrow().get(&path).copied() else { continue };
            let mut marks = self.items.borrow()[at].marks;
            change(&mut marks);
            if marks == self.items.borrow()[at].marks {
                continue;
            }
            match EditsFile::new(&path, &self.data).save_marks(&marks) {
                Ok(_) => self.items.borrow_mut()[at].marks = marks,
                Err(_) => failed += 1,
            }
        }
        // a photo that no longer passes the filters stays until the list is laid out again: it does not
        // vanish under the hand that just marked it
        self.refresh_cells();
        if failed > 0 {
            self.status.set_text(&gettext("Não foi possível gravar as marcas de {n} foto(s).").replace("{n}", &failed.to_string()));
        }
    }

    /// The keys of the Library: 0 to 5 stars, P pick, X reject, U clear, 6 to 9 the colours, Ctrl+A all.
    /// True when the key was one of them.
    pub fn handle_key(&self, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        let only = mods.difference(gdk::ModifierType::LOCK_MASK);
        if only == gdk::ModifierType::CONTROL_MASK && key.to_lower() == gdk::Key::a {
            self.selection.select_all();
            return true;
        }
        if !only.difference(gdk::ModifierType::SHIFT_MASK).is_empty() {
            return false;
        }
        let Some(change) = key_change(key) else { return false };
        self.mark(&*change);
        true
    }

    /// The photos the grid shows, in order: what the strip of Revelar walks when a photo is opened from here.
    pub fn sequence(&self) -> Vec<Item> {
        let items = self.items.borrow();
        self.shown.borrow().iter().map(|&i| items[i].clone()).collect()
    }

    /// The photos selected, in the order the grid shows them.
    pub fn selected_items(&self) -> Vec<Item> {
        let chosen = self.selected_paths();
        self.sequence().into_iter().filter(|i| chosen.contains(&i.path)).collect()
    }

    /// What the Cull walks from here: the photos selected, else every photo the grid shows.
    pub fn cull_items(&self) -> (Vec<Item>, Option<PathBuf>) {
        crate::sequence::cull_choice(self.sequence(), &self.selected_paths())
    }

    /// Leaves the grid with `path` as the one selected (and in view) once the folder is laid out again.
    /// shortcut: a photo the filters hide (a rejected one) cannot be selected, so the selection stays
    /// as it was; point at the nearest shown one if that proves to matter.
    pub fn focus_on(&self, path: PathBuf) {
        self.select_on(vec![path]);
    }

    /// Leaves the grid with `paths` selected, as `focus_on` does for one (the first in view).
    pub fn select_on(&self, paths: Vec<PathBuf>) {
        *self.want.borrow_mut() = paths;
    }

    /// Says `text` on the status line, in place of what it showed, until the grid says something else.
    pub fn say(&self, text: &str) {
        self.status.set_text(text);
    }

    fn apply_focus(&self) {
        let paths = std::mem::take(&mut *self.want.borrow_mut());
        let shown = self.shown.borrow();
        let items = self.items.borrow();
        let at: Vec<u32> = shown.iter().enumerate().filter(|&(_, &i)| paths.contains(&items[i].path)).map(|(at, _)| at as u32).collect();
        let Some(&first) = at.first() else { return };
        self.selection.unselect_all();
        for &a in &at {
            self.selection.select_item(a, false);
        }
        self.grid.scroll_to(first, gtk::ListScrollFlags::NONE, None);
    }

/// The actions of the menu of a photo (the right button).
    fn install_menu(self: &Rc<Self>) {
        let group = gio::SimpleActionGroup::new();
        let add = |name: &str, ty: Option<&glib::VariantTy>, f: Handler| {
            let a = gio::SimpleAction::new(name, ty);
            let weak = Rc::downgrade(self);
            a.connect_activate(move |_, p| {
                if let Some(lib) = weak.upgrade() {
                    f(&lib, p);
                }
            });
            group.add_action(&a);
        };
        add("stars", Some(glib::VariantTy::INT32), Box::new(|l, p| {
            let n = p.and_then(|v| v.get::<i32>()).unwrap_or(0).clamp(0, 5) as u8;
            l.mark(|m| m.stars = n);
        }));
        add("flag", Some(glib::VariantTy::STRING), Box::new(|l, p| {
            let flag = match p.and_then(|v| v.get::<String>()).as_deref() {
                Some("picked") => Flag::Picked,
                Some("rejected") => Flag::Rejected,
                _ => Flag::None,
            };
            l.mark(|m| m.flag = flag);
        }));
        add("label", Some(glib::VariantTy::STRING), Box::new(|l, p| {
            let name = p.and_then(|v| v.get::<String>()).unwrap_or_default();
            let label = LABELS.iter().find(|(_, n)| *n == name).map(|(l, _)| *l);
            l.mark(|m| m.label = label);
        }));
        add("open", None, Box::new(|l, _| {
            if let (Some(path), Some(f)) = (l.selected_paths().first().cloned(), l.on_open.borrow().as_ref()) {
                f(path);
            }
        }));
        self.root.insert_action_group("lib", Some(&group));
    }
}

/// What a marking key does to a photo's marks: 0 to 5 the stars, P pick, X reject, U clear, 6 to 9 the
/// colours. The same keys in the Library, in Revelar and in the Cull.
pub(crate) type Change = Box<dyn Fn(&mut Marks)>;

pub(crate) fn key_change(key: gdk::Key) -> Option<Change> {
    match key.to_unicode() {
        Some(c @ '0'..='5') => Some(Box::new(move |m| m.stars = c as u8 - b'0')),
        Some(c @ '6'..='9') => Some(Box::new(move |m| m.label = Some(LABELS[(c as u8 - b'6') as usize].0))),
        _ => match key.to_lower() {
            gdk::Key::p => Some(Box::new(|m| m.flag = Flag::Picked)),
            gdk::Key::x => Some(Box::new(|m| m.flag = Flag::Rejected)),
            gdk::Key::u => Some(Box::new(|m| m.flag = Flag::None)),
            _ => None,
        },
    }
}

/// Revela's data folder (the marks and the edits of photos whose folder takes no writing).
pub(crate) fn data_dir() -> PathBuf {
    glib::user_data_dir().join("revela")
}

/// The files of Revela's cache folder that belong to the photos (the thumbnails and the indexes).
pub(crate) fn cache() -> Cache {
    Cache::new(glib::user_cache_dir().join("revela"))
}

/// The menu of a photo.
pub fn context_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let open = gio::Menu::new();
    open.append(Some(&gettext("Abrir em Revelar")), Some("lib.open"));
    menu.append_section(None, &open);
    let stars = gio::Menu::new();
    stars.append(Some(&gettext("Sem estrelas")), Some("lib.stars(0)"));
    for n in 1..=5 {
        stars.append(Some(&"★".repeat(n)), Some(&format!("lib.stars({n})")));
    }
    let flags = gio::Menu::new();
    flags.append(Some(&gettext("Escolher")), Some("lib.flag('picked')"));
    flags.append(Some(&gettext("Rejeitar")), Some("lib.flag('rejected')"));
    flags.append(Some(&gettext("Tirar a marca")), Some("lib.flag('none')"));
    let labels = gio::Menu::new();
    for (text, (_, name)) in [gettext("Vermelho"), gettext("Amarelo"), gettext("Verde"), gettext("Azul"), gettext("Roxo")].into_iter().zip(LABELS) {
        labels.append(Some(&text), Some(&format!("lib.label('{name}')")));
    }
    labels.append(Some(&gettext("Sem etiqueta")), Some("lib.label('none')"));
    let marks = gio::Menu::new();
    marks.append_submenu(Some(&gettext("Estrelas")), &stars);
    marks.append_section(None, &flags);
    marks.append_submenu(Some(&gettext("Etiqueta de cor")), &labels);
    menu.append_section(None, &marks);
    menu
}

/// A proof, not a test: it builds the Library over 500 synthetic photos, times it, scrolls it, marks
/// some and draws the window to a PNG, all on a display of its own (see the proof script). Run with
/// `--ignored --test-threads=1` so that it runs on the main thread, as GTK asks.
#[cfg(test)]
mod probe {
    use super::*;
    use std::time::Instant;

    /// `n` JPEGs of 1200 × 800 (some upright) in five folders, each with its own colours and a date.
    fn make_photos(root: &Path, n: usize) {
        if root.join("pasta-4").is_dir() {
            return;
        }
        for i in 0..n {
            let dir = root.join(format!("pasta-{}", i % 5));
            std::fs::create_dir_all(&dir).unwrap();
            let (w, h) = if i % 7 == 0 { (800, 1200) } else { (1200, 800) };
            let hue = (i as f32 * 37.0) % 360.0;
            let img = image::RgbImage::from_fn(w, h, |x, y| {
                let t = (x as f32 / w as f32 + y as f32 / h as f32) / 2.0;
                let (r, g, b) = hsv(hue + 60.0 * t, 0.55, 0.35 + 0.6 * t);
                image::Rgb([r, g, b])
            });
            let mut bytes = vec![];
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90).encode_image(&img).unwrap();
            let stamp = format!("2026:{:02}:{:02} 10:{:02}:00", 1 + i % 12, 1 + i % 28, i % 60);
            let mut tiff = b"II".to_vec();
            tiff.extend([42, 0, 8, 0, 0, 0, 1, 0, 0x69, 0x87, 4, 0, 1, 0, 0, 0, 26, 0, 0, 0, 0, 0, 0, 0]);
            tiff.extend([1, 0, 0x03, 0x90, 2, 0, 20, 0, 0, 0, 44, 0, 0, 0, 0, 0, 0, 0]);
            tiff.extend(stamp.as_bytes());
            tiff.push(0);
            let mut app1 = b"\xff\xe1".to_vec();
            app1.extend((tiff.len() as u16 + 8).to_be_bytes());
            app1.extend(b"Exif\0\0");
            app1.extend(tiff);
            bytes.splice(2..2, app1);
            std::fs::write(dir.join(format!("foto-{i:03}.jpg")), bytes).unwrap();
        }
        make_marks(root, n);
    }

    /// Some marks, to see on the tiles; the others have none.
    fn make_marks(root: &Path, n: usize) {
        let data = glib::user_data_dir().join("revela");
        for i in 0..n {
            let path = root.join(format!("pasta-{}", i % 5)).join(format!("foto-{i:03}.jpg"));
            // a scramble of i, so that the photos in view (the first by date, all alike in i) differ
            let h = (i as u64).wrapping_mul(2_654_435_761) >> 5;
            let marks = if h.is_multiple_of(3) {
                Marks::default()
            } else {
                Marks {
                    stars: (h / 3 % 6) as u8,
                    flag: [Flag::None, Flag::Picked, Flag::None, Flag::Rejected, Flag::None, Flag::Picked, Flag::None, Flag::None, Flag::None, Flag::None, Flag::None, Flag::None, Flag::None, Flag::None, Flag::None, Flag::None, Flag::None, Flag::None, Flag::None, Flag::None, Flag::None][(h / 18 % 21) as usize],
                    label: [None, Some(Label::Red), Some(Label::Green), None, Some(Label::Blue), Some(Label::Purple), Some(Label::Yellow)][(h / 7 % 7) as usize],
                }
            };
            EditsFile::new(&path, &data).save_marks(&marks).unwrap();
        }
    }

    fn hsv(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
        let (h, c) = (h.rem_euclid(360.0) / 60.0, v * s);
        let x = c * (1.0 - (h % 2.0 - 1.0).abs());
        let (r, g, b) = match h as u32 { 0 => (c, x, 0.0), 1 => (x, c, 0.0), 2 => (0.0, c, x), 3 => (0.0, x, c), 4 => (x, 0.0, c), _ => (c, 0.0, x) };
        let m = v - c;
        (((r + m) * 255.0) as u8, ((g + m) * 255.0) as u8, ((b + m) * 255.0) as u8)
    }

    fn wait(what: &str, limit: Duration, mut done: impl FnMut() -> bool) -> Duration {
        let (ctx, start) = (glib::MainContext::default(), Instant::now());
        let mut said = 0;
        while !done() {
            assert!(start.elapsed() < limit, "timed out waiting for {what}");
            if start.elapsed().as_secs() / 5 > said {
                said += 1;
                println!("PROOF ... still waiting for {what} ({:?})", start.elapsed());
            }
            ctx.iteration(false);
            std::thread::sleep(Duration::from_millis(2));
        }
        start.elapsed()
    }

    /// Lets the window's loop run for `ms`.
    fn settle(ms: u64) {
        let (ctx, start) = (glib::MainContext::default(), Instant::now());
        while start.elapsed() < Duration::from_millis(ms) {
            ctx.iteration(false);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The window drawn to a PNG (a menu or a popover is its own surface and is not in it).
    fn picture(window: &impl IsA<gtk::Widget>, path: &std::ffi::OsStr) {
        let paintable = gtk::WidgetPaintable::new(Some(window));
        // a window just shown may not have drawn yet: try again for a few seconds
        let node = (0..50)
            .find_map(|_| {
                let snapshot = gtk::Snapshot::new();
                paintable.snapshot(&snapshot, window.width() as f64, window.height() as f64);
                snapshot.to_node().or_else(|| {
                    settle(200);
                    None
                })
            })
            .expect("a picture of the window");
        window.native().unwrap().renderer().unwrap().render_texture(&node, None).save_to_png(path).unwrap();
    }

    fn start(root: &Path) {
        make_photos(root, 500);
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn library_over_500_photos() {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_photos(&root, 500);
        // the data alone, with no window: a folder read with an empty cache, then with the index it left
        let scan_cache = Cache::new(root.with_file_name("scan-cache"));
        let _ = std::fs::remove_dir_all(&scan_cache.dir);
        let data = glib::user_data_dir().join("revela");
        let started = Instant::now();
        assert_eq!(library::scan(&root, &scan_cache, &data).len(), 500);
        println!("PROOF scan of 500 photos, no index: {:?}", started.elapsed());
        let started = Instant::now();
        library::scan(&root, &scan_cache, &data);
        println!("PROOF scan of 500 photos, with the index: {:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(&scan_cache.dir);

        start(&root);
        let window = gtk::Window::builder().default_width(1400).default_height(900).title("Revela").build();
        window.add_css_class("revela");
        crate::theme::dress(&window);
        let lib = Library::new(&window);
        window.set_child(Some(&lib.root));
        window.present();
        let t0 = Instant::now();
        lib.show();
        // the rejected photos are hidden at first
        let not_rejected = |lib: &Library| lib.items.borrow().iter().filter(|i| i.marks.flag != Flag::Rejected).count();
        let grid = wait("the grid", Duration::from_secs(60), || {
            lib.items.borrow().len() == 500 && lib.shown.borrow().len() == not_rejected(&lib) && lib.store.n_items() as usize == lib.shown.borrow().len()
        });
        let count = lib.shown.borrow().len();
        println!("PROOF {count} of 500 photos shown, {} rejected hidden", 500 - count);
        // no key of Revelar is the Library's, nor the other way round
        for key in [gdk::Key::y, gdk::Key::z, gdk::Key::a, gdk::Key::l, gdk::Key::h, gdk::Key::r, gdk::Key::g, gdk::Key::space] {
            assert!(!lib.handle_key(key, gdk::ModifierType::empty()), "{key:?}");
        }
        println!("PROOF grid shown after {grid:?}");
        let thumbs = wait("the thumbnails", Duration::from_secs(120), || lib.pending.borrow().is_empty() && lib.cells.borrow().iter().filter(|c| c.has_picture.get()).count() >= 10);
        println!("PROOF first thumbnails painted after {:?} (and {:?} since the grid)", t0.elapsed(), thumbs);
        let bound = lib.cells.borrow().iter().filter(|c| c.path.borrow().is_some()).count();
        let pictured = lib.cells.borrow().iter().filter(|c| c.has_picture.get()).count();
        let files = std::fs::read_dir(lib.cache.thumbs()).map_or(0, |d| d.count());
        println!("PROOF tiles bound by the grid: {bound} of {count} shown; with a thumbnail: {pictured}; thumbnails in the cache: {files}");

        // the folder is watched: a photo that comes shows, one that goes leaves, a temporary file is not heard
        let newcomer = root.join("pasta-0").join("novo.jpg");
        image::RgbImage::from_pixel(64, 64, image::Rgb([200, 80, 40])).save(&newcomer).unwrap();
        let came = wait("a new photo", Duration::from_secs(10), || lib.items.borrow().len() == 501);
        std::fs::remove_file(&newcomer).unwrap();
        let went = wait("a deleted photo", Duration::from_secs(10), || lib.items.borrow().len() == 500);
        println!("PROOF a photo written to the folder shows after {came:?}; deleted, it leaves after {went:?}");
        settle(1500);
        let reads = lib.generation.get();
        std::fs::write(root.join("pasta-0").join("copiando.jpg.tmp"), b"x").unwrap();
        std::fs::create_dir_all(root.join("pasta-0").join(".revela")).unwrap();
        std::fs::write(root.join("pasta-0").join(".revela").join("x.revela"), b"x").unwrap();
        settle(1800);
        assert_eq!(lib.generation.get(), reads, "a temporary file or the hidden folder made the folder be read again");
        std::fs::remove_file(root.join("pasta-0").join("copiando.jpg.tmp")).unwrap();
        std::fs::remove_file(root.join("pasta-0").join(".revela").join("x.revela")).unwrap();
        println!("PROOF a .tmp file and a write inside .revela did not make the folder be read again");
        settle(1200);

        // scroll top to bottom: the longest time the window's own loop was kept busy by one step
        let adj = lib.scroll.vadjustment();
        let (mut worst, steps) = (Duration::ZERO, 40);
        let scrolled = Instant::now();
        for i in 1..=steps {
            adj.set_value((adj.upper() - adj.page_size()) * i as f64 / steps as f64);
            let ctx = glib::MainContext::default();
            for _ in 0..6 {
                let it = Instant::now();
                ctx.iteration(false);
                worst = worst.max(it.elapsed());
                std::thread::sleep(Duration::from_millis(8));
            }
        }
        println!("PROOF scrolled the {count} photos in {:?}; the longest single turn of the loop: {worst:?}", scrolled.elapsed());
        wait("the thumbnails after the scroll", Duration::from_secs(120), || lib.pending.borrow().is_empty());
        adj.set_value(0.0);
        settle(1000);

        // the keys: all selected, three stars and the red label to the photos, one write each
        assert!(lib.handle_key(gdk::Key::a, gdk::ModifierType::CONTROL_MASK));
        assert_eq!(lib.selected_paths().len(), count);
        let started = Instant::now();
        assert!(lib.handle_key(gdk::Key::_3, gdk::ModifierType::empty()));
        assert!(lib.handle_key(gdk::Key::_6, gdk::ModifierType::empty()));
        println!("PROOF three stars and the red label on {count} photos, written one by one: {:?}", started.elapsed());
        let first = lib.items.borrow()[0].path.clone();
        let marks = EditsFile::new(&first, &lib.data).load_marks().unwrap();
        assert_eq!((marks.stars, marks.label), (3, Some(Label::Red)));
        // the menu's actions reach the selected photos (the window finds "lib." from any tile)
        lib.selection.unselect_all();
        lib.selection.select_item(0, false);
        lib.selection.select_item(1, false);
        let two = lib.selected_paths();
        let tile = lib.cells.borrow()[0].tile.root.clone();
        tile.activate_action("lib.stars", Some(&2i32.to_variant())).unwrap();
        tile.activate_action("lib.label", Some(&"azul".to_variant())).unwrap();
        tile.activate_action("lib.flag", Some(&"picked".to_variant())).unwrap();
        for path in &two {
            let marks = EditsFile::new(path, &lib.data).load_marks().unwrap();
            assert_eq!((marks.stars, marks.label, marks.flag), (2, Some(Label::Blue), Flag::Picked), "{path:?}");
        }
        // the menu itself builds and opens without a word from GTK
        let menu = gtk::PopoverMenu::from_model(Some(&context_menu()));
        menu.set_parent(&tile);
        menu.popup();
        settle(500);
        menu.popdown();
        menu.unparent();
        // back to what the picture should show: a few marks and a few selected
        make_marks(&root, 500);
        lib.show();
        settle(1500);
        lib.selection.unselect_all();
        lib.selection.select_item(2, false);
        lib.selection.select_item(3, false);
        lib.selection.select_item(9, false);
        settle(600);
        if let Some(png) = std::env::var_os("REVELA_PROBE_PNG") {
            picture(&window, &png);
        }
        // with the rejected shown too: they are faded
        if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_ALL") {
            lib.selection.unselect_all();
            lib.filter.set(Filter { flag: FlagFilter::All, ..Default::default() });
            lib.rebuild();
            settle(800);
            let first = lib.shown.borrow().iter().position(|&i| lib.items.borrow()[i].marks.flag == Flag::Rejected).unwrap_or(0);
            lib.grid.scroll_to(first as u32, gtk::ListScrollFlags::NONE, None);
            settle(1500);
            picture(&window, &png);
        }
    }

    /// The real window: the Library comes first, a double click opens the photo in Revelar, G comes back,
    /// and the shortcuts of Revelar are off while the grid is shown.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_window_flow() {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        start(&root);
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        crate::show_view(&ui, true);
        assert!(crate::in_library(&ui));
        wait("the grid", Duration::from_secs(60), || ui.library.store.n_items() > 100);
        wait("the thumbnails", Duration::from_secs(60), || ui.library.cells.borrow().iter().filter(|c| c.has_picture.get()).count() >= 10);
        let enabled = |name: &str| ui.window.lookup_action(name).and_downcast::<gio::SimpleAction>().unwrap().is_enabled();
        for name in crate::DEVELOP_ACTIONS {
            assert!(!enabled(name), "{name} works on the photo behind the grid");
        }
        assert!(enabled("open") && enabled("about"));
        // Ctrl+Z in the Library: nothing to undo, and nothing runs
        assert!(!ui.library.handle_key(gdk::Key::z, gdk::ModifierType::CONTROL_MASK));
        if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
            wait("a window with a size", Duration::from_secs(30), || ui.window.width() > 0 && ui.window.height() > 0);
            settle(1500);
            picture(&ui.window, &png);
        }
        // a double click: the photo opens in Revelar
        ui.library.open_at(0);
        assert!(!crate::in_library(&ui));
        wait("the photo", Duration::from_secs(60), || ui.state.borrow().photo.is_some());
        for name in crate::DEVELOP_ACTIONS {
            assert!(enabled(name), "{name} is off in Revelar");
        }
        wait("the picture", Duration::from_secs(60), || ui.stack.visible_child_name().as_deref() == Some("foto"));
        settle(1500);
        if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
            picture(&ui.window, &std::ffi::OsString::from(format!("{}-revelar.png", png.to_string_lossy().trim_end_matches(".png"))));
        }
        // G: back to the grid; the Library's keys work again and a Revelar key (Y) does nothing there
        crate::show_view(&ui, true);
        assert!(crate::in_library(&ui) && ui.view_buttons[0].is_active());
        assert!(!enabled("undo"));
        // the toggle buttons
        ui.view_buttons[1].set_active(true);
        assert!(!crate::in_library(&ui) && enabled("undo"));
        ui.view_buttons[0].set_active(true);
        assert!(crate::in_library(&ui));
        println!("PROOF the window flow holds: Library first, a double click opens Revelar, the buttons and G switch, Revelar's actions are off in the grid");
    }

    /// `n` plain JPEGs of 480 × 320 in one folder (named in the order they are shown), with no marks.
    fn make_plain(root: &Path, n: usize) {
        let _ = std::fs::remove_dir_all(root);
        std::fs::create_dir_all(root).unwrap();
        for i in 0..n {
            let hue = (i as f32 * 29.0) % 360.0;
            let img = image::RgbImage::from_fn(480, 320, |x, y| {
                let t = (x as f32 / 480.0 + y as f32 / 320.0) / 2.0;
                let (r, g, b) = hsv(hue + 50.0 * t, 0.5, 0.4 + 0.5 * t);
                image::Rgb([r, g, b])
            });
            img.save(root.join(format!("cull-{i:02}.jpg"))).unwrap();
        }
    }

    /// `n` JPEGs in one folder, named in the order they are shown: the even ones 4800 x 3200 and the odd
    /// ones 2400 x 1600 (the same picture at half the pixels), so a zoom can be told on two sizes.
    fn make_sized(root: &Path, n: usize) {
        let _ = std::fs::remove_dir_all(root);
        std::fs::create_dir_all(root).unwrap();
        for i in 0..n {
            let (w, h) = if i % 2 == 0 { (4800, 3200) } else { (2400, 1600) };
            let hue = (i as f32 * 41.0) % 360.0;
            let img = image::RgbImage::from_fn(w, h, |x, y| {
                let t = (x as f32 / w as f32 + y as f32 / h as f32) / 2.0;
                let (r, g, b) = hsv(hue + 50.0 * t, 0.5, 0.4 + 0.5 * t);
                image::Rgb([r, g, b])
            });
            img.save(root.join(format!("cmp-{i:02}.jpg"))).unwrap();
        }
    }

    /// The Compare and the Survey in the real window, with 8 synthetic photos and the keys only: the
    /// candidate stepping and swapping, the zoom of two sizes, a mark, Esc back to the grid; the Survey
    /// with a photo rejected and two taken out, and the selection it leaves.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_compare_and_survey_flow() {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_sized(&root, 8);
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let photo = |i: usize| root.join(format!("cmp-{i:02}.jpg"));
        let marks_of = |i: usize| EditsFile::new(&photo(i), &data_dir()).load_marks().unwrap();
        let key = |k: gdk::Key| crate::on_key(&ui, k, gdk::ModifierType::empty());
        let select = |which: &[u32]| {
            ui.library.selection.unselect_all();
            for &i in which {
                ui.library.selection.select_item(i, false);
            }
        };
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || ui.library.store.n_items() == 8);
        let lanes = || (ui.compare.on_lane(0).unwrap().path, ui.compare.on_lane(1).unwrap().path);

        // Shift+C on photos 1, 2, 3 and 5: the first two side by side
        select(&[1, 2, 3, 5]);
        assert_eq!(crate::on_key(&ui, gdk::Key::C, gdk::ModifierType::SHIFT_MASK), glib::Propagation::Stop);
        assert!(crate::in_compare(&ui) && !crate::in_cull(&ui));
        assert_eq!(lanes(), (photo(1), photo(2)));
        wait("the two pictures", Duration::from_secs(60), || ui.compare.fitted_ready());
        key(gdk::Key::Right);
        key(gdk::Key::Right);
        key(gdk::Key::Right);
        assert_eq!(lanes(), (photo(1), photo(5)), "the candidate stops at the last");
        key(gdk::Key::s);
        assert_eq!(lanes(), (photo(5), photo(1)));
        key(gdk::Key::Right);
        assert_eq!(lanes(), (photo(5), photo(2)), "the candidate steps over the chosen");
        // Z: 100% on the focused photo (2400 wide), and the other (4800 wide) at half that scale
        key(gdk::Key::z);
        wait("the whole pictures", Duration::from_secs(60), || ui.compare.whole_ready());
        wait("the zoom", Duration::from_secs(10), || ui.compare.zoom_of(0).is_some());
        let (a, b) = (ui.compare.zoom_of(0).unwrap(), ui.compare.zoom_of(1).unwrap());
        println!("PROOF zoom on both: {:?} and {:?}", a, b);
        assert!((a.scale - 2.0 * b.scale).abs() < 1e-4, "the same field of view on two sizes");
        assert!((a.centre.0 / 2400.0 - b.centre.0 / 4800.0).abs() < 1e-4, "the same point");
        key(gdk::Key::z);
        assert!(ui.compare.zoom_of(0).is_none() && ui.compare.zoom_of(1).is_none(), "Z again fits both");
        // a mark goes to the focused photo and nothing moves
        key(gdk::Key::p);
        assert_eq!(marks_of(5).flag, Flag::Picked);
        assert_eq!(lanes(), (photo(5), photo(2)));
        if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
            settle(1500);
            picture(&ui.window, &std::ffi::OsString::from(format!("{}-compare.png", png.to_string_lossy().trim_end_matches(".png"))));
        }
        assert_eq!(key(gdk::Key::c), glib::Propagation::Proceed, "plain C is not the Compare's");
        assert_eq!(crate::on_key(&ui, gdk::Key::C, gdk::ModifierType::SHIFT_MASK), glib::Propagation::Stop);
        assert!(crate::in_library(&ui));
        wait("the chosen photo selected", Duration::from_secs(60), || ui.library.selected_paths() == [photo(5)]);

        // the Survey of 1 to 5
        select(&[1, 2, 3, 4, 5]);
        key(gdk::Key::n);
        assert!(crate::in_survey(&ui));
        assert_eq!(ui.survey.place(), Some((0, 5)));
        wait("the pictures", Duration::from_secs(60), || ui.survey.pictures_ready());
        println!("PROOF the mosaic of 5 is {:?} columns and rows", ui.survey.grid_size());
        key(gdk::Key::Right);
        key(gdk::Key::x);
        assert_eq!(marks_of(2).flag, Flag::Rejected);
        assert_eq!(ui.survey.place(), Some((1, 5)), "marking does not move the focus, and the rejected stays");
        if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
            settle(1500);
            picture(&ui.window, &std::ffi::OsString::from(format!("{}-survey.png", png.to_string_lossy().trim_end_matches(".png"))));
        }
        key(gdk::Key::Right);
        key(gdk::Key::Delete);
        assert_eq!(ui.survey.place(), Some((2, 4)));
        key(gdk::Key::BackSpace);
        assert_eq!(ui.survey.place(), Some((2, 3)));
        key(gdk::Key::_4);
        assert_eq!(marks_of(5).stars, 4);
        assert!(photo(3).exists() && photo(4).exists(), "taking out deletes nothing");
        key(gdk::Key::n);
        assert!(crate::in_library(&ui));
        // the rejected 2 is hidden again by the grid's filter, so the selection is 1 and 5
        wait("the selection", Duration::from_secs(60), || ui.library.selected_paths() == [photo(1), photo(5)]);
        // one selected: the Survey does not open and the grid says why
        select(&[1]);
        key(gdk::Key::n);
        assert!(crate::in_library(&ui) && !crate::in_survey(&ui));
        let said = ui.library.status.text();
        assert!(said.contains("duas ou mais") || said.contains("two or more"), "{said}");
        println!("PROOF the Compare and the Survey hold: candidate, swap, zoom of two sizes, marks, taking out, selection back");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Copying, pasting and the presets in the real window, with 6 synthetic photos: copy with a section
    /// left out, paste into 3 photos, the notice and its "Desfazer", a preset saved, applied (and undone
    /// with Ctrl+Z), renamed and deleted. Pictures of the list of sections, of the notice and of the
    /// column with "Minhas predefinições" when `REVELA_PROBE_PNG_WINDOW` is set.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_copy_and_paste_flow() {
        use revela_ajustes::Section;
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 6);
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let photo = |i: usize| root.join(format!("cull-{i:02}.jpg"));
        let edits_of = |i: usize| EditsFile::new(&photo(i), &data_dir()).load().unwrap().unwrap_or_default();
        let both = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK;
        let shot = |window: &gtk::Window, name: &str| {
            if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
                wait("a window with a size", Duration::from_secs(30), || window.width() > 0 && window.height() > 0);
                settle(1500);
                picture(window, &std::ffi::OsString::from(format!("{}-{name}.png", png.to_string_lossy().trim_end_matches(".png"))));
            }
        };
        let select = |which: &[u32]| {
            ui.library.selection.unselect_all();
            for &i in which {
                ui.library.selection.select_item(i, false);
            }
        };
        let act = |name: &str| gio::prelude::ActionGroupExt::activate_action(&ui.window, name, None);
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || ui.library.store.n_items() == 6);
        EditsFile::new(&photo(0), &data_dir())
            .save(&revela_ajustes::Edits { exposure: 0.5, temperature: 0.3, saturation: 0.2, ..Default::default() })
            .unwrap();

        // the shortcuts collide with no key of the window: they go on to the accelerators
        assert_eq!(crate::on_key(&ui, gdk::Key::C, both), glib::Propagation::Proceed);
        assert_eq!(crate::on_key(&ui, gdk::Key::V, both), glib::Propagation::Proceed);
        // nothing copied yet: a short notice
        select(&[1]);
        act("paste-edits");
        assert!(ui.library.status.text().contains("Ctrl+Shift+C"), "{}", ui.library.status.text());
        // Ctrl+Shift+C with two photos selected asks for one
        select(&[0, 1]);
        act("copy-edits");
        assert!(ui.library.status.text().contains("uma só"), "{}", ui.library.status.text());
        // the list of sections, with the colour left out
        select(&[0]);
        let edits = crate::copy::source(&ui).unwrap();
        let list = crate::copy::copy_dialog(&ui).unwrap();
        list.present();
        shot(&list, "copiar");
        list.close();
        let sections: Vec<Section> = Section::ALL.into_iter().filter(|s| s.ticked_at_first() && *s != Section::Colour).collect();
        crate::copy::copy(&ui, edits, sections);

        // paste into three photos; the notice says so, and "Desfazer" gives them back
        select(&[1, 2, 3]);
        act("paste-edits");
        assert!(ui.bar.is_visible() && ui.bar_text.text().contains('3'), "{}", ui.bar_text.text());
        for i in 1..=3 {
            let e = edits_of(i);
            assert_eq!((e.exposure, e.temperature), (0.5, 0.0), "photo {i}: the light came, the colour was left out");
        }
        assert_eq!(edits_of(4), revela_ajustes::Edits::default());
        shot(&ui.window.clone().upcast(), "aviso");
        crate::copy::undo_batch(&ui);
        assert!(!ui.bar.is_visible());
        for i in 1..=4 {
            assert_eq!(edits_of(i), revela_ajustes::Edits::default(), "photo {i} is back as it was");
        }

        // a preset from photo 0, with the colour this time
        select(&[0]);
        let before = ui.presets.borrow().len();
        let edits = crate::copy::source(&ui).unwrap();
        let ask = crate::copy::save_preset_dialog(&ui).unwrap();
        ask.present();
        shot(&ask, "predefinicao");
        ask.close();
        crate::copy::save_preset(&ui, "Quente de teste", &edits, &[Section::Light, Section::Colour]);
        assert_eq!(ui.presets.borrow().len(), before + 1);
        assert_eq!(ui.looks.preset_count(), before + 1);
        // applied to photo 4 in Revelar, one step that Ctrl+Z undoes
        crate::open_photo(&ui, photo(4));
        wait("the photo", Duration::from_secs(60), || ui.state.borrow().photo.is_some());
        wait("the picture", Duration::from_secs(60), || ui.stack.visible_child_name().as_deref() == Some("foto"));
        let at = ui.presets.borrow().iter().position(|(_, p)| p.name == "Quente de teste").unwrap();
        crate::copy::apply_preset(&ui, at);
        let now = ui.state.borrow().history.current().clone();
        assert_eq!((now.exposure, now.temperature, now.saturation), (0.5, 0.3, 0.2), "the preset's sections, exact (saturation is in Colour)");
        crate::step(&ui, true);
        assert_eq!(*ui.state.borrow().history.current(), revela_ajustes::Edits::default());
        crate::copy::apply_preset(&ui, at);
        // the closed dialogs left the keyboard focus on a bar button, and "Minhas predefinições" is at the end of the column
        gtk::prelude::GtkWindowExt::set_focus(&ui.window, None::<&gtk::Widget>);
        let column = ui.looks.root.vadjustment();
        wait("the column laid out", Duration::from_secs(30), || column.upper() > column.page_size());
        column.set_value(column.upper() - column.page_size());
        shot(&ui.window.clone().upcast(), "minhas-predefinicoes");
        // pasted on the open photo, Ctrl+Z undoes it
        crate::step(&ui, true);
        crate::copy::paste(&ui);
        assert_eq!(ui.state.borrow().history.current().exposure, 0.5);
        crate::step(&ui, true);
        assert_eq!(ui.state.borrow().history.current().exposure, 0.0);

        // renamed in its own file, then deleted alone
        let (file, preset) = ui.presets.borrow()[at].clone();
        crate::copy::rename(&ui, &file, &preset, "Outro nome");
        assert!(ui.presets.borrow().iter().any(|(f, p)| *f == file && p.name == "Outro nome"));
        assert_eq!(ui.presets.borrow().len(), before + 1);
        crate::copy::delete(&ui, &file);
        assert!(!file.exists());
        assert_eq!(ui.presets.borrow().len(), before);
        println!("PROOF copy, paste, undo of a batch, and the presets hold");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Exporting 20 photos at once in the real window: the "Exportar 20 fotos" window, the progress in the
    /// bar with the main loop still running, the notice at the end, each photo with its own edits, and a
    /// second export cancelled in the middle. Pictures of the window, of the progress and of the notice
    /// when `REVELA_PROBE_PNG_WINDOW` is set.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_batch_export_flow() {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 20);
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let photo = |i: usize| root.join(format!("cull-{i:02}.jpg"));
        let name = |n: &str| std::ffi::OsString::from(format!("{}-{n}.png", std::env::var("REVELA_PROBE_PNG_WINDOW").unwrap_or_default().trim_end_matches(".png")));
        let shot = |window: &gtk::Window, n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                wait("a window with a size", Duration::from_secs(30), || window.width() > 0 && window.height() > 0);
                settle(1500);
                picture(window, &name(n));
            }
        };
        let act = |n: &str| gio::prelude::ActionGroupExt::activate_action(&ui.window, n, None);
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || ui.library.store.n_items() == 20);
        // one photo is brighter by its own edits
        EditsFile::new(&photo(0), &data_dir()).save(&revela_ajustes::Edits { exposure: 1.0, ..Default::default() }).unwrap();
        let mean = |p: &Path| {
            let img = image::open(p).unwrap().into_rgb8();
            img.pixels().map(|p| p[0] as u64 + p[1] as u64 + p[2] as u64).sum::<u64>() as f64 / (img.width() * img.height() * 3) as f64
        };

        // one photo or none: a line, no window; twenty: the window
        ui.library.selection.unselect_all();
        ui.library.selection.select_item(0, false);
        act("export");
        assert!(ui.library.status.text().contains("duas ou mais"), "{}", ui.library.status.text());
        ui.library.selection.select_all();
        let dialog = crate::export_dialog(&ui).expect("the window for 20 photos");
        assert!(dialog.title().is_some_and(|t| t.contains("20")), "{:?}", dialog.title());
        shot(&dialog, "janela");
        dialog.close();

        // the main loop keeps running: a timer ticks every 10 ms, and no gap between ticks is long
        let ticks = Rc::new(Cell::new(0u32));
        let last = Rc::new(Cell::new(Instant::now()));
        let longest = Rc::new(Cell::new(Duration::ZERO));
        let timer = {
            let (ticks, last, longest) = (ticks.clone(), last.clone(), longest.clone());
            glib::timeout_add_local(Duration::from_millis(10), move || {
                longest.set(longest.get().max(last.get().elapsed()));
                last.set(Instant::now());
                ticks.set(ticks.get() + 1);
                glib::ControlFlow::Continue
            })
        };
        let photos: Vec<PathBuf> = ui.library.selected_items().into_iter().map(|i| i.path).collect();
        assert_eq!(photos.len(), 20);
        let out = root.join("saida");
        std::fs::create_dir_all(&out).unwrap();
        let started = Instant::now();
        crate::batch_export::start(&ui, crate::export::Batch { photos: photos.clone(), dir: out.clone(), format: crate::export::Format::Jpeg(90), keep_gps: false, color: None }, None);
        assert!(ui.export_bar.running() && ui.bar.is_visible());
        let mut seen = vec![];
        let mut shown = false;
        wait("the export", Duration::from_secs(120), || {
            let text = ui.bar_text.text().to_string();
            if text.contains("Exportando") && !seen.contains(&text) {
                seen.push(text);
            }
            if !shown && seen.len() >= 2 && std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                shown = true;
                picture(&ui.window, &name("progresso"));
            }
            !ui.export_bar.running()
        });
        println!("PROOF 20 photos exported in {:?}; the bar said {} things ({:?} ...); {} ticks, longest gap {:?}", started.elapsed(), seen.len(), seen.first(), ticks.get(), longest.get());
        assert!(ticks.get() > 3 && longest.get() < Duration::from_secs(1), "the window answered: {} ticks, longest gap {:?}", ticks.get(), longest.get());
        assert!(ui.bar_text.text().contains("20"), "{}", ui.bar_text.text());
        assert!(ui.export_bar.widgets()[2].is_visible(), "Abrir pasta");
        shot(&ui.window.clone().upcast(), "aviso");
        let names: Vec<String> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names.len(), 20, "{names:?}");
        assert!(names.iter().all(|n| n.ends_with("-revela.jpg")));
        assert!(mean(&out.join("cull-00-revela.jpg")) > mean(&photo(0)) + 10.0, "the edits of photo 0 came with it");
        println!("PROOF 20 files named -revela, photo 0 with its own edits");

        // again to the same folder: nothing is overwritten, the names go on
        crate::batch_export::start(&ui, crate::export::Batch { photos: photos.clone(), dir: out.clone(), format: crate::export::Format::Jpeg(90), keep_gps: false, color: None }, Some(1080));
        wait("the second export", Duration::from_secs(120), || !ui.export_bar.running());
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 40);
        assert!(out.join("cull-05-revela-2.jpg").exists());

        // cancelled in the middle: whole files only
        let half = root.join("cancelada");
        std::fs::create_dir_all(&half).unwrap();
        crate::batch_export::start(&ui, crate::export::Batch { photos, dir: half.clone(), format: crate::export::Format::Png { sixteen: true }, keep_gps: false, color: None }, None);
        wait("the second photo", Duration::from_secs(60), || ui.bar_text.text().contains("2 de 20") || !ui.export_bar.running());
        ui.export_bar.widgets()[1].downcast_ref::<gtk::Button>().unwrap().emit_clicked();
        wait("the end of the cancelled export", Duration::from_secs(60), || !ui.export_bar.running());
        let files: Vec<PathBuf> = std::fs::read_dir(&half).unwrap().map(|e| e.unwrap().path()).collect();
        assert!(!files.is_empty() && files.len() < 20, "{} files", files.len());
        for f in &files {
            assert!(f.extension().is_some_and(|e| e == "png"), "{f:?}");
            image::open(f).unwrap();
        }
        assert!(ui.bar_text.text().contains("cancelada"), "{}", ui.bar_text.text());
        timer.remove();
        println!("PROOF cancelled in the middle: {} whole files left", files.len());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The Simple mode in the real window, with synthetic photos: a family and a look, the Intensity and the
    /// four bars, then back to the Pro with every edit as it was (the curve and the crop too), Ctrl+Z across
    /// the two modes, and the crop tool taking the window back to the Pro. Pictures of the Simple mode with a
    /// family open and of the Pro just after, at the smallest window, when `REVELA_PROBE_PNG_WINDOW` is set.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_simple_mode_flow() {
        use crate::simple::Mode;
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 3);
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| std::ffi::OsString::from(format!("{}-{n}.png", std::env::var("REVELA_PROBE_PNG_WINDOW").unwrap_or_default().trim_end_matches(".png")));
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || window.width() > 0 && window.height() > 0);
                settle(1500);
                picture(&window, &name(n));
            }
        };
        let now = || ui.state.borrow().history.current().clone();
        let near = |a: f32, b: f32| (a - b).abs() < 0.011;
        // the five bars of the Simple mode are the last of the list: Intensity, Light, Contrast, Colour, Saturation
        let bar = |n: usize| ui.sliders[ui.sliders.len() - 5 + n].scale.clone();
        ui.window.set_default_size(1134, 768);

        crate::set_mode(&ui, Mode::Pro);
        crate::open_photo(&ui, root.join("cull-00.jpg"));
        wait("the photo", Duration::from_secs(60), || ui.state.borrow().photo.is_some());
        wait("the picture", Duration::from_secs(60), || ui.stack.visible_child_name().as_deref() == Some("foto"));
        assert!(ui.left.is_visible() && ui.right.is_visible() && !ui.simple.root.is_visible());
        // what only the Pro shows: a curve and a crop
        let mut e = now();
        e.curves.all = revela_ajustes::Curve(vec![[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]);
        e.crop = revela_ajustes::Crop { rect: [0.1, 0.1, 0.8, 0.8], ..e.crop };
        crate::changed(&ui, e);
        crate::settle(&ui);

        // Simple: no columns, a family, a look, and the bars
        crate::set_mode(&ui, Mode::Simple);
        assert!(!ui.left.is_visible() && !ui.right.is_visible() && ui.simple.root.is_visible());
        assert_eq!(crate::simple::load_mode(&crate::mode_file()), Mode::Simple, "the mode is remembered");
        assert!(!ui.simple.looks_shown());
        let look = revela_ajustes::looks().iter().find(|l| l.family == "quente").unwrap().id.clone();
        ui.simple.open_family("quente");
        assert!(ui.simple.looks_shown());
        ui.simple.click_look(&look);
        assert_eq!(now().look.as_ref().map(|l| l.id.clone()), Some(look.clone()));
        for (n, v) in [(0, 0.6), (1, 0.4), (2, 0.2), (3, 0.3), (4, 0.1)] {
            bar(n).set_value(v);
        }
        crate::settle(&ui);
        let e = now();
        assert!(near(e.look.as_ref().unwrap().intensity, 0.6) && near(e.exposure, 0.4) && near(e.contrast, 0.2) && near(e.temperature, 0.3) && near(e.saturation, 0.1));
        shot("simples-familia");

        // back to the Pro: every edit as it was, and the Pro's bars show them
        let before = now();
        crate::set_mode(&ui, Mode::Pro);
        assert_eq!(now(), before);
        assert!(!before.curves.is_identity() && !before.crop.is_identity());
        assert!(ui.left.is_visible() && ui.right.is_visible() && !ui.simple.root.is_visible());
        assert!(near(ui.sliders[1].scale.value() as f32, 0.4), "the Pro's Exposure shows the Simple's Light");
        shot("pro-depois");
        crate::set_mode(&ui, Mode::Simple);
        assert_eq!(now(), before, "and again, nothing lost");
        assert!(near(bar(1).value() as f32, 0.4));

        // a bar moved in the Simple, undone in the Pro with the same history
        bar(1).set_value(0.9);
        crate::settle(&ui);
        assert!(near(now().exposure, 0.9));
        crate::set_mode(&ui, Mode::Pro);
        crate::step(&ui, true);
        assert_eq!(now(), before);
        crate::step(&ui, false);
        assert!(near(now().exposure, 0.9));
        crate::set_mode(&ui, Mode::Simple);
        crate::step(&ui, true);
        assert_eq!(now(), before, "Ctrl+Z in the Simple too");

        // the crop tool is in the Pro's panel: R takes the window there
        let no = gdk::ModifierType::empty();
        assert_eq!(crate::on_key(&ui, gdk::Key::r, no), glib::Propagation::Stop);
        assert!(ui.mode.get() == Mode::Pro && ui.state.borrow().cropping.is_some() && ui.right.is_visible());
        crate::end_crop(&ui, false);
        assert_eq!(now(), before);
        println!("PROOF the Simple mode holds: columns off, family and look, four bars, nothing lost between the modes, the history shared, the crop back at the Pro");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The scopes and the palette in the real window, with a synthetic photo (black, a ramp, white): J paints
    /// the picture shown and not the edits, the triangles light and flip, W swaps the histogram for the
    /// waveform and its two views are remembered, Ctrl+K finds by pieces of words without accents and leads
    /// to a section, a look and a mode. Pictures of the warning on, of the RGB waveform and of the palette with
    /// a search typed when `REVELA_PROBE_PNG_WINDOW` is set.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_scopes_and_palette_flow() {
        use crate::scopes::{Clip, Mode as Scope};
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 3);
        image::RgbImage::from_fn(480, 320, |x, _| {
            let v = if x < 120 { 0 } else if x >= 360 { 255 } else { ((x - 120) * 255 / 240) as u8 };
            image::Rgb([v, v, v])
        })
        .save(root.join("clip-00.png"))
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| std::ffi::OsString::from(format!("{}-{n}.png", std::env::var("REVELA_PROBE_PNG_WINDOW").unwrap_or_default().trim_end_matches(".png")));
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || window.width() > 0 && window.height() > 0);
                settle(1500);
                picture(&window, &name(n));
            }
        };
        let no = gdk::ModifierType::empty();
        let key = |k: gdk::Key| crate::on_key(&ui, k, no);
        let act = |n: &str| gio::prelude::ActionGroupExt::activate_action(&ui.window, n, None);
        let now = || ui.state.borrow().history.current().clone();
        // a pixel of the picture on the screen, as the window shows it
        let pixel = |x: i32, y: i32| {
            let tex = ui.picture.paintable().and_downcast::<gdk::Texture>().expect("a picture");
            let mut down = gdk::TextureDownloader::new(&tex);
            down.set_format(gdk::MemoryFormat::R8g8b8a8);
            let (bytes, stride) = down.download_bytes();
            let at = y.min(tex.height() - 1) as usize * stride + x.min(tex.width() - 1) as usize * 4;
            [bytes[at], bytes[at + 1], bytes[at + 2]]
        };
        let (left, right) = (|| pixel(2, 100), || pixel(10_000, 100));
        let config = glib::user_config_dir().join("revela").join("escopo.toml");
        let before = crate::scopes::load_mode(&config);
        ui.window.set_default_size(1134, 768);

        // no photo: what needs one is not listed
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        let ids: Vec<String> = crate::palette::entries(&ui).into_iter().map(|e| e.id).collect();
        assert!(ids.contains(&"action:open".to_owned()) && !ids.contains(&"action:export".to_owned()) && !ids.iter().any(|i| i.starts_with("look:") || i.starts_with("panel:")), "{ids:?}");

        crate::open_photo(&ui, root.join("clip-00.png"));
        wait("the photo", Duration::from_secs(60), || ui.state.borrow().photo.is_some());
        wait("the picture", Duration::from_secs(60), || ui.stack.visible_child_name().as_deref() == Some("foto"));
        // everything that is not black is brought to white by the exposure, so the ends are certain
        let mut e = now();
        e.exposure = 2.0;
        crate::changed(&ui, e);
        crate::settle(&ui);
        wait("the ends of the scale", Duration::from_secs(60), || ui.scopes.lit() == (true, true));
        wait("the picture with the edit", Duration::from_secs(60), || right() == [255, 255, 255]);
        assert_eq!(left(), [0, 0, 0]);

        // J: red on the blown, blue on the crushed, on the screen only
        assert_eq!(key(gdk::Key::j), glib::Propagation::Stop);
        assert_eq!(ui.scopes.clip(), Clip { blacks: true, whites: true });
        wait("the warning on the picture", Duration::from_secs(60), || left() == [0, 80, 255] && right() == [255, 0, 0]);
        assert_eq!(now().exposure, 2.0, "the edits are the same");
        shot("clipping");
        key(gdk::Key::j);
        wait("the warning off", Duration::from_secs(60), || left() == [0, 0, 0] && right() == [255, 255, 255]);
        // the split view and the original carry it too: the original has no blown right half
        ui.scopes.flip(false);
        wait("only the blown half", Duration::from_secs(60), || left() == [0, 0, 0] && right() == [255, 0, 0]);
        assert_eq!(ui.scopes.clip(), Clip { blacks: false, whites: true });
        key(gdk::Key::y);
        wait("the split view with the warning", Duration::from_secs(60), || right() == [255, 0, 0]);
        key(gdk::Key::y);
        key(gdk::Key::j);
        assert_eq!(ui.scopes.clip(), Clip::default(), "J turns both off when one is on");
        wait("the warning off again", Duration::from_secs(60), || right() == [255, 255, 255]);
        println!("PROOF J paints the blown red and the crushed blue on the picture shown, only there; the triangles lit by the photo flip the halves");

        // W: the waveform in place of the histogram, Light then RGB, remembered
        ui.scopes.set_mode(Scope::Histogram);
        ui.scopes.set_mode(Scope::Light);
        ui.scopes.set_mode(Scope::Histogram);
        assert_eq!(key(gdk::Key::w), glib::Propagation::Stop);
        assert_eq!(ui.scopes.mode(), Scope::Light);
        assert_eq!(crate::scopes::load_mode(&config), (Scope::Light, Scope::Light));
        ui.scopes.set_mode(Scope::Rgb);
        assert_eq!(crate::scopes::load_mode(&config), (Scope::Rgb, Scope::Rgb));
        shot("onda-rgb");
        key(gdk::Key::w);
        assert_eq!(ui.scopes.mode(), Scope::Histogram);
        assert_eq!(crate::scopes::load_mode(&config), (Scope::Histogram, Scope::Rgb), "the view is kept for the next time");
        key(gdk::Key::w);
        assert_eq!(ui.scopes.mode(), Scope::Rgb, "W comes back to the view last used");
        println!("PROOF W swaps the histogram for the waveform, Light and RGB, and the choice is remembered");

        // Ctrl+K: "satur" leads to the Colour section, even from the Simple mode
        let target = |section: &str, name: &str| ui.targets.iter().find(|t| t.section == gettext(section) && t.name == gettext(name)).unwrap_or_else(|| panic!("{section}/{name}"));
        let colour = target("Cor", "Cor").expander.clone();
        let saturation = format!("panel:{}", target("Cor", "Saturação").id);
        colour.set_expanded(false);
        act("palette");
        assert!(ui.palette.is_open());
        ui.palette.set_query("satur");
        assert_eq!(ui.palette.ids()[0], saturation, "{:?}", ui.palette.names());
        shot("paleta");
        ui.palette.activate();
        assert!(!ui.palette.is_open());
        wait("the section open", Duration::from_secs(10), || colour.is_expanded());
        assert_eq!(crate::palette::load_recents(&glib::user_config_dir().join("revela").join("recentes.toml")).first(), Some(&saturation));
        // without accents, by a piece of a word; the last used leads
        act("palette");
        ui.palette.set_query("saturacao");
        assert!(ui.palette.names().iter().all(|n| crate::palette::fold(n).contains("satur") || ["Cor", "HSL"].contains(&n.as_str())), "{:?}", ui.palette.names());
        ui.palette.set_query("exp");
        let names = ui.palette.names();
        assert!(names.contains(&"Exposição".to_owned()) && names.contains(&"Exportar".to_owned()), "{names:?}");
        ui.palette.close();
        // a look, by its name
        let look = &revela_ajustes::looks()[0];
        act("palette");
        ui.palette.set_query(&gettext(&look.name));
        assert_eq!(ui.palette.ids()[0], format!("look:{}", look.id), "{:?}", ui.palette.names());
        ui.palette.activate();
        assert_eq!(now().look.as_ref().map(|l| l.id.clone()), Some(look.id.clone()));
        // Simple mode: a section of the panel takes the window to the Pro
        crate::set_mode(&ui, crate::simple::Mode::Simple);
        act("palette");
        ui.palette.set_query("curva");
        assert_eq!(ui.palette.ids()[0], format!("panel:{}", target("Curva", "Curva").id));
        ui.palette.activate();
        assert_eq!(ui.mode.get(), crate::simple::Mode::Pro);
        // Esc closes; the keys typed in the palette are not the window's
        act("palette");
        assert_eq!(key(gdk::Key::j), glib::Propagation::Proceed);
        assert_eq!(ui.scopes.clip(), Clip::default());
        ui.palette.close();
        // the Library has no photo's sections or looks
        crate::show_view(&ui, true);
        let ids: Vec<String> = crate::palette::entries(&ui).into_iter().map(|e| e.id).collect();
        assert!(!ids.iter().any(|i| i.starts_with("look:") || i.starts_with("panel:") || i == "action:clipping"), "{ids:?}");
        crate::show_view(&ui, false);
        println!("PROOF Ctrl+K finds without accents and by pieces, goes to a section, a look and the Pro; the last used leads; the Library offers none of the photo's");
        ui.scopes.set_mode(before.1);
        ui.scopes.set_mode(before.0);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The lens and the perspective in the real window, with a synthetic photo of a building seen from
    /// below and a little tilted (dark uprights that lean in toward the top, level bars, all turned a few
    /// degrees): the Auto Vertical fills the bars, two lines drawn in the Guided perspective stand the
    /// uprights up, Delete takes a line away, the Lens section's Distortion and Vinheta da lente are set
    /// and Ctrl+Z takes them back. Pictures of the Lens section (`-lente`), of the crop tool with the
    /// lines drawn (`-guiada`) and after the Auto (`-auto`) when `REVELA_PROBE_PNG_WINDOW` is set.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_lens_and_perspective_flow() {
        use revela_ajustes::Perspective;
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 1);
        // the building: uprights leaning in 25% toward the top, four level bars, all turned 3 degrees
        let (w, h) = (900u32, 600u32);
        let turn = |p: (f32, f32)| {
            let (s, c) = 3.0f32.to_radians().sin_cos();
            let (x, y) = (p.0 - w as f32 / 2.0, p.1 - h as f32 / 2.0);
            (x * c - y * s + w as f32 / 2.0, x * s + y * c + h as f32 / 2.0)
        };
        let mut lines = vec![];
        for i in 0..6 {
            let xb = 150.0 + i as f32 * 120.0;
            lines.push((turn((xb, 560.0)), turn((w as f32 / 2.0 + (xb - w as f32 / 2.0) * 0.75, 40.0))));
        }
        for j in 0..4 {
            let y = 150.0 + j as f32 * 110.0;
            let k = 1.0 - 0.25 * (560.0 - y) / 520.0;
            lines.push((turn((w as f32 / 2.0 - 375.0 * k, y)), turn((w as f32 / 2.0 + 375.0 * k, y))));
        }
        image::RgbImage::from_fn(w, h, |x, y| {
            let p = (x as f32 + 0.5, y as f32 + 0.5);
            let d = lines
                .iter()
                .map(|&(a, b)| {
                    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                    (p.0 - a.0 - t * dx).hypot(p.1 - a.1 - t * dy)
                })
                .fold(f32::MAX, f32::min);
            let v = (30.0 + 200.0 * ((d - 0.25) / 1.0).clamp(0.0, 1.0)) as u8;
            image::Rgb([v, v, v])
        })
        .save(root.join("building-00.png"))
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| std::ffi::OsString::from(format!("{}-{n}.png", std::env::var("REVELA_PROBE_PNG_WINDOW").unwrap_or_default().trim_end_matches(".png")));
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || window.width() > 0 && window.height() > 0);
                settle(1500);
                picture(&window, &name(n));
            }
        };
        let no = gdk::ModifierType::empty();
        let now = || ui.state.borrow().history.current().clone();
        let cropping = || ui.state.borrow().cropping.as_ref().map(|c| c.crop).expect("the crop tool is open");
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("building-00.png"));
        wait("the photo", Duration::from_secs(60), || ui.state.borrow().photo.is_some());
        wait("the picture", Duration::from_secs(60), || ui.stack.visible_child_name().as_deref() == Some("foto"));

        // the crop tool, then Auto Vertical: the tilt and the vertical bar are filled, the horizontal one is not
        crate::begin_crop(&ui);
        assert!(ui.state.borrow().cropping.is_some());
        assert_eq!(cropping().vertical, 0.0);
        crate::auto_perspective(&ui, Perspective::Vertical);
        let auto = cropping();
        assert!(auto.angle.abs() > 1.0 && auto.vertical.abs() > 0.05 && auto.horizontal == 0.0, "{auto:?}");
        assert!((ui.crop.bars[0].0.value() as f32 - auto.vertical).abs() < 0.011, "the bar shows what was found");
        wait("the picture after the Auto", Duration::from_secs(60), || ui.picture.paintable().is_some());
        shot("auto");

        // the Guided perspective: two lines along the leaning uprights, drawn as the person would (the first
        // and the last), stand them up
        crate::end_crop(&ui, false);
        crate::begin_crop(&ui);
        ui.crop.guided.set_active(true);
        {
            let mut st = ui.state.borrow_mut();
            let c = st.cropping.as_mut().expect("the crop tool");
            let p = |x: f32, y: f32| [x / w as f32, y / h as f32];
            let (a, b) = (turn((150.0, 560.0)), turn((w as f32 / 2.0 - 300.0 * 0.75, 40.0)));
            let (c2, d) = (turn((750.0, 560.0)), turn((w as f32 / 2.0 + 300.0 * 0.75, 40.0)));
            c.crop.guides[0] = [p(a.0, a.1)[0], p(a.0, a.1)[1], p(b.0, b.1)[0], p(b.0, b.1)[1]];
            c.crop.guides[1] = [p(c2.0, c2.1)[0], p(c2.0, c2.1)[1], p(d.0, d.1)[0], p(d.0, d.1)[1]];
            c.crop.guide_count = 2;
            c.selected = Some(1);
        }
        crate::solve_guides(&ui);
        let guided = cropping();
        assert!(guided.vertical.abs() > 0.05 && guided.guide_count == 2, "{guided:?}");
        shot("guiada");
        // Delete takes the chosen line away and the answer is found again from the one left
        crate::on_key(&ui, gdk::Key::Delete, no);
        assert_eq!(cropping().guide_count, 1);
        crate::on_key(&ui, gdk::Key::Escape, no);
        assert!(ui.state.borrow().cropping.is_none());
        assert_eq!(now().crop.guide_count, 0, "Esc drops what was drawn");

        // keep a crop with the Auto, then the Lens section: Distortion and the lens's vignette, one step each
        let before = now();
        crate::auto_perspective(&ui, Perspective::Full);
        crate::settle(&ui);
        assert_ne!(now().crop, before.crop, "the Auto outside the crop tool is a step of its own");
        let kept = now();
        let mut e = now();
        e.lens.distortion = -0.4;
        e.lens.vignette = 0.5;
        crate::changed(&ui, e);
        crate::settle(&ui);
        assert_eq!((now().lens.distortion, now().lens.vignette), (-0.4, 0.5));
        let section = ui.targets.iter().find(|t| t.section == gettext("Lente") && t.name == gettext("Lente")).expect("the Lens section").expander.clone();
        section.set_expanded(false);
        gio::prelude::ActionGroupExt::activate_action(&ui.window, "palette", None);
        ui.palette.set_query("lente");
        ui.palette.activate();
        wait("the Lens section open", Duration::from_secs(10), || section.is_expanded());
        assert!(!ui.lens.camera.is_sensitive() && ui.lens.hint.is_visible(), "a PNG carries no calibration: the switch is off and says why");
        shot("lente");
        // Ctrl+Z (the same step the key does) takes the Lens edits back, one at a time
        crate::step(&ui, true);
        assert_eq!(now().lens, kept.lens);
        assert_eq!(now().crop, kept.crop);
        crate::step(&ui, true);
        assert_eq!(now().crop, before.crop, "and then the Auto");
        println!("PROOF the Auto Vertical fills the bars, two guide lines stand the uprights up, Delete takes one away, the Lens section's edits and the Auto undo one step at a time");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The masks in the real window, with a synthetic photo (a blue sky, green ground and a red door):
    /// a gradient, an ellipse and a brush are made from the buttons' own function, each takes its default
    /// name and a bar of its own; the ellipse is narrowed to the door's colour with the picker, the brush
    /// gets a stroke and its size changes with `[`, `]`, `,` and `.`; hiding, renaming and deleting each
    /// make one step that Ctrl+Z takes back; the 17th is refused. Pictures of the list with the three and an
    /// ellipse's controls (`-mascaras`), of the brush in red (`-vermelho`) and of the ellipse's handles
    /// over the photo (`-radial`) when `REVELA_PROBE_PNG_WINDOW` is set.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_masks_flow() {
        use crate::masks_tool::{self, Kind};
        use revela_ajustes::{Mask, Shape, Stroke};
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 1);
        image::RgbImage::from_fn(900, 600, |x, y| {
            if (600..750).contains(&x) && (350..500).contains(&y) {
                image::Rgb([200, 40, 40])
            } else if y < 300 {
                image::Rgb([90, 140, (220 - y / 5) as u8])
            } else {
                image::Rgb([70, 120 - (y - 300) as u8 / 8, 60])
            }
        })
        .save(root.join("masks-00.png"))
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| std::ffi::OsString::from(format!("{}-{n}.png", std::env::var("REVELA_PROBE_PNG_WINDOW").unwrap_or_default().trim_end_matches(".png")));
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || window.width() > 0 && window.height() > 0);
                settle(1500);
                picture(&window, &name(n));
            }
        };
        let no = gdk::ModifierType::empty();
        let now = || ui.state.borrow().history.current().clone();
        let names = || now().masks.iter().map(|m| m.name.clone()).collect::<Vec<_>>();
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("masks-00.png"));
        wait("the photo", Duration::from_secs(60), || ui.state.borrow().photo.is_some());
        wait("the picture", Duration::from_secs(60), || ui.stack.visible_child_name().as_deref() == Some("foto"));
        assert!(now().masks.is_empty() && !ui.masks.section.is_expanded());

        // the bar of the chosen mask that writes an adjustment: found by what it does to a probe
        let bar = |write: fn(&Mask) -> f32| {
            ui.sliders
                .iter()
                .position(|s| {
                    let mut probe = revela_ajustes::Edits { masks: vec![Mask::default()], ..Default::default() };
                    (s.set)(&mut probe, 0.37);
                    ui.masks.selected.get().is_some() && (write(&probe.masks[0]) - 0.37).abs() < 1e-6
                })
                .expect("a bar of the mask")
        };
        let drag_bar = |i: usize, v: f64| {
            ui.sliders[i].scale.set_value(v);
            crate::settle(&ui);
        };

        // the gradient, with Exposição from its own bar
        masks_tool::add(&ui, Kind::Linear);
        assert_eq!(names(), ["Gradiente 1"]);
        assert_eq!(ui.masks.selected.get(), Some(0));
        assert!(ui.masks.section.is_expanded() && ui.masks.overlay(true) == Some(0), "the section opens and the red is on the chosen mask");
        let exposure = bar(|m| m.adjust.exposure);
        drag_bar(exposure, -1.0);
        assert_eq!(now().masks[0].adjust.exposure, -1.0);
        // the ellipse, its Exposição and a range of colour from the door
        masks_tool::add(&ui, Kind::Radial);
        assert_eq!(names(), ["Gradiente 1", "Radial 1"]);
        assert_eq!(now().masks[0].adjust.exposure, -1.0, "the other mask is not touched");
        drag_bar(exposure, 1.0);
        masks_tool::pick_at(&ui, [0.75, 0.7]);
        let door = now().masks[1].colour.expect("the picker made a range of colour");
        assert!(door.colour[0] > 2.0 * door.colour[1], "a red door: {door:?}");
        // the brush, a stroke over the door, then its size from the keys
        masks_tool::add(&ui, Kind::Brush);
        assert_eq!(names(), ["Gradiente 1", "Radial 1", "Pincel 1"]);
        crate::settle(&ui);
        let mut e = now();
        if let Shape::Brush { strokes } = &mut e.masks[2].shape {
            strokes.push(Stroke { size: 0.12, points: vec![[0.68, 0.7], [0.75, 0.72], [0.82, 0.7]], ..Default::default() });
        }
        e.masks[2].adjust.saturation = -1.0;
        crate::changed(&ui, e);
        crate::settle(&ui);
        drag_bar(exposure, 0.5);
        assert_eq!(now().masks[2].adjust.exposure, 0.5, "the brush's own Exposição");
        assert_eq!(now().masks[1].adjust.exposure, 1.0, "the ellipse keeps its own");
        let size = ui.masks.brush.get().size;
        crate::on_key(&ui, gdk::Key::bracketright, no);
        assert!(ui.masks.brush.get().size > size, "] makes it larger");
        crate::on_key(&ui, gdk::Key::bracketleft, no);
        crate::on_key(&ui, gdk::Key::bracketleft, no);
        assert!(ui.masks.brush.get().size < size, "[ makes it smaller");
        let small = ui.masks.brush.get().size;
        crate::on_key(&ui, gdk::Key::period, no);
        assert!(ui.masks.brush.get().size > small, ". makes it larger too");
        crate::on_key(&ui, gdk::Key::comma, no);
        assert!((ui.masks.brush.get().size - small).abs() < 1e-5, ", makes it smaller too");

        // hide, rename, delete: a step each, and Ctrl+Z takes each back
        masks_tool::set_visible(&ui, 0, false);
        assert!(!now().masks[0].visible);
        crate::step(&ui, true);
        assert!(now().masks[0].visible, "the eye is a step");
        masks_tool::rename(&ui, 2, "Porta");
        assert_eq!(names()[2], "Porta");
        crate::step(&ui, true);
        assert_eq!(names()[2], "Pincel 1");
        masks_tool::remove(&ui, 0);
        assert_eq!(names(), ["Radial 1", "Pincel 1"]);
        assert_eq!(ui.masks.selected.get(), Some(1), "the choice follows the mask it was on");
        crate::step(&ui, true);
        assert_eq!(names(), ["Gradiente 1", "Radial 1", "Pincel 1"]);
        assert!(!now().masks[2].adjust.saturation.is_nan() && now().masks[2].adjust.saturation == -1.0, "and the mask comes back whole");

        // the keys: M closes and opens the section, O the red
        assert_eq!(crate::on_key(&ui, gdk::Key::m, no), glib::Propagation::Stop);
        assert!(!ui.masks.section.is_expanded() && ui.masks.overlay(true).is_none());
        crate::on_key(&ui, gdk::Key::m, no);
        assert!(ui.masks.section.is_expanded());
        crate::on_key(&ui, gdk::Key::o, no);
        assert!(ui.masks.overlay(true).is_none(), "O takes the red away");
        crate::on_key(&ui, gdk::Key::o, no);
        assert_eq!(ui.masks.overlay(true), ui.masks.selected.get());

        // pictures: the list with the ellipse's controls, the brush in red, the ellipse's handles
        ui.masks.selected.set(Some(1));
        crate::set_sliders(&ui);
        crate::request(&ui);
        shot("mascaras");
        ui.masks.selected.set(Some(2));
        crate::set_sliders(&ui);
        crate::request(&ui);
        shot("vermelho");
        ui.masks.selected.set(Some(1));
        crate::on_key(&ui, gdk::Key::o, no);
        crate::set_sliders(&ui);
        crate::request(&ui);
        shot("radial");

        // sixteen at most: the 17th is refused and its buttons are off with a tip
        while now().masks.len() < 16 {
            masks_tool::add(&ui, Kind::Radial);
        }
        masks_tool::add(&ui, Kind::Brush);
        assert_eq!(now().masks.len(), 16);
        assert!(ui.masks.add_buttons().iter().all(|b| !b.is_sensitive() && b.tooltip_text().is_some_and(|t| t.contains("16"))));
        println!("PROOF the three kinds are made with their names and bars, the picker narrows the ellipse to the door, the brush keys change the size by their meaning, hide, rename and delete are one step each, and the 17th is refused");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Sixteen masks on a 24 megapixel photo, one bar dragged: the window's loop keeps answering (a timer
    /// ticks every 10 ms) and the longest gap between ticks is printed.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn sixteen_masks_keep_the_window_answering() {
        use crate::masks_tool::{self, Kind};
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 1);
        image::RgbImage::from_fn(6000, 4000, |x, y| image::Rgb([(x / 24) as u8, (y / 16) as u8, ((x + y) / 40) as u8])).save(root.join("big-00.png")).unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("big-00.png"));
        wait("the photo", Duration::from_secs(120), || ui.state.borrow().photo.is_some());
        wait("the picture", Duration::from_secs(120), || ui.stack.visible_child_name().as_deref() == Some("foto"));
        for n in 0..16 {
            masks_tool::add(&ui, [Kind::Linear, Kind::Radial, Kind::Brush][n % 3]);
        }
        // a stroke on each brush, with colour ranges and a range of light on the ellipses, so the sixteen are not idle
        let mut e = ui.state.borrow().history.current().clone();
        for (n, m) in e.masks.iter_mut().enumerate() {
            m.adjust.exposure = 0.2;
            m.adjust.clarity = 0.3;
            if n % 3 == 1 {
                m.luminance = Some(Default::default());
                m.colour = Some(Default::default());
            }
            if let revela_ajustes::Shape::Brush { strokes } = &mut m.shape {
                strokes.push(revela_ajustes::Stroke { points: vec![[0.2, 0.2], [0.8, 0.7]], ..Default::default() });
            }
        }
        crate::changed(&ui, e);
        crate::settle(&ui);
        ui.masks.selected.set(Some(0));
        crate::set_sliders(&ui);
        settle(2000);
        let (last, longest, ticks) = (Rc::new(Cell::new(Instant::now())), Rc::new(Cell::new(Duration::ZERO)), Rc::new(Cell::new(0u32)));
        let timer = {
            let (last, longest, ticks) = (last.clone(), longest.clone(), ticks.clone());
            glib::timeout_add_local(Duration::from_millis(10), move || {
                longest.set(longest.get().max(last.get().elapsed()));
                last.set(Instant::now());
                ticks.set(ticks.get() + 1);
                glib::ControlFlow::Continue
            })
        };
        let exposure = ui
            .sliders
            .iter()
            .position(|s| {
                let mut probe = revela_ajustes::Edits { masks: vec![revela_ajustes::Mask::default()], ..Default::default() };
                (s.set)(&mut probe, 0.37);
                (probe.masks[0].adjust.exposure - 0.37).abs() < 1e-6
            })
            .expect("the exposure bar");
        let started = Instant::now();
        for step in 0..60 {
            ui.sliders[exposure].scale.set_value(-1.0 + step as f64 / 30.0);
            settle(30);
        }
        timer.remove();
        println!("PROOF 60 moves of a bar with 16 masks on a 24 MP photo in {:?}; {} ticks, longest gap between them {:?}", started.elapsed(), ticks.get(), longest.get());
        assert!(longest.get() < Duration::from_secs(1), "the window answered: longest gap {:?}", longest.get());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The healing tool in the real window, on a textured photo with a dark spot: Q opens it, a click on
    /// the spot makes a round correction whose source the search picks off the spot and inside the photo, the
    /// export has no spot left, the source is dragged (one step), Clonar and a stroke make a second correction,
    /// `[` and `]` change the size, Delete takes the chosen one away and Ctrl+Z brings it back. Pictures with the
    /// outlines and the panel (`-corretivo`) and with the outlines off (`-corrigido`) when
    /// `REVELA_PROBE_PNG_WINDOW` is set.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_healing_flow() {
        use crate::healing_tool;
        use revela_ajustes::HealMode;
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 1);
        let spot = (300u32, 300u32);
        image::RgbImage::from_fn(900, 600, |x, y| {
            if (x as f32 - spot.0 as f32).hypot(y as f32 - spot.1 as f32) <= 4.0 {
                return image::Rgb([8, 8, 8]);
            }
            let v = 140.0 + 40.0 * (x as f32 / 6.0).sin() * (y as f32 / 8.0).cos() + (x as f32 / 900.0) * 20.0;
            image::Rgb([v as u8, (v * 0.9) as u8, (v * 0.8) as u8])
        })
        .save(root.join("healing-00.png"))
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| std::ffi::OsString::from(format!("{}-{n}.png", std::env::var("REVELA_PROBE_PNG_WINDOW").unwrap_or_default().trim_end_matches(".png")));
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || window.width() > 0 && window.height() > 0);
                settle(1500);
                picture(&window, &name(n));
            }
        };
        let no = gdk::ModifierType::empty();
        let now = || ui.state.borrow().history.current().clone();
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("healing-00.png"));
        wait("the photo", Duration::from_secs(60), || ui.state.borrow().photo.is_some());
        wait("the picture", Duration::from_secs(60), || ui.stack.visible_child_name().as_deref() == Some("foto"));
        assert!(now().healing.is_empty() && !ui.healing.section.is_expanded());
        // the light at the spot, as the export sees it (16 bits, RGBA)
        let at_spot = || {
            let ex = ui.state.borrow().worker.export(now(), None).recv().unwrap().unwrap();
            ex.pixels[((spot.1 * ex.width + spot.0) * 4) as usize] as f32 / 65535.0
        };
        let before = at_spot();

        // Q opens the tool and closes the masks
        crate::on_key(&ui, gdk::Key::m, no);
        assert!(ui.masks.section.is_expanded());
        assert_eq!(crate::on_key(&ui, gdk::Key::q, no), glib::Propagation::Stop);
        assert!(ui.healing.section.is_expanded() && !ui.masks.section.is_expanded(), "one tool at a time");

        // a click on the spot: a round correction, its source off the spot and inside the photo
        let p = [(spot.0 as f32 + 0.5) / 900.0, (spot.1 as f32 + 0.5) / 600.0];
        healing_tool::add(&ui, vec![p]);
        let c = now().healing[0].clone();
        assert_eq!((now().healing.len(), ui.healing.selected.get(), c.mode), (1, Some(0), HealMode::Heal));
        let (dx, dy) = ((c.source[0] - p[0]) * 900.0, (c.source[1] - p[1]) * 600.0);
        let radius = c.size * 900.0 / 2.0;
        assert!(dx.hypot(dy) > 2.0 * radius, "the source is off the spot: {dx},{dy}");
        assert!((0.0..=1.0).contains(&c.source[0]) && (0.0..=1.0).contains(&c.source[1]));
        let after = at_spot();
        assert!(before < 0.05 && after > 0.2, "the spot is gone from the export: {before} then {after}");

        // the source dragged: one step, which Ctrl+Z takes back
        let first = c.source;
        healing_tool::move_source(&ui, [0.8, 0.8]);
        assert_eq!(now().healing[0].source, [0.8, 0.8]);
        crate::step(&ui, true);
        assert_eq!(now().healing[0].source, first, "the drag is a step");

        // Clonar with none chosen is for the next correction; then a stroke makes it
        ui.healing.selected.set(None);
        crate::set_sliders(&ui);
        ui.healing.controls().0[1].set_active(true);
        healing_tool::add(&ui, vec![[0.5, 0.2], [0.55, 0.22], [0.6, 0.2]]);
        assert_eq!(now().healing.len(), 2);
        assert_eq!((now().healing[1].mode, ui.healing.selected.get()), (HealMode::Clone, Some(1)));
        assert_eq!(now().healing[0].mode, HealMode::Heal, "the first keeps its own mode");

        // the size keys by their meaning, on the chosen correction
        let (size, first_size) = (now().healing[1].size, now().healing[0].size);
        crate::on_key(&ui, gdk::Key::bracketright, no);
        assert!(now().healing[1].size > size, "] makes it larger");
        crate::on_key(&ui, gdk::Key::comma, no);
        crate::on_key(&ui, gdk::Key::bracketleft, no);
        assert!(now().healing[1].size < size, "[ and , make it smaller");
        assert_eq!(now().healing[0].size, first_size, "the other keeps its own");

        // Delete takes the chosen one away, Ctrl+Z brings it back whole
        crate::settle(&ui);
        let second = now().healing[1].clone();
        crate::on_key(&ui, gdk::Key::Delete, no);
        assert_eq!(now().healing.len(), 1);
        crate::step(&ui, true);
        assert_eq!(now().healing.get(1), Some(&second));

        // the pictures: the outlines and the panel, then the outlines off
        ui.healing.selected.set(Some(0));
        crate::set_sliders(&ui);
        crate::request(&ui);
        shot("corretivo");
        ui.healing.controls().1.set_active(false);
        shot("corrigido");
        println!("PROOF Q opens the tool and closes the masks, a click heals the spot ({before:.3} to {after:.3}) with a source off it, dragging the source and deleting are one step each, Clonar and a stroke make the second correction, the size keys change the chosen one");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Two hundred corrections on a 24 megapixel photo, one global bar dragged: the window's loop keeps answering
    /// (a timer ticks every 10 ms) and the longest gap between ticks is printed, as is the first develop with them.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn two_hundred_corrections_keep_the_window_answering() {
        use revela_ajustes::{Correction, HealMode};
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 1);
        image::RgbImage::from_fn(6000, 4000, |x, y| image::Rgb([(x / 24) as u8, (y / 16) as u8, ((x + y) / 40) as u8])).save(root.join("big-00.png")).unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("big-00.png"));
        wait("the photo", Duration::from_secs(120), || ui.state.borrow().photo.is_some());
        wait("the picture", Duration::from_secs(120), || ui.stack.visible_child_name().as_deref() == Some("foto"));
        let mut e = ui.state.borrow().history.current().clone();
        e.healing = (0..200)
            .map(|i| {
                let (cx, cy) = (0.05 + 0.9 * ((i % 20) as f32 / 19.0), 0.08 + 0.8 * ((i / 20) as f32 / 9.0));
                Correction { points: vec![[cx, cy]], source: [(cx + 0.03).min(0.98), cy], size: 0.02, mode: if i % 2 == 0 { HealMode::Heal } else { HealMode::Clone }, ..Default::default() }
            })
            .collect();
        let started = Instant::now();
        crate::changed(&ui, e);
        crate::settle(&ui);
        settle(2000);
        println!("PROOF the first picture with 200 corrections on a 24 MP photo: about {:?} counting 2 s of waiting", started.elapsed());
        let (last, longest, ticks) = (Rc::new(Cell::new(Instant::now())), Rc::new(Cell::new(Duration::ZERO)), Rc::new(Cell::new(0u32)));
        let timer = {
            let (last, longest, ticks) = (last.clone(), longest.clone(), ticks.clone());
            glib::timeout_add_local(Duration::from_millis(10), move || {
                longest.set(longest.get().max(last.get().elapsed()));
                last.set(Instant::now());
                ticks.set(ticks.get() + 1);
                glib::ControlFlow::Continue
            })
        };
        let exposure = ui
            .sliders
            .iter()
            .position(|s| {
                let mut probe = revela_ajustes::Edits::default();
                (s.set)(&mut probe, 0.37);
                (probe.exposure - 0.37).abs() < 1e-6
            })
            .expect("the exposure bar");
        let started = Instant::now();
        for step in 0..60 {
            ui.sliders[exposure].scale.set_value(-1.0 + step as f64 / 30.0);
            settle(30);
        }
        timer.remove();
        println!("PROOF 60 moves of the Exposição bar with 200 corrections on a 24 MP photo in {:?}; {} ticks, longest gap between them {:?}", started.elapsed(), ticks.get(), longest.get());
        assert!(longest.get() < Duration::from_secs(1), "the window answered: longest gap {:?}", longest.get());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The pixel `(x, y)` (parts of the picture) of the picture the window shows: red, green, blue.
    fn shown_pixel(ui: &Rc<crate::Ui>, x: f64, y: f64) -> Option<[u8; 3]> {
        let tex = ui.picture.paintable()?.downcast::<gdk::Texture>().ok()?;
        let (w, h) = (tex.width() as usize, tex.height() as usize);
        let mut data = vec![0u8; w * h * 4];
        tex.download(&mut data, w * 4);
        let at = ((y * h as f64) as usize).min(h - 1) * w * 4 + ((x * w as f64) as usize).min(w - 1) * 4;
        // the texture comes down as blue, green, red, alpha
        Some([data[at + 2], data[at + 1], data[at]])
    }

    /// The paper proof in the real window, with the real profile of `REVELA_TEST_ICC` set by the internal path
    /// (no file chooser): a photo of saturated stripes over a ramp of greys; the colours beyond the paper come out
    /// middle grey and a light grey does not, "Simular o papel e a tinta" turns the white to the paper's, the
    /// Exposição bar moves with the proof on, the bar under the photo names the profile, and the switch turns it
    /// off. Pictures with the window open over the photo (`-prova`) and with the paper simulated (`-papel`) when
    /// `REVELA_PROBE_PNG_WINDOW` is set.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own, a GPU and a profile in REVELA_TEST_ICC"]
    fn the_paper_proof_flow() {
        use crate::proof::Intent;
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        let icc = PathBuf::from(std::env::var("REVELA_TEST_ICC").expect("REVELA_TEST_ICC"));
        make_plain(&root, 1);
        let stripes = [[255u8, 0, 0], [0, 255, 0], [0, 0, 255], [0, 255, 255], [255, 0, 255], [255, 255, 0]];
        let greys = [30u8, 80, 150, 200, 235, 255];
        image::RgbImage::from_fn(900, 600, |x, y| {
            let i = (x / 150) as usize;
            if y < 300 { image::Rgb(stripes[i]) } else { image::Rgb([greys[i]; 3]) }
        })
        .save(root.join("proof-00.png"))
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| std::ffi::OsString::from(format!("{}-{n}.png", std::env::var("REVELA_PROBE_PNG_WINDOW").unwrap_or_default().trim_end_matches(".png")));
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || window.width() > 0 && window.height() > 0);
                settle(1500);
                picture(&window, &name(n));
            }
        };
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("proof-00.png"));
        wait("the photo", Duration::from_secs(60), || ui.state.borrow().photo.is_some());
        wait("the picture", Duration::from_secs(60), || ui.stack.visible_child_name().as_deref() == Some("foto"));
        settle(500);
        // the stripe's column and the row of the colours (top) and of the greys (bottom)
        let (red, green, light, white) = ((0.5 / 6.0, 0.25), (1.5 / 6.0, 0.25), (3.5 / 6.0, 0.75), (5.5 / 6.0, 0.75));
        let at = |p: (f64, f64)| shown_pixel(&ui, p.0, p.1).expect("a picture on show");
        let before = (at(red), at(green), at(light), at(white));
        assert!(before.0[0] > 250 && before.3.iter().all(|&v| v > 250), "the photo as it is: {before:?}");
        assert!(!ui.proof.on() && !ui.proof.note.is_visible());

        // the profile by the internal path: the proof is on and the bar names it
        crate::proof_window::use_profile(&ui, &icc).expect("the real profile passes");
        crate::proof_window::set_options(&ui, Intent::Relative, false, true);
        wait("the picture through the proof", Duration::from_secs(60), || at(green) != before.1);
        settle(300);
        let mid = (0.46f32 * 255.0).round() as u8;
        let grey_mark = |px: [u8; 3]| px.iter().all(|v| v.abs_diff(mid) <= 2);
        assert!(grey_mark(at(green)), "the green beyond the paper is middle grey: {:?}", at(green));
        assert!(!grey_mark(at(light)), "a light grey is not: {:?}", at(light));
        assert!(ui.proof.on() && ui.proof.note.is_visible() && !ui.proof.note.text().is_empty(), "the bar names the profile");
        let name_in_bar = ui.proof.note.text().to_string();
        let relative_white = at(white);
        assert!(relative_white.iter().all(|&v| v > 245), "relative keeps the white white: {relative_white:?}");
        shot("prova");

        // the window open over the photo
        crate::proof_window::open_window(&ui);
        settle(500);
        // the proof window is a window of its own: a picture of the main one would not show it
        let dialog = crate::proof_window::dialog(&ui).expect("the proof window");
        if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
            wait("a window with a size", Duration::from_secs(30), || dialog.width() > 0 && dialog.height() > 0);
            settle(1500);
            picture(&dialog, &name("janela"));
        }

        // the paper simulated: the white takes the paper's tone
        crate::proof_window::set_options(&ui, Intent::Relative, true, false);
        wait("the paper white", Duration::from_secs(60), || at(white) != relative_white);
        settle(300);
        let paper_white = at(white);
        assert!(paper_white.iter().any(|&v| v < 250) && paper_white != relative_white, "the white is the paper's now: {paper_white:?}");
        assert!(!grey_mark(at(green)), "the colours beyond the paper are not marked with the option off: {:?}", at(green));
        shot("papel");

        // a bar with the proof on keeps answering: the exposure darkens the grey
        let exposure = ui
            .sliders
            .iter()
            .position(|s| {
                let mut probe = revela_ajustes::Edits::default();
                (s.set)(&mut probe, 0.37);
                (probe.exposure - 0.37).abs() < 1e-6
            })
            .expect("the exposure bar");
        let grey_before = at(light);
        ui.sliders[exposure].scale.set_value(-1.5);
        crate::settle(&ui);
        wait("the darker picture", Duration::from_secs(60), || at(light)[0] < grey_before[0].saturating_sub(10));
        ui.sliders[exposure].scale.set_value(0.0);
        crate::settle(&ui);

        // the switch turns it off without opening the window, and on again
        gio::prelude::ActionGroupExt::activate_action(&ui.window, "proof", None);
        wait("the proof off", Duration::from_secs(60), || at(green) == before.1);
        assert!(!ui.proof.on() && !ui.proof.note.is_visible());
        gio::prelude::ActionGroupExt::activate_action(&ui.window, "proof", None);
        wait("the proof on again", Duration::from_secs(60), || ui.proof.on() && at(white) == paper_white);
        assert!(ui.proof.settings().paper && ui.proof.settings().recent == [icc.clone()]);
        println!("PROOF the proof by '{name_in_bar}': green {:?} to {:?} (middle grey), the light grey {:?} to {:?}, the white {:?} (relative) to {:?} (paper); the bar answered, the switch turns it off and on", before.1, at(green), before.2, at(light), relative_white, paper_white);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The paper proof on a 24 megapixel photo, one global bar dragged: the loop keeps answering (a timer ticks
    /// every 10 ms) and the longest gap between ticks is printed. The profile is in `REVELA_TEST_ICC`.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own, a GPU and a profile in REVELA_TEST_ICC"]
    fn the_paper_proof_keeps_the_window_answering_on_a_24_mp_photo() {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        let icc = PathBuf::from(std::env::var("REVELA_TEST_ICC").expect("REVELA_TEST_ICC"));
        make_plain(&root, 1);
        image::RgbImage::from_fn(6000, 4000, |x, y| image::Rgb([(x / 24) as u8, (y / 16) as u8, ((x + y) / 40) as u8])).save(root.join("big-00.png")).unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("big-00.png"));
        wait("the photo", Duration::from_secs(120), || ui.state.borrow().photo.is_some());
        wait("the picture", Duration::from_secs(120), || ui.stack.visible_child_name().as_deref() == Some("foto"));
        let started = Instant::now();
        crate::proof_window::use_profile(&ui, &icc).expect("the real profile passes");
        crate::proof_window::set_options(&ui, crate::proof::Intent::Relative, true, true);
        settle(2000);
        println!("PROOF the proof on a 24 MP photo (the table with the gamut check and the first picture) in about {:?} counting 2 s of waiting", started.elapsed());
        let (last, longest, ticks) = (Rc::new(Cell::new(Instant::now())), Rc::new(Cell::new(Duration::ZERO)), Rc::new(Cell::new(0u32)));
        let timer = {
            let (last, longest, ticks) = (last.clone(), longest.clone(), ticks.clone());
            glib::timeout_add_local(Duration::from_millis(10), move || {
                longest.set(longest.get().max(last.get().elapsed()));
                last.set(Instant::now());
                ticks.set(ticks.get() + 1);
                glib::ControlFlow::Continue
            })
        };
        let exposure = ui
            .sliders
            .iter()
            .position(|s| {
                let mut probe = revela_ajustes::Edits::default();
                (s.set)(&mut probe, 0.37);
                (probe.exposure - 0.37).abs() < 1e-6
            })
            .expect("the exposure bar");
        let started = Instant::now();
        for step in 0..60 {
            ui.sliders[exposure].scale.set_value(-1.0 + step as f64 / 30.0);
            settle(30);
        }
        timer.remove();
        println!("PROOF 60 moves of the Exposição bar with the paper proof on a 24 MP photo in {:?}; {} ticks, longest gap between them {:?}", started.elapsed(), ticks.get(), longest.get());
        assert!(longest.get() < Duration::from_secs(1), "the window answered: longest gap {:?}", longest.get());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The strip of Revelar and the Cull in the real window, with 50 synthetic photos and the keys only:
    /// the 50 are chosen in the Cull and their marks read back from the files; the strip's arrows, marks
    /// and key to hide it; the Cull from Revelar; a photo opened from outside the Library.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_strip_and_cull_flow() {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 50);
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder().application_id("org.koema.Revela.Probe").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let no = gdk::ModifierType::empty();
        let key = |k: gdk::Key| crate::on_key(&ui, k, no);
        let photo = |i: usize| root.join(format!("cull-{i:02}.jpg"));
        let marks_of = |i: usize| EditsFile::new(&photo(i), &data_dir()).load_marks().unwrap();
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || ui.library.store.n_items() == 50);

        // Library to Cull: nothing selected, so the whole grid; the arrows walk without marking
        ui.library.selection.unselect_all();
        assert_eq!(key(gdk::Key::c), glib::Propagation::Stop);
        assert!(crate::in_cull(&ui));
        assert_eq!(ui.cull.place(), Some((1, 50)));
        wait("the first picture", Duration::from_secs(60), || ui.cull.picture_ready());
        key(gdk::Key::Left);
        assert_eq!(ui.cull.place(), Some((1, 50)), "no step back from the first");
        key(gdk::Key::Right);
        key(gdk::Key::Left);
        assert_eq!(ui.cull.place(), Some((1, 50)));
        assert_eq!(marks_of(0), Marks::default(), "walking marks nothing");
        // the 50, by keys alone: stars 5, picked, rejected, green, stars 3, in turn
        let keys = [gdk::Key::_5, gdk::Key::p, gdk::Key::x, gdk::Key::_8, gdk::Key::_3];
        let started = Instant::now();
        for i in 0..50 {
            assert_eq!(ui.cull.place(), Some((i + 1, 50)));
            assert_eq!(key(keys[i % 5]), glib::Propagation::Stop);
            // on the last photo the mark is written and the Cull stays there
            assert_eq!(ui.cull.place(), Some(((i + 2).min(50), 50)), "after the mark on photo {i}");
        }
        println!("PROOF 50 photos marked by keys in the Cull in {:?}", started.elapsed());
        for i in 0..50 {
            let expected = match i % 5 {
                0 => Marks { stars: 5, ..Marks::default() },
                1 => Marks { flag: Flag::Picked, ..Marks::default() },
                2 => Marks { flag: Flag::Rejected, ..Marks::default() },
                3 => Marks { label: Some(Label::Green), ..Marks::default() },
                _ => Marks { stars: 3, ..Marks::default() },
            };
            assert_eq!(marks_of(i), expected, "photo {i}");
        }
        println!("PROOF the marks of the 50 photos read back from their files");
        // Esc: back to the grid, with the last photo seen selected; the rejected 10 are hidden again
        assert_eq!(key(gdk::Key::Escape), glib::Propagation::Stop);
        assert!(crate::in_library(&ui) && !crate::in_cull(&ui));
        wait("the grid again", Duration::from_secs(60), || ui.library.store.n_items() == 40 && ui.library.selected_paths() == [photo(49)]);
        println!("PROOF Esc back to the Library: 40 shown (10 rejected hidden), the last photo seen selected");
        // with a selection the Cull walks the selected only
        ui.library.selection.unselect_all();
        ui.library.selection.select_item(2, false);
        ui.library.selection.select_item(5, false);
        key(gdk::Key::c);
        assert_eq!(ui.cull.place(), Some((1, 2)));
        key(gdk::Key::c);
        assert!(crate::in_library(&ui));

        // Library to Revelar: the strip is the grid's 40
        ui.library.open_at(0);
        wait("the photo", Duration::from_secs(60), || ui.state.borrow().photo.as_deref() == Some(photo(0).as_path()));
        assert!(!crate::in_library(&ui));
        assert_eq!(ui.strip.items().len(), 40);
        assert!(ui.strip.root.is_visible());
        wait("the strip's thumbnails", Duration::from_secs(60), || ui.strip.pictured() >= 5);
        let second = ui.strip.neighbour(1).unwrap();
        assert_eq!(ui.strip.neighbour(-1), None);
        key(gdk::Key::Left);
        settle(300);
        assert_eq!(ui.state.borrow().photo.as_deref(), Some(photo(0).as_path()), "no step back from the first");
        key(gdk::Key::Right);
        wait("the next photo", Duration::from_secs(60), || ui.state.borrow().photo.as_deref() == Some(second.as_path()));
        key(gdk::Key::Left);
        wait("the first photo again", Duration::from_secs(60), || ui.state.borrow().photo.as_deref() == Some(photo(0).as_path()));
        // marks in Revelar: written, shown on the strip, no step
        key(gdk::Key::_2);
        assert_eq!(marks_of(0).stars, 2);
        assert_eq!(ui.strip.items()[0].marks.stars, 2);
        assert_eq!(ui.state.borrow().photo.as_deref(), Some(photo(0).as_path()));
        // a slider with the focus keeps its arrows
        let scale = ui.sliders[1].scale.clone();
        scale.grab_focus();
        assert_eq!(key(gdk::Key::Right), glib::Propagation::Proceed, "a focused slider keeps its arrows");
        gtk::prelude::GtkWindowExt::set_focus(&ui.window, None::<&gtk::Widget>);
        // the strip shown or hidden by T, and remembered
        let config = glib::user_config_dir().join("revela").join("faixa.toml");
        assert_eq!(key(gdk::Key::t), glib::Propagation::Stop);
        assert!(!ui.strip.root.is_visible() && !crate::strip::load_shown(&config));
        key(gdk::Key::t);
        assert!(ui.strip.root.is_visible() && crate::strip::load_shown(&config));
        // the Cull from Revelar, over the strip's photos: one mark and Esc, back at the photo it stopped on
        key(gdk::Key::c);
        assert!(crate::in_cull(&ui));
        assert_eq!(ui.cull.place(), Some((1, 40)));
        key(gdk::Key::p);
        assert_eq!(ui.cull.place(), Some((2, 40)));
        key(gdk::Key::Escape);
        assert!(!crate::in_cull(&ui) && !crate::in_library(&ui));
        wait("Revelar on the last photo seen", Duration::from_secs(60), || ui.state.borrow().photo.as_deref() == Some(second.as_path()));
        assert_eq!(marks_of(0).flag, Flag::Picked);
        assert_eq!(ui.strip.items()[0].marks.flag, Flag::Picked, "the strip learns what the Cull marked");

        // a photo from outside the Library: the strip is its own folder (the rejected one kept in)
        let rejected = photo(2);
        crate::open(&ui, rejected.clone());
        wait("the folder's strip", Duration::from_secs(60), || ui.strip.items().len() == 41);
        assert!(ui.strip.items().iter().any(|i| i.path == rejected));
        wait("the rejected photo", Duration::from_secs(60), || ui.state.borrow().photo.as_deref() == Some(rejected.as_path()));
        println!("PROOF the strip and the Cull hold: Library sequence (40), arrows, marks, T, Cull from Revelar, folder strip (41)");
        let _ = std::fs::remove_dir_all(&root);
    }
}
