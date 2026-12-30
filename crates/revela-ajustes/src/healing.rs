//! The healing tool: round or brushed corrections that cover a blemish with texture taken from
//! another place of the photo. A correction holds only data (where it is, where it copies from,
//! how); the card does the copying before anything else is developed (`heal.wgsl`), so a
//! correction follows the crop, the turns, the mirror, the perspective and the distortion with no
//! sum of its own: its places are in parts of the upright photo, as the masks' are, and its
//! lengths in parts of the long side.
//!
//! This file also holds the sums the card's pass reads (the tile a correction is painted on) and
//! the search that picks a source place on its own.

use std::hash::{Hash, Hasher};

use crate::mask::{Stroke, paint};

/// The most corrections one photo carries (our own design: the pass is cheap enough for that
/// many, and the panel's list scrolls).
pub const MAX_CORRECTIONS: usize = 200;

/// The smallest and the largest diameter of a correction, in parts of the long side (our own
/// design: from a few pixels to a fifth of the photo, past which it is no longer a spot fix).
pub const SIZE_LEAST: f32 = 0.005;
pub const SIZE_MOST: f32 = 0.2;

/// The side, in pixels, of the picture one correction is painted on at most (our own design:
/// the weights are smooth, so a bigger area is painted smaller and read back bilinearly).
pub const TILE_SIDE: f32 = 512.0;

/// How a correction fills its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// The texture of the source with the tone and the light of the edge of the place: a clone
    /// followed by a correction by the difference of the edges.
    #[default]
    Heal,
    /// A faithful copy of the source.
    Clone,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Correction {
    pub mode: Mode,
    /// The place corrected, in parts of the upright photo: one point is a round correction,
    /// more are the line of a stroke.
    pub points: Vec<[f32; 2]>,
    /// Where the copy is taken from: the point that matches the first of `points`.
    pub source: [f32; 2],
    /// The diameter, in parts of the long side.
    pub size: f32,
    /// 0 (a hard edge) to 1 (the fall starts at the centre).
    pub softness: f32,
    /// 0 (nothing) to 1.
    pub opacity: f32,
}

impl Default for Correction {
    fn default() -> Self {
        // a fiftieth of the long side, half soft, full strength: covers a spot at once (our own design)
        Correction {
            mode: Mode::Heal,
            points: vec![],
            source: [0.5, 0.5],
            size: 0.03,
            softness: 0.5,
            opacity: 1.0,
        }
    }
}

impl Correction {
    /// How far the source is from the place, in parts of the photo.
    pub fn offset(&self) -> [f32; 2] {
        let at = self.points.first().copied().unwrap_or(self.source);
        [self.source[0] - at[0], self.source[1] - at[1]]
    }

    /// The correction with its place and its source moved by `d` (parts of the photo).
    pub fn moved(&self, d: [f32; 2]) -> Correction {
        let mut c = self.clone();
        for p in &mut c.points {
            *p = [p[0] + d[0], p[1] + d[1]];
        }
        c.source = [c.source[0] + d[0], c.source[1] + d[1]];
        c
    }
}

/// A number that names these corrections, for the cache of the photo they were applied to: two
/// lists that heal the same way have the same key.
pub fn key(list: &[Correction]) -> u64 {
    let mut s = std::collections::hash_map::DefaultHasher::new();
    list.len().hash(&mut s);
    for c in list {
        (
            c.mode as u8,
            c.size.to_bits(),
            c.softness.to_bits(),
            c.opacity.to_bits(),
            c.source[0].to_bits(),
            c.source[1].to_bits(),
            c.points.len(),
        )
            .hash(&mut s);
        for p in &c.points {
            (p[0].to_bits(), p[1].to_bits()).hash(&mut s);
        }
    }
    s.finish()
}

/// The place of a correction as the card reads it: the weights (0 to 1) of the pixels it
/// covers, on a small picture of the box around it.
#[derive(Debug, Clone, PartialEq)]
pub struct Tile {
    /// The box's top left corner, in pixels of the upright photo.
    pub origin: [u32; 2],
    /// The box's size, in pixels of the upright photo.
    pub area: [u32; 2],
    /// Tile pixels per photo pixel (1 unless the box is larger than [`TILE_SIDE`]).
    pub scale: f32,
    pub width: u32,
    pub height: u32,
    pub weights: Vec<f32>,
}

/// The tile of `c` on a photo of `photo` pixels; `None` for a correction with no place or nothing
/// of it inside the photo.
pub fn tile(c: &Correction, photo: (u32, u32)) -> Option<Tile> {
    let (pw, ph) = (photo.0 as f32, photo.1 as f32);
    let long = pw.max(ph);
    let radius = c.size.clamp(SIZE_LEAST, SIZE_MOST) * long / 2.0;
    let px: Vec<[f32; 2]> = c.points.iter().map(|p| [p[0] * pw, p[1] * ph]).collect();
    let first = *px.first()?;
    let (mut lo, mut hi) = (first, first);
    for p in &px {
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    // one pixel past the radius, so the edge of the weights is zero
    let x0 = (lo[0] - radius - 1.0).floor().max(0.0);
    let y0 = (lo[1] - radius - 1.0).floor().max(0.0);
    let x1 = (hi[0] + radius + 1.0).ceil().min(pw);
    let y1 = (hi[1] + radius + 1.0).ceil().min(ph);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (bw, bh) = (x1 - x0, y1 - y0);
    let k = (TILE_SIDE / bw.max(bh)).min(1.0);
    let (tw, th) = ((bw * k).ceil().max(1.0), (bh * k).ceil().max(1.0));
    // the brush of `paint` measures its size by the long side of the picture it paints on
    let stroke = Stroke {
        erase: false,
        size: 2.0 * radius * k / tw.max(th),
        softness: c.softness,
        flow: 1.0,
        points: px
            .iter()
            .map(|p| [(p[0] - x0) * k / tw, (p[1] - y0) * k / th])
            .collect(),
    };
    let mut weights = vec![0.0; (tw * th) as usize];
    paint(&mut weights, tw as u32, th as u32, &stroke);
    Some(Tile {
        origin: [x0 as u32, y0 as u32],
        area: [bw as u32, bh as u32],
        scale: k,
        width: tw as u32,
        height: th as u32,
        weights,
    })
}

// The numbers of the search for a source, all our own design, chosen so that a few thousand
// candidates are tried at once on a picture of 640 pixels.
/// How many pixels of the ring around the place are compared at most: enough to tell textures apart.
const RING_SAMPLES: usize = 400;
/// How many pixels inside the candidate are read for the flatness check.
const INSIDE_SAMPLES: usize = 100;
/// The ring compared starts a pixel outside the place and ends at this many radii (and two pixels) from it.
const RING_RADII: f32 = 1.8;
/// The smallest radius the search works with, in pixels of the grey picture: a smaller place has no ring to compare.
const LEAST_RADIUS: f32 = 2.0;
/// The candidates are spaced by a third of the radius, or a twelfth of the place's reach, whichever is wider.
const CANDIDATE_STEP: (f32, f32) = (3.0, 12.0);
/// How far from the place a candidate may be, in reaches of the place (a place's own reach is its radius for a click).
const FARTHEST: f32 = 7.0;
/// How far apart the copy and the place must be, in radii, for the two not to touch (their edges are two radii from the lines).
const APART: f32 = 2.0;
/// How many points of the place's line the overlap test reads.
const SKELETON: usize = 24;
/// What a candidate's distance costs against its fit, per reach (a tie-break that prefers the nearer one).
const NEARNESS: f32 = 1e-3;

/// `line` as `n` points spread evenly along it.
fn resample(line: &[[f32; 2]], n: usize) -> Vec<[f32; 2]> {
    let lens: Vec<f32> = line
        .windows(2)
        .map(|s| (s[1][0] - s[0][0]).hypot(s[1][1] - s[0][1]))
        .collect();
    let total: f32 = lens.iter().sum();
    if line.len() < 2 || total < 1e-6 {
        return vec![line[0]];
    }
    (0..n)
        .map(|k| {
            let mut left = total * k as f32 / (n - 1) as f32;
            for (s, l) in line.windows(2).zip(&lens) {
                if left <= *l {
                    let t = if *l > 0.0 { left / l } else { 0.0 };
                    return [
                        s[0][0] + (s[1][0] - s[0][0]) * t,
                        s[0][1] + (s[1][1] - s[0][1]) * t,
                    ];
                }
                left -= l;
            }
            line[line.len() - 1]
        })
        .collect()
}

pub fn dist_to_line(p: [f32; 2], line: &[[f32; 2]]) -> f32 {
    if line.len() == 1 {
        return (p[0] - line[0][0]).hypot(p[1] - line[0][1]);
    }
    line.windows(2)
        .map(|s| {
            let (a, b) = (s[0], s[1]);
            let d = [b[0] - a[0], b[1] - a[1]];
            let len2 = d[0] * d[0] + d[1] * d[1];
            let t = if len2 > 1e-9 {
                (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (p[0] - a[0] - d[0] * t).hypot(p[1] - a[1] - d[1] * t)
        })
        .fold(f32::MAX, f32::min)
}

/// Picks where to copy from for a correction at `points` (parts of the upright photo) of diameter
/// `size` (parts of the long side), by reading a small grey picture of the photo (`grey`, its width,
/// its height, perceptual brightness, upright). The ring just outside the place is compared with the
/// same ring moved to each candidate in an annulus around the place; the candidate whose edge is the
/// most like the place's own wins, once the copy does not overlap the place, does not leave the photo and
/// is not busier inside than the place's surroundings (so no second blemish gets copied). Returns the
/// point that matches the first of `points`, or `None` when no candidate fits.
///
/// shortcut: the grey picture is at most 640 pixels on its long side, so a blemish under about
/// a three-hundredth of the photo is compared by a ring of a couple of pixels; use a larger grey
/// picture for those if the choice shows to be poor.
pub fn find_source(grey: (usize, usize, &[f32]), points: &[[f32; 2]], size: f32) -> Option<[f32; 2]> {
    let (gw, gh, g) = grey;
    if gw < 4 || gh < 4 || g.len() < gw * gh || points.is_empty() {
        return None;
    }
    let at = |x: i32, y: i32| g[y as usize * gw + x as usize];
    let pts: Vec<[f32; 2]> = points
        .iter()
        .map(|p| [p[0] * gw as f32, p[1] * gh as f32])
        .collect();
    // at least two pixels of radius, so the ring has something to compare
    let r = (size.clamp(SIZE_LEAST, SIZE_MOST) * gw.max(gh) as f32 / 2.0).max(LEAST_RADIUS);
    let anchor = pts[0];
    // the reach of the place from its first point: where a copy must start to miss it
    let reach = pts
        .iter()
        .map(|p| (p[0] - anchor[0]).hypot(p[1] - anchor[1]))
        .fold(0.0, f32::max)
        + r;
    let (mut lo, mut hi) = (anchor, anchor);
    for p in &pts {
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    let outer = r * RING_RADII + 2.0;
    let (mut ring, mut inside) = (vec![], vec![]);
    for y in (lo[1] - outer).floor() as i32..=(hi[1] + outer).ceil() as i32 {
        for x in (lo[0] - outer).floor() as i32..=(hi[0] + outer).ceil() as i32 {
            if x < 0 || y < 0 || x >= gw as i32 || y >= gh as i32 {
                continue;
            }
            let d = dist_to_line([x as f32, y as f32], &pts);
            let rel = [x - anchor[0].round() as i32, y - anchor[1].round() as i32];
            if d > r + 1.0 && d <= outer {
                ring.push((rel, at(x, y)));
            } else if d <= r {
                inside.push(rel);
            }
        }
    }
    let thin = |n: usize, cap: usize| n.div_ceil(cap).max(1);
    let every = thin(ring.len(), RING_SAMPLES);
    let ring: Vec<_> = ring.into_iter().step_by(every).collect();
    let every = thin(inside.len(), INSIDE_SAMPLES);
    let inside: Vec<_> = inside.into_iter().step_by(every).collect();
    if ring.is_empty() {
        return None;
    }
    let variance = |v: &mut dyn Iterator<Item = f32>| {
        let all: Vec<f32> = v.collect();
        let mean = all.iter().sum::<f32>() / all.len().max(1) as f32;
        all.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / all.len().max(1) as f32
    };
    let around = variance(&mut ring.iter().map(|r| r.1));
    // the box the shifted ring and inside must stay in
    let (mut rlo, mut rhi) = ([i32::MAX; 2], [i32::MIN; 2]);
    for (rel, _) in &ring {
        rlo = [rlo[0].min(rel[0]), rlo[1].min(rel[1])];
        rhi = [rhi[0].max(rel[0]), rhi[1].max(rel[1])];
    }
    let (ax, ay) = (anchor[0].round() as i32, anchor[1].round() as i32);
    let step = (r / CANDIDATE_STEP.0).max(reach / CANDIDATE_STEP.1).max(1.0);
    let far = FARTHEST * reach + 2.0;
    let n = (far / step).ceil() as i32;
    // the line of the place thinned to a few points, for telling whether a copy would touch it
    let skeleton = resample(&pts, SKELETON);
    let mut best: Option<(f32, [i32; 2])> = None;
    for j in -n..=n {
        for i in -n..=n {
            let off = [(i as f32 * step).round() as i32, (j as f32 * step).round() as i32];
            let len = (off[0] as f32).hypot(off[1] as f32);
            if len > far {
                continue;
            }
            // the copy must not touch the place (its line shifted keeps two radii and more from the line)
            if skeleton.iter().any(|p| {
                dist_to_line([p[0] + off[0] as f32, p[1] + off[1] as f32], &skeleton) < APART * r + 1.0
            }) {
                continue;
            }
            let (cx, cy) = (ax + off[0], ay + off[1]);
            if cx + rlo[0] < 0 || cy + rlo[1] < 0 || cx + rhi[0] >= gw as i32 || cy + rhi[1] >= gh as i32 {
                continue;
            }
            let ceiling = best.map_or(f32::MAX, |b| b.0);
            let mut sum = 0.0;
            for (rel, v) in &ring {
                let d = at(cx + rel[0], cy + rel[1]) - v;
                sum += d * d;
            }
            let mut cost = sum / ring.len() as f32 + NEARNESS * len / reach;
            if cost >= ceiling {
                continue;
            }
            // a copy busier inside than the place's surroundings would bring another blemish
            if !inside.is_empty() {
                cost += (variance(&mut inside.iter().map(|rel| {
                    at(
                        (cx + rel[0]).clamp(0, gw as i32 - 1),
                        (cy + rel[1]).clamp(0, gh as i32 - 1),
                    )
                })) - around)
                    .max(0.0);
            }
            if cost < ceiling {
                best = Some((cost, off));
            }
        }
    }
    best.map(|(_, off)| {
        [
            (anchor[0] + off[0] as f32) / gw as f32,
            (anchor[1] + off[1] as f32) / gh as f32,
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dot(at: [f32; 2]) -> Correction {
        Correction {
            points: vec![at],
            size: 0.05,
            ..Default::default()
        }
    }

    #[test]
    fn a_click_is_a_disc_and_a_stroke_follows_its_line() {
        let photo = (3000, 2000);
        let t = tile(&dot([0.5, 0.5]), photo).unwrap();
        // 0.05 of the long side is 150 pixels across: the box is that and a margin
        assert!((t.area[0] as i32 - 152).abs() <= 3, "{:?}", t.area);
        assert_eq!(t.scale, 1.0);
        let at = |tile: &Tile, x: u32, y: u32| tile.weights[(y * tile.width + x) as usize];
        assert!(at(&t, t.width / 2, t.height / 2) > 0.99);
        assert_eq!(at(&t, 0, 0), 0.0);
        let stroke = Correction {
            points: vec![[0.2, 0.5], [0.4, 0.5], [0.4, 0.6]],
            size: 0.02,
            ..Default::default()
        };
        let s = tile(&stroke, photo).unwrap();
        // 0.2 of the width and the stroke's own size, over to the 0.4 mark
        assert!(s.area[0] > 600 && s.area[1] > 200, "{:?}", s.area);
        // a point of the first line has weight, a point beside the stroke has none
        let w = |p: [f32; 2]| {
            at(
                &s,
                ((p[0] * 3000.0 - s.origin[0] as f32) * s.scale) as u32,
                ((p[1] * 2000.0 - s.origin[1] as f32) * s.scale) as u32,
            )
        };
        assert!(
            w([0.3, 0.5]) > 0.9 && w([0.3, 0.6]) == 0.0,
            "{} {}",
            w([0.3, 0.5]),
            w([0.3, 0.6])
        );
        // nothing of it in the photo
        assert!(
            tile(
                &Correction {
                    points: vec![[3.0, 3.0]],
                    ..Default::default()
                },
                photo
            )
            .is_none()
        );
        assert!(tile(&Correction::default(), photo).is_none());
    }

    #[test]
    fn a_large_correction_is_painted_smaller_and_still_covers_its_disc() {
        let t = tile(
            &Correction {
                points: vec![[0.5, 0.5]],
                size: 0.2,
                ..Default::default()
            },
            (6000, 4000),
        )
        .unwrap();
        assert!(
            t.scale < 0.5 && t.width.max(t.height) as f32 <= TILE_SIDE + 1.0,
            "{} {}",
            t.scale,
            t.width
        );
        assert!(t.weights[(t.height / 2 * t.width + t.width / 2) as usize] > 0.99);
    }

    #[test]
    fn the_key_names_what_changes_the_healing_and_nothing_else() {
        let a = vec![dot([0.3, 0.3]), dot([0.6, 0.6])];
        assert_eq!(key(&a), key(&a.clone()));
        let mut b = a.clone();
        b[1].opacity = 0.5;
        assert_ne!(key(&a), key(&b));
        b = a.clone();
        b[0].source = [0.1, 0.1];
        assert_ne!(key(&a), key(&b));
        assert_ne!(key(&a), key(&a[..1]));
    }

    #[test]
    fn moving_a_correction_moves_its_source_with_it() {
        let c = Correction {
            source: [0.6, 0.5],
            ..dot([0.5, 0.5])
        };
        assert!((c.offset()[0] - 0.1).abs() < 1e-6);
        let m = c.moved([0.1, 0.2]);
        assert_eq!(m.offset(), c.offset());
        assert_eq!(m.points[0], [0.6, 0.7]);
    }

    /// 400 × 300: stripes (period 8) on the left half, a plain grey on the right.
    fn striped() -> (usize, usize, Vec<f32>) {
        let (w, h) = (400, 300);
        let mut g = vec![0.0; w * h];
        for y in 0..h {
            for x in 0..w {
                g[y * w + x] = if x < 200 {
                    0.5 + 0.3 * (x as f32 * std::f32::consts::TAU / 8.0).sin()
                } else {
                    0.2
                };
            }
        }
        (w, h, g)
    }

    #[test]
    fn the_source_lands_on_like_texture_off_the_defect_and_inside_the_photo() {
        let (w, h, mut g) = striped();
        // a dark spot of 6 pixels' radius at (100, 150)
        for y in 144..157 {
            for x in 94..107 {
                if ((x as f32 - 100.0).hypot(y as f32 - 150.0)) <= 6.0 {
                    g[y * w + x] = 0.0;
                }
            }
        }
        let at = [100.0 / 400.0, 150.0 / 300.0];
        // 20 pixels across on a picture 400 wide
        let found = find_source((w, h, &g), &[at], 20.0 / 400.0).expect("a source");
        let (x, y) = (found[0] * w as f32, found[1] * h as f32);
        assert!(
            (0.0..200.0).contains(&x) && (0.0..h as f32).contains(&y),
            "outside the striped half or the photo: {x},{y}"
        );
        assert!((x - 100.0).hypot(y - 150.0) > 20.0, "on the defect: {x},{y}");
        // it takes the stripes in phase: a whole number of periods across
        let phase = ((x - 100.0) / 8.0).fract().abs();
        assert!(phase < 0.2 || phase > 0.8, "out of phase: {x} ({phase})");
    }

    #[test]
    fn a_source_is_found_for_a_stroke_and_none_for_a_photo_too_small() {
        let (w, h, g) = striped();
        let line = [[0.2, 0.5], [0.3, 0.5], [0.3, 0.6]];
        let found = find_source((w, h, &g), &line, 0.04).expect("a source");
        assert!(found[0] > 0.0 && found[0] < 1.0 && found[1] > 0.0 && found[1] < 1.0);
        // the copy of the line keeps clear of the line: two radii (0.04 of 400 pixels across is 8 pixels' radius) at least
        let px = |p: [f32; 2]| [p[0] * w as f32, p[1] * h as f32];
        let (line_px, off) = (
            line.map(px),
            [px(found)[0] - px(line[0])[0], px(found)[1] - px(line[0])[1]],
        );
        for p in line_px {
            let d = dist_to_line([p[0] + off[0], p[1] + off[1]], &line_px);
            assert!(d > 2.0 * 8.0, "the copy of {p:?} is {d} from the line");
        }
        // a long stroke finds a place as well, and not on itself
        let long = [[0.3, 0.5], [0.45, 0.5], [0.6, 0.52]];
        let found = find_source((w, h, &g), &long, 0.03).expect("a source for a long stroke");
        let off = [
            (found[0] - long[0][0]) * w as f32,
            (found[1] - long[0][1]) * h as f32,
        ];
        let line_px = long.map(px);
        assert!(
            line_px
                .iter()
                .all(|p| dist_to_line([p[0] + off[0], p[1] + off[1]], &line_px) > 2.0 * 6.0),
            "{off:?}"
        );
        assert!(find_source((3, 3, &[0.0; 9]), &[[0.5, 0.5]], 0.05).is_none());
        assert!(find_source((w, h, &g), &[], 0.05).is_none());
    }
}
