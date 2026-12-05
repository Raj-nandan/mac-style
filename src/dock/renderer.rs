use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1Factory, ID2D1LinearGradientBrush,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND,
    D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_LINE_JOIN_ROUND, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

use crate::dock::apps::{DockIconPixels, ICON_PX};
use crate::dock::layout::{DockAction, DockLayout, DockSlot};
use crate::dock::mac_icons::{render_utility_icon_128, MacUtilityIcon};

pub(crate) struct DibSurface {
    pub(crate) mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

impl DibSurface {
    pub(crate) fn new(width: i32, height: i32) -> Result<Self> {
        let w = width.max(1);
        let h = height.max(1);
        unsafe {
            let mem_dc = CreateCompatibleDC(None);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old_obj = SelectObject(mem_dc, bitmap);
            Ok(Self {
                mem_dc,
                bitmap,
                old_obj,
                width: w,
                height: h,
            })
        }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.old_obj.is_invalid() {
                SelectObject(self.mem_dc, self.old_obj);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap);
            }
            if !self.mem_dc.is_invalid() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

pub struct DockStatusData<'a> {
    pub clock_text: &'a str,
    pub date_text: &'a str,
    pub battery_text: &'a str,
    pub battery_percent: Option<u8>,
    pub battery_charging: bool,
    pub volume_text: &'a str,
    pub brightness_text: &'a str,
    pub network_connected: bool,
    pub tray_peek_active: bool,
}

/// Renders the monochrome frosted-glass Mac-style dock onto a layered HWND.
pub struct DockRenderer {
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    rt: ID2D1DCRenderTarget,
    round_stroke: ID2D1StrokeStyle,
    capsule_brush: ID2D1SolidColorBrush,
    rim_brush: ID2D1SolidColorBrush,
    tile_brush: ID2D1SolidColorBrush,
    separator_brush: ID2D1SolidColorBrush,
    white_brush: ID2D1SolidColorBrush,
    muted_brush: ID2D1SolidColorBrush,
    charging_brush: ID2D1SolidColorBrush,
    tooltip_bg_brush: ID2D1SolidColorBrush,
    outer_shadow_brush: ID2D1SolidColorBrush,
    surface: Option<DibSurface>,
    icon_bitmaps: HashMap<u64, ID2D1Bitmap>,
    utility_bitmaps: HashMap<u8, ID2D1Bitmap>,
}

impl DockRenderer {
    pub fn new() -> Result<Self> {
        unsafe {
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

            Ok(Self {
                factory,
                dwrite,
                round_stroke,
                capsule_brush: make_brush(1.0, 1.0, 1.0, 0.09)?,
                rim_brush: make_brush(1.0, 1.0, 1.0, 0.34)?,
                tile_brush: make_brush(1.0, 1.0, 1.0, 0.11)?,
                separator_brush: make_brush(1.0, 1.0, 1.0, 0.24)?,
                white_brush: make_brush(0.97, 0.97, 0.98, 1.0)?,
                muted_brush: make_brush(0.76, 0.78, 0.84, 1.0)?,
                charging_brush: make_brush(0.22, 0.85, 0.44, 1.0)?,
                tooltip_bg_brush: make_brush(0.06, 0.07, 0.10, 0.90)?,
                outer_shadow_brush: make_brush(0.0, 0.0, 0.0, 0.24)?,
                rt,
                surface: None,
                icon_bitmaps: HashMap::new(),
                utility_bitmaps: HashMap::new(),
            })
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_and_present(
        &mut self,
        hwnd: HWND,
        origin: POINT,
        width: i32,
        height: i32,
        dpi: u32,
        reveal_t: f32,
        layout: &DockLayout,
        status: &DockStatusData<'_>,
    ) -> Result<()> {
        let needs_new_surface = match &self.surface {
            Some(s) => s.width != width || s.height != height,
            None => true,
        };
        if needs_new_surface {
            self.surface = Some(DibSurface::new(width, height)?);
        }

        let mem_dc = self.surface.as_ref().expect("surface initialized").mem_dc;
        let scale = (dpi as f32 / 96.0).max(1.0);

        unsafe {
            self.ensure_utility_bitmaps();
            let mut active_ids: Vec<u64> = Vec::with_capacity(layout.slots.len());
            for slot in &layout.slots {
                if let Some(icon) = &slot.app_icon {
                    active_ids.push(icon.id);
                    self.ensure_icon_bitmap(icon);
                }
            }
            self.icon_bitmaps.retain(|id, _| active_ids.contains(id));

            let bind_rect = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            self.rt.BindDC(mem_dc, &bind_rect)?;
            self.rt.BeginDraw();
            self.rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            let alpha = reveal_t.clamp(0.0, 1.0);
            if alpha > 0.02 {
                self.capsule_brush.SetOpacity(0.09 * alpha);
                self.rim_brush.SetOpacity(0.34 * alpha);
                self.tile_brush.SetOpacity(0.11 * alpha);
                self.separator_brush.SetOpacity(0.24 * alpha);
                self.white_brush.SetOpacity(alpha);
                self.muted_brush.SetOpacity(alpha);
                self.charging_brush.SetOpacity(alpha);
                self.tooltip_bg_brush.SetOpacity(0.90 * alpha);
                self.outer_shadow_brush.SetOpacity(0.24 * alpha);

                let (pl, pt, pr, pb) = layout.pill_rect;
                // Sleek rounded-rectangle dock (18% of height border radius).
                let pill_radius = ((pb - pt) * 0.18) * scale;
                let pill = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: pl * scale,
                        top: pt * scale,
                        right: pr * scale,
                        bottom: pb * scale,
                    },
                    radiusX: pill_radius,
                    radiusY: pill_radius,
                };
                // Outer contrast hairline so translucent glass pops over bright or dark backdrops.
                let outer_ring = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: (pl - 0.6) * scale,
                        top: (pt - 0.4) * scale,
                        right: (pr + 0.6) * scale,
                        bottom: (pb + 0.9) * scale,
                    },
                    radiusX: pill_radius + 0.6 * scale,
                    radiusY: pill_radius + 0.6 * scale,
                };
                self.rt
                    .DrawRoundedRectangle(&outer_ring, &self.outer_shadow_brush, 1.4 * scale, None);

                if let Ok(glass) = self.create_dock_glass_brush(pt * scale, pb * scale, alpha) {
                    self.rt.FillRoundedRectangle(&pill, &glass);
                }
                if let Ok(sweep) =
                    self.create_refraction_sweep_brush(pl * scale, pt * scale, pr * scale, pb * scale, alpha)
                {
                    self.rt.FillRoundedRectangle(&pill, &sweep);
                }

                // Liquid Glass top meniscus highlight band.
                let sheen_h = (pb - pt) * 0.44;
                let sheen_rect = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: (pl + 1.4) * scale,
                        top: (pt + 1.1) * scale,
                        right: (pr - 1.4) * scale,
                        bottom: (pt + sheen_h) * scale,
                    },
                    radiusX: (pill_radius - 1.4 * scale).max(2.0),
                    radiusY: (pill_radius - 1.4 * scale).max(2.0),
                };
                if let Ok(sheen) =
                    self.create_liquid_sheen_brush((pt + 1.1) * scale, (pt + sheen_h) * scale, alpha)
                {
                    self.rt.FillRoundedRectangle(&sheen_rect, &sheen);
                }

                if let Ok(fresnel) = self.create_fresnel_rim_brush(pt * scale, pb * scale, alpha) {
                    self.rt
                        .DrawRoundedRectangle(&pill, &fresnel, 1.15 * scale, None);
                } else {
                    self.rt
                        .DrawRoundedRectangle(&pill, &self.rim_brush, 1.0 * scale, None);
                }

                let (cl, ct, cr, cb) = layout.control_capsule_rect;
                let cap_r = ((cb - ct) * 0.38) * scale;
                let capsule = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cl * scale,
                        top: ct * scale,
                        right: cr * scale,
                        bottom: cb * scale,
                    },
                    radiusX: cap_r,
                    radiusY: cap_r,
                };
                self.rt.FillRoundedRectangle(&capsule, &self.capsule_brush);
                self.rt
                    .DrawRoundedRectangle(&capsule, &self.separator_brush, 0.9 * scale, None);

                for &sx in &layout.separators_x {
                    let sep = D2D_RECT_F {
                        left: sx * scale,
                        top: (pt + 12.0) * scale,
                        right: (sx + 1.0) * scale,
                        bottom: (pb - 12.0) * scale,
                    };
                    self.rt.FillRectangle(&sep, &self.separator_brush);
                }

                for slot in &layout.slots {
                    self.draw_slot(slot, status, scale, alpha, pb);
                }

                self.draw_status_area(scale, layout, status)?;

                if let Some((tx, ty, label)) = &layout.hovered_tooltip {
                    self.draw_tooltip(*tx, *ty, label, scale)?;
                }
            }

            self.rt.EndDraw(None, None)?;

            let hdc_screen = GetDC(None);
            let pt_src = POINT { x: 0, y: 0 };
            let wnd_size = SIZE {
                cx: width,
                cy: height,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            let update_res = UpdateLayeredWindow(
                hwnd,
                hdc_screen,
                Some(&origin),
                Some(&wnd_size),
                mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = ReleaseDC(None, hdc_screen);
            update_res?;
        }

        Ok(())
    }

    unsafe fn create_pbgra_bitmap(&self, width: u32, height: u32, pbgra: &[u8]) -> Option<ID2D1Bitmap> {
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        self.rt
            .CreateBitmap(
                D2D_SIZE_U { width, height },
                Some(pbgra.as_ptr() as *const c_void),
                width * 4,
                &props,
            )
            .ok()
    }

    unsafe fn ensure_utility_bitmaps(&mut self) {
        if !self.utility_bitmaps.is_empty() {
            return;
        }
        for (id, kind) in [
            (0u8, MacUtilityIcon::StartMenu),
            (1u8, MacUtilityIcon::TaskView),
            (2u8, MacUtilityIcon::Downloads),
            (3u8, MacUtilityIcon::RecycleBinEmpty),
            (4u8, MacUtilityIcon::RecycleBinFull),
        ] {
            let pbgra = render_utility_icon_128(kind);
            if let Some(bmp) = self.create_pbgra_bitmap(ICON_PX, ICON_PX, &pbgra) {
                self.utility_bitmaps.insert(id, bmp);
            }
        }
    }

    unsafe fn ensure_icon_bitmap(&mut self, icon: &DockIconPixels) {
        if self.icon_bitmaps.contains_key(&icon.id) {
            return;
        }
        if let Some(bmp) = self.create_pbgra_bitmap(icon.width, icon.height, &icon.bgra_premultiplied) {
            self.icon_bitmaps.insert(icon.id, bmp);
        }
    }

    unsafe fn draw_utility_bitmap(&self, id: u8, l: f32, t: f32, r: f32, b: f32, scale: f32, alpha: f32) {
        let squircle_r = 12.0 * ((r - l) / 46.0).max(0.8);
        self.draw_tile_bg(l, t, r, b, squircle_r, scale);
        if let Some(bmp) = self.utility_bitmaps.get(&id) {
            let inset = 1.6 * ((r - l) / 46.0).max(0.85);
            let dest = D2D_RECT_F {
                left: (l + inset) * scale,
                top: (t + inset) * scale,
                right: (r - inset) * scale,
                bottom: (b - inset) * scale,
            };
            self.rt.DrawBitmap(
                bmp,
                Some(&dest),
                alpha,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
    }

    unsafe fn draw_slot(
        &self,
        slot: &DockSlot,
        status: &DockStatusData<'_>,
        scale: f32,
        alpha: f32,
        pill_bottom: f32,
    ) {
        let (l, t, r, b) = slot.rect;
        match slot.action {
            DockAction::StartMenu => {
                self.draw_utility_bitmap(0, l, t, r, b, scale, alpha);
            }
            DockAction::TaskView => {
                self.draw_utility_bitmap(1, l, t, r, b, scale, alpha);
            }
            DockAction::Downloads => {
                self.draw_utility_bitmap(2, l, t, r, b, scale, alpha);
            }
            DockAction::RecycleBin => {
                let id = if slot.recycle_full { 4 } else { 3 };
                self.draw_utility_bitmap(id, l, t, r, b, scale, alpha);
            }
            DockAction::HiddenTray => {
                if status.tray_peek_active {
                    self.draw_tile_bg(l, t, r, b, 6.0, scale);
                }
                let cx = (l + r) * 0.5 * scale;
                let cy = (t + b) * 0.5 * scale;
                let brush = if status.tray_peek_active {
                    &self.white_brush
                } else {
                    &self.muted_brush
                };
                let _ = self.stroke_line(
                    D2D_POINT_2F { x: cx - 4.0 * scale, y: cy + 2.0 * scale },
                    D2D_POINT_2F { x: cx, y: cy - 2.5 * scale },
                    1.6 * scale,
                    brush,
                );
                let _ = self.stroke_line(
                    D2D_POINT_2F { x: cx, y: cy - 2.5 * scale },
                    D2D_POINT_2F { x: cx + 4.0 * scale, y: cy + 2.0 * scale },
                    1.6 * scale,
                    brush,
                );
            }
            DockAction::Wifi => {
                let cx = (l + r) * 0.5 * scale;
                let cy = ((t + b) * 0.5 + 4.0) * scale;
                let wifi_brush = if status.network_connected {
                    &self.white_brush
                } else {
                    &self.muted_brush
                };
                let dot = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: 1.4 * scale,
                    radiusY: 1.4 * scale,
                };
                self.rt.FillEllipse(&dot, wifi_brush);
                for rad in [4.5, 8.0] {
                    let _ = self.stroke_arc(cx, cy, rad * scale, 1.4 * scale, wifi_brush);
                }
            }
            DockAction::Bluetooth => {
                let cx = (l + r) * 0.5 * scale;
                let cy = (t + b) * 0.5 * scale;
                let h = 6.0 * scale;
                let w = 3.8 * scale;
                let _ = self.stroke_line(
                    D2D_POINT_2F { x: cx, y: cy - h },
                    D2D_POINT_2F { x: cx, y: cy + h },
                    1.4 * scale,
                    &self.white_brush,
                );
                let _ = self.stroke_line(
                    D2D_POINT_2F { x: cx, y: cy - h },
                    D2D_POINT_2F { x: cx + w, y: cy - h * 0.45 },
                    1.4 * scale,
                    &self.white_brush,
                );
                let _ = self.stroke_line(
                    D2D_POINT_2F { x: cx + w, y: cy - h * 0.45 },
                    D2D_POINT_2F { x: cx - w, y: cy + h * 0.45 },
                    1.4 * scale,
                    &self.white_brush,
                );
                let _ = self.stroke_line(
                    D2D_POINT_2F { x: cx, y: cy + h },
                    D2D_POINT_2F { x: cx + w, y: cy + h * 0.45 },
                    1.4 * scale,
                    &self.white_brush,
                );
                let _ = self.stroke_line(
                    D2D_POINT_2F { x: cx + w, y: cy + h * 0.45 },
                    D2D_POINT_2F { x: cx - w, y: cy - h * 0.45 },
                    1.4 * scale,
                    &self.white_brush,
                );
            }
            DockAction::Volume => {
                // Speaker cone icon centered above live volume %.
                let cx = (l + r) * 0.5 * scale;
                let cy = (t + 9.5) * scale;
                let box_rect = D2D_RECT_F {
                    left: cx - 5.0 * scale,
                    top: cy - 2.0 * scale,
                    right: cx - 2.4 * scale,
                    bottom: cy + 2.0 * scale,
                };
                self.rt.FillRectangle(&box_rect, &self.white_brush);
                let _ = self.fill_triangle(
                    D2D_POINT_2F { x: cx - 2.8 * scale, y: cy },
                    D2D_POINT_2F { x: cx + 1.0 * scale, y: cy - 4.0 * scale },
                    D2D_POINT_2F { x: cx + 1.0 * scale, y: cy + 4.0 * scale },
                    &self.white_brush,
                );
                let _ = self.stroke_line(
                    D2D_POINT_2F { x: cx + 3.2 * scale, y: cy - 2.4 * scale },
                    D2D_POINT_2F { x: cx + 3.2 * scale, y: cy + 2.4 * scale },
                    1.2 * scale,
                    &self.muted_brush,
                );
            }
            DockAction::Brightness => {
                // Sun icon centered above live brightness %.
                let cx = (l + r) * 0.5 * scale;
                let cy = (t + 9.5) * scale;
                let core = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: 2.5 * scale,
                    radiusY: 2.5 * scale,
                };
                self.rt.FillEllipse(&core, &self.white_brush);
                for step in 0..8 {
                    let ang = (step as f32) * std::f32::consts::FRAC_PI_4;
                    let (sin_a, cos_a) = ang.sin_cos();
                    let _ = self.stroke_line(
                        D2D_POINT_2F {
                            x: cx + cos_a * 4.0 * scale,
                            y: cy + sin_a * 4.0 * scale,
                        },
                        D2D_POINT_2F {
                            x: cx + cos_a * 5.4 * scale,
                            y: cy + sin_a * 5.4 * scale,
                        },
                        1.15 * scale,
                        &self.white_brush,
                    );
                }
            }
            DockAction::Battery => {}
            DockAction::App(_) => {
                let squircle_r = 12.0 * ((r - l) / 46.0).max(0.8);
                if slot.is_dragged {
                    let shadow = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: (l - 2.0) * scale,
                            top: (t + 2.0) * scale,
                            right: (r + 2.0) * scale,
                            bottom: (b + 6.0) * scale,
                        },
                        radiusX: (squircle_r + 1.0) * scale,
                        radiusY: (squircle_r + 1.0) * scale,
                    };
                    self.rt.FillRoundedRectangle(&shadow, &self.tooltip_bg_brush);
                }

                // Wrap app artwork inside a uniform frosted squircle container.
                self.draw_tile_bg(l, t, r, b, squircle_r, scale);

                if let Some(bmp) = slot
                    .app_icon
                    .as_ref()
                    .and_then(|ic| self.icon_bitmaps.get(&ic.id))
                {
                    let inset = 2.8 * ((r - l) / 46.0).max(0.85);
                    let dest = D2D_RECT_F {
                        left: (l + inset) * scale,
                        top: (t + inset) * scale,
                        right: (r - inset) * scale,
                        bottom: (b - inset) * scale,
                    };
                    self.rt.DrawBitmap(
                        bmp,
                        Some(&dest),
                        alpha,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                } else {
                    // Neutral monochrome placeholder emblem when icon is loading or unavailable.
                    let cx = (l + r) * 0.5 * scale;
                    let cy = (t + b) * 0.5 * scale;
                    let u = ((r - l) / 46.0).max(0.85) * scale;
                    let frame = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: cx - 7.5 * u,
                            top: cy - 6.5 * u,
                            right: cx + 7.5 * u,
                            bottom: cy + 6.5 * u,
                        },
                        radiusX: 2.2 * u,
                        radiusY: 2.2 * u,
                    };
                    self.rt
                        .DrawRoundedRectangle(&frame, &self.muted_brush, 1.3 * u, None);
                    let top_bar = D2D_RECT_F {
                        left: cx - 5.2 * u,
                        top: cy - 3.6 * u,
                        right: cx + 5.2 * u,
                        bottom: cy - 2.2 * u,
                    };
                    self.rt.FillRectangle(&top_bar, &self.separator_brush);
                }

                if slot.is_running && !slot.is_dragged {
                    let dot_r = if slot.is_active { 2.2 * scale } else { 1.7 * scale };
                    let dot = D2D1_ELLIPSE {
                        point: D2D_POINT_2F {
                            x: (l + r) * 0.5 * scale,
                            y: (pill_bottom - 4.0) * scale,
                        },
                        radiusX: dot_r,
                        radiusY: dot_r,
                    };
                    let brush = if slot.is_active {
                        &self.white_brush
                    } else {
                        &self.muted_brush
                    };
                    self.rt.FillEllipse(&dot, brush);
                }
            }
        }
    }

    unsafe fn draw_status_area(
        &self,
        scale: f32,
        layout: &DockLayout,
        status: &DockStatusData<'_>,
    ) -> Result<()> {
        let primary_fmt = self.create_text_format(
            10.5 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;
        let secondary_fmt = self.create_text_format(
            9.5 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;
        let center_fmt = self.create_text_format(
            8.8 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let leading_fmt = self.create_text_format(
            9.5 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;

        self.draw_text(status.volume_text, &center_fmt, scaled(layout.status_vol_rect, scale), &self.white_brush);
        self.draw_text(status.brightness_text, &center_fmt, scaled(layout.status_bright_rect, scale), &self.white_brush);

        // Graphic monochrome horizontal battery + percentage readout.
        let (bl, bt, br, bb) = layout.status_bat_icon_rect;
        let bat_body = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: bl * scale,
                top: (bt + 1.0) * scale,
                right: (br - 2.0) * scale,
                bottom: (bb - 1.0) * scale,
            },
            radiusX: 2.2 * scale,
            radiusY: 2.2 * scale,
        };
        self.rt
            .DrawRoundedRectangle(&bat_body, &self.muted_brush, 1.1 * scale, None);
        let tip = D2D_RECT_F {
            left: (br - 1.5) * scale,
            top: (bt + 3.5) * scale,
            right: (br + 0.5) * scale,
            bottom: (bb - 3.5) * scale,
        };
        self.rt.FillRectangle(&tip, &self.muted_brush);
        let pct_frac = (status.battery_percent.unwrap_or(100) as f32 / 100.0).clamp(0.08, 1.0);
        let inner_w = ((br - 2.0) - bl - 3.6).max(2.0) * pct_frac;
        let fill = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: (bl + 1.8) * scale,
                top: (bt + 2.8) * scale,
                right: (bl + 1.8 + inner_w) * scale,
                bottom: (bb - 2.8) * scale,
            },
            radiusX: 1.0 * scale,
            radiusY: 1.0 * scale,
        };
        let fill_brush = if status.battery_charging {
            &self.charging_brush
        } else {
            &self.white_brush
        };
        self.rt.FillRoundedRectangle(&fill, fill_brush);

        if status.battery_charging {
            // Crisp two-triangle lightning bolt centered over the battery body.
            let bx = (bl + br - 2.0) * 0.5 * scale;
            let by = (bt + bb) * 0.5 * scale;
            let _ = self.fill_triangle(
                D2D_POINT_2F { x: bx + 1.2 * scale, y: by - 4.4 * scale },
                D2D_POINT_2F { x: bx - 2.5 * scale, y: by + 0.4 * scale },
                D2D_POINT_2F { x: bx + 0.5 * scale, y: by + 0.4 * scale },
                &self.white_brush,
            );
            let _ = self.fill_triangle(
                D2D_POINT_2F { x: bx - 0.5 * scale, y: by - 0.4 * scale },
                D2D_POINT_2F { x: bx + 2.5 * scale, y: by - 0.4 * scale },
                D2D_POINT_2F { x: bx - 1.2 * scale, y: by + 4.4 * scale },
                &self.white_brush,
            );
        }

        self.draw_text(status.battery_text, &leading_fmt, scaled(layout.status_bat_rect, scale), &self.white_brush);
        self.draw_text(status.clock_text, &primary_fmt, scaled(layout.status_clock_rect, scale), &self.white_brush);
        self.draw_text(status.date_text, &secondary_fmt, scaled(layout.status_date_rect, scale), &self.muted_brush);

        Ok(())
    }

    unsafe fn create_gradient_brush(
        &self,
        stops: &[D2D1_GRADIENT_STOP],
        start: D2D_POINT_2F,
        end: D2D_POINT_2F,
    ) -> Result<ID2D1LinearGradientBrush> {
        let coll = self.rt.CreateGradientStopCollection(
            stops,
            D2D1_GAMMA_2_2,
            D2D1_EXTEND_MODE_CLAMP,
        )?;
        self.rt.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: start,
                endPoint: end,
            },
            None,
            &coll,
        )
    }

    unsafe fn create_dock_glass_brush(
        &self,
        top_px: f32,
        bottom_px: f32,
        alpha: f32,
    ) -> Result<ID2D1LinearGradientBrush> {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: D2D1_COLOR_F {
                    r: 0.24,
                    g: 0.30,
                    b: 0.42,
                    a: 0.38 * alpha,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 0.35,
                color: D2D1_COLOR_F {
                    r: 0.11,
                    g: 0.14,
                    b: 0.21,
                    a: 0.30 * alpha,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 0.78,
                color: D2D1_COLOR_F {
                    r: 0.08,
                    g: 0.10,
                    b: 0.16,
                    a: 0.33 * alpha,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: D2D1_COLOR_F {
                    r: 0.20,
                    g: 0.26,
                    b: 0.36,
                    a: 0.40 * alpha,
                },
            },
        ];
        self.create_gradient_brush(
            &stops,
            D2D_POINT_2F { x: 0.0, y: top_px },
            D2D_POINT_2F { x: 0.0, y: bottom_px },
        )
    }

    unsafe fn create_refraction_sweep_brush(
        &self,
        left_px: f32,
        top_px: f32,
        right_px: f32,
        bottom_px: f32,
        alpha: f32,
    ) -> Result<ID2D1LinearGradientBrush> {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: D2D1_COLOR_F {
                    r: 0.82,
                    g: 0.92,
                    b: 1.0,
                    a: 0.11 * alpha,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 0.45,
                color: D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.02 * alpha,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: D2D1_COLOR_F {
                    r: 0.78,
                    g: 0.84,
                    b: 1.0,
                    a: 0.09 * alpha,
                },
            },
        ];
        self.create_gradient_brush(
            &stops,
            D2D_POINT_2F { x: left_px, y: top_px },
            D2D_POINT_2F { x: right_px, y: bottom_px },
        )
    }

    unsafe fn create_liquid_sheen_brush(
        &self,
        top_px: f32,
        bottom_px: f32,
        alpha: f32,
    ) -> Result<ID2D1LinearGradientBrush> {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.24 * alpha,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 0.38,
                color: D2D1_COLOR_F {
                    r: 0.88,
                    g: 0.94,
                    b: 1.0,
                    a: 0.08 * alpha,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.0,
                },
            },
        ];
        self.create_gradient_brush(
            &stops,
            D2D_POINT_2F { x: 0.0, y: top_px },
            D2D_POINT_2F { x: 0.0, y: bottom_px },
        )
    }

    unsafe fn create_fresnel_rim_brush(
        &self,
        top_px: f32,
        bottom_px: f32,
        alpha: f32,
    ) -> Result<ID2D1LinearGradientBrush> {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.72 * alpha,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 0.42,
                color: D2D1_COLOR_F {
                    r: 0.78,
                    g: 0.88,
                    b: 1.0,
                    a: 0.20 * alpha,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: D2D1_COLOR_F {
                    r: 0.92,
                    g: 0.96,
                    b: 1.0,
                    a: 0.38 * alpha,
                },
            },
        ];
        self.create_gradient_brush(
            &stops,
            D2D_POINT_2F { x: 0.0, y: top_px },
            D2D_POINT_2F { x: 0.0, y: bottom_px },
        )
    }

    unsafe fn draw_tooltip(&self, cx_dip: f32, y_dip: f32, text: &str, scale: f32) -> Result<()> {
        let est_w = (text.chars().count() as f32 * 6.5 + 18.0).clamp(48.0, 170.0);
        let l = (cx_dip - est_w * 0.5).max(4.0);
        let r = l + est_w;
        let t = (y_dip - 16.0).max(2.0);
        let b = t + 20.0;

        let rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: l * scale,
                top: t * scale,
                right: r * scale,
                bottom: b * scale,
            },
            radiusX: 7.0 * scale,
            radiusY: 7.0 * scale,
        };
        self.rt.FillRoundedRectangle(&rect, &self.tooltip_bg_brush);
        self.rt
            .DrawRoundedRectangle(&rect, &self.rim_brush, 1.0 * scale, None);

        let fmt = self.create_text_format(
            10.0 * scale,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        self.draw_text(text, &fmt, (l * scale, t * scale, r * scale, b * scale), &self.white_brush);
        Ok(())
    }

    unsafe fn draw_tile_bg(&self, l: f32, t: f32, r: f32, b: f32, radius: f32, scale: f32) {
        let rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: l * scale,
                top: t * scale,
                right: r * scale,
                bottom: b * scale,
            },
            radiusX: radius * scale,
            radiusY: radius * scale,
        };
        self.rt.FillRoundedRectangle(&rect, &self.tile_brush);
        self.rt
            .DrawRoundedRectangle(&rect, &self.rim_brush, 0.9 * scale, None);
    }

    unsafe fn stroke_arc(
        &self,
        cx: f32,
        cy: f32,
        radius: f32,
        stroke_w: f32,
        brush: &ID2D1SolidColorBrush,
    ) -> Result<()> {
        let dx = radius * 0.707;
        let dy = radius * 0.707;
        let geom = self.factory.CreatePathGeometry()?;
        let sink = geom.Open()?;
        sink.BeginFigure(
            D2D_POINT_2F {
                x: cx - dx,
                y: cy - dy,
            },
            D2D1_FIGURE_BEGIN_HOLLOW,
        );
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: D2D_POINT_2F {
                x: cx + dx,
                y: cy - dy,
            },
            size: D2D_SIZE_F {
                width: radius,
                height: radius,
            },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: D2D1_ARC_SIZE_SMALL,
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
        self.rt
            .DrawGeometry(&geom, brush, stroke_w, &self.round_stroke);
        Ok(())
    }

    unsafe fn stroke_line(
        &self,
        p0: D2D_POINT_2F,
        p1: D2D_POINT_2F,
        stroke_w: f32,
        brush: &ID2D1SolidColorBrush,
    ) -> Result<()> {
        let geom = self.factory.CreatePathGeometry()?;
        let sink = geom.Open()?;
        sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddLine(p1);
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
        self.rt
            .DrawGeometry(&geom, brush, stroke_w, &self.round_stroke);
        Ok(())
    }

    unsafe fn fill_triangle(
        &self,
        p0: D2D_POINT_2F,
        p1: D2D_POINT_2F,
        p2: D2D_POINT_2F,
        brush: &ID2D1SolidColorBrush,
    ) -> Result<()> {
        let geom = self.factory.CreatePathGeometry()?;
        let sink = geom.Open()?;
        sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLine(p1);
        sink.AddLine(p2);
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        self.rt.FillGeometry(&geom, brush, None);
        Ok(())
    }

    unsafe fn create_text_format(
        &self,
        size: f32,
        weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
        align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    ) -> Result<IDWriteTextFormat> {
        let fmt = self.dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("en-US"),
        )?;
        fmt.SetTextAlignment(align)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(fmt)
    }

    unsafe fn draw_text(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        bounds: (f32, f32, f32, f32),
        brush: &ID2D1SolidColorBrush,
    ) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let rect = D2D_RECT_F {
            left: bounds.0,
            top: bounds.1,
            right: bounds.2,
            bottom: bounds.3,
        };
        self.rt.DrawText(
            &wide,
            fmt,
            &rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

fn scaled(r: (f32, f32, f32, f32), scale: f32) -> (f32, f32, f32, f32) {
    (r.0 * scale, r.1 * scale, r.2 * scale, r.3 * scale)
}
