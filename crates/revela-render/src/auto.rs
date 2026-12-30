//! Auto: the Light and Colour controls worked out from the photo itself, our own design.
//! `Stats::measure` reads the photo once on upload; `auto` is a pure function from those
//! statistics to the control values, so it is tested without a GPU. The ideas are public ones:
//! percentiles of the luminance histogram for the tones, and the grey-world assumption
//! (Buchsbaum, 1980: the average of a scene's neutral areas is grey) for the white balance.

use revela_ajustes::Edits;

/// Middle grey, as in `develop.wgsl`.
const MIDDLE_GREY: f32 = 0.18;
/// Rec. 2020 luminance weights (ITU-R BT.2020, table 4), as in `develop.wgsl`.
const LUMA: [f32; 3] = [0.2627, 0.6780, 0.0593];
/// The histogram covers 16 stops around middle grey (-12 to +4), in sixths of a stop: our own
/// design, from the range a 14-bit sensor and a bright sky span.
const FIRST_STOP: f32 = -12.0;
const BINS_PER_STOP: f32 = 6.0;
const BINS: usize = 96;
/// About this many pixels are read, on a regular grid: a 0.5% percentile still rests on over a
/// thousand samples, and a 50-megapixel photo costs about 1/200 of a full pass. Our own design.
const SAMPLES: f64 = 262_144.0;
/// A pixel counts as nearly neutral when (max - min) / max is under this, and its luminance is
/// neither deep shadow nor near white. Our own design.
const NEUTRAL_CHROMA: f32 = 0.4;
const NEUTRAL_LOW: f32 = 0.03;
const NEUTRAL_HIGH: f32 = 0.9;
/// Fewer neutral samples than this share of the photo and the white balance is left alone.
const NEUTRAL_SHARE: f32 = 0.02;

/// What Auto needs to know about a photo.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    /// Samples per sixth of a stop of luminance, from -12 to +4 stops around middle grey.
    hist: [u32; BINS],
    samples: u32,
    /// Sum of red, green and blue over the nearly neutral samples, and how many there were.
    neutral: [f64; 3],
    neutral_n: u32,
    /// Sum of (max - min) / max over the samples of middle luminance, and how many.
    chroma: f64,
    chroma_n: u32,
    /// Samples at a high-contrast edge, and how many of them lean purple or green.
    edge_n: u32,
    purple_n: u32,
    green_n: u32,
}

/// The fringes, as `defringe` in `develop.wgsl` sees them: how far from a sample its neighbours
/// are read (photo pixels), the contrast ratio that makes an edge, and how far red and blue (or
/// green) must lie above the other for the colour to lean. The middle of the shader's ramps.
const FRINGE_REACH: usize = 3;
const FRINGE_EDGE: f32 = 0.5;
const FRINGE_LEAN: f32 = 0.1;
/// Fewer edge samples than this and the fringes are not measured (our own design).
const FRINGE_MIN_EDGES: u32 = 200;
/// Among the edge samples, this share leaning purple (or green) is what a clean photo has by
/// chance (a purple flower, a green leaf against the sky), and this much more is a fringe at the
/// strongest setting (our own design, from the fringes of ordinary lenses).
const FRINGE_CHANCE: f32 = 0.02;
const FRINGE_FULL: f32 = 0.10;

impl Stats {
    /// Reads linear Rec. 2020 RGB (three floats a pixel, row by row) on a grid.
    pub fn measure(width: u32, height: u32, rgb: &[f32]) -> Stats {
        let (w, h) = (width as usize, height as usize);
        let k = ((w as f64 * h as f64 / SAMPLES).sqrt().ceil() as usize).max(1);
        let mut s = Stats {
            hist: [0; BINS],
            samples: 0,
            neutral: [0.0; 3],
            neutral_n: 0,
            chroma: 0.0,
            chroma_n: 0,
            edge_n: 0,
            purple_n: 0,
            green_n: 0,
        };
        for y in (0..h).step_by(k) {
            for x in (0..w).step_by(k) {
                let c = &rgb[(y * w + x) * 3..][..3];
                let luma = c[0] * LUMA[0] + c[1] * LUMA[1] + c[2] * LUMA[2];
                let bin = ((luma.max(1e-9) / MIDDLE_GREY).log2() - FIRST_STOP) * BINS_PER_STOP;
                s.hist[(bin.max(0.0) as usize).min(BINS - 1)] += 1;
                s.samples += 1;
                s.fringe_sample(w, h, rgb, x, y, luma);
                let top = c[0].max(c[1]).max(c[2]);
                if top <= 0.0 || !(NEUTRAL_LOW..NEUTRAL_HIGH).contains(&luma) {
                    continue;
                }
                let chroma = (top - c[0].min(c[1]).min(c[2])) / top;
                s.chroma += chroma as f64;
                s.chroma_n += 1;
                if chroma < NEUTRAL_CHROMA {
                    (0..3).for_each(|j| s.neutral[j] += c[j] as f64);
                    s.neutral_n += 1;
                }
            }
        }
        s
    }

    /// Counts the sample at (x, y) among the edges, and among those the purple and green ones.
    fn fringe_sample(&mut self, w: usize, h: usize, rgb: &[f32], x: usize, y: usize, luma: f32) {
        let r = FRINGE_REACH;
        if x < r || y < r || x + r >= w || y + r >= h || luma <= 0.0 {
            return;
        }
        let lum = |x: usize, y: usize| {
            let c = &rgb[(y * w + x) * 3..][..3];
            c[0] * LUMA[0] + c[1] * LUMA[1] + c[2] * LUMA[2]
        };
        let (mut lo, mut hi) = (luma, luma);
        for (dx, dy) in [
            (-1i32, -1i32),
            (0, -1),
            (1, -1),
            (-1, 0),
            (1, 0),
            (-1, 1),
            (0, 1),
            (1, 1),
        ] {
            let v = lum(
                (x as i32 + dx * r as i32) as usize,
                (y as i32 + dy * r as i32) as usize,
            );
            (lo, hi) = (lo.min(v), hi.max(v));
        }
        if (hi - lo) / hi <= FRINGE_EDGE {
            return;
        }
        self.edge_n += 1;
        let c = &rgb[(y * w + x) * 3..][..3];
        self.purple_n += u32::from((c[0].min(c[2]) - c[1]) / luma > FRINGE_LEAN);
        self.green_n += u32::from((c[1] - c[0].max(c[2])) / luma > FRINGE_LEAN);
    }

    /// The purple and green amounts (0 to 1) that suit the photo, from how many of its edges lean
    /// to each; (0, 0) when the photo has too few edges to tell.
    pub fn fringes(&self) -> (f32, f32) {
        if self.edge_n < FRINGE_MIN_EDGES {
            return (0.0, 0.0);
        }
        let amount = |n: u32| {
            (((n as f32 / self.edge_n as f32 - FRINGE_CHANCE) / (FRINGE_FULL - FRINGE_CHANCE))
                .clamp(0.0, 1.0)
                * 100.0)
                .round()
                / 100.0
        };
        (amount(self.purple_n), amount(self.green_n))
    }

    /// The luminance (scene-linear) that `q` of the samples lie below, 0 to 1.
    fn percentile(&self, q: f32) -> f32 {
        let want = q * self.samples as f32;
        let mut seen = 0.0;
        for (i, &n) in self.hist.iter().enumerate() {
            if seen + n as f32 >= want && n > 0 {
                let into = (want - seen) / n as f32;
                return MIDDLE_GREY * ((i as f32 + into) / BINS_PER_STOP + FIRST_STOP).exp2();
            }
            seen += n as f32;
        }
        MIDDLE_GREY * (FIRST_STOP + BINS as f32 / BINS_PER_STOP).exp2()
    }
}

/// The base curve of scene light as `develop.wgsl` has it (`base_curve`), for one luminance.
fn base_curve(v: f32) -> f32 {
    const CONTRAST: f32 = 0.15;
    const KNEE: f32 = 0.6;
    let x = MIDDLE_GREY * (v.max(0.0) / MIDDLE_GREY).powf(1.0 + CONTRAST);
    if x > KNEE {
        KNEE + (1.0 - KNEE) * (1.0 - (-(x - KNEE) / (1.0 - KNEE)).exp())
    } else {
        x
    }
}

/// The light a luminance shows with, before the person's tone controls, at `stops` of exposure.
fn shown(v: f32, stops: f32, base: f32, scene: bool) -> f32 {
    let lit = v * (stops + base).exp2();
    if scene { base_curve(lit) } else { lit }
}

/// The exposure, within -4 to 4, at which `v` shows as `target`.
fn exposure_for(v: f32, target: f32, base: f32, scene: bool) -> f32 {
    let (mut lo, mut hi) = (-4.0f32, 4.0f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if shown(v, mid, base, scene) < target {
            lo = mid
        } else {
            hi = mid
        }
    }
    (lo + hi) / 2.0
}

/// Rounded to the hundredths the controls step by, so what the control shows is what is used.
fn hundredths(v: f32, lo: f32, hi: f32) -> f32 {
    ((v.clamp(lo, hi) * 100.0).round() / 100.0) + 0.0
}

/// `edits` with its Light and Colour controls set for the photo: Exposure, Contrast, Highlights,
/// Shadows, Whites, Blacks, Temperature, Tint and Vibrance. Saturation is left at 0 (Contrast
/// already makes the colours stronger, and Vibrance covers dull ones); everything else in
/// `edits` stays. `base_exposure` and `scene` are the photo's, as in `Source`.
pub fn auto(stats: &Stats, base_exposure: f32, scene: bool, edits: &Edits) -> Edits {
    let mut e = edits.clone();
    e.exposure = 0.0;
    e.contrast = 0.0;
    e.highlights = 0.0;
    e.shadows = 0.0;
    e.whites = 0.0;
    e.blacks = 0.0;
    e.temperature = 0.0;
    e.tint = 0.0;
    e.vibrance = 0.0;
    e.saturation = 0.0;
    if stats.samples == 0 {
        return e;
    }
    // Exposure: the median shows at KEY, then only 70% of the way there (a dark scene is often
    // meant to be dark, and a photo already near the key hardly moves); and never so far up that
    // the 99th percentile passes white. KEY = 0.2 and 70% are our own design, chosen by eye.
    const KEY: f32 = 0.2;
    let median = stats.percentile(0.5);
    let wanted = 0.7 * exposure_for(median, KEY, base_exposure, scene);
    let room = exposure_for(stats.percentile(0.99), 1.0, base_exposure, scene);
    let exposure = if wanted > 0.0 {
        wanted.min(room.max(0.0))
    } else {
        wanted
    };
    e.exposure = hundredths(exposure, -3.0, 3.0);
    let at = |q: f32| shown(stats.percentile(q), e.exposure, base_exposure, scene).max(1e-5);
    // Contrast: 0.12 for every stop the middle of the tones (5th to 95th percentile) falls short
    // of 6.5 stops; a photo wider than that is eased. Our own design.
    let spread = (at(0.95) / at(0.05)).log2();
    e.contrast = hundredths(0.12 * (6.5 - spread), -0.2, 0.4);
    // Highlights: the 95th percentile held near 0.8 (sRGB 231); each stop over is taken back at
    // 0.5 of the control (its full range is 1.5 stops, see `regions` in develop.wgsl).
    e.highlights = hundredths(-0.5 * (at(0.95) / 0.8).log2().max(0.0), -0.8, 0.0);
    // Shadows: the 10th percentile lifted toward 0.02 (sRGB 38), a stop at 0.3 of the control.
    e.shadows = hundredths(0.3 * (0.02 / at(0.10)).log2().max(0.0), 0.0, 0.8);
    // Whites: the 99.5th percentile pulled to 0.9, in stops over the control's 0.75-stop reach.
    e.whites = hundredths((0.9 / at(0.995)).log2() / 0.75 * 0.5, -0.8, 0.5);
    // Blacks: the 0.5th percentile pulled to 0.004 (sRGB about 17), if it lies above, over the
    // control's one-stop reach.
    e.blacks = hundredths(0.5 * (0.004 / at(0.005)).log2().min(0.0), -0.8, 0.0);
    // White balance by the grey-world assumption on the nearly neutral samples, taken 60% of
    // the way (a scene of one colour is not a cast). The gains are those of `balance` in
    // develop.wgsl: red and blue by 2^(0.6 t) and 2^(-0.6 t), green by 2^(-0.6 tint).
    if stats.neutral_n as f32 >= NEUTRAL_SHARE * stats.samples as f32 && stats.neutral_n > 0 {
        let m = stats.neutral.map(|v| (v / stats.neutral_n as f64) as f32);
        if m.iter().all(|&v| v > 1e-4) {
            e.temperature = hundredths(0.6 * (m[2] / m[0]).log2() / 1.2, -0.5, 0.5);
            e.tint = hundredths(0.6 * (m[1] / (m[0] * m[2]).sqrt()).log2() / 0.6, -0.3, 0.3);
        }
    }
    // Vibrance: dull photos (mean chroma under 0.3) gain up to 0.35, very colourful ones (over
    // 0.55) lose up to 0.25. Our own design.
    // A black and white photo (mean chroma under 0.05) stays as it is.
    if stats.chroma_n > 0 && stats.chroma / stats.chroma_n as f64 > 0.05 {
        let c = (stats.chroma / stats.chroma_n as f64) as f32;
        e.vibrance = hundredths(
            if c < 0.3 {
                (0.3 - c) * 1.2
            } else {
                -(c - 0.55).max(0.0) * 0.8
            },
            -0.25,
            0.35,
        );
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A photo whose luminance rises from `lo` to `hi` (scene light) evenly as the eye sees it (a
    /// 2.2 power, so its median is about 0.22 of the range), tinted by `tint`.
    fn photo(lo: f32, hi: f32, tint: [f32; 3]) -> Stats {
        let (w, h) = (64usize, 64usize);
        let rgb: Vec<f32> = (0..w * h)
            .flat_map(|i| {
                let y = lo + (hi - lo) * ((i % w) as f32 / (w - 1) as f32).powf(2.2);
                tint.map(|t| y * t)
            })
            .collect();
        Stats::measure(w as u32, h as u32, &rgb)
    }

    const GREY: [f32; 3] = [1.0, 1.0, 1.0];

    /// Stripes of light and dark, 20 pixels each; `fringe` colours the two dark pixels next to each edge.
    fn stripes(fringe: Option<[f32; 3]>) -> Stats {
        let (w, h) = (300usize, 300usize);
        let rgb: Vec<f32> = (0..w * h)
            .flat_map(|i| {
                let x = i % w % 40;
                match (x < 20, fringe) {
                    (true, _) => [0.8; 3],
                    (false, Some(f)) if x == 20 || x == 21 || x == 38 || x == 39 => f,
                    _ => [0.02; 3],
                }
            })
            .collect();
        Stats::measure(w as u32, h as u32, &rgb)
    }

    #[test]
    fn the_fringes_are_measured_at_the_edges_and_a_clean_photo_has_none() {
        assert_eq!(stripes(None).fringes(), (0.0, 0.0));
        let (purple, green) = stripes(Some([0.3, 0.05, 0.3])).fringes();
        assert!(purple > 0.9 && green == 0.0, "{purple} {green}");
        let (purple, green) = stripes(Some([0.05, 0.3, 0.05])).fringes();
        assert!(green > 0.9 && purple == 0.0, "{purple} {green}");
        // a photo without edges says nothing
        assert_eq!(photo(0.1, 0.5, GREY).fringes(), (0.0, 0.0));
    }

    fn run(s: &Stats, scene: bool) -> Edits {
        auto(s, 0.0, scene, &Edits::default())
    }

    #[test]
    fn a_dark_photo_goes_up_and_a_bright_one_down() {
        let dark = run(&photo(0.002, 0.08, GREY), false);
        let bright = run(&photo(0.3, 1.0, GREY), false);
        assert!(dark.exposure > 0.5, "{}", dark.exposure);
        assert!(bright.exposure < -0.2, "{}", bright.exposure);
    }

    #[test]
    fn a_blue_photo_is_warmed_and_a_yellow_one_cooled() {
        assert!(run(&photo(0.02, 0.6, [0.8, 0.95, 1.1]), false).temperature > 0.1);
        assert!(run(&photo(0.02, 0.6, [1.1, 0.95, 0.8]), false).temperature < -0.1);
        // A green cast moves the tint toward magenta.
        assert!(run(&photo(0.02, 0.6, [0.9, 1.1, 0.9]), false).tint > 0.05);
    }

    #[test]
    fn a_photo_that_is_already_good_hardly_changes() {
        let e = run(&photo(0.004, 1.0, GREY), false);
        assert!(e.exposure.abs() <= 0.3, "{}", e.exposure);
        for v in [
            e.contrast,
            e.highlights,
            e.shadows,
            e.whites,
            e.blacks,
            e.temperature,
            e.tint,
        ] {
            assert!(v.abs() <= 0.4, "{e:?}");
        }
        assert_eq!((e.temperature, e.tint), (0.0, 0.0), "no cast, no balance");
    }

    #[test]
    fn the_values_stay_in_the_controls_ranges_and_the_rest_is_kept() {
        let mut keep = Edits::default();
        keep.detail.sharpening = 0.4;
        keep.vignette.amount = -0.3;
        for (s, scene) in [
            (photo(0.0, 0.0005, GREY), true),
            (photo(5.0, 40.0, [0.2, 1.0, 3.0]), false),
            (photo(0.0, 4.0, [3.0, 0.1, 0.1]), true),
        ] {
            let e = auto(&s, 1.0, scene, &keep);
            assert!((-5.0..=5.0).contains(&e.exposure) && (-1.0..=1.0).contains(&e.contrast));
            for v in [
                e.highlights,
                e.shadows,
                e.whites,
                e.blacks,
                e.temperature,
                e.tint,
                e.vibrance,
                e.saturation,
            ] {
                assert!((-1.0..=1.0).contains(&v), "{e:?}");
            }
            assert_eq!((e.detail, e.vignette), (keep.detail, keep.vignette));
        }
    }

    #[test]
    fn an_empty_photo_gives_the_edits_back_neutral_in_light_and_colour() {
        assert!(auto(&Stats::measure(0, 0, &[]), 0.0, false, &Edits::default()).is_neutral());
    }
}
