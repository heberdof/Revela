//! Pasting edits into many photos at once, and giving every photo its old edits back; and the choice of
//! sections the person made last, kept in a small file.

use std::path::Path;

use crate::{Edits, EditsFile, Section};

#[derive(serde::Serialize, serde::Deserialize)]
struct Choice {
    sections: Vec<Section>,
}

/// The sections ticked the last time the list was used; the first-time choice when there was none or
/// the file is broken or empty.
pub fn load_choice(file: &Path) -> Vec<Section> {
    let chosen = std::fs::read_to_string(file)
        .ok()
        .and_then(|t| toml::from_str::<Choice>(&t).ok())
        .map(|c| c.sections);
    match chosen {
        Some(s) if !s.is_empty() => Section::ALL.into_iter().filter(|x| s.contains(x)).collect(),
        _ => Section::ALL.into_iter().filter(|s| s.ticked_at_first()).collect(),
    }
}

pub fn save_choice(file: &Path, sections: &[Section]) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(
        file,
        toml::to_string(&Choice {
            sections: sections.to_vec(),
        })
        .expect("a list serialises"),
    )
}

/// A photo that took a paste.
#[derive(Debug)]
pub struct Pasted {
    pub file: EditsFile,
    /// The edits it had before.
    pub before: Edits,
    /// It has them in the data folder, because the photo's own refused.
    pub in_data: bool,
}

/// Gives the photo the `sections` of `from`, written through its edits file (the marks stay). `None` when it was left alone:
/// edits that cannot be read (kept as they are) or a file that cannot be written.
pub fn paste_onto(photo: &Path, data: &Path, from: &Edits, sections: &[Section]) -> Option<Pasted> {
    let file = EditsFile::new(photo, data);
    let before = file.load().ok()?.unwrap_or_default();
    let went = file.save_unseen(&crate::paste(from, &before, sections)).ok()?;
    Some(Pasted {
        in_data: file.is_in_data(went.as_ref()),
        file,
        before,
    })
}

/// Writes the photo's edits back as they were before a paste, with a copy of what was changed after it. False when they could
/// not be written.
pub fn give_back(file: &EditsFile, before: &Edits) -> bool {
    file.save_unseen(before).is_ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{History, Marks, Preset, load_presets, save_preset};
    use std::path::PathBuf;

    pub(crate) fn paste_into(
        photos: &[PathBuf],
        data: &Path,
        from: &Edits,
        sections: &[Section],
    ) -> Vec<Pasted> {
        let took = photos.iter().filter_map(|p| paste_onto(p, data, from, sections));
        took.collect()
    }

    pub(crate) fn restore(batch: &[Pasted]) -> usize {
        batch.iter().filter(|p| !give_back(&p.file, &p.before)).count()
    }

    fn copied() -> Edits {
        Edits {
            exposure: 0.7,
            temperature: 0.2,
            ..Default::default()
        }
    }

    #[test]
    fn the_last_choice_is_remembered() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("revela").join("copiar.toml");
        let first = load_choice(&file);
        assert_eq!(first.len(), 10);
        assert!(!first.contains(&Section::Crop), "no crop the first time");
        save_choice(&file, &[Section::Crop, Section::Light]).unwrap();
        assert_eq!(
            load_choice(&file),
            [Section::Light, Section::Crop],
            "in the order of the panel"
        );
        std::fs::write(&file, "not [ toml").unwrap();
        assert_eq!(load_choice(&file), first, "a broken file is no choice");
        std::fs::write(&file, "sections = []\n").unwrap();
        assert_eq!(load_choice(&file), first, "nothing ticked is no choice");
    }

    #[test]
    fn a_hundred_photos_take_a_paste_and_give_it_back_exactly() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let photos: Vec<PathBuf> = (0..100).map(|i| d.path().join(format!("p{i:03}.jpg"))).collect();
        let mut was = vec![];
        for (i, p) in photos.iter().enumerate() {
            let f = EditsFile::new(p, &data);
            // a third untouched, the rest each with their own light, a mark on every other one
            if i % 3 != 0 {
                f.save(&Edits {
                    exposure: i as f32 / 100.0,
                    contrast: -0.1,
                    ..Default::default()
                })
                .unwrap();
            }
            if i % 2 == 0 {
                f.save_marks(&Marks {
                    stars: 3,
                    ..Default::default()
                })
                .unwrap();
            }
            was.push(f.load_all().unwrap());
        }
        let batch = paste_into(&photos, &data, &copied(), &[Section::Colour]);
        assert_eq!(batch.len(), 100);
        for (p, (e0, m0)) in photos.iter().zip(&was) {
            let (e, m) = EditsFile::new(p, &data).load_all().unwrap();
            assert_eq!(e.temperature, 0.2);
            assert_eq!(
                (e.exposure, e.contrast),
                (e0.exposure, e0.contrast),
                "what was not copied stays"
            );
            assert_eq!(m, *m0, "the marks stay");
        }
        assert_eq!(restore(&batch), 0);
        for (p, was) in photos.iter().zip(&was) {
            assert_eq!(
                EditsFile::new(p, &data).load_all().unwrap(),
                *was,
                "{}",
                p.display()
            );
        }
    }

    #[test]
    fn what_was_changed_after_the_paste_has_a_copy_before_it_is_undone() {
        let d = tempfile::tempdir().unwrap();
        let (photo, data) = (d.path().join("a.jpg"), d.path().join("data"));
        let copy = d.path().join(".revela/a.jpg.revela.unread");
        let bright = |exposure: f32| Edits {
            exposure,
            ..Default::default()
        };
        let paste = || {
            paste_into(
                std::slice::from_ref(&photo),
                &data,
                &bright(0.5),
                &[Section::Light],
            )
        };
        let batch = paste();
        assert_eq!(restore(&batch), 0);
        assert!(!copy.exists(), "nothing but the paste went");
        let batch = paste();
        EditsFile::new(&photo, &data).save(&bright(0.6)).unwrap();
        assert_eq!(restore(&batch), 0);
        assert!(std::fs::read_to_string(&copy).unwrap().contains("exposure = 0.6"));
        assert_eq!(
            EditsFile::new(&photo, &data).load().unwrap().unwrap_or_default(),
            Edits::default()
        );
    }

    #[test]
    fn edits_that_cannot_be_read_are_left_as_they_are() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let (good, bad) = (d.path().join("a.jpg"), d.path().join("b.jpg"));
        std::fs::create_dir_all(d.path().join(crate::FOLDER)).unwrap();
        std::fs::write(d.path().join(crate::FOLDER).join("b.jpg.revela"), "not [ toml").unwrap();
        let batch = paste_into(&[good, bad], &data, &copied(), &[Section::Light]);
        assert_eq!(batch.len(), 1);
        assert_eq!(
            std::fs::read_to_string(d.path().join(crate::FOLDER).join("b.jpg.revela")).unwrap(),
            "not [ toml"
        );
    }

    #[test]
    fn on_the_open_photo_a_paste_and_a_preset_are_one_step_each() {
        let mine = Edits {
            saturation: 0.3,
            ..Default::default()
        };
        let mut h = History::new(mine.clone());
        h.set(crate::paste(&copied(), h.current(), &[Section::Light]));
        assert_eq!((h.current().exposure, h.current().saturation), (0.7, 0.3));
        let preset = Preset::new("Quente", &copied(), &[Section::Colour]);
        h.set(preset.apply(h.current()));
        assert_eq!(h.current().temperature, 0.2);
        assert!(h.undo() && h.current().temperature == 0.0 && h.current().exposure == 0.7);
        assert!(h.undo() && *h.current() == mine);
    }

    #[test]
    fn a_preset_is_renamed_in_its_file_and_deleted_alone() {
        let d = tempfile::tempdir().unwrap();
        let a = save_preset(d.path(), None, &Preset::new("Um", &copied(), &[Section::Light])).unwrap();
        let b = save_preset(
            d.path(),
            None,
            &Preset::new("Dois", &copied(), &[Section::Colour]),
        )
        .unwrap();
        let mut p = load_presets(d.path())
            .into_iter()
            .find(|(f, _)| *f == a)
            .unwrap()
            .1;
        p.name = "Primeiro".into();
        save_preset(d.path(), Some(&a), &p).unwrap();
        let names: Vec<_> = load_presets(d.path()).into_iter().map(|(_, p)| p.name).collect();
        assert_eq!(names, ["Dois", "Primeiro"]);
        std::fs::remove_file(&a).unwrap();
        let left = load_presets(d.path());
        assert_eq!((left.len(), &left[0].0), (1, &b));
    }
}
