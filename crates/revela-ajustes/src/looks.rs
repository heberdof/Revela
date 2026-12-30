//! The looks: ready-made tone and colour treatments, kept as data in `looks.toml`.

use std::sync::OnceLock;

use crate::{Crop, Detail, Edits, Grain, Vignette};

/// A look as it is defined.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct Look {
    /// Stable: an edits file names its look by it.
    pub id: String,
    /// In Portuguese; the program translates it.
    pub name: String,
    /// One of [`FAMILIES`].
    pub family: String,
    pub edits: Edits,
}

/// The families, in the order they are shown: id and Portuguese name.
pub const FAMILIES: [(&str, &str); 7] = [
    ("classico", "Clássico"),
    ("quente", "Quente"),
    ("frio", "Frio"),
    ("desbotado", "Desbotado"),
    ("cinema", "Cinema"),
    ("noite", "Noite"),
    ("preto-e-branco", "Preto e branco"),
];

/// The look a photo uses and how much of it, 0 to 1.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LookChoice {
    pub id: String,
    #[serde(default = "full")]
    pub intensity: f32,
}

fn full() -> f32 {
    1.0
}

impl LookChoice {
    /// A look as it is chosen: at full intensity, which is how it was approved.
    pub fn new(id: &str) -> Self {
        LookChoice {
            id: id.to_owned(),
            intensity: full(),
        }
    }
}

#[derive(serde::Deserialize)]
struct Book {
    #[serde(default)]
    look: Vec<Look>,
}

/// Reads a book of looks in the form of `looks.toml`, checking each look as that file is checked.
pub fn parse(text: &str) -> Result<Vec<Look>, String> {
    let book: Book = toml::from_str(text).map_err(|e| e.to_string())?;
    for (i, l) in book.look.iter().enumerate() {
        if book.look[..i].iter().any(|o| o.id == l.id) {
            return Err(format!("{}: the id is used twice", l.id));
        }
        if !FAMILIES.iter().any(|(f, _)| *f == l.family) {
            return Err(format!("{}: no family {}", l.id, l.family));
        }
        if !tone_and_colour_only(&l.edits) {
            return Err(format!("{}: a look sets tone and colour only", l.id));
        }
    }
    Ok(book.look)
}

/// Exposure, crop, detail, grain and vignette belong to the photo and the person, not to a look.
fn tone_and_colour_only(e: &Edits) -> bool {
    e.exposure == 0.0
        && e.crop == Crop::default()
        && e.detail == Detail::default()
        && e.grain == Grain::default()
        && e.vignette == Vignette::default()
        && e.look.is_none()
}

/// All the looks, in the order of the file.
pub fn looks() -> &'static [Look] {
    static LOOKS: OnceLock<Vec<Look>> = OnceLock::new();
    LOOKS.get_or_init(|| parse(include_str!("../looks.toml")).expect("looks.toml is checked by its test"))
}

/// The look with this id, if this version knows it.
pub fn find(id: &str) -> Option<&'static Look> {
    looks().iter().find(|l| l.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_looks_file_is_well_formed() {
        parse(include_str!("../looks.toml")).unwrap();
        assert_eq!(looks().len(), parse(include_str!("../looks.toml")).unwrap().len());
    }

    #[test]
    fn a_look_that_sets_more_than_tone_and_colour_is_refused() {
        let ok = "[[look]]\nid = \"a\"\nname = \"A\"\nfamily = \"frio\"\n[look.edits]\ntemperature = -0.2\n";
        assert_eq!(parse(ok).unwrap()[0].edits.temperature, -0.2);
        assert!(parse(&ok.replace("temperature = -0.2", "exposure = 1.0")).is_err());
        assert!(parse(&ok.replace("temperature = -0.2", "[look.edits.grain]\namount = 0.5")).is_err());
        assert!(parse(&ok.replace("frio", "lilas")).is_err());
        assert!(parse(&format!("{ok}{ok}")).is_err(), "the same id twice");
    }
}
