use windows::Win32::Foundation::RECT;

pub const GENIE_GRID_COLS: usize = 24;
pub const GENIE_GRID_ROWS: usize = 72;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenieDirection {
    Minimize,
    Restore,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct GenieVertex {
    /// Position in normalized overlay clip coordinates `[-1, 1]` (or pixel coords transformed by VS).
    pub pos: [f32; 2],
    pub uv: [f32; 2],
    pub alpha: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct GenieMeshParams {
    pub source_rect: RECT,
    pub target_rect: RECT,
    pub overlay_origin: (f32, f32),
    pub overlay_size: (f32, f32),
    pub direction: GenieDirection,
    pub raw_progress: f32,
}

#[inline]
fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = clamp01((x - edge0) / (edge1 - edge0));
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn ease_in_out_sine(x: f32) -> f32 {
    let t = clamp01(x);
    0.5 * (1.0 - (std::f32::consts::PI * t).cos())
}

#[inline]
fn ease_in_out_genie(x: f32) -> f32 {
    let s = ease_in_out_sine(x);
    let sm = smoothstep(0.0, 1.0, x);
    lerp(s, sm, 0.35)
}

#[inline]
fn ease_out_genie(x: f32) -> f32 {
    let t = clamp01(x);
    let inv = 1.0 - t;
    1.0 - inv * inv * (0.45 + 0.55 * inv)
}

#[inline]
fn cosine_s_curve(u: f32) -> f32 {
    let t = clamp01(u);
    0.5 * (1.0 - (std::f32::consts::PI * t).cos())
}

/// Evaluates horizontal `(left_x, right_x)`, screen `y`, and `alpha` in physical pixels
/// for normalized source row `v` in `[0.0, 1.0]` at effective minimize progress `t` in `[0.0, 1.0]`.
pub fn eval_genie_row(
    source_rect: RECT,
    target_rect: RECT,
    v: f32,
    t: f32,
) -> (f32, f32, f32, f32) {
    let sl = source_rect.left as f32;
    let st = source_rect.top as f32;
    let sr = source_rect.right as f32;
    let sb = source_rect.bottom as f32;

    let dl = target_rect.left as f32;
    let dt = target_rect.top as f32;
    let dr = target_rect.right as f32;
    let db = target_rect.bottom as f32;

    let t = clamp01(t);
    let v = clamp01(v);

    // Phase 1: Pull bottom corners into the dock icon horizontal span smoothly.
    let pinch_global = smoothstep(0.0, 0.44, t);
    // Phase 2: Slide rows vertically into the dock icon rect.
    let bot_slide = smoothstep(0.05, 0.56, t);
    let top_slide = smoothstep(0.24, 0.98, t);
    let tuck_end = smoothstep(0.84, 1.0, t);

    let y_bot = lerp(sb, db, bot_slide);
    let y_top = lerp(st, lerp(dt, db, tuck_end), top_slide);

    // Slight downward gravity bias makes upper regions stretch gracefully as they follow.
    let v_exp = lerp(1.0, 1.18, smoothstep(0.15, 0.88, t));
    let v_warped = v.powf(v_exp);
    let y = lerp(y_top, y_bot, v_warped);

    // Cosine S-curve funnel walls spanning from source top (st) down to dock icon top (dt).
    let funnel_span = (dt - st).abs().max(32.0);
    let h_norm = if dt >= st {
        clamp01((y - st) / funnel_span)
    } else {
        v
    };
    let s_curve_h = cosine_s_curve(h_norm);
    let top_pinch = smoothstep(0.52, 1.0, t);
    let row_pinch = lerp(top_pinch, 1.0, s_curve_h) * pinch_global;

    let left_x = lerp(sl, dl, row_pinch);
    let right_x = lerp(sr, dr, row_pinch);

    let alpha = 1.0 - 0.84 * smoothstep(0.76, 1.0, t);
    (left_x, right_x, y, alpha)
}

pub fn build_genie_index_buffer() -> Vec<u16> {
    let cols = GENIE_GRID_COLS;
    let rows = GENIE_GRID_ROWS;
    let stride = cols + 1;
    let mut indices = Vec::with_capacity(cols * rows * 6);
    for r in 0..rows {
        for c in 0..cols {
            let i0 = (r * stride + c) as u16;
            let i1 = i0 + 1;
            let i2 = ((r + 1) * stride + c) as u16;
            let i3 = i2 + 1;
            indices.push(i0);
            indices.push(i1);
            indices.push(i2);
            indices.push(i1);
            indices.push(i3);
            indices.push(i2);
        }
    }
    indices
}

pub fn write_genie_vertices(params: &GenieMeshParams, out: &mut Vec<GenieVertex>) {
    out.clear();
    let cols = GENIE_GRID_COLS;
    let rows = GENIE_GRID_ROWS;
    out.reserve((cols + 1) * (rows + 1));

    let effective_t = match params.direction {
        GenieDirection::Minimize => ease_in_out_genie(params.raw_progress),
        GenieDirection::Restore => 1.0 - ease_out_genie(params.raw_progress),
    };

    let ow = params.overlay_size.0.max(1.0);
    let oh = params.overlay_size.1.max(1.0);
    let ox = params.overlay_origin.0;
    let oy = params.overlay_origin.1;

    for r in 0..=rows {
        let v = (r as f32) / (rows as f32);
        let (lx, rx, py, alpha) =
            eval_genie_row(params.source_rect, params.target_rect, v, effective_t);
        let ndc_y = 1.0 - ((py - oy) / oh) * 2.0;

        for c in 0..=cols {
            let u = (c as f32) / (cols as f32);
            let px = lerp(lx, rx, u);
            let ndc_x = ((px - ox) / ow) * 2.0 - 1.0;

            out.push(GenieVertex {
                pos: [ndc_x, ndc_y],
                uv: [u, v],
                alpha,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_rects() -> (RECT, RECT) {
        let src = RECT {
            left: 200,
            top: 100,
            right: 1200,
            bottom: 800,
        };
        let dst = RECT {
            left: 880,
            top: 980,
            right: 928,
            bottom: 1028,
        };
        (src, dst)
    }

    #[test]
    fn genie_row_matches_source_at_zero_and_converges_in_target_at_one() {
        let (src, dst) = sample_rects();

        let (l0, r0, t0, a0) = eval_genie_row(src, dst, 0.0, 0.0);
        assert!((l0 - src.left as f32).abs() < 0.01);
        assert!((r0 - src.right as f32).abs() < 0.01);
        assert!((t0 - src.top as f32).abs() < 0.01);
        assert!((a0 - 1.0).abs() < 0.01);

        let (lb0, rb0, b0, _) = eval_genie_row(src, dst, 1.0, 0.0);
        assert!((lb0 - src.left as f32).abs() < 0.01);
        assert!((rb0 - src.right as f32).abs() < 0.01);
        assert!((b0 - src.bottom as f32).abs() < 0.01);

        for row in [0.0_f32, 0.5, 1.0] {
            let (l1, r1, y1, _) = eval_genie_row(src, dst, row, 1.0);
            assert!((l1 - dst.left as f32).abs() < 0.01);
            assert!((r1 - dst.right as f32).abs() < 0.01);
            assert!(
                y1 >= dst.top as f32 - 0.1 && y1 <= dst.bottom as f32 + 0.1,
                "row {row} y={y1} outside target [{}, {}]",
                dst.top,
                dst.bottom
            );
        }
    }

    #[test]
    fn restore_mirrors_minimize_endpoints() {
        let (src, dst) = sample_rects();
        let mut verts_min = Vec::new();
        let mut verts_res = Vec::new();

        write_genie_vertices(
            &GenieMeshParams {
                source_rect: src,
                target_rect: dst,
                overlay_origin: (0.0, 0.0),
                overlay_size: (1920.0, 1080.0),
                direction: GenieDirection::Minimize,
                raw_progress: 0.0,
            },
            &mut verts_min,
        );
        write_genie_vertices(
            &GenieMeshParams {
                source_rect: src,
                target_rect: dst,
                overlay_origin: (0.0, 0.0),
                overlay_size: (1920.0, 1080.0),
                direction: GenieDirection::Restore,
                raw_progress: 1.0,
            },
            &mut verts_res,
        );

        assert_eq!(verts_min.len(), (GENIE_GRID_COLS + 1) * (GENIE_GRID_ROWS + 1));
        assert_eq!(verts_min.len(), verts_res.len());
        for (a, b) in verts_min.iter().zip(verts_res.iter()) {
            assert!((a.pos[0] - b.pos[0]).abs() < 0.001);
            assert!((a.pos[1] - b.pos[1]).abs() < 0.001);
            assert!(a.pos[0].is_finite() && a.pos[1].is_finite());
        }
    }

    #[test]
    fn index_buffer_matches_grid_triangle_count() {
        let indices = build_genie_index_buffer();
        assert_eq!(indices.len(), GENIE_GRID_COLS * GENIE_GRID_ROWS * 6);
        let max_v = ((GENIE_GRID_COLS + 1) * (GENIE_GRID_ROWS + 1)) as u16;
        assert!(indices.iter().all(|&i| i < max_v));
    }
}
