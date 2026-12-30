//! The healing on the graphics card: a spot disappears into its surroundings, a clone is
//! faithful, the corrections follow the geometry and the orientation, and many of them stay cheap.

use super::*;
use revela_ajustes::{Correction, Crop, Geometry, HealMode};

const W: u32 = 96;
const H: u32 = 64;
const DOT: (f32, f32) = (30.0, 32.0);
const SOURCE: (f32, f32) = (80.0, 32.0);

fn renderer() -> Option<Renderer> {
    match Renderer::new() {
        Ok(r) => Some(r),
        Err(e) => {
            crate::no_card(&e);
            None
        }
    }
}

fn decode(v: u8) -> f32 {
    let e = v as f32 / 255.0;
    if e <= 0.04045 {
        e / 12.92
    } else {
        ((e + 0.055) / 1.055).powf(2.4)
    }
}

/// The upright test photo: a faint texture on a plain level (0.3 on the left, 0.5 from x = 56), and a dark spot at `DOT`.
fn pixel(x: u32, y: u32) -> f32 {
    let level = if x < 56 { 0.3 } else { 0.5 };
    let texture = 0.02 * (x as f32 * 0.9).sin() * (y as f32 * 0.7 + 1.0).sin();
    if (x as f32 + 0.5 - DOT.0).hypot(y as f32 + 0.5 - DOT.1) <= 3.0 {
        0.02
    } else {
        level + texture
    }
}

fn upright() -> Vec<f32> {
    (0..W * H).flat_map(|i| [pixel(i % W, i / W); 3]).collect()
}

/// The same photo as stored for EXIF orientation 6 (turned a quarter): what the reader hands over.
fn stored_six() -> Vec<f32> {
    let (sw, sh) = (H, W);
    let mut out = vec![0.0; (sw * sh * 3) as usize];
    for uy in 0..H {
        for ux in 0..W {
            let p = stored_point(6, [(ux as f32 + 0.5) / W as f32, (uy as f32 + 0.5) / H as f32]);
            let (sx, sy) = (
                ((p[0] * sw as f32) as u32).min(sw - 1),
                ((p[1] * sh as f32) as u32).min(sh - 1),
            );
            let at = ((sy * sw + sx) * 3) as usize;
            out[at..at + 3].copy_from_slice(&[pixel(ux, uy); 3]);
        }
    }
    out
}

fn dot_fix(mode: HealMode) -> Correction {
    // 16 pixels across on a photo 96 wide
    Correction {
        mode,
        points: vec![[(DOT.0 + 0.5) / W as f32, (DOT.1 + 0.5) / H as f32]],
        source: [(SOURCE.0 + 0.5) / W as f32, (SOURCE.1 + 0.5) / H as f32],
        size: 16.0 / W as f32,
        ..Default::default()
    }
}

fn develop(r: &Renderer, src: &Source, healing: Vec<Correction>) -> Vec<u8> {
    r.develop(
        src,
        &Edits {
            healing,
            ..Default::default()
        },
        W,
        H,
    )
    .unwrap()
}

fn red(px: &[u8], x: u32, y: u32) -> u8 {
    px[((y * W + x) * 4) as usize]
}

/// The mean light (linear) of the pixels whose distance from the spot is in `from..=to`.
fn mean_light(px: &[u8], from: f32, to: f32) -> f32 {
    let mut sum = (0.0, 0);
    for y in 0..H {
        for x in 0..W {
            let d = (x as f32 + 0.5 - DOT.0).hypot(y as f32 + 0.5 - DOT.1);
            if d >= from && d <= to {
                sum = (sum.0 + decode(red(px, x, y)), sum.1 + 1);
            }
        }
    }
    sum.0 / sum.1 as f32
}

#[test]
fn heal_takes_the_spot_away_and_matches_the_edge_even_from_a_brighter_source() {
    let Some(r) = renderer() else { return };
    let src = r.upload(W, H, 1, &upright());
    let plain = develop(&r, &src, vec![]);
    let healed = develop(&r, &src, vec![dot_fix(HealMode::Heal)]);
    let ring = mean_light(&plain, 11.0, 14.0);
    assert!(mean_light(&plain, 0.0, 5.0) < 0.9 * ring, "the spot shows before");
    let inside = mean_light(&healed, 0.0, 5.0);
    assert!(
        (inside - ring).abs() < 0.02 * ring,
        "the spot is gone and its tone is the edge's: {inside} against {ring}"
    );
    // the source is brighter (0.5 against 0.3): a plain copy does not fit, and the heal's difference is what fixes it
    let cloned = develop(&r, &src, vec![dot_fix(HealMode::Clone)]);
    assert!(
        mean_light(&cloned, 0.0, 5.0) > 1.3 * ring,
        "a copy brings the source's own light"
    );
    // beyond the correction nothing moved
    assert_eq!(red(&plain, 5, 5), red(&healed, 5, 5));
    assert_eq!(red(&plain, 90, 60), red(&healed, 90, 60));
}

#[test]
fn clone_copies_the_source_faithfully_and_opacity_scales_it() {
    let Some(r) = renderer() else { return };
    let src = r.upload(W, H, 1, &upright());
    let plain = develop(&r, &src, vec![]);
    let cloned = develop(&r, &src, vec![dot_fix(HealMode::Clone)]);
    // the same offset, the same pixel, at the middle where the weight is full
    for (dx, dy) in [(0, 0), (1, 0), (0, 2), (-2, 1)] {
        let (x, y) = ((DOT.0 as i32 + dx) as u32, (DOT.1 as i32 + dy) as u32);
        let from = ((SOURCE.0 as i32 + dx) as u32, (SOURCE.1 as i32 + dy) as u32);
        assert!(
            red(&cloned, x, y).abs_diff(red(&plain, from.0, from.1)) <= 2,
            "{dx},{dy}: {} against {}",
            red(&cloned, x, y),
            red(&plain, from.0, from.1)
        );
    }
    // a source between two pixels still copies whole pixels (the offset is rounded), not a blur of two
    let between = develop(
        &r,
        &src,
        vec![Correction {
            source: [(SOURCE.0 + 0.9) / W as f32, (SOURCE.1 + 0.5) / H as f32],
            ..dot_fix(HealMode::Clone)
        }],
    );
    assert_eq!(between, cloned, "an offset of 50.4 pixels is 50");
    // half opacity: halfway between the spot and the copy
    let half = develop(
        &r,
        &src,
        vec![Correction {
            opacity: 0.5,
            ..dot_fix(HealMode::Clone)
        }],
    );
    let (a, b, c) = (
        decode(red(&plain, 30, 32)),
        decode(red(&cloned, 30, 32)),
        decode(red(&half, 30, 32)),
    );
    assert!((c - (a + b) / 2.0).abs() < 0.02, "{a} {b} {c}");
    // no opacity, no correction at all
    assert_eq!(
        develop(
            &r,
            &src,
            vec![Correction {
                opacity: 0.0,
                ..dot_fix(HealMode::Heal)
            }]
        ),
        plain
    );
}

#[test]
fn a_brushed_correction_covers_the_whole_line() {
    let Some(r) = renderer() else { return };
    let src = r.upload(W, H, 1, &upright());
    let mut c = dot_fix(HealMode::Clone);
    c.points = vec![
        [(DOT.0 - 6.0) / W as f32, (DOT.1 + 0.5) / H as f32],
        [(DOT.0 + 0.5) / W as f32, (DOT.1 + 0.5) / H as f32],
    ];
    c.source = [(SOURCE.0 - 6.0) / W as f32, (SOURCE.1 + 0.5) / H as f32];
    c.size = 10.0 / W as f32;
    let plain = develop(&r, &src, vec![]);
    let out = develop(&r, &src, vec![c]);
    // a pixel on the line, away from the spot, is a copy of the one the offset names; one off the line is untouched
    assert!(red(&out, 26, 32).abs_diff(red(&plain, 76, 32)) <= 2);
    assert_eq!(red(&out, 26, 45), red(&plain, 26, 45));
}

#[test]
fn the_correction_is_the_same_whatever_the_orientation_the_photo_is_stored_in() {
    let Some(r) = renderer() else { return };
    let straight = r.upload(W, H, 1, &upright());
    let turned = r.upload(H, W, 6, &stored_six());
    for mode in [HealMode::Heal, HealMode::Clone] {
        let (a, b) = (
            develop(&r, &straight, vec![dot_fix(mode)]),
            develop(&r, &turned, vec![dot_fix(mode)]),
        );
        let worst = a
            .chunks(4)
            .zip(b.chunks(4))
            .map(|(p, q)| p[0].abs_diff(q[0]))
            .max()
            .unwrap();
        assert!(worst <= 3, "{mode:?}: the two differ by {worst} codes");
    }
}

#[test]
fn the_correction_follows_the_turns_the_mirror_and_the_perspective() {
    let Some(r) = renderer() else { return };
    let src = r.upright_photo();
    let crops = [
        Crop {
            turns: 1,
            mirror: true,
            ..Default::default()
        },
        Crop {
            turns: 3,
            ..Default::default()
        },
        Crop {
            vertical: 0.3,
            horizontal: -0.2,
            angle: 3.0,
            ..Default::default()
        },
    ];
    for crop in crops {
        let (w, h) = src.fit_crop(&crop, 96, 96);
        let geometry = Geometry::new(&crop, 0.0, W, H);
        let at = geometry.to_output([(DOT.0 + 0.5) / W as f32, (DOT.1 + 0.5) / H as f32]);
        let (x, y) = (
            ((at[0] * w as f32) as u32).min(w - 1),
            ((at[1] * h as f32) as u32).min(h - 1),
        );
        let without = r
            .develop(
                &src,
                &Edits {
                    crop,
                    ..Default::default()
                },
                w,
                h,
            )
            .unwrap();
        let with = r
            .develop(
                &src,
                &Edits {
                    crop,
                    healing: vec![dot_fix(HealMode::Heal)],
                    ..Default::default()
                },
                w,
                h,
            )
            .unwrap();
        let level = |px: &[u8]| decode(px[((y * w + x) * 4) as usize]);
        assert!(
            level(&without) < 0.1,
            "the spot shows where the geometry puts it ({crop:?}): {}",
            level(&without)
        );
        assert!(
            (level(&with) - 0.3).abs() < 0.04,
            "and is healed there ({crop:?}): {}",
            level(&with)
        );
    }
}

impl Renderer {
    fn upright_photo(&self) -> Source {
        self.upload(W, H, 1, &upright())
    }
}

#[test]
fn two_hundred_corrections_are_made_once_and_a_global_change_does_not_make_them_again() {
    let Some(r) = renderer() else { return };
    let (w, h) = (512u32, 384u32);
    let rgb: Vec<f32> = (0..w * h)
        .flat_map(|i| [0.2 + 0.1 * ((i.wrapping_mul(2654435761) >> 8) & 255) as f32 / 255.0; 3])
        .collect();
    let src = r.upload(w, h, 1, &rgb);
    let list: Vec<Correction> = (0..200)
        .map(|i| {
            let (cx, cy) = (
                0.08 + 0.84 * ((i % 20) as f32 / 19.0),
                0.1 + 0.8 * ((i / 20) as f32 / 9.0),
            );
            Correction {
                points: vec![[cx, cy]],
                source: [(cx + 0.03).min(0.97), cy],
                size: 0.02,
                mode: if i % 2 == 0 {
                    HealMode::Heal
                } else {
                    HealMode::Clone
                },
                ..Default::default()
            }
        })
        .collect();
    let edits = Edits {
        healing: list,
        ..Default::default()
    };
    let t = std::time::Instant::now();
    let first = r.develop(&src, &edits, 256, 192).unwrap();
    let made = t.elapsed();
    let brighter = Edits {
        exposure: 0.5,
        ..edits.clone()
    };
    let t = std::time::Instant::now();
    r.develop(&src, &brighter, 256, 192).unwrap();
    let again = t.elapsed();
    eprintln!("200 corrections: first develop {made:?}, with only the exposure changed {again:?}");
    assert_eq!(
        r.healed.lock().unwrap().as_ref().map(|h| h.builds),
        Some(1),
        "the list was made once"
    );
    assert_eq!(r.develop(&src, &edits, 256, 192).unwrap(), first);
    assert_ne!(
        first,
        r.develop(&src, &Edits::default(), 256, 192).unwrap(),
        "they changed the picture"
    );
}

#[test]
fn the_other_views_do_not_make_the_copy_again() {
    let Some(r) = renderer() else { return };
    let src = r.upload(W, H, 1, &upright());
    let healed = vec![dot_fix(HealMode::Heal)];
    let first = develop(&r, &src, healed.clone());
    // the original, as the Original and Split views develop it, has no corrections
    assert_eq!(
        r.develop(&src, &Edits::default(), W, H).unwrap(),
        develop(&r, &src, vec![])
    );
    assert_eq!(develop(&r, &src, healed), first);
    assert_eq!(r.healed.lock().unwrap().as_ref().map(|h| h.builds), Some(1));
}

/// A list of corrections with one overlapping pair, on a photo stored in the orientation given.
fn many(r: &Renderer, orientation: u8) -> (Source, Vec<Correction>) {
    let (w, h) = (192u32, 128u32);
    let (sw, sh) = if orientation >= 5 { (h, w) } else { (w, h) };
    let rgb: Vec<f32> = (0..sw * sh)
        .flat_map(|i| [0.2 + 0.2 * (((i.wrapping_mul(2654435761)) >> 9) & 255) as f32 / 255.0; 3])
        .collect();
    let src = r.upload(sw, sh, orientation, &rgb);
    let mut list: Vec<Correction> = (0..40)
        .map(|i| {
            let (cx, cy) = (
                0.1 + 0.8 * ((i % 8) as f32 / 7.0),
                0.15 + 0.7 * ((i / 8) as f32 / 4.0),
            );
            Correction {
                points: vec![[cx, cy]],
                source: [(cx + 0.06).min(0.97), cy],
                size: 0.06,
                mode: if i % 3 == 0 {
                    HealMode::Clone
                } else {
                    HealMode::Heal
                },
                ..Default::default()
            }
        })
        .collect();
    // two that overlap: the later one is laid over the earlier
    list.push(Correction {
        points: vec![[0.5, 0.5]],
        source: [0.3, 0.6],
        size: 0.08,
        ..Default::default()
    });
    list.push(Correction {
        points: vec![[0.53, 0.5], [0.58, 0.52]],
        source: [0.7, 0.3],
        size: 0.06,
        mode: HealMode::Clone,
        opacity: 0.7,
        ..Default::default()
    });
    (src, list)
}

#[test]
fn a_change_to_one_correction_makes_only_its_part_again_and_the_picture_is_the_whole_one_made_afresh() {
    let Some(r) = renderer() else { return };
    for orientation in [1u8, 6, 3] {
        let (src, list) = many(&r, orientation);
        let (w, h) = src.fit(192, 192);
        let edits = |l: Vec<Correction>| Edits {
            healing: l,
            ..Default::default()
        };
        r.develop(&src, &edits(list.clone()), w, h).unwrap();
        // changes: the source of the first of the overlapping pair, then the opacity of a lone one, then a removed one
        let mut changed = list.clone();
        changed[40].source = [0.25, 0.65];
        let mut then = changed.clone();
        then[7].opacity = 0.4;
        let mut last = then.clone();
        last.remove(3);
        let lists = [changed, then, last];
        let mut made = vec![];
        for (n, l) in lists.iter().enumerate() {
            made.push(r.develop(&src, &edits(l.clone()), w, h).unwrap());
            assert_eq!(
                r.healed.lock().unwrap().as_ref().map(|h| h.builds),
                Some(n as u32 + 2)
            );
        }
        // each list again on a fresh upload of the photo: a copy made from nothing
        for (n, (l, incremental)) in lists.into_iter().zip(made).enumerate() {
            let (fresh, _) = many(&r, orientation);
            assert_eq!(
                incremental,
                r.develop(&fresh, &edits(l), w, h).unwrap(),
                "orientation {orientation}, change {n}"
            );
        }
    }
}
