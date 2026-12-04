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

use crate::dock::apps::DockIconPixels;
use crate::dock::layout::{DockAction, DockLayout, DockSlot};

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
    tooltip_bg_brush: ID2D1SolidColorBrush,
    surface: Option<DibSurface>,
    icon_bitmaps: HashMap<u64, ID2D1Bitmap>,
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
                capsule_brush: make_brush(1.0, 1.0, 1.0, 0.06)?,
                rim_brush: make_brush(1.0, 1.0, 1.0, 0.22)?,
                tile_brush: make_brush(0.14, 0.14, 0.16, 0.72)?,
                separator_brush: make_brush(1.0, 1.0, 1.0, 0.16)?,
                white_brush: make_brush(0.97, 0.97, 0.98, 1.0)?,
                muted_brush: make_brush(0.68, 0.68, 0.72, 1.0)?,
                tooltip_bg_brush: make_brush(0.06, 0.06, 0.08, 0.94)?,
                rt,
                surface: None,
                icon_bitmaps: HashMap::new(),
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
                self.capsule_brush.SetOpacity(0.06 * alpha);
                self.rim_brush.SetOpacity(0.22 * alpha);
                self.tile_brush.SetOpacity(0.72 * alpha);
                self.separator_brush.SetOpacity(0.16 * alpha);
                self.white_brush.SetOpacity(alpha);
                self.muted_brush.SetOpacity(alpha);
                self.tooltip_bg_brush.SetOpacity(0.94 * alpha);

                let (pl, pt, pr, pb) = layout.pill_rect;
                let pill_radius = ((pb - pt) * 0.5) * scale;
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
                if let Ok(glass) = self.create_dock_glass_brush(pt * scale, pb * scale, alpha) {
                    self.rt.FillRoundedRectangle(&pill, &glass);
                }
                self.rt
                    .DrawRoundedRectangle(&pill, &self.rim_brush, 1.0 * scale, None);

                let (cl, ct, cr, cb) = layout.control_capsule_rect;
                let cap_r = ((cb - ct) * 0.5) * scale;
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
                self.draw_tile_bg(l, t, r, b, 9.0, scale);
                let cx = (l + r) * 0.5 * scale;
                let cy = (t + b) * 0.5 * scale;
                let s = 5.2 * scale;
                let g = 1.6 * scale;
                for (dx, dy) in [(-s - g * 0.5, -s - g * 0.5), (g * 0.5, -s - g * 0.5), (-s - g * 0.5, g * 0.5), (g * 0.5, g * 0.5)] {
                    let sq = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: cx + dx,
                            top: cy + dy,
                            right: cx + dx + s,
                            bottom: cy + dy + s,
                        },
                        radiusX: 1.5 * scale,
                        radiusY: 1.5 * scale,
                    };
                    self.rt.FillRoundedRectangle(&sq, &self.white_brush);
                }
            }
            DockAction::TaskView => {
                self.draw_tile_bg(l, t, r, b, 9.0, scale);
                let cx = (l + r) * 0.5 * scale;
                let cy = (t + b) * 0.5 * scale;
                let back = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 7.0 * scale,
                        top: cy - 5.5 * scale,
                        right: cx + 2.5 * scale,
                        bottom: cy + 2.5 * scale,
                    },
                    radiusX: 1.8 * scale,
                    radiusY: 1.8 * scale,
                };
                self.rt
                    .DrawRoundedRectangle(&back, &self.muted_brush, 1.4 * scale, None);
                let front = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 2.0 * scale,
                        top: cy - 2.0 * scale,
                        right: cx + 7.5 * scale,
                        bottom: cy + 6.0 * scale,
                    },
                    radiusX: 1.8 * scale,
                    radiusY: 1.8 * scale,
                };
                self.rt.FillRoundedRectangle(&front, &self.tile_brush);
                self.rt
                    .DrawRoundedRectangle(&front, &self.white_brush, 1.5 * scale, None);
            }
            DockAction::Downloads => {
                self.draw_tile_bg(l, t, r, b, 10.5, scale);
                let cx = (l + r) * 0.5 * scale;
                let cy = (t + b) * 0.5 * scale;
                // Folder card silhouette + crisp download arrow.
                let tab = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 8.5 * scale,
                        top: cy - 8.0 * scale,
                        right: cx - 1.5 * scale,
                        bottom: cy - 4.0 * scale,
                    },
                    radiusX: 2.0 * scale,
                    radiusY: 2.0 * scale,
                };
                self.rt.FillRoundedRectangle(&tab, &self.separator_brush);
                let folder = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 9.0 * scale,
                        top: cy - 5.5 * scale,
                        right: cx + 9.0 * scale,
                        bottom: cy + 8.0 * scale,
                    },
                    radiusX: 3.0 * scale,
                    radiusY: 3.0 * scale,
                };
                self.rt
                    .DrawRoundedRectangle(&folder, &self.muted_brush, 1.2 * scale, None);
                let stem = D2D_RECT_F {
                    left: cx - 1.1 * scale,
                    top: cy - 3.0 * scale,
                    right: cx + 1.1 * scale,
                    bottom: cy + 2.5 * scale,
                };
                self.rt.FillRectangle(&stem, &self.white_brush);
                let _ = self.fill_triangle(
                    D2D_POINT_2F { x: cx - 4.2 * scale, y: cy + 1.5 * scale },
                    D2D_POINT_2F { x: cx + 4.2 * scale, y: cy + 1.5 * scale },
                    D2D_POINT_2F { x: cx, y: cy + 5.8 * scale },
                    &self.white_brush,
                );
            }
            DockAction::RecycleBin => {
                self.draw_tile_bg(l, t, r, b, 10.5, scale);
                let cx = (l + r) * 0.5 * scale;
                let cy = (t + b) * 0.5 * scale;
                let handle = D2D_RECT_F {
                    left: cx - 2.2 * scale,
                    top: cy - 8.2 * scale,
                    right: cx + 2.2 * scale,
                    bottom: cy - 6.8 * scale,
                };
                self.rt.FillRectangle(&handle, &self.muted_brush);
                let lid = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 7.0 * scale,
                        top: cy - 6.6 * scale,
                        right: cx + 7.0 * scale,
                        bottom: cy - 4.6 * scale,
                    },
                    radiusX: 1.0 * scale,
                    radiusY: 1.0 * scale,
                };
                self.rt.FillRoundedRectangle(&lid, &self.white_brush);
                let body = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 5.6 * scale,
                        top: cy - 3.6 * scale,
                        right: cx + 5.6 * scale,
                        bottom: cy + 8.0 * scale,
                    },
                    radiusX: 2.0 * scale,
                    radiusY: 2.0 * scale,
                };
                if slot.recycle_full {
                    self.rt.FillRoundedRectangle(&body, &self.white_brush);
                } else {
                    self.rt
                        .DrawRoundedRectangle(&body, &self.white_brush, 1.4 * scale, None);
                }
                for rx in [-2.4, 0.0, 2.4] {
                    let rib_brush = if slot.recycle_full {
                        &self.tile_brush
                    } else {
                        &self.muted_brush
                    };
                    let _ = self.stroke_line(
                        D2D_POINT_2F { x: cx + rx * scale, y: cy - 1.2 * scale },
                        D2D_POINT_2F { x: cx + rx * scale, y: cy + 5.6 * scale },
                        1.1 * scale,
                        rib_brush,
                    );
                }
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
                let squircle_r = 10.5 * ((r - l) / 38.0).max(0.8);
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
                    let inset = 3.2 * ((r - l) / 38.0).max(0.85);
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
                    let u = ((r - l) / 38.0).max(0.85) * scale;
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
        self.rt.FillRoundedRectangle(&fill, &self.white_brush);

        self.draw_text(status.battery_text, &leading_fmt, scaled(layout.status_bat_rect, scale), &self.white_brush);
        self.draw_text(status.clock_text, &primary_fmt, scaled(layout.status_clock_rect, scale), &self.white_brush);
        self.draw_text(status.date_text, &secondary_fmt, scaled(layout.status_date_rect, scale), &self.muted_brush);

        Ok(())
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
                    r: 0.16,
                    g: 0.16,
                    b: 0.19,
                    a: 0.56 * alpha,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 0.48,
                color: D2D1_COLOR_F {
                    r: 0.08,
                    g: 0.08,
                    b: 0.10,
                    a: 0.60 * alpha,
                },
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: D2D1_COLOR_F {
                    r: 0.04,
                    g: 0.04,
                    b: 0.06,
                    a: 0.68 * alpha,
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
                startPoint: D2D_POINT_2F { x: 0.0, y: top_px },
                endPoint: D2D_POINT_2F {
                    x: 0.0,
                    y: bottom_px,
                },
            },
            None,
            &coll,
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
