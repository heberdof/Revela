//! The photos a person moves through one by one, with no window: the strip of Revelar and the Cull both
//! walk a sequence, and the marks they give are written to the photos' files from here.

use std::path::{Path, PathBuf};

use revela_ajustes::Marks;

use crate::library::Item;

/// A photo whose marks changed: its folder, and whether that refused them, so that they are in the data folder.
pub struct Marked {
    pub folder: PathBuf,
    pub refused: bool,
}

impl Marked {
    pub fn new(photo: &Path, refused: bool) -> Self {
        Marked {
            folder: photo.parent().unwrap_or(Path::new("")).to_owned(),
            refused,
        }
    }
}

/// What the Cull walks, from the Library's sequence `all` and the photos selected in it: two or more
/// selected, those; one, the whole sequence starting at it; none, the whole sequence from the first.
pub fn cull_choice(all: Vec<Item>, chosen: &[std::path::PathBuf]) -> (Vec<Item>, Option<std::path::PathBuf>) {
    let items: Vec<Item> = if chosen.len() > 1 {
        all.into_iter().filter(|i| chosen.contains(&i.path)).collect()
    } else {
        all
    };
    let start = match chosen {
        [one] if items.iter().any(|i| &i.path == one) => Some(one.clone()),
        _ => items.first().map(|i| i.path.clone()),
    };
    (items, start)
}

/// A list of photos in order and the one the person is at.
pub struct Sequence {
    items: Vec<Item>,
    at: usize,
}

impl Sequence {
    /// The sequence of `items`, at the photo `start` (the first when it is not among them). `None` when
    /// there is nothing to walk.
    pub fn new(items: Vec<Item>, start: &Path) -> Option<Sequence> {
        let at = items.iter().position(|i| i.path == start).unwrap_or(0);
        (!items.is_empty()).then_some(Sequence { items, at })
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn at(&self) -> usize {
        self.at
    }

    pub fn current(&self) -> &Item {
        &self.items[self.at]
    }

    /// The place `delta` steps from here, `None` past either end (a sequence does not wrap).
    pub fn neighbour(&self, delta: isize) -> Option<usize> {
        self.at
            .checked_add_signed(delta)
            .filter(|&i| i < self.items.len())
    }

    /// Moves `delta` steps; false (and stays) when that is past an end.
    pub fn go(&mut self, delta: isize) -> bool {
        match self.neighbour(delta) {
            Some(i) => {
                self.at = i;
                true
            }
            None => false,
        }
    }

    /// Moves to the photo at `path`; false (and stays) when it is not in the sequence.
    pub fn go_to(&mut self, path: &Path) -> bool {
        match self.items.iter().position(|i| i.path == path) {
            Some(i) => {
                self.at = i;
                true
            }
            None => false,
        }
    }

    /// Takes the current photo out of the sequence (the file is untouched); the one that took its place
    /// is current, or the new last one. False when it is the only photo left: a sequence is never empty.
    pub fn remove_current(&mut self) -> bool {
        if self.items.len() < 2 {
            return false;
        }
        self.items.remove(self.at);
        self.at = self.at.min(self.items.len() - 1);
        true
    }

    /// Puts `marks` on the photo at `path`, in memory only (the file is somebody else's to write).
    pub fn set_marks(&mut self, path: &Path, marks: Marks) {
        if let Some(i) = self.items.iter_mut().find(|i| i.path == path) {
            i.marks = marks;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn item(name: &str) -> Item {
        Item {
            path: PathBuf::from(name),
            kind: revela_abrir::Kind::Common,
            taken: 0,
            marks: Marks::default(),
            edited: false,
            size: 1,
            modified: 1,
        }
    }

    fn walk(n: usize, start: usize) -> Sequence {
        let items: Vec<Item> = (0..n).map(|i| item(&format!("{i}.jpg"))).collect();
        Sequence::new(items, Path::new(&format!("{start}.jpg"))).unwrap()
    }

    #[test]
    fn the_cull_takes_the_selection_or_the_whole_sequence() {
        let all = || (0..5).map(|i| item(&format!("{i}.jpg"))).collect::<Vec<_>>();
        let names = |v: &[Item]| {
            v.iter()
                .map(|i| i.path.display().to_string())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let (items, start) = cull_choice(all(), &[]);
        assert_eq!(
            (names(&items).as_str(), start),
            ("0.jpg 1.jpg 2.jpg 3.jpg 4.jpg", Some(PathBuf::from("0.jpg")))
        );
        let (items, start) = cull_choice(all(), &[PathBuf::from("3.jpg")]);
        assert_eq!(
            (items.len(), start),
            (5, Some(PathBuf::from("3.jpg"))),
            "one selected: the whole sequence, from it"
        );
        let (items, start) = cull_choice(all(), &[PathBuf::from("4.jpg"), PathBuf::from("1.jpg")]);
        assert_eq!(
            (names(&items).as_str(), start),
            ("1.jpg 4.jpg", Some(PathBuf::from("1.jpg")))
        );
        assert_eq!(cull_choice(vec![], &[]).1, None);
    }

    #[test]
    fn it_starts_at_the_photo_asked_for_or_the_first() {
        assert_eq!(walk(5, 3).at(), 3);
        assert_eq!(walk(5, 9).at(), 0);
        assert!(Sequence::new(vec![], Path::new("x.jpg")).is_none());
    }

    #[test]
    fn the_neighbours_stop_at_the_ends() {
        let mut s = walk(3, 0);
        assert_eq!(s.neighbour(-1), None);
        assert_eq!(s.neighbour(1), Some(1));
        assert!(!s.go(-1) && s.at() == 0);
        assert!(s.go(1) && s.go(1) && s.at() == 2);
        assert_eq!(s.neighbour(1), None);
        assert!(!s.go(1) && s.at() == 2);
        assert!(s.go_to(Path::new("1.jpg")) && s.at() == 1);
        assert!(!s.go_to(Path::new("nope.jpg")) && s.at() == 1);
    }

    #[test]
    fn a_photo_taken_out_leaves_the_next_current_and_the_last_stays() {
        let mut s = walk(3, 1);
        assert!(s.remove_current());
        assert_eq!((s.items().len(), s.current().path.to_str()), (2, Some("2.jpg")));
        assert!(s.remove_current());
        assert_eq!((s.items().len(), s.current().path.to_str()), (1, Some("0.jpg")));
        assert!(!s.remove_current() && s.items().len() == 1);
    }
}
