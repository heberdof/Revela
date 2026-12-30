//! The render thread: the only owner of the GPU. The interface sends requests; only the most
//! recent one is developed, the ones it replaced are dropped unseen.

use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use revela_ajustes::Edits;

use crate::{Error, Renderer, Source};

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
    /// False while the card does not take the maps or the proof asked for, and the picture goes on without them.
    pub whole: bool,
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
            for (plane, level) in [p[0] as usize, p[1] as usize, p[2] as usize, y as usize]
                .into_iter()
                .enumerate()
            {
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
    Maps(Vec<(String, std::sync::Arc<revela_ajustes::Map>)>),
    Neutral {
        edge: u32,
        reply: Sender<Result<Thumbnail, Error>>,
    },
    Proof(Option<crate::ProofLut>),
    Auto {
        edits: Edits,
        reply: Sender<Edits>,
    },
    Fringes {
        edits: Edits,
        reply: Sender<Edits>,
    },
    Lines {
        edits: Edits,
        mode: revela_ajustes::Perspective,
        reply: Sender<Edits>,
    },
    Export {
        edits: Edits,
        long_edge: Option<u32>,
        reply: Sender<Result<Exported, Error>>,
    },
    Pick {
        point: [f32; 2],
        reply: Sender<Option<[f32; 3]>>,
    },
    #[cfg(any(test, feature = "test-end"))]
    Lose,
    #[cfg(any(test, feature = "test-end"))]
    LoseAtEachPicture(bool),
    HealSource {
        points: Vec<[f32; 2]>,
        size: f32,
        reply: Sender<Option<[f32; 2]>>,
    },
    Photo(Photo),
    Develop(Request),
    Thumbnails {
        edits: Edits,
        looks: Vec<Option<String>>,
        edge: u32,
        reply: ThumbnailsReply,
    },
    Variants {
        crop: revela_ajustes::Crop,
        variants: Vec<Edits>,
        edge: u32,
        reply: ThumbnailsReply,
    },
}

/// How long a window that closes, and then the end of the program, wait for the card (our own design). A picture
/// being drawn ends in a tenth of a second, and a sky just begun took 4.6 s here; until the program ends, opening
/// it again reaches the one that is ending, so no longer than that. A slower card only ends less tidily.
pub const END_WAIT: Duration = Duration::from_secs(5);

/// Waits until `done`, at most `limit`; false when it never was.
pub fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !done() {
        if start.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

pub struct Worker {
    tx: Option<Sender<Message>>,
    thread: Option<std::thread::JoinHandle<()>>,
    by_processor: bool,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(t) = self.end().filter(|t| wait_for(END_WAIT, || t.is_finished())) {
            let _ = t.join();
        }
    }
}

/// How long the first connection with the card is waited for: a test says which one waited, the program waits for as long as
/// it takes.
const fn first_wait(testing: bool) -> Duration {
    if testing {
        Duration::from_secs(120)
    } else {
        Duration::MAX
    }
}

impl Worker {
    /// Closes the channel: what was asked for is still done, what is asked for after it gets no answer. The thread is
    /// for the caller to wait for, at most [`END_WAIT`], so the GPU is released before the program ends (a driver torn
    /// down under a live device can crash the process on exit).
    pub fn end(&mut self) -> Option<std::thread::JoinHandle<()>> {
        self.tx.take();
        self.thread.take()
    }

    fn send(&self, m: Message) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(m);
        }
    }

    /// Starts the thread. `done` receives each developed picture, or the error.
    pub fn start(done: impl Fn(Result<Developed, Error>) + Send + 'static) -> Result<Worker, Error> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("revela-render".into())
            .spawn(move || match Renderer::new() {
                Ok(r) => {
                    let _ = ready_tx.send(Ok(r.by_processor()));
                    run(r, rx, done);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| Error::Gpu(e.to_string()))?;
        let by_processor = ready_rx
            .recv_timeout(first_wait(cfg!(any(test, feature = "test-end"))))
            .map_err(|e| Error::Gpu(format!("the first connection with the card: {e}")))??;
        Ok(Worker {
            tx: Some(tx),
            thread: Some(thread),
            by_processor,
        })
    }

    /// See [`Renderer::by_processor`].
    pub fn by_processor(&self) -> bool {
        self.by_processor
    }

    /// A new photo: `scene` for scene light (a RAW), with the file's `base_exposure`.
    pub fn set_photo(
        &self,
        width: u32,
        height: u32,
        orientation: u8,
        base_exposure: f32,
        scene: bool,
        rgb: Vec<f32>,
    ) {
        self.send(Message::Photo(Photo {
            width,
            height,
            orientation,
            base_exposure,
            scene,
            rgb,
        }));
    }

    /// The paper proof the pictures of `develop` are shown through (`None`: none). Send a new request after it.
    pub fn set_proof(&self, lut: Option<crate::ProofLut>) {
        self.send(Message::Proof(lut));
    }

    /// The maps the masks name, in place of the ones before (see [`Renderer::set_maps`]); a new photo does not
    /// take them away. Send a new request after it. When the card cannot take them, `done` is told, the pictures
    /// go on without them, and an export fails until maps sent again are taken.
    pub fn set_maps(&self, maps: Vec<(String, std::sync::Arc<revela_ajustes::Map>)>) {
        self.send(Message::Maps(maps));
    }

    /// The whole photo upright with no edits, no larger than `edge` on its long side: what is looked at to
    /// find something in it.
    pub fn neutral(&self, edge: u32) -> Receiver<Result<Thumbnail, Error>> {
        let (reply, rx) = mpsc::channel();
        self.send(Message::Neutral { edge, reply });
        rx
    }

    /// For the tests: the card goes, as when its driver starts over.
    #[cfg(any(test, feature = "test-end"))]
    pub fn lose(&self) {
        self.send(Message::Lose);
    }

    /// For the tests: from now on each picture brings the card down.
    #[cfg(any(test, feature = "test-end"))]
    pub fn lose_at_each_picture(&self, on: bool) {
        self.send(Message::LoseAtEachPicture(on));
    }

    pub fn develop(&self, req: Request) {
        self.send(Message::Develop(req));
    }

    /// The edits with Auto's Light and Colour for the current photo; the same edits back if
    /// there is no photo yet.
    pub fn auto(&self, edits: Edits) -> Receiver<Edits> {
        let (reply, rx) = mpsc::channel();
        self.send(Message::Auto { edits, reply });
        rx
    }

    /// The colour of the photo at `point` (parts of the upright picture), linear Rec. 2020, or
    /// `None` when there is no photo.
    pub fn pick(&self, point: [f32; 2]) -> Receiver<Option<[f32; 3]>> {
        let (reply, rx) = mpsc::channel();
        self.send(Message::Pick { point, reply });
        rx
    }

    /// Where a correction at `points` of diameter `size` should copy from (see [`crate::Source::heal_source`]), or
    /// `None` when there is no photo or no place fits.
    pub fn heal_source(&self, points: Vec<[f32; 2]>, size: f32) -> Receiver<Option<[f32; 2]>> {
        let (reply, rx) = mpsc::channel();
        self.send(Message::HealSource { points, size, reply });
        rx
    }

    /// The edits with the purple and green fringe amounts the photo's edges call for.
    pub fn fringes(&self, edits: Edits) -> Receiver<Edits> {
        let (reply, rx) = mpsc::channel();
        self.send(Message::Fringes { edits, reply });
        rx
    }

    /// The edits with the straighten angle and perspective that stand the photo's straight lines up,
    /// as far as `mode` goes; the same edits back when no lines are found.
    pub fn perspective(&self, edits: Edits, mode: revela_ajustes::Perspective) -> Receiver<Edits> {
        let (reply, rx) = mpsc::channel();
        self.send(Message::Lines { edits, mode, reply });
        rx
    }

    /// Develops the current photo at full size, or with its long edge at `long_edge` pixels,
    /// for export. The answer comes on the returned channel.
    /// The photo with the person's edits and, in turn, each look (`None`: without one), at full
    /// intensity, no larger than `edge` on its long side.
    pub fn thumbnails(&self, edits: Edits, looks: Vec<Option<String>>, edge: u32, reply: ThumbnailsReply) {
        self.send(Message::Thumbnails {
            edits,
            looks,
            edge,
            reply,
        });
    }

    /// Each of `variants` (the photo with a preset applied, say) no larger than `edge`, all in the shape of `crop`.
    pub fn variants(
        &self,
        crop: revela_ajustes::Crop,
        variants: Vec<Edits>,
        edge: u32,
        reply: ThumbnailsReply,
    ) {
        self.send(Message::Variants {
            crop,
            variants,
            edge,
            reply,
        });
    }

    pub fn export(&self, edits: Edits, long_edge: Option<u32>) -> Receiver<Result<Exported, Error>> {
        let (reply, rx) = mpsc::channel();
        self.send(Message::Export {
            edits,
            long_edge,
            reply,
        });
        rx
    }
}

/// Work on the card, where wgpu answers some failures (no memory for the smallest buffer, a card that is gone)
/// with a panic: here it is an error, and the thread lives.
fn guarded<T>(r: &Renderer, work: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|panic| {
        // what it had to say is in the panic
        let _ = r.check();
        let said = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()));
        Err(Error::Gpu(said.unwrap_or_else(|| "the card stopped".into())))
    })
}

/// A photo as its file gave it.
struct Photo {
    width: u32,
    height: u32,
    orientation: u8,
    base_exposure: f32,
    scene: bool,
    rgb: Vec<f32>,
}

fn put_photo(r: &Renderer, p: &Photo) -> Result<Source, Error> {
    #[cfg(test)]
    tests::refuse()?;
    let mut src = guarded(r, || {
        Ok(r.upload(p.width, p.height, p.orientation, &p.rgb)).and_then(|src| r.check().map(|()| src))
    })?;
    (src.base_exposure, src.scene) = (p.base_exposure, p.scene);
    Ok(src)
}

/// A proof the card refuses is none at all: not half of one, and not the one before.
fn put_proof(r: &Renderer, lut: &crate::ProofLut) -> Result<(), Error> {
    #[cfg(test)]
    tests::refuse()?;
    guarded(r, || {
        r.set_proof(Some(lut));
        r.check()
    })
    .inspect_err(|_| r.set_proof(None))
}

/// What the card refused, and why. It is kept (a large photo is hundreds of megabytes of memory) because it may
/// fit at the next change, when the person has closed something else.
struct Refused<T> {
    what: T,
    why: Error,
    told: bool,
}

impl<T> Refused<T> {
    /// For a change that needs what is in `slot`: why it is not there the first time this is asked, and after that
    /// it is tried again.
    fn again<S>(slot: &mut Option<Self>, put: impl Fn(&T) -> Result<S, Error>) -> Option<Result<S, Error>> {
        let refused = slot.as_mut()?;
        if refused.told {
            match put(&refused.what) {
                Ok(done) => {
                    *slot = None;
                    return Some(Ok(done));
                }
                Err(why) => refused.why = why,
            }
        }
        refused.told = true;
        Some(Err(refused.why.clone()))
    }
}

fn why_none(refused: &Option<Refused<Photo>>) -> Error {
    refused
        .as_ref()
        .map_or_else(|| Error::Gpu("no photo".into()), |r| r.why.clone())
}

fn run(mut r: Renderer, rx: Receiver<Message>, done: impl Fn(Result<Developed, Error>)) {
    let mut source = None;
    let mut no_photo: Option<Refused<Photo>> = None;
    let mut no_proof: Option<Refused<crate::ProofLut>> = None;
    // why the maps asked for are not on the card
    let mut no_maps: Option<Error> = None;
    // the card is another since the last photo came
    let mut another = false;
    #[cfg(any(test, feature = "test-end"))]
    let mut brings_down = false;
    loop {
        if r.lost() {
            // `done` is told, and brings the photo again; while there is no card this is tried at each thing asked
            match Renderer::new() {
                Ok(new) => {
                    (source, no_photo, no_proof, no_maps) = (None, None, None, None);
                    r = new;
                    another = true;
                    done(Err(Error::Lost));
                }
                Err(e) => done(Err(e)),
            }
        }
        // what a card that went says of the work is not told: that it went is, above
        let done = |d: Result<Developed, Error>| {
            if d.is_ok() || !r.lost() {
                done(d);
            }
        };
        // Blocks for the next message, then takes everything already waiting: a new photo is
        // always kept, and of the develop requests only the last one counts.
        let Ok(first) = rx.recv() else { return };
        let mut latest = None;
        for m in std::iter::once(first).chain(rx.try_iter()) {
            match m {
                Message::Photo(what) => {
                    // the one before leaves the card first
                    (source, no_photo) = (None, None);
                    another = false;
                    match put_photo(&r, &what) {
                        Ok(src) => source = Some(src),
                        Err(why) => {
                            no_photo = Some(Refused {
                                what,
                                why,
                                told: false,
                            })
                        }
                    }
                }
                Message::Develop(req) => latest = Some(req),
                Message::Proof(lut) => {
                    no_proof = None;
                    match lut {
                        None => r.set_proof(None),
                        Some(what) => {
                            if let Err(why) = put_proof(&r, &what) {
                                no_proof = Some(Refused {
                                    what,
                                    why,
                                    told: false,
                                });
                            }
                        }
                    }
                }
                Message::Maps(maps) => {
                    no_maps = guarded(&r, || r.set_maps(&maps)).err();
                    if let Some(e) = &no_maps {
                        done(Err(e.clone()));
                    }
                }
                Message::Neutral { edge, reply } => {
                    let _ = reply.send(match source.as_ref() {
                        None => Err(why_none(&no_photo)),
                        Some(src) => {
                            let (width, height) = src.fit(edge, edge);
                            guarded(&r, || r.develop(src, &Edits::default(), width, height)).map(|pixels| {
                                Thumbnail {
                                    width,
                                    height,
                                    pixels,
                                }
                            })
                        }
                    });
                }
                Message::Thumbnails {
                    edits,
                    looks,
                    edge,
                    reply,
                } => reply(match source.as_ref() {
                    None => Err(why_none(&no_photo)),
                    Some(src) => {
                        let (w, h) = src.fit_crop(&edits.crop, edge, edge);
                        looks
                            .into_iter()
                            .map(|id| {
                                let e = Edits {
                                    look: id.map(|id| revela_ajustes::LookChoice::new(&id)),
                                    ..edits.clone()
                                };
                                guarded(&r, || r.develop(src, &e, w, h)).map(|pixels| Thumbnail {
                                    width: w,
                                    height: h,
                                    pixels,
                                })
                            })
                            .collect()
                    }
                }),
                Message::Variants {
                    crop,
                    variants,
                    edge,
                    reply,
                } => reply(match source.as_ref() {
                    None => Err(why_none(&no_photo)),
                    Some(src) => {
                        let (w, h) = src.fit_crop(&crop, edge, edge);
                        variants
                            .into_iter()
                            .map(|v| {
                                guarded(&r, || r.develop(src, &Edits { crop, ..v }, w, h)).map(|pixels| {
                                    Thumbnail {
                                        width: w,
                                        height: h,
                                        pixels,
                                    }
                                })
                            })
                            .collect()
                    }
                }),
                Message::Pick { point, reply } => {
                    let _ = reply.send(
                        source
                            .as_ref()
                            .and_then(|src| guarded(&r, || r.pick(src, point)).ok()),
                    );
                }
                #[cfg(any(test, feature = "test-end"))]
                Message::Lose => {
                    r.device.destroy();
                    let _ = r.device.poll(wgpu::PollType::Poll);
                }
                #[cfg(any(test, feature = "test-end"))]
                Message::LoseAtEachPicture(on) => brings_down = on,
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
                Message::Lines {
                    mut edits,
                    mode,
                    reply,
                } => {
                    if let Some(src) = source.as_ref() {
                        let (uw, uh) = src.upright();
                        if let Some(c) = revela_ajustes::fit_lines(
                            &edits.crop,
                            edits.lens.distortion,
                            uw,
                            uh,
                            &src.lines(),
                            mode,
                        ) {
                            edits.crop = c;
                            edits.crop.fit_inside(uw, uh, edits.lens.distortion);
                        }
                    }
                    let _ = reply.send(edits);
                }
                Message::Export {
                    edits,
                    long_edge,
                    reply,
                } => {
                    if let Some(Ok(src)) = Refused::again(&mut no_photo, |p| put_photo(&r, p)) {
                        source = Some(src);
                    }
                    let went = match (source.as_ref(), &no_maps) {
                        (None, _) => Err(why_none(&no_photo)),
                        // no file goes out short of its masks because the card had no room for them
                        (_, Some(e)) => Err(e.clone()),
                        (Some(src), None) => {
                            let (uw, uh) = src.upright();
                            let (cw, ch) = edits.crop.size(uw, uh);
                            let edge = long_edge.unwrap_or(cw.max(ch).round() as u32);
                            let (w, h) = src.fit_crop(&edits.crop, edge, edge);
                            guarded(&r, || r.develop16(src, &edits, w, h)).map(|pixels| Exported {
                                width: w,
                                height: h,
                                pixels,
                            })
                        }
                    };
                    // the photo went with its card, or this did
                    let gone = r.lost() || another;
                    let _ = reply.send(went.map_err(|e| if gone { Error::Lost } else { e }));
                }
            }
        }
        let Some(req) = latest else { continue };
        match Refused::again(&mut no_photo, |p| put_photo(&r, p)) {
            Some(Ok(src)) => source = Some(src),
            Some(Err(why)) => done(Err(why)),
            None => {}
        }
        let Some(src) = source.as_ref() else { continue };
        #[cfg(any(test, feature = "test-end"))]
        if brings_down {
            r.device.destroy();
            let _ = r.device.poll(wgpu::PollType::Poll);
        }
        if let Some(Err(why)) = Refused::again(&mut no_proof, |lut| put_proof(&r, lut)) {
            done(Err(why));
        }
        let (w, h) = match req.region {
            Some(g) => (g.width, g.height),
            None => src.fit_crop(&req.edits.crop, req.max_w, req.max_h),
        };
        done(
            guarded(&r, || develop_view(&r, src, &req, w, h)).map(|(pixels, s)| Developed {
                whole: no_maps.is_none() && no_proof.is_none(),
                serial: req.serial,
                width: w,
                height: h,
                pixels,
                histogram: s.histogram,
                waveform: s.waveform,
                clipped: s.clipped,
            }),
        );
    }
}

fn develop_view(
    r: &Renderer,
    src: &crate::Source,
    req: &Request,
    w: u32,
    h: u32,
) -> Result<(Vec<u8>, Stats), Error> {
    let develop = |edits: &Edits| match req.region {
        Some(g) => r.develop_region(src, edits, g.rect, w, h),
        None => r.develop_region(src, edits, [0.0, 0.0, 1.0, 1.0], w, h),
    };
    // The red mask is only for the eye: the picture shown is the one with it, and the scopes are of a
    // small one without it (as for a zoomed-in view), so a mask edited does not cost two full developments.
    let seen = match req.overlay {
        Some(mask) => r.develop_overlay(
            src,
            &req.edits,
            req.region.map_or([0.0, 0.0, 1.0, 1.0], |g| g.rect),
            mask,
            w,
            h,
        )?,
        None => develop(&req.edits)?,
    };
    // The scopes are of the whole picture, not of the part in view.
    let stats = |pixels: &[u8], w: u32, h: u32| Stats {
        histogram: histogram(pixels),
        waveform: waveform(pixels, w, h),
        clipped: clipped(pixels),
    };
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

    /// The tests are built with the other limit, so this one is looked at by itself.
    #[test]
    fn the_program_waits_for_the_first_connection() {
        assert_eq!(first_wait(false), Duration::MAX);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            tx.send(()).unwrap();
        });
        assert_eq!(
            rx.recv_timeout(first_wait(false)),
            Ok(()),
            "it waits, and hears the answer"
        );
    }

    #[test]
    #[should_panic(expected = "not for want of a card")]
    fn a_card_that_fails_is_never_taken_for_a_machine_without_one() {
        crate::no_card(&Error::Gpu("a broken shader".into()));
    }

    #[test]
    fn a_burst_of_requests_ends_with_the_last_one_and_skips_some() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d.unwrap()).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        w.set_photo(512, 512, 1, 0.0, false, vec![0.18; 512 * 512 * 3]);
        for serial in 0..200 {
            w.develop(Request {
                edits: Edits {
                    exposure: serial as f32 / 100.0,
                    ..Default::default()
                },
                max_w: 256,
                max_h: 256,
                serial,
                view: View::Edited,
                region: None,
                overlay: None,
            });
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
        assert!(
            got.len() < 200,
            "requests that were replaced are not developed: {}",
            got.len()
        );
        assert!(got.windows(2).all(|p| p[0] < p[1]), "answers come in order");
    }

    #[test]
    fn the_split_view_shows_the_original_left_and_the_edit_right() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d.unwrap()).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        w.set_photo(8, 2, 1, 0.0, false, vec![0.18; 8 * 2 * 3]);
        let edits = Edits {
            exposure: 1.0,
            ..Default::default()
        };
        w.develop(Request {
            edits: edits.clone(),
            max_w: 8,
            max_h: 2,
            serial: 1,
            view: View::Split,
            region: None,
            overlay: None,
        });
        let d = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        let (left, right) = (d.pixels[0], d.pixels[7 * 4]);
        assert!(right > left + 20, "left original {left}, right brighter {right}");
        // The histogram is the edited picture's: every pixel at the brighter level.
        assert_eq!(d.histogram[right as usize], 16);
        w.develop(Request {
            edits,
            max_w: 8,
            max_h: 2,
            serial: 2,
            view: View::Original,
            region: None,
            overlay: None,
        });
        let d = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(d.pixels[7 * 4], left);
    }

    #[test]
    fn a_zoomed_view_shows_its_part_but_the_histogram_is_of_the_whole_picture() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d.unwrap()).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        // Left half black, right half white.
        let rgb: Vec<f32> = (0..16 * 8)
            .flat_map(|i| [if i % 16 < 8 { 0.0 } else { 1.0 }; 3])
            .collect();
        w.set_photo(16, 8, 1, 0.0, false, rgb);
        let region = Some(Region {
            rect: [0.0, 0.0, 0.5, 1.0],
            width: 8,
            height: 8,
        });
        w.develop(Request {
            edits: Edits::default(),
            max_w: 16,
            max_h: 8,
            serial: 1,
            view: View::Edited,
            region,
            overlay: None,
        });
        let d = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!((d.width, d.height), (8, 8));
        assert!(
            d.pixels.iter().step_by(4).all(|&r| r < 5),
            "only the black half is in view"
        );
        assert!(
            d.histogram[255] > 0 && d.histogram[0] > 0,
            "both halves are counted"
        );
    }

    #[test]
    fn the_histogram_counts_each_channel_and_luminance() {
        let h = histogram(&[255, 0, 0, 255, 0, 0, 255, 255]);
        assert_eq!((h[255], h[256], h[512], h[512 + 255]), (1, 2, 1, 1));
        assert_eq!(
            h[768 + 54] + h[768 + 18],
            2,
            "red is dark in luminance, blue darker"
        );
    }

    #[test]
    fn the_waveform_counts_the_levels_of_each_column() {
        // 2 x 2: the left column black over pure red, the right column white over mid grey
        let px = [
            0, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 255, 100, 100, 100, 255,
        ];
        let wf = waveform(&px, 2, 2);
        assert_eq!(wf.columns, 2);
        assert_eq!(
            (wf.column(0, 0)[0], wf.column(0, 0)[255]),
            (1, 1),
            "red of the left column"
        );
        assert_eq!(
            (wf.column(1, 1)[255], wf.column(1, 1)[100]),
            (1, 1),
            "green of the right column"
        );
        assert_eq!(
            (wf.column(3, 0)[0], wf.column(3, 0)[54]),
            (1, 1),
            "pure red is 54 in luminance"
        );
        assert_eq!(
            (wf.column(3, 1)[255], wf.column(3, 1)[100]),
            (1, 1),
            "luminance of the right column"
        );
        for plane in 0..4 {
            for c in 0..2 {
                assert_eq!(
                    wf.column(plane, c).iter().sum::<u32>(),
                    2,
                    "every pixel of the column is counted once"
                );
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
            Err(e) => return crate::no_card(&e),
        };
        // A reddish photo, 300 x 200.
        w.set_photo(300, 200, 1, 0.0, false, [0.3f32, 0.1, 0.1].repeat(300 * 200));
        let (tx, rx) = mpsc::channel();
        let grey_look = revela_ajustes::looks().first().map(|l| l.id.clone());
        w.thumbnails(
            Edits::default(),
            vec![None, grey_look.clone()],
            96,
            Box::new(move |t| tx.send(t).unwrap()),
        );
        let t = rx
            .recv_timeout(Duration::from_secs(60))
            .expect("an answer of the card within a minute")
            .unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!((t[0].width, t[0].height), (96, 64));
        assert_eq!(t[0].pixels.len(), 96 * 64 * 4);
        if grey_look.is_some() {
            assert_ne!(t[0].pixels, t[1].pixels, "a look changes the picture");
        }
    }

    #[test]
    fn waiting_ends_with_what_is_waited_for_or_at_the_limit() {
        let (start, limit) = (Instant::now(), Duration::from_millis(60));
        assert!(!wait_for(limit, || false) && start.elapsed() >= limit);
        let mut left = 3;
        assert!(wait_for(END_WAIT, || {
            left -= 1;
            left == 0
        }));
    }

    #[test]
    fn maps_the_card_cannot_take_are_an_error_and_the_picture_goes_on() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        let said = || {
            rx.recv_timeout(std::time::Duration::from_secs(60))
                .expect("the render thread answers")
        };
        w.set_photo(64, 64, 1, 0.0, false, vec![0.18; 64 * 64 * 3]);
        let map = |width: u32| {
            vec![(
                "m".to_owned(),
                std::sync::Arc::new(revela_ajustes::Map {
                    width,
                    height: 1,
                    values: vec![255; width as usize],
                }),
            )]
        };
        let shape = revela_ajustes::Shape::Map {
            of: revela_ajustes::Found::Sky,
            map: "m".into(),
            corrected: false,
            invert: false,
            strokes: vec![],
        };
        let masks = vec![revela_ajustes::Mask {
            shape,
            adjust: revela_ajustes::Local {
                exposure: 1.0,
                ..Default::default()
            },
            ..Default::default()
        }];
        let edits = Edits {
            masks,
            ..Default::default()
        };
        let develop = |serial: u64| {
            w.develop(Request {
                edits: edits.clone(),
                max_w: 64,
                max_h: 64,
                serial,
                view: View::Edited,
                region: None,
                overlay: None,
            });
            said()
        };
        let good = |serial: u64| {
            w.set_maps(map(64));
            let with = develop(serial).unwrap().pixels;
            assert!(with[0] > 130, "the mask is there: {}", with[0]);
            w.export(edits.clone(), None)
                .recv_timeout(Duration::from_secs(60))
                .expect("an answer of the card within a minute")
                .unwrap();
        };
        good(1);
        // wider than any card takes
        w.set_maps(vec![]);
        w.set_maps(map(1 << 20));
        let Err(told) = said() else {
            panic!("the maps were taken")
        };
        assert!(told.to_string().contains("GPU error"), "{told}");
        assert!(
            develop(2).unwrap().pixels[0] < 130,
            "the picture goes on, without the mask"
        );
        assert_eq!(
            w.export(edits.clone(), None)
                .recv_timeout(Duration::from_secs(60))
                .expect("an answer of the card within a minute")
                .err()
                .unwrap()
                .to_string(),
            told.to_string(),
            "and no file goes out short"
        );
        w.set_maps(vec![map(64).remove(0), ("other".into(), map(32).remove(0).1)]);
        assert!(said().is_err(), "none is left out without a word");
        // and once they fit, all is as it was
        good(3);
    }

    thread_local! {
        /// How many more uploads on this render thread find the card full.
        static FULL: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    pub fn refuse() -> Result<(), Error> {
        let left = FULL.get();
        FULL.set(left.saturating_sub(1));
        if left > 0 {
            Err(Error::Gpu("the card is full".into()))
        } else {
            Ok(())
        }
    }

    #[test]
    fn a_card_that_goes_and_comes_back_is_used_again() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        let photo = || w.set_photo(8, 8, 1, 0.0, false, vec![0.18; 8 * 8 * 3]);
        let develop = |serial: u64| {
            w.develop(Request {
                edits: Edits::default(),
                max_w: 8,
                max_h: 8,
                serial,
                view: View::Edited,
                region: None,
                overlay: None,
            })
        };
        let next = || {
            rx.recv_timeout(Duration::from_secs(20))
                .expect("the render thread answers")
        };
        photo();
        develop(1);
        let before = next().unwrap().pixels;
        for serial in [2, 3] {
            w.lose();
            assert!(matches!(next(), Err(Error::Lost)));
            // whoever is told brings the photo again
            photo();
            develop(serial);
            let d = next().unwrap();
            assert_eq!((d.serial, d.whole, &d.pixels), (serial, true, &before));
            assert_eq!(
                w.export(Edits::default(), None)
                    .recv_timeout(Duration::from_secs(60))
                    .expect("an answer of the card within a minute")
                    .unwrap()
                    .pixels
                    .len(),
                8 * 8 * 4
            );
        }
    }

    /// The card goes with a picture to be drawn at once: that it went is all that is said, and not also what it answered to
    /// that picture.
    #[test]
    fn a_card_that_goes_under_a_picture_is_told_once() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d.map(|_| ())).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        let develop = || {
            w.develop(Request {
                edits: Edits::default(),
                max_w: 8,
                max_h: 8,
                serial: 1,
                view: View::Edited,
                region: None,
                overlay: None,
            })
        };
        w.set_photo(8, 8, 1, 0.0, false, vec![0.18; 8 * 8 * 3]);
        develop();
        let next = || rx.recv_timeout(Duration::from_secs(20)).unwrap();
        next().unwrap();
        // the thread is held until the two are there, so that it takes them together
        let (go, held) = mpsc::channel::<()>();
        w.thumbnails(
            Edits::default(),
            vec![],
            1,
            Box::new(move |_| {
                let _ = held.recv();
            }),
        );
        std::thread::sleep(Duration::from_millis(50));
        w.lose();
        develop();
        drop(go);
        let said = next().unwrap_err();
        assert!(matches!(said, Error::Lost), "{said:?}");
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_err(), "told twice");
    }

    /// Whoever asked for a picture as the card went is told that, and not that there is no photo, or what the card said:
    /// the picture can be asked for again.
    #[test]
    fn an_export_as_the_card_goes_says_so() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d.map(|_| ())).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        let photo = || w.set_photo(8, 8, 1, 0.0, false, vec![0.18; 8 * 8 * 3]);
        let answer = |w: &Worker| {
            w.export(Edits::default(), None)
                .recv_timeout(Duration::from_secs(60))
                .expect("the render thread answers")
        };
        let export = || answer(&w);
        // with the render thread seeing the card go before the export, and with both seen at once
        for wait in [true, false, false, false] {
            // what comes in the same breath as the loss still finds the card that went
            let out = (0..20).find_map(|_| {
                photo();
                match export() {
                    Err(Error::Lost) => {
                        std::thread::sleep(Duration::from_millis(50));
                        None
                    }
                    out => Some(out.unwrap()),
                }
            });
            assert_eq!(out.expect("the card is there again").width, 8);
            w.lose();
            if wait {
                let said = rx.recv_timeout(Duration::from_secs(20)).unwrap();
                assert!(matches!(said, Err(Error::Lost)));
            }
            let said = export().err();
            assert!(matches!(said, Some(Error::Lost)), "{said:?}");
        }
        // a photo that never came is another thing
        let w = Worker::start(|_| {}).unwrap();
        let said = answer(&w).err();
        assert!(matches!(said, Some(Error::Gpu(_))), "{said:?}");
    }

    #[test]
    fn what_did_not_fit_goes_to_the_card_once_there_is_room() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        let said = || {
            rx.recv_timeout(Duration::from_secs(20))
                .expect("the render thread answers")
                .map_err(|e| e.to_string())
        };
        let develop = |serial: u64| {
            w.develop(Request {
                edits: Edits::default(),
                max_w: 64,
                max_h: 64,
                serial,
                view: View::Edited,
                region: None,
                overlay: None,
            })
        };
        let full = |times: u32| w.thumbnails(Edits::default(), vec![], 1, Box::new(move |_| FULL.set(times)));
        full(2);
        w.set_photo(64, 64, 1, 0.0, false, vec![0.18; 64 * 64 * 3]);
        for serial in [1, 2] {
            develop(serial);
            assert_eq!(said().err().unwrap(), "GPU error: the card is full");
        }
        develop(3);
        let plain = said().unwrap();
        assert!(plain.serial == 3 && plain.pixels[0] > 0);
        // the proof too: the picture goes on without it, and with it when it fits
        full(2);
        w.set_proof(Some(crate::ProofLut {
            size: 2,
            texels: vec![[0.0; 4]; 8],
        }));
        for serial in [4, 5] {
            develop(serial);
            assert_eq!(said().err().unwrap(), "GPU error: the card is full");
            assert_eq!(said().unwrap().pixels, plain.pixels);
        }
        develop(6);
        assert_eq!(said().unwrap().pixels[..3], [0, 0, 0]);
        // and an export that comes later finds the photo
        full(1);
        w.set_photo(64, 64, 1, 0.0, false, vec![0.18; 64 * 64 * 3]);
        assert!(
            w.export(Edits::default(), None)
                .recv_timeout(Duration::from_secs(60))
                .expect("an answer of the card within a minute")
                .is_err()
        );
        assert!(
            w.export(Edits::default(), None)
                .recv_timeout(Duration::from_secs(60))
                .expect("an answer of the card within a minute")
                .is_ok()
        );
        assert!(rx.try_recv().is_err(), "nothing else was said");
    }

    #[test]
    fn a_photo_the_card_cannot_take_says_so_at_each_change_and_in_the_export() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        let develop = |serial: u64| {
            w.develop(Request {
                edits: Edits::default(),
                max_w: 64,
                max_h: 64,
                serial,
                view: View::Edited,
                region: None,
                overlay: None,
            })
        };
        let said = |what: &str| {
            rx.recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|e| panic!("{what}: nothing was said ({e})"))
        };
        let export = || {
            w.export(Edits::default(), None)
                .recv_timeout(Duration::from_secs(60))
                .expect("an answer of the card within a minute")
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        // larger than the card takes, as the window opens it: told once
        w.set_photo(1 << 20, 1, 1, 0.0, false, vec![0.18; 3 << 20]);
        develop(1);
        let why = said("the photo opened").err().unwrap().to_string();
        assert!(why.contains("GPU error"), "{why}");
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_err(), "told twice");
        develop(2);
        assert_eq!(said("a slider moved").err().unwrap().to_string(), why);
        assert_eq!(export(), Err(why.clone()));
        // the photo of a batch: nothing but the export asks for it
        w.set_photo(1 << 20, 1, 1, 0.0, false, vec![0.18; 3 << 20]);
        assert_eq!(export(), Err(why));
        assert!(rx.try_recv().is_err());
        // the next one opens
        w.set_photo(64, 64, 1, 0.0, false, vec![0.18; 64 * 64 * 3]);
        develop(3);
        assert_eq!(said("the next photo").unwrap().serial, 3);
        assert_eq!(export(), Ok(()));
    }

    #[test]
    fn a_proof_the_card_cannot_take_is_an_error_and_the_picture_goes_on() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        let said = || {
            rx.recv_timeout(Duration::from_secs(20))
                .expect("the render thread answers")
        };
        let develop = |serial: u64| {
            w.develop(Request {
                edits: Edits::default(),
                max_w: 64,
                max_h: 64,
                serial,
                view: View::Edited,
                region: None,
                overlay: None,
            })
        };
        w.set_photo(64, 64, 1, 0.0, false, vec![0.18; 64 * 64 * 3]);
        develop(1);
        let plain = said().unwrap().pixels;
        // a table with no colour, and one the card refuses
        for refused in [
            crate::ProofLut {
                size: 2,
                texels: vec![],
            },
            crate::ProofLut {
                size: 0,
                texels: vec![],
            },
        ] {
            w.set_proof(Some(refused));
            develop(2);
            assert!(said().is_err(), "the proof was taken");
            assert_eq!(
                said().unwrap().pixels,
                plain,
                "the picture goes on, without the proof"
            );
        }
        // black for every colour
        w.set_proof(Some(crate::ProofLut {
            size: 2,
            texels: vec![[0.0; 4]; 8],
        }));
        develop(3);
        assert_eq!(said().unwrap().pixels[..3], [0, 0, 0]);
    }

    #[test]
    fn the_neutral_picture_is_the_whole_photo_upright_and_the_maps_outlive_it() {
        let (tx, rx) = mpsc::channel();
        let w = match Worker::start(move |d| tx.send(d.unwrap()).unwrap()) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        assert!(
            w.neutral(96)
                .recv_timeout(Duration::from_secs(60))
                .expect("an answer of the card within a minute")
                .is_err(),
            "no photo yet"
        );
        let photo = || w.set_photo(300, 200, 6, 0.0, false, vec![0.18; 300 * 200 * 3]);
        photo();
        let t = w
            .neutral(96)
            .recv_timeout(Duration::from_secs(60))
            .expect("an answer of the card within a minute")
            .unwrap();
        assert_eq!((t.width, t.height, t.pixels.len()), (64, 96, 64 * 96 * 4));
        let t = w
            .neutral(5000)
            .recv_timeout(Duration::from_secs(60))
            .expect("an answer of the card within a minute")
            .unwrap();
        assert_eq!((t.width, t.height), (200, 300), "never larger than the photo");
        // a map given for the photo is still there when the photo is sent again (its pixels opened another way)
        w.set_maps(vec![(
            "m".into(),
            std::sync::Arc::new(revela_ajustes::Map {
                width: 200,
                height: 300,
                values: vec![255; 60000],
            }),
        )]);
        photo();
        let shape = revela_ajustes::Shape::Map {
            of: revela_ajustes::Found::Sky,
            map: "m".into(),
            corrected: false,
            invert: false,
            strokes: vec![],
        };
        let mask = revela_ajustes::Mask {
            shape,
            adjust: revela_ajustes::Local {
                exposure: 1.0,
                ..Default::default()
            },
            ..Default::default()
        };
        w.develop(Request {
            edits: Edits {
                masks: vec![mask],
                ..Default::default()
            },
            max_w: 64,
            max_h: 96,
            serial: 1,
            view: View::Edited,
            region: None,
            overlay: None,
        });
        let d = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert!(
            d.pixels[0] > t.pixels[0] + 20,
            "{} from {}",
            d.pixels[0],
            t.pixels[0]
        );
    }

    #[test]
    fn variants_come_one_per_edit_in_the_shape_of_the_crop() {
        let w = match Worker::start(|_| {}) {
            Ok(w) => w,
            Err(e) => return crate::no_card(&e),
        };
        w.set_photo(300, 200, 1, 0.0, false, [0.3f32, 0.1, 0.1].repeat(300 * 200));
        let (tx, rx) = mpsc::channel();
        let brighter = Edits {
            exposure: 1.0,
            ..Default::default()
        };
        w.variants(
            Default::default(),
            vec![Edits::default(), brighter],
            96,
            Box::new(move |t| tx.send(t).unwrap()),
        );
        let t = rx
            .recv_timeout(Duration::from_secs(60))
            .expect("an answer of the card within a minute")
            .unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!((t[1].width, t[1].height), (96, 64));
        assert_ne!(t[0].pixels, t[1].pixels, "an edit changes the picture");
    }
}
