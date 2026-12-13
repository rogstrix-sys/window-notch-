//! Real-time Network Up/Down MB/s via Win32 `GetIfEntry2` byte-counter deltas
//! on cached hardware interface LUIDs (refreshing `GetIfTable2` only on init, error, or 30s).

use std::time::{Duration, Instant};

use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfEntry2, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2,
};
use windows::Win32::NetworkManagement::Ndis::{
    IfOperStatusUp, MediaConnectStateConnected, NET_LUID_LH,
};

const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const LUID_REFRESH_INTERVAL: Duration = Duration::from_secs(30);

pub struct NetSampler {
    cached_luids: Vec<NET_LUID_LH>,
    last_enum: Option<Instant>,
    prev_rx: u64,
    prev_tx: u64,
    initialized: bool,
}

impl Default for NetSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl NetSampler {
    pub fn new() -> Self {
        let mut cached_luids = Vec::with_capacity(4);
        let ok = enumerate_hw_luids(&mut cached_luids);
        Self {
            cached_luids,
            last_enum: if ok { Some(Instant::now()) } else { None },
            prev_rx: 0,
            prev_tx: 0,
            initialized: false,
        }
    }

    /// Returns `(down_mb_s, up_mb_s)` over `dt_secs`. First call initializes baseline and returns `(0.0, 0.0)`.
    pub fn sample(&mut self, dt_secs: f64) -> (f64, f64) {
        let needs_refresh = self
            .last_enum
            .map(|t| t.elapsed() >= LUID_REFRESH_INTERVAL)
            .unwrap_or(true);
        if needs_refresh {
            let changed = enumerate_hw_luids(&mut self.cached_luids);
            self.last_enum = Some(Instant::now());
            if changed {
                self.initialized = false;
            }
        }

        let (rx, tx, any_err) = read_cached_hw_octets(&self.cached_luids);
        if any_err {
            if enumerate_hw_luids(&mut self.cached_luids) {
                self.initialized = false;
            }
            self.last_enum = Some(Instant::now());
            return (0.0, 0.0);
        }

        if !self.initialized || dt_secs <= 0.01 {
            self.prev_rx = rx;
            self.prev_tx = tx;
            self.initialized = true;
            return (0.0, 0.0);
        }
        let d_rx = rx.saturating_sub(self.prev_rx);
        let d_tx = tx.saturating_sub(self.prev_tx);
        self.prev_rx = rx;
        self.prev_tx = tx;
        let scale = 1.0 / (dt_secs * 1024.0 * 1024.0);
        (d_rx as f64 * scale, d_tx as f64 * scale)
    }
}

fn read_cached_hw_octets(luids: &[NET_LUID_LH]) -> (u64, u64, bool) {
    let mut rx_total = 0u64;
    let mut tx_total = 0u64;
    for &luid in luids {
        let mut row = MIB_IF_ROW2 {
            InterfaceLuid: luid,
            ..Default::default()
        };
        if unsafe { GetIfEntry2(&mut row) }.0 != 0 {
            return (0, 0, true);
        }
        if row.OperStatus == IfOperStatusUp
            && row.MediaConnectState == MediaConnectStateConnected
        {
            rx_total = rx_total.saturating_add(row.InOctets);
            tx_total = tx_total.saturating_add(row.OutOctets);
        }
    }
    (rx_total, tx_total, false)
}

/// Refreshes `out_luids` with all hardware non-loopback interface LUIDs.
/// Returns `true` if the set of LUIDs changed.
fn enumerate_hw_luids(out_luids: &mut Vec<NET_LUID_LH>) -> bool {
    unsafe {
        let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table_ptr).0 != 0 || table_ptr.is_null() {
            return false;
        }
        let table = &*table_ptr;
        let rows = std::slice::from_raw_parts(table.Table.as_ptr(), table.NumEntries as usize);
        let prev_len = out_luids.len();
        let mut idx = 0usize;
        let mut changed = false;
        for row in rows {
            let is_hw = (row.InterfaceAndOperStatusFlags._bitfield & 0x01) != 0;
            if is_hw && row.Type != IF_TYPE_SOFTWARE_LOOPBACK {
                let luid_val = row.InterfaceLuid.Value;
                if idx < prev_len {
                    if out_luids[idx].Value != luid_val {
                        out_luids[idx] = row.InterfaceLuid;
                        changed = true;
                    }
                } else {
                    out_luids.push(row.InterfaceLuid);
                    changed = true;
                }
                idx += 1;
            }
        }
        if idx != prev_len {
            out_luids.truncate(idx);
            changed = true;
        }
        FreeMibTable(table_ptr as *const core::ffi::c_void);
        changed
    }
}
