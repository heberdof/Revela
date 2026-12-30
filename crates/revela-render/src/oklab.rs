//! OKLab for linear Rec. 2020, derived here from public definitions instead of typed in:
//! the primaries and white of ITU-R BT.2020 and BT.709 (sRGB), and the two matrices that
//! define OKLab (Björn Ottosson, 2020). Also the centres of the HSL bands: the OKLab hue of
//! each named colour, made of the sRGB primaries.

type M3 = [[f64; 3]; 3];

fn mul(a: &M3, b: &M3) -> M3 {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

fn apply(m: &M3, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

fn inverse(m: &M3) -> M3 {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    [
        [
            (e * i - f * h) / det,
            (c * h - b * i) / det,
            (b * f - c * e) / det,
        ],
        [
            (f * g - d * i) / det,
            (a * i - c * g) / det,
            (c * d - a * f) / det,
        ],
        [
            (d * h - e * g) / det,
            (b * g - a * h) / det,
            (a * e - b * d) / det,
        ],
    ]
}

/// Linear RGB to CIE XYZ from the primaries' and the white's chromaticities (x, y).
fn rgb_to_xyz(primaries: [[f64; 2]; 3], white: [f64; 2]) -> M3 {
    let xyz = |[x, y]: [f64; 2]| [x / y, 1.0, (1.0 - x - y) / y];
    let cols = primaries.map(xyz);
    let p = [0, 1, 2].map(|r| [cols[0][r], cols[1][r], cols[2][r]]);
    let s = apply(&inverse(&p), xyz(white));
    [0, 1, 2].map(|r| [p[r][0] * s[0], p[r][1] * s[1], p[r][2] * s[2]])
}

const D65: [f64; 2] = [0.3127, 0.3290];
const BT2020: [[f64; 2]; 3] = [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]];
const BT709: [[f64; 2]; 3] = [[0.640, 0.330], [0.300, 0.600], [0.150, 0.060]];
/// OKLab's M1 (XYZ to cone response) and M2 (compressed cone response to L, a, b).
const OK_M1: M3 = [
    [0.8189330101, 0.3618667424, -0.1288597137],
    [0.0329845436, 0.9293118715, 0.0361456387],
    [0.0482003018, 0.2643662691, 0.6338517070],
];
const OK_M2: M3 = [
    [0.2104542553, 0.7936177850, -0.0040720468],
    [1.9779984951, -2.4285922050, 0.4505937099],
    [0.0259040371, 0.7827717662, -0.8086757660],
];

/// What the shader needs: linear Rec. 2020 to cone response and back, cone response
/// (compressed) to Lab and back, each as three columns padded to four.
pub struct Matrices {
    pub to_lms: [[f32; 4]; 3],
    pub from_lms: [[f32; 4]; 3],
    pub to_lab: [[f32; 4]; 3],
    pub from_lab: [[f32; 4]; 3],
}

fn columns(m: &M3) -> [[f32; 4]; 3] {
    [0, 1, 2].map(|c| [m[0][c] as f32, m[1][c] as f32, m[2][c] as f32, 0.0])
}

fn rec2020_to_lms() -> M3 {
    mul(&OK_M1, &rgb_to_xyz(BT2020, D65))
}

pub fn matrices() -> Matrices {
    let to = rec2020_to_lms();
    Matrices {
        to_lms: columns(&to),
        from_lms: columns(&inverse(&to)),
        to_lab: columns(&OK_M2),
        from_lab: columns(&inverse(&OK_M2)),
    }
}

/// OKLab of a linear sRGB colour.
fn srgb_to_oklab(rgb: [f64; 3]) -> [f64; 3] {
    let lms = apply(&mul(&OK_M1, &rgb_to_xyz(BT709, D65)), rgb);
    apply(&OK_M2, lms.map(f64::cbrt))
}

/// The HSL bands in order of hue: red, orange, yellow, green, cyan, blue, purple, magenta,
/// each centred on the OKLab hue (degrees) of that colour built from the sRGB primaries
/// (orange and purple halfway, in light, between their neighbours).
pub fn band_centres() -> [f32; 8] {
    let colours = [
        [1.0, 0.0, 0.0],
        [1.0, 0.5, 0.0],
        [1.0, 1.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 1.0, 1.0],
        [0.0, 0.0, 1.0],
        [0.5, 0.0, 1.0],
        [1.0, 0.0, 1.0],
    ];
    colours.map(|c| {
        let [_, a, b] = srgb_to_oklab(c);
        (b.atan2(a).to_degrees().rem_euclid(360.0)) as f32
    })
}

/// The sRGB colour (encoded, 0 to 1) of an OKLab lightness, chroma and hue in degrees, with
/// what falls outside sRGB cut: for swatches in the window.
pub fn oklch_to_srgb(l: f32, c: f32, h: f32) -> [f32; 3] {
    let (a, b) = (
        (h as f64).to_radians().cos() * c as f64,
        (h as f64).to_radians().sin() * c as f64,
    );
    let lms = apply(&inverse(&OK_M2), [l as f64, a, b]).map(|v| v * v * v);
    let rgb = apply(&inverse(&mul(&OK_M1, &rgb_to_xyz(BT709, D65))), lms);
    rgb.map(|v| {
        let v = v.clamp(0.0, 1.0);
        (if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }) as f32
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_is_l_one_without_colour_in_both_spaces() {
        let [l, a, b] = srgb_to_oklab([1.0, 1.0, 1.0]);
        assert!(
            (l - 1.0).abs() < 1e-3 && a.abs() < 1e-3 && b.abs() < 1e-3,
            "{l} {a} {b}"
        );
        let lms = apply(&rec2020_to_lms(), [1.0, 1.0, 1.0]);
        let [l, a, b] = apply(&OK_M2, lms.map(f64::cbrt));
        assert!(
            (l - 1.0).abs() < 1e-3 && a.abs() < 1e-3 && b.abs() < 1e-3,
            "{l} {a} {b}"
        );
    }

    #[test]
    fn the_derived_rec2020_matrix_agrees_with_bt2087() {
        // A Rec. 2020 colour and the same colour in sRGB primaries (BT.2087) give one OKLab.
        let to709: M3 = [
            [1.6605, -0.5876, -0.0728],
            [-0.1246, 1.1329, -0.0083],
            [-0.0182, -0.1006, 1.1187],
        ];
        let c = [0.3, 0.5, 0.2];
        let a = apply(&OK_M2, apply(&rec2020_to_lms(), c).map(f64::cbrt));
        let b = srgb_to_oklab(apply(&to709, c));
        assert!((0..3).all(|i| (a[i] - b[i]).abs() < 2e-3), "{a:?} {b:?}");
    }

    #[test]
    fn a_swatch_goes_back_to_its_colour() {
        let [l, a, b] = srgb_to_oklab([1.0, 0.0, 0.0]);
        let s = oklch_to_srgb(l as f32, a.hypot(b) as f32, b.atan2(a).to_degrees() as f32);
        assert!((s[0] - 1.0).abs() < 1e-3 && s[1] < 1e-2 && s[2] < 1e-2, "{s:?}");
    }

    #[test]
    fn the_bands_go_round_the_hue_circle_in_order() {
        let c = band_centres();
        assert!(c.windows(2).all(|w| w[0] < w[1]), "{c:?}");
        // Red near 29°, blue near 264°: the known OKLab hues of the sRGB primaries.
        assert!((c[0] - 29.2).abs() < 0.5 && (c[5] - 264.1).abs() < 0.5, "{c:?}");
    }
}
