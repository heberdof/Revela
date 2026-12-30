// Develop: linear Rec. 2020 in, display sRGB (8 bits) out. One pass for now; the stages
// are separate functions so they can become passes of their own.

// The tone and colour controls, once for the person and once for the look.
struct Adjust {
    // (contrast, highlights, shadows, whites)
    tone: vec4<f32>,
    // (blacks, temperature, tint, vibrance)
    more: vec4<f32>,
    // (saturation, monochrome, first row of its curves in `curves`, -)
    colour: vec4<f32>,
    // HSL: per band (red, orange, yellow, green, cyan, blue, purple, magenta), -1 to 1.
    hsl_hue: array<vec4<f32>, 2>,
    hsl_saturation: array<vec4<f32>, 2>,
    hsl_luminance: array<vec4<f32>, 2>,
    // Colour grading: shadows, midtones, highlights as (hue in degrees, strength, -, -), then
    // (balance, blending, -, -).
    grading: array<vec4<f32>, 4>,
}

struct Params {
    exposure: f32,
    // EXIF orientation, 1 to 8.
    orientation: u32,
    // Stops added before the base curve (from the file).
    base_exposure: f32,
    // 1 for scene light (RAW): the base curve applies; 0 for pictures already made for a screen.
    scene: u32,
    // The crop, in parts of the canvas (the upright photo after quarter turns and mirror).
    crop_x: f32,
    crop_y: f32,
    crop_w: f32,
    crop_h: f32,
    // Straighten, radians, positive clockwise.
    angle: f32,
    turns: u32,
    mirror: u32,
    // The look's intensity, 0 (none) to 1.
    look: f32,
    canvas_w: f32,
    canvas_h: f32,
    _pad0: f32,
    _pad1: f32,
    // The part of the cropped picture this output shows (x, y, width, height, in parts of it):
    // 0, 0, 1, 1 for the whole picture; less when zoomed in.
    view: vec4<f32>,
    // Each band's centre, the OKLab hue in degrees (derived on the CPU, see oklab.rs).
    band_centres: array<vec4<f32>, 2>,
    // OKLab for linear Rec. 2020 (derived on the CPU from the public definitions).
    to_lms: mat3x3<f32>,
    from_lms: mat3x3<f32>,
    to_lab: mat3x3<f32>,
    from_lab: mat3x3<f32>,
    // Grain (amount, size, -, -) and vignette (amount, midpoint, feather, -).
    grain: vec4<f32>,
    vignette: vec4<f32>,
    // Detail: (sharpening, sharpening radius in pixels, clarity, -); then (luminance noise
    // reduction, colour noise reduction, texture, dehaze); haze: the haze's light (r, g, b, -).
    detail: vec4<f32>,
    noise: vec4<f32>,
    haze: vec4<f32>,
    // Perspective: the homography's x and y scales and the x and y terms of its denominator.
    persp: vec4<f32>,
    // The lens: distortion coefficient, vignette amount, vignette midpoint, -.
    lens: vec4<f32>,
    // Fringes: how much purple and how much green to take away, -, -.
    fringe: vec4<f32>,
    // The masks: how many are in `masks`, the upright photo's width and height in pixels, and
    // the one painted red over the picture (or -1).
    masks: vec4<f32>,
    // The paper proof: on (1) or off (0), and the table's size along each side.
    proof: vec4<f32>,
    // The person's (0) and the look's (1).
    adjust: array<Adjust, 2>,
}

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var dst: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(2) var<uniform> p: Params;
@group(0) @binding(3) var smp: sampler;
// The point curves sampled: rows of CURVE_N values, four for the person (all channels, red,
// green, blue) and four for the look.
@group(0) @binding(4) var<storage, read> curves: array<f32>;
const CURVE_N: u32 = 256u;

// A mask: its shape, its ranges and its local adjustments (see `Mask` in revela-ajustes).
struct Mask {
    // (shape: 0 gradient, 1 ellipse, 2 brush, 3 map; invert; the layer of the brush, or of the strokes
    // over a map (-1: none); the map's layer)
    kind: vec4<f32>,
    // gradient: start and end; ellipse: centre and half-axes (parts of the upright photo, of
    // its long side)
    a: vec4<f32>,
    // ellipse: turn in radians, feather
    b: vec4<f32>,
    // the range of light: (on, from, to, smooth)
    lum: vec4<f32>,
    // the range of colour: (on, tolerance); the colour picked
    colour: vec4<f32>,
    pick: vec4<f32>,
    // exposure, contrast, highlights, shadows
    tone: vec4<f32>,
    // temperature, tint, saturation
    tint: vec4<f32>,
    // sharpening, clarity, texture, dehaze
    detail: vec4<f32>,
    // noise reduction
    noise: vec4<f32>,
}
@group(0) @binding(5) var<storage, read> masks: array<Mask>;
// The brush masks' weights, one layer each, on the upright photo.
@group(0) @binding(6) var brush: texture_2d_array<f32>;
// The maps found for the photo, one layer each, on the upright photo at its own size, with mipmaps.
@group(0) @binding(8) var maps: texture_2d_array<f32>;
// The paper proof as a table: the screen's sRGB colour in, what the screen shows for that colour on
// the paper out; the alpha says the colour is beyond what the paper can print.
@group(0) @binding(7) var proof_lut: texture_3d<f32>;
// The detail controls of this pixel: the photo's plus the masks' (see `main`).
var<private> det_a: vec4<f32>;
var<private> det_b: vec4<f32>;

// Where a point of the upright picture (0..1 each way, y down) lies in the stored pixels.
fn stored(uv: vec2<f32>) -> vec2<f32> {
    let u = uv.x;
    let v = uv.y;
    switch p.orientation {
        case 2u: { return vec2<f32>(1.0 - u, v); }
        case 3u: { return vec2<f32>(1.0 - u, 1.0 - v); }
        case 4u: { return vec2<f32>(u, 1.0 - v); }
        case 5u: { return vec2<f32>(v, u); }
        case 6u: { return vec2<f32>(v, 1.0 - u); }
        case 7u: { return vec2<f32>(1.0 - v, 1.0 - u); }
        case 8u: { return vec2<f32>(1.0 - v, u); }
        default: { return uv; }
    }
}

// Luminance weights of the Rec. 2020 primaries (ITU-R BT.2020, table 4).
const LUMA = vec3<f32>(0.2627, 0.6780, 0.0593);
// Photographic middle grey: an 18% reflectance card.
const MIDDLE_GREY: f32 = 0.18;

fn light(c: vec3<f32>, extra: f32) -> vec3<f32> {
    return c * exp2(p.exposure + extra + select(0.0, p.base_exposure, p.scene == 1u));
}

// White balance as a relative change of the light: Temperature moves red against blue,
// Tint moves green against magenta, each up to WB_STOPS stops at the slider's end; the gains
// are then scaled so a grey keeps its luminance. Our own design.
const WB_STOPS: f32 = 0.6;

fn balance(c: vec3<f32>, a: Adjust) -> vec3<f32> {
    let t = a.more.y * WB_STOPS;
    let g = exp2(vec3<f32>(t, -a.more.z * WB_STOPS, -t));
    return c * g / dot(g, LUMA);
}

// The base curve of scene light (RAW only), our own design, approved by eye:
// - a gentle S (BASE_CONTRAST) around middle grey, in scene light;
// - then a shoulder: below BASE_KNEE nothing changes; above it the light bends smoothly
//   toward white, y = K + (1 - K)(1 - e^(-(x - K)/(1 - K))), which meets the straight line
//   with the same slope at the knee and never reaches white, so highlights roll off
//   instead of being cut.
const BASE_CONTRAST: f32 = 0.15;
const BASE_KNEE: f32 = 0.6;

fn base_curve(c: vec3<f32>) -> vec3<f32> {
    if (p.scene != 1u) { return c; }
    let x = MIDDLE_GREY * pow(max(c, vec3<f32>(0.0)) / MIDDLE_GREY, vec3<f32>(1.0 + BASE_CONTRAST));
    let room = 1.0 - BASE_KNEE;
    let bent = BASE_KNEE + room * (1.0 - exp(-(x - BASE_KNEE) / room));
    return select(x, bent, x > vec3<f32>(BASE_KNEE));
}

// Contrast as a power curve around middle grey: grey stays put, the rest spreads or gathers.
fn contrasted(c: vec3<f32>, a: Adjust) -> vec3<f32> {
    return MIDDLE_GREY * pow(max(c, vec3<f32>(0.0)) / MIDDLE_GREY, vec3<f32>(1.0 + a.tone.x)) + min(c, vec3<f32>(0.0));
}

// How far down `regions` takes white, as a gain (1 or more): Highlights and Whites have their whole
// weight there. When together they lift, 1: white that is lifted on purpose still burns.
fn lowered(a: Adjust) -> f32 {
    return exp2(max(-(a.tone.y * HIGHLIGHTS_STOPS + a.tone.w * WHITES_STOPS), 0.0));
}

// A photo made for a screen is full up to white, and more contrast would cut its light tones there:
// from BASE_KNEE on, the light bends, with the same slope at the knee, so that `white` (where white
// is before this step) ends at `end`: 1, or above it by as much as Highlights and Whites take away
// after it, which then find the light tones still apart. Contrast that leaves white under `end`
// bends nothing. Scene light (RAW) is not bent here: contrast on it can still cut at white.
fn tone(c: vec3<f32>, a: Adjust, white: f32, end: f32) -> vec3<f32> {
    let y = contrasted(c, a);
    let top = contrasted(vec3<f32>(white), a).x;
    if (p.scene == 1u || a.tone.x <= 0.0 || top <= end) { return y; }
    // how much of the room above the knee white has to fit in
    let room = (end - BASE_KNEE) / (top - BASE_KNEE);
    let u = (y - BASE_KNEE) / (top - BASE_KNEE);
    let bent = BASE_KNEE + (end - BASE_KNEE) * u / (room + (1.0 - room) * u);
    return select(y, bent, y > vec3<f32>(BASE_KNEE));
}

// Highlights, Shadows, Whites and Blacks: each a change of light, in stops, weighted by where
// the pixel's brightness sits (measured once, before any change, so the four never chase each
// other). The colour is scaled as a whole, so its hue stays. The weights are smooth ramps over
// the perceptual brightness (the luminance raised to 1/2.2, near how the eye spaces tones);
// the ranges and strengths are our own design, chosen by eye.
const HIGHLIGHTS_STOPS: f32 = 1.5;
const WHITES_STOPS: f32 = 0.75;

fn regions(c: vec3<f32>, a: Adjust) -> vec3<f32> {
    let l = pow(max(dot(c, LUMA), 0.0), 1.0 / 2.2);
    let shadows = 1.0 - smoothstep(0.0, 0.5, l);
    let highlights = smoothstep(0.5, 1.0, l);
    let blacks = 1.0 - smoothstep(0.0, 0.2, l);
    let whites = smoothstep(0.75, 1.0, l);
    let stops = a.tone.z * 1.5 * shadows + a.tone.y * HIGHLIGHTS_STOPS * highlights
        + a.more.x * 1.0 * blacks + a.tone.w * WHITES_STOPS * whites;
    return c * exp2(stops);
}

fn lookup(row: u32, x: f32) -> f32 {
    // Above white the curve goes on straight, so nothing is cut here.
    if (x > 1.0) { return curves[row * CURVE_N + CURVE_N - 1u] + (x - 1.0); }
    let t = max(x, 0.0) * f32(CURVE_N - 1u);
    let i = u32(floor(t));
    let j = min(i + 1u, CURVE_N - 1u);
    return mix(curves[row * CURVE_N + i], curves[row * CURVE_N + j], t - floor(t));
}

// The curves work on perceptual brightness (the light raised to 1/2.2), where a point in
// the middle of the box is a middle tone, then go back to light.
fn curve(c: vec3<f32>, a: Adjust) -> vec3<f32> {
    let r = u32(a.colour.z);
    var e = pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2));
    e = vec3<f32>(lookup(r, e.r), lookup(r, e.g), lookup(r, e.b));
    e = vec3<f32>(lookup(r + 1u, e.r), lookup(r + 2u, e.g), lookup(r + 3u, e.b));
    return pow(max(e, vec3<f32>(0.0)), vec3<f32>(2.2));
}

// Skin, for Vibrance. The weight is 1 inside the skin range of OKLab (hue angle and chroma)
// and falls along a smoothstep to 0 over a margin outside it. Sources: the hue range
// (SKIN_HUE +- SKIN_HUE_HALF, 30 to 70 degrees) takes the skin-colour hue angles of about 40
// to 70 degrees in CIELAB (Xiao et al., "Characterising the variations in ethnic skin
// colours", Skin Research and Technology, 2017) as a guide, read in OKLab (Ottosson, 2020),
// and widens it to cover the faces measured in OKLab in our test photos (hue 36 to 57 in
// light that is not dim, chroma 0.07 to 0.15); the chroma range is those same measurements
// with room to both sides. The margins and SKIN_KEEP (the share of the Vibrance that skin
// still gets) are our own design.
const SKIN_HUE: f32 = 50.0;
const SKIN_HUE_HALF: f32 = 20.0;
const SKIN_HUE_FADE: f32 = 15.0;
const SKIN_CHROMA_LOW: f32 = 0.04;
const SKIN_CHROMA_HIGH: f32 = 0.16;
const SKIN_CHROMA_FADE: f32 = 0.03;
const SKIN_KEEP: f32 = 0.25;

fn skin(c: vec3<f32>) -> f32 {
    let lab = to_oklab(c);
    let dh = abs((degrees(atan2(lab.z, lab.y)) - SKIN_HUE + 540.0) % 360.0 - 180.0);
    let ch = length(lab.yz);
    let in_hue = 1.0 - smoothstep(SKIN_HUE_HALF, SKIN_HUE_HALF + SKIN_HUE_FADE, dh);
    let in_chroma = smoothstep(SKIN_CHROMA_LOW - SKIN_CHROMA_FADE, SKIN_CHROMA_LOW, ch)
        * (1.0 - smoothstep(SKIN_CHROMA_HIGH, SKIN_CHROMA_HIGH + SKIN_CHROMA_FADE, ch));
    return in_hue * in_chroma;
}

fn colour(c: vec3<f32>, a: Adjust) -> vec3<f32> {
    let y = dot(c, LUMA);
    // Vibrance: more for the colours that are still dull, less for those already strong,
    // and, when it adds, less again for skin. Skin is only looked up when Vibrance is on.
    let hi = max(c.r, max(c.g, c.b));
    let chroma = select(0.0, (hi - min(c.r, min(c.g, c.b))) / hi, hi > 0.0);
    var vib = a.more.w * (1.0 - clamp(chroma, 0.0, 1.0));
    if (vib > 0.0) {
        vib *= 1.0 - (1.0 - SKIN_KEEP) * skin(c);
    }
    return vec3<f32>(y) + (c - vec3<f32>(y)) * (1.0 + a.colour.x) * (1.0 + vib);
}

fn band(v: array<vec4<f32>, 2>, i: u32) -> f32 {
    return v[i / 4u][i % 4u];
}

// HSL, in OKLab (lightness, and colour as a hue angle and a chroma). Our own design:
// - each band's weight is 1 at its centre and falls along a half cosine to 0 at the next
//   centre, so two neighbours always add up to 1 and no hue is left out or counted twice;
// - Hue turns the colour up to HSL_TURN degrees; Saturation scales the chroma (-1 grey,
//   1 twice); Luminance changes the light up to one stop (OKLab lightness is near the cube
//   root of light, hence the third);
// - all three fade out for colours near grey (chroma under HSL_GREY), whose hue means little.
const HSL_TURN: f32 = 30.0;
const HSL_GREY: f32 = 0.04;
const PI: f32 = 3.14159265;

fn to_oklab(c: vec3<f32>) -> vec3<f32> {
    let lms = p.to_lms * c;
    return p.to_lab * (sign(lms) * pow(abs(lms), vec3<f32>(1.0 / 3.0)));
}

fn from_oklab(lab: vec3<f32>) -> vec3<f32> {
    let lms = p.from_lab * lab;
    return p.from_lms * (lms * lms * lms);
}

// `white` is where white is before this step, 1 or above it (see `tone`).
fn hsl(c: vec3<f32>, a: Adjust, white: f32) -> vec3<f32> {
    let lab = to_oklab(c);
    let chroma = length(lab.yz);
    let h = degrees(atan2(lab.z, lab.y));
    var turn = 0.0;
    var sat = 0.0;
    var lum = 0.0;
    for (var i = 0u; i < 8u; i++) {
        let j = (i + 1u) % 8u;
        let start = band(p.band_centres, i);
        let gap = (band(p.band_centres, j) - start + 360.0) % 360.0;
        let d = (h - start + 720.0) % 360.0;
        if (d < gap) {
            let w = 0.5 + 0.5 * cos(PI * d / gap);
            turn = w * band(a.hsl_hue, i) + (1.0 - w) * band(a.hsl_hue, j);
            sat = w * band(a.hsl_saturation, i) + (1.0 - w) * band(a.hsl_saturation, j);
            lum = w * band(a.hsl_luminance, i) + (1.0 - w) * band(a.hsl_luminance, j);
        }
    }
    let k = smoothstep(0.0, HSL_GREY, chroma);
    let ang = radians(h + turn * HSL_TURN * k);
    let ch = chroma * (1.0 + sat * k);
    var l = lab.x * exp2(lum * k / 3.0);
    // In black and white, a colour raised would put its lights past white all at once: from BASE_KNEE on they bend, as
    // in `tone`, so that what was at white ends there, and never under the light it had before it was raised. In colour
    // it stays as it was, and so does a RAW, which has its own shoulder.
    let light = l * l * l;
    if (a.colour.y > 0.0 && p.scene != 1u && lum * k > 0.0 && light > BASE_KNEE) {
        let top = white * exp2(lum * k);
        let room = (white - BASE_KNEE) / (top - BASE_KNEE);
        let u = (light - BASE_KNEE) / (top - BASE_KNEE);
        let bent = BASE_KNEE + (white - BASE_KNEE) * u / (room + (1.0 - room) * u);
        l = mix(l, max(pow(bent, 1.0 / 3.0), lab.x), min(a.colour.y, 1.0));
    }
    return from_oklab(vec3<f32>(l, ch * cos(ang), ch * sin(ang)));
}

// Black and white: the colour moves toward a grey of the same OKLab lightness, after HSL, so
// HSL's Luminance bands act as colour filters on the grey.
fn mono(c: vec3<f32>, a: Adjust) -> vec3<f32> {
    if (a.colour.y <= 0.0) { return c; }
    let lab = to_oklab(c);
    return from_oklab(vec3<f32>(lab.x, lab.yz * (1.0 - a.colour.y)));
}

// Colour grading, in OKLab. Our own design:
// - three weights over the lightness (0 black, 1 white) that always add up to 1: shadows
//   at black, midtones at the split point, highlights at white; Balance moves the split
//   point from the middle up to GRADE_BALANCE either way; between two ranges the weight
//   passes along a smoothstep whose width is the Blending (0 a hard border, 1 the whole way);
// - each range pushes the colour toward its hue, up to GRADE_CHROMA of OKLab chroma at full
//   strength; the push fades out toward pure black (under GRADE_BLACK lightness), which
//   stays neutral.
const GRADE_BALANCE: f32 = 0.3;
const GRADE_CHROMA: f32 = 0.08;
const GRADE_BLACK: f32 = 0.1;

fn grade(c: vec3<f32>, a: Adjust) -> vec3<f32> {
    let lab = to_oklab(c);
    let l = clamp(lab.x, 0.0, 1.0);
    let split = 0.5 - GRADE_BALANCE * a.grading[3].x;
    let b = max(a.grading[3].y, 0.02);
    var w = vec3<f32>(0.0);
    if (l < split) {
        let s = smoothstep(0.5 - b * 0.5, 0.5 + b * 0.5, l / split);
        w = vec3<f32>(1.0 - s, s, 0.0);
    } else {
        let s = smoothstep(0.5 - b * 0.5, 0.5 + b * 0.5, (l - split) / (1.0 - split));
        w = vec3<f32>(0.0, 1.0 - s, s);
    }
    var push = vec2<f32>(0.0);
    for (var i = 0u; i < 3u; i++) {
        let ang = radians(a.grading[i].x);
        push += w[i] * a.grading[i].y * vec2<f32>(cos(ang), sin(ang));
    }
    let ab = lab.yz + push * GRADE_CHROMA * smoothstep(0.0, GRADE_BLACK, l);
    return from_oklab(vec3<f32>(lab.x, ab));
}

// The vignette, our own design: a change of light of up to VIGNETTE_STOPS at the edges,
// over the distance from the centre of the cropped picture (0 there, 1 at the corners, so it
// follows the picture's shape); it begins at the midpoint and fades over the feather's width.
const VIGNETTE_STOPS: f32 = 1.5;

fn vignette(c: vec3<f32>, uv: vec2<f32>) -> vec3<f32> {
    let r = length(uv - 0.5) / length(vec2<f32>(0.5));
    let half = max(p.vignette.z, 0.01) * 0.5;
    let m = smoothstep(p.vignette.y - half, p.vignette.y + half, r);
    return c * exp2(p.vignette.x * m * VIGNETTE_STOPS);
}

// A repeatable random value in -1..1 for a grid cell (a small integer hash).
fn cell_noise(q: vec2<i32>) -> f32 {
    var h = u32(q.x) * 0x8da6b343u ^ u32(q.y) * 0xd8163841u;
    h = (h ^ (h >> 15u)) * 0x2c1b3c6du;
    h = (h ^ (h >> 12u)) * 0x297a2d39u;
    h = h ^ (h >> 15u);
    return f32(h) / 2147483647.5 - 1.0;
}

// Grain, our own design: value noise (random cells, smoothly blended) laid on the photo's own
// pixels, so it has the same size on the screen and in the export. A cell is GRAIN_FINE to
// GRAIN_COARSE photo pixels across, measured on a picture GRAIN_REFERENCE pixels on its long
// side and scaled with the photo. It changes the light by up to GRAIN_STOPS, most in the
// midtones and least in deep shadows and highlights, as film grain shows.
const GRAIN_FINE: f32 = 1.0;
const GRAIN_COARSE: f32 = 4.0;
const GRAIN_REFERENCE: f32 = 3000.0;
const GRAIN_STOPS: f32 = 0.6;

fn grain(c: vec3<f32>, photo_px: vec2<f32>, px_per_output: f32) -> vec3<f32> {
    if (p.grain.x <= 0.0) { return c; }
    let long_side = max(p.canvas_w, p.canvas_h);
    let cell = mix(GRAIN_FINE, GRAIN_COARSE, p.grain.y) * max(long_side / GRAIN_REFERENCE, 1.0);
    let q = photo_px / cell;
    let i = vec2<i32>(floor(q));
    let f = smoothstep(vec2<f32>(0.0), vec2<f32>(1.0), fract(q));
    let n = mix(mix(cell_noise(i), cell_noise(i + vec2<i32>(1, 0)), f.x),
                mix(cell_noise(i + vec2<i32>(0, 1)), cell_noise(i + vec2<i32>(1, 1)), f.x), f.y);
    // shortcut: when a screen pixel covers several cells the grain is only scaled down by their
    // count, not averaged; a smaller view shows about the export's grain, not the same pixels.
    let seen = min(1.0, cell / max(px_per_output, 1e-3));
    let e = clamp(pow(max(dot(c, LUMA), 0.0), 1.0 / 2.2), 0.0, 1.0);
    let midtones = 4.0 * e * (1.0 - e);
    return c * exp2(n * p.grain.x * GRAIN_STOPS * seen * midtones);
}

// Linear BT.2020 to linear BT.709/sRGB primaries (ITU-R BT.2087-0, the inverse of equation 4).
const REC2020_TO_SRGB = mat3x3<f32>(
    vec3<f32>( 1.6605, -0.1246, -0.0182),
    vec3<f32>(-0.5876,  1.1329, -0.1006),
    vec3<f32>(-0.0728, -0.0083,  1.1187),
);

// Colours outside sRGB move toward their own grey until they fit, instead of each channel
// being cut on its own (which shifts the hue).
fn into_srgb(c2020: vec3<f32>) -> vec3<f32> {
    let c = REC2020_TO_SRGB * c2020;
    let y = max(dot(c2020, LUMA), 0.0);
    let lo = min(c.r, min(c.g, c.b));
    var out = c;
    if (lo < 0.0) {
        out = vec3<f32>(y) + (c - vec3<f32>(y)) * (y / (y - lo));
    }
    // shortcut: highlights above white are clipped; a highlight shoulder comes with the tone curve.
    return clamp(out, vec3<f32>(0.0), vec3<f32>(1.0));
}

// The sRGB encoding curve (IEC 61966-2-1).
fn encode(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

// Detail, our own design. Sharpening and clarity compare each pixel's luminance with the
// average of its neighbourhood (a 3 × 3 tent of samples from the photo's mipmaps) and raise
// the ratio to a power: above 1 the difference grows, below 1 it shrinks. Working on the ratio
// of the light, not on its difference, keeps the hue and does not depend on the exposure. The
// ratio is held between 1/DETAIL_LIMIT and DETAIL_LIMIT, so a lone pixel never blows up.
// - Noise reduction first. Luminance: a 5 × 5 average that counts a neighbour by how close
//   its light is, in stops (so shadows, where noise is larger in proportion, are treated like
//   the rest), up to NOISE_STOPS apart; edges, far apart in light, are kept. Colour: the
//   pixel's colour (its light set aside) moves toward the colour of a neighbourhood
//   2^COLOUR_NOISE_LEVELS times wider; its light does not change.
// - Sharpening: a neighbourhood of the radius in photo pixels (in screen pixels while the view
//   is smaller than the photo), power up to SHARP_GAIN, only where the ratio is an edge
//   (between SHARP_EDGE_LOW and SHARP_EDGE_HIGH stops it fades in; under it is grain), and the
//   result held within SHARP_HALO of the neighbourhood's darkest and brightest, so no dark or
//   light ring forms beside an edge.
// - Clarity: a neighbourhood of CLARITY_RADIUS of the photo's long side, power up to
//   CLARITY_GAIN, weighted toward the midtones so the deepest shadows and brightest
//   highlights keep their tone. Below 0 the power is halved (CLARITY_SOFT): a full-strength
//   negative power would trade the photo for its blur instead of softening it.
const SHARP_GAIN: f32 = 1.5;
const SHARP_EDGE_LOW: f32 = 0.1;
const SHARP_EDGE_HIGH: f32 = 0.3;
const SHARP_HALO: f32 = 0.1;
const CLARITY_RADIUS: f32 = 0.02;
const CLARITY_GAIN: f32 = 0.8;
const CLARITY_SOFT: f32 = 0.5;
const DETAIL_LIMIT: f32 = 4.0;
const NOISE_STOPS: f32 = 0.4;
// Texture, our own design: the ratio of a fine average (TEXTURE_FINE photo pixels) to a middle
// one (TEXTURE_RADIUS of the long side), raised to up to TEXTURE_GAIN: structure of that size
// grows, single-pixel grain does not. Below 0 the power is halved, as for clarity.
const TEXTURE_FINE: f32 = 1.5;
const TEXTURE_RADIUS: f32 = 0.004;
const TEXTURE_GAIN: f32 = 1.0;
// Dehaze, from the dark channel prior (K. He, J. Sun, X. Tang, "Single image haze removal
// using dark channel prior", CVPR 2009): a hazy picture is I = J t + A (1 - t), J the scene, A
// the haze's light (measured on upload, taken as grey so a tinted wall does not tint the
// picture) and t how much of the scene comes through. The darkest channel of I / A tells how
// much haze there is: t = 1 - k dark, k up to DEHAZE_MOST. Here `dark` is the smaller of the
// pixel's own and that of the average over DEHAZE_RADIUS of the long side, and
// J = (I - A) / t + A. The paper removes nearly all the haze (t down to 0.1, ten times the
// difference); a slider for any photo stops at DEHAZE_LEAST, two and a half times. Below 0 the
// picture moves toward A by up to HAZE_ADD instead. The radius and the strengths are ours.
const DEHAZE_RADIUS: f32 = 0.015;
const DEHAZE_MOST: f32 = 0.6;
const DEHAZE_LEAST: f32 = 0.4;
const HAZE_ADD: f32 = 0.1;
const COLOUR_NOISE_LEVELS: f32 = 2.0;

fn luma_at(uv: vec2<f32>, lod: f32) -> f32 {
    return max(dot(textureSampleLevel(src, smp, uv, lod).rgb, LUMA), 1e-5);
}

// The average luminance round `uv`, `reach` texels of the full photo apart, from level `lod`.
fn around(uv: vec2<f32>, reach: vec2<f32>, lod: f32) -> f32 {
    var sum = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let w = f32((2 - abs(x)) * (2 - abs(y)));
            sum += w * luma_at(uv + vec2<f32>(f32(x), f32(y)) * reach, lod);
        }
    }
    return sum / 16.0;
}

fn denoise(c: vec3<f32>, uv: vec2<f32>, texel: vec2<f32>, lod: f32) -> vec3<f32> {
    var out = c;
    if (det_b.x > 0.0) {
        let y = max(dot(c, LUMA), 1e-5);
        let ly = log2(y);
        let sigma = NOISE_STOPS * det_b.x;
        var sum = 0.0;
        var weight = 0.0;
        for (var dy = -2; dy <= 2; dy++) {
            for (var dx = -2; dx <= 2; dx++) {
                let li = log2(luma_at(uv + vec2<f32>(f32(dx), f32(dy)) * texel * exp2(lod), lod));
                let d = li - ly;
                let w = exp(-d * d / (2.0 * sigma * sigma) - f32(dx * dx + dy * dy) / 4.5);
                sum += w * li;
                weight += w;
            }
        }
        out *= exp2(sum / weight) / y;
    }
    if (det_b.y > 0.0) {
        let wide = lod + COLOUR_NOISE_LEVELS;
        let reach = texel * exp2(wide);
        var avg = vec3<f32>(0.0);
        for (var dy = -1; dy <= 1; dy++) {
            for (var dx = -1; dx <= 1; dx++) {
                let w = f32((2 - abs(dx)) * (2 - abs(dy)));
                avg += w * textureSampleLevel(src, smp, uv + vec2<f32>(f32(dx), f32(dy)) * reach, wide).rgb;
            }
        }
        avg /= 16.0;
        let yo = max(dot(out, LUMA), 1e-5);
        let ya = max(dot(avg, LUMA), 1e-5);
        out = mix(out / yo, avg / ya, det_b.y) * yo;
    }
    return out;
}

fn sharpen(y: f32, uv: vec2<f32>, texel: vec2<f32>, lod: f32) -> f32 {
    let reach = texel * det_a.y * exp2(lod);
    var sum = 0.0;
    var low = y;
    var high = y;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let v = luma_at(uv + vec2<f32>(f32(dx), f32(dy)) * reach, lod);
            sum += f32((2 - abs(dx)) * (2 - abs(dy))) * v;
            low = min(low, v);
            high = max(high, v);
        }
    }
    let r = clamp(y / (sum / 16.0), 1.0 / DETAIL_LIMIT, DETAIL_LIMIT);
    let edge = smoothstep(SHARP_EDGE_LOW, SHARP_EDGE_HIGH, abs(log2(r)));
    let sharp = clamp(y * pow(r, SHARP_GAIN * det_a.x * edge), low / (1.0 + SHARP_HALO), high * (1.0 + SHARP_HALO));
    return sharp / y;
}

fn dehaze(c: vec3<f32>, uv: vec2<f32>, texel: vec2<f32>, lod_view: f32) -> vec3<f32> {
    let d = det_b.w;
    if (d > 0.0) {
        let lod = max(log2(DEHAZE_RADIUS * max(p.canvas_w, p.canvas_h)), lod_view);
        let haze = vec3<f32>(dot(p.haze.rgb, LUMA));
        let a = textureSampleLevel(src, smp, uv, lod).rgb / haze;
        let i = c / haze;
        let dark = clamp(min(min(min(a.r, a.g), a.b), min(min(i.r, i.g), i.b)), 0.0, 1.0);
        let t = max(1.0 - d * DEHAZE_MOST * dark, DEHAZE_LEAST);
        return max((c - haze) / t + haze, vec3<f32>(0.0));
    }
    return mix(c, vec3<f32>(dot(p.haze.rgb, LUMA)), -d * HAZE_ADD);
}

fn detail(c0: vec3<f32>, uv: vec2<f32>, lod_view: f32) -> vec3<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(src));
    let lod = max(lod_view, 0.0);
    let c = denoise(c0, uv, texel, lod);
    let y = max(dot(c, LUMA), 1e-5);
    var gain = 1.0;
    if (det_a.x != 0.0) {
        gain *= sharpen(y, uv, texel, lod);
    }
    if (det_a.z != 0.0) {
        let reach = CLARITY_RADIUS * max(p.canvas_w, p.canvas_h);
        let lod_c = max(log2(reach) - 1.0, lod_view);
        let r = clamp(y / around(uv, texel * exp2(lod_c), lod_c), 1.0 / DETAIL_LIMIT, DETAIL_LIMIT);
        let e = clamp(pow(dot(light(c, 0.0), LUMA), 1.0 / 2.2), 0.0, 1.0);
        let k = select(1.0, CLARITY_SOFT, det_a.z < 0.0);
        gain *= pow(r, CLARITY_GAIN * k * det_a.z * 4.0 * e * (1.0 - e));
    }
    if (det_b.z != 0.0) {
        let lod_f = max(log2(TEXTURE_FINE), lod_view);
        let lod_m = max(log2(TEXTURE_RADIUS * max(p.canvas_w, p.canvas_h)), lod_f + 1.0);
        let r = clamp(around(uv, texel * exp2(lod_f), lod_f) / around(uv, texel * exp2(lod_m), lod_m), 1.0 / DETAIL_LIMIT, DETAIL_LIMIT);
        let k = select(1.0, 0.5, det_b.z < 0.0);
        gain *= pow(r, TEXTURE_GAIN * k * det_b.z);
    }
    // The veil comes off last: the ratios above compare the pixel with neighbours read from the
    // photo, so they must see the pixel as it was there too.
    if (det_b.w != 0.0) {
        return dehaze(c, uv, texel, lod_view) * gain;
    }
    return c * gain;
}

// From a point of the canvas (0..1) back to the upright photo: undo the mirror, then the
// quarter turns (each one clockwise).
fn unturn(uv: vec2<f32>) -> vec2<f32> {
    var q = uv;
    if (p.mirror == 1u) { q.x = 1.0 - q.x; }
    switch p.turns % 4u {
        case 1u: { return vec2<f32>(q.y, 1.0 - q.x); }
        case 2u: { return vec2<f32>(1.0 - q.x, 1.0 - q.y); }
        case 3u: { return vec2<f32>(1.0 - q.y, q.x); }
        default: { return q; }
    }
}

// Where a point of the output (parts of the cropped picture) comes from in the canvas (parts of
// it, before the quarter turns and the mirror): the crop, the perspective, the straighten angle
// and the lens distortion in one go. `Geometry::to_source` in revela-ajustes does the same sums
// in Rust, and a test holds the two together.
fn canvas_source(framed: vec2<f32>) -> vec2<f32> {
    let canvas = vec2<f32>(p.canvas_w, p.canvas_h);
    let radius = 0.5 * length(canvas);
    var q = ((vec2<f32>(p.crop_x, p.crop_y) + framed * vec2<f32>(p.crop_w, p.crop_h)) * canvas - canvas * 0.5) / radius;
    let w = p.persp.z * q.x + p.persp.w * q.y + 1.0;
    q = vec2<f32>(p.persp.x * q.x, p.persp.y * q.y) / w;
    let a = -p.angle;
    q = vec2<f32>(q.x * cos(a) - q.y * sin(a), q.x * sin(a) + q.y * cos(a));
    let r2 = dot(q, q);
    // past the radius where the bend turns back there is nothing to sample (as in `Geometry::to_source`)
    if (1.0 + 3.0 * p.lens.x * r2 <= 0.0) { return vec2<f32>(-2.0); }
    q = q * (1.0 + p.lens.x * r2) / (1.0 + max(p.lens.x, 0.0));
    return (q * radius + canvas * 0.5) / canvas;
}

// The lens's own shading, taken out (or put in): a gain on the linear light that grows from
// the midpoint to the corners, centred on the middle of the photo before the crop, at most
// LENS_VIGNETTE_STOPS stops at the slider's end (our own design). `back` is where the pixel
// lies in the canvas.
const LENS_VIGNETTE_STOPS: f32 = 2.0;
fn lens_vignette(c: vec3<f32>, back: vec2<f32>) -> vec3<f32> {
    if (p.lens.y == 0.0) { return c; }
    let canvas = vec2<f32>(p.canvas_w, p.canvas_h);
    let r = length((back - 0.5) * canvas) / (0.5 * length(canvas));
    // the midpoint bar's end (1) puts the start at 0.9 of the radius, so the smoothstep's edges differ (our own design)
    let m = smoothstep(p.lens.z * 0.9, 1.0, r);
    return c * exp2(p.lens.y * m * LENS_VIGNETTE_STOPS);
}

// Coloured fringes: a pixel near a high-contrast edge (the brightest and darkest of the eight
// neighbours FRINGE_REACH photo pixels away differ by more than FRINGE_EDGE_LOW to
// FRINGE_EDGE_HIGH of the brightest) whose colour leans purple (red and blue both above green) or
// green (green above both) loses that colour toward the grey of its own luminance, by the amount
// the sliders ask. A flat area of the same colour has no edge near it and stays. Our own design.
const FRINGE_REACH: f32 = 3.0;
const FRINGE_EDGE_LOW: f32 = 0.3;
const FRINGE_EDGE_HIGH: f32 = 0.7;
const FRINGE_LEAN_LOW: f32 = 0.03;
const FRINGE_LEAN_HIGH: f32 = 0.2;
fn defringe(c: vec3<f32>, uv: vec2<f32>, lod: f32) -> vec3<f32> {
    if (p.fringe.x <= 0.0 && p.fringe.y <= 0.0) { return c; }
    let y = max(dot(c, LUMA), 1e-5);
    let reach = FRINGE_REACH / vec2<f32>(textureDimensions(src)) * exp2(lod);
    var lo = y;
    var hi = y;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            if (dx != 0 || dy != 0) {
                let v = luma_at(uv + vec2<f32>(f32(dx), f32(dy)) * reach, lod);
                lo = min(lo, v);
                hi = max(hi, v);
            }
        }
    }
    let edge = smoothstep(FRINGE_EDGE_LOW, FRINGE_EDGE_HIGH, (hi - lo) / hi);
    let purple = smoothstep(FRINGE_LEAN_LOW, FRINGE_LEAN_HIGH, max(min(c.r, c.b) - c.g, 0.0) / y);
    let green = smoothstep(FRINGE_LEAN_LOW, FRINGE_LEAN_HIGH, max(c.g - max(c.r, c.b), 0.0) / y);
    let k = clamp(edge * (p.fringe.x * purple + p.fringe.y * green), 0.0, 1.0);
    return mix(c, vec3<f32>(y), k);
}

// Masks. A mask's weight (0 to 1) at a point of the upright photo is its shape's, times the
// range of light's and the range of colour's when it has them; `Mask::weight`, `LumRange::weight`
// and the constants below are the same sums in revela-ajustes, held together by tests. Lengths
// are in parts of the photo's long side, so a circle is round whatever the photo's shape.
// - the gradient is full at its start, none at its end, with a smoothstep between;
// - the ellipse is full inside the fraction of its radius that the feather leaves, none at the
//   edge, with a smoothstep between;
// - the range of light works on the perceptual brightness (the light raised to 1/2.2) of the
//   photo with its exposure and base curve, and falls off over LUM_FADE at the slider's end;
// - the range of colour is the distance in OKLab to the colour picked, lightness counting
//   COLOUR_LIGHTNESS as much as colour; the tolerance sets how far it reaches, between the
//   two ends of COLOUR_REACH, and the weight falls from half the reach to the reach.
// All the numbers are our own design.
const LUM_FADE: f32 = 0.3;
const COLOUR_REACH_NEAR: f32 = 0.02;
const COLOUR_REACH_FAR: f32 = 0.3;
const COLOUR_LIGHTNESS: f32 = 0.5;

// The photo's light for the range of light, before the masks' own exposure.
fn range_light(c: vec3<f32>) -> f32 {
    return pow(max(dot(base_curve(light(c, 0.0)), LUMA), 0.0), 1.0 / 2.2);
}

fn mask_weight(m: Mask, c: vec3<f32>, upright: vec2<f32>, l: f32, lod: f32) -> f32 {
    let photo = p.masks.yz;
    let long = max(photo.x, photo.y);
    let q = upright * photo / long;
    var w = 0.0;
    let kind = u32(m.kind.x);
    if (kind == 0u) {
        let a = m.a.xy * photo / long;
        let d = m.a.zw * photo / long - a;
        let len2 = dot(d, d);
        var t = 1.0;
        if (len2 > 1e-10) { t = dot(q - a, d) / len2; }
        w = 1.0 - smoothstep(0.0, 1.0, t);
    } else if (kind == 1u) {
        let r = q - m.a.xy * photo / long;
        let s = sin(m.b.x);
        let k = cos(m.b.x);
        let e = vec2<f32>(r.x * k + r.y * s, -r.x * s + r.y * k) / max(m.a.zw, vec2<f32>(1e-4));
        w = 1.0 - smoothstep(min(1.0 - m.b.y, 1.0 - 1e-3), 1.0, length(e));
    } else if (kind == 2u) {
        w = textureSampleLevel(brush, smp, upright, i32(m.kind.z), 0.0).r;
    } else {
        w = textureSampleLevel(maps, smp, upright, i32(m.kind.w), lod).r;
        // the strokes over the map: painted over nothing and over all, mixed by it (`raster_over`)
        if (m.kind.z >= 0.0) {
            let none = textureSampleLevel(brush, smp, upright, i32(m.kind.z), 0.0).r;
            let all = textureSampleLevel(brush, smp, upright, i32(m.kind.z) + 1, 0.0).r;
            w = mix(none, all, w);
        }
    }
    if (m.kind.y > 0.5 && kind != 2u) { w = 1.0 - w; }
    if (m.lum.x > 0.5) {
        let fade = max(m.lum.w * LUM_FADE, 1e-4);
        w *= smoothstep(m.lum.y - fade, m.lum.y, l) * (1.0 - smoothstep(m.lum.z, m.lum.z + fade, l));
    }
    if (m.colour.x > 0.5) {
        let a = to_oklab(c);
        let b = to_oklab(m.pick.rgb);
        let d = length(vec3<f32>(COLOUR_LIGHTNESS * (a.x - b.x), a.y - b.y, a.z - b.z));
        let reach = mix(COLOUR_REACH_NEAR, COLOUR_REACH_FAR, m.colour.y);
        w *= 1.0 - smoothstep(reach * 0.5, reach, d);
    }
    return w;
}

// What the masks add to the photo's own controls at this pixel, each mask's by its weight, and
// the weight of the one shown in red.
struct MaskLocal {
    tone: vec4<f32>,
    tint: vec4<f32>,
    detail: vec4<f32>,
    noise: f32,
    shown: f32,
}

fn mask_local(c: vec3<f32>, upright: vec2<f32>, lod: f32) -> MaskLocal {
    var out: MaskLocal;
    let n = u32(p.masks.x);
    if (n == 0u) { return out; }
    let l = range_light(c);
    for (var i = 0u; i < n; i++) {
        let m = masks[i];
        let w = mask_weight(m, c, upright, l, lod);
        out.tone += w * m.tone;
        out.tint += w * m.tint;
        out.detail += w * m.detail;
        out.noise += w * m.noise.x;
        if (f32(i) == p.masks.w) { out.shown = w; }
    }
    return out;
}

// The mask shown over the picture: red, half see-through, our own design.
const SHOWN_COLOUR = vec3<f32>(0.9, 0.1, 0.1);
const SHOWN_OPACITY: f32 = 0.5;

// What a colour beyond the paper is painted with: the 18% grey card's sRGB encoding (about 0.46), the
// middle grey the warning is known by.
const OUT_OF_PAPER = vec3<f32>(0.46);

// The screen's colour for `c` (sRGB, 0 to 1) as the paper would show it. The table's samples sit at
// the centres of its texels, so the colour is mapped to (c * (n - 1) + 0.5) / n.
fn proofed(c: vec3<f32>) -> vec3<f32> {
    let n = p.proof.y;
    let t = textureSampleLevel(proof_lut, smp, clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)) * ((n - 1.0) / n) + 0.5 / n, 0.0);
    if (t.a > 0.5) { return OUT_OF_PAPER; }
    return t.rgb;
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(dst);
    if (id.x >= size.x || id.y >= size.y) { return; }
    let uv = (vec2<f32>(id.xy) + 0.5) / vec2<f32>(size);
    let canvas = vec2<f32>(p.canvas_w, p.canvas_h);
    // `framed`: where this pixel is in the cropped picture (equal to `uv` unless zoomed in).
    let framed = p.view.xy + uv * p.view.zw;
    // The same point as canvas pixels from the centre, for the grain.
    let at = (vec2<f32>(p.crop_x, p.crop_y) + framed * vec2<f32>(p.crop_w, p.crop_h)) * canvas - canvas * 0.5;
    let back = canvas_source(framed);
    // Outside the photo (only while the crop is being drawn): transparent.
    if (any(back < vec2<f32>(0.0)) || any(back > vec2<f32>(1.0))) {
        textureStore(dst, vec2<i32>(id.xy), vec4<f32>(0.0));
        return;
    }
    // The mipmap level whose pixels are about the size of this picture's: no aliasing when the
    // view is much smaller than the photo, the full photo when exporting at full size.
    // (the scale bar zooms the picture, so the same output pixel covers more or fewer photo pixels)
    let lod_view = log2(max(p.crop_w * p.view.z * p.canvas_w / f32(size.x) * sqrt(p.persp.x * p.persp.y), 1e-3));
    let upright = unturn(back);
    let at_photo = stored(upright);
    var c = textureSampleLevel(src, smp, at_photo, max(lod_view, 0.0)).rgb;
    c = defringe(c, at_photo, max(lod_view, 0.0));
    // The masks, from the photo's own colour here; their adjustments add to the person's.
    let lo = mask_local(c, upright, max(lod_view, 0.0));
    det_a = vec4<f32>(clamp(p.detail.x + lo.detail.x, 0.0, 1.0), p.detail.y, clamp(p.detail.z + lo.detail.y, -1.0, 1.0), 0.0);
    det_b = vec4<f32>(clamp(p.noise.x + lo.noise, 0.0, 1.0), p.noise.y, clamp(p.noise.z + lo.detail.z, -1.0, 1.0), clamp(p.noise.w + lo.detail.w, -1.0, 1.0));
    var me = p.adjust[0];
    // not under -1: the contrast curve's power would turn to zero and then reverse the tones
    me.tone.x = max(me.tone.x + lo.tone.y, -1.0);
    me.tone.y += lo.tone.z;
    me.tone.z += lo.tone.w;
    me.more.y += lo.tint.x;
    me.more.z += lo.tint.y;
    me.colour.x = max(me.colour.x + lo.tint.z, -1.0);
    c = detail(c, at_photo, lod_view);
    c = lens_vignette(c, back);
    c = base_curve(balance(light(c, lo.tone.x), me));
    // The look, after the person's exposure and white balance, under the rest (ADR 0011).
    let end = lowered(me);
    var white = 1.0;
    if (p.look > 0.0) {
        let k = p.adjust[1];
        // where the look's contrast leaves white, for the look's own colours and for the person's
        let left = max(min(contrasted(vec3<f32>(1.0), k).x / lowered(k), end), 1.0);
        let toned = regions(tone(balance(c, k), k, 1.0, end * lowered(k)), k);
        let styled = grade(mono(hsl(colour(curve(toned, k), k), k, left), k), k);
        c = mix(c, styled, p.look);
        white = mix(1.0, left, p.look);
    }
    // the person's Highlights and Whites have taken white back to 1 when their colours are raised
    c = grade(mono(hsl(colour(curve(regions(tone(c, me, white, end), me), me), me), me, 1.0), me), me);
    // Last, on the framed picture: the vignette, then the grain on the photo's own pixels.
    c = vignette(c, framed);
    c = grain(c, at + canvas * 0.5, p.crop_w * p.view.z * p.canvas_w / f32(size.x));
    var shown = encode(into_srgb(c));
    if (p.proof.x > 0.5) { shown = proofed(shown); }
    if (lo.shown > 0.0) { shown = mix(shown, SHOWN_COLOUR, SHOWN_OPACITY * lo.shown); }
    textureStore(dst, vec2<i32>(id.xy), vec4<f32>(shown, 1.0));
}
