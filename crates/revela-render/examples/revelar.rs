//! Develops a photo with the given exposure and saves it as PNG, timing each step.
//! Usage: cargo run --release --example revelar -- <photo> <out.png> [exposure]

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let exposure = a.get(3).map_or(0.0, |v| v.parse().unwrap());
    let t = std::time::Instant::now();
    let photo = revela_abrir::open(std::path::Path::new(&a[1])).unwrap();
    let opened = t.elapsed();
    let r = revela_render::Renderer::new().unwrap();
    let gpu = t.elapsed();
    let mut src = r.upload(photo.width, photo.height, photo.orientation, &photo.rgb);
    // A fourth argument "plano" shows the photo without the base curve, for before and after.
    src.scene = photo.kind == revela_abrir::Kind::Raw && a.get(4).map(String::as_str) != Some("plano");
    src.base_exposure = if src.scene { photo.base_exposure } else { 0.0 };
    let up = t.elapsed();
    let mut edits = revela_ajustes::Edits {
        exposure,
        ..Default::default()
    };
    let mut drawn: Vec<revela_ajustes::Look> = Vec::new();
    // More edits as name=value in REVELA_EDITS, e.g. "shadows=0.5 temperature=-0.2", and the
    // crop as "crop=x,y,w,h angle=3 turns=1 mirror=1".
    for kv in std::env::var("REVELA_EDITS")
        .unwrap_or_default()
        .split_whitespace()
    {
        let (k, v) = kv.split_once('=').expect("name=value");
        // auto=1 sets Light and Colour from the photo (before the other names, which follow it).
        if k == "auto" {
            if v != "0" {
                edits = revela_render::auto(&src.stats, src.base_exposure, src.scene, &edits);
                println!(
                    "auto: exposure {:+.2} contrast {:+.2} highlights {:+.2} shadows {:+.2} whites {:+.2} blacks {:+.2} temperature {:+.2} tint {:+.2} vibrance {:+.2}",
                    edits.exposure,
                    edits.contrast,
                    edits.highlights,
                    edits.shadows,
                    edits.whites,
                    edits.blacks,
                    edits.temperature,
                    edits.tint,
                    edits.vibrance
                );
            }
            continue;
        }
        // lookfile=<path> reads more looks from a file in the form of looks.toml (one being
        // drawn); a look= after it may name one of them.
        if k == "lookfile" {
            let text = std::fs::read_to_string(v).unwrap();
            drawn = revela_ajustes::parse_looks(&text).unwrap_or_else(|e| panic!("{v}: {e}"));
            continue;
        }
        // look=<id> chooses one of the looks Revela brings; intensity=0.5 sets how much.
        if k == "look" {
            assert!(
                drawn.iter().any(|l| l.id == v) || revela_ajustes::find_look(v).is_some(),
                "no look {v}"
            );
            edits.look = Some(revela_ajustes::LookChoice::new(v));
            continue;
        }
        if k == "intensity" {
            edits.look.as_mut().expect("look= first").intensity = v.parse().unwrap();
            continue;
        }
        if k == "crop" {
            let r: Vec<f32> = v.split(',').map(|n| n.parse().unwrap()).collect();
            edits.crop.rect = [r[0], r[1], r[2], r[3]];
            continue;
        }
        let v: f32 = v.parse().unwrap();
        match k {
            "contrast" => edits.contrast = v,
            "saturation" => edits.saturation = v,
            "highlights" => edits.highlights = v,
            "shadows" => edits.shadows = v,
            "whites" => edits.whites = v,
            "blacks" => edits.blacks = v,
            "temperature" => edits.temperature = v,
            "tint" => edits.tint = v,
            "vibrance" => edits.vibrance = v,
            "angle" => edits.crop.angle = v,
            "turns" => edits.crop.turns = v as u8,
            "mirror" => edits.crop.mirror = v != 0.0,
            // Colour grading: sh_hue, sh_str, mid_hue, mid_str, hi_hue, hi_str, balance, blending.
            "sh_hue" => edits.grading.shadows.hue = v,
            "sh_str" => edits.grading.shadows.strength = v,
            "mid_hue" => edits.grading.midtones.hue = v,
            "mid_str" => edits.grading.midtones.strength = v,
            "hi_hue" => edits.grading.highlights.hue = v,
            "hi_str" => edits.grading.highlights.strength = v,
            "balance" => edits.grading.balance = v,
            "blending" => edits.grading.blending = v,
            "sharpening" => edits.detail.sharpening = v,
            "clarity" => edits.detail.clarity = v,
            "radius" => edits.detail.radius = v,
            "noise" => edits.detail.noise = v,
            "colour_noise" => edits.detail.colour_noise = v,
            "texture" => edits.detail.texture = v,
            "dehaze" => edits.detail.dehaze = v,
            "grain" => edits.grain.amount = v,
            "grain_size" => edits.grain.size = v,
            "vignette" => edits.vignette.amount = v,
            "vig_mid" => edits.vignette.midpoint = v,
            "vig_feather" => edits.vignette.feather = v,
            // HSL as hue0..hue7, sat0..sat7, lum0..lum7 (bands from red to magenta).
            _ if k.len() == 4 && k[3..].parse::<usize>().is_ok_and(|i| i < 8) => {
                let i: usize = k[3..].parse().unwrap();
                match &k[..3] {
                    "hue" => edits.hsl.hue[i] = v,
                    "sat" => edits.hsl.saturation[i] = v,
                    "lum" => edits.hsl.luminance[i] = v,
                    _ => panic!("unknown edit {k}"),
                }
            }
            _ => panic!("unknown edit {k}"),
        }
    }
    let (uw, uh) = src.upright();
    edits.crop.fit_inside(uw, uh, edits.lens.distortion);
    // REVELA_TAMANHO=<px> fits the picture in a smaller square, for quick measuring.
    let most = std::env::var("REVELA_TAMANHO").map_or((2560, 1440), |v| {
        let n = v.parse().unwrap();
        (n, n)
    });
    let (w, h) = src.fit_crop(&edits.crop, most.0, most.1);
    let chosen = edits.look.as_ref().and_then(|c| {
        drawn
            .iter()
            .find(|l| l.id == c.id)
            .map(|l| (&l.edits, c.intensity))
    });
    let develop = |e: &revela_ajustes::Edits| match chosen {
        Some((look, intensity)) => r.develop_with_look(&src, e, look, intensity, w, h).unwrap(),
        None => r.develop(&src, e, w, h).unwrap(),
    };
    let px = develop(&edits);
    let first = t.elapsed();
    let px2 = develop(&edits);
    let again = t.elapsed() - first;
    assert_eq!(px, px2);
    if std::env::var_os("REVELA_SEM_16").is_some() {
        image::RgbaImage::from_raw(w, h, px).unwrap().save(&a[2]).unwrap();
        return;
    }
    assert!(
        chosen.is_none(),
        "a look from lookfile= develops at 8 bits only: set REVELA_SEM_16"
    );
    // The export path: full size, 16 bits.
    let t16 = std::time::Instant::now();
    let (fw, fh) = src.fit_crop(&edits.crop, u32::MAX, u32::MAX);
    let full = r.develop16(&src, &edits, fw, fh).unwrap();
    println!("full size {fw}x{fh} at 16 bits in {:?}", t16.elapsed());
    let mut big = a[2].clone();
    big.insert_str(big.len() - 4, "-16");
    image::ImageBuffer::<image::Rgba<u16>, _>::from_raw(fw, fh, full)
        .unwrap()
        .save(&big)
        .unwrap();
    image::RgbaImage::from_raw(w, h, px).unwrap().save(&a[2]).unwrap();
    println!(
        "base exposure {:+.2}, {}x{}: open {:?}, GPU ready {:?}, upload {:?}, first develop {:?}, develop again {again:?} at {w}x{h}",
        src.base_exposure,
        photo.width,
        photo.height,
        opened,
        gpu - opened,
        up - gpu,
        first - up
    );
}
