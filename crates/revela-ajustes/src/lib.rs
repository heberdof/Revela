//! The edits of a photo: the model, the edits file and the looks. No GPU here.

mod batch;
mod crop;
mod curve;
mod file;
mod geometry;
mod healing;
mod history;
mod lines;
mod looks;
mod marks;
mod mask;
mod presets;
mod queue;
mod sections;

pub use batch::{Pasted, give_back, load_choice, paste_onto, save_choice};
pub use crop::{Crop, GUIDES};
pub use curve::{Curve, Curves};
#[cfg(feature = "probe")]
pub use file::slow_disk;
pub use file::{EditsFile, FOLDER, LoadError, SaveError, VERSION, create_fresh, fnv1a, is_stuck, later};
pub use geometry::Geometry;
pub use healing::{
    Correction, MAX_CORRECTIONS, Mode as HealMode, SIZE_LEAST as HEAL_SIZE_LEAST,
    SIZE_MOST as HEAL_SIZE_MOST, TILE_SIDE, Tile, dist_to_line, find_source, key as healing_key,
    tile as healing_tile,
};
pub use history::History;
pub use lines::{Axis, Perspective, Segment, detect_lines, fit_guides, fit_lines};
pub use looks::{FAMILIES, Look, LookChoice, find as find_look, looks, parse as parse_looks};
pub use marks::{Flag, Label, Marks};
pub use mask::{
    BRUSH_SIDE, COLOUR_LIGHTNESS, COLOUR_REACH, ColourRange, Found, LUM_FADE, Local, LumRange, MAX_MASKS,
    Map, Mask, Shape, Stroke, paint, raster, raster_key, raster_over, raster_size, sample, smoothstep,
};
pub use presets::{PRESET_VERSION, Preset, load_presets, save_preset};
pub use queue::{LIMIT, changes, wait_for_writes};
pub use sections::{Section, leaves_maps, no_mask_travels, paste};

/// The develop controls. Every field at its default leaves the photo unchanged.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Edits {
    /// Stops of light: +1 doubles it, -1 halves it.
    pub exposure: f32,
    /// -1 to 1, around middle grey: 0 leaves the tones as they are.
    pub contrast: f32,
    /// -1 (black and white) to 1 (twice as saturated).
    pub saturation: f32,
    /// -1 to 1: darker or brighter bright tones.
    pub highlights: f32,
    /// -1 to 1: darker or brighter dark tones.
    pub shadows: f32,
    /// -1 to 1: the very top of the tones.
    pub whites: f32,
    /// -1 to 1: the very bottom of the tones.
    pub blacks: f32,
    /// -1 (cooler, bluer) to 1 (warmer, yellower).
    pub temperature: f32,
    /// -1 (greener) to 1 (more magenta).
    pub tint: f32,
    /// -1 to 1: saturation that spares the colours already strong.
    pub vibrance: f32,
    /// 0 (colour) to 1 (black and white), after HSL, so its luminance bands work as filters.
    pub monochrome: f32,
    /// The look under the controls, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub look: Option<LookChoice>,
    pub curves: Curves,
    pub crop: Crop,
    pub hsl: Hsl,
    pub grading: Grading,
    pub grain: Grain,
    pub vignette: Vignette,
    pub detail: Detail,
    pub lens: Lens,
    /// The masks, each with its own local adjustments, at most [`MAX_MASKS`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub masks: Vec<Mask>,
    /// The healing corrections, at most [`MAX_CORRECTIONS`], applied to the photo before anything else.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub healing: Vec<Correction>,
}

/// The lens: whether the camera's own correction is used, the radial distortion, the lens's
/// vignetting and the coloured fringes at high-contrast edges.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Lens {
    /// Use the correction the camera wrote in the RAW file (a change of the source: the photo
    /// is developed again from the file).
    pub camera: bool,
    /// -1 (corrects barrel) to 1 (corrects pincushion).
    pub distortion: f32,
    /// -1 to 1: positive lightens the corners, negative darkens them (the lens's own shading,
    /// centred on the middle of the photo before the crop).
    pub vignette: f32,
    /// 0 (starts at the centre) to 1 (only the corners).
    pub midpoint: f32,
    /// 0 to 1: how much of the purple (magenta) fringes is taken away.
    pub purple: f32,
    /// 0 to 1: how much of the green fringes is taken away.
    pub green: f32,
}

impl Default for Lens {
    fn default() -> Self {
        Lens {
            camera: false,
            distortion: 0.0,
            vignette: 0.0,
            midpoint: 0.5,
            purple: 0.0,
            green: 0.0,
        }
    }
}

/// Detail: noise reduction, how sharp the fine edges are and how strong the local contrast is.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Detail {
    /// 0 (as it is) to 1: the finest edges stronger.
    pub sharpening: f32,
    /// The size of the edges sharpened, in photo pixels, 0.5 to 3.
    pub radius: f32,
    /// -1 (softer) to 1: contrast between neighbouring areas, mostly in the midtones.
    pub clarity: f32,
    /// 0 to 1: smooths the grain of the light, keeping edges.
    pub noise: f32,
    /// 0 to 1: smooths blotches of colour.
    pub colour_noise: f32,
    /// -1 (smoother) to 1: middle-sized structure (skin, cloth, leaves) stronger.
    pub texture: f32,
    /// -1 (more haze) to 1: the veil of haze taken away.
    pub dehaze: f32,
}

impl Default for Detail {
    fn default() -> Self {
        Detail {
            sharpening: 0.0,
            radius: 1.0,
            clarity: 0.0,
            noise: 0.0,
            colour_noise: 0.0,
            texture: 0.0,
            dehaze: 0.0,
        }
    }
}

/// Film grain over the picture.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Grain {
    /// 0 (none) to 1.
    pub amount: f32,
    /// 0 (fine) to 1 (coarse).
    pub size: f32,
}

impl Default for Grain {
    fn default() -> Self {
        Grain {
            amount: 0.0,
            size: 0.5,
        }
    }
}

/// Darker (or lighter) edges, following the shape of the cropped picture.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Vignette {
    /// -1 (darker edges) to 1 (lighter edges).
    pub amount: f32,
    /// 0 (starts at the centre) to 1 (only the corners).
    pub midpoint: f32,
    /// 0 (a hard edge) to 1 (a long fade).
    pub feather: f32,
}

impl Default for Vignette {
    fn default() -> Self {
        Vignette {
            amount: 0.0,
            midpoint: 0.5,
            feather: 0.5,
        }
    }
}

/// A colour for one range of tones: which hue, and how much of it.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Tint {
    /// Degrees round the hue circle, 0 to 360.
    pub hue: f32,
    /// 0 (none) to 1.
    pub strength: f32,
}

/// Colour grading: a tint for the shadows, the midtones and the highlights.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Grading {
    pub shadows: Tint,
    pub midtones: Tint,
    pub highlights: Tint,
    /// -1 (more of the picture counts as shadow) to 1 (more counts as highlight).
    pub balance: f32,
    /// 0 (hard borders between the ranges) to 1 (each fades all the way into the next).
    pub blending: f32,
}

impl Default for Grading {
    fn default() -> Self {
        Grading {
            shadows: Tint::default(),
            midtones: Tint::default(),
            highlights: Tint::default(),
            balance: 0.0,
            blending: 0.5,
        }
    }
}

/// Hue, saturation and luminance for each band of colour, in the order red, orange, yellow,
/// green, cyan, blue, purple, magenta. Each value -1 to 1; 0 leaves the band as it is.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Hsl {
    /// Turns the band's hue toward its neighbour before (-1) or after (1).
    pub hue: [f32; 8],
    /// -1 takes the band's colour away; 1 doubles it.
    pub saturation: [f32; 8],
    /// -1 darker, 1 brighter.
    pub luminance: [f32; 8],
}

impl Edits {
    pub fn is_neutral(&self) -> bool {
        *self == Edits::default()
    }
}
