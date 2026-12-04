use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetClassNameW, GetForegroundWindow, IsWindowVisible, SetWindowPos,
    ShowWindow, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOW,
};

use crate::dock::apps::trigger_tray_overflow_shortcut;

static TASKBAR_HIDDEN_BY_US: AtomicBool = AtomicBool::new(false);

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
    set_taskbar_visibility(false);
    TASKBAR_HIDDEN_BY_US.store(true, Ordering::SeqCst);
    if let Some(lock_path) = lock_file_path() {
        if let Some(parent) = lock_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(lock_path, b"hidden");
    }
}

pub fn restore_taskbar() {
    set_taskbar_visibility(true);
    TASKBAR_HIDDEN_BY_US.store(false, Ordering::SeqCst);
    if let Some(lock_path) = lock_file_path() {
        let _ = fs::remove_file(lock_path);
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
