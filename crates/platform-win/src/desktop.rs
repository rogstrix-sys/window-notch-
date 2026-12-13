//! Desktop & Show-Desktop (`Win+D`) compatibility helpers for the Win32 overlay window.
//!
//! Ensures:
//! - Windows shell/desktop windows (`Progman`, `WorkerW`, `SHELLDLL_DefView`,
//!   `Shell_TrayWnd`, `Shell_SecondaryTrayWnd`, `GetDesktopWindow()`, `GetShellWindow()`)
//!   are never misclassified as fullscreen apps.
//! - `WM_WINDOWPOSCHANGING` preserves `HWND_TOPMOST` Z-order and prevents `Win+D`
//!   from hiding/demoting the overlay behind `WorkerW` without moving or resizing it.
//! - `reassert_topmost_no_resize` restores topmost Z-order cleanly in one call.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetDesktopWindow, GetShellWindow, IsIconic, SetWindowPos, ShowWindow,
    HWND_TOPMOST, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, WINDOWPOS,
};

const SHELL_DESKTOP_CLASSES: [&str; 5] = [
    "Progman",
    "WorkerW",
    "SHELLDLL_DefView",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];

static EXPLICITLY_HIDDEN: AtomicBool = AtomicBool::new(false);

/// Marks whether the overlay was explicitly hidden by user/app logic (so
/// `WM_WINDOWPOSCHANGING` allows `SWP_HIDEWINDOW` only when intentional).
#[inline]
pub fn set_explicitly_hidden(hidden: bool) {
    EXPLICITLY_HIDDEN.store(hidden, Ordering::Relaxed);
}

#[inline]
pub fn is_explicitly_hidden() -> bool {
    EXPLICITLY_HIDDEN.load(Ordering::Relaxed)
}

#[inline]
fn utf16_eq_ascii(wide: &[u16], ascii: &str) -> bool {
    let bytes = ascii.as_bytes();
    if wide.len() != bytes.len() {
        return false;
    }
    wide.iter().zip(bytes.iter()).all(|(&w, &b)| w == b as u16)
}

/// Checks whether a UTF-16 class name slice matches one of the whitelisted
/// Windows shell/desktop window classes (case-sensitive exact match, zero alloc).
#[inline]
pub fn is_shell_or_desktop_class_utf16(class_utf16: &[u16]) -> bool {
    SHELL_DESKTOP_CLASSES
        .iter()
        .any(|&name| utf16_eq_ascii(class_utf16, name))
}

/// Returns `true` if `hwnd` is the Windows desktop, shell, or taskbar window.
///
/// Uses a fixed `[u16; 64]` stack buffer with zero heap allocations.
pub fn is_shell_or_desktop_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    unsafe {
        if hwnd == GetDesktopWindow() || hwnd == GetShellWindow() {
            return true;
        }
        let mut buf = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut buf);
        if len <= 0 || (len as usize) >= buf.len() - 1 {
            return false;
        }
        is_shell_or_desktop_class_utf16(&buf[..len as usize])
    }
}

/// Pure `WINDOWPOS` sanitizer for `WM_WINDOWPOSCHANGING`:
/// keeps `HWND_TOPMOST` Z-order (`SWP_NOZORDER` cleared, `hwndInsertAfter = HWND_TOPMOST`),
/// strips `SWP_HIDEWINDOW` unless explicitly hidden, and leaves `x, y, cx, cy` untouched.
#[inline]
pub fn sanitize_windowpos(wp: &mut WINDOWPOS, explicitly_hidden: bool) {
    wp.hwndInsertAfter = HWND_TOPMOST;
    wp.flags &= !SWP_NOZORDER;
    if !explicitly_hidden {
        wp.flags &= !SWP_HIDEWINDOW;
    }
}

/// Handles `WM_WINDOWPOSCHANGING` to prevent Windows Show Desktop (`Win+D`) from
/// demoting or hiding the overlay behind `WorkerW` without moving or resizing it.
///
/// # Safety
/// `lparam` must be a valid pointer to a `WINDOWPOS` struct as provided by Win32 `WM_WINDOWPOSCHANGING`.
pub unsafe fn handle_windowposchanging(_hwnd: HWND, lparam: LPARAM) {
    if lparam.0 == 0 {
        return;
    }
    let wp = &mut *(lparam.0 as *mut WINDOWPOS);
    sanitize_windowpos(wp, is_explicitly_hidden());
}

/// Re-asserts `HWND_TOPMOST` and visibility cleanly without moving, resizing,
/// or activating the overlay window.
///
/// # Safety
/// `hwnd` must be a valid overlay window handle owned by the calling thread.
pub unsafe fn reassert_topmost_no_resize(hwnd: HWND) {
    if hwnd.is_invalid() {
        return;
    }
    if IsIconic(hwnd).as_bool() {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let flags = if is_explicitly_hidden() {
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE
    } else {
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW
    };
    let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, HWND_BOTTOM, HWND_NOTOPMOST, SWP_NOMOVE, SWP_NOSIZE,
    };

    fn to_utf16(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn shell_desktop_class_whitelist_matches_expected_and_rejects_apps() {
        for cls in [
            "Progman",
            "WorkerW",
            "SHELLDLL_DefView",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
        ] {
            assert!(
                is_shell_or_desktop_class_utf16(&to_utf16(cls)),
                "expected shell/desktop class match for {cls}"
            );
        }

        // Case-sensitive exact match required
        for non_match in [
            "progman",
            "workerw",
            "Progman2",
            "WorkerWEx",
            "Chrome_WidgetWin_1",
            "MozillaWindowClass",
            "UnrealWindow",
            "ApplicationFrameWindow",
            "Notepad",
            "",
        ] {
            assert!(
                !is_shell_or_desktop_class_utf16(&to_utf16(non_match)),
                "did not expect shell/desktop class match for {non_match}"
            );
        }
    }

    #[test]
    fn desktop_and_shell_hwnds_are_detected() {
        unsafe {
            let desktop = GetDesktopWindow();
            assert!(!desktop.is_invalid());
            assert!(is_shell_or_desktop_window(desktop));

            let shell = GetShellWindow();
            if !shell.is_invalid() {
                assert!(is_shell_or_desktop_window(shell));
            }

            if let Ok(tray) = FindWindowW(windows::core::w!("Shell_TrayWnd"), None) {
                if !tray.is_invalid() {
                    assert!(is_shell_or_desktop_window(tray));
                }
            }
            assert!(!is_shell_or_desktop_window(HWND::default()));
        }
    }

    #[test]
    fn windowposchanging_preserves_topmost_and_bounds_and_strips_hide_unless_explicit() {
        set_explicitly_hidden(false);

        let mut wp = WINDOWPOS {
            hwnd: HWND(0x1234usize as *mut core::ffi::c_void),
            hwndInsertAfter: HWND_BOTTOM,
            x: 640,
            y: 0,
            cx: 800,
            cy: 475,
            flags: SWP_NOZORDER | SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE,
        };
        unsafe {
            handle_windowposchanging(wp.hwnd, LPARAM(&mut wp as *mut WINDOWPOS as isize));
        }

        assert_eq!(wp.hwndInsertAfter, HWND_TOPMOST);
        assert_eq!(wp.flags & SWP_NOZORDER, windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0));
        assert_eq!(wp.flags & SWP_HIDEWINDOW, windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0));
        assert_eq!(wp.flags & (SWP_NOMOVE | SWP_NOSIZE), SWP_NOMOVE | SWP_NOSIZE);
        assert_eq!((wp.x, wp.y, wp.cx, wp.cy), (640, 0, 800, 475));

        // Demotion via HWND_NOTOPMOST is also overridden to HWND_TOPMOST
        let mut wp_demote = WINDOWPOS {
            hwnd: HWND(0x1234usize as *mut core::ffi::c_void),
            hwndInsertAfter: HWND_NOTOPMOST,
            x: 100,
            y: 20,
            cx: 640,
            cy: 380,
            flags: SWP_NOACTIVATE,
        };
        unsafe {
            handle_windowposchanging(
                wp_demote.hwnd,
                LPARAM(&mut wp_demote as *mut WINDOWPOS as isize),
            );
        }
        assert_eq!(wp_demote.hwndInsertAfter, HWND_TOPMOST);
        assert_eq!((wp_demote.x, wp_demote.y, wp_demote.cx, wp_demote.cy), (100, 20, 640, 380));

        // Explicit hide preserves SWP_HIDEWINDOW while still keeping HWND_TOPMOST
        set_explicitly_hidden(true);
        let mut wp_explicit_hide = WINDOWPOS {
            hwnd: HWND(0x1234usize as *mut core::ffi::c_void),
            hwndInsertAfter: HWND_BOTTOM,
            x: 640,
            y: 0,
            cx: 800,
            cy: 475,
            flags: SWP_NOZORDER | SWP_HIDEWINDOW,
        };
        unsafe {
            handle_windowposchanging(
                wp_explicit_hide.hwnd,
                LPARAM(&mut wp_explicit_hide as *mut WINDOWPOS as isize),
            );
        }
        assert_eq!(wp_explicit_hide.hwndInsertAfter, HWND_TOPMOST);
        assert_eq!(wp_explicit_hide.flags & SWP_HIDEWINDOW, SWP_HIDEWINDOW);
        set_explicitly_hidden(false);
    }
}
