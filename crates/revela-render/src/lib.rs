//! The GPU pipeline that develops a photo: linear Rec. 2020 in, display sRGB out.

mod alone;
use alone::Alone;
pub use alone::alone;
mod auto;
pub use auto::{Stats, auto};
mod heal;
mod oklab;
mod proof;
pub use oklab::{band_centres, oklch_to_srgb};
pub use proof::ProofLut;
#[cfg(any(test, feature = "test-end"))]
pub mod test_end;
mod worker;
pub use worker::{
    Clipped, Developed, END_WAIT, Exported, Histogram, Region, Request, Thumbnail, ThumbnailsReply, View,
    Waveform, Worker, clipped, histogram, wait_for, waveform,
};

use revela_ajustes::Edits;
use wgpu::util::DeviceExt;

#[derive(Debug, Clone)]
pub enum Error {
    /// No GPU with the needed features (Vulkan on Linux).
    NoGpu(String),
    Gpu(String),
    /// The card went (its driver started over, its memory ended), with all that was on it. To who draws it is told once it is
    /// there again; an export is told at once.
    Lost,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoGpu(e) => write!(f, "no usable GPU: {e}"),
            Error::Gpu(e) => write!(f, "GPU error: {e}"),
            Error::Lost => write!(f, "GPU error: the card was lost"),
        }
    }
}

impl std::error::Error for Error {}

/// The look the edits name, from the looks Revela brings. A look this version does not know
/// develops as none (ADR 0011).
fn chosen_look(edits: &Edits) -> Option<(&'static Edits, f32)> {
    let c = edits.look.as_ref()?;
    let look = &revela_ajustes::find_look(&c.id)?.edits;
    #[cfg(test)]
    let look = tests::OTHER_LOOK.get().unwrap_or(look);
    Some((look, c.intensity))
}

/// The look of a photo with none.
static NO_LOOK: std::sync::LazyLock<Edits> = std::sync::LazyLock::new(Edits::default);

/// The view of the whole cropped picture.
const WHOLE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// Samples per curve in the table the shader reads (`CURVE_N` there).
const CURVE_N: usize = 256;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    exposure: f32,
    orientation: u32,
    base_exposure: f32,
    scene: u32,
    crop: [f32; 4],
    angle: f32,
    turns: u32,
    mirror: u32,
    look: f32,
    canvas: [f32; 2],
    _pad: [f32; 2],
    view: [f32; 4],
    band_centres: [[f32; 4]; 2],
    to_lms: [[f32; 4]; 3],
    from_lms: [[f32; 4]; 3],
    to_lab: [[f32; 4]; 3],
    from_lab: [[f32; 4]; 3],
    // Grain (amount, size, -, -) and vignette (amount, midpoint, feather, -).
    grain: [f32; 4],
    vignette: [f32; 4],
    // Detail: (sharpening, sharpening radius, clarity, -); noise: (luminance, colour, texture,
    // dehaze); haze: the haze's light (r, g, b, -).
    detail: [f32; 4],
    noise: [f32; 4],
    haze: [f32; 4],
    // Perspective (see `Geometry::persp`); the lens (distortion coefficient, vignette amount and
    // midpoint, -); the fringes (purple, green, -, -).
    persp: [f32; 4],
    lens: [f32; 4],
    fringe: [f32; 4],
    // The masks: how many, the upright photo's size in pixels, the one shown in red (or -1).
    masks: [f32; 4],
    // The paper proof: on (1) or off (0), and the table's size along each side.
    proof: [f32; 4],
    // The person's tone and colour, then the look's.
    adjust: [Adjust; 2],
}

/// The tone and colour controls as the shader reads them (`Adjust` there).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Adjust {
    tone: [f32; 4],
    more: [f32; 4],
    colour: [f32; 4],
    hsl_hue: [[f32; 4]; 2],
    hsl_saturation: [[f32; 4]; 2],
    hsl_luminance: [[f32; 4]; 2],
    // Shadows, midtones, highlights as (hue in degrees, strength, 0, 0), then (balance, blending, 0, 0).
    grading: [[f32; 4]; 4],
}

/// `first_row`: where its four curves start in the curve table.
fn adjust(e: &Edits, first_row: u32) -> Adjust {
    let g = &e.grading;
    let t = |t: &revela_ajustes::Tint| [t.hue, t.strength, 0.0, 0.0];
    Adjust {
        tone: [e.contrast, e.highlights, e.shadows, e.whites],
        more: [e.blacks, e.temperature, e.tint, e.vibrance],
        colour: [e.saturation, e.monochrome, first_row as f32, 0.0],
        hsl_hue: halves(e.hsl.hue),
        hsl_saturation: halves(e.hsl.saturation),
        hsl_luminance: halves(e.hsl.luminance),
        grading: [
            t(&g.shadows),
            t(&g.midtones),
            t(&g.highlights),
            [g.balance, g.blending, 0.0, 0.0],
        ],
    }
}

/// A mask as the shader reads it (`Mask` there).
#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuMask {
    kind: [f32; 4],
    a: [f32; 4],
    b: [f32; 4],
    lum: [f32; 4],
    colour: [f32; 4],
    pick: [f32; 4],
    tone: [f32; 4],
    tint: [f32; 4],
    detail: [f32; 4],
    noise: [f32; 4],
}

/// Strokes and the weight they are painted over: nothing (0) or all (1), see [`revela_ajustes::raster_over`].
type Painted<'a> = (usize, &'a [revela_ajustes::Stroke]);
/// What tells one painted picture from another: the weight it is over and the key of its strokes.
type PaintedKey = (usize, u64);

/// The masks the shader develops with, in order, left out the hidden ones and those whose map is not in
/// `maps` (the names of the maps the card has, in the order of their layers): each as the shader reads
/// it, with the strokes to paint (their layer is their place in the list). The one shown in red, `overlay`, is an index into the masks of the edits; it comes back as an index into the
/// ones kept (-1 when it is hidden or there is none).
fn gpu_masks<'a>(
    edits: &'a Edits,
    maps: &[String],
    overlay: Option<usize>,
) -> (Vec<GpuMask>, Vec<Painted<'a>>, f32) {
    use revela_ajustes::Shape;
    let (mut out, mut brushes, mut shown) = (vec![], vec![], -1.0);
    for (i, m) in edits.masks.iter().enumerate().take(revela_ajustes::MAX_MASKS) {
        if !m.visible {
            continue;
        }
        let mut g = GpuMask::default();
        match &m.shape {
            Shape::Linear { start, end, invert } => {
                g.kind = [0.0, *invert as u32 as f32, 0.0, 0.0];
                g.a = [start[0], start[1], end[0], end[1]];
            }
            Shape::Radial {
                centre,
                radius,
                angle,
                feather,
                invert,
            } => {
                g.kind = [1.0, *invert as u32 as f32, 0.0, 0.0];
                g.a = [centre[0], centre[1], radius[0], radius[1]];
                g.b = [angle.to_radians(), *feather, 0.0, 0.0];
            }
            Shape::Brush { strokes } => {
                g.kind = [2.0, 0.0, brushes.len() as f32, 0.0];
                brushes.push((0, strokes.as_slice()));
            }
            Shape::Map {
                map, invert, strokes, ..
            } => {
                let Some(layer) = maps.iter().position(|m| m == map) else {
                    continue;
                };
                let painted = if strokes.is_empty() {
                    -1.0
                } else {
                    brushes.len() as f32
                };
                g.kind = [3.0, *invert as u32 as f32, painted, layer as f32];
                if !strokes.is_empty() {
                    brushes.extend([(0, strokes.as_slice()), (1, strokes.as_slice())]);
                }
            }
        }
        if let Some(l) = &m.luminance {
            g.lum = [1.0, l.from, l.to, l.smooth];
        }
        if let Some(c) = &m.colour {
            g.colour = [1.0, c.tolerance, 0.0, 0.0];
            g.pick = [c.colour[0], c.colour[1], c.colour[2], 0.0];
        }
        let a = &m.adjust;
        g.tone = [a.exposure, a.contrast, a.highlights, a.shadows];
        g.tint = [a.temperature, a.tint, a.saturation, 0.0];
        g.detail = [a.sharpening, a.clarity, a.texture, a.dehaze];
        g.noise = [a.noise, 0.0, 0.0, 0.0];
        if overlay == Some(i) {
            shown = out.len() as f32;
        }
        out.push(g);
    }
    (out, brushes, shown)
}

/// How many brush pictures (8 bits) the renderer keeps painted, two per mask a photo may carry (our own design: at the brush's picture size they are a few megabytes each).
const BRUSH_CACHE: usize = revela_ajustes::MAX_MASKS * 2;

/// The brush pictures already painted, and the picture of all the strokes but the last of the
/// brush that was painted last (so a stroke that grows is painted over it, not from the start), one for
/// each weight they are painted over.
#[derive(Default)]
struct BrushCache {
    uses: u64,
    /// (key, last use, weights 0 to 255)
    pictures: Vec<(PaintedKey, u64, std::sync::Arc<Vec<u8>>)>,
    base: [Option<(u64, std::sync::Arc<Vec<f32>>)>; 2],
}

/// The brushes' pictures as the card holds them: one layer for each brush mask, and which strokes each
/// layer was painted from, so a layer is sent again only when its strokes change.
struct BrushLayers {
    size: (u32, u32),
    keys: Vec<Option<PaintedKey>>,
    texture: wgpu::Texture,
}

/// The brush layers the card is given room for at a time, a few more than asked, so one more brush does not
/// make the texture again.
const LAYER_STEP: usize = 4;

/// The maps on the card: their names, in the order of the layers of the texture.
struct MapLayers {
    ids: Vec<String>,
    view: wgpu::TextureView,
}

/// A layer of `map` for each level of its texture: the map, then each half the size of the one before,
/// a place the mean of the four it covers.
fn map_levels(map: &revela_ajustes::Map, levels: u32) -> Vec<Vec<u8>> {
    let mut out = vec![map.values.clone()];
    let (mut w, mut h) = (map.width as usize, map.height as usize);
    for _ in 1..levels {
        let from = out.last().expect("the map");
        let (sw, sh) = ((w / 2).max(1), (h / 2).max(1));
        let at = |x: usize, y: usize| u32::from(from[y.min(h - 1) * w + x.min(w - 1)]);
        let small = (0..sw * sh).map(|i| {
            let (x, y) = (i % sw * 2, i / sw * 2);
            ((at(x, y) + at(x + 1, y) + at(x, y + 1) + at(x + 1, y + 1) + 2) / 4) as u8
        });
        let small = small.collect();
        out.push(small);
        (w, h) = (sw, sh);
    }
    out
}

fn halves(v: [f32; 8]) -> [[f32; 4]; 2] {
    [[v[0], v[1], v[2], v[3]], [v[4], v[5], v[6], v[7]]]
}

/// The GPU and the develop pipeline, owned by the render thread.
pub struct Renderer(Alone<Card>);

impl std::ops::Deref for Renderer {
    type Target = Card;
    fn deref(&self) -> &Card {
        &self.0
    }
}

pub struct Card {
    by_processor: bool,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    /// The same pass writing 16-bit floats, for export at 16 bits.
    pipeline16: wgpu::ComputePipeline,
    mip: wgpu::ComputePipeline,
    /// The healing pass (see [`heal`]) and the copies of the photo it made.
    heal: wgpu::ComputePipeline,
    healed: std::sync::Mutex<Option<heal::Healed>>,
    /// The first error of the card nobody has been told of yet (see [`Renderer::check`]).
    wrong: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    lost: std::sync::Arc<std::sync::atomic::AtomicBool>,
    sampler: wgpu::Sampler,
    /// The brushes' pictures, painted again only when a stroke changes (see [`BrushCache`]), and the
    /// card's copy of them.
    brushes: std::sync::Mutex<BrushCache>,
    layers: std::sync::Mutex<Option<BrushLayers>>,
    maps: std::sync::Mutex<MapLayers>,
    /// The paper proof's table on the card, when there is one, and the empty one the shader is given when
    /// there is none.
    proof: std::sync::Mutex<Option<proof::ProofGpu>>,
    no_proof: wgpu::TextureView,
}

/// A photo uploaded to the GPU: linear Rec. 2020, half floats.
pub struct Source {
    texture: Alone<wgpu::Texture>,
    /// Tells this photo from another, for the copies the healing keeps.
    id: u64,
    /// Size of the stored pixels.
    pub width: u32,
    pub height: u32,
    /// EXIF orientation (1 to 8) the pixels still need.
    pub orientation: u8,
    /// Stops the file asks to add before the base curve.
    pub base_exposure: f32,
    /// The colour of the haze's light, for dehaze (see [`haze_light`]).
    pub haze: [f32; 3],
    /// What Auto reads (see [`auto`]), measured on upload.
    pub stats: Stats,
    /// Scene light (a RAW): the base curve applies. Otherwise the picture was already made
    /// for a screen and only the person's edits change it.
    pub scene: bool,
    /// A small grey copy, upright, for finding straight lines (see [`Source::lines`]).
    grey: (usize, usize, Vec<f32>),
}

/// The long side of the grey picture the lines are found in (our own design: enough for the
/// edges of a building, small enough to answer at once).
const LINES_BOX: usize = 640;

/// `rgb` (linear, `width` × `height`, stored orientation) as a grey picture of at most
/// [`LINES_BOX`] on its long side, upright, in a perceptual scale (the 1/2.2 power of the
/// luminance, so a shadow edge and a highlight edge count alike).
fn small_grey(width: u32, height: u32, orientation: u8, rgb: &[f32]) -> (usize, usize, Vec<f32>) {
    let (w, h) = (width as usize, height as usize);
    let k = w.max(h).div_ceil(LINES_BOX).max(1);
    let (sw, sh) = ((w / k).max(1), (h / k).max(1));
    let mut stored = vec![0.0f32; sw * sh];
    for y in 0..sh {
        for x in 0..sw {
            let (mut sum, mut n) = (0.0f32, 0.0f32);
            for (yy, xx) in (y * k..((y + 1) * k).min(h))
                .flat_map(|yy| (x * k..((x + 1) * k).min(w)).map(move |xx| (yy, xx)))
            {
                let c = &rgb[(yy * w + xx) * 3..][..3];
                sum += c[0] * 0.2627 + c[1] * 0.6780 + c[2] * 0.0593;
                n += 1.0;
            }
            stored[y * sw + x] = (sum / n).clamp(0.0, 1.0).powf(1.0 / 2.2);
        }
    }
    let (uw, uh) = if orientation >= 5 { (sh, sw) } else { (sw, sh) };
    let mut out = vec![0.0f32; uw * uh];
    for y in 0..uh {
        for x in 0..uw {
            let (u, v) = ((x as f32 + 0.5) / uw as f32, (y as f32 + 0.5) / uh as f32);
            // as `stored` in develop.wgsl
            let (a, b) = match orientation {
                2 => (1.0 - u, v),
                3 => (1.0 - u, 1.0 - v),
                4 => (u, 1.0 - v),
                5 => (v, u),
                6 => (v, 1.0 - u),
                7 => (1.0 - v, 1.0 - u),
                8 => (1.0 - v, u),
                _ => (u, v),
            };
            out[y * uw + x] =
                stored[((b * sh as f32) as usize).min(sh - 1) * sw + ((a * sw as f32) as usize).min(sw - 1)];
        }
    }
    (uw, uh, out)
}

impl Source {
    /// The straight segments found in the photo, in parts of the upright picture, longest first.
    pub fn lines(&self) -> Vec<revela_ajustes::Segment> {
        revela_ajustes::detect_lines(&self.grey.2, self.grey.0, self.grey.1)
    }

    /// Where a correction at `points` (parts of the upright picture) of diameter `size` should copy
    /// from: the most alike place near it, found on the small grey picture (see [`revela_ajustes::find_source`]).
    pub fn heal_source(&self, points: &[[f32; 2]], size: f32) -> Option<[f32; 2]> {
        revela_ajustes::find_source((self.grey.0, self.grey.1, &self.grey.2), points, size)
    }

    /// Size of the upright picture.
    pub fn upright(&self) -> (u32, u32) {
        if self.orientation >= 5 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }

    /// The upright picture shrunk to fit in `max_w` × `max_h`, never enlarged.
    pub fn fit(&self, max_w: u32, max_h: u32) -> (u32, u32) {
        self.fit_crop(&revela_ajustes::Crop::default(), max_w, max_h)
    }

    /// The cropped picture shrunk to fit in `max_w` × `max_h`, never enlarged.
    pub fn fit_crop(&self, crop: &revela_ajustes::Crop, max_w: u32, max_h: u32) -> (u32, u32) {
        let (uw, uh) = self.upright();
        let (w, h) = crop.size(uw, uh);
        let (w, h) = (w.max(1.0) as f64, h.max(1.0) as f64);
        let k = (max_w as f64 / w).min(max_h as f64 / h).min(1.0);
        (((w * k).round() as u32).max(1), ((h * k).round() as u32).max(1))
    }
}

/// Vulkan only (1.1 is the minimum): without it wgpu falls back to OpenGL, and on Mesa's software
/// OpenGL (llvmpipe: a virtual machine, a container) the develop shader gives a black picture.
fn instance_descriptor() -> wgpu::InstanceDescriptor {
    wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    }
}

/// Of the devices that Vulkan lists, the one to draw with: the first that is a card, or else the first of all. Mesa's
/// Vulkan by the processor is in the list like any other, and wgpu takes the first of it whatever that is.
fn cards_first<A>(listed: Vec<A>, kind: impl Fn(&A) -> wgpu::DeviceType) -> Option<A> {
    listed
        .into_iter()
        .min_by_key(|a| kind(a) == wgpu::DeviceType::Cpu)
}

impl Renderer {
    /// True when there is no card, and Vulkan draws by the processor: all works, many times slower.
    pub fn by_processor(&self) -> bool {
        self.by_processor
    }

    pub fn new() -> Result<Self, Error> {
        let r = Renderer(Self::connect()?.into());
        r.check()?;
        Ok(r)
    }

    fn connect() -> Result<Card, Error> {
        let _alone = alone();
        let instance = wgpu::Instance::new(instance_descriptor());
        // not in the flows of the window: the program lets the driver go with its last one
        #[cfg(test)]
        test_end::keep_loaded(&instance);
        let listed = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let adapter = match cards_first(listed, |a| a.get_info().device_type) {
            Some(adapter) => adapter,
            // it says why there is none
            None => pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .map_err(|e| Error::NoGpu(e.to_string()))?,
        };
        let by_processor = adapter.get_info().device_type == wgpu::DeviceType::Cpu;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            // The card's own limits: photos are larger than the portable default of 8192 pixels.
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .map_err(|e| Error::NoGpu(e.to_string()))?;
        #[cfg(any(test, feature = "test-end"))]
        test_end::leave_before_the_driver();
        // wgpu ends the thread at an error nobody takes; here it is kept for whoever asked for the work
        let wrong = std::sync::Arc::new(std::sync::Mutex::new(None));
        let kept = wrong.clone();
        device.on_uncaptured_error(std::sync::Arc::new(move |e: wgpu::Error| {
            kept.lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert(e.to_string());
        }));
        let lost = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gone = lost.clone();
        device.set_device_lost_callback(move |_, _| gone.store(true, std::sync::atomic::Ordering::Relaxed));
        let make = |source: String, label: &str| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let wgsl = include_str!("develop.wgsl");
        let pipeline = make(wgsl.to_owned(), "develop");
        let pipeline16 = make(wgsl.replace("rgba8unorm", "rgba16float"), "develop16");
        let mip = make(include_str!("mip.wgsl").to_owned(), "mip");
        let heal = make(include_str!("heal.wgsl").to_owned(), "heal");
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let no_proof = proof::blank(&device);
        let maps = MapLayers {
            ids: vec![],
            view: map_texture(&device, 1, 1, 1).create_view(&ARRAY),
        }
        .into();
        Ok(Card {
            by_processor,
            wrong,
            lost,
            maps,
            device,
            queue,
            pipeline,
            pipeline16,
            mip,
            heal,
            healed: Default::default(),
            sampler,
            brushes: Default::default(),
            layers: Default::default(),
            proof: Default::default(),
            no_proof,
        })
    }

    /// The card is gone for this renderer: only a new one draws again.
    pub(crate) fn lost(&self) -> bool {
        self.lost.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the card did all it was asked since the last time this was called: a full card, or anything it
    /// refused, is an error here. What was being kept for the next picture may be the very thing that was not
    /// made, and goes.
    pub(crate) fn check(&self) -> Result<(), Error> {
        let wrong = self.wrong.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(wrong) = wrong else { return Ok(()) };
        *self.layers.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.healed.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Err(Error::Gpu(wrong))
    }

    /// Uploads linear Rec. 2020 RGB (three f32 per pixel, row by row), with its mipmaps (each
    /// level half the one above, down to one pixel) made on the GPU: the view samples the level
    /// that matches its own size, and the detail controls take their wide averages from them.
    pub fn upload(&self, width: u32, height: u32, orientation: u8, rgb: &[f32]) -> Source {
        let rgba: Vec<half::f16> = rgb
            .chunks_exact(3)
            .flat_map(|c| [c[0], c[1], c[2], 1.0].map(half::f16::from_f32))
            .collect();
        let levels = 32 - width.max(height).max(1).leading_zeros();
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("photo"),
            size,
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        self.queue.write_texture(
            texture.as_image_copy(),
            bytemuck::cast_slice(&rgba),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 8),
                rows_per_image: Some(height),
            },
            size,
        );
        let mut enc = self.device.create_command_encoder(&Default::default());
        self.mipmaps(&mut enc, &texture, width, height);
        self.queue.submit([enc.finish()]);
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Source {
            texture: texture.into(),
            id,
            width,
            height,
            orientation,
            base_exposure: 0.0,
            scene: false,
            haze: haze_light(width, height, rgb),
            stats: Stats::measure(width, height, rgb),
            grey: small_grey(width, height, orientation, rgb),
        }
    }

    /// Gives the card the maps the masks of the photo name, all of one size, in place of those it had; on an
    /// error it has none. A name is one map's for ever (the hash of its file): the same names again send
    /// nothing. A mask whose map is not here does nothing.
    pub fn set_maps(&self, maps: &[(String, std::sync::Arc<revela_ajustes::Map>)]) -> Result<(), Error> {
        let size = maps.first().map_or((1, 1), |(_, m)| (m.width, m.height));
        let mut held = self.maps.lock().unwrap_or_else(|e| e.into_inner());
        if held.ids.iter().eq(maps.iter().map(|m| &m.0)) {
            return Ok(());
        }
        let (w, h) = size;
        // the ones before leave the card first
        held.ids.clear();
        held.view = map_texture(&self.device, 1, 1, 1).create_view(&ARRAY);
        if maps.iter().any(|(_, m)| {
            (m.width, m.height) != size || m.values.len() != w as usize * h as usize || m.values.is_empty()
        }) {
            return Err(Error::Gpu("the maps are not of one size".into()));
        }
        self.check()?;
        let texture = map_texture(&self.device, w, h, maps.len().max(1) as u32);
        self.check()?;
        for (layer, (_, map)) in maps.iter().enumerate() {
            for (level, bytes) in map_levels(map, texture.mip_level_count()).iter().enumerate() {
                let (w, h) = ((w >> level).max(1), (h >> level).max(1));
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: level as u32,
                        origin: wgpu::Origin3d {
                            x: 0,
                            y: 0,
                            z: layer as u32,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    bytes,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(w),
                        rows_per_image: Some(h),
                    },
                    wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        let view = texture.create_view(&ARRAY);
        self.check()?;
        *held = MapLayers {
            ids: maps.iter().map(|m| m.0.clone()).collect(),
            view,
        };
        Ok(())
    }

    /// Develops the photo upright at `w` × `h` (see [`Source::fit`]) and reads it back: RGBA,
    /// 8 bits, sRGB, row by row.
    pub fn develop(&self, src: &Source, edits: &Edits, w: u32, h: u32) -> Result<Vec<u8>, Error> {
        self.run(src, edits, chosen_look(edits), WHOLE, w, h, false)
    }

    /// As [`Renderer::develop`], with `look` at `intensity` in place of the look the edits name:
    /// for a look that is not among those Revela brings, such as one being drawn.
    pub fn develop_with_look(
        &self,
        src: &Source,
        edits: &Edits,
        look: &Edits,
        intensity: f32,
        w: u32,
        h: u32,
    ) -> Result<Vec<u8>, Error> {
        self.run(src, edits, Some((look, intensity)), WHOLE, w, h, false)
    }

    /// As [`Renderer::develop`], but only `view` of the cropped picture (x, y, width, height, in
    /// parts of it) fills the `w` × `h` output: the zoomed-in view.
    pub fn develop_region(
        &self,
        src: &Source,
        edits: &Edits,
        view: [f32; 4],
        w: u32,
        h: u32,
    ) -> Result<Vec<u8>, Error> {
        self.run_with(src, edits, chosen_look(edits), view, None, true, w, h, false)
    }

    /// Whether a paper proof is set.
    pub fn proofing(&self) -> bool {
        self.proof.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Puts the paper proof on the pictures the view asks for (`develop_region`, `develop_overlay`) from now
    /// on, or takes it off with `None`. Thumbnails, the scopes' pictures and the export never have it.
    pub fn set_proof(&self, lut: Option<&ProofLut>) {
        *self.proof.lock().unwrap_or_else(|e| e.into_inner()) =
            lut.map(|l| proof::upload(&self.device, &self.queue, l));
    }

    /// As [`Renderer::develop`], at 16 bits a channel (for export).
    pub fn develop16(&self, src: &Source, edits: &Edits, w: u32, h: u32) -> Result<Vec<u16>, Error> {
        let bytes = self.run(src, edits, chosen_look(edits), WHOLE, w, h, true)?;
        Ok(bytes
            .chunks_exact(2)
            .map(|b| {
                (half::f16::from_le_bytes([b[0], b[1]]).to_f32().clamp(0.0, 1.0) * 65535.0).round() as u16
            })
            .collect())
    }

    /// As [`Renderer::develop_region`], with the mask at `mask` of the edits shown in red over the
    /// picture (nothing shows for a hidden one).
    pub fn develop_overlay(
        &self,
        src: &Source,
        edits: &Edits,
        view: [f32; 4],
        mask: usize,
        w: u32,
        h: u32,
    ) -> Result<Vec<u8>, Error> {
        self.run_with(
            src,
            edits,
            chosen_look(edits),
            view,
            Some(mask),
            true,
            w,
            h,
            false,
        )
    }

    /// The colour of the photo at `p` (parts of the upright picture), linear Rec. 2020: the average
    /// of a block of about a two-hundredth of the long side, so a grain of noise does not decide it.
    pub fn pick(&self, src: &Source, p: [f32; 2]) -> Result<[f32; 3], Error> {
        let levels = src.texture.mip_level_count();
        let level = ((src.width.max(src.height) as f32 / PICK_BLOCKS)
            .log2()
            .floor()
            .max(0.0) as u32)
            .min(levels - 1);
        let (w, h) = ((src.width >> level).max(1), (src.height >> level).max(1));
        let s = stored_point(src.orientation, p);
        let (x, y) = (
            ((s[0] * w as f32) as u32).min(w - 1),
            ((s[1] * h as f32) as u32).min(h - 1),
        );
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pick"),
            size: wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &src.texture,
                mip_level: level,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT),
                    rows_per_image: Some(1),
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([enc.finish()]);
        let slice = readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| Error::Gpu(e.to_string()))?;
        self.check()?;
        let data = slice.get_mapped_range().map_err(|e| Error::Gpu(e.to_string()))?;
        let at = |i: usize| half::f16::from_le_bytes([data[i * 2], data[i * 2 + 1]]).to_f32();
        Ok([at(0), at(1), at(2)])
    }

    /// The weights of the brush strokes on a `w` × `h` picture, 8 bits, from the cache when they were
    /// painted already, or painted over the picture of the strokes before the last one.
    fn brush_layer(
        &self,
        (ground, strokes): Painted,
        w: u32,
        h: u32,
    ) -> (PaintedKey, std::sync::Arc<Vec<u8>>) {
        let key = (ground, revela_ajustes::raster_key(strokes, w, h));
        let mut cache = self.brushes.lock().unwrap_or_else(|e| e.into_inner());
        cache.uses += 1;
        let used = cache.uses;
        if let Some(e) = cache.pictures.iter_mut().find(|e| e.0 == key) {
            e.1 = used;
            return (key, e.2.clone());
        }
        let (rest, last) = match strokes.split_last() {
            Some((last, rest)) => (rest, Some(last)),
            None => (strokes, None),
        };
        let base_key = revela_ajustes::raster_key(rest, w, h);
        let base = match &cache.base[ground] {
            Some((k, b)) if *k == base_key => b.clone(),
            _ => {
                let b = std::sync::Arc::new(revela_ajustes::raster_over(ground as f32, rest, w, h));
                cache.base[ground] = Some((base_key, b.clone()));
                b
            }
        };
        let mut picture = base.as_ref().clone();
        if let Some(last) = last {
            revela_ajustes::paint(&mut picture, w, h, last);
        }
        let bytes = std::sync::Arc::new(
            picture
                .iter()
                .map(|v| (v * 255.0).round() as u8)
                .collect::<Vec<_>>(),
        );
        if cache.pictures.len() >= BRUSH_CACHE
            && let Some(oldest) = cache
                .pictures
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.1)
                .map(|(i, _)| i)
        {
            cache.pictures.swap_remove(oldest);
        }
        cache.pictures.push((key, used, bytes.clone()));
        (key, bytes)
    }

    /// The card's copy of the brushes' pictures, with each layer made current (a layer is sent only when the
    /// strokes it holds are not the ones asked for), as a view over the array.
    fn brush_view(&self, brushes: &[Painted], size: (u32, u32)) -> wgpu::TextureView {
        let mut held = self.layers.lock().unwrap_or_else(|e| e.into_inner());
        let wanted = brushes.len().max(1);
        if held
            .as_ref()
            .is_none_or(|l| l.size != size || l.keys.len() < wanted)
        {
            let layers = wanted.next_multiple_of(LAYER_STEP);
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("brushes"),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: layers as u32,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            *held = Some(BrushLayers {
                size,
                keys: vec![None; layers],
                texture,
            });
        }
        let l = held.as_mut().expect("made above");
        for (slot, strokes) in brushes.iter().enumerate() {
            let (key, bytes) = self.brush_layer(*strokes, size.0, size.1);
            if l.keys[slot] != Some(key) {
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &l.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d {
                            x: 0,
                            y: 0,
                            z: slot as u32,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &bytes,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(size.0),
                        rows_per_image: Some(size.1),
                    },
                    wgpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                );
                l.keys[slot] = Some(key);
            }
        }
        l.texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        })
    }

    /// `look`: the look's edits and its intensity, 0 to 1.
    #[allow(clippy::too_many_arguments)] // the develop's inputs, each used once
    fn run(
        &self,
        src: &Source,
        edits: &Edits,
        look: Option<(&Edits, f32)>,
        view: [f32; 4],
        w: u32,
        h: u32,
        sixteen: bool,
    ) -> Result<Vec<u8>, Error> {
        self.run_with(src, edits, look, view, None, false, w, h, sixteen)
    }

    /// `overlay`: the mask shown in red, if any. `screen`: the picture is for the screen, so the paper proof
    /// (if one is set) is on it.
    #[allow(clippy::too_many_arguments)] // the develop's inputs, each used once
    fn run_with(
        &self,
        src: &Source,
        edits: &Edits,
        look: Option<(&Edits, f32)>,
        view: [f32; 4],
        overlay: Option<usize>,
        screen: bool,
        w: u32,
        h: u32,
        sixteen: bool,
    ) -> Result<Vec<u8>, Error> {
        let (pipeline, format, px) = match sixteen {
            false => (&self.pipeline, wgpu::TextureFormat::Rgba8Unorm, 4),
            true => (&self.pipeline16, wgpu::TextureFormat::Rgba16Float, 8),
        };
        let out = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("developed"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        // shortcut: derived again for every develop (microseconds); keep it in the Renderer if profiles ever show it.
        let ok = oklab::matrices();
        let (look_edits, intensity) = look.unwrap_or((&NO_LOOK, 0.0));
        let intensity = intensity.clamp(0.0, 1.0);
        let (uw, uh) = src.upright();
        let geometry = revela_ajustes::Geometry::new(&edits.crop, edits.lens.distortion, uw, uh);
        let (map_ids, map_view) = {
            let held = self.maps.lock().unwrap_or_else(|e| e.into_inner());
            (held.ids.clone(), held.view.clone())
        };
        let (masks, brushes, shown) = gpu_masks(edits, &map_ids, overlay);
        let proof = self
            .proof
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .filter(|_| screen);
        let params = Params {
            exposure: edits.exposure,
            orientation: src.orientation as u32,
            base_exposure: src.base_exposure,
            scene: src.scene as u32,
            look: intensity,
            crop: edits.crop.rect,
            angle: edits.crop.angle.to_radians(),
            turns: edits.crop.turns as u32 % 4,
            mirror: edits.crop.mirror as u32,
            canvas: [geometry.canvas.0, geometry.canvas.1],
            _pad: [0.0; 2],
            view,
            band_centres: halves(oklab::band_centres()),
            to_lms: ok.to_lms,
            from_lms: ok.from_lms,
            to_lab: ok.to_lab,
            from_lab: ok.from_lab,
            grain: [edits.grain.amount, edits.grain.size, 0.0, 0.0],
            vignette: [
                edits.vignette.amount,
                edits.vignette.midpoint,
                edits.vignette.feather,
                0.0,
            ],
            detail: [
                edits.detail.sharpening,
                edits.detail.radius,
                edits.detail.clarity,
                0.0,
            ],
            noise: [
                edits.detail.noise,
                edits.detail.colour_noise,
                edits.detail.texture,
                edits.detail.dehaze,
            ],
            haze: [src.haze[0], src.haze[1], src.haze[2], 0.0],
            persp: geometry.persp,
            lens: [geometry.k1, edits.lens.vignette, edits.lens.midpoint, 0.0],
            fringe: [edits.lens.purple, edits.lens.green, 0.0, 0.0],
            masks: [masks.len() as f32, uw as f32, uh as f32, shown],
            proof: match &proof {
                Some(p) => [1.0, p.size as f32, 0.0, 0.0],
                None => [0.0; 4],
            },
            adjust: [adjust(edits, 0), adjust(look_edits, 4)],
        };
        let uniform = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("params"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let (c, l) = (&edits.curves, &look_edits.curves);
        let table: Vec<f32> = [
            &c.all, &c.red, &c.green, &c.blue, &l.all, &l.red, &l.green, &l.blue,
        ]
        .iter()
        .flat_map(|c| c.sample(CURVE_N))
        .collect();
        let curves = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("curves"),
            contents: bytemuck::cast_slice(&table),
            usage: wgpu::BufferUsages::STORAGE,
        });
        // The masks (one empty one when there are none: a buffer cannot be empty) and the brushes'
        // pictures, one layer each (one empty layer when there are none).
        let none = [GpuMask::default()];
        let mask_buffer = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("masks"),
            contents: bytemuck::cast_slice(if masks.is_empty() { &none[..] } else { &masks[..] }),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let (bw, bh) = revela_ajustes::raster_size((uw, uh));
        let brush_view = self.brush_view(&brushes, (bw, bh));
        // the photo with its corrections, when it has any: everything after reads that
        let healed = self.healed(src, &edits.healing);
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &healed
                            .as_ref()
                            .unwrap_or(&src.texture)
                            .create_view(&Default::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&out.create_view(&Default::default())),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: curves.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: mask_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(&brush_view),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::TextureView(
                        proof.as_ref().map_or(&self.no_proof, |p| &p.view),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: wgpu::BindingResource::TextureView(&map_view),
                },
            ],
        });
        let row = (w * px).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: (row * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
        }
        enc.copy_texture_to_buffer(
            out.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([enc.finish()]);
        let slice = readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| Error::Gpu(e.to_string()))?;
        self.check()?;
        let data = slice.get_mapped_range().map_err(|e| Error::Gpu(e.to_string()))?;
        let mut pixels = Vec::with_capacity((w * h * px) as usize);
        for r in data.chunks(row as usize).take(h as usize) {
            pixels.extend_from_slice(&r[..(w * px) as usize]);
        }
        Ok(pixels)
    }
}

const ARRAY: wgpu::TextureViewDescriptor = wgpu::TextureViewDescriptor {
    label: Some("maps"),
    format: None,
    dimension: Some(wgpu::TextureViewDimension::D2Array),
    usage: None,
    aspect: wgpu::TextureAspect::All,
    base_mip_level: 0,
    mip_level_count: None,
    base_array_layer: 0,
    array_layer_count: None,
};

/// An array of `layers` maps of one size, with all their mipmaps.
fn map_texture(device: &wgpu::Device, width: u32, height: u32, layers: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("maps"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: layers,
        },
        mip_level_count: 32 - width.max(height).leading_zeros(),
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

/// How many blocks across the long side the colour picker averages (our own design: a block is
/// about a two-hundredth of the photo, wide enough to average grain, small enough to stay on one thing).
const PICK_BLOCKS: f32 = 200.0;

/// Where a point of the upright picture lies in the stored pixels (the same as `stored` in the shader).
fn stored_point(orientation: u8, p: [f32; 2]) -> [f32; 2] {
    let [u, v] = p;
    match orientation {
        2 => [1.0 - u, v],
        3 => [1.0 - u, 1.0 - v],
        4 => [u, 1.0 - v],
        5 => [v, u],
        6 => [v, 1.0 - u],
        7 => [1.0 - v, 1.0 - u],
        8 => [1.0 - v, u],
        _ => p,
    }
}

/// The light of the haze, as the dark channel prior has it (He, Sun, Tang, CVPR 2009): where the
/// haze is thickest, even the darkest channel is bright. The photo is cut in blocks of about
/// 1/64 of its long side (our own size), and the average colour of the block whose darkest pixel
/// channel is the highest is the haze's light.
fn haze_light(width: u32, height: u32, rgb: &[f32]) -> [f32; 3] {
    let b = (width.max(height) / 64).max(1) as usize;
    let (w, h) = (width as usize, height as usize);
    let nx = w.div_ceil(b);
    let blocks = nx * h.div_ceil(b);
    let mut low = vec![f32::MAX; blocks];
    let mut sum = vec![[0.0f64; 4]; blocks];
    for (i, c) in rgb.chunks_exact(3).enumerate() {
        let k = (i / w) / b * nx + (i % w) / b;
        low[k] = low[k].min(c[0].min(c[1]).min(c[2]));
        let s = &mut sum[k];
        s[0] += c[0] as f64;
        s[1] += c[1] as f64;
        s[2] += c[2] as f64;
        s[3] += 1.0;
    }
    let k = (0..blocks)
        .max_by(|&a, &b| low[a].total_cmp(&low[b]))
        .unwrap_or(0);
    let s = sum[k];
    let n = s[3].max(1.0);
    [0, 1, 2].map(|j| ((s[j] / n) as f32).max(1e-3))
}

/// What a test does with no card: it fails, unless the environment says this machine has none on purpose;
/// then it is skipped, and says so. An error of any other kind is a card that failed, and fails the test.
#[cfg(test)]
fn no_card(e: &Error) {
    assert!(matches!(e, Error::NoGpu(_)), "not for want of a card: {e}");
    assert!(
        std::env::var_os("REVELA_TESTS_WITHOUT_CARD").is_some(),
        "this test needs a card: {e}"
    );
    // not by `eprintln!`: what that says of a test that passes is not shown
    let _ = std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!("skipped, this machine has no card: {e}\n"),
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_test_program_that_used_the_card_ends_before_the_driver_is_taken_down() {
        crate::test_end::alone("tests::ends");
    }

    #[test]
    #[ignore = "run by a_test_program_that_used_the_card_ends_before_the_driver_is_taken_down"]
    fn ends() {
        crate::test_end::abort_if_the_driver_is_taken_down();
        if let Err(e) = super::Renderer::new() {
            super::no_card(&e);
            // nothing was loaded to be taken down
            crate::test_end::leave_before_the_driver();
        }
    }

    #[test]
    fn the_driver_stays_loaded_between_two_tests() {
        crate::test_end::alone("tests::stays_loaded");
    }

    #[test]
    #[ignore = "run by the_driver_stays_loaded_between_two_tests"]
    fn stays_loaded() {
        let Some(r) = renderer() else { return };
        drop(r);
        let there = std::fs::read_to_string("/proc/self/maps").unwrap();
        assert!(there.contains("libvulkan.so"));
    }

    use super::*;

    /// What NVIDIA's driver may spin at for ever (620.85.02): several connections made and closed at the same moment.
    #[test]
    fn many_connections_open_and_close_at_once() {
        let Some(_) = renderer() else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        for _ in 0..8 {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for _ in 0..3 {
                    let r = Renderer::new().unwrap();
                    let src = r.upload(64, 64, 1, &[0.2; 64 * 64 * 3]);
                    r.develop(&src, &Edits::default(), 32, 32).unwrap();
                }
                tx.send(()).unwrap();
            });
        }
        for _ in 0..8 {
            rx.recv_timeout(std::time::Duration::from_secs(60))
                .expect("a connection made or closed within a minute");
        }
    }

    /// While one is made or closed, the others wait; to draw, nobody does.
    #[test]
    fn a_connection_is_made_and_closed_alone() {
        let Some(r) = renderer() else { return };
        let src = r.upload(64, 64, 1, &[0.2; 64 * 64 * 3]);
        let one = crate::alone();
        let (tx, drawn) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            r.develop(&src, &Edits::default(), 32, 32).unwrap();
            tx.send((r, src)).unwrap();
        });
        // far longer than a drawing takes
        let (r, src) = drawn
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("drawing waits for nobody");
        let (tx, made) = std::sync::mpsc::channel();
        let makes = std::thread::spawn(move || {
            let r = Renderer::new();
            // told before it is closed, which waits too
            tx.send(()).unwrap();
            drop(r);
        });
        let closes = std::thread::spawn(move || drop(r));
        let lets_the_photo_go = std::thread::spawn(move || drop(src));
        // either takes far less with nobody in its way
        std::thread::sleep(std::time::Duration::from_secs(2));
        assert_eq!(
            [
                made.try_recv().is_ok(),
                closes.is_finished(),
                lets_the_photo_go.is_finished()
            ],
            [false; 3]
        );
        drop(one);
        for t in [makes, closes, lets_the_photo_go] {
            t.join().unwrap();
        }
    }

    #[test]
    fn only_vulkan_is_asked_for() {
        assert_eq!(super::instance_descriptor().backends, wgpu::Backends::VULKAN);
    }

    fn renderer() -> Option<Renderer> {
        match Renderer::new() {
            Ok(r) => Some(r),
            Err(e) => {
                crate::no_card(&e);
                None
            }
        }
    }

    fn encode(v: f32) -> u8 {
        let e = if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (e.clamp(0.0, 1.0) * 255.0).round() as u8
    }

    fn grey(r: &Renderer, v: f32, edits: &Edits) -> u8 {
        let src = r.upload(1, 1, 1, &[v, v, v]);
        let px = r.develop(&src, edits, 1, 1).unwrap();
        assert!(
            px[0].abs_diff(px[1]) <= 1 && px[1].abs_diff(px[2]) <= 1,
            "a grey stays grey: {px:?}"
        );
        px[0]
    }

    #[test]
    fn neutral_edits_only_encode_to_srgb() {
        let Some(r) = renderer() else { return };
        for v in [0.0, 0.01, 0.18, 0.5, 1.0] {
            assert!(
                grey(&r, v, &Edits::default()).abs_diff(encode(v)) <= 1,
                "value {v}"
            );
        }
    }

    /// A table of `n` samples a side that turns each colour into `f(rgb)`, flagged when `f` says so.
    fn table(n: u32, f: impl Fn([f32; 3]) -> ([f32; 3], bool)) -> ProofLut {
        let at = |i: u32| i as f32 / (n - 1) as f32;
        let texels = (0..n * n * n)
            .map(|i| {
                let (rgb, out) = f([at(i % n), at(i / n % n), at(i / (n * n))]);
                [rgb[0], rgb[1], rgb[2], out as u8 as f32]
            })
            .collect();
        ProofLut { size: n, texels }
    }

    #[test]
    fn the_paper_proof_goes_through_the_table_on_the_screen_only_and_the_scopes_do_not_see_it() {
        let Some(r) = renderer() else { return };
        let src = r.upload(2, 1, 1, &[0.18, 0.18, 0.18, 1.0, 0.0, 0.0]);
        let plain = r.develop(&src, &Edits::default(), 2, 1).unwrap();
        // blue and green swapped, and a flag for strong red
        r.set_proof(Some(&table(9, |[r, g, b]| ([r, b, g], r > 0.9 && g < 0.1))));
        assert!(r.proofing());
        let on = r.develop_region(&src, &Edits::default(), WHOLE, 2, 1).unwrap();
        let grey_in = plain[0];
        assert!(
            on[0].abs_diff(grey_in) <= 1 && on[1].abs_diff(grey_in) <= 1 && on[2].abs_diff(grey_in) <= 1,
            "a grey passes: {on:?}"
        );
        let marked = (0.46_f32 * 255.0).round() as u8;
        assert!(
            on[4..7].iter().all(|v| v.abs_diff(marked) <= 1),
            "the red beyond the paper is the middle grey: {:?}",
            &on[4..7]
        );
        assert_eq!(
            r.develop(&src, &Edits::default(), 2, 1).unwrap(),
            plain,
            "the unproofed develop is untouched"
        );
        // the table's own colours: green and blue change places
        let g = r.upload(1, 1, 1, &[0.0, 0.5, 0.0]);
        let (before, after) = (
            r.develop(&g, &Edits::default(), 1, 1).unwrap(),
            r.develop_region(&g, &Edits::default(), WHOLE, 1, 1).unwrap(),
        );
        assert!(
            after[2].abs_diff(before[1]) <= 2 && after[1].abs_diff(before[2]) <= 2,
            "{before:?} -> {after:?}"
        );
        r.set_proof(None);
        assert!(!r.proofing());
        assert_eq!(
            r.develop_region(&src, &Edits::default(), WHOLE, 2, 1).unwrap(),
            plain
        );
    }

    #[test]
    fn one_stop_of_exposure_doubles_the_light() {
        let Some(r) = renderer() else { return };
        let e = Edits {
            exposure: 1.0,
            ..Default::default()
        };
        assert!(grey(&r, 0.1, &e).abs_diff(encode(0.2)) <= 1);
    }

    #[test]
    fn contrast_keeps_middle_grey_and_spreads_the_rest() {
        let Some(r) = renderer() else { return };
        let e = Edits {
            contrast: 0.5,
            ..Default::default()
        };
        assert!(grey(&r, 0.18, &e).abs_diff(encode(0.18)) <= 1);
        assert!(grey(&r, 0.05, &e) < encode(0.05));
        assert!(grey(&r, 0.5, &e) > encode(0.5));
    }

    #[test]
    fn contrast_reaches_white_little_by_little_and_only_at_white() {
        let Some(r) = renderer() else { return };
        for contrast in [0.12, 0.5, 1.0] {
            let light = greys(&r, &[0.6, 0.7, 0.8, 0.9, 1.0], false, &toned(contrast, 0.0, 0.0));
            assert!(light.windows(2).all(|p| p[0] < p[1]), "{contrast}: {light:?}");
            assert_eq!(light[4], 255, "{contrast}: white stays white");
        }
    }

    #[test]
    fn contrast_on_a_raw_is_the_power_curve_and_nothing_else() {
        let Some(r) = renderer() else { return };
        // what the base curve of scene light makes of `v`, as develop.wgsl has it
        let shown = |v: f32| {
            let x = 0.18 * (v / 0.18f32).powf(1.15);
            if x > 0.6 {
                0.6 + 0.4 * (1.0 - (-(x - 0.6) / 0.4).exp())
            } else {
                x
            }
        };
        let light = [0.02, 0.1, 0.18, 0.4, 0.6, 0.8, 1.0, 1.5, 3.0];
        for contrast in [-0.3, 0.12, 0.5, 1.0] {
            for (highlights, whites) in [(0.0, 0.0), (-0.5, 0.0), (-1.0, -0.5), (0.5, 0.0)] {
                let edits = toned(contrast, highlights, whites);
                for (v, got) in light.iter().zip(greys(&r, &light, true, &edits)) {
                    let want = encode(unbent(shown(*v), &edits));
                    assert!(
                        got.abs_diff(want) <= 1,
                        "{v} at {contrast}, Highlights {highlights}: {got}, and not {want}"
                    );
                }
            }
        }
    }

    fn linear(v: u8) -> f32 {
        ((v as f32 / 255.0 + 0.055) / 1.055).powf(2.4)
    }

    /// The greys that photo greys `light` show as, all in one picture; of a RAW (`scene`) or not.
    fn greys(r: &Renderer, light: &[f32], scene: bool, edits: &Edits) -> Vec<u8> {
        let n = light.len() as u32;
        let pixels: Vec<f32> = light.iter().flat_map(|v| [*v; 3]).collect();
        let mut src = r.upload(n, 1, 1, &pixels);
        src.scene = scene;
        let out = r.develop(&src, edits, n, 1).unwrap();
        out.as_chunks::<4>().0.iter().map(|p| p[0]).collect()
    }

    fn toned(contrast: f32, highlights: f32, whites: f32) -> Edits {
        Edits {
            contrast,
            highlights,
            whites,
            ..Default::default()
        }
    }

    /// Contrast as the power curve alone, then Highlights and Whites, on a grey: what the picture is
    /// wherever contrast does not bend.
    fn unbent(v: f32, e: &Edits) -> f32 {
        let y = 0.18 * (v / 0.18).powf(1.0 + e.contrast);
        let ramp = |from: f32| {
            let t = ((y.powf(1.0 / 2.2) - from) / (1.0 - from)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        y * (e.highlights * 1.5 * ramp(0.5) + e.whites * 0.75 * ramp(0.75)).exp2()
    }

    #[test]
    fn contrast_leaves_room_for_the_highlights_and_whites_that_come_after_it() {
        let Some(r) = renderer() else { return };
        let light = [128, 180, 210, 230, 245, 255].map(linear);
        let vivo = |contrast, highlights| Edits {
            look: Some(revela_ajustes::LookChoice::new("classico-vivo")),
            ..toned(contrast, highlights, 0.0)
        };
        for (edits, want) in [
            // nothing lowered: white ends at white
            (toned(0.3, 0.0, 0.0), [131, 204, 234, 246, 252, 255]),
            (toned(0.3, -0.2, 0.0), [131, 192, 221, 238, 249, 255]),
            // lowered enough to bring white back by themselves: nothing bends
            (toned(0.3, -0.5, 0.0), [131, 176, 198, 222, 241, 254]),
            (toned(0.6, -1.0, 0.0), [134, 152, 186, 215, 238, 254]),
            // lifted on purpose: it burns
            (toned(0.3, 0.5, 0.0), [131, 236, 255, 255, 255, 255]),
            // a look's contrast under the person's Highlights, and under the person's contrast
            (vivo(0.0, -0.5), [130, 172, 188, 206, 222, 232]),
            (vivo(0.3, 0.0), [134, 221, 244, 251, 254, 255]),
            (vivo(0.3, -0.5), [134, 184, 214, 234, 247, 255]),
        ] {
            let got = greys(&r, &light, false, &edits);
            let near = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 1);
            assert!(
                near,
                "contrast {}, Highlights {}, look {}: {got:?}, and not {want:?}",
                edits.contrast,
                edits.highlights,
                edits.look.is_some()
            );
        }
    }

    /// A look that lowers Highlights itself and tints the light tones: contrast leaves its white white
    /// before the tint, which then may take one channel to the end, never the three.
    #[test]
    fn a_look_that_tints_the_highlights_tints_a_white_that_is_still_white() {
        let Some(r) = renderer() else { return };
        for (id, want) in [
            ("frio-geada", [[228, 255, 255], [235, 255, 255]]),
            ("cinema-epoca", [[255, 238, 214], [255, 246, 222]]),
        ] {
            let edits = Edits {
                look: Some(revela_ajustes::LookChoice::new(id)),
                ..Default::default()
            };
            let (light, white) = (linear(245), 1.0);
            let src = r.upload(2, 1, 1, &[light, light, light, white, white, white]);
            let out = r.develop(&src, &edits, 2, 1).unwrap();
            for (got, want) in out.as_chunks::<4>().0.iter().zip(want) {
                let near = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 1);
                assert!(near, "{id}: {got:?}, and not {want:?}");
            }
        }
    }

    /// The room contrast leaves is what Highlights and Whites really take: with less, white would turn
    /// grey; with more, the tones next to it would burn.
    #[test]
    fn contrast_leaves_as_much_room_as_highlights_and_whites_take() {
        let Some(r) = renderer() else { return };
        for (highlights, whites) in [
            (-0.3, 0.0),
            (-0.6, 0.0),
            (-1.0, 0.0),
            (0.0, -0.5),
            (0.0, -1.0),
            (-0.5, -0.5),
            (-0.8, 0.6),
        ] {
            let edits = toned(1.0, highlights, whites);
            let got = greys(&r, &[linear(235), 1.0], false, &edits);
            assert!(
                got[0] < 254 && got[1] >= 254,
                "Highlights {highlights}, Whites {whites}: {got:?}"
            );
        }
    }

    #[test]
    fn lowering_highlights_over_contrast_never_lightens_and_never_jumps() {
        let Some(r) = renderer() else { return };
        let light: Vec<f32> = (0..=255).map(linear).collect();
        for look in [None, Some("classico-vivo"), Some("cinema-aco")] {
            for contrast in [0.01, 0.3, 0.6, 1.0] {
                let mut before: Option<Vec<u8>> = None;
                for step in 0..=100 {
                    let edits = Edits {
                        look: look.map(revela_ajustes::LookChoice::new),
                        ..toned(contrast, -step as f32 / 100.0, 0.0)
                    };
                    let now = greys(&r, &light, false, &edits);
                    if let Some(before) = &before {
                        for (tone, (was, is)) in before.iter().zip(&now).enumerate() {
                            assert!(
                                is <= was && was - is <= 2,
                                "{look:?}, contrast {contrast}, Highlights -{step}, tone {tone}: {was} then {is}"
                            );
                        }
                    }
                    before = Some(now);
                }
            }
        }
    }

    #[test]
    fn contrast_bends_nothing_when_it_is_lowered_or_barely_there_or_white_is_brought_back_after_it() {
        let Some(r) = renderer() else { return };
        // up to three stops above white, as Exposure or a wide file can bring
        let light = [0.05, 0.18, 0.5, 0.8, 1.0, 1.5, 2.0, 4.0, 8.0];
        for edits in [
            toned(-0.3, 0.0, 0.0),
            toned(-0.3, -0.5, -0.5),
            toned(-1.0, 0.0, 0.0),
            toned(0.001, 0.0, 0.0),
            toned(0.001, -0.3, 0.0),
            toned(0.3, -0.5, 0.0),
            toned(0.6, -1.0, 0.0),
        ] {
            let got = greys(&r, &light, false, &edits);
            for (v, got) in light.iter().zip(got) {
                let want = encode(unbent(*v, &edits));
                assert!(
                    got.abs_diff(want) <= 1,
                    "{v}, contrast {}, Highlights {}: {got}, and not {want}",
                    edits.contrast,
                    edits.highlights
                );
            }
        }
        // light above white still burns when nothing takes it down
        assert_eq!(
            greys(&r, &[1.0, 1.5, 8.0], false, &toned(0.6, 0.0, 0.0)),
            [255; 3]
        );
    }

    #[test]
    fn no_look_with_contrast_takes_a_light_tone_to_pure_white() {
        let Some(r) = renderer() else { return };
        // light tones of a sky, up to 250 of 255: grey, and leaning to each side
        let tones: Vec<[u8; 3]> = (200..=250u8)
            .flat_map(|v| {
                [
                    [v, v, v],
                    [v, v - 6, v - 12],
                    [v - 12, v - 6, v],
                    [v - 6, v, v - 6],
                ]
            })
            .collect();
        let light = |v: u8| ((v as f32 / 255.0 + 0.055) / 1.055).powf(2.4);
        // from sRGB to the wide colour the photos are in, by the primaries of both (ITU-R BT.2087)
        let wide = |[r, g, b]: [f32; 3]| {
            [
                0.6274 * r + 0.3293 * g + 0.0433 * b,
                0.0691 * r + 0.9195 * g + 0.0114 * b,
                0.0164 * r + 0.0880 * g + 0.8956 * b,
            ]
        };
        let pixels: Vec<f32> = tones.iter().flat_map(|t| wide(t.map(light))).collect();
        let src = r.upload(tones.len() as u32, 1, 1, &pixels);
        let mut seen = 0;
        for look in revela_ajustes::looks().iter().filter(|l| l.edits.contrast > 0.0) {
            seen += 1;
            let edits = Edits {
                look: Some(revela_ajustes::LookChoice::new(&look.id)),
                ..Default::default()
            };
            let out = r.develop(&src, &edits, tones.len() as u32, 1).unwrap();
            let white = out
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[..3] == [255; 3])
                .count();
            assert_eq!(white, 0, "{}: of {} light tones", look.id, tones.len());
        }
        assert!(seen > 5, "{seen} looks");
    }

    #[test]
    fn no_saturation_makes_black_and_white_and_wide_colour_fits_srgb_without_hue_flip() {
        let Some(r) = renderer() else { return };
        // A pure Rec. 2020 green lies outside sRGB.
        let src = r.upload(1, 1, 1, &[0.0, 0.5, 0.0]);
        let px = r.develop(&src, &Edits::default(), 1, 1).unwrap();
        assert!(px[1] > px[0] && px[1] > px[2], "still green: {px:?}");
        let bw = r
            .develop(
                &src,
                &Edits {
                    saturation: -1.0,
                    ..Default::default()
                },
                1,
                1,
            )
            .unwrap();
        assert!(
            bw[0].abs_diff(bw[1]) <= 1 && bw[1].abs_diff(bw[2]) <= 1,
            "grey: {bw:?}"
        );
    }

    #[test]
    fn each_orientation_puts_the_photo_upright() {
        let Some(r) = renderer() else { return };
        // Stored 2 × 1: red then green. Where red lands, per orientation, in the upright picture.
        let rgb = [0.5, 0.0, 0.0, 0.0, 0.5, 0.0];
        let red_at = |o: u8| -> (u32, u32, usize) {
            let src = r.upload(2, 1, o, &rgb);
            let (w, h) = src.upright();
            let px = r.develop(&src, &Edits::default(), w, h).unwrap();
            let i = px.chunks(4).position(|p| p[0] > p[1]).unwrap();
            (w, h, i)
        };
        // 1: as stored; 2: mirrored; 6: turned a quarter clockwise (left goes to the top);
        // 8: a quarter counterclockwise (left goes to the bottom).
        assert_eq!(red_at(1), (2, 1, 0));
        assert_eq!(red_at(2), (2, 1, 1));
        assert_eq!(red_at(3), (2, 1, 1));
        assert_eq!(red_at(6), (1, 2, 0));
        assert_eq!(red_at(8), (1, 2, 1));
    }

    #[test]
    fn fit_shrinks_the_upright_picture_and_never_enlarges() {
        let Some(r) = renderer() else { return };
        let src = r.upload(4, 2, 6, &[0.0; 24]);
        assert_eq!(src.upright(), (2, 4));
        assert_eq!(src.fit(100, 2), (1, 2));
        assert_eq!(src.fit(100, 100), (2, 4));
    }

    #[test]
    fn the_base_curve_rolls_raw_highlights_off_and_leaves_screen_pictures_alone() {
        let Some(r) = renderer() else { return };
        let at = |v: f32, scene: bool| {
            let mut src = r.upload(1, 1, 1, &[v, v, v]);
            src.scene = scene;
            r.develop(&src, &Edits::default(), 1, 1).unwrap()[0]
        };
        // A picture made for a screen: only encoded.
        assert!(at(0.5, false).abs_diff(encode(0.5)) <= 1);
        // Scene light: middle grey stays, and light above white keeps rising instead of being cut.
        assert!(at(0.18, true).abs_diff(encode(0.18)) <= 1);
        let curve: Vec<u8> = [0.05, 0.18, 0.5, 1.0, 1.5].iter().map(|&v| at(v, true)).collect();
        assert!(curve.windows(2).all(|p| p[0] < p[1]), "{curve:?}");
        assert!(curve[4] < 255, "1.5 is still below white: {curve:?}");
    }

    #[test]
    fn sixteen_bits_match_eight_and_keep_finer_steps() {
        let Some(r) = renderer() else { return };
        let src = r.upload(2, 1, 1, &[0.18, 0.18, 0.18, 0.181, 0.181, 0.181]);
        let p8 = r.develop(&src, &Edits::default(), 2, 1).unwrap();
        let p16 = r.develop16(&src, &Edits::default(), 2, 1).unwrap();
        assert!(((p16[0] as f32 / 257.0) - p8[0] as f32).abs() <= 1.0);
        assert!(p16[4] > p16[0], "16 bits tell 0.180 from 0.181: {p16:?}");
    }

    fn one(r: &Renderer, rgb: [f32; 3], edits: &Edits) -> [u8; 3] {
        let src = r.upload(1, 1, 1, &rgb);
        let px = r.develop(&src, edits, 1, 1).unwrap();
        [px[0], px[1], px[2]]
    }

    #[test]
    fn shadows_and_highlights_work_on_their_own_ends() {
        let Some(r) = renderer() else { return };
        let lift = Edits {
            shadows: 1.0,
            ..Default::default()
        };
        assert!(
            one(&r, [0.02; 3], &lift)[0] > encode(0.02) + 10,
            "a dark grey is lifted"
        );
        assert!(
            one(&r, [0.9; 3], &lift)[0].abs_diff(encode(0.9)) <= 1,
            "a bright one is not"
        );
        let pull = Edits {
            highlights: -1.0,
            ..Default::default()
        };
        assert!(
            one(&r, [0.8; 3], &pull)[0] + 10 < encode(0.8),
            "a bright grey is pulled down"
        );
        assert!(
            one(&r, [0.01; 3], &pull)[0].abs_diff(encode(0.01)) <= 1,
            "a dark one is not"
        );
        let blacks = Edits {
            blacks: -1.0,
            ..Default::default()
        };
        assert!(one(&r, [0.005; 3], &blacks)[0] < encode(0.005));
        let whites = Edits {
            whites: 1.0,
            ..Default::default()
        };
        assert!(one(&r, [0.7; 3], &whites)[0] > encode(0.7));
    }

    #[test]
    fn temperature_and_tint_turn_a_grey_without_changing_its_brightness_much() {
        let Some(r) = renderer() else { return };
        let warm = one(
            &r,
            [0.18; 3],
            &Edits {
                temperature: 1.0,
                ..Default::default()
            },
        );
        assert!(warm[0] > warm[1] && warm[1] > warm[2], "warmer: {warm:?}");
        let magenta = one(
            &r,
            [0.18; 3],
            &Edits {
                tint: 1.0,
                ..Default::default()
            },
        );
        assert!(
            magenta[1] < magenta[0] && magenta[1] < magenta[2],
            "magenta: {magenta:?}"
        );
        // The luminance stays (sRGB weights, ITU-R BT.709), though each channel moves.
        let decode = |v: u8| {
            let e = v as f32 / 255.0;
            if e <= 0.04045 {
                e / 12.92
            } else {
                ((e + 0.055) / 1.055).powf(2.4)
            }
        };
        for c in [warm, magenta] {
            let y = 0.2126 * decode(c[0]) + 0.7152 * decode(c[1]) + 0.0722 * decode(c[2]);
            assert!((y - 0.18).abs() < 0.01, "luminance {y} of {c:?}");
        }
    }

    #[test]
    fn vibrance_lifts_dull_colours_more_than_strong_ones() {
        let Some(r) = renderer() else { return };
        let gap = |c: [u8; 3]| c[0] as i32 - c[2] as i32;
        let v = Edits {
            vibrance: 1.0,
            ..Default::default()
        };
        let dull = [0.20, 0.17, 0.15];
        let strong = [0.30, 0.05, 0.02];
        let dull_gain = gap(one(&r, dull, &v)) - gap(one(&r, dull, &Edits::default()));
        let strong_gain = gap(one(&r, strong, &v)) - gap(one(&r, strong, &Edits::default()));
        assert!(dull_gain > 0, "{dull_gain}");
        assert!(
            (dull_gain as f32 / gap(one(&r, dull, &Edits::default())) as f32)
                > (strong_gain as f32 / gap(one(&r, strong, &Edits::default())) as f32)
        );
    }

    #[test]
    fn vibrance_spares_skin_and_leaves_greys_and_strong_colours_alone() {
        let Some(r) = renderer() else { return };
        let spread = |c: [u8; 3]| *c.iter().max().unwrap() as f32 - *c.iter().min().unwrap() as f32;
        let ratio =
            |rgb: [f32; 3], e: &Edits| spread(one(&r, rgb, e)) / spread(one(&r, rgb, &Edits::default()));
        let v = Edits {
            vibrance: 1.0,
            ..Default::default()
        };
        // Equally dull (same max and min channel), one in the skin hue range, one blue.
        let skin = ratio([0.30, 0.20, 0.15], &v);
        let blue = ratio([0.15, 0.20, 0.30], &v);
        assert!(
            skin > 1.0 && skin - 1.0 < (blue - 1.0) * 0.5,
            "skin {skin}, blue {blue}"
        );
        // Negative Vibrance does not spare skin: it takes away as much as from the blue.
        let down = Edits {
            vibrance: -1.0,
            ..Default::default()
        };
        assert!((ratio([0.30, 0.20, 0.15], &down) - ratio([0.15, 0.20, 0.30], &down)).abs() < 0.1);
        // A grey stays grey; a strong red (outside the skin chroma) gets no skin protection.
        assert_eq!(one(&r, [0.18; 3], &v), one(&r, [0.18; 3], &Edits::default()));
        let strong = [0.30, 0.02, 0.02];
        let plain = Edits {
            saturation: 0.0,
            vibrance: 1.0,
            ..Default::default()
        };
        assert_eq!(one(&r, strong, &v), one(&r, strong, &plain));
    }

    #[test]
    fn a_curve_lifts_the_middle_and_a_red_curve_only_red() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::{Curve, Curves};
        let lift = Edits {
            curves: Curves {
                all: Curve(vec![[0.0, 0.0], [0.5, 0.65], [1.0, 1.0]]),
                ..Default::default()
            },
            ..Default::default()
        };
        let mid = one(&r, [0.18; 3], &lift);
        assert!(mid[0] > encode(0.18) + 15 && mid[0] == mid[1], "{mid:?}");
        assert!(one(&r, [1.0; 3], &lift)[0] >= 254, "white stays white");
        let red = Edits {
            curves: Curves {
                red: Curve(vec![[0.0, 0.0], [0.5, 0.7], [1.0, 1.0]]),
                ..Default::default()
            },
            ..Default::default()
        };
        let px = one(&r, [0.18; 3], &red);
        // The curves work in the Rec. 2020 primaries, so on screen (sRGB) the other channels
        // move a little too; red is clearly ahead.
        assert!(px[0] > px[1] + 40 && px[0] > px[2] + 40, "{px:?}");
    }

    #[test]
    fn the_crop_turns_and_mirror_pick_the_right_pixels() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Crop;
        // Stored 2 × 1: red then green.
        let src = r.upload(2, 1, 1, &[0.5, 0.0, 0.0, 0.0, 0.5, 0.0]);
        let red = |p: &[u8]| p[0] > p[1];
        let with = |crop: Crop| {
            let e = Edits {
                crop,
                ..Default::default()
            };
            let (w, h) = src.fit_crop(&e.crop, 100, 100);
            ((w, h), r.develop(&src, &e, w, h).unwrap())
        };
        // The left half only: one red pixel.
        let (size, px) = with(Crop {
            rect: [0.0, 0.0, 0.5, 1.0],
            ..Default::default()
        });
        assert_eq!(size, (1, 1));
        assert!(red(&px));
        // A quarter turn clockwise: the left goes to the top.
        let (size, px) = with(Crop {
            turns: 1,
            ..Default::default()
        });
        assert_eq!(size, (1, 2));
        assert!(red(&px[..4]) && !red(&px[4..]));
        // Mirrored: green comes first.
        let (_, px) = with(Crop {
            mirror: true,
            ..Default::default()
        });
        assert!(!red(&px[..4]) && red(&px[4..]));
    }

    #[test]
    fn a_quarter_view_at_full_size_matches_that_part_of_the_whole_picture() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::{Grain, Vignette};
        let (w, h) = (64u32, 48u32);
        let rgb: Vec<f32> = (0..w * h)
            .flat_map(|i| [(i % w) as f32 / w as f32, (i / w) as f32 / h as f32, 0.3])
            .collect();
        let src = r.upload(w, h, 1, &rgb);
        let e = Edits {
            exposure: 0.3,
            vignette: Vignette {
                amount: -0.6,
                ..Default::default()
            },
            grain: Grain {
                amount: 0.5,
                ..Default::default()
            },
            ..Default::default()
        };
        let whole = r.develop(&src, &e, w, h).unwrap();
        // The lower right quarter of the picture, one output pixel for each photo pixel.
        let part = r
            .develop_region(&src, &e, [0.5, 0.5, 0.5, 0.5], w / 2, h / 2)
            .unwrap();
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                let a = &part[((y * (w / 2) + x) * 4) as usize..][..4];
                let b = &whole[(((y + h / 2) * w + x + w / 2) * 4) as usize..][..4];
                assert!(
                    a.iter().zip(b).all(|(p, q)| p.abs_diff(*q) <= 2),
                    "({x},{y}): {a:?} against {b:?}"
                );
            }
        }
    }

    #[test]
    fn a_straightened_crop_that_fits_shows_no_empty_corner() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Crop;
        let src = r.upload(60, 40, 1, &vec![0.18; 60 * 40 * 3]);
        let mut crop = Crop {
            angle: 7.0,
            ..Default::default()
        };
        let whole = Edits {
            crop,
            ..Default::default()
        };
        let px = r.develop(&src, &whole, 60, 40).unwrap();
        assert_eq!(px[3], 0, "the whole canvas, turned, leaves a corner empty");
        crop.fit_inside(60, 40, 0.0);
        let e = Edits {
            crop,
            ..Default::default()
        };
        let (w, h) = src.fit_crop(&e.crop, 60, 40);
        let px = r.develop(&src, &e, w, h).unwrap();
        assert!(px.chunks(4).all(|p| p[3] == 255), "every pixel shows the photo");
    }

    #[test]
    fn hsl_works_band_by_band_and_leaves_greys_alone() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Hsl;
        let base = Edits::default();
        let with = |hsl: Hsl| Edits {
            hsl,
            ..Default::default()
        };
        let all = with(Hsl {
            hue: [1.0; 8],
            saturation: [1.0; 8],
            luminance: [1.0; 8],
        });
        assert_eq!(grey(&r, 0.18, &all), grey(&r, 0.18, &base), "a grey has no band");
        // The sRGB primaries, in Rec. 2020 (BT.2087): each sits at its band's centre.
        let red = [0.2510, 0.0276, 0.0066];
        let blue = [0.0173, 0.0046, 0.3582];
        let green = [0.0988, 0.2759, 0.0264];
        let close = |a: [u8; 3], b: [u8; 3]| (0..3).all(|i| a[i].abs_diff(b[i]) <= 1);

        // Red without colour turns grey; blue does not notice.
        let mut h = Hsl::default();
        h.saturation[0] = -1.0;
        let out = one(&r, red, &with(h));
        assert!(
            out[0].abs_diff(out[1]) <= 2 && out[1].abs_diff(out[2]) <= 2,
            "{out:?}"
        );
        assert!(close(one(&r, blue, &with(h)), one(&r, blue, &base)));

        // Blue brighter; red does not notice.
        let mut h = Hsl::default();
        h.luminance[5] = 1.0;
        let sum = |c: [u8; 3]| c.iter().map(|&v| v as u32).sum::<u32>();
        assert!(sum(one(&r, blue, &with(h))) > sum(one(&r, blue, &base)) + 20);
        assert!(close(one(&r, red, &with(h)), one(&r, red, &base)));

        // Green turned toward its next band (cyan): more blue in it.
        let mut h = Hsl::default();
        h.hue[3] = 1.0;
        let (out, was) = (one(&r, green, &with(h)), one(&r, green, &base));
        assert!(out[2] > was[2] + 10, "{out:?} {was:?}");
    }

    #[test]
    fn grading_tints_each_range_of_tones_and_leaves_black_alone() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::{Grading, Tint};
        let blue = Tint {
            hue: 264.0,
            strength: 1.0,
        };
        let orange = Tint {
            hue: 55.0,
            strength: 1.0,
        };
        let with = |g: Grading| Edits {
            grading: g,
            ..Default::default()
        };
        let cool_shadows = with(Grading {
            shadows: blue,
            ..Default::default()
        });
        let warm_highlights = with(Grading {
            highlights: orange,
            ..Default::default()
        });
        let (dark, light) = ([0.02f32; 3], [0.7f32; 3]);
        let tilt = |c: [u8; 3]| c[2] as i32 - c[0] as i32;

        assert!(
            tilt(one(&r, dark, &cool_shadows)) > 10,
            "{:?}",
            one(&r, dark, &cool_shadows)
        );
        assert!(
            tilt(one(&r, light, &cool_shadows)).abs() <= 2,
            "the highlights keep their grey"
        );
        assert!(tilt(one(&r, light, &warm_highlights)) < -10);
        assert!(
            tilt(one(&r, dark, &warm_highlights)).abs() <= 2,
            "the shadows keep their grey"
        );
        assert_eq!(one(&r, [0.0; 3], &cool_shadows), [0, 0, 0], "black stays black");

        // Balance toward the shadows: a middle grey counts more as shadow and turns bluer.
        let mid = [0.12f32; 3];
        let toward = |balance| {
            tilt(one(
                &r,
                mid,
                &with(Grading {
                    shadows: blue,
                    balance,
                    ..Default::default()
                }),
            ))
        };
        assert!(toward(-1.0) > toward(1.0) + 5, "{} {}", toward(-1.0), toward(1.0));
    }

    #[test]
    fn the_vignette_darkens_the_corners_and_leaves_the_centre() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Vignette;
        let src = r.upload(41, 41, 1, &vec![0.18; 41 * 41 * 3]);
        let at = |px: &[u8], x: usize, y: usize| px[(y * 41 + x) * 4];
        let plain = r.develop(&src, &Edits::default(), 41, 41).unwrap();
        let dark = r
            .develop(
                &src,
                &Edits {
                    vignette: Vignette {
                        amount: -1.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                41,
                41,
            )
            .unwrap();
        let light = r
            .develop(
                &src,
                &Edits {
                    vignette: Vignette {
                        amount: 1.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                41,
                41,
            )
            .unwrap();
        assert_eq!(
            at(&dark, 20, 20),
            at(&plain, 20, 20),
            "the centre keeps its light"
        );
        assert!(
            at(&dark, 0, 0) + 30 < at(&plain, 0, 0),
            "{} {}",
            at(&dark, 0, 0),
            at(&plain, 0, 0)
        );
        assert!(at(&light, 0, 0) > at(&plain, 0, 0) + 30);
    }

    #[test]
    fn grain_is_repeatable_keeps_the_average_and_grows_with_its_size() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Grain;
        let n = 128;
        let src = r.upload(n, n, 1, &vec![0.18; (n * n * 3) as usize]);
        let plain = r.develop(&src, &Edits::default(), n, n).unwrap();
        let with = |size| Edits {
            grain: Grain { amount: 1.0, size },
            ..Default::default()
        };
        let fine = r.develop(&src, &with(0.0), n, n).unwrap();
        assert_eq!(
            fine,
            r.develop(&src, &with(0.0), n, n).unwrap(),
            "the same grain every time"
        );
        let mean = |px: &[u8]| px.chunks(4).map(|p| p[1] as f64).sum::<f64>() / (n * n) as f64;
        let spread = |px: &[u8]| {
            let m = mean(px);
            (px.chunks(4).map(|p| (p[1] as f64 - m).powi(2)).sum::<f64>() / (n * n) as f64).sqrt()
        };
        assert!(spread(&fine) > 3.0, "{}", spread(&fine));
        assert!(
            (mean(&fine) - mean(&plain)).abs() < 2.0,
            "{} {}",
            mean(&fine),
            mean(&plain)
        );
        // Neighbours look more alike when the grain is coarse.
        let step = |px: &[u8]| {
            px.chunks(4)
                .collect::<Vec<_>>()
                .windows(2)
                .map(|w| (w[0][1] as f64 - w[1][1] as f64).abs())
                .sum::<f64>()
        };
        let coarse = r.develop(&src, &with(1.0), n, n).unwrap();
        assert!(step(&coarse) / spread(&coarse) < step(&fine) / spread(&fine));
    }

    #[test]
    fn a_small_view_averages_the_photo_instead_of_picking_pixels() {
        let Some(r) = renderer() else { return };
        // Stripes one pixel wide, two dark and one light (average 0.2), shown 15 times smaller.
        let (w, h) = (60u32, 60u32);
        let rgb: Vec<f32> = (0..w * h)
            .flat_map(|i| [if i % w % 3 == 2 { 0.6 } else { 0.0 }; 3])
            .collect();
        let src = r.upload(w, h, 1, &rgb);
        let px = r.develop(&src, &Edits::default(), 4, 4).unwrap();
        for p in px.chunks(4) {
            assert!(
                p[0].abs_diff(encode(0.2)) <= 12,
                "{} against {}",
                p[0],
                encode(0.2)
            );
        }
    }

    #[test]
    fn sharpening_and_clarity_grow_the_difference_at_an_edge_and_leave_flat_areas() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Detail;
        let with = |sharpening, clarity| Edits {
            detail: Detail {
                sharpening,
                clarity,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            grey(&r, 0.18, &with(1.0, 1.0)),
            grey(&r, 0.18, &Edits::default()),
            "nothing to sharpen"
        );

        // Dark on the left, light on the right.
        let edge = |w: u32| {
            r.upload(
                w,
                8,
                1,
                &(0..w * 8)
                    .flat_map(|i| [if i % w < w / 2 { 0.05 } else { 0.2 }; 3])
                    .collect::<Vec<f32>>(),
            )
        };
        let at = |px: &[u8], w: u32, x: u32| px[((4 * w + x) * 4) as usize] as i32;

        let src = edge(64);
        let plain = r.develop(&src, &Edits::default(), 64, 8).unwrap();
        let sharp = r.develop(&src, &with(1.0, 0.0), 64, 8).unwrap();
        assert!(at(&sharp, 64, 32) > at(&plain, 64, 32) + 3 && at(&sharp, 64, 31) < at(&plain, 64, 31) - 1);
        // No ring: the dark side stays within 10% of the darkest neighbour (SHARP_HALO).
        assert!(
            at(&sharp, 64, 31) >= encode(0.05 / 1.1) as i32 - 1,
            "{}",
            at(&sharp, 64, 31)
        );
        assert!(
            at(&sharp, 64, 32) <= encode(0.2 * 1.1) as i32 + 1,
            "{}",
            at(&sharp, 64, 32)
        );
        assert_eq!(
            at(&sharp, 64, 5),
            at(&plain, 64, 5),
            "far from the edge nothing changes"
        );
        // A larger radius reaches further from the edge.
        let wide = r
            .develop(
                &src,
                &Edits {
                    detail: Detail {
                        sharpening: 1.0,
                        radius: 3.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                64,
                8,
            )
            .unwrap();
        assert_eq!(at(&sharp, 64, 34), at(&plain, 64, 34));
        assert!(
            at(&wide, 64, 34) > at(&plain, 64, 34),
            "{} {}",
            at(&wide, 64, 34),
            at(&plain, 64, 34)
        );

        let src = edge(400);
        let plain = r.develop(&src, &Edits::default(), 400, 8).unwrap();
        let more = r.develop(&src, &with(0.0, 1.0), 400, 8).unwrap();
        let less = r.develop(&src, &with(0.0, -1.0), 400, 8).unwrap();
        // Clarity reaches a few pixels from the edge (2% of 400), where sharpening does not.
        let sharp = r.develop(&src, &with(1.0, 0.0), 400, 8).unwrap();
        assert_eq!(
            (at(&sharp, 400, 203), at(&sharp, 400, 197)),
            (at(&plain, 400, 203), at(&plain, 400, 197))
        );
        assert!(
            at(&more, 400, 203) > at(&plain, 400, 203) + 2 && at(&more, 400, 197) < at(&plain, 400, 197) - 2,
            "{:?}",
            [
                at(&plain, 400, 203),
                at(&more, 400, 203),
                at(&plain, 400, 197),
                at(&more, 400, 197)
            ]
        );
        assert!(at(&less, 400, 203) < at(&plain, 400, 203) && at(&less, 400, 197) > at(&plain, 400, 197));
        assert_eq!(
            at(&more, 400, 230),
            at(&plain, 400, 230),
            "far from the edge nothing changes"
        );
    }

    #[test]
    fn noise_reduction_smooths_grain_keeps_edges_and_sharpening_leaves_grain_alone() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Detail;
        let n = 96u32;
        // A flat grey with grain of about ±8% (a fixed pseudo-random pattern), light on the right half.
        let noise = |i: u32| ((i.wrapping_mul(2654435761) >> 16) % 1000) as f32 / 1000.0 - 0.5;
        let rgb: Vec<f32> = (0..n * n)
            .flat_map(|i| {
                let base = if i % n < n / 2 { 0.05 } else { 0.2 };
                let v = base * (1.0 + 0.16 * noise(i));
                [v, v, v]
            })
            .collect();
        let src = r.upload(n, n, 1, &rgb);
        let with = |d: Detail| Edits {
            detail: d,
            ..Default::default()
        };
        let spread = |px: &[u8], x0: u32, x1: u32| {
            let v: Vec<f64> = (10..n - 10)
                .flat_map(|y| (x0..x1).map(move |x| (y, x)))
                .map(|(y, x)| px[((y * n + x) * 4) as usize] as f64)
                .collect();
            let m = v.iter().sum::<f64>() / v.len() as f64;
            (
                (v.iter().map(|a| (a - m).powi(2)).sum::<f64>() / v.len() as f64).sqrt(),
                m,
            )
        };
        let plain = r.develop(&src, &Edits::default(), n, n).unwrap();
        let smooth = r
            .develop(
                &src,
                &with(Detail {
                    noise: 1.0,
                    ..Default::default()
                }),
                n,
                n,
            )
            .unwrap();
        let sharp = r
            .develop(
                &src,
                &with(Detail {
                    sharpening: 1.0,
                    ..Default::default()
                }),
                n,
                n,
            )
            .unwrap();
        let (s_plain, m_plain) = spread(&plain, 60, 90);
        let (s_smooth, m_smooth) = spread(&smooth, 60, 90);
        assert!(s_smooth < s_plain * 0.6, "{s_smooth} {s_plain}");
        assert!((m_smooth - m_plain).abs() < 2.0, "the average light stays");
        assert!(
            spread(&sharp, 60, 90).0 < s_plain * 1.15,
            "grain is not an edge: {} {s_plain}",
            spread(&sharp, 60, 90).0
        );
        // The edge between the halves stays as sharp.
        let row = |px: &[u8], x: u32| px[((48 * n + x) * 4) as usize] as i32;
        let jump = |px: &[u8]| (row(px, 50) + row(px, 51)) - (row(px, 45) + row(px, 46));
        assert!(
            jump(&smooth) as f64 > jump(&plain) as f64 * 0.85,
            "{} {}",
            jump(&smooth),
            jump(&plain)
        );
    }

    #[test]
    fn colour_noise_reduction_evens_the_colour_and_keeps_the_light() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Detail;
        let n = 64u32;
        // A grey whose pixels lean red or blue at random, each with the same luminance.
        let rgb: Vec<f32> = (0..n * n)
            .flat_map(|i| {
                if (i.wrapping_mul(2654435761) >> 20) % 2 == 0 {
                    [0.22, 0.17, 0.17]
                } else {
                    [0.15, 0.185, 0.25]
                }
            })
            .collect();
        let src = r.upload(n, n, 1, &rgb);
        let tilt = |px: &[u8]| {
            px.chunks(4)
                .map(|p| (p[0] as f64 - p[2] as f64).abs())
                .sum::<f64>()
                / (n * n) as f64
        };
        let plain = r.develop(&src, &Edits::default(), n, n).unwrap();
        let even = r
            .develop(
                &src,
                &Edits {
                    detail: Detail {
                        colour_noise: 1.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                n,
                n,
            )
            .unwrap();
        assert!(
            tilt(&even) < tilt(&plain) * 0.5,
            "{} {}",
            tilt(&even),
            tilt(&plain)
        );
    }

    #[test]
    fn texture_grows_middle_structure_and_leaves_flat_areas() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Detail;
        // 1024 wide: the middle average reaches about 4 pixels. Waves 16 pixels long.
        let (w, h) = (1024u32, 16u32);
        let rgb: Vec<f32> = (0..w * h)
            .flat_map(|i| {
                let x = (i % w) as f32;
                [0.18 * (1.0 + 0.2 * (x * std::f32::consts::TAU / 16.0).sin()); 3]
            })
            .collect();
        let src = r.upload(w, h, 1, &rgb);
        let with = |texture| Edits {
            detail: Detail {
                texture,
                ..Default::default()
            },
            ..Default::default()
        };
        let swing = |px: &[u8]| {
            let row: Vec<i32> = (400..432)
                .map(|x| px[((8 * w + x) * 4) as usize] as i32)
                .collect();
            row.iter().max().unwrap() - row.iter().min().unwrap()
        };
        let plain = r.develop(&src, &Edits::default(), w, h).unwrap();
        assert!(swing(&r.develop(&src, &with(1.0), w, h).unwrap()) > swing(&plain) + 3);
        assert!(swing(&r.develop(&src, &with(-1.0), w, h).unwrap()) < swing(&plain));
        assert_eq!(grey(&r, 0.18, &with(1.0)), grey(&r, 0.18, &Edits::default()));
    }

    #[test]
    fn a_card_is_taken_before_the_processor_wherever_each_is_in_the_list() {
        use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other, VirtualGpu};
        let taken = |listed: &[wgpu::DeviceType]| cards_first((0..listed.len()).collect(), |i| listed[*i]);
        assert_eq!(taken(&[Cpu, DiscreteGpu]), Some(1));
        assert_eq!(taken(&[Cpu, Cpu, VirtualGpu]), Some(2));
        assert_eq!(
            taken(&[Cpu, Other, IntegratedGpu]),
            Some(1),
            "what is not the processor is a card"
        );
        assert_eq!(
            taken(&[IntegratedGpu, DiscreteGpu, Cpu]),
            Some(0),
            "of the cards, the one the system lists first"
        );
        assert_eq!(taken(&[Cpu]), Some(0), "with no card, the processor");
        assert_eq!(taken(&[]), None);
    }

    #[test]
    fn haze_light_is_the_block_whose_darkest_channel_is_highest() {
        let rgb: Vec<f32> = (0..128 * 64)
            .flat_map(|i| {
                if i % 128 < 64 {
                    [0.1, 0.1, 0.6]
                } else {
                    [0.5, 0.52, 0.55]
                }
            })
            .collect();
        assert_eq!(haze_light(128, 64, &rgb), [0.5, 0.52, 0.55]);
    }

    #[test]
    fn dehaze_takes_the_veil_off_and_minus_lays_one_on() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Detail;
        // A dark blue and a mid grey seen through haze: J t + (1 - t), t = 0.6.
        let (w, h) = (64u32, 16u32);
        let haze = |j: f32| j * 0.6 + 0.4;
        let rgb: Vec<f32> = (0..w * h)
            .flat_map(|i| {
                if i % w < w / 2 {
                    [haze(0.02), haze(0.03), haze(0.15)]
                } else {
                    [haze(0.18); 3]
                }
            })
            .collect();
        let src = r.upload(w, h, 1, &rgb);
        let with = |dehaze| Edits {
            detail: Detail {
                dehaze,
                ..Default::default()
            },
            ..Default::default()
        };
        let px = |e: &Edits, x: u32| {
            let p = r.develop(&src, e, w, h).unwrap();
            let i = ((8 * w + x) * 4) as usize;
            [p[i] as i32, p[i + 1] as i32, p[i + 2] as i32]
        };
        let (plain_l, plain_r) = (px(&Edits::default(), 10), px(&Edits::default(), 50));
        let (clear_l, clear_r) = (px(&with(1.0), 10), px(&with(1.0), 50));
        assert!(
            clear_l[0] < plain_l[0] - 12,
            "the veil comes off the dark side: {clear_l:?} {plain_l:?}"
        );
        assert!(
            clear_l[2] - clear_l[0] > plain_l[2] - plain_l[0],
            "and its colour comes back"
        );
        assert!(
            clear_r[1] - clear_l[1] > plain_r[1] - plain_l[1],
            "more contrast between the halves"
        );
        let hazier = px(&with(-1.0), 10);
        assert!(hazier[0] > plain_l[0], "more haze lightens the dark side");
        assert_eq!(grey(&r, 1.0, &with(1.0)), 255, "the haze's own white stays white");
    }

    #[test]
    fn a_look_sits_under_the_controls_at_its_intensity() {
        let Some(r) = renderer() else { return };
        let red = r.upload(1, 1, 1, &[0.3, 0.05, 0.05]);
        let px = |edits: &Edits, look: Option<(&Edits, f32)>| {
            r.run(&red, edits, look, WHOLE, 1, 1, false).unwrap()[..3].to_vec()
        };
        let none = Edits::default();
        let grey_look = Edits {
            saturation: -1.0,
            ..Default::default()
        };
        let plain = px(&none, None);
        let full = px(&none, Some((&grey_look, 1.0)));
        let half = px(&none, Some((&grey_look, 0.5)));
        assert!(full[0].abs_diff(full[1]) <= 1, "full strength is grey: {full:?}");
        assert!(
            half[0] < plain[0] && half[0] > full[0],
            "half way: {plain:?} {half:?} {full:?}"
        );
        assert_eq!(px(&none, Some((&grey_look, 0.0))), plain);
        // The person's controls work on top: exposure still brightens, saturation cannot bring
        // back the colour the look took away.
        let brighter = px(
            &Edits {
                exposure: 1.0,
                ..Default::default()
            },
            Some((&grey_look, 1.0)),
        );
        assert!(brighter[1] > full[1] + 20, "{brighter:?} {full:?}");
        let more = px(
            &Edits {
                saturation: 1.0,
                ..Default::default()
            },
            Some((&grey_look, 1.0)),
        );
        assert!(more[0].abs_diff(more[1]) <= 1, "{more:?}");
        // A look id this version does not know develops as none.
        let unknown = Edits {
            look: Some(revela_ajustes::LookChoice::new("not-a-look")),
            ..Default::default()
        };
        assert_eq!(r.develop(&red, &unknown, 1, 1).unwrap()[..3], plain[..]);
    }

    #[test]
    fn a_look_has_its_own_curve_and_black_and_white_takes_hsl_as_filters() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::{Curve, Curves, Hsl};
        let none = Edits::default();
        let lift = Edits {
            curves: Curves {
                all: Curve(vec![[0.0, 0.0], [0.5, 0.65], [1.0, 1.0]]),
                ..Default::default()
            },
            ..Default::default()
        };
        let grey = r.upload(1, 1, 1, &[0.18, 0.18, 0.18]);
        let at = |src: &Source, e: &Edits, look: Option<(&Edits, f32)>| {
            r.run(src, e, look, WHOLE, 1, 1, false).unwrap()[..3].to_vec()
        };
        assert!(
            at(&grey, &none, Some((&lift, 1.0)))[0] > at(&grey, &none, None)[0] + 20,
            "the look's curve, not the person's"
        );
        let red = r.upload(1, 1, 1, &[0.3, 0.05, 0.05]);
        let mono = Edits {
            monochrome: 1.0,
            ..Default::default()
        };
        let mut dark_red = mono.clone();
        dark_red.hsl = Hsl {
            luminance: [-1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            ..Default::default()
        };
        let m = at(&red, &none, Some((&mono, 1.0)));
        let f = at(&red, &none, Some((&dark_red, 1.0)));
        assert!(
            m[0].abs_diff(m[2]) <= 1 && f[0].abs_diff(f[2]) <= 1,
            "both grey: {m:?} {f:?}"
        );
        assert!(f[0] + 15 < m[0], "a red filter darkens what was red: {f:?} {m:?}");
    }

    /// The sky of a photo from middling to white, and what each point of it shows as.
    fn sky(r: &Renderer, scene: bool, edits: &Edits) -> Vec<[u8; 3]> {
        let n = 41;
        let light: Vec<f32> = (0..n)
            .flat_map(|i| [0.62, 0.8, 1.0].map(|c| c * (0.5 + i as f32 / 80.0)))
            .collect();
        let mut src = r.upload(n, 1, 1, &light);
        src.scene = scene;
        let out = r.develop(&src, edits, n, 1).unwrap();
        out.as_chunks::<4>()
            .0
            .iter()
            .map(|p| [p[0], p[1], p[2]])
            .collect()
    }

    fn raised(luminance: f32, monochrome: f32) -> Edits {
        let hsl = revela_ajustes::Hsl {
            luminance: [luminance; 8],
            ..Default::default()
        };
        Edits {
            hsl,
            monochrome,
            ..Default::default()
        }
    }

    #[test]
    fn a_colour_raised_in_black_and_white_reaches_white_little_by_little() {
        let Some(r) = renderer() else { return };
        for by in [0.3, 0.6, 1.0] {
            let was = sky(&r, false, &raised(0.0, 1.0));
            let now = sky(&r, false, &raised(by, 1.0));
            assert!(
                now.iter().zip(&was).all(|(now, was)| now[0] >= was[0]),
                "raised is never darker, {by}: {now:?} {was:?}"
            );
            assert!(
                now[0][0] > was[0][0] + 10,
                "and is lighter, {by}: {now:?} {was:?}"
            );
            assert!(
                now.windows(2).all(|p| p[1][0] >= p[0][0]),
                "in order, {by}: {now:?}"
            );
            let white = now.iter().filter(|p| p[0] == 255).count();
            assert!(
                white <= 3,
                "only what was next to white is white, {by}: {white} of {}",
                now.len()
            );
            assert!(
                now[now.len() - 1][0] > now[now.len() / 2][0],
                "and the clouds are still there, {by}: {now:?}"
            );
        }
    }

    thread_local! {
        /// What a look is drawn with in place of its own numbers.
        pub(crate) static OTHER_LOOK: std::cell::Cell<Option<&'static Edits>> = const { std::cell::Cell::new(None) };
    }

    /// Highlights or Whites down, and Exposure up, leave white above 1 where the look raises its colours.
    #[test]
    fn a_colour_raised_by_a_black_and_white_look_is_never_darker_for_it() {
        let Some(r) = renderer() else { return };
        // the light tones of something warm, whose colours the look raises
        let n = 26;
        let light = |v: f32| ((v / 255.0 + 0.055) / 1.055).powf(2.4);
        let warm: Vec<f32> = (0..n)
            .flat_map(|i| [1.0, 0.93, 0.8].map(|c| light(c * (180 + 3 * i) as f32)))
            .collect();
        let src = r.upload(n, 1, 1, &warm);
        let shown = |edits: &Edits| -> Vec<i32> {
            let out = r.develop(&src, edits, n, 1).unwrap();
            out.as_chunks::<4>().0.iter().map(|p| p[0] as i32).collect()
        };
        let looks: Vec<_> = revela_ajustes::looks()
            .iter()
            .filter(|l| l.edits.monochrome > 0.0)
            .collect();
        assert_eq!(looks.len(), 4);
        let mut wrong = vec![];
        for look in looks {
            for (exposure, highlights, whites) in [
                (0.0, 0.0, 0.0),
                (0.0, -0.5, 0.0),
                (0.0, -1.0, 0.0),
                (0.0, 0.0, -1.0),
                (0.25, -1.0, 0.0),
                (1.0, -1.0, 0.0),
                (1.0, -1.0, -1.0),
            ] {
                let edits = Edits {
                    look: Some(revela_ajustes::LookChoice::new(&look.id)),
                    exposure,
                    highlights,
                    whites,
                    ..Default::default()
                };
                let raised = shown(&edits);
                // the same look, with the colours it raises left as they are
                let mut same = look.edits.clone();
                same.hsl.luminance = same.hsl.luminance.map(|l| l.min(0.0));
                OTHER_LOOK.set(Some(Box::leak(Box::new(same))));
                let flat = shown(&edits);
                OTHER_LOOK.set(None);
                // how far apart the lightest half of the tones is, which the person lowered to see, unless the look's curve
                // had already made them one
                let apart = |tones: &[i32]| tones[tones.len() - 1] - tones[tones.len() / 2];
                let lost =
                    highlights + whites < 0.0 && apart(&flat) > 5 && 3 * apart(&raised) < 2 * apart(&flat);
                // Highlights and Whites down take more from a lighter tone, up to 6 levels here, whatever raised it
                let darker = raised.iter().zip(&flat).any(|(raised, flat)| raised + 6 < *flat);
                // where the contrast of the look leaves white above 1, and with no more Exposure, the lightest tone is still
                // under white, so it is still raised
                let last = raised.len() - 1;
                let flattened = exposure == 0.0
                    && highlights + whites < 0.0
                    && look.edits.contrast > 0.0
                    && raised[last] <= flat[last];
                if darker || lost || flattened {
                    wrong.push(format!("{}, Exposure {exposure}, Highlights {highlights}, Whites {whites}: {raised:?}, and not raised {flat:?}", look.id));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_colour_raised_in_a_colour_photo_does_not_bend() {
        let Some(r) = renderer() else { return };
        // as it was before black and white bent: edits already made in colour, and any RAW, keep their picture
        for (scene, luminance, monochrome, was) in [
            (
                false,
                0.6,
                0.0,
                [
                    [169, 206, 225],
                    [183, 223, 243],
                    [196, 239, 255],
                    [208, 253, 255],
                    [219, 255, 255],
                    [230, 255, 255],
                ],
            ),
            (
                false,
                1.0,
                0.0,
                [
                    [194, 232, 251],
                    [211, 252, 255],
                    [225, 255, 255],
                    [239, 255, 255],
                    [252, 255, 255],
                    [255, 255, 255],
                ],
            ),
            (
                true,
                0.6,
                0.0,
                [
                    [172, 217, 240],
                    [189, 238, 255],
                    [206, 255, 255],
                    [224, 255, 255],
                    [241, 255, 255],
                    [252, 255, 255],
                ],
            ),
            (
                true,
                0.6,
                1.0,
                [[209; 3], [230, 229, 229], [247; 3], [255; 3], [255; 3], [255; 3]],
            ),
        ] {
            let now: Vec<_> = sky(&r, scene, &raised(luminance, monochrome))
                .into_iter()
                .step_by(8)
                .collect();
            // another card may round otherwise
            let near = now
                .iter()
                .zip(&was)
                .all(|(now, was)| (0..3).all(|c| now[c].abs_diff(was[c]) <= 2));
            assert!(
                near && now.len() == was.len(),
                "RAW {scene}, black and white {monochrome}, by {luminance}: {now:?}, and it was {was:?}"
            );
        }
    }

    /// The photo's own pixel values come back untouched when nothing asks for geometry: every
    /// output pixel lands on the centre of its source pixel.
    #[test]
    fn no_distortion_and_no_perspective_leave_every_pixel_where_it_was() {
        let Some(r) = renderer() else { return };
        let (w, h) = (23u32, 17u32);
        // greys: the sRGB primaries are not the photo's, so a colour would change on its way out
        let rgb: Vec<f32> = (0..w * h)
            .flat_map(|i| [((i * 7) % 23) as f32 / 23.0; 3])
            .collect();
        let src = r.upload(w, h, 1, &rgb);
        let px = r.develop(&src, &Edits::default(), w, h).unwrap();
        for (i, v) in rgb.iter().step_by(3).enumerate() {
            assert!(
                px[i * 4].abs_diff(encode(*v)) <= 1,
                "pixel {i}: {} against {}",
                px[i * 4],
                encode(*v)
            );
        }
    }

    /// The shader and `Geometry::to_source` agree: a photo that is a ramp in x (and another in y),
    /// developed with every geometry control on, gives at each pixel the source point the Rust
    /// function names.
    #[test]
    fn the_shader_and_the_rust_geometry_name_the_same_source_point() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::{Crop, Geometry, Lens};
        let (w, h) = (256u32, 192u32);
        // linear values are what the ramp stores; the sampler interpolates them, so the output reads back as the point
        let ramp = |along_x: bool| {
            let rgb: Vec<f32> = (0..w * h)
                .flat_map(|i| {
                    [if along_x {
                        ((i % w) as f32 + 0.5) / w as f32
                    } else {
                        ((i / w) as f32 + 0.5) / h as f32
                    }; 3]
                })
                .collect();
            r.upload(w, h, 1, &rgb)
        };
        let (rx, ry) = (ramp(true), ramp(false));
        let decode = |e: u8| {
            let v = e as f32 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let cases = [
            Crop {
                rect: [0.1, 0.05, 0.8, 0.9],
                angle: 4.0,
                vertical: 0.3,
                horizontal: -0.2,
                scale: 1.1,
                aspect: 0.25,
                ..Default::default()
            },
            Crop {
                turns: 1,
                mirror: true,
                angle: -3.0,
                vertical: -0.25,
                ..Default::default()
            },
            Crop {
                turns: 3,
                horizontal: 0.4,
                scale: 0.8,
                ..Default::default()
            },
            // zoomed out under a strong barrel correction: the part where the bend turns back is outside
            Crop {
                scale: 0.6,
                ..Default::default()
            },
        ];
        for crop in cases {
            for distortion in [0.0f32, -0.5, 0.4, 1.0] {
                let edits = Edits {
                    crop,
                    lens: Lens {
                        distortion,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let (ow, oh) = (60u32, 48u32);
                let (px, py) = (
                    r.develop(&rx, &edits, ow, oh).unwrap(),
                    r.develop(&ry, &edits, ow, oh).unwrap(),
                );
                let g = Geometry::new(&crop, distortion, w, h);
                let mut seen = 0;
                for y in 0..oh {
                    for x in 0..ow {
                        let want = g.to_source([(x as f32 + 0.5) / ow as f32, (y as f32 + 0.5) / oh as f32]);
                        let at = ((y * ow + x) * 4) as usize;
                        // well inside the photo: the sampler clamps at the very edge
                        if want.iter().all(|&c| c > 0.02 && c < 0.98) {
                            assert_eq!(px[at + 3], 255);
                            let got = [decode(px[at]), decode(py[at])];
                            // 8-bit sRGB and half floats: a few thousandths of the photo
                            assert!(
                                (got[0] - want[0]).abs() < 0.012 && (got[1] - want[1]).abs() < 0.012,
                                "{crop:?} k={distortion} at ({x}, {y}): {got:?} against {want:?}"
                            );
                            seen += 1;
                        } else if want.iter().any(|&c| c < -0.02 || c > 1.02) {
                            assert_eq!(
                                px[at + 3],
                                0,
                                "{crop:?} k={distortion} at ({x}, {y}) is outside the photo"
                            );
                        }
                    }
                }
                assert!(seen > 500, "{seen} points compared");
            }
        }
    }

    #[test]
    fn the_lens_vignette_lightens_the_corners_and_leaves_the_middle() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Lens;
        let (w, h) = (41u32, 41u32);
        let src = r.upload(w, h, 1, &vec![0.18; (w * h * 3) as usize]);
        let at = |px: &[u8], x: u32, y: u32| px[((y * w + x) * 4) as usize];
        let lens = |vignette: f32| Edits {
            lens: Lens {
                vignette,
                ..Default::default()
            },
            ..Default::default()
        };
        let flat = r.develop(&src, &lens(0.0), w, h).unwrap();
        let lit = r.develop(&src, &lens(1.0), w, h).unwrap();
        let dark = r.develop(&src, &lens(-1.0), w, h).unwrap();
        assert!(
            at(&lit, 20, 20).abs_diff(at(&flat, 20, 20)) <= 1,
            "the middle stays"
        );
        // two stops at the corner of a 41-pixel photo: its centre is at 0.97 of the radius
        assert!(
            at(&lit, 0, 0) > at(&flat, 0, 0) + 40,
            "{} against {}",
            at(&lit, 0, 0),
            at(&flat, 0, 0)
        );
        assert!(at(&dark, 0, 0) + 40 < at(&flat, 0, 0));
        // and it follows the photo, not the crop: the same corner pixel in a crop of the middle stays
        let mid = Edits {
            crop: revela_ajustes::Crop {
                rect: [0.25, 0.25, 0.5, 0.5],
                ..Default::default()
            },
            ..lens(1.0)
        };
        let px = r.develop(&src, &mid, 20, 20).unwrap();
        assert!(
            px[0].abs_diff(at(&flat, 0, 0)) < 40 && px[0] < at(&lit, 0, 0),
            "the corner of a crop is not the photo's corner"
        );
    }

    #[test]
    fn the_fringes_go_from_a_purple_edge_and_a_flat_purple_square_stays() {
        let Some(r) = renderer() else { return };
        use revela_ajustes::Lens;
        let (w, h) = (64u32, 64u32);
        let purple = [0.3f32, 0.05, 0.3];
        // top half: light on the left, dark on the right, with two purple columns at the edge;
        // bottom half: flat purple
        let rgb: Vec<f32> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                if y >= 32 {
                    purple
                } else if x < 30 {
                    [0.5; 3]
                } else if x < 32 {
                    purple
                } else {
                    [0.02; 3]
                }
            })
            .collect();
        let src = r.upload(w, h, 1, &rgb);
        let chroma = |px: &[u8], x: u32, y: u32| {
            let p = &px[((y * w + x) * 4) as usize..][..3];
            p.iter().max().unwrap() - p.iter().min().unwrap()
        };
        let none = r.develop(&src, &Edits::default(), w, h).unwrap();
        let on = r
            .develop(
                &src,
                &Edits {
                    lens: Lens {
                        purple: 1.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                w,
                h,
            )
            .unwrap();
        assert!(chroma(&none, 30, 10) > 80, "the fringe is there to begin with");
        assert!(chroma(&on, 30, 10) < 20, "{} left", chroma(&on, 30, 10));
        assert_eq!(
            chroma(&on, 32, 50),
            chroma(&none, 32, 50),
            "the flat square is untouched"
        );
        assert_eq!(chroma(&on, 10, 50), chroma(&none, 10, 50));
        // green is a different colour: the green bar leaves purple alone
        let green = r
            .develop(
                &src,
                &Edits {
                    lens: Lens {
                        green: 1.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                w,
                h,
            )
            .unwrap();
        assert_eq!(chroma(&green, 30, 10), chroma(&none, 30, 10));
    }
}

#[cfg(test)]
mod masks_tests;

#[cfg(test)]
mod heal_tests;
