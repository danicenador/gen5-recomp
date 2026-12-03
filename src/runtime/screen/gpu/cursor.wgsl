struct Out {
    @builtin(position) position: vec4<f32>,
    @location(0) at: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> Out {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    var out: Out;
    out.position = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    // -1 to 1 across the viewport.
    out.at = uv * 2.0 - 1.0;
    return out;
}

fn cursor(at: vec2<f32>, inner: f32) -> vec4<f32> {
    let r = length(at);
    let edge = fwidth(r);
    let alpha = 0.9 * (1.0 - smoothstep(1.0 - edge, 1.0, r)) * smoothstep(inner - edge, inner, r);
    // Dark at the rim and round the hole, light between.
    let rim = smoothstep(0.75 - edge, 0.75, r);
    let hole = select(0.0, 1.0 - smoothstep(inner + 0.2 - edge, inner + 0.2, r), inner > 0.0);
    let shade = mix(vec3<f32>(0.08), vec3<f32>(1.0), 1.0 - max(rim, hole));
    return vec4<f32>(shade * alpha, alpha);
}

@fragment
fn fs_up(in: Out) -> @location(0) vec4<f32> {
    return cursor(in.at, 0.45);
}

@fragment
fn fs_touching(in: Out) -> @location(0) vec4<f32> {
    return cursor(in.at, 0.0);
}
