//! The Library's data, with no window: the photos of a folder and its subfolders, their order and
//! filters, the thumbnails and the index kept in the cache, and the list of folders. The folders on the
//! disk are the source of truth (ADR 0013): everything here that is kept in the cache can be deleted and
//! is made again from them.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use revela_abrir::Kind;
use revela_ajustes::{Edits, EditsFile, Flag, Label, Marks, fnv1a};
use serde::{Deserialize, Serialize};

/// The longer side of a thumbnail in the cache, in pixels: our own design, the largest the grid draws
/// (its size bar tops out at 256 logical pixels), so a tile is never stretched at the usual scale.
pub const THUMB_EDGE: u32 = 256;

/// JPEG quality of the cached thumbnails: our own design, small files that still hold up at 256 px.
const THUMB_QUALITY: u8 = 85;

/// One photo of the Library.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub path: PathBuf,
    pub kind: Kind,
    /// When it was taken (EXIF), else the file's date: seconds since 1970, the clock as written.
    pub taken: i64,
    pub marks: Marks,
    /// True when the photo has Edits of its own (marks alone do not count).
    pub edited: bool,
    /// The file's size in bytes and date in nanoseconds since 1970: they tell the cache a file changed.
    pub size: u64,
    pub modified: u64,
}

/// The files of the cache that are the Library's, under Revela's cache folder.
#[derive(Debug, Clone)]
pub struct Cache {
    pub dir: PathBuf,
}

impl Cache {
    /// Revela's cache folder (`~/.cache/revela`), or the one given.
    pub fn new(dir: PathBuf) -> Self {
        Cache { dir }
    }
    pub(crate) fn thumbs(&self) -> PathBuf {
        self.dir.join("miniaturas")
    }
    fn indexes(&self) -> PathBuf {
        self.dir.join("indice")
    }
}

// ----- the files of a folder -------------------------------------------------------------------------

/// The folder `root` and every folder under it that is not hidden, in order.
pub fn folders(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut subs: Vec<PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| !hidden(&e.file_name()) && e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        subs.sort();
        // popped from the end: the first subfolder must be last
        stack.extend(subs.into_iter().rev());
        out.push(dir);
    }
    out
}

fn hidden(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes().first() == Some(&b'.')
}

fn nanos(t: std::time::SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
}

/// The photos of `root` and its subfolders (hidden folders, `.revela` among them, are not entered), by
/// path. `data` is Revela's data folder, where the marks are read from when a folder takes no writing.
pub fn scan(root: &Path, cache: &Cache, data: &Path) -> Vec<Item> {
    folders(root)
        .iter()
        .flat_map(|dir| scan_dir(dir, cache, data))
        .collect()
}

/// The photos of the folder `dir` alone, by path.
pub fn scan_dir(dir: &Path, cache: &Cache, data: &Path) -> Vec<Item> {
    let mut items = vec![];
    let mut index = Index::load(cache, dir);
    let before = index.entries.clone();
    let mut here: Vec<(PathBuf, u64, u64, Kind)> = vec![];
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if hidden(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        let Some(kind) = revela_abrir::kind_of(&path) else {
            continue;
        };
        // a link to a photo is a photo: the metadata is the target's
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        here.push((path, meta.len(), meta.modified().map_or(0, nanos), kind));
    }
    here.sort_by(|a, b| a.0.cmp(&b.0));
    let mut now = HashMap::new();
    for (path, size, modified, kind) in here {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let kept = index
            .entries
            .get(&name)
            .filter(|e| e.size == size && e.modified == modified);
        let (kind, taken) = match kept {
            Some(e) => (e.kind, e.taken),
            None => {
                let read = || {
                    crate::panics_in_a_test(&path);
                    revela_abrir::capture_time(&path)
                };
                let taken = crate::caught(read);
                (
                    kind,
                    taken.ok().flatten().unwrap_or((modified / 1_000_000_000) as i64),
                )
            }
        };
        now.insert(
            name,
            IndexEntry {
                size,
                modified,
                kind,
                taken,
            },
        );
        let file = EditsFile::new(&path, data);
        let (edits, marks) = file.load_all().unwrap_or_default();
        let edited = edits != Edits::default();
        items.push(Item {
            path,
            kind,
            taken,
            marks,
            edited,
            size,
            modified,
        });
    }
    index.entries = now;
    if index.entries != before {
        index.save(cache, dir);
    }
    items
}

/// The photos of the folder of `open` (no subfolders), by date of capture, with the filters a Library
/// starts with; `open` itself is kept in even when they would hide it. What the strip of Revelar shows
/// for a photo that did not come from the Library.
pub fn folder_sequence(open: &Path, cache: &Cache, data: &Path) -> Vec<Item> {
    let dir = open.parent().unwrap_or(Path::new("."));
    let items = scan_dir(dir, cache, data);
    let start = Filter::default();
    view(
        &items,
        Order::Date,
        &Filter {
            flag: FlagFilter::All,
            ..start
        },
    )
    .into_iter()
    .filter(|&i| start.accepts(&items[i]) || items[i].path == open)
    .map(|i| items[i].clone())
    .collect()
}

// ----- the index ------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct IndexEntry {
    size: u64,
    modified: u64,
    kind: Kind,
    taken: i64,
}

/// What the Library knows of the photos of one folder, so that opening it again reads no EXIF: a text
/// file in the cache, one photo to a line (`size`, `modified`, `R` or `C`, `taken`, name, split by tabs).
/// shortcut: a name with a line break is left out of the index (it is read again each time); give names
/// an escape if such names matter.
#[derive(Debug, Default, PartialEq)]
struct Index {
    entries: HashMap<String, IndexEntry>,
}

const INDEX_HEADER: &str = "revela-index 1";

impl Index {
    fn file(cache: &Cache, dir: &Path) -> PathBuf {
        cache
            .indexes()
            .join(format!("{:016x}.txt", fnv1a(dir.as_os_str().as_encoded_bytes())))
    }

    fn load(cache: &Cache, dir: &Path) -> Index {
        let Ok(text) = std::fs::read_to_string(Self::file(cache, dir)) else {
            return Index::default();
        };
        Index::parse(&text)
    }

    fn parse(text: &str) -> Index {
        let mut lines = text.lines();
        if lines.next() != Some(INDEX_HEADER) {
            return Index::default();
        }
        let entries = lines
            .filter_map(|l| {
                let mut f = l.splitn(5, '\t');
                let (size, modified, kind, taken, name) =
                    (f.next()?, f.next()?, f.next()?, f.next()?, f.next()?);
                let kind = match kind {
                    "R" => Kind::Raw,
                    "C" => Kind::Common,
                    _ => return None,
                };
                Some((
                    name.to_owned(),
                    IndexEntry {
                        size: size.parse().ok()?,
                        modified: modified.parse().ok()?,
                        kind,
                        taken: taken.parse().ok()?,
                    },
                ))
            })
            .collect();
        Index { entries }
    }

    fn render(&self) -> String {
        let mut names: Vec<_> = self
            .entries
            .keys()
            .filter(|n| !n.contains(['\n', '\r']))
            .collect();
        names.sort();
        let mut out = format!("{INDEX_HEADER}\n");
        for n in names {
            let e = &self.entries[n];
            let kind = if e.kind == Kind::Raw { "R" } else { "C" };
            out.push_str(&format!("{}\t{}\t{kind}\t{}\t{n}\n", e.size, e.modified, e.taken));
        }
        out
    }

    /// A failure to write is no failure: the index is only a cache.
    fn save(&self, cache: &Cache, dir: &Path) {
        let _ = write_whole(&Self::file(cache, dir), self.render().as_bytes());
    }
}

/// Writes the file whole through a temporary one, so a crash leaves the old file or the new one.
pub(crate) fn write_whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    let result = revela_ajustes::create_fresh(&tmp)
        .and_then(|mut f| f.write_all(bytes))
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

// ----- order and filters ----------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Order {
    /// Oldest first.
    #[default]
    Date,
    Name,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlagFilter {
    /// Everything but the rejected: they are hidden at first.
    #[default]
    NotRejected,
    All,
    Picked,
    Rejected,
    Unmarked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Filter {
    /// At least this many stars (0: any).
    pub min_stars: u8,
    pub flag: FlagFilter,
    pub label: Option<Label>,
    pub kind: Option<Kind>,
}

impl Filter {
    pub fn accepts(&self, item: &Item) -> bool {
        let m = &item.marks;
        m.stars >= self.min_stars
            && match self.flag {
                FlagFilter::NotRejected => m.flag != Flag::Rejected,
                FlagFilter::All => true,
                FlagFilter::Picked => m.flag == Flag::Picked,
                FlagFilter::Rejected => m.flag == Flag::Rejected,
                FlagFilter::Unmarked => m.flag == Flag::None,
            }
            && self.label.is_none_or(|l| m.label == Some(l))
            && self.kind.is_none_or(|k| item.kind == k)
    }
}

/// The indexes into `items` of the photos the filter accepts, in the order asked for.
pub fn view(items: &[Item], order: Order, filter: &Filter) -> Vec<usize> {
    let mut shown: Vec<usize> = (0..items.len()).filter(|&i| filter.accepts(&items[i])).collect();
    match order {
        Order::Date => {
            shown.sort_by(|&a, &b| (items[a].taken, &items[a].path).cmp(&(items[b].taken, &items[b].path)))
        }
        Order::Name => shown.sort_by_cached_key(|&i| {
            (
                items[i]
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase(),
                items[i].path.clone(),
            )
        }),
    }
    shown
}

// ----- thumbnails -------------------------------------------------------------------------------------------

/// A picture ready for a texture: RGBA, 8 bits.
pub struct Thumb {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The name of a photo's thumbnail in the cache: from its path, size and date, so a file that changes
/// has a new one and the old is never shown for it.
pub fn thumb_key(item: &Item) -> u64 {
    let mut bytes = item.path.as_os_str().as_encoded_bytes().to_vec();
    bytes.push(0);
    bytes.extend(item.size.to_le_bytes());
    bytes.extend(item.modified.to_le_bytes());
    fnv1a(&bytes)
}

fn thumb_file(cache: &Cache, item: &Item) -> PathBuf {
    cache.thumbs().join(format!("{:016x}.jpg", thumb_key(item)))
}

/// The photo's thumbnail: from the cache, else made from the photo and put in the cache. `None` when the
/// file cannot be read as a picture.
pub fn thumb(cache: &Cache, item: &Item) -> Option<Thumb> {
    let file = thumb_file(cache, item);
    let small = match image::open(&file) {
        Ok(img) => img.into_rgb8(),
        Err(_) => {
            let read = || {
                crate::panics_in_a_test(&item.path);
                revela_abrir::thumbnail(&item.path, THUMB_EDGE)
            };
            let made = crate::caught(read).ok()??;
            let mut jpeg = vec![];
            if image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, THUMB_QUALITY)
                .encode_image(&made)
                .is_ok()
            {
                let _ = write_whole(&file, &jpeg);
            }
            made
        }
    };
    let (width, height) = small.dimensions();
    Some(Thumb {
        width,
        height,
        rgba: image::DynamicImage::ImageRgb8(small).into_rgba8().into_raw(),
    })
}

// ----- the list of folders -----------------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Default)]
struct FolderList {
    folders: Vec<PathBuf>,
}

/// The folders of the Library, from `biblioteca.toml`; `first` (the system's Pictures folder) when there
/// is no such file yet.
pub fn load_folders(file: &Path, first: Option<PathBuf>) -> Vec<PathBuf> {
    match std::fs::read_to_string(file) {
        Ok(text) => toml::from_str::<FolderList>(&text)
            .map(|l| l.folders)
            .unwrap_or_default(),
        Err(_) => first.into_iter().collect(),
    }
}

pub fn save_folders(file: &Path, folders: &[PathBuf]) -> std::io::Result<()> {
    let text = toml::to_string(&FolderList {
        folders: folders.to_vec(),
    })
    .expect("a list of paths serialises");
    write_whole(file, text.as_bytes())
}

/// Whether a change at `path` in the watched folder `root` concerns the photos: not what is in a hidden
/// folder (`.revela` holds the marks and the edits), not a hidden file, not a temporary one.
pub fn concerns_photos(root: &Path, path: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    !rel.components().any(|c| hidden(c.as_os_str()))
        && rel.extension().is_none_or(|e| !e.eq_ignore_ascii_case("tmp"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    /// A JPEG of 8 × 8 pixels with the given DateTimeOriginal in its EXIF, or none.
    fn jpeg(path: &Path, taken: Option<&str>) {
        let img = image::RgbImage::from_pixel(8, 8, image::Rgb([90, 120, 200]));
        let mut bytes = vec![];
        image::codecs::jpeg::JpegEncoder::new(&mut bytes)
            .encode_image(&img)
            .unwrap();
        if let Some(t) = taken {
            // header, IFD0 with the EXIF pointer (to 26), the EXIF IFD with DateTimeOriginal (string at 44)
            let mut tiff = b"II".to_vec();
            tiff.extend([42, 0, 8, 0, 0, 0, 1, 0]);
            tiff.extend([0x69, 0x87, 4, 0, 1, 0, 0, 0, 26, 0, 0, 0, 0, 0, 0, 0]);
            tiff.extend([1, 0, 0x03, 0x90, 2, 0, 20, 0, 0, 0, 44, 0, 0, 0, 0, 0, 0, 0]);
            tiff.extend(t.as_bytes());
            tiff.push(0);
            let mut app1 = b"\xff\xe1".to_vec();
            app1.extend((tiff.len() as u16 + 8).to_be_bytes());
            app1.extend(b"Exif\0\0");
            app1.extend(tiff);
            bytes.splice(2..2, app1);
        }
        std::fs::write(path, bytes).unwrap();
    }

    fn folder_with_photos() -> tempfile::TempDir {
        let d = dir();
        let p = d.path();
        jpeg(&p.join("b.jpg"), Some("2026:03:01 10:00:00"));
        jpeg(&p.join("a.jpg"), Some("2026:05:01 10:00:00"));
        std::fs::create_dir(p.join("sub")).unwrap();
        jpeg(&p.join("sub/c.jpg"), None);
        std::fs::create_dir(p.join(".hidden")).unwrap();
        jpeg(&p.join(".hidden/d.jpg"), None);
        std::fs::create_dir(p.join(revela_ajustes::FOLDER)).unwrap();
        jpeg(&p.join(".revela/e.jpg"), None);
        std::fs::write(p.join("notes.txt"), "not a photo").unwrap();
        std::fs::write(p.join("shot.ARW"), "a RAW that is not one").unwrap();
        d
    }

    fn names(items: &[Item]) -> Vec<String> {
        items
            .iter()
            .map(|i| i.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_folder_lists_its_photos_and_its_subfolders_but_not_the_hidden_ones() {
        let d = folder_with_photos();
        let (cache, data) = (dir(), dir());
        let items = scan(d.path(), &Cache::new(cache.path().into()), data.path());
        assert_eq!(names(&items), ["a.jpg", "b.jpg", "shot.ARW", "c.jpg"]);
        assert_eq!(items.iter().filter(|i| i.kind == Kind::Raw).count(), 1);
        assert_eq!(folders(d.path()), [d.path().to_path_buf(), d.path().join("sub")]);
    }

    /// Sets a file's date to `secs` after 1970.
    fn touch(path: &Path, secs: u64) {
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn the_order_follows_the_capture_date_and_falls_back_to_the_files_date() {
        let d = folder_with_photos();
        let (cache, data) = (dir(), dir());
        // c.jpg has no EXIF date: its file's date (1 January 2026) stands in, between nothing and March
        touch(&d.path().join("sub/c.jpg"), 1_767_225_600);
        touch(&d.path().join("shot.ARW"), 1_800_000_000);
        let items = scan(d.path(), &Cache::new(cache.path().into()), data.path());
        let taken = |n: &str| items.iter().find(|i| i.path.ends_with(n)).unwrap().taken;
        assert_eq!(taken("b.jpg"), 1_772_359_200);
        assert_eq!(taken("c.jpg"), 1_767_225_600);
        let ordered = |o| {
            view(&items, o, &Filter::default())
                .iter()
                .map(|&i| items[i].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&ordered(Order::Date)),
            ["c.jpg", "b.jpg", "a.jpg", "shot.ARW"]
        );
        assert_eq!(
            names(&ordered(Order::Name)),
            ["a.jpg", "b.jpg", "c.jpg", "shot.ARW"]
        );
    }

    fn item(name: &str, kind: Kind, stars: u8, flag: Flag, label: Option<Label>) -> Item {
        Item {
            path: name.into(),
            kind,
            taken: 0,
            marks: Marks { stars, flag, label },
            edited: false,
            size: 1,
            modified: 1,
        }
    }

    #[test]
    fn each_filter_keeps_what_it_names() {
        let items = vec![
            item("0", Kind::Common, 0, Flag::None, None),
            item("1", Kind::Raw, 3, Flag::Picked, Some(Label::Red)),
            item("2", Kind::Common, 5, Flag::Rejected, Some(Label::Blue)),
            item("3", Kind::Raw, 4, Flag::None, Some(Label::Red)),
        ];
        let shown = |f: Filter| view(&items, Order::Name, &f);
        // at first the rejected are hidden
        assert_eq!(shown(Filter::default()), [0, 1, 3]);
        assert_eq!(
            shown(Filter {
                flag: FlagFilter::All,
                ..Default::default()
            }),
            [0, 1, 2, 3]
        );
        assert_eq!(
            shown(Filter {
                flag: FlagFilter::Rejected,
                ..Default::default()
            }),
            [2]
        );
        assert_eq!(
            shown(Filter {
                flag: FlagFilter::Picked,
                ..Default::default()
            }),
            [1]
        );
        assert_eq!(
            shown(Filter {
                flag: FlagFilter::Unmarked,
                ..Default::default()
            }),
            [0, 3]
        );
        assert_eq!(
            shown(Filter {
                min_stars: 4,
                flag: FlagFilter::All,
                ..Default::default()
            }),
            [2, 3]
        );
        assert_eq!(
            shown(Filter {
                label: Some(Label::Red),
                ..Default::default()
            }),
            [1, 3]
        );
        assert_eq!(
            shown(Filter {
                kind: Some(Kind::Raw),
                ..Default::default()
            }),
            [1, 3]
        );
        assert_eq!(
            shown(Filter {
                kind: Some(Kind::Common),
                flag: FlagFilter::All,
                ..Default::default()
            }),
            [0, 2]
        );
    }

    #[test]
    fn the_marks_and_the_edits_come_with_the_photo() {
        let d = dir();
        let (cache, data) = (dir(), dir());
        jpeg(&d.path().join("a.jpg"), None);
        jpeg(&d.path().join("b.jpg"), None);
        let marks = Marks {
            stars: 4,
            flag: Flag::Picked,
            label: Some(Label::Green),
        };
        EditsFile::new(&d.path().join("a.jpg"), data.path())
            .save_marks(&marks)
            .unwrap();
        let edits = Edits {
            exposure: 1.0,
            ..Default::default()
        };
        EditsFile::new(&d.path().join("b.jpg"), data.path())
            .save(&edits)
            .unwrap();
        let items = scan(d.path(), &Cache::new(cache.path().into()), data.path());
        assert_eq!(
            (items[0].marks, items[0].edited),
            (marks, false),
            "marks alone are not an edit"
        );
        assert_eq!((items[1].marks, items[1].edited), (Marks::default(), true));
    }

    #[test]
    fn the_thumbnail_key_changes_when_the_file_does() {
        let a = item("/x/a.jpg", Kind::Common, 0, Flag::None, None);
        let mut b = a.clone();
        assert_eq!(thumb_key(&a), thumb_key(&b));
        b.modified += 1;
        assert_ne!(thumb_key(&a), thumb_key(&b));
        b = a.clone();
        b.size += 1;
        assert_ne!(thumb_key(&a), thumb_key(&b));
        b = a.clone();
        b.path = "/x/b.jpg".into();
        assert_ne!(thumb_key(&a), thumb_key(&b));
        // the marks do not touch it
        b = a.clone();
        b.marks.stars = 5;
        assert_eq!(thumb_key(&a), thumb_key(&b));
    }

    #[test]
    fn a_thumbnail_is_made_once_and_then_read_from_the_cache() {
        let d = dir();
        let cache = Cache::new(dir().keep());
        let p = d.path().join("a.jpg");
        image::RgbImage::from_pixel(600, 300, image::Rgb([10, 200, 30]))
            .save(&p)
            .unwrap();
        let data = dir();
        let items = scan(d.path(), &cache, data.path());
        let t = thumb(&cache, &items[0]).unwrap();
        assert_eq!((t.width, t.height), (256, 128));
        assert!(thumb_file(&cache, &items[0]).exists());
        // the photo goes; the cached thumbnail still answers, and a deleted cache is made again
        std::fs::remove_file(&p).unwrap();
        assert_eq!(thumb(&cache, &items[0]).unwrap().width, 256);
        std::fs::remove_dir_all(cache.thumbs()).unwrap();
        assert!(thumb(&cache, &items[0]).is_none());
        std::fs::remove_dir_all(&cache.dir).unwrap();
    }

    #[test]
    fn the_index_goes_out_and_comes_back_and_saves_reading_the_exif() {
        let mut index = Index::default();
        index.entries.insert(
            "a b\tc.jpg".into(),
            IndexEntry {
                size: 10,
                modified: 20,
                kind: Kind::Common,
                taken: -5,
            },
        );
        index.entries.insert(
            "x.ARW".into(),
            IndexEntry {
                size: 1,
                modified: 2,
                kind: Kind::Raw,
                taken: 1_772_359_200,
            },
        );
        index.entries.insert(
            "line\nbreak.jpg".into(),
            IndexEntry {
                size: 1,
                modified: 2,
                kind: Kind::Raw,
                taken: 0,
            },
        );
        let back = Index::parse(&index.render());
        assert_eq!(back.entries.len(), 2, "a name with a line break is left out");
        assert_eq!(back.entries["a b\tc.jpg"], index.entries["a b\tc.jpg"]);
        assert_eq!(back.entries["x.ARW"], index.entries["x.ARW"]);
        assert_eq!(Index::parse("garbage").entries.len(), 0);

        // the second scan takes the date from the index: a date the index holds wins over the file's EXIF
        let d = dir();
        let (cache, data) = (Cache::new(dir().keep()), dir());
        jpeg(&d.path().join("a.jpg"), Some("2026:03:01 10:00:00"));
        touch(&d.path().join("a.jpg"), 1_600_000_000);
        let first = scan(d.path(), &cache, data.path());
        let mut stored = Index::load(&cache, d.path());
        assert_eq!(stored.entries["a.jpg"].taken, first[0].taken);
        stored.entries.get_mut("a.jpg").unwrap().taken = 7;
        stored.save(&cache, d.path());
        assert_eq!(scan(d.path(), &cache, data.path())[0].taken, 7);
        // a file that changed is read again
        jpeg(&d.path().join("a.jpg"), Some("2026:04:01 10:00:00"));
        touch(&d.path().join("a.jpg"), 1_700_000_000);
        let later = scan(d.path(), &cache, data.path());
        assert_eq!(later[0].taken, first[0].taken + 31 * 86400);
        std::fs::remove_dir_all(&cache.dir).unwrap();
    }

    #[test]
    fn the_folder_list_goes_out_and_comes_back() {
        let d = dir();
        let file = d.path().join("revela/biblioteca.toml");
        assert_eq!(
            load_folders(&file, Some("/pics".into())),
            [PathBuf::from("/pics")]
        );
        assert!(load_folders(&file, None).is_empty());
        save_folders(&file, &["/a".into(), "/b c".into()]).unwrap();
        assert_eq!(
            load_folders(&file, Some("/pics".into())),
            [PathBuf::from("/a"), PathBuf::from("/b c")]
        );
        // a list emptied by the person stays empty
        save_folders(&file, &[]).unwrap();
        assert!(load_folders(&file, Some("/pics".into())).is_empty());
    }

    #[test]
    fn changes_in_the_hidden_folder_and_temporary_files_are_ignored() {
        let root = Path::new("/p");
        assert!(concerns_photos(root, Path::new("/p/a.jpg")));
        assert!(concerns_photos(root, Path::new("/p/sub/a.ARW")));
        assert!(!concerns_photos(root, Path::new("/p/.revela/a.jpg.revela")));
        assert!(!concerns_photos(root, Path::new("/p/.a.jpg.revela.tmp")));
        assert!(!concerns_photos(root, Path::new("/p/a.jpg.tmp")));
        assert!(!concerns_photos(root, Path::new("/p/sub/.hidden/a.jpg")));
        // a root that is itself in a hidden folder still counts
        assert!(concerns_photos(
            Path::new("/home/u/.local/pics"),
            Path::new("/home/u/.local/pics/a.jpg")
        ));
    }

    /// The test binary asks itself what the Pictures folder is under another environment: glib reads
    /// the variables once, so the answer needs a process of its own.
    #[test]
    #[ignore = "run by the test below, in a process of its own"]
    fn probe_the_pictures_folder() {
        use gtk4::glib;
        let pictures = glib::user_special_dir(glib::UserDirectory::Pictures);
        println!(
            "PICTURES={}",
            pictures.map(|p| p.display().to_string()).unwrap_or_default()
        );
        println!("CONFIG={}", glib::user_config_dir().display());
        println!("CACHE={}", glib::user_cache_dir().display());
    }

    #[test]
    fn temporary_config_and_cache_folders_move_the_pictures_the_list_and_the_cache() {
        let d = dir();
        let config = d.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("user-dirs.dirs"),
            "XDG_PICTURES_DIR=\"/tmp/revela-fake-pictures\"\n",
        )
        .unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "library::tests::probe_the_pictures_folder",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_CACHE_HOME", d.path().join("cache"))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("PICTURES=/tmp/revela-fake-pictures"), "{text}");
        assert!(text.contains(&format!("CONFIG={}", config.display())), "{text}");
        assert!(
            text.contains(&format!("CACHE={}", d.path().join("cache").display())),
            "{text}"
        );
    }

    #[test]
    fn the_folder_of_a_photo_opened_alone_is_its_strip() {
        let d = folder_with_photos();
        let (cache, data) = (dir(), dir());
        let cache = Cache::new(cache.path().into());
        let rejected = d.path().join("shot.ARW");
        EditsFile::new(&rejected, data.path())
            .save_marks(&Marks {
                flag: Flag::Rejected,
                ..Marks::default()
            })
            .unwrap();
        // by date, no subfolder, the rejected one hidden as in a Library that has just opened
        let a = d.path().join("a.jpg");
        assert_eq!(
            names(&folder_sequence(&a, &cache, data.path())),
            ["b.jpg", "a.jpg"]
        );
        // but the one that was opened stays, in its place
        assert_eq!(names(&folder_sequence(&rejected, &cache, data.path())).len(), 3);
        assert!(
            folder_sequence(&rejected, &cache, data.path())
                .iter()
                .any(|i| i.path == rejected)
        );
    }

    /// A look at real photos, for whoever runs it by hand: the folder in REVELA_REAL_PHOTOS is read, the
    /// thumbnails go to REVELA_REAL_OUT as PNG. Nothing is copied or written next to the photos.
    #[test]
    #[ignore = "by hand, on the photos of whoever runs it"]
    fn real_photos() {
        let (from, out) = (
            std::env::var("REVELA_REAL_PHOTOS").unwrap(),
            std::env::var("REVELA_REAL_OUT").unwrap(),
        );
        std::fs::create_dir_all(&out).unwrap();
        for entry in std::fs::read_dir(from).unwrap().flatten() {
            let path = entry.path();
            let Some(kind) = revela_abrir::kind_of(&path) else {
                continue;
            };
            let t = std::time::Instant::now();
            let taken = revela_abrir::capture_time(&path);
            let t_date = t.elapsed();
            let t = std::time::Instant::now();
            let thumb = revela_abrir::thumbnail(&path, THUMB_EDGE);
            println!(
                "REAL {:?} {:?} taken {:?} ({t_date:?}) thumbnail {:?} ({:?})",
                path.file_name().unwrap(),
                kind,
                taken,
                thumb.as_ref().map(|i| i.dimensions()),
                t.elapsed()
            );
            if let Some(img) = thumb {
                img.save(
                    Path::new(&out).join(format!("{}.png", path.file_name().unwrap().to_string_lossy())),
                )
                .unwrap();
            }
        }
    }
}
