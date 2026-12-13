//! Cursor management (`WM_SETCURSOR` -> cached `IDC_ARROW`) and asymmetric hover hysteresis
//! (14ms enter / 16ms exit) so border jitter never triggers spurious `PointerEntered` /
//! `PointerLeft` transitions.

use std::sync::OnceLock;
use std::time::Instant;

use windows::Win32::Foundation::{LPARAM, LRESULT};
use windows::Win32::UI::WindowsAndMessaging::{
    LoadCursorW, SetCursor, HCURSOR, HTCLIENT, IDC_ARROW,
};

/// Default enter hover debounce window in milliseconds.
pub const DEFAULT_ENTER_HYSTERESIS_MS: u64 = 14;
/// Default exit hover debounce window in milliseconds.
pub const DEFAULT_EXIT_HYSTERESIS_MS: u64 = 16;
/// Default enter/exit hover debounce alias (14ms enter).
pub const DEFAULT_HOVER_HYSTERESIS_MS: u64 = DEFAULT_ENTER_HYSTERESIS_MS;

static ARROW_CURSOR: OnceLock<isize> = OnceLock::new();
static MONO_ORIGIN: OnceLock<Instant> = OnceLock::new();

/// Returns monotonic milliseconds since process start (backed by `Instant` / QPC).
#[inline]
pub fn monotonic_ms() -> u64 {
    let origin = MONO_ORIGIN.get_or_init(Instant::now);
    origin.elapsed().as_millis() as u64
}

/// Returns the cached shared system `IDC_ARROW` cursor handle.
///
/// Shared system cursors loaded with `LoadCursorW(None, IDC_ARROW)` do not require
/// `DestroyCursor` and remain valid for the process lifetime.
pub fn cached_arrow_cursor() -> HCURSOR {
    let raw = *ARROW_CURSOR.get_or_init(|| unsafe {
        LoadCursorW(None, IDC_ARROW)
            .map(|h| h.0 as isize)
            .unwrap_or(0)
    });
    HCURSOR(raw as *mut core::ffi::c_void)
}

/// Handles `WM_SETCURSOR` by setting the cached `IDC_ARROW` cursor whenever the
/// hit-test code (`LOWORD(lparam)`) is `HTCLIENT` (inside the active pill/card).
///
/// Returns `Some(LRESULT(1))` (`TRUE`) when handled so Windows does not fall back
/// to a stale `IDC_APPSTARTING` loading spinner or underlying window cursor.
pub fn handle_setcursor(lparam: LPARAM) -> Option<LRESULT> {
    let hit_test = (lparam.0 & 0xFFFF) as u16 as u32;
    if hit_test == HTCLIENT {
        let arrow = cached_arrow_cursor();
        if !arrow.is_invalid() {
            unsafe {
                SetCursor(arrow);
            }
        }
        Some(LRESULT(1))
    } else {
        None
    }
}

/// Pure enter/exit hover hysteresis state machine.
///
/// Prevents border flicker by requiring a raw `inside` state change to persist
/// for `enter_debounce_ms` (default 14ms) before committing `PointerEntered`, and
/// `exit_debounce_ms` (default 16ms) before committing `PointerLeft`.
/// Supports both continuous motion (`update`) and stationary cursor completion
/// via a timer (`poll` / `remaining_ms`).
#[derive(Debug, Clone)]
pub struct HoverHysteresis {
    enter_debounce_ms: u64,
    exit_debounce_ms: u64,
    committed: bool,
    pending: Option<(bool, u64)>,
}

impl Default for HoverHysteresis {
    fn default() -> Self {
        Self::with_asymmetric(DEFAULT_ENTER_HYSTERESIS_MS, DEFAULT_EXIT_HYSTERESIS_MS)
    }
}

impl HoverHysteresis {
    pub const fn new(debounce_ms: u64) -> Self {
        Self::with_asymmetric(debounce_ms, debounce_ms)
    }

    pub const fn with_asymmetric(enter_debounce_ms: u64, exit_debounce_ms: u64) -> Self {
        Self {
            enter_debounce_ms,
            exit_debounce_ms,
            committed: false,
            pending: None,
        }
    }

    #[inline]
    pub const fn enter_debounce_ms(&self) -> u64 {
        self.enter_debounce_ms
    }

    #[inline]
    pub const fn exit_debounce_ms(&self) -> u64 {
        self.exit_debounce_ms
    }

    #[inline]
    pub const fn debounce_ms(&self) -> u64 {
        self.enter_debounce_ms
    }

    #[inline]
    const fn threshold_for(&self, target: bool) -> u64 {
        if target {
            self.enter_debounce_ms
        } else {
            self.exit_debounce_ms
        }
    }

    #[inline]
    pub const fn is_inside(&self) -> bool {
        self.committed
    }

    #[inline]
    pub const fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Returns milliseconds remaining before a pending transition can commit, or
    /// `None` if no transition is pending.
    pub fn remaining_ms(&self, now_ms: u64) -> Option<u64> {
        self.pending.map(|(target, since_ms)| {
            self.threshold_for(target)
                .saturating_sub(now_ms.saturating_sub(since_ms))
        })
    }

    /// Feeds a new raw pointer-inside sample at `now_ms`.
    ///
    /// Returns `Some(new_state)` only when the committed hover state changes.
    pub fn update(&mut self, raw_inside: bool, now_ms: u64) -> Option<bool> {
        if raw_inside == self.committed {
            self.pending = None;
            return None;
        }
        match self.pending {
            Some((target, since_ms)) if target == raw_inside => {
                if now_ms.saturating_sub(since_ms) >= self.threshold_for(target) {
                    self.committed = raw_inside;
                    self.pending = None;
                    Some(raw_inside)
                } else {
                    None
                }
            }
            _ => {
                self.pending = Some((raw_inside, now_ms));
                None
            }
        }
    }

    /// Checks whether a pending transition has now elapsed its enter/exit debounce at `now_ms`.
    /// Used when a one-shot timer fires after the pointer stops moving inside/outside.
    pub fn poll(&mut self, now_ms: u64) -> Option<bool> {
        let (target, since_ms) = self.pending?;
        if now_ms.saturating_sub(since_ms) >= self.threshold_for(target) {
            self.committed = target;
            self.pending = None;
            Some(target)
        } else {
            None
        }
    }

    /// Resets committed state immediately and clears any pending transition.
    pub fn reset(&mut self, inside: bool) {
        self.committed = inside;
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_debounce_is_14ms_enter_and_16ms_exit() {
        let h = HoverHysteresis::default();
        assert_eq!(h.debounce_ms(), 14);
        assert_eq!(h.enter_debounce_ms(), 14);
        assert_eq!(h.exit_debounce_ms(), 16);
        assert!(!h.is_inside());
        assert!(!h.has_pending());
    }

    #[test]
    fn border_flicker_within_debounce_never_commits() {
        let mut h = HoverHysteresis::new(14);

        // Rapid flicker on border: in -> out -> in -> out within 10ms
        assert_eq!(h.update(true, 100), None);
        assert!(h.has_pending());
        assert_eq!(h.update(false, 104), None);
        assert!(!h.has_pending());
        assert_eq!(h.update(true, 107), None);
        assert_eq!(h.update(false, 111), None);

        // Even later, no pending transition remains committed
        assert_eq!(h.poll(200), None);
        assert!(!h.is_inside());
    }

    #[test]
    fn stationary_enter_commits_via_poll_after_14ms() {
        let mut h = HoverHysteresis::new(14);

        assert_eq!(h.update(true, 1000), None);
        assert_eq!(h.remaining_ms(1008), Some(6));
        assert_eq!(h.poll(1013), None);
        assert_eq!(h.remaining_ms(1013), Some(1));

        assert_eq!(h.poll(1014), Some(true));
        assert!(h.is_inside());
        assert!(!h.has_pending());
    }

    #[test]
    fn continuous_motion_commits_after_debounce() {
        let mut h = HoverHysteresis::new(14);

        assert_eq!(h.update(true, 50), None);
        assert_eq!(h.update(true, 60), None);
        assert_eq!(h.update(true, 64), Some(true));
        assert!(h.is_inside());

        // Brief exit flicker (<14ms) does not collapse
        assert_eq!(h.update(false, 70), None);
        assert_eq!(h.update(true, 78), None);
        assert!(h.is_inside());

        // Sustained exit (>=14ms) commits exit
        assert_eq!(h.update(false, 90), None);
        assert_eq!(h.update(false, 104), Some(false));
        assert!(!h.is_inside());
    }

    #[test]
    fn cached_arrow_cursor_is_valid_and_handle_setcursor_handles_htclient() {
        let c1 = cached_arrow_cursor();
        let c2 = cached_arrow_cursor();
        assert!(!c1.is_invalid());
        assert_eq!(c1.0, c2.0);

        let res_client = handle_setcursor(LPARAM(HTCLIENT as isize));
        assert_eq!(res_client, Some(LRESULT(1)));

        // Non-client (e.g. HTTRANSPARENT = -1 -> loword 0xFFFF) passes through
        let res_other = handle_setcursor(LPARAM(0xFFFF));
        assert_eq!(res_other, None);
    }

    #[test]
    fn exit_hysteresis_16ms_holds_before_commit_and_commits_at_16ms() {
        let mut h = HoverHysteresis::default();

        // Enter commits at 14ms
        assert_eq!(h.update(true, 100), None);
        assert_eq!(h.poll(113), None);
        assert_eq!(h.poll(114), Some(true));
        assert!(h.is_inside());

        // Exit requires full 16ms
        assert_eq!(h.update(false, 200), None);
        assert_eq!(h.remaining_ms(214), Some(2));
        assert_eq!(h.poll(214), None);
        assert_eq!(h.remaining_ms(215), Some(1));
        assert_eq!(h.poll(215), None);
        assert!(h.is_inside());

        assert_eq!(h.poll(216), Some(false));
        assert!(!h.is_inside());
        assert!(!h.has_pending());
    }

    #[test]
    fn fast_swipe_outside_pill_bounds_commits_exit_after_16ms() {
        let mut h = HoverHysteresis::default();

        // Cursor enters pill and settles inside
        assert_eq!(h.update(true, 500), None);
        assert_eq!(h.poll(514), Some(true));
        assert!(h.is_inside());

        // Fast swipe straight out of pill bounds (no further motion samples inside)
        assert_eq!(h.update(false, 520), None);
        assert!(h.has_pending());
        assert_eq!(h.remaining_ms(520), Some(16));

        // Still outside after 16ms -> commits exit cleanly
        assert_eq!(h.poll(536), Some(false));
        assert!(!h.is_inside());
        assert!(!h.has_pending());

        // Subsequent re-entry still requires full 14ms
        assert_eq!(h.update(true, 600), None);
        assert_eq!(h.poll(613), None);
        assert_eq!(h.poll(614), Some(true));
    }
}
