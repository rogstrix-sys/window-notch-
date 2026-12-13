//! Live DXGI Desktop Duplication backdrop capture, dirty-rect caching,
//! multi-pass GPU Kawase/Gaussian blur, and HLSL SDF Liquid Glass shader pipeline.

use std::time::{Duration, Instant};

use islandrs_core::config::ThemeVariant;
use islandrs_core::layout::RectF;
use windows::core::{s, Interface};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RenderTargetView, ID3D11Resource, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE,
    D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA, D3D11_BOX, D3D11_BUFFER_DESC,
    D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_FLAG_DO_NOT_WAIT,
    D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD, D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_ERROR_WAS_STILL_DRAWING, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_MOVE_RECT,
};

const HLSL_SHADER_SRC: &str = r#"
cbuffer GlassParams : register(b0) {
    float4 island_rect;     // x, y, w, h in physical px
    float4 viewport_params; // vp_w, vp_h, corner_radius, notch_mode
    float4 optic_params;    // refraction_px, dispersion_px, glass_opacity, shadow_alpha
    float4 tint_color;      // r, g, b, tint_alpha
    float4 rim_top;         // r, g, b, a
    float4 rim_bot;         // r, g, b, a
    float4 flags;           // use_backdrop, ear_radius, blur_tex_w, blur_tex_h
};

Texture2D texInput : register(t0);
SamplerState sampLinear : register(s0);

struct VSOut {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
};

VSOut VS_Quad(uint vid : SV_VertexID) {
    VSOut o;
    // Triangle strip quad from 4 vertices: (0,0),(1,0),(0,1),(1,1)
    float2 q[4] = { float2(0,0), float2(1,0), float2(0,1), float2(1,1) };
    float2 p = q[vid & 3];
    o.uv = p;
    o.pos = float4(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
    return o;
}

float4 PS_BlurH(VSOut inp) : SV_TARGET {
    float step_x = max(flags.x, 1.0) / max(flags.z, 1.0);
    float w[5] = { 0.227027, 0.1945946, 0.1216216, 0.054054, 0.016216 };
    float4 sum = texInput.SampleLevel(sampLinear, inp.uv, 0) * w[0];
    [unroll]
    for (int i = 1; i < 5; ++i) {
        float off = float(i) * step_x;
        sum += texInput.SampleLevel(sampLinear, clamp(inp.uv + float2(off, 0), 0.002, 0.998), 0) * w[i];
        sum += texInput.SampleLevel(sampLinear, clamp(inp.uv - float2(off, 0), 0.002, 0.998), 0) * w[i];
    }
    return sum;
}

float4 PS_BlurV(VSOut inp) : SV_TARGET {
    float step_y = max(flags.x, 1.0) / max(flags.w, 1.0);
    float w[5] = { 0.227027, 0.1945946, 0.1216216, 0.054054, 0.016216 };
    float4 sum = texInput.SampleLevel(sampLinear, inp.uv, 0) * w[0];
    [unroll]
    for (int i = 1; i < 5; ++i) {
        float off = float(i) * step_y;
        sum += texInput.SampleLevel(sampLinear, clamp(inp.uv + float2(0, off), 0.002, 0.998), 0) * w[i];
        sum += texInput.SampleLevel(sampLinear, clamp(inp.uv - float2(0, off), 0.002, 0.998), 0) * w[i];
    }
    return sum;
}

float4 PS_SampleLuma(VSOut inp) : SV_TARGET {
    // Sample active pill/island UV bounds (island_rect = u0, v0, u_span, v_span) with 2x2 box taps.
    float2 base_uv = island_rect.xy + inp.uv * island_rect.zw;
    float2 dx = float2(max(island_rect.z * 0.08, 0.004), 0.0);
    float2 dy = float2(0.0, max(island_rect.w * 0.12, 0.004));
    float4 c = texInput.SampleLevel(sampLinear, clamp(base_uv - dx - dy, 0.002, 0.998), 0)
             + texInput.SampleLevel(sampLinear, clamp(base_uv + dx - dy, 0.002, 0.998), 0)
             + texInput.SampleLevel(sampLinear, clamp(base_uv - dx + dy, 0.002, 0.998), 0)
             + texInput.SampleLevel(sampLinear, clamp(base_uv + dx + dy, 0.002, 0.998), 0);
    return c * 0.25;
}

float sdRoundedRect(float2 p, float2 c, float2 half_sz, float r) {
    float2 q = abs(p - c) - (half_sz - r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float sdNotchEarBezier(float u, float v, float ear, float ear_w) {
    // Tangent-continuous MacBook-style inverted cubic Bezier concave fillet:
    // P0=(ear_w, 0) -> P1=(0.45*ear_w, 0) -> P2=(0, 0.45*ear) -> P3=(0, ear).
    float2 q = float2(u, max(v, 0.0));
    float2 p0 = float2(ear_w, 0.0);
    float2 p1 = float2(0.45 * ear_w, 0.0);
    float2 p2 = float2(0.0, 0.45 * ear);
    float2 p3 = float2(0.0, ear);

    float min_d2 = 1e9;
    float2 best_b = p0;
    float2 best_tan = float2(-1.0, 0.0);
    float2 prev = p0;
    const int STEPS = 10;
    [unroll]
    for (int i = 1; i <= STEPS; ++i) {
        float t = float(i) / float(STEPS);
        float it = 1.0 - t;
        float2 b = (it * it * it) * p0
                 + (3.0 * it * it * t) * p1
                 + (3.0 * it * t * t) * p2
                 + (t * t * t) * p3;
        float2 seg = b - prev;
        float seg_len2 = max(dot(seg, seg), 1e-6);
        float h = saturate(dot(q - prev, seg) / seg_len2);
        float2 proj = prev + h * seg;
        float2 diff = q - proj;
        float d2 = dot(diff, diff);
        if (d2 < min_d2) {
            min_d2 = d2;
            best_b = proj;
            best_tan = seg;
        }
        prev = b;
    }
    float dist = sqrt(min_d2);
    float2 n_out = float2(best_tan.y, -best_tan.x);
    float side = dot(q - best_b, n_out);
    float sgn = (v > ear) ? 1.0 : ((u > ear_w) ? 1.0 : (side >= 0.0 ? 1.0 : -1.0));
    return dist * sgn;
}

float sdIslandShape(float2 p) {
    float2 c = island_rect.xy + island_rect.zw * 0.5;
    float2 hs = max(island_rect.zw * 0.5, float2(4.0, 2.0));
    float r = min(viewport_params.z, min(hs.x, hs.y));
    if (viewport_params.w > 0.5) {
        // Flush top notch: mirror top half upward so top corners are flush with y=0,
        // and carve smooth MacBook-style outward concave cubic Bezier ear fillets.
        float2 p_notch = float2(p.x, max(p.y, c.y));
        float d_body = sdRoundedRect(p_notch, float2(c.x, island_rect.y + hs.y), hs, r);
        float ear = clamp(flags.y, 1.0, hs.y * 0.9);
        float ear_w = ear * 1.15;
        float u = abs(p.x - c.x) - hs.x;
        float v = p.y - island_rect.y;
        float d_ear = sdNotchEarBezier(u, v, ear, ear_w);
        d_ear = max(d_ear, v - island_rect.w);
        return min(d_body, d_ear);
    }
    return sdRoundedRect(p, c, hs, r);
}

float4 PS_LiquidGlass(VSOut inp) : SV_TARGET {
    float2 p = inp.uv * viewport_params.xy;
    float d = sdIslandShape(p);

    // Sub-pixel smooth anti-aliasing (zero black or jagged corners at any animation frame)
    float body_cov = smoothstep(0.75, -0.75, d);
    float shadow_a = exp(-max(d, 0.0) * 0.13) * optic_params.w * (1.0 - body_cov);
    if (body_cov < 0.001 && shadow_a < 0.002) {
        return float4(0.0, 0.0, 0.0, 0.0);
    }

    float3 glass_rgb = tint_color.rgb;
    if (flags.x > 0.5) {
        // SDF normal over outer 16px lens perimeter
        float ddx_sd = sdIslandShape(p + float2(1.0, 0.0)) - sdIslandShape(p - float2(1.0, 0.0));
        float ddy_sd = sdIslandShape(p + float2(0.0, 1.0)) - sdIslandShape(p - float2(0.0, 1.0));
        float2 grad = float2(ddx_sd, ddy_sd);
        float glen = length(grad);
        float2 n = glen > 0.0001 ? grad / glen : float2(0.0, 0.0);

        float edge_band = smoothstep(-16.0, 0.0, d);
        float lens_curve = edge_band * edge_band;
        float2 uv_refract = inp.uv - n * (lens_curve * optic_params.x / max(viewport_params.xy, 1.0));
        float2 disp = n * (lens_curve * optic_params.y / max(viewport_params.xy, 1.0));

        float r_ch = texInput.SampleLevel(sampLinear, clamp(uv_refract + disp, 0.003, 0.997), 0).r;
        float g_ch = texInput.SampleLevel(sampLinear, clamp(uv_refract, 0.003, 0.997), 0).g;
        float b_ch = texInput.SampleLevel(sampLinear, clamp(uv_refract - disp, 0.003, 0.997), 0).b;

        float3 bg_sample = float3(r_ch, g_ch, b_ch);
        float bg_luma = dot(bg_sample, float3(0.2126, 0.7152, 0.0722));
        bg_sample = saturate(lerp(bg_luma.xxx, bg_sample, 1.45));
        glass_rgb = lerp(bg_sample, tint_color.rgb, tint_color.a);
    }

    // Crisp top-weighted Fresnel inner edge highlight (0.28 -> 0.06) + 0.5px outer dark hairline
    float y_rel = p.y - island_rect.y;
    float y_frac = saturate(y_rel / max(island_rect.w, 1.0));
    float bezel_blend = (viewport_params.w > 0.5) ? (0.20 + 0.80 * smoothstep(0.0, 3.5, y_rel)) : 1.0;
    float rim_mask = smoothstep(-1.85, -0.75, d) * smoothstep(0.35, -0.45, d) * bezel_blend;
    float4 rim_col = lerp(rim_top, rim_bot, pow(y_frac, 0.75));
    glass_rgb = lerp(glass_rgb, rim_col.rgb, rim_mask * rim_col.a);

    float hairline_band = smoothstep(-0.35, 0.12, d) * smoothstep(0.75, 0.22, d) * bezel_blend;
    float hairline_a = hairline_band * 0.28;

    float fill_opacity = (flags.x > 0.5 || tint_color.a > 0.98 || optic_params.z <= 0.001)
        ? optic_params.z
        : clamp(tint_color.a, 0.45, 0.72);
    float fill_a = body_cov * fill_opacity;
    float out_a = saturate(fill_a + shadow_a + hairline_a * (1.0 - body_cov));
    float3 out_rgb = glass_rgb * fill_a * (1.0 - hairline_a);
    return float4(out_rgb, out_a);
}
"#;

pub struct GlassDrawParams<'a> {
    pub target_rtv: &'a ID3D11RenderTargetView,
    pub rect_dip: RectF,
    pub corner_radius_dip: f32,
    pub notch_mode: bool,
    pub expand_t: f32,
    pub dpi: f32,
    pub theme: ThemeVariant,
    pub refraction_enabled: bool,
    pub backdrop_luma: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GlassConstantBuffer {
    island_rect: [f32; 4],
    viewport_params: [f32; 4],
    optic_params: [f32; 4],
    tint_color: [f32; 4],
    rim_top: [f32; 4],
    rim_bot: [f32; 4],
    flags: [f32; 4],
}

/// Minimum interval between DXGI Desktop Duplication captures when settled (<= 30 Hz).
const MIN_CAPTURE_INTERVAL: Duration = Duration::from_millis(34);
/// Hold duration that freezes backdrop capture while an expand/collapse transition is active.
const TRANSITION_HOLD_DURATION: Duration = Duration::from_millis(45);
/// Minimum interval between perceptual luminance samples (<= 2 Hz, >= 500ms).
const LUMA_SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
const LUMA_TEX_W: u32 = 4;
const LUMA_TEX_H: u32 = 4;
/// Extra margin (in physical px) around active pill bounds for blur/refraction edge samples.
const PILL_CROP_MARGIN_PX: i32 = 24;

#[inline]
pub fn perceptual_luma_u8(b: u8, g: u8, r: u8) -> f32 {
    ((0.2126 * (r as f32) + 0.7152 * (g as f32) + 0.0722 * (b as f32)) / 255.0).clamp(0.0, 1.0)
}

#[inline]
fn should_sample_luma(
    has_live_backdrop: bool,
    luma_dirty: bool,
    copy_pending: bool,
    now: Instant,
    last_sample_at: Option<Instant>,
) -> bool {
    if !has_live_backdrop || !luma_dirty || copy_pending {
        return false;
    }
    last_sample_at.is_none_or(|last| now.saturating_duration_since(last) >= LUMA_SAMPLE_INTERVAL)
}

#[inline]
fn adaptive_glass_params(
    theme: ThemeVariant,
    backdrop_luma: f32,
    has_live_backdrop: bool,
) -> ([f32; 4], f32, f32, [f32; 4], [f32; 4], f32) {
    let luma = backdrop_luma.clamp(0.0, 1.0);
    let t = ((luma - 0.05) / 0.95).clamp(0.0, 1.0);
    let t_smooth = t * t * (3.0 - 2.0 * t);
    let use_bd = if has_live_backdrop { 1.0 } else { 0.0 };

    match theme {
        ThemeVariant::LiquidGlass => {
            // Over bright white (L ~ 1.0): dark scrim tint alpha ~0.62 so white UI pops.
            // Over dark IDE (L ~ 0.05): translucent tint alpha ~0.26.
            let tint_r = (20.0 - 7.0 * t_smooth) / 255.0;
            let tint_g = (22.0 - 7.0 * t_smooth) / 255.0;
            let tint_b = (28.0 - 7.0 * t_smooth) / 255.0;
            let tint_a = 0.26 + 0.36 * t_smooth;
            let opacity = if has_live_backdrop {
                0.95 + 0.02 * t_smooth
            } else {
                tint_a.clamp(0.45, 0.72)
            };
            let rim_top = [1.0, 1.0, 1.0, 0.28 - 0.04 * t_smooth];
            let rim_bot = [1.0, 1.0, 1.0, 0.06 + 0.02 * t_smooth];
            let shadow_a = 0.36 + 0.14 * t_smooth;
            ([tint_r, tint_g, tint_b, tint_a], opacity, use_bd, rim_top, rim_bot, shadow_a)
        }
        ThemeVariant::Light => {
            // Light glass carries dark text: thicken frosted white over dark IDEs, stay translucent over white,
            // and boost outer shadow on bright white so edges stay distinct.
            let tint_a = 0.72 - 0.30 * t_smooth;
            let opacity = if has_live_backdrop {
                0.95
            } else {
                tint_a.clamp(0.45, 0.72)
            };
            let shadow_a = 0.22 + 0.12 * t_smooth;
            (
                [242.0 / 255.0, 246.0 / 255.0, 1.0, tint_a],
                opacity,
                use_bd,
                [1.0, 1.0, 1.0, 0.65],
                [1.0, 1.0, 1.0, 0.16],
                shadow_a,
            )
        }
        ThemeVariant::FrostedGraphite => {
            let tint_r = (34.0 - 12.0 * t_smooth) / 255.0;
            let tint_g = (38.0 - 12.0 * t_smooth) / 255.0;
            let tint_b = (50.0 - 14.0 * t_smooth) / 255.0;
            let tint_a = 0.68 + 0.18 * t_smooth;
            let opacity = if has_live_backdrop {
                0.95 + 0.02 * t_smooth
            } else {
                tint_a.clamp(0.45, 0.72)
            };
            let shadow_a = 0.34 + 0.12 * t_smooth;
            (
                [tint_r, tint_g, tint_b, tint_a],
                opacity,
                use_bd,
                [1.0, 1.0, 1.0, 0.32],
                [1.0, 1.0, 1.0, 0.08],
                shadow_a,
            )
        }
        ThemeVariant::ObsidianBlack => (
            [6.0 / 255.0, 7.0 / 255.0, 10.0 / 255.0, 1.0],
            0.97,
            0.0,
            [1.0, 1.0, 1.0, 0.24],
            [1.0, 1.0, 1.0, 0.06],
            0.40,
        ),
        ThemeVariant::WindowsAcrylic => (
            [0.0, 0.0, 0.0, 0.0],
            0.0,
            0.0,
            [1.0, 1.0, 1.0, 0.40],
            [1.0, 1.0, 1.0, 0.08],
            0.0,
        ),
    }
}

#[inline]
pub fn blur_target_dims(width_px: u32, height_px: u32) -> (u32, u32) {
    ((width_px / 4).max(16), (height_px / 4).max(16))
}

#[inline]
fn should_skip_backdrop_capture(
    has_live_backdrop: bool,
    timeout_ms: u32,
    now: Instant,
    last_capture_at: Option<Instant>,
    transition_hold_until: Option<Instant>,
) -> bool {
    if !has_live_backdrop || timeout_ms > 0 {
        return false;
    }
    if transition_hold_until.is_some_and(|until| now < until) {
        return true;
    }
    last_capture_at.is_some_and(|last| now.saturating_duration_since(last) < MIN_CAPTURE_INTERVAL)
}

pub struct LiquidGlassPipeline {
    d3d_device: ID3D11Device,
    d3d_ctx: ID3D11DeviceContext,
    vs_quad: ID3D11VertexShader,
    ps_blur_h: ID3D11PixelShader,
    ps_blur_v: ID3D11PixelShader,
    ps_glass: ID3D11PixelShader,
    ps_luma: ID3D11PixelShader,
    cbuf: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    blend_replace: ID3D11BlendState,

    // Backdrop & multi-pass blur targets (pre-allocated, resized only on DPI/monitor change)
    width_px: u32,
    height_px: u32,
    crop_tex: ID3D11Texture2D,
    crop_srv: ID3D11ShaderResourceView,
    blur_a_rtv: ID3D11RenderTargetView,
    blur_a_srv: ID3D11ShaderResourceView,
    blur_b_rtv: ID3D11RenderTargetView,
    blur_b_srv: ID3D11ShaderResourceView,
    blur_w: u32,
    blur_h: u32,

    // Pre-allocated 4x4 GPU downsample + non-blocking staging readback for <= 2 Hz luma sampling
    luma_rt_tex: ID3D11Texture2D,
    luma_rtv: ID3D11RenderTargetView,
    luma_staging_tex: ID3D11Texture2D,
    backdrop_luma: f32,
    last_luma_sample_at: Option<Instant>,
    luma_copy_pending: bool,
    luma_dirty: bool,

    dupl: Option<IDXGIOutputDuplication>,
    dupl_monitor: usize,
    dirty_rects: Vec<RECT>,
    move_rects: Vec<DXGI_OUTDUPL_MOVE_RECT>,
    has_live_backdrop: bool,
    active_pill_px: RECT,
    captured_bounds_px: RECT,
    stale_outer_region: bool,
    need_expand_refresh: bool,
    last_capture_at: Option<Instant>,
    transition_hold_until: Option<Instant>,
}

impl LiquidGlassPipeline {
    pub fn new(
        d3d_device: ID3D11Device,
        d3d_ctx: ID3D11DeviceContext,
        width_px: u32,
        height_px: u32,
        monitor_index: usize,
    ) -> windows::core::Result<Self> {
        unsafe {
            let vs_blob = compile_shader(HLSL_SHADER_SRC, "VS_Quad", "vs_5_0")?;
            let ps_bh_blob = compile_shader(HLSL_SHADER_SRC, "PS_BlurH", "ps_5_0")?;
            let ps_bv_blob = compile_shader(HLSL_SHADER_SRC, "PS_BlurV", "ps_5_0")?;
            let ps_g_blob = compile_shader(HLSL_SHADER_SRC, "PS_LiquidGlass", "ps_5_0")?;
            let ps_l_blob = compile_shader(HLSL_SHADER_SRC, "PS_SampleLuma", "ps_5_0")?;

            let mut vs_quad = None;
            d3d_device.CreateVertexShader(blob_bytes(&vs_blob), None, Some(&mut vs_quad))?;
            let mut ps_blur_h = None;
            d3d_device.CreatePixelShader(blob_bytes(&ps_bh_blob), None, Some(&mut ps_blur_h))?;
            let mut ps_blur_v = None;
            d3d_device.CreatePixelShader(blob_bytes(&ps_bv_blob), None, Some(&mut ps_blur_v))?;
            let mut ps_glass = None;
            d3d_device.CreatePixelShader(blob_bytes(&ps_g_blob), None, Some(&mut ps_glass))?;
            let mut ps_luma = None;
            d3d_device.CreatePixelShader(blob_bytes(&ps_l_blob), None, Some(&mut ps_luma))?;

            let cbuf_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<GlassConstantBuffer>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut cbuf = None;
            d3d_device.CreateBuffer(&cbuf_desc, None, Some(&mut cbuf))?;

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            d3d_device.CreateSamplerState(&samp_desc, Some(&mut sampler))?;

            let blend_desc = D3D11_BLEND_DESC {
                RenderTarget: [
                    D3D11_RENDER_TARGET_BLEND_DESC {
                        BlendEnable: false.into(),
                        SrcBlend: D3D11_BLEND_SRC_ALPHA,
                        DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                        BlendOp: D3D11_BLEND_OP_ADD,
                        SrcBlendAlpha: D3D11_BLEND_ONE,
                        DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                        BlendOpAlpha: D3D11_BLEND_OP_ADD,
                        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
                    },
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                ],
                ..Default::default()
            };
            let mut blend_replace = None;
            d3d_device.CreateBlendState(&blend_desc, Some(&mut blend_replace))?;

            let (crop_tex, crop_srv, blur_a_rtv, blur_a_srv, blur_b_rtv, blur_b_srv, blur_w, blur_h) =
                create_backdrop_targets(&d3d_device, width_px, height_px)?;
            let (luma_rt_tex, luma_rtv, luma_staging_tex) = create_luma_targets(&d3d_device)?;

            let dupl = create_duplication(&d3d_device, monitor_index);

            Ok(Self {
                d3d_device,
                d3d_ctx,
                vs_quad: vs_quad.unwrap(),
                ps_blur_h: ps_blur_h.unwrap(),
                ps_blur_v: ps_blur_v.unwrap(),
                ps_glass: ps_glass.unwrap(),
                ps_luma: ps_luma.unwrap(),
                cbuf: cbuf.unwrap(),
                sampler: sampler.unwrap(),
                blend_replace: blend_replace.unwrap(),
                width_px: width_px.max(1),
                height_px: height_px.max(1),
                crop_tex,
                crop_srv,
                blur_a_rtv,
                blur_a_srv,
                blur_b_rtv,
                blur_b_srv,
                blur_w,
                blur_h,
                luma_rt_tex,
                luma_rtv,
                luma_staging_tex,
                backdrop_luma: 0.15,
                last_luma_sample_at: None,
                luma_copy_pending: false,
                luma_dirty: false,
                dupl,
                dupl_monitor: monitor_index,
                dirty_rects: Vec::with_capacity(32),
                move_rects: Vec::with_capacity(16),
                has_live_backdrop: false,
                active_pill_px: default_collapsed_pill_px(width_px, height_px),
                captured_bounds_px: RECT::default(),
                stale_outer_region: false,
                need_expand_refresh: false,
                last_capture_at: None,
                transition_hold_until: None,
            })
        }
    }

    /// Updates the current active pill/island bounds in host-local physical pixels so
    /// DXGI dirty-rect intersection and `CopySubresourceRegion` target only the active pill.
    pub fn set_active_pill_bounds(
        &mut self,
        rect_dip: RectF,
        notch_mode: bool,
        expand_t: f32,
        dpi: f32,
    ) {
        let next = compute_active_pill_local_px(
            rect_dip,
            notch_mode,
            expand_t,
            dpi,
            self.width_px,
            self.height_px,
        );
        if self.has_live_backdrop
            && self.stale_outer_region
            && !rect_contains(self.captured_bounds_px, next)
        {
            self.need_expand_refresh = true;
        }
        self.active_pill_px = next;
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32, monitor_index: usize) {
        if self.width_px == width_px.max(1)
            && self.height_px == height_px.max(1)
            && self.dupl_monitor == monitor_index
        {
            return;
        }
        self.width_px = width_px.max(1);
        self.height_px = height_px.max(1);
        if self.dupl_monitor != monitor_index {
            self.dupl_monitor = monitor_index;
            self.dupl = create_duplication(&self.d3d_device, monitor_index);
        }
        if let Ok((ct, cs, ba_r, ba_s, bb_r, bb_s, bw, bh)) =
            unsafe { create_backdrop_targets(&self.d3d_device, self.width_px, self.height_px) }
        {
            self.crop_tex = ct;
            self.crop_srv = cs;
            self.blur_a_rtv = ba_r;
            self.blur_a_srv = ba_s;
            self.blur_b_rtv = bb_r;
            self.blur_b_srv = bb_s;
            self.blur_w = bw;
            self.blur_h = bh;
            self.has_live_backdrop = false;
            self.active_pill_px = default_collapsed_pill_px(self.width_px, self.height_px);
            self.captured_bounds_px = RECT::default();
            self.stale_outer_region = false;
            self.need_expand_refresh = false;
            self.luma_copy_pending = false;
            self.luma_dirty = false;
        }
    }

    /// Returns the most recently sampled perceptual luminance (`0.0..=1.0`) of the backdrop
    /// behind the notch/island.
    pub fn backdrop_luminance(&self) -> f32 {
        self.backdrop_luma
    }

    /// Uploads a synthetic solid BGR backdrop texture for testing white browser / bright wallpaper /
    /// dark IDE contrast adaptation offline without Desktop Duplication.
    pub fn set_synthetic_backdrop_solid(&mut self, b: u8, g: u8, r: u8) {
        let w = self.width_px.max(1);
        let h = self.height_px.max(1);
        let pixel = [b, g, r, 255u8];
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            bgra.extend_from_slice(&pixel);
        }
        unsafe {
            self.d3d_ctx.UpdateSubresource(
                &self.crop_tex,
                0,
                None,
                bgra.as_ptr() as *const core::ffi::c_void,
                w * 4,
                0,
            );
        }
        self.has_live_backdrop = true;
        self.run_multi_pass_blur();
        self.backdrop_luma = perceptual_luma_u8(b, g, r);
        self.luma_copy_pending = false;
        self.luma_dirty = false;
    }

    unsafe fn try_read_pending_luma(&mut self) {
        if !self.luma_copy_pending {
            return;
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let hr = self.d3d_ctx.Map(
            &self.luma_staging_tex,
            0,
            D3D11_MAP_READ,
            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
            Some(&mut mapped),
        );
        match hr {
            Ok(()) => {
                let row_pitch = mapped.RowPitch as usize;
                let bytes = std::slice::from_raw_parts(
                    mapped.pData as *const u8,
                    row_pitch * (LUMA_TEX_H as usize),
                );
                let mut sum_luma = 0.0f32;
                let mut count = 0u32;
                for y in 0..LUMA_TEX_H as usize {
                    let row = &bytes[y * row_pitch..y * row_pitch + (LUMA_TEX_W as usize) * 4];
                    for x in 0..LUMA_TEX_W as usize {
                        let b = row[x * 4];
                        let g = row[x * 4 + 1];
                        let r = row[x * 4 + 2];
                        sum_luma += perceptual_luma_u8(b, g, r);
                        count += 1;
                    }
                }
                self.d3d_ctx.Unmap(&self.luma_staging_tex, 0);
                if count > 0 {
                    self.backdrop_luma = (sum_luma / count as f32).clamp(0.0, 1.0);
                }
                self.luma_copy_pending = false;
            }
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                // Non-blocking: GPU copy still in flight, retry next poll without stalling.
            }
            Err(_) => {
                self.luma_copy_pending = false;
            }
        }
    }

    unsafe fn schedule_luma_sample_if_due(&mut self, now: Instant) {
        if !should_sample_luma(
            self.has_live_backdrop,
            self.luma_dirty,
            self.luma_copy_pending,
            now,
            self.last_luma_sample_at,
        ) {
            return;
        }
        let w_f = self.width_px.max(1) as f32;
        let h_f = self.height_px.max(1) as f32;
        let u0 = (self.active_pill_px.left as f32 / w_f).clamp(0.0, 0.99);
        let v0 = (self.active_pill_px.top as f32 / h_f).clamp(0.0, 0.99);
        let u_span = ((self.active_pill_px.right - self.active_pill_px.left).max(1) as f32 / w_f)
            .clamp(0.01, 1.0 - u0);
        let v_span = ((self.active_pill_px.bottom - self.active_pill_px.top).max(1) as f32 / h_f)
            .clamp(0.01, 1.0 - v0);
        self.write_cbuf(&GlassConstantBuffer {
            island_rect: [u0, v0, u_span, v_span],
            viewport_params: [0.0; 4],
            optic_params: [0.0; 4],
            tint_color: [0.0; 4],
            rim_top: [0.0; 4],
            rim_bot: [0.0; 4],
            flags: [0.0; 4],
        });

        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: LUMA_TEX_W as f32,
            Height: LUMA_TEX_H as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let null_srv: [Option<ID3D11ShaderResourceView>; 1] = [None];
        let null_rtv: [Option<ID3D11RenderTargetView>; 1] = [None];
        self.d3d_ctx.RSSetViewports(Some(&[vp]));
        self.d3d_ctx
            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        self.d3d_ctx.VSSetShader(&self.vs_quad, None);
        self.d3d_ctx.PSSetShader(&self.ps_luma, None);
        self.d3d_ctx
            .PSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
        self.d3d_ctx
            .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
        self.d3d_ctx
            .OMSetBlendState(&self.blend_replace, None, 0xFFFF_FFFF);
        self.d3d_ctx
            .OMSetRenderTargets(Some(&[Some(self.luma_rtv.clone())]), None);
        self.d3d_ctx
            .PSSetShaderResources(0, Some(&[Some(self.blur_b_srv.clone())]));
        self.d3d_ctx.Draw(4, 0);
        self.d3d_ctx.PSSetShaderResources(0, Some(&null_srv));
        self.d3d_ctx.OMSetRenderTargets(Some(&null_rtv), None);

        let dst_res: ID3D11Resource = self.luma_staging_tex.clone().into();
        let src_res: ID3D11Resource = self.luma_rt_tex.clone().into();
        self.d3d_ctx.CopyResource(&dst_res, &src_res);

        self.luma_copy_pending = true;
        self.luma_dirty = false;
        self.last_luma_sample_at = Some(now);
    }

    /// Marks whether an expand/collapse spring transition is currently active.
    /// While active, backdrop capture is frozen so the GPU reuses the cached blurred
    /// backdrop texture at full VSync refresh rate.
    pub fn set_transition_active(&mut self, active: bool) {
        if active {
            self.transition_hold_until = Some(Instant::now() + TRANSITION_HOLD_DURATION);
        } else {
            self.transition_hold_until = None;
        }
    }

    /// Polls DXGI Desktop Duplication with 0ms timeout, decoupled from animation frames
    /// and rate-limited to `<= 30Hz` (`>= 33ms` min interval) when settled.
    /// Returns `true` only when `AccumulatedFrames > 0` and a dirty/move rect intersects
    /// the current active pill screen bounds (zero copy, blur, or shader dispatches otherwise).
    pub fn update_backdrop_if_dirty(
        &mut self,
        win_x_on_mon: i32,
        win_y_on_mon: i32,
        timeout_ms: u32,
    ) -> bool {
        let now = Instant::now();
        unsafe {
            self.try_read_pending_luma();
        }
        if should_skip_backdrop_capture(
            self.has_live_backdrop,
            timeout_ms,
            now,
            self.last_capture_at,
            self.transition_hold_until,
        ) {
            if self.transition_hold_until.is_none_or(|until| now >= until) {
                unsafe {
                    self.schedule_luma_sample_if_due(now);
                }
            }
            return false;
        }

        if self.dupl.is_none() {
            self.dupl = create_duplication(&self.d3d_device, self.dupl_monitor);
        }
        let Some(ref dupl) = self.dupl else {
            return false;
        };

        self.last_capture_at = Some(now);
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        let hr = unsafe { dupl.AcquireNextFrame(timeout_ms, &mut frame_info, &mut res) };
        match hr {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                unsafe {
                    self.schedule_luma_sample_if_due(now);
                }
                return false;
            }
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                self.dupl = None;
                self.stale_outer_region = true;
                self.need_expand_refresh = true;
                return false;
            }
            Err(_) => return false,
        }

        // Static desktop or cursor-only update: ZERO copy, ZERO blur, ZERO shader dispatches
        // once a live backdrop exists and no expand refresh is pending.
        if self.has_live_backdrop && !self.need_expand_refresh && frame_info.AccumulatedFrames == 0 {
            unsafe {
                let _ = dupl.ReleaseFrame();
            }
            return false;
        }

        let pill_screen_rect = offset_rect(self.active_pill_px, win_x_on_mon, win_y_on_mon);
        let host_screen_rect = RECT {
            left: win_x_on_mon,
            top: win_y_on_mon,
            right: win_x_on_mon + self.width_px as i32,
            bottom: win_y_on_mon + self.height_px as i32,
        };

        let mut dirty = !self.has_live_backdrop || self.need_expand_refresh;
        let mut outer_dirty = false;
        let mut copied = false;

        unsafe {
            let mut dirty_count = 0usize;
            let mut move_count = 0usize;
            if frame_info.TotalMetadataBufferSize > 0 {
                let mut req = 0u32;
                let max_dirty = (frame_info.TotalMetadataBufferSize as usize)
                    / std::mem::size_of::<RECT>().max(1);
                if self.dirty_rects.len() < max_dirty {
                    self.dirty_rects.resize(max_dirty.max(16), RECT::default());
                }
                let byte_cap = (self.dirty_rects.len() * std::mem::size_of::<RECT>()) as u32;
                if dupl
                    .GetFrameDirtyRects(byte_cap, self.dirty_rects.as_mut_ptr(), &mut req)
                    .is_ok()
                {
                    dirty_count = (req as usize) / std::mem::size_of::<RECT>();
                }

                let max_move = (frame_info.TotalMetadataBufferSize as usize)
                    / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>().max(1);
                if self.move_rects.len() < max_move {
                    self.move_rects
                        .resize(max_move.max(8), DXGI_OUTDUPL_MOVE_RECT::default());
                }
                let move_cap =
                    (self.move_rects.len() * std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32;
                let mut mreq = 0u32;
                if dupl
                    .GetFrameMoveRects(move_cap, self.move_rects.as_mut_ptr(), &mut mreq)
                    .is_ok()
                {
                    move_count = (mreq as usize) / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
                }
            }

            let (pill_hit, outer_hit) = classify_backdrop_dirty(
                frame_info.AccumulatedFrames,
                self.has_live_backdrop,
                self.need_expand_refresh,
                pill_screen_rect,
                host_screen_rect,
                &self.dirty_rects[..dirty_count],
                &self.move_rects[..move_count],
            );
            dirty |= pill_hit;
            outer_dirty |= outer_hit;

            if outer_dirty {
                self.stale_outer_region = true;
            }

            if dirty {
                let copy_local = if !self.has_live_backdrop {
                    RECT {
                        left: 0,
                        top: 0,
                        right: self.width_px as i32,
                        bottom: self.height_px as i32,
                    }
                } else {
                    compute_pill_crop_local_px(self.active_pill_px, self.width_px, self.height_px)
                };
                if let Some(desktop_res) = res {
                    if let Ok(desktop_tex) = desktop_res.cast::<ID3D11Texture2D>() {
                        let mut ddesc = D3D11_TEXTURE2D_DESC::default();
                        desktop_tex.GetDesc(&mut ddesc);
                        let src_l = (win_x_on_mon + copy_local.left)
                            .clamp(0, ddesc.Width.saturating_sub(1) as i32)
                            as u32;
                        let src_t = (win_y_on_mon + copy_local.top)
                            .clamp(0, ddesc.Height.saturating_sub(1) as i32)
                            as u32;
                        let req_w = (copy_local.right - copy_local.left).max(0) as u32;
                        let req_h = (copy_local.bottom - copy_local.top).max(0) as u32;
                        let copy_w = req_w
                            .min(self.width_px.saturating_sub(copy_local.left.max(0) as u32))
                            .min(ddesc.Width.saturating_sub(src_l));
                        let copy_h = req_h
                            .min(self.height_px.saturating_sub(copy_local.top.max(0) as u32))
                            .min(ddesc.Height.saturating_sub(src_t));
                        if copy_w > 0 && copy_h > 0 {
                            let src_box = D3D11_BOX {
                                left: src_l,
                                top: src_t,
                                front: 0,
                                right: src_l + copy_w,
                                bottom: src_t + copy_h,
                                back: 1,
                            };
                            let dst_x = copy_local.left.max(0) as u32;
                            let dst_y = copy_local.top.max(0) as u32;
                            let dst_res: ID3D11Resource = self.crop_tex.clone().into();
                            let src_res: ID3D11Resource = desktop_tex.into();
                            self.d3d_ctx.CopySubresourceRegion(
                                &dst_res,
                                0,
                                dst_x,
                                dst_y,
                                0,
                                &src_res,
                                0,
                                Some(&src_box),
                            );
                            if !self.has_live_backdrop {
                                self.stale_outer_region = false;
                            }
                            self.captured_bounds_px = copy_local;
                            self.need_expand_refresh = false;
                            self.has_live_backdrop = true;
                            copied = true;
                        }
                    }
                }
            }
            let _ = dupl.ReleaseFrame();
        }

        if copied {
            self.run_multi_pass_blur();
            self.luma_dirty = true;
            unsafe {
                self.schedule_luma_sample_if_due(now);
            }
            return true;
        }
        false
    }

    /// Runs 2-stage separable wide Gaussian/Kawase blur (radius ~20px) into `blur_b_srv`.
    fn run_multi_pass_blur(&self) {
        unsafe {
            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.blur_w as f32,
                Height: self.blur_h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.d3d_ctx.RSSetViewports(Some(&[vp]));
            self.d3d_ctx
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            self.d3d_ctx.VSSetShader(&self.vs_quad, None);
            self.d3d_ctx
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.d3d_ctx
                .OMSetBlendState(&self.blend_replace, None, 0xFFFF_FFFF);

            let steps = [0.75f32, 1.5f32];
            let mut src_srv = self.crop_srv.clone();
            for step_scale in steps {
                self.write_cbuf(&GlassConstantBuffer {
                    island_rect: [0.0; 4],
                    viewport_params: [0.0; 4],
                    optic_params: [0.0; 4],
                    tint_color: [0.0; 4],
                    rim_top: [0.0; 4],
                    rim_bot: [0.0; 4],
                    flags: [step_scale, 0.0, self.blur_w as f32, self.blur_h as f32],
                });
                self.d3d_ctx
                    .PSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));

                // Horizontal pass -> blur_a_rtv
                let null_srv: [Option<ID3D11ShaderResourceView>; 1] = [None];
                self.d3d_ctx
                    .OMSetRenderTargets(Some(&[Some(self.blur_a_rtv.clone())]), None);
                self.d3d_ctx.PSSetShader(&self.ps_blur_h, None);
                self.d3d_ctx.PSSetShaderResources(0, Some(&[Some(src_srv)]));
                self.d3d_ctx.Draw(4, 0);
                self.d3d_ctx.PSSetShaderResources(0, Some(&null_srv));

                // Vertical pass -> blur_b_rtv
                self.d3d_ctx
                    .OMSetRenderTargets(Some(&[Some(self.blur_b_rtv.clone())]), None);
                self.d3d_ctx.PSSetShader(&self.ps_blur_v, None);
                self.d3d_ctx
                    .PSSetShaderResources(0, Some(&[Some(self.blur_a_srv.clone())]));
                self.d3d_ctx.Draw(4, 0);
                self.d3d_ctx.PSSetShaderResources(0, Some(&null_srv));

                src_srv = self.blur_b_srv.clone();
            }
        }
    }

    pub fn render_glass_surface(&self, p: &GlassDrawParams<'_>) {
        let scale = p.dpi / 96.0;
        let (tint, opacity, use_backdrop, rim_top, rim_bot, shadow_a) =
            adaptive_glass_params(p.theme, p.backdrop_luma, self.has_live_backdrop);

        let ear_px = (10.0 * (1.0 - 0.15 * p.expand_t)) * scale;
        let refract_px = if p.refraction_enabled { 12.0 * scale } else { 0.0 };
        let disp_px = if p.refraction_enabled { 2.2 * scale } else { 0.0 };

        let cb = GlassConstantBuffer {
            island_rect: [
                p.rect_dip.x * scale,
                p.rect_dip.y * scale,
                p.rect_dip.w * scale,
                p.rect_dip.h * scale,
            ],
            viewport_params: [
                self.width_px as f32,
                self.height_px as f32,
                p.corner_radius_dip * scale,
                if p.notch_mode { 1.0 } else { 0.0 },
            ],
            optic_params: [refract_px, disp_px, opacity, shadow_a],
            tint_color: tint,
            rim_top,
            rim_bot,
            flags: [use_backdrop, ear_px, self.blur_w as f32, self.blur_h as f32],
        };

        unsafe {
            self.write_cbuf(&cb);
            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.width_px as f32,
                Height: self.height_px as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.d3d_ctx.RSSetViewports(Some(&[vp]));
            self.d3d_ctx
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            self.d3d_ctx.VSSetShader(&self.vs_quad, None);
            self.d3d_ctx.PSSetShader(&self.ps_glass, None);
            self.d3d_ctx
                .PSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            self.d3d_ctx
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.d3d_ctx
                .PSSetShaderResources(0, Some(&[Some(self.blur_b_srv.clone())]));
            self.d3d_ctx
                .OMSetBlendState(&self.blend_replace, None, 0xFFFF_FFFF);
            self.d3d_ctx
                .OMSetRenderTargets(Some(&[Some(p.target_rtv.clone())]), None);
            self.d3d_ctx.Draw(4, 0);
            let null_srv: [Option<ID3D11ShaderResourceView>; 1] = [None];
            self.d3d_ctx.PSSetShaderResources(0, Some(&null_srv));
            let null_rtv: [Option<ID3D11RenderTargetView>; 1] = [None];
            self.d3d_ctx.OMSetRenderTargets(Some(&null_rtv), None);
        }
    }

    /// Uploads a synthetic colorful desktop texture for offline screenshot tests if no desktop frame arrived yet.
    pub fn seed_fallback_gradient_if_empty(&mut self) {
        if self.has_live_backdrop {
            return;
        }
        let w = self.width_px.max(1);
        let h = self.height_px.max(1);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let mut luma_sum = 0.0f32;
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                let b = (75.0 + 130.0 * fx + 40.0 * (fy * core::f32::consts::TAU).sin()).clamp(0.0, 255.0) as u8;
                let g = (48.0 + 110.0 * fy + 55.0 * (fx * 9.0).cos()).clamp(0.0, 255.0) as u8;
                let r = (110.0 + 120.0 * (1.0 - fx) + 25.0 * (fy * 4.0).cos()).clamp(0.0, 255.0) as u8;
                let off = ((y * w + x) * 4) as usize;
                bgra[off] = b;
                bgra[off + 1] = g;
                bgra[off + 2] = r;
                bgra[off + 3] = 255;
                luma_sum += perceptual_luma_u8(b, g, r);
            }
        }
        unsafe {
            self.d3d_ctx.UpdateSubresource(
                &self.crop_tex,
                0,
                None,
                bgra.as_ptr() as *const core::ffi::c_void,
                w * 4,
                0,
            );
        }
        self.has_live_backdrop = true;
        self.run_multi_pass_blur();
        self.backdrop_luma = (luma_sum / (w * h) as f32).clamp(0.0, 1.0);
        self.luma_copy_pending = false;
        self.luma_dirty = false;
    }

    unsafe fn write_cbuf(&self, data: &GlassConstantBuffer) {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if self
            .d3d_ctx
            .Map(&self.cbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
            .is_ok()
        {
            std::ptr::copy_nonoverlapping(
                data as *const GlassConstantBuffer,
                mapped.pData as *mut GlassConstantBuffer,
                1,
            );
            self.d3d_ctx.Unmap(&self.cbuf, 0);
        }
    }
}

unsafe fn compile_shader(src: &str, entry: &str, target: &str) -> windows::core::Result<ID3DBlob> {
    let entry_c = std::ffi::CString::new(entry).unwrap();
    let target_c = std::ffi::CString::new(target).unwrap();
    let mut code: Option<ID3DBlob> = None;
    let mut errs: Option<ID3DBlob> = None;
    let hr = D3DCompile(
        src.as_ptr() as *const core::ffi::c_void,
        src.len(),
        s!("glass.hlsl"),
        None,
        None,
        windows::core::PCSTR(entry_c.as_ptr() as *const u8),
        windows::core::PCSTR(target_c.as_ptr() as *const u8),
        1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
        0,
        &mut code,
        Some(&mut errs),
    );
    if let Err(e) = hr {
        if let Some(eb) = errs {
            let msg = std::slice::from_raw_parts(eb.GetBufferPointer() as *const u8, eb.GetBufferSize());
            eprintln!("HLSL error: {}", String::from_utf8_lossy(msg));
        }
        return Err(e);
    }
    Ok(code.unwrap())
}

unsafe fn blob_bytes(b: &ID3DBlob) -> &[u8] {
    std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())
}

fn create_duplication(d3d_device: &ID3D11Device, monitor_index: usize) -> Option<IDXGIOutputDuplication> {
    unsafe {
        let dxgi_dev: IDXGIDevice = d3d_device.cast().ok()?;
        let adapter = dxgi_dev.GetAdapter().ok()?;
        let out = adapter
            .EnumOutputs(monitor_index as u32)
            .or_else(|_| adapter.EnumOutputs(0))
            .ok()?;
        let out1: IDXGIOutput1 = out.cast().ok()?;
        out1.DuplicateOutput(d3d_device).ok()
    }
}

#[allow(clippy::type_complexity)]
unsafe fn create_backdrop_targets(
    d3d_device: &ID3D11Device,
    width_px: u32,
    height_px: u32,
) -> windows::core::Result<(
    ID3D11Texture2D,
    ID3D11ShaderResourceView,
    ID3D11RenderTargetView,
    ID3D11ShaderResourceView,
    ID3D11RenderTargetView,
    ID3D11ShaderResourceView,
    u32,
    u32,
)> {
    let crop_desc = D3D11_TEXTURE2D_DESC {
        Width: width_px.max(1),
        Height: height_px.max(1),
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let mut crop_tex = None;
    d3d_device.CreateTexture2D(&crop_desc, None, Some(&mut crop_tex))?;
    let crop_tex = crop_tex.unwrap();
    let mut crop_srv = None;
    d3d_device.CreateShaderResourceView(&crop_tex, None, Some(&mut crop_srv))?;

    let (blur_w, blur_h) = blur_target_dims(width_px, height_px);
    let blur_desc = D3D11_TEXTURE2D_DESC {
        Width: blur_w,
        Height: blur_h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
        ..Default::default()
    };

    let mut tex_a = None;
    d3d_device.CreateTexture2D(&blur_desc, None, Some(&mut tex_a))?;
    let tex_a = tex_a.unwrap();
    let mut rtv_a = None;
    d3d_device.CreateRenderTargetView(&tex_a, None, Some(&mut rtv_a))?;
    let mut srv_a = None;
    d3d_device.CreateShaderResourceView(&tex_a, None, Some(&mut srv_a))?;

    let mut tex_b = None;
    d3d_device.CreateTexture2D(&blur_desc, None, Some(&mut tex_b))?;
    let tex_b = tex_b.unwrap();
    let mut rtv_b = None;
    d3d_device.CreateRenderTargetView(&tex_b, None, Some(&mut rtv_b))?;
    let mut srv_b = None;
    d3d_device.CreateShaderResourceView(&tex_b, None, Some(&mut srv_b))?;

    Ok((
        crop_tex,
        crop_srv.unwrap(),
        rtv_a.unwrap(),
        srv_a.unwrap(),
        rtv_b.unwrap(),
        srv_b.unwrap(),
        blur_w,
        blur_h,
    ))
}

unsafe fn create_luma_targets(
    d3d_device: &ID3D11Device,
) -> windows::core::Result<(ID3D11Texture2D, ID3D11RenderTargetView, ID3D11Texture2D)> {
    let rt_desc = D3D11_TEXTURE2D_DESC {
        Width: LUMA_TEX_W,
        Height: LUMA_TEX_H,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let mut rt_tex = None;
    d3d_device.CreateTexture2D(&rt_desc, None, Some(&mut rt_tex))?;
    let rt_tex = rt_tex.unwrap();
    let mut rtv = None;
    d3d_device.CreateRenderTargetView(&rt_tex, None, Some(&mut rtv))?;

    let stg_desc = D3D11_TEXTURE2D_DESC {
        Width: LUMA_TEX_W,
        Height: LUMA_TEX_H,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..Default::default()
    };
    let mut stg_tex = None;
    d3d_device.CreateTexture2D(&stg_desc, None, Some(&mut stg_tex))?;
    Ok((rt_tex, rtv.unwrap(), stg_tex.unwrap()))
}

#[inline]
fn default_collapsed_pill_px(width_px: u32, height_px: u32) -> RECT {
    let w = width_px.max(1) as i32;
    let h = height_px.max(1) as i32;
    let pill_w = ((w as f32) * (256.0 / 640.0)).round() as i32;
    let pill_h = ((h as f32) * (48.0 / 380.0)).round() as i32;
    let left = ((w - pill_w) / 2).max(0);
    RECT {
        left,
        top: 0,
        right: (left + pill_w).min(w),
        bottom: pill_h.clamp(1, h),
    }
}

#[inline]
fn compute_active_pill_local_px(
    rect_dip: RectF,
    notch_mode: bool,
    expand_t: f32,
    dpi: f32,
    host_w_px: u32,
    host_h_px: u32,
) -> RECT {
    let scale = (dpi / 96.0).max(0.5);
    let ear_pad = if notch_mode {
        (10.0 * (1.0 - 0.15 * expand_t.clamp(0.0, 1.0)) * 1.15 * scale).ceil() as i32
    } else {
        0
    };
    let pad = (4.0 * scale).ceil() as i32;
    let w_max = host_w_px.max(1) as i32;
    let h_max = host_h_px.max(1) as i32;
    let left = ((rect_dip.x * scale).floor() as i32 - ear_pad - pad).clamp(0, w_max - 1);
    let top = ((rect_dip.y * scale).floor() as i32 - pad).clamp(0, h_max - 1);
    let right = (((rect_dip.x + rect_dip.w) * scale).ceil() as i32 + ear_pad + pad)
        .clamp(left + 1, w_max);
    let bottom = (((rect_dip.y + rect_dip.h) * scale).ceil() as i32 + pad).clamp(top + 1, h_max);
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

#[inline]
fn compute_pill_crop_local_px(pill_local: RECT, host_w_px: u32, host_h_px: u32) -> RECT {
    let w_max = host_w_px.max(1) as i32;
    let h_max = host_h_px.max(1) as i32;
    let left = (pill_local.left - PILL_CROP_MARGIN_PX).clamp(0, w_max - 1);
    let top = (pill_local.top - PILL_CROP_MARGIN_PX).clamp(0, h_max - 1);
    let right = (pill_local.right + PILL_CROP_MARGIN_PX).clamp(left + 1, w_max);
    let bottom = (pill_local.bottom + PILL_CROP_MARGIN_PX).clamp(top + 1, h_max);
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

#[inline]
fn offset_rect(r: RECT, dx: i32, dy: i32) -> RECT {
    RECT {
        left: r.left + dx,
        top: r.top + dy,
        right: r.right + dx,
        bottom: r.bottom + dy,
    }
}

#[inline]
fn rect_contains(outer: RECT, inner: RECT) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

#[inline]
fn rects_intersect(a: RECT, b: RECT) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

#[inline]
fn classify_backdrop_dirty(
    accumulated_frames: u32,
    has_live_backdrop: bool,
    need_expand_refresh: bool,
    pill_screen_rect: RECT,
    host_screen_rect: RECT,
    dirty_rects: &[RECT],
    move_rects: &[DXGI_OUTDUPL_MOVE_RECT],
) -> (bool, bool) {
    if has_live_backdrop && !need_expand_refresh && accumulated_frames == 0 {
        return (false, false);
    }
    let mut pill_hit = !has_live_backdrop || need_expand_refresh;
    let mut outer_hit = false;
    for &r in dirty_rects {
        if rects_intersect(r, pill_screen_rect) {
            pill_hit = true;
        } else if rects_intersect(r, host_screen_rect) {
            outer_hit = true;
        }
    }
    for m in move_rects {
        if rects_intersect(m.DestinationRect, pill_screen_rect) {
            pill_hit = true;
        } else if rects_intersect(m.DestinationRect, host_screen_rect) {
            outer_hit = true;
        }
    }
    (pill_hit, outer_hit)
}

#[allow(dead_code)]
fn _unused(_: D3D11_SUBRESOURCE_DATA) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_targets_use_quarter_resolution_with_floor() {
        assert_eq!(blur_target_dims(640, 380), (160, 95));
        assert_eq!(blur_target_dims(640, 280), (160, 70));
        assert_eq!(blur_target_dims(32, 20), (16, 16));
    }

    #[test]
    fn backdrop_capture_decouples_during_transition_and_caps_30hz() {
        let t0 = Instant::now();
        // Initial capture before live backdrop exists is never skipped
        assert!(!should_skip_backdrop_capture(false, 0, t0, None, None));
        // Within 33ms (e.g. 10ms later) must be skipped (<= 30Hz)
        let t1 = t0 + Duration::from_millis(10);
        assert!(should_skip_backdrop_capture(true, 0, t1, Some(t0), None));
        // After >= 34ms when settled, capture is allowed
        let t2 = t0 + Duration::from_millis(35);
        assert!(!should_skip_backdrop_capture(true, 0, t2, Some(t0), None));
        // During active transition hold, capture is skipped even after 35ms
        let hold = Some(t2 + Duration::from_millis(20));
        assert!(should_skip_backdrop_capture(true, 0, t2, Some(t0), hold));
    }

    #[test]
    fn perceptual_luminance_follows_itu_bt709_weights() {
        assert!((perceptual_luma_u8(255, 255, 255) - 1.0).abs() < 1e-4);
        assert!(perceptual_luma_u8(0, 0, 0).abs() < 1e-6);
        assert!((perceptual_luma_u8(0, 0, 255) - 0.2126).abs() < 1e-4);
        assert!((perceptual_luma_u8(0, 255, 0) - 0.7152).abs() < 1e-4);
        assert!((perceptual_luma_u8(255, 0, 0) - 0.0722).abs() < 1e-4);
        let dark_ide = perceptual_luma_u8(0x1C, 0x14, 0x10);
        assert!(dark_ide < 0.10);
    }

    #[test]
    fn luma_sampling_throttles_to_2_hz_with_4x4_target() {
        assert_eq!((LUMA_TEX_W, LUMA_TEX_H), (4, 4));
        let t0 = Instant::now();
        assert!(should_sample_luma(true, true, false, t0, None));
        assert!(!should_sample_luma(true, false, false, t0, None));
        assert!(!should_sample_luma(true, true, true, t0, None));
        assert!(!should_sample_luma(
            true,
            true,
            false,
            t0 + Duration::from_millis(450),
            Some(t0)
        ));
        assert!(should_sample_luma(
            true,
            true,
            false,
            t0 + Duration::from_millis(505),
            Some(t0)
        ));
    }

    #[test]
    fn dirty_rect_check_ignores_zero_accumulated_and_unrelated_host_activity() {
        let host = RECT {
            left: 640,
            top: 0,
            right: 1440,
            bottom: 475,
        };
        let pill = RECT {
            left: 800,
            top: 0,
            right: 1120,
            bottom: 60,
        };
        // Cold start or expand refresh MUST capture even when AccumulatedFrames == 0 (static desktop).
        assert_eq!(
            classify_backdrop_dirty(0, false, false, pill, host, &[], &[]),
            (true, false)
        );
        assert_eq!(
            classify_backdrop_dirty(0, true, true, pill, host, &[], &[]),
            (true, false)
        );
        // Once live backdrop exists and no expand refresh is pending, AccumulatedFrames == 0 freezes cleanly.
        assert_eq!(
            classify_backdrop_dirty(0, true, false, pill, host, &[pill], &[]),
            (false, false)
        );
        assert_eq!(
            classify_backdrop_dirty(0, true, false, pill, host, &[], &[]),
            (false, false)
        );

        // Unrelated activity in lower half of 640x380 host buffer must NOT mark collapsed pill dirty
        let lower_host_update = RECT {
            left: 700,
            top: 120,
            right: 1200,
            bottom: 400,
        };
        assert_eq!(
            classify_backdrop_dirty(1, true, false, pill, host, &[lower_host_update], &[]),
            (false, true)
        );
        assert_eq!(
            classify_backdrop_dirty(1, true, false, pill, host, &[], &[]),
            (false, false)
        );

        // Intersecting dirty or move rect marks pill dirty
        let hit = RECT {
            left: 900,
            top: 20,
            right: 1000,
            bottom: 80,
        };
        assert_eq!(
            classify_backdrop_dirty(1, true, false, pill, host, &[hit], &[]),
            (true, false)
        );
        let move_hit = DXGI_OUTDUPL_MOVE_RECT {
            SourcePoint: Default::default(),
            DestinationRect: hit,
        };
        assert_eq!(
            classify_backdrop_dirty(1, true, false, pill, host, &[], &[move_hit]),
            (true, false)
        );
    }

    #[test]
    fn pill_crop_tightens_around_active_bounds() {
        let pill_dip = RectF::new(212.0, 0.0, 216.0, 34.0);
        let active = compute_active_pill_local_px(pill_dip, true, 0.0, 120.0, 800, 475);
        assert!(active.right - active.left < 320);
        assert!(active.bottom < 60);
        let crop = compute_pill_crop_local_px(active, 800, 475);
        assert!(crop.right - crop.left < 380);
        assert!(crop.bottom < 90);
    }

    #[test]
    fn adaptive_liquid_glass_tint_scales_between_dark_ide_and_white_browser() {
        let (dark_tint, dark_opacity, dark_bd, _, _, dark_shadow) =
            adaptive_glass_params(ThemeVariant::LiquidGlass, 0.05, true);
        let (white_tint, white_opacity, white_bd, _, _, white_shadow) =
            adaptive_glass_params(ThemeVariant::LiquidGlass, 1.0, true);
        assert!((0.24..=0.30).contains(&dark_tint[3]));
        assert!((0.58..=0.66).contains(&white_tint[3]));
        assert!(dark_opacity >= 0.95 && white_opacity >= 0.95);
        assert_eq!(dark_bd, 1.0);
        assert_eq!(white_bd, 1.0);
        assert!(white_shadow > dark_shadow);

        // Before initial capture (flags.x == 0), LiquidGlass/Light/FrostedGraphite stay translucent (0.45..=0.72).
        for theme in [
            ThemeVariant::LiquidGlass,
            ThemeVariant::Light,
            ThemeVariant::FrostedGraphite,
        ] {
            for luma in [0.05, 0.5, 1.0] {
                let (_, fallback_opacity, use_bd, _, _, _) =
                    adaptive_glass_params(theme, luma, false);
                assert_eq!(use_bd, 0.0);
                assert!(
                    (0.45..=0.72).contains(&fallback_opacity),
                    "expected translucent fallback opacity for {theme:?} at luma={luma}, got {fallback_opacity}"
                );
            }
        }
    }

    #[test]
    fn classify_backdrop_dirty_captures_initial_static_frame_and_freezes_settled() {
        let host = RECT {
            left: 0,
            top: 0,
            right: 640,
            bottom: 380,
        };
        let pill = RECT {
            left: 212,
            top: 0,
            right: 428,
            bottom: 34,
        };
        assert_eq!(
            classify_backdrop_dirty(0, false, false, pill, host, &[], &[]),
            (true, false)
        );
        assert_eq!(
            classify_backdrop_dirty(0, true, false, pill, host, &[], &[]),
            (false, false)
        );
    }

    #[test]
    fn hlsl_shaders_compile_cleanly() {
        unsafe {
            assert!(compile_shader(HLSL_SHADER_SRC, "VS_Quad", "vs_5_0").is_ok());
            assert!(compile_shader(HLSL_SHADER_SRC, "PS_BlurH", "ps_5_0").is_ok());
            assert!(compile_shader(HLSL_SHADER_SRC, "PS_BlurV", "ps_5_0").is_ok());
            assert!(compile_shader(HLSL_SHADER_SRC, "PS_SampleLuma", "ps_5_0").is_ok());
            assert!(compile_shader(HLSL_SHADER_SRC, "PS_LiquidGlass", "ps_5_0").is_ok());
        }
    }
}
