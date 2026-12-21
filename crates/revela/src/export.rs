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

    #[test]
    fn the_suggested_name_keeps_the_photo_s() {
        assert_eq!(suggested_name(Path::new("/a/IMG_1.CR3"), Format::Jpeg(90)), "IMG_1-revela.jpg");
        assert_eq!(suggested_name(Path::new("b.heic"), Format::Tiff { sixteen: true }), "b-revela.tif");
    }
}
