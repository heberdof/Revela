//! The presets: Edits a person keeps under a name, with the sections they carry, one file each in a
//! folder (Revela's data folder, `predefinicoes/`), so a preset can be copied to another computer.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{Edits, Section};

/// The version of the preset file this program writes; a newer one is not read.
pub const PRESET_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Preset {
    pub name: String,
    /// The sections it carries; the others of the photo stay as they are.
    pub sections: Vec<Section>,
    /// The values; only the parts in `sections` count.
    pub edits: Edits,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct OnDisk {
    version: u32,
    #[serde(flatten)]
    preset: Preset,
}

impl Preset {
    /// Takes the `sections` of `edits` under `name`; the parts outside them are left at their defaults. The
    /// masks are not among them when none can go to another photo: a preset with no mask takes away those of
    /// the photo it is applied to.
    pub fn new(name: &str, edits: &Edits, sections: &[Section]) -> Preset {
        let sections: Vec<Section> = sections
            .iter()
            .copied()
            .filter(|s| *s != Section::Masks || !crate::no_mask_travels(edits))
            .collect();
        Preset {
            name: name.trim().to_owned(),
            edits: crate::paste(edits, &Edits::default(), &sections),
            sections,
        }
    }

    /// `edits` with this preset applied: its sections with its exact values, the rest as it was.
    pub fn apply(&self, edits: &Edits) -> Edits {
        crate::paste(&self.edits, edits, &self.sections)
    }
}

/// The presets in `dir`, by name, each with its file. Files that cannot be read, or that a newer Revela
/// wrote, are left out (and left as they are).
pub fn load_presets(dir: &Path) -> Vec<(PathBuf, Preset)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, Preset)> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .filter_map(|p| {
            let on_disk: OnDisk = toml::from_str(&std::fs::read_to_string(&p).ok()?).ok()?;
            (on_disk.version <= PRESET_VERSION).then_some((p, on_disk.preset))
        })
        .collect();
    out.sort_by_key(|(_, p)| sort_key(&p.name));
    out
}

/// The name as it is ordered: lower case, with the accents of Portuguese and Spanish taken off, so
/// "árvore" comes before "Zebra".
/// shortcut: a fixed table of Latin accents, not the full Unicode collation; use the locale's collation if names in other scripts matter.
fn sort_key(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

/// Writes `preset` to `file`, or to a new file in `dir` named after it when `file` is `None`. Returns
/// the file. Writes the whole file at once, as the edits file does.
pub fn save_preset(dir: &Path, file: Option<&Path>, preset: &Preset) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = match file {
        Some(f) => f.to_path_buf(),
        None => free_name(dir, &preset.name),
    };
    let text = toml::to_string(&OnDisk {
        version: PRESET_VERSION,
        preset: preset.clone(),
    })
    .expect("presets always serialise");
    let tmp = path.with_extension("toml.tmp");
    crate::create_fresh(&tmp)?.write_all(text.as_bytes())?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// A file name in `dir` from the preset's name that no file has yet: letters and digits kept, the rest
/// turned into dashes; `-2`, `-3` when it is taken.
fn free_name(dir: &Path, name: &str) -> PathBuf {
    let mut stem: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_lowercase().next().unwrap_or(c)
            } else {
                '-'
            }
        })
        .collect();
    stem = stem
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if stem.is_empty() {
        stem = "predefinicao".into();
    }
    (1..)
        .map(|n| {
            dir.join(if n == 1 {
                format!("{stem}.toml")
            } else {
                format!("{stem}-{n}.toml")
            })
        })
        .find(|p| !p.exists())
        .expect("some name is free")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warm() -> Edits {
        Edits {
            exposure: 0.4,
            temperature: 0.3,
            saturation: 0.2,
            ..Default::default()
        }
    }

    #[test]
    fn a_preset_keeps_only_its_sections_and_applies_exact_values() {
        let p = Preset::new("  Quente da tarde ", &warm(), &[Section::Colour]);
        assert_eq!(p.name, "Quente da tarde");
        assert_eq!(p.edits.exposure, 0.0, "the light was not taken");
        let mine = Edits {
            exposure: -1.0,
            temperature: -0.5,
            ..Default::default()
        };
        let out = p.apply(&mine);
        assert_eq!((out.exposure, out.temperature, out.saturation), (-1.0, 0.3, 0.2));
    }

    #[test]
    fn presets_go_to_files_and_come_back_by_name() {
        let d = tempfile::tempdir().unwrap();
        let a = save_preset(d.path(), None, &Preset::new("Zebra", &warm(), &[Section::Light])).unwrap();
        let b = save_preset(
            d.path(),
            None,
            &Preset::new("árvore / noite", &warm(), &Section::ALL),
        )
        .unwrap();
        let c = save_preset(d.path(), None, &Preset::new("Zebra", &warm(), &[Section::Colour])).unwrap();
        assert_eq!(a.file_name().unwrap(), "zebra.toml");
        assert_eq!(b.file_name().unwrap(), "árvore-noite.toml");
        assert_eq!(
            c.file_name().unwrap(),
            "zebra-2.toml",
            "a name taken is never overwritten"
        );
        let names: Vec<_> = load_presets(d.path()).into_iter().map(|(_, p)| p.name).collect();
        assert_eq!(names, ["árvore / noite", "Zebra", "Zebra"]);
        // renaming keeps the file
        let mut renamed = load_presets(d.path()).remove(0).1;
        renamed.name = "Noite".into();
        assert_eq!(save_preset(d.path(), Some(&b), &renamed).unwrap(), b);
        assert_eq!(load_presets(d.path())[0].1.name, "Noite");
        assert!(!d.path().join("árvore-noite.toml.tmp").exists());
    }

    #[test]
    fn a_link_left_at_the_temporary_name_is_not_written_through() {
        let d = tempfile::tempdir().unwrap();
        let other = d.path().join("other");
        std::fs::write(&other, "not ours").unwrap();
        std::os::unix::fs::symlink(&other, d.path().join("noite.toml.tmp")).unwrap();
        let p = save_preset(d.path(), None, &Preset::new("Noite", &warm(), &Section::ALL)).unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "not ours");
        assert!(!p.symlink_metadata().unwrap().is_symlink() && load_presets(d.path()).len() == 1);
    }

    #[test]
    fn broken_and_newer_files_are_left_out() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("quebrada.toml"), "not [ toml").unwrap();
        std::fs::write(
            d.path().join("nova.toml"),
            "version = 99\nname = \"Nova\"\nsections = []\n[edits]\n",
        )
        .unwrap();
        std::fs::write(d.path().join("outra.txt"), "x").unwrap();
        save_preset(d.path(), None, &Preset::new("Boa", &warm(), &[Section::Light])).unwrap();
        let names: Vec<_> = load_presets(d.path()).into_iter().map(|(_, p)| p.name).collect();
        assert_eq!(names, ["Boa"]);
        assert!(load_presets(&d.path().join("não-existe")).is_empty());
    }
}
