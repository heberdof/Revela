//! The Survey: the selected photos all together in a mosaic over the area of the photo, each as large as
//! the area allows without cutting it. The logic (the rows and columns, the arrows) has no window and is
//! tested alone; the view under it draws the mosaic.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use gtk::{gdk, glib, prelude::*};
use gtk4 as gtk;
use revela_ajustes::Flag;

use crate::cull::{Made, MarksRow, spawn_load, stars_text, texture};
use crate::i18n::gettext;
use crate::library::Item;
use crate::marking::{Unmarked, Wrote};
use crate::sequence::Sequence;

/// The aspect (width over height) assumed for a photo that has not arrived yet: 3:2, the usual camera frame (our own design).
const ASSUMED_ASPECT: f32 = 1.5;
/// The gap between photos, in logical pixels: our own design, a hairline's worth of the dark surround.
const GAP: u32 = 4;
/// The shortest and longest side asked of a picture, in device pixels: our own design, enough for a
/// large cell on a 4K screen without holding many full frames in memory for a mosaic of thirty.
const MIN_EDGE: u32 = 256;
const MAX_EDGE: u32 = 3200;

// ----- the logic, with no window ----------------------------------------------------------------------------

/// The columns and rows of the mosaic for `n` photos of `aspect` (width over height) in `area`: the
/// pair that lets each photo be largest. The last row, when it is not full, is centred.
pub fn layout(n: usize, area: (f32, f32), aspect: f32) -> (usize, usize) {
    let mut best = (1, n.max(1), 0.0);
    for cols in 1..=n.max(1) {
        let rows = n.max(1).div_ceil(cols);
        let (cw, ch) = (area.0 / cols as f32, area.1 / rows as f32);
        // the width of a photo fitted in a cell; its area grows with the square of it
        let width = cw.min(ch * aspect);
        if width * width > best.2 {
            best = (cols, rows, width * width);
        }
    }
    (best.0, best.1)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// Where the focus goes from place `at` of `n` photos laid out in `cols` columns. Left and right walk the
/// photos in order (from the end of a row to the start of the next); up and down stay in the column, and
/// stay put at the top and bottom (down to a short last row lands on its last photo).
pub fn move_focus(at: usize, n: usize, cols: usize, dir: Dir) -> usize {
    match dir {
        Dir::Left => at.saturating_sub(1),
        Dir::Right => (at + 1).min(n - 1),
        Dir::Up => {
            if at >= cols {
                at - cols
            } else {
                at
            }
        }
        Dir::Down => {
            if at + cols < n {
                at + cols
            } else if at / cols < (n - 1) / cols {
                n - 1
            } else {
                at
            }
        }
    }
}

// ----- the view ----------------------------------------------------------------------------------------------

struct Tile {
    /// Holds the tile at the photo's own proportion, so the focus frame and the mark sit on the photo.
    frame: gtk::AspectFrame,
    root: gtk::Overlay,
    picture: gtk::Picture,
    marks: gtk::Label,
}

pub struct SurveyView {
    pub root: gtk::Box,
    holder: gtk::Box,
    grid: gtk::Grid,
    bar: MarksRow,
    message: gtk::Label,
    seq: RefCell<Option<Sequence>>,
    tiles: RefCell<Vec<Tile>>,
    /// The pictures, with the longer side they were made at.
    pictures: RefCell<HashMap<PathBuf, (u32, gdk::Texture)>>,
    /// The pictures asked for and the longer side asked.
    loading: RefCell<HashMap<PathBuf, u32>>,
    failed: RefCell<HashSet<PathBuf>>,
    /// The size of the area, in logical pixels, when it has none of its own yet.
    /// shortcut: the rows and columns are worked out when the mosaic is made or remade, not when the
    /// window is resized; the photos still fit, only less well. Redo them on resize if that shows.
    area: Cell<(f32, f32)>,
    grid_size: Cell<(usize, usize)>,
    done: async_channel::Sender<Made>,
    /// The marks could not be written: said until the next move.
    unmarked: RefCell<Unmarked>,
}

impl SurveyView {
    pub fn new() -> Rc<SurveyView> {
        let grid = gtk::Grid::new();
        grid.set_row_homogeneous(true);
        grid.set_column_homogeneous(true);
        grid.set_row_spacing(GAP);
        grid.set_column_spacing(GAP);
        grid.set_hexpand(true);
        grid.set_vexpand(true);
        let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
        holder.set_vexpand(true);
        holder.append(&grid);
        let bar = MarksRow::new();
        let message = gtk::Label::new(None);
        message.add_css_class("cull-dica");
        message.set_xalign(0.0);
        message.set_wrap(true);
        let footer = gtk::Box::new(gtk::Orientation::Vertical, 2);
        footer.add_css_class("cull-barra");
        footer.append(&bar.row);
        footer.append(&message);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("fundo");
        root.add_css_class("cull");
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.append(&holder);
        root.append(&footer);

        let (done, arrived) = async_channel::unbounded::<Made>();
        let view = Rc::new(SurveyView {
            root,
            holder,
            grid,
            bar,
            message,
            seq: RefCell::default(),
            tiles: RefCell::default(),
            pictures: RefCell::default(),
            loading: RefCell::default(),
            failed: RefCell::default(),
            area: Cell::new((800.0, 600.0)), // our own design: only until `start` gives the real one
            grid_size: Cell::new((1, 1)),
            done,
            unmarked: RefCell::default(),
        });
        let weak = Rc::downgrade(&view);
        glib::MainContext::default().spawn_local(async move {
            while let Ok((path, made)) = arrived.recv().await {
                let Some(view) = weak.upgrade() else { break };
                let edge = view.loading.borrow_mut().remove(&path).unwrap_or(MIN_EDGE);
                match made {
                    Some((w, h, rgba)) => {
                        view.pictures
                            .borrow_mut()
                            .insert(path, (edge, texture(w, h, rgba)));
                    }
                    None => {
                        view.failed.borrow_mut().insert(path);
                    }
                }
                // with every picture here the real aspects are known: the mosaic may be drawn better
                if view.loading.borrow().is_empty() {
                    view.build();
                }
                view.refresh();
            }
        });
        view
    }

    /// Starts over `items` (two or more), in an area of `area` logical pixels until the widget has its own.
    /// False when there are fewer than two photos.
    pub fn start(self: &Rc<Self>, items: Vec<Item>, area: (f32, f32)) -> bool {
        if items.len() < 2 {
            return false;
        }
        let Some(first) = items.first().map(|i| i.path.clone()) else {
            return false;
        };
        *self.seq.borrow_mut() = Sequence::new(items, &first);
        self.area.set(area);
        self.failed.borrow_mut().clear();
        self.unmarked.take();
        self.build();
        self.refresh();
        true
    }

    /// Ends the Survey: the photos that stayed in the mosaic, with the marks given.
    pub fn stop(&self) -> Option<Vec<Item>> {
        let seq = self.seq.borrow_mut().take()?;
        self.tiles.borrow_mut().clear();
        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }
        self.pictures.borrow_mut().clear();
        self.loading.borrow_mut().clear();
        Some(seq.items().to_vec())
    }

    /// The photo the keys are of.
    pub fn current(&self) -> Option<Item> {
        self.seq.borrow().as_ref().map(|s| s.current().clone())
    }

    /// The place of the focus and the photos in the mosaic, for the tests.
    #[cfg(test)]
    pub fn place(&self) -> Option<(usize, usize)> {
        self.seq.borrow().as_ref().map(|s| (s.at(), s.items().len()))
    }

    #[cfg(test)]
    pub fn grid_size(&self) -> (usize, usize) {
        self.grid_size.get()
    }

    #[cfg(test)]
    pub fn pictures_ready(&self) -> bool {
        self.seq.borrow().as_ref().is_some_and(|s| {
            s.items()
                .iter()
                .all(|i| self.pictures.borrow().contains_key(&i.path))
        })
    }

    /// An arrow: the focus moves, marking nothing.
    pub fn go(&self, dir: Dir) {
        let to = {
            let seq = self.seq.borrow();
            let Some(s) = seq.as_ref() else { return };
            move_focus(s.at(), s.items().len(), self.grid_size.get().0, dir)
        };
        self.focus(to);
    }

    fn focus(&self, to: usize) {
        if let Some(s) = self.seq.borrow_mut().as_mut() {
            let delta = to as isize - s.at() as isize;
            s.go(delta);
        }
        self.refresh();
    }

    /// What the line under the photos says.
    #[cfg(test)]
    pub fn told(&self) -> String {
        self.message.text().into()
    }

    /// These photos have other marks: the tiles say so.
    pub fn update_marks(&self, photos: &[(PathBuf, revela_ajustes::Marks)]) {
        if let Some(s) = self.seq.borrow_mut().as_mut() {
            photos
                .iter()
                .for_each(|(photo, marks)| s.set_marks(photo, *marks));
        }
        self.refresh();
    }

    /// How the writes of marks went; gives what is said of them.
    pub fn marks_written(&self, went: &Wrote) -> Option<String> {
        self.unmarked.borrow_mut().wrote(went);
        self.refresh();
        self.unmarked.borrow().said()
    }

    /// Delete or Backspace: the photo with the focus leaves the mosaic (the file is left alone) and the
    /// mosaic is made again with the others. The last photo cannot be taken out.
    pub fn take_out(self: &Rc<Self>) {
        let removed = self.seq.borrow_mut().as_mut().is_some_and(|s| s.remove_current());
        if removed {
            self.build();
            self.refresh();
        }
    }

    /// The mosaic's size and the pictures wanted for it, from the photos that are in it now.
    fn build(self: &Rc<Self>) {
        let seq = self.seq.borrow();
        let Some(seq) = seq.as_ref() else { return };
        let n = seq.items().len();
        let (w, h) = match (self.holder.width(), self.holder.height()) {
            (w, h) if w > 1 && h > 1 => (w as f32, h as f32),
            _ => self.area.get(),
        };
        let aspects: Vec<f32> = seq
            .items()
            .iter()
            .filter_map(|i| {
                self.pictures
                    .borrow()
                    .get(&i.path)
                    .map(|(_, t)| t.width() as f32 / t.height() as f32)
            })
            .collect();
        let aspect = if aspects.is_empty() {
            ASSUMED_ASPECT
        } else {
            aspects.iter().sum::<f32>() / aspects.len() as f32
        };
        let (cols, rows) = layout(n, (w, h), aspect);
        let old = self.grid_size.replace((cols, rows));
        if old == (cols, rows)
            && self.tiles.borrow().len() == n
            && self
                .tiles
                .borrow()
                .iter()
                .zip(seq.items())
                .all(|(t, i)| t.root.widget_name().as_str() == i.path.to_string_lossy())
        {
            return;
        }
        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }
        let mut tiles = Vec::with_capacity(n);
        // every column is two wide so that a short last row can be moved half a photo at a time
        let short = n - (rows - 1) * cols;
        for (i, item) in seq.items().iter().enumerate() {
            let picture = gtk::Picture::new();
            picture.set_content_fit(gtk::ContentFit::Contain);
            let marks = gtk::Label::new(None);
            marks.add_css_class("survey-marca");
            marks.set_halign(gtk::Align::Start);
            marks.set_valign(gtk::Align::End);
            let root = gtk::Overlay::new();
            root.add_css_class("survey-celula");
            root.set_widget_name(&item.path.to_string_lossy());
            root.set_child(Some(&picture));
            root.add_overlay(&marks);
            let click = gtk::GestureClick::new();
            let weak = Rc::downgrade(self);
            click.connect_pressed(move |_, _, _, _| {
                if let Some(v) = weak.upgrade() {
                    v.focus(i);
                }
            });
            root.add_controller(click);
            // 3:2 until the photo arrives
            let frame = gtk::AspectFrame::new(0.5, 0.5, 1.5, false);
            frame.set_hexpand(true);
            frame.set_vexpand(true);
            frame.set_child(Some(&root));
            let (row, col) = (i / cols, i % cols);
            let shift = if row == rows - 1 { cols - short } else { 0 };
            self.grid
                .attach(&frame, (2 * col + shift) as i32, row as i32, 2, 1);
            tiles.push(Tile {
                frame,
                root,
                picture,
                marks,
            });
        }
        *self.tiles.borrow_mut() = tiles;
        // the pictures for cells of this size
        let sf = self.grid.scale_factor().max(1) as f32;
        let edge = ((w / cols as f32).max(h / rows as f32) * sf).round() as u32;
        for item in seq.items() {
            self.request(item.path.clone(), edge.clamp(MIN_EDGE, MAX_EDGE));
        }
    }

    fn request(&self, path: PathBuf, edge: u32) {
        let have = self.pictures.borrow().get(&path).map(|(e, _)| *e);
        // a picture within 10% of the size wanted is kept: our own design, so a small change of the mosaic asks for nothing
        if have.is_some_and(|e| e as f32 >= edge as f32 * 0.9)
            || self.failed.borrow().contains(&path)
            || self.loading.borrow().get(&path).is_some_and(|&e| e >= edge)
        {
            return;
        }
        self.loading.borrow_mut().insert(path.clone(), edge);
        spawn_load(path, Some(edge), self.done.clone());
    }

    /// Shows the pictures, the marks and the focus.
    fn refresh(&self) {
        let seq = self.seq.borrow();
        let Some(seq) = seq.as_ref() else { return };
        for (i, (tile, item)) in self.tiles.borrow().iter().zip(seq.items()).enumerate() {
            let texture = self.pictures.borrow().get(&item.path).map(|(_, t)| t.clone());
            if let Some(t) = &texture {
                tile.frame.set_ratio(t.width() as f32 / t.height().max(1) as f32);
            }
            tile.picture.set_paintable(texture.as_ref());
            // a rejected photo stays in the mosaic, faded as in the grid
            tile.picture.set_opacity(if item.marks.flag == Flag::Rejected {
                0.5
            } else {
                1.0
            });
            let flag = match item.marks.flag {
                Flag::Picked => "✓",
                Flag::Rejected => "✕",
                Flag::None => "",
            };
            let text = format!(
                "{} {flag}",
                if item.marks.stars > 0 {
                    stars_text(item.marks.stars)
                } else {
                    String::new()
                }
            )
            .trim()
            .to_string();
            tile.marks.set_text(&text);
            tile.marks.set_visible(!text.is_empty());
            if i == seq.at() {
                tile.root.add_css_class("foco");
            } else {
                tile.root.remove_css_class("foco");
            }
        }
        self.bar.set(seq.current());
        let text = if let Some(said) = self.unmarked.borrow().said() {
            said
        } else if self.failed.borrow().contains(&seq.current().path) {
            gettext("Não foi possível ler esta foto.")
        } else {
            gettext(
                "← → ↑ ↓ andam o foco; clique numa foto também. 0 a 5, P, X, U e 6 a 9 marcam a foto com o foco. Delete ou Backspace tiram a foto do mosaico, sem apagar nada do disco. Esc ou N voltam.",
            )
        };
        self.message.set_text(&text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mosaic_makes_each_photo_as_large_as_it_can() {
        // a wide screen and a tall one, 2 to 30 photos of 3:2
        let area_of = |n: usize, area: (f32, f32)| {
            let (c, r) = layout(n, area, 1.5);
            assert!(c * r >= n && (r - 1) * c < n, "{n} photos in {c} x {r}");
            let (cw, ch) = (area.0 / c as f32, area.1 / r as f32);
            cw.min(ch * 1.5)
        };
        for area in [(1600.0, 800.0), (800.0, 1600.0)] {
            // no other grid of the same photos gives a larger one
            for n in 2..=30 {
                let best = area_of(n, area);
                for c in 1..=n {
                    let r = n.div_ceil(c);
                    let w = (area.0 / c as f32).min(area.1 / r as f32 * 1.5);
                    assert!(
                        w <= best + 1e-3,
                        "{n} photos: {c} x {r} gives {w}, the layout {best}"
                    );
                }
            }
        }
        // some known answers
        assert_eq!(layout(2, (1600.0, 800.0), 1.5), (2, 1));
        assert_eq!(layout(2, (800.0, 1600.0), 1.5), (1, 2));
        assert_eq!(layout(4, (1200.0, 800.0), 1.5), (2, 2));
        assert_eq!(layout(1, (1200.0, 800.0), 1.5), (1, 1));
    }

    #[test]
    fn the_arrows_walk_the_mosaic() {
        // 7 photos in 3 columns: rows of 3, 3 and 1
        let go = |at, dir| move_focus(at, 7, 3, dir);
        assert_eq!((go(0, Dir::Left), go(0, Dir::Up)), (0, 0));
        assert_eq!(
            (go(2, Dir::Right), go(6, Dir::Right)),
            (3, 6),
            "right goes on to the next row, and stops at the end"
        );
        assert_eq!(
            (go(4, Dir::Up), go(4, Dir::Down)),
            (1, 6),
            "down to the short last row lands on its photo"
        );
        assert_eq!((go(3, Dir::Down), go(6, Dir::Down), go(6, Dir::Up)), (6, 6, 3));
        assert_eq!(move_focus(0, 2, 2, Dir::Down), 0);
    }
}
