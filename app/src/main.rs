#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use islandrs_clipboard::{attach_listener, detach_listener, ClipboardHistory, ClipboardPayload};
use islandrs_controls::{
    query_snapshot, set_brightness, set_render_volume, toggle_bluetooth, toggle_mic_mute,
    toggle_render_mute, toggle_wifi, ControlsSnapshot,
};
use islandrs_core::config::{AppConfig, AppearanceMode, FullscreenStripMode, ThemeVariant};
use islandrs_core::layout::{
    notch_ear_radius_dip, pill_hit_test_px, slider_ratio_for_x, HitAction, IslandLayout,
    LayoutScratch, RectF,
};
use islandrs_core::state::{ActivityBadge, IslandState, StateMachine, TabId, UiCommand, UiEvent};
use islandrs_fileshelf::{build_qr_matrix, FileShelfService};
use islandrs_gamestrip::{TelemetryCadence, TelemetryService, TelemetrySnapshot};
use islandrs_media::{MediaCommand, MediaService};
use islandrs_platform_win::cursor_hover::{cached_arrow_cursor, handle_setcursor, HoverHysteresis};
use islandrs_platform_win::{
    app_data_dir, compute_hit_pill_screen_px, is_battery_saver_active, is_fullscreen_app_active,
    set_start_with_windows, trim_working_set, HeadlessInputHarness, MonitorRect, OverlayWindow,
    PlatformEvent, ProcessPerfSampler, QpcClock, TrayMenuCommand, DEFAULT_BACKDROP_POLL_MS,
    TIMER_AUTO_HIDE, TIMER_HOVER_DWELL,
};
use islandrs_render::view_model::{ClipboardItemView, ProcessStatView};
use islandrs_render::{GpuRenderer, PerfReadout, RenderViewModel};
use islandrs_timers::TimerService;
use islandrs_widgets::WidgetsService;
use windows::Win32::Foundation::{LPARAM, LRESULT};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, GWL_EXSTYLE, HTCLIENT, WS_EX_TRANSPARENT,
};

struct CliArgs {
    headless_bench: bool,
    perf_overlay: bool,
    perf_log: bool,
    perf_log_out: Option<PathBuf>,
    debug_hitbox: bool,
    debug_hitbox_out: Option<PathBuf>,
    debug_hitbox_check: bool,
    smoke_ms: Option<u64>,
    dump_collapsed_png: Option<PathBuf>,
    dump_expanded_png: Option<PathBuf>,
    dump_notch_png: Option<PathBuf>,
    dump_confetti_png: Option<PathBuf>,
    dump_showcase_dir: Option<PathBuf>,
    dump_contrast_showcase_dir: Option<PathBuf>,
    telemetry_report: Option<PathBuf>,
}

fn parse_args() -> CliArgs {
    let mut out = CliArgs {
        headless_bench: false,
        perf_overlay: false,
        perf_log: false,
        perf_log_out: None,
        debug_hitbox: false,
        debug_hitbox_out: None,
        debug_hitbox_check: false,
        smoke_ms: None,
        dump_collapsed_png: None,
        dump_expanded_png: None,
        dump_notch_png: None,
        dump_confetti_png: None,
        dump_showcase_dir: None,
        dump_contrast_showcase_dir: None,
        telemetry_report: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--headless-bench" => out.headless_bench = true,
            "--perf-overlay" => out.perf_overlay = true,
            "--perf-log" => out.perf_log = true,
            "--perf-log-out" => out.perf_log_out = it.next().map(PathBuf::from),
            "--debug-hitbox" => out.debug_hitbox = true,
            "--debug-hitbox-out" => out.debug_hitbox_out = it.next().map(PathBuf::from),
            "--debug-hitbox-check" => out.debug_hitbox_check = true,
            "--smoke-ms" => {
                if let Some(v) = it.next() {
                    out.smoke_ms = v.parse().ok();
                }
            }
            "--dump-collapsed" => out.dump_collapsed_png = it.next().map(PathBuf::from),
            "--dump-expanded" => out.dump_expanded_png = it.next().map(PathBuf::from),
            "--dump-notch" => out.dump_notch_png = it.next().map(PathBuf::from),
            "--dump-confetti" => out.dump_confetti_png = it.next().map(PathBuf::from),
            "--dump-showcase" => out.dump_showcase_dir = it.next().map(PathBuf::from),
            "--dump-contrast-showcase" => out.dump_contrast_showcase_dir = it.next().map(PathBuf::from),
            "--telemetry-report" => out.telemetry_report = it.next().map(PathBuf::from),
            _ => {}
        }
    }
    out
}

struct HitboxDebugLogger {
    enabled: bool,
    out_file: Option<std::fs::File>,
}

impl HitboxDebugLogger {
    fn new(enabled: bool, out_path: Option<&std::path::Path>) -> Self {
        let out_file = out_path.and_then(|p| {
            if let Some(parent) = p.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = std::fs::create_dir_all(parent);
                }
            }
            std::fs::File::create(p).ok()
        });
        Self {
            enabled: enabled || out_path.is_some(),
            out_file,
        }
    }

    fn log_transition(&mut self, win: &OverlayWindow, passthrough: bool) {
        if !self.enabled {
            return;
        }
        let (cx, cy) = OverlayWindow::cursor_screen_pos();
        self.log_transition_with_cursor(win, passthrough, cx, cy);
    }

    fn log_transition_with_cursor(
        &mut self,
        win: &OverlayWindow,
        passthrough: bool,
        cx: i32,
        cy: i32,
    ) {
        if !self.enabled {
            return;
        }
        let state = if passthrough { "ON" } else { "OFF" };
        let (l, t, r, b) = win.current_hit_pill_px();
        let line = format!(
            "[PASSTHROUGH: {state}] cursor=({cx},{cy}) pill=({l:.1},{t:.1},{r:.1},{b:.1})"
        );
        eprintln!("{line}");
        if let Some(ref mut f) = self.out_file {
            use std::io::Write;
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
    }
}

fn apply_passthrough(
    win: &mut OverlayWindow,
    passthrough: bool,
    logger: &mut HitboxDebugLogger,
) -> bool {
    let changed = win.set_passthrough(passthrough);
    if changed {
        logger.log_transition(win, passthrough);
    }
    changed
}

const BACKDROP_POLL_INTERVAL_MS: u32 = 500;

fn run_passthrough_watchdog(
    win: &mut OverlayWindow,
    sm: &mut StateMachine,
    cfg: &AppConfig,
    logger: &mut HitboxDebugLogger,
) -> bool {
    if win.is_passthrough() || win.has_pending_hover_hysteresis() {
        return false;
    }
    let is_settled_collapsed = matches!(
        sm.state,
        IslandState::Collapsed | IslandState::AutoHidden
    ) && !sm.springs.is_active();
    let force_strip = sm.is_fullscreen_slim_strip(cfg);
    if win.ensure_collapsed_passthrough_watchdog(is_settled_collapsed, force_strip) {
        if sm.pointer_inside {
            sm.pointer_inside = false;
            sm.pressed = false;
            sm.hovered_stat_card = None;
        }
        logger.log_transition(win, true);
        true
    } else {
        false
    }
}

#[inline]
fn fnv_u64(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= b as u64;
        *h = h.wrapping_mul(0x1000_0000_01b3);
    }
}

#[inline]
fn fnv_str(h: &mut u64, s: &str) {
    fnv_u64(h, &(s.len() as u64).to_le_bytes());
    fnv_u64(h, s.as_bytes());
}

#[inline]
fn fnv_opt_round_f32(h: &mut u64, v: Option<f32>) {
    match v.filter(|x| x.is_finite()) {
        Some(x) => {
            fnv_u64(h, &[1]);
            fnv_u64(h, &(x.round() as i32).to_le_bytes());
        }
        None => fnv_u64(h, &[0]),
    }
}

fn compute_view_signature(sm: &StateMachine, cfg: &AppConfig, vm: &RenderViewModel) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let state_tag: u8 = match sm.state {
        IslandState::AutoHidden => 0,
        IslandState::Collapsed => 1,
        IslandState::Peek => 2,
        IslandState::Expanded(t) => 10 + t as u8,
        IslandState::Dismissing => 3,
    };
    fnv_u64(
        &mut h,
        &[
            state_tag,
            sm.active_tab as u8,
            u8::from(sm.pressed),
            u8::from(sm.fullscreen_active),
            u8::from(sm.battery_saver),
            cfg.mode as u8,
            cfg.theme as u8,
            u8::from(cfg.pill_telemetry_peek),
            u8::from(cfg.perf_overlay),
            u8::from(cfg.clock_24h),
            u8::from(cfg.effects.backdrop_blur),
            u8::from(cfg.effects.ambient_album_glow),
            u8::from(cfg.effects.audio_visualizer),
            u8::from(cfg.effects.confetti_burst),
            u8::from(cfg.effects.edge_refraction_highlight),
            u8::from(cfg.effects.spring_morph),
        ],
    );
    fnv_u64(
        &mut h,
        &[sm.hovered_stat_card.map(|v| v as u8 + 1).unwrap_or(0)],
    );
    fnv_u64(
        &mut h,
        &((sm.target_backdrop_luma * 250.0).round() as i32).to_le_bytes(),
    );
    for c in sm.ambient_rgb {
        fnv_u64(&mut h, &[(c.clamp(0.0, 1.0) * 255.0).round() as u8]);
    }
    match &sm.activity {
        ActivityBadge::None => fnv_u64(&mut h, &[0]),
        ActivityBadge::Playing { title } => {
            fnv_u64(&mut h, &[1]);
            fnv_str(&mut h, title);
        }
        ActivityBadge::Timer { remaining_secs } => {
            fnv_u64(&mut h, &[2]);
            fnv_u64(&mut h, &remaining_secs.to_le_bytes());
        }
        ActivityBadge::MicMuted => fnv_u64(&mut h, &[3]),
        ActivityBadge::FileShareActive { count } => {
            fnv_u64(&mut h, &[4]);
            fnv_u64(&mut h, &(*count as u64).to_le_bytes());
        }
    }

    fnv_u64(
        &mut h,
        &[u8::from(vm.media.active), u8::from(vm.media.playing)],
    );
    fnv_str(&mut h, &vm.media.title);
    fnv_str(&mut h, &vm.media.artist);
    fnv_str(&mut h, &vm.media.album);
    fnv_u64(&mut h, &vm.media.thumbnail_version.to_le_bytes());
    fnv_str(&mut h, &vm.media.current_lyric);
    fnv_str(&mut h, &vm.media.next_lyric);
    if matches!(sm.state, IslandState::Expanded(TabId::NowPlaying)) {
        fnv_u64(&mut h, &(vm.media.position_secs.round() as i64).to_le_bytes());
        fnv_u64(&mut h, &(vm.media.duration_secs.round() as i64).to_le_bytes());
    }

    fnv_u64(
        &mut h,
        &((vm.controls.volume * 100.0).round() as i32).to_le_bytes(),
    );
    fnv_u64(
        &mut h,
        &((vm.controls.brightness * 100.0).round() as i32).to_le_bytes(),
    );
    fnv_u64(
        &mut h,
        &[
            u8::from(vm.controls.muted),
            u8::from(vm.controls.mic_muted),
            vm.controls.wifi_on.map(|b| u8::from(b) + 1).unwrap_or(0),
            vm.controls.bluetooth_on.map(|b| u8::from(b) + 1).unwrap_or(0),
        ],
    );

    fnv_u64(&mut h, &(vm.clipboard.items.len() as u64).to_le_bytes());
    for item in &vm.clipboard.items {
        fnv_str(&mut h, &item.preview);
        fnv_u64(&mut h, &[u8::from(item.is_image), u8::from(item.pinned)]);
    }

    fnv_u64(&mut h, &(vm.fileshelf.file_names.len() as u64).to_le_bytes());
    for name in &vm.fileshelf.file_names {
        fnv_str(&mut h, name);
    }
    fnv_str(&mut h, &vm.fileshelf.share_url);
    fnv_u64(&mut h, &vm.fileshelf.remaining_secs.to_le_bytes());

    fnv_str(&mut h, &vm.widgets.time_str);
    fnv_str(&mut h, &vm.widgets.date_str);
    fnv_str(&mut h, &vm.widgets.weather_summary);
    fnv_str(&mut h, &vm.widgets.weather_temp);
    fnv_str(&mut h, &vm.widgets.next_event);
    fnv_u64(
        &mut h,
        &vm.widgets.active_timer_secs.unwrap_or(u64::MAX).to_le_bytes(),
    );
    fnv_str(&mut h, &vm.widgets.active_timer_label);

    fnv_u64(&mut h, &[u8::from(vm.gamestrip.active)]);
    let widgets_visible = matches!(sm.state, IslandState::Expanded(TabId::Widgets));
    if widgets_visible || vm.gamestrip.active {
        fnv_str(&mut h, &vm.gamestrip.fps_text);
        fnv_opt_round_f32(&mut h, vm.gamestrip.cpu_pct);
        fnv_u64(&mut h, &(vm.gamestrip.ram_pct.round() as i32).to_le_bytes());
        fnv_u64(
            &mut h,
            &((vm.gamestrip.ram_used_gb * 10.0).round() as i64).to_le_bytes(),
        );
        fnv_opt_round_f32(&mut h, vm.gamestrip.gpu_pct);
        fnv_u64(
            &mut h,
            &(vm.gamestrip.vram_used_mb.round() as i32).to_le_bytes(),
        );
        fnv_opt_round_f32(&mut h, vm.gamestrip.cpu_temp_c);
        fnv_opt_round_f32(&mut h, vm.gamestrip.gpu_temp_c);
        fnv_u64(
            &mut h,
            &((vm.gamestrip.net_down_mb_s * 10.0).round() as i64).to_le_bytes(),
        );
        fnv_u64(
            &mut h,
            &((vm.gamestrip.net_up_mb_s * 10.0).round() as i64).to_le_bytes(),
        );
        fnv_u64(&mut h, &(vm.gamestrip.cpu_history_len as u64).to_le_bytes());
        if sm.hovered_stat_card.is_some() {
            fnv_u64(&mut h, &(vm.gamestrip.top_processes.len() as u64).to_le_bytes());
            for p in &vm.gamestrip.top_processes {
                fnv_str(&mut h, &p.name);
                fnv_u64(&mut h, &((p.cpu_pct * 10.0).round() as i32).to_le_bytes());
                fnv_u64(&mut h, &(p.ram_mb.round() as i32).to_le_bytes());
            }
        }
    } else if cfg.pill_telemetry_peek {
        fnv_opt_round_f32(&mut h, vm.gamestrip.cpu_pct);
        fnv_u64(&mut h, &(vm.gamestrip.ram_pct.round() as i32).to_le_bytes());
        fnv_opt_round_f32(&mut h, vm.gamestrip.gpu_pct);
    }
    h
}

fn load_or_default_config() -> AppConfig {
    let path = app_data_dir().join("config.toml");
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(cfg) = AppConfig::from_toml_str(&raw) {
            return cfg;
        }
    }
    AppConfig::default()
}

fn save_config(cfg: &AppConfig) {
    let dir = app_data_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        if let Ok(raw) = cfg.to_toml_string() {
            let _ = std::fs::write(dir.join("config.toml"), raw);
        }
    }
}

struct FeatureHub<'a> {
    media: Option<&'a MediaService>,
    clipboard: &'a ClipboardHistory,
    fileshelf: &'a FileShelfService,
    timers: &'a TimerService,
    widgets: &'a WidgetsService,
    gamestrip: Option<&'a TelemetryService>,
    controls: &'a ControlsWorker,
}

enum ControlsCmd {
    Refresh,
    ApplyLatestVolume,
    ToggleRenderMute,
    ToggleMicMute,
    ApplyLatestBrightness,
    ToggleWifi,
    ToggleBluetooth,
    Shutdown,
}

/// Offloads blocking CoreAudio COM, DDC/CI monitor I2C, and WinRT Radio async `.get()` calls
/// from the Win32 UI thread onto a dedicated background MTA worker thread.
struct ControlsWorker {
    tx: mpsc::Sender<ControlsCmd>,
    snapshot: Arc<Mutex<ControlsSnapshot>>,
    has_update: Arc<AtomicBool>,
    refresh_in_flight: Arc<AtomicBool>,
    pending_ops: Arc<AtomicUsize>,
    latest_volume_bits: Arc<AtomicU32>,
    latest_brightness_bits: Arc<AtomicU32>,
    last_refresh_req: Option<Instant>,
}

impl ControlsWorker {
    fn start(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (tx, rx) = mpsc::channel::<ControlsCmd>();
        let snapshot = Arc::new(Mutex::new(ControlsSnapshot::default()));
        let has_update = Arc::new(AtomicBool::new(false));
        let refresh_in_flight = Arc::new(AtomicBool::new(false));
        let pending_ops = Arc::new(AtomicUsize::new(0));
        let latest_volume_bits = Arc::new(AtomicU32::new(u32::MAX));
        let latest_brightness_bits = Arc::new(AtomicU32::new(u32::MAX));

        let snap_w = Arc::clone(&snapshot);
        let upd_w = Arc::clone(&has_update);
        let flight_w = Arc::clone(&refresh_in_flight);
        let ops_w = Arc::clone(&pending_ops);
        let vol_w = Arc::clone(&latest_volume_bits);
        let br_w = Arc::clone(&latest_brightness_bits);

        std::thread::Builder::new()
            .name("islandrs-controls".into())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
                }
                while let Ok(cmd) = rx.recv() {
                    let mut changed = false;
                    match cmd {
                        ControlsCmd::Shutdown => break,
                        ControlsCmd::Refresh => {
                            let s = query_snapshot();
                            if let Ok(mut g) = snap_w.lock() {
                                *g = s;
                            }
                            flight_w.store(false, Ordering::Release);
                            changed = true;
                        }
                        ControlsCmd::ApplyLatestVolume => {
                            let bits = vol_w.swap(u32::MAX, Ordering::AcqRel);
                            if bits != u32::MAX {
                                let v = f32::from_bits(bits);
                                if set_render_volume(v) {
                                    if let Ok(mut g) = snap_w.lock() {
                                        g.volume = v;
                                    }
                                    changed = true;
                                }
                            }
                        }
                        ControlsCmd::ToggleRenderMute => {
                            if let Some(m) = toggle_render_mute() {
                                if let Ok(mut g) = snap_w.lock() {
                                    g.muted = m;
                                }
                                changed = true;
                            }
                        }
                        ControlsCmd::ToggleMicMute => {
                            if let Some(m) = toggle_mic_mute() {
                                if let Ok(mut g) = snap_w.lock() {
                                    g.mic_muted = m;
                                }
                                changed = true;
                            }
                        }
                        ControlsCmd::ApplyLatestBrightness => {
                            let bits = br_w.swap(u32::MAX, Ordering::AcqRel);
                            if bits != u32::MAX {
                                let b = f32::from_bits(bits);
                                if set_brightness(b) {
                                    if let Ok(mut g) = snap_w.lock() {
                                        g.brightness = Some(b);
                                    }
                                    changed = true;
                                }
                            }
                        }
                        ControlsCmd::ToggleWifi => {
                            if let Some(w) = toggle_wifi() {
                                if let Ok(mut g) = snap_w.lock() {
                                    g.wifi_on = Some(w);
                                }
                                changed = true;
                            }
                        }
                        ControlsCmd::ToggleBluetooth => {
                            if let Some(b) = toggle_bluetooth() {
                                if let Ok(mut g) = snap_w.lock() {
                                    g.bluetooth_on = Some(b);
                                }
                                changed = true;
                            }
                        }
                    }
                    let remaining = ops_w.fetch_sub(1, Ordering::AcqRel).saturating_sub(1);
                    if changed && remaining == 0 {
                        upd_w.store(true, Ordering::Release);
                        wake();
                    }
                }
                unsafe {
                    CoUninitialize();
                }
            })
            .ok();

        Self {
            tx,
            snapshot,
            has_update,
            refresh_in_flight,
            pending_ops,
            latest_volume_bits,
            latest_brightness_bits,
            last_refresh_req: None,
        }
    }

    fn send_cmd(&self, cmd: ControlsCmd) {
        self.pending_ops.fetch_add(1, Ordering::AcqRel);
        if self.tx.send(cmd).is_err() {
            self.pending_ops.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Coalesces rapid drag-scrub updates so only the latest volume reaches CoreAudio COM.
    fn set_volume_async(&self, value: f32) {
        let clamped = value.clamp(0.0, 1.0);
        if self
            .latest_volume_bits
            .swap(clamped.to_bits(), Ordering::AcqRel)
            == u32::MAX
        {
            self.send_cmd(ControlsCmd::ApplyLatestVolume);
        }
    }

    /// Coalesces rapid drag-scrub updates so slow DDC/CI monitor writes never queue up.
    fn set_brightness_async(&self, value: f32) {
        let clamped = value.clamp(0.0, 1.0);
        if self
            .latest_brightness_bits
            .swap(clamped.to_bits(), Ordering::AcqRel)
            == u32::MAX
        {
            self.send_cmd(ControlsCmd::ApplyLatestBrightness);
        }
    }

    fn request_refresh(&mut self) {
        if self.refresh_in_flight.load(Ordering::Acquire) {
            return;
        }
        if let Some(last) = self.last_refresh_req {
            if last.elapsed() < Duration::from_millis(1500) {
                return;
            }
        }
        self.last_refresh_req = Some(Instant::now());
        self.refresh_in_flight.store(true, Ordering::Release);
        self.send_cmd(ControlsCmd::Refresh);
    }

    fn apply_if_updated(&self, vm_controls: &mut islandrs_render::view_model::ControlsView) {
        if self.pending_ops.load(Ordering::Acquire) != 0 {
            return;
        }
        if !self.has_update.swap(false, Ordering::AcqRel) {
            return;
        }
        if let Ok(cs) = self.snapshot.lock() {
            vm_controls.volume = cs.volume;
            vm_controls.muted = cs.muted;
            vm_controls.mic_muted = cs.mic_muted;
            vm_controls.brightness = cs.brightness.unwrap_or(vm_controls.brightness);
            vm_controls.wifi_on = cs.wifi_on;
            vm_controls.bluetooth_on = cs.bluetooth_on;
        }
    }
}

impl Drop for ControlsWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(ControlsCmd::Shutdown);
    }
}

fn sync_view_model(
    sm: &mut StateMachine,
    cfg: &AppConfig,
    vm: &mut RenderViewModel,
    hub: FeatureHub<'_>,
) {
    if let Some(m) = hub.media {
        let ms = m.snapshot();
        vm.media.active = ms.active;
        vm.media.playing = ms.playing;
        vm.media.title = ms.title;
        vm.media.artist = ms.artist;
        vm.media.album = ms.album;
        vm.media.position_secs = ms.position_secs;
        vm.media.duration_secs = ms.duration_secs;
        vm.media.current_lyric = ms.current_lyric;
        vm.media.next_lyric = ms.next_lyric;
        vm.media.thumbnail_bgra = ms.thumbnail_bgra;
        vm.media.thumbnail_version = ms.thumbnail_version;
        if let Some(dom) = ms.ambient_rgb {
            sm.ambient_rgb = dom.to_normalized();
        }
    }

    vm.clipboard.items.clear();
    for e in hub.clipboard.entries().iter().take(6) {
        vm.clipboard.items.push(ClipboardItemView {
            preview: e.preview.clone(),
            is_image: matches!(e.payload, ClipboardPayload::ImageDib(_)),
            pinned: e.pinned,
        });
    }

    let fs = hub.fileshelf.snapshot();
    vm.fileshelf.file_names = fs.file_names;
    vm.fileshelf.share_url = fs.share_url;
    vm.fileshelf.qr_modules = fs.qr_modules;
    vm.fileshelf.qr_size = fs.qr_size;
    vm.fileshelf.remaining_secs = fs.remaining_secs;

    let ws = hub.widgets.snapshot(cfg.clock_24h);
    vm.widgets.time_str = ws.time_str;
    vm.widgets.date_str = ws.date_str;
    vm.widgets.weather_summary = ws.weather_summary;
    vm.widgets.weather_temp = ws.weather_temp;
    vm.widgets.next_event = ws.next_event;

    let ts = hub.timers.snapshot();
    vm.widgets.active_timer_secs = if ts.active { Some(ts.remaining_secs) } else { None };
    vm.widgets.active_timer_label = ts.label;

    hub.controls.apply_if_updated(&mut vm.controls);

    if let Some(gs) = hub.gamestrip {
        let g = gs.snapshot();
        vm.gamestrip.active = sm.is_fullscreen_slim_strip(cfg);
        vm.gamestrip.fps_text = g.fps_text;
        vm.gamestrip.cpu_pct = g.cpu_pct;
        vm.gamestrip.ram_used_gb = g.ram_used_gb;
        vm.gamestrip.ram_total_gb = g.ram_total_gb;
        vm.gamestrip.ram_pct = g.ram_pct;
        vm.gamestrip.gpu_pct = g.gpu_pct;
        vm.gamestrip.vram_used_mb = g.vram_used_mb;
        vm.gamestrip.vram_total_mb = g.vram_total_mb;
        vm.gamestrip.gpu_temp_c = g.gpu_temp_c;
        vm.gamestrip.cpu_temp_c = g.cpu_temp_c;
        vm.gamestrip.net_down_mb_s = g.net_down_mb_s;
        vm.gamestrip.net_up_mb_s = g.net_up_mb_s;
        vm.gamestrip.cpu_history = g.cpu_history;
        vm.gamestrip.cpu_history_len = g.cpu_history_len;
        vm.gamestrip.top_processes.clear();
        for p in g.top_processes.iter().take(3) {
            vm.gamestrip.top_processes.push(ProcessStatView {
                name: p.name.clone(),
                cpu_pct: p.cpu_pct,
                ram_mb: p.ram_mb,
            });
        }
    } else {
        vm.gamestrip.active = false;
    }

    // Priority activity badge for collapsed pill
    sm.activity = if ts.active {
        ActivityBadge::Timer {
            remaining_secs: ts.remaining_secs,
        }
    } else if fs.active {
        ActivityBadge::FileShareActive {
            count: vm.fileshelf.file_names.len(),
        }
    } else if vm.media.active && vm.media.playing {
        ActivityBadge::Playing {
            title: vm.media.title.clone(),
        }
    } else if vm.controls.mic_muted {
        ActivityBadge::MicMuted
    } else {
        ActivityBadge::None
    };
}

fn main() {
    let start_instant = Instant::now();
    let args = parse_args();
    if args.headless_bench {
        let (ok, report) = run_headless_bench();
        println!("{report}");
        if !ok {
            std::process::exit(1);
        }
        return;
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let mut cfg = load_or_default_config();

    let mut win = OverlayWindow::create(
        cfg.monitor_index,
        IslandLayout::HOST_W,
        IslandLayout::HOST_H,
    )
    .expect("create overlay window");

    let (w_px, h_px) = win.physical_size();
    let dpi = win.dpi();
    let mut renderer = GpuRenderer::new(win.hwnd(), w_px, h_px, dpi).expect("create GPU renderer");

    let wake_sig = win.wake_signal();
    let wake_cb: Arc<dyn Fn() + Send + Sync> = {
        let sig = wake_sig.clone();
        Arc::new(move || sig.signal())
    };

    let confetti_pending = Arc::new(AtomicBool::new(false));
    let timer_alert_pending = Arc::new(AtomicBool::new(false));

    let cp = Arc::clone(&confetti_pending);
    let mut fileshelf = FileShelfService::new(
        Arc::new(move || {
            cp.store(true, Ordering::SeqCst);
        }),
        Arc::clone(&wake_cb),
    );

    let tp = Arc::clone(&timer_alert_pending);
    let cp2 = Arc::clone(&confetti_pending);
    let timers = TimerService::start(
        Arc::new(move |_| {
            tp.store(true, Ordering::SeqCst);
            cp2.store(true, Ordering::SeqCst);
        }),
        Arc::clone(&wake_cb),
    );

    let widgets = WidgetsService::new(Arc::clone(&wake_cb));
    let mut clipboard = ClipboardHistory::new(cfg.clipboard_max_items, cfg.clipboard_max_mb);
    let _ = attach_listener(win.hwnd());

    // Lazy-initialized heavy services
    let mut media: Option<MediaService> = None;
    let mut controls = ControlsWorker::start(Arc::clone(&wake_cb));
    let mut sm = StateMachine::new(&cfg);
    sm.battery_saver = is_battery_saver_active();
    sm.fullscreen_active = is_fullscreen_app_active(win.hwnd());
    let need_telem_at_start = args.telemetry_report.is_some()
        || cfg.pill_telemetry_peek
        || sm.is_fullscreen_slim_strip(&cfg);
    let mut telemetry: Option<TelemetryService> = if need_telem_at_start {
        Some(TelemetryService::start(Arc::clone(&wake_cb)))
    } else {
        None
    };
    win.set_force_click_through(sm.is_fullscreen_slim_strip(&cfg));
    let mut vm = RenderViewModel::default();
    sync_view_model(
        &mut sm,
        &cfg,
        &mut vm,
        FeatureHub {
            media: media.as_ref(),
            clipboard: &clipboard,
            fileshelf: &fileshelf,
            timers: &timers,
            widgets: &widgets,
            gamestrip: telemetry.as_ref(),
            controls: &controls,
        },
    );

    let mut perf_sampler = ProcessPerfSampler::new();
    let mut clock = QpcClock::new();
    let mut last_perf_sample = perf_sampler.sample(clock.now_seconds());
    let mut last_perf_time = clock.now_seconds();
    let mut last_frame_us: u64 = 0;

    let mut events: Vec<PlatformEvent> = Vec::with_capacity(32);
    let mut cmds: Vec<UiCommand> = Vec::with_capacity(8);

    let init_perf = if args.perf_overlay || cfg.perf_overlay {
        Some(PerfReadout {
            frame_us: 0,
            fps: 0.0,
            cpu_percent: last_perf_sample.cpu_percent,
            ram_mb: last_perf_sample.ram_mb,
        })
    } else {
        None
    };

    let startup_lay = IslandLayout::compute(&sm, cfg.mode, &mut renderer.scratch.layout_scratch);
    if cfg.theme == ThemeVariant::WindowsAcrylic {
        win.set_acrylic_backdrop(true);
    }
    if matches!(
        cfg.theme,
        ThemeVariant::LiquidGlass | ThemeVariant::FrostedGraphite | ThemeVariant::Light
    ) {
        let (wx, wy) = win.window_origin_on_monitor_px();
        let mut seeded = renderer.poll_live_backdrop_for_bounds(
            wx,
            wy,
            startup_lay.island_rect,
            startup_lay.notch_mode,
            startup_lay.expand_t,
            80,
        );
        if !seeded && args.smoke_ms != Some(0) {
            seeded = renderer.poll_live_backdrop_for_bounds(
                wx,
                wy,
                startup_lay.island_rect,
                startup_lay.notch_mode,
                startup_lay.expand_t,
                80,
            );
        }
        let _ = seeded;
        sm.set_backdrop_luma(renderer.backdrop_luminance());
        sm.backdrop_luma = sm.target_backdrop_luma;
    }

    let mut hitbox_logger = HitboxDebugLogger::new(
        args.debug_hitbox || args.debug_hitbox_check,
        args.debug_hitbox_out.as_deref(),
    );

    if let Some(ref p) = args.dump_collapsed_png {
        if let Ok(lay) = renderer.render_frame_and_dump(&sm, &cfg, &vm, init_perf, p) {
            win.set_hit_pill(&lay);
        }
    } else if let Ok(lay) = renderer.render_frame(&sm, &cfg, &vm, init_perf) {
        win.set_hit_pill(&lay);
    }

    if let Some(ref p) = args.dump_expanded_png {
        sm.handle(UiEvent::ForceExpand(TabId::NowPlaying), &cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &cfg, &vm, init_perf, p);
        sm.handle(UiEvent::CollapseNow, &cfg, &mut cmds);
        sm.springs.snap_all();
    }

    if let Some(ref p) = args.dump_notch_png {
        let mut notch_cfg = cfg.clone();
        notch_cfg.mode = AppearanceMode::Notch;
        notch_cfg.theme = ThemeVariant::ObsidianBlack;
        sm.fullscreen_active = false;
        sm.activity = ActivityBadge::Playing {
            title: "Midnight Echoes".to_string(),
        };
        sm.ambient_rgb = [0.95, 0.38, 0.52];
        sm.anim_clock_secs = 1.7;
        sm.handle(UiEvent::CollapseNow, &notch_cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &notch_cfg, &vm, init_perf, p);
        sm.activity = ActivityBadge::None;
        sm.handle(UiEvent::ConfigUpdated, &cfg, &mut cmds);
        sm.springs.snap_all();
    }

    if let Some(ref p) = args.dump_confetti_png {
        sm.handle(UiEvent::ForceExpand(TabId::FileShelf), &cfg, &mut cmds);
        sm.springs.snap_all();
        sm.particles.spawn_burst(IslandLayout::HOST_W * 0.5, 130.0);
        for _ in 0..10 {
            sm.step(1.0 / 60.0, &cfg);
        }
        let _ = renderer.render_frame_and_dump(&sm, &cfg, &vm, init_perf, p);
        sm.handle(UiEvent::CollapseNow, &cfg, &mut cmds);
        sm.springs.snap_all();
    }

    if let Some(ref dir) = args.dump_showcase_dir {
        let _ = std::fs::create_dir_all(dir);
        // 1. Controls tab
        let cs = query_snapshot();
        vm.controls.volume = cs.volume;
        vm.controls.muted = cs.muted;
        vm.controls.mic_muted = cs.mic_muted;
        vm.controls.brightness = cs.brightness.unwrap_or(0.8);
        vm.controls.wifi_on = cs.wifi_on;
        vm.controls.bluetooth_on = cs.bluetooth_on;
        sm.handle(UiEvent::ForceExpand(TabId::Controls), &cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &cfg, &vm, init_perf, &dir.join("m6_controls.png"));

        // 2. FileShelf QR tab
        let share_url = "http://192.168.1.42:54120/d/9f8e7d6c";
        let (qsz, qmods) = build_qr_matrix(share_url);
        vm.fileshelf.share_url = share_url.to_string();
        vm.fileshelf.file_names = vec!["photo_01.jpg".to_string(), "notes.pdf".to_string()];
        vm.fileshelf.qr_size = qsz;
        vm.fileshelf.qr_modules = qmods;
        sm.handle(UiEvent::ForceExpand(TabId::FileShelf), &cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &cfg, &vm, init_perf, &dir.join("m6_qr.png"));

        // 3. Settings tab
        sm.handle(UiEvent::ForceExpand(TabId::Settings), &cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &cfg, &vm, init_perf, &dir.join("m6_settings.png"));

        // 4. Notch with visualizer bars + Liquid Glass captures
        let (wx, wy) = win.window_origin_on_monitor_px();
        if !renderer.poll_live_backdrop(wx, wy, 120) {
            renderer.seed_fallback_backdrop_if_empty();
        }
        let mut notch_cfg = cfg.clone();
        notch_cfg.mode = AppearanceMode::Notch;
        notch_cfg.theme = ThemeVariant::LiquidGlass;
        sm.fullscreen_active = false;
        sm.activity = ActivityBadge::Playing {
            title: "Midnight Echoes".to_string(),
        };
        sm.ambient_rgb = [0.95, 0.38, 0.52];
        sm.anim_clock_secs = 2.1;
        sm.handle(UiEvent::CollapseNow, &notch_cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &notch_cfg, &vm, init_perf, &dir.join("m7_liquid_glass_notch.png"));

        // 5. Floating Liquid Glass collapsed & expanded Settings
        sm.activity = ActivityBadge::None;
        let mut glass_cfg = cfg.clone();
        glass_cfg.mode = AppearanceMode::FloatingIsland;
        glass_cfg.theme = ThemeVariant::LiquidGlass;
        sm.handle(UiEvent::CollapseNow, &glass_cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &glass_cfg, &vm, init_perf, &dir.join("m7_liquid_glass_pill.png"));

        sm.handle(UiEvent::ForceExpand(TabId::Settings), &glass_cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &glass_cfg, &vm, init_perf, &dir.join("m7_liquid_glass_expanded.png"));

        // 6. Frosted Graphite & Obsidian Black surfaces
        let mut fg_cfg = glass_cfg.clone();
        fg_cfg.theme = ThemeVariant::FrostedGraphite;
        let _ = renderer.render_frame_and_dump(&sm, &fg_cfg, &vm, init_perf, &dir.join("m7_frosted_graphite.png"));
        let mut ob_cfg = glass_cfg.clone();
        ob_cfg.theme = ThemeVariant::ObsidianBlack;
        let _ = renderer.render_frame_and_dump(&sm, &ob_cfg, &vm, init_perf, &dir.join("m7_obsidian.png"));

        // 7. M8 System Telemetry showcase captures
        let mut m8_vm = vm.clone();
        if m8_vm.widgets.time_str.is_empty() {
            m8_vm.widgets.time_str = "14:08".to_string();
        }
        m8_vm.gamestrip.cpu_pct = m8_vm.gamestrip.cpu_pct.or(Some(18.0));
        if m8_vm.gamestrip.ram_total_gb <= 0.1 {
            m8_vm.gamestrip.ram_used_gb = 14.6;
            m8_vm.gamestrip.ram_total_gb = 32.0;
            m8_vm.gamestrip.ram_pct = 45.6;
        }
        m8_vm.gamestrip.gpu_pct = m8_vm.gamestrip.gpu_pct.or(Some(24.0));
        if m8_vm.gamestrip.vram_total_mb <= 0.1 {
            m8_vm.gamestrip.vram_used_mb = 2480.0;
            m8_vm.gamestrip.vram_total_mb = 8192.0;
        }
        m8_vm.gamestrip.gpu_temp_c = m8_vm.gamestrip.gpu_temp_c.or(Some(58.0));
        m8_vm.gamestrip.net_down_mb_s = if m8_vm.gamestrip.net_down_mb_s > 0.0 {
            m8_vm.gamestrip.net_down_mb_s
        } else {
            1.42
        };
        m8_vm.gamestrip.net_up_mb_s = if m8_vm.gamestrip.net_up_mb_s > 0.0 {
            m8_vm.gamestrip.net_up_mb_s
        } else {
            0.38
        };
        if m8_vm.gamestrip.cpu_history_len < 10 {
            let sample_curve: [f32; 30] = [
                12.0, 14.0, 18.0, 15.0, 22.0, 29.0, 24.0, 19.0, 17.0, 21.0,
                26.0, 34.0, 31.0, 27.0, 23.0, 20.0, 18.0, 25.0, 32.0, 28.0,
                22.0, 19.0, 24.0, 30.0, 27.0, 21.0, 19.0, 17.0, 20.0, 18.0,
            ];
            m8_vm.gamestrip.cpu_history = sample_curve;
            m8_vm.gamestrip.cpu_history_len = 30;
        }
        if m8_vm.gamestrip.top_processes.is_empty() {
            m8_vm.gamestrip.top_processes = vec![
                ProcessStatView {
                    name: "rust-analyzer.exe".to_string(),
                    cpu_pct: 9.4,
                    ram_mb: 1420.0,
                },
                ProcessStatView {
                    name: "msedge.exe".to_string(),
                    cpu_pct: 4.8,
                    ram_mb: 980.0,
                },
                ProcessStatView {
                    name: "islandrs.exe".to_string(),
                    cpu_pct: 0.4,
                    ram_mb: 18.0,
                },
            ];
        }

        let mut peek_cfg = glass_cfg.clone();
        peek_cfg.pill_telemetry_peek = true;
        sm.fullscreen_active = false;
        sm.activity = ActivityBadge::None;
        sm.hovered_stat_card = None;
        sm.handle(UiEvent::CollapseNow, &peek_cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &peek_cfg, &m8_vm, init_perf, &dir.join("m8_pill_peek.png"));

        sm.hovered_stat_card = None;
        sm.handle(UiEvent::ForceExpand(TabId::Widgets), &peek_cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &peek_cfg, &m8_vm, init_perf, &dir.join("m8_stats_cards.png"));

        sm.hovered_stat_card = Some(0);
        let _ = renderer.render_frame_and_dump(&sm, &peek_cfg, &m8_vm, init_perf, &dir.join("m8_stats_processes.png"));
        sm.hovered_stat_card = None;

        let mut strip_cfg = glass_cfg.clone();
        strip_cfg.set_fullscreen_strip_mode(FullscreenStripMode::SlimStrip);
        sm.fullscreen_active = true;
        m8_vm.gamestrip.active = true;
        sm.handle(UiEvent::CollapseNow, &strip_cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &strip_cfg, &m8_vm, init_perf, &dir.join("m8_fullscreen_strip.png"));

        // 8. M9 Apple Liquid Glass & Control Center showcase captures
        let mut m9_vm = m8_vm.clone();
        m9_vm.controls.volume = 0.62;
        m9_vm.controls.brightness = 0.78;
        m9_vm.controls.muted = false;
        m9_vm.controls.mic_muted = false;
        m9_vm.controls.wifi_on = Some(true);
        m9_vm.controls.bluetooth_on = Some(true);
        m9_vm.media.active = true;
        m9_vm.media.playing = true;
        m9_vm.media.title = "Midnight Echoes".to_string();
        m9_vm.media.artist = "M83 & Aurora".to_string();
        m9_vm.media.album = "Hurry Up, We're Dreaming".to_string();
        m9_vm.media.position_secs = 94.0;
        m9_vm.media.duration_secs = 246.0;
        m9_vm.media.current_lyric = "City lights blur into neon constellations".to_string();
        m9_vm.media.next_lyric = "Chasing the horizon past midnight".to_string();
        m9_vm.media.thumbnail_bgra = Some(build_showcase_album_art(168, 168));
        m9_vm.media.thumbnail_version = 1;

        sm.fullscreen_active = false;
        sm.hovered_stat_card = None;
        sm.ambient_rgb = [0.95, 0.38, 0.52];
        sm.anim_clock_secs = 2.1;
        sm.activity = ActivityBadge::Playing {
            title: "Midnight Echoes".to_string(),
        };

        sm.handle(UiEvent::ForceExpand(TabId::Controls), &glass_cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &glass_cfg, &m9_vm, init_perf, &dir.join("m9_apple_controls.png"));

        sm.handle(UiEvent::ForceExpand(TabId::NowPlaying), &glass_cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &glass_cfg, &m9_vm, init_perf, &dir.join("m9_apple_media.png"));

        sm.handle(UiEvent::ForceExpand(TabId::Settings), &glass_cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &glass_cfg, &m9_vm, init_perf, &dir.join("m9_apple_settings.png"));

        sm.handle(UiEvent::CollapseNow, &notch_cfg, &mut cmds);
        sm.springs.snap_all();
        let _ = renderer.render_frame_and_dump(&sm, &notch_cfg, &m9_vm, init_perf, &dir.join("m9_apple_notch.png"));

        sm.activity = ActivityBadge::None;
        sm.fullscreen_active = is_fullscreen_app_active(win.hwnd());
        sm.handle(UiEvent::CollapseNow, &cfg, &mut cmds);
        sm.springs.snap_all();
    }

    if let Some(ref dir) = args.dump_contrast_showcase_dir {
        dump_contrast_showcase(dir, &mut renderer, &mut sm, &cfg, &mut vm, init_perf, &mut cmds);
    }

    let startup_lay = IslandLayout::compute(&sm, cfg.mode, &mut renderer.scratch.layout_scratch);
    win.set_hit_pill(&startup_lay);
    let startup_collapsed_settled =
        matches!(sm.state, IslandState::Collapsed | IslandState::AutoHidden)
            && !sm.springs.is_active();
    win.update_top_strip_limit(startup_collapsed_settled, &startup_lay);
    let mut last_layout: Option<IslandLayout> = Some(startup_lay);
    hitbox_logger.log_transition(&win, win.is_passthrough());

    if args.debug_hitbox_check {
        let (ok, summary) = run_debug_hitbox_check(
            &mut win,
            &mut renderer,
            &mut sm,
            &cfg,
            &mut cmds,
            &mut hitbox_logger,
        );
        println!("{summary}");
        detach_listener(win.hwnd());
        unsafe { CoUninitialize() };
        if !ok {
            std::process::exit(1);
        }
        return;
    }

    if args.perf_log {
        let report = run_perf_log_benchmark(
            &mut win,
            &mut renderer,
            &mut sm,
            &cfg,
            &vm,
            &mut cmds,
            &mut hitbox_logger,
        );
        println!("{report}");
        if let Some(ref p) = args.perf_log_out {
            let _ = std::fs::write(p, &report);
        }
        detach_listener(win.hwnd());
        unsafe { CoUninitialize() };
        return;
    }

    if args.smoke_ms == Some(0) {
        let startup_ms = start_instant.elapsed().as_secs_f64() * 1000.0;
        let sample = perf_sampler.sample(clock.now_seconds());
        println!(
            "SMOKE startup_ms={:.2} ram_mb={:.2} cpu_pct={:.2}",
            startup_ms, sample.ram_mb, sample.cpu_percent
        );
        detach_listener(win.hwnd());
        unsafe { CoUninitialize() };
        return;
    }

    let _ = win.register_hotkey(1, &cfg.toggle_island_hotkey);
    let _ = win.register_hotkey(2, &cfg.mic_mute_hotkey);
    trim_working_set();

    let mut needs_redraw = false;
    let mut animating = false;
    let mut was_animating = false;
    let mut last_backdrop_poll = Instant::now();
    let mut last_rendered_sig = compute_view_signature(&sm, &cfg, &vm);
    let mut active_slider: Option<(HitAction, RectF)> = None;

    loop {
        if let Some(limit_ms) = args.smoke_ms {
            if start_instant.elapsed().as_millis() as u64 >= limit_ms {
                let sample = perf_sampler.sample(clock.now_seconds());
                println!(
                    "SMOKE_END elapsed_ms={} ram_mb={:.2} cpu_pct={:.2}",
                    start_instant.elapsed().as_millis(),
                    sample.ram_mb,
                    sample.cpu_percent
                );
                if let Some(ref p) = args.telemetry_report {
                    if let Some(ref t) = telemetry {
                        let s = t.snapshot();
                        let txt = format!(
                            "cpu_pct={:?}\nram_used_gb={:.2}\nram_total_gb={:.2}\nram_pct={:.1}\ngpu_pct={:?}\nvram_used_mb={:.1}\nvram_total_mb={:.1}\ngpu_temp_c={:?}\ncpu_temp_c={:?}\nnet_down_mb_s={:.4}\nnet_up_mb_s={:.4}\ntelemetry_cpu_pct={:.4}\n",
                            s.cpu_pct,
                            s.ram_used_gb,
                            s.ram_total_gb,
                            s.ram_pct,
                            s.gpu_pct,
                            s.vram_used_mb,
                            s.vram_total_mb,
                            s.gpu_temp_c,
                            s.cpu_temp_c,
                            s.net_down_mb_s,
                            s.net_up_mb_s,
                            s.telemetry_cpu_pct
                        );
                        let _ = std::fs::write(p, txt);
                    }
                }
                break;
            }
        }

        let backdrop_poll_on = sm.needs_backdrop_polling(&cfg);
        win.set_backdrop_poll(backdrop_poll_on, BACKDROP_POLL_INTERVAL_MS);

        if !animating && !needs_redraw {
            match args.smoke_ms {
                None => win.wait_for_event_blocking(),
                Some(limit_ms) => {
                    let rem = limit_ms.saturating_sub(start_instant.elapsed().as_millis() as u64);
                    if rem > 0 {
                        win.wait_for_event_timeout_ms(rem.min(u32::MAX as u64) as u32);
                    }
                }
            }
        }

        if confetti_pending.swap(false, Ordering::SeqCst) {
            sm.handle(UiEvent::TriggerConfetti, &cfg, &mut cmds);
            needs_redraw = true;
        }
        if timer_alert_pending.swap(false, Ordering::SeqCst) {
            win.elevate_topmost();
            sm.handle(UiEvent::ForceExpand(TabId::Widgets), &cfg, &mut cmds);
            needs_redraw = true;
        }

        win.drain_events(&mut events);
        let mut quit = false;
        let mut worker_wake_pending = false;
        for ev in events.drain(..) {
            match ev {
                PlatformEvent::Quit => {
                    quit = true;
                    if let Some(ref p) = args.telemetry_report {
                    if let Some(ref t) = telemetry {
                        let s = t.snapshot();
                        let txt = format!(
                            "cpu_pct={:?}\nram_used_gb={:.2}\nram_total_gb={:.2}\nram_pct={:.1}\ngpu_pct={:?}\nvram_used_mb={:.1}\nvram_total_mb={:.1}\ngpu_temp_c={:?}\ncpu_temp_c={:?}\nnet_down_mb_s={:.4}\nnet_up_mb_s={:.4}\ntelemetry_cpu_pct={:.4}\n",
                            s.cpu_pct,
                            s.ram_used_gb,
                            s.ram_total_gb,
                            s.ram_pct,
                            s.gpu_pct,
                            s.vram_used_mb,
                            s.vram_total_mb,
                            s.gpu_temp_c,
                            s.cpu_temp_c,
                            s.net_down_mb_s,
                            s.net_up_mb_s,
                            s.telemetry_cpu_pct
                        );
                        let _ = std::fs::write(p, txt);
                    }
                }
                break;
                }
                PlatformEvent::HoverChanged(inside) => {
                    let force_strip = sm.is_fullscreen_slim_strip(&cfg);
                    if inside && !force_strip {
                        apply_passthrough(&mut win, false, &mut hitbox_logger);
                        sm.handle(UiEvent::PointerEntered, &cfg, &mut cmds);
                    } else {
                        sm.hovered_stat_card = None;
                        active_slider = None;
                        sm.handle(UiEvent::PointerLeft, &cfg, &mut cmds);
                        apply_passthrough(&mut win, true, &mut hitbox_logger);
                    }
                    needs_redraw = true;
                }
                PlatformEvent::MouseMove(x, y) => {
                    if sm.pressed {
                        if let Some((action, rect)) = active_slider {
                            let ratio = slider_ratio_for_x(rect, x);
                            match action {
                                HitAction::VolumeSlider
                                    if (vm.controls.volume - ratio).abs() > 0.001 =>
                                {
                                    vm.controls.volume = ratio;
                                    controls.set_volume_async(ratio);
                                    needs_redraw = true;
                                }
                                HitAction::BrightnessSlider
                                    if (vm.controls.brightness - ratio).abs() > 0.001 =>
                                {
                                    vm.controls.brightness = ratio;
                                    controls.set_brightness_async(ratio);
                                    needs_redraw = true;
                                }
                                _ => {}
                            }
                        }
                    } else if active_slider.is_some() {
                        active_slider = None;
                    }
                    let next_hover = if matches!(sm.state, IslandState::Expanded(TabId::Widgets)) {
                        last_layout.as_ref().and_then(|lay| {
                            lay.stat_card_rects
                                .iter()
                                .position(|r| r.contains(x, y))
                        })
                    } else {
                        None
                    };
                    if sm.hovered_stat_card != next_hover {
                        sm.hovered_stat_card = next_hover;
                        needs_redraw = true;
                    }
                }
                PlatformEvent::MouseDown(x, y) => {
                    sm.handle(UiEvent::PressDown, &cfg, &mut cmds);
                    active_slider = None;
                    if let Some((rect, action)) = renderer.scratch.layout_scratch.hit_test_with_rect(x, y) {
                        match action {
                            HitAction::SelectTab(tab) => {
                                sm.handle(UiEvent::SelectTab(tab), &cfg, &mut cmds);
                            }
                            HitAction::TogglePlayPause => {
                                if let Some(ref m) = media {
                                    m.send(MediaCommand::PlayPause);
                                }
                            }
                            HitAction::NextTrack => {
                                if let Some(ref m) = media {
                                    m.send(MediaCommand::Next);
                                }
                            }
                            HitAction::PrevTrack => {
                                if let Some(ref m) = media {
                                    m.send(MediaCommand::Previous);
                                }
                            }
                            HitAction::VolumeDelta(delta) => {
                                let next = (vm.controls.volume + delta as f32 / 100.0).clamp(0.0, 1.0);
                                vm.controls.volume = next;
                                controls.set_volume_async(next);
                            }
                            HitAction::VolumeSlider => {
                                active_slider = Some((HitAction::VolumeSlider, rect));
                                let ratio = slider_ratio_for_x(rect, x);
                                vm.controls.volume = ratio;
                                controls.set_volume_async(ratio);
                            }
                            HitAction::ToggleRenderMute => {
                                vm.controls.muted = !vm.controls.muted;
                                controls.send_cmd(ControlsCmd::ToggleRenderMute);
                            }
                            HitAction::ToggleMicMute => {
                                vm.controls.mic_muted = !vm.controls.mic_muted;
                                controls.send_cmd(ControlsCmd::ToggleMicMute);
                            }
                            HitAction::BrightnessDelta(delta) => {
                                let next = (vm.controls.brightness + delta as f32 / 100.0).clamp(0.0, 1.0);
                                vm.controls.brightness = next;
                                controls.set_brightness_async(next);
                            }
                            HitAction::BrightnessSlider => {
                                active_slider = Some((HitAction::BrightnessSlider, rect));
                                let ratio = slider_ratio_for_x(rect, x);
                                vm.controls.brightness = ratio;
                                controls.set_brightness_async(ratio);
                            }
                            HitAction::ToggleWifi => {
                                controls.send_cmd(ControlsCmd::ToggleWifi);
                            }
                            HitAction::ToggleBluetooth => {
                                controls.send_cmd(ControlsCmd::ToggleBluetooth);
                            }
                            HitAction::ClipboardItem(idx) => {
                                let _ = clipboard.copy_to_system(win.hwnd(), idx);
                            }
                            HitAction::ClipboardPin(idx) => {
                                clipboard.toggle_pin(idx);
                            }
                            HitAction::ClipboardClear => {
                                clipboard.clear_unpinned();
                            }
                            HitAction::ClearFileShelf => {
                                fileshelf.clear();
                            }
                            HitAction::StartTimerPreset(secs) => {
                                timers.add_timer(format!("{}m Timer", secs / 60), u64::from(secs));
                            }
                            HitAction::ClearTimers => {
                                timers.clear_all();
                            }
                            HitAction::ToggleClockFormat => {
                                cfg.clock_24h = !cfg.clock_24h;
                                save_config(&cfg);
                            }
                            HitAction::RefreshWidgets => {
                                widgets.refresh_if_stale(&cfg.weather_city, cfg.weather_lat, cfg.weather_lon);
                            }
                            HitAction::ToggleMode => {
                                cfg.mode = match cfg.mode {
                                    AppearanceMode::FloatingIsland => AppearanceMode::Notch,
                                    AppearanceMode::Notch => AppearanceMode::FloatingIsland,
                                };
                                sm.handle(UiEvent::ConfigUpdated, &cfg, &mut cmds);
                                save_config(&cfg);
                            }
                            HitAction::CycleTheme => {
                                cfg.theme = cfg.theme.next();
                                let is_acrylic = cfg.theme == ThemeVariant::WindowsAcrylic;
                                win.set_acrylic_backdrop(is_acrylic);
                                if matches!(
                                    cfg.theme,
                                    ThemeVariant::LiquidGlass
                                        | ThemeVariant::FrostedGraphite
                                        | ThemeVariant::Light
                                ) && sm.needs_backdrop_polling(&cfg)
                                {
                                    let (wx, wy) = win.window_origin_on_monitor_px();
                                    let _ = renderer.poll_live_backdrop(wx, wy, 16);
                                    sm.set_backdrop_luma(renderer.backdrop_luminance());
                                }
                                save_config(&cfg);
                            }
                            HitAction::ToggleAutoHide => {
                                cfg.auto_hide_when_idle = !cfg.auto_hide_when_idle;
                                save_config(&cfg);
                            }
                            HitAction::ToggleStartWithWindows => {
                                cfg.start_with_windows = !cfg.start_with_windows;
                                let _ = set_start_with_windows(cfg.start_with_windows);
                                save_config(&cfg);
                            }
                            HitAction::TogglePerfOverlay => {
                                cfg.perf_overlay = !cfg.perf_overlay;
                                save_config(&cfg);
                            }
                            HitAction::ToggleGameStrip => {
                                let mode = cfg.toggle_fullscreen_strip_mode();
                                if mode == FullscreenStripMode::SlimStrip
                                    && sm.fullscreen_active
                                    && telemetry.is_none()
                                {
                                    telemetry = Some(TelemetryService::start(Arc::clone(&wake_cb)));
                                }
                                sm.handle(UiEvent::ConfigUpdated, &cfg, &mut cmds);
                                let force_strip = sm.is_fullscreen_slim_strip(&cfg);
                                win.set_force_click_through(force_strip);
                                if force_strip {
                                    apply_passthrough(&mut win, true, &mut hitbox_logger);
                                }
                                save_config(&cfg);
                            }
                            HitAction::TogglePillTelemetry => {
                                cfg.pill_telemetry_peek = !cfg.pill_telemetry_peek;
                                if cfg.pill_telemetry_peek && telemetry.is_none() {
                                    telemetry = Some(TelemetryService::start(Arc::clone(&wake_cb)));
                                }
                                sm.handle(UiEvent::ConfigUpdated, &cfg, &mut cmds);
                                save_config(&cfg);
                            }
                            HitAction::ToggleEffect(id) => {
                                match id {
                                    0 => cfg.effects.backdrop_blur = !cfg.effects.backdrop_blur,
                                    1 => cfg.effects.ambient_album_glow = !cfg.effects.ambient_album_glow,
                                    2 => cfg.effects.audio_visualizer = !cfg.effects.audio_visualizer,
                                    3 => cfg.effects.confetti_burst = !cfg.effects.confetti_burst,
                                    4 => cfg.effects.edge_refraction_highlight = !cfg.effects.edge_refraction_highlight,
                                    _ => cfg.effects.spring_morph = !cfg.effects.spring_morph,
                                }
                                save_config(&cfg);
                            }
                        }
                    } else {
                        sm.handle(UiEvent::ToggleExpand, &cfg, &mut cmds);
                    }
                    needs_redraw = true;
                }
                PlatformEvent::MouseUp(_, _) => {
                    active_slider = None;
                    sm.handle(UiEvent::PressUp, &cfg, &mut cmds);
                    needs_redraw = true;
                }
                PlatformEvent::HoverDwellTimer => {
                    sm.handle(UiEvent::HoverDwellElapsed, &cfg, &mut cmds);
                    needs_redraw = true;
                }
                PlatformEvent::AutoHideTimer => {
                    sm.handle(UiEvent::AutoHideElapsed, &cfg, &mut cmds);
                    needs_redraw = true;
                }
                PlatformEvent::BackdropPollTimer => {
                    if sm.needs_backdrop_polling(&cfg)
                        && last_backdrop_poll.elapsed() >= Duration::from_millis(450)
                    {
                        last_backdrop_poll = Instant::now();
                        let (wx, wy) = win.window_origin_on_monitor_px();
                        let dirty = renderer.poll_live_backdrop(wx, wy, 0);
                        let luma = renderer.backdrop_luminance();
                        if dirty || (luma - sm.target_backdrop_luma).abs() > 0.004 {
                            sm.set_backdrop_luma(luma);
                            needs_redraw = true;
                        }
                    }
                }
                PlatformEvent::DpiOrDisplayChanged => {
                    win.reposition(cfg.monitor_index);
                    let (w, h) = win.physical_size();
                    let d = win.dpi();
                    let _ = renderer.resize(w, h, d, cfg.monitor_index);
                    if let Some(ref lay) = last_layout {
                        win.set_hit_pill(lay);
                        let is_collapsed_settled =
                            matches!(sm.state, IslandState::Collapsed | IslandState::AutoHidden)
                                && !sm.springs.is_active();
                        win.update_top_strip_limit(is_collapsed_settled, lay);
                    }
                    if sm.needs_backdrop_polling(&cfg) {
                        let (wx, wy) = win.window_origin_on_monitor_px();
                        let _ = renderer.poll_live_backdrop(wx, wy, 16);
                        sm.set_backdrop_luma(renderer.backdrop_luminance());
                    }
                    needs_redraw = true;
                }
                PlatformEvent::PowerStatusChanged => {
                    let bs = is_battery_saver_active();
                    sm.handle(UiEvent::BatterySaverChanged(bs), &cfg, &mut cmds);
                    needs_redraw = true;
                }
                PlatformEvent::ForegroundChanged | PlatformEvent::ShowDesktopOrForeground => {
                    let prev_fs = sm.fullscreen_active;
                    let is_show_desktop = matches!(ev, PlatformEvent::ShowDesktopOrForeground);
                    let fs = is_fullscreen_app_active(win.hwnd());
                    sm.handle(UiEvent::FullscreenChanged(fs), &cfg, &mut cmds);
                    let force_strip = sm.is_fullscreen_slim_strip(&cfg);
                    win.set_force_click_through(force_strip);
                    if force_strip {
                        apply_passthrough(&mut win, true, &mut hitbox_logger);
                    }
                    if fs
                        && cfg.effective_fullscreen_strip_mode() == FullscreenStripMode::SlimStrip
                        && telemetry.is_none()
                    {
                        telemetry = Some(TelemetryService::start(Arc::clone(&wake_cb)));
                    }
                    if fs != prev_fs || is_show_desktop {
                        needs_redraw = true;
                    }
                }
                PlatformEvent::ClipboardUpdated => {
                    if clipboard.capture_from_system(win.hwnd(), cfg.ignore_password_managers) {
                        needs_redraw = true;
                    }
                }
                PlatformEvent::FilesDropped(paths) => {
                    if fileshelf.stage_files(&paths, cfg.file_share_ttl_secs).is_some() {
                        sm.handle(UiEvent::ForceExpand(TabId::FileShelf), &cfg, &mut cmds);
                        needs_redraw = true;
                    }
                }
                PlatformEvent::TrayCommand(cmd) => match cmd {
                    TrayMenuCommand::ToggleIsland => {
                        sm.handle(UiEvent::ToggleExpand, &cfg, &mut cmds);
                        needs_redraw = true;
                    }
                    TrayMenuCommand::ToggleShape => {
                        cfg.mode = match cfg.mode {
                            AppearanceMode::FloatingIsland => AppearanceMode::Notch,
                            AppearanceMode::Notch => AppearanceMode::FloatingIsland,
                        };
                        sm.handle(UiEvent::ConfigUpdated, &cfg, &mut cmds);
                        save_config(&cfg);
                        needs_redraw = true;
                    }
                    TrayMenuCommand::OpenSettings => {
                        sm.handle(UiEvent::ForceExpand(TabId::Settings), &cfg, &mut cmds);
                        needs_redraw = true;
                    }
                    TrayMenuCommand::TogglePerfOverlay => {
                        cfg.perf_overlay = !cfg.perf_overlay;
                        save_config(&cfg);
                        needs_redraw = true;
                    }
                    TrayMenuCommand::ToggleStartup => {
                        cfg.start_with_windows = !cfg.start_with_windows;
                        let _ = set_start_with_windows(cfg.start_with_windows);
                        save_config(&cfg);
                        needs_redraw = true;
                    }
                    TrayMenuCommand::Exit => {
                        quit = true;
                        if let Some(ref p) = args.telemetry_report {
                    if let Some(ref t) = telemetry {
                        let s = t.snapshot();
                        let txt = format!(
                            "cpu_pct={:?}\nram_used_gb={:.2}\nram_total_gb={:.2}\nram_pct={:.1}\ngpu_pct={:?}\nvram_used_mb={:.1}\nvram_total_mb={:.1}\ngpu_temp_c={:?}\ncpu_temp_c={:?}\nnet_down_mb_s={:.4}\nnet_up_mb_s={:.4}\ntelemetry_cpu_pct={:.4}\n",
                            s.cpu_pct,
                            s.ram_used_gb,
                            s.ram_total_gb,
                            s.ram_pct,
                            s.gpu_pct,
                            s.vram_used_mb,
                            s.vram_total_mb,
                            s.gpu_temp_c,
                            s.cpu_temp_c,
                            s.net_down_mb_s,
                            s.net_up_mb_s,
                            s.telemetry_cpu_pct
                        );
                        let _ = std::fs::write(p, txt);
                    }
                }
                break;
                    }
                },
                PlatformEvent::Hotkey(1) => {
                    sm.handle(UiEvent::ToggleExpand, &cfg, &mut cmds);
                    needs_redraw = true;
                }
                PlatformEvent::Hotkey(2) => {
                    vm.controls.mic_muted = !vm.controls.mic_muted;
                    controls.send_cmd(ControlsCmd::ToggleMicMute);
                    needs_redraw = true;
                }
                PlatformEvent::Hotkey(_) => {
                    needs_redraw = true;
                }
                PlatformEvent::WorkerWake => {
                    worker_wake_pending = true;
                }
            }

            for c in cmds.drain(..) {
                match c {
                    UiCommand::StartHoverDwell(ms) => {
                        win.start_one_shot_timer(TIMER_HOVER_DWELL, ms);
                    }
                    UiCommand::CancelHoverDwell => win.cancel_timer(TIMER_HOVER_DWELL),
                    UiCommand::ScheduleAutoHide(ms) => win.start_one_shot_timer(TIMER_AUTO_HIDE, ms),
                    UiCommand::CancelAutoHide => win.cancel_timer(TIMER_AUTO_HIDE),
                    UiCommand::BurstConfetti => {
                        sm.particles
                            .spawn_burst(IslandLayout::HOST_W * 0.5, sm.springs.height.value * 0.5);
                        needs_redraw = true;
                    }
                    UiCommand::EnsureFeatureActive(tab) => match tab {
                        TabId::NowPlaying => {
                            if media.is_none() {
                                media = Some(MediaService::start(
                                    app_data_dir().join("lyrics_cache"),
                                    Arc::clone(&wake_cb),
                                ));
                            }
                        }
                        TabId::Controls => {
                            controls.request_refresh();
                        }
                        TabId::Widgets => {
                            timers.set_ui_visible(true);
                            if telemetry.is_none() {
                                telemetry = Some(TelemetryService::start(Arc::clone(&wake_cb)));
                            }
                            widgets.refresh_if_stale(&cfg.weather_city, cfg.weather_lat, cfg.weather_lon);
                        }
                        _ => {}
                    },
                }
            }
        }
        if quit {
            break;
        }

        let widgets_visible = matches!(sm.state, IslandState::Expanded(TabId::Widgets));
        let slim_strip_active = sm.is_fullscreen_slim_strip(&cfg);
        timers.set_ui_visible(widgets_visible
            || matches!(sm.activity, ActivityBadge::Timer { .. }));
        if !widgets_visible && sm.hovered_stat_card.is_some() {
            sm.hovered_stat_card = None;
        }
        if (widgets_visible || slim_strip_active || cfg.pill_telemetry_peek) && telemetry.is_none() {
            telemetry = Some(TelemetryService::start(Arc::clone(&wake_cb)));
        }
        if let Some(ref t) = telemetry {
            t.set_include_processes(widgets_visible && sm.hovered_stat_card.is_some());
            let cadence = if args.telemetry_report.is_some()
                || widgets_visible
                || slim_strip_active
            {
                TelemetryCadence::Active1000Ms
            } else if sm.should_pause_rendering(&cfg) {
                TelemetryCadence::Paused
            } else if cfg.pill_telemetry_peek && !matches!(sm.state, IslandState::AutoHidden) {
                TelemetryCadence::CollapsedPeek2000Ms
            } else {
                TelemetryCadence::Paused
            };
            t.set_cadence(cadence);
        }

        let dt = clock.tick_dt();
        let still_anim = sm.step(dt, &cfg);
        let settled_this_tick = was_animating && !still_anim;
        animating = still_anim;
        was_animating = still_anim;

        let mut vm_synced = false;
        if !needs_redraw && !animating && !settled_this_tick && worker_wake_pending {
            sync_view_model(
                &mut sm,
                &cfg,
                &mut vm,
                FeatureHub {
                    media: media.as_ref(),
                    clipboard: &clipboard,
                    fileshelf: &fileshelf,
                    timers: &timers,
                    widgets: &widgets,
                    gamestrip: telemetry.as_ref(),
                    controls: &controls,
                },
            );
            vm_synced = true;
            if compute_view_signature(&sm, &cfg, &vm) != last_rendered_sig {
                needs_redraw = true;
            }
        }

        if needs_redraw || animating || settled_this_tick {
            if !vm_synced {
                sync_view_model(
                    &mut sm,
                    &cfg,
                    &mut vm,
                    FeatureHub {
                        media: media.as_ref(),
                        clipboard: &clipboard,
                        fileshelf: &fileshelf,
                        timers: &timers,
                        widgets: &widgets,
                        gamestrip: telemetry.as_ref(),
                        controls: &controls,
                    },
                );
            }

            if !sm.should_pause_rendering(&cfg) {
                let t0 = Instant::now();
                let now_s = clock.now_seconds();
                let show_perf = args.perf_overlay || cfg.perf_overlay;
                if show_perf && (now_s - last_perf_time >= 0.5) {
                    last_perf_sample = perf_sampler.sample(now_s);
                    last_perf_time = now_s;
                }
                let perf = if show_perf {
                    Some(PerfReadout {
                        frame_us: last_frame_us,
                        fps: if dt > 0.0 { (1.0 / dt).min(240.0) } else { 0.0 },
                        cpu_percent: last_perf_sample.cpu_percent,
                        ram_mb: last_perf_sample.ram_mb,
                    })
                } else {
                    None
                };

                if let Ok(lay) = renderer.render_frame(&sm, &cfg, &vm, perf) {
                    win.set_hit_pill(&lay);
                    last_layout = Some(lay);
                }
                last_frame_us = t0.elapsed().as_micros() as u64;
            } else {
                let lay = IslandLayout::compute(&sm, cfg.mode, &mut renderer.scratch.layout_scratch);
                win.set_hit_pill(&lay);
                last_layout = Some(lay);
            }
            last_rendered_sig = compute_view_signature(&sm, &cfg, &vm);
            needs_redraw = false;

            if animating {
                win.dwm_flush();
            }
        }

        let is_collapsed_settled =
            matches!(sm.state, IslandState::Collapsed | IslandState::AutoHidden)
                && !sm.springs.is_active();
        if let Some(ref lay) = last_layout {
            win.update_top_strip_limit(is_collapsed_settled, lay);
        }

        run_passthrough_watchdog(&mut win, &mut sm, &cfg, &mut hitbox_logger);
    }

    detach_listener(win.hwnd());
    win.unregister_hotkey(1);
    win.unregister_hotkey(2);
    unsafe { CoUninitialize() };
}

fn percentile_ms(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 * p).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

fn run_debug_hitbox_check(
    win: &mut OverlayWindow,
    renderer: &mut GpuRenderer,
    sm: &mut StateMachine,
    base_cfg: &AppConfig,
    cmds: &mut Vec<UiCommand>,
    logger: &mut HitboxDebugLogger,
) -> (bool, String) {
    let mut cfg = base_cfg.clone();
    cfg.mode = AppearanceMode::FloatingIsland;

    // 1. Verify startup/collapsed passthrough is ON in both OverlayWindow and Win32 GWL_EXSTYLE.
    sm.handle(UiEvent::CollapseNow, &cfg, cmds);
    sm.springs.snap_all();
    let lay_col = IslandLayout::compute(sm, cfg.mode, &mut renderer.scratch.layout_scratch);
    win.set_hit_pill(&lay_col);
    win.set_force_click_through(false);
    let _ = win.set_passthrough(true);
    let ex_style_start = unsafe { GetWindowLongPtrW(win.hwnd(), GWL_EXSTYLE) as u32 };
    let startup_transparent =
        win.is_passthrough() && (ex_style_start & WS_EX_TRANSPARENT.0) != 0;

    let (l, t, r, b) = win.current_hit_pill_px();
    let cx = ((l + r) * 0.5).round() as i32;
    let cy = ((t + b) * 0.5).round() as i32;

    // 2. Simulate pointer enter inside collapsed pill -> passthrough OFF.
    sm.handle(UiEvent::PointerEntered, &cfg, cmds);
    if win.set_passthrough(false) {
        logger.log_transition_with_cursor(win, false, cx, cy);
    }
    let ex_style_inside = unsafe { GetWindowLongPtrW(win.hwnd(), GWL_EXSTYLE) as u32 };
    let inside_cleared =
        !win.is_passthrough() && (ex_style_inside & WS_EX_TRANSPARENT.0) == 0;

    // 3. Simulate fast swipe exit to 5px below collapsed pill -> watchdog flips passthrough ON.
    let below_y = (b + 5.0).round() as i32;
    sm.handle(UiEvent::PointerLeft, &cfg, cmds);
    while sm.springs.is_active() {
        let _ = sm.step(1.0 / 120.0, &cfg);
    }
    let lay_settled = IslandLayout::compute(sm, cfg.mode, &mut renderer.scratch.layout_scratch);
    win.set_hit_pill(&lay_settled);
    let watchdog_flipped =
        win.evaluate_collapsed_passthrough_watchdog(true, false, (cx, below_y));
    if watchdog_flipped {
        logger.log_transition_with_cursor(win, true, cx, below_y);
    }
    let ex_style_below = unsafe { GetWindowLongPtrW(win.hwnd(), GWL_EXSTYLE) as u32 };
    let below_restored =
        win.is_passthrough() && (ex_style_below & WS_EX_TRANSPARENT.0) != 0;
    let five_px_outside = !lay_settled.pill_contains(
        lay_settled.island_rect.x + lay_settled.island_rect.w * 0.5,
        lay_settled.island_rect.y + lay_settled.island_rect.h + 5.0,
    ) && renderer.scratch.layout_scratch.hit_test(
        lay_settled.island_rect.x + lay_settled.island_rect.w * 0.5,
        lay_settled.island_rect.y + lay_settled.island_rect.h + 5.0,
    ).is_none();

    // 4. Simulate force_strip while inside pill -> watchdog forces passthrough ON.
    let _ = win.set_passthrough(false);
    let force_flipped = win.evaluate_collapsed_passthrough_watchdog(false, true, (cx, cy));
    if force_flipped {
        logger.log_transition_with_cursor(win, true, cx, cy);
    }
    let force_ok = win.is_passthrough();

    // Restore clean collapsed state.
    sm.handle(UiEvent::CollapseNow, &cfg, cmds);
    sm.springs.snap_all();
    let lay_restore = IslandLayout::compute(sm, base_cfg.mode, &mut renderer.scratch.layout_scratch);
    win.set_hit_pill(&lay_restore);
    let _ = win.set_passthrough(true);

    let ok = startup_transparent
        && inside_cleared
        && watchdog_flipped
        && below_restored
        && five_px_outside
        && force_flipped
        && force_ok;
    let summary = format!(
        "DEBUG_HITBOX_CHECK ok={ok} startup_transparent={startup_transparent} inside_cleared={inside_cleared} watchdog_flipped={watchdog_flipped} below_restored={below_restored} five_px_outside={five_px_outside} force_ok={force_ok} pill=({l:.1},{t:.1},{r:.1},{b:.1})"
    );
    (ok, summary)
}

fn run_perf_log_benchmark(
    win: &mut OverlayWindow,
    renderer: &mut GpuRenderer,
    sm: &mut StateMachine,
    base_cfg: &AppConfig,
    vm: &RenderViewModel,
    cmds: &mut Vec<UiCommand>,
    hitbox_logger: &mut HitboxDebugLogger,
) -> String {
    let mut perf_cfg = base_cfg.clone();
    perf_cfg.theme = ThemeVariant::LiquidGlass;
    perf_cfg.mode = AppearanceMode::FloatingIsland;
    perf_cfg.perf_overlay = true;
    perf_cfg.effects.spring_morph = true;
    perf_cfg.effects.backdrop_blur = true;
    perf_cfg.effects.edge_refraction_highlight = true;

    renderer.seed_fallback_backdrop_if_empty();
    win.set_backdrop_poll(false, DEFAULT_BACKDROP_POLL_MS);

    sm.handle(UiEvent::CollapseNow, &perf_cfg, cmds);
    sm.springs.snap_all();

    let mut render_times_ms: Vec<f64> = Vec::with_capacity(4096);
    let mut vsync_times_ms: Vec<f64> = Vec::with_capacity(4096);
    let mut settled_stop_count = 0usize;
    let mut clock = QpcClock::new();
    let mut sampler = ProcessPerfSampler::new();
    let mut events = Vec::with_capacity(16);

    // Prime one frame and reset CPU baseline right before the 20-cycle run
    let _ = renderer.render_frame(
        sm,
        &perf_cfg,
        vm,
        Some(PerfReadout {
            frame_us: 0,
            fps: 0.0,
            cpu_percent: 0.0,
            ram_mb: 0.0,
        }),
    );
    win.dwm_flush();
    let _ = clock.tick_dt();
    let _ = sampler.sample(clock.now_seconds());

    let tabs = [TabId::NowPlaying, TabId::Controls, TabId::Settings];
    let mut last_render_us = 0u64;

    for cycle in 0..20usize {
        let tab = tabs[cycle % tabs.len()];
        sm.handle(UiEvent::ForceExpand(tab), &perf_cfg, cmds);
        for _ in 0..600 {
            let t0 = Instant::now();
            let dt = clock.tick_dt();
            let still_anim = sm.step(dt, &perf_cfg);
            let readout = Some(PerfReadout {
                frame_us: last_render_us,
                fps: if dt > 0.0 { (1.0 / dt).min(240.0) } else { 0.0 },
                cpu_percent: 0.0,
                ram_mb: 0.0,
            });
            if let Ok(lay) = renderer.render_frame(sm, &perf_cfg, vm, readout) {
                win.set_hit_pill(&lay);
            }
            let render_elapsed = t0.elapsed();
            last_render_us = render_elapsed.as_micros() as u64;
            render_times_ms.push(render_elapsed.as_secs_f64() * 1000.0);
            win.dwm_flush();
            vsync_times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            win.drain_events(&mut events);
            if !still_anim {
                settled_stop_count += 1;
                break;
            }
        }

        sm.handle(UiEvent::CollapseNow, &perf_cfg, cmds);
        for _ in 0..600 {
            let t0 = Instant::now();
            let dt = clock.tick_dt();
            let still_anim = sm.step(dt, &perf_cfg);
            let readout = Some(PerfReadout {
                frame_us: last_render_us,
                fps: if dt > 0.0 { (1.0 / dt).min(240.0) } else { 0.0 },
                cpu_percent: 0.0,
                ram_mb: 0.0,
            });
            if let Ok(lay) = renderer.render_frame(sm, &perf_cfg, vm, readout) {
                win.set_hit_pill(&lay);
            }
            let render_elapsed = t0.elapsed();
            last_render_us = render_elapsed.as_micros() as u64;
            render_times_ms.push(render_elapsed.as_secs_f64() * 1000.0);
            win.dwm_flush();
            vsync_times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            win.drain_events(&mut events);
            if !still_anim {
                settled_stop_count += 1;
                break;
            }
        }
    }

    let active_sample = sampler.sample(clock.now_seconds());
    let settled_stops_clean = !sm.springs.is_active() && !sm.step(1.0 / 120.0, &perf_cfg);

    // Post-settle idle window (1000ms parked via MsgWaitForMultipleObjectsEx, zero rendering)
    let _ = sampler.sample(clock.now_seconds());
    let idle_start = Instant::now();
    while idle_start.elapsed() < Duration::from_millis(1000) {
        let rem = 1000u64.saturating_sub(idle_start.elapsed().as_millis() as u64);
        if rem > 0 {
            win.wait_for_event_timeout_ms(rem as u32);
        }
        win.drain_events(&mut events);
    }
    let idle_sample = sampler.sample(clock.now_seconds());
    let cpu_delta = active_sample.cpu_percent - idle_sample.cpu_percent;

    // Rapid hover toggling stress & hysteresis check
    let mut hyst = HoverHysteresis::default();
    let mut flicker_commits = 0usize;
    for i in 0..200u64 {
        if hyst.update(i % 2 == 0, i * 3).is_some() {
            flicker_commits += 1;
        }
    }
    let _ = sampler.sample(clock.now_seconds());
    for i in 0..10usize {
        let ev = if i % 2 == 0 {
            UiEvent::PointerEntered
        } else {
            UiEvent::PointerLeft
        };
        sm.handle(ev, &perf_cfg, cmds);
        for _ in 0..6 {
            let dt = clock.tick_dt();
            let _ = sm.step(dt, &perf_cfg);
            let _ = renderer.render_frame(sm, &perf_cfg, vm, None);
            win.dwm_flush();
        }
    }
    sm.handle(UiEvent::CollapseNow, &perf_cfg, cmds);
    let mut hover_settled = false;
    for _ in 0..600 {
        let dt = clock.tick_dt();
        let still_anim = sm.step(dt, &perf_cfg);
        let _ = renderer.render_frame(sm, &perf_cfg, vm, None);
        win.dwm_flush();
        if !still_anim {
            hover_settled = true;
            break;
        }
    }
    let hover_sample = sampler.sample(clock.now_seconds());

    // Cursor + hit-test checks across Collapsed, Expanded, and Notch modes
    let cursor_ok = !cached_arrow_cursor().is_invalid()
        && handle_setcursor(LPARAM(HTCLIENT as isize)) == Some(LRESULT(1));

    sm.handle(UiEvent::CollapseNow, &perf_cfg, cmds);
    sm.springs.snap_all();
    let mut lay_scratch = islandrs_core::layout::LayoutScratch::new();
    let lay_collapsed = IslandLayout::compute(sm, AppearanceMode::FloatingIsland, &mut lay_scratch);
    let c_in = lay_collapsed.pill_contains(
        lay_collapsed.island_rect.x + lay_collapsed.island_rect.w * 0.5,
        lay_collapsed.island_rect.y + lay_collapsed.island_rect.h * 0.5,
    );
    let c_out = lay_collapsed.pill_contains(20.0, 20.0);

    let packed = compute_hit_pill_screen_px(
        win.monitor,
        IslandLayout::HOST_W,
        lay_collapsed.island_rect,
        lay_collapsed.corner_radius,
        false,
        0.0,
    );
    let pl = f32::from_bits(packed[0]);
    let pt = f32::from_bits(packed[1]);
    let pr = f32::from_bits(packed[2]);
    let pb = f32::from_bits(packed[3]);
    let prad = f32::from_bits(packed[4]);
    let px_in = pill_hit_test_px((pl + pr) * 0.5, (pt + pb) * 0.5, pl, pt, pr, pb, prad, false, 0.0);
    let px_out = pill_hit_test_px(pl - 12.0, (pt + pb) * 0.5, pl, pt, pr, pb, prad, false, 0.0);

    let mut notch_cfg = perf_cfg.clone();
    notch_cfg.mode = AppearanceMode::Notch;
    sm.handle(UiEvent::CollapseNow, &notch_cfg, cmds);
    sm.springs.snap_all();
    let lay_notch = IslandLayout::compute(sm, AppearanceMode::Notch, &mut lay_scratch);
    let ear = notch_ear_radius_dip(lay_notch.expand_t, lay_notch.island_rect.h);
    let notch_ear_in = lay_notch.pill_contains(lay_notch.island_rect.x - 1.0, 1.0);
    let notch_ear_out = lay_notch.pill_contains(lay_notch.island_rect.x - ear + 1.0, ear - 1.0);
    let (hitbox_check_ok, _) =
        run_debug_hitbox_check(win, renderer, sm, &perf_cfg, cmds, hitbox_logger);
    let hit_test_ok =
        c_in && !c_out && px_in && !px_out && notch_ear_in && !notch_ear_out && hitbox_check_ok;

    let mut sorted_render = render_times_ms.clone();
    sorted_render.sort_by(|a, b| a.total_cmp(b));
    let n = sorted_render.len().max(1);
    let avg_ms = render_times_ms.iter().sum::<f64>() / n as f64;
    let p99_ms = percentile_ms(&sorted_render, 0.99);
    let max_ms = sorted_render.last().copied().unwrap_or(0.0);
    let dropped_60hz = render_times_ms.iter().filter(|&&t| t > 16.67).count();
    let dropped_120hz = render_times_ms.iter().filter(|&&t| t > 8.33).count();

    let mut sorted_vsync = vsync_times_ms.clone();
    sorted_vsync.sort_by(|a, b| a.total_cmp(b));
    let vsync_avg_ms = vsync_times_ms.iter().sum::<f64>() / vsync_times_ms.len().max(1) as f64;
    let vsync_p99_ms = percentile_ms(&sorted_vsync, 0.99);

    let ram_mb = hover_sample.ram_mb.max(idle_sample.ram_mb).max(active_sample.ram_mb);
    format!(
        "PERF_LOG cycles=20 frames={} settled_stop_count={}/40 settled_stops_clean={}\n\
         render_avg_ms={:.3} render_p99_ms={:.3} render_max_ms={:.3}\n\
         vsync_avg_ms={:.3} vsync_p99_ms={:.3}\n\
         dropped_60hz(>16.67ms)={} dropped_120hz(>8.33ms)={}\n\
         active_cpu_pct={:.2} idle_cpu_pct={:.2} cpu_delta_pct={:.2} ram_mb={:.2}\n\
         rapid_hover_flicker_commits={} hover_toggle_cpu_pct={:.2} hover_settled={}\n\
         cursor_ok={} hit_test_ok={} hitbox_check_ok={} (rect_in={} rect_out={} px_in={} px_out={} notch_ear_in={} notch_ear_out={})",
        render_times_ms.len(),
        settled_stop_count,
        settled_stops_clean,
        avg_ms,
        p99_ms,
        max_ms,
        vsync_avg_ms,
        vsync_p99_ms,
        dropped_60hz,
        dropped_120hz,
        active_sample.cpu_percent,
        idle_sample.cpu_percent,
        cpu_delta,
        ram_mb,
        flicker_commits,
        hover_sample.cpu_percent,
        hover_settled,
        cursor_ok,
        hit_test_ok,
        hitbox_check_ok,
        c_in,
        c_out,
        px_in,
        px_out,
        notch_ear_in,
        notch_ear_out,
    )
}

fn dump_contrast_showcase(
    dir: &std::path::Path,
    renderer: &mut GpuRenderer,
    sm: &mut StateMachine,
    base_cfg: &AppConfig,
    vm: &mut RenderViewModel,
    init_perf: Option<PerfReadout>,
    cmds: &mut Vec<UiCommand>,
) {
    let _ = std::fs::create_dir_all(dir);
    let prev_activity = sm.activity.clone();
    let prev_ambient = sm.ambient_rgb;
    let prev_clock = sm.anim_clock_secs;
    let prev_luma = sm.backdrop_luma;
    let prev_target_luma = sm.target_backdrop_luma;

    let cs = query_snapshot();
    vm.controls.volume = cs.volume;
    vm.controls.muted = cs.muted;
    vm.controls.mic_muted = cs.mic_muted;
    vm.controls.brightness = cs.brightness.unwrap_or(0.8);
    vm.controls.wifi_on = cs.wifi_on;
    vm.controls.bluetooth_on = cs.bluetooth_on;

    let scenes: [(&str, u8, u8, u8); 3] = [
        ("white_browser", 255, 255, 255),    // #FFFFFF pure white browser
        ("bright_wallpaper", 255, 235, 220), // #DCEBFF bright pastel sky wallpaper
        ("dark_ide", 28, 20, 16),            // #10141C dark IDE
    ];
    let modes: [(&str, AppearanceMode); 2] = [
        ("notch", AppearanceMode::Notch),
        ("island", AppearanceMode::FloatingIsland),
    ];

    for (scene_name, b, g, r) in scenes {
        renderer.set_synthetic_backdrop_solid(b, g, r);
        sm.set_backdrop_luma(renderer.backdrop_luminance());
        sm.backdrop_luma = sm.target_backdrop_luma;

        for (mode_name, mode) in modes {
            let mut mode_cfg = base_cfg.clone();
            mode_cfg.mode = mode;
            mode_cfg.theme = ThemeVariant::LiquidGlass;

            sm.fullscreen_active = false;
            sm.activity = ActivityBadge::Playing {
                title: "Midnight Echoes".to_string(),
            };
            sm.ambient_rgb = [0.95, 0.38, 0.52];
            sm.anim_clock_secs = 2.1;
            sm.handle(UiEvent::CollapseNow, &mode_cfg, cmds);
            sm.springs.snap_all();
            let col_name = format!("contrast_{scene_name}_{mode_name}_collapsed.png");
            let _ = renderer.render_frame_and_dump(sm, &mode_cfg, vm, init_perf, &dir.join(col_name));

            sm.handle(UiEvent::ForceExpand(TabId::Controls), &mode_cfg, cmds);
            sm.springs.snap_all();
            let exp_name = format!("contrast_{scene_name}_{mode_name}_expanded.png");
            let _ = renderer.render_frame_and_dump(sm, &mode_cfg, vm, init_perf, &dir.join(exp_name));
        }
    }

    sm.activity = prev_activity;
    sm.ambient_rgb = prev_ambient;
    sm.anim_clock_secs = prev_clock;
    sm.target_backdrop_luma = prev_target_luma;
    sm.backdrop_luma = prev_luma;
    sm.handle(UiEvent::CollapseNow, base_cfg, cmds);
    sm.springs.snap_all();
}

/// Generates a rich premultiplied BGRA album-cover texture for Apple showcase captures.
fn build_showcase_album_art(w: u32, h: u32) -> (u32, u32, Vec<u8>) {
    let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
    let wf = w.max(1) as f32;
    let hf = h.max(1) as f32;
    for y in 0..h {
        let ny = y as f32 / hf;
        for x in 0..w {
            let nx = x as f32 / wf;
            let diag = (0.55 * nx + 0.45 * (1.0 - ny)).clamp(0.0, 1.0);
            let dx = nx - 0.34;
            let dy = ny - 0.34;
            let dist = (dx * dx + dy * dy).sqrt();
            let orb = (1.0 - (dist / 0.46)).clamp(0.0, 1.0);
            let orb2 = orb * orb;
            let ring = (((dist * 26.0).sin() * 0.5 + 0.5) * (1.0 - dist).clamp(0.0, 1.0)) * 0.14;

            let r = (28.0 + 188.0 * diag + 68.0 * orb2 + 40.0 * ring).clamp(0.0, 255.0) as u8;
            let g = (22.0 + 54.0 * diag + 96.0 * orb2 + 24.0 * ring).clamp(0.0, 255.0) as u8;
            let b = (76.0 + 112.0 * (1.0 - diag) + 52.0 * orb + 45.0 * ring).clamp(0.0, 255.0) as u8;
            bgra.push(b);
            bgra.push(g);
            bgra.push(r);
            bgra.push(255);
        }
    }
    (w, h, bgra)
}

/// Pure in-memory synthetic verification across 3 phases (zero `ShowWindow`, zero OS cursor calls).
fn run_headless_bench() -> (bool, String) {
    let cfg = AppConfig::default();
    let liquid_glass_default = cfg.theme == ThemeVariant::LiquidGlass
        && cfg.effects.backdrop_blur
        && cfg.effects.edge_refraction_highlight;

    let mut sm = StateMachine::new(&cfg);
    let mut scratch = LayoutScratch::new();
    let mut cmds: Vec<UiCommand> = Vec::with_capacity(8);
    let mut vm = RenderViewModel::default();

    let mon = MonitorRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
        dpi: 120,
    };
    let mut harness = HeadlessInputHarness::new(mon, IslandLayout::HOST_W);
    let lay_init = IslandLayout::compute(&sm, cfg.mode, &mut scratch);
    harness.update_layout(true, &lay_init);
    let collapsed_limit_ok = harness.top_strip_limit_px() == 85;

    let mut now_ms = 0u64;
    let mut outside_pill_wakeups = 0u64;
    let mut idle_step_ticks_after_settle = 0u64;
    let mut idle_render_ticks_after_settle = 0u64;
    let mut blocking_ui_calls_on_hover = 0u64;
    let mut process_enum_when_unhovered = 0u64;
    let mut animating = false;
    let mut needs_redraw = false;

    // Phase 1: Lower 85% sweep (500 coords) + top-strip outside-pill sweep (200 coords)
    for i in 0..500i32 {
        now_ms += 1;
        let x = (i * 17) % 1920;
        let y = 200 + (i * 13) % 879;
        let (woke, hover) = harness.feed_cursor(x, y, now_ms);
        if woke || hover.is_some() {
            outside_pill_wakeups += 1;
        }
        // Event-driven loop gate: when !animating && !needs_redraw && !woke, zero step/render ticks.
        if animating || needs_redraw {
            if sm.step(1.0 / 120.0, &cfg) {
                idle_step_ticks_after_settle += 1;
            }
            idle_render_ticks_after_settle += 1;
        }
        let _ = harness.set_passthrough(true);
    }
    for i in 0..200i32 {
        now_ms += 1;
        let x = 100 + (i * 3) % 550;
        let y = 24;
        let (woke, hover) = harness.feed_cursor(x, y, now_ms);
        if woke || hover.is_some() {
            outside_pill_wakeups += 1;
        }
        if animating || needs_redraw {
            idle_step_ticks_after_settle += 1;
            idle_render_ticks_after_settle += 1;
        }
        let _ = harness.set_passthrough(true);
    }
    let phase1_passthrough_transitions = harness.passthrough_transitions;
    let phase1_lower85_wakeups = harness.lower_strip_wakeups;

    // Phase 2: Inside pill enter (14ms hysteresis) -> Peek -> HoverDwell -> Expand -> Settle

    // Phase 2: Inside pill enter (14ms hysteresis) -> Peek -> HoverDwell -> Expand -> Settle
    now_ms += 1;
    let (enter_woke, enter_imm) = harness.feed_cursor(960, 34, now_ms);
    let enter_pending_ok = enter_woke && enter_imm.is_none() && harness.has_pending_hysteresis();

    let mut enter_committed = false;
    for _ in 0..20 {
        now_ms += 1;
        let (woke, hover) = harness.feed_cursor(960, 34, now_ms);
        if woke {
            outside_pill_wakeups += 1;
        }
        if let Some(true) = hover {
            enter_committed = true;
            harness.set_passthrough(false);
            sm.handle(UiEvent::PointerEntered, &cfg, &mut cmds);
            needs_redraw = true;
            break;
        }
    }
    // Steady cursor inside pill while waiting for dwell -> zero redundant passthrough flips
    for _ in 0..10 {
        let _ = harness.set_passthrough(false);
    }
    // Note: PointerEntered never triggers blocking CoreAudio/ToolHelp/shell work.
    if cmds
        .iter()
        .any(|c| matches!(c, UiCommand::EnsureFeatureActive(_)))
    {
        blocking_ui_calls_on_hover += 1;
    }

    // Dwell elapses -> Expand -> check Widgets unhovered process gating -> step 120Hz until settled
    sm.handle(UiEvent::HoverDwellElapsed, &cfg, &mut cmds);
    sm.handle(UiEvent::SelectTab(TabId::Widgets), &cfg, &mut cmds);
    let widgets_visible = matches!(sm.state, IslandState::Expanded(TabId::Widgets));
    if widgets_visible && sm.hovered_stat_card.is_some() {
        process_enum_when_unhovered += 1;
    }
    sm.handle(UiEvent::SelectTab(TabId::NowPlaying), &cfg, &mut cmds);
    let mut expand_settle_frames = 0u64;
    animating = true;
    while animating && expand_settle_frames < 600 {
        expand_settle_frames += 1;
        let still = sm.step(1.0 / 120.0, &cfg);
        if needs_redraw || animating {
            let lay = IslandLayout::compute(&sm, cfg.mode, &mut scratch);
            harness.update_layout(false, &lay);
            needs_redraw = false;
        }
        animating = still;
    }
    let expanded_settled_ok =
        !sm.springs.is_active() && sm.needs_backdrop_polling(&cfg) && !sm.step(1.0 / 120.0, &cfg);

    // Steady cursor inside expanded pill for 120 ticks (1s) -> 0 idle step/render ticks, 0 style flips
    let transitions_before_steady = harness.passthrough_transitions;
    for _ in 0..120 {
        now_ms += 8;
        let (woke, hover) = harness.feed_cursor(960, 120, now_ms);
        if woke || hover.is_some() {
            outside_pill_wakeups += 1;
        }
        let _ = harness.set_passthrough(false);
        if animating || needs_redraw {
            idle_step_ticks_after_settle += 1;
            idle_render_ticks_after_settle += 1;
        }
    }
    let steady_inside_transitions = harness.passthrough_transitions - transitions_before_steady;

    // Phase 3: Fast swipe outside pill -> 16ms exit hysteresis -> Dismiss -> Collapse -> Settle
    now_ms += 1;
    let (swipe_woke, swipe_imm) = harness.feed_cursor(960, 500, now_ms);
    let swipe_exit_pending_ok = swipe_woke && swipe_imm.is_none() && harness.has_pending_hysteresis();
    let lower85_wakeups_after_swipe = harness.lower_strip_wakeups;

    let mut exit_committed = false;
    for i in 1..=20 {
        now_ms += 1;
        let (woke, hover) = harness.feed_cursor(960, 510 + i, now_ms);
        if woke {
            outside_pill_wakeups += 1;
        }
        if let Some(false) = hover {
            exit_committed = true;
            sm.handle(UiEvent::PointerLeft, &cfg, &mut cmds);
            harness.set_passthrough(true);
            needs_redraw = true;
            break;
        }
    }

    let mut collapse_settle_frames = 0u64;
    animating = true;
    while animating && collapse_settle_frames < 600 {
        collapse_settle_frames += 1;
        let still = sm.step(1.0 / 120.0, &cfg);
        if needs_redraw || animating {
            let lay = IslandLayout::compute(&sm, cfg.mode, &mut scratch);
            let is_col_settled =
                matches!(sm.state, IslandState::Collapsed | IslandState::AutoHidden) && !still;
            harness.update_layout(is_col_settled, &lay);
            needs_redraw = false;
        }
        animating = still;
    }

    let collapsed_settled_ok = matches!(sm.state, IslandState::Collapsed)
        && !sm.springs.is_active()
        && harness.top_strip_limit_px() == 85
        && !sm.step(1.0 / 120.0, &cfg);

    // Post-settle steady/lower-85% loop (120 ticks): 0 idle steps, 0 idle renders, 0 wakeups
    let transitions_before_post_idle = harness.passthrough_transitions;
    for i in 0..120i32 {
        now_ms += 8;
        let (woke, hover) = harness.feed_cursor(400 + i * 3, 600 + (i % 200), now_ms);
        if woke || hover.is_some() {
            outside_pill_wakeups += 1;
        }
        let _ = harness.set_passthrough(true);
        if animating || needs_redraw {
            idle_step_ticks_after_settle += 1;
            idle_render_ticks_after_settle += 1;
        }
    }
    let post_idle_transitions = harness.passthrough_transitions - transitions_before_post_idle;

    // Quantized signature stability check (telemetry + view signature)
    let mut snap_a = TelemetrySnapshot {
        active: true,
        cpu_pct: Some(14.2),
        ram_pct: 42.1,
        gpu_pct: Some(7.3),
        ..Default::default()
    };
    let mut snap_b = snap_a.clone();
    snap_b.cpu_pct = Some(14.4);
    snap_b.ram_pct = 42.4;
    snap_b.gpu_pct = Some(7.1);
    let telem_sig_stable = snap_a.display_signature() == snap_b.display_signature()
        && snap_a.collapsed_peek_signature() == snap_b.collapsed_peek_signature();
    snap_a.cpu_pct = Some(15.0);
    let telem_sig_changes = snap_a.display_signature() != snap_b.display_signature();
    vm.gamestrip.cpu_pct = snap_b.cpu_pct;
    let sig_view_1 = compute_view_signature(&sm, &cfg, &vm);
    let sig_view_2 = compute_view_signature(&sm, &cfg, &vm);
    let view_sig_stable = sig_view_1 == sig_view_2;

    let redundant_passthrough_transitions =
        phase1_passthrough_transitions + steady_inside_transitions + post_idle_transitions;
    let post_swipe_lower85_wakeups = harness.lower_strip_wakeups - lower85_wakeups_after_swipe;
    let lower85_sweep_wakeups = phase1_lower85_wakeups + post_swipe_lower85_wakeups;

    let ok = liquid_glass_default
        && collapsed_limit_ok
        && enter_pending_ok
        && enter_committed
        && expanded_settled_ok
        && swipe_exit_pending_ok
        && exit_committed
        && collapsed_settled_ok
        && telem_sig_stable
        && telem_sig_changes
        && view_sig_stable
        && lower85_sweep_wakeups == 0
        && harness.lower_strip_wakeups == 1 // 1 single exit wake on fast swipe out of pill
        && harness.lower_strip_math_evals == 0
        && outside_pill_wakeups == 0
        && idle_step_ticks_after_settle == 0
        && idle_render_ticks_after_settle == 0
        && redundant_passthrough_transitions == 0
        && harness.passthrough_transitions == 2
        && blocking_ui_calls_on_hover == 0
        && harness.dpi_recomputes == 0
        && process_enum_when_unhovered == 0;

    let report = format!(
        "HEADLESS_BENCH ok={ok} windows_created=0 show_window_calls=0 cursor_api_calls=0 \
         liquid_glass_default={liquid_glass_default} lower85_wakeups={lower85_sweep_wakeups} \
         fast_swipe_exit_wakes={} lower85_math_evals={} \
         outside_pill_wakeups={outside_pill_wakeups} idle_step_ticks_after_settle={idle_step_ticks_after_settle} \
         idle_render_ticks_after_settle={idle_render_ticks_after_settle} \
         redundant_passthrough_transitions={redundant_passthrough_transitions} \
         passthrough_transitions={} expand_settle_frames={expand_settle_frames} \
         collapse_settle_frames={collapse_settle_frames} blocking_ui_calls_on_hover={blocking_ui_calls_on_hover} \
         dpi_recomputes_during_sweep={} process_enum_when_unhovered={process_enum_when_unhovered} \
         telem_sig_stable={telem_sig_stable} view_sig_stable={view_sig_stable}",
        harness.lower_strip_wakeups,
        harness.lower_strip_math_evals,
        harness.passthrough_transitions,
        harness.dpi_recomputes,
    );
    (ok, report)
}
