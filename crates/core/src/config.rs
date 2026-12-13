use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AppearanceMode {
    #[default]
    FloatingIsland,
    Notch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FullscreenStripMode {
    #[default]
    Hidden,
    SlimStrip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeVariant {
    #[default]
    #[serde(alias = "Glass")]
    LiquidGlass,
    WindowsAcrylic,
    #[serde(alias = "Dark")]
    ObsidianBlack,
    #[serde(alias = "Soft")]
    FrostedGraphite,
    Light,
}

impl ThemeVariant {
    pub const fn label(self) -> &'static str {
        match self {
            ThemeVariant::LiquidGlass => "Liquid Glass",
            ThemeVariant::WindowsAcrylic => "Windows Acrylic",
            ThemeVariant::ObsidianBlack => "Obsidian Black",
            ThemeVariant::FrostedGraphite => "Frosted Graphite",
            ThemeVariant::Light => "Light Glass",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            ThemeVariant::LiquidGlass => ThemeVariant::WindowsAcrylic,
            ThemeVariant::WindowsAcrylic => ThemeVariant::ObsidianBlack,
            ThemeVariant::ObsidianBlack => ThemeVariant::FrostedGraphite,
            ThemeVariant::FrostedGraphite => ThemeVariant::Light,
            ThemeVariant::Light => ThemeVariant::LiquidGlass,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EffectsConfig {
    pub spring_morph: bool,
    pub backdrop_blur: bool,
    pub edge_refraction_highlight: bool,
    pub ambient_album_glow: bool,
    pub tab_crossfade_blur: bool,
    pub staggered_reveals: bool,
    pub audio_visualizer: bool,
    pub live_activity_badges: bool,
    pub micro_interactions: bool,
    pub confetti_burst: bool,
    pub reduce_motion_on_battery_saver: bool,
}

impl Default for EffectsConfig {
    fn default() -> Self {
        Self {
            spring_morph: true,
            backdrop_blur: true,
            edge_refraction_highlight: true,
            ambient_album_glow: true,
            tab_crossfade_blur: true,
            staggered_reveals: true,
            audio_visualizer: true,
            live_activity_badges: true,
            micro_interactions: true,
            confetti_burst: true,
            reduce_motion_on_battery_saver: true,
        }
    }
}

pub const COLLAPSED_TELEMETRY_PEEK_MS: u64 = 2000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub mode: AppearanceMode,
    pub theme: ThemeVariant,
    pub monitor_index: usize,
    pub hover_dwell_ms: u32,
    pub auto_hide_when_idle: bool,
    pub auto_hide_delay_ms: u32,
    pub start_with_windows: bool,
    pub perf_overlay: bool,
    pub pause_in_fullscreen: bool,
    pub game_strip_enabled: bool,
    pub fullscreen_strip_mode: FullscreenStripMode,
    pub pill_telemetry_peek: bool,
    pub clock_24h: bool,
    pub weather_city: String,
    pub weather_lat: f64,
    pub weather_lon: f64,
    pub clipboard_max_items: usize,
    pub clipboard_max_mb: usize,
    pub ignore_password_managers: bool,
    pub file_share_ttl_secs: u64,
    pub toggle_island_hotkey: String,
    pub mic_mute_hotkey: String,
    pub effects: EffectsConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            mode: AppearanceMode::FloatingIsland,
            theme: ThemeVariant::LiquidGlass,
            monitor_index: 0,
            hover_dwell_ms: 90,
            auto_hide_when_idle: false,
            auto_hide_delay_ms: 8000,
            start_with_windows: false,
            perf_overlay: false,
            pause_in_fullscreen: true,
            game_strip_enabled: false,
            fullscreen_strip_mode: FullscreenStripMode::Hidden,
            pill_telemetry_peek: false,
            clock_24h: false,
            weather_city: "San Francisco".to_string(),
            weather_lat: 37.7749,
            weather_lon: -122.4194,
            clipboard_max_items: 25,
            clipboard_max_mb: 32,
            ignore_password_managers: true,
            file_share_ttl_secs: 600,
            toggle_island_hotkey: "Alt+Space".to_string(),
            mic_mute_hotkey: "Ctrl+Shift+M".to_string(),
            effects: EffectsConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn from_toml_str(s: &str) -> Result<Self, toml::de::Error> {
        let mut cfg: Self = toml::from_str(s)?;
        if cfg.fullscreen_strip_mode == FullscreenStripMode::SlimStrip {
            cfg.game_strip_enabled = true;
        } else if cfg.game_strip_enabled {
            cfg.fullscreen_strip_mode = FullscreenStripMode::SlimStrip;
        }
        Ok(cfg)
    }

    pub fn to_toml_string(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    pub fn effective_fullscreen_strip_mode(&self) -> FullscreenStripMode {
        if self.fullscreen_strip_mode == FullscreenStripMode::SlimStrip || self.game_strip_enabled {
            FullscreenStripMode::SlimStrip
        } else {
            FullscreenStripMode::Hidden
        }
    }

    pub fn set_fullscreen_strip_mode(&mut self, mode: FullscreenStripMode) {
        self.fullscreen_strip_mode = mode;
        self.game_strip_enabled = mode == FullscreenStripMode::SlimStrip;
    }

    pub fn toggle_fullscreen_strip_mode(&mut self) -> FullscreenStripMode {
        let next = match self.effective_fullscreen_strip_mode() {
            FullscreenStripMode::Hidden => FullscreenStripMode::SlimStrip,
            FullscreenStripMode::SlimStrip => FullscreenStripMode::Hidden,
        };
        self.set_fullscreen_strip_mode(next);
        next
    }

    pub const fn collapsed_peek_interval_ms(&self) -> Option<u64> {
        if self.pill_telemetry_peek {
            Some(COLLAPSED_TELEMETRY_PEEK_MS)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_toml() {
        let cfg = AppConfig::default();
        let raw = cfg.to_toml_string().unwrap();
        let parsed = AppConfig::from_toml_str(&raw).unwrap();
        assert_eq!(cfg, parsed);
    }

    #[test]
    fn theme_aliases_deserialize() {
        let c1 = AppConfig::from_toml_str("theme = \"Glass\"").unwrap();
        let c2 = AppConfig::from_toml_str("theme = \"Dark\"").unwrap();
        let c3 = AppConfig::from_toml_str("theme = \"Soft\"").unwrap();
        assert_eq!(c1.theme, ThemeVariant::LiquidGlass);
        assert_eq!(c2.theme, ThemeVariant::ObsidianBlack);
        assert_eq!(c3.theme, ThemeVariant::FrostedGraphite);
    }

    #[test]
    fn backwards_compatible_toml_and_strip_mode_sync() {
        let legacy = AppConfig::from_toml_str("game_strip_enabled = true\n").unwrap();
        assert_eq!(legacy.fullscreen_strip_mode, FullscreenStripMode::SlimStrip);
        assert_eq!(legacy.effective_fullscreen_strip_mode(), FullscreenStripMode::SlimStrip);
        assert!(!legacy.pill_telemetry_peek);

        let mut cfg = AppConfig::from_toml_str("").unwrap();
        assert_eq!(cfg.fullscreen_strip_mode, FullscreenStripMode::Hidden);
        assert!(!cfg.game_strip_enabled);
        assert!(!cfg.pill_telemetry_peek);

        assert_eq!(cfg.toggle_fullscreen_strip_mode(), FullscreenStripMode::SlimStrip);
        assert!(cfg.game_strip_enabled);
        assert_eq!(cfg.toggle_fullscreen_strip_mode(), FullscreenStripMode::Hidden);
        assert!(!cfg.game_strip_enabled);
    }
}
