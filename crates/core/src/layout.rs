use crate::config::AppearanceMode;
use crate::spring::IslandSprings;
use crate::state::{StateMachine, TabId};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    #[inline]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitAction {
    SelectTab(TabId),
    TogglePlayPause,
    NextTrack,
    PrevTrack,
    VolumeDelta(i8),
    VolumeSlider,
    ToggleRenderMute,
    ToggleMicMute,
    BrightnessDelta(i8),
    BrightnessSlider,
    ToggleWifi,
    ToggleBluetooth,
    ClipboardItem(usize),
    ClipboardPin(usize),
    ClipboardClear,
    ClearFileShelf,
    StartTimerPreset(u32),
    ClearTimers,
    ToggleClockFormat,
    RefreshWidgets,
    ToggleMode,
    CycleTheme,
    ToggleAutoHide,
    ToggleStartWithWindows,
    TogglePerfOverlay,
    ToggleGameStrip,
    TogglePillTelemetry,
    ToggleEffect(u8),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitRect {
    pub rect: RectF,
    pub action: HitAction,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IslandLayout {
    pub host_w: f32,
    pub host_h: f32,
    pub island_rect: RectF,
    pub corner_radius: f32,
    pub notch_mode: bool,
    pub expand_t: f32,
    pub tab_rects: [RectF; 6],
    pub content_rect: RectF,
    pub stat_card_rects: [RectF; 4],
}

/// Pre-allocated per-frame layout scratch buffer. Reused across frames with zero heap churn.
#[derive(Debug, Clone)]
pub struct LayoutScratch {
    pub hits: Vec<HitRect>,
}

impl Default for LayoutScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl LayoutScratch {
    pub fn new() -> Self {
        Self {
            hits: Vec::with_capacity(64),
        }
    }

    pub fn clear(&mut self) {
        self.hits.clear();
    }

    pub fn push_hit(&mut self, rect: RectF, action: HitAction) {
        self.hits.push(HitRect { rect, action });
    }

    /// Returns the topmost matching hit rectangle and action for `(px, py)`.
    pub fn hit_test_with_rect(&self, px: f32, py: f32) -> Option<(RectF, HitAction)> {
        for h in self.hits.iter().rev() {
            if h.rect.contains(px, py) {
                return Some((h.rect, h.action));
            }
        }
        None
    }

    pub fn hit_test(&self, px: f32, py: f32) -> Option<HitAction> {
        self.hit_test_with_rect(px, py).map(|(_, action)| action)
    }
}

/// Maps horizontal pointer coordinate `px` inside `rect` to a clamped `[0.0, 1.0]` slider ratio.
#[inline]
pub fn slider_ratio_for_x(rect: RectF, px: f32) -> f32 {
    ((px - rect.x) / rect.w.max(1.0)).clamp(0.0, 1.0)
}

impl IslandLayout {
    pub const HOST_W: f32 = 640.0;
    pub const HOST_H: f32 = 380.0;

    /// Returns `true` if `(px, py)` (in host-canvas DIPs) lies inside the current animated pill or notch shape.
    #[inline]
    pub fn pill_contains(&self, px: f32, py: f32) -> bool {
        let ear = notch_ear_radius_dip(self.expand_t, self.island_rect.h);
        pill_hit_test(
            px,
            py,
            self.island_rect,
            self.corner_radius,
            self.notch_mode,
            ear,
        )
    }

    pub fn compute(sm: &StateMachine, mode: AppearanceMode, scratch: &mut LayoutScratch) -> Self {
        scratch.clear();
        let (w, h, r, y_off) = sm.springs.effective_bounds();
        let x = (Self::HOST_W - w) * 0.5;
        let island_rect = RectF::new(x, y_off, w, h);
        let expand_t = sm.springs.expand_t.value.clamp(0.0, 1.0);

        let mut tab_rects = [RectF::new(0.0, 0.0, 0.0, 0.0); 6];
        let tab_bar_y = y_off + 12.0;
        let tab_bar_h = 28.0;
        let pad_x = 16.0;
        let inner_w = (w - pad_x * 2.0).max(60.0);
        let gap = 4.0;
        let tab_w = (inner_w - gap * 5.0) / 6.0;

        if expand_t > 0.35 && h >= 40.0 && w >= pad_x * 2.0 + 60.0 {
            for (i, tab) in TabId::ALL.iter().enumerate() {
                let tx = x + pad_x + (i as f32) * (tab_w + gap);
                let rect = RectF::new(tx, tab_bar_y, tab_w, tab_bar_h);
                if island_rect.contains(rect.x, rect.y)
                    && island_rect.contains(rect.x + rect.w, rect.y + rect.h)
                {
                    tab_rects[i] = rect;
                    scratch.push_hit(rect, HitAction::SelectTab(*tab));
                }
            }
        }

        let content_rect = RectF::new(
            x + 16.0,
            y_off + 48.0,
            (w - 32.0).max(40.0),
            (h - 62.0).max(20.0),
        );
        let stat_card_rects = if expand_t > 0.35 && sm.active_tab == TabId::Widgets {
            Self::compute_stat_card_rects(content_rect)
        } else {
            [RectF::new(0.0, 0.0, 0.0, 0.0); 4]
        };

        Self {
            host_w: Self::HOST_W,
            host_h: Self::HOST_H,
            island_rect,
            corner_radius: r,
            notch_mode: mode == AppearanceMode::Notch,
            expand_t,
            tab_rects,
            content_rect,
            stat_card_rects,
        }
    }

    /// Computes the 2x2 Liquid Glass system stats sub-card rectangles inside `content_rect`.
    pub fn compute_stat_card_rects(content_rect: RectF) -> [RectF; 4] {
        let pad_x = 12.0;
        let pad_top = 4.0;
        let pad_bottom = 6.0;
        let gap_x = 10.0;
        let gap_y = 8.0;
        let card_w = ((content_rect.w - pad_x * 2.0 - gap_x) * 0.5).max(20.0);
        let card_h = ((content_rect.h - pad_top - pad_bottom - gap_y) * 0.5).max(20.0);
        let x0 = content_rect.x + pad_x;
        let x1 = x0 + card_w + gap_x;
        let y0 = content_rect.y + pad_top;
        let y1 = y0 + card_h + gap_y;
        [
            RectF::new(x0, y0, card_w, card_h),
            RectF::new(x1, y0, card_w, card_h),
            RectF::new(x0, y1, card_w, card_h),
            RectF::new(x1, y1, card_w, card_h),
        ]
    }
}

impl IslandSprings {
    #[inline]
    fn effective_bounds(&self) -> (f32, f32, f32, f32) {
        let scale = self.hover_scale.value;
        let w = (self.width.value * scale * self.squash_x.value).max(40.0);
        let h = (self.height.value * scale * self.squash_y.value).max(6.0);
        (w, h, self.radius.value, self.y_offset.value)
    }
}

/// Horizontal flare ratio of the MacBook-style concave notch ear relative to vertical ear height.
pub const NOTCH_EAR_WIDTH_SCALE: f32 = 1.15;

/// Concave top-ear fillet vertical radius (in DIPs) matching the notch geometry/shader.
#[inline]
pub fn notch_ear_radius_dip(expand_t: f32, height: f32) -> f32 {
    let t = expand_t.clamp(0.0, 1.0);
    (10.0 * (1.0 - 0.15 * t)).min(height * 0.45).max(0.0)
}

/// Concave top-ear horizontal flare width (in DIPs) matching `ear_w = ear * 1.15`.
#[inline]
pub fn notch_ear_width_dip(ear_radius_dip: f32) -> f32 {
    ear_radius_dip.max(0.0) * NOTCH_EAR_WIDTH_SCALE
}

/// Evaluates normalized horizontal coordinate `x in [0, 1]` along the inverted cubic Bezier
/// `P0=(0,0) -> P1=(0.55,0) -> P2=(1,0.45) -> P3=(1,1)` at normalized vertical depth `y_frac in [0, 1]`.
#[inline]
fn notch_ear_bezier_x_frac(y_frac: f32) -> f32 {
    if y_frac <= 0.0 {
        return 0.0;
    }
    if y_frac >= 1.0 {
        return 1.0;
    }
    // B_y(t) = 1.35 * t^2 - 0.35 * t^3 is strictly monotonic on [0, 1]; 4 Newton steps converge < 1e-6.
    let mut t = y_frac.sqrt();
    for _ in 0..4 {
        let t2 = t * t;
        let f = 1.35 * t2 - 0.35 * t2 * t - y_frac;
        let df = (2.7 * t - 1.05 * t2).max(1e-4);
        t = (t - f / df).clamp(0.0, 1.0);
    }
    let omt = 1.0 - t;
    3.0 * omt * omt * t * 0.55 + 3.0 * omt * t * t + t * t * t
}

/// Pure, zero-allocation rounded-rectangle hit test.
#[inline]
pub fn rounded_rect_contains_px(
    px: f32,
    py: f32,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
) -> bool {
    if right <= left || bottom <= top {
        return false;
    }
    if !(px >= left && px <= right && py >= top && py <= bottom) {
        return false;
    }
    let r = radius
        .max(0.0)
        .min((right - left) * 0.5)
        .min((bottom - top) * 0.5);
    if r <= 0.0 {
        return true;
    }
    let cx = if px < left + r {
        left + r
    } else if px > right - r {
        right - r
    } else {
        return true;
    };
    let cy = if py < top + r {
        top + r
    } else if py > bottom - r {
        bottom - r
    } else {
        return true;
    };
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy <= r * r
}

/// Pure, zero-allocation hit test matching either the floating rounded pill or flush top notch + concave ears.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn pill_hit_test_px(
    px: f32,
    py: f32,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
    notch_mode: bool,
    ear_radius: f32,
) -> bool {
    if !notch_mode {
        return rounded_rect_contains_px(px, py, left, top, right, bottom, radius);
    }
    if right <= left || bottom <= top || !(py >= top && py <= bottom) {
        return false;
    }
    let r = radius
        .max(0.0)
        .min((right - left) * 0.5)
        .min((bottom - top) * 0.5);

    if px >= left && px <= right {
        if r <= 0.0 || py <= bottom - r {
            return true;
        }
        let cx = if px < left + r {
            left + r
        } else if px > right - r {
            right - r
        } else {
            return true;
        };
        let cy = bottom - r;
        let dx = px - cx;
        let dy = py - cy;
        return dx * dx + dy * dy <= r * r;
    }

    let ear = ear_radius.max(0.0).min((bottom - top) * 0.45);
    let ear_w = notch_ear_width_dip(ear);
    if ear > 0.0 && py < top + ear {
        let y_frac = (py - top) / ear;
        if px >= left - ear_w && px < left {
            let x_curve = (left - ear_w) + ear_w * notch_ear_bezier_x_frac(y_frac);
            return px >= x_curve;
        }
        if px > right && px <= right + ear_w {
            let x_curve = (right + ear_w) - ear_w * notch_ear_bezier_x_frac(y_frac);
            return px <= x_curve;
        }
    }
    false
}

/// Convenience `RectF` wrapper around [`pill_hit_test_px`].
#[inline]
pub fn pill_hit_test(
    px: f32,
    py: f32,
    rect: RectF,
    corner_radius: f32,
    notch_mode: bool,
    ear_radius: f32,
) -> bool {
    pill_hit_test_px(
        px,
        py,
        rect.x,
        rect.y,
        rect.x + rect.w,
        rect.y + rect.h,
        corner_radius,
        notch_mode,
        ear_radius,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    #[test]
    fn host_canvas_fits_max_expanded_settings_and_shadow() {
        let mut cfg = AppConfig::default();
        let mut sm = StateMachine::new(&cfg);
        let mut cmds = Vec::new();
        sm.handle(
            crate::state::UiEvent::ForceExpand(TabId::Settings),
            &cfg,
            &mut cmds,
        );
        sm.springs.hover_scale.set_target(1.03);
        while sm.step(1.0 / 120.0, &cfg) {}
        let mut scratch = LayoutScratch::new();
        let lay = IslandLayout::compute(&sm, cfg.mode, &mut scratch);
        assert!(lay.island_rect.x >= 40.0);
        assert!(lay.island_rect.x + lay.island_rect.w <= IslandLayout::HOST_W - 40.0);
        assert!(lay.island_rect.y + lay.island_rect.h <= IslandLayout::HOST_H - 36.0);

        cfg.mode = AppearanceMode::Notch;
        sm.handle(crate::state::UiEvent::ConfigUpdated, &cfg, &mut cmds);
        while sm.step(1.0 / 120.0, &cfg) {}
        let lay_notch = IslandLayout::compute(&sm, cfg.mode, &mut scratch);
        let ear_w = notch_ear_width_dip(notch_ear_radius_dip(lay_notch.expand_t, lay_notch.island_rect.h));
        assert!(lay_notch.island_rect.x - ear_w >= 40.0);
        assert!(lay_notch.island_rect.x + lay_notch.island_rect.w + ear_w <= IslandLayout::HOST_W - 40.0);
    }

    #[test]
    fn rounded_rect_excludes_outside_corners_and_accepts_interior() {
        // 200x40 pill at (100, 10) with radius 20
        assert!(rounded_rect_contains_px(200.0, 30.0, 100.0, 10.0, 300.0, 50.0, 20.0));
        assert!(rounded_rect_contains_px(120.0, 30.0, 100.0, 10.0, 300.0, 50.0, 20.0));
        // Outer corner bounding box (101, 11) is outside circle of radius 20 centered at (120, 30)
        assert!(!rounded_rect_contains_px(101.0, 11.0, 100.0, 10.0, 300.0, 50.0, 20.0));
        // Just inside circle at (120 - 14, 30 - 14): 14^2 + 14^2 = 392 <= 400
        assert!(rounded_rect_contains_px(106.0, 16.0, 100.0, 10.0, 300.0, 50.0, 20.0));
        // Outside AABB
        assert!(!rounded_rect_contains_px(99.0, 30.0, 100.0, 10.0, 300.0, 50.0, 20.0));
        assert!(!rounded_rect_contains_px(200.0, 51.0, 100.0, 10.0, 300.0, 50.0, 20.0));
    }

    #[test]
    fn notch_hit_test_handles_flush_top_and_concave_ears() {
        let rect = RectF::new(200.0, 0.0, 240.0, 34.0);
        let ear = 10.0;
        let ear_w = notch_ear_width_dip(ear);
        // Top corners of main body are flush square at y=0..r
        assert!(pill_hit_test(201.0, 1.0, rect, 16.0, true, ear));
        assert!(pill_hit_test(439.0, 1.0, rect, 16.0, true, ear));
        // Bottom corner outside radius is excluded
        assert!(!pill_hit_test(201.0, 33.0, rect, 16.0, true, ear));
        // Inside concave top-left ear fillet near (199, 1), at top edge flare, and right under flare
        assert!(pill_hit_test(199.0, 1.0, rect, 16.0, true, ear));
        assert!(pill_hit_test(rect.x - ear_w + 0.5, 0.0, rect, 16.0, true, ear));
        assert!(!pill_hit_test(rect.x - ear_w + 0.5, 0.05, rect, 16.0, true, ear));
        assert!(pill_hit_test(rect.x - ear_w + 1.5, 0.05, rect, 16.0, true, ear));
        // Exterior points right under/beside the concave bezier curve strictly return false
        assert!(!pill_hit_test(191.0, 9.0, rect, 16.0, true, ear));
        assert!(!pill_hit_test(198.0, 5.0, rect, 16.0, true, ear));
        assert!(pill_hit_test(199.0, 5.0, rect, 16.0, true, ear));
        assert!(!pill_hit_test(192.0, 1.0, rect, 16.0, true, ear));
        assert!(!pill_hit_test(rect.x - ear_w - 0.5, 0.5, rect, 16.0, true, ear));
        // Inside concave top-right ear fillet and exterior right under/beside it
        assert!(pill_hit_test(441.0, 1.0, rect, 16.0, true, ear));
        assert!(!pill_hit_test(449.0, 9.0, rect, 16.0, true, ear));
        assert!(!pill_hit_test(442.0, 5.0, rect, 16.0, true, ear));
        assert!(pill_hit_test(441.0, 5.0, rect, 16.0, true, ear));
        assert!(!pill_hit_test(rect.x + rect.w + ear_w + 0.5, 0.5, rect, 16.0, true, ear));
        // Above monitor top edge
        assert!(!pill_hit_test(300.0, -0.5, rect, 16.0, true, ear));
    }

    #[test]
    fn dual_shape_modes_match_notch_and_floating_island_geometry() {
        let mut cfg = AppConfig::default();
        let mut scratch = LayoutScratch::new();
        let mut cmds = Vec::new();

        // Floating Island mode: 8-12 DIPs below top edge, full capsule radius when collapsed
        cfg.mode = AppearanceMode::FloatingIsland;
        let mut sm_island = StateMachine::new(&cfg);
        let lay_island_col = IslandLayout::compute(&sm_island, cfg.mode, &mut scratch);
        assert!(!lay_island_col.notch_mode);
        assert!((lay_island_col.island_rect.y - 10.0).abs() < 0.01);
        assert!((lay_island_col.corner_radius - lay_island_col.island_rect.h * 0.5).abs() < 0.01);
        // Top-left corner bounding box excluded on floating capsule
        assert!(!lay_island_col.pill_contains(
            lay_island_col.island_rect.x + 1.0,
            lay_island_col.island_rect.y + 1.0
        ));
        // Center is inside
        assert!(lay_island_col.pill_contains(
            lay_island_col.island_rect.x + lay_island_col.island_rect.w * 0.5,
            lay_island_col.island_rect.y + lay_island_col.island_rect.h * 0.5
        ));

        // Expanded Floating Island has rounded curvature on all 4 corners
        sm_island.handle(crate::state::UiEvent::ForceExpand(TabId::NowPlaying), &cfg, &mut cmds);
        while sm_island.step(1.0 / 120.0, &cfg) {}
        let lay_island_exp = IslandLayout::compute(&sm_island, cfg.mode, &mut scratch);
        assert!(!lay_island_exp.notch_mode);
        assert!((lay_island_exp.island_rect.y - 10.0).abs() < 0.01);
        assert!(!lay_island_exp.pill_contains(
            lay_island_exp.island_rect.x + 1.5,
            lay_island_exp.island_rect.y + 1.5
        ));
        assert!(!lay_island_exp.pill_contains(
            lay_island_exp.island_rect.x + 1.5,
            lay_island_exp.island_rect.y + lay_island_exp.island_rect.h - 1.5
        ));

        // Attached Notch mode: flush y=0 at top monitor edge, notch_mode=true, concave ears
        cfg.mode = AppearanceMode::Notch;
        let mut sm_notch = StateMachine::new(&cfg);
        let lay_notch_col = IslandLayout::compute(&sm_notch, cfg.mode, &mut scratch);
        assert!(lay_notch_col.notch_mode);
        assert!(lay_notch_col.island_rect.y.abs() < 0.01);
        // Flush top corners inside main body + concave ear hit-test
        assert!(lay_notch_col.pill_contains(
            lay_notch_col.island_rect.x + 1.0,
            0.5
        ));
        assert!(lay_notch_col.pill_contains(
            lay_notch_col.island_rect.x - 1.5,
            0.5
        ));
        // Expanded Notch stays flush at y=0
        sm_notch.handle(crate::state::UiEvent::ForceExpand(TabId::NowPlaying), &cfg, &mut cmds);
        while sm_notch.step(1.0 / 120.0, &cfg) {}
        let lay_notch_exp = IslandLayout::compute(&sm_notch, cfg.mode, &mut scratch);
        assert!(lay_notch_exp.notch_mode);
        assert!(lay_notch_exp.island_rect.y.abs() < 0.01);
    }

    #[test]
    fn layout_populates_tabs_when_expanded() {
        let cfg = AppConfig::default();
        let mut sm = StateMachine::new(&cfg);
        let mut cmds = Vec::new();
        sm.handle(crate::state::UiEvent::ForceExpand(TabId::Controls), &cfg, &mut cmds);
        while sm.step(1.0 / 120.0, &cfg) {}
        let mut scratch = LayoutScratch::new();
        let lay = IslandLayout::compute(&sm, cfg.mode, &mut scratch);
        assert!(lay.expand_t > 0.99);
        assert_eq!(scratch.hits.len(), 6);
        let center_tab1 = lay.tab_rects[1];
        assert_eq!(
            scratch.hit_test(center_tab1.x + 5.0, center_tab1.y + 5.0),
            Some(HitAction::SelectTab(TabId::Controls))
        );
        assert_eq!(lay.stat_card_rects[0].w, 0.0);
    }

    #[test]
    fn layout_populates_stat_cards_when_expanded_on_widgets() {
        let cfg = AppConfig::default();
        let mut sm = StateMachine::new(&cfg);
        let mut cmds = Vec::new();
        sm.handle(crate::state::UiEvent::ForceExpand(TabId::Widgets), &cfg, &mut cmds);
        while sm.step(1.0 / 120.0, &cfg) {}
        let mut scratch = LayoutScratch::new();
        let lay = IslandLayout::compute(&sm, cfg.mode, &mut scratch);
        for rect in &lay.stat_card_rects {
            assert!(rect.w > 150.0);
            assert!(rect.h > 60.0);
            assert!(rect.x >= lay.content_rect.x);
            assert!(rect.x + rect.w <= lay.content_rect.x + lay.content_rect.w);
            assert!(rect.y >= lay.content_rect.y);
            assert!(rect.y + rect.h <= lay.content_rect.y + lay.content_rect.h);
        }
        assert!(lay.stat_card_rects[0].x + lay.stat_card_rects[0].w < lay.stat_card_rects[1].x);
        assert!(lay.stat_card_rects[0].y + lay.stat_card_rects[0].h < lay.stat_card_rects[2].y);
    }

    #[test]
    fn slider_ratio_maps_and_clamps_to_unit_range() {
        let slider = RectF::new(100.0, 50.0, 200.0, 24.0);
        assert_eq!(slider_ratio_for_x(slider, 100.0), 0.0);
        assert!((slider_ratio_for_x(slider, 150.0) - 0.25).abs() < 1e-6);
        assert!((slider_ratio_for_x(slider, 200.0) - 0.5).abs() < 1e-6);
        assert!((slider_ratio_for_x(slider, 250.0) - 0.75).abs() < 1e-6);
        assert_eq!(slider_ratio_for_x(slider, 300.0), 1.0);

        // Horizontal drag scrubbing outside the track bounds clamps cleanly.
        assert_eq!(slider_ratio_for_x(slider, 40.0), 0.0);
        assert_eq!(slider_ratio_for_x(slider, 420.0), 1.0);

        // Degenerate zero-width rect stays safe and bounded.
        let tiny = RectF::new(10.0, 10.0, 0.0, 24.0);
        assert_eq!(slider_ratio_for_x(tiny, 10.0), 0.0);
        assert_eq!(slider_ratio_for_x(tiny, 12.0), 1.0);
    }

    #[test]
    fn hit_test_with_rect_returns_topmost_slider_rect_and_action() {
        let mut scratch = LayoutScratch::new();
        let vol_rect = RectF::new(20.0, 60.0, 180.0, 24.0);
        let br_rect = RectF::new(220.0, 60.0, 180.0, 24.0);
        scratch.push_hit(vol_rect, HitAction::VolumeSlider);
        scratch.push_hit(br_rect, HitAction::BrightnessSlider);

        assert_eq!(
            scratch.hit_test_with_rect(110.0, 72.0),
            Some((vol_rect, HitAction::VolumeSlider))
        );
        assert_eq!(
            scratch.hit_test_with_rect(310.0, 72.0),
            Some((br_rect, HitAction::BrightnessSlider))
        );
        assert_eq!(scratch.hit_test_with_rect(210.0, 72.0), None);
    }

    #[test]
    fn settled_collapsed_pill_excludes_five_px_below_and_clears_expanded_hits() {
        let mut scratch = LayoutScratch::new();
        let mut cmds = Vec::new();

        for mode in [AppearanceMode::FloatingIsland, AppearanceMode::Notch] {
            let cfg = AppConfig {
                mode,
                ..AppConfig::default()
            };
            let mut sm = StateMachine::new(&cfg);

            // Expand fully first so expanded hits and bounds are populated.
            sm.handle(crate::state::UiEvent::ForceExpand(TabId::Widgets), &cfg, &mut cmds);
            while sm.step(1.0 / 120.0, &cfg) {}
            let exp_lay = IslandLayout::compute(&sm, cfg.mode, &mut scratch);
            assert!(exp_lay.expand_t > 0.99);
            assert!(!scratch.hits.is_empty());
            for hit in &scratch.hits {
                assert!(exp_lay.island_rect.contains(hit.rect.x, hit.rect.y));
                assert!(exp_lay
                    .island_rect
                    .contains(hit.rect.x + hit.rect.w, hit.rect.y + hit.rect.h));
            }

            // Collapse via PointerLeft and step every frame down to exact collapsed settle.
            sm.handle(crate::state::UiEvent::PointerLeft, &cfg, &mut cmds);
            while sm.step(1.0 / 120.0, &cfg) {
                let step_lay = IslandLayout::compute(&sm, cfg.mode, &mut scratch);
                assert!(step_lay.island_rect.w >= 40.0);
                assert!(step_lay.island_rect.h >= 6.0);
            }

            let col_lay = IslandLayout::compute(&sm, cfg.mode, &mut scratch);
            let expected_y = if mode == AppearanceMode::Notch { 0.0 } else { 10.0 };
            assert!((col_lay.island_rect.w - StateMachine::COLLAPSED_W).abs() < 1e-4);
            assert!((col_lay.island_rect.h - StateMachine::COLLAPSED_H).abs() < 1e-4);
            assert!((col_lay.island_rect.y - expected_y).abs() < 1e-4);
            assert!(col_lay.expand_t.abs() < 1e-4);
            assert!(scratch.hits.is_empty());

            // 5px below the collapsed pill must be strictly outside both pill_contains and hit_test.
            let below_y = col_lay.island_rect.y + col_lay.island_rect.h + 5.0;
            let cx = col_lay.island_rect.x + col_lay.island_rect.w * 0.5;
            for px in [
                col_lay.island_rect.x + 12.0,
                cx,
                col_lay.island_rect.x + col_lay.island_rect.w - 12.0,
            ] {
                assert!(!col_lay.pill_contains(px, below_y));
                assert_eq!(scratch.hit_test(px, below_y), None);
            }

            // Canvas corners / ambient outer region must never be hit-test caught.
            for (ax, ay) in [
                (5.0, 5.0),
                (IslandLayout::HOST_W - 5.0, 5.0),
                (cx, IslandLayout::HOST_H - 5.0),
            ] {
                assert!(!col_lay.pill_contains(ax, ay));
                assert_eq!(scratch.hit_test(ax, ay), None);
            }
        }
    }
}
