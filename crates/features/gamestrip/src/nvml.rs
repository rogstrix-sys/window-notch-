//! Dynamic in-process `nvml.dll` loader for NVIDIA GPU utilization, VRAM, and core temp.
//! Zero `nvidia-smi.exe` child processes are ever spawned.

use std::ffi::c_void;

use windows::core::{s, w};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

type NvmlReturn = i32;
type NvmlDevice = *mut c_void;

type FnInit = unsafe extern "C" fn() -> NvmlReturn;
type FnShutdown = unsafe extern "C" fn() -> NvmlReturn;
type FnGetCount = unsafe extern "C" fn(*mut u32) -> NvmlReturn;
type FnGetHandle = unsafe extern "C" fn(u32, *mut NvmlDevice) -> NvmlReturn;
type FnGetUtil = unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn;
type FnGetMem = unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn;
type FnGetTemp = unsafe extern "C" fn(NvmlDevice, u32, *mut u32) -> NvmlReturn;

#[derive(Debug, Clone, Copy, Default)]
pub struct NvmlSample {
    pub gpu_pct: f32,
    pub vram_used_mb: f32,
    pub vram_total_mb: f32,
    pub gpu_temp_c: Option<f32>,
}

pub struct NvmlHandle {
    module: HMODULE,
    device: NvmlDevice,
    fn_shutdown: FnShutdown,
    fn_get_util: FnGetUtil,
    fn_get_mem: FnGetMem,
    fn_get_temp: Option<FnGetTemp>,
}

unsafe impl Send for NvmlHandle {}

impl NvmlHandle {
    pub fn try_load() -> Option<Self> {
        unsafe {
            let candidates = [
                w!("nvml.dll"),
                w!("C:\\Windows\\System32\\nvml.dll"),
                w!("C:\\Program Files\\NVIDIA Corporation\\NVSMI\\nvml.dll"),
            ];
            let mut module = None;
            for path in candidates {
                if let Ok(m) = LoadLibraryW(path) {
                    module = Some(m);
                    break;
                }
            }
            let module = module?;

            let fn_init: FnInit =
                std::mem::transmute(GetProcAddress(module, s!("nvmlInit_v2"))?);
            let fn_shutdown: FnShutdown =
                std::mem::transmute(GetProcAddress(module, s!("nvmlShutdown"))?);
            let fn_get_count: FnGetCount =
                std::mem::transmute(GetProcAddress(module, s!("nvmlDeviceGetCount_v2"))?);
            let fn_get_handle: FnGetHandle =
                std::mem::transmute(GetProcAddress(module, s!("nvmlDeviceGetHandleByIndex_v2"))?);
            let fn_get_util: FnGetUtil =
                std::mem::transmute(GetProcAddress(module, s!("nvmlDeviceGetUtilizationRates"))?);
            let fn_get_mem: FnGetMem =
                std::mem::transmute(GetProcAddress(module, s!("nvmlDeviceGetMemoryInfo"))?);
            let fn_get_temp: Option<FnGetTemp> = GetProcAddress(module, s!("nvmlDeviceGetTemperature"))
                .map(|f| std::mem::transmute(f));

            if fn_init() != 0 {
                let _ = FreeLibrary(module);
                return None;
            }
            let mut count = 0u32;
            if fn_get_count(&mut count) != 0 || count == 0 {
                let _ = fn_shutdown();
                let _ = FreeLibrary(module);
                return None;
            }
            let mut device: NvmlDevice = std::ptr::null_mut();
            if fn_get_handle(0, &mut device) != 0 || device.is_null() {
                let _ = fn_shutdown();
                let _ = FreeLibrary(module);
                return None;
            }

            Some(Self {
                module,
                device,
                fn_shutdown,
                fn_get_util,
                fn_get_mem,
                fn_get_temp,
            })
        }
    }

    pub fn sample(&self) -> Option<NvmlSample> {
        unsafe {
            let mut util = NvmlUtilization::default();
            if (self.fn_get_util)(self.device, &mut util) != 0 {
                return None;
            }
            let mut mem = NvmlMemory::default();
            if (self.fn_get_mem)(self.device, &mut mem) != 0 {
                return None;
            }
            let gpu_temp_c = self.fn_get_temp.and_then(|f| {
                let mut t = 0u32;
                if f(self.device, 0, &mut t) == 0 && t > 0 && t < 130 {
                    Some(t as f32)
                } else {
                    None
                }
            });
            Some(NvmlSample {
                gpu_pct: (util.gpu as f32).clamp(0.0, 100.0),
                vram_used_mb: mem.used as f32 / (1024.0 * 1024.0),
                vram_total_mb: mem.total as f32 / (1024.0 * 1024.0),
                gpu_temp_c,
            })
        }
    }
}

impl Drop for NvmlHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.fn_shutdown)();
            let _ = FreeLibrary(self.module);
        }
    }
}
