# Mac style (Notch + Dock + Genie Effect)

Pure-Rust Windows desktop companion built directly on native Windows APIs (`windows` crate: Win32, Direct2D, DirectWrite, Direct3D11, and DirectComposition) featuring:

- A monochrome Dynamic Island-style **Notch** (pointer-following eyes, idle gestures, hover-to-expand `Media` & `Timer` controls, volume overlay)
- A Mac-style **Dock** replacing the Windows taskbar (hover magnification, app pinning, UWP/desktop app icon extraction, Wi-Fi & Bluetooth flyouts, Volume & Brightness scroll controls, Show Hidden Icons popup, taskbar safety recovery)
- GPU-accelerated **Genie Effect** window minimize and restore animations

## Project Structure

```text
src/
├── main.rs            Entry point, DPI/COM setup, message loop, taskbar exit guard
├── notch/             Top notch companion (eyes, D2D renderer, expanded UI, media, timer)
├── dock/              Bottom dock (window, layout/magnification, app & icon loader, tray popup, taskbar guard)
├── genie/             Genie Effect (S-curve funnel mesh, D3D11 + DirectComposition overlay, window capture cache)
└── system/            Windows integrations (tray menu, context/fullscreen detector, WASAPI volume, WMI brightness, autostart)
```

## Prerequisites (Windows)

- **Visual Studio Build Tools** with the **Desktop development with C++** workload and Windows 10/11 SDK
- **Rust** (`rustup` / `cargo` / `rustc`)

## Build & Run

```powershell
cargo test
cargo run
```

For a minimal-footprint release executable (no console window):

```powershell
cargo build --release
.\target\release\mac-style.exe
```

## Controls

- **Hover the notch**: Expands into the interactive panel (`Media` with album artwork, `Timer`), showing 12-hour local time and battery status
- **Volume changes**: Briefly shows a monochrome volume/mute indicator in the collapsed notch
- **Dock hover & click**: Smooth hover magnification, File Manager & Chrome default pins plus automatic icons for running apps, Start, Task View, Downloads, Recycle Bin, **Show Hidden Icons (`^`)** floating 4-column tray grid, interactive **Wi-Fi** & **Bluetooth** flyout widgets, **Volume** & **Brightness** controllers (scroll wheel to adjust each, click for mixer/display, right-click Volume to mute), **Battery**, and 12-hour Clock/Date
- **Genie Effect**: Animates windows smoothly into/out of their Dock icon on Dock minimize/restore or external title-bar minimize (can be toggled via **Genie Minimize Effect** in the tray menu)
- **Dock drag & right-click**: Drag apps/shortcuts onto the Dock to pin, drag any dock app horizontally to smoothly shift and rearrange icons, or right-click to Pin/Unpin, Close App, or Empty Recycle Bin
- **Taskbar replacement & safety**: Automatically hides the Windows taskbar while the Dock is active and restores it on **Quit**, crash/panic recovery, `Ctrl+C`/console close, logoff, or **Restore Windows Taskbar Now** in the tray menu
- **Tray left-click**: Show or hide the notch
- **Tray right-click**: Menu to **Show/Hide Notch**, **Show/Hide Dock**, **Replace Windows Taskbar**, **Auto-hide Dock**, **Genie Minimize Effect**, **Restore Windows Taskbar Now**, **Start with Windows**, or **Quit**
