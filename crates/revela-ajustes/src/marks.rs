//! The marks the Library puts on a photo: stars, picked or rejected, a colour label. They live
//! in the photo's edits file with the Edits, but they are not edits: a photo with marks and no
//! edits shows as it is.

/// Picked, rejected, or neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Flag {
    #[default]
    None,
    Picked,
    Rejected,
}

/// The colour labels, in the order of their keys (6 to 9; purple only from the menu).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Label {
    Red,
    Yellow,
    Green,
    Blue,
    Purple,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Marks {
    /// 0 to 5.
    pub stars: u8,
    pub flag: Flag,
    pub label: Option<Label>,
}

impl Marks {
    pub fn is_empty(&self) -> bool {
        *self == Marks::default()
    }
}
