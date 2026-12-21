//! Writing the developed photo to a file: JPEG, PNG or TIFF, in sRGB with its profile, or in the profile
//! the person chose for the paper proof.

use std::io::Write;
use std::path::{Path, PathBuf};

use image::{ExtendedColorType, ImageEncoder};
use revela_render::Exported;

use crate::i18n::gettext;
pub use crate::proof::Output;
use crate::proof::{Converted, Kind};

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
    /// The profile the colours are converted to; `None`: sRGB.
    pub color: Option<Output>,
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
            write(&target, &picture, batch.format, exif.as_deref(), batch.keep_gps, batch.color.as_ref())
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
/// `color`: the profile to convert the colours to and to write in the file (`None`: sRGB). A CMYK
/// profile goes in a TIFF only.
pub fn write(path: &Path, picture: &Exported, format: Format, exif: Option<&[u8]>, keep_gps: bool, color: Option<&Output>) -> Result<(), String> {
    let (w, h) = (picture.width, picture.height);
    if color.is_some_and(|c| c.profile.kind == Kind::Cmyk) && !matches!(format, Format::Tiff { .. }) {
        return Err(cmyk_needs_tiff());
    }
    let mut rgb16: Vec<u16> = picture.pixels.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut icc = None;
    let mut cmyk = None;
    if let Some(c) = color {
        match crate::proof::convert(c, &rgb16)? {
            Converted::Rgb(v) => rgb16 = v,
            Converted::Cmyk(v) => cmyk = Some(v),
        }
        icc = Some(c.profile.bytes.clone());
    }
    let icc = match icc {
        Some(i) => i,
        None => moxcms::ColorProfile::new_srgb().encode().map_err(|e| e.to_string())?,
    };
    let rgb8: Vec<u8> = rgb16.iter().map(|&v| ((v as u32 + 128) / 257) as u8).collect();
    let bytes16: Vec<u8> = rgb16.iter().flat_map(|v| v.to_ne_bytes()).collect();

    let exif = exif.and_then(|e| revela_abrir::exif::rewrite(e, w, h, keep_gps));
    let mut out = Vec::new();
    let r = match (format, &cmyk) {
        (Format::Tiff { sixteen }, Some(c)) => {
            out = cmyk_tiff(w, h, c, sixteen, &icc)?;
            Ok(())
        }
        _ => match format {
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
        },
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

/// Why a CMYK profile cannot go to a JPEG or a PNG.
fn cmyk_needs_tiff() -> String {
    gettext("Um perfil CMYK só pode ser gravado em TIFF: JPEG e PNG não guardam as quatro tintas. Escolha TIFF ou o perfil sRGB.")
}

/// A baseline TIFF of four-ink pixels (`cmyk`, four values a pixel, 0 for no ink; 16 bits, or 8 when not
/// `sixteen`) with the profile `icc` in it. Written by hand: the TIFF encoder of the image crate has no
/// four-ink pictures. One strip, no compression, little-endian.
// shortcut: no EXIF and a picture under 4 GB (classic TIFF's offsets are 32 bits), add them with BigTIFF if people ask.
fn cmyk_tiff(w: u32, h: u32, cmyk: &[u16], sixteen: bool, icc: &[u8]) -> Result<Vec<u8>, String> {
    let bytes = if sixteen { 2 } else { 1 };
    let data = cmyk.len() as u64 * bytes;
    if data + icc.len() as u64 + 1024 > u32::MAX as u64 {
        return Err(gettext("A foto é grande demais para um TIFF CMYK. Exporte num tamanho menor."));
    }
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    // the entries, by tag number; a value that does not fit in four bytes is a pointer past the table
    let entries = 12u32;
    let table = 8 + 2 + entries * 12 + 4;
    let (bits_at, icc_at) = (table, table + 8);
    let data_at = (icc_at + icc.len() as u32).next_multiple_of(2);
    let tag = |out: &mut Vec<u8>, id: u16, kind: u16, count: u32, value: u32| {
        out.extend(id.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend(value.to_le_bytes());
    };
    out.extend((entries as u16).to_le_bytes());
    let (short, long) = (3, 4);
    tag(&mut out, 256, long, 1, w);
    tag(&mut out, 257, long, 1, h);
    tag(&mut out, 258, short, 4, bits_at);
    tag(&mut out, 259, short, 1, 1); // no compression
    tag(&mut out, 262, short, 1, 5); // separated
    tag(&mut out, 273, long, 1, data_at);
    tag(&mut out, 277, short, 1, 4);
    tag(&mut out, 278, long, 1, h);
    tag(&mut out, 279, long, 1, data as u32);
    tag(&mut out, 284, short, 1, 1); // the samples of a pixel together
    tag(&mut out, 332, short, 1, 1); // the inks are cyan, magenta, yellow and black
    tag(&mut out, 34675, 7, icc.len() as u32, icc_at);
    out.extend(0u32.to_le_bytes());
    let bits = if sixteen { 16u16 } else { 8 };
    for _ in 0..4 {
        out.extend(bits.to_le_bytes());
    }
    out.extend(icc);
    out.resize(data_at as usize, 0);
    match sixteen {
        true => out.extend(cmyk.iter().flat_map(|v| v.to_le_bytes())),
        false => out.extend(cmyk.iter().map(|&v| ((v as u32 + 128) / 257) as u8)),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proof::Kind;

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
            write(&p, &picture(), f, None, false, None).unwrap();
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

    fn paper() -> Output {
        Output { profile: crate::proof::tests::loaded(), intent: crate::proof::Intent::Relative }
    }

    /// The profile a file carries, read by the image crate.
    fn profile_of(path: &Path) -> Option<Vec<u8>> {
        use image::ImageDecoder;
        // the image crate's TIFF decoder does not hand the tag back as it is written: read the tag itself
        if path.extension().is_some_and(|e| e == "tif") {
            let t = std::fs::read(path).unwrap();
            let (_, n, at) = *tiff_tags(&t).get(&34675)?;
            return Some(t[at as usize..(at + n) as usize].to_vec());
        }
        image::ImageReader::open(path).unwrap().with_guessed_format().unwrap().into_decoder().unwrap().icc_profile().unwrap()
    }

    #[test]
    fn an_rgb_profile_is_written_into_each_format_and_the_colours_go_through_it() {
        let d = tempfile::tempdir().unwrap();
        let out = paper();
        for f in [Format::Jpeg(95), Format::Png { sixteen: true }, Format::Png { sixteen: false }, Format::Tiff { sixteen: true }, Format::Tiff { sixteen: false }] {
            let (plain, proofed) = (d.path().join(format!("a-{f:?}.{}", f.extension())), d.path().join(format!("b-{f:?}.{}", f.extension())));
            write(&plain, &picture(), f, None, false, None).unwrap();
            write(&proofed, &picture(), f, None, false, Some(&out)).unwrap();
            assert_eq!(profile_of(&proofed).as_deref(), Some(&out.profile.bytes[..]), "{f:?}: the file carries the chosen profile");
            assert_ne!(profile_of(&plain).as_deref(), Some(&out.profile.bytes[..]), "{f:?}: sRGB stays the default");
            let (a, b) = (image::open(&plain).unwrap().into_rgb16(), image::open(&proofed).unwrap().into_rgb16());
            // the mid grey (0.5 in sRGB) is a little lighter in the gamma 2.2 of the printer's profile, and the red is its own
            assert_ne!(a.get_pixel(0, 0), b.get_pixel(0, 0), "{f:?}: the numbers changed");
        }
    }

    #[test]
    fn a_cmyk_profile_refuses_jpeg_and_png_with_a_sentence() {
        let d = tempfile::tempdir().unwrap();
        let link = lcms2::Profile::ink_limiting(lcms2::ColorSpaceSignature::CmykData, 300.0).unwrap().icc().unwrap();
        let out = Output { profile: crate::proof::Loaded { bytes: link, name: "tintas".into(), kind: Kind::Cmyk }, intent: crate::proof::Intent::Relative };
        for f in [Format::Jpeg(90), Format::Png { sixteen: true }, Format::Png { sixteen: false }] {
            let p = d.path().join(format!("c.{}", f.extension()));
            let e = write(&p, &picture(), f, None, false, Some(&out)).unwrap_err();
            assert!(e.contains("TIFF"), "{f:?}: {e}");
            assert!(!p.exists(), "nothing is written");
        }
    }

    /// The tags of the first image of a little-endian TIFF: (type, count, value or offset) by tag.
    fn tiff_tags(t: &[u8]) -> std::collections::HashMap<u16, (u16, u32, u32)> {
        let u16_at = |i: usize| u16::from_le_bytes([t[i], t[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([t[i], t[i + 1], t[i + 2], t[i + 3]]);
        assert_eq!(&t[..4], b"II*\0");
        let at = u32_at(4) as usize;
        (0..u16_at(at) as usize).map(|i| at + 2 + i * 12).map(|e| (u16_at(e), (u16_at(e + 2), u32_at(e + 4), u32_at(e + 8)))).collect()
    }

    #[test]
    fn the_cmyk_tiff_has_four_channels_the_profile_and_the_inks_as_given() {
        let icc = crate::proof::tests::paper_profile();
        let cmyk = [0u16, 65535, 32896, 257, 1, 2, 3, 4];
        for sixteen in [false, true] {
            let t = cmyk_tiff(2, 1, &cmyk, sixteen, &icc).unwrap();
            let tags = tiff_tags(&t);
            assert_eq!((tags[&277].2, tags[&262].2, tags[&256].2, tags[&257].2), (4, 5, 2, 1), "four samples, separated, 2 x 1");
            let (_, n, at) = tags[&34675];
            assert_eq!(&t[at as usize..(at + n) as usize], &icc[..], "the profile is in the file");
            let (_, count, at) = tags[&273];
            assert_eq!(count, 1);
            let data = &t[at as usize..];
            if sixteen {
                assert_eq!(&data[..4], &[0, 0, 255, 255]);
                assert_eq!(tags[&279].2, 16);
            } else {
                assert_eq!(&data[..8], &[0, 255, 128, 1, 0, 0, 0, 0], "8 bits from the 16");
                assert_eq!(tags[&279].2, 8);
            }
        }
    }

    /// With the real CMYK profile: `REVELA_TEST_ICC`, run with `--ignored`. A TIFF of 8 and one of 16 bits with
    /// four channels and the profile in them, that the image crate also reads.
    #[test]
    #[ignore = "needs a CMYK profile of its own in REVELA_TEST_ICC"]
    fn a_cmyk_tiff_of_8_and_16_bits_reads_back_with_the_profile_and_four_channels() {
        let path = std::env::var_os("REVELA_TEST_ICC").expect("REVELA_TEST_ICC");
        let profile = crate::proof::load(Path::new(&path)).unwrap();
        assert_eq!(profile.kind, Kind::Cmyk, "the profile is CMYK");
        let out = Output { profile, intent: crate::proof::Intent::Relative };
        let d = tempfile::tempdir().unwrap();
        for sixteen in [false, true] {
            let p = d.path().join(format!("cmyk-{sixteen}.tif"));
            write(&p, &picture(), Format::Tiff { sixteen }, None, false, Some(&out)).unwrap();
            let t = std::fs::read(&p).unwrap();
            let tags = tiff_tags(&t);
            assert_eq!((tags[&277].2, tags[&262].2), (4, 5));
            let (_, n, at) = tags[&34675];
            assert_eq!(&t[at as usize..(at + n) as usize], &out.profile.bytes[..]);
            // the red's pixel has ink: yellow and magenta high, cyan low (8 bits, or the high byte of 16)
            let data = &t[tags[&273].2 as usize..];
            let px = if sixteen { 8 } else { 4 };
            let red: Vec<u16> = if sixteen { data[px..px * 2].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect() } else { data[px..px * 2].iter().map(|&v| v as u16 * 257).collect() };
            assert!(red[1] > 40000 && red[2] > 40000 && red[0] < 20000, "red is magenta and yellow: {red:?}");
            let back = image::open(&p).unwrap();
            assert_eq!((back.width(), back.height()), (2, 1));
            println!("PROOF CMYK TIFF {} bits: four channels, the profile ({} bytes) inside, the red is {red:?}", if sixteen { 16 } else { 8 }, n);
        }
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
            write(&p, &picture(), f, Some(&x), keep, None).unwrap();
            let mut dec = image::ImageReader::open(&p).unwrap().with_guessed_format().unwrap().into_decoder().unwrap();
            let block = dec.exif_metadata().unwrap().expect("EXIF written");
            assert_eq!(dec.orientation().unwrap().to_exif(), 1, "{f:?}");
            assert!(block.windows(6).any(|w| w == b"Revela"));
            let has_gps = revela_abrir::exif::rewrite(&block, 2, 1, true).is_some_and(|b| b.windows(2).any(|w| w == [0x25, 0x88]));
            assert_eq!(has_gps, keep, "{f:?}");
        }
        // A broken block exports without EXIF.
        let p = d.path().join("broken.jpg");
        write(&p, &picture(), Format::Jpeg(90), Some(b"nonsense"), true, None).unwrap();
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
        Batch { photos, dir: root.join("out"), format: Format::Jpeg(90), keep_gps: false, color: None }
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
