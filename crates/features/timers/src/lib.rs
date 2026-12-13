//! Countdown timers and reminders with condition-variable sleep (0% CPU when idle)
//! and fullscreen-elevating alert callbacks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE;

#[derive(Debug, Clone)]
pub struct ActiveTimer {
    pub label: String,
    pub deadline: Instant,
    pub total_secs: u64,
}

#[derive(Debug, Clone, Default)]
pub struct TimerSnapshot {
    pub active: bool,
    pub label: String,
    pub remaining_secs: u64,
    pub alert_text: Option<String>,
}

struct Shared {
    timers: Vec<ActiveTimer>,
    last_alert: Option<(String, Instant)>,
    stop: bool,
}

pub struct TimerService {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    ui_visible: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl TimerService {
    pub fn start(
        on_fire: Arc<dyn Fn(String) + Send + Sync>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(Shared {
                timers: Vec::new(),
                last_alert: None,
                stop: false,
            }),
            Condvar::new(),
        ));
        let ui_visible = Arc::new(AtomicBool::new(false));
        let sh = Arc::clone(&shared);
        let vis = Arc::clone(&ui_visible);
        let handle = std::thread::Builder::new()
            .name("islandrs-timers".into())
            .spawn(move || timer_worker(sh, vis, on_fire, wake))
            .ok();

        Self {
            shared,
            ui_visible,
            handle,
        }
    }

    pub fn set_ui_visible(&self, visible: bool) {
        let prev = self.ui_visible.swap(visible, Ordering::Relaxed);
        if prev != visible {
            self.shared.1.notify_one();
        }
    }

    pub fn add_timer(&self, label: impl Into<String>, duration_secs: u64) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut g) = lock.lock() {
            g.timers.push(ActiveTimer {
                label: label.into(),
                deadline: Instant::now() + Duration::from_secs(duration_secs.max(1)),
                total_secs: duration_secs.max(1),
            });
            g.timers.sort_by_key(|t| t.deadline);
            cv.notify_one();
        }
    }

    pub fn clear_all(&self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut g) = lock.lock() {
            g.timers.clear();
            g.last_alert = None;
            cv.notify_one();
        }
    }

    pub fn dismiss_alert(&self) {
        let (lock, _) = &*self.shared;
        if let Ok(mut g) = lock.lock() {
            g.last_alert = None;
        }
    }

    pub fn snapshot(&self) -> TimerSnapshot {
        let (lock, _) = &*self.shared;
        let Ok(mut g) = lock.lock() else {
            return TimerSnapshot::default();
        };
        let now = Instant::now();
        if let Some((_, ts)) = &g.last_alert {
            if now.duration_since(*ts) > Duration::from_secs(12) {
                g.last_alert = None;
            }
        }
        let alert_text = g.last_alert.as_ref().map(|(s, _)| s.clone());
        if let Some(first) = g.timers.first() {
            let rem = first.deadline.saturating_duration_since(now).as_secs();
            TimerSnapshot {
                active: true,
                label: first.label.clone(),
                remaining_secs: rem,
                alert_text,
            }
        } else {
            TimerSnapshot {
                active: false,
                label: String::new(),
                remaining_secs: 0,
                alert_text,
            }
        }
    }
}

impl Drop for TimerService {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut g) = lock.lock() {
            g.stop = true;
            cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn timer_worker(
    shared: Arc<(Mutex<Shared>, Condvar)>,
    ui_visible: Arc<AtomicBool>,
    on_fire: Arc<dyn Fn(String) + Send + Sync>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let (lock, cv) = &*shared;
    let Ok(mut g) = lock.lock() else {
        return;
    };

    loop {
        if g.stop {
            break;
        }
        let now = Instant::now();
        let mut fired_labels = Vec::new();
        g.timers.retain(|t| {
            if t.deadline <= now {
                fired_labels.push(t.label.clone());
                false
            } else {
                true
            }
        });

        if !fired_labels.is_empty() {
            let combined = fired_labels.join(", ");
            g.last_alert = Some((combined.clone(), now));
            drop(g);
            unsafe {
                let _ = MessageBeep(MESSAGEBOX_STYLE(0));
            }
            on_fire(combined);
            wake();
            g = match lock.lock() {
                Ok(guard) => guard,
                Err(_) => break,
            };
            continue;
        }

        if let Some(next) = g.timers.first() {
            let until_deadline = next.deadline.saturating_duration_since(now);
            let wait_for = if ui_visible.load(Ordering::Relaxed) {
                until_deadline.min(Duration::from_secs(1))
            } else {
                until_deadline
            };
            let (guard, timeout_res) = match cv.wait_timeout(g, wait_for) {
                Ok(r) => r,
                Err(_) => break,
            };
            g = guard;
            if timeout_res.timed_out() && ui_visible.load(Ordering::Relaxed) {
                drop(g);
                wake();
                g = match lock.lock() {
                    Ok(guard) => guard,
                    Err(_) => break,
                };
            }
        } else {
            g = match cv.wait(g) {
                Ok(guard) => guard,
                Err(_) => break,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_fires_on_deadline() {
        let fired = Arc::new(AtomicBool::new(false));
        let f2 = Arc::clone(&fired);
        let svc = TimerService::start(
            Arc::new(move |_| f2.store(true, Ordering::SeqCst)),
            Arc::new(|| {}),
        );
        svc.add_timer("Tea", 1);
        std::thread::sleep(Duration::from_millis(1200));
        assert!(fired.load(Ordering::SeqCst));
    }
}
