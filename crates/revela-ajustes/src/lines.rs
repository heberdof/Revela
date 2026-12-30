//! Straight lines in a photo and the straighten angle and perspective that stand them up: the
//! Auto and the Guided perspective. Classic and small, no model: the edges of a reduced grey
//! picture vote in a Hough transform (Hough, 1962; Duda and Hart, 1972, the (angle, distance)
//! form of the line), the peaks are kept as segments, and a pattern search finds the three
//! numbers (angle, vertical, horizontal) that bring most of them to the vertical and the
//! horizontal.

use crate::{Crop, Geometry};

/// A straight segment in parts of the upright photo (0 to 1 each way, y down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    pub a: [f32; 2],
    pub b: [f32; 2],
    /// How much the segment counts (the share of the photo's diagonal it spans, for the
    /// detected ones; 1 for a drawn one).
    pub weight: f32,
    /// The axis it must end up on; `None` takes whichever is nearer.
    pub axis: Option<Axis>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Vertical,
    Horizontal,
}

/// What the Auto may change: only the straighten angle, that and the vertical perspective,
/// or all three.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Perspective {
    Level,
    Vertical,
    Full,
}

/// Angle step of the Hough accumulator, degrees (our own design: finer than the 0.5 degrees
/// the result must be right to).
const ANGLE_STEP: f32 = 0.5;
/// An edge pixel votes for the lines within this many degrees of its gradient's direction
/// (our own design: the Sobel direction of a blurred edge is good to about a degree).
const VOTE_SPREAD: f32 = 1.0;
/// The share of pixels taken as edges, the strongest gradients first (our own design).
const EDGE_SHARE: f32 = 0.08;
/// No gradient weaker than this counts as an edge, whatever the share (grey 0 to 1, Sobel
/// divided by 8: about 4% contrast; our own design).
const EDGE_FLOOR: f32 = 0.02;
/// Peaks closer than this (degrees, pixels) to a stronger one are the same line (our own design: a vote
/// spreads over a few bins of the accumulator).
const PEAK_ANGLE: f32 = 4.0;
const PEAK_DISTANCE: f32 = 4.0;
/// The most lines kept (our own design: a building has a few dozen straight edges, and the rest of the
/// peaks are weaker).
const MAX_LINES: usize = 40;
/// A segment shorter than this share of the picture's shorter side is dropped, and a gap
/// longer than this share of it breaks a segment in two (our own design).
const MIN_LENGTH: f32 = 0.12;
const MAX_GAP: f32 = 0.04;
/// Two lines closer than this in angle (degrees) and in distance (pixels) are the same line. The two
/// edges of a thick line are about 3 pixels apart and stay two (our own design).
const SAME_ANGLE: f32 = 1.0;
const SAME_DISTANCE: f32 = 2.0;
/// Rounds of refining a line from the pixels near it (our own design: a line seeded half a degree off settles within these).
const REFINE: usize = 6;
/// How far from a line an edge pixel may lie to belong to it, pixels, and how far its
/// gradient may turn from the line's normal, degrees (our own design: an edge of a reduced photo is
/// 1 to 2 pixels thick, and its gradient is good to a few degrees).
const NEAR: f32 = 1.5;
const TURN: f32 = 8.0;

/// The segments found in a grey picture (`w` × `h`, values 0 to 1, row by row), longest first.
pub fn detect_lines(grey: &[f32], w: usize, h: usize) -> Vec<Segment> {
    if w < 8 || h < 8 || grey.len() < w * h {
        return vec![];
    }
    // Sobel, divided by 8: a step of contrast c gives c / 2.
    let at = |x: usize, y: usize| grey[y * w + x];
    let mut grad = vec![(0.0f32, 0.0f32, 0.0f32); w * h];
    let mut strengths = Vec::with_capacity(w * h);
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let gx = (at(x + 1, y - 1) + 2.0 * at(x + 1, y) + at(x + 1, y + 1)
                - at(x - 1, y - 1)
                - 2.0 * at(x - 1, y)
                - at(x - 1, y + 1))
                / 8.0;
            let gy = (at(x - 1, y + 1) + 2.0 * at(x, y + 1) + at(x + 1, y + 1)
                - at(x - 1, y - 1)
                - 2.0 * at(x, y - 1)
                - at(x + 1, y - 1))
                / 8.0;
            let m = gx.hypot(gy);
            grad[y * w + x] = (gx, gy, m);
            strengths.push(m);
        }
    }
    strengths.sort_by(|a, b| a.total_cmp(b));
    let cut = strengths[((strengths.len() as f32 * (1.0 - EDGE_SHARE)) as usize).min(strengths.len() - 1)]
        .max(EDGE_FLOOR);
    let edges: Vec<(usize, usize, f32, f32)> = (1..h - 1)
        .flat_map(|y| (1..w - 1).map(move |x| (x, y)))
        .filter_map(|(x, y)| {
            let (gx, gy, m) = grad[y * w + x];
            (m > cut).then(|| (x, y, m, gy.atan2(gx).to_degrees().rem_euclid(180.0)))
        })
        .collect();

    // The accumulator: angle of the line's normal, 0 to 180 degrees, against distance from the
    // origin (the corner), shifted by `offset` so it is never negative.
    let bins = (180.0 / ANGLE_STEP) as usize;
    let diag = (w as f32).hypot(h as f32);
    // the distance runs from -h (normals pointing up and left) to w
    let offset = h as f32;
    let rho_len = (w + h) + 2;
    let mut acc = vec![0.0f32; bins * rho_len];
    let spread = (VOTE_SPREAD / ANGLE_STEP).round() as i32;
    let cos_sin: Vec<(f32, f32)> = (0..bins)
        .map(|i| (i as f32 * ANGLE_STEP).to_radians())
        .map(|a| (a.cos(), a.sin()))
        .collect();
    for &(x, y, m, g) in &edges {
        let centre = (g / ANGLE_STEP).round() as i32;
        for d in -spread..=spread {
            let i = (centre + d).rem_euclid(bins as i32) as usize;
            let (c, s) = cos_sin[i];
            let rho = x as f32 * c + y as f32 * s + offset;
            if (0.0..rho_len as f32).contains(&rho) {
                acc[i * rho_len + rho.round() as usize] += m;
            }
        }
    }

    let mut found = vec![];
    // a peak under this share of the strongest is texture, not a line (our own design)
    let floor = acc.iter().cloned().fold(0.0, f32::max) * 0.15;
    while found.len() < MAX_LINES {
        let (best, &top) = acc
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .expect("not empty");
        if top < floor || top <= 0.0 {
            break;
        }
        let (bi, br) = ((best / rho_len) as i32, (best % rho_len) as i32);
        found.push((bi as f32 * ANGLE_STEP, br as f32 - offset));
        let da = (PEAK_ANGLE / ANGLE_STEP) as i32;
        let dr = PEAK_DISTANCE as i32;
        for di in -da..=da {
            let i = (bi + di).rem_euclid(bins as i32) as usize;
            for r in (br - dr).max(0)..=(br + dr).min(rho_len as i32 - 1) {
                acc[i * rho_len + r as usize] = 0.0;
            }
        }
    }

    // Each line becomes the longest unbroken run of the edge pixels that lie on it.
    let short = w.min(h) as f32;
    let mut out = vec![];
    let mut kept: Vec<(f32, f32)> = vec![];
    for (psi, rho) in found {
        let (mut psi, mut rho) = (psi, rho);
        // The line refined by total least squares through the pixels on it, and again with the
        // pixels near the refined line: the accumulator's angle is only good to its step, and
        // the pixels near that rough line are few where it strays from the true one.
        let (mut mx, mut my, mut tx, mut ty) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let mut inliers = vec![];
        for _ in 0..REFINE {
            let (ny, nx) = psi.to_radians().sin_cos();
            inliers = edges
                .iter()
                .filter(|&&(x, y, _, g)| {
                    let dist = (x as f32 * nx + y as f32 * ny - rho).abs();
                    let turn = ((g - psi + 90.0).rem_euclid(180.0) - 90.0).abs();
                    dist <= NEAR && turn <= TURN
                })
                .map(|&(x, y, _, _)| (x as f32, y as f32))
                .collect();
            // Only the longest unbroken stretch counts: a line drawn across two parallel edges would
            // otherwise settle between them, tilted.
            inliers = longest_run(inliers, (-ny, nx), MAX_GAP * short);
            if inliers.len() < 2 {
                break;
            }
            let n = inliers.len() as f32;
            (mx, my) = (
                inliers.iter().map(|p| p.0).sum::<f32>() / n,
                inliers.iter().map(|p| p.1).sum::<f32>() / n,
            );
            let (sxx, syy, sxy) = inliers.iter().fold((0.0, 0.0, 0.0), |a, p| {
                (
                    a.0 + (p.0 - mx).powi(2),
                    a.1 + (p.1 - my).powi(2),
                    a.2 + (p.0 - mx) * (p.1 - my),
                )
            });
            (ty, tx) = (0.5 * (2.0 * sxy).atan2(sxx - syy)).sin_cos();
            // the normal of the refined line, as an angle of 0 to 180 degrees
            psi = (tx.atan2(-ty).to_degrees()).rem_euclid(180.0);
            let (ny, nx) = psi.to_radians().sin_cos();
            rho = mx * nx + my * ny;
        }
        if inliers.len() < 2 {
            continue;
        }
        // Several peaks can settle on the same line: it counts once.
        if kept.iter().any(|&(p, r): &(f32, f32)| {
            ((p - psi + 90.0).rem_euclid(180.0) - 90.0).abs() < SAME_ANGLE && (r - rho).abs() < SAME_DISTANCE
        }) {
            continue;
        }
        let mut along: Vec<f32> = inliers
            .iter()
            .map(|p| (p.0 - mx) * tx + (p.1 - my) * ty)
            .collect();
        along.sort_by(|a, b| a.total_cmp(b));
        let (mut best, mut start) = ((0.0f32, 0.0f32), along[0]);
        for pair in along.windows(2) {
            if pair[1] - pair[0] > MAX_GAP * short {
                if pair[0] - start > best.1 - best.0 {
                    best = (start, pair[0]);
                }
                start = pair[1];
            }
        }
        let last = *along.last().expect("not empty");
        if last - start > best.1 - best.0 {
            best = (start, last);
        }
        if best.1 - best.0 < MIN_LENGTH * short {
            continue;
        }
        let point = |s: f32| [(mx + s * tx + 0.5) / w as f32, (my + s * ty + 0.5) / h as f32];
        kept.push((psi, rho));
        out.push(Segment {
            a: point(best.0),
            b: point(best.1),
            weight: (best.1 - best.0) / diag,
            axis: None,
        });
    }
    out.sort_by(|a, b| b.weight.total_cmp(&a.weight));
    out
}

/// The points of the longest stretch of `points` along the direction `t`, a stretch being broken by a gap
/// longer than `gap`.
fn longest_run(mut points: Vec<(f32, f32)>, t: (f32, f32), gap: f32) -> Vec<(f32, f32)> {
    if points.is_empty() {
        return points;
    }
    let along = |p: &(f32, f32)| p.0 * t.0 + p.1 * t.1;
    points.sort_by(|a, b| along(a).total_cmp(&along(b)));
    let (mut best, mut best_len, mut start) = ((0, 1), -1.0f32, 0usize);
    for i in 1..=points.len() {
        if i == points.len() || along(&points[i]) - along(&points[i - 1]) > gap {
            let len = along(&points[i - 1]) - along(&points[start]);
            if len > best_len {
                (best, best_len) = ((start, i), len);
            }
            start = i;
        }
    }
    points[best.0..best.1].to_vec()
}

/// Turns the guide lines drawn on `crop` into segments: the more upright ones must end up
/// vertical and the more level ones horizontal, judged on the photo as it is before any
/// straightening or perspective, so the answer does not change as the bars move.
pub fn guide_segments(crop: &Crop, distortion: f32, w: u32, h: u32) -> Vec<Segment> {
    let base = Geometry::new(
        &Crop {
            angle: 0.0,
            vertical: 0.0,
            horizontal: 0.0,
            scale: 1.0,
            aspect: 0.0,
            rect: [0.0, 0.0, 1.0, 1.0],
            ..*crop
        },
        distortion,
        w,
        h,
    );
    crop.guides[..(crop.guide_count as usize).min(crate::GUIDES)]
        .iter()
        .map(|g| {
            let (a, b) = ([g[0], g[1]], [g[2], g[3]]);
            let (oa, ob) = (base.to_output(a), base.to_output(b));
            let (dx, dy) = ((ob[0] - oa[0]) * base.canvas.0, (ob[1] - oa[1]) * base.canvas.1);
            Segment {
                a,
                b,
                weight: 1.0,
                axis: Some(if dy.abs() >= dx.abs() {
                    Axis::Vertical
                } else {
                    Axis::Horizontal
                }),
            }
        })
        .collect()
}

/// The deviation, in degrees, of the segment's direction from the axis it should lie on, once
/// the photo is shown with `crop`. `None` when the segment cannot be placed.
fn deviation(g: &Geometry, s: &Segment) -> Option<f32> {
    let (oa, ob) = (g.to_output(s.a), g.to_output(s.b));
    let (dx, dy) = ((ob[0] - oa[0]) * g.canvas.0, (ob[1] - oa[1]) * g.canvas.1);
    if !(dx.is_finite() && dy.is_finite()) || dx.abs() + dy.abs() > 1e6 {
        return None;
    }
    let (from_vertical, from_horizontal) = (
        dx.abs().atan2(dy.abs()).to_degrees(),
        dy.abs().atan2(dx.abs()).to_degrees(),
    );
    Some(match s.axis {
        Some(Axis::Vertical) => from_vertical,
        Some(Axis::Horizontal) => from_horizontal,
        None => from_vertical.min(from_horizontal),
    })
}

/// A detected line's deviation larger than this counts as this much: a line that is not meant to
/// be upright or level (a roof, a diagonal) must not pull the answer. A line the person drew
/// has no cap (our own design).
const CAP: f32 = 10.0;
/// What the perspective bars cost, in degrees squared per unit of the bar, per unit of weight: the
/// answer keeps the bars small when the lines do not insist (our own design).
const BAR_COST: f32 = 4.0;

fn cost(crop: &Crop, distortion: f32, w: u32, h: u32, lines: &[Segment]) -> f32 {
    let g = Geometry::new(
        &Crop {
            rect: [0.0, 0.0, 1.0, 1.0],
            ..*crop
        },
        distortion,
        w,
        h,
    );
    let total: f32 = lines.iter().map(|l| l.weight).sum();
    let sum: f32 = lines
        .iter()
        .map(|l| {
            l.weight
                * deviation(&g, l)
                    .map_or(CAP, |d| if l.axis.is_some() { d } else { d.min(CAP) })
                    .powi(2)
        })
        .sum();
    sum + total * BAR_COST * (crop.vertical.powi(2) + crop.horizontal.powi(2))
}

/// The angle and perspective of `crop` that put `lines` on the axes, as far as `mode` allows
/// (the rest of the crop is kept). `None` without lines.
pub fn fit_lines(
    crop: &Crop,
    distortion: f32,
    w: u32,
    h: u32,
    lines: &[Segment],
    mode: Perspective,
) -> Option<Crop> {
    if lines.is_empty() {
        return None;
    }
    let start = Crop {
        angle: 0.0,
        vertical: if mode == Perspective::Level {
            crop.vertical
        } else {
            0.0
        },
        horizontal: if mode == Perspective::Full {
            0.0
        } else {
            crop.horizontal
        },
        ..*crop
    };
    let eval = |c: &Crop| cost(c, distortion, w, h, lines);
    // The angle first, over the whole range a hand could be off by. The capped cost has flat
    // stretches, so the search runs from the best angle of the grid and from none at all, and
    // the better end wins.
    let (mut grid_cost, mut grid_angle) = (f32::MAX, 0.0f32);
    for i in -90..=90 {
        let a = i as f32 * 0.5;
        let c = eval(&Crop { angle: a, ..start });
        if c < grid_cost {
            (grid_cost, grid_angle) = (c, a);
        }
    }
    [
        Crop {
            angle: grid_angle,
            ..start
        },
        start,
    ]
    .into_iter()
    .map(|from| descend(from, mode, &eval))
    .min_by(|a, b| a.1.total_cmp(&b.1))
    .map(|(c, _)| c)
}

/// Pattern search from `best`: every number the mode owns, in turn, one step each way, with a
/// step that halves when none helps.
fn descend(mut best: Crop, mode: Perspective, eval: &impl Fn(&Crop) -> f32) -> (Crop, f32) {
    let mut best_cost = eval(&best);
    // the steps start at the grid's (half a degree) and a tenth of a bar, and halve 12 times at most: under
    // 0.001 degrees (our own design)
    let (mut step_angle, mut step_bar) = (0.5f32, 0.1f32);
    for _ in 0..16 {
        let mut moved = false;
        for which in 0..3 {
            if (which == 1 && mode == Perspective::Level) || (which == 2 && mode != Perspective::Full) {
                continue;
            }
            for sign in [-1.0f32, 1.0] {
                let mut c = best;
                match which {
                    0 => c.angle = (c.angle + sign * step_angle).clamp(-45.0, 45.0),
                    1 => c.vertical = (c.vertical + sign * step_bar).clamp(-1.0, 1.0),
                    _ => c.horizontal = (c.horizontal + sign * step_bar).clamp(-1.0, 1.0),
                }
                let k = eval(&c);
                if k < best_cost - 1e-6 {
                    (best, best_cost, moved) = (c, k, true);
                }
            }
        }
        if !moved {
            step_angle /= 2.0;
            step_bar /= 2.0;
        }
    }
    (best, best_cost)
}

/// [`fit_lines`] on the guide lines drawn on the crop, taking all three.
pub fn fit_guides(crop: &Crop, distortion: f32, w: u32, h: u32) -> Option<Crop> {
    fit_lines(
        crop,
        distortion,
        w,
        h,
        &guide_segments(crop, distortion, w, h),
        Perspective::Full,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grey picture of `w` × `h`: white, with dark lines 1.5 pixels wide between the given
    /// points (in pixels).
    fn drawn(w: usize, h: usize, lines: &[([f32; 2], [f32; 2])]) -> Vec<f32> {
        let mut img = vec![0.9f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let p = [x as f32 + 0.5, y as f32 + 0.5];
                let near = lines.iter().map(|&(a, b)| {
                    let (d, q) = ([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]);
                    let t = ((q[0] * d[0] + q[1] * d[1]) / (d[0] * d[0] + d[1] * d[1])).clamp(0.0, 1.0);
                    (p[0] - a[0] - t * d[0]).hypot(p[1] - a[1] - t * d[1])
                });
                let dist = near.fold(f32::MAX, f32::min);
                img[y * w + x] = 0.1 + 0.8 * ((dist - 0.25) / 1.0).clamp(0.0, 1.0);
            }
        }
        img
    }

    /// The grid of a building: five uprights and four level bars, turned by `deg` clockwise
    /// round the middle.
    fn building(w: usize, h: usize, deg: f32) -> Vec<f32> {
        let (s, c) = deg.to_radians().sin_cos();
        let turn = |p: [f32; 2]| {
            let (x, y) = (p[0] - w as f32 / 2.0, p[1] - h as f32 / 2.0);
            [x * c - y * s + w as f32 / 2.0, x * s + y * c + h as f32 / 2.0]
        };
        let mut lines = vec![];
        for i in 0..5 {
            let x = 80.0 + i as f32 * 60.0;
            lines.push((turn([x, 40.0]), turn([x, h as f32 - 40.0])));
        }
        for j in 0..4 {
            let y = 60.0 + j as f32 * 60.0;
            lines.push((turn([60.0, y]), turn([w as f32 - 60.0, y])));
        }
        drawn(w, h, &lines)
    }

    const W: usize = 400;
    const H: usize = 300;

    #[test]
    fn the_auto_level_recovers_the_turn_and_stands_the_uprights_up() {
        for deg in [4.0f32, -6.5, 0.0] {
            let found = detect_lines(&building(W, H, deg), W, H);
            assert!(found.len() >= 6, "{deg}: only {} lines", found.len());
            let fit = fit_lines(
                &Crop::default(),
                0.0,
                W as u32,
                H as u32,
                &found,
                Perspective::Level,
            )
            .unwrap();
            // the picture was turned `deg` clockwise: straightening it takes `-deg`
            assert!((fit.angle + deg).abs() < 0.5, "{deg}: got {}", fit.angle);
            let g = Geometry::new(&fit, 0.0, W as u32, H as u32);
            // what is found is the grid's own nine lines (an exactly upright one may give both its edges), all standing
            assert!(found.len() <= 18, "{deg}: {} lines", found.len());
            let upright = found.iter().filter(|l| deviation(&g, l).unwrap() < 0.8).count();
            assert_eq!(upright, found.len(), "{deg}: {upright} of {} stand", found.len());
        }
    }

    /// Uprights that lean in toward the top, as a building photographed from below.
    fn converging(w: usize, h: usize) -> Vec<([f32; 2], [f32; 2])> {
        (0..5)
            .map(|i| {
                let xb = 70.0 + i as f32 * 65.0;
                (
                    [xb, h as f32 - 20.0],
                    [w as f32 / 2.0 + (xb - w as f32 / 2.0) * 0.75, 20.0],
                )
            })
            .collect()
    }

    #[test]
    fn the_auto_vertical_straightens_leaning_uprights_and_the_bars_say_so() {
        let found = detect_lines(&drawn(W, H, &converging(W, H)), W, H);
        assert!(found.len() >= 4, "{}", found.len());
        let level = fit_lines(
            &Crop::default(),
            0.0,
            W as u32,
            H as u32,
            &found,
            Perspective::Level,
        )
        .unwrap();
        let fit = fit_lines(
            &Crop::default(),
            0.0,
            W as u32,
            H as u32,
            &found,
            Perspective::Vertical,
        )
        .unwrap();
        assert!(fit.vertical.abs() > 0.1, "{}", fit.vertical);
        assert_eq!(fit.horizontal, 0.0);
        let worst = |c: &Crop| {
            let g = Geometry::new(c, 0.0, W as u32, H as u32);
            found
                .iter()
                .map(|l| deviation(&g, l).unwrap())
                .fold(0.0, f32::max)
        };
        assert!(worst(&fit) < 1.5, "{}", worst(&fit));
        assert!(
            worst(&level) > 3.0,
            "the turn alone cannot stand them up: {}",
            worst(&level)
        );
    }

    #[test]
    fn two_guides_on_leaning_uprights_stand_them_up() {
        let lines = converging(W, H);
        let crop = Crop {
            guide_count: 2,
            guides: {
                let p = |q: [f32; 2]| [q[0] / W as f32, q[1] / H as f32];
                let mut g = [[0.0; 4]; crate::GUIDES];
                for (k, i) in [0usize, 4].into_iter().enumerate() {
                    g[k] = [
                        p(lines[i].0)[0],
                        p(lines[i].0)[1],
                        p(lines[i].1)[0],
                        p(lines[i].1)[1],
                    ];
                }
                g
            },
            ..Default::default()
        };
        let segments = guide_segments(&crop, 0.0, W as u32, H as u32);
        assert!(segments.iter().all(|s| s.axis == Some(Axis::Vertical)));
        let fit = fit_guides(&crop, 0.0, W as u32, H as u32).unwrap();
        let g = Geometry::new(&fit, 0.0, W as u32, H as u32);
        for s in &segments {
            assert!(deviation(&g, s).unwrap() < 0.3, "{}", deviation(&g, s).unwrap());
        }
        assert_eq!(fit.guide_count, 2, "the drawn lines are kept for editing");
    }

    /// The building of the window's flow: uprights leaning in toward the top, level bars that shrink
    /// with them, all turned 3 degrees clockwise.
    fn flow_building(w: usize, h: usize) -> Vec<f32> {
        let (s, c) = 3.0f32.to_radians().sin_cos();
        let turn = |p: [f32; 2]| {
            let (x, y) = (p[0] - w as f32 / 2.0, p[1] - h as f32 / 2.0);
            [x * c - y * s + w as f32 / 2.0, x * s + y * c + h as f32 / 2.0]
        };
        let mut lines = vec![];
        for i in 0..6 {
            let xb = 150.0 + i as f32 * 120.0;
            lines.push((
                turn([xb, 560.0]),
                turn([w as f32 / 2.0 + (xb - w as f32 / 2.0) * 0.75, 40.0]),
            ));
        }
        for j in 0..4 {
            let y = 150.0 + j as f32 * 110.0;
            let k = 1.0 - 0.25 * (560.0 - y) / 520.0;
            lines.push((
                turn([w as f32 / 2.0 - 375.0 * k, y]),
                turn([w as f32 / 2.0 + 375.0 * k, y]),
            ));
        }
        drawn(w, h, &lines)
    }

    #[test]
    fn a_tilted_building_seen_from_below_stands_up_with_the_auto_vertical() {
        // the picture the window reduces a 900 x 600 photo to
        let (w, h) = (640usize, 427usize);
        let grey = flow_building(w, h);
        let found = detect_lines(&grey, w, h);
        let fit = fit_lines(&Crop::default(), 0.0, 900, 600, &found, Perspective::Vertical).unwrap();
        let g = Geometry::new(&fit, 0.0, 900, 600);
        let worst = found
            .iter()
            .map(|l| deviation(&g, l).unwrap())
            .fold(0.0, f32::max);
        assert!(
            fit.angle.abs() > 1.0 && fit.vertical.abs() > 0.05 && fit.horizontal == 0.0,
            "{fit:?}"
        );
        assert!(worst < 1.5, "every line found stands: {worst}");
    }

    #[test]
    fn a_flat_grey_picture_has_no_lines() {
        assert!(detect_lines(&vec![0.5; W * H], W, H).is_empty());
        assert!(fit_lines(&Crop::default(), 0.0, 400, 300, &[], Perspective::Full).is_none());
    }
}
