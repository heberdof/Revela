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
use revela_ajustes::{Flag, Label, Marks};

use crate::i18n::gettext;
use crate::library::{self, Cache, Filter, FlagFilter, Item, Order, Thumb};
use crate::marking::{Given, Unmarked, Wrote};
use crate::told;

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
pub(crate) const LABELS: [(Label, &str); 5] = [
    (Label::Red, "vermelho"),
    (Label::Yellow, "amarelo"),
    (Label::Green, "verde"),
    (Label::Blue, "azul"),
    (Label::Purple, "roxo"),
];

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
        let label = told::colour_dot();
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
        Tile {
            root,
            frame: overlay,
            picture,
            stars,
            flag,
            label,
            name,
        }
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
        told::set_colour(&self.label, m.label);
        let name = item
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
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
    /// What each of the threads does, how many there are and how many there may be.
    work: Arc<dyn Fn() + Send + Sync>,
    at_work: Cell<usize>,
    most: usize,
}

impl Loader {
    pub(crate) fn start(cache: Cache, done: async_channel::Sender<(PathBuf, Option<Thumb>)>) -> Loader {
        let queue: Arc<(Mutex<Vec<Job>>, Condvar)> = Arc::default();
        let jobs_of = queue.clone();
        let work = move || {
            loop {
                let job = {
                    let (lock, wake) = &*jobs_of;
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
        };
        Loader {
            queue,
            work: Arc::new(work),
            at_work: Cell::new(0),
            // Half the cores, at most four: the window keeps the rest. Our own design.
            most: std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 4)),
        }
    }

    pub(crate) fn ask(&self, item: Item, cancel: Arc<AtomicBool>) {
        let (lock, wake) = &*self.queue;
        lock.lock().unwrap().push(Job { item, cancel });
        // a thread the system refuses is tried again at the next request; until then those there are do it all
        while self.at_work.get() < self.most {
            let work = self.work.clone();
            if crate::on_a_thread(move || work()).is_err() {
                break;
            }
            self.at_work.set(self.at_work.get() + 1);
        }
        wake.notify_one();
    }
}

/// What a window sets to hear of a photo opened from the grid.
type Opener = Box<dyn Fn(PathBuf)>;
type OnMark = Box<dyn Fn(Vec<(PathBuf, Marks)>, &Change)>;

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
    /// Why the folder could not be read, as it is said, and the folder `items` is of.
    unread: RefCell<Option<String>>,
    items_of: RefCell<Option<PathBuf>>,
    /// The folder whose reading is on its way, and whether another reading of it was refused since.
    coming: RefCell<Option<(PathBuf, bool)>>,
    /// The marks that could not be written, since the view is on the screen with this folder.
    unmarked: RefCell<Unmarked>,
    /// What the folder holds, and which of it the filters let through, in order.
    items: RefCell<Vec<Item>>,
    /// Where each photo is in `items`.
    by_path: RefCell<HashMap<PathBuf, usize>>,
    /// Marks these photos, that have these marks, by a key or by the menu.
    on_mark: RefCell<Option<OnMark>>,
    pub given: Given,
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
    /// The photos selected before the folder was read again, until it is laid out.
    kept: RefCell<Option<Vec<PathBuf>>>,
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
        let folders_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&folder_list)
            .build();
        let add_button = gtk::Button::with_label(&gettext("Acrescentar pasta…"));
        add_button.set_tooltip_text(Some(&gettext("Põe uma pasta de fotos na lista (nada é copiado)")));
        let remove_button = gtk::Button::with_label(&gettext("Tirar da lista"));
        remove_button.set_tooltip_text(Some(&gettext(
            "Tira a pasta da lista; as fotos e os arquivos dela ficam onde estão",
        )));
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
        let flag = dropdown(
            &[
                gettext("Sem as rejeitadas"),
                gettext("Todas"),
                gettext("Escolhidas"),
                gettext("Rejeitadas"),
                gettext("Sem marca"),
            ],
            &gettext("Marca de escolha"),
        );
        let mut labels = vec![gettext("Qualquer etiqueta")];
        labels.extend(told::colours());
        let label = dropdown(&labels, &gettext("Etiqueta de cor"));
        let kind = dropdown(
            &[gettext("RAW e comuns"), gettext("Só RAW"), gettext("Só comuns")],
            &gettext("Tipo de arquivo"),
        );
        // side by side, and on a second line what a large text leaves no room for
        let filters = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .column_spacing(8)
            .row_spacing(6)
            .max_children_per_line(5)
            .halign(gtk::Align::Start)
            .build();
        for d in [&order, &stars, &flag, &label, &kind] {
            let child = gtk::FlowBoxChild::builder().child(d).focusable(false).build();
            filters.append(&child);
        }
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        bar.add_css_class("barra-filtros");
        bar.append(&filters);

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

        let grid_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .hexpand(true)
            .child(&grid)
            .build();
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
        status.set_wrap(true);
        let size = gtk::Scale::with_range(
            gtk::Orientation::Horizontal,
            TILE_MIN,
            library::THUMB_EDGE as f64,
            8.0,
        );
        size.set_value(TILE_START);
        size.set_draw_value(false);
        size.set_width_request(160);
        size.set_tooltip_text(Some(&gettext("Tamanho das miniaturas")));
        size.update_property(&[gtk::accessible::Property::Label(&gettext(
            "Tamanho das miniaturas",
        ))]);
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
            on_mark: RefCell::default(),
            given: Given::default(),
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
            unread: RefCell::default(),
            coming: RefCell::default(),
            unmarked: RefCell::default(),
            items_of: RefCell::default(),
            quiet: Cell::new(false),
            on_open: RefCell::default(),
            want: RefCell::default(),
            kept: RefCell::default(),
        });

        // what the grid makes for each photo
        let weak = Rc::downgrade(&lib);
        factory.connect_setup(move |_, obj| {
            let (Some(lib), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else {
                return;
            };
            let tile = lib.make_tile(row);
            row.set_child(Some(&tile.root));
            lib.cells.borrow_mut().push(Rc::new(Slot {
                row: row.clone(),
                tile,
                path: RefCell::default(),
                has_picture: Cell::new(false),
            }));
        });
        let weak = Rc::downgrade(&lib);
        factory.connect_bind(move |_, obj| {
            let (Some(lib), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else {
                return;
            };
            let Some(cell) = lib.cell_of(row) else { return };
            let path = row
                .item()
                .and_downcast::<gtk::StringObject>()
                .map(|s| PathBuf::from(s.string().as_str()));
            *cell.path.borrow_mut() = path;
            cell.has_picture.set(false);
            lib.fill(&cell);
            // Our own design: a little less than five frames, for the grid to lay its tiles out first
            lib.schedule_pass(80);
        });
        let weak = Rc::downgrade(&lib);
        factory.connect_unbind(move |_, obj| {
            let (Some(lib), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else {
                return;
            };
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
            let (Some(lib), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else {
                return;
            };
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
                        let tex = gdk::MemoryTexture::new(
                            t.width as i32,
                            t.height as i32,
                            gdk::MemoryFormat::R8g8b8a8,
                            &bytes,
                            t.width as usize * 4,
                        );
                        let cells: Vec<Rc<Slot>> = lib.cells.borrow().clone();
                        for cell in cells
                            .iter()
                            .filter(|c| c.path.borrow().as_deref() == Some(path.as_path()))
                        {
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
        let all = [
            order.clone(),
            stars.clone(),
            flag.clone(),
            label.clone(),
            kind.clone(),
        ];
        let refilter = Rc::new(move || {
            let Some(lib) = weak.upgrade() else { return };
            lib.order.set(if order.selected() == 1 {
                Order::Name
            } else {
                Order::Date
            });
            lib.filter.set(Filter {
                min_stars: stars.selected() as u8,
                flag: [
                    FlagFilter::NotRejected,
                    FlagFilter::All,
                    FlagFilter::Picked,
                    FlagFilter::Rejected,
                    FlagFilter::Unmarked,
                ][(flag.selected() as usize).min(4)],
                label: label
                    .selected()
                    .checked_sub(1)
                    .and_then(|i| LABELS.get(i as usize))
                    .map(|(l, _)| *l),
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

    pub fn on_mark(&self, f: impl Fn(Vec<(PathBuf, Marks)>, &Change) + 'static) {
        *self.on_mark.borrow_mut() = Some(Box::new(f));
    }

    fn make_tile(self: &Rc<Self>, row: &gtk::ListItem) -> Tile {
        let tile = Tile::new();
        let root = tile.root.clone();
        // the right button: the menu of the photo, over the photos selected (the one under the pointer
        // joins them when it is not among them)
        let click = gtk::GestureClick::builder().button(3).build();
        let (weak, row, anchor) = (Rc::downgrade(self), row.clone(), root.downgrade());
        click.connect_pressed(move |g, _, x, y| {
            let (Some(lib), Some(tile)) = (weak.upgrade(), anchor.upgrade()) else {
                return;
            };
            g.set_state(gtk::EventSequenceState::Claimed);
            let at = row.position();
            if !lib.selection.is_selected(at) {
                lib.selection.select_item(at, true);
            }
            let menu = context_popover();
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
        // `shown` is of the photos there were, until the grid is laid out again
        let selected = self.selected_paths();
        self.kept.borrow_mut().get_or_insert(selected);
        *self.by_path.borrow_mut() = items
            .iter()
            .enumerate()
            .map(|(i, item)| (item.path.clone(), i))
            .collect();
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
            let bounds = cell
                .tile
                .root
                .compute_bounds(&self.scroll)
                .filter(|_| cell.tile.root.height() >= want);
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
        let Some(path) = cell.path.borrow().clone() else {
            return;
        };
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
        self.unmarked.take();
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
            let name = root.file_name().map_or_else(
                || root.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            let mut dirs = if root.is_dir() {
                library::folders(root)
            } else {
                vec![root.clone()]
            };
            if dirs.is_empty() {
                dirs.push(root.clone());
            }
            for dir in dirs {
                let depth = dir.strip_prefix(root).map_or(0, |r| r.components().count());
                let text = if depth == 0 {
                    if root.is_dir() {
                        name.clone()
                    } else {
                        format!("{name} ({})", gettext("desconectada"))
                    }
                } else {
                    dir.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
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
        let at = keep
            .and_then(|k| rows.iter().position(|r| *r == k))
            .or(if rows.is_empty() { None } else { Some(0) });
        *self.rows.borrow_mut() = rows;
        self.quiet.set(false);
        match at.and_then(|i| self.folder_list.row_at_index(i as i32)) {
            Some(row) => self.folder_list.select_row(Some(&row)),
            None => self.show_folder(None),
        }
    }

    fn show_folder(self: &Rc<Self>, dir: Option<PathBuf>) {
        *self.current.borrow_mut() = dir.clone();
        self.unmarked.take();
        let is_root = dir.as_ref().is_some_and(|d| self.roots.borrow().contains(d));
        self.remove_button.set_sensitive(is_root);
        match dir {
            Some(dir) => self.load(dir),
            None => {
                self.generation.set(self.generation.get() + 1);
                self.unread.take();
                self.coming.take();
                self.empty();
                self.rebuild();
            }
        }
    }

    /// Without the photos of any folder.
    fn empty(&self) {
        self.set_items(vec![]);
        self.items_of.take();
        self.monitors.borrow_mut().clear();
    }

    /// Reads the folder on another thread, then shows it.
    fn load(self: &Rc<Self>, dir: PathBuf) {
        if self.items.borrow().is_empty() {
            self.status.set_text(&gettext("Lendo a pasta…"));
        }
        let (tx, rx) = async_channel::bounded(1);
        let began = self.given.now();
        let (cache, data, d) = (self.cache.clone(), self.data.clone(), dir.clone());
        let asked = crate::on_a_thread(move || {
            let _ = tx.send_blocking(library::scan(&d, &cache, &data));
        });
        if let Err(e) = asked {
            if let Some((_, refused)) = self.coming.borrow_mut().as_mut().filter(|(d, _)| *d == dir) {
                // the one on its way is shown, and it is read again then
                *refused = true;
                return;
            }
            self.coming.take();
            self.generation.set(self.generation.get() + 1);
            // what is on the screen stays when it is of this folder; it is read again as ever
            let stays = self.items_of.borrow().as_ref() == Some(&dir);
            if !stays {
                self.empty();
            }
            let said = crate::reason::of_a_folder(&e);
            let before = self.unread.replace(Some(said.clone()));
            self.rebuild();
            // a folder that changes is read again by itself: once is enough
            if !stays || before.is_none() {
                crate::say_aloud(&self.window, &said, gtk::AccessibleAnnouncementPriority::Medium);
            }
            return;
        }
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.coming.replace(Some((dir.clone(), false)));
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let items = rx.recv().await;
            let Some(lib) = weak.upgrade() else { return };
            if lib.generation.get() != generation {
                return;
            }
            let again = lib.coming.take().is_some_and(|(_, refused)| refused);
            let Ok(mut items) = items else { return };
            lib.given.over(began, &mut items);
            lib.unread.take();
            lib.set_items(items);
            lib.items_of.replace(Some(dir.clone()));
            lib.watch(&dir);
            lib.rebuild();
            if again {
                lib.load(dir);
            }
        });
    }

    /// Watches the folder and the ones under it: a photo that comes or goes shows or leaves by itself.
    fn watch(self: &Rc<Self>, root: &Path) {
        let mut monitors = vec![];
        for dir in library::folders(root) {
            let Ok(monitor) = gio::File::for_path(&dir)
                .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
            else {
                continue;
            };
            let (weak, root) = (Rc::downgrade(self), root.to_path_buf());
            monitor.connect_changed(move |_, file, other, event| {
                use gio::FileMonitorEvent as E;
                // a change that is still going on says nothing yet; ChangesDoneHint says it is over
                if !matches!(
                    event,
                    E::Created
                        | E::Deleted
                        | E::ChangesDoneHint
                        | E::Moved
                        | E::Renamed
                        | E::MovedIn
                        | E::MovedOut
                ) {
                    return;
                }
                let touches = [Some(file), other]
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f.path())
                    .any(|p| library::concerns_photos(&root, &p));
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
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Acrescentar pasta"))
            .modal(true)
            .build();
        let weak = Rc::downgrade(self);
        dialog.select_folder(Some(&self.window), gio::Cancellable::NONE, move |r| {
            let (Some(lib), Ok(file)) = (weak.upgrade(), r) else {
                return;
            };
            let Some(path) = file.path() else { return };
            if !lib.roots.borrow().contains(&path) {
                lib.roots.borrow_mut().push(path.clone());
                lib.save_roots();
            }
            lib.rebuild_rows(Some(path));
        });
    }

    fn remove_folder(self: &Rc<Self>) {
        let Some(dir) = self.current.borrow().clone() else {
            return;
        };
        self.roots.borrow_mut().retain(|r| *r != dir);
        self.save_roots();
        self.rebuild_rows(None);
    }

    fn save_roots(&self) {
        if let Err(e) = library::save_folders(&self.config, &self.roots.borrow()) {
            self.status.set_text(&format!(
                "{}\n{}",
                gettext("Não foi possível guardar a lista de pastas."),
                crate::reason::of_the_system(&e)
            ));
        }
    }

    // ----- the grid -------------------------------------------------------------------------------

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        let shown = self.shown.borrow();
        let items = self.items.borrow();
        (0..self.selection.n_items())
            .filter(|&i| self.selection.is_selected(i))
            .filter_map(|i| shown.get(i as usize).map(|&k| items[k].path.clone()))
            .collect()
    }

    /// Lays the photos out again: the filters and the order applied to what the folder holds. The tiles
    /// are left alone when the same photos are in the same places (the marks changed, not the list), and
    /// the selection stays with the same photos when they are not.
    fn rebuild(&self) {
        let selected = self.kept.take().unwrap_or_else(|| self.selected_paths());
        let shown = library::view(&self.items.borrow(), self.order.get(), &self.filter.get());
        let paths: Vec<String> = {
            let items = self.items.borrow();
            shown
                .iter()
                .map(|&i| items[i].path.to_string_lossy().into_owned())
                .collect()
        };
        let old: Vec<glib::GString> = (0..self.store.n_items())
            .filter_map(|i| {
                self.store
                    .item(i)
                    .and_downcast::<gtk::StringObject>()
                    .map(|s| s.string())
            })
            .collect();
        *self.shown.borrow_mut() = shown;
        // Only the stretch that differs is replaced, so the grid keeps its place and its selection when a
        // photo comes or goes.
        let prefix = old
            .iter()
            .zip(&paths)
            .take_while(|(a, b)| a.as_str() == b.as_str())
            .count();
        let suffix = old[prefix..]
            .iter()
            .rev()
            .zip(paths[prefix..].iter().rev())
            .take_while(|(a, b)| a.as_str() == b.as_str())
            .count();
        if prefix + suffix < old.len() || prefix + suffix < paths.len() {
            let objects: Vec<gtk::StringObject> = paths[prefix..paths.len() - suffix]
                .iter()
                .map(|p| gtk::StringObject::new(p))
                .collect();
            self.store
                .splice(prefix as u32, (old.len() - prefix - suffix) as u32, &objects);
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
        } else if nothing
            && self.items.borrow().is_empty()
            && let Some(said) = &*self.unread.borrow()
        {
            // it may have photos
            Some(said.clone())
        } else if nothing && self.items.borrow().is_empty() {
            Some(gettext("Nenhuma foto nesta pasta."))
        } else if nothing {
            Some(gettext("Nenhuma foto passa pelos filtros."))
        } else {
            None
        };
        if let (Some(text), Some(label)) = (
            &text,
            self.pages.child_by_name("vazio").and_downcast::<gtk::Label>(),
        ) {
            label.set_text(text);
        }
        self.pages
            .set_visible_child_name(if text.is_some() { "vazio" } else { "grade" });
        self.apply_focus();
        self.update_status();
    }

    fn update_status(&self) {
        if let Some(said) = &*self.unread.borrow() {
            // with no photo it is said where they would be
            let here = !self.items.borrow().is_empty();
            return self.set_status(if here { said } else { "" });
        }
        let n = self.shown.borrow().len();
        let picked = (0..self.selection.n_items())
            .filter(|&i| self.selection.is_selected(i))
            .count();
        let photos = if n == 1 {
            gettext("1 foto")
        } else {
            gettext("{n} fotos").replace("{n}", &n.to_string())
        };
        let text = match picked {
            0 => photos,
            1 => format!("{photos}, {}", gettext("1 selecionada")),
            m => format!(
                "{photos}, {}",
                gettext("{n} selecionadas").replace("{n}", &m.to_string())
            ),
        };
        self.set_status(&text);
    }

    /// `text`, and under it the marks that could not be written.
    fn set_status(&self, text: &str) {
        let lost = self.unmarked.borrow().said_of_many();
        let all: Vec<&str> = [Some(text).filter(|t| !t.is_empty()), lost.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        self.status.set_text(&all.join("\n"));
    }

    /// How the writes of marks went; gives what is said of them.
    pub fn marks_written(&self, went: &Wrote) -> Option<String> {
        let before = self.unmarked.borrow().said_of_many();
        self.unmarked.borrow_mut().wrote(went);
        let said = self.unmarked.borrow().said_of_many();
        // the same again may be under something else said since
        if said != before || went.failed() {
            self.update_status();
        }
        said
    }

    fn open_at(&self, pos: u32) {
        let path = self
            .shown
            .borrow()
            .get(pos as usize)
            .map(|&i| self.items.borrow()[i].path.clone());
        if let (Some(path), Some(f)) = (path, self.on_open.borrow().as_ref()) {
            f(path);
        }
    }

    // ----- the marks -------------------------------------------------------------------------------

    /// Marks every selected photo.
    fn mark(&self, change: impl Fn(&mut Marks) + Send + Sync + 'static) {
        self.mark_by(&(Arc::new(change) as Change));
    }

    fn mark_by(&self, change: &Change) {
        let chosen = self.selected_items().into_iter().map(|i| (i.path, i.marks));
        if let Some(f) = self.on_mark.borrow().as_ref() {
            f(chosen.collect(), change);
        }
    }

    /// These photos have other marks: the tiles say so. One that no longer passes the filters stays until the list is laid
    /// out again: it does not vanish under the hand that just marked it.
    pub fn update_marks(&self, photos: &[(PathBuf, Marks)]) {
        for (photo, marks) in photos {
            if let Some(&at) = self.by_path.borrow().get(photo) {
                self.items.borrow_mut()[at].marks = *marks;
            }
        }
        self.refresh_cells();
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
        let Some(change) = key_change(key) else {
            return false;
        };
        self.mark_by(&change);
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
        self.sequence()
            .into_iter()
            .filter(|i| chosen.contains(&i.path))
            .collect()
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
        let at: Vec<u32> = shown
            .iter()
            .enumerate()
            .filter(|&(_, &i)| paths.contains(&items[i].path))
            .map(|(at, _)| at as u32)
            .collect();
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
        add(
            "stars",
            Some(glib::VariantTy::INT32),
            Box::new(|l, p| {
                let n = p.and_then(|v| v.get::<i32>()).unwrap_or(0).clamp(0, 5) as u8;
                l.mark(move |m| m.stars = n);
            }),
        );
        add(
            "flag",
            Some(glib::VariantTy::STRING),
            Box::new(|l, p| {
                let flag = match p.and_then(|v| v.get::<String>()).as_deref() {
                    Some("picked") => Flag::Picked,
                    Some("rejected") => Flag::Rejected,
                    _ => Flag::None,
                };
                l.mark(move |m| m.flag = flag);
            }),
        );
        add(
            "label",
            Some(glib::VariantTy::STRING),
            Box::new(|l, p| {
                let name = p.and_then(|v| v.get::<String>()).unwrap_or_default();
                let label = LABELS.iter().find(|(_, n)| *n == name).map(|(l, _)| *l);
                l.mark(move |m| m.label = label);
            }),
        );
        add(
            "open",
            None,
            Box::new(|l, _| {
                if let (Some(path), Some(f)) =
                    (l.selected_paths().first().cloned(), l.on_open.borrow().as_ref())
                {
                    f(path);
                }
            }),
        );
        self.root.insert_action_group("lib", Some(&group));
    }
}

/// What a marking key does to a photo's marks: 0 to 5 the stars, P pick, X reject, U clear, 6 to 9 the
/// colours. The same keys in the Library, in Revelar and in the Cull.
pub(crate) type Change = Arc<dyn Fn(&mut Marks) + Send + Sync>;

pub(crate) fn key_change(key: gdk::Key) -> Option<Change> {
    match key.to_unicode() {
        Some(c @ '0'..='5') => Some(Arc::new(move |m| m.stars = c as u8 - b'0')),
        Some(c @ '6'..='9') => Some(Arc::new(move |m| {
            m.label = Some(LABELS[(c as u8 - b'6') as usize].0)
        })),
        _ => match key.to_lower() {
            gdk::Key::p => Some(Arc::new(|m| m.flag = Flag::Picked)),
            gdk::Key::x => Some(Arc::new(|m| m.flag = Flag::Rejected)),
            gdk::Key::u => Some(Arc::new(|m| m.flag = Flag::None)),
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

fn context_popover() -> gtk::PopoverMenu {
    let menu = gtk::PopoverMenu::from_model(Some(&context_menu()));
    told::name_items(&menu);
    menu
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
    for (text, (_, name)) in told::colours().into_iter().zip(LABELS) {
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
    use revela_ajustes::EditsFile;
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
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
                .encode_image(&img)
                .unwrap();
            let stamp = format!("2026:{:02}:{:02} 10:{:02}:00", 1 + i % 12, 1 + i % 28, i % 60);
            let mut tiff = b"II".to_vec();
            tiff.extend([
                42, 0, 8, 0, 0, 0, 1, 0, 0x69, 0x87, 4, 0, 1, 0, 0, 0, 26, 0, 0, 0, 0, 0, 0, 0,
            ]);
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
            let path = root
                .join(format!("pasta-{}", i % 5))
                .join(format!("foto-{i:03}.jpg"));
            // a scramble of i, so that the photos in view (the first by date, all alike in i) differ
            let h = (i as u64).wrapping_mul(2_654_435_761) >> 5;
            let marks = if h.is_multiple_of(3) {
                Marks::default()
            } else {
                Marks {
                    stars: (h / 3 % 6) as u8,
                    flag: [
                        Flag::None,
                        Flag::Picked,
                        Flag::None,
                        Flag::Rejected,
                        Flag::None,
                        Flag::Picked,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                        Flag::None,
                    ][(h / 18 % 21) as usize],
                    label: [
                        None,
                        Some(Label::Red),
                        Some(Label::Green),
                        None,
                        Some(Label::Blue),
                        Some(Label::Purple),
                        Some(Label::Yellow),
                    ][(h / 7 % 7) as usize],
                }
            };
            EditsFile::new(&path, &data).save_marks(&marks).unwrap();
        }
    }

    fn hsv(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
        let (h, c) = (h.rem_euclid(360.0) / 60.0, v * s);
        let x = c * (1.0 - (h % 2.0 - 1.0).abs());
        let (r, g, b) = match h as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        let m = v - c;
        (
            ((r + m) * 255.0) as u8,
            ((g + m) * 255.0) as u8,
            ((b + m) * 255.0) as u8,
        )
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

    /// The open photo, which the exports of the flows are of.
    fn on_screen(ui: &Rc<crate::Ui>) -> PathBuf {
        ui.state.borrow().photo.clone().unwrap()
    }

    fn button_with_tip(of: &gtk::Widget, tip: &str) -> gtk::Button {
        std::iter::successors(of.first_child(), |w| w.next_sibling())
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.tooltip_text().as_deref() == Some(tip))
            .expect(tip)
    }

    /// The whole of what the notice says is in sight.
    fn fits(ui: &crate::Ui) {
        let took = wait("the notice laid out", Duration::from_secs(20), || {
            ui.notice.width() > 0
        });
        println!("PROOF the notice had its size after {took:?}");
        let text = ui.notice.layout();
        let ((w, h), shown) = (text.pixel_size(), (ui.notice.width(), ui.notice.height()));
        assert!(
            !text.is_ellipsized() && w <= shown.0 && h <= shown.1,
            "{w} x {h} of text in {shown:?}"
        );
    }

    /// Closes the window and waits for all that was closed so far, as the program does before it ends.
    fn close(ui: &crate::Ui) {
        ui.window.close();
        wait("the end of the window", Duration::from_secs(20), || {
            !ui.window.is_visible() && crate::CLOSING.load(std::sync::atomic::Ordering::Relaxed) == 0
        });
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
        window
            .native()
            .unwrap()
            .renderer()
            .unwrap()
            .render_texture(&node, None)
            .save_to_png(path)
            .unwrap();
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
        println!(
            "PROOF scan of 500 photos, with the index: {:?}",
            started.elapsed()
        );
        let _ = std::fs::remove_dir_all(&scan_cache.dir);

        start(&root);
        let window = gtk::Window::builder()
            .default_width(1400)
            .default_height(900)
            .title("Revela")
            .build();
        window.add_css_class("revela");
        crate::theme::dress(&window);
        let lib = Library::new(&window);
        window.set_child(Some(&lib.root));
        window.present();
        let t0 = Instant::now();
        lib.show();
        // the rejected photos are hidden at first
        let not_rejected = |lib: &Library| {
            lib.items
                .borrow()
                .iter()
                .filter(|i| i.marks.flag != Flag::Rejected)
                .count()
        };
        let grid = wait("the grid", Duration::from_secs(60), || {
            lib.items.borrow().len() == 500
                && lib.shown.borrow().len() == not_rejected(&lib)
                && lib.store.n_items() as usize == lib.shown.borrow().len()
        });
        let count = lib.shown.borrow().len();
        println!(
            "PROOF {count} of 500 photos shown, {} rejected hidden",
            500 - count
        );
        // no key of Revelar is the Library's, nor the other way round
        for key in [
            gdk::Key::y,
            gdk::Key::z,
            gdk::Key::a,
            gdk::Key::l,
            gdk::Key::h,
            gdk::Key::r,
            gdk::Key::g,
            gdk::Key::space,
        ] {
            assert!(!lib.handle_key(key, gdk::ModifierType::empty()), "{key:?}");
        }
        println!("PROOF grid shown after {grid:?}");
        let thumbs = wait("the thumbnails", Duration::from_secs(120), || {
            lib.pending.borrow().is_empty()
                && lib.cells.borrow().iter().filter(|c| c.has_picture.get()).count() >= 10
        });
        println!(
            "PROOF first thumbnails painted after {:?} (and {:?} since the grid)",
            t0.elapsed(),
            thumbs
        );
        let bound = lib
            .cells
            .borrow()
            .iter()
            .filter(|c| c.path.borrow().is_some())
            .count();
        let pictured = lib.cells.borrow().iter().filter(|c| c.has_picture.get()).count();
        let files = std::fs::read_dir(lib.cache.thumbs()).map_or(0, |d| d.count());
        println!(
            "PROOF tiles bound by the grid: {bound} of {count} shown; with a thumbnail: {pictured}; thumbnails in the cache: {files}"
        );

        // the folder is watched: a photo that comes shows, one that goes leaves, a temporary file is not heard
        let newcomer = root.join("pasta-0").join("novo.jpg");
        image::RgbImage::from_pixel(64, 64, image::Rgb([200, 80, 40]))
            .save(&newcomer)
            .unwrap();
        let came = wait("a new photo", Duration::from_secs(10), || {
            lib.items.borrow().len() == 501
        });
        std::fs::remove_file(&newcomer).unwrap();
        let went = wait("a deleted photo", Duration::from_secs(10), || {
            lib.items.borrow().len() == 500
        });
        println!(
            "PROOF a photo written to the folder shows after {came:?}; deleted, it leaves after {went:?}"
        );
        settle(1500);
        let reads = lib.generation.get();
        std::fs::write(root.join("pasta-0").join("copiando.jpg.tmp"), b"x").unwrap();
        std::fs::create_dir_all(root.join("pasta-0").join(".revela")).unwrap();
        std::fs::write(root.join("pasta-0").join(".revela").join("x.revela"), b"x").unwrap();
        settle(1800);
        assert_eq!(
            lib.generation.get(),
            reads,
            "a temporary file or the hidden folder made the folder be read again"
        );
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
        println!(
            "PROOF scrolled the {count} photos in {:?}; the longest single turn of the loop: {worst:?}",
            scrolled.elapsed()
        );
        wait(
            "the thumbnails after the scroll",
            Duration::from_secs(120),
            || lib.pending.borrow().is_empty(),
        );
        adj.set_value(0.0);
        settle(1000);

        // the keys: all selected, three stars and the red label to the photos, one write each
        assert!(lib.handle_key(gdk::Key::a, gdk::ModifierType::CONTROL_MASK));
        assert_eq!(lib.selected_paths().len(), count);
        let started = Instant::now();
        assert!(lib.handle_key(gdk::Key::_3, gdk::ModifierType::empty()));
        assert!(lib.handle_key(gdk::Key::_6, gdk::ModifierType::empty()));
        println!(
            "PROOF three stars and the red label on {count} photos, written one by one: {:?}",
            started.elapsed()
        );
        let first = lib.items.borrow()[0].path.clone();
        let marks = EditsFile::new(&first, &lib.data).load_marks().unwrap();
        assert_eq!((marks.stars, marks.label), (3, Some(Label::Red)));
        // the menu's actions reach the selected photos (the window finds "lib." from any tile)
        lib.selection.unselect_all();
        lib.selection.select_item(0, false);
        lib.selection.select_item(1, false);
        let two = lib.selected_paths();
        let tile = lib.cells.borrow()[0].tile.root.clone();
        tile.activate_action("lib.stars", Some(&2i32.to_variant()))
            .unwrap();
        tile.activate_action("lib.label", Some(&"azul".to_variant()))
            .unwrap();
        tile.activate_action("lib.flag", Some(&"picked".to_variant()))
            .unwrap();
        for path in &two {
            let marks = EditsFile::new(path, &lib.data).load_marks().unwrap();
            assert_eq!(
                (marks.stars, marks.label, marks.flag),
                (2, Some(Label::Blue), Flag::Picked),
                "{path:?}"
            );
        }
        // the menu itself builds and opens without a word from GTK
        let menu = context_popover();
        menu.set_parent(&tile);
        menu.set_has_arrow(false);
        menu.popup();
        settle(500);
        if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_MENU") {
            picture(&menu, &png);
        }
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
            lib.filter.set(Filter {
                flag: FlagFilter::All,
                ..Default::default()
            });
            lib.rebuild();
            settle(800);
            let first = lib
                .shown
                .borrow()
                .iter()
                .position(|&i| lib.items.borrow()[i].marks.flag == Flag::Rejected)
                .unwrap_or(0);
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
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        crate::show_view(&ui, true);
        assert!(crate::in_library(&ui));
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() > 100
        });
        wait("the thumbnails", Duration::from_secs(60), || {
            ui.library
                .cells
                .borrow()
                .iter()
                .filter(|c| c.has_picture.get())
                .count()
                >= 10
        });
        let enabled = |name: &str| {
            ui.window
                .lookup_action(name)
                .and_downcast::<gio::SimpleAction>()
                .unwrap()
                .is_enabled()
        };
        // In the grid Revelar's actions are off, but "Exportar", which is of the photos selected there and never
        // of the one behind it: with fewer than two it asks for them and opens no window
        let grid_holds = || {
            for name in crate::DEVELOP_ACTIONS {
                assert_eq!(enabled(name), name == "export", "{name} in the grid");
            }
            for selected in 0..2 {
                ui.library.selection.unselect_all();
                if selected == 1 {
                    ui.library.selection.select_item(0, false);
                }
                ui.library.say("");
                assert!(
                    crate::export_dialog(&ui).is_none(),
                    "a window to export with {selected} selected"
                );
                assert!(
                    ui.library.status.text().contains("duas ou mais"),
                    "{}",
                    ui.library.status.text()
                );
            }
            ui.library.selection.select_item(1, false);
            let dialog = crate::export_dialog(&ui).expect("the window for the 2 selected");
            assert!(
                dialog.title().is_some_and(|t| t.contains('2')),
                "{:?}",
                dialog.title()
            );
            dialog.close();
            ui.library.selection.unselect_all();
        };
        grid_holds();
        assert!(enabled("open") && enabled("about"));
        // Ctrl+Z in the Library: nothing to undo, and nothing runs
        assert!(
            !ui.library
                .handle_key(gdk::Key::z, gdk::ModifierType::CONTROL_MASK)
        );
        if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
            wait("a window with a size", Duration::from_secs(30), || {
                ui.window.width() > 0 && ui.window.height() > 0
            });
            settle(1500);
            picture(&ui.window, &png);
        }
        // a double click: the photo opens in Revelar
        ui.library.open_at(0);
        assert!(!crate::in_library(&ui));
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.is_some()
        });
        for name in crate::DEVELOP_ACTIONS {
            assert!(enabled(name), "{name} is off in Revelar");
        }
        wait("the picture", Duration::from_secs(60), || {
            ui.stack.visible_child_name().as_deref() == Some("foto")
        });
        settle(1500);
        if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
            picture(
                &ui.window,
                &std::ffi::OsString::from(format!(
                    "{}-revelar.png",
                    png.to_string_lossy().trim_end_matches(".png")
                )),
            );
        }
        // G: back to the grid; the Library's keys work again and a Revelar key (Y) does nothing there
        crate::show_view(&ui, true);
        assert!(crate::in_library(&ui) && ui.view_buttons[0].is_active());
        // the same with a photo open behind the grid
        grid_holds();
        // the toggle buttons
        ui.view_buttons[1].set_active(true);
        assert!(!crate::in_library(&ui) && enabled("undo"));
        ui.view_buttons[0].set_active(true);
        assert!(crate::in_library(&ui));
        println!(
            "PROOF the window flow holds: Library first, a double click opens Revelar, the buttons and G switch, Revelar's actions are off in the grid and Exportar is of the photos selected there"
        );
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
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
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
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 8
        });
        let lanes = || {
            (
                ui.compare.on_lane(0).unwrap().path,
                ui.compare.on_lane(1).unwrap().path,
            )
        };

        // Shift+C on photos 1, 2, 3 and 5: the first two side by side
        select(&[1, 2, 3, 5]);
        assert_eq!(
            crate::on_key(&ui, gdk::Key::C, gdk::ModifierType::SHIFT_MASK),
            glib::Propagation::Stop
        );
        assert!(crate::in_compare(&ui) && !crate::in_cull(&ui));
        assert_eq!(lanes(), (photo(1), photo(2)));
        wait("the two pictures", Duration::from_secs(60), || {
            ui.compare.fitted_ready()
        });
        key(gdk::Key::Right);
        key(gdk::Key::Right);
        key(gdk::Key::Right);
        assert_eq!(lanes(), (photo(1), photo(5)), "the candidate stops at the last");
        key(gdk::Key::s);
        assert_eq!(lanes(), (photo(5), photo(1)));
        key(gdk::Key::Right);
        assert_eq!(
            lanes(),
            (photo(5), photo(2)),
            "the candidate steps over the chosen"
        );
        // Z: 100% on the focused photo (2400 wide), and the other (4800 wide) at half that scale
        key(gdk::Key::z);
        wait("the whole pictures", Duration::from_secs(60), || {
            ui.compare.whole_ready()
        });
        wait("the zoom", Duration::from_secs(10), || {
            ui.compare.zoom_of(0).is_some()
        });
        let (a, b) = (ui.compare.zoom_of(0).unwrap(), ui.compare.zoom_of(1).unwrap());
        println!("PROOF zoom on both: {:?} and {:?}", a, b);
        assert!(
            (a.scale - 2.0 * b.scale).abs() < 1e-4,
            "the same field of view on two sizes"
        );
        assert!(
            (a.centre.0 / 2400.0 - b.centre.0 / 4800.0).abs() < 1e-4,
            "the same point"
        );
        key(gdk::Key::z);
        assert!(
            ui.compare.zoom_of(0).is_none() && ui.compare.zoom_of(1).is_none(),
            "Z again fits both"
        );
        // a mark goes to the focused photo and nothing moves
        key(gdk::Key::p);
        assert_eq!(marks_of(5).flag, Flag::Picked);
        assert_eq!(lanes(), (photo(5), photo(2)));
        if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
            settle(1500);
            picture(
                &ui.window,
                &std::ffi::OsString::from(format!(
                    "{}-compare.png",
                    png.to_string_lossy().trim_end_matches(".png")
                )),
            );
        }
        assert_eq!(
            key(gdk::Key::c),
            glib::Propagation::Proceed,
            "plain C is not the Compare's"
        );
        assert_eq!(
            crate::on_key(&ui, gdk::Key::C, gdk::ModifierType::SHIFT_MASK),
            glib::Propagation::Stop
        );
        assert!(crate::in_library(&ui));
        wait("the chosen photo selected", Duration::from_secs(60), || {
            ui.library.selected_paths() == [photo(5)]
        });

        // the Survey of 1 to 5
        select(&[1, 2, 3, 4, 5]);
        key(gdk::Key::n);
        assert!(crate::in_survey(&ui));
        assert_eq!(ui.survey.place(), Some((0, 5)));
        wait("the pictures", Duration::from_secs(60), || {
            ui.survey.pictures_ready()
        });
        println!(
            "PROOF the mosaic of 5 is {:?} columns and rows",
            ui.survey.grid_size()
        );
        key(gdk::Key::Right);
        key(gdk::Key::x);
        assert_eq!(marks_of(2).flag, Flag::Rejected);
        assert_eq!(
            ui.survey.place(),
            Some((1, 5)),
            "marking does not move the focus, and the rejected stays"
        );
        if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
            settle(1500);
            picture(
                &ui.window,
                &std::ffi::OsString::from(format!(
                    "{}-survey.png",
                    png.to_string_lossy().trim_end_matches(".png")
                )),
            );
        }
        key(gdk::Key::Right);
        key(gdk::Key::Delete);
        assert_eq!(ui.survey.place(), Some((2, 4)));
        key(gdk::Key::BackSpace);
        assert_eq!(ui.survey.place(), Some((2, 3)));
        key(gdk::Key::_4);
        assert_eq!(marks_of(5).stars, 4);
        assert!(
            photo(3).exists() && photo(4).exists(),
            "taking out deletes nothing"
        );
        key(gdk::Key::n);
        assert!(crate::in_library(&ui));
        // the rejected 2 is hidden again by the grid's filter, so the selection is 1 and 5
        wait("the selection", Duration::from_secs(60), || {
            ui.library.selected_paths() == [photo(1), photo(5)]
        });
        // one selected: the Survey does not open and the grid says why
        select(&[1]);
        key(gdk::Key::n);
        assert!(crate::in_library(&ui) && !crate::in_survey(&ui));
        let said = ui.library.status.text();
        assert!(
            said.contains("duas ou mais") || said.contains("two or more"),
            "{said}"
        );
        println!(
            "PROOF the Compare and the Survey hold: candidate, swap, zoom of two sizes, marks, taking out, selection back"
        );
        close(&ui);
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
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let photo = |i: usize| root.join(format!("cull-{i:02}.jpg"));
        let edits_of = |i: usize| {
            EditsFile::new(&photo(i), &data_dir())
                .load()
                .unwrap()
                .unwrap_or_default()
        };
        let both = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK;
        let shot = |window: &gtk::Window, name: &str| {
            if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
                wait("a window with a size", Duration::from_secs(30), || {
                    window.width() > 0 && window.height() > 0
                });
                settle(1500);
                picture(
                    window,
                    &std::ffi::OsString::from(format!(
                        "{}-{name}.png",
                        png.to_string_lossy().trim_end_matches(".png")
                    )),
                );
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
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 6
        });
        EditsFile::new(&photo(0), &data_dir())
            .save(&revela_ajustes::Edits {
                exposure: 0.5,
                temperature: 0.3,
                saturation: 0.2,
                ..Default::default()
            })
            .unwrap();

        // the shortcuts collide with no key of the window: they go on to the accelerators
        assert_eq!(crate::on_key(&ui, gdk::Key::C, both), glib::Propagation::Proceed);
        assert_eq!(crate::on_key(&ui, gdk::Key::V, both), glib::Propagation::Proceed);
        // nothing copied yet: a short notice
        select(&[1]);
        act("paste-edits");
        assert!(
            ui.library.status.text().contains("Ctrl+Shift+C"),
            "{}",
            ui.library.status.text()
        );
        // Ctrl+Shift+C with two photos selected asks for one
        select(&[0, 1]);
        act("copy-edits");
        assert!(
            ui.library.status.text().contains("uma só"),
            "{}",
            ui.library.status.text()
        );
        // the list of sections, with the colour left out
        select(&[0]);
        let edits = source(&ui);
        let list = asked(&ui, crate::copy::copy_dialog);
        list.present();
        shot(&list, "copiar");
        list.close();
        let sections: Vec<Section> = Section::ALL
            .into_iter()
            .filter(|s| s.ticked_at_first() && *s != Section::Colour)
            .collect();
        crate::copy::copy(&ui, edits, sections);

        // paste into three photos; the notice says so, and "Desfazer" gives them back
        select(&[1, 2, 3]);
        act("paste-edits");
        written(&ui);
        assert!(
            ui.bar.is_visible() && ui.bar_text.text().contains('3'),
            "{}",
            ui.bar_text.text()
        );
        for i in 1..=3 {
            let e = edits_of(i);
            assert_eq!(
                (e.exposure, e.temperature),
                (0.5, 0.0),
                "photo {i}: the light came, the colour was left out"
            );
        }
        assert_eq!(edits_of(4), revela_ajustes::Edits::default());
        shot(&ui.window.clone().upcast(), "aviso");
        undo_batch(&ui);
        assert!(!ui.bar.is_visible());
        for i in 1..=4 {
            assert_eq!(
                edits_of(i),
                revela_ajustes::Edits::default(),
                "photo {i} is back as it was"
            );
        }

        // a preset from photo 0, with the colour this time
        select(&[0]);
        let before = ui.presets.borrow().len();
        let edits = source(&ui);
        let ask = asked(&ui, crate::copy::save_preset_dialog);
        ask.present();
        shot(&ask, "predefinicao");
        ask.close();
        crate::copy::save_preset(&ui, "Quente de teste", &edits, &[Section::Light, Section::Colour]);
        assert_eq!(ui.presets.borrow().len(), before + 1);
        assert_eq!(ui.looks.preset_count(), before + 1);
        // applied to photo 4 in Revelar, one step that Ctrl+Z undoes
        crate::open_photo(&ui, photo(4));
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.is_some()
        });
        wait("the picture", Duration::from_secs(60), || {
            ui.stack.visible_child_name().as_deref() == Some("foto")
        });
        let at = ui
            .presets
            .borrow()
            .iter()
            .position(|(_, p)| p.name == "Quente de teste")
            .unwrap();
        crate::copy::apply_preset(&ui, at);
        let now = ui.state.borrow().history.current().clone();
        assert_eq!(
            (now.exposure, now.temperature, now.saturation),
            (0.5, 0.3, 0.2),
            "the preset's sections, exact (saturation is in Colour)"
        );
        crate::step(&ui, true);
        assert_eq!(
            *ui.state.borrow().history.current(),
            revela_ajustes::Edits::default()
        );
        crate::copy::apply_preset(&ui, at);
        // the closed dialogs left the keyboard focus on a bar button, and "Minhas predefinições" is at the end of the column
        gtk::prelude::GtkWindowExt::set_focus(&ui.window, None::<&gtk::Widget>);
        let column = ui.looks.root.vadjustment();
        wait("the column laid out", Duration::from_secs(30), || {
            column.upper() > column.page_size()
        });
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
        assert!(
            ui.presets
                .borrow()
                .iter()
                .any(|(f, p)| *f == file && p.name == "Outro nome")
        );
        assert_eq!(ui.presets.borrow().len(), before + 1);
        crate::copy::delete(&ui, &file);
        assert!(!file.exists());
        assert_eq!(ui.presets.borrow().len(), before);
        println!("PROOF copy, paste, undo of a batch, and the presets hold");
        close(&ui);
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
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let photo = |i: usize| root.join(format!("cull-{i:02}.jpg"));
        let name = |n: &str| {
            std::ffi::OsString::from(format!(
                "{}-{n}.png",
                std::env::var("REVELA_PROBE_PNG_WINDOW")
                    .unwrap_or_default()
                    .trim_end_matches(".png")
            ))
        };
        let shot = |window: &gtk::Window, n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                wait("a window with a size", Duration::from_secs(30), || {
                    window.width() > 0 && window.height() > 0
                });
                settle(1500);
                picture(window, &name(n));
            }
        };
        let act = |n: &str| gio::prelude::ActionGroupExt::activate_action(&ui.window, n, None);
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 20
        });
        // one photo is brighter by its own edits
        EditsFile::new(&photo(0), &data_dir())
            .save(&revela_ajustes::Edits {
                exposure: 1.0,
                ..Default::default()
            })
            .unwrap();
        let mean = |p: &Path| {
            let img = image::open(p).unwrap().into_rgb8();
            img.pixels()
                .map(|p| p[0] as u64 + p[1] as u64 + p[2] as u64)
                .sum::<u64>() as f64
                / (img.width() * img.height() * 3) as f64
        };

        // one photo or none: a line, no window; twenty: the window
        ui.library.selection.unselect_all();
        ui.library.selection.select_item(0, false);
        act("export");
        assert!(
            ui.library.status.text().contains("duas ou mais"),
            "{}",
            ui.library.status.text()
        );
        ui.library.selection.select_all();
        let dialog = crate::export_dialog(&ui).expect("the window for 20 photos");
        assert!(
            dialog.title().is_some_and(|t| t.contains("20")),
            "{:?}",
            dialog.title()
        );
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
        crate::batch_export::start(
            &ui,
            crate::export::Batch {
                photos: photos.clone(),
                dir: out.clone(),
                format: crate::export::Format::Jpeg(90),
                keep_gps: false,
                color: None,
            },
            None,
        );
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
        println!(
            "PROOF 20 photos exported in {:?}; the bar said {} things ({:?} ...); {} ticks, longest gap {:?}",
            started.elapsed(),
            seen.len(),
            seen.first(),
            ticks.get(),
            longest.get()
        );
        assert!(
            ticks.get() > 3 && longest.get() < Duration::from_secs(1),
            "the window answered: {} ticks, longest gap {:?}",
            ticks.get(),
            longest.get()
        );
        assert!(ui.bar_text.text().contains("20"), "{}", ui.bar_text.text());
        assert!(ui.export_bar.widgets()[2].is_visible(), "Abrir pasta");
        shot(&ui.window.clone().upcast(), "aviso");
        let names: Vec<String> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 20, "{names:?}");
        assert!(names.iter().all(|n| n.ends_with("-revela.jpg")));
        assert!(
            mean(&out.join("cull-00-revela.jpg")) > mean(&photo(0)) + 10.0,
            "the edits of photo 0 came with it"
        );
        println!("PROOF 20 files named -revela, photo 0 with its own edits");

        // again to the same folder: nothing is overwritten, the names go on
        crate::batch_export::start(
            &ui,
            crate::export::Batch {
                photos: photos.clone(),
                dir: out.clone(),
                format: crate::export::Format::Jpeg(90),
                keep_gps: false,
                color: None,
            },
            Some(1080),
        );
        wait("the second export", Duration::from_secs(120), || {
            !ui.export_bar.running()
        });
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 40);
        assert!(out.join("cull-05-revela-2.jpg").exists());

        // cancelled in the middle: whole files only
        let half = root.join("cancelada");
        std::fs::create_dir_all(&half).unwrap();
        crate::batch_export::start(
            &ui,
            crate::export::Batch {
                photos,
                dir: half.clone(),
                format: crate::export::Format::Png { sixteen: true },
                keep_gps: false,
                color: None,
            },
            None,
        );
        wait("the second photo", Duration::from_secs(60), || {
            ui.bar_text.text().contains("2 de 20") || !ui.export_bar.running()
        });
        ui.export_bar.widgets()[1]
            .downcast_ref::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        wait("the end of the cancelled export", Duration::from_secs(60), || {
            !ui.export_bar.running()
        });
        let files: Vec<PathBuf> = std::fs::read_dir(&half)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert!(!files.is_empty() && files.len() < 20, "{} files", files.len());
        for f in &files {
            assert!(f.extension().is_some_and(|e| e == "png"), "{f:?}");
            image::open(f).unwrap();
        }
        assert!(ui.bar_text.text().contains("cancelada"), "{}", ui.bar_text.text());
        timer.remove();
        println!("PROOF cancelled in the middle: {} whole files left", files.len());
        close(&ui);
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
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| {
            std::ffi::OsString::from(format!(
                "{}-{n}.png",
                std::env::var("REVELA_PROBE_PNG_WINDOW")
                    .unwrap_or_default()
                    .trim_end_matches(".png")
            ))
        };
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || {
                    window.width() > 0 && window.height() > 0
                });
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
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.is_some()
        });
        wait("the picture", Duration::from_secs(60), || {
            ui.stack.visible_child_name().as_deref() == Some("foto")
        });
        assert!(ui.left.is_visible() && ui.right.is_visible() && !ui.simple.root.is_visible());
        // what only the Pro shows: a curve and a crop
        let mut e = now();
        e.curves.all = revela_ajustes::Curve(vec![[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]);
        e.crop = revela_ajustes::Crop {
            rect: [0.1, 0.1, 0.8, 0.8],
            ..e.crop
        };
        crate::changed(&ui, e);
        crate::settle(&ui);

        // Simple: no columns, a family, a look, and the bars
        crate::set_mode(&ui, Mode::Simple);
        assert!(!ui.left.is_visible() && !ui.right.is_visible() && ui.simple.root.is_visible());
        assert_eq!(
            crate::simple::load_mode(&crate::mode_file()),
            Mode::Simple,
            "the mode is remembered"
        );
        assert!(!ui.simple.looks_shown());
        let look = revela_ajustes::looks()
            .iter()
            .find(|l| l.family == "quente")
            .unwrap()
            .id
            .clone();
        ui.simple.open_family("quente");
        assert!(ui.simple.looks_shown());
        ui.simple.click_look(&look);
        assert_eq!(now().look.as_ref().map(|l| l.id.clone()), Some(look.clone()));
        for (n, v) in [(0, 0.6), (1, 0.4), (2, 0.2), (3, 0.3), (4, 0.1)] {
            bar(n).set_value(v);
        }
        crate::settle(&ui);
        let e = now();
        assert!(
            near(e.look.as_ref().unwrap().intensity, 0.6)
                && near(e.exposure, 0.4)
                && near(e.contrast, 0.2)
                && near(e.temperature, 0.3)
                && near(e.saturation, 0.1)
        );
        shot("simples-familia");

        // back to the Pro: every edit as it was, and the Pro's bars show them
        let before = now();
        crate::set_mode(&ui, Mode::Pro);
        assert_eq!(now(), before);
        assert!(!before.curves.is_identity() && !before.crop.is_identity());
        assert!(ui.left.is_visible() && ui.right.is_visible() && !ui.simple.root.is_visible());
        assert!(
            near(ui.sliders[1].scale.value() as f32, 0.4),
            "the Pro's Exposure shows the Simple's Light"
        );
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
        println!(
            "PROOF the Simple mode holds: columns off, family and look, four bars, nothing lost between the modes, the history shared, the crop back at the Pro"
        );
        close(&ui);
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
            let v = if x < 120 {
                0
            } else if x >= 360 {
                255
            } else {
                ((x - 120) * 255 / 240) as u8
            };
            image::Rgb([v, v, v])
        })
        .save(root.join("clip-00.png"))
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| {
            std::ffi::OsString::from(format!(
                "{}-{n}.png",
                std::env::var("REVELA_PROBE_PNG_WINDOW")
                    .unwrap_or_default()
                    .trim_end_matches(".png")
            ))
        };
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || {
                    window.width() > 0 && window.height() > 0
                });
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
            let tex = ui
                .picture
                .paintable()
                .and_downcast::<gdk::Texture>()
                .expect("a picture");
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
        assert!(
            ids.contains(&"action:open".to_owned())
                && !ids.contains(&"action:export".to_owned())
                && !ids
                    .iter()
                    .any(|i| i.starts_with("look:") || i.starts_with("panel:")),
            "{ids:?}"
        );

        crate::open_photo(&ui, root.join("clip-00.png"));
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.is_some()
        });
        wait("the picture", Duration::from_secs(60), || {
            ui.stack.visible_child_name().as_deref() == Some("foto")
        });
        // everything that is not black is brought to white by the exposure, so the ends are certain
        let mut e = now();
        e.exposure = 2.0;
        crate::changed(&ui, e);
        crate::settle(&ui);
        wait("the ends of the scale", Duration::from_secs(60), || {
            ui.scopes.lit() == (true, true)
        });
        wait("the picture with the edit", Duration::from_secs(60), || {
            right() == [255, 255, 255]
        });
        assert_eq!(left(), [0, 0, 0]);

        // J: red on the blown, blue on the crushed, on the screen only
        assert_eq!(key(gdk::Key::j), glib::Propagation::Stop);
        assert_eq!(
            ui.scopes.clip(),
            Clip {
                blacks: true,
                whites: true
            }
        );
        wait("the warning on the picture", Duration::from_secs(60), || {
            left() == [0, 80, 255] && right() == [255, 0, 0]
        });
        assert_eq!(now().exposure, 2.0, "the edits are the same");
        shot("clipping");
        key(gdk::Key::j);
        wait("the warning off", Duration::from_secs(60), || {
            left() == [0, 0, 0] && right() == [255, 255, 255]
        });
        // the split view and the original carry it too: the original has no blown right half
        ui.scopes.flip(false);
        wait("only the blown half", Duration::from_secs(60), || {
            left() == [0, 0, 0] && right() == [255, 0, 0]
        });
        assert_eq!(
            ui.scopes.clip(),
            Clip {
                blacks: false,
                whites: true
            }
        );
        key(gdk::Key::y);
        wait("the split view with the warning", Duration::from_secs(60), || {
            right() == [255, 0, 0]
        });
        key(gdk::Key::y);
        key(gdk::Key::j);
        assert_eq!(
            ui.scopes.clip(),
            Clip::default(),
            "J turns both off when one is on"
        );
        wait("the warning off again", Duration::from_secs(60), || {
            right() == [255, 255, 255]
        });
        println!(
            "PROOF J paints the blown red and the crushed blue on the picture shown, only there; the triangles lit by the photo flip the halves"
        );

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
        assert_eq!(
            crate::scopes::load_mode(&config),
            (Scope::Histogram, Scope::Rgb),
            "the view is kept for the next time"
        );
        key(gdk::Key::w);
        assert_eq!(ui.scopes.mode(), Scope::Rgb, "W comes back to the view last used");
        println!("PROOF W swaps the histogram for the waveform, Light and RGB, and the choice is remembered");

        // Ctrl+K: "satur" leads to the Colour section, even from the Simple mode
        let target = |section: &str, name: &str| {
            ui.targets
                .iter()
                .find(|t| t.section == gettext(section) && t.name == gettext(name))
                .unwrap_or_else(|| panic!("{section}/{name}"))
        };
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
        wait("the section open", Duration::from_secs(10), || {
            colour.is_expanded()
        });
        assert_eq!(
            crate::palette::load_recents(&glib::user_config_dir().join("revela").join("recentes.toml"))
                .first(),
            Some(&saturation)
        );
        // without accents, by a piece of a word; the last used leads
        act("palette");
        ui.palette.set_query("saturacao");
        // the control, then the sections that hold a saturation among their words
        assert_eq!(ui.palette.ids()[0], saturation, "{:?}", ui.palette.names());
        let holders = [gettext("Cor"), "HSL".to_owned(), gettext("Máscaras")];
        assert!(
            ui.palette
                .names()
                .iter()
                .all(|n| crate::palette::fold(n).contains("satur") || holders.contains(n)),
            "{:?}",
            ui.palette.names()
        );
        ui.palette.set_query("exp");
        let names = ui.palette.names();
        assert!(
            names.contains(&"Exposição".to_owned()) && names.contains(&"Exportar".to_owned()),
            "{names:?}"
        );
        ui.palette.close();
        // a look, by its name
        let look = &revela_ajustes::looks()[0];
        act("palette");
        ui.palette.set_query(&gettext(&look.name));
        assert_eq!(
            ui.palette.ids()[0],
            format!("look:{}", look.id),
            "{:?}",
            ui.palette.names()
        );
        ui.palette.activate();
        assert_eq!(now().look.as_ref().map(|l| l.id.clone()), Some(look.id.clone()));
        // Simple mode: a section of the panel takes the window to the Pro
        crate::set_mode(&ui, crate::simple::Mode::Simple);
        act("palette");
        ui.palette.set_query("curva");
        assert_eq!(
            ui.palette.ids()[0],
            format!("panel:{}", target("Curva", "Curva").id)
        );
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
        assert!(
            !ids.iter()
                .any(|i| i.starts_with("look:") || i.starts_with("panel:") || i == "action:clipping"),
            "{ids:?}"
        );
        crate::show_view(&ui, false);
        println!(
            "PROOF Ctrl+K finds without accents and by pieces, goes to a section, a look and the Pro; the last used leads; the Library offers none of the photo's"
        );
        ui.scopes.set_mode(before.1);
        ui.scopes.set_mode(before.0);
        close(&ui);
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
            lines.push((
                turn((xb, 560.0)),
                turn((w as f32 / 2.0 + (xb - w as f32 / 2.0) * 0.75, 40.0)),
            ));
        }
        for j in 0..4 {
            let y = 150.0 + j as f32 * 110.0;
            let k = 1.0 - 0.25 * (560.0 - y) / 520.0;
            lines.push((
                turn((w as f32 / 2.0 - 375.0 * k, y)),
                turn((w as f32 / 2.0 + 375.0 * k, y)),
            ));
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
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| {
            std::ffi::OsString::from(format!(
                "{}-{n}.png",
                std::env::var("REVELA_PROBE_PNG_WINDOW")
                    .unwrap_or_default()
                    .trim_end_matches(".png")
            ))
        };
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || {
                    window.width() > 0 && window.height() > 0
                });
                settle(1500);
                picture(&window, &name(n));
            }
        };
        let no = gdk::ModifierType::empty();
        let now = || ui.state.borrow().history.current().clone();
        let cropping = || {
            ui.state
                .borrow()
                .cropping
                .as_ref()
                .map(|c| c.crop)
                .expect("the crop tool is open")
        };
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("building-00.png"));
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.is_some()
        });
        wait("the picture", Duration::from_secs(60), || {
            ui.stack.visible_child_name().as_deref() == Some("foto")
        });

        // the crop tool, then Auto Vertical: the tilt and the vertical bar are filled, the horizontal one is not
        crate::begin_crop(&ui);
        assert!(ui.state.borrow().cropping.is_some());
        assert_eq!(cropping().vertical, 0.0);
        crate::auto_perspective(&ui, Perspective::Vertical);
        let auto = cropping();
        assert!(
            auto.angle.abs() > 1.0 && auto.vertical.abs() > 0.05 && auto.horizontal == 0.0,
            "{auto:?}"
        );
        assert!(
            (ui.crop.bars[0].0.value() as f32 - auto.vertical).abs() < 0.011,
            "the bar shows what was found"
        );
        wait("the picture after the Auto", Duration::from_secs(60), || {
            ui.picture.paintable().is_some()
        });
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
        assert!(
            guided.vertical.abs() > 0.05 && guided.guide_count == 2,
            "{guided:?}"
        );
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
        assert_ne!(
            now().crop,
            before.crop,
            "the Auto outside the crop tool is a step of its own"
        );
        let kept = now();
        let mut e = now();
        e.lens.distortion = -0.4;
        e.lens.vignette = 0.5;
        crate::changed(&ui, e);
        crate::settle(&ui);
        assert_eq!((now().lens.distortion, now().lens.vignette), (-0.4, 0.5));
        let section = ui
            .targets
            .iter()
            .find(|t| t.section == gettext("Lente") && t.name == gettext("Lente"))
            .expect("the Lens section")
            .expander
            .clone();
        section.set_expanded(false);
        gio::prelude::ActionGroupExt::activate_action(&ui.window, "palette", None);
        ui.palette.set_query("lente");
        ui.palette.activate();
        wait("the Lens section open", Duration::from_secs(10), || {
            section.is_expanded()
        });
        assert!(
            !ui.lens.camera.is_sensitive() && ui.lens.hint.is_visible(),
            "a PNG carries no calibration: the switch is off and says why"
        );
        shot("lente");
        // Ctrl+Z (the same step the key does) takes the Lens edits back, one at a time
        crate::step(&ui, true);
        assert_eq!(now().lens, kept.lens);
        assert_eq!(now().crop, kept.crop);
        crate::step(&ui, true);
        assert_eq!(now().crop, before.crop, "and then the Auto");
        println!(
            "PROOF the Auto Vertical fills the bars, two guide lines stand the uprights up, Delete takes one away, the Lens section's edits and the Auto undo one step at a time"
        );
        close(&ui);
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
        // as with a card: with none the Subject mask is off
        crate::PRETENDED.set(Some(false));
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
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| {
            std::ffi::OsString::from(format!(
                "{}-{n}.png",
                std::env::var("REVELA_PROBE_PNG_WINDOW")
                    .unwrap_or_default()
                    .trim_end_matches(".png")
            ))
        };
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || {
                    window.width() > 0 && window.height() > 0
                });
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
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.is_some()
        });
        wait("the picture", Duration::from_secs(60), || {
            ui.stack.visible_child_name().as_deref() == Some("foto")
        });
        assert!(now().masks.is_empty() && !ui.masks.section.is_expanded());

        // the bar of the chosen mask that writes an adjustment: found by what it does to a probe
        let bar = |write: fn(&Mask) -> f32| {
            ui.sliders
                .iter()
                .position(|s| {
                    let mut probe = revela_ajustes::Edits {
                        masks: vec![Mask::default()],
                        ..Default::default()
                    };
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
        assert!(
            ui.masks.section.is_expanded() && ui.masks.overlay(true) == Some(0),
            "the section opens and the red is on the chosen mask"
        );
        let exposure = bar(|m| m.adjust.exposure);
        drag_bar(exposure, -1.0);
        assert_eq!(now().masks[0].adjust.exposure, -1.0);
        // the ellipse, its Exposição and a range of colour from the door
        masks_tool::add(&ui, Kind::Radial);
        assert_eq!(names(), ["Gradiente 1", "Radial 1"]);
        assert_eq!(
            now().masks[0].adjust.exposure,
            -1.0,
            "the other mask is not touched"
        );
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
            strokes.push(Stroke {
                size: 0.12,
                points: vec![[0.68, 0.7], [0.75, 0.72], [0.82, 0.7]],
                ..Default::default()
            });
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
        assert!(
            (ui.masks.brush.get().size - small).abs() < 1e-5,
            ", makes it smaller too"
        );

        // hide, rename, delete: a step each, and Ctrl+Z takes each back
        masks_tool::set_visible(&ui, 0, false);
        assert!(!now().masks[0].visible);
        crate::step(&ui, true);
        assert!(now().masks[0].visible, "the eye is a step");
        masks_tool::rename(&ui, 2, "Porta");
        assert_eq!(names()[2], "Porta");
        crate::step(&ui, true);
        assert_eq!(names()[2], "Pincel 1");
        crate::masks_tool::remove(&ui, 0);
        assert_eq!(names(), ["Radial 1", "Pincel 1"]);
        assert_eq!(
            ui.masks.selected.get(),
            Some(1),
            "the choice follows the mask it was on"
        );
        crate::step(&ui, true);
        assert_eq!(names(), ["Gradiente 1", "Radial 1", "Pincel 1"]);
        assert!(
            !now().masks[2].adjust.saturation.is_nan() && now().masks[2].adjust.saturation == -1.0,
            "and the mask comes back whole"
        );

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
        assert!(
            ui.masks
                .add_buttons()
                .iter()
                .all(|b| !b.is_sensitive() && b.tooltip_text().is_some_and(|t| t.contains("16")))
        );
        println!(
            "PROOF the three kinds are made with their names and bars, the picker narrows the ellipse to the door, the brush keys change the size by their meaning, hide, rename and delete are one step each, and the 17th is refused"
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What the flows of a mask the program finds need to know of its kind.
    #[derive(Clone, Copy)]
    struct Wanted {
        of: revela_ajustes::Found,
        /// Its button among those that make masks.
        button: usize,
        name: &'static str,
        /// What the notices call it.
        said: &'static str,
        /// A point of [`scene`] in the mask and one out of it.
        inside: [f32; 2],
        outside: [f32; 2],
    }
    const SKY: Wanted = Wanted {
        of: revela_ajustes::Found::Sky,
        button: 3,
        name: "Céu",
        said: "céu",
        inside: [0.5, 0.1],
        outside: [0.5, 0.95],
    };
    const PERSON: Wanted = Wanted {
        of: revela_ajustes::Found::Person,
        button: 4,
        name: "Pessoa",
        said: "pessoa",
        inside: [0.25, 0.48],
        outside: [0.5, 0.95],
    };

    const SUBJECT: Wanted = Wanted {
        of: revela_ajustes::Found::Subject,
        button: 5,
        name: "Assunto",
        said: "encontradas pelo Revela",
        inside: [0.25, 0.48],
        outside: [0.75, 0.5],
    };

    /// The kind the flows that serve all are run for: the sky, or what `REVELA_PROBE_KIND` says (`person`, `subject`).
    fn wanted() -> Wanted {
        match std::env::var("REVELA_PROBE_KIND").as_deref() {
            Ok("person") => PERSON,
            Ok("subject") => SUBJECT,
            _ => SKY,
        }
    }

    /// A drawn person from the chest up, 1200 wide and 1500 high: the colour at a point, none around them.
    fn person(x: f32, y: f32) -> Option<[u8; 3]> {
        let round =
            |cx: f32, cy: f32, rx: f32, ry: f32| ((x - cx) / rx).powi(2) + ((y - cy) / ry).powi(2) < 1.0;
        let eye = |rx, ry| round(510.0, 580.0, rx, ry) || round(690.0, 580.0, rx, ry);
        Some(match () {
            () if eye(18.0, 18.0) => [50, 35, 25],
            () if eye(38.0, 20.0) => [250, 250, 250],
            () if round(600.0, 780.0, 70.0, 20.0) => [180, 80, 80],
            () if y < 560.0 && round(600.0, 560.0, 240.0, 300.0) => [60, 40, 30],
            () if round(600.0, 600.0, 220.0, 300.0) => [222, 178, 148],
            () if (x - 600.0).abs() < 80.0 && (800.0..1050.0).contains(&y) => [205, 160, 130],
            () if round(600.0, 1500.0, 400.0, 500.0) => [40, 60, 110],
            () => return None,
        })
    }

    /// A clear sky, paler near the horizon, over a dark field with furrows; and a person at the left, or nobody.
    fn scene(w: u32, h: u32, somebody: bool) -> image::RgbImage {
        image::RgbImage::from_fn(w, h, |x, y| {
            let (x, y) = (x as f32 * 600.0 / w as f32, y as f32 * 400.0 / h as f32);
            if let Some(colour) = person((x - 150.0) * 3.6 + 600.0, y * 3.6 + 60.0).filter(|_| somebody) {
                return image::Rgb(colour);
            }
            let horizon = 230.0 + 12.0 * (x / 60.0).sin();
            let t = y / horizon;
            let furrow = 14.0 * (y * y / 260.0 + x / 9.0).sin();
            if t < 1.0 {
                image::Rgb([
                    (70.0 + 120.0 * t) as u8,
                    (130.0 + 85.0 * t) as u8,
                    (215.0 + 25.0 * t) as u8,
                ])
            } else {
                image::Rgb([
                    (74.0 + furrow) as u8,
                    (88.0 + furrow) as u8,
                    (42.0 + furrow / 2.0) as u8,
                ])
            }
        })
    }

    /// The scene a mask of the kind is looked for in. Of a person in a field the network may take the field too, so the
    /// subject is the same person before a plain wall.
    fn scene_for(k: Wanted, w: u32, h: u32) -> image::RgbImage {
        if k.of != revela_ajustes::Found::Subject {
            return scene(w, h, true);
        }
        let mut out = wall(w, h);
        for (x, y, px) in out.enumerate_pixels_mut() {
            let (x, y) = (x as f32 * 600.0 / w as f32, y as f32 * 400.0 / h as f32);
            if let Some(colour) = person((x - 150.0) * 3.6 + 600.0, y * 3.6 + 60.0) {
                *px = image::Rgb(colour);
            }
        }
        out
    }

    /// A plain wall, lighter at the top.
    fn wall(w: u32, h: u32) -> image::RgbImage {
        image::RgbImage::from_fn(w, h, |_, y| {
            let v = 205.0 - 40.0 * y as f32 / h as f32;
            image::Rgb([v as u8, (v * 0.97) as u8, (v * 0.9) as u8])
        })
    }

    fn menu_button(at: &gtk::Widget) -> Option<gtk::MenuButton> {
        at.clone().downcast().ok().or_else(|| {
            std::iter::successors(at.first_child(), |w| w.next_sibling()).find_map(|w| menu_button(&w))
        })
    }

    fn button_named(at: &gtk::Widget, label: &str) -> Option<gtk::Button> {
        let found = at
            .downcast_ref::<gtk::Button>()
            .filter(|b| b.label().as_deref() == Some(label))
            .cloned();
        found.or_else(|| {
            std::iter::successors(at.first_child(), |c| c.next_sibling())
                .find_map(|c| button_named(&c, label))
        })
    }

    /// True, and said for the script, when `k` is a subject and Vulkan draws by the processor: none is looked for there, and
    /// [`the_subject_without_a_card_flow`] is the proof of that.
    fn not_looked_for_here(ui: &crate::Ui, k: Wanted) -> bool {
        let not =
            k.of == revela_ajustes::Found::Subject && crate::drawn_by_processor(&ui.state.borrow().worker);
        if not {
            println!("SKIPPED: a subject is looked for with a card only");
        }
        not
    }

    /// The subject's mask turned on, as the person's choice of another day.
    fn turned_on(k: Wanted) {
        if k.of == revela_ajustes::Found::Subject {
            crate::found::save_choice(&crate::found::choice_file(), true).unwrap();
        }
    }

    /// Presses the button of a mask and waits until its network is at work on the card.
    fn begin_search(ui: &Rc<crate::Ui>, button: &gtk::Button) {
        crate::found::ASKED.store(false, Ordering::Relaxed);
        button.emit_clicked();
        wait("the network to be asked", Duration::from_secs(60), || {
            crate::found::ASKED.load(Ordering::Relaxed)
        });
        assert!(ui.masks.finding.get().is_some(), "still looking");
    }

    /// Waits until no search is at work, wanted or not, however long that takes, and what they gave has reached the
    /// window. How long it took is told.
    fn end_searches() -> Duration {
        let took = wait("the searches to end", Duration::from_secs(120), || {
            crate::found::SEARCHES.load(Ordering::Relaxed) == 0
        });
        settle(200);
        // the map found is written before its mask is there, however long the disk takes
        revela_ajustes::wait_for_writes();
        settle(500);
        took
    }

    /// The window with [`scene_for`] the kind open (or the photo `REVELA_PROBE_SCENE` names), another photo beside it, and the
    /// button of the mask wanted.
    macro_rules! found_window {
        ($wanted:ident, $root:ident, $photo:ident, $ui:ident, $shot:ident, $now:ident, $names:ident, $open:ident, $maps:ident, $export:ident, $button:ident) => {
            let $root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
            make_plain(&$root, 1);
            let $photo = $root.join("scene-00.png");
            match std::env::var_os("REVELA_PROBE_SCENE") {
                Some(given) => image::open(given).unwrap().save(&$photo).unwrap(),
                None => scene_for($wanted, 3000, 2000).save(&$photo).unwrap(),
            }
            image::RgbImage::from_pixel(300, 200, image::Rgb([90, 90, 90]))
                .save($root.join("other-00.png"))
                .unwrap();
            turned_on($wanted);
            gtk::init().unwrap();
            crate::theme::start();
            crate::i18n::init();
            let app = gtk::Application::builder()
                .application_id("org.koema.Revela.Probe")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(gio::Cancellable::NONE).unwrap();
            let $ui = crate::build(&app);
            let $shot = |n: &str| {
                if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                    let window = $ui.window.clone();
                    wait("a window with a size", Duration::from_secs(30), || {
                        window.width() > 0 && window.height() > 0
                    });
                    settle(1500);
                    picture(
                        &window,
                        &std::ffi::OsString::from(format!("{name}-{n}.png")),
                    );
                }
            };
            let $now = || $ui.state.borrow().history.current().clone();
            let $names = || {
                $now()
                    .masks
                    .iter()
                    .map(|m| m.name.clone())
                    .collect::<Vec<_>>()
            };
            let $open = |name: &str| {
                crate::open_photo(&$ui, $root.join(name));
                // of the same photo opened again only this tells the end
                wait("the opening", Duration::from_secs(120), || {
                    $ui.arrived.get() == $ui.opening.get()
                });
                wait("the photo", Duration::from_secs(120), || {
                    $ui.state.borrow().photo.as_deref() == Some(&*$root.join(name))
                });
                // the same photo again is there when its history starts over
                settle(1500);
                wait("the picture", Duration::from_secs(60), || {
                    $ui.stack.visible_child_name().as_deref() == Some("foto")
                });
            };
            let $maps = || {
                let mut v: Vec<_> = std::fs::read_dir($root.join(".revela"))
                    .map(|d| {
                        d.flatten()
                            .map(|e| e.path())
                            .filter(|p| p.extension().is_some_and(|e| e == "map"))
                            .collect()
                    })
                    .unwrap_or_default();
                v.sort();
                v
            };
            let $export = |edits| {
                $ui.state
                    .borrow()
                    .worker
                    .export(edits, Some(900))
                    .recv_timeout(Duration::from_secs(120))
                    .unwrap()
                    .unwrap()
            };
            $ui.window.set_default_size(1134, 768);
            crate::set_mode(&$ui, crate::simple::Mode::Pro);
            $open("scene-00.png");
            if not_looked_for_here(&$ui, $wanted) {
                return;
            }
            let $button = $ui.masks.add_buttons()[$wanted.button].clone();
            assert!(
                $button.is_sensitive()
                    && $button.label().as_deref() == Some(&*crate::i18n::gettext($wanted.name))
            );
        };
    }

    /// The mask of the sky or of the people, from the button to the export: the search leaves the window answering, the mask
    /// has its own adjustments, is turned over, painted on, hidden, renamed, deleted and brought back, comes back with the photo, goes out in the export as it is seen, stays behind when edits are pasted, says so
    /// when its map is gone, and the search says so when the program's files are. `REVELA_PROBE_SCENE` is a
    /// photo to use in place of the drawn one (the pictures then show it).
    fn found_flow(k: Wanted) {
        use crate::masks_tool;
        use revela_ajustes::Section;
        found_window!(k, root, photo, ui, shot, now, names, open, maps, export, button);
        let light = |p: &revela_render::Exported, [x, y]: [f32; 2]| {
            p.pixels
                [(((y * p.height as f32) as u32 * p.width + (x * p.width as f32) as u32) * 4 + 1) as usize]
                as i32
        };

        // the search: said, one at a time, the window answering and the person working meanwhile
        let ticks = Rc::new(RefCell::new((Instant::now(), Duration::ZERO)));
        let t = ticks.clone();
        let timer = glib::timeout_add_local(Duration::from_millis(10), move || {
            let mut t = t.borrow_mut();
            t.1 = t.1.max(t.0.elapsed());
            t.0 = Instant::now();
            glib::ControlFlow::Continue
        });
        let started = Instant::now();
        button.emit_clicked();
        assert!(
            ui.masks.status_text.text().starts_with("Procurando "),
            "{}",
            ui.masks.status_text.text()
        );
        assert!(
            ui.masks.status.is_visible()
                && ui.masks.wheel.is_spinning()
                && !button.is_sensitive()
                && ui.masks.section.is_expanded()
        );
        shot("procurando");
        if ui.masks.finding.get().is_some() {
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    contrast: 0.2,
                    ..now()
                },
            );
        }
        wait("the mask", Duration::from_secs(120), || {
            ui.masks.finding.get().is_none()
        });
        println!(
            "PROOF {} came in {:?}; the window's longest gap was {:?}",
            k.name,
            started.elapsed(),
            ticks.borrow().1
        );
        assert!(
            ticks.borrow().1 < Duration::from_secs(1),
            "the window stopped for {:?}",
            ticks.borrow().1
        );
        timer.remove();
        assert_eq!(
            (names(), ui.masks.selected.get(), maps().len()),
            (vec![k.name.to_owned()], Some(0), 1)
        );
        assert!(
            !ui.masks.status.is_visible()
                && button.is_sensitive()
                && ui.masks.detail.is_visible()
                && !ui.masks.broken.is_visible()
        );
        let worked = now().contrast;
        crate::step(&ui, true);
        assert!(
            now().masks.is_empty() && now().contrast == worked,
            "the mask is one step, and what was done meanwhile is another"
        );
        crate::step(&ui, false);
        assert_eq!(names(), [k.name]);
        ui.masks.selected.set(Some(0));
        crate::set_sliders(&ui);
        crate::request(&ui);
        shot("achado");

        // another photo asked for in the middle of a search, and a search asked for in the middle of an opening:
        // neither lands on the photo that comes, nor on the one that was left
        let mine = now();
        button.emit_clicked();
        open("other-00.png");
        crate::open_photo(&ui, photo.clone());
        button.emit_clicked();
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.as_ref() == Some(&photo)
        });
        end_searches();
        assert_eq!(now(), mine);
        assert!(ui.masks.finding.get().is_none() && !ui.masks.status.is_visible() && button.is_sensitive());
        open("other-00.png");
        assert!(now().masks.is_empty());
        open("scene-00.png");
        ui.masks.selected.set(Some(0));
        crate::set_sliders(&ui);

        // its own adjustment: what was found darkens, the ground stays; turned over, the other way round
        let plain = export(revela_ajustes::Edits {
            masks: vec![],
            ..now()
        });
        masks_tool::commit(&ui, |e| e.masks[0].adjust.exposure = -1.5);
        let dark = export(now());
        assert!(
            light(&dark, k.inside) < light(&plain, k.inside) - 6000
                && (light(&dark, k.outside) - light(&plain, k.outside)).abs() < 700,
            "inside {} from {}, outside {} from {}",
            light(&dark, k.inside),
            light(&plain, k.inside),
            light(&dark, k.outside),
            light(&plain, k.outside)
        );
        ui.masks.invert.set_active(true);
        assert!(now().masks[0].shape.inverted());
        let turned = export(now());
        assert!(
            (light(&turned, k.inside) - light(&plain, k.inside)).abs() < 700
                && light(&turned, k.outside) < light(&plain, k.outside) - 3000
        );
        // the brush adds to what is seen: what is under it goes dark too, and the eraser gives it back
        masks_tool::start_stroke(&ui, 0, k.inside, false);
        crate::settle(&ui);
        let painted = export(now());
        assert!(
            light(&painted, k.inside) < light(&plain, k.inside) - 6000,
            "{} from {}",
            light(&painted, k.inside),
            light(&plain, k.inside)
        );
        masks_tool::start_stroke(&ui, 0, k.inside, true);
        crate::settle(&ui);
        assert!((light(&export(now()), k.inside) - light(&plain, k.inside)).abs() < 700);
        crate::step(&ui, true);
        ui.masks.invert.set_active(false);
        crate::step(&ui, true);
        assert!(now().masks[0].shape.inverted() && now().masks[0].shape.strokes().unwrap().len() == 1);

        // hidden, renamed, deleted and brought back
        masks_tool::set_visible(&ui, 0, false);
        assert_eq!(export(now()).pixels, plain.pixels);
        crate::step(&ui, true);
        masks_tool::rename(&ui, 0, "Outro nome");
        crate::masks_tool::remove(&ui, 0);
        assert!(now().masks.is_empty());
        crate::step(&ui, true);
        assert_eq!(names(), ["Outro nome"]);
        settle(500);
        assert_eq!(export(now()).pixels, painted.pixels, "and its map with it");

        // the photo opened again has it at once, with the strokes; a batch exports what the window shows
        let kept = now();
        open("other-00.png");
        assert!(ui.state.borrow().maps.is_empty() && now().masks.is_empty());
        open("scene-00.png");
        assert_eq!(now(), kept);
        assert!(ui.masks.finding.get().is_none() && ui.state.borrow().maps.len() == 1);
        assert_eq!(export(now()).pixels, painted.pixels);
        let batch = revela_render::Worker::start(|_| {}).unwrap();
        let one = crate::export::develop(&batch, &data_dir(), Some(900), &Default::default(), &photo)
            .unwrap()
            .0;
        assert_eq!(one.pixels, painted.pixels, "the batch export is the window's");
        drop(batch);

        // pasted on another photo, the mask stays and is spoken of; the rest goes
        // (through the edits: this Broadway server dies on the frame that shows the ellipse's controls here)
        let radial = revela_ajustes::Mask {
            name: "Radial 1".into(),
            ..Default::default()
        };
        masks_tool::commit(&ui, |e| e.masks.push(radial));
        crate::copy::copy(&ui, now(), vec![Section::Light, Section::Masks]);
        open("other-00.png");
        crate::copy::paste(&ui);
        assert_eq!(names(), ["Radial 1"]);
        assert!(
            ui.notice.is_visible() && ui.notice.text().contains(k.said),
            "{}",
            ui.notice.text()
        );
        println!(
            "PROOF {} is found while the window answers, is a mask like the others, comes back with the photo, is exported as seen and stays when edits are pasted",
            k.name
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_sky_flow() {
        found_flow(SKY);
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_person_flow() {
        found_flow(PERSON);
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_subject_flow() {
        found_flow(SUBJECT);
    }

    /// The subject's mask is off until the person turns it on in the menu, and then it is on in the next window too.
    /// What is said with no card for the masks, where nothing stands out, and on a card with too little memory free; a
    /// photo that has the mask keeps it when it is turned off again.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_subject_turned_on_flow() {
        found_window!(
            SKY, root, _photo, ui, shot, now, names, open, maps, export, _button
        );
        if not_looked_for_here(&ui, SUBJECT) {
            return;
        }
        let k = SUBJECT;
        let button = ui.masks.add_buttons()[k.button].clone();
        let ask = |ui: &Rc<crate::Ui>, name: &str| {
            gio::prelude::ActionGroupExt::activate_action(&ui.window, name, None)
        };
        let state = |ui: &Rc<crate::Ui>| {
            gio::prelude::ActionGroupExt::action_state(&ui.window, "subject-mask")
                .and_then(|s| s.get::<bool>())
        };
        let listed = |name: &str| crate::palette::entries(&ui).iter().any(|e| e.name == name);
        let new = "Nova máscara: Assunto";
        // how solid the button is drawn, from 0 to 255
        let solid = || {
            settle(500);
            let file = root.join(".button.png");
            picture(&button, file.as_os_str());
            image::open(&file)
                .unwrap()
                .to_rgba8()
                .pixels()
                .map(|p| p[3])
                .max()
                .unwrap()
        };
        ui.masks.section.set_expanded(true);
        assert!(
            !button.is_sensitive()
                && ui.masks.subject_off.is_visible()
                && !listed(new)
                && !crate::found::choice_file().exists()
        );
        assert!(
            listed("Máscara Assunto")
                && state(&ui) == Some(false)
                && ui
                    .masks
                    .subject_off
                    .text()
                    .contains("marque Máscara Assunto no menu")
        );
        assert!(
            button
                .tooltip_text()
                .is_some_and(|t| t.starts_with("Assunto: o Revela encontra"))
        );
        let row = |at: usize| ui.masks.add_buttons()[at].parent();
        assert!(
            row(k.button) == row(PERSON.button)
                && row(k.button) != row(0)
                && ui.masks.subject_off.is_ancestor(&ui.masks.section)
        );
        let off = solid();
        ask(&ui, "mask-subject");
        assert!(
            ui.masks.finding.get().is_none() && !ui.masks.status.is_visible(),
            "off, it is not looked for by any door"
        );
        shot("desligado");
        let menu = menu_button(ui.window.upcast_ref()).expect("the menu");
        let sections = menu.menu_model().unwrap();
        let said = |m: &gio::MenuModel, i, what| {
            m.item_attribute_value(i, what, None)
                .and_then(|v| v.get::<String>())
        };
        let has = |m: &gio::MenuModel| {
            (0..m.n_items()).any(|i| {
                said(m, i, "label").as_deref() == Some("Máscara Assunto")
                    && said(m, i, "action").as_deref() == Some("win.subject-mask")
            })
        };
        assert!(
            (0..sections.n_items())
                .filter_map(|i| sections.item_link(i, "section"))
                .any(|m| has(&m)),
            "the menu has the switch"
        );
        let menu_shot = |moment: &str| {
            menu.popup();
            settle(1500);
            if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                picture(
                    &menu.popover().unwrap(),
                    &std::ffi::OsString::from(format!("{name}-{moment}.png")),
                );
            }
            menu.popdown();
        };
        menu_shot("menu");
        ask(&ui, "subject-mask");
        menu_shot("menu-ligado");
        assert!(
            button.is_sensitive()
                && !ui.masks.subject_off.is_visible()
                && listed(new)
                && state(&ui) == Some(true)
        );
        let on = solid();
        assert!(on > 200 && off < on / 2, "off, it looks off: {off} of {on}");
        shot("ligado");
        let second = crate::build(&gtk::prelude::GtkWindowExt::application(&ui.window).unwrap());
        assert!(
            second.masks.add_buttons()[k.button].tooltip_text().is_some(),
            "with no photo too"
        );
        assert!(
            second.masks.subject.get()
                && !second.masks.subject_off.is_visible()
                && state(&second) == Some(true),
            "remembered"
        );
        close(&second);

        // a choice that cannot be kept is said, and holds for this window
        let file = crate::found::choice_file();
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        ask(&ui, "subject-mask");
        assert!(
            !button.is_sensitive()
                && ui.notice.is_visible()
                && ui
                    .notice
                    .text()
                    .starts_with("A escolha da máscara Assunto não pôde ser guardada."),
            "{}",
            ui.notice.text()
        );
        std::fs::remove_dir(&file).unwrap();
        ask(&ui, "subject-mask");
        assert!(button.is_sensitive() && file.is_file());
        ui.notice.set_visible(false);

        match std::env::var_os("REVELA_PROBE_NOBODY") {
            Some(given) => image::open(given)
                .unwrap()
                .save(root.join("nothing-00.png"))
                .unwrap(),
            None => wall(1500, 1000).save(root.join("nothing-00.png")).unwrap(),
        }
        open("nothing-00.png");
        let answer = || {
            button.emit_clicked();
            wait("the answer", Duration::from_secs(120), || {
                ui.masks.finding.get().is_none()
            });
            assert!(
                ui.masks.status.is_visible()
                    && !ui.masks.wheel.is_visible()
                    && names().is_empty()
                    && maps().is_empty()
                    && button.is_sensitive()
            );
            ui.masks.status_text.text().to_string()
        };
        // no Vulkan driver in sight when the masks look for the card: said, and it is looked for again the next time
        let hidden = ["VK_DRIVER_FILES", "VK_ICD_FILENAMES"];
        // SAFETY: the threads this program started read no environment while it is changed.
        let given = hidden.map(std::env::var_os);
        // SAFETY: as below.
        hidden
            .iter()
            .for_each(|v| unsafe { std::env::set_var(v, root.join("none")) });
        let said = answer();
        assert!(
            said.starts_with(
                "O Revela não achou uma placa de vídeo que possa usar para encontrar o assunto."
            ),
            "{said}"
        );
        shot("sem-placa");
        // back to the driver this was started with, and to no other
        for (v, was) in hidden.iter().zip(given) {
            // SAFETY: as above.
            unsafe {
                match was {
                    Some(was) => std::env::set_var(v, was),
                    None => std::env::remove_var(v),
                }
            }
        }

        // nothing stands out: said in words, and nothing is made
        assert_eq!(
            answer(),
            "Nada se destaca nesta foto: nenhum assunto foi encontrado."
        );
        shot("nada-se-destaca");

        // a card with too little memory free: said, and the rest goes on
        open("scene-00.png");
        // SAFETY: the threads this program started read no environment while it is changed.
        unsafe { std::env::set_var("REVELA_PROBE_FREE", "900") };
        let said = answer();
        assert!(said.contains("pouca memória livre"), "{said}");
        shot("pouca-memoria");
        ui.masks.add_buttons()[PERSON.button].emit_clicked();
        wait("the person", Duration::from_secs(120), || {
            ui.masks.finding.get().is_none()
        });
        assert_eq!(names(), [PERSON.name]);
        crate::step(&ui, true);
        // SAFETY: as above.
        unsafe { std::env::remove_var("REVELA_PROBE_FREE") };

        // turned off again: the mask the photo has is a mask all the same
        scene_for(k, 1500, 1000)
            .save(root.join("portrait-00.png"))
            .unwrap();
        open("portrait-00.png");
        ask(&ui, "mask-subject");
        wait("the mask", Duration::from_secs(120), || {
            ui.masks.finding.get().is_none()
        });
        assert_eq!(names(), [k.name], "{}", ui.masks.status_text.text());
        crate::masks_tool::commit(&ui, |e| e.masks[0].adjust.exposure = -1.5);
        let dark = export(now()).pixels;
        ask(&ui, "subject-mask");
        assert!(!button.is_sensitive() && ui.masks.subject_off.is_visible());
        open("other-00.png");
        open("portrait-00.png");
        assert!(names() == [k.name] && ui.state.borrow().maps.len() == 1 && export(now()).pixels == dark);
        assert_ne!(export(revela_ajustes::Edits::default()).pixels, dark);
        println!(
            "PROOF the subject's mask is off until it is turned on, is remembered, and says when there is nothing or too little memory"
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Where Vulkan draws by the processor no subject is looked for, by any door, whatever was chosen on another day: the
    /// button is off and says why, in sight and to who hears the screen. The other kinds stay, and so does the mask a photo
    /// already has. With a card all is as it was.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_subject_without_a_card_flow() {
        the_subject_without_a_card("pt");
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_subject_without_a_card_in_english_flow() {
        the_subject_without_a_card("en");
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_subject_without_a_card_in_spanish_flow() {
        the_subject_without_a_card("es");
    }

    fn the_subject_without_a_card(language: &str) {
        use gtk::glib::translate::ToGlibPtr;
        in_language(
            language,
            Path::new(&std::env::var("REVELA_PROBE_PHOTOS").unwrap()),
        );
        // SAFETY: nothing else runs yet. What GTK tells of each part is kept where it can be asked for.
        unsafe { std::env::set_var("GTK_A11Y", "test") };
        let sentence = match language {
            "en" => "The Subject mask needs a graphics card with Vulkan.",
            "es" => "La máscara Sujeto necesita una tarjeta gráfica con Vulkan.",
            _ => "A máscara Assunto precisa de uma placa de vídeo com Vulkan.",
        };
        let heard = |b: &gtk::Button| {
            let said = std::ffi::CString::new(sentence).unwrap();
            let end = std::ptr::null::<std::ffi::c_char>();
            // SAFETY: the button is alive, the words end in zero and the list in null; what comes back is GTK's text, to
            // be freed, or null when the button is described with those words.
            unsafe {
                let other = gtk::ffi::gtk_test_accessible_check_property(
                    b.upcast_ref::<gtk::Accessible>().to_glib_none().0,
                    gtk::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION,
                    said.as_ptr(),
                    end,
                );
                let same = other.is_null();
                glib::ffi::g_free(other.cast());
                same
            }
        };
        let ask = |ui: &Rc<crate::Ui>, name: &str| {
            gio::prelude::ActionGroupExt::activate_action(&ui.window, name, None);
        };
        let doors = ["mask-subject", "subject-mask"];
        let listed = |ui: &Rc<crate::Ui>| {
            crate::palette::entries(ui)
                .iter()
                .filter(|e| {
                    e.id.strip_prefix("action:")
                        .is_some_and(|name| doors.contains(&name))
                })
                .count()
        };

        crate::PRETENDED.set(Some(true));
        turned_on(SUBJECT);
        found_window!(
            SKY, root, _photo, ui, shot, now, names, open, maps, export, _button
        );
        let chosen = std::fs::read(crate::found::choice_file()).unwrap();
        let (buttons, off) = (ui.masks.add_buttons(), &ui.masks.subject_off);
        let button = &buttons[SUBJECT.button];
        ui.masks.section.set_expanded(true);
        settle(400);
        assert!(!button.is_sensitive(), "the subject's button is on");
        assert!(buttons[SKY.button].is_sensitive() && buttons[PERSON.button].is_sensitive());
        assert!(
            off.is_mapped() && off.text() == sentence,
            "in sight: {}",
            off.text()
        );
        assert_eq!(button.tooltip_text().as_deref(), Some(sentence));
        assert!(heard(button), "not said to who hears the screen");
        assert!(!heard(&buttons[SKY.button]));
        assert_eq!(listed(&ui), 0, "in the list of commands");
        shot("sem-placa");
        for door in doors {
            ask(&ui, door);
            assert!(
                !ui.masks.subject.get() && ui.masks.finding.get().is_none(),
                "{door} is open"
            );
        }
        assert!(!gio::prelude::ActionGroupExt::is_action_enabled(
            &ui.window, doors[1]
        ));
        assert_eq!(
            std::fs::read(crate::found::choice_file()).unwrap(),
            chosen,
            "the choice is kept"
        );
        crate::masks_tool::commit(&ui, |e| {
            e.masks = vec![Default::default(); revela_ajustes::MAX_MASKS];
        });
        assert_eq!(
            button.tooltip_text().as_deref(),
            Some(sentence),
            "with no room for one more"
        );
        assert!(heard(button));

        // a photo that came with one: the left half of it
        let map = revela_ajustes::Map {
            width: 300,
            height: 200,
            values: (0..300 * 200)
                .map(|at| if at % 300 < 150 { 255 } else { 0 })
                .collect(),
        };
        let other = root.join("other-00.png");
        let file = EditsFile::new(&other, &data_dir());
        let bytes = crate::found::encode(&map).unwrap();
        let kept = glib::MainContext::default().block_on(crate::found::keep(&file, (bytes, map)));
        let mut mask = revela_ajustes::Mask {
            name: crate::i18n::gettext(SUBJECT.name),
            shape: revela_ajustes::Shape::Map {
                of: SUBJECT.of,
                map: kept.ok().unwrap().0,
                corrected: false,
                invert: false,
                strokes: vec![],
            },
            ..Default::default()
        };
        mask.adjust.exposure = -1.5;
        file.save(&revela_ajustes::Edits {
            masks: vec![mask],
            ..Default::default()
        })
        .unwrap();
        open("other-00.png");
        assert_eq!(names(), [crate::i18n::gettext(SUBJECT.name)]);
        assert!(!ui.masks.broken.is_visible() && ui.state.borrow().maps.len() == 1);
        let (with, plain) = (export(now()), export(revela_ajustes::Edits::default()));
        let light = |p: &revela_render::Exported, x: u32| {
            p.pixels[((p.height / 2 * p.width + x) * 4 + 1) as usize] as i32
        };
        assert!(light(&with, 9) + 20 < light(&plain, 9), "the mask is drawn");
        let right = plain.width - 9;
        assert_eq!(light(&with, right), light(&plain, right), "and only where it is");
        shot("mascara-que-ja-existia");

        // it cannot be shown any more: to be told to delete it and look again would be to lose it
        let gone = match language {
            "en" => {
                "To make the mask again, open the photo on a computer that has a graphics card with Vulkan."
            }
            "es" => {
                "Para rehacer la máscara, abre la foto en un equipo que tenga una tarjeta gráfica con Vulkan."
            }
            _ => "Para refazer a máscara, abra a foto num computador com placa de vídeo com Vulkan.",
        };
        let moved = match language {
            "en" => "To see the mask again, set the correction back as it was.",
            "es" => "Para volver a ver la máscara, deja la corrección como estaba.",
            _ => "Para ver a máscara de novo, deixe a correção como estava.",
        };
        let why = |ui: &Rc<crate::Ui>| {
            ui.masks.section.set_expanded(true);
            ui.masks.selected.set(Some(0));
            crate::set_sliders(ui);
            assert!(ui.masks.broken.is_visible());
            settle(1500);
            // with large text its end is further down in the panel
            let panel = ui.masks.broken.ancestor(gtk::Viewport::static_type());
            panel
                .and_downcast::<gtk::Viewport>()
                .unwrap()
                .scroll_to(&ui.masks.broken, None);
            ui.masks.broken.text().to_string()
        };
        let map = maps().remove(0);
        std::fs::remove_file(&map).unwrap();
        open("other-00.png");
        assert!(why(&ui).ends_with(gone), "{}", why(&ui));
        shot("o-desenho-sumiu");
        let change = |ui: &Rc<crate::Ui>, of, corrected: bool| {
            crate::masks_tool::commit(ui, |e| {
                if let revela_ajustes::Shape::Map {
                    of: o, corrected: c, ..
                } = &mut e.masks[0].shape
                {
                    (*o, *c) = (of, corrected);
                }
            });
        };
        change(&ui, SUBJECT.of, true);
        assert!(why(&ui).ends_with(moved), "{}", why(&ui));
        shot("a-correcao-mudou");
        // the sky is found without a card too, and is told as before
        for corrected in [false, true] {
            change(&ui, SKY.of, corrected);
            let said = why(&ui);
            assert!(!said.ends_with(gone) && !said.ends_with(moved), "{said}");
        }

        // with a card, the choice of the other day holds, and the mask that cannot be shown is told as before
        change(&ui, SUBJECT.of, false);
        crate::PRETENDED.set(Some(false));
        let second = crate::build(&gtk::prelude::GtkWindowExt::application(&ui.window).unwrap());
        crate::open_photo(&second, other);
        wait("the photo", Duration::from_secs(120), || {
            second.arrived.get() == second.opening.get()
        });
        settle(1500);
        let button = second.masks.add_buttons()[SUBJECT.button].clone();
        assert!(button.is_sensitive() && !second.masks.subject_off.is_visible());
        assert!(!heard(&button) && button.tooltip_text().is_some_and(|t| t != sentence));
        let before = [
            "o arquivo com o desenho dela não está mais junto da foto ou foi alterado. O resto da edição continua valendo. Para refazer, apague esta máscara e use Assunto de novo.",
            "a correção da lente da câmera mudou depois que o assunto foi encontrado, e as bordas não estão mais no mesmo lugar. Deixe a correção como estava, ou apague esta máscara e use Assunto de novo.",
        ]
        .map(|rest| crate::i18n::gettext(format!("Esta máscara não pode ser mostrada: {rest}")));
        for (corrected, said) in [false, true].into_iter().zip(before) {
            change(&second, SUBJECT.of, corrected);
            assert_eq!(why(&second), said, "corrected: {corrected}");
        }
        assert_eq!(listed(&second), 2);
        ask(&second, doors[1]);
        let off = &second.masks.subject_off;
        assert!(!button.is_sensitive() && off.is_visible() && off.text() != sentence);
        close(&second);
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// With no graphics driver the program opens a window that says so, and goes on until the person closes it.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_window_with_no_card_flow() {
        // SAFETY: no other thread of this program was started yet.
        ["VK_DRIVER_FILES", "VK_ICD_FILENAMES"]
            .iter()
            .for_each(|v| unsafe { std::env::set_var(v, "/nonexistent") });
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        // in the language of whoever runs it: what is missing, what to do, and then the reason
        let said = [
            "O Revela precisa de uma placa de vídeo com Vulkan e não encontrou nenhuma.",
            "Instale o driver Vulkan da sua placa de vídeo e abra o Revela de novo.",
        ];
        let said = said.map(crate::i18n::gettext).join(" ");
        for percent in [100, 150] {
            text_at(percent);
            assert!(crate::start(&app).is_none());
            settle(500);
            let windows = gtk::prelude::GtkApplicationExt::windows(&app);
            assert!(windows.len() == 1 && windows[0].is_visible());
            let label = windows[0].child().unwrap().downcast::<gtk::Label>().unwrap();
            assert!(label.text().starts_with(&format!("{said}\n")), "{}", label.text());
            let (width, height) = (label.width(), label.height());
            // measured with its margins
            let sides = label.margin_start() + label.margin_end();
            let needs = label.measure(gtk::Orientation::Vertical, width + sides).1
                - label.margin_top()
                - label.margin_bottom();
            println!(
                "PROOF no card {percent}%: {}x{}, the text {width}x{height}",
                windows[0].width(),
                windows[0].height()
            );
            assert!(
                needs <= height && windows[0].width() <= 1280 && windows[0].height() <= 720,
                "{percent}%: {needs} in {height}"
            );
            assert!(!label.layout().is_ellipsized());
            if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                picture(
                    &windows[0],
                    &std::ffi::OsString::from(format!("{name}-sem-driver-{percent}.png")),
                );
            }
            windows[0].close();
            settle(300);
        }
        text_at(100);
        println!("PROOF with no card the window says so");
    }

    /// The sky, the people and the subject on one photo, each with its adjustments, in the window, in the file and in a
    /// batch; and each let go without the others.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_three_kinds_flow() {
        turned_on(SUBJECT);
        found_window!(
            SKY, root, photo, ui, shot, now, names, open, maps, export, _button
        );
        if not_looked_for_here(&ui, SUBJECT) {
            return;
        }
        let light = |p: &revela_render::Exported, [x, y]: [f32; 2]| {
            p.pixels
                [(((y * p.height as f32) as u32 * p.width + (x * p.width as f32) as u32) * 4 + 1) as usize]
                as i32
        };
        let plain = export(now());
        for (k, exposure) in [(SKY, -1.5), (PERSON, 0.5), (SUBJECT, 0.5)] {
            let asked = Instant::now();
            ui.masks.add_buttons()[k.button].emit_clicked();
            assert!(
                ui.masks.add_buttons()[3..].iter().all(|b| !b.is_sensitive()),
                "one search at a time"
            );
            wait(k.name, Duration::from_secs(120), || {
                ui.masks.finding.get().is_none()
            });
            println!("PROOF {} took {:?}", k.name, asked.elapsed());
            assert_eq!(
                names().last().map(String::as_str),
                Some(k.name),
                "{}",
                ui.masks.status_text.text()
            );
            crate::masks_tool::commit(&ui, |e| e.masks.last_mut().unwrap().adjust.exposure = exposure);
        }
        assert_eq!(
            (names(), maps().len(), ui.state.borrow().maps.len()),
            (
                vec!["Céu".to_owned(), "Pessoa".to_owned(), "Assunto".to_owned()],
                3,
                3
            )
        );
        settle(500);
        let all = export(now());
        // what each does alone, and what is left when it goes
        let only = |keep: &[usize]| {
            export(revela_ajustes::Edits {
                masks: keep.iter().map(|i| now().masks[*i].clone()).collect(),
                ..now()
            })
        };
        let (sky, person, two) = (only(&[0]), only(&[1]), only(&[0, 1]));
        assert!(
            light(&sky, SKY.inside) < light(&plain, SKY.inside) - 6000,
            "the sky is darker"
        );
        assert_eq!(light(&sky, PERSON.inside), light(&plain, PERSON.inside));
        assert!(
            light(&person, PERSON.inside) > light(&plain, PERSON.inside) + 3000,
            "the person is lighter"
        );
        assert!(
            light(&all, SUBJECT.inside) > light(&two, SUBJECT.inside) + 2000,
            "the subject adds its own to the person"
        );
        assert!(
            (light(&all, SKY.inside) - light(&sky, SKY.inside)).abs() < 700,
            "and leaves the sky"
        );
        crate::masks_tool::toggle_red(&ui);
        shot("tres-tipos");
        crate::masks_tool::toggle_red(&ui);

        // all come back with their maps, and a batch exports what the window shows
        let kept = now();
        open("other-00.png");
        open("scene-00.png");
        assert_eq!((now(), ui.state.borrow().maps.len()), (kept.clone(), 3));
        assert_eq!(export(now()).pixels, all.pixels);
        let batch = revela_render::Worker::start(|_| {}).unwrap();
        assert_eq!(
            crate::export::develop(&batch, &data_dir(), Some(900), &Default::default(), &photo)
                .unwrap()
                .0
                .pixels,
            all.pixels
        );
        drop(batch);
        crate::masks_tool::remove(&ui, 2);
        assert!(names() == ["Céu", "Pessoa"] && export(now()).pixels == two.pixels);
        crate::step(&ui, true);

        // none goes to another photo, and one sentence says it of all
        crate::copy::copy(&ui, now(), vec![revela_ajustes::Section::Masks]);
        open("other-00.png");
        crate::copy::paste(&ui);
        assert!(
            names().is_empty() && ui.notice.text().contains(SUBJECT.said),
            "{}",
            ui.notice.text()
        );
        crate::copy::save_preset(&ui, "p", &kept, &[revela_ajustes::Section::Masks]);
        assert!(
            ui.notice
                .text()
                .contains("só tem máscaras encontradas pelo Revela"),
            "{}",
            ui.notice.text()
        );
        println!(
            "PROOF the three kinds live on one photo, each with its own, in the window, the file and the batch"
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The sky and the people on one photo, each with its adjustments, in the window, in the file and in a batch; and
    /// a photo with nobody in it, which says so and gets no mask.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_sky_and_the_person_flow() {
        let k = PERSON;
        found_window!(k, root, photo, ui, shot, now, names, open, maps, export, button);
        let light = |p: &revela_render::Exported, [x, y]: [f32; 2]| {
            p.pixels
                [(((y * p.height as f32) as u32 * p.width + (x * p.width as f32) as u32) * 4 + 1) as usize]
                as i32
        };
        let found = |what: &str| {
            wait(what, Duration::from_secs(120), || {
                ui.masks.finding.get().is_none() && ui.opening.get() == ui.arrived.get()
            })
        };
        let sky = ui.masks.add_buttons()[SKY.button].clone();
        let plain = export(now());
        sky.emit_clicked();
        assert!(
            !sky.is_sensitive() && !button.is_sensitive(),
            "one search at a time"
        );
        button.emit_clicked();
        found("the sky");
        // the palette's way in; the photo comes again from its file meanwhile, and what is looked for again is the same
        gio::prelude::ActionGroupExt::activate_action(&ui.window, "mask-person", None);
        let first = ui.masks.finding.get().expect("looking");
        crate::found::source_changed(&ui);
        let again = ui.masks.finding.get().expect("looking again");
        assert!(
            first.1 == k.of && again.1 == k.of && again.0 != first.0,
            "{first:?}, then {again:?}"
        );
        found("the person");
        assert_eq!(
            (
                names(),
                maps().len(),
                ui.state.borrow().maps.len(),
                ui.masks.selected.get()
            ),
            (vec!["Céu".to_owned(), "Pessoa".to_owned()], 2, 2, Some(1)),
            "{}",
            ui.masks.status_text.text()
        );
        crate::masks_tool::commit(&ui, |e| {
            e.masks[0].adjust.exposure = -1.5;
            e.masks[1].adjust.exposure = 0.5;
        });
        settle(500);
        let both = export(now());
        assert!(
            light(&both, SKY.inside) < light(&plain, SKY.inside) - 6000,
            "the sky is darker"
        );
        assert!(
            light(&both, PERSON.inside) > light(&plain, PERSON.inside) + 3000,
            "the person is lighter"
        );
        assert!(
            (light(&both, k.outside) - light(&plain, k.outside)).abs() < 700,
            "the ground is as it was"
        );
        // the red would hide what the two do
        crate::masks_tool::toggle_red(&ui);
        shot("ceu-e-pessoa");
        crate::masks_tool::toggle_red(&ui);

        // each comes back with its own map, and a batch exports what the window shows
        let kept = now();
        open("other-00.png");
        open("scene-00.png");
        assert_eq!((now(), ui.state.borrow().maps.len()), (kept.clone(), 2));
        assert_eq!(export(now()).pixels, both.pixels);
        let batch = revela_render::Worker::start(|_| {}).unwrap();
        assert_eq!(
            crate::export::develop(&batch, &data_dir(), Some(900), &Default::default(), &photo)
                .unwrap()
                .0
                .pixels,
            both.pixels
        );
        drop(batch);
        // one deleted, the other goes on
        crate::masks_tool::remove(&ui, 0);
        assert_eq!(names(), ["Pessoa"]);
        let one = export(now());
        assert_eq!(
            (light(&one, SKY.inside), light(&one, PERSON.inside)),
            (light(&plain, SKY.inside), light(&both, PERSON.inside))
        );
        crate::step(&ui, true);

        // neither goes to another photo, and both are named
        crate::copy::copy(&ui, now(), vec![revela_ajustes::Section::Masks]);
        open("other-00.png");
        crate::copy::paste(&ui);
        assert!(
            names().is_empty() && ui.notice.text().contains("de céu e de pessoa"),
            "{}",
            ui.notice.text()
        );
        crate::copy::save_preset(&ui, "p", &kept, &[revela_ajustes::Section::Masks]);
        assert!(
            ui.notice.text().contains("só tem máscaras de céu e de pessoa"),
            "{}",
            ui.notice.text()
        );

        // nobody: said in words, and nothing is made
        match std::env::var_os("REVELA_PROBE_NOBODY") {
            Some(given) => image::open(given)
                .unwrap()
                .save(root.join("nobody-00.png"))
                .unwrap(),
            None => scene(1500, 1000, false).save(root.join("nobody-00.png")).unwrap(),
        }
        open("nobody-00.png");
        let (before, asked) = (maps().len(), Instant::now());
        button.emit_clicked();
        found("the answer");
        println!("PROOF a third search of the session took {:?}", asked.elapsed());
        assert_eq!(
            ui.masks.status_text.text(),
            "Nenhuma pessoa foi encontrada nesta foto."
        );
        assert!(
            ui.masks.status.is_visible()
                && !ui.masks.wheel.is_visible()
                && names().is_empty()
                && maps().len() == before
        );
        shot("ninguem");
        println!(
            "PROOF the sky and the person live on one photo, each with its own, in the window, the file and the batch; and nobody is nobody"
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The window closed as the person closes it, run as the program runs, and the program ends as `main` does:
    /// the script reads how the process ended. `REVELA_PROBE_CLOSE` says when: `none` (no search), `asked` (as soon
    /// as the search is asked for), `late` (while it is on the card or after), `found` (once it is over), `all` (once
    /// the three kinds were asked for, one after the other, and the last is over).
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU; it ends the process"]
    fn the_window_closed_in_a_search_flow() {
        let when = std::env::var("REVELA_PROBE_CLOSE").expect("REVELA_PROBE_CLOSE");
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        let photo = root.join("scene-00.png");
        scene_for(wanted(), 3000, 2000).save(&photo).unwrap();
        turned_on(if when == "all" { SUBJECT } else { wanted() });
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        let asked = Rc::new(std::cell::Cell::new(None));
        let window: Rc<RefCell<std::rc::Weak<crate::Ui>>> = Default::default();
        let (a, p, w) = (asked.clone(), photo.clone(), window.clone());
        app.connect_activate(move |app| {
            let ui = crate::build(app);
            *w.borrow_mut() = Rc::downgrade(&ui);
            crate::set_mode(&ui, crate::simple::Mode::Pro);
            if not_looked_for_here(&ui, if when == "all" { SUBJECT } else { wanted() }) {
                std::process::exit(0);
            }
            crate::open_photo(&ui, p.clone());
            let (when, a, ui) = (when.clone(), a.clone(), Rc::downgrade(&ui));
            let mut next = [PERSON, SUBJECT].into_iter();
            glib::timeout_add_local(Duration::from_millis(20), move || {
                let Some(ui) = ui.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if ui.state.borrow().photo.is_none() {
                    return glib::ControlFlow::Continue;
                }
                let since = a.get().unwrap_or_else(|| {
                    if when.starts_with("hung") {
                        // a driver that never answers, under the drawing or under a search
                        if when == "hung-for-a-while" {
                            // longer than a closing waits, and over before the other window goes
                            ui.state.borrow().worker.thumbnails(
                                Default::default(),
                                vec![],
                                1,
                                Box::new(|_| std::thread::sleep(Duration::from_secs(7))),
                            );
                            let other =
                                crate::build(&gtk::prelude::GtkWindowExt::application(&ui.window).unwrap());
                            glib::timeout_add_local_once(Duration::from_secs(9), move || {
                                other.window.close()
                            });
                        } else if when == "hung-drawing" {
                            ui.state.borrow().worker.thumbnails(
                                Default::default(),
                                vec![],
                                1,
                                Box::new(|_| {
                                    loop {
                                        std::thread::park()
                                    }
                                }),
                            );
                        } else {
                            std::mem::forget(crate::found::hold());
                        }
                        std::thread::spawn(|| {
                            std::thread::sleep(Duration::from_secs(30));
                            println!("PROOF the program is still there 30 s after the window was closed");
                            std::process::exit(1);
                        });
                    } else if when != "none" {
                        ui.masks.add_buttons()[if when == "all" { SKY } else { wanted() }.button]
                            .emit_clicked();
                        assert!(ui.masks.finding.get().is_some());
                    }
                    Instant::now()
                });
                a.set(Some(since));
                let now = match &*when {
                    "asked" | "hung-for-a-while" | "hung-drawing" | "hung-search" => true,
                    "found" => ui.masks.finding.get().is_none(),
                    "all" => {
                        let over = ui.masks.finding.get().is_none();
                        let more = if over { next.next() } else { None };
                        if let Some(k) = more {
                            ui.masks.add_buttons()[k.button].emit_clicked();
                        }
                        over && more.is_none()
                    }
                    after => since.elapsed() > Duration::from_millis(after.parse().unwrap_or(1500)),
                };
                if now {
                    println!(
                        "PROOF closing {:?} after it was asked for; still looking: {}",
                        since.elapsed(),
                        ui.masks.finding.get().is_some()
                    );
                    a.set(Some(Instant::now()));
                    ui.window.close();
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            });
        });
        let code = crate::run(&app, &[]);
        println!(
            "PROOF the program ended {:?} after the window was closed",
            asked.get().unwrap().elapsed()
        );
        let left: Vec<_> = std::fs::read_dir(root.join(".revela"))
            .map(|d| d.flatten().map(|e| e.file_name()).collect())
            .unwrap_or_default();
        println!("PROOF still held by {}", window.borrow().strong_count());
        println!("PROOF left beside the photo: {left:?}");
        // the driver may be compiling still; asked for last, so it is done before what ends a test program
        revela_render::test_end::abort_if_the_driver_is_taken_down();
        crate::leave(code);
    }

    /// The program as `main` runs it, for a flow that says when its windows close: `first` has the first of them, and what
    /// is asked of the program later opens one more.
    fn run_app(first: impl Fn(&Rc<crate::Ui>) + 'static) -> (glib::ExitCode, usize) {
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        let opened = Rc::new(std::cell::Cell::new(0));
        let n = opened.clone();
        app.connect_activate(move |app| {
            let ui = crate::build(app);
            n.set(n.get() + 1);
            if n.get() == 1 {
                first(&ui);
            } else {
                glib::timeout_add_local_once(Duration::from_millis(500), move || ui.window.close());
            }
        });
        let code = crate::run(&app, &[]);
        (code, opened.get())
    }

    /// What the card's library says as it panics over a card that went is of the test, and not of a thread that died: it is
    /// taken, and told in a line of its own.
    fn the_card_may_go() {
        let usual = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |p| {
            if p.location().is_some_and(|l| l.file().contains("/wgpu-")) {
                println!("PROOF the card's library stopped over a card that went");
            } else {
                usual(p);
            }
        }));
    }

    /// The only window closed as soon as one photo and then several were asked to be exported: every file is there, whole,
    /// the program ends by itself, and asked for again before that it opens a window.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_window_closed_in_an_export_flow() {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        let photos: Vec<_> = (0..4).map(|i| root.join(format!("photo-{i}.png"))).collect();
        for p in &photos {
            wall(3000, 2000).save(p).unwrap();
        }
        let out = root.join("out");
        std::fs::create_dir(&out).unwrap();
        let (p, o) = (photos.clone(), out.clone());
        let _until = revela_render::test_end::deadline(Duration::from_secs(240));
        let (code, opened) = run_app(move |ui| {
            crate::open_photo(ui, p[0].clone());
            let (ui, p, o) = (ui.clone(), p.clone(), o.clone());
            glib::timeout_add_local(Duration::from_millis(20), move || {
                if ui.state.borrow().photo.is_none() {
                    return glib::ControlFlow::Continue;
                }
                // none ends before the program is asked for again
                crate::batch_export::MAY_BEGIN.store(0, Ordering::Relaxed);
                crate::export_to(
                    &ui,
                    &on_screen(&ui),
                    o.join("one.png"),
                    crate::export::Format::Png { sixteen: true },
                    None,
                    false,
                    None,
                );
                crate::batch_export::start(
                    &ui,
                    crate::export::Batch {
                        photos: p.clone(),
                        dir: o.clone(),
                        format: crate::export::Format::Jpeg(90),
                        keep_gps: false,
                        color: None,
                    },
                    None,
                );
                let app = gtk::prelude::GtkWindowExt::application(&ui.window).unwrap();
                ui.answered.set(true);
                ui.window.close();
                glib::timeout_add_local_once(Duration::from_millis(500), move || {
                    app.activate();
                    crate::batch_export::MAY_BEGIN.store(usize::MAX, Ordering::Relaxed);
                });
                glib::ControlFlow::Break
            });
        });
        assert_eq!(opened, 2, "a window while the export goes on");
        // the window that asked for them is closed: said by the system, once each
        let mut told = crate::batch_export::TOLD.take();
        told.sort();
        assert_eq!(told, ["4 fotos exportadas", "Exportada: one.png"]);
        let mut left: Vec<_> = std::fs::read_dir(&out)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "one.png",
                "photo-0-revela.jpg",
                "photo-1-revela.jpg",
                "photo-2-revela.jpg",
                "photo-3-revela.jpg"
            ]
        );
        for name in &left {
            assert_eq!(
                image::open(out.join(name)).unwrap().to_rgb8().dimensions(),
                (3000, 2000),
                "{name}"
            );
        }
        assert_eq!(code, glib::ExitCode::SUCCESS);
    }

    /// The question before closing with an export in progress: go back, cancel and close, go on and close; and it goes away
    /// when the export ends first.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_question_before_closing_flow() {
        let k = wanted();
        found_window!(
            k, root, photo, ui, shot, _now, _names, _open, _maps, _export, _button
        );
        let photos: Vec<_> = (0..4).map(|i| root.join(format!("photo-{i}.png"))).collect();
        for p in &photos {
            std::fs::copy(&photo, p).unwrap();
        }
        let files = |dir: &Path| {
            let mut v: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        };
        let batch = |ui: &Rc<crate::Ui>, dir: &Path| {
            std::fs::create_dir_all(dir).unwrap();
            crate::batch_export::start(
                ui,
                crate::export::Batch {
                    photos: photos.clone(),
                    dir: dir.into(),
                    format: crate::export::Format::Jpeg(90),
                    keep_gps: false,
                    color: None,
                },
                None,
            );
        };
        let one = |ui: &Rc<crate::Ui>, dir: &Path| {
            std::fs::create_dir_all(dir).unwrap();
            crate::export_to(
                ui,
                &on_screen(ui),
                dir.join("one.png"),
                crate::export::Format::Png { sixteen: true },
                None,
                false,
                None,
            );
        };
        let question = |ui: &crate::Ui| ui.asking.borrow().clone();
        let press = |ui: &crate::Ui, label: &str| {
            let w = question(ui).expect("the question");
            button_named(w.upcast_ref(), label).expect(label).emit_clicked();
            settle(100);
        };
        let all = [
            "photo-0-revela.jpg",
            "photo-1-revela.jpg",
            "photo-2-revela.jpg",
            "photo-3-revela.jpg",
        ];

        // the exports end when they are let to
        let may_begin = |n| crate::batch_export::MAY_BEGIN.store(n, Ordering::Relaxed);
        let escape = |w: &gtk::Window| {
            let keys = w.observe_controllers();
            let keys = (0..keys.n_items())
                .filter_map(|i| keys.item(i).and_downcast::<gtk::EventControllerKey>())
                .find(|k| k.propagation_phase() == gtk::PropagationPhase::Bubble)
                .expect("the keys of the question");
            let none = gdk::ModifierType::empty();
            keys.emit_by_name::<bool>(
                "key-pressed",
                &[
                    &glib::translate::IntoGlib::into_glib(gdk::Key::Escape),
                    &0u32,
                    &none,
                ],
            )
        };
        // go back: the window and the export go on, and it is asked again each time
        let out = root.join("out-back");
        may_begin(0);
        batch(&ui, &out);
        settle(300);
        for back in ["Voltar", "Esc", "X"] {
            ui.window.close();
            settle(100);
            assert!(!ui.closed.get(), "asked before");
            if let (Ok(name), Some(w)) = (std::env::var("REVELA_PROBE_PNG_WINDOW"), question(&ui)) {
                settle(1000);
                picture(&w, &std::ffi::OsString::from(format!("{name}-pergunta.png")));
            }
            shot("exportando");
            match back {
                "Esc" => assert!(escape(&question(&ui).unwrap())),
                // what the X of the frame does
                "X" => question(&ui)
                    .unwrap()
                    .activate_action("window.close", None)
                    .unwrap(),
                back => press(&ui, back),
            }
            settle(100);
            assert_eq!(
                (question(&ui).is_some(), ui.closed.get(), ui.export_bar.running()),
                (false, false, true),
                "{back}"
            );
        }
        // it ends with the question still there: the question goes, the window stays and says how it went
        ui.window.close();
        settle(100);
        assert!(question(&ui).is_some());
        may_begin(usize::MAX);
        wait("the export", Duration::from_secs(120), || {
            !ui.export_bar.running()
        });
        settle(100);
        assert!(question(&ui).is_none() && !ui.closed.get());
        assert_eq!(files(&out), all);

        // cancel: what is done stays, whole, and nothing more comes
        let second = crate::build(&gtk::prelude::GtkWindowExt::application(&ui.window).unwrap());
        let out = root.join("out-cancel");
        may_begin(1);
        batch(&second, &out);
        wait("the first file", Duration::from_secs(120), || {
            !files(&out).iter().all(|n| n.ends_with(".tmp"))
        });
        second.window.close();
        settle(100);
        press(&second, "Cancelar a exportação e fechar");
        assert!(second.closed.get());
        wait("the end of the batch", Duration::from_secs(120), || {
            !second.export_bar.running()
        });
        settle(500);
        let left = files(&out);
        assert_eq!(left, all[..1]);
        for name in &left {
            image::open(out.join(name)).unwrap();
        }
        // of one photo: no file, and the one that was there is still the same
        let third = crate::build(&gtk::prelude::GtkWindowExt::application(&ui.window).unwrap());
        crate::open_photo(&third, photo.clone());
        wait("the photo", Duration::from_secs(120), || {
            third.arrived.get() == third.opening.get()
        });
        let out = root.join("out-one");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("one.png"), "from before").unwrap();
        may_begin(0);
        one(&third, &out);
        third.window.close();
        settle(50);
        press(&third, "Cancelar a exportação e fechar");
        wait("the end of the export", Duration::from_secs(120), || {
            third.exporting.borrow().is_empty()
        });
        assert_eq!(files(&out), ["one.png"]);
        assert_eq!(std::fs::read(out.join("one.png")).unwrap(), b"from before");

        let fourth = crate::build(&gtk::prelude::GtkWindowExt::application(&ui.window).unwrap());
        crate::open_photo(&fourth, photo.clone());
        wait("the photo", Duration::from_secs(120), || {
            fourth.arrived.get() == fourth.opening.get()
        });
        // go on: the window goes, the files come
        let out = root.join("out-on");
        batch(&ui, &out);
        one(&ui, &out);
        assert!(!ui.closed.get());
        ui.window.close();
        settle(100);
        press(&ui, "Continuar exportando e fechar");
        assert!(ui.closed.get());
        may_begin(usize::MAX);
        wait("the exports", Duration::from_secs(120), || {
            !ui.export_bar.running() && ui.exporting.borrow().is_empty()
        });
        assert_eq!(files(&out).len(), 5);
        // those that went on with no window are told by the system; the ones cancelled, or seen in the window, are not
        assert_eq!(crate::batch_export::TOLD.take().len(), 2);
        // none can be exported: why, with no number, and one sentence for the batch
        let out = root.join("out-locked");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::set_permissions(&out, std::os::unix::fs::PermissionsExt::from_mode(0o555)).unwrap();
        may_begin(0);
        batch(&fourth, &out);
        one(&fourth, &out);
        fourth.window.close();
        settle(50);
        press(&fourth, "Continuar exportando e fechar");
        may_begin(usize::MAX);
        wait("the exports", Duration::from_secs(120), || {
            !fourth.export_bar.running() && fourth.exporting.borrow().is_empty()
        });
        let mut told = crate::batch_export::TOLD.take();
        told.sort();
        let refused = std::io::Error::from_raw_os_error(13)
            .to_string()
            .replace(" (os error 13)", "");
        assert_eq!(
            told,
            [
                format!("A foto não pôde ser exportada.\nO sistema respondeu: {refused}."),
                "Nenhuma das 4 fotos pôde ser exportada.".into()
            ]
        );
        wait("the end of the windows", Duration::from_secs(20), || {
            crate::CLOSING.load(Ordering::Relaxed) == 0
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A window closed while its card is busy: the other one goes on, and the program asked for again while the last one
    /// ends opens a window.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_window_that_closes_stalls_nothing_flow() {
        let longest = Rc::new(std::cell::Cell::new(Duration::ZERO));
        let l = longest.clone();
        let _until = revela_render::test_end::deadline(Duration::from_secs(120));
        let (code, opened) = run_app(move |ui| {
            let app = gtk::prelude::GtkWindowExt::application(&ui.window).unwrap();
            let busy = |ui: &crate::Ui| {
                ui.state.borrow().worker.thumbnails(
                    Default::default(),
                    vec![],
                    1,
                    Box::new(|_| std::thread::sleep(Duration::from_secs(3))),
                )
            };
            let (l, ui, second) = (l.clone(), ui.clone(), crate::build(&app));
            glib::timeout_add_local_once(Duration::from_millis(1000), move || {
                let (l, last) = (l.clone(), std::cell::Cell::new(Instant::now()));
                glib::timeout_add_local(Duration::from_millis(20), move || {
                    l.set(l.get().max(last.replace(Instant::now()).elapsed()));
                    glib::ControlFlow::Continue
                });
                glib::timeout_add_local_once(Duration::from_millis(200), move || {
                    busy(&ui);
                    ui.window.close();
                });
                glib::timeout_add_local_once(Duration::from_millis(4000), move || {
                    busy(&second);
                    second.window.close();
                    glib::timeout_add_local_once(Duration::from_millis(500), move || app.activate());
                });
            });
        });
        println!(
            "PROOF the loop stood still for {:?} at most, and {opened} windows were asked for",
            longest.get()
        );
        assert_eq!(opened, 2, "the program asked for again opened a window");
        // one that waited for the card would stand still for the three seconds of its work
        assert!(longest.get() < Duration::from_millis(2500), "{:?}", longest.get());
        assert_eq!(code, glib::ExitCode::SUCCESS);
    }

    /// Two windows of one program on one photo: what one closed was still doing changes nothing the other wrote,
    /// and a sky deleted in one comes back by undo after the other opened the photo without it.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_closed_window_writes_nothing_flow() {
        let k = wanted();
        found_window!(
            k, root, photo, ui, _shot, _now, _names, open, maps, _export, button
        );
        open("scene-00.png");
        let other = root.join("other-00.png");
        let on_disk = |photo: &Path| {
            EditsFile::new(photo, &data_dir())
                .load()
                .unwrap()
                .unwrap_or_default()
        };
        let bright = |exposure: f32| revela_ajustes::Edits {
            exposure,
            ..Default::default()
        };
        let second = crate::build(&gtk::prelude::GtkWindowExt::application(&ui.window).unwrap());
        crate::set_mode(&second, crate::simple::Mode::Pro);
        let open_second = || {
            crate::open_photo(&second, photo.clone());
            settle(200);
            wait("the photo in the second window", Duration::from_secs(120), || {
                second.arrived.get() == second.opening.get()
            });
            settle(500);
        };
        open_second();

        // the first window pastes on many, asks for the sky, leaves a list open and a slider just moved, and is closed
        paste_batch(
            &ui,
            std::slice::from_ref(&other),
            &bright(0.3),
            &[revela_ajustes::Section::Light],
        );
        assert_eq!(on_disk(&other).exposure, 0.3);
        let list = asked(&ui, crate::copy::save_preset_dialog);
        begin_search(&ui, &button);
        crate::changed(&ui, bright(0.2));
        ui.window.close();
        assert_eq!(on_disk(&photo).exposure, 0.2, "the slider just moved is kept");

        // the second window goes on
        crate::changed(&second, bright(0.7));
        crate::settle(&second);
        EditsFile::new(&other, &data_dir()).save(&bright(0.9)).unwrap();
        end_searches();
        let mut wrong = vec![];
        let mut check = |what: &str, fine: bool| {
            if !fine {
                wrong.push(what.to_owned());
            }
        };
        check("the search wrote over the edits", on_disk(&photo) == bright(0.7));
        check("the search wrote a map", maps().is_empty());
        check(
            "the list of the closed window is still there",
            !gtk::Window::list_toplevels().contains(list.upcast_ref()),
        );
        undo_batch(&ui);
        check("the notice of the paste wrote", on_disk(&other) == bright(0.9));
        paste_batch(
            &ui,
            std::slice::from_ref(&other),
            &bright(0.4),
            &[revela_ajustes::Section::Light],
        );
        check("a paste wrote", on_disk(&other) == bright(0.9));
        crate::step(&ui, true);
        crate::changed(&ui, bright(0.1));
        settle(1500);
        crate::open_photo(&ui, photo.clone());
        settle(3000);
        crate::changed(&ui, bright(0.1));
        settle(1500);
        check("a change wrote", on_disk(&photo) == bright(0.7));
        assert!(wrong.is_empty(), "{wrong:?}");

        // a mask found long ago, deleted in the second window, and a third opens the photo without it
        second.masks.add_buttons()[k.button].emit_clicked();
        wait("the mask", Duration::from_secs(60), || {
            second.masks.finding.get().is_none()
        });
        assert_eq!(
            second
                .state
                .borrow()
                .history
                .current()
                .masks
                .iter()
                .map(|m| m.shape.found())
                .collect::<Vec<_>>(),
            [Some(k.of)]
        );
        let map = maps().remove(0);
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(60 * 24 * 60 * 60);
        let old = || {
            for file in [&map, &map.with_extension("unnamed")] {
                let _ = std::fs::File::open(file).map(|f| f.set_modified(long_ago).unwrap());
            }
        };
        let shows_the_mask = || {
            open_second();
            (on_disk(&photo).masks.len(), second.state.borrow().maps.len())
        };
        old();
        crate::masks_tool::remove(&second, 0);
        assert!(on_disk(&photo).masks.is_empty());
        let third = crate::build(&gtk::prelude::GtkWindowExt::application(&second.window).unwrap());
        crate::open_photo(&third, photo.clone());
        crate::step(&second, true);
        assert_eq!(
            shows_the_mask(),
            (1, 1),
            "brought back after another window opened the photo"
        );
        // and undone while the same photo is opening again
        old();
        crate::masks_tool::remove(&second, 0);
        crate::open_photo(&second, photo.clone());
        crate::step(&second, true);
        assert_eq!(
            shows_the_mask(),
            (1, 1),
            "brought back while the photo was opening"
        );
        close(&third);
        close(&second);
        println!(
            "PROOF a closed window writes nothing, and a mask deleted comes back by undo whatever was opened since"
        );
    }

    /// A search no longer wanted, because another photo is opened or because the Subject mask is turned off: it stops
    /// on the card, gives no mask, and leaves no map beside the photo.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_search_left_behind_flow() {
        let k = wanted();
        found_window!(k, root, photo, ui, _shot, now, names, open, maps, _export, button);
        let begin = || begin_search(&ui, &button);
        let end = end_searches;
        // a whole one, once the card is warm
        let mut whole = Duration::ZERO;
        for _ in 0..2 {
            begin();
            whole = end();
            assert_eq!(names(), [k.name]);
            crate::step(&ui, true);
            maps().iter().for_each(|m| std::fs::remove_file(m).unwrap());
        }
        let mut wrong = vec![];
        let mut check = |what: &str, fine: bool| {
            if !fine {
                wrong.push(what.to_owned());
            }
        };

        begin();
        crate::open_photo(&ui, root.join("other-00.png"));
        let left = end();
        check(
            "another photo: a map stays beside the one left",
            maps().is_empty(),
        );
        wait("the other photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.as_ref() != Some(&photo) && ui.opening.get() == ui.arrived.get()
        });
        check("another photo: it has a mask", now().masks.is_empty());
        open("scene-00.png");
        check("another photo: the one left has a mask", now().masks.is_empty());
        println!(
            "PROOF {}: a whole search takes {whole:?}, one left behind ends in {left:?}",
            k.name
        );

        if k.of == revela_ajustes::Found::Subject {
            // only this one takes long enough for the difference to be told
            check("another photo: the search went on to its end", left < whole / 2);
            begin();
            gtk::prelude::ActionGroupExt::activate_action(&ui.window, "subject-mask", None);
            check(
                "turned off: still looking",
                ui.masks.finding.get().is_none() && !ui.masks.status.is_visible(),
            );
            let off = end();
            check("turned off: the mask came", now().masks.is_empty());
            check("turned off: a map stays", maps().is_empty());
            check("turned off: the search went on to its end", off < whole / 2);
            println!("PROOF {}: turned off, the search ends in {off:?}", k.name);
            gtk::prelude::ActionGroupExt::activate_action(&ui.window, "subject-mask", None);

            // off and on at once, and asked for again: with the old search on the card, which stops when it can, and with all
            // of them waiting for it
            for waiting in [false, true] {
                let held = waiting.then(crate::found::hold);
                if waiting {
                    button.emit_clicked()
                } else {
                    begin()
                }
                for _ in 0..3 {
                    gtk::prelude::ActionGroupExt::activate_action(&ui.window, "subject-mask", None);
                    gtk::prelude::ActionGroupExt::activate_action(&ui.window, "subject-mask", None);
                    button.emit_clicked();
                }
                let there = crate::found::SEARCHES.load(Ordering::Relaxed);
                println!("PROOF off and on: {there} searches there, waiting: {waiting}");
                check(
                    "off and on: the old searches are not there any more",
                    !waiting || there == 4,
                );
                check(
                    "off and on: not looking",
                    ui.masks.finding.get().is_some() && ui.masks.status.is_visible(),
                );
                drop(held);
                end();
                check(
                    "off and on: not one mask and its map",
                    now().masks.len() == 1 && maps().len() == 1,
                );
                check(
                    "off and on: still looking",
                    ui.masks.finding.get().is_none() && !ui.masks.status.is_visible(),
                );
                crate::step(&ui, true);
                maps().iter().for_each(|m| std::fs::remove_file(m).unwrap());
            }
        }

        // another photo and this one again at once, and asked for again, with the old search still stopping
        // (it is held back: a photo takes longer to come than a search to stop)
        let held = crate::found::hold();
        button.emit_clicked();
        crate::open_photo(&ui, root.join("other-00.png"));
        crate::open_photo(&ui, photo.clone());
        wait("the photo again", Duration::from_secs(60), || {
            ui.opening.get() == ui.arrived.get()
        });
        check("the same photo again: it has a mask", now().masks.is_empty());
        button.emit_clicked();
        check(
            "the same photo again: not looking",
            ui.masks.finding.get().is_some() && crate::found::SEARCHES.load(Ordering::Relaxed) == 2,
        );
        drop(held);
        end();
        check(
            "the same photo again: not one mask and its map",
            ui.state.borrow().photo.as_ref() == Some(&photo) && now().masks.len() == 1 && maps().len() == 1,
        );
        crate::step(&ui, true);
        maps().iter().for_each(|m| std::fs::remove_file(m).unwrap());
        assert!(wrong.is_empty(), "{wrong:#?}");
        begin();
        end();
        assert_eq!(
            (names(), maps().len()),
            (vec![k.name.to_owned()], 1),
            "and the next one is as ever"
        );
    }

    /// The paste undone from its notice, with a photo on the screen whose sky was deleted since: the window has the
    /// sky again. And what the notice about the card says goes away once it is no longer so.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_paste_undone_flow() {
        let k = wanted();
        found_window!(k, root, photo, ui, _shot, now, names, open, maps, export, button);
        button.emit_clicked();
        wait("the mask", Duration::from_secs(60), || {
            ui.masks.finding.get().is_none() && !names().is_empty()
        });
        let mut dark = now();
        dark.masks[0].adjust.exposure = -1.5;
        crate::changed(&ui, dark.clone());
        crate::settle(&ui);
        // none chosen: the red that shows where a mask is stays off
        ui.masks.selected.set(None);
        let before = ui.picture.paintable();
        crate::request(&ui);
        // a picture may wait for others of the card
        let come = Duration::from_secs(60);
        wait("the picture with the sky", come, || {
            ui.picture.paintable() != before
        });
        let drawn = || {
            let t = ui.picture.paintable().and_downcast::<gdk::Texture>().unwrap();
            let mut bytes = vec![0; (t.width() * t.height() * 4) as usize];
            t.download(&mut bytes, t.width() as usize * 4);
            bytes
        };
        let (screen, file) = (drawn(), export(now()).pixels);
        paste_batch(
            &ui,
            &[photo.clone(), root.join("other-00.png")],
            &revela_ajustes::Edits {
                exposure: 0.3,
                ..Default::default()
            },
            &[revela_ajustes::Section::Light],
        );
        crate::masks_tool::remove(&ui, 0);
        wait("the picture without it", come, || drawn() != screen);
        open("other-00.png");
        open("scene-00.png");
        assert!(names().is_empty());
        let start = Instant::now();
        undo_batch(&ui);
        while drawn() != screen && start.elapsed() < come {
            settle(10);
        }
        let took = start.elapsed();
        println!("PROOF the picture came back after {} ms", took.as_millis());
        // for a sky that is drawn and then goes
        settle(1500);
        assert_eq!(now(), dark);
        let mut wrong = vec![];
        let mut check = |what: &str, fine: bool| {
            if !fine {
                wrong.push(what.to_owned());
            }
        };
        let back = drawn();
        let most = back.iter().zip(&screen).map(|(a, b)| a.abs_diff(*b)).max();
        println!(
            "PROOF the picture on the screen: {} and {} bytes, at most {most:?} levels apart",
            screen.len(),
            back.len()
        );
        check("the sky is not drawn", back == screen);
        // ten times the slowest of twenty laps with the software driver (1 s): our own design
        check("the picture took more than 10 s", took < Duration::from_secs(10));
        ui.masks.section.set_expanded(true);
        ui.masks.selected.set(Some(0));
        crate::set_sliders(&ui);
        check(
            "the panel says the sky's file is gone",
            !ui.masks.broken.is_visible(),
        );
        check("the sky is not in the file", export(now()).pixels == file);
        let says = |needle: &str| {
            let start = Instant::now();
            while !ui.notice.text().contains(needle) && start.elapsed() < Duration::from_secs(20) {
                settle(50);
            }
            ui.notice.text().to_string()
        };
        let export_one = |name: &str| {
            crate::export_to(
                &ui,
                &on_screen(&ui),
                root.join(name),
                crate::export::Format::Jpeg(80),
                Some(300),
                false,
                None,
            );
            says("Exportada")
        };
        let whole = export_one("whole.jpg");
        check(&format!("a whole file: {whole}"), whole == "Exportada: whole.jpg");

        // comes with a picture, which may wait for others of the card
        let notice_is = |there: bool| {
            let start = Instant::now();
            while ui.notice.is_visible() != there && start.elapsed() < come {
                settle(50);
            }
            settle(500);
            ui.notice.is_visible() == there
        };
        // the card refuses the photo, and then takes it
        let card = "A placa de vídeo";
        let give = |width: u32| {
            ui.state
                .borrow()
                .worker
                .set_photo(width, 2, 1, 0.0, false, vec![0.2; width as usize * 6])
        };
        give(1 << 20);
        crate::request(&ui);
        assert!(says(card).contains(card));
        give(64);
        crate::request(&ui);
        check("the notice stays over the photo the card took", notice_is(false));
        // it refuses the map: the picture comes without it, and the notice stays while that is so
        let good = ui.state.borrow().maps.clone();
        let refuse = || {
            let huge = revela_ajustes::Map {
                width: 1 << 20,
                height: 1,
                values: vec![255; 1 << 20],
            };
            ui.state.borrow_mut().maps = vec![(
                good.first().map_or("0123456789abcdef".into(), |m| m.0.clone()) + "x",
                std::sync::Arc::new(huge),
            )];
            let mut e = now();
            if let revela_ajustes::Shape::Map { map, .. } = &mut e.masks[0].shape {
                *map = ui.state.borrow().maps[0].0.clone();
            }
            crate::changed(&ui, e);
            // and it is still there once the picture without the map has come
            notice_is(true) && {
                settle(1000);
                ui.notice.is_visible() && ui.notice.text().contains(card)
            }
        };
        check("the notice of a map refused went away", refuse());
        ui.state.borrow_mut().maps = good.clone();
        crate::changed(&ui, dark.clone());
        check("the notice stays over the picture with its map", notice_is(false));
        // the mask of a map refused is deleted: nothing is missing any more
        check("the notice of a map refused went away, again", refuse());
        crate::masks_tool::remove(&ui, 0);
        check("the notice stays with the mask gone", notice_is(false));
        check(
            "no file goes out with the mask gone",
            ui.state
                .borrow()
                .worker
                .export(now(), Some(300))
                .recv_timeout(Duration::from_secs(120))
                .unwrap()
                .is_ok(),
        );

        // a file that goes out without the sky says so
        EditsFile::new(&photo, &data_dir()).save(&dark).unwrap();
        for map in maps() {
            std::fs::remove_file(map).unwrap();
        }
        open("other-00.png");
        open("scene-00.png");
        let short = export_one("short.jpg");
        check(
            &format!("a file short of its sky: {short}"),
            short.contains(&format!("Exportada sem a máscara {}", k.name)),
        );
        assert!(wrong.is_empty(), "{wrong:#?}");
        close(&ui);
        println!(
            "PROOF a paste undone brings back the sky on the screen and in the file, and the notices say what is so"
        );
    }

    /// A photo whose sky has no map any more: opening it says so once, and the export of many photos says which
    /// went out without a mask of theirs. And a paste that could not be saved is what the person reads.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_masks_left_out_flow() {
        use crate::masks_tool;
        let k = wanted();
        found_window!(k, root, photo, ui, shot, now, names, open, maps, export, button);
        button.emit_clicked();
        wait("the mask", Duration::from_secs(120), || {
            ui.masks.finding.get().is_none()
        });
        masks_tool::commit(&ui, |e| e.masks[0].name = "Outro nome".into());
        assert!(!ui.notice.is_visible());
        let (file, kept) = (maps().remove(0), root.join("kept"));
        std::fs::rename(&file, &kept).unwrap();
        open("scene-00.png");
        shot("aberta-sem-mapa");
        let told = (ui.notice.is_visible(), ui.notice.text());

        std::fs::create_dir(root.join("out")).unwrap();
        let batch = crate::export::Batch {
            photos: vec![root.join("other-00.png"), photo.clone()],
            dir: root.join("out"),
            format: crate::export::Format::Jpeg(90),
            keep_gps: false,
            color: None,
        };
        crate::batch_export::start(&ui, batch, Some(300));
        wait("the batch", Duration::from_secs(120), || !ui.export_bar.running());
        shot("lote");
        let said = ui.bar_text.text();
        println!("PROOF opening: {told:?}; the batch: {said:?}");
        assert!(told.0 && told.1.contains("uma máscara que não pode ser mostrada"));
        assert!(said.starts_with("2 fotos exportadas") && said.contains("1 saiu sem alguma máscara"));
        assert!(ui.export_bar.failed.is_visible());
        ui.export_bar.failed.emit_clicked();
        settle(500);
        let list = gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Window>().ok())
            .find(|w| w.is_visible() && w.transient_for().is_some())
            .expect("the list of photos");
        if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
            picture(&list, &std::ffi::OsString::from(format!("{name}-lista.png")));
        }
        list.close();

        // the mask deleted, or its file put back: nothing is said any more
        crate::masks_tool::remove(&ui, 0);
        assert!(!ui.notice.is_visible() && names().is_empty());
        crate::step(&ui, true);
        settle(1500);
        open("scene-00.png");
        assert!(ui.notice.is_visible());
        std::fs::rename(&kept, &file).unwrap();
        open("scene-00.png");
        assert!(!ui.notice.is_visible() && names() == ["Outro nome"]);

        // maps the card has no room for: said, and the ones that fit come back with the next picture
        let wide = revela_ajustes::Map {
            width: 1 << 20,
            height: 1,
            values: vec![0; 1 << 20],
        };
        ui.state
            .borrow()
            .worker
            .set_maps(vec![("wide".into(), std::sync::Arc::new(wide))]);
        wait("the notice", Duration::from_secs(30), || ui.notice.is_visible());
        assert!(
            ui.notice
                .text()
                .starts_with("A placa de vídeo não deu conta da foto"),
            "{}",
            ui.notice.text()
        );
        assert_eq!(ui.state.borrow().maps_sent, None);
        crate::request(&ui);
        settle(500);
        assert_eq!(ui.state.borrow().maps_sent.as_ref().map(Vec::len), Some(1));
        let bare = export(revela_ajustes::Edits::default());
        let mut dark = now();
        dark.masks[0].adjust.exposure = -2.0;
        assert_ne!(export(dark).pixels, bare.pixels, "the sky is on the card again");

        // a paste from a photo of skies alone: the masks here stay, and it is said; when the edits cannot be saved, that is said
        let from = revela_ajustes::Edits {
            exposure: 0.3,
            ..now()
        };
        let paste = |exposure: f32| {
            crate::copy::copy(
                &ui,
                revela_ajustes::Edits {
                    exposure,
                    ..from.clone()
                },
                revela_ajustes::Section::ALL.to_vec(),
            );
            crate::copy::paste(&ui);
            ui.notice.text().to_string()
        };
        let said = paste(0.3);
        assert!(
            said.contains("não foram junto") && said.contains("ficaram como estavam"),
            "{said}"
        );
        assert_eq!(names(), ["Outro nome"]);
        let edits = root.join(".revela").join("scene-00.png.revela");

        // edits that cannot be read: it is said, and the first slider moved or star given keeps the old file aside, whole
        let unknown = b"version = 3\n[edits]\n[[edits.masks]]\nname = \"x\"\n[edits.masks.shape]\nkind = \"map\"\nof = \"cloud\"\nmap = \"0123456789abcdef\"\n".as_slice();
        let bad = [
            b"version = 1\n[edits]\nexpos".as_slice(),
            b"\xff\xfe\x00\x80",
            unknown,
        ];
        let copies = || {
            std::fs::read_dir(root.join(".revela"))
                .unwrap()
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("scene-00.png.revela.unread")
                })
                .count()
        };
        for (i, (old, star)) in bad
            .iter()
            .flat_map(|old| [(*old, false), (*old, true)])
            .enumerate()
        {
            // bytes of its own each time: the copy of the time before is not taken for this one's
            let old = &[old, format!("\n# {i}").as_bytes()].concat()[..];
            // what the window has just changed would be written over it
            revela_ajustes::wait_for_writes();
            std::fs::write(&edits, old).unwrap();
            open("other-00.png");
            open("scene-00.png");
            let said = ui.notice.text().to_string();
            assert!(
                said.contains("ela abre sem eles. Na primeira mudança") && now() == Default::default(),
                "{said}"
            );
            assert_eq!(std::fs::read(&edits).unwrap(), old, "opening writes nothing");
            if star {
                let three: super::Change = Arc::new(|m| m.stars = 3);
                crate::mark_open(&ui, &three);
            } else {
                crate::changed(
                    &ui,
                    revela_ajustes::Edits {
                        exposure: 0.5,
                        ..Default::default()
                    },
                );
                crate::settle(&ui);
            }
            revela_ajustes::wait_for_writes();
            let n = i + 1;
            let aside = root.join(".revela").join(if n == 1 {
                "scene-00.png.revela.unread".into()
            } else {
                format!("scene-00.png.revela.unread-{n}")
            });
            assert_eq!(std::fs::read(&aside).unwrap(), old, "{}", aside.display());
            assert_eq!(copies(), n, "one each time, and no more");
            let (kept, marks) = EditsFile::new(&photo, &data_dir()).load_all().unwrap();
            assert_eq!(
                (kept.exposure, marks.stars),
                if star { (0.0, 3) } else { (0.5, 0) }
            );
        }
        println!(
            "PROOF edits that cannot be read are said, and kept aside whole by the first change, a slider or a star"
        );
        // edits not reached (here, a folder in their place) stay as they are: said on opening, and at the change that is not written
        std::fs::remove_file(&edits).unwrap();
        std::fs::create_dir(&edits).unwrap();
        open("other-00.png");
        open("scene-00.png");
        let said = ui.notice.text().to_string();
        assert!(said.contains("o arquivo fica como está"), "{said}");
        crate::changed(
            &ui,
            revela_ajustes::Edits {
                exposure: 0.5,
                ..Default::default()
            },
        );
        crate::settle(&ui);
        let not_kept = || {
            ui.notice
                .text()
                .starts_with("Os ajustes não puderam ser guardados")
        };
        wait("the notice", Duration::from_secs(20), not_kept);
        assert!(edits.is_dir());
        std::fs::remove_dir(&edits).unwrap();
        println!(
            "PROOF edits that were not reached are said on opening, and a change is said not to be kept"
        );
        std::fs::write(&edits, "version = 99\n").unwrap();
        paste(0.6);
        wait(
            "the notice, over what the paste said",
            Duration::from_secs(20),
            not_kept,
        );
        println!(
            "PROOF a mask that cannot be shown is told on opening and in the batch; a save that failed is what is read"
        );
        // of a later version, they will never be written: said twice more, and the window goes
        for _ in 0..2 {
            ui.window.close();
            wait("the answer", Duration::from_secs(20), || ui.writing.get() == 0);
            settle(500);
            assert!(ui.window.is_visible() && not_kept());
        }
        close(&ui);
        assert_eq!(std::fs::read_to_string(&edits).unwrap(), "version = 99\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// People too small for the network, on the RAW that `REVELA_PROBE_RAW` names: what is marked as a person is one, or it
    /// is said that nobody was found. Not one of the flows while it is not so.
    #[test]
    #[ignore = "needs a RAW with small people, a display of its own and a GPU"]
    fn people_too_small_for_the_network() {
        let k = PERSON;
        found_window!(
            k, root, _photo, ui, shot, _now, names, open, _maps, _export, button
        );
        let raw = std::env::var("REVELA_PROBE_RAW").expect("REVELA_PROBE_RAW");
        std::fs::copy(raw, root.join("raw-00.NEF")).unwrap();
        open("raw-00.NEF");
        button.emit_clicked();
        wait("the search", Duration::from_secs(120), || {
            ui.masks.finding.get().is_none()
        });
        settle(1500);
        shot("pessoa");
        let st = ui.state.borrow();
        let Some((_, map)) = st.maps.first() else {
            let said = ui.masks.status_text.text();
            assert_eq!(
                (names().len(), said.as_str()),
                (0, "Nenhuma pessoa foi encontrada nesta foto.")
            );
            return;
        };
        let (w, h) = (map.width as usize, map.height as usize);
        let on: Vec<usize> = (0..w * h).filter(|i| map.values[*i] > 127).collect();
        // where the two of them are in it, in parts of each side
        let there = |i: &&usize| {
            let (x, y) = ((*i % w) as f32 / w as f32, (*i / w) as f32 / h as f32);
            (0.18..0.32).contains(&x) && (0.5..0.62).contains(&y)
        };
        let of_them = on.iter().filter(there).count() as f32 / on.len() as f32;
        let part = on.len() as f32 / (w * h) as f32 * 100.0;
        println!("PROOF {part:.3}% of the photo is marked, {of_them:.2} of it on people");
        assert!(of_them > 0.5, "something else is marked as a person");
    }

    /// The sky against the camera's lens correction, on the RAW with a calibration and a sky that
    /// `REVELA_PROBE_RAW` names: a search asked for before the switch gives the sky of the photo that is there
    /// after it; a sky found before says so and does nothing after, in the window as in the export; another can
    /// be found beside it; and each comes back with its own way of opening the photo, from the disk too.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own, a GPU and a RAW with a calibration"]
    fn the_sky_and_the_lens_flow() {
        let k = wanted();
        found_window!(k, root, _photo, ui, _shot, now, names, open, maps, export, button);
        std::fs::copy(
            std::env::var("REVELA_PROBE_RAW").expect("REVELA_PROBE_RAW"),
            root.join("raw-00.ARW"),
        )
        .unwrap();
        open("raw-00.ARW");
        assert!(ui.state.borrow().lens_calibration, "a RAW with a calibration");
        let plain_size = ui.state.borrow().size;
        let lens = |on: bool| {
            let mut e = now();
            e.lens.camera = on;
            crate::changed(&ui, e);
            crate::settle(&ui);
            assert!(
                ui.opening.get() != ui.arrived.get(),
                "the photo is being opened again"
            );
        };
        let arrived = || {
            wait("the photo again", Duration::from_secs(120), || {
                ui.opening.get() == ui.arrived.get() && ui.masks.finding.get().is_none()
            })
        };
        let ways = || {
            now()
                .masks
                .iter()
                .map(|m| matches!(m.shape, revela_ajustes::Shape::Map { corrected: true, .. }))
                .collect::<Vec<_>>()
        };
        let shown = || {
            now()
                .masks
                .iter()
                .map(|m| !crate::found::broken(&ui, m))
                .collect::<Vec<_>>()
        };
        let bright = |masks: Vec<revela_ajustes::Mask>| {
            masks
                .into_iter()
                .map(|mut m| {
                    m.adjust.exposure = -2.0;
                    m
                })
                .collect::<Vec<_>>()
        };

        // the answer is there, waiting, when the switch is made: it is of the photo that is about to go
        button.emit_clicked();
        let started = Instant::now();
        while maps().is_empty() && started.elapsed() < Duration::from_secs(120) {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(500));
        lens(true);
        arrived();
        assert_eq!(
            (names(), ways(), shown()),
            (vec![k.name.to_owned()], vec![true], vec![true]),
            "{}",
            ui.masks.status_text.text()
        );
        let size = ui.state.borrow().size;
        println!("PROOF the photo went from {plain_size:?} to {size:?}, and the sky found is of the second");
        assert_ne!(size, plain_size);
        {
            let st = ui.state.borrow();
            assert!(st.maps.len() == 1 && (st.maps[0].1.width, st.maps[0].1.height) == size);
        }

        // switched back: that sky is of the other photo, and says so; the picture and the file go without it
        lens(false);
        arrived();
        assert_eq!((ways(), shown()), (vec![true], vec![false]));
        ui.masks.selected.set(Some(0));
        crate::set_sliders(&ui);
        assert!(
            ui.masks.broken.is_visible()
                && ui
                    .masks
                    .broken
                    .text()
                    .contains("a correção da lente da câmera mudou"),
            "{}",
            ui.masks.broken.text()
        );
        let strong = |keep: &[usize]| revela_ajustes::Edits {
            masks: bright(
                now()
                    .masks
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| keep.contains(i))
                    .map(|(_, m)| m.clone())
                    .collect(),
            ),
            ..now()
        };
        assert_eq!(export(strong(&[0])).pixels, export(strong(&[])).pixels);

        // another beside it: this one works, and nothing of the first gets in its way
        button.emit_clicked();
        arrived();
        assert_eq!(
            (names().len(), ways(), shown(), maps().len()),
            (2, vec![true, false], vec![false, true], 2)
        );
        settle(500);
        assert_eq!(ui.state.borrow().maps_sent.as_ref().map(Vec::len), Some(1));
        assert_ne!(export(strong(&[1])).pixels, export(strong(&[])).pixels);
        assert_eq!(export(strong(&[0, 1])).pixels, export(strong(&[1])).pixels);

        // opened again, the one of the other way is left on the disk, and comes when the photo is opened that way
        settle(1500);
        open("other-00.png");
        open("raw-00.ARW");
        assert_eq!((shown(), ui.state.borrow().maps.len()), (vec![false, true], 1));
        lens(true);
        arrived();
        assert_eq!((shown(), ui.state.borrow().maps.len()), (vec![true, false], 2));
        settle(500);
        assert_ne!(export(strong(&[0])).pixels, export(strong(&[])).pixels);
        assert_eq!(export(strong(&[0, 1])).pixels, export(strong(&[0])).pixels);
        println!("PROOF each sky shows with its own way of opening the photo, in the window and in the file");
        close(&ui);
    }

    /// What is said when a mask of the sky cannot be shown (its map is gone or cut short) or found (the program's
    /// files are not there), with everything else going on.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_sky_that_cannot_be_flow() {
        use crate::masks_tool::{self, Kind};
        let k = wanted();
        found_window!(k, root, photo, ui, shot, now, names, open, maps, export, button);
        button.emit_clicked();
        wait("the mask", Duration::from_secs(120), || {
            ui.masks.finding.get().is_none()
        });
        let radial = revela_ajustes::Mask {
            name: "Radial 1".into(),
            ..Default::default()
        };
        masks_tool::commit(&ui, |e| e.masks.push(radial));
        // a map deleted from outside: the mask says so and shows nothing, the other mask and the edits go on
        let file = maps().remove(0);
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
        open("scene-00.png");
        assert_eq!(names(), [k.name, "Radial 1"]);
        ui.masks.section.set_expanded(true);
        ui.masks.selected.set(Some(0));
        crate::set_sliders(&ui);
        crate::request(&ui);
        assert!(
            ui.masks.broken.is_visible() && !ui.masks.detail.is_visible() && !masks_tool::brush_active(&ui)
        );
        let why = ui.masks.broken.text();
        assert!(
            why.contains("o arquivo com o desenho dela") && why.contains(&format!("use {} de novo", k.name)),
            "{why}"
        );
        let radial = now().masks[1].clone();
        assert_eq!(
            export(now()).pixels,
            export(revela_ajustes::Edits {
                masks: vec![radial],
                ..now()
            })
            .pixels
        );
        shot("sem-mapa");
        ui.masks.selected.set(Some(1));
        crate::set_sliders(&ui);
        assert!(!ui.masks.broken.is_visible() && ui.masks.detail.is_visible());
        std::fs::write(&file, &bytes).unwrap();
        open("scene-00.png");
        assert_eq!(ui.state.borrow().maps.len(), 1, "put back, it is a mask again");
        crate::masks_tool::remove(&ui, 0);
        open("scene-00.png");
        assert_eq!(
            maps(),
            std::slice::from_ref(&file),
            "undo may still bring back the mask"
        );
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(31 * 24 * 60 * 60);
        for old in [&file, &file.with_extension("unnamed")] {
            std::fs::File::open(old).unwrap().set_modified(long_ago).unwrap();
        }
        open("scene-00.png");
        assert!(
            maps().is_empty(),
            "a map no mask named for a month goes when the photo is opened"
        );

        // the program's files are not there: said in words, nothing written, the rest goes on
        // SAFETY: the threads this program started read no environment while it is changed.
        unsafe { std::env::set_var("REVELA_MASKSDIR", root.join("nothing")) };
        let before = now();
        button.emit_clicked();
        wait("the answer", Duration::from_secs(60), || {
            ui.masks.finding.get().is_none()
        });
        assert!(
            ui.masks.status.is_visible()
                && !ui.masks.wheel.is_visible()
                && ui.masks.status_text.text().contains("Instale o Revela de novo"),
            "{}",
            ui.masks.status_text.text()
        );
        assert!(now() == before && maps().is_empty() && button.is_sensitive());
        ui.masks.section.set_expanded(true);
        shot("falha");
        masks_tool::add(&ui, Kind::Brush);
        assert_eq!(names(), ["Radial 1", "Pincel 1"]);
        println!(
            "PROOF a mask whose map is gone, and a sky that cannot be looked for, are said in words and leave the rest going"
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A disk that takes two seconds for each write: the window goes on answering through a slider, an undo and the map
    /// of a mask, the last change is what stays, closing loses nothing, and a write that fails is said.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_slow_disk_flow() {
        const SLOW: Duration = Duration::from_secs(2);
        let k = wanted();
        found_window!(k, root, photo, ui, _shot, now, names, open, maps, _export, button);
        let on_disk = || {
            EditsFile::new(&photo, &data_dir())
                .load()
                .unwrap()
                .unwrap_or_default()
        };
        let longest = Rc::new(Cell::new(Duration::ZERO));
        let tick = {
            let (longest, last) = (longest.clone(), Cell::new(Instant::now()));
            glib::timeout_add_local(Duration::from_millis(10), move || {
                longest.set(longest.get().max(last.replace(Instant::now()).elapsed()));
                glib::ControlFlow::Continue
            })
        };
        let measure = |what: &str, act: &dyn Fn()| {
            settle(100);
            longest.set(Duration::ZERO);
            act();
            settle(300);
            println!(
                "PROOF the longest pause of the window with {what}: {} ms",
                longest.get().as_millis()
            );
            longest.get()
        };
        revela_ajustes::slow_disk::set(&root, SLOW);
        let bright = |exposure: f32| revela_ajustes::Edits {
            exposure,
            ..Default::default()
        };
        let mut pauses = vec![measure("a slider", &|| {
            for i in 1..=5 {
                crate::changed(&ui, bright(i as f32 / 10.0));
                crate::settle(&ui);
            }
        })];
        pauses.push(measure("an undo", &|| crate::step(&ui, true)));
        assert_eq!((on_disk(), now()), (bright(0.4), bright(0.4)));
        pauses.push(measure("a mask found", &|| {
            button.emit_clicked();
            wait("the mask", Duration::from_secs(120), || {
                ui.masks.finding.get().is_none()
            });
        }));
        assert_eq!((names(), maps().len()), (vec![k.name.to_owned()], 1));
        assert!(on_disk() == now(), "the mask is in the file");
        // the pictures of the window itself take well under a quarter of the disk's time
        assert!(pauses.iter().all(|p| *p < SLOW / 4), "{pauses:?}");

        // the folder that takes no more edits, neither the photo's nor the data one
        let edits = root.join(".revela/scene-00.png.revela");
        std::fs::remove_file(&edits).unwrap();
        std::fs::create_dir_all(edits.join("x")).unwrap();
        crate::changed(&ui, bright(0.8));
        crate::settle(&ui);
        wait("the notice", Duration::from_secs(20), || ui.notice.is_visible());
        assert!(
            ui.notice
                .text()
                .starts_with("Os ajustes não puderam ser guardados."),
            "{}",
            ui.notice.text()
        );
        std::fs::remove_dir_all(&edits).unwrap();

        // another photo, and the window closed, right after a change: both are kept
        crate::changed(&ui, bright(0.1));
        open("other-00.png");
        assert_eq!(on_disk(), bright(0.1));
        crate::changed(&ui, bright(0.9));
        // the disk is waited for, and the other windows go on
        let closing = measure("a window that closes", &|| ui.window.close());
        assert!(
            ui.window.is_visible(),
            "the write is still on its way, and may fail"
        );
        assert!(closing < SLOW / 4, "{closing:?}");
        tick.remove();
        wait("the end of the window", Duration::from_secs(20), || {
            !ui.window.is_visible() && crate::CLOSING.load(Ordering::Relaxed) == 0
        });
        let text = std::fs::read_to_string(root.join(".revela/other-00.png.revela")).unwrap();
        assert!(text.contains("0.9"), "written when the window has closed: {text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What was asked to be written is, and the window knows how it went.
    fn written(ui: &Rc<crate::Ui>) {
        wait("the writes", Duration::from_secs(120), || ui.writing.get() == 0);
    }

    fn paste_batch(
        ui: &Rc<crate::Ui>,
        photos: &[PathBuf],
        from: &revela_ajustes::Edits,
        sections: &[revela_ajustes::Section],
    ) {
        crate::copy::paste_batch(ui, photos, from, sections);
        written(ui);
    }

    fn undo_batch(ui: &Rc<crate::Ui>) {
        crate::copy::undo_batch(ui);
        written(ui);
    }

    /// What `ask` gives when it was read.
    fn given<T: 'static>(ask: impl FnOnce(Box<dyn FnOnce(T)>)) -> T {
        let came = Rc::new(RefCell::new(None));
        let gives = came.clone();
        ask(Box::new(move |one| _ = gives.replace(Some(one))));
        wait("the edits read", Duration::from_secs(120), || {
            came.borrow().is_some()
        });
        came.take().unwrap()
    }

    fn source(ui: &Rc<crate::Ui>) -> revela_ajustes::Edits {
        given(|then| crate::copy::source(ui, move |_, edits| then(edits)))
    }

    type Dialog = fn(&Rc<crate::Ui>, Box<dyn FnOnce(gtk::Window)>);

    fn asked(ui: &Rc<crate::Ui>, dialog: Dialog) -> gtk::Window {
        given(|then| dialog(ui, then))
    }

    /// The marks given are written, or known not to be.
    fn marks_known(ui: &Rc<crate::Ui>) {
        wait("the marks", Duration::from_secs(120), || {
            ui.marking.borrow().is_empty()
        });
        settle(300);
    }

    /// A photo taken away by another program with the last ones selected: the grid follows, and the selection stays with the same
    /// photos. So does the folder itself, taken off the list.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_photo_deleted_with_the_last_selected_flow() {
        let (ui, root) = window_with_the_bar("pt");
        let lib = &ui.library;
        crate::show_view(&ui, true);
        make_plain(&root, 4);
        wait("the four", Duration::from_secs(60), || lib.sequence().len() == 4);
        settle(1000);
        lib.selection.unselect_all();
        lib.selection.select_item(3, false);
        std::fs::remove_file(root.join("cull-01.jpg")).unwrap();
        wait("the three", Duration::from_secs(20), || lib.store.n_items() == 3);
        settle(500);
        assert_eq!(lib.selected_paths(), [root.join("cull-03.jpg")]);
        _ = crate::on_key(&ui, gdk::Key::_4, gdk::ModifierType::empty());
        marks_known(&ui);
        assert_eq!(lib.item_at(&root.join("cull-03.jpg")).unwrap().marks.stars, 4);
        lib.selection.select_all();
        lib.show_folder(None);
        assert_eq!(lib.store.n_items(), 0);
        assert!(lib.selected_paths().is_empty());
        close(&ui);
    }

    /// Marks with a card that does not answer: they are on the screen at once, in every view, and the window goes on; the
    /// last one given is the one that stays. One that cannot be written goes back, and the person knows of which photo.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_marks_and_the_card_flow() {
        use revela_ajustes::slow_disk;
        const HELD: Duration = Duration::from_secs(3);
        const LATER: &str = "version = 99\n";
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        for n in 2..5 {
            std::fs::copy(root.join("cull-01.jpg"), root.join(format!("cull-0{n}.jpg"))).unwrap();
        }
        let hidden = root.join(revela_ajustes::FOLDER);
        std::fs::create_dir_all(&hidden).unwrap();
        let none = gdk::ModifierType::empty();
        let key = |k| _ = crate::on_key(&ui, k, none);
        let lib = &ui.library;
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || lib.store.n_items() == 5);
        settle(1500);
        let photos: Vec<PathBuf> = lib.sequence().into_iter().map(|i| i.path).collect();
        let name = |n: usize| photos[n].file_name().unwrap().to_string_lossy().into_owned();
        let on_disk = |n: usize| EditsFile::new(&photos[n], &data_dir()).load_marks().unwrap();
        let shown = |n: usize| lib.item_at(&photos[n]).unwrap().marks;
        let stars = |of: &dyn Fn(usize) -> Marks| (0..5).map(|n| of(n).stars).collect::<Vec<_>>();
        let hold = || slow_disk::set_reads(&root, HELD);
        let let_go = || slow_disk::set_reads(&root, Duration::ZERO);
        let later = |n: usize| {
            let at = hidden.join(format!("{}.revela", name(n)));
            std::fs::write(at, LATER).unwrap();
        };
        let good = |n: usize| std::fs::remove_file(hidden.join(format!("{}.revela", name(n)))).unwrap();
        let wrong = RefCell::new(vec![]);
        let quick = |what: &str, act: &dyn Fn()| {
            let start = Instant::now();
            act();
            let took = start.elapsed();
            println!("PROOF {what}: the window stood still for {took:.1?}");
            // the third of one read is far more than the window needs (our own design)
            if took > HELD / 3 {
                wrong.borrow_mut().push(format!("{what}: {took:.1?}"));
            }
        };
        crate::open_photo(&ui, photos[2].clone());
        wait("the photo", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        ui.strip.set_items(lib.sequence(), &photos[2]);

        // ----- with the reads held, each place where marks are given
        hold();
        quick("a mark in Revelar", &|| key(gdk::Key::_2));
        assert_eq!(ui.strip.marks_of(&photos[2]).unwrap().stars, 2);
        settle(500);
        assert!(slow_disk::reads(&root) > 0 && !ui.marking.borrow().is_empty());
        crate::show_view(&ui, true);
        lib.selection.select_all();
        quick("several in the Library", &|| key(gdk::Key::_3));
        assert_eq!(stars(&shown), [3; 5]);
        quick("again", &|| key(gdk::Key::_5));
        quick("and again", &|| key(gdk::Key::_4));
        assert_eq!(stars(&shown), [4; 5]);
        quick("the Cull", &|| {
            key(gdk::Key::c);
            key(gdk::Key::x);
            key(gdk::Key::_1);
        });
        assert_eq!(ui.cull.place(), Some((3, 5)), "it goes on before it is known");
        key(gdk::Key::Escape);
        assert_eq!((shown(0).flag, shown(1).stars), (Flag::Rejected, 1));
        lib.selection.select_all();
        quick("the Compare", &|| {
            _ = crate::on_key(&ui, gdk::Key::C, gdk::ModifierType::SHIFT_MASK);
            assert!(crate::in_compare(&ui));
            key(gdk::Key::p);
            key(gdk::Key::Escape);
        });
        lib.selection.select_all();
        quick("the Survey", &|| {
            key(gdk::Key::n);
            assert!(crate::in_survey(&ui));
            key(gdk::Key::_7);
            key(gdk::Key::Escape);
        });
        let given: Vec<Marks> = (0..5).map(shown).collect();
        assert!(given.iter().any(|m| m.flag == Flag::Picked) && given.iter().any(|m| m.label.is_some()));
        let_go();
        marks_known(&ui);
        assert_eq!(
            (0..5).map(on_disk).collect::<Vec<_>>(),
            given,
            "in the order they were given"
        );
        assert_eq!((0..5).map(shown).collect::<Vec<_>>(), given);
        assert!(wrong.borrow().is_empty(), "{:#?}", wrong.borrow());

        // ----- the ones that cannot be written
        let told = || {
            let all = crate::ANNOUNCED.take();
            let of_marks = all.into_iter().filter(|(_, text)| text.contains("marca"));
            of_marks.map(|(_, text)| text).collect::<Vec<_>>()
        };
        let not_marked = |names: &str| format!("Não foi possível gravar a marca.\n{names}\n");
        for n in [0, 1, 3] {
            good(n);
            later(n);
        }
        lib.load(root.clone());
        settle(1500);
        let before = shown(0);
        lib.selection.select_all();
        key(gdk::Key::c);
        told();
        key(gdk::Key::_3);
        assert_eq!((shown(0).stars, ui.cull.place()), (3, Some((2, 5))));
        marks_known(&ui);
        assert_eq!(shown(0), before, "it goes back to what it was");
        assert!(
            ui.cull.told().starts_with(&not_marked(&name(0))),
            "{}",
            ui.cull.told()
        );
        assert_eq!(told(), [ui.cull.told()]);
        key(gdk::Key::_3);
        marks_known(&ui);
        let two = format!("{}, {}", name(0), name(1));
        assert!(
            ui.cull.told().starts_with(&not_marked(&two)),
            "{}",
            ui.cull.told()
        );
        assert_eq!(told(), [ui.cull.told()]);
        // one that is written, and the arrows, leave it there
        key(gdk::Key::_3);
        marks_known(&ui);
        key(gdk::Key::Left);
        assert!(
            ui.cull.told().starts_with(&not_marked(&two)),
            "{}",
            ui.cull.told()
        );
        assert_eq!((on_disk(2).stars, told()), (3, vec![]));
        // out: those photos take a mark
        good(0);
        good(1);
        for (n, left) in [(0, Some(name(1))), (1, None)] {
            while ui.cull.place() != Some((n + 1, 5)) {
                key(gdk::Key::Left);
            }
            key(gdk::Key::_2);
            marks_known(&ui);
            let said = ui.cull.told();
            assert_eq!(said.contains("marca."), left.is_some(), "{said}");
            assert!(
                left.is_none_or(|left| said.starts_with(&not_marked(&left))),
                "{said}"
            );
        }
        // out: the view is left. Three in a hurry are heard once
        for n in [0, 1] {
            good(n);
            later(n);
        }
        key(gdk::Key::Left);
        key(gdk::Key::Left);
        assert_eq!(ui.cull.place(), Some((1, 5)));
        hold();
        told();
        for _ in 0..4 {
            key(gdk::Key::_1);
        }
        let_go();
        marks_known(&ui);
        let three = format!("{}, {}, {}", name(0), name(1), name(3));
        assert!(
            ui.cull.told().starts_with(&not_marked(&three)),
            "{}",
            ui.cull.told()
        );
        assert_eq!(told(), [ui.cull.told()]);
        key(gdk::Key::Escape);
        lib.selection.select_all();
        key(gdk::Key::c);
        assert!(!ui.cull.told().contains("marca."), "{}", ui.cull.told());

        // ----- the view is left before it is known: it is said where the person is
        hold();
        key(gdk::Key::_5);
        key(gdk::Key::Escape);
        assert!(crate::in_library(&ui));
        let_go();
        marks_known(&ui);
        let said = lib.status.text();
        let begins = format!("Não foi possível gravar as marcas de 1 foto(s).\n{}\n", name(0));
        assert!(said.contains(&begins), "{said}");
        assert!(
            matches!(&told()[..], [heard] if heard.starts_with(&begins) && said.ends_with(heard)),
            "{said}"
        );
        crate::open_photo(&ui, photos[1].clone());
        wait("the photo", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        // the opening says that its edits are of a later version, before the key and not over what comes of it
        wait("what the opening says", Duration::from_secs(20), || {
            let of_it =
                |text: &str| text.starts_with("Os ajustes guardados desta foto não puderam ser lidos");
            crate::ANNOUNCED.with_borrow(|all| all.iter().any(|(_, text)| of_it(text)))
        });
        assert_eq!(told(), [ui.notice.text().as_str()]);
        key(gdk::Key::_5);
        marks_known(&ui);
        let said = ui.notice.text();
        assert!(said.starts_with("As marcas não puderam ser guardadas."), "{said}");
        assert!(!said.contains(&name(1)), "of the one on the screen: {said}");
        assert_eq!(told(), [said.as_str()]);
        assert_ne!(ui.strip.marks_of(&photos[1]).unwrap().stars, 5);
        hold();
        key(gdk::Key::_5);
        crate::open_photo(&ui, photos[2].clone());
        let_go();
        marks_known(&ui);
        wait("the photo", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        let said = ui.notice.text();
        let begins = format!("As marcas não puderam ser guardadas.\n{}\n", name(1));
        assert!(said.starts_with(&begins), "{said}");
        // under why the photo asked for after it did not open
        crate::open_photo(&ui, photos[1].clone());
        wait("the photo", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        hold();
        key(gdk::Key::_5);
        let none_there = root.join("none.jpg");
        crate::open_photo(&ui, none_there);
        let_go();
        marks_known(&ui);
        wait("the photo that is not there", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        settle(500);
        let said = ui.notice.text();
        assert!(ui.state.borrow().not_opened.is_some());
        assert!(!said.starts_with("As marcas"), "{said}");
        assert!(said.contains(begins.trim_end()), "{said}");

        // ----- the window asked to close waits for them: it stays to say it, and goes when they are written
        crate::show_view(&ui, true);
        settle(1500);
        lib.selection.select_all();
        hold();
        key(gdk::Key::_1);
        ui.window.close();
        settle(300);
        assert!(!ui.closed.get());
        let_go();
        marks_known(&ui);
        settle(1000);
        assert!(!ui.closed.get(), "it stays");
        let said = lib.status.text();
        let begins = format!(
            "Não foi possível gravar as marcas de 3 foto(s).\n{}, {}, {}\n",
            name(0),
            name(1),
            name(3)
        );
        assert!(said.contains(&begins), "{said}");
        for n in [0, 1, 3] {
            good(n);
        }
        hold();
        key(gdk::Key::_2);
        ui.window.close();
        settle(300);
        assert!(!ui.closed.get());
        let_go();
        wait("the window goes", Duration::from_secs(60), || ui.closed.get());
        assert_eq!(stars(&on_disk), [2; 5]);
    }

    /// Marks that fail among others that are written: each is said, of its photo, until that mark is given again.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_marks_lost_among_others_flow() {
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        for n in 2..5 {
            std::fs::copy(root.join("cull-01.jpg"), root.join(format!("cull-0{n}.jpg"))).unwrap();
        }
        let hidden = root.join(revela_ajustes::FOLDER);
        std::fs::create_dir_all(&hidden).unwrap();
        let lib = &ui.library;
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || lib.store.n_items() == 5);
        settle(1500);
        let key = |k| _ = crate::on_key(&ui, k, gdk::ModifierType::empty());
        let photos: Vec<PathBuf> = lib.sequence().into_iter().map(|i| i.path).collect();
        let name = |n: usize| photos[n].file_name().unwrap().to_string_lossy().into_owned();
        let on_disk = |n: usize| EditsFile::new(&photos[n], &data_dir()).load_marks().unwrap();
        let told = || {
            let all = crate::ANNOUNCED.take();
            let of_marks = all.into_iter().filter(|(_, text)| text.contains("marca"));
            of_marks.map(|(_, text)| text).collect::<Vec<_>>()
        };
        // a mark of this photo that cannot be written, with those after it written
        let lost = |n: usize, mark: gdk::Key| {
            let at = hidden.join(format!("{}.revela", name(n)));
            let was = std::fs::read(&at).ok();
            std::fs::write(&at, "version = 99\n").unwrap();
            key(mark);
            revela_ajustes::later(&photos[n], move || match was {
                Some(was) => std::fs::write(&at, was).unwrap(),
                None => std::fs::remove_file(&at).unwrap(),
            });
        };
        let wrong = RefCell::new(vec![]);
        let check = |what: &str, right: bool, said: &str| {
            println!("PROOF {what}: {right}, {said:?}");
            if !right {
                wrong.borrow_mut().push(format!("{what}: {said:?}"));
            }
        };

        // ----- the Cull, the Compare and the Survey: the star is lost, and the flag after it is written
        type View<'a> = (&'a str, &'a dyn Fn(), &'a dyn Fn() -> String, &'a dyn Fn());
        let views: [View; 3] = [
            ("the Cull", &|| key(gdk::Key::c), &|| ui.cull.told(), &|| {
                key(gdk::Key::Left)
            }),
            (
                "the Compare",
                &|| _ = crate::on_key(&ui, gdk::Key::C, gdk::ModifierType::SHIFT_MASK),
                &|| ui.compare.told(),
                &|| (),
            ),
            ("the Survey", &|| key(gdk::Key::n), &|| ui.survey.told(), &|| ()),
        ];
        for (what, enter, said, back) in views {
            lib.selection.select_all();
            enter();
            settle(1500);
            told();
            // the one a mark is given to
            let active = ui.cull.current().or(ui.compare.marked()).or(ui.survey.current());
            let n = photos
                .iter()
                .position(|p| *p == active.as_ref().unwrap().path)
                .unwrap();
            let (known, stars) = (on_disk(n), lib.item_at(&photos[n]).unwrap().marks.stars);
            assert_ne!(stars, 4);
            lost(n, gdk::Key::_4);
            back();
            key(gdk::Key::p);
            marks_known(&ui);
            let begins = format!("Não foi possível gravar a marca.\n{}\n", name(n));
            let now = Marks {
                flag: Flag::Picked,
                ..known
            };
            assert_eq!((on_disk(n), lib.item_at(&photos[n]).unwrap().marks), (now, now));
            check(what, said().starts_with(&begins), &said());
            check(&format!("{what}, heard"), told() == [said()], &said());
            // the flag again, and that is not the mark that was lost; then a star
            back();
            key(gdk::Key::u);
            marks_known(&ui);
            check(
                &format!("{what}, another flag"),
                said().starts_with(&begins),
                &said(),
            );
            back();
            key(gdk::Key::_2);
            marks_known(&ui);
            check(&format!("{what}, a star"), !said().contains("marca."), &said());
            assert_eq!(on_disk(n).stars, 2);
            key(gdk::Key::Escape);
            settle(500);
            assert!(crate::in_library(&ui), "{what}");
        }

        // ----- the Library: which photos, whatever is selected by then
        let select = |n: u32| {
            lib.selection.unselect_all();
            lib.selection.select_item(n, false);
        };
        let foot = || lib.status.text().to_string();
        let begins =
            |n: usize, names: &str| format!("Não foi possível gravar as marcas de {n} foto(s).\n{names}\n");
        told();
        select(0);
        lost(0, gdk::Key::_4);
        select(1);
        lost(1, gdk::Key::_4);
        select(3);
        marks_known(&ui);
        let two = begins(2, &format!("{}, {}", name(0), name(1)));
        check("the Library", foot().contains(&two), &foot());
        let heard = told();
        check(
            "the Library, heard",
            heard.len() == 1 && heard[0].starts_with(&two),
            &heard.join("|"),
        );
        select(4);
        check(
            "the selection",
            foot().contains(&two) && foot().contains("1 selecionada"),
            &foot(),
        );
        select(0);
        key(gdk::Key::_3);
        marks_known(&ui);
        check(
            "one of them again",
            foot().contains(&begins(1, &name(1))),
            &foot(),
        );
        select(1);
        // the same photo, for the same reason, with something else said there since
        lib.say("");
        lost(1, gdk::Key::_4);
        marks_known(&ui);
        check(
            "again under another answer",
            foot().contains(&begins(1, &name(1))),
            &foot(),
        );
        key(gdk::Key::_3);
        marks_known(&ui);
        check("the other", !foot().contains("marcas"), &foot());

        // ----- the notice of Revelar, of the photos that are no longer the one on the screen
        let open = |n: usize| crate::open_photo(&ui, photos[n].clone());
        let opened = || {
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
            })
        };
        let notice = || ui.notice.text().to_string();
        let two = format!("As marcas não puderam ser guardadas.\n{}, {}\n", name(0), name(1));
        select(0);
        lost(0, gdk::Key::_4);
        select(1);
        lost(1, gdk::Key::_4);
        open(2);
        marks_known(&ui);
        opened();
        check("Revelar", notice().contains(&two), &notice());
        open(0);
        opened();
        check("gone with the photo", !ui.notice.is_visible(), &notice());
        crate::show_view(&ui, true);
        settle(1000);

        // a mark goes over what is on the disk, and not over what is on the screen
        let label = Some(revela_ajustes::Label::Red);
        let mut there = on_disk(2);
        there.label = label;
        EditsFile::new(&photos[2], &data_dir())
            .save_marks(&there)
            .unwrap();
        assert_ne!(lib.item_at(&photos[2]).unwrap().marks.label, label);
        select(2);
        key(gdk::Key::_5);
        marks_known(&ui);
        there.stars = 5;
        let shown = lib.item_at(&photos[2]).unwrap().marks;
        assert_eq!((on_disk(2), shown), (there, there));
        assert!(wrong.borrow().is_empty(), "{:#?}", wrong.borrow());
    }

    /// Two marks on their way when the window is asked to close: what is said of the first that failed keeps it open, with
    /// the second written or not; and it goes when asked again.
    fn closes_with_two_marks_on_their_way(both_fail: bool) {
        use revela_ajustes::slow_disk;
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let hidden = root.join(revela_ajustes::FOLDER);
        std::fs::create_dir_all(&hidden).unwrap();
        let lib = &ui.library;
        crate::show_view(&ui, true);
        settle(1500);
        let photos: Vec<PathBuf> = lib.sequence().into_iter().map(|i| i.path).collect();
        let name = |n: usize| photos[n].file_name().unwrap().to_string_lossy().into_owned();
        for n in 0..if both_fail { 2 } else { 1 } {
            std::fs::write(hidden.join(format!("{}.revela", name(n))), "version = 99\n").unwrap();
        }
        lib.selection.select_all();
        let key = |k| _ = crate::on_key(&ui, k, gdk::ModifierType::empty());
        key(gdk::Key::c);
        settle(500);
        assert!(crate::in_cull(&ui));
        slow_disk::set_reads(&root, Duration::from_secs(1));
        key(gdk::Key::_5);
        key(gdk::Key::_5);
        ui.window.close();
        settle(200);
        assert!(!ui.closed.get() && ui.writing.get() == 2);
        wait("the writes", Duration::from_secs(60), || ui.writing.get() == 0);
        settle(1000);
        slow_disk::set_reads(&root, Duration::ZERO);
        assert!(!ui.closed.get(), "it stays");
        let names = if both_fail {
            format!("{}, {}", name(0), name(1))
        } else {
            name(0)
        };
        let begins = format!("Não foi possível gravar a marca.\n{names}\n");
        assert!(ui.cull.told().starts_with(&begins), "{}", ui.cull.told());
        let second = EditsFile::new(&photos[1], &data_dir()).load_marks();
        assert_eq!(second.map_or(0, |m| m.stars), if both_fail { 0 } else { 5 });
        ui.window.close();
        wait("the window goes", Duration::from_secs(20), || ui.closed.get());
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_window_stays_for_the_first_of_two_marks_flow() {
        closes_with_two_marks_on_their_way(false);
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_window_stays_for_two_lost_marks_flow() {
        closes_with_two_marks_on_their_way(true);
    }

    /// The same with the edits of another photo on their way beside the mark that fails, asked for after it and before it.
    /// Asked twice with a mark on its way, it goes at once.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_window_stays_for_a_mark_beside_an_edit_flow() {
        use revela_ajustes::{Edits, slow_disk};
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let hidden = root.join(revela_ajustes::FOLDER);
        std::fs::create_dir_all(&hidden).unwrap();
        let lib = &ui.library;
        crate::show_view(&ui, true);
        settle(1500);
        let photos: Vec<PathBuf> = lib.sequence().into_iter().map(|i| i.path).collect();
        let name = photos[0].file_name().unwrap().to_string_lossy().into_owned();
        std::fs::write(hidden.join(format!("{name}.revela")), "version = 99\n").unwrap();
        crate::open_photo(&ui, photos[1].clone());
        wait("the photo", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        crate::show_view(&ui, true);
        settle(1000);
        let hold = |time| slow_disk::set_reads(&root, Duration::from_secs(time));
        let mark = || _ = crate::on_key(&ui, gdk::Key::_5, gdk::ModifierType::empty());
        for (exposure, edit_first) in [(0.3, false), (0.6, true)] {
            lib.selection.unselect_all();
            lib.selection.select_item(0, false);
            let edits = Edits {
                exposure,
                ..Default::default()
            };
            let edit = || {
                crate::changed(&ui, edits.clone());
                crate::settle(&ui);
            };
            hold(1);
            if edit_first {
                edit();
                mark();
            } else {
                mark();
                edit();
            }
            ui.window.close();
            settle(200);
            assert!(!ui.closed.get() && ui.writing.get() == 2);
            wait("the writes", Duration::from_secs(60), || ui.writing.get() == 0);
            settle(1000);
            hold(0);
            assert!(!ui.closed.get(), "it stays, edit first: {edit_first}");
            let begins = format!("Não foi possível gravar as marcas de 1 foto(s).\n{name}\n");
            let said = lib.status.text();
            assert!(crate::in_library(&ui) && said.contains(&begins), "{said}");
            let there = EditsFile::new(&photos[1], &data_dir()).load().unwrap();
            assert_eq!(there, Some(edits));
        }
        hold(1);
        mark();
        ui.window.close();
        settle(100);
        assert!(!ui.closed.get());
        ui.window.close();
        assert!(ui.closed.get() && ui.writing.get() == 1);
        hold(0);
    }

    /// Copying, pasting, the paste undone and a photo noted, with a card that does not answer: the window goes on, what is
    /// changed meanwhile is not lost, and a list asked for of a photo opens only while that photo is the one selected.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_paste_and_the_card_flow() {
        use revela_ajustes::{Edits, slow_disk};
        const HELD: Duration = Duration::from_secs(1);
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        for n in 2..5 {
            std::fs::copy(root.join("cull-01.jpg"), root.join(format!("cull-0{n}.jpg"))).unwrap();
        }
        let lib = &ui.library;
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || lib.store.n_items() == 5);
        settle(1500);
        let photos: Vec<PathBuf> = lib.sequence().into_iter().map(|i| i.path).collect();
        let light = |exposure, contrast| Edits {
            exposure,
            contrast,
            ..Default::default()
        };
        let read = |n: usize| EditsFile::new(&photos[n], &data_dir()).load().unwrap();
        let on_disk = |n: usize| read(n).unwrap_or_default();
        let now = || ui.state.borrow().history.current().clone();
        let select = |which: &[usize]| {
            lib.selection.unselect_all();
            for i in 0..lib.store.n_items() {
                let path = &lib.item_at(&photos[i as usize]).unwrap().path;
                if which.iter().any(|n| photos[*n] == *path) {
                    lib.selection.select_item(i, false);
                }
            }
            assert_eq!(lib.selected_paths().len(), which.len());
        };
        let act = |name: &str| gio::prelude::ActionGroupExt::activate_action(&ui.window, name, None);
        let lists = || {
            let all = gtk::Window::list_toplevels().into_iter();
            all.filter_map(|w| w.downcast::<gtk::Window>().ok())
                .filter(|w| w.is_visible() && w.transient_for().is_some())
                .collect::<Vec<_>>()
        };
        let hold = || slow_disk::set_reads(&root, HELD);
        let let_go = || slow_disk::set_reads(&root, Duration::ZERO);
        let wrong = RefCell::new(vec![]);
        // with every read held: how long the window stood still, at the longest, until `done`, which gives whether it is
        let goes_on = |what: &str, act: &dyn Fn(), done: &dyn Fn() -> bool| {
            hold();
            let (ctx, start) = (glib::MainContext::default(), Instant::now());
            act();
            let mut most = start.elapsed();
            while !done() {
                assert!(start.elapsed() < Duration::from_secs(120), "{what}");
                let turn = Instant::now();
                ctx.iteration(false);
                most = most.max(turn.elapsed());
                std::thread::sleep(Duration::from_millis(2));
            }
            let reads = slow_disk::reads(&root);
            let_go();
            println!(
                "PROOF {what}: the window stood still for {most:.1?} at most, {reads} reads, {:.1?} in all",
                start.elapsed()
            );
            assert!(reads > 0, "{what}: nothing was read");
            // a half of one read is far more than the window needs (our own design)
            if most > HELD / 2 {
                wrong.borrow_mut().push(format!("{what}: {most:.1?}"));
            }
        };
        let idle = || ui.writing.get() == 0;
        let open = |n: usize| {
            crate::open_photo(&ui, photos[n].clone());
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
            });
        };
        EditsFile::new(&photos[1], &data_dir())
            .save(&light(0.5, 0.0))
            .unwrap();
        open(0);
        crate::changed(&ui, light(0.1, 0.0));
        crate::settle(&ui);
        crate::show_view(&ui, true);
        wait("the write", Duration::from_secs(60), idle);

        // ----- the list of the sections, of the photo selected
        select(&[1]);
        goes_on("copying", &|| act("copy-edits"), &|| !lists().is_empty());
        for list in lists() {
            list.default_widget()
                .unwrap()
                .downcast::<gtk::Button>()
                .unwrap()
                .emit_clicked();
        }
        assert_eq!(ui.copied.borrow().as_ref().unwrap().0, light(0.5, 0.0));
        settle(300);
        goes_on("a preset", &|| act("save-preset"), &|| !lists().is_empty());
        lists().iter().for_each(|list| list.close());
        settle(300);
        ui.copied.borrow_mut().as_mut().unwrap().1 = vec![revela_ajustes::Section::Light];

        // ----- a paste, on the photo open in Revelar too, and the way back
        select(&[0, 2, 3]);
        let bar = |text: &str| idle() && ui.bar.is_visible() && ui.bar_text.text().contains(text);
        goes_on("a paste", &|| act("paste-edits"), &|| bar("3 fotos"));
        assert_eq!(now(), light(0.5, 0.0), "the open one takes it");
        assert_eq!(
            [0, 2, 3, 4].map(on_disk),
            [0.5, 0.5, 0.5, 0.0].map(|e| light(e, 0.0))
        );
        let undo = || ui.bar_undo.emit_clicked();
        goes_on("the paste undone", &undo, &|| idle() && !ui.bar.is_visible());
        assert_eq!(now(), light(0.1, 0.0));
        assert_eq!([0, 2, 3].map(on_disk), [0.1, 0.0, 0.0].map(|e| light(e, 0.0)));
        // a photo noted as having its edits in this computer, which are not there any more
        crate::untold::note(crate::untold::What::Edits, &photos[4]);
        let noted = || {
            let list = std::fs::read(data_dir().join("untold")).unwrap_or_default();
            String::from_utf8_lossy(&list).contains("cull-04.jpg")
        };
        assert!(noted());
        goes_on(
            "a photo noted",
            &|| crate::open_photo(&ui, photos[4].clone()),
            &|| ui.arrived.get() == ui.opening.get(),
        );
        assert!(!noted());
        assert!(wrong.borrow().is_empty(), "{:#?}", wrong.borrow());

        // ----- the open photo is changed while the paste is on its way: it keeps both
        let warm = |temperature, exposure| Edits {
            temperature,
            ..light(exposure, 0.0)
        };
        // as a slider does: only that one
        let warmer = |temperature| Edits { temperature, ..now() };
        open(0);
        crate::show_view(&ui, true);
        select(&[0, 2]);
        hold();
        act("paste-edits");
        crate::changed(&ui, warmer(0.3));
        crate::settle(&ui);
        settle(300);
        assert!(!idle());
        let_go();
        wait("the paste", Duration::from_secs(60), idle);
        assert_eq!((now(), on_disk(0)), (warm(0.3, 0.5), warm(0.3, 0.5)));
        // and what is changed while it is undone stays, over what it had before
        hold();
        undo();
        crate::changed(&ui, warmer(0.6));
        crate::settle(&ui);
        settle(300);
        assert!(!idle());
        let_go();
        wait("the paste undone", Duration::from_secs(60), idle);
        assert_eq!((now(), on_disk(0)), (warm(0.6, 0.1), warm(0.6, 0.1)));
        assert_eq!(on_disk(2), light(0.0, 0.0));
        // that photo is asked for again while it is pasted on: it comes with the paste
        hold();
        select(&[0, 2]);
        act("paste-edits");
        crate::open_photo(&ui, photos[0].clone());
        settle(300);
        let_go();
        wait("the photo", Duration::from_secs(60), || {
            idle() && ui.arrived.get() == ui.opening.get()
        });
        assert_eq!((now(), on_disk(0)), (warm(0.6, 0.5), warm(0.6, 0.5)));
        assert_eq!(on_disk(2), light(0.5, 0.0));

        // ----- another photo is selected before the edits come: no list of the one before
        crate::show_view(&ui, true);
        settle(500);
        select(&[1]);
        hold();
        act("copy-edits");
        settle(200);
        select(&[3]);
        let_go();
        settle(1500);
        assert!(lists().is_empty());

        // ----- closed with a paste on its way: it is written before the window goes
        select(&[3, 4]);
        hold();
        act("paste-edits");
        ui.window.close();
        settle(300);
        assert!(!ui.closed.get());
        let_go();
        wait("the window goes", Duration::from_secs(60), || ui.closed.get());
        assert_eq!([3, 4].map(on_disk), [light(0.5, 0.0), light(0.5, 0.0)]);
    }

    /// A paste that fails in part, with a mark on its way after it, when the window is asked to close: what is said of the
    /// paste, of which photo, keeps it open; so does the way back that fails; and it goes when asked again.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_window_stays_for_a_paste_that_fails_flow() {
        use revela_ajustes::{Edits, slow_disk};
        const LATER: &str = "version = 99\n";
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let hidden = root.join(revela_ajustes::FOLDER);
        std::fs::create_dir_all(&hidden).unwrap();
        let lib = &ui.library;
        crate::show_view(&ui, true);
        settle(1500);
        let photos: Vec<PathBuf> = lib.sequence().into_iter().map(|i| i.path).collect();
        let name = |n: usize| photos[n].file_name().unwrap().to_string_lossy().into_owned();
        let at = |n: usize| hidden.join(format!("{}.revela", name(n)));
        let exposure = |n: usize| {
            let edits = EditsFile::new(&photos[n], &data_dir()).load();
            edits.map(|e| e.unwrap_or_default().exposure)
        };
        let key = |k| _ = crate::on_key(&ui, k, gdk::ModifierType::empty());
        // asked to close with both on their way: it stays
        let asked_to_close = |what: &str, act: &dyn Fn(), marked: u32, writes: usize| {
            slow_disk::set_reads(&root, Duration::from_secs(1));
            act();
            lib.selection.unselect_all();
            lib.selection.select_item(marked, false);
            key(gdk::Key::_5);
            ui.window.close();
            settle(200);
            assert!(!ui.closed.get(), "{what}");
            assert_eq!(ui.writing.get(), writes, "{what}");
            wait("the writes", Duration::from_secs(60), || ui.writing.get() == 0);
            settle(1000);
            slow_disk::set_reads(&root, Duration::ZERO);
            assert!(!ui.closed.get(), "{what}: it stays");
        };
        let from = Edits {
            exposure: 0.5,
            ..Default::default()
        };
        std::fs::write(at(0), LATER).unwrap();
        asked_to_close(
            "the paste",
            &|| {
                crate::copy::paste_batch(&ui, &photos, &from, &[revela_ajustes::Section::Light]);
            },
            1,
            // the mark, the paste, and the open photo by the window
            3,
        );
        let said = ui.bar_text.text();
        println!("PROOF the paste that fails: {said:?}");
        assert!(ui.bar.is_visible() && ui.bar.is_mapped());
        assert_eq!(
            said,
            format!("Ajustes colados em 1 foto. 1 não pôde ser gravada.\n{}", name(0))
        );
        assert_eq!(exposure(1).unwrap(), 0.5);

        // the way back that fails
        std::fs::remove_file(at(0)).unwrap();
        std::fs::write(at(1), LATER).unwrap();
        // and what was refused before, which closing tries again
        asked_to_close("the paste undone", &|| ui.bar_undo.emit_clicked(), 0, 4);
        let said = ui.bar_text.text();
        println!("PROOF the way back that fails: {said:?}");
        let begins = format!("1 fotos não puderam voltar como estavam.\n{}", name(1));
        assert!(
            said == begins && ui.bar.is_mapped() && !ui.bar_undo.is_visible(),
            "{said}"
        );
        ui.window.close();
        wait("the window goes", Duration::from_secs(20), || ui.closed.get());
    }

    /// The window that goes at once, asked twice, with marks on their way: the one that can be written is written after it,
    /// and the one that cannot is told to who started the program.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_marks_written_after_the_window_goes_flow() {
        use revela_ajustes::slow_disk;
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let hidden = root.join(revela_ajustes::FOLDER);
        std::fs::create_dir_all(&hidden).unwrap();
        let lib = &ui.library;
        crate::show_view(&ui, true);
        settle(1500);
        let photos: Vec<PathBuf> = lib.sequence().into_iter().map(|i| i.path).collect();
        // the open one is written by the window, and the other by the paste
        let name = photos[1].file_name().unwrap().to_string_lossy().into_owned();
        std::fs::write(hidden.join(format!("{name}.revela")), "version = 99\n").unwrap();
        slow_disk::set_reads(&root, Duration::from_secs(1));
        // the first is being written when the window goes, and the second waits
        lib.selection.select_all();
        _ = crate::on_key(&ui, gdk::Key::_5, gdk::ModifierType::empty());
        let from = revela_ajustes::Edits {
            exposure: 0.5,
            ..Default::default()
        };
        crate::copy::paste_batch(&ui, &photos, &from, &[revela_ajustes::Section::Light]);
        ui.window.close();
        settle(100);
        assert!(!ui.closed.get());
        ui.window.close();
        assert!(ui.closed.get() && ui.writing.get() == 3);
        crate::COMPLAINED.lock().unwrap().clear();
        revela_ajustes::wait_for_writes();
        slow_disk::set_reads(&root, Duration::ZERO);
        let there = EditsFile::new(&photos[0], &data_dir()).load_marks().unwrap();
        let complained = crate::COMPLAINED.lock().unwrap().clone();
        println!("PROOF after the window: {there:?}, {complained:?}");
        assert_eq!(there.stars, 5);
        let pasted = EditsFile::new(&photos[0], &data_dir()).load().unwrap().unwrap();
        assert_eq!(pasted.exposure, 0.5);
        assert!(
            matches!(&complained[..], [mark, paste] if mark.starts_with("the marks were not saved: ")
                && paste.starts_with("nothing was pasted into ") && [mark, paste].iter().all(|c| c.contains(&name))),
            "{complained:?}"
        );
    }

    /// The paste undone leaves the frame being drawn in a photo it did not touch, and ends the one in a photo it did.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_crop_beside_a_paste_undone_flow() {
        use revela_ajustes::{Edits, Section};
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let [open, other] = ["cull-00.jpg", "cull-01.jpg"].map(|name| root.join(name));
        assert_eq!(ui.state.borrow().photo.as_ref(), Some(&open));
        let exposure = |photo: &Path| {
            let edits = EditsFile::new(photo, &data_dir()).load().unwrap();
            edits.unwrap_or_default().exposure
        };
        let ended = || {
            wait("the disk", Duration::from_secs(60), || ui.writing.get() == 0);
            settle(300);
        };
        for (photo, stays) in [(&other, true), (&open, false)] {
            let from = Edits {
                exposure: 0.4,
                ..Default::default()
            };
            crate::copy::paste_batch(&ui, std::slice::from_ref(photo), &from, &[Section::Light]);
            ended();
            assert_eq!(exposure(photo), 0.4);
            crate::begin_crop(&ui);
            ui.state.borrow_mut().cropping.as_mut().unwrap().crop.angle = 3.0;
            crate::copy::undo_batch(&ui);
            ended();
            let angle = ui.state.borrow().cropping.as_ref().map(|c| c.crop.angle);
            println!(
                "PROOF a frame drawn in a photo {}: {angle:?}",
                if stays {
                    "outside the paste"
                } else {
                    "of the paste"
                }
            );
            assert_eq!(angle, stays.then_some(3.0));
            assert_eq!(ui.crop.frame.is_visible(), stays);
            assert_eq!(exposure(photo), 0.0, "undone all the same");
            crate::end_crop(&ui, false);
        }
        close(&ui);
    }

    /// Pastes whose end comes after another was asked for, or an export begun: what failed stays in what is said until those
    /// photos are written or the bar is closed, and is said aloud; nothing old is there meanwhile; and an export keeps its bar.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_pastes_one_after_the_other_flow() {
        use revela_ajustes::{Edits, Section, slow_disk};
        const LATER: &str = "version = 99\n";
        const HIGH: gtk::AccessibleAnnouncementPriority = gtk::AccessibleAnnouncementPriority::High;
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let hidden = root.join(revela_ajustes::FOLDER);
        std::fs::create_dir_all(&hidden).unwrap();
        crate::show_view(&ui, true);
        settle(1500);
        let photos: Vec<PathBuf> = ui.library.sequence().into_iter().map(|i| i.path).collect();
        let at = |n: usize| {
            let name = photos[n].file_name().unwrap().to_string_lossy().into_owned();
            hidden.join(format!("{name}.revela"))
        };
        let exposure = |n: usize| {
            let edits = EditsFile::new(&photos[n], &data_dir()).load().unwrap();
            edits.unwrap_or_default().exposure
        };
        let ask = |n: usize, exposure: f32| {
            let from = Edits {
                exposure,
                ..Default::default()
            };
            crate::copy::paste_batch(&ui, &photos[n..=n], &from, &[Section::Light]);
        };
        let ended = || {
            wait("the pastes", Duration::from_secs(60), || ui.writing.get() == 0);
            settle(300);
        };
        let hold = || slow_disk::set_reads(&root, Duration::from_millis(500));
        let let_go = || slow_disk::set_reads(&root, Duration::ZERO);
        let said = || ui.bar_text.text().to_string();
        let aloud = || crate::ANNOUNCED.take();
        // of the bar: the one with this label, or the last, which closes it
        let button = |label: Option<&str>| {
            let found = RefCell::new(vec![]);
            each(ui.bar.upcast_ref(), &|w| {
                found
                    .borrow_mut()
                    .extend(w.downcast_ref::<gtk::Button>().cloned())
            });
            let mut found = found.into_inner();
            found.retain(|b| label.is_none() || b.label().as_deref() == label);
            found.pop().unwrap()
        };
        let wrong = RefCell::new(vec![]);
        let is = |what: &str, holds: bool| {
            println!(
                "PROOF {what}: {holds}, the bar {} {:?}",
                ui.bar.is_visible(),
                said()
            );
            if !holds {
                wrong.borrow_mut().push(format!("{what}: {:?}", said()));
            }
        };
        const BOTH: &str = "Ajustes colados em 1 foto. 1 não pôde ser gravada.\ncull-00.jpg";

        // the first fails, and the second was asked for before it ended; the window is asked to close meanwhile
        std::fs::write(at(0), LATER).unwrap();
        aloud();
        hold();
        ask(0, 0.1);
        ask(1, 0.1);
        ui.window.close();
        ended();
        let_go();
        assert!(!ui.closed.get(), "it stays");
        is(
            "the failure is still said after a paste that works",
            said() == BOTH,
        );
        let heard = aloud();
        println!("PROOF heard {heard:?}");
        is(
            "the failure is said aloud",
            heard
                .iter()
                .any(|(p, t)| *p == HIGH && t.contains("1 não pôde ser gravada.\ncull-00.jpg")),
        );

        // nothing old while the next one is on its way
        hold();
        ask(1, 0.2);
        is("the old notice is gone", !ui.bar.is_visible());
        ended();
        let_go();
        is(
            "and the failure is back with the next",
            ui.bar.is_visible() && said() == BOTH,
        );
        is("one that works says nothing aloud", aloud().is_empty());

        // written now: there is nothing more to say of it
        std::fs::remove_file(at(0)).unwrap();
        ask(0, 0.3);
        ended();
        assert_eq!(exposure(0), 0.3);
        is(
            "written, it is said no more",
            said() == "Ajustes colados em 1 foto",
        );
        // nor of what the person closed
        std::fs::write(at(0), LATER).unwrap();
        ask(0, 0.4);
        ended();
        button(None).emit_clicked();
        assert!(!ui.bar.is_visible());
        ask(1, 0.4);
        ended();
        is(
            "closed, it is said no more",
            said() == "Ajustes colados em 1 foto",
        );

        // an export begun while a paste is written keeps its bar, and what came of the paste is said with its end
        let may_begin = |n| crate::batch_export::MAY_BEGIN.store(n, Ordering::Relaxed);
        may_begin(0);
        hold();
        ask(1, 0.5);
        let out = root.join("out");
        std::fs::create_dir(&out).unwrap();
        crate::batch_export::start(
            &ui,
            crate::export::Batch {
                photos: photos[1..].to_vec(),
                dir: out,
                format: crate::export::Format::Jpeg(90),
                keep_gps: false,
                color: None,
            },
            None,
        );
        ended();
        let_go();
        assert!(ui.export_bar.running());
        is(
            "the export keeps its button",
            button(Some("Cancelar")).is_mapped() && !ui.bar_undo.is_visible(),
        );
        may_begin(usize::MAX);
        wait("the export", Duration::from_secs(120), || {
            !ui.export_bar.running()
        });
        settle(300);
        is(
            "both are said at its end",
            said() == "1 foto exportada\nAjustes colados em 1 foto",
        );
        assert_eq!(exposure(1), 0.5);
        is(
            "with the way back",
            ui.bar_undo.is_visible() && ui.bar_undo.is_sensitive(),
        );
        ui.bar_undo.emit_clicked();
        ended();
        assert_eq!(exposure(1), 0.4);

        // the photo open in Revelar, changed after the paste was asked for, and left for another before it ends
        std::fs::remove_file(at(0)).unwrap();
        crate::open_photo(&ui, photos[0].clone());
        wait("the photo", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        settle(500);
        hold();
        ask(0, 0.6);
        let mut changed = ui.state.borrow().history.current().clone();
        changed.contrast = 0.2;
        changed.temperature = 0.7;
        crate::changed(&ui, changed);
        crate::settle(&ui);
        crate::open_photo(&ui, photos[1].clone());
        ended();
        let_go();
        wait("the other", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        revela_ajustes::wait_for_writes();
        let there = EditsFile::new(&photos[0], &data_dir())
            .load()
            .unwrap()
            .unwrap_or_default();
        println!(
            "PROOF left behind: exposure {}, contrast {}, temperature {}",
            there.exposure, there.contrast, there.temperature
        );
        is(
            "the paste is not lost under a change to a photo that is left",
            (there.exposure, there.temperature) == (0.6, 0.7),
        );
        is(
            "nor the change under the paste, in a section that is pasted",
            there.contrast == 0.2,
        );

        // the open photo has the paste as one step, before the disk does: Ctrl+Z takes it back and nothing else, and what is
        // copied from it has it
        let open = || ui.state.borrow().history.current().clone();
        let mut changed = open();
        changed.contrast = 0.3;
        crate::changed(&ui, changed.clone());
        crate::settle(&ui);
        ended();
        hold();
        ask(1, 0.7);
        is(
            "the open photo shows it at once",
            ui.writing.get() > 0 && (open().exposure, open().contrast) == (0.7, 0.0),
        );
        crate::show_view(&ui, false);
        let copied = Rc::new(RefCell::new(None));
        let to = copied.clone();
        crate::copy::source(&ui, move |_, edits| _ = to.replace(Some(edits)));
        is(
            "what is copied from it has the paste",
            copied.take().is_some_and(|edits| edits.exposure == 0.7),
        );
        crate::step(&ui, true);
        is("Ctrl+Z takes the paste back alone", open() == changed);
        ended();
        let_go();
        let there = EditsFile::new(&photos[1], &data_dir()).load().unwrap();
        is(
            "and so it is on the disk",
            open() == changed && there.as_ref() == Some(&changed),
        );

        // a paste that the disk refuses is on the screen of the open photo all the same: "Desfazer" takes it back from there
        let there = || EditsFile::new(&photos[1], &data_dir()).load().unwrap();
        std::fs::write(at(1), LATER).unwrap();
        ask(1, 0.8);
        ended();
        is(
            "the open photo that failed is named, with the way back",
            said() == "Ajustes colados em 0 fotos. 1 não pôde ser gravada.\ncull-01.jpg"
                && ui.bar_undo.is_visible()
                && open().exposure == 0.8,
        );
        std::fs::remove_file(at(1)).unwrap();
        ui.bar_undo.emit_clicked();
        ended();
        is(
            "it goes back too",
            open() == changed && there() == Some(changed.clone()),
        );
        // what the person did to it after the paste has a copy beside it when the paste is undone, and only that
        let copies = || -> Vec<String> {
            let all = std::fs::read_dir(&hidden).unwrap().flatten().map(|e| e.path());
            all.filter(|p| p.to_string_lossy().contains(".unread"))
                .map(|p| {
                    let text = std::fs::read_to_string(&p).unwrap();
                    std::fs::remove_file(p).unwrap();
                    text
                })
                .collect()
        };
        for (what, refused, dragged, work) in [
            ("no work after the paste", false, false, false),
            ("work after the paste", false, false, true),
            ("a slider still moving", false, true, true),
            ("work after a paste that was refused", true, false, true),
        ] {
            copies();
            if refused {
                std::fs::write(at(1), LATER).unwrap();
            }
            ask(1, 0.8);
            ended();
            if refused {
                std::fs::remove_file(at(1)).unwrap();
            }
            if work {
                let mut mine = open();
                mine.contrast = 0.6;
                crate::changed(&ui, mine);
                if !dragged {
                    crate::settle(&ui);
                    ended();
                }
            }
            ui.bar_undo.emit_clicked();
            ended();
            let copies = copies();
            println!("PROOF {what}: {} copies", copies.len());
            is(
                what,
                open() == changed
                    && there() == Some(changed.clone())
                    && copies.len() == usize::from(work)
                    && copies.iter().all(|c| c.contains("contrast = 0.6")),
            );
        }
        // the disk that refuses the way back is told too
        ask(1, 0.8);
        ended();
        std::fs::write(at(1), LATER).unwrap();
        ui.bar_undo.emit_clicked();
        ended();
        is(
            "the open photo that did not go back is named",
            said() == "1 fotos não puderam voltar como estavam.\ncull-01.jpg" && open() == changed,
        );
        // or it is written with the next change, and then there is nothing more to say of it
        std::fs::write(at(1), LATER).unwrap();
        ask(1, 0.8);
        ended();
        std::fs::remove_file(at(1)).unwrap();
        let mut later = open();
        later.temperature = 0.1;
        crate::changed(&ui, later.clone());
        crate::settle(&ui);
        ended();
        assert!(later.exposure == 0.8 && there() == Some(later));
        ask(0, 0.8);
        ended();
        is(
            "written by a change, it is said no more",
            said() == "Ajustes colados em 1 foto",
        );
        assert!(wrong.borrow().is_empty(), "{:#?}", wrong.borrow());
    }

    /// A disk that takes long to write, and does it: what is exported, and what is copied, has the last edits all the same.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_export_beside_a_disk_that_takes_long_flow() {
        use revela_ajustes::slow_disk;
        let (ui, root) = window_with_the_bar("pt");
        std::fs::create_dir_all(root.join(revela_ajustes::FOLDER)).unwrap();
        let photo = root.join("cull-00.jpg");
        let export = |name: &str| {
            let dir = root.with_file_name("out").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            crate::batch_export::start(
                &ui,
                crate::export::Batch {
                    photos: vec![photo.clone()],
                    dir: dir.clone(),
                    format: crate::export::Format::Jpeg(90),
                    keep_gps: false,
                    color: None,
                },
                None,
            );
            wait("the export", Duration::from_secs(120), || {
                !ui.export_bar.running()
            });
            let made = std::fs::read_dir(&dir).unwrap().flatten().next();
            let pixels = image::open(made.expect("a photo").path())
                .unwrap()
                .into_rgb8()
                .into_raw();
            let mean = pixels.iter().map(|v| *v as f64).sum::<f64>() / pixels.len() as f64;
            println!("PROOF {name}: {mean:.2}");
            pixels
        };
        let change = |to: f32| {
            let mut edits = ui.state.borrow().history.current().clone();
            edits.exposure = to;
            crate::changed(&ui, edits);
            crate::settle(&ui);
        };
        let stuck = || {
            wait("the disk given up", Duration::from_secs(20), || {
                revela_ajustes::is_stuck(&photo)
            })
        };
        change(0.2);
        revela_ajustes::wait_for_writes();
        let before = export("before");
        slow_disk::give_up_after(Duration::from_secs(1));
        slow_disk::set(&root, Duration::from_secs(5));
        change(0.6);
        stuck();
        let beside = export("beside");
        slow_disk::set(&root, Duration::ZERO);
        revela_ajustes::wait_for_writes();
        let after = export("after");

        slow_disk::set(&root, Duration::from_secs(5));
        change(0.9);
        stuck();
        crate::show_view(&ui, true);
        ui.library.selection.unselect_all();
        ui.library.selection.select_item(0, false);
        let copied = Rc::new(Cell::new(None));
        let to = copied.clone();
        crate::copy::source(&ui, move |_, edits| to.set(Some(edits.exposure)));
        wait("the copy", Duration::from_secs(60), || copied.get().is_some());
        println!("PROOF copied: {:?}", copied.get());
        slow_disk::set(&root, Duration::ZERO);
        assert_ne!(before, after);
        assert!(beside == after, "exported without the last edits");
        assert_eq!(copied.get(), Some(0.9), "copied without the last edits");
        close(&ui);
    }

    /// A disk that never answers has its marks waiting alone: one of a photo on another is written meanwhile. The mark that
    /// waits goes back, and the person knows of which photo; when the disk answers after all, it is on the screen again.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_marks_beside_a_disk_that_never_answers_flow() {
        use revela_ajustes::slow_disk;
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let other = root.parent().unwrap().join("other");
        std::fs::create_dir_all(&other).unwrap();
        make_plain(&other, 2);
        for dir in [&root, &other] {
            std::fs::create_dir_all(dir.join(revela_ajustes::FOLDER)).unwrap();
        }
        let lib = &ui.library;
        let show = |dir: &PathBuf| {
            lib.show_folder(Some(dir.clone()));
            wait("the folder", Duration::from_secs(60), || {
                lib.sequence().first().is_some_and(|i| i.path.starts_with(dir)) && lib.sequence().len() == 2
            });
            lib.selection.unselect_all();
            lib.selection.select_item(0, false);
            lib.sequence()[0].path.clone()
        };
        let five = || _ = crate::on_key(&ui, gdk::Key::_5, gdk::ModifierType::empty());
        let on_screen = || lib.sequence()[0].marks.stars;
        let on_disk = |photo: &PathBuf| EditsFile::new(photo, &data_dir()).load_marks().unwrap().stars;
        crate::show_view(&ui, true);
        let stuck = show(&root);
        slow_disk::set(&root, Duration::from_secs(600));
        five();
        settle(500);
        let sane = show(&other);
        five();
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_secs(10) && !ui.marking.borrow().get(&sane).is_none() {
            settle(50);
        }
        assert!(
            ui.marking.borrow().get(&sane).is_none(),
            "the mark on the sane disk still waits"
        );
        println!("PROOF written beside the stuck one after {:?}", asked.elapsed());
        assert_eq!(on_disk(&sane), 5);

        // given up: the mark goes back, and it is said
        slow_disk::give_up_after(Duration::from_secs(2));
        show(&root);
        marks_known(&ui);
        wait("the end of the waiting", Duration::from_secs(10), || {
            ui.writing.get() == 0
        });
        let said = lib.status.text();
        println!("PROOF given up: {said:?}");
        let begins = "Não foi possível gravar as marcas de 1 foto(s).\ncull-00.jpg";
        assert!(
            on_screen() == 0 && said.ends_with(begins),
            "{}: {said}",
            on_screen()
        );

        // it answers after all
        slow_disk::set(&root, Duration::ZERO);
        wait("the late mark", Duration::from_secs(10), || on_screen() == 5);
        settle(300);
        assert_eq!(on_disk(&stuck), 5);
        assert!(!lib.status.text().contains("gravar"), "{}", lib.status.text());
    }

    /// The window closed twice with a mark that is never written: the program ends all the same, and says why it did.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_program_ends_beside_a_disk_that_never_answers_flow() {
        use revela_ajustes::slow_disk;
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 2);
        std::fs::create_dir_all(root.join(revela_ajustes::FOLDER)).unwrap();
        slow_disk::give_up_after(Duration::from_secs(3));
        let _until = revela_render::test_end::deadline(Duration::from_secs(120));
        let closed = Rc::new(std::cell::Cell::new(None));
        let (at, photo) = (closed.clone(), root.join("cull-00.jpg"));
        run_app(move |ui| {
            crate::open_photo(ui, photo.clone());
            let (ui, at, root) = (ui.clone(), at.clone(), root.clone());
            glib::timeout_add_local(Duration::from_millis(50), move || {
                if ui.state.borrow().photo.is_none() {
                    return glib::ControlFlow::Continue;
                }
                slow_disk::set(&root, Duration::from_secs(600));
                // the limit counts from the write, before the window is closed
                at.set(Some(Instant::now()));
                _ = crate::on_key(&ui, gdk::Key::_5, gdk::ModifierType::empty());
                assert_eq!(ui.writing.get(), 1);
                ui.window.close();
                assert!(!ui.closed.get());
                ui.window.close();
                assert!(ui.closed.get());
                glib::ControlFlow::Break
            });
        });
        let took = closed.get().unwrap().elapsed();
        println!("PROOF the program ended {took:?} after the mark was given");
        assert!(
            took >= Duration::from_secs(3) && took < Duration::from_secs(9),
            "{took:?}"
        );
    }

    /// A card that does not answer when another photo is asked for: the window goes on, with the photo that was there and
    /// what is changed in it, the last photo asked for is the one that comes, and the window can be closed.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_card_that_does_not_answer_flow() {
        use revela_ajustes::slow_disk;
        // each read; far less than who waits for a card that is stuck, for this test to end when the window waits too
        const HELD: Duration = Duration::from_secs(3);
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let photo = |name: &str| root.join(name);
        std::fs::copy(photo("cull-01.jpg"), photo("third.jpg")).unwrap();
        let open = |name: &str| {
            crate::open_photo(&ui, photo(name));
            wait(name, Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
            });
        };
        let shown = || ui.state.borrow().photo.clone().unwrap();
        let bright = |exposure: f32| revela_ajustes::Edits {
            exposure,
            ..Default::default()
        };
        let change = |to: f32| {
            crate::changed(&ui, bright(to));
            crate::settle(&ui);
        };
        // what the other window or the next opening would find
        let on_disk = |name: &str| {
            let read = EditsFile::new(&photo(name), &data_dir()).load();
            read.unwrap().unwrap_or_default()
        };
        let mut wrong = vec![];
        let mut quick = |what: &str, act: &dyn Fn()| {
            slow_disk::set_reads(&root, HELD);
            let start = Instant::now();
            act();
            let (took, reads) = (start.elapsed(), slow_disk::reads(&root));
            println!("PROOF {what}: the window stood still for {took:.1?}, {reads} reads begun");
            // the third of one read is far more than the window needs (our own design)
            if took > HELD / 3 {
                wrong.push(format!("{what}: the window stood still for {took:.1?}"));
            }
        };
        // one with edits, the one there is most to read of
        open("cull-01.jpg");
        change(0.3);
        open("cull-00.jpg");
        change(0.1);
        revela_ajustes::wait_for_writes();

        quick("another photo", &|| crate::open_photo(&ui, photo("cull-01.jpg")));
        // longer than any of it takes with nothing held: else all below would pass for want of a stuck card
        settle(1000);
        assert!(
            slow_disk::reads(&root) > 0 && ui.arrived.get() != ui.opening.get(),
            "the reads are held, and the photo with them: {} reads",
            slow_disk::reads(&root)
        );
        assert_eq!(
            shown(),
            photo("cull-00.jpg"),
            "the one before stays until it comes"
        );
        quick("a change to that one", &|| change(0.7));
        settle(200);
        assert_eq!(*ui.state.borrow().history.current(), bright(0.7));
        quick("one more, meanwhile", &|| {
            crate::open_photo(&ui, photo("third.jpg"))
        });
        slow_disk::set_reads(&root, Duration::ZERO);
        wait("the last one", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        settle(500);
        assert_eq!(shown(), photo("third.jpg"));
        revela_ajustes::wait_for_writes();
        assert_eq!(
            ["cull-00.jpg", "cull-01.jpg", "third.jpg"].map(on_disk),
            [bright(0.7), bright(0.3), bright(0.0)],
            "what was changed is of the photo that was there, and of no other"
        );
        quick("the first again", &|| {
            crate::open_photo(&ui, photo("cull-00.jpg"))
        });
        slow_disk::set_reads(&root, Duration::ZERO);
        wait("the first", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        let edits = ui.state.borrow().history.current().clone();
        quick("the window closed", &|| {
            crate::open_photo(&ui, photo("cull-01.jpg"));
            ui.window.close();
            settle(100);
        });
        assert!(!ui.window.is_visible(), "it is closed");
        slow_disk::set_reads(&root, Duration::ZERO);
        wait("what it had left to do", Duration::from_secs(20), || {
            crate::CLOSING.load(Ordering::Relaxed) == 0
        });
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        assert_eq!(
            edits,
            bright(0.7),
            "what was changed while the other was on its way"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A disk that takes a second for each read: the window goes on answering until the photo is there and after it, and
    /// not only when it is asked for.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_photo_that_comes_from_a_slow_disk_flow() {
        const SLOW: Duration = Duration::from_secs(1);
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        revela_ajustes::slow_disk::set_reads(&root, SLOW);
        let (longest, last) = (Cell::new(Duration::ZERO), Cell::new(Instant::now()));
        let tick = || longest.set(longest.get().max(last.replace(Instant::now()).elapsed()));
        crate::open_photo(&ui, root.join("cull-01.jpg"));
        let took = wait("the photo", Duration::from_secs(60), || {
            tick();
            ui.arrived.get() == ui.opening.get()
        });
        // and what it does with it when it is there
        let there = Instant::now();
        wait("a while more", Duration::from_secs(20), || {
            tick();
            there.elapsed() > 2 * SLOW
        });
        let reads = revela_ajustes::slow_disk::reads(&root);
        revela_ajustes::slow_disk::set_reads(&root, Duration::ZERO);
        println!(
            "PROOF {reads} slow reads, the photo came in {took:.1?}, the longest pause {:.1?}",
            longest.get()
        );
        assert!(took >= SLOW && reads > 0, "the reads were slow");
        // half of one read is far more than the window needs (our own design)
        assert!(
            longest.get() < SLOW / 2,
            "the window stood still for {:.1?}",
            longest.get()
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The photos asked for one after the other while the card does not answer: when it does, only the last is read whole.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_photos_no_longer_wanted_flow() {
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let photos: Vec<_> = (0..8).map(|i| root.join(format!("next-{i}.jpg"))).collect();
        for photo in &photos {
            std::fs::copy(root.join("cull-01.jpg"), photo).unwrap();
        }
        revela_ajustes::slow_disk::set_reads(&root, Duration::from_secs(20));
        crate::PHOTOS_READ.lock().unwrap().clear();
        for photo in &photos {
            crate::open_photo(&ui, photo.clone());
            settle(20);
        }
        wait("some of them at the card", Duration::from_secs(10), || {
            revela_ajustes::slow_disk::reads(&root) >= crate::Readers::OF_A_FOLDER
        });
        assert!(crate::PHOTOS_READ.lock().unwrap().is_empty(), "all held");
        revela_ajustes::slow_disk::set_reads(&root, Duration::ZERO);
        wait("the last one", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        // for those that nobody waits for to be done as well
        settle(2000);
        let read: Vec<_> = crate::PHOTOS_READ.lock().unwrap().drain(..).collect();
        println!("PROOF of {} photos asked for, {} read", photos.len(), read.len());
        let read: Vec<_> = read.iter().map(|p| p.file_name().unwrap()).collect();
        assert_eq!(read, ["next-7.jpg"]);
        assert_eq!(ui.state.borrow().photo.as_ref(), photos.last());
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The photo that is slow to come: ten seconds after it is asked for the notice says so, once to the screen reader,
    /// never that it failed; it goes when the photo comes, or an error does, and when another is asked for, which has the
    /// ten seconds from its own start. The photo before is there all along.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_photo_that_is_slow_to_open_flow() {
        use revela_ajustes::slow_disk;
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let slow = |name: &str| {
            crate::i18n::gettext(
                "A foto {foto} está demorando a abrir. O disco ou o cartão de memória onde ela está pode não estar respondendo.",
            )
            .replace("{foto}", name)
        };
        std::fs::copy(root.join("cull-01.jpg"), root.join("third.jpg")).unwrap();
        std::fs::write(root.join("broken.jpg"), "not a photo").unwrap();
        let notice = || {
            let there = ui.notice.is_visible();
            there.then(|| ui.notice.text().to_string())
        };
        let hold = || slow_disk::set_reads(&root, Duration::from_secs(120));
        let let_go = || slow_disk::set_reads(&root, Duration::ZERO);
        let arrives = || {
            let_go();
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(300);
        };
        // from the asking to the notice
        let told_after = |start: Instant, name: &str| {
            wait("the notice", Duration::from_secs(20), || notice().is_some());
            let took = start.elapsed();
            println!("PROOF {name} said to be slow after {took:.1?}: {:?}", notice());
            assert_eq!(notice(), Some(slow(name)));
            assert!(
                (Duration::from_secs(10)..Duration::from_secs(13)).contains(&took),
                "{took:?}"
            );
        };
        // the window of a display with nobody at it is not in use, and what is new waits for that
        ui.window.present();
        settle(500);
        let_go();
        crate::ANNOUNCED.take();

        hold();
        let start = Instant::now();
        crate::open_photo(&ui, root.join("cull-01.jpg"));
        settle(6000);
        assert_eq!(notice(), None, "too soon to say anything");
        // another one: the time is counted from it
        let start_of_the_third = Instant::now();
        crate::open_photo(&ui, root.join("third.jpg"));
        settle(6000);
        assert!(start.elapsed() > Duration::from_secs(11));
        assert_eq!(notice(), None, "the first is not waited for any more");
        told_after(start_of_the_third, "third.jpg");
        // the photo before is on the screen and is worked on
        let before = root.join("cull-00.jpg");
        assert_eq!(ui.state.borrow().photo.as_ref(), Some(&before));
        let brighter = revela_ajustes::Edits {
            exposure: 0.4,
            ..Default::default()
        };
        crate::changed(&ui, brighter.clone());
        crate::settle(&ui);
        settle(1500);
        assert_eq!(*ui.state.borrow().history.current(), brighter);
        assert_eq!(notice(), Some(slow("third.jpg")), "it stays while it is so");
        let told: Vec<_> = crate::ANNOUNCED.take().into_iter().map(|(_, t)| t).collect();
        assert_eq!(told, [slow("third.jpg")], "to the screen reader, once");
        // another one asked for takes it away at once
        let start = Instant::now();
        crate::open_photo(&ui, root.join("cull-01.jpg"));
        assert_eq!(notice(), None, "gone with the photo it was of");
        told_after(start, "cull-01.jpg");
        arrives();
        assert_eq!(notice(), None, "gone when it comes");
        assert_eq!(ui.state.borrow().photo.as_ref(), Some(&root.join("cull-01.jpg")));
        // one that does not open: only why is left
        hold();
        let start = Instant::now();
        crate::open_photo(&ui, root.join("broken.jpg"));
        told_after(start, "broken.jpg");
        arrives();
        let said = notice().expect("why it did not open");
        println!("PROOF the broken one: {said:?}");
        assert!(!said.contains(&slow("broken.jpg")));
        // the open photo read again, with the camera's correction, while another is slow: that one is not waited for any more
        crate::open_photo(&ui, before.clone());
        arrives();
        hold();
        let start = Instant::now();
        crate::open_photo(&ui, root.join("third.jpg"));
        told_after(start, "third.jpg");
        crate::read_again(&ui, true);
        arrives();
        assert_eq!(notice(), None, "gone with who waited for it");
        // a photo that comes at once is never said to be slow
        crate::open_photo(&ui, root.join("cull-01.jpg"));
        arrives();
        settle(11_000);
        assert_eq!(notice(), None);
        revela_ajustes::wait_for_writes();
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The arrow held on a card that does not answer: few reads wait at it, a photo of another folder opens meanwhile, and
    /// when the card answers the last one asked for comes.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_arrow_held_on_a_dead_card_flow() {
        use revela_ajustes::slow_disk;
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let (card, disk) = (root.join("card"), root.join("disk"));
        for folder in [&card, &disk] {
            std::fs::create_dir(folder).unwrap();
        }
        let photos: Vec<_> = (0..200).map(|i| card.join(format!("next-{i}.jpg"))).collect();
        for photo in photos.iter().chain([&disk.join("other.jpg")]) {
            std::fs::copy(root.join("cull-01.jpg"), photo).unwrap();
        }
        let threads = || std::fs::read_dir("/proc/self/task").unwrap().count();
        let arrives = |what: &str| {
            wait(what, Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(500);
        };
        settle(500);
        slow_disk::set_reads(&card, Duration::from_secs(120));
        let before = threads();
        for photo in &photos {
            crate::open_photo(&ui, photo.clone());
        }
        settle(3000);
        let (at_the_card, more) = (slow_disk::reads(&card), threads().saturating_sub(before));
        println!("PROOF 200 photos asked for: {at_the_card} reads at the card, {more} threads more");
        // one more: whose photo is on the screen, or the strip; and the threads of the program itself come and go
        let few = 1..=crate::Readers::OF_A_FOLDER + 1;
        assert!(few.contains(&at_the_card), "{at_the_card} reads wait");
        assert!(more < 20, "{more} threads more");
        // the card holds only its own
        crate::open_photo(&ui, disk.join("other.jpg"));
        arrives("the one of another folder");
        assert_eq!(ui.state.borrow().photo, Some(disk.join("other.jpg")));
        crate::PHOTOS_READ.lock().unwrap().clear();
        for photo in &photos[..150] {
            crate::open_photo(&ui, photo.clone());
        }
        slow_disk::set_reads(&card, Duration::ZERO);
        arrives("the last one");
        assert_eq!(ui.state.borrow().photo.as_ref(), Some(&photos[149]));
        assert_eq!(*crate::PHOTOS_READ.lock().unwrap(), [photos[149].clone()]);
        // and the folder reads again as before
        for photo in &photos[..3] {
            crate::open_photo(&ui, photo.clone());
            arrives("one more");
            assert_eq!(ui.state.borrow().photo.as_ref(), Some(photo));
        }
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A system with no thread left for the photo: it is said that it did not open, and the program goes on.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_thread_that_is_refused_flow() {
        use std::sync::atomic::Ordering::Relaxed;
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let arrives = || {
            wait("the end of it", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(300);
        };
        let failed = crate::i18n::gettext("Não foi possível abrir a foto.");
        // the open photo, with the camera's correction: it stays as it was
        crate::THREADS_LEFT.store(0, Relaxed);
        crate::read_again(&ui, true);
        arrives();
        println!("PROOF read again: {:?}", ui.notice.text());
        assert!(crate::says(&ui, &failed));
        assert!(!ui.state.borrow().source_lens);
        assert_eq!(ui.state.borrow().photo, Some(root.join("cull-00.jpg")));
        // more than are read at once, for none of the refused to be counted as one that reads
        for _ in 0..6 {
            crate::open_photo(&ui, root.join("cull-01.jpg"));
            arrives();
            assert!(crate::says(&ui, &failed));
        }
        println!("PROOF opened: {:?}", ui.notice.text());
        crate::THREADS_LEFT.store(usize::MAX, Relaxed);
        crate::open_photo(&ui, root.join("cull-01.jpg"));
        arrives();
        assert!(!ui.notice.is_visible());
        assert_eq!(ui.state.borrow().photo, Some(root.join("cull-01.jpg")));
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What is said when the system has no thread left to give, under what was not done.
    const NO_THREAD: &str = "O sistema respondeu: Recurso temporariamente indisponível.";

    /// A system with no thread left for an export, of one photo or of many: it ends, says so, and leaves no file.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_export_with_no_thread_flow() {
        use std::sync::atomic::Ordering::Relaxed;
        let (ui, root) = window_with_the_bar("pt");
        let files = |of: &Path| {
            let mut names: Vec<_> = std::fs::read_dir(of)
                .unwrap()
                .map(|f| f.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        let png = crate::export::Format::Png { sixteen: false };
        let there = root.join("there.png");
        std::fs::write(&there, b"of the person").unwrap();
        let before = files(&root);
        for target in [root.join("new.png"), there.clone()] {
            ui.notice.set_visible(false);
            crate::THREADS_LEFT.store(0, Relaxed);
            crate::export_to(&ui, &on_screen(&ui), target, png, Some(64), false, None);
            crate::THREADS_LEFT.store(usize::MAX, Relaxed);
            wait("the end of the export", Duration::from_secs(20), || {
                ui.exporting.borrow().is_empty()
            });
            settle(300);
            assert!(ui.notice.is_visible());
            assert_eq!(
                ui.notice.text(),
                format!("A foto não pôde ser exportada.\n{NO_THREAD}")
            );
            assert_eq!(files(&root), before);
        }
        assert_eq!(std::fs::read(&there).unwrap(), b"of the person");

        let out = root.join("saida");
        std::fs::create_dir(&out).unwrap();
        let photos = vec![root.join("cull-00.jpg"), root.join("cull-01.jpg")];
        let start = || {
            let batch = crate::export::Batch {
                photos: photos.clone(),
                dir: out.clone(),
                format: png,
                keep_gps: false,
                color: None,
            };
            crate::batch_export::start(&ui, batch, Some(64));
        };
        crate::THREADS_LEFT.store(0, Relaxed);
        start();
        crate::THREADS_LEFT.store(usize::MAX, Relaxed);
        wait("the end of the batch", Duration::from_secs(20), || {
            !ui.export_bar.running()
        });
        assert_eq!(ui.bar_text.text(), "Nenhuma das 2 fotos pôde ser exportada.");
        let failed: Vec<_> = photos.iter().map(|p| (p.clone(), NO_THREAD.to_owned())).collect();
        assert_eq!(*ui.export_bar.failures.borrow(), failed);
        assert!(files(&out).is_empty());
        // and the next one is as ever
        start();
        wait("the next batch", Duration::from_secs(120), || {
            !ui.export_bar.running()
        });
        assert_eq!(
            (files(&out).len(), &*ui.bar_text.text()),
            (2, "2 fotos exportadas")
        );
        ui.window.close();
        assert!(ui.asking.borrow().is_none(), "nothing is asked");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A system with no thread left for the folder: the Library says that it was not read, and not that it reads it or that
    /// it has no photo; what is there already stays; and it is read once there is one. The same for the strip.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_folder_with_no_thread_flow() {
        use std::sync::atomic::Ordering::Relaxed;
        crate::PRETENDED.set(Some(true));
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 2);
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        // not yet read by anybody
        let ui = crate::build(&app);
        ui.window.present();
        let other = root.with_file_name("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::copy(root.join("cull-00.jpg"), other.join("one.jpg")).unwrap();
        let lib = &ui.library;
        let said = format!("Não foi possível ler esta pasta.\n{NO_THREAD}");
        let in_the_middle = || {
            let shown = lib.pages.visible_child().and_downcast::<gtk::Label>();
            shown.map(|l| l.text().to_string())
        };
        let told = || {
            settle(300);
            let all = crate::ANNOUNCED.take();
            all.into_iter().map(|(_, text)| text).collect::<Vec<_>>()
        };
        let threads = |n| crate::THREADS_LEFT.store(n, Relaxed);
        let pictured = || lib.cells.borrow().iter().filter(|c| c.has_picture.get()).count();
        settle(500);
        told();
        threads(0);
        crate::show_view(&ui, true);
        assert_eq!(told(), std::slice::from_ref(&said));
        assert_eq!((lib.status.text().as_str(), lib.store.n_items()), ("", 0));
        assert_eq!(in_the_middle(), Some(said.clone()));

        // one for the folder and none for the thumbnails: they wait
        crate::show_view(&ui, false);
        threads(1);
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || lib.store.n_items() == 2);
        settle(1500);
        assert_eq!((lib.status.text().as_str(), pictured()), ("2 fotos", 0));
        // and are made with those of the next request
        threads(usize::MAX);
        std::fs::copy(root.join("cull-00.jpg"), root.join("cull-02.jpg")).unwrap();
        wait("the thumbnails", Duration::from_secs(60), || pictured() == 3);

        // read again: what is there stays
        told();
        threads(0);
        std::fs::copy(root.join("cull-00.jpg"), root.join("cull-03.jpg")).unwrap();
        wait("the folder read again", Duration::from_secs(60), || {
            lib.status.text() == said
        });
        assert_eq!((lib.store.n_items(), in_the_middle()), (3, None));
        assert_eq!(told(), std::slice::from_ref(&said));
        // each file that comes has it read again: that is not said each time
        std::fs::copy(root.join("cull-00.jpg"), root.join("cull-04.jpg")).unwrap();
        settle(2500);
        assert!(told().is_empty());
        // but not under the name of another folder
        lib.show_folder(Some(other.clone()));
        assert_eq!((in_the_middle(), lib.store.n_items()), (Some(said.clone()), 0));
        assert_eq!(told(), std::slice::from_ref(&said));
        threads(usize::MAX);
        lib.show_folder(Some(root.clone()));
        wait("the folder", Duration::from_secs(60), || lib.store.n_items() == 5);
        assert_eq!(lib.status.text(), "5 fotos");

        // refused while a reading of the same folder is on its way: that one is shown, and it is read again
        for (left, foot, heard) in [
            (usize::MAX, "1 foto", vec![]),
            (0, said.as_str(), vec![said.clone()]),
        ] {
            threads(1);
            lib.show_folder(Some(other.clone()));
            lib.show_folder(Some(other.clone()));
            threads(left);
            assert!(crate::ANNOUNCED.take().is_empty(), "nothing is known yet");
            wait("the other folder", Duration::from_secs(60), || {
                lib.store.n_items() == 1
            });
            assert_eq!(told(), heard);
            assert_eq!((lib.status.text().as_str(), lib.store.n_items()), (foot, 1));
            threads(usize::MAX);
            lib.show_folder(Some(root.clone()));
            wait("the folder", Duration::from_secs(60), || lib.store.n_items() == 5);
        }

        // a photo from outside: one for it and none for its folder
        assert!(told().is_empty());
        crate::open(&ui, root.join("cull-01.jpg"));
        wait("the strip", Duration::from_secs(60), || {
            ui.strip.items().len() == 5
        });
        threads(1);
        crate::open(&ui, other.join("one.jpg"));
        threads(usize::MAX);
        wait("the photo", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        settle(500);
        assert_eq!(ui.state.borrow().photo, Some(other.join("one.jpg")));
        assert!(ui.strip.items().is_empty(), "the strip of another folder");
        assert!(crate::says(&ui, &said), "{:?}", ui.notice.text());
        assert_eq!(told(), std::slice::from_ref(&said), "over the photo");
        settle(12_000);
        assert!(crate::says(&ui, &said), "it stays with the photo");
        crate::open(&ui, other.join("one.jpg"));
        wait("the strip again", Duration::from_secs(60), || {
            ui.strip.items().len() == 1
        });
        settle(500);
        assert!(!ui.notice.is_visible());
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&other);
    }

    /// A system with no thread left for a picture of the Cull, the Compare or the Survey, nor for the search of a mask:
    /// each says that it was not done, and the views show the picture when they are opened again.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_picture_with_no_thread_flow() {
        use std::sync::atomic::Ordering::Relaxed;
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let lib = &ui.library;
        let threads = |n| crate::THREADS_LEFT.store(n, Relaxed);
        let grid = || {
            wait("the grid", Duration::from_secs(60), || {
                crate::in_library(&ui) && lib.store.n_items() == 2
            });
            lib.selection.select_all();
        };
        let shift = gdk::ModifierType::SHIFT_MASK;
        let none = gdk::ModifierType::empty();
        let unread = "Não foi possível ler esta foto.";
        crate::show_view(&ui, true);
        let views: [(&str, gdk::Key, gdk::ModifierType, &dyn Fn() -> String); 3] = [
            ("the Cull", gdk::Key::c, none, &|| ui.cull.told()),
            ("the Compare", gdk::Key::C, shift, &|| ui.compare.told()),
            ("the Survey", gdk::Key::n, none, &|| ui.survey.told()),
        ];
        for (view, key, held, told) in views {
            grid();
            threads(0);
            crate::on_key(&ui, key, held);
            assert!(!crate::in_library(&ui), "{view}");
            settle(500);
            threads(usize::MAX);
            assert!(told().contains(unread), "{view}: {}", told());
            crate::on_key(&ui, gdk::Key::Escape, none);
            grid();
            crate::on_key(&ui, key, held);
            settle(3000);
            assert!(!told().contains(unread), "{view}, again: {}", told());
            crate::on_key(&ui, gdk::Key::Escape, none);
        }

        crate::open_photo(&ui, root.join("cull-01.jpg"));
        wait("the photo", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        settle(500);
        threads(0);
        crate::found::find(&ui, revela_ajustes::Found::Sky);
        threads(usize::MAX);
        wait("the end of the search", Duration::from_secs(20), || {
            ui.masks.finding.get().is_none()
        });
        assert_eq!(
            ui.masks.status_text.text(),
            format!("Não foi possível procurar o céu nesta foto.\n{NO_THREAD}")
        );
        assert!(!ui.masks.wheel.is_visible());
        assert_eq!(crate::found::SEARCHES.load(Relaxed), 0);
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A crop that was begun and not applied goes when another photo is asked for, and one begun while it is on its way
    /// goes when it comes: neither photo is cropped.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_crop_left_for_another_photo_flow() {
        crate::PRETENDED.set(Some(true));
        let (ui, root) = window_with_the_bar("pt");
        let begin = || {
            crate::on_key(&ui, gdk::Key::r, gdk::ModifierType::empty());
            let mut st = ui.state.borrow_mut();
            st.cropping.as_mut().expect("the crop tool").crop.turns = 1;
        };
        let cropping = || ui.state.borrow().cropping.is_some();
        begin();
        revela_ajustes::slow_disk::set_reads(&root, Duration::from_secs(20));
        crate::open_photo(&ui, root.join("cull-01.jpg"));
        assert!(!cropping(), "gone when the other is asked for");
        begin();
        settle(500);
        assert!(
            cropping() && ui.arrived.get() != ui.opening.get(),
            "it stays while the other is on its way"
        );
        revela_ajustes::slow_disk::set_reads(&root, Duration::ZERO);
        wait("the other", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        settle(500);
        assert!(!cropping() && !ui.crop.tools.is_visible(), "gone when it comes");
        revela_ajustes::wait_for_writes();
        for name in ["cull-00.jpg", "cull-01.jpg"] {
            let edits = EditsFile::new(&root.join(name), &data_dir()).load().unwrap();
            assert_eq!(
                edits.unwrap_or_default().crop,
                Default::default(),
                "{name} is not cropped"
            );
        }
        assert_eq!(ui.state.borrow().history.current().crop, Default::default());
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A change that cannot be written, with the window closed right after it: the window stays and says it, and goes when
    /// it is closed again. The program leaves a line where it was started from too, read here from a process of its own;
    /// the window is told also when nobody is left to read that line.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_last_write_that_fails_flow() {
        const INSIDE: &str = "REVELA_PROBE_LAST_WRITE";
        if std::env::var_os(INSIDE).is_none() {
            let name = "library_view::probe::the_last_write_that_fails_flow";
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "--nocapture", name])
                .env(INSIDE, "1")
                .output()
                .unwrap();
            let (said, complained) = (
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            assert!(
                out.status.success() && said.contains("1 passed"),
                "{said}{complained}"
            );
            let lines: Vec<_> = complained
                .lines()
                .filter(|l| l.starts_with("revela: the edits were not saved: "))
                .collect();
            // 0.4; 0.6, asked with what had failed before it still to be written, so tried twice; once more; 0.7, as 0.6
            assert!(
                lines.len() == 6 && lines.iter().all(|l| l.contains("scene-00.png.revela")),
                "{complained}"
            );
            println!("PROOF each write that fails leaves a line, also with the window closed");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "--nocapture", name])
                .env(INSIDE, "open")
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            drop(child.stderr.take());
            assert!(child.wait().unwrap().success(), "the window was not told");
            println!("PROOF with the error output broken, the window is told");
            return;
        }
        let k = wanted();
        found_window!(
            k, root, _photo, ui, _shot, _now, _names, _open, _maps, _export, _button
        );
        std::fs::create_dir_all(root.join(".revela/scene-00.png.revela/x")).unwrap();
        let change = |exposure| {
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            )
        };
        change(0.4);
        if std::env::var(INSIDE).unwrap() == "open" {
            wait("the notice", Duration::from_secs(20), || ui.notice.is_visible());
            assert!(
                ui.notice
                    .text()
                    .starts_with("Os ajustes não puderam ser guardados.")
            );
            std::fs::remove_dir_all(root.join(".revela/scene-00.png.revela")).unwrap();
            return close(&ui);
        }
        let stays = || {
            ui.window.close();
            wait("the notice", Duration::from_secs(20), || ui.notice.is_visible());
            settle(1000);
            assert!(
                ui.window.is_visible()
                    && ui
                        .notice
                        .text()
                        .starts_with("Os ajustes não puderam ser guardados."),
                "{}",
                ui.notice.text()
            );
            assert!(ui.notice.is_mapped(), "where it can be seen");
            ui.notice.set_visible(false);
        };
        stays();
        // from the Library, where the notice of the photo is not in sight
        change(0.6);
        crate::show_view(&ui, true);
        stays();
        // with nothing changed they are written once more, and not without end: the time after that it goes
        stays();
        // asked again before the disk answers, it does not wait
        change(0.7);
        ui.window.close();
        assert!(ui.window.is_visible());
        ui.window.close();
        assert!(!ui.window.is_visible());
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Edits that could not be written are written again when the window closes, also those of a photo left meanwhile; a
    /// window that cannot write them stays twice, and then goes.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_edits_written_again_flow() {
        let k = wanted();
        found_window!(
            k, root, photo, ui, _shot, _now, _names, _open, _maps, _export, _button
        );
        let app = gtk::prelude::GtkWindowExt::application(&ui.window).unwrap();
        let window = || {
            let ui = crate::build(&app);
            crate::open_photo(&ui, photo.clone());
            wait("the photo", Duration::from_secs(120), || {
                ui.arrived.get() == ui.opening.get()
            });
            ui
        };
        let on_disk = || {
            EditsFile::new(&photo, &data_dir())
                .load()
                .unwrap()
                .unwrap_or_default()
                .exposure
        };
        let edits = root.join(".revela/scene-00.png.revela");
        let refuse = || {
            let _ = std::fs::remove_file(&edits);
            std::fs::create_dir_all(edits.join("x")).unwrap();
        };
        let accept = || std::fs::remove_dir_all(&edits).unwrap();
        // with the name of the photo or without it
        let failed = |ui: &crate::Ui| {
            let said = ui.notice.text();
            ui.notice.is_visible()
                && said.starts_with("Os ajustes ")
                && said.contains("não puderam ser guardados.")
        };
        let change = |ui: &Rc<crate::Ui>, exposure| {
            crate::changed(
                ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            );
            crate::settle(ui);
        };

        // read, the disk seen to, and closed
        refuse();
        change(&ui, 0.4);
        ui.window.close();
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        settle(500);
        assert!(ui.window.is_visible());
        accept();
        close(&ui);
        assert_eq!(on_disk(), 0.4);

        // changed once more before that: the last ones are what stays
        let ui = window();
        refuse();
        change(&ui, 0.2);
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        accept();
        crate::changed(
            &ui,
            revela_ajustes::Edits {
                exposure: 0.3,
                ..Default::default()
            },
        );
        close(&ui);
        assert_eq!(on_disk(), 0.3);

        // it failed before, and another photo is open by now
        let ui = window();
        refuse();
        change(&ui, 0.5);
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        crate::open_photo(&ui, root.join("other-00.png"));
        wait("the other photo", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        assert!(!failed(&ui));
        accept();
        close(&ui);
        assert_eq!(on_disk(), 0.5);
        assert!(
            !root.join(".revela/other-00.png.revela").exists(),
            "nothing was changed in it"
        );

        // and that photo is opened again, with the disk seen to
        let ui = window();
        refuse();
        change(&ui, 0.6);
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        ui.window.close();
        // however long the disk takes to refuse them
        wait("the answer", Duration::from_secs(20), || ui.writing.get() == 0);
        settle(500);
        assert!(ui.window.is_visible());
        crate::open_photo(&ui, root.join("other-00.png"));
        wait("the other photo", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        accept();
        crate::open_photo(&ui, photo.clone());
        wait("the photo", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        assert_eq!(
            (on_disk(), ui.state.borrow().history.current().exposure),
            (0.6, 0.6)
        );
        settle(500);
        assert!(ui.window.is_visible(), "worked in since it was asked to close");

        // written at last by the next change, it is no longer said
        refuse();
        change(&ui, 0.7);
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        accept();
        change(&ui, 0.8);
        wait("the notice gone", Duration::from_secs(20), || {
            !ui.notice.is_visible()
        });

        // a paste over them, once the disk takes it, is what stays
        refuse();
        change(&ui, 0.85);
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        accept();
        paste_batch(
            &ui,
            std::slice::from_ref(&photo),
            &revela_ajustes::Edits {
                exposure: 0.1,
                ..Default::default()
            },
            &[revela_ajustes::Section::Light],
        );
        assert_eq!(on_disk(), 0.1);
        close(&ui);
        assert_eq!(on_disk(), 0.1);

        // a disk that never takes them does not hold the window for ever
        let ui = window();
        refuse();
        change(&ui, 0.9);
        for _ in 0..2 {
            ui.window.close();
            wait("the answer", Duration::from_secs(20), || ui.writing.get() == 0);
            settle(500);
            assert!(ui.window.is_visible() && failed(&ui));
        }
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Edits that could not be written and have a copy: the notice says where, in the person's language, claims nothing of
    /// who changed the photo, and is all there to read with a long path.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_copy_told_in_the_notice_flow() {
        use std::os::unix::fs::PermissionsExt;
        let k = wanted();
        found_window!(
            k, root, _photo, ui, shot, _now, _names, _open, _maps, _export, _button
        );
        let mode =
            |dir: &Path, mode| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        let data = data_dir().join("edits");
        std::fs::create_dir_all(&data).unwrap();
        let change = |exposure| {
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            );
            crate::settle(&ui);
        };
        let sentence =
            crate::i18n::gettext("Os ajustes não puderam ser guardados. Uma cópia deles ficou em {path}.");
        let failed = || ui.notice.is_visible() && !ui.unsaved.borrow().is_empty();
        // one name with nowhere to break it, near the longest that a disk takes
        let long = format!("viagem{}", "_de_muitos_dias".repeat(14));
        for case in ["danificado", "de-outra-versao", "caminho-longo"] {
            let folder = root.join(if case == "caminho-longo" {
                format!("{long}/raw")
            } else {
                case.into()
            });
            std::fs::create_dir_all(&folder).unwrap();
            let photo = folder.join("other-00.png");
            std::fs::copy(root.join("other-00.png"), &photo).unwrap();
            crate::open_photo(&ui, photo.clone());
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get() && ui.state.borrow().photo.as_ref() == Some(&photo)
            });
            settle(500);
            let wide = ui.window.width();
            change(0.1);
            let hidden = folder.join(".revela");
            wait("the first edits", Duration::from_secs(20), || {
                ui.writing.get() == 0 && hidden.join("other-00.png.revela").exists()
            });
            let newer = "version = 99\n[edits]\nexposure = 0.9\n";
            let (refuses, takes) = if case == "caminho-longo" {
                // the edits of the data folder, which is where the ones of a folder that refuses are
                let before: Vec<_> = std::fs::read_dir(&data)
                    .unwrap()
                    .flatten()
                    .map(|e| e.path())
                    .collect();
                mode(&hidden, 0o555);
                change(0.2);
                wait("the edits here", Duration::from_secs(20), || {
                    ui.writing.get() == 0
                });
                mode(&hidden, 0o755);
                let here = std::fs::read_dir(&data)
                    .unwrap()
                    .flatten()
                    .map(|e| e.path())
                    .find(|p| !before.contains(p))
                    .expect("edits in the data folder");
                std::fs::write(here, newer).unwrap();
                (&data, &hidden)
            } else {
                std::fs::write(
                    hidden.join("other-00.png.revela"),
                    if case == "danificado" {
                        "not of ours"
                    } else {
                        newer
                    },
                )
                .unwrap();
                (&hidden, &data)
            };
            mode(refuses, 0o555);
            change(0.3);
            wait("the first notice", Duration::from_secs(20), || {
                ui.writing.get() == 0 && failed()
            });
            assert!(
                !ui.notice.text().contains(".unread"),
                "{case}, no copy yet: {}",
                ui.notice.text()
            );
            // closing tries again, and stays
            ui.window.close();
            wait("the copy", Duration::from_secs(20), || {
                ui.writing.get() == 0 && failed() && ui.notice.text().contains(".unread")
            });
            assert!(ui.window.is_visible());
            let kept: Vec<_> = std::fs::read_dir(takes)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.to_string_lossy().contains("other-00.png.revela.unread"))
                .collect();
            let text = ui.notice.text();
            let told = kept.iter().any(|kept| {
                text.starts_with(&format!(
                    "{}\n",
                    sentence.replace("{path}", &kept.to_string_lossy())
                ))
            });
            assert!(
                told && !text.contains("these are in") && !text.contains("changed elsewhere"),
                "{case}: {text}, of {kept:?}"
            );
            wait(
                "the whole text inside the window",
                Duration::from_secs(10),
                || {
                    let (inside, text) = (
                        ui.notice.compute_bounds(&ui.window).unwrap(),
                        ui.notice.layout().pixel_size(),
                    );
                    let (width, height) = (ui.window.width() as f32, ui.window.height() as f32);
                    let whole =
                        ui.notice.width() > 0 && text.0 <= ui.notice.width() && text.1 <= ui.notice.height();
                    whole
                        && inside.x() >= 0.
                        && inside.x() + inside.width() <= width
                        && inside.y() >= 0.
                        && inside.y() + inside.height() <= height
                },
            );
            assert_eq!(ui.window.width(), wide, "{case}: the window grew");
            shot(case);
            mode(refuses, 0o755);
            // those of this photo are not tried again with the next one's
            ui.unsaved.borrow_mut().clear();
            ui.copies.borrow_mut().clear();
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The line that says the marks of a folder stay in this computer is there only while it is true of what is on the
    /// screen: every way out of the folder takes it away, and the marks given with the pointer say it too.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_line_of_the_marks_leaves_flow() {
        use std::os::unix::fs::PermissionsExt;
        // as with a card: with none the window says one thing more
        crate::PRETENDED.set(Some(false));
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 6);
        // in the same grid, a folder that takes them; and one more of the list
        let (free, apart) = (root.join("livre"), root.with_file_name("fora"));
        for folder in [&root, &free, &apart] {
            std::fs::create_dir_all(folder.join(".revela")).unwrap();
        }
        for i in 4..6 {
            std::fs::rename(
                root.join(format!("cull-{i:02}.jpg")),
                free.join(format!("cull-{i:02}.jpg")),
            )
            .unwrap();
        }
        std::fs::copy(root.join("cull-00.jpg"), apart.join("fora-00.jpg")).unwrap();
        let locked = |mode| {
            [root.join(".revela"), root.clone()]
                .iter()
                .for_each(|d| std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode)).unwrap())
        };
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1134, 768);
        let key = |k: gdk::Key| _ = crate::on_key(&ui, k, gdk::ModifierType::empty());
        let grid = || {
            ui.library.show_folder(Some(root.clone()));
            crate::show_view(&ui, true);
            wait("the grid", Duration::from_secs(60), || {
                ui.library.store.n_items() == 6
            });
        };
        let select = |photos: &[PathBuf]| {
            ui.library.selection.unselect_all();
            for i in 0..ui.library.store.n_items() {
                let at = ui.library.shown.borrow()[i as usize];
                if photos.contains(&ui.library.items.borrow()[at].path) {
                    ui.library.selection.select_item(i, false);
                }
            }
            assert_eq!(ui.library.selected_paths().len(), photos.len());
        };
        let (photo, other, taken) = (
            root.join("cull-00.jpg"),
            root.join("cull-01.jpg"),
            free.join("cull-04.jpg"),
        );
        let marks = kept_of(&root.file_name().unwrap().to_string_lossy());
        let said = || {
            if ui.kept_bar.is_mapped() {
                ui.kept_text.text().to_string()
            } else {
                String::new()
            }
        };
        let mut wrong = vec![];
        // a mark that the folder refuses, a way out, and whether the line is there after it
        #[derive(PartialEq)]
        enum Is {
            There,
            /// There until it was read.
            Left,
            Gone,
        }
        use Is::*;
        let mut case = |what: &str, is: Is, mark: &dyn Fn(), out: &dyn Fn()| {
            ui.marks_told.take();
            ui.marks_below.take();
            crate::say_kept(&ui);
            grid();
            // the marks that were kept here are to go beside the photo again
            locked(0o755);
            select(&[photo.clone(), other.clone(), taken.clone()]);
            key(gdk::Key::_0);
            marks_known(&ui);
            select(std::slice::from_ref(&photo));
            locked(0o555);
            mark();
            marks_known(&ui);
            if said() != marks {
                wrong.push(format!("{what}: not said, {:?}", said()));
            }
            out();
            marks_known(&ui);
            settle(300);
            if said() != if is == Gone { "" } else { &*marks } {
                wrong.push(format!("{what}: {:?}", said()));
            }
            if is == Left {
                read();
                if !said().is_empty() {
                    wrong.push(format!("{what}, and read: {:?}", said()));
                }
            }
        };
        let by_key = || key(gdk::Key::_2);
        case("another photo of the folder", There, &by_key, &|| {
            select(std::slice::from_ref(&other))
        });
        case("the same mark again", There, &by_key, &by_key);
        case(
            "a photo of another folder in the same grid",
            Left,
            &by_key,
            &|| select(std::slice::from_ref(&taken)),
        );
        case("a mark that another folder takes", Left, &by_key, &|| {
            select(std::slice::from_ref(&taken));
            key(gdk::Key::_3)
        });
        case("a mark that the folder takes now", Gone, &by_key, &|| {
            locked(0o755);
            key(gdk::Key::_3)
        });
        case("another folder of the list", Left, &by_key, &|| {
            ui.library.show_folder(Some(apart.clone()));
            wait("the other folder", Duration::from_secs(60), || {
                ui.library.store.n_items() == 1
            });
        });
        case("another view", Left, &by_key, &|| crate::show_view(&ui, false));
        let cull = || {
            key(gdk::Key::c);
            wait("the picture", Duration::from_secs(60), || ui.cull.picture_ready());
        };
        case(
            "the end of the Cull",
            Left,
            &|| {
                cull();
                key(gdk::Key::_2)
            },
            &|| key(gdk::Key::Escape),
        );
        case(
            "the next photo of the Cull, of the folder",
            There,
            &|| {
                cull();
                key(gdk::Key::_2)
            },
            &|| key(gdk::Key::Right),
        );
        case(
            "a photo of another folder in the Cull",
            Left,
            &|| {
                cull();
                key(gdk::Key::_2)
            },
            &|| {
                while ui.cull.current().is_some_and(|i| !i.path.starts_with(&free)) {
                    key(gdk::Key::Right)
                }
            },
        );
        case(
            "a photo of another folder in the Survey",
            Left,
            &|| {
                select(&[photo.clone(), taken.clone()]);
                key(gdk::Key::n);
                wait("the pictures", Duration::from_secs(60), || {
                    ui.survey.pictures_ready()
                });
                key(gdk::Key::_2);
            },
            &|| key(gdk::Key::Right),
        );
        let compare = || {
            select(&[photo.clone(), taken.clone()]);
            _ = crate::on_key(&ui, gdk::Key::C, gdk::ModifierType::SHIFT_MASK);
            wait("the pictures", Duration::from_secs(60), || {
                ui.compare.fitted_ready()
            });
            if ui.compare.current().is_some_and(|i| i.path == taken) {
                key(gdk::Key::s);
            }
            key(gdk::Key::_2);
        };
        case("in Compare", There, &compare, &|| {});
        case("a photo of another folder in Compare", Left, &compare, &|| {
            key(gdk::Key::s)
        });
        case(
            "the menu of a photo",
            There,
            &|| {
                gtk::prelude::WidgetExt::activate_action(
                    &ui.library.grid,
                    "lib.stars",
                    Some(&3i32.to_variant()),
                )
                .unwrap()
            },
            &|| {},
        );
        // what left before it could be read is said again
        case("before it was read", There, &by_key, &|| {
            select(std::slice::from_ref(&taken));
            settle(600);
            select(std::slice::from_ref(&photo));
            key(gdk::Key::_4)
        });
        case("read, and the folder again", Gone, &by_key, &|| {
            read();
            select(std::slice::from_ref(&taken));
            settle(600);
            select(std::slice::from_ref(&photo));
            key(gdk::Key::_4)
        });
        case("before the window closes", There, &by_key, &|| {});
        close(&ui);
        read();
        if !ui.marks_told.borrow().is_empty() {
            wrong.push("a closed window goes on counting the time to read".into());
        }
        locked(0o755);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&apart);
    }

    /// Before anything else of a test: the program in `language` ("pt", "en" or "es"), its catalog made beside `root`.
    fn in_language(language: &str, root: &Path) {
        if language == "pt" {
            return;
        }
        let (catalogs, po) = (
            root.with_file_name("languages"),
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../po/{language}.po")),
        );
        let into = catalogs.join(language).join("LC_MESSAGES");
        std::fs::create_dir_all(&into).unwrap();
        assert!(
            std::process::Command::new("msgfmt")
                .arg("-o")
                .arg(into.join("revela.mo"))
                .arg(po)
                .status()
                .unwrap()
                .success()
        );
        // SAFETY: nothing else of the test runs yet
        unsafe {
            std::env::set_var("REVELA_LOCALEDIR", catalogs);
            std::env::set_var("LANGUAGE", language);
            // any but C, for the language to be taken
            std::env::set_var("LC_ALL", "en_US.UTF-8");
        }
    }

    /// Revelar in the window, in `language` ("pt", "en" or "es"), with the text sizes the desktop may ask for.
    fn window_with_the_bar(language: &str) -> (Rc<crate::Ui>, PathBuf) {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 2);
        in_language(language, &root);
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        if let Some(undo) = match language {
            "en" => Some("Undo"),
            "es" => Some("Deshacer"),
            _ => None,
        } {
            assert_eq!(crate::i18n::gettext("Desfazer"), undo);
        }
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1000, 760);
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 2
        });
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("cull-00.jpg"));
        wait("the photo", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get() && ui.stack.visible_child_name().as_deref() == Some("foto")
        });
        settle(1000);
        (ui, root)
    }

    fn text_at(percent: i32) {
        gtk::Settings::default()
            .unwrap()
            .set_gtk_xft_dpi(96 * 1024 * percent / 100);
        settle(400);
    }

    fn window_wide(ui: &crate::Ui, wide: i32) {
        // the first for it to go down to that, the second for the screen not to hold it back
        ui.window.set_size_request(-1, -1);
        ui.window.set_default_size(wide, 760);
        settle(100);
        ui.window.set_size_request(wide, 760);
        let start = Instant::now();
        while ui.window.width() != wide && start.elapsed() < Duration::from_secs(2) {
            settle(50);
        }
        settle(300);
    }

    /// The buttons under `of` that a screen reader is told of, by the tree it reads.
    fn buttons_told(of: &gtk::Accessible) -> Vec<gtk::Widget> {
        use gtk::AccessibleRole as Role;
        let mut all = vec![];
        let mut next = of.first_accessible_child();
        while let Some(a) = next {
            next = a.next_accessible_sibling();
            let w = a.clone().downcast::<gtk::Widget>().ok();
            if w.as_ref().is_some_and(|w| !w.is_mapped()) {
                continue;
            }
            match w.filter(|_| {
                matches!(
                    a.accessible_role(),
                    Role::Button | Role::ToggleButton | Role::Radio | Role::Tab
                )
            }) {
                Some(w) => all.push(w),
                None => all.extend(buttons_told(&a)),
            }
        }
        all
    }

    /// Waits until what is on the screen was read. A display that nobody looks at draws about once a second, and the time is
    /// counted by what is drawn: two more of those.
    fn read() {
        settle(crate::READ_AFTER.as_millis() as u64 + 2500);
    }

    /// What a screen reader is told with no help of GTK, whose 4.22 leaves the items of a menu with no name: each item of the
    /// menus of the window and of the photos, and the colour label in the grid and in the Cull.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_names_told_flow() {
        the_names_told("pt");
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_names_told_in_english_flow() {
        the_names_told("en");
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_names_told_in_spanish_flow() {
        the_names_told("es");
    }

    fn the_names_told(language: &str) {
        use gtk::AccessibleRole as Role;
        // on this display GTK keeps nothing of it otherwise
        unsafe { std::env::set_var("GTK_A11Y", "test") };
        let (ui, root) = window_with_the_bar(language);
        // the binding has no such call
        let told = |w: &gtk::Widget, name: &str| {
            let name = std::ffi::CString::new(name).unwrap();
            let w: *mut gtk::ffi::GtkAccessible =
                glib::translate::ToGlibPtr::to_glib_none(w.upcast_ref::<gtk::Accessible>()).0;
            // what it is told as, when that is another
            let other: Option<glib::GString> = unsafe {
                glib::translate::from_glib_full(gtk::ffi::gtk_test_accessible_check_property(
                    w,
                    gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL,
                    name.as_ptr(),
                ))
            };
            other.is_none()
        };
        let wrong = RefCell::new(vec![]);
        let items = |menu: &gtk::Widget, of: &[&str]| {
            let of: Vec<_> = of
                .iter()
                .map(|text| {
                    if text.starts_with('★') {
                        text.to_string()
                    } else {
                        gettext(*text)
                    }
                })
                .collect();
            let seen = RefCell::new(HashSet::new());
            each(menu, &|w| {
                if matches!(
                    w.accessible_role(),
                    Role::MenuItem | Role::MenuItemCheckbox | Role::MenuItemRadio
                ) {
                    // the text of it that is read on the screen
                    let shown = RefCell::new(None);
                    each(w, &|l| {
                        if let Some(l) = l
                            .downcast_ref::<gtk::Label>()
                            .filter(|l| of.iter().any(|t| *t == l.text()))
                        {
                            shown.replace(Some(l.text()));
                        }
                    });
                    let shown = shown.take().unwrap_or_default();
                    // 4.22 follows the relation to no name
                    if shown.is_empty()
                        || !told(w, &shown)
                        || gtk::test_accessible_has_relation(w, gtk::AccessibleRelation::LabelledBy)
                    {
                        wrong.borrow_mut().push(format!("the item {shown:?}"));
                    }
                    seen.borrow_mut().insert(shown.to_string());
                }
            });
            assert_eq!(seen.take(), of.into_iter().collect(), "the items");
        };
        let button = menu_button(ui.window.upcast_ref()).unwrap();
        button.popup();
        settle(1000);
        items(
            button.popover().unwrap().upcast_ref(),
            &[
                "Copiar ajustes…",
                "Colar ajustes",
                "Guardar como predefinição…",
                "Prova de papel…",
                "Prova de papel",
                "Máscara Assunto",
                "Sobre o Revela",
            ],
        );
        button.popdown();
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 2
        });
        ui.library.selection.select_item(0, true);
        settle(1500);
        let menu = context_popover();
        menu.set_parent(&ui.library.root);
        menu.popup();
        settle(1000);
        items(
            menu.upcast_ref(),
            &[
                "Abrir em Revelar",
                "Estrelas",
                "Sem estrelas",
                "★",
                "★★",
                "★★★",
                "★★★★",
                "★★★★★",
                "Escolher",
                "Rejeitar",
                "Tirar a marca",
                "Etiqueta de cor",
                "Vermelho",
                "Amarelo",
                "Verde",
                "Azul",
                "Roxo",
                "Sem etiqueta",
            ],
        );
        menu.popdown();
        menu.unparent();
        crate::on_key(&ui, gdk::Key::_6, gdk::ModifierType::empty());
        settle(1500);
        let dots = |view: &str, colour: &str| {
            let count = Cell::new(0);
            each(ui.window.upcast_ref(), &|w| {
                if w.has_css_class("etiqueta-cor") && w.is_mapped() {
                    count.set(count.get() + 1);
                    if !told(w, &format!("{}: {}", gettext("Etiqueta de cor"), gettext(colour)))
                        || w.accessible_role() != Role::Img
                    {
                        wrong.borrow_mut().push(format!("the colour label in the {view}"));
                    }
                }
            });
            assert!(count.get() > 0, "a colour label in the {view}");
        };
        dots("Library", "Vermelho");
        crate::on_key(&ui, gdk::Key::_9, gdk::ModifierType::empty());
        settle(1500);
        dots("Library", "Azul");
        crate::on_key(&ui, gdk::Key::c, gdk::ModifierType::empty());
        settle(1500);
        dots("Cull", "Azul");
        assert!(
            wrong.borrow().is_empty(),
            "with no name of their own, or another:\n{}",
            wrong.borrow().join("\n")
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Of `all`, the ones that Tab goes to.
    fn reached_by_tab(ui: &crate::Ui, all: &[gtk::Widget]) -> Vec<gtk::Widget> {
        gtk::prelude::GtkWindowExt::set_focus(&ui.window, None::<&gtk::Widget>);
        let mut reached: Vec<gtk::Widget> = vec![];
        // more than the window has
        for _ in 0..500 {
            if !ui.window.child_focus(gtk::DirectionType::TabForward) {
                break;
            }
            let Some(focus) = gtk::prelude::GtkWindowExt::focus(&ui.window) else {
                continue;
            };
            if let Some(w) = all
                .iter()
                .find(|w| focus == **w || focus.is_ancestor(*w))
                .filter(|w| !reached.contains(w))
            {
                reached.push(w.clone());
            }
        }
        reached
    }

    /// Every button of the bar is told of, on the screen, under the pointer and in the way of Tab, at each size of the text
    /// and width of the window.
    fn the_bar_at_every_size(language: &str) {
        let (ui, root) = window_with_the_bar(language);
        let header = header_in(ui.window.upcast_ref()).unwrap();
        window_wide(&ui, 1920);
        let usual = buttons_told(header.upcast_ref());
        assert!(usual.len() >= 13, "{} buttons", usual.len());
        let (order, mut wrong) = (reached_by_tab(&ui, &usual), vec![]);
        // the window's own buttons are not in the way of Tab in any window of GTK
        let mine: Vec<_> = usual
            .iter()
            .filter(|w| w.parent().is_some_and(|p| p.css_name() != "windowcontrols"))
            .cloned()
            .collect();
        assert_eq!(order, mine, "Tab goes through the bar from one end to the other");
        for percent in [100, 125, 150, 175, 200, 250, 300] {
            text_at(percent);
            for wide in [1280, 1366, 1920] {
                window_wide(&ui, wide);
                let at = format!("{language}, {percent}%, {wide}");
                if ui.window.width() != wide {
                    wrong.push(format!("{at}: the window has {}", ui.window.width()));
                }
                let now = buttons_told(header.upcast_ref());
                if now != usual {
                    wrong.push(format!("{at}: {} buttons and not {}", now.len(), usual.len()));
                }
                for w in &now {
                    let b = w.compute_bounds(&ui.window).unwrap();
                    let under = ui.window.pick(
                        f64::from(b.x() + b.width() / 2.0),
                        f64::from(b.y() + b.height() / 2.0),
                        gtk::PickFlags::DEFAULT,
                    );
                    // on the screen, which is not wider
                    if b.x() < 0.0
                        || b.x() + b.width() > wide as f32
                        || !under.is_some_and(|under| under == *w || under.is_ancestor(w))
                    {
                        wrong.push(format!("{at}: {:?} cannot be pressed", w.tooltip_text()));
                    }
                }
                // two rows are gone through as they are read
                let row = |w: &gtk::Widget| {
                    w.compute_bounds(&ui.window).unwrap().y() > header.height() as f32 / 2.0
                };
                let mut read = mine.clone();
                if row(ui.auto_button.upcast_ref()) && !row(ui.view_buttons[0].upcast_ref()) {
                    read.sort_by_key(row);
                }
                if reached_by_tab(&ui, &now) != read {
                    wrong.push(format!("{at}: Tab goes another way"));
                }
            }
        }
        let all_simple = RefCell::new(vec![]);
        // still at the largest text, with the bar of the Simple mode under the photo
        crate::set_mode(&ui, crate::simple::Mode::Simple);
        window_wide(&ui, 1280);
        if ui.window.width() != 1280 {
            wrong.push(format!(
                "{language}, 300%, Simple: the window has {}",
                ui.window.width()
            ));
        }
        let mut simple = vec![];
        each(ui.simple.root.upcast_ref(), &|w| {
            if w.is_mapped() && (w.is::<gtk::Button>() || w.is::<gtk::ToggleButton>() || w.is::<gtk::Scale>())
            {
                all_simple.borrow_mut().push(w.clone())
            }
        });
        simple.append(&mut all_simple.borrow_mut());
        assert!(simple.len() >= 12, "{} controls in the Simple mode", simple.len());
        if reached_by_tab(&ui, &simple) != simple {
            wrong.push(format!(
                "{language}, 300%, Simple: Tab does not go through its bar from one end to the other"
            ));
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_bar_at_every_size_flow() {
        the_bar_at_every_size("pt");
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_bar_at_every_size_in_english_flow() {
        the_bar_at_every_size("en");
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_bar_at_every_size_in_spanish_flow() {
        the_bar_at_every_size("es");
    }

    /// The second row of the bar comes when one is not enough and goes when it is, with the text or the window changing
    /// size, both ways, and that ends; the Library has nothing for a second row.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_second_row_comes_and_goes_flow() {
        let (ui, root) = window_with_the_bar("pt");
        let shot = |n: &str| {
            if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                // a display that nobody looks at draws about once a second
                settle(3500);
                picture(&ui.window, &std::ffi::OsString::from(format!("{name}-{n}.png")));
            }
        };
        let below = |w: &gtk::Button| {
            w.compute_bounds(&ui.window).unwrap().y()
                > ui.view_buttons[0].compute_bounds(&ui.window).unwrap().y() + 20.0
        };
        let frames = Rc::new(Cell::new(0));
        let counted = frames.clone();
        ui.window
            .frame_clock()
            .unwrap()
            .connect_layout(move |_| counted.set(counted.get() + 1));
        let mut wrong = vec![];
        let mut check = |what: &str, two: bool| {
            // a display that nobody looks at draws when it can
            let start = Instant::now();
            while below(&ui.auto_button) != two && start.elapsed() < Duration::from_secs(4) {
                settle(100);
            }
            settle(300);
            if below(&ui.auto_button) != two {
                wrong.push(format!("{what}: {}", if two { "one row" } else { "two rows" }));
            }
            let before = frames.get();
            settle(500);
            if frames.get() > before + 2 {
                wrong.push(format!(
                    "{what}: laid out {} times more, with nothing changing",
                    frames.get() - before
                ));
            }
        };
        window_wide(&ui, 1920);
        check("100% at 1920", false);
        shot("100-1920");
        for (name, library, mode) in [
            ("simples", false, crate::simple::Mode::Simple),
            ("biblioteca", true, crate::simple::Mode::Pro),
        ] {
            crate::set_mode(&ui, mode);
            crate::show_view(&ui, library);
            shot(&format!("100-1920-{name}"));
        }
        crate::show_view(&ui, false);
        settle(500);
        window_wide(&ui, 1366);
        for (percent, two) in [(200, true), (150, false), (300, true), (100, false)] {
            text_at(percent);
            check(&format!("{percent}% at 1366"), two);
        }
        text_at(150);
        for (wide, two) in [
            (1280, true),
            (1366, false),
            (1280, true),
            (1920, false),
            (1280, true),
        ] {
            window_wide(&ui, wide);
            check(&format!("150% at {wide}"), two);
        }
        shot("150-1280");
        // one step of the text at a time, over the line and back
        for (percent, two) in [(145, false), (150, true), (145, false), (150, true)] {
            text_at(percent);
            check(&format!("{percent}% at 1280"), two);
        }
        text_at(200);
        window_wide(&ui, 1280);
        shot("200-1280");
        text_at(300);
        window_wide(&ui, 1280);
        shot("300-1280");
        let two_rows = header_in(ui.window.upcast_ref()).unwrap().height();
        crate::show_view(&ui, true);
        let start = Instant::now();
        while header_in(ui.window.upcast_ref()).unwrap().height() >= two_rows
            && start.elapsed() < Duration::from_secs(4)
        {
            settle(100);
        }
        if header_in(ui.window.upcast_ref()).unwrap().height() >= two_rows {
            wrong.push("the Library has two rows".into());
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The screen reader is told what the notice about the photo says, when it appears and when it changes, once.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_notice_announced_flow() {
        use std::os::unix::fs::PermissionsExt;
        // as with a card: with none the window says one thing more
        crate::PRETENDED.set(Some(false));
        let (ui, root) = window_with_the_bar("pt");
        let mode =
            |of: &Path, mode| std::fs::set_permissions(of, std::fs::Permissions::from_mode(mode)).unwrap();
        let mut wrong = vec![];
        use gtk::AccessibleAnnouncementPriority::{High, Medium};
        // the `urgent` first of them are of edits that could not be saved, the others wait for their turn
        let mut check = |what: &str, urgent: usize, wanted: &[&str]| {
            settle(1500);
            let told = crate::ANNOUNCED.take();
            for (priority, one) in &told {
                println!(
                    "SAID {} {one:?}",
                    if *priority == High { "now" } else { "politely" }
                );
            }
            let priorities = (0..).map(|n| if n < urgent { High } else { Medium });
            let wanted: Vec<_> = priorities.zip(wanted.iter().map(|t| t.to_string())).collect();
            if told != wanted {
                wrong.push(format!("{what}: {told:?}, and not {wanted:?}"));
            }
        };
        let change = |exposure| {
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            );
            crate::settle(&ui);
            settle(1000);
        };
        let elsewhere = &*crate::edits_elsewhere();
        check("nothing to say", 0, &[]);

        // neither place takes the edits, and then the data folder does
        let kept = data_dir().join("edits");
        std::fs::create_dir_all(&kept).unwrap();
        mode(&root, 0o555);
        mode(&kept, 0o555);
        change(0.4);
        let failed = ui.notice.text().to_string();
        assert!(
            failed.starts_with(&crate::i18n::gettext("Os ajustes não puderam ser guardados.")),
            "{failed}"
        );
        check("the edits not kept", 1, &[&failed]);

        // each pause of a slider fails the same way, and the screen shows no change
        change(0.45);
        assert_eq!(ui.notice.text(), failed);
        check("another change not kept", 0, &[]);

        // the window that does not close says why, in the same words
        ui.window.close();
        wait("the window that stays", Duration::from_secs(20), || {
            ui.stayed.get() == 1
        });
        assert_eq!(ui.notice.text(), failed);
        check("closed, and not kept", 1, &[&failed]);
        // the person goes on
        change(0.5);
        check("a change after it", 0, &[]);

        // the card fails over it: only what the card says is new
        let card = revela_render::Error::Lost;
        crate::tell_card(&ui, &card);
        assert!(ui.notice.text().ends_with(&failed), "{}", ui.notice.text());
        check("the card, over it", 0, &[&crate::card_failed(&card)]);
        crate::tell_card(&ui, &card);
        check("the same again", 0, &[]);

        mode(&kept, 0o755);
        crate::write_again(&ui, None);
        settle(1000);
        assert!(ui.notice.text().contains(elsewhere), "{}", ui.notice.text());
        check("kept in this computer", 0, &[elsewhere]);

        // the Library and back: the photo is drawn again, the card's line leaves and the other was told
        crate::show_view(&ui, true);
        settle(500);
        crate::show_view(&ui, false);
        wait("the card's line gone", Duration::from_secs(20), || {
            ui.notice.is_mapped() && ui.notice.text() == elsewhere
        });
        check("the Library and back", 0, &[]);

        // said while the photo is not in sight: told when it is
        ui.notice.set_visible(false);
        settle(200);
        crate::show_view(&ui, true);
        crate::show_notice(&ui, elsewhere);
        check("out of sight", 0, &[]);
        crate::show_view(&ui, false);
        check("in sight again", 0, &[elsewhere]);

        // gone, and said again: it is another time
        ui.notice.set_visible(false);
        settle(200);
        crate::show_notice(&ui, elsewhere);
        check("said again", 0, &[elsewhere]);

        // another error with the same reason is said whole, and what stays under it is not
        let (one, other) = (
            "One thing failed.\nThe same reason.",
            "Another failed.\nThe same reason.",
        );
        crate::show_notice(&ui, &format!("{one}\n{elsewhere}"));
        check("an error", 0, &[one]);
        crate::show_notice(&ui, &format!("{other}\n{elsewhere}"));
        check("another, by the same reason", 0, &[other]);

        // the person is in another window: it waits
        let over = gtk::Window::builder().title("over").build();
        over.present();
        wait("the other window", Duration::from_secs(20), || {
            !ui.window.is_active()
        });
        ui.notice.set_visible(false);
        settle(200);
        crate::show_notice(&ui, elsewhere);
        check("in another window", 0, &[]);
        over.destroy();
        ui.window.present();
        wait("this window", Duration::from_secs(20), || ui.window.is_active());
        check("back in this one", 0, &[elsewhere]);

        // the line under the views: its sentence whole when a photo joins it, and the others not again
        let line = || {
            ui.kept_said
                .borrow()
                .iter()
                .map(|(text, _)| text.clone())
                .collect::<Vec<_>>()
        };
        let file = |name: &str| EditsFile::new(&root.join(name), &data_dir());
        ui.overtaken.borrow_mut().push(file("cull-00.jpg"));
        crate::say_kept(&ui);
        let one = line();
        assert!(
            ui.kept_bar.is_mapped() && one.len() == 1 && one[0].ends_with("cull-00.jpg"),
            "{one:?}"
        );
        check("edits that lost to newer ones", 0, &[&one[0]]);
        ui.overtaken.borrow_mut().push(file("cull-01.jpg"));
        crate::say_kept(&ui);
        let two = line();
        check("of another photo too", 0, &[&two[0]]);
        crate::tell_marks_below(
            &ui,
            [crate::sequence::Marked {
                folder: root.clone(),
                refused: true,
            }],
        );
        let marks = line();
        assert_eq!(marks.len(), 2, "{marks:?}");
        check("marks that stay in this computer", 0, &[&marks[1]]);
        crate::show_view(&ui, true);
        check("another view", 0, &[]);
        crate::show_view(&ui, false);
        ui.overtaken.take();
        ui.marks_below.take();
        crate::say_kept(&ui);
        assert!(!ui.kept_bar.is_visible());
        check("the line gone", 0, &[]);

        // what the notice said and the line goes on saying is not another thing
        let copy = root.with_file_name("a-copy");
        ui.copies.borrow_mut().push((file("cull-00.jpg"), copy.clone()));
        let named = crate::copy_of_another_is_in(&file("cull-00.jpg"), &copy);
        crate::show_notice(&ui, &named);
        assert!(!ui.kept_bar.is_visible());
        check("where the copy is", 1, &[&named]);
        ui.notice.set_visible(false);
        assert_eq!(line(), [crate::copy_is_in(&copy)]);
        check("from the notice to the line", 0, &[]);
        ui.copies.take();
        crate::say_kept(&ui);
        mode(&root, 0o755);

        // two files that are not photos, one right after the other
        let bad = ["bad-0.jpg", "bad-1.jpg"].map(|n| root.join(n));
        bad.iter().for_each(|b| std::fs::write(b, "not a photo").unwrap());
        crate::bring(&ui, bad[0].clone());
        wait("the first bad file", Duration::from_secs(20), || {
            ui.notice.is_visible()
        });
        let cannot = ui.notice.text().to_string();
        check("a file that is not a photo", 0, &[&cannot]);
        crate::bring(&ui, bad[1].clone());
        // its answer is there before the main loop has its turn
        std::thread::sleep(Duration::from_millis(500));
        check("another right after it", 0, &[&cannot]);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Written where nobody was told: the change of a photo while the next one loads, the one that failed at first, the ones
    /// pasted into several photos, and the star on edits that are then undone. Each says it when it opens.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_folder_not_said_flow() {
        use std::os::unix::fs::PermissionsExt;
        let (first, root) = window_with_the_bar("pt");
        let app = gtk::prelude::GtkWindowExt::application(&first.window).unwrap();
        close(&first);
        let mode =
            |of: &Path, mode| std::fs::set_permissions(of, std::fs::Permissions::from_mode(mode)).unwrap();
        let edits = &*crate::i18n::gettext(
            "A pasta desta foto não aceita gravação: os ajustes dela ficam guardados neste computador.",
        );
        let marks = &*crate::i18n::gettext(
            "A pasta desta foto não aceita gravação: as marcas dela ficam guardadas neste computador.",
        );
        let arrived = |ui: &Rc<crate::Ui>| {
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
                    && ui.stack.visible_child_name().as_deref() == Some("foto")
            })
        };
        let window = |name: &str| {
            let ui = crate::build(&app);
            ui.window.set_default_size(1000, 760);
            crate::open_photo(&ui, root.join(name));
            arrived(&ui);
            ui
        };
        let shut = |ui: &Rc<crate::Ui>| {
            ui.window.close();
            wait("the end of the window", Duration::from_secs(20), || {
                ui.closed.get()
            });
            wait("what it was writing", Duration::from_secs(20), || {
                crate::CLOSING.load(std::sync::atomic::Ordering::Relaxed) == 0
            });
        };
        let said = |ui: &Rc<crate::Ui>| {
            settle(1500);
            if ui.notice.is_visible() {
                ui.notice.text().to_string()
            } else {
                String::new()
            }
        };
        let change = |ui: &Rc<crate::Ui>, exposure| {
            crate::changed(
                ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            )
        };
        let mut wrong = vec![];
        let mut check = |what: &str, said: String, wanted: &str| {
            if said != wanted {
                wrong.push(format!("{what}: {said:?}"))
            }
        };
        mode(&root, 0o555);

        let ui = window("cull-00.jpg");
        crate::open_photo(&ui, root.join("cull-01.jpg"));
        assert_ne!(ui.arrived.get(), ui.opening.get());
        change(&ui, 0.4);
        arrived(&ui);
        check("the next photo", said(&ui), "");
        shut(&ui);
        let ui = window("cull-00.jpg");
        check("changed while the next one loaded", said(&ui), edits);
        read();
        shut(&ui);

        // neither place takes it, and then the data folder does
        let kept = data_dir().join("edits");
        let ui = window("cull-01.jpg");
        mode(&kept, 0o555);
        change(&ui, 0.5);
        crate::settle(&ui);
        settle(1000);
        let failed = crate::i18n::gettext("Os ajustes não puderam ser guardados.");
        assert!(said(&ui).starts_with(&failed), "{}", said(&ui));
        mode(&kept, 0o755);
        crate::write_again(&ui, None);
        check("written at the second try", said(&ui), edits);
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("and at the opening", said(&ui), edits);
        read();
        // the same of a photo that is not on the screen any more
        mode(&kept, 0o555);
        change(&ui, 0.55);
        crate::open_photo(&ui, root.join("cull-00.jpg"));
        arrived(&ui);
        settle(1000);
        mode(&kept, 0o755);
        crate::write_again(&ui, None);
        settle(1000);
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("a second try, of a photo left behind", said(&ui), edits);
        read();

        // both edited here already, and read; what is pasted is new to the person
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 2
        });
        let both = [root.join("cull-00.jpg"), root.join("cull-01.jpg")];
        paste_batch(
            &ui,
            &both,
            &revela_ajustes::Edits {
                contrast: 0.3,
                ..Default::default()
            },
            &revela_ajustes::Section::ALL,
        );
        settle(500);
        shut(&ui);
        for name in ["cull-00.jpg", "cull-01.jpg"] {
            let ui = window(name);
            check(&format!("pasted into several: {name}"), said(&ui), edits);
            read();
            shut(&ui);
        }

        let ui = window("cull-00.jpg");
        change(&ui, 0.6);
        settle(1000);
        crate::mark_open(&ui, &(Arc::new(|m: &mut Marks| m.stars = 3) as super::Change));
        change(&ui, 0.0);
        shut(&ui);
        let ui = window("cull-00.jpg");
        check("a star under edits undone", said(&ui), marks);
        shut(&ui);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        mode(&root, 0o755);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The line under the views with a long path in it: the window gets no wider, the button that closes the line stays in
    /// it, and the keyboard reaches the end of the path.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn a_long_path_under_the_views_flow() {
        let (ui, root) = window_with_the_bar("pt");
        // one folder with no place to break it at, and one with many
        let kept = PathBuf::from(format!(
            "/{}/{}/foto.toml.unread",
            "a".repeat(255),
            "fotos de casa ".repeat(18)
        ));
        let file = revela_ajustes::EditsFile::new(&root.join("other-00.png"), &data_dir());
        let mut wrong = vec![];
        for percent in [100, 150] {
            text_at(percent);
            for (wide, high) in [(1, 1), (1000, 700), (1400, 900)] {
                ui.copies.borrow_mut().clear();
                crate::say_kept(&ui);
                ui.window.set_default_size(wide, high);
                settle(1000);
                let before = (ui.window.width(), ui.window.height());
                ui.copies.borrow_mut().push((file.clone(), kept.clone()));
                crate::say_kept(&ui);
                settle(1000);
                let of = |w: &gtk::Widget| w.compute_bounds(&ui.window).unwrap();
                let now = (ui.window.width(), ui.window.height());
                let whole = gtk::graphene::Rect::new(0.0, 0.0, now.0 as f32, now.1 as f32);
                let text: &gtk::Widget = ui.kept_text.upcast_ref();
                let scroll = text
                    .ancestor(gtk::ScrolledWindow::static_type())
                    .and_downcast::<gtk::ScrolledWindow>()
                    .unwrap();
                let (seen, close) = (of(scroll.upcast_ref()), of(&ui.kept_bar.last_child().unwrap()));
                let at = format!("{wide}x{high} {percent}%");
                println!(
                    "PROOF {at}: window {before:?} then {now:?}, text {:?} seen in {seen:?}, close {close:?}",
                    of(text)
                );
                if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                    picture(
                        &ui.window,
                        &std::ffi::OsString::from(format!("{name}-{wide}-{percent}.png")),
                    );
                }
                let mut check = |what: &str, fine: bool| {
                    if !fine {
                        wrong.push(format!("{at}: {what}"))
                    }
                };
                check(
                    "the line is not on the screen",
                    ui.kept_bar.is_mapped() && ui.kept_text.text().contains(&*kept.to_string_lossy()),
                );
                check("the window grew", now.0 <= before.0);
                check(
                    "the close button is out",
                    whole.contains_rect(&close) && close.x() >= seen.x() + seen.width(),
                );
                check(
                    "the text is wider than its place",
                    of(text).x() >= seen.x() && of(text).x() + of(text).width() <= seen.x() + seen.width(),
                );
                if of(text).height() > seen.height() {
                    check(
                        "the keyboard does not stop there",
                        scroll.is_focusable() && scroll.grab_focus(),
                    );
                    scroll.emit_by_name::<bool>("scroll-child", &[&gtk::ScrollType::End, &false]);
                    settle(1500);
                    check(
                        "its end is not reached",
                        of(text).y() + of(text).height() <= seen.y() + seen.height() + 0.5,
                    );
                }
            }
        }
        text_at(100);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A window that nobody sees tells nothing. Not one of the flows: it needs a Wayland display that minimises.
    #[test]
    #[ignore = "needs a Wayland display of its own that minimises windows, and a GPU"]
    fn the_sentence_in_a_minimised_window() {
        use std::os::unix::fs::PermissionsExt;
        let (ui, root) = window_with_the_bar("pt");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
        let noted = || std::fs::read(data_dir().join("untold")).is_ok_and(|list| !list.is_empty());
        crate::changed(
            &ui,
            revela_ajustes::Edits {
                exposure: 0.4,
                ..Default::default()
            },
        );
        settle(1000);
        assert!(noted() && ui.notice.is_mapped());
        let frames = || ui.window.frame_clock().unwrap().frame_counter();
        let before = frames();
        settle(1500);
        println!("PROOF frames in sight: {before} to {}", frames());
        assert!(
            frames() > before,
            "this display draws no frames: nothing can be told by it"
        );
        ui.window.minimize();
        let mut counts = vec![frames()];
        for _ in 0..(crate::READ_AFTER.as_secs() + 3) {
            settle(1000);
            counts.push(frames());
        }
        println!("PROOF frames, one a second: {counts:?}");
        let (still, mapped, suspended) = (noted(), ui.notice.is_mapped(), ui.window.is_suspended());
        println!("PROOF minimised: noted {still}, mapped {mapped}, suspended {suspended}");
        // on Wayland it is not for the program to come back: whoever runs this shows the window again now
        wait("the window shown again", Duration::from_secs(60), || {
            !ui.window.is_suspended()
        });
        settle(crate::READ_AFTER.as_millis() as u64 + 3000);
        println!("PROOF back: noted {}", noted());
        assert!(still, "minimised, it counted as read");
        assert!(!noted(), "back in front, it is read");
        close(&ui);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// In a folder that takes nothing, once the sentence was read: a change and the close asked at once, what the line of the
    /// marks costs, and a list that cannot be read.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn after_the_sentence_was_read_flow() {
        use std::os::unix::fs::PermissionsExt;
        let (first, root) = window_with_the_bar("pt");
        let app = gtk::prelude::GtkWindowExt::application(&first.window).unwrap();
        close(&first);
        let mode =
            |of: &Path, mode| std::fs::set_permissions(of, std::fs::Permissions::from_mode(mode)).unwrap();
        let edits = &*crate::i18n::gettext(
            "A pasta desta foto não aceita gravação: os ajustes dela ficam guardados neste computador.",
        );
        let go = |ui: &Rc<crate::Ui>, name: &str| {
            crate::open_photo(ui, root.join(name));
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
                    && ui.stack.visible_child_name().as_deref() == Some("foto")
            });
        };
        let window = |name: &str| {
            let ui = crate::build(&app);
            ui.window.set_default_size(1000, 760);
            go(&ui, name);
            ui
        };
        let change = |ui: &Rc<crate::Ui>, exposure| {
            crate::changed(
                ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            )
        };
        let mut wrong = vec![];
        mode(&root, 0o555);

        let ui = window("cull-00.jpg");
        change(&ui, 0.4);
        settle(1500);
        assert_eq!(ui.notice.text(), edits);
        read();
        change(&ui, 0.6);
        ui.window.close();
        settle(4000);
        if !ui.closed.get() {
            wrong.push("asked to close, it stays".to_string());
            go(&ui, "cull-01.jpg");
            change(&ui, 0.2);
            settle(4000);
            if ui.closed.get() {
                wrong.push("and closes by itself later".to_string());
            } else {
                close(&ui);
            }
        }

        let ui = window("cull-00.jpg");
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 2
        });
        ui.library.selection.select_item(0, true);
        crate::on_key(&ui, gdk::Key::_3, gdk::ModifierType::empty());
        settle(1500);
        assert!(ui.kept_bar.is_mapped(), "the line of the marks");
        read();
        settle(1500);
        assert!(ui.kept_bar.is_mapped(), "it stays while the photo is in front");
        let clock = ui.window.frame_clock().unwrap();
        let before = clock.frame_counter();
        settle(5000);
        let drawn = clock.frame_counter() - before;
        println!("PROOF drawn in 5 s with the line read: {drawn}");
        if drawn > 1 {
            wrong.push(format!(
                "the line was read, and the window is drawn {drawn} times in 5 s"
            ));
        }
        close(&ui);

        // the list stays as it is, what comes meanwhile is only said on the screen
        let list = super::data_dir().join("untold");
        let ui = window("cull-01.jpg");
        let there = std::fs::read(&list).unwrap_or_default();
        std::fs::write(&list, &there).unwrap();
        mode(&list, 0);
        change(&ui, 0.8);
        settle(1500);
        if ui.notice.text() != edits {
            wrong.push(format!("with the list out of reach: {:?}", ui.notice.text()));
        }
        close(&ui);
        mode(&list, 0o600);
        if std::fs::read(&list).unwrap() != there {
            wrong.push("the list out of reach was written over".to_string());
        }
        mode(&root, 0o755);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The longer side of the first picture of the looks strip.
    fn look_edge(ui: &Rc<crate::Ui>) -> i32 {
        fn first(of: &gtk::Widget) -> Option<gtk::Picture> {
            std::iter::successors(of.first_child(), |w| w.next_sibling())
                .find_map(|w| w.clone().downcast().ok().or_else(|| first(&w)))
        }
        let shown = first(ui.looks.root.upcast_ref()).and_then(|p| p.paintable());
        shown.map_or(0, |p| p.intrinsic_width().max(p.intrinsic_height()))
    }

    /// Gives the private display of the flows another scale, and tells the window by its surface, as Wayland's do when it
    /// goes to a monitor of another scale: this display tells only the monitor.
    fn scale_of_the_display(ui: &Rc<crate::Ui>, scale: i32) {
        #[link(name = "gtk-4")]
        unsafe extern "C" {
            fn gdk_broadway_display_set_surface_scale(display: *mut std::ffi::c_void, scale: std::ffi::c_int);
        }
        let display = gdk::Display::default().unwrap();
        assert_eq!(
            display.type_().name(),
            "GdkBroadwayDisplay",
            "only the flows' own display"
        );
        // SAFETY: the display is a Broadway one, which is what the function takes, and this is the thread of GTK
        unsafe { gdk_broadway_display_set_surface_scale(display.as_ptr().cast(), scale) };
        ui.window.surface().unwrap().notify("scale-factor");
    }

    /// The photo is developed for the place it has on the screen, whatever changes that place, and not at each step of a drag.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_photo_at_the_size_of_its_place_flow() {
        let (first, root) = window_with_the_bar("pt");
        let app = gtk::prelude::GtkWindowExt::application(&first.window).unwrap();
        close(&first);
        make_sized(&root, 1);
        let photo = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "jpg"))
            .unwrap();
        let open = |ui: &Rc<crate::Ui>| {
            crate::open_photo(ui, photo.clone());
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
                    && ui.stack.visible_child_name().as_deref() == Some("foto")
            });
            // a window that no one looks at is laid out when the display gets to it
            wait("its place", Duration::from_secs(30), || ui.picture.width() > 0);
            settle(1500);
        };
        let window = || {
            let ui = crate::build(&app);
            crate::show_view(&ui, false);
            crate::set_mode(&ui, crate::simple::Mode::Pro);
            ui.window.set_default_size(1000, 760);
            ui
        };
        let wrong = RefCell::new(vec![]);
        // the photo is 3 by 2 and larger than any of these
        let check = |ui: &Rc<crate::Ui>, what: &str| {
            let scale = ui.window.scale_factor() as f64;
            let (w, h) = (
                ui.picture.width() as f64 * scale,
                ui.picture.height() as f64 * scale,
            );
            let (shown, whole) = (ui.picture.paintable().unwrap(), w.min(h * 1.5));
            let zoomed = ui.state.borrow().zoom.is_some();
            let want = if zoomed {
                (w as i32, h as i32)
            } else {
                (whole.round() as i32, (whole / 1.5).round() as i32)
            };
            let got = (shown.intrinsic_width(), shown.intrinsic_height());
            println!("PROOF {what}: place {w} x {h}, developed {got:?}, wanted {want:?}");
            if (got.0 - want.0).abs() > 1 || (got.1 - want.1).abs() > 1 {
                wrong
                    .borrow_mut()
                    .push(format!("{what}: developed at {got:?} and not {want:?}"));
            }
        };
        let serial = |ui: &Rc<crate::Ui>| ui.state.borrow().serial;

        let ui = window();
        ui.window.present();
        settle(500);
        open(&ui);
        check(&ui, "a small window");
        ui.window.maximize();
        settle(1500);
        check(&ui, "maximised");
        ui.window.unmaximize();
        settle(1500);
        check(&ui, "small again");
        let before = serial(&ui);
        for step in 1..=20 {
            ui.window.set_default_size(1000 + step * 20, 760 + step * 5);
            settle(40);
        }
        settle(1500);
        check(&ui, "its border dragged");
        let asked = serial(&ui) - before;
        println!("PROOF developed {asked} times in 20 steps");
        if asked > 5 {
            wrong
                .borrow_mut()
                .push(format!("developed {asked} times in the 20 steps of a drag"));
        }
        let before = serial(&ui);
        settle(3000);
        assert_eq!(serial(&ui), before, "nothing changes, and nothing is developed");
        crate::set_mode(&ui, crate::simple::Mode::Simple);
        settle(1500);
        check(&ui, "with no columns");
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        settle(1500);
        crate::show_view(&ui, true);
        ui.window.set_default_size(1000, 760);
        settle(1500);
        crate::show_view(&ui, false);
        settle(1500);
        check(&ui, "changed behind the Library");
        // its place changes while a picture of it is on its way
        crate::request(&ui);
        ui.window.set_default_size(1100, 800);
        settle(1500);
        check(&ui, "changed while it was being developed");
        // a place that changes and is back before the wait ends: nothing is developed (given by hand, as a window with no
        // one looking at it is drawn too seldom for that)
        let width = || ui.masks.frame.width();
        let (before, was) = (serial(&ui), (width(), ui.masks.frame.height()));
        for narrower in [40, 0] {
            let place = gtk::Allocation::new(0, 0, was.0 - narrower, was.1);
            ui.masks.frame.size_allocate(&place, -1);
            assert_eq!(width(), was.0 - narrower);
            assert!(ui.place_wait.borrow().is_some(), "the change was seen");
        }
        settle(600);
        assert_eq!((width(), ui.masks.frame.height()), was, "the place as it was");
        assert_eq!(
            serial(&ui),
            before,
            "developed again for a place that is as it was"
        );
        // to a monitor of another scale and back, with the same place: once each time
        for scale in [2, 1] {
            let (before, was) = (serial(&ui), (width(), ui.masks.frame.height()));
            scale_of_the_display(&ui, scale);
            wait("the scale", Duration::from_secs(10), || {
                ui.window.scale_factor() == scale
            });
            settle(1500);
            assert_eq!((width(), ui.masks.frame.height()), was, "the same place");
            check(&ui, &format!("at the scale {scale}"));
            assert_eq!(serial(&ui) - before, 1, "developed once at the scale {scale}");
            let edge = crate::looks_strip::EDGE as i32 * scale;
            wait("the looks at the new scale", Duration::from_secs(30), || {
                look_edge(&ui) == edge
            });
        }
        close(&ui);

        let ui = window();
        ui.window.maximize();
        ui.window.present();
        settle(1500);
        open(&ui);
        check(&ui, "the first photo of a maximised window");
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
        assert!(wrong.borrow().is_empty(), "{}", wrong.borrow().join("\n"));
    }

    /// A photo on which the reader panics is one that cannot be read, wherever its picture is made, and takes nothing else
    /// with it: not the threads of the grid, not the photo that is read again.
    #[test]
    #[ignore = "opens windows"]
    fn the_reader_that_panics_flow() {
        let (first, root) = window_with_the_bar("pt");
        let app = gtk::prelude::GtkWindowExt::application(&first.window).unwrap();
        close(&first);
        // more of them than the grid has threads, and the last asked for is the first made
        for i in 0..6 {
            std::fs::write(root.join(format!("panics-{i}.jpg")), b"text").unwrap();
        }
        let ui = crate::build(&app);
        crate::show_view(&ui, true);
        let lib = &ui.library;
        wait("the grid", Duration::from_secs(60), || lib.store.n_items() == 8);
        wait("the thumbnails", Duration::from_secs(60), || {
            let pictured = lib.cells.borrow().iter().filter(|c| c.has_picture.get()).count();
            pictured == 2 && lib.failed.borrow().len() == 6
        });
        // the Cull, and the Survey; the Compare has its pictures from the same place
        let key = |k, held| crate::on_key(&ui, k, held);
        lib.selection.unselect_all();
        lib.selection.select_item(2, true);
        key(gdk::Key::c, gdk::ModifierType::empty());
        assert!(crate::in_cull(&ui));
        while !ui.cull.current().unwrap().path.ends_with("panics-0.jpg") {
            key(gdk::Key::Right, gdk::ModifierType::empty());
        }
        wait("the Cull to say it", Duration::from_secs(30), || {
            ui.cull.told() == "Não foi possível ler esta foto."
        });
        key(gdk::Key::Escape, gdk::ModifierType::empty());
        wait("the grid again", Duration::from_secs(30), || {
            lib.store.n_items() == 8
        });
        lib.selection.select_all();
        key(gdk::Key::n, gdk::ModifierType::empty());
        assert!(crate::in_survey(&ui));
        for (name, unreadable) in [("cull-00.jpg", false), ("panics-0.jpg", true)] {
            for _ in 0..8 {
                key(gdk::Key::Left, gdk::ModifierType::empty());
            }
            while !ui.survey.current().unwrap().path.ends_with(name) {
                key(gdk::Key::Right, gdk::ModifierType::empty());
            }
            settle(1500);
            assert_eq!(
                ui.survey.told() == "Não foi possível ler esta foto.",
                unreadable,
                "{name}: {}",
                ui.survey.told()
            );
        }
        key(gdk::Key::Escape, gdk::ModifierType::empty());

        // a photo whose masks cannot be read comes without them, and says so; the card lost it, and it comes again
        let photo = root.join("maps-panic.jpg");
        std::fs::copy(root.join("cull-00.jpg"), &photo).unwrap();
        let file = EditsFile::new(&photo, &data_dir());
        let map = revela_ajustes::Map {
            width: 1,
            height: 1,
            values: vec![0],
        };
        let kept = glib::MainContext::default().block_on(crate::found::keep(&file, (b"m".to_vec(), map)));
        let id = kept.ok().unwrap().0;
        let of = revela_ajustes::Found::Sky;
        let shape = revela_ajustes::Shape::Map {
            of,
            map: id.clone(),
            corrected: false,
            invert: false,
            strokes: vec![],
        };
        let masks = vec![revela_ajustes::Mask {
            shape,
            ..Default::default()
        }];
        file.save(&revela_ajustes::Edits {
            masks,
            ..Default::default()
        })
        .unwrap();
        crate::open_photo(&ui, photo.clone());
        let come = || ui.arrived.get() == ui.opening.get();
        wait("the opening", Duration::from_secs(120), come);
        settle(1500);
        let lacks = "Esta foto tem uma máscara que não pode ser mostrada.";
        assert!(crate::says(&ui, lacks), "{}", ui.notice.text());
        ui.notice.set_visible(false);
        crate::card_lost(&ui);
        wait("the photo read again", Duration::from_secs(60), come);
        settle(1000);
        assert!(crate::says(&ui, lacks), "it never came back to the card");
        // what is changed while it opens again is not lost, nor are the masks when that is saved
        crate::open_photo(&ui, photo.clone());
        let now = ui.state.borrow().history.current().clone();
        crate::changed(&ui, revela_ajustes::Edits { exposure: 0.7, ..now });
        assert!(!come(), "on its way");
        wait("the opening", Duration::from_secs(120), come);
        settle(1500);
        let now = ui.state.borrow().history.current().clone();
        assert_eq!(now.exposure, 0.7);
        crate::changed(&ui, revela_ajustes::Edits { contrast: 0.2, ..now });
        crate::settle(&ui);
        revela_ajustes::wait_for_writes();
        let saved = file.load().unwrap().unwrap();
        assert_eq!((saved.exposure, saved.contrast, saved.masks.len()), (0.7, 0.2, 1));
        assert!(file.load_map(&id).is_ok(), "the file of the mask went");
        // nor does the way back of a paste stop at them
        let had = revela_ajustes::Edits {
            exposure: 0.1,
            ..saved
        };
        ui.undo_batch.replace(vec![(file, had)]);
        undo_batch(&ui);
        assert_eq!(ui.state.borrow().history.current().exposure, 0.1);
        // and an export goes on without them, and tells it
        let out = crate::export::develop(
            &ui.state.borrow().worker,
            &data_dir(),
            Some(64),
            &Default::default(),
            &photo,
        );
        assert!(out.unwrap().2.is_some());
        close(&ui);
    }

    /// Said is not read: behind another view, under another notice, or left for the next photo, the sentence is still to be told.
    #[test]
    #[ignore = "opens windows"]
    fn the_folder_said_and_not_read_flow() {
        use std::os::unix::fs::PermissionsExt;
        let (first, root) = window_with_the_bar("pt");
        let app = gtk::prelude::GtkWindowExt::application(&first.window).unwrap();
        close(&first);
        let mode = |mode| std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        let edits = &*crate::i18n::gettext(
            "A pasta desta foto não aceita gravação: os ajustes dela ficam guardados neste computador.",
        );
        let marks = &*crate::i18n::gettext(
            "A pasta desta foto não aceita gravação: as marcas dela ficam guardadas neste computador.",
        );
        let go = |ui: &Rc<crate::Ui>, name: &str| {
            crate::open_photo(ui, root.join(name));
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
                    && ui.stack.visible_child_name().as_deref() == Some("foto")
            });
        };
        let window = |name: &str| {
            let ui = crate::build(&app);
            ui.window.set_default_size(1000, 760);
            go(&ui, name);
            ui
        };
        let shut = |ui: &Rc<crate::Ui>| {
            ui.window.close();
            wait("the end of the window", Duration::from_secs(20), || {
                ui.closed.get()
            });
            wait("what it was writing", Duration::from_secs(20), || {
                crate::CLOSING.load(std::sync::atomic::Ordering::Relaxed) == 0
            });
        };
        let said = |ui: &Rc<crate::Ui>| {
            settle(1500);
            if ui.notice.is_visible() {
                ui.notice.text().to_string()
            } else {
                String::new()
            }
        };
        let change = |ui: &Rc<crate::Ui>, exposure| {
            crate::changed(
                ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            )
        };
        let mut wrong = vec![];
        let mut check = |what: &str, said: String, wanted: &str| {
            if said != wanted {
                wrong.push(format!("{what}: {said:?}"))
            }
        };
        mode(0o555);

        let ui = window("cull-00.jpg");
        change(&ui, 0.4);
        crate::show_view(&ui, true);
        read();
        shut(&ui);
        let ui = window("cull-00.jpg");
        check("said behind the Library", said(&ui), edits);
        crate::show_notice(&ui, "x");
        read();
        shut(&ui);
        let ui = window("cull-00.jpg");
        check("another notice took its place", said(&ui), edits);
        crate::show_notice(&ui, "x");
        change(&ui, 0.45);
        check(
            "and the next change says it under that one",
            said(&ui),
            &format!("x\n{edits}"),
        );
        go(&ui, "cull-01.jpg");
        shut(&ui);
        let ui = window("cull-00.jpg");
        check("told at the opening, left for another photo", said(&ui), edits);
        // behind another view the time stops, and goes on when it is back
        crate::show_view(&ui, true);
        read();
        crate::show_view(&ui, false);
        read();
        shut(&ui);
        let ui = window("cull-00.jpg");
        check("read when back from the Library", said(&ui), "");

        go(&ui, "cull-01.jpg");
        change(&ui, 0.5);
        go(&ui, "cull-00.jpg");
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("changed, left for another photo", said(&ui), edits);
        read();
        // changed again after it was read, and left
        change(&ui, 0.55);
        go(&ui, "cull-00.jpg");
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("read, changed and left", said(&ui), "");

        go(&ui, "cull-00.jpg");
        crate::mark_open(&ui, &(Arc::new(|m: &mut Marks| m.stars = 3) as super::Change));
        go(&ui, "cull-01.jpg");
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("the photo after the one marked", said(&ui), "");
        shut(&ui);
        let ui = window("cull-00.jpg");
        check("the photo marked", said(&ui), marks);
        read();

        go(&ui, "cull-01.jpg");
        change(&ui, 0.7);
        settle(1000);
        change(&ui, 0.0);
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("everything undone, nothing is kept", said(&ui), "");
        shut(&ui);

        // the folder takes files, and what is written there fails, as on a card with no room
        mode(0o755);
        std::fs::write(root.join(revela_ajustes::FOLDER), "").unwrap();
        *crate::untold::tests::ROOM.lock().unwrap() = Some(0);
        let ui = window("cull-01.jpg");
        change(&ui, 0.8);
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("a full card", said(&ui), edits);
        shut(&ui);
        *crate::untold::tests::ROOM.lock().unwrap() = None;
        let ui = window("cull-01.jpg");
        check("a card with room again", said(&ui), "");
        shut(&ui);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A folder that takes nothing, and the window closed before the person could read where the edits or the marks went:
    /// the photo says it the next time it opens, once, and not when it was read or is no longer so.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_folder_told_at_the_next_opening_flow() {
        use std::os::unix::fs::PermissionsExt;
        // as with a card: with none the window says one thing more
        crate::PRETENDED.set(Some(false));
        let (first, root) = window_with_the_bar("pt");
        let app = gtk::prelude::GtkWindowExt::application(&first.window).unwrap();
        close(&first);
        let mode = |mode| std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        let edits = &*crate::i18n::gettext(
            "A pasta desta foto não aceita gravação: os ajustes dela ficam guardados neste computador.",
        );
        let marks = &*crate::i18n::gettext(
            "A pasta desta foto não aceita gravação: as marcas dela ficam guardadas neste computador.",
        );
        let window = |name: &str| {
            let ui = crate::build(&app);
            ui.window.set_default_size(1000, 760);
            crate::open_photo(&ui, root.join(name));
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
                    && ui.stack.visible_child_name().as_deref() == Some("foto")
            });
            ui
        };
        let shut = |ui: &Rc<crate::Ui>| {
            ui.window.close();
            wait("the end of the window", Duration::from_secs(20), || {
                ui.closed.get()
            });
        };
        let said = |ui: &Rc<crate::Ui>| {
            settle(1500);
            if ui.notice.is_visible() {
                ui.notice.text().to_string()
            } else {
                String::new()
            }
        };
        let change = |ui: &Rc<crate::Ui>, exposure| {
            crate::changed(
                ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            )
        };
        let mut wrong = vec![];
        let mut check = |what: &str, said: String, wanted: &str| {
            if said != wanted {
                wrong.push(format!("{what}: {said:?}"))
            }
        };
        mode(0o555);

        let ui = window("cull-00.jpg");
        check("a photo never changed", said(&ui), "");
        change(&ui, 0.4);
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("another photo of the folder", said(&ui), "");
        shut(&ui);
        let ui = window("cull-00.jpg");
        assert_eq!(ui.state.borrow().history.current().exposure, 0.4);
        check("the edits, closed at once", said(&ui), edits);
        if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
            settle(2000);
            picture(
                &ui.window,
                &std::ffi::OsString::from(format!("{name}-abrir-de-novo.png")),
            );
        }
        change(&ui, 0.5);
        check("a change after that says it no more", said(&ui), edits);
        // closed again before it could be read
        shut(&ui);
        let ui = window("cull-00.jpg");
        check("closed again at once", said(&ui), edits);
        read();
        shut(&ui);
        let ui = window("cull-00.jpg");
        check("read, it is not said again", said(&ui), "");
        shut(&ui);

        let ui = window("cull-01.jpg");
        crate::mark_open(&ui, &(Arc::new(|m: &mut Marks| m.stars = 3) as super::Change));
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("the marks, closed at once", said(&ui), marks);
        read();
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("the marks, read", said(&ui), "");
        // a photo with edits of its own, whose sentence was read, gets a mark
        shut(&ui);
        let ui = window("cull-00.jpg");
        crate::mark_open(&ui, &(Arc::new(|m: &mut Marks| m.stars = 2) as super::Change));
        shut(&ui);
        let ui = window("cull-00.jpg");
        check("a mark on a photo with edits", said(&ui), marks);
        read();

        // asked to close twice, it does not wait for the disk
        change(&ui, 0.6);
        ui.window.close();
        ui.window.close();
        assert!(ui.closed.get(), "it goes at once");
        settle(1000);
        let ui = window("cull-00.jpg");
        check("the edits, asked to close twice", said(&ui), edits);
        read();
        shut(&ui);

        // marks given in the Cull, where the line under it says it
        let ui = window("cull-00.jpg");
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 2
        });
        for k in [gdk::Key::c, gdk::Key::_4] {
            crate::on_key(&ui, k, gdk::ModifierType::empty());
        }
        marks_known(&ui);
        let below = |ui: &Rc<crate::Ui>| {
            if ui.kept_bar.is_visible() {
                ui.kept_text.text().to_string()
            } else {
                String::new()
            }
        };
        let of_the_folder = crate::i18n::gettext(
            "A pasta {pasta} não aceita gravação: as marcas das fotos dela ficam guardadas neste computador.",
        )
        .replace("{pasta}", "photos");
        check("the line in the Cull", below(&ui), &of_the_folder);
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("no notice of the folder", said(&ui), "");
        check("the line at the next opening", below(&ui), &of_the_folder);
        read();
        shut(&ui);
        let ui = window("cull-01.jpg");
        check("the line, read", below(&ui), "");

        change(&ui, 0.3);
        shut(&ui);
        mode(0o755);
        let ui = window("cull-01.jpg");
        check("the folder takes them by now", said(&ui), "");
        shut(&ui);
        // asked to close twice with a mark on its way: the window goes at once, and the mark is written before the program ends
        let ui = window("cull-01.jpg");
        let photo = ui.state.borrow().photo.clone().unwrap();
        let folder = photo.parent().unwrap();
        revela_ajustes::slow_disk::set_reads(folder, Duration::from_secs(2));
        crate::mark_open(&ui, &(Arc::new(|m: &mut Marks| m.stars = 1) as super::Change));
        ui.window.close();
        ui.window.close();
        assert!(ui.closed.get());
        revela_ajustes::wait_for_writes();
        revela_ajustes::slow_disk::set_reads(folder, Duration::ZERO);
        let kept = EditsFile::new(&photo, &data_dir()).load_marks().unwrap();
        assert_eq!(kept.stars, 1);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        wait("the end of the windows", Duration::from_secs(20), || {
            crate::CLOSING.load(std::sync::atomic::Ordering::Relaxed) == 0
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The reasons as the person reads them: what the system answered, the file not written, the file not read, a newer
    /// version, not read when it opened, damaged edits, not a photo, a photo not read to its end, a RAW that does not
    /// develop, another export in the way, and the text of a library.
    fn reasons_in(language: &str) -> [&'static str; 11] {
        match language {
            "en" => [
                "The system answered: {}.",
                "File that could not be written: {}",
                "File that could not be read: {}",
                "The edits and marks of this photo were written by a newer version of Revela. Update Revela to use them.",
                "The saved edits could not be read when the photo was opened. Open the photo again.",
                "The edits file of this photo is damaged.",
                "This file is not a photo that Revela can open.",
                "The photo file may be damaged or incomplete.",
                "This RAW cannot be developed.",
                "Another export is writing to this same place. Try again in a moment.",
                "Technical detail: {}",
            ],
            "es" => [
                "El sistema respondió: {}.",
                "Archivo que no se pudo guardar: {}",
                "Archivo que no se pudo leer: {}",
                "Los ajustes y las marcas de esta foto los guardó una versión más nueva de Revela. Actualiza Revela para usarlos.",
                "No se pudieron leer los ajustes guardados al abrir la foto. Ábrela de nuevo.",
                "El archivo de ajustes de esta foto está dañado.",
                "Este archivo no es una foto que Revela pueda abrir.",
                "El archivo de la foto puede estar dañado o incompleto.",
                "Este RAW no se puede revelar.",
                "Otra exportación está escribiendo en este mismo lugar. Inténtalo de nuevo en unos instantes.",
                "Detalle técnico: {}",
            ],
            _ => [
                "O sistema respondeu: {}.",
                "Arquivo que não pôde ser gravado: {}",
                "Arquivo que não pôde ser lido: {}",
                "Os ajustes e as marcas desta foto foram gravados por uma versão mais nova do Revela. Atualize o Revela para usá-los.",
                "Os ajustes guardados não puderam ser lidos quando a foto foi aberta. Abra a foto de novo.",
                "O arquivo de ajustes desta foto está danificado.",
                "Este arquivo não é uma foto que o Revela saiba abrir.",
                "O arquivo da foto pode estar danificado ou incompleto.",
                "Este RAW não pode ser revelado.",
                "Outra exportação está gravando neste mesmo lugar. Tente de novo em instantes.",
                "Detalhe técnico: {}",
            ],
        }
    }

    /// Everything that can go wrong and is told: the sentence, and under it the reason in the person's language; the text
    /// of a library only after the words that say so, and no number of the system's errors.
    fn the_reasons(language: &str) {
        use std::os::unix::fs::PermissionsExt;
        // as with a card: with none the Subject mask is off
        crate::PRETENDED.set(Some(false));
        let (ui, root) = window_with_the_bar(language);
        let [
            system,
            not_written,
            not_read,
            newer,
            not_read_then,
            damaged,
            not_a_photo,
            incomplete,
            raw,
            _,
            technical,
        ] = reasons_in(language);
        let mode =
            |dir: &Path, mode| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        let t = crate::i18n::gettext;
        let denied = system.replace(
            "{}",
            match language {
                "en" => "Permission denied",
                "es" => "Permiso denegado",
                _ => "Permissão negada",
            },
        );
        let missing = std::io::Error::from_raw_os_error(2).to_string();
        let missing = system.replace("{}", missing.strip_suffix(" (os error 2)").unwrap());
        let (photo, other) = (root.join("cull-00.jpg"), root.join("cull-01.jpg"));
        let hidden = root.join(".revela");
        let (file, data) = (hidden.join("cull-01.jpg.revela"), data_dir().join("edits"));
        std::fs::create_dir_all(&hidden).unwrap();
        std::fs::create_dir_all(&data).unwrap();

        // `{}` stands for any text, but not for none
        let is = |said: &str, wanted: &str| match wanted.split_once("{}") {
            Some((before, after)) => {
                said.len() > wanted.len() - 2 && said.starts_with(before) && said.ends_with(after)
            }
            None => said == wanted,
        };
        let wrong = RefCell::new(vec![]);
        let check = |what: &str, said: &str, wanted: &[&str]| {
            let lines: Vec<_> = said.lines().collect();
            if lines.len() != wanted.len()
                || !lines.iter().zip(wanted).all(|(l, w)| is(l, w))
                || said.contains("(os error")
            {
                wrong.borrow_mut().push(format!("{what}: {said:?}"));
            }
        };
        let shot = |n: &str| {
            if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                settle(2500);
                picture(&ui.window, &std::ffi::OsString::from(format!("{name}-{n}.png")));
            }
        };
        let notice = || {
            settle(700);
            let said = if ui.notice.is_visible() {
                ui.notice.text().to_string()
            } else {
                String::new()
            };
            ui.notice.set_visible(false);
            said
        };
        let open = |p: &Path| {
            crate::open_photo(&ui, p.to_path_buf());
            wait("the photo read", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(500);
        };
        let change = |exposure| {
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            );
            crate::settle(&ui);
            wait("the edits written", Duration::from_secs(20), || {
                ui.writing.get() == 0
            });
        };
        // A whole picture takes away what is said of the card, which here only seems to fail. The program asks for one by
        // itself: with the notice gone, the line at the foot may show, and the photo has another place. So the window is
        // laid out first, and the picture of the place it has then is waited for: none is on its way after it.
        let pictured = || {
            let clock = ui.window.frame_clock().unwrap();
            let laid = Rc::new(Cell::new(false));
            let seen = clock.connect_after_paint({
                let laid = laid.clone();
                move |_| laid.set(true)
            });
            clock.request_phase(gdk::FrameClockPhase::LAYOUT | gdk::FrameClockPhase::AFTER_PAINT);
            wait("the window laid out", Duration::from_secs(10), || laid.get());
            clock.disconnect(seen);
            wait("the place seen to", Duration::from_secs(10), || {
                ui.place_wait.borrow().is_none()
            });
            ui.card_told.replace("until the picture".into());
            crate::request(&ui);
            wait("the picture", Duration::from_secs(30), || {
                ui.card_told.borrow().is_empty()
            });
        };
        let written = || {
            wait("the edits written", Duration::from_secs(20), || {
                ui.writing.get() == 0
            });
        };
        let three = |m: &mut Marks| m.stars = 3;

        // the edits of the photo, as it opens, and as it is changed and marked
        let stays = t(
            "Os ajustes guardados desta foto não puderam ser lidos; ela abre sem eles, e o arquivo fica como está.",
        );
        let aside = t(
            "Os ajustes guardados desta foto não puderam ser lidos, e ela abre sem eles. Na primeira mudança, o arquivo antigo é guardado no mesmo lugar, com .unread no nome.",
        );
        let not_saved = t("Os ajustes não puderam ser guardados.");
        const NEWER: &str = "version = 99\n[edits]\nexposure = 0.9\n";
        std::fs::write(&file, NEWER).unwrap();
        open(&other);
        shot("abrir");
        check("opening, newer", &notice(), &[&stays, newer]);
        change(0.2);
        check("a change, newer", &notice(), &[&not_saved, newer]);
        crate::mark_open(&ui, &(Arc::new(three) as super::Change));
        check(
            "a mark, newer",
            &notice(),
            &[&t("As marcas não puderam ser guardadas."), newer],
        );
        // what was not written goes with the next, or it would be over what is put there now
        std::fs::remove_file(&file).unwrap();
        change(0.25);
        for (what, bytes) in [
            ("no version", &b"[edits]\nexposure = 0.9\n"[..]),
            ("not of ours", b"not of ours"),
            ("no text", b"\xff\xfe\x00"),
            ("a wrong value", b"version = 1\n[edits]\nexposure = \"a\"\n"),
        ] {
            open(&photo);
            // the copy kept of the one before would be the edits
            for old in std::fs::read_dir(&hidden)
                .unwrap()
                .flatten()
                .filter(|f| f.file_name() != "cull-00.jpg.revela")
            {
                std::fs::remove_file(old.path()).unwrap();
            }
            std::fs::write(&file, bytes).unwrap();
            ui.notice.set_visible(false);
            open(&other);
            check(
                &format!("opening, {what}"),
                &notice(),
                &[&aside, damaged, technical],
            );
        }
        open(&photo);
        std::fs::write(&file, "version = 1\n[edits]\n").unwrap();
        mode(&file, 0);
        open(&other);
        check("opening, not reached", &notice(), &[&stays, not_read, &denied]);
        change(0.3);
        check("a change after that", &notice(), &[&not_saved, not_read_then]);
        mode(&file, 0o644);
        std::fs::remove_file(&file).unwrap();

        // nowhere takes the edits; and then only the copy finds a place
        open(&photo);
        open(&other);
        notice();
        [&hidden, &data].iter().for_each(|d| mode(d, 0o555));
        change(0.4);
        // the card fails over it, and is well again
        let card = t(
            "A placa de vídeo não deu conta da foto; a memória dela pode ter acabado. Feche outros programas que usam a placa e tente de novo.",
        );
        let the_card_fails = || {
            crate::tell_card(&ui, &revela_render::Error::Lost);
            ui.notice.text().to_string()
        };
        check(
            "the card, over a change refused",
            &the_card_fails(),
            &[&card, &not_saved, not_written, &denied],
        );
        check(
            "the card again",
            &the_card_fails(),
            &[&card, &not_saved, not_written, &denied],
        );
        crate::request(&ui);
        wait("the card to be well again", Duration::from_secs(30), || {
            !crate::says(&ui, &card)
        });
        check(
            "a change, refused",
            &notice(),
            &[&not_saved, not_written, &denied],
        );
        let map = revela_ajustes::Map {
            width: 1,
            height: 1,
            values: vec![0],
        };
        let went = glib::MainContext::default().block_on(crate::found::keep(
            &EditsFile::new(&other, &data_dir()),
            (b"m".to_vec(), map),
        ));
        let k = revela_ajustes::Found::Subject;
        check(
            "a mask, refused",
            &went.unwrap_err().say(k),
            &[
                &t("A máscara do assunto não pôde ser guardada, e por isso não foi feita."),
                not_written,
                &denied,
            ],
        );
        // refused again after the card failed
        pictured();
        the_card_fails();
        crate::write_again(&ui, None);
        written();
        check(
            "refused, under the card",
            &notice(),
            &[&card, &not_saved, not_written, &denied],
        );
        // over another photo, and under why one did not open, it says whose they are
        let of_another =
            t("Os ajustes de {foto} não puderam ser guardados.").replace("{foto}", "cull-01.jpg");
        std::fs::write(root.join("estragada.jpg"), b"text").unwrap();
        for (next, above) in [(photo.clone(), 0), (root.join("estragada.jpg"), 3)] {
            open(&next);
            if above == 0 {
                notice();
            }
            crate::write_again(&ui, None);
            written();
            let said = notice();
            let under: Vec<_> = said.lines().skip(above).collect();
            check(
                "of another photo",
                &under.join("\n"),
                &[&of_another, not_written, &denied],
            );
        }
        // nor does that take away what is said of the photo on the screen, and still true
        open(&photo);
        notice();
        mode(&data, 0o755);
        change(0.3);
        pictured();
        the_card_fails();
        mode(&data, 0o555);
        crate::write_again(&ui, None);
        written();
        assert!(crate::says(&ui, &of_another), "{}", ui.notice.text());
        assert!(
            crate::says(&ui, &crate::edits_elsewhere()),
            "{}",
            ui.notice.text()
        );
        [&hidden, &data].iter().for_each(|d| mode(d, 0o755));
        change(0.31);
        [&hidden, &data].iter().for_each(|d| mode(d, 0o555));
        notice();
        open(&other);
        check(
            "its own photo again",
            &notice(),
            &[&not_saved, not_written, &denied],
        );
        change(0.45);
        the_card_fails();
        [&hidden, &data].iter().for_each(|d| mode(d, 0o755));
        change(0.5);
        crate::request(&ui);
        wait(
            "the edits written and the card well: nothing left to say",
            Duration::from_secs(30),
            || !ui.notice.is_visible(),
        );
        // kept in this computer, the card fails, and then not even here
        mode(&hidden, 0o555);
        change(0.52);
        pictured();
        the_card_fails();
        assert!(
            crate::says(&ui, &crate::edits_elsewhere()),
            "{}",
            ui.notice.text()
        );
        mode(&data, 0o555);
        ui.state.borrow_mut().history.set(revela_ajustes::Edits {
            exposure: 0.53,
            ..Default::default()
        });
        crate::write(&ui);
        written();
        check(
            "no longer kept here",
            &notice(),
            &[&card, &not_saved, not_written, &denied],
        );
        [&hidden, &data].iter().for_each(|d| mode(d, 0o755));
        change(0.5);
        crate::request(&ui);
        wait("all well", Duration::from_secs(30), || {
            ui.unsaved.borrow().is_empty() && ui.card_told.borrow().is_empty()
        });
        notice();
        wrong.borrow_mut().extend(the_card_over_the_folder(&ui, language));

        // photos that do not open, here and in an export
        let cannot = t("Não foi possível abrir a foto.");
        let worker = revela_render::Worker::start(|_| {}).unwrap();
        let export = |p: &Path| {
            crate::export::develop(&worker, &data_dir(), None, &Default::default(), p)
                .map_err(crate::export::Failed::said)
                .err()
                .unwrap_or_default()
        };
        for (name, bytes, wanted, exported) in [
            (
                "a.jpg",
                Some(&b"text"[..]),
                &[&cannot, incomplete, technical][..],
                &[incomplete, technical][..],
            ),
            (
                "b.png",
                Some(b"\x89PNG\r\n\x1a\n1234"),
                &[&cannot, incomplete, technical],
                &[incomplete, technical],
            ),
            (
                "c.jpg",
                Some(b""),
                &[&cannot, incomplete, technical],
                &[incomplete, technical],
            ),
            (
                "e.tif",
                Some(b"II*\0garbage12345678"),
                &[&cannot, incomplete, technical],
                &[incomplete, technical],
            ),
            (
                "h.heic",
                Some(b"text"),
                &[&cannot, incomplete, technical],
                &[incomplete, technical],
            ),
            (
                "d.arw",
                Some(b"II*\0garbage"),
                &[raw, technical],
                &[raw, technical],
            ),
            (
                "panics.jpg",
                Some(b"text"),
                &[&cannot, incomplete, technical],
                &[incomplete, technical],
            ),
            ("f.txt", Some(b"text"), &[&cannot, not_a_photo], &[not_a_photo]),
            ("none.jpg", None, &[&cannot, &missing], &[&missing]),
            ("none.heic", None, &[&cannot, &missing], &[&missing]),
            ("none.arw", None, &[&cannot, &missing], &[&missing]),
        ] {
            if let Some(bytes) = bytes {
                std::fs::write(root.join(name), bytes).unwrap();
            }
            open(&root.join(name));
            if name == "a.jpg" {
                shot("foto");
            }
            check(&format!("opening {name}"), &notice(), wanted);
            check(&format!("exporting {name}"), &export(&root.join(name)), exported);
            let _ = std::fs::remove_file(root.join(name));
        }
        mode(&other, 0);
        open(&other);
        check(
            "opening a photo that may not be read",
            &notice(),
            &[&cannot, &denied],
        );
        mode(&other, 0o644);
        std::fs::write(&file, NEWER).unwrap();
        check("exporting, newer", &export(&other), &[newer]);
        std::fs::remove_file(&file).unwrap();
        open(&photo);
        notice();
        let locked = root.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        mode(&locked, 0o555);
        crate::export_to(
            &ui,
            &on_screen(&ui),
            locked.join("x.png"),
            crate::export::Format::Png { sixteen: false },
            Some(64),
            false,
            None,
        );
        wait("the export", Duration::from_secs(60), || {
            ui.exporting.borrow().is_empty()
        });
        check(
            "an export, refused",
            &notice(),
            &[&t("A foto não pôde ser exportada."), &denied],
        );
        mode(&locked, 0o755);

        // the card
        let slow = t(
            "A placa de vídeo não deu conta da foto; a memória dela pode ter acabado. Feche outros programas que usam a placa e tente de novo.",
        );
        check(
            "the card, lost",
            &crate::card_failed(&revela_render::Error::Lost),
            &[&slow],
        );
        check(
            "the card",
            &crate::card_failed(&revela_render::Error::Gpu("text of it".into())),
            &[&slow, &technical.replace("{}", "text of it")],
        );
        let without = format!(
            "{} {}",
            t("O Revela precisa de uma placa de vídeo com Vulkan e não encontrou nenhuma."),
            t("Instale o driver Vulkan da sua placa de vídeo e abra o Revela de novo."),
        );
        check(
            "no card",
            &crate::no_card_text(&revela_render::Error::NoGpu("text of it".into())),
            &[&without, &technical.replace("{}", "text of it")],
        );

        // what is chosen, with nowhere to keep it
        let config = glib::user_config_dir().join("revela");
        std::fs::create_dir_all(&config).unwrap();
        mode(&config, 0o555);
        crate::set_mode(&ui, crate::simple::Mode::Simple);
        check(
            "the mode",
            &notice(),
            &[&t("O modo escolhido não pôde ser guardado."), &denied],
        );
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        notice();
        gtk::prelude::WidgetExt::activate_action(&ui.window, "win.subject-mask", None).unwrap();
        check(
            "the choice of the subject",
            &notice(),
            &[&t("A escolha da máscara Assunto não pôde ser guardada."), &denied],
        );
        ui.library.save_roots();
        check(
            "the folders",
            &ui.library.status.text(),
            &[&t("Não foi possível guardar a lista de pastas."), &denied],
        );
        mode(&config, 0o755);

        // a mark where photos are chosen
        let not_marked = t("Não foi possível gravar a marca.");
        for name in ["cull-00.jpg", "cull-01.jpg"] {
            std::fs::write(hidden.join(name).with_extension("jpg.revela"), NEWER).unwrap();
        }
        let key = |k, m| _ = crate::on_key(&ui, k, m);
        let none = gdk::ModifierType::empty();
        crate::show_view(&ui, true);
        ui.library.selection.select_all();
        key(gdk::Key::c, none);
        wait("the picture", Duration::from_secs(60), || ui.cull.picture_ready());
        key(gdk::Key::_3, none);
        marks_known(&ui);
        shot("triagem");
        check("the Cull", &ui.cull.told(), &[&not_marked, "cull-00.jpg", newer]);
        key(gdk::Key::Escape, none);
        crate::show_view(&ui, true);
        ui.library.selection.select_all();
        key(gdk::Key::C, gdk::ModifierType::SHIFT_MASK);
        assert!(crate::in_compare(&ui));
        wait("the two pictures", Duration::from_secs(60), || {
            ui.compare.fitted_ready()
        });
        key(gdk::Key::_3, none);
        marks_known(&ui);
        check(
            "the Compare",
            &ui.compare.told(),
            &[&not_marked, "cull-00.jpg", newer],
        );
        key(gdk::Key::Escape, none);
        crate::show_view(&ui, true);
        ui.library.selection.select_all();
        crate::start_survey(&ui, ui.library.selected_items());
        settle(1000);
        key(gdk::Key::_3, none);
        marks_known(&ui);
        check(
            "the Survey",
            &ui.survey.told(),
            &[&not_marked, "cull-00.jpg", newer],
        );

        key(gdk::Key::Escape, none);

        // last, as the window goes once nothing is left unsaved: only the copy finds a place, when it is asked to close
        for name in ["cull-00.jpg", "cull-01.jpg"] {
            std::fs::remove_file(hidden.join(name).with_extension("jpg.revela")).unwrap();
        }
        crate::show_view(&ui, false);
        open(&photo);
        open(&other);
        change(0.1);
        std::fs::write(&file, "not of ours").unwrap();
        mode(&hidden, 0o555);
        change(0.6);
        ui.window.close();
        let copy = t("Os ajustes não puderam ser guardados. Uma cópia deles ficou em {path}.")
            .replace("{path}", "{}");
        wait("the copy", Duration::from_secs(20), || {
            ui.writing.get() == 0 && ui.notice.text().contains(".unread")
        });
        shot("copia");
        check("a change, in a copy", &notice(), &[&copy, not_written, &denied]);
        mode(&hidden, 0o755);

        let wrong = wrong.into_inner();
        assert!(wrong.is_empty(), "{language}:\n{}", wrong.join("\n"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// With the keys themselves: a notice that does not fit is one stop of Tab, and End shows its last line; one that fits
    /// is no stop. Not one of the flows: whoever runs this presses the keys it asks for, on a display that takes them.
    #[test]
    #[ignore = "needs a display of its own that takes keys, somebody to press them, and a GPU"]
    fn the_keys_in_the_notice() {
        let (ui, root) = window_with_the_bar("pt");
        text_at(150);
        ui.window.set_default_size(1, 1);
        settle(1500);
        let short = crate::i18n::gettext("Os ajustes não puderam ser guardados.");
        let scroll = ui.notice.ancestor(gtk::ScrolledWindow::static_type());
        let scroll = scroll.and_downcast::<gtk::ScrolledWindow>().unwrap();
        let press = |key: &str| {
            println!("PRESS {key}");
            settle(250);
        };
        let focus = || gtk::prelude::RootExt::focus(&ui.window);
        // from no focus until Tab comes back to where it was: the way round, or so many (our own design)
        let walk = || {
            gtk::prelude::RootExt::set_focus(&ui.window, None::<&gtk::Widget>);
            let mut stops: Vec<gtk::Widget> = vec![];
            for _ in 0..200 {
                press("Tab");
                let Some(now) = focus() else { continue };
                if let Some(at) = stops.iter().position(|w| *w == now) {
                    println!("PROOF round of {} after {at}", stops.len() - at);
                    return stops.split_off(at);
                }
                stops.push(now);
            }
            panic!("no way round in {} stops", stops.len());
        };
        ui.notice.set_visible(false);
        settle(500);
        let without = walk();
        crate::show_notice(&ui, &short);
        settle(1000);
        let with_short = walk();
        crate::show_notice(&ui, &format!("{short}\n").repeat(12));
        settle(1000);
        let with_long = walk();
        let is = |w: &gtk::Widget| w == scroll.upcast_ref::<gtk::Widget>();
        let at = with_long.iter().position(is);
        println!(
            "PROOF stops: {} with no notice, {} with a short one, {} with a long one, which is number {at:?}",
            without.len(),
            with_short.len(),
            with_long.len()
        );
        assert!(without == with_short, "the short one changes the way of Tab");
        assert!(with_long.len() == without.len() + 1 && at.is_some());

        scroll.vadjustment().set_value(0.0);
        gtk::prelude::RootExt::set_focus(&ui.window, None::<&gtk::Widget>);
        for _ in 0..=at.unwrap() {
            press("Tab");
        }
        assert!(focus().as_ref().is_some_and(is), "{:?}", focus());
        let place = || {
            let a = scroll.vadjustment();
            (a.value(), a.upper() - a.page_size())
        };
        let mut said = vec![("Tab", place())];
        for key in ["Down", "Page_Down", "Home", "End"] {
            press(key);
            settle(1000);
            said.push((key, place()));
        }
        println!("PROOF keys: {said:?}");
        assert!(
            focus().as_ref().is_some_and(is),
            "the keys left it for {:?}",
            focus()
        );
        assert!(said[1].1.0 > 0.0 && said[2].1.0 > said[1].1.0 && said[3].1.0 == 0.0);
        let (last, foot) = place();
        assert!(
            foot > 0.0 && last >= foot - 0.5,
            "End does not reach the last line"
        );
        let of = |w: &gtk::Widget| w.compute_bounds(&ui.window).unwrap();
        let (all, seen) = (of(ui.notice.upcast_ref()), of(scroll.upcast_ref()));
        assert!(
            all.y() + all.height() <= seen.y() + seen.height(),
            "{all:?} in {seen:?}"
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The notice about the photo is read whole in the narrowest window, over the panels; where there is room, it stays over
    /// the photo.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_notice_in_the_narrowest_window_flow() {
        let (ui, root) = window_with_the_bar("pt");
        let text = format!(
            "{}\n{}",
            crate::i18n::gettext("Os ajustes não puderam ser guardados."),
            crate::i18n::gettext(
                "Os ajustes guardados não puderam ser lidos quando a foto foi aberta. Abra a foto de novo."
            )
        );
        let of = |w: &gtk::Widget| w.compute_bounds(&ui.window).unwrap();
        let mut wrong = vec![];
        for (w, h) in [(1, 1), (1000, 700), (1400, 900)] {
            ui.window.set_default_size(w, h);
            for percent in [100, 150] {
                text_at(percent);
                crate::show_notice(&ui, &text);
                settle(1500);
                let (notice, place) = (of(ui.notice.upcast_ref()), of(ui.masks.frame.upcast_ref()));
                let view = of(&ui.views.visible_child().unwrap());
                let words = ui.notice.layout().pixel_size();
                println!(
                    "PROOF {}x{} {percent}%: notice {}x{} from {},{}; photo {}x{} from {},{}",
                    ui.window.width(),
                    ui.window.height(),
                    notice.width(),
                    notice.height(),
                    notice.x(),
                    notice.y(),
                    place.width(),
                    place.height(),
                    place.x(),
                    place.y()
                );
                // as wide as the whole of the lines, and as high
                let whole = notice.width() as i32 >= words.0 && notice.height() as i32 >= words.1;
                let inside = if w == 1 {
                    view.contains_rect(&notice)
                } else {
                    place.contains_rect(&notice)
                };
                if !whole || !inside {
                    wrong.push(format!(
                        "{w}x{h} {percent}%: {notice:?} in {view:?}, words {words:?}"
                    ));
                }
                if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                    let png = std::ffi::OsString::from(format!("{name}-{w}-{percent}.png"));
                    picture(&ui.window, &png);
                }
                ui.notice.set_visible(false);
            }
        }
        // it is announced once, whole, and not again when the window's size gives it other lines
        settle(200);
        crate::ANNOUNCED.take();
        crate::show_notice(&ui, &text);
        settle(1500);
        for (w, h) in [(1, 1), (1000, 700), (1, 1)] {
            ui.window.set_default_size(w, h);
            settle(1000);
        }
        let told: Vec<_> = crate::ANNOUNCED
            .take()
            .into_iter()
            .map(|(_, said)| said)
            .collect();
        if told != [text.clone()] {
            wrong.push(format!("announced: {told:?}"));
        }
        // the longest name a file can have, with the largest letter: what does not fit is reached by the keyboard, whose
        // End this is, and nothing of it is out of the window
        text_at(150);
        ui.window.set_default_size(1, 1);
        let refused = crate::i18n::gettext("Os ajustes de {foto} não puderam ser guardados.");
        let long = format!(
            "{}\n{text}",
            refused.replace("{foto}", &format!("{}.jpg", "a".repeat(251)))
        );
        ui.notice.set_visible(false);
        settle(200);
        crate::ANNOUNCED.take();
        crate::show_notice(&ui, &long);
        settle(1500);
        let view = of(&ui.views.visible_child().unwrap());
        let scroll = ui.notice.ancestor(gtk::ScrolledWindow::static_type());
        let scroll = scroll.and_downcast::<gtk::ScrolledWindow>();
        let seen = of(scroll.as_ref().map_or(ui.notice.upcast_ref(), |s| s.upcast_ref()));
        println!(
            "PROOF long: {seen:?} of {:?} in {view:?}",
            of(ui.notice.upcast_ref())
        );
        if !view.contains_rect(&seen) {
            wrong.push(format!("long: {seen:?} in {view:?}"));
        }
        if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
            picture(&ui.window, &std::ffi::OsString::from(format!("{name}-long.png")));
        }
        if let Some(scroll) = scroll {
            let top = of(ui.notice.upcast_ref()).y();
            if top < seen.y() || !scroll.can_focus() || !scroll.grab_focus() {
                wrong.push(format!(
                    "long: it begins at {top}, can have the focus {}",
                    scroll.can_focus()
                ));
            }
            scroll.emit_by_name::<bool>("scroll-child", &[&gtk::ScrollType::End, &false]);
            settle(1500);
            let all = of(ui.notice.upcast_ref());
            if all.y() + all.height() > seen.y() + seen.height() {
                wrong.push(format!("long: its end is not reached, {all:?} in {seen:?}"));
            }
            // one that fits begins at its first line again, and is no stop of the keyboard
            crate::show_notice(&ui, &text);
            settle(1500);
            let (all, seen) = (of(ui.notice.upcast_ref()), of(scroll.upcast_ref()));
            if !seen.contains_rect(&all) || scroll.can_focus() {
                wrong.push(format!(
                    "after it: {all:?} in {seen:?}, can have the focus {}",
                    scroll.can_focus()
                ));
            }
        }
        let told: Vec<_> = crate::ANNOUNCED
            .take()
            .into_iter()
            .map(|(_, said)| said)
            .collect();
        if told.first() != Some(&long) {
            wrong.push(format!("announced: {told:?}"));
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The copy of edits that could not be written, told over another photo with the name of theirs, once; and how high the
    /// notice is with the longest name a file can have, in the narrowest window.
    #[test]
    #[ignore = "opens windows"]
    fn the_edits_of_another_photo_flow() {
        use std::os::unix::fs::PermissionsExt;
        let (ui, root) = window_with_the_bar("pt");
        let mode = |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        let open = |name: &str| {
            crate::open_photo(&ui, root.join(name));
            wait("the opening", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(800);
        };
        let written = || wait("the edits", Duration::from_secs(20), || ui.writing.get() == 0);
        let change = |exposure| {
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            );
            crate::settle(&ui);
            written();
        };
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::show_view(&ui, false);

        // only the copy finds a place, and another photo is there when it is told
        let hidden = root.join(".revela");
        open("cull-00.jpg");
        change(0.1);
        std::fs::write(hidden.join("cull-00.jpg.revela"), "not of ours").unwrap();
        mode(&hidden, 0o555);
        change(0.6);
        open("cull-01.jpg");
        ui.window.close();
        wait("the copy", Duration::from_secs(20), || {
            ui.writing.get() == 0 && ui.notice.text().contains(".unread")
        });
        let said = ui.notice.text();
        let of_another = "Os ajustes de cull-00.jpg não puderam ser guardados. Uma cópia deles ficou em /";
        assert!(said.contains(of_another), "{said}");
        crate::say_kept(&ui);
        assert!(
            !ui.kept_text.text().contains("cull-00.jpg"),
            "twice: {}",
            ui.kept_text.text()
        );
        mode(&hidden, 0o755);

        // a name of 255 bytes, the most the file system takes, with nowhere to break the line: the file of its edits has a
        // longer one, and is refused. The notice grows upwards, and with it stays over the photo, off the bars. In the
        // narrowest window it lies over the panels, and one of such a name with the largest letter scrolls
        let long = format!("{}.jpg", "a".repeat(251));
        std::fs::copy(root.join("cull-01.jpg"), root.join(&long)).unwrap();
        ui.window.set_default_size(1000, 700);
        for percent in [100, 150] {
            text_at(percent);
            open(&long);
            change(percent as f32 / 1000.0);
            open("cull-01.jpg");
            ui.notice.set_visible(false);
            crate::write_again(&ui, None);
            written();
            settle(3000);
            let said = ui.notice.text();
            let of_another = format!("Os ajustes de {long} não puderam ser guardados.");
            assert!(said.contains(&of_another), "{said}");
            let of = |w: &gtk::Widget| w.compute_bounds(&ui.window).unwrap();
            let (notice, place) = (of(ui.notice.upcast_ref()), of(ui.masks.frame.upcast_ref()));
            assert!(
                place.contains_rect(&notice),
                "{percent}%: {notice:?} is out of the photo's place, {place:?}"
            );
            if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                picture(
                    &ui.window,
                    &std::ffi::OsString::from(format!("{name}-nome-{percent}.png")),
                );
            }
        }
        text_at(100);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The two sentences together, the card's with its reason over the folder's, with the usual text and a larger one: what
    /// is cut, or over a control, or out of the photo's place.
    fn the_card_over_the_folder(ui: &Rc<crate::Ui>, language: &str) -> Vec<String> {
        fn controls(of: &gtk::Widget, found: &mut Vec<gtk::Widget>) {
            for w in std::iter::successors(of.first_child(), |w| w.next_sibling()).filter(|w| w.is_mapped()) {
                if w.is::<gtk::Button>()
                    || w.is::<gtk::Range>()
                    || w.is::<gtk::DropDown>()
                    || w.is::<gtk::Expander>()
                {
                    found.push(w.clone());
                }
                controls(&w, found);
            }
        }
        let mut wrong = vec![];
        for percent in [100, 150] {
            text_at(percent);
            // the photo's place changes with the text, and the picture that comes would take the card's sentence away
            settle(2500);
            for (what, folder) in [
                ("ajustes", crate::edits_elsewhere()),
                ("marcas", crate::marks_elsewhere()),
            ] {
                ui.notice.set_visible(false);
                settle(300);
                let (wide, high) = (ui.window.width(), ui.window.height());
                crate::show_notice(ui, &folder);
                crate::tell_card(
                    ui,
                    &revela_render::Error::Gpu("Dimension X value 1048576 exceeds the limit of 32768".into()),
                );
                let both = ui.notice.text();
                assert_eq!(both.lines().count(), 3, "{both}");
                // laid out: a while with the same sizes, and with a deadline, for what does not fit is told below
                let sizes = || {
                    (
                        ui.notice.width(),
                        ui.notice.height(),
                        ui.notice.layout().pixel_size(),
                    )
                };
                let (start, mut last, mut since) = (Instant::now(), sizes(), Instant::now());
                while start.elapsed() < Duration::from_secs(15) {
                    settle(100);
                    if sizes() != last {
                        (last, since) = (sizes(), Instant::now());
                    }
                    let fits = last.2.0 <= last.0 && last.2.1 <= last.1;
                    if fits && since.elapsed() > Duration::from_secs(1) {
                        break;
                    }
                }
                let at = format!("{language}, {percent}%, {what}");
                assert_eq!(ui.notice.text(), both, "{at}: both are still there");
                let (of, place) = (
                    ui.notice.compute_bounds(&ui.window).unwrap(),
                    ui.masks.frame.compute_bounds(&ui.window).unwrap(),
                );
                let text = ui.notice.layout().pixel_size();
                println!(
                    "PROOF {at}: the notice {} x {}, its text {text:?}, the photo's place {} x {}",
                    of.width(),
                    of.height(),
                    place.width(),
                    place.height()
                );
                if text.0 > ui.notice.width() || text.1 > ui.notice.height() {
                    wrong.push(format!(
                        "{at}: the text is {text:?} in {} x {}",
                        ui.notice.width(),
                        ui.notice.height()
                    ));
                }
                if !place.contains_rect(&of) {
                    wrong.push(format!("{at}: {of:?} is out of the photo's place, {place:?}"));
                }
                if (ui.window.width(), ui.window.height()) != (wide, high) {
                    wrong.push(format!(
                        "{at}: the window grew to {} x {}",
                        ui.window.width(),
                        ui.window.height()
                    ));
                }
                let mut all = vec![];
                controls(ui.window.upcast_ref(), &mut all);
                assert!(all.len() > 20, "{} controls", all.len());
                for w in all.iter().filter(|w| {
                    w.compute_bounds(&ui.window)
                        .is_some_and(|b| b.intersection(&of).is_some())
                }) {
                    wrong.push(format!("{at}: over a {}, {:?}", w.type_(), w.tooltip_text()));
                }
                if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                    picture(
                        &ui.window,
                        &std::ffi::OsString::from(format!("{name}-duas-{what}-{percent}.png")),
                    );
                }
            }
        }
        text_at(100);
        ui.card_told.take();
        ui.notice.set_visible(false);
        wrong
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_reasons_flow() {
        the_reasons("pt");
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_reasons_in_english_flow() {
        the_reasons("en");
    }

    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_reasons_in_spanish_flow() {
        the_reasons("es");
    }

    /// What the line says of the marks of the photos of `folder`.
    fn kept_of(folder: &str) -> String {
        crate::i18n::gettext(
            "A pasta {pasta} não aceita gravação: as marcas das fotos dela ficam guardadas neste computador.",
        )
        .replace("{pasta}", folder)
    }

    /// The Cull over folders that take the marks and folders that refuse them, their photos one after the other by date: what
    /// is said of each is there long enough to be read, under its own name, and leaves after that.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_cull_over_mixed_folders_flow() {
        use std::os::unix::fs::PermissionsExt;
        // as with a card: with none the window says one thing more
        crate::PRETENDED.set(Some(false));
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 9);
        // one word, as long as the name of a folder can be
        let long = "Casamento_".repeat(25);
        let order = [
            "Praia", "Serra", "Praia", "Serra", "Festa", "Serra", "Serra", &long, "Serra",
        ];
        for (i, folder) in order.iter().enumerate() {
            std::fs::create_dir_all(root.join(folder).join(".revela")).unwrap();
            let photo = root.join(folder).join(format!("foto-{i}.jpg"));
            std::fs::rename(root.join(format!("cull-{i:02}.jpg")), &photo).unwrap();
            let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + 60 * i as u64);
            std::fs::File::options()
                .write(true)
                .open(&photo)
                .unwrap()
                .set_modified(at)
                .unwrap();
        }
        let locked = |folder: &str, mode| {
            [root.join(folder).join(".revela"), root.join(folder)]
                .iter()
                .for_each(|d| std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode)).unwrap())
        };
        for folder in ["Praia", "Festa", &long] {
            locked(folder, 0o555);
        }
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1024, 700);
        let key = |k: gdk::Key| _ = crate::on_key(&ui, k, gdk::ModifierType::empty());
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 9
        });
        key(gdk::Key::c);
        wait("the picture", Duration::from_secs(60), || ui.cull.picture_ready());
        let shot = |n: &str| {
            if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                wait("the picture", Duration::from_secs(60), || ui.cull.picture_ready());
                settle(300);
                picture(&ui.window, &std::ffi::OsString::from(format!("{name}-{n}.png")));
            }
        };
        let said = || {
            if ui.kept_bar.is_mapped() {
                ui.kept_text.text().to_string()
            } else {
                String::new()
            }
        };
        let wrong = RefCell::new(vec![]);
        let check = |what: &str, wanted: &str| {
            if said() != wanted {
                wrong.borrow_mut().push(format!("{what}: {:?}", said()))
            }
        };
        // the photo in front is of `folder`, and gets a mark, which goes on to the next
        let mark = |folder: &str| {
            assert!(
                ui.cull
                    .current()
                    .unwrap()
                    .path
                    .parent()
                    .unwrap()
                    .ends_with(folder),
                "{folder:?} is not in front"
            );
            key(gdk::Key::_3);
            marks_known(&ui);
        };
        mark("Praia");
        check("over a photo of a folder that takes them", &kept_of("Praia"));
        shot("uma");
        mark("Serra");
        check("after a mark that another folder takes", &kept_of("Praia"));
        mark("Praia");
        mark("Serra");
        mark("Festa");
        check(
            "two folders",
            &format!("{}\n{}", kept_of("Festa"), kept_of("Praia")),
        );
        shot("duas");
        read();
        check("read, over another folder", "");
        mark("Serra");
        mark("Serra");
        let least = ui.window.measure(gtk::Orientation::Horizontal, -1).0;
        let low = ui.window.measure(gtk::Orientation::Vertical, 1024).0;
        mark(&long);
        check("a long name", &kept_of(&long));
        shot("nome-longo");
        for scale in [1.0, 3.0] {
            gtk::Settings::default()
                .unwrap()
                .set_gtk_xft_dpi((96.0 * 1024.0 * scale) as i32);
            settle(500);
            let (wide, tall) = (
                ui.kept_bar.measure(gtk::Orientation::Horizontal, -1).0,
                ui.kept_bar.measure(gtk::Orientation::Vertical, 1024).0,
            );
            if wide > 400 || tall > 150 {
                wrong
                    .borrow_mut()
                    .push(format!("at {scale} the line needs {wide} x {tall}"));
            }
        }
        shot("nome-longo-300");
        gtk::Settings::default().unwrap().set_gtk_xft_dpi(96 * 1024);
        settle(500);
        if ui.window.measure(gtk::Orientation::Horizontal, -1).0 != least
            || ui.window.measure(gtk::Orientation::Vertical, 1024).0 > low + 150
        {
            wrong.borrow_mut().push("the line makes the window larger".into());
        }
        // the folder takes them now: what was said of it is no longer true
        key(gdk::Key::Left);
        locked(&long, 0o755);
        // the mark it had, for which nothing is written, changes nothing of where it is
        mark(&long);
        check("the same mark in a folder that takes them now", &kept_of(&long));
        key(gdk::Key::Left);
        key(gdk::Key::_4);
        marks_known(&ui);
        if said().contains(&*long) {
            wrong
                .borrow_mut()
                .push(format!("the folder takes them now: {:?}", said()));
        }
        for folder in ["Praia", "Festa"] {
            locked(folder, 0o755);
        }
        // two folders of one name are said once
        let said_of = |folder: &str| crate::MarksBelow {
            refused: vec![root.join(folder)],
            view: None,
            there: Duration::ZERO,
        };
        ui.marks_below
            .replace(vec![said_of("a/DCIM"), said_of("b"), said_of("c/DCIM")]);
        crate::say_kept(&ui);
        check(
            "two of one name",
            &format!("{}\n{}", kept_of("DCIM"), kept_of("b")),
        );
        assert!(wrong.borrow().is_empty(), "{}", wrong.borrow().join("\n"));
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Where a copy of the edits is stays in sight while it is the only place they are: with the photo open again and
    /// changed, under what the opening says, and of every photo.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_path_of_the_copy_stays_flow() {
        use std::os::unix::fs::PermissionsExt;
        let k = wanted();
        found_window!(
            k, root, _photo, ui, shot, _now, _names, _open, _maps, _export, _button
        );
        let mode =
            |dir: &Path, mode| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        let data = data_dir().join("edits");
        let open = |photo: &PathBuf| {
            crate::open_photo(&ui, photo.clone());
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get() && ui.state.borrow().photo.as_ref() == Some(photo)
            });
            settle(300);
        };
        let change = |exposure| {
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            );
            crate::settle(&ui);
            wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
            settle(300);
        };
        let copies = || -> Vec<PathBuf> {
            std::fs::read_dir(&data)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.to_string_lossy().contains(".unread"))
                .collect()
        };
        let shown = |path: &PathBuf| {
            // whole: the next copy has the same name with a number after it
            let path = format!("{}.", path.display());
            ui.notice.is_mapped() && ui.notice.text().contains(&*path)
                || ui.kept_bar.is_mapped() && ui.kept_text.text().contains(&*path)
        };
        let sentence = |path: &PathBuf| {
            crate::i18n::gettext("Os ajustes não puderam ser guardados. Uma cópia deles ficou em {path}.")
                .replace("{path}", &path.to_string_lossy())
        };
        let mut wrong = vec![];
        let mut check = |what: &str, fine: bool| {
            if !fine {
                wrong.push(format!(
                    "{what}: {:?} and {:?}",
                    ui.notice.is_visible().then(|| ui.notice.text()),
                    ui.kept_bar.is_visible().then(|| ui.kept_text.text())
                ))
            }
        };
        let made = |name: &str| {
            let photo = root.join(name).join("other-00.png");
            std::fs::create_dir_all(root.join(name).join(".revela")).unwrap();
            std::fs::copy(root.join("other-00.png"), &photo).unwrap();
            photo
        };
        // the edits are damaged with the photo open, and the folder refuses
        let breaks = |photo: &PathBuf| {
            let hidden = photo.with_file_name(".revela");
            std::fs::write(hidden.join("other-00.png.revela"), "not of ours").unwrap();
            mode(&hidden, 0o555);
        };
        let (one, two, three) = (made("um"), made("dois"), made("tres"));
        open(&one);
        change(0.1);
        breaks(&one);
        change(0.2);
        open(&two);
        change(0.1);
        breaks(&two);
        // the photo again: the copy is made, and the opening says something of its own
        open(&one);
        wait("the first copy", Duration::from_secs(20), || copies().len() == 1);
        let first = copies()[0].clone();
        check("covered by the opening", shown(&first));
        change(0.3);
        check("gone with the next change", shown(&first));
        shot("caminho-fica");
        open(&three);
        check("gone with another photo", shown(&first));
        // the edits of a third go to the data folder, which is said of them
        mode(&three.with_file_name(".revela"), 0o555);
        mode(three.parent().unwrap(), 0o555);
        change(0.1);
        check("wiped by what is said of another photo", shown(&first));
        open(&two);
        change(0.4);
        // closing tries the two again
        ui.window.close();
        wait("the copies", Duration::from_secs(20), || {
            ui.writing.get() == 0 && copies().len() >= 3
        });
        settle(500);
        check("closed with all there is to say", ui.window.is_visible());
        for path in copies().iter().filter(|p| **p != first) {
            check("not every copy is told of", shown(path));
        }
        shot("caminhos-de-duas");
        let (notice, line) = (ui.notice.text(), ui.kept_text.text());
        for path in copies() {
            // with the name of the photo or without it
            let named = crate::i18n::gettext(
                "Os ajustes de {foto} não puderam ser guardados. Uma cópia deles ficou em {path}.",
            );
            let named = crate::fill(
                &named,
                &[("{foto}", "other-00.png"), ("{path}", &path.to_string_lossy())],
            );
            let times: usize = [&*sentence(&path), &*named]
                .iter()
                .map(|s| notice.matches(s).count() + line.matches(s).count())
                .sum();
            check("said twice at once", times <= 1);
        }
        // a change on top of the edits a copy was made of: the copy does not have it
        let open_now = ui.state.borrow().file.clone().unwrap();
        let before = ui
            .copies
            .borrow()
            .iter()
            .find(|(f, _)| f.is(&open_now))
            .map(|(_, kept)| kept.clone())
            .expect("a copy of the photo that is open");
        change(0.45);
        check("a copy without the last change", !shown(&before));
        check("gone with a change of another photo", shown(&first));
        ui.window.close();
        wait("the copy with the change", Duration::from_secs(20), || {
            ui.writing.get() == 0 && ui.copies.borrow().iter().any(|(f, _)| f.is(&open_now))
        });
        settle(500);
        let of_two = ui
            .copies
            .borrow()
            .iter()
            .find(|(f, _)| f.is(&open_now))
            .map(|(_, kept)| kept.clone())
            .unwrap();
        check(
            "a copy with the change",
            std::fs::read_to_string(&of_two)
                .unwrap()
                .contains("exposure = 0.45"),
        );
        check(
            "the new copy",
            of_two != before && shown(&of_two) && !shown(&before),
        );
        let of_two = ui
            .copies
            .borrow()
            .iter()
            .find(|(f, _)| f.photo() == two)
            .map(|(_, kept)| kept.clone())
            .unwrap();
        // the photo's edits are written after all: nothing is left to say of their copy
        for photo in [&one, &two, &three] {
            mode(photo.parent().unwrap(), 0o755);
            mode(&photo.with_file_name(".revela"), 0o755);
        }
        change(0.5);
        check("still told of edits that are written", !shown(&of_two));
        check("gone with the edits of another photo", shown(&first));
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Tab and Shift+Tab go through the five filters of the Library and out of them.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_filters_with_the_tab_key_flow() {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 3);
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1134, 768);
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 3
        });
        settle(500);
        // the filter the focus is in, by its place in the bar
        let filter = || {
            let mut at = gtk::prelude::GtkWindowExt::focus(&ui.window)?;
            loop {
                if let Some(child) = at.downcast_ref::<gtk::FlowBoxChild>() {
                    return Some(child.index());
                }
                at = at.parent()?;
            }
        };
        for (way, wanted) in [
            (gtk::DirectionType::TabForward, [0, 1, 2, 3, 4]),
            (gtk::DirectionType::TabBackward, [4, 3, 2, 1, 0]),
        ] {
            gtk::prelude::GtkWindowExt::set_focus(&ui.window, gtk::Widget::NONE);
            let mut through = vec![];
            // more than there are controls: around the window and in again
            for _ in 0..60 {
                ui.window.child_focus(way);
                settle(20);
                if let Some(i) = filter() {
                    through.push(i);
                } else if through.len() >= 5 {
                    break;
                }
            }
            assert_eq!(through, wanted, "{way:?}, and out of them");
            assert_eq!(filter(), None);
        }
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Several photos marked at once in the Library, of two folders: the line counts those whose folder refused, and no others.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_marks_of_several_flow() {
        use std::os::unix::fs::PermissionsExt;
        // as with a card: with none the window says one thing more
        crate::PRETENDED.set(Some(false));
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 9);
        let other = root.join("outra");
        for folder in [&root, &other] {
            std::fs::create_dir_all(folder.join(".revela")).unwrap();
        }
        for i in 4..9 {
            std::fs::rename(
                root.join(format!("cull-{i:02}.jpg")),
                other.join(format!("cull-{i:02}.jpg")),
            )
            .unwrap();
        }
        let lock = |folder: &Path, locked: bool| {
            [folder.join(".revela"), folder.to_owned()].iter().for_each(|d| {
                std::fs::set_permissions(
                    d,
                    std::fs::Permissions::from_mode(if locked { 0o555 } else { 0o755 }),
                )
                .unwrap()
            })
        };
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1134, 768);
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 9
        });
        // so many of each folder, and a mark
        let mark = |here: usize, there: usize, key: gdk::Key| {
            let mut left = [here, there];
            let mut chosen = vec![];
            for i in 0..9 {
                ui.library.selection.select_item(i, true);
                let of = &mut left[usize::from(ui.library.selected_paths()[0].starts_with(&other))];
                if *of > 0 {
                    *of -= 1;
                    chosen.push(i);
                }
            }
            ui.library.selection.unselect_all();
            chosen
                .iter()
                .for_each(|i| _ = ui.library.selection.select_item(*i, false));
            assert_eq!(ui.library.selected_paths().len(), here + there);
            _ = crate::on_key(&ui, key, gdk::ModifierType::empty());
            marks_known(&ui);
        };
        let one = kept_of(&root.file_name().unwrap().to_string_lossy());
        let several = |n: usize| {
            crate::i18n::gettext(
                "Em {n} delas, a pasta não aceita gravação: as marcas ficam guardadas neste computador.",
            )
            .replace("{n}", &n.to_string())
        };
        let said = || {
            if ui.kept_bar.is_mapped() {
                ui.kept_text.text().to_string()
            } else {
                String::new()
            }
        };
        let shot = |n: &str| {
            if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                settle(1200);
                picture(&ui.window, &std::ffi::OsString::from(format!("{name}-{n}.png")));
            }
        };
        let mut wrong = vec![];
        let mut check = |what: &str, wanted: &str| {
            if said() != wanted {
                wrong.push(format!("{what}: {:?}", said()))
            }
        };
        let new = || {
            ui.marks_told.take();
            ui.marks_below.take();
        };
        mark(4, 5, gdk::Key::_1);
        check("the folders take them", "");
        lock(&root, true);
        mark(1, 3, gdk::Key::_2);
        check("one refused, of four", &one);
        new();
        mark(3, 4, gdk::Key::_3);
        check("three refused, of seven", &several(3));
        shot("algumas");
        mark(2, 1, gdk::Key::_4);
        check("the count of the last mark", &several(2));
        new();
        lock(&other, true);
        mark(4, 5, gdk::Key::_5);
        check("all refused, in two folders", &several(9));
        shot("todas");
        mark(1, 0, gdk::Key::_4);
        check("the marks given last", &one);
        mark(2, 2, gdk::Key::_1);
        check("both folders again", &several(4));
        read();
        mark(2, 2, gdk::Key::_3);
        check("said again of folders told of", "");
        mark(0, 2, gdk::Key::_2);
        check("said again of one of them", "");
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        close(&ui);
        lock(&root, false);
        lock(&other, false);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Edits that could not be written are not written again over newer ones: a change made before the disk answered, a
    /// paste, or what another window did.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_edits_written_in_order_flow() {
        use std::os::unix::fs::PermissionsExt;
        // as with a card: with none the window says one thing more
        crate::PRETENDED.set(Some(false));
        let k = wanted();
        found_window!(
            k, root, photo, ui, _shot, _now, _names, _open, _maps, _export, _button
        );
        let app = gtk::prelude::GtkWindowExt::application(&ui.window).unwrap();
        let window = || {
            let ui = crate::build(&app);
            crate::open_photo(&ui, photo.clone());
            wait("the photo", Duration::from_secs(120), || {
                ui.arrived.get() == ui.opening.get()
            });
            ui
        };
        let on_disk = || {
            EditsFile::new(&photo, &data_dir())
                .load()
                .unwrap()
                .unwrap_or_default()
                .exposure
        };
        let bright = |exposure| revela_ajustes::Edits {
            exposure,
            ..Default::default()
        };
        let change = |ui: &Rc<crate::Ui>, exposure| {
            crate::changed(ui, bright(exposure));
            crate::settle(ui);
        };
        let not_saved = crate::i18n::gettext("Os ajustes não puderam ser guardados.");
        let failed = |ui: &crate::Ui| ui.notice.is_visible() && ui.notice.text().starts_with(&not_saved);
        let copies = || {
            std::fs::read_dir(root.join(".revela"))
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().contains(".unread"))
                .count()
        };
        let data = data_dir().join("edits");
        std::fs::create_dir_all(&data).unwrap();
        let mode =
            |dir: &Path, mode| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        mode(&data, 0o555);
        // each write waits until it is let go
        let hold = || revela_ajustes::slow_disk::set(&root, Duration::from_secs(3600));
        let free = || revela_ajustes::slow_disk::set(&root, Duration::ZERO);
        let let_go = || revela_ajustes::slow_disk::let_go(&root);
        // a change whose write is going on, and fails when it is let go
        let fails = |ui: &Rc<crate::Ui>, exposure| {
            hold();
            let before = revela_ajustes::slow_disk::writes(&root);
            change(ui, exposure);
            wait("the write", Duration::from_secs(20), || {
                revela_ajustes::slow_disk::writes(&root) > before
            });
            std::fs::remove_file(root.join(".revela/scene-00.png.revela.tmp")).unwrap();
        };
        let gone = |ui: &crate::Ui| {
            wait("the end of the window", Duration::from_secs(20), || {
                !ui.window.is_visible() && crate::CLOSING.load(Ordering::Relaxed) == 0
            })
        };

        // closed when the first was said to have failed and the second is on its way
        fails(&ui, 0.4);
        change(&ui, 0.5);
        let_go();
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        assert_eq!(ui.writing.get(), 1);
        ui.window.close();
        free();
        gone(&ui);
        assert_eq!((on_disk(), copies()), (0.5, 0), "the last change");

        // closing was asked for before the first failed: the second is kept, and the window goes by itself
        let ui = window();
        fails(&ui, 0.6);
        change(&ui, 0.7);
        ui.window.close();
        let_go();
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        assert!(ui.window.is_visible());
        free();
        gone(&ui);
        assert_eq!((on_disk(), copies()), (0.7, 0));

        // but not in the middle of a drag
        let ui = window();
        fails(&ui, 0.6);
        change(&ui, 0.7);
        ui.window.close();
        let_go();
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        crate::changed(&ui, bright(0.71));
        free();
        wait("the write", Duration::from_secs(20), || {
            crate::changed(&ui, bright(0.72));
            ui.writing.get() == 0
        });
        settle(100);
        assert!(ui.window.is_visible(), "a slider is being dragged");
        close(&ui);
        assert_eq!((on_disk(), copies()), (0.72, 0));

        // the photo opened again while nothing can be written, and changed: that is what was on the screen
        for (last, answered) in [(0.6, false), (0.65, true)] {
            let ui = window();
            mode(&root.join(".revela"), 0o555);
            change(&ui, 0.4);
            wait("the notice", Duration::from_secs(20), || failed(&ui));
            for name in ["other-00.png", "scene-00.png"] {
                crate::open_photo(&ui, root.join(name));
                wait("the photo", Duration::from_secs(120), || {
                    ui.arrived.get() == ui.opening.get()
                });
            }
            crate::changed(&ui, bright(last));
            if answered {
                crate::settle(&ui);
                wait("the answer", Duration::from_secs(20), || ui.writing.get() == 0);
            }
            ui.window.close();
            wait("the writes", Duration::from_secs(20), || ui.writing.get() == 0);
            assert!(ui.window.is_visible() && failed(&ui));
            mode(&root.join(".revela"), 0o755);
            close(&ui);
            assert_eq!(
                (on_disk(), copies()),
                (last, 0),
                "the change after it was opened again"
            );
        }

        // the same, and changed only while closing tries the earlier ones again, which fails after that
        let ui = window();
        mode(&root.join(".revela"), 0o555);
        change(&ui, 0.4);
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        for name in ["other-00.png", "scene-00.png"] {
            crate::open_photo(&ui, root.join(name));
            wait("the photo", Duration::from_secs(120), || {
                ui.arrived.get() == ui.opening.get()
            });
        }
        mode(&root.join(".revela"), 0o755);
        hold();
        let before = revela_ajustes::slow_disk::writes(&root);
        ui.window.close();
        wait("the write", Duration::from_secs(20), || {
            revela_ajustes::slow_disk::writes(&root) > before
        });
        std::fs::remove_file(root.join(".revela/scene-00.png.revela.tmp")).unwrap();
        mode(&root.join(".revela"), 0o555);
        change(&ui, 0.6);
        free();
        wait("the answers", Duration::from_secs(20), || ui.writing.get() == 0);
        assert!(ui.window.is_visible() && failed(&ui));
        mode(&root.join(".revela"), 0o755);
        close(&ui);
        assert_eq!(
            (on_disk(), copies()),
            (0.6, 0),
            "the change made while the earlier ones were tried"
        );

        // a paste before the failure is known
        let ui = window();
        fails(&ui, 0.8);
        free();
        paste_batch(
            &ui,
            std::slice::from_ref(&photo),
            &bright(0.1),
            &[revela_ajustes::Section::Light],
        );
        wait("the answer", Duration::from_secs(20), || ui.writing.get() == 0);
        close(&ui);
        assert_eq!((on_disk(), copies()), (0.1, 0), "the paste");

        // a paste over those of a photo left meanwhile, once the disk takes them: over them, and not in their place
        let ui = window();
        let warm = revela_ajustes::Edits {
            temperature: 0.3,
            ..bright(0.2)
        };
        mode(&root.join(".revela"), 0o555);
        crate::changed(&ui, warm.clone());
        crate::settle(&ui);
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        crate::open_photo(&ui, root.join("other-00.png"));
        wait("the other photo", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        mode(&root.join(".revela"), 0o755);
        paste_batch(
            &ui,
            std::slice::from_ref(&photo),
            &bright(0.1),
            &[revela_ajustes::Section::Light],
        );
        close(&ui);
        assert_eq!(
            (EditsFile::new(&photo, &data_dir()).load().unwrap(), copies()),
            (
                Some(revela_ajustes::Edits {
                    exposure: 0.1,
                    ..warm
                }),
                0
            ),
            "the paste over those of a photo left"
        );

        // what another window did later stays, and these have a copy: closing, the window stays once to say it; opening the
        // photo again in it, it is said there
        let sentence = "Esta foto foi mudada em outro lugar, e aquela mudança ficou. Os ajustes desta janela foram guardados no mesmo lugar, com .unread no nome.";
        let sentence = crate::i18n::gettext(sentence) + "\nscene-00.png";
        let says = |ui: &crate::Ui, text: &str| ui.kept_bar.is_mapped() && ui.kept_text.text() == text;
        let shot = |ui: &crate::Ui, n: &str| {
            if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                settle(1500);
                picture(&ui.window, &std::ffi::OsString::from(format!("{name}-{n}.png")));
            }
        };
        let forget_copies = || {
            std::fs::read_dir(root.join(".revela"))
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().contains(".unread"))
                .for_each(|e| std::fs::remove_file(e.path()).unwrap())
        };
        let other = EditsFile::new(&photo, &data_dir());
        let changed_there = |exposure| {
            other.load().unwrap();
            other.save(&bright(exposure)).unwrap();
        };
        for (theirs, again) in [(0.9, false), (0.9, true), (0.0, false)] {
            let ui = window();
            fails(&ui, 0.2);
            free();
            wait("the notice", Duration::from_secs(20), || failed(&ui));
            changed_there(theirs);
            if again {
                crate::open_photo(&ui, photo.clone());
                wait("the photo", Duration::from_secs(120), || {
                    ui.arrived.get() == ui.opening.get()
                });
                assert_eq!(ui.state.borrow().history.current().exposure, theirs);
            } else {
                ui.window.close();
            }
            wait("the sentence", Duration::from_secs(20), || says(&ui, &sentence));
            settle(500);
            assert!(ui.window.is_visible(), "until it is read");
            if theirs == 0.9 && !again {
                shot(&ui, "fechar");
            }
            let mut left = theirs;
            if again {
                // what is changed now goes on from the other's work, and these are in the copy only
                left = 0.7;
                change(&ui, left);
                wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
                assert!(says(&ui, &sentence), "still true, and maybe not read");
            }
            close(&ui);
            assert_eq!((on_disk(), copies()), (left, 1), "the other window");
            forget_copies();
            changed_there(0.3);
        }

        // of a photo left meanwhile, with those of the one on the screen written after it: both said, and it does not go
        let ui = window();
        fails(&ui, 0.2);
        free();
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        changed_there(0.9);
        crate::open_photo(&ui, root.join("other-00.png"));
        wait("the other photo", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        mode(&root.join(".revela"), 0o555);
        change(&ui, 0.4);
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        mode(&root.join(".revela"), 0o755);
        ui.window.close();
        wait("the answers", Duration::from_secs(20), || ui.writing.get() == 0);
        settle(500);
        assert!(
            ui.window.is_visible() && says(&ui, &sentence),
            "{}",
            ui.kept_text.text()
        );
        shot(&ui, "outra-foto");
        close(&ui);
        assert_eq!((on_disk(), copies()), (0.9, 1));
        assert_eq!(
            EditsFile::new(&root.join("other-00.png"), &data_dir())
                .load()
                .unwrap(),
            Some(bright(0.4))
        );
        forget_copies();

        // asked to close, it stayed; a paste is a change, and it does not close by itself after it
        let ui = window();
        mode(&root.join(".revela"), 0o555);
        change(&ui, 0.2);
        ui.window.close();
        wait("the answer", Duration::from_secs(20), || ui.writing.get() == 0);
        assert!(ui.window.is_visible() && failed(&ui));
        crate::show_view(&ui, true);
        mode(&root.join(".revela"), 0o755);
        paste_batch(
            &ui,
            std::slice::from_ref(&photo),
            &bright(0.1),
            &[revela_ajustes::Section::Light],
        );
        wait("the answer", Duration::from_secs(20), || ui.writing.get() == 0);
        settle(500);
        assert!(
            ui.window.is_visible() && ui.bar.is_visible(),
            "its Desfazer is there"
        );
        close(&ui);
        assert_eq!((on_disk(), copies()), (0.1, 0));

        // a paste into the photo on the screen is a change like another: over what is on the screen, and theirs has a copy
        let ui = window();
        fails(&ui, 0.2);
        free();
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        changed_there(0.9);
        crate::show_view(&ui, true);
        paste_batch(
            &ui,
            std::slice::from_ref(&photo),
            &bright(0.1),
            &[revela_ajustes::Section::Light],
        );
        wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
        close(&ui);
        assert_eq!((on_disk(), copies()), (0.1, 2), "theirs, and the ones of before");
        forget_copies();

        // a paste in the Library, into a photo left meanwhile, tries them again and finds that they lost: it is said there,
        // and in the other views, over whatever is opened or ends meanwhile, until it is closed
        let ui = window();
        fails(&ui, 0.2);
        free();
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        changed_there(0.9);
        crate::open_photo(&ui, root.join("other-00.png"));
        wait("the other photo", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        crate::show_view(&ui, true);
        paste_batch(
            &ui,
            std::slice::from_ref(&photo),
            &bright(0.1),
            &[revela_ajustes::Section::Light],
        );
        wait("the sentence", Duration::from_secs(20), || says(&ui, &sentence));
        shot(&ui, "biblioteca");
        crate::open_photo(&ui, root.join("other-00.png"));
        wait("the other photo", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        crate::show_view(&ui, false);
        crate::tell_export(&ui, "Exportada: a.jpg");
        settle(200);
        assert!(says(&ui, &sentence) && ui.notice.text() == "Exportada: a.jpg");
        shot(&ui, "exportada");
        button_with_tip(ui.kept_bar.upcast_ref(), &crate::i18n::gettext("Fechar")).emit_clicked();
        assert!(!ui.kept_bar.is_visible() && ui.overtaken.borrow().is_empty());
        close(&ui);
        assert_eq!((on_disk(), copies()), (0.1, 1), "the paste over the other's");
        forget_copies();

        // changed again in the window that stayed, these are what is there: that they lost is no longer said
        let ui = window();
        fails(&ui, 0.2);
        free();
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        changed_there(0.9);
        ui.window.close();
        wait("the sentence", Duration::from_secs(20), || says(&ui, &sentence));
        change(&ui, 0.5);
        wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
        assert!(
            ui.window.is_visible() && !ui.kept_bar.is_visible(),
            "{}",
            ui.kept_text.text()
        );
        close(&ui);
        assert_eq!((on_disk(), copies()), (0.5, 2), "theirs, and the ones of before");
        forget_copies();

        // nor when all of it is undone, which leaves no file
        let ui = window();
        fails(&ui, 0.2);
        free();
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        changed_there(0.9);
        ui.window.close();
        wait("the sentence", Duration::from_secs(20), || says(&ui, &sentence));
        change(&ui, 0.0);
        wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
        assert!(
            ui.window.is_visible() && !ui.kept_bar.is_visible(),
            "{}",
            ui.kept_text.text()
        );
        // of many photos it is said once, with the names of the first
        let names: Vec<_> = (0..12)
            .map(|n| {
                root.join(format!(
                    "{}-{n:02}.png",
                    "a-photo-with-a-rather-long-name".repeat(3)
                ))
            })
            .collect();
        for n in [2, 12] {
            ui.overtaken.replace(
                names[..n]
                    .iter()
                    .map(|p| EditsFile::new(p, &data_dir()))
                    .collect(),
            );
            crate::say_kept(&ui);
            let said = ui.kept_text.text();
            assert_eq!(
                (
                    said.lines().count(),
                    said.matches(".png").count(),
                    said.contains('9')
                ),
                (2, n.min(3), n == 12),
                "{said}"
            );
            settle(300);
            assert!(ui.kept_bar.height() < 120, "{} high", ui.kept_bar.height());
            shot(&ui, &format!("de-{n}"));
        }
        close(&ui);
        forget_copies();

        // that time counts with those it stayed because they could not be written: the third request is the last
        let ui = window();
        mode(&root.join(".revela"), 0o555);
        change(&ui, 0.2);
        for _ in 0..2 {
            ui.window.close();
            wait("the answer", Duration::from_secs(20), || ui.writing.get() == 0);
            settle(100);
            assert!(ui.window.is_visible() && failed(&ui));
        }
        mode(&root.join(".revela"), 0o755);
        changed_there(0.8);
        close(&ui);
        assert_eq!((on_disk(), copies()), (0.8, 1), "with nobody told, but in a copy");
        mode(&data, 0o755);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A write that fails, or is late, while an export goes on and the question before closing is there.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_question_and_the_disk_flow() {
        const SLOW: Duration = Duration::from_secs(3);
        let k = wanted();
        found_window!(
            k, root, photo, ui, _shot, _now, _names, _open, _maps, _export, _button
        );
        let app = gtk::prelude::GtkWindowExt::application(&ui.window).unwrap();
        let edits = root.join(".revela/scene-00.png.revela");
        let refuse = || {
            let _ = std::fs::remove_file(&edits);
            std::fs::create_dir_all(edits.join("x")).unwrap();
        };
        let accept = || std::fs::remove_dir_all(&edits).unwrap();
        // with the name of the photo or without it
        let failed = |ui: &crate::Ui| {
            let said = ui.notice.text();
            ui.notice.is_visible()
                && said.starts_with("Os ajustes ")
                && said.contains("não puderam ser guardados.")
        };
        let change = |exposure| {
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            );
            crate::settle(&ui);
        };
        let question = || ui.asking.borrow().clone();
        let press = |label: &str| {
            button_named(question().expect("the question").upcast_ref(), label)
                .expect(label)
                .emit_clicked()
        };
        // an export that ends when this proof says so
        let export = || {
            let (go, wait) = std::sync::mpsc::channel::<()>();
            ui.state.borrow().worker.thumbnails(
                Default::default(),
                vec![],
                1,
                Box::new(move |_| {
                    let _ = wait.recv();
                }),
            );
            settle(200);
            crate::export_to(
                &ui,
                &on_screen(&ui),
                root.join("one.png"),
                crate::export::Format::Png { sixteen: true },
                None,
                false,
                None,
            );
            go
        };
        let ended = || {
            wait("the end of the export", Duration::from_secs(120), || {
                ui.exporting.borrow().is_empty()
            })
        };

        // it fails behind the question: answered, it is written again, and the window stays with that said
        refuse();
        let go = export();
        ui.window.close();
        change(0.4);
        wait("the notice", Duration::from_secs(20), || failed(&ui));
        press("Continuar exportando e fechar");
        settle(1000);
        assert!(ui.window.is_visible() && question().is_none() && failed(&ui));
        // and the end of the export is said under it
        drop(go);
        ended();
        settle(200);
        assert!(
            failed(&ui) && ui.notice.text().ends_with("\nExportada: one.png"),
            "{}",
            ui.notice.text()
        );
        // the export cancelled is no failure
        let go = export();
        assert!(failed(&ui), "still so, while it exports");
        ui.window.close();
        press("Cancelar a exportação e fechar");
        settle(1000);
        drop(go);
        ended();
        settle(200);
        assert!(
            ui.window.is_visible()
                && failed(&ui)
                && ui.notice.text().ends_with("\nExportação cancelada")
                && !ui.notice.text().contains("não pôde ser exportada"),
            "{}",
            ui.notice.text()
        );
        accept();

        // the write is on its way when it is answered: the question goes at once, and nothing covers what comes
        revela_ajustes::slow_disk::set(&root, SLOW);
        let shown = |title: &str| {
            gtk::Window::list_toplevels()
                .iter()
                .filter_map(|w| w.downcast_ref::<gtk::Window>())
                .any(|w| w.is_visible() && w.title().as_deref() == Some(title))
        };
        const QUESTION: &str = "Há uma exportação em andamento";
        let go = export();
        change(0.5);
        ui.window.close();
        assert!(shown(QUESTION));
        press("Continuar exportando e fechar");
        settle(200);
        assert!(
            ui.window.is_visible() && !shown(QUESTION),
            "the question was answered"
        );
        drop(go);
        wait("the window gone", Duration::from_secs(30), || {
            !ui.window.is_visible()
        });
        wait("the end", Duration::from_secs(60), || {
            crate::CLOSING.load(Ordering::Relaxed) == 0 && ui.exporting.borrow().is_empty()
        });

        // an export started after closing was asked for: gone back from, the window is no longer about to close
        let ui = crate::build(&app);
        crate::open_photo(&ui, photo.clone());
        wait("the photo", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        let change = |exposure| {
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            );
            crate::settle(&ui);
        };
        change(0.6);
        ui.window.close();
        assert!(ui.window.is_visible() && ui.asking.borrow().is_none());
        let (go, held) = std::sync::mpsc::channel::<()>();
        ui.state.borrow().worker.thumbnails(
            Default::default(),
            vec![],
            1,
            Box::new(move |_| {
                let _ = held.recv();
            }),
        );
        settle(200);
        crate::export_to(
            &ui,
            &on_screen(&ui),
            root.join("two.png"),
            crate::export::Format::Png { sixteen: true },
            None,
            false,
            None,
        );
        wait("the question", Duration::from_secs(20), || {
            ui.asking.borrow().is_some()
        });
        let w = ui.asking.borrow().clone().unwrap();
        button_named(w.upcast_ref(), "Voltar").unwrap().emit_clicked();
        drop(go);
        wait("the end of the export", Duration::from_secs(120), || {
            ui.exporting.borrow().is_empty()
        });
        change(0.7);
        wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
        settle(300);
        assert!(ui.window.is_visible(), "it was gone back from");
        revela_ajustes::slow_disk::set(&root, Duration::ZERO);
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Vulkan by the processor is said in the line under the views: told once, there over the Library and over a photo, and
    /// gone when the person closes it.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_line_of_the_processor_flow() {
        let (ui, root) = window_with_the_bar("pt");
        println!(
            "PROOF drawn by the processor: {}",
            ui.state.borrow().worker.by_processor()
        );
        let line = &crate::i18n::gettext(
            "O Revela não encontrou uma placa de vídeo com Vulkan. Ele está usando o processador e pode ficar lento.",
        );
        if !ui.state.borrow().worker.by_processor() {
            assert!(!ui.kept_bar.is_visible(), "nothing is said with a card");
            crate::ANNOUNCED.take();
            ui.slow.replace(Some(crate::by_processor()));
            crate::say_kept(&ui);
        }
        settle(400);
        let told = || {
            let all =
                crate::ANNOUNCED.with_borrow(|all| all.iter().filter(|(_, t)| t.contains(line)).count());
            (ui.kept_bar.is_mapped() && ui.kept_text.text() == *line, all)
        };
        crate::show_view(&ui, true);
        settle(300);
        assert!(ui.library.root.is_mapped());
        assert_eq!(told(), (true, 1), "in the Library");
        // whole at every width the window goes to, with the text of the desktop larger too
        let whole = |place: &str| {
            for percent in [100, 150] {
                text_at(percent);
                ui.window.set_size_request(-1, -1);
                let least = ui.window.measure(gtk::Orientation::Horizontal, -1).0;
                for (name, wide) in [("estreita", least), ("comum", 1400)] {
                    window_wide(&ui, wide);
                    let (text, bar) = (&ui.kept_text, &ui.kept_bar);
                    let needs = text.measure(gtk::Orientation::Vertical, text.width()).1;
                    println!(
                        "PROOF {place} {percent}% window {} line {} high, needs {needs}, {} lines",
                        ui.window.width(),
                        bar.height(),
                        text.layout().line_count()
                    );
                    assert!(!text.layout().is_ellipsized() && text.height() >= needs);
                    assert!(text.parent().unwrap().height() >= needs, "seen without scrolling");
                    if let Some(to) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
                        let mut to = to;
                        to.push(format!("-{place}-{name}-{percent}.png"));
                        picture(&ui.window, &to);
                    }
                }
            }
            text_at(100);
        };
        whole("biblioteca");
        crate::open_photo(&ui, root.join("cull-00.jpg"));
        wait("the photo", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        settle(500);
        assert_eq!(told(), (true, 1), "over the photo, and not told again");
        whole("foto");
        button_with_tip(ui.kept_bar.upcast_ref(), &crate::i18n::gettext("Fechar")).emit_clicked();
        settle(300);
        crate::show_view(&ui, true);
        settle(300);
        assert_eq!(told(), (false, 1), "closed, it does not come back");
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Edits done here on a card that was locked, and then changed in the card by another computer: the photo opens with
    /// those and says that the ones here are still here, until its edits are changed.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_edits_changed_elsewhere_flow() {
        use std::os::unix::fs::PermissionsExt;
        // in the language of whoever runs it
        let (ui, root) = window_with_the_bar("pt");
        // the width it opens in
        window_wide(&ui, 1400);
        let mode = |mode| std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        let photo = root.join("cull-00.jpg");
        let edits = |exposure: f32| revela_ajustes::Edits {
            exposure,
            ..Default::default()
        };
        mode(0o555);
        EditsFile::new(&photo, &data_dir()).save(&edits(1.0)).unwrap();
        mode(0o755);
        let there = EditsFile::new(&photo, &root.join("other-computer"));
        there.save(&edits(-0.5)).unwrap();
        let open = |name: &str| {
            crate::open_photo(&ui, root.join(name));
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(800);
        };
        let says = |text: &str| ui.notice.is_visible() && ui.notice.text() == crate::i18n::gettext(text);
        let changed = "Os ajustes desta foto foram mudados em outro lugar, e são esses que aparecem. Os que estavam guardados neste computador continuam nele.";
        open("cull-00.jpg");
        if let Some(name) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
            picture(&ui.window, &name);
        }
        assert!(says(changed), "{:?}", ui.notice.text());
        fits(&ui);
        assert_eq!(ui.state.borrow().history.current().exposure, -0.5);
        open("cull-01.jpg");
        assert!(!ui.notice.is_visible(), "{:?}", ui.notice.text());
        open("cull-00.jpg");
        assert!(
            says(changed),
            "said again while nothing was changed: {:?}",
            ui.notice.text()
        );
        crate::changed(&ui, edits(0.2));
        crate::settle(&ui);
        open("cull-01.jpg");
        open("cull-00.jpg");
        assert!(
            !ui.notice.is_visible(),
            "said, and gone on from: {:?}",
            ui.notice.text()
        );
        super::probe::close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A photo on a card that was locked, changed by another program after its edits were kept here: it opens without them
    /// and says so, until it has edits of its own.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_edits_of_another_version_flow() {
        use std::os::unix::fs::PermissionsExt;
        // in the language of whoever runs it
        let (ui, root) = window_with_the_bar("pt");
        // the width it opens in
        window_wide(&ui, 1400);
        let mode = |mode| std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
        let (photo, other) = (root.join("cull-00.jpg"), root.join("cull-01.jpg"));
        let edits = |exposure: f32| revela_ajustes::Edits {
            exposure,
            ..Default::default()
        };
        mode(0o555);
        EditsFile::new(&photo, &data_dir()).save(&edits(1.0)).unwrap();
        mode(0o755);
        let as_it_was = std::fs::read(&photo).unwrap();
        std::fs::write(
            &photo,
            [&*as_it_was, b"a word that another program wrote"].concat(),
        )
        .unwrap();
        let open = |photo: &Path| {
            crate::open_photo(&ui, photo.into());
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(800);
        };
        let others = crate::i18n::gettext(
            "Os ajustes guardados neste computador são de outra versão desta foto, ou de outra foto com o mesmo nome, e por isso não aparecem.",
        );
        let says = || ui.notice.is_visible() && ui.notice.text() == others;
        open(&photo);
        fits(&ui);
        if let Some(name) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
            picture(&ui.window, &name);
        }
        assert!(says(), "{:?}", ui.notice.text());
        assert_eq!(ui.state.borrow().history.current().exposure, 0.0);
        open(&other);
        assert!(!ui.notice.is_visible(), "{:?}", ui.notice.text());
        open(&photo);
        assert!(says(), "said again while it has none: {:?}", ui.notice.text());
        crate::changed(&ui, edits(0.2));
        crate::settle(&ui);
        open(&other);
        open(&photo);
        assert!(
            !ui.notice.is_visible(),
            "said, and gone on from: {:?}",
            ui.notice.text()
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A mask looked for after another card took the place of the photo's: what is found stays with the photo in the window,
    /// and nothing of it goes to the other card.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_search_after_the_swap_flow() {
        let k = wanted();
        found_window!(
            k, root, photo, ui, _shot, _now, names, _open, _maps, _export, button
        );
        let away = root.with_file_name("the other card");
        std::fs::create_dir(&away).unwrap();
        std::fs::copy(root.join("other-00.png"), away.join("scene-00.png")).unwrap();
        std::fs::rename(&root, root.with_file_name("in the hand")).unwrap();
        std::fs::rename(&away, &root).unwrap();
        EditsFile::new(&photo, &data_dir()).mark(|m| m.stars = 2).unwrap();
        let there = || {
            let mut all: Vec<_> = std::fs::read_dir(root.join(".revela"))
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            all.sort();
            all
        };
        let (theirs, before) = (
            there(),
            std::fs::read(root.join(".revela/scene-00.png.revela")).unwrap(),
        );
        button.emit_clicked();
        wait("the mask", Duration::from_secs(120), || {
            ui.masks.finding.get().is_none()
        });
        crate::settle(&ui);
        wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
        settle(500);
        assert_eq!(
            names(),
            [crate::i18n::gettext(k.name)],
            "{}",
            ui.masks.status_text.text()
        );
        assert_eq!(ui.state.borrow().maps.len(), 1, "and it is drawn");
        assert_eq!(there(), theirs, "a file of ours beside the other photo");
        assert_eq!(
            std::fs::read(root.join(".revela/scene-00.png.revela")).unwrap(),
            before
        );
        // in this computer, by the edits kept for the photo
        let kept = std::fs::read_dir(data_dir().join("edits"))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().to_string_lossy().ends_with(".map"))
            .count();
        assert_eq!(kept, 1, "the map is not kept");
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Another photo takes the place of the open one, as when a card is changed for another: what is changed in the window
    /// goes to a copy in this computer, and the window says so, over the photo that it goes on showing.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_photo_swapped_while_open_flow() {
        // in the language of whoever runs it
        let (ui, root) = window_with_the_bar("pt");
        // the width it opens in
        window_wide(&ui, 1400);
        let (photo, other) = (root.join("cull-00.jpg"), root.join("cull-01.jpg"));
        let edits = |exposure: f32| revela_ajustes::Edits {
            exposure,
            ..Default::default()
        };
        let theirs = root.join(".revela/cull-00.jpg.revela");
        let second = std::fs::read(&other).unwrap();
        // the other card, with a photo of that name in a folder of the same name
        let away = root.with_file_name("the other card");
        std::fs::create_dir(&away).unwrap();
        std::fs::write(away.join("cull-00.jpg"), &second).unwrap();
        let swap = || {
            let hand = root.with_file_name("in the hand");
            for (from, to) in [(&root, &hand), (&away, &root), (&hand, &away)] {
                std::fs::rename(from, to).unwrap();
            }
        };
        swap();
        EditsFile::new(&photo, &data_dir()).save(&edits(-0.5)).unwrap();
        let before = std::fs::read(&theirs).unwrap();
        swap();
        let open = |photo: &Path| {
            crate::open_photo(&ui, photo.into());
            wait("the photo", Duration::from_secs(60), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(800);
        };
        let change = |exposure: f32| {
            crate::changed(&ui, edits(exposure));
            crate::settle(&ui);
            wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
            settle(500);
        };
        open(&photo);
        // with no card the line under the views says so, which is not what is looked at here
        ui.slow.take();
        crate::say_kept(&ui);
        change(0.1);
        assert!(!ui.notice.is_visible(), "{:?}", ui.notice.text());
        swap();
        change(0.6);
        let kept = std::fs::read_dir(data_dir().join("edits"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(kept.len(), 1, "{kept:?}");
        let said = crate::i18n::gettext("O arquivo desta foto foi trocado por outro enquanto ela estava aberta. Os ajustes não foram gravados junto dele: uma cópia deles ficou em {caminho}.")
            .replace("{caminho}", &kept[0].to_string_lossy());
        let says = || ui.notice.is_visible() && ui.notice.text() == said;
        assert!(says(), "{:?}", ui.notice.text());
        fits(&ui);
        if let Some(name) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
            picture(&ui.window, &name);
        }
        assert_eq!(
            ui.state.borrow().history.current().exposure,
            0.6,
            "the window goes on with what it had"
        );
        assert!(!ui.kept_bar.is_visible(), "said once: {:?}", ui.kept_text.text());
        change(0.7);
        assert!(says(), "and still so: {:?}", ui.notice.text());
        assert_eq!(
            std::fs::read(&theirs).unwrap(),
            before,
            "the other photo's are as they were"
        );
        assert_eq!(
            std::fs::read_dir(root.join(".revela")).unwrap().count(),
            1,
            "with nothing new beside them"
        );
        // a star is kept with them, and shown
        let stars = |n| crate::mark_open(&ui, &(Arc::new(move |m: &mut Marks| m.stars = n) as Change));
        ui.notice.set_visible(false);
        stars(4);
        wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
        settle(300);
        assert!(says(), "of the star: {:?}", ui.notice.text());
        // a map found goes with them
        let file = ui.state.borrow().file.clone().unwrap();
        let id = file.save_map(b"a map").unwrap();
        assert_eq!(
            std::fs::read_dir(root.join(".revela")).unwrap().count(),
            1,
            "the map {id} is not beside the other photo"
        );
        // read again as after a paste, they are its own
        assert_eq!(file.load().unwrap(), Some(edits(0.7)));
        // the photo is back, and a star alone puts all of it beside the photo
        swap();
        stars(5);
        wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
        settle(300);
        assert!(!kept[0].exists());
        assert!(
            !ui.notice.is_visible(),
            "of a copy that is gone: {:?}",
            ui.notice.text()
        );
        assert!(ui.copies.borrow().is_empty() && ui.swapped.borrow().is_none());
        change(0.8);
        assert!(!ui.notice.is_visible(), "{:?}", ui.notice.text());
        assert_eq!(
            EditsFile::new(&photo, &data_dir()).load().unwrap(),
            Some(edits(0.8))
        );
        assert_eq!(EditsFile::new(&photo, &data_dir()).load_marks().unwrap().stars, 5);
        assert!(!kept[0].exists());
        // the one that is there now is opened by the same path, with a change on its way: what is said is of the one that left
        swap();
        crate::changed(&ui, edits(0.85));
        open(&photo);
        wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
        assert_eq!(
            ui.state.borrow().history.current().exposure,
            -0.5,
            "the other photo's"
        );
        assert!(
            ui.notice.is_visible()
                && ui.notice.text()
                    == crate::i18n::gettext(
                        "Os ajustes de {foto} não puderam ser guardados. Uma cópia deles ficou em {path}."
                    )
                    .replace("{foto}", "cull-00.jpg")
                    .replace("{path}", &kept[0].to_string_lossy()),
            "{:?}",
            ui.notice.text()
        );
        swap();
        open(&photo);
        assert_eq!(
            ui.state.borrow().history.current().exposure,
            0.85,
            "they came back with it"
        );
        // swapped again, and the window asked to close with a change on its way: it stays once to say it
        swap();
        crate::changed(&ui, edits(0.9));
        ui.window.close();
        wait("the write", Duration::from_secs(20), || ui.writing.get() == 0);
        settle(500);
        assert!(!ui.closed.get() && says(), "{:?}", ui.notice.text());
        assert_eq!(std::fs::read(&theirs).unwrap(), before);
        ui.window.close();
        wait("the end of the window", Duration::from_secs(20), || {
            ui.closed.get()
        });
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Edits that cannot be read, of a photo marked in the Library before it is opened: they are kept aside, and opening
    /// the photo says so, until its edits are changed.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_edits_kept_aside_flow() {
        let k = wanted();
        found_window!(
            k, root, photo, ui, shot, _now, _names, open, _maps, _export, _button
        );
        open("other-00.png");
        std::fs::create_dir_all(root.join(".revela")).unwrap();
        std::fs::write(root.join(".revela/scene-00.png.revela"), "not [ toml").unwrap();
        EditsFile::new(&photo, &data_dir()).mark(|m| m.stars = 4).unwrap();
        open("scene-00.png");
        shot("aviso");
        assert_eq!(
            std::fs::read_to_string(root.join(".revela/scene-00.png.revela.unread")).unwrap(),
            "not [ toml"
        );
        assert!(
            ui.notice.is_visible()
                && ui
                    .notice
                    .text()
                    .contains("foi guardado no mesmo lugar, com .unread no nome"),
            "{}",
            ui.notice.text()
        );
        crate::changed(
            &ui,
            revela_ajustes::Edits {
                exposure: 0.2,
                ..Default::default()
            },
        );
        crate::settle(&ui);
        open("other-00.png");
        open("scene-00.png");
        assert!(!ui.notice.is_visible(), "said, and gone on from");
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What is undone while the photo is still opening stays undone when it comes: by Ctrl+Z, by the notice of a paste, and
    /// a slider left in the middle is kept.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_undo_before_the_photo_flow() {
        let k = wanted();
        found_window!(
            k, root, photo, ui, _shot, now, _names, open, _maps, _export, _button
        );
        let bright = |exposure: f32| revela_ajustes::Edits {
            exposure,
            ..Default::default()
        };
        let on_disk = || {
            EditsFile::new(&photo, &data_dir())
                .load()
                .unwrap()
                .unwrap_or_default()
        };
        let comes_after = |what: &dyn Fn()| {
            crate::open_photo(&ui, photo.clone());
            assert_ne!(ui.arrived.get(), ui.opening.get());
            what();
            wait("the photo", Duration::from_secs(120), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(300);
            (now().exposure, on_disk().exposure)
        };
        let mut wrong = vec![];
        let mut check = |what: &str, got: (f32, f32), right: f32| {
            if got != (right, right) {
                wrong.push(format!("{what}: {got:?}"));
            }
        };
        crate::changed(&ui, bright(0.5));
        crate::settle(&ui);
        check("Ctrl+Z", comes_after(&|| crate::step(&ui, true)), 0.0);
        check(
            "a slider left in the middle",
            comes_after(&|| crate::changed(&ui, bright(0.4))),
            0.4,
        );
        open("other-00.png");
        paste_batch(
            &ui,
            std::slice::from_ref(&photo),
            &bright(0.8),
            &[revela_ajustes::Section::Light],
        );
        check(
            "the paste undone",
            comes_after(&|| crate::copy::undo_batch(&ui)),
            0.4,
        );
        // the camera's lens correction is part of how the file is opened
        check(
            "the correction",
            comes_after(&|| {
                let camera = revela_ajustes::Edits {
                    lens: revela_ajustes::Lens {
                        camera: true,
                        ..Default::default()
                    },
                    ..bright(0.3)
                };
                EditsFile::new(&photo, &data_dir()).save(&camera).unwrap();
            }),
            0.3,
        );
        // whoever goes to the Library while it opens stays there
        check(
            "the correction, with the Library asked for",
            comes_after(&|| {
                EditsFile::new(&photo, &data_dir()).save(&bright(0.2)).unwrap();
                crate::show_view(&ui, true);
            }),
            0.2,
        );
        assert!(crate::in_library(&ui), "brought back from the Library");
        assert!(wrong.is_empty(), "{wrong:?}");
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A change made just before the next photo comes is of the photo it was made in, and Ctrl+Z in the next one brings
    /// nothing of it.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_change_before_the_next_photo_flow() {
        let k = wanted();
        found_window!(
            k, root, photo, ui, _shot, now, _names, _open, _maps, _export, _button
        );
        let bright = |exposure: f32| revela_ajustes::Edits {
            exposure,
            ..Default::default()
        };
        let other = root.join("other-00.png");
        EditsFile::new(&other, &data_dir()).save(&bright(0.2)).unwrap();
        let on_disk = |photo: &Path| {
            EditsFile::new(photo, &data_dir())
                .load()
                .unwrap()
                .unwrap_or_default()
                .exposure
        };
        crate::changed(&ui, bright(0.5));
        crate::settle(&ui);
        crate::open_photo(&ui, other.clone());
        assert_ne!(ui.arrived.get(), ui.opening.get());
        crate::changed(&ui, bright(0.3));
        wait("the photo", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        // the time a change waits before it is written
        settle(1000);
        let mut wrong = vec![];
        let mut check = |what: &str, got: f32, right: f32| {
            if got != right {
                wrong.push(format!("{what}: {got}, not {right}"));
            }
        };
        check("the photo the change was made in", on_disk(&photo), 0.3);
        check("the next photo", now().exposure, 0.2);
        crate::step(&ui, true);
        check("the next photo after Ctrl+Z", now().exposure, 0.2);
        check("its file after Ctrl+Z", on_disk(&other), 0.2);
        assert!(wrong.is_empty(), "{wrong:?}");
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The card goes under the window, as when its driver starts over: the photo comes back by itself with its edits and its
    /// mask; when the card goes again at once that is said, and the next change brings the photo back.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_card_that_is_lost_flow() {
        let k = wanted();
        found_window!(
            k, root, photo, ui, _shot, now, _names, _open, _maps, export, button
        );
        button.emit_clicked();
        wait("the mask", Duration::from_secs(120), || {
            ui.masks.finding.get().is_none()
        });
        let mut edits = now();
        assert_eq!(edits.masks.len(), 1);
        edits.masks[0].adjust.exposure = -1.5;
        crate::changed(&ui, edits);
        crate::settle(&ui);
        let before = export(now()).pixels;
        let shown = || {
            let (serial, start) = (ui.state.borrow().serial, Instant::now());
            while start.elapsed() < Duration::from_secs(30) {
                settle(200);
                if ui.state.borrow().serial > serial
                    && ui.arrived.get() == ui.opening.get()
                    && ui
                        .state
                        .borrow()
                        .worker
                        .export(now(), Some(900))
                        .recv_timeout(Duration::from_secs(60))
                        .expect("the card answers")
                        .is_ok_and(|e| e.pixels == before)
                {
                    return true;
                }
            }
            false
        };
        let quiet = || {
            wait("no notice", Duration::from_secs(30), || !ui.notice.is_visible());
            settle(1000);
            assert!(!ui.notice.is_visible(), "{}", ui.notice.text());
        };
        the_card_may_go();
        // also what is said for a moment only
        let said = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let all = said.clone();
        ui.notice.connect_visible_notify(move |n| {
            if n.is_visible() {
                all.borrow_mut().push(n.text().into());
            }
        });
        // with nothing being drawn, and with a picture asked for just after
        for drawing in [false, true] {
            // long after the time before
            ui.state.borrow_mut().lost_at = None;
            ui.state.borrow().worker.lose();
            if drawing {
                crate::request(&ui);
            }
            assert!(shown(), "back by itself: {}", ui.notice.text());
            quiet();
            assert!(said.borrow().is_empty(), "{said:?}");
        }
        // again at once: it is not tried without end
        ui.state.borrow_mut().lost_at = Some(Instant::now());
        ui.state.borrow().worker.lose();
        wait("what is said of the card", Duration::from_secs(9), || {
            ui.notice.is_visible()
                && ui
                    .notice
                    .text()
                    .starts_with("A placa de vídeo não deu conta da foto")
        });
        let same = now();
        crate::changed(
            &ui,
            revela_ajustes::Edits {
                exposure: 0.1,
                ..same.clone()
            },
        );
        crate::changed(&ui, same);
        assert!(shown(), "back at the next change");
        quiet();
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A photo that brings the card down each time it is drawn: it is read again once, and then the window says so and stops,
    /// however long each time takes; the next change tries once more.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_photo_that_brings_the_card_down_flow() {
        let (ui, root) = window_with_the_bar("pt");
        crate::open(&ui, root.join("cull-00.jpg"));
        let shown = |after: u64| {
            wait("a picture", Duration::from_secs(60), || {
                ui.state.borrow().serial > after && ui.state.borrow().drawn
            })
        };
        wait("the opening", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
                && ui.picture.paintable().and_downcast::<gdk::Texture>().is_some()
        });
        settle(500);
        the_card_may_go();
        ui.state.borrow().worker.lose_at_each_picture(true);
        for exposure in [0.1, 0.2] {
            let before = ui.opening.get();
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            );
            wait("what is said of the card", Duration::from_secs(60), || {
                // as if each time had taken long
                ui.state.borrow_mut().lost_at = None;
                ui.notice.is_visible()
                    && ui
                        .notice
                        .text()
                        .starts_with("A placa de vídeo não deu conta da foto")
            });
            settle(2000);
            assert!(
                ui.opening.get() - before <= 1,
                "read again {}",
                ui.opening.get() - before
            );
            ui.notice.set_visible(false);
        }
        ui.state.borrow().worker.lose_at_each_picture(false);
        let serial = ui.state.borrow().serial;
        crate::changed(&ui, Default::default());
        shown(serial);
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A photo opened after the card was given up on: it is read once, as any other, and begins with nothing held against it.
    /// And the card lost while a photo is being read again does not have it read once more: it goes with its masks.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_photo_opened_after_a_lost_card_flow() {
        let (ui, root) = window_with_the_bar("pt");
        // opens it and says how many times it was read
        let open = |name: &str, done: &dyn Fn() -> bool| {
            let before = ui.opening.get();
            crate::open(&ui, root.join(name));
            wait(name, Duration::from_secs(60), || {
                ui.opening.get() > before && ui.arrived.get() == ui.opening.get() && done()
            });
            settle(1500);
            ui.opening.get() - before
        };
        let told = || {
            ui.notice.is_visible()
                && ui
                    .notice
                    .text()
                    .starts_with("A placa de vídeo não deu conta da foto")
        };
        let drawn = || ui.state.borrow().drawn && !told();
        open("cull-00.jpg", &drawn);
        the_card_may_go();
        let bring_down = |on| ui.state.borrow().worker.lose_at_each_picture(on);
        let change = |exposure| {
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
            )
        };
        bring_down(true);
        change(0.1);
        wait("what is said of the card", Duration::from_secs(60), told);
        settle(1000);
        bring_down(false);
        assert_eq!(open("cull-01.jpg", &drawn), 1, "read once");

        bring_down(true);
        change(0.1);
        wait("what is said of the card", Duration::from_secs(60), told);
        settle(1000);
        assert_eq!(
            open("cull-00.jpg", &told),
            2,
            "read again once, before that is said"
        );
        bring_down(false);
        open("cull-01.jpg", &drawn);

        let before = ui.opening.get();
        ui.state.borrow().worker.lose();
        wait("the photo to be read again", Duration::from_secs(60), || {
            ui.opening.get() > before
        });
        assert!(ui.arrived.get() < ui.opening.get(), "on its way");
        // the card went once more
        crate::card_lost(&ui);
        wait("the photo", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        assert!(ui.state.borrow().maps_sent.is_some(), "it went with its masks");
        settle(1500);
        assert_eq!(ui.opening.get() - before, 1);
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The export of one photo whose writing panics ends, says that the photo could not go out, and holds no window.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn an_export_of_one_photo_that_panics_still_ends_flow() {
        let (ui, root) = window_with_the_bar("pt");
        crate::open(&ui, root.join("cull-00.jpg"));
        wait("the opening", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        settle(500);
        crate::batch_export::PANICS.store(true, Ordering::Relaxed);
        let target = root.join("one.png");
        crate::export_to(
            &ui,
            &on_screen(&ui),
            target.clone(),
            crate::export::Format::Png { sixteen: false },
            Some(64),
            false,
            None,
        );
        wait("the end of the export", Duration::from_secs(60), || {
            ui.exporting.borrow().is_empty()
        });
        settle(200);
        assert!(ui.notice.is_visible());
        assert_eq!(
            ui.notice.text(),
            "A foto não pôde ser exportada.\nDetalhe técnico: the writer panicked"
        );
        assert!(!target.exists());
        ui.window.close();
        assert!(ui.asking.borrow().is_none(), "nothing is asked");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The window knows what it wrote, and what a paste did to the open photo: only what something else wrote has a copy.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_copy_of_what_was_not_read_flow() {
        let k = wanted();
        found_window!(
            k, root, photo, ui, _shot, now, _names, _open, _maps, _export, _button
        );
        let bright = |exposure: f32| revela_ajustes::Edits {
            exposure,
            ..Default::default()
        };
        let change = |exposure| {
            crate::changed(&ui, bright(exposure));
            crate::settle(&ui);
            revela_ajustes::wait_for_writes();
        };
        let copies = || -> Vec<String> {
            let there = std::fs::read_dir(root.join(".revela"))
                .unwrap()
                .flatten()
                .map(|e| e.path());
            there
                .filter(|p| p.to_string_lossy().contains(".unread"))
                .map(|p| std::fs::read_to_string(p).unwrap())
                .collect()
        };
        let paste = || {
            paste_batch(
                &ui,
                std::slice::from_ref(&photo),
                &bright(0.5),
                &[revela_ajustes::Section::Light],
            )
        };
        change(0.1);
        paste();
        assert_eq!(now(), bright(0.5));
        change(0.2);
        assert_eq!(copies(), [""; 0], "the paste was read");
        paste();
        undo_batch(&ui);
        assert_eq!(now(), bright(0.2));
        change(0.3);
        assert_eq!(copies(), [""; 0], "the paste undone was read");
        // another window, or another computer
        EditsFile::new(&photo, &data_dir()).save(&bright(0.7)).unwrap();
        change(0.4);
        change(0.45);
        let copies = copies();
        assert!(
            copies.len() == 1 && copies[0].contains("exposure = 0.7"),
            "{copies:?}"
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The photo that does not open: the one before leaves, with its name, its edits and what was being done to it, and
    /// what is said of the failure stays while there is nothing else in its place.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_photo_that_does_not_open_flow() {
        let (first, root) = window_with_the_bar("pt");
        let app = gtk::prelude::GtkWindowExt::application(&first.window).unwrap();
        close(&first);
        // the one before had a photo open
        let ui = crate::build(&app);
        ui.window.set_default_size(1000, 760);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::show_view(&ui, false);
        let good = root.join("cull-00.jpg");
        let open = |name: &str| {
            crate::open(&ui, root.join(name));
            wait("the opening", Duration::from_secs(120), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(1500);
        };
        // the photo before is a texture; what keeps its place is not
        let shows = || ui.picture.paintable().and_downcast::<gdk::Texture>().is_some();
        let width = || (ui.left.width(), ui.right.width());
        let png = |name: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                picture(
                    &ui.window,
                    std::ffi::OsStr::new(&format!(
                        "{}-{name}.png",
                        std::env::var("REVELA_PROBE_PNG_WINDOW").unwrap()
                    )),
                )
            }
        };
        // a JPEG cut in the middle of its header, a RAW whose sensor cannot be read, and one on which the reader panics
        std::fs::write(root.join("estragada.jpg"), b"text").unwrap();
        std::fs::write(root.join("estragada.arw"), b"II*\0garbage").unwrap();
        std::fs::write(root.join("panics.jpg"), b"text").unwrap();
        // the first one, with none before it
        assert!(ui.state.borrow().photo.is_none() && ui.picture.paintable().is_none());
        open("estragada.jpg");
        assert!(ui.notice.is_visible() && ui.title.text() == "estragada.jpg" && !shows());
        for bad in ["estragada.jpg", "estragada.arw", "panics.jpg"] {
            open("cull-00.jpg");
            assert!(ui.title.text().starts_with("cull-00.jpg") && shows());
            let before = width();
            // a change still on its way is of the photo it was made on
            crate::changed(
                &ui,
                revela_ajustes::Edits {
                    exposure: 1.0,
                    ..Default::default()
                },
            );
            open(bad);
            png(bad);
            assert!(ui.notice.is_visible(), "it says that it did not open");
            assert_eq!(ui.title.text(), bad, "the name under the place of the photo");
            assert_eq!(ui.window.title().unwrap(), bad);
            assert_eq!(width(), before, "the panels stay where they are");
            assert!(!shows(), "the photo before is not there as if it were this one");
            assert!(ui.sliders.iter().all(|s| !s.scale.is_sensitive()));
            assert!(
                !ui.curve.root.is_sensitive()
                    && !ui.looks.root.is_sensitive()
                    && !ui.auto_button.is_sensitive()
                    && !ui.crop.start.is_sensitive()
            );
            // why stays over what is still told of the photo before, or of a key
            let why = ui.notice.text();
            crate::tell_card(&ui, &revela_render::Error::Lost);
            assert_eq!(ui.notice.text(), why, "the card failed on the photo before");
            crate::tell_export(&ui, "Exportada: a.jpg");
            assert_eq!(ui.notice.text(), format!("{why}\nExportada: a.jpg"));
            crate::on_key(&ui, gdk::Key::n, gdk::ModifierType::empty());
            let both = ui.notice.text();
            assert!(both.starts_with(&format!("{why}\nExportada: a.jpg\n")), "{both}");
            crate::on_key(&ui, gdk::Key::n, gdk::ModifierType::empty());
            assert_eq!(ui.notice.text(), both, "said once");
            // what asks for a picture, or keeps edits, does nothing to the photo before
            assert!(crate::export_dialog(&ui).is_none(), "nothing to export");
            // the name was being chosen while this one was still opening
            let target = root.with_file_name("exportada.png");
            let png = crate::export::Format::Png { sixteen: false };
            crate::export_to(&ui, &good, target.clone(), png, Some(64), false, None);
            settle(2000);
            assert!(!target.exists(), "the photo before went out, without its edits");
            let text = ui.notice.text();
            assert!(text.ends_with("\nA foto não pôde ser exportada."), "{text}");
            for action in crate::DEVELOP_ACTIONS {
                // off by now, and one that came just before does nothing either
                let a = ui
                    .window
                    .lookup_action(action)
                    .and_downcast::<gio::SimpleAction>()
                    .unwrap();
                a.set_enabled(true);
                a.activate(None);
            }
            crate::refresh_actions(&ui);
            crate::request(&ui);
            crate::write(&ui);
            crate::on_key(&ui, gdk::Key::_5, gdk::ModifierType::empty());
            crate::show_view(&ui, true);
            crate::show_view(&ui, false);
            settle(1000);
            assert!(!shows() && ui.title.text() == bad, "{}", ui.title.text());
            revela_ajustes::wait_for_writes();
            assert_eq!(
                EditsFile::new(&good, &data_dir())
                    .load()
                    .unwrap()
                    .unwrap()
                    .exposure,
                1.0
            );
            assert_eq!(
                EditsFile::new(&good, &data_dir()).load_marks().unwrap(),
                Default::default(),
                "marked as if it were the one asked for"
            );
            // the arrows go on from it
            let (key, next) = [(gdk::Key::Left, -1), (gdk::Key::Right, 1)]
                .into_iter()
                .find_map(|(k, d)| Some((k, ui.strip.neighbour(d)?)))
                .unwrap();
            gtk::prelude::GtkWindowExt::set_focus(&ui.window, None::<&gtk::Widget>);
            crate::on_key(&ui, key, gdk::ModifierType::empty());
            assert_ne!(ui.arrived.get(), ui.opening.get(), "on its way");
            wait("the next photo", Duration::from_secs(120), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(500);
            assert_eq!(
                ui.window.title().unwrap(),
                next.file_name().unwrap().to_str().unwrap()
            );
            open("cull-00.jpg");
            assert_eq!(ui.state.borrow().history.current().exposure, 1.0);
            assert!(ui.sliders.iter().all(|s| s.scale.is_sensitive()) && !ui.notice.is_visible() && shows());
        }
        // the picture that comes in a RAW, put there as the opening does, is not taken away by a change of its place
        open("cull-00.jpg");
        let preview = ui.picture.paintable();
        open("estragada.arw");
        ui.picture.set_paintable(preview.as_ref());
        let was = ui.masks.frame.width();
        ui.window.set_default_size(1100, 800);
        wait("a wider place", Duration::from_secs(10), || {
            ui.masks.frame.width() > was
        });
        settle(1500);
        assert_eq!(
            ui.picture.paintable(),
            preview,
            "the photo before is back over it"
        );
        // a crop begun on the photo before while the next is on its way goes with it, whether that one opens or not
        for next in ["panics.jpg", "cull-01.jpg"] {
            open("cull-00.jpg");
            crate::open_photo(&ui, root.join(next));
            crate::toggle_crop(&ui);
            assert!(ui.state.borrow().cropping.is_some());
            wait("the opening", Duration::from_secs(120), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(500);
            assert!(
                ui.state.borrow().cropping.is_none()
                    && !ui.crop.tools.is_visible()
                    && !ui.crop.frame.is_visible(),
                "{next}"
            );
        }
        // changed in the last instant, in a folder that takes no writing: where its edits went is not said under the name
        // of the one that did not open
        use std::os::unix::fs::PermissionsExt;
        let locked = |mode| {
            [root.join(".revela"), root.clone()]
                .iter()
                .for_each(|d| std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode)).unwrap())
        };
        open("cull-00.jpg");
        std::fs::create_dir_all(root.join(".revela")).unwrap();
        locked(0o555);
        crate::open_photo(&ui, root.join("panics.jpg"));
        crate::changed(
            &ui,
            revela_ajustes::Edits {
                exposure: 0.5,
                ..Default::default()
            },
        );
        assert_ne!(ui.arrived.get(), ui.opening.get(), "on its way");
        wait("the opening", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        revela_ajustes::wait_for_writes();
        settle(500);
        locked(0o755);
        let text = ui.notice.text();
        assert!(
            ui.notice.is_visible()
                && text.starts_with("Não foi possível abrir a foto.")
                && !text.contains("não aceita gravação"),
            "{text}"
        );
        assert_eq!(
            EditsFile::new(&good, &data_dir())
                .load()
                .unwrap()
                .unwrap()
                .exposure,
            0.5,
            "kept all the same"
        );
        close(&ui);
    }

    /// With no photo open, at the start or after one that did not open, the buttons about it are off, and on again with one.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_buttons_with_no_photo_flow() {
        // on this display GTK keeps nothing of what a screen reader is told otherwise
        unsafe { std::env::set_var("GTK_A11Y", "test") };
        let (first, root) = window_with_the_bar("pt");
        let app = gtk::prelude::GtkWindowExt::application(&first.window).unwrap();
        close(&first);
        // the one before had a photo open
        let ui = crate::build(&app);
        ui.window.set_default_size(1000, 760);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::show_view(&ui, true);
        std::fs::write(root.join("estragada.jpg"), b"text").unwrap();
        fn buttons(of: &gtk::Widget, found: &mut Vec<(String, gtk::Button)>) {
            for w in std::iter::successors(of.first_child(), |w| w.next_sibling()) {
                let button = w.downcast_ref::<gtk::Button>();
                if let Some((b, action)) = button.and_then(|b| Some((b, b.action_name()?))) {
                    found.push((action.into(), b.clone()));
                }
                buttons(&w, found);
            }
        }
        let mut all = vec![];
        buttons(ui.window.upcast_ref(), &mut all);
        const OF_THE_PHOTO: [&str; 7] = [
            "win.export",
            "win.crop",
            "win.split",
            "win.compare",
            "win.zoom-toggle",
            "win.undo",
            "win.redo",
        ];
        let check = |what: &str, on: &[&str]| {
            for action in OF_THE_PHOTO {
                let (_, b) = all.iter().find(|(a, _)| a == action).expect(action);
                assert_eq!(b.is_sensitive(), on.contains(&action), "{action}, {what}");
                let told = unsafe {
                    use glib::translate::ToGlibPtr;
                    let accessible: &gtk::Accessible = b.upcast_ref();
                    let accessible: *mut gtk::ffi::GtkAccessible = accessible.to_glib_none().0;
                    let off = i32::from(!on.contains(&action));
                    let state = gtk::ffi::GTK_ACCESSIBLE_STATE_DISABLED;
                    let wrong = gtk::ffi::gtk_test_accessible_check_state(accessible, state, off);
                    glib::translate::from_glib_full::<_, Option<glib::GString>>(wrong)
                };
                assert_eq!(told, None, "what a screen reader is told of {action}, {what}");
            }
        };
        let open = |name: &str| {
            crate::open(&ui, root.join(name));
            wait("the opening", Duration::from_secs(120), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(1500);
        };
        let shot = |name: &str| {
            if let Some(png) = std::env::var_os("REVELA_PROBE_PNG_WINDOW") {
                picture(
                    &ui.window,
                    &std::ffi::OsString::from(format!("{}-{name}.png", png.to_string_lossy())),
                );
            }
        };
        check("in the grid", &["win.export"]);
        crate::show_view(&ui, false);
        settle(1500);
        shot("inicio");
        check("at the start", &[]);
        assert!(
            all.iter()
                .find(|(a, _)| a == "win.open")
                .unwrap()
                .1
                .is_sensitive()
        );
        // the first one asked for, with none before it to leave
        open("estragada.jpg");
        assert!(
            ui.notice.is_visible() && ui.title.text() == "estragada.jpg",
            "{}",
            ui.title.text()
        );
        check("the first one, which did not open", &[]);
        open("cull-00.jpg");
        check("a photo open", &OF_THE_PHOTO);
        open("estragada.jpg");
        shot("nao-abriu");
        check("one that did not open", &[]);
        crate::show_view(&ui, true);
        check("in the grid, with none open", &["win.export"]);
        crate::show_view(&ui, false);
        check("back from it", &[]);
        open("cull-00.jpg");
        check("a photo again", &OF_THE_PHOTO);
        // a write that ends, or a step, does not turn them on over another view
        crate::show_view(&ui, true);
        crate::refresh_actions(&ui);
        check("in the grid, over a photo", &["win.export"]);
        close(&ui);
    }

    /// Another photo that opens while the name of an export is chosen does not go out under that name, nor over the file the
    /// person agreed to replace.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_export_of_the_photo_it_was_asked_for_flow() {
        let (ui, root) = window_with_the_bar("pt");
        let (asked, next) = (root.join("cull-00.jpg"), root.join("cull-01.jpg"));
        let open = |photo: &Path| {
            crate::open(&ui, photo.to_owned());
            wait("the opening", Duration::from_secs(120), || {
                ui.arrived.get() == ui.opening.get()
            });
            settle(500);
        };
        let target = root.with_file_name("cull-00.png");
        std::fs::write(&target, b"the export of before").unwrap();
        let export = || {
            crate::export_to(
                &ui,
                &asked,
                target.clone(),
                crate::export::Format::Png { sixteen: false },
                Some(64),
                false,
                None,
            );
            wait("the export", Duration::from_secs(60), || {
                ui.exporting.borrow().is_empty()
            });
            settle(300);
            ui.notice.text().to_string()
        };
        open(&asked);
        open(&next);
        let said = export();
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"the export of before",
            "the photo open now went out under the name of the other"
        );
        assert!(
            ui.notice.is_visible() && said == "A foto não pôde ser exportada.",
            "{said}"
        );
        assert_eq!(export(), said, "refused again, it is said once");
        open(&asked);
        let said = export();
        assert_ne!(
            std::fs::read(&target).unwrap(),
            b"the export of before",
            "open again, it goes"
        );
        assert_eq!(said, "Exportada: cull-00.png");
        close(&ui);
    }

    /// The photo's folder takes no writing: the edits go to the data folder, which is said once, and they are there when the
    /// photo opens again.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_folder_that_refuses_flow() {
        use std::os::unix::fs::PermissionsExt;
        let k = wanted();
        found_window!(
            k, root, photo, ui, shot, now, _names, open, _maps, _export, _button
        );
        let bright = |exposure: f32| revela_ajustes::Edits {
            exposure,
            ..Default::default()
        };
        EditsFile::new(&photo, &data_dir()).save(&bright(0.1)).unwrap();
        open("other-00.png");
        open("scene-00.png");
        let locked = |mode| {
            [root.join(".revela"), root.clone()]
                .iter()
                .for_each(|d| std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode)).unwrap())
        };
        locked(0o555);
        let change = |exposure| {
            crate::changed(&ui, bright(exposure));
            crate::settle(&ui);
            revela_ajustes::wait_for_writes();
            // what the write told is on its way to the window
            settle(500);
        };
        const EDITS_HERE: &str =
            "A pasta desta foto não aceita gravação: os ajustes dela ficam guardados neste computador.";
        let said = || ui.notice.is_visible() && ui.notice.text() == EDITS_HERE;
        assert!(!ui.notice.is_visible(), "nothing to say before the first change");
        change(0.4);
        assert!(said(), "{}", ui.notice.text());
        crate::set_sliders(&ui);
        shot("aviso");
        // what follows does not take it away, nor does going to the Library and back
        change(0.5);
        crate::show_view(&ui, true);
        settle(500);
        crate::show_view(&ui, false);
        assert!(said(), "it is there until it is seen");
        // once for each time the photo is opened
        ui.notice.set_visible(false);
        change(0.6);
        assert!(!ui.notice.is_visible(), "{}", ui.notice.text());
        open("other-00.png");
        assert!(!ui.notice.is_visible());
        open("scene-00.png");
        assert_eq!(now(), bright(0.6), "they are there when the photo opens again");
        change(0.7);
        assert!(said());
        // the first change is a paste that left a mask behind: neither of the two things said takes the other away
        open("other-00.png");
        open("scene-00.png");
        let sky = revela_ajustes::Mask {
            name: "Céu".into(),
            shape: revela_ajustes::Shape::Map {
                of: revela_ajustes::Found::Sky,
                map: "0123456789abcdef".into(),
                corrected: false,
                invert: false,
                strokes: vec![],
            },
            ..Default::default()
        };
        crate::copy::copy(
            &ui,
            revela_ajustes::Edits {
                masks: vec![sky.clone()],
                ..bright(0.75)
            },
            revela_ajustes::Section::ALL.to_vec(),
        );
        crate::copy::paste(&ui);
        revela_ajustes::wait_for_writes();
        settle(500);
        shot("aviso-da-colagem");
        let text = ui.notice.text();
        assert!(
            text.contains("não foram junto")
                && text.ends_with("os ajustes dela ficam guardados neste computador."),
            "{text}"
        );
        // over what stops being true, of a mask with no map and of the card: that goes, and this stays
        locked(0o755);
        let lost = revela_ajustes::Edits {
            masks: vec![sky],
            ..bright(0.75)
        };
        EditsFile::new(&photo, &data_dir()).save(&lost).unwrap();
        locked(0o555);
        let both = |first: &str| {
            crate::write(&ui);
            revela_ajustes::wait_for_writes();
            settle(500);
            let text = ui.notice.text();
            assert!(text.starts_with(first) && text.ends_with("\nA pasta desta foto não aceita gravação: os ajustes dela ficam guardados neste computador."), "{text}");
        };
        open("other-00.png");
        open("scene-00.png");
        both("Esta foto tem uma máscara que não pode ser mostrada.");
        crate::masks_tool::remove(&ui, 0);
        assert!(said(), "{}", ui.notice.text());
        open("other-00.png");
        open("scene-00.png");
        let wide = revela_ajustes::Map {
            width: 1 << 20,
            height: 1,
            values: vec![0; 1 << 20],
        };
        let wide = std::sync::Arc::new(wide);
        // not read yet, it is said again when the photo opens
        assert!(said(), "{}", ui.notice.text());
        for first in ["the folder's", "the card's"] {
            if first == "the card's" {
                // once it was in sight long enough to be read it is not said again in the same opening
                open("other-00.png");
                open("scene-00.png");
                ui.notice.set_visible(false);
            }
            ui.state
                .borrow()
                .worker
                .set_maps(vec![("wide".into(), wide.clone())]);
            let card = "A placa de vídeo não deu conta da foto";
            wait("the notice of the card", Duration::from_secs(30), || {
                ui.notice.is_visible() && ui.notice.text().starts_with(card)
            });
            if first == "the folder's" {
                assert!(ui.notice.text().ends_with(EDITS_HERE), "{}", ui.notice.text());
            }
            both(card);
        }
        crate::request(&ui);
        wait("the card to have all it was given", Duration::from_secs(30), said);
        ui.notice.set_visible(false);
        // left before the write ends: the next photo is not told of it
        crate::changed(&ui, bright(0.8));
        open("other-00.png");
        revela_ajustes::wait_for_writes();
        settle(500);
        assert!(!ui.notice.is_visible(), "{}", ui.notice.text());
        open("scene-00.png");
        assert_eq!(now(), bright(0.8));
        // changed while the next photo is on its way: that one is not told of it either, and is told of its own
        crate::open_photo(&ui, root.join("other-00.png"));
        assert_ne!(ui.arrived.get(), ui.opening.get());
        crate::changed(&ui, bright(0.85));
        wait("the photo", Duration::from_secs(120), || {
            ui.arrived.get() == ui.opening.get()
        });
        settle(1000);
        assert!(!ui.notice.is_visible(), "{}", ui.notice.text());
        change(0.1);
        assert!(said());
        open("scene-00.png");
        assert_eq!(now(), bright(0.85));
        locked(0o755);
        // the folder takes them again: nothing to say
        change(0.9);
        assert!(!ui.notice.is_visible(), "{}", ui.notice.text());
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Marks, and a paste from the Library, in a folder that refuses them: where they went is said, of the marks once for the
    /// folder, and of the paste with how many photos it was.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_marks_and_the_paste_that_stay_here_flow() {
        use std::os::unix::fs::PermissionsExt;
        let k = wanted();
        found_window!(
            k, root, photo, ui, shot, _now, _names, open, _maps, _export, _button
        );
        let (other, free) = (root.join("other-00.png"), root.join("free/free-00.png"));
        std::fs::create_dir_all(free.parent().unwrap()).unwrap();
        std::fs::copy(&other, &free).unwrap();
        let locked = |mode| {
            [root.join(".revela"), root.clone()]
                .iter()
                .for_each(|d| std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode)).unwrap())
        };
        std::fs::create_dir_all(root.join(".revela")).unwrap();
        let star = |stars| {
            crate::mark_open(
                &ui,
                &(Arc::new(move |m: &mut Marks| m.stars = stars) as super::Change),
            );
            marks_known(&ui);
        };
        let marks =
            "A pasta desta foto não aceita gravação: as marcas dela ficam guardadas neste computador.";
        let edits =
            "A pasta desta foto não aceita gravação: os ajustes dela ficam guardados neste computador.";
        let said = || {
            if ui.notice.is_visible() {
                ui.notice.text().to_string()
            } else {
                String::new()
            }
        };
        star(1);
        assert_eq!(said(), "", "the folder takes them");
        locked(0o555);
        star(3);
        shot("marca");
        assert_eq!(said(), marks);
        // a star, and the next photo at once: it waits there to be read
        open("other-00.png");
        assert_eq!(
            said(),
            marks,
            "it is of the folder, and nobody had the time to read it"
        );
        star(2);
        assert_eq!(said(), marks);
        // something else takes its place before that: it is said again at the next mark
        crate::show_notice(&ui, "Exportada: a.jpg");
        star(3);
        assert_eq!(said(), format!("Exportada: a.jpg\n{marks}"));
        read();
        open("scene-00.png");
        assert_eq!(said(), "", "it was read");
        star(4);
        open("other-00.png");
        star(2);
        assert_eq!(said(), "", "once for the folder");
        // the marks that could not be kept are kept now
        ui.marks_told.take();
        crate::show_notice(&ui, "As marcas não puderam ser guardadas.\nthe disk");
        star(3);
        assert_eq!(said(), marks);
        // the card fails over it, and is well again
        crate::tell_card(&ui, &revela_render::Error::Lost);
        let both = said();
        assert!(
            both.starts_with("A placa de vídeo não deu conta da foto")
                && both.ends_with(&format!("\n{marks}")),
            "{both}"
        );
        crate::request(&ui);
        wait("the card to be well again", Duration::from_secs(30), || {
            said() == marks
        });
        // of the edits it is said too, and in the place of the marks when that is still there, also under something else
        ui.marks_told.take();
        crate::show_notice(&ui, "Exportada: a.jpg");
        star(5);
        assert_eq!(said(), format!("Exportada: a.jpg\n{marks}"));
        crate::changed(
            &ui,
            revela_ajustes::Edits {
                exposure: 0.4,
                ..Default::default()
            },
        );
        crate::settle(&ui);
        revela_ajustes::wait_for_writes();
        settle(500);
        assert_eq!(said(), format!("Exportada: a.jpg\n{edits}"));
        ui.marks_told.take();
        ui.notice.set_visible(false);
        star(1);
        assert_eq!(said(), "", "it was said of the photo, for its edits");

        crate::show_view(&ui, true);
        settle(500);
        let paste = |photos: &[&PathBuf], exposure| {
            let photos: Vec<PathBuf> = photos.iter().map(|p| p.to_path_buf()).collect();
            paste_batch(
                &ui,
                &photos,
                &revela_ajustes::Edits {
                    exposure,
                    ..Default::default()
                },
                &[revela_ajustes::Section::Light],
            );
            ui.bar_text.text().to_string()
        };
        assert_eq!(paste(&[&free], 0.1), "Ajustes colados em 1 foto");
        let one = paste(&[&photo], 0.2);
        shot("colagem-uma");
        let many = paste(&[&photo, &free, &other], 0.3);
        shot("colagem-varias");
        // all that a paste may have to say, at once: it goes on to the next line, and does not make the window wider
        std::fs::create_dir_all(root.join("free/.revela/bad-00.png.revela")).unwrap();
        let sky = revela_ajustes::Mask {
            name: "Céu".into(),
            shape: revela_ajustes::Shape::Map {
                of: revela_ajustes::Found::Sky,
                map: "0123456789abcdef".into(),
                corrected: false,
                invert: false,
                strokes: vec![],
            },
            ..Default::default()
        };
        paste_batch(
            &ui,
            &[photo.clone(), other.clone(), root.join("free/bad-00.png")],
            &revela_ajustes::Edits {
                masks: vec![sky],
                ..Default::default()
            },
            &revela_ajustes::Section::ALL,
        );
        settle(500);
        shot("colagem-tudo");
        let (all, least) = (
            ui.bar_text.text(),
            ui.window.measure(gtk::Orientation::Horizontal, -1).0,
        );
        println!("PROOF the most a paste says: {all:?}; the window may be {least} wide");
        let name = |p: &PathBuf| p.file_name().unwrap().display().to_string();
        let names = format!("{}, {}", name(&photo), name(&other));
        let of_two = format!(
            "Em 2 delas, a pasta não aceita gravação: os ajustes ficam guardados neste computador.\n{names}"
        );
        let starts =
            format!("Ajustes colados em 2 fotos. {of_two}\n1 não pôde ser gravada.\nbad-00.png\nAs máscaras");
        assert!(all.starts_with(&starts), "{all}");
        assert!(least <= 1134, "{least}: {all}");
        // also with large letters: every line is there, and the button is no taller for it. By a style, since ours says its
        // sizes in pixels, which the size of the letters of the system does not change
        let css = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            &gtk::prelude::WidgetExt::display(&ui.window),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
        for large in [false, true] {
            let (text, undo) = (&ui.bar_text, &ui.bar_undo);
            let was = if large { text.height() } else { 0 };
            if large {
                css.load_from_string(".rodape-grade label { font-size: 21px; }");
            }
            wait("the text", Duration::from_secs(20), || text.height() > was);
            settle(500);
            let (wants, one) = (
                text.measure(gtk::Orientation::Vertical, text.width()).0,
                undo.measure(gtk::Orientation::Vertical, -1).1,
            );
            println!(
                "PROOF large letters {large}: the text is {} high of {wants}, the button {} of {one}, the window {} wide",
                text.height(),
                undo.height(),
                ui.window.width()
            );
            assert!(
                text.height() >= wants && undo.height() <= one && ui.window.width() <= 1134,
                "{large}"
            );
            // else it could not be told from a stretched one
            assert!(!large || wants > one, "{wants} {one}");
        }
        css.load_from_string("");
        // the person closes what was said of the one before
        crate::copy::bar_closed(&ui);
        for name in ["bad-01.png", "bad-02.png"] {
            std::fs::create_dir_all(root.join("free/.revela").join(format!("{name}.revela"))).unwrap();
        }
        assert_eq!(
            paste(
                &[
                    &free,
                    &root.join("free/bad-01.png"),
                    &root.join("free/bad-02.png")
                ],
                0.1
            ),
            "Ajustes colados em 1 foto. 2 não puderam ser gravadas.\nbad-01.png, bad-02.png"
        );
        locked(0o755);
        assert_eq!(
            one,
            "Ajustes colados em 1 foto. A pasta dela não aceita gravação: os ajustes ficam guardados neste computador."
        );
        assert_eq!(many, format!("Ajustes colados em 3 fotos. {of_two}"));
        // the longest name a file can have does not make the window wider
        ui.bar_text.set_text(&"a".repeat(255));
        let least = ui.window.measure(gtk::Orientation::Horizontal, -1).0;
        assert!(least <= 1134, "{least}");
        crate::copy::bar_closed(&ui);
        assert_eq!(
            paste(&[&photo, &other], 0.4),
            "Ajustes colados em 2 fotos",
            "the folder takes them again"
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A mark given after the photo's file could not be reached takes away none of the marks in it: in the grid of the
    /// Library, laid out while it could not be, and in Revelar, where the disk comes back in the middle of the mark.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_marks_not_reached_flow() {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 2);
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let photo = |i: usize| root.join(format!("cull-{i:02}.jpg"));
        let marks_of = |i: usize| EditsFile::new(&photo(i), &data_dir()).load_marks().unwrap();
        let red = Marks {
            label: Some(Label::Red),
            ..Default::default()
        };
        // a folder in the place of the edits file: not reached
        let edits = |i: usize| root.join(format!(".revela/cull-{i:02}.jpg.revela"));
        let hide = |i: usize| {
            std::fs::rename(edits(i), edits(i).with_extension("away")).unwrap();
            std::fs::create_dir(edits(i)).unwrap();
        };
        let bring_back = |i: usize| {
            std::fs::remove_dir(edits(i)).unwrap();
            std::fs::rename(edits(i).with_extension("away"), edits(i)).unwrap();
        };
        for i in 0..2 {
            EditsFile::new(&photo(i), &data_dir()).save_marks(&red).unwrap();
        }
        let mut wrong = vec![];

        hide(0);
        let ui = crate::build(&app);
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 2
        });
        bring_back(0);
        ui.library.selection.unselect_all();
        ui.library.selection.select_item(0, false);
        assert_eq!(ui.library.selected_paths(), [photo(0)]);
        assert_eq!(
            ui.library.selected_items()[0].marks,
            Marks::default(),
            "the grid could not read them"
        );
        assert!(ui.library.handle_key(gdk::Key::_3, gdk::ModifierType::empty()));
        if marks_of(0) != (Marks { stars: 3, ..red }) {
            wrong.push(format!("the Library: {:?}", marks_of(0)));
        }

        crate::open_photo(&ui, photo(1));
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.as_deref() == Some(&*photo(1))
        });
        hide(1);
        let (path, away) = (edits(1), edits(1).with_extension("away"));
        let back_in_the_middle: super::Change = Arc::new(move |m| {
            m.stars = 3;
            if path.is_dir() {
                std::fs::remove_dir(&path).unwrap();
                std::fs::rename(&away, &path).unwrap();
            }
        });
        crate::mark_open(&ui, &back_in_the_middle);
        marks_known(&ui);
        if edits(1).is_dir() {
            // refused before anything was changed, and said
            assert!(
                ui.notice.is_visible()
                    && ui
                        .notice
                        .text()
                        .starts_with("As marcas não puderam ser guardadas."),
                "{}",
                ui.notice.text()
            );
            bring_back(1);
        }
        if marks_of(1).label != red.label {
            wrong.push(format!("Revelar: {:?}", marks_of(1)));
        }
        crate::mark_open(&ui, &(Arc::new(|m: &mut Marks| m.stars = 4) as super::Change));
        if marks_of(1) != (Marks { stars: 4, ..red }) {
            wrong.push(format!("Revelar, with the disk back: {:?}", marks_of(1)));
        }
        assert!(wrong.is_empty(), "{wrong:?}");
        close(&ui);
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
        image::RgbImage::from_fn(6000, 4000, |x, y| {
            image::Rgb([(x / 24) as u8, (y / 16) as u8, ((x + y) / 40) as u8])
        })
        .save(root.join("big-00.png"))
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("big-00.png"));
        wait("the photo", Duration::from_secs(120), || {
            ui.state.borrow().photo.is_some()
        });
        wait("the picture", Duration::from_secs(120), || {
            ui.stack.visible_child_name().as_deref() == Some("foto")
        });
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
                strokes.push(revela_ajustes::Stroke {
                    points: vec![[0.2, 0.2], [0.8, 0.7]],
                    ..Default::default()
                });
            }
        }
        crate::changed(&ui, e);
        crate::settle(&ui);
        ui.masks.selected.set(Some(0));
        crate::set_sliders(&ui);
        settle(2000);
        let (last, longest, ticks) = (
            Rc::new(Cell::new(Instant::now())),
            Rc::new(Cell::new(Duration::ZERO)),
            Rc::new(Cell::new(0u32)),
        );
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
                let mut probe = revela_ajustes::Edits {
                    masks: vec![revela_ajustes::Mask::default()],
                    ..Default::default()
                };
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
        println!(
            "PROOF 60 moves of a bar with 16 masks on a 24 MP photo in {:?}; {} ticks, longest gap between them {:?}",
            started.elapsed(),
            ticks.get(),
            longest.get()
        );
        assert!(
            longest.get() < Duration::from_secs(1),
            "the window answered: longest gap {:?}",
            longest.get()
        );
        close(&ui);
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
            let v =
                140.0 + 40.0 * (x as f32 / 6.0).sin() * (y as f32 / 8.0).cos() + (x as f32 / 900.0) * 20.0;
            image::Rgb([v as u8, (v * 0.9) as u8, (v * 0.8) as u8])
        })
        .save(root.join("healing-00.png"))
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| {
            std::ffi::OsString::from(format!(
                "{}-{n}.png",
                std::env::var("REVELA_PROBE_PNG_WINDOW")
                    .unwrap_or_default()
                    .trim_end_matches(".png")
            ))
        };
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || {
                    window.width() > 0 && window.height() > 0
                });
                settle(1500);
                picture(&window, &name(n));
            }
        };
        let no = gdk::ModifierType::empty();
        let now = || ui.state.borrow().history.current().clone();
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("healing-00.png"));
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.is_some()
        });
        wait("the picture", Duration::from_secs(60), || {
            ui.stack.visible_child_name().as_deref() == Some("foto")
        });
        assert!(now().healing.is_empty() && !ui.healing.section.is_expanded());
        // the light at the spot, as the export sees it (16 bits, RGBA)
        let at_spot = || {
            let ex = ui
                .state
                .borrow()
                .worker
                .export(now(), None)
                .recv_timeout(Duration::from_secs(120))
                .unwrap()
                .unwrap();
            ex.pixels[((spot.1 * ex.width + spot.0) * 4) as usize] as f32 / 65535.0
        };
        let before = at_spot();

        // Q opens the tool and closes the masks
        crate::on_key(&ui, gdk::Key::m, no);
        assert!(ui.masks.section.is_expanded());
        assert_eq!(crate::on_key(&ui, gdk::Key::q, no), glib::Propagation::Stop);
        assert!(
            ui.healing.section.is_expanded() && !ui.masks.section.is_expanded(),
            "one tool at a time"
        );

        // a click on the spot: a round correction, its source off the spot and inside the photo
        let p = [(spot.0 as f32 + 0.5) / 900.0, (spot.1 as f32 + 0.5) / 600.0];
        healing_tool::add(&ui, vec![p]);
        let c = now().healing[0].clone();
        assert_eq!(
            (now().healing.len(), ui.healing.selected.get(), c.mode),
            (1, Some(0), HealMode::Heal)
        );
        let (dx, dy) = ((c.source[0] - p[0]) * 900.0, (c.source[1] - p[1]) * 600.0);
        let radius = c.size * 900.0 / 2.0;
        assert!(
            dx.hypot(dy) > 2.0 * radius,
            "the source is off the spot: {dx},{dy}"
        );
        assert!((0.0..=1.0).contains(&c.source[0]) && (0.0..=1.0).contains(&c.source[1]));
        let after = at_spot();
        assert!(
            before < 0.05 && after > 0.2,
            "the spot is gone from the export: {before} then {after}"
        );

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
        assert_eq!(
            (now().healing[1].mode, ui.healing.selected.get()),
            (HealMode::Clone, Some(1))
        );
        assert_eq!(
            now().healing[0].mode,
            HealMode::Heal,
            "the first keeps its own mode"
        );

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
        println!(
            "PROOF Q opens the tool and closes the masks, a click heals the spot ({before:.3} to {after:.3}) with a source off it, dragging the source and deleting are one step each, Clonar and a stroke make the second correction, the size keys change the chosen one"
        );
        close(&ui);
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
        image::RgbImage::from_fn(6000, 4000, |x, y| {
            image::Rgb([(x / 24) as u8, (y / 16) as u8, ((x + y) / 40) as u8])
        })
        .save(root.join("big-00.png"))
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("big-00.png"));
        wait("the photo", Duration::from_secs(120), || {
            ui.state.borrow().photo.is_some()
        });
        wait("the picture", Duration::from_secs(120), || {
            ui.stack.visible_child_name().as_deref() == Some("foto")
        });
        let mut e = ui.state.borrow().history.current().clone();
        e.healing = (0..200)
            .map(|i| {
                let (cx, cy) = (
                    0.05 + 0.9 * ((i % 20) as f32 / 19.0),
                    0.08 + 0.8 * ((i / 20) as f32 / 9.0),
                );
                Correction {
                    points: vec![[cx, cy]],
                    source: [(cx + 0.03).min(0.98), cy],
                    size: 0.02,
                    mode: if i % 2 == 0 {
                        HealMode::Heal
                    } else {
                        HealMode::Clone
                    },
                    ..Default::default()
                }
            })
            .collect();
        let started = Instant::now();
        crate::changed(&ui, e);
        crate::settle(&ui);
        settle(2000);
        println!(
            "PROOF the first picture with 200 corrections on a 24 MP photo: about {:?} counting 2 s of waiting",
            started.elapsed()
        );
        let (last, longest, ticks) = (
            Rc::new(Cell::new(Instant::now())),
            Rc::new(Cell::new(Duration::ZERO)),
            Rc::new(Cell::new(0u32)),
        );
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
        println!(
            "PROOF 60 moves of the Exposição bar with 200 corrections on a 24 MP photo in {:?}; {} ticks, longest gap between them {:?}",
            started.elapsed(),
            ticks.get(),
            longest.get()
        );
        assert!(
            longest.get() < Duration::from_secs(1),
            "the window answered: longest gap {:?}",
            longest.get()
        );
        close(&ui);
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
        let stripes = [
            [255u8, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [0, 255, 255],
            [255, 0, 255],
            [255, 255, 0],
        ];
        let greys = [30u8, 80, 150, 200, 235, 255];
        image::RgbImage::from_fn(900, 600, |x, y| {
            let i = (x / 150) as usize;
            if y < 300 {
                image::Rgb(stripes[i])
            } else {
                image::Rgb([greys[i]; 3])
            }
        })
        .save(root.join("proof-00.png"))
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let name = |n: &str| {
            std::ffi::OsString::from(format!(
                "{}-{n}.png",
                std::env::var("REVELA_PROBE_PNG_WINDOW")
                    .unwrap_or_default()
                    .trim_end_matches(".png")
            ))
        };
        let shot = |n: &str| {
            if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
                let window = ui.window.clone();
                wait("a window with a size", Duration::from_secs(30), || {
                    window.width() > 0 && window.height() > 0
                });
                settle(1500);
                picture(&window, &name(n));
            }
        };
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("proof-00.png"));
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.is_some()
        });
        wait("the picture", Duration::from_secs(60), || {
            ui.stack.visible_child_name().as_deref() == Some("foto")
        });
        settle(500);
        // the stripe's column and the row of the colours (top) and of the greys (bottom)
        let (red, green, light, white) = (
            (0.5 / 6.0, 0.25),
            (1.5 / 6.0, 0.25),
            (3.5 / 6.0, 0.75),
            (5.5 / 6.0, 0.75),
        );
        let at = |p: (f64, f64)| shown_pixel(&ui, p.0, p.1).expect("a picture on show");
        let before = (at(red), at(green), at(light), at(white));
        assert!(
            before.0[0] > 250 && before.3.iter().all(|&v| v > 250),
            "the photo as it is: {before:?}"
        );
        assert!(!ui.proof.on() && !ui.proof.note.is_visible());

        // the profile by the internal path: the proof is on and the bar names it
        crate::proof_window::use_profile(&ui, &icc).expect("the real profile passes");
        crate::proof_window::set_options(&ui, Intent::Relative, false, true);
        wait("the picture through the proof", Duration::from_secs(60), || {
            at(green) != before.1
        });
        settle(300);
        let mid = (0.46f32 * 255.0).round() as u8;
        let grey_mark = |px: [u8; 3]| px.iter().all(|v| v.abs_diff(mid) <= 2);
        assert!(
            grey_mark(at(green)),
            "the green beyond the paper is middle grey: {:?}",
            at(green)
        );
        assert!(!grey_mark(at(light)), "a light grey is not: {:?}", at(light));
        assert!(
            ui.proof.on() && ui.proof.note.is_visible() && !ui.proof.note.text().is_empty(),
            "the bar names the profile"
        );
        let name_in_bar = ui.proof.note.text().to_string();
        let relative_white = at(white);
        assert!(
            relative_white.iter().all(|&v| v > 245),
            "relative keeps the white white: {relative_white:?}"
        );
        shot("prova");

        // the window open over the photo
        crate::proof_window::open_window(&ui);
        settle(500);
        // the proof window is a window of its own: a picture of the main one would not show it
        let dialog = crate::proof_window::dialog(&ui).expect("the proof window");
        if std::env::var_os("REVELA_PROBE_PNG_WINDOW").is_some() {
            wait("a window with a size", Duration::from_secs(30), || {
                dialog.width() > 0 && dialog.height() > 0
            });
            settle(1500);
            picture(&dialog, &name("janela"));
        }

        // the paper simulated: the white takes the paper's tone
        crate::proof_window::set_options(&ui, Intent::Relative, true, false);
        wait("the paper white", Duration::from_secs(60), || {
            at(white) != relative_white
        });
        settle(300);
        let paper_white = at(white);
        assert!(
            paper_white.iter().any(|&v| v < 250) && paper_white != relative_white,
            "the white is the paper's now: {paper_white:?}"
        );
        assert!(
            !grey_mark(at(green)),
            "the colours beyond the paper are not marked with the option off: {:?}",
            at(green)
        );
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
        wait("the darker picture", Duration::from_secs(60), || {
            at(light)[0] < grey_before[0].saturating_sub(10)
        });
        ui.sliders[exposure].scale.set_value(0.0);
        crate::settle(&ui);

        // the switch turns it off without opening the window, and on again
        gio::prelude::ActionGroupExt::activate_action(&ui.window, "proof", None);
        wait("the proof off", Duration::from_secs(60), || at(green) == before.1);
        assert!(!ui.proof.on() && !ui.proof.note.is_visible());
        gio::prelude::ActionGroupExt::activate_action(&ui.window, "proof", None);
        wait("the proof on again", Duration::from_secs(60), || {
            ui.proof.on() && at(white) == paper_white
        });
        assert!(ui.proof.settings().paper && ui.proof.settings().recent == [icc.clone()]);
        println!(
            "PROOF the proof by '{name_in_bar}': green {:?} to {:?} (middle grey), the light grey {:?} to {:?}, the white {:?} (relative) to {:?} (paper); the bar answered, the switch turns it off and on",
            before.1,
            at(green),
            before.2,
            at(light),
            relative_white,
            paper_white
        );
        close(&ui);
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
        image::RgbImage::from_fn(6000, 4000, |x, y| {
            image::Rgb([(x / 24) as u8, (y / 16) as u8, ((x + y) / 40) as u8])
        })
        .save(root.join("big-00.png"))
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::open_photo(&ui, root.join("big-00.png"));
        wait("the photo", Duration::from_secs(120), || {
            ui.state.borrow().photo.is_some()
        });
        wait("the picture", Duration::from_secs(120), || {
            ui.stack.visible_child_name().as_deref() == Some("foto")
        });
        let started = Instant::now();
        crate::proof_window::use_profile(&ui, &icc).expect("the real profile passes");
        crate::proof_window::set_options(&ui, crate::proof::Intent::Relative, true, true);
        settle(2000);
        println!(
            "PROOF the proof on a 24 MP photo (the table with the gamut check and the first picture) in about {:?} counting 2 s of waiting",
            started.elapsed()
        );
        let (last, longest, ticks) = (
            Rc::new(Cell::new(Instant::now())),
            Rc::new(Cell::new(Duration::ZERO)),
            Rc::new(Cell::new(0u32)),
        );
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
        println!(
            "PROOF 60 moves of the Exposição bar with the paper proof on a 24 MP photo in {:?}; {} ticks, longest gap between them {:?}",
            started.elapsed(),
            ticks.get(),
            longest.get()
        );
        assert!(
            longest.get() < Duration::from_secs(1),
            "the window answered: longest gap {:?}",
            longest.get()
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn label_in(of: &gtk::Widget) -> Option<gtk::Label> {
        let child = of.first_child()?;
        child.clone().downcast().ok().or_else(|| label_in(&child))
    }

    fn font_size(label: &gtk::Label) -> f64 {
        label.pango_context().font_description().unwrap().size() as f64 / f64::from(gtk::pango::SCALE)
    }

    /// Marks given in the Library, the Cull, the Compare and the Survey in a folder that refuses them: each says once that
    /// they stay in this computer, for as long as it takes to read it, whatever is marked meanwhile.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_marks_out_of_revelar_flow() {
        use std::os::unix::fs::PermissionsExt;
        // as with a card: with none the window says one thing more
        crate::PRETENDED.set(Some(false));
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 12);
        let hidden = root.join(".revela");
        std::fs::create_dir_all(&hidden).unwrap();
        let locked = |mode| {
            [&hidden, &root]
                .iter()
                .for_each(|d| std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode)).unwrap())
        };
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1134, 768);
        let key = |k: gdk::Key| _ = crate::on_key(&ui, k, gdk::ModifierType::empty());
        let select = |n: u32| {
            ui.library.selection.unselect_all();
            (0..n).for_each(|i| _ = ui.library.selection.select_item(i, false));
        };
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 12
        });
        let views: [(&str, u32, &dyn Fn()); 4] = [
            ("biblioteca", 2, &|| {}),
            ("triagem", 0, &|| {
                key(gdk::Key::c);
                wait("the picture", Duration::from_secs(60), || ui.cull.picture_ready());
            }),
            ("comparar", 2, &|| {
                _ = crate::on_key(&ui, gdk::Key::C, gdk::ModifierType::SHIFT_MASK);
                wait("the pictures", Duration::from_secs(60), || {
                    ui.compare.fitted_ready()
                });
            }),
            ("survey", 4, &|| {
                key(gdk::Key::n);
                wait("the pictures", Duration::from_secs(60), || {
                    ui.survey.pictures_ready()
                });
            }),
        ];
        let marks = crate::marks_elsewhere();
        let said = || {
            if ui.kept_bar.is_mapped() {
                ui.kept_text.text().to_string()
            } else {
                String::new()
            }
        };
        let mut wrong = vec![];
        for (view, selected, go) in views {
            let several = crate::i18n::gettext(
                "Em {n} delas, a pasta não aceita gravação: as marcas ficam guardadas neste computador.",
            )
            .replace("{n}", "2");
            let marks = if view == "biblioteca" {
                several
            } else {
                kept_of(&root.file_name().unwrap().to_string_lossy())
            };
            let mut check = |what: &str, fine: bool| {
                if !fine {
                    wrong.push(format!("{view}: {what}"))
                }
            };
            crate::show_view(&ui, true);
            select(selected);
            go();
            key(gdk::Key::_1);
            marks_known(&ui);
            check("said though the folder takes them", said().is_empty());
            locked(0o555);
            key(gdk::Key::_2);
            marks_known(&ui);
            check("not said", said() == marks);
            if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                settle(1200);
                picture(
                    &ui.window,
                    &std::ffi::OsString::from(format!("{name}-{view}.png")),
                );
            }
            key(gdk::Key::_3);
            key(gdk::Key::p);
            marks_known(&ui);
            check("lost to the next marks", said() == marks);
            read();
            check("gone by itself", said() == marks);
            key(gdk::Key::_4);
            marks_known(&ui);
            check("still there after it was read", said().is_empty());
            key(gdk::Key::_5);
            marks_known(&ui);
            check("said twice of the folder", said().is_empty());
            // another folder would have it said again; closed, it counts as read
            ui.marks_told.take();
            key(gdk::Key::_1);
            marks_known(&ui);
            check("not said again", said() == marks);
            button_with_tip(ui.kept_bar.upcast_ref(), &crate::i18n::gettext("Fechar")).emit_clicked();
            key(gdk::Key::_2);
            marks_known(&ui);
            check("said again after it was closed", said().is_empty());
            ui.marks_told.take();
            locked(0o755);
            // the marks are to go beside the photo again
            key(gdk::Key::_0);
            key(gdk::Key::Escape);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        // in Revelar it is not said twice at once
        locked(0o555);
        select(1);
        key(gdk::Key::_5);
        marks_known(&ui);
        crate::open_photo(&ui, root.join("cull-00.jpg"));
        wait("the photo", Duration::from_secs(60), || {
            ui.arrived.get() == ui.opening.get()
        });
        crate::show_view(&ui, false);
        key(gdk::Key::_4);
        marks_known(&ui);
        assert!(
            said().is_empty() && ui.notice.is_visible() && ui.notice.text() == marks,
            "{}",
            ui.notice.text()
        );
        // nor after the folder takes them
        locked(0o755);
        key(gdk::Key::_3);
        marks_known(&ui);
        assert!(
            !ui.notice.is_visible() && said().is_empty(),
            "{}",
            ui.notice.text()
        );
        close(&ui);
    }

    /// `what` for all that is under `of`.
    fn each(of: &gtk::Widget, what: &dyn Fn(&gtk::Widget)) {
        for w in std::iter::successors(of.first_child(), |w| w.next_sibling()) {
            what(&w);
            each(&w, what);
        }
    }

    fn header_in(of: &gtk::Widget) -> Option<gtk::HeaderBar> {
        let mut child = of.first_child();
        while let Some(w) = child {
            if let Some(found) = w.clone().downcast().ok().or_else(|| header_in(&w)) {
                return Some(found);
            }
            child = w.next_sibling();
        }
        None
    }

    /// The labels under `of` that show, with their text, whether it is cut with "…", whether they have less than they need,
    /// and how wide the text is, when it is one whole line.
    fn labels(of: &gtk::Widget) -> Vec<(String, bool, bool, f64)> {
        let mut found = vec![];
        let mut child = of.first_child();
        while let Some(w) = child {
            if w.is_mapped() {
                if let Some(l) = w.downcast_ref::<gtk::Label>() {
                    let (wide, tall) = l.layout().pixel_size();
                    found.push((
                        l.text().to_string(),
                        l.layout().is_ellipsized(),
                        l.width() < wide || l.height() < tall,
                        if l.layout().line_count() == 1 && !l.layout().is_ellipsized() {
                            f64::from(wide)
                        } else {
                            0.0
                        },
                    ));
                }
                found.extend(labels(&w));
            }
            child = w.next_sibling();
        }
        found
    }

    /// The crop tool in a small window, with each line there can be under the views, at the usual size of
    /// the text and with large text: the window stays as it was, the line is read whole, and the two
    /// buttons that end the crop are there.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_crop_in_a_small_window_flow() {
        crate::PRETENDED.set(Some(false));
        let (ui, root) = window_with_the_bar("pt");
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.is_some()
        });
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        crate::on_key(&ui, gdk::Key::r, gdk::ModifierType::empty());
        settle(500);
        let photo = root.join("cull-00.jpg");
        let line = |name: &str| {
            let is = |n: &str| name == n || name == "todas";
            ui.slow.replace(is("sem-placa").then(crate::by_processor));
            ui.marks_below.borrow_mut().clear();
            if is("pasta-travada") {
                ui.marks_below.borrow_mut().push(crate::MarksBelow {
                    refused: vec![root.clone()],
                    view: None,
                    there: Duration::ZERO,
                });
            }
            ui.overtaken.borrow_mut().clear();
            if is("nao-lida") {
                let file = EditsFile::new(&photo, &data_dir());
                ui.overtaken.borrow_mut().push(file);
            }
            crate::say_kept(&ui);
        };
        let within = |w: &gtk::Widget| {
            // in the panel, and not behind the line under it
            let b = w.compute_bounds(&ui.crop.tabs).unwrap();
            w.is_mapped() && b.height() > 0.0 && b.y() + b.height() <= ui.crop.tabs.height() as f32
        };
        let mut wrong = vec![];
        for name in ["nenhuma", "sem-placa", "pasta-travada", "nao-lida", "todas"] {
            line(name);
            for percent in [100, 150] {
                text_at(percent);
                settle(800);
                if let Ok(png) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                    picture(&ui.window, format!("{png}-{name}-{percent}.png").as_ref());
                }
                let size = (ui.window.width(), ui.window.height());
                if size.1 != 768 {
                    wrong.push(format!("{name} {percent}%: the window is {size:?}"));
                }
                let text = &ui.kept_text;
                let needs = text.measure(gtk::Orientation::Vertical, text.width()).0;
                let seen = text.parent().and_then(|v| v.parent()).unwrap().height();
                // 120 is what there is of the line at once: beyond it the line scrolls
                if name != "nenhuma" && (!text.is_mapped() || seen < needs.min(120)) {
                    wrong.push(format!("{name} {percent}%: {seen} of the {needs} of the line"));
                }
                for (b, what) in [(&ui.crop.cancel, "Cancelar"), (&ui.crop.done, "Aplicar")] {
                    if !within(b.upcast_ref()) {
                        wrong.push(format!("{name} {percent}%: {what} is not in the panel"));
                    }
                }
            }
            text_at(100);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The crop tool with more of it below: it opens at its top whatever was scrolled the last time, the Tab brings to
    /// sight what it goes to, down the panel and along each row, and in the lowest window there is the two buttons are in sight.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_crop_that_scrolls_flow() {
        crate::PRETENDED.set(Some(true));
        let (ui, _root) = window_with_the_bar("pt");
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.is_some()
        });
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        text_at(150);
        let panel = ui.crop.angle.ancestor(gtk::ScrolledWindow::static_type());
        let panel = panel.and_downcast::<gtk::ScrolledWindow>().unwrap();
        let page = panel.vadjustment();
        let open = || {
            crate::on_key(&ui, gdk::Key::r, gdk::ModifierType::empty());
            settle(800);
            wait(
                "the row of Girar below, at least",
                Duration::from_secs(20),
                || page.upper() - page.page_size() > 30.0,
            );
        };
        let mut wrong = vec![];
        let revelar = || ui.crop.tabs.set_visible_child_name("revelar");
        let ways: [(&str, &dyn Fn()); 3] = [
            ("Cancelar", &|| ui.crop.cancel.emit_clicked()),
            ("Aplicar", &|| ui.crop.done.emit_clicked()),
            ("Revelar", &revelar),
        ];
        for (way, leave) in ways {
            open();
            page.set_value(page.upper());
            settle(300);
            assert!(page.value() > 0.0);
            leave();
            settle(500);
            assert!(!ui.crop.tools.is_visible(), "{way} leaves the crop");
            open();
            if page.value() != 0.0 {
                wrong.push(format!("left by {way}, it opens {} down", page.value()));
            }
            ui.crop.cancel.emit_clicked();
            settle(500);
        }

        // the Tab, from the first tool to the last button
        open();
        page.set_value(0.0);
        settle(1000);
        let within = |w: &gtk::Widget, of: &gtk::Widget| {
            let b = w.compute_bounds(of).unwrap();
            w.is_mapped() && b.y() >= 0.0 && b.y() + b.height() <= of.height() as f32
        };
        let order: Vec<gtk::Widget> = [
            ui.crop.turn.upcast_ref::<gtk::Widget>(),
            ui.crop.mirror.upcast_ref(),
        ]
        .into_iter()
        .chain([ui.crop.cancel.upcast_ref(), ui.crop.done.upcast_ref()])
        .cloned()
        .collect();
        assert!(
            !within(&order[0], panel.upcast_ref()),
            "Girar is in sight before the Tab"
        );
        // where it is, whatever was scrolled
        let place = |w: &gtk::Widget| {
            let b = w.compute_bounds(&ui.crop.tabs).unwrap();
            let down = if w.is_ancestor(&panel) {
                page.value() as f32
            } else {
                page.upper() as f32
            };
            (b.y() + down, b.height(), b.x())
        };
        ui.crop.ratio.grab_focus();
        let mut from = place(ui.crop.ratio.upcast_ref());
        let mut stops = vec![];
        while stops.len() < 40 && stops.last() != order.last() {
            ui.window.child_focus(gtk::DirectionType::TabForward);
            settle(100);
            let at = gtk::prelude::GtkWindowExt::focus(&ui.window).unwrap();
            let of: &gtk::Widget = if at.is_ancestor(&panel) {
                panel.upcast_ref()
            } else {
                ui.crop.tabs.upcast_ref()
            };
            // the panel glides there, and a display nobody looks at draws little
            wait("what has the focus, in sight", Duration::from_secs(10), || {
                within(&at, of)
            });
            let to = place(&at);
            let row = to.0 < from.0 + from.1 && from.0 < to.0 + to.1;
            if (row && to.2 <= from.2) || (!row && to.0 < from.0) {
                wrong.push(format!("the Tab goes back, from {from:?} to {to:?}"));
            }
            from = to;
            stops.push(at);
        }
        println!(
            "PROOF {} stops of the Tab, the panel {} down",
            stops.len(),
            page.value()
        );
        let last = stops.len().saturating_sub(order.len());
        if stops[last..] != order[..] || page.value() == 0.0 {
            wrong.push(format!("the Tab ends by {:?}", &stops[last..]));
        }
        // every tool after «Original», and the two buttons
        if stops.len() != 15 {
            wrong.push(format!("the Tab stops {} times: {stops:?}", stops.len()));
        }

        // the lowest window
        for percent in [100, 150] {
            text_at(percent);
            ui.window.set_default_size(1134, 100);
            settle(2000);
            println!(
                "PROOF at {percent}% the lowest window is {} high",
                ui.window.height()
            );
            for (b, what) in [(&ui.crop.cancel, "Cancelar"), (&ui.crop.done, "Aplicar")] {
                if !within(b.upcast_ref(), ui.crop.tabs.upcast_ref()) {
                    wrong.push(format!("{percent}%, the lowest window: {what} is out of sight"));
                }
            }
            if ui.window.height() >= 768 {
                wrong.push(format!(
                    "{percent}%: the lowest window is {} high",
                    ui.window.height()
                ));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The pointer and its wheel, sent as the browser of the display of a test would.
    struct Pointer(std::os::unix::net::UnixStream);

    impl Pointer {
        /// To be there before anything is drawn: the server does not take a browser that comes later.
        fn new() -> Self {
            use std::io::{Read, Write};
            let socket = PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap()).join("http");
            let mut stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
            stream
                .write_all(
                    b"GET /socket HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost\r\nUpgrade: websocket\r\n\
                    Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                    Sec-WebSocket-Protocol: broadway\r\nSec-WebSocket-Version: 13\r\n\r\n",
                )
                .unwrap();
            let mut answer = vec![];
            while !answer.ends_with(b"\r\n\r\n") {
                answer.push(0);
                stream
                    .read_exact(answer.last_mut().map(std::slice::from_mut).unwrap())
                    .unwrap();
            }
            let mut pointer = Pointer(stream);
            // the size of the screen, and its scale
            pointer.say(12, &[1024, 768, 1]).unwrap();
            let mut browser = Pointer(pointer.0.try_clone().unwrap());
            std::thread::spawn(move || while browser.answer().is_some() {});
            pointer
        }

        /// One event: its kind, a serial and a time that say nothing, and the rest.
        fn say(&mut self, event: i32, rest: &[i32]) -> std::io::Result<()> {
            use std::io::Write;
            let words = [&[event, 0, 0], rest].concat();
            let mut frame = vec![0x82, 0x80 | (words.len() * 4) as u8, 0, 0, 0, 0];
            words.iter().for_each(|w| frame.extend(w.to_be_bytes()));
            self.0.write_all(&frame)
        }

        /// Reads one message of the server and answers it, or no window draws again. None when the server is gone.
        fn answer(&mut self) -> Option<()> {
            use std::io::Read;
            let mut read = |n: usize| {
                let mut bytes = vec![0; n];
                self.0.read_exact(&mut bytes).ok().map(|_| bytes)
            };
            let long = |bytes: Vec<u8>| bytes.iter().fold(0, |n, b| n << 8 | *b as usize);
            let n = match read(2)?[1] & 127 {
                126 => long(read(2)?),
                127 => long(read(8)?),
                n => n as usize,
            };
            let message = read(n)?;
            let two = |at: usize| u16::from_le_bytes([message[at], message[at + 1]]) as i32;
            let four = |at: usize| i32::from_le_bytes(message[at..at + 4].try_into().unwrap());
            let mut at = 0;
            while at < message.len() {
                // the kind and a serial, then what each kind has
                let (kind, id) = (message[at], at + 5);
                at = id
                    + match kind {
                        // a window that is new, or that was moved or resized, is told where it is
                        2 => {
                            self.say(11, &[two(id), two(id + 2), two(id + 4), two(id + 6), two(id + 8)])
                                .ok()?;
                            10
                        }
                        8 => {
                            let (moved, sized) = (message[id + 2] & 1 != 0, message[id + 2] & 2 != 0);
                            let size = id + 3 + if moved { 4 } else { 0 };
                            if sized {
                                self.say(11, &[two(id), 0, 0, two(size), two(size + 2)]).ok()?;
                            }
                            size - id + if sized { 4 } else { 0 }
                        }
                        3..=7 | 12 => 2,
                        9 => 4,
                        0 => 3,
                        1 | 10 | 11 => 0,
                        13 => 8 + four(id + 4) as usize,
                        14 => 4,
                        15 => 6 + 4 * four(id + 2) as usize,
                        16 => {
                            self.say(14, &[two(id), four(id + 2)]).ok()?;
                            6
                        }
                        _ => panic!("the display says {kind}"),
                    };
            }
            Some(())
        }

        /// One notch of the wheel over the middle of `w`, down.
        fn wheel(&mut self, w: &impl IsA<gtk::Widget>) {
            let at = w.compute_bounds(&w.root().unwrap()).unwrap().center();
            let (x, y) = (at.x() as i32, at.y() as i32);
            // the first window twice, the place twice, the keys held; and it came in, moved, turned the wheel
            let place = [1, 1, x, y, x, y, 0];
            self.say(0, &[&place[..], &[0]].concat()).unwrap();
            self.say(2, &place).unwrap();
            self.say(6, &[&place[..], &[1]].concat()).unwrap();
            settle(600);
        }
    }

    /// The wheel over a bar scrolls the panel and leaves the value, in the crop tool as in the Revelar tab, and with
    /// nothing to scroll too: who wants to see what is below does not change the photo by it.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own"]
    fn the_wheel_over_the_bars_flow() {
        crate::PRETENDED.set(Some(true));
        // SAFETY: nothing else runs yet. With a browser there the server falls on what cairo draws.
        unsafe { std::env::set_var("GSK_RENDERER", "broadway") };
        let mut pointer = Pointer::new();
        let (ui, _root) = window_with_the_bar("pt");
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.is_some()
        });
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        text_at(150);
        settle(800);
        // the bar's value, how far its panel is scrolled, and how far it can be
        let at = |bar: &gtk::Scale| {
            let panel = bar.ancestor(gtk::ScrolledWindow::static_type());
            let page = panel
                .and_downcast::<gtk::ScrolledWindow>()
                .map(|p| p.vadjustment());
            let place = page.map(|a| (a.value(), a.upper() - a.page_size()));
            (bar.value(), place.unwrap_or_default())
        };
        let mut wrong = vec![];
        let mut turn = |what: &str, bar: &gtk::Scale, room: bool| {
            if let Some(panel) = bar.ancestor(gtk::ScrolledWindow::static_type()) {
                panel
                    .downcast::<gtk::ScrolledWindow>()
                    .unwrap()
                    .vadjustment()
                    .set_value(0.0);
                settle(300);
            }
            let before = at(bar);
            pointer.wheel(bar);
            let after = at(bar);
            println!("PROOF {what}: {before:?} to {after:?}");
            if after.0 != before.0 || (after.1.0 > 0.0) != room || (before.1.1 > 0.0) != room {
                wrong.push(format!("{what}: {before:?} to {after:?}"));
            }
        };
        let mapped = |s: &&crate::Slider| {
            let place = s.scale.compute_bounds(&ui.crop.tabs);
            s.scale.is_mapped() && place.is_some_and(|b| b.y() > 20.0 && b.y() < 300.0)
        };
        turn("Revelar", &ui.sliders.iter().find(mapped).unwrap().scale, true);
        crate::on_key(&ui, gdk::Key::r, gdk::ModifierType::empty());
        settle(800);
        let bars: Vec<_> = std::iter::once(&ui.crop.angle)
            .chain(ui.crop.bars.iter().map(|b| &b.0))
            .collect();
        for (n, bar) in bars.iter().enumerate() {
            turn(&format!("Recortar, with more below, bar {n}"), bar, true);
        }
        ui.slow.take();
        crate::say_kept(&ui);
        text_at(100);
        settle(800);
        for (n, bar) in bars.iter().enumerate() {
            turn(&format!("Recortar, all in sight, bar {n}"), bar, false);
        }
        // the wheel still arrives: those that did nothing were not lost
        text_at(150);
        ui.slow.replace(Some(crate::by_processor()));
        crate::say_kept(&ui);
        settle(800);
        turn("Recortar, with more below again", bars[0], true);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The size of the text chosen in the system, in every view and at once with the window open: all of it grows, none of it
    /// has less room than it needs, and no view makes the window wider than its bar does. What the settings of KoemaOS say
    /// comes before what the desktop says.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_large_text_flow() {
        large_text(1.25);
    }

    /// The same where the desktop asks for nothing: what was hidden kept the large size there.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_large_text_over_the_usual_flow() {
        large_text(1.0);
    }

    /// `asked`: how many times larger than usual the desktop asks the text to be.
    fn large_text(asked: f64) {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 12);
        let koema = glib::user_config_dir().join("koema");
        std::fs::create_dir_all(&koema).unwrap();
        let desktop = glib::user_config_dir().join("gtk-4.0/settings.ini");
        std::fs::create_dir_all(desktop.parent().unwrap()).unwrap();
        std::fs::write(
            desktop,
            format!(
                "[Settings]\ngtk-enable-animations=0\ngtk-xft-dpi={}\n",
                96.0 * 1024.0 * asked
            ),
        )
        .unwrap();
        gtk::init().unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        ui.window.set_default_size(1134, 768);
        let key = |k: gdk::Key, mods| crate::on_key(&ui, k, mods);
        let no = gdk::ModifierType::empty();
        let select = |n: u32| {
            ui.library.selection.unselect_all();
            (0..n).for_each(|i| _ = ui.library.selection.select_item(i, false));
        };
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 12
        });
        let exported: RefCell<Option<gtk::Window>> = RefCell::default();
        type View<'a> = (&'a str, Box<dyn Fn() + 'a>);
        let views: [View; 11] = [
            (
                "biblioteca",
                Box::new(|| {
                    select(2);
                    ui.library.say(&crate::i18n::gettext(
                        "Selecione duas ou mais fotos para exportar de uma vez.",
                    ))
                }),
            ),
            (
                "revelar",
                Box::new(|| {
                    crate::set_mode(&ui, crate::simple::Mode::Pro);
                    crate::open_photo(&ui, root.join("cull-00.jpg"));
                    wait("the photo", Duration::from_secs(60), || {
                        ui.arrived.get() == ui.opening.get()
                            && ui.stack.visible_child_name().as_deref() == Some("foto")
                    });
                    ui.notice.set_visible(false);
                }),
            ),
            (
                "revelar-aviso",
                Box::new(|| {
                    crate::show_notice(
                        &ui,
                        &crate::i18n::gettext(
                            "Os ajustes guardados desta foto não puderam ser lidos, e ela abre sem eles. O arquivo antigo foi guardado no mesmo lugar, com .unread no nome.",
                        ),
                    )
                }),
            ),
            (
                "revelar-paineis",
                Box::new(|| {
                    ui.notice.set_visible(false);
                    each(ui.right.upcast_ref(), &|w| {
                        if let Some(e) = w.downcast_ref::<gtk::Expander>() {
                            e.set_expanded(true)
                        }
                    });
                    settle(500);
                    each(ui.right.upcast_ref(), &|w| {
                        if let Some(s) = w.downcast_ref::<gtk::ScrolledWindow>() {
                            s.vadjustment().set_value(900.0)
                        }
                    });
                }),
            ),
            (
                "exportar",
                Box::new(|| _ = exported.replace(crate::export_dialog(&ui))),
            ),
            (
                "revelar-recortar",
                Box::new(|| {
                    exported.take().unwrap().close();
                    ui.notice.set_visible(false);
                    _ = key(gdk::Key::r, no)
                }),
            ),
            (
                "simples",
                Box::new(|| {
                    crate::end_crop(&ui, false);
                    crate::set_mode(&ui, crate::simple::Mode::Simple)
                }),
            ),
            (
                "triagem",
                Box::new(|| {
                    crate::set_mode(&ui, crate::simple::Mode::Pro);
                    crate::show_view(&ui, true);
                    select(0);
                    key(gdk::Key::c, no);
                    wait("the picture", Duration::from_secs(60), || ui.cull.picture_ready());
                }),
            ),
            (
                "comparar",
                Box::new(|| {
                    key(gdk::Key::Escape, no);
                    select(2);
                    key(gdk::Key::C, gdk::ModifierType::SHIFT_MASK);
                    wait("the pictures", Duration::from_secs(60), || {
                        ui.compare.fitted_ready()
                    });
                }),
            ),
            (
                "survey",
                Box::new(|| {
                    key(gdk::Key::Escape, no);
                    crate::show_view(&ui, true);
                    select(4);
                    key(gdk::Key::n, no);
                    wait("the pictures", Duration::from_secs(60), || {
                        ui.survey.pictures_ready()
                    });
                }),
            ),
            (
                "fim",
                Box::new(|| {
                    key(gdk::Key::Escape, no);
                    crate::show_view(&ui, true)
                }),
            ),
        ];
        let dpi = || gtk::Settings::default().unwrap().gtk_xft_dpi();
        let mut wrong = vec![];
        // the size of a text of the sheet, in pixels
        let size = || {
            settle(300);
            font_size(&label_in(ui.view_buttons[0].upcast_ref()).expect("its label"))
        };
        let desktop = size();
        for said in [Some(1.0), Some(1.5), None] {
            let times = said.map_or(1.0, |scale: f64| scale / asked);
            match said {
                Some(scale) => std::fs::write(
                    koema.join("appearance.toml"),
                    format!("[accessibility]\ntext_scale = {scale:?}\n"),
                )
                .unwrap(),
                None => std::fs::remove_file(koema.join("appearance.toml")).unwrap(),
            }
            settle(1500);
            if (size() / desktop - times).abs() > 0.02 {
                wrong.push(format!("{said:?}: {} and not {} px", size(), desktop * times));
            }
        }
        for (view, go) in &views {
            std::fs::write(
                koema.join("appearance.toml"),
                "[accessibility]\ntext_scale = 1.0\n",
            )
            .unwrap();
            wait("the text as it was", Duration::from_secs(20), || {
                dpi() == 96 * 1024
            });
            go();
            let mut normal: Vec<(String, bool, bool, f64)> = vec![];
            let mut size = (0, 0);
            for (n, scale) in [("100", 1.0), ("150", 1.5)] {
                std::fs::write(
                    koema.join("appearance.toml"),
                    format!("[accessibility]\ntext_scale = {scale:?}\n"),
                )
                .unwrap();
                wait("the size", Duration::from_secs(20), || {
                    dpi() == (96.0 * 1024.0 * scale) as i32
                });
                settle(1200);
                if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                    let path = std::ffi::OsString::from(format!("{name}-{view}-{n}.png"));
                    match exported.borrow().as_ref() {
                        Some(dialog) => picture(dialog, &path),
                        None => picture(&ui.window, &path),
                    }
                }
                let mut now = labels(ui.window.upcast_ref());
                if let Some(dialog) = exported.borrow().as_ref() {
                    now.extend(labels(dialog.upcast_ref()));
                }
                if scale == 1.0 {
                    (normal, size) = (now, (ui.window.width(), ui.window.height()));
                    continue;
                }
                let least = header_in(ui.window.upcast_ref())
                    .unwrap()
                    .measure(gtk::Orientation::Horizontal, -1)
                    .0;
                if ui.window.width() > size.0.max(least) || ui.window.height() > size.1 {
                    wrong.push(format!(
                        "{view}: the window goes from {size:?} to {:?}, and its bar needs {least}",
                        (ui.window.width(), ui.window.height())
                    ));
                }
                for (text, cut, short, wide) in now {
                    // also what was not on the screen when the size last changed
                    let was: Vec<f64> = normal
                        .iter()
                        .filter(|n| n.0 == text && n.3 > 0.0)
                        .map(|n| n.3)
                        .collect();
                    if wide > 0.0
                        && !was.is_empty()
                        && was.iter().all(|was| (wide - was * 1.5).abs() > 3.0 + was * 0.1)
                    {
                        wrong.push(format!("{view}: {text:?} goes from {was:?} to {wide} px"));
                    }
                    if short || cut && !normal.iter().any(|n| n.0 == text && n.1) {
                        wrong.push(format!(
                            "{view}: {text:?} {}",
                            if short { "has less than it needs" } else { "is cut" }
                        ));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// The same in what opens over the window: the palette, the menus and the small windows. None is larger than a small
    /// screen, and no text in them is cut or has less than it needs.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_large_text_in_the_small_windows_flow() {
        // in the language of whoever runs it
        let (ui, root) = window_with_the_bar("pt");
        ui.window.set_default_size(1134, 768);
        crate::set_mode(&ui, crate::simple::Mode::Pro);
        let menu = menu_button(ui.window.upcast_ref()).unwrap();
        let photo = context_popover();
        photo.set_parent(&ui.view_buttons[0].parent().unwrap());
        let windows = || {
            let all = gtk::Window::list_toplevels().into_iter();
            all.filter_map(|w| w.downcast::<gtk::Window>().ok())
                .filter(|w| w.is_mapped() && *w != ui.window)
                .collect::<Vec<_>>()
        };
        let act = |name: &str| gio::prelude::ActionGroupExt::activate_action(&ui.window, name, None);
        let shut = || windows().iter().for_each(|w| w.close());
        type Opened<'a> = (&'a str, Box<dyn Fn() + 'a>, Box<dyn Fn() + 'a>);
        let all: [Opened; 10] = [
            (
                "paleta",
                Box::new(|| ui.palette.toggle()),
                Box::new(|| ui.palette.close()),
            ),
            ("menu", Box::new(|| menu.popup()), Box::new(|| menu.popdown())),
            (
                "menu-da-foto",
                Box::new(|| photo.popup()),
                Box::new(|| photo.popdown()),
            ),
            ("sobre", Box::new(|| act("about")), Box::new(shut)),
            ("copiar", Box::new(|| act("copy-edits")), Box::new(shut)),
            ("predefinicao", Box::new(|| act("save-preset")), Box::new(shut)),
            ("prova-de-papel", Box::new(|| act("proof-window")), Box::new(shut)),
            (
                "renomear",
                Box::new(|| crate::copy::rename_dialog(&ui, 0).unwrap().present()),
                Box::new(shut),
            ),
            (
                "apagar",
                Box::new(|| crate::copy::delete_dialog(&ui, 0).unwrap().present()),
                Box::new(shut),
            ),
            (
                "fechar-exportando",
                Box::new(|| assert!(crate::batch_export::ask_before_closing(&ui))),
                Box::new(shut),
            ),
        ];
        // a preset with a long name, and an export that goes on
        let preset = revela_ajustes::Preset::new(
            "Retrato no fim da tarde com luz de janela",
            &revela_ajustes::Edits {
                exposure: 0.4,
                ..Default::default()
            },
            &revela_ajustes::Section::ALL,
        );
        ui.presets.borrow_mut().push((root.join("p.toml"), preset));
        ui.exporting.borrow_mut().push(Default::default());
        // a change, for there to be something to copy
        crate::changed(
            &ui,
            revela_ajustes::Edits {
                exposure: 0.4,
                ..Default::default()
            },
        );
        settle(500);
        let mut wrong = vec![];
        for (what, open, close) in &all {
            let mut normal = vec![];
            for percent in [100, 150] {
                text_at(percent);
                open();
                settle(1200);
                if *what == "paleta" {
                    // its list is laid out some frames after it opens, and a busy machine draws few
                    wait("the palette", Duration::from_secs(20), || {
                        ui.palette.root.width() > 0
                    });
                    settle(300);
                }
                let over: Vec<gtk::Widget> = match *what {
                    "paleta" => vec![ui.palette.root.clone().upcast()],
                    "menu" => vec![menu.popover().unwrap().upcast()],
                    "menu-da-foto" => vec![photo.clone().upcast()],
                    _ => windows().into_iter().map(|w| w.upcast()).collect(),
                };
                let now: Vec<_> = over.iter().flat_map(labels).collect();
                let size = over.first().map_or((0, 0), |w| (w.width(), w.height()));
                println!("PROOF {what} {percent}%: {} texts, {size:?}", now.len());
                if let Ok(name) = std::env::var("REVELA_PROBE_PNG_WINDOW") {
                    let of = if windows().is_empty() {
                        ui.window.upcast_ref()
                    } else {
                        &over[0]
                    };
                    picture(
                        of,
                        &std::ffi::OsString::from(format!("{name}-{what}-{percent}.png")),
                    );
                }
                // the height of the screen of this proof; a lower one is below
                if over.len() != 1 || now.is_empty() || size.0 > 1280 || size.1 > 768 {
                    wrong.push(format!(
                        "{what} {percent}%: {} open, {} texts, {size:?}",
                        over.len(),
                        now.len()
                    ));
                }
                for (text, cut, short, _) in &now {
                    if *short || *cut && !normal.contains(text) {
                        wrong.push(format!("{what} {percent}%: {text:?} short {short}, cut {cut}"));
                    }
                    if *cut {
                        normal.push(text.clone());
                    }
                }
                // nor is any under the bar that scrolls it
                let under = RefCell::new(vec![]);
                each(over.first().unwrap_or(ui.window.upcast_ref()), &|w| {
                    let Some(l) = w.downcast_ref::<gtk::Label>().filter(|l| l.is_mapped()) else {
                        return;
                    };
                    let Some(view) = l.ancestor(gtk::Viewport::static_type()) else {
                        return;
                    };
                    let at = l.compute_bounds(&view).unwrap();
                    if at.x() + at.width() > view.width() as f32 + 0.5 {
                        under
                            .borrow_mut()
                            .push(format!("{what} {percent}%: {:?} goes under the bar", l.text()));
                    }
                });
                wrong.append(&mut under.borrow_mut());
                close();
                settle(600);
            }
        }
        // the lists scroll only on a screen that the window does not fit; it is asked before the window is there
        for (what, make, small) in [
            (
                "copiar",
                (|ui| asked(ui, crate::copy::copy_dialog)) as fn(&Rc<crate::Ui>) -> gtk::Window,
                false,
            ),
            (
                "predefinicao",
                |ui| asked(ui, crate::copy::save_preset_dialog),
                true,
            ),
        ] {
            for (screen, scrolls) in [(1080, false), (720, small)] {
                let window = make(&ui);
                let list = RefCell::new(None);
                each(window.upcast_ref(), &|w| {
                    if let Some(s) = w.downcast_ref::<gtk::ScrolledWindow>() {
                        *list.borrow_mut() = Some(s.clone());
                    }
                });
                let list = list.take().unwrap();
                crate::copy::fit(&list, screen);
                window.present();
                settle(600);
                let (tall, a) = (window.height(), list.vadjustment());
                let is = format!(
                    "{what} on {screen}: {tall} tall, the list {} of {}",
                    a.page_size(),
                    a.upper()
                );
                println!("PROOF {is}");
                if tall > screen || (a.upper() > a.page_size()) != scrolls {
                    wrong.push(is);
                }
                window.close();
                settle(300);
            }
        }
        text_at(100);
        photo.unparent();
        ui.exporting.borrow_mut().clear();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        super::probe::close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The Library in the window, with a desktop that can change under it. A change the window never comes back from ends
    /// the test by itself.
    fn window_under_a_desktop() -> (Rc<crate::Ui>, gtk::Settings, PathBuf) {
        let root = PathBuf::from(std::env::var("REVELA_PROBE_PHOTOS").expect("REVELA_PROBE_PHOTOS"));
        make_plain(&root, 2);
        gtk::init().unwrap();
        // followed from the start-up on
        std::fs::create_dir_all(glib::user_config_dir().join("koema")).unwrap();
        crate::theme::start();
        crate::i18n::init();
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 2
        });
        settle(400);
        // from here, and not with the start-up, which takes longer on a busy machine
        std::thread::spawn(|| {
            // several times what the whole test takes
            std::thread::sleep(Duration::from_secs(60));
            eprintln!("panicked: the window stopped answering");
            std::process::exit(101);
        });
        (ui, gtk::Settings::default().unwrap(), root)
    }

    fn size_on_screen(ui: &crate::Ui) -> f64 {
        settle(400);
        font_size(&label_in(ui.view_buttons[0].upcast_ref()).expect("its label"))
    }

    /// The desktop changes the size of the text with the program open, once: the text follows.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_desktop_changes_the_size_while_open_flow() {
        let (ui, desktop, root) = window_under_a_desktop();
        let normal = size_on_screen(&ui);
        desktop.set_gtk_xft_dpi(96 * 1024 * 3 / 2);
        let now = size_on_screen(&ui);
        assert!(
            (now / normal - 1.5).abs() < 0.02,
            "{now} and not {}",
            normal * 1.5
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The desktop changes the size again and again and back, also with no time between, and its light and dark; then with
    /// a size and a theme chosen in Koema, which stay. After each the changes come to an end.
    #[test]
    #[ignore = "a proof for the script, needs a display of its own and a GPU"]
    fn the_desktop_changes_twice_and_back_flow() {
        let (ui, desktop, root) = window_under_a_desktop();
        let told = Rc::new(Cell::new(0));
        for name in ["gtk-xft-dpi", "gtk-interface-color-scheme"] {
            let told = told.clone();
            desktop.connect_notify_local(Some(name), move |_, _| told.set(told.get() + 1));
        }
        let normal = size_on_screen(&ui);
        let mut wrong = vec![];
        let mut check = |what: &str, times: f64| {
            let now = size_on_screen(&ui);
            if (now / normal - times).abs() > 0.02 {
                wrong.push(format!("{what}: {now} and not {}", normal * times));
            }
            let so_far = told.get();
            settle(400);
            if told.get() != so_far {
                wrong.push(format!(
                    "{what}: still changing, {} times more",
                    told.get() - so_far
                ));
            }
        };
        let dpi = |scale: f64| desktop.set_gtk_xft_dpi((96.0 * 1024.0 * scale) as i32);
        for scale in [1.5, 2.0, 1.0] {
            dpi(scale);
            check(&format!("the desktop's {scale}"), scale);
        }
        [1.5, 2.0, 1.0, 1.25].into_iter().for_each(dpi);
        check("four with no time between", 1.25);
        for scheme in [
            gtk::InterfaceColorScheme::Light,
            gtk::InterfaceColorScheme::Dark,
            gtk::InterfaceColorScheme::Light,
        ] {
            desktop.set_gtk_interface_color_scheme(scheme);
            check("light and dark", 1.25);
        }
        std::fs::write(
            glib::user_config_dir().join("koema/appearance.toml"),
            "[accessibility]\ntext_scale = 1.5\n",
        )
        .unwrap();
        settle(1500);
        check("Koema's size", 1.5);
        for scale in [2.0, 1.0] {
            dpi(scale);
            check("the desktop's size under Koema's", 1.5);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        close(&ui);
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
        let app = gtk::Application::builder()
            .application_id("org.koema.Revela.Probe")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let ui = crate::build(&app);
        let no = gdk::ModifierType::empty();
        let key = |k: gdk::Key| crate::on_key(&ui, k, no);
        let photo = |i: usize| root.join(format!("cull-{i:02}.jpg"));
        let marks_of = |i: usize| EditsFile::new(&photo(i), &data_dir()).load_marks().unwrap();
        crate::show_view(&ui, true);
        wait("the grid", Duration::from_secs(60), || {
            ui.library.store.n_items() == 50
        });

        // Library to Cull: nothing selected, so the whole grid; the arrows walk without marking
        ui.library.selection.unselect_all();
        assert_eq!(key(gdk::Key::c), glib::Propagation::Stop);
        assert!(crate::in_cull(&ui));
        assert_eq!(ui.cull.place(), Some((1, 50)));
        wait("the first picture", Duration::from_secs(60), || {
            ui.cull.picture_ready()
        });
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
            assert_eq!(
                ui.cull.place(),
                Some(((i + 2).min(50), 50)),
                "after the mark on photo {i}"
            );
        }
        println!(
            "PROOF 50 photos marked by keys in the Cull in {:?}",
            started.elapsed()
        );
        for i in 0..50 {
            let expected = match i % 5 {
                0 => Marks {
                    stars: 5,
                    ..Marks::default()
                },
                1 => Marks {
                    flag: Flag::Picked,
                    ..Marks::default()
                },
                2 => Marks {
                    flag: Flag::Rejected,
                    ..Marks::default()
                },
                3 => Marks {
                    label: Some(Label::Green),
                    ..Marks::default()
                },
                _ => Marks {
                    stars: 3,
                    ..Marks::default()
                },
            };
            assert_eq!(marks_of(i), expected, "photo {i}");
        }
        println!("PROOF the marks of the 50 photos read back from their files");
        // Esc: back to the grid, with the last photo seen selected; the rejected 10 are hidden again
        assert_eq!(key(gdk::Key::Escape), glib::Propagation::Stop);
        assert!(crate::in_library(&ui) && !crate::in_cull(&ui));
        wait("the grid again", Duration::from_secs(60), || {
            ui.library.store.n_items() == 40 && ui.library.selected_paths() == [photo(49)]
        });
        println!(
            "PROOF Esc back to the Library: 40 shown (10 rejected hidden), the last photo seen selected"
        );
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
        wait("the photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.as_deref() == Some(photo(0).as_path())
        });
        assert!(!crate::in_library(&ui));
        assert_eq!(ui.strip.items().len(), 40);
        assert!(ui.strip.root.is_visible());
        wait("the strip's thumbnails", Duration::from_secs(60), || {
            ui.strip.pictured() >= 5
        });
        let second = ui.strip.neighbour(1).unwrap();
        assert_eq!(ui.strip.neighbour(-1), None);
        key(gdk::Key::Left);
        settle(300);
        assert_eq!(
            ui.state.borrow().photo.as_deref(),
            Some(photo(0).as_path()),
            "no step back from the first"
        );
        key(gdk::Key::Right);
        wait("the next photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.as_deref() == Some(second.as_path())
        });
        key(gdk::Key::Left);
        wait("the first photo again", Duration::from_secs(60), || {
            ui.state.borrow().photo.as_deref() == Some(photo(0).as_path())
        });
        // marks in Revelar: written, shown on the strip, no step
        key(gdk::Key::_2);
        assert_eq!(marks_of(0).stars, 2);
        assert_eq!(ui.strip.items()[0].marks.stars, 2);
        assert_eq!(ui.state.borrow().photo.as_deref(), Some(photo(0).as_path()));
        // a slider with the focus keeps its arrows
        let scale = ui.sliders[1].scale.clone();
        scale.grab_focus();
        assert_eq!(
            key(gdk::Key::Right),
            glib::Propagation::Proceed,
            "a focused slider keeps its arrows"
        );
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
        wait("Revelar on the last photo seen", Duration::from_secs(60), || {
            ui.state.borrow().photo.as_deref() == Some(second.as_path())
        });
        assert_eq!(marks_of(0).flag, Flag::Picked);
        assert_eq!(
            ui.strip.items()[0].marks.flag,
            Flag::Picked,
            "the strip learns what the Cull marked"
        );

        // a photo from outside the Library: the strip is its own folder (the rejected one kept in)
        let rejected = photo(2);
        crate::open(&ui, rejected.clone());
        wait("the folder's strip", Duration::from_secs(60), || {
            ui.strip.items().len() == 41
        });
        assert!(ui.strip.items().iter().any(|i| i.path == rejected));
        wait("the rejected photo", Duration::from_secs(60), || {
            ui.state.borrow().photo.as_deref() == Some(rejected.as_path())
        });
        println!(
            "PROOF the strip and the Cull hold: Library sequence (40), arrows, marks, T, Cull from Revelar, folder strip (41)"
        );
        close(&ui);
        let _ = std::fs::remove_dir_all(&root);
    }
}
