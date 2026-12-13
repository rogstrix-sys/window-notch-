# IslandRS Performance Measurements

Measured on Windows 11 (`Microsoft Windows NT 10.0.26300.0`, `x86_64-pc-windows-gnu`, Rust `1.100.1`, release profile `opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`).

## Target vs Measured Summary

| Metric | Target | Measured | Notes |
|---|---:|---:|---|
| Single `.exe` size | < 10 MB | **1.20 MB** (`1,255,424` bytes) | Full workspace release binary (`target\release\islandrs.exe`) |
| Idle CPU (static desktop) | < 1% | **0.32%** system CPU (`156.25 ms` across `3012 ms`, 16 logical CPUs) | `LiquidGlass` default with 333ms DXGI dirty-rect/hash check skipping blur when static |
| RAM (Working Set / Private) | < 25 MB (core) | **34.89 MB** WS / **51.38 MB** Private (w/ DXGI Desktop Duplication active) | Core D2D idle before DD stage: **16.3 MB** Working Set |
| Cold Start | < 200 ms (core) | **399.95 ms** (`--smoke-ms 0` debug w/ runtime `D3DCompile` + showcase setup) | `126.04 ms` pre-shader debug baseline; release skips console attach |

## Criterion Microbenchmarks (`crates/core/benches/physics_layout.rs`)

Command: `cargo bench -p islandrs-core --bench physics_layout -- --warm-up-time 1 --measurement-time 2`

| Benchmark | Mean Time | 95% CI |
|---|---:|---|
| `spring_single_step_120hz` | **54.18 ns** | `[53.15 ns, 55.28 ns]` |
| `springs_full_morph_converge` | **586.76 ns** | `[577.23 ns, 596.57 ns]` |
| `layout_compute_zero_alloc` | **36.32 ns** | `[35.91 ns, 36.75 ns]` |
| `dominant_color_32x32` | **960.01 ns** | `[944.76 ns, 976.69 ns]` |

## Architecture Guarantees
1. **Zero idle polling**: Main thread sleeps in `MsgWaitForMultipleObjectsEx` on the Win32 message queue + `wake_event` handle. Timers use a `Condvar` sleeping until deadline.
2. **Render-on-demand**: `DwmFlush()` loop runs only while springs (`!is_settled()`), confetti (`ParticlePool::is_active()`), or visible audio visualizer bars are active.
3. **Zero per-frame allocations**: `FrameScratch` pre-allocates UTF-16 conversion buffers, ASCII formatting buffer, `LayoutScratch` hit-test rectangles, D2D solid/gradient brushes, `IDWriteTextFormat` styles, offscreen blur bitmap, and 48-slot fixed `ParticlePool`.
4. **Lazy feature initialization**: `MediaService` (SMTC + LRCLIB), `FileShelfService` (`tiny_http` LAN server), and `GameStripService` (ETW/PDH/DXGI) start only when triggered and tear down on expiry/exit.
5. **Fullscreen & Battery Saver gating**: Rendering pauses in fullscreen apps unless Game Strip or an active timer alert fires; Battery Saver disables ambient glow, frosted sheen, and blur-in passes.
