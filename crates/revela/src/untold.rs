//! That the edits or the marks of a photo stay in this computer, because its folder takes nothing: written here when it is
//! said, and out of here only when the person could read it. What is still here is said when the photo opens.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use gtk4::{gio, prelude::*};
use revela_ajustes::{Edits, EditsFile};

use crate::library;

/// What was not read, by its letter in the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum What {
    /// The edits of this photo.
    Edits = b'e' as isize,
    /// Its marks.
    Marks = b'm' as isize,
    /// The marks of photos of this folder, told by its name.
    Folder = b'f' as isize,
}

/// Held while the list is read and written again, by the window or by who reads or writes the edits. How many times something
/// was noted.
static LIST: Mutex<u64> = Mutex::new(0);

fn hold() -> MutexGuard<'static, u64> {
    LIST.lock().unwrap_or_else(|e| e.into_inner())
}

/// One after the other, ended by the byte no path has: the letter, a space, the path.
fn file() -> PathBuf {
    crate::library_view::data_dir().join("untold")
}

fn entry(what: What, path: &Path) -> Vec<u8> {
    [&[what as u8, b' '], path.as_os_str().as_bytes(), b"\0"].concat()
}

fn entries(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    list.split_inclusive(|b| *b == 0)
}

// shortcut: what never opens again stays in the list; bound it if the list ever weighs.
pub fn note(what: What, path: &Path) {
    let mut noted = hold();
    *noted += 1;
    let list = match std::fs::read(file()) {
        Ok(list) => list,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        // what is in it would be lost: these are said on the screen now, and not at the next opening
        Err(e) => {
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!("revela: {}: {e}\n", file().display()),
            );
            return;
        }
    };
    let new = entry(what, path);
    if entries(&list).all(|e| e != new) {
        // with nowhere to keep even this, it is said at the next change, as it always is
        let _ = library::write_whole(&file(), &[&list[..], &new].concat());
    }
}

/// These were read, or are so no more.
pub fn forget(gone: impl Fn(What, &Path) -> bool) {
    forget_held(gone, hold());
}

fn forget_held(gone: impl Fn(What, &Path) -> bool, _held: MutexGuard<u64>) {
    let list = std::fs::read(file()).unwrap_or_default();
    let left = without(&list, gone);
    if left.len() < list.len() {
        let _ = library::write_whole(&file(), &left);
    }
}

fn without(list: &[u8], gone: impl Fn(What, &Path) -> bool) -> Vec<u8> {
    let goes = |e: &[u8]| {
        let what = [What::Edits, What::Marks, What::Folder]
            .into_iter()
            .find(|w| e.first() == Some(&(*w as u8)));
        let path = e.get(2..e.len().saturating_sub(1)).unwrap_or_default();
        what.is_some_and(|what| gone(what, Path::new(OsStr::from_bytes(path))))
    };
    entries(list).filter(|e| !goes(e)).collect::<Vec<_>>().concat()
}

/// What the photo of `edits` has still to say. What is so no more leaves the list: nothing of it is in this computer, or its
/// folder may take it by now. Reads the photo's folder: not for the window's thread.
pub fn waiting(edits: &EditsFile) -> Option<What> {
    let photo = edits.photo();
    let folder = photo.parent()?;
    let (before, list) = {
        let noted = hold();
        (*noted, std::fs::read(file()).ok()?)
    };
    let here = |what, path| {
        let entry = entry(what, path);
        entries(&list).any(|e| e == entry)
    };
    let noted = [(What::Edits, photo), (What::Marks, photo), (What::Folder, folder)]
        .into_iter()
        .filter(|(what, path)| here(*what, path));
    let noted: Vec<_> = noted.map(|(what, _)| what).collect();
    if noted.is_empty() {
        return None;
    }
    let (its_edits, its_marks) = edits.load_all().ok()?;
    let size = edits.kept_in_data();
    let refused = refuses(folder, size.unwrap_or(1));
    let so = |what: What| {
        refused
            && match what {
                What::Edits => size.is_some() && its_edits != Edits::default(),
                What::Marks => size.is_some() && !its_marks.is_empty(),
                What::Folder => true,
            }
    };
    let held = hold();
    // noted since this was read: it may be so now
    if *held == before {
        forget_held(
            |what, path| {
                noted.contains(&what)
                    && !so(what)
                    && path == if what == What::Folder { folder } else { photo }
            },
            held,
        );
    }
    noted.into_iter().find(|what| so(*what))
}

/// What a write takes besides its bytes: a block for them and one for the hidden folder, of 128 KiB, the usual of a large
/// memory card.
const BLOCKS: u64 = 2 * 128 * 1024;

/// The folder does not take `size` bytes: it may not be written, or there is no room.
fn refuses(folder: &Path, size: u64) -> bool {
    let hidden = folder.join(revela_ajustes::FOLDER);
    let place = gio::File::for_path(if hidden.is_dir() { &hidden } else { folder });
    let (writes, free) = (
        gio::FILE_ATTRIBUTE_ACCESS_CAN_WRITE,
        gio::FILE_ATTRIBUTE_FILESYSTEM_FREE,
    );
    let locked = place
        .query_info(writes, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
        .is_ok_and(|i| !i.boolean(writes));
    let room = || {
        place
            .query_filesystem_info(free, gio::Cancellable::NONE)
            .ok()
            .filter(|i| i.has_attribute(free))
            .map(|i| i.attribute_uint64(free))
    };
    #[cfg(test)]
    let room = || tests::room().or_else(room);
    locked || room().is_some_and(|room| room < size + BLOCKS)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The room of every folder, when a test says so.
    pub(crate) static ROOM: Mutex<Option<u64>> = Mutex::new(None);

    pub(crate) fn room() -> Option<u64> {
        *ROOM.lock().unwrap()
    }

    #[test]
    fn only_what_was_read_leaves_the_list() {
        let odd = Path::new(OsStr::from_bytes(b"/b/\xff\n.jpg"));
        let list = [
            entry(What::Edits, Path::new("/a/1.jpg")),
            entry(What::Marks, Path::new("/a/1.jpg")),
            entry(What::Edits, odd),
            entry(What::Folder, Path::new("/a")),
        ];
        let all = list.concat();
        assert_eq!(
            without(&all, |what, path| what == What::Edits
                && path == Path::new("/a/1.jpg")),
            list[1..].concat()
        );
        assert_eq!(
            without(&all, |_, path| path == odd),
            [&list[..2], &list[3..]].concat().concat()
        );
        assert_eq!(without(&all, |_, path| path == Path::new("/a/1.jp")), all);
        assert_eq!(without(b"\0e\0", |_, _| true), b"\0");
    }

    #[test]
    fn a_folder_with_no_room_refuses() {
        let dir = std::env::temp_dir();
        assert!(!refuses(&dir, 1));
        *ROOM.lock().unwrap() = Some(0);
        assert!(refuses(&dir, 1));
        // a few bytes free are no room for a file
        *ROOM.lock().unwrap() = Some(4096);
        assert!(refuses(&dir, 1));
        *ROOM.lock().unwrap() = Some(BLOCKS + 1);
        assert!(!refuses(&dir, 1));
        *ROOM.lock().unwrap() = None;
    }

    /// Noted by who writes while the photo is read: what was read is of before, and does not take it away.
    #[test]
    fn what_is_noted_while_a_photo_is_read_stays() {
        use revela_ajustes::slow_disk;
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("a.jpg");
        std::fs::write(&photo, b"a photo").unwrap();
        let edits = EditsFile::new(&photo, &crate::library_view::data_dir());
        let noted =
            || entries(&std::fs::read(file()).unwrap_or_default()).any(|e| e == entry(What::Edits, &photo));
        for again in [false, true] {
            note(What::Edits, &photo);
            assert!(noted());
            slow_disk::set_reads(d.path(), std::time::Duration::from_secs(60));
            std::thread::scope(|s| {
                let its = edits.clone();
                let reads = s.spawn(move || waiting(&its));
                while slow_disk::reads(d.path()) == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                if again {
                    note(What::Edits, &photo);
                }
                slow_disk::set_reads(d.path(), std::time::Duration::ZERO);
                assert!(reads.join().unwrap().is_none());
            });
            assert_eq!(noted(), again);
        }
        forget(|_, path| path == photo);
    }
}
