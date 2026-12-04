use std::mem::size_of;
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible,
};

const POLL_INTERVAL: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkMode {
    Normal,
    Coding,
    Browsing,
    Media,
    Design,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextSnapshot {
    pub work_mode: WorkMode,
    /// Milliseconds since the last OS mouse or keyboard input event.
    pub input_idle_ms: u32,
    /// True when input occurred recently without requiring mouse pointer motion.
    pub recent_input: bool,
    pub fullscreen_covering_monitor: bool,
}

impl Default for ContextSnapshot {
    fn default() -> Self {
        Self {
            work_mode: WorkMode::Normal,
            input_idle_ms: 0,
            recent_input: false,
            fullscreen_covering_monitor: false,
        }
    }
}

/// Polls lightweight local Win32 signals (last input timestamp, foreground app category,
/// and fullscreen coverage) without logging or storing any titles or keystrokes.
pub struct ContextDetector {
    last_poll_at: Instant,
    cached: ContextSnapshot,
    own_hwnd: HWND,
}

impl ContextDetector {
    pub fn new(own_hwnd: HWND, now: Instant) -> Self {
        let mut detector = Self {
            last_poll_at: now - POLL_INTERVAL,
            cached: ContextSnapshot::default(),
            own_hwnd,
        };
        detector.refresh(now);
        detector
    }

    pub fn poll(&mut self, now: Instant) -> ContextSnapshot {
        if now.saturating_duration_since(self.last_poll_at) >= POLL_INTERVAL {
            self.refresh(now);
        }
        self.cached
    }

    fn refresh(&mut self, now: Instant) {
        self.last_poll_at = now;
        let input_idle_ms = query_input_idle_ms();
        let (work_mode, fullscreen_covering_monitor) = query_foreground_state(self.own_hwnd);

        self.cached = ContextSnapshot {
            work_mode,
            input_idle_ms,
            recent_input: input_idle_ms < 2_200,
            fullscreen_covering_monitor,
        };
    }
}

fn query_input_idle_ms() -> u32 {
    unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut lii).as_bool() {
            GetTickCount().wrapping_sub(lii.dwTime)
        } else {
            0
        }
    }
}

fn query_foreground_state(own_hwnd: HWND) -> (WorkMode, bool) {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == own_hwnd {
            return (WorkMode::Normal, false);
        }

        let is_shell = is_desktop_shell_window(fg);
        let fullscreen = if !is_shell && IsWindowVisible(fg).as_bool() && !IsIconic(fg).as_bool() {
            is_fullscreen_on_monitor(fg)
        } else {
            false
        };

        if is_shell {
            return (WorkMode::Normal, false);
        }

        let mode = query_process_exe_basename(fg)
            .map(|name| classify_exe_name(&name))
            .unwrap_or(WorkMode::Normal);

        (mode, fullscreen)
    }
}

unsafe fn is_desktop_shell_window(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut buf);
    if len <= 0 {
        return false;
    }
    let class_name = String::from_utf16_lossy(&buf[..len as usize]);
    matches!(
        class_name.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

unsafe fn is_fullscreen_on_monitor(hwnd: HWND) -> bool {
    let mut win_rc = RECT::default();
    if GetWindowRect(hwnd, &mut win_rc).is_err() {
        return false;
    }

    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return false;
    }
    let mon = info.rcMonitor;

    // Only treat as fullscreen if the foreground window covers the primary/target monitor.
    win_rc.left <= mon.left
        && win_rc.top <= mon.top
        && win_rc.right >= mon.right
        && win_rc.bottom >= mon.bottom
}

unsafe fn query_process_exe_basename(hwnd: HWND) -> Option<String> {
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return None;
    }

    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 512];
    let mut size = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_WIN32,
        PWSTR(buf.as_mut_ptr()),
        &mut size,
    )
    .is_ok();
    let _ = CloseHandle(handle);

    if !ok || size == 0 {
        return None;
    }

    let full = String::from_utf16_lossy(&buf[..size as usize]);
    let base = full.rsplit(['\\', '/']).next().unwrap_or(&full);
    Some(base.to_ascii_lowercase())
}

pub fn classify_exe_name(exe_lowercase: &str) -> WorkMode {
    let stem = exe_lowercase.strip_suffix(".exe").unwrap_or(exe_lowercase);
    match stem {
        "code"
        | "code - insiders"
        | "cursor"
        | "windsurf"
        | "antigravity"
        | "devenv"
        | "idea64"
        | "pycharm64"
        | "clion64"
        | "rustrover64"
        | "goland64"
        | "webstorm64"
        | "zed"
        | "sublime_text"
        | "notepad++"
        | "windowsterminal"
        | "wt"
        | "powershell"
        | "pwsh"
        | "cmd"
        | "alacritty"
        | "wezterm-gui" => WorkMode::Coding,

        "chrome"
        | "msedge"
        | "firefox"
        | "brave"
        | "opera"
        | "vivaldi"
        | "arc"
        | "zen"
        | "acrobat"
        | "msedgewebview2"
        | "sumatrapdf" => WorkMode::Browsing,

        "spotify"
        | "vlc"
        | "wmplayer"
        | "mpc-hc64"
        | "mpv"
        | "itunes"
        | "applemusic"
        | "foobar2000" => WorkMode::Media,

        "figma" | "blender" | "photoshop" | "illustrator" | "inkscape" | "gimp" | "krita" => {
            WorkMode::Design
        }

        _ => WorkMode::Normal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_work_apps() {
        assert_eq!(classify_exe_name("code.exe"), WorkMode::Coding);
        assert_eq!(classify_exe_name("windowsterminal.exe"), WorkMode::Coding);
        assert_eq!(classify_exe_name("chrome.exe"), WorkMode::Browsing);
        assert_eq!(classify_exe_name("spotify.exe"), WorkMode::Media);
        assert_eq!(classify_exe_name("figma.exe"), WorkMode::Design);
        assert_eq!(classify_exe_name("explorer.exe"), WorkMode::Normal);
    }
}
