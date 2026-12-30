//! Where each pixel of the developed picture comes from: the crop, the perspective, the
//! straighten angle, the lens distortion, the quarter turns and the mirror, all as one
//! transformation. The develop shader (`develop.wgsl`, function `source_of`) does the same
//! sums on the graphics card, one sample per pixel; this is the same arithmetic in plain Rust,
//! for the code that has to place points (the line detection, the crop frame, the masks).
//!
//! Points are in parts of a picture, 0 to 1 each way, y down. The *output* is the cropped
//! picture; the *source* is the upright photo (the EXIF orientation already applied, which is
//! not an edit and stays outside this transformation).
//!
//! From output to source, in order: the crop rectangle picks a point of the canvas; the
//! perspective (a homography) and the straighten angle place it on the canvas the photo was on;
//! the lens distortion bends it to where the lens put it; the mirror and the quarter turns find
//! the pixel of the upright photo.

use crate::Crop;

/// The strongest perspective a bar can ask for: the homography's denominator is
/// `1 + k * position`, with `k` at most this and the position at most 1 (our own design: a top
/// edge 1.5 times as wide as the bottom at the extreme, and the denominator stays above 0.29).
const PERSPECTIVE_K: f32 = 0.5;
/// The strongest aspect change: the picture is stretched by up to 2^0.5 on one axis and
/// squeezed by the same on the other (our own design).
const ASPECT_OCTAVES: f32 = 0.5;
/// The first coefficient of the radial distortion at the bar's end (our own design: a corner
/// moves by 30% of its distance from the centre).
const DISTORTION_K: f32 = 0.3;

/// The numbers the shader reads, derived once per develop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    /// The canvas (the upright photo after the quarter turns), in pixels.
    pub canvas: (f32, f32),
    /// The crop, in parts of the canvas.
    pub rect: [f32; 4],
    /// The straighten angle, radians, positive clockwise.
    pub angle: f32,
    pub turns: u8,
    pub mirror: bool,
    /// `x` scale, `y` scale, and the homography's denominator terms for x and y.
    pub persp: [f32; 4],
    /// The radial distortion's coefficient.
    pub k1: f32,
}

impl Geometry {
    /// The geometry of a crop on an upright photo of `w` × `h` pixels, with the lens
    /// `distortion` (-1 to 1).
    pub fn new(crop: &Crop, distortion: f32, w: u32, h: u32) -> Geometry {
        let stretch = (crop.aspect * ASPECT_OCTAVES).exp2();
        let scale = crop.scale.clamp(0.5, 1.5);
        Geometry {
            canvas: crop.canvas(w, h),
            rect: crop.rect,
            angle: crop.angle.to_radians(),
            turns: crop.turns % 4,
            mirror: crop.mirror,
            persp: [
                1.0 / (stretch * scale),
                stretch / scale,
                crop.horizontal * PERSPECTIVE_K,
                crop.vertical * PERSPECTIVE_K,
            ],
            k1: distortion * DISTORTION_K,
        }
    }

    /// The radius the canvas is measured by: half its diagonal.
    pub fn radius(&self) -> f32 {
        0.5 * self.canvas.0.hypot(self.canvas.1)
    }

    /// The point of the upright photo that shows at `p` of the output.
    pub fn to_source(&self, p: [f32; 2]) -> [f32; 2] {
        let (cw, ch) = self.canvas;
        let r = self.radius();
        // centred canvas pixels, then in units of the radius
        let u = ((self.rect[0] + p[0] * self.rect[2]) * cw - cw / 2.0) / r;
        let v = ((self.rect[1] + p[1] * self.rect[3]) * ch - ch / 2.0) / r;
        let [ax, ay, kh, kv] = self.persp;
        let w = kh * u + kv * v + 1.0;
        let (u, v) = (ax * u / w, ay * v / w);
        let (s, c) = (-self.angle).sin_cos();
        let (u, v) = (u * c - v * s, u * s + v * c);
        let r2 = u * u + v * v;
        // past the radius where the bend turns back (1 + 3 k r² reaches 0) the lens has nothing to
        // sample: the pixel is outside the photo, not the photo folded over itself
        if 1.0 + 3.0 * self.k1 * r2 <= 0.0 {
            return [-2.0, -2.0];
        }
        // Divided by 1 + k when k > 0, so the corner of the photo stays the corner: no empty corners to crop away.
        let f = (1.0 + self.k1 * r2) / (1.0 + self.k1.max(0.0));
        let (u, v) = (u * f, v * f);
        unturn(
            [(u * r + cw / 2.0) / cw, (v * r + ch / 2.0) / ch],
            self.turns,
            self.mirror,
        )
    }

    /// Where the point `p` of the upright photo shows in the output: the inverse of
    /// [`Geometry::to_source`] (the lens distortion is undone by a few steps of Newton's
    /// method). Points the output does not show come out below 0 or above 1.
    pub fn to_output(&self, p: [f32; 2]) -> [f32; 2] {
        let (cw, ch) = self.canvas;
        let r = self.radius();
        let q = turn(p, self.turns, self.mirror);
        let (u, v) = ((q[0] * cw - cw / 2.0) / r, (q[1] * ch - ch / 2.0) / r);
        // undo the distortion: find the radius `a` with a (1 + k a²) = rd (1 + k when k > 0)
        let rd = u.hypot(v) * (1.0 + self.k1.max(0.0));
        let mut a = rd;
        // Newton's method from the radius itself: a few steps give float precision for any bend the bar allows (our own design: 8)
        for _ in 0..8 {
            let g = a * (1.0 + self.k1 * a * a) - rd;
            let d = 1.0 + 3.0 * self.k1 * a * a;
            a -= g / if d.abs() < 1e-3 { 1e-3f32.copysign(d) } else { d };
        }
        // the point moves from radius `rd / (1 + k)` (when k > 0) to radius `a`
        let k = if rd > 1e-9 {
            a * (1.0 + self.k1.max(0.0)) / rd
        } else {
            1.0
        };
        let (u, v) = (u * k, v * k);
        let (s, c) = self.angle.sin_cos();
        let (u, v) = (u * c - v * s, u * s + v * c);
        let [ax, ay, kh, kv] = self.persp;
        let (u2, v2) = (u / ax, v / ay);
        let w = 1.0 / (1.0 - kh * u2 - kv * v2);
        let (u, v) = (u2 * w, v2 * w);
        [
            ((u * r + cw / 2.0) / cw - self.rect[0]) / self.rect[2],
            ((v * r + ch / 2.0) / ch - self.rect[1]) / self.rect[3],
        ]
    }

    /// True when `p` of the source is inside the photo.
    pub fn inside_photo(p: [f32; 2], eps: f32) -> bool {
        p.iter().all(|&c| c >= -eps && c <= 1.0 + eps)
    }
}

/// From a point of the canvas back to the upright photo: undo the mirror, then the quarter
/// turns (each one clockwise).
fn unturn(mut q: [f32; 2], turns: u8, mirror: bool) -> [f32; 2] {
    if mirror {
        q[0] = 1.0 - q[0];
    }
    match turns % 4 {
        1 => [q[1], 1.0 - q[0]],
        2 => [1.0 - q[0], 1.0 - q[1]],
        3 => [1.0 - q[1], q[0]],
        _ => q,
    }
}

/// From the upright photo to the canvas: the inverse of [`unturn`].
fn turn(p: [f32; 2], turns: u8, mirror: bool) -> [f32; 2] {
    let mut q = match turns % 4 {
        1 => [1.0 - p[1], p[0]],
        2 => [1.0 - p[0], 1.0 - p[1]],
        3 => [p[1], 1.0 - p[0]],
        _ => p,
    };
    if mirror {
        q[0] = 1.0 - q[0];
    }
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bent() -> Geometry {
        let crop = Crop {
            rect: [0.1, 0.05, 0.8, 0.9],
            angle: 4.0,
            turns: 1,
            mirror: true,
            vertical: 0.3,
            horizontal: -0.2,
            scale: 1.2,
            aspect: 0.25,
            ..Default::default()
        };
        Geometry::new(&crop, -0.4, 600, 400)
    }

    #[test]
    fn nothing_asked_is_the_identity() {
        let g = Geometry::new(&Crop::default(), 0.0, 600, 400);
        for p in [[0.0, 0.0], [0.3, 0.8], [1.0, 1.0]] {
            let q = g.to_source(p);
            assert!(
                (q[0] - p[0]).abs() < 1e-6 && (q[1] - p[1]).abs() < 1e-6,
                "{p:?} {q:?}"
            );
        }
    }

    #[test]
    fn the_turns_and_the_mirror_put_the_corners_where_the_shader_did() {
        let g = Geometry::new(
            &Crop {
                turns: 1,
                ..Default::default()
            },
            0.0,
            600,
            400,
        );
        // one quarter turn clockwise: the photo's top left corner is now at the top right
        let q = g.to_source([1.0, 0.0]);
        assert!(q[0].abs() < 1e-6 && q[1].abs() < 1e-6, "{q:?}");
        let g = Geometry::new(
            &Crop {
                mirror: true,
                ..Default::default()
            },
            0.0,
            600,
            400,
        );
        assert!((g.to_source([0.0, 0.5])[0] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn there_and_back_gives_the_same_point() {
        let g = bent();
        for i in 0..=10 {
            for j in 0..=10 {
                let p = [i as f32 / 10.0, j as f32 / 10.0];
                let back = g.to_output(g.to_source(p));
                assert!(
                    (back[0] - p[0]).abs() < 2e-4 && (back[1] - p[1]).abs() < 2e-4,
                    "{p:?} {back:?}"
                );
            }
        }
    }

    #[test]
    fn there_and_back_holds_for_both_signs_of_the_distortion() {
        for distortion in [-1.0, -0.4, 0.2, 1.0] {
            for turns in 0..4 {
                let g = Geometry::new(
                    &Crop {
                        turns,
                        mirror: turns % 2 == 1,
                        angle: 4.0,
                        ..Default::default()
                    },
                    distortion,
                    3000,
                    2000,
                );
                for p in [[0.3, 0.4], [0.5, 0.5], [0.8, 0.7], [0.05, 0.9]] {
                    let at = g.to_source(p);
                    if !Geometry::inside_photo(at, 0.0) {
                        continue;
                    }
                    let back = g.to_output(at);
                    assert!(
                        (back[0] - p[0]).abs() < 2e-4 && (back[1] - p[1]).abs() < 2e-4,
                        "distortion {distortion}, turns {turns}: {p:?} {back:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_bar_at_its_end_keeps_the_picture_in_one_piece() {
        // the homography's denominator never reaches zero, whatever the bars ask for
        for (v, h) in [(1.0, 1.0), (-1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)] {
            let g = Geometry::new(
                &Crop {
                    vertical: v,
                    horizontal: h,
                    ..Default::default()
                },
                0.0,
                500,
                500,
            );
            let [_, _, kh, kv] = g.persp;
            let worst = 1.0 - (kh.abs() + kv.abs()) * 0.5f32.sqrt();
            assert!(worst > 0.25, "{worst}");
        }
    }

    #[test]
    fn a_barrel_correction_samples_nearer_the_centre_than_the_picture_asks() {
        let g = Geometry::new(&Crop::default(), -1.0, 600, 400);
        let q = g.to_source([1.0, 1.0]);
        assert!(q[0] < 1.0 && q[1] < 1.0 && q[0] > 0.5, "{q:?}");
        // a pincushion correction leaves the corner at the corner, so no empty corner is left to crop away
        let g = Geometry::new(&Crop::default(), 1.0, 600, 400);
        let p = g.to_source([1.0, 1.0]);
        assert!((p[0] - 1.0).abs() < 1e-5 && (p[1] - 1.0).abs() < 1e-5, "{p:?}");
        let m = g.to_source([0.5, 0.0]);
        assert!(
            m[1] > 0.0 && m[1] < 0.2,
            "the middle of an edge is drawn in: {m:?}"
        );
    }

    #[test]
    fn a_strong_barrel_correction_does_not_fold_the_picture_over_itself() {
        // zoomed out far enough, the bend turns back: those pixels are outside, not a mirrored photo
        let g = Geometry::new(
            &Crop {
                scale: 0.6,
                ..Default::default()
            },
            -0.5,
            600,
            400,
        );
        let q = g.to_source([1.0, 1.0]);
        assert!(!Geometry::inside_photo(q, 0.0), "{q:?}");
        let near = g.to_source([0.5, 0.5]);
        assert!(Geometry::inside_photo(near, 0.0));
    }
}
