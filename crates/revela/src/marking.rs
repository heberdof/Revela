//! The marks given: on the screen at once, wherever the photo is shown, and written after what was asked for before, away
//! from the window, which does not wait for a card that does not answer. One that is not written goes back to what it was.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::take;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::glib;
use gtk4 as gtk;

use revela_ajustes::{EditsFile, Flag, Label, Marks, SaveError};

use crate::i18n::gettext;
use crate::library::Item;
use crate::library_view::{self, Change};
use crate::sequence::Marked;
use crate::{Ui, reason};

/// The marks as they are on the screen, of the photos marked in this run: a folder may have been read before that, and
/// arrive after it.
#[derive(Default)]
pub struct Given {
    nth: Cell<u64>,
    marks: RefCell<HashMap<PathBuf, (u64, Marks)>>,
}

impl Given {
    /// To be asked before the folder is read, for [`Given::over`].
    pub fn now(&self) -> u64 {
        self.nth.get()
    }

    fn put(&self, photo: &Path, marks: Marks) {
        self.nth.set(self.nth.get() + 1);
        self.marks
            .borrow_mut()
            .insert(photo.to_owned(), (self.nth.get(), marks));
    }

    /// The marks that changed since `began` go over the ones read.
    pub fn over(&self, began: u64, items: &mut [Item]) {
        let given = self.marks.borrow();
        for item in items {
            if let Some((_, marks)) = given.get(&item.path).filter(|(nth, _)| *nth > began) {
                item.marks = *marks;
            }
        }
    }
}

/// A photo with marks on their way.
pub struct Going {
    left: usize,
    /// The marks last known to be on the disk.
    known: Marks,
}

/// Which marks a change gives: the stars, the flag and the label.
type Kinds = [bool; 3];

fn kinds(change: &Change) -> Kinds {
    // no change leaves both as they are, in what it gives
    let ends = [
        Marks::default(),
        Marks {
            stars: 5,
            flag: Flag::Picked,
            label: Some(Label::Red),
        },
    ];
    let gives = ends.map(|before| {
        let mut after = before;
        change(&mut after);
        [
            after.stars != before.stars,
            after.flag != before.flag,
            after.label != before.label,
        ]
    });
    std::array::from_fn(|kind| gives.iter().any(|g| g[kind]))
}

/// The photos with marks that could not be written, each with the reason and which marks: what a view says until those are,
/// or it is left.
#[derive(Default)]
pub struct Unmarked(Vec<(PathBuf, String, Kinds)>);

impl Unmarked {
    /// How the writes of these photos went, of a change that gives these `kinds`.
    pub fn wrote(&mut self, went: &Wrote) {
        for (photo, failed) in &went.photos {
            let at = self.0.iter().position(|(p, ..)| p == photo);
            if let Some(why) = failed {
                let before = at.map_or([false; 3], |at| self.0.remove(at).2);
                let lost = std::array::from_fn(|kind| before[kind] || went.kinds[kind]);
                self.0.push((photo.clone(), why.clone(), lost));
            } else if let Some(at) = at {
                let lost = &mut self.0[at].2;
                *lost = std::array::from_fn(|kind| lost[kind] && !went.kinds[kind]);
                if *lost == [false; 3] {
                    self.0.remove(at);
                }
            }
        }
    }

    /// Their names, and why the last of them.
    fn text(&self) -> Option<String> {
        let (_, why, _) = self.0.last()?;
        let names = crate::names_of(self.0.iter().map(|(p, ..)| p.as_path()));
        // a write with no answer has no reason
        Some(format!("{names}\n{why}").trim_end().to_owned())
    }

    /// The whole of what the Library says.
    pub fn said_of_many(&self) -> Option<String> {
        let many = gettext("Não foi possível gravar as marcas de {n} foto(s).");
        Some(format!(
            "{}\n{}",
            many.replace("{n}", &self.0.len().to_string()),
            self.text()?
        ))
    }

    /// The whole of what the notice of Revelar says.
    fn said_in_revelar(&self) -> Option<String> {
        let marks = gettext("As marcas não puderam ser guardadas.");
        Some(format!("{marks}\n{}", self.text()?))
    }

    /// The whole of what the Cull, the Compare and the Survey say.
    pub fn said(&self) -> Option<String> {
        Some(format!(
            "{}\n{}",
            gettext("Não foi possível gravar a marca."),
            self.text()?
        ))
    }
}

/// How often a write with no answer is looked at (our own design): a second more or less is nothing in the time a disk has.
const LOOKED_AT: std::time::Duration = std::time::Duration::from_secs(1);

/// How the writes of a change went.
pub struct Wrote {
    /// Each photo, with the reason when they failed.
    photos: Vec<(PathBuf, Option<String>)>,
    kinds: Kinds,
}

impl Wrote {
    /// Whether some could not be written.
    pub fn failed(&self) -> bool {
        self.photos.iter().any(|(_, failed)| failed.is_some())
    }
}

/// How the write of one photo's marks went.
struct Went {
    photo: PathBuf,
    went: Result<(Marks, Option<bool>), SaveError>,
    /// The marks the photo has, when these were not written, or are in a copy.
    there: Option<Marks>,
    /// Of the copies of its edits, the ones that are no more.
    gone: Vec<PathBuf>,
}

/// Shows the marks of these photos wherever they are.
fn show(ui: &Rc<Ui>, photos: &[(PathBuf, Marks)]) {
    for (photo, marks) in photos {
        ui.library.given.put(photo, *marks);
    }
    ui.strip.update_marks(photos);
    ui.library.update_marks(photos);
    ui.cull.update_marks(photos);
    ui.compare.update_marks(photos);
    ui.survey.update_marks(photos);
}

/// Marks the `photos`, that have these marks on the screen. `open` is the edits file of the one open in Revelar, when it is
/// that one that is marked there.
pub fn give(ui: &Rc<Ui>, photos: Vec<(PathBuf, Marks)>, open: Option<EditsFile>, change: &Change) {
    if photos.is_empty() || ui.closed.get() {
        return;
    }
    // a change, after which the window does not close by itself
    ui.stayed.set(0);
    let mut now = photos.clone();
    for (photo, marks) in &mut now {
        let known = *marks;
        change(marks);
        ui.marking
            .borrow_mut()
            .entry(photo.clone())
            .or_insert(Going { left: 0, known })
            .left += 1;
    }
    show(ui, &now);
    let copies: Vec<PathBuf> = ui
        .copies
        .borrow()
        .iter()
        .filter(|(f, _)| open.as_ref().is_some_and(|open| f.is(open)))
        .map(|(_, kept)| kept.clone())
        .collect();
    // with no end to it: the writes are made here when the system gives no thread for them
    let (tx, rx) = async_channel::unbounded();
    for (photo, _) in &photos {
        let (photo, change, tx) = (photo.clone(), change.clone(), tx.clone());
        let (open, copies) = (open.clone(), copies.clone());
        revela_ajustes::later(&photo.clone(), move || {
            let file = open.unwrap_or_else(|| EditsFile::new(&photo, &library_view::data_dir()));
            let went = file.mark_somewhere(|m| change(m));
            if let Err(e) = &went {
                crate::complain(format_args!("the marks were not saved: {e}"));
            }
            let there = went.is_err().then(|| file.load_marks().ok()).flatten();
            let gone = copies.into_iter().filter(|kept| !kept.exists()).collect();
            let _ = tx.send_blocking(Went {
                photo,
                went,
                there,
                gone,
            });
        });
    }
    drop(tx);
    ui.writing.set(ui.writing.get() + 1);
    let (weak, opening, kinds) = (Rc::downgrade(ui), ui.opening.get(), kinds(change));
    glib::MainContext::default().spawn_local(async move {
        let mut left: Vec<PathBuf> = photos.into_iter().map(|(photo, _)| photo).collect();
        let (mut marked, mut wrote) = (vec![], vec![]);
        let (mut told, mut given_up) = (false, false);
        loop {
            let next = glib::future_with_timeout(LOOKED_AT, rx.recv()).await;
            let Some(ui) = weak.upgrade() else { return };
            let first = match next {
                Ok(Ok(first)) => first,
                Ok(Err(_)) => break,
                Err(_) if given_up || !left.iter().all(|photo| revela_ajustes::is_stuck(photo)) => continue,
                // their disk does not answer: they are taken for lost, and are on the screen again if it ever does
                Err(_) => {
                    given_up = true;
                    let lost = left.clone();
                    ended(&ui, lost, take(&mut marked), take(&mut wrote), kinds, told);
                    continue;
                }
            };
            let mut came = vec![first];
            while let Ok(more) = rx.try_recv() {
                came.push(more);
            }
            for w in &came {
                if let Some(at) = left.iter().position(|p| *p == w.photo) {
                    left.swap_remove(at);
                }
            }
            let went = came.iter().map(|w| {
                (
                    &w.photo,
                    w.went.as_ref().ok().map(|(marks, _)| *marks).or(w.there),
                )
            });
            if given_up {
                late(&ui, went);
            } else {
                settle(&ui, went);
            }
            for w in came {
                let why = w.went.as_ref().err().map(reason::of_a_write);
                if let Some(file) = &open {
                    told = crate::mark_went(&ui, file, opening, w.went, &w.gone);
                } else if let Ok((_, Some(refused))) = w.went {
                    marked.push(Marked::new(&w.photo, refused));
                }
                wrote.push((w.photo, why));
            }
        }
        let Some(ui) = weak.upgrade() else { return };
        if given_up {
            // the window waits for them no more: what is said of them is what changes
            if !ui.closed.get() {
                crate::tell_marks_below(&ui, marked);
                tell(&ui, &Wrote { photos: wrote, kinds }, told);
            }
        } else {
            // the ones left are those whose write ended with no answer
            ended(&ui, left, marked, wrote, kinds, told);
        }
    });
}

/// The writes of a change ended, or nothing more is waited for: the ones `lost` had no answer.
fn ended(
    ui: &Rc<Ui>,
    lost: Vec<PathBuf>,
    marked: Vec<Marked>,
    mut wrote: Vec<(PathBuf, Option<String>)>,
    kinds: Kinds,
    told: bool,
) {
    settle(ui, lost.iter().map(|photo| (photo, None)));
    for photo in &lost {
        crate::complain(format_args!(
            "the marks were not saved: no answer for {}",
            photo.display()
        ));
    }
    wrote.extend(lost.into_iter().map(|photo| (photo, Some(String::new()))));
    ui.writing.set(ui.writing.get() - 1);
    if ui.closed.get() {
        return;
    }
    crate::tell_marks_below(ui, marked);
    let wrote = Wrote { photos: wrote, kinds };
    tell(ui, &wrote, told);
    crate::after_a_write(ui, wrote.failed(), false);
}

/// Of writes that were given up and ended after all: what they left is what is there.
fn late<'a>(ui: &Rc<Ui>, went: impl Iterator<Item = (&'a PathBuf, Option<Marks>)>) {
    for (photo, marks) in went {
        let Some(marks) = marks else { continue };
        // asked for again meanwhile: the last one asked for stays on the screen until it ends
        if let Some(g) = ui.marking.borrow_mut().get_mut(photo) {
            g.known = marks;
            continue;
        }
        show(ui, &[(photo.clone(), marks)]);
    }
}

/// What is known of these photos' marks, `None` for the ones not written. With no more on their way for a photo, that is
/// what is shown.
fn settle<'a>(ui: &Rc<Ui>, went: impl Iterator<Item = (&'a PathBuf, Option<Marks>)>) {
    let mut ended = vec![];
    for (photo, marks) in went {
        let mut going = ui.marking.borrow_mut();
        let Some(g) = going.get_mut(photo) else { continue };
        g.known = marks.unwrap_or(g.known);
        g.left -= 1;
        if g.left == 0 {
            ended.push((photo.clone(), g.known));
            going.remove(photo);
        }
    }
    let shown = |(photo, known): &(PathBuf, Marks)| {
        let given = ui.library.given.marks.borrow();
        given.get(photo).is_some_and(|(_, marks)| marks == known)
    };
    ended.retain(|e| !shown(e));
    if !ended.is_empty() {
        show(ui, &ended);
    }
}

/// Says which marks could not be written, where the person is now. The screen reader says it when no more marks are on their
/// way: once, and not at each photo. The notice of Revelar may have `told` it of its own photo.
fn tell(ui: &Rc<Ui>, wrote: &Wrote, told: bool) {
    let view = if crate::in_cull(ui) {
        Some(ui.cull.marks_written(wrote))
    } else if crate::in_compare(ui) {
        Some(ui.compare.marks_written(wrote))
    } else if crate::in_survey(ui) {
        Some(ui.survey.marks_written(wrote))
    } else if crate::in_library(ui) {
        Some(ui.library.marks_written(wrote))
    } else {
        None
    };
    if let Some(said) = view {
        // written by now, there is nothing to say of it
        if wrote.failed() || ui.marks_unheard.borrow().is_some() {
            ui.marks_unheard.replace(said);
        }
        return hear(ui);
    }
    let (before, now) = {
        let mut unmarked = ui.unmarked.borrow_mut();
        let mut before = unmarked.said_in_revelar();
        if before.as_ref().is_some_and(|before| !crate::says(ui, before)) {
            // the person closed it, or it says something else now
            *unmarked = Unmarked::default();
            before = None;
        }
        // of the photo on the screen, it is said with no name
        if !(told && wrote.failed()) {
            unmarked.wrote(wrote);
        }
        (before, unmarked.said_in_revelar())
    };
    if now != before {
        if let Some(before) = before {
            crate::unsay(ui, &before);
        }
        if let Some(now) = now {
            crate::tell(ui, &now);
        }
    }
    hear(ui);
}

fn hear(ui: &Rc<Ui>) {
    if !ui.marking.borrow().is_empty() {
        return;
    }
    if let Some(said) = ui.marks_unheard.take() {
        crate::say_aloud(&ui.window, &said, gtk::AccessibleAnnouncementPriority::High);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stars(stars: u8) -> Marks {
        Marks {
            stars,
            ..Default::default()
        }
    }

    /// A folder read while marks were given: what is on the screen goes over it, written by now or gone back.
    #[test]
    fn what_was_marked_since_the_folder_was_read_stays() {
        let given = Given::default();
        given.put(Path::new("before.jpg"), stars(1));
        let began = given.now();
        given.put(Path::new("written.jpg"), stars(3));
        given.put(Path::new("gone-back.jpg"), stars(5));
        given.put(Path::new("gone-back.jpg"), stars(0));
        let mut items = ["before.jpg", "written.jpg", "gone-back.jpg", "other.jpg"].map(|name| Item {
            path: PathBuf::from(name),
            kind: revela_abrir::Kind::Common,
            taken: 0,
            modified: 0,
            size: 0,
            marks: stars(2),
            edited: false,
        });
        given.over(began, &mut items);
        assert_eq!(items.map(|i| i.marks.stars), [2, 3, 0, 2]);
    }

    /// A mark that was lost is said until that mark is written, whatever else is of the same photo.
    #[test]
    fn what_was_lost_is_said_until_it_is_written() {
        let key = |k| library_view::key_change(k).unwrap();
        let mut unmarked = Unmarked::default();
        let mut wrote = |photo: &str, k, failed: Option<&str>| {
            unmarked.wrote(&Wrote {
                photos: vec![(photo.into(), failed.map(str::to_owned))],
                kinds: kinds(&key(k)),
            });
            let said = unmarked.0.iter();
            said.map(|(p, why, _)| format!("{}: {why}", p.display()))
                .collect::<Vec<_>>()
        };
        use gtk::gdk::Key;
        assert_eq!(wrote("a", Key::_5, Some("full")), ["a: full"]);
        assert_eq!(wrote("a", Key::p, None), ["a: full"]);
        assert_eq!(wrote("a", Key::_7, None), ["a: full"]);
        assert_eq!(wrote("b", Key::x, Some("gone")), ["a: full", "b: gone"]);
        // two marks of one photo, and each is given again: none at all is a mark too
        assert_eq!(wrote("a", Key::_6, Some("later")), ["b: gone", "a: later"]);
        assert_eq!(wrote("a", Key::_0, None), ["b: gone", "a: later"]);
        assert_eq!(wrote("b", Key::u, None), ["a: later"]);
        assert!(wrote("a", Key::_9, None).is_empty());
    }
}
