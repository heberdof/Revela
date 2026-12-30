//! The masks of Revelar: the section at the top of the panel (the buttons that make each kind, the
//! list, the controls of the one chosen) and the handles drawn over the photo. The mask chosen
//! shows in red while the section is open. Everything a mask holds is in the edits, so every
//! change here goes through `changed` and `settle` like the panel's bars do, and undo has nothing
//! of its own to know.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gtk::{gdk, glib, prelude::*};
use gtk4 as gtk;
use revela_ajustes::{ColourRange, Crop, Edits, Found, Geometry, LumRange, MAX_MASKS, Mask, Shape, Stroke};

use crate::i18n::{gettext, pgettext};
use crate::{Slider, Ui, crop_tool, found, view};

/// How near (in pixels) a press must be to grab a handle (our own design: a little more than a handle's own size).
const GRAB: f64 = 10.0;
/// The side of a handle's square, in pixels (the same as the lens guides' ends).
const HANDLE: f64 = 6.0;
/// The smallest radius an ellipse can be dragged to, in parts of the long side (our own design: a few pixels on a screen).
const SMALLEST_RADIUS: f32 = 0.005;
/// The brush's smallest and largest diameter, in parts of the long side (our own design: from a few pixels to half the photo).
const SIZE_LEAST: f32 = 0.005;
const SIZE_MOST: f32 = 0.5;
/// How much `[` and `]` change the size at a press (our own design: about ten presses to double).
const SIZE_STEP: f32 = 1.07;
/// A stroke takes a new point when the pointer has moved this far, in pixels (our own design: finer than the eye sees on a line, coarse enough to keep a stroke's file small).
const POINT_EVERY: f64 = 2.0;
/// What a drag across the photo must be, in pixels, to draw a new gradient (our own design: a slip of the hand is not a line; the lens guides use 12).
const SHORTEST_LINE: f64 = 8.0;

/// The kinds of mask the buttons make.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Linear,
    Radial,
    Brush,
    /// Found by the program (see `found`), then a mask like the others.
    Found(Found),
}

/// Every kind, in the order of the buttons: those placed by hand, then those the program finds.
const KINDS: [Kind; 6] = [
    Kind::Linear,
    Kind::Radial,
    Kind::Brush,
    Kind::Found(Found::Sky),
    Kind::Found(Found::Person),
    Kind::Found(Found::Subject),
];

impl Kind {
    /// What the button says, which begins the name of its masks, and what it says of itself.
    fn words(self) -> (String, String) {
        match self {
            Kind::Linear => (
                gettext("Gradiente"),
                gettext("Gradiente linear: cheio no começo, nada no fim"),
            ),
            Kind::Radial => (
                gettext("Radial"),
                gettext("Radial: uma elipse, com o centro e dois raios"),
            ),
            Kind::Brush => (gettext("Pincel"), gettext("Pincel: pinta a máscara na foto")),
            Kind::Found(of) => {
                let of = found::about(of);
                (of.name, of.tip)
            }
        }
    }

    fn of(shape: &Shape) -> Kind {
        match shape {
            Shape::Linear { .. } => Kind::Linear,
            Shape::Radial { .. } => Kind::Radial,
            Shape::Brush { .. } => Kind::Brush,
            Shape::Map { of, .. } => Kind::Found(*of),
        }
    }
}

/// The brush's settings for the next stroke (not edits: each stroke keeps its own).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Brush {
    pub size: f32,
    pub softness: f32,
    pub flow: f32,
    pub erase: bool,
}

impl Default for Brush {
    fn default() -> Self {
        // the same first brush as `Stroke::default` (our own design)
        Brush {
            size: 0.05,
            softness: 0.5,
            flow: 1.0,
            erase: false,
        }
    }
}

/// A handle of the shape chosen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Handle {
    Start,
    End,
    Centre,
    /// The end of the ellipse's first half-axis: drags its length and its turn.
    AxisX,
    /// The end of the second half-axis: drags its length.
    AxisY,
}

/// What a drag on the photo is doing.
#[derive(Debug, Clone, Copy)]
enum Drag {
    /// A handle, and where the press was relative to the handle's own place (parts of the photo).
    Handle(Handle, [f32; 2]),
    /// A new gradient drawn from the press.
    Line,
    /// The ellipse moved by a press inside it.
    Move([f32; 2]),
    Stroke,
}

/// A mask in the list: its name, whether its eye is open, whether it cannot be shown.
type Row = (String, bool, bool);

pub struct MaskTools {
    pub section: gtk::Expander,
    /// The mask chosen (an index into the edits' masks).
    pub selected: Rc<Cell<Option<usize>>>,
    list: gtk::ListBox,
    /// What the list shows now (names, eyes and which cannot be shown), so it is rebuilt only when that changes.
    shown: RefCell<Vec<Row>>,
    add: [gtk::Button; KINDS.len()],
    /// The person turned the subject's mask on (see `found::add_actions`), and what is said while it is off.
    pub subject: Cell<bool>,
    pub subject_off: gtk::Label,
    /// The line that says what a search of the program is doing or why it could not, with its wheel.
    pub status: gtk::Box,
    pub status_text: gtk::Label,
    pub wheel: gtk::Spinner,
    /// The search going on, if one is, with what it looks for, and how many there were.
    pub finding: Cell<Option<(u64, Found)>>,
    pub jobs: Cell<u64>,
    /// Set once the search going on, if any, is of no use: it stops as soon as it can.
    pub unwanted: RefCell<Arc<AtomicBool>>,
    /// The notice given of masks that cannot be shown, while it is true.
    pub told: RefCell<String>,
    /// What is said of a mask whose map cannot be had, in place of its controls.
    pub broken: gtk::Label,
    pub detail: gtk::Box,
    radial: gtk::Box,
    brushing: gtk::Box,
    pub invert: gtk::CheckButton,
    light_range: gtk::CheckButton,
    light_box: gtk::Box,
    pub pick: gtk::ToggleButton,
    colour_box: gtk::Box,
    swatch: gtk::DrawingArea,
    red: gtk::CheckButton,
    eraser: gtk::ToggleButton,
    brush_bars: [gtk::Scale; 3],
    pub brush: Cell<Brush>,
    pub frame: gtk::DrawingArea,
    drag: RefCell<Option<(Drag, (f64, f64))>>,
}

// ---- the sums, apart from the window so they are tested alone ----

/// Where the photo sits in the area and what part of it shows: what turns a point of the area into a
/// point of the upright photo and back.
pub struct PhotoView {
    pub geometry: Geometry,
    /// The upright photo's size in pixels.
    pub photo: (u32, u32),
    /// The developed picture's place in the area: x, y, width, height.
    pub place: (f64, f64, f64, f64),
    /// The part of the cropped picture shown (x, y, width, height, in parts of it).
    pub rect: [f32; 4],
}

impl PhotoView {
    /// The point of the upright photo under (x, y) of the area; `None` where the picture does not show
    /// the photo (past its edge, or where the lens bend has nothing to show).
    pub fn to_photo(&self, x: f64, y: f64) -> Option<[f32; 2]> {
        let (px, py, pw, ph) = self.place;
        let framed = [
            self.rect[0] + ((x - px) / pw) as f32 * self.rect[2],
            self.rect[1] + ((y - py) / ph) as f32 * self.rect[3],
        ];
        let p = self.geometry.to_source(framed);
        Geometry::inside_photo(p, 0.0).then_some(p)
    }

    /// Where the point `p` of the upright photo shows in the area.
    pub fn to_area(&self, p: [f32; 2]) -> Option<(f64, f64)> {
        let (px, py, pw, ph) = self.place;
        let o = self.geometry.to_output(p);
        let (u, v) = (
            (o[0] - self.rect[0]) / self.rect[2],
            (o[1] - self.rect[1]) / self.rect[3],
        );
        (u.is_finite() && v.is_finite()).then_some((px + u as f64 * pw, py + v as f64 * ph))
    }

    /// How many photo pixels one pixel of the area covers, along the long side (near enough for a brush's circle).
    pub fn photo_pixels_per_pixel(&self, crop: &Crop) -> f64 {
        let (cw, ch) = crop.size(self.photo.0, self.photo.1);
        (cw.max(ch) as f64 * self.rect[2].max(self.rect[3]) as f64) / self.place.2.max(self.place.3).max(1.0)
    }
}

/// A point of the upright photo (parts) in a space where a length means the same both ways: parts of the long side.
fn iso(p: [f32; 2], photo: (u32, u32)) -> [f32; 2] {
    let long = photo.0.max(photo.1) as f32;
    [p[0] * photo.0 as f32 / long, p[1] * photo.1 as f32 / long]
}

fn parts(q: [f32; 2], photo: (u32, u32)) -> [f32; 2] {
    let long = photo.0.max(photo.1) as f32;
    [q[0] * long / photo.0 as f32, q[1] * long / photo.1 as f32]
}

/// The handles of a shape and where they are on the photo.
pub fn handles(shape: &Shape, photo: (u32, u32)) -> Vec<(Handle, [f32; 2])> {
    match *shape {
        Shape::Linear { start, end, .. } => vec![(Handle::Start, start), (Handle::End, end)],
        Shape::Radial {
            centre,
            radius,
            angle,
            ..
        } => {
            let (s, c) = angle.to_radians().sin_cos();
            let o = iso(centre, photo);
            let x = parts([o[0] + radius[0] * c, o[1] + radius[0] * s], photo);
            let y = parts([o[0] - radius[1] * s, o[1] + radius[1] * c], photo);
            vec![(Handle::Centre, centre), (Handle::AxisX, x), (Handle::AxisY, y)]
        }
        Shape::Brush { .. } | Shape::Map { .. } => vec![],
    }
}

/// The shape with `handle` dragged to `to` (a point of the photo).
pub fn dragged(shape: &Shape, handle: Handle, to: [f32; 2], photo: (u32, u32)) -> Shape {
    let mut out = shape.clone();
    match (&mut out, handle) {
        (Shape::Linear { start, .. }, Handle::Start) => *start = to,
        (Shape::Linear { end, .. }, Handle::End) => *end = to,
        (Shape::Radial { centre, .. }, Handle::Centre) => *centre = to,
        (
            Shape::Radial {
                centre,
                radius,
                angle,
                ..
            },
            Handle::AxisX,
        ) => {
            let (o, t) = (iso(*centre, photo), iso(to, photo));
            let v = [t[0] - o[0], t[1] - o[1]];
            radius[0] = v[0].hypot(v[1]).max(SMALLEST_RADIUS);
            *angle = v[1].atan2(v[0]).to_degrees();
        }
        (
            Shape::Radial {
                centre,
                radius,
                angle,
                ..
            },
            Handle::AxisY,
        ) => {
            let (o, t) = (iso(*centre, photo), iso(to, photo));
            let (s, c) = angle.to_radians().sin_cos();
            radius[1] = ((t[0] - o[0]) * -s + (t[1] - o[1]) * c)
                .abs()
                .max(SMALLEST_RADIUS);
        }
        _ => {}
    }
    out
}

/// True when `p` is inside the ellipse of a radial shape (its edge, not its feather).
fn inside_ellipse(shape: &Shape, p: [f32; 2], photo: (u32, u32)) -> bool {
    let Shape::Radial {
        centre,
        radius,
        angle,
        ..
    } = *shape
    else {
        return false;
    };
    let (o, q) = (iso(centre, photo), iso(p, photo));
    let (s, c) = angle.to_radians().sin_cos();
    let (x, y) = (q[0] - o[0], q[1] - o[1]);
    ((x * c + y * s) / radius[0]).hypot((-x * s + y * c) / radius[1]) <= 1.0
}

/// The shape a button makes, placed on the picture as it is shown (the crop and the lens as they are
/// now), so it lands in view whatever was cropped away.
pub fn new_shape(kind: Kind, crop: &Crop, distortion: f32, photo: (u32, u32)) -> Shape {
    let g = Geometry::new(crop, distortion, photo.0, photo.1);
    let at = |x: f32, y: f32| {
        let p = g.to_source([x, y]);
        if Geometry::inside_photo(p, 0.0) {
            p
        } else {
            [0.5, 0.5]
        }
    };
    match kind {
        Kind::Linear => Shape::Linear {
            start: at(0.5, 0.3),
            end: at(0.5, 0.6),
            invert: false,
        },
        Kind::Radial => {
            // a quarter of the cropped picture's long side, in parts of the photo's
            let (cw, ch) = crop.size(photo.0, photo.1);
            let r = 0.25 * cw.max(ch) / photo.0.max(photo.1) as f32;
            Shape::Radial {
                centre: at(0.5, 0.5),
                radius: [r, r * 0.7],
                angle: 0.0,
                feather: 0.5,
                invert: false,
            }
        }
        Kind::Brush => Shape::Brush { strokes: vec![] },
        Kind::Found(_) => unreachable!("found, not placed"),
    }
}

/// "Gradiente 1", "Radial 2": the first number the kind's names have not used. The first sky is "Céu", the
/// first people "Pessoa": a photo seldom has two.
pub fn default_name(kind: Kind, masks: &[Mask]) -> String {
    let (base, _) = kind.words();
    (1..)
        .map(|n| {
            if matches!(kind, Kind::Found(_)) && n == 1 {
                base.clone()
            } else {
                format!("{base} {n}")
            }
        })
        .find(|name| masks.iter().all(|m| &m.name != name))
        .expect("numbers do not run out")
}

/// The brush's size after `[` (smaller) or `]` (larger).
pub fn stepped(size: f32, larger: bool) -> f32 {
    (if larger {
        size * SIZE_STEP
    } else {
        size / SIZE_STEP
    })
    .clamp(SIZE_LEAST, SIZE_MOST)
}

/// What a key does to the brush's size, read by its meaning (the keyval), not by the place of the key: `[` and `,` make it smaller, `]` and `.`
/// larger (the second keys are for keyboards that make `[` and `]` awkward, ABNT2 among them).
pub fn size_key(key: gdk::Key) -> Option<bool> {
    match key {
        gdk::Key::bracketleft | gdk::Key::comma => Some(false),
        gdk::Key::bracketright | gdk::Key::period => Some(true),
        _ => None,
    }
}

/// Linear light of Rec. 2020 as sRGB for a swatch (the matrix of ITU-R BT.2087, then the sRGB curve).
fn swatch_colour(c: [f32; 3]) -> [f64; 3] {
    let m = [
        [1.6605, -0.5876, -0.0728],
        [-0.1246, 1.1329, -0.0083],
        [-0.0182, -0.1006, 1.1187],
    ];
    let lin = |i: usize| (m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2]).clamp(0.0, 1.0);
    let enc = |v: f32| {
        if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
    };
    [enc(lin(0)) as f64, enc(lin(1)) as f64, enc(lin(2)) as f64]
}

// ---- the panel ----

/// A bar of the chosen mask in the panel, read and written through the mask's index.
#[allow(clippy::too_many_arguments)] // a bar's name, its range, how it reads and writes, its default and its look
fn mask_bar(
    body: &gtk::Box,
    sliders: &mut Vec<Slider>,
    chosen: &Rc<Cell<Option<usize>>>,
    name: &str,
    (lo, hi): (f64, f64),
    get: fn(&Mask) -> f32,
    set: fn(&mut Mask, f32),
    default: f32,
    shown: fn(f32) -> String,
) -> gtk::Scale {
    let (scale, value) = crate::slider_row(body, name, lo, hi);
    let (c1, c2) = (chosen.clone(), chosen.clone());
    sliders.push(Slider {
        scale: scale.clone(),
        value,
        get: Box::new(move |e| c1.get().and_then(|i| e.masks.get(i)).map_or(default, get)),
        set: Box::new(move |e, v| {
            if let Some(m) = c2.get().and_then(|i| e.masks.get_mut(i)) {
                set(m, v);
            }
        }),
        default,
        shown,
    });
    scale
}

/// The buttons that put a section back to its defaults, each with how.
pub type Resets = Vec<(gtk::Button, fn(&mut Edits))>;

/// The section, its controls and the frame laid over the photo. The bars join `sliders`, so the panel's
/// own wiring reads and writes them.
pub fn build(
    panel: &gtk::Box,
    sliders: &mut Vec<Slider>,
    targets: &mut Vec<crate::palette::Target>,
    resets: &mut Resets,
    frame: gtk::DrawingArea,
) -> MaskTools {
    let (section, body, restore) = crate::section(&gettext("Máscaras"));
    section.set_expanded(false);
    resets.push((restore, |e| e.masks.clear()));
    panel.append(&section);
    let chosen: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
    let mut words = vec![];

    // the buttons that make each kind: those placed by hand, and under them those the program finds
    let rows = [(); 2].map(|_| {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.add_css_class("tipos-mascara");
        body.append(&row);
        row
    });
    let add = KINDS.map(|kind| {
        let (name, _) = kind.words();
        let b = gtk::Button::with_label(&name);
        b.set_hexpand(true);
        words.push(name);
        rows[usize::from(matches!(kind, Kind::Found(_)))].append(&b);
        b
    });
    let subject_off = crate::hint(&gettext(
        "Assunto vem desligado, porque usa muita memória da placa de vídeo. Para ligar, marque Máscara Assunto no menu da janela.",
    ));
    body.append(&subject_off);

    let status = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let wheel = gtk::Spinner::new();
    wheel.set_valign(gtk::Align::Center);
    let status_text = crate::hint("");
    status.append(&wheel);
    status.append(&status_text);
    status.set_visible(false);
    body.append(&status);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.add_css_class("lista-mascaras");
    list.set_margin_top(6);
    list.update_property(&[gtk::accessible::Property::Label(&gettext("Máscaras da foto"))]);
    body.append(&list);
    let tip = crate::hint(&gettext(
        "Duplo clique no nome troca o nome; Delete apaga a máscara escolhida. Até 16 máscaras por foto.",
    ));
    body.append(&tip);

    let broken = crate::hint("");
    broken.set_visible(false);
    body.append(&broken);

    // the controls of the one chosen
    let detail = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let red = crate::check_in_a_column(&gettext("Mostrar a máscara em vermelho"));
    red.set_active(true);
    red.set_tooltip_text(Some("O"));
    red.add_css_class("controle");
    detail.append(&red);

    let invert = crate::check_in_a_column(&gettext("Inverter"));
    invert.add_css_class("controle");
    detail.append(&invert);
    let radial = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let feather = mask_bar(
        &radial,
        sliders,
        &chosen,
        &gettext("Suavidade"),
        (0.0, 1.0),
        |m| match m.shape {
            Shape::Radial { feather, .. } => feather,
            _ => 0.5,
        },
        |m, v| {
            if let Shape::Radial { feather, .. } = &mut m.shape {
                *feather = v;
            }
        },
        0.5,
        crate::amount,
    );
    feather.set_tooltip_text(Some(&gettext("Quanto da borda cai aos poucos")));
    detail.append(&radial);

    // the brush: its settings for the next stroke, and the eraser
    let brushing = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let eraser = gtk::ToggleButton::with_label(&gettext("Borracha"));
    eraser.set_tooltip_text(Some(&gettext(
        "Apaga o que o pincel pintou (ou segure Alt ao pintar)",
    )));
    eraser.set_valign(gtk::Align::End);
    // the eraser sits on the brush's own heading line, so it does not read as a heading itself
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let title = crate::caption(&gettext("Pincel"));
    title.set_hexpand(true);
    head.append(&title);
    head.append(&eraser);
    brushing.append(&head);
    let defaults = Brush::default();
    let bar = |name: String, lo: f64, hi: f64, v: f32, shown: fn(f32) -> String| {
        let (scale, value) = crate::slider_row(&brushing, &name, lo, hi);
        // the size changes in steps of a few per cent, finer than the bar's own rounding
        scale.set_round_digits(-1);
        scale.set_value(v as f64);
        value.set_text(&shown(v));
        crate::double_click::on_double_click(&scale, {
            let scale = scale.clone();
            move |_, _| scale.set_value(v as f64)
        });
        scale.connect_value_changed({
            let value = value.clone();
            move |s| value.set_text(&shown(s.value() as f32))
        });
        scale
    };
    let size = bar(
        gettext("Tamanho"),
        SIZE_LEAST as f64,
        SIZE_MOST as f64,
        defaults.size,
        crate::percent,
    );
    size.set_tooltip_text(Some(&gettext(
        "O diâmetro do pincel, em parte do lado maior da foto ([ e ] mudam)",
    )));
    let softness = bar(gettext("Suavidade"), 0.0, 1.0, defaults.softness, crate::amount);
    let flow = bar(gettext("Fluxo"), 0.0, 1.0, defaults.flow, crate::amount);
    flow.set_tooltip_text(Some(&gettext("Quanto cada toque do pincel acrescenta")));
    brushing.append(&crate::hint(&gettext(
        "[ e ] diminuem e aumentam o tamanho; , e . também.",
    )));
    detail.append(&brushing);

    // the range of light
    detail.append(&crate::caption(&gettext("Faixa de luminância")));
    let light_range = crate::check_in_a_column(&gettext("Limitar a uma faixa de luz"));
    light_range.add_css_class("controle");
    detail.append(&light_range);
    let light_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let d = LumRange::default();
    type RangeBar = (&'static str, fn(&Mask) -> f32, fn(&mut Mask, f32), f32);
    let range_bars: [RangeBar; 3] = [
        (
            "De",
            |m| m.luminance.map_or(0.0, |l| l.from),
            |m, v| m.luminance.get_or_insert_with(Default::default).from = v,
            d.from,
        ),
        (
            "Até",
            |m| m.luminance.map_or(1.0, |l| l.to),
            |m, v| m.luminance.get_or_insert_with(Default::default).to = v,
            d.to,
        ),
        (
            "Suavidade",
            |m| m.luminance.map_or(0.3, |l| l.smooth),
            |m, v| m.luminance.get_or_insert_with(Default::default).smooth = v,
            d.smooth,
        ),
    ];
    for (name, get, set, default) in range_bars {
        let name = gettext(name);
        mask_bar(
            &light_box,
            sliders,
            &chosen,
            &name,
            (0.0, 1.0),
            get,
            set,
            default,
            crate::hundred_up,
        );
    }
    detail.append(&light_box);

    // the range of colour
    detail.append(&crate::caption(&gettext("Faixa de cor")));
    let pick = gtk::ToggleButton::with_label(&gettext("Conta-gotas"));
    pick.set_tooltip_text(Some(&gettext(
        "Clique numa cor da foto: a máscara fica só nela e no que se parece com ela",
    )));
    let swatch = gtk::DrawingArea::builder()
        .content_width(22)
        .content_height(16)
        .valign(gtk::Align::Center)
        .build();
    let clear = gtk::Button::with_label(&gettext("Tirar"));
    clear.set_tooltip_text(Some(&gettext("Tira a faixa de cor")));
    let picker = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    picker.append(&pick);
    picker.append(&swatch);
    picker.append(&clear);
    detail.append(&picker);
    let colour_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    mask_bar(
        &colour_box,
        sliders,
        &chosen,
        &gettext("Tolerância"),
        (0.0, 1.0),
        |m| m.colour.map_or(0.4, |c| c.tolerance),
        |m, v| {
            if let Some(c) = m.colour.as_mut() {
                c.tolerance = v;
            }
        },
        ColourRange::default().tolerance,
        crate::hundred_up,
    );
    detail.append(&colour_box);

    // the adjustments
    type Bar = (
        &'static str,
        (f64, f64),
        fn(&Mask) -> f32,
        fn(&mut Mask, f32),
        fn(f32) -> String,
    );
    let groups: [(String, Vec<Bar>); 3] = [
        (
            gettext("Luz"),
            vec![
                (
                    "Exposição",
                    (-5.0, 5.0),
                    |m| m.adjust.exposure,
                    |m, v| m.adjust.exposure = v,
                    crate::signed,
                ),
                (
                    "Contraste",
                    (-1.0, 1.0),
                    |m| m.adjust.contrast,
                    |m, v| m.adjust.contrast = v,
                    crate::signed,
                ),
                (
                    "Altas luzes",
                    (-1.0, 1.0),
                    |m| m.adjust.highlights,
                    |m, v| m.adjust.highlights = v,
                    crate::signed,
                ),
                (
                    "Sombras",
                    (-1.0, 1.0),
                    |m| m.adjust.shadows,
                    |m, v| m.adjust.shadows = v,
                    crate::signed,
                ),
            ],
        ),
        (
            gettext("Cor"),
            vec![
                (
                    "Temperatura",
                    (-1.0, 1.0),
                    |m| m.adjust.temperature,
                    |m, v| m.adjust.temperature = v,
                    crate::signed,
                ),
                (
                    "Matiz",
                    (-1.0, 1.0),
                    |m| m.adjust.tint,
                    |m, v| m.adjust.tint = v,
                    crate::signed,
                ),
                (
                    "Saturação",
                    (-1.0, 1.0),
                    |m| m.adjust.saturation,
                    |m, v| m.adjust.saturation = v,
                    crate::signed,
                ),
            ],
        ),
        (
            gettext("Detalhe"),
            vec![
                (
                    "Claridade",
                    (-1.0, 1.0),
                    |m| m.adjust.clarity,
                    |m, v| m.adjust.clarity = v,
                    crate::signed,
                ),
                (
                    "Textura",
                    (-1.0, 1.0),
                    |m| m.adjust.texture,
                    |m, v| m.adjust.texture = v,
                    crate::signed,
                ),
                (
                    "Neblina",
                    (-1.0, 1.0),
                    |m| m.adjust.dehaze,
                    |m, v| m.adjust.dehaze = v,
                    crate::signed,
                ),
                (
                    "Nitidez",
                    (0.0, 1.0),
                    |m| m.adjust.sharpening,
                    |m, v| m.adjust.sharpening = v,
                    crate::amount,
                ),
                (
                    "Ruído",
                    (0.0, 1.0),
                    |m| m.adjust.noise,
                    |m, v| m.adjust.noise = v,
                    crate::amount,
                ),
            ],
        ),
    ];
    for (group, bars) in groups {
        detail.append(&crate::caption(&group));
        for (name, range, get, set, shown) in bars {
            // Matiz here is the white balance's, not the HSL's
            let name = if name == "Matiz" {
                pgettext("white balance", "Matiz")
            } else {
                gettext(name)
            };
            let scale = mask_bar(&detail, sliders, &chosen, &name, range, get, set, 0.0, shown);
            if group == gettext("Cor") && name != gettext("Saturação") {
                scale.add_css_class(if name == gettext("Temperatura") {
                    "cor-temperatura"
                } else {
                    "cor-matiz"
                });
            }
            words.push(name);
        }
    }
    detail.set_visible(false);
    body.append(&detail);

    words.extend([
        gettext("Faixa de luminância"),
        gettext("Faixa de cor"),
        gettext("Conta-gotas"),
        gettext("Borracha"),
        gettext("Tamanho"),
        gettext("Fluxo"),
    ]);
    crate::add_target(
        targets,
        &section,
        &gettext("Máscaras"),
        None,
        section.upcast_ref(),
        &words.join(" "),
    );

    MaskTools {
        section,
        selected: chosen,
        list,
        shown: RefCell::new(vec![]),
        add,
        subject: Cell::new(false),
        subject_off,
        status,
        status_text,
        wheel,
        finding: Cell::new(None),
        jobs: Cell::new(0),
        unwanted: Default::default(),
        told: Default::default(),
        broken,
        detail,
        radial,
        brushing,
        invert,
        light_range,
        light_box,
        pick,
        colour_box,
        swatch,
        red,
        eraser,
        brush_bars: [size, softness, flow],
        brush: Cell::new(defaults),
        frame,
        drag: RefCell::new(None),
    }
}

// ---- state the window reads ----

impl MaskTools {
    /// True while the masks are being edited: the section is open, in the Pro, and nothing of the crop
    /// tool is in the way (the caller says that).
    pub fn is_open(&self, pro: bool) -> bool {
        pro && self.section.is_expanded()
    }

    /// The mask shown in red over the picture, if one is.
    pub fn overlay(&self, pro: bool) -> Option<usize> {
        self.selected
            .get()
            .filter(|_| self.is_open(pro) && self.red.is_active())
    }

    /// The buttons that make a mask of each kind (the proofs read them).
    #[cfg(test)]
    pub fn add_buttons(&self) -> &[gtk::Button; KINDS.len()] {
        &self.add
    }

    /// True while the next click on the photo picks a colour.
    pub fn picking(&self) -> bool {
        self.pick.is_active()
    }
}

/// The edits as they are, to be changed.
fn now(ui: &Rc<Ui>) -> Edits {
    ui.state.borrow().history.current().clone()
}

fn pro(ui: &Rc<Ui>) -> bool {
    ui.mode.get() == crate::simple::Mode::Pro
}

/// The masks' section as the edits and the choice now have it: the list, the eye of each, which controls
/// show. Called whenever the edits change from outside (opening, undo, a paste).
pub fn sync(ui: &Rc<Ui>) {
    let t = &ui.masks;
    let e = now(ui);
    let has_photo = ui.state.borrow().photo.is_some();
    if t.selected.get().is_some_and(|i| i >= e.masks.len()) {
        t.selected.set(None);
    }
    let rows = rows(ui, &e);
    ui.state.borrow_mut().quiet = true;
    if *t.shown.borrow() != rows {
        rebuild(ui, &e);
        *t.shown.borrow_mut() = rows;
    }
    match t.selected.get().and_then(|i| t.list.row_at_index(i as i32)) {
        Some(row) => t.list.select_row(Some(&row)),
        None => t.list.unselect_all(),
    }
    let full = e.masks.len() >= MAX_MASKS;
    let hint = gettext("Já são 16 máscaras: apague uma para fazer outra");
    let no_card = crate::drawn_by_processor(&ui.state.borrow().worker);
    for (b, kind) in t.add.iter().zip(KINDS) {
        // one search at a time
        let free = match kind {
            Kind::Found(of) => t.finding.get().is_none() && offered(t, of),
            _ => true,
        };
        b.set_sensitive(has_photo && !full && free);
        let tip = match kind {
            Kind::Found(Found::Subject) if no_card => found::needs_a_card(),
            _ if full => hint.clone(),
            _ => kind.words().1,
        };
        b.set_tooltip_text(Some(&tip));
        if no_card && kind == Kind::Found(Found::Subject) {
            // GTK does not tell the tooltip to who hears the screen
            b.update_property(&[gtk::accessible::Property::Description(&tip)]);
        }
    }
    t.subject_off.set_visible(!t.subject.get());
    let mask = t.selected.get().and_then(|i| e.masks.get(i));
    found::untell_broken(ui);
    let broken = mask.is_some_and(|m| found::broken(ui, m));
    t.broken.set_visible(broken);
    if let Some(m) = mask.filter(|_| broken) {
        t.broken.set_text(&found::why_broken(ui, m));
    }
    t.detail.set_visible(mask.is_some() && !broken);
    if let Some(m) = mask {
        let kind = Kind::of(&m.shape);
        t.radial.set_visible(kind == Kind::Radial);
        t.invert.set_visible(kind != Kind::Brush);
        t.brushing.set_visible(m.shape.strokes().is_some());
        t.invert.set_active(m.shape.inverted());
        t.light_range.set_active(m.luminance.is_some());
        t.light_box.set_sensitive(m.luminance.is_some());
        t.colour_box.set_sensitive(m.colour.is_some());
    }
    ui.state.borrow_mut().quiet = false;
    t.swatch.queue_draw();
    t.frame.queue_draw();
}

/// True when the person may ask for this kind: the subject's is off until it is turned on.
pub fn offered(t: &MaskTools, of: Found) -> bool {
    of != Found::Subject || t.subject.get()
}

/// What the list of masks is to show.
fn rows(ui: &Rc<Ui>, e: &Edits) -> Vec<Row> {
    e.masks
        .iter()
        .map(|m| (m.name.clone(), m.visible, found::broken(ui, m)))
        .collect()
}

/// The list of masks made again from the edits.
fn rebuild(ui: &Rc<Ui>, e: &Edits) {
    let t = &ui.masks;
    while let Some(row) = t.list.first_child() {
        t.list.remove(&row);
    }
    for (i, m) in e.masks.iter().enumerate() {
        let eye = gtk::ToggleButton::new();
        eye.add_css_class("flat");
        eye.set_icon_name(if m.visible {
            "view-reveal-symbolic"
        } else {
            "view-conceal-symbolic"
        });
        eye.set_active(m.visible);
        eye.set_tooltip_text(Some(&gettext("Mostrar ou esconder esta máscara")));
        eye.update_property(&[gtk::accessible::Property::Label(&gettext(
            "Mostrar ou esconder esta máscara",
        ))]);
        let name = gtk::EditableLabel::new(&m.name);
        name.set_hexpand(true);
        name.set_tooltip_text(Some(&gettext("Duplo clique para trocar o nome")));
        let trash = gtk::Button::from_icon_name("edit-delete-symbolic");
        trash.add_css_class("flat");
        trash.set_tooltip_text(Some(&gettext("Apagar esta máscara")));
        trash.update_property(&[gtk::accessible::Property::Label(&gettext("Apagar esta máscara"))]);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.append(&eye);
        row.append(&name);
        if found::broken(ui, m) {
            name.add_css_class("sem-mapa");
            let sign = gtk::Image::from_icon_name("dialog-warning-symbolic");
            sign.set_tooltip_text(Some(&gettext("Esta máscara não pode ser mostrada")));
            sign.update_property(&[gtk::accessible::Property::Label(&gettext(
                "Esta máscara não pode ser mostrada",
            ))]);
            row.append(&sign);
        }
        row.append(&trash);
        t.list.append(&row);
        let weak = Rc::downgrade(ui);
        eye.connect_toggled(move |b| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.state.borrow().quiet {
                return;
            }
            b.set_icon_name(if b.is_active() {
                "view-reveal-symbolic"
            } else {
                "view-conceal-symbolic"
            });
            set_visible(&ui, i, b.is_active());
        });
        let weak = Rc::downgrade(ui);
        name.connect_editing_notify(move |l| {
            // the name is kept when the editing ends (Enter or leaving it); Esc puts the old one back by itself
            let Some(ui) = weak.upgrade() else { return };
            if l.is_editing() || ui.state.borrow().quiet {
                return;
            }
            rename(&ui, i, l.text().trim());
        });
        let weak = Rc::downgrade(ui);
        trash.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                // after the click is over, so the list is not rebuilt under the button that was clicked
                glib::idle_add_local_once(move || remove(&ui, i));
            }
        });
    }
}

/// Shows or hides the mask at `i`: one step.
pub(crate) fn set_visible(ui: &Rc<Ui>, i: usize, on: bool) {
    commit(ui, |e| {
        if let Some(m) = e.masks.get_mut(i) {
            m.visible = on;
        }
    });
    refresh_shown(ui);
}

/// Names the mask at `i` (an empty name leaves the old one): one step.
pub(crate) fn rename(ui: &Rc<Ui>, i: usize, name: &str) {
    commit(ui, |e| {
        if let Some(m) = e.masks.get_mut(i)
            && !name.is_empty()
        {
            m.name = name.to_owned();
        }
    });
    refresh_shown(ui);
}

/// What the list shows, taken from the edits (after a change made through the list itself, which
/// needs no new rows).
fn refresh_shown(ui: &Rc<Ui>) {
    *ui.masks.shown.borrow_mut() = rows(ui, &now(ui));
}

/// A change in one go: one undo step.
pub(crate) fn commit(ui: &Rc<Ui>, f: impl FnOnce(&mut Edits)) {
    crate::settle(ui);
    let mut e = now(ui);
    f(&mut e);
    crate::changed(ui, e);
    crate::settle(ui);
}

/// Makes a mask of `kind`, chosen, and opens the section so its handles show; what the program finds comes when it is found.
pub fn add(ui: &Rc<Ui>, kind: Kind) {
    if let Kind::Found(of) = kind {
        return found::find(ui, of);
    }
    let (crop, distortion, size) = {
        let st = ui.state.borrow();
        let e = st.history.current();
        if st.photo.is_none() || e.masks.len() >= MAX_MASKS {
            return;
        }
        (e.crop, e.lens.distortion, st.size)
    };
    let mut at = None;
    commit(ui, |e| {
        let name = default_name(kind, &e.masks);
        e.masks.push(Mask {
            name,
            shape: new_shape(kind, &crop, distortion, size),
            ..Default::default()
        });
        at = Some(e.masks.len() - 1);
    });
    ui.masks.selected.set(at);
    ui.masks.section.set_expanded(true);
    crate::set_sliders(ui);
    crate::request(ui);
}

/// Takes the mask at `i` away.
pub fn remove(ui: &Rc<Ui>, i: usize) {
    if i >= now(ui).masks.len() {
        return;
    }
    commit(ui, |e| {
        e.masks.remove(i);
    });
    let left = now(ui).masks.len();
    ui.masks.selected.set(
        match ui.masks.selected.get() {
            Some(s) if s == i => None,
            Some(s) if s > i => Some(s - 1),
            other => other,
        }
        .filter(|&s| s < left),
    );
    crate::set_sliders(ui);
    crate::request(ui);
}

/// M: opens or closes the masks (the section and what it draws over the photo).
pub fn toggle(ui: &Rc<Ui>) {
    if !pro(ui) {
        crate::set_mode(ui, crate::simple::Mode::Pro);
    }
    let open = ui.masks.section.is_expanded();
    ui.masks.section.set_expanded(!open);
}

/// O: the red over the chosen mask, on or off.
pub fn toggle_red(ui: &Rc<Ui>) {
    ui.masks.red.set_active(!ui.masks.red.is_active());
}

/// True when the mask being edited is painted on, so `[` and `]` are the brush's size's.
pub fn brush_active(ui: &Rc<Ui>) -> bool {
    ui.masks.is_open(pro(ui)) && chosen_shape(ui).is_some_and(|(_, s)| s.strokes().is_some())
}

/// True in the middle of a drag over the photo or of typing a mask's name: not the time to change the list.
pub fn busy(ui: &Rc<Ui>) -> bool {
    ui.masks.drag.borrow().is_some() || ui.healing.dragging() || (typing(ui) && list_has_focus(ui))
}

/// `[`, `]`, `,` and `.` of the brush.
pub fn resize_brush(ui: &Rc<Ui>, larger: bool) {
    let b = ui.masks.brush.get();
    ui.masks.brush_bars[0].set_value(stepped(b.size, larger) as f64);
}

/// True when the focus is in the list of masks (where Delete takes a mask away).
pub fn list_has_focus(ui: &Rc<Ui>) -> bool {
    gtk::prelude::GtkWindowExt::focus(&ui.window)
        .is_some_and(|w| w.is_ancestor(&ui.masks.list) || w == *ui.masks.list.upcast_ref::<gtk::Widget>())
}

/// True when a text is being typed (the name of a mask): the window's keys are not for it.
pub fn typing(ui: &Rc<Ui>) -> bool {
    gtk::prelude::GtkWindowExt::focus(&ui.window).is_some_and(|w| w.is::<gtk::Text>())
}

/// The key that makes a mask of a kind, for the palette and the buttons.
pub fn add_action(ui: &Rc<Ui>, kind: Kind) {
    if !pro(ui) {
        crate::set_mode(ui, crate::simple::Mode::Pro);
    }
    add(ui, kind);
}

// ---- wiring ----

pub fn connect(ui: &Rc<Ui>) {
    let t = &ui.masks;
    for (b, kind) in t.add.iter().zip(KINDS) {
        let weak = Rc::downgrade(ui);
        b.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                add(&ui, kind);
            }
        });
    }
    let weak = Rc::downgrade(ui);
    t.list.connect_row_selected(move |_, row| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.state.borrow().quiet {
            return;
        }
        ui.masks.selected.set(row.map(|r| r.index() as usize));
        crate::set_sliders(&ui);
        crate::request(&ui);
    });
    let weak = Rc::downgrade(ui);
    t.section.connect_expanded_notify(move |_| {
        if let Some(ui) = weak.upgrade() {
            // one tool at a time takes the pointer
            if ui.masks.section.is_expanded() {
                ui.healing.section.set_expanded(false);
            }
            ui.masks.pick.set_active(false);
            ui.masks.frame.queue_draw();
            crate::request(&ui);
        }
    });
    let weak = Rc::downgrade(ui);
    t.red.connect_toggled(move |_| {
        if let Some(ui) = weak.upgrade() {
            crate::request(&ui);
        }
    });
    let weak = Rc::downgrade(ui);
    t.invert.connect_toggled(move |b| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.state.borrow().quiet {
            return;
        }
        let on = b.is_active();
        let at = ui.masks.selected.get();
        commit(&ui, |e| {
            if let Some(
                Shape::Linear { invert, .. } | Shape::Radial { invert, .. } | Shape::Map { invert, .. },
            ) = at.and_then(|i| e.masks.get_mut(i)).map(|m| &mut m.shape)
            {
                *invert = on;
            }
        });
    });
    let weak = Rc::downgrade(ui);
    t.light_range.connect_toggled(move |b| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.state.borrow().quiet {
            return;
        }
        let on = b.is_active();
        let at = ui.masks.selected.get();
        commit(&ui, |e| {
            if let Some(m) = at.and_then(|i| e.masks.get_mut(i)) {
                m.luminance = on.then(LumRange::default);
            }
        });
        crate::set_sliders(&ui);
    });
    let weak = Rc::downgrade(ui);
    t.pick.connect_toggled(move |b| {
        if let Some(ui) = weak.upgrade() {
            ui.picture
                .set_cursor_from_name(if b.is_active() { Some("crosshair") } else { None });
        }
    });
    let weak = Rc::downgrade(ui);
    t.eraser.connect_toggled(move |b| {
        if let Some(ui) = weak.upgrade() {
            let mut s = ui.masks.brush.get();
            s.erase = b.is_active();
            ui.masks.brush.set(s);
        }
    });
    for (i, scale) in t.brush_bars.iter().enumerate() {
        let weak = Rc::downgrade(ui);
        scale.connect_value_changed(move |s| {
            let Some(ui) = weak.upgrade() else { return };
            let mut b = ui.masks.brush.get();
            let v = s.value() as f32;
            match i {
                0 => b.size = v,
                1 => b.softness = v,
                _ => b.flow = v,
            }
            ui.masks.brush.set(b);
            ui.masks.frame.queue_draw();
        });
    }
    // the colour clicked, as a swatch, and the button that takes the range away
    let weak = Rc::downgrade(ui);
    t.swatch.set_draw_func(move |_, cr, w, h| {
        let Some(ui) = weak.upgrade() else { return };
        let e = now(&ui);
        let Some(c) = ui
            .masks
            .selected
            .get()
            .and_then(|i| e.masks.get(i))
            .and_then(|m| m.colour)
        else {
            return;
        };
        let [r, g, b] = swatch_colour(c.colour);
        cr.rectangle(0.0, 0.0, w as f64, h as f64);
        cr.set_source_rgb(r, g, b);
        let _ = cr.fill();
    });
    let weak = Rc::downgrade(ui);
    // the clear button is the picker row's last child
    if let Some(clear) = t
        .pick
        .parent()
        .and_then(|p| p.last_child())
        .and_downcast::<gtk::Button>()
    {
        clear.connect_clicked(move |_| {
            let Some(ui) = weak.upgrade() else { return };
            let at = ui.masks.selected.get();
            commit(&ui, |e| {
                if let Some(m) = at.and_then(|i| e.masks.get_mut(i)) {
                    m.colour = None;
                }
            });
            crate::set_sliders(&ui);
        });
    }

    // the handles and the brush's circle, drawn over the photo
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
            && brush_active(&ui)
        {
            ui.masks.frame.queue_draw();
        }
    });
    let weak = Rc::downgrade(ui);
    motion.connect_leave(move |_| {
        if let Some(ui) = weak.upgrade() {
            ui.masks.frame.queue_draw();
        }
    });
    ui.picture.add_controller(motion);

    let drag = gtk::GestureDrag::new();
    drag.set_button(gdk::BUTTON_PRIMARY);
    let weak = Rc::downgrade(ui);
    drag.connect_drag_begin(move |g, x, y| {
        if let Some(ui) = weak.upgrade() {
            begin(&ui, g, x, y);
        }
    });
    let weak = Rc::downgrade(ui);
    drag.connect_drag_update(move |g, dx, dy| {
        if let Some(ui) = weak.upgrade() {
            update(&ui, g, dx, dy);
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

/// The photo as the area shows it now, when the masks can be edited on it.
fn view_of(ui: &Rc<Ui>) -> Option<PhotoView> {
    if !ui.masks.is_open(pro(ui)) {
        return None;
    }
    photo_view(ui)
}

/// The photo as the area shows it now, whichever tool asks.
pub(crate) fn photo_view(ui: &Rc<Ui>) -> Option<PhotoView> {
    let (photo, area) = crate::view_sizes(ui)?;
    let st = ui.state.borrow();
    let e = st.history.current();
    let v = view::visible(st.zoom, photo, area);
    let place = crop_tool::placed(
        ui.picture.width() as f64,
        ui.picture.height() as f64,
        v.size.0 as f32,
        v.size.1 as f32,
    );
    Some(PhotoView {
        geometry: Geometry::new(&e.crop, e.lens.distortion, st.size.0, st.size.1),
        photo: st.size,
        place,
        rect: v.rect,
    })
}

/// A stroke or a handle drag is one step whatever the pauses in it: the timer `changed` starts is taken
/// away, and `end` settles.
fn hold(ui: &Rc<Ui>) {
    if let Some(t) = ui.state.borrow_mut().settle_timer.take() {
        t.remove();
    }
}

/// The shape of the mask chosen, and its index; none for one that cannot be shown.
fn chosen_shape(ui: &Rc<Ui>) -> Option<(usize, Shape)> {
    let i = ui.masks.selected.get()?;
    let mask = now(ui).masks.get(i).filter(|m| !found::broken(ui, m))?.clone();
    Some((i, mask.shape))
}

/// A stroke of the brush as it is set, begun at `p` of the photo on the mask at `i`; `alt` is the eraser for this
/// stroke alone.
pub(crate) fn start_stroke(ui: &Rc<Ui>, i: usize, p: [f32; 2], alt: bool) {
    let b = ui.masks.brush.get();
    let mut e = now(ui);
    let Some(shape) = e.masks.get_mut(i).map(|m| &mut m.shape) else {
        return;
    };
    // the brush adds to the mask as it is seen: to one turned over it adds by taking from the map under it
    let erase = (b.erase || alt) != shape.inverted();
    if let Some(strokes) = shape.strokes_mut() {
        strokes.push(Stroke {
            erase,
            size: b.size,
            softness: b.softness,
            flow: b.flow,
            points: vec![p],
        });
    }
    crate::changed(ui, e);
}

fn begin(ui: &Rc<Ui>, g: &gtk::GestureDrag, x: f64, y: f64) {
    *ui.masks.drag.borrow_mut() = None;
    // Space with a press is the pan's, and the crop tool's frame is over the photo while it is open
    if ui.state.borrow().space_down.is_some() {
        return;
    }
    let Some(view) = view_of(ui) else { return };
    if ui.masks.picking() {
        pick_colour(ui, &view, x, y);
        return;
    }
    let Some((i, shape)) = chosen_shape(ui) else {
        return;
    };
    let here = view.to_photo(x, y);
    crate::settle(ui);
    let drag = match &shape {
        Shape::Brush { .. } | Shape::Map { .. } => {
            let Some(p) = here else { return };
            start_stroke(
                ui,
                i,
                p,
                g.current_event_state().contains(gdk::ModifierType::ALT_MASK),
            );
            hold(ui);
            Drag::Stroke
        }
        _ => {
            let near = handles(&shape, view.photo).into_iter().find_map(|(h, p)| {
                let (hx, hy) = view.to_area(p)?;
                ((hx - x).hypot(hy - y) <= GRAB).then_some((h, p))
            });
            match (near, here, &shape) {
                (Some((h, p)), Some(at), _) => Drag::Handle(h, [p[0] - at[0], p[1] - at[1]]),
                (None, Some(at), Shape::Radial { centre, .. }) if inside_ellipse(&shape, at, view.photo) => {
                    Drag::Move([centre[0] - at[0], centre[1] - at[1]])
                }
                (None, Some(_), Shape::Linear { .. }) => Drag::Line,
                _ => return,
            }
        }
    };
    *ui.masks.drag.borrow_mut() = Some((drag, (x, y)));
    ui.masks.frame.queue_draw();
}

fn update(ui: &Rc<Ui>, _g: &gtk::GestureDrag, dx: f64, dy: f64) {
    let Some((drag, (x0, y0))) = *ui.masks.drag.borrow() else {
        return;
    };
    let Some(view) = view_of(ui) else { return };
    let (x, y) = (x0 + dx, y0 + dy);
    let Some(at) = view.to_photo(x, y) else { return };
    let Some((i, shape)) = chosen_shape(ui) else {
        return;
    };
    let mut e = now(ui);
    let Some(mask) = e.masks.get_mut(i) else { return };
    match drag {
        Drag::Handle(h, off) => mask.shape = dragged(&shape, h, [at[0] + off[0], at[1] + off[1]], view.photo),
        Drag::Move(off) => {
            mask.shape = dragged(
                &shape,
                Handle::Centre,
                [at[0] + off[0], at[1] + off[1]],
                view.photo,
            )
        }
        Drag::Line => {
            if dx.hypot(dy) < SHORTEST_LINE {
                return;
            }
            let Some(from) = view.to_photo(x0, y0) else { return };
            if let Shape::Linear { start, end, .. } = &mut mask.shape {
                (*start, *end) = (from, at);
            }
        }
        Drag::Stroke => {
            let Some(strokes) = mask.shape.strokes_mut() else {
                return;
            };
            let Some(stroke) = strokes.last_mut() else { return };
            // a point only when the pointer has gone a little way: a stroke of every twitch is a long file
            let Some((lx, ly)) = stroke.points.last().and_then(|&p| view.to_area(p)) else {
                return;
            };
            if (lx - x).hypot(ly - y) < POINT_EVERY {
                return;
            }
            stroke.points.push(at);
        }
    }
    crate::changed(ui, e);
    hold(ui);
    ui.masks.frame.queue_draw();
}

fn end(ui: &Rc<Ui>) {
    if ui.masks.drag.borrow_mut().take().is_some() {
        crate::settle(ui);
        ui.masks.frame.queue_draw();
    }
}

/// The conta-gotas: the colour of the photo where it was clicked becomes the mask's range of colour.
fn pick_colour(ui: &Rc<Ui>, view: &PhotoView, x: f64, y: f64) {
    ui.masks.pick.set_active(false);
    if let Some(at) = view.to_photo(x, y) {
        pick_at(ui, at);
    }
}

/// The colour of the photo at `at` (a point of the upright photo) as the chosen mask's range of colour.
pub(crate) fn pick_at(ui: &Rc<Ui>, at: [f32; 2]) {
    let Some(i) = ui.masks.selected.get() else { return };
    // shortcut: waits on the render thread (a develop at most), as Auto does.
    let Ok(Some(colour)) = ui.state.borrow().worker.pick(at).recv() else {
        return;
    };
    commit(ui, |e| {
        if let Some(m) = e.masks.get_mut(i) {
            let tolerance = m.colour.map_or(ColourRange::default().tolerance, |c| c.tolerance);
            m.colour = Some(ColourRange { colour, tolerance });
        }
    });
    crate::set_sliders(ui);
}

// ---- drawing ----

/// The colour of the guides and the handles (the same yellow as the lens guides).
const GUIDE: (f64, f64, f64) = (1.0, 0.85, 0.2);

fn draw(ui: &Rc<Ui>, cr: &gtk::cairo::Context) {
    let Some(view) = view_of(ui) else { return };
    let Some((_, shape)) = chosen_shape(ui) else {
        return;
    };
    cr.set_source_rgb(GUIDE.0, GUIDE.1, GUIDE.2);
    cr.set_line_width(1.0);
    let line = |cr: &gtk::cairo::Context, a: [f32; 2], b: [f32; 2]| {
        if let (Some(a), Some(b)) = (view.to_area(a), view.to_area(b)) {
            cr.move_to(a.0, a.1);
            cr.line_to(b.0, b.1);
            let _ = cr.stroke();
        }
    };
    match shape {
        Shape::Linear { start, end, .. } => {
            // a line across the photo at each end, perpendicular to the way the gradient goes, and a thin one between
            let (a, b) = (iso(start, view.photo), iso(end, view.photo));
            let d = [b[0] - a[0], b[1] - a[1]];
            let len = d[0].hypot(d[1]).max(1e-6);
            let n = [-d[1] / len, d[0] / len];
            for o in [a, b] {
                line(
                    cr,
                    parts([o[0] - n[0], o[1] - n[1]], view.photo),
                    parts([o[0] + n[0], o[1] + n[1]], view.photo),
                );
            }
            cr.set_dash(&[4.0, 4.0], 0.0);
            line(cr, start, end);
            cr.set_dash(&[], 0.0);
        }
        Shape::Radial {
            centre,
            radius,
            angle,
            ..
        } => {
            let o = iso(centre, view.photo);
            let (s, c) = angle.to_radians().sin_cos();
            let ring: Vec<_> = (0..=64)
                .filter_map(|k| {
                    let t = k as f32 / 64.0 * std::f32::consts::TAU;
                    let (u, v) = (radius[0] * t.cos(), radius[1] * t.sin());
                    view.to_area(parts([o[0] + u * c - v * s, o[1] + u * s + v * c], view.photo))
                })
                .collect();
            for (k, p) in ring.iter().enumerate() {
                if k == 0 {
                    cr.move_to(p.0, p.1);
                } else {
                    cr.line_to(p.0, p.1);
                }
            }
            let _ = cr.stroke();
        }
        Shape::Brush { .. } | Shape::Map { .. } => {
            // the brush's circle under the pointer
            let pointer = ui.state.borrow().pointer;
            let crop = now(ui).crop;
            if let Some((x, y)) = pointer {
                let r = ui.masks.brush.get().size as f64 * view.photo.0.max(view.photo.1) as f64
                    / 2.0
                    / view.photo_pixels_per_pixel(&crop);
                cr.arc(x, y, r.max(1.0), 0.0, std::f64::consts::TAU);
                let _ = cr.stroke();
            }
        }
    }
    for (_, p) in handles(&shape, view.photo) {
        if let Some((x, y)) = view.to_area(p) {
            cr.rectangle(x - HANDLE / 2.0, y - HANDLE / 2.0, HANDLE, HANDLE);
            let _ = cr.fill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHOTO: (u32, u32) = (3000, 2000);

    fn view() -> PhotoView {
        PhotoView {
            geometry: Geometry::new(&Crop::default(), 0.0, PHOTO.0, PHOTO.1),
            photo: PHOTO,
            place: (10.0, 20.0, 600.0, 400.0),
            rect: [0.0, 0.0, 1.0, 1.0],
        }
    }

    #[test]
    fn a_point_of_the_area_and_of_the_photo_go_both_ways_through_any_crop_turn_and_mirror() {
        let v = view();
        let p = v.to_photo(310.0, 220.0).unwrap();
        assert!((p[0] - 0.5).abs() < 1e-5 && (p[1] - 0.5).abs() < 1e-5, "{p:?}");
        assert!(v.to_photo(5.0, 100.0).is_none(), "left of the picture");
        for crop in [
            Crop {
                turns: 1,
                mirror: true,
                ..Default::default()
            },
            Crop {
                angle: 7.0,
                rect: [0.1, 0.2, 0.6, 0.6],
                ..Default::default()
            },
            Crop {
                vertical: 0.3,
                turns: 3,
                ..Default::default()
            },
        ] {
            let (cw, ch) = crop.size(PHOTO.0, PHOTO.1);
            let v = PhotoView {
                geometry: Geometry::new(&crop, 0.2, PHOTO.0, PHOTO.1),
                photo: PHOTO,
                place: (0.0, 0.0, cw as f64 / 10.0, ch as f64 / 10.0),
                rect: [0.0, 0.0, 1.0, 1.0],
            };
            for (x, y) in [(0.3, 0.4), (0.6, 0.7), (0.5, 0.5)] {
                let (ax, ay) = (x * v.place.2, y * v.place.3);
                let Some(p) = v.to_photo(ax, ay) else { continue };
                let back = v.to_area(p).unwrap();
                assert!(
                    (back.0 - ax).abs() < 0.05 && (back.1 - ay).abs() < 0.05,
                    "{crop:?}: {back:?} for {ax},{ay}"
                );
            }
        }
        // zoomed in: the area's middle is the middle of the part shown
        let zoomed = PhotoView {
            rect: [0.5, 0.5, 0.25, 0.25],
            ..view()
        };
        let p = zoomed.to_photo(310.0, 220.0).unwrap();
        assert!(
            (p[0] - 0.625).abs() < 1e-5 && (p[1] - 0.625).abs() < 1e-5,
            "{p:?}"
        );
    }

    #[test]
    fn the_ellipse_handles_are_on_its_axes_and_dragging_them_resizes_and_turns_it() {
        let shape = Shape::Radial {
            centre: [0.5, 0.5],
            radius: [0.2, 0.1],
            angle: 0.0,
            feather: 0.5,
            invert: false,
        };
        let h = handles(&shape, PHOTO);
        // 0.2 of the long side is 600 pixels: 0.2 of the width
        assert_eq!(h[0], (Handle::Centre, [0.5, 0.5]));
        assert!(
            (h[1].1[0] - 0.7).abs() < 1e-6 && (h[1].1[1] - 0.5).abs() < 1e-6,
            "{h:?}"
        );
        // 0.1 of the long side down is 300 pixels: 0.15 of the height
        assert!(
            (h[2].1[0] - 0.5).abs() < 1e-6 && (h[2].1[1] - 0.65).abs() < 1e-6,
            "{h:?}"
        );
        // dragging the first axis down and to the right turns it and sets its length
        let turned = dragged(
            &shape,
            Handle::AxisX,
            [0.5 + 0.1, 0.5 + 0.1 * 3000.0 / 2000.0],
            PHOTO,
        );
        let Shape::Radial { radius, angle, .. } = turned else {
            unreachable!()
        };
        assert!((angle - 45.0).abs() < 1e-3, "{angle}");
        assert!((radius[0] - 0.1 * 2.0f32.sqrt()).abs() < 1e-4, "{radius:?}");
        // the second axis's length follows how far the point is across the ellipse
        let taller = dragged(&shape, Handle::AxisY, [0.5, 0.5 + 0.3 * 3000.0 / 2000.0], PHOTO);
        assert!(matches!(taller, Shape::Radial { radius, .. } if (radius[1] - 0.3).abs() < 1e-5));
        // the handles of the turned ellipse still sit on its axes
        let h = handles(&turned_shape(), PHOTO);
        let (cx, cy) = (h[0].1[0] * 3000.0, h[0].1[1] * 2000.0);
        let (ax, ay) = (h[1].1[0] * 3000.0 - cx, h[1].1[1] * 2000.0 - cy);
        let (bx, by) = (h[2].1[0] * 3000.0 - cx, h[2].1[1] * 2000.0 - cy);
        assert!((ax * bx + ay * by).abs() < 1.0, "the axes are at right angles");
        // a gradient's ends are its handles
        let line = Shape::Linear {
            start: [0.1, 0.2],
            end: [0.3, 0.4],
            invert: false,
        };
        assert_eq!(handles(&line, PHOTO).len(), 2);
        assert!(
            matches!(dragged(&line, Handle::End, [0.9, 0.9], PHOTO), Shape::Linear { end, start, .. } if end == [0.9, 0.9] && start == [0.1, 0.2])
        );
        assert!(handles(&Shape::Brush { strokes: vec![] }, PHOTO).is_empty());
    }

    fn turned_shape() -> Shape {
        Shape::Radial {
            centre: [0.4, 0.5],
            radius: [0.2, 0.1],
            angle: 33.0,
            feather: 0.5,
            invert: false,
        }
    }

    #[test]
    fn a_press_inside_the_ellipse_is_inside_and_one_outside_is_not() {
        let s = turned_shape();
        assert!(inside_ellipse(&s, [0.4, 0.5], PHOTO));
        assert!(!inside_ellipse(&s, [0.95, 0.9], PHOTO));
        assert!(!inside_ellipse(
            &Shape::Brush { strokes: vec![] },
            [0.4, 0.5],
            PHOTO
        ));
    }

    #[test]
    fn a_new_mask_lands_in_view_and_takes_the_next_free_name() {
        let crop = Crop {
            rect: [0.5, 0.5, 0.4, 0.4],
            turns: 1,
            ..Default::default()
        };
        let g = Geometry::new(&crop, 0.0, PHOTO.0, PHOTO.1);
        let Shape::Radial { centre, .. } = new_shape(Kind::Radial, &crop, 0.0, PHOTO) else {
            unreachable!()
        };
        assert_eq!(centre, g.to_source([0.5, 0.5]));
        let Shape::Linear { start, end, .. } = new_shape(Kind::Linear, &crop, 0.0, PHOTO) else {
            unreachable!()
        };
        assert!(Geometry::inside_photo(start, 0.0) && Geometry::inside_photo(end, 0.0));
        assert!(
            matches!(new_shape(Kind::Brush, &crop, 0.0, PHOTO), Shape::Brush { strokes } if strokes.is_empty())
        );
        let named = |n: &str| Mask {
            name: n.into(),
            ..Default::default()
        };
        assert_eq!(default_name(Kind::Radial, &[]), "Radial 1");
        assert_eq!(
            default_name(Kind::Radial, &[named("Radial 1"), named("Pincel 1")]),
            "Radial 2"
        );
        assert_eq!(default_name(Kind::Found(Found::Sky), &[named("Radial 1")]), "Céu");
        assert_eq!(default_name(Kind::Found(Found::Sky), &[named("Céu")]), "Céu 2");
        assert_eq!(
            default_name(Kind::Found(Found::Person), &[named("Céu")]),
            "Pessoa"
        );
        assert_eq!(
            default_name(Kind::Brush, &[named("Pincel 2")]),
            "Pincel 1",
            "a name freed is used again"
        );
    }

    #[test]
    fn the_brush_keys_are_read_by_their_meaning_and_the_size_stays_in_its_range() {
        assert_eq!(
            (size_key(gdk::Key::bracketleft), size_key(gdk::Key::bracketright)),
            (Some(false), Some(true))
        );
        assert_eq!(
            (size_key(gdk::Key::comma), size_key(gdk::Key::period)),
            (Some(false), Some(true))
        );
        // the keyvals an ABNT2 keyboard sends for them are the same ones (the place of the key does not matter)
        let named = |n: &str| gdk::Key::from_name(n).expect("a key of that name");
        assert_eq!(
            (size_key(named("bracketleft")), size_key(named("bracketright"))),
            (Some(false), Some(true))
        );
        assert_eq!(
            (size_key(named("comma")), size_key(named("period"))),
            (Some(false), Some(true))
        );
        assert_eq!(size_key(gdk::Key::a), None);
        assert_eq!(size_key(gdk::Key::braceleft), None, "Shift makes another key");
        assert!(stepped(0.05, true) > 0.05 && stepped(0.05, false) < 0.05);
        assert_eq!(stepped(SIZE_MOST, true), SIZE_MOST);
        assert_eq!(stepped(SIZE_LEAST, false), SIZE_LEAST);
        let mut s = 0.05;
        for _ in 0..10 {
            s = stepped(s, true);
        }
        assert!(s > 0.09 && s < 0.11, "about ten presses to double: {s}");
    }

    #[test]
    fn the_swatch_shows_the_colour_picked() {
        let [r, g, b] = swatch_colour([0.18, 0.18, 0.18]);
        assert!(
            (r - g).abs() < 0.01 && (g - b).abs() < 0.01 && r > 0.4 && r < 0.55,
            "{r}"
        );
        let [r, _, b] = swatch_colour([0.5, 0.02, 0.02]);
        assert!(r > b + 0.3);
    }
}
