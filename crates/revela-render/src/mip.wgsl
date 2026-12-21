// One level of the photo's mipmaps from the level above: each pixel the average of the 2 × 2
// it covers (the last row or column repeats where the level above is odd).

@group(0) @binding(0) var above: texture_2d<f32>;
@group(0) @binding(1) var below: texture_storage_2d<rgba16float, write>;

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(below);
    if (id.x >= size.x || id.y >= size.y) { return; }
    let last = textureDimensions(above) - 1u;
    var sum = vec4<f32>(0.0);
    for (var dy = 0u; dy < 2u; dy++) {
        for (var dx = 0u; dx < 2u; dx++) {
            sum += textureLoad(above, min(id.xy * 2u + vec2<u32>(dx, dy), last), 0);
        }
    }
    textureStore(below, id.xy, sum * 0.25);
}
