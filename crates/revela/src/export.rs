//! Writing the developed photo to a file: JPEG, PNG or TIFF, in sRGB with its profile.

use std::io::Write;
use std::path::{Path, PathBuf};

use image::{ExtendedColorType, ImageEncoder};
use revela_render::Exported;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Quality 1 to 100.
    Jpeg(u8),
    Png { sixteen: bool },
    Tiff { sixteen: bool },
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Jpeg(_) => "jpg",
            Format::Png { .. } => "png",
            Format::Tiff { .. } => "tif",
        }
    }
}

/// The name offered for the export: the photo's own, with `-revela` and the new extension.
pub fn suggested_name(photo: &Path, format: Format) -> String {
    let stem = photo.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "foto".into());
    format!("{stem}-revela.{}", format.extension())
}

/// Where one photo of a batch export goes in `dir`: its suggested name, or `-2`, `-3`… before the
/// extension when a file is there already or another photo of the same batch took the name (`foto.ARW`
/// and `foto.jpg` both give `foto-revela.jpg`). Nothing is ever overwritten. `taken` holds the names
/// given so far in this batch.
pub fn batch_path(dir: &Path, photo: &Path, format: Format, taken: &mut std::collections::HashSet<PathBuf>) -> PathBuf {
    let name = suggested_name(photo, format);
    let stem = name.strip_suffix(&format!(".{}", format.extension())).unwrap_or(&name).to_owned();
    let path = (1..)
        .map(|n| dir.join(if n == 1 { name.clone() } else { format!("{stem}-{n}.{}", format.extension()) }))
        .find(|p| !p.exists() && !taken.contains(p))
        .expect("some name is free");
    taken.insert(path.clone());
    path
}

/// What the export of many photos does, on its own thread.
pub struct Batch {
    pub photos: Vec<PathBuf>,
    pub dir: PathBuf,
    pub format: Format,
    pub keep_gps: bool,
}

/// How a batch ended: the photos written, the ones that failed with the reason, and whether it was
/// cancelled before the last photo.
#[derive(Debug, Default)]
pub struct Report {
    pub exported: usize,
    pub failed: Vec<(PathBuf, String)>,
    pub cancelled: bool,
}

/// Exports the photos of `batch` one by one, each as `develop` gives it (the picture and the photo's
/// EXIF). A photo that fails is noted and the others go on; `cancel` is looked at before each photo, so
/// the files already written stay and none is left half done. `at(i)` is told when photo `i` starts.
pub fn run_batch(
    batch: &Batch,
    cancel: &std::sync::atomic::AtomicBool,
    mut develop: impl FnMut(&Path) -> Result<(Exported, Option<Vec<u8>>), String>,
    mut at: impl FnMut(usize),
) -> Report {
    let mut report = Report::default();
    let mut taken = std::collections::HashSet::new();
    for (i, photo) in batch.photos.iter().enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        at(i);
        // the name is chosen once the photo is developed, so a failed photo takes none
        let done = develop(photo).and_then(|(picture, exif)| {
            let target = batch_path(&batch.dir, photo, batch.format, &mut taken);
            write(&target, &picture, batch.format, exif.as_deref(), batch.keep_gps)
        });
        match done {
            Ok(()) => report.exported += 1,
            Err(e) => report.failed.push((photo.clone(), e)),
        }
    }
    report
}

/// Develops one photo of a batch on `worker`, with the edits saved for it (none: as it is).
pub fn develop(worker: &revela_render::Worker, data: &Path, long_edge: Option<u32>, path: &Path) -> Result<(Exported, Option<Vec<u8>>), String> {
    let edits = revela_ajustes::EditsFile::new(path, data).load().map_err(|e| e.to_string())?.unwrap_or_default();
    // the camera's lens correction is part of how the file is opened
    let photo = revela_abrir::open_with(path, edits.lens.camera).map_err(|e| e.to_string())?;
    let scene = photo.kind == revela_abrir::Kind::Raw;
    worker.set_photo(photo.width, photo.height, photo.orientation, photo.base_exposure, scene, photo.rgb);
    let picture = worker.export(edits, long_edge).recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
    Ok((picture, photo.exif))
}

/// Encodes and writes the file whole (a temporary file, then renamed over), so a failure
/// leaves no half-written photo.
/// `exif` is the source photo's EXIF block; it goes out rewritten (see `revela_abrir::exif`),
/// with the GPS only when `keep_gps`. A block that cannot be rewritten is left out.
// shortcut: the TIFF encoder of the image crate takes no EXIF, so a TIFF export has none; write the tag in the TIFF ourselves when people ask for it.
pub fn write(path: &Path, picture: &Exported, format: Format, exif: Option<&[u8]>, keep_gps: bool) -> Result<(), String> {
    let (w, h) = (picture.width, picture.height);
    let rgb16: Vec<u16> = picture.pixels.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let rgb8: Vec<u8> = rgb16.iter().map(|&v| ((v as u32 + 128) / 257) as u8).collect();
    let bytes16: Vec<u8> = rgb16.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let icc = moxcms::ColorProfile::new_srgb().encode().map_err(|e| e.to_string())?;

    let exif = exif.and_then(|e| revela_abrir::exif::rewrite(e, w, h, keep_gps));
    let mut out = Vec::new();
    let r = match format {
        Format::Jpeg(q) => {
            let mut e = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, q.clamp(1, 100));
            let _ = e.set_icc_profile(icc);
            if let Some(x) = exif {
                let _ = e.set_exif_metadata(x);
            }
            e.write_image(&rgb8, w, h, ExtendedColorType::Rgb8)
        }
        Format::Png { sixteen } => {
            let mut e = image::codecs::png::PngEncoder::new(&mut out);
            let _ = e.set_icc_profile(icc);
            if let Some(x) = exif {
                let _ = e.set_exif_metadata(x);
            }
            match sixteen {
                true => e.write_image(&bytes16, w, h, ExtendedColorType::Rgb16),
                false => e.write_image(&rgb8, w, h, ExtendedColorType::Rgb8),
            }
        }
        Format::Tiff { sixteen } => {
            let mut e = image::codecs::tiff::TiffEncoder::new(std::io::Cursor::new(&mut out));
            let _ = e.set_icc_profile(icc);
            match sixteen {
                true => e.write_image(&bytes16, w, h, ExtendedColorType::Rgb16),
                false => e.write_image(&rgb8, w, h, ExtendedColorType::Rgb8),
            }
        }
    };
    r.map_err(|e| e.to_string())?;

    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&out)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_never_overwrites_and_never_gives_one_name_twice() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a-revela.jpg"), b"old").unwrap();
        let mut taken = std::collections::HashSet::new();
        let names: Vec<_> = ["x/a.ARW", "y/a.jpg", "b.png", "x/a.dng"]
            .iter()
            .map(|p| batch_path(d.path(), Path::new(p), Format::Jpeg(92), &mut taken).file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a-revela-2.jpg", "a-revela-3.jpg", "b-revela.jpg", "a-revela-4.jpg"]);
        assert_eq!(std::fs::read(d.path().join("a-revela.jpg")).unwrap(), b"old");
    }

    fn picture() -> Exported {
        // 2 × 1: mid grey and a pure red, 16 bits.
        Exported { width: 2, height: 1, pixels: vec![32896, 32896, 32896, 65535, 65535, 0, 0, 65535] }
    }

    #[test]
    fn each_format_writes_a_file_that_reads_back() {
        let d = tempfile::tempdir().unwrap();
        for f in [Format::Jpeg(95), Format::Png { sixteen: true }, Format::Png { sixteen: false }, Format::Tiff { sixteen: true }, Format::Tiff { sixteen: false }] {
            let p = d.path().join(format!("x-{f:?}.{}", f.extension()));
            write(&p, &picture(), f, None, false).unwrap();
            let back = image::open(&p).unwrap().into_rgb16();
            assert_eq!(back.dimensions(), (2, 1), "{f:?}");
            let red = back.get_pixel(1, 0);
            assert!(red[0] > 60000 && red[1] < 3000, "{f:?}: {red:?}");
            if f == (Format::Png { sixteen: true }) {
                assert_eq!(back.get_pixel(0, 0)[0], 32896, "16 bits kept exactly");
            }
        }
        assert!(std::fs::read_dir(d.path()).unwrap().all(|e| !e.unwrap().path().to_string_lossy().ends_with(".tmp")));
    }

    #[test]
    fn jpeg_and_png_carry_the_rewritten_exif() {
        use image::ImageDecoder;
        // Little-endian TIFF: IFD0 with Orientation 6 and a GPS pointer to an IFD with one entry.
        let mut x = b"II*\0\x08\0\0\0".to_vec();
        x.extend([2, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0x25, 0x88, 4, 0, 1, 0, 0, 0, 0x26, 0, 0, 0, 0, 0, 0, 0]);
        x.extend([1, 0, 1, 0, 2, 0, 2, 0, 0, 0, b'N', 0, 0, 0, 0, 0, 0, 0]);
        let d = tempfile::tempdir().unwrap();
        for (f, keep) in [(Format::Jpeg(90), false), (Format::Jpeg(90), true), (Format::Png { sixteen: false }, false), (Format::Png { sixteen: true }, true)] {
            let p = d.path().join(format!("e-{f:?}-{keep}.{}", f.extension()));
            write(&p, &picture(), f, Some(&x), keep).unwrap();
            let mut dec = image::ImageReader::open(&p).unwrap().with_guessed_format().unwrap().into_decoder().unwrap();
            let block = dec.exif_metadata().unwrap().expect("EXIF written");
            assert_eq!(dec.orientation().unwrap().to_exif(), 1, "{f:?}");
            assert!(block.windows(6).any(|w| w == b"Revela"));
            let has_gps = revela_abrir::exif::rewrite(&block, 2, 1, true).is_some_and(|b| b.windows(2).any(|w| w == [0x25, 0x88]));
            assert_eq!(has_gps, keep, "{f:?}");
        }
        // A broken block exports without EXIF.
        let p = d.path().join("broken.jpg");
        write(&p, &picture(), Format::Jpeg(90), Some(b"nonsense"), true).unwrap();
        let mut dec = image::ImageReader::open(&p).unwrap().with_guessed_format().unwrap().into_decoder().unwrap();
        assert!(dec.exif_metadata().unwrap().is_none());
    }

    /// A small photo as the batch's stand-in for the GPU: the file read back as the picture.
    fn read_back(path: &Path) -> Result<(Exported, Option<Vec<u8>>), String> {
        let img = image::open(path).map_err(|e| e.to_string())?.into_rgba16();
        Ok((Exported { width: img.width(), height: img.height(), pixels: img.into_raw() }, None))
    }

    /// 100 photos, `a.jpg` and `a.png` among them from two folders, and a file already in the target.
    fn hundred(root: &Path) -> Vec<PathBuf> {
        let mut photos = vec![];
        for (dir, name) in [("x", "a.jpg"), ("y", "a.png")] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            photos.push(root.join(dir).join(name));
        }
        std::fs::create_dir_all(root.join("z")).unwrap();
        photos.extend((0..98).map(|i| root.join("z").join(format!("n{i}.jpg"))));
        for p in &photos {
            image::RgbImage::from_pixel(8, 6, image::Rgb([200, 90, 30])).save(p).unwrap();
        }
        photos
    }

    fn batch(root: &Path, photos: Vec<PathBuf>) -> Batch {
        std::fs::create_dir_all(root.join("out")).unwrap();
        Batch { photos, dir: root.join("out"), format: Format::Jpeg(90), keep_gps: false }
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn a_hundred_photos_leave_a_hundred_files_and_keep_what_was_there() {
        let d = tempfile::tempdir().unwrap();
        let b = batch(d.path(), hundred(d.path()));
        std::fs::write(b.dir.join("a-revela.jpg"), b"mine").unwrap();
        let mut seen = vec![];
        let r = run_batch(&b, &std::sync::atomic::AtomicBool::new(false), read_back, |i| seen.push(i));
        assert_eq!((r.exported, r.failed.len(), r.cancelled), (100, 0, false));
        assert_eq!(seen, (0..100).collect::<Vec<_>>());
        let names = files_in(&b.dir);
        assert_eq!(names.len(), 101, "100 photos and the file that was there");
        assert_eq!(std::fs::read(b.dir.join("a-revela.jpg")).unwrap(), b"mine");
        assert!(names.contains(&"a-revela-2.jpg".into()) && names.contains(&"a-revela-3.jpg".into()), "{names:?}");
        assert!(names.iter().all(|n| !n.ends_with(".tmp")));
    }

    #[test]
    fn cancelling_in_the_middle_leaves_only_whole_files() {
        let d = tempfile::tempdir().unwrap();
        let b = batch(d.path(), hundred(d.path()));
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut n = 0;
        let r = run_batch(&b, &cancel, |p| {
            n += 1;
            if n == 10 {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            read_back(p)
        }, |_| {});
        assert_eq!((r.exported, r.cancelled), (10, true));
        let names = files_in(&b.dir);
        assert_eq!(names.len(), 10);
        for n in names {
            assert_eq!(image::open(b.dir.join(&n)).unwrap().width(), 8, "{n}");
        }
    }

    #[test]
    fn an_unreadable_photo_is_a_failure_in_the_list_and_the_others_go_out() {
        let d = tempfile::tempdir().unwrap();
        let mut photos = hundred(d.path());
        std::fs::write(&photos[50], b"not a picture").unwrap();
        let b = batch(d.path(), std::mem::take(&mut photos));
        let r = run_batch(&b, &std::sync::atomic::AtomicBool::new(false), read_back, |_| {});
        assert_eq!((r.exported, r.failed.len()), (99, 1));
        assert_eq!(r.failed[0].0, b.photos[50]);
        assert!(!r.failed[0].1.is_empty());
        assert_eq!(files_in(&b.dir).len(), 99);
    }

    #[test]
    fn the_suggested_name_keeps_the_photo_s() {
        assert_eq!(suggested_name(Path::new("/a/IMG_1.CR3"), Format::Jpeg(90)), "IMG_1-revela.jpg");
        assert_eq!(suggested_name(Path::new("b.heic"), Format::Tiff { sixteen: true }), "b-revela.tif");
    }
}
