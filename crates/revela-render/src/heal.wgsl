// Healing: one correction at a time, over a copy of the photo (stored pixels, linear Rec. 2020).
// Each pixel of the correction's box that has weight takes the photo's colour at the source (the
// place plus the offset). Heal also adds the difference of the two edges, taken at the border of
// the place and weighed by the inverse of the distance (the mean-value form of the membrane of
// Poisson cloning, Perez, Gangnet and Blake, SIGGRAPH 2003): the texture is the source's, the tone
// and the light are the edge's. The source and the place under it are always read from the
// photo as it was, so the corrections do not feed on each other.

struct Corr {
    // The part of the box to lay, in pixels of the upright photo: x, y, width, height.
    area: vec4<u32>,
    // The weights in `tiles`: offset, width, height, mode (0 heal, 1 clone).
    tile: vec4<u32>,
    // Tile pixels per photo pixel, opacity, radius in photo pixels, -.
    shape: vec4<f32>,
    // The source's offset in photo pixels (x, y), then the upright photo's size.
    shift: vec4<f32>,
    // The EXIF orientation of the stored pixels, then the box's left and top (the tile's own origin), -.
    orient: vec4<u32>,
}

@group(0) @binding(0) var orig: texture_2d<f32>;
@group(0) @binding(1) var healed: texture_storage_2d<rgba16float, write>;
@group(0) @binding(2) var<uniform> c: Corr;
@group(0) @binding(3) var smp: sampler;
@group(0) @binding(4) var<storage, read> tiles: array<f32>;

// How many directions the border is looked for in, and how many steps each walk takes at most
// (our own design: sixteen directions give a smooth membrane, 128 steps reach across any tile).
const DIRECTIONS = 16;
const WALK = 128;
const TAU = 6.2831853;
// Where the border is: the first place the weight falls under this, outside the correction's full
// part and its fade (our own design: low enough that the blemish is well inside).
const EDGE = 0.05;

// Where a point of the upright photo (0..1 each way) lies in the stored pixels (as in develop.wgsl).
fn stored(uv: vec2<f32>) -> vec2<f32> {
    let u = uv.x;
    let v = uv.y;
    switch c.orient.x {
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

// The photo at a point in upright pixels, from the mipmap `lod` (the border's colour is a wide average).
fn photo_at(up: vec2<f32>, lod: f32) -> vec3<f32> {
    let uv = clamp(up / c.shift.zw, vec2<f32>(0.0), vec2<f32>(1.0));
    return textureSampleLevel(orig, smp, stored(uv), lod).rgb;
}

fn weight_at(q: vec2<i32>) -> f32 {
    if (q.x < 0 || q.y < 0 || q.x >= i32(c.tile.y) || q.y >= i32(c.tile.z)) { return 0.0; }
    return tiles[c.tile.x + u32(q.y) * c.tile.y + u32(q.x)];
}

// The weights read between their pixels, as the tile is smaller than the box when the box is large.
fn weight_smooth(p: vec2<f32>) -> f32 {
    let f = p - vec2<f32>(0.5);
    let i = vec2<i32>(floor(f));
    let t = f - floor(f);
    let top = mix(weight_at(i), weight_at(i + vec2<i32>(1, 0)), t.x);
    let bottom = mix(weight_at(i + vec2<i32>(0, 1)), weight_at(i + vec2<i32>(1, 1)), t.x);
    return mix(top, bottom, t.y);
}

// What the source lacks of the place at its border, as the border weighs on this pixel.
fn edge_difference(local: vec2<f32>, up: vec2<f32>) -> vec3<f32> {
    // a walk's step: a ninety-sixth of the tile, so the 128 steps reach across it (our own design)
    let stride = max(1.0, f32(max(c.tile.y, c.tile.z)) / 96.0);
    // a texel of the level is a sixteenth of the radius: the average stays clear of the blemish (our own design)
    let lod = log2(max(1.0, c.shape.z / 16.0));
    var sum = vec3<f32>(0.0);
    var total = 0.0;
    for (var d = 0; d < DIRECTIONS; d++) {
        let a = (f32(d) + 0.5) * TAU / f32(DIRECTIONS);
        let dir = vec2<f32>(cos(a), sin(a));
        var t = stride;
        var found = false;
        for (var i = 0; i < WALK; i++) {
            if (weight_at(vec2<i32>(floor(local + dir * t))) < EDGE) {
                found = true;
                break;
            }
            t += stride;
        }
        if (found) {
            let border = up + dir * (t / c.shape.x);
            let w = 1.0 / t;
            sum += w * (photo_at(border, lod) - photo_at(border + c.shift.xy, lod));
            total += w;
        }
    }
    return select(vec3<f32>(0.0), sum / total, total > 0.0);
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= c.area.z || id.y >= c.area.w) { return; }
    let at = vec2<f32>(c.area.xy + id.xy);
    let local = (at - vec2<f32>(c.orient.yz) + vec2<f32>(0.5)) * c.shape.x;
    let w = weight_smooth(local) * c.shape.y;
    if (w <= 0.0) { return; }
    let up = at + vec2<f32>(0.5);
    let dims = textureDimensions(orig);
    let texel = min(vec2<u32>(floor(stored(up / c.shift.zw) * vec2<f32>(dims))), dims - vec2<u32>(1u));
    let here = textureLoad(orig, texel, 0).rgb;
    var made = photo_at(up + c.shift.xy, 0.0);
    if (c.tile.w == 0u) {
        made += edge_difference(local, up);
    }
    textureStore(healed, texel, vec4<f32>(mix(here, max(made, vec3<f32>(0.0)), w), 1.0));
}
