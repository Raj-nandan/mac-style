use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::{DragAcceptFiles, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowLongW,
    GetWindowThreadProcessId, IsIconic, IsWindow, KillTimer, LoadCursorW, PostMessageW,
    RegisterClassExW, SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TrackPopupMenu, CHILDID_SELF, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, GWLP_USERDATA, GWL_STYLE, HTCLIENT, HWND_TOPMOST, IDC_ARROW,
    MA_NOACTIVATE, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, OBJID_WINDOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_MINIMIZE, SW_RESTORE,
    SW_SHOWNOACTIVATE, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_APP, WM_CAPTURECHANGED, WM_CLOSE, WM_COMMAND, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DROPFILES, WM_ENDSESSION, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NULL, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use crate::dock::apps::{self as dock_apps, DockActivateOutcome, DockApps};
use crate::dock::layout::{
    build_dock_layout, hit_test_dock, should_reveal_dock, DockAction, DockAnimState, DockLayout,
    DOCK_BOTTOM_MARGIN_DIP, DOCK_MAX_WIDTH_DIP, DOCK_PILL_HEIGHT_DIP, DOCK_TOTAL_HEIGHT_DIP,
};
use crate::dock::renderer::{DockRenderer, DockStatusData};
use crate::dock::taskbar::{restore_taskbar, TaskbarGuard};
use crate::dock::tray_popup::TrayPopup;
use crate::genie::capture::{
    capture_window_snapshot, query_normal_window_rect, WindowSnapshotCache,
};
use crate::genie::mesh::GenieDirection;
use crate::genie::overlay::{CompletedGenieAnim, GenieOverlay};
use crate::notch::window::{
    query_battery_info, query_local_clock_12h, query_local_date_short, query_primary_monitor,
    MonitorMetrics,
};
use crate::system::brightness::BrightnessMonitor;
use crate::system::context::ContextDetector;
use crate::system::volume::VolumeMonitor;

const FRAME_TIMER_ID: usize = 1;
const FRAME_INTERVAL_MS: u32 = 16;
const GENIE_FRAME_INTERVAL_MS: u32 = 8;

pub const WM_DOCK_TOGGLE_VISIBLE: u32 = WM_APP + 10;
pub const WM_DOCK_TOGGLE_REPLACE: u32 = WM_APP + 11;
pub const WM_DOCK_TOGGLE_AUTOHIDE: u32 = WM_APP + 12;
pub const WM_DOCK_RESTORE_TASKBAR: u32 = WM_APP + 13;
pub const WM_DOCK_QUERY_STATE: u32 = WM_APP + 14;
pub const CMD_TRAY_PEEK_REQUEST: u32 = WM_APP + 15;
pub const WM_DOCK_TOGGLE_GENIE: u32 = WM_APP + 16;
const WM_DOCK_EXT_MINIMIZE: u32 = WM_APP + 17;

static HOOK_DOCK_HWND: AtomicIsize = AtomicIsize::new(0);

const CMD_DOCK_PIN_TOGGLE: usize = 2001;
const CMD_DOCK_OPEN_APP: usize = 2002;
const CMD_DOCK_CLOSE_APP: usize = 2003;
const CMD_DOCK_OPEN_BIN: usize = 2004;
const CMD_DOCK_EMPTY_BIN: usize = 2005;
const CMD_DOCK_AUTOHIDE: usize = 2006;
const CMD_DOCK_REPLACE_TASKBAR: usize = 2007;
const CMD_DOCK_RESTORE_TASKBAR: usize = 2008;
const CMD_DOCK_HIDE: usize = 2009;

#[derive(Debug, Clone, Copy)]
pub struct DockStateSnapshot {
    pub visible: bool,
    pub replace_taskbar: bool,
    pub auto_hide: bool,
    pub taskbar_hidden: bool,
    pub genie_enabled: bool,
}

pub fn query_dock_state(dock_hwnd: HWND) -> DockStateSnapshot {
    let bits = unsafe { SendMessageW(dock_hwnd, WM_DOCK_QUERY_STATE, WPARAM(0), LPARAM(0)).0 };
    DockStateSnapshot {
        visible: (bits & 1) != 0,
        replace_taskbar: (bits & 2) != 0,
        auto_hide: (bits & 4) != 0,
        taskbar_hidden: (bits & 8) != 0,
        genie_enabled: (bits & 16) != 0,
    }
}

#[derive(Debug, Clone, Copy)]
struct DockPlacement {
    origin: POINT,
    width: i32,
    height: i32,
    dpi: u32,
    width_dip: f32,
}

#[derive(Debug, Clone, Copy)]
struct DragState {
    pressed_action: DockAction,
    start_x_dip: f32,
    grab_offset_x_dip: f32,
    app_idx: Option<usize>,
    moved: bool,
}

enum ContextMenuTarget {
    App(usize),
    RecycleBin,
    DockBg,
}

struct DockWindow {
    hwnd: HWND,
    taskbar: TaskbarGuard,
    apps: DockApps,
    anim: DockAnimState,
    context: ContextDetector,
    volume: VolumeMonitor,
    brightness: BrightnessMonitor,
    renderer: DockRenderer,
    tray_popup: Option<TrayPopup>,
    monitor: MonitorMetrics,
    placement: DockPlacement,
    layout: DockLayout,
    user_visible: bool,
    hidden_for_fullscreen: bool,
    currently_shown: bool,
    dirty: bool,
    last_render_at: Instant,
    last_hover_dip: Option<(f32, f32)>,
    last_clock: String,
    last_date: String,
    last_battery: String,
    last_battery_pct: Option<u8>,
    last_battery_charging: bool,
    last_volume: String,
    last_brightness: String,
    last_tray_peek: bool,
    drag: Option<DragState>,
    menu_target: Option<ContextMenuTarget>,
    menu_open: bool,
    hover_grace_until: Option<Instant>,
    genie_enabled: bool,
    genie_overlay: Option<GenieOverlay>,
    snapshot_cache: WindowSnapshotCache,
    last_fg_raw: isize,
    fg_changed_at: Instant,
    last_fg_snap_at: Instant,
    fg_snap_taken: bool,
    dwm_muted_hwnds: HashMap<isize, Instant>,
    suppress_hook_until: HashMap<isize, Instant>,
    win_event_hook: Option<HWINEVENTHOOK>,
    fast_timer_active: bool,
}

impl DockWindow {
    fn recompute_placement(&mut self) {
        self.monitor = query_primary_monitor(self.hwnd);
        let next = compute_dock_placement(self.monitor);
        let changed = next.width != self.placement.width
            || next.height != self.placement.height
            || next.origin.x != self.placement.origin.x
            || next.origin.y != self.placement.origin.y
            || next.dpi != self.placement.dpi;
        self.placement = next;

        if changed {
            self.dirty = true;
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
        let should_show =
            self.user_visible && !self.hidden_for_fullscreen && self.anim.reveal_t > 0.01;
        if should_show != self.currently_shown {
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
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    self.dirty = true;
                } else {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
        }
        self.taskbar.sync(self.user_visible);
    }

    fn client_px_to_dip(&self, x_px: i32, y_px: i32) -> (f32, f32) {
        let scale = (self.placement.dpi as f32 / 96.0).max(1.0);
        (x_px as f32 / scale, y_px as f32 / scale)
    }

    fn cursor_hover_and_edge(&self) -> (Option<(f32, f32)>, bool) {
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&mut cursor).is_err() } {
            return (None, false);
        }
        let scale = (self.placement.dpi as f32 / 96.0).max(1.0);
        let x_dip = (cursor.x - self.placement.origin.x) as f32 / scale;
        let y_dip = (cursor.y - self.placement.origin.y) as f32 / scale;

        let hot_edge_px = (5.0 * scale).round().max(4.0) as i32;
        let in_monitor_x = cursor.x >= self.monitor.rc.left && cursor.x <= self.monitor.rc.right;
        let near_bottom_edge =
            in_monitor_x && cursor.y >= self.monitor.rc.bottom - hot_edge_px;

        let (pl, pt, pr, _pb) = self.layout.pill_rect;
        let in_window_x = x_dip >= 0.0 && x_dip <= self.placement.width_dip;
        let in_pill = self.anim.reveal_t > 0.25
            && in_monitor_x
            && in_window_x
            && x_dip >= (pl - 12.0)
            && x_dip <= (pr + 12.0)
            && y_dip >= (pt - 16.0)
            && cursor.y <= self.monitor.rc.bottom;

        let active_hover = if in_pill { Some((x_dip, y_dip)) } else { None };
        (active_hover, near_bottom_edge || in_pill)
    }

    fn render_origin_for_reveal(&self) -> POINT {
        if self.anim.reveal_t >= 0.999 {
            return self.placement.origin;
        }
        let scale = (self.placement.dpi as f32 / 96.0).max(1.0);
        let slide_dip = DOCK_PILL_HEIGHT_DIP + DOCK_BOTTOM_MARGIN_DIP + 8.0;
        let offset_px = ((1.0 - self.anim.reveal_t) * slide_dip * scale).round() as i32;
        POINT {
            x: self.placement.origin.x,
            y: self.placement.origin.y + offset_px,
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();

        let mut completed_anims = Vec::new();
        let mut genie_active = false;
        if let Some(overlay) = &mut self.genie_overlay {
            if overlay.is_active() {
                completed_anims = overlay.tick(now);
                genie_active = overlay.is_active();
            }
        }
        for done in completed_anims {
            self.finish_genie_animation(done, now);
        }
        self.sync_timer_cadence(genie_active);
        self.unmute_expired_dwm_transitions(now);

        let ctx = self.context.poll(now);
        if ctx.fullscreen_covering_monitor != self.hidden_for_fullscreen {
            self.hidden_for_fullscreen = ctx.fullscreen_covering_monitor;
            self.dirty = true;
        }

        if !self.user_visible || self.hidden_for_fullscreen {
            self.sync_visibility();
            return;
        }

        if let Some(popup) = &self.tray_popup {
            if popup.is_visible() {
                if let Some(btn_rc) = self.hidden_tray_screen_rect() {
                    if popup.poll_outside_click(btn_rc) {
                        self.dirty = true;
                    }
                }
            }
        }

        let (hover_dip, pointer_near) = self.cursor_hover_and_edge();
        if pointer_near {
            self.hover_grace_until = Some(now + Duration::from_millis(260));
        } else if self
            .hover_grace_until
            .map(|until| now >= until)
            .unwrap_or(false)
        {
            self.hover_grace_until = None;
        }

        let tray_open = self
            .tray_popup
            .as_ref()
            .map(|p| p.is_visible())
            .unwrap_or(false);
        let held = pointer_near
            || self.hover_grace_until.map(|u| u > now).unwrap_or(false)
            || tray_open
            || self.menu_open
            || self.drag.is_some()
            || self.anim.has_bounces()
            || genie_active;
        let should_reveal =
            should_reveal_dock(self.anim.auto_hide, ctx.has_visible_app_window, held);

        let was_visible = self.currently_shown;
        let (bouncing, reveal_changed, sliding) = self.anim.step(now, should_reveal);

        // Once reveal_t reaches 0, hide HWND so bottom controls of apps underneath stay clickable.
        if was_visible && self.anim.reveal_t <= 0.01 {
            self.sync_visibility();
            return;
        }

        if genie_active && !reveal_changed && self.currently_shown {
            self.sync_visibility();
            return;
        }

        let apps_changed = if genie_active {
            false
        } else {
            self.apps.poll(now)
        };
        if apps_changed {
            self.snapshot_cache.prune_closed();
            if let Some(popup) = &self.tray_popup {
                if popup.is_visible() {
                    popup.refresh_apps(self.apps.collect_hidden_tray_apps());
                }
            }
        }
        if !genie_active {
            self.poll_foreground_snapshot_cache(now);
        }

        if self.anim.reveal_t <= 0.01 {
            self.sync_visibility();
            return;
        }

        let _ = self.volume.poll(now);
        self.brightness.poll(now);

        let clock = query_local_clock_12h();
        let date = query_local_date_short();
        let (battery_pct, battery_charging, battery) = query_battery_info();
        let volume = self.volume.current_label();
        let brightness = self.brightness.current_label();
        let tray_active = self.is_tray_active();
        let status_changed = clock != self.last_clock
            || date != self.last_date
            || battery != self.last_battery
            || battery_pct != self.last_battery_pct
            || battery_charging != self.last_battery_charging
            || volume != self.last_volume
            || brightness != self.last_brightness
            || tray_active != self.last_tray_peek;

        if status_changed {
            self.last_clock = clock;
            self.last_date = date;
            self.last_battery = battery;
            self.last_battery_pct = battery_pct;
            self.last_battery_charging = battery_charging;
            self.last_volume = volume;
            self.last_brightness = brightness;
            self.last_tray_peek = tray_active;
        }

        let hover_changed = hover_dip != self.last_hover_dip;
        if hover_changed {
            self.last_hover_dip = hover_dip;
        }

        let periodic_refresh =
            now.saturating_duration_since(self.last_render_at) >= Duration::from_secs(1);
        let becoming_visible = !was_visible && self.anim.reveal_t > 0.01;

        if !(self.dirty
            || becoming_visible
            || apps_changed
            || status_changed
            || hover_changed
            || bouncing
            || reveal_changed
            || sliding
            || (hover_dip.is_some() && periodic_refresh))
        {
            self.sync_visibility();
            return;
        }

        self.dirty = false;
        self.last_render_at = now;

        let mut next_layout = build_dock_layout(
            self.placement.width_dip,
            &self.apps.items,
            hover_dip,
            &self.anim,
            now,
            self.apps.recycle_bin_nonempty,
        );
        self.anim.apply_smooth_positions(&mut next_layout);
        self.layout = next_layout;

        let status = DockStatusData {
            clock_text: &self.last_clock,
            date_text: &self.last_date,
            battery_text: &self.last_battery,
            battery_percent: self.last_battery_pct,
            battery_charging: self.last_battery_charging,
            volume_text: &self.last_volume,
            brightness_text: &self.last_brightness,
            network_connected: self.apps.network_connected,
            tray_peek_active: self.is_tray_active(),
        };

        let render_origin = self.render_origin_for_reveal();
        let _ = self.renderer.render_and_present(
            self.hwnd,
            render_origin,
            self.placement.width,
            self.placement.height,
            self.placement.dpi,
            self.anim.reveal_t,
            &self.layout,
            &status,
        );
        self.sync_visibility();
    }

    fn execute_action(&mut self, action: DockAction) {
        let now = Instant::now();
        match action {
            DockAction::StartMenu => dock_apps::open_start_menu(),
            DockAction::TaskView => dock_apps::open_task_view(),
            DockAction::App(idx) => {
                let key = self.apps.items.get(idx).map(|item| item.key.clone());
                match self.apps.activate_or_launch(idx) {
                    DockActivateOutcome::Launched => {
                        if let Some(k) = key {
                            self.anim.trigger_bounce(&k, now);
                            self.dirty = true;
                        }
                    }
                    DockActivateOutcome::MinimizeWindow(hwnd) => {
                        self.minimize_window_with_genie(hwnd, now);
                    }
                    DockActivateOutcome::RestoreWindow(hwnd) => {
                        self.restore_window_with_genie(hwnd, now);
                    }
                    DockActivateOutcome::None => {}
                }
            }
            DockAction::Downloads => dock_apps::open_downloads(),
            DockAction::RecycleBin => dock_apps::open_recycle_bin(),
            DockAction::HiddenTray => {
                self.toggle_tray_popup();
            }
            DockAction::Wifi => dock_apps::open_wifi_flyout(),
            DockAction::Bluetooth => dock_apps::open_bluetooth_flyout(),
            DockAction::Volume => dock_apps::open_volume_mixer(),
            DockAction::Brightness => dock_apps::open_display_settings(),
            DockAction::Battery => dock_apps::open_battery_settings(),
        }
    }

    fn is_tray_active(&self) -> bool {
        self.tray_popup.as_ref().map(|p| p.is_visible()).unwrap_or(false)
            || self.taskbar.is_tray_peek_active()
    }

    fn hidden_tray_screen_rect(&self) -> Option<RECT> {
        let slot = self
            .layout
            .slots
            .iter()
            .find(|s| s.action == DockAction::HiddenTray)?;
        let scale = (self.placement.dpi as f32 / 96.0).max(1.0);
        let (l, t, r, b) = slot.rect;
        Some(RECT {
            left: self.placement.origin.x + (l * scale).round() as i32,
            top: self.placement.origin.y + (t * scale).round() as i32,
            right: self.placement.origin.x + (r * scale).round() as i32,
            bottom: self.placement.origin.y + (b * scale).round() as i32,
        })
    }

    fn toggle_tray_popup(&mut self) {
        let Some(popup) = &self.tray_popup else {
            return;
        };
        if popup.is_visible() {
            popup.hide();
            self.dirty = true;
            return;
        }

        let hidden_apps = self.apps.collect_hidden_tray_apps();
        let scale = (self.placement.dpi as f32 / 96.0).max(1.0);
        let anchor_cx_px = self
            .hidden_tray_screen_rect()
            .map(|r| (r.left + r.right) / 2)
            .unwrap_or(self.placement.origin.x + self.placement.width / 2);
        let anchor_bottom_y_px = self.placement.origin.y
            + (self.layout.pill_rect.1 * scale).round() as i32
            - (8.0 * scale).round() as i32;

        popup.show(
            anchor_cx_px,
            anchor_bottom_y_px,
            self.placement.dpi,
            self.monitor.rc,
            hidden_apps,
            self.anim.auto_hide,
            self.taskbar.is_hidden(),
        );
        self.dirty = true;
    }

    fn handle_mouse_wheel(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let target = self
            .cursor_hover_and_edge()
            .0
            .and_then(|(x_dip, y_dip)| hit_test_dock(&self.layout, x_dip, y_dip));

        match target {
            Some(DockAction::Brightness) => {
                let step = if delta > 0 { 5 } else { -5 };
                self.brightness.adjust_brightness(step);
                self.last_brightness = self.brightness.current_label();
            }
            Some(DockAction::Volume) | _ => {
                let step = if delta > 0 { 4 } else { -4 };
                self.volume.adjust_volume(step);
                self.last_volume = self.volume.current_label();
            }
        }
        self.dirty = true;
        self.tick();
    }

    fn handle_left_down(&mut self, x_px: i32, y_px: i32) {
        let (x_dip, y_dip) = self.client_px_to_dip(x_px, y_px);
        let Some(action) = hit_test_dock(&self.layout, x_dip, y_dip) else {
            return;
        };

        let (app_idx, grab_offset_x_dip) = match action {
            DockAction::App(idx) => {
                let center_x = self
                    .layout
                    .slots
                    .iter()
                    .find(|s| s.action == action)
                    .map(|s| (s.rect.0 + s.rect.2) * 0.5)
                    .unwrap_or(x_dip);
                (Some(idx), x_dip - center_x)
            }
            _ => (None, 0.0),
        };

        self.drag = Some(DragState {
            pressed_action: action,
            start_x_dip: x_dip,
            grab_offset_x_dip,
            app_idx,
            moved: false,
        });
        unsafe {
            SetCapture(self.hwnd);
        }
    }

    fn handle_mouse_move(&mut self, x_px: i32, y_px: i32) {
        if let Some(mut drag) = self.drag {
            let now = Instant::now();
            let (x_dip, _y_dip) = self.client_px_to_dip(x_px, y_px);
            if !drag.moved && drag.app_idx.is_some() && (x_dip - drag.start_x_dip).abs() >= 7.0 {
                drag.moved = true;
                if let Some(idx) = drag.app_idx {
                    if let Some(pinned_idx) = self.apps.pin_item_at(idx, now) {
                        drag.app_idx = Some(pinned_idx);
                        drag.pressed_action = DockAction::App(pinned_idx);
                        if let Some(key) = self.apps.items.get(pinned_idx).map(|i| i.key.clone()) {
                            self.anim
                                .start_drag(&key, x_dip, drag.grab_offset_x_dip);
                        }
                    } else {
                        drag.app_idx = None;
                    }
                }
            }
            if drag.moved {
                self.anim.update_drag(x_dip);
                if let Some(mut from_idx) = drag.app_idx {
                    let pinned_count = self.apps.pinned_count();
                    let rest_layout = build_dock_layout(
                        self.placement.width_dip,
                        &self.apps.items,
                        None,
                        &self.anim,
                        now,
                        self.apps.recycle_bin_nonempty,
                    );
                    let rest_centers: Vec<f32> = rest_layout
                        .slots
                        .iter()
                        .filter_map(|s| match s.action {
                            DockAction::App(i) if i < pinned_count => {
                                Some((s.rect.0 + s.rect.2) * 0.5)
                            }
                            _ => None,
                        })
                        .collect();

                    let drag_center_x = x_dip - drag.grab_offset_x_dip;
                    let mut target_idx = from_idx;
                    if from_idx + 1 < rest_centers.len()
                        && drag_center_x > rest_centers[from_idx + 1] + 2.0
                    {
                        target_idx = from_idx + 1;
                    } else if from_idx > 0
                        && from_idx - 1 < rest_centers.len()
                        && drag_center_x < rest_centers[from_idx - 1] - 2.0
                    {
                        target_idx = from_idx - 1;
                    }

                    if target_idx != from_idx {
                        self.apps.reorder_pin(from_idx, target_idx, now);
                        from_idx = target_idx;
                        drag.app_idx = Some(from_idx);
                        drag.pressed_action = DockAction::App(from_idx);
                    }
                }
                self.dirty = true;
            }
            self.drag = Some(drag);
        } else {
            self.dirty = true;
        }
        self.tick();
    }

    fn handle_left_up(&mut self, x_px: i32, y_px: i32) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        unsafe {
            let _ = ReleaseCapture();
        }
        self.anim.end_drag();
        if !drag.moved {
            let (x_dip, y_dip) = self.client_px_to_dip(x_px, y_px);
            let target = hit_test_dock(&self.layout, x_dip, y_dip).unwrap_or(drag.pressed_action);
            self.execute_action(target);
        }
        self.dirty = true;
        self.tick();
    }

    fn show_context_menu(&mut self, x_px: i32, y_px: i32) {
        let (x_dip, y_dip) = self.client_px_to_dip(x_px, y_px);
        let hit = hit_test_dock(&self.layout, x_dip, y_dip);

        match hit {
            Some(DockAction::Wifi) => {
                dock_apps::open_wifi_settings();
                return;
            }
            Some(DockAction::Bluetooth) => {
                dock_apps::open_bluetooth_settings();
                return;
            }
            Some(DockAction::Volume) => {
                self.volume.toggle_mute();
                self.last_volume = self.volume.current_label();
                self.dirty = true;
                self.tick();
                return;
            }
            Some(DockAction::Brightness) => {
                dock_apps::open_display_settings();
                return;
            }
            Some(DockAction::HiddenTray) => {
                self.toggle_tray_popup();
                self.tick();
                return;
            }
            _ => {}
        }

        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };

            match hit {
                Some(DockAction::App(idx)) => {
                    let Some(item) = self.apps.items.get(idx) else {
                        let _ = DestroyMenu(menu);
                        return;
                    };
                    self.menu_target = Some(ContextMenuTarget::App(idx));

                    let open_label = if item.hwnds.is_empty() {
                        w!("Open")
                    } else {
                        w!("Switch to Window")
                    };
                    let _ = AppendMenuW(menu, MF_STRING, CMD_DOCK_OPEN_APP, open_label);

                    let pin_label = if item.pinned {
                        w!("Unpin from Dock")
                    } else {
                        w!("Pin to Dock")
                    };
                    let _ = AppendMenuW(menu, MF_STRING, CMD_DOCK_PIN_TOGGLE, pin_label);

                    if !item.hwnds.is_empty() {
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                        let _ = AppendMenuW(menu, MF_STRING, CMD_DOCK_CLOSE_APP, w!("Close App"));
                    }
                }
                Some(DockAction::RecycleBin) => {
                    self.menu_target = Some(ContextMenuTarget::RecycleBin);
                    let _ = AppendMenuW(menu, MF_STRING, CMD_DOCK_OPEN_BIN, w!("Open Recycle Bin"));
                    if self.apps.recycle_bin_nonempty {
                        let _ = AppendMenuW(
                            menu,
                            MF_STRING,
                            CMD_DOCK_EMPTY_BIN,
                            w!("Empty Recycle Bin"),
                        );
                    }
                }
                _ => {
                    self.menu_target = Some(ContextMenuTarget::DockBg);
                    let autohide_flags = MF_STRING
                        | if self.anim.auto_hide {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        };
                    let _ = AppendMenuW(menu, autohide_flags, CMD_DOCK_AUTOHIDE, w!("Auto-hide Dock"));

                    let replace_flags = MF_STRING
                        | if self.taskbar.replace_taskbar {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        };
                    let _ = AppendMenuW(
                        menu,
                        replace_flags,
                        CMD_DOCK_REPLACE_TASKBAR,
                        w!("Replace Windows Taskbar"),
                    );

                    if self.taskbar.is_hidden() {
                        let _ = AppendMenuW(
                            menu,
                            MF_STRING,
                            CMD_DOCK_RESTORE_TASKBAR,
                            w!("Restore Windows Taskbar Now"),
                        );
                    }
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                    let _ = AppendMenuW(menu, MF_STRING, CMD_DOCK_HIDE, w!("Hide Dock"));
                }
            }

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);
            self.menu_open = true;
            let _ = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                None,
            );
            self.menu_open = false;
            let _ = PostMessageW(self.hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
        }
    }

    fn handle_command(&mut self, cmd: usize) {
        let now = Instant::now();
        match cmd {
            CMD_DOCK_OPEN_APP => {
                if let Some(ContextMenuTarget::App(idx)) = self.menu_target {
                    self.execute_action(DockAction::App(idx));
                }
            }
            CMD_DOCK_PIN_TOGGLE => {
                if let Some(ContextMenuTarget::App(idx)) = self.menu_target {
                    self.apps.toggle_pin_for_item(idx, now);
                }
            }
            CMD_DOCK_CLOSE_APP => {
                if let Some(ContextMenuTarget::App(idx)) = self.menu_target {
                    if let Some(item) = self.apps.items.get(idx) {
                        for &target_hwnd in &item.hwnds {
                            unsafe {
                                let _ = PostMessageW(target_hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                            }
                        }
                    }
                    self.apps.refresh_now(now);
                }
            }
            CMD_DOCK_OPEN_BIN => dock_apps::open_recycle_bin(),
            CMD_DOCK_EMPTY_BIN => {
                dock_apps::empty_recycle_bin(self.hwnd);
                self.apps.refresh_now(now);
            }
            CMD_DOCK_AUTOHIDE => {
                self.anim.auto_hide = !self.anim.auto_hide;
            }
            CMD_DOCK_REPLACE_TASKBAR => {
                self.taskbar.replace_taskbar = !self.taskbar.replace_taskbar;
                self.taskbar.sync(self.user_visible);
            }
            CMD_DOCK_RESTORE_TASKBAR => {
                self.taskbar.replace_taskbar = false;
                restore_taskbar();
            }
            CMD_DOCK_HIDE => {
                self.user_visible = false;
                self.sync_visibility();
            }
            _ => {}
        }
        self.menu_target = None;
        self.dirty = true;
        self.tick();
    }

    fn state_bitmask(&self) -> isize {
        let mut bits = 0isize;
        if self.user_visible {
            bits |= 1;
        }
        if self.taskbar.replace_taskbar {
            bits |= 2;
        }
        if self.anim.auto_hide {
            bits |= 4;
        }
        if self.taskbar.is_hidden() {
            bits |= 8;
        }
        if self.genie_enabled {
            bits |= 16;
        }
        bits
    }

    fn poll_foreground_snapshot_cache(&mut self, now: Instant) {
        if !self.genie_enabled || self.hidden_for_fullscreen || self.drag.is_some() {
            return;
        }
        if self
            .genie_overlay
            .as_ref()
            .map(|o| o.is_active())
            .unwrap_or(false)
        {
            return;
        }

        let fg = unsafe { GetForegroundWindow() };
        let fg_raw = fg.0 as isize;
        if fg_raw == 0 || self.is_own_process_window(fg) {
            return;
        }

        if fg_raw != self.last_fg_raw {
            self.last_fg_raw = fg_raw;
            self.fg_changed_at = now;
            self.fg_snap_taken = false;
            return;
        }

        let should_capture = if !self.fg_snap_taken {
            now.saturating_duration_since(self.fg_changed_at) >= Duration::from_millis(320)
        } else {
            now.saturating_duration_since(self.last_fg_snap_at) >= Duration::from_secs(2)
        };
        if !should_capture {
            return;
        }

        if let Some(snap) = capture_window_snapshot(fg) {
            self.snapshot_cache.insert(snap);
            self.fg_snap_taken = true;
            self.last_fg_snap_at = now;
        }
    }

    fn is_own_process_window(&self, hwnd: HWND) -> bool {
        if hwnd == self.hwnd {
            return true;
        }
        if let Some(overlay) = &self.genie_overlay {
            if hwnd == overlay.hwnd() {
                return true;
            }
        }
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            pid == GetCurrentProcessId()
        }
    }

    fn dock_slot_screen_rect_for_hwnd(&self, target_hwnd: HWND) -> RECT {
        let scale = (self.placement.dpi as f32 / 96.0).max(1.0);
        if self.user_visible && !self.hidden_for_fullscreen {
            if let Some((app_idx, _)) = self
                .apps
                .items
                .iter()
                .enumerate()
                .find(|(_, item)| item.hwnds.contains(&target_hwnd))
            {
                if let Some(slot) = self
                    .layout
                    .slots
                    .iter()
                    .find(|s| s.action == DockAction::App(app_idx))
                {
                    let (l, t, r, b) = slot.rect;
                    return RECT {
                        left: self.placement.origin.x + (l * scale).round() as i32,
                        top: self.placement.origin.y + (t * scale).round() as i32,
                        right: self.placement.origin.x + (r * scale).round() as i32,
                        bottom: self.placement.origin.y + (b * scale).round() as i32,
                    };
                }
            }
        }

        // Fallback to Dock pill bottom center (or primary monitor bottom center if Dock is hidden).
        let (pl, pt, pr, pb) = self.layout.pill_rect;
        let icon_px = (38.0 * scale).round() as i32;
        let cx = if self.user_visible && pr > pl {
            self.placement.origin.x + (((pl + pr) * 0.5) * scale).round() as i32
        } else {
            (self.monitor.rc.left + self.monitor.rc.right) / 2
        };
        let cy = if self.user_visible && pb > pt {
            self.placement.origin.y + (((pt + pb) * 0.5) * scale).round() as i32
        } else {
            self.monitor.rc.bottom - icon_px
        };
        RECT {
            left: cx - icon_px / 2,
            top: cy - icon_px / 2,
            right: cx + icon_px / 2,
            bottom: cy + icon_px / 2,
        }
    }

    fn sync_timer_cadence(&mut self, fast: bool) {
        if self.fast_timer_active == fast {
            return;
        }
        self.fast_timer_active = fast;
        let interval = if fast {
            GENIE_FRAME_INTERVAL_MS
        } else {
            FRAME_INTERVAL_MS
        };
        unsafe {
            let _ = SetTimer(self.hwnd, FRAME_TIMER_ID, interval, None);
        }
    }

    fn mute_dwm_transition(&mut self, hwnd: HWND, now: Instant) {
        if set_dwm_transitions_disabled(hwnd, true) {
            self.dwm_muted_hwnds.insert(hwnd.0 as isize, now);
        }
    }

    fn unmute_expired_dwm_transitions(&mut self, now: Instant) {
        if self.dwm_muted_hwnds.is_empty() {
            return;
        }
        let mut to_restore = Vec::new();
        for (&raw, &started) in &self.dwm_muted_hwnds {
            let still_animating = self
                .genie_overlay
                .as_ref()
                .map(|o| o.is_animating_hwnd(raw))
                .unwrap_or(false);
            if !still_animating && now.saturating_duration_since(started) >= Duration::from_millis(80)
                || now.saturating_duration_since(started) >= Duration::from_millis(900)
            {
                to_restore.push(raw);
            }
        }
        for raw in to_restore {
            self.dwm_muted_hwnds.remove(&raw);
            set_dwm_transitions_disabled(HWND(raw as *mut c_void), false);
        }
    }

    fn minimize_window_with_genie(&mut self, hwnd: HWND, now: Instant) {
        let snap_opt = if self.genie_enabled && !self.hidden_for_fullscreen {
            self.snapshot_cache.get_or_capture(hwnd)
        } else {
            None
        };
        let target_rect = self.dock_slot_screen_rect_for_hwnd(hwnd);

        self.suppress_hook_until
            .insert(hwnd.0 as isize, now + Duration::from_millis(600));
        if snap_opt.is_some() {
            self.mute_dwm_transition(hwnd, now);
        }

        let did_minimize = unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
            IsIconic(hwnd).as_bool()
        };

        if did_minimize {
            if let Some(snap) = snap_opt {
                if let Some(overlay) = &mut self.genie_overlay {
                    if overlay
                        .start_animation(
                            &snap,
                            target_rect,
                            GenieDirection::Minimize,
                            false,
                            self.monitor.rc,
                        )
                        .is_ok()
                    {
                        self.sync_timer_cadence(true);
                    }
                }
            }
        }
    }

    fn restore_window_with_genie(&mut self, hwnd: HWND, now: Instant) {
        let hwnd_raw = hwnd.0 as isize;
        let cached_opt = if self.genie_enabled && !self.hidden_for_fullscreen {
            self.snapshot_cache.get(hwnd_raw).cloned()
        } else {
            None
        };

        if let (Some(mut snap), Some(dst_rect)) = (cached_opt, query_normal_window_rect(hwnd)) {
            let icon_rect = self.dock_slot_screen_rect_for_hwnd(hwnd);
            let started_ok = if let Some(overlay) = &mut self.genie_overlay {
                snap.screen_rect = dst_rect;
                overlay
                    .start_animation(
                        &snap,
                        icon_rect,
                        GenieDirection::Restore,
                        true,
                        self.monitor.rc,
                    )
                    .is_ok()
            } else {
                false
            };
            if started_ok {
                self.suppress_hook_until
                    .insert(hwnd_raw, now + Duration::from_millis(850));
                self.sync_timer_cadence(true);
                return;
            }
        }

        self.restore_hwnd_or_fallback(hwnd, now);
    }

    fn restore_hwnd_or_fallback(&mut self, hwnd: HWND, now: Instant) {
        self.mute_dwm_transition(hwnd, now);
        let restored = unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let fg_ok = SetForegroundWindow(hwnd).as_bool();
            !IsIconic(hwnd).as_bool() && fg_ok
        };
        if !restored && unsafe { IsIconic(hwnd).as_bool() } {
            let _ = self.apps.fallback_reopen_for_hwnd(hwnd);
        }
    }

    fn handle_external_minimize(&mut self, hwnd: HWND, now: Instant) {
        let hwnd_raw = hwnd.0 as isize;
        self.suppress_hook_until.retain(|_, until| *until > now);

        if !self.genie_enabled
            || self.hidden_for_fullscreen
            || hwnd.0.is_null()
            || self.is_own_process_window(hwnd)
        {
            return;
        }
        if self
            .suppress_hook_until
            .get(&hwnd_raw)
            .map(|&until| until > now)
            .unwrap_or(false)
        {
            return;
        }
        if self
            .genie_overlay
            .as_ref()
            .map(|o| o.is_animating_hwnd(hwnd_raw))
            .unwrap_or(false)
        {
            return;
        }

        let in_dock_apps = self
            .apps
            .items
            .iter()
            .any(|item| item.hwnds.contains(&hwnd));
        if !in_dock_apps && !is_animatable_external_window(hwnd) {
            return;
        }

        let snap_opt = self
            .snapshot_cache
            .get(hwnd_raw)
            .cloned()
            .or_else(|| capture_window_snapshot(hwnd));
        let Some(snap) = snap_opt else {
            return;
        };

        let target_rect = self.dock_slot_screen_rect_for_hwnd(hwnd);
        self.mute_dwm_transition(hwnd, now);
        let started_ok = if let Some(overlay) = &mut self.genie_overlay {
            overlay
                .start_animation(
                    &snap,
                    target_rect,
                    GenieDirection::Minimize,
                    false,
                    self.monitor.rc,
                )
                .is_ok()
        } else {
            false
        };
        if started_ok {
            self.sync_timer_cadence(true);
        }
    }

    fn finish_genie_animation(&mut self, done: CompletedGenieAnim, now: Instant) {
        let hwnd = HWND(done.hwnd_raw as *mut c_void);
        if done.deferred_restore {
            if unsafe { IsWindow(hwnd).as_bool() } {
                self.restore_hwnd_or_fallback(hwnd, now);
            }
        }
    }
}

impl Drop for DockWindow {
    fn drop(&mut self) {
        HOOK_DOCK_HWND.store(0, Ordering::Relaxed);
        if let Some(hook) = self.win_event_hook.take() {
            unsafe {
                let _ = UnhookWinEvent(hook);
            }
        }
        for raw in self.dwm_muted_hwnds.drain().map(|(k, _)| k) {
            set_dwm_transitions_disabled(HWND(raw as *mut c_void), false);
        }
    }
}

pub fn create_and_show_dock(notch_hwnd: HWND) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class_name = w!("MacStyleDockWindow");

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(dock_wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let initial_mon = query_primary_monitor(HWND::default());
        let initial_place = compute_dock_placement(initial_mon);

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("MacStyleDock"),
            WS_POPUP | WS_VISIBLE,
            initial_place.origin.x,
            initial_place.origin.y,
            initial_place.width,
            initial_place.height,
            None,
            None,
            instance,
            None,
        )?;

        DragAcceptFiles(hwnd, true);

        let now = Instant::now();
        let monitor = query_primary_monitor(hwnd);
        let placement = compute_dock_placement(monitor);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            placement.origin.x,
            placement.origin.y,
            placement.width,
            placement.height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );

        let taskbar = TaskbarGuard::new(true);
        let apps = DockApps::new(notch_hwnd, hwnd, now);
        let anim = DockAnimState::new(now);
        let layout = build_dock_layout(
            placement.width_dip,
            &apps.items,
            None,
            &anim,
            now,
            apps.recycle_bin_nonempty,
        );
        let volume = VolumeMonitor::new(now);
        let last_volume = volume.current_label();
        let brightness = BrightnessMonitor::new(now);
        let last_brightness = brightness.current_label();
        let (last_battery_pct, last_battery_charging, last_battery) = query_battery_info();

        let mut dock = Box::new(DockWindow {
            hwnd,
            taskbar,
            apps,
            anim,
            context: ContextDetector::new(hwnd, now),
            volume,
            brightness,
            renderer: DockRenderer::new()?,
            tray_popup: TrayPopup::new(hwnd, notch_hwnd).ok(),
            monitor,
            placement,
            layout,
            user_visible: true,
            hidden_for_fullscreen: false,
            currently_shown: true,
            dirty: true,
            last_render_at: now - Duration::from_secs(2),
            last_hover_dip: None,
            last_clock: query_local_clock_12h(),
            last_date: query_local_date_short(),
            last_battery,
            last_battery_pct,
            last_battery_charging,
            last_volume,
            last_brightness,
            last_tray_peek: false,
            drag: None,
            menu_target: None,
            menu_open: false,
            hover_grace_until: None,
            genie_enabled: true,
            genie_overlay: GenieOverlay::new(hwnd, monitor.rc).ok(),
            snapshot_cache: WindowSnapshotCache::new(),
            last_fg_raw: 0,
            fg_changed_at: now,
            last_fg_snap_at: now,
            fg_snap_taken: false,
            dwm_muted_hwnds: HashMap::new(),
            suppress_hook_until: HashMap::new(),
            win_event_hook: None,
            fast_timer_active: false,
        });

        HOOK_DOCK_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        let hook = SetWinEventHook(
            EVENT_SYSTEM_MINIMIZESTART,
            EVENT_SYSTEM_MINIMIZEEND,
            None,
            Some(minimize_win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if !hook.is_invalid() {
            dock.win_event_hook = Some(hook);
        }

        dock.tick();

        let ptr = Box::into_raw(dock);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        let _ = SetTimer(hwnd, FRAME_TIMER_ID, FRAME_INTERVAL_MS, None);

        Ok(hwnd)
    }
}

fn compute_dock_placement(mon: MonitorMetrics) -> DockPlacement {
    let scale = (mon.dpi as f32 / 96.0).max(1.0);
    let monitor_w = (mon.rc.right - mon.rc.left).max(1);
    let width_dip = ((monitor_w as f32 / scale) - 16.0).clamp(320.0, DOCK_MAX_WIDTH_DIP);
    let height_dip = DOCK_TOTAL_HEIGHT_DIP;
    let width = (width_dip * scale).round() as i32;
    let height = (height_dip * scale).round() as i32;
    let bottom_margin_px = (DOCK_BOTTOM_MARGIN_DIP * scale).round() as i32;

    let x = mon.rc.left + (monitor_w - width) / 2;
    let y = mon.rc.bottom - height - bottom_margin_px;

    DockPlacement {
        origin: POINT { x, y },
        width,
        height,
        dpi: mon.dpi,
        width_dip,
    }
}

unsafe extern "system" fn dock_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DockWindow;
    if ptr.is_null() {
        if msg == WM_ENDSESSION && wparam.0 != 0 {
            restore_taskbar();
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let dock = &mut *ptr;
    match msg {
        WM_TIMER if wparam.0 == FRAME_TIMER_ID => {
            dock.tick();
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
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            dock.handle_mouse_move(x, y);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            dock.handle_left_down(x, y);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            dock.handle_left_up(x, y);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            dock.drag = None;
            dock.anim.end_drag();
            dock.dirty = true;
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            dock.show_context_menu(x, y);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            dock.handle_mouse_wheel(delta);
            LRESULT(0)
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut std::ffi::c_void);
            if dock.apps.accept_drop(hdrop, Instant::now()) > 0 {
                dock.dirty = true;
                dock.tick();
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            dock.handle_command(wparam.0 & 0xFFFF);
            LRESULT(0)
        }
        WM_DOCK_TOGGLE_VISIBLE => {
            dock.user_visible = !dock.user_visible;
            dock.dirty = true;
            dock.sync_visibility();
            dock.tick();
            LRESULT(0)
        }
        WM_DOCK_TOGGLE_REPLACE => {
            dock.taskbar.replace_taskbar = !dock.taskbar.replace_taskbar;
            dock.taskbar.sync(dock.user_visible);
            LRESULT(0)
        }
        WM_DOCK_TOGGLE_AUTOHIDE => {
            dock.anim.auto_hide = !dock.anim.auto_hide;
            dock.dirty = true;
            dock.tick();
            LRESULT(0)
        }
        WM_DOCK_TOGGLE_GENIE => {
            dock.genie_enabled = !dock.genie_enabled;
            LRESULT(0)
        }
        WM_DOCK_EXT_MINIMIZE => {
            let target = HWND(wparam.0 as *mut c_void);
            dock.handle_external_minimize(target, Instant::now());
            LRESULT(0)
        }
        WM_DOCK_RESTORE_TASKBAR => {
            dock.taskbar.replace_taskbar = false;
            restore_taskbar();
            LRESULT(0)
        }
        CMD_TRAY_PEEK_REQUEST => {
            let _ = dock.taskbar.toggle_tray_peek(dock.user_visible);
            dock.dirty = true;
            dock.tick();
            LRESULT(0)
        }
        WM_DOCK_QUERY_STATE => LRESULT(dock.state_bitmask()),
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
            dock.recompute_placement();
            dock.tick();
            LRESULT(0)
        }
        WM_CLOSE => {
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
            restore_taskbar();
            let _ = KillTimer(hwnd, FRAME_TIMER_ID);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn minimize_win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if event != EVENT_SYSTEM_MINIMIZESTART
        || id_object != OBJID_WINDOW.0
        || id_child != CHILDID_SELF as i32
        || hwnd.0.is_null()
    {
        return;
    }
    let dock_raw = HOOK_DOCK_HWND.load(Ordering::Relaxed);
    if dock_raw != 0 {
        let dock_hwnd = HWND(dock_raw as *mut c_void);
        let _ = PostMessageW(dock_hwnd, WM_DOCK_EXT_MINIMIZE, WPARAM(hwnd.0 as usize), LPARAM(0));
    }
}

fn set_dwm_transitions_disabled(hwnd: HWND, disable: bool) -> bool {
    unsafe {
        if hwnd.0.is_null() || !IsWindow(hwnd).as_bool() {
            return false;
        }
        let val: u32 = if disable { 1 } else { 0 };
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &val as *const u32 as *const c_void,
            size_of::<u32>() as u32,
        )
        .is_ok()
    }
}

fn is_animatable_external_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return false;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        if (style & WS_CAPTION.0) == 0 {
            return false;
        }
        let mut class_buf = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut class_buf);
        if len > 0 {
            let name = String::from_utf16_lossy(&class_buf[..len as usize]);
            if matches!(
                name.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            ) {
                return false;
            }
        }
        true
    }
}
