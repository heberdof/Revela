//! The Compare: two photos side by side, the chosen one on the left and a candidate on the right, with
//! one zoom and one drag for both. The logic (who is the candidate, the shared zoom) has no window and is
//! tested alone; the view under it draws the two photos and takes the mouse.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::{gdk, glib, graphene, prelude::*, subclass::prelude::*};
use gtk4 as gtk;

use crate::cull::{Made, MarksRow, spawn_load, texture};
use crate::i18n::gettext;
use crate::library::Item;
use crate::marking::{Unmarked, Wrote};
use crate::sequence::Sequence;
use crate::view;

/// The longer side of the picture shown while fitted: our own design, the same range as the Cull's.
const MIN_EDGE: u32 = 1280;
const MAX_EDGE: u32 = 3200;

// ----- the logic, with no window ----------------------------------------------------------------------------

/// The chosen photo and the candidate among a list of photos, and the marks given to either.
pub struct Duel {
    seq: Sequence,
    chosen: usize,
    candidate: usize,
}

impl Duel {
    /// The chosen photo is `start` (the first when it is not among `items`), the candidate the next one
    /// (the one before when `start` is the last). `None` with fewer than two photos.
    pub fn new(items: Vec<Item>, start: &Path) -> Option<Duel> {
        if items.len() < 2 {
            return None;
        }
        let chosen = items.iter().position(|i| i.path == start).unwrap_or(0);
        let candidate = if chosen + 1 < items.len() {
            chosen + 1
        } else {
            chosen - 1
        };
        Some(Duel {
            seq: Sequence::new(items, start)?,
            chosen,
            candidate,
        })
    }

    /// The photo on `lane`: 0 the chosen, 1 the candidate.
    pub fn item(&self, lane: usize) -> &Item {
        &self.seq.items()[if lane == 0 { self.chosen } else { self.candidate }]
    }

    pub fn items(&self) -> &[Item] {
        self.seq.items()
    }

    /// The candidate becomes the previous (`-1`) or next (`1`) photo, skipping the chosen one; false (and
    /// stays) past either end of the list.
    pub fn step(&mut self, delta: isize) -> bool {
        let mut i = self.candidate as isize + delta;
        if i == self.chosen as isize {
            i += delta;
        }
        match usize::try_from(i).ok().filter(|&i| i < self.seq.items().len()) {
            Some(i) => {
                self.candidate = i;
                true
            }
            None => false,
        }
    }

    /// The two trade places: the candidate is now the chosen one.
    pub fn swap(&mut self) {
        std::mem::swap(&mut self.chosen, &mut self.candidate);
    }

    /// The places the candidate can step to, for the pictures to be got ready.
    pub fn neighbours(&self) -> Vec<usize> {
        [-1, 1]
            .iter()
            .filter_map(|d| {
                let mut i = self.candidate as isize + d;
                if i == self.chosen as isize {
                    i += d;
                }
                usize::try_from(i).ok().filter(|&i| i < self.seq.items().len())
            })
            .collect()
    }

    pub fn item_at(&self, i: usize) -> &Item {
        &self.seq.items()[i]
    }

    /// The photo on `lane` is about to be marked: the last one the person was at.
    pub fn at(&mut self, lane: usize) -> &Item {
        let path = self.item(lane).path.clone();
        self.seq.go_to(&path);
        self.seq.current()
    }

    fn set_marks(&mut self, photo: &Path, marks: revela_ajustes::Marks) {
        self.seq.set_marks(photo, marks);
    }
}

/// The zoom both photos share: how wide the whole photo is on the screen (in device pixels) and the point
/// at the middle of the area, as fractions of the photo. The width is the same scene magnification for
/// photos of different sizes (the same field of view), and for two of the same size the same scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shared {
    pub width: f32,
    pub centre: (f32, f32),
}

/// What the shared zoom is on a photo of `photo` pixels in an area of `area` device pixels; `None` at fit
/// (no zoom, or one that comes to fit or less on this photo).
pub fn zoom_for(shared: Option<Shared>, photo: (f32, f32), area: (f32, f32)) -> Option<view::Zoom> {
    let s = shared?;
    view::zoom(
        s.width / photo.0,
        (s.centre.0 * photo.0, s.centre.1 * photo.1),
        photo,
        area,
    )
}

fn share(z: view::Zoom, photo: (f32, f32)) -> Shared {
    Shared {
        width: z.scale * photo.0,
        centre: (z.centre.0 / photo.0, z.centre.1 / photo.1),
    }
}

/// Zooms the photo being pointed at to the scale `to` gives from the one now, keeping the point under
/// `cursor` (device pixels in the area) where it is; the other photo follows through [`zoom_for`].
pub fn zoom_at(
    now: Option<Shared>,
    to: impl Fn(f32) -> f32,
    cursor: (f32, f32),
    photo: (f32, f32),
    area: (f32, f32),
) -> Option<Shared> {
    let z = zoom_for(now, photo, area);
    let scale = z.map_or(view::fit_scale(photo, area), |z| z.scale);
    view::zoom_at(z, to(scale), cursor, photo, area).map(|z| share(z, photo))
}

/// The drag of `d` device pixels on a photo, from the zoom the drag started at.
pub fn pan(start: Shared, d: (f32, f32), photo: (f32, f32), area: (f32, f32)) -> Option<Shared> {
    let z = zoom_for(Some(start), photo, area)?;
    view::zoom(
        z.scale,
        (z.centre.0 - d.0 / z.scale, z.centre.1 - d.1 / z.scale),
        photo,
        area,
    )
    .map(|z| share(z, photo))
}

// ----- the widget that draws one photo ---------------------------------------------------------------------------

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct PhotoPane {
        pub texture: RefCell<Option<gdk::Texture>>,
        /// True when the texture is the whole file, so that a zoom can be drawn on it.
        pub whole: Cell<bool>,
        pub shared: Cell<Option<Shared>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PhotoPane {
        const NAME: &'static str = "RevelaPhotoPane";
        type Type = super::PhotoPane;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for PhotoPane {}

    impl WidgetImpl for PhotoPane {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let Some(tex) = self.texture.borrow().clone() else {
                return;
            };
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            let (tw, th) = (tex.width() as f32, tex.height() as f32);
            let sf = obj.scale_factor().max(1) as f32;
            let zoom = if self.whole.get() {
                zoom_for(self.shared.get(), (tw, th), (w * sf, h * sf))
            } else {
                None
            };
            // the logical size of one photo pixel, and where the photo's corner falls
            let (s, x, y) = match zoom {
                Some(z) => (
                    z.scale / sf,
                    w / 2.0 - z.centre.0 * z.scale / sf,
                    h / 2.0 - z.centre.1 * z.scale / sf,
                ),
                None => {
                    let s = (w / tw).min(h / th);
                    (s, (w - tw * s) / 2.0, (h - th * s) / 2.0)
                }
            };
            // pixels are shown as they are when enlarged, and averaged when reduced
            let filter = if s * sf >= 1.0 {
                gtk::gsk::ScalingFilter::Nearest
            } else {
                gtk::gsk::ScalingFilter::Trilinear
            };
            snapshot.push_clip(&graphene::Rect::new(0.0, 0.0, w, h));
            snapshot.append_scaled_texture(&tex, filter, &graphene::Rect::new(x, y, tw * s, th * s));
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    /// One photo of the Compare, fitted or zoomed by the shared zoom.
    pub struct PhotoPane(ObjectSubclass<imp::PhotoPane>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl PhotoPane {
    fn new() -> PhotoPane {
        let pane: PhotoPane = glib::Object::new();
        pane.set_hexpand(true);
        pane.set_vexpand(true);
        pane
    }

    fn set(&self, texture: Option<gdk::Texture>, whole: bool) {
        *self.imp().texture.borrow_mut() = texture;
        self.imp().whole.set(whole);
        self.queue_draw();
    }

    fn set_shared(&self, shared: Option<Shared>) {
        self.imp().shared.set(shared);
        self.queue_draw();
    }

    /// The size of the file's picture in pixels, once it is whole.
    fn photo(&self) -> Option<(f32, f32)> {
        let imp = self.imp();
        let tex = imp.texture.borrow();
        tex.as_ref()
            .filter(|_| imp.whole.get())
            .map(|t| (t.width() as f32, t.height() as f32))
    }

    /// The area in device pixels.
    fn area(&self) -> (f32, f32) {
        let sf = self.scale_factor().max(1) as f32;
        (
            (self.width() as f32 * sf).max(64.0),
            (self.height() as f32 * sf).max(64.0),
        )
    }
}

// ----- the view ----------------------------------------------------------------------------------------------

struct Lane {
    frame: gtk::Box,
    pane: PhotoPane,
    marks: MarksRow,
}

/// A zoom asked for before the photo it is about was whole: done when it is.
#[derive(Clone, Copy)]
enum Op {
    Hundred,
    By(f32),
}

pub struct CompareView {
    pub root: gtk::Box,
    lanes: [Lane; 2],
    message: gtk::Label,
    duel: RefCell<Option<Duel>>,
    /// The pictures fitted to the screen, and the whole ones (only asked for once a zoom is).
    fitted: RefCell<HashMap<PathBuf, gdk::Texture>>,
    whole: RefCell<HashMap<PathBuf, gdk::Texture>>,
    loading: RefCell<HashSet<PathBuf>>,
    loading_whole: RefCell<HashSet<PathBuf>>,
    failed: RefCell<HashSet<PathBuf>>,
    edge: Cell<u32>,
    done: async_channel::Sender<Made>,
    done_whole: async_channel::Sender<Made>,
    focus: Cell<usize>,
    shared: Cell<Option<Shared>>,
    pointer: Cell<[Option<(f64, f64)>; 2]>,
    pan: Cell<Option<(usize, Shared)>>,
    pending: Cell<Option<(usize, Op)>>,
    /// The marks could not be written: said until the next move.
    unmarked: RefCell<Unmarked>,
}

impl CompareView {
    pub fn new() -> Rc<CompareView> {
        let lane = || {
            let (pane, marks) = (PhotoPane::new(), MarksRow::new());
            let bar = gtk::Box::new(gtk::Orientation::Vertical, 2);
            bar.add_css_class("cull-barra");
            bar.append(&marks.row);
            let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
            frame.add_css_class("compare-lado");
            frame.set_hexpand(true);
            frame.set_vexpand(true);
            frame.append(&pane);
            frame.append(&bar);
            Lane { frame, pane, marks }
        };
        let lanes = [lane(), lane()];
        let sides = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        sides.set_homogeneous(true);
        sides.set_vexpand(true);
        sides.append(&lanes[0].frame);
        sides.append(&lanes[1].frame);
        let message = gtk::Label::new(None);
        message.add_css_class("cull-dica");
        message.set_xalign(0.0);
        message.set_wrap(true);
        message.set_margin_start(14);
        message.set_margin_bottom(8);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("fundo");
        root.add_css_class("cull");
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.append(&sides);
        root.append(&message);

        let (done, arrived) = async_channel::unbounded::<Made>();
        let (done_whole, arrived_whole) = async_channel::unbounded::<Made>();
        let view = Rc::new(CompareView {
            root,
            lanes,
            message,
            duel: RefCell::default(),
            fitted: RefCell::default(),
            whole: RefCell::default(),
            loading: RefCell::default(),
            loading_whole: RefCell::default(),
            failed: RefCell::default(),
            edge: Cell::new(MIN_EDGE),
            done,
            done_whole,
            focus: Cell::new(0),
            shared: Cell::new(None),
            pointer: Cell::new([None; 2]),
            pan: Cell::new(None),
            pending: Cell::new(None),
            unmarked: RefCell::default(),
        });
        for (is_whole, rx) in [(false, arrived), (true, arrived_whole)] {
            let weak = Rc::downgrade(&view);
            glib::MainContext::default().spawn_local(async move {
                while let Ok((path, made)) = rx.recv().await {
                    let Some(view) = weak.upgrade() else { break };
                    view.arrived(path, made, is_whole);
                }
            });
        }
        for i in 0..2 {
            view.connect_lane(i);
        }
        view
    }

    /// The mouse on one side: the click that gives it the focus, the pointer, the wheel and the drag.
    fn connect_lane(self: &Rc<Self>, i: usize) {
        let frame = &self.lanes[i].frame;
        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, _, _, _| {
            if let Some(v) = weak.upgrade() {
                v.focus.set(i);
                v.show();
            }
        });
        frame.add_controller(click);

        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_motion(move |_, x, y| {
            if let Some(v) = weak.upgrade() {
                let mut p = v.pointer.get();
                p[i] = Some((x, y));
                v.pointer.set(p);
            }
        });
        let weak = Rc::downgrade(self);
        motion.connect_leave(move |_| {
            if let Some(v) = weak.upgrade() {
                let mut p = v.pointer.get();
                p[i] = None;
                v.pointer.set(p);
            }
        });
        frame.add_controller(motion);

        // the wheel zooms (Revelar asks for Ctrl with it; here nothing else needs the wheel)
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let weak = Rc::downgrade(self);
        wheel.connect_scroll(move |_, _, dy| {
            if let Some(v) = weak.upgrade() {
                // scrolling down moves away
                v.zoom(i, Op::By(view::STEP.powf(-dy as f32)));
            }
            glib::Propagation::Stop
        });
        frame.add_controller(wheel);

        let drag = gtk::GestureDrag::new();
        drag.set_button(0);
        let weak = Rc::downgrade(self);
        drag.connect_drag_begin(move |_, _, _| {
            if let Some(v) = weak.upgrade() {
                v.pan.set(v.shared.get().map(|s| (i, s)));
            }
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_update(move |_, dx, dy| {
            let Some(v) = weak.upgrade() else { return };
            let Some((lane, start)) = v.pan.get() else { return };
            let pane = &v.lanes[lane].pane;
            let Some(photo) = pane.photo() else { return };
            let sf = pane.scale_factor().max(1) as f32;
            v.set_shared(pan(start, (dx as f32 * sf, dy as f32 * sf), photo, pane.area()));
        });
        let weak = Rc::downgrade(self);
        drag.connect_drag_end(move |_, _, _| {
            if let Some(v) = weak.upgrade() {
                v.pan.set(None);
            }
        });
        frame.add_controller(drag);
    }

    /// Starts over `items`, the chosen photo `start`, with pictures of at most `side` pixels on the longer
    /// side (the window's, in device pixels). False when there are fewer than two photos.
    pub fn start(&self, items: Vec<Item>, start: &Path, side: u32) -> bool {
        let Some(duel) = Duel::new(items, start) else {
            return false;
        };
        self.edge.set(side.clamp(MIN_EDGE, MAX_EDGE));
        *self.duel.borrow_mut() = Some(duel);
        self.failed.borrow_mut().clear();
        self.unmarked.take();
        self.focus.set(0);
        self.pending.set(None);
        self.shared.set(None);
        self.show();
        true
    }

    /// Ends the Compare: the photos with the marks given, and the chosen one.
    pub fn stop(&self) -> Option<(Vec<Item>, PathBuf)> {
        let duel = self.duel.borrow_mut().take()?;
        self.fitted.borrow_mut().clear();
        self.whole.borrow_mut().clear();
        for lane in &self.lanes {
            lane.pane.set(None, false);
        }
        let chosen = duel.item(0).path.clone();
        Some((duel.items().to_vec(), chosen))
    }

    pub fn is_on(&self) -> bool {
        self.duel.borrow().is_some()
    }

    /// The photo the marks go to.
    pub fn current(&self) -> Option<Item> {
        self.duel
            .borrow()
            .as_ref()
            .map(|d| d.item(self.focus.get()).clone())
    }

    /// The photo on `lane`, for the tests.
    #[cfg(test)]
    pub fn on_lane(&self, lane: usize) -> Option<Item> {
        self.duel.borrow().as_ref().map(|d| d.item(lane).clone())
    }

    #[cfg(test)]
    pub fn fitted_ready(&self) -> bool {
        self.duel
            .borrow()
            .as_ref()
            .is_some_and(|d| (0..2).all(|l| self.fitted.borrow().contains_key(&d.item(l).path)))
    }

    #[cfg(test)]
    pub fn whole_ready(&self) -> bool {
        self.duel
            .borrow()
            .as_ref()
            .is_some_and(|d| (0..2).all(|l| self.whole.borrow().contains_key(&d.item(l).path)))
    }

    /// The zoom the photo on `lane` is drawn at now.
    #[cfg(test)]
    pub fn zoom_of(&self, lane: usize) -> Option<view::Zoom> {
        let pane = &self.lanes[lane].pane;
        zoom_for(self.shared.get(), pane.photo()?, pane.area())
    }

    /// An arrow: the candidate is the previous or next photo.
    pub fn step(&self, delta: isize) {
        if self.duel.borrow_mut().as_mut().is_some_and(|d| d.step(delta)) {
            self.show();
        }
    }

    /// S: the two photos trade sides.
    pub fn swap(&self) {
        if let Some(d) = self.duel.borrow_mut().as_mut() {
            d.swap();
        }
        self.show();
    }

    /// What the line under the photos says.
    #[cfg(test)]
    pub fn told(&self) -> String {
        self.message.text().into()
    }

    /// The photo that a marking key marks: the one with the focus. Nothing moves.
    pub fn marked(&self) -> Option<Item> {
        Some(self.duel.borrow_mut().as_mut()?.at(self.focus.get()).clone())
    }

    /// These photos have other marks: the two sides say so.
    pub fn update_marks(&self, photos: &[(PathBuf, revela_ajustes::Marks)]) {
        if let Some(d) = self.duel.borrow_mut().as_mut() {
            photos
                .iter()
                .for_each(|(photo, marks)| d.set_marks(photo, *marks));
        }
        self.show();
    }

    /// How the writes of marks went; gives what is said of them.
    pub fn marks_written(&self, went: &Wrote) -> Option<String> {
        self.unmarked.borrow_mut().wrote(went);
        self.show();
        self.unmarked.borrow().said()
    }

    /// Z: from fit to 100% (of the photo with the pointer, else the one with the focus), and back.
    pub fn zoom_toggle(&self) {
        if self.shared.get().is_some() {
            self.set_shared(None);
        } else {
            self.zoom(self.pointed(), Op::Hundred);
        }
    }

    fn pointed(&self) -> usize {
        self.pointer
            .get()
            .iter()
            .position(Option::is_some)
            .unwrap_or(self.focus.get())
    }

    /// Zooms around the pointer of `lane` (its middle without one). The whole pictures are asked for
    /// first when they are not here; the zoom waits for the one it is about.
    fn zoom(&self, lane: usize, op: Op) {
        if !self.is_on() {
            return;
        }
        self.request_whole();
        let pane = &self.lanes[lane].pane;
        let Some(photo) = pane.photo() else {
            self.pending.set(Some((lane, op)));
            self.show();
            return;
        };
        self.pending.set(None);
        let area = pane.area();
        let sf = pane.scale_factor().max(1) as f64;
        let at = self.pointer.get()[lane].map_or((area.0 / 2.0, area.1 / 2.0), |(x, y)| {
            ((x * sf) as f32, (y * sf) as f32)
        });
        let next = zoom_at(
            self.shared.get(),
            |s| match op {
                Op::Hundred => 1.0,
                Op::By(f) => s * f,
            },
            at,
            photo,
            area,
        );
        self.set_shared(next);
    }

    fn set_shared(&self, shared: Option<Shared>) {
        self.shared.set(shared);
        for lane in &self.lanes {
            lane.pane.set_shared(shared);
        }
    }

    fn arrived(&self, path: PathBuf, made: Option<(u32, u32, Vec<u8>)>, is_whole: bool) {
        let (loading, cache) = if is_whole {
            (&self.loading_whole, &self.whole)
        } else {
            (&self.loading, &self.fitted)
        };
        loading.borrow_mut().remove(&path);
        match made {
            Some((w, h, rgba)) => {
                // a picture that came after the person moved on is dropped
                if self.wanted().contains(&path) {
                    cache.borrow_mut().insert(path, texture(w, h, rgba));
                }
            }
            None => {
                self.failed.borrow_mut().insert(path);
            }
        }
        self.show();
        if let Some((lane, op)) = self.pending.get().filter(|_| is_whole)
            && self.lanes[lane].pane.photo().is_some()
        {
            self.zoom(lane, op);
        }
    }

    /// The photos whose pictures are kept: the two on show and the candidates one step away.
    fn wanted(&self) -> Vec<PathBuf> {
        let duel = self.duel.borrow();
        let Some(d) = duel.as_ref() else { return vec![] };
        let mut paths = vec![d.item(0).path.clone(), d.item(1).path.clone()];
        paths.extend(d.neighbours().into_iter().map(|i| d.item_at(i).path.clone()));
        paths
    }

    /// The whole pictures of the two photos shown are asked for (a zoom needs them).
    fn request_whole(&self) {
        let duel = self.duel.borrow();
        let Some(d) = duel.as_ref() else { return };
        for lane in 0..2 {
            let path = d.item(lane).path.clone();
            if !self.whole.borrow().contains_key(&path)
                && !self.failed.borrow().contains(&path)
                && self.loading_whole.borrow_mut().insert(path.clone())
            {
                spawn_load(path, None, self.done_whole.clone());
            }
        }
    }

    /// Shows the two photos with their marks and the focus, and gets the pictures ready.
    fn show(&self) {
        let (items, wanted) = {
            let duel = self.duel.borrow();
            let Some(d) = duel.as_ref() else { return };
            ([d.item(0).clone(), d.item(1).clone()], self.wanted())
        };
        self.fitted.borrow_mut().retain(|p, _| wanted.contains(p));
        self.whole.borrow_mut().retain(|p, _| wanted[..2].contains(p));
        // the two on show first, then the neighbours
        for path in &wanted {
            if !self.fitted.borrow().contains_key(path)
                && !self.failed.borrow().contains(path)
                && self.loading.borrow_mut().insert(path.clone())
            {
                spawn_load(path.clone(), Some(self.edge.get()), self.done.clone());
            }
        }
        if self.shared.get().is_some() {
            self.request_whole();
        }
        let mut lacking = false;
        let mut unreadable = false;
        for (i, (lane, item)) in self.lanes.iter().zip(&items).enumerate() {
            lane.marks.set(item);
            let (whole, fitted) = (
                self.whole.borrow().get(&item.path).cloned(),
                self.fitted.borrow().get(&item.path).cloned(),
            );
            let is_whole = whole.is_some();
            let tex = whole.or(fitted);
            lacking |= tex.is_none();
            unreadable |= self.failed.borrow().contains(&item.path);
            lane.pane.set(tex, is_whole);
            lane.pane.set_shared(self.shared.get());
            // a rejected photo stays, faded as in the grid
            lane.pane
                .set_opacity(if item.marks.flag == revela_ajustes::Flag::Rejected {
                    0.5
                } else {
                    1.0
                });
            if i == self.focus.get() {
                lane.frame.add_css_class("foco");
            } else {
                lane.frame.remove_css_class("foco");
            }
        }
        let text = if let Some(said) = self.unmarked.borrow().said() {
            said
        } else if unreadable {
            gettext("Não foi possível ler esta foto.")
        } else if lacking || self.pending.get().is_some() {
            gettext("Preparando a foto…")
        } else {
            gettext(
                "← → trocam a candidata. S troca as duas de lado. Z e a roda ampliam. Clique num lado para dar o foco a ele; 0 a 5, P, X, U e 6 a 9 marcam a foto com o foco. Esc ou Shift+C voltam.",
            )
        };
        self.message.set_text(&text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use revela_ajustes::Marks;

    fn item(name: &str) -> Item {
        Item {
            path: PathBuf::from(name),
            kind: revela_abrir::Kind::Common,
            taken: 0,
            marks: Marks::default(),
            edited: false,
            size: 1,
            modified: 1,
        }
    }

    fn duel(n: usize, start: usize) -> Duel {
        Duel::new(
            (0..n).map(|i| item(&format!("{i}.jpg"))).collect(),
            Path::new(&format!("{start}.jpg")),
        )
        .unwrap()
    }

    fn lanes(d: &Duel) -> (String, String) {
        (
            d.item(0).path.display().to_string(),
            d.item(1).path.display().to_string(),
        )
    }

    #[test]
    fn it_starts_with_the_first_two_and_needs_two() {
        assert_eq!(lanes(&duel(4, 0)), ("0.jpg".into(), "1.jpg".into()));
        assert_eq!(
            lanes(&duel(4, 3)),
            ("3.jpg".into(), "2.jpg".into()),
            "the last one is compared with the one before"
        );
        assert!(Duel::new(vec![item("0.jpg")], Path::new("0.jpg")).is_none());
        assert!(Duel::new(vec![], Path::new("0.jpg")).is_none());
    }

    #[test]
    fn the_candidate_steps_over_the_chosen_and_stops_at_the_ends() {
        let mut d = duel(4, 2);
        assert_eq!(lanes(&d).1, "3.jpg");
        assert!(!d.step(1) && lanes(&d).1 == "3.jpg", "no step past the last");
        assert!(d.step(-1), "from 3 back over the chosen 2");
        assert_eq!(lanes(&d).1, "1.jpg");
        assert!(d.step(-1) && lanes(&d).1 == "0.jpg");
        assert!(!d.step(-1) && lanes(&d).1 == "0.jpg", "no step before the first");
        assert!(d.step(1) && d.step(1), "from 0 over the chosen 2 to 3");
        assert_eq!(lanes(&d).1, "3.jpg");
        // the chosen is the first: the candidate never lands on it
        let mut d = duel(3, 0);
        assert!(
            !d.step(-1) && lanes(&d).1 == "1.jpg",
            "0 is the chosen, nothing before 1 but it"
        );
        // two photos: nowhere to step
        let mut d = duel(2, 0);
        assert!(!d.step(1) && !d.step(-1));
        assert_eq!(d.neighbours(), Vec::<usize>::new());
    }

    #[test]
    fn swapping_makes_the_candidate_the_chosen() {
        let mut d = duel(4, 0);
        d.step(1);
        assert_eq!(lanes(&d), ("0.jpg".into(), "2.jpg".into()));
        d.swap();
        assert_eq!(lanes(&d), ("2.jpg".into(), "0.jpg".into()));
        assert!(d.step(1), "the candidate steps from where it is, over the chosen");
        assert_eq!(lanes(&d), ("2.jpg".into(), "1.jpg".into()));
    }

    #[test]
    fn a_mark_goes_to_the_photo_on_the_lane_and_nothing_moves() {
        let mut d = duel(3, 0);
        for (lane, stars) in [(1, 2), (0, 4)] {
            let photo = d.at(lane).path.clone();
            d.set_marks(
                &photo,
                Marks {
                    stars,
                    ..Default::default()
                },
            );
        }
        assert_eq!(lanes(&d), ("0.jpg".into(), "1.jpg".into()));
        assert_eq!((d.item(0).marks.stars, d.item(1).marks.stars), (4, 2));
    }

    const AREA: (f32, f32) = (1200.0, 800.0);

    #[test]
    fn the_zoom_is_the_same_point_at_the_same_magnification_on_both() {
        // a 6000 x 4000 photo and the same scene at 3000 x 2000
        let (big, small) = ((6000.0, 4000.0), (3000.0, 2000.0));
        let s = zoom_at(None, |_| 1.0, (900.0, 300.0), big, AREA).unwrap();
        let (zb, zs) = (
            zoom_for(Some(s), big, AREA).unwrap(),
            zoom_for(Some(s), small, AREA).unwrap(),
        );
        assert_eq!(zb.scale, 1.0);
        assert!(
            (zs.scale - 2.0).abs() < 1e-6,
            "half the pixels, twice the scale: {}",
            zs.scale
        );
        assert!(
            (zb.centre.0 / big.0 - zs.centre.0 / small.0).abs() < 1e-6
                && (zb.centre.1 / big.1 - zs.centre.1 / small.1).abs() < 1e-6
        );
        // the point under the cursor of the big one is where it was before the zoom
        let before = (
            big.0 / 2.0 + (900.0 - 600.0) / view::fit_scale(big, AREA),
            big.1 / 2.0 + (300.0 - 400.0) / view::fit_scale(big, AREA),
        );
        let after = (
            zb.centre.0 + (900.0 - 600.0) / zb.scale,
            zb.centre.1 + (300.0 - 400.0) / zb.scale,
        );
        assert!((before.0 - after.0).abs() < 0.01 && (before.1 - after.1).abs() < 0.01);
        // the same sizes: the same scale and the same centre
        let same = zoom_for(Some(s), big, AREA).unwrap();
        assert_eq!(same, zb);
    }

    #[test]
    fn a_drag_moves_both_by_the_same_part_of_the_photo() {
        let (big, small) = ((6000.0, 4000.0), (3000.0, 2000.0));
        let s = zoom_at(None, |_| 1.0, (600.0, 400.0), big, AREA).unwrap();
        let moved = pan(s, (-300.0, 0.0), big, AREA).unwrap();
        // 300 device pixels at scale 1 is 300 of 6000 pixels: 5% of the photo, to the right
        assert!((moved.centre.0 - s.centre.0 - 0.05).abs() < 1e-5 && moved.centre.1 == s.centre.1);
        let (a, b) = (
            zoom_for(Some(s), small, AREA).unwrap(),
            zoom_for(Some(moved), small, AREA).unwrap(),
        );
        assert!((b.centre.0 - a.centre.0 - 0.05 * small.0).abs() < 0.01);
        // a drag far outside stops at the edge of the photo
        let far = pan(s, (-1e6, 0.0), big, AREA).unwrap();
        assert_eq!(zoom_for(Some(far), big, AREA).unwrap().centre.0, 5400.0);
    }

    #[test]
    fn zooming_out_to_fit_ends_the_zoom_and_100_on_a_small_photo_is_fit() {
        let big = (6000.0, 4000.0);
        let s = zoom_at(None, |_| 1.0, (0.0, 0.0), big, AREA);
        assert_eq!(zoom_at(s, |_| 0.1, (0.0, 0.0), big, AREA), None);
        // a photo smaller than the area has no zoom to show: its fit is its 100%
        assert_eq!(
            zoom_for(s, (600.0, 400.0), AREA).map(|z| z.scale > 1.0),
            Some(true),
            "the same field of view, enlarged"
        );
        assert_eq!(zoom_at(None, |_| 1.0, (0.0, 0.0), (600.0, 400.0), AREA), None);
    }
}
