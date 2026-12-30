//! The healing tool ("Corretivo") of Revelar: the section of the panel (the two modes, the list of
//! corrections, the bars of the one chosen) and the outlines drawn over the photo. A click on a
//! blemish makes a round correction, a drag a correction the shape of the stroke; the source is
//! picked from the photo's own small grey picture and can be dragged. Everything a correction
//! holds is in the edits, so every change goes through `changed` and `settle` like the panel's
//! bars do, and undo has nothing of its own to know.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::{gdk, glib, prelude::*};
use gtk4 as gtk;
use revela_ajustes::{
    Correction, Edits, HEAL_SIZE_LEAST, HEAL_SIZE_MOST, HealMode, MAX_CORRECTIONS, dist_to_line,
};

use crate::i18n::gettext;
use crate::masks_tool::{PhotoView, photo_view};
use crate::{Slider, Ui};

/// A stroke takes a new point when the pointer has moved this far, in pixels (the masks' brush uses the same).
const POINT_EVERY: f64 = 2.0;
/// The most points one stroke keeps (our own design: a long drag is a stroke of a line, not a drawing; the search for its source reads them all).
const MOST_POINTS: usize = 256;
/// The side of the source's handle, in pixels (the same as the masks' handles).
const HANDLE: f64 = 6.0;
/// The colour of the outlines (the same yellow as the lens guides and the masks' handles).
/// How faint the outlines of the corrections not chosen are, and the pixels under which two points of an outline merge, and
/// the list's tallest height before it scrolls (our own design: the chosen one reads first, a stroke's outline stays light, the panel stays short).
const FAINT: f64 = 0.55;
const MERGE: f64 = 3.0;
const LIST_HEIGHT: i32 = 220;
/// One row of the list, as `.lista-mascaras row` draws it (28 px and its padding).
const ROW_HEIGHT: i32 = 30;
/// How many diameters beside the place the fallback source lies (our own design: clear of the place's own fade).
const FALLBACK_DIAMETERS: f32 = 2.5;
const GUIDE: (f64, f64, f64) = (1.0, 0.85, 0.2);

/// What the next correction is made with (the person's last choice; each correction keeps its own).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    pub mode: HealMode,
    pub size: f32,
    pub softness: f32,
    pub opacity: f32,
}

impl Default for Settings {
    fn default() -> Self {
        let c = Correction::default();
        Settings {
            mode: c.mode,
            size: c.size,
            softness: c.softness,
            opacity: c.opacity,
        }
    }
}

/// What a drag on the photo is doing.
#[derive(Debug, Clone)]
enum Drag {
    /// A new correction being drawn: its points so far.
    Stroke(Vec<[f32; 2]>),
    /// The chosen correction's source, and where the press was relative to it (parts of the photo).
    Source([f32; 2]),
}

pub struct HealingTools {
    pub section: gtk::Expander,
    /// The correction chosen (an index into the edits' corrections).
    pub selected: Rc<Cell<Option<usize>>>,
    list: gtk::ListBox,
    /// What the list shows now (the mode of each row), so it is rebuilt only when that changes.
    shown: RefCell<Vec<HealMode>>,
    modes: [gtk::ToggleButton; 2],
    pub bars: [gtk::Scale; 3],
    outlines: gtk::CheckButton,
    pub settings: Rc<Cell<Settings>>,
    pub frame: gtk::DrawingArea,
    drag: RefCell<Option<Drag>>,
}

// ---- the sums, apart from the window so they are tested alone ----

/// Where to copy from when the search finds nothing: beside the place, clear of it (the width of the
/// stroke and two and a half diameters over), to the right if that fits the photo, else to the left.
pub fn fallback_source(points: &[[f32; 2]], size: f32, photo: (u32, u32)) -> [f32; 2] {
    let first = points.first().copied().unwrap_or([0.5, 0.5]);
    let (lo, hi) = points
        .iter()
        .fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p[0]), hi.max(p[0])));
    let by = (hi - lo).max(0.0) + FALLBACK_DIAMETERS * size * photo.0.max(photo.1) as f32 / photo.0 as f32;
    // measured from the line's far end on the side it goes to, so the copy does not start on the stroke
    let x = if hi + by <= 1.0 {
        first[0] + (hi - first[0]) + by
    } else {
        first[0] - (first[0] - lo) - by
    };
    [x.clamp(0.0, 1.0), first[1]]
}

/// True when the point `p` of the area is within `r` of the line of `points` (parts of the photo).
fn near_line(view: &PhotoView, points: &[[f32; 2]], shift: [f32; 2], r: f64, p: (f64, f64)) -> bool {
    let line: Vec<[f32; 2]> = points
        .iter()
        .filter_map(|q| {
            view.to_area([q[0] + shift[0], q[1] + shift[1]])
                .map(|(x, y)| [x as f32, y as f32])
        })
        .collect();
    !line.is_empty() && (dist_to_line([p.0 as f32, p.1 as f32], &line) as f64) <= r
}

/// The radius, in pixels of the area, of a correction of `size` (parts of the long side).
fn area_radius(view: &PhotoView, size: f32, crop: &revela_ajustes::Crop) -> f64 {
    size as f64 * view.photo.0.max(view.photo.1) as f64 / 2.0 / view.photo_pixels_per_pixel(crop)
}

// ---- the panel ----

/// How a bar reads and writes the chosen correction.
type Access = (fn(&Correction) -> f32, fn(&mut Correction, f32));

#[allow(clippy::too_many_arguments)] // a bar's name, its range, how it reads and writes, and its look
fn bar(
    body: &gtk::Box,
    sliders: &mut Vec<Slider>,
    chosen: &Rc<Cell<Option<usize>>>,
    settings: &Rc<Cell<Settings>>,
    name: &str,
    range: (f64, f64),
    (get, set): Access,
    shown: fn(f32) -> String,
) -> gtk::Scale {
    let (scale, value) = crate::slider_row(body, name, range.0, range.1);
    // the size changes in steps of a few per cent, finer than the bar's own rounding
    scale.set_round_digits(-1);
    let default = get(&Correction::default());
    let (c1, c2, s1) = (chosen.clone(), chosen.clone(), settings.clone());
    sliders.push(Slider {
        scale: scale.clone(),
        value,
        // with none chosen the bar shows what the next correction is made with
        get: Box::new(move |e| match c1.get().and_then(|i| e.healing.get(i)) {
            Some(c) => get(c),
            None => get(&Correction {
                size: s1.get().size,
                softness: s1.get().softness,
                opacity: s1.get().opacity,
                ..Default::default()
            }),
        }),
        set: Box::new(move |e, v| {
            if let Some(c) = c2.get().and_then(|i| e.healing.get_mut(i)) {
                set(c, v);
            }
        }),
        default,
        shown,
    });
    scale
}

/// The buttons that put a section back to its defaults, each with how.
type Resets = crate::masks_tool::Resets;

/// The section, its controls and the frame laid over the photo. The bars join `sliders`, so the panel's
/// own wiring reads and writes them.
pub fn build(
    panel: &gtk::Box,
    sliders: &mut Vec<Slider>,
    targets: &mut Vec<crate::palette::Target>,
    resets: &mut Resets,
    frame: gtk::DrawingArea,
) -> HealingTools {
    let (section, body, restore) = crate::section(&gettext("Corretivo"));
    section.set_expanded(false);
    resets.push((restore, |e| e.healing.clear()));
    panel.append(&section);
    let chosen: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
    let settings = Rc::new(Cell::new(Settings::default()));

    // the two modes, as the one pair of buttons: they set the chosen correction's, or the next one's
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    row.set_homogeneous(true);
    let heal = gtk::ToggleButton::with_label(&gettext("Corrigir"));
    heal.set_tooltip_text(Some(&gettext(
        "Corrigir: a textura da origem com o tom e a luz da borda",
    )));
    let copy = gtk::ToggleButton::with_label(&gettext("Clonar"));
    copy.set_tooltip_text(Some(&gettext("Clonar: uma cópia fiel da origem")));
    copy.set_group(Some(&heal));
    heal.set_active(true);
    row.append(&heal);
    row.append(&copy);
    body.append(&row);

    let bars = [
        bar(
            &body,
            sliders,
            &chosen,
            &settings,
            &gettext("Tamanho"),
            (HEAL_SIZE_LEAST as f64, HEAL_SIZE_MOST as f64),
            (|c| c.size, |c, v| c.size = v),
            crate::percent,
        ),
        bar(
            &body,
            sliders,
            &chosen,
            &settings,
            &gettext("Suavidade"),
            (0.0, 1.0),
            (|c| c.softness, |c, v| c.softness = v),
            crate::amount,
        ),
        bar(
            &body,
            sliders,
            &chosen,
            &settings,
            &gettext("Opacidade"),
            (0.0, 1.0),
            (|c| c.opacity, |c, v| c.opacity = v),
            crate::amount,
        ),
    ];
    bars[0].set_tooltip_text(Some(&gettext(
        "O diâmetro da correção, em parte do lado maior da foto ([ e ] mudam)",
    )));
    bars[1].set_tooltip_text(Some(&gettext("Quanto da borda cai aos poucos")));

    let outlines = crate::check_in_a_column(&gettext("Mostrar as correções"));
    outlines.set_active(true);
    outlines.add_css_class("controle");
    outlines.set_tooltip_text(Some(&gettext(
        "Mostra o contorno de cada correção e a sua origem sobre a foto",
    )));
    body.append(&outlines);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.add_css_class("lista-mascaras");
    list.set_margin_top(6);
    list.update_property(&[gtk::accessible::Property::Label(&gettext("Correções da foto"))]);
    let scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .max_content_height(LIST_HEIGHT)
        .propagate_natural_height(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    body.append(&scroll);
    body.append(&crate::hint(&gettext("Clique no defeito ou arraste sobre ele: a origem se escolhe sozinha e pode ser arrastada. [ e ] mudam o tamanho, , e . também; Delete apaga a correção escolhida. Até 200 correções por foto.")));

    let words = [
        gettext("Corretivo"),
        gettext("Corrigir"),
        gettext("Clonar"),
        gettext("Tamanho"),
        gettext("Suavidade"),
        gettext("Opacidade"),
        gettext("Mostrar as correções"),
    ];
    crate::add_target(
        targets,
        &section,
        &gettext("Corretivo"),
        None,
        section.upcast_ref(),
        &words.join(" "),
    );

    HealingTools {
        section,
        selected: chosen,
        list,
        shown: RefCell::new(vec![]),
        modes: [heal, copy],
        bars,
        outlines,
        settings,
        frame,
        drag: RefCell::new(None),
    }
}

// ---- state the window reads ----

impl HealingTools {
    /// True in the middle of a drag over the photo.
    pub fn dragging(&self) -> bool {
        self.drag.borrow().is_some()
    }

    /// The two mode buttons and the check that shows the outlines (the proofs press them).
    #[cfg(test)]
    pub fn controls(&self) -> (&[gtk::ToggleButton; 2], &gtk::CheckButton) {
        (&self.modes, &self.outlines)
    }

    /// True while the corrections are being edited: the section is open, in the Pro.
    pub fn is_open(&self, pro: bool) -> bool {
        pro && self.section.is_expanded()
    }
}

fn now(ui: &Rc<Ui>) -> Edits {
    ui.state.borrow().history.current().clone()
}

fn pro(ui: &Rc<Ui>) -> bool {
    ui.mode.get() == crate::simple::Mode::Pro
}

fn mode_word(mode: HealMode) -> String {
    match mode {
        HealMode::Heal => gettext("Corrigir"),
        HealMode::Clone => gettext("Clonar"),
    }
}

/// The section as the edits and the choice now have it: the list, the mode buttons. Called whenever the
/// edits change from outside (opening, undo, a paste).
pub fn sync(ui: &Rc<Ui>) {
    let t = &ui.healing;
    let e = now(ui);
    if t.selected.get().is_some_and(|i| i >= e.healing.len()) {
        t.selected.set(None);
    }
    let rows: Vec<HealMode> = e.healing.iter().map(|c| c.mode).collect();
    ui.state.borrow_mut().quiet = true;
    if *t.shown.borrow() != rows {
        rebuild(ui, &e);
        *t.shown.borrow_mut() = rows;
    }
    match t.selected.get().and_then(|i| t.list.row_at_index(i as i32)) {
        Some(row) => t.list.select_row(Some(&row)),
        None => t.list.unselect_all(),
    }
    let mode = t
        .selected
        .get()
        .and_then(|i| e.healing.get(i))
        .map_or(t.settings.get().mode, |c| c.mode);
    t.modes[(mode == HealMode::Clone) as usize].set_active(true);
    ui.state.borrow_mut().quiet = false;
    t.frame.queue_draw();
}

/// The list of corrections made again from the edits.
fn rebuild(ui: &Rc<Ui>, e: &Edits) {
    let t = &ui.healing;
    while let Some(row) = t.list.first_child() {
        t.list.remove(&row);
    }
    for (i, c) in e.healing.iter().enumerate() {
        let name = gtk::Label::new(Some(&format!("{} {}", mode_word(c.mode), i + 1)));
        name.set_xalign(0.0);
        name.set_hexpand(true);
        let trash = gtk::Button::from_icon_name("edit-delete-symbolic");
        trash.add_css_class("flat");
        trash.set_tooltip_text(Some(&gettext("Apagar esta correção")));
        trash.update_property(&[gtk::accessible::Property::Label(&gettext("Apagar esta correção"))]);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.append(&name);
        row.append(&trash);
        t.list.append(&row);
        let weak = Rc::downgrade(ui);
        trash.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                // after the click is over, so the list is not rebuilt under the button that was clicked
                glib::idle_add_local_once(move || remove(&ui, i));
            }
        });
    }
    // the scroller keeps the height it had when the list was shorter: ask for every row, up to the tallest height
    if let Some(scroll) = t
        .list
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
    {
        scroll.set_min_content_height((e.healing.len() as i32 * ROW_HEIGHT).min(LIST_HEIGHT));
    }
}

/// A change in one go: one undo step.
fn commit(ui: &Rc<Ui>, f: impl FnOnce(&mut Edits)) {
    crate::settle(ui);
    let mut e = now(ui);
    f(&mut e);
    crate::changed(ui, e);
    crate::settle(ui);
}

/// Takes the correction at `i` away.
pub fn remove(ui: &Rc<Ui>, i: usize) {
    if i >= now(ui).healing.len() {
        return;
    }
    commit(ui, |e| {
        e.healing.remove(i);
    });
    let left = now(ui).healing.len();
    ui.healing.selected.set(
        match ui.healing.selected.get() {
            Some(s) if s == i => None,
            Some(s) if s > i => Some(s - 1),
            other => other,
        }
        .filter(|&s| s < left),
    );
    crate::set_sliders(ui);
    crate::request(ui);
}

/// Delete: takes the chosen correction away, when the tool is open and one is chosen. Says whether it did.
pub fn delete_chosen(ui: &Rc<Ui>) -> bool {
    match ui.healing.selected.get() {
        Some(i) if ui.healing.is_open(pro(ui)) => {
            remove(ui, i);
            true
        }
        _ => false,
    }
}

/// Q: opens or closes the tool (the section and what it draws over the photo).
pub fn toggle(ui: &Rc<Ui>) {
    if !pro(ui) {
        crate::set_mode(ui, crate::simple::Mode::Pro);
    }
    let open = ui.healing.section.is_expanded();
    ui.healing.section.set_expanded(!open);
}

/// True while the tool is open, so `[` and `]` are its size's.
pub fn size_active(ui: &Rc<Ui>) -> bool {
    ui.healing.is_open(pro(ui))
}

/// `[`, `]`, `,` and `.`: the size of the chosen correction, or of the next one.
pub fn resize(ui: &Rc<Ui>, larger: bool) {
    let bar = &ui.healing.bars[0];
    bar.set_value(crate::masks_tool::stepped(bar.value() as f32, larger) as f64);
}

// ---- wiring ----

pub fn connect(ui: &Rc<Ui>) {
    let t = &ui.healing;
    let weak = Rc::downgrade(ui);
    t.section.connect_expanded_notify(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        // one tool at a time takes the pointer
        if ui.healing.section.is_expanded() {
            ui.masks.section.set_expanded(false);
        }
        ui.healing.frame.queue_draw();
        crate::request(&ui);
    });
    let weak = Rc::downgrade(ui);
    t.list.connect_row_selected(move |_, row| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.state.borrow().quiet {
            return;
        }
        ui.healing.selected.set(row.map(|r| r.index() as usize));
        crate::set_sliders(&ui);
        crate::request(&ui);
    });
    let weak = Rc::downgrade(ui);
    t.outlines.connect_toggled(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.healing.frame.queue_draw();
        }
    });
    // what the bars show is what the next correction is made with
    for (i, scale) in t.bars.iter().enumerate() {
        let weak = Rc::downgrade(ui);
        scale.connect_value_changed(move |s| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = ui.healing.settings.get();
            let v = s.value() as f32;
            match i {
                0 => st.size = v,
                1 => st.softness = v,
                _ => st.opacity = v,
            }
            ui.healing.settings.set(st);
            ui.healing.frame.queue_draw();
        });
    }
    for (button, mode) in t.modes.iter().zip([HealMode::Heal, HealMode::Clone]) {
        let weak = Rc::downgrade(ui);
        button.connect_toggled(move |b| {
            let Some(ui) = weak.upgrade() else { return };
            if !b.is_active() || ui.state.borrow().quiet {
                return;
            }
            let mut st = ui.healing.settings.get();
            st.mode = mode;
            ui.healing.settings.set(st);
            if let Some(i) = ui.healing.selected.get() {
                commit(&ui, |e| {
                    if let Some(c) = e.healing.get_mut(i) {
                        c.mode = mode;
                    }
                });
                // the list's names say the mode
                sync(&ui);
            }
        });
    }
    let weak = Rc::downgrade(ui);
    t.frame.set_draw_func(move |_, cr, _, _| {
        if let Some(ui) = weak.upgrade() {
            draw(&ui, cr);
        }
    });
    let motion = gtk::EventControllerMotion::new();
    let weak = Rc::downgrade(ui);
    motion.connect_motion(move |_, _, _| {
        if let Some(ui) = weak.upgrade()
            && size_active(&ui)
        {
            ui.healing.frame.queue_draw();
        }
    });
    let weak = Rc::downgrade(ui);
    motion.connect_leave(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.healing.frame.queue_draw();
        }
    });
    ui.picture.add_controller(motion);

    let drag = gtk::GestureDrag::new();
    drag.set_button(gdk::BUTTON_PRIMARY);
    let weak = Rc::downgrade(ui);
    drag.connect_drag_begin(move |_, x, y| {
        if let Some(ui) = weak.upgrade() {
            begin(&ui, x, y);
        }
    });
    let weak = Rc::downgrade(ui);
    drag.connect_drag_update(move |g, dx, dy| {
        if let Some(ui) = weak.upgrade() {
            update(&ui, g.start_point().unwrap_or_default(), dx, dy);
        }
    });
    let weak = Rc::downgrade(ui);
    drag.connect_drag_end(move |_, _, _| {
        if let Some(ui) = weak.upgrade() {
            end(&ui);
        }
    });
    let weak = Rc::downgrade(ui);
    drag.connect_cancel(move |_, _| {
        if let Some(ui) = weak.upgrade() {
            end(&ui);
        }
    });
    ui.picture.add_controller(drag);
}

/// The photo as the area shows it now, when the corrections can be edited on it.
fn view_of(ui: &Rc<Ui>) -> Option<PhotoView> {
    if !ui.healing.is_open(pro(ui)) {
        return None;
    }
    photo_view(ui)
}

/// A drag is one step whatever the pauses in it: the timer `changed` starts is taken away, and `end` settles.
fn hold(ui: &Rc<Ui>) {
    if let Some(t) = ui.state.borrow_mut().settle_timer.take() {
        t.remove();
    }
}

fn begin(ui: &Rc<Ui>, x: f64, y: f64) {
    *ui.healing.drag.borrow_mut() = None;
    // Space with a press is the pan's
    if ui.state.borrow().space_down.is_some() {
        return;
    }
    let Some(view) = view_of(ui) else { return };
    let Some(at) = view.to_photo(x, y) else { return };
    press_at(ui, &view, (x, y), at);
}

/// A press at (x, y) of the area, which is `at` on the photo: the chosen correction's source is
/// grabbed, another correction is chosen, or a new one begins.
fn press_at(ui: &Rc<Ui>, view: &PhotoView, (x, y): (f64, f64), at: [f32; 2]) {
    crate::settle(ui);
    let e = now(ui);
    let outlines = ui.healing.outlines.is_active();
    if outlines {
        // the chosen one's source first, as it is drawn over the others
        if let Some(c) = ui.healing.selected.get().and_then(|i| e.healing.get(i)) {
            let r = area_radius(view, c.size, &e.crop);
            if near_line(view, &c.points, c.offset(), r.max(HANDLE), (x, y)) {
                let off = [c.source[0] - at[0], c.source[1] - at[1]];
                *ui.healing.drag.borrow_mut() = Some(Drag::Source(off));
                return;
            }
        }
        // a press on a correction chooses it (the last drawn is on top)
        let hit = e
            .healing
            .iter()
            .enumerate()
            .rev()
            .find(|(_, c)| {
                near_line(
                    view,
                    &c.points,
                    [0.0, 0.0],
                    area_radius(view, c.size, &e.crop).max(HANDLE),
                    (x, y),
                )
            })
            .map(|(i, _)| i);
        if let Some(i) = hit {
            ui.healing.selected.set(Some(i));
            crate::set_sliders(ui);
            ui.healing.frame.queue_draw();
            return;
        }
    }
    *ui.healing.drag.borrow_mut() = Some(Drag::Stroke(vec![at]));
    ui.healing.frame.queue_draw();
}

fn update(ui: &Rc<Ui>, (x0, y0): (f64, f64), dx: f64, dy: f64) {
    let Some(drag) = ui.healing.drag.borrow().clone() else {
        return;
    };
    let Some(view) = view_of(ui) else { return };
    let (x, y) = (x0 + dx, y0 + dy);
    let Some(at) = view.to_photo(x, y) else { return };
    match drag {
        Drag::Source(off) => {
            let Some(i) = ui.healing.selected.get() else {
                return;
            };
            let mut e = now(ui);
            let Some(c) = e.healing.get_mut(i) else { return };
            c.source = [(at[0] + off[0]).clamp(0.0, 1.0), (at[1] + off[1]).clamp(0.0, 1.0)];
            crate::changed(ui, e);
            hold(ui);
        }
        Drag::Stroke(mut points) => {
            // a point only when the pointer has gone a little way: a stroke of every twitch is a long file
            let Some((lx, ly)) = points.last().and_then(|&p| view.to_area(p)) else {
                return;
            };
            if (lx - x).hypot(ly - y) < POINT_EVERY || points.len() >= MOST_POINTS {
                return;
            }
            points.push(at);
            *ui.healing.drag.borrow_mut() = Some(Drag::Stroke(points));
        }
    }
    ui.healing.frame.queue_draw();
}

fn end(ui: &Rc<Ui>) {
    let Some(drag) = ui.healing.drag.borrow_mut().take() else {
        return;
    };
    match drag {
        Drag::Source(_) => {
            crate::settle(ui);
        }
        Drag::Stroke(points) => add(ui, points),
    }
    ui.healing.frame.queue_draw();
}

/// Makes a correction over `points` with the settings now, its source found on its own, chosen.
pub fn add(ui: &Rc<Ui>, points: Vec<[f32; 2]>) {
    let s = ui.healing.settings.get();
    let (photo, full) = {
        let st = ui.state.borrow();
        (st.size, st.history.current().healing.len() >= MAX_CORRECTIONS)
    };
    if points.is_empty() || ui.state.borrow().photo.is_none() {
        return;
    }
    if full {
        crate::show_notice(ui, &gettext("Já são 200 correções: apague uma para fazer outra"));
        return;
    }
    // shortcut: waits on the render thread (a develop at most), as the colour picker does.
    let found = ui
        .state
        .borrow()
        .worker
        .heal_source(points.clone(), s.size)
        .recv()
        .ok()
        .flatten();
    let source = found.unwrap_or_else(|| fallback_source(&points, s.size, photo));
    let mut at = None;
    commit(ui, |e| {
        e.healing.push(Correction {
            mode: s.mode,
            points,
            source,
            size: s.size,
            softness: s.softness,
            opacity: s.opacity,
        });
        at = Some(e.healing.len() - 1);
    });
    ui.healing.selected.set(at);
    crate::set_sliders(ui);
    crate::request(ui);
}

#[cfg(test)]
/// The chosen correction's source moved to `to` (a point of the photo): one step. For the proofs and the keys.
pub fn move_source(ui: &Rc<Ui>, to: [f32; 2]) {
    let Some(i) = ui.healing.selected.get() else {
        return;
    };
    commit(ui, |e| {
        if let Some(c) = e.healing.get_mut(i) {
            c.source = to;
        }
    });
    ui.healing.frame.queue_draw();
    crate::request(ui);
}

// ---- drawing ----

/// The outline of a round or stroked correction: a circle for one point, else the line's two sides with a
/// half circle at each end. `line` is in pixels of the area, `r` its radius.
fn outline(cr: &gtk::cairo::Context, line: &[(f64, f64)], r: f64) {
    let r = r.max(1.0);
    // points closer than a few pixels add nothing to the outline
    let mut pts: Vec<(f64, f64)> = vec![];
    for &p in line {
        if pts.last().is_none_or(|q| (q.0 - p.0).hypot(q.1 - p.1) >= MERGE) {
            pts.push(p);
        }
    }
    if pts.len() < 2 {
        let c = pts.first().or(line.first()).copied().unwrap_or((0.0, 0.0));
        cr.new_sub_path();
        cr.arc(c.0, c.1, r, 0.0, std::f64::consts::TAU);
        return;
    }
    // the normal at each point: the sum of the two segments' directions turned a quarter
    let dir = |a: (f64, f64), b: (f64, f64)| {
        let l = (b.0 - a.0).hypot(b.1 - a.1).max(1e-9);
        ((b.0 - a.0) / l, (b.1 - a.1) / l)
    };
    let n = pts.len();
    let normals: Vec<(f64, f64)> = (0..n)
        .map(|i| {
            let (a, b) = (
                dir(pts[i.saturating_sub(1)], pts[i]),
                dir(pts[i], pts[(i + 1).min(n - 1)]),
            );
            let s = (a.0 + b.0, a.1 + b.1);
            let l = s.0.hypot(s.1).max(1e-9);
            (-s.1 / l, s.0 / l)
        })
        .collect();
    let (first, last) = (dir(pts[0], pts[1]), dir(pts[n - 2], pts[n - 1]));
    cr.new_sub_path();
    for (i, p) in pts.iter().enumerate() {
        let (x, y) = (p.0 + normals[i].0 * r, p.1 + normals[i].1 * r);
        if i == 0 {
            cr.move_to(x, y)
        } else {
            cr.line_to(x, y)
        }
    }
    let end = last.1.atan2(last.0);
    cr.arc_negative(
        pts[n - 1].0,
        pts[n - 1].1,
        r,
        end + std::f64::consts::FRAC_PI_2,
        end - std::f64::consts::FRAC_PI_2,
    );
    for (i, p) in pts.iter().enumerate().rev() {
        cr.line_to(p.0 - normals[i].0 * r, p.1 - normals[i].1 * r);
    }
    let start = first.1.atan2(first.0);
    cr.arc_negative(
        pts[0].0,
        pts[0].1,
        r,
        start - std::f64::consts::FRAC_PI_2,
        start - 3.0 * std::f64::consts::FRAC_PI_2,
    );
    cr.close_path();
}

fn draw(ui: &Rc<Ui>, cr: &gtk::cairo::Context) {
    let Some(view) = view_of(ui) else { return };
    let e = now(ui);
    let area = |points: &[[f32; 2]], shift: [f32; 2]| -> Vec<(f64, f64)> {
        points
            .iter()
            .filter_map(|p| view.to_area([p[0] + shift[0], p[1] + shift[1]]))
            .collect()
    };
    cr.set_line_width(1.0);
    if ui.healing.outlines.is_active() {
        for (i, c) in e.healing.iter().enumerate() {
            let chosen = ui.healing.selected.get() == Some(i);
            let r = area_radius(&view, c.size, &e.crop);
            let line = area(&c.points, [0.0, 0.0]);
            if line.is_empty() {
                continue;
            }
            // the others fainter, so the chosen one reads first
            cr.set_source_rgba(GUIDE.0, GUIDE.1, GUIDE.2, if chosen { 1.0 } else { FAINT });
            outline(cr, &line, r);
            let _ = cr.stroke();
            if chosen {
                let from = area(&c.points[..1], [0.0, 0.0]);
                let source = area(&c.points, c.offset());
                if let (Some(a), Some(b)) = (from.first(), source.first()) {
                    // the source with a dashed outline, a thin line to it, and a handle at its heart
                    cr.set_dash(&[4.0, 4.0], 0.0);
                    outline(cr, &source, r);
                    let _ = cr.stroke();
                    cr.set_dash(&[], 0.0);
                    cr.move_to(a.0, a.1);
                    cr.line_to(b.0, b.1);
                    let _ = cr.stroke();
                    cr.rectangle(b.0 - HANDLE / 2.0, b.1 - HANDLE / 2.0, HANDLE, HANDLE);
                    let _ = cr.fill();
                }
            }
        }
    }
    cr.set_source_rgb(GUIDE.0, GUIDE.1, GUIDE.2);
    let size = ui.healing.settings.get().size;
    let r = area_radius(&view, size, &e.crop);
    match ui.healing.drag.borrow().as_ref() {
        // the stroke being drawn
        Some(Drag::Stroke(points)) => {
            outline(cr, &area(points, [0.0, 0.0]), r);
            let _ = cr.stroke();
        }
        // the circle the next click makes, under the pointer
        None => {
            if let Some((x, y)) = ui.state.borrow().pointer {
                cr.new_sub_path();
                cr.arc(x, y, r.max(1.0), 0.0, std::f64::consts::TAU);
                let _ = cr.stroke();
            }
        }
        Some(Drag::Source(_)) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fallback_source_is_beside_the_place_clear_of_it_and_inside_the_photo() {
        let photo = (3000, 2000);
        let s = fallback_source(&[[0.3, 0.5]], 0.03, photo);
        assert!(s[0] > 0.3 && s[1] == 0.5 && s[0] <= 1.0, "{s:?}");
        // at the right edge it goes to the left
        let s = fallback_source(&[[0.98, 0.5]], 0.03, photo);
        assert!(s[0] < 0.98 && s[0] >= 0.0, "{s:?}");
        // a stroke's copy starts past the stroke's far end, not on it
        let s = fallback_source(&[[0.3, 0.5], [0.5, 0.5]], 0.03, photo);
        assert!(s[0] > 0.5, "{s:?}");
        // a place too wide to fit either side stays inside the photo
        let s = fallback_source(&[[0.5, 0.5]], 0.2, (100, 100));
        assert!((0.0..=1.0).contains(&s[0]));
    }

    #[test]
    fn the_settings_start_as_a_correction_does() {
        let c = Correction::default();
        let s = Settings::default();
        assert_eq!(
            (s.mode, s.size, s.softness, s.opacity),
            (c.mode, c.size, c.softness, c.opacity)
        );
    }
}
