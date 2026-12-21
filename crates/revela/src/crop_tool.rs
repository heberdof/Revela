//! Drawing the crop: the frame over the photo, its handles and the darkened outside, and the
//! sums that turn a drag into a new rectangle.

use gtk4 as gtk;
use gtk::prelude::*;
use revela_ajustes::Crop;

/// How near (in pixels) a press must be to grab a corner.
const GRAB: f64 = 16.0;
/// The smallest crop, in parts of the canvas.
const SMALLEST: f32 = 0.02;

/// What a drag holds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Grab {
    Move,
    /// 0 top left, 1 top right, 2 bottom left, 3 bottom right.
    Corner(usize),
}

/// The crop being drawn, until it is kept or dropped.
#[derive(Debug, Clone)]
pub struct Cropping {
    pub crop: Crop,
    /// What a drag holds, the crop when it began and where it began.
    pub drag: Option<(Grab, Crop, (f64, f64))>,
    /// The next drag draws a line along the horizon instead of moving the frame.
    pub horizon: bool,
    /// The horizon line while it is drawn: x0, y0, x1, y1 in box pixels.
    pub line: Option<[f64; 4]>,
}

/// The shapes offered, in the order of the list: the photo's own, free, then fixed ones
/// (width:height), each also offered the other way round.
pub fn ratio_of(choice: u32, flipped: bool, canvas: (f32, f32)) -> Option<f32> {
    let r = match choice {
        0 => canvas.0 / canvas.1,
        1 => return None,
        2 => 1.0,
        3 => 4.0 / 5.0,
        4 => 3.0 / 2.0,
        _ => 16.0 / 9.0,
    };
    Some(if flipped { 1.0 / r } else { r })
}

/// The straighten angle that makes a line drawn on the picture (dx, dy box pixels) level, or
/// upright when it is nearer upright. Either end may come first.
pub fn level(angle: f32, dx: f64, dy: f64) -> f32 {
    let mut t = dy.atan2(dx).to_degrees() as f32;
    while t > 45.0 {
        t -= 90.0;
    }
    while t <= -45.0 {
        t += 90.0;
    }
    (angle - t).clamp(-45.0, 45.0)
}

/// Where the canvas sits in a box of `aw` × `ah`: x, y, width, height.
pub fn placed(aw: f64, ah: f64, cw: f32, ch: f32) -> (f64, f64, f64, f64) {
    let s = (aw / cw as f64).min(ah / ch as f64);
    let (dw, dh) = (cw as f64 * s, ch as f64 * s);
    ((aw - dw) / 2.0, (ah - dh) / 2.0, dw, dh)
}

fn corners(r: [f32; 4]) -> [(f32, f32); 4] {
    [(r[0], r[1]), (r[0] + r[2], r[1]), (r[0], r[1] + r[3]), (r[0] + r[2], r[1] + r[3])]
}

/// What a press at (x, y) of the box grabs, if anything.
pub fn grab(crop: &Crop, place: (f64, f64, f64, f64), x: f64, y: f64) -> Option<Grab> {
    let (ox, oy, dw, dh) = place;
    let at = |(u, v): (f32, f32)| (ox + u as f64 * dw, oy + v as f64 * dh);
    let near = corners(crop.rect)
        .iter()
        .enumerate()
        .map(|(i, &c)| (i, { let (cx, cy) = at(c); (cx - x).hypot(cy - y) }))
        .filter(|(_, d)| *d <= GRAB)
        .min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((i, _)) = near {
        return Some(Grab::Corner(i));
    }
    let (u, v) = (((x - ox) / dw) as f32, ((y - oy) / dh) as f32);
    let [rx, ry, rw, rh] = crop.rect;
    (u > rx && u < rx + rw && v > ry && v < ry + rh).then_some(Grab::Move)
}

/// The crop after dragging by (dx, dy) box pixels from where `start` was grabbed. `None` when
/// that would show something outside the photo (the frame then stays where it was).
pub fn dragged(start: &Crop, grab: Grab, ratio: Option<f32>, size: (u32, u32), place: (f64, f64, f64, f64), from: (f64, f64), dx: f64, dy: f64) -> Option<Crop> {
    let (ox, oy, dw, dh) = place;
    let (cw, ch) = start.canvas(size.0, size.1);
    let [x, y, w, h] = start.rect;
    let mut out = *start;
    match grab {
        Grab::Move => {
            let (mx, my) = ((dx / dw) as f32, (dy / dh) as f32);
            out.rect = [(x + mx).min(1.0 - w).max(0.0), (y + my).min(1.0 - h).max(0.0), w, h];
        }
        Grab::Corner(i) => {
            // The opposite corner stays; the pointer gives the other.
            let (fx, fy) = corners(start.rect)[3 - i];
            let px = (((from.0 + dx - ox) / dw) as f32).clamp(0.0, 1.0);
            let py = (((from.1 + dy - oy) / dh) as f32).clamp(0.0, 1.0);
            let (mut nw, mut nh) = ((px - fx).abs().max(SMALLEST), (py - fy).abs().max(SMALLEST));
            if let Some(r) = ratio {
                // In pixels, then back: the shape holds on any canvas.
                let (pw, ph) = (nw * cw, nh * ch);
                if pw / ph > r { nw = ph * r / cw } else { nh = pw / r / ch }
            }
            let nx = if px < fx { fx - nw } else { fx };
            let ny = if py < fy { fy - nh } else { fy };
            if nx < -1e-4 || ny < -1e-4 || nx + nw > 1.0001 || ny + nh > 1.0001 {
                return None;
            }
            out.rect = [nx.max(0.0), ny.max(0.0), nw, nh];
        }
    }
    out.inside(size.0, size.1).then_some(out)
}

/// The frame: the outside darkened, the thirds, the border and the corners.
pub fn draw(cr: &gtk::cairo::Context, crop: &Crop, place: (f64, f64, f64, f64)) {
    let (ox, oy, dw, dh) = place;
    let [x, y, w, h] = crop.rect;
    let (rx, ry, rw, rh) = (ox + x as f64 * dw, oy + y as f64 * dh, w as f64 * dw, h as f64 * dh);
    cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
    cr.rectangle(ox, oy, dw, dh);
    cr.rectangle(rx, ry, rw, rh);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
    let _ = cr.fill();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
    cr.set_line_width(1.0);
    for k in [1.0, 2.0] {
        cr.move_to(rx + rw * k / 3.0, ry);
        cr.line_to(rx + rw * k / 3.0, ry + rh);
        cr.move_to(rx, ry + rh * k / 3.0);
        cr.line_to(rx + rw, ry + rh * k / 3.0);
    }
    let _ = cr.stroke();
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.set_line_width(1.5);
    cr.rectangle(rx, ry, rw, rh);
    let _ = cr.stroke();
    cr.set_line_width(4.0);
    let l = 18.0f64.min(rw / 3.0).min(rh / 3.0);
    for (cx, cy, sx, sy) in [(rx, ry, 1.0, 1.0), (rx + rw, ry, -1.0, 1.0), (rx, ry + rh, 1.0, -1.0), (rx + rw, ry + rh, -1.0, -1.0)] {
        cr.move_to(cx + sx * l, cy);
        cr.line_to(cx, cy);
        cr.line_to(cx, cy + sy * l);
    }
    let _ = cr.stroke();
}

/// The icon of the crop button: the usual crop symbol, two right-angle corners that overlap, on a grid
/// of 16 with strokes of 2 like the symbolic icons beside it, in the colour of the button's text (the icon
/// themes have none for it).
pub fn icon() -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder().content_width(16).content_height(16).halign(gtk::Align::Center).valign(gtk::Align::Center).build();
    area.set_draw_func(|area, cr, w, h| {
        let c = area.color();
        cr.set_source_rgba(c.red().into(), c.green().into(), c.blue().into(), c.alpha().into());
        cr.set_line_width(2.0);
        let (ox, oy) = (f64::from(w - 16) / 2.0, f64::from(h - 16) / 2.0);
        // our own drawing: one corner from the top left going down and right, the other from the
        // bottom right going up and left; they cross
        cr.move_to(ox + 4.0, oy + 1.0);
        cr.line_to(ox + 4.0, oy + 12.0);
        cr.line_to(ox + 15.0, oy + 12.0);
        cr.move_to(ox + 1.0, oy + 4.0);
        cr.line_to(ox + 12.0, oy + 4.0);
        cr.line_to(ox + 12.0, oy + 15.0);
        let _ = cr.stroke();
    });
    area
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (600, 400);
    // The canvas drawn at 600 × 400 from (0, 0): one box pixel is one photo pixel.
    const PLACE: (f64, f64, f64, f64) = (0.0, 0.0, 600.0, 400.0);

    #[test]
    fn a_press_grabs_the_nearest_corner_or_the_inside() {
        let c = Crop { rect: [0.25, 0.25, 0.5, 0.5], ..Default::default() };
        assert_eq!(grab(&c, PLACE, 152.0, 98.0), Some(Grab::Corner(0)));
        assert_eq!(grab(&c, PLACE, 450.0, 300.0), Some(Grab::Corner(3)));
        assert_eq!(grab(&c, PLACE, 300.0, 200.0), Some(Grab::Move));
        assert_eq!(grab(&c, PLACE, 20.0, 20.0), None);
    }

    #[test]
    fn a_corner_drag_keeps_the_ratio_and_the_opposite_corner() {
        let c = Crop { rect: [0.25, 0.25, 0.5, 0.5], ..Default::default() };
        // Bottom right corner from (450, 300) out to (550, 320), square.
        let out = dragged(&c, Grab::Corner(3), Some(1.0), SIZE, PLACE, (450.0, 300.0), 100.0, 20.0).unwrap();
        let (w, h) = (out.rect[2] * 600.0, out.rect[3] * 400.0);
        assert!((w - h).abs() < 0.5, "{w} {h}");
        assert_eq!((out.rect[0], out.rect[1]), (0.25, 0.25));
    }

    #[test]
    fn a_move_stops_at_the_edge_and_a_straightened_frame_cannot_leave_the_photo() {
        let c = Crop { rect: [0.25, 0.25, 0.5, 0.5], ..Default::default() };
        let out = dragged(&c, Grab::Move, None, SIZE, PLACE, (300.0, 200.0), -1000.0, 0.0).unwrap();
        assert_eq!(out.rect[0], 0.0);
        let mut turned = Crop { angle: 8.0, ..Default::default() };
        turned.fit_inside(SIZE.0, SIZE.1);
        assert!(dragged(&turned, Grab::Move, None, SIZE, PLACE, (300.0, 200.0), 0.0, -60.0).is_none());
    }

    #[test]
    fn a_drawn_line_levels_the_picture_whichever_way_it_was_drawn() {
        // Falling to the right by about 5.7°: turn back the other way.
        assert!((level(0.0, 10.0, 1.0) + 5.71).abs() < 0.01);
        assert!((level(0.0, -10.0, -1.0) + 5.71).abs() < 0.01);
        // Nearly upright, its top leaning left: turn clockwise.
        assert!((level(0.0, 1.0, 10.0) - 5.71).abs() < 0.01);
        assert!((level(3.0, 10.0, 0.0) - 3.0).abs() < 1e-4, "an already level line changes nothing");
        assert_eq!(ratio_of(1, false, (600.0, 400.0)), None);
        assert_eq!(ratio_of(0, true, (600.0, 400.0)), Some(400.0 / 600.0));
    }
}
