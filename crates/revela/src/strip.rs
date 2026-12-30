//! The strip of Revelar: a row of thumbnails under the photo, the photos of the same sequence (the
//! Library's folder, order and filters when the photo came from there; else the photo's own folder). The
//! open photo is marked and kept in view; a click opens another; the marks show as in the grid. The
//! walking itself is [`crate::sequence::Sequence`]; this file only shows it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::{gdk, gio, glib, prelude::*};
use gtk4 as gtk;
use revela_ajustes::Marks;
use serde::{Deserialize, Serialize};

use crate::library::{self, Item};
use crate::library_view::{Loader, Tile};
use crate::sequence::Sequence;

/// The picture's square in a tile, in logical pixels: our own design, a little over the height of the
/// two lines of text under the photo, so the strip stays a quiet band and not a second grid.
const EDGE: i32 = 80;

/// The tile and its row of the list: what the strip made for one photo, and the photo it shows now.
struct Slot {
    row: gtk::ListItem,
    tile: Tile,
    path: RefCell<Option<PathBuf>>,
}

/// What Revela remembers of the strip: whether the person keeps it shown.
#[derive(Serialize, Deserialize)]
struct Config {
    shown: bool,
}

/// Whether the person wants the strip shown: yes when nothing was said.
pub fn load_shown(file: &Path) -> bool {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| toml::from_str::<Config>(&t).ok())
        .is_none_or(|c| c.shown)
}

fn save_shown(file: &Path, shown: bool) -> std::io::Result<()> {
    library::write_whole(
        file,
        toml::to_string(&Config { shown })
            .expect("a flag serialises")
            .as_bytes(),
    )
}

/// What the window does with the photo whose thumbnail was clicked.
type Picker = Box<dyn Fn(PathBuf)>;

pub struct Strip {
    /// The whole strip, shown or hidden as a unit.
    pub root: gtk::ScrolledWindow,
    list: gtk::ListView,
    store: gio::ListStore,
    selection: gtk::SingleSelection,
    seq: RefCell<Option<Sequence>>,
    /// Where each photo is in the sequence.
    index: RefCell<HashMap<PathBuf, usize>>,
    slots: RefCell<Vec<Rc<Slot>>>,
    loader: Loader,
    pending: RefCell<HashMap<PathBuf, Arc<AtomicBool>>>,
    failed: RefCell<HashSet<PathBuf>>,
    config: PathBuf,
    /// The person's choice, kept in the config file.
    wanted: Cell<bool>,
    /// True while the code moves the selection, so it does not count as a click.
    quiet: Cell<bool>,
    on_pick: RefCell<Option<Picker>>,
}

impl Strip {
    /// `config` is the file where the choice to show or hide the strip is kept.
    pub fn new(config: PathBuf) -> Rc<Strip> {
        let (done_tx, done_rx) = async_channel::unbounded();
        let loader = Loader::start(crate::library_view::cache(), done_tx);
        let store = gio::ListStore::new::<gtk::StringObject>();
        let selection = gtk::SingleSelection::new(Some(store.clone()));
        let factory = gtk::SignalListItemFactory::new();
        let list = gtk::ListView::new(Some(selection.clone()), Some(factory.clone()));
        list.set_orientation(gtk::Orientation::Horizontal);
        list.add_css_class("faixa-fotos");
        let root = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .visible(false)
            .build();
        root.add_css_class("faixa-miniaturas");
        // the tile's picture plus its padding: the list has no rows to measure before the first photo
        root.set_size_request(-1, EDGE + 18);
        root.set_tooltip_text(Some(&crate::i18n::gettext(
            "Miniaturas das fotos da sequência (T mostra ou esconde)",
        )));

        let strip = Rc::new(Strip {
            root,
            list,
            store,
            selection,
            seq: RefCell::default(),
            index: RefCell::default(),
            slots: RefCell::default(),
            loader,
            pending: RefCell::default(),
            failed: RefCell::default(),
            wanted: Cell::new(load_shown(&config)),
            config,
            quiet: Cell::new(false),
            on_pick: RefCell::default(),
        });

        let weak = Rc::downgrade(&strip);
        factory.connect_setup(move |_, obj| {
            let (Some(strip), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else {
                return;
            };
            let tile = Tile::new();
            tile.name.set_visible(false);
            tile.resize(EDGE);
            row.set_child(Some(&tile.root));
            strip.slots.borrow_mut().push(Rc::new(Slot {
                row: row.clone(),
                tile,
                path: RefCell::default(),
            }));
        });
        let weak = Rc::downgrade(&strip);
        factory.connect_bind(move |_, obj| {
            let (Some(strip), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else {
                return;
            };
            let Some(slot) = strip.slot_of(row) else { return };
            let path = row
                .item()
                .and_downcast::<gtk::StringObject>()
                .map(|s| PathBuf::from(s.string().as_str()));
            *slot.path.borrow_mut() = path.clone();
            if let Some(item) = path.and_then(|p| strip.item_at(&p)) {
                slot.tile.show(&item);
                strip.ask(item);
            }
        });
        let weak = Rc::downgrade(&strip);
        factory.connect_unbind(move |_, obj| {
            let (Some(strip), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else {
                return;
            };
            let Some(slot) = strip.slot_of(row) else { return };
            if let Some(path) = slot.path.borrow_mut().take()
                && let Some(cancel) = strip.pending.borrow_mut().remove(&path)
            {
                cancel.store(true, Ordering::Relaxed);
            }
            slot.tile.picture.clear();
        });
        let weak = Rc::downgrade(&strip);
        factory.connect_teardown(move |_, obj| {
            let (Some(strip), Some(row)) = (weak.upgrade(), obj.downcast_ref::<gtk::ListItem>()) else {
                return;
            };
            strip.slots.borrow_mut().retain(|s| &s.row != row);
        });

        // the thumbnails that come back
        let weak = Rc::downgrade(&strip);
        glib::MainContext::default().spawn_local(async move {
            while let Ok((path, thumb)) = done_rx.recv().await {
                let Some(strip) = weak.upgrade() else { break };
                strip.pending.borrow_mut().remove(&path);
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
                        let slots: Vec<Rc<Slot>> = strip.slots.borrow().clone();
                        for slot in slots
                            .iter()
                            .filter(|s| s.path.borrow().as_deref() == Some(path.as_path()))
                        {
                            slot.tile.picture.set_paintable(Some(&tex));
                        }
                    }
                    None => {
                        strip.failed.borrow_mut().insert(path);
                    }
                }
            }
        });

        // a click on a thumbnail
        let weak = Rc::downgrade(&strip);
        strip.selection.connect_selected_notify(move |sel| {
            let Some(strip) = weak.upgrade() else { return };
            if strip.quiet.get() {
                return;
            }
            let path = strip
                .seq
                .borrow()
                .as_ref()
                .and_then(|s| s.items().get(sel.selected() as usize).map(|i| i.path.clone()));
            if let (Some(path), Some(f)) = (path, strip.on_pick.borrow().as_ref()) {
                f(path);
            }
        });
        strip
    }

    /// What the window does when a thumbnail is clicked.
    pub fn on_pick(&self, f: impl Fn(PathBuf) + 'static) {
        *self.on_pick.borrow_mut() = Some(Box::new(f));
    }

    fn slot_of(&self, row: &gtk::ListItem) -> Option<Rc<Slot>> {
        self.slots.borrow().iter().find(|s| &s.row == row).cloned()
    }

    fn item_at(&self, path: &Path) -> Option<Item> {
        let at = *self.index.borrow().get(path)?;
        self.seq
            .borrow()
            .as_ref()
            .and_then(|s| s.items().get(at).cloned())
    }

    fn ask(&self, item: Item) {
        if self.pending.borrow().contains_key(&item.path) || self.failed.borrow().contains(&item.path) {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.pending
            .borrow_mut()
            .insert(item.path.clone(), cancel.clone());
        self.loader.ask(item, cancel);
    }

    /// Shows only when the person wants it and there are photos to show.
    fn refresh_visibility(&self) {
        self.root
            .set_visible(self.wanted.get() && self.seq.borrow().is_some());
    }

    /// The strip of `items`, with `current` the open photo (marked and brought into view).
    pub fn set_items(&self, items: Vec<Item>, current: &Path) {
        for cancel in self.pending.borrow_mut().drain().map(|(_, c)| c) {
            cancel.store(true, Ordering::Relaxed);
        }
        self.failed.borrow_mut().clear();
        let seq = Sequence::new(items, current);
        *self.index.borrow_mut() = seq
            .iter()
            .flat_map(|s| {
                s.items()
                    .iter()
                    .enumerate()
                    .map(|(i, item)| (item.path.clone(), i))
            })
            .collect();
        let paths: Vec<gtk::StringObject> = seq
            .iter()
            .flat_map(|s| {
                s.items()
                    .iter()
                    .map(|i| gtk::StringObject::new(&i.path.to_string_lossy()))
            })
            .collect();
        *self.seq.borrow_mut() = seq;
        self.quiet.set(true);
        self.store.splice(0, self.store.n_items(), &paths);
        self.quiet.set(false);
        self.select(current);
        self.refresh_visibility();
    }

    /// Marks `path` as the open photo and brings it into view, when it is one of the strip's.
    pub fn select(&self, path: &Path) {
        let found = self.seq.borrow_mut().as_mut().is_some_and(|s| s.go_to(path));
        let Some(at) = self.index.borrow().get(path).copied().filter(|_| found) else {
            return;
        };
        self.quiet.set(true);
        self.selection.set_selected(at as u32);
        self.quiet.set(false);
        self.list.scroll_to(at as u32, gtk::ListScrollFlags::NONE, None);
    }

    /// The photo `delta` places from the open one, `None` past the ends or with no strip.
    pub fn neighbour(&self, delta: isize) -> Option<PathBuf> {
        let seq = self.seq.borrow();
        let seq = seq.as_ref()?;
        seq.neighbour(delta).map(|i| seq.items()[i].path.clone())
    }

    /// The photos of the strip, in order.
    pub fn items(&self) -> Vec<Item> {
        self.seq
            .borrow()
            .as_ref()
            .map(|s| s.items().to_vec())
            .unwrap_or_default()
    }

    /// The marks shown for this photo.
    pub fn marks_of(&self, photo: &Path) -> Option<Marks> {
        let seq = self.seq.borrow();
        let item = seq.as_ref()?.items().iter().find(|i| i.path == photo);
        item.map(|i| i.marks)
    }

    /// These photos have other marks: the tiles show them.
    pub fn update_marks(&self, photos: &[(PathBuf, Marks)]) {
        if let Some(s) = self.seq.borrow_mut().as_mut() {
            photos
                .iter()
                .for_each(|(photo, marks)| s.set_marks(photo, *marks));
        }
        self.refresh_tiles();
    }

    /// The marks of `items` (a Cull's photos) are the strip's now, for the photos it holds.
    pub fn sync(&self, items: &[Item]) {
        if let Some(s) = self.seq.borrow_mut().as_mut() {
            for i in items {
                s.set_marks(&i.path, i.marks);
            }
        }
        self.refresh_tiles();
    }

    fn refresh_tiles(&self) {
        let slots: Vec<Rc<Slot>> = self.slots.borrow().clone();
        for slot in slots {
            if let Some(item) = slot.path.borrow().as_deref().and_then(|p| self.item_at(p)) {
                slot.tile.show(&item);
            }
        }
    }

    /// How many of the tiles bound have their picture.
    #[cfg(test)]
    pub fn pictured(&self) -> usize {
        self.slots
            .borrow()
            .iter()
            .filter(|s| s.path.borrow().is_some() && s.tile.picture.paintable().is_some())
            .count()
    }

    /// T: shows or hides the strip, and keeps the choice.
    pub fn toggle(&self) {
        self.wanted.set(!self.wanted.get());
        // shortcut: a failure to write the choice is not told; the strip still obeys for this session.
        let _ = save_shown(&self.config, self.wanted.get());
        self.refresh_visibility();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_choice_to_hide_the_strip_is_remembered() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("revela").join("faixa.toml");
        assert!(load_shown(&file), "shown until the person says otherwise");
        save_shown(&file, false).unwrap();
        assert!(!load_shown(&file));
        save_shown(&file, true).unwrap();
        assert!(load_shown(&file));
        std::fs::write(&file, "not toml at all [").unwrap();
        assert!(load_shown(&file), "a broken file is no choice");
    }
}
