//! In-process hardware CPU Package / Core (Tctl/Tdie) temperature reader.
//!
//! Explicitly selects `CPU Package` or `Core (Tctl/Tdie)` / `CPU (Tctl/Tdie)` and explicitly
//! ignores generic motherboard/ACPI thermal zones (`TZ.*`, `ACPI`, `Motherboard`, `Chipset`).
//! Reads from in-process sensor bridges (`Global\HWiNFO_SENS_SM2`, `MAHMSharedMemory`,
//! or COM WMI `root\LibreHardwareMonitor` / `root\OpenHardwareMonitor`) with zero child processes.
//! Returns `None` (`null`) when unavailable—never fabricates a fallback or static temperature.

use windows::core::{w, BSTR, VARIANT};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
};
use windows::Win32::System::Wmi::{
    IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
    WBEM_INFINITE,
};

const HWINFO_SIG: u32 = 0x5369_5748; // "HWiS"
const MAHM_SIG: u32 = 0x4D41_484D; // "MAHM"

/// Strict filter matching only CPU Package / Tctl/Tdie sensors and rejecting ACPI/motherboard zones.
pub fn is_cpu_package_sensor(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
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
        "nvme",
        "spd",
        "gpu",
        "ambient",
        "vrm",
        "soc",
    ] {
        if lower.contains(rejected) {
            return false;
        }
    }
    lower == "cpu package"
        || lower == "core (tctl/tdie)"
        || lower == "cpu (tctl/tdie)"
        || lower == "tctl/tdie"
        || lower == "cpu temperature"
        || lower.contains("tctl/tdie")
        || lower.contains("cpu package")
}

pub struct CpuTempReader {
    wmi_lhm: Option<IWbemServices>,
    com_init: bool,
}

impl CpuTempReader {
    pub fn new() -> Self {
        let com_init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        let wmi_lhm = connect_wmi_namespace("root\\LibreHardwareMonitor")
            .or_else(|| connect_wmi_namespace("root\\OpenHardwareMonitor"));
        Self { wmi_lhm, com_init }
    }

    pub fn read_celsius(&mut self) -> Option<f32> {
        if let Some(t) = read_hwinfo_cpu_temp() {
            return Some(t);
        }
        if let Some(t) = read_mahm_cpu_temp() {
            return Some(t);
        }
        if let Some(ref svc) = self.wmi_lhm {
            if let Some(t) = query_wmi_cpu_temp(svc) {
                return Some(t);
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
        self.wmi_lhm.take();
        if self.com_init {
            unsafe { CoUninitialize() };
        }
    }
}

fn read_hwinfo_cpu_temp() -> Option<f32> {
    unsafe {
        let handle = OpenFileMappingW(FILE_MAP_READ.0, false, w!("Global\\HWiNFO_SENS_SM2")).ok()?;
        let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            let _ = CloseHandle(handle);
            return None;
        }
        let base = view.Value as *const u8;
        let sig = (base as *const u32).read_unaligned();
        let mut found = None;
        if sig == HWINFO_SIG {
            let r_off = (base.add(32) as *const u32).read_unaligned() as usize;
            let r_sz = (base.add(36) as *const u32).read_unaligned() as usize;
            let r_num = (base.add(40) as *const u32).read_unaligned() as usize;
            if r_sz >= 292 && r_num <= 4096 {
                for i in 0..r_num {
                    let ep = base.add(r_off + i * r_sz);
                    let rtype = (ep as *const i32).read_unaligned();
                    if rtype == 1 {
                        let label_bytes = std::slice::from_raw_parts(ep.add(12), 128);
                        let end = label_bytes
                            .iter()
                            .position(|&b| b == 0)
                            .unwrap_or(label_bytes.len());
                        let label = String::from_utf8_lossy(&label_bytes[..end]);
                        if is_cpu_package_sensor(&label) {
                            let val = (ep.add(284) as *const f64).read_unaligned();
                            if val.is_finite() && val > 5.0 && val < 125.0 {
                                found = Some(val as f32);
                                break;
                            }
                        }
                    }
                }
            }
        }
        let _ = UnmapViewOfFile(view);
        let _ = CloseHandle(handle);
        found
    }
}

fn read_mahm_cpu_temp() -> Option<f32> {
    unsafe {
        let handle = OpenFileMappingW(FILE_MAP_READ.0, false, w!("MAHMSharedMemory")).ok()?;
        let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            let _ = CloseHandle(handle);
            return None;
        }
        let base = view.Value as *const u8;
        let sig = (base as *const u32).read_unaligned();
        let mut found = None;
        if sig == MAHM_SIG {
            let hdr_sz = (base.add(8) as *const u32).read_unaligned() as usize;
            let num_entries = (base.add(12) as *const u32).read_unaligned() as usize;
            let entry_sz = (base.add(16) as *const u32).read_unaligned() as usize;
            if entry_sz >= 1304 && num_entries <= 512 {
                for i in 0..num_entries {
                    let ep = base.add(hdr_sz + i * entry_sz);
                    let name_bytes = std::slice::from_raw_parts(ep, 260);
                    let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(260);
                    let label = String::from_utf8_lossy(&name_bytes[..end]);
                    if is_cpu_package_sensor(&label) {
                        let val = (ep.add(1300) as *const f32).read_unaligned();
                        if val.is_finite() && val > 5.0 && val < 125.0 {
                            found = Some(val);
                            break;
                        }
                    }
                }
            }
        }
        let _ = UnmapViewOfFile(view);
        let _ = CloseHandle(handle);
        found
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

fn query_wmi_cpu_temp(svc: &IWbemServices) -> Option<f32> {
    unsafe {
        let enumerator = svc
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from("SELECT Name, Value FROM Sensor WHERE SensorType='Temperature'"),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .ok()?;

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
                                    return Some(v);
                                }
                            }
                        }
                    }
                }
            }
        }
        None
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
    }
}
