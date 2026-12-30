//! The edge step: the network's small answer brought to the photo's size so that its edge follows the
//! edge of the thing in the photo, thin branches included. No card.
//!
//! In a small window of a photo, how much a place belongs to the mask can be told from its colour: the
//! mask is taken as a straight-line function of red, green and blue there, by least squares (the guided
//! filter of He, Sun and Tang, "Guided Image Filtering", IEEE TPAMI 2013, with a colour guide). The
//! functions are found on a reduced copy of the photo, as they change slowly from place to place, and are
//! then read with the full-size photo's own colours (He and Sun, "Fast Guided Filter", 2015).
//!
//! For the sky it is done twice. After the first time the sky seen between branches has a weight in between, because
//! the network left much of it out; the answer is stretched so that those places count as sky, and the
//! second time makes them follow the colours again. The other way round is not mended: twigs in a place the
//! network gave wholly to the sky stay in it.
//!
//! For people it is done once, in a small window, with no stretch: that network was made to tell how much of each
//! place is hair, and its answer is only brought to the photo's own pixels.

use crate::{Edge, resize};

/// The long side of the reduced copy (our own design: on our test photos twice as much gained nothing
/// that shows, and 640 lost branches).
const WORK: usize = 1024;
/// Half the side of the window, in parts of the long side (our own design: about four places of the
/// network's answer, more than it blurs over; twice or three times as much was a little worse).
const REACH: f32 = 0.01;
/// The same for people (our own design: a wider one took weight out of short hair and gave it to what is behind).
const REACH_HAIR: f32 = 0.003;
/// Added to the spread of each colour, so a window of one flat colour gives its mean and not noise (our
/// own design: a hundredth of the scale, squared).
const FLAT: f32 = 1e-4;
/// The weights that become none and full between the two times (our own design, chosen on our test photos).
const STRETCH: (f32, f32) = (0.1, 0.6);

/// A plane at the reduced size.
type Small = Vec<f32>;

/// The weights (0 to 255) of `answer`, a plane of `from` (width, height), over the photo `rgba` of `size`.
pub fn follow(
    edge: Edge,
    answer: &[f32],
    from: (usize, usize),
    rgba: &[u8],
    size: (usize, usize),
) -> Vec<u8> {
    let (w, h) = size;
    let k = (WORK as f32 / w.max(h) as f32).min(1.0);
    let small = (
        ((w as f32 * k).round() as usize).max(1),
        ((h as f32 * k).round() as usize).max(1),
    );
    let guide = reduced(rgba, size, small);
    let part = if edge == Edge::Branches { REACH } else { REACH_HAIR };
    let reach = ((part * small.0.max(small.1) as f32).round() as usize).max(1);
    let first = lines(&guide, &resize::plane(answer, from, small), small, reach);
    let last = match edge {
        Edge::Hair => first,
        Edge::Branches => {
            let stretched: Small = (0..small.0 * small.1)
                .map(|i| {
                    let v = first[3][i] + (0..3).map(|c| first[c][i] * guide[c][i]).sum::<f32>();
                    ((v - STRETCH.0) / (STRETCH.1 - STRETCH.0)).clamp(0.0, 1.0)
                })
                .collect();
            lines(&guide, &stretched, small, reach)
        }
    };

    let mut out = vec![0u8; w * h];
    let rows = h.div_ceil(std::thread::available_parallelism().map_or(1, |n| n.get()));
    std::thread::scope(|s| {
        for (part, out) in out.chunks_mut(rows * w).enumerate() {
            let last = &last;
            s.spawn(move || {
                for (y, row) in out.chunks_exact_mut(w).enumerate() {
                    let y = part * rows + y;
                    let (y0, y1, fy) = between(y, h, small.1);
                    // the four planes at this height, then along the row
                    let at: [Small; 4] = std::array::from_fn(|c| {
                        (0..small.0)
                            .map(|x| last[c][y0 * small.0 + x] * (1.0 - fy) + last[c][y1 * small.0 + x] * fy)
                            .collect()
                    });
                    for (x, (o, px)) in row
                        .iter_mut()
                        .zip(rgba[y * w * 4..].as_chunks::<4>().0)
                        .enumerate()
                    {
                        let (x0, x1, fx) = between(x, w, small.0);
                        let line = |c: usize| at[c][x0] * (1.0 - fx) + at[c][x1] * fx;
                        let v = line(3) + (0..3).map(|c| line(c) * f32::from(px[c]) / 255.0).sum::<f32>();
                        *o = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                }
            });
        }
    });
    out
}

/// The two places of a line of `to` that place `i` of a line of `from` falls between, and how far along.
fn between(i: usize, from: usize, to: usize) -> (usize, usize, f32) {
    let at = ((i as f32 + 0.5) * to as f32 / from as f32 - 0.5).clamp(0.0, (to - 1) as f32);
    (at as usize, (at as usize + 1).min(to - 1), at.fract())
}

/// Red, green and blue (0 to 1, as encoded) of the photo at the size `to`, each place the mean of what it covers.
fn reduced(rgba: &[u8], (w, h): (usize, usize), to: (usize, usize)) -> [Small; 3] {
    let mut sums = vec![[0u32; 4]; to.0 * to.1];
    for (y, row) in rgba.chunks_exact(w * 4).enumerate() {
        let line = &mut sums[y * to.1 / h * to.0..][..to.0];
        for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
            let s = &mut line[x * to.0 / w];
            for (s, v) in s.iter_mut().zip([px[0], px[1], px[2], 1]) {
                *s += u32::from(v);
            }
        }
    }
    std::array::from_fn(|c| {
        sums.iter()
            .map(|s| s[c] as f32 / (s[3].max(1) as f32 * 255.0))
            .collect()
    })
}

/// For each place, the three slopes and the offset of the line that gives `mask` from the colours of
/// `guide`, the mean of those of every window the place is in.
fn lines(guide: &[Small; 3], mask: &[f32], size: (usize, usize), reach: usize) -> [Small; 4] {
    let mean = |v: &[f32]| window_mean(v, size, reach);
    let product = |a: &[f32], b: &[f32]| mean(&a.iter().zip(b).map(|(a, b)| a * b).collect::<Small>());
    let g: [Small; 3] = std::array::from_fn(|c| mean(&guide[c]));
    let m = mean(mask);
    let with_mask: [Small; 3] = std::array::from_fn(|c| product(&guide[c], mask));
    let pairs = [(0, 0), (0, 1), (0, 2), (1, 1), (1, 2), (2, 2)].map(|(a, b)| product(&guide[a], &guide[b]));
    let mut out: [Small; 4] = std::array::from_fn(|_| vec![0.0; mask.len()]);
    for i in 0..mask.len() {
        let spread = |pair: usize, a: usize, b: usize| pairs[pair][i] - g[a][i] * g[b][i];
        // the symmetric matrix [[a, b, c], [b, d, e], [c, e, f]], turned over by its cofactors
        let (a, b, c) = (spread(0, 0, 0) + FLAT, spread(1, 0, 1), spread(2, 0, 2));
        let (d, e, f) = (spread(3, 1, 1) + FLAT, spread(4, 1, 2), spread(5, 2, 2) + FLAT);
        let y: [f32; 3] = std::array::from_fn(|c| with_mask[c][i] - g[c][i] * m[i]);
        let top = [d * f - e * e, c * e - b * f, b * e - c * d];
        let whole = a * top[0] + b * top[1] + c * top[2];
        let (mid, low) = (
            [top[1], a * f - c * c, b * c - a * e],
            [top[2], b * c - a * e, a * d - b * b],
        );
        let slopes = [top, mid, low].map(|r| (r[0] * y[0] + r[1] * y[1] + r[2] * y[2]) / whole);
        for c in 0..3 {
            out[c][i] = slopes[c];
        }
        out[3][i] = m[i] - (0..3).map(|c| slopes[c] * g[c][i]).sum::<f32>();
    }
    out.map(|v| mean(&v))
}

/// The mean of the window of `reach` places each way around each place, cut at the borders.
fn window_mean(v: &[f32], (w, h): (usize, usize), reach: usize) -> Small {
    let window = |i: usize, n: usize| (i.saturating_sub(reach), (i + reach + 1).min(n));
    let mut across = Vec::with_capacity(v.len());
    for row in v.chunks_exact(w) {
        let mut sum = 0.0f64;
        let (mut from, mut to) = (0, 0);
        for x in 0..w {
            let (a, b) = window(x, w);
            sum += row[to..b].iter().map(|v| f64::from(*v)).sum::<f64>()
                - row[from..a].iter().map(|v| f64::from(*v)).sum::<f64>();
            (from, to) = (a, b);
            across.push((sum / (b - a) as f64) as f32);
        }
    }
    let mut out = Vec::with_capacity(v.len());
    let mut sums = vec![0.0f64; w];
    let (mut from, mut to) = (0, 0);
    for y in 0..h {
        let (a, b) = window(y, h);
        for (row, sign) in (to..b).map(|r| (r, 1.0)).chain((from..a).map(|r| (r, -1.0))) {
            for (s, v) in sums.iter_mut().zip(&across[row * w..]) {
                *s += sign * f64::from(*v);
            }
        }
        (from, to) = (a, b);
        out.extend(sums.iter().map(|s| (s / (b - a) as f64) as f32));
    }
    out
}
