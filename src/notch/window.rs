use std::mem::size_of;
use std::time::Instant;

use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, KillTimer,
    LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SetCursor, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_USERDATA, HTCLIENT, HWND_TOPMOST, IDC_ARROW,
    MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE,
    SW_SHOWNOACTIVATE, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_ENDSESSION, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCCREATE, WM_RBUTTONUP, WM_SETCURSOR,
    WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use crate::dock::taskbar::restore_taskbar;
use crate::dock::window::{
    query_dock_state, WM_DOCK_RESTORE_TASKBAR, WM_DOCK_TOGGLE_AUTOHIDE, WM_DOCK_TOGGLE_GENIE,
    WM_DOCK_TOGGLE_REPLACE, WM_DOCK_TOGGLE_VISIBLE,
};
use crate::notch::eye_state::{EyeState, NOTCH_HEIGHT_DIP, NOTCH_WIDTH_DIP};
use crate::notch::media::{MediaCommand, MediaController, MediaSnapshot};
use crate::notch::renderer::NotchRenderer;
use crate::notch::timer::TimerState;
use crate::notch::ui::{
    build_buttons, hit_test_buttons, ExpandedPanelState, PanelViewData, UiAction,
};
use crate::system::autostart;
use crate::system::context::ContextDetector;
use crate::system::tray::{
    TrayIcon, TrayMenuState, CMD_QUIT, CMD_RESTORE_TASKBAR, CMD_TOGGLE_AUTOSTART,
    CMD_TOGGLE_DOCK, CMD_TOGGLE_DOCK_AUTOHIDE, CMD_TOGGLE_GENIE, CMD_TOGGLE_NOTCH,
    CMD_TOGGLE_REPLACE_TASKBAR, WM_TRAYICON,
};
use crate::system::volume::{VolumeMonitor, VolumeOverlay};

const FRAME_TIMER_ID: usize = 1;
const FRAME_INTERVAL_MS: u32 = 16; // ~60 fps

#[derive(Debug, Clone, Copy)]
pub(crate) struct MonitorMetrics {
    pub(crate) rc: RECT,
    pub(crate) dpi: u32,
}

#[derive(Debug, Clone, Copy)]
struct Placement {
    origin: POINT,
    width: i32,
    height: i32,
    dpi: u32,
    screen_size: (f32, f32),
}

struct AppWindow {
    hwnd: HWND,
    started_at: Instant,
    state: EyeState,
    context: ContextDetector,
    panel: ExpandedPanelState,
    media: MediaController,
    volume: VolumeMonitor,
    timer: TimerState,
    renderer: NotchRenderer,
    tray: Option<TrayIcon>,
    dock_hwnd: Option<HWND>,
    monitor: MonitorMetrics,
    placement: Placement,
    user_visible: bool,
    hidden_for_fullscreen: bool,
    currently_shown: bool,
    ui_dirty: bool,
    last_media: MediaSnapshot,
    last_clock: String,
    last_battery: String,
    last_hover_dip: Option<(f32, f32)>,
    last_volume_overlay: Option<VolumeOverlay>,
}

impl AppWindow {
    fn refresh_monitor(&mut self) {
        self.monitor = query_primary_monitor(self.hwnd);
        self.recompute_placement();
    }

    fn recompute_placement(&mut self) {
        let (w_dip, h_dip, _) = self.panel.current_dimensions();
        let next = compute_placement_for_dip(self.monitor, w_dip, h_dip);
        let size_changed = next.width != self.placement.width
            || next.height != self.placement.height
            || next.origin.x != self.placement.origin.x
            || next.origin.y != self.placement.origin.y;
        self.placement = next;

        if size_changed {
            self.ui_dirty = true;
            self.state.invalidate();
            unsafe {
                let mut flags = SWP_NOACTIVATE;
                if self.currently_shown {
                    flags |= SWP_SHOWWINDOW;
                }
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    self.placement.origin.x,
                    self.placement.origin.y,
                    self.placement.width,
                    self.placement.height,
                    flags,
                );
            }
        }
    }

    fn sync_visibility(&mut self) {
        let should_show = self.user_visible && !self.hidden_for_fullscreen;
        if should_show == self.currently_shown {
            return;
        }
        self.currently_shown = should_show;
        unsafe {
            if should_show {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                self.ui_dirty = true;
                self.state.invalidate();
            } else {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let ctx = self.context.poll(now);

        if ctx.fullscreen_covering_monitor != self.hidden_for_fullscreen {
            self.hidden_for_fullscreen = ctx.fullscreen_covering_monitor;
            self.sync_visibility();
        }

        if self.timer.tick(now) {
            self.ui_dirty = true;
        }

        if !self.currently_shown {
            return;
        }

        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }

        let notch_rect = (
            self.placement.origin.x,
            self.placement.origin.y,
            self.placement.origin.x + self.placement.width,
            self.placement.origin.y + self.placement.height,
        );

        let pointer_inside = cursor.x >= notch_rect.0
            && cursor.x <= notch_rect.2
            && cursor.y >= notch_rect.1
            && cursor.y <= notch_rect.3;

        let expand_changed = self.panel.update_hover(now, pointer_inside);
        if expand_changed {
            self.recompute_placement();
            self.ui_dirty = true;
        }

        let scale = (self.placement.dpi as f32 / 96.0).max(1.0);
        let hover_dip = if self.panel.expand_t > 0.45 && pointer_inside {
            Some((
                (cursor.x - self.placement.origin.x) as f32 / scale,
                (cursor.y - self.placement.origin.y) as f32 / scale,
            ))
        } else {
            None
        };

        let volume_overlay = self.volume.poll(now);
        if volume_overlay != self.last_volume_overlay {
            self.last_volume_overlay = volume_overlay;
            self.ui_dirty = true;
            if volume_overlay.is_none() && !self.timer.active {
                self.state.invalidate();
            }
        }

        let (pose, eyes_changed) = if self.timer.active || volume_overlay.is_some() {
            (Default::default(), false)
        } else {
            self.state.step(
                now,
                (cursor.x, cursor.y),
                notch_rect,
                self.placement.screen_size,
                ctx,
            )
        };

        let media_snap = if self.panel.expand_t > 0.30 {
            self.media.snapshot()
        } else {
            self.last_media.clone()
        };
        if media_snap != self.last_media {
            self.last_media = media_snap;
            self.ui_dirty = true;
        }

        let clock_now = query_local_clock_12h();
        if clock_now != self.last_clock {
            self.last_clock = clock_now;
            if self.panel.expand_t > 0.30 {
                self.ui_dirty = true;
            }
        }

        let battery_now = query_battery_status();
        if battery_now != self.last_battery {
            self.last_battery = battery_now;
            if self.panel.expand_t > 0.30 {
                self.ui_dirty = true;
            }
        }

        if hover_dip != self.last_hover_dip {
            self.last_hover_dip = hover_dip;
            if self.panel.expand_t > 0.45 {
                self.ui_dirty = true;
            }
        }

        let media_bars_animating = self.panel.expand_t > 0.45
            && self.panel.active_tab == crate::notch::ui::NotchTab::Media
            && self.last_media.playing;

        if !(self.ui_dirty || eyes_changed || expand_changed || media_bars_animating) {
            return;
        }
        self.ui_dirty = false;

        let (_, _, bottom_radius_dip) = self.panel.current_dimensions();
        let timer_text = self.timer.formatted_remaining();
        let view_data = PanelViewData {
            tab: self.panel.active_tab,
            clock_text: &self.last_clock,
            battery_text: &self.last_battery,
            media: &self.last_media,
            timer_mode: self.timer.mode,
            timer_text: &timer_text,
            timer_running: self.timer.running,
            timer_active: self.timer.active,
            timer_progress: self.timer.progress(),
            volume_overlay,
        };

        let anim_secs = now.saturating_duration_since(self.started_at).as_secs_f32();
        let _ = self.renderer.render_and_present(
            self.hwnd,
            self.placement.origin,
            self.placement.width,
            self.placement.height,
            self.placement.dpi,
            bottom_radius_dip,
            self.panel.expand_t,
            pose,
            hover_dip,
            anim_secs,
            &view_data,
        );
    }

    fn handle_left_click(&mut self, lparam: LPARAM) {
        if !self.panel.expanded {
            self.panel.expanded = true;
            self.ui_dirty = true;
            return;
        }

        let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
        let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let scale = (self.placement.dpi as f32 / 96.0).max(1.0);
        let x_dip = x_px / scale;
        let y_dip = y_px / scale;

        let timer_text = self.timer.formatted_remaining();
        let action = {
            let view_data = PanelViewData {
                tab: self.panel.active_tab,
                clock_text: &self.last_clock,
                battery_text: &self.last_battery,
                media: &self.last_media,
                timer_mode: self.timer.mode,
                timer_text: &timer_text,
                timer_running: self.timer.running,
                timer_active: self.timer.active,
                timer_progress: self.timer.progress(),
                volume_overlay: self.last_volume_overlay,
            };
            let buttons = build_buttons(&view_data);
            hit_test_buttons(&buttons, x_dip, y_dip)
        };

        if let Some(action) = action {
            self.execute_action(action);
            self.ui_dirty = true;
            self.tick();
        }
    }

    fn execute_action(&mut self, action: UiAction) {
        match action {
            UiAction::SelectTab(tab) => self.panel.active_tab = tab,
            UiAction::MediaPrev => self.media.send(MediaCommand::Previous),
            UiAction::MediaPlayPause => self.media.send(MediaCommand::TogglePlayPause),
            UiAction::MediaNext => self.media.send(MediaCommand::Next),
            UiAction::TimerSetMode(mode) => {
                self.timer.set_mode(mode);
                self.state.invalidate();
            }
            UiAction::TimerToggleRun => self.timer.toggle_run(Instant::now()),
            UiAction::TimerReset => {
                self.timer.reset();
                self.state.invalidate();
            }
        }
    }

    fn toggle_user_visibility(&mut self) {
        self.user_visible = !self.user_visible;
        self.sync_visibility();
        if self.currently_shown {
            self.tick();
        }
    }
}

pub fn create_and_show_notch() -> Result<HWND> {
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name = w!("MacStyleNotchWindow");

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let initial_mon = query_primary_monitor(HWND::default());
        let initial = compute_placement_for_dip(initial_mon, NOTCH_WIDTH_DIP, NOTCH_HEIGHT_DIP);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("Mac Style Notch"),
            WS_POPUP | WS_VISIBLE,
            initial.origin.x,
            initial.origin.y,
            initial.width,
            initial.height,
            None,
            None,
            hinstance,
            None,
        )?;

        let now = Instant::now();
        let monitor = query_primary_monitor(hwnd);
        let placement = compute_placement_for_dip(monitor, NOTCH_WIDTH_DIP, NOTCH_HEIGHT_DIP);

        let mut app = Box::new(AppWindow {
            hwnd,
            started_at: now,
            state: EyeState::new(now),
            context: ContextDetector::new(hwnd, now),
            panel: ExpandedPanelState::new(now),
            media: MediaController::start(),
            volume: VolumeMonitor::new(now),
            timer: TimerState::new(),
            renderer: NotchRenderer::new()?,
            tray: TrayIcon::new(hwnd).ok(),
            dock_hwnd: None,
            monitor,
            placement,
            user_visible: true,
            hidden_for_fullscreen: false,
            currently_shown: true,
            ui_dirty: true,
            last_media: MediaSnapshot::default(),
            last_clock: query_local_clock_12h(),
            last_battery: query_battery_status(),
            last_hover_dip: None,
            last_volume_overlay: None,
        });

        app.tick();

        let app_ptr = Box::into_raw(app);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app_ptr as isize);
        let _ = SetTimer(hwnd, FRAME_TIMER_ID, FRAME_INTERVAL_MS, None);

        Ok(hwnd)
    }
}

pub fn set_dock_hwnd(notch_hwnd: HWND, dock_hwnd: HWND) {
    unsafe {
        let ptr = GetWindowLongPtrW(notch_hwnd, GWLP_USERDATA) as *mut AppWindow;
        if !ptr.is_null() {
            (*ptr).dock_hwnd = Some(dock_hwnd);
        }
    }
}

pub(crate) fn query_primary_monitor(hwnd: HWND) -> MonitorMetrics {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut info);

        let dpi = if !hwnd.is_invalid() {
            let d = GetDpiForWindow(hwnd);
            if d > 0 { d } else { 96 }
        } else {
            96
        };

        MonitorMetrics {
            rc: info.rcMonitor,
            dpi,
        }
    }
}

fn compute_placement_for_dip(mon: MonitorMetrics, w_dip: f32, h_dip: f32) -> Placement {
    let scale = (mon.dpi as f32 / 96.0).max(1.0);
    let width = (w_dip * scale).round() as i32;
    let height = (h_dip * scale).round() as i32;

    let monitor_w = (mon.rc.right - mon.rc.left).max(1);
    let monitor_h = (mon.rc.bottom - mon.rc.top).max(1);
    let x = mon.rc.left + (monitor_w - width) / 2;
    let y = mon.rc.top;

    Placement {
        origin: POINT { x, y },
        width,
        height,
        dpi: mon.dpi,
        screen_size: (monitor_w as f32, monitor_h as f32),
    }
}

fn format_clock_12h(hour_24: u16, minute: u16) -> String {
    let period = if hour_24 >= 12 { "PM" } else { "AM" };
    let hour_12 = match hour_24 % 12 {
        0 => 12,
        h => h,
    };
    format!("{hour_12}:{minute:02} {period}")
}

pub(crate) fn query_local_clock_12h() -> String {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format_clock_12h(st.wHour, st.wMinute)
}

pub(crate) fn query_local_date_short() -> String {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format!("{:02}/{:02}/{}", st.wMonth, st.wDay, st.wYear)
}

pub(crate) fn query_battery_info() -> (Option<u8>, bool, String) {
    let mut sps = SYSTEM_POWER_STATUS::default();
    let ok = unsafe { GetSystemPowerStatus(&mut sps).is_ok() };
    if !ok {
        return (None, false, "--".into());
    }
    let charging = sps.ACLineStatus == 1 || (sps.BatteryFlag & 8) != 0;
    if sps.BatteryLifePercent <= 100 {
        (Some(sps.BatteryLifePercent), charging, format!("{}%", sps.BatteryLifePercent))
    } else {
        (None, charging, "AC".into())
    }
}

pub(crate) fn query_battery_status() -> String {
    let (pct, charging, text) = query_battery_info();
    if let Some(p) = pct {
        if charging {
            format!("⚡{p}%")
        } else {
            format!("{p}%")
        }
    } else {
        text
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppWindow;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *ptr;

    match msg {
        WM_TIMER => {
            if wparam.0 == FRAME_TIMER_ID {
                app.tick();
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                    SetCursor(arrow);
                }
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONUP => {
            app.handle_left_click(lparam);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
            app.refresh_monitor();
            app.tick();
            LRESULT(0)
        }
        WM_TRAYICON => {
            let event = lparam.0 as u32;
            match event {
                WM_LBUTTONUP => {
                    app.toggle_user_visibility();
                }
                WM_RBUTTONUP => {
                    if let Some(tray) = &app.tray {
                        let dock_state = app.dock_hwnd.map(query_dock_state);
                        let state = TrayMenuState {
                            notch_visible: app.user_visible,
                            dock_visible: dock_state.map(|s| s.visible).unwrap_or(false),
                            replace_taskbar: dock_state.map(|s| s.replace_taskbar).unwrap_or(false),
                            dock_autohide: dock_state.map(|s| s.auto_hide).unwrap_or(false),
                            taskbar_hidden: dock_state.map(|s| s.taskbar_hidden).unwrap_or(false),
                            autostart_enabled: autostart::is_enabled(),
                            genie_enabled: dock_state.map(|s| s.genie_enabled).unwrap_or(true),
                        };
                        let _ = tray.show_context_menu(state);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            match cmd {
                CMD_TOGGLE_NOTCH => app.toggle_user_visibility(),
                CMD_TOGGLE_DOCK => {
                    if let Some(dock) = app.dock_hwnd {
                        let _ = PostMessageW(dock, WM_DOCK_TOGGLE_VISIBLE, WPARAM(0), LPARAM(0));
                    }
                }
                CMD_TOGGLE_REPLACE_TASKBAR => {
                    if let Some(dock) = app.dock_hwnd {
                        let _ = PostMessageW(dock, WM_DOCK_TOGGLE_REPLACE, WPARAM(0), LPARAM(0));
                    }
                }
                CMD_TOGGLE_DOCK_AUTOHIDE => {
                    if let Some(dock) = app.dock_hwnd {
                        let _ = PostMessageW(dock, WM_DOCK_TOGGLE_AUTOHIDE, WPARAM(0), LPARAM(0));
                    }
                }
                CMD_TOGGLE_GENIE => {
                    if let Some(dock) = app.dock_hwnd {
                        let _ = PostMessageW(dock, WM_DOCK_TOGGLE_GENIE, WPARAM(0), LPARAM(0));
                    }
                }
                CMD_RESTORE_TASKBAR => {
                    if let Some(dock) = app.dock_hwnd {
                        let _ = PostMessageW(dock, WM_DOCK_RESTORE_TASKBAR, WPARAM(0), LPARAM(0));
                    } else {
                        restore_taskbar();
                    }
                }
                CMD_TOGGLE_AUTOSTART => {
                    let next = !autostart::is_enabled();
                    let _ = autostart::set_enabled(next);
                }
                CMD_QUIT => {
                    if let Some(dock) = app.dock_hwnd.take() {
                        let _ = DestroyWindow(dock);
                    }
                    restore_taskbar();
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some(dock) = app.dock_hwnd.take() {
                let _ = DestroyWindow(dock);
            }
            restore_taskbar();
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                restore_taskbar();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(dock) = app.dock_hwnd.take() {
                let _ = DestroyWindow(dock);
            }
            restore_taskbar();
            let _ = KillTimer(hwnd, FRAME_TIMER_ID);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::format_clock_12h;

    #[test]
    fn formats_12_hour_clock_with_am_pm() {
        assert_eq!(format_clock_12h(0, 5), "12:05 AM");
        assert_eq!(format_clock_12h(9, 30), "9:30 AM");
        assert_eq!(format_clock_12h(12, 0), "12:00 PM");
        assert_eq!(format_clock_12h(13, 36), "1:36 PM");
    }
}
