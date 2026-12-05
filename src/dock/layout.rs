use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::dock::apps::{DockAppItem, DockIconPixels};

pub const DOCK_PILL_HEIGHT_DIP: f32 = 66.0;
pub const DOCK_TOP_HEADROOM_DIP: f32 = 38.0;
pub const DOCK_BOTTOM_MARGIN_DIP: f32 = 15.0;
pub const DOCK_TOTAL_HEIGHT_DIP: f32 = DOCK_PILL_HEIGHT_DIP + DOCK_TOP_HEADROOM_DIP;
pub const DOCK_MAX_WIDTH_DIP: f32 = 1280.0;

const BASE_ICON_DIP: f32 = 46.0;
const MAX_ICON_DIP: f32 = 64.0;
const ICON_GAP_DIP: f32 = 8.0;
const MAGNIFY_RADIUS_DIP: f32 = 104.0;
const BOUNCE_DURATION: Duration = Duration::from_millis(650);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockAction {
    StartMenu,
    TaskView,
    App(usize),
    Downloads,
    RecycleBin,
    HiddenTray,
    Wifi,
    Bluetooth,
    Volume,
    Brightness,
    Battery,
}

#[derive(Debug, Clone)]
pub struct DockSlot {
    pub key: Option<String>,
    pub rect: (f32, f32, f32, f32),
    pub label: String,
    pub action: DockAction,
    pub is_running: bool,
    pub is_active: bool,
    pub is_dragged: bool,
    pub app_icon: Option<DockIconPixels>,
    pub recycle_full: bool,
}

pub struct DockLayout {
    pub pill_rect: (f32, f32, f32, f32),
    pub control_capsule_rect: (f32, f32, f32, f32),
    pub apps_bounds: (f32, f32),
    pub slots: Vec<DockSlot>,
    pub separators_x: Vec<f32>,
    pub hovered_tooltip: Option<(f32, f32, String)>,
    pub status_clock_rect: (f32, f32, f32, f32),
    pub status_date_rect: (f32, f32, f32, f32),
    pub status_bat_icon_rect: (f32, f32, f32, f32),
    pub status_bat_rect: (f32, f32, f32, f32),
    pub status_vol_rect: (f32, f32, f32, f32),
    pub status_bright_rect: (f32, f32, f32, f32),
}

pub struct DockAnimState {
    bounces: HashMap<String, Instant>,
    visual_pos: HashMap<String, (f32, f32)>,
    active_drag: Option<(String, f32, f32)>,
    pub auto_hide: bool,
    pub reveal_t: f32,
    last_tick_at: Instant,
    last_dt: f32,
    sliding_active: bool,
}

impl DockAnimState {
    pub fn new(now: Instant) -> Self {
        Self {
            bounces: HashMap::new(),
            visual_pos: HashMap::new(),
            active_drag: None,
            auto_hide: true,
            reveal_t: 1.0,
            last_tick_at: now,
            last_dt: 1.0 / 60.0,
            sliding_active: false,
        }
    }

    pub fn has_bounces(&self) -> bool {
        !self.bounces.is_empty()
    }

    pub fn trigger_bounce(&mut self, key: &str, now: Instant) {
        self.bounces.insert(key.to_string(), now);
    }

    pub fn start_drag(&mut self, key: &str, pointer_x_dip: f32, grab_offset_x_dip: f32) {
        self.active_drag = Some((key.to_string(), pointer_x_dip, grab_offset_x_dip));
        self.sliding_active = true;
    }

    pub fn update_drag(&mut self, pointer_x_dip: f32) {
        if let Some((_, px, _)) = &mut self.active_drag {
            *px = pointer_x_dip;
            self.sliding_active = true;
        }
    }

    pub fn end_drag(&mut self) {
        if self.active_drag.take().is_some() {
            self.sliding_active = true;
        }
    }

    pub fn step(&mut self, now: Instant, should_reveal: bool) -> (bool, bool, bool) {
        let dt = now
            .saturating_duration_since(self.last_tick_at)
            .as_secs_f32()
            .clamp(0.001, 0.1);
        self.last_tick_at = now;
        self.last_dt = dt;

        self.bounces
            .retain(|_, started| now.saturating_duration_since(*started) < BOUNCE_DURATION);
        let bouncing = !self.bounces.is_empty();

        let target_reveal = if !self.auto_hide || should_reveal {
            1.0
        } else {
            0.0
        };
        let rate = 1.0 - (-18.0 * dt).exp();
        let next = self.reveal_t + (target_reveal - self.reveal_t) * rate;
        let snapped = if (target_reveal - next).abs() < 0.002 {
            target_reveal
        } else {
            next
        };
        let reveal_changed = (snapped - self.reveal_t).abs() > 0.0005;
        self.reveal_t = snapped;

        (bouncing, reveal_changed, self.sliding_active || self.active_drag.is_some())
    }

    /// Smoothly slides app icons toward their target slots and floats the actively dragged icon
    /// above neighbors (macOS Dock reorder feel). Returns true while any icon is still moving.
    pub fn apply_smooth_positions(&mut self, layout: &mut DockLayout) -> bool {
        let rate = 1.0 - (-20.0 * self.last_dt).exp();
        let (bounds_l, bounds_r) = layout.apps_bounds;
        let mut still_moving = false;
        let mut dragged_slot_idx: Option<usize> = None;

        for (idx, slot) in layout.slots.iter_mut().enumerate() {
            let Some(key) = slot.key.as_ref() else {
                continue;
            };
            let (tl, tt, tr, tb) = slot.rect;
            let w = tr - tl;
            let h = tb - tt;

            let is_dragged = self
                .active_drag
                .as_ref()
                .map(|(k, _, _)| k == key)
                .unwrap_or(false);

            let (goal_x, goal_y) = if let Some((_, pointer_x, grab_offset)) =
                self.active_drag.as_ref().filter(|(k, _, _)| k == key)
            {
                let max_l = (bounds_r - w + 4.0).max(bounds_l - 4.0);
                let gx = (pointer_x - grab_offset - w * 0.5).clamp(bounds_l - 4.0, max_l);
                let gy = tt - 6.0;
                (gx, gy)
            } else {
                (tl, tt)
            };

            let entry = self.visual_pos.entry(key.clone()).or_insert((goal_x, goal_y));
            if is_dragged {
                // Dragged icon tracks cursor immediately horizontally, lifts smoothly vertically.
                entry.0 = goal_x;
                entry.1 += (goal_y - entry.1) * rate;
                if (goal_y - entry.1).abs() > 0.15 {
                    still_moving = true;
                }
                slot.is_dragged = true;
                dragged_slot_idx = Some(idx);
            } else {
                let next_x = entry.0 + (goal_x - entry.0) * rate;
                let next_y = entry.1 + (goal_y - entry.1) * rate;
                if (goal_x - next_x).abs() > 0.12 || (goal_y - next_y).abs() > 0.12 {
                    entry.0 = next_x;
                    entry.1 = next_y;
                    still_moving = true;
                } else {
                    entry.0 = goal_x;
                    entry.1 = goal_y;
                }
            }

            slot.rect = (entry.0, entry.1, entry.0 + w, entry.1 + h);
        }

        // Remove stale visual positions for closed/unpinned apps.
        self.visual_pos.retain(|k, _| {
            layout
                .slots
                .iter()
                .any(|s| s.key.as_deref() == Some(k.as_str()))
        });

        if let Some(drag_idx) = dragged_slot_idx {
            let dragged = layout.slots.remove(drag_idx);
            layout.slots.push(dragged);
            layout.hovered_tooltip = None;
        }

        self.sliding_active = still_moving || self.active_drag.is_some();
        self.sliding_active
    }

    pub fn bounce_offset_dip(&self, key: &str, now: Instant) -> f32 {
        let Some(started) = self.bounces.get(key) else {
            return 0.0;
        };
        let t = (now.saturating_duration_since(*started).as_secs_f32()
            / BOUNCE_DURATION.as_secs_f32())
        .clamp(0.0, 1.0);
        // Single clean upward hop.
        (t * std::f32::consts::PI).sin() * 14.0
    }
}

pub fn build_dock_layout(
    window_w_dip: f32,
    apps: &[DockAppItem],
    hover_dip: Option<(f32, f32)>,
    anim: &DockAnimState,
    now: Instant,
    recycle_full: bool,
) -> DockLayout {
    let pill_top = DOCK_TOP_HEADROOM_DIP;
    let pill_bottom = DOCK_TOTAL_HEIGHT_DIP;
    let base_center_y = pill_top + DOCK_PILL_HEIGHT_DIP * 0.5 - 1.5;

    // First pass: determine magnified size for each app slot using horizontal distance.
    let mut app_sizes: Vec<f32> = Vec::with_capacity(apps.len());
    let estimated_apps_w: f32 = (apps.len() as f32) * (BASE_ICON_DIP + ICON_GAP_DIP);
    let left_utility_w = BASE_ICON_DIP + ICON_GAP_DIP + BASE_ICON_DIP + 10.0 + 10.0; // Start + Task View + sep (120)
    let right_folders_w = 10.0 + 10.0 + BASE_ICON_DIP + ICON_GAP_DIP + BASE_ICON_DIP + 10.0 + 10.0; // sep + Downloads + Bin + sep (140)
    let capsule_w = 10.0 + 24.0 + 24.0 + 24.0 + 36.0 + 36.0 + 4.0 + 56.0 + 10.0; // 224
    let clock_w = 66.0;
    let status_w = capsule_w + 8.0 + clock_w; // Capsule + gap + Clock/Date (298)
    let right_margin_w = 16.0; // Clean right margin inside 15-20% rounded corner
    let estimated_total =
        (14.0 + left_utility_w + estimated_apps_w + right_folders_w + status_w + right_margin_w)
            .min(window_w_dip - 16.0);
    let est_start_x = (window_w_dip - estimated_total) * 0.5 + 14.0 + left_utility_w;

    let hover_active_y = hover_dip
        .map(|(_, hy)| hy >= pill_top - 10.0 && hy <= pill_bottom + 4.0)
        .unwrap_or(false);

    let mut est_cursor_x = est_start_x;
    for _ in apps {
        let cx = est_cursor_x + BASE_ICON_DIP * 0.5;
        let size = if hover_active_y {
            if let Some((hx, _)) = hover_dip {
                let dist = (hx - cx).abs();
                if dist < MAGNIFY_RADIUS_DIP {
                    let norm = dist / MAGNIFY_RADIUS_DIP;
                    let factor = ((norm * std::f32::consts::PI).cos() + 1.0) * 0.5;
                    BASE_ICON_DIP + (MAX_ICON_DIP - BASE_ICON_DIP) * factor
                } else {
                    BASE_ICON_DIP
                }
            } else {
                BASE_ICON_DIP
            }
        } else {
            BASE_ICON_DIP
        };
        app_sizes.push(size);
        est_cursor_x += BASE_ICON_DIP + ICON_GAP_DIP;
    }

    let apps_total_w: f32 = if app_sizes.is_empty() {
        0.0
    } else {
        app_sizes.iter().sum::<f32>() + ICON_GAP_DIP * (app_sizes.len() as f32 - 1.0)
    };

    let content_w =
        14.0 + left_utility_w + apps_total_w + right_folders_w + status_w + right_margin_w;
    let pill_w = content_w.min(window_w_dip - 8.0);
    let pill_left = ((window_w_dip - pill_w) * 0.5).max(4.0);
    let pill_right = pill_left + pill_w;

    let mut slots = Vec::with_capacity(apps.len() + 12);
    let mut separators_x = Vec::with_capacity(2);
    let mut x = pill_left + 14.0;

    // 1. Start & Task View squircle buttons.
    let half_icon = BASE_ICON_DIP * 0.5;
    slots.push(DockSlot {
        key: None,
        rect: (
            x,
            base_center_y - half_icon,
            x + BASE_ICON_DIP,
            base_center_y + half_icon,
        ),
        label: "Start".into(),
        action: DockAction::StartMenu,
        is_running: false,
        is_active: false,
        is_dragged: false,
        app_icon: None,
        recycle_full: false,
    });
    x += BASE_ICON_DIP + ICON_GAP_DIP;

    slots.push(DockSlot {
        key: None,
        rect: (
            x,
            base_center_y - half_icon,
            x + BASE_ICON_DIP,
            base_center_y + half_icon,
        ),
        label: "Task View".into(),
        action: DockAction::TaskView,
        is_running: false,
        is_active: false,
        is_dragged: false,
        app_icon: None,
        recycle_full: false,
    });
    x += BASE_ICON_DIP + 10.0;
    separators_x.push(x);
    x += 10.0;

    let apps_start_x = x;

    // 2. Pinned & running apps.
    for (idx, item) in apps.iter().enumerate() {
        let size = app_sizes[idx];
        let bounce = anim.bounce_offset_dip(&item.key, now);
        // Magnify upwards from the dock baseline like macOS.
        let bottom = base_center_y + BASE_ICON_DIP * 0.5 - bounce;
        let top = bottom - size;
        slots.push(DockSlot {
            key: Some(item.key.clone()),
            rect: (x, top, x + size, bottom),
            label: item.label.clone(),
            action: DockAction::App(idx),
            is_running: !item.hwnds.is_empty(),
            is_active: item.active,
            is_dragged: false,
            app_icon: item.icon.clone(),
            recycle_full: false,
        });
        x += size + ICON_GAP_DIP;
    }

    if !apps.is_empty() {
        x -= ICON_GAP_DIP;
    }
    let apps_end_x = x.max(apps_start_x + BASE_ICON_DIP);
    x += 10.0;
    separators_x.push(x);
    x += 10.0;

    // 3. Downloads & Recycle Bin squircle folders.
    slots.push(DockSlot {
        key: None,
        rect: (
            x,
            base_center_y - half_icon,
            x + BASE_ICON_DIP,
            base_center_y + half_icon,
        ),
        label: "Downloads".into(),
        action: DockAction::Downloads,
        is_running: false,
        is_active: false,
        is_dragged: false,
        app_icon: None,
        recycle_full: false,
    });
    x += BASE_ICON_DIP + ICON_GAP_DIP;

    slots.push(DockSlot {
        key: None,
        rect: (
            x,
            base_center_y - half_icon,
            x + BASE_ICON_DIP,
            base_center_y + half_icon,
        ),
        label: if recycle_full {
            "Recycle Bin (Full)".into()
        } else {
            "Recycle Bin".into()
        },
        action: DockAction::RecycleBin,
        is_running: false,
        is_active: false,
        is_dragged: false,
        app_icon: None,
        recycle_full,
    });
    x += BASE_ICON_DIP + 10.0;
    separators_x.push(x);
    x += 10.0;

    // 4. Inner Control Capsule: [ ^  Wi-Fi  BT  Vol  Bright  Battery 100% ]
    let capsule_h = 40.0;
    let capsule_top = pill_top + (DOCK_PILL_HEIGHT_DIP - capsule_h) * 0.5;
    let capsule_bottom = capsule_top + capsule_h;
    let capsule_left = x;
    x += 10.0;

    slots.push(DockSlot {
        key: None,
        rect: (x, capsule_top + 4.0, x + 24.0, capsule_bottom - 4.0),
        label: "Show Hidden Icons".into(),
        action: DockAction::HiddenTray,
        is_running: false,
        is_active: false,
        is_dragged: false,
        app_icon: None,
        recycle_full: false,
    });
    x += 24.0;

    slots.push(DockSlot {
        key: None,
        rect: (x, capsule_top + 4.0, x + 24.0, capsule_bottom - 4.0),
        label: "Wi-Fi".into(),
        action: DockAction::Wifi,
        is_running: false,
        is_active: false,
        is_dragged: false,
        app_icon: None,
        recycle_full: false,
    });
    x += 24.0;

    slots.push(DockSlot {
        key: None,
        rect: (x, capsule_top + 4.0, x + 24.0, capsule_bottom - 4.0),
        label: "Bluetooth".into(),
        action: DockAction::Bluetooth,
        is_running: false,
        is_active: false,
        is_dragged: false,
        app_icon: None,
        recycle_full: false,
    });
    x += 24.0;

    let vol_slot_rect = (x, capsule_top + 1.0, x + 36.0, capsule_bottom - 1.0);
    let status_vol_rect = (x, capsule_top + 20.0, x + 36.0, capsule_bottom - 2.0);
    slots.push(DockSlot {
        key: None,
        rect: vol_slot_rect,
        label: "Volume (Scroll to adjust)".into(),
        action: DockAction::Volume,
        is_running: false,
        is_active: false,
        is_dragged: false,
        app_icon: None,
        recycle_full: false,
    });
    x += 36.0;

    let bright_slot_rect = (x, capsule_top + 1.0, x + 36.0, capsule_bottom - 1.0);
    let status_bright_rect = (x, capsule_top + 20.0, x + 36.0, capsule_bottom - 2.0);
    slots.push(DockSlot {
        key: None,
        rect: bright_slot_rect,
        label: "Brightness (Scroll to adjust)".into(),
        action: DockAction::Brightness,
        is_running: false,
        is_active: false,
        is_dragged: false,
        app_icon: None,
        recycle_full: false,
    });
    x += 36.0 + 4.0;

    let status_bat_icon_rect = (x + 2.0, capsule_top + 14.0, x + 20.0, capsule_top + 26.0);
    let status_bat_rect = (x + 22.0, capsule_top + 5.0, x + 56.0, capsule_bottom - 5.0);
    slots.push(DockSlot {
        key: None,
        rect: (x, capsule_top + 2.0, x + 56.0, capsule_bottom - 2.0),
        label: "Battery".into(),
        action: DockAction::Battery,
        is_running: false,
        is_active: false,
        is_dragged: false,
        app_icon: None,
        recycle_full: false,
    });
    x += 56.0 + 10.0;
    let control_capsule_rect = (capsule_left, capsule_top, x, capsule_bottom);
    x += 8.0;

    // 5. Clock & Date (vertically centered inside taller Dock).
    let pill_center_y = pill_top + DOCK_PILL_HEIGHT_DIP * 0.5;
    let status_clock_rect = (x, pill_center_y - 17.0, x + clock_w, pill_center_y + 1.0);
    let status_date_rect = (x, pill_center_y + 1.0, x + clock_w, pill_center_y + 18.0);

    // Tooltip for hovered slot.
    let hovered_tooltip = hover_dip.and_then(|(hx, hy)| {
        slots.iter().find_map(|s| {
            let (l, t, r, b) = s.rect;
            if hx >= l && hx <= r && hy >= t && hy <= b {
                Some(((l + r) * 0.5, (t - 10.0).max(12.0), s.label.clone()))
            } else {
                None
            }
        })
    });

    DockLayout {
        pill_rect: (pill_left, pill_top, pill_right, pill_bottom),
        control_capsule_rect,
        apps_bounds: (apps_start_x, apps_end_x),
        slots,
        separators_x,
        hovered_tooltip,
        status_clock_rect,
        status_date_rect,
        status_bat_icon_rect,
        status_bat_rect,
        status_vol_rect,
        status_bright_rect,
    }
}

pub fn should_reveal_dock(auto_hide: bool, has_visible_app: bool, hover_or_held: bool) -> bool {
    !auto_hide || !has_visible_app || hover_or_held
}

pub fn hit_test_dock(layout: &DockLayout, x_dip: f32, y_dip: f32) -> Option<DockAction> {
    layout.slots.iter().find_map(|s| {
        let (l, t, r, b) = s.rect;
        if x_dip >= l && x_dip <= r && y_dip >= t && y_dip <= b {
            Some(s.action)
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnifies_hovered_app_icon_and_hit_tests() {
        let now = Instant::now();
        let anim = DockAnimState::new(now);
        let apps = vec![
            DockAppItem {
                key: "a".into(),
                label: "App A".into(),
                exe_path: None,
                shell_target: None,
                pinned: true,
                hwnds: vec![],
                active: false,
                icon: None,
            },
            DockAppItem {
                key: "b".into(),
                label: "App B".into(),
                exe_path: None,
                shell_target: None,
                pinned: true,
                hwnds: vec![],
                active: false,
                icon: None,
            },
        ];

        let base_layout = build_dock_layout(1000.0, &apps, None, &anim, now, false);
        let app_a = base_layout
            .slots
            .iter()
            .find(|s| s.action == DockAction::App(0))
            .unwrap();
        let center_x = (app_a.rect.0 + app_a.rect.2) * 0.5;
        let center_y = (app_a.rect.1 + app_a.rect.3) * 0.5;

        let hovered_layout =
            build_dock_layout(1000.0, &apps, Some((center_x, center_y)), &anim, now, false);
        let app_a_hover = hovered_layout
            .slots
            .iter()
            .find(|s| s.action == DockAction::App(0))
            .unwrap();

        assert!((app_a_hover.rect.2 - app_a_hover.rect.0) > BASE_ICON_DIP);
        assert_eq!(
            hit_test_dock(&hovered_layout, center_x, center_y),
            Some(DockAction::App(0))
        );
    }

    #[test]
    fn smoothly_slides_reordered_icons_and_lifts_dragged_icon() {
        let now = Instant::now();
        let mut anim = DockAnimState::new(now);
        let mk = |key: &str| DockAppItem {
            key: key.into(),
            label: key.into(),
            exe_path: None,
            shell_target: None,
            pinned: true,
            hwnds: vec![],
            active: false,
            icon: None,
        };
        let apps = vec![mk("a"), mk("b")];
        let mut layout1 = build_dock_layout(1000.0, &apps, None, &anim, now, false);
        let a_start_x = layout1
            .slots
            .iter()
            .find(|s| s.key.as_deref() == Some("a"))
            .unwrap()
            .rect
            .0;
        let b_start_x = layout1
            .slots
            .iter()
            .find(|s| s.key.as_deref() == Some("b"))
            .unwrap()
            .rect
            .0;
        anim.apply_smooth_positions(&mut layout1);

        // Swap "a" and "b" while dragging "a".
        anim.start_drag("a", b_start_x + 18.0, 0.0);
        let _ = anim.step(now + Duration::from_millis(16), false);
        let reordered = vec![mk("b"), mk("a")];
        let mut layout2 = build_dock_layout(1000.0, &reordered, None, &anim, now, false);
        let animating = anim.apply_smooth_positions(&mut layout2);
        assert!(animating);

        let b_mid_x = layout2
            .slots
            .iter()
            .find(|s| s.key.as_deref() == Some("b"))
            .unwrap()
            .rect
            .0;
        // "b" should interpolate smoothly between old right position and new left target.
        assert!(b_mid_x < b_start_x && b_mid_x > a_start_x);
        // Dragged "a" is moved to top draw order.
        let last_slot = layout2.slots.last().unwrap();
        assert_eq!(last_slot.key.as_deref(), Some("a"));
        assert!(last_slot.is_dragged);
    }

    #[test]
    fn clock_and_date_stay_inside_pill_without_search_slot() {
        let now = Instant::now();
        let anim = DockAnimState::new(now);
        let mk = |key: &str| DockAppItem {
            key: key.into(),
            label: key.into(),
            exe_path: None,
            shell_target: None,
            pinned: true,
            hwnds: vec![],
            active: false,
            icon: None,
        };
        let apps = vec![mk("explorer"), mk("chrome"), mk("code")];
        let layout = build_dock_layout(1240.0, &apps, None, &anim, now, false);

        assert!(
            layout.control_capsule_rect.2 < layout.status_clock_rect.0,
            "capsule should not overlap clock"
        );
        assert!(
            layout.status_clock_rect.2 + 16.0 <= layout.pill_rect.2,
            "clock rect right ({}) overflows pill right ({})",
            layout.status_clock_rect.2,
            layout.pill_rect.2
        );
        assert!(
            layout.status_date_rect.2 + 16.0 <= layout.pill_rect.2,
            "date rect right ({}) overflows pill right ({})",
            layout.status_date_rect.2,
            layout.pill_rect.2
        );
    }

    #[test]
    fn smart_reveal_shows_on_desktop_home_and_hides_over_apps_unless_hovered() {
        assert!(should_reveal_dock(true, false, false));
        assert!(!should_reveal_dock(true, true, false));
        assert!(should_reveal_dock(true, true, true));
        assert!(should_reveal_dock(false, true, false));
    }
}
