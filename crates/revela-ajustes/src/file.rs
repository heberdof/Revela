//! The edits file: beside the photo (`photo.ARW` → `photo.ARW.revela`), or, where the photo's
//! folder cannot be written, in Revela's data folder. The photo itself is never written.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::Edits;

/// The version of the file format this program writes. A file of a newer version is read
/// by nobody here and never overwritten.
pub const VERSION: u32 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
struct OnDisk {
    version: u32,
    #[serde(default)]
    edits: Edits,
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
    beside: PathBuf,
    fallback: PathBuf,
}

impl EditsFile {
    /// `data_dir` is Revela's data folder (e.g. `~/.local/share/revela`).
    pub fn new(photo: &Path, data_dir: &Path) -> Self {
        let mut beside = photo.as_os_str().to_owned();
        beside.push(".revela");
        let full = std::path::absolute(photo).unwrap_or_else(|_| photo.to_path_buf());
        let name = photo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // shortcut: the fallback is found by the photo's full path, so a moved photo loses it; add the photo's content to the key if that matters.
        let fallback = data_dir.join("edits").join(format!("{:016x}-{name}.revela", fnv1a(full.as_os_str().as_encoded_bytes())));
        EditsFile { beside: PathBuf::from(beside), fallback }
    }

    /// The edits kept for the photo: beside it first, then in the data folder. `None` when
    /// there are none.
    pub fn load(&self) -> Result<Option<Edits>, LoadError> {
        for path in [&self.beside, &self.fallback] {
            if let Some(e) = read(path)? {
                return Ok(Some(e));
            }
        }
        Ok(None)
    }

    /// Writes the edits beside the photo, or in the data folder when that folder refuses.
    /// Returns where they went. Each write replaces the file whole, so a crash leaves the
    /// old file or the new one, never half of one.
    pub fn save(&self, edits: &Edits) -> Result<PathBuf, SaveError> {
        let text = toml::to_string(&OnDisk { version: VERSION, edits: edits.clone() }).expect("edits always serialise");
        for path in [&self.beside, &self.fallback] {
            if let Some(version) = newer_on_disk(path) {
                return Err(SaveError::Newer { path: path.clone(), version });
            }
        }
        match write_whole(&self.beside, &text) {
            Ok(()) => {
                // An older copy in the data folder would hide nothing (beside is read first),
                // but it would be stale: drop it.
                let _ = std::fs::remove_file(&self.fallback);
                Ok(self.beside.clone())
            }
            Err(_) => {
                if let Some(dir) = self.fallback.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| SaveError::Io { path: dir.to_path_buf(), reason: e.to_string() })?;
                }
                write_whole(&self.fallback, &text).map_err(|e| SaveError::Io { path: self.fallback.clone(), reason: e.to_string() })?;
                Ok(self.fallback.clone())
            }
        }
    }
}

fn read(path: &Path) -> Result<Option<Edits>, LoadError> {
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
    let on_disk: OnDisk = toml::from_str(&text).map_err(|e| unreadable(e.to_string()))?;
    Ok(Some(on_disk.edits))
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
fn fnv1a(bytes: &[u8]) -> u64 {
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
    fn edits_go_beside_the_photo_and_come_back() {
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("a.ARW");
        std::fs::write(&photo, b"raw").unwrap();
        let f = EditsFile::new(&photo, &d.path().join("data"));
        assert_eq!(f.load().unwrap(), None);
        assert_eq!(f.save(&some()).unwrap(), d.path().join("a.ARW.revela"));
        assert_eq!(f.load().unwrap(), Some(some()));
        assert_eq!(std::fs::read(&photo).unwrap(), b"raw", "the photo is never written");
        assert!(!d.path().join("a.ARW.revela.tmp").exists());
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
        let went = f.save(&some()).unwrap();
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
        std::fs::write(d.path().join("c.dng.revela"), newer).unwrap();
        assert!(matches!(f.load(), Err(LoadError::Newer { version: 99, .. })));
        assert!(matches!(f.save(&some()), Err(SaveError::Newer { version: 99, .. })));
        assert_eq!(std::fs::read_to_string(d.path().join("c.dng.revela")).unwrap(), newer);
    }

    #[test]
    fn a_broken_file_says_so_and_missing_fields_are_neutral() {
        let d = tempfile::tempdir().unwrap();
        let photo = d.path().join("e.png");
        let f = EditsFile::new(&photo, &d.path().join("data"));
        std::fs::write(d.path().join("e.png.revela"), "not toml [").unwrap();
        assert!(matches!(f.load(), Err(LoadError::Unreadable { .. })));
        std::fs::write(d.path().join("e.png.revela"), "version = 1\n[edits]\nexposure = 2.0\n").unwrap();
        assert_eq!(f.load().unwrap(), Some(Edits { exposure: 2.0, ..Default::default() }));
    }

    #[test]
    fn the_hash_is_fixed() {
        // FNV-1a test vectors (the empty input and "a").
        assert_eq!(fnv1a(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a(b"a"), 0xaf63dc4c8601ec8c);
    }
}
