//! Quick controls: CoreAudio volume & mic mute (`IAudioEndpointVolume`),
//! display brightness (`Dxva2` physical monitor DDC/CI), and WinRT Wi-Fi / Bluetooth toggles.

use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, SetMonitorBrightness, PHYSICAL_MONITOR,
};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eCapture, eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

#[derive(Debug, Clone)]
pub struct ControlsSnapshot {
    pub volume: f32,
    pub muted: bool,
    pub mic_muted: bool,
    pub brightness: Option<f32>,
    pub wifi_on: Option<bool>,
    pub bluetooth_on: Option<bool>,
}

impl Default for ControlsSnapshot {
    fn default() -> Self {
        Self {
            volume: 0.5,
            muted: false,
            mic_muted: false,
            brightness: None,
            wifi_on: None,
            bluetooth_on: None,
        }
    }
}

pub fn query_snapshot() -> ControlsSnapshot {
    let (volume, muted) = get_render_volume().unwrap_or((0.5, false));
    let mic_muted = get_mic_mute().unwrap_or(false);
    let brightness = get_brightness();
    let (wifi_on, bluetooth_on) = get_radio_states();
    ControlsSnapshot {
        volume,
        muted,
        mic_muted,
        brightness,
        wifi_on,
        bluetooth_on,
    }
}

fn get_endpoint_volume(flow: windows::Win32::Media::Audio::EDataFlow) -> Option<IAudioEndpointVolume> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator.GetDefaultAudioEndpoint(flow, eConsole).ok()?;
        device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()
    }
}

pub fn get_render_volume() -> Option<(f32, bool)> {
    unsafe {
        let vol = get_endpoint_volume(eRender)?;
        let level = vol.GetMasterVolumeLevelScalar().ok()?;
        let muted = vol.GetMute().ok()?.as_bool();
        Some((level, muted))
    }
}

pub fn set_render_volume(level: f32) -> bool {
    unsafe {
        if let Some(vol) = get_endpoint_volume(eRender) {
            return vol
                .SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null())
                .is_ok();
        }
    }
    false
}

pub fn toggle_render_mute() -> Option<bool> {
    unsafe {
        let vol = get_endpoint_volume(eRender)?;
        let cur = vol.GetMute().ok()?.as_bool();
        let next = !cur;
        vol.SetMute(next, std::ptr::null()).ok()?;
        Some(next)
    }
}

pub fn get_mic_mute() -> Option<bool> {
    unsafe {
        let vol = get_endpoint_volume(eCapture)?;
        Some(vol.GetMute().ok()?.as_bool())
    }
}

pub fn toggle_mic_mute() -> Option<bool> {
    unsafe {
        let vol = get_endpoint_volume(eCapture)?;
        let cur = vol.GetMute().ok()?.as_bool();
        let next = !cur;
        vol.SetMute(next, std::ptr::null()).ok()?;
        Some(next)
    }
}

pub fn get_brightness() -> Option<f32> {
    unsafe {
        let hmon = MonitorFromPoint(
            windows::Win32::Foundation::POINT { x: 0, y: 0 },
            MONITOR_DEFAULTTOPRIMARY,
        );
        let mut count = 0u32;
        if GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut count).is_err() || count == 0 {
            return None;
        }
        let mut pms = vec![PHYSICAL_MONITOR::default(); count as usize];
        if GetPhysicalMonitorsFromHMONITOR(hmon, &mut pms).is_err() {
            return None;
        }
        let mut min_b = 0u32;
        let mut cur_b = 0u32;
        let mut max_b = 0u32;
        let ok = GetMonitorBrightness(pms[0].hPhysicalMonitor, &mut min_b, &mut cur_b, &mut max_b) != 0;
        let _ = DestroyPhysicalMonitors(&pms);
        if ok && max_b > min_b {
            Some((cur_b - min_b) as f32 / (max_b - min_b) as f32)
        } else {
            None
        }
    }
}

pub fn set_brightness(norm: f32) -> bool {
    let norm = norm.clamp(0.0, 1.0);
    unsafe {
        let hmon = MonitorFromPoint(
            windows::Win32::Foundation::POINT { x: 0, y: 0 },
            MONITOR_DEFAULTTOPRIMARY,
        );
        let mut count = 0u32;
        if GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut count).is_err() || count == 0 {
            return false;
        }
        let mut pms = vec![PHYSICAL_MONITOR::default(); count as usize];
        if GetPhysicalMonitorsFromHMONITOR(hmon, &mut pms).is_err() {
            return false;
        }
        let mut min_b = 0u32;
        let mut cur_b = 0u32;
        let mut max_b = 0u32;
        let mut set_ok = false;
        if GetMonitorBrightness(pms[0].hPhysicalMonitor, &mut min_b, &mut cur_b, &mut max_b) != 0
            && max_b > min_b
        {
            let val = min_b + ((max_b - min_b) as f32 * norm).round() as u32;
            set_ok = SetMonitorBrightness(pms[0].hPhysicalMonitor, val) != 0;
        }
        let _ = DestroyPhysicalMonitors(&pms);
        set_ok
    }
}

pub fn get_radio_states() -> (Option<bool>, Option<bool>) {
    let Ok(op) = Radio::GetRadiosAsync() else {
        return (None, None);
    };
    let Ok(list) = op.get() else {
        return (None, None);
    };
    let mut wifi = None;
    let mut bt = None;
    for r in &list {
        if let Ok(kind) = r.Kind() {
            let on = r.State().map(|s| s == RadioState::On).unwrap_or(false);
            if kind == RadioKind::WiFi {
                wifi = Some(on);
            } else if kind == RadioKind::Bluetooth {
                bt = Some(on);
            }
        }
    }
    (wifi, bt)
}

pub fn toggle_radio(target_kind: RadioKind) -> Option<bool> {
    let list = Radio::GetRadiosAsync().ok()?.get().ok()?;
    for r in &list {
        if r.Kind().ok()? == target_kind {
            let cur = r.State().ok()? == RadioState::On;
            let next = if cur {
                RadioState::Off
            } else {
                RadioState::On
            };
            let _ = r.SetStateAsync(next).ok()?.get();
            return Some(!cur);
        }
    }
    None
}

pub fn toggle_wifi() -> Option<bool> {
    toggle_radio(RadioKind::WiFi)
}

pub fn toggle_bluetooth() -> Option<bool> {
    toggle_radio(RadioKind::Bluetooth)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_snapshot_does_not_panic() {
        let snap = query_snapshot();
        assert!((0.0..=1.0).contains(&snap.volume));
    }
}
