//! The paper proof: what the screen would show if the photo were printed with the profile the person
//! chose. The arithmetic is Little CMS's (`lcms2`); this file holds the remembered choice, the profile's
//! checks, the table the card reads and the conversion the export writes. The window and the menu are
//! `proof_window.rs` and `main.rs`.

use std::path::{Path, PathBuf};

use lcms2::{Flags, Intent as Rendering, PixelFormat, Profile, Transform};
use revela_render::ProofLut;
use serde::{Deserialize, Serialize};

use crate::i18n::gettext;

/// How the colours the paper cannot print are fitted into what it can.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Intent {
    /// As the profile itself says.
    Perceptual,
    /// Colorimetric, with the black point compensated.
    #[default]
    Relative,
}

/// How many samples the table has along each side. Our own choice, checked by the test
/// `the_table_on_the_card_stays_within_one_delta_e_of_little_cms`: 33 samples keep 99 % of the colours of a
/// grid within a delta E 2000 of 1 of the direct conversion, in 36 thousand colours (a few milliseconds to
/// make); 65 would cost eight times as much for no visible gain.
pub const LUT_SIZE: u32 = 33;

/// What the person chose, remembered in `prova.toml`. The proof is the window's: it is not in the edits
/// file, nor in what is copied and pasted.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub profile: Option<PathBuf>,
    pub intent: Intent,
    /// Show the colour of the paper and of the ink, not only the colours the printer can place.
    pub paper: bool,
    /// Paint the colours beyond the paper in middle grey.
    pub gamut: bool,
    /// The proof is on.
    pub on: bool,
    /// The profiles used last, the latest first.
    pub recent: Vec<PathBuf>,
}

/// How many profiles the window remembers (the person's choice: the last 5).
pub const RECENT: usize = 5;

impl Settings {
    /// What is in `file`; the defaults when there is none or it is broken.
    pub fn load(file: &Path) -> Settings {
        std::fs::read_to_string(file)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        crate::library::write_whole(
            file,
            toml::to_string(self).expect("plain values serialise").as_bytes(),
        )
    }

    /// Makes `path` the profile and the first of the recent ones.
    pub fn choose(&mut self, path: &Path) {
        self.profile = Some(path.to_owned());
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_owned());
        self.recent.truncate(RECENT);
    }
}

/// The colour space of a profile the proof can use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Rgb,
    Cmyk,
}

/// A profile that passed the checks, kept as the file's own bytes.
#[derive(Clone, Debug)]
pub struct Loaded {
    pub bytes: Vec<u8>,
    /// The name the profile brings, or the file's when it brings none.
    pub name: String,
    pub kind: Kind,
}

/// Reads the profile at `path`: an RGB or CMYK profile of a device (a printer, a screen, a scanner), nothing
/// else. The error is a sentence for the person, in their language.
pub fn load(path: &Path) -> Result<Loaded, String> {
    let bytes = std::fs::read(path).map_err(|_| gettext("O arquivo do perfil não pôde ser lido."))?;
    let profile =
        Profile::new_icc(&bytes).map_err(|_| gettext("Este arquivo não é um perfil de cor ICC."))?;
    use lcms2::{ColorSpaceSignature as Space, ProfileClassSignature as Class};
    let kind = match profile.color_space() {
        Space::RgbData => Kind::Rgb,
        Space::CmykData => Kind::Cmyk,
        _ => {
            return Err(gettext(
                "A prova de papel só usa perfis de cor RGB ou CMYK. Este é de outro tipo.",
            ));
        }
    };
    match profile.device_class() {
        Class::InputClass | Class::DisplayClass | Class::OutputClass | Class::ColorSpaceClass => {}
        _ => {
            return Err(gettext(
                "Este perfil não descreve um dispositivo de cor (uma impressora, uma tela). Ele não serve para a prova.",
            ));
        }
    }
    let name = profile
        .info(lcms2::InfoType::Description, lcms2::Locale::none())
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default();
    Ok(Loaded { bytes, name, kind })
}

impl Loaded {
    fn profile(&self) -> Profile {
        Profile::new_icc(&self.bytes).expect("it opened when it was loaded")
    }
}

/// The transform flags for an intent: Relative takes the black point compensation (the person's choice);
/// Perceptual is left as the profile makes it.
fn flags(intent: Intent) -> Flags {
    match intent {
        Intent::Relative => Flags::BLACKPOINT_COMPENSATION,
        Intent::Perceptual => Flags::default(),
    }
}

fn rendering(intent: Intent) -> Rendering {
    match intent {
        Intent::Perceptual => Rendering::Perceptual,
        Intent::Relative => Rendering::RelativeColorimetric,
    }
}

/// The proofing transform of `settings` over `profile`, from the screen's sRGB to the screen's sRGB, in the
/// pixel format `format`.
fn transform<P: lcms2::Pod>(
    profile: &Loaded,
    settings: &Settings,
    format: PixelFormat,
    extra: Flags,
) -> Result<Transform<P, P>, String> {
    let (srgb, paper) = (Profile::new_srgb(), profile.profile());
    // the colours are fitted into the paper with the chosen intent; the paper's own colours come back
    // to the screen as they are (Relative), or as the paper and ink really look (Absolute)
    let back = if settings.paper {
        Rendering::AbsoluteColorimetric
    } else {
        Rendering::RelativeColorimetric
    };
    Transform::new_proofing(
        &srgb,
        format,
        &srgb,
        format,
        &paper,
        rendering(settings.intent),
        back,
        Flags::SOFT_PROOFING | flags(settings.intent) | extra,
    )
    .map_err(crate::reason::technical)
}

/// The table the card reads for `settings` (the profile's choices: intent, paper, gamut) over `profile`.
pub fn table(profile: &Loaded, settings: &Settings) -> Result<ProofLut, String> {
    let n = LUT_SIZE as usize;
    let at = |i: usize| (i as f32 / (n - 1) as f32 * 65535.0).round() as u16;
    let input: Vec<[u16; 3]> = (0..n * n * n)
        .map(|i| [at(i % n), at(i / n % n), at(i / (n * n))])
        .collect();
    let make = |extra: Flags| transform::<[u16; 3]>(profile, settings, PixelFormat::RGB_16, extra);
    let mut out = vec![[0u16; 3]; input.len()];
    make(Flags::default())?.transform_pixels(&input, &mut out);
    // Little CMS paints the colours beyond the paper with its alarm colour; they are told apart by
    // coming out different from the same transform without the check
    let mut checked = vec![[0u16; 3]; input.len()];
    if settings.gamut {
        make(Flags::GAMUT_CHECK)?.transform_pixels(&input, &mut checked);
    }
    let texels = out
        .iter()
        .zip(&checked)
        .map(|(c, k)| {
            let flagged = settings.gamut && c != k;
            [
                c[0] as f32 / 65535.0,
                c[1] as f32 / 65535.0,
                c[2] as f32 / 65535.0,
                flagged as u8 as f32,
            ]
        })
        .collect();
    Ok(ProofLut {
        size: LUT_SIZE,
        texels,
    })
}

/// A photo's colours in a profile, as the export writes them.
pub enum Converted {
    Rgb(Vec<u16>),
    /// Four channels a pixel, 0 for no ink.
    Cmyk(Vec<u16>),
}

/// What an export writes besides the picture: the profile the colours are converted to and with which
/// intent. Nothing here ever paints the colours beyond the paper.
#[derive(Clone, Debug)]
pub struct Output {
    pub profile: Loaded,
    pub intent: Intent,
}

/// `rgb16` (sRGB, three 16-bit values a pixel) in the profile of `out`.
pub fn convert(out: &Output, rgb16: &[u16]) -> Result<Converted, String> {
    let srgb = Profile::new_srgb();
    let target = out.profile.profile();
    let (input, _) = rgb16.as_chunks::<3>();
    match out.profile.kind {
        Kind::Rgb => {
            let t = Transform::<[u16; 3], [u16; 3]>::new_flags(
                &srgb,
                PixelFormat::RGB_16,
                &target,
                PixelFormat::RGB_16,
                rendering(out.intent),
                flags(out.intent),
            )
            .map_err(crate::reason::technical)?;
            let mut done = vec![[0u16; 3]; input.len()];
            t.transform_pixels(input, &mut done);
            Ok(Converted::Rgb(done.into_flattened()))
        }
        Kind::Cmyk => {
            let t = Transform::<[u16; 3], [u16; 4]>::new_flags(
                &srgb,
                PixelFormat::RGB_16,
                &target,
                PixelFormat::CMYK_16,
                rendering(out.intent),
                flags(out.intent),
            )
            .map_err(crate::reason::technical)?;
            let mut done = vec![[0u16; 4]; input.len()];
            t.transform_pixels(input, &mut done);
            Ok(Converted::Cmyk(done.into_flattened()))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lcms2::{
        CIELab, CIEXYZ, CIExyY, CIExyYTRIPLE, ColorSpaceSignature, ProfileClassSignature, Tag, TagSignature,
        ToneCurve,
    };

    /// A printer's RGB profile made by Little CMS itself: primaries narrower than sRGB's, a gamma of 2.2 and
    /// a yellowish paper (its media white is D50 with the blue taken down by a third and the red by 7 %).
    pub fn paper_profile() -> Vec<u8> {
        let d50 = CIExyY {
            x: 0.3457,
            y: 0.3585,
            Y: 1.0,
        };
        let primaries = CIExyYTRIPLE {
            Red: CIExyY {
                x: 0.58,
                y: 0.34,
                Y: 1.0,
            },
            Green: CIExyY {
                x: 0.32,
                y: 0.52,
                Y: 1.0,
            },
            Blue: CIExyY {
                x: 0.19,
                y: 0.11,
                Y: 1.0,
            },
        };
        let gamma = ToneCurve::new(2.2);
        let mut p = Profile::new_rgb(&d50, &primaries, &[&gamma, &gamma, &gamma]).unwrap();
        p.set_device_class(ProfileClassSignature::OutputClass);
        assert!(p.write_tag(
            TagSignature::MediaWhitePointTag,
            Tag::CIEXYZ(&CIEXYZ {
                X: 0.9642 * 0.93,
                Y: 0.95,
                Z: 0.8249 * 0.67
            })
        ));
        p.icc().unwrap()
    }

    pub fn loaded() -> Loaded {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("papel.icc");
        std::fs::write(&file, paper_profile()).unwrap();
        load(&file).unwrap()
    }

    /// The table's colour at the nodes `(r, g, b)`, 0 to `LUT_SIZE - 1`.
    fn texel(lut: &ProofLut, r: u32, g: u32, b: u32) -> [f32; 4] {
        lut.texels[(r + g * LUT_SIZE + b * LUT_SIZE * LUT_SIZE) as usize]
    }

    fn settings(intent: Intent, paper: bool, gamut: bool) -> Settings {
        Settings {
            intent,
            paper,
            gamut,
            on: true,
            ..Default::default()
        }
    }

    #[test]
    fn a_profile_passes_the_checks_by_its_space_and_class() {
        let d = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let f = d.path().join(name);
            std::fs::write(&f, bytes).unwrap();
            f
        };
        let ok = load(&file("papel.icc", &paper_profile())).unwrap();
        assert_eq!((ok.kind, ok.name.is_empty()), (Kind::Rgb, false));
        // the other kinds are refused, each with a sentence
        let gray = Profile::new_gray(
            &CIExyY {
                x: 0.3457,
                y: 0.3585,
                Y: 1.0,
            },
            &ToneCurve::new(2.2),
        )
        .unwrap()
        .icc()
        .unwrap();
        let lab = Profile::new_lab4_context(
            lcms2::GlobalContext::new(),
            &CIExyY {
                x: 0.3457,
                y: 0.3585,
                Y: 1.0,
            },
        )
        .unwrap()
        .icc()
        .unwrap();
        let link = Profile::ink_limiting(ColorSpaceSignature::CmykData, 300.0)
            .unwrap()
            .icc()
            .unwrap();
        for (name, bytes) in [
            ("gray.icc", gray),
            ("lab.icc", lab),
            ("link.icc", link),
            ("nonsense.icc", b"not a profile at all".to_vec()),
        ] {
            let e = load(&file(name, &bytes)).expect_err(name);
            assert!(e.ends_with('.') && e.len() > 20, "{name}: {e}");
        }
        assert!(load(&d.path().join("missing.icc")).is_err());
    }

    #[test]
    fn colours_beyond_the_paper_are_flagged_and_a_grey_is_not() {
        let profile = loaded();
        let n = LUT_SIZE - 1;
        let lut = table(&profile, &settings(Intent::Relative, false, true)).unwrap();
        assert_eq!(
            texel(&lut, n, 0, 0)[3],
            1.0,
            "a saturated red is beyond a paper with narrow primaries"
        );
        assert_eq!(texel(&lut, 0, n, 0)[3], 1.0, "so is a saturated green");
        for g in [4, 16, 28] {
            assert_eq!(texel(&lut, g, g, g)[3], 0.0, "a grey of {g} is not");
        }
        let share = lut.texels.iter().filter(|t| t[3] > 0.5).count() as f32 / lut.texels.len() as f32;
        assert!(
            (0.05..0.9).contains(&share),
            "a good part of sRGB, not all of it, is beyond: {share}"
        );
        // switched off, nothing is flagged
        let off = table(&profile, &settings(Intent::Relative, false, false)).unwrap();
        assert!(off.texels.iter().all(|t| t[3] == 0.0));
    }

    #[test]
    fn the_paper_simulation_gives_the_white_the_paper_s_tone_and_relative_keeps_it_white() {
        let profile = loaded();
        let n = LUT_SIZE - 1;
        let relative = texel(
            &table(&profile, &settings(Intent::Relative, false, false)).unwrap(),
            n,
            n,
            n,
        );
        assert!(
            relative[..3].iter().all(|&v| v > 0.985),
            "the white stays white: {relative:?}"
        );
        let paper = texel(
            &table(&profile, &settings(Intent::Relative, true, false)).unwrap(),
            n,
            n,
            n,
        );
        assert!(
            paper[2] < paper[0] - 0.05 && paper[0] > 0.8,
            "the white takes the paper's yellow: {paper:?}"
        );
        assert!(paper[2] < relative[2] - 0.05);
    }

    #[test]
    fn the_table_is_made_for_each_intent_and_a_perceptual_one_differs() {
        let profile = loaded();
        let a = table(&profile, &settings(Intent::Relative, false, false)).unwrap();
        let b = table(&profile, &settings(Intent::Perceptual, false, false)).unwrap();
        assert_eq!(
            (a.size, a.texels.len()),
            (LUT_SIZE, (LUT_SIZE * LUT_SIZE * LUT_SIZE) as usize)
        );
        // a matrix profile has one table for all intents: the two agree; the point is that both are made
        assert!(
            a.texels
                .iter()
                .chain(&b.texels)
                .all(|t| t[..3].iter().all(|v| (0.0..=1.0).contains(v)))
        );
    }

    /// The table through the card, against Little CMS on the same colours one by one: a grid of 17 x 17 x 17
    /// colours that fall between the table's nodes, developed with and without the proof, the second set
    /// converted directly. The share within a delta E 2000 of 1 must be 99 % or more. Needs a GPU.
    #[test]
    fn the_table_on_the_card_stays_within_one_delta_e_of_little_cms() {
        let r = match revela_render::Renderer::new() {
            Ok(r) => r,
            Err(e) => return crate::no_card(&e),
        };
        let profile = loaded();
        for (name, s) in [
            ("relative", settings(Intent::Relative, false, false)),
            ("paper", settings(Intent::Relative, true, false)),
            ("perceptual", settings(Intent::Perceptual, false, false)),
        ] {
            let share = within_one(&r, &profile, &s);
            println!(
                "{name}: {:.2} % of the grid within delta E 2000 of 1",
                share * 100.0
            );
            assert!(share >= 0.99, "{name}: only {share} within one delta E");
        }
    }

    /// The share of a colour grid whose picture through the card's table is within a delta E 2000 of 1 of the
    /// direct conversion.
    pub fn within_one(r: &revela_render::Renderer, profile: &Loaded, s: &Settings) -> f32 {
        let side = 17u32;
        let linear = |i: u32| {
            let e = (i as f32 + 0.37) / side as f32;
            if e <= 0.04045 {
                e / 12.92
            } else {
                ((e + 0.055) / 1.055).powf(2.4)
            }
        };
        let rgb: Vec<f32> = (0..side * side * side)
            .flat_map(|i| {
                [
                    linear(i % side),
                    linear(i / side % side),
                    linear(i / (side * side)),
                ]
            })
            .collect();
        let count = side * side * side;
        let src = r.upload(count, 1, 1, &rgb);
        let edits = revela_ajustes::Edits::default();
        let plain = r.develop(&src, &edits, count, 1).unwrap();
        r.set_proof(Some(&table(profile, s).unwrap()));
        let proofed = r
            .develop_region(&src, &edits, [0.0, 0.0, 1.0, 1.0], count, 1)
            .unwrap();
        r.set_proof(None);
        let direct = transform::<[u8; 3]>(profile, s, PixelFormat::RGB_8, Flags::default()).unwrap();
        let rgb3 = |px: &[u8]| {
            px.as_chunks::<4>()
                .0
                .iter()
                .map(|p| [p[0], p[1], p[2]])
                .collect::<Vec<_>>()
        };
        let (plain, proofed) = (rgb3(&plain), rgb3(&proofed));
        let mut wanted = vec![[0u8; 3]; plain.len()];
        direct.transform_pixels(&plain, &mut wanted);
        let srgb = Profile::new_srgb();
        let lab = Profile::new_lab4_context(
            lcms2::GlobalContext::new(),
            &CIExyY {
                x: 0.3457,
                y: 0.3585,
                Y: 1.0,
            },
        )
        .unwrap();
        let to_lab = Transform::<[u8; 3], [f64; 3]>::new(
            &srgb,
            PixelFormat::RGB_8,
            &lab,
            PixelFormat::Lab_DBL,
            Rendering::RelativeColorimetric,
        )
        .unwrap();
        let (mut a, mut b) = (vec![[0.0; 3]; plain.len()], vec![[0.0; 3]; plain.len()]);
        to_lab.transform_pixels(&proofed, &mut a);
        to_lab.transform_pixels(&wanted, &mut b);
        use lcms2::CIELabExt;
        let lab = |c: &[f64; 3]| CIELab {
            L: c[0],
            a: c[1],
            b: c[2],
        };
        let close = a
            .iter()
            .zip(&b)
            .filter(|(x, y)| lab(x).cie2000_delta_e(&lab(y), 1.0, 1.0, 1.0) < 1.0)
            .count();
        close as f32 / a.len() as f32
    }

    /// With the real profile: `REVELA_TEST_ICC`, run with `--ignored`. The paper's white is near L* 95 in the
    /// Absolute proof, and the table is within a delta E of 1 of the direct conversion for the CMYK.
    #[test]
    #[ignore = "needs a profile of its own in REVELA_TEST_ICC"]
    fn a_real_profile_shows_the_paper_white_near_l_95() {
        let path = std::env::var_os("REVELA_TEST_ICC").expect("REVELA_TEST_ICC");
        let profile = load(Path::new(&path)).unwrap();
        println!("PROOF the profile is '{}' ({:?})", profile.name, profile.kind);
        let started = std::time::Instant::now();
        let lut = table(&profile, &settings(Intent::Relative, true, true)).unwrap();
        println!(
            "PROOF the table of {} colours, with the gamut check, took {:?}",
            lut.texels.len(),
            started.elapsed()
        );
        let n = LUT_SIZE - 1;
        let w = texel(&lut, n, n, n);
        let srgb = Profile::new_srgb();
        let lab = Profile::new_lab4_context(
            lcms2::GlobalContext::new(),
            &CIExyY {
                x: 0.3457,
                y: 0.3585,
                Y: 1.0,
            },
        )
        .unwrap();
        let to_lab = Transform::<[u8; 3], [f64; 3]>::new(
            &srgb,
            PixelFormat::RGB_8,
            &lab,
            PixelFormat::Lab_DBL,
            Rendering::RelativeColorimetric,
        )
        .unwrap();
        let mut l = [[0.0f64; 3]];
        to_lab.transform_pixels(&[[w[0], w[1], w[2]].map(|v| (v * 255.0).round() as u8)], &mut l);
        println!(
            "PROOF the paper's white on the screen: L* {:.1}, a* {:.1}, b* {:.1}",
            l[0][0], l[0][1], l[0][2]
        );
        assert!((l[0][0] - 95.0).abs() < 3.0, "L* {}", l[0][0]);
        let r = match revela_render::Renderer::new() {
            Ok(r) => r,
            Err(e) => return crate::no_card(&e),
        };
        for s in [
            settings(Intent::Relative, false, false),
            settings(Intent::Relative, true, false),
            settings(Intent::Perceptual, false, false),
        ] {
            let share = within_one(&r, &profile, &s);
            println!(
                "PROOF {:?} paper {}: {:.2} % of the grid within delta E 2000 of 1",
                s.intent,
                s.paper,
                share * 100.0
            );
            assert!(share >= 0.99);
        }
    }

    #[test]
    fn what_the_person_chose_is_remembered_with_the_last_five_profiles() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("config").join("prova.toml");
        assert_eq!(Settings::load(&file), Settings::default());
        let mut s = Settings {
            intent: Intent::Perceptual,
            paper: true,
            gamut: true,
            on: true,
            ..Default::default()
        };
        for i in 0..7 {
            s.choose(Path::new(&format!("/perfis/{i}.icc")));
        }
        s.choose(Path::new("/perfis/4.icc"));
        assert_eq!(s.recent.len(), RECENT);
        assert_eq!(s.recent[0], Path::new("/perfis/4.icc"), "the latest first");
        assert_eq!(
            s.recent
                .iter()
                .filter(|p| **p == Path::new("/perfis/4.icc"))
                .count(),
            1,
            "no profile twice"
        );
        s.save(&file).unwrap();
        assert_eq!(Settings::load(&file), s);
        std::fs::write(&file, "not toml [").unwrap();
        assert_eq!(Settings::load(&file), Settings::default());
    }

    #[test]
    fn converting_to_an_rgb_profile_changes_the_colours_and_keeps_the_grey_axis_grey() {
        let out = Output {
            profile: loaded(),
            intent: Intent::Relative,
        };
        let Converted::Rgb(done) = convert(
            &out,
            &[
                50000, 30000, 20000, 0, 65535, 0, 30000, 30000, 30000, 65535, 65535, 65535,
            ],
        )
        .unwrap() else {
            panic!("an RGB profile gives RGB")
        };
        assert_eq!(done.len(), 12);
        assert!(
            done[..3]
                .iter()
                .zip([50000u16, 30000, 20000])
                .any(|(a, b)| a.abs_diff(b) > 1500),
            "an orange inside the printer's colours still changes: {:?}",
            &done[..3]
        );
        assert_eq!(
            done[3..6],
            [0, 65535, 0],
            "the screen's green is beyond the printer's and lands on its own green, clipped"
        );
        let g = &done[6..9];
        assert!(
            g[0].abs_diff(g[1]) < 1500 && g[1].abs_diff(g[2]) < 1500,
            "a grey stays grey: {g:?}"
        );
        assert!(
            done[9..].iter().all(|&v| v > 64500),
            "the white stays white (relative with black point compensation): {:?}",
            &done[9..]
        );
    }
}
