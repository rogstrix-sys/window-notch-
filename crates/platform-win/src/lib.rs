//! Win32 platform layer: non-activating topmost DComp window, `WS_EX_TRANSPARENT`
//! cross-process click-through, native `WM_NCHITTEST` + `WM_SETCURSOR`, zero-alloc
//! `WH_MOUSE_LL` hover sampling with 14ms/16ms hysteresis, event-driven
//! `MsgWaitForMultipleObjectsEx` loop, DPI/multi-monitor, fullscreen/battery, and metrics.

pub mod cursor_hover;
pub mod desktop;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc, RwLock};
use std::thread::JoinHandle;

use cursor_hover::{cached_arrow_cursor, handle_setcursor, monotonic_ms, HoverHysteresis};
use islandrs_core::layout::{notch_ear_radius_dip, pill_hit_test_px, IslandLayout, RectF};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, COLORREF, FILETIME, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC,
    HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentThreadId, GetProcessTimes, SetEvent,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_SHIFT,
    MOD_WIN,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, SHQueryUserNotificationState, Shell_NotifyIconW,
    HDROP, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CreateIconIndirect, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetAncestor,
    GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowRect, KillTimer,
    MsgWaitForMultipleObjectsEx, PeekMessageW, PostMessageW, PostQuitMessage, PostThreadMessageW,
    RegisterClassExW, SetForegroundWindow, SetLayeredWindowAttributes, SetTimer,
    SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, SetWindowsHookExW, ShowWindow,
    TrackPopupMenuEx, TranslateMessage, UnhookWindowsHookEx, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GWLP_USERDATA, HHOOK, HICON,
    HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, ICONINFO, LWA_ALPHA, MA_NOACTIVATE, MF_STRING, MSG,
    MSLLHOOKSTRUCT, MWMO_INPUTAVAILABLE, PM_NOREMOVE, PM_REMOVE, QS_ALLINPUT, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
    WDA_EXCLUDEFROMCAPTURE, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT, WM_APP, WM_CLIPBOARDUPDATE,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DROPFILES, WM_HOTKEY, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST, WM_POWERBROADCAST,
    WM_QUIT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WM_WINDOWPOSCHANGING, WNDCLASSEXW, WS_CAPTION,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_MAXIMIZE, WS_POPUP,
};

pub const WM_APP_HOVER_CHANGE: u32 = WM_APP + 1;
pub const WM_APP_WAKE: u32 = WM_APP + 2;
pub const WM_APP_TRAY: u32 = WM_APP + 3;
pub const WM_APP_FOREGROUND: u32 = WM_APP + 4;

pub const TIMER_HOVER_DWELL: usize = 1;
pub const TIMER_AUTO_HIDE: usize = 2;
pub const TIMER_BACKDROP_POLL: usize = 3;
pub const TIMER_HOVER_HYSTERESIS: usize = 4;
pub const DEFAULT_BACKDROP_POLL_MS: u32 = 220;
/// Extra vertical slack (in DIPs) added below max expanded canvas height for `WH_MOUSE_LL` prefilter.
pub const TOP_STRIP_PADDING_DIP: f32 = 24.0;

static HOOK_HWND: AtomicIsize = AtomicIsize::new(0);
/// Lock-free atomic pill bounds in screen physical pixels:
/// `[left_bits, top_bits, right_bits, bottom_bits, radius_bits, notch_flag, ear_bits]`.
static HIT_PILL: [AtomicU32; 7] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];
/// Screen-Y limit (`monitor.top + (max_expanded_h + 24px) * scale`) for O(1) `WH_MOUSE_LL` prefilter.
static HIT_TOP_STRIP_LIMIT_PX: AtomicI32 = AtomicI32::new(i32::MAX);
static HIT_INSIDE_RAW: AtomicBool = AtomicBool::new(false);
static HOVER_HOOK_ENABLED: AtomicBool = AtomicBool::new(true);
static FORCE_PASS_THROUGH: AtomicBool = AtomicBool::new(false);
static MONITOR_CACHE: RwLock<Option<Vec<MonitorRect>>> = RwLock::new(None);

/// Computes the physical screen-Y threshold for the fast `WH_MOUSE_LL` top-strip prefilter.
#[inline]
pub fn compute_top_strip_limit_px(monitor: MonitorRect, max_expanded_h_dip: f32) -> i32 {
    monitor.top + ((max_expanded_h_dip + TOP_STRIP_PADDING_DIP) * monitor.scale()).round() as i32
}

/// Returns the current OS cursor position `(x, y)` in screen physical pixels.
#[inline]
pub fn cursor_screen_pos() -> (i32, i32) {
    OverlayWindow::cursor_screen_pos()
}

#[inline]
pub fn compute_hit_pill_screen_px(
    monitor: MonitorRect,
    host_w_dip: f32,
    rect_dip: RectF,
    corner_radius_dip: f32,
    notch_mode: bool,
    ear_radius_dip: f32,
) -> [u32; 7] {
    let scale = monitor.scale();
    let win_w_px = (host_w_dip * scale).round() as i32;
    let win_x = (monitor.left + (monitor.width() - win_w_px) / 2) as f32;
    let win_y = monitor.top as f32;
    [
        (win_x + rect_dip.x * scale).to_bits(),
        (win_y + rect_dip.y * scale).to_bits(),
        (win_x + (rect_dip.x + rect_dip.w) * scale).to_bits(),
        (win_y + (rect_dip.y + rect_dip.h) * scale).to_bits(),
        (corner_radius_dip * scale).to_bits(),
        u32::from(notch_mode),
        (ear_radius_dip * scale).to_bits(),
    ]
}

#[inline]
pub fn hit_pill_contains_packed(x_px: i32, y_px: i32, pill: &[u32; 7]) -> bool {
    let left = f32::from_bits(pill[0]);
    let top = f32::from_bits(pill[1]);
    let right = f32::from_bits(pill[2]);
    let bottom = f32::from_bits(pill[3]);
    let radius = f32::from_bits(pill[4]);
    let notch = pill[5] != 0;
    let ear = f32::from_bits(pill[6]);
    pill_hit_test_px(
        x_px as f32 + 0.5,
        y_px as f32 + 0.5,
        left,
        top,
        right,
        bottom,
        radius,
        notch,
        ear,
    )
}

#[inline]
fn hit_pill_contains_screen_px(x_px: i32, y_px: i32) -> bool {
    let pill = [
        HIT_PILL[0].load(Ordering::Relaxed),
        HIT_PILL[1].load(Ordering::Relaxed),
        HIT_PILL[2].load(Ordering::Relaxed),
        HIT_PILL[3].load(Ordering::Relaxed),
        HIT_PILL[4].load(Ordering::Relaxed),
        HIT_PILL[5].load(Ordering::Relaxed),
        HIT_PILL[6].load(Ordering::Relaxed),
    ];
    hit_pill_contains_packed(x_px, y_px, &pill)
}

/// Pure, zero-Win32 result of evaluating one `(x_px, y_px)` sample through the `WH_MOUSE_LL`
/// top-strip prefilter and `HIT_PILL` geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseHookSampleResult {
    pub short_circuited_lower: bool,
    pub hit_pill_math_evaluated: bool,
    pub raw_inside: bool,
    pub wake_posted: bool,
}

/// Evaluates one raw screen-pixel cursor sample using the exact `WH_MOUSE_LL` fast path.
#[inline]
pub fn eval_mouse_hook_sample(
    x_px: i32,
    y_px: i32,
    top_limit_px: i32,
    pill_packed: &[u32; 7],
    prev_raw_inside: bool,
) -> MouseHookSampleResult {
    if y_px > top_limit_px {
        return MouseHookSampleResult {
            short_circuited_lower: true,
            hit_pill_math_evaluated: false,
            raw_inside: false,
            wake_posted: prev_raw_inside,
        };
    }
    let inside = hit_pill_contains_packed(x_px, y_px, pill_packed);
    MouseHookSampleResult {
        short_circuited_lower: false,
        hit_pill_math_evaluated: true,
        raw_inside: inside,
        wake_posted: inside != prev_raw_inside,
    }
}

/// Headless, zero-window state mirror of `OverlayWindow` input filtering,
/// `HoverHysteresis` (14ms enter / 16ms exit), cached `passthrough_active`,
/// and cached monitor DPI/origin for deterministic synthetic verification.
#[derive(Debug, Clone)]
pub struct HeadlessInputHarness {
    pub monitor: MonitorRect,
    pub host_w_dip: f32,
    top_strip_bottom_dip: f32,
    top_strip_limit_px: i32,
    pill_packed: [u32; 7],
    raw_inside: bool,
    hysteresis: HoverHysteresis,
    passthrough_active: bool,
    pub passthrough_transitions: u64,
    pub redundant_passthrough_calls: u64,
    pub hook_wakeups: u64,
    pub lower_strip_wakeups: u64,
    pub lower_strip_math_evals: u64,
    pub dpi_recomputes: u64,
}

impl HeadlessInputHarness {
    pub fn new(monitor: MonitorRect, host_w_dip: f32) -> Self {
        let top_strip_bottom_dip = IslandLayout::HOST_H;
        let top_strip_limit_px = compute_top_strip_limit_px(monitor, top_strip_bottom_dip);
        Self {
            monitor,
            host_w_dip,
            top_strip_bottom_dip,
            top_strip_limit_px,
            pill_packed: [0; 7],
            raw_inside: false,
            hysteresis: HoverHysteresis::default(),
            passthrough_active: true,
            passthrough_transitions: 0,
            redundant_passthrough_calls: 0,
            hook_wakeups: 0,
            lower_strip_wakeups: 0,
            lower_strip_math_evals: 0,
            dpi_recomputes: 0,
        }
    }

    #[inline]
    pub fn is_passthrough(&self) -> bool {
        self.passthrough_active
    }

    #[inline]
    pub fn top_strip_limit_px(&self) -> i32 {
        self.top_strip_limit_px
    }

    #[inline]
    pub fn has_pending_hysteresis(&self) -> bool {
        self.hysteresis.has_pending()
    }

    pub fn update_layout(&mut self, is_collapsed_settled: bool, lay: &IslandLayout) {
        let ear = if lay.notch_mode {
            notch_ear_radius_dip(lay.expand_t, lay.island_rect.h)
        } else {
            0.0
        };
        self.pill_packed = compute_hit_pill_screen_px(
            self.monitor,
            self.host_w_dip,
            lay.island_rect,
            lay.corner_radius,
            lay.notch_mode,
            ear,
        );
        let bottom_dip = if is_collapsed_settled {
            lay.island_rect.y + lay.island_rect.h
        } else {
            (lay.island_rect.y + lay.island_rect.h).max(322.0)
        };
        if (self.top_strip_bottom_dip - bottom_dip).abs() > 0.25 {
            self.top_strip_bottom_dip = bottom_dip;
            self.top_strip_limit_px = compute_top_strip_limit_px(self.monitor, bottom_dip);
        }
    }

    /// Mirrors `OverlayWindow::set_passthrough`: flips style state ONLY on transition.
    pub fn set_passthrough(&mut self, passthrough: bool) -> bool {
        if self.passthrough_active == passthrough {
            self.redundant_passthrough_calls += 1;
            return false;
        }
        self.passthrough_active = passthrough;
        self.passthrough_transitions += 1;
        true
    }

    /// Mirrors `WM_DPICHANGED` / `WM_DISPLAYCHANGE` monitor cache refresh.
    pub fn on_dpi_or_display_changed(&mut self, monitor: MonitorRect) {
        self.monitor = monitor;
        self.top_strip_limit_px = compute_top_strip_limit_px(monitor, self.top_strip_bottom_dip);
        self.dpi_recomputes += 1;
    }

    /// Feeds one synthetic `(x_px, y_px)` cursor sample at `now_ms`.
    /// Returns `(hook_wake_posted, committed_hover_change)`.
    pub fn feed_cursor(&mut self, x_px: i32, y_px: i32, now_ms: u64) -> (bool, Option<bool>) {
        let sample = eval_mouse_hook_sample(
            x_px,
            y_px,
            self.top_strip_limit_px,
            &self.pill_packed,
            self.raw_inside,
        );
        self.raw_inside = sample.raw_inside;
        if sample.short_circuited_lower {
            if sample.hit_pill_math_evaluated {
                self.lower_strip_math_evals += 1;
            }
            if sample.wake_posted {
                self.lower_strip_wakeups += 1;
                self.hook_wakeups += 1;
                return (true, self.hysteresis.update(false, now_ms));
            }
            return (false, self.hysteresis.poll(now_ms));
        }
        if sample.wake_posted {
            self.hook_wakeups += 1;
            return (true, self.hysteresis.update(sample.raw_inside, now_ms));
        }
        (false, self.hysteresis.poll(now_ms))
    }

    #[inline]
    pub fn poll_hysteresis(&mut self, now_ms: u64) -> Option<bool> {
        self.hysteresis.poll(now_ms)
    }

    pub fn evaluate_watchdog(&mut self, is_collapsed_settled: bool, force_strip: bool, cursor_px: (i32, i32)) -> bool {
        if self.passthrough_active || (!force_strip && (!is_collapsed_settled || self.hysteresis.has_pending())) {
            return false;
        }
        if force_strip || !hit_pill_contains_packed(cursor_px.0, cursor_px.1, &self.pill_packed) {
            self.raw_inside = false;
            self.hysteresis.reset(false);
            return self.set_passthrough(true);
        }
        false
    }
}

unsafe extern "system" fn mouse_ll_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0
        && HOVER_HOOK_ENABLED.load(Ordering::Relaxed)
        && !FORCE_PASS_THROUGH.load(Ordering::Relaxed)
    {
        let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        let top_limit = HIT_TOP_STRIP_LIMIT_PX.load(Ordering::Relaxed);
        // Nanosecond integer prefilter: skip all hit-pill loads & Bezier math in lower 85%+ of screen.
        if ms.pt.y > top_limit {
            if HIT_INSIDE_RAW.load(Ordering::Relaxed) {
                HIT_INSIDE_RAW.store(false, Ordering::Relaxed);
                let raw_hwnd = HOOK_HWND.load(Ordering::Relaxed);
                if raw_hwnd != 0 {
                    let _ = PostMessageW(
                        HWND(raw_hwnd as *mut core::ffi::c_void),
                        WM_APP_HOVER_CHANGE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            return CallNextHookEx(HHOOK::default(), code, wparam, lparam);
        }
        let inside = hit_pill_contains_screen_px(ms.pt.x, ms.pt.y);
        let prev = HIT_INSIDE_RAW.load(Ordering::Relaxed);
        if inside != prev {
            HIT_INSIDE_RAW.store(inside, Ordering::Relaxed);
            let raw_hwnd = HOOK_HWND.load(Ordering::Relaxed);
            if raw_hwnd != 0 {
                let _ = PostMessageW(
                    HWND(raw_hwnd as *mut core::ffi::c_void),
                    WM_APP_HOVER_CHANGE,
                    WPARAM(usize::from(inside)),
                    LPARAM(0),
                );
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

fn spawn_mouse_hook_thread(hinst: HINSTANCE) -> (u32, Option<JoinHandle<()>>) {
    let raw_hinst = hinst.0 as usize;
    let (tx, rx) = mpsc::sync_channel::<u32>(1);
    let handle = std::thread::Builder::new()
        .name("islandrs-mouse-hook".into())
        .spawn(move || unsafe {
            let hinst = HINSTANCE(raw_hinst as *mut core::ffi::c_void);
            let mut msg = MSG::default();
            // Force Windows message queue creation before publishing thread ID for WM_QUIT on Drop.
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll_proc), hinst, 0)
                .unwrap_or_default();
            let tid = GetCurrentThreadId();
            let _ = tx.send(tid);
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
            if !mouse_hook.is_invalid() {
                let _ = UnhookWindowsHookEx(mouse_hook);
            }
        })
        .ok();
    let tid = if handle.is_some() {
        rx.recv().unwrap_or(0)
    } else {
        0
    };
    (tid, handle)
}

#[derive(Debug, Clone, Copy)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub dpi: u32,
}

impl MonitorRect {
    pub fn width(self) -> i32 {
        self.right - self.left
    }

    pub fn height(self) -> i32 {
        self.bottom - self.top
    }

    pub fn scale(self) -> f32 {
        self.dpi as f32 / 96.0
    }
}

pub fn enumerate_monitors() -> Vec<MonitorRect> {
    unsafe extern "system" fn enum_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<MonitorRect>);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut mi as *mut _ as *mut MONITORINFO).as_bool() {
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            let r = mi.monitorInfo.rcMonitor;
            list.push(MonitorRect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
                dpi: dpi_x,
            });
        }
        BOOL(1)
    }

    let mut list = Vec::with_capacity(4);
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_proc),
            LPARAM(&mut list as *mut _ as isize),
        );
    }
    if list.is_empty() {
        list.push(MonitorRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
            dpi: 96,
        });
    }
    list
}

/// Invalidates the cached monitor rects (called on `WM_DPICHANGED` / `WM_DISPLAYCHANGE`).
pub fn invalidate_monitor_cache() {
    if let Ok(mut guard) = MONITOR_CACHE.write() {
        *guard = None;
    }
}

fn with_cached_monitors<R>(f: impl FnOnce(&[MonitorRect]) -> R) -> R {
    if let Ok(guard) = MONITOR_CACHE.read() {
        if let Some(ref list) = *guard {
            return f(list);
        }
    }
    let list = enumerate_monitors();
    let res = f(&list);
    if let Ok(mut guard) = MONITOR_CACHE.write() {
        *guard = Some(list);
    }
    res
}

fn monitor_rect_from_hwnd(hwnd: HWND) -> Option<MonitorRect> {
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if hmon.is_invalid() {
            return None;
        }
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(hmon, &mut mi as *mut _ as *mut MONITORINFO).as_bool() {
            return None;
        }
        let win_dpi = GetDpiForWindow(hwnd);
        let dpi = if win_dpi >= 48 {
            win_dpi
        } else {
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            dpi_x.max(48)
        };
        let r = mi.monitorInfo.rcMonitor;
        Some(MonitorRect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
            dpi,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuCommand {
    ToggleIsland = 1001,
    OpenSettings = 1002,
    TogglePerfOverlay = 1003,
    ToggleStartup = 1004,
    Exit = 1005,
    ToggleShape = 1006,
}

#[derive(Debug, Clone)]
pub enum PlatformEvent {
    HoverChanged(bool),
    MouseMove(f32, f32),
    MouseDown(f32, f32),
    MouseUp(f32, f32),
    HoverDwellTimer,
    AutoHideTimer,
    BackdropPollTimer,
    DpiOrDisplayChanged,
    PowerStatusChanged,
    ForegroundChanged,
    ShowDesktopOrForeground,
    ClipboardUpdated,
    FilesDropped(Vec<PathBuf>),
    TrayCommand(TrayMenuCommand),
    Hotkey(i32),
    WorkerWake,
    Quit,
}

unsafe extern "system" fn fg_winevent_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    event_hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if event != EVENT_SYSTEM_FOREGROUND && event != EVENT_SYSTEM_MINIMIZEEND {
        return;
    }
    let raw_hwnd = HOOK_HWND.load(Ordering::Relaxed);
    if raw_hwnd != 0 {
        let _ = PostMessageW(
            HWND(raw_hwnd as *mut core::ffi::c_void),
            WM_APP_FOREGROUND,
            WPARAM(event as usize),
            LPARAM(event_hwnd.0 as isize),
        );
    }
}

#[derive(Default)]
struct WindowShared {
    events: Vec<PlatformEvent>,
    scale: f32,
    hover_hysteresis: HoverHysteresis,
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowShared;

    match msg {
        WM_WINDOWPOSCHANGING => {
            desktop::handle_windowposchanging(hwnd, lparam);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => {
            if FORCE_PASS_THROUGH.load(Ordering::Relaxed) {
                return LRESULT(HTTRANSPARENT as isize);
            }
            let x_px = (lparam.0 & 0xFFFF) as i16 as i32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if hit_pill_contains_screen_px(x_px, y_px) {
                LRESULT(HTCLIENT as isize)
            } else {
                LRESULT(HTTRANSPARENT as isize)
            }
        }
        WM_SETCURSOR => {
            if let Some(res) = handle_setcursor(lparam) {
                res
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_APP_HOVER_CHANGE => {
            if !ptr.is_null() {
                let raw_inside = wparam.0 != 0;
                let now = monotonic_ms();
                let shared = &mut *ptr;
                if let Some(committed) = shared.hover_hysteresis.update(raw_inside, now) {
                    let _ = KillTimer(hwnd, TIMER_HOVER_HYSTERESIS);
                    shared.events.push(PlatformEvent::HoverChanged(committed));
                } else if let Some(rem) = shared.hover_hysteresis.remaining_ms(now) {
                    let _ = SetTimer(hwnd, TIMER_HOVER_HYSTERESIS, (rem as u32).max(1), None);
                } else {
                    let _ = KillTimer(hwnd, TIMER_HOVER_HYSTERESIS);
                }
            }
            LRESULT(0)
        }
        WM_APP_WAKE => {
            if !ptr.is_null() {
                (*ptr).events.push(PlatformEvent::WorkerWake);
            }
            LRESULT(0)
        }
        WM_APP_FOREGROUND => {
            let event = wparam.0 as u32;
            let event_hwnd = HWND(lparam.0 as *mut core::ffi::c_void);
            let fg = GetForegroundWindow();
            let is_shell = desktop::is_shell_or_desktop_window(event_hwnd)
                || desktop::is_shell_or_desktop_window(fg);
            let is_show_desktop = event == EVENT_SYSTEM_MINIMIZEEND || is_shell;
            if is_show_desktop {
                desktop::reassert_topmost_no_resize(hwnd);
            }
            if !ptr.is_null() {
                (*ptr).events.push(if is_show_desktop {
                    PlatformEvent::ShowDesktopOrForeground
                } else {
                    PlatformEvent::ForegroundChanged
                });
            }
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE => {
            if !ptr.is_null() {
                (*ptr).events.push(PlatformEvent::ClipboardUpdated);
            }
            LRESULT(0)
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut core::ffi::c_void);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            let mut paths = Vec::with_capacity(count as usize);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len > 0 {
                    let mut buf = vec![0u16; len as usize + 1];
                    let n = DragQueryFileW(hdrop, i, Some(&mut buf));
                    if n > 0 {
                        let s = String::from_utf16_lossy(&buf[..n as usize]);
                        paths.push(PathBuf::from(s));
                    }
                }
            }
            DragFinish(hdrop);
            if !ptr.is_null() && !paths.is_empty() {
                (*ptr).events.push(PlatformEvent::FilesDropped(paths));
            }
            LRESULT(0)
        }
        WM_APP_TRAY => {
            let sub = lparam.0 as u32;
            if sub == WM_LBUTTONDBLCLK {
                if !ptr.is_null() {
                    (*ptr)
                        .events
                        .push(PlatformEvent::TrayCommand(TrayMenuCommand::ToggleIsland));
                }
            } else if sub == WM_RBUTTONUP {
                if let Some(cmd) = show_tray_menu(hwnd) {
                    if !ptr.is_null() {
                        (*ptr).events.push(PlatformEvent::TrayCommand(cmd));
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let scale = (*ptr).scale.max(0.5);
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                (*ptr).events.push(PlatformEvent::MouseMove(x, y));
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let scale = (*ptr).scale.max(0.5);
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                (*ptr).events.push(PlatformEvent::MouseDown(x, y));
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if !ptr.is_null() {
                let scale = (*ptr).scale.max(0.5);
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                (*ptr).events.push(PlatformEvent::MouseUp(x, y));
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 != TIMER_BACKDROP_POLL {
                let _ = KillTimer(hwnd, wparam.0);
            }
            if !ptr.is_null() {
                let shared = &mut *ptr;
                match wparam.0 {
                    TIMER_HOVER_DWELL => shared.events.push(PlatformEvent::HoverDwellTimer),
                    TIMER_AUTO_HIDE => shared.events.push(PlatformEvent::AutoHideTimer),
                    TIMER_BACKDROP_POLL => shared.events.push(PlatformEvent::BackdropPollTimer),
                    TIMER_HOVER_HYSTERESIS => {
                        let now = monotonic_ms();
                        if let Some(committed) = shared.hover_hysteresis.poll(now) {
                            shared.events.push(PlatformEvent::HoverChanged(committed));
                        } else if let Some(rem) = shared.hover_hysteresis.remaining_ms(now) {
                            let _ =
                                SetTimer(hwnd, TIMER_HOVER_HYSTERESIS, (rem as u32).max(1), None);
                        }
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            invalidate_monitor_cache();
            if !ptr.is_null() {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                if new_dpi >= 48 {
                    (*ptr).scale = (new_dpi as f32 / 96.0).max(0.5);
                }
                (*ptr).events.push(PlatformEvent::DpiOrDisplayChanged);
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            invalidate_monitor_cache();
            if !ptr.is_null() {
                (*ptr).events.push(PlatformEvent::DpiOrDisplayChanged);
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if !ptr.is_null() {
                (*ptr).events.push(PlatformEvent::PowerStatusChanged);
            }
            LRESULT(1)
        }
        WM_HOTKEY => {
            if !ptr.is_null() {
                (*ptr).events.push(PlatformEvent::Hotkey(wparam.0 as i32));
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub struct WakeSignal {
    handle: windows::Win32::Foundation::HANDLE,
}

unsafe impl Send for WakeSignal {}
unsafe impl Sync for WakeSignal {}

impl WakeSignal {
    pub fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.handle);
        }
    }
}

impl Clone for WakeSignal {
    fn clone(&self) -> Self {
        Self {
            handle: self.handle,
        }
    }
}

pub struct OverlayWindow {
    hwnd: HWND,
    mouse_hook_tid: u32,
    mouse_hook_thread: Option<JoinHandle<()>>,
    fg_hook: HWINEVENTHOOK,
    minimize_end_hook: HWINEVENTHOOK,
    tray_icon: Option<HICON>,
    wake_event: windows::Win32::Foundation::HANDLE,
    shared: Box<WindowShared>,
    pub monitor: MonitorRect,
    pub host_w_dip: f32,
    pub host_h_dip: f32,
    top_strip_bottom_dip: f32,
    passthrough_active: bool,
    acrylic_active: bool,
    backdrop_timer_active: bool,
    backdrop_timer_interval_ms: u32,
}

impl OverlayWindow {
    pub fn create(monitor_index: usize, host_w_dip: f32, host_h_dip: f32) -> windows::core::Result<Self> {
        Self::create_inner(monitor_index, host_w_dip, host_h_dip, false)
    }

    #[cfg(test)]
    fn create_unshown_for_test(
        monitor_index: usize,
        host_w_dip: f32,
        host_h_dip: f32,
    ) -> windows::core::Result<Self> {
        Self::create_inner(monitor_index, host_w_dip, host_h_dip, true)
    }

    fn create_inner(
        monitor_index: usize,
        host_w_dip: f32,
        host_h_dip: f32,
        headless_test: bool,
    ) -> windows::core::Result<Self> {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
            let class_name = w!("IslandRS_OverlayClass");

            let arrow_cursor = cached_arrow_cursor();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinst,
                hCursor: arrow_cursor,
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let monitor = with_cached_monitors(|monitors| {
                monitors
                    .get(monitor_index)
                    .copied()
                    .unwrap_or(monitors[0])
            });
            let scale = monitor.scale();
            let w_px = (host_w_dip * scale).round() as i32;
            let h_px = (host_h_dip * scale).round() as i32;
            let x_px = monitor.left + (monitor.width() - w_px) / 2;
            let y_px = monitor.top;

            // Default WS_EX_LAYERED | WS_EX_TRANSPARENT ON for true cross-process click-through
            // across the 640x380 host HWND (WS_EX_TRANSPARENT alone only applies intra-thread on Windows);
            // SetLayeredWindowAttributes(..., 255, LWA_ALPHA) keeps DComp visuals opaque while allowing
            // set_passthrough to flip ONLY WS_EX_TRANSPARENT when WH_MOUSE_LL enters HIT_PILL.
            let ex_style = WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_TOPMOST
                | WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT;

            let hwnd = CreateWindowExW(
                ex_style,
                class_name,
                w!("IslandRS"),
                WS_POPUP,
                x_px,
                y_px,
                w_px,
                h_px,
                None,
                None,
                hinst,
                None,
            )?;
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);

            let mut shared = Box::new(WindowShared {
                events: Vec::with_capacity(32),
                scale,
                hover_hysteresis: HoverHysteresis::default(),
            });
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                &mut *shared as *mut WindowShared as isize,
            );

            HOOK_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
            HIT_INSIDE_RAW.store(false, Ordering::SeqCst);
            HOVER_HOOK_ENABLED.store(true, Ordering::SeqCst);
            FORCE_PASS_THROUGH.store(false, Ordering::SeqCst);
            let (mouse_hook_tid, mouse_hook_thread) = spawn_mouse_hook_thread(hinst);
            let fg_hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(fg_winevent_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            let minimize_end_hook = SetWinEventHook(
                EVENT_SYSTEM_MINIMIZEEND,
                EVENT_SYSTEM_MINIMIZEEND,
                None,
                Some(fg_winevent_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            DragAcceptFiles(hwnd, true);
            // Exclude island window itself from DXGI Desktop Duplication / WGC to avoid feedback loops
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

            let tray_icon = if headless_test {
                None
            } else {
                add_tray_icon(hwnd)
            };
            let wake_event = CreateEventW(None, false, false, None)?;
            if !headless_test {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }

            let mut win = Self {
                hwnd,
                mouse_hook_tid,
                mouse_hook_thread,
                fg_hook,
                minimize_end_hook,
                tray_icon,
                wake_event,
                shared,
                monitor,
                host_w_dip,
                host_h_dip,
                top_strip_bottom_dip: host_h_dip,
                passthrough_active: true,
                acrylic_active: false,
                backdrop_timer_active: false,
                backdrop_timer_interval_ms: 0,
            };
            win.sync_monitor_from_hwnd();
            Ok(win)
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn wake_signal(&self) -> WakeSignal {
        WakeSignal {
            handle: self.wake_event,
        }
    }

    pub fn physical_size(&self) -> (u32, u32) {
        let s = self.monitor.scale();
        (
            (self.host_w_dip * s).round().max(1.0) as u32,
            (self.host_h_dip * s).round().max(1.0) as u32,
        )
    }

    pub fn window_origin_on_monitor_px(&self) -> (i32, i32) {
        let s = self.monitor.scale();
        let w_px = (self.host_w_dip * s).round() as i32;
        ((self.monitor.width() - w_px) / 2, 0)
    }

    pub fn set_acrylic_backdrop(&mut self, enable: bool) {
        if self.acrylic_active == enable {
            return;
        }
        self.acrylic_active = enable;
        apply_window_backdrop(self.hwnd, enable);
    }

    pub fn set_backdrop_poll(&mut self, enable: bool, interval_ms: u32) {
        let effective_ms = if interval_ms == 0 {
            DEFAULT_BACKDROP_POLL_MS
        } else {
            interval_ms.clamp(200, 1000)
        };
        if self.backdrop_timer_active == enable
            && (!enable || self.backdrop_timer_interval_ms == effective_ms)
        {
            return;
        }
        self.backdrop_timer_active = enable;
        self.backdrop_timer_interval_ms = if enable { effective_ms } else { 0 };
        unsafe {
            if enable {
                let _ = SetTimer(self.hwnd, TIMER_BACKDROP_POLL, effective_ms, None);
            } else {
                let _ = KillTimer(self.hwnd, TIMER_BACKDROP_POLL);
            }
        }
    }

    #[inline]
    pub fn dpi(&self) -> f32 {
        self.monitor.dpi as f32
    }

    /// Synchronizes `self.monitor`, DPI scale, and the `WH_MOUSE_LL` top-strip prefilter
    /// from the live HWND using `MonitorFromWindow` and `GetDpiForWindow`.
    pub fn sync_monitor_from_hwnd(&mut self) {
        if let Some(mon) = monitor_rect_from_hwnd(self.hwnd) {
            self.monitor = mon;
            self.shared.scale = mon.scale();
        }
        HIT_TOP_STRIP_LIMIT_PX.store(
            compute_top_strip_limit_px(self.monitor, self.top_strip_bottom_dip),
            Ordering::Relaxed,
        );
    }

    /// Dynamically updates the `WH_MOUSE_LL` top-strip prefilter (`HIT_TOP_STRIP_LIMIT_PX`):
    /// `collapsed_bottom + 24px` when settled collapsed/autohidden vs
    /// `max_expanded_bottom + 24px` when peeking/expanded/animating.
    pub fn update_top_strip_limit(&mut self, is_collapsed_settled: bool, lay: &IslandLayout) {
        let bottom_dip = if is_collapsed_settled {
            lay.island_rect.y + lay.island_rect.h
        } else {
            (lay.island_rect.y + lay.island_rect.h).max(322.0)
        };
        if (self.top_strip_bottom_dip - bottom_dip).abs() > 0.25 {
            self.top_strip_bottom_dip = bottom_dip;
            HIT_TOP_STRIP_LIMIT_PX.store(
                compute_top_strip_limit_px(self.monitor, bottom_dip),
                Ordering::Relaxed,
            );
        }
    }

    /// Returns current `HIT_TOP_STRIP_LIMIT_PX` in screen physical pixels.
    #[inline]
    pub fn current_top_strip_limit_px(&self) -> i32 {
        HIT_TOP_STRIP_LIMIT_PX.load(Ordering::Relaxed)
    }

    /// Toggles ONLY `GWL_EXSTYLE` `WS_EX_TRANSPARENT` via `SetWindowLongPtrW` when
    /// `self.passthrough_active != passthrough`. Returns `true` if state changed.
    pub fn set_passthrough(&mut self, passthrough: bool) -> bool {
        if self.passthrough_active == passthrough {
            return false;
        }
        unsafe {
            let current = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            let next = if passthrough {
                current | WS_EX_TRANSPARENT.0
            } else {
                current & !WS_EX_TRANSPARENT.0
            };
            if next != current {
                SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, next as isize);
            }
        }
        self.passthrough_active = passthrough;
        true
    }

    /// Returns `true` when OS-level `WS_EX_TRANSPARENT` click-through is currently active.
    #[inline]
    pub fn is_passthrough(&self) -> bool {
        self.passthrough_active
    }

    /// Returns the current atomic `HIT_PILL` bounding box `(left, top, right, bottom)` in screen pixels.
    #[inline]
    pub fn current_hit_pill_px(&self) -> (f32, f32, f32, f32) {
        (
            f32::from_bits(HIT_PILL[0].load(Ordering::Relaxed)),
            f32::from_bits(HIT_PILL[1].load(Ordering::Relaxed)),
            f32::from_bits(HIT_PILL[2].load(Ordering::Relaxed)),
            f32::from_bits(HIT_PILL[3].load(Ordering::Relaxed)),
        )
    }

    /// Returns the current OS cursor position `(x, y)` in screen physical pixels.
    #[inline]
    pub fn cursor_screen_pos() -> (i32, i32) {
        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_ok() {
                return (pt.x, pt.y);
            }
        }
        (0, 0)
    }

    /// Returns `true` when `HoverHysteresis` has an active enter/exit debounce timer pending.
    #[inline]
    pub fn has_pending_hover_hysteresis(&self) -> bool {
        self.shared.hover_hysteresis.has_pending()
    }

    /// Fail-safe watchdog asserting `WS_EX_TRANSPARENT` ON whenever `force_strip` is active
    /// or `is_settled_collapsed` is true (with no pending `HoverHysteresis` transition)
    /// and `GetCursorPos` is outside `HIT_PILL`.
    /// Returns `true` if passthrough state flipped to ON.
    pub fn ensure_collapsed_passthrough_watchdog(
        &mut self,
        is_settled_collapsed: bool,
        force_strip: bool,
    ) -> bool {
        if self.passthrough_active {
            return false;
        }
        if force_strip {
            return self.evaluate_collapsed_passthrough_watchdog(false, true, (0, 0));
        }
        if !is_settled_collapsed || self.shared.hover_hysteresis.has_pending() {
            return false;
        }
        let cursor = Self::cursor_screen_pos();
        self.evaluate_collapsed_passthrough_watchdog(true, false, cursor)
    }

    /// Evaluates the collapsed passthrough watchdog against an explicit screen-pixel cursor coordinate.
    pub fn evaluate_collapsed_passthrough_watchdog(
        &mut self,
        is_collapsed_or_dismissing: bool,
        force_strip: bool,
        cursor_px: (i32, i32),
    ) -> bool {
        if force_strip
            || (is_collapsed_or_dismissing && !hit_pill_contains_screen_px(cursor_px.0, cursor_px.1))
        {
            HIT_INSIDE_RAW.store(false, Ordering::Relaxed);
            self.shared.hover_hysteresis.reset(false);
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_HOVER_HYSTERESIS);
            }
            return self.set_passthrough(true);
        }
        false
    }

    /// Repositions and resizes the static canvas HWND solely in response to `WM_DPICHANGED` / `WM_DISPLAYCHANGE`.
    pub fn reposition(&mut self, monitor_index: usize) {
        invalidate_monitor_cache();
        let monitor = with_cached_monitors(|monitors| {
            monitors
                .get(monitor_index)
                .copied()
                .unwrap_or(monitors[0])
        });
        self.monitor = monitor;
        let scale = monitor.scale();
        self.shared.scale = scale;
        let w_px = (self.host_w_dip * scale).round() as i32;
        let h_px = (self.host_h_dip * scale).round() as i32;
        let x_px = monitor.left + (monitor.width() - w_px) / 2;
        let y_px = monitor.top;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                x_px,
                y_px,
                w_px,
                h_px,
                SWP_NOACTIVATE,
            );
        }
        self.sync_monitor_from_hwnd();
    }

    /// Updates the lock-free atomic `HIT_PILL` bounds (used by `WM_NCHITTEST` and `WH_MOUSE_LL`)
    /// only when any geometric parameter changes.
    pub fn set_hit_pill(&self, lay: &IslandLayout) {
        let ear = if lay.notch_mode {
            notch_ear_radius_dip(lay.expand_t, lay.island_rect.h)
        } else {
            0.0
        };
        self.set_hit_pill_dip(lay.island_rect, lay.corner_radius, lay.notch_mode, ear);
    }

    /// Updates the lock-free atomic `HIT_PILL` bounds from explicit DIP pill parameters.
    pub fn set_hit_pill_dip(
        &self,
        rect: RectF,
        corner_radius_dip: f32,
        notch_mode: bool,
        ear_radius_dip: f32,
    ) {
        let next = compute_hit_pill_screen_px(
            self.monitor,
            self.host_w_dip,
            rect,
            corner_radius_dip,
            notch_mode,
            ear_radius_dip,
        );
        for (slot, val) in HIT_PILL.iter().zip(next.iter()) {
            if slot.load(Ordering::Relaxed) != *val {
                slot.store(*val, Ordering::Relaxed);
            }
        }
    }

    /// Updates `HIT_PILL` from a bounding rectangle using pill-half-height corner rounding.
    pub fn set_hit_rect_dip(&self, rect: RectF) {
        self.set_hit_pill_dip(rect, (rect.h * 0.5).min(24.0), false, 0.0);
    }

    /// Forces strict click-through (`WM_NCHITTEST` -> `HTTRANSPARENT`, hover hook ignored)
    /// when non-interactive fullscreen Game Strip (`SlimStrip`) is active.
    pub fn set_force_click_through(&self, force: bool) {
        let prev = FORCE_PASS_THROUGH.swap(force, Ordering::Relaxed);
        if force && !prev {
            HIT_INSIDE_RAW.store(false, Ordering::Relaxed);
        }
    }

    pub fn elevate_topmost(&self) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    pub fn start_one_shot_timer(&self, id: usize, delay_ms: u32) {
        unsafe {
            let _ = SetTimer(self.hwnd, id, delay_ms.max(10), None);
        }
    }

    pub fn cancel_timer(&self, id: usize) {
        unsafe {
            let _ = KillTimer(self.hwnd, id);
        }
    }

    /// Blocks completely with 0% CPU until a Win32 message or worker wake event arrives.
    pub fn wait_for_event_blocking(&self) {
        self.wait_for_event_timeout_ms(u32::MAX);
    }

    pub fn wait_for_event_timeout_ms(&self, timeout_ms: u32) {
        unsafe {
            let handles = [self.wake_event];
            let _ = MsgWaitForMultipleObjectsEx(
                Some(&handles),
                timeout_ms,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
        }
    }

    pub fn drain_events(&mut self, out: &mut Vec<PlatformEvent>) {
        out.clear();
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    out.push(PlatformEvent::Quit);
                } else {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        out.append(&mut self.shared.events);
    }

    pub fn dwm_flush(&self) {
        unsafe {
            let _ = DwmFlush();
        }
    }

    pub fn register_hotkey(&self, id: i32, spec: &str) -> bool {
        if let Some((mods, vk)) = parse_hotkey(spec) {
            unsafe { RegisterHotKey(self.hwnd, id, mods, vk).is_ok() }
        } else {
            false
        }
    }

    pub fn unregister_hotkey(&self, id: i32) {
        unsafe {
            let _ = UnregisterHotKey(self.hwnd, id);
        }
    }
}

impl Drop for OverlayWindow {
    fn drop(&mut self) {
        HOVER_HOOK_ENABLED.store(false, Ordering::SeqCst);
        FORCE_PASS_THROUGH.store(false, Ordering::SeqCst);
        HOOK_HWND.store(0, Ordering::SeqCst);
        unsafe {
            remove_tray_icon(self.hwnd);
            if let Some(ico) = self.tray_icon.take() {
                let _ = DestroyIcon(ico);
            }
            if !self.minimize_end_hook.is_invalid() {
                let _ = UnhookWinEvent(self.minimize_end_hook);
            }
            if !self.fg_hook.is_invalid() {
                let _ = UnhookWinEvent(self.fg_hook);
            }
            if self.mouse_hook_tid != 0 {
                let _ = PostThreadMessageW(self.mouse_hook_tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            if let Some(handle) = self.mouse_hook_thread.take() {
                let _ = handle.join();
            }
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe fn create_islandrs_icon() -> Option<HICON> {
    let w = 16i32;
    let h = 16i32;
    let mut pixels = vec![0u32; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            let in_bg = (1..=14).contains(&x) && (2..=13).contains(&y);
            let in_pill = (3..=12).contains(&x) && (6..=9).contains(&y);
            pixels[idx] = if in_pill {
                0xFF58_A6FF
            } else if in_bg {
                0xFF10_141E
            } else {
                0x0000_0000
            };
        }
    }
    let mask = vec![0u8; ((w * h) / 8) as usize];
    let color_bmp = CreateBitmap(w, h, 1, 32, Some(pixels.as_ptr() as *const core::ffi::c_void));
    let mask_bmp = CreateBitmap(w, h, 1, 1, Some(mask.as_ptr() as *const core::ffi::c_void));
    let info = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };
    let hicon = CreateIconIndirect(&info).ok();
    let _ = DeleteObject(color_bmp);
    let _ = DeleteObject(mask_bmp);
    hicon
}

unsafe fn add_tray_icon(hwnd: HWND) -> Option<HICON> {
    let icon = create_islandrs_icon()?;
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    let tip: Vec<u16> = "IslandRS".encode_utf16().collect();
    let n = tip.len().min(nid.szTip.len() - 1);
    nid.szTip[..n].copy_from_slice(&tip[..n]);
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    Some(icon)
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
}

unsafe fn show_tray_menu(hwnd: HWND) -> Option<TrayMenuCommand> {
    let hmenu = CreatePopupMenu().ok()?;
    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        TrayMenuCommand::ToggleIsland as usize,
        w!("Toggle Island"),
    );
    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        TrayMenuCommand::ToggleShape as usize,
        w!("Switch Shape (Notch / Island)"),
    );
    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        TrayMenuCommand::OpenSettings as usize,
        w!("Settings"),
    );
    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        TrayMenuCommand::TogglePerfOverlay as usize,
        w!("Toggle Perf Overlay"),
    );
    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        TrayMenuCommand::ToggleStartup as usize,
        w!("Toggle Start with Windows"),
    );
    let _ = AppendMenuW(hmenu, MF_STRING, TrayMenuCommand::Exit as usize, w!("Exit"));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenuEx(
        hmenu,
        (TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD).0,
        pt.x,
        pt.y,
        hwnd,
        None,
    );
    let _ = DestroyMenu(hmenu);
    match cmd.0 as u32 {
        1001 => Some(TrayMenuCommand::ToggleIsland),
        1002 => Some(TrayMenuCommand::OpenSettings),
        1003 => Some(TrayMenuCommand::TogglePerfOverlay),
        1004 => Some(TrayMenuCommand::ToggleStartup),
        1005 => Some(TrayMenuCommand::Exit),
        1006 => Some(TrayMenuCommand::ToggleShape),
        _ => None,
    }
}

fn parse_hotkey(spec: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut key: Option<u32> = None;
    for part in spec.split('+').map(|s| s.trim().to_ascii_uppercase()) {
        match part.as_str() {
            "ALT" => mods |= MOD_ALT,
            "CTRL" | "CONTROL" => mods |= MOD_CONTROL,
            "SHIFT" => mods |= MOD_SHIFT,
            "WIN" | "SUPER" => mods |= MOD_WIN,
            "SPACE" => key = Some(0x20),
            s if s.len() == 1 => {
                let b = s.as_bytes()[0];
                if b.is_ascii_alphanumeric() {
                    key = Some(b as u32);
                }
            }
            _ => {}
        }
    }
    key.map(|vk| (mods, vk))
}

pub fn apply_window_backdrop(hwnd: HWND, enable_acrylic: bool) {
    // Win11 DWMWA_SYSTEMBACKDROP_TYPE = 38; DWMSBT_TRANSIENTWINDOW (Acrylic) = 3, DWMSBT_NONE = 1
    let backdrop: u32 = if enable_acrylic { 3 } else { 1 };
    unsafe {
        let hr = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(38),
            &backdrop as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if hr.is_err() {
            // Windows 10 fallback via undocumented SetWindowCompositionAttribute in user32.dll
            #[repr(C)]
            struct AccentPolicy {
                accent_state: u32,
                accent_flags: u32,
                gradient_color: u32,
                animation_id: u32,
            }
            #[repr(C)]
            struct WindowCompositionAttribData {
                attrib: u32,
                pv_data: *mut core::ffi::c_void,
                cb_data: usize,
            }
            type SetWcaFn = unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> BOOL;
            if let Ok(user32) = windows::Win32::System::LibraryLoader::GetModuleHandleW(w!("user32.dll")) {
                if let Some(proc) = windows::Win32::System::LibraryLoader::GetProcAddress(
                    user32,
                    windows::core::s!("SetWindowCompositionAttribute"),
                ) {
                    let set_wca: SetWcaFn = std::mem::transmute(proc);
                    let mut policy = AccentPolicy {
                        accent_state: if enable_acrylic { 4 } else { 0 },
                        accent_flags: 2,
                        gradient_color: 0x9912_1620,
                        animation_id: 0,
                    };
                    let mut data = WindowCompositionAttribData {
                        attrib: 19, // WCA_ACCENT_POLICY
                        pv_data: &mut policy as *mut _ as *mut core::ffi::c_void,
                        cb_data: std::mem::size_of::<AccentPolicy>(),
                    };
                    let _ = set_wca(hwnd, &mut data);
                }
            }
        }
    }
}

pub fn is_battery_saver_active() -> bool {
    let mut sps = SYSTEM_POWER_STATUS::default();
    unsafe {
        if GetSystemPowerStatus(&mut sps).is_ok() {
            return sps.SystemStatusFlag == 1;
        }
    }
    false
}

pub fn is_fullscreen_app_active(self_hwnd: HWND) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.is_invalid() {
            if fg == self_hwnd || desktop::is_shell_or_desktop_window(fg) {
                return false;
            }
            let root = GetAncestor(fg, GA_ROOT);
            if !root.is_invalid() && desktop::is_shell_or_desktop_window(root) {
                return false;
            }
        }
        if let Ok(state) = SHQueryUserNotificationState() {
            // Only exclusive D3D fullscreen pauses overlay; QUNS_BUSY fires on maximized IDEs/browsers.
            if state == QUNS_RUNNING_D3D_FULL_SCREEN {
                return true;
            }
        }
        if fg.is_invalid() {
            return false;
        }
        let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
        if (style & WS_CAPTION.0) == WS_CAPTION.0 || (style & WS_MAXIMIZE.0) == WS_MAXIMIZE.0 {
            return false;
        }
        let mut fg_rect = RECT::default();
        if GetWindowRect(fg, &mut fg_rect).is_err() {
            return false;
        }
        with_cached_monitors(|mons| {
            for m in mons {
                if fg_rect.left <= m.left
                    && fg_rect.top <= m.top
                    && fg_rect.right >= m.right
                    && fg_rect.bottom >= m.bottom
                {
                    return true;
                }
            }
            false
        })
    }
}

pub struct QpcClock {
    freq: f64,
    last: i64,
}

impl Default for QpcClock {
    fn default() -> Self {
        Self::new()
    }
}

impl QpcClock {
    pub fn new() -> Self {
        let mut freq = 1i64;
        let mut now = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut freq);
            let _ = QueryPerformanceCounter(&mut now);
        }
        Self {
            freq: freq.max(1) as f64,
            last: now,
        }
    }

    pub fn tick_dt(&mut self) -> f32 {
        let mut now = 0i64;
        unsafe {
            let _ = QueryPerformanceCounter(&mut now);
        }
        let dt = ((now - self.last) as f64 / self.freq) as f32;
        self.last = now;
        dt.clamp(0.0005, 0.05)
    }

    pub fn now_seconds(&self) -> f64 {
        let mut now = 0i64;
        unsafe {
            let _ = QueryPerformanceCounter(&mut now);
        }
        now as f64 / self.freq
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessPerfSample {
    pub cpu_percent: f32,
    pub ram_mb: f32,
}

pub struct ProcessPerfSampler {
    last_wall_100ns: u64,
    last_proc_100ns: u64,
}

impl Default for ProcessPerfSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessPerfSampler {
    pub fn new() -> Self {
        Self {
            last_wall_100ns: 0,
            last_proc_100ns: 0,
        }
    }

    pub fn sample(&mut self, wall_secs: f64) -> ProcessPerfSample {
        let ram_mb = unsafe {
            let mut pmc2 = PROCESS_MEMORY_COUNTERS_EX2 {
                cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
                ..Default::default()
            };
            if GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut pmc2 as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            )
            .is_ok()
            {
                pmc2.PrivateWorkingSetSize as f32 / (1024.0 * 1024.0)
            } else {
                let mut pmc = PROCESS_MEMORY_COUNTERS {
                    cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                    ..Default::default()
                };
                if GetProcessMemoryInfo(
                    GetCurrentProcess(),
                    &mut pmc,
                    std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                )
                .is_ok()
                {
                    pmc.WorkingSetSize as f32 / (1024.0 * 1024.0)
                } else {
                    0.0
                }
            }
        };

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let mut cpu_percent = 0.0f32;
        unsafe {
            if GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
            .is_ok()
            {
                let proc_100ns = ft_to_u64(kernel) + ft_to_u64(user);
                let wall_100ns = (wall_secs * 10_000_000.0) as u64;
                if self.last_wall_100ns > 0 && wall_100ns > self.last_wall_100ns {
                    let dp = proc_100ns.saturating_sub(self.last_proc_100ns) as f64;
                    let dw = (wall_100ns - self.last_wall_100ns) as f64;
                    let cpus = std::thread::available_parallelism()
                        .map(|n| n.get() as f64)
                        .unwrap_or(1.0);
                    cpu_percent = ((dp / (dw * cpus)) * 100.0) as f32;
                }
                self.last_wall_100ns = wall_100ns;
                self.last_proc_100ns = proc_100ns;
            }
        }
        ProcessPerfSample {
            cpu_percent,
            ram_mb,
        }
    }
}

#[inline]
fn ft_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

pub fn trim_working_set() {
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

pub fn set_start_with_windows(enable: bool) -> bool {
    let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value_name = w!("IslandRS");
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            0,
            KEY_SET_VALUE | KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let ok = if enable {
            if let Ok(exe) = std::env::current_exe() {
                let quoted = format!("\"{}\"", exe.display());
                let wide: Vec<u16> = OsStr::new(&quoted)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let bytes = std::slice::from_raw_parts(
                    wide.as_ptr() as *const u8,
                    wide.len() * std::mem::size_of::<u16>(),
                );
                RegSetValueExW(hkey, value_name, 0, REG_SZ, Some(bytes)).is_ok()
            } else {
                false
            }
        } else {
            let _ = RegDeleteValueW(hkey, value_name);
            true
        };
        let _ = RegCloseKey(hkey);
        ok
    }
}

pub fn is_start_with_windows_enabled() -> bool {
    let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value_name = w!("IslandRS");
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, 0, KEY_READ, &mut hkey).is_err() {
            return false;
        }
        let exists = RegQueryValueExW(hkey, value_name, None, None, None, None).is_ok();
        let _ = RegCloseKey(hkey);
        exists
    }
}

pub fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn app_data_dir() -> std::path::PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    base.join("IslandRS")
}

pub fn pcwstr_from_slice(buf: &[u16]) -> PCWSTR {
    PCWSTR(buf.as_ptr())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_pill_scales_across_dpi_and_multi_monitor() {
        let host_w = IslandLayout::HOST_W;
        let pill = RectF::new((host_w - 216.0) * 0.5, 10.0, 216.0, 34.0);

        for (dpi, left_origin) in [(96u32, 0i32), (120u32, 1920i32), (144u32, -2560i32)] {
            let mon = MonitorRect {
                left: left_origin,
                top: 0,
                right: left_origin + 2560,
                bottom: 1440,
                dpi,
            };
            let packed = compute_hit_pill_screen_px(mon, host_w, pill, 17.0, false, 0.0);
            let l = f32::from_bits(packed[0]);
            let t = f32::from_bits(packed[1]);
            let r = f32::from_bits(packed[2]);
            let b = f32::from_bits(packed[3]);
            let rad = f32::from_bits(packed[4]);

            let scale = dpi as f32 / 96.0;
            let expected_center_x = left_origin as f32 + 1280.0;
            assert!(((l + r) * 0.5 - expected_center_x).abs() < 1.5);
            assert!((t - 10.0 * scale).abs() < 0.01);
            assert!(((b - t) - 34.0 * scale).abs() < 0.01);
            assert!((rad - 17.0 * scale).abs() < 0.01);

            let cx = expected_center_x.round() as i32;
            let cy = ((t + b) * 0.5).round() as i32;
            assert!(pill_hit_test_px(cx as f32 + 0.5, cy as f32 + 0.5, l, t, r, b, rad, false, 0.0));
            // Outside pill (browser tab strip to the left inside the 640x380 canvas)
            let outside_x = (l - 12.0 * scale).round() as i32;
            assert!(!pill_hit_test_px(outside_x as f32 + 0.5, cy as f32 + 0.5, l, t, r, b, rad, false, 0.0));
            // Outer rounded corner box excluded
            assert!(!pill_hit_test_px(l + 0.5, t + 0.5, l, t, r, b, rad, false, 0.0));
        }
    }

    #[test]
    fn hit_pill_notch_ears_pass_through_under_concave_curve() {
        let mon = MonitorRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
            dpi: 120, // 125%
        };
        let host_w = IslandLayout::HOST_W;
        let pill = RectF::new((host_w - 216.0) * 0.5, 0.0, 216.0, 34.0);
        let packed = compute_hit_pill_screen_px(mon, host_w, pill, 16.0, true, 10.0);
        let l = f32::from_bits(packed[0]);
        let t = f32::from_bits(packed[1]);
        let r = f32::from_bits(packed[2]);
        let b = f32::from_bits(packed[3]);
        let rad = f32::from_bits(packed[4]);
        let ear = f32::from_bits(packed[6]);

        let scale = mon.scale();
        // Inside top-left concave ear fillet
        assert!(pill_hit_test_px(l - 1.0, t + 1.0, l, t, r, b, rad, true, ear));
        // Outside under the concave bezier ear curve -> HTTRANSPARENT
        assert!(!pill_hit_test_px(l - ear + 1.0, t + ear - 1.0, l, t, r, b, rad, true, ear));
        assert!(!pill_hit_test_px(l - 2.0 * scale, t + 5.0 * scale, l, t, r, b, rad, true, ear));
        // Browser tab strip outside right ear -> HTTRANSPARENT
        assert!(!pill_hit_test_px(r + 14.0 * scale, t + 2.0 * scale, l, t, r, b, rad, true, ear));
    }

    #[test]
    fn tray_shape_command_and_backdrop_poll_defaults() {
        assert_eq!(TrayMenuCommand::ToggleShape as usize, 1006);
        assert!((200..=250).contains(&DEFAULT_BACKDROP_POLL_MS));
    }

    #[test]
    fn force_pass_through_toggles_hit_test_without_panicking() {
        let _guard = test_lock();
        FORCE_PASS_THROUGH.store(false, Ordering::SeqCst);
        assert!(!FORCE_PASS_THROUGH.load(Ordering::Relaxed));
        FORCE_PASS_THROUGH.store(true, Ordering::SeqCst);
        assert!(FORCE_PASS_THROUGH.load(Ordering::Relaxed));
        FORCE_PASS_THROUGH.store(false, Ordering::SeqCst);
    }

    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn top_strip_prefilter_scales_with_monitor_origin_and_dpi() {
        let mon_100 = MonitorRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
            dpi: 96,
        };
        assert_eq!(compute_top_strip_limit_px(mon_100, IslandLayout::HOST_H), 404);

        let mon_150_above = MonitorRect {
            left: 0,
            top: -1440,
            right: 2560,
            bottom: 0,
            dpi: 144,
        };
        assert_eq!(
            compute_top_strip_limit_px(mon_150_above, IslandLayout::HOST_H),
            -1440 + 606
        );
    }

    #[test]
    fn default_ws_ex_transparent_and_set_passthrough_toggle_exstyle_without_moving_hwnd() {
        let _guard = test_lock();
        let mut win = OverlayWindow::create_unshown_for_test(0, IslandLayout::HOST_W, IslandLayout::HOST_H)
            .expect("create overlay window");

        assert!(win.is_passthrough());
        let ex_initial = unsafe { GetWindowLongPtrW(win.hwnd(), GWL_EXSTYLE) as u32 };
        assert_ne!(ex_initial & WS_EX_TRANSPARENT.0, 0);
        assert_ne!(ex_initial & WS_EX_LAYERED.0, 0);
        assert_ne!(ex_initial & WS_EX_NOREDIRECTIONBITMAP.0, 0);
        assert_ne!(ex_initial & WS_EX_NOACTIVATE.0, 0);
        assert_ne!(ex_initial & WS_EX_TOPMOST.0, 0);
        assert_ne!(ex_initial & WS_EX_TOOLWINDOW.0, 0);

        let mut rect_before = RECT::default();
        assert!(unsafe { GetWindowRect(win.hwnd(), &mut rect_before) }.is_ok());

        // Redundant set_passthrough(true) is a no-op
        assert!(!win.set_passthrough(true));

        // Disabling passthrough clears ONLY WS_EX_TRANSPARENT without moving/resizing
        assert!(win.set_passthrough(false));
        assert!(!win.is_passthrough());
        let ex_interactive = unsafe { GetWindowLongPtrW(win.hwnd(), GWL_EXSTYLE) as u32 };
        assert_eq!(ex_interactive & WS_EX_TRANSPARENT.0, 0);
        assert_eq!(
            ex_interactive | WS_EX_TRANSPARENT.0,
            ex_initial
        );

        let mut rect_after = RECT::default();
        assert!(unsafe { GetWindowRect(win.hwnd(), &mut rect_after) }.is_ok());
        assert_eq!(rect_before, rect_after);

        // Re-enabling passthrough restores WS_EX_TRANSPARENT
        assert!(win.set_passthrough(true));
        assert!(win.is_passthrough());
        let ex_restored = unsafe { GetWindowLongPtrW(win.hwnd(), GWL_EXSTYLE) as u32 };
        assert_ne!(ex_restored & WS_EX_TRANSPARENT.0, 0);
    }

    #[test]
    fn sync_monitor_from_hwnd_matches_monitor_and_dpi_parity() {
        let _guard = test_lock();
        let mut win = OverlayWindow::create_unshown_for_test(0, IslandLayout::HOST_W, IslandLayout::HOST_H)
            .expect("create overlay window");
        win.sync_monitor_from_hwnd();

        let expected = monitor_rect_from_hwnd(win.hwnd()).expect("monitor_rect_from_hwnd");
        assert_eq!(win.monitor.left, expected.left);
        assert_eq!(win.monitor.top, expected.top);
        assert_eq!(win.monitor.right, expected.right);
        assert_eq!(win.monitor.bottom, expected.bottom);
        assert_eq!(win.monitor.dpi, expected.dpi);
        assert!((win.dpi() - expected.dpi as f32).abs() < 0.01);

        let pill = RectF::new((IslandLayout::HOST_W - 216.0) * 0.5, 10.0, 216.0, 34.0);
        win.set_hit_pill_dip(pill, 17.0, false, 0.0);
        let (l, t, r, b) = win.current_hit_pill_px();
        let packed = compute_hit_pill_screen_px(
            expected,
            IslandLayout::HOST_W,
            pill,
            17.0,
            false,
            0.0,
        );
        assert_eq!(l, f32::from_bits(packed[0]));
        assert_eq!(t, f32::from_bits(packed[1]));
        assert_eq!(r, f32::from_bits(packed[2]));
        assert_eq!(b, f32::from_bits(packed[3]));

        let top_limit = HIT_TOP_STRIP_LIMIT_PX.load(Ordering::Relaxed);
        assert_eq!(
            top_limit,
            compute_top_strip_limit_px(expected, IslandLayout::HOST_H)
        );
    }

    #[test]
    fn collapsed_passthrough_watchdog_enforces_click_through_outside_pill_and_force_strip() {
        let _guard = test_lock();
        let mut win = OverlayWindow::create_unshown_for_test(0, IslandLayout::HOST_W, IslandLayout::HOST_H)
            .expect("create overlay window");
        let pill = RectF::new((IslandLayout::HOST_W - 216.0) * 0.5, 10.0, 216.0, 34.0);
        win.set_hit_pill_dip(pill, 17.0, false, 0.0);
        let (l, t, r, b) = win.current_hit_pill_px();
        let cx = ((l + r) * 0.5).round() as i32;
        let cy = ((t + b) * 0.5).round() as i32;
        let outside_5px_below = (cx, b.round() as i32 + 5);

        // When expanded/peeking (!collapsed && !force_strip), watchdog does not override
        assert!(win.set_passthrough(false));
        assert!(!win.evaluate_collapsed_passthrough_watchdog(false, false, outside_5px_below));
        assert!(!win.is_passthrough());

        // When collapsed and cursor is INSIDE pill, watchdog does not override
        assert!(!win.evaluate_collapsed_passthrough_watchdog(true, false, (cx, cy)));
        assert!(!win.is_passthrough());

        // When collapsed and cursor is 5px below pill, watchdog forces WS_EX_TRANSPARENT ON
        assert!(win.evaluate_collapsed_passthrough_watchdog(true, false, outside_5px_below));
        assert!(win.is_passthrough());
        let ex = unsafe { GetWindowLongPtrW(win.hwnd(), GWL_EXSTYLE) as u32 };
        assert_ne!(ex & WS_EX_TRANSPARENT.0, 0);

        // force_strip enforces passthrough ON even if cursor is inside pill
        assert!(win.set_passthrough(false));
        assert!(win.evaluate_collapsed_passthrough_watchdog(false, true, (cx, cy)));
        assert!(win.is_passthrough());

        // Smoke-check live GetCursorPos wrapper without panicking
        let _pos = OverlayWindow::cursor_screen_pos();
        let _ = win.ensure_collapsed_passthrough_watchdog(false, true);
    }

    #[test]
    fn overlay_window_has_null_parent_and_survives_windowposchanging() {
        let _guard = test_lock();
        let win = OverlayWindow::create_unshown_for_test(0, IslandLayout::HOST_W, IslandLayout::HOST_H)
            .expect("create overlay window");
        unsafe {
            let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(win.hwnd());
            assert!(
                parent.map(|h| h.is_invalid()).unwrap_or(true),
                "overlay hwndParent must be NULL"
            );

            let mut rect_before = RECT::default();
            assert!(GetWindowRect(win.hwnd(), &mut rect_before).is_ok());

            let mut wp = windows::Win32::UI::WindowsAndMessaging::WINDOWPOS {
                hwnd: win.hwnd(),
                hwndInsertAfter: windows::Win32::UI::WindowsAndMessaging::HWND_BOTTOM,
                x: rect_before.left,
                y: rect_before.top,
                cx: rect_before.right - rect_before.left,
                cy: rect_before.bottom - rect_before.top,
                flags: windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                    | windows::Win32::UI::WindowsAndMessaging::SWP_HIDEWINDOW
                    | SWP_NOMOVE
                    | SWP_NOSIZE,
            };
            let res = wnd_proc(
                win.hwnd(),
                WM_WINDOWPOSCHANGING,
                WPARAM(0),
                LPARAM(&mut wp as *mut _ as isize),
            );
            assert_eq!(res.0, 0);
            assert_eq!(wp.hwndInsertAfter, HWND_TOPMOST);
            assert_eq!(
                wp.flags & windows::Win32::UI::WindowsAndMessaging::SWP_HIDEWINDOW,
                windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0)
            );

            desktop::set_explicitly_hidden(true);
            desktop::reassert_topmost_no_resize(win.hwnd());
            desktop::set_explicitly_hidden(false);
            let mut rect_after = RECT::default();
            assert!(GetWindowRect(win.hwnd(), &mut rect_after).is_ok());
            assert_eq!(rect_before, rect_after);
        }
    }

    #[test]
    fn monitor_cache_populates_and_invalidates_cleanly() {
        let _guard = test_lock();
        invalidate_monitor_cache();
        let count1 = with_cached_monitors(|m| m.len());
        assert!(count1 >= 1);
        let count2 = with_cached_monitors(|m| m.len());
        assert_eq!(count1, count2);
        invalidate_monitor_cache();
        let count3 = with_cached_monitors(|m| m.len());
        assert_eq!(count1, count3);
    }

    #[test]
    fn dynamic_top_strip_limit_and_watchdog_pending_hysteresis_guard() {
        let _guard = test_lock();
        let mut win = OverlayWindow::create_unshown_for_test(0, IslandLayout::HOST_W, IslandLayout::HOST_H)
            .expect("create overlay window");
        assert_ne!(win.mouse_hook_tid, 0);

        let collapsed_lay = IslandLayout {
            host_w: IslandLayout::HOST_W,
            host_h: IslandLayout::HOST_H,
            island_rect: RectF::new((IslandLayout::HOST_W - 216.0) * 0.5, 10.0, 216.0, 34.0),
            corner_radius: 17.0,
            notch_mode: false,
            expand_t: 0.0,
            tab_rects: [RectF::new(0.0, 0.0, 0.0, 0.0); 6],
            content_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
            stat_card_rects: [RectF::new(0.0, 0.0, 0.0, 0.0); 4],
        };
        win.update_top_strip_limit(true, &collapsed_lay);
        assert_eq!(
            win.current_top_strip_limit_px(),
            compute_top_strip_limit_px(win.monitor, 44.0)
        );

        let expanded_lay = IslandLayout {
            island_rect: RectF::new((IslandLayout::HOST_W - 468.0) * 0.5, 10.0, 468.0, 256.0),
            expand_t: 1.0,
            ..collapsed_lay
        };
        win.update_top_strip_limit(false, &expanded_lay);
        assert_eq!(
            win.current_top_strip_limit_px(),
            compute_top_strip_limit_px(win.monitor, 322.0)
        );

        // Watchdog must not clobber an in-flight HoverHysteresis enter transition
        assert!(win.set_passthrough(false));
        assert_eq!(win.shared.hover_hysteresis.update(true, 100), None);
        assert!(win.has_pending_hover_hysteresis());
        assert!(!win.ensure_collapsed_passthrough_watchdog(true, false));
        assert!(!win.is_passthrough());
        assert!(win.has_pending_hover_hysteresis());
    }

    #[test]
    fn headless_input_harness_enforces_zero_wakeups_in_lower_85_and_cached_transitions() {
        let mon = MonitorRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
            dpi: 120,
        };
        let mut h = HeadlessInputHarness::new(mon, IslandLayout::HOST_W);
        let collapsed_lay = IslandLayout {
            host_w: IslandLayout::HOST_W,
            host_h: IslandLayout::HOST_H,
            island_rect: RectF::new((IslandLayout::HOST_W - 216.0) * 0.5, 10.0, 216.0, 34.0),
            corner_radius: 17.0,
            notch_mode: false,
            expand_t: 0.0,
            tab_rects: [RectF::new(0.0, 0.0, 0.0, 0.0); 6],
            content_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
            stat_card_rects: [RectF::new(0.0, 0.0, 0.0, 0.0); 4],
        };
        h.update_layout(true, &collapsed_lay);
        assert_eq!(h.top_strip_limit_px(), 85);

        // Lower 85% sweep -> 0 wakeups, 0 math evals, 0 passthrough changes
        for i in 0..200 {
            let (woke, hover) = h.feed_cursor((i * 9) % 1920, 200 + (i * 4) % 850, i as u64);
            assert!(!woke);
            assert_eq!(hover, None);
        }
        assert_eq!(h.hook_wakeups, 0);
        assert_eq!(h.lower_strip_wakeups, 0);
        assert_eq!(h.lower_strip_math_evals, 0);
        assert_eq!(h.dpi_recomputes, 0);
        assert!(!h.set_passthrough(true));
        assert_eq!(h.passthrough_transitions, 0);

        // Enter pill center -> 14ms enter hysteresis -> 1 transition
        let (woke_enter, h0) = h.feed_cursor(960, 34, 500);
        assert!(woke_enter);
        assert_eq!(h0, None);
        for t in 501..514 {
            let (woke, hover) = h.feed_cursor(960, 34, t);
            assert!(!woke);
            assert_eq!(hover, None);
        }
        let (woke_commit, h_commit) = h.feed_cursor(960, 34, 514);
        assert!(!woke_commit);
        assert_eq!(h_commit, Some(true));
        assert!(h.set_passthrough(false));
        assert_eq!(h.passthrough_transitions, 1);

        // DPI change updates cached monitor & top strip limit
        h.on_dpi_or_display_changed(MonitorRect {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
            dpi: 144,
        });
        assert_eq!(h.dpi_recomputes, 1);
        assert_eq!(h.top_strip_limit_px(), 102);
    }
}
