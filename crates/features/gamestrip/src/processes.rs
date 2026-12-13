//! Native Win32 top-N process sampler and 30-sample CPU history ring buffer.
//!
//! Uses ToolHelp32 (`CreateToolhelp32Snapshot`), `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`,
//! `GetProcessTimes`, and `GetProcessMemoryInfo`. Zero child processes are spawned.

use std::collections::HashMap;
use std::time::Instant;

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

pub const CPU_HISTORY_CAP: usize = 30;

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessStat {
    pub name: String,
    pub cpu_pct: f32,
    pub ram_mb: f32,
}

/// Fixed-capacity 30-sample chronological ring buffer for CPU% sparkline rendering.
#[derive(Debug, Clone)]
pub struct CpuHistoryBuffer {
    buf: [f32; CPU_HISTORY_CAP],
    len: usize,
}

impl Default for CpuHistoryBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuHistoryBuffer {
    pub const fn new() -> Self {
        Self {
            buf: [0.0; CPU_HISTORY_CAP],
            len: 0,
        }
    }

    pub fn push(&mut self, cpu_pct: f32) {
        let val = if cpu_pct.is_finite() {
            cpu_pct.clamp(0.0, 100.0)
        } else {
            0.0
        };
        if self.len < CPU_HISTORY_CAP {
            self.buf[self.len] = val;
            self.len += 1;
        } else {
            self.buf.copy_within(1.., 0);
            self.buf[CPU_HISTORY_CAP - 1] = val;
        }
    }

    pub fn as_array(&self) -> ([f32; CPU_HISTORY_CAP], usize) {
        (self.buf, self.len)
    }

    pub fn clear(&mut self) {
        self.buf = [0.0; CPU_HISTORY_CAP];
        self.len = 0;
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[inline]
fn ft_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

#[derive(Clone, Copy)]
struct TopProcessCandidate {
    cpu_pct: f32,
    ram_mb: f32,
    exe: [u16; 260],
    len: usize,
}

pub struct ProcessSampler {
    prev_times: HashMap<u32, (u64, u64)>,
    next_times: HashMap<u32, (u64, u64)>,
    last_sample: Option<Instant>,
    logical_cpus: f64,
    snapshot_calls: u64,
}

impl Default for ProcessSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessSampler {
    pub fn new() -> Self {
        let logical_cpus = std::thread::available_parallelism()
            .map(|n| n.get() as f64)
            .unwrap_or(1.0)
            .max(1.0);
        Self {
            prev_times: HashMap::with_capacity(256),
            next_times: HashMap::with_capacity(256),
            last_sample: None,
            logical_cpus,
            snapshot_calls: 0,
        }
    }

    pub fn snapshot_calls(&self) -> u64 {
        self.snapshot_calls
    }

    pub fn reset(&mut self) {
        self.prev_times.clear();
        self.next_times.clear();
        self.last_sample = None;
    }

    /// Samples all accessible Win32 processes, computes CPU% deltas normalized by logical CPU
    /// count and WorkingSetSize MB, and returns the top 3 sorted by CPU% descending (RAM MB tie-break).
    pub fn sample_top_3(&mut self) -> Vec<ProcessStat> {
        let now = Instant::now();
        let dt_secs = self
            .last_sample
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(0.0);
        self.next_times.clear();
        self.snapshot_calls = self.snapshot_calls.saturating_add(1);

        let snap = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
            Ok(h) if !h.is_invalid() => OwnedHandle(h),
            _ => return Vec::new(),
        };

        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        let mut top: [Option<TopProcessCandidate>; 3] = [None, None, None];
        let mut ok = unsafe { Process32FirstW(snap.0, &mut pe).is_ok() };
        while ok {
            let pid = pe.th32ProcessID;
            if pid != 0 && pe.szExeFile[0] != 0 {
                if let Ok(proc_h) =
                    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
                {
                    let _guard = OwnedHandle(proc_h);
                    let mut creation = FILETIME::default();
                    let mut exit = FILETIME::default();
                    let mut kernel = FILETIME::default();
                    let mut user = FILETIME::default();
                    let times_ok = unsafe {
                        GetProcessTimes(
                            proc_h,
                            &mut creation,
                            &mut exit,
                            &mut kernel,
                            &mut user,
                        )
                        .is_ok()
                    };

                    if times_ok {
                        let creation_100ns = ft_u64(creation);
                        let total_100ns = ft_u64(kernel).saturating_add(ft_u64(user));
                        let cpu_pct = if dt_secs > 0.05 {
                            match self.prev_times.get(&pid) {
                                Some(&(prev_c, prev_t)) if prev_c == creation_100ns => {
                                    let d_cpu = total_100ns.saturating_sub(prev_t);
                                    ((d_cpu as f64 / (dt_secs * 10_000_000.0 * self.logical_cpus))
                                        * 100.0)
                                        .clamp(0.0, 100.0) as f32
                                }
                                _ => 0.0,
                            }
                        } else {
                            0.0
                        };
                        self.next_times.insert(pid, (creation_100ns, total_100ns));

                        let mut pmc = PROCESS_MEMORY_COUNTERS {
                            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                            ..Default::default()
                        };
                        let mem_ok = unsafe {
                            GetProcessMemoryInfo(proc_h, &mut pmc, pmc.cb).is_ok()
                        };
                        let ram_mb = if mem_ok {
                            pmc.WorkingSetSize as f32 / (1024.0 * 1024.0)
                        } else {
                            0.0
                        };

                        insert_top3(&mut top, cpu_pct, ram_mb, &pe.szExeFile);
                    }
                }
            }
            ok = unsafe { Process32NextW(snap.0, &mut pe).is_ok() };
        }

        std::mem::swap(&mut self.prev_times, &mut self.next_times);
        self.next_times.clear();
        self.last_sample = Some(now);

        let mut out = Vec::with_capacity(3);
        for slot in top.into_iter().flatten() {
            out.push(ProcessStat {
                name: utf16_z_to_string(&slot.exe[..slot.len]),
                cpu_pct: slot.cpu_pct,
                ram_mb: slot.ram_mb,
            });
        }
        out
    }
}

#[inline]
fn insert_top3(
    top: &mut [Option<TopProcessCandidate>; 3],
    cpu_pct: f32,
    ram_mb: f32,
    sz_exe: &[u16; 260],
) {
    let len = sz_exe.iter().position(|&c| c == 0).unwrap_or(sz_exe.len());
    if len == 0 {
        return;
    }
    let beats = |slot: &Option<TopProcessCandidate>| -> bool {
        match slot {
            None => true,
            Some(c) => {
                cpu_pct
                    .total_cmp(&c.cpu_pct)
                    .then_with(|| ram_mb.total_cmp(&c.ram_mb))
                    == std::cmp::Ordering::Greater
            }
        }
    };
    let cand = TopProcessCandidate {
        cpu_pct,
        ram_mb,
        exe: *sz_exe,
        len,
    };
    if beats(&top[0]) {
        top[2] = top[1].take();
        top[1] = top[0].take();
        top[0] = Some(cand);
    } else if beats(&top[1]) {
        top[2] = top[1].take();
        top[1] = Some(cand);
    } else if beats(&top[2]) {
        top[2] = Some(cand);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cpu_history_ring_buffer_caps_at_30_in_chronological_order() {
        let mut ring = CpuHistoryBuffer::new();
        assert_eq!(ring.as_array().1, 0);

        for i in 1..=35 {
            ring.push(i as f32);
        }
        let (arr, len) = ring.as_array();
        assert_eq!(len, CPU_HISTORY_CAP);
        assert_eq!(arr[0], 6.0);
        assert_eq!(arr[29], 35.0);

        ring.push(150.0);
        ring.push(-5.0);
        ring.push(f32::NAN);
        let (arr2, len2) = ring.as_array();
        assert_eq!(len2, 30);
        assert_eq!(arr2[27], 100.0);
        assert_eq!(arr2[28], 0.0);
        assert_eq!(arr2[29], 0.0);
    }

    #[test]
    fn native_process_sampler_returns_valid_top_3() {
        let mut sampler = ProcessSampler::new();
        let first = sampler.sample_top_3();
        assert!(!first.is_empty());
        assert!(first.len() <= 3);
        for p in &first {
            assert!(!p.name.is_empty());
            assert!(p.ram_mb >= 0.0 && p.ram_mb.is_finite());
            assert!((0.0..=100.0).contains(&p.cpu_pct));
        }

        // Burn a tiny slice of CPU in-process then sample delta
        let mut acc = 0u64;
        for i in 0..500_000u64 {
            acc = acc.wrapping_add(i.wrapping_mul(3));
        }
        std::hint::black_box(acc);
        std::thread::sleep(Duration::from_millis(120));

        let second = sampler.sample_top_3();
        assert!(!second.is_empty());
        assert!(second.len() <= 3);
        for w in second.windows(2) {
            let cmp = w[0]
                .cpu_pct
                .total_cmp(&w[1].cpu_pct)
                .then_with(|| w[0].ram_mb.total_cmp(&w[1].ram_mb));
            assert!(cmp != std::cmp::Ordering::Less);
        }
    }
}
