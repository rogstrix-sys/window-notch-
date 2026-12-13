//! Real-time Network Up/Down MB/s via Win32 `GetIfTable2` byte-counter deltas.

use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, MediaConnectStateConnected};

const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;

pub struct NetSampler {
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
        Self {
            prev_rx: 0,
            prev_tx: 0,
            initialized: false,
        }
    }

    /// Returns `(down_mb_s, up_mb_s)` over `dt_secs`. First call initializes baseline and returns `(0.0, 0.0)`.
    pub fn sample(&mut self, dt_secs: f64) -> (f64, f64) {
        let Some((rx, tx)) = read_total_hw_octets() else {
            return (0.0, 0.0);
        };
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

fn read_total_hw_octets() -> Option<(u64, u64)> {
    unsafe {
        let mut table_ptr: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table_ptr).0 != 0 || table_ptr.is_null() {
            return None;
        }
        let table = &*table_ptr;
        let rows = std::slice::from_raw_parts(table.Table.as_ptr(), table.NumEntries as usize);
        let mut rx_total = 0u64;
        let mut tx_total = 0u64;
        for row in rows {
            let is_hw = (row.InterfaceAndOperStatusFlags._bitfield & 0x01) != 0;
            if is_hw
                && row.Type != IF_TYPE_SOFTWARE_LOOPBACK
                && row.OperStatus == IfOperStatusUp
                && row.MediaConnectState == MediaConnectStateConnected
            {
                rx_total = rx_total.saturating_add(row.InOctets);
                tx_total = tx_total.saturating_add(row.OutOctets);
            }
        }
        FreeMibTable(table_ptr as *const core::ffi::c_void);
        Some((rx_total, tx_total))
    }
}
