//! `#![no_std]` top-left fill-rule 2D textured triangle rasterizer outputting to [`vecanim::Surface`].

use vecanim::Surface;
use vecanim_ir::{IrBlendMode, IrRigMaskMode};

use crate::texture::{
    TextureFilter, TextureView, sample_alpha_bilinear_texel_coords, sample_alpha_nearest_q16,
    sample_premul_bilinear_texel_coords, sample_premul_nearest_q16,
};

/// Parameters controlling rasterization of one deformed 2D textured triangle mesh.
#[derive(Clone, Copy, Debug)]
pub struct MeshDrawParams<'a> {
    /// Borrowed texture view sampled by triangle UVs.
    pub texture: TextureView<'a>,
    /// Texture sampling filter (`Nearest`, `Bilinear`, or `BilinearFast`).
    pub filter: TextureFilter,
    /// Node opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Multiplicative RGB tint `[r, g, b]` in `0.0..=1.0`.
    pub tint: [f32; 3],
    /// Screen/additive RGB tint `[r, g, b]` in `0.0..=1.0`.
    pub screen_tint: [f32; 3],
    /// Compositing blend mode (`Normal`, `Multiply`, `Additive`, `Screen`, `ClipToLower`).
    pub blend_mode: IrBlendMode,
    /// Optional surface-sized alpha clip mask (`width * height` bytes) and its polarity.
    pub clip_mask: Option<(&'a [u8], IrRigMaskMode)>,
}

/// Scoped sub-rectangle alpha clip mask covering `[x0..x0+width) x [y0..y0+height)`.
#[derive(Clone, Copy)]
pub(crate) struct ScopedClipMask<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) x0: i32,
    pub(crate) y0: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) mode: IrRigMaskMode,
}

const SUBPIXEL_SHIFT: i32 = 4;
const SUBPIXEL_SCALE: f32 = (1 << SUBPIXEL_SHIFT) as f32;
const SUBPIXEL_HALF: i64 = 1 << (SUBPIXEL_SHIFT - 1);
const SUBPIXEL_STEP: i64 = 1 << SUBPIXEL_SHIFT;
const RGSS_MINIFY_THRESH_SQ: f32 = 1.65 * 1.65;

#[inline(always)]
fn to_subpixel(p: [f32; 2]) -> Option<[i64; 2]> {
    if !p[0].is_finite() || !p[1].is_finite() {
        return None;
    }
    let sx = p[0] * SUBPIXEL_SCALE;
    let sy = p[1] * SUBPIXEL_SCALE;
    if sx.abs() > 1e8 || sy.abs() > 1e8 {
        return None;
    }
    let rx = if sx >= 0.0 {
        (sx + 0.5) as i64
    } else {
        (sx - 0.5) as i64
    };
    let ry = if sy >= 0.0 {
        (sy + 0.5) as i64
    } else {
        (sy - 0.5) as i64
    };
    Some([rx, ry])
}

#[inline(always)]
fn edge_i64(a: [i64; 2], b: [i64; 2], p: [i64; 2]) -> i64 {
    (p[0] - a[0]) * (b[1] - a[1]) - (p[1] - a[1]) * (b[0] - a[0])
}

/// Top-left edge ownership rule for positively oriented triangles in Y-down screen space:
/// left edges go downward (`dy > 0`), top edges go leftward (`dy == 0 && dx < 0`).
#[inline(always)]
fn is_top_left_i64(a: [i64; 2], b: [i64; 2]) -> bool {
    let dy = b[1] - a[1];
    let dx = b[0] - a[0];
    dy > 0 || (dy == 0 && dx < 0)
}

#[inline(always)]
fn edge_i32(a: [i32; 2], b: [i32; 2], p: [i32; 2]) -> i32 {
    (p[0] - a[0]) * (b[1] - a[1]) - (p[1] - a[1]) * (b[0] - a[0])
}

#[inline(always)]
fn is_top_left_i32(a: [i32; 2], b: [i32; 2]) -> bool {
    let dy = b[1] - a[1];
    let dx = b[0] - a[0];
    dy > 0 || (dy == 0 && dx < 0)
}

#[inline(always)]
fn round_subpixel_i32(v: f32) -> i32 {
    let s = v * SUBPIXEL_SCALE;
    if s >= 0.0 {
        (s + 0.5) as i32
    } else {
        (s - 0.5) as i32
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn can_use_nearest_q16(
    filter: TextureFilter,
    tex: TextureView<'_>,
    u0: f32,
    v0_uv: f32,
    tw: f32,
    th: f32,
    dfx_dx: f32,
    dfy_dx: f32,
    dfx_dy: f32,
    dfy_dy: f32,
    max_dx: i32,
    max_dy: i32,
) -> bool {
    if filter != TextureFilter::Nearest || tex.width > 16_384 || tex.height > 16_384 {
        return false;
    }
    let dx_f = max_dx.max(0) as f32;
    let dy_f = max_dy.max(0) as f32;
    let max_tx = (u0 * tw).abs() + dfx_dx.abs() * dx_f + dfx_dy.abs() * dy_f;
    let max_ty = (v0_uv * th).abs() + dfy_dx.abs() * dx_f + dfy_dy.abs() * dy_f;
    max_tx < 16_384.0
        && max_ty < 16_384.0
        && dfx_dx.abs() < 4_096.0
        && dfy_dx.abs() < 4_096.0
        && dfx_dy.abs() < 4_096.0
        && dfy_dy.abs() < 4_096.0
}

struct TriSetup {
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
    origin_dx: i32,
    origin_dy: i32,
    tri_span_x: i32,
    tri_span_y: i32,
    a12: i64,
    b12: i64,
    a20: i64,
    b20: i64,
    a01: i64,
    b01: i64,
    w0_row: i64,
    w1_row: i64,
    w2_row: i64,
    u0: f32,
    v0_uv: f32,
    du_dx: f32,
    dv_dx: f32,
    du_dy: f32,
    dv_dy: f32,
}

/// Computes watertight 28.4 subpixel triangle edge setup clipped to `[clip_x0..=clip_x1, clip_y0..=clip_y1]`,
/// quantizing `v0..v2` in full-viewport coordinates before shifting by integer `vert_offset` so
/// subpixel rounding and UV origins are bit-invariant across arbitrary 2D tiles.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn setup_triangle(
    v0: [f32; 2],
    v1: [f32; 2],
    v2: [f32; 2],
    vert_offset: [i32; 2],
    uv0: [f32; 2],
    uv1: [f32; 2],
    uv2: [f32; 2],
    clip_x0: i32,
    clip_y0: i32,
    clip_x1: i32,
    clip_y1: i32,
) -> Option<TriSetup> {
    if !v0[0].is_finite()
        || !v0[1].is_finite()
        || !v1[0].is_finite()
        || !v1[1].is_finite()
        || !v2[0].is_finite()
        || !v2[1].is_finite()
    {
        return None;
    }

    let max_full = v0[0]
        .abs()
        .max(v0[1].abs())
        .max(v1[0].abs())
        .max(v1[1].abs())
        .max(v2[0].abs())
        .max(v2[1].abs());
    let max_off = vert_offset[0].unsigned_abs().max(vert_offset[1].unsigned_abs());
    let max_clip = clip_x0
        .unsigned_abs()
        .max(clip_y0.unsigned_abs())
        .max(clip_x1.unsigned_abs())
        .max(clip_y1.unsigned_abs());

    if max_full <= 16_384.0 && max_off <= 16_384 && max_clip <= 1_020 {
        let off_qx = vert_offset[0] << SUBPIXEL_SHIFT;
        let off_qy = vert_offset[1] << SUBPIXEL_SHIFT;
        let q0 = [
            round_subpixel_i32(v0[0]) - off_qx,
            round_subpixel_i32(v0[1]) - off_qy,
        ];
        let mut q1 = [
            round_subpixel_i32(v1[0]) - off_qx,
            round_subpixel_i32(v1[1]) - off_qy,
        ];
        let mut q2 = [
            round_subpixel_i32(v2[0]) - off_qx,
            round_subpixel_i32(v2[1]) - off_qy,
        ];
        let max_q = q0[0]
            .abs()
            .max(q0[1].abs())
            .max(q1[0].abs())
            .max(q1[1].abs())
            .max(q2[0].abs())
            .max(q2[1].abs());
        if max_q <= 16_320 {
            let t0 = uv0;
            let mut t1 = uv1;
            let mut t2 = uv2;

            let mut area_q = edge_i32(q0, q1, q2);
            if area_q == 0 {
                return None;
            }
            if area_q < 0 {
                core::mem::swap(&mut q1, &mut q2);
                core::mem::swap(&mut t1, &mut t2);
                area_q = -area_q;
            }

            let step32 = SUBPIXEL_STEP as i32;
            let tri_min_x = (q0[0].min(q1[0]).min(q2[0])) >> SUBPIXEL_SHIFT;
            let tri_max_x = ((q0[0].max(q1[0]).max(q2[0])) + (step32 - 1)) >> SUBPIXEL_SHIFT;
            let tri_min_y = (q0[1].min(q1[1]).min(q2[1])) >> SUBPIXEL_SHIFT;
            let tri_max_y = ((q0[1].max(q1[1]).max(q2[1])) + (step32 - 1)) >> SUBPIXEL_SHIFT;
            let min_x = tri_min_x.max(clip_x0);
            let max_x = tri_max_x.min(clip_x1);
            let min_y = tri_min_y.max(clip_y0);
            let max_y = tri_max_y.min(clip_y1);
            if min_x > max_x || min_y > max_y {
                return None;
            }

            let inv_area = 1.0 / (area_q as f32);
            let a12 = (q2[1] - q1[1]) * step32;
            let b12 = (q1[0] - q2[0]) * step32;
            let a20 = (q0[1] - q2[1]) * step32;
            let b20 = (q2[0] - q0[0]) * step32;
            let a01 = (q1[1] - q0[1]) * step32;
            let b01 = (q0[0] - q1[0]) * step32;

            let a12_f = a12 as f32;
            let a20_f = a20 as f32;
            let a01_f = a01 as f32;
            let b12_f = b12 as f32;
            let b20_f = b20 as f32;
            let b01_f = b01 as f32;

            let du_dx = (t0[0] * a12_f + t1[0] * a20_f + t2[0] * a01_f) * inv_area;
            let dv_dx = (t0[1] * a12_f + t1[1] * a20_f + t2[1] * a01_f) * inv_area;
            let du_dy = (t0[0] * b12_f + t1[0] * b20_f + t2[0] * b01_f) * inv_area;
            let dv_dy = (t0[1] * b12_f + t1[1] * b20_f + t2[1] * b01_f) * inv_area;

            let bias0 = if is_top_left_i32(q1, q2) { 0 } else { -1 };
            let bias1 = if is_top_left_i32(q2, q0) { 0 } else { -1 };
            let bias2 = if is_top_left_i32(q0, q1) { 0 } else { -1 };
            let origin_p = [
                tri_min_x * step32 + (SUBPIXEL_HALF as i32),
                tri_min_y * step32 + (SUBPIXEL_HALF as i32),
            ];
            let eo0 = edge_i32(q1, q2, origin_p);
            let eo1 = edge_i32(q2, q0, origin_p);
            let eo2 = edge_i32(q0, q1, origin_p);

            let l0_0 = (eo0 as f32) * inv_area;
            let l1_0 = (eo1 as f32) * inv_area;
            let l2_0 = (eo2 as f32) * inv_area;
            let u0 = t0[0] * l0_0 + t1[0] * l1_0 + t2[0] * l2_0;
            let v0_uv = t0[1] * l0_0 + t1[1] * l1_0 + t2[1] * l2_0;

            let start_p = [
                min_x * step32 + (SUBPIXEL_HALF as i32),
                min_y * step32 + (SUBPIXEL_HALF as i32),
            ];
            let e0 = edge_i32(q1, q2, start_p);
            let e1 = edge_i32(q2, q0, start_p);
            let e2 = edge_i32(q0, q1, start_p);

            return Some(TriSetup {
                min_x,
                max_x,
                min_y,
                max_y,
                origin_dx: min_x - tri_min_x,
                origin_dy: min_y - tri_min_y,
                tri_span_x: tri_max_x - tri_min_x,
                tri_span_y: tri_max_y - tri_min_y,
                a12: a12 as i64,
                b12: b12 as i64,
                a20: a20 as i64,
                b20: b20 as i64,
                a01: a01 as i64,
                b01: b01 as i64,
                w0_row: (e0 + bias0) as i64,
                w1_row: (e1 + bias1) as i64,
                w2_row: (e2 + bias2) as i64,
                u0,
                v0_uv,
                du_dx,
                dv_dx,
                du_dy,
                dv_dy,
            });
        }
    }

    let (Some(q0_f), Some(q1_f), Some(q2_f)) = (to_subpixel(v0), to_subpixel(v1), to_subpixel(v2)) else {
        return None;
    };
    let off_qx = i64::from(vert_offset[0]) * SUBPIXEL_STEP;
    let off_qy = i64::from(vert_offset[1]) * SUBPIXEL_STEP;
    let q0 = [q0_f[0] - off_qx, q0_f[1] - off_qy];
    let mut q1 = [q1_f[0] - off_qx, q1_f[1] - off_qy];
    let mut q2 = [q2_f[0] - off_qx, q2_f[1] - off_qy];
    let t0 = uv0;
    let mut t1 = uv1;
    let mut t2 = uv2;

    let mut area_q = edge_i64(q0, q1, q2);
    if area_q == 0 {
        return None;
    }
    if area_q < 0 {
        core::mem::swap(&mut q1, &mut q2);
        core::mem::swap(&mut t1, &mut t2);
        area_q = -area_q;
    }
    let tri_min_x_64 = (q0[0].min(q1[0]).min(q2[0])) >> SUBPIXEL_SHIFT;
    let tri_max_x_64 = ((q0[0].max(q1[0]).max(q2[0])) + (SUBPIXEL_STEP - 1)) >> SUBPIXEL_SHIFT;
    let tri_min_y_64 = (q0[1].min(q1[1]).min(q2[1])) >> SUBPIXEL_SHIFT;
    let tri_max_y_64 = ((q0[1].max(q1[1]).max(q2[1])) + (SUBPIXEL_STEP - 1)) >> SUBPIXEL_SHIFT;
    let min_x_64 = tri_min_x_64.max(i64::from(clip_x0));
    let max_x_64 = tri_max_x_64.min(i64::from(clip_x1));
    let min_y_64 = tri_min_y_64.max(i64::from(clip_y0));
    let max_y_64 = tri_max_y_64.min(i64::from(clip_y1));
    if min_x_64 > max_x_64 || min_y_64 > max_y_64 {
        return None;
    }
    let min_x = min_x_64 as i32;
    let max_x = max_x_64 as i32;
    let min_y = min_y_64 as i32;
    let max_y = max_y_64 as i32;

    let inv_area = 1.0 / (area_q as f32);
    let a12 = (q2[1] - q1[1]) * SUBPIXEL_STEP;
    let b12 = (q1[0] - q2[0]) * SUBPIXEL_STEP;
    let a20 = (q0[1] - q2[1]) * SUBPIXEL_STEP;
    let b20 = (q2[0] - q0[0]) * SUBPIXEL_STEP;
    let a01 = (q1[1] - q0[1]) * SUBPIXEL_STEP;
    let b01 = (q0[0] - q1[0]) * SUBPIXEL_STEP;

    let du_dx = (t0[0] * (a12 as f32) + t1[0] * (a20 as f32) + t2[0] * (a01 as f32)) * inv_area;
    let dv_dx = (t0[1] * (a12 as f32) + t1[1] * (a20 as f32) + t2[1] * (a01 as f32)) * inv_area;
    let du_dy = (t0[0] * (b12 as f32) + t1[0] * (b20 as f32) + t2[0] * (b01 as f32)) * inv_area;
    let dv_dy = (t0[1] * (b12 as f32) + t1[1] * (b20 as f32) + t2[1] * (b01 as f32)) * inv_area;

    let bias0: i64 = if is_top_left_i64(q1, q2) { 0 } else { -1 };
    let bias1: i64 = if is_top_left_i64(q2, q0) { 0 } else { -1 };
    let bias2: i64 = if is_top_left_i64(q0, q1) { 0 } else { -1 };
    let origin_p = [
        tri_min_x_64 * SUBPIXEL_STEP + SUBPIXEL_HALF,
        tri_min_y_64 * SUBPIXEL_STEP + SUBPIXEL_HALF,
    ];
    let eo0 = edge_i64(q1, q2, origin_p);
    let eo1 = edge_i64(q2, q0, origin_p);
    let eo2 = edge_i64(q0, q1, origin_p);

    let l0_0 = (eo0 as f32) * inv_area;
    let l1_0 = (eo1 as f32) * inv_area;
    let l2_0 = (eo2 as f32) * inv_area;
    let u0 = t0[0] * l0_0 + t1[0] * l1_0 + t2[0] * l2_0;
    let v0_uv = t0[1] * l0_0 + t1[1] * l1_0 + t2[1] * l2_0;

    let start_p = [
        min_x_64 * SUBPIXEL_STEP + SUBPIXEL_HALF,
        min_y_64 * SUBPIXEL_STEP + SUBPIXEL_HALF,
    ];
    let w0_row = edge_i64(q1, q2, start_p) + bias0;
    let w1_row = edge_i64(q2, q0, start_p) + bias1;
    let w2_row = edge_i64(q0, q1, start_p) + bias2;

    Some(TriSetup {
        min_x,
        max_x,
        min_y,
        max_y,
        origin_dx: (min_x_64 - tri_min_x_64) as i32,
        origin_dy: (min_y_64 - tri_min_y_64) as i32,
        tri_span_x: (tri_max_x_64 - tri_min_x_64) as i32,
        tri_span_y: (tri_max_y_64 - tri_min_y_64) as i32,
        a12,
        b12,
        a20,
        b20,
        a01,
        b01,
        w0_row,
        w1_row,
        w2_row,
        u0,
        v0_uv,
        du_dx,
        dv_dx,
        du_dy,
        dv_dy,
    })
}

#[inline(always)]
fn div255(x: u32) -> u8 {
    let t = x + 128;
    ((t + (t >> 8)) >> 8) as u8
}

/// Exact integer scanline interval `[dx_min, dx_max]` (relative to `min_x`) where all three
/// top-left edge inequalities `w_k + a_k * dx >= 0` hold simultaneously.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn scanline_dx_range(
    w0: i64,
    a0: i64,
    w1: i64,
    a1: i64,
    w2: i64,
    a2: i64,
    max_dx: i32,
) -> Option<(i32, i32)> {
    // Fast 32-bit path avoids slow 64-bit software division (`__divdi3`) on 32-bit MCUs (RV32/ARM).
    let fits_i32 = (w0 as i32 as i64 == w0)
        && (w1 as i32 as i64 == w1)
        && (w2 as i32 as i64 == w2)
        && (a0 as i32 as i64 == a0)
        && (a1 as i32 as i64 == a1)
        && (a2 as i32 as i64 == a2);
    if fits_i32 {
        let mut lo = 0i32;
        let mut hi = max_dx;
        for (w, a) in [
            (w0 as i32, a0 as i32),
            (w1 as i32, a1 as i32),
            (w2 as i32, a2 as i32),
        ] {
            if a == 0 {
                if w < 0 {
                    return None;
                }
            } else if a > 0 {
                if w < 0 {
                    // Use saturating/checked math via u32 to avoid signed overflow near i32::MIN.
                    let num = w.unsigned_abs().saturating_add(a as u32 - 1);
                    let req = (num / (a as u32)).min(i32::MAX as u32) as i32;
                    if req > lo {
                        lo = req;
                    }
                }
            } else {
                if w < 0 {
                    return None;
                }
                let lim = ((w as u32) / a.unsigned_abs()).min(i32::MAX as u32) as i32;
                if lim < hi {
                    hi = lim;
                }
            }
            if lo > hi {
                return None;
            }
        }
        return Some((lo, hi));
    }

    let mut lo = 0i64;
    let mut hi = max_dx as i64;
    for (w, a) in [(w0, a0), (w1, a1), (w2, a2)] {
        if a == 0 {
            if w < 0 {
                return None;
            }
        } else if a > 0 {
            if w < 0 {
                let req = (-w + a - 1) / a;
                if req > lo {
                    lo = req;
                }
            }
        } else {
            // a < 0: w + a * dx >= 0  <=>  dx <= w / (-a)
            if w < 0 {
                return None;
            }
            let lim = w / (-a);
            if lim < hi {
                hi = lim;
            }
        }
        if lo > hi {
            return None;
        }
    }
    Some((lo as i32, hi as i32))
}

/// Zero-division 4-tap rotated-grid premultiplied supersampling in pre-scaled texel space.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_rgss4_premul_texel(
    tex: TextureView<'_>,
    fx: f32,
    fy: f32,
    o0: (f32, f32),
    o1: (f32, f32),
    o2: (f32, f32),
    o3: (f32, f32),
) -> [u8; 4] {
    let c0 = sample_premul_bilinear_texel_coords(tex, fx + o0.0, fy + o0.1);
    let c1 = sample_premul_bilinear_texel_coords(tex, fx + o1.0, fy + o1.1);
    let c2 = sample_premul_bilinear_texel_coords(tex, fx + o2.0, fy + o2.1);
    let c3 = sample_premul_bilinear_texel_coords(tex, fx + o3.0, fy + o3.1);
    let a = c0[3] as u32 + c1[3] as u32 + c2[3] as u32 + c3[3] as u32;
    if a == 0 {
        return [0, 0, 0, 0];
    }
    [
        ((c0[0] as u32 + c1[0] as u32 + c2[0] as u32 + c3[0] as u32 + 2) >> 2) as u8,
        ((c0[1] as u32 + c1[1] as u32 + c2[1] as u32 + c3[1] as u32 + 2) >> 2) as u8,
        ((c0[2] as u32 + c1[2] as u32 + c2[2] as u32 + c3[2] as u32 + 2) >> 2) as u8,
        ((a + 2) >> 2) as u8,
    ]
}

/// 4-tap rotated-grid alpha-only supersampling in pre-scaled texel space.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_rgss4_alpha_texel(
    tex: TextureView<'_>,
    fx: f32,
    fy: f32,
    o0: (f32, f32),
    o1: (f32, f32),
    o2: (f32, f32),
    o3: (f32, f32),
) -> u8 {
    let a = sample_alpha_bilinear_texel_coords(tex, fx + o0.0, fy + o0.1) as u32
        + sample_alpha_bilinear_texel_coords(tex, fx + o1.0, fy + o1.1) as u32
        + sample_alpha_bilinear_texel_coords(tex, fx + o2.0, fy + o2.1) as u32
        + sample_alpha_bilinear_texel_coords(tex, fx + o3.0, fy + o3.1) as u32;
    ((a + 2) >> 2) as u8
}

/// Computes precomputed clamped texel-space RGSS4 tap offsets for one triangle.
#[inline(always)]
fn rgss4_texel_offsets(dfx_dx: f32, dfy_dx: f32, dfx_dy: f32, dfy_dy: f32) -> [(f32, f32); 4] {
    const OFFSETS: [(f32, f32); 4] = [(-0.375, -0.125), (0.125, -0.375), (0.375, 0.125), (-0.125, 0.375)];
    let mut out = [(0.0f32, 0.0f32); 4];
    for (slot, &(ox, oy)) in out.iter_mut().zip(OFFSETS.iter()) {
        slot.0 = (ox * dfx_dx + oy * dfx_dy).clamp(-2.5, 2.5);
        slot.1 = (ox * dfy_dx + oy * dfy_dy).clamp(-2.5, 2.5);
    }
    out
}

/// Rasterizes a deformed 2D textured triangle mesh (screen-space `screen_verts`, normalized `uvs`,
/// triangle `indices`) onto `surface` with top-left watertight edge rules.
pub fn rasterize_textured_mesh(
    screen_verts: &[[f32; 2]],
    uvs: &[[f32; 2]],
    indices: &[u16],
    params: MeshDrawParams<'_>,
    surface: &mut impl Surface,
) {
    let scoped = params.clip_mask.map(|(data, mode)| ScopedClipMask {
        data,
        x0: 0,
        y0: 0,
        width: surface.width() as i32,
        height: surface.height() as i32,
        mode,
    });
    rasterize_textured_mesh_scoped(screen_verts, [0, 0], uvs, indices, params, None, scoped, surface);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rasterize_textured_mesh_scoped(
    screen_verts: &[[f32; 2]],
    vert_offset: [i32; 2],
    uvs: &[[f32; 2]],
    indices: &[u16],
    params: MeshDrawParams<'_>,
    premul_texels: Option<&[[u8; 4]]>,
    clip_mask: Option<ScopedClipMask<'_>>,
    surface: &mut impl Surface,
) {
    let sw = surface.width() as i32;
    let sh = surface.height() as i32;
    if sw <= 0
        || sh <= 0
        || params.opacity <= 0.0
        || indices.len() < 3
        || params.texture.width == 0
        || params.texture.height == 0
    {
        return;
    }

    let op_u8 = (params.opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    if op_u8 == 0 {
        return;
    }
    let tr = (params.tint[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let tg = (params.tint[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let tb = (params.tint[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let sr_add = (params.screen_tint[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let sg_add = (params.screen_tint[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let sb_add = (params.screen_tint[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let has_tint = tr != 255 || tg != 255 || tb != 255;
    let has_screen = sr_add != 0 || sg_add != 0 || sb_add != 0;
    let plain_unmasked = clip_mask.is_none() && op_u8 == 255 && !has_tint && !has_screen;
    // Tight effective pixel bounds: positive `Mask` clips restrict valid pixels strictly to
    // the intersection of the surface viewport and the mask's sub-rectangle!
    let (eff_x0, eff_y0, eff_x1, eff_y1) = match clip_mask {
        Some(cm) if cm.mode == IrRigMaskMode::Mask => (
            cm.x0.max(0),
            cm.y0.max(0),
            (cm.x0 + cm.width - 1).min(sw - 1),
            (cm.y0 + cm.height - 1).min(sh - 1),
        ),
        _ => (0, 0, sw - 1, sh - 1),
    };
    if eff_x0 > eff_x1 || eff_y0 > eff_y1 {
        return;
    }

    let tw = params.texture.width as f32;
    let th = params.texture.height as f32;
    let tex_wu = params.texture.width as usize;
    let tex_wm1 = tex_wu - 1;
    let tex_hm1 = params.texture.height as usize - 1;
    let valid_premul = premul_texels.filter(|s| s.len() == tex_wu * (params.texture.height as usize));
    let cull_pad_x = if vert_offset[0].unsigned_abs() > 16_384 {
        256.0
    } else {
        1.0
    };
    let cull_pad_y = if vert_offset[1].unsigned_abs() > 16_384 {
        256.0
    } else {
        1.0
    };
    let cx0_f = (i64::from(eff_x0) + i64::from(vert_offset[0])) as f32 - cull_pad_x;
    let cy0_f = (i64::from(eff_y0) + i64::from(vert_offset[1])) as f32 - cull_pad_y;
    let cx1_f = (i64::from(eff_x1) + 1 + i64::from(vert_offset[0])) as f32 + cull_pad_x;
    let cy1_f = (i64::from(eff_y1) + 1 + i64::from(vert_offset[1])) as f32 + cull_pad_y;
    let max_tx_q16 = (params.texture.width as i32) << 16;
    let max_ty_q16 = (params.texture.height as i32) << 16;

    let mut span_buf = [[0u8; 4]; 64];

    for tri in indices.as_chunks::<3>().0 {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        let (Some(&v0), Some(&v1), Some(&v2)) =
            (screen_verts.get(i0), screen_verts.get(i1), screen_verts.get(i2))
        else {
            continue;
        };
        let min_vy = v0[1].min(v1[1]).min(v2[1]);
        let max_vy = v0[1].max(v1[1]).max(v2[1]);
        if !(max_vy >= cy0_f && min_vy <= cy1_f) {
            continue;
        }
        let min_vx = v0[0].min(v1[0]).min(v2[0]);
        let max_vx = v0[0].max(v1[0]).max(v2[0]);
        if !(max_vx >= cx0_f && min_vx <= cx1_f) {
            continue;
        }
        let (Some(&uv0), Some(&uv1), Some(&uv2)) = (uvs.get(i0), uvs.get(i1), uvs.get(i2)) else {
            continue;
        };

        let Some(setup) =
            setup_triangle(v0, v1, v2, vert_offset, uv0, uv1, uv2, eff_x0, eff_y0, eff_x1, eff_y1)
        else {
            continue;
        };
        let min_x = setup.min_x;
        let max_x = setup.max_x;
        let min_y = setup.min_y;
        let max_y = setup.max_y;
        let a12 = setup.a12;
        let b12 = setup.b12;
        let a20 = setup.a20;
        let b20 = setup.b20;
        let a01 = setup.a01;
        let b01 = setup.b01;
        let mut w0_row = setup.w0_row;
        let mut w1_row = setup.w1_row;
        let mut w2_row = setup.w2_row;

        let dfx_dx = setup.du_dx * tw;
        let dfy_dx = setup.dv_dx * th;
        let dfx_dy = setup.du_dy * tw;
        let dfy_dy = setup.dv_dy * th;
        let dx_len_sq = dfx_dx * dfx_dx + dfy_dx * dfy_dx;
        let dy_len_sq = dfx_dy * dfx_dy + dfy_dy * dfy_dy;
        let use_rgss =
            params.filter == TextureFilter::Bilinear && dx_len_sq.max(dy_len_sq) > RGSS_MINIFY_THRESH_SQ;
        let rgss_offs = if use_rgss {
            rgss4_texel_offsets(dfx_dx, dfy_dx, dfx_dy, dfy_dy)
        } else {
            [(0.0, 0.0); 4]
        };

        let u0 = setup.u0;
        let v0_uv = setup.v0_uv;
        let max_dx = max_x - min_x;
        let use_nearest_q16 = can_use_nearest_q16(
            params.filter,
            params.texture,
            u0,
            v0_uv,
            tw,
            th,
            dfx_dx,
            dfy_dx,
            dfx_dy,
            dfy_dy,
            setup.tri_span_x,
            setup.tri_span_y,
        );
        let u0_tex = u0 * tw;
        let v0_tex = v0_uv * th;
        let dtx_dx_q16 = if use_nearest_q16 {
            (dfx_dx * 65536.0) as i32
        } else {
            0
        };
        let dty_dx_q16 = if use_nearest_q16 {
            (dfy_dx * 65536.0) as i32
        } else {
            0
        };

        for y in min_y..=max_y {
            let rel_y = setup.origin_dy + (y - min_y);
            let dy_f = rel_y as f32;
            if let Some((dx_lo, dx_hi)) = scanline_dx_range(w0_row, a12, w1_row, a20, w2_row, a01, max_dx) {
                let x_start = min_x + dx_lo;
                let x_end = min_x + dx_hi;
                let rel_x0 = setup.origin_dx + dx_lo;
                let mut span_start: i32 = -1;
                let mut span_len: usize = 0;
                let (tx_row_q16, ty_row_q16) = if use_nearest_q16 {
                    (
                        ((u0_tex + dfx_dy * dy_f) * 65536.0) as i32,
                        ((v0_tex + dfy_dy * dy_f) * 65536.0) as i32,
                    )
                } else {
                    (0, 0)
                };

                if use_nearest_q16 && plain_unmasked {
                    let mut tx_q16 = tx_row_q16.wrapping_add(dtx_dx_q16.wrapping_mul(rel_x0));
                    let mut ty_q16 = ty_row_q16.wrapping_add(dty_dx_q16.wrapping_mul(rel_x0));
                    if let Some(pm_table) = valid_premul {
                        for x in x_start..=x_end {
                            let pm = if (tx_q16 as u32) <= (max_tx_q16 as u32)
                                && (ty_q16 as u32) <= (max_ty_q16 as u32)
                            {
                                let xi = ((tx_q16 >> 16) as usize).min(tex_wm1);
                                let yi = ((ty_q16 >> 16) as usize).min(tex_hm1);
                                pm_table[yi * tex_wu + xi]
                            } else {
                                [0, 0, 0, 0]
                            };
                            if pm[3] > 0 {
                                if span_len == 0 {
                                    span_start = x;
                                }
                                span_buf[span_len] = pm;
                                span_len += 1;
                                if span_len == span_buf.len() {
                                    surface.blend_premul_mode_span(
                                        y as u32,
                                        span_start as u32,
                                        &span_buf[..span_len],
                                        params.blend_mode,
                                    );
                                    span_len = 0;
                                }
                            } else if span_len > 0 {
                                surface.blend_premul_mode_span(
                                    y as u32,
                                    span_start as u32,
                                    &span_buf[..span_len],
                                    params.blend_mode,
                                );
                                span_len = 0;
                            }
                            tx_q16 = tx_q16.wrapping_add(dtx_dx_q16);
                            ty_q16 = ty_q16.wrapping_add(dty_dx_q16);
                        }
                    } else {
                        for x in x_start..=x_end {
                            let pm = sample_premul_nearest_q16(
                                params.texture,
                                tx_q16,
                                ty_q16,
                                max_tx_q16,
                                max_ty_q16,
                            );
                            if pm[3] > 0 {
                                if span_len == 0 {
                                    span_start = x;
                                }
                                span_buf[span_len] = pm;
                                span_len += 1;
                                if span_len == span_buf.len() {
                                    surface.blend_premul_mode_span(
                                        y as u32,
                                        span_start as u32,
                                        &span_buf[..span_len],
                                        params.blend_mode,
                                    );
                                    span_len = 0;
                                }
                            } else if span_len > 0 {
                                surface.blend_premul_mode_span(
                                    y as u32,
                                    span_start as u32,
                                    &span_buf[..span_len],
                                    params.blend_mode,
                                );
                                span_len = 0;
                            }
                            tx_q16 = tx_q16.wrapping_add(dtx_dx_q16);
                            ty_q16 = ty_q16.wrapping_add(dty_dx_q16);
                        }
                    }
                } else if use_nearest_q16 {
                    // Dedicated Q16 fixed-point path for masked / translucent / tinted meshes:
                    // checks `mask == 0` in cached mask RAM BEFORE fetching PSRAM texture texels!
                    let mut tx_q16 = tx_row_q16.wrapping_add(dtx_dx_q16.wrapping_mul(rel_x0));
                    let mut ty_q16 = ty_row_q16.wrapping_add(dty_dx_q16.wrapping_mul(rel_x0));
                    let mask_row_info = clip_mask.map(|cm| {
                        let in_y = y >= cm.y0 && y < cm.y0 + cm.height;
                        let row_off = if in_y {
                            ((y - cm.y0) as usize) * (cm.width as usize)
                        } else {
                            0
                        };
                        (cm, in_y, row_off)
                    });

                    for x in x_start..=x_end {
                        let mut scale = op_u8;
                        if let Some((cm, in_y, row_off)) = mask_row_info {
                            let m = if in_y && x >= cm.x0 && x < cm.x0 + cm.width {
                                cm.data.get(row_off + (x - cm.x0) as usize).copied().unwrap_or(0)
                            } else {
                                0
                            };
                            let eff = match cm.mode {
                                IrRigMaskMode::Mask => m,
                                IrRigMaskMode::DodgeMask => 255 - m,
                            };
                            if eff == 0 {
                                if span_len > 0 {
                                    surface.blend_premul_mode_span(
                                        y as u32,
                                        span_start as u32,
                                        &span_buf[..span_len],
                                        params.blend_mode,
                                    );
                                    span_len = 0;
                                }
                                tx_q16 = tx_q16.wrapping_add(dtx_dx_q16);
                                ty_q16 = ty_q16.wrapping_add(dty_dx_q16);
                                continue;
                            }
                            if eff < 255 {
                                scale = div255(scale * eff as u32) as u32;
                                if scale == 0 {
                                    if span_len > 0 {
                                        surface.blend_premul_mode_span(
                                            y as u32,
                                            span_start as u32,
                                            &span_buf[..span_len],
                                            params.blend_mode,
                                        );
                                        span_len = 0;
                                    }
                                    tx_q16 = tx_q16.wrapping_add(dtx_dx_q16);
                                    ty_q16 = ty_q16.wrapping_add(dty_dx_q16);
                                    continue;
                                }
                            }
                        }

                        let mut pm = if let Some(pm_table) = valid_premul {
                            if (tx_q16 as u32) <= (max_tx_q16 as u32)
                                && (ty_q16 as u32) <= (max_ty_q16 as u32)
                            {
                                let xi = ((tx_q16 >> 16) as usize).min(tex_wm1);
                                let yi = ((ty_q16 >> 16) as usize).min(tex_hm1);
                                pm_table[yi * tex_wu + xi]
                            } else {
                                [0, 0, 0, 0]
                            }
                        } else {
                            sample_premul_nearest_q16(params.texture, tx_q16, ty_q16, max_tx_q16, max_ty_q16)
                        };
                        if pm[3] > 0 {
                            if scale < 255 {
                                pm[0] = div255(pm[0] as u32 * scale);
                                pm[1] = div255(pm[1] as u32 * scale);
                                pm[2] = div255(pm[2] as u32 * scale);
                                pm[3] = div255(pm[3] as u32 * scale);
                            }
                            if pm[3] > 0 {
                                if has_tint {
                                    pm[0] = div255(pm[0] as u32 * tr);
                                    pm[1] = div255(pm[1] as u32 * tg);
                                    pm[2] = div255(pm[2] as u32 * tb);
                                }
                                if has_screen {
                                    let a = pm[3] as u32;
                                    pm[0] =
                                        pm[0].saturating_add(div255(a.saturating_sub(pm[0] as u32) * sr_add));
                                    pm[1] =
                                        pm[1].saturating_add(div255(a.saturating_sub(pm[1] as u32) * sg_add));
                                    pm[2] =
                                        pm[2].saturating_add(div255(a.saturating_sub(pm[2] as u32) * sb_add));
                                }
                            }
                        }

                        if pm[3] > 0 {
                            if span_len == 0 {
                                span_start = x;
                            }
                            span_buf[span_len] = pm;
                            span_len += 1;
                            if span_len == span_buf.len() {
                                surface.blend_premul_mode_span(
                                    y as u32,
                                    span_start as u32,
                                    &span_buf[..span_len],
                                    params.blend_mode,
                                );
                                span_len = 0;
                            }
                        } else if span_len > 0 {
                            surface.blend_premul_mode_span(
                                y as u32,
                                span_start as u32,
                                &span_buf[..span_len],
                                params.blend_mode,
                            );
                            span_len = 0;
                        }
                        tx_q16 = tx_q16.wrapping_add(dtx_dx_q16);
                        ty_q16 = ty_q16.wrapping_add(dty_dx_q16);
                    }
                } else {
                    let dx_f = rel_x0 as f32;
                    let mut fx = (u0_tex - 0.5) + dfx_dy * dy_f + dfx_dx * dx_f;
                    let mut fy = (v0_tex - 0.5) + dfy_dy * dy_f + dfy_dx * dx_f;

                    for x in x_start..=x_end {
                        let mut scale = op_u8;
                        if let Some(cm) = clip_mask {
                            let m = if x >= cm.x0
                                && x < cm.x0 + cm.width
                                && y >= cm.y0
                                && y < cm.y0 + cm.height
                            {
                                let mi =
                                    ((y - cm.y0) as usize) * (cm.width as usize) + ((x - cm.x0) as usize);
                                cm.data.get(mi).copied().unwrap_or(0)
                            } else {
                                0
                            };
                            let eff = match cm.mode {
                                IrRigMaskMode::Mask => m,
                                IrRigMaskMode::DodgeMask => 255 - m,
                            };
                            if eff == 0 {
                                if span_len > 0 {
                                    surface.blend_premul_mode_span(
                                        y as u32,
                                        span_start as u32,
                                        &span_buf[..span_len],
                                        params.blend_mode,
                                    );
                                    span_len = 0;
                                }
                                fx += dfx_dx;
                                fy += dfy_dx;
                                continue;
                            }
                            scale = div255(scale * eff as u32) as u32;
                            if scale == 0 {
                                if span_len > 0 {
                                    surface.blend_premul_mode_span(
                                        y as u32,
                                        span_start as u32,
                                        &span_buf[..span_len],
                                        params.blend_mode,
                                    );
                                    span_len = 0;
                                }
                                fx += dfx_dx;
                                fy += dfy_dx;
                                continue;
                            }
                        }

                        let mut pm = match params.filter {
                            TextureFilter::Nearest => {
                                let txf = fx + 0.5;
                                let tyf = fy + 0.5;
                                if txf < 0.0 || tyf < 0.0 || txf > tw || tyf > th {
                                    [0, 0, 0, 0]
                                } else {
                                    let xi = (txf as usize).min(params.texture.width as usize - 1);
                                    let yi = (tyf as usize).min(params.texture.height as usize - 1);
                                    let c = crate::texture::fetch_texel(params.texture, xi, yi);
                                    let a = c[3];
                                    if a == 0 || a == 255 {
                                        c
                                    } else {
                                        let au = a as u32;
                                        [
                                            div255(c[0] as u32 * au),
                                            div255(c[1] as u32 * au),
                                            div255(c[2] as u32 * au),
                                            a,
                                        ]
                                    }
                                }
                            },
                            TextureFilter::Bilinear if use_rgss => sample_rgss4_premul_texel(
                                params.texture,
                                fx,
                                fy,
                                rgss_offs[0],
                                rgss_offs[1],
                                rgss_offs[2],
                                rgss_offs[3],
                            ),
                            TextureFilter::Bilinear | TextureFilter::BilinearFast => {
                                sample_premul_bilinear_texel_coords(params.texture, fx, fy)
                            },
                        };

                        if pm[3] > 0 && !plain_unmasked {
                            if scale < 255 {
                                pm[0] = div255(pm[0] as u32 * scale);
                                pm[1] = div255(pm[1] as u32 * scale);
                                pm[2] = div255(pm[2] as u32 * scale);
                                pm[3] = div255(pm[3] as u32 * scale);
                            }
                            if pm[3] > 0 {
                                if has_tint {
                                    pm[0] = div255(pm[0] as u32 * tr);
                                    pm[1] = div255(pm[1] as u32 * tg);
                                    pm[2] = div255(pm[2] as u32 * tb);
                                }
                                if has_screen {
                                    let a = pm[3] as u32;
                                    pm[0] =
                                        pm[0].saturating_add(div255(a.saturating_sub(pm[0] as u32) * sr_add));
                                    pm[1] =
                                        pm[1].saturating_add(div255(a.saturating_sub(pm[1] as u32) * sg_add));
                                    pm[2] =
                                        pm[2].saturating_add(div255(a.saturating_sub(pm[2] as u32) * sb_add));
                                }
                            }
                        }

                        if pm[3] > 0 {
                            if span_len == 0 {
                                span_start = x;
                            }
                            span_buf[span_len] = pm;
                            span_len += 1;
                            if span_len == span_buf.len() {
                                surface.blend_premul_mode_span(
                                    y as u32,
                                    span_start as u32,
                                    &span_buf[..span_len],
                                    params.blend_mode,
                                );
                                span_len = 0;
                            }
                        } else if span_len > 0 {
                            surface.blend_premul_mode_span(
                                y as u32,
                                span_start as u32,
                                &span_buf[..span_len],
                                params.blend_mode,
                            );
                            span_len = 0;
                        }

                        fx += dfx_dx;
                        fy += dfy_dx;
                    }
                }

                if span_len > 0 {
                    surface.blend_premul_mode_span(
                        y as u32,
                        span_start as u32,
                        &span_buf[..span_len],
                        params.blend_mode,
                    );
                }
            }

            w0_row += b12;
            w1_row += b20;
            w2_row += b01;
        }
    }
}

/// Rasterizes the alpha channel of a deformed textured mesh into a `width * height` `Alpha8` mask
/// buffer (accumulating with `max` across overlapping mask sources).
#[allow(clippy::too_many_arguments)]
pub fn rasterize_mesh_alpha_mask(
    screen_verts: &[[f32; 2]],
    uvs: &[[f32; 2]],
    indices: &[u16],
    texture: TextureView<'_>,
    opacity: f32,
    width: u32,
    height: u32,
    mask_buf: &mut [u8],
) {
    let (Ok(rw), Ok(rh)) = (i32::try_from(width), i32::try_from(height)) else {
        return;
    };
    rasterize_mesh_alpha_mask_rect(
        screen_verts,
        [0, 0],
        uvs,
        indices,
        texture,
        opacity,
        0,
        0,
        rw,
        rh,
        TextureFilter::Bilinear,
        mask_buf,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rasterize_mesh_alpha_mask_rect(
    screen_verts: &[[f32; 2]],
    vert_offset: [i32; 2],
    uvs: &[[f32; 2]],
    indices: &[u16],
    texture: TextureView<'_>,
    opacity: f32,
    rect_x0: i32,
    rect_y0: i32,
    rect_w: i32,
    rect_h: i32,
    filter: TextureFilter,
    mask_buf: &mut [u8],
) {
    if rect_w <= 0
        || rect_h <= 0
        || !opacity.is_finite()
        || opacity <= 0.0
        || texture.width == 0
        || texture.height == 0
    {
        return;
    }
    let Some(need_len) = (rect_w as usize).checked_mul(rect_h as usize) else {
        return;
    };
    if mask_buf.len() < need_len {
        return;
    }
    let (Some(rect_end_x), Some(rect_end_y)) = (rect_x0.checked_add(rect_w), rect_y0.checked_add(rect_h))
    else {
        return;
    };
    let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    if op_u8 == 0 {
        return;
    }
    let rect_x1 = rect_end_x - 1;
    let rect_y1 = rect_end_y - 1;
    let cull_pad_x = if vert_offset[0].unsigned_abs() > 16_384 {
        256.0
    } else {
        1.0
    };
    let cull_pad_y = if vert_offset[1].unsigned_abs() > 16_384 {
        256.0
    } else {
        1.0
    };
    let rx0_f = (i64::from(rect_x0) + i64::from(vert_offset[0])) as f32 - cull_pad_x;
    let ry0_f = (i64::from(rect_y0) + i64::from(vert_offset[1])) as f32 - cull_pad_y;
    let rx1_f = (i64::from(rect_end_x) + i64::from(vert_offset[0])) as f32 + cull_pad_x;
    let ry1_f = (i64::from(rect_end_y) + i64::from(vert_offset[1])) as f32 + cull_pad_y;
    let tw = texture.width as f32;
    let th = texture.height as f32;
    let max_tx_q16 = ((texture.width as u32) << 16) as i32;
    let max_ty_q16 = ((texture.height as u32) << 16) as i32;
    let allow_rgss = filter == TextureFilter::Bilinear;

    for tri in indices.as_chunks::<3>().0 {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        let (Some(&v0), Some(&v1), Some(&v2)) =
            (screen_verts.get(i0), screen_verts.get(i1), screen_verts.get(i2))
        else {
            continue;
        };
        let min_vy = v0[1].min(v1[1]).min(v2[1]);
        let max_vy = v0[1].max(v1[1]).max(v2[1]);
        if !(max_vy >= ry0_f && min_vy <= ry1_f) {
            continue;
        }
        let min_vx = v0[0].min(v1[0]).min(v2[0]);
        let max_vx = v0[0].max(v1[0]).max(v2[0]);
        if !(max_vx >= rx0_f && min_vx <= rx1_f) {
            continue;
        }
        let (Some(&uv0), Some(&uv1), Some(&uv2)) = (uvs.get(i0), uvs.get(i1), uvs.get(i2)) else {
            continue;
        };

        let Some(setup) =
            setup_triangle(v0, v1, v2, vert_offset, uv0, uv1, uv2, rect_x0, rect_y0, rect_x1, rect_y1)
        else {
            continue;
        };
        let min_x = setup.min_x;
        let max_x = setup.max_x;
        let min_y = setup.min_y;
        let max_y = setup.max_y;
        let a12 = setup.a12;
        let b12 = setup.b12;
        let a20 = setup.a20;
        let b20 = setup.b20;
        let a01 = setup.a01;
        let b01 = setup.b01;
        let mut w0_row = setup.w0_row;
        let mut w1_row = setup.w1_row;
        let mut w2_row = setup.w2_row;

        let dfx_dx = setup.du_dx * tw;
        let dfy_dx = setup.dv_dx * th;
        let dfx_dy = setup.du_dy * tw;
        let dfy_dy = setup.dv_dy * th;
        let use_rgss = allow_rgss
            && (dfx_dx * dfx_dx + dfy_dx * dfy_dx).max(dfx_dy * dfx_dy + dfy_dy * dfy_dy)
                > RGSS_MINIFY_THRESH_SQ;
        let rgss_offs = if use_rgss {
            rgss4_texel_offsets(dfx_dx, dfy_dx, dfx_dy, dfy_dy)
        } else {
            [(0.0, 0.0); 4]
        };

        let u0 = setup.u0;
        let v0_uv = setup.v0_uv;
        let max_dx = max_x - min_x;
        let use_nearest_q16 = can_use_nearest_q16(
            filter,
            texture,
            u0,
            v0_uv,
            tw,
            th,
            dfx_dx,
            dfy_dx,
            dfx_dy,
            dfy_dy,
            setup.tri_span_x,
            setup.tri_span_y,
        );
        let u0_tex = u0 * tw;
        let v0_tex = v0_uv * th;
        let dtx_dx_q16 = if use_nearest_q16 {
            (dfx_dx * 65536.0) as i32
        } else {
            0
        };
        let dty_dx_q16 = if use_nearest_q16 {
            (dfy_dx * 65536.0) as i32
        } else {
            0
        };

        for y in min_y..=max_y {
            let rel_y = setup.origin_dy + (y - min_y);
            let dy_f = rel_y as f32;
            if let Some((dx_lo, dx_hi)) = scanline_dx_range(w0_row, a12, w1_row, a20, w2_row, a01, max_dx) {
                let x_start = min_x + dx_lo;
                let x_end = min_x + dx_hi;
                let rel_x0 = setup.origin_dx + dx_lo;
                let row_base = ((y - rect_y0) as usize) * (rect_w as usize);

                if use_nearest_q16 {
                    let tx_row_q16 = ((u0_tex + dfx_dy * dy_f) * 65536.0) as i32;
                    let ty_row_q16 = ((v0_tex + dfy_dy * dy_f) * 65536.0) as i32;
                    let mut tx_q16 = tx_row_q16.wrapping_add(dtx_dx_q16.wrapping_mul(rel_x0));
                    let mut ty_q16 = ty_row_q16.wrapping_add(dty_dx_q16.wrapping_mul(rel_x0));
                    for x in x_start..=x_end {
                        let tex_a = sample_alpha_nearest_q16(texture, tx_q16, ty_q16, max_tx_q16, max_ty_q16);
                        if tex_a > 0 {
                            let a = if op_u8 == 255 {
                                tex_a
                            } else {
                                div255(tex_a as u32 * op_u8)
                            };
                            let slot = &mut mask_buf[row_base + (x - rect_x0) as usize];
                            if a > *slot {
                                *slot = a;
                            }
                        }
                        tx_q16 = tx_q16.wrapping_add(dtx_dx_q16);
                        ty_q16 = ty_q16.wrapping_add(dty_dx_q16);
                    }
                } else {
                    let dx_f = rel_x0 as f32;
                    let mut fx = (u0_tex - 0.5) + dfx_dy * dy_f + dfx_dx * dx_f;
                    let mut fy = (v0_tex - 0.5) + dfy_dy * dy_f + dfy_dx * dx_f;

                    for x in x_start..=x_end {
                        let tex_a = match filter {
                            TextureFilter::Nearest => {
                                let txf = fx + 0.5;
                                let tyf = fy + 0.5;
                                if txf < 0.0 || tyf < 0.0 || txf > tw || tyf > th {
                                    0
                                } else {
                                    let xi = (txf as usize).min(texture.width as usize - 1);
                                    let yi = (tyf as usize).min(texture.height as usize - 1);
                                    crate::texture::fetch_texel(texture, xi, yi)[3]
                                }
                            },
                            TextureFilter::Bilinear if use_rgss => sample_rgss4_alpha_texel(
                                texture,
                                fx,
                                fy,
                                rgss_offs[0],
                                rgss_offs[1],
                                rgss_offs[2],
                                rgss_offs[3],
                            ),
                            TextureFilter::Bilinear | TextureFilter::BilinearFast => {
                                sample_alpha_bilinear_texel_coords(texture, fx, fy)
                            },
                        };
                        if tex_a > 0 {
                            let a = if op_u8 == 255 {
                                tex_a
                            } else {
                                div255(tex_a as u32 * op_u8)
                            };
                            let slot = &mut mask_buf[row_base + (x - rect_x0) as usize];
                            if a > *slot {
                                *slot = a;
                            }
                        }
                        fx += dfx_dx;
                        fy += dfy_dx;
                    }
                }
            }
            w0_row += b12;
            w1_row += b20;
            w2_row += b01;
        }
    }
}
