//! Writing the developed photo to a file: JPEG, PNG or TIFF, in sRGB with its profile, or in the profile
//! the person chose for the paper proof.

use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use image::{ExtendedColorType, ImageEncoder};
use revela_render::Exported;

use crate::i18n::gettext;
pub use crate::proof::Output;
use crate::proof::{Converted, Kind};
use crate::reason;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Quality 1 to 100.
    Jpeg(u8),
    Png {
        sixteen: bool,
    },
    Tiff {
        sixteen: bool,
    },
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
    let stem = photo
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "foto".into());
    format!("{stem}-revela.{}", format.extension())
}

/// The file to write a photo in before it has its name, the path of that file, and the name it will have: `wanted`, or
/// `-2`, `-3`… before the extension when a file is there already (`foto.ARW` and `foto.jpg` both give
/// `foto-revela.jpg`). Only with `replace` does a file that is there give way. While the temporary file of a name is
/// there and whoever writes it alive, no other export takes that name, in this window or in another program. One whose
/// writer is not alive goes first, unless `unseen`: there is somebody here whose lock is not seen.
///
/// The end `.part.tmp` is not to be changed back to `.tmp`: version 0.5.0 writes there without a lock, empties what it
/// finds and looks at nothing before it gives the name, so the two would name each other's halves. What it left behind
/// under that end holds no name and is not cleaned.
fn reserve(wanted: &Path, replace: bool, unseen: bool) -> std::io::Result<(std::fs::File, PathBuf, PathBuf)> {
    use std::io::ErrorKind::AlreadyExists;
    // what was to be replaced may be gone by now, and its name taken by another export
    let replace = replace && wanted.exists();
    let mut not_ours = vec![];
    for n in 1u32.. {
        if not_ours.len() == TRIES {
            break;
        }
        let mut target = wanted.to_owned();
        if n > 1 && !replace {
            let mut name = wanted.file_stem().unwrap_or_default().to_owned();
            name.push(format!("-{n}"));
            if let Some(e) = wanted.extension() {
                name.push(".");
                name.push(e);
            }
            target.set_file_name(name);
        }
        let mut tmp = target.clone().into_os_string();
        tmp.push(if n > 1 && replace {
            format!(".{n}.part.tmp")
        } else {
            ".part.tmp".into()
        });
        let tmp = PathBuf::from(tmp);
        // also under a name that is taken, or it would stay there for good
        if !unseen {
            clear_abandoned(&tmp);
        }
        if !replace && target.exists() {
            continue;
        }
        match std::fs::File::create_new(&tmp) {
            // another took it for abandoned before it was locked, and it may be gone
            Ok(file)
                if matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
                    || !is_at(&file, &tmp) =>
            {
                not_ours.push(tmp)
            }
            // the one that had this name may have ended just before
            Ok(_) if !replace && target.exists() => std::fs::remove_file(&tmp)?,
            Ok(file) => return Ok((file, tmp, target)),
            Err(e) if e.kind() == AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    // a folder that does not give the same numbers to a file open and to its name: the files, all empty, are of this call.
    // Should one be of another export, just begun, that one finds it gone and writes again
    for tmp in not_ours
        .iter()
        .filter(|tmp| tmp.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() == 0))
    {
        let _ = std::fs::remove_file(tmp);
    }
    Err(std::io::ErrorKind::ResourceBusy.into())
}

/// How many times in a row a temporary file just made may not be there any more, before the folder is given up (our own
/// design: more than the exports anybody runs at once).
const TRIES: usize = 16;
/// The same for one already written, which is a whole photo each time.
const TRIES_WRITTEN: usize = 3;

/// Takes away what an export cut in the middle left at `tmp`: nobody has it locked, as whoever writes one does.
// shortcut: a disk that has no locks keeps what was left there, and its name goes to nobody; ask the person if that is ever in the way.
fn clear_abandoned(tmp: &Path) {
    // a pipe or a link there is not ours, and opening it could wait for ever
    if !tmp.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return;
    }
    let Ok(file) = std::fs::File::options().write(true).open(tmp) else {
        return;
    };
    // the lock may be of one that has just been given its name, or taken away, with another in its place
    if file.try_lock().is_ok() && is_at(&file, tmp) {
        let _ = std::fs::remove_file(tmp);
    }
}

/// True while `path` is that very file.
fn is_at(file: &std::fs::File, path: &Path) -> bool {
    #[cfg(test)]
    if file
        .metadata()
        .is_ok_and(|m| m.len() >= tests::NUMBERS_DIFFER.get())
    {
        return false;
    }
    let of = |m: std::io::Result<std::fs::Metadata>| m.ok().map(|m| (m.dev(), m.ino()));
    of(file.metadata()).is_some_and(|f| of(path.symlink_metadata()) == Some(f))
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

/// How a batch ended: the photos written, those of them `without` a mask of theirs and which, the ones that
/// failed with the reason, and whether it was
/// cancelled before the last photo.
#[derive(Debug, Default)]
pub struct Report {
    pub exported: usize,
    pub without: Vec<(PathBuf, String)>,
    pub failed: Vec<(PathBuf, String)>,
    pub cancelled: bool,
}

/// What `work` reports of `photos`; when it cannot begin, or panics, all of them failed. Whoever waits for the end is
/// always told one.
pub fn reported(photos: &[PathBuf], work: impl FnOnce() -> Result<Report, String>) -> Report {
    let went = crate::caught(work).unwrap_or_else(|said| Err(reason::technical(said)));
    went.unwrap_or_else(|said| Report {
        failed: photos.iter().map(|p| (p.clone(), said.clone())).collect(),
        ..Default::default()
    })
}

/// Exports the photos of `batch` one by one, each as `develop` gives it (the picture, the photo's
/// EXIF, and what is said of a mask left out). A photo that fails is noted and the others go on; `cancel` is looked at before each photo and
/// before its file is written, so the files already written stay and none is left half done. `at(i)` is told when photo `i` starts.
pub fn run_batch(
    batch: &Batch,
    cancel: &std::sync::atomic::AtomicBool,
    mut develop: impl FnMut(&Path) -> Result<Out, String>,
    mut at: impl FnMut(usize),
) -> Report {
    let mut report = Report::default();
    for (i, photo) in batch.photos.iter().enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        at(i);
        // the name is chosen once the photo is developed, so a failed photo takes none
        let one = || {
            let (picture, exif, without) = develop(photo)?;
            write_unless(
                cancel,
                &batch.dir.join(suggested_name(photo, batch.format)),
                false,
                &picture,
                batch.format,
                exif.as_deref(),
                batch.keep_gps,
                batch.color.as_ref(),
            )?;
            Ok(without)
        };
        // one that panics is one more that failed
        let done = crate::caught(one).unwrap_or_else(|said| Err(reason::technical(said)));
        if done.is_err() && cancel.load(std::sync::atomic::Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        match done {
            Ok(without) => {
                report.exported += 1;
                report.without.extend(without.map(|what| (photo.clone(), what)));
            }
            Err(e) => report.failed.push((photo.clone(), e)),
        }
    }
    report
}

/// A photo developed for a file: the picture, the photo's EXIF, and, when a mask of its edits could not be
/// applied, what the person is told.
type Out = (Exported, Option<Vec<u8>>, Option<String>);

/// Why a photo was not developed, in the person's words.
#[derive(Debug)]
pub enum Failed {
    /// The card went: the photo may go out once it is there again.
    CardGone(String),
    /// The card has the photo and does not answer: nothing more comes from it.
    Stuck(String),
    Other(String),
}

/// The card, as the batch last found it.
#[derive(Debug, Clone, PartialEq)]
pub enum Card {
    /// And how many photos in a row have brought it down since one went out.
    There(u32),
    /// It went, and was waited for: those photos, this one with them, and how many times it had come back by then.
    Away(u32, usize),
    /// Nothing more is asked of it, and what is said of that.
    Stuck(String),
}

/// So many photos in a row that bring the card down are not of the photos (our own design): each has it start over twice,
/// and that is felt on the whole screen.
const FALLS: u32 = 3;

impl From<String> for Failed {
    fn from(said: String) -> Self {
        Failed::Other(said)
    }
}

impl Failed {
    pub fn said(self) -> String {
        match self {
            Failed::CardGone(said) | Failed::Stuck(said) | Failed::Other(said) => said,
        }
    }
}

/// How long a photo waits for a card that went (our own design): a driver that starts over takes a few seconds.
pub const CARD_AWAY: Duration = Duration::from_secs(30);

/// A photo of a batch as `once` develops it, and once more when the card went meanwhile and is there again. How many times it
/// has come back is what `back` says; it is waited for at most `limit`, with a `pause` between two looks. A photo under which
/// it goes twice may be what brings it down, and each time is felt by every program on the screen: it is one more that
/// failed, and the third of these in a row is the last to be asked. A card that did not come back is not waited for again
/// until it is there, and one that is stuck is not asked again at all.
pub fn once_the_card_is_back<T>(
    cancel: &std::sync::atomic::AtomicBool,
    card: &mut Card,
    limit: Duration,
    back: impl Fn() -> usize,
    mut once: impl FnMut() -> Result<T, Failed>,
    mut pause: impl FnMut(),
) -> Result<T, String> {
    if let Card::Stuck(said) = card {
        return Err(said.clone());
    }
    if let Card::Away(falls, then) = *card
        && back() != then
    {
        *card = Card::There(falls);
    }
    let mut first = true;
    loop {
        let before = back();
        let went = once();
        match &went {
            Ok(_) => *card = Card::There(0),
            Err(Failed::Stuck(said)) => *card = Card::Stuck(said.clone()),
            Err(Failed::CardGone(said)) => {
                // one that is away was waited for already
                if let Card::There(falls) = *card {
                    let waited = std::mem::replace(&mut first, false);
                    if waited {
                        let since = std::time::Instant::now();
                        let cancelled = || cancel.load(std::sync::atomic::Ordering::Relaxed);
                        while back() == before && since.elapsed() < limit && !cancelled() {
                            pause();
                        }
                        if back() != before && !cancelled() {
                            continue;
                        }
                    }
                    *card = match falls + 1 {
                        FALLS.. => Card::Stuck(said.clone()),
                        falls if waited => Card::Away(falls, before),
                        falls => Card::There(falls),
                    };
                }
            }
            // of the photo itself
            Err(Failed::Other(_)) => {}
        }
        return went.map_err(Failed::said);
    }
}

/// How long a photo may take on the card before it is taken for stuck (our own design): drawn by a processor of two threads,
/// a full photo with heavy edits took 16 s here.
pub const CARD_LIMIT: Duration = Duration::from_secs(600);

/// The picture the card was asked for. Nobody waits for one no longer wanted, nor for a card that does not answer in
/// `limit`: with the window closed, the program would never end.
pub fn answer(
    asked: &Receiver<Result<Exported, revela_render::Error>>,
    cancel: &std::sync::atomic::AtomicBool,
    limit: Duration,
) -> Result<Exported, Failed> {
    let since = std::time::Instant::now();
    let came = loop {
        match asked.recv_timeout(Duration::from_millis(100)) {
            Ok(came) => break came,
            Err(RecvTimeoutError::Disconnected) => return Err(reason::technical("the card stopped").into()),
            Err(RecvTimeoutError::Timeout) if cancel.load(std::sync::atomic::Ordering::Relaxed) => {
                return Err(gettext("Exportação cancelada").into());
            }
            Err(RecvTimeoutError::Timeout) if since.elapsed() >= limit => {
                let e = revela_render::Error::Gpu("the card did not answer".into());
                return Err(Failed::Stuck(crate::card_failed(&e)));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    };
    came.map_err(|e| {
        let said = crate::card_failed(&e);
        match e {
            revela_render::Error::Lost => Failed::CardGone(said),
            _ => Failed::Other(said),
        }
    })
}

/// Develops one photo of a batch on `worker`, with the edits saved for it (none: as it is).
pub fn develop(
    worker: &revela_render::Worker,
    data: &Path,
    long_edge: Option<u32>,
    cancel: &std::sync::atomic::AtomicBool,
    path: &Path,
) -> Result<Out, Failed> {
    let file = revela_ajustes::EditsFile::new(path, data);
    let edits = file
        .load()
        .map_err(|e| reason::of_the_edits(&e))?
        .unwrap_or_default();
    // the camera's lens correction is part of how the file is opened
    let photo = crate::read_photo(path, edits.lens.camera).map_err(|e| reason::of_a_photo(&e))?;
    let scene = photo.kind == revela_abrir::Kind::Raw;
    // a mask whose map cannot be had does nothing here, as in the window, and it is told
    let moved = photo.points_moved();
    let maps = crate::found::maps_for(
        &crate::found::maps_of(&file, &edits, photo.upright(), moved),
        &edits,
        moved,
    );
    let without = crate::found::left_out(&edits, &maps, moved);
    worker.set_photo(
        photo.width,
        photo.height,
        photo.orientation,
        photo.base_exposure,
        scene,
        photo.rgb,
    );
    worker.set_maps(maps);
    let picture = answer(&worker.export(edits, long_edge), cancel, CARD_LIMIT)?;
    Ok((picture, photo.exif, without))
}

/// Encodes and writes the file whole (a temporary file of its own, then renamed), so a failure leaves no half-written
/// photo; gives the name it has, which is another when a file is at `path` and `replace` is not set (see [`reserve`]).
/// `exif` is the source photo's EXIF block; it goes out rewritten (see `revela_abrir::exif`),
/// with the GPS only when `keep_gps`. A block that cannot be rewritten is left out.
// shortcut: the TIFF encoder of the image crate takes no EXIF, so a TIFF export has none; write the tag in the TIFF ourselves when people ask for it.
/// `color`: the profile to convert the colours to and to write in the file (`None`: sRGB). A CMYK
/// profile goes in a TIFF only.
/// Nothing is written once `cancel` is set.
#[allow(clippy::too_many_arguments)] // what is written, where and how, each used once
pub fn write_unless(
    cancel: &std::sync::atomic::AtomicBool,
    path: &Path,
    replace: bool,
    picture: &Exported,
    format: Format,
    exif: Option<&[u8]>,
    keep_gps: bool,
    color: Option<&Output>,
) -> Result<PathBuf, String> {
    let (w, h) = (picture.width, picture.height);
    if color.is_some_and(|c| c.profile.kind == Kind::Cmyk) && !matches!(format, Format::Tiff { .. }) {
        return Err(cmyk_needs_tiff());
    }
    let mut rgb16: Vec<u16> = picture
        .pixels
        .chunks_exact(4)
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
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
        None => moxcms::ColorProfile::new_srgb()
            .encode()
            .map_err(reason::technical)?,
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
    r.map_err(reason::technical)?;

    // as in `reserve`: with the very bytes of this photo in it, it is of this call
    let clear = |lost: &[PathBuf]| {
        for tmp in lost.iter().filter(|tmp| {
            tmp.symlink_metadata().is_ok_and(|m| m.is_file()) && std::fs::read(tmp).is_ok_and(|b| b == out)
        }) {
            let _ = std::fs::remove_file(tmp);
        }
    };
    let mut lost = vec![];
    loop {
        // before a name is taken, or its temporary file would stay
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            clear(&lost);
            return Err(gettext("Exportação cancelada"));
        }
        let (mut f, tmp, target) =
            reserve(path, replace, !lost.is_empty()).map_err(|e| reason::of_the_system(&e))?;
        let mut taken = false;
        let result = f.write_all(&out).and_then(|()| f.sync_all()).and_then(|()| {
            #[cfg(test)]
            tests::BEFORE_THE_NAME.with_borrow_mut(|f| f.take().map_or((), |f| f()));
            // another program may have put a file of this name there meanwhile
            taken = target.exists() && !(replace && target == path);
            // or, where no lock of ours is seen, one of its own in the place of the temporary file
            let ours = is_at(&f, &tmp);
            if !ours {
                lost.push(tmp.clone());
                if lost.len() == TRIES_WRITTEN {
                    clear(&lost);
                    taken = false;
                    return Err(std::io::ErrorKind::ResourceBusy.into());
                }
            }
            taken |= !ours;
            if taken {
                Ok(())
            } else {
                std::fs::rename(&tmp, &target)
            }
        });
        if (result.is_err() || taken) && is_at(&f, &tmp) {
            let _ = std::fs::remove_file(&tmp);
        }
        if !taken {
            return result.map(|()| target).map_err(|e| reason::of_the_system(&e));
        }
    }
}

#[cfg(test)]
pub fn write(
    path: &Path,
    replace: bool,
    picture: &Exported,
    format: Format,
    exif: Option<&[u8]>,
    keep_gps: bool,
    color: Option<&Output>,
) -> Result<PathBuf, String> {
    write_unless(
        &Default::default(),
        path,
        replace,
        picture,
        format,
        exif,
        keep_gps,
        color,
    )
}

/// Why a CMYK profile cannot go to a JPEG or a PNG.
fn cmyk_needs_tiff() -> String {
    gettext(
        "Um perfil CMYK só pode ser gravado em TIFF: JPEG e PNG não guardam as quatro tintas. Escolha TIFF ou o perfil sRGB.",
    )
}

/// A baseline TIFF of four-ink pixels (`cmyk`, four values a pixel, 0 for no ink; 16 bits, or 8 when not
/// `sixteen`) with the profile `icc` in it. Written by hand: the TIFF encoder of the image crate has no
/// four-ink pictures. One strip, no compression, little-endian.
// shortcut: no EXIF and a picture under 4 GB (classic TIFF's offsets are 32 bits), add them with BigTIFF if people ask.
fn cmyk_tiff(w: u32, h: u32, cmyk: &[u16], sixteen: bool, icc: &[u8]) -> Result<Vec<u8>, String> {
    let bytes = if sixteen { 2 } else { 1 };
    let data = cmyk.len() as u64 * bytes;
    if data + icc.len() as u64 + 1024 > u32::MAX as u64 {
        return Err(gettext(
            "A foto é grande demais para um TIFF CMYK. Exporte num tamanho menor.",
        ));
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

    thread_local! {
        /// Run once, with the next photo of this thread written and not yet given its name.
        pub static BEFORE_THE_NAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
        /// A folder that gives a file of this length or more one number when it is open and another by its name.
        pub static NUMBERS_DIFFER: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
    }

    /// The file of an export that is at it for as long as this is kept, and is abandoned after.
    fn writing(tmp: &Path) -> std::fs::File {
        let f = std::fs::File::create_new(tmp).unwrap();
        f.try_lock().unwrap();
        (&f).write_all(b"half").unwrap();
        f
    }

    #[test]
    fn a_file_that_is_there_or_being_written_keeps_its_name() {
        let d = tempfile::tempdir().unwrap();
        let at = |n: &str| d.path().join(n);
        let out = |name: &str, replace| {
            write(
                &at(name),
                replace,
                &picture(),
                Format::Png { sixteen: false },
                None,
                false,
                None,
            )
            .unwrap()
        };
        std::fs::write(at("a.png"), b"old").unwrap();
        // another export is writing this one now
        let two = writing(&at("a-2.png.part.tmp"));
        assert_eq!(
            [
                out("a.png", false),
                out("a.png", false),
                out("b", false),
                out("b", false)
            ],
            ["a-3.png", "a-4.png", "b", "b-2"].map(at)
        );
        assert_eq!(
            (
                std::fs::read(at("a.png")).unwrap(),
                std::fs::read(at("a-2.png.part.tmp")).unwrap()
            ),
            (b"old".to_vec(), b"half".to_vec())
        );
        // the person said it may be replaced; so did another export, which is at it
        let one = writing(&at("a.png.part.tmp"));
        assert_eq!(out("a.png", true), at("a.png"));
        assert!(image::open(at("a.png")).is_ok() && std::fs::read(at("a.png.part.tmp")).unwrap() == b"half");
        // it is gone meanwhile, and another export is writing one of the name
        std::fs::remove_file(at("a.png")).unwrap();
        assert_eq!(out("a.png", true), at("a-5.png"));
        // however old they look, by a clock that is wrong
        for n in ["a.png.part.tmp", "a-2.png.part.tmp"] {
            std::fs::File::options()
                .write(true)
                .open(at(n))
                .unwrap()
                .set_modified(std::time::SystemTime::UNIX_EPOCH)
                .unwrap();
        }
        assert_eq!(out("a.png", false), at("a-6.png"));
        // whoever was writing them is gone, and just now
        drop((one, two));
        for n in ["a.png.part.tmp", "a-2.png.part.tmp"] {
            std::fs::File::options()
                .write(true)
                .open(at(n))
                .unwrap()
                .set_modified(std::time::SystemTime::now())
                .unwrap();
        }
        assert_eq!(
            [out("a.png", false), out("a.png", false)],
            ["a.png", "a-2.png"].map(at)
        );
        assert!(files_in(d.path()).iter().all(|n| !n.ends_with(".tmp")));
        // one left where the name is taken goes too
        std::fs::write(at("a.png.part.tmp"), b"half").unwrap();
        assert_eq!(out("a.png", false), at("a-7.png"));
        assert!(!at("a.png.part.tmp").exists());
        // what is not a file is not opened, nor waited for
        let pipe = at("p.png.part.tmp");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(out("p.png", false), at("p-2.png"));
        assert!(pipe.symlink_metadata().is_ok());
    }

    /// Another program puts a file of that name there while the photo is written.
    #[test]
    fn a_file_that_comes_while_the_photo_is_written_stays() {
        let d = tempfile::tempdir().unwrap();
        let (path, other) = (d.path().join("a.png"), d.path().join("b.png"));
        let out = |path: &Path, replace| {
            write(
                path,
                replace,
                &picture(),
                Format::Png { sixteen: false },
                None,
                false,
                None,
            )
            .unwrap()
        };
        let comes = |path: &Path| {
            let path = path.to_owned();
            BEFORE_THE_NAME.set(Some(Box::new(move || std::fs::write(path, b"theirs").unwrap())));
        };
        comes(&path);
        let went = out(&path, false);
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");
        assert!(went == d.path().join("a-2.png") && image::open(&went).is_ok());
        // the person said that this one may be replaced
        std::fs::write(&other, b"old").unwrap();
        comes(&other);
        assert_eq!(out(&other, true), other);
        assert!(image::open(&other).is_ok());
        // cancelled before the other name is taken: nothing of this photo stays, not even a temporary file
        let there = files_in(d.path());
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (c, path) = (cancel.clone(), d.path().join("c.png"));
        BEFORE_THE_NAME.set(Some(Box::new({
            let path = path.clone();
            move || {
                c.store(true, std::sync::atomic::Ordering::Relaxed);
                std::fs::write(path, b"theirs").unwrap()
            }
        })));
        assert!(
            write_unless(
                &cancel,
                &path,
                false,
                &picture(),
                Format::Png { sixteen: false },
                None,
                false,
                None
            )
            .is_err()
        );
        assert!(
            write_unless(
                &cancel,
                &d.path().join("d.png"),
                false,
                &picture(),
                Format::Png { sixteen: false },
                None,
                false,
                None
            )
            .is_err()
        );
        assert_eq!(
            files_in(d.path()).len(),
            there.len() + 1,
            "{:?}",
            files_in(d.path())
        );
        assert_eq!(files_in(d.path()), ["a-2.png", "a.png", "b.png", "c.png"]);
    }

    /// One that locks nothing, or in another computer where the lock is not seen, takes the temporary file for its own.
    #[test]
    fn a_temporary_file_that_another_put_in_the_place_of_ours_is_neither_named_nor_deleted() {
        let d = tempfile::tempdir().unwrap();
        let at = |name: &str| d.path().join(name);
        let out = |name: &str, replace| {
            write(
                &at(name),
                replace,
                &picture(),
                Format::Png { sixteen: false },
                None,
                false,
                None,
            )
            .unwrap()
        };
        let comes = |name: &str| {
            let tmp = at(name);
            BEFORE_THE_NAME.set(Some(Box::new(move || {
                std::fs::remove_file(&tmp).unwrap();
                std::fs::write(&tmp, b"theirs, half").unwrap();
            })));
        };
        comes("a.png.part.tmp");
        let went = out("a.png", false);
        assert!(!at("a.png").exists(), "half a photo of another under the name");
        assert!(went == at("a-2.png") && image::open(&went).is_ok());
        assert_eq!(std::fs::read(at("a.png.part.tmp")).unwrap(), b"theirs, half");
        std::fs::write(at("b.png"), b"old").unwrap();
        comes("b.png.part.tmp");
        assert_eq!(out("b.png", true), at("b.png"));
        assert!(image::open(at("b.png")).is_ok());
        assert_eq!(std::fs::read(at("b.png.part.tmp")).unwrap(), b"theirs, half");
        // only taken away
        let tmp = at("c.png.part.tmp");
        BEFORE_THE_NAME.set(Some(Box::new(move || std::fs::remove_file(tmp).unwrap())));
        assert_eq!(out("c.png", false), at("c.png"));
        assert!(image::open(at("c.png")).is_ok());
        assert_eq!(
            files_in(d.path()),
            ["a-2.png", "a.png.part.tmp", "b.png", "b.png.part.tmp", "c.png"]
        );
    }

    #[test]
    fn a_folder_where_no_file_is_the_one_just_made_is_given_up() {
        let d = tempfile::tempdir().unwrap();
        let out = |replace| {
            write(
                &d.path().join("a.png"),
                replace,
                &picture(),
                Format::Png { sixteen: false },
                None,
                false,
                None,
            )
        };
        std::fs::write(d.path().join("a.png"), b"old").unwrap();
        // from the start, or once something is written
        for (replace, from) in [(false, 0), (true, 0), (false, 1), (true, 1)] {
            NUMBERS_DIFFER.set(from);
            assert_eq!(
                out(replace).unwrap_err(),
                "Outra exportação está gravando neste mesmo lugar. Tente de novo em instantes."
            );
            assert_eq!(files_in(d.path()), ["a.png"], "nothing is left behind");
            NUMBERS_DIFFER.set(u64::MAX);
        }
        assert_eq!(std::fs::read(d.path().join("a.png")).unwrap(), b"old");
    }

    /// The version published before this one: it calls its temporary file by the name and `.tmp`, empties what is there, locks
    /// nothing and looks at nothing before it gives the name.
    #[test]
    fn an_export_of_the_published_version_and_ours_do_not_touch_each_others_temporary_files() {
        for replace in [false, true] {
            for before in [true, false] {
                let d = tempfile::tempdir().unwrap();
                let (path, tmp) = (d.path().join("a.png"), d.path().join("a.png.tmp"));
                if replace {
                    std::fs::write(&path, b"old").unwrap();
                }
                let t = tmp.clone();
                let begins = move || {
                    std::fs::File::create(t)
                        .unwrap()
                        .write_all(b"theirs, half")
                        .unwrap()
                };
                if before {
                    begins()
                } else {
                    BEFORE_THE_NAME.set(Some(Box::new(begins)))
                }
                let went = write(
                    &path,
                    replace,
                    &picture(),
                    Format::Png { sixteen: false },
                    None,
                    false,
                    None,
                )
                .unwrap();
                let whole = std::fs::read(&path).is_ok_and(|b| image::load_from_memory(&b).is_ok());
                let said = format!("replace: {replace}, theirs first: {before}");
                assert!(went == path && whole, "{said}: ours is whole");
                assert_eq!(
                    std::fs::read(&tmp).ok().as_deref(),
                    Some(b"theirs, half".as_slice()),
                    "{said}: theirs is left alone"
                );
                assert_eq!(files_in(d.path()), ["a.png", "a.png.tmp"], "{said}");
            }
        }
    }

    fn picture() -> Exported {
        // 2 × 1: mid grey and a pure red, 16 bits.
        Exported {
            width: 2,
            height: 1,
            pixels: vec![32896, 32896, 32896, 65535, 65535, 0, 0, 65535],
        }
    }

    #[test]
    fn a_link_left_at_the_temporary_name_is_not_written_through() {
        let d = tempfile::tempdir().unwrap();
        let other = d.path().join("other");
        std::fs::write(&other, "not ours").unwrap();
        std::os::unix::fs::symlink(&other, d.path().join("x.png.part.tmp")).unwrap();
        let photo = write(
            &d.path().join("x.png"),
            false,
            &picture(),
            Format::Png { sixteen: false },
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"not ours");
        assert!(!photo.symlink_metadata().unwrap().is_symlink() && image::open(&photo).is_ok());
        // the index and the pictures of the Library
        std::os::unix::fs::symlink(&other, d.path().join(".i.txt.tmp")).unwrap();
        crate::library::write_whole(&d.path().join("i.txt"), b"index").unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"not ours");
        assert_eq!(std::fs::read(d.path().join("i.txt")).unwrap(), b"index");
    }

    #[test]
    fn each_format_writes_a_file_that_reads_back() {
        let d = tempfile::tempdir().unwrap();
        for f in [
            Format::Jpeg(95),
            Format::Png { sixteen: true },
            Format::Png { sixteen: false },
            Format::Tiff { sixteen: true },
            Format::Tiff { sixteen: false },
        ] {
            let p = d.path().join(format!("x-{f:?}.{}", f.extension()));
            write(&p, false, &picture(), f, None, false, None).unwrap();
            let back = image::open(&p).unwrap().into_rgb16();
            assert_eq!(back.dimensions(), (2, 1), "{f:?}");
            let red = back.get_pixel(1, 0);
            assert!(red[0] > 60000 && red[1] < 3000, "{f:?}: {red:?}");
            if f == (Format::Png { sixteen: true }) {
                assert_eq!(back.get_pixel(0, 0)[0], 32896, "16 bits kept exactly");
            }
        }
        assert!(
            std::fs::read_dir(d.path()).unwrap().all(|e| !e
                .unwrap()
                .path()
                .to_string_lossy()
                .ends_with(".tmp"))
        );
    }

    fn paper() -> Output {
        Output {
            profile: crate::proof::tests::loaded(),
            intent: crate::proof::Intent::Relative,
        }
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
        image::ImageReader::open(path)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .into_decoder()
            .unwrap()
            .icc_profile()
            .unwrap()
    }

    #[test]
    fn an_rgb_profile_is_written_into_each_format_and_the_colours_go_through_it() {
        let d = tempfile::tempdir().unwrap();
        let out = paper();
        for f in [
            Format::Jpeg(95),
            Format::Png { sixteen: true },
            Format::Png { sixteen: false },
            Format::Tiff { sixteen: true },
            Format::Tiff { sixteen: false },
        ] {
            let (plain, proofed) = (
                d.path().join(format!("a-{f:?}.{}", f.extension())),
                d.path().join(format!("b-{f:?}.{}", f.extension())),
            );
            write(&plain, false, &picture(), f, None, false, None).unwrap();
            write(&proofed, false, &picture(), f, None, false, Some(&out)).unwrap();
            assert_eq!(
                profile_of(&proofed).as_deref(),
                Some(&out.profile.bytes[..]),
                "{f:?}: the file carries the chosen profile"
            );
            assert_ne!(
                profile_of(&plain).as_deref(),
                Some(&out.profile.bytes[..]),
                "{f:?}: sRGB stays the default"
            );
            let (a, b) = (
                image::open(&plain).unwrap().into_rgb16(),
                image::open(&proofed).unwrap().into_rgb16(),
            );
            // the mid grey (0.5 in sRGB) is a little lighter in the gamma 2.2 of the printer's profile, and the red is its own
            assert_ne!(a.get_pixel(0, 0), b.get_pixel(0, 0), "{f:?}: the numbers changed");
        }
    }

    #[test]
    fn a_cmyk_profile_refuses_jpeg_and_png_with_a_sentence() {
        let d = tempfile::tempdir().unwrap();
        let link = lcms2::Profile::ink_limiting(lcms2::ColorSpaceSignature::CmykData, 300.0)
            .unwrap()
            .icc()
            .unwrap();
        let out = Output {
            profile: crate::proof::Loaded {
                bytes: link,
                name: "tintas".into(),
                kind: Kind::Cmyk,
            },
            intent: crate::proof::Intent::Relative,
        };
        for f in [
            Format::Jpeg(90),
            Format::Png { sixteen: true },
            Format::Png { sixteen: false },
        ] {
            let p = d.path().join(format!("c.{}", f.extension()));
            let e = write(&p, false, &picture(), f, None, false, Some(&out)).unwrap_err();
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
        (0..u16_at(at) as usize)
            .map(|i| at + 2 + i * 12)
            .map(|e| (u16_at(e), (u16_at(e + 2), u32_at(e + 4), u32_at(e + 8))))
            .collect()
    }

    #[test]
    fn the_cmyk_tiff_has_four_channels_the_profile_and_the_inks_as_given() {
        let icc = crate::proof::tests::paper_profile();
        let cmyk = [0u16, 65535, 32896, 257, 1, 2, 3, 4];
        for sixteen in [false, true] {
            let t = cmyk_tiff(2, 1, &cmyk, sixteen, &icc).unwrap();
            let tags = tiff_tags(&t);
            assert_eq!(
                (tags[&277].2, tags[&262].2, tags[&256].2, tags[&257].2),
                (4, 5, 2, 1),
                "four samples, separated, 2 x 1"
            );
            let (_, n, at) = tags[&34675];
            assert_eq!(
                &t[at as usize..(at + n) as usize],
                &icc[..],
                "the profile is in the file"
            );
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
        let out = Output {
            profile,
            intent: crate::proof::Intent::Relative,
        };
        let d = tempfile::tempdir().unwrap();
        for sixteen in [false, true] {
            let p = d.path().join(format!("cmyk-{sixteen}.tif"));
            write(
                &p,
                false,
                &picture(),
                Format::Tiff { sixteen },
                None,
                false,
                Some(&out),
            )
            .unwrap();
            let t = std::fs::read(&p).unwrap();
            let tags = tiff_tags(&t);
            assert_eq!((tags[&277].2, tags[&262].2), (4, 5));
            let (_, n, at) = tags[&34675];
            assert_eq!(&t[at as usize..(at + n) as usize], &out.profile.bytes[..]);
            // the red's pixel has ink: yellow and magenta high, cyan low (8 bits, or the high byte of 16)
            let data = &t[tags[&273].2 as usize..];
            let px = if sixteen { 8 } else { 4 };
            let red: Vec<u16> = if sixteen {
                data[px..px * 2]
                    .chunks(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect()
            } else {
                data[px..px * 2].iter().map(|&v| v as u16 * 257).collect()
            };
            assert!(
                red[1] > 40000 && red[2] > 40000 && red[0] < 20000,
                "red is magenta and yellow: {red:?}"
            );
            let back = image::open(&p).unwrap();
            assert_eq!((back.width(), back.height()), (2, 1));
            println!(
                "PROOF CMYK TIFF {} bits: four channels, the profile ({} bytes) inside, the red is {red:?}",
                if sixteen { 16 } else { 8 },
                n
            );
        }
    }

    #[test]
    fn jpeg_and_png_carry_the_rewritten_exif() {
        use image::ImageDecoder;
        // Little-endian TIFF: IFD0 with Orientation 6 and a GPS pointer to an IFD with one entry.
        let mut x = b"II*\0\x08\0\0\0".to_vec();
        x.extend([
            2, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0x25, 0x88, 4, 0, 1, 0, 0, 0, 0x26, 0, 0, 0, 0, 0,
            0, 0,
        ]);
        x.extend([1, 0, 1, 0, 2, 0, 2, 0, 0, 0, b'N', 0, 0, 0, 0, 0, 0, 0]);
        let d = tempfile::tempdir().unwrap();
        for (f, keep) in [
            (Format::Jpeg(90), false),
            (Format::Jpeg(90), true),
            (Format::Png { sixteen: false }, false),
            (Format::Png { sixteen: true }, true),
        ] {
            let p = d.path().join(format!("e-{f:?}-{keep}.{}", f.extension()));
            write(&p, false, &picture(), f, Some(&x), keep, None).unwrap();
            let mut dec = image::ImageReader::open(&p)
                .unwrap()
                .with_guessed_format()
                .unwrap()
                .into_decoder()
                .unwrap();
            let block = dec.exif_metadata().unwrap().expect("EXIF written");
            assert_eq!(dec.orientation().unwrap().to_exif(), 1, "{f:?}");
            assert!(block.windows(6).any(|w| w == b"Revela"));
            let has_gps = revela_abrir::exif::rewrite(&block, 2, 1, true)
                .is_some_and(|b| b.windows(2).any(|w| w == [0x25, 0x88]));
            assert_eq!(has_gps, keep, "{f:?}");
        }
        // A broken block exports without EXIF.
        let p = d.path().join("broken.jpg");
        write(
            &p,
            false,
            &picture(),
            Format::Jpeg(90),
            Some(b"nonsense"),
            true,
            None,
        )
        .unwrap();
        let mut dec = image::ImageReader::open(&p)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .into_decoder()
            .unwrap();
        assert!(dec.exif_metadata().unwrap().is_none());
    }

    /// A small photo as the batch's stand-in for the GPU: the file read back as the picture.
    fn read_back(path: &Path) -> Result<Out, String> {
        let img = image::open(path).map_err(|e| e.to_string())?.into_rgba16();
        Ok((
            Exported {
                width: img.width(),
                height: img.height(),
                pixels: img.into_raw(),
            },
            None,
            None,
        ))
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
            image::RgbImage::from_pixel(8, 6, image::Rgb([200, 90, 30]))
                .save(p)
                .unwrap();
        }
        photos
    }

    fn batch(root: &Path, photos: Vec<PathBuf>) -> Batch {
        std::fs::create_dir_all(root.join("out")).unwrap();
        Batch {
            photos,
            dir: root.join("out"),
            format: Format::Jpeg(90),
            keep_gps: false,
            color: None,
        }
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_hundred_photos_leave_a_hundred_files_and_keep_what_was_there() {
        let d = tempfile::tempdir().unwrap();
        let b = batch(d.path(), hundred(d.path()));
        std::fs::write(b.dir.join("a-revela.jpg"), b"mine").unwrap();
        let mut seen = vec![];
        let r = run_batch(&b, &std::sync::atomic::AtomicBool::new(false), read_back, |i| {
            seen.push(i)
        });
        assert_eq!((r.exported, r.failed.len(), r.cancelled), (100, 0, false));
        assert_eq!(seen, (0..100).collect::<Vec<_>>());
        let names = files_in(&b.dir);
        assert_eq!(names.len(), 101, "100 photos and the file that was there");
        assert_eq!(std::fs::read(b.dir.join("a-revela.jpg")).unwrap(), b"mine");
        assert!(
            names.contains(&"a-revela-2.jpg".into()) && names.contains(&"a-revela-3.jpg".into()),
            "{names:?}"
        );
        assert!(names.iter().all(|n| !n.ends_with(".tmp")));
    }

    #[test]
    fn exports_at_once_to_one_folder_lose_no_photo_and_show_none_half_written() {
        let d = tempfile::tempdir().unwrap();
        let b = batch(d.path(), hundred(d.path()));
        std::fs::write(b.dir.join("a-revela.jpg"), b"mine").unwrap();
        let (ended, start) = (
            std::sync::atomic::AtomicBool::new(false),
            std::sync::Barrier::new(3),
        );
        let half = std::thread::scope(|s| {
            let look = s.spawn(|| {
                let mut half = std::collections::BTreeSet::new();
                while !ended.load(std::sync::atomic::Ordering::Relaxed) {
                    half.extend(files_in(&b.dir).into_iter().filter(|n| {
                        n != "a-revela.jpg" && !n.ends_with(".tmp") && image::open(b.dir.join(n)).is_err()
                    }));
                }
                half
            });
            let exports = [(); 3].map(|()| {
                s.spawn(|| {
                    start.wait();
                    run_batch(&b, &std::sync::atomic::AtomicBool::new(false), read_back, |_| {})
                })
            });
            let said = exports.map(|e| e.join().unwrap());
            ended.store(true, std::sync::atomic::Ordering::Relaxed);
            for r in said {
                assert_eq!((r.exported, r.failed), (100, vec![]));
            }
            look.join().unwrap()
        });
        assert!(half.is_empty(), "half written for a moment: {half:?}");
        assert_eq!(
            files_in(&b.dir).len(),
            301,
            "every photo of the three, and the file that was there"
        );
        assert_eq!(std::fs::read(b.dir.join("a-revela.jpg")).unwrap(), b"mine");
        assert!(files_in(&b.dir).iter().all(|n| !n.ends_with(".tmp")));
    }

    #[test]
    fn a_photo_out_without_a_mask_of_its_own_counts_as_exported_and_is_in_the_list() {
        let d = tempfile::tempdir().unwrap();
        let b = batch(d.path(), hundred(d.path()).into_iter().take(3).collect());
        let r = run_batch(
            &b,
            &std::sync::atomic::AtomicBool::new(false),
            |p| {
                read_back(p)
                    .map(|(picture, exif, _)| (picture, exif, (p == b.photos[1]).then(|| "Céu".into())))
            },
            |_| {},
        );
        assert_eq!(
            (r.exported, r.failed.len(), r.without),
            (3, 0, vec![(b.photos[1].clone(), "Céu".into())])
        );
    }

    /// Whoever waits for a card that does not answer goes on: at once when the export is cancelled, and after a time in any
    /// case. The photos after that one are not asked of it.
    #[test]
    fn a_card_that_does_not_answer_holds_no_export() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        let wait = |cancelled: bool, limit: Duration| {
            let (end, ended) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let (_card, asked) = std::sync::mpsc::channel();
                let _ = end.send(answer(&asked, &AtomicBool::new(cancelled), limit).map(|_| ()));
            });
            ended
                .recv_timeout(Duration::from_secs(20))
                .expect("nobody waits for ever")
        };
        assert!(matches!(wait(true, CARD_LIMIT), Err(Failed::Other(_))));
        assert!(matches!(
            wait(false, Duration::from_millis(50)),
            Err(Failed::Stuck(_))
        ));

        let d = tempfile::tempdir().unwrap();
        let b = batch(d.path(), hundred(d.path()).into_iter().take(4).collect());
        let (go, mut card, mut asked) = (AtomicBool::new(false), Card::There(0), 0);
        let r = run_batch(
            &b,
            &go,
            |p| {
                once_the_card_is_back(
                    &go,
                    &mut card,
                    CARD_AWAY,
                    || 0,
                    || {
                        asked += 1;
                        if asked == 2 {
                            return Err(Failed::Stuck("no answer".into()));
                        }
                        read_back(p).map_err(Failed::Other)
                    },
                    || go.store(true, Relaxed),
                )
            },
            |_| {},
        );
        assert_eq!((r.exported, r.failed.len(), r.cancelled, asked), (1, 3, false, 2));
        assert!(r.failed.iter().all(|(_, why)| why == "no answer"));
    }

    /// A folder that does not answer holds the export that is for it, and no other.
    #[test]
    fn a_folder_that_does_not_answer_holds_no_other_export() {
        let d = tempfile::tempdir().unwrap();
        let (slow, quick) = (batch(&d.path().join("slow"), vec![]), batch(d.path(), vec![]));
        let picture = read_back(&hundred(d.path())[0]).unwrap().0;
        let one = |dir: &Path| {
            write(
                &dir.join("one.jpg"),
                false,
                &picture,
                Format::Jpeg(90),
                None,
                false,
                None,
            )
            .unwrap()
        };
        let ((there, began), (go, held)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
        std::thread::scope(|s| {
            let stuck = s.spawn(|| {
                BEFORE_THE_NAME.replace(Some(Box::new(move || {
                    there.send(()).unwrap();
                    let _ = held.recv();
                })));
                one(&slow.dir)
            });
            began.recv().unwrap();
            let (end, ended) = std::sync::mpsc::channel();
            let (one, quick_dir) = (&one, &quick.dir);
            s.spawn(move || end.send(one(quick_dir)));
            let went = ended.recv_timeout(Duration::from_secs(20));
            assert!(!slow.dir.join("one.jpg").exists());
            drop(go);
            assert_eq!(went.expect("it did not wait"), quick.dir.join("one.jpg"));
            assert!(stuck.join().unwrap().exists());
        });
    }

    /// A photo whose work panics is one more that failed, and the end is told; so it is when the work never began.
    #[test]
    fn a_batch_that_panics_still_ends() {
        let d = tempfile::tempdir().unwrap();
        let b = batch(d.path(), hundred(d.path()).into_iter().take(3).collect());
        let go = std::sync::atomic::AtomicBool::new(false);
        let r = reported(&b.photos, || {
            Ok(run_batch(
                &b,
                &go,
                |p| {
                    if p == b.photos[1] {
                        std::panic::resume_unwind(Box::new("it broke"));
                    }
                    read_back(p)
                },
                |_| {},
            ))
        });
        assert_eq!((r.exported, r.cancelled), (2, false));
        assert_eq!(r.failed, [(b.photos[1].clone(), reason::technical("it broke"))]);
        assert_eq!(files_in(&b.dir).len(), 2);

        let r = reported(&b.photos, || std::panic::resume_unwind(Box::new("it broke")));
        assert_eq!((r.exported, r.failed.len(), r.cancelled), (0, 3, false));
    }

    /// A pretend card, and what a batch of six photos on it comes to: how many went out and failed, whether it was cancelled,
    /// how many times the card came back, how many times a photo was asked for, and how many times it was looked for.
    struct Pretend {
        /// Photos under which it goes, each time.
        brings_down: &'static [usize],
        /// Photos that do not open.
        unreadable: &'static [usize],
        /// It goes once, as this photo is drawn.
        goes_at: Option<usize>,
        /// It is there again after so many looks.
        away: usize,
        cancel_at: Option<usize>,
    }

    fn six(p: Pretend) -> (usize, usize, bool, usize, usize, usize) {
        some(6, p)
    }

    fn some(photos: usize, p: Pretend) -> (usize, usize, bool, usize, usize, usize) {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        let d = tempfile::tempdir().unwrap();
        let b = batch(d.path(), hundred(d.path()).into_iter().take(photos).collect());
        let zero = || std::cell::Cell::new(0usize);
        let (cancel, mut card) = (AtomicBool::new(false), Card::There(0));
        let (back, asked, looks, left, gone) = (zero(), zero(), zero(), zero(), std::cell::Cell::new(false));
        let went = std::cell::Cell::new(false);
        let r = run_batch(
            &b,
            &cancel,
            |photo| {
                let at = b.photos.iter().position(|q| q == photo).unwrap();
                once_the_card_is_back(
                    &cancel,
                    &mut card,
                    Duration::from_millis(200),
                    || back.get(),
                    || {
                        asked.set(asked.get() + 1);
                        if p.unreadable.contains(&at) {
                            return Err(Failed::Other("not a photo".into()));
                        }
                        let falls = p.goes_at == Some(at) && !went.replace(true);
                        if falls || p.brings_down.contains(&at) {
                            gone.set(true);
                            left.set(p.away);
                        }
                        if gone.get() {
                            return Err(Failed::CardGone("no card".into()));
                        }
                        read_back(photo).map_err(Failed::Other)
                    },
                    || {
                        looks.set(looks.get() + 1);
                        std::thread::sleep(Duration::from_millis(1));
                        cancel.fetch_or(p.cancel_at == Some(looks.get()), Relaxed);
                        left.set(left.get().saturating_sub(1));
                        if gone.get() && left.get() == 0 {
                            gone.set(false);
                            back.set(back.get() + 1);
                        }
                    },
                )
            },
            |_| {},
        );
        (
            r.exported,
            r.failed.len(),
            r.cancelled,
            back.get(),
            asked.get(),
            looks.get(),
        )
    }

    const WELL: Pretend = Pretend {
        brings_down: &[],
        unreadable: &[],
        goes_at: None,
        away: 3,
        cancel_at: None,
    };

    /// The card goes in the middle of a batch: the photo waits for it, and is asked for again when it is there. One that does
    /// not come back is waited for once, and not for each photo, whatever else fails in between; cancelling does not wait.
    #[test]
    fn a_batch_waits_for_a_card_that_went() {
        let goes_at = Some(2);
        assert_eq!(
            six(Pretend { goes_at, ..WELL }),
            (6, 0, false, 1, 7, 3),
            "it came back"
        );
        for unreadable in [&[][..], &[3]] {
            let (out, failed, cancelled, back, asked, looks) = six(Pretend {
                goes_at,
                unreadable,
                away: usize::MAX,
                ..WELL
            });
            assert_eq!(
                (out, failed, cancelled, back, asked),
                (2, 4, false, 0, 6),
                "it did not"
            );
            assert!(looks <= 200, "waited for once: {looks}");
        }
        let cancelled = six(Pretend {
            goes_at,
            away: usize::MAX,
            cancel_at: Some(5),
            ..WELL
        });
        assert_eq!(cancelled, (2, 0, true, 0, 3, 5));
    }

    /// A photo that brings the card down each time it is drawn is one that failed, and not a card started over without end.
    #[test]
    fn a_photo_that_brings_the_card_down_is_given_up() {
        let (out, failed, cancelled, back, ..) = six(Pretend {
            brings_down: &[2],
            ..WELL
        });
        assert_eq!((out, failed, cancelled), (5, 1, false));
        assert!(back <= 2, "the card started over {back} times");
    }

    /// Photos that bring the card down one after the other: after the third the rest of the batch is not asked of it. One that
    /// goes out in between begins the count again.
    #[test]
    fn a_batch_that_brings_the_card_down_is_not_gone_on_with() {
        let (out, failed, cancelled, back, asked, _) = some(
            23,
            Pretend {
                brings_down: &[0, 1, 2],
                ..WELL
            },
        );
        assert_eq!((out, failed, cancelled), (0, 23, false));
        assert!(back <= 6, "the card started over {back} times");
        assert_eq!(asked, 6, "the twenty are never asked of it");
        let (out, failed, ..) = some(
            23,
            Pretend {
                brings_down: &[0, 1, 3, 4, 6],
                unreadable: &[5],
                ..WELL
            },
        );
        assert_eq!(
            (out, failed),
            (1, 22),
            "a photo that does not open is not one that went out"
        );
        let (out, failed, ..) = some(
            23,
            Pretend {
                brings_down: &[0, 1, 3, 4],
                ..WELL
            },
        );
        assert_eq!((out, failed), (19, 4));
    }

    /// The same with a card that takes longer to come back than a photo waits: it is there again for one that follows.
    #[test]
    fn a_slow_card_is_not_brought_down_without_end_either() {
        use std::cell::Cell;
        // there again as the next one is asked for, or already between the two
        for between in [false, true] {
            let (there, back, falls) = (Cell::new(true), Cell::new(0), Cell::new(0));
            let mut card = Card::There(0);
            for _ in 0..30 {
                if between && !there.replace(true) {
                    back.set(back.get() + 1);
                }
                let went = once_the_card_is_back(
                    &std::sync::atomic::AtomicBool::new(false),
                    &mut card,
                    Duration::from_millis(3),
                    || back.get(),
                    || -> Result<(), Failed> {
                        if !there.replace(false) {
                            back.set(back.get() + 1);
                        }
                        falls.set(falls.get() + 1);
                        Err(Failed::CardGone("no card".into()))
                    },
                    || std::thread::sleep(Duration::from_millis(1)),
                );
                assert!(went.is_err());
            }
            assert!(falls.get() <= 6, "it went {} times", falls.get());
        }
    }

    #[test]
    fn cancelling_in_the_middle_leaves_only_whole_files() {
        let d = tempfile::tempdir().unwrap();
        let b = batch(d.path(), hundred(d.path()));
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut n = 0;
        let r = run_batch(
            &b,
            &cancel,
            |p| {
                n += 1;
                if n == 10 {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                read_back(p)
            },
            |_| {},
        );
        // the tenth was being developed: it is not written
        assert_eq!((r.exported, r.cancelled), (9, true));
        let names = files_in(&b.dir);
        assert_eq!(names.len(), 9);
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
        assert_eq!(
            suggested_name(Path::new("/a/IMG_1.CR3"), Format::Jpeg(90)),
            "IMG_1-revela.jpg"
        );
        assert_eq!(
            suggested_name(Path::new("b.heic"), Format::Tiff { sixteen: true }),
            "b-revela.tif"
        );
    }
}
