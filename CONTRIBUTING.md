# Contributing to Mac Style

Thank you for your interest in contributing to **Mac Style**!

## Development Setup

1. Install **Visual Studio Build Tools** with the **Desktop development with C++** workload and Windows 10/11 SDK.
2. Install **Rust** (`rustup`, `cargo`, `rustc`).
3. Clone the repository and verify tests pass before making changes:

```powershell
git clone https://github.com/Raj-nandan/mac-style.git
cd mac-style
cargo test
cargo build --release
```

## Project Architecture

- `src/main.rs` — Process startup, DPI awareness (`PerMonitorV2`), COM setup, and Win32 message loop.
- `src/notch/` — Top Dynamic Island notch, eye tracking/idle state, Direct2D renderer, expanded panel, GSMTC media controller, and focus timer.
- `src/dock/` — Bottom Dock window, magnification/drag layout, AUMID & `IShellItemImageFactory` icon pipeline, Direct2D renderer, floating Hidden Icons popup, and Windows taskbar safety guard.
- `src/genie/` — S-curve Genie funnel mesh math, D3D11 + DirectComposition overlay, and `PrintWindow` LRU capture cache.
- `src/system/` — System tray menu, foreground/fullscreen detector, WASAPI volume, WMI brightness, and startup registry helper.

## Guidelines & Safety Rules

- **Keep it pure Rust + native Win32/DirectX (`windows` crate)**: Do not add WebView runtimes, heavy UI frameworks, or admin elevation requirements.
- **No external third-party artwork/code**: Do not copy icons or proprietary assets from macOS or other desktop utilities.
- **Always preserve Windows safety guarantees**:
  - Any code that hides the Windows taskbar or alters per-window DWM transition attributes must restore them cleanly on close, panic, console ctrl signals, and shutdown.
  - Release all GDI objects (`HBITMAP`, `HDC`, `HICON`), COM handles, and GPU textures cleanly to prevent leaks.
- **Keep builds warning-free**: Run `cargo test`, `cargo build`, and `cargo build --release` and fix all compiler warnings before opening a PR.
- **Original work**: Follow standard open-source attribution; do not submit code copied without permission.

## Pull Request Process

1. Create a focused branch (`git checkout -b fix/short-description` or `feat/short-description`).
2. Add or update unit tests for layout, math, caching, or state logic when applicable.
3. Verify `cargo test` passes with zero warnings.
4. Open a Pull Request describing what changed, why, and how it was tested on Windows 10/11.
