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
    GetAncestor, GetClassNameW, GetDesktopWindow, GetShellWindow, GetWindow, IsIconic,
    SetWindowPos, ShowWindow, GA_ROOT, GA_ROOTOWNER, GW_OWNER, HWND_TOPMOST,
    SET_WINDOW_POS_FLAGS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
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

#[inline]
unsafe fn is_direct_shell_or_desktop_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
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

/// Returns `true` if `hwnd` is the Windows desktop, shell, or taskbar window,
/// or a child/owned window whose root or owner is a whitelisted shell/desktop window.
///
/// Uses a fixed `[u16; 64]` stack buffer with zero heap allocations.
pub fn is_shell_or_desktop_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    unsafe {
        if is_direct_shell_or_desktop_window(hwnd) {
            return true;
        }
        // Catch desktop/taskbar child controls (e.g. SysListView32 FolderView under SHELLDLL_DefView -> Progman/WorkerW).
        // Never check GA_PARENT here because top-level app windows have GetDesktopWindow() as parent.
        let root = GetAncestor(hwnd, GA_ROOT);
        if !root.is_invalid() && root != hwnd && is_direct_shell_or_desktop_window(root) {
            return true;
        }
        let root_owner = GetAncestor(hwnd, GA_ROOTOWNER);
        if !root_owner.is_invalid()
            && root_owner != hwnd
            && root_owner != root
            && is_direct_shell_or_desktop_window(root_owner)
        {
            return true;
        }
        let mut cur = hwnd;
        for _ in 0..8 {
            let Ok(owner) = GetWindow(cur, GW_OWNER) else {
                break;
            };
            if owner.is_invalid() || owner == cur {
                break;
            }
            if is_direct_shell_or_desktop_window(owner) {
                return true;
            }
            cur = owner;
        }
        false
    }
}

/// Pure `WINDOWPOS` sanitizer for `WM_WINDOWPOSCHANGING`:
/// keeps `HWND_TOPMOST` Z-order (`SWP_NOZORDER` cleared, `hwndInsertAfter = HWND_TOPMOST`),
/// strips `SWP_HIDEWINDOW` unless explicitly hidden, and leaves `x, y, cx, cy` and
/// `SWP_NOACTIVATE`/`SWP_NOMOVE`/`SWP_NOSIZE` untouched.
#[inline]
pub fn sanitize_windowpos(wp: &mut WINDOWPOS, explicitly_hidden: bool) {
    wp.hwndInsertAfter = HWND_TOPMOST;
    wp.flags &= !SWP_NOZORDER;
    if !explicitly_hidden {
        wp.flags &= !SWP_HIDEWINDOW;
    }
}

/// Computes `SetWindowPos` flags for `reassert_topmost_no_resize` without moving,
/// resizing, or activating the overlay window.
#[inline]
pub const fn reassert_topmost_flags(explicitly_hidden: bool) -> SET_WINDOW_POS_FLAGS {
    let base = SET_WINDOW_POS_FLAGS(SWP_NOMOVE.0 | SWP_NOSIZE.0 | SWP_NOACTIVATE.0);
    if explicitly_hidden {
        base
    } else {
        SET_WINDOW_POS_FLAGS(base.0 | SWP_SHOWWINDOW.0)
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
    let explicitly_hidden = is_explicitly_hidden();
    if !explicitly_hidden && IsIconic(hwnd).as_bool() {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let flags = reassert_topmost_flags(explicitly_hidden);
    let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, FindWindowW, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOP, SWP_NOMOVE, SWP_NOSIZE,
    };

    fn hidden_flag_lock() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    struct ResetExplicitHidden;
    impl Drop for ResetExplicitHidden {
        fn drop(&mut self) {
            set_explicitly_hidden(false);
        }
    }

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

        // Case-sensitive exact match and length/non-ASCII boundary checks
        for non_match in [
            "progman",
            "workerw",
            "Progman2",
            "WorkerWEx",
            "Progma",
            "Progman\0",
            "Chrome_WidgetWin_1",
            "MozillaWindowClass",
            "UnrealWindow",
            "ApplicationFrameWindow",
            "Notepad",
            "SysListView32",
            "",
        ] {
            assert!(
                !is_shell_or_desktop_class_utf16(&to_utf16(non_match)),
                "did not expect shell/desktop class match for {non_match}"
            );
        }

        // Non-ASCII UTF-16 code unit with same length as "Progman" must not match
        let non_ascii = [0x0150u16, b'r' as u16, b'o' as u16, b'g' as u16, b'm' as u16, b'a' as u16, b'n' as u16];
        assert!(!is_shell_or_desktop_class_utf16(&non_ascii));
    }

    #[test]
    fn desktop_and_shell_hwnds_and_children_are_detected_headless() {
        unsafe {
            let desktop = GetDesktopWindow();
            assert!(!desktop.is_invalid());
            assert!(is_shell_or_desktop_window(desktop));

            let shell = GetShellWindow();
            if !shell.is_invalid() {
                assert!(is_shell_or_desktop_window(shell));
            }

            if let Ok(progman) = FindWindowW(windows::core::w!("Progman"), None) {
                if !progman.is_invalid() {
                    assert!(is_shell_or_desktop_window(progman));
                    if let Ok(def_view) = FindWindowExW(
                        progman,
                        None,
                        windows::core::w!("SHELLDLL_DefView"),
                        None,
                    ) {
                        if !def_view.is_invalid() {
                            assert!(is_shell_or_desktop_window(def_view));
                            if let Ok(folder_view) = FindWindowExW(
                                def_view,
                                None,
                                windows::core::w!("SysListView32"),
                                None,
                            ) {
                                if !folder_view.is_invalid() {
                                    assert!(
                                        is_shell_or_desktop_window(folder_view),
                                        "SysListView32 desktop child must resolve via GA_ROOT to Progman/WorkerW"
                                    );
                                }
                            }
                        }
                    }
                }
            }

            if let Ok(tray) = FindWindowW(windows::core::w!("Shell_TrayWnd"), None) {
                if !tray.is_invalid() {
                    assert!(is_shell_or_desktop_window(tray));
                }
            }
            if let Ok(sec_tray) = FindWindowW(windows::core::w!("Shell_SecondaryTrayWnd"), None) {
                if !sec_tray.is_invalid() {
                    assert!(is_shell_or_desktop_window(sec_tray));
                }
            }

            assert!(!is_shell_or_desktop_window(HWND::default()));
            assert!(!is_shell_or_desktop_window(HWND(0x1234usize as *mut core::ffi::c_void)));
        }
    }

    #[test]
    fn sanitize_windowpos_handles_combined_win_d_flags_and_preserves_bounds() {
        let sibling_hwnd = HWND(0xCAFEusize as *mut core::ffi::c_void);
        for insert_after in [HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOP, HWND::default(), sibling_hwnd] {
            for flags in [
                SWP_NOZORDER | SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                SWP_HIDEWINDOW | SWP_NOACTIVATE,
                SWP_NOZORDER | SWP_NOACTIVATE,
                SWP_HIDEWINDOW,
            ] {
                let mut wp = WINDOWPOS {
                    hwnd: HWND(0x1234usize as *mut core::ffi::c_void),
                    hwndInsertAfter: insert_after,
                    x: 640,
                    y: 0,
                    cx: 800,
                    cy: 475,
                    flags,
                };
                sanitize_windowpos(&mut wp, false);

                assert_eq!(wp.hwndInsertAfter, HWND_TOPMOST);
                assert_eq!(wp.flags & SWP_NOZORDER, SET_WINDOW_POS_FLAGS(0));
                assert_eq!(wp.flags & SWP_HIDEWINDOW, SET_WINDOW_POS_FLAGS(0));
                assert_eq!(wp.flags & SWP_NOACTIVATE, flags & SWP_NOACTIVATE);
                assert_eq!(
                    wp.flags & (SWP_NOMOVE | SWP_NOSIZE),
                    flags & (SWP_NOMOVE | SWP_NOSIZE)
                );
                assert_eq!((wp.x, wp.y, wp.cx, wp.cy), (640, 0, 800, 475));
            }
        }
    }

    #[test]
    fn windowposchanging_preserves_topmost_and_bounds_and_strips_hide_unless_explicit() {
        let _lock = hidden_flag_lock();
        let _reset = ResetExplicitHidden;
        set_explicitly_hidden(false);

        // Null lparam must be a safe no-op
        unsafe {
            handle_windowposchanging(HWND::default(), LPARAM(0));
        }

        let mut wp = WINDOWPOS {
            hwnd: HWND(0x1234usize as *mut core::ffi::c_void),
            hwndInsertAfter: HWND_BOTTOM,
            x: 640,
            y: 0,
            cx: 800,
            cy: 475,
            flags: SWP_NOZORDER | SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        };
        unsafe {
            handle_windowposchanging(wp.hwnd, LPARAM(&mut wp as *mut WINDOWPOS as isize));
        }

        assert_eq!(wp.hwndInsertAfter, HWND_TOPMOST);
        assert_eq!(wp.flags & SWP_NOZORDER, SET_WINDOW_POS_FLAGS(0));
        assert_eq!(wp.flags & SWP_HIDEWINDOW, SET_WINDOW_POS_FLAGS(0));
        assert_eq!(wp.flags & SWP_NOACTIVATE, SWP_NOACTIVATE);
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
        assert_eq!(wp_demote.flags & SWP_NOZORDER, SET_WINDOW_POS_FLAGS(0));
        assert_eq!((wp_demote.x, wp_demote.y, wp_demote.cx, wp_demote.cy), (100, 20, 640, 380));

        // Explicit hide preserves SWP_HIDEWINDOW while still keeping HWND_TOPMOST and clearing SWP_NOZORDER
        set_explicitly_hidden(true);
        assert!(is_explicitly_hidden());
        let mut wp_explicit_hide = WINDOWPOS {
            hwnd: HWND(0x1234usize as *mut core::ffi::c_void),
            hwndInsertAfter: HWND_BOTTOM,
            x: 640,
            y: 0,
            cx: 800,
            cy: 475,
            flags: SWP_NOZORDER | SWP_HIDEWINDOW | SWP_NOACTIVATE,
        };
        unsafe {
            handle_windowposchanging(
                wp_explicit_hide.hwnd,
                LPARAM(&mut wp_explicit_hide as *mut WINDOWPOS as isize),
            );
        }
        assert_eq!(wp_explicit_hide.hwndInsertAfter, HWND_TOPMOST);
        assert_eq!(wp_explicit_hide.flags & SWP_NOZORDER, SET_WINDOW_POS_FLAGS(0));
        assert_eq!(wp_explicit_hide.flags & SWP_HIDEWINDOW, SWP_HIDEWINDOW);
        assert_eq!(wp_explicit_hide.flags & SWP_NOACTIVATE, SWP_NOACTIVATE);
    }

    #[test]
    fn reassert_topmost_flags_never_move_resize_or_activate() {
        let visible_flags = reassert_topmost_flags(false);
        assert_eq!(
            visible_flags,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW
        );
        assert_eq!(visible_flags & SWP_NOZORDER, SET_WINDOW_POS_FLAGS(0));
        assert_eq!(visible_flags & SWP_HIDEWINDOW, SET_WINDOW_POS_FLAGS(0));

        let hidden_flags = reassert_topmost_flags(true);
        assert_eq!(hidden_flags, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        assert_eq!(hidden_flags & SWP_SHOWWINDOW, SET_WINDOW_POS_FLAGS(0));
        assert_eq!(hidden_flags & SWP_NOZORDER, SET_WINDOW_POS_FLAGS(0));
        assert_eq!(hidden_flags & SWP_HIDEWINDOW, SET_WINDOW_POS_FLAGS(0));

        unsafe {
            reassert_topmost_no_resize(HWND::default());
        }
    }
}
