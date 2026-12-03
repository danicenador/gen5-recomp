struct Out {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> Out {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    var out: Out;
    out.position = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    out.uv = uv;
    return out;
}

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var source_sampler: sampler;
// How far apart the taps are, in texture coordinates (x and y).
@group(0) @binding(2) var<uniform> spread: vec4<f32>;

fn tap(uv: vec2<f32>) -> vec4<f32> {
    return textureSample(source, source_sampler, uv);
}

// Halve: the middle and four diagonal taps, each bilinear.
@fragment
fn fs_down(in: Out) -> @location(0) vec4<f32> {
    let d = spread.xy;
    let sum = tap(in.uv) * 4.0 + tap(in.uv - d) + tap(in.uv + d)
        + tap(in.uv + vec2<f32>(d.x, -d.y)) + tap(in.uv + vec2<f32>(-d.x, d.y));
    return sum / 8.0;
}

// Double: a ring of eight taps, the diagonal ones weighed twice.
@fragment
fn fs_up(in: Out) -> @location(0) vec4<f32> {
    let d = spread.xy;
    var sum = tap(in.uv + vec2<f32>(-2.0 * d.x, 0.0)) + tap(in.uv + vec2<f32>(2.0 * d.x, 0.0))
        + tap(in.uv + vec2<f32>(0.0, -2.0 * d.y)) + tap(in.uv + vec2<f32>(0.0, 2.0 * d.y));
    sum += 2.0 * (tap(in.uv + d) + tap(in.uv - d)
        + tap(in.uv + vec2<f32>(d.x, -d.y)) + tap(in.uv + vec2<f32>(-d.x, d.y)));
    return sum / 12.0;
}
