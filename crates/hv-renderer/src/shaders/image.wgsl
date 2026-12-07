struct Uniforms {
    viewport_size: vec2<f32>,
    display_size: vec2<f32>,
    raw_size: vec2<f32>,
    pan: vec2<f32>,
    uv_matrix: vec4<f32>,
    bg_color: vec4<f32>,
    zoom: f32,
    gamma: f32,
    filter_mode: u32,
    flags: u32,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

@group(1) @binding(0)
var t_image: texture_2d<f32>;

@group(1) @binding(1)
var s_linear: sampler;

struct VertexOut {
    @builtin(position) pos: vec4<f32>,
};

// Fullscreen triangle without vertex buffer
@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VertexOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(3.0, 1.0)
    );
    var out: VertexOut;
    out.pos = vec4<f32>(positions[idx], 0.0, 1.0);
    return out;
}

fn fetch_clamped(coord: vec2<i32>, dims: vec2<i32>) -> vec4<f32> {
    let clamped = clamp(coord, vec2<i32>(0, 0), dims - vec2<i32>(1, 1));
    return textureLoad(t_image, clamped, 0);
}

// Catmull-Rom cubic weight (a = -0.5)
fn cubic_weight(x_in: f32) -> f32 {
    let x = abs(x_in);
    if (x <= 1.0) {
        return (1.5 * x - 2.5) * x * x + 1.0;
    } else if (x < 2.0) {
        return ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0;
    }
    return 0.0;
}

fn sample_bicubic(uv: vec2<f32>) -> vec4<f32> {
    let dims = vec2<i32>(i32(u.raw_size.x), i32(u.raw_size.y));
    let texel = uv * u.raw_size - vec2<f32>(0.5, 0.5);
    let base = vec2<i32>(floor(texel));
    let frac = texel - vec2<f32>(base);

    var accum = vec4<f32>(0.0);
    var weight_sum = 0.0;

    for (var j: i32 = -1; j <= 2; j = j + 1) {
        let wy = cubic_weight(f32(j) - frac.y);
        for (var i: i32 = -1; i <= 2; i = i + 1) {
            let wx = cubic_weight(f32(i) - frac.x);
            let w = wx * wy;
            accum += fetch_clamped(base + vec2<i32>(i, j), dims) * w;
            weight_sum += w;
        }
    }
    return clamp(accum / max(weight_sum, 1e-5), vec4<f32>(0.0), vec4<f32>(1.0));
}

fn sinc(x: f32) -> f32 {
    if (abs(x) < 1e-5) {
        return 1.0;
    }
    let px = 3.14159265359 * x;
    return sin(px) / px;
}

fn lanczos3_weight(x_in: f32) -> f32 {
    let x = abs(x_in);
    if (x >= 3.0) {
        return 0.0;
    }
    return sinc(x) * sinc(x / 3.0);
}

fn sample_lanczos3(uv: vec2<f32>) -> vec4<f32> {
    let dims = vec2<i32>(i32(u.raw_size.x), i32(u.raw_size.y));
    let texel = uv * u.raw_size - vec2<f32>(0.5, 0.5);
    let base = vec2<i32>(floor(texel));
    let frac = texel - vec2<f32>(base);

    var accum = vec4<f32>(0.0);
    var weight_sum = 0.0;

    for (var j: i32 = -2; j <= 3; j = j + 1) {
        let wy = lanczos3_weight(f32(j) - frac.y);
        for (var i: i32 = -2; i <= 3; i = i + 1) {
            let wx = lanczos3_weight(f32(i) - frac.x);
            let w = wx * wy;
            accum += fetch_clamped(base + vec2<i32>(i, j), dims) * w;
            weight_sum += w;
        }
    }
    return clamp(accum / max(weight_sum, 1e-5), vec4<f32>(0.0), vec4<f32>(1.0));
}

fn linear_to_srgb_channel(c: f32) -> f32 {
    let clamped = clamp(c, 0.0, 1.0);
    if (clamped <= 0.0031308) {
        return clamped * 12.92;
    }
    return 1.055 * pow(clamped, 1.0 / 2.4) - 0.055;
}

fn linear_to_srgb(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        linear_to_srgb_channel(rgb.r),
        linear_to_srgb_channel(rgb.g),
        linear_to_srgb_channel(rgb.b)
    );
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let center = u.viewport_size * 0.5 + u.pan;
    let scaled_size = u.display_size * u.zoom;
    let duv = (in.pos.xy - center) / scaled_size + vec2<f32>(0.5, 0.5);

    if (duv.x < 0.0 || duv.x > 1.0 || duv.y < 0.0 || duv.y > 1.0) {
        discard;
    }

    let c = duv - vec2<f32>(0.5, 0.5);
    let raw_uv = vec2<f32>(
        u.uv_matrix.x * c.x + u.uv_matrix.y * c.y,
        u.uv_matrix.z * c.x + u.uv_matrix.w * c.y
    ) + vec2<f32>(0.5, 0.5);

    var color: vec4<f32>;
    if (u.filter_mode == 0u) {
        let dims = vec2<i32>(i32(u.raw_size.x), i32(u.raw_size.y));
        let coord = vec2<i32>(floor(raw_uv * u.raw_size));
        color = fetch_clamped(coord, dims);
    } else if (u.filter_mode == 1u) {
        color = textureSampleLevel(t_image, s_linear, raw_uv, 0.0);
    } else if (u.filter_mode == 2u) {
        color = sample_bicubic(raw_uv);
    } else {
        color = sample_lanczos3(raw_uv);
    }

    // Subtle dark checkerboard behind semi-transparent images (PNG/WebP/GIF)
    if (color.a < 0.999) {
        let cell = vec2<i32>(floor(in.pos.xy / 16.0));
        let is_light = ((cell.x + cell.y) & 1) == 0;
        let checker = select(vec3<f32>(0.025, 0.025, 0.03), vec3<f32>(0.055, 0.055, 0.065), is_light);
        color = vec4<f32>(mix(checker, color.rgb, color.a), 1.0);
    }

    // Optional gamma correction (in linear space)
    if (abs(u.gamma - 1.0) > 0.001) {
        let inv_gamma = 1.0 / max(u.gamma, 0.05);
        color = vec4<f32>(pow(max(color.rgb, vec3<f32>(0.0)), vec3<f32>(inv_gamma)), 1.0);
    }

    // Encode linear -> sRGB when targeting non-sRGB swapchain (e.g., Bgra8Unorm for egui)
    var out_rgb = color.rgb;
    if ((u.flags & 2u) != 0u) {
        out_rgb = linear_to_srgb(out_rgb);
    }

    // Optional color inversion (flag bit 0, perceptual sRGB inversion)
    if ((u.flags & 1u) != 0u) {
        out_rgb = vec3<f32>(1.0) - out_rgb;
    }

    return vec4<f32>(out_rgb, 1.0);
}
