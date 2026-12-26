//! The edits file: in a hidden `.revela` folder inside the photo's folder (`photo.ARW` →
//! `.revela/photo.ARW.revela`), so the folder shows only the photos; where the photo's folder
//! cannot be written, in Revela's data folder. The photo itself is never written. Files that
//! Revela 0.1 left beside the photo are still read, and moved into the hidden folder on the
//! next save.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime};

use crate::queue::{changed, push, wait_for};
use crate::{Edits, Found, Marks};

/// The newest version of the file format this program knows. A file of a newer version is read
/// by nobody here and never overwritten.
///
/// The rule: what an older program cannot read takes a version of its own, and a file says the highest version
/// that something in it needs, no more. So an older program refuses only the files it would misread. A new kind
/// of map is given the next number in `Found::since`, and this constant goes up to it. A setting that names a file of
/// a map takes a version too, or [`EditsFile::clean`] would delete that file here.
pub const VERSION: u32 = 4;
/// The version of a file with no mask made of a map, which every program reads.
const VERSION_WITHOUT_MAPS: u32 = 1;

/// The largest map file read (our own design: many times that of a photo of 100 megapixels, and small
/// enough to hold in memory).
const MAP_MOST: u64 = 256 << 20;

/// How long a map no edits name is kept (our own design). Undo, another window or a paste undone may bring
/// back edits that name it; nobody undoes a month later in the same run of the program. It is counted from the time of
/// an empty file beside the map ([`unnamed_path`]), left when the edits stop naming it or are first seen without it.
///
/// shortcut: a clock some weeks behind when that file is made, or ahead when the photo is opened, takes that much off
/// the thirty days; keep a count of the openings beside the time if a map is ever lost so.
const UNNAMED_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The first of December of 2026, in seconds: no program left such a file before, so an older time is of a wrong clock.
/// (For the tests, whose files are over thirty days old by the clock of today, the first of January.)
const FIRST_UNNAMED: u64 = if cfg!(any(test, feature = "probe")) { 1_767_225_600 } else { 1_796_083_200 };
/// How old a temporary file is when it can only be of a write cut short (our own design: a write takes
/// seconds, and a younger one may be another window's or another program's).
const CUT_SHORT_AFTER: Duration = Duration::from_secs(60 * 60);

/// One photo's record: its Edits and its Marks, always read and written together, so saving
/// one never drops the other.
#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
struct OnDisk {
    version: u32,
    #[serde(default)]
    edits: Edits,
    #[serde(default, skip_serializing_if = "Marks::is_empty")]
    marks: Marks,
    /// This file took the place of one that could not be read, at a mark, and the edits were not changed since: whoever
    /// opens the photo is told.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    kept_aside: bool,
    /// Only in the data folder: what the edits file beside the photo had (nothing, when there was none) when the folder
    /// refused these. While the edits there are still the same, these are the photo's. Whole, and not a hash of them: a
    /// later version, with one more setting, would write the same edits in other bytes. Versions up to 0.5.0 did not say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    came_after: Option<Beside>,
    /// Only in the data folder, where the name is of the photo's path: which photo it is of (see [`print_of`]), because
    /// another card may be mounted there with a photo of the same name. Earlier versions did not say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    photo: Option<String>,
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
struct Beside {
    #[serde(default)]
    edits: Edits,
    #[serde(default, skip_serializing_if = "Marks::is_empty")]
    marks: Marks,
}

/// The version a program must know to read these edits.
fn version_of(edits: &Edits) -> u32 {
    edits.masks.iter().filter_map(|m| m.shape.found()).map(Found::since).max().unwrap_or(VERSION_WITHOUT_MAPS)
}

impl Beside {
    fn of(record: &OnDisk) -> Self {
        Beside { edits: record.edits.clone(), marks: record.marks }
    }
}

/// The marks of a photo given in two places since they `were` the same in both: of each kind the one `there`, if it changed
/// there, or else the one `here`.
fn marks_of_both(were: Marks, here: Marks, there: Marks) -> Marks {
    Marks {
        stars: if there.stars != were.stars { there.stars } else { here.stars },
        flag: if there.flag != were.flag { there.flag } else { here.flag },
        label: if there.label != were.label { there.label } else { here.label },
    }
}

/// One of the places, with a file in it.
struct There<'a> {
    path: &'a PathBuf,
    bytes: Vec<u8>,
    /// `None` when it was read and not understood.
    record: Option<OnDisk>,
    /// What a later Revela wrote there that this one does not know (see [`unknown`]), the same of its `came_after`, and
    /// what this one does know.
    unknown: toml::Table,
    unknown_after: toml::Table,
    known: toml::Table,
}

impl<'a> There<'a> {
    fn new(path: &'a PathBuf, bytes: Vec<u8>, record: Option<OnDisk>) -> Self {
        let mut raw = record.as_ref().and(std::str::from_utf8(&bytes).ok()).map(table).unwrap_or_default();
        let mut known = record.as_ref().map(|r| table(&text_of(r))).unwrap_or_default();
        let [raw_after, known_after] = [&mut raw, &mut known].map(|t| match t.remove("came_after") {
            Some(toml::Value::Table(after)) => after,
            _ => Default::default(),
        });
        There { path, bytes, record, unknown: unknown(&raw, &known), unknown_after: unknown(&raw_after, &known_after), known }
    }
}

fn table(text: &str) -> toml::Table {
    text.parse().unwrap_or_default()
}

fn text_of(record: &OnDisk) -> String {
    toml::to_string(record).expect("edits always serialise")
}

/// What the `raw` file has and is not in `known`, the same file as this version writes it: the settings of a later one,
/// which had no need of a format of its own because this one reads the rest right. A list with something of the kind in it
/// is given whole, for its items have no names (see [`put_back_items`]).
fn unknown(raw: &toml::Table, known: &toml::Table) -> toml::Table {
    let part = |(name, value): (&String, &toml::Value)| {
        let part = match (value, known.get(name)) {
            (toml::Value::Table(raw), Some(toml::Value::Table(known))) => Some(unknown(raw, known)).filter(|t| !t.is_empty())?.into(),
            (_, Some(known)) if !unknown_in(value, known) => return None,
            _ => value.clone(),
        };
        Some((name.clone(), part))
    };
    raw.iter().filter_map(part).collect()
}

fn unknown_in(raw: &toml::Value, known: &toml::Value) -> bool {
    match (raw, known) {
        (toml::Value::Table(raw), toml::Value::Table(known)) => !unknown(raw, known).is_empty(),
        (toml::Value::Array(raw), toml::Value::Array(known)) => raw.len() != known.len() || raw.iter().zip(known).any(|(raw, known)| unknown_in(raw, known)),
        _ => false,
    }
}

/// Puts what is `unknown` in what is written `now`; `known` is the rest of where it came from. What is of a look goes to
/// no other, and what is in a list, to an item that is as it was. True when all of it is there.
fn put_back(now: &mut toml::Table, unknown: &toml::Table, known: &toml::Table) -> bool {
    let nothing = toml::Table::new();
    unknown.iter().fold(true, |all, (name, value)| {
        let was = known.get(name);
        all & match (now.get_mut(name), value) {
            (Some(toml::Value::Table(now)), toml::Value::Table(value)) => {
                let was = was.and_then(toml::Value::as_table).unwrap_or(&nothing);
                now.get("id") == was.get("id") && put_back(now, value, was)
            }
            (Some(toml::Value::Array(now)), toml::Value::Array(value)) if was.and_then(toml::Value::as_array).is_some_and(|was| was.len() == value.len()) => {
                put_back_items(now, value, was.and_then(toml::Value::as_array).unwrap_or(&vec![]))
            }
            (Some(now), _) => {
                let same = was.is_none_or(|was| was == now);
                if was.is_some() && same {
                    *now = value.clone();
                }
                same
            }
            (None, _) if was.is_none() => {
                now.insert(name.clone(), value.clone());
                true
            }
            (None, _) => false,
        }
    })
}

/// The same for a list, whose items have no names: each that has something unknown goes back whole to where it is as it was
/// `known`, its own place first.
///
/// shortcut: of two items alike in all this version knows, when the first is removed what was of it may go to the other,
/// and the copy has both; give the items a name in the file if that is ever missed.
fn put_back_items(now: &mut [toml::Value], items: &[toml::Value], known: &[toml::Value]) -> bool {
    let own: Vec<bool> = known.iter().enumerate().map(|(i, known)| now.get(i) == Some(known)).collect();
    let mut taken: Vec<bool> = (0..now.len()).map(|at| own.get(at) == Some(&true)).collect();
    items.iter().zip(known).enumerate().fold(true, |all, (i, (item, known))| {
        let at = if own[i] { Some(i) } else { (0..now.len()).find(|at| !taken[*at] && now[*at] == *known) };
        if let Some(at) = at {
            taken[at] = true;
            now[at] = item.clone();
        }
        all & (at.is_some() || !unknown_in(item, known))
    })
}

/// The text of the `record`, with what this version does not know of the file it was `made_of` and, where it says what the
/// `card` had, of that; and whether all of the first is there.
fn text_with(record: &OnDisk, made_of: Option<&There>, card: Option<&There>) -> (String, bool) {
    let text = text_of(record);
    let mut now = table(&text);
    let add = |now: &mut toml::Table, from: Option<&There>| {
        let Some(from) = from.filter(|t| !t.unknown.is_empty()) else { return true };
        // not written when there are none
        now.entry("marks").or_insert_with(|| toml::Table::new().into());
        let all = put_back(now, &from.unknown, &from.known);
        if now["marks"].as_table().is_some_and(toml::Table::is_empty) {
            now.remove("marks");
        }
        all
    };
    let was = now.clone();
    let all = add(&mut now, made_of);
    if let Some(toml::Value::Table(after)) = now.get_mut("came_after") {
        add(after, card);
    }
    if now == was {
        return (text, all);
    }
    let with = toml::to_string(&now).expect("a table always serialises");
    // never a file that says something else than these edits
    let good = toml::from_str::<OnDisk>(&with).is_ok_and(|r| (&r.edits, r.marks) == (&record.edits, record.marks));
    if good { (with, all) } else { (text, false) }
}

#[derive(Debug)]
pub enum LoadError {
    /// Written by a newer Revela: left as it is.
    Newer { path: PathBuf, version: u32 },
    /// Read, and not understood: damaged, or not of ours.
    Unreadable { path: PathBuf, reason: String },
    /// Not read, for a reason that is not what is in it (no permission, a disk or a share that failed): it may be
    /// a good file, and is left as it is.
    NotReached { path: PathBuf, reason: String },
}

#[derive(Debug)]
pub enum SaveError {
    /// The file there was written by a newer Revela: not overwritten.
    Newer { path: PathBuf, version: u32 },
    Io { path: PathBuf, reason: String },
    /// The edits there could not be read when the photo was opened: these did not start from them, and are not written.
    NotRead { path: PathBuf },
    /// Another changed the photo since, and that stays: these are in the copy `kept` beside it.
    Overtaken { kept: PathBuf },
    /// Not written, which is all that is known, and in the copy `kept`; `why` is what refused them.
    Kept { kept: PathBuf, why: Box<SaveError> },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Newer { path, version } => write!(f, "{}: written by a newer version (format {version})", path.display()),
            LoadError::Unreadable { path, reason } | LoadError::NotReached { path, reason } => write!(f, "{}: {reason}", path.display()),
        }
    }
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Newer { path, version } => write!(f, "{}: written by a newer version (format {version}), not overwritten", path.display()),
            SaveError::Io { path, reason } => write!(f, "{}: {reason}", path.display()),
            SaveError::NotRead { path } => write!(f, "{}: the saved edits could not be read when the photo was opened; open it again", path.display()),
            SaveError::Overtaken { kept } => write!(f, "changed elsewhere since; these are in {}", kept.display()),
            SaveError::Kept { kept, why } => write!(f, "{why}; these are in {}", kept.display()),
        }
    }
}

/// Where one photo's edits live.
#[derive(Clone, Debug)]
pub struct EditsFile {
    photo: PathBuf,
    hidden: PathBuf,
    beside: PathBuf,
    fallback: PathBuf,
    /// The last `load` did not reach the edits: what the window has did not start from them.
    not_reached: Cell<bool>,
    /// The last `load` found that earlier edits were kept aside without a word.
    kept_aside: Cell<bool>,
    /// Which photo it is, as it was when it was opened: another may come to its place with the window open.
    print: Arc<OnceLock<Option<String>>>,
    /// The edits this one read or wrote last, shared with its writes on their way: others that are there are of something
    /// else (a window, a computer), and have a copy before they are replaced. `None` when it read none.
    seen: Arc<Mutex<Option<Edits>>>,
    /// The edits that a file not understood hid when the photo was opened: not shown, and not of anything since either.
    hidden_then: Arc<Mutex<Option<Edits>>>,
    /// The last edits asked to be written, until they are; shared as those are.
    unsaved: Arc<Mutex<Option<Edits>>>,
    /// Tells it from the others that write for the same photo in this run of the program.
    writer: u64,
}

/// Who wrote the edits of a photo last in this run of the program, by its file in the hidden folder, and the edits.
static WRITTEN: Mutex<Option<HashMap<PathBuf, (u64, Edits)>>> = Mutex::new(None);
/// The copy one writer made last of what another had written (the numbers of the two), and the hash of what is in it.
static COPIES: Mutex<BTreeMap<(u64, u64), (PathBuf, String)>> = Mutex::new(BTreeMap::new());

/// The hidden folder that holds the edits files of a folder of photos.
pub const FOLDER: &str = ".revela";

impl EditsFile {
    /// `data_dir` is Revela's data folder (e.g. `~/.local/share/revela`).
    pub fn new(photo: &Path, data_dir: &Path) -> Self {
        let mut beside = photo.as_os_str().to_owned();
        beside.push(".revela");
        let file_name = PathBuf::from(&beside).file_name().map(|n| n.to_owned()).unwrap_or_default();
        let hidden = photo.parent().unwrap_or(Path::new("")).join(FOLDER).join(file_name);
        let full = std::path::absolute(photo).unwrap_or_else(|_| photo.to_path_buf());
        let name = photo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // shortcut: the fallback is found by the photo's full path, so a moved photo loses it; look for the photo's print in the others if that matters.
        static WRITERS: AtomicU64 = AtomicU64::new(0);
        let (dir, key) = (data_dir.join("edits"), fnv1a(full.as_os_str().as_encoded_bytes()));
        let print = Arc::new(OnceLock::new());
        let fallback = place_in_data(|which| dir.join(format!("{key:016x}-{which}{name}.revela")), || print.get_or_init(|| print_of(photo)).clone());
        EditsFile { photo: photo.into(), hidden, beside: PathBuf::from(beside), fallback, not_reached: Cell::new(false), kept_aside: Cell::new(false), print, seen: Arc::default(), hidden_then: Arc::default(), unsaved: Arc::default(), writer: WRITERS.fetch_add(1, Ordering::Relaxed) }
    }

    /// True of the file that [`EditsFile::save`] gives when the photo's folder refuses.
    pub(crate) fn is_in_data(&self, went: Option<&PathBuf>) -> bool {
        went == Some(&self.fallback)
    }

    pub fn photo(&self) -> &Path {
        &self.photo
    }

    /// The bytes that this photo's record takes in the data folder, while it is there.
    pub fn kept_in_data(&self) -> Option<u64> {
        std::fs::metadata(&self.fallback).ok().map(|m| m.len())
    }

    fn print(&self) -> &Option<String> {
        self.print.get_or_init(|| print_of(&self.photo))
    }

    fn seen(&self) -> MutexGuard<'_, Option<Edits>> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn hidden_then(&self) -> MutexGuard<'_, Option<Edits>> {
        self.hidden_then.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn unsaved(&self) -> MutexGuard<'_, Option<Edits>> {
        self.unsaved.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// True for this one and its copies, and not for another opening of the photo.
    pub fn is(&self, other: &EditsFile) -> bool {
        self.writer == other.writer
    }

    /// The edits kept for the photo: in the hidden folder first, then beside the photo (where
    /// Revela 0.1 put them), then in the data folder. `None` when there are none.
    pub fn load(&self) -> Result<Option<Edits>, LoadError> {
        wait_for(&self.hidden);
        self.print();
        let record = self.record();
        *self.seen() = Some(record.as_ref().ok().and_then(|r| r.as_ref()).map(|r| r.edits.clone()).unwrap_or_default());
        let hidden = || self.all_there().ok()?.into_iter().find_map(|t| t.record);
        *self.hidden_then() = if record.is_err() { hidden().map(|r| r.edits) } else { None };
        // whoever reads goes on from what is there
        self.unsaved().take();
        self.not_reached.set(matches!(record, Err(LoadError::NotReached { .. })));
        let record = record?;
        self.kept_aside.set(record.as_ref().is_some_and(|r| r.kept_aside) && self.has_one_kept_aside());
        Ok(record.map(|r| r.edits))
    }

    /// True when the last [`EditsFile::load`] found that edits that could not be read were kept aside when the photo was
    /// given a mark, so that nobody was told. It says so until the edits are changed.
    pub fn edits_kept_aside(&self) -> bool {
        self.kept_aside.get()
    }

    /// The photo's marks; none when there is no file.
    pub fn load_marks(&self) -> Result<Marks, LoadError> {
        wait_for(&self.hidden);
        Ok(self.record()?.map(|r| r.marks).unwrap_or_default())
    }

    /// The edits and the marks of the photo in one read (the defaults for what is not there): what the
    /// Library asks of every photo of a folder.
    pub fn load_all(&self) -> Result<(Edits, Marks), LoadError> {
        wait_for(&self.hidden);
        Ok(self.record()?.map(|r| (r.edits, r.marks)).unwrap_or_default())
    }

    /// The photo's record: the first there, or the one in the data folder when it came after that.
    fn record(&self) -> Result<Option<OnDisk>, LoadError> {
        for path in [&self.hidden, &self.beside] {
            let Some(bytes) = bytes_of(path)? else { continue };
            let kept = match read(&self.fallback) {
                // it may have the newest ones
                Err(e @ (LoadError::NotReached { .. } | LoadError::Newer { .. })) => return Err(e),
                kept => kept.ok().flatten(),
            };
            let there = understand(path, &bytes)?;
            return Ok(Some(kept.and_then(|r| self.on_top(&r, &there)).unwrap_or(there)));
        }
        let kept = read(&self.fallback)?;
        Ok(match kept {
            Some(r) if self.knows_what_was_there(&r) => self.on_top(&r, &OnDisk::default()),
            kept => kept,
        })
    }

    /// The edits `kept` in the data folder say what the card had: no file there now is a file with nothing in it, as the
    /// other computer leaves it when the last mark is taken away or everything is undone.
    fn knows_what_was_there(&self, kept: &OnDisk) -> bool {
        kept.came_after.is_some() && kept.photo == *self.print()
    }

    /// The photo's record when the edits `kept` in the data folder came after the ones `there`, beside the photo: they are
    /// those, with the marks of both.
    fn on_top(&self, kept: &OnDisk, there: &OnDisk) -> Option<OnDisk> {
        let were = kept.came_after.as_ref().filter(|were| were.edits == there.edits && self.knows_what_was_there(kept))?;
        Some(OnDisk { marks: marks_of_both(were.marks, kept.marks, there.marks), ..kept.clone() })
    }

    /// Changes the marks as they are on disk now, and returns them: a mark given over others that could not be read a
    /// moment ago does not take them away.
    pub fn mark(&self, change: impl FnOnce(&mut Marks)) -> Result<Marks, SaveError> {
        self.mark_somewhere(change).map(|(marks, _)| marks)
    }

    /// The same, and whether they had to go to the data folder; `None` when the marks are as they were, and nothing went
    /// anywhere.
    pub fn mark_somewhere(&self, change: impl FnOnce(&mut Marks)) -> Result<(Marks, Option<bool>), SaveError> {
        wait_for(&self.hidden);
        let (mut marks, mut changed) = (Marks::default(), false);
        let went = self.store(|r| {
            let before = r.marks;
            change(&mut r.marks);
            marks = r.marks;
            changed = marks != before;
            changed
        })?;
        Ok((marks, changed.then(|| self.is_in_data(went.as_ref()))))
    }

    /// Writes the marks, keeping the edits on disk.
    pub fn save_marks(&self, marks: &Marks) -> Result<Option<PathBuf>, SaveError> {
        wait_for(&self.hidden);
        self.store(|r| {
            r.marks = *marks;
            true
        })
    }

    /// Writes the edits in the hidden folder, or in the data folder when the photo's folder
    /// refuses.
    /// Returns where they went. Each write replaces the file whole, so a crash leaves the
    /// old file or the new one, never half of one.
    /// Keeps the marks on disk. A photo left with neither edits nor marks has no file: the
    /// result is then `None`.
    /// Refused when the last [`EditsFile::load`] did not reach the edits: these would be written over them.
    pub fn save(&self, edits: &Edits) -> Result<Option<PathBuf>, SaveError> {
        changed();
        wait_for(&self.hidden);
        self.save_now(edits, true)
    }

    /// As [`EditsFile::save`], for a photo that is not on the screen: that its earlier edits were kept aside, if the last
    /// [`EditsFile::load`] found it, is still to be told when it opens.
    pub(crate) fn save_unseen(&self, edits: &Edits) -> Result<Option<PathBuf>, SaveError> {
        changed();
        wait_for(&self.hidden);
        self.save_now(edits, false)
    }

    /// As [`EditsFile::save`], on another thread, after what was asked for before: the caller does not wait for the disk.
    /// `done` is told, on that thread, where these edits went or why they could not be written; not when later ones of the
    /// same photo took their place first. Anything else asked of this photo's files waits for them, and [`crate::wait_for_writes`] for all.
    pub fn save_later(&self, edits: &Edits, done: impl FnOnce(Result<Option<PathBuf>, SaveError>) + Send + 'static) {
        changed();
        let (file, edits) = (self.clone(), edits.clone());
        *self.unsaved() = Some(edits.clone());
        // one that will be refused takes the place of none
        push(&self.hidden, !self.not_reached.get(), Box::new(move || done(file.save_if(&edits, true, |_| true))));
    }

    /// True while the last edits asked for are not written.
    pub fn has_unsaved(&self) -> bool {
        self.unsaved().is_some()
    }

    /// The last edits asked for are not to be tried again: others came after them.
    pub fn forget_unsaved(&self) {
        self.unsaved().take();
    }

    /// Writes again the last edits asked for, if they could not be written, after all that is on its way: by then they may
    /// be there. Not over what another did since these were read or written last, which stays: these have a copy beside
    /// it, and `done` is told [`SaveError::Overtaken`]. They have one too when what is there is of a newer version, or
    /// they cannot be written, if any place takes it.
    pub fn save_again_later(&self, done: impl FnOnce(Result<Option<PathBuf>, SaveError>) + Send + 'static) {
        changed();
        let file = self.clone();
        push(&self.hidden, false, Box::new(move || {
            let Some(edits) = file.unsaved().clone() else { return done(Ok(None)) };
            let mut newer = None;
            let went = file.save_if(&edits, true, |there| {
                newer = Some(there.clone()).filter(|there| file.is_of_another(there));
                newer.is_none()
            });
            let overtaken = |at: &PathBuf| Err(match file.keep_beside(&edits, at) {
                Ok((kept, None)) => SaveError::Overtaken { kept },
                Ok((kept, Some(why))) => SaveError::Kept { kept, why: why.into() },
                Err(e) => e,
            });
            let kept = match (newer, went) {
                (Some(newer), went) if newer == edits => went,
                (Some(newer), _) => overtaken(file.place_of(&newer)),
                (None, Err(SaveError::Newer { path, .. })) => overtaken(&path),
                // nobody knows what is there, or whose; or it is damaged, and has no copy where the folder refuses
                (None, Err(why)) => Err(match file.keep_beside(&edits, &file.hidden) {
                    Ok((kept, _)) => SaveError::Kept { kept, why: why.into() },
                    // nowhere else either: the first reason is the one to say
                    Err(_) => why,
                }),
                (None, went) => went,
            };
            // tried again while the copy is not where it is said to be
            if matches!(kept, Ok(_) | Err(SaveError::Overtaken { .. })) {
                file.unsaved().take_if(|last| *last == edits);
            }
            done(kept);
        }));
    }

    /// The file the `newer` edits are in.
    fn place_of(&self, newer: &Edits) -> &PathBuf {
        let has = |path: &PathBuf| read(path).ok().flatten().is_some_and(|r| r.edits == *newer);
        if has(&self.fallback) && !has(&self.hidden) && !has(&self.beside) { &self.fallback } else { &self.hidden }
    }

    /// Keeps the `edits` in a copy beside the file `at`, which stays, or in the other place (the photo's folder, the data
    /// folder) when that one refuses. Gives the copy, and why it is not beside, when it is not.
    fn keep_beside(&self, edits: &Edits, at: &PathBuf) -> Result<(PathBuf, Option<SaveError>), SaveError> {
        let bytes = text_of(&OnDisk { version: version_of(edits), edits: edits.clone(), ..Default::default() }).into_bytes();
        let keep = |file: &PathBuf| {
            let (kept, new) = file.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| keep_aside(file, &bytes)).map_err(|e| SaveError::Io { path: file.clone(), reason: e.to_string() })?;
            if !new {
                // it stands for these too, and from now on is not the last step of anybody's
                copies().retain(|_, (path, _)| *path != kept);
            }
            Ok(kept)
        };
        let other = if *at == self.fallback { &self.hidden } else { &self.fallback };
        keep(at).map(|kept| (kept, None)).or_else(|why| Ok((keep(other)?, Some(why))))
    }

    /// The edits `there` are not the ones this one read or wrote last. None there is nobody's work, unless another of this
    /// run of the program undid them all.
    ///
    /// shortcut: edits all undone in another computer are taken for none; say it in the file if that is ever missed.
    fn is_of_another(&self, there: &Edits) -> bool {
        let undone = || written().as_ref().and_then(|w| w.get(&self.hidden)).is_some_and(|(who, last)| *who != self.writer && last == there);
        let known = self.hidden_then().as_ref() == Some(there);
        !known && self.seen().as_ref().is_some_and(|seen| seen != there) && (*there != Edits::default() || undone())
    }

    fn save_now(&self, edits: &Edits, told: bool) -> Result<Option<PathBuf>, SaveError> {
        *self.unsaved() = Some(edits.clone());
        self.save_if(edits, told, |_| true)
    }

    /// Writes them if what is there now is `good` to be written over.
    fn save_if(&self, edits: &Edits, told: bool, good: impl FnOnce(&Edits) -> bool) -> Result<Option<PathBuf>, SaveError> {
        let mut wrote = false;
        let went = self.save_over(edits, told, |there| {
            wrote = good(there);
            wrote
        });
        if went.is_ok() && wrote {
            // later ones may have been asked for meanwhile
            self.unsaved().take_if(|last| last == edits);
            *self.seen() = Some(edits.clone());
            self.hidden_then().take();
            written().get_or_insert_default().insert(self.hidden.clone(), (self.writer, edits.clone()));
        }
        went
    }

    fn save_over(&self, edits: &Edits, told: bool, good: impl FnOnce(&Edits) -> bool) -> Result<Option<PathBuf>, SaveError> {
        if self.not_reached.get() {
            return Err(SaveError::NotRead { path: self.hidden.clone() });
        }
        self.store(|r| {
            if !good(&r.edits) {
                return false;
            }
            r.edits = edits.clone();
            r.kept_aside &= !told && self.kept_aside.get();
            true
        })
    }

    /// `kept` is a copy of the `edits` another had written over this one's. The copy of what the same one had written
    /// before goes: those were an earlier step of the same work, which it does not keep either when it is alone.
    fn one_copy_of_each(&self, edits: &Edits, kept: PathBuf, bytes: &[u8]) {
        let Some(who) = written().as_ref().and_then(|w| w.get(&self.hidden)).filter(|(_, last)| last == edits).map(|(who, _)| *who) else { return };
        let earlier = copies().insert((self.writer, who), (kept, hash(bytes)));
        // only while it is as it was left
        if let Some((path, _)) = earlier.filter(|(path, was)| modified(path).is_some() && bytes_of(path).is_ok_and(|b| b.is_some_and(|b| hash(&b) == *was))) {
            let _ = std::fs::remove_file(path);
        }
    }

    fn not_read(&self, e: &LoadError) -> SaveError {
        SaveError::Io { path: self.hidden.clone(), reason: e.to_string() }
    }

    /// Writes the photo's record as `change` leaves it, unless it says that nothing is to be written. No edits that the
    /// person did are deleted here without a copy: neither those not understood, nor those in a place that was not shown.
    fn store(&self, change: impl FnOnce(&mut OnDisk) -> bool) -> Result<Option<PathBuf>, SaveError> {
        let there = self.all_there()?;
        let in_data = |t: &There| *t.path == self.fallback;
        let first = there.iter().find(|t| !in_data(t));
        let nothing = OnDisk::default();
        let on_card = first.map_or(Some(&nothing), |t| t.record.as_ref());
        let on_top = |t: &There| self.on_top(t.record.as_ref().filter(|_| in_data(t))?, on_card?);
        // what the card had is gone from there, and what is here came after it
        let is_over = |t: &There| first.is_none() && t.record.as_ref().is_some_and(|r| self.knows_what_was_there(r));
        let newest = there.iter().position(|t| on_top(t).is_some());
        let mut after = first.and_then(|t| t.record.as_ref()).map(Beside::of).unwrap_or_default();
        let two_marks = |r: &OnDisk| {
            let (were, there) = (r.came_after.as_ref().map(|b| b.marks).unwrap_or_default(), after.marks);
            marks_of_both(were, r.marks, there) != marks_of_both(were, there, r.marks)
        };
        let base = newest.or_else(|| there.iter().position(|t| t.record.is_some() && !is_over(t)));
        // a file not understood that comes before it is what the opening found: the window has none of these edits
        let before = base.and_then(|i| on_top(&there[i]).or_else(|| there[i].record.clone())).unwrap_or_default();
        // one in the data folder that does not say its photo may be of another
        let shown = newest.is_some() || base == Some(0) && (!in_data(&there[0]) || before.photo == *self.print());
        let seen = self.seen().as_ref().is_none_or(|seen| *seen == before.edits);
        // what this version does not know is of the file the record is made of; of the card's, if it changed there since
        let none = toml::Table::new();
        let changed_there = newest.is_some_and(|i| there[i].unknown_after != *first.map_or(&none, |t| &t.unknown));
        let made_of = if changed_there { first } else { base.map(|i| &there[i]) };
        let mut record = OnDisk { came_after: None, photo: None, ..before.clone() };
        record.kept_aside |= there.iter().any(|t| t.record.is_none());
        if !change(&mut record) {
            return Ok(None);
        }
        let (with_unknown, all_there) = text_with(&record, made_of, None);
        let has_unknown = with_unknown != text_of(&record);
        let aside = |t: &There| keep_aside(t.path, &t.bytes).or_else(|e| match t.record {
            // the photo's folder refuses: the copy goes where the edits will
            Some(_) if !in_data(t) => {
                self.fallback.parent().map_or(Ok(()), std::fs::create_dir_all)?;
                keep_aside(&self.fallback, &t.bytes)
            }
            _ => Err(e),
        }).map_err(|e| SaveError::Io { path: t.path.clone(), reason: e.to_string() });
        for (i, t) in there.iter().enumerate() {
            // the same mark given here and in the card, and not the same: the card's counts
            let conflict = newest == Some(i) && t.record.as_ref().is_some_and(&two_marks);
            let unknown_lost = !t.unknown.is_empty() && if made_of.is_some_and(|of| std::ptr::eq(of, t)) {
                !all_there
            } else if newest == Some(i) {
                t.unknown != t.unknown_after
            } else {
                (newest.is_none() || i != 0) && made_of.is_none_or(|of| of.unknown != t.unknown)
            };
            let lost = conflict || unknown_lost || match &t.record {
                None => true,
                Some(_) if base == Some(i) => !shown || !seen && record.edits != before.edits,
                // the ones the data folder came after are the only ones known to be old
                Some(_) if newest.is_some() && i == 0 => false,
                Some(r) => (&r.edits, r.marks) != (&before.edits, before.marks),
            };
            if lost {
                let (kept, new) = aside(t)?;
                if !new {
                    // the copy found stands for these too, and from now on is not the last step of anybody's
                    copies().retain(|_, (path, _)| *path != kept);
                } else if base == Some(i) && shown && !conflict && !unknown_lost {
                    self.one_copy_of_each(&before.edits, kept, &t.bytes);
                }
            }
        }
        // those not understood stay in their places until the new file is whole: cut short here, the next opening finds
        // them and tells
        let unread: Vec<&PathBuf> = there.iter().filter(|t| t.record.is_none()).map(|t| t.path).collect();
        let named: Vec<&str> = before.edits.masks.iter().filter_map(|m| m.shape.map()).collect();
        let maps: Vec<&str> = record.edits.masks.iter().filter_map(|m| m.shape.map()).collect();
        // before the edits are written: if they then are not, the next opening puts it right
        for edits in [&self.hidden, &self.fallback] {
            for id in named.iter().filter(|id| is_map_id(id) && !maps.contains(id)) {
                say_unnamed(edits, id);
            }
            for id in maps.iter().filter(|id| is_map_id(id)) {
                let _ = std::fs::remove_file(unnamed_path(edits, id));
            }
        }
        record.version = version_of(&record.edits);
        if record.edits == Edits::default() && record.marks.is_empty() && !record.kept_aside && !has_unknown {
            for path in [&self.hidden, &self.beside] {
                let _ = std::fs::remove_file(path);
            }
            let left = [&self.hidden, &self.beside].into_iter().find_map(|path| bytes_of(path).ok().flatten());
            if left.is_none() {
                let _ = std::fs::remove_file(&self.fallback);
                return Ok(None);
            }
            // the folder refuses: that there is nothing is said in the data folder
            after = left.and_then(|bytes| understand(&self.hidden, &bytes).ok()).as_ref().map(Beside::of).unwrap_or_default();
        }
        let (text, _) = text_with(&record, made_of, None);
        let in_hidden = self.hidden.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| write_whole(&self.hidden, text.as_bytes()));
        match in_hidden {
            Ok(()) => {
                // a map written while the photo's folder refused comes along
                for id in maps.into_iter().filter(|id| is_map_id(id)) {
                    let (here, there) = (map_path(&self.hidden, id), map_path(&self.fallback, id));
                    if !here.exists() && std::fs::read(&there).and_then(|bytes| write_whole(&here, &bytes)).is_ok() {
                        let _ = std::fs::remove_file(there);
                    }
                }
                // The copies elsewhere are read later and would be stale: the one Revela 0.1
                // left beside the photo moves here, the one in the data folder goes.
                let _ = std::fs::remove_file(&self.beside);
                let _ = std::fs::remove_file(&self.fallback);
                Ok(Some(self.hidden.clone()))
            }
            // it would be read before the one in the data folder, and not be understood again
            Err(e) if unread.iter().any(|path| *path != &self.fallback) => Err(SaveError::Io { path: self.hidden.clone(), reason: e.to_string() }),
            Err(_) => {
                if let Some(dir) = self.fallback.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| SaveError::Io { path: dir.to_path_buf(), reason: e.to_string() })?;
                }
                // whoever reads these reads those too
                record.version = record.version.max(version_of(&after.edits));
                record.came_after = Some(after);
                record.photo = self.print().clone();
                let (text, _) = text_with(&record, made_of, first);
                write_whole(&self.fallback, text.as_bytes()).map_err(|e| SaveError::Io { path: self.fallback.clone(), reason: e.to_string() })?;
                Ok(Some(self.fallback.clone()))
            }
        }
    }

    /// Where the edits may be, in the order they are looked for.
    fn places(&self) -> [&PathBuf; 3] {
        [&self.hidden, &self.beside, &self.fallback]
    }

    /// The files there, in the order of the places. An error, before anything is touched, when one is of a newer version or
    /// could not be reached.
    fn all_there(&self) -> Result<Vec<There<'_>>, SaveError> {
        let mut found = vec![];
        for path in self.places() {
            let Some(bytes) = bytes_of(path).map_err(|e| self.not_read(&e))? else { continue };
            let record = match understand(path, &bytes) {
                Ok(r) => Some(r),
                Err(LoadError::Unreadable { .. }) => None,
                Err(LoadError::Newer { path, version }) => return Err(SaveError::Newer { path, version }),
                Err(LoadError::NotReached { path, reason }) => return Err(SaveError::Io { path, reason }),
            };
            found.push(There::new(path, bytes, record));
        }
        Ok(found)
    }

    /// Writes a mask's map (the bytes of its file) where the edits go, whole or not at all, and returns
    /// the name the edits call it by: the hash of the bytes, so the same map is one file and a damaged one
    /// is told from its name.
    pub fn save_map(&self, bytes: &[u8]) -> Result<String, SaveError> {
        wait_for(&self.hidden);
        self.save_map_now(bytes)
    }

    /// As [`EditsFile::save_map`], on another thread as [`EditsFile::save_later`]; `done` is told there how it went.
    pub fn save_map_later(&self, bytes: Vec<u8>, done: impl FnOnce(Result<String, SaveError>) + Send + 'static) {
        let file = self.clone();
        push(&self.hidden, false, Box::new(move || done(file.save_map_now(&bytes))));
    }

    fn save_map_now(&self, bytes: &[u8]) -> Result<String, SaveError> {
        self.all_there()?;
        let id = format!("{:016x}", fnv1a(bytes));
        let write = |edits: &Path| -> std::io::Result<()> {
            edits.parent().map_or(Ok(()), std::fs::create_dir_all)?;
            write_whole(&map_path(edits, &id), bytes)?;
            // found again: no mask names it yet, and the thirty days start over
            let _ = std::fs::remove_file(unnamed_path(edits, &id));
            Ok(())
        };
        if write(&self.hidden).is_err() {
            write(&self.fallback).map_err(|e| SaveError::Io { path: map_path(&self.fallback, &id), reason: e.to_string() })?;
        }
        Ok(id)
    }

    /// The bytes of the map the edits call `id`, or why they cannot be had. Only a file of this photo's
    /// own can be reached: a name that is not a hash names nothing, and a link is not followed.
    pub fn load_map(&self, id: &str) -> Result<Vec<u8>, String> {
        if !is_map_id(id) {
            return Err("not the name of a map".into());
        }
        let bytes = read_map([&self.hidden, &self.fallback].map(|e| map_path(e, id)), || ())?;
        if format!("{:016x}", fnv1a(&bytes)) != id {
            return Err("damaged".into());
        }
        Ok(bytes)
    }

    /// For when the photo is opened: deletes what earlier times left, by what [`EditsFile::load`] has just
    /// `loaded`. That is this photo's maps no mask names and none has named for [`UNNAMED_FOR`], and a temporary file
    /// of a write cut short. A map seen unnamed for the first time only starts to wait: the edits may have been changed
    /// by something else, and come back. Edits that could not be read may name any map: then nothing is touched, and
    /// while a file of them kept aside is there no map goes. One kept aside that can be read keeps the maps it names, and
    /// so does one in another of the places that was not the one shown. A time that cannot be read, or still to come,
    /// keeps the file.
    pub fn clean(&self, loaded: &Result<Option<Edits>, LoadError>) {
        wait_for(&self.hidden);
        let Ok(edits) = loaded else { return };
        let masks = edits.as_ref().map_or(&[][..], |e| &e.masks);
        let named = |id: &str| masks.iter().any(|m| m.shape.map() == Some(id));
        for file in [&self.hidden, &self.fallback] {
            for (path, rest) in beginning_with(file) {
                let of = |end: &str| rest.strip_suffix(end).filter(|id| is_map_id(id));
                let old = |than: Duration| modified(&path).is_some_and(|t| t.elapsed().is_ok_and(|age| age > than));
                if rest == "tmp" || of(".map.tmp").is_some() {
                    if old(CUT_SHORT_AFTER) {
                        let _ = std::fs::remove_file(&path);
                    }
                } else if let Some(id) = of(".unnamed") {
                    if named(id) || std::fs::symlink_metadata(map_path(file, id)).is_err() {
                        let _ = std::fs::remove_file(&path);
                    }
                } else if let Some(id) = of(".map").filter(|id| !named(id)) {
                    let since = unnamed_path(file, id);
                    // older than the map, or than the first of them: the clock was wrong, then or when the map was made
                    let good = |t: &SystemTime| *t >= SystemTime::UNIX_EPOCH + Duration::from_secs(FIRST_UNNAMED) && modified(&path).is_some_and(|map| *t >= map);
                    match modified(&since).filter(good) {
                        None => say_unnamed(file, id),
                        Some(t) if t.elapsed().is_ok_and(|age| age > UNNAMED_FOR) && self.named_elsewhere().is_some_and(|aside| !aside.iter().any(|of| of == id)) => {
                            let _ = std::fs::remove_file(&path);
                            let _ = std::fs::remove_file(since);
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }

    /// The maps that the edits in any of the places name, and those kept aside; `None` when some of them cannot be read,
    /// and may name any.
    fn named_elsewhere(&self) -> Option<Vec<String>> {
        let mut maps = vec![];
        let aside = self.places().into_iter().flat_map(|file| beginning_with(file)).filter(|(_, rest)| is_aside(rest)).map(|(path, _)| path);
        for path in self.places().into_iter().cloned().chain(aside) {
            let Some(bytes) = bytes_of(&path).ok()? else { continue };
            let edits = understand(&path, &bytes).ok()?.edits;
            maps.extend(edits.masks.iter().filter_map(|m| m.shape.map().map(str::to_owned)));
        }
        Some(maps)
    }

    /// True while edits that could not be read wait beside the ones in use.
    fn has_one_kept_aside(&self) -> bool {
        self.places().into_iter().any(|file| beginning_with(file).any(|(_, rest)| is_aside(&rest)))
    }
}

/// The end of the name of a copy that [`keep_aside`] made.
fn is_aside(rest: &str) -> bool {
    rest == "unread" || rest.starts_with("unread-")
}

fn copies() -> MutexGuard<'static, BTreeMap<(u64, u64), (PathBuf, String)>> {
    COPIES.lock().unwrap_or_else(|e| e.into_inner())
}

fn written() -> MutexGuard<'static, Option<HashMap<PathBuf, (u64, Edits)>>> {
    WRITTEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The files in the folder of `edits` whose names are its own, a point and something more, and what more.
fn beginning_with(edits: &Path) -> impl Iterator<Item = (PathBuf, String)> {
    // by its bytes: a photo's name may not be UTF-8
    let name = edits.file_name().map(|n| [n.as_encoded_bytes(), b"."].concat());
    let entries = edits.parent().and_then(|dir| std::fs::read_dir(dir).ok());
    entries.into_iter().flatten().flatten().filter_map(move |e| Some((e.path(), std::str::from_utf8(e.file_name().as_encoded_bytes().strip_prefix(name.as_deref()?)?).ok()?.to_owned())))
}

/// When the very file in `path` was last written; a link is not followed.
fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::symlink_metadata(path).ok().filter(|m| m.is_file())?.modified().ok()
}

fn is_map_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn with_end(path: &Path, end: &str) -> PathBuf {
    let mut path = path.as_os_str().to_owned();
    path.push(end);
    path.into()
}

/// The map `id` of the photo whose edits are in `edits`: beside them, under their name.
fn map_path(edits: &Path, id: &str) -> PathBuf {
    with_end(edits, &format!(".{id}.map"))
}

/// The empty file whose time says since when no mask names the map `id`.
fn unnamed_path(edits: &Path, id: &str) -> PathBuf {
    with_end(edits, &format!(".{id}.unnamed"))
}

/// From now on no mask names the map `id`, if it is there. Where this cannot be written nothing says so, and the map stays.
fn say_unnamed(edits: &Path, id: &str) {
    if modified(&map_path(edits, id)).is_some() {
        let path = unnamed_path(edits, id);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::File::create_new(path);
    }
}

/// Keeps the `bytes` of an edits file that was read and not understood under a free name beside it, which nothing here
/// deletes but [`EditsFile::one_copy_of_each`]; the file itself is left where it is. What is there already, from a change
/// cut short, is not kept twice. Gives the copy, by its real path, and whether it is new. The maps it may name stay as
/// long as it does.
fn keep_aside(path: &Path, bytes: &[u8]) -> std::io::Result<(PathBuf, bool)> {
    let real = |kept: PathBuf| kept.canonicalize().unwrap_or(kept);
    for n in 1.. {
        let kept = with_end(path, &if n == 1 { ".unread".into() } else { format!(".unread-{n}") });
        match std::fs::File::create_new(&kept) {
            Ok(mut f) => {
                let written = f.write_all(bytes).and_then(|()| f.sync_all()).inspect_err(|_| {
                    let _ = std::fs::remove_file(&kept);
                });
                return written.map(|()| (real(kept), true));
            }
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) if modified(&kept).is_some() && std::fs::read(&kept).is_ok_and(|had| had == bytes) => return Ok((real(kept), false)),
            Err(_) => {}
        }
    }
    unreachable!("the names do not end")
}

/// The bytes of the first of `places` that is there. What is read is the very file that was looked at, and no
/// more of it than a map may have: one put in its place meanwhile (`between` the two, for the tests) is refused.
fn read_map(places: [PathBuf; 2], between: impl FnOnce()) -> Result<Vec<u8>, String> {
    let (path, looked) = places.into_iter().find_map(|p| std::fs::symlink_metadata(&p).ok().map(|m| (p, m))).ok_or("missing")?;
    let not_a_map = || Err("not a map".into());
    if !looked.is_file() {
        return not_a_map();
    }
    between();
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let opened = file.metadata().map_err(|e| e.to_string())?;
    if (opened.dev(), opened.ino()) != (looked.dev(), looked.ino()) || opened.len() > MAP_MOST {
        return not_a_map();
    }
    let mut bytes = vec![];
    file.take(MAP_MOST).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

fn read(path: &Path) -> Result<Option<OnDisk>, LoadError> {
    bytes_of(path)?.map(|bytes| understand(path, &bytes)).transpose()
}

fn bytes_of(path: &Path) -> Result<Option<Vec<u8>>, LoadError> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(LoadError::NotReached { path: path.into(), reason: e.to_string() }),
    }
}

/// What the file in `path`, with these `bytes` in it, says.
fn understand(path: &Path, bytes: &[u8]) -> Result<OnDisk, LoadError> {
    let unreadable = |reason: String| LoadError::Unreadable { path: path.into(), reason };
    let text = std::str::from_utf8(bytes).map_err(|e| unreadable(e.to_string()))?;
    let value: toml::Table = text.parse().map_err(|e: toml::de::Error| unreadable(e.to_string()))?;
    let version = value.get("version").and_then(|v| v.as_integer()).ok_or_else(|| unreadable("no version".into()))?;
    if version > VERSION as i64 {
        return Err(LoadError::Newer { path: path.into(), version: version as u32 });
    }
    toml::from_str(text).map_err(|e| unreadable(e.to_string()))
}

/// Writes a temporary file beside `path`, then puts it in its place. The temporary file is always one made
/// here: what is found under its name (left by a crash, or a link put there) goes away unopened.
fn write_whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = with_end(path, ".tmp");
    let result = (|| {
        let mut f = create_fresh(&tmp)?;
        f.write_all(bytes)?;
        #[cfg(any(test, feature = "probe"))]
        slow_disk::wait(path);
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// A disk that takes its time, for the tests.
#[cfg(any(test, feature = "probe"))]
pub mod slow_disk {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::Duration;

    /// The folder, the time, how many writes there were and how many of them were let go.
    static SLOW: Mutex<Vec<(PathBuf, Duration, usize, usize)>> = Mutex::new(vec![]);

    /// From now on each write under `dir` takes `time` more; none with no time.
    pub fn set(dir: &Path, time: Duration) {
        let mut slow = SLOW.lock().unwrap();
        match slow.iter_mut().find(|s| s.0 == dir) {
            Some(s) => s.1 = time,
            None => slow.push((dir.into(), time, 0, 0)),
        }
    }

    /// How many writes there were under `dir` since it was first set.
    pub fn writes(dir: &Path) -> usize {
        SLOW.lock().unwrap().iter().find(|s| s.0 == dir).map_or(0, |s| s.2)
    }

    /// The write going on under `dir` waits no more; those after it do.
    #[cfg(feature = "probe")]
    pub fn let_go(dir: &Path) {
        SLOW.lock().unwrap().iter_mut().filter(|s| s.0 == dir).for_each(|s| s.3 = s.2);
    }

    pub(super) fn wait(path: &Path) {
        let start = std::time::Instant::now();
        let Some(nth) = SLOW.lock().unwrap().iter_mut().find(|s| path.starts_with(&s.0)).map(|s| {
            s.2 += 1;
            s.2
        }) else { return };
        while SLOW.lock().unwrap().iter().any(|s| path.starts_with(&s.0) && s.3 < nth && start.elapsed() < s.1) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A new file at `tmp`, in place of what an earlier time left there: a link is taken away, not written through.
pub fn create_fresh(tmp: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::create_new(tmp).or_else(|e| {
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(e);
        }
        std::fs::remove_file(tmp)?;
        std::fs::File::create_new(tmp)
    })
}

/// Which photo it is, whatever its name: its size and the hash of its beginning, where a camera writes the date and the
/// small picture. How much of it is our own design: enough for both, and little to read from a slow card. `None` when it
/// cannot be read.
fn print_of(photo: &Path) -> Option<String> {
    let mut start = vec![];
    let file = std::fs::File::open(photo).ok()?;
    let size = file.metadata().ok()?.len();
    file.take(64 * 1024).read_to_end(&mut start).ok()?;
    Some(format!("{size}-{}", hash(&start)))
}

/// How many photos of one path the data folder tells apart by looking in each file: cards mounted one after the other in
/// the same place. Our own design: more than a person has locked at a time.
const SLOTS: u32 = 16;

/// Of the places the data folder may have a photo's edits in: where they are, else one that does not say whose it is (an
/// earlier version wrote it, always in the first), else a free one. The photo is read only when there is something in one.
fn place_in_data(named: impl Fn(&str) -> PathBuf, print: impl FnOnce() -> Option<String>) -> PathBuf {
    let places: Vec<_> = (1..=SLOTS).map(|n| if n == 1 { named("") } else { named(&format!("{n}-")) }).collect();
    let taken: Vec<_> = places.iter().filter(|p| p.symlink_metadata().is_ok()).collect();
    let print = if taken.is_empty() { None } else { print() };
    let Some(print) = print else { return places[0].clone() };
    // one that says of no photo, or cannot be read at all, may be this photo's: it is told, and never written over
    let whose: Vec<_> = taken.iter().map(|p| (*p, bytes_of(p).ok().flatten().and_then(|bytes| photo_of(p, &bytes)))).collect();
    let of = |photo: Option<&String>| whose.iter().find(|(_, w)| w.as_ref() == photo).map(|(p, _)| *p);
    // with all of them taken the photo has one of its own name, and keeps it when another is free again
    // shortcut: it is not looked for once every one of them is free, for then the photo is not read; list the folder if someone has that many.
    let own = named(&format!("{print}-"));
    let has_own = own.symlink_metadata().is_ok();
    let place = of(Some(&print)).or(has_own.then_some(&own)).or_else(|| of(None)).or_else(|| places.iter().find(|p| !taken.contains(p)));
    place.unwrap_or(&own).clone()
}

/// The photo that a file of the data folder says it is of, also when the rest of it is damaged or of a newer version.
fn photo_of(path: &Path, bytes: &[u8]) -> Option<String> {
    match understand(path, bytes) {
        Ok(record) => record.photo,
        Err(_) => String::from_utf8_lossy(bytes).lines().find_map(|l| Some(l.strip_prefix("photo = \"")?.strip_suffix('"')?.to_owned())),
    }
}

fn hash(bytes: &[u8]) -> String {
    format!("{:016x}", fnv1a(bytes))
}

/// FNV-1a, 64 bits: a fixed hash, so the same path gives the same name in every build.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not by `eprintln!`: what that says of a test that passes is not shown.
    fn skipped() {
        let _ = std::io::stderr().write_all(b"skipped, running as a user who writes anywhere\n");
    }
    use std::os::unix::fs::PermissionsExt;

    fn some() -> Edits {
        Edits { exposure: 0.5, contrast: -0.25, saturation: 0.125, shadows: 0.5, temperature: -0.25, look: Some(crate::LookChoice { id: "from-a-later-version".into(), intensity: 0.6 }), curves: crate::Curves { all: crate::Curve(vec![[0.0, 0.05], [0.5, 0.55], [1.0, 1.0]]), ..Default::default() }, ..Default::default() }
    }

    #[test]
    fn edits_go_to_the_hidden_folder_and_come_back() {
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("a.ARW");
        std::fs::write(&photo, b"raw").unwrap();
        let f = EditsFile::new(&photo, &d.path().join("data"));
        assert_eq!(f.load().unwrap(), None);
        assert_eq!(f.save(&some()).unwrap(), Some(d.path().join(".revela").join("a.ARW.revela")));
        assert_eq!(f.load().unwrap(), Some(some()));
        assert_eq!(std::fs::read(&photo).unwrap(), b"raw", "the photo is never written");
        let mut left: Vec<_> = std::fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, [".revela", "a.ARW"], "the folder shows only the photo");
        assert!(!d.path().join(".revela").join("a.ARW.revela.tmp").exists());
    }

    #[test]
    fn a_file_left_beside_the_photo_is_read_and_moved_on_save() {
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("old.jpg");
        let beside = d.path().join("old.jpg.revela");
        std::fs::write(&beside, "version = 1\n[edits]\nexposure = 1.5\n").unwrap();
        let f = EditsFile::new(&photo, &d.path().join("data"));
        assert_eq!(f.load().unwrap(), Some(Edits { exposure: 1.5, ..Default::default() }));
        f.save(&some()).unwrap();
        assert!(!beside.exists(), "moved into the hidden folder");
        assert_eq!(f.load().unwrap(), Some(some()));
    }

    #[test]
    fn a_folder_that_refuses_sends_them_to_the_data_folder() {
        let d = tempfile::tempdir().unwrap();
        let ro = d.path().join("card");
        std::fs::create_dir(&ro).unwrap();
        let photo = ro.join("b.jpg");
        std::fs::write(&photo, b"jpg").unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(ro.join("probe"), b"").is_ok() {
            return skipped();
        }
        let data = d.path().join("data");
        let f = EditsFile::new(&photo, &data);
        let went = f.save(&some()).unwrap().unwrap();
        assert!(went.starts_with(data.join("edits")), "{}", went.display());
        assert_eq!(f.load().unwrap(), Some(some()));
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The photo already has edits beside it, and then the folder takes no more writing.
    #[test]
    fn a_folder_that_begins_to_refuse_loses_none_of_the_changes() {
        let d = tempfile::tempdir().unwrap();
        let card = d.path().join("card");
        std::fs::create_dir(&card).unwrap();
        let f = || EditsFile::new(&card.join("b.jpg"), &d.path().join("data"));
        let edits = |exposure: f32| Edits { exposure, ..Default::default() };
        let locked = |yes: bool| {
            for dir in [card.join(FOLDER), card.clone()] {
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(if yes { 0o555 } else { 0o755 })).unwrap();
            }
        };
        let star = |stars| Marks { stars, ..Default::default() };
        f().save(&edits(0.1)).unwrap();
        let old = std::fs::read(f().hidden).unwrap();
        locked(true);
        if std::fs::write(card.join("probe"), b"").is_ok() {
            return skipped();
        }
        for exposure in [0.2, 0.3] {
            f().save(&edits(exposure)).unwrap();
            assert_eq!(f().load().unwrap(), Some(edits(exposure)), "what the person did last is what opens");
        }
        assert_eq!(f().mark(|m| m.stars = 2).unwrap(), star(2));
        assert_eq!(f().load_all().unwrap(), (edits(0.3), star(2)));
        // everything put back to nothing is a change as any other
        f().save(&Edits::default()).unwrap();
        f().mark(|m| m.stars = 0).unwrap();
        assert_eq!(f().load_all().unwrap(), Default::default());
        f().save(&edits(0.4)).unwrap();
        assert_eq!(std::fs::read(f().hidden).unwrap(), old);

        // the folder takes writing again: they go to their place, and nothing is left elsewhere
        locked(false);
        assert_eq!(f().mark(|m| m.stars = 5).unwrap(), star(5));
        assert_eq!(f().load_all().unwrap(), (edits(0.4), star(5)));
        assert!(!f().fallback.exists() && !with_end(&f().fallback, ".unread").exists());

        // the card was edited in another computer meanwhile: that is what opens, and the ones kept here are not deleted
        locked(true);
        f().save(&edits(0.6)).unwrap();
        locked(false);
        let here = std::fs::read(f().fallback).unwrap();
        std::fs::write(f().hidden, "version = 1\n[edits]\nexposure = 0.7\n").unwrap();
        assert_eq!(f().load().unwrap(), Some(edits(0.7)));
        f().save(&edits(0.8)).unwrap();
        assert_eq!((f().load().unwrap(), f().fallback.exists()), (Some(edits(0.8)), false));
        assert_eq!(std::fs::read(with_end(&f().fallback, ".unread")).unwrap(), here);
    }

    /// Edits in the data folder with others in the photo's: these open, as always, and those are not deleted without a copy.
    #[test]
    fn edits_that_were_not_shown_are_not_deleted_without_a_copy() {
        let there = "version = 1\n[edits]\nexposure = 0.9\n[marks]\nlabel = \"red\"\n";
        for (what, beside_the_photo) in [("read", "version = 1\n[edits]\nexposure = 0.1\n"), ("not understood", "not [ toml")] {
            let d = tempfile::tempdir().unwrap();
            let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
            for (path, text) in [(&f.hidden, beside_the_photo), (&f.fallback, there)] {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            let _ = f.load();
            f.save(&some()).unwrap();
            assert_eq!(f.load().unwrap(), Some(some()), "{what}");
            assert_eq!(std::fs::read_to_string(with_end(&f.fallback, ".unread")).ok().as_deref(), Some(there), "{what}");
        }
    }

    /// The window opened with none of them; a star brings them beside the photo, and then a slider writes what the window has.
    #[test]
    fn a_star_and_then_a_slider_leave_a_copy_of_the_edits_that_were_not_shown() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let there = "version = 1\n[edits]\nexposure = 0.9\n";
        for (path, text) in [(&f.hidden, "not [ toml"), (&f.fallback, there)] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        assert!(f.load().is_err());
        f.mark(|m| m.stars = 3).unwrap();
        f.save(&some()).unwrap();
        assert_eq!(f.load_all().unwrap(), (some(), Marks { stars: 3, ..Default::default() }));
        assert_eq!(std::fs::read_to_string(with_end(&f.fallback, ".unread")).ok().as_deref(), Some(there));
    }

    /// The data folder may have the newest ones: when it cannot be reached, the older ones beside the photo are not shown
    /// as if they were all.
    #[test]
    fn a_data_folder_that_is_not_reached_or_is_of_a_newer_version_is_said_on_opening() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        f.save(&some()).unwrap();
        std::fs::create_dir_all(&f.fallback).unwrap();
        assert!(matches!(f.load(), Err(LoadError::NotReached { .. })));
        std::fs::remove_dir(&f.fallback).unwrap();
        std::fs::write(&f.fallback, toml::to_string(&OnDisk { version: 1, edits: Edits { exposure: 0.9, ..Default::default() }, came_after: Some(Beside { edits: some(), ..Default::default() }), ..Default::default() }).unwrap()).unwrap();
        assert!(f.save(&Edits::default()).is_err(), "what the window has did not start from them");
        assert_eq!(f.load().unwrap(), Some(Edits { exposure: 0.9, ..Default::default() }));
        std::fs::write(&f.fallback, "version = 99\n").unwrap();
        assert!(matches!(f.load(), Err(LoadError::Newer { version: 99, .. })));
    }

    #[test]
    fn a_folder_that_refuses_with_two_files_of_edits_loses_no_change() {
        let d = tempfile::tempdir().unwrap();
        let card = d.path().join("card");
        std::fs::create_dir(&card).unwrap();
        let f = EditsFile::new(&card.join("b.jpg"), &d.path().join("data"));
        f.save(&Edits { exposure: 0.1, ..Default::default() }).unwrap();
        let old = "version = 1\n[edits]\nexposure = 0.7\n";
        std::fs::write(&f.beside, old).unwrap();
        let locked = |mode| [card.join(FOLDER), card.clone()].iter().for_each(|dir| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap());
        locked(0o555);
        if std::fs::write(card.join("probe"), b"").is_ok() {
            return skipped();
        }
        let saved = [f.save(&some()).is_ok(), f.save(&some()).is_ok()];
        let opened = f.load().unwrap();
        locked(0o755);
        assert_eq!((saved, opened), ([true, true], Some(some())));
        f.save(&Edits { exposure: 0.2, ..Default::default() }).unwrap();
        assert_eq!(std::fs::read_to_string(with_end(&f.fallback, ".unread")).unwrap(), old);
        assert!(!f.beside.exists() && !f.fallback.exists() && !with_end(&f.fallback, ".unread-2").exists());
    }

    /// A star or a colour given in another computer changes the card's file, and not the edits in it: the ones done here, when
    /// the card refused, go on being the photo's, and the mark given last in each place counts.
    #[test]
    fn a_mark_given_elsewhere_does_not_take_the_edits_done_here_off_the_photo() {
        let edits = |exposure: f32| Edits { exposure, ..Default::default() };
        // with edits in the card, with a mark alone, and with nothing
        for card_had in [Some((edits(0.1), 1)), Some((Edits::default(), 1)), None] {
            let d = tempfile::tempdir().unwrap();
            let card = d.path().join("card");
            std::fs::create_dir_all(card.join(FOLDER)).unwrap();
            std::fs::write(card.join("b.jpg"), "the photo").unwrap();
            let on = |data: &str| EditsFile::new(&card.join("b.jpg"), &d.path().join(data));
            let locked = |mode| [card.join(FOLDER), card.clone()].iter().for_each(|dir| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap());
            if let Some((e, stars)) = &card_had {
                on("here").save(e).unwrap();
                on("here").mark(|m| m.stars = *stars).unwrap();
            }
            let was = on("here").load_all().unwrap().1;
            locked(0o555);
            if std::fs::write(card.join("probe"), b"").is_ok() {
                return skipped();
            }
            on("here").save(&edits(0.6)).unwrap();
            on("here").mark(|m| m.label = Some(crate::Label::Red)).unwrap();
            locked(0o755);
            on("there").mark(|m| m.stars = 4).unwrap();
            let both = Marks { stars: 4, label: Some(crate::Label::Red), ..was };
            let said = format!("the card had {card_had:?}");
            assert_eq!(on("here").load().unwrap(), Some(edits(0.6)), "{said}");
            assert_eq!(on("here").load_all().unwrap(), (edits(0.6), both), "{said}");
            // still locked here, and changed again; then not
            locked(0o555);
            on("here").save(&edits(0.7)).unwrap();
            assert_eq!(on("here").load_all().unwrap(), (edits(0.7), both), "{said}");
            locked(0o755);
            on("here").save(&edits(0.8)).unwrap();
            assert_eq!(on("there").load_all().unwrap(), (edits(0.8), both), "{said}: in the card");
            assert!(!on("here").fallback.exists() && !on("here").has_one_kept_aside(), "{said}: nothing was lost, and there is no copy");

            // the same mark given differently in both: the card's counts, and what was here has a copy
            locked(0o555);
            on("here").mark(|m| m.stars = 1).unwrap();
            let here = std::fs::read(on("here").fallback).unwrap();
            locked(0o755);
            on("there").mark(|m| m.stars = 5).unwrap();
            assert_eq!(on("here").load_marks().unwrap().stars, 5, "{said}");
            on("here").save(&edits(0.9)).unwrap();
            assert_eq!(on("there").load_all().unwrap(), (edits(0.9), Marks { stars: 5, ..both }), "{said}");
            assert_eq!(std::fs::read(with_end(&on("here").fallback, ".unread")).unwrap(), here, "{said}");
        }
    }

    /// A card that refused here what `here` does and took elsewhere what `there` does, once `first` is in it. Gives what this
    /// computer has of the photo after.
    fn after_both(first: impl Fn(&EditsFile), here: impl Fn(&EditsFile), there: impl Fn(&EditsFile)) -> Option<(tempfile::TempDir, EditsFile)> {
        let d = tempfile::tempdir().unwrap();
        let card = d.path().join("card");
        std::fs::create_dir_all(card.join(FOLDER)).unwrap();
        std::fs::write(card.join("b.jpg"), "the photo").unwrap();
        let on = |data: &str| EditsFile::new(&card.join("b.jpg"), &d.path().join(data));
        let locked = |mode| [card.join(FOLDER), card.clone()].iter().for_each(|dir| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap());
        first(&on("there"));
        locked(0o555);
        if std::fs::write(card.join("probe"), b"").is_ok() {
            skipped();
            return None;
        }
        here(&on("here"));
        locked(0o755);
        there(&on("there"));
        let f = on("here");
        Some((d, f))
    }

    fn mark_with(f: &EditsFile, change: impl FnOnce(&mut Marks)) {
        f.mark(change).unwrap();
    }

    /// Taken away there is changed there, also when nothing is left and the card's file goes.
    #[test]
    fn what_was_taken_away_elsewhere_does_not_come_back() {
        let edits = |exposure: f32| Edits { exposure, ..Default::default() };
        // the only mark; the edits done here stay
        let Some((_d, f)) = after_both(|f| mark_with(f, |m| m.stars = 2), |f| { f.save(&edits(0.6)).unwrap(); }, |f| mark_with(f, |m| m.stars = 0)) else { return };
        assert!(!f.hidden.exists());
        assert_eq!(f.load_all().unwrap(), (edits(0.6), Marks::default()));
        mark_with(&f, |m| m.flag = crate::Flag::Picked);
        assert_eq!(read(&f.hidden).unwrap().map(|r| (r.edits, r.marks)), Some((edits(0.6), Marks { flag: crate::Flag::Picked, ..Default::default() })), "nor is it written there again");
        // one mark of two, and the file stays
        let (_d, f) = after_both(|f| mark_with(f, |m| (m.stars, m.flag) = (2, crate::Flag::Picked)), |f| { f.save(&edits(0.6)).unwrap(); }, |f| mark_with(f, |m| m.flag = crate::Flag::None)).unwrap();
        assert_eq!(f.load_all().unwrap(), (edits(0.6), Marks { stars: 2, ..Default::default() }));
        // the edits too: what was done here has a copy when the photo is changed
        let (_d, f) = after_both(|f| { f.save(&edits(0.1)).unwrap(); }, |f| { f.save(&edits(0.6)).unwrap(); }, |f| { f.save(&Edits::default()).unwrap(); }).unwrap();
        assert!(!f.hidden.exists());
        assert_eq!(f.load_all().unwrap(), Default::default());
        let here = std::fs::read(&f.fallback).unwrap();
        mark_with(&f, |m| m.stars = 3);
        assert_eq!(f.load_all().unwrap(), (Edits::default(), Marks { stars: 3, ..Default::default() }));
        assert_eq!(std::fs::read(with_end(&f.fallback, ".unread")).unwrap(), here);
        // and nothing there before, nor now
        let (_d, f) = after_both(|_| (), |f| { f.save(&edits(0.6)).unwrap(); mark_with(f, |m| m.stars = 1); }, |_| ()).unwrap();
        assert_eq!(f.load_all().unwrap(), (edits(0.6), Marks { stars: 1, ..Default::default() }));
    }

    #[test]
    fn a_mark_here_and_edits_changed_elsewhere_give_the_card_s_and_a_copy() {
        let edits = |exposure: f32| Edits { exposure, ..Default::default() };
        let Some((_d, f)) = after_both(|f| { f.save(&edits(0.1)).unwrap(); }, |f| mark_with(f, |m| m.flag = crate::Flag::Rejected), |f| { f.save(&edits(0.2)).unwrap(); }) else { return };
        assert_eq!(f.load_all().unwrap(), (edits(0.2), Marks::default()));
        let here = std::fs::read(&f.fallback).unwrap();
        f.save(&edits(0.3)).unwrap();
        assert_eq!(std::fs::read(with_end(&f.fallback, ".unread")).unwrap(), here);
        // the flag alone, given in both: the same, no copy; another, the card's and a copy
        for (there, copies) in [(crate::Flag::Rejected, false), (crate::Flag::Picked, true)] {
            let (_d, f) = after_both(|f| { f.save(&edits(0.1)).unwrap(); }, |f| mark_with(f, |m| m.flag = crate::Flag::Rejected), |f| mark_with(f, |m| m.flag = there)).unwrap();
            assert_eq!(f.load_all().unwrap(), (edits(0.1), Marks { flag: there, ..Default::default() }));
            f.save(&edits(0.3)).unwrap();
            assert_eq!(f.has_one_kept_aside(), copies, "{there:?}");
        }
    }

    /// The masks are compared whole, with their strokes and the number of their map; and a setting of a later version, which
    /// this one does not know, takes nothing off the screen.
    #[test]
    fn masks_and_settings_not_known_are_compared_too() {
        let mut sky = with_map(Found::Sky, "0123456789abcdef");
        let brush = crate::Shape::Brush { strokes: vec![crate::Stroke { points: vec![[0.1, 0.2], [0.3, 0.4]], ..Default::default() }] };
        sky.masks.push(crate::Mask { name: "Pincel".into(), shape: brush, ..Default::default() });
        let here = Edits { exposure: 0.6, ..sky.clone() };
        let star = |f: &EditsFile| mark_with(f, |m| m.stars = 4);
        let Some((_d, f)) = after_both(|f| { f.save(&sky).unwrap(); }, |f| { f.save(&here).unwrap(); }, star) else { return };
        assert_eq!(f.load_all().unwrap(), (here.clone(), Marks { stars: 4, ..Default::default() }));
        let mut moved = sky.clone();
        let crate::Shape::Brush { strokes } = &mut moved.masks[1].shape else { unreachable!() };
        strokes[0].points[1] = [0.3, 0.5];
        let (_d, f) = after_both(|f| { f.save(&sky).unwrap(); }, |f| { f.save(&here).unwrap(); }, |f| { f.save(&moved).unwrap(); }).unwrap();
        assert_eq!(f.load().unwrap(), Some(moved));
        // only the map found again: the number of another
        let mut again = sky.clone();
        again.masks[0].shape = with_map(Found::Sky, "fedcba9876543210").masks.remove(0).shape;
        let (_d, f) = after_both(|f| { f.save(&sky).unwrap(); }, |f| { f.save(&here).unwrap(); }, |f| { f.save(&again).unwrap(); }).unwrap();
        assert_eq!(f.load().unwrap(), Some(again));
        let (_d, f) = after_both(|f| { f.save(&some()).unwrap(); }, |f| { f.save(&here).unwrap(); }, star).unwrap();
        for file in [&f.hidden, &f.fallback] {
            let text = std::fs::read_to_string(file).unwrap().replace("[edits]\n", "[edits]\nof_a_later_version = 0.5\n").replace("[came_after.edits]\n", "[came_after.edits]\nof_a_later_version = 0.5\n");
            assert!(text.contains("of_a_later_version"));
            std::fs::write(file, text).unwrap();
        }
        assert_eq!(f.load_all().unwrap(), (here, Marks { stars: 4, ..Default::default() }));
    }

    /// A later Revela writes in `file`, under `heading`, a setting this one does not know, or changes it.
    fn later(file: &Path, heading: &str, setting: &str) {
        let name = setting.split_once(" = ").unwrap().0;
        let text = std::fs::read_to_string(file).unwrap();
        let mut lines: Vec<_> = text.lines().filter(|l| !l.starts_with(name)).collect();
        match lines.iter().position(|l| *l == heading) {
            Some(at) => lines.insert(at + 1, setting),
            None => lines.extend([heading, setting]),
        }
        std::fs::write(file, lines.join("\n") + "\n").unwrap();
    }

    fn text(file: &Path) -> String {
        std::fs::read_to_string(file).unwrap()
    }

    /// How many copies there are, and whether one of them says `what`.
    fn aside(f: &EditsFile, what: &str) -> (usize, bool) {
        let all: Vec<_> = f.places().into_iter().flat_map(|file| beginning_with(file)).filter(|(_, rest)| is_aside(rest)).map(|(path, _)| text(&path)).collect();
        (all.len(), all.iter().any(|t| t.contains(what)))
    }

    /// The settings of a later version stay in the file through what is done here: a change, a mark, everything undone.
    #[test]
    fn what_a_later_version_wrote_is_written_back() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        f.save(&some()).unwrap();
        let known = text(&f.hidden);
        f.save(&some()).unwrap();
        assert_eq!(text(&f.hidden), known);
        mark_with(&f, |m| m.stars = 2);
        for (heading, setting) in [("[edits]", "halation = 0.3"), ("[edits.lens]", "breathing = true"), ("[edits.look]", "grade = \"warm\""), ("[marks]", "keywords = [\"sea\"]"), ("[of_a_later_version]", "by = \"maria\"")] {
            later(&f.hidden, heading, setting);
        }
        let all_there = |what: &str| {
            let text = text(&f.hidden);
            for part in ["halation = 0.3\n", "breathing = true", "grade = \"warm\"", "keywords = [\"sea\"]", "by = \"maria\""] {
                assert!(text.contains(part), "{what}, {part}: {text}");
            }
            assert_eq!(aside(&f, ""), (0, false), "{what}");
        };
        f.load().unwrap();
        let bright = Edits { exposure: 0.9, ..some() };
        f.save(&bright).unwrap();
        all_there("a change");
        assert_eq!(f.load_all().unwrap(), (bright.clone(), Marks { stars: 2, ..Default::default() }));
        mark_with(&f, |m| m.stars = 5);
        all_there("a mark");
        mark_with(&f, |m| m.stars = 0);
        all_there("no mark");
        assert_eq!(f.load_all().unwrap(), (bright, Marks::default()));
        // the look it was of is taken off: that does not fit anywhere, and has a copy
        f.save(&Edits::default()).unwrap();
        assert_eq!(f.load().unwrap(), Some(Edits::default()));
        assert!(text(&f.hidden).contains("halation = 0.3") && text(&f.hidden).contains("breathing = true") && !text(&f.hidden).contains("grade"));
        assert_eq!(aside(&f, "grade = \"warm\""), (1, true));
        f.save(&Edits::default()).unwrap();
        assert_eq!(aside(&f, "").0, 1);
    }

    /// A mask goes back as it was while nothing this version knows of it changes, and has a copy when something does.
    #[test]
    fn what_a_later_version_wrote_in_a_mask_stays_or_has_a_copy() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let sky = with_map(Found::Sky, "0123456789abcdef");
        f.save(&sky).unwrap();
        later(&f.hidden, "[[edits.masks]]", "blend = \"soft\"");
        f.load().unwrap();
        mark_with(&f, |m| m.stars = 3);
        let bright = Edits { exposure: 0.4, ..sky.clone() };
        f.save(&bright).unwrap();
        assert!(text(&f.hidden).contains("blend = \"soft\""));
        assert_eq!((f.load_all().unwrap(), aside(&f, "").0), ((bright.clone(), Marks { stars: 3, ..Default::default() }), 0));
        let mut hidden = bright;
        hidden.masks[0].visible = false;
        f.save(&hidden).unwrap();
        assert_eq!((f.load().unwrap(), aside(&f, "blend = \"soft\"")), (Some(hidden.clone()), (1, true)));
        f.save(&Edits { exposure: 0.5, ..hidden }).unwrap();
        assert_eq!(aside(&f, "").0, 1, "once");
    }

    /// What it wrote of a look stays with that look, however strong, and does not go to another.
    #[test]
    fn what_a_later_version_wrote_of_a_look_does_not_go_to_another() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let look = |id: &str, intensity| Edits { look: Some(crate::LookChoice { id: id.into(), intensity }), ..Default::default() };
        f.save(&look("one", 0.6)).unwrap();
        later(&f.hidden, "[edits.look]", "grade = \"warm\"");
        f.save(&look("one", 0.3)).unwrap();
        assert!(text(&f.hidden).contains("grade = \"warm\"") && aside(&f, "").0 == 0);
        f.save(&look("two", 0.3)).unwrap();
        assert!(!text(&f.hidden).contains("grade"), "{}", text(&f.hidden));
        assert_eq!((f.load().unwrap(), aside(&f, "grade = \"warm\"")), (Some(look("two", 0.3)), (1, true)));
    }

    /// Of several masks, or corrections, those that stay as they were keep what the later version wrote in them, wherever
    /// they are now; there is a copy when one of them changes or goes.
    #[test]
    fn what_a_later_version_wrote_in_one_mask_stays_when_another_changes() {
        let mask = |name: &str| crate::Mask { name: name.into(), ..Default::default() };
        let spot = |x| crate::Correction { points: vec![[x, 0.5]], ..Default::default() };
        let first = Edits { masks: vec![mask("a"), mask("b"), mask("a")], healing: vec![spot(0.1), spot(0.2)], ..Default::default() };
        let with = |change: &dyn Fn(&mut Edits)| {
            let mut edits = first.clone();
            change(&mut edits);
            edits
        };
        // what is left in the masks and in the corrections, in their order, and whether there is a copy
        let cases: [(Edits, [&[&str]; 2], bool); 8] = [
            (with(&|e| e.exposure = 0.5), [&["0", "1", "2"], &["0", "1"]], false),
            (with(&|e| e.masks.push(mask("c"))), [&["0", "1", "2", ""], &["0", "1"]], false),
            (with(&|e| e.masks.swap(0, 1)), [&["1", "0", "2"], &["0", "1"]], false),
            (with(&|e| e.masks[0].visible = false), [&["", "1", "2"], &["0", "1"]], true),
            (with(&|e| _ = e.masks.remove(1)), [&["0", "2"], &["0", "1"]], true),
            (with(&|e| e.healing.insert(0, spot(0.3))), [&["0", "1", "2"], &["", "0", "1"]], false),
            (with(&|e| e.healing[1].size = 0.2), [&["0", "1", "2"], &["0", ""]], true),
            (with(&|e| _ = e.healing.remove(0)), [&["0", "1", "2"], &["1"]], true),
        ];
        let mut wrong = vec![];
        for (at, (edits, left, copied)) in cases.into_iter().enumerate() {
            let d = tempfile::tempdir().unwrap();
            let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
            f.save(&first).unwrap();
            let mut file = table(&text(&f.hidden));
            for list in ["masks", "healing"] {
                for (i, item) in file["edits"][list].as_array_mut().unwrap().iter_mut().enumerate() {
                    item.as_table_mut().unwrap().insert("later".into(), i.to_string().into());
                }
            }
            std::fs::write(&f.hidden, toml::to_string(&file).unwrap()).unwrap();
            f.load().unwrap();
            f.save(&edits).unwrap();
            let file = table(&text(&f.hidden));
            let now = ["masks", "healing"].map(|list| file["edits"][list].as_array().unwrap().iter().map(|item| item.get("later").map_or("", |v| v.as_str().unwrap())).collect::<Vec<_>>());
            let (is, wanted) = ((now, aside(&f, "").0), (left.map(<[_]>::to_vec), usize::from(copied)));
            if is != wanted {
                wrong.push(format!("{at}: {is:?}, not {wanted:?}"));
            }
            assert_eq!(f.load().unwrap(), Some(edits), "{at}");
        }
        assert!(wrong.is_empty(), "{}", wrong.join("
"));
    }

    /// Values of any kind go back; when the copy of one that does not fit cannot be made, nothing is written; and edits
    /// tried again, after they could not be written, keep what is there too.
    #[test]
    fn what_a_later_version_wrote_is_never_lost_on_the_way() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("card/a.jpg"), &d.path().join("data"));
        f.save(&some()).unwrap();
        for setting in ["when = 2026-12-24T10:00:00Z", "grid = [[1, 2], [\"x\"]]", "none = []", "\"a strange.name\" = nan"] {
            later(&f.hidden, "[edits]", setting);
        }
        later(&f.hidden, "[edits.look]", "grade = \"warm\"");
        f.load().unwrap();
        let bright = Edits { exposure: 0.9, ..some() };
        f.save(&bright).unwrap();
        let all_there = |f: &EditsFile| {
            let edits = &table(&text(&f.hidden))["edits"];
            assert!(edits["when"].is_datetime() && edits["none"].as_array().unwrap().is_empty() && edits["a strange.name"].as_float().unwrap().is_nan());
            assert_eq!((edits["grid"].to_string(), edits["look"]["grade"].as_str()), ("[[1, 2], [\"x\"]]".into(), Some("warm")));
            assert_eq!(aside(f, "").0, 0);
        };
        all_there(&f);
        let data = d.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let locked = |mode| [f.hidden.parent().unwrap(), &data].iter().for_each(|dir| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap());
        locked(0o555);
        if std::fs::write(data.join("probe"), b"").is_ok() {
            return skipped();
        }
        let before = text(&f.hidden);
        f.save(&Edits { look: None, ..some() }).unwrap_err();
        let (tell, failed) = std::sync::mpsc::channel();
        f.save_later(&Edits { exposure: 0.2, ..some() }, move |r| tell.send(r.is_err()).unwrap());
        assert!(failed.recv().unwrap());
        assert_eq!(text(&f.hidden), before);
        locked(0o755);
        let (tell, went) = std::sync::mpsc::channel();
        f.save_again_later(move |r| tell.send(r.is_ok()).unwrap());
        assert!(went.recv().unwrap());
        all_there(&f);
        assert_eq!(f.load().unwrap(), Some(Edits { exposure: 0.2, ..some() }));
        // the folder takes the edits, and not a copy, for its name would be too long
        let f = EditsFile::new(&d.path().join("a".repeat(243)), &data);
        f.save(&some()).unwrap();
        later(&f.hidden, "[edits.look]", "grade = \"warm\"");
        f.load().unwrap();
        f.save(&bright).unwrap();
        let before = text(&f.hidden);
        f.save(&Edits { look: None, ..some() }).unwrap_err();
        assert_eq!(text(&f.hidden), before);
        // in a file beside the photo, where nobody looks while there is one in the hidden folder
        let f = EditsFile::new(&d.path().join("b.jpg"), &data);
        f.save(&some()).unwrap();
        std::fs::copy(&f.hidden, &f.beside).unwrap();
        later(&f.beside, "[edits]", "halation = 0.3");
        f.load().unwrap();
        f.save(&bright).unwrap();
        assert_eq!((f.beside.exists(), aside(&f, "halation = 0.3")), (false, (1, true)));
    }

    /// The card refuses: what the later version wrote comes along to the data folder, and goes back with it. Changed there
    /// meanwhile, that of the card counts, whatever is on top.
    #[test]
    fn what_a_later_version_wrote_on_a_card_that_refuses_comes_along() {
        let here = Edits { exposure: 0.6, ..some() };
        let first = |f: &EditsFile| {
            f.save(&some()).unwrap();
            later(&f.hidden, "[edits]", "halation = 0.3");
        };
        let change = |f: &EditsFile| {
            f.load().unwrap();
            f.save(&here).unwrap();
            let of: toml::Table = text(&f.fallback).parse().unwrap();
            assert_eq!([&of, of["came_after"].as_table().unwrap()].map(|t| t["edits"].get("halation").and_then(toml::Value::as_float)), [Some(0.3); 2]);
        };
        for (there, wanted) in [("", "halation = 0.3"), ("halation = 0.8", "halation = 0.8")] {
            let Some((_d, f)) = after_both(first, change, |f| if !there.is_empty() { later(&f.hidden, "[edits]", there) }) else { return };
            assert_eq!(f.load().unwrap(), Some(here.clone()));
            mark_with(&f, |m| m.stars = 1);
            assert_eq!((f.load_all().unwrap(), f.fallback.exists()), ((here.clone(), Marks { stars: 1, ..Default::default() }), false));
            assert!(text(&f.hidden).contains(wanted), "{there}: {}", text(&f.hidden));
            assert_eq!(aside(&f, "").0, 0, "{there}");
        }
        // taken away there meanwhile: it does not come back
        let gone = |f: &EditsFile| std::fs::write(&f.hidden, text(&f.hidden).replace("halation = 0.3\n", "")).unwrap();
        let (_d, f) = after_both(first, change, gone).unwrap();
        assert_eq!(f.load().unwrap(), Some(here.clone()));
        mark_with(&f, |m| m.stars = 1);
        assert_eq!((f.load().unwrap(), text(&f.hidden).contains("halation"), aside(&f, "").0), (Some(here.clone()), false, 0));
        // the card's file gone: neither do these edits, and what they had has a copy
        let (_d, f) = after_both(first, change, |f| std::fs::remove_file(&f.hidden).unwrap()).unwrap();
        assert_eq!(f.load_all().unwrap(), Default::default());
        mark_with(&f, |m| m.stars = 1);
        assert_eq!((text(&f.hidden).contains("halation"), aside(&f, "halation = 0.3")), (false, (1, true)));
        // changed in both places: the one here has a copy
        let both = |f: &EditsFile| {
            change(f);
            later(&f.fallback, "[edits]", "fog = 0.1");
        };
        let (_d, f) = after_both(first, both, |f| later(&f.hidden, "[edits]", "halation = 0.8")).unwrap();
        f.load().unwrap();
        mark_with(&f, |m| m.stars = 1);
        assert!(text(&f.hidden).contains("halation = 0.8"));
        assert_eq!((f.load().unwrap(), aside(&f, "fog = 0.1")), (Some(here), (1, true)));
    }

    /// What earlier versions wrote is all known.
    #[test]
    fn nothing_of_the_files_of_earlier_versions_is_unknown() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("a.jpg.revela");
        for old in [include_str!("../tests/old/0.1.5.revela"), include_str!("../tests/old/0.5.0.revela"), "version = 1\n", "version = 1\n[edits]\nexposure = 1.0\n", "version = 1\nkept_aside = true\n[marks]\nstars = 3\n"].map(str::to_owned).into_iter().chain([some(), with_map(Found::Subject, "0123456789abcdef")].map(|edits| text_of(&OnDisk { version: super::version_of(&edits), came_after: Some(Beside { edits: edits.clone(), marks: Marks { stars: 1, ..Default::default() } }), photo: Some("x".into()), edits, ..Default::default() }))) {
            let there = There::new(&path, old.clone().into_bytes(), Some(understand(&path, old.as_bytes()).unwrap()));
            assert_eq!((&there.unknown, &there.unknown_after), (&Default::default(), &Default::default()), "{old}");
        }
    }

    /// Of two windows with the photo, the last change of one gives its place in the queue to the other's, and none can be
    /// written: tried again, it is that change, and not the one before it.
    #[test]
    fn the_last_edits_asked_for_are_the_ones_tried_again() {
        let d = tempfile::tempdir().unwrap();
        let on = || EditsFile::new(&d.path().join("card/a.jpg"), &d.path().join("data"));
        let (one, other) = (on(), on());
        let bright = |exposure| Edits { exposure, ..Default::default() };
        one.save(&bright(0.1)).unwrap();
        other.load().unwrap();
        std::fs::create_dir_all(d.path().join("data")).unwrap();
        let locked = |mode| [one.hidden.parent().unwrap(), &d.path().join("data")].iter().for_each(|dir| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap());
        locked(0o555);
        if std::fs::write(d.path().join("data/probe"), b"").is_ok() {
            return skipped();
        }
        one.save(&bright(0.2)).unwrap_err();
        // the queue is held while these two are asked for
        let (go, held) = std::sync::mpsc::channel::<()>();
        push(Path::new("another"), false, Box::new(move || {
            let _ = held.recv();
        }));
        one.save_later(&bright(0.3), |_| panic!("the other's took its place"));
        let (tell, failed) = std::sync::mpsc::channel();
        other.save_later(&bright(0.4), move |r| tell.send(r.is_err()).unwrap());
        drop(go);
        assert!(failed.recv().unwrap());
        locked(0o755);
        one.save_again_later(|r| assert!(r.is_ok()));
        assert_eq!(on().load().unwrap(), Some(bright(0.3)));
    }

    /// Edits that could not be written, and lose to what another did since, have a copy beside that, which is not touched:
    /// in the photo's folder, or in the data folder when that is where the other's are. Both copies stay when a later
    /// version's setting also had one.
    #[test]
    fn edits_that_lose_to_newer_ones_have_a_copy() {
        let bright = |exposure| Edits { exposure, ..Default::default() };
        let look = |id: &str| Edits { look: Some(crate::LookChoice { id: id.into(), intensity: 0.6 }), ..Default::default() };
        for case in ["beside", "undone", "the same", "in the data folder", "the folder refuses again", "with a setting not known"] {
            let d = tempfile::tempdir().unwrap();
            let data = d.path().join("data");
            let on = || EditsFile::new(&d.path().join("card/a.jpg"), &data);
            let (ours, theirs) = (on(), on());
            ours.save(&look("one")).unwrap();
            ours.load().unwrap();
            theirs.load().unwrap();
            std::fs::create_dir_all(data.join("edits")).unwrap();
            let mode = |dir: &Path, mode| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
            let (card, data) = (ours.hidden.parent().unwrap(), data.join("edits"));
            mode(card, 0o555);
            mode(&data, 0o555);
            if std::fs::write(data.join("probe"), b"").is_ok() {
                return skipped();
            }
            ours.save(&bright(0.2)).unwrap_err();
            mode(&data, 0o755);
            if case != "in the data folder" {
                mode(card, 0o755);
            }
            if case == "with a setting not known" {
                later(&ours.hidden, "[edits.look]", "grade = \"warm\"");
            }
            let newer = match case {
                "undone" => bright(0.0),
                "the same" => bright(0.2),
                "with a setting not known" => look("two"),
                _ => bright(0.9),
            };
            let went = theirs.save(&newer).unwrap();
            let left = went.as_ref().map(|path| text(path));
            if case == "the folder refuses again" {
                mode(card, 0o555);
            }
            let again = || {
                let (tell, told) = std::sync::mpsc::channel();
                ours.save_again_later(move |r| tell.send(r.map_err(|e| e.to_string())).unwrap());
                told.recv().unwrap()
            };
            let told = again();
            assert_eq!((went.as_ref().map(|path| text(path)), on().load().unwrap().unwrap_or_default()), (left, newer), "{case}: what the other did");
            let copy = |file: &Path, end: &str| read(&with_end(file, end)).ok().flatten().map(|r| r.edits);
            let (place, end, copies) = match case {
                "the same" => (&ours.hidden, ".unread", 0),
                "in the data folder" | "the folder refuses again" => (&ours.fallback, ".unread", 1),
                "with a setting not known" => (&ours.hidden, ".unread-2", 2),
                _ => (&ours.hidden, ".unread", 1),
            };
            assert_eq!((copy(place, end), aside(&ours, "").0), ((case != "the same").then(|| bright(0.2)), copies), "{case}");
            assert_eq!(told.is_ok(), case == "the same", "{case}: {told:?}");
            // said until it is where it is said to be, and once
            assert_eq!((again().is_ok(), aside(&ours, "").0), (case != "the folder refuses again", copies), "{case}");
            mode(card, 0o755);
        }
    }

    /// Edits that were there when the photo was opened, under a file not understood that hid them, are not what another
    /// did since: those tried again take their place, and both have a copy.
    #[test]
    fn edits_hidden_by_a_file_not_understood_are_nobody_else_s() {
        let d = tempfile::tempdir().unwrap();
        let bright = |exposure| Edits { exposure, ..Default::default() };
        let f = EditsFile::new(&d.path().join("card/a.jpg"), &d.path().join("data"));
        std::fs::create_dir_all(f.hidden.parent().unwrap()).unwrap();
        std::fs::create_dir_all(f.fallback.parent().unwrap()).unwrap();
        std::fs::write(&f.hidden, "not of ours").unwrap();
        std::fs::write(&f.fallback, "version = 1\n[edits]\nexposure = 0.5\n").unwrap();
        f.load().unwrap_err();
        let mode = |mode| [f.hidden.parent().unwrap(), f.fallback.parent().unwrap()].iter().for_each(|dir| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap());
        mode(0o555);
        if std::fs::write(with_end(&f.hidden, ".probe"), b"").is_ok() {
            return skipped();
        }
        f.save(&bright(0.2)).unwrap_err();
        mode(0o755);
        let (tell, told) = std::sync::mpsc::channel();
        f.save_again_later(move |r| tell.send(r.is_ok()).unwrap());
        assert!(told.recv().unwrap());
        assert_eq!(f.load().unwrap(), Some(bright(0.2)));
        assert_eq!((aside(&f, "not of ours"), aside(&f, "exposure = 0.5"), aside(&f, "exposure = 0.2").1), ((2, true), (2, true), false));
    }

    /// They were not shown either: once that file is gone, they have a copy before the first change takes their place,
    /// written at once or tried again.
    #[test]
    fn edits_hidden_when_the_photo_was_opened_have_a_copy() {
        let bright = |exposure| Edits { exposure, ..Default::default() };
        for (again, old) in [(false, false), (false, true), (true, false)] {
            let d = tempfile::tempdir().unwrap();
            let f = EditsFile::new(&d.path().join("card/a.jpg"), &d.path().join("data"));
            let place = if old { &f.beside } else { &f.fallback };
            for file in [&f.hidden, place] {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            }
            std::fs::write(&f.hidden, "not of ours").unwrap();
            std::fs::write(place, "version = 1\n[edits]\nexposure = 0.5\n").unwrap();
            f.load().unwrap_err();
            std::fs::remove_file(&f.hidden).unwrap();
            if again {
                *f.unsaved() = Some(bright(0.2));
                let (tell, told) = std::sync::mpsc::channel();
                f.save_again_later(move |r| tell.send(r.is_ok()).unwrap());
                assert!(told.recv().unwrap(), "nobody else's");
            } else {
                f.save(&bright(0.2)).unwrap();
            }
            assert_eq!((f.load().unwrap(), aside(&f, "exposure = 0.5")), (Some(bright(0.2)), (1, true)), "again: {again}, of version 0.1: {old}");
        }
    }

    /// What another left and this version cannot read stays as it is, and the edits tried again have a copy.
    #[test]
    fn edits_that_cannot_be_compared_have_a_copy() {
        let bright = |exposure| Edits { exposure, ..Default::default() };
        for case in ["newer", "newer in the data folder", "newer in the data folder, and it refuses", "newer, and the folder refuses", "not read", "not read when opened", "damaged, and the folder refuses"] {
            let d = tempfile::tempdir().unwrap();
            let f = EditsFile::new(&d.path().join("card/a.jpg"), &d.path().join("data"));
            f.save(&bright(0.1)).unwrap();
            f.load().unwrap();
            std::fs::create_dir_all(f.fallback.parent().unwrap()).unwrap();
            let there = if case.starts_with("newer in the data folder") { &f.fallback } else { &f.hidden };
            let refuses = case.ends_with("the folder refuses");
            let newer = if case.starts_with("damaged") { "not of ours" } else { "version = 99\n[edits]\nexposure = 0.9\n" };
            std::fs::write(there, newer).unwrap();
            let mode = |path: &Path, mode| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
            if case.starts_with("not read") {
                mode(there, 0);
                if std::fs::read(there).is_ok() {
                    return skipped();
                }
            }
            if case == "not read when opened" || case.starts_with("damaged") {
                f.load().unwrap_err();
            }
            if case.ends_with("it refuses") {
                mode(f.fallback.parent().unwrap(), 0o555);
                if std::fs::write(with_end(&f.fallback, ".probe"), b"").is_ok() {
                    return skipped();
                }
            }
            if refuses {
                mode(f.hidden.parent().unwrap(), 0o555);
                if std::fs::write(with_end(&f.hidden, ".probe"), b"").is_ok() {
                    return skipped();
                }
            }
            f.save(&bright(0.2)).unwrap_err();
            let again = || {
                let (tell, told) = std::sync::mpsc::channel();
                f.save_again_later(move |r| tell.send(r).unwrap());
                told.recv().unwrap()
            };
            let said = again().unwrap_err();
            let overtaken = matches!(said, SaveError::Overtaken { .. });
            let place = if refuses || case == "newer in the data folder" { &f.fallback } else { &f.hidden };
            let kept = with_end(place, ".unread");
            assert_eq!(read(&kept).ok().flatten().map(|r| r.edits), Some(bright(0.2)), "{case}");
            assert_eq!(overtaken, matches!(case, "newer" | "newer in the data folder"), "{case}: {said}");
            if !overtaken {
                let SaveError::Kept { kept: told, why } = &said else { panic!("{case}: the copy is not told apart: {said}") };
                assert_eq!(told.canonicalize().unwrap(), kept.canonicalize().unwrap(), "{case}");
                assert!(matches!(**why, SaveError::Io { .. } | SaveError::NotRead { .. }) && !said.to_string().contains("changed elsewhere"), "{case}: {said}");
            }
            // tried again while it is not said that they lost, and with one copy
            assert_eq!((again().is_ok(), aside(&f, "").0), (overtaken, 1), "{case}");
            mode(f.hidden.parent().unwrap(), 0o755);
            mode(f.fallback.parent().unwrap(), 0o755);
            mode(there, 0o644);
            assert_eq!(std::fs::read_to_string(there).unwrap(), newer, "{case}: what the other did");
        }
    }

    /// What was written for some hours of development, and never published: the hash of the card's file.
    #[test]
    fn edits_kept_with_the_hash_of_the_cards_file_open_as_those_of_version_0_5_0() {
        let d = tempfile::tempdir().unwrap();
        let f = || EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        f().save(&some()).unwrap();
        let old = format!("version = 1\nafter = \"{}\"\n[edits]\nexposure = 0.9\n", hash(&std::fs::read(f().hidden).unwrap()));
        std::fs::create_dir_all(f().fallback.parent().unwrap()).unwrap();
        std::fs::write(f().fallback, &old).unwrap();
        assert_eq!(f().load().unwrap(), Some(some()), "the card's");
        f().save(&Edits { exposure: 0.2, ..Default::default() }).unwrap();
        assert_eq!(std::fs::read_to_string(with_end(&f().fallback, ".unread")).unwrap(), old);
        // and alone, they are the photo's
        f().save(&Edits::default()).unwrap();
        std::fs::write(f().fallback, &old).unwrap();
        assert_eq!(f().load().unwrap(), Some(Edits { exposure: 0.9, ..Default::default() }));
    }

    /// Twice the same mark was given in both places, with one window open here: of each time what was here has its copy.
    #[test]
    fn a_second_conflict_of_marks_does_not_delete_the_copy_of_the_first() {
        let edits = |exposure: f32| Edits { exposure, ..Default::default() };
        let d = tempfile::tempdir().unwrap();
        let card = d.path().join("card");
        std::fs::create_dir_all(card.join(FOLDER)).unwrap();
        std::fs::write(card.join("b.jpg"), "the photo").unwrap();
        let on = |data: &str| EditsFile::new(&card.join("b.jpg"), &d.path().join(data));
        let locked = |mode| [card.join(FOLDER), card.clone()].iter().for_each(|dir| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap());
        let window = on("here");
        window.load().unwrap();
        let mut copies = vec![];
        for (n, exposure) in [(1, 0.1), (2, 0.3)] {
            locked(0o555);
            if std::fs::write(card.join("probe"), b"").is_ok() {
                return skipped();
            }
            window.save(&edits(exposure)).unwrap();
            mark_with(&window, |m| m.stars = n);
            copies.push(std::fs::read(&window.fallback).unwrap());
            locked(0o755);
            mark_with(&on("there"), |m| m.stars = n + 2);
            window.save(&edits(exposure + 0.1)).unwrap();
        }
        let kept = |end: &str| std::fs::read(with_end(&window.fallback, end)).ok();
        assert_eq!([kept(".unread"), kept(".unread-2")], [Some(copies.remove(0)), Some(copies.remove(0))]);
    }

    /// What this version writes in the data folder, read as version 0.5.0 does: it does not know `came_after` nor `photo`, and
    /// passes over them. And with a file beside the photo it does not look there at all, as always.
    #[test]
    fn version_0_5_0_reads_the_edits_and_the_marks_kept_in_the_data_folder() {
        #[derive(serde::Deserialize)]
        struct Then {
            version: u32,
            edits: Edits,
            marks: Marks,
        }
        let d = tempfile::tempdir().unwrap();
        let card = d.path().join("card");
        std::fs::create_dir(&card).unwrap();
        std::fs::set_permissions(&card, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(card.join("probe"), b"").is_ok() {
            return skipped();
        }
        let f = EditsFile::new(&card.join("a.jpg"), &d.path().join("data"));
        f.save(&some()).unwrap();
        f.mark(|m| m.stars = 3).unwrap();
        let text = std::fs::read_to_string(&f.fallback).unwrap();
        assert!(text.contains("[came_after"), "{text}");
        // what is said of the card's file asks for the version it needs, as the edits themselves do
        let sky = with_map(Found::Sky, "0123456789abcdef");
        std::fs::set_permissions(&card, std::fs::Permissions::from_mode(0o755)).unwrap();
        let g = EditsFile::new(&card.join("b.jpg"), &d.path().join("data"));
        g.save(&sky).unwrap();
        for dir in [card.join(FOLDER), card.clone()] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        g.save(&some()).unwrap();
        assert_eq!(read(&g.fallback).unwrap().unwrap().version, Found::Sky.since());
        std::fs::set_permissions(card.join(FOLDER), std::fs::Permissions::from_mode(0o755)).unwrap();
        let then: Then = toml::from_str(&text).unwrap();
        assert_eq!((then.version, then.edits, then.marks.stars), (VERSION_WITHOUT_MAPS, some(), 3));
        std::fs::set_permissions(&card, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The other way: a file that does not say what it came after gives way to the one beside the photo, as when it was
    /// written, and has a copy before it goes.
    #[test]
    fn edits_kept_in_the_data_folder_by_version_0_5_0_give_way_to_a_mark_in_the_card_and_have_a_copy() {
        let old = include_str!("../tests/old/0.5.0.revela");
        let d = tempfile::tempdir().unwrap();
        let f = || EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        std::fs::create_dir_all(f().fallback.parent().unwrap()).unwrap();
        std::fs::create_dir(d.path().join(FOLDER)).unwrap();
        let mark = "version = 1\n[marks]\nstars = 4\n";
        std::fs::write(f().fallback, old).unwrap();
        std::fs::write(f().hidden, mark).unwrap();
        let (edits, marks) = f().load_all().unwrap();
        assert_eq!((edits, marks.stars), (Edits::default(), 4));
        f().save(&some()).unwrap();
        assert_eq!(std::fs::read_to_string(with_end(&f().fallback, ".unread")).unwrap(), old);
        assert_eq!((f().load().unwrap(), f().fallback.exists()), (Some(some()), false));
    }

    /// Two locked cards of one camera, mounted one after the other in the same place, with photos of the same name.
    #[test]
    fn the_edits_of_a_card_are_not_those_of_another_in_its_place() {
        let d = tempfile::tempdir().unwrap();
        let card = d.path().join("card");
        std::fs::create_dir(&card).unwrap();
        let photo = card.join("a.jpg");
        let f = || EditsFile::new(&photo, &d.path().join("data"));
        let edits = |exposure: f32| Edits { exposure, ..Default::default() };
        let mounted = |which: &str| {
            std::fs::set_permissions(&card, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(&photo, which).unwrap();
            std::fs::set_permissions(&card, std::fs::Permissions::from_mode(0o555)).unwrap();
        };
        mounted("the first photo");
        if std::fs::write(card.join("probe"), b"").is_ok() {
            return skipped();
        }
        f().save(&edits(0.1)).unwrap();
        mounted("the other photo");
        assert_eq!(f().load().unwrap(), None, "none of its own");
        f().save(&edits(0.2)).unwrap();
        assert_eq!(f().load().unwrap(), Some(edits(0.2)));
        mounted("a third");
        assert_eq!(f().load().unwrap(), None);
        for (which, exposure) in [("the first photo", 0.1), ("the other photo", 0.2)] {
            mounted(which);
            assert_eq!(f().load().unwrap(), Some(edits(exposure)), "{which}");
        }
        for n in 3..20 {
            mounted(&format!("photo {n}"));
            assert_eq!(f().load().unwrap(), None, "{n}");
            f().save(&edits(n as f32 / 100.0)).unwrap();
        }
        for n in 3..20 {
            mounted(&format!("photo {n}"));
            assert_eq!(f().load().unwrap(), Some(edits(n as f32 / 100.0)), "{n}");
        }
        // a place given back takes from nobody the edits kept under a name of their own
        for n in 3..5 {
            mounted(&format!("photo {n}"));
            f().save(&Edits::default()).unwrap();
        }
        for n in 5..20 {
            mounted(&format!("photo {n}"));
            assert_eq!(f().load().unwrap(), Some(edits(n as f32 / 100.0)), "{n}, with places free");
        }
        // the card changed with the photo open: what is written is of the one that was opened
        mounted("the first photo");
        let open = f();
        open.load().unwrap();
        mounted("the other photo");
        open.save(&edits(0.15)).unwrap();
        assert_eq!(f().load().unwrap(), Some(edits(0.2)));
        mounted("the first photo");
        assert_eq!(f().load().unwrap(), Some(edits(0.15)));
        std::fs::set_permissions(&card, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Damaged, or of a newer Revela: it is told to whoever opens its photo, and to nobody else.
    #[test]
    fn edits_of_another_card_that_cannot_be_read_are_not_in_the_way() {
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("a.jpg");
        let f = || EditsFile::new(&photo, &d.path().join("data"));
        let mounted = |which: &str| std::fs::write(&photo, which).unwrap();
        let mine = |print: &str| format!("version = 1\nphoto = \"{print}\"\n[edits]\nexposure = 0.1\n");
        mounted("the first photo");
        let (first, print) = (f().fallback, f().print().clone().unwrap());
        std::fs::create_dir_all(first.parent().unwrap()).unwrap();
        for (what, there) in [("damaged", mine(&print) + "[ ["), ("newer", mine(&print).replace("version = 1", "version = 99"))] {
            std::fs::write(&first, &there).unwrap();
            mounted("the first photo");
            assert!(f().load().is_err(), "{what}: it is told");
            mounted("the other photo");
            assert_eq!(f().load().unwrap(), None, "{what}");
            // with edits of its own beside it, as a card that takes writing
            f().save(&some()).unwrap();
            assert_eq!(f().load().unwrap(), Some(some()), "{what}");
            f().save(&Edits::default()).unwrap();
            assert_eq!(std::fs::read_to_string(&first).unwrap(), there, "{what}");
        }
        // one that says of no photo may be of any: it is told
        std::fs::write(&first, "not [ toml").unwrap();
        assert!(f().load().is_err());
    }

    /// What the versions already published wrote, byte for byte, in the three places they wrote it in.
    #[test]
    fn edits_of_the_published_versions_open_and_go_nowhere_without_a_copy() {
        let edits = |exposure: f32| Edits { exposure, contrast: -0.1, ..Default::default() };
        let named = EditsFile::new(Path::new("/fotos/cartao/IMG_0001.JPG"), Path::new("/data")).fallback;
        assert_eq!(named, Path::new("/data/edits/7144b9298a756327-IMG_0001.JPG.revela"), "the name they gave it");
        for old in [include_str!("../tests/old/0.1.5.revela"), include_str!("../tests/old/0.5.0.revela")] {
            let d = tempfile::tempdir().unwrap();
            let card = d.path().join("card");
            std::fs::create_dir_all(card.join(FOLDER)).unwrap();
            let photo = card.join("a.jpg");
            std::fs::write(&photo, "the photo").unwrap();
            let f = || EditsFile::new(&photo, &d.path().join("data"));
            let first = f();
            for place in [&first.hidden, &first.beside] {
                std::fs::write(place, old).unwrap();
                assert_eq!(f().load().unwrap(), Some(edits(0.9)));
                f().save(&edits(0.8)).unwrap();
                assert_eq!(f().load().unwrap(), Some(edits(0.8)));
                std::fs::remove_file(&first.hidden).unwrap();
            }
            assert!(!first.beside.exists() && std::fs::read_dir(card.join(FOLDER)).unwrap().next().is_none(), "of this photo for sure: no copy");
            // the data folder's do not say of which photo they are: they open as always, and have a copy before they go
            std::fs::create_dir_all(first.fallback.parent().unwrap()).unwrap();
            let copy = |n: &str| std::fs::read_to_string(with_end(&first.fallback, n)).ok();
            let locked = |mode| [card.join(FOLDER), card.clone()].iter().for_each(|d| std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode)).unwrap());
            for mode in [0o755, 0o555] {
                std::fs::write(&first.fallback, old).unwrap();
                locked(mode);
                if mode == 0o555 && std::fs::write(card.join("probe"), b"").is_ok() {
                    locked(0o755);
                    return skipped();
                }
                // a mark alone would already say they are of this photo
                f().mark(|m| m.stars = 3).unwrap();
                assert_eq!(copy(".unread").as_deref(), Some(old));
                let now = f();
                assert_eq!(now.load().unwrap(), Some(edits(0.9)));
                now.save(&edits(0.8)).unwrap();
                now.save(&edits(0.7)).unwrap();
                locked(0o755);
                assert_eq!(f().load().unwrap(), Some(edits(0.7)));
                assert_eq!(copy(".unread-2"), None, "once");
                std::fs::remove_file(with_end(&first.fallback, ".unread")).unwrap();
                let _ = std::fs::remove_file(&first.hidden);
            }
        }
    }

    /// The file changed by something else with the photo open: another computer, another window.
    #[test]
    fn edits_the_window_did_not_read_have_a_copy_before_it_writes() {
        let d = tempfile::tempdir().unwrap();
        let file = || EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let edits = |exposure: f32| Edits { exposure, ..Default::default() };
        let (one, two) = (file(), file());
        let copy = |n: &str| std::fs::read_to_string(with_end(&one.hidden, n)).ok();
        one.save(&edits(0.1)).unwrap();
        for f in [&one, &two] {
            assert_eq!(f.load().unwrap(), Some(edits(0.1)));
        }
        // its own writes, now or later, and marks given meanwhile are nothing to copy
        one.save(&edits(0.2)).unwrap();
        file().mark(|m| m.stars = 3).unwrap();
        one.save_later(&edits(0.3), |r| { r.unwrap(); });
        one.save(&edits(0.4)).unwrap();
        assert_eq!(copy(".unread"), None);
        // the other window has what it read at first
        two.save(&edits(0.5)).unwrap();
        assert!(copy(".unread").unwrap().contains("exposure = 0.4"));
        let outside = "version = 1\n[edits]\nexposure = 0.7\n";
        std::fs::write(&two.hidden, outside).unwrap();
        two.save_later(&edits(0.6), |r| { r.unwrap(); });
        assert_eq!(two.load().unwrap(), Some(edits(0.6)));
        assert_eq!(copy(".unread-2").as_deref(), Some(outside));
        two.save(&edits(0.1)).unwrap();
        assert_eq!(copy(".unread-3"), None);
    }

    /// Two windows on one photo, each writing over what the other has: of each there is one copy, of the last it had.
    #[test]
    fn two_windows_that_take_turns_leave_one_copy_each() {
        let d = tempfile::tempdir().unwrap();
        let file = || EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let edits = |exposure: f32| Edits { exposure, ..Default::default() };
        let (one, two) = (file(), file());
        for f in [&one, &two] {
            f.load().unwrap();
        }
        for n in 0..10 {
            one.save(&edits(0.1 + n as f32)).unwrap();
            two.save(&edits(0.2 + n as f32)).unwrap();
        }
        let copies = || {
            let mut v: Vec<_> = beginning_with(&one.hidden).filter(|(_, rest)| rest.starts_with("unread")).map(|(path, _)| read(&path).unwrap().unwrap().edits.exposure).collect();
            v.sort_by(f32::total_cmp);
            v
        };
        assert_eq!(copies(), [8.2, 9.1]);
        // of anybody else, each time
        for n in 0..2 {
            std::fs::write(&one.hidden, format!("version = 1\n[edits]\nexposure = {n}.5\n")).unwrap();
            two.save(&edits(0.3 + n as f32)).unwrap();
        }
        assert_eq!(copies(), [0.5, 1.5, 8.2, 9.1]);
        // a copy that the person put something else in is theirs
        let (kept, _) = beginning_with(&one.hidden).find(|(path, rest)| rest.starts_with("unread") && read(path).unwrap().unwrap().edits.exposure == 9.1).unwrap();
        std::fs::write(&kept, "version = 1\n[edits]\nexposure = 7.0\n").unwrap();
        one.save(&edits(20.0)).unwrap();
        two.save(&edits(21.0)).unwrap();
        assert_eq!(copies(), [0.5, 1.3, 1.5, 7.0, 20.0]);
    }

    /// What a window had, copied once, comes back from elsewhere (a paste undone, a synced folder): the copy there is stands
    /// for that too, whichever window finds it, and is nobody's to delete.
    #[test]
    fn a_copy_that_stands_for_what_came_back_is_not_deleted() {
        for found_by_the_other in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let file = || EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
            let edits = |exposure: f32| Edits { exposure, ..Default::default() };
            let (one, two) = (file(), file());
            for f in [&one, &two] {
                f.load().unwrap();
            }
            one.save(&edits(0.1)).unwrap();
            let earlier = std::fs::read(&one.hidden).unwrap();
            two.save(&edits(0.2)).unwrap();
            let copy = with_end(&one.hidden, ".unread");
            assert_eq!(std::fs::read(&copy).unwrap(), earlier);
            // it comes back, and goes again
            std::fs::write(&one.hidden, &earlier).unwrap();
            let finder = if found_by_the_other { file() } else { two.clone() };
            if found_by_the_other {
                std::fs::remove_file(&one.hidden).unwrap();
                finder.load().unwrap();
                std::fs::write(&one.hidden, &earlier).unwrap();
            }
            finder.save(&edits(0.3)).unwrap();
            // the step that takes the place of the first one's earlier copy
            one.save(&edits(0.4)).unwrap();
            two.save(&edits(0.5)).unwrap();
            assert_eq!(std::fs::read(&copy).ok(), Some(earlier), "found by the other: {found_by_the_other}");
        }
    }

    #[test]
    fn a_mark_keeps_what_can_be_read_when_another_file_of_the_photo_cannot() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let red = Marks { label: Some(crate::Label::Red), ..Default::default() };
        f.save_marks(&red).unwrap();
        f.save(&some()).unwrap();
        std::fs::create_dir_all(f.fallback.parent().unwrap()).unwrap();
        std::fs::rename(&f.hidden, &f.fallback).unwrap();
        std::fs::write(&f.hidden, "not [ toml").unwrap();
        assert_eq!(f.mark(|m| m.stars = 3).unwrap(), Marks { stars: 3, ..red });
        assert_eq!(f.load_all().unwrap(), (some(), Marks { stars: 3, ..red }));
        assert_eq!(std::fs::read_to_string(with_end(&f.hidden, ".unread")).unwrap(), "not [ toml");
    }

    /// Two windows on a photo, one opened when its file could not be reached: what that one asks is refused, and does not
    /// take the place of what the other asked.
    #[test]
    fn a_change_that_is_refused_takes_no_other_out_of_the_queue() {
        let d = tempfile::tempdir().unwrap();
        let file = |name: &str| EditsFile::new(&d.path().join(name), &d.path().join("data"));
        let (one, two) = (file("a.jpg"), file("a.jpg"));
        std::fs::create_dir_all(&two.hidden).unwrap();
        assert!(matches!(two.load(), Err(LoadError::NotReached { .. })));
        std::fs::remove_dir(&two.hidden).unwrap();
        slow_disk::set(d.path(), Duration::from_secs(1));
        file("b.jpg").save_later(&some(), |_| ());
        let (tx, rx) = std::sync::mpsc::channel();
        one.save_later(&some(), |_| ());
        two.save_later(&Edits::default(), move |r| tx.send(r.unwrap_err().to_string()).unwrap());
        slow_disk::set(d.path(), Duration::ZERO);
        assert_eq!(one.load().unwrap(), Some(some()));
        assert!(rx.recv().unwrap().contains("open it again"));
    }

    #[test]
    fn a_newer_file_is_neither_read_nor_overwritten() {
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("c.dng");
        let f = EditsFile::new(&photo, &d.path().join("data"));
        let newer = "version = 99\n[edits]\nexposure = 1.0\nsomething_new = true\n";
        for place in [d.path().join(".revela"), d.path().to_path_buf()] {
            std::fs::create_dir_all(&place).unwrap();
            let path = place.join("c.dng.revela");
            std::fs::write(&path, newer).unwrap();
            assert!(matches!(f.load(), Err(LoadError::Newer { version: 99, .. })));
            assert!(matches!(f.save(&some()), Err(SaveError::Newer { version: 99, .. })));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn a_broken_file_says_so_and_missing_fields_are_neutral() {
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("e.png");
        let f = EditsFile::new(&photo, &d.path().join("data"));
        std::fs::create_dir(d.path().join(".revela")).unwrap();
        let path = d.path().join(".revela").join("e.png.revela");
        std::fs::write(&path, "not toml [").unwrap();
        assert!(matches!(f.load(), Err(LoadError::Unreadable { .. })));
        std::fs::write(&path, "version = 1\n[edits]\nexposure = 2.0\n").unwrap();
        assert_eq!(f.load().unwrap(), Some(Edits { exposure: 2.0, ..Default::default() }));
    }

    #[test]
    fn marks_and_edits_keep_each_other() {
        use crate::{Flag, Label};
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("m.ARW"), &d.path().join("data"));
        let marks = Marks { stars: 4, flag: Flag::Picked, label: Some(Label::Green) };
        f.save_marks(&marks).unwrap();
        assert_eq!(f.load().unwrap(), Some(Edits::default()), "marks alone are no edits");
        f.save(&some()).unwrap();
        assert_eq!(f.load_marks().unwrap(), marks, "saving the edits keeps the marks");
        f.save_marks(&Marks { flag: Flag::Rejected, ..marks }).unwrap();
        assert_eq!(f.load().unwrap(), Some(some()), "saving the marks keeps the edits");
        assert_eq!(f.load_marks().unwrap().flag, Flag::Rejected);
        assert_eq!(f.load_all().unwrap(), (some(), Marks { flag: Flag::Rejected, ..marks }));
        let none = EditsFile::new(&d.path().join("none.ARW"), &d.path().join("data"));
        assert_eq!(none.load_all().unwrap(), (Edits::default(), Marks::default()));
    }

    #[test]
    fn a_photo_with_nothing_has_no_file() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("n.jpg"), &d.path().join("data"));
        f.save_marks(&Marks { stars: 2, ..Default::default() }).unwrap();
        assert!(d.path().join(".revela").join("n.jpg.revela").exists());
        assert_eq!(f.save_marks(&Marks::default()).unwrap(), None);
        assert!(!d.path().join(".revela").join("n.jpg.revela").exists());
        assert_eq!(f.load().unwrap(), None);
    }

    #[test]
    fn a_file_without_marks_reads_as_none_and_writes_none() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("o.ARW"), &d.path().join("data"));
        f.save(&some()).unwrap();
        let text = std::fs::read_to_string(d.path().join(".revela").join("o.ARW.revela")).unwrap();
        assert!(!text.contains("marks"), "{text}");
        assert_eq!(f.load_marks().unwrap(), Marks::default());
    }

    /// Each of these tests runs once for each kind of mask the program finds.
    macro_rules! of_each_kind {
        ($($name:ident)*) => {
            mod of_the_sky {
                $(#[test] fn $name() { super::$name(super::Found::Sky) })*
            }
            mod of_a_person {
                $(#[test] fn $name() { super::$name(super::Found::Person) })*
            }
            mod of_a_subject {
                $(#[test] fn $name() { super::$name(super::Found::Subject) })*
            }
        };
    }
    of_each_kind! {
        a_map_is_kept_beside_the_edits_and_only_a_file_with_one_is_of_the_new_version
        a_map_missing_cut_short_or_foreign_is_an_error_and_its_name_reaches_nothing_else
        a_temporary_file_that_is_a_link_or_was_left_behind_is_not_written_through
        opening_clears_what_the_last_time_left_and_only_of_this_photo
        undoing_a_paste_brings_back_a_mask_deleted_and_opened_since
        undoing_in_one_window_brings_back_a_mask_the_other_opened_without
        undoing_while_the_same_photo_opens_again_brings_back_its_mask
        a_map_goes_after_thirty_days_unnamed_and_a_temporary_file_after_an_hour
        the_time_unnamed_is_kept_in_the_data_folder_too_and_never_through_a_link
        edits_changed_from_outside_do_not_take_an_old_map_at_once
        a_clock_that_was_wrong_does_not_take_a_map_at_once
        a_map_goes_to_the_data_folder_when_the_photos_refuses_and_comes_back_with_the_edits
    }

    fn with_map(of: Found, id: &str) -> Edits {
        let shape = crate::Shape::Map { of, map: id.into(), corrected: false, invert: false, strokes: vec![] };
        Edits { exposure: 0.5, masks: vec![crate::Mask { name: "Achada".into(), shape, ..Default::default() }], ..Default::default() }
    }

    fn version_of(path: &Path) -> i64 {
        std::fs::read_to_string(path).unwrap().parse::<toml::Table>().unwrap()["version"].as_integer().unwrap()
    }

    fn a_map_is_kept_beside_the_edits_and_only_a_file_with_one_is_of_the_new_version(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.ARW"), &d.path().join("data"));
        let id = f.save_map(b"the map").unwrap();
        let edits = d.path().join(".revela").join("a.ARW.revela");
        assert_eq!(std::fs::read(d.path().join(".revela").join(format!("a.ARW.revela.{id}.map"))).unwrap(), b"the map");
        f.save(&with_map(of, &id)).unwrap();
        assert_eq!((version_of(&edits), f.load().unwrap()), (i64::from(of.since()), Some(with_map(of, &id))));
        assert_eq!(f.load_map(&id).unwrap(), b"the map");
        assert_eq!(f.save_map(b"the map").unwrap(), id, "the same map is the same file");
        f.save(&some()).unwrap();
        assert_eq!(version_of(&edits), 1, "an older program still opens it");
        // the map waits for undo, and goes when the photo is opened long after
        assert!(f.load_map(&id).is_ok());
        let other = EditsFile::new(&d.path().join("a.ARW.revela"), &d.path().join("data"));
        let theirs = other.save_map(b"another photo's").unwrap();
        other.clean(&Ok(None));
        for (file, id) in [(&f, &id), (&other, &theirs)] {
            age(&map_path(&file.hidden, id), 32 * 24);
            age(&unnamed_path(&file.hidden, id), 31 * 24);
        }
        f.clean(&Ok(Some(with_map(of, &id))));
        assert!(f.load_map(&id).is_ok() && !unnamed_path(&f.hidden, &id).exists());
        f.clean(&Ok(Some(some())));
        age(&unnamed_path(&f.hidden, &id), 31 * 24);
        f.clean(&Ok(Some(some())));
        assert!(f.load_map(&id).is_err() && other.load_map(&theirs).is_ok());
        assert_eq!(f.load().unwrap(), Some(some()));
    }

    #[test]
    fn the_version_says_what_a_reader_must_know() {
        // the newest version each program out there knows: it refuses, and never writes over, what is above
        let (before_maps, sky_only, no_subject) = (1, 2, 3);
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.ARW"), &d.path().join("data"));
        let map = |of| with_map(of, "0123456789abcdef").masks.remove(0);
        for (masks, opened_before_maps, opened_by_sky_only, opened_without_subject) in [
            (vec![], true, true, true),
            (vec![crate::Mask::default()], true, true, true),
            (vec![map(Found::Sky)], false, true, true),
            (vec![map(Found::Person)], false, false, true),
            (vec![map(Found::Person), map(Found::Sky)], false, false, true),
            (vec![map(Found::Sky), crate::Mask::default(), map(Found::Person)], false, false, true),
            (vec![map(Found::Subject)], false, false, false),
            (vec![map(Found::Subject), map(Found::Sky), map(Found::Person)], false, false, false),
        ] {
            let edits = Edits { exposure: 0.5, masks, ..Default::default() };
            f.save(&edits).unwrap();
            let version = version_of(&f.hidden);
            assert_eq!((version <= before_maps, version <= sky_only, version <= no_subject), (opened_before_maps, opened_by_sky_only, opened_without_subject), "{edits:?}");
            assert_eq!(f.load().unwrap(), Some(edits));
            // the marks written later say the same
            f.save_marks(&Marks { stars: 1, ..Default::default() }).unwrap();
            assert_eq!(version_of(&f.hidden), version);
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_is_kept_aside_and_never_written_over() {
        let unknown = "version = 3\n[edits]\nexposure = 1.0\n[[edits.masks]]\nname = \"x\"\n[edits.masks.shape]\nkind = \"map\"\nof = \"cloud\"\nmap = \"0123456789abcdef\"\n";
        assert!(toml::from_str::<OnDisk>(&unknown.replace("cloud", "person")).is_ok(), "only the kind is not known");
        let marks = Marks { stars: 3, ..Default::default() };
        for (what, old) in [("damaged", b"version = 1\n[edits]\nexposure = 1.0\ncontr".as_slice()), ("not text", b"\xff\xfe\x00\x80"), ("empty", b""), ("a kind nobody knows", unknown.as_bytes())] {
            for marking in [false, true] {
                for place in 0..3 {
                    let d = tempfile::tempdir().unwrap();
                    let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
                    let path = [&f.hidden, &f.beside, &f.fallback][place];
                    // an earlier one kept aside stays too, and the maps of the old file are not old yet
                    let (first, second) = (with_end(path, ".unread"), with_end(path, ".unread-2"));
                    let map = map_path(path, "0123456789abcdef");
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    for (p, bytes) in [(path, old), (&first, b"an earlier one"), (&map, b"the map")] {
                        std::fs::write(p, bytes).unwrap();
                        age(p, 60 * 24);
                    }
                    assert!(matches!(f.load(), Err(LoadError::Unreadable { .. })), "{what}");
                    let change = || if marking { f.save_marks(&marks) } else { f.save(&some()) };
                    assert_eq!(change().unwrap(), Some(f.hidden.clone()), "{what}");
                    let after = (if marking { Edits::default() } else { some() }, if marking { marks } else { Marks::default() });
                    assert_eq!(f.load_all().unwrap(), after, "the work goes on: {what}");
                    // and it stays through a later change, and through the cleaning when the photo opens again
                    change().unwrap();
                    f.clean(&f.load());
                    if place != 1 {
                        // however long after: the file kept aside may be brought back, and names them
                        age(&unnamed_path(path, "0123456789abcdef"), 40 * 24);
                        f.clean(&f.load());
                    }
                    assert_eq!((std::fs::read(&second).unwrap(), std::fs::read(&first).unwrap()), (old.to_vec(), b"an earlier one".to_vec()), "{what}, in place {place}");
                    assert!(map.exists() || place == 1, "its drawings stay with it");
                    assert!(!with_end(path, ".unread-3").exists(), "kept once");
                }
            }
        }
    }

    /// Cut short once the old file is kept aside and before the new one takes its place: it is still there, and says so.
    #[test]
    fn a_change_cut_short_leaves_the_file_that_cannot_be_read_where_it_was() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        std::fs::create_dir(d.path().join(FOLDER)).unwrap();
        for place in [&f.hidden, &f.beside] {
            std::fs::write(place, "not [ toml").unwrap();
            // a folder that is not empty where the new file is first written: nothing is written there, whoever runs this
            let stop = with_end(&f.hidden, ".tmp");
            std::fs::create_dir_all(stop.join("x")).unwrap();
            for _ in 0..2 {
                assert!(f.save(&some()).is_err());
                assert_eq!(std::fs::read_to_string(place).unwrap(), "not [ toml");
                assert!(matches!(f.load(), Err(LoadError::Unreadable { .. })), "the next opening tells");
            }
            std::fs::remove_dir_all(stop).unwrap();
            f.save(&some()).unwrap();
            assert_eq!(f.load().unwrap(), Some(some()));
            assert_eq!(std::fs::read_to_string(with_end(place, ".unread")).unwrap(), "not [ toml");
            assert!(!with_end(place, ".unread-2").exists(), "kept once");
            std::fs::remove_file(&f.hidden).unwrap();
        }
    }

    #[test]
    fn a_mark_given_before_the_photo_is_opened_does_not_hide_that_its_edits_were_kept_aside() {
        let d = tempfile::tempdir().unwrap();
        let f = || EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let told = || {
            let f = f();
            f.load().unwrap();
            f.edits_kept_aside()
        };
        std::fs::create_dir(d.path().join(FOLDER)).unwrap();
        std::fs::write(f().hidden, "not [ toml").unwrap();
        for stars in [3, 0] {
            assert_eq!(f().mark(|m| m.stars = stars).unwrap().stars, stars);
            assert!(told() && told(), "also with the mark taken back, which leaves nothing else to keep");
        }
        // the person was told, and went on
        f().save(&some()).unwrap();
        assert!(!told());
        f().mark(|m| m.stars = 2).unwrap();
        assert!(!told(), "once");
        // told when it was opened, and the change was to the edits
        std::fs::write(f().hidden, "not [ toml").unwrap();
        f().save(&some()).unwrap();
        assert!(!told());
    }

    /// Nobody was told: the photo was not on the screen. The name is one that is not UTF-8.
    #[test]
    fn a_paste_over_a_photo_not_opened_does_not_hide_that_its_edits_were_kept_aside() {
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join(std::ffi::OsStr::from_bytes(b"ros\xe9.jpg"));
        let f = || EditsFile::new(&photo, &d.path().join("data"));
        let told = || {
            let f = f();
            f.load().unwrap();
            f.edits_kept_aside()
        };
        std::fs::create_dir(d.path().join(FOLDER)).unwrap();
        std::fs::write(f().hidden, "not [ toml").unwrap();
        f().mark(|m| m.stars = 3).unwrap();
        assert!(told(), "a mark alone");
        let paste = || crate::paste_into(std::slice::from_ref(&photo), &d.path().join("data"), &some(), &crate::Section::ALL);
        let batch = paste();
        assert_eq!((batch.failed, f().load().unwrap()), (0, Some(some())));
        assert!(told(), "after the paste");
        assert_eq!(crate::restore(&batch.before), 0);
        assert!(told(), "after the paste is undone");
        // opened, told and changed: neither says it again
        f().save(&Edits { exposure: 0.1, ..Default::default() }).unwrap();
        assert_eq!(crate::restore(&batch.before), 0);
        assert!(!told());
        paste();
        assert!(!told());
    }

    #[test]
    fn a_slow_disk_holds_nobody_and_the_last_change_is_what_stays() {
        // long, so that asking may be held up by a busy machine and still take less than one write
        const SLOW: Duration = Duration::from_secs(3);
        let d = tempfile::tempdir().unwrap();
        let file = |name: &str| EditsFile::new(&d.path().join(name), &d.path().join("data"));
        let (f, other) = (file("a.jpg"), file("b.jpg"));
        let edits = |exposure: f32| Edits { exposure, ..Default::default() };
        let fail = |r: Result<Option<PathBuf>, SaveError>| { r.unwrap(); };
        slow_disk::set(d.path(), SLOW);
        let start = std::time::Instant::now();
        let (tx, rx) = std::sync::mpsc::channel();
        f.save_later(&edits(1.0), fail);
        f.save_map_later(b"map".to_vec(), move |r| tx.send(r).unwrap());
        for i in 2..20 {
            f.save_later(&edits(i as f32), fail);
        }
        other.save_later(&edits(0.5), fail);
        assert!(start.elapsed() < SLOW, "nothing of it waited for the disk: {:?}", start.elapsed());
        slow_disk::set(d.path(), Duration::ZERO);
        // who reads or marks this photo waits for its own writes, and they are not twenty
        assert_eq!(f.load().unwrap(), Some(edits(19.0)));
        let writes = slow_disk::writes(d.path());
        assert!((2..=4).contains(&writes), "{writes}");
        assert_eq!(f.load_map(&rx.recv().unwrap().unwrap()).unwrap(), b"map");
        // a short time again: who does not wait for what is on its way reads what is there before it
        slow_disk::set(d.path(), Duration::from_millis(300));
        f.save_later(&edits(20.0), fail);
        f.mark(|m| m.stars = 4).unwrap();
        assert_eq!(f.load_all().unwrap(), (edits(20.0), Marks { stars: 4, ..Default::default() }));
        other.save_later(&edits(0.6), fail);
        crate::wait_for_writes();
        assert!(std::fs::read_to_string(&other.hidden).unwrap().contains("0.6"), "written when the wait ends");
    }

    #[test]
    fn a_write_that_fails_later_is_told_and_does_not_stop_the_next() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        std::fs::create_dir_all(f.hidden.join("x")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        f.save_later(&some(), move |r| {
            tx.send(r.unwrap_err().to_string()).unwrap();
            panic!("on purpose: what is told may go wrong too");
        });
        assert!(rx.recv().unwrap().contains("a.jpg.revela"));
        crate::wait_for_writes();
        std::fs::remove_dir_all(&f.hidden).unwrap();
        f.save_later(&some(), |r| { r.unwrap(); });
        assert_eq!(f.load().unwrap(), Some(some()));
    }

    #[test]
    fn a_mark_keeps_the_others_though_an_earlier_reading_failed() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let marks = Marks { stars: 3, label: Some(crate::Label::Red), ..Default::default() };
        f.save_marks(&marks).unwrap();
        let away = d.path().join("away");
        std::fs::rename(&f.hidden, &away).unwrap();
        std::fs::create_dir(&f.hidden).unwrap();
        assert!(f.load_marks().is_err() && f.mark(|m| m.stars = 5).is_err());
        std::fs::remove_dir(&f.hidden).unwrap();
        std::fs::rename(&away, &f.hidden).unwrap();
        assert_eq!(f.mark(|m| m.flag = crate::Flag::Picked).unwrap(), Marks { flag: crate::Flag::Picked, ..marks });
        assert_eq!(f.load_marks().unwrap(), Marks { flag: crate::Flag::Picked, ..marks });
    }

    #[test]
    fn a_file_not_reached_or_of_a_newer_version_is_never_moved_and_nothing_is_written() {
        let all = |dir: &Path| {
            let mut found: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
            found.sort();
            found
        };
        for (what, newer) in [("a folder in its place", false), ("newer", true)] {
            for place in 0..3 {
                let d = tempfile::tempdir().unwrap();
                let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
                let places = [&f.hidden, &f.beside, &f.fallback];
                for (i, path) in places.into_iter().enumerate() {
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    // the others are damaged: they stay too, before it or after
                    match (i == place, newer) {
                        (true, false) => std::fs::create_dir(path).unwrap(),
                        (true, true) => std::fs::write(path, "version = 99\n").unwrap(),
                        _ => std::fs::write(path, "not [ toml").unwrap(),
                    }
                }
                let before = places.map(|p| all(p.parent().unwrap()));
                for r in [f.save(&some()).map(|_| ()), f.save_marks(&Marks { stars: 3, ..Default::default() }).map(|_| ()), f.save_map(b"m").map(|_| ())] {
                    assert!(if newer { matches!(r, Err(SaveError::Newer { .. })) } else { matches!(r, Err(SaveError::Io { .. })) }, "{what}, in place {place}: {r:?}");
                    assert_eq!(places.map(|p| all(p.parent().unwrap())), before, "{what}, in place {place}");
                }
            }
        }
    }

    #[test]
    fn edits_not_reached_when_the_photo_opened_are_not_written_over_once_they_are() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        f.save(&some()).unwrap();
        let away = d.path().join("away");
        std::fs::rename(&f.hidden, &away).unwrap();
        std::fs::create_dir(&f.hidden).unwrap();
        assert!(f.load().is_err());
        // the file can be read again: the edits in the window did not start from it
        std::fs::remove_dir(&f.hidden).unwrap();
        std::fs::rename(&away, &f.hidden).unwrap();
        assert!(matches!(f.save(&Edits { contrast: 0.2, ..Default::default() }), Err(SaveError::NotRead { .. })));
        let marks = Marks { stars: 3, ..Default::default() };
        f.save_marks(&marks).unwrap();
        assert_eq!(f.load_all().unwrap(), (some(), marks), "a mark keeps the edits");
        // opened again, they are the ones in the window
        f.load().unwrap();
        f.save(&Edits { contrast: 0.2, ..some() }).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_read_nor_kept_aside_refuses_the_change() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let folder = d.path().join(FOLDER);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&f.hidden, "not [ toml").unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(folder.join("probe"), b"").is_ok() {
            return skipped();
        }
        assert!(matches!(f.save(&some()), Err(SaveError::Io { path, .. }) if path == f.hidden));
        assert!(!f.fallback.exists(), "not sent where it would never be read back");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(std::fs::read_to_string(&f.hidden).unwrap(), "not [ toml");
    }

    fn a_map_missing_cut_short_or_foreign_is_an_error_and_its_name_reaches_nothing_else(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let id = f.save_map(&[7; 5000]).unwrap();
        let path = d.path().join(".revela").join(format!("a.jpg.revela.{id}.map"));
        for bytes in [&[7u8; 4000][..], b"", b"[Desktop Entry]"] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(f.load_map(&id), Err("damaged".into()));
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(f.load_map(&id), Err("missing".into()));
        // a link to the right bytes elsewhere is not followed
        let outside = d.path().join("outside");
        std::fs::write(&outside, [7; 5000]).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert_eq!(f.load_map(&id), Err("not a map".into()));
        for name in ["", "../../outside", "/etc/hostname", "..", "0123456789ABCDEF", "0123456789abcde/", "0123456789abcdef0"] {
            assert_eq!(f.load_map(name), Err("not the name of a map".into()), "{name}");
        }
        // and the edits that name it still open, whole; this name does lead out of the folder, to a file that is there
        let out = "/../../outside";
        let data = d.path().join("data");
        let (theirs, mine) = (map_path(&f.hidden, out), map_path(&f.fallback, out));
        for p in [&theirs, &mine] {
            std::fs::create_dir_all(p.parent().unwrap().parent().unwrap().parent().unwrap()).unwrap();
        }
        std::fs::write(&theirs, [7; 5000]).unwrap();
        assert!(d.path().join("outside.map").exists() && std::fs::read(&theirs).is_ok());
        assert_eq!(f.load_map(out), Err("not the name of a map".into()));
        std::fs::rename(&theirs, &mine).unwrap();
        std::fs::write(d.path().join(".revela").join("a.jpg.revela"), toml::to_string(&OnDisk { version: 2, kept_aside: false, came_after: None, photo: None, edits: with_map(of, out), marks: Marks::default() }).unwrap()).unwrap();
        assert_eq!(f.load().unwrap(), Some(with_map(of, out)));
        f.clean(&f.load());
        f.save(&Edits { exposure: 0.1, ..with_map(of, out) }).unwrap();
        assert!(data.join("outside.map").exists() && !d.path().join("outside.map").exists(), "neither moved nor copied");
        assert!(outside.exists());
    }

    #[test]
    fn a_file_put_in_the_place_of_a_map_while_it_is_opened_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let (map, other) = (d.path().join("map"), d.path().join("other"));
        std::fs::write(&other, b"theirs").unwrap();
        let read = |between: &dyn Fn()| {
            let _ = std::fs::remove_file(&map);
            std::fs::write(&map, b"the map").unwrap();
            read_map([map.clone(), d.path().join("none")], between)
        };
        assert_eq!(read(&|| ()).unwrap(), b"the map");
        let swap = || {
            std::fs::remove_file(&map).unwrap();
            std::os::unix::fs::symlink(&other, &map).unwrap();
        };
        assert_eq!(read(&swap), Err("not a map".into()));
        assert_eq!(read(&|| std::fs::File::options().write(true).open(&map).unwrap().set_len(MAP_MOST + 1).unwrap()), Err("not a map".into()));
    }

    fn a_temporary_file_that_is_a_link_or_was_left_behind_is_not_written_through(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let sentinel = d.path().join("sentinel");
        std::fs::write(&sentinel, b"theirs").unwrap();
        std::fs::create_dir(d.path().join(FOLDER)).unwrap();
        let id = format!("{:016x}", fnv1a(b"the map"));
        for hard in [false, true] {
            for path in [f.hidden.clone(), map_path(&f.hidden, &id)] {
                let tmp = PathBuf::from(format!("{}.tmp", path.display()));
                if hard { std::fs::hard_link(&sentinel, &tmp) } else { std::os::unix::fs::symlink(&sentinel, &tmp) }.unwrap();
            }
            assert_eq!(f.save_map(b"the map").unwrap(), id);
            assert_eq!(f.save(&with_map(of, &id)).unwrap(), Some(f.hidden.clone()));
            assert_eq!(std::fs::read(&sentinel).unwrap(), b"theirs");
            assert_eq!((f.load().unwrap(), f.load_map(&id).unwrap()), (Some(with_map(of, &id)), b"the map".to_vec()));
            assert_eq!(std::fs::read_dir(d.path().join(FOLDER)).unwrap().count(), 2, "nothing temporary is left");
        }
    }

    fn opening_clears_what_the_last_time_left_and_only_of_this_photo(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let folder = d.path().join(FOLDER);
        let left = || {
            let mut names: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        };
        // a mask found as the only edit, undone: the edits file goes, and the map waits until the photo is opened again
        let id = f.save_map(b"the map").unwrap();
        f.save(&with_map(of, &id)).unwrap();
        assert_eq!(f.save(&Edits::default()).unwrap(), None);
        assert_eq!(left(), [format!("a.jpg.revela.{id}.map"), format!("a.jpg.revela.{id}.unnamed")]);
        let mut others = ["a.jpg.revela.notes.tmp".to_owned(), format!("a.jpg.revela.revela.{id}.map"), "b.jpg.revela.tmp".into(), format!("b.jpg.revela.{id}.map"), format!("b.jpg.revela.{id}.map.tmp")];
        others.sort();
        for name in others.iter().cloned().chain(["a.jpg.revela.tmp".to_owned(), format!("a.jpg.revela.{id}.map.tmp")]) {
            std::fs::write(folder.join(name), b"x").unwrap();
        }
        for name in left() {
            age(&folder.join(name), 31 * 24);
        }
        // one whose map is gone
        std::fs::write(folder.join("a.jpg.revela.0123456789abcdef.unnamed"), b"").unwrap();
        f.clean(&f.load());
        assert_eq!(left(), others);
    }

    /// Makes a file look `hours` old.
    fn age(path: &Path, hours: u64) {
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 60 * 60);
        std::fs::File::open(path).unwrap().set_modified(then).unwrap();
    }

    /// A photo with a mask found sixty days ago: what is edited today must renew its map's time.
    fn with_an_old_map(of: Found, folder: &Path, name: &str) -> (PathBuf, EditsFile, String) {
        let photo = folder.join(name);
        let f = EditsFile::new(&photo, &folder.join("data"));
        let id = f.save_map(name.as_bytes()).unwrap();
        f.save(&with_map(of, &id)).unwrap();
        age(&map_path(&f.hidden, &id), 60 * 24);
        (photo, f, id)
    }

    /// What the window does when it opens a photo.
    fn open(photo: &Path, data: &Path) -> Edits {
        let file = EditsFile::new(photo, data);
        let loaded = file.load();
        file.clean(&loaded);
        loaded.unwrap().unwrap_or_default()
    }

    fn undoing_a_paste_brings_back_a_mask_deleted_and_opened_since(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let (photo, f, id) = with_an_old_map(of, d.path(), "b.jpg");
        let pasted = crate::paste_into(std::slice::from_ref(&photo), &data, &some(), &[crate::Section::Light]);
        let mut edits = open(&photo, &data);
        edits.masks.clear();
        f.save(&edits).unwrap();
        open(&d.path().join("c.jpg"), &data);
        open(&photo, &data);
        assert_eq!(crate::restore(&pasted.before), 0);
        assert_eq!(open(&photo, &data), with_map(of, &id));
        assert_eq!(f.load_map(&id).unwrap(), b"b.jpg", "the map of the edits brought back");
    }

    fn undoing_in_one_window_brings_back_a_mask_the_other_opened_without(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let (photo, a, id) = with_an_old_map(of, d.path(), "a.jpg");
        let mut history = crate::History::new(open(&photo, &data));
        history.set(Edits { masks: vec![], ..with_map(of, &id) });
        a.save(history.current()).unwrap();
        assert!(open(&photo, &data).masks.is_empty(), "the other window");
        history.undo();
        a.save(history.current()).unwrap();
        assert_eq!(open(&photo, &data), with_map(of, &id));
        assert_eq!(a.load_map(&id).unwrap(), b"a.jpg");
        // found while a drag is going on: the map is there before any edits name it
        let found = a.save_map(b"another map").unwrap();
        open(&photo, &data);
        a.save(&with_map(of, &found)).unwrap();
        assert_eq!(a.load_map(&found).unwrap(), b"another map");
    }

    fn undoing_while_the_same_photo_opens_again_brings_back_its_mask(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let (photo, f, id) = with_an_old_map(of, d.path(), "a.jpg");
        let mut history = crate::History::new(open(&photo, &data));
        // the only edit, so the edits file goes away too
        history.set(Edits::default());
        assert_eq!(f.save(history.current()).unwrap(), None);
        // opened again; its picture has not arrived, or never will, so the history is still the old one
        open(&photo, &data);
        history.undo();
        f.save(history.current()).unwrap();
        assert_eq!(open(&photo, &data), with_map(of, &id));
        assert_eq!(f.load_map(&id).unwrap(), b"a.jpg");
    }

    fn a_map_goes_after_thirty_days_unnamed_and_a_temporary_file_after_an_hour(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let (photo, f, id) = with_an_old_map(of, d.path(), "a.jpg");
        let (map, told) = (map_path(&f.hidden, &id), unnamed_path(&f.hidden, &id));
        open(&photo, &data);
        assert!(map.exists() && !told.exists(), "named, whatever its age");
        f.save(&some()).unwrap();
        for (days, stays) in [(0, true), (29, true), (31, false)] {
            age(&told, days * 24);
            open(&photo, &data);
            assert_eq!((map.exists(), told.exists()), (stays, stays), "{days} days unnamed");
        }
        // found, and the edits that would name it could not be written
        let never = map_path(&f.hidden, &f.save_map(b"never named").unwrap());
        let tmps = [f.hidden.clone(), map.clone()].map(|p| PathBuf::from(format!("{}.tmp", p.display())));
        for (minutes, stays) in [(0, true), (59, true), (61, false)] {
            for tmp in &tmps {
                std::fs::write(tmp, b"half").unwrap();
                let then = std::time::SystemTime::now() - std::time::Duration::from_secs(minutes * 60);
                std::fs::File::open(tmp).unwrap().set_modified(then).unwrap();
            }
            open(&photo, &data);
            assert_eq!(tmps.each_ref().map(|t| t.exists()), [stays; 2], "{minutes} minutes old");
        }
        assert!(never.exists());
    }

    fn the_time_unnamed_is_kept_in_the_data_folder_too_and_never_through_a_link(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let card = d.path().join("card");
        std::fs::create_dir(&card).unwrap();
        std::fs::set_permissions(&card, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(card.join("probe"), b"").is_ok() {
            return skipped();
        }
        let (photo, data) = (card.join("b.jpg"), d.path().join("data"));
        let f = EditsFile::new(&photo, &data);
        let id = f.save_map(b"the map").unwrap();
        f.save(&with_map(of, &id)).unwrap();
        let map = map_path(&f.fallback, &id);
        age(&map, 60 * 24);
        f.save(&Edits::default()).unwrap();
        open(&photo, &data);
        assert!(map.exists());
        age(&unnamed_path(&f.fallback, &id), 31 * 24);
        open(&photo, &data);
        assert!(!map.exists());
        // links in the place of a map and of the file that says when it was last named: what they lead to is left alone
        let outside = d.path().join("outside");
        std::fs::write(&outside, b"theirs").unwrap();
        age(&outside, 60 * 24);
        let before = std::fs::metadata(&outside).unwrap().modified().unwrap();
        std::os::unix::fs::symlink(&outside, &map).unwrap();
        std::os::unix::fs::symlink(&outside, unnamed_path(&f.fallback, &id)).unwrap();
        f.save(&with_map(of, &id)).unwrap();
        f.save(&some()).unwrap();
        open(&photo, &data);
        assert_eq!((std::fs::metadata(&outside).unwrap().modified().unwrap(), std::fs::read(&outside).unwrap()), (before, b"theirs".to_vec()));
        std::fs::set_permissions(&card, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A file brought back by a synced folder, a copy from elsewhere or a hand, without a word to this program.
    fn edits_changed_from_outside_do_not_take_an_old_map_at_once(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let (photo, f, id) = with_an_old_map(of, d.path(), "a.jpg");
        let named = std::fs::read(&f.hidden).unwrap();
        for other in [Some("version = 1\n[edits]\nexposure = 1.0\n"), None] {
            match other {
                Some(text) => std::fs::write(&f.hidden, text).unwrap(),
                None => std::fs::remove_file(&f.hidden).unwrap(),
            }
            open(&photo, &data);
            open(&photo, &data);
            assert_eq!(f.load_map(&id).unwrap(), b"a.jpg", "it waits from when it is seen unnamed");
            std::fs::write(&f.hidden, &named).unwrap();
            assert_eq!(open(&photo, &data), with_map(of, &id));
            assert!(!unnamed_path(&f.hidden, &id).exists(), "or the next time would count from now");
        }
        // two windows: one stops naming it long after the other did, and the thirty days start over
        f.save(&some()).unwrap();
        age(&unnamed_path(&f.hidden, &id), 40 * 24);
        f.save(&with_map(of, &id)).unwrap();
        f.save(&some()).unwrap();
        open(&photo, &data);
        assert!(f.load_map(&id).is_ok());
    }

    fn a_clock_that_was_wrong_does_not_take_a_map_at_once(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let (photo, f, id) = with_an_old_map(of, d.path(), "a.jpg");
        let (map, told) = (map_path(&f.hidden, &id), unnamed_path(&f.hidden, &id));
        f.save(&some()).unwrap();
        let set = |path: &Path, time| std::fs::File::open(path).unwrap().set_modified(time).unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        let years_ago = SystemTime::UNIX_EPOCH + 11_000 * day;
        // unnamed with the clock in 2000, and then set right: with a map as old, and with one newer than that
        for (of_the_map, of_the_word) in [(years_ago, years_ago), (SystemTime::now() - 50 * day, SystemTime::now() - 60 * day)] {
            set(&map, of_the_map);
            set(&told, of_the_word);
            open(&photo, &data);
            assert!(map.exists());
            assert!(std::fs::metadata(&told).unwrap().modified().unwrap().elapsed().unwrap() < day, "the thirty days start now");
        }
        // unnamed with the clock ahead: a time still to come keeps the map
        set(&told, SystemTime::now() + 90 * day);
        open(&photo, &data);
        assert!(map.exists());
        // found again with the clock behind
        f.save_map(b"a.jpg").unwrap();
        assert!(!told.exists());
    }

    #[test]
    fn a_map_stays_where_nothing_can_be_written() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
        let id = f.save_map(b"the map").unwrap();
        age(&map_path(&f.hidden, &id), 60 * 24);
        // a folder in its place: the word cannot be left, whoever runs this
        std::fs::create_dir(unnamed_path(&f.hidden, &id)).unwrap();
        f.clean(&Ok(None));
        assert!(f.load_map(&id).is_ok());
    }

    #[test]
    fn the_maps_beside_edits_that_cannot_be_read_survive_opening() {
        for text in ["version = 99\n[edits]\nexposure = 1.0\n", "not toml [", "no_version = true\n"] {
            let d = tempfile::tempdir().unwrap();
            let f = EditsFile::new(&d.path().join("a.jpg"), &d.path().join("data"));
            let id = f.save_map(b"the map").unwrap();
            std::fs::write(&f.hidden, text).unwrap();
            let loaded = f.load();
            assert!(loaded.is_err());
            f.clean(&loaded);
            assert_eq!(f.load_map(&id).unwrap(), b"the map", "{text}");
            assert_eq!(std::fs::read_to_string(&f.hidden).unwrap(), text);
        }
    }

    /// Edits done while the photo's folder refused, which a change of the file beside the photo took off the screen, still
    /// name their maps.
    #[test]
    fn the_edits_in_the_data_folder_that_are_not_shown_keep_the_maps_they_name() {
        let d = tempfile::tempdir().unwrap();
        let (photo, f, id) = with_an_old_map(Found::Sky, d.path(), "a.jpg");
        let data = d.path().join("data");
        let record = |edits, after: Edits| toml::to_string(&OnDisk { version: VERSION, edits, came_after: Some(Beside { edits: after, ..Default::default() }), ..Default::default() }).unwrap();
        std::fs::create_dir_all(f.fallback.parent().unwrap()).unwrap();
        f.save(&some()).unwrap();
        let map = map_path(&f.hidden, &id);
        let wait = |text: String| {
            std::fs::write(&f.fallback, text).unwrap();
            say_unnamed(&f.hidden, &id);
            age(&unnamed_path(&f.hidden, &id), 24 * 31);
            assert_eq!(open(&photo, &data), some(), "the ones beside the photo are shown");
            map.exists()
        };
        assert!(wait(record(with_map(Found::Sky, &id), Edits { exposure: 9.0, ..Default::default() })), "it names it");
        assert!(wait("not [ toml".into()), "it may name any");
        assert!(!wait(record(some(), Edits { exposure: 9.0, ..Default::default() })), "it names none");
    }

    /// A copy that can be read keeps the maps it names, and no others.
    #[test]
    fn a_copy_keeps_the_maps_it_names_and_no_others() {
        let d = tempfile::tempdir().unwrap();
        let (photo, f, id) = with_an_old_map(Found::Sky, d.path(), "a.jpg");
        let data = d.path().join("data");
        f.save(&Edits::default()).unwrap();
        let copy = with_end(&f.hidden, ".unread");
        let map = map_path(&f.hidden, &id);
        let wait = || {
            say_unnamed(&f.hidden, &id);
            age(&unnamed_path(&f.hidden, &id), 24 * 31);
            open(&photo, &data);
            map.exists()
        };
        let record = |edits| toml::to_string(&OnDisk { version: VERSION, edits, ..Default::default() }).unwrap();
        for (what, text) in [("it names it", record(with_map(Found::Sky, &id))), ("it may name any", "not [ toml".into())] {
            std::fs::write(&copy, text).unwrap();
            assert!(wait(), "{what}");
        }
        std::fs::write(&copy, record(some())).unwrap();
        assert!(!wait(), "it names none");
    }

    fn a_map_goes_to_the_data_folder_when_the_photos_refuses_and_comes_back_with_the_edits(of: Found) {
        let d = tempfile::tempdir().unwrap();
        let card = d.path().join("card");
        std::fs::create_dir(&card).unwrap();
        // a file where the hidden folder would be: nothing can be written in it, whoever runs this
        std::fs::write(card.join(".revela"), b"").unwrap();
        let f = EditsFile::new(&card.join("b.jpg"), &d.path().join("data"));
        let id = f.save_map(b"the map").unwrap();
        assert!(f.save(&with_map(of, &id)).unwrap().unwrap().starts_with(d.path().join("data")));
        assert_eq!(f.load_map(&id).unwrap(), b"the map");
        std::fs::remove_file(card.join(".revela")).unwrap();
        f.save(&with_map(of, &id)).unwrap();
        assert!(card.join(".revela").join(format!("b.jpg.revela.{id}.map")).exists());
        assert_eq!(std::fs::read_dir(d.path().join("data").join("edits")).unwrap().count(), 0);
        assert_eq!(f.load_map(&id).unwrap(), b"the map");
    }

    #[test]
    fn no_map_is_written_beside_edits_of_a_newer_version() {
        let d = tempfile::tempdir().unwrap();
        let f = EditsFile::new(&d.path().join("c.jpg"), &d.path().join("data"));
        std::fs::create_dir(d.path().join(".revela")).unwrap();
        std::fs::write(d.path().join(".revela").join("c.jpg.revela"), "version = 99\n").unwrap();
        assert!(matches!(f.save_map(b"m"), Err(SaveError::Newer { version: 99, .. })));
        assert_eq!(std::fs::read_dir(d.path().join(".revela")).unwrap().count(), 1);
    }

    #[test]
    fn the_hash_is_fixed() {
        // FNV-1a test vectors (the empty input and "a").
        assert_eq!(fnv1a(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a(b"a"), 0xaf63dc4c8601ec8c);
    }

    #[test]
    fn a_file_from_before_the_lens_and_the_perspective_opens_the_same() {
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("old.jpg");
        std::fs::write(d.path().join("old.jpg.revela"), "version = 1\n[edits]\nexposure = 1.0\n[edits.crop]\nrect = [0.1, 0.1, 0.5, 0.5]\nangle = 2.0\nturns = 1\nmirror = false\n").unwrap();
        let f = EditsFile::new(&photo, &d.path().join("data"));
        let e = f.load().unwrap().unwrap();
        assert_eq!(e.lens, crate::Lens::default());
        assert_eq!((e.crop.vertical, e.crop.horizontal, e.crop.scale, e.crop.aspect, e.crop.guide_count), (0.0, 0.0, 1.0, 0.0, 0));
        assert_eq!((e.crop.angle, e.crop.turns, e.exposure), (2.0, 1, 1.0));
        // and what is new survives a save and a read
        let new = Edits { lens: crate::Lens { camera: true, distortion: -0.3, ..Default::default() }, crop: crate::Crop { vertical: 0.2, guide_count: 1, guides: [[0.1, 0.2, 0.3, 0.4], [0.0; 4], [0.0; 4], [0.0; 4]], ..Default::default() }, ..Default::default() };
        f.save(&new).unwrap();
        assert_eq!(f.load().unwrap(), Some(new));
    }

    #[test]
    fn a_file_from_before_the_masks_opens_the_same_and_masks_survive_a_save() {
        use crate::{ColourRange, Local, LumRange, Mask, Shape, Stroke};
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("old.jpg");
        std::fs::write(d.path().join("old.jpg.revela"), "version = 1\n[edits]\nexposure = 1.0\n").unwrap();
        let f = EditsFile::new(&photo, &d.path().join("data"));
        assert_eq!(f.load().unwrap().unwrap().masks, vec![]);
        let masks = vec![
            Mask { name: "Gradiente 1".into(), shape: Shape::Linear { start: [0.5, 0.2], end: [0.5, 0.6], invert: false }, adjust: Local { exposure: -1.0, ..Default::default() }, ..Default::default() },
            Mask {
                name: "Radial 1".into(),
                visible: false,
                shape: Shape::Radial { centre: [0.3, 0.4], radius: [0.2, 0.1], angle: 30.0, feather: 0.2, invert: true },
                luminance: Some(LumRange { from: 0.1, to: 0.7, smooth: 0.2 }),
                colour: Some(ColourRange { colour: [0.3, 0.2, 0.1], tolerance: 0.6 }),
                ..Default::default()
            },
            Mask { name: "Pincel 1".into(), shape: Shape::Brush { strokes: vec![Stroke { points: vec![[0.1, 0.2], [0.3, 0.4]], erase: true, ..Default::default() }, Stroke::default()] }, ..Default::default() },
        ];
        let new = Edits { exposure: 0.5, masks, ..Default::default() };
        f.save(&new).unwrap();
        assert_eq!(f.load().unwrap(), Some(new));
    }

    #[test]
    fn a_file_from_before_the_healing_opens_the_same_and_corrections_survive_a_save() {
        use crate::{Correction, HealMode};
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("old.jpg");
        std::fs::write(d.path().join("old.jpg.revela"), "version = 1\n[edits]\nexposure = 1.0\n").unwrap();
        let f = EditsFile::new(&photo, &d.path().join("data"));
        assert_eq!(f.load().unwrap().unwrap().healing, vec![]);
        let healing = vec![
            Correction { points: vec![[0.2, 0.3]], source: [0.4, 0.3], ..Default::default() },
            Correction { mode: HealMode::Clone, points: vec![[0.1, 0.2], [0.3, 0.4]], source: [0.6, 0.7], size: 0.08, softness: 0.2, opacity: 0.5 },
        ];
        let new = Edits { exposure: 0.5, healing, ..Default::default() };
        f.save(&new).unwrap();
        assert_eq!(f.load().unwrap(), Some(new));
    }
}
