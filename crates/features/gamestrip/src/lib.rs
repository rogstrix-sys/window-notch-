//! Dedicated native Windows Telemetry & Game Strip service.
//!
//! Zero child processes (`powershell`, `wmic`, `nvidia-smi`, etc.) are ever spawned.
//! - CPU %: Win32 PDH `\Processor Information(_Total)\% Processor Utility` (Windows 10/11 Task Manager parity)
//!   with 1-second `GetSystemTimes()` delta fallback. Never emits single-instant un-delta'd CPU readings.
//! - RAM: Win32 `GlobalMemoryStatusEx()` (`ullTotalPhys - ullAvailPhys` GB and %).
//! - GPU & VRAM: Dynamic `nvml.dll` (utilization, VRAM, GPU core temp) + DXGI `IDXGIAdapter3::QueryVideoMemoryInfo`
//!   + Win32 PDH `\GPU Engine(*engtype_3D)\Utilization Percentage` grouped per LUID.
//! - CPU Temp: In-process sensor bridge (`HWiNFO_SENS_SM2`, `MAHMSharedMemory`, COM WMI `LibreHardwareMonitor`)
//!   selecting only `CPU Package` / `Core (Tctl/Tdie)` and rejecting ACPI/motherboard thermal zones; `None` if unavailable.
//! - Network: Win32 `GetIfTable2` hardware-interface byte-counter deltas (Up/Down MB/s).
//! - Cadence: Single background `Condvar` timer at 1000 ms (expanded/active) or 3000 ms (collapsed & idle).

pub mod cpu_temp;
pub mod net;
pub mod nvml;
pub mod processes;

pub use processes::{CpuHistoryBuffer, ProcessSampler, ProcessStat, CPU_HISTORY_CAP};

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cpu_temp::CpuTempReader;
use net::NetSampler;
use nvml::NvmlHandle;
use processes::{CpuHistoryBuffer as RingBuf, ProcessSampler as ProcSampler};
use windows::core::{w, GUID, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows::Win32::System::Diagnostics::Etw::{
    ControlTraceW, EnableTraceEx2, StartTraceW, CONTROLTRACE_HANDLE,
    EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_PROPERTIES,
    EVENT_TRACE_REAL_TIME_MODE, TRACE_LEVEL_INFORMATION, WNODE_FLAG_TRACED_GUID,
};
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW, PDH_FMT, PDH_FMT_COUNTERVALUE,
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{GetCurrentThread, GetSystemTimes, GetThreadTimes};

const DXGI_ETW_PROVIDER: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelemetryCadence {
    Active1000Ms,
    CollapsedPeek2000Ms,
    Idle3000Ms,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TelemetryDisplaySignature {
    pub cpu_pct: Option<i32>,
    pub ram_pct: i32,
    pub gpu_pct: Option<i32>,
    pub cpu_temp_c: Option<i32>,
    pub gpu_temp_c: Option<i32>,
    pub net_down_tenths: i64,
    pub net_up_tenths: i64,
    pub vram_mb: i32,
    pub top_processes_sig: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WakeSignature {
    CollapsedPeek {
        cpu_pct: Option<i32>,
        ram_pct: i32,
        gpu_pct: Option<i32>,
    },
    Full(TelemetryDisplaySignature),
}

#[inline]
fn round_opt_f32(v: Option<f32>) -> Option<i32> {
    v.filter(|x| x.is_finite()).map(|x| x.round() as i32)
}

#[inline]
fn round_f32(v: f32) -> i32 {
    if v.is_finite() {
        v.round() as i32
    } else {
        0
    }
}

#[inline]
fn round_tenths_f64(v: f64) -> i64 {
    if v.is_finite() {
        (v * 10.0).round() as i64
    } else {
        0
    }
}

fn hash_top_processes(procs: &[ProcessStat]) -> u64 {
    if procs.is_empty() {
        return 0;
    }
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for p in procs.iter().take(3) {
        for &b in p.name.as_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        let cpu_tenths = if p.cpu_pct.is_finite() {
            (p.cpu_pct * 10.0).round() as i32
        } else {
            0
        };
        let ram_mb = round_f32(p.ram_mb);
        for val in [cpu_tenths, ram_mb] {
            for b in val.to_le_bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x1000_0000_01b3);
            }
        }
    }
    h
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FpsMethod {
    EtwPresent,
    DwmFallbackNeedsPrivilege,
}

#[derive(Debug, Clone, Default)]
pub struct TelemetrySnapshot {
    pub active: bool,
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
    pub fps_text: String,
    pub telemetry_cpu_pct: f32,
    pub cpu_history: [f32; 30],
    pub cpu_history_len: usize,
    pub top_processes: Vec<ProcessStat>,
}

impl TelemetrySnapshot {
    pub fn display_signature(&self) -> TelemetryDisplaySignature {
        TelemetryDisplaySignature {
            cpu_pct: round_opt_f32(self.cpu_pct),
            ram_pct: round_f32(self.ram_pct),
            gpu_pct: round_opt_f32(self.gpu_pct),
            cpu_temp_c: round_opt_f32(self.cpu_temp_c),
            gpu_temp_c: round_opt_f32(self.gpu_temp_c),
            net_down_tenths: round_tenths_f64(self.net_down_mb_s),
            net_up_tenths: round_tenths_f64(self.net_up_mb_s),
            vram_mb: round_f32(self.vram_used_mb),
            top_processes_sig: hash_top_processes(&self.top_processes),
        }
    }

    pub fn collapsed_peek_signature(&self) -> (Option<i32>, i32, Option<i32>) {
        (
            round_opt_f32(self.cpu_pct),
            round_f32(self.ram_pct),
            round_opt_f32(self.gpu_pct),
        )
    }
}

pub type GameStripSnapshot = TelemetrySnapshot;

struct ControlState {
    cadence: TelemetryCadence,
    include_processes: bool,
    stop: bool,
}

pub struct TelemetryService {
    latest: Arc<Mutex<TelemetrySnapshot>>,
    ctrl: Arc<(Mutex<ControlState>, Condvar)>,
    process_snapshot_calls: Arc<AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

pub type GameStripService = TelemetryService;

impl TelemetryService {
    pub fn start(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let latest = Arc::new(Mutex::new(TelemetrySnapshot {
            active: true,
            fps_text: "FPS --".into(),
            ..Default::default()
        }));
        let ctrl = Arc::new((
            Mutex::new(ControlState {
                cadence: TelemetryCadence::Active1000Ms,
                include_processes: false,
                stop: false,
            }),
            Condvar::new(),
        ));
        let process_snapshot_calls = Arc::new(AtomicU64::new(0));
        let l2 = Arc::clone(&latest);
        let c2 = Arc::clone(&ctrl);
        let p2 = Arc::clone(&process_snapshot_calls);
        let handle = std::thread::Builder::new()
            .name("islandrs-telemetry".into())
            .spawn(move || worker_loop(l2, c2, p2, wake))
            .ok();
        Self {
            latest,
            ctrl,
            process_snapshot_calls,
            handle,
        }
    }

    pub fn process_snapshot_calls(&self) -> u64 {
        self.process_snapshot_calls.load(Ordering::Relaxed)
    }

    pub fn set_cadence(&self, cadence: TelemetryCadence) {
        let (lock, cv) = &*self.ctrl;
        if let Ok(mut g) = lock.lock() {
            if g.cadence != cadence {
                g.cadence = cadence;
                cv.notify_one();
            }
        }
    }

    pub fn set_include_processes(&self, include: bool) {
        let (lock, cv) = &*self.ctrl;
        if let Ok(mut g) = lock.lock() {
            if g.include_processes != include {
                g.include_processes = include;
                if include && g.cadence != TelemetryCadence::Paused {
                    cv.notify_one();
                }
            }
        }
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        self.latest.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl Drop for TelemetryService {
    fn drop(&mut self) {
        let (lock, cv) = &*self.ctrl;
        if let Ok(mut g) = lock.lock() {
            g.stop = true;
            cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub fn probe_etw_dxgi_permission() -> FpsMethod {
    let session_name: Vec<u16> = "IslandRS_PresentProbe\0".encode_utf16().collect();
    let name_bytes = session_name.len() * std::mem::size_of::<u16>();
    let props_size = std::mem::size_of::<EVENT_TRACE_PROPERTIES>() + name_bytes;
    let mut buf = vec![0u8; props_size];
    unsafe {
        let props = &mut *(buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES);
        props.Wnode.BufferSize = props_size as u32;
        props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        props.LoggerNameOffset = std::mem::size_of::<EVENT_TRACE_PROPERTIES>() as u32;

        let mut handle = CONTROLTRACE_HANDLE::default();
        let err = StartTraceW(&mut handle, PCWSTR(session_name.as_ptr()), props);
        if err.is_ok() {
            let _ = EnableTraceEx2(
                handle,
                &DXGI_ETW_PROVIDER,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                TRACE_LEVEL_INFORMATION as u8,
                0,
                0,
                0,
                None,
            );
            let _ = ControlTraceW(handle, PCWSTR::null(), props, EVENT_TRACE_CONTROL_STOP);
            FpsMethod::EtwPresent
        } else {
            FpsMethod::DwmFallbackNeedsPrivilege
        }
    }
}

fn worker_loop(
    latest: Arc<Mutex<TelemetrySnapshot>>,
    ctrl: Arc<(Mutex<ControlState>, Condvar)>,
    process_snapshot_calls: Arc<AtomicU64>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let fps_method = probe_etw_dxgi_permission();
    let mut pdh = PdhTelemetry::new();
    let nvml = NvmlHandle::try_load();
    let mut dxgi = DxgiVramSampler::new();
    let mut cpu_temp = CpuTempReader::new();
    let mut net = NetSampler::new();
    let mut cpu_ring = RingBuf::new();
    let mut proc_sampler = ProcSampler::new();
    let mut proc_was_active = false;

    // Baseline samples (never report un-delta'd single-instant CPU or Net values)
    let mut prev_idle = 0u64;
    let mut prev_kernel = 0u64;
    let mut prev_user = 0u64;
    let _ = sample_cpu_fallback(&mut prev_idle, &mut prev_kernel, &mut prev_user);
    let _ = net.sample(0.0);
    let mut pdh_has_baseline = pdh.as_mut().map(|p| p.collect_baseline()).unwrap_or(false);

    let mut last_dwm_refresh = 0u64;
    let mut last_tick = Instant::now();
    let mut prev_thread_100ns = current_thread_cpu_100ns();
    let mut first_delta_done = false;
    let mut last_wake_sig: Option<WakeSignature> = None;

    loop {
        let (cadence, include_processes) = {
            let (lock, cv) = &*ctrl;
            let mut g = match lock.lock() {
                Ok(g) => g,
                Err(_) => break,
            };
            while g.cadence == TelemetryCadence::Paused && !g.stop {
                g = match cv.wait(g) {
                    Ok(g) => g,
                    Err(_) => return,
                };
                last_tick = Instant::now();
            }
            if g.stop {
                break;
            }
            let wait_dur = match g.cadence {
                TelemetryCadence::Active1000Ms => Duration::from_millis(1000),
                TelemetryCadence::CollapsedPeek2000Ms => Duration::from_millis(2000),
                TelemetryCadence::Idle3000Ms => Duration::from_millis(3000),
                TelemetryCadence::Paused => Duration::from_millis(1000),
            };
            let (g2, _) = match cv.wait_timeout(g, wait_dur) {
                Ok(r) => r,
                Err(_) => break,
            };
            if g2.stop {
                break;
            }
            if g2.cadence == TelemetryCadence::Paused {
                continue;
            }
            (g2.cadence, g2.include_processes)
        };

        let dt = last_tick.elapsed().as_secs_f64().max(0.1);
        last_tick = Instant::now();

        let (pdh_cpu, pdh_gpu) = if let Some(ref mut p) = pdh {
            if pdh_has_baseline {
                p.collect_and_read()
            } else {
                pdh_has_baseline = p.collect_baseline();
                (None, None)
            }
        } else {
            (None, None)
        };

        let fallback_cpu = sample_cpu_fallback(&mut prev_idle, &mut prev_kernel, &mut prev_user);
        let cpu_pct = if first_delta_done {
            pdh_cpu.or(Some(fallback_cpu))
        } else {
            first_delta_done = true;
            pdh_cpu
        };
        if let Some(c) = cpu_pct {
            cpu_ring.push(c);
        }
        let (cpu_history, cpu_history_len) = cpu_ring.as_array();

        let top_processes = if include_processes {
            proc_was_active = true;
            let res = proc_sampler.sample_top_3();
            process_snapshot_calls.store(proc_sampler.snapshot_calls(), Ordering::Relaxed);
            res
        } else {
            if proc_was_active {
                proc_sampler.reset();
                proc_was_active = false;
            }
            Vec::new()
        };

        let (ram_used_gb, ram_total_gb, ram_pct) = sample_global_memory();
        let (dxgi_used_mb, dxgi_total_mb) = dxgi.sample();

        let (gpu_pct, vram_used_mb, vram_total_mb, gpu_temp_c) = if let Some(nv) = nvml
            .as_ref()
            .and_then(|h| h.sample())
        {
            let combined_gpu = match pdh_gpu {
                Some(p) => Some(p.max(nv.gpu_pct)),
                None => Some(nv.gpu_pct),
            };
            (
                combined_gpu,
                nv.vram_used_mb.max(dxgi_used_mb),
                nv.vram_total_mb.max(dxgi_total_mb),
                nv.gpu_temp_c,
            )
        } else {
            (pdh_gpu, dxgi_used_mb, dxgi_total_mb, None)
        };

        let cpu_temp_c = cpu_temp.read_celsius();
        let (net_down_mb_s, net_up_mb_s) = net.sample(dt);
        let dwm_fps = sample_dwm_refresh_fps(&mut last_dwm_refresh, dt);
        let fps_text = match fps_method {
            FpsMethod::EtwPresent => format!("{dwm_fps:.0} FPS (ETW)"),
            FpsMethod::DwmFallbackNeedsPrivilege => format!("~{dwm_fps:.0} Hz"),
        };

        let cur_thread_100ns = current_thread_cpu_100ns();
        let d_cpu_100ns = cur_thread_100ns.saturating_sub(prev_thread_100ns);
        prev_thread_100ns = cur_thread_100ns;
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get() as f64)
            .unwrap_or(1.0);
        let telemetry_cpu_pct =
            ((d_cpu_100ns as f64 / (dt * 10_000_000.0 * cpus)) * 100.0) as f32;

        let snap = TelemetrySnapshot {
            active: true,
            cpu_pct,
            ram_used_gb,
            ram_total_gb,
            ram_pct,
            gpu_pct,
            vram_used_mb,
            vram_total_mb,
            gpu_temp_c,
            cpu_temp_c,
            net_down_mb_s,
            net_up_mb_s,
            fps_text,
            telemetry_cpu_pct,
            cpu_history,
            cpu_history_len,
            top_processes,
        };

        let wake_sig = match cadence {
            TelemetryCadence::CollapsedPeek2000Ms => {
                let (c, r, g) = snap.collapsed_peek_signature();
                WakeSignature::CollapsedPeek {
                    cpu_pct: c,
                    ram_pct: r,
                    gpu_pct: g,
                }
            }
            _ => WakeSignature::Full(snap.display_signature()),
        };

        if let Ok(mut g) = latest.lock() {
            *g = snap;
        }
        if last_wake_sig != Some(wake_sig) {
            last_wake_sig = Some(wake_sig);
            wake();
        }
    }
}

pub fn sample_global_memory() -> (f64, f64, f32) {
    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe {
        if GlobalMemoryStatusEx(&mut mem).is_ok() && mem.ullTotalPhys > 0 {
            let used = mem.ullTotalPhys.saturating_sub(mem.ullAvailPhys);
            let div = 1024.0 * 1024.0 * 1024.0;
            let used_gb = used as f64 / div;
            let total_gb = mem.ullTotalPhys as f64 / div;
            let pct = ((used as f64 / mem.ullTotalPhys as f64) * 100.0) as f32;
            return (used_gb, total_gb, pct);
        }
    }
    (0.0, 0.0, 0.0)
}

struct DxgiVramSampler {
    _factory: Option<IDXGIFactory1>,
    adapter: Option<IDXGIAdapter3>,
    total_mb: f32,
    factory_creations: u64,
}

impl DxgiVramSampler {
    fn new() -> Self {
        let mut s = Self {
            _factory: None,
            adapter: None,
            total_mb: 0.0,
            factory_creations: 0,
        };
        s.recreate();
        s
    }

    fn recreate(&mut self) {
        self._factory = None;
        self.adapter = None;
        self.total_mb = 0.0;
        self.factory_creations = self.factory_creations.saturating_add(1);

        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                return;
            };
            let mut best_dedicated = 0usize;
            let mut best_adapter: Option<IDXGIAdapter3> = None;
            let mut best_total_mb = 0.0f32;
            let mut idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(idx) {
                idx += 1;
                if let Ok(desc) = adapter.GetDesc1() {
                    if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                        continue;
                    }
                    if let Ok(adapter3) = adapter.cast::<IDXGIAdapter3>() {
                        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                        if adapter3
                            .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
                            .is_ok()
                            && desc.DedicatedVideoMemory >= best_dedicated
                        {
                            best_dedicated = desc.DedicatedVideoMemory;
                            best_total_mb = desc.DedicatedVideoMemory as f32 / (1024.0 * 1024.0);
                            best_adapter = Some(adapter3);
                        }
                    }
                }
            }
            if best_adapter.is_some() {
                self._factory = Some(factory);
                self.adapter = best_adapter;
                self.total_mb = best_total_mb;
            }
        }
    }

    fn sample(&mut self) -> (f32, f32) {
        let Some(ref adapter3) = self.adapter else {
            return (0.0, 0.0);
        };
        unsafe {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            if adapter3
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
                .is_ok()
            {
                return (info.CurrentUsage as f32 / (1024.0 * 1024.0), self.total_mb);
            }
            // Device reset or adapter invalidation: re-create factory + adapter once and retry.
            self.recreate();
            if let Some(ref retry_adapter) = self.adapter {
                let mut retry_info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                if retry_adapter
                    .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut retry_info)
                    .is_ok()
                {
                    return (
                        retry_info.CurrentUsage as f32 / (1024.0 * 1024.0),
                        self.total_mb,
                    );
                }
            }
        }
        (0.0, 0.0)
    }
}

fn sample_dwm_refresh_fps(prev_count: &mut u64, dt: f64) -> f64 {
    unsafe {
        let mut ti = DWM_TIMING_INFO {
            cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
            ..Default::default()
        };
        if DwmGetCompositionTimingInfo(None, &mut ti).is_ok() {
            let cur = ti.cRefresh;
            let fps = if *prev_count > 0 && cur > *prev_count {
                (cur - *prev_count) as f64 / dt
            } else if ti.rateRefresh.uiDenominator > 0 {
                ti.rateRefresh.uiNumerator as f64 / ti.rateRefresh.uiDenominator as f64
            } else {
                60.0
            };
            *prev_count = cur;
            return fps.clamp(1.0, 500.0);
        }
    }
    60.0
}

fn sample_cpu_fallback(prev_idle: &mut u64, prev_kernel: &mut u64, prev_user: &mut u64) -> f32 {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_err() {
            return 0.0;
        }
    }
    let i = ft_u64(idle);
    let k = ft_u64(kernel);
    let u = ft_u64(user);
    let di = i.saturating_sub(*prev_idle);
    let dk = k.saturating_sub(*prev_kernel);
    let du = u.saturating_sub(*prev_user);
    *prev_idle = i;
    *prev_kernel = k;
    *prev_user = u;
    let total = dk + du;
    if total == 0 {
        0.0
    } else {
        (((total.saturating_sub(di)) as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
    }
}

fn current_thread_cpu_100ns() -> u64 {
    let mut c = FILETIME::default();
    let mut e = FILETIME::default();
    let mut k = FILETIME::default();
    let mut u = FILETIME::default();
    unsafe {
        if GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u).is_ok() {
            return ft_u64(k) + ft_u64(u);
        }
    }
    0
}

#[inline]
fn ft_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

struct PdhTelemetry {
    query: isize,
    cpu_counter: Option<isize>,
    gpu_counter: Option<isize>,
    gpu_buf: Vec<u8>,
    luid_sums: Vec<(u64, f64)>,
}

impl PdhTelemetry {
    fn new() -> Option<Self> {
        unsafe {
            let mut query = 0isize;
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let mut cpu_counter = 0isize;
            let cpu_ok = PdhAddEnglishCounterW(
                query,
                w!("\\Processor Information(_Total)\\% Processor Utility"),
                0,
                &mut cpu_counter,
            ) == 0;
            let mut gpu_counter = 0isize;
            let gpu_ok = PdhAddEnglishCounterW(
                query,
                w!("\\GPU Engine(*engtype_3D)\\Utilization Percentage"),
                0,
                &mut gpu_counter,
            ) == 0;
            if !cpu_ok && !gpu_ok {
                PdhCloseQuery(query);
                return None;
            }
            Some(Self {
                query,
                cpu_counter: if cpu_ok { Some(cpu_counter) } else { None },
                gpu_counter: if gpu_ok { Some(gpu_counter) } else { None },
                gpu_buf: vec![0u8; 16 * 1024],
                luid_sums: Vec::with_capacity(8),
            })
        }
    }

    fn collect_baseline(&mut self) -> bool {
        unsafe { PdhCollectQueryData(self.query) == 0 }
    }

    fn collect_and_read(&mut self) -> (Option<f32>, Option<f32>) {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return (None, None);
            }
            let cpu = self.cpu_counter.and_then(|c| {
                let mut val = PDH_FMT_COUNTERVALUE::default();
                if PdhGetFormattedCounterValue(
                    c,
                    PDH_FMT(PDH_FMT_DOUBLE.0 | 0x0000_8000),
                    None,
                    &mut val,
                ) == 0
                {
                    Some((val.Anonymous.doubleValue as f32).clamp(0.0, 100.0))
                } else {
                    None
                }
            });
            let gpu = self.gpu_counter.and_then(|c| self.read_gpu_3d_sum(c));
            (cpu, gpu)
        }
    }

    unsafe fn read_gpu_3d_sum(&mut self, counter: isize) -> Option<f32> {
        const PDH_MORE_DATA_CODE: u32 = 0x8000_07D2;
        if self.gpu_buf.is_empty() {
            self.gpu_buf.resize(16 * 1024, 0);
        }
        let mut buf_size = self.gpu_buf.len() as u32;
        let mut item_count = 0u32;
        let mut status = PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut buf_size,
            &mut item_count,
            Some(self.gpu_buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W),
        );
        if status == PDH_MORE_DATA_CODE {
            if (buf_size as usize) > self.gpu_buf.len() {
                self.gpu_buf.resize(buf_size as usize, 0);
            }
            item_count = 0;
            status = PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                Some(self.gpu_buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W),
            );
        }
        if status != 0 || item_count == 0 {
            return None;
        }
        let items_ptr = self.gpu_buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W;
        let items = std::slice::from_raw_parts(items_ptr, item_count as usize);
        self.luid_sums.clear();
        for item in items {
            let luid = parse_luid_key(item.szName);
            let v = item.FmtValue.Anonymous.doubleValue.max(0.0);
            if let Some(entry) = self.luid_sums.iter_mut().find(|(k, _)| *k == luid) {
                entry.1 += v;
            } else {
                self.luid_sums.push((luid, v));
            }
        }
        let max_gpu = self
            .luid_sums
            .iter()
            .map(|(_, sum)| *sum)
            .fold(0.0f64, f64::max);
        Some(max_gpu.clamp(0.0, 100.0) as f32)
    }
}

impl Drop for PdhTelemetry {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

unsafe fn parse_luid_key(p: PWSTR) -> u64 {
    if p.is_null() {
        return 0;
    }
    let mut len = 0usize;
    while *p.0.add(len) != 0 && len < 256 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(p.0, len);
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut underscores = 0u8;
    for &ch in slice {
        if ch == b'_' as u16 {
            underscores += 1;
            if underscores >= 3 {
                break;
            }
        }
        h ^= ch as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_and_telemetry_probe_match_platform_contracts() {
        let (used_gb, total_gb, pct) = sample_global_memory();
        assert!(total_gb > 0.5);
        assert!(used_gb > 0.0 && used_gb <= total_gb);
        assert!((0.0..=100.0).contains(&pct));

        let _ = probe_etw_dxgi_permission();
        let mut dxgi = DxgiVramSampler::new();
        let (used_vram, total_vram) = dxgi.sample();
        assert!(used_vram >= 0.0 && total_vram >= 0.0);
        let _ = dxgi.sample();
        assert_eq!(dxgi.factory_creations, 1);
    }

    #[test]
    fn pdh_cpu_utility_and_nvml_smoke() {
        let mut pdh = PdhTelemetry::new().expect("PDH query");
        let buf_ptr_before = pdh.gpu_buf.as_ptr();
        assert!(pdh.collect_baseline());
        std::thread::sleep(Duration::from_millis(1000));
        let (cpu, _gpu) = pdh.collect_and_read();
        let cpu_val = cpu.expect("CPU % Processor Utility delta after 1000ms");
        assert!((0.0..=100.0).contains(&cpu_val));
        let _ = pdh.collect_and_read();
        if pdh.gpu_buf.capacity() == 16 * 1024 {
            assert_eq!(pdh.gpu_buf.as_ptr(), buf_ptr_before);
        }
        if let Some(nv) = NvmlHandle::try_load() {
            let s = nv.sample().expect("NVML sample");
            assert!(s.vram_total_mb > 0.0);
        }
    }

    #[test]
    fn display_signature_quantizes_and_suppresses_unchanged_wakes() {
        let mut a = TelemetrySnapshot {
            active: true,
            cpu_pct: Some(12.2),
            ram_pct: 45.4,
            gpu_pct: Some(8.1),
            cpu_temp_c: Some(54.3),
            gpu_temp_c: Some(41.2),
            net_down_mb_s: 1.24,
            net_up_mb_s: 0.34,
            vram_used_mb: 1024.2,
            ..Default::default()
        };
        let mut b = a.clone();
        b.cpu_pct = Some(12.4);
        b.ram_pct = 45.1;
        b.gpu_pct = Some(8.4);
        b.net_down_mb_s = 1.21;
        b.vram_used_mb = 1024.4;
        assert_eq!(a.display_signature(), b.display_signature());
        assert_eq!(a.collapsed_peek_signature(), b.collapsed_peek_signature());

        b.cpu_pct = Some(13.0);
        assert_ne!(a.display_signature(), b.display_signature());
        assert_ne!(a.collapsed_peek_signature(), b.collapsed_peek_signature());

        a.top_processes.push(ProcessStat {
            name: "app.exe".into(),
            cpu_pct: 4.2,
            ram_mb: 250.0,
        });
        assert_ne!(a.display_signature(), b.display_signature());
    }

    #[test]
    fn telemetry_service_lazy_process_sampling_and_history() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let wakes = Arc::new(AtomicUsize::new(0));
        let w2 = Arc::clone(&wakes);
        let svc = TelemetryService::start(Arc::new(move || {
            w2.fetch_add(1, Ordering::Relaxed);
        }));

        // Initially include_processes is false: wait for 1 tick -> no processes walked
        std::thread::sleep(Duration::from_millis(1200));
        let snap1 = svc.snapshot();
        assert!(snap1.active);
        assert!(snap1.top_processes.is_empty());
        assert_eq!(svc.process_snapshot_calls(), 0);

        // CollapsedPeek2000Ms keeps process sampling disabled and skips CreateToolhelp32Snapshot
        svc.set_cadence(TelemetryCadence::CollapsedPeek2000Ms);
        svc.set_include_processes(false);
        assert_eq!(svc.process_snapshot_calls(), 0);

        // Enable process sampling -> wakes & populates top_processes (<= 3) + cpu_history
        svc.set_cadence(TelemetryCadence::Active1000Ms);
        svc.set_include_processes(true);
        std::thread::sleep(Duration::from_millis(1200));
        let snap2 = svc.snapshot();
        assert!(!snap2.top_processes.is_empty());
        assert!(snap2.top_processes.len() <= 3);
        assert!(snap2.cpu_history_len >= 1);
        assert!(snap2.cpu_history_len <= CPU_HISTORY_CAP);
        let calls_after_enable = svc.process_snapshot_calls();
        assert!(calls_after_enable >= 1);

        // Disabling process sampling stops further CreateToolhelp32Snapshot calls
        svc.set_include_processes(false);
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(svc.process_snapshot_calls(), calls_after_enable);
        assert!(svc.snapshot().top_processes.is_empty());
    }
}
