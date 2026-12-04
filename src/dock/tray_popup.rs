use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::time::{Duration, Instant};

use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN,
    D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1Factory, ID2D1LinearGradientBrush,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_LINE_JOIN_ROUND, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetDC, ReleaseDC, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, GetWindowLongPtrW, LoadCursorW, PostMessageW, RegisterClassExW, SetCursor,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, TrackPopupMenu,
    UpdateLayeredWindow, GWLP_USERDATA, HTCLIENT, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE,
    SW_SHOWNOACTIVATE, TPM_BOTTOMALIGN, TPM_LEFTALIGN, ULW_ALPHA, WM_COMMAND, WM_DESTROY,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCCREATE, WM_NULL, WM_SETCURSOR, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::dock::apps::{
    self as dock_apps, activate_hidden_tray_app, DockIconPixels, HiddenTrayApp,
};
use crate::dock::renderer::DibSurface;
use crate::dock::window::{
    WM_DOCK_RESTORE_TASKBAR, WM_DOCK_TOGGLE_AUTOHIDE, CMD_TRAY_PEEK_REQUEST,
};
use crate::system::autostart;
use crate::system::tray::{CMD_QUIT, CMD_TOGGLE_NOTCH};

const COLS: usize = 4;
const CELL_DIP: f32 = 42.0;
const ICON_DIP: f32 = 22.0;
const PAD_X_DIP: f32 = 12.0;
const PAD_TOP_DIP: f32 = 12.0;
const FOOTER_H_DIP: f32 = 38.0;

const CMD_POP_TRAY_SETTINGS: usize = 3001;
const CMD_POP_NOTIFICATIONS: usize = 3002;
const CMD_POP_TASK_MGR: usize = 3003;
const CMD_POP_TOGGLE_NOTCH: usize = 3004;
const CMD_POP_AUTOHIDE: usize = 3005;
const CMD_POP_AUTOSTART: usize = 3006;
const CMD_POP_PEEK_OS_TRAY: usize = 3007;
const CMD_POP_RESTORE_TASKBAR: usize = 3008;
const CMD_POP_QUIT: usize = 3009;

struct PopupState {
    hwnd: HWND,
    dock_hwnd: HWND,
    notch_hwnd: HWND,
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    rt: ID2D1DCRenderTarget,
    round_stroke: ID2D1StrokeStyle,
    rim_brush: ID2D1SolidColorBrush,
    hover_brush: ID2D1SolidColorBrush,
    divider_brush: ID2D1SolidColorBrush,
    white_brush: ID2D1SolidColorBrush,
    muted_brush: ID2D1SolidColorBrush,
    gear_bg_brush: ID2D1SolidColorBrush,
    surface: Option<DibSurface>,
    icon_bitmaps: HashMap<u64, ID2D1Bitmap>,
    apps: Vec<HiddenTrayApp>,
    visible: bool,
    opened_at: Instant,
    was_btn_down: bool,
    origin: POINT,
    width_px: i32,
    height_px: i32,
    dpi: u32,
    hovered_idx: Option<usize>,
    hovered_gear: bool,
    dock_autohide: bool,
    taskbar_hidden: bool,
    menu_open: bool,
}

pub struct TrayPopup {
    hwnd: HWND,
}

impl TrayPopup {
    pub fn new(dock_hwnd: HWND, notch_hwnd: HWND) -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class_name = w!("MacStyleHiddenTrayPopup");

            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(popup_wnd_proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name,
                w!("MacStyleHiddenTray"),
                WS_POPUP,
                0,
                0,
                200,
                160,
                None,
                None,
                instance,
                None,
            )?;

            let factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let round_stroke = factory.CreateStrokeStyle(&stroke_props, None)?;

            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = factory.CreateDCRenderTarget(&props)?;

            let make_brush = |r: f32, g: f32, b: f32, a: f32| {
                rt.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None)
            };
            let rim_brush = make_brush(1.0, 1.0, 1.0, 0.22)?;
            let hover_brush = make_brush(1.0, 1.0, 1.0, 0.14)?;
            let divider_brush = make_brush(1.0, 1.0, 1.0, 0.12)?;
            let white_brush = make_brush(0.96, 0.96, 0.96, 1.0)?;
            let muted_brush = make_brush(0.72, 0.72, 0.75, 1.0)?;
            let gear_bg_brush = make_brush(1.0, 1.0, 1.0, 0.08)?;

            let state = Box::new(PopupState {
                hwnd,
                dock_hwnd,
                notch_hwnd,
                factory,
                dwrite,
                rt,
                round_stroke,
                rim_brush,
                hover_brush,
                divider_brush,
                white_brush,
                muted_brush,
                gear_bg_brush,
                surface: None,
                icon_bitmaps: HashMap::new(),
                apps: Vec::new(),
                visible: false,
                opened_at: Instant::now(),
                was_btn_down: false,
                origin: POINT::default(),
                width_px: 200,
                height_px: 160,
                dpi: 96,
                hovered_idx: None,
                hovered_gear: false,
                dock_autohide: false,
                taskbar_hidden: false,
                menu_open: false,
            });

            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
            Ok(Self { hwnd })
        }
    }

    pub fn is_visible(&self) -> bool {
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *const PopupState;
            !ptr.is_null() && (*ptr).visible
        }
    }

    pub fn hide(&self) {
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut PopupState;
            if !ptr.is_null() {
                (*ptr).hide();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &self,
        anchor_cx_px: i32,
        anchor_bottom_y_px: i32,
        dpi: u32,
        screen_rc: RECT,
        apps: Vec<HiddenTrayApp>,
        dock_autohide: bool,
        taskbar_hidden: bool,
    ) {
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut PopupState;
            if ptr.is_null() {
                return;
            }
            let st = &mut *ptr;
            st.apps = apps;
            let active_ids: Vec<u64> = st
                .apps
                .iter()
                .filter_map(|a| a.icon.as_ref().map(|i| i.id))
                .collect();
            st.icon_bitmaps.retain(|id, _| active_ids.contains(id));
            st.dpi = dpi;
            st.dock_autohide = dock_autohide;
            st.taskbar_hidden = taskbar_hidden;
            st.hovered_idx = None;
            st.hovered_gear = false;
            st.opened_at = Instant::now();
            st.was_btn_down = false;

            let rows = ((st.apps.len().max(1) + COLS - 1) / COLS).clamp(1, 4);
            let scale = (dpi as f32 / 96.0).max(1.0);
            let w_dip = PAD_X_DIP * 2.0 + (COLS as f32) * CELL_DIP;
            let h_dip = PAD_TOP_DIP + (rows as f32) * CELL_DIP + 8.0 + FOOTER_H_DIP;
            st.width_px = (w_dip * scale).round() as i32;
            st.height_px = (h_dip * scale).round() as i32;

            let x = (anchor_cx_px - st.width_px / 2)
                .max(screen_rc.left + 8)
                .min(screen_rc.right - st.width_px - 8);
            let y = (anchor_bottom_y_px - st.height_px).max(screen_rc.top + 8);
            st.origin = POINT { x, y };
            st.visible = true;

            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                x,
                y,
                st.width_px,
                st.height_px,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = st.render();
        }
    }

    pub fn refresh_apps(&self, apps: Vec<HiddenTrayApp>) {
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut PopupState;
            if ptr.is_null() {
                return;
            }
            let st = &mut *ptr;
            if !st.visible {
                return;
            }
            st.apps = apps;
            let active_ids: Vec<u64> = st
                .apps
                .iter()
                .filter_map(|a| a.icon.as_ref().map(|i| i.id))
                .collect();
            st.icon_bitmaps.retain(|id, _| active_ids.contains(id));

            let rows = ((st.apps.len().max(1) + COLS - 1) / COLS).clamp(1, 4);
            let scale = (st.dpi as f32 / 96.0).max(1.0);
            let w_dip = PAD_X_DIP * 2.0 + (COLS as f32) * CELL_DIP;
            let h_dip = PAD_TOP_DIP + (rows as f32) * CELL_DIP + 8.0 + FOOTER_H_DIP;
            st.width_px = (w_dip * scale).round() as i32;
            st.height_px = (h_dip * scale).round() as i32;
            let _ = st.render();
        }
    }

    pub fn poll_outside_click(&self, toggle_btn_screen: RECT) -> bool {
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut PopupState;
            if ptr.is_null() {
                return false;
            }
            let st = &mut *ptr;
            if !st.visible || st.menu_open {
                return false;
            }
            if Instant::now().saturating_duration_since(st.opened_at) < Duration::from_millis(200) {
                return false;
            }

            let left_down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
            let right_down = (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0;
            let down = left_down || right_down;
            let edge_pressed = down && !st.was_btn_down;
            st.was_btn_down = down;

            if edge_pressed {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    let in_popup = pt.x >= st.origin.x
                        && pt.x <= st.origin.x + st.width_px
                        && pt.y >= st.origin.y
                        && pt.y <= st.origin.y + st.height_px;
                    let in_toggle = pt.x >= toggle_btn_screen.left
                        && pt.x <= toggle_btn_screen.right
                        && pt.y >= toggle_btn_screen.top
                        && pt.y <= toggle_btn_screen.bottom;
                    if !in_popup && !in_toggle {
                        st.hide();
                        return true;
                    }
                }
            }
            false
        }
    }
}

impl Drop for TrayPopup {
    fn drop(&mut self) {
        unsafe {
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

impl PopupState {
    fn hide(&mut self) {
        self.visible = false;
        self.hovered_idx = None;
        self.hovered_gear = false;
        self.icon_bitmaps.clear();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn grid_w_dip(&self) -> f32 {
        PAD_X_DIP * 2.0 + (COLS as f32) * CELL_DIP
    }

    fn grid_h_dip(&self) -> f32 {
        let rows = ((self.apps.len().max(1) + COLS - 1) / COLS).clamp(1, 4);
        PAD_TOP_DIP + (rows as f32) * CELL_DIP + 8.0 + FOOTER_H_DIP
    }

    fn cell_rect_dip(&self, idx: usize) -> (f32, f32, f32, f32) {
        let col = idx % COLS;
        let row = idx / COLS;
        let l = PAD_X_DIP + (col as f32) * CELL_DIP;
        let t = PAD_TOP_DIP + (row as f32) * CELL_DIP;
        (l, t, l + CELL_DIP, t + CELL_DIP)
    }

    fn gear_rect_dip(&self) -> (f32, f32, f32, f32) {
        let w = self.grid_w_dip();
        let h = self.grid_h_dip();
        let size = 26.0;
        let r = w - PAD_X_DIP;
        let cy = h - FOOTER_H_DIP * 0.5;
        (r - size, cy - size * 0.5, r, cy + size * 0.5)
    }

    fn hit_test(&self, x_px: i32, y_px: i32) -> (Option<usize>, bool) {
        let scale = (self.dpi as f32 / 96.0).max(1.0);
        let x = x_px as f32 / scale;
        let y = y_px as f32 / scale;

        let (gl, gt, gr, gb) = self.gear_rect_dip();
        if x >= gl && x <= gr && y >= gt && y <= gb {
            return (None, true);
        }

        for idx in 0..self.apps.len() {
            let (l, t, r, b) = self.cell_rect_dip(idx);
            if x >= l && x <= r && y >= t && y <= b {
                return (Some(idx), false);
            }
        }
        (None, false)
    }

    unsafe fn ensure_icon_bitmap(&mut self, icon: &DockIconPixels) {
        if self.icon_bitmaps.contains_key(&icon.id) {
            return;
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        if let Ok(bmp) = self.rt.CreateBitmap(
            D2D_SIZE_U {
                width: icon.width,
                height: icon.height,
            },
            Some(icon.bgra_premultiplied.as_ptr() as *const c_void),
            icon.width * 4,
            &props,
        ) {
            self.icon_bitmaps.insert(icon.id, bmp);
        }
    }

    unsafe fn create_glass_brush(&self, w_px: f32, h_px: f32) -> Result<ID2D1LinearGradientBrush> {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: D2D1_COLOR_F {
                    r: 0.16,
                    g: 0.16,
                    b: 0.18,
                    a: 0.80,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 0.45,
                color: D2D1_COLOR_F {
                    r: 0.09,
                    g: 0.09,
                    b: 0.11,
                    a: 0.84,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: D2D1_COLOR_F {
                    r: 0.05,
                    g: 0.05,
                    b: 0.07,
                    a: 0.90,
                },
            },
        ];
        let coll = self.rt.CreateGradientStopCollection(
            &stops,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        )?;
        self.rt.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: D2D_POINT_2F { x: 0.0, y: 0.0 },
                endPoint: D2D_POINT_2F { x: w_px * 0.25, y: h_px },
            },
            None,
            &coll,
        )
    }

    fn render(&mut self) -> Result<()> {
        if !self.visible {
            return Ok(());
        }
        let need_new = match &self.surface {
            Some(s) => s.width != self.width_px || s.height != self.height_px,
            None => true,
        };
        if need_new {
            self.surface = Some(DibSurface::new(self.width_px, self.height_px)?);
        }
        let mem_dc = self.surface.as_ref().expect("surface initialized").mem_dc;
        let scale = (self.dpi as f32 / 96.0).max(1.0);

        unsafe {
            let icons: Vec<DockIconPixels> = self
                .apps
                .iter()
                .filter_map(|a| a.icon.clone())
                .collect();
            for ic in &icons {
                self.ensure_icon_bitmap(ic);
            }

            let bind = RECT {
                left: 0,
                top: 0,
                right: self.width_px,
                bottom: self.height_px,
            };
            self.rt.BindDC(mem_dc, &bind)?;
            self.rt.BeginDraw();
            self.rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            let w_px = self.width_px as f32;
            let h_px = self.height_px as f32;
            let glass = self.create_glass_brush(w_px, h_px)?;

            let card = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 1.0,
                    top: 1.0,
                    right: w_px - 1.0,
                    bottom: h_px - 1.0,
                },
                radiusX: 14.0 * scale,
                radiusY: 14.0 * scale,
            };
            self.rt.FillRoundedRectangle(&card, &glass);
            self.rt
                .DrawRoundedRectangle(&card, &self.rim_brush, 1.0 * scale, None);

            // Grid cells.
            for (idx, app) in self.apps.iter().enumerate() {
                let (l, t, r, b) = self.cell_rect_dip(idx);
                if self.hovered_idx == Some(idx) {
                    let hrect = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: (l + 2.0) * scale,
                            top: (t + 2.0) * scale,
                            right: (r - 2.0) * scale,
                            bottom: (b - 2.0) * scale,
                        },
                        radiusX: 8.0 * scale,
                        radiusY: 8.0 * scale,
                    };
                    self.rt.FillRoundedRectangle(&hrect, &self.hover_brush);
                }

                let pad = (CELL_DIP - ICON_DIP) * 0.5;
                let dest = D2D_RECT_F {
                    left: (l + pad) * scale,
                    top: (t + pad) * scale,
                    right: (r - pad) * scale,
                    bottom: (b - pad) * scale,
                };
                if let Some(bmp) = app.icon.as_ref().and_then(|ic| self.icon_bitmaps.get(&ic.id)) {
                    self.rt.DrawBitmap(
                        bmp,
                        Some(&dest),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                } else {
                    let fallback = D2D1_ROUNDED_RECT {
                        rect: dest,
                        radiusX: 6.0 * scale,
                        radiusY: 6.0 * scale,
                    };
                    self.rt.FillRoundedRectangle(&fallback, &self.gear_bg_brush);
                }
            }

            // Divider above footer.
            let footer_y = (self.grid_h_dip() - FOOTER_H_DIP) * scale;
            let sep = D2D_RECT_F {
                left: PAD_X_DIP * scale,
                top: footer_y,
                right: (self.grid_w_dip() - PAD_X_DIP) * scale,
                bottom: footer_y + 1.0 * scale,
            };
            self.rt.FillRectangle(&sep, &self.divider_brush);

            // Footer label ("--- Hidden Icons" or hovered app name).
            let label = match self.hovered_idx.and_then(|i| self.apps.get(i)) {
                Some(app) => app.label.as_str(),
                None => "---  Hidden Icons",
            };
            let fmt = self.dwrite.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                11.0 * scale,
                w!("en-US"),
            )?;
            let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);

            let wide: Vec<u16> = label.encode_utf16().collect();
            let text_rect = D2D_RECT_F {
                left: PAD_X_DIP * scale,
                top: footer_y,
                right: (self.gear_rect_dip().0 - 6.0) * scale,
                bottom: h_px - 2.0,
            };
            self.rt.DrawText(
                &wide,
                &fmt,
                &text_rect,
                &self.white_brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            // Gear button on bottom right.
            let (gl, gt, gr, gb) = self.gear_rect_dip();
            let gcx = (gl + gr) * 0.5 * scale;
            let gcy = (gt + gb) * 0.5 * scale;
            let bg = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: gcx, y: gcy },
                radiusX: 13.0 * scale,
                radiusY: 13.0 * scale,
            };
            self.rt.FillEllipse(
                &bg,
                if self.hovered_gear {
                    &self.hover_brush
                } else {
                    &self.gear_bg_brush
                },
            );
            self.draw_gear_glyph(gcx, gcy, scale)?;

            self.rt.EndDraw(None, None)?;

            let hdc_screen = GetDC(None);
            let pt_src = POINT { x: 0, y: 0 };
            let wnd_size = SIZE {
                cx: self.width_px,
                cy: self.height_px,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let res = UpdateLayeredWindow(
                self.hwnd,
                hdc_screen,
                Some(&self.origin),
                Some(&wnd_size),
                mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = ReleaseDC(None, hdc_screen);
            res?;
        }
        Ok(())
    }

    unsafe fn draw_gear_glyph(&self, cx: f32, cy: f32, scale: f32) -> Result<()> {
        let outer = D2D1_ELLIPSE {
            point: D2D_POINT_2F { x: cx, y: cy },
            radiusX: 4.8 * scale,
            radiusY: 4.8 * scale,
        };
        let inner = D2D1_ELLIPSE {
            point: D2D_POINT_2F { x: cx, y: cy },
            radiusX: 1.9 * scale,
            radiusY: 1.9 * scale,
        };
        self.rt
            .DrawEllipse(&outer, &self.muted_brush, 1.4 * scale, None);
        self.rt
            .DrawEllipse(&inner, &self.muted_brush, 1.3 * scale, None);
        for i in 0..8 {
            let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
            let (s, c) = ang.sin_cos();
            let geom = self.factory.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(
                D2D_POINT_2F {
                    x: cx + c * 4.8 * scale,
                    y: cy + s * 4.8 * scale,
                },
                D2D1_FIGURE_BEGIN_HOLLOW,
            );
            sink.AddLine(D2D_POINT_2F {
                x: cx + c * 6.8 * scale,
                y: cy + s * 6.8 * scale,
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            self.rt
                .DrawGeometry(&geom, &self.muted_brush, 1.6 * scale, &self.round_stroke);
        }
        Ok(())
    }

    fn show_settings_menu(&mut self) {
        self.menu_open = true;
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                self.menu_open = false;
                return;
            };
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_POP_TRAY_SETTINGS,
                w!("Taskbar Tray Settings"),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_POP_NOTIFICATIONS,
                w!("Notifications (Win + N)"),
            );
            let _ = AppendMenuW(menu, MF_STRING, CMD_POP_TASK_MGR, w!("Task Manager"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, CMD_POP_TOGGLE_NOTCH, w!("Show / Hide Notch"));
            let autohide_flags = MF_STRING
                | if self.dock_autohide {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            let _ = AppendMenuW(menu, autohide_flags, CMD_POP_AUTOHIDE, w!("Auto-hide Dock"));
            let autostart_flags = MF_STRING
                | if autostart::is_enabled() {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            let _ = AppendMenuW(menu, autostart_flags, CMD_POP_AUTOSTART, w!("Start with Windows"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_POP_PEEK_OS_TRAY,
                w!("Peek Windows System Tray"),
            );
            if self.taskbar_hidden {
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    CMD_POP_RESTORE_TASKBAR,
                    w!("Restore Windows Taskbar"),
                );
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, CMD_POP_QUIT, w!("Quit Mac Style"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                None,
            );
            let _ = PostMessageW(self.hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
        }
        self.menu_open = false;
        self.hide();
    }

    fn handle_command(&mut self, cmd: usize) {
        match cmd {
            CMD_POP_TRAY_SETTINGS => dock_apps::open_tray_settings(),
            CMD_POP_NOTIFICATIONS => dock_apps::open_notifications(),
            CMD_POP_TASK_MGR => dock_apps::open_task_manager(),
            CMD_POP_TOGGLE_NOTCH => unsafe {
                let _ = PostMessageW(self.notch_hwnd, WM_COMMAND, WPARAM(CMD_TOGGLE_NOTCH), LPARAM(0));
            },
            CMD_POP_AUTOHIDE => unsafe {
                let _ = PostMessageW(self.dock_hwnd, WM_DOCK_TOGGLE_AUTOHIDE, WPARAM(0), LPARAM(0));
            },
            CMD_POP_AUTOSTART => {
                let next = !autostart::is_enabled();
                let _ = autostart::set_enabled(next);
            }
            CMD_POP_PEEK_OS_TRAY => unsafe {
                let _ = PostMessageW(self.dock_hwnd, CMD_TRAY_PEEK_REQUEST, WPARAM(0), LPARAM(0));
            },
            CMD_POP_RESTORE_TASKBAR => unsafe {
                let _ = PostMessageW(self.dock_hwnd, WM_DOCK_RESTORE_TASKBAR, WPARAM(0), LPARAM(0));
            },
            CMD_POP_QUIT => unsafe {
                let _ = PostMessageW(self.notch_hwnd, WM_COMMAND, WPARAM(CMD_QUIT), LPARAM(0));
            },
            _ => {}
        }
    }
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PopupState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;
    match msg {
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
            let (idx, gear) = st.hit_test(x, y);
            if idx != st.hovered_idx || gear != st.hovered_gear {
                st.hovered_idx = idx;
                st.hovered_gear = gear;
                let _ = st.render();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let (idx, gear) = st.hit_test(x, y);
            if gear {
                st.show_settings_menu();
            } else if let Some(i) = idx {
                if let Some(app) = st.apps.get(i).cloned() {
                    if app.is_self {
                        st.show_settings_menu();
                    } else {
                        st.hide();
                        activate_hidden_tray_app(&app);
                    }
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            st.handle_command(wparam.0 & 0xFFFF);
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
