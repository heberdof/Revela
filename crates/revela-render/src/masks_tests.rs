//! The masks on the graphics card against the same sums in plain Rust (revela-ajustes), and the
//! behaviour a person sees: a local adjustment only where the mask has weight.

use super::*;
use revela_ajustes::{ColourRange, Crop, Found, Geometry, Local, LumRange, Map, Mask, Shape, Stroke};

const W: u32 = 60;
const H: u32 = 40;
/// How far the card's 8-bit answer may be from the expected one, in codes (the card rounds its own way).
const TOLERANCE: u8 = 3;

fn renderer() -> Option<Renderer> {
    match Renderer::new() {
        Ok(r) => Some(r),
        Err(e) => {
            crate::no_card(&e);
            None
        }
    }
}

fn encode(v: f32) -> u8 {
    let e = if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (e.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A photo of one grey, `W` × `H`.
fn flat(r: &Renderer, v: f32) -> Source {
    r.upload(W, H, 1, &vec![v; (W * H * 3) as usize])
}

fn red_of(px: &[u8], x: u32, y: u32) -> u8 {
    px[((y * W + x) * 4) as usize]
}

fn exposure_mask(shape: Shape, stops: f32) -> Mask {
    Mask {
        name: "m".into(),
        shape,
        adjust: Local {
            exposure: stops,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn near(got: u8, want: u8, what: &str) {
    assert!(
        got.abs_diff(want) <= TOLERANCE,
        "{what}: got {got}, wanted {want}"
    );
}

#[test]
fn gradient_and_ellipse_weights_match_the_rust_formulas() {
    let Some(r) = renderer() else { return };
    let src = flat(&r, 0.1);
    let shapes = [
        Shape::Linear {
            start: [0.3, 0.2],
            end: [0.7, 0.9],
            invert: false,
        },
        Shape::Linear {
            start: [0.1, 0.5],
            end: [0.9, 0.5],
            invert: true,
        },
        Shape::Radial {
            centre: [0.4, 0.5],
            radius: [0.25, 0.12],
            angle: 25.0,
            feather: 0.4,
            invert: false,
        },
        Shape::Radial {
            centre: [0.6, 0.4],
            radius: [0.2, 0.2],
            angle: 0.0,
            feather: 0.0,
            invert: true,
        },
    ];
    for shape in shapes {
        let e = Edits {
            masks: vec![exposure_mask(shape.clone(), 1.0)],
            ..Default::default()
        };
        let px = r.develop(&src, &e, W, H).unwrap();
        for (x, y) in [(2, 2), (30, 20), (15, 30), (50, 10), (58, 38), (24, 20), (40, 16)] {
            let p = [(x as f32 + 0.5) / W as f32, (y as f32 + 0.5) / H as f32];
            let want = encode(0.1 * shape.weight(p, (W, H)).exp2());
            near(red_of(&px, x, y), want, &format!("{shape:?} at {x},{y}"));
        }
    }
}

#[test]
fn exposure_inside_an_ellipse_doubles_the_light_at_the_centre_and_leaves_the_corner() {
    let Some(r) = renderer() else { return };
    let src = flat(&r, 0.1);
    let radial = Shape::Radial {
        centre: [0.5, 0.5],
        radius: [0.2, 0.2],
        angle: 0.0,
        feather: 0.3,
        invert: false,
    };
    let e = Edits {
        masks: vec![exposure_mask(radial, 1.0)],
        ..Default::default()
    };
    let px = r.develop(&src, &e, W, H).unwrap();
    near(red_of(&px, 30, 20), encode(0.2), "centre");
    near(red_of(&px, 0, 0), encode(0.1), "corner");
    // hidden: nothing happens
    let mut hidden = e.clone();
    hidden.masks[0].visible = false;
    assert_eq!(
        r.develop(&src, &hidden, W, H).unwrap(),
        r.develop(&src, &Edits::default(), W, H).unwrap()
    );
}

#[test]
fn a_mask_lands_on_the_same_point_of_the_photo_whatever_the_geometry() {
    let Some(r) = renderer() else { return };
    // a photo with a ramp, so a misplaced mask changes the answer
    let rgb: Vec<f32> = (0..W * H)
        .flat_map(|i| [0.05 + 0.1 * ((i % W) as f32 / W as f32); 3])
        .collect();
    let src = r.upload(W, H, 1, &rgb);
    let shape = Shape::Radial {
        centre: [0.35, 0.6],
        radius: [0.2, 0.12],
        angle: 40.0,
        feather: 0.5,
        invert: false,
    };
    let crops = [
        Crop {
            turns: 1,
            mirror: true,
            ..Default::default()
        },
        Crop {
            angle: 12.0,
            rect: [0.1, 0.1, 0.8, 0.8],
            ..Default::default()
        },
        Crop {
            vertical: 0.4,
            horizontal: -0.3,
            turns: 3,
            ..Default::default()
        },
        Crop {
            aspect: 0.5,
            scale: 1.2,
            mirror: true,
            ..Default::default()
        },
    ];
    for (k, crop) in crops.into_iter().enumerate() {
        for distortion in [0.0, 0.3] {
            let with = Edits {
                crop,
                lens: revela_ajustes::Lens {
                    distortion,
                    ..Default::default()
                },
                masks: vec![exposure_mask(shape.clone(), 1.5)],
                ..Default::default()
            };
            let without = Edits {
                masks: vec![],
                ..with.clone()
            };
            let (w, h) = src.fit_crop(&crop, 80, 80);
            let (a, b) = (
                r.develop(&src, &with, w, h).unwrap(),
                r.develop(&src, &without, w, h).unwrap(),
            );
            let g = Geometry::new(&crop, distortion, W, H);
            let mut checked = 0;
            for y in (1..h).step_by(5) {
                for x in (1..w).step_by(5) {
                    let at = g.to_source([(x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32]);
                    if !Geometry::inside_photo(at, 0.0) {
                        continue;
                    }
                    // the photo's own light here, then what the weight does to it
                    let i = ((y * w + x) * 4) as usize;
                    let light = |v: u8| (((v as f32 / 255.0 + 0.055) / 1.055).powf(2.4)).max(1e-6);
                    let want = encode(light(b[i]) * (1.5 * shape.weight(at, (W, H))).exp2());
                    near(
                        a[i],
                        want,
                        &format!("crop {k}, distortion {distortion}, at {x},{y}"),
                    );
                    checked += 1;
                }
            }
            assert!(checked > 20, "crop {k}: only {checked} points checked");
        }
    }
}

#[test]
fn a_brush_weighs_like_the_picture_the_rust_side_paints() {
    let Some(r) = renderer() else { return };
    let src = flat(&r, 0.1);
    let strokes = vec![
        Stroke {
            size: 0.3,
            softness: 0.6,
            points: vec![[0.2, 0.3], [0.6, 0.6]],
            ..Default::default()
        },
        Stroke {
            erase: true,
            size: 0.1,
            softness: 0.0,
            points: vec![[0.4, 0.45]],
            ..Default::default()
        },
    ];
    let e = Edits {
        masks: vec![exposure_mask(
            Shape::Brush {
                strokes: strokes.clone(),
            },
            1.0,
        )],
        ..Default::default()
    };
    let px = r.develop(&src, &e, W, H).unwrap();
    let picture = revela_ajustes::raster(&strokes, W, H);
    for (x, y) in [(12, 12), (24, 18), (30, 18), (36, 24), (50, 5), (5, 35), (40, 30)] {
        let w = picture[(y * W + x) as usize];
        near(
            red_of(&px, x, y),
            encode(0.1 * w.exp2()),
            &format!("at {x},{y} (weight {w})"),
        );
    }
    assert!(
        picture[(18 * W + 24) as usize] < 0.1,
        "the eraser took the middle away"
    );
    // painting the last stroke over the picture of the others gives the picture of all of them
    let bytes = |p: &[f32]| p.iter().map(|v| (v * 255.0).round() as u8).collect::<Vec<_>>();
    assert_eq!(r.brush_layer((0, &strokes), W, H).1.as_ref(), &bytes(&picture));
    let more = [
        strokes.clone(),
        vec![Stroke {
            points: vec![[0.8, 0.8]],
            ..Default::default()
        }],
    ]
    .concat();
    assert_eq!(
        r.brush_layer((0, &more), W, H).1.as_ref(),
        &bytes(&revela_ajustes::raster(&more, W, H))
    );
    // a stroke that grows is painted over the picture of the ones before it, and gives what painting all from the start gives
    let mut growing = strokes.clone();
    growing.push(Stroke {
        points: vec![[0.7, 0.2]],
        ..Default::default()
    });
    for n in 2..6 {
        growing
            .last_mut()
            .unwrap()
            .points
            .push([0.7 + 0.02 * n as f32, 0.2 + 0.05 * n as f32]);
        assert_eq!(
            r.brush_layer((0, &growing), W, H).1.as_ref(),
            &bytes(&revela_ajustes::raster(&growing, W, H)),
            "{n} points"
        );
    }
}

/// Each of these tests runs once for each kind of mask the program finds.
macro_rules! of_each_kind {
    ($($name:ident)*) => {
        mod of_the_sky {
            $(#[test] fn $name() { super::$name(super::Found::Sky) })*
        }
        mod of_a_person {
            $(#[test] fn $name() { super::$name(super::Found::Person) })*
        }
        mod of_a_subject {
            $(#[test] fn $name() { super::$name(super::Found::Subject) })*
        }
    };
}
of_each_kind! {
    a_map_weighs_as_it_says_strokes_and_turning_over_included
    a_mask_with_no_map_does_nothing_and_the_others_go_on
    a_map_lands_on_the_same_point_of_the_photo_whatever_the_geometry_and_shrinks_with_it
}

/// A map that grows from left to right, and a hard edge across it.
fn ramp() -> Map {
    Map {
        width: W,
        height: H,
        values: (0..W * H)
            .map(|i| if i / W > H / 2 { 0 } else { (i % W * 4) as u8 })
            .collect(),
    }
}

fn found(of: Found, map: &str, invert: bool, strokes: Vec<Stroke>) -> Shape {
    Shape::Map {
        of,
        map: map.into(),
        corrected: false,
        invert,
        strokes,
    }
}

fn a_map_weighs_as_it_says_strokes_and_turning_over_included(of: Found) {
    let Some(r) = renderer() else { return };
    let src = flat(&r, 0.1);
    r.set_maps(&[
        (
            "other".into(),
            std::sync::Arc::new(Map {
                width: W,
                height: H,
                values: vec![255; (W * H) as usize],
            }),
        ),
        ("m".into(), std::sync::Arc::new(ramp())),
    ])
    .unwrap();
    let strokes = vec![
        Stroke {
            size: 0.3,
            flow: 0.5,
            points: vec![[0.2, 0.8], [0.6, 0.8]],
            ..Default::default()
        },
        Stroke {
            erase: true,
            size: 0.25,
            flow: 0.6,
            points: vec![[0.8, 0.3]],
            ..Default::default()
        },
    ];
    for (invert, strokes) in [
        (false, vec![]),
        (true, vec![]),
        (false, strokes.clone()),
        (true, strokes),
    ] {
        // a brush of its own beside it, so the layers must not be taken for one another
        let brush = Mask {
            adjust: Local::default(),
            ..exposure_mask(
                Shape::Brush {
                    strokes: vec![Stroke {
                        points: vec![[0.5, 0.5]],
                        ..Default::default()
                    }],
                },
                0.0,
            )
        };
        let e = Edits {
            masks: vec![brush, exposure_mask(found(of, "m", invert, strokes.clone()), 1.0)],
            ..Default::default()
        };
        let px = r.develop(&src, &e, W, H).unwrap();
        let mut weights: Vec<f32> = ramp().values.iter().map(|v| *v as f32 / 255.0).collect();
        for s in &strokes {
            revela_ajustes::paint(&mut weights, W, H, s);
        }
        for (x, y) in [
            (2, 2),
            (30, 10),
            (55, 5),
            (48, 12),
            (20, 32),
            (36, 32),
            (58, 38),
            (5, 25),
        ] {
            let w = weights[(y * W + x) as usize];
            let w = if invert { 1.0 - w } else { w };
            near(
                red_of(&px, x, y),
                encode(0.1 * w.exp2()),
                &format!(
                    "invert {invert}, {} strokes, at {x},{y} (weight {w})",
                    strokes.len()
                ),
            );
        }
    }
}

fn a_mask_with_no_map_does_nothing_and_the_others_go_on(of: Found) {
    let Some(r) = renderer() else { return };
    let src = flat(&r, 0.1);
    let everywhere = Shape::Radial {
        centre: [0.5, 0.5],
        radius: [2.0, 2.0],
        angle: 0.0,
        feather: 0.0,
        invert: false,
    };
    let alone = Edits {
        masks: vec![exposure_mask(everywhere.clone(), 1.0)],
        ..Default::default()
    };
    let wanted = r.develop(&src, &alone, W, H).unwrap();
    for invert in [false, true] {
        let e = Edits {
            masks: vec![
                exposure_mask(
                    found(
                        of,
                        "gone",
                        invert,
                        vec![Stroke {
                            points: vec![[0.5, 0.5]],
                            ..Default::default()
                        }],
                    ),
                    -3.0,
                ),
                exposure_mask(everywhere.clone(), 1.0),
            ],
            ..Default::default()
        };
        assert_eq!(r.develop(&src, &e, W, H).unwrap(), wanted);
        assert_eq!(
            r.develop_overlay(&src, &e, WHOLE, 0, W, H).unwrap(),
            wanted,
            "nor shows in red"
        );
    }
    // maps taken away, or refused for their size, are as if they never were
    let e = Edits {
        masks: vec![exposure_mask(found(of, "m", false, vec![]), 1.0)],
        ..Default::default()
    };
    let plain = r.develop(&src, &Edits::default(), W, H).unwrap();
    r.set_maps(&[("m".into(), std::sync::Arc::new(ramp()))]).unwrap();
    assert_ne!(r.develop(&src, &e, W, H).unwrap(), plain);
    r.set_maps(&[]).unwrap();
    assert_eq!(r.develop(&src, &e, W, H).unwrap(), plain);
    r.set_maps(&[(
        "m".into(),
        std::sync::Arc::new(Map {
            width: W,
            height: H,
            values: vec![255; 7],
        }),
    )])
    .unwrap_err();
    assert_eq!(r.develop(&src, &e, W, H).unwrap(), plain);
}

fn a_map_lands_on_the_same_point_of_the_photo_whatever_the_geometry_and_shrinks_with_it(of: Found) {
    let Some(r) = renderer() else { return };
    let map = ramp();
    let weights: Vec<f32> = map.values.iter().map(|v| *v as f32 / 255.0).collect();
    r.set_maps(&[("m".into(), std::sync::Arc::new(map))]).unwrap();
    // the photo is darker at the top; stored as each orientation stores it, it is the same photo upright
    let light = |y: f32| 0.05 + 0.1 * y;
    let photo = |orientation: u8| {
        let (w, h) = if orientation > 4 { (H, W) } else { (W, H) };
        let mut rgb = vec![0.0; (W * H * 3) as usize];
        for (x, y) in (0..H).flat_map(|y| (0..W).map(move |x| (x, y))) {
            let at = [(x as f32 + 0.5) / W as f32, (y as f32 + 0.5) / H as f32];
            let s = super::stored_point(orientation, at);
            let i = ((s[1] * h as f32) as u32 * w + (s[0] * w as f32) as u32) as usize * 3;
            rgb[i..i + 3].fill(light(at[1]));
        }
        r.upload(w, h, orientation, &rgb)
    };
    let crops = [
        Crop::default(),
        Crop {
            turns: 1,
            mirror: true,
            ..Default::default()
        },
        Crop {
            angle: 12.0,
            rect: [0.1, 0.1, 0.8, 0.8],
            ..Default::default()
        },
        Crop {
            vertical: 0.3,
            turns: 3,
            ..Default::default()
        },
    ];
    let cases = (1..=8)
        .map(|o| (o, 0.0))
        .chain([(1, 0.6), (1, -0.6), (6, 0.6), (3, -0.6)]);
    for ((orientation, distortion), crop) in cases.flat_map(|c| crops.map(|crop| (c, crop))) {
        let what = format!("orientation {orientation}, lens {distortion}, {crop:?}");
        let src = photo(orientation);
        let mut e = Edits {
            crop,
            masks: vec![exposure_mask(found(of, "m", false, vec![]), 1.0)],
            ..Default::default()
        };
        e.lens.distortion = distortion;
        let (w, h) = src.fit_crop(&crop, 80, 80);
        let px = r.develop(&src, &e, w, h).unwrap();
        let g = Geometry::new(&crop, distortion, W, H);
        let mut checked = 0;
        for (x, y) in (1..h)
            .step_by(5)
            .flat_map(|y| (1..w).step_by(5).map(move |x| (x, y)))
        {
            let at = g.to_source([(x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32]);
            // away from the borders and from the hard edge, where the card samples a mix of sizes
            if !Geometry::inside_photo(at, -0.04) || (at[1] - 0.52).abs() < 0.06 {
                continue;
            }
            near(
                px[((y * w + x) * 4) as usize],
                encode(light(at[1]) * revela_ajustes::sample(&weights, W, H, at).exp2()),
                &format!("{what} at {x},{y}"),
            );
            checked += 1;
        }
        assert!(checked > 20, "{what}: only {checked} points checked");
    }
    // a fine pattern seen small is its mean, as the photo's is, and not one of its lines
    let lines = Map {
        width: 512,
        height: 512,
        values: (0..512 * 512).map(|i| if i % 8 < 2 { 255 } else { 0 }).collect(),
    };
    r.set_maps(&[("lines".into(), std::sync::Arc::new(lines))])
        .unwrap();
    let src = r.upload(512, 512, 1, &vec![0.1; 512 * 512 * 3]);
    let px = r
        .develop(
            &src,
            &Edits {
                masks: vec![exposure_mask(found(of, "lines", false, vec![]), 1.0)],
                ..Default::default()
            },
            64,
            64,
        )
        .unwrap();
    for at in [0usize, 700, 2000, 4095] {
        near(
            px[at * 4],
            encode(0.1 * 0.25f32.exp2()),
            &format!("seen small, pixel {at}"),
        );
    }
}

#[test]
fn the_range_of_light_keeps_the_bright_half_only() {
    let Some(r) = renderer() else { return };
    // left dark, right bright
    let rgb: Vec<f32> = (0..W * H)
        .flat_map(|i| [if i % W < W / 2 { 0.01 } else { 0.4 }; 3])
        .collect();
    let src = r.upload(W, H, 1, &rgb);
    let everywhere = Shape::Radial {
        centre: [0.5, 0.5],
        radius: [2.0, 2.0],
        angle: 0.0,
        feather: 0.0,
        invert: false,
    };
    let range = LumRange {
        from: 0.5,
        to: 1.0,
        smooth: 0.2,
    };
    let mask = Mask {
        luminance: Some(range),
        ..exposure_mask(everywhere, 1.0)
    };
    let px = r
        .develop(
            &src,
            &Edits {
                masks: vec![mask],
                ..Default::default()
            },
            W,
            H,
        )
        .unwrap();
    near(red_of(&px, 5, 20), encode(0.01), "the dark side stays");
    near(red_of(&px, 55, 20), encode(0.8), "the bright side gets the stop");
    // the Rust formula agrees at an in-between light
    let mid = 0.08f32;
    let src = flat(&r, mid);
    let mask = Mask {
        luminance: Some(LumRange {
            from: 0.4,
            to: 1.0,
            smooth: 1.0,
        }),
        ..exposure_mask(
            Shape::Radial {
                centre: [0.5, 0.5],
                radius: [2.0, 2.0],
                angle: 0.0,
                feather: 0.0,
                invert: false,
            },
            1.0,
        )
    };
    let px = r
        .develop(
            &src,
            &Edits {
                masks: vec![mask.clone()],
                ..Default::default()
            },
            W,
            H,
        )
        .unwrap();
    let w = mask.luminance.unwrap().weight(mid.powf(1.0 / 2.2));
    assert!(w > 0.05 && w < 0.95, "the test light is inside the fall: {w}");
    near(red_of(&px, 30, 20), encode(mid * w.exp2()), "inside the fall");
}

#[test]
fn the_range_of_colour_keeps_the_colour_picked_and_widens_with_the_tolerance() {
    let Some(r) = renderer() else { return };
    let red = [0.3, 0.02, 0.02];
    let orange = [0.3, 0.06, 0.01];
    let blue = [0.02, 0.05, 0.3];
    // three bands: red, orange, blue
    let rgb: Vec<f32> = (0..W * H)
        .flat_map(|i| {
            if i % W < 20 {
                red
            } else if i % W < 40 {
                orange
            } else {
                blue
            }
        })
        .collect();
    let src = r.upload(W, H, 1, &rgb);
    let everywhere = Shape::Radial {
        centre: [0.5, 0.5],
        radius: [2.0, 2.0],
        angle: 0.0,
        feather: 0.0,
        invert: false,
    };
    let with = |tolerance: f32| {
        let mask = Mask {
            colour: Some(ColourRange {
                colour: red,
                tolerance,
            }),
            ..exposure_mask(everywhere.clone(), 1.0)
        };
        let px = r
            .develop(
                &src,
                &Edits {
                    masks: vec![mask],
                    ..Default::default()
                },
                W,
                H,
            )
            .unwrap();
        (red_of(&px, 10, 20), red_of(&px, 30, 20), red_of(&px, 50, 20))
    };
    let plain = r.develop(&src, &Edits::default(), W, H).unwrap();
    let base = (
        red_of(&plain, 10, 20),
        red_of(&plain, 30, 20),
        red_of(&plain, 50, 20),
    );
    let narrow = with(0.0);
    assert!(
        narrow.0 > base.0 + 20,
        "the red brightens: {narrow:?} from {base:?}"
    );
    assert_eq!((narrow.1, narrow.2), (base.1, base.2), "the others stay");
    let wide = with(1.0);
    assert!(
        wide.1 > base.1 + 10,
        "a wide tolerance reaches the orange: {wide:?} from {base:?}"
    );
    assert_eq!(wide.2, base.2, "but not the blue");
}

#[test]
fn local_colour_and_detail_controls_act_only_inside_the_mask() {
    let Some(r) = renderer() else { return };
    let rgb: Vec<f32> = (0..W * H).flat_map(|_| [0.3, 0.1, 0.05]).collect();
    let src = r.upload(W, H, 1, &rgb);
    let left = Shape::Linear {
        start: [0.45, 0.5],
        end: [0.55, 0.5],
        invert: false,
    };
    let mask = Mask {
        shape: left,
        adjust: Local {
            saturation: -1.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let px = r
        .develop(
            &src,
            &Edits {
                masks: vec![mask],
                ..Default::default()
            },
            W,
            H,
        )
        .unwrap();
    let at = |x: u32| &px[((20 * W + x) * 4) as usize..][..3];
    assert!(at(5)[0].abs_diff(at(5)[2]) <= 2, "grey inside: {:?}", at(5));
    assert!(at(55)[0] > at(55)[2] + 40, "colour outside: {:?}", at(55));
    // local temperature warms, tone controls move the grey
    let grey = flat(&r, 0.18);
    let warm = Mask {
        shape: Shape::Radial {
            centre: [0.5, 0.5],
            radius: [2.0, 2.0],
            angle: 0.0,
            feather: 0.0,
            invert: false,
        },
        adjust: Local {
            temperature: 1.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let px = r
        .develop(
            &grey,
            &Edits {
                masks: vec![warm],
                ..Default::default()
            },
            W,
            H,
        )
        .unwrap();
    assert!(px[0] > px[2] + 10, "warmer: {:?}", &px[..3]);
}

#[test]
fn sixteen_masks_work_together_and_the_seventeenth_is_ignored() {
    let Some(r) = renderer() else { return };
    let src = flat(&r, 0.05);
    let everywhere = Shape::Radial {
        centre: [0.5, 0.5],
        radius: [2.0, 2.0],
        angle: 0.0,
        feather: 0.0,
        invert: false,
    };
    let mask = |stops: f32| exposure_mask(everywhere.clone(), stops);
    let e = Edits {
        masks: (0..16).map(|_| mask(0.25)).collect(),
        ..Default::default()
    };
    near(
        red_of(&r.develop(&src, &e, W, H).unwrap(), 30, 20),
        encode(0.05 * 16.0),
        "sixteen quarter stops make four",
    );
    let too_many = Edits {
        masks: (0..17).map(|_| mask(0.25)).collect(),
        ..Default::default()
    };
    near(
        red_of(&r.develop(&src, &too_many, W, H).unwrap(), 30, 20),
        encode(0.05 * 16.0),
        "the seventeenth does nothing",
    );
}

#[test]
fn the_shown_mask_is_red_where_it_weighs_and_the_picture_is_as_it_was_elsewhere() {
    let Some(r) = renderer() else { return };
    let src = flat(&r, 0.2);
    let radial = Shape::Radial {
        centre: [0.5, 0.5],
        radius: [0.2, 0.2],
        angle: 0.0,
        feather: 0.0,
        invert: false,
    };
    let hidden = Mask {
        visible: false,
        ..exposure_mask(radial.clone(), 0.0)
    };
    let e = Edits {
        masks: vec![hidden, exposure_mask(radial, 0.0)],
        ..Default::default()
    };
    let plain = r.develop(&src, &e, W, H).unwrap();
    let shown = r
        .develop_overlay(&src, &e, [0.0, 0.0, 1.0, 1.0], 1, W, H)
        .unwrap();
    let px = |p: &[u8], x: u32, y: u32| p[((y * W + x) * 4) as usize..][..3].to_vec();
    let (a, b) = (px(&plain, 30, 20), px(&shown, 30, 20));
    assert!(
        b[0] > a[0] + 20 && b[1] + 20 < a[1],
        "red over the centre: {a:?} -> {b:?}"
    );
    assert_eq!(px(&plain, 1, 1), px(&shown, 1, 1), "nothing over the corner");
    // asking for the hidden one shows nothing
    assert_eq!(
        r.develop_overlay(&src, &e, [0.0, 0.0, 1.0, 1.0], 0, W, H)
            .unwrap(),
        plain
    );
}

#[test]
fn the_colour_picker_reads_the_photo_where_it_is_asked() {
    let Some(r) = renderer() else { return };
    // 4 × 2, stored turned (orientation 6, a quarter clockwise): the upright photo is 2 × 4
    let mut rgb = vec![0.0f32; 4 * 2 * 3];
    rgb[0..3].copy_from_slice(&[0.5, 0.0, 0.0]);
    let src = r.upload(4, 2, 1, &rgb);
    let c = r.pick(&src, [0.1, 0.1]).unwrap();
    assert!((c[0] - 0.5).abs() < 0.01 && c[1] < 0.01, "{c:?}");
    let c = r.pick(&src, [0.9, 0.9]).unwrap();
    assert!(c[0] < 0.01, "{c:?}");
    let turned = r.upload(4, 2, 6, &rgb);
    // stored (0,0) is the upright top-right corner for orientation 6 (see `stored`)
    let c = r.pick(&turned, [0.9, 0.1]).unwrap();
    assert!((c[0] - 0.5).abs() < 0.01, "{c:?}");
}

#[test]
fn contrast_summed_with_a_mask_never_inverts_the_tones() {
    let Some(r) = renderer() else { return };
    // two greys side by side: the darker must stay the darker whatever the contrasts add up to
    let rgb: Vec<f32> = (0..W * H)
        .flat_map(|i| if i % W < W / 2 { [0.1; 3] } else { [0.4; 3] })
        .collect();
    let src = r.upload(W, H, 1, &rgb);
    let everywhere = Shape::Radial {
        centre: [0.5, 0.5],
        radius: [2.0, 2.0],
        angle: 0.0,
        feather: 0.0,
        invert: false,
    };
    let mask = Mask {
        shape: everywhere,
        adjust: Local {
            contrast: -1.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let e = Edits {
        contrast: -1.0,
        masks: vec![mask.clone(), mask],
        ..Default::default()
    };
    let px = r.develop(&src, &e, W, H).unwrap();
    assert!(
        red_of(&px, 50, 20) >= red_of(&px, 5, 20),
        "the tones kept their order: {} then {}",
        red_of(&px, 5, 20),
        red_of(&px, 50, 20)
    );
}

/// The room contrast leaves for Highlights is each pixel's own: along a gradient that lowers them, every
/// pixel is what the whole photo would be with that much, with no seam.
#[test]
fn contrast_makes_room_for_a_masks_highlights_pixel_by_pixel() {
    let Some(r) = renderer() else { return };
    let src = flat(&r, 0.9);
    let shape = Shape::Linear {
        start: [0.1, 0.5],
        end: [0.9, 0.5],
        invert: false,
    };
    let under = |contrast, in_mask| {
        let adjust = Local {
            contrast: in_mask,
            highlights: -1.0,
            ..Default::default()
        };
        let mask = Mask {
            shape: shape.clone(),
            adjust,
            ..Default::default()
        };
        r.develop(
            &src,
            &Edits {
                contrast,
                masks: vec![mask],
                ..Default::default()
            },
            W,
            H,
        )
        .unwrap()
    };
    // the contrast from the photo, then from the mask itself
    for (contrast, in_mask) in [(0.6, 0.0), (0.0, 0.6)] {
        let px = under(contrast, in_mask);
        for x in 0..W {
            let w = shape.weight([(x as f32 + 0.5) / W as f32, 0.5], (W, H));
            let whole = Edits {
                contrast: contrast + w * in_mask,
                highlights: -w,
                ..Default::default()
            };
            let want = red_of(&r.develop(&src, &whole, W, H).unwrap(), x, 20);
            assert!(
                red_of(&px, x, 20).abs_diff(want) <= 1,
                "{x}: {} beside {want}",
                red_of(&px, x, 20)
            );
            if x > 0 {
                let step = red_of(&px, x, 20).abs_diff(red_of(&px, x - 1, 20));
                assert!(step <= 2, "a step of {step} at {x}");
            }
        }
    }
}

/// Sixteen masks (nine of them brushes, with ranges) on a 24 megapixel photo, one exposure moved over and
/// over at the preview's size: the time of each pass, with and without the red overlay. A number to read,
/// not a limit: the card decides.
#[test]
#[ignore = "a measurement, needs a GPU"]
fn sixteen_masks_on_a_big_photo_develop_fast_enough() {
    let Some(r) = renderer() else { return };
    let (w, h) = (6000u32, 4000u32);
    let rgb: Vec<f32> = (0..w * h)
        .flat_map(|i| [(i % w) as f32 / w as f32, 0.3, 0.2])
        .collect();
    let src = r.upload(w, h, 1, &rgb);
    let mut masks = vec![];
    for n in 0..16 {
        let shape = match n % 3 {
            0 => Shape::Linear {
                start: [0.2, 0.2],
                end: [0.6, 0.7],
                invert: false,
            },
            1 => Shape::Radial {
                centre: [0.5, 0.5],
                radius: [0.3, 0.2],
                angle: 10.0,
                feather: 0.5,
                invert: false,
            },
            _ => Shape::Brush {
                strokes: vec![Stroke {
                    points: vec![[0.1 + 0.05 * n as f32, 0.2], [0.5, 0.8]],
                    ..Default::default()
                }],
            },
        };
        let colour = (n % 2 == 0).then_some(ColourRange {
            colour: [0.3, 0.1, 0.05],
            tolerance: 0.5,
        });
        masks.push(Mask {
            shape,
            colour,
            luminance: (n % 2 == 1).then(LumRange::default),
            adjust: Local {
                exposure: 0.1,
                clarity: 0.2,
                ..Default::default()
            },
            ..Default::default()
        });
    }
    let (pw, ph) = (1600u32, 1067u32);
    let mut e = Edits {
        masks,
        ..Default::default()
    };
    for overlay in [None, Some(3usize)] {
        let started = std::time::Instant::now();
        let mut worst = std::time::Duration::ZERO;
        for step in 0..20 {
            e.masks[0].adjust.exposure = -1.0 + step as f32 * 0.1;
            let t = std::time::Instant::now();
            match overlay {
                None => r.develop(&src, &e, pw, ph).unwrap(),
                Some(m) => r
                    .develop_overlay(&src, &e, [0.0, 0.0, 1.0, 1.0], m, pw, ph)
                    .unwrap(),
            };
            worst = worst.max(t.elapsed());
        }
        println!(
            "PROOF 16 masks, 24 MP, preview {pw}x{ph}, overlay {overlay:?}: 20 passes in {:?}, the slowest {worst:?}",
            started.elapsed()
        );
    }
}

/// Out of memory, and not only out of limits: 16 maps as large as the card takes at all, more than 20 GB where
/// that is 32768 pixels a side. Not in the common suite: a card with more than that would do it.
#[test]
#[ignore = "asks the card for more than 20 GB"]
fn a_full_card_is_an_error_and_the_renderer_goes_on() {
    let Some(r) = renderer() else { return };
    let src = flat(&r, 0.1);
    let side = r.device.limits().max_texture_dimension_2d;
    let huge = std::sync::Arc::new(Map {
        width: side,
        height: side,
        values: vec![0; side as usize * side as usize],
    });
    let maps: Vec<_> = (0..16).map(|i| (format!("{i}"), huge.clone())).collect();
    let told = r.set_maps(&maps).unwrap_err().to_string();
    println!("{side} pixels a side: {told}");
    assert!(told.to_lowercase().contains("memory"), "{told}");
    let e = Edits {
        masks: vec![exposure_mask(found(Found::Sky, "m", false, vec![]), 1.0)],
        ..Default::default()
    };
    let plain = r.develop(&src, &e, W, H).unwrap();
    r.set_maps(&[("m".into(), std::sync::Arc::new(ramp()))]).unwrap();
    assert_ne!(r.develop(&src, &e, W, H).unwrap(), plain);
}
