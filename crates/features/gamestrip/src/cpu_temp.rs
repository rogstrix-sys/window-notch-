//! In-process hardware CPU Package / Core (Tctl/Tdie) temperature reader.
//!
//! Explicitly selects `CPU Package` or `Core (Tctl/Tdie)` / `CPU (Tctl/Tdie)` and explicitly
//! ignores generic motherboard/ACPI thermal zones (`TZ.*`, `ACPI`, `Motherboard`, `Chipset`).
//! Reads from in-process sensor bridges (`Global\HWiNFO_SENS_SM2`, `MAHMSharedMemory`,
//! or COM WMI `root\LibreHardwareMonitor` / `root\OpenHardwareMonitor`) with zero child processes.
//! Returns `None` (`null`) when unavailable—never fabricates a fallback or static temperature.

use std::time::{Duration, Instant};

use windows::core::{w, BSTR, PCWSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
};
use windows::Win32::System::Wmi::{
    IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
    WBEM_INFINITE,
};

const HWINFO_SIG: u32 = 0x5369_5748; // "HWiS"
const MAHM_SIG: u32 = 0x4D41_484D; // "MAHM"
const SHM_REPROBE_INTERVAL: Duration = Duration::from_secs(15);

#[inline]
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// Strict zero-alloc filter matching only CPU Package / Tctl/Tdie sensors and rejecting
/// motherboard, storage, fans, memory controllers, and ACPI thermal zones.
pub fn is_cpu_package_sensor(name: &str) -> bool {
    let s = name.trim();
    if s.is_empty() {
        return false;
    }
    for rejected in [
        "acpi",
        "thermalzone",
        "thermal zone",
        "tz.",
        "motherboard",
        "chipset",
        "system",
        "skin",
        "drive",
        "storage",
        "nvme",
        "sata",
        "hdd",
        "ssd",
        "disk",
        "fan",
        "rpm",
        "pump",
        "memory",
        "dimm",
        "dram",
        "spd",
        "imc",
        "gpu",
        "ambient",
        "vrm",
        "soc",
        "pch",
        "mos",
        "aux",
        "coolant",
        "water",
    ] {
        if contains_ascii_ci(s, rejected) {
            return false;
        }
    }
    s.eq_ignore_ascii_case("cpu package")
        || s.eq_ignore_ascii_case("core (tctl/tdie)")
        || s.eq_ignore_ascii_case("cpu (tctl/tdie)")
        || s.eq_ignore_ascii_case("tctl/tdie")
        || s.eq_ignore_ascii_case("cpu temperature")
        || contains_ascii_ci(s, "tctl/tdie")
        || contains_ascii_ci(s, "cpu package")
}

struct SharedMemView {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

impl SharedMemView {
    fn open(name: PCWSTR) -> Option<Self> {
        unsafe {
            let handle = OpenFileMappingW(FILE_MAP_READ.0, false, name).ok()?;
            let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
            if view.Value.is_null() {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle, view })
        }
    }

    #[inline]
    fn base(&self) -> *const u8 {
        self.view.Value as *const u8
    }
}

impl Drop for SharedMemView {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

pub struct CpuTempReader {
    hwinfo_shm: Option<SharedMemView>,
    hwinfo_cached_idx: Option<usize>,
    mahm_shm: Option<SharedMemView>,
    mahm_cached_idx: Option<usize>,
    last_shm_probe: Instant,
    wmi_lhm: Option<IWbemServices>,
    wql_lang: BSTR,
    wql_query: BSTR,
    com_init: bool,
}

impl CpuTempReader {
    pub fn new() -> Self {
        let com_init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        let wmi_lhm = connect_wmi_namespace("root\\LibreHardwareMonitor")
            .or_else(|| connect_wmi_namespace("root\\OpenHardwareMonitor"));
        Self {
            hwinfo_shm: SharedMemView::open(w!("Global\\HWiNFO_SENS_SM2")),
            hwinfo_cached_idx: None,
            mahm_shm: SharedMemView::open(w!("MAHMSharedMemory")),
            mahm_cached_idx: None,
            last_shm_probe: Instant::now(),
            wmi_lhm,
            wql_lang: BSTR::from("WQL"),
            wql_query: BSTR::from("SELECT Name, Value FROM Sensor WHERE SensorType='Temperature'"),
            com_init,
        }
    }

    pub fn read_celsius(&mut self) -> Option<f32> {
        if self.hwinfo_shm.is_none()
            && self.mahm_shm.is_none()
            && self.last_shm_probe.elapsed() >= SHM_REPROBE_INTERVAL
        {
            self.hwinfo_shm = SharedMemView::open(w!("Global\\HWiNFO_SENS_SM2"));
            self.mahm_shm = SharedMemView::open(w!("MAHMSharedMemory"));
            self.last_shm_probe = Instant::now();
        }

        if let Some(ref shm) = self.hwinfo_shm {
            let (temp, valid) = read_hwinfo_from_view(shm.base(), &mut self.hwinfo_cached_idx);
            if !valid {
                self.hwinfo_shm = None;
                self.hwinfo_cached_idx = None;
            } else if let Some(t) = temp {
                return Some(t);
            }
        }

        if let Some(ref shm) = self.mahm_shm {
            let (temp, valid) = read_mahm_from_view(shm.base(), &mut self.mahm_cached_idx);
            if !valid {
                self.mahm_shm = None;
                self.mahm_cached_idx = None;
            } else if let Some(t) = temp {
                return Some(t);
            }
        }

        if let Some(ref svc) = self.wmi_lhm {
            match query_wmi_cpu_temp(svc, &self.wql_lang, &self.wql_query) {
                Ok(Some(t)) => return Some(t),
                Ok(None) => {}
                Err(()) => {
                    self.wmi_lhm = None;
                }
            }
        }
        None
    }
}

impl Default for CpuTempReader {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for CpuTempReader {
    fn drop(&mut self) {
        self.hwinfo_shm.take();
        self.mahm_shm.take();
        self.wmi_lhm.take();
        if self.com_init {
            unsafe { CoUninitialize() };
        }
    }
}

#[inline]
unsafe fn label_matches_cpu(bytes: &[u8]) -> bool {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let slice = &bytes[..end];
    if let Ok(s) = std::str::from_utf8(slice) {
        is_cpu_package_sensor(s)
    } else {
        let lossy = String::from_utf8_lossy(slice);
        is_cpu_package_sensor(&lossy)
    }
}

fn read_hwinfo_from_view(base: *const u8, cached_idx: &mut Option<usize>) -> (Option<f32>, bool) {
    unsafe {
        let sig = (base as *const u32).read_unaligned();
        if sig != HWINFO_SIG {
            return (None, false);
        }
        let r_off = (base.add(32) as *const u32).read_unaligned() as usize;
        let r_sz = (base.add(36) as *const u32).read_unaligned() as usize;
        let r_num = (base.add(40) as *const u32).read_unaligned() as usize;
        if r_sz < 292 || r_num > 4096 {
            return (None, true);
        }

        if let Some(idx) = *cached_idx {
            if idx < r_num {
                let ep = base.add(r_off + idx * r_sz);
                let rtype = (ep as *const i32).read_unaligned();
                if rtype == 1 && label_matches_cpu(std::slice::from_raw_parts(ep.add(12), 128)) {
                    let val = (ep.add(284) as *const f64).read_unaligned();
                    if val.is_finite() && val > 5.0 && val < 125.0 {
                        return (Some(val as f32), true);
                    }
                    return (None, true);
                }
            }
            *cached_idx = None;
        }

        for i in 0..r_num {
            let ep = base.add(r_off + i * r_sz);
            let rtype = (ep as *const i32).read_unaligned();
            if rtype == 1 && label_matches_cpu(std::slice::from_raw_parts(ep.add(12), 128)) {
                *cached_idx = Some(i);
                let val = (ep.add(284) as *const f64).read_unaligned();
                if val.is_finite() && val > 5.0 && val < 125.0 {
                    return (Some(val as f32), true);
                }
                return (None, true);
            }
        }
        (None, true)
    }
}

fn read_mahm_from_view(base: *const u8, cached_idx: &mut Option<usize>) -> (Option<f32>, bool) {
    unsafe {
        let sig = (base as *const u32).read_unaligned();
        if sig != MAHM_SIG {
            return (None, false);
        }
        let hdr_sz = (base.add(8) as *const u32).read_unaligned() as usize;
        let num_entries = (base.add(12) as *const u32).read_unaligned() as usize;
        let entry_sz = (base.add(16) as *const u32).read_unaligned() as usize;
        if entry_sz < 1304 || num_entries > 512 {
            return (None, true);
        }

        if let Some(idx) = *cached_idx {
            if idx < num_entries {
                let ep = base.add(hdr_sz + idx * entry_sz);
                if label_matches_cpu(std::slice::from_raw_parts(ep, 260)) {
                    let val = (ep.add(1300) as *const f32).read_unaligned();
                    if val.is_finite() && val > 5.0 && val < 125.0 {
                        return (Some(val), true);
                    }
                    return (None, true);
                }
            }
            *cached_idx = None;
        }

        for i in 0..num_entries {
            let ep = base.add(hdr_sz + i * entry_sz);
            if label_matches_cpu(std::slice::from_raw_parts(ep, 260)) {
                *cached_idx = Some(i);
                let val = (ep.add(1300) as *const f32).read_unaligned();
                if val.is_finite() && val > 5.0 && val < 125.0 {
                    return (Some(val), true);
                }
                return (None, true);
            }
        }
        (None, true)
    }
}

fn connect_wmi_namespace(ns: &str) -> Option<IWbemServices> {
    unsafe {
        let locator: IWbemLocator =
            CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let ns_bstr = BSTR::from(ns);
        locator
            .ConnectServer(&ns_bstr, &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)
            .ok()
    }
}

fn query_wmi_cpu_temp(
    svc: &IWbemServices,
    wql_lang: &BSTR,
    wql_query: &BSTR,
) -> Result<Option<f32>, ()> {
    unsafe {
        let enumerator = svc
            .ExecQuery(
                wql_lang,
                wql_query,
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .map_err(|_| ())?;

        let mut objs = [const { None }; 8];
        let mut returned = 0u32;
        loop {
            if enumerator
                .Next(WBEM_INFINITE, &mut objs, &mut returned)
                .is_err()
                || returned == 0
            {
                break;
            }
            for obj_opt in objs.iter_mut().take(returned as usize) {
                if let Some(obj) = obj_opt.take() {
                    let mut name_v = VARIANT::default();
                    let mut val_v = VARIANT::default();
                    if obj.Get(w!("Name"), 0, &mut name_v, None, None).is_ok()
                        && obj.Get(w!("Value"), 0, &mut val_v, None, None).is_ok()
                    {
                        let name = name_v.to_string();
                        if is_cpu_package_sensor(&name) {
                            if let Ok(v) = val_v.to_string().trim().parse::<f32>() {
                                if v.is_finite() && v > 5.0 && v < 125.0 {
                                    return Ok(Some(v));
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensor_filter_selects_package_and_rejects_acpi_zones() {
        assert!(is_cpu_package_sensor("CPU Package"));
        assert!(is_cpu_package_sensor("Core (Tctl/Tdie)"));
        assert!(is_cpu_package_sensor("CPU (Tctl/Tdie)"));
        assert!(!is_cpu_package_sensor("TZ.TSZ0"));
        assert!(!is_cpu_package_sensor("ACPI Thermal Zone"));
        assert!(!is_cpu_package_sensor("Motherboard"));
        assert!(!is_cpu_package_sensor("GPU Temperature"));
        assert!(!is_cpu_package_sensor("Drive Temperature"));
        assert!(!is_cpu_package_sensor("Storage NVMe 0"));
        assert!(!is_cpu_package_sensor("Chassis Fan 1"));
        assert!(!is_cpu_package_sensor("Memory Controller"));
        assert!(!is_cpu_package_sensor("DIMM 1 Temperature"));
    }
}
