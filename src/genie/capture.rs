use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowPlacement, GetWindowRect, IsIconic, IsWindow, IsWindowVisible,
    PW_RENDERFULLCONTENT, WINDOWPLACEMENT,
};

const MAX_CACHED_SNAPSHOTS: usize = 6;
const MAX_CAPTURE_DIM_PX: u32 = 1280;

#[derive(Debug, Clone)]
pub struct WindowSnapshot {
    pub hwnd_raw: isize,
    pub screen_rect: RECT,
    pub tex_width: u32,
    pub tex_height: u32,
    pub pixels_bgra: Vec<u8>,
}

struct OwnedMemSurface {
    hdc: HDC,
    hbmp: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl OwnedMemSurface {
    unsafe fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let hdc = CreateCompatibleDC(screen_dc);
        let _ = ReleaseDC(None, screen_dc);
        if hdc.is_invalid() {
            return None;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut raw_bits: *mut c_void = ptr::null_mut();
        let hbmp = match CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut raw_bits, None, 0) {
            Ok(h) if !h.is_invalid() && !raw_bits.is_null() => h,
            _ => {
                let _ = DeleteDC(hdc);
                return None;
            }
        };

        let old_obj = SelectObject(hdc, hbmp);
        let bytes = (width as usize) * (height as usize) * 4;
        ptr::write_bytes(raw_bits, 0, bytes);

        Some(Self {
            hdc,
            hbmp,
            old_obj,
            bits: raw_bits as *mut u8,
            width,
            height,
        })
    }

    unsafe fn slice(&self) -> &[u8] {
        let len = (self.width as usize) * (self.height as usize) * 4;
        std::slice::from_raw_parts(self.bits, len)
    }
}

impl Drop for OwnedMemSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.old_obj.is_invalid() {
                let _ = SelectObject(self.hdc, self.old_obj);
            }
            if !self.hbmp.is_invalid() {
                let _ = DeleteObject(self.hbmp);
            }
            if !self.hdc.is_invalid() {
                let _ = DeleteDC(self.hdc);
            }
        }
    }
}

pub fn query_visible_window_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut rect = RECT::default();
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        );
        if hr.is_err() && GetWindowRect(hwnd, &mut rect).is_err() {
            return None;
        }
        if rect.right <= rect.left || rect.bottom <= rect.top || rect.left <= -30_000 {
            return None;
        }
        Some(rect)
    }
}

pub fn query_normal_window_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut wp = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if GetWindowPlacement(hwnd, &mut wp).is_ok() {
            let rc = wp.rcNormalPosition;
            if rc.right > rc.left && rc.bottom > rc.top {
                return Some(rc);
            }
        }
        query_visible_window_rect(hwnd)
    }
}

pub fn is_window_capturable(hwnd: HWND) -> bool {
    unsafe {
        if hwnd.0.is_null()
            || !IsWindow(hwnd).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
        {
            return false;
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
            return false;
        }
        query_visible_window_rect(hwnd).is_some()
    }
}

/// Captures a live window via `PrintWindow(..., PW_RENDERFULLCONTENT)` and normalizes
/// premultiplied BGRA alpha cleanly for both DWM and classic GDI apps.
pub fn capture_window_snapshot(hwnd: HWND) -> Option<WindowSnapshot> {
    if !is_window_capturable(hwnd) {
        return None;
    }

    let visible_rect = query_visible_window_rect(hwnd)?;
    let mut win_rect = RECT::default();
    unsafe {
        if GetWindowRect(hwnd, &mut win_rect).is_err() {
            win_rect = visible_rect;
        }
    }

    let raw_w = (win_rect.right - win_rect.left).max(1) as u32;
    let raw_h = (win_rect.bottom - win_rect.top).max(1) as u32;
    if raw_w < 16 || raw_h < 16 {
        return None;
    }

    let (crop_x, crop_y, crop_w, crop_h) = compute_visible_crop(win_rect, visible_rect, raw_w, raw_h);
    let surface = unsafe { OwnedMemSurface::new(raw_w as i32, raw_h as i32)? };

    let pw_ok = unsafe {
        PrintWindow(hwnd, surface.hdc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool()
    };
    let mut from_screen = false;
    let mut captured_ok = pw_ok && has_any_nonzero_pixel(unsafe { surface.slice() });

    // UIPI blocks PrintWindow on elevated apps (e.g. Task Manager). When in foreground, capture
    // the composited desktop region directly via BitBlt so Genie animations still have crisp frames.
    if !captured_ok && unsafe { GetForegroundWindow() } == hwnd {
        unsafe {
            let screen_dc = GetDC(None);
            if !screen_dc.is_invalid() {
                if BitBlt(
                    surface.hdc,
                    crop_x as i32,
                    crop_y as i32,
                    crop_w as i32,
                    crop_h as i32,
                    screen_dc,
                    visible_rect.left,
                    visible_rect.top,
                    SRCCOPY,
                )
                .is_ok()
                {
                    captured_ok = true;
                    from_screen = true;
                }
                let _ = ReleaseDC(None, screen_dc);
            }
        }
    }

    if !captured_ok {
        return None;
    }

    let src = unsafe { surface.slice() };
    let (tex_w, tex_h, pixels_bgra) =
        crop_and_normalize_bgra(src, raw_w, crop_x, crop_y, crop_w, crop_h, from_screen);

    if tex_w == 0 || tex_h == 0 {
        return None;
    }

    Some(WindowSnapshot {
        hwnd_raw: hwnd.0 as isize,
        screen_rect: visible_rect,
        tex_width: tex_w,
        tex_height: tex_h,
        pixels_bgra,
    })
}

fn compute_visible_crop(
    win_rect: RECT,
    visible_rect: RECT,
    raw_w: u32,
    raw_h: u32,
) -> (u32, u32, u32, u32) {
    let left_off = (visible_rect.left - win_rect.left).max(0) as u32;
    let top_off = (visible_rect.top - win_rect.top).max(0) as u32;
    let vis_w = (visible_rect.right - visible_rect.left).max(1) as u32;
    let vis_h = (visible_rect.bottom - visible_rect.top).max(1) as u32;

    let crop_x = left_off.min(raw_w.saturating_sub(1));
    let crop_y = top_off.min(raw_h.saturating_sub(1));
    let crop_w = vis_w.min(raw_w - crop_x).max(1);
    let crop_h = vis_h.min(raw_h - crop_y).max(1);
    (crop_x, crop_y, crop_w, crop_h)
}

fn has_any_nonzero_pixel(bgra: &[u8]) -> bool {
    bgra.chunks_exact(4)
        .step_by(17)
        .any(|p| (p[0] | p[1] | p[2] | p[3]) != 0)
}

/// Crops to visible window bounds, downscales if wider/taller than `MAX_CAPTURE_DIM_PX`,
/// and repairs GDI-painted zero-alpha pixels so premultiplied rendering never turns opaque chrome invisible.
fn crop_and_normalize_bgra(
    src: &[u8],
    src_stride_px: u32,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    force_all_opaque: bool,
) -> (u32, u32, Vec<u8>) {
    let max_side = crop_w.max(crop_h).max(1);
    let (out_w, out_h) = if max_side > MAX_CAPTURE_DIM_PX {
        let scale = MAX_CAPTURE_DIM_PX as f32 / max_side as f32;
        (
            ((crop_w as f32 * scale).round() as u32).max(1),
            ((crop_h as f32 * scale).round() as u32).max(1),
        )
    } else {
        (crop_w, crop_h)
    };

    // Sample interior center to check whether PrintWindow emitted pure GDI alpha (0x00).
    let cx = crop_x + crop_w / 2;
    let cy = crop_y + crop_h / 2;
    let center_idx = ((cy * src_stride_px + cx) as usize) * 4;
    let force_opaque_interior = force_all_opaque
        || src
            .get(center_idx + 3)
            .map(|&a| a == 0)
            .unwrap_or(false);

    let mut out = vec![0u8; (out_w * out_h * 4) as usize];
    let sx_lut: Vec<usize> = (0..out_w)
        .map(|x| (crop_x as usize + ((x as u64 * crop_w as u64) / out_w as u64) as usize) * 4)
        .collect();
    let stride_bytes = (src_stride_px as usize) * 4;

    for (y, out_row) in out.chunks_exact_mut((out_w * 4) as usize).enumerate() {
        let sy = crop_y as usize + ((y as u64 * crop_h as u64) / out_h as u64) as usize;
        let row_base = sy * stride_bytes;
        for (dst_px, &sx_off) in out_row.chunks_exact_mut(4).zip(sx_lut.iter()) {
            let si = row_base + sx_off;
            let b = src[si];
            let g = src[si + 1];
            let r = src[si + 2];
            let mut a = if force_all_opaque { 255 } else { src[si + 3] };

            if a == 0 && (force_opaque_interior || (b | g | r) != 0) {
                a = 255;
            }

            // Ensure premultiplied invariant (rgb <= a) for DXGI_ALPHA_MODE_PREMULTIPLIED.
            dst_px[0] = b.min(a);
            dst_px[1] = g.min(a);
            dst_px[2] = r.min(a);
            dst_px[3] = a;
        }
    }

    (out_w, out_h, out)
}

/// Bounded LRU snapshot cache so external title-bar minimizes (which may already hide the window
/// by the time `EVENT_SYSTEM_MINIMIZESTART` arrives) still have a recent crisp frame & bounds.
pub struct WindowSnapshotCache {
    entries: VecDeque<WindowSnapshot>,
    max_entries: usize,
}

impl WindowSnapshotCache {
    pub fn new() -> Self {
        Self::with_capacity(MAX_CACHED_SNAPSHOTS)
    }

    pub fn with_capacity(max_entries: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(max_entries),
            max_entries: max_entries.max(1),
        }
    }

    pub fn insert(&mut self, snapshot: WindowSnapshot) {
        self.entries.retain(|e| e.hwnd_raw != snapshot.hwnd_raw);
        while self.entries.len() >= self.max_entries {
            self.entries.pop_front();
        }
        self.entries.push_back(snapshot);
    }

    pub fn get(&self, hwnd_raw: isize) -> Option<&WindowSnapshot> {
        self.entries.iter().rev().find(|e| e.hwnd_raw == hwnd_raw)
    }

    pub fn get_or_capture(&mut self, hwnd: HWND) -> Option<WindowSnapshot> {
        if let Some(fresh) = capture_window_snapshot(hwnd) {
            self.insert(fresh.clone());
            return Some(fresh);
        }
        self.get(hwnd.0 as isize).cloned()
    }

    pub fn prune_closed(&mut self) {
        self.entries.retain(|e| {
            let hwnd = HWND(e.hwnd_raw as *mut c_void);
            unsafe { !hwnd.0.is_null() && IsWindow(hwnd).as_bool() }
        });
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_dummy_snap(hwnd_raw: isize) -> WindowSnapshot {
        WindowSnapshot {
            hwnd_raw,
            screen_rect: RECT {
                left: 0,
                top: 0,
                right: 100,
                bottom: 100,
            },
            tex_width: 2,
            tex_height: 2,
            pixels_bgra: vec![255; 16],
        }
    }

    #[test]
    fn snapshot_cache_evicts_oldest_above_capacity() {
        let mut cache = WindowSnapshotCache::with_capacity(3);
        cache.insert(mk_dummy_snap(1));
        cache.insert(mk_dummy_snap(2));
        cache.insert(mk_dummy_snap(3));
        cache.insert(mk_dummy_snap(4));

        assert_eq!(cache.len(), 3);
        assert!(cache.get(1).is_none());
        assert!(cache.get(2).is_some());
        assert!(cache.get(3).is_some());
        assert!(cache.get(4).is_some());

        // Reinserting hwnd 2 refreshes it in LRU order so 3 is evicted next.
        cache.insert(mk_dummy_snap(2));
        cache.insert(mk_dummy_snap(5));
        assert_eq!(cache.len(), 3);
        assert!(cache.get(3).is_none());
        assert!(cache.get(2).is_some());
    }

    #[test]
    fn normalizes_gdi_zero_alpha_without_breaking_transparent_corners() {
        // 3x1 image: center pixel has alpha = 255 (DWM window), left corner has 0,0,0,0.
        let src = vec![
            0, 0, 0, 0,       // transparent corner
            40, 80, 120, 255, // opaque center
            10, 20, 30, 0,    // GDI non-black pixel with zero alpha
        ];
        let (w, h, out) = crop_and_normalize_bgra(&src, 3, 0, 0, 3, 1, false);
        assert_eq!((w, h), (3, 1));
        assert_eq!(out[3], 0);
        assert_eq!(out[7], 255);
        assert_eq!(&out[8..12], &[10, 20, 30, 255]);
    }
}
