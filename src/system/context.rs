use std::ffi::c_void;
use std::mem::size_of;
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTOPRIMARY, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, GWL_EXSTYLE, GWL_STYLE,
    WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

const POLL_INTERVAL: Duration = Duration::from_millis(200);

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
    pub has_visible_app_window: bool,
}

impl Default for ContextSnapshot {
    fn default() -> Self {
        Self {
            work_mode: WorkMode::Normal,
            input_idle_ms: 0,
            recent_input: false,
            fullscreen_covering_monitor: false,
            has_visible_app_window: false,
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
        let has_visible_app_window = detect_visible_app_on_primary_monitor();

        self.cached = ContextSnapshot {
            work_mode,
            input_idle_ms,
            recent_input: input_idle_ms < 2_200,
            fullscreen_covering_monitor,
            has_visible_app_window,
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
    // A normal maximized app (Chrome, Explorer, VS Code) reaches full monitor height once
    // taskbar space is released, but still retains a standard caption + zoomed frame.
    let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
    if IsZoomed(hwnd).as_bool() && (style & WS_CAPTION.0) == WS_CAPTION.0 {
        return false;
    }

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

    // Only treat as exclusive fullscreen if non-maximized / captionless window covers the monitor.
    win_rc.left <= mon.left
        && win_rc.top <= mon.top
        && win_rc.right >= mon.right
        && win_rc.bottom >= mon.bottom
}

fn detect_visible_app_on_primary_monitor() -> bool {
    struct AppSearch {
        self_pid: u32,
        fg_hwnd: HWND,
        primary_mon: HMONITOR,
        found_app: bool,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = &mut *(lparam.0 as *mut AppSearch);
        if hwnd.0.is_null() {
            return true.into();
        }
        if is_desktop_shell_window(hwnd) {
            if hwnd == state.fg_hwnd {
                return false.into();
            }
            return true.into();
        }
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return true.into();
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == state.self_pid {
            return true.into();
        }

        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return true.into();
        }

        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0 {
            return true.into();
        }
        if (ex_style & WS_EX_NOACTIVATE.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0 {
            return true.into();
        }
        if (style & WS_CAPTION.0) == 0 && (ex_style & WS_EX_APPWINDOW.0) == 0 {
            return true.into();
        }

        let mut class_buf = [0u16; 64];
        let clen = GetClassNameW(hwnd, &mut class_buf);
        if clen > 0 {
            let cname = String::from_utf16_lossy(&class_buf[..clen as usize]);
            if matches!(
                cname.as_str(),
                "Windows.UI.Core.CoreWindow" | "ForegroundStaging" | "NotifyIconOverflowWindow"
            ) {
                return true.into();
            }
        }

        let mut rc = RECT::default();
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        );
        if hr.is_err() && GetWindowRect(hwnd, &mut rc).is_err() {
            return true.into();
        }
        if (rc.right - rc.left) < 80 || (rc.bottom - rc.top) < 60 || rc.left <= -30_000 {
            return true.into();
        }

        if MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) != state.primary_mon {
            return true.into();
        }

        state.found_app = true;
        false.into()
    }

    unsafe {
        let mut search = AppSearch {
            self_pid: GetCurrentProcessId(),
            fg_hwnd: GetForegroundWindow(),
            primary_mon: MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
            found_app: false,
        };
        let _ = EnumWindows(
            Some(enum_cb),
            LPARAM(&mut search as *mut AppSearch as isize),
        );
        search.found_app
    }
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
