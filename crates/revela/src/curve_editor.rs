//! The curve box: drag a point to move it, drag on an empty spot to add one, double-click a
//! point to take it away. One curve for all channels, or one per channel.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk4 as gtk;
use revela_ajustes::{Curve, Curves};

use crate::i18n::gettext;

const SIZE: i32 = 264;
const PAD: f64 = 8.0;
/// How near (in pixels) a press must be to grab a point.
const GRAB: f64 = 12.0;

pub struct CurveEditor {
    pub root: gtk::Box,
    area: gtk::DrawingArea,
    curves: Rc<RefCell<Curves>>,
}

fn channel(c: &mut Curves, i: u32) -> &mut Curve {
    match i {
        1 => &mut c.red,
        2 => &mut c.green,
        3 => &mut c.blue,
        _ => &mut c.all,
    }
}

impl CurveEditor {
    /// `changed` gets the new curves on every move.
    pub fn new(changed: impl Fn(Curves) + 'static) -> Self {
        let names = [
            gettext("RGB"),
            gettext("Vermelho"),
            gettext("Verde"),
            gettext("Azul"),
        ];
        let pick = gtk::DropDown::from_strings(&names.iter().map(String::as_str).collect::<Vec<_>>());
        pick.update_property(&[gtk::accessible::Property::Label(&gettext("Canal da curva"))]);
        let area = gtk::DrawingArea::builder()
            .content_width(SIZE)
            .content_height(SIZE * 3 / 4)
            .build();
        area.update_property(&[gtk::accessible::Property::Label(&gettext("Curva"))]);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.append(&pick);
        root.append(&area);

        let curves = Rc::new(RefCell::new(Curves::default()));
        let held: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
        let changed = Rc::new(changed);

        let (c, p) = (curves.clone(), pick.clone());
        area.add_css_class("grafico");
        area.set_draw_func(move |area, cr, w, h| {
            draw(&area.color(), cr, w as f64, h as f64, &c.borrow(), p.selected())
        });
        pick.connect_selected_notify(glib_redraw(&area));

        let to_unit = |w: f64, h: f64, x: f64, y: f64| -> [f32; 2] {
            [
                ((x - PAD) / (w - 2.0 * PAD)).clamp(0.0, 1.0) as f32,
                (1.0 - (y - PAD) / (h - 2.0 * PAD)).clamp(0.0, 1.0) as f32,
            ]
        };
        let nearest = |w: f64, h: f64, pts: &[[f32; 2]], x: f64, y: f64| -> Option<usize> {
            pts.iter()
                .enumerate()
                .map(|(i, q)| {
                    (
                        i,
                        (PAD + q[0] as f64 * (w - 2.0 * PAD) - x)
                            .hypot(PAD + (1.0 - q[1] as f64) * (h - 2.0 * PAD) - y),
                    )
                })
                .filter(|(_, d)| *d <= GRAB)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i)
        };

        let drag = gtk::GestureDrag::new();
        let (c, p, a, hd, ch) = (
            curves.clone(),
            pick.clone(),
            area.clone(),
            held.clone(),
            changed.clone(),
        );
        drag.connect_drag_begin(move |_, x, y| {
            let (w, h) = (a.width() as f64, a.height() as f64);
            let mut all = c.borrow_mut();
            let curve = channel(&mut all, p.selected());
            let mut pts = curve.points();
            let i = nearest(w, h, &pts, x, y).unwrap_or_else(|| {
                let q = to_unit(w, h, x, y);
                let i = pts.iter().position(|o| o[0] > q[0]).unwrap_or(pts.len());
                pts.insert(i, q);
                i
            });
            curve.0 = pts;
            hd.set(Some(i));
            let now = all.clone();
            drop(all);
            a.queue_draw();
            ch(now);
        });
        let (c, p, a, hd, ch) = (
            curves.clone(),
            pick.clone(),
            area.clone(),
            held.clone(),
            changed.clone(),
        );
        drag.connect_drag_update(move |g, dx, dy| {
            let (Some(i), Some((x0, y0))) = (hd.get(), g.start_point()) else {
                return;
            };
            let (w, h) = (a.width() as f64, a.height() as f64);
            let mut q = to_unit(w, h, x0 + dx, y0 + dy);
            let mut all = c.borrow_mut();
            let curve = channel(&mut all, p.selected());
            let pts = &mut curve.0;
            // A point stays between its neighbours, so the curve never folds back.
            let lo = if i > 0 { pts[i - 1][0] + 0.01 } else { 0.0 };
            let hi = if i + 1 < pts.len() {
                pts[i + 1][0] - 0.01
            } else {
                1.0
            };
            q[0] = q[0].clamp(lo.min(hi), hi.max(lo));
            pts[i] = q;
            let now = all.clone();
            drop(all);
            a.queue_draw();
            ch(now);
        });
        let hd = held.clone();
        drag.connect_drag_end(move |_, _, _| hd.set(None));
        area.add_controller(drag);

        let (c, p, a, ch) = (curves.clone(), pick.clone(), area.clone(), changed.clone());
        crate::double_click::on_double_click(&area, move |x, y| {
            let (w, h) = (a.width() as f64, a.height() as f64);
            let mut all = c.borrow_mut();
            let curve = channel(&mut all, p.selected());
            let mut pts = curve.points();
            if pts.len() <= 2 {
                return;
            }
            if let Some(i) = nearest(w, h, &pts, x, y) {
                pts.remove(i);
                curve.0 = if pts == [[0.0, 0.0], [1.0, 1.0]] {
                    vec![]
                } else {
                    pts
                };
                let now = all.clone();
                drop(all);
                a.queue_draw();
                ch(now);
            }
        });

        CurveEditor { root, area, curves }
    }

    /// Shows these curves (after undo, or a new photo) without calling back.
    pub fn set(&self, curves: &Curves) {
        *self.curves.borrow_mut() = curves.clone();
        self.area.queue_draw();
    }

    pub fn set_sensitive(&self, on: bool) {
        self.root.set_sensitive(on);
    }
}

fn glib_redraw(area: &gtk::DrawingArea) -> impl Fn(&gtk::DropDown) + 'static {
    let a = area.clone();
    move |_| a.queue_draw()
}

/// `text` is the colour of the text on the card behind (the sheet's): the grid and the curve of all
/// channels are drawn with it, so they read on both themes.
fn draw(text: &gtk::gdk::RGBA, cr: &gtk::cairo::Context, w: f64, h: f64, curves: &Curves, selected: u32) {
    let (iw, ih) = (w - 2.0 * PAD, h - 2.0 * PAD);
    let at = |q: [f32; 2]| (PAD + q[0] as f64 * iw, PAD + (1.0 - q[1] as f64) * ih);
    let (tr, tg, tb) = (
        f64::from(text.red()),
        f64::from(text.green()),
        f64::from(text.blue()),
    );
    cr.set_line_width(1.0);
    cr.set_source_rgba(tr, tg, tb, 0.12);
    for k in 0..=4 {
        let t = k as f64 / 4.0;
        cr.move_to(PAD + t * iw, PAD);
        cr.line_to(PAD + t * iw, PAD + ih);
        cr.move_to(PAD, PAD + t * ih);
        cr.line_to(PAD + iw, PAD + t * ih);
    }
    let _ = cr.stroke();
    cr.set_source_rgba(tr, tg, tb, 0.3);
    cr.move_to(PAD, PAD + ih);
    cr.line_to(PAD + iw, PAD);
    let _ = cr.stroke();

    let mut all = curves.clone();
    let curve = channel(&mut all, selected).clone();
    let (r, g, b) = match selected {
        1 => (0.86, 0.22, 0.22),
        2 => (0.16, 0.62, 0.28),
        3 => (0.25, 0.45, 0.95),
        _ => (tr, tg, tb),
    };
    cr.set_source_rgb(r, g, b);
    cr.set_line_width(2.0);
    for (i, y) in curve.sample(128).iter().enumerate() {
        let (x, y) = at([i as f32 / 127.0, *y]);
        if i == 0 {
            cr.move_to(x, y)
        } else {
            cr.line_to(x, y)
        }
    }
    let _ = cr.stroke();
    for q in curve.points() {
        let (x, y) = at(q);
        cr.arc(x, y, 4.5, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    }
}
