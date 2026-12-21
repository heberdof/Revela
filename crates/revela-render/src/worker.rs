//! The render thread: the only owner of the GPU. The interface sends requests; only the most
//! recent one is developed, the ones it replaced are dropped unseen.

use std::sync::mpsc::{self, Receiver, Sender};

use revela_ajustes::Edits;

use crate::{Error, Renderer};

pub struct Request {
    pub edits: Edits,
    /// The box the upright picture must fit in (the view's size, in pixels).
    pub max_w: u32,
    pub max_h: u32,
    /// Counts up with each request, so the answer can be matched to it.
    pub serial: u64,
    pub view: View,
    /// Only this part of the cropped picture, developed at the size given (the zoomed-in view);
    /// `None` is the whole picture fitted in the box above.
    pub region: Option<Region>,
    /// The mask (an index into the edits' masks) the picture shows in red; the scopes do not see it.
    pub overlay: Option<usize>,
}

/// A part of the cropped picture and the pixels it is developed into.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Region {
    /// x, y, width, height, in parts of the cropped picture.
    pub rect: [f32; 4],
    pub width: u32,
    pub height: u32,
}

/// The box the whole picture is developed in for its histogram when only a part is shown (our
/// own design: enough pixels for the shape of the curve).
const HISTOGRAM_BOX: u32 = 512;

/// What the picture shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Edited,
    /// The photo without the person's edits (a RAW keeps its base curve).
    Original,
    /// The original on the left half, the edited photo on the right.
    Split,
}

/// How many pixels of each level (0 to 255): red, green, blue, then luminance, 256 each.
pub type Histogram = Vec<u32>;

pub struct Developed {
    pub serial: u64,
    pub width: u32,
    pub height: u32,
    /// RGBA, 8 bits, sRGB, row by row.
    pub pixels: Vec<u8>,
    /// Of the edited picture, whatever the view.
    pub histogram: Histogram,
    /// The same picture's waveform.
    pub waveform: Waveform,
    /// The same picture's blown-out pixels.
    pub clipped: Clipped,
}

/// The most columns a waveform keeps (our own design: enough to show the shape across the narrow panel
/// on a high-density screen, small enough to be rebuilt on every change of a slider).
pub const WAVEFORM_COLUMNS: usize = 512;

/// How the levels of each column of the picture are spread, from left to right: for red, green, blue
/// and luminance in turn, `columns` columns of 256 counts (the level is the fastest index).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Waveform {
    pub columns: usize,
    pub counts: Vec<u32>,
}

impl Waveform {
    /// The 256 counts of one column; `plane` is 0 red, 1 green, 2 blue, 3 luminance.
    pub fn column(&self, plane: usize, column: usize) -> &[u32] {
        let at = (plane * self.columns + column) * 256;
        &self.counts[at..at + 256]
    }
}

/// How many pixels are at the ends: every channel at 0 (`blacks`) or some channel at 255 (`whites`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Clipped {
    pub blacks: u32,
    pub whites: u32,
}

/// The waveform of RGBA 8-bit pixels, `width` wide, in at most [`WAVEFORM_COLUMNS`] columns. Luminance
/// as in [`histogram`].
pub fn waveform(pixels: &[u8], width: u32, height: u32) -> Waveform {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || pixels.len() < w * h * 4 {
        return Waveform::default();
    }
    let columns = w.min(WAVEFORM_COLUMNS);
    let mut counts = vec![0u32; 4 * columns * 256];
    for row in pixels.chunks_exact(w * 4).take(h) {
        for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
            let column = x * columns / w;
            let y = (2126 * p[0] as u32 + 7152 * p[1] as u32 + 722 * p[2] as u32 + 5000) / 10000;
            for (plane, level) in [p[0] as usize, p[1] as usize, p[2] as usize, y as usize].into_iter().enumerate() {
                counts[(plane * columns + column) * 256 + level] += 1;
            }
        }
    }
    Waveform { columns, counts }
}

/// Counts the pixels at the ends of the scale.
pub fn clipped(pixels: &[u8]) -> Clipped {
    let mut c = Clipped::default();
    for p in pixels.chunks_exact(4) {
        c.blacks += u32::from(p[0] == 0 && p[1] == 0 && p[2] == 0);
        c.whites += u32::from(p[0] == 255 || p[1] == 255 || p[2] == 255);
    }
    c
}

/// What the interface's scopes read from the edited picture.
struct Stats {
    histogram: Histogram,
    waveform: Waveform,
    clipped: Clipped,
}

/// Counts the levels of RGBA 8-bit pixels. Luminance by the sRGB weights (ITU-R BT.709) on
/// the encoded values, as a histogram reads them.
pub fn histogram(pixels: &[u8]) -> Histogram {
    let mut h = vec![0u32; 4 * 256];
    for p in pixels.as_chunks::<4>().0 {
        h[p[0] as usize] += 1;
        h[256 + p[1] as usize] += 1;
        h[512 + p[2] as usize] += 1;
        let y = (2126 * p[0] as u32 + 7152 * p[1] as u32 + 722 * p[2] as u32 + 5000) / 10000;
        h[768 + y as usize] += 1;
    }
    h
}

/// The picture for export: upright, `width` × `height`, RGBA, 16 bits a channel, sRGB.
/// A small picture of the photo, for the strip of looks: RGBA, 8 bits, sRGB.
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Where the thumbnails go when they are ready.
pub type ThumbnailsReply = Box<dyn FnOnce(Result<Vec<Thumbnail>, Error>) + Send>;

pub struct Exported {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u16>,
}

enum Message {
    Proof(Option<crate::ProofLut>),
    Auto { edits: Edits, reply: Sender<Edits> },
    Fringes { edits: Edits, reply: Sender<Edits> },
    Lines { edits: Edits, mode: revela_ajustes::Perspective, reply: Sender<Edits> },
    Export { edits: Edits, long_edge: Option<u32>, reply: Sender<Result<Exported, Error>> },
    Pick { point: [f32; 2], reply: Sender<Option<[f32; 3]>> },
    HealSource { points: Vec<[f32; 2]>, size: f32, reply: Sender<Option<[f32; 2]>> },
    Photo { width: u32, height: u32, orientation: u8, base_exposure: f32, scene: bool, rgb: Vec<f32> },
    Develop(Request),
    Thumbnails { edits: Edits, looks: Vec<Option<String>>, edge: u32, reply: ThumbnailsReply },
    Variants { crop: revela_ajustes::Crop, variants: Vec<Edits>, edge: u32, reply: ThumbnailsReply },
}

pub struct Worker {
    tx: Option<Sender<Message>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Worker {
    /// Closes the channel and waits for the thread, so the GPU is released before the program
    /// goes on (a driver torn down under a live device can crash the process on exit).
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Worker {
    /// Starts the thread. `done` receives each developed picture, or the error.
    pub fn start(done: impl Fn(Result<Developed, Error>) + Send + 'static) -> Result<Worker, Error> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("revela-render".into())
            .spawn(move || match Renderer::new() {
                Ok(r) => {
                    let _ = ready_tx.send(Ok(()));
                    run(r, rx, done);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| Error::Gpu(e.to_string()))?;
        ready_rx.recv().map_err(|e| Error::Gpu(e.to_string()))??;
        Ok(Worker { tx: Some(tx), thread: Some(thread) })
    }

    /// A new photo: `scene` for scene light (a RAW), with the file's `base_exposure`.
    pub fn set_photo(&self, width: u32, height: u32, orientation: u8, base_exposure: f32, scene: bool, rgb: Vec<f32>) {
        let _ = self.tx.as_ref().expect("open until drop").send(Message::Photo { width, height, orientation, base_exposure, scene, rgb });
    }

    /// The paper proof the pictures of `develop` are shown through (`None`: none). Send a new request after it.
    pub fn set_proof(&self, lut: Option<crate::ProofLut>) {
        let _ = self.tx.as_ref().expect("open until drop").send(Message::Proof(lut));
    }

    pub fn develop(&self, req: Request) {
        let _ = self.tx.as_ref().expect("open until drop").send(Message::Develop(req));
    }

    /// The edits with Auto's Light and Colour for the current photo; the same edits back if
    /// there is no photo yet.
    pub fn auto(&self, edits: Edits) -> Receiver<Edits> {
        let (reply, rx) = mpsc::channel();
        let _ = self.tx.as_ref().expect("open until drop").send(Message::Auto { edits, reply });
        rx
    }

    /// The colour of the photo at `point` (parts of the upright picture), linear Rec. 2020, or
    /// `None` when there is no photo.
    pub fn pick(&self, point: [f32; 2]) -> Receiver<Option<[f32; 3]>> {
        let (reply, rx) = mpsc::channel();
        let _ = self.tx.as_ref().expect("open until drop").send(Message::Pick { point, reply });
        rx
    }

    /// Where a correction at `points` of diameter `size` should copy from (see [`crate::Source::heal_source`]), or
    /// `None` when there is no photo or no place fits.
    pub fn heal_source(&self, points: Vec<[f32; 2]>, size: f32) -> Receiver<Option<[f32; 2]>> {
        let (reply, rx) = mpsc::channel();
        let _ = self.tx.as_ref().expect("open until drop").send(Message::HealSource { points, size, reply });
        rx
    }

    /// The edits with the purple and green fringe amounts the photo's edges call for.
    pub fn fringes(&self, edits: Edits) -> Receiver<Edits> {
        let (reply, rx) = mpsc::channel();
        let _ = self.tx.as_ref().expect("open until drop").send(Message::Fringes { edits, reply });
        rx
    }

    /// The edits with the straighten angle and perspective that stand the photo's straight lines up,
    /// as far as `mode` goes; the same edits back when no lines are found.
    pub fn perspective(&self, edits: Edits, mode: revela_ajustes::Perspective) -> Receiver<Edits> {
        let (reply, rx) = mpsc::channel();
        let _ = self.tx.as_ref().expect("open until drop").send(Message::Lines { edits, mode, reply });
        rx
    }

    /// Develops the current photo at full size, or with its long edge at `long_edge` pixels,
    /// for export. The answer comes on the returned channel.
    /// The photo with the person's edits and, in turn, each look (`None`: without one), at full
    /// intensity, no larger than `edge` on its long side.
    pub fn thumbnails(&self, edits: Edits, looks: Vec<Option<String>>, edge: u32, reply: ThumbnailsReply) {
        let _ = self.tx.as_ref().expect("open until drop").send(Message::Thumbnails { edits, looks, edge, reply });
    }

    /// Each of `variants` (the photo with a preset applied, say) no larger than `edge`, all in the shape of `crop`.
    pub fn variants(&self, crop: revela_ajustes::Crop, variants: Vec<Edits>, edge: u32, reply: ThumbnailsReply) {
        let _ = self.tx.as_ref().expect("open until drop").send(Message::Variants { crop, variants, edge, reply });
    }

    pub fn export(&self, edits: Edits, long_edge: Option<u32>) -> Receiver<Result<Exported, Error>> {
        let (reply, rx) = mpsc::channel();
        let _ = self.tx.as_ref().expect("open until drop").send(Message::Export { edits, long_edge, reply });
        rx
    }
}

fn run(r: Renderer, rx: Receiver<Message>, done: impl Fn(Result<Developed, Error>)) {
    let mut source = None;
    // Blocks for the next message, then takes everything already waiting: a new photo is
    // always kept, and of the develop requests only the last one counts.
    while let Ok(first) = rx.recv() {
        let mut latest = None;
        for m in std::iter::once(first).chain(rx.try_iter()) {
            match m {
                Message::Photo { width, height, orientation, base_exposure, scene, rgb } => {
                    let mut src = r.upload(width, height, orientation, &rgb);
                    src.base_exposure = base_exposure;
                    src.scene = scene;
                    source = Some(src);
                }
                Message::Develop(req) => latest = Some(req),
                Message::Proof(lut) => r.set_proof(lut.as_ref()),
                Message::Thumbnails { edits, looks, edge, reply } => reply(match source.as_ref() {
                    None => Err(Error::Gpu("no photo".into())),
                    Some(src) => {
                        let (w, h) = src.fit_crop(&edits.crop, edge, edge);
                        looks
                            .into_iter()
                            .map(|id| {
                                let e = Edits { look: id.map(|id| revela_ajustes::LookChoice::new(&id)), ..edits.clone() };
                                r.develop(src, &e, w, h).map(|pixels| Thumbnail { width: w, height: h, pixels })
                            })
                            .collect()
                    }
                }),
                Message::Variants { crop, variants, edge, reply } => reply(match source.as_ref() {
                    None => Err(Error::Gpu("no photo".into())),
                    Some(src) => {
                        let (w, h) = src.fit_crop(&crop, edge, edge);
                        variants
                            .into_iter()
                            .map(|v| r.develop(src, &Edits { crop, ..v }, w, h).map(|pixels| Thumbnail { width: w, height: h, pixels }))
                            .collect()
                    }
                }),
                Message::Pick { point, reply } => {
                    let _ = reply.send(source.as_ref().and_then(|src| r.pick(src, point).ok()));
                }
                Message::HealSource { points, size, reply } => {
                    let _ = reply.send(source.as_ref().and_then(|src| src.heal_source(&points, size)));
                }
                Message::Auto { edits, reply } => {
                    let _ = reply.send(match source.as_ref() {
                        Some(src) => crate::auto(&src.stats, src.base_exposure, src.scene, &edits),
                        None => edits,
                    });
                }
                Message::Fringes { mut edits, reply } => {
                    if let Some(src) = source.as_ref() {
                        (edits.lens.purple, edits.lens.green) = src.stats.fringes();
                    }
                    let _ = reply.send(edits);
                }
                Message::Lines { mut edits, mode, reply } => {
                    if let Some(src) = source.as_ref() {
                        let (uw, uh) = src.upright();
                        if let Some(c) = revela_ajustes::fit_lines(&edits.crop, edits.lens.distortion, uw, uh, &src.lines(), mode) {
                            edits.crop = c;
                            edits.crop.fit_inside(uw, uh, edits.lens.distortion);
                        }
                    }
                    let _ = reply.send(edits);
                }
                Message::Export { edits, long_edge, reply } => {
                    let _ = reply.send(match source.as_ref() {
                        None => Err(Error::Gpu("no photo".into())),
                        Some(src) => {
                            let (uw, uh) = src.upright();
                            let (cw, ch) = edits.crop.size(uw, uh);
                            let edge = long_edge.unwrap_or(cw.max(ch).round() as u32);
                            let (w, h) = src.fit_crop(&edits.crop, edge, edge);
                            r.develop16(src, &edits, w, h).map(|pixels| Exported { width: w, height: h, pixels })
                        }
                    });
                }
            }
        }
        let (Some(req), Some(src)) = (latest, source.as_ref()) else { continue };
        let (w, h) = match req.region {
            Some(g) => (g.width, g.height),
            None => src.fit_crop(&req.edits.crop, req.max_w, req.max_h),
        };
        done(develop_view(&r, src, &req, w, h).map(|(pixels, s)| Developed { serial: req.serial, width: w, height: h, pixels, histogram: s.histogram, waveform: s.waveform, clipped: s.clipped }));
    }
}

fn develop_view(r: &Renderer, src: &crate::Source, req: &Request, w: u32, h: u32) -> Result<(Vec<u8>, Stats), Error> {
    let develop = |edits: &Edits| match req.region {
        Some(g) => r.develop_region(src, edits, g.rect, w, h),
        None => r.develop_region(src, edits, [0.0, 0.0, 1.0, 1.0], w, h),
    };
    // The red mask is only for the eye: the picture shown is the one with it, and the scopes are of a
    // small one without it (as for a zoomed-in view), so a mask edited does not cost two full developments.
    let seen = match req.overlay {
        Some(mask) => r.develop_overlay(src, &req.edits, req.region.map_or([0.0, 0.0, 1.0, 1.0], |g| g.rect), mask, w, h)?,
        None => develop(&req.edits)?,
    };
    // The scopes are of the whole picture, not of the part in view.
    let stats = |pixels: &[u8], w: u32, h: u32| Stats { histogram: histogram(pixels), waveform: waveform(pixels, w, h), clipped: clipped(pixels) };
    let stats = match (req.region, req.overlay) {
        // under the paper proof the picture shown is not the photo's own colours
        (None, None) if !r.proofing() => stats(&seen, w, h),
        _ => {
            let (hw, hh) = src.fit_crop(&req.edits.crop, HISTOGRAM_BOX, HISTOGRAM_BOX);
            stats(&r.develop(src, &req.edits, hw, hh)?, hw, hh)
        }
    };
    let shown = match req.view {
        View::Edited => seen,
        View::Original => develop(&Edits::default())?,
        View::Split => {
            let mut out = develop(&Edits::default())?;
            let half = (w / 2) as usize;
            let row = w as usize * 4;
            for y in 0..h as usize {
                let at = y * row + half * 4;
                out[at..y * row + row].copy_from_slice(&seen[at..y * row + row]);
                // A thin line where the two meet.
                for x in half.saturating_sub(1)..(half + 1).min(w as usize) {
                    out[y * row + x * 4..y * row + x * 4 + 3].copy_from_slice(&[200, 200, 200]);
                }
            }
            out
        }
    };
    Ok((shown, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_of_requests_ends_with_the_last_one_and_skips_some() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d.unwrap()).unwrap()) {
            Ok(w) => w,
            Err(e) => return eprintln!("skipped: {e}"),
        };
        w.set_photo(512, 512, 1, 0.0, false, vec![0.18; 512 * 512 * 3]);
        for serial in 0..200 {
            w.develop(Request { edits: Edits { exposure: serial as f32 / 100.0, ..Default::default() }, max_w: 256, max_h: 256, serial, view: View::Edited, region: None, overlay: None });
        }
        let mut got = vec![];
        while let Ok(d) = rx.recv_timeout(std::time::Duration::from_secs(10)) {
            assert_eq!((d.width, d.height, d.pixels.len()), (256, 256, 256 * 256 * 4));
            let last = d.serial == 199;
            got.push(d.serial);
            if last {
                break;
            }
        }
        assert_eq!(got.last(), Some(&199), "the last request is always answered");
        assert!(got.len() < 200, "requests that were replaced are not developed: {}", got.len());
        assert!(got.windows(2).all(|p| p[0] < p[1]), "answers come in order");
    }

    #[test]
    fn the_split_view_shows_the_original_left_and_the_edit_right() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d.unwrap()).unwrap()) {
            Ok(w) => w,
            Err(e) => return eprintln!("skipped: {e}"),
        };
        w.set_photo(8, 2, 1, 0.0, false, vec![0.18; 8 * 2 * 3]);
        let edits = Edits { exposure: 1.0, ..Default::default() };
        w.develop(Request { edits: edits.clone(), max_w: 8, max_h: 2, serial: 1, view: View::Split, region: None, overlay: None });
        let d = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        let (left, right) = (d.pixels[0], d.pixels[7 * 4]);
        assert!(right > left + 20, "left original {left}, right brighter {right}");
        // The histogram is the edited picture's: every pixel at the brighter level.
        assert_eq!(d.histogram[right as usize], 16);
        w.develop(Request { edits, max_w: 8, max_h: 2, serial: 2, view: View::Original, region: None, overlay: None });
        let d = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(d.pixels[7 * 4], left);
    }

    #[test]
    fn a_zoomed_view_shows_its_part_but_the_histogram_is_of_the_whole_picture() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d.unwrap()).unwrap()) {
            Ok(w) => w,
            Err(e) => return eprintln!("skipped: {e}"),
        };
        // Left half black, right half white.
        let rgb: Vec<f32> = (0..16 * 8).flat_map(|i| [if i % 16 < 8 { 0.0 } else { 1.0 }; 3]).collect();
        w.set_photo(16, 8, 1, 0.0, false, rgb);
        let region = Some(Region { rect: [0.0, 0.0, 0.5, 1.0], width: 8, height: 8 });
        w.develop(Request { edits: Edits::default(), max_w: 16, max_h: 8, serial: 1, view: View::Edited, region, overlay: None });
        let d = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!((d.width, d.height), (8, 8));
        assert!(d.pixels.iter().step_by(4).all(|&r| r < 5), "only the black half is in view");
        assert!(d.histogram[255] > 0 && d.histogram[0] > 0, "both halves are counted");
    }

    #[test]
    fn the_histogram_counts_each_channel_and_luminance() {
        let h = histogram(&[255, 0, 0, 255, 0, 0, 255, 255]);
        assert_eq!((h[255], h[256], h[512], h[512 + 255]), (1, 2, 1, 1));
        assert_eq!(h[768 + 54] + h[768 + 18], 2, "red is dark in luminance, blue darker");
    }

    #[test]
    fn the_waveform_counts_the_levels_of_each_column() {
        // 2 x 2: the left column black over pure red, the right column white over mid grey
        let px = [0, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 255, 100, 100, 100, 255];
        let wf = waveform(&px, 2, 2);
        assert_eq!(wf.columns, 2);
        assert_eq!((wf.column(0, 0)[0], wf.column(0, 0)[255]), (1, 1), "red of the left column");
        assert_eq!((wf.column(1, 1)[255], wf.column(1, 1)[100]), (1, 1), "green of the right column");
        assert_eq!((wf.column(3, 0)[0], wf.column(3, 0)[54]), (1, 1), "pure red is 54 in luminance");
        assert_eq!((wf.column(3, 1)[255], wf.column(3, 1)[100]), (1, 1), "luminance of the right column");
        for plane in 0..4 {
            for c in 0..2 {
                assert_eq!(wf.column(plane, c).iter().sum::<u32>(), 2, "every pixel of the column is counted once");
            }
        }
    }

    #[test]
    fn a_wide_picture_has_at_most_512_columns_and_none_is_lost() {
        let wf = waveform(&vec![128; 2000 * 3 * 4], 2000, 3);
        assert_eq!(wf.columns, WAVEFORM_COLUMNS);
        assert_eq!(wf.counts.iter().sum::<u32>(), 4 * 2000 * 3);
        assert_eq!(waveform(&[], 0, 0), Waveform::default());
    }

    #[test]
    fn clipped_counts_the_blown_and_the_crushed() {
        let c = clipped(&[0, 0, 0, 255, 255, 10, 10, 255, 0, 0, 1, 255, 255, 255, 255, 255]);
        assert_eq!(c, Clipped { blacks: 1, whites: 2 });
    }

    #[test]
    fn thumbnails_come_one_per_look_in_order() {
        let w = match Worker::start(|_| {}) {
            Ok(w) => w,
            Err(e) => return eprintln!("skipped: {e}"),
        };
        // A reddish photo, 300 x 200.
        w.set_photo(300, 200, 1, 0.0, false, [0.3f32, 0.1, 0.1].repeat(300 * 200));
        let (tx, rx) = mpsc::channel();
        let grey_look = revela_ajustes::looks().first().map(|l| l.id.clone());
        w.thumbnails(Edits::default(), vec![None, grey_look.clone()], 96, Box::new(move |t| tx.send(t).unwrap()));
        let t = rx.recv().unwrap().unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!((t[0].width, t[0].height), (96, 64));
        assert_eq!(t[0].pixels.len(), 96 * 64 * 4);
        if grey_look.is_some() {
            assert_ne!(t[0].pixels, t[1].pixels, "a look changes the picture");
        }
    }

    #[test]
    fn variants_come_one_per_edit_in_the_shape_of_the_crop() {
        let w = match Worker::start(|_| {}) {
            Ok(w) => w,
            Err(e) => return eprintln!("skipped: {e}"),
        };
        w.set_photo(300, 200, 1, 0.0, false, [0.3f32, 0.1, 0.1].repeat(300 * 200));
        let (tx, rx) = mpsc::channel();
        let brighter = Edits { exposure: 1.0, ..Default::default() };
        w.variants(Default::default(), vec![Edits::default(), brighter], 96, Box::new(move |t| tx.send(t).unwrap()));
        let t = rx.recv().unwrap().unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!((t[1].width, t[1].height), (96, 64));
        assert_ne!(t[0].pixels, t[1].pixels, "an edit changes the picture");
    }
}
