# IslandRS

Native Windows 10/11 Dynamic-Island overlay written in Rust (`windows-rs`), Direct3D 11, Direct2D 1.1, DirectWrite, and DirectComposition.

## Highlights
- **Zero-framework native binary**: `1.20 MB` single executable (`1,255,424` bytes; `opt-level = 3`, `lto = "fat"`, `panic = "abort"`, `strip = true`), zero Electron/Tauri/WebView.
- **Event-driven low idle overhead**: Blocks on `MsgWaitForMultipleObjectsEx`; animation frames render only while springs, particles, or active visualizers move (`DwmFlush` paced for 60/120/144 Hz). Live Liquid Glass backdrop polling uses DXGI dirty-rect/hash caching (`0.32%` idle system CPU on static desktop).
- **Non-focus-stealing topmost window**: `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP` with `WDA_EXCLUDEFROMCAPTURE`, hidden from Alt-Tab and taskbar, click-through when collapsed via `WS_EX_TRANSPARENT` + near-zero-work `WH_MOUSE_LL` rect test.
- **Visual modes & effects** (all toggleable): Notch (concave top fillets) & Floating Island, 5 surfaces (`Liquid Glass`, `Windows Acrylic`, `Obsidian Black`, `Frosted Graphite`, `Light`), DXGI Desktop Duplication + HLSL SDF edge refraction, curved-rim RGB chromatic dispersion, separable multi-pass GPU blur, 1px Fresnel specular rim & soft outer drop shadow, Windows 11/10 Acrylic backdrop (`DWMWA_SYSTEMBACKDROP_TYPE` / `ACCENT_ENABLE_ACRYLICBLURBEHIND` + `CreateRoundRectRgn` clip), critically-damped interruptible springs, album-art dominant color glow, tab blur-in & staggered reveals, collapsed audio visualizer bars, live activity badges, micro-interactions, and 48-slot confetti burst.
- **Features**:
  - **Now Playing**: WinRT `GlobalSystemMediaTransportControlsSessionManager`, album art decoding via WIC, synced LRCLIB lyrics with disk cache in `%APPDATA%\IslandRS\lyrics_cache`.
  - **Quick Controls**: CoreAudio `IAudioEndpointVolume` render/capture volume & mic mute, DDC/CI monitor brightness, WinRT `Radio` Wi-Fi/Bluetooth toggles, global hotkeys (`Alt+Space`, `Ctrl+Shift+M`).
  - **Clipboard History**: `AddClipboardFormatListener`, text/DIB ring buffer, pinning, click-to-copy, password-manager privacy filter.
  - **File Shelf (Send to Phone)**: Drag-and-drop staging, ephemeral `tiny_http` LAN server, 128-bit one-time token (`BCryptGenRandom`), TTL auto-expiry, native D2D QR vector matrix.
  - **Timers & Widgets**: Condvar-sleeping timers with fullscreen-elevating alerts, 12/24h clock, Open-Meteo weather (no API key), WinRT calendar glance.
  - **Game Strip & Widgets Telemetry**: Native Task Manager-parity system telemetry with zero child processes — Win32 PDH (`\Processor Information(_Total)\% Processor Utility` with `GetSystemTimes()` fallback), `GlobalMemoryStatusEx()`, `IDXGIAdapter3::QueryVideoMemoryInfo` + PDH GPU Engine 3D + dynamic `nvml.dll`, `GetIfTable2` network throughput, HWiNFO shared-memory CPU `Package`/`Tctl`/`Tdie` temperature (omitted cleanly when unavailable), and PresentMon-style DXGI ETW.
  - **Tray & Settings**: System tray icon + context menu, Start-with-Windows registry toggle, auto-hide, fullscreen & Battery Saver gating, `--perf-overlay` HUD, TOML config in `%APPDATA%\IslandRS\config.toml`.

## Architecture
```text
crates/core               # Pure state machine, critically-damped springs, layout, config, color math, particles
crates/platform-win       # Win32 overlay host, WH_MOUSE_LL hook, DPI/monitors, fullscreen/battery, tray, registry
crates/render             # D3D11 + D2D1.1 + DirectWrite + DirectComposition GPU renderer
crates/features/media     # WinRT SMTC + LRCLIB + disk cache
crates/features/clipboard # Clipboard listener + ring buffer + privacy filter
crates/features/fileshelf # Drag-drop + tiny_http LAN server + QR
crates/features/controls  # CoreAudio + DDC/CI brightness + WinRT Radios
crates/features/timers    # Condvar timers + fullscreen alerts
crates/features/widgets   # Clock, Open-Meteo weather, calendar glance
crates/features/gamestrip # ETW Present FPS + PDH/DXGI telemetry
app                       # Binary entry point and lazy feature orchestration
```

## Build & Run
Requires Rust (`stable`, edition 2021) targeting `x86_64-pc-windows-msvc` or `x86_64-pc-windows-gnu` (with 64-bit MinGW-w64 binutils).

```powershell
# Lint & test
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Benchmarks
cargo bench -p islandrs-core --bench physics_layout

# Release build
cargo build --release

# Run with built-in perf HUD
.\target\release\islandrs.exe --perf-overlay
```

## Game Strip ETW Privilege Note
Real-time `Microsoft-Windows-DXGI` ETW tracing (`StartTraceW`) requires running elevated as Administrator or adding your user account to the Windows **Performance Log Users** local group. When unprivileged, IslandRS detects `ERROR_ACCESS_DENIED` cleanly and falls back to DWM composition timing (`DwmGetCompositionTimingInfo`) alongside live CPU, GPU, and VRAM metrics.

## Public Domain (`The Unlicense`)
Released into the public domain under [LICENSE](LICENSE) (`The Unlicense`).
