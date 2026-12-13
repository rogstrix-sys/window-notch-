//! Clipboard history listener, size-capped ring buffer, pin/paste, and password-manager privacy filter.

use std::collections::VecDeque;

use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardOwner, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
    RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

const CF_UNICODETEXT_ID: u32 = 13;
const CF_DIB_ID: u32 = 8;

const PASSWORD_MANAGER_EXES: &[&str] = &[
    "keepass.exe",
    "keepassxc.exe",
    "1password.exe",
    "bitwarden.exe",
    "lastpass.exe",
    "dashlane.exe",
    "enpass.exe",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPayload {
    Text(String),
    ImageDib(Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct ClipboardEntry {
    pub id: u64,
    pub preview: String,
    pub payload: ClipboardPayload,
    pub pinned: bool,
    pub bytes: usize,
}

pub struct ClipboardHistory {
    entries: VecDeque<ClipboardEntry>,
    next_id: u64,
    max_items: usize,
    max_bytes: usize,
    total_bytes: usize,
    suppress_next_change: bool,
}

impl ClipboardHistory {
    pub fn new(max_items: usize, max_mb: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(max_items.max(1)),
            next_id: 1,
            max_items: max_items.max(1),
            max_bytes: max_mb.max(1) * 1024 * 1024,
            total_bytes: 0,
            suppress_next_change: false,
        }
    }

    pub fn set_limits(&mut self, max_items: usize, max_mb: usize) {
        self.max_items = max_items.max(1);
        self.max_bytes = max_mb.max(1) * 1024 * 1024;
        self.evict_excess();
    }

    pub fn entries(&self) -> &VecDeque<ClipboardEntry> {
        &self.entries
    }

    pub fn push(&mut self, payload: ClipboardPayload) {
        let bytes = match &payload {
            ClipboardPayload::Text(s) => s.len(),
            ClipboardPayload::ImageDib(b) => b.len(),
        };
        if bytes == 0 || bytes > self.max_bytes {
            return;
        }
        // Deduplicate against latest entry
        if let Some(front) = self.entries.front() {
            if front.payload == payload {
                return;
            }
        }
        let preview = match &payload {
            ClipboardPayload::Text(s) => {
                let single_line: String = s
                    .chars()
                    .take(80)
                    .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
                    .collect();
                single_line.trim().to_string()
            }
            ClipboardPayload::ImageDib(b) => format!("Image ({:.1} KB)", b.len() as f32 / 1024.0),
        };
        let entry = ClipboardEntry {
            id: self.next_id,
            preview,
            payload,
            pinned: false,
            bytes,
        };
        self.next_id += 1;
        self.total_bytes += bytes;
        self.entries.push_front(entry);
        self.evict_excess();
    }

    pub fn toggle_pin(&mut self, idx: usize) {
        if let Some(e) = self.entries.get_mut(idx) {
            e.pinned = !e.pinned;
        }
    }

    pub fn clear_unpinned(&mut self) {
        self.entries.retain(|e| e.pinned);
        self.total_bytes = self.entries.iter().map(|e| e.bytes).sum();
    }

    fn evict_excess(&mut self) {
        while self.entries.len() > self.max_items || self.total_bytes > self.max_bytes {
            if let Some(pos) = self.entries.iter().rposition(|e| !e.pinned) {
                if let Some(removed) = self.entries.remove(pos) {
                    self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                }
            } else {
                break;
            }
        }
    }

    pub fn capture_from_system(&mut self, hwnd: HWND, ignore_password_managers: bool) -> bool {
        if self.suppress_next_change {
            self.suppress_next_change = false;
            return false;
        }
        if ignore_password_managers && is_sensitive_clipboard() {
            return false;
        }
        if let Some(payload) = read_system_clipboard(hwnd) {
            self.push(payload);
            return true;
        }
        false
    }

    pub fn copy_to_system(&mut self, hwnd: HWND, idx: usize) -> bool {
        let Some(entry) = self.entries.get(idx) else {
            return false;
        };
        self.suppress_next_change = true;
        write_system_clipboard(hwnd, &entry.payload)
    }
}

pub fn attach_listener(hwnd: HWND) -> bool {
    unsafe { AddClipboardFormatListener(hwnd).is_ok() }
}

pub fn detach_listener(hwnd: HWND) {
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
    }
}

fn is_sensitive_clipboard() -> bool {
    unsafe {
        for fmt_name in [
            w!("CanIncludeInClipboardHistory"),
            w!("ExcludeClipboardContentFromMonitorProcessing"),
            w!("ClipboardViewerIgnore"),
        ] {
            let fmt = RegisterClipboardFormatW(fmt_name);
            if fmt != 0 && IsClipboardFormatAvailable(fmt).is_ok() {
                if let Ok(owner) = GetClipboardOwner() {
                    let _ = owner;
                }
                // Check CanIncludeInClipboardHistory: value 0 means excluded;
                // ExcludeClipboardContentFromMonitorProcessing / ClipboardViewerIgnore present means excluded.
                if fmt_name != w!("CanIncludeInClipboardHistory") {
                    return true;
                }
            }
        }
        if let Ok(owner) = GetClipboardOwner() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(owner, Some(&mut pid));
            if pid != 0 {
                if let Ok(proc_h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                    let mut buf = [0u16; 260];
                    let mut len = buf.len() as u32;
                    let ok = QueryFullProcessImageNameW(
                        proc_h,
                        PROCESS_NAME_FORMAT(0),
                        PWSTR(buf.as_mut_ptr()),
                        &mut len,
                    )
                    .is_ok();
                    let _ = CloseHandle(proc_h);
                    if ok {
                        let path = String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase();
                        if PASSWORD_MANAGER_EXES.iter().any(|exe| path.ends_with(exe)) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

fn read_system_clipboard(hwnd: HWND) -> Option<ClipboardPayload> {
    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return None;
        }
        let result = if IsClipboardFormatAvailable(CF_UNICODETEXT_ID).is_ok() {
            GetClipboardData(CF_UNICODETEXT_ID).ok().and_then(|h| {
                let hglob = HGLOBAL(h.0);
                let ptr = GlobalLock(hglob) as *const u16;
                if ptr.is_null() {
                    None
                } else {
                    let mut len = 0usize;
                    while *ptr.add(len) != 0 && len < 256 * 1024 {
                        len += 1;
                    }
                    let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                    let _ = GlobalUnlock(hglob);
                    Some(ClipboardPayload::Text(text))
                }
            })
        } else if IsClipboardFormatAvailable(CF_DIB_ID).is_ok() {
            GetClipboardData(CF_DIB_ID).ok().and_then(|h| {
                let hglob = HGLOBAL(h.0);
                let sz = GlobalSize(hglob);
                let ptr = GlobalLock(hglob) as *const u8;
                if ptr.is_null() || sz == 0 || sz > 8 * 1024 * 1024 {
                    if !ptr.is_null() {
                        let _ = GlobalUnlock(hglob);
                    }
                    None
                } else {
                    let data = std::slice::from_raw_parts(ptr, sz).to_vec();
                    let _ = GlobalUnlock(hglob);
                    Some(ClipboardPayload::ImageDib(data))
                }
            })
        } else {
            None
        };
        let _ = CloseClipboard();
        result
    }
}

fn write_system_clipboard(hwnd: HWND, payload: &ClipboardPayload) -> bool {
    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = match payload {
            ClipboardPayload::Text(s) => {
                let wide: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
                let byte_len = wide.len() * std::mem::size_of::<u16>();
                if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) {
                    let ptr = GlobalLock(hmem) as *mut u16;
                    if !ptr.is_null() {
                        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                        let _ = GlobalUnlock(hmem);
                        if SetClipboardData(CF_UNICODETEXT_ID, HANDLE(hmem.0)).is_ok() {
                            true
                        } else {
                            let _ = GlobalFree(hmem);
                            false
                        }
                    } else {
                        let _ = GlobalFree(hmem);
                        false
                    }
                } else {
                    false
                }
            }
            ClipboardPayload::ImageDib(bytes) => {
                if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) {
                    let ptr = GlobalLock(hmem) as *mut u8;
                    if !ptr.is_null() {
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
                        let _ = GlobalUnlock(hmem);
                        if SetClipboardData(CF_DIB_ID, HANDLE(hmem.0)).is_ok() {
                            true
                        } else {
                            let _ = GlobalFree(hmem);
                            false
                        }
                    } else {
                        let _ = GlobalFree(hmem);
                        false
                    }
                } else {
                    false
                }
            }
        };
        let _ = CloseClipboard();
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_respects_pin_and_caps() {
        let mut h = ClipboardHistory::new(2, 1);
        h.push(ClipboardPayload::Text("first".into()));
        h.push(ClipboardPayload::Text("second".into()));
        h.toggle_pin(1); // "first" is pinned
        h.push(ClipboardPayload::Text("third".into()));
        assert_eq!(h.entries().len(), 2);
        assert!(h.entries().iter().any(|e| e.preview == "first" && e.pinned));
        assert!(h.entries().iter().any(|e| e.preview == "third"));
    }
}
