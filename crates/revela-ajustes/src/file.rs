//! The edits file: in a hidden `.revela` folder inside the photo's folder (`photo.ARW` →
//! `.revela/photo.ARW.revela`), so the folder shows only the photos; where the photo's folder
//! cannot be written, in Revela's data folder. The photo itself is never written. Files that
//! Revela 0.1 left beside the photo are still read, and moved into the hidden folder on the
//! next save.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{Edits, Marks};

/// The version of the file format this program writes. A file of a newer version is read
/// by nobody here and never overwritten.
pub const VERSION: u32 = 1;

/// One photo's record: its Edits and its Marks, always read and written together, so saving
/// one never drops the other.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct OnDisk {
    version: u32,
    #[serde(default)]
    edits: Edits,
    #[serde(default, skip_serializing_if = "Marks::is_empty")]
    marks: Marks,
}

#[derive(Debug)]
pub enum LoadError {
    /// Written by a newer Revela: left as it is.
    Newer { path: PathBuf, version: u32 },
    Unreadable { path: PathBuf, reason: String },
}

#[derive(Debug)]
pub enum SaveError {
    /// The file there was written by a newer Revela: not overwritten.
    Newer { path: PathBuf, version: u32 },
    Io { path: PathBuf, reason: String },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Newer { path, version } => write!(f, "{}: written by a newer version (format {version})", path.display()),
            LoadError::Unreadable { path, reason } => write!(f, "{}: {reason}", path.display()),
        }
    }
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Newer { path, version } => write!(f, "{}: written by a newer version (format {version}), not overwritten", path.display()),
            SaveError::Io { path, reason } => write!(f, "{}: {reason}", path.display()),
        }
    }
}

/// Where one photo's edits live.
pub struct EditsFile {
    hidden: PathBuf,
    beside: PathBuf,
    fallback: PathBuf,
}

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
        // shortcut: the fallback is found by the photo's full path, so a moved photo loses it; add the photo's content to the key if that matters.
        let fallback = data_dir.join("edits").join(format!("{:016x}-{name}.revela", fnv1a(full.as_os_str().as_encoded_bytes())));
        EditsFile { hidden, beside: PathBuf::from(beside), fallback }
    }

    /// The edits kept for the photo: in the hidden folder first, then beside the photo (where
    /// Revela 0.1 put them), then in the data folder. `None` when there are none.
    pub fn load(&self) -> Result<Option<Edits>, LoadError> {
        Ok(self.record()?.map(|r| r.edits))
    }

    /// The photo's marks; none when there is no file.
    pub fn load_marks(&self) -> Result<Marks, LoadError> {
        Ok(self.record()?.map(|r| r.marks).unwrap_or_default())
    }

    /// The edits and the marks of the photo in one read (the defaults for what is not there): what the
    /// Library asks of every photo of a folder.
    pub fn load_all(&self) -> Result<(Edits, Marks), LoadError> {
        Ok(self.record()?.map(|r| (r.edits, r.marks)).unwrap_or_default())
    }

    fn record(&self) -> Result<Option<OnDisk>, LoadError> {
        for path in [&self.hidden, &self.beside, &self.fallback] {
            if let Some(r) = read(path)? {
                return Ok(Some(r));
            }
        }
        Ok(None)
    }

    /// Writes the marks, keeping the edits on disk.
    pub fn save_marks(&self, marks: &Marks) -> Result<Option<PathBuf>, SaveError> {
        self.store(|r| r.marks = *marks)
    }

    /// Writes the edits in the hidden folder, or in the data folder when the photo's folder
    /// refuses.
    /// Returns where they went. Each write replaces the file whole, so a crash leaves the
    /// old file or the new one, never half of one.
    /// Keeps the marks on disk. A photo left with neither edits nor marks has no file: the
    /// result is then `None`.
    pub fn save(&self, edits: &Edits) -> Result<Option<PathBuf>, SaveError> {
        self.store(|r| r.edits = edits.clone())
    }

    fn store(&self, change: impl FnOnce(&mut OnDisk)) -> Result<Option<PathBuf>, SaveError> {
        for path in [&self.hidden, &self.beside, &self.fallback] {
            if let Some(version) = newer_on_disk(path) {
                return Err(SaveError::Newer { path: path.clone(), version });
            }
        }
        // shortcut: a file that cannot be read is replaced, losing what it held; keep it aside if that matters.
        let mut record = self.record().ok().flatten().unwrap_or_default();
        change(&mut record);
        record.version = VERSION;
        if record.edits == Edits::default() && record.marks.is_empty() {
            for path in [&self.hidden, &self.beside, &self.fallback] {
                let _ = std::fs::remove_file(path);
            }
            return Ok(None);
        }
        let text = toml::to_string(&record).expect("edits always serialise");
        let in_hidden = self.hidden.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| write_whole(&self.hidden, &text));
        match in_hidden {
            Ok(()) => {
                // The copies elsewhere are read later and would be stale: the one Revela 0.1
                // left beside the photo moves here, the one in the data folder goes.
                let _ = std::fs::remove_file(&self.beside);
                let _ = std::fs::remove_file(&self.fallback);
                Ok(Some(self.hidden.clone()))
            }
            Err(_) => {
                if let Some(dir) = self.fallback.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| SaveError::Io { path: dir.to_path_buf(), reason: e.to_string() })?;
                }
                write_whole(&self.fallback, &text).map_err(|e| SaveError::Io { path: self.fallback.clone(), reason: e.to_string() })?;
                Ok(Some(self.fallback.clone()))
            }
        }
    }
}

fn read(path: &Path) -> Result<Option<OnDisk>, LoadError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(LoadError::Unreadable { path: path.into(), reason: e.to_string() }),
    };
    let unreadable = |reason: String| LoadError::Unreadable { path: path.into(), reason };
    let value: toml::Table = text.parse().map_err(|e: toml::de::Error| unreadable(e.to_string()))?;
    let version = value.get("version").and_then(|v| v.as_integer()).ok_or_else(|| unreadable("no version".into()))?;
    if version > VERSION as i64 {
        return Err(LoadError::Newer { path: path.into(), version: version as u32 });
    }
    toml::from_str(&text).map(Some).map_err(|e| unreadable(e.to_string()))
}

fn newer_on_disk(path: &Path) -> Option<u32> {
    let value: toml::Table = std::fs::read_to_string(path).ok()?.parse().ok()?;
    let v = value.get("version")?.as_integer()?;
    (v > VERSION as i64).then_some(v as u32)
}

fn write_whole(path: &Path, text: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// FNV-1a, 64 bits: a fixed hash, so the same path gives the same name in every build.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

#[cfg(test)]
mod tests {
    use super::*;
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
            return eprintln!("skipped: running as a user who writes anywhere");
        }
        let data = d.path().join("data");
        let f = EditsFile::new(&photo, &data);
        let went = f.save(&some()).unwrap().unwrap();
        assert!(went.starts_with(data.join("edits")), "{}", went.display());
        assert_eq!(f.load().unwrap(), Some(some()));
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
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
