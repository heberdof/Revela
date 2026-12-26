//! The photos a person moves through one by one, with no window: the strip of Revelar and the Cull both
//! walk a sequence, and the marks they give are written to the photos' files from here.

use std::path::{Path, PathBuf};

use revela_ajustes::{EditsFile, Marks};

use crate::library::Item;

/// A photo whose marks changed: its folder, and whether that refused them, so that they are in the data folder.
pub struct Marked {
    pub folder: PathBuf,
    pub refused: bool,
}

impl Marked {
    pub fn new(photo: &Path, refused: bool) -> Self {
        Marked { folder: photo.parent().unwrap_or(Path::new("")).to_owned(), refused }
    }
}

/// What the Cull walks, from the Library's sequence `all` and the photos selected in it: two or more
/// selected, those; one, the whole sequence starting at it; none, the whole sequence from the first.
pub fn cull_choice(all: Vec<Item>, chosen: &[std::path::PathBuf]) -> (Vec<Item>, Option<std::path::PathBuf>) {
    let items: Vec<Item> = if chosen.len() > 1 { all.into_iter().filter(|i| chosen.contains(&i.path)).collect() } else { all };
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
        self.at.checked_add_signed(delta).filter(|&i| i < self.items.len())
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

    /// Applies `change` to the marks of the current photo and writes them. A photo is kept in the
    /// sequence whatever it is marked: a rejected one does not vanish under the hand that rejected it.
    /// Gives where they went, when they changed.
    pub fn mark(&mut self, data: &Path, change: &dyn Fn(&mut Marks)) -> Result<Option<Marked>, String> {
        let item = &mut self.items[self.at];
        let (marks, went) = EditsFile::new(&item.path, data).mark_somewhere(change).map_err(|e| crate::reason::of_a_write(&e))?;
        item.marks = marks;
        Ok(went.map(|in_data| Marked::new(&item.path, in_data)))
    }

    /// The Cull's step: marks the current photo and goes to the next. On the last it marks and stays.
    /// When the marks cannot be written it does not move.
    pub fn mark_and_advance(&mut self, data: &Path, change: &dyn Fn(&mut Marks)) -> Result<Option<Marked>, String> {
        let marked = self.mark(data, change)?;
        self.go(1);
        Ok(marked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use revela_ajustes::{Flag, Label};
    use std::path::PathBuf;

    fn item(name: &str) -> Item {
        Item { path: PathBuf::from(name), kind: revela_abrir::Kind::Common, taken: 0, marks: Marks::default(), edited: false, size: 1, modified: 1 }
    }

    /// The list was made while the edits file could not be reached, so it shows no marks: the ones there stay.
    #[test]
    fn a_mark_does_not_take_away_the_ones_the_list_could_not_read() {
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("a.jpg");
        let file = EditsFile::new(&photo, d.path());
        file.save_marks(&Marks { label: Some(Label::Red), ..Default::default() }).unwrap();
        let mut s = Sequence::new(vec![item(photo.to_str().unwrap())], &photo).unwrap();
        s.mark(d.path(), &|m| m.stars = 3).unwrap();
        let both = Marks { stars: 3, label: Some(Label::Red), ..Default::default() };
        assert_eq!((file.load_marks().unwrap(), s.items()[0].marks), (both, both));
    }

    fn walk(n: usize, start: usize) -> Sequence {
        let items: Vec<Item> = (0..n).map(|i| item(&format!("{i}.jpg"))).collect();
        Sequence::new(items, Path::new(&format!("{start}.jpg"))).unwrap()
    }

    #[test]
    fn the_cull_takes_the_selection_or_the_whole_sequence() {
        let all = || (0..5).map(|i| item(&format!("{i}.jpg"))).collect::<Vec<_>>();
        let names = |v: &[Item]| v.iter().map(|i| i.path.display().to_string()).collect::<Vec<_>>().join(" ");
        let (items, start) = cull_choice(all(), &[]);
        assert_eq!((names(&items).as_str(), start), ("0.jpg 1.jpg 2.jpg 3.jpg 4.jpg", Some(PathBuf::from("0.jpg"))));
        let (items, start) = cull_choice(all(), &[PathBuf::from("3.jpg")]);
        assert_eq!((items.len(), start), (5, Some(PathBuf::from("3.jpg"))), "one selected: the whole sequence, from it");
        let (items, start) = cull_choice(all(), &[PathBuf::from("4.jpg"), PathBuf::from("1.jpg")]);
        assert_eq!((names(&items).as_str(), start), ("1.jpg 4.jpg", Some(PathBuf::from("1.jpg"))));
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
    fn a_mark_is_written_and_moves_on_but_the_last_stays() {
        let (photos, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let items: Vec<Item> = (0..3).map(|i| item(&photos.path().join(format!("{i}.jpg")).to_string_lossy())).collect();
        let mut s = Sequence::new(items, &photos.path().join("0.jpg")).unwrap();
        s.mark_and_advance(data.path(), &|m| m.flag = Flag::Rejected).unwrap();
        // the rejected photo is still in the sequence, and the person is on the next
        assert_eq!((s.items().len(), s.at()), (3, 1));
        s.mark_and_advance(data.path(), &|m| m.stars = 4).unwrap();
        s.mark_and_advance(data.path(), &|m| m.label = Some(Label::Blue)).unwrap();
        assert_eq!(s.at(), 2, "the last photo is marked and kept");
        s.mark_and_advance(data.path(), &|m| m.stars = 2).unwrap();
        assert_eq!(s.at(), 2);
        let read = |i: usize| EditsFile::new(&photos.path().join(format!("{i}.jpg")), data.path()).load_marks().unwrap();
        assert_eq!(read(0), Marks { flag: Flag::Rejected, ..Marks::default() });
        assert_eq!(read(1), Marks { stars: 4, ..Marks::default() });
        assert_eq!(read(2), Marks { stars: 2, label: Some(Label::Blue), flag: Flag::None });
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

    #[test]
    fn a_mark_that_cannot_be_written_does_not_move() {
        // photos "inside a file" and a data folder that is a file: nowhere to write
        let (not_a_folder, data) = (tempfile::NamedTempFile::new().unwrap(), tempfile::NamedTempFile::new().unwrap());
        let items = vec![item(&not_a_folder.path().join("0.jpg").to_string_lossy()), item(&not_a_folder.path().join("1.jpg").to_string_lossy())];
        let mut s = Sequence::new(items, Path::new("")).unwrap();
        assert!(s.mark_and_advance(data.path(), &|m| m.stars = 1).is_err());
        assert_eq!(s.at(), 0);
        assert_eq!(s.current().marks, Marks::default());
    }
}
