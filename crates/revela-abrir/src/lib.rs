//! Opening a photo: camera RAW files (through FlashRaw) and the common formats. Every photo
//! comes out the same way: linear light in Rec. 2020 primaries, f32 RGB, plus the EXIF
//! orientation still to apply.

use std::path::Path;

pub mod exif;

/// The file extensions opened as camera RAW files, lower case.
pub const RAW_EXTENSIONS: &[&str] = &[
    "3fr", "arw", "cr2", "cr3", "crw", "dcr", "dng", "erf", "fff", "gpr", "iiq", "kdc", "mef", "mos", "mrw",
    "nef", "nrw", "orf", "pef", "raf", "rw2", "rwl", "sr2", "srf", "srw", "x3f",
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
    /// The file carries a calibration the camera wrote for its lens that FlashRaw can apply
    /// (distortion, fringes or vignetting). Always false for the common formats.
    pub lens_calibration: bool,
    /// What the correction asked for in [`open_with`] did: distortion, fringes, vignetting.
    pub lens_corrected: Option<[bool; 3]>,
}

impl Photo {
    /// True when the camera's lens correction put the points of the picture elsewhere (the vignetting alone
    /// does not). The size does not tell: a correction may leave it as it was.
    pub fn points_moved(&self) -> bool {
        self.lens_corrected
            .is_some_and(|[distortion, fringes, _]| distortion || fringes)
    }

    /// The size upright: EXIF orientations 5 to 8 lie the picture on its side.
    pub fn upright(&self) -> (u32, u32) {
        if (5..=8).contains(&self.orientation) {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

#[derive(Debug)]
pub enum Error {
    /// The extension is neither a RAW nor a common format.
    NotAPhoto,
    /// A RAW file FlashRaw cannot develop. `preview` is the embedded JPEG, if there is one.
    RawNotDeveloped {
        reason: String,
        preview: Option<Vec<u8>>,
    },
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
    open_with(path, false)
}

/// As [`open`]; with `lens` a RAW is developed with the correction its camera wrote into it
/// (distortion, fringes and vignetting, cropped so that no pixel is a repeated edge). It is a change of
/// the source, as opening is: the photo has to be opened again to turn it on or off.
pub fn open_with(path: &Path, lens: bool) -> Result<Photo, Error> {
    let kind = kind_of(path).ok_or(Error::NotAPhoto)?;
    // the libraries say in their own words that there is no file, or that it may not be read: the system's come first
    std::fs::File::open(path).map_err(|e| Error::Common(e.to_string()))?;
    match kind {
        Kind::Raw => open_raw(path, lens),
        Kind::Common => open_common(path),
    }
}

/// The embedded JPEG of a RAW file, the largest one, to show while the RAW develops.
pub fn embedded_preview(path: &Path) -> Option<Vec<u8>> {
    let raw = flashraw::FlashRaw::open_path(path).ok()?;
    let p = raw.preview()?;
    raw.preview_bytes(p).ok().map(<[u8]>::to_vec)
}

fn open_raw(path: &Path, lens: bool) -> Result<Photo, Error> {
    let not_developed = |reason: String| Error::RawNotDeveloped {
        reason,
        preview: embedded_preview(path),
    };
    let raw = flashraw::FlashRaw::open_path(path).map_err(|e| not_developed(e.to_string()))?;
    // Everything the file has, at full strength; the crop keeps only the pixels the lens recorded.
    let correction = flashraw::lens::LensCorrectionOptions {
        crop: flashraw::lens::LensCrop::AutoCrop,
        ..Default::default()
    };
    let found = raw.lens_corrections(&correction);
    let lens_calibration = [&found.distortion, &found.chromatic_aberration, &found.vignetting]
        .iter()
        .any(|i| i.status == flashraw::lens::CorrectionStatus::Available);
    let mut opts = flashraw::DecodeOptions::new(flashraw::OutputFormat::LinearRgbF32)
        .with_color_space(flashraw::ColorSpace::Rec2020);
    if lens && lens_calibration {
        opts.lens_correction = Some(correction);
    }
    let frame = raw.decode(opts).map_err(|e| not_developed(e.to_string()))?;
    let rgb = frame
        .as_f32()
        .ok_or_else(|| not_developed("no linear output".into()))?
        .to_vec();
    Ok(Photo {
        width: frame.width(),
        height: frame.height(),
        rgb,
        orientation: frame.orientation as u8,
        kind: Kind::Raw,
        base_exposure: raw.tone_exposure() as f32,
        exif: raw.exif_bytes().map(<[u8]>::to_vec),
        lens_calibration,
        lens_corrected: frame
            .lens_correction
            .as_ref()
            .map(|r| [r.distortion, r.chromatic_aberration, r.vignetting]),
    })
}

fn open_common(path: &Path) -> Result<Photo, Error> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "heic" || ext == "heif" {
        return open_heif(path);
    }
    use image::ImageDecoder;
    let err = |e: image::ImageError| Error::Common(e.to_string());
    let mut decoder = image::ImageReader::open(path)
        .map_err(|e| Error::Common(e.to_string()))?
        .with_guessed_format()
        .map_err(|e| Error::Common(e.to_string()))?
        .into_decoder()
        .map_err(err)?;
    let orientation = decoder.orientation().map(|o| o.to_exif()).unwrap_or(1);
    let icc = decoder.icc_profile().ok().flatten();
    let exif = decoder.exif_metadata().ok().flatten();
    // The TIFF decoder gives no EXIF block, but the file is one: read it from there.
    let exif = exif.or_else(|| {
        matches!(ext.as_str(), "tif" | "tiff")
            .then(|| std::fs::read(path).ok().and_then(|f| exif::from_tiff_file(&f)))
            .flatten()
    });
    let img = image::DynamicImage::from_decoder(decoder)
        .map_err(err)?
        .into_rgb32f();
    let (width, height) = img.dimensions();
    let rgb = to_linear_rec2020(img.into_raw(), icc.as_deref())?;
    Ok(Photo {
        width,
        height,
        rgb,
        orientation,
        kind: Kind::Common,
        base_exposure: 0.0,
        exif,
        lens_calibration: false,
        lens_corrected: None,
    })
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
    let img = LibHeif::new()
        .decode(&handle, ColorSpace::Rgb(chroma), None)
        .map_err(err)?;
    let plane = img
        .planes()
        .interleaved
        .ok_or_else(|| Error::Common("no RGB plane".into()))?;
    let (width, height) = (plane.width, plane.height);
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for row in plane.data.chunks(plane.stride).take(height as usize) {
        if deep {
            let max = ((1u32 << plane.bits_per_pixel) - 1) as f32;
            rgb.extend(
                row[..width as usize * 6]
                    .chunks_exact(2)
                    .map(|b| u16::from_le_bytes([b[0], b[1]]) as f32 / max),
            );
        } else {
            rgb.extend(row[..width as usize * 3].iter().map(|&b| b as f32 / 255.0));
        }
    }
    // shortcut: a file with only an nclx colour description (no ICC) is taken as sRGB; read the nclx primaries if such files show up.
    let icc = handle.color_profile_raw().map(|p| p.data);
    let rgb = to_linear_rec2020(rgb, icc.as_deref())?;
    let exif = heif_exif(&handle);
    Ok(Photo {
        width,
        height,
        rgb,
        orientation: 1,
        kind: Kind::Common,
        base_exposure: 0.0,
        exif,
        lens_calibration: false,
        lens_corrected: None,
    })
}

/// The EXIF of a HEIC/HEIF image as a TIFF stream. The item starts with a 4-byte big-endian
/// offset to the TIFF header (ISO 14496-12 / HEIF).
fn heif_exif(handle: &libheif_rs::ImageHandle) -> Option<Vec<u8>> {
    let mut id = [0; 1];
    (handle.metadata_block_ids(&mut id, b"Exif") == 1)
        .then(|| handle.metadata(id[0]).ok())
        .flatten()
        .and_then(|b| {
            b.get(4..)?
                .get(u32::from_be_bytes(b[..4].try_into().ok()?) as usize..)
                .map(<[u8]>::to_vec)
        })
}

/// When a photo was taken (EXIF DateTimeOriginal, see [`exif::capture_time`]), without developing it.
/// `None` when the file says nothing.
// shortcut: a TIFF photo's EXIF is not read (it would take the whole file), so the Library
// orders it by the file's date; read the first IFDs only if TIFF photos matter.
pub fn capture_time(path: &Path) -> Option<i64> {
    match kind_of(path)? {
        Kind::Raw => exif::stamp_seconds(
            flashraw::FlashRaw::open_path(path)
                .ok()?
                .metadata()
                .capture_time
                .as_deref()?,
        ),
        Kind::Common if is_heif(path) => {
            let ctx = libheif_rs::HeifContext::read_from_file(path.to_str()?).ok()?;
            exif::capture_time(&heif_exif(&ctx.primary_image_handle().ok()?)?)
        }
        Kind::Common => {
            use image::ImageDecoder;
            let mut decoder = image::ImageReader::open(path)
                .ok()?
                .with_guessed_format()
                .ok()?
                .into_decoder()
                .ok()?;
            exif::capture_time(&decoder.exif_metadata().ok()??)
        }
    }
}

/// True when an embedded preview has the size of the camera's frame: its longer side is at least 90% of
/// the frame's, which counts the masked margins (a few percent; our own design). Not the case for the
/// small previews many cameras embed, which would show at 100% a fraction of the photo's detail.
fn preview_is_whole(preview: (u32, u32), frame: (u32, u32)) -> bool {
    preview.0.max(preview.1) as u64 * 10 >= frame.0.max(frame.1) as u64 * 9
}

fn is_heif(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("heic") || e.eq_ignore_ascii_case("heif"))
}

/// A small picture of the photo upright, its longer side at most `edge` pixels, to show in a grid:
/// the embedded preview of a RAW file (developed, when it has none), the decoded file for the
/// rest. Not colour-managed: the thumbnail is a pointer to the photo, not a proof of it.
pub fn thumbnail(path: &Path, edge: u32) -> Option<image::RgbImage> {
    upright(path, Some(edge))
}

/// The picture of [`thumbnail`] at its own size, never reduced or enlarged: for zooming to 100%. For a
/// RAW file it is the embedded preview when that has the size of the camera's frame, and the developed
/// frame when the preview is smaller (a 100% of a small preview would not be the photo's 100%).
pub fn full_size(path: &Path) -> Option<image::RgbImage> {
    upright(path, None)
}

fn upright(path: &Path, edge: Option<u32>) -> Option<image::RgbImage> {
    use image::ImageDecoder;
    let (small, orientation) = match kind_of(path)? {
        Kind::Raw => {
            let raw = flashraw::FlashRaw::open_path(path).ok()?;
            let preview = raw
                .preview()
                .and_then(|p| raw.preview_bytes(p).ok())
                .and_then(|bytes| {
                    let mut d = image::ImageReader::new(std::io::Cursor::new(bytes))
                        .with_guessed_format()
                        .ok()?
                        .into_decoder()
                        .ok()?;
                    let tag = d.orientation().map(|o| o.to_exif()).unwrap_or(1);
                    Some((image::DynamicImage::from_decoder(d).ok()?, tag))
                });
            match preview {
                // The preview's own tag when it has one, else the RAW's. shortcut: a preview
                // already turned upright with no tag, in a RAW that says it is on its side,
                // would turn twice; compare the sizes if a camera does that.
                Some((img, tag))
                    if edge.is_some()
                        || preview_is_whole(
                            (img.width(), img.height()),
                            (raw.frame_info().width, raw.frame_info().height),
                        ) =>
                {
                    (
                        img,
                        if tag > 1 {
                            tag
                        } else {
                            raw.metadata().orientation as u8
                        },
                    )
                }
                _ => {
                    let frame = raw
                        .decode(flashraw::DecodeOptions::new(flashraw::OutputFormat::Rgba8))
                        .ok()?;
                    let img =
                        image::RgbaImage::from_raw(frame.width(), frame.height(), frame.as_u8()?.to_vec())?;
                    (image::DynamicImage::ImageRgba8(img), 1)
                }
            }
        }
        Kind::Common if is_heif(path) => return heif_thumbnail(path, edge),
        Kind::Common => {
            let mut d = image::ImageReader::open(path)
                .ok()?
                .with_guessed_format()
                .ok()?
                .into_decoder()
                .ok()?;
            let tag = d.orientation().map(|o| o.to_exif()).unwrap_or(1);
            (image::DynamicImage::from_decoder(d).ok()?, tag)
        }
    };
    let mut small = match edge {
        Some(edge) => small.thumbnail(edge, edge),
        None => small,
    };
    small.apply_orientation(
        image::metadata::Orientation::from_exif(orientation)
            .unwrap_or(image::metadata::Orientation::NoTransforms),
    );
    Some(small.into_rgb8())
}

/// libheif turns the picture upright while decoding.
fn heif_thumbnail(path: &Path, edge: Option<u32>) -> Option<image::RgbImage> {
    use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};
    let ctx = HeifContext::read_from_file(path.to_str()?).ok()?;
    let handle = ctx.primary_image_handle().ok()?;
    let img = LibHeif::new()
        .decode(&handle, ColorSpace::Rgb(RgbChroma::Rgb), None)
        .ok()?;
    let plane = img.planes().interleaved?;
    let (w, h) = (plane.width as usize, plane.height as usize);
    let mut rgb = Vec::with_capacity(w * h * 3);
    for row in plane.data.chunks(plane.stride).take(h) {
        rgb.extend_from_slice(&row[..w * 3]);
    }
    let full = image::RgbImage::from_raw(w as u32, h as u32, rgb)?;
    Some(match edge {
        Some(edge) => image::DynamicImage::ImageRgb8(full)
            .thumbnail(edge, edge)
            .into_rgb8(),
        None => full,
    })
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
    let t = src
        .create_transform_f32(Layout::Rgb, &dst, Layout::Rgb, TransformOptions::default())
        .map_err(cms)?;
    let mut out = vec![0.0; rgb.len()];
    t.transform(&rgb, &mut out).map_err(cms)?;
    Ok(out)
}

/// The sRGB decoding curve (IEC 61966-2-1), for the tests.
#[cfg(test)]
fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_is_whole_when_it_has_the_size_of_the_frame() {
        // a frame of 6288 x 4056 with its masked margins: the full-size preview and a 1620 x 1080 one
        assert!(preview_is_whole((6000, 4000), (6288, 4056)));
        assert!(!preview_is_whole((1620, 1080), (6288, 4056)));
        assert!(preview_is_whole((4000, 6000), (4056, 6288)), "turned or not");
    }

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
        assert_eq!(
            (photo.width, photo.height, photo.kind, photo.orientation),
            (3, 1, Kind::Common, 1)
        );
        // A neutral stays neutral in Rec. 2020: each row of the matrix sums to 1.
        for (i, want) in [1.0, srgb_to_linear(128.0 / 255.0), 0.0].into_iter().enumerate() {
            for c in 0..3 {
                assert!(
                    (photo.rgb[i * 3 + c] - want).abs() < 2e-3,
                    "pixel {i} channel {c}"
                );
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

    #[test]
    fn a_thumbnail_keeps_the_shape_and_fits_the_edge() {
        let p = temp("wide.png");
        image::RgbImage::from_pixel(400, 200, image::Rgb([200, 30, 30]))
            .save(&p)
            .unwrap();
        let t = thumbnail(&p, 100).unwrap();
        assert_eq!(t.dimensions(), (100, 50));
        assert!(t.get_pixel(50, 25).0[0] > 150);
        // a file that is not a photo has none; a photo without EXIF has no capture time
        assert!(thumbnail(&temp("none.txt"), 100).is_none());
        assert_eq!(capture_time(&p), None);
    }
}
