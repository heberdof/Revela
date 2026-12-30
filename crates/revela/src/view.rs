//! The zoom: which part of the cropped picture the photo area shows. Pure arithmetic, so it
//! is tested without a window. Sizes are in device pixels for the area and in photo pixels for
//! the picture; the scale is device pixels for each photo pixel (1.0 is "100%").

/// The most the picture is enlarged: 8 device pixels for each photo pixel (our own design).
pub const MAX_SCALE: f32 = 8.0;
/// One step of Ctrl+Plus and Ctrl+Minus, and of one notch of the wheel with Ctrl: a factor of
/// the square root of two, two steps to double (our own design).
pub const STEP: f32 = std::f32::consts::SQRT_2;

/// A zoomed-in view: the point of the cropped picture (in its pixels) at the middle of the area.
/// "Fit" is not a `Zoom`: it is the absence of one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zoom {
    pub scale: f32,
    pub centre: (f32, f32),
}

/// What the area shows: the part of the cropped picture (x, y, width, height, in parts of it)
/// and the size of the developed pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Visible {
    pub rect: [f32; 4],
    pub size: (u32, u32),
}

/// The scale that fits the picture in the area; a picture smaller than the area is not enlarged.
pub fn fit_scale(photo: (f32, f32), area: (f32, f32)) -> f32 {
    (area.0 / photo.0).min(area.1 / photo.1).min(1.0)
}

/// `scale` kept between fit and the most; `None` when it comes to fit (nothing to pan).
fn limited(scale: f32, photo: (f32, f32), area: (f32, f32)) -> Option<f32> {
    let fit = fit_scale(photo, area);
    (scale > fit * 1.001).then(|| scale.min(MAX_SCALE.max(fit)))
}

/// One axis: the middle of the view kept so the picture does not leave the area; a picture
/// smaller than the area is centred.
fn keep_in(centre: f32, photo: f32, area: f32, scale: f32) -> f32 {
    let half = area / (2.0 * scale);
    if photo <= 2.0 * half {
        photo / 2.0
    } else {
        centre.clamp(half, photo - half)
    }
}

/// The view at `scale` with `centre`, held inside the picture; `None` at fit.
pub fn zoom(scale: f32, centre: (f32, f32), photo: (f32, f32), area: (f32, f32)) -> Option<Zoom> {
    let scale = limited(scale, photo, area)?;
    Some(Zoom {
        scale,
        centre: (
            keep_in(centre.0, photo.0, area.0, scale),
            keep_in(centre.1, photo.1, area.1, scale),
        ),
    })
}

/// Zooms to `scale` keeping the photo's point under `cursor` (in the area, from its top left)
/// where it is. `now` is the current view, `None` for fit.
pub fn zoom_at(
    now: Option<Zoom>,
    scale: f32,
    cursor: (f32, f32),
    photo: (f32, f32),
    area: (f32, f32),
) -> Option<Zoom> {
    let (s0, c0) = match now {
        Some(z) => (z.scale, z.centre),
        None => (fit_scale(photo, area), (photo.0 / 2.0, photo.1 / 2.0)),
    };
    let from_middle = (cursor.0 - area.0 / 2.0, cursor.1 - area.1 / 2.0);
    let point = (c0.0 + from_middle.0 / s0, c0.1 + from_middle.1 / s0);
    let s = limited(scale, photo, area)?;
    zoom(
        s,
        (point.0 - from_middle.0 / s, point.1 - from_middle.1 / s),
        photo,
        area,
    )
}

/// The part to develop. Its left and top edges fall on whole device pixels, so at 100% every
/// output pixel is one photo pixel, not a blend of two.
pub fn visible(now: Option<Zoom>, photo: (f32, f32), area: (f32, f32)) -> Visible {
    let (scale, centre) = match now {
        Some(z) => (z.scale, z.centre),
        None => (fit_scale(photo, area), (photo.0 / 2.0, photo.1 / 2.0)),
    };
    let axis = |centre: f32, photo: f32, area: f32| {
        let out = (photo * scale).min(area).round().max(1.0);
        let start = (centre - out / (2.0 * scale)).clamp(0.0, (photo - out / scale).max(0.0));
        let start = ((start * scale).round() / scale).clamp(0.0, (photo - out / scale).max(0.0));
        (start / photo, out / scale / photo, out as u32)
    };
    let (x, w, ow) = axis(centre.0, photo.0, area.0);
    let (y, h, oh) = axis(centre.1, photo.1, area.1);
    Visible {
        rect: [x, y, w, h],
        size: (ow, oh),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHOTO: (f32, f32) = (6000.0, 4000.0);
    const AREA: (f32, f32) = (1200.0, 800.0);

    #[test]
    fn fit_shrinks_to_the_area_and_never_enlarges() {
        assert_eq!(fit_scale(PHOTO, AREA), 0.2);
        assert_eq!(fit_scale((300.0, 200.0), AREA), 1.0);
        let v = visible(None, PHOTO, AREA);
        assert_eq!((v.rect, v.size), ([0.0, 0.0, 1.0, 1.0], (1200, 800)));
    }

    #[test]
    fn zooming_keeps_the_point_under_the_cursor() {
        let cursor = (900.0, 300.0);
        let before = |z: Option<Zoom>| {
            let (s, c) = z.map_or((0.2, (3000.0, 2000.0)), |z| (z.scale, z.centre));
            (c.0 + (cursor.0 - 600.0) / s, c.1 + (cursor.1 - 400.0) / s)
        };
        let p0 = before(None);
        let z = zoom_at(None, 1.0, cursor, PHOTO, AREA);
        let p1 = before(z);
        assert!(
            (p0.0 - p1.0).abs() < 0.01 && (p0.1 - p1.1).abs() < 0.01,
            "{p0:?} {p1:?}"
        );
        // Zooming on from there keeps it too.
        let z2 = zoom_at(z, 2.0, cursor, PHOTO, AREA);
        let p2 = before(z2);
        assert!((p0.0 - p2.0).abs() < 0.01 && (p0.1 - p2.1).abs() < 0.01);
    }

    #[test]
    fn the_picture_does_not_leave_the_area() {
        // A corner of the photo at the cursor: the view stops at the picture's edge.
        let z = zoom_at(None, 1.0, (0.0, 0.0), PHOTO, AREA).unwrap();
        assert_eq!(z.centre, (600.0, 400.0));
        let far = zoom(1.0, (9999.0, -5.0), PHOTO, AREA).unwrap();
        assert_eq!(far.centre, (5400.0, 400.0));
        let v = visible(Some(far), PHOTO, AREA);
        assert!((v.rect[0] + v.rect[2] - 1.0).abs() < 1e-6 && v.rect[1] == 0.0);
    }

    #[test]
    fn a_picture_smaller_than_the_area_is_centred_whole() {
        let z = zoom(1.0, (10.0, 10.0), (600.0, 4000.0), AREA).unwrap();
        assert_eq!(z.centre.0, 300.0);
        let v = visible(Some(z), (600.0, 4000.0), AREA);
        assert_eq!((v.rect[0], v.rect[2], v.size.0), (0.0, 1.0, 600));
        assert_eq!(v.size.1, 800);
    }

    #[test]
    fn zooming_out_to_fit_ends_the_zoom() {
        assert_eq!(
            zoom_at(
                zoom_at(None, 1.0, (0.0, 0.0), PHOTO, AREA),
                0.2,
                (0.0, 0.0),
                PHOTO,
                AREA
            ),
            None
        );
        assert_eq!(zoom(8.0 * 4.0, (0.0, 0.0), PHOTO, AREA).unwrap().scale, MAX_SCALE);
    }

    #[test]
    fn at_full_size_each_output_pixel_is_one_photo_pixel() {
        let z = zoom(1.0, (1234.4, 777.7), PHOTO, AREA);
        let v = visible(z, PHOTO, AREA);
        assert_eq!(v.size, (1200, 800));
        let (x0, y0) = (v.rect[0] * PHOTO.0, v.rect[1] * PHOTO.1);
        assert!(
            (x0 - x0.round()).abs() < 0.01 && (y0 - y0.round()).abs() < 0.01,
            "{x0} {y0}"
        );
        assert!((v.rect[2] * PHOTO.0 - 1200.0).abs() < 0.01);
    }
}
