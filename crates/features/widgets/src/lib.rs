//! Widgets: 12/24h local clock, Open-Meteo weather (no API key, lazy tokio + WinHTTP),
//! and WinRT Calendar glance.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use windows::ApplicationModel::Appointments::{AppointmentManager, AppointmentStoreAccessType};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::System::SystemInformation::GetLocalTime;

#[derive(Debug, Clone, Default)]
pub struct WidgetsSnapshot {
    pub time_str: String,
    pub date_str: String,
    pub weather_summary: String,
    pub weather_temp: String,
    pub next_event: String,
}

#[derive(Deserialize)]
struct OpenMeteoResp {
    current: Option<OpenMeteoCurrent>,
}

#[derive(Deserialize)]
struct OpenMeteoCurrent {
    temperature_2m: f64,
    weather_code: i32,
}

pub struct WidgetsService {
    weather_cache: Arc<Mutex<(Option<Instant>, String, String)>>,
    calendar_cache: Arc<Mutex<(Option<Instant>, String)>>,
    fetching: Arc<Mutex<bool>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl WidgetsService {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            weather_cache: Arc::new(Mutex::new((None, String::new(), String::new()))),
            calendar_cache: Arc::new(Mutex::new((None, String::new()))),
            fetching: Arc::new(Mutex::new(false)),
            wake,
        }
    }

    pub fn snapshot(&self, clock_24h: bool) -> WidgetsSnapshot {
        let (time_str, date_str) = format_local_time(clock_24h);
        let (weather_summary, weather_temp) = self
            .weather_cache
            .lock()
            .map(|g| (g.1.clone(), g.2.clone()))
            .unwrap_or_default();
        let next_event = self
            .calendar_cache
            .lock()
            .map(|g| g.1.clone())
            .unwrap_or_default();

        WidgetsSnapshot {
            time_str,
            date_str,
            weather_summary,
            weather_temp,
            next_event,
        }
    }

    /// Refreshes Open-Meteo weather & Windows Calendar at most once per 30 minutes when requested.
    pub fn refresh_if_stale(&self, city: &str, lat: f64, lon: f64) {
        let stale = self
            .weather_cache
            .lock()
            .map(|g| {
                g.0.map(|t| t.elapsed() > Duration::from_secs(1800))
                    .unwrap_or(true)
            })
            .unwrap_or(false);
        if !stale {
            return;
        }
        if let Ok(mut f) = self.fetching.lock() {
            if *f {
                return;
            }
            *f = true;
        }

        let city = city.to_string();
        let w_cache = Arc::clone(&self.weather_cache);
        let c_cache = Arc::clone(&self.calendar_cache);
        let fetching = Arc::clone(&self.fetching);
        let wake = Arc::clone(&self.wake);

        std::thread::Builder::new()
            .name("islandrs-widgets".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                if let Ok(rt) = rt {
                    rt.block_on(async move {
                        let path = format!(
                            "/v1/forecast?latitude={lat:.4}&longitude={lon:.4}&current=temperature_2m,weather_code"
                        );
                        if let Some(body) = https_get("api.open-meteo.com", &path) {
                            if let Ok(resp) = serde_json::from_str::<OpenMeteoResp>(&body) {
                                if let Some(cur) = resp.current {
                                    let desc = wmo_code_desc(cur.weather_code);
                                    let temp = format!("{:.0}°C", cur.temperature_2m);
                                    let summary = format!("{city}: {temp} • {desc}");
                                    if let Ok(mut g) = w_cache.lock() {
                                        *g = (Some(Instant::now()), summary, temp);
                                    }
                                }
                            }
                        }
                    });
                }

                let cal_str = fetch_next_calendar_event().unwrap_or_else(|| "Calendar: No upcoming events".into());
                if let Ok(mut g) = c_cache.lock() {
                    *g = (Some(Instant::now()), cal_str);
                }
                if let Ok(mut f) = fetching.lock() {
                    *f = false;
                }
                wake();
            })
            .ok();
    }
}

pub fn format_local_time(clock_24h: bool) -> (String, String) {
    let st = unsafe { GetLocalTime() };
    format_system_time(&st, clock_24h)
}

pub fn format_system_time(st: &SYSTEMTIME, clock_24h: bool) -> (String, String) {
    let time = if clock_24h {
        format!("{:02}:{:02}", st.wHour, st.wMinute)
    } else {
        let suffix = if st.wHour >= 12 { "PM" } else { "AM" };
        let h12 = match st.wHour % 12 {
            0 => 12,
            h => h,
        };
        format!("{}:{:02} {}", h12, st.wMinute, suffix)
    };
    let dow = match st.wDayOfWeek {
        0 => "Sun",
        1 => "Mon",
        2 => "Tue",
        3 => "Wed",
        4 => "Thu",
        5 => "Fri",
        _ => "Sat",
    };
    let mon = match st.wMonth {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    };
    let date = format!("{dow}, {mon} {}", st.wDay);
    (time, date)
}

fn fetch_next_calendar_event() -> Option<String> {
    let store = AppointmentManager::RequestStoreAsync(AppointmentStoreAccessType::AllCalendarsReadOnly)
        .ok()?
        .get()
        .ok()?;
    let now = windows::Foundation::DateTime::default();
    let span = windows::Foundation::TimeSpan {
        Duration: 24 * 3600 * 10_000_000,
    };
    let appts = store.FindAppointmentsAsync(now, span).ok()?.get().ok()?;
    if let Some(first) = appts.First().ok().and_then(|it| it.Current().ok()) {
        let subject = first.Subject().map(|s| s.to_string_lossy()).unwrap_or_default();
        if !subject.is_empty() {
            return Some(format!("Next: {subject}"));
        }
    }
    None
}

pub fn wmo_code_desc(code: i32) -> &'static str {
    match code {
        0 => "Clear",
        1..=3 => "Partly Cloudy",
        45 | 48 => "Fog",
        51..=67 => "Rain",
        71..=77 => "Snow",
        80..=82 => "Showers",
        95..=99 => "Thunderstorm",
        _ => "Cloudy",
    }
}

fn https_get(host: &str, path_and_query: &str) -> Option<String> {
    let wide = |s: &str| -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    };
    unsafe {
        let session = WinHttpOpen(
            w!("IslandRS/0.1"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            None,
            None,
            0,
        );
        if session.is_null() {
            return None;
        }
        let host_w = wide(host);
        let conn = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), 443, 0);
        if conn.is_null() {
            let _ = WinHttpCloseHandle(session);
            return None;
        }
        let path_w = wide(path_and_query);
        let req = WinHttpOpenRequest(
            conn,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            None,
            None,
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if req.is_null() {
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return None;
        }

        let ok = WinHttpSendRequest(req, None, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(req, std::ptr::null_mut()).is_ok();
        let mut body = Vec::new();
        if ok {
            let mut status = 0u32;
            let mut slen = std::mem::size_of::<u32>() as u32;
            let _ = WinHttpQueryHeaders(
                req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                None,
                Some(&mut status as *mut u32 as *mut core::ffi::c_void),
                &mut slen,
                std::ptr::null_mut(),
            );
            if status == 200 {
                let mut avail = 0u32;
                while WinHttpQueryDataAvailable(req, &mut avail).is_ok() && avail > 0 {
                    let mut chunk = vec![0u8; avail as usize];
                    let mut read = 0u32;
                    if WinHttpReadData(
                        req,
                        chunk.as_mut_ptr() as *mut core::ffi::c_void,
                        avail,
                        &mut read,
                    )
                    .is_ok()
                        && read > 0
                    {
                        body.extend_from_slice(&chunk[..read as usize]);
                    } else {
                        break;
                    }
                    if body.len() > 256 * 1024 {
                        break;
                    }
                }
            }
        }
        let _ = WinHttpCloseHandle(req);
        let _ = WinHttpCloseHandle(conn);
        let _ = WinHttpCloseHandle(session);
        String::from_utf8(body).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_12h_and_24h_clocks() {
        let st = SYSTEMTIME {
            wYear: 2026,
            wMonth: 12,
            wDayOfWeek: 6,
            wDay: 12,
            wHour: 15,
            wMinute: 7,
            wSecond: 0,
            wMilliseconds: 0,
        };
        let (t12, d) = format_system_time(&st, false);
        let (t24, _) = format_system_time(&st, true);
        assert_eq!(t12, "3:07 PM");
        assert_eq!(t24, "15:07");
        assert_eq!(d, "Sat, Dec 12");
    }
}
