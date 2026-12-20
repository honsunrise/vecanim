//! Zero-allocation solid and gradient paint evaluation (`Pad`, `Reflect`, `Repeat`).

use vecanim_ir::math::{roundf, sqrt_f64};
use vecanim_ir::{
    GradientRef, GradientStopIter, IrGradientKind, IrGradientStop, IrPaint, IrSpreadMethod,
    MAX_STOPS,
};

#[cfg(feature = "alloc")]
use vecanim_ir::IrGradient;

use crate::surface::Surface;

/// Compact inline stack cache for gradient stops (128 bytes instead of 8 KB).
const INLINE_STOPS: usize = 16;

/// Gradient descriptor borrowing stops either from a Flash stream or an owned slice.
pub(crate) enum GradientInput<'a> {
    Stream(GradientRef<'a>),
    #[cfg(feature = "alloc")]
    Owned(&'a IrGradient),
}

/// Stop storage avoiding multi-kilobyte stack frames on microcontrollers.
pub(crate) enum StopTable<'a> {
    Inline {
        stops: [(f32, [u8; 4]); INLINE_STOPS],
        count: usize,
    },
    Stream {
        iter: GradientStopIter<'a>,
        first_offset: f32,
        first_rgba: [u8; 4],
        last_offset: f32,
        last_rgba: [u8; 4],
        current_color: [u8; 4],
        opacity: f32,
    },
    #[cfg(feature = "alloc")]
    Owned {
        stops: &'a [IrGradientStop],
        current_color: [u8; 4],
        opacity: f32,
    },
}

/// Resolved paint shader ready to fill horizontal rasterized spans without allocating.
pub(crate) enum ResolvedShader<'a> {
    Solid([u8; 4]),
    Linear {
        num_dx: f64,
        num_dy: f64,
        num_0: f64,
        len_sq: f64,
        spread: IrSpreadMethod,
        stops: StopTable<'a>,
    },
    Radial {
        inv_ctm: [f64; 6],
        fx: f64,
        fy: f64,
        spread: IrSpreadMethod,
        stops: StopTable<'a>,
    },
}

/// Resolves an [`IrPaint`] into a [`ResolvedShader`] without allocating.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_paint<'a>(
    paint: IrPaint,
    opacity: f32,
    current_color: [u8; 4],
    ctm: [f32; 6],
    local_bounds: impl FnOnce() -> Option<[f32; 4]>,
    fetch_gradient: impl FnOnce(u16) -> Option<GradientInput<'a>>,
) -> Option<ResolvedShader<'a>> {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return None;
    }
    match paint {
        IrPaint::None => None,
        IrPaint::Solid(c) => {
            let mut rgba = c.resolve(current_color);
            rgba[3] = roundf(rgba[3] as f32 * opacity).clamp(0.0, 255.0) as u8;
            if rgba[3] == 0 {
                None
            } else {
                Some(ResolvedShader::Solid(rgba))
            }
        }
        IrPaint::Gradient(idx) => {
            let grad = fetch_gradient(idx)?;
            let mut inline = [(0.0f32, [0u8; 4]); INLINE_STOPS];
            let mut stop_count = 0usize;
            let mut first_offset = 0.0f32;
            let mut first_rgba = [0u8; 4];
            let mut last_offset = 1.0f32;
            let mut last_rgba = [0u8; 4];

            let (kind, user_space_on_use, spread, transform, stop_table) = match grad {
                GradientInput::Stream(g) => {
                    for s in g.stops {
                        if stop_count >= MAX_STOPS {
                            break;
                        }
                        let resolved = resolve_stop(s, current_color, opacity);
                        if stop_count == 0 {
                            first_offset = resolved.0;
                            first_rgba = resolved.1;
                        }
                        last_offset = resolved.0;
                        last_rgba = resolved.1;
                        if stop_count < INLINE_STOPS {
                            inline[stop_count] = resolved;
                        }
                        stop_count += 1;
                    }
                    let table = if stop_count <= INLINE_STOPS {
                        StopTable::Inline {
                            stops: inline,
                            count: stop_count,
                        }
                    } else {
                        StopTable::Stream {
                            iter: g.stops,
                            first_offset,
                            first_rgba,
                            last_offset,
                            last_rgba,
                            current_color,
                            opacity,
                        }
                    };
                    (g.kind, g.user_space_on_use, g.spread, g.transform, table)
                }
                #[cfg(feature = "alloc")]
                GradientInput::Owned(g) => {
                    let capped = g.stops.len().min(MAX_STOPS);
                    for &s in &g.stops[..capped] {
                        let resolved = resolve_stop(s, current_color, opacity);
                        if stop_count == 0 {
                            first_rgba = resolved.1;
                        }
                        last_rgba = resolved.1;
                        if stop_count < INLINE_STOPS {
                            inline[stop_count] = resolved;
                        }
                        stop_count += 1;
                    }
                    let table = if stop_count <= INLINE_STOPS {
                        StopTable::Inline {
                            stops: inline,
                            count: stop_count,
                        }
                    } else {
                        StopTable::Owned {
                            stops: &g.stops[..capped],
                            current_color,
                            opacity,
                        }
                    };
                    (g.kind, g.user_space_on_use, g.spread, g.transform, table)
                }
            };
            if stop_count == 0 {
                return None;
            }
            if stop_count == 1 {
                return if first_rgba[3] == 0 {
                    None
                } else {
                    Some(ResolvedShader::Solid(first_rgba))
                };
            }

            let base_f64 = if user_space_on_use {
                [
                    f64::from(ctm[0]),
                    f64::from(ctm[1]),
                    f64::from(ctm[2]),
                    f64::from(ctm[3]),
                    f64::from(ctm[4]),
                    f64::from(ctm[5]),
                ]
            } else {
                let b = local_bounds()?;
                let bw = f64::from(b[2]) - f64::from(b[0]);
                let bh = f64::from(b[3]) - f64::from(b[1]);
                if !bw.is_finite() || !bh.is_finite() || bw <= 0.0 || bh <= 0.0 {
                    return None;
                }
                mul_affine_f64(
                    [
                        f64::from(ctm[0]),
                        f64::from(ctm[1]),
                        f64::from(ctm[2]),
                        f64::from(ctm[3]),
                        f64::from(ctm[4]),
                        f64::from(ctm[5]),
                    ],
                    [bw, 0.0, 0.0, bh, f64::from(b[0]), f64::from(b[1])],
                )
            };
            let tr_f64 = [
                f64::from(transform[0]),
                f64::from(transform[1]),
                f64::from(transform[2]),
                f64::from(transform[3]),
                f64::from(transform[4]),
                f64::from(transform[5]),
            ];
            let m = mul_affine_f64(base_f64, tr_f64);

            match kind {
                IrGradientKind::Linear { x1, y1, x2, y2 } => {
                    let det = m[0] * m[3] - m[1] * m[2];
                    if !det.is_finite() || det == 0.0 {
                        return None;
                    }
                    let dx = f64::from(x2) - f64::from(x1);
                    let dy = f64::from(y2) - f64::from(y1);
                    let max_d = libm::fabs(dx).max(libm::fabs(dy));
                    if max_d == 0.0 || !max_d.is_finite() {
                        return if last_rgba[3] == 0 {
                            None
                        } else {
                            Some(ResolvedShader::Solid(last_rgba))
                        };
                    }
                    let raw_len_sq = dx * dx + dy * dy;
                    let (sdx, sdy, len_sq, scale) = if raw_len_sq.is_finite() && raw_len_sq > 0.0 {
                        (dx, dy, raw_len_sq, 1.0)
                    } else {
                        let sdx = dx / max_d;
                        let sdy = dy / max_d;
                        (sdx, sdy, sdx * sdx + sdy * sdy, max_d)
                    };
                    let ox = m[4] + m[0] * f64::from(x1) + m[2] * f64::from(y1);
                    let oy = m[5] + m[1] * f64::from(x1) + m[3] * f64::from(y1);
                    let sign = if det < 0.0 { -1.0 } else { 1.0 };
                    let num_dx = sign * (m[3] * sdx - m[1] * sdy);
                    let num_dy = sign * (-m[2] * sdx + m[0] * sdy);
                    let num_0 =
                        sign * ((-m[3] * ox + m[2] * oy) * sdx + (m[1] * ox - m[0] * oy) * sdy);
                    let denom = sign * det * len_sq * scale;
                    if !num_dx.is_finite()
                        || !num_dy.is_finite()
                        || !num_0.is_finite()
                        || !denom.is_finite()
                        || denom <= 0.0
                    {
                        return if last_rgba[3] == 0 {
                            None
                        } else {
                            Some(ResolvedShader::Solid(last_rgba))
                        };
                    }
                    Some(ResolvedShader::Linear {
                        num_dx,
                        num_dy,
                        num_0,
                        len_sq: denom,
                        spread,
                        stops: stop_table,
                    })
                }
                IrGradientKind::Radial { cx, cy, r, fx, fy } => {
                    let det_m = m[0] * m[3] - m[1] * m[2];
                    if !det_m.is_finite() || det_m == 0.0 {
                        return None;
                    }
                    let r64 = f64::from(r);
                    if !r64.is_finite() || r64 <= 0.0 {
                        return if last_rgba[3] == 0 {
                            None
                        } else {
                            Some(ResolvedShader::Solid(last_rgba))
                        };
                    }
                    // Normalize to the unit circle centered at `(0, 0)` with `r = 1` in `f64`
                    // so small `r` paired with large `gradientTransform` scale (and vice versa)
                    // is scale-invariant. Only if `m_unit` itself fails inversion do we inspect
                    // `det_m` to distinguish a near-singular transform from a degenerate tiny `r`.
                    let m_unit = mul_affine_f64(m, [r64, 0.0, 0.0, r64, f64::from(cx), f64::from(cy)]);
                    let Some(inv_ctm) = invert_affine_f64(m_unit) else {
                        if det_m.abs() <= 1e-24 || last_rgba[3] == 0 {
                            return None;
                        }
                        return Some(ResolvedShader::Solid(last_rgba));
                    };
                    let mut fdx = (f64::from(fx) - f64::from(cx)) / r64;
                    let mut fdy = (f64::from(fy) - f64::from(cy)) / r64;
                    let fdist_sq = fdx * fdx + fdy * fdy;
                    const MAX_R: f64 = 1.0 - 1e-6;
                    if fdist_sq > MAX_R * MAX_R {
                        let scale = MAX_R / sqrt_f64(fdist_sq);
                        fdx *= scale;
                        fdy *= scale;
                    }
                    Some(ResolvedShader::Radial {
                        inv_ctm,
                        fx: fdx,
                        fy: fdy,
                        spread,
                        stops: stop_table,
                    })
                }
            }
        }
    }
}

#[inline]
fn mul_affine_f64(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

#[inline]
fn invert_affine_f64(m: [f64; 6]) -> Option<[f64; 6]> {
    let [a, b, c, d, e, f] = m;
    let det = a * d - b * c;
    if !det.is_finite() || det.abs() <= 1e-24 {
        return None;
    }
    let inv = 1.0 / det;
    let out = [
        d * inv,
        -b * inv,
        -c * inv,
        a * inv,
        (c * f - d * e) * inv,
        (b * e - a * f) * inv,
    ];
    if out.iter().all(|v| v.is_finite()) {
        Some(out)
    } else {
        None
    }
}

#[inline]
fn resolve_stop(s: IrGradientStop, current_color: [u8; 4], opacity: f32) -> (f32, [u8; 4]) {
    let mut rgba = s.color.resolve(current_color);
    rgba[3] = roundf(rgba[3] as f32 * s.opacity.clamp(0.0, 1.0) * opacity).clamp(0.0, 255.0) as u8;
    (s.offset.clamp(0.0, 1.0), rgba)
}

impl ResolvedShader<'_> {
    /// Blends one horizontal rasterized span `[x .. x + len)` at scanline `y` onto `surface`.
    pub(crate) fn shade_span(
        &self,
        y: u32,
        x: u32,
        len: u32,
        cov: u8,
        surface: &mut impl Surface,
    ) {
        match self {
            Self::Solid(rgba) => {
                surface.blend_solid_span(y, x, len, *rgba, cov);
            }
            Self::Linear {
                num_dx,
                num_dy,
                num_0,
                len_sq,
                spread,
                stops,
            } => {
                let mut buf = [[0u8; 4]; 64];
                let mut cur_x = x;
                let end_x = x.saturating_add(len);
                let py = f64::from(y) + 0.5;
                let row_num = *num_0 + py * *num_dy;
                let step_num = *num_dx;
                let denom = *len_sq;
                if matches!(spread, IrSpreadMethod::Pad)
                    && step_num >= 0.0
                    && let StopTable::Stream {
                        iter,
                        first_offset: _,
                        first_rgba: _,
                        last_offset,
                        last_rgba,
                        current_color,
                        opacity,
                    } = stops
                {
                    let mut cursor = StreamStopCursor::new(
                        *iter,
                        *last_offset,
                        *last_rgba,
                        *current_color,
                        *opacity,
                    );
                    while cur_x < end_x {
                        let chunk = ((end_x - cur_x) as usize).min(buf.len());
                        for (i, dst) in buf[..chunk].iter_mut().enumerate() {
                            let t = (row_num + (f64::from(cur_x + i as u32) + 0.5) * step_num) / denom;
                            let u = if t.is_nan() { 0.0 } else { t };
                            *dst = cursor.sample_monotonic(u);
                        }
                        surface.blend_rgba_span(y, cur_x, &buf[..chunk], cov);
                        cur_x += chunk as u32;
                    }
                    return;
                }
                while cur_x < end_x {
                    let chunk = ((end_x - cur_x) as usize).min(buf.len());
                    for (i, dst) in buf[..chunk].iter_mut().enumerate() {
                        let t = (row_num + (f64::from(cur_x + i as u32) + 0.5) * step_num) / denom;
                        *dst = stops.sample(apply_spread(t, *spread));
                    }
                    surface.blend_rgba_span(y, cur_x, &buf[..chunk], cov);
                    cur_x += chunk as u32;
                }
            }
            Self::Radial {
                inv_ctm,
                fx,
                fy,
                spread,
                stops,
            } => {
                let mut buf = [[0u8; 4]; 64];
                let mut cur_x = x;
                let end_x = x.saturating_add(len);
                let py = f64::from(y) + 0.5;
                let f_sq = *fx * *fx + *fy * *fy;
                let c = f_sq - 1.0; // Strictly negative because `|f| <= 0.999`.
                let neg_c = 1.0 - f_sq;
                let concentric = f_sq < 1e-20;
                while cur_x < end_x {
                    let chunk = ((end_x - cur_x) as usize).min(buf.len());
                    for (i, dst) in buf[..chunk].iter_mut().enumerate() {
                        let px = f64::from(cur_x + i as u32) + 0.5;
                        let gx = inv_ctm[0] * px + inv_ctm[2] * py + inv_ctm[4];
                        let gy = inv_ctm[1] * px + inv_ctm[3] * py + inv_ctm[5];
                        let t = if concentric {
                            sqrt_f64(gx * gx + gy * gy)
                        } else {
                            let dx = gx - *fx;
                            let dy = gy - *fy;
                            let a = dx * dx + dy * dy;
                            if a == 0.0 {
                                0.0
                            } else {
                                let b = dx * *fx + dy * *fy;
                                let disc = (b * b - a * c).max(0.0);
                                let root = sqrt_f64(disc);
                                // Choose the cancellation-free algebraic form by sign of `b`.
                                if b >= 0.0 {
                                    (b + root) / neg_c
                                } else {
                                    a / (-b + root)
                                }
                            }
                        };
                        *dst = stops.sample(apply_spread(t, *spread));
                    }
                    surface.blend_rgba_span(y, cur_x, &buf[..chunk], cov);
                    cur_x += chunk as u32;
                }
            }
        }
    }
}

#[inline]
fn apply_spread(t: f64, spread: IrSpreadMethod) -> f64 {
    if t.is_nan() {
        return 0.0;
    }
    if t.is_infinite() {
        return match spread {
            IrSpreadMethod::Pad => {
                if t.is_sign_positive() {
                    f64::INFINITY
                } else {
                    f64::NEG_INFINITY
                }
            }
            IrSpreadMethod::Repeat | IrSpreadMethod::Reflect => 0.0,
        };
    }
    match spread {
        // Keep unclamped `t` for Pad so stop sampling distinguishes `t < first_offset` from `t == first_offset`.
        IrSpreadMethod::Pad => t,
        IrSpreadMethod::Repeat => (t - libm::floor(t)).clamp(0.0, 1.0),
        IrSpreadMethod::Reflect => {
            let f = t - libm::floor(t * 0.5) * 2.0;
            if f > 1.0 {
                (2.0 - f).clamp(0.0, 1.0)
            } else {
                f.clamp(0.0, 1.0)
            }
        }
    }
}

#[inline]
fn lerp_stop_rgba(o0: f32, c0: [u8; 4], o1: f32, c1: [u8; 4], t: f64) -> [u8; 4] {
    let o0_64 = f64::from(o0);
    let o1_64 = f64::from(o1);
    let span = o1_64 - o0_64;
    let f = if span > 0.0 {
        let ratio = (t - o0_64) / span;
        if ratio.is_finite() {
            ratio.clamp(0.0, 1.0) as f32
        } else if t >= o1_64 {
            1.0
        } else {
            0.0
        }
    } else {
        1.0
    };
    let lerp = |a: u8, b: u8| roundf(a as f32 + (b as f32 - a as f32) * f).clamp(0.0, 255.0) as u8;
    [
        lerp(c0[0], c1[0]),
        lerp(c0[1], c1[1]),
        lerp(c0[2], c1[2]),
        lerp(c0[3], c1[3]),
    ]
}

struct StreamStopCursor<'a> {
    iter: GradientStopIter<'a>,
    prev: (f32, [u8; 4]),
    cur: (f32, [u8; 4]),
    exhausted: bool,
    last_offset: f32,
    last_rgba: [u8; 4],
    current_color: [u8; 4],
    opacity: f32,
}

impl<'a> StreamStopCursor<'a> {
    fn new(
        mut iter: GradientStopIter<'a>,
        last_offset: f32,
        last_rgba: [u8; 4],
        current_color: [u8; 4],
        opacity: f32,
    ) -> Self {
        let first = iter
            .next()
            .map(|s| resolve_stop(s, current_color, opacity))
            .unwrap_or((0.0, last_rgba));
        let (cur, exhausted) = match iter.next() {
            Some(s) => (resolve_stop(s, current_color, opacity), false),
            None => (first, true),
        };
        Self {
            iter,
            prev: first,
            cur,
            exhausted,
            last_offset,
            last_rgba,
            current_color,
            opacity,
        }
    }

    #[inline]
    fn sample_monotonic(&mut self, t: f64) -> [u8; 4] {
        if t < f64::from(self.prev.0) {
            return self.prev.1;
        }
        if t >= f64::from(self.last_offset) {
            return self.last_rgba;
        }
        while !self.exhausted && t >= f64::from(self.cur.0) {
            self.prev = self.cur;
            match self.iter.next() {
                Some(s) => self.cur = resolve_stop(s, self.current_color, self.opacity),
                None => self.exhausted = true,
            }
        }
        if self.exhausted {
            self.last_rgba
        } else {
            lerp_stop_rgba(self.prev.0, self.prev.1, self.cur.0, self.cur.1, t)
        }
    }
}

impl StopTable<'_> {
    #[inline]
    fn sample(&self, t: f64) -> [u8; 4] {
        match self {
            Self::Inline { stops, count } => sample_resolved_stops(&stops[..*count], t),
            Self::Stream {
                iter,
                first_offset,
                first_rgba,
                last_offset,
                last_rgba,
                current_color,
                opacity,
            } => {
                if t < f64::from(*first_offset) {
                    return *first_rgba;
                }
                if t >= f64::from(*last_offset) {
                    return *last_rgba;
                }
                let mut prev: Option<(f32, [u8; 4])> = None;
                for s in *iter {
                    let cur = resolve_stop(s, *current_color, *opacity);
                    match prev {
                        None => {
                            if t < f64::from(cur.0) {
                                return cur.1;
                            }
                        }
                        Some((o0, c0)) => {
                            if t < f64::from(cur.0) {
                                return lerp_stop_rgba(o0, c0, cur.0, cur.1, t);
                            }
                        }
                    }
                    prev = Some(cur);
                }
                *last_rgba
            }
            #[cfg(feature = "alloc")]
            Self::Owned {
                stops,
                current_color,
                opacity,
            } => {
                if stops.is_empty() {
                    return [0, 0, 0, 0];
                }
                let first = resolve_stop(stops[0], *current_color, *opacity);
                if t < f64::from(first.0) || stops.len() == 1 {
                    return first.1;
                }
                let last = resolve_stop(stops[stops.len() - 1], *current_color, *opacity);
                if t >= f64::from(last.0) {
                    return last.1;
                }
                let idx = stops.partition_point(|s| f64::from(s.offset.clamp(0.0, 1.0)) <= t);
                let hi = idx.clamp(1, stops.len() - 1);
                let (o0, c0) = resolve_stop(stops[hi - 1], *current_color, *opacity);
                let (o1, c1) = resolve_stop(stops[hi], *current_color, *opacity);
                lerp_stop_rgba(o0, c0, o1, c1, t)
            }
        }
    }
}

#[inline]
fn sample_resolved_stops(stops: &[(f32, [u8; 4])], t: f64) -> [u8; 4] {
    let n = stops.len();
    if n == 0 {
        return [0, 0, 0, 0];
    }
    if t < f64::from(stops[0].0) || n == 1 {
        return stops[0].1;
    }
    let last = stops[n - 1];
    if t >= f64::from(last.0) {
        return last.1;
    }
    if n == 2 {
        return lerp_stop_rgba(stops[0].0, stops[0].1, stops[1].0, stops[1].1, t);
    }
    let hi = if n <= 8 {
        let mut idx = 1;
        while idx < n - 1 && f64::from(stops[idx].0) <= t {
            idx += 1;
        }
        idx
    } else {
        stops
            .partition_point(|s| f64::from(s.0) <= t)
            .clamp(1, n - 1)
    };
    let (o0, c0) = stops[hi - 1];
    let (o1, c1) = stops[hi];
    lerp_stop_rgba(o0, c0, o1, c1, t)
}
