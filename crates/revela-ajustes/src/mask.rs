//! Masks: where an adjustment applies. A mask has a shape (a linear gradient, an ellipse or a
//! brushed area), may be narrowed by a range of light and a range of colour, and carries its
//! own local adjustments. The develop shader (`develop.wgsl`) evaluates the same weights on the
//! graphics card; the functions here are the same arithmetic in plain Rust, for the tests and
//! for the code that rasterises the brush.
//!
//! Positions are in parts of the upright photo (0 to 1 each way, y down), as the lens guides
//! are, so a mask follows the crop, the straighten angle, the perspective, the distortion, the
//! turns and the mirror with no sum of its own, and lands in the same relative place on a photo
//! of another size. Lengths (radii, brush sizes) are in parts of the photo's long side.
//!
//! The shape is a tagged enum. The kinds found by the program (the sky, the people) have a map of pixels kept
//! apart, in a file beside the edits file (see [`crate::EditsFile::save_map`]); the edits only name it.

use std::hash::{Hash, Hasher};

/// The most masks one photo carries (our own design: the shader reads them all in one pass, and
/// the panel's list stays short enough to scan).
pub const MAX_MASKS: usize = 16;

/// The long side of the picture a brush is painted on, in pixels (our own design: a soft
/// brush upsampled from it is smooth at any export size, a hard edge is about a thousandth of
/// the photo wide on a 24 megapixel photo). The painted picture is never larger than the photo.
pub const BRUSH_SIDE: u32 = 2048;

/// The distance between two dabs of a brush stroke, in parts of its diameter (our own design:
/// close enough that a hard brush draws a smooth line).
const DAB_SPACING: f32 = 0.12;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Mask {
    /// What the person calls it in the list.
    pub name: String,
    /// False hides it: it does nothing and does not show.
    pub visible: bool,
    pub shape: Shape,
    /// Narrows the shape to a range of light of the photo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub luminance: Option<LumRange>,
    /// Narrows the shape to a colour of the photo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colour: Option<ColourRange>,
    pub adjust: Local,
}

impl Default for Mask {
    fn default() -> Self {
        Mask {
            name: String::new(),
            visible: true,
            shape: Shape::default(),
            luminance: None,
            colour: None,
            adjust: Local::default(),
        }
    }
}

/// How a mask's weight (0 to 1) is laid over the photo.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Shape {
    /// Full weight at the start, none at the end, a smooth fall between the two lines.
    Linear {
        start: [f32; 2],
        end: [f32; 2],
        #[serde(default)]
        invert: bool,
    },
    /// An ellipse: full weight inside, falling to none at its edge over the feather.
    Radial {
        centre: [f32; 2],
        /// The two half-axes, in parts of the long side, before the turn.
        radius: [f32; 2],
        /// Degrees, clockwise.
        #[serde(default)]
        angle: f32,
        /// 0 (a hard edge) to 1 (the fall starts at the centre).
        #[serde(default = "default_feather")]
        feather: f32,
        #[serde(default)]
        invert: bool,
    },
    /// Strokes of a brush, in the order they were painted.
    Brush {
        #[serde(default)]
        strokes: Vec<Stroke>,
    },
    /// A map of pixels found by the program, with the strokes painted over it.
    Map {
        of: Found,
        /// Names the map's file (see [`crate::EditsFile::load_map`]).
        map: String,
        /// Found in the photo as the camera's lens correction gives it, where its points are elsewhere: it is
        /// the map of that picture, and not of the one without the correction (nor the other way round).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        corrected: bool,
        /// Turns the whole mask over, the strokes with it.
        #[serde(default)]
        invert: bool,
        #[serde(default)]
        strokes: Vec<Stroke>,
    },
}

/// What a map was made to find.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Found {
    Sky,
    /// The people of the photo, all in one map.
    Person,
    /// What the photo is of, whatever it is.
    Subject,
}

impl Found {
    /// Every kind, in the order the panel shows them.
    pub const ALL: [Found; 3] = [Found::Sky, Found::Person, Found::Subject];

    /// The version of the edits file from which this kind is known (see [`crate::VERSION`]).
    pub(crate) fn since(self) -> u32 {
        match self {
            Found::Sky => 2,
            Found::Person => 3,
            Found::Subject => 4,
        }
    }
}

/// The weights of a [`Shape::Map`], 0 to 255, row by row over the upright photo.
#[derive(Debug, Clone, PartialEq)]
pub struct Map {
    pub width: u32,
    pub height: u32,
    pub values: Vec<u8>,
}

/// Half the radius falls off (our own design: soft enough to blend, firm enough to see where it is).
fn default_feather() -> f32 {
    0.5
}

impl Default for Shape {
    fn default() -> Self {
        // across the middle of the photo; the panel places a new mask on the picture as shown (our own design)
        Shape::Linear {
            start: [0.5, 0.35],
            end: [0.5, 0.65],
            invert: false,
        }
    }
}

/// One stroke of the brush: the points the pointer went through, with the brush's own settings.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Stroke {
    /// The eraser: takes weight away instead of adding it.
    pub erase: bool,
    /// The diameter, in parts of the long side.
    pub size: f32,
    /// 0 (a hard edge) to 1 (the fall starts at the centre).
    pub softness: f32,
    /// 0 to 1: how much each dab adds.
    pub flow: f32,
    pub points: Vec<[f32; 2]>,
}

impl Default for Stroke {
    fn default() -> Self {
        // a twentieth of the long side, half soft, full flow: a brush that shows at once (our own design)
        Stroke {
            erase: false,
            size: 0.05,
            softness: 0.5,
            flow: 1.0,
            points: vec![],
        }
    }
}

/// The range of light a mask keeps: full weight from `from` to `to` of the photo's perceptual
/// brightness (the luminance raised to 1/2.2), falling to none over `smooth` outside it.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LumRange {
    pub from: f32,
    pub to: f32,
    /// 0 (hard borders) to 1.
    pub smooth: f32,
}

impl Default for LumRange {
    fn default() -> Self {
        // the whole range, with a soft fall for when its ends are moved in (our own design)
        LumRange {
            from: 0.0,
            to: 1.0,
            smooth: 0.3,
        }
    }
}

/// How far outside the range a luminance range's fall reaches at `smooth` 1, in perceptual
/// brightness (our own design).
pub const LUM_FADE: f32 = 0.3;

impl LumRange {
    /// The weight at perceptual brightness `l`.
    pub fn weight(&self, l: f32) -> f32 {
        let fade = (self.smooth * LUM_FADE).max(1e-4);
        smoothstep(self.from - fade, self.from, l) * (1.0 - smoothstep(self.to, self.to + fade, l))
    }
}

/// The colour a mask keeps: the colour clicked on the photo (linear Rec. 2020, as the develop
/// reads it) and how far from it, in OKLab, still counts.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ColourRange {
    pub colour: [f32; 3],
    /// 0 (only that colour) to 1 (a wide neighbourhood of it).
    pub tolerance: f32,
}

impl Default for ColourRange {
    fn default() -> Self {
        // a middle tolerance: the colour and its close neighbours (our own design)
        ColourRange {
            colour: [0.18; 3],
            tolerance: 0.4,
        }
    }
}

/// The distance in OKLab that a tolerance of 0 and of 1 reach (our own design, chosen by eye on
/// our test photos: the whole gamut spans about 0.4 of chroma).
pub const COLOUR_REACH: (f32, f32) = (0.02, 0.3);
/// How much a difference of OKLab lightness counts against one of colour in the distance
/// (our own design: the range follows the colour, and a darker or lighter patch of it still counts).
pub const COLOUR_LIGHTNESS: f32 = 0.5;

/// The adjustments of one mask, added to the photo's own where the mask has weight. Each
/// reads as its namesake of the panel.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Local {
    pub exposure: f32,
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub temperature: f32,
    pub tint: f32,
    pub saturation: f32,
    pub clarity: f32,
    pub texture: f32,
    pub dehaze: f32,
    pub sharpening: f32,
    pub noise: f32,
}

pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A point of the upright photo (parts) in a space where a length means the same both ways:
/// parts of the long side.
fn iso(p: [f32; 2], photo: (u32, u32)) -> [f32; 2] {
    let long = photo.0.max(photo.1) as f32;
    [p[0] * photo.0 as f32 / long, p[1] * photo.1 as f32 / long]
}

impl Shape {
    /// The weight of a gradient or an ellipse at `p` (parts of the upright photo of `photo`
    /// pixels). A brush has no formula: its weight is read from the picture [`raster`] paints,
    /// so this gives 0 for it, and for a map.
    pub fn weight(&self, p: [f32; 2], photo: (u32, u32)) -> f32 {
        let q = iso(p, photo);
        match *self {
            Shape::Linear { start, end, invert } => {
                let (a, b) = (iso(start, photo), iso(end, photo));
                let d = [b[0] - a[0], b[1] - a[1]];
                let len2 = d[0] * d[0] + d[1] * d[1];
                let t = if len2 > 1e-10 {
                    ((q[0] - a[0]) * d[0] + (q[1] - a[1]) * d[1]) / len2
                } else {
                    1.0
                };
                let w = 1.0 - smoothstep(0.0, 1.0, t);
                if invert { 1.0 - w } else { w }
            }
            Shape::Radial {
                centre,
                radius,
                angle,
                feather,
                invert,
            } => {
                let c = iso(centre, photo);
                let (s, co) = angle.to_radians().sin_cos();
                let (x, y) = (q[0] - c[0], q[1] - c[1]);
                let (u, v) = (x * co + y * s, -x * s + y * co);
                let r = (u / radius[0].max(1e-4)).hypot(v / radius[1].max(1e-4));
                let inner = (1.0 - feather).min(1.0 - 1e-3);
                let w = 1.0 - smoothstep(inner, 1.0, r);
                if invert { 1.0 - w } else { w }
            }
            Shape::Brush { .. } | Shape::Map { .. } => 0.0,
        }
    }

    /// The strokes of a kind that is painted on.
    pub fn strokes(&self) -> Option<&Vec<Stroke>> {
        match self {
            Shape::Brush { strokes } | Shape::Map { strokes, .. } => Some(strokes),
            _ => None,
        }
    }

    pub fn strokes_mut(&mut self) -> Option<&mut Vec<Stroke>> {
        match self {
            Shape::Brush { strokes } | Shape::Map { strokes, .. } => Some(strokes),
            _ => None,
        }
    }

    /// The name of the map this shape is made of, if it is of that kind.
    pub fn map(&self) -> Option<&str> {
        match self {
            Shape::Map { map, .. } => Some(map),
            _ => None,
        }
    }

    /// What the map was made to find, of a shape that is one.
    pub fn found(&self) -> Option<Found> {
        match self {
            Shape::Map { of, .. } => Some(*of),
            _ => None,
        }
    }

    /// As [`Shape::map`], when it is the map of the photo opened that way: with its points moved by the
    /// camera's lens correction, or not.
    pub fn map_of(&self, moved: bool) -> Option<&str> {
        match self {
            Shape::Map { map, corrected, .. } if *corrected == moved => Some(map),
            _ => None,
        }
    }

    pub fn inverted(&self) -> bool {
        matches!(
            self,
            Shape::Linear { invert: true, .. }
                | Shape::Radial { invert: true, .. }
                | Shape::Map { invert: true, .. }
        )
    }
}

/// The size of the picture a brush is painted on, for a photo of `photo` pixels.
pub fn raster_size(photo: (u32, u32)) -> (u32, u32) {
    let long = photo.0.max(photo.1).max(1);
    let k = (BRUSH_SIDE as f32 / long as f32).min(1.0);
    (
        ((photo.0 as f32 * k).round() as u32).max(1),
        ((photo.1 as f32 * k).round() as u32).max(1),
    )
}

/// Paints one stroke over `buf` (`w` × `h` weights, 0 to 1, row by row): dabs along the line of
/// its points, each a disc that falls off over the softness; a dab adds `flow` of what is
/// missing to full weight, or, for the eraser, takes `flow` of what is there away.
pub fn paint(buf: &mut [f32], w: u32, h: u32, stroke: &Stroke) {
    let Some(&first) = stroke.points.first() else {
        return;
    };
    let long = w.max(h) as f32;
    let radius = (stroke.size.clamp(0.002, 1.0) * long / 2.0).max(0.5);
    let step = (radius * 2.0 * DAB_SPACING).max(0.5);
    let px = |p: [f32; 2]| [p[0] * w as f32, p[1] * h as f32];
    let mut dab = |c: [f32; 2]| {
        let inner = (radius * (1.0 - stroke.softness.clamp(0.0, 1.0))).min(radius - 1e-3);
        let flow = stroke.flow.clamp(0.0, 1.0);
        let (x0, x1) = (
            ((c[0] - radius).floor().max(0.0)) as usize,
            ((c[0] + radius).ceil().min(w as f32)) as usize,
        );
        let (y0, y1) = (
            ((c[1] - radius).floor().max(0.0)) as usize,
            ((c[1] + radius).ceil().min(h as f32)) as usize,
        );
        for y in y0..y1 {
            for x in x0..x1 {
                let d = (x as f32 + 0.5 - c[0]).hypot(y as f32 + 0.5 - c[1]);
                let a = (1.0 - smoothstep(inner, radius, d)) * flow;
                let v = &mut buf[y * w as usize + x];
                *v = if stroke.erase {
                    *v * (1.0 - a)
                } else {
                    *v + (1.0 - *v) * a
                };
            }
        }
    };
    let mut at = px(first);
    dab(at);
    // `owed`: how far along the line the next dab is due
    let mut owed = step;
    for &next in &stroke.points[1..] {
        let to = px(next);
        let len = (to[0] - at[0]).hypot(to[1] - at[1]);
        let mut travelled = owed;
        while travelled <= len {
            let t = travelled / len;
            dab([at[0] + (to[0] - at[0]) * t, at[1] + (to[1] - at[1]) * t]);
            travelled += step;
        }
        owed = travelled - len;
        at = to;
    }
}

/// The weights of all `strokes`, in order, on a `w` × `h` picture.
pub fn raster(strokes: &[Stroke], w: u32, h: u32) -> Vec<f32> {
    raster_over(0.0, strokes, w, h)
}

/// As [`raster`], painted over a picture that has the weight `ground` everywhere. Every dab turns a
/// weight v into v·k + c, so the strokes over a map of weights m, whatever its size, are the mix by m of
/// the strokes over 0 and the strokes over 1.
pub fn raster_over(ground: f32, strokes: &[Stroke], w: u32, h: u32) -> Vec<f32> {
    let mut buf = vec![ground; (w * h) as usize];
    for s in strokes {
        paint(&mut buf, w, h, s);
    }
    buf
}

/// A number that names these strokes at this size, for a cache of the pictures painted from them:
/// two lists that paint the same picture have the same key.
pub fn raster_key(strokes: &[Stroke], w: u32, h: u32) -> u64 {
    let mut s = std::collections::hash_map::DefaultHasher::new();
    (w, h, strokes.len()).hash(&mut s);
    for k in strokes {
        (
            k.erase,
            k.size.to_bits(),
            k.softness.to_bits(),
            k.flow.to_bits(),
            k.points.len(),
        )
            .hash(&mut s);
        for p in &k.points {
            (p[0].to_bits(), p[1].to_bits()).hash(&mut s);
        }
    }
    s.finish()
}

/// The weight of a painted picture at `p` (parts), bilinear, as the card's sampler reads it.
pub fn sample(buf: &[f32], w: u32, h: u32, p: [f32; 2]) -> f32 {
    let (x, y) = (p[0] * w as f32 - 0.5, p[1] * h as f32 - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let at = |xx: f32, yy: f32| {
        buf[(yy.clamp(0.0, h as f32 - 1.0) as usize) * w as usize + xx.clamp(0.0, w as f32 - 1.0) as usize]
    };
    let (fx, fy) = (x - x0, y - y0);
    let top = at(x0, y0) * (1.0 - fx) + at(x0 + 1.0, y0) * fx;
    let bottom = at(x0, y0 + 1.0) * (1.0 - fx) + at(x0 + 1.0, y0 + 1.0) * fx;
    top * (1.0 - fy) + bottom * fy
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHOTO: (u32, u32) = (3000, 2000);

    #[test]
    fn a_gradient_is_full_at_the_start_and_none_at_the_end() {
        let g = Shape::Linear {
            start: [0.5, 0.3],
            end: [0.5, 0.7],
            invert: false,
        };
        let w = |y: f32| g.weight([0.2, y], PHOTO);
        assert_eq!((w(0.0), w(0.3)), (1.0, 1.0));
        assert!((w(0.5) - 0.5).abs() < 1e-6, "{}", w(0.5));
        assert_eq!((w(0.7), w(1.0)), (0.0, 0.0));
        // sideways along the line nothing changes
        assert_eq!(g.weight([0.9, 0.5], PHOTO), w(0.5));
        let Shape::Linear { start, end, .. } = g else {
            unreachable!()
        };
        let inverted = Shape::Linear {
            start,
            end,
            invert: true,
        };
        assert!((inverted.weight([0.2, 0.0], PHOTO)).abs() < 1e-6);
    }

    #[test]
    fn an_ellipse_is_round_in_pixels_and_follows_its_turn() {
        // radius 0.2 of the long side: 600 pixels on a 3000 wide photo, both ways
        let r = Shape::Radial {
            centre: [0.5, 0.5],
            radius: [0.2, 0.2],
            angle: 0.0,
            feather: 0.0,
            invert: false,
        };
        assert_eq!(r.weight([0.5, 0.5], PHOTO), 1.0);
        assert_eq!(r.weight([0.5 + 0.19, 0.5], PHOTO), 1.0, "570 pixels right");
        assert_eq!(
            r.weight([0.5, 0.5 + 0.31], PHOTO),
            0.0,
            "620 pixels down is outside"
        );
        assert_eq!(
            r.weight([0.5, 0.5 + 0.28], PHOTO),
            1.0,
            "560 pixels down is inside"
        );
        // a wide ellipse turned a quarter is tall
        let wide = Shape::Radial {
            centre: [0.5, 0.5],
            radius: [0.3, 0.1],
            angle: 0.0,
            feather: 0.0,
            invert: false,
        };
        let tall = Shape::Radial {
            centre: [0.5, 0.5],
            radius: [0.3, 0.1],
            angle: 90.0,
            feather: 0.0,
            invert: false,
        };
        let right = [0.5 + 0.25, 0.5];
        let down = [0.5, 0.5 + 0.25 * 3000.0 / 2000.0];
        assert_eq!((wide.weight(right, PHOTO), wide.weight(down, PHOTO)), (1.0, 0.0));
        assert_eq!((tall.weight(right, PHOTO), tall.weight(down, PHOTO)), (0.0, 1.0));
        // feather: the fall starts earlier
        let soft = Shape::Radial {
            centre: [0.5, 0.5],
            radius: [0.2, 0.2],
            angle: 0.0,
            feather: 1.0,
            invert: false,
        };
        let half = soft.weight([0.5 + 0.1, 0.5], PHOTO);
        assert!(half > 0.4 && half < 0.6, "{half}");
        let inverted = Shape::Radial {
            centre: [0.5, 0.5],
            radius: [0.2, 0.2],
            angle: 0.0,
            feather: 0.0,
            invert: true,
        };
        assert_eq!(inverted.weight([0.5, 0.5], PHOTO), 0.0);
        assert_eq!(inverted.weight([0.0, 0.0], PHOTO), 1.0);
    }

    #[test]
    fn the_luminance_range_keeps_its_light_and_falls_outside() {
        let r = LumRange {
            from: 0.4,
            to: 0.6,
            smooth: 0.5,
        };
        assert_eq!((r.weight(0.4), r.weight(0.5), r.weight(0.6)), (1.0, 1.0, 1.0));
        assert!(r.weight(0.65) > 0.0 && r.weight(0.65) < 1.0);
        assert_eq!((r.weight(0.0), r.weight(1.0)), (0.0, 0.0));
        // the whole range keeps everything
        let all = LumRange::default();
        assert_eq!((all.weight(0.0), all.weight(1.0)), (1.0, 1.0));
    }

    #[test]
    fn a_dab_paints_a_disc_that_falls_off_and_the_eraser_takes_it_away() {
        let (w, h) = (100, 50);
        let hard = Stroke {
            size: 0.2,
            softness: 0.0,
            points: vec![[0.5, 0.5]],
            ..Default::default()
        };
        let buf = raster(std::slice::from_ref(&hard), w, h);
        assert_eq!(sample(&buf, w, h, [0.5, 0.5]), 1.0);
        assert_eq!(sample(&buf, w, h, [0.5, 0.95]), 0.0);
        // 0.2 of the long side is 20 pixels across: 5 pixels from the centre is inside, 15 is out
        assert_eq!(sample(&buf, w, h, [0.55, 0.5]), 1.0);
        assert_eq!(sample(&buf, w, h, [0.65, 0.5]), 0.0);
        let soft = Stroke {
            softness: 1.0,
            ..hard.clone()
        };
        let b = raster(&[soft], w, h);
        let v = b[25 * w as usize + 55];
        assert!(v > 0.0 && v < 1.0, "{v}");
        // half the flow, half the weight
        let half = raster(
            &[Stroke {
                flow: 0.5,
                ..hard.clone()
            }],
            w,
            h,
        );
        assert!((half[25 * w as usize + 50] - 0.5).abs() < 1e-6);
        // the eraser over it
        let rubbed = raster(&[hard.clone(), Stroke { erase: true, ..hard }], w, h);
        assert_eq!(rubbed[25 * w as usize + 50], 0.0);
    }

    #[test]
    fn a_stroke_paints_the_line_between_its_points_and_a_second_one_adds_to_it() {
        let (w, h) = (200, 100);
        let line = Stroke {
            size: 0.05,
            softness: 0.0,
            points: vec![[0.1, 0.5], [0.9, 0.5]],
            ..Default::default()
        };
        let buf = raster(std::slice::from_ref(&line), w, h);
        for x in [0.1, 0.3, 0.5, 0.7, 0.9] {
            assert_eq!(sample(&buf, w, h, [x, 0.5]), 1.0, "at {x}");
        }
        assert_eq!(sample(&buf, w, h, [0.5, 0.8]), 0.0);
        assert_eq!(sample(&buf, w, h, [0.97, 0.5]), 0.0);
        let down = Stroke {
            points: vec![[0.5, 0.2], [0.5, 0.8]],
            ..line.clone()
        };
        let both = raster(&[line, down], w, h);
        assert_eq!(
            (sample(&both, w, h, [0.5, 0.25]), sample(&both, w, h, [0.2, 0.5])),
            (1.0, 1.0)
        );
    }

    #[test]
    fn a_mask_pasted_on_a_photo_of_another_size_lands_on_the_same_relative_place() {
        let g = Shape::Linear {
            start: [0.2, 0.3],
            end: [0.6, 0.7],
            invert: false,
        };
        let r = Shape::Radial {
            centre: [0.4, 0.5],
            radius: [0.2, 0.1],
            angle: 20.0,
            feather: 0.4,
            invert: false,
        };
        for shape in [g, r] {
            for p in [[0.1, 0.1], [0.4, 0.5], [0.55, 0.6], [0.9, 0.8]] {
                // the same shape of photo at half the pixels
                assert!(
                    (shape.weight(p, (3000, 2000)) - shape.weight(p, (1500, 1000))).abs() < 1e-5,
                    "{shape:?} at {p:?}"
                );
            }
        }
        // a brush stroke: the picture painted at two sizes agrees at the same relative points
        let stroke = Stroke {
            size: 0.2,
            softness: 0.5,
            points: vec![[0.2, 0.5], [0.8, 0.5]],
            ..Default::default()
        };
        let (big, small) = (
            raster(std::slice::from_ref(&stroke), 400, 200),
            raster(&[stroke], 200, 100),
        );
        for p in [[0.3, 0.5], [0.5, 0.45], [0.7, 0.5], [0.5, 0.8]] {
            assert!(
                (sample(&big, 400, 200, p) - sample(&small, 200, 100, p)).abs() < 0.08,
                "at {p:?}"
            );
        }
    }

    #[test]
    fn strokes_over_a_map_are_the_mix_of_the_strokes_over_nothing_and_over_all() {
        let (w, h) = (60, 40);
        let map: Vec<f32> = (0..w * h).map(|i| (i % w) as f32 / w as f32).collect();
        let strokes = [
            Stroke {
                size: 0.4,
                flow: 0.7,
                points: vec![[0.2, 0.5], [0.8, 0.5]],
                ..Default::default()
            },
            Stroke {
                erase: true,
                size: 0.3,
                flow: 0.6,
                points: vec![[0.5, 0.2], [0.5, 0.8]],
                ..Default::default()
            },
        ];
        let mut painted = map.clone();
        for s in &strokes {
            paint(&mut painted, w, h, s);
        }
        let (none, all) = (raster_over(0.0, &strokes, w, h), raster_over(1.0, &strokes, w, h));
        for i in 0..map.len() {
            let mixed = none[i] + map[i] * (all[i] - none[i]);
            assert!(
                (mixed - painted[i]).abs() < 1e-5,
                "{i}: {mixed} against {}",
                painted[i]
            );
        }
        assert!(
            painted.iter().zip(&map).any(|(a, b)| (a - b).abs() > 0.3),
            "the strokes did something"
        );
    }

    #[test]
    fn a_map_is_saved_by_its_name_with_its_strokes() {
        for (of, said) in [
            (Found::Sky, "of = \"sky\""),
            (Found::Person, "of = \"person\""),
            (Found::Subject, "of = \"subject\""),
        ] {
            let m = Mask {
                name: "Achada".into(),
                shape: Shape::Map {
                    of,
                    map: "0123456789abcdef".into(),
                    corrected: false,
                    invert: true,
                    strokes: vec![Stroke {
                        erase: true,
                        points: vec![[0.5, 0.5]],
                        ..Default::default()
                    }],
                },
                ..Default::default()
            };
            let text = toml::to_string(&m).unwrap();
            assert!(
                text.contains("kind = \"map\"") && text.contains(said) && text.contains("0123456789abcdef"),
                "{text}"
            );
            assert_eq!(toml::from_str::<Mask>(&text).unwrap(), m);
        }
    }

    #[test]
    fn strokes_have_a_key_that_changes_with_each_part_of_them() {
        let s = Stroke {
            points: vec![[0.1, 0.2], [0.3, 0.4]],
            ..Default::default()
        };
        let k = raster_key(std::slice::from_ref(&s), 100, 50);
        assert_eq!(k, raster_key(std::slice::from_ref(&s.clone()), 100, 50));
        for other in [
            Stroke {
                erase: true,
                ..s.clone()
            },
            Stroke {
                size: 0.06,
                ..s.clone()
            },
            Stroke {
                softness: 0.1,
                ..s.clone()
            },
            Stroke {
                flow: 0.9,
                ..s.clone()
            },
            Stroke {
                points: vec![[0.1, 0.2], [0.3, 0.41]],
                ..s.clone()
            },
        ] {
            assert_ne!(k, raster_key(&[other], 100, 50));
        }
        assert_ne!(k, raster_key(&[s], 100, 51));
    }

    #[test]
    fn the_picture_a_brush_paints_on_never_exceeds_the_photo_or_the_side() {
        assert_eq!(raster_size((6000, 4000)), (2048, 1365));
        assert_eq!(raster_size((1000, 500)), (1000, 500));
        assert_eq!(raster_size((1, 1)), (1, 1));
    }

    #[test]
    fn a_mask_is_saved_by_kind_and_a_file_without_masks_reads_as_none() {
        let m = Mask {
            name: "Radial 1".into(),
            shape: Shape::Radial {
                centre: [0.4, 0.5],
                radius: [0.2, 0.1],
                angle: 10.0,
                feather: 0.3,
                invert: true,
            },
            luminance: Some(LumRange {
                from: 0.2,
                to: 0.8,
                smooth: 0.1,
            }),
            colour: Some(ColourRange {
                colour: [0.2, 0.1, 0.05],
                tolerance: 0.5,
            }),
            adjust: Local {
                exposure: 1.0,
                clarity: -0.3,
                ..Default::default()
            },
            ..Default::default()
        };
        let text = toml::to_string(&m).unwrap();
        assert!(text.contains(r#"kind = "radial""#), "{text}");
        assert_eq!(toml::from_str::<Mask>(&text).unwrap(), m);
        let brush = Mask {
            shape: Shape::Brush {
                strokes: vec![Stroke {
                    points: vec![[0.5, 0.5]],
                    ..Default::default()
                }],
            },
            ..Default::default()
        };
        let back: Mask = toml::from_str(&toml::to_string(&brush).unwrap()).unwrap();
        assert_eq!(back, brush);
        // fields that were left out take their defaults
        let bare: Mask =
            toml::from_str("[shape]\nkind = \"radial\"\ncentre = [0.5, 0.5]\nradius = [0.1, 0.1]\n").unwrap();
        assert!(bare.visible && bare.luminance.is_none());
        assert!(matches!(bare.shape, Shape::Radial { feather, invert: false, .. } if feather == 0.5));
    }
}
