// BT.709 YUV420P / NV12 -> RGBA8 fragment shader for wgpu (DirectX 12 / Vulkan)

struct VertexOutput {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var y_tex: texture_2d<f32>;
@group(0) @binding(1) var uv_tex: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VertexOutput {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(3.0, 1.0),
        vec2<f32>(-1.0, 1.0),
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 2.0),
        vec2<f32>(2.0, 0.0),
        vec2<f32>(0.0, 0.0),
    );
    var out: VertexOutput;
    out.pos = vec4<f32>(positions[idx], 0.0, 1.0);
    out.uv = uvs[idx];
    return out;
}

@fragment
fn fs_nv12_bt709(in: VertexOutput) -> @location(0) vec4<f32> {
    let y = textureSample(y_tex, linear_sampler, in.uv).r;
    let uv = textureSample(uv_tex, linear_sampler, in.uv).rg;

    // Limited-range BT.709 matrix
    let y_adj = (y - 0.0627451) * 1.16438356;
    let cb = uv.r - 0.5;
    let cr = uv.g - 0.5;

    let r = clamp(y_adj + 1.79274107 * cr, 0.0, 1.0);
    let g = clamp(y_adj - 0.21324861 * cb - 0.53290933 * cr, 0.0, 1.0);
    let b = clamp(y_adj + 2.11240179 * cb, 0.0, 1.0);

    return vec4<f32>(r, g, b, 1.0);
}
