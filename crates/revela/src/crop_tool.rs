//! Drawing the crop: the frame over the photo, its handles and the darkened outside, and the
//! sums that turn a drag into a new rectangle.

use gtk::prelude::*;
use gtk4 as gtk;
use revela_ajustes::{Crop, GUIDES, Geometry};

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
    /// The next drag draws or moves the lines of the Guided perspective.
    pub guided: bool,
    /// The guide line chosen (Delete takes it away).
    pub selected: Option<usize>,
    /// The guide end being dragged, and where the drag began.
    pub guide_drag: Option<(usize, End, (f64, f64))>,
}

/// An end of a guide line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum End {
    A,
    B,
}

/// What a press on the guide lines holds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GuideHit {
    End(usize, End),
    Line(usize),
}

/// How near (in pixels) a press must be to grab the end of a guide line, or its body (our own design: a
/// fingertip's worth for the end, a little less for the line).
const GRAB_END: f64 = 12.0;
const GRAB_BODY: f64 = 8.0;
/// A guide line drawn shorter than this (box pixels) is a slip, not a line.
pub const SHORTEST_GUIDE: f64 = 20.0;

/// The whole canvas as the picture shows it while the crop is drawn (the frame is only an overlay).
fn showing(crop: &Crop, distortion: f32, size: (u32, u32)) -> Geometry {
    Geometry::new(
        &Crop {
            rect: [0.0, 0.0, 1.0, 1.0],
            ..*crop
        },
        distortion,
        size.0,
        size.1,
    )
}

/// Where a point of the photo is in the box.
pub fn guide_pixel(
    crop: &Crop,
    distortion: f32,
    size: (u32, u32),
    place: (f64, f64, f64, f64),
    p: [f32; 2],
) -> (f64, f64) {
    let o = showing(crop, distortion, size).to_output(p);
    (place.0 + o[0] as f64 * place.2, place.1 + o[1] as f64 * place.3)
}

/// The point of the photo under a point of the box.
pub fn guide_point(
    crop: &Crop,
    distortion: f32,
    size: (u32, u32),
    place: (f64, f64, f64, f64),
    x: f64,
    y: f64,
) -> [f32; 2] {
    showing(crop, distortion, size)
        .to_source([((x - place.0) / place.2) as f32, ((y - place.1) / place.3) as f32])
}

/// What a press at (x, y) of the box holds among the guide lines: an end first, then a body.
pub fn guide_hit(
    crop: &Crop,
    distortion: f32,
    size: (u32, u32),
    place: (f64, f64, f64, f64),
    x: f64,
    y: f64,
) -> Option<GuideHit> {
    let lines: Vec<[(f64, f64); 2]> = crop.guides[..(crop.guide_count as usize).min(GUIDES)]
        .iter()
        .map(|g| {
            [
                guide_pixel(crop, distortion, size, place, [g[0], g[1]]),
                guide_pixel(crop, distortion, size, place, [g[2], g[3]]),
            ]
        })
        .collect();
    let near_end = lines
        .iter()
        .enumerate()
        .flat_map(|(i, l)| [(GuideHit::End(i, End::A), l[0]), (GuideHit::End(i, End::B), l[1])])
        .map(|(h, p)| (h, (p.0 - x).hypot(p.1 - y)))
        .filter(|(_, d)| *d <= GRAB_END)
        .min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((h, _)) = near_end {
        return Some(h);
    }
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let (dx, dy) = (l[1].0 - l[0].0, l[1].1 - l[0].1);
            let len2 = (dx * dx + dy * dy).max(1e-9);
            let t = (((x - l[0].0) * dx + (y - l[0].1) * dy) / len2).clamp(0.0, 1.0);
            (i, (x - l[0].0 - t * dx).hypot(y - l[0].1 - t * dy))
        })
        .filter(|(_, d)| *d <= GRAB_BODY)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| GuideHit::Line(i))
}

/// Takes guide line `i` away, the ones after it moving up.
pub fn remove_guide(crop: &mut Crop, i: usize) {
    let n = (crop.guide_count as usize).min(GUIDES);
    if i >= n {
        return;
    }
    crop.guides.copy_within(i + 1..n, i);
    crop.guides[n - 1] = [0.0; 4];
    crop.guide_count -= 1;
}

/// The guide lines over the frame: thin, the chosen one a little stronger, a small square at each end.
pub fn draw_guides(
    cr: &gtk::cairo::Context,
    crop: &Crop,
    distortion: f32,
    size: (u32, u32),
    place: (f64, f64, f64, f64),
    selected: Option<usize>,
) {
    for (i, g) in crop.guides[..(crop.guide_count as usize).min(GUIDES)]
        .iter()
        .enumerate()
    {
        let (a, b) = (
            guide_pixel(crop, distortion, size, place, [g[0], g[1]]),
            guide_pixel(crop, distortion, size, place, [g[2], g[3]]),
        );
        cr.set_source_rgb(1.0, 0.85, 0.2);
        cr.set_line_width(if selected == Some(i) { 2.0 } else { 1.0 });
        cr.move_to(a.0, a.1);
        cr.line_to(b.0, b.1);
        let _ = cr.stroke();
        for e in [a, b] {
            cr.rectangle(e.0 - 3.0, e.1 - 3.0, 6.0, 6.0);
            let _ = cr.fill();
        }
    }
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
    [
        (r[0], r[1]),
        (r[0] + r[2], r[1]),
        (r[0], r[1] + r[3]),
        (r[0] + r[2], r[1] + r[3]),
    ]
}

/// What a press at (x, y) of the box grabs, if anything.
pub fn grab(crop: &Crop, place: (f64, f64, f64, f64), x: f64, y: f64) -> Option<Grab> {
    let (ox, oy, dw, dh) = place;
    let at = |(u, v): (f32, f32)| (ox + u as f64 * dw, oy + v as f64 * dh);
    let near = corners(crop.rect)
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            (i, {
                let (cx, cy) = at(c);
                (cx - x).hypot(cy - y)
            })
        })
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
#[allow(clippy::too_many_arguments)] // what a drag holds, where it began and by how much it moved
pub fn dragged(
    start: &Crop,
    grab: Grab,
    ratio: Option<f32>,
    size: (u32, u32),
    distortion: f32,
    place: (f64, f64, f64, f64),
    from: (f64, f64),
    dx: f64,
    dy: f64,
) -> Option<Crop> {
    let (ox, oy, dw, dh) = place;
    let (cw, ch) = start.canvas(size.0, size.1);
    let [x, y, w, h] = start.rect;
    let mut out = *start;
    match grab {
        Grab::Move => {
            let (mx, my) = ((dx / dw) as f32, (dy / dh) as f32);
            out.rect = [
                (x + mx).min(1.0 - w).max(0.0),
                (y + my).min(1.0 - h).max(0.0),
                w,
                h,
            ];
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
                if pw / ph > r {
                    nw = ph * r / cw
                } else {
                    nh = pw / r / ch
                }
            }
            let nx = if px < fx { fx - nw } else { fx };
            let ny = if py < fy { fy - nh } else { fy };
            if nx < -1e-4 || ny < -1e-4 || nx + nw > 1.0001 || ny + nh > 1.0001 {
                return None;
            }
            out.rect = [nx.max(0.0), ny.max(0.0), nw, nh];
        }
    }
    out.inside(size.0, size.1, distortion).then_some(out)
}

/// The frame: the outside darkened, the thirds, the border and the corners.
pub fn draw(cr: &gtk::cairo::Context, crop: &Crop, place: (f64, f64, f64, f64)) {
    let (ox, oy, dw, dh) = place;
    let [x, y, w, h] = crop.rect;
    let (rx, ry, rw, rh) = (
        ox + x as f64 * dw,
        oy + y as f64 * dh,
        w as f64 * dw,
        h as f64 * dh,
    );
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
    for (cx, cy, sx, sy) in [
        (rx, ry, 1.0, 1.0),
        (rx + rw, ry, -1.0, 1.0),
        (rx, ry + rh, 1.0, -1.0),
        (rx + rw, ry + rh, -1.0, -1.0),
    ] {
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
    let area = gtk::DrawingArea::builder()
        .content_width(16)
        .content_height(16)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    area.set_draw_func(|area, cr, w, h| {
        let c = area.color();
        cr.set_source_rgba(
            c.red().into(),
            c.green().into(),
            c.blue().into(),
            c.alpha().into(),
        );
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
        let c = Crop {
            rect: [0.25, 0.25, 0.5, 0.5],
            ..Default::default()
        };
        assert_eq!(grab(&c, PLACE, 152.0, 98.0), Some(Grab::Corner(0)));
        assert_eq!(grab(&c, PLACE, 450.0, 300.0), Some(Grab::Corner(3)));
        assert_eq!(grab(&c, PLACE, 300.0, 200.0), Some(Grab::Move));
        assert_eq!(grab(&c, PLACE, 20.0, 20.0), None);
    }

    #[test]
    fn a_corner_drag_keeps_the_ratio_and_the_opposite_corner() {
        let c = Crop {
            rect: [0.25, 0.25, 0.5, 0.5],
            ..Default::default()
        };
        // Bottom right corner from (450, 300) out to (550, 320), square.
        let out = dragged(
            &c,
            Grab::Corner(3),
            Some(1.0),
            SIZE,
            0.0,
            PLACE,
            (450.0, 300.0),
            100.0,
            20.0,
        )
        .unwrap();
        let (w, h) = (out.rect[2] * 600.0, out.rect[3] * 400.0);
        assert!((w - h).abs() < 0.5, "{w} {h}");
        assert_eq!((out.rect[0], out.rect[1]), (0.25, 0.25));
    }

    #[test]
    fn a_move_stops_at_the_edge_and_a_straightened_frame_cannot_leave_the_photo() {
        let c = Crop {
            rect: [0.25, 0.25, 0.5, 0.5],
            ..Default::default()
        };
        let out = dragged(
            &c,
            Grab::Move,
            None,
            SIZE,
            0.0,
            PLACE,
            (300.0, 200.0),
            -1000.0,
            0.0,
        )
        .unwrap();
        assert_eq!(out.rect[0], 0.0);
        let mut turned = Crop {
            angle: 8.0,
            ..Default::default()
        };
        turned.fit_inside(SIZE.0, SIZE.1, 0.0);
        assert!(
            dragged(
                &turned,
                Grab::Move,
                None,
                SIZE,
                0.0,
                PLACE,
                (300.0, 200.0),
                0.0,
                -60.0
            )
            .is_none()
        );
    }

    #[test]
    fn a_press_holds_the_end_of_a_guide_then_its_body_and_a_delete_closes_the_gap() {
        let mut c = Crop {
            guide_count: 2,
            guides: [[0.2, 0.2, 0.2, 0.8], [0.6, 0.1, 0.8, 0.1], [0.0; 4], [0.0; 4]],
            ..Default::default()
        };
        let hit = |c: &Crop, x: f64, y: f64| guide_hit(c, 0.0, SIZE, PLACE, x, y);
        // the first line runs from (120, 80) to (120, 320) in the box
        assert_eq!(hit(&c, 124.0, 84.0), Some(GuideHit::End(0, End::A)));
        assert_eq!(hit(&c, 118.0, 318.0), Some(GuideHit::End(0, End::B)));
        assert_eq!(hit(&c, 124.0, 200.0), Some(GuideHit::Line(0)));
        assert_eq!(hit(&c, 300.0, 200.0), None);
        // what the box shows is what the photo has under it
        let p = guide_point(&c, 0.0, SIZE, PLACE, 120.0, 80.0);
        assert!((p[0] - 0.2).abs() < 1e-4 && (p[1] - 0.2).abs() < 1e-4, "{p:?}");
        remove_guide(&mut c, 0);
        assert_eq!(
            (c.guide_count, c.guides[0], c.guides[1]),
            (1, [0.6, 0.1, 0.8, 0.1], [0.0; 4])
        );
        remove_guide(&mut c, 5);
        assert_eq!(c.guide_count, 1);
    }

    #[test]
    fn a_drawn_line_levels_the_picture_whichever_way_it_was_drawn() {
        // Falling to the right by about 5.7°: turn back the other way.
        assert!((level(0.0, 10.0, 1.0) + 5.71).abs() < 0.01);
        assert!((level(0.0, -10.0, -1.0) + 5.71).abs() < 0.01);
        // Nearly upright, its top leaning left: turn clockwise.
        assert!((level(0.0, 1.0, 10.0) - 5.71).abs() < 0.01);
        assert!(
            (level(3.0, 10.0, 0.0) - 3.0).abs() < 1e-4,
            "an already level line changes nothing"
        );
        assert_eq!(ratio_of(1, false, (600.0, 400.0)), None);
        assert_eq!(ratio_of(0, true, (600.0, 400.0)), Some(400.0 / 600.0));
    }
}
