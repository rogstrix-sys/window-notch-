//! Pure view-model snapshot passed from `app` to `GpuRenderer` with zero heap churn on idle frames.

#[derive(Debug, Clone, Default)]
pub struct MediaView {
    pub active: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub current_lyric: String,
    pub next_lyric: String,
    pub thumbnail_bgra: Option<(u32, u32, Vec<u8>)>,
    pub thumbnail_version: u64,
}

#[derive(Debug, Clone)]
pub struct ControlsView {
    pub volume: f32,
    pub muted: bool,
    pub mic_muted: bool,
    pub brightness: f32,
    pub wifi_on: Option<bool>,
    pub bluetooth_on: Option<bool>,
}

impl Default for ControlsView {
    fn default() -> Self {
        Self {
            volume: 0.65,
            muted: false,
            mic_muted: false,
            brightness: 0.80,
            wifi_on: Some(true),
            bluetooth_on: Some(true),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClipboardItemView {
    pub preview: String,
    pub is_image: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ClipboardView {
    pub items: Vec<ClipboardItemView>,
}

#[derive(Debug, Clone, Default)]
pub struct FileShelfView {
    pub file_names: Vec<String>,
    pub share_url: String,
    pub qr_modules: Vec<bool>,
    pub qr_size: usize,
    pub remaining_secs: u64,
}

#[derive(Debug, Clone, Default)]
pub struct WidgetsView {
    pub time_str: String,
    pub date_str: String,
    pub weather_summary: String,
    pub weather_temp: String,
    pub next_event: String,
    pub active_timer_secs: Option<u64>,
    pub active_timer_label: String,
}

#[derive(Debug, Clone, Default)]
pub struct ProcessStatView {
    pub name: String,
    pub cpu_pct: f32,
    pub ram_mb: f32,
}

#[derive(Debug, Clone, Default)]
pub struct SystemTelemetryView {
    pub active: bool,
    pub fps_text: String,
    pub cpu_pct: Option<f32>,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub ram_pct: f32,
    pub gpu_pct: Option<f32>,
    pub vram_used_mb: f32,
    pub vram_total_mb: f32,
    pub gpu_temp_c: Option<f32>,
    pub cpu_temp_c: Option<f32>,
    pub net_down_mb_s: f64,
    pub net_up_mb_s: f64,
    pub cpu_history: [f32; 30],
    pub cpu_history_len: usize,
    pub top_processes: Vec<ProcessStatView>,
}

pub type GameStripView = SystemTelemetryView;

#[derive(Debug, Clone, Default)]
pub struct RenderViewModel {
    pub media: MediaView,
    pub controls: ControlsView,
    pub clipboard: ClipboardView,
    pub fileshelf: FileShelfView,
    pub widgets: WidgetsView,
    pub gamestrip: SystemTelemetryView,
}
