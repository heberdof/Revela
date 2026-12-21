//! The sections of the Edits, as the develop panel groups them: what copying and pasting edits and the
//! presets carry from one photo to another, one section at a time.

use crate::Edits;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Section {
    Light,
    Colour,
    Curve,
    Hsl,
    Grading,
    Detail,
    /// The lens: the camera's correction, distortion, the lens's vignette and the fringes.
    Lens,
    Effects,
    Look,
    /// Crop and straighten, with the quarter turns and the mirror.
    Crop,
    /// The masks, with their ranges and local adjustments.
    Masks,
    /// The healing corrections: they belong to one photo's own blemishes, so they are not ticked at first.
    Healing,
}

impl Section {
    /// In the order of the panel.
    pub const ALL: [Section; 12] = [
        Section::Light,
        Section::Colour,
        Section::Curve,
        Section::Hsl,
        Section::Grading,
        Section::Detail,
        Section::Lens,
        Section::Effects,
        Section::Look,
        Section::Crop,
        Section::Masks,
        Section::Healing,
    ];

    /// What the list of sections has ticked the first time: everything but the crop and the healing,
    /// which almost always belong to one photo alone.
    pub fn ticked_at_first(self) -> bool {
        !matches!(self, Section::Crop | Section::Healing)
    }

    /// Gives `to` this section of `from`, and leaves the rest of `to` as it is.
    pub fn carry(self, from: &Edits, to: &mut Edits) {
        match self {
            Section::Light => {
                (to.exposure, to.contrast, to.highlights, to.shadows, to.whites, to.blacks) =
                    (from.exposure, from.contrast, from.highlights, from.shadows, from.whites, from.blacks)
            }
            Section::Colour => {
                (to.temperature, to.tint, to.vibrance, to.saturation, to.monochrome) =
                    (from.temperature, from.tint, from.vibrance, from.saturation, from.monochrome)
            }
            Section::Curve => to.curves = from.curves.clone(),
            Section::Hsl => to.hsl = from.hsl,
            Section::Grading => to.grading = from.grading,
            Section::Detail => to.detail = from.detail,
            Section::Lens => to.lens = from.lens,
            Section::Effects => (to.grain, to.vignette) = (from.grain, from.vignette),
            Section::Look => to.look = from.look.clone(),
            Section::Crop => to.crop = from.crop,
            Section::Masks => to.masks = from.masks.clone(),
            Section::Healing => to.healing = from.healing.clone(),
        }
    }
}

/// `to` with the `sections` of `from`.
pub fn paste(from: &Edits, to: &Edits, sections: &[Section]) -> Edits {
    let mut out = to.clone();
    for s in sections {
        s.carry(from, &mut out);
    }
    out
}

/// Does not compile when the Edits gain a field: give the new field a section in `carry`, then add it here.
#[allow(dead_code)]
fn every_field_has_a_section(e: Edits) {
    let Edits {
        exposure: _,
        contrast: _,
        saturation: _,
        highlights: _,
        shadows: _,
        whites: _,
        blacks: _,
        temperature: _,
        tint: _,
        vibrance: _,
        monochrome: _,
        look: _,
        curves: _,
        crop: _,
        hsl: _,
        grading: _,
        grain: _,
        vignette: _,
        detail: _,
        lens: _,
        masks: _,
        healing: _,
    } = e;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Crop, Curve, Curves, LookChoice};

    fn edited() -> Edits {
        let mut e = Edits {
            exposure: 0.5,
            contrast: 0.1,
            highlights: -0.2,
            shadows: 0.3,
            whites: 0.1,
            blacks: -0.1,
            temperature: 0.2,
            tint: -0.1,
            vibrance: 0.4,
            saturation: 0.2,
            monochrome: 1.0,
            look: Some(LookChoice { id: "mel".into(), intensity: 0.7 }),
            curves: Curves { all: Curve(vec![[0.0, 0.1], [1.0, 0.9]]), ..Default::default() },
            crop: Crop { angle: 3.0, turns: 1, mirror: true, vertical: 0.2, horizontal: -0.1, scale: 1.1, aspect: 0.3, guide_count: 1, guides: [[0.1, 0.2, 0.3, 0.9], [0.0; 4], [0.0; 4], [0.0; 4]], ..Default::default() },
            ..Default::default()
        };
        e.hsl.saturation[2] = 0.5;
        e.grading.shadows.strength = 0.4;
        e.detail.sharpening = 0.6;
        e.lens = crate::Lens { camera: true, distortion: 0.2, vignette: 0.3, midpoint: 0.4, purple: 0.5, green: 0.1 };
        e.grain.amount = 0.3;
        e.vignette.amount = -0.4;
        e.masks = vec![crate::Mask { name: "Radial 1".into(), adjust: crate::Local { exposure: 0.5, ..Default::default() }, ..Default::default() }];
        e.healing = vec![crate::Correction { points: vec![[0.4, 0.4]], source: [0.6, 0.4], ..Default::default() }];
        e
    }

    #[test]
    fn every_section_together_carries_the_whole_edits() {
        assert_eq!(paste(&edited(), &Edits::default(), &Section::ALL), edited());
    }

    #[test]
    fn each_section_carries_only_its_own_part() {
        for s in Section::ALL {
            let once = paste(&edited(), &Edits::default(), &[s]);
            assert_ne!(once, Edits::default(), "{s:?} carried nothing");
            let others: Vec<_> = Section::ALL.into_iter().filter(|&o| o != s).collect();
            let rest = paste(&edited(), &Edits::default(), &others);
            // the section and all the others together give everything, and none of them overlaps
            assert_eq!(paste(&once, &rest, &[s]), edited(), "{s:?}");
            assert_eq!(paste(&rest, &Edits::default(), &[s]), Edits::default(), "{s:?} overlaps another section");
        }
    }

    #[test]
    fn the_crop_and_the_healing_are_not_ticked_at_first() {
        let ticked: Vec<_> = Section::ALL.into_iter().filter(|s| s.ticked_at_first()).collect();
        assert_eq!(ticked.len(), 10);
        assert!(!ticked.contains(&Section::Crop) && !ticked.contains(&Section::Healing));
    }

    #[test]
    fn what_is_not_pasted_stays() {
        let mine = Edits { exposure: -1.0, crop: Crop { angle: -2.0, ..Default::default() }, ..Default::default() };
        let out = paste(&edited(), &mine, &[Section::Colour, Section::Look]);
        assert_eq!((out.exposure, out.crop.angle), (-1.0, -2.0));
        assert_eq!((out.temperature, out.look), (0.2, edited().look));
    }
}

#[cfg(test)]
mod perspective_tests {
    use super::*;
    use crate::Crop;

    #[test]
    fn the_perspective_travels_with_the_crop_section_only() {
        let from = Edits { crop: Crop { vertical: 0.4, horizontal: 0.2, ..Default::default() }, ..Default::default() };
        let without_crop: Vec<_> = Section::ALL.into_iter().filter(|s| *s != Section::Crop).collect();
        assert_eq!(paste(&from, &Edits::default(), &without_crop).crop, Crop::default());
        assert_eq!(paste(&from, &Edits::default(), &[Section::Crop]).crop.vertical, 0.4);
    }

    #[test]
    fn the_lens_is_ticked_at_first() {
        assert!(Section::Lens.ticked_at_first());
    }
}
