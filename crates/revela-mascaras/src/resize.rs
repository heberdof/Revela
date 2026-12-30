//! The two changes of size around the network, with the sums of the Pillow library (Resample.c): the
//! network was measured on pictures shrunk by it, and another filter of the same name gives other pixels.

/// What each output place takes from the input: the first input place and the weight of each from there on.
type Weights = Vec<(usize, Vec<f64>)>;

fn weights(from: usize, to: usize, reach: f64, filter: impl Fn(f64) -> f64) -> Weights {
    let scale = from as f64 / to as f64;
    // Shrinking widens the filter, so every input pixel counts.
    let wide = scale.max(1.0);
    (0..to)
        .map(|i| {
            let centre = (i as f64 + 0.5) * scale;
            let first = (centre - reach * wide + 0.5).max(0.0) as usize;
            let end = ((centre + reach * wide + 0.5) as usize).min(from);
            let raw: Vec<f64> = (first..end)
                .map(|x| filter((x as f64 - centre + 0.5) / wide))
                .collect();
            let sum: f64 = raw.iter().sum();
            (first, raw.into_iter().map(|w| w / sum).collect())
        })
        .collect()
}

fn bicubic(x: f64) -> f64 {
    const A: f64 = -0.5; // Pillow's
    let x = x.abs();
    if x < 1.0 {
        ((A + 2.0) * x - (A + 3.0)) * x * x + 1.0
    } else if x < 2.0 {
        (((x - 5.0) * x + 8.0) * x - 4.0) * A
    } else {
        0.0
    }
}

/// Fraction bits of Pillow's whole-number weights for 8-bit pictures (32 - 8 - 2).
const BITS: u32 = 22;

/// An RGBA picture as an RGB one of `side` × `side`, bicubic, whatever its shape was. Columns first, then
/// rows, rounded to 8 bits after each.
pub fn squash(rgba: &[u8], width: usize, height: usize, side: usize) -> Vec<u8> {
    let fixed = |from| -> Vec<(usize, Vec<i32>)> {
        let whole = |w: f64| (w * f64::from(1u32 << BITS)).round() as i32;
        weights(from, side, 2.0, bicubic)
            .into_iter()
            .map(|(first, w)| (first, w.into_iter().map(whole).collect()))
            .collect()
    };
    let blend = |w: &[i32], px: &mut dyn Iterator<Item = u8>| {
        let sum: i32 = w.iter().zip(px).map(|(w, p)| w * i32::from(p)).sum();
        ((sum + (1 << (BITS - 1))) >> BITS).clamp(0, 255) as u8
    };
    let (across, down) = (fixed(width), fixed(height));
    let mut rows = Vec::with_capacity(side * height * 3);
    for row in rgba.chunks_exact(width * 4) {
        for (first, w) in &across {
            for c in 0..3 {
                rows.push(blend(w, &mut row[first * 4 + c..].iter().step_by(4).copied()));
            }
        }
    }
    let mut out = Vec::with_capacity(side * side * 3);
    for (first, w) in &down {
        for x in 0..side * 3 {
            out.push(blend(
                w,
                &mut rows[first * side * 3 + x..].iter().step_by(side * 3).copied(),
            ));
        }
    }
    out
}

/// One plane of values from `from` to `to` (width, height), bilinear.
pub fn plane(values: &[f32], from: (usize, usize), to: (usize, usize)) -> Vec<f32> {
    let triangle = |x: f64| (1.0 - x.abs()).max(0.0);
    let blend = |w: &[f64], v: &mut dyn Iterator<Item = f32>| {
        w.iter().zip(v).map(|(w, v)| w * f64::from(v)).sum::<f64>() as f32
    };
    let (across, down) = (
        weights(from.0, to.0, 1.0, triangle),
        weights(from.1, to.1, 1.0, triangle),
    );
    let mut rows = Vec::with_capacity(to.0 * from.1);
    for row in values.chunks_exact(from.0) {
        rows.extend(
            across
                .iter()
                .map(|(first, w)| blend(w, &mut row[*first..].iter().copied())),
        );
    }
    let mut out = Vec::with_capacity(to.0 * to.1);
    for (first, w) in &down {
        out.extend((0..to.0).map(|x| blend(w, &mut rows[first * to.0 + x..].iter().step_by(to.0).copied())));
    }
    out
}
