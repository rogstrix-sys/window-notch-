use crate::config::{AppConfig, AppearanceMode, FullscreenStripMode, ThemeVariant};
use crate::particles::ParticlePool;
use crate::spring::IslandSprings;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TabId {
    NowPlaying = 0,
    Controls = 1,
    Clipboard = 2,
    FileShelf = 3,
    Widgets = 4,
    Settings = 5,
}

impl TabId {
    pub const ALL: [TabId; 6] = [
        TabId::NowPlaying,
        TabId::Controls,
        TabId::Clipboard,
        TabId::FileShelf,
        TabId::Widgets,
        TabId::Settings,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            TabId::NowPlaying => "Media",
            TabId::Controls => "Controls",
            TabId::Clipboard => "Clipboard",
            TabId::FileShelf => "Share",
            TabId::Widgets => "Widgets",
            TabId::Settings => "Settings",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IslandState {
    AutoHidden,
    Collapsed,
    Peek,
    Expanded(TabId),
    Dismissing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityBadge {
    None,
    Playing { title: String },
    Timer { remaining_secs: u64 },
    MicMuted,
    FileShareActive { count: usize },
}

#[derive(Debug, Clone, PartialEq)]
pub enum UiEvent {
    PointerEntered,
    PointerLeft,
    HoverDwellElapsed,
    AutoHideElapsed,
    SelectTab(TabId),
    ToggleExpand,
    ForceExpand(TabId),
    CollapseNow,
    PressDown,
    PressUp,
    ConfigUpdated,
    FullscreenChanged(bool),
    BatterySaverChanged(bool),
    TriggerConfetti,
    WakeFromEdge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCommand {
    StartHoverDwell(u32),
    CancelHoverDwell,
    ScheduleAutoHide(u32),
    CancelAutoHide,
    EnsureFeatureActive(TabId),
    BurstConfetti,
}

pub struct StateMachine {
    pub state: IslandState,
    pub active_tab: TabId,
    pub previous_tab: TabId,
    pub pointer_inside: bool,
    pub pressed: bool,
    pub fullscreen_active: bool,
    pub battery_saver: bool,
    pub springs: IslandSprings,
    pub particles: ParticlePool,
    pub activity: ActivityBadge,
    pub ambient_rgb: [f32; 3],
    pub anim_clock_secs: f32,
    pub target_backdrop_luma: f32,
    pub backdrop_luma: f32,
    pub hovered_stat_card: Option<usize>,
}

impl StateMachine {
    pub const COLLAPSED_W: f32 = 216.0;
    pub const COLLAPSED_TELEMETRY_W: f32 = 256.0;
    pub const COLLAPSED_H: f32 = 34.0;
    pub const PEEK_W: f32 = 290.0;
    pub const PEEK_H: f32 = 52.0;
    pub const EXPANDED_W: f32 = 468.0;
    pub const EXPANDED_H: f32 = 256.0;

    #[inline]
    pub fn collapsed_base_width(cfg: &AppConfig) -> f32 {
        if cfg.pill_telemetry_peek {
            Self::COLLAPSED_TELEMETRY_W
        } else {
            Self::COLLAPSED_W
        }
    }

    pub fn new(cfg: &AppConfig) -> Self {
        let y0 = match cfg.mode {
            AppearanceMode::Notch => 0.0,
            AppearanceMode::FloatingIsland => 10.0,
        };
        let r0 = match cfg.mode {
            AppearanceMode::Notch => 16.0,
            AppearanceMode::FloatingIsland => 17.0,
        };
        let w0 = Self::collapsed_base_width(cfg);
        Self {
            state: IslandState::Collapsed,
            active_tab: TabId::NowPlaying,
            previous_tab: TabId::NowPlaying,
            pointer_inside: false,
            pressed: false,
            fullscreen_active: false,
            battery_saver: false,
            springs: IslandSprings::new(w0, Self::COLLAPSED_H, r0, y0),
            particles: ParticlePool::new(),
            activity: ActivityBadge::None,
            ambient_rgb: [0.35, 0.65, 1.0],
            anim_clock_secs: 0.0,
            target_backdrop_luma: 0.15,
            backdrop_luma: 0.15,
            hovered_stat_card: None,
        }
    }

    pub fn set_backdrop_luma(&mut self, luma: f32) {
        self.target_backdrop_luma = if luma.is_finite() {
            luma.clamp(0.0, 1.0)
        } else {
            0.15
        };
    }

    pub fn is_visualizer_animating(&self, cfg: &AppConfig) -> bool {
        let visible_eq = match self.state {
            IslandState::AutoHidden => false,
            IslandState::Expanded(tab) => {
                tab == TabId::NowPlaying || self.springs.expand_t.value < 0.35
            }
            IslandState::Collapsed | IslandState::Peek | IslandState::Dismissing => true,
        };
        cfg.effects.audio_visualizer
            && matches!(self.activity, ActivityBadge::Playing { .. })
            && visible_eq
            && !self.should_pause_rendering(cfg)
            && !self.is_fullscreen_slim_strip(cfg)
            && !(self.battery_saver && cfg.effects.reduce_motion_on_battery_saver)
    }

    /// Returns `true` when live desktop backdrop polling is needed for glass sampling.
    pub fn needs_backdrop_polling(&self, cfg: &AppConfig) -> bool {
        let uses_live_glass = matches!(
            cfg.theme,
            ThemeVariant::LiquidGlass | ThemeVariant::FrostedGraphite | ThemeVariant::Light
        );
        uses_live_glass
            && !self.springs.is_active()
            && !matches!(self.state, IslandState::AutoHidden)
            && !self.should_pause_rendering(cfg)
    }

    pub fn should_pause_rendering(&self, cfg: &AppConfig) -> bool {
        self.fullscreen_active
            && cfg.pause_in_fullscreen
            && cfg.effective_fullscreen_strip_mode() == FullscreenStripMode::Hidden
    }

    pub fn is_fullscreen_slim_strip(&self, cfg: &AppConfig) -> bool {
        self.fullscreen_active
            && cfg.effective_fullscreen_strip_mode() == FullscreenStripMode::SlimStrip
    }

    pub fn handle(&mut self, event: UiEvent, cfg: &AppConfig, cmds: &mut Vec<UiCommand>) -> bool {
        cmds.clear();
        let reduce_motion =
            !cfg.effects.spring_morph || (self.battery_saver && cfg.effects.reduce_motion_on_battery_saver);

        match event {
            UiEvent::PointerEntered => {
                self.pointer_inside = true;
                cmds.push(UiCommand::CancelAutoHide);
                if cfg.effects.micro_interactions {
                    self.springs.hover_scale.set_target(1.03);
                }
                if matches!(self.state, IslandState::AutoHidden | IslandState::Collapsed | IslandState::Dismissing) {
                    self.state = IslandState::Peek;
                    self.apply_targets(cfg, true);
                    cmds.push(UiCommand::StartHoverDwell(cfg.hover_dwell_ms));
                } else if matches!(self.state, IslandState::Peek) {
                    cmds.push(UiCommand::StartHoverDwell(cfg.hover_dwell_ms));
                }
            }
            UiEvent::PointerLeft => {
                self.pointer_inside = false;
                self.pressed = false;
                self.hovered_stat_card = None;
                cmds.push(UiCommand::CancelHoverDwell);
                self.springs.hover_scale.set_target(1.0);
                self.springs.press_scale_reset();
                if matches!(self.state, IslandState::Peek | IslandState::Expanded(_)) {
                    self.state = IslandState::Dismissing;
                    self.apply_targets(cfg, false);
                    if cfg.auto_hide_when_idle {
                        cmds.push(UiCommand::ScheduleAutoHide(cfg.auto_hide_delay_ms));
                    }
                } else if matches!(self.state, IslandState::Collapsed | IslandState::Dismissing) {
                    self.apply_targets(cfg, false);
                }
            }
            UiEvent::HoverDwellElapsed => {
                if self.pointer_inside && matches!(self.state, IslandState::Peek | IslandState::Collapsed) {
                    self.state = IslandState::Expanded(self.active_tab);
                    self.apply_targets(cfg, true);
                    cmds.push(UiCommand::EnsureFeatureActive(self.active_tab));
                    if cfg.effects.micro_interactions && !reduce_motion {
                        self.springs.squash_x.add_impulse(0.65);
                        self.springs.squash_y.add_impulse(-0.55);
                    }
                }
            }
            UiEvent::AutoHideElapsed => {
                if !self.pointer_inside && cfg.auto_hide_when_idle {
                    self.state = IslandState::AutoHidden;
                    self.apply_targets(cfg, false);
                }
            }
            UiEvent::WakeFromEdge => {
                if matches!(self.state, IslandState::AutoHidden) {
                    self.state = IslandState::Collapsed;
                    self.apply_targets(cfg, true);
                }
            }
            UiEvent::SelectTab(tab) => {
                if self.active_tab != tab {
                    self.previous_tab = self.active_tab;
                    self.active_tab = tab;
                    self.hovered_stat_card = None;
                    if cfg.effects.tab_crossfade_blur && !reduce_motion {
                        self.springs.tab_fade.value = 0.0;
                        self.springs.tab_fade.set_target(1.0);
                        self.springs.blur_radius.value = 10.0;
                        self.springs.blur_radius.set_target(0.0);
                        self.springs.content_reveal.value = 0.0;
                        self.springs.content_reveal.set_target(1.0);
                    }
                }
                self.state = IslandState::Expanded(tab);
                self.apply_targets(cfg, true);
                cmds.push(UiCommand::EnsureFeatureActive(tab));
            }
            UiEvent::ToggleExpand => match self.state {
                IslandState::Expanded(_) => {
                    self.hovered_stat_card = None;
                    cmds.push(UiCommand::CancelHoverDwell);
                    if !self.pointer_inside {
                        self.pressed = false;
                        self.springs.hover_scale.set_target(1.0);
                        self.springs.press_scale_reset();
                    }
                    self.state = IslandState::Collapsed;
                    self.apply_targets(cfg, false);
                }
                _ => {
                    self.state = IslandState::Expanded(self.active_tab);
                    self.apply_targets(cfg, true);
                    cmds.push(UiCommand::EnsureFeatureActive(self.active_tab));
                }
            },
            UiEvent::ForceExpand(tab) => {
                self.previous_tab = self.active_tab;
                self.active_tab = tab;
                if tab != TabId::Widgets {
                    self.hovered_stat_card = None;
                }
                self.state = IslandState::Expanded(tab);
                self.apply_targets(cfg, true);
                cmds.push(UiCommand::EnsureFeatureActive(tab));
            }
            UiEvent::CollapseNow => {
                self.pointer_inside = false;
                self.pressed = false;
                self.hovered_stat_card = None;
                cmds.push(UiCommand::CancelHoverDwell);
                self.springs.hover_scale.set_target(1.0);
                self.springs.press_scale_reset();
                self.state = IslandState::Collapsed;
                self.apply_targets(cfg, false);
            }
            UiEvent::PressDown => {
                self.pressed = true;
                if cfg.effects.micro_interactions {
                    self.springs.hover_scale.set_target(0.975);
                }
            }
            UiEvent::PressUp => {
                self.pressed = false;
                if cfg.effects.micro_interactions {
                    self.springs.hover_scale.set_target(if self.pointer_inside { 1.03 } else { 1.0 });
                }
            }
            UiEvent::ConfigUpdated => {
                self.apply_targets(cfg, matches!(self.state, IslandState::Expanded(_)));
            }
            UiEvent::FullscreenChanged(fs) => {
                self.fullscreen_active = fs;
            }
            UiEvent::BatterySaverChanged(bs) => {
                self.battery_saver = bs;
            }
            UiEvent::TriggerConfetti => {
                if cfg.effects.confetti_burst && !(self.battery_saver && cfg.effects.reduce_motion_on_battery_saver) {
                    cmds.push(UiCommand::BurstConfetti);
                }
            }
        }

        if reduce_motion {
            self.springs.snap_all();
            if matches!(self.state, IslandState::Dismissing) {
                self.state = IslandState::Collapsed;
            }
        }
        true
    }

    pub fn step(&mut self, dt: f32, cfg: &AppConfig) -> bool {
        let mut active = self.springs.step_all(dt);
        active |= self.particles.step(dt);
        if !self.backdrop_luma.is_finite() || !self.target_backdrop_luma.is_finite() {
            self.target_backdrop_luma = if self.target_backdrop_luma.is_finite() {
                self.target_backdrop_luma.clamp(0.0, 1.0)
            } else {
                0.15
            };
            self.backdrop_luma = self.target_backdrop_luma;
        }
        let luma_diff = self.target_backdrop_luma - self.backdrop_luma;
        if luma_diff.abs() <= 0.004 {
            self.backdrop_luma = self.target_backdrop_luma;
        } else {
            let alpha = 1.0 - (-dt.clamp(0.0, 0.1) * 10.0).exp();
            self.backdrop_luma += luma_diff * alpha;
            if (self.target_backdrop_luma - self.backdrop_luma).abs() <= 0.004 {
                self.backdrop_luma = self.target_backdrop_luma;
            } else {
                active = true;
            }
        }
        if self.is_visualizer_animating(cfg) {
            self.anim_clock_secs = (self.anim_clock_secs + dt) % 60.0;
            active = true;
        }
        if !self.springs.is_active() && matches!(self.state, IslandState::Dismissing) {
            self.state = IslandState::Collapsed;
        }
        active
    }

    fn apply_targets(&mut self, cfg: &AppConfig, expanded_hint: bool) {
        let notch = cfg.mode == AppearanceMode::Notch;
        let base_y = if notch { 0.0 } else { 10.0 };

        match self.state {
            IslandState::AutoHidden => {
                self.springs.width.set_target(120.0);
                self.springs.height.set_target(6.0);
                self.springs.radius.set_target(3.0);
                self.springs.y_offset.set_target(0.0);
                self.springs.expand_t.set_target(0.0);
                self.springs.content_reveal.set_target(0.0);
            }
            IslandState::Collapsed | IslandState::Dismissing => {
                let badge_extra = match &self.activity {
                    ActivityBadge::None => 0.0,
                    ActivityBadge::Playing { .. } => 44.0,
                    ActivityBadge::Timer { .. } => 46.0,
                    ActivityBadge::MicMuted => 28.0,
                    ActivityBadge::FileShareActive { .. } => 36.0,
                };
                let base_w = Self::collapsed_base_width(cfg);
                self.springs.width.set_target(base_w + badge_extra);
                self.springs.height.set_target(Self::COLLAPSED_H);
                self.springs.radius.set_target(if notch { 16.0 } else { 17.0 });
                self.springs.y_offset.set_target(base_y);
                self.springs.expand_t.set_target(0.0);
                self.springs.content_reveal.set_target(0.0);
            }
            IslandState::Peek => {
                self.springs.width.set_target(Self::PEEK_W);
                self.springs.height.set_target(Self::PEEK_H);
                self.springs.radius.set_target(22.0);
                self.springs.y_offset.set_target(base_y);
                self.springs.expand_t.set_target(0.25);
                self.springs.content_reveal.set_target(0.35);
            }
            IslandState::Expanded(_) => {
                let h = if self.active_tab == TabId::Settings { 312.0 } else { Self::EXPANDED_H };
                self.springs.width.set_target(Self::EXPANDED_W);
                self.springs.height.set_target(h);
                self.springs.radius.set_target(24.0);
                self.springs.y_offset.set_target(if notch { 0.0 } else { 10.0 });
                self.springs.expand_t.set_target(1.0);
                self.springs.content_reveal.set_target(if expanded_hint { 1.0 } else { 0.0 });
            }
        }
    }
}

trait SpringScaleHelper {
    fn press_scale_reset(&mut self);
}

impl SpringScaleHelper for IslandSprings {
    fn press_scale_reset(&mut self) {
        self.squash_x.set_target(1.0);
        self.squash_y.set_target(1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_dwell_expands_and_leave_dismisses() {
        let cfg = AppConfig::default();
        let mut sm = StateMachine::new(&cfg);
        let mut cmds = Vec::new();

        sm.handle(UiEvent::PointerEntered, &cfg, &mut cmds);
        assert_eq!(sm.state, IslandState::Peek);
        assert!(cmds.iter().any(|c| matches!(c, UiCommand::StartHoverDwell(_))));

        sm.handle(UiEvent::HoverDwellElapsed, &cfg, &mut cmds);
        assert_eq!(sm.state, IslandState::Expanded(TabId::NowPlaying));

        sm.handle(UiEvent::PointerLeft, &cfg, &mut cmds);
        assert_eq!(sm.state, IslandState::Dismissing);
        while sm.step(1.0 / 120.0, &cfg) {}
        assert_eq!(sm.state, IslandState::Collapsed);
    }

    #[test]
    fn confetti_pool_stops_when_settled() {
        let cfg = AppConfig::default();
        let mut sm = StateMachine::new(&cfg);
        sm.particles.spawn_burst(200.0, 40.0);
        assert!(sm.particles.is_active());
        let mut steps = 0;
        while sm.step(1.0 / 60.0, &cfg) {
            steps += 1;
            assert!(steps < 300);
        }
        assert!(!sm.particles.is_active());
    }

    #[test]
    fn backdrop_luma_smooths_and_settles_cleanly() {
        let cfg = AppConfig::default();
        let mut sm = StateMachine::new(&cfg);
        assert!((sm.backdrop_luma - 0.15).abs() < 1e-6);
        assert!(!sm.step(1.0 / 120.0, &cfg));

        sm.set_backdrop_luma(1.5);
        assert!((sm.target_backdrop_luma - 1.0).abs() < 1e-6);
        sm.set_backdrop_luma(-0.2);
        assert!((sm.target_backdrop_luma - 0.0).abs() < 1e-6);

        sm.set_backdrop_luma(0.95);
        let mut steps = 0;
        while sm.step(1.0 / 60.0, &cfg) {
            steps += 1;
            assert!(steps < 120);
        }
        assert!(steps > 5);
        assert!((sm.backdrop_luma - 0.95).abs() < 1e-6);
        assert!(!sm.step(1.0 / 120.0, &cfg));
    }

    #[test]
    fn pill_telemetry_peek_widens_collapsed_target_and_fullscreen_modes() {
        let mut cfg = AppConfig::default();
        let mut sm = StateMachine::new(&cfg);
        let mut cmds = Vec::new();
        assert_eq!(sm.springs.width.target, StateMachine::COLLAPSED_W);

        cfg.pill_telemetry_peek = true;
        sm.handle(UiEvent::ConfigUpdated, &cfg, &mut cmds);
        assert_eq!(sm.springs.width.target, StateMachine::COLLAPSED_TELEMETRY_W);

        sm.handle(UiEvent::FullscreenChanged(true), &cfg, &mut cmds);
        assert!(sm.should_pause_rendering(&cfg));
        assert!(!sm.is_fullscreen_slim_strip(&cfg));

        cfg.set_fullscreen_strip_mode(FullscreenStripMode::SlimStrip);
        assert!(!sm.should_pause_rendering(&cfg));
        assert!(sm.is_fullscreen_slim_strip(&cfg));
    }

    #[test]
    fn fast_swipe_mid_expand_clears_interaction_and_recovers_collapsed() {
        let cfg = AppConfig::default();
        let mut sm = StateMachine::new(&cfg);
        let mut cmds = Vec::new();

        // Enter -> dwell -> mid-expand press & stat card hover, then fast swipe out mid-flight.
        sm.handle(UiEvent::PointerEntered, &cfg, &mut cmds);
        assert_eq!(sm.state, IslandState::Peek);
        sm.handle(UiEvent::SelectTab(TabId::Widgets), &cfg, &mut cmds);
        assert_eq!(sm.state, IslandState::Expanded(TabId::Widgets));
        sm.handle(UiEvent::PressDown, &cfg, &mut cmds);
        sm.hovered_stat_card = Some(2);

        // Advance only a few frames so springs are still mid-flight.
        for _ in 0..4 {
            assert!(sm.step(1.0 / 120.0, &cfg));
        }
        assert!(sm.springs.width.value < StateMachine::EXPANDED_W);

        // Fast swipe exit mid-flight: must immediately clear interaction and target collapsed.
        sm.handle(UiEvent::PointerLeft, &cfg, &mut cmds);
        assert!(!sm.pointer_inside);
        assert!(!sm.pressed);
        assert_eq!(sm.hovered_stat_card, None);
        assert_eq!(sm.state, IslandState::Dismissing);
        assert!(cmds.iter().any(|c| matches!(c, UiCommand::CancelHoverDwell)));
        assert!((sm.springs.width.target - StateMachine::COLLAPSED_W).abs() < 1e-4);
        assert!((sm.springs.height.target - StateMachine::COLLAPSED_H).abs() < 1e-4);
        assert!((sm.springs.hover_scale.target - 1.0).abs() < 1e-4);
        assert!((sm.springs.squash_x.target - 1.0).abs() < 1e-4);
        assert!((sm.springs.squash_y.target - 1.0).abs() < 1e-4);

        // Even with playing visualizer active, springs must settle Dismissing -> Collapsed.
        sm.activity = ActivityBadge::Playing {
            title: "Track".to_string(),
        };
        let mut steps = 0;
        while sm.springs.is_active() {
            sm.step(1.0 / 120.0, &cfg);
            steps += 1;
            assert!(steps < 300);
        }
        assert_eq!(sm.state, IslandState::Collapsed);
        assert!((sm.springs.height.value - StateMachine::COLLAPSED_H).abs() < 1e-4);
        assert!((sm.springs.hover_scale.value - 1.0).abs() < 1e-4);

        // Also verify mid-Peek fast-swipe exit before HoverDwellElapsed.
        sm.activity = ActivityBadge::None;
        sm.handle(UiEvent::PointerEntered, &cfg, &mut cmds);
        assert_eq!(sm.state, IslandState::Peek);
        let _ = sm.step(1.0 / 120.0, &cfg);
        sm.handle(UiEvent::PointerLeft, &cfg, &mut cmds);
        assert_eq!(sm.state, IslandState::Dismissing);
        assert!(!sm.pointer_inside);
        // Late dwell timer must be ignored once pointer_inside is false.
        sm.handle(UiEvent::HoverDwellElapsed, &cfg, &mut cmds);
        assert_eq!(sm.state, IslandState::Dismissing);
        while sm.step(1.0 / 120.0, &cfg) {}
        assert_eq!(sm.state, IslandState::Collapsed);
    }

    #[test]
    fn visualizer_and_backdrop_polling_pause_when_hidden_or_idle() {
        let mut cfg = AppConfig {
            theme: ThemeVariant::LiquidGlass,
            ..Default::default()
        };
        let mut sm = StateMachine::new(&cfg);
        let mut cmds = Vec::new();

        // Settled idle with no media: step() returns false, visualizer off, backdrop poll on.
        assert!(!sm.is_visualizer_animating(&cfg));
        assert!(!sm.step(1.0 / 120.0, &cfg));
        assert!(sm.needs_backdrop_polling(&cfg));

        // Playing in collapsed/peek/NowPlaying animates, but pauses in non-media expanded tabs,
        // AutoHidden, and fullscreen pause.
        sm.activity = ActivityBadge::Playing {
            title: "Song".to_string(),
        };
        assert!(sm.is_visualizer_animating(&cfg));

        sm.handle(UiEvent::ForceExpand(TabId::Settings), &cfg, &mut cmds);
        assert!(!sm.needs_backdrop_polling(&cfg)); // springs active
        while sm.springs.is_active() {
            let _ = sm.step(1.0 / 120.0, &cfg);
        }
        assert!(!sm.is_visualizer_animating(&cfg));
        assert!(!sm.step(1.0 / 120.0, &cfg));
        assert!(sm.needs_backdrop_polling(&cfg));

        sm.handle(UiEvent::SelectTab(TabId::NowPlaying), &cfg, &mut cmds);
        while sm.springs.is_active() {
            let _ = sm.step(1.0 / 120.0, &cfg);
        }
        assert!(sm.is_visualizer_animating(&cfg));

        sm.handle(UiEvent::CollapseNow, &cfg, &mut cmds);
        while sm.springs.is_active() {
            let _ = sm.step(1.0 / 120.0, &cfg);
        }
        sm.handle(UiEvent::FullscreenChanged(true), &cfg, &mut cmds);
        assert!(!sm.is_visualizer_animating(&cfg));
        assert!(!sm.needs_backdrop_polling(&cfg));
        assert!(!sm.step(1.0 / 120.0, &cfg));

        sm.handle(UiEvent::FullscreenChanged(false), &cfg, &mut cmds);
        cfg.auto_hide_when_idle = true;
        sm.handle(UiEvent::AutoHideElapsed, &cfg, &mut cmds);
        while sm.springs.is_active() {
            let _ = sm.step(1.0 / 120.0, &cfg);
        }
        assert!(!sm.is_visualizer_animating(&cfg));
        assert!(!sm.needs_backdrop_polling(&cfg));
        assert!(!sm.step(1.0 / 120.0, &cfg));
    }
}
