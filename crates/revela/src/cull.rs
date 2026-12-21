//! The Cull: one photo at a time, large, over the area of the window; every mark given goes to the
//! file and on to the next photo. The photo shown is the RAW's embedded preview (or the file reduced to
//! the size of the screen), never a full develop, and the next ones are got ready before they are asked
//! for. The walking and the writing are [`crate::sequence::Sequence`]; this file shows them.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::{gdk, glib, prelude::*};
use gtk4 as gtk;
use revela_ajustes::{Flag, Marks};

use crate::i18n::gettext;
use crate::library::Item;
use crate::library_view::{Change, LABELS};
use crate::sequence::Sequence;

/// How many photos behind and ahead of the one shown are kept ready: our own design, one back for a
/// slip of the arrow and two ahead so a quick run of marks never waits for a picture.
const BEHIND: usize = 1;
const AHEAD: usize = 2;

/// The longest side asked of a picture, in pixels: our own design, enough for a 4K screen without
/// holding a whole 45-megapixel frame in memory for each of the photos kept ready.
const MAX_EDGE: u32 = 3200;
const MIN_EDGE: u32 = 1280;

/// A picture made on another thread: its size and its RGBA pixels.
type Made = (PathBuf, Option<(u32, u32, Vec<u8>)>);

pub struct CullView {
    pub root: gtk::Box,
    picture: gtk::Picture,
    position: gtk::Label,
    name: gtk::Label,
    stars: gtk::Label,
    flag: gtk::Label,
    colour: gtk::Box,
    message: gtk::Label,
    data: PathBuf,
    seq: RefCell<Option<Sequence>>,
    ready: RefCell<HashMap<PathBuf, gdk::Texture>>,
    loading: RefCell<HashSet<PathBuf>>,
    failed: RefCell<HashSet<PathBuf>>,
    edge: Cell<u32>,
    done: async_channel::Sender<Made>,
    /// The marks could not be written: said until the next move.
    error: RefCell<Option<String>>,
}

impl CullView {
    /// `data` is Revela's data folder, where marks go when the photo's folder takes no writing.
    pub fn new(data: PathBuf) -> Rc<CullView> {
        let picture = gtk::Picture::new();
        picture.set_content_fit(gtk::ContentFit::Contain);
        picture.set_hexpand(true);
        picture.set_vexpand(true);
        let label = |class: &str| {
            let l = gtk::Label::new(None);
            l.add_css_class(class);
            l
        };
        let position = label("cull-posicao");
        let name = label("cull-nome");
        name.set_hexpand(true);
        name.set_xalign(0.0);
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        let stars = label("cull-estrelas");
        let flag = label("cull-marca");
        let colour = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        colour.add_css_class("etiqueta-cor");
        colour.set_valign(gtk::Align::Center);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        for w in [position.upcast_ref::<gtk::Widget>(), name.upcast_ref(), stars.upcast_ref(), flag.upcast_ref(), colour.upcast_ref()] {
            row.append(w);
        }
        let message = label("cull-dica");
        message.set_xalign(0.0);
        let bar = gtk::Box::new(gtk::Orientation::Vertical, 2);
        bar.add_css_class("cull-barra");
        bar.append(&row);
        bar.append(&message);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("fundo");
        root.add_css_class("cull");
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.append(&picture);
        root.append(&bar);

        let (done, arrived) = async_channel::unbounded::<Made>();
        let view = Rc::new(CullView {
            root,
            picture,
            position,
            name,
            stars,
            flag,
            colour,
            message,
            data,
            seq: RefCell::default(),
            ready: RefCell::default(),
            loading: RefCell::default(),
            failed: RefCell::default(),
            edge: Cell::new(MIN_EDGE),
            done,
            error: RefCell::default(),
        });
        let weak = Rc::downgrade(&view);
        glib::MainContext::default().spawn_local(async move {
            while let Ok((path, made)) = arrived.recv().await {
                let Some(view) = weak.upgrade() else { break };
                view.loading.borrow_mut().remove(&path);
                match made {
                    Some((w, h, rgba)) => {
                        let bytes = glib::Bytes::from_owned(rgba);
                        let tex = gdk::MemoryTexture::new(w as i32, h as i32, gdk::MemoryFormat::R8g8b8a8, &bytes, w as usize * 4);
                        // a picture that came after the person moved on is dropped
                        if view.wanted().contains(&path) {
                            view.ready.borrow_mut().insert(path, tex.upcast());
                        }
                    }
                    None => {
                        view.failed.borrow_mut().insert(path);
                    }
                }
                view.show_picture();
            }
        });
        view
    }

    /// Starts over `items` at the photo `start`, with pictures of at most `side` pixels on the longer
    /// side (the window's, in device pixels). False when there is nothing to walk.
    pub fn start(&self, items: Vec<Item>, start: &Path, side: u32) -> bool {
        let Some(seq) = Sequence::new(items, start) else { return false };
        self.edge.set(side.clamp(MIN_EDGE, MAX_EDGE));
        *self.seq.borrow_mut() = Some(seq);
        self.failed.borrow_mut().clear();
        *self.error.borrow_mut() = None;
        self.show();
        true
    }

    /// Ends the Cull: the photos with the marks given, and the last one seen.
    pub fn stop(&self) -> Option<(Vec<Item>, PathBuf)> {
        let seq = self.seq.borrow_mut().take()?;
        self.ready.borrow_mut().clear();
        self.picture.set_paintable(None::<&gdk::Paintable>);
        let last = seq.current().path.clone();
        Some((seq.items().to_vec(), last))
    }

    /// True when the picture of the photo shown is ready.
    #[cfg(test)]
    pub fn picture_ready(&self) -> bool {
        self.current().is_some_and(|i| self.ready.borrow().contains_key(&i.path))
    }

    /// The photo shown now.
    pub fn current(&self) -> Option<Item> {
        self.seq.borrow().as_ref().map(|s| s.current().clone())
    }

    /// The place in the sequence and its length, counting from 1.
    pub fn place(&self) -> Option<(usize, usize)> {
        self.seq.borrow().as_ref().map(|s| (s.at() + 1, s.items().len()))
    }

    /// An arrow: to the neighbour, marking nothing.
    pub fn go(&self, delta: isize) {
        if self.seq.borrow_mut().as_mut().is_some_and(|s| s.go(delta)) {
            *self.error.borrow_mut() = None;
            self.show();
        }
    }

    /// A marking key: the mark is written and the next photo comes (the last one stays).
    pub fn mark_and_advance(&self, change: &Change) {
        let result = match self.seq.borrow_mut().as_mut() {
            Some(s) => s.mark_and_advance(&self.data, &**change),
            None => return,
        };
        *self.error.borrow_mut() = result.err();
        self.show();
    }

    /// The photos that are kept ready: the one shown, a few ahead and one behind.
    fn wanted(&self) -> Vec<PathBuf> {
        let seq = self.seq.borrow();
        let Some(s) = seq.as_ref() else { return vec![] };
        let from = s.at().saturating_sub(BEHIND);
        let to = (s.at() + AHEAD).min(s.items().len() - 1);
        s.items()[from..=to].iter().map(|i| i.path.clone()).collect()
    }

    /// Shows the photo and its marks, and gets the ones around it ready, the one shown first.
    fn show(&self) {
        let Some(item) = self.current() else { return };
        let Some((n, total)) = self.place() else { return };
        self.position.set_text(&gettext("{n} de {total}").replace("{n}", &n.to_string()).replace("{total}", &total.to_string()));
        self.name.set_text(&item.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let m: Marks = item.marks;
        self.stars.set_text(&format!("{}{}", "★".repeat(m.stars as usize), "☆".repeat(5 - m.stars.min(5) as usize)));
        self.flag.set_text(&match m.flag {
            Flag::Picked => format!("✓ {}", gettext("Escolhida")),
            Flag::Rejected => format!("✕ {}", gettext("Rejeitada")),
            Flag::None => String::new(),
        });
        self.flag.set_visible(m.flag != Flag::None);
        for (_, name) in LABELS {
            self.colour.remove_css_class(&format!("etq-{name}"));
        }
        self.colour.set_visible(m.label.is_some());
        if let Some((_, name)) = LABELS.iter().find(|(l, _)| Some(*l) == m.label) {
            self.colour.add_css_class(&format!("etq-{name}"));
        }
        // a rejected photo stays in the sequence, faded as in the grid
        self.picture.set_opacity(if m.flag == Flag::Rejected { 0.5 } else { 1.0 });
        let wanted = self.wanted();
        self.ready.borrow_mut().retain(|p, _| wanted.contains(p));
        // the shown one is asked first, then the next ones, then the one behind
        let at = wanted.iter().position(|p| *p == item.path).unwrap_or(0);
        for path in wanted[at..].iter().chain(&wanted[..at]) {
            self.request(path.clone());
        }
        self.show_picture();
    }

    fn show_picture(&self) {
        let Some(item) = self.current() else { return };
        let texture = self.ready.borrow().get(&item.path).cloned();
        self.picture.set_paintable(texture.as_ref());
        let text = if let Some(e) = self.error.borrow().as_ref() {
            format!("{} {e}", gettext("Não foi possível gravar a marca:"))
        } else if self.failed.borrow().contains(&item.path) {
            gettext("Não foi possível ler esta foto.")
        } else if texture.is_none() {
            gettext("Preparando a foto…")
        } else {
            gettext("← → andam sem marcar. 0 a 5, P, X, U e 6 a 9 marcam e passam para a próxima. Esc ou C voltam.")
        };
        self.message.set_text(&text);
    }

    fn request(&self, path: PathBuf) {
        if self.ready.borrow().contains_key(&path) || self.failed.borrow().contains(&path) || !self.loading.borrow_mut().insert(path.clone()) {
            return;
        }
        let (edge, done) = (self.edge.get(), self.done.clone());
        std::thread::spawn(move || {
            let made = revela_abrir::thumbnail(&path, edge).map(|img| {
                let (w, h) = img.dimensions();
                (w, h, image::DynamicImage::ImageRgb8(img).into_rgba8().into_raw())
            });
            let _ = done.send_blocking((path, made));
        });
    }
}
