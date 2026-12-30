//! Crop, straighten, perspective, quarter turns and mirror. The canvas is the upright photo after the
//! quarter turns and the mirror; the straighten angle turns the photo on that canvas, and the
//! crop is a rectangle of the canvas (0 to 1 each way). The perspective is a homography on the
//! straightened canvas (see `geometry`).

use crate::geometry::Geometry;

/// What the person did to the photo's frame. The default leaves the photo whole.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Crop {
    /// x, y, width, height, in parts of the canvas.
    pub rect: [f32; 4],
    /// Straighten, in degrees: positive turns the picture clockwise.
    pub angle: f32,
    /// Quarter turns clockwise, 0 to 3.
    pub turns: u8,
    /// Mirrored left to right (after the turns).
    pub mirror: bool,
    /// Perspective, -1 to 1: positive pulls the top of the picture in and pushes the bottom out.
    pub vertical: f32,
    /// Perspective, -1 to 1: positive pulls the left side in and pushes the right side out.
    pub horizontal: f32,
    /// Scale of the picture inside the frame, 0.5 to 1.5; 1 leaves it as it is.
    pub scale: f32,
    /// -1 to 1: stretches the picture across and squeezes it down (positive), or the other way
    /// round, at the same area.
    pub aspect: f32,
    /// The lines drawn on the photo for the Guided perspective: x0, y0, x1, y1 in parts of the
    /// upright photo, so they stay on the same detail whatever else changes. The first
    /// `guide_count` count.
    pub guides: [[f32; 4]; GUIDES],
    pub guide_count: u8,
}

/// The most lines the Guided perspective takes.
pub const GUIDES: usize = 4;

impl Default for Crop {
    fn default() -> Self {
        Crop {
            rect: [0.0, 0.0, 1.0, 1.0],
            angle: 0.0,
            turns: 0,
            mirror: false,
            vertical: 0.0,
            horizontal: 0.0,
            scale: 1.0,
            aspect: 0.0,
            guides: [[0.0; 4]; GUIDES],
            guide_count: 0,
        }
    }
}

impl Crop {
    pub fn is_identity(&self) -> bool {
        *self == Crop::default()
    }

    /// The canvas in pixels, from the upright photo's size.
    pub fn canvas(&self, w: u32, h: u32) -> (f32, f32) {
        if self.turns % 2 == 1 {
            (h as f32, w as f32)
        } else {
            (w as f32, h as f32)
        }
    }

    /// The cropped picture's size in pixels, before any shrinking to a screen.
    pub fn size(&self, w: u32, h: u32) -> (f32, f32) {
        let (cw, ch) = self.canvas(w, h);
        (self.rect[2] * cw, self.rect[3] * ch)
    }

    /// True when the crop shows only the photo: every point along its border comes from inside
    /// the photo once the picture is straightened, put in perspective and (with the lens
    /// `distortion`) un-bent. The border is walked, not only the corners, because the
    /// perspective and the distortion curve the photo's edge.
    pub fn inside(&self, w: u32, h: u32, distortion: f32) -> bool {
        let g = Geometry::new(self, distortion, w, h);
        // A hundredth of a pixel, for rounding only: any more and a large photo shows an empty corner.
        let (cw, ch) = g.canvas;
        let eps = 0.01 / cw.max(ch);
        // shortcut: 16 points a side; a lens bend can hide between two of them, add points if a thin empty sliver ever shows
        const STEPS: u32 = 16;
        (0..=STEPS).all(|i| {
            let t = i as f32 / STEPS as f32;
            [[t, 0.0], [t, 1.0], [0.0, t], [1.0, t]]
                .into_iter()
                .all(|p| Geometry::inside_photo(g.to_source(p), eps))
        })
    }

    /// Shrinks the crop around its centre, keeping its shape, until it shows only the photo.
    pub fn fit_inside(&mut self, w: u32, h: u32, distortion: f32) {
        let [x, y, rw, rh] = self.rect;
        let (mx, my) = (x + rw / 2.0, y + rh / 2.0);
        let at = |k: f32| [mx - rw * k / 2.0, my - rh * k / 2.0, rw * k, rh * k];
        if self.inside(w, h, distortion) {
            return;
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        for _ in 0..30 {
            let k = (lo + hi) / 2.0;
            let mut t = *self;
            t.rect = at(k);
            if t.inside(w, h, distortion) {
                lo = k
            } else {
                hi = k
            }
        }
        self.rect = at(lo);
    }

    /// The largest crop of this shape (width over height, in pixels) that fits, centred where
    /// the crop is now. `None` keeps the photo's own shape.
    pub fn set_ratio(&mut self, ratio: Option<f32>, w: u32, h: u32, distortion: f32) {
        let (cw, ch) = self.canvas(w, h);
        let ratio = ratio.unwrap_or(cw / ch);
        // Largest of that shape on the canvas, then shrunk to fit the straightened photo.
        let (pw, ph) = if cw / ch > ratio {
            (ch * ratio, ch)
        } else {
            (cw, cw / ratio)
        };
        // Rounding can make the photo's own shape a hair wider than the photo.
        let (rw, rh) = ((pw / cw).min(1.0), (ph / ch).min(1.0));
        let [x, y, ow, oh] = self.rect;
        let (mx, my) = (
            (x + ow / 2.0).max(rw / 2.0).min(1.0 - rw / 2.0),
            (y + oh / 2.0).max(rh / 2.0).min(1.0 - rh / 2.0),
        );
        self.rect = [mx - rw / 2.0, my - rh / 2.0, rw, rh];
        self.fit_inside(w, h, distortion);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_the_whole_photo_and_turns_swap_the_canvas() {
        let c = Crop::default();
        assert!(c.is_identity() && c.inside(400, 300, 0.0));
        assert_eq!(c.size(400, 300), (400.0, 300.0));
        let t = Crop {
            turns: 1,
            ..Default::default()
        };
        assert_eq!(t.canvas(400, 300), (300.0, 400.0));
    }

    #[test]
    fn straightening_shrinks_the_crop_until_it_shows_only_the_photo() {
        let mut c = Crop {
            angle: 5.0,
            ..Default::default()
        };
        assert!(
            !c.inside(600, 400, 0.0),
            "the whole canvas shows corners outside the turned photo"
        );
        c.fit_inside(600, 400, 0.0);
        assert!(c.inside(600, 400, 0.0));
        let [_, _, w, h] = c.rect;
        assert!(
            (w - h).abs() < 1e-4,
            "same shape as before (both parts shrink alike)"
        );
        assert!(w > 0.8 && w < 1.0, "{w}");
        // On a large photo the corners land on the edge, not past it.
        let mut big = Crop {
            angle: 8.0,
            ..Default::default()
        };
        big.fit_inside(3072, 4096, 0.0);
        let [sx, sy] = Geometry::new(&big, 0.0, 3072, 4096).to_source([0.0, 0.0]);
        assert!(sx > -1e-5 && sy > -1e-5, "{sx} {sy}");
    }

    #[test]
    fn a_zoomed_out_barrel_correction_shrinks_the_crop_to_what_the_lens_shows() {
        let mut c = Crop {
            scale: 0.6,
            ..Default::default()
        };
        assert!(!c.inside(600, 400, -0.5));
        c.fit_inside(600, 400, -0.5);
        assert!(c.inside(600, 400, -0.5) && c.rect[2] < 0.9, "{:?}", c.rect);
    }

    #[test]
    fn a_ratio_gives_that_shape_in_pixels() {
        let mut c = Crop::default();
        c.set_ratio(Some(1.0), 600, 400, 0.0);
        let (w, h) = c.size(600, 400);
        assert!((w - h).abs() < 0.5 && (h - 400.0).abs() < 0.5, "{w} {h}");
        c.angle = 10.0;
        c.set_ratio(Some(16.0 / 9.0), 600, 400, 0.0);
        let (w, h) = c.size(600, 400);
        assert!((w / h - 16.0 / 9.0).abs() < 1e-3 && c.inside(600, 400, 0.0));
    }

    #[test]
    fn the_photos_own_shape_never_comes_out_wider_than_the_photo() {
        for (w, h) in [
            (2984, 3984),
            (3984, 2984),
            (3072, 4096),
            (1435, 2560),
            (2268, 4032),
        ] {
            for angle in [0.0, -5.71, 5.71, 12.0] {
                let mut c = Crop {
                    angle,
                    ..Default::default()
                };
                let (cw, ch) = c.canvas(w, h);
                c.set_ratio(Some(cw / ch), w, h, 0.0);
                assert!(
                    c.rect[2] <= 1.0 && c.rect[3] <= 1.0 && c.inside(w, h, 0.0),
                    "{w}x{h} {angle}: {:?}",
                    c.rect
                );
            }
        }
    }
}
