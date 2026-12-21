//! Opening a photo: camera RAW files (through FlashRaw) and the common formats. Every photo
//! comes out the same way: linear light in Rec. 2020 primaries, f32 RGB, plus the EXIF
//! orientation still to apply.

use std::path::Path;

pub mod exif;

/// The file extensions opened as camera RAW files, lower case.
pub const RAW_EXTENSIONS: &[&str] = &[
    "3fr", "arw", "cr2", "cr3", "crw", "dcr", "dng", "erf", "fff", "gpr", "iiq", "kdc", "mef",
    "mos", "mrw", "nef", "nrw", "orf", "pef", "raf", "rw2", "rwl", "sr2", "srf", "srw", "x3f",
];

/// The common formats, lower case.
pub const COMMON_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "tif", "tiff", "webp", "heic", "heif"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Raw,
    Common,
}

/// A photo ready for the pipeline.
pub struct Photo {
    pub width: u32,
    pub height: u32,
    /// Linear light, Rec. 2020 primaries, three values per pixel, row by row. Not clipped.
    pub rgb: Vec<f32>,
    /// EXIF orientation (1 to 8) the pixels still need.
    pub orientation: u8,
    pub kind: Kind,
    /// Stops of light the camera or the file asks to add before the tone curve (a DNG's
    /// BaselineExposure, or FlashRaw's measure for the camera). 0 for the common formats.
    pub base_exposure: f32,
    /// The file's EXIF as a TIFF stream (without the `Exif\0\0` prefix), if it has any.
    pub exif: Option<Vec<u8>>,
}

#[derive(Debug)]
pub enum Error {
    /// The extension is neither a RAW nor a common format.
    NotAPhoto,
    /// A RAW file FlashRaw cannot develop. `preview` is the embedded JPEG, if there is one.
    RawNotDeveloped { reason: String, preview: Option<Vec<u8>> },
    Common(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotAPhoto => write!(f, "not a photo format"),
            Error::RawNotDeveloped { reason, .. } => write!(f, "this RAW cannot be developed: {reason}"),
            Error::Common(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

pub fn kind_of(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if RAW_EXTENSIONS.contains(&ext.as_str()) {
        Some(Kind::Raw)
    } else if COMMON_EXTENSIONS.contains(&ext.as_str()) {
        Some(Kind::Common)
    } else {
        None
    }
}

pub fn open(path: &Path) -> Result<Photo, Error> {
    match kind_of(path).ok_or(Error::NotAPhoto)? {
        Kind::Raw => open_raw(path),
        Kind::Common => open_common(path),
    }
}

/// The embedded JPEG of a RAW file, the largest one, to show while the RAW develops.
pub fn embedded_preview(path: &Path) -> Option<Vec<u8>> {
    let raw = flashraw::FlashRaw::open_path(path).ok()?;
    let p = raw.preview()?;
    raw.preview_bytes(p).ok().map(<[u8]>::to_vec)
}

fn open_raw(path: &Path) -> Result<Photo, Error> {
    let not_developed = |reason: String| Error::RawNotDeveloped { reason, preview: embedded_preview(path) };
    let raw = flashraw::FlashRaw::open_path(path).map_err(|e| not_developed(e.to_string()))?;
    let opts = flashraw::DecodeOptions::new(flashraw::OutputFormat::LinearRgbF32)
        .with_color_space(flashraw::ColorSpace::Rec2020);
    let frame = raw.decode(opts).map_err(|e| not_developed(e.to_string()))?;
    let rgb = frame.as_f32().ok_or_else(|| not_developed("no linear output".into()))?.to_vec();
    Ok(Photo { width: frame.width(), height: frame.height(), rgb, orientation: frame.orientation as u8, kind: Kind::Raw, base_exposure: raw.tone_exposure() as f32, exif: raw.exif_bytes().map(<[u8]>::to_vec) })
}

fn open_common(path: &Path) -> Result<Photo, Error> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "heic" || ext == "heif" {
        return open_heif(path);
    }
    use image::ImageDecoder;
    let err = |e: image::ImageError| Error::Common(e.to_string());
    let mut decoder = image::ImageReader::open(path).map_err(|e| Error::Common(e.to_string()))?
        .with_guessed_format().map_err(|e| Error::Common(e.to_string()))?
        .into_decoder().map_err(err)?;
    let orientation = decoder.orientation().map(|o| o.to_exif()).unwrap_or(1);
    let icc = decoder.icc_profile().ok().flatten();
    let exif = decoder.exif_metadata().ok().flatten();
    // The TIFF decoder gives no EXIF block, but the file is one: read it from there.
    let exif = exif.or_else(|| matches!(ext.as_str(), "tif" | "tiff").then(|| std::fs::read(path).ok().and_then(|f| exif::from_tiff_file(&f))).flatten());
    let img = image::DynamicImage::from_decoder(decoder).map_err(err)?.into_rgb32f();
    let (width, height) = img.dimensions();
    let rgb = to_linear_rec2020(img.into_raw(), icc.as_deref())?;
    Ok(Photo { width, height, rgb, orientation, kind: Kind::Common, base_exposure: 0.0, exif })
}

/// HEIC/HEIF through the system's libheif. libheif applies the file's rotation and mirror
/// while decoding, so the pixels come out upright.
fn open_heif(path: &Path) -> Result<Photo, Error> {
    use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};
    let err = |e: libheif_rs::HeifError| Error::Common(e.to_string());
    let ctx = HeifContext::read_from_file(path.to_str().ok_or(Error::NotAPhoto)?).map_err(err)?;
    let handle = ctx.primary_image_handle().map_err(err)?;
    let deep = handle.luma_bits_per_pixel() > 8;
    let chroma = if deep { RgbChroma::HdrRgbLe } else { RgbChroma::Rgb };
    let img = LibHeif::new().decode(&handle, ColorSpace::Rgb(chroma), None).map_err(err)?;
    let plane = img.planes().interleaved.ok_or_else(|| Error::Common("no RGB plane".into()))?;
    let (width, height) = (plane.width, plane.height);
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for row in plane.data.chunks(plane.stride).take(height as usize) {
        if deep {
            let max = ((1u32 << plane.bits_per_pixel) - 1) as f32;
            rgb.extend(row[..width as usize * 6].chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]) as f32 / max));
        } else {
            rgb.extend(row[..width as usize * 3].iter().map(|&b| b as f32 / 255.0));
        }
    }
    // shortcut: a file with only an nclx colour description (no ICC) is taken as sRGB; read the nclx primaries if such files show up.
    let icc = handle.color_profile_raw().map(|p| p.data);
    let rgb = to_linear_rec2020(rgb, icc.as_deref())?;
    // The EXIF item starts with a 4-byte big-endian offset to the TIFF header (ISO 14496-12 / HEIF).
    let mut id = [0; 1];
    let exif = (handle.metadata_block_ids(&mut id, b"Exif") == 1)
        .then(|| handle.metadata(id[0]).ok())
        .flatten()
        .and_then(|b| b.get(4..)?.get(u32::from_be_bytes(b[..4].try_into().ok()?) as usize..).map(<[u8]>::to_vec));
    Ok(Photo { width, height, rgb, orientation: 1, kind: Kind::Common, base_exposure: 0.0, exif })
}

/// Display-encoded RGB in its own profile (sRGB without one) to linear light in Rec. 2020
/// primaries, through moxcms (the colour engine FlashRaw already uses).
fn to_linear_rec2020(rgb: Vec<f32>, icc: Option<&[u8]>) -> Result<Vec<f32>, Error> {
    use moxcms::{ColorProfile, Layout, ToneReprCurve, TransformOptions};
    let cms = |e: moxcms::CmsError| Error::Common(format!("colour profile: {e}"));
    let src = match icc {
        Some(bytes) => ColorProfile::new_from_slice(bytes).map_err(cms)?,
        None => ColorProfile::new_srgb(),
    };
    let mut dst = ColorProfile::new_bt2020();
    // An empty table is the identity curve: linear light.
    for trc in [&mut dst.red_trc, &mut dst.green_trc, &mut dst.blue_trc] {
        *trc = Some(ToneReprCurve::Lut(vec![]));
    }
    let t = src.create_transform_f32(Layout::Rgb, &dst, Layout::Rgb, TransformOptions::default()).map_err(cms)?;
    let mut out = vec![0.0; rgb.len()];
    t.transform(&rgb, &mut out).map_err(cms)?;
    Ok(out)
}

/// The sRGB decoding curve (IEC 61966-2-1), for the tests.
#[cfg(test)]
fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("revela-abrir-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join(name)
    }

    #[test]
    fn a_png_opens_as_linear_rec2020() {
        let p = temp("grey.png");
        // white, sRGB mid grey (128), black
        let img = image::RgbImage::from_fn(3, 1, |x, _| image::Rgb([[255, 128, 0][x as usize]; 3]));
        img.save(&p).unwrap();
        let photo = open(&p).unwrap();
        assert_eq!((photo.width, photo.height, photo.kind, photo.orientation), (3, 1, Kind::Common, 1));
        // A neutral stays neutral in Rec. 2020: each row of the matrix sums to 1.
        for (i, want) in [1.0, srgb_to_linear(128.0 / 255.0), 0.0].into_iter().enumerate() {
            for c in 0..3 {
                assert!((photo.rgb[i * 3 + c] - want).abs() < 2e-3, "pixel {i} channel {c}");
            }
        }
        assert!((srgb_to_linear(128.0 / 255.0) - 0.2158).abs() < 1e-3);
    }

    #[test]
    fn a_fake_raw_is_refused_with_its_reason() {
        let p = temp("fake.dng");
        std::fs::write(&p, b"not a raw file").unwrap();
        match open(&p) {
            Err(Error::RawNotDeveloped { reason, preview }) => {
                assert!(!reason.is_empty());
                assert!(preview.is_none());
            }
            other => panic!("expected RawNotDeveloped, got {:?}", other.err()),
        }
    }

    #[test]
    fn the_extension_decides_the_kind() {
        assert_eq!(kind_of(Path::new("a.CR3")), Some(Kind::Raw));
        assert_eq!(kind_of(Path::new("a.jpeg")), Some(Kind::Common));
        assert_eq!(kind_of(Path::new("a.txt")), None);
        assert_eq!(RAW_EXTENSIONS.len(), 26);
        assert_eq!(kind_of(Path::new("a.HEIC")), Some(Kind::Common));
        assert!(matches!(open(Path::new("a.txt")), Err(Error::NotAPhoto)));
    }
}
