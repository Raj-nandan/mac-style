use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{BOOL, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetClassNameW, GetForegroundWindow, IsWindowVisible, SetWindowPos,
    ShowWindow, SystemParametersInfoW, SPIF_SENDCHANGE, SPI_GETWORKAREA, SPI_SETWORKAREA,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, SW_SHOW,
};

use crate::dock::apps::trigger_tray_overflow_shortcut;

static TASKBAR_HIDDEN_BY_US: AtomicBool = AtomicBool::new(false);
static SAVED_WORK_AREA: Mutex<Option<RECT>> = Mutex::new(None);

/// Ensures the Windows taskbar is restored on startup recovery, panic, or drop.
pub struct TaskbarGuard {
    pub replace_taskbar: bool,
    tray_peek_started: Option<Instant>,
}

impl TaskbarGuard {
    pub fn new(replace_taskbar: bool) -> Self {
        install_panic_restore_hook();
        install_console_ctrl_hook();
        recover_if_needed();
        Self {
            replace_taskbar,
            tray_peek_started: None,
        }
    }

    pub fn sync(&mut self, dock_active: bool) {
        if let Some(started) = self.tray_peek_started {
            let now = Instant::now();
            let timed_out = now.saturating_duration_since(started) >= Duration::from_secs(25);
            let left_tray = now.saturating_duration_since(started) >= Duration::from_millis(900)
                && !is_tray_or_overflow_focused();
            if timed_out || left_tray {
                self.tray_peek_started = None;
                if self.replace_taskbar && dock_active {
                    set_taskbar_visibility(false);
                }
            } else {
                return;
            }
        }

        let should_hide = self.replace_taskbar && dock_active;
        let currently_hidden = TASKBAR_HIDDEN_BY_US.load(Ordering::SeqCst);
        if should_hide && !currently_hidden {
            hide_taskbar();
        } else if should_hide && currently_hidden {
            ensure_taskbar_hidden();
        } else if !should_hide && currently_hidden {
            restore_taskbar();
        }
    }

    pub fn toggle_tray_peek(&mut self, dock_active: bool) -> bool {
        if self.tray_peek_started.take().is_some() {
            if self.replace_taskbar && dock_active {
                set_taskbar_visibility(false);
            }
            return false;
        }
        set_taskbar_visibility(true);
        trigger_tray_overflow_shortcut();
        self.tray_peek_started = Some(Instant::now());
        true
    }

    pub fn is_tray_peek_active(&self) -> bool {
        self.tray_peek_started.is_some()
    }

    pub fn is_hidden(&self) -> bool {
        TASKBAR_HIDDEN_BY_US.load(Ordering::SeqCst)
    }
}

fn is_tray_or_overflow_focused() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let mut buf = [0u16; 96];
        let len = GetClassNameW(fg, &mut buf);
        if len <= 0 {
            return false;
        }
        let cls = String::from_utf16_lossy(&buf[..len as usize]);
        matches!(
            cls.as_str(),
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlIsland"
                | "XamlExplorerHostWindow"
        )
    }
}

impl Drop for TaskbarGuard {
    fn drop(&mut self) {
        if TASKBAR_HIDDEN_BY_US.load(Ordering::SeqCst) {
            restore_taskbar();
        }
    }
}

pub fn hide_taskbar() {
    let orig_work = {
        let mut guard = SAVED_WORK_AREA.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rc) = *guard {
            Some(rc)
        } else {
            let current = query_work_area();
            *guard = current;
            current
        }
    };

    set_taskbar_visibility(false);
    if let Some(mon_rc) = query_primary_monitor_rect() {
        let _ = set_work_area(mon_rc);
    }
    TASKBAR_HIDDEN_BY_US.store(true, Ordering::SeqCst);
    if let Some(lock_path) = lock_file_path() {
        if let Some(parent) = lock_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let payload = orig_work
            .map(encode_work_lock)
            .unwrap_or_else(|| "hidden".to_string());
        let _ = fs::write(lock_path, payload);
    }
}

pub fn restore_taskbar() {
    let saved_work = SAVED_WORK_AREA
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .or_else(|| {
            lock_file_path()
                .and_then(|p| fs::read_to_string(p).ok())
                .and_then(|s| parse_work_lock(&s))
        });

    set_taskbar_visibility(true);
    if let Some(orig) = saved_work {
        let _ = set_work_area(orig);
    }
    TASKBAR_HIDDEN_BY_US.store(false, Ordering::SeqCst);
    if let Some(lock_path) = lock_file_path() {
        let _ = fs::remove_file(lock_path);
    }
}

fn encode_work_lock(rc: RECT) -> String {
    format!("work:{},{},{},{}", rc.left, rc.top, rc.right, rc.bottom)
}

fn parse_work_lock(contents: &str) -> Option<RECT> {
    let rest = contents.trim().strip_prefix("work:")?;
    let mut parts = rest.split(',');
    let left = parts.next()?.parse::<i32>().ok()?;
    let top = parts.next()?.parse::<i32>().ok()?;
    let right = parts.next()?.parse::<i32>().ok()?;
    let bottom = parts.next()?.parse::<i32>().ok()?;
    if parts.next().is_some() || right <= left || bottom <= top {
        return None;
    }
    Some(RECT {
        left,
        top,
        right,
        bottom,
    })
}

fn query_work_area() -> Option<RECT> {
    let mut rc = RECT::default();
    unsafe {
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rc as *mut RECT as *mut c_void),
            Default::default(),
        )
        .is_ok()
            && rc.right > rc.left
            && rc.bottom > rc.top
        {
            Some(rc)
        } else {
            None
        }
    }
}

fn set_work_area(rc: RECT) -> bool {
    let mut target = rc;
    unsafe {
        SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            Some(&mut target as *mut RECT as *mut c_void),
            SPIF_SENDCHANGE,
        )
        .is_ok()
    }
}

fn query_primary_monitor_rect() -> Option<RECT> {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            Some(info.rcMonitor)
        } else {
            None
        }
    }
}

fn recover_if_needed() {
    if let Some(lock_path) = lock_file_path() {
        if lock_path.exists() {
            restore_taskbar();
        }
    }
}

fn install_panic_restore_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if TASKBAR_HIDDEN_BY_US.load(Ordering::SeqCst) {
            restore_taskbar();
        }
        prev(info);
    }));
}

fn install_console_ctrl_hook() {
    unsafe extern "system" fn handler(_ctrl_type: u32) -> BOOL {
        if TASKBAR_HIDDEN_BY_US.load(Ordering::SeqCst) {
            restore_taskbar();
        }
        false.into()
    }
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(handler), true);
    }
}

fn ensure_taskbar_hidden() {
    unsafe {
        if let Ok(primary) = FindWindowW(w!("Shell_TrayWnd"), None) {
            if !primary.is_invalid() && IsWindowVisible(primary).as_bool() {
                let _ = ShowWindow(primary, SW_HIDE);
            }
        }
        let mut secondary = HWND::default();
        while let Ok(found) = FindWindowExW(
            HWND::default(),
            secondary,
            w!("Shell_SecondaryTrayWnd"),
            None,
        ) {
            if found.is_invalid() {
                break;
            }
            if IsWindowVisible(found).as_bool() {
                let _ = ShowWindow(found, SW_HIDE);
            }
            secondary = found;
        }
    }
    if let (Some(work), Some(mon)) = (query_work_area(), query_primary_monitor_rect()) {
        if work.bottom < mon.bottom {
            let _ = set_work_area(mon);
        }
    }
}

fn set_taskbar_visibility(visible: bool) {
    let cmd = if visible { SW_SHOW } else { SW_HIDE };
    unsafe {
        if let Ok(primary) = FindWindowW(w!("Shell_TrayWnd"), None) {
            if !primary.is_invalid() {
                let _ = ShowWindow(primary, cmd);
                if visible {
                    let _ = SetWindowPos(
                        primary,
                        HWND::default(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE
                            | SWP_NOSIZE
                            | SWP_NOZORDER
                            | SWP_NOACTIVATE
                            | SWP_FRAMECHANGED
                            | SWP_SHOWWINDOW,
                    );
                }
            }
        }

        // Also update secondary monitor taskbars if present.
        let mut secondary = HWND::default();
        while let Ok(found) = FindWindowExW(
            HWND::default(),
            secondary,
            w!("Shell_SecondaryTrayWnd"),
            None,
        ) {
            if found.is_invalid() {
                break;
            }
            let _ = ShowWindow(found, cmd);
            if visible {
                let _ = SetWindowPos(
                    found,
                    HWND::default(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_NOZORDER
                        | SWP_NOACTIVATE
                        | SWP_FRAMECHANGED
                        | SWP_SHOWWINDOW,
                );
            }
            secondary = found;
        }
    }
}

fn lock_file_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(base)
            .join("MacStyle")
            .join("taskbar_hidden.lock"),
    )
}

#[cfg(test)]
mod tests {
    use super::{encode_work_lock, parse_work_lock};
    use windows::Win32::Foundation::RECT;

    #[test]
    fn encodes_and_parses_work_area_lock() {
        let rc = RECT {
            left: 0,
            top: 0,
            right: 1366,
            bottom: 720,
        };
        let encoded = encode_work_lock(rc);
        let parsed = parse_work_lock(&encoded).unwrap();
        assert_eq!(
            (parsed.left, parsed.top, parsed.right, parsed.bottom),
            (0, 0, 1366, 720)
        );
        assert!(parse_work_lock("hidden").is_none());
    }
}
