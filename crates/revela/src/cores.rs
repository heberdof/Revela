//! The coloured tracks: a slider that moves a colour shows, along its track, the colours it moves
//! through. Temperature runs from the sky blue to the gold of KoemaOS; Tint from green to magenta; each
//! HSL band shows its own colour as the chosen property changes it; a grading hue shows every hue.
//! The colours are built in OKLCH, at one lightness and chroma of our own choosing, so no colour of a
//! track looks brighter than the others.

use std::fmt::Write;

/// Lightness and chroma of the colours on a track: our own design, light enough to read on both themes.
const L: f32 = 0.70;
const C: f32 = 0.13;
/// How far the HSL Hue control turns a colour, in degrees: the turn of the development (HSL_TURN).
const HSL_TURN: f32 = 30.0;
/// The ends of Temperature: the sky blue (azul-céu) and the gold (dourado) of the KoemaOS palette.
const COOL: (u8, u8, u8) = (0x4c, 0x95, 0xe0);
const WARM: (u8, u8, u8) = (0xd9, 0xa8, 0x4a);

fn rgb(l: f32, c: f32, h: f32) -> (u8, u8, u8) {
    let [r, g, b] = revela_render::oklch_to_srgb(l, c, h.rem_euclid(360.0));
    let to = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    (to(r), to(g), to(b))
}

fn track(class: &str, stops: &[(u8, u8, u8)]) -> String {
    let stops: Vec<String> = stops
        .iter()
        .map(|(r, g, b)| format!("rgb({r}, {g}, {b})"))
        .collect();
    format!(
        ".revela scale.{class} trough {{ background-image: linear-gradient(to right, {}); }}\n",
        stops.join(", ")
    )
}

/// The class a slider of one HSL band carries, for the property shown (0 hue, 1 saturation,
/// 2 luminance).
pub fn hsl_class(property: u32, band: usize) -> String {
    format!("hsl-{}-{band}", ["h", "s", "l"][property.min(2) as usize])
}

/// The rules of every coloured track.
pub fn css() -> String {
    let grey = rgb(L, 0.0, 0.0);
    let mut out = String::new();
    out += &track("cor-temperatura", &[COOL, grey, WARM]);
    // green and magenta: the OKLab hues of the two ends of the tint axis
    out += &track("cor-matiz", &[rgb(L, C, 145.0), grey, rgb(L, C, 330.0)]);
    for (band, centre) in revela_render::band_centres().into_iter().enumerate() {
        let hues: Vec<_> = [-1.0, -0.5, 0.0, 0.5, 1.0]
            .iter()
            .map(|t| rgb(L, C, centre + t * HSL_TURN))
            .collect();
        out += &track(&hsl_class(0, band), &hues);
        out += &track(
            &hsl_class(1, band),
            &[grey, rgb(L, C, centre), rgb(L, C * 1.6, centre)],
        );
        out += &track(
            &hsl_class(2, band),
            &[
                rgb(0.40, C, centre),
                rgb(L, C, centre),
                rgb(0.90, C * 0.6, centre),
            ],
        );
    }
    let wheel: Vec<_> = (0..=12).map(|i| rgb(L, C, i as f32 * 30.0)).collect();
    out += &track("cor-roda", &wheel);
    let _ = writeln!(out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_coloured_slider_has_its_track() {
        let css = css();
        for class in ["cor-temperatura", "cor-matiz", "cor-roda"] {
            assert!(css.contains(&format!("scale.{class} trough")), "{class}");
        }
        for property in 0..3 {
            for band in 0..8 {
                assert!(css.contains(&format!("scale.{} trough", hsl_class(property, band))));
            }
        }
    }

    #[test]
    fn the_hue_track_of_a_band_passes_through_its_own_colour() {
        let red = revela_render::band_centres()[0];
        let (r, g, b) = rgb(L, C, red);
        assert!(r > g && r > b, "the red band's middle is red: {r} {g} {b}");
    }
}
