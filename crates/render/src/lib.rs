//! Direct3D 11 + Direct2D 1.1 + DirectWrite + DirectComposition GPU renderer.
//! Pre-allocates device resources, offscreen blur targets, brushes, and text formats
//! with zero per-frame heap allocations.

pub mod glass;
pub mod view_model;

use std::fmt::Write as _;

use islandrs_core::config::{AppConfig, AppearanceMode, FullscreenStripMode, ThemeVariant};
use islandrs_core::layout::{HitAction, IslandLayout, LayoutScratch, RectF};
use islandrs_core::particles::MAX_PARTICLES;
use islandrs_core::state::{ActivityBadge, IslandState, StateMachine, TabId};
pub use view_model::RenderViewModel;
use glass::{GlassDrawParams, LiquidGlassPipeline};
use windows::core::{w, Interface};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{GENERIC_WRITE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F,
    D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
    D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, D2D1CreateFactory, ID2D1Bitmap1, ID2D1BitmapBrush, ID2D1Device,
    ID2D1DeviceContext, ID2D1Effect, ID2D1Factory, ID2D1Factory1, ID2D1Image,
    ID2D1LinearGradientBrush, ID2D1PathGeometry, ID2D1RadialGradientBrush, ID2D1RenderTarget,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT,
    D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_BRUSH_PROPERTIES,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_BRUSH_PROPERTIES,
    D2D1_CAP_STYLE_ROUND, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LINE_JOIN_ROUND, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PROPERTY_TYPE_FLOAT,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Resource,
    ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

#[derive(Debug, Clone, Copy, Default)]
pub struct PerfReadout {
    pub frame_us: u64,
    pub fps: f32,
    pub cpu_percent: f32,
    pub ram_mb: f32,
}

#[derive(Debug, Clone, Copy)]
struct ThemePalette {
    bg: D2D1_COLOR_F,
    glass_sheen: D2D1_COLOR_F,
    card_inner: D2D1_COLOR_F,
    card_border: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
    text_primary: D2D1_COLOR_F,
    text_muted: D2D1_COLOR_F,
    text_shadow: D2D1_COLOR_F,
    on_accent: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    accent_fill: D2D1_COLOR_F,
    accent_rim: D2D1_COLOR_F,
    tab_track: D2D1_COLOR_F,
    tab_active: D2D1_COLOR_F,
    slider_track: D2D1_COLOR_F,
    tile_off: D2D1_COLOR_F,
    badge_warn: D2D1_COLOR_F,
    badge_danger: D2D1_COLOR_F,
    badge_ok: D2D1_COLOR_F,
}

fn palette_for(theme: ThemeVariant, notch: bool, backdrop_luma: f32) -> ThemePalette {
    let luma = backdrop_luma.clamp(0.0, 1.0);
    let t = ((luma - 0.05) / 0.95).clamp(0.0, 1.0);
    let t_smooth = t * t * (3.0 - 2.0 * t);

    if notch && matches!(theme, ThemeVariant::ObsidianBlack) {
        return ThemePalette {
            bg: rgba(5, 6, 9, 0.98),
            glass_sheen: rgba(255, 255, 255, 0.05),
            card_inner: rgba(255, 255, 255, 0.075),
            card_border: rgba(255, 255, 255, 0.16),
            border: rgba(255, 255, 255, 0.14),
            text_primary: rgba(248, 250, 255, 1.0),
            text_muted: rgba(166, 172, 184, 1.0),
            text_shadow: rgba(0, 0, 0, 0.45),
            on_accent: rgba(248, 250, 255, 1.0),
            accent: rgba(10, 132, 255, 1.0),
            accent_fill: rgba(10, 132, 255, 0.26),
            accent_rim: rgba(46, 150, 255, 0.72),
            tab_track: rgba(255, 255, 255, 0.05),
            tab_active: rgba(255, 255, 255, 0.16),
            slider_track: rgba(255, 255, 255, 0.14),
            tile_off: rgba(255, 255, 255, 0.14),
            badge_warn: rgba(255, 159, 10, 1.0),
            badge_danger: rgba(255, 69, 58, 1.0),
            badge_ok: rgba(48, 209, 88, 1.0),
        };
    }
    match theme {
        ThemeVariant::ObsidianBlack => ThemePalette {
            bg: rgba(12, 14, 19, 0.95),
            glass_sheen: rgba(255, 255, 255, 0.06),
            card_inner: rgba(255, 255, 255, 0.075),
            card_border: rgba(255, 255, 255, 0.16),
            border: rgba(255, 255, 255, 0.14),
            text_primary: rgba(248, 250, 255, 1.0),
            text_muted: rgba(166, 172, 184, 1.0),
            text_shadow: rgba(0, 0, 0, 0.45),
            on_accent: rgba(248, 250, 255, 1.0),
            accent: rgba(10, 132, 255, 1.0),
            accent_fill: rgba(10, 132, 255, 0.26),
            accent_rim: rgba(46, 150, 255, 0.72),
            tab_track: rgba(255, 255, 255, 0.05),
            tab_active: rgba(255, 255, 255, 0.16),
            slider_track: rgba(255, 255, 255, 0.14),
            tile_off: rgba(255, 255, 255, 0.14),
            badge_warn: rgba(255, 159, 10, 1.0),
            badge_danger: rgba(255, 69, 58, 1.0),
            badge_ok: rgba(48, 209, 88, 1.0),
        },
        ThemeVariant::Light => ThemePalette {
            bg: rgba(246, 248, 252, 0.78 + 0.14 * (1.0 - t_smooth)),
            glass_sheen: rgba(255, 255, 255, 0.45),
            card_inner: rgba(255, 255, 255, 0.52 + 0.12 * (1.0 - t_smooth)),
            card_border: rgba(255, 255, 255, 0.72),
            border: rgba(20, 26, 38, 0.16 + 0.08 * t_smooth),
            text_primary: rgba(16, 20, 28, 1.0),
            text_muted: rgba(72, 80, 96, 1.0),
            text_shadow: rgba(255, 255, 255, 0.30 + 0.30 * (1.0 - t_smooth)),
            on_accent: rgba(10, 64, 148, 1.0),
            accent: rgba(0, 122, 255, 1.0),
            accent_fill: rgba(0, 122, 255, 0.18),
            accent_rim: rgba(0, 122, 255, 0.55),
            tab_track: rgba(0, 0, 0, 0.06),
            tab_active: rgba(255, 255, 255, 0.85),
            slider_track: rgba(0, 0, 0, 0.12),
            tile_off: rgba(0, 0, 0, 0.10),
            badge_warn: rgba(217, 119, 6, 1.0),
            badge_danger: rgba(220, 38, 38, 1.0),
            badge_ok: rgba(22, 163, 74, 1.0),
        },
        ThemeVariant::LiquidGlass => ThemePalette {
            bg: rgba(18, 20, 28, 0.26 + 0.36 * t_smooth),
            glass_sheen: rgba(255, 255, 255, 0.12),
            card_inner: rgba(255, 255, 255, 0.075 + 0.025 * t_smooth),
            card_border: rgba(255, 255, 255, 0.16),
            border: rgba(255, 255, 255, 0.16 + 0.06 * t_smooth),
            text_primary: rgba(248, 250, 255, 1.0),
            text_muted: rgba(166, 172, 184, 1.0),
            text_shadow: rgba(4, 6, 12, 0.34 + 0.30 * t_smooth),
            on_accent: rgba(248, 250, 255, 1.0),
            accent: rgba(10, 132, 255, 1.0),
            accent_fill: rgba(10, 132, 255, 0.26),
            accent_rim: rgba(46, 150, 255, 0.72),
            tab_track: rgba(255, 255, 255, 0.05),
            tab_active: rgba(255, 255, 255, 0.16),
            slider_track: rgba(255, 255, 255, 0.14),
            tile_off: rgba(255, 255, 255, 0.14),
            badge_warn: rgba(255, 159, 10, 1.0),
            badge_danger: rgba(255, 69, 58, 1.0),
            badge_ok: rgba(48, 209, 88, 1.0),
        },
        ThemeVariant::WindowsAcrylic => ThemePalette {
            bg: rgba(16, 20, 30, 0.42 + 0.24 * t_smooth),
            glass_sheen: rgba(255, 255, 255, 0.10),
            card_inner: rgba(255, 255, 255, 0.075),
            card_border: rgba(255, 255, 255, 0.16),
            border: rgba(255, 255, 255, 0.22),
            text_primary: rgba(248, 250, 255, 1.0),
            text_muted: rgba(166, 172, 184, 1.0),
            text_shadow: rgba(4, 6, 12, 0.36 + 0.30 * t_smooth),
            on_accent: rgba(248, 250, 255, 1.0),
            accent: rgba(10, 132, 255, 1.0),
            accent_fill: rgba(10, 132, 255, 0.26),
            accent_rim: rgba(46, 150, 255, 0.72),
            tab_track: rgba(255, 255, 255, 0.05),
            tab_active: rgba(255, 255, 255, 0.16),
            slider_track: rgba(255, 255, 255, 0.14),
            tile_off: rgba(255, 255, 255, 0.14),
            badge_warn: rgba(255, 159, 10, 1.0),
            badge_danger: rgba(255, 69, 58, 1.0),
            badge_ok: rgba(48, 209, 88, 1.0),
        },
        ThemeVariant::FrostedGraphite => ThemePalette {
            bg: rgba(28, 32, 44, 0.72 + 0.14 * t_smooth),
            glass_sheen: rgba(236, 240, 255, 0.08),
            card_inner: rgba(255, 255, 255, 0.075),
            card_border: rgba(255, 255, 255, 0.16),
            border: rgba(220, 226, 245, 0.20),
            text_primary: rgba(248, 250, 255, 1.0),
            text_muted: rgba(166, 172, 184, 1.0),
            text_shadow: rgba(4, 6, 12, 0.34 + 0.28 * t_smooth),
            on_accent: rgba(248, 250, 255, 1.0),
            accent: rgba(10, 132, 255, 1.0),
            accent_fill: rgba(10, 132, 255, 0.26),
            accent_rim: rgba(46, 150, 255, 0.72),
            tab_track: rgba(255, 255, 255, 0.05),
            tab_active: rgba(255, 255, 255, 0.16),
            slider_track: rgba(255, 255, 255, 0.14),
            tile_off: rgba(255, 255, 255, 0.14),
            badge_warn: rgba(255, 159, 10, 1.0),
            badge_danger: rgba(255, 69, 58, 1.0),
            badge_ok: rgba(48, 209, 88, 1.0),
        },
    }
}

#[inline]
const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

#[inline]
fn stagger_t(reveal: f32, idx: usize) -> f32 {
    ((reveal - (idx as f32) * 0.09) / 0.55).clamp(0.0, 1.0)
}

pub struct FrameScratch {
    utf16_buf: Vec<u16>,
    ascii_buf: String,
    pub layout_scratch: LayoutScratch,
}

impl Default for FrameScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameScratch {
    pub fn new() -> Self {
        Self {
            utf16_buf: Vec::with_capacity(256),
            ascii_buf: String::with_capacity(256),
            layout_scratch: LayoutScratch::new(),
        }
    }

    fn utf16(&mut self, s: &str) -> &[u16] {
        self.utf16_buf.clear();
        self.utf16_buf.extend(s.encode_utf16());
        &self.utf16_buf
    }
}

const CONFETTI_COLORS: [D2D1_COLOR_F; 6] = [
    rgba(96, 165, 250, 1.0),
    rgba(52, 211, 153, 1.0),
    rgba(251, 191, 36, 1.0),
    rgba(244, 114, 182, 1.0),
    rgba(167, 139, 250, 1.0),
    rgba(248, 113, 113, 1.0),
];

pub struct GpuRenderer {
    d3d_device: ID3D11Device,
    d3d_ctx: ID3D11DeviceContext,
    d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    d2d_ctx: ID2D1DeviceContext,
    d2d_rt: ID2D1RenderTarget,
    _dwrite_factory: IDWriteFactory,
    dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    dcomp_visual: IDCompositionVisual,
    swap_chain: IDXGISwapChain1,
    target_bitmap: Option<ID2D1Bitmap1>,
    target_rtv: Option<ID3D11RenderTargetView>,
    offscreen_bitmap: Option<ID2D1Bitmap1>,
    blur_effect: Option<ID2D1Effect>,
    glass: LiquidGlassPipeline,
    width_px: u32,
    height_px: u32,
    dpi: f32,

    // Cached notch geometry (only rebuilt when rect/radius/expand_t changes)
    cached_notch_geom: Option<ID2D1PathGeometry>,
    cached_notch_key: [i32; 5],

    // Pre-allocated reusable brushes & text formats (zero per-frame allocs)
    brush_bg: ID2D1SolidColorBrush,
    brush_sheen: ID2D1SolidColorBrush,
    brush_inner: ID2D1SolidColorBrush,
    brush_card_border: ID2D1SolidColorBrush,
    brush_border: ID2D1SolidColorBrush,
    brush_text: ID2D1SolidColorBrush,
    brush_muted: ID2D1SolidColorBrush,
    brush_text_shadow: ID2D1SolidColorBrush,
    brush_on_accent: ID2D1SolidColorBrush,
    brush_accent: ID2D1SolidColorBrush,
    brush_accent_fill: ID2D1SolidColorBrush,
    brush_accent_rim: ID2D1SolidColorBrush,
    brush_tab_track: ID2D1SolidColorBrush,
    brush_tab_active: ID2D1SolidColorBrush,
    brush_slider_track: ID2D1SolidColorBrush,
    brush_white: ID2D1SolidColorBrush,
    brush_dark_glyph: ID2D1SolidColorBrush,
    brush_badge: ID2D1SolidColorBrush,
    brush_rim: ID2D1LinearGradientBrush,
    brush_ambient_glow: ID2D1RadialGradientBrush,
    round_stroke: ID2D1StrokeStyle,
    cached_ambient_rgb: [u8; 3],
    confetti_brushes: [ID2D1SolidColorBrush; 6],
    fmt_title: IDWriteTextFormat,
    fmt_body: IDWriteTextFormat,
    fmt_tab: IDWriteTextFormat,
    fmt_tab_active: IDWriteTextFormat,
    fmt_mono: IDWriteTextFormat,
    fmt_mono_right: IDWriteTextFormat,
    fmt_pill_title: IDWriteTextFormat,
    fmt_media_title: IDWriteTextFormat,
    fmt_media_artist: IDWriteTextFormat,
    fmt_tile_label: IDWriteTextFormat,
    fmt_btn: IDWriteTextFormat,
    album_bitmap: Option<ID2D1Bitmap1>,
    album_brush: Option<ID2D1BitmapBrush>,
    album_bitmap_version: u64,
    synthetic_bg_bgr: Option<[u8; 3]>,
    pub scratch: FrameScratch,
}

impl GpuRenderer {
    pub fn new(hwnd: HWND, width_px: u32, height_px: u32, dpi: f32) -> windows::core::Result<Self> {
        unsafe {
            let mut d3d_device: Option<ID3D11Device> = None;
            let mut d3d_ctx: Option<ID3D11DeviceContext> = None;
            let levels = [D3D_FEATURE_LEVEL_11_0];

            let hr = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                None,
                Some(&mut d3d_ctx),
            );
            if hr.is_err() {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut d3d_device),
                    None,
                    Some(&mut d3d_ctx),
                )?;
            }

            let d3d_device = d3d_device.unwrap();
            let d3d_ctx = d3d_ctx.unwrap();
            let dxgi_device: IDXGIDevice = d3d_device.cast()?;
            let adapter = dxgi_device.GetAdapter()?;
            let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;
            let d2d_ctx = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            d2d_ctx.SetDpi(dpi, dpi);
            let d2d_rt: ID2D1RenderTarget = d2d_ctx.cast()?;

            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)?;
            let dcomp_target = dcomp_device.CreateTargetForHwnd(hwnd, true)?;
            let dcomp_visual = dcomp_device.CreateVisual()?;
            dcomp_target.SetRoot(&dcomp_visual)?;

            let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width_px.max(1),
                Height: height_px.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap_chain =
                dxgi_factory.CreateSwapChainForComposition(&dxgi_device, &sc_desc, None)?;
            dcomp_visual.SetContent(&swap_chain)?;
            dcomp_device.Commit()?;

            let target_bitmap = create_target_bitmap(&d2d_ctx, &swap_chain, dpi)?;
            let target_rtv = create_target_rtv(&d3d_device, &swap_chain)?;
            let offscreen_bitmap = create_offscreen_bitmap(&d2d_ctx, width_px, height_px, dpi).ok();
            let blur_effect = d2d_ctx.CreateEffect(&CLSID_D2D1GaussianBlur).ok();
            let glass = LiquidGlassPipeline::new(
                d3d_device.clone(),
                d3d_ctx.clone(),
                width_px,
                height_px,
                0,
            )?;

            let brush_bg = d2d_rt.CreateSolidColorBrush(&rgba(16, 18, 24, 0.92), None)?;
            let brush_sheen = d2d_rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None)?;
            let brush_inner = d2d_rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.075), None)?;
            let brush_card_border = d2d_rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.16), None)?;
            let brush_border = d2d_rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.16), None)?;
            let brush_text = d2d_rt.CreateSolidColorBrush(&rgba(248, 250, 255, 1.0), None)?;
            let brush_muted = d2d_rt.CreateSolidColorBrush(&rgba(166, 172, 184, 1.0), None)?;
            let brush_text_shadow = d2d_rt.CreateSolidColorBrush(&rgba(4, 6, 12, 0.45), None)?;
            let brush_on_accent = d2d_rt.CreateSolidColorBrush(&rgba(248, 250, 255, 1.0), None)?;
            let brush_accent = d2d_rt.CreateSolidColorBrush(&rgba(10, 132, 255, 1.0), None)?;
            let brush_accent_fill = d2d_rt.CreateSolidColorBrush(&rgba(10, 132, 255, 0.26), None)?;
            let brush_accent_rim = d2d_rt.CreateSolidColorBrush(&rgba(46, 150, 255, 0.72), None)?;
            let brush_tab_track = d2d_rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.05), None)?;
            let brush_tab_active = d2d_rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.16), None)?;
            let brush_slider_track = d2d_rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.14), None)?;
            let brush_white = d2d_rt.CreateSolidColorBrush(&rgba(255, 255, 255, 0.96), None)?;
            let brush_dark_glyph = d2d_rt.CreateSolidColorBrush(&rgba(18, 22, 30, 0.90), None)?;
            let brush_badge = d2d_rt.CreateSolidColorBrush(&rgba(255, 159, 10, 1.0), None)?;
            let round_stroke = ID2D1Factory::CreateStrokeStyle(
                &d2d_factory,
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                },
                None,
            )?;

            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: rgba(255, 255, 255, 0.42),
                },
                D2D1_GRADIENT_STOP {
                    position: 0.45,
                    color: rgba(255, 255, 255, 0.06),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: rgba(255, 255, 255, 0.24),
                },
            ];
            let stop_coll =
                d2d_rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let brush_rim = d2d_rt.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: D2D_POINT_2F { x: 0.0, y: 0.0 },
                    endPoint: D2D_POINT_2F { x: 500.0, y: 260.0 },
                },
                None,
                &stop_coll,
            )?;

            let cached_ambient_rgb = [88, 166, 255];
            let brush_ambient_glow =
                create_ambient_brush(&d2d_rt, cached_ambient_rgb)?;

            let confetti_brushes = [
                d2d_rt.CreateSolidColorBrush(&CONFETTI_COLORS[0], None)?,
                d2d_rt.CreateSolidColorBrush(&CONFETTI_COLORS[1], None)?,
                d2d_rt.CreateSolidColorBrush(&CONFETTI_COLORS[2], None)?,
                d2d_rt.CreateSolidColorBrush(&CONFETTI_COLORS[3], None)?,
                d2d_rt.CreateSolidColorBrush(&CONFETTI_COLORS[4], None)?,
                d2d_rt.CreateSolidColorBrush(&CONFETTI_COLORS[5], None)?,
            ];

            let fmt_title = dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Display"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                14.5,
                w!("en-US"),
            )?;
            let _ = fmt_title.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = fmt_title.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt_title.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            set_ellipsis_trimming(&dwrite_factory, &fmt_title);

            let fmt_body = dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_REGULAR,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                12.5,
                w!("en-US"),
            )?;
            let _ = fmt_body.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = fmt_body.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt_body.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            set_ellipsis_trimming(&dwrite_factory, &fmt_body);

            let fmt_tab = dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                11.5,
                w!("en-US"),
            )?;
            let _ = fmt_tab.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt_tab.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt_tab.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);

            let fmt_tab_active = dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                11.5,
                w!("en-US"),
            )?;
            let _ = fmt_tab_active.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt_tab_active.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt_tab_active.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);

            let fmt_mono = dwrite_factory.CreateTextFormat(
                w!("Consolas"),
                None,
                DWRITE_FONT_WEIGHT_REGULAR,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                11.0,
                w!("en-US"),
            )?;
            let _ = fmt_mono.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = fmt_mono.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let fmt_mono_right = dwrite_factory.CreateTextFormat(
                w!("Consolas"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                11.0,
                w!("en-US"),
            )?;
            let _ = fmt_mono_right.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING);
            let _ = fmt_mono_right.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let fmt_pill_title = dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                12.5,
                w!("en-US"),
            )?;
            let _ = fmt_pill_title.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt_pill_title.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt_pill_title.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            set_ellipsis_trimming(&dwrite_factory, &fmt_pill_title);

            let fmt_media_title = dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Display"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                17.0,
                w!("en-US"),
            )?;
            let _ = fmt_media_title.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = fmt_media_title.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt_media_title.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            set_ellipsis_trimming(&dwrite_factory, &fmt_media_title);

            let fmt_media_artist = dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                13.0,
                w!("en-US"),
            )?;
            let _ = fmt_media_artist.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = fmt_media_artist.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt_media_artist.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            set_ellipsis_trimming(&dwrite_factory, &fmt_media_artist);

            let fmt_tile_label = dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                11.0,
                w!("en-US"),
            )?;
            let _ = fmt_tile_label.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt_tile_label.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt_tile_label.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);

            let fmt_btn = dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                11.5,
                w!("en-US"),
            )?;
            let _ = fmt_btn.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt_btn.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt_btn.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            set_ellipsis_trimming(&dwrite_factory, &fmt_btn);

            Ok(Self {
                d3d_device,
                d3d_ctx,
                d2d_factory,
                _d2d_device: d2d_device,
                d2d_ctx,
                d2d_rt,
                _dwrite_factory: dwrite_factory,
                dcomp_device,
                _dcomp_target: dcomp_target,
                dcomp_visual,
                swap_chain,
                target_bitmap: Some(target_bitmap),
                target_rtv: Some(target_rtv),
                offscreen_bitmap,
                blur_effect,
                glass,
                width_px,
                height_px,
                dpi,
                cached_notch_geom: None,
                cached_notch_key: [0; 5],
                brush_bg,
                brush_sheen,
                brush_inner,
                brush_card_border,
                brush_border,
                brush_text,
                brush_muted,
                brush_text_shadow,
                brush_on_accent,
                brush_accent,
                brush_accent_fill,
                brush_accent_rim,
                brush_tab_track,
                brush_tab_active,
                brush_slider_track,
                brush_white,
                brush_dark_glyph,
                brush_badge,
                brush_rim,
                brush_ambient_glow,
                round_stroke,
                cached_ambient_rgb,
                confetti_brushes,
                fmt_title,
                fmt_body,
                fmt_tab,
                fmt_tab_active,
                fmt_mono,
                fmt_mono_right,
                fmt_pill_title,
                fmt_media_title,
                fmt_media_artist,
                fmt_tile_label,
                fmt_btn,
                album_bitmap: None,
                album_brush: None,
                album_bitmap_version: 0,
                synthetic_bg_bgr: None,
                scratch: FrameScratch::new(),
            })
        }
    }

    pub fn resize(
        &mut self,
        width_px: u32,
        height_px: u32,
        dpi: f32,
        monitor_index: usize,
    ) -> windows::core::Result<()> {
        if self.width_px == width_px && self.height_px == height_px && (self.dpi - dpi).abs() < 0.1
        {
            return Ok(());
        }
        self.width_px = width_px.max(1);
        self.height_px = height_px.max(1);
        self.dpi = dpi;
        unsafe {
            self.d2d_ctx.SetTarget(None);
            self.target_bitmap.take();
            self.target_rtv.take();
            self.offscreen_bitmap.take();
            self.swap_chain.ResizeBuffers(
                2,
                self.width_px,
                self.height_px,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;
            self.d2d_ctx.SetDpi(dpi, dpi);
            self.target_bitmap = Some(create_target_bitmap(&self.d2d_ctx, &self.swap_chain, dpi)?);
            self.target_rtv = Some(create_target_rtv(&self.d3d_device, &self.swap_chain)?);
            self.offscreen_bitmap =
                create_offscreen_bitmap(&self.d2d_ctx, self.width_px, self.height_px, dpi).ok();
            self.glass.resize(self.width_px, self.height_px, monitor_index);
            self.dcomp_visual.SetContent(&self.swap_chain)?;
            self.dcomp_device.Commit()?;
        }
        Ok(())
    }

    pub fn poll_live_backdrop(&mut self, win_x: i32, win_y: i32, timeout_ms: u32) -> bool {
        let updated = self.glass.update_backdrop_if_dirty(win_x, win_y, timeout_ms);
        if updated {
            self.synthetic_bg_bgr = None;
        }
        updated
    }

    pub fn poll_live_backdrop_for_bounds(
        &mut self,
        win_x: i32,
        win_y: i32,
        rect_dip: RectF,
        notch_mode: bool,
        expand_t: f32,
        timeout_ms: u32,
    ) -> bool {
        self.glass
            .set_active_pill_bounds(rect_dip, notch_mode, expand_t, self.dpi);
        self.poll_live_backdrop(win_x, win_y, timeout_ms)
    }

    pub fn seed_fallback_backdrop_if_empty(&mut self) {
        self.synthetic_bg_bgr = None;
        self.glass.seed_fallback_gradient_if_empty();
    }

    pub fn backdrop_luminance(&self) -> f32 {
        self.glass.backdrop_luminance()
    }

    pub fn set_synthetic_backdrop_solid(&mut self, b: u8, g: u8, r: u8) {
        self.synthetic_bg_bgr = Some([b, g, r]);
        self.glass.set_synthetic_backdrop_solid(b, g, r);
    }

    pub fn render_frame(
        &mut self,
        sm: &StateMachine,
        cfg: &AppConfig,
        vm: &RenderViewModel,
        perf: Option<PerfReadout>,
    ) -> windows::core::Result<IslandLayout> {
        self.render_frame_inner(sm, cfg, vm, perf, None)
    }

    pub fn render_frame_and_dump(
        &mut self,
        sm: &StateMachine,
        cfg: &AppConfig,
        vm: &RenderViewModel,
        perf: Option<PerfReadout>,
        dump_png: &std::path::Path,
    ) -> windows::core::Result<IslandLayout> {
        self.render_frame_inner(sm, cfg, vm, perf, Some(dump_png))
    }

    fn sync_album_bitmap(&mut self, vm: &RenderViewModel) {
        if vm.media.thumbnail_version == self.album_bitmap_version {
            return;
        }
        self.album_bitmap_version = vm.media.thumbnail_version;
        self.album_bitmap = None;
        self.album_brush = None;
        if let Some((w, h, ref bgra)) = vm.media.thumbnail_bgra {
            if w > 0 && h > 0 && bgra.len() >= (w as usize) * (h as usize) * 4 {
                unsafe {
                    let props = D2D1_BITMAP_PROPERTIES1 {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                        },
                        dpiX: 96.0,
                        dpiY: 96.0,
                        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE_SAFE,
                        ..Default::default()
                    };
                    if let Ok(bmp) = self.d2d_ctx.CreateBitmap(
                        D2D_SIZE_U {
                            width: w,
                            height: h,
                        },
                        Some(bgra.as_ptr() as *const core::ffi::c_void),
                        w * 4,
                        &props,
                    ) {
                        let brush_props = D2D1_BITMAP_BRUSH_PROPERTIES {
                            extendModeX: D2D1_EXTEND_MODE_CLAMP,
                            extendModeY: D2D1_EXTEND_MODE_CLAMP,
                            interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        };
                        let bprops = D2D1_BRUSH_PROPERTIES {
                            opacity: 1.0,
                            transform: IDENTITY_MATRIX,
                        };
                        self.album_brush = self
                            .d2d_rt
                            .CreateBitmapBrush(&bmp, Some(&brush_props), Some(&bprops))
                            .ok();
                        self.album_bitmap = Some(bmp);
                    }
                }
            }
        }
    }

    fn ensure_notch_geometry(&mut self, r: RectF, radius: f32, expand_t: f32) {
        let key = [
            (r.x * 10.0) as i32,
            (r.w * 10.0) as i32,
            (r.h * 10.0) as i32,
            (radius * 10.0) as i32,
            (expand_t * 100.0) as i32,
        ];
        if self.cached_notch_geom.is_some() && self.cached_notch_key == key {
            return;
        }
        self.cached_notch_key = key;
        let ear = (10.0 * (1.0 - 0.15 * expand_t)).min(r.h * 0.45);
        let ear_w = ear * 1.15;
        let rad = radius.min(r.h * 0.5).min(r.w * 0.35);
        unsafe {
            if let Ok(geom) = self.d2d_factory.CreatePathGeometry() {
                if let Ok(sink) = geom.Open() {
                    sink.BeginFigure(
                        D2D_POINT_2F {
                            x: r.x - ear_w,
                            y: r.y,
                        },
                        D2D1_FIGURE_BEGIN_FILLED,
                    );
                    // Left MacBook-style inverted cubic Bezier concave ear into vertical wall
                    sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                        point1: D2D_POINT_2F {
                            x: r.x - 0.45 * ear_w,
                            y: r.y,
                        },
                        point2: D2D_POINT_2F {
                            x: r.x,
                            y: r.y + 0.45 * ear,
                        },
                        point3: D2D_POINT_2F {
                            x: r.x,
                            y: r.y + ear,
                        },
                    });
                    // Left edge down to bottom-left corner
                    sink.AddLine(D2D_POINT_2F {
                        x: r.x,
                        y: r.y + r.h - rad,
                    });
                    // Bottom-left rounded corner
                    sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: D2D_POINT_2F {
                            x: r.x + rad,
                            y: r.y + r.h,
                        },
                        size: D2D_SIZE_F {
                            width: rad,
                            height: rad,
                        },
                        rotationAngle: 0.0,
                        sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                        arcSize: D2D1_ARC_SIZE_SMALL,
                    });
                    // Bottom edge across
                    sink.AddLine(D2D_POINT_2F {
                        x: r.x + r.w - rad,
                        y: r.y + r.h,
                    });
                    // Bottom-right rounded corner
                    sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: D2D_POINT_2F {
                            x: r.x + r.w,
                            y: r.y + r.h - rad,
                        },
                        size: D2D_SIZE_F {
                            width: rad,
                            height: rad,
                        },
                        rotationAngle: 0.0,
                        sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                        arcSize: D2D1_ARC_SIZE_SMALL,
                    });
                    // Right edge up to concave ear
                    sink.AddLine(D2D_POINT_2F {
                        x: r.x + r.w,
                        y: r.y + ear,
                    });
                    // Right MacBook-style inverted cubic Bezier concave ear out to top bezel
                    sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                        point1: D2D_POINT_2F {
                            x: r.x + r.w,
                            y: r.y + 0.45 * ear,
                        },
                        point2: D2D_POINT_2F {
                            x: r.x + r.w + 0.45 * ear_w,
                            y: r.y,
                        },
                        point3: D2D_POINT_2F {
                            x: r.x + r.w + ear_w,
                            y: r.y,
                        },
                    });
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    let _ = sink.Close();
                    self.cached_notch_geom = Some(geom.into());
                }
            }
        }
    }

    fn render_frame_inner(
        &mut self,
        sm: &StateMachine,
        cfg: &AppConfig,
        vm: &RenderViewModel,
        perf: Option<PerfReadout>,
        dump_png: Option<&std::path::Path>,
    ) -> windows::core::Result<IslandLayout> {
        self.sync_album_bitmap(vm);
        let lay = IslandLayout::compute(sm, cfg.mode, &mut self.scratch.layout_scratch);
        let pal = palette_for(cfg.theme, lay.notch_mode, sm.backdrop_luma);
        let r = lay.island_rect;
        let is_morphing = !sm.springs.width.is_settled()
            || !sm.springs.height.is_settled()
            || !sm.springs.radius.is_settled()
            || !sm.springs.y_offset.is_settled()
            || !sm.springs.expand_t.is_settled();
        self.glass.set_transition_active(is_morphing);

        let slim_strip = sm.is_fullscreen_slim_strip(cfg);
        let strip_rect = if slim_strip {
            format_game_strip_text(&mut self.scratch.ascii_buf, vm);
            let strip_w =
                (self.scratch.ascii_buf.chars().count() as f32 * 6.25 + 34.0).clamp(210.0, 448.0);
            Some(RectF::new((lay.host_w - strip_w) * 0.5, 4.0, strip_w, 24.0))
        } else {
            None
        };
        if let Some(sr) = strip_rect {
            self.glass.set_active_pill_bounds(sr, false, 0.0, self.dpi);
        } else {
            self.glass
                .set_active_pill_bounds(r, lay.notch_mode, lay.expand_t, self.dpi);
        }

        let rgb_u8 = [
            (sm.ambient_rgb[0].clamp(0.0, 1.0) * 255.0) as u8,
            (sm.ambient_rgb[1].clamp(0.0, 1.0) * 255.0) as u8,
            (sm.ambient_rgb[2].clamp(0.0, 1.0) * 255.0) as u8,
        ];
        unsafe {
            if rgb_u8 != self.cached_ambient_rgb {
                if let Ok(b) = create_ambient_brush(&self.d2d_rt, rgb_u8) {
                    self.brush_ambient_glow = b;
                    self.cached_ambient_rgb = rgb_u8;
                }
            }

            if !slim_strip && cfg.theme == ThemeVariant::WindowsAcrylic && lay.notch_mode {
                self.ensure_notch_geometry(r, lay.corner_radius, lay.expand_t);
            }

            self.brush_bg.SetColor(&pal.bg);
            self.brush_sheen.SetColor(&pal.glass_sheen);
            self.brush_inner.SetColor(&pal.card_inner);
            self.brush_card_border.SetColor(&pal.card_border);
            self.brush_border.SetColor(&pal.border);
            self.brush_text.SetColor(&pal.text_primary);
            self.brush_muted.SetColor(&pal.text_muted);
            self.brush_text_shadow.SetColor(&pal.text_shadow);
            self.brush_on_accent.SetColor(&pal.on_accent);
            self.brush_accent.SetColor(&pal.accent);
            self.brush_accent_fill.SetColor(&pal.accent_fill);
            self.brush_accent_rim.SetColor(&pal.accent_rim);
            self.brush_tab_track.SetColor(&pal.tab_track);
            self.brush_tab_active.SetColor(&pal.tab_active);
            self.brush_slider_track.SetColor(&pal.slider_track);

            if let Some(ref rtv) = self.target_rtv {
                let clear_rgba = [0.0f32, 0.0, 0.0, 0.0];
                self.d3d_ctx.ClearRenderTargetView(rtv, &clear_rgba);
                let reduce_fx = sm.battery_saver && cfg.effects.reduce_motion_on_battery_saver;
                if let Some(sr) = strip_rect {
                    if cfg.theme != ThemeVariant::WindowsAcrylic {
                        self.glass.render_glass_surface(&GlassDrawParams {
                            target_rtv: rtv,
                            rect_dip: sr,
                            corner_radius_dip: 12.0,
                            notch_mode: false,
                            expand_t: 0.0,
                            dpi: self.dpi,
                            theme: cfg.theme,
                            refraction_enabled: cfg.effects.edge_refraction_highlight
                                && cfg.effects.backdrop_blur
                                && !reduce_fx,
                            backdrop_luma: sm.backdrop_luma,
                        });
                    }
                } else if !matches!(sm.state, IslandState::AutoHidden)
                    && cfg.theme != ThemeVariant::WindowsAcrylic
                {
                    self.glass.render_glass_surface(&GlassDrawParams {
                        target_rtv: rtv,
                        rect_dip: r,
                        corner_radius_dip: lay.corner_radius,
                        notch_mode: lay.notch_mode,
                        expand_t: lay.expand_t,
                        dpi: self.dpi,
                        theme: cfg.theme,
                        refraction_enabled: cfg.effects.edge_refraction_highlight
                            && cfg.effects.backdrop_blur
                            && !reduce_fx,
                        backdrop_luma: sm.backdrop_luma,
                    });
                }
            }

            if let Some(ref bmp) = self.target_bitmap {
                self.d2d_ctx.SetTarget(bmp);
            }
            self.d2d_rt.BeginDraw();

            if let Some(sr) = strip_rect {
                // Fullscreen non-interactive slim glass strip (never shows normal island behind it)
                self.draw_game_strip(sr, cfg.theme == ThemeVariant::WindowsAcrylic);
            } else {
                // 1. Soft ambient glow pulled from album art (or theme accent)
                let reduce_fx =
                    sm.battery_saver && cfg.effects.reduce_motion_on_battery_saver;
                if cfg.effects.ambient_album_glow && !reduce_fx && !matches!(sm.state, IslandState::AutoHidden) {
                    let cx = r.x + r.w * 0.5;
                    let cy = r.y + r.h * 0.52;
                    let rx = r.w * 0.62;
                    let ry = r.h * 0.72 + 12.0;
                    self.brush_ambient_glow
                        .SetCenter(D2D_POINT_2F { x: cx, y: cy });
                    self.brush_ambient_glow.SetRadiusX(rx);
                    self.brush_ambient_glow.SetRadiusY(ry);
                    self.d2d_rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: rx,
                            radiusY: ry,
                        },
                        &self.brush_ambient_glow,
                    );
                }

                // 2. Native Windows Acrylic mode draws crisp inner border & tint over OS acrylic clip
                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: r.x,
                        top: r.y,
                        right: r.x + r.w,
                        bottom: r.y + r.h,
                    },
                    radiusX: lay.corner_radius,
                    radiusY: lay.corner_radius,
                };

                if cfg.theme == ThemeVariant::WindowsAcrylic {
                    if lay.notch_mode {
                        if let Some(ref geom) = self.cached_notch_geom {
                            self.d2d_rt.FillGeometry(geom, &self.brush_bg, None);
                            if cfg.effects.edge_refraction_highlight {
                                self.brush_rim
                                    .SetStartPoint(D2D_POINT_2F { x: r.x, y: r.y });
                                self.brush_rim.SetEndPoint(D2D_POINT_2F {
                                    x: r.x + r.w,
                                    y: r.y + r.h,
                                });
                                self.d2d_rt.DrawGeometry(geom, &self.brush_rim, 1.2, None);
                            }
                        }
                    } else {
                        self.d2d_rt.FillRoundedRectangle(&rr, &self.brush_bg);
                        if cfg.effects.edge_refraction_highlight {
                            self.brush_rim
                                .SetStartPoint(D2D_POINT_2F { x: r.x, y: r.y });
                            self.brush_rim.SetEndPoint(D2D_POINT_2F {
                                x: r.x + r.w,
                                y: r.y + r.h,
                            });
                            self.d2d_rt
                                .DrawRoundedRectangle(&rr, &self.brush_rim, 1.35, None);
                        } else {
                            self.d2d_rt
                                .DrawRoundedRectangle(&rr, &self.brush_border, 1.0, None);
                        }
                    }
                }

                // 3. Collapsed / Peek vs Expanded content (animated via GPU D2D transform with zero CPU layout reflow)
                if lay.expand_t < 0.35 {
                    let pill_clip = D2D_RECT_F {
                        left: r.x,
                        top: r.y,
                        right: r.x + r.w,
                        bottom: r.y + r.h,
                    };
                    self.d2d_rt
                        .PushAxisAlignedClip(&pill_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    self.draw_collapsed_pill(sm, cfg, vm, &pal, r);
                    self.d2d_rt.PopAxisAlignedClip();
                } else {
                    let target_w = StateMachine::EXPANDED_W;
                    let target_h = if sm.active_tab == TabId::Settings {
                        312.0
                    } else {
                        StateMachine::EXPANDED_H
                    };
                    let sx = (r.w / target_w).clamp(0.15, 1.25);
                    let sy = (r.h / target_h).clamp(0.15, 1.25);
                    let use_xform = (sx - 1.0).abs() > 0.001 || (sy - 1.0).abs() > 0.001;
                    let fixed_lay = if use_xform {
                        fixed_expanded_layout(&lay, target_w, target_h, r.y)
                    } else {
                        lay
                    };
                    let clip_rect = D2D_RECT_F {
                        left: r.x,
                        top: r.y,
                        right: r.x + r.w,
                        bottom: r.y + r.h,
                    };
                    let xform = if use_xform {
                        Some(scale_around_pivot(sx, sy, lay.host_w * 0.5, r.y))
                    } else {
                        None
                    };

                    let blur_sd = if cfg.effects.tab_crossfade_blur && !reduce_fx {
                        sm.springs.blur_radius.value.max(0.0)
                    } else {
                        0.0
                    };
                    if blur_sd > 0.25 && self.offscreen_bitmap.is_some() && self.blur_effect.is_some() {
                        self.d2d_rt
                            .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        if let Some(m) = xform {
                            self.d2d_rt.SetTransform(&m);
                        }
                        self.draw_tabs_bar(sm, &pal, &fixed_lay);
                        if xform.is_some() {
                            self.d2d_rt.SetTransform(&IDENTITY_MATRIX);
                        }
                        self.d2d_rt.PopAxisAlignedClip();

                        self.draw_tab_content_blurred(
                            sm,
                            cfg,
                            vm,
                            &pal,
                            &fixed_lay,
                            blur_sd,
                            clip_rect,
                            xform,
                        );
                    } else {
                        self.d2d_rt
                            .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        if let Some(m) = xform {
                            self.d2d_rt.SetTransform(&m);
                        }
                        self.draw_tabs_bar(sm, &pal, &fixed_lay);
                        self.draw_tab_content_direct(sm, cfg, vm, &pal, &fixed_lay);
                        if xform.is_some() {
                            self.d2d_rt.SetTransform(&IDENTITY_MATRIX);
                        }
                        self.d2d_rt.PopAxisAlignedClip();
                    }
                }
            }

            // 5. Confetti particle burst (48-slot fixed pool, zero allocs)
            if cfg.effects.confetti_burst && sm.particles.is_active() {
                for p in sm.particles.items.iter() {
                    if !p.active {
                        continue;
                    }
                    let brush = &self.confetti_brushes[(p.color_idx as usize) % MAX_PARTICLES.min(6)];
                    let alpha = (p.life / p.max_life).clamp(0.0, 1.0);
                    let mut c = CONFETTI_COLORS[(p.color_idx as usize) % 6];
                    c.a = alpha;
                    brush.SetColor(&c);
                    self.d2d_rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: p.x, y: p.y },
                            radiusX: p.size,
                            radiusY: p.size * 0.68,
                        },
                        brush,
                    );
                }
            }

            // 6. Perf Overlay (--perf-overlay)
            if let Some(p) = perf {
                self.draw_perf_overlay(p, lay.host_w, lay.host_h);
            }

            self.d2d_rt.EndDraw(None, None)?;
            if let Some(path) = dump_png {
                self.save_backbuffer_png(path)?;
            }
            self.swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
        }

        Ok(lay)
    }

    unsafe fn draw_collapsed_pill(
        &mut self,
        sm: &StateMachine,
        cfg: &AppConfig,
        vm: &RenderViewModel,
        pal: &ThemePalette,
        r: RectF,
    ) {
        if matches!(sm.state, IslandState::AutoHidden) {
            return;
        }

        let show_art = self.album_bitmap.is_some()
            && (vm.media.active || matches!(sm.activity, ActivityBadge::Playing { .. }));
        if show_art {
            if let Some(bmp) = self.album_bitmap.clone() {
                let art_sz = 20.0;
                let art_r = RectF::new(r.x + 11.0, r.y + (r.h - art_sz) * 0.5, art_sz, art_sz);
                self.draw_rounded_bitmap(&bmp, art_r, 5.0, 1.0);
                let rr = d2d_rr(art_r, 5.0);
                self.d2d_rt
                    .DrawRoundedRectangle(&rr, &self.brush_card_border, 0.75, None);
            }
        } else if cfg.effects.live_activity_badges {
            let dot_r = 4.2;
            let dot_x = r.x + 17.0;
            let dot_y = r.y + r.h * 0.5;
            let mut dot_col = match &sm.activity {
                ActivityBadge::Timer { .. } => pal.badge_warn,
                ActivityBadge::MicMuted => pal.badge_danger,
                ActivityBadge::FileShareActive { .. } => pal.badge_ok,
                _ => pal.accent,
            };
            dot_col.a = 0.28;
            self.brush_badge.SetColor(&dot_col);
            self.d2d_rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: dot_x, y: dot_y },
                    radiusX: dot_r + 2.8,
                    radiusY: dot_r + 2.8,
                },
                &self.brush_badge,
            );
            dot_col.a = 1.0;
            self.brush_badge.SetColor(&dot_col);
            self.d2d_rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: dot_x, y: dot_y },
                    radiusX: dot_r,
                    radiusY: dot_r,
                },
                &self.brush_badge,
            );
        }

        self.scratch.ascii_buf.clear();
        let mut use_mono = false;
        let text: &str = match (&sm.state, &sm.activity) {
            (IslandState::Peek, _) => "IslandRS  •  Expand",
            (_, ActivityBadge::Playing { title }) => title.as_str(),
            (_, ActivityBadge::Timer { remaining_secs }) => {
                let m = remaining_secs / 60;
                let s = remaining_secs % 60;
                let _ = write!(self.scratch.ascii_buf, "Timer  {:02}:{:02}", m, s);
                self.scratch.ascii_buf.as_str()
            }
            (_, ActivityBadge::MicMuted) => "Mic Muted",
            (_, ActivityBadge::FileShareActive { count }) => {
                let _ = write!(self.scratch.ascii_buf, "Share ({count})");
                self.scratch.ascii_buf.as_str()
            }
            _ if cfg.pill_telemetry_peek => {
                use_mono = true;
                format_pill_telemetry_peek(&mut self.scratch.ascii_buf, vm);
                self.scratch.ascii_buf.as_str()
            }
            _ if !vm.widgets.time_str.is_empty() => vm.widgets.time_str.as_str(),
            _ => "IslandRS",
        };

        let side_reserve = if use_mono { 26.0 } else { 36.0 };
        let rect = D2D_RECT_F {
            left: r.x + side_reserve,
            top: r.y,
            right: (r.x + r.w - side_reserve).max(r.x + side_reserve + 24.0),
            bottom: r.y + r.h,
        };
        let utf16 = {
            self.scratch.utf16_buf.clear();
            self.scratch.utf16_buf.extend(text.encode_utf16());
            &self.scratch.utf16_buf
        };
        let fmt = if use_mono {
            &self.fmt_mono
        } else {
            &self.fmt_pill_title
        };
        draw_text_with_contrast_shadow(
            &self.d2d_rt,
            utf16,
            fmt,
            &rect,
            &self.brush_text,
            &self.brush_text_shadow,
        );

        // Trailing 4-bar symmetrical capsule EQ waveform (2px bars, 2px gap)
        if sm.is_visualizer_animating(cfg) {
            let eq_col = clamp_luma_min(sm.ambient_rgb, 0.62);
            self.brush_badge.SetColor(&eq_col);
            let base_x = r.x + r.w - 26.0;
            let mid_y = r.y + r.h * 0.5;
            self.draw_symmetrical_eq(base_x, mid_y, sm.anim_clock_secs, true);
        }
    }

    unsafe fn draw_tabs_bar(
        &mut self,
        sm: &StateMachine,
        _pal: &ThemePalette,
        lay: &IslandLayout,
    ) {
        let first = lay.tab_rects[0];
        let last = lay.tab_rects[TabId::ALL.len() - 1];
        let track_rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: first.x,
                top: first.y + 1.0,
                right: last.x + last.w,
                bottom: first.y + 27.0,
            },
            radiusX: 13.0,
            radiusY: 13.0,
        };
        self.d2d_rt
            .FillRoundedRectangle(&track_rr, &self.brush_tab_track);
        self.d2d_rt
            .DrawRoundedRectangle(&track_rr, &self.brush_border, 0.75, None);

        for (i, tab) in TabId::ALL.iter().enumerate() {
            let tr = lay.tab_rects[i];
            let active = *tab == sm.active_tab;
            let pill_rect = D2D_RECT_F {
                left: tr.x + 2.0,
                top: first.y + 3.0,
                right: tr.x + tr.w - 2.0,
                bottom: first.y + 25.0,
            };
            if active {
                let active_rr = D2D1_ROUNDED_RECT {
                    rect: pill_rect,
                    radiusX: 11.0,
                    radiusY: 11.0,
                };
                self.d2d_rt
                    .FillRoundedRectangle(&active_rr, &self.brush_tab_active);
                self.d2d_rt
                    .DrawRoundedRectangle(&active_rr, &self.brush_card_border, 0.75, None);
            }
            let u16s = self.scratch.utf16(tab.label());
            if active {
                draw_text_with_contrast_shadow(
                    &self.d2d_rt,
                    u16s,
                    &self.fmt_tab_active,
                    &pill_rect,
                    &self.brush_text,
                    &self.brush_text_shadow,
                );
            } else {
                draw_text_with_contrast_shadow(
                    &self.d2d_rt,
                    u16s,
                    &self.fmt_tab,
                    &pill_rect,
                    &self.brush_muted,
                    &self.brush_text_shadow,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_tab_content_blurred(
        &mut self,
        sm: &StateMachine,
        cfg: &AppConfig,
        vm: &RenderViewModel,
        pal: &ThemePalette,
        lay: &IslandLayout,
        blur_sd: f32,
        clip_rect: D2D_RECT_F,
        xform: Option<Matrix3x2>,
    ) {
        self.d2d_rt.EndDraw(None, None).ok();

        let off = self.offscreen_bitmap.as_ref().unwrap().clone();
        self.d2d_ctx.SetTarget(&off);
        self.d2d_rt.BeginDraw();
        self.d2d_rt.Clear(Some(&D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }));
        self.draw_tab_content_direct(sm, cfg, vm, pal, lay);
        let _ = self.d2d_rt.EndDraw(None, None);

        if let Some(ref bmp) = self.target_bitmap {
            self.d2d_ctx.SetTarget(bmp);
        }
        self.d2d_rt.BeginDraw();
        if let Some(ref fx) = self.blur_effect {
            let img: ID2D1Image = off.cast().unwrap();
            fx.SetInput(0, &img, true);
            let _ = fx.SetValue(
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                D2D1_PROPERTY_TYPE_FLOAT,
                &blur_sd.to_le_bytes(),
            );
            if let Ok(out_img) = fx.GetOutput() {
                let cr = lay.content_rect;
                let src_rect = D2D_RECT_F {
                    left: cr.x,
                    top: cr.y,
                    right: cr.x + cr.w,
                    bottom: cr.y + cr.h,
                };
                self.d2d_rt
                    .PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                if let Some(m) = xform {
                    self.d2d_rt.SetTransform(&m);
                }
                self.d2d_ctx.DrawImage(
                    &out_img,
                    Some(&D2D_POINT_2F { x: cr.x, y: cr.y }),
                    Some(&src_rect),
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
                if xform.is_some() {
                    self.d2d_rt.SetTransform(&IDENTITY_MATRIX);
                }
                self.d2d_rt.PopAxisAlignedClip();
            }
        }
    }

    unsafe fn draw_tab_content_direct(
        &mut self,
        sm: &StateMachine,
        cfg: &AppConfig,
        vm: &RenderViewModel,
        pal: &ThemePalette,
        lay: &IslandLayout,
    ) {
        let cr = lay.content_rect;
        let reveal = if cfg.effects.staggered_reveals {
            sm.springs.content_reveal.value.clamp(0.0, 1.0)
        } else {
            1.0
        };

        let dy0 = (1.0 - stagger_t(reveal, 0)) * 7.0;
        let dy1 = (1.0 - stagger_t(reveal, 1)) * 7.0;
        let row0_y = cr.y + 12.0 + dy0;
        let row1_y = cr.y + 42.0 + dy1;

        match sm.active_tab {
            TabId::NowPlaying => {
                let card = RectF::new(cr.x + 4.0, cr.y + 4.0 + dy0 * 0.5, cr.w - 8.0, cr.h - 8.0);
                self.draw_glass_card(card, 12.0, false);

                let art_sz = 84.0;
                let art_r = RectF::new(card.x + 14.0, card.y + 14.0, art_sz, art_sz);
                let art_cx = art_r.x + art_sz * 0.5;
                let art_cy = art_r.y + art_sz * 0.5;

                // Subtle ambient radial glow halo behind album art (dimmed 0.85x if paused)
                if cfg.effects.ambient_album_glow {
                    self.brush_ambient_glow
                        .SetOpacity(if vm.media.playing { 1.0 } else { 0.85 });
                    self.brush_ambient_glow
                        .SetCenter(D2D_POINT_2F { x: art_cx, y: art_cy });
                    self.brush_ambient_glow.SetRadiusX(64.0);
                    self.brush_ambient_glow.SetRadiusY(64.0);
                    self.d2d_rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: art_cx, y: art_cy },
                            radiusX: 64.0,
                            radiusY: 64.0,
                        },
                        &self.brush_ambient_glow,
                    );
                    self.brush_ambient_glow.SetOpacity(1.0);
                }

                let art_alpha = if vm.media.playing { 1.0 } else { 0.85 };
                if let Some(bmp) = self.album_bitmap.clone() {
                    self.draw_rounded_bitmap(&bmp, art_r, 12.0, art_alpha);
                } else {
                    self.draw_glass_card(art_r, 12.0, false);
                    let disc_col = rgba(255, 255, 255, if vm.media.playing { 0.14 } else { 0.09 });
                    self.brush_badge.SetColor(&disc_col);
                    self.d2d_rt.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: art_cx, y: art_cy },
                            radiusX: 28.0,
                            radiusY: 28.0,
                        },
                        &self.brush_badge,
                        1.0,
                        None,
                    );
                    self.d2d_rt.DrawEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: art_cx, y: art_cy },
                            radiusX: 20.0,
                            radiusY: 20.0,
                        },
                        &self.brush_badge,
                        0.75,
                        None,
                    );
                    let note_col = clamp_luma_min(sm.ambient_rgb, 0.65);
                    self.brush_badge.SetColor(&note_col);
                    self.draw_icon_music_note(art_cx, art_cy, &self.brush_badge);
                }
                let art_rr = d2d_rr(art_r, 12.0);
                self.d2d_rt
                    .DrawRoundedRectangle(&art_rr, &self.brush_card_border, 0.75, None);

                let text_x = art_r.x + art_sz + 16.0;
                let text_w = (card.x + card.w - text_x - 36.0).max(80.0);

                // 4-bar symmetrical capsule EQ on top-right
                let eq_col = clamp_luma_min(sm.ambient_rgb, 0.62);
                self.brush_badge.SetColor(&eq_col);
                self.draw_symmetrical_eq(
                    card.x + card.w - 28.0,
                    art_r.y + 12.0,
                    sm.anim_clock_secs,
                    vm.media.playing,
                );

                let title = if vm.media.title.is_empty() {
                    "No Active Media"
                } else {
                    vm.media.title.as_str()
                };
                let artist = if vm.media.artist.is_empty() {
                    "Play audio to see SMTC controls"
                } else {
                    vm.media.artist.as_str()
                };
                draw_formatted_text_free(
                    &self.d2d_rt,
                    &mut self.scratch,
                    RectF::new(text_x, art_r.y + 4.0, text_w, 24.0),
                    title,
                    &self.fmt_media_title,
                    &self.brush_text,
                    &self.brush_text_shadow,
                );

                let artist_col = clamp_luma_min(sm.ambient_rgb, 0.60);
                self.brush_badge.SetColor(&artist_col);
                draw_formatted_text_free(
                    &self.d2d_rt,
                    &mut self.scratch,
                    RectF::new(text_x, art_r.y + 30.0, text_w, 20.0),
                    artist,
                    &self.fmt_media_artist,
                    &self.brush_badge,
                    &self.brush_text_shadow,
                );

                let lyric = if vm.media.current_lyric.is_empty() {
                    if vm.media.album.is_empty() {
                        "Synced lyrics idle"
                    } else {
                        vm.media.album.as_str()
                    }
                } else {
                    vm.media.current_lyric.as_str()
                };
                draw_formatted_text_free(
                    &self.d2d_rt,
                    &mut self.scratch,
                    RectF::new(text_x, art_r.y + 54.0, text_w + 18.0, 20.0),
                    lyric,
                    &self.fmt_body,
                    &self.brush_muted,
                    &self.brush_text_shadow,
                );

                // 5px white capsule progress bar over rgba(255,255,255,0.20) track + tabular timestamps
                let bar_y = card.y + 112.0;
                let bar_x = card.x + 14.0;
                let bar_total_w = card.w - 28.0;
                let pos_secs = vm.media.position_secs.max(0.0);
                let dur_secs = vm.media.duration_secs.max(0.0);
                let frac = if dur_secs > 0.5 {
                    (pos_secs / dur_secs).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };

                format_mm_ss(&mut self.scratch.ascii_buf, pos_secs);
                self.draw_mono_rect(
                    D2D_RECT_F {
                        left: bar_x,
                        top: bar_y - 6.0,
                        right: bar_x + 38.0,
                        bottom: bar_y + 11.0,
                    },
                    false,
                );
                format_mm_ss(&mut self.scratch.ascii_buf, dur_secs);
                draw_mono_rect_aligned_free(
                    &self.d2d_rt,
                    &mut self.scratch,
                    D2D_RECT_F {
                        left: bar_x + bar_total_w - 38.0,
                        top: bar_y - 6.0,
                        right: bar_x + bar_total_w,
                        bottom: bar_y + 11.0,
                    },
                    &self.fmt_mono_right,
                    &self.brush_muted,
                    &self.brush_text_shadow,
                );

                let track_x = bar_x + 42.0;
                let track_w = (bar_total_w - 84.0).max(40.0);
                let track_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: track_x,
                        top: bar_y,
                        right: track_x + track_w,
                        bottom: bar_y + 5.0,
                    },
                    radiusX: 2.5,
                    radiusY: 2.5,
                };
                self.brush_badge.SetColor(&rgba(255, 255, 255, 0.20));
                self.d2d_rt
                    .FillRoundedRectangle(&track_rr, &self.brush_badge);
                if frac > 0.005 {
                    let fill_w = (track_w * frac).max(5.0).min(track_w);
                    let fill_rr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: track_x,
                            top: bar_y,
                            right: track_x + fill_w,
                            bottom: bar_y + 5.0,
                        },
                        radiusX: 2.5,
                        radiusY: 2.5,
                    };
                    self.d2d_rt
                        .FillRoundedRectangle(&fill_rr, &self.brush_white);
                }

                // Centered icon-only D2D vector transport buttons (Prev, 34px Play/Pause, Next)
                let center_x = card.x + card.w * 0.5;
                let center_y = card.y + 152.0;

                let prev_hit = RectF::new(center_x - 56.0 - 17.0, center_y - 17.0, 34.0, 34.0);
                self.scratch
                    .layout_scratch
                    .push_hit(prev_hit, HitAction::PrevTrack);
                self.draw_icon_prev(center_x - 56.0, center_y, &self.brush_text);

                let play_hit = RectF::new(center_x - 17.0, center_y - 17.0, 34.0, 34.0);
                self.scratch
                    .layout_scratch
                    .push_hit(play_hit, HitAction::TogglePlayPause);
                let play_ellipse = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: center_x,
                        y: center_y,
                    },
                    radiusX: 17.0,
                    radiusY: 17.0,
                };
                self.d2d_rt
                    .FillEllipse(&play_ellipse, &self.brush_tab_active);
                self.d2d_rt
                    .DrawEllipse(&play_ellipse, &self.brush_card_border, 0.75, None);
                self.draw_icon_play_pause(
                    center_x,
                    center_y,
                    vm.media.playing,
                    &self.brush_text,
                );

                let next_hit = RectF::new(center_x + 56.0 - 17.0, center_y - 17.0, 34.0, 34.0);
                self.scratch
                    .layout_scratch
                    .push_hit(next_hit, HitAction::NextTrack);
                self.draw_icon_next(center_x + 56.0, center_y, &self.brush_text);
            }
            TabId::Controls => {
                let x0 = cr.x + 4.0;
                let avail_w = (cr.w - 8.0).max(160.0);
                let gap = 10.0;
                let card_w = (avail_w - gap) * 0.5;
                let card_h = 80.0;
                let y0 = cr.y + 4.0 + dy0;

                // Sound & Display nested 12px-radius glass sub-cards with 24px glossy fill sliders
                let sound_card = RectF::new(x0, y0, card_w, card_h);
                self.draw_control_slider_card(
                    sound_card,
                    "Sound",
                    vm.controls.volume,
                    vm.controls.muted,
                    true,
                    HitAction::VolumeSlider,
                );

                let display_card = RectF::new(x0 + card_w + gap, y0, card_w, card_h);
                self.draw_control_slider_card(
                    display_card,
                    "Display",
                    vm.controls.brightness,
                    false,
                    false,
                    HitAction::BrightnessSlider,
                );

                // 4-up row of concentric 12px-radius Control Center tiles
                let y1 = y0 + card_h + gap + (dy1 - dy0 * 0.5).max(0.0);
                let tile_h = (cr.y + cr.h - 4.0 - y1).clamp(72.0, 88.0);
                let tile_w = (avail_w - gap * 3.0) / 4.0;

                let wifi_on = vm.controls.wifi_on == Some(true);
                let bt_on = vm.controls.bluetooth_on == Some(true);

                let t0 = RectF::new(x0, y1, tile_w, tile_h);
                let t1 = RectF::new(x0 + tile_w + gap, y1, tile_w, tile_h);
                let t2 = RectF::new(x0 + (tile_w + gap) * 2.0, y1, tile_w, tile_h);
                let t3 = RectF::new(x0 + (tile_w + gap) * 3.0, y1, tile_w, tile_h);

                self.draw_control_tile(
                    t0,
                    "Wi-Fi",
                    if wifi_on { pal.accent } else { pal.tile_off },
                    wifi_on,
                    HitAction::ToggleWifi,
                    0,
                );
                self.draw_control_tile(
                    t1,
                    "Bluetooth",
                    if bt_on { pal.accent } else { pal.tile_off },
                    bt_on,
                    HitAction::ToggleBluetooth,
                    1,
                );
                self.draw_control_tile(
                    t2,
                    if vm.controls.mic_muted { "Mic Off" } else { "Mic" },
                    if vm.controls.mic_muted {
                        pal.badge_danger
                    } else {
                        pal.tile_off
                    },
                    vm.controls.mic_muted,
                    HitAction::ToggleMicMute,
                    2,
                );
                self.draw_control_tile(
                    t3,
                    if vm.controls.muted { "Muted" } else { "Audio" },
                    if vm.controls.muted {
                        pal.badge_danger
                    } else {
                        pal.tile_off
                    },
                    vm.controls.muted,
                    HitAction::ToggleRenderMute,
                    3,
                );
            }
            TabId::Clipboard => {
                let card = RectF::new(cr.x + 4.0, cr.y + 4.0 + dy0 * 0.5, cr.w - 8.0, cr.h - 8.0);
                self.draw_glass_card(card, 12.0, false);

                self.draw_text_row(
                    RectF::new(card.x + 14.0, row0_y, card.w - 108.0, 24.0),
                    "Clipboard History (Click to Copy)",
                    true,
                    true,
                );
                self.draw_button(
                    RectF::new(card.x + card.w - 86.0, row0_y, 72.0, 24.0),
                    "Clear",
                    false,
                    HitAction::ClipboardClear,
                );
                if vm.clipboard.items.is_empty() {
                    self.draw_text_row(
                        RectF::new(card.x + 14.0, row1_y, card.w - 28.0, 24.0),
                        "Copy text or images (password managers auto-ignored)",
                        false,
                        false,
                    );
                } else {
                    for (idx, item) in vm.clipboard.items.iter().take(4).enumerate() {
                        let iy = row1_y + (idx as f32) * 32.0;
                        self.draw_button(
                            RectF::new(card.x + 14.0, iy, card.w - 92.0, 26.0),
                            item.preview.as_str(),
                            false,
                            HitAction::ClipboardItem(idx),
                        );
                        self.draw_button(
                            RectF::new(card.x + card.w - 72.0, iy, 58.0, 26.0),
                            if item.pinned { "Pinned" } else { "Pin" },
                            item.pinned,
                            HitAction::ClipboardPin(idx),
                        );
                    }
                }
            }
            TabId::FileShelf => {
                let card = RectF::new(cr.x + 4.0, cr.y + 4.0 + dy0 * 0.5, cr.w - 8.0, cr.h - 8.0);
                self.draw_glass_card(card, 12.0, false);

                self.draw_text_row(
                    RectF::new(card.x + 14.0, row0_y, card.w - 100.0, 24.0),
                    "File Shelf • Send to Phone",
                    true,
                    true,
                );
                if !vm.fileshelf.share_url.is_empty() {
                    self.draw_button(
                        RectF::new(card.x + card.w - 82.0, row0_y, 68.0, 24.0),
                        "Clear",
                        false,
                        HitAction::ClearFileShelf,
                    );
                }
                if vm.fileshelf.qr_size > 0
                    && vm.fileshelf.qr_modules.len() == vm.fileshelf.qr_size * vm.fileshelf.qr_size
                {
                    let qsz = vm.fileshelf.qr_size;
                    let box_px = 112.0f32;
                    let qx = card.x + 14.0;
                    let qy = row1_y + 2.0;
                    let pad = 7.0;
                    let white_bg = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: qx,
                            top: qy,
                            right: qx + box_px,
                            bottom: qy + box_px,
                        },
                        radiusX: 12.0,
                        radiusY: 12.0,
                    };
                    self.brush_badge.SetColor(&rgba(250, 251, 255, 1.0));
                    self.d2d_rt
                        .FillRoundedRectangle(&white_bg, &self.brush_badge);
                    self.brush_badge.SetColor(&rgba(14, 16, 22, 1.0));
                    let cell = (box_px - pad * 2.0) / qsz as f32;
                    for ry in 0..qsz {
                        for rx in 0..qsz {
                            if vm.fileshelf.qr_modules[ry * qsz + rx] {
                                let mr = D2D_RECT_F {
                                    left: qx + pad + rx as f32 * cell,
                                    top: qy + pad + ry as f32 * cell,
                                    right: qx + pad + (rx + 1) as f32 * cell,
                                    bottom: qy + pad + (ry + 1) as f32 * cell,
                                };
                                self.d2d_rt.FillRectangle(&mr, &self.brush_badge);
                            }
                        }
                    }

                    let info_x = qx + box_px + 14.0;
                    let info_w = card.w - box_px - 42.0;
                    self.draw_text_row(
                        RectF::new(info_x, qy, info_w, 22.0),
                        "Scan on phone (same Wi-Fi):",
                        false,
                        true,
                    );
                    self.draw_text_row(
                        RectF::new(info_x, qy + 24.0, info_w, 24.0),
                        vm.fileshelf.share_url.as_str(),
                        false,
                        false,
                    );
                    self.scratch.ascii_buf.clear();
                    for (idx, name) in vm.fileshelf.file_names.iter().enumerate() {
                        if idx > 0 {
                            self.scratch.ascii_buf.push_str(", ");
                        }
                        self.scratch.ascii_buf.push_str(name);
                    }
                    self.draw_text_row_from_ascii_scratch(
                        RectF::new(info_x, qy + 52.0, info_w, 24.0),
                        false,
                        false,
                    );
                } else {
                    self.draw_text_row(
                        RectF::new(card.x + 14.0, row1_y, card.w - 28.0, 24.0),
                        "Drop files onto island to start ephemeral LAN HTTP + QR share",
                        false,
                        false,
                    );
                }
            }
            TabId::Widgets => {
                self.draw_system_stats_cards(sm, cfg, vm, lay, reveal);
            }
            TabId::Settings => {
                let card = RectF::new(cr.x + 4.0, cr.y + 4.0 + dy0 * 0.5, cr.w - 8.0, cr.h - 8.0);
                self.draw_glass_card(card, 12.0, false);

                self.draw_text_row(
                    RectF::new(card.x + 14.0, row0_y, card.w - 28.0, 24.0),
                    "IslandRS Settings & Visual Effects",
                    true,
                    true,
                );
                let gap = 8.0;
                let x0 = card.x + 14.0;
                let bw = ((card.w - 28.0 - gap * 2.0) / 3.0).floor();
                let y1 = row1_y + 2.0;
                let mode_label = match cfg.mode {
                    AppearanceMode::FloatingIsland => "Mode: Island",
                    AppearanceMode::Notch => "Mode: Notch",
                };
                self.draw_button(RectF::new(x0, y1, bw, 28.0), mode_label, true, HitAction::ToggleMode);
                self.draw_button(RectF::new(x0 + bw + gap, y1, bw, 28.0), cfg.theme.label(), true, HitAction::CycleTheme);
                self.draw_button(RectF::new(x0 + (bw + gap) * 2.0, y1, bw, 28.0), if cfg.auto_hide_when_idle { "AutoHide: On" } else { "AutoHide: Off" }, cfg.auto_hide_when_idle, HitAction::ToggleAutoHide);

                let y2 = y1 + 34.0;
                self.draw_button(RectF::new(x0, y2, bw, 28.0), if cfg.start_with_windows { "Autostart: On" } else { "Autostart: Off" }, cfg.start_with_windows, HitAction::ToggleStartWithWindows);
                self.draw_button(RectF::new(x0 + bw + gap, y2, bw, 28.0), if cfg.perf_overlay { "Perf HUD: On" } else { "Perf HUD: Off" }, cfg.perf_overlay, HitAction::TogglePerfOverlay);
                let strip_mode = cfg.effective_fullscreen_strip_mode();
                let strip_label = match strip_mode {
                    FullscreenStripMode::Hidden => "GameStrip: Hidden",
                    FullscreenStripMode::SlimStrip => "GameStrip: Slim",
                };
                self.draw_button(
                    RectF::new(x0 + (bw + gap) * 2.0, y2, bw, 28.0),
                    strip_label,
                    strip_mode == FullscreenStripMode::SlimStrip,
                    HitAction::ToggleGameStrip,
                );

                let y3 = y2 + 34.0;
                self.draw_button(RectF::new(x0, y3, bw, 28.0), if cfg.effects.backdrop_blur { "Blur: On" } else { "Blur: Off" }, cfg.effects.backdrop_blur, HitAction::ToggleEffect(0));
                self.draw_button(RectF::new(x0 + bw + gap, y3, bw, 28.0), if cfg.effects.ambient_album_glow { "Glow: On" } else { "Glow: Off" }, cfg.effects.ambient_album_glow, HitAction::ToggleEffect(1));
                self.draw_button(RectF::new(x0 + (bw + gap) * 2.0, y3, bw, 28.0), if cfg.effects.audio_visualizer { "Viz: On" } else { "Viz: Off" }, cfg.effects.audio_visualizer, HitAction::ToggleEffect(2));

                let y4 = y3 + 34.0;
                self.draw_button(RectF::new(x0, y4, bw, 28.0), if cfg.effects.confetti_burst { "Confetti: On" } else { "Confetti: Off" }, cfg.effects.confetti_burst, HitAction::ToggleEffect(3));
                self.draw_button(RectF::new(x0 + bw + gap, y4, bw, 28.0), if cfg.effects.edge_refraction_highlight { "EdgeRim: On" } else { "EdgeRim: Off" }, cfg.effects.edge_refraction_highlight, HitAction::ToggleEffect(4));
                self.draw_button(RectF::new(x0 + (bw + gap) * 2.0, y4, bw, 28.0), if cfg.effects.spring_morph { "Springs: On" } else { "Springs: Off" }, cfg.effects.spring_morph, HitAction::ToggleEffect(5));

                let y5 = y4 + 34.0;
                self.draw_button(
                    RectF::new(x0, y5, bw, 28.0),
                    if cfg.pill_telemetry_peek { "PillStats: On" } else { "PillStats: Off" },
                    cfg.pill_telemetry_peek,
                    HitAction::TogglePillTelemetry,
                );
            }
        }
    }

    unsafe fn draw_glass_card(&self, r: RectF, radius: f32, active: bool) {
        let rr = d2d_rr(r, radius);
        if active {
            self.d2d_rt
                .FillRoundedRectangle(&rr, &self.brush_accent_fill);
            self.d2d_rt
                .DrawRoundedRectangle(&rr, &self.brush_accent_rim, 0.75, None);
        } else {
            self.d2d_rt.FillRoundedRectangle(&rr, &self.brush_inner);
            self.d2d_rt
                .DrawRoundedRectangle(&rr, &self.brush_card_border, 0.75, None);
        }
    }

    unsafe fn draw_button(
        &mut self,
        r: RectF,
        label: &str,
        active: bool,
        action: HitAction,
    ) {
        self.scratch.layout_scratch.push_hit(r, action);
        let radius = if r.h >= 26.0 { 10.0 } else { 8.0 };
        self.draw_glass_card(r, radius, active);
        let u16s = self.scratch.utf16(label);
        let rect = D2D_RECT_F {
            left: r.x + 6.0,
            top: r.y,
            right: (r.x + r.w - 6.0).max(r.x + 8.0),
            bottom: r.y + r.h,
        };
        let fg = if active {
            &self.brush_on_accent
        } else {
            &self.brush_text
        };
        draw_text_with_contrast_shadow(
            &self.d2d_rt,
            u16s,
            &self.fmt_btn,
            &rect,
            fg,
            &self.brush_text_shadow,
        );
    }

    unsafe fn draw_text_row(
        &mut self,
        r: RectF,
        text: &str,
        title: bool,
        primary_color: bool,
    ) {
        let u16s = self.scratch.utf16(text);
        let fmt = if title {
            &self.fmt_title
        } else {
            &self.fmt_body
        };
        let brush = if primary_color {
            &self.brush_text
        } else {
            &self.brush_muted
        };
        let d2d_rect = D2D_RECT_F {
            left: r.x,
            top: r.y,
            right: r.x + r.w,
            bottom: r.y + r.h,
        };
        draw_text_with_contrast_shadow(
            &self.d2d_rt,
            u16s,
            fmt,
            &d2d_rect,
            brush,
            &self.brush_text_shadow,
        );
    }

    unsafe fn draw_system_stats_cards(
        &mut self,
        sm: &StateMachine,
        cfg: &AppConfig,
        vm: &RenderViewModel,
        lay: &IslandLayout,
        reveal: f32,
    ) {
        let cards = lay.stat_card_rects;
        let skip_row_bottom = matches!(sm.hovered_stat_card, Some(0 | 1));
        let skip_row_top = matches!(sm.hovered_stat_card, Some(2 | 3));
        for (idx, &base_c) in cards.iter().enumerate() {
            if (skip_row_bottom && idx >= 2) || (skip_row_top && idx < 2) {
                continue;
            }
            let y_shift = (1.0 - stagger_t(reveal, idx)) * 6.0;
            let c = RectF::new(base_c.x, base_c.y + y_shift, base_c.w, base_c.h);
            self.draw_glass_card(c, 12.0, sm.hovered_stat_card == Some(idx));

            match idx {
                0 => self.draw_stat_card_cpu(c, vm),
                1 => self.draw_stat_card_gpu(c, vm),
                2 => self.draw_stat_card_ram(c, vm),
                _ => self.draw_stat_card_net(c, cfg, vm),
            }
        }

        if let Some(hovered_idx) = sm.hovered_stat_card {
            self.draw_top_processes_overlay(hovered_idx, &cards, vm);
        }
    }

    unsafe fn draw_mono_rect(
        &mut self,
        rect: D2D_RECT_F,
        accent_color: bool,
    ) {
        self.scratch.utf16_buf.clear();
        self.scratch
            .utf16_buf
            .extend(self.scratch.ascii_buf.encode_utf16());
        let brush = if accent_color {
            &self.brush_accent
        } else {
            &self.brush_text
        };
        draw_text_with_contrast_shadow(
            &self.d2d_rt,
            &self.scratch.utf16_buf,
            &self.fmt_mono,
            &rect,
            brush,
            &self.brush_text_shadow,
        );
    }

    unsafe fn draw_stat_card_cpu(&mut self, c: RectF, vm: &RenderViewModel) {
        self.draw_text_row(RectF::new(c.x + 10.0, c.y + 4.0, 44.0, 18.0), "CPU", false, true);

        self.scratch.ascii_buf.clear();
        if let Some(cpu) = vm.gamestrip.cpu_pct {
            let _ = write!(self.scratch.ascii_buf, "{:>3.0}%", cpu.round());
        } else {
            let _ = write!(self.scratch.ascii_buf, " --%");
        }
        if let Some(ct) = vm.gamestrip.cpu_temp_c {
            let _ = write!(self.scratch.ascii_buf, "  {:.0}°C", ct.round());
        }
        self.draw_mono_rect(
            D2D_RECT_F {
                left: c.x + 54.0,
                top: c.y + 4.0,
                right: c.x + c.w - 10.0,
                bottom: c.y + 22.0,
            },
            true,
        );

        let gx = c.x + 10.0;
        let gy = c.y + 26.0;
        let gw = (c.w - 20.0).max(20.0);
        let gh = (c.h - 35.0).max(16.0);

        // Baseline & 50% reference gridlines
        self.d2d_rt.DrawLine(
            D2D_POINT_2F { x: gx, y: gy + gh * 0.5 },
            D2D_POINT_2F { x: gx + gw, y: gy + gh * 0.5 },
            &self.brush_border,
            0.5,
            None,
        );
        self.d2d_rt.DrawLine(
            D2D_POINT_2F { x: gx, y: gy + gh },
            D2D_POINT_2F { x: gx + gw, y: gy + gh },
            &self.brush_border,
            0.7,
            None,
        );

        let len = vm.gamestrip.cpu_history_len.min(30);
        if len == 0 {
            return;
        }
        let slot_start = 30usize.saturating_sub(len);
        let sample_pt = |i: usize| -> D2D_POINT_2F {
            let x = if len == 1 && i == 0 {
                gx
            } else {
                gx + ((slot_start + i) as f32 / 29.0) * gw
            };
            let pct = vm.gamestrip.cpu_history[i].clamp(0.0, 100.0);
            let y = gy + gh - (pct / 100.0) * gh;
            D2D_POINT_2F { x, y }
        };

        // Soft shaded area under sparkline
        if let Ok(fill_geom) = self.d2d_factory.CreatePathGeometry() {
            if let Ok(sink) = fill_geom.Open() {
                let first = sample_pt(0);
                sink.BeginFigure(
                    D2D_POINT_2F {
                        x: first.x,
                        y: gy + gh,
                    },
                    D2D1_FIGURE_BEGIN_FILLED,
                );
                sink.AddLine(first);
                let mut last = first;
                if len == 1 {
                    last = D2D_POINT_2F {
                        x: gx + gw,
                        y: first.y,
                    };
                    sink.AddLine(last);
                } else {
                    for i in 1..len {
                        last = sample_pt(i);
                        sink.AddLine(last);
                    }
                }
                sink.AddLine(D2D_POINT_2F {
                    x: last.x,
                    y: gy + gh,
                });
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                let _ = sink.Close();
                self.d2d_rt.FillGeometry(&fill_geom, &self.brush_sheen, None);
            }
        }

        // Crisp polyline sparkline stroke
        if let Ok(line_geom) = self.d2d_factory.CreatePathGeometry() {
            if let Ok(sink) = line_geom.Open() {
                let first = sample_pt(0);
                sink.BeginFigure(first, D2D1_FIGURE_BEGIN_HOLLOW);
                if len == 1 {
                    sink.AddLine(D2D_POINT_2F {
                        x: gx + gw,
                        y: first.y,
                    });
                } else {
                    for i in 1..len {
                        sink.AddLine(sample_pt(i));
                    }
                }
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                let _ = sink.Close();
                self.d2d_rt
                    .DrawGeometry(&line_geom, &self.brush_accent, 1.6, None);
            }
        }
    }

    unsafe fn draw_stat_card_gpu(&mut self, c: RectF, vm: &RenderViewModel) {
        self.draw_text_row(RectF::new(c.x + 10.0, c.y + 4.0, 44.0, 18.0), "GPU", false, true);

        self.scratch.ascii_buf.clear();
        if let Some(gpu) = vm.gamestrip.gpu_pct {
            let _ = write!(self.scratch.ascii_buf, "{:>3.0}%", gpu.round());
        } else {
            let _ = write!(self.scratch.ascii_buf, "N/A");
        }
        if let Some(gt) = vm.gamestrip.gpu_temp_c {
            let _ = write!(self.scratch.ascii_buf, "  {:.0}°C", gt.round());
        }
        self.draw_mono_rect(
            D2D_RECT_F {
                left: c.x + 54.0,
                top: c.y + 4.0,
                right: c.x + c.w - 10.0,
                bottom: c.y + 22.0,
            },
            true,
        );

        self.scratch.ascii_buf.clear();
        if vm.gamestrip.vram_total_mb > 0.0 {
            let _ = write!(
                self.scratch.ascii_buf,
                "VRAM {:.0}/{:.0} MB",
                vm.gamestrip.vram_used_mb, vm.gamestrip.vram_total_mb
            );
        } else if vm.gamestrip.vram_used_mb > 0.0 {
            let _ = write!(
                self.scratch.ascii_buf,
                "VRAM {:.0} MB",
                vm.gamestrip.vram_used_mb
            );
        } else {
            let _ = write!(self.scratch.ascii_buf, "VRAM N/A");
        }
        self.draw_mono_rect(
            D2D_RECT_F {
                left: c.x + 10.0,
                top: c.y + 27.0,
                right: c.x + c.w - 10.0,
                bottom: c.y + 45.0,
            },
            false,
        );

        let track = RectF::new(c.x + 10.0, c.y + 52.0, (c.w - 20.0).max(20.0), 8.0);
        let frac = vm
            .gamestrip
            .gpu_pct
            .map(|g| (g / 100.0).clamp(0.0, 1.0))
            .unwrap_or_else(|| {
                if vm.gamestrip.vram_total_mb > 0.0 {
                    (vm.gamestrip.vram_used_mb / vm.gamestrip.vram_total_mb).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            });
        self.draw_capsule_bar(track, frac, 4.0);

        self.scratch.ascii_buf.clear();
        let _ = write!(self.scratch.ascii_buf, "{}", vm.gamestrip.fps_text);
        self.draw_mono_rect(
            D2D_RECT_F {
                left: c.x + 10.0,
                top: c.y + 65.0,
                right: c.x + c.w - 10.0,
                bottom: c.y + 82.0,
            },
            false,
        );
    }

    unsafe fn draw_stat_card_ram(&mut self, c: RectF, vm: &RenderViewModel) {
        self.draw_text_row(RectF::new(c.x + 10.0, c.y + 4.0, 44.0, 18.0), "RAM", false, true);

        self.scratch.ascii_buf.clear();
        let _ = write!(self.scratch.ascii_buf, "{:>3.0}%", vm.gamestrip.ram_pct.round());
        self.draw_mono_rect(
            D2D_RECT_F {
                left: c.x + 54.0,
                top: c.y + 4.0,
                right: c.x + c.w - 10.0,
                bottom: c.y + 22.0,
            },
            true,
        );

        // Radial arc gauge on left
        let cx = c.x + 34.0;
        let cy = c.y + 54.0;
        let radius = 19.0;
        self.d2d_rt.DrawEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: radius,
                radiusY: radius,
            },
            &self.brush_border,
            4.5,
            None,
        );
        let frac = (vm.gamestrip.ram_pct / 100.0).clamp(0.0, 1.0);
        if frac > 0.005 {
            let angle = (frac * 360.0).min(359.5).to_radians();
            let start = D2D_POINT_2F {
                x: cx,
                y: cy - radius,
            };
            let end = D2D_POINT_2F {
                x: cx + radius * angle.sin(),
                y: cy - radius * angle.cos(),
            };
            let arc_size = if angle > std::f32::consts::PI {
                D2D1_ARC_SIZE_LARGE
            } else {
                D2D1_ARC_SIZE_SMALL
            };
            if let Ok(arc_geom) = self.d2d_factory.CreatePathGeometry() {
                if let Ok(sink) = arc_geom.Open() {
                    sink.BeginFigure(start, D2D1_FIGURE_BEGIN_HOLLOW);
                    sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: end,
                        size: D2D_SIZE_F {
                            width: radius,
                            height: radius,
                        },
                        rotationAngle: 0.0,
                        sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                        arcSize: arc_size,
                    });
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    let _ = sink.Close();
                    self.d2d_rt
                        .DrawGeometry(&arc_geom, &self.brush_accent, 4.5, None);
                }
            }
        }

        // Used / Total GB + capsule bar on right
        self.scratch.ascii_buf.clear();
        let _ = write!(
            self.scratch.ascii_buf,
            "{:.1}/{:.0} GB",
            vm.gamestrip.ram_used_gb, vm.gamestrip.ram_total_gb
        );
        self.draw_mono_rect(
            D2D_RECT_F {
                left: c.x + 64.0,
                top: c.y + 30.0,
                right: c.x + c.w - 10.0,
                bottom: c.y + 48.0,
            },
            false,
        );
        self.draw_text_row(
            RectF::new(c.x + 64.0, c.y + 46.0, c.w - 74.0, 16.0),
            "Used Memory",
            false,
            false,
        );
        self.draw_capsule_bar(
            RectF::new(c.x + 64.0, c.y + 66.0, (c.w - 74.0).max(20.0), 8.0),
            frac,
            4.0,
        );
    }

    unsafe fn draw_stat_card_net(&mut self, c: RectF, cfg: &AppConfig, vm: &RenderViewModel) {
        self.draw_text_row(RectF::new(c.x + 10.0, c.y + 4.0, 40.0, 18.0), "NET", false, true);

        self.scratch.ascii_buf.clear();
        if let Some(rem) = vm.widgets.active_timer_secs {
            let _ = write!(self.scratch.ascii_buf, "{:02}:{:02}", rem / 60, rem % 60);
        } else if !vm.widgets.time_str.is_empty() {
            let _ = write!(self.scratch.ascii_buf, "{}", vm.widgets.time_str);
        } else {
            let _ = write!(self.scratch.ascii_buf, "--:--");
        }
        self.draw_mono_rect(
            D2D_RECT_F {
                left: c.x + 50.0,
                top: c.y + 4.0,
                right: c.x + c.w - 48.0,
                bottom: c.y + 22.0,
            },
            true,
        );
        self.draw_button(
            RectF::new(c.x + c.w - 44.0, c.y + 4.0, 36.0, 18.0),
            if cfg.clock_24h { "24h" } else { "12h" },
            false,
            HitAction::ToggleClockFormat,
        );

        self.scratch.ascii_buf.clear();
        let _ = write!(
            self.scratch.ascii_buf,
            "\u{2193} {:>5.2} MB/s",
            vm.gamestrip.net_down_mb_s
        );
        self.draw_mono_rect(
            D2D_RECT_F {
                left: c.x + 10.0,
                top: c.y + 24.0,
                right: c.x + c.w - 10.0,
                bottom: c.y + 40.0,
            },
            false,
        );

        self.scratch.ascii_buf.clear();
        let _ = write!(
            self.scratch.ascii_buf,
            "\u{2191} {:>5.2} MB/s",
            vm.gamestrip.net_up_mb_s
        );
        self.draw_mono_rect(
            D2D_RECT_F {
                left: c.x + 10.0,
                top: c.y + 40.0,
                right: c.x + c.w - 10.0,
                bottom: c.y + 56.0,
            },
            false,
        );

        let by = c.y + c.h - 27.0;
        let bx = c.x + 8.0;
        let bw_avail = (c.w - 16.0).max(120.0);
        let gap = 4.0;
        let w_each = ((bw_avail - gap * 3.0) / 4.0).floor();
        self.draw_button(RectF::new(bx, by, w_each, 21.0), "+1m", false, HitAction::StartTimerPreset(60));
        self.draw_button(RectF::new(bx + w_each + gap, by, w_each, 21.0), "+5m", false, HitAction::StartTimerPreset(300));
        self.draw_button(RectF::new(bx + (w_each + gap) * 2.0, by, w_each, 21.0), "+15m", false, HitAction::StartTimerPreset(900));
        self.draw_button(RectF::new(bx + (w_each + gap) * 3.0, by, w_each, 21.0), "Stop", false, HitAction::ClearTimers);
    }

    unsafe fn draw_capsule_bar(&self, rect: RectF, frac: f32, radius: f32) {
        let track_rr = d2d_rr(rect, radius);
        self.d2d_rt
            .FillRoundedRectangle(&track_rr, &self.brush_slider_track);
        self.d2d_rt
            .DrawRoundedRectangle(&track_rr, &self.brush_card_border, 0.75, None);
        let f = frac.clamp(0.0, 1.0);
        if f > 0.01 {
            let fill_w = (rect.w * f).max(radius * 2.0).min(rect.w);
            let fill_rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: rect.x,
                    top: rect.y,
                    right: rect.x + fill_w,
                    bottom: rect.y + rect.h,
                },
                radiusX: radius,
                radiusY: radius,
            };
            self.d2d_rt.FillRoundedRectangle(&fill_rr, &self.brush_accent);
        }
    }

    unsafe fn draw_top_processes_overlay(
        &mut self,
        hovered_idx: usize,
        cards: &[RectF; 4],
        vm: &RenderViewModel,
    ) {
        let overlay_y = if hovered_idx < 2 {
            cards[2].y
        } else {
            cards[0].y
        };
        let overlay_x = cards[0].x;
        let overlay_w = (cards[1].x + cards[1].w - cards[0].x).max(160.0);
        let overlay_h = cards[0].h.max(78.0);

        let ov_rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: overlay_x,
                top: overlay_y,
                right: overlay_x + overlay_w,
                bottom: overlay_y + overlay_h,
            },
            radiusX: 12.0,
            radiusY: 12.0,
        };
        self.d2d_rt.FillRoundedRectangle(&ov_rr, &self.brush_bg);
        self.d2d_rt
            .DrawRoundedRectangle(&ov_rr, &self.brush_accent_rim, 1.0, None);

        self.draw_text_row(
            RectF::new(overlay_x + 12.0, overlay_y + 4.0, overlay_w - 24.0, 18.0),
            "Top Processes (CPU \u{00B7} RAM)",
            false,
            true,
        );

        if vm.gamestrip.top_processes.is_empty() {
            self.scratch.ascii_buf.clear();
            let _ = write!(self.scratch.ascii_buf, "Sampling native Win32 processes...");
            self.draw_mono_rect(
                D2D_RECT_F {
                    left: overlay_x + 12.0,
                    top: overlay_y + 26.0,
                    right: overlay_x + overlay_w - 12.0,
                    bottom: overlay_y + 44.0,
                },
                false,
            );
            return;
        }

        for (i, proc_stat) in vm.gamestrip.top_processes.iter().take(3).enumerate() {
            let row_top = overlay_y + 24.0 + (i as f32) * 19.0;
            self.scratch.ascii_buf.clear();
            let mut end = proc_stat.name.len().min(22);
            while end > 0 && !proc_stat.name.is_char_boundary(end) {
                end -= 1;
            }
            let short_name = &proc_stat.name[..end];
            let _ = write!(
                self.scratch.ascii_buf,
                "{:<22} \u{00B7} {:>5.1}% CPU \u{00B7} {:>6.0} MB",
                short_name, proc_stat.cpu_pct, proc_stat.ram_mb
            );
            self.draw_mono_rect(
                D2D_RECT_F {
                    left: overlay_x + 12.0,
                    top: row_top,
                    right: overlay_x + overlay_w - 12.0,
                    bottom: row_top + 18.0,
                },
                i == 0,
            );
        }
    }

    unsafe fn draw_game_strip(
        &mut self,
        strip_rect: RectF,
        acrylic_fill: bool,
    ) {
        let strip = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: strip_rect.x,
                top: strip_rect.y,
                right: strip_rect.x + strip_rect.w,
                bottom: strip_rect.y + strip_rect.h,
            },
            radiusX: 12.0,
            radiusY: 12.0,
        };
        if acrylic_fill {
            self.d2d_rt.FillRoundedRectangle(&strip, &self.brush_bg);
        }
        self.d2d_rt
            .DrawRoundedRectangle(&strip, &self.brush_border, 1.0, None);

        let dot_y = strip_rect.y + strip_rect.h * 0.5;
        self.d2d_rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: strip_rect.x + 12.0,
                    y: dot_y,
                },
                radiusX: 3.2,
                radiusY: 3.2,
            },
            &self.brush_accent,
        );

        self.scratch.utf16_buf.clear();
        self.scratch
            .utf16_buf
            .extend(self.scratch.ascii_buf.encode_utf16());
        let strip_text_rect = D2D_RECT_F {
            left: strip.rect.left + 21.0,
            top: strip.rect.top,
            right: strip.rect.right - 10.0,
            bottom: strip.rect.bottom,
        };
        draw_text_with_contrast_shadow(
            &self.d2d_rt,
            &self.scratch.utf16_buf,
            &self.fmt_mono,
            &strip_text_rect,
            &self.brush_text,
            &self.brush_text_shadow,
        );
    }

    unsafe fn draw_text_row_from_ascii_scratch(
        &mut self,
        r: RectF,
        title: bool,
        primary_color: bool,
    ) {
        self.scratch.utf16_buf.clear();
        self.scratch
            .utf16_buf
            .extend(self.scratch.ascii_buf.encode_utf16());
        let fmt = if title {
            &self.fmt_title
        } else {
            &self.fmt_body
        };
        let brush = if primary_color {
            &self.brush_text
        } else {
            &self.brush_muted
        };
        let d2d_rect = D2D_RECT_F {
            left: r.x,
            top: r.y,
            right: r.x + r.w,
            bottom: r.y + r.h,
        };
        draw_text_with_contrast_shadow(
            &self.d2d_rt,
            &self.scratch.utf16_buf,
            fmt,
            &d2d_rect,
            brush,
            &self.brush_text_shadow,
        );
    }

    unsafe fn draw_perf_overlay(&mut self, p: PerfReadout, host_w: f32, host_h: f32) {
        self.scratch.ascii_buf.clear();
        let _ = write!(
            self.scratch.ascii_buf,
            "{} us | {:.0} Hz | CPU {:.2}% | RAM {:.1} MB",
            p.frame_us, p.fps, p.cpu_percent, p.ram_mb
        );
        let top = (host_h - 30.0).max(4.0);
        let bottom = (host_h - 6.0).min(host_h).max(top + 20.0);
        let right = (host_w - 12.0).clamp(120.0, 360.0);
        let hud_rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 12.0,
                top,
                right,
                bottom,
            },
            radiusX: 8.0,
            radiusY: 8.0,
        };
        self.d2d_rt.FillRoundedRectangle(&hud_rect, &self.brush_bg);
        self.d2d_rt
            .DrawRoundedRectangle(&hud_rect, &self.brush_border, 1.0, None);
        self.scratch.utf16_buf.clear();
        self.scratch
            .utf16_buf
            .extend(self.scratch.ascii_buf.encode_utf16());
        let text_rect = D2D_RECT_F {
            left: hud_rect.rect.left + 8.0,
            top: hud_rect.rect.top,
            right: hud_rect.rect.right - 8.0,
            bottom: hud_rect.rect.bottom,
        };
        self.d2d_rt.DrawText(
            &self.scratch.utf16_buf,
            &self.fmt_mono,
            &text_rect,
            &self.brush_accent,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_control_slider_card(
        &mut self,
        card: RectF,
        title: &str,
        value: f32,
        muted: bool,
        is_sound: bool,
        action: HitAction,
    ) {
        self.draw_glass_card(card, 12.0, false);
        draw_formatted_text_free(
            &self.d2d_rt,
            &mut self.scratch,
            RectF::new(card.x + 12.0, card.y + 10.0, card.w - 64.0, 20.0),
            title,
            &self.fmt_media_artist,
            &self.brush_text,
            &self.brush_text_shadow,
        );

        let pct = (value.clamp(0.0, 1.0) * 100.0).round() as u32;
        self.scratch.ascii_buf.clear();
        let _ = write!(self.scratch.ascii_buf, "{pct}%");
        draw_mono_rect_aligned_free(
            &self.d2d_rt,
            &mut self.scratch,
            D2D_RECT_F {
                left: card.x + card.w - 54.0,
                top: card.y + 10.0,
                right: card.x + card.w - 12.0,
                bottom: card.y + 30.0,
            },
            &self.fmt_mono_right,
            &self.brush_muted,
            &self.brush_text_shadow,
        );

        let slider = RectF::new(card.x + 12.0, card.y + 40.0, (card.w - 24.0).max(40.0), 24.0);
        self.scratch.layout_scratch.push_hit(slider, action);

        let track_rr = d2d_rr(slider, 12.0);
        self.d2d_rt
            .FillRoundedRectangle(&track_rr, &self.brush_slider_track);
        self.d2d_rt
            .DrawRoundedRectangle(&track_rr, &self.brush_card_border, 0.75, None);

        let v = value.clamp(0.0, 1.0);
        let fill_w = slider.w * v;
        if v > 0.005 {
            let w_draw = fill_w.max(10.0).min(slider.w);
            let rx = (w_draw * 0.5).min(12.0);
            let ry = if w_draw < 24.0 {
                (12.0 * (w_draw / 24.0)).max(6.0)
            } else {
                12.0
            };
            let fill_rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: slider.x,
                    top: slider.y,
                    right: slider.x + w_draw,
                    bottom: slider.y + slider.h,
                },
                radiusX: rx,
                radiusY: ry,
            };
            if muted {
                self.brush_badge.SetColor(&rgba(255, 255, 255, 0.52));
                self.d2d_rt
                    .FillRoundedRectangle(&fill_rr, &self.brush_badge);
            } else {
                self.d2d_rt
                    .FillRoundedRectangle(&fill_rr, &self.brush_white);
            }
        }

        let gx = slider.x + 14.0;
        let gy = slider.y + slider.h * 0.5;
        let glyph_on_white = fill_w > 22.0;
        let glyph_brush = if glyph_on_white {
            &self.brush_dark_glyph
        } else {
            &self.brush_white
        };
        if is_sound {
            self.draw_icon_speaker(gx, gy, muted, glyph_brush);
        } else {
            self.draw_icon_sun(gx, gy, glyph_brush);
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_control_tile(
        &mut self,
        tile: RectF,
        label: &str,
        well_color: D2D1_COLOR_F,
        active: bool,
        action: HitAction,
        icon_kind: u8,
    ) {
        self.scratch.layout_scratch.push_hit(tile, action);
        self.draw_glass_card(tile, 12.0, false);

        let cx = tile.x + tile.w * 0.5;
        let cy = tile.y + 30.0;
        self.brush_badge.SetColor(&well_color);
        self.d2d_rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: 16.0,
                radiusY: 16.0,
            },
            &self.brush_badge,
        );
        if active {
            self.d2d_rt.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: 16.0,
                    radiusY: 16.0,
                },
                &self.brush_card_border,
                0.75,
                None,
            );
        }

        let icon_brush = if !active && well_color.r < 0.5 {
            &self.brush_text
        } else {
            &self.brush_white
        };
        match icon_kind {
            0 => self.draw_icon_wifi(cx, cy, icon_brush),
            1 => self.draw_icon_bluetooth(cx, cy, icon_brush),
            2 => self.draw_icon_mic(cx, cy, active, icon_brush),
            _ => self.draw_icon_speaker(cx, cy, active, icon_brush),
        }

        draw_formatted_text_free(
            &self.d2d_rt,
            &mut self.scratch,
            RectF::new(tile.x + 4.0, tile.y + 53.0, tile.w - 8.0, 18.0),
            label,
            &self.fmt_tile_label,
            &self.brush_text,
            &self.brush_text_shadow,
        );
    }

    unsafe fn draw_rounded_bitmap(
        &self,
        bmp: &ID2D1Bitmap1,
        dest: RectF,
        radius: f32,
        alpha: f32,
    ) {
        let sz = bmp.GetSize();
        let sx = dest.w / sz.width.max(1.0);
        let sy = dest.h / sz.height.max(1.0);
        let xform = Matrix3x2 {
            M11: sx,
            M12: 0.0,
            M21: 0.0,
            M22: sy,
            M31: dest.x,
            M32: dest.y,
        };
        let rr = d2d_rr(dest, radius);
        if let Some(ref bbrush) = self.album_brush {
            bbrush.SetTransform(&xform);
            bbrush.SetOpacity(alpha);
            self.d2d_rt.FillRoundedRectangle(&rr, bbrush);
            return;
        }
        let brush_props = D2D1_BITMAP_BRUSH_PROPERTIES {
            extendModeX: D2D1_EXTEND_MODE_CLAMP,
            extendModeY: D2D1_EXTEND_MODE_CLAMP,
            interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
        };
        let bprops = D2D1_BRUSH_PROPERTIES {
            opacity: alpha,
            transform: xform,
        };
        if let Ok(bbrush) = self
            .d2d_rt
            .CreateBitmapBrush(bmp, Some(&brush_props), Some(&bprops))
        {
            self.d2d_rt.FillRoundedRectangle(&rr, &bbrush);
        }
    }

    unsafe fn draw_symmetrical_eq(&self, base_x: f32, mid_y: f32, clock: f32, playing: bool) {
        const ENVELOPE: [f32; 4] = [0.62, 1.0, 1.0, 0.62];
        for (i, &env) in ENVELOPE.iter().enumerate() {
            let amp = if playing {
                let sym = if i < 2 { i } else { 3 - i };
                let phase = clock * (6.8 + sym as f32 * 2.1) + (i as f32) * 1.15;
                0.28 + 0.72 * (0.5 + 0.5 * phase.sin())
            } else {
                0.22
            };
            let bar_h = 3.5 + amp * env * 11.0;
            let bx = base_x + (i as f32) * 4.0;
            let bar = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: bx,
                    top: mid_y - bar_h * 0.5,
                    right: bx + 2.0,
                    bottom: mid_y + bar_h * 0.5,
                },
                radiusX: 1.0,
                radiusY: 1.0,
            };
            self.d2d_rt.FillRoundedRectangle(&bar, &self.brush_badge);
        }
    }

    unsafe fn draw_icon_speaker(
        &self,
        cx: f32,
        cy: f32,
        muted: bool,
        brush: &ID2D1SolidColorBrush,
    ) {
        if let Ok(geom) = self.d2d_factory.CreatePathGeometry() {
            if let Ok(sink) = geom.Open() {
                sink.BeginFigure(
                    D2D_POINT_2F { x: cx - 6.0, y: cy - 2.3 },
                    D2D1_FIGURE_BEGIN_FILLED,
                );
                sink.AddLine(D2D_POINT_2F { x: cx - 3.2, y: cy - 2.3 });
                sink.AddLine(D2D_POINT_2F { x: cx + 0.4, y: cy - 5.4 });
                sink.AddLine(D2D_POINT_2F { x: cx + 0.4, y: cy + 5.4 });
                sink.AddLine(D2D_POINT_2F { x: cx - 3.2, y: cy + 2.3 });
                sink.AddLine(D2D_POINT_2F { x: cx - 6.0, y: cy + 2.3 });
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                let _ = sink.Close();
                self.d2d_rt.FillGeometry(&geom, brush, None);
            }
        }
        if muted {
            self.d2d_rt.DrawLine(
                D2D_POINT_2F { x: cx - 5.5, y: cy + 5.5 },
                D2D_POINT_2F { x: cx + 6.0, y: cy - 6.0 },
                brush,
                1.6,
                Some(&self.round_stroke),
            );
        } else {
            self.draw_arc_stroke(cx + 2.5, cy - 2.6, cx + 2.5, cy + 2.6, 3.3, brush, 1.35);
            self.draw_arc_stroke(cx + 4.4, cy - 4.6, cx + 4.4, cy + 4.6, 5.8, brush, 1.35);
        }
    }

    unsafe fn draw_icon_sun(&self, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
        self.d2d_rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: 3.1,
                radiusY: 3.1,
            },
            brush,
        );
        for k in 0..8 {
            let a = (k as f32) * std::f32::consts::FRAC_PI_4;
            let (s, c) = a.sin_cos();
            self.d2d_rt.DrawLine(
                D2D_POINT_2F {
                    x: cx + c * 4.7,
                    y: cy + s * 4.7,
                },
                D2D_POINT_2F {
                    x: cx + c * 6.5,
                    y: cy + s * 6.5,
                },
                brush,
                1.35,
                Some(&self.round_stroke),
            );
        }
    }

    unsafe fn draw_icon_wifi(&self, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
        let base_y = cy + 5.2;
        self.d2d_rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: base_y },
                radiusX: 1.4,
                radiusY: 1.4,
            },
            brush,
        );
        let radii = [4.6f32, 8.2, 11.8];
        let ang = 0.78f32;
        for r in radii {
            let dx = r * ang.sin();
            let dy = r * ang.cos();
            self.draw_arc_stroke(
                cx - dx,
                base_y - dy,
                cx + dx,
                base_y - dy,
                r,
                brush,
                1.5,
            );
        }
    }

    unsafe fn draw_icon_bluetooth(&self, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
        if let Ok(geom) = self.d2d_factory.CreatePathGeometry() {
            if let Ok(sink) = geom.Open() {
                sink.BeginFigure(
                    D2D_POINT_2F { x: cx - 3.6, y: cy - 3.4 },
                    D2D1_FIGURE_BEGIN_HOLLOW,
                );
                sink.AddLine(D2D_POINT_2F { x: cx + 3.6, y: cy + 3.4 });
                sink.AddLine(D2D_POINT_2F { x: cx - 0.2, y: cy + 7.2 });
                sink.AddLine(D2D_POINT_2F { x: cx - 0.2, y: cy - 7.2 });
                sink.AddLine(D2D_POINT_2F { x: cx + 3.6, y: cy - 3.4 });
                sink.AddLine(D2D_POINT_2F { x: cx - 3.6, y: cy + 3.4 });
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                let _ = sink.Close();
                self.d2d_rt
                    .DrawGeometry(&geom, brush, 1.5, Some(&self.round_stroke));
            }
        }
    }

    unsafe fn draw_icon_mic(
        &self,
        cx: f32,
        cy: f32,
        muted: bool,
        brush: &ID2D1SolidColorBrush,
    ) {
        let cap = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: cx - 2.3,
                top: cy - 6.8,
                right: cx + 2.3,
                bottom: cy + 1.4,
            },
            radiusX: 2.3,
            radiusY: 2.3,
        };
        self.d2d_rt.FillRoundedRectangle(&cap, brush);
        // Cradle U-arc
        if let Ok(geom) = self.d2d_factory.CreatePathGeometry() {
            if let Ok(sink) = geom.Open() {
                sink.BeginFigure(
                    D2D_POINT_2F { x: cx - 4.8, y: cy - 0.8 },
                    D2D1_FIGURE_BEGIN_HOLLOW,
                );
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: D2D_POINT_2F { x: cx + 4.8, y: cy - 0.8 },
                    size: D2D_SIZE_F {
                        width: 4.8,
                        height: 4.8,
                    },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                let _ = sink.Close();
                self.d2d_rt
                    .DrawGeometry(&geom, brush, 1.4, Some(&self.round_stroke));
            }
        }
        self.d2d_rt.DrawLine(
            D2D_POINT_2F { x: cx, y: cy + 4.0 },
            D2D_POINT_2F { x: cx, y: cy + 6.8 },
            brush,
            1.4,
            Some(&self.round_stroke),
        );
        self.d2d_rt.DrawLine(
            D2D_POINT_2F { x: cx - 2.6, y: cy + 6.8 },
            D2D_POINT_2F { x: cx + 2.6, y: cy + 6.8 },
            brush,
            1.4,
            Some(&self.round_stroke),
        );
        if muted {
            self.d2d_rt.DrawLine(
                D2D_POINT_2F { x: cx - 6.0, y: cy + 6.0 },
                D2D_POINT_2F { x: cx + 6.0, y: cy - 6.0 },
                brush,
                1.6,
                Some(&self.round_stroke),
            );
        }
    }

    unsafe fn draw_icon_music_note(&self, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
        self.d2d_rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: cx - 4.5,
                    y: cy + 6.5,
                },
                radiusX: 4.0,
                radiusY: 3.1,
            },
            brush,
        );
        self.d2d_rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: cx + 6.0,
                    y: cy + 4.5,
                },
                radiusX: 4.0,
                radiusY: 3.1,
            },
            brush,
        );
        self.d2d_rt.DrawLine(
            D2D_POINT_2F { x: cx - 1.2, y: cy + 6.0 },
            D2D_POINT_2F { x: cx - 1.2, y: cy - 8.0 },
            brush,
            2.1,
            Some(&self.round_stroke),
        );
        self.d2d_rt.DrawLine(
            D2D_POINT_2F { x: cx + 9.3, y: cy + 4.0 },
            D2D_POINT_2F { x: cx + 9.3, y: cy - 10.0 },
            brush,
            2.1,
            Some(&self.round_stroke),
        );
        self.d2d_rt.DrawLine(
            D2D_POINT_2F { x: cx - 1.2, y: cy - 8.0 },
            D2D_POINT_2F { x: cx + 9.3, y: cy - 10.0 },
            brush,
            3.0,
            Some(&self.round_stroke),
        );
    }

    unsafe fn draw_icon_prev(&self, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
        let bar = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: cx - 8.5,
                top: cy - 5.5,
                right: cx - 6.7,
                bottom: cy + 5.5,
            },
            radiusX: 0.9,
            radiusY: 0.9,
        };
        self.d2d_rt.FillRoundedRectangle(&bar, brush);
        self.draw_triangle(cx - 6.0, cy, cx + 1.0, cy - 5.4, cx + 1.0, cy + 5.4, brush);
        self.draw_triangle(cx + 1.2, cy, cx + 8.2, cy - 5.4, cx + 8.2, cy + 5.4, brush);
    }

    unsafe fn draw_icon_next(&self, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
        self.draw_triangle(cx - 1.2, cy, cx - 8.2, cy - 5.4, cx - 8.2, cy + 5.4, brush);
        self.draw_triangle(cx + 6.0, cy, cx - 1.0, cy - 5.4, cx - 1.0, cy + 5.4, brush);
        let bar = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: cx + 6.7,
                top: cy - 5.5,
                right: cx + 8.5,
                bottom: cy + 5.5,
            },
            radiusX: 0.9,
            radiusY: 0.9,
        };
        self.d2d_rt.FillRoundedRectangle(&bar, brush);
    }

    unsafe fn draw_icon_play_pause(
        &self,
        cx: f32,
        cy: f32,
        playing: bool,
        brush: &ID2D1SolidColorBrush,
    ) {
        if playing {
            let b1 = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cx - 4.8,
                    top: cy - 5.8,
                    right: cx - 1.6,
                    bottom: cy + 5.8,
                },
                radiusX: 1.2,
                radiusY: 1.2,
            };
            let b2 = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cx + 1.6,
                    top: cy - 5.8,
                    right: cx + 4.8,
                    bottom: cy + 5.8,
                },
                radiusX: 1.2,
                radiusY: 1.2,
            };
            self.d2d_rt.FillRoundedRectangle(&b1, brush);
            self.d2d_rt.FillRoundedRectangle(&b2, brush);
        } else {
            self.draw_triangle(cx + 6.2, cy, cx - 4.2, cy - 6.2, cx - 4.2, cy + 6.2, brush);
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_triangle(
        &self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        brush: &ID2D1SolidColorBrush,
    ) {
        if let Ok(geom) = self.d2d_factory.CreatePathGeometry() {
            if let Ok(sink) = geom.Open() {
                sink.BeginFigure(D2D_POINT_2F { x: x0, y: y0 }, D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLine(D2D_POINT_2F { x: x1, y: y1 });
                sink.AddLine(D2D_POINT_2F { x: x2, y: y2 });
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                let _ = sink.Close();
                self.d2d_rt.FillGeometry(&geom, brush, None);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_arc_stroke(
        &self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        brush: &ID2D1SolidColorBrush,
        width: f32,
    ) {
        if let Ok(geom) = self.d2d_factory.CreatePathGeometry() {
            if let Ok(sink) = geom.Open() {
                sink.BeginFigure(D2D_POINT_2F { x: x0, y: y0 }, D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: D2D_POINT_2F { x: x1, y: y1 },
                    size: D2D_SIZE_F {
                        width: radius,
                        height: radius,
                    },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                let _ = sink.Close();
                self.d2d_rt
                    .DrawGeometry(&geom, brush, width, Some(&self.round_stroke));
            }
        }
    }

    /// Captures the current swapchain backbuffer (composited on a dark backdrop for clarity) to PNG.
    pub fn save_backbuffer_png(&self, path: &std::path::Path) -> windows::core::Result<()> {
        unsafe {
            let backbuffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            backbuffer.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            desc.MiscFlags = 0;

            let mut staging: Option<ID3D11Texture2D> = None;
            self.d3d_device
                .CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.unwrap();

            let src_res: ID3D11Resource = backbuffer.cast()?;
            let dst_res: ID3D11Resource = staging.cast()?;
            self.d3d_ctx.CopyResource(&dst_res, &src_res);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.d3d_ctx
                .Map(&dst_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;

            let w = desc.Width;
            let h = desc.Height;
            let row_pitch = mapped.RowPitch as usize;
            let src_slice = std::slice::from_raw_parts(
                mapped.pData as *const u8,
                row_pitch * (h as usize),
            );

            let [bg_b_u8, bg_g_u8, bg_r_u8] = self.synthetic_bg_bgr.unwrap_or([42, 30, 26]);
            let bg_r = bg_r_u8 as f32;
            let bg_g = bg_g_u8 as f32;
            let bg_b = bg_b_u8 as f32;
            let mut flat = vec![0u8; (w as usize) * (h as usize) * 4];
            for y in 0..h as usize {
                let srow = &src_slice[y * row_pitch..y * row_pitch + (w as usize) * 4];
                let drow = &mut flat[y * (w as usize) * 4..(y + 1) * (w as usize) * 4];
                for x in 0..w as usize {
                    let b = srow[x * 4] as f32;
                    let g = srow[x * 4 + 1] as f32;
                    let r = srow[x * 4 + 2] as f32;
                    let a = srow[x * 4 + 3] as f32 / 255.0;
                    drow[x * 4] = (b + bg_b * (1.0 - a)).clamp(0.0, 255.0) as u8;
                    drow[x * 4 + 1] = (g + bg_g * (1.0 - a)).clamp(0.0, 255.0) as u8;
                    drow[x * 4 + 2] = (r + bg_r * (1.0 - a)).clamp(0.0, 255.0) as u8;
                    drow[x * 4 + 3] = 255;
                }
            }
            self.d3d_ctx.Unmap(&dst_res, 0);

            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = wic.CreateStream()?;
            let wide_path: Vec<u16> = path
                .as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            stream.InitializeFromFilename(
                windows::core::PCWSTR(wide_path.as_ptr()),
                GENERIC_WRITE.0,
            )?;
            let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.unwrap();
            frame.Initialize(None)?;
            frame.SetSize(w, h)?;
            let mut fmt = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut fmt)?;
            frame.WritePixels(h, w * 4, &flat)?;
            frame.Commit()?;
            encoder.Commit()?;
        }
        Ok(())
    }
}

#[inline]
const fn d2d_rr(r: RectF, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: r.x,
            top: r.y,
            right: r.x + r.w,
            bottom: r.y + r.h,
        },
        radiusX: radius,
        radiusY: radius,
    }
}

#[inline]
fn clamp_luma_min(rgb: [f32; 3], min_luma: f32) -> D2D1_COLOR_F {
    let r = rgb[0].clamp(0.0, 1.0);
    let g = rgb[1].clamp(0.0, 1.0);
    let b = rgb[2].clamp(0.0, 1.0);
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let [or, og, ob] = if luma < min_luma {
        let t = ((min_luma - luma) / (1.0 - luma).max(1e-4)).clamp(0.0, 1.0);
        [r + (1.0 - r) * t, g + (1.0 - g) * t, b + (1.0 - b) * t]
    } else {
        [r, g, b]
    };
    D2D1_COLOR_F {
        r: or,
        g: og,
        b: ob,
        a: 1.0,
    }
}

#[inline]
fn format_mm_ss(buf: &mut String, secs: f64) {
    buf.clear();
    let total = secs.max(0.0).floor() as u64;
    let _ = write!(buf, "{}:{:02}", total / 60, total % 60);
}

unsafe fn set_ellipsis_trimming(dwrite_factory: &IDWriteFactory, fmt: &IDWriteTextFormat) {
    if let Ok(ellipsis) = dwrite_factory.CreateEllipsisTrimmingSign(fmt) {
        let trim = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        let _ = fmt.SetTrimming(&trim, &ellipsis);
    }
}

#[inline]
unsafe fn draw_formatted_text_free(
    d2d_rt: &ID2D1RenderTarget,
    scratch: &mut FrameScratch,
    r: RectF,
    text: &str,
    fmt: &IDWriteTextFormat,
    fg_brush: &ID2D1SolidColorBrush,
    shadow_brush: &ID2D1SolidColorBrush,
) {
    scratch.utf16_buf.clear();
    scratch.utf16_buf.extend(text.encode_utf16());
    let d2d_rect = D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.x + r.w,
        bottom: r.y + r.h,
    };
    draw_text_with_contrast_shadow(
        d2d_rt,
        &scratch.utf16_buf,
        fmt,
        &d2d_rect,
        fg_brush,
        shadow_brush,
    );
}

#[inline]
unsafe fn draw_mono_rect_aligned_free(
    d2d_rt: &ID2D1RenderTarget,
    scratch: &mut FrameScratch,
    rect: D2D_RECT_F,
    fmt: &IDWriteTextFormat,
    fg_brush: &ID2D1SolidColorBrush,
    shadow_brush: &ID2D1SolidColorBrush,
) {
    scratch.utf16_buf.clear();
    scratch
        .utf16_buf
        .extend(scratch.ascii_buf.encode_utf16());
    draw_text_with_contrast_shadow(
        d2d_rt,
        &scratch.utf16_buf,
        fmt,
        &rect,
        fg_brush,
        shadow_brush,
    );
}

#[inline]
unsafe fn draw_text_with_contrast_shadow(
    d2d_rt: &ID2D1RenderTarget,
    utf16: &[u16],
    fmt: &IDWriteTextFormat,
    rect: &D2D_RECT_F,
    fg_brush: &ID2D1SolidColorBrush,
    shadow_brush: &ID2D1SolidColorBrush,
) {
    let shadow_rect = D2D_RECT_F {
        left: rect.left,
        top: rect.top + 1.0,
        right: rect.right,
        bottom: rect.bottom + 1.0,
    };
    d2d_rt.DrawText(
        utf16,
        fmt,
        &shadow_rect,
        shadow_brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
    d2d_rt.DrawText(
        utf16,
        fmt,
        rect,
        fg_brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
}

const IDENTITY_MATRIX: Matrix3x2 = Matrix3x2 {
    M11: 1.0,
    M12: 0.0,
    M21: 0.0,
    M22: 1.0,
    M31: 0.0,
    M32: 0.0,
};

#[inline]
fn scale_around_pivot(sx: f32, sy: f32, px: f32, py: f32) -> Matrix3x2 {
    Matrix3x2 {
        M11: sx,
        M12: 0.0,
        M21: 0.0,
        M22: sy,
        M31: px * (1.0 - sx),
        M32: py * (1.0 - sy),
    }
}

#[inline]
fn format_pill_telemetry_peek(buf: &mut String, vm: &RenderViewModel) {
    buf.clear();
    if let Some(cpu) = vm.gamestrip.cpu_pct {
        let _ = write!(buf, "CPU {:>2.0}%", cpu.round());
    } else {
        let _ = write!(buf, "CPU --%");
    }
    let _ = write!(buf, " \u{00B7} RAM {:>2.0}%", vm.gamestrip.ram_pct.round());
    if let Some(gpu) = vm.gamestrip.gpu_pct {
        let _ = write!(buf, " \u{00B7} GPU {:>2.0}%", gpu.round());
    }
}

#[inline]
fn format_game_strip_text(buf: &mut String, vm: &RenderViewModel) {
    buf.clear();
    if let Some(cpu) = vm.gamestrip.cpu_pct {
        let _ = write!(buf, "CPU {:>2.0}%", cpu.round());
    } else {
        let _ = write!(buf, "CPU --%");
    }
    if let Some(gpu) = vm.gamestrip.gpu_pct {
        let _ = write!(buf, " | GPU {:>2.0}%", gpu.round());
    } else {
        let _ = write!(buf, " | GPU N/A");
    }
    let _ = write!(buf, " | RAM {:>2.0}%", vm.gamestrip.ram_pct.round());
    match (vm.gamestrip.cpu_temp_c, vm.gamestrip.gpu_temp_c) {
        (Some(ct), Some(gt)) => {
            let _ = write!(buf, " | CPU {:.0}\u{00B0}C \u{00B7} GPU {:.0}\u{00B0}C", ct.round(), gt.round());
        }
        (Some(ct), None) => {
            let _ = write!(buf, " | CPU {:.0}\u{00B0}C", ct.round());
        }
        (None, Some(gt)) => {
            let _ = write!(buf, " | GPU {:.0}\u{00B0}C", gt.round());
        }
        (None, None) => {}
    }
}

#[inline]
fn fixed_expanded_layout(base: &IslandLayout, target_w: f32, target_h: f32, y_off: f32) -> IslandLayout {
    let x = (base.host_w - target_w) * 0.5;
    let mut tab_rects = [RectF::new(0.0, 0.0, 0.0, 0.0); 6];
    let tab_bar_y = y_off + 12.0;
    let tab_bar_h = 28.0;
    let pad_x = 16.0;
    let inner_w = (target_w - pad_x * 2.0).max(60.0);
    let gap = 4.0;
    let tab_w = (inner_w - gap * 5.0) / 6.0;
    for (i, slot) in tab_rects.iter_mut().enumerate() {
        let tx = x + pad_x + (i as f32) * (tab_w + gap);
        *slot = RectF::new(tx, tab_bar_y, tab_w, tab_bar_h);
    }
    let content_rect = RectF::new(
        x + 16.0,
        y_off + 48.0,
        (target_w - 32.0).max(40.0),
        (target_h - 62.0).max(20.0),
    );
    IslandLayout {
        host_w: base.host_w,
        host_h: base.host_h,
        island_rect: RectF::new(x, y_off, target_w, target_h),
        corner_radius: base.corner_radius,
        notch_mode: base.notch_mode,
        expand_t: base.expand_t,
        tab_rects,
        content_rect,
        stat_card_rects: IslandLayout::compute_stat_card_rects(content_rect),
    }
}

const D2D1_BITMAP_OPTIONS_NONE_SAFE: windows::Win32::Graphics::Direct2D::D2D1_BITMAP_OPTIONS =
    windows::Win32::Graphics::Direct2D::D2D1_BITMAP_OPTIONS(0);

unsafe fn create_ambient_brush(
    d2d_rt: &ID2D1RenderTarget,
    rgb: [u8; 3],
) -> windows::core::Result<ID2D1RadialGradientBrush> {
    let stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: rgba(rgb[0], rgb[1], rgb[2], 0.34),
        },
        D2D1_GRADIENT_STOP {
            position: 0.55,
            color: rgba(rgb[0], rgb[1], rgb[2], 0.12),
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: rgba(rgb[0], rgb[1], rgb[2], 0.0),
        },
    ];
    let stop_coll =
        d2d_rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
    d2d_rt.CreateRadialGradientBrush(
        &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: D2D_POINT_2F { x: 270.0, y: 40.0 },
            gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 },
            radiusX: 180.0,
            radiusY: 90.0,
        },
        None,
        &stop_coll,
    )
}

unsafe fn create_target_rtv(
    d3d_device: &ID3D11Device,
    swap_chain: &IDXGISwapChain1,
) -> windows::core::Result<ID3D11RenderTargetView> {
    let tex: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
    let mut rtv = None;
    d3d_device.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
    Ok(rtv.unwrap())
}

unsafe fn create_target_bitmap(
    d2d_ctx: &ID2D1DeviceContext,
    swap_chain: &IDXGISwapChain1,
    dpi: f32,
) -> windows::core::Result<ID2D1Bitmap1> {
    let surface: IDXGISurface = swap_chain.GetBuffer(0)?;
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: dpi,
        dpiY: dpi,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        ..Default::default()
    };
    d2d_ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props))
}

unsafe fn create_offscreen_bitmap(
    d2d_ctx: &ID2D1DeviceContext,
    width_px: u32,
    height_px: u32,
    dpi: f32,
) -> windows::core::Result<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: dpi,
        dpiY: dpi,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
        ..Default::default()
    };
    d2d_ctx.CreateBitmap(
        D2D_SIZE_U {
            width: width_px.max(1),
            height: height_px.max(1),
        },
        None,
        0,
        &props,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_around_pivot_keeps_pivot_fixed() {
        let m = scale_around_pivot(0.5, 0.25, 320.0, 10.0);
        let x = 320.0 * m.M11 + m.M31;
        let y = 10.0 * m.M22 + m.M32;
        assert!((x - 320.0).abs() < 1e-5);
        assert!((y - 10.0).abs() < 1e-5);
    }

    #[test]
    fn fixed_expanded_layout_keeps_constant_content_size() {
        let base = IslandLayout {
            host_w: 640.0,
            host_h: 380.0,
            island_rect: RectF::new(150.0, 10.0, 340.0, 120.0),
            corner_radius: 20.0,
            notch_mode: false,
            expand_t: 0.5,
            tab_rects: [RectF::new(0.0, 0.0, 0.0, 0.0); 6],
            content_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
            stat_card_rects: [RectF::new(0.0, 0.0, 0.0, 0.0); 4],
        };
        let fixed = fixed_expanded_layout(&base, StateMachine::EXPANDED_W, StateMachine::EXPANDED_H, 10.0);
        assert_eq!(fixed.island_rect.w, StateMachine::EXPANDED_W);
        assert_eq!(fixed.island_rect.h, StateMachine::EXPANDED_H);
        assert_eq!(fixed.content_rect.w, StateMachine::EXPANDED_W - 32.0);
        assert_eq!(fixed.content_rect.h, StateMachine::EXPANDED_H - 62.0);
    }

    #[test]
    fn pill_telemetry_and_game_strip_formatting_zero_alloc_and_omits_none_fields() {
        let mut vm = RenderViewModel::default();
        vm.gamestrip.cpu_pct = Some(14.0);
        vm.gamestrip.ram_pct = 48.0;
        vm.gamestrip.gpu_pct = None;
        vm.gamestrip.cpu_temp_c = None;
        vm.gamestrip.gpu_temp_c = None;

        let mut buf = String::with_capacity(128);
        let cap = buf.capacity();
        format_pill_telemetry_peek(&mut buf, &vm);
        assert_eq!(buf, "CPU 14% · RAM 48%");
        assert!(!buf.contains("GPU"));

        format_game_strip_text(&mut buf, &vm);
        assert_eq!(buf, "CPU 14% | GPU N/A | RAM 48%");
        assert!(!buf.contains("TEMP"));

        vm.gamestrip.gpu_pct = Some(22.0);
        vm.gamestrip.gpu_temp_c = Some(58.0);
        format_pill_telemetry_peek(&mut buf, &vm);
        assert_eq!(buf, "CPU 14% · RAM 48% · GPU 22%");

        format_game_strip_text(&mut buf, &vm);
        assert_eq!(buf, "CPU 14% | GPU 22% | RAM 48% | GPU 58°C");
        assert_eq!(buf.capacity(), cap);
    }

    #[test]
    fn frame_scratch_reuses_buffer_capacity_without_realloc() {
        let mut s = FrameScratch::new();
        let cap_u16 = s.utf16_buf.capacity();
        let cap_asc = s.ascii_buf.capacity();
        let _ = s.utf16("120 us | 120 Hz | CPU 0.12% | RAM 18.4 MB");
        s.ascii_buf.clear();
        let _ = write!(s.ascii_buf, "Timer 05:00");
        assert_eq!(s.utf16_buf.capacity(), cap_u16);
        assert_eq!(s.ascii_buf.capacity(), cap_asc);
    }

    #[test]
    fn palette_for_adapts_scrim_and_shadow_alpha_with_luma() {
        let dark = palette_for(ThemeVariant::LiquidGlass, true, 0.05);
        let white = palette_for(ThemeVariant::LiquidGlass, true, 1.0);
        assert!((0.24..=0.30).contains(&dark.bg.a));
        assert!((0.58..=0.66).contains(&white.bg.a));
        assert!(white.text_shadow.a > dark.text_shadow.a);
        assert!(white.card_inner.a > dark.card_inner.a);
        assert!((dark.accent_fill.a - 0.26).abs() < 1e-4);
        assert!(dark.on_accent.r > 0.9 && dark.on_accent.g > 0.9 && dark.on_accent.b > 0.9);
    }

    #[test]
    fn clamp_luma_min_lifts_dark_accents_above_threshold() {
        let lifted = clamp_luma_min([0.05, 0.10, 0.20], 0.60);
        let luma = 0.2126 * lifted.r + 0.7152 * lifted.g + 0.0722 * lifted.b;
        assert!(luma >= 0.599);

        let bright = clamp_luma_min([0.9, 0.85, 0.7], 0.60);
        assert!((bright.r - 0.9).abs() < 1e-5);
    }

    #[test]
    fn format_mm_ss_formats_tabular_timestamps_without_realloc() {
        let mut buf = String::with_capacity(32);
        let cap = buf.capacity();
        format_mm_ss(&mut buf, 84.9);
        assert_eq!(buf, "1:24");
        format_mm_ss(&mut buf, 222.0);
        assert_eq!(buf, "3:42");
        assert_eq!(buf.capacity(), cap);
    }
}
