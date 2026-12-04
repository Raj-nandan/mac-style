use std::path::Path;

use crate::dock::apps::ICON_PX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacUtilityIcon {
    StartMenu,
    TaskView,
    Downloads,
    RecycleBinEmpty,
    RecycleBinFull,
}

#[derive(Clone, Copy)]
struct Rgba(f32, f32, f32, f32);

impl Rgba {
    #[inline]
    const fn from_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self(
            r as f32 / 255.0,
            g as f32 / 255.0,
            b as f32 / 255.0,
            a as f32 / 255.0,
        )
    }
}

struct Canvas128 {
    size: u32,
    pixels: Vec<u8>,
}

impl Canvas128 {
    fn new(size: u32) -> Self {
        Self {
            size,
            pixels: vec![0u8; (size * size * 4) as usize],
        }
    }

    #[inline]
    fn blend_pixel(&mut self, x: u32, y: u32, src: Rgba, coverage: f32) {
        let a = (src.3 * coverage).clamp(0.0, 1.0);
        if a <= 0.001 {
            return;
        }
        let idx = ((y * self.size + x) * 4) as usize;
        let inv = 1.0 - a;

        // Stored pixels are premultiplied BGRA.
        let dst_b = self.pixels[idx] as f32 / 255.0;
        let dst_g = self.pixels[idx + 1] as f32 / 255.0;
        let dst_r = self.pixels[idx + 2] as f32 / 255.0;
        let dst_a = self.pixels[idx + 3] as f32 / 255.0;

        let out_b = src.2 * a + dst_b * inv;
        let out_g = src.1 * a + dst_g * inv;
        let out_r = src.0 * a + dst_r * inv;
        let out_a = (a + dst_a * inv).clamp(0.0, 1.0);

        // Enforce premultiplied invariant (rgb <= a).
        let a_u8 = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        self.pixels[idx] = ((out_b * 255.0).round().clamp(0.0, 255.0) as u8).min(a_u8);
        self.pixels[idx + 1] = ((out_g * 255.0).round().clamp(0.0, 255.0) as u8).min(a_u8);
        self.pixels[idx + 2] = ((out_r * 255.0).round().clamp(0.0, 255.0) as u8).min(a_u8);
        self.pixels[idx + 3] = a_u8;
    }

    fn fill_squircle_gradient(&mut self, top: Rgba, bot: Rgba) {
        let s = self.size as f32;
        let margin = s * 0.04;
        let l = margin;
        let t = margin;
        let r = s - margin;
        let b = s - margin;
        let rad = s * 0.24;

        for y in 0..self.size {
            let fy = y as f32 + 0.5;
            let ty = ((fy - t) / (b - t)).clamp(0.0, 1.0);
            let base_r = lerp(top.0, bot.0, ty);
            let base_g = lerp(top.1, bot.1, ty);
            let base_b = lerp(top.2, bot.2, ty);

            for x in 0..self.size {
                let fx = x as f32 + 0.5;
                let d = sd_rounded_rect(fx, fy, l, t, r, b, rad);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov <= 0.001 {
                    continue;
                }
                // Subtle top specular inner rim & bottom ambient shadow.
                let rim = if d > -2.4 && d < 0.0 {
                    if fy < (t + b) * 0.5 {
                        0.16 * (1.0 - ty * 2.0).max(0.0)
                    } else {
                        -0.12
                    }
                } else {
                    0.0
                };
                let col = Rgba(
                    (base_r + rim).clamp(0.0, 1.0),
                    (base_g + rim).clamp(0.0, 1.0),
                    (base_b + rim).clamp(0.0, 1.0),
                    1.0,
                );
                self.blend_pixel(x, y, col, cov);
            }
        }
    }

    fn fill_rounded_rect(&mut self, l: f32, t: f32, r: f32, b: f32, rad: f32, col: Rgba) {
        let min_x = (l - 2.0).floor().max(0.0) as u32;
        let max_x = (r + 2.0).ceil().min(self.size as f32) as u32;
        let min_y = (t - 2.0).floor().max(0.0) as u32;
        let max_y = (b + 2.0).ceil().min(self.size as f32) as u32;

        for y in min_y..max_y {
            let fy = y as f32 + 0.5;
            for x in min_x..max_x {
                let fx = x as f32 + 0.5;
                let d = sd_rounded_rect(fx, fy, l, t, r, b, rad);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    self.blend_pixel(x, y, col, cov);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, rad: f32, col: Rgba) {
        let min_x = (cx - rad - 2.0).floor().max(0.0) as u32;
        let max_x = (cx + rad + 2.0).ceil().min(self.size as f32) as u32;
        let min_y = (cy - rad - 2.0).floor().max(0.0) as u32;
        let max_y = (cy + rad + 2.0).ceil().min(self.size as f32) as u32;

        for y in min_y..max_y {
            let fy = y as f32 + 0.5;
            for x in min_x..max_x {
                let fx = x as f32 + 0.5;
                let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt() - rad;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    self.blend_pixel(x, y, col, cov);
                }
            }
        }
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, rad: f32, thickness: f32, col: Rgba) {
        let half = thickness * 0.5;
        let outer = rad + half + 2.0;
        let min_x = (cx - outer).floor().max(0.0) as u32;
        let max_x = (cx + outer).ceil().min(self.size as f32) as u32;
        let min_y = (cy - outer).floor().max(0.0) as u32;
        let max_y = (cy + outer).ceil().min(self.size as f32) as u32;

        for y in min_y..max_y {
            let fy = y as f32 + 0.5;
            for x in min_x..max_x {
                let fx = x as f32 + 0.5;
                let d = (((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt() - rad).abs() - half;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    self.blend_pixel(x, y, col, cov);
                }
            }
        }
    }

    fn stroke_capsule(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rad: f32, col: Rgba) {
        let min_x = (x0.min(x1) - rad - 2.0).floor().max(0.0) as u32;
        let max_x = (x0.max(x1) + rad + 2.0).ceil().min(self.size as f32) as u32;
        let min_y = (y0.min(y1) - rad - 2.0).floor().max(0.0) as u32;
        let max_y = (y0.max(y1) + rad + 2.0).ceil().min(self.size as f32) as u32;

        for y in min_y..max_y {
            let fy = y as f32 + 0.5;
            for x in min_x..max_x {
                let fx = x as f32 + 0.5;
                let d = sd_segment(fx, fy, x0, y0, x1, y1) - rad;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    self.blend_pixel(x, y, col, cov);
                }
            }
        }
    }
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn sd_rounded_rect(px: f32, py: f32, l: f32, t: f32, r: f32, b: f32, rad: f32) -> f32 {
    let cx = (l + r) * 0.5;
    let cy = (t + b) * 0.5;
    let hx = ((r - l) * 0.5 - rad).max(0.0);
    let hy = ((b - t) * 0.5 - rad).max(0.0);
    let dx = (px - cx).abs() - hx;
    let dy = (py - cy).abs() - hy;
    (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.max(dy).min(0.0) - rad
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let denom = (vx * vx + vy * vy).max(1e-6);
    let t = ((wx * vx + wy * vy) / denom).clamp(0.0, 1.0);
    let dx = px - (ax + t * vx);
    let dy = py - (ay + t * vy);
    (dx * dx + dy * dy).sqrt()
}

pub fn render_utility_icon_128(kind: MacUtilityIcon) -> Vec<u8> {
    match kind {
        MacUtilityIcon::StartMenu => draw_launcher_128(),
        MacUtilityIcon::TaskView => draw_spaces_128(),
        MacUtilityIcon::Downloads => draw_downloads_128(),
        MacUtilityIcon::RecycleBinEmpty => draw_trash_128(false),
        MacUtilityIcon::RecycleBinFull => draw_trash_128(true),
    }
}

pub fn render_builtin_app_icon_128(exe_path: Option<&Path>, aumid: Option<&str>) -> Option<Vec<u8>> {
    let stem = exe_path
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let aumid_lc = aumid.map(|a| a.to_ascii_lowercase()).unwrap_or_default();

    if stem == "explorer" {
        return Some(draw_file_companion_128());
    }
    if matches!(
        stem.as_str(),
        "windowsterminal" | "wt" | "cmd" | "powershell" | "pwsh"
    ) || aumid_lc.contains("windowsterminal")
    {
        return Some(draw_terminal_128());
    }
    if matches!(stem.as_str(), "systemsettings" | "control")
        || aumid_lc.contains("immersivecontrolpanel")
    {
        return Some(draw_settings_128());
    }
    if stem == "taskmgr" {
        return Some(draw_activity_monitor_128());
    }
    if stem == "notepad" || aumid_lc.contains("windowsnotepad") {
        return Some(draw_notepad_128());
    }
    if matches!(stem.as_str(), "calculatorapp" | "calc") || aumid_lc.contains("windowscalculator") {
        return Some(draw_calculator_128());
    }
    None
}

fn draw_launcher_128() -> Vec<u8> {
    let mut c = Canvas128::new(ICON_PX);
    c.fill_squircle_gradient(
        Rgba::from_u8(54, 78, 152, 255),
        Rgba::from_u8(24, 30, 68, 255),
    );

    let tiles = [
        Rgba::from_u8(255, 107, 107, 255),
        Rgba::from_u8(255, 193, 69, 255),
        Rgba::from_u8(72, 219, 149, 255),
        Rgba::from_u8(84, 180, 255, 255),
        Rgba::from_u8(248, 250, 255, 240),
        Rgba::from_u8(168, 130, 255, 255),
        Rgba::from_u8(255, 132, 184, 255),
        Rgba::from_u8(72, 219, 251, 255),
        Rgba::from_u8(255, 165, 82, 255),
    ];

    let start = 28.0;
    let step = 26.0;
    let size = 19.0;
    for row in 0..3 {
        for col in 0..3 {
            let l = start + col as f32 * step;
            let t = start + row as f32 * step;
            c.fill_rounded_rect(l, t, l + size, t + size, 5.2, tiles[row * 3 + col]);
        }
    }
    c.pixels
}

fn draw_spaces_128() -> Vec<u8> {
    let mut c = Canvas128::new(ICON_PX);
    c.fill_squircle_gradient(
        Rgba::from_u8(36, 72, 118, 255),
        Rgba::from_u8(16, 28, 52, 255),
    );

    // Back space cards.
    c.fill_rounded_rect(20.0, 32.0, 74.0, 70.0, 9.0, Rgba::from_u8(62, 178, 224, 220));
    c.fill_rounded_rect(54.0, 26.0, 108.0, 64.0, 9.0, Rgba::from_u8(146, 128, 255, 220));

    // Foreground active space card with subtle top bar dots.
    c.fill_rounded_rect(30.0, 52.0, 98.0, 100.0, 10.0, Rgba::from_u8(242, 246, 255, 245));
    c.fill_rounded_rect(30.0, 52.0, 98.0, 64.0, 8.0, Rgba::from_u8(216, 226, 244, 255));
    c.fill_circle(40.0, 58.0, 2.5, Rgba::from_u8(255, 95, 86, 255));
    c.fill_circle(48.0, 58.0, 2.5, Rgba::from_u8(255, 189, 46, 255));
    c.fill_circle(56.0, 58.0, 2.5, Rgba::from_u8(39, 201, 63, 255));
    c.pixels
}

fn draw_downloads_128() -> Vec<u8> {
    let mut c = Canvas128::new(ICON_PX);
    c.fill_squircle_gradient(
        Rgba::from_u8(64, 196, 255, 255),
        Rgba::from_u8(20, 104, 246, 255),
    );

    c.fill_circle(64.0, 64.0, 35.0, Rgba::from_u8(255, 255, 255, 48));
    c.stroke_circle(64.0, 64.0, 35.0, 4.5, Rgba::from_u8(255, 255, 255, 235));

    let white = Rgba::from_u8(255, 255, 255, 250);
    c.stroke_capsule(64.0, 42.0, 64.0, 78.0, 4.2, white);
    c.stroke_capsule(47.0, 63.0, 64.0, 80.0, 4.2, white);
    c.stroke_capsule(81.0, 63.0, 64.0, 80.0, 4.2, white);
    c.pixels
}

fn draw_trash_128(full: bool) -> Vec<u8> {
    let mut c = Canvas128::new(ICON_PX);
    c.fill_squircle_gradient(
        Rgba::from_u8(224, 230, 238, 255),
        Rgba::from_u8(146, 156, 170, 255),
    );

    if full {
        // Neat crisp paper sheets peeking above rim.
        c.fill_rounded_rect(42.0, 20.0, 72.0, 54.0, 4.0, Rgba::from_u8(255, 255, 255, 245));
        c.fill_rounded_rect(54.0, 24.0, 86.0, 54.0, 4.0, Rgba::from_u8(236, 243, 255, 245));
    }

    // Handle + lid.
    c.fill_rounded_rect(52.0, 25.0, 76.0, 34.0, 4.0, Rgba::from_u8(78, 86, 98, 240));
    c.fill_rounded_rect(30.0, 32.0, 98.0, 42.0, 5.0, Rgba::from_u8(54, 60, 70, 250));

    // Metallic body + vertical ribs.
    c.fill_rounded_rect(35.0, 45.0, 93.0, 102.0, 9.0, Rgba::from_u8(62, 68, 80, 250));
    let rib = Rgba::from_u8(216, 224, 234, 185);
    c.stroke_capsule(49.0, 56.0, 50.0, 91.0, 2.8, rib);
    c.stroke_capsule(64.0, 56.0, 64.0, 91.0, 2.8, rib);
    c.stroke_capsule(79.0, 56.0, 78.0, 91.0, 2.8, rib);
    c.pixels
}

fn draw_file_companion_128() -> Vec<u8> {
    let mut c = Canvas128::new(ICON_PX);
    // Two-tone split sapphire-blue & crisp ice-white face companion (original procedural art).
    let s = c.size as f32;
    let margin = s * 0.04;
    let l = margin;
    let t = margin;
    let r = s - margin;
    let b = s - margin;
    let rad = s * 0.24;

    for y in 0..c.size {
        let fy = y as f32 + 0.5;
        let ty = ((fy - t) / (b - t)).clamp(0.0, 1.0);
        // Gentle S-curve divider near center-right.
        let split_x = 67.0 - (fy - 64.0) * 0.08 - ((ty * std::f32::consts::PI).sin() * 6.0);

        for x in 0..c.size {
            let fx = x as f32 + 0.5;
            let d = sd_rounded_rect(fx, fy, l, t, r, b, rad);
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov <= 0.001 {
                continue;
            }
            let right_side = ((fx - split_x) + 0.5).clamp(0.0, 1.0);
            let left_col = (
                lerp(0.28, 0.09, ty),
                lerp(0.76, 0.50, ty),
                lerp(1.00, 0.96, ty),
            );
            let right_col = (
                lerp(0.95, 0.84, ty),
                lerp(0.98, 0.90, ty),
                lerp(1.00, 0.97, ty),
            );
            let rim = if d > -2.4 && d < 0.0 && fy < (t + b) * 0.5 {
                0.10 * (1.0 - ty * 2.0).max(0.0)
            } else {
                0.0
            };
            let col = Rgba(
                (lerp(left_col.0, right_col.0, right_side) + rim).clamp(0.0, 1.0),
                (lerp(left_col.1, right_col.1, right_side) + rim).clamp(0.0, 1.0),
                (lerp(left_col.2, right_col.2, right_side) + rim).clamp(0.0, 1.0),
                1.0,
            );
            c.blend_pixel(x, y, col, cov);
        }
    }

    let ink = Rgba::from_u8(20, 34, 58, 240);
    // Crisp eye pills.
    c.stroke_capsule(41.0, 42.0, 41.0, 54.0, 3.3, ink);
    c.stroke_capsule(87.0, 42.0, 87.0, 54.0, 3.3, ink);

    // Gentle friendly smile curve across lower half.
    for step in 0..24 {
        let a0 = 0.20 * std::f32::consts::PI + (step as f32 / 24.0) * 0.60 * std::f32::consts::PI;
        let a1 = 0.20 * std::f32::consts::PI + ((step + 1) as f32 / 24.0) * 0.60 * std::f32::consts::PI;
        let cx = 64.0;
        let cy = 54.0;
        let rad = 34.0;
        c.stroke_capsule(
            cx + a0.cos() * rad,
            cy + a0.sin() * rad,
            cx + a1.cos() * rad,
            cy + a1.sin() * rad,
            3.0,
            ink,
        );
    }
    c.pixels
}

fn draw_terminal_128() -> Vec<u8> {
    let mut c = Canvas128::new(ICON_PX);
    c.fill_squircle_gradient(
        Rgba::from_u8(62, 68, 80, 255),
        Rgba::from_u8(24, 27, 34, 255),
    );
    c.fill_rounded_rect(14.0, 14.0, 114.0, 114.0, 20.0, Rgba::from_u8(16, 18, 24, 245));

    let prompt = Rgba::from_u8(74, 232, 160, 255);
    c.stroke_capsule(33.0, 41.0, 53.0, 55.0, 3.8, prompt);
    c.stroke_capsule(53.0, 55.0, 33.0, 69.0, 3.8, prompt);
    c.stroke_capsule(58.0, 74.0, 84.0, 74.0, 3.8, Rgba::from_u8(236, 244, 255, 245));
    c.pixels
}

fn draw_settings_128() -> Vec<u8> {
    let mut c = Canvas128::new(ICON_PX);
    c.fill_squircle_gradient(
        Rgba::from_u8(198, 206, 218, 255),
        Rgba::from_u8(108, 118, 134, 255),
    );
    c.fill_circle(64.0, 64.0, 39.0, Rgba::from_u8(38, 44, 56, 245));
    let steel = Rgba::from_u8(226, 232, 242, 245);
    for i in 0..8 {
        let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
        let (sa, ca) = ang.sin_cos();
        c.stroke_capsule(
            64.0 + ca * 20.0,
            64.0 + sa * 20.0,
            64.0 + ca * 31.0,
            64.0 + sa * 31.0,
            4.6,
            steel,
        );
    }
    c.stroke_circle(64.0, 64.0, 20.0, 9.0, steel);
    c.fill_circle(64.0, 64.0, 9.5, Rgba::from_u8(48, 54, 66, 255));
    c.pixels
}

fn draw_activity_monitor_128() -> Vec<u8> {
    let mut c = Canvas128::new(ICON_PX);
    c.fill_squircle_gradient(
        Rgba::from_u8(34, 48, 66, 255),
        Rgba::from_u8(14, 20, 30, 255),
    );
    c.fill_rounded_rect(15.0, 18.0, 113.0, 110.0, 18.0, Rgba::from_u8(12, 18, 26, 245));
    let grid = Rgba::from_u8(80, 160, 210, 45);
    for gy in [38.0, 64.0, 90.0] {
        c.stroke_capsule(22.0, gy, 106.0, gy, 0.8, grid);
    }
    let pulse = Rgba::from_u8(68, 224, 248, 255);
    let pts = [
        (22.0, 68.0),
        (42.0, 68.0),
        (51.0, 44.0),
        (61.0, 88.0),
        (72.0, 36.0),
        (82.0, 76.0),
        (90.0, 64.0),
        (106.0, 64.0),
    ];
    for w in pts.windows(2) {
        c.stroke_capsule(w[0].0, w[0].1, w[1].0, w[1].1, 3.0, pulse);
    }
    c.pixels
}

fn draw_notepad_128() -> Vec<u8> {
    let mut c = Canvas128::new(ICON_PX);
    c.fill_squircle_gradient(
        Rgba::from_u8(255, 250, 236, 255),
        Rgba::from_u8(236, 226, 202, 255),
    );
    c.fill_rounded_rect(12.0, 10.0, 116.0, 34.0, 14.0, Rgba::from_u8(242, 174, 46, 255));
    let line = Rgba::from_u8(190, 176, 146, 170);
    for ly in [50.0, 66.0, 82.0, 98.0] {
        c.stroke_capsule(24.0, ly, 104.0, ly, 1.5, line);
    }
    c.pixels
}

fn draw_calculator_128() -> Vec<u8> {
    let mut c = Canvas128::new(ICON_PX);
    c.fill_squircle_gradient(
        Rgba::from_u8(62, 66, 76, 255),
        Rgba::from_u8(28, 31, 38, 255),
    );
    c.fill_rounded_rect(22.0, 20.0, 106.0, 42.0, 8.0, Rgba::from_u8(152, 174, 152, 235));
    let key = Rgba::from_u8(146, 152, 166, 230);
    for r in 0..3 {
        for col in 0..3 {
            c.fill_circle(35.0 + col as f32 * 22.0, 58.0 + r as f32 * 20.0, 7.5, key);
        }
    }
    c.fill_rounded_rect(89.0, 50.0, 105.0, 106.0, 8.0, Rgba::from_u8(255, 159, 10, 255));
    c.pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_valid_pbgra_128(buf: &[u8]) {
        assert_eq!(buf.len(), (ICON_PX * ICON_PX * 4) as usize);
        assert!(buf.chunks_exact(4).any(|p| p[3] == 255));
        assert!(buf.chunks_exact(4).any(|p| p == [0, 0, 0, 0]));
        assert!(buf
            .chunks_exact(4)
            .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
    }

    #[test]
    fn renders_valid_mac_utility_and_builtin_icons() {
        for kind in [
            MacUtilityIcon::StartMenu,
            MacUtilityIcon::TaskView,
            MacUtilityIcon::Downloads,
            MacUtilityIcon::RecycleBinEmpty,
            MacUtilityIcon::RecycleBinFull,
        ] {
            assert_valid_pbgra_128(&render_utility_icon_128(kind));
        }

        assert_ne!(
            render_utility_icon_128(MacUtilityIcon::RecycleBinEmpty),
            render_utility_icon_128(MacUtilityIcon::RecycleBinFull)
        );

        for exe in [
            Path::new(r"C:\Windows\explorer.exe"),
            Path::new(r"C:\Windows\System32\cmd.exe"),
            Path::new(r"C:\Windows\System32\Taskmgr.exe"),
            Path::new(r"C:\Windows\System32\notepad.exe"),
        ] {
            let icon = render_builtin_app_icon_128(Some(exe), None).expect("mapped builtin");
            assert_valid_pbgra_128(&icon);
        }

        assert!(render_builtin_app_icon_128(Some(Path::new(r"C:\chrome.exe")), None).is_none());
    }
}
