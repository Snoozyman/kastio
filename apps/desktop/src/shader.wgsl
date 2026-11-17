// SPDX-License-Identifier: GPL-3.0-or-later
// Draws a planar YUV 4:2:0 picture as RGB. The viewport set by the renderer
// keeps the picture's aspect ratio; this covers it with one triangle.

struct Params {
    // x: luma scale, y: luma offset, z: chroma scale, w: unused
    range: vec4<f32>,
    // x: R from V, y: G from U, z: G from V, w: B from U
    coef: vec4<f32>,
};

@group(0) @binding(0) var y_tex: texture_2d<f32>;
@group(0) @binding(1) var u_tex: texture_2d<f32>;
@group(0) @binding(2) var v_tex: texture_2d<f32>;
@group(0) @binding(3) var samp: sampler;
@group(0) @binding(4) var<uniform> params: Params;

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    var o: Out;
    o.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    o.uv = vec2<f32>(x, y);
    return o;
}

@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let y = (textureSample(y_tex, samp, in.uv).r - params.range.y) * params.range.x;
    let u = (textureSample(u_tex, samp, in.uv).r - 0.5) * params.range.z;
    let v = (textureSample(v_tex, samp, in.uv).r - 0.5) * params.range.z;
    let rgb = vec3<f32>(
        y + params.coef.x * v,
        y - params.coef.y * u - params.coef.z * v,
        y + params.coef.w * u,
    );
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
