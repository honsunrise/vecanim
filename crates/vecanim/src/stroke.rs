//! Pure-Rust `#![no_std]` zero-allocation stroke expander (caps, joins, miters, dashes).
//!
//! Expands stroked vector geometry in local user space into consistently-oriented
//! closed polygons, transforms them by `ctm`, and feeds edges directly into [`EdgeSink`].

use core::f32::consts::PI;

#[cfg(feature = "alloc")]
use vecanim_ir::IrGeom;
use vecanim_ir::math::{atan2f, ceilf, cosf, fabsf, hypotf, sinf, sqrtf, transform_point};
use vecanim_ir::{F32Iter, GeomRef, IrLineCap, IrLineJoin, IrPathCmd, MAX_DASHES};

#[cfg(feature = "alloc")]
use crate::geom::for_each_owned_geom_cmd;
use crate::geom::{
    DEVICE_FLATNESS, STROKE_FLATNESS, affine_max_scale, flatten_cubic, flatten_cubic_dev_y_clipped,
    flatten_cubic_stroke_y_clipped, flatten_quad, flatten_quad_dev_y_clipped, flatten_quad_stroke_y_clipped,
    for_each_geom_cmd,
};
use crate::raster::{EdgeFeeder, EdgeSink};

/// Compact inline stack cache for dash patterns (128 bytes instead of 4 KB).
const INLINE_DASHES: usize = 32;

/// Fallback step cap only when an `EdgeSink` provides no clip bounds.
const UNCLIPPED_DASH_STEP_CAP: u32 = 1_048_576;

/// Borrowed dasharray source (Flash stream or owned slice).
#[derive(Clone, Copy)]
pub(crate) enum StrokeDash<'a> {
    Stream(F32Iter<'a>),
    #[cfg(feature = "alloc")]
    Slice(&'a [f32]),
}

/// Stroke styling parameters in local user space.
#[derive(Clone, Copy)]
pub(crate) struct StrokeStyle<'a> {
    pub width: f32,
    pub cap: IrLineCap,
    pub join: IrLineJoin,
    pub miter_limit: f32,
    pub dasharray: StrokeDash<'a>,
    pub dashoffset: f32,
}

#[derive(Clone, Copy)]
enum DashStorage<'a> {
    Inline {
        buf: [f32; INLINE_DASHES],
        len: usize,
    },
    Stream {
        iter: F32Iter<'a>,
        len: usize,
    },
    #[cfg(feature = "alloc")]
    Slice(&'a [f32]),
}

impl DashStorage<'_> {
    #[inline]
    fn get(&self, idx: usize) -> f64 {
        match self {
            Self::Inline { buf, len } => buf[idx % *len] as f64,
            Self::Stream { iter, len } => {
                let mut it = *iter;
                it.nth(idx % *len).unwrap_or(0.0) as f64
            },
            #[cfg(feature = "alloc")]
            Self::Slice(s) => s[idx % s.len()] as f64,
        }
    }
}

/// Zero-cost edge feeder for a borrowed [`GeomRef`] stroke.
pub(crate) struct StrokedGeom<'a> {
    pub(crate) geom: GeomRef<'a>,
    pub(crate) style: StrokeStyle<'a>,
    pub(crate) ctm: [f32; 6],
}

impl EdgeFeeder for StrokedGeom<'_> {
    #[inline]
    fn feed<S: EdgeSink>(&mut self, sink: &mut S) {
        feed_stroked_with(self.style, self.ctm, sink, |f| for_each_geom_cmd(self.geom, f));
    }
}

/// Zero-cost edge feeder for an owned [`IrGeom`] stroke.
#[cfg(feature = "alloc")]
pub(crate) struct OwnedStrokedGeom<'a> {
    pub(crate) geom: &'a IrGeom,
    pub(crate) style: StrokeStyle<'a>,
    pub(crate) ctm: [f32; 6],
}

#[cfg(feature = "alloc")]
impl EdgeFeeder for OwnedStrokedGeom<'_> {
    #[inline]
    fn feed<S: EdgeSink>(&mut self, sink: &mut S) {
        feed_stroked_with(self.style, self.ctm, sink, |f| for_each_owned_geom_cmd(self.geom, f));
    }
}

/// Returns `Some(scale)` when `ctm` is a uniform similarity transform (rotation + uniform scale +
/// optional reflection + translation), allowing stroke expansion directly in device space with
/// exact geometry and zero per-segment affine transforms.
#[inline]
fn uniform_similarity_scale(ctm: [f32; 6]) -> Option<f32> {
    let [a, b, c, d, e, f] = ctm;
    if !(a.is_finite() && b.is_finite() && c.is_finite() && d.is_finite() && e.is_finite() && f.is_finite()) {
        return None;
    }
    let sx2 = a * a + b * b;
    let sy2 = c * c + d * d;
    if sx2 <= 1e-8 || sx2 >= 1e12 || sy2 <= 1e-8 || sy2 >= 1e12 {
        return None;
    }
    let dot = a * c + b * d;
    if fabsf(sx2 - sy2) <= 1e-4 * sx2 && fabsf(dot) <= 1e-4 * sx2 {
        Some(sqrtf(sx2))
    } else {
        None
    }
}

fn feed_stroked_with<S: EdgeSink>(
    style: StrokeStyle<'_>,
    ctm: [f32; 6],
    sink: &mut S,
    walk: impl FnOnce(&mut dyn FnMut(IrPathCmd)),
) {
    if !style.width.is_finite() || style.width <= 0.0 {
        return;
    }
    let scale = affine_max_scale(ctm);
    let user_tol = (STROKE_FLATNESS / scale).clamp(1e-4, 0.5);
    let tol_sq = user_tol * user_tol;
    let hw = style.width * 0.5;
    let hw_dev = hw * scale;

    // Validate dash pattern and cache up to INLINE_DASHES (128 B) on stack.
    let mut inline_buf = [0.0f32; INLINE_DASHES];
    let mut dash_len = 0usize;
    let mut dash_invalid = false;
    let mut sum = 0.0f64;
    let mut on_sum = 0.0f64;

    match style.dasharray {
        StrokeDash::Stream(iter) => {
            for d in iter {
                if !d.is_finite() || d < 0.0 {
                    dash_invalid = true;
                    break;
                }
                if dash_len < MAX_DASHES {
                    if dash_len < INLINE_DASHES {
                        inline_buf[dash_len] = d;
                    }
                    sum += d as f64;
                    if dash_len.is_multiple_of(2) {
                        on_sum += d as f64;
                    }
                    dash_len += 1;
                }
            }
        },
        #[cfg(feature = "alloc")]
        StrokeDash::Slice(slice) => {
            for &d in slice.iter().take(MAX_DASHES) {
                if !d.is_finite() || d < 0.0 {
                    dash_invalid = true;
                    break;
                }
                if dash_len < INLINE_DASHES {
                    inline_buf[dash_len] = d;
                }
                sum += d as f64;
                if dash_len.is_multiple_of(2) {
                    on_sum += d as f64;
                }
                dash_len += 1;
            }
        },
    }

    let mut has_dashes = false;
    let mut pattern_period = 0.0f64;
    let mut pattern_count = 0usize;
    let mut eff_on_sum = 0.0f64;
    if !dash_invalid && dash_len > 0 {
        // Odd-length SVG dasharray is implicitly doubled (handled virtually via modulo).
        let is_odd = dash_len % 2 == 1;
        pattern_count = if is_odd { dash_len * 2 } else { dash_len };
        pattern_period = if is_odd { sum * 2.0 } else { sum };
        eff_on_sum = if is_odd { sum } else { on_sum };
        if pattern_period > 0.0 {
            if eff_on_sum <= 0.0 && matches!(style.cap, IrLineCap::Butt) {
                return;
            }
            if pattern_period > 1e-9 && pattern_period * (scale as f64) >= 0.05 {
                has_dashes = true;
            } else {
                // Sub-pixel dash period: collapse to invisible (all-off Butt) or solid stroke.
                if eff_on_sum <= 1e-9 && matches!(style.cap, IrLineCap::Butt) {
                    return;
                }
                has_dashes = false;
            }
        }
    }

    let dashes = if dash_len <= INLINE_DASHES {
        DashStorage::Inline {
            buf: inline_buf,
            len: dash_len.max(1),
        }
    } else {
        match style.dasharray {
            StrokeDash::Stream(iter) => DashStorage::Stream { iter, len: dash_len },
            #[cfg(feature = "alloc")]
            StrokeDash::Slice(slice) => DashStorage::Slice(&slice[..dash_len]),
        }
    };

    let round_chord_dot_thresh = {
        let radius = hw_dev.max(0.5);
        if radius > DEVICE_FLATNESS {
            let cos_half = (1.0 - DEVICE_FLATNESS / radius).clamp(-1.0, 1.0);
            2.0 * cos_half * cos_half - 1.0
        } else {
            -1.0
        }
    };
    // For smooth curve vertices with `Miter` joins, a single bevel chord deviates from the
    // outer miter apex by `hw_dev * (1 - cos(theta)) / (2 * cos(theta/2)) <= 0.08 px`.
    let miter_chord_dot_thresh = {
        let radius = hw_dev.max(0.5);
        (1.0 - (0.16 / radius).min(0.25)).clamp(0.75, 0.9999)
    };

    let (clip_y_min, clip_y_max) = if !has_dashes && let Some((_, cy0, _, cy1)) = sink.clip_bounds() {
        let y_scale = hypotf(ctm[1], ctm[3]);
        let y_pad = hw * y_scale * style.miter_limit.max(1.5) + 2.0;
        (cy0 - y_pad, cy1 + y_pad)
    } else {
        (f32::NEG_INFINITY, f32::INFINITY)
    };

    let dev_sim_scale = if !has_dashes {
        uniform_similarity_scale(ctm)
    } else {
        None
    };
    let dev_mode = dev_sim_scale.is_some();
    let eff_hw = match dev_sim_scale {
        Some(s) => hw * s,
        None => hw,
    };
    let dot_dir = match dev_sim_scale {
        Some(s) if s > 0.0 => (ctm[0] / s, ctm[1] / s),
        _ => (1.0, 0.0),
    };
    let eff_tol_sq = if dev_mode {
        STROKE_FLATNESS * STROKE_FLATNESS
    } else {
        tol_sq
    };
    let eff_ctm = if dev_mode {
        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
    } else {
        ctm
    };

    let mut emitter = StrokeEmitter {
        hw: eff_hw,
        hw_dev,
        is_identity_ctm: dev_mode,
        dot_dir,
        round_chord_dot_thresh,
        miter_chord_dot_thresh,
        clip_y_min,
        clip_y_max,
        cap: style.cap,
        join: style.join,
        miter_limit: style.miter_limit.max(1.0),
        ctm: eff_ctm,
        sink,
        has_dashes,
        dashes,
        pattern_count,
        pattern_period,
        eff_on_sum,
        dashoffset: if style.dashoffset.is_finite() {
            style.dashoffset as f64
        } else {
            0.0
        },
        dash_idx: 0,
        dash_rem: 0.0,
        dash_on: true,
        // Current contiguous stroke run state (1-segment lookahead for zero-alloc non-overlapping ribbon):
        run_active: false,
        pending_gap_end: false,
        run_is_subpath_origin: false,
        run_start: (0.0, 0.0),
        run_first_dir: (0.0, 0.0),
        run_start_l: (0.0, 0.0),
        run_start_r: (0.0, 0.0),
        seg_p0: (0.0, 0.0),
        seg_p1: (0.0, 0.0),
        seg_dir: (0.0, 0.0),
        seg_len: 0.0,
        seg_l0: (0.0, 0.0),
        seg_r0: (0.0, 0.0),
        seg_trim_l: 0.0,
        seg_trim_r: 0.0,
        subpath_has_segs: false,
        subpath_has_draw_cmd: false,
        subpath_had_gap: false,
        subpath_at_origin: false,
        subpath_origin_started_on: false,
        subpath_first_dir: None,
        first_run_deferred_start_cap: false,
        subpath_start: (0.0, 0.0),
        subpath_cur: (0.0, 0.0),
        subpath_open: false,
        has_cur: false,
    };

    if dev_mode {
        let clip_finite = clip_y_min.is_finite();
        walk(&mut |cmd| match cmd {
            IrPathCmd::MoveTo(x, y) => {
                emitter.finish_subpath(false);
                emitter.begin_subpath(transform_point(ctm, x, y));
            },
            IrPathCmd::LineTo(x, y) => {
                let pt = transform_point(ctm, x, y);
                if !emitter.subpath_open && !emitter.has_cur {
                    emitter.begin_subpath(pt);
                } else {
                    if !emitter.subpath_open {
                        let c = emitter.subpath_cur;
                        emitter.begin_subpath(c);
                    }
                    emitter.subpath_has_draw_cmd = true;
                    let p0 = emitter.subpath_cur;
                    emitter.push_segment(p0, pt);
                    emitter.subpath_cur = pt;
                }
            },
            IrPathCmd::QuadTo(x1, y1, x, y) => {
                let p1 = transform_point(ctm, x1, y1);
                let p2 = transform_point(ctm, x, y);
                if !emitter.subpath_open && !emitter.has_cur {
                    emitter.begin_subpath(p2);
                } else {
                    if !emitter.subpath_open {
                        let c = emitter.subpath_cur;
                        emitter.begin_subpath(c);
                    }
                    emitter.subpath_has_draw_cmd = true;
                    let p0 = emitter.subpath_cur;
                    if clip_finite {
                        flatten_quad_stroke_y_clipped(
                            p0,
                            p1,
                            p2,
                            eff_tol_sq,
                            clip_y_min,
                            clip_y_max,
                            &mut |seg| match seg {
                                Some((ax, ay, bx, by)) => emitter.push_segment((ax, ay), (bx, by)),
                                None => {
                                    emitter.end_run_for_clip();
                                    emitter.subpath_at_origin = false;
                                    emitter.subpath_has_segs = true;
                                },
                            },
                        );
                    } else {
                        flatten_quad(p0, p1, p2, eff_tol_sq, &mut |ax, ay, bx, by| {
                            emitter.push_segment((ax, ay), (bx, by));
                        });
                    }
                    emitter.subpath_cur = p2;
                }
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                let p1 = transform_point(ctm, x1, y1);
                let p2 = transform_point(ctm, x2, y2);
                let p3 = transform_point(ctm, x, y);
                if !emitter.subpath_open && !emitter.has_cur {
                    emitter.begin_subpath(p3);
                } else {
                    if !emitter.subpath_open {
                        let c = emitter.subpath_cur;
                        emitter.begin_subpath(c);
                    }
                    emitter.subpath_has_draw_cmd = true;
                    let p0 = emitter.subpath_cur;
                    if clip_finite {
                        flatten_cubic_stroke_y_clipped(
                            p0,
                            p1,
                            p2,
                            p3,
                            eff_tol_sq,
                            clip_y_min,
                            clip_y_max,
                            &mut |seg| match seg {
                                Some((ax, ay, bx, by)) => emitter.push_segment((ax, ay), (bx, by)),
                                None => {
                                    emitter.end_run_for_clip();
                                    emitter.subpath_at_origin = false;
                                    emitter.subpath_has_segs = true;
                                },
                            },
                        );
                    } else {
                        flatten_cubic(p0, p1, p2, p3, eff_tol_sq, &mut |ax, ay, bx, by| {
                            emitter.push_segment((ax, ay), (bx, by));
                        });
                    }
                    emitter.subpath_cur = p3;
                }
            },
            IrPathCmd::Close => {
                if emitter.subpath_open {
                    emitter.subpath_has_draw_cmd = true;
                    let p0 = emitter.subpath_cur;
                    let p1 = emitter.subpath_start;
                    emitter.push_segment(p0, p1);
                    emitter.subpath_cur = p1;
                    emitter.finish_subpath(true);
                }
            },
        });
    } else {
        walk(&mut |cmd| match cmd {
            IrPathCmd::MoveTo(x, y) => {
                emitter.finish_subpath(false);
                emitter.begin_subpath((x, y));
            },
            IrPathCmd::LineTo(x, y) => {
                if !emitter.subpath_open && !emitter.has_cur {
                    emitter.begin_subpath((x, y));
                } else {
                    if !emitter.subpath_open {
                        let c = emitter.subpath_cur;
                        emitter.begin_subpath(c);
                    }
                    emitter.subpath_has_draw_cmd = true;
                    let p0 = emitter.subpath_cur;
                    emitter.push_segment(p0, (x, y));
                    emitter.subpath_cur = (x, y);
                }
            },
            IrPathCmd::QuadTo(x1, y1, x, y) => {
                if !emitter.subpath_open && !emitter.has_cur {
                    emitter.begin_subpath((x, y));
                } else {
                    if !emitter.subpath_open {
                        let c = emitter.subpath_cur;
                        emitter.begin_subpath(c);
                    }
                    emitter.subpath_has_draw_cmd = true;
                    let p0 = emitter.subpath_cur;
                    if !emitter.has_dashes && clip_y_min.is_finite() {
                        flatten_quad_dev_y_clipped(
                            p0,
                            (x1, y1),
                            (x, y),
                            tol_sq,
                            ctm,
                            clip_y_min,
                            clip_y_max,
                            &mut |seg| match seg {
                                Some((ax, ay, bx, by)) => emitter.push_segment((ax, ay), (bx, by)),
                                None => {
                                    emitter.end_run_for_clip();
                                    emitter.subpath_at_origin = false;
                                    emitter.subpath_has_segs = true;
                                },
                            },
                        );
                    } else {
                        flatten_quad(p0, (x1, y1), (x, y), tol_sq, &mut |ax, ay, bx, by| {
                            emitter.push_segment((ax, ay), (bx, by));
                        });
                    }
                    emitter.subpath_cur = (x, y);
                }
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                if !emitter.subpath_open && !emitter.has_cur {
                    emitter.begin_subpath((x, y));
                } else {
                    if !emitter.subpath_open {
                        let c = emitter.subpath_cur;
                        emitter.begin_subpath(c);
                    }
                    emitter.subpath_has_draw_cmd = true;
                    let p0 = emitter.subpath_cur;
                    if !emitter.has_dashes && clip_y_min.is_finite() {
                        flatten_cubic_dev_y_clipped(
                            p0,
                            (x1, y1),
                            (x2, y2),
                            (x, y),
                            tol_sq,
                            ctm,
                            clip_y_min,
                            clip_y_max,
                            &mut |seg| match seg {
                                Some((ax, ay, bx, by)) => emitter.push_segment((ax, ay), (bx, by)),
                                None => {
                                    emitter.end_run_for_clip();
                                    emitter.subpath_at_origin = false;
                                    emitter.subpath_has_segs = true;
                                },
                            },
                        );
                    } else {
                        flatten_cubic(p0, (x1, y1), (x2, y2), (x, y), tol_sq, &mut |ax, ay, bx, by| {
                            emitter.push_segment((ax, ay), (bx, by));
                        });
                    }
                    emitter.subpath_cur = (x, y);
                }
            },
            IrPathCmd::Close => {
                if emitter.subpath_open {
                    emitter.subpath_has_draw_cmd = true;
                    let p0 = emitter.subpath_cur;
                    let p1 = emitter.subpath_start;
                    emitter.push_segment(p0, p1);
                    emitter.subpath_cur = p1;
                    emitter.finish_subpath(true);
                }
            },
        });
    }

    emitter.finish_subpath(false);
}

struct StrokeEmitter<'a, 'd, S: EdgeSink> {
    hw: f32,
    hw_dev: f32,
    is_identity_ctm: bool,
    dot_dir: (f32, f32),
    round_chord_dot_thresh: f32,
    miter_chord_dot_thresh: f32,
    clip_y_min: f32,
    clip_y_max: f32,
    cap: IrLineCap,
    join: IrLineJoin,
    miter_limit: f32,
    ctm: [f32; 6],
    sink: &'a mut S,

    has_dashes: bool,
    dashes: DashStorage<'d>,
    pattern_count: usize,
    pattern_period: f64,
    eff_on_sum: f64,
    dashoffset: f64,
    dash_idx: usize,
    dash_rem: f64,
    dash_on: bool,

    run_active: bool,
    pending_gap_end: bool,
    run_is_subpath_origin: bool,
    run_start: (f32, f32),
    run_first_dir: (f32, f32),
    run_start_l: (f32, f32),
    run_start_r: (f32, f32),
    // Buffered previous segment of the active run (emitted once the next segment or cap arrives).
    seg_p0: (f32, f32),
    seg_p1: (f32, f32),
    seg_dir: (f32, f32),
    seg_len: f32,
    seg_l0: (f32, f32),
    seg_r0: (f32, f32),
    seg_trim_l: f32,
    seg_trim_r: f32,

    subpath_has_segs: bool,
    subpath_has_draw_cmd: bool,
    subpath_had_gap: bool,
    subpath_at_origin: bool,
    subpath_origin_started_on: bool,
    subpath_first_dir: Option<(f32, f32)>,
    first_run_deferred_start_cap: bool,
    subpath_start: (f32, f32),
    subpath_cur: (f32, f32),
    subpath_open: bool,
    has_cur: bool,
}

impl<S: EdgeSink> StrokeEmitter<'_, '_, S> {
    fn reset_dash_state(&mut self) {
        if !self.has_dashes {
            self.dash_on = true;
            return;
        }
        // Normalize dashoffset into [0, pattern_period) using IEEE-754 exact `fmod`.
        let mut off = libm::fmod(self.dashoffset, self.pattern_period);
        if off < 0.0 {
            off += self.pattern_period;
        }
        if !off.is_finite() || off < 0.0 || off >= self.pattern_period {
            off = 0.0;
        }
        let mut idx = 0usize;
        while idx < self.pattern_count {
            let d = self.dashes.get(idx);
            if off < d || (d <= 0.0 && off == 0.0) {
                self.dash_idx = idx;
                self.dash_rem = (d - off).max(0.0);
                self.dash_on = idx.is_multiple_of(2);
                return;
            }
            off -= d;
            idx += 1;
        }
        self.dash_idx = 0;
        self.dash_rem = self.dashes.get(0);
        self.dash_on = true;
    }

    fn advance_dash(&mut self) {
        self.dash_idx = (self.dash_idx + 1) % self.pattern_count;
        self.dash_rem = self.dashes.get(self.dash_idx);
        self.dash_on = self.dash_idx.is_multiple_of(2);
    }

    fn mark_subpath_gap(&mut self) {
        self.subpath_had_gap = true;
    }

    /// Advances dash phase by `dist` user units in O(1) modulo `pattern_period`.
    fn advance_dash_by(&mut self, mut dist: f64) {
        if !self.has_dashes || !dist.is_finite() || dist <= 0.0 {
            return;
        }
        if dist < self.dash_rem {
            self.dash_rem -= dist;
            return;
        }
        self.mark_subpath_gap();
        dist -= self.dash_rem;
        let mut left = dist - libm::floor(dist / self.pattern_period) * self.pattern_period;
        self.advance_dash();
        for _ in 0..self.pattern_count {
            if left < self.dash_rem {
                self.dash_rem -= left;
                return;
            }
            left -= self.dash_rem;
            self.advance_dash();
        }
    }

    /// Intersects the thickened device-space segment with the active raster tile, returning
    /// `(t_enter, t_exit)` in `0.0..=1.0`, or `None` when completely outside the tile.
    fn visible_segment_interval(&self, p0: (f32, f32), p1: (f32, f32)) -> Option<(f64, f64)> {
        let (cx0, cy0, cx1, cy1) = self.sink.clip_bounds()?;
        let user_reach_f = self.hw * self.miter_limit.max(1.5);
        let pad_x_f = user_reach_f * sqrtf(self.ctm[0] * self.ctm[0] + self.ctm[2] * self.ctm[2]) + 2.0;
        let pad_y_f = user_reach_f * sqrtf(self.ctm[1] * self.ctm[1] + self.ctm[3] * self.ctm[3]) + 2.0;
        if pad_x_f.is_finite() && pad_y_f.is_finite() {
            let x0_f = self.ctm[0] * p0.0 + self.ctm[2] * p0.1 + self.ctm[4];
            let y0_f = self.ctm[1] * p0.0 + self.ctm[3] * p0.1 + self.ctm[5];
            let x1_f = self.ctm[0] * p1.0 + self.ctm[2] * p1.1 + self.ctm[4];
            let y1_f = self.ctm[1] * p1.0 + self.ctm[3] * p1.1 + self.ctm[5];
            let min_xf = cx0 - pad_x_f;
            let max_xf = cx1 + pad_x_f;
            let min_yf = cy0 - pad_y_f;
            let max_yf = cy1 + pad_y_f;
            if x0_f >= min_xf
                && x0_f <= max_xf
                && x1_f >= min_xf
                && x1_f <= max_xf
                && y0_f >= min_yf
                && y0_f <= max_yf
                && y1_f >= min_yf
                && y1_f <= max_yf
            {
                return Some((0.0, 1.0));
            }
            if (x0_f < min_xf && x1_f < min_xf)
                || (x0_f > max_xf && x1_f > max_xf)
                || (y0_f < min_yf && y1_f < min_yf)
                || (y0_f > max_yf && y1_f > max_yf)
            {
                return Some((1.0, 0.0));
            }
        }
        let user_reach = (self.hw as f64) * (self.miter_limit.max(1.5) as f64);
        let pad_x = user_reach * libm::hypot(self.ctm[0] as f64, self.ctm[2] as f64) + 2.0;
        let pad_y = user_reach * libm::hypot(self.ctm[1] as f64, self.ctm[3] as f64) + 2.0;
        let min_x = cx0 as f64 - pad_x;
        let max_x = cx1 as f64 + pad_x;
        let min_y = cy0 as f64 - pad_y;
        let max_y = cy1 as f64 + pad_y;

        let x0 = self.ctm[0] as f64 * p0.0 as f64 + self.ctm[2] as f64 * p0.1 as f64 + self.ctm[4] as f64;
        let y0 = self.ctm[1] as f64 * p0.0 as f64 + self.ctm[3] as f64 * p0.1 as f64 + self.ctm[5] as f64;
        let x1 = self.ctm[0] as f64 * p1.0 as f64 + self.ctm[2] as f64 * p1.1 as f64 + self.ctm[4] as f64;
        let y1 = self.ctm[1] as f64 * p1.0 as f64 + self.ctm[3] as f64 * p1.1 as f64 + self.ctm[5] as f64;

        // Liang-Barsky parametric clipping of (x0, y0) -> (x1, y1) against [min_x, max_x] x [min_y, max_y].
        let dx = x1 - x0;
        let dy = y1 - y0;
        let mut t0 = 0.0f64;
        let mut t1 = 1.0f64;
        for (p, q) in [
            (-dx, x0 - min_x),
            (dx, max_x - x0),
            (-dy, y0 - min_y),
            (dy, max_y - y0),
        ] {
            if libm::fabs(p) <= 1e-12 {
                if q < 0.0 {
                    return Some((1.0, 0.0));
                }
            } else {
                let r = q / p;
                if p < 0.0 {
                    if r > t1 {
                        return Some((1.0, 0.0));
                    }
                    if r > t0 {
                        t0 = r;
                    }
                } else {
                    if r < t0 {
                        return Some((1.0, 0.0));
                    }
                    if r < t1 {
                        t1 = r;
                    }
                }
            }
        }
        Some((t0, t1))
    }

    fn begin_subpath(&mut self, p: (f32, f32)) {
        self.subpath_start = p;
        self.subpath_cur = p;
        self.subpath_open = true;
        self.has_cur = true;
        self.subpath_has_segs = false;
        self.subpath_has_draw_cmd = false;
        self.subpath_had_gap = false;
        self.subpath_at_origin = true;
        self.subpath_origin_started_on = false;
        self.subpath_first_dir = None;
        self.first_run_deferred_start_cap = false;
        self.run_active = false;
        self.pending_gap_end = false;
        self.run_is_subpath_origin = false;
        self.reset_dash_state();
        if self.has_dashes && !self.dash_on {
            self.subpath_had_gap = true;
        }
    }

    fn push_segment(&mut self, p0: (f32, f32), p1: (f32, f32)) {
        // Fast hardware-f32 path for non-dashed segments with normal coordinates (avoids two
        // software f64 `libm::hypot` calls per flattened Bezier segment on 32-bit MCUs).
        if !self.has_dashes {
            if self.is_identity_ctm {
                if p0.1.max(p1.1) < self.clip_y_min || p0.1.min(p1.1) > self.clip_y_max {
                    let dx_f = p1.0 - p0.0;
                    let dy_f = p1.1 - p0.1;
                    if dx_f * dx_f + dy_f * dy_f > 1e-12 {
                        self.subpath_has_segs = true;
                        self.end_run_for_clip();
                        self.subpath_at_origin = false;
                    }
                    return;
                }
                let dx_f = p1.0 - p0.0;
                let dy_f = p1.1 - p0.1;
                let len_sq = dx_f * dx_f + dy_f * dy_f;
                if len_sq <= 1e-12 {
                    return;
                }
                if len_sq < 1e18 {
                    self.subpath_has_segs = true;
                    let seg_len = sqrtf(len_sq);
                    let inv_len = 1.0 / seg_len;
                    let dir = (dx_f * inv_len, dy_f * inv_len);
                    if self.subpath_first_dir.is_none() {
                        self.subpath_first_dir = Some(dir);
                    }
                    self.emit_run_segment(p0, p1, dir, seg_len);
                    self.subpath_at_origin = false;
                    return;
                }
            } else {
                if self.clip_y_min.is_finite() {
                    let dy0 = self.ctm[1] * p0.0 + self.ctm[3] * p0.1 + self.ctm[5];
                    let dy1 = self.ctm[1] * p1.0 + self.ctm[3] * p1.1 + self.ctm[5];
                    if dy0.max(dy1) < self.clip_y_min || dy0.min(dy1) > self.clip_y_max {
                        let dx_f = p1.0 - p0.0;
                        let dy_f = p1.1 - p0.1;
                        if dx_f * dx_f + dy_f * dy_f > 1e-12 {
                            self.subpath_has_segs = true;
                            self.end_run_for_clip();
                            self.subpath_at_origin = false;
                        }
                        return;
                    }
                }
                let dx_f = p1.0 - p0.0;
                let dy_f = p1.1 - p0.1;
                let len_sq = dx_f * dx_f + dy_f * dy_f;
                if len_sq > 1e-12 && len_sq < 1e18 {
                    let dev_dx_f = self.ctm[0] * dx_f + self.ctm[2] * dy_f;
                    let dev_dy_f = self.ctm[1] * dx_f + self.ctm[3] * dy_f;
                    let dev_len_sq = dev_dx_f * dev_dx_f + dev_dy_f * dev_dy_f;
                    if dev_len_sq.is_finite() {
                        if dev_len_sq <= 1e-12 {
                            return;
                        }
                        self.subpath_has_segs = true;
                        let seg_len = sqrtf(len_sq);
                        let inv_len = 1.0 / seg_len;
                        let dir = (dx_f * inv_len, dy_f * inv_len);
                        if self.subpath_first_dir.is_none() {
                            self.subpath_first_dir = Some(dir);
                        }
                        self.emit_run_segment(p0, p1, dir, seg_len);
                        self.subpath_at_origin = false;
                        return;
                    }
                }
            }
        }

        let dx = p1.0 as f64 - p0.0 as f64;
        let dy = p1.1 as f64 - p0.1 as f64;
        let len = libm::hypot(dx, dy);
        if !len.is_finite() || len <= 1e-30 {
            return;
        }
        let dev_dx = self.ctm[0] as f64 * dx + self.ctm[2] as f64 * dy;
        let dev_dy = self.ctm[1] as f64 * dx + self.ctm[3] as f64 * dy;
        let dev_len = libm::hypot(dev_dx, dev_dy);
        if !dev_len.is_finite() || dev_len <= 1e-6 {
            return;
        }
        self.subpath_has_segs = true;
        let dir64 = (dx / len, dy / len);
        let dir = (dir64.0 as f32, dir64.1 as f32);
        if self.subpath_first_dir.is_none() {
            self.subpath_first_dir = Some(dir);
        }

        if !self.has_dashes {
            self.emit_run_segment(p0, p1, dir, len as f32);
            self.subpath_at_origin = false;
            return;
        }

        // Collapse sub-pixel dash periods along this segment's device tangent (handles anisotropic scale).
        let seg_scale = dev_len / len;
        if self.pattern_period * seg_scale < 0.05 {
            if self.eff_on_sum <= 1e-9 && matches!(self.cap, IrLineCap::Butt) {
                self.end_run_at_gap();
                self.mark_subpath_gap();
            } else {
                self.emit_run_segment(p0, p1, dir, len as f32);
            }
            self.subpath_at_origin = false;
            self.advance_dash_by(len);
            return;
        }

        // Skip off-tile intervals in O(1) while preserving exact dash phase for subsequent visible dashes.
        let mut dist = 0.0f64;
        let mut end_dist = len;
        if let Some((t_enter, t_exit)) = self.visible_segment_interval(p0, p1) {
            if t_enter >= t_exit {
                self.end_run_for_clip();
                self.subpath_at_origin = false;
                self.advance_dash_by(len);
                return;
            }
            if t_enter > 0.0 {
                self.end_run_for_clip();
                self.subpath_at_origin = false;
                let skip = (t_enter * len).clamp(0.0, len);
                self.advance_dash_by(skip);
                dist = skip;
            }
            if t_exit < 1.0 {
                end_dist = (t_exit * len).clamp(dist, len);
            }
        }

        let eps = (1e-6 / seg_scale.max(1.0)).max(1e-18);
        let mut zero_steps = 0u32;
        let mut total_steps = 0u32;
        let max_zero_steps = self.pattern_count.max(1) as u32;
        while dist < end_dist - eps && zero_steps < max_zero_steps && total_steps < UNCLIPPED_DASH_STEP_CAP {
            total_steps += 1;
            if self.dash_rem <= eps {
                zero_steps += 1;
                // Zero-length "on" dash emits a cap dot for Round/Square.
                if self.dash_on && matches!(self.cap, IrLineCap::Round | IrLineCap::Square) {
                    if self.pending_gap_end {
                        self.end_run_at_gap();
                    }
                    let pt = ((p0.0 as f64 + dir64.0 * dist) as f32, (p0.1 as f64 + dir64.1 * dist) as f32);
                    self.emit_dot_cap(pt, dir);
                }
                self.advance_dash();
                if !self.dash_on {
                    self.mark_subpath_gap();
                    if self.run_active {
                        self.pending_gap_end = true;
                    }
                }
                continue;
            }
            zero_steps = 0;
            let step = (end_dist - dist).min(self.dash_rem);
            let next_dist = dist + step;
            if next_dist <= dist {
                break;
            }
            let a = ((p0.0 as f64 + dir64.0 * dist) as f32, (p0.1 as f64 + dir64.1 * dist) as f32);
            let b = (
                (p0.0 as f64 + dir64.0 * next_dist) as f32,
                (p0.1 as f64 + dir64.1 * next_dist) as f32,
            );
            if self.dash_on {
                if self.pending_gap_end {
                    self.end_run_at_gap();
                }
                self.emit_run_segment(a, b, dir, step as f32);
            } else {
                if self.pending_gap_end {
                    self.end_run_at_gap();
                }
                self.mark_subpath_gap();
            }
            self.subpath_at_origin = false;
            dist = next_dist;
            self.dash_rem -= step;
            if self.dash_rem <= eps {
                self.advance_dash();
                if !self.dash_on {
                    self.mark_subpath_gap();
                    if self.run_active {
                        self.pending_gap_end = true;
                    }
                }
            }
        }

        self.subpath_at_origin = false;
        if dist < len - eps {
            self.end_run_for_clip();
            self.advance_dash_by(len - dist);
        }
    }

    #[inline]
    fn emit_edge(&mut self, a: (f32, f32), b: (f32, f32)) {
        if a == b {
            return;
        }
        if self.is_identity_ctm {
            self.sink.line_to_edge(a.0, a.1, b.0, b.1);
            return;
        }
        let ta = transform_point(self.ctm, a.0, a.1);
        let tb = transform_point(self.ctm, b.0, b.1);
        if ta.0.is_finite() && ta.1.is_finite() && tb.0.is_finite() && tb.1.is_finite() {
            self.sink.line_to_edge(ta.0, ta.1, tb.0, tb.1);
        }
    }

    fn emit_run_segment(&mut self, p0: (f32, f32), p1: (f32, f32), dir: (f32, f32), seg_len: f32) {
        let n = (-dir.1 * self.hw, dir.0 * self.hw);
        let next_l0_raw = (p0.0 + n.0, p0.1 + n.1);
        let next_r0_raw = (p0.0 - n.0, p0.1 - n.1);

        if !self.run_active {
            self.run_active = true;
            self.run_is_subpath_origin = self.subpath_at_origin && !self.subpath_had_gap;
            if self.run_is_subpath_origin {
                self.subpath_origin_started_on = true;
            }
            self.run_start = p0;
            self.run_first_dir = dir;
            self.run_start_l = next_l0_raw;
            self.run_start_r = next_r0_raw;
            self.seg_p0 = p0;
            self.seg_p1 = p1;
            self.seg_dir = dir;
            self.seg_len = seg_len;
            self.seg_l0 = next_l0_raw;
            self.seg_r0 = next_r0_raw;
            self.seg_trim_l = 0.0;
            self.seg_trim_r = 0.0;
            return;
        }

        let v = self.seg_p1;
        let prev_dir = self.seg_dir;
        let prev_n = (-prev_dir.1 * self.hw, prev_dir.0 * self.hw);
        let prev_l1_raw = (v.0 + prev_n.0, v.1 + prev_n.1);
        let prev_r1_raw = (v.0 - prev_n.0, v.1 - prev_n.1);

        let cross_t = prev_dir.0 * dir.1 - prev_dir.1 * dir.0;
        let dot_t = prev_dir.0 * dir.0 + prev_dir.1 * dir.1;

        if fabsf(cross_t) < 1e-5 {
            if dot_t < 0.0 {
                // 180-degree reversal: close the outgoing contour with a reversal cap/butt and
                // start the returning contour cleanly at `p0`.
                self.emit_edge(self.seg_l0, prev_l1_raw);
                self.emit_edge(prev_r1_raw, self.seg_r0);
                if matches!(self.join, IrLineJoin::Round) {
                    let a0 = atan2f(prev_n.1, prev_n.0);
                    self.emit_arc_polyline(v, prev_l1_raw, prev_r1_raw, a0, -PI);
                } else {
                    self.emit_edge(prev_l1_raw, prev_r1_raw);
                }
                self.emit_edge(next_r0_raw, next_l0_raw);
            } else {
                self.emit_edge(self.seg_l0, prev_l1_raw);
                self.emit_edge(prev_l1_raw, next_l0_raw);
                self.emit_edge(next_r0_raw, prev_r1_raw);
                self.emit_edge(prev_r1_raw, self.seg_r0);
            }
            self.seg_p0 = p0;
            self.seg_p1 = p1;
            self.seg_dir = dir;
            self.seg_len = seg_len;
            self.seg_l0 = next_l0_raw;
            self.seg_r0 = next_r0_raw;
            self.seg_trim_l = 0.0;
            self.seg_trim_r = 0.0;
            return;
        }

        // General turn: one side is outer (join), the opposite side is concave inner (miter-trimmed
        // when the inner intersection lies safely within both adjacent segments, eliminating
        // overlapping offset quads and double-counted AA on curved strokes).
        let denom_f = 1.0 + dot_t;
        let (trim_dist, k_f) = if denom_f > 1e-4 {
            let k = self.hw / denom_f;
            (k * fabsf(cross_t), k)
        } else {
            let denom = 1.0 + f64::from(dot_t);
            if denom > 1e-6 {
                let k = f64::from(self.hw) / denom;
                ((k * f64::from(fabsf(cross_t))) as f32, k as f32)
            } else {
                (f32::INFINITY, 0.0)
            }
        };

        let mut next_l0 = next_l0_raw;
        let mut next_r0 = next_r0_raw;
        let mut next_trim_l = 0.0f32;
        let mut next_trim_r = 0.0f32;

        if cross_t > 0.0 {
            // Outer side is RIGHT (`-n`); inner concave side is LEFT (`+n`).
            let can_trim = trim_dist.is_finite()
                && trim_dist <= (self.seg_len - self.seg_trim_l).max(0.0)
                && trim_dist <= seg_len * 0.5;
            if can_trim {
                let m_in = (v.0 + (-prev_dir.1 - dir.1) * k_f, v.1 + (prev_dir.0 + dir.0) * k_f);
                self.emit_edge(self.seg_l0, m_in);
                next_l0 = m_in;
                next_trim_l = trim_dist;
            } else {
                self.emit_edge(self.seg_l0, prev_l1_raw);
                self.emit_edge(prev_l1_raw, v);
                self.emit_edge(v, next_l0_raw);
            }
            // Outer RIGHT contour runs backward: `next_r0_raw -> (outer join) -> prev_r1_raw -> seg_r0`.
            // Merge collinear outer miter edges directly through `m_out` (1 edge instead of 2-3).
            let use_outer_miter = denom_f > 1e-4
                && match self.join {
                    IrLineJoin::Miter => {
                        (2.0 / denom_f) <= (self.miter_limit * self.miter_limit) * (1.0 + 1e-6)
                    },
                    IrLineJoin::Round => dot_t >= self.round_chord_dot_thresh,
                    IrLineJoin::Bevel => false,
                };
            if use_outer_miter {
                let m_out = (v.0 + (prev_dir.1 + dir.1) * k_f, v.1 + (-prev_dir.0 - dir.0) * k_f);
                if m_out.0.is_finite() && m_out.1.is_finite() {
                    self.emit_edge(m_out, self.seg_r0);
                    next_r0 = m_out;
                } else {
                    self.emit_outer_join_edges(
                        v,
                        next_r0_raw,
                        prev_r1_raw,
                        (dir.1, -dir.0),
                        (prev_dir.1, -prev_dir.0),
                    );
                    self.emit_edge(prev_r1_raw, self.seg_r0);
                }
            } else {
                self.emit_outer_join_edges(
                    v,
                    next_r0_raw,
                    prev_r1_raw,
                    (dir.1, -dir.0),
                    (prev_dir.1, -prev_dir.0),
                );
                self.emit_edge(prev_r1_raw, self.seg_r0);
            }
        } else {
            // Outer side is LEFT (`+n`); inner concave side is RIGHT (`-n`).
            let can_trim = trim_dist.is_finite()
                && trim_dist <= (self.seg_len - self.seg_trim_r).max(0.0)
                && trim_dist <= seg_len * 0.5;
            if can_trim {
                let m_in = (v.0 + (prev_dir.1 + dir.1) * k_f, v.1 + (-prev_dir.0 - dir.0) * k_f);
                self.emit_edge(m_in, self.seg_r0);
                next_r0 = m_in;
                next_trim_r = trim_dist;
            } else {
                self.emit_edge(next_r0_raw, v);
                self.emit_edge(v, prev_r1_raw);
                self.emit_edge(prev_r1_raw, self.seg_r0);
            }
            // Outer LEFT contour runs forward: `seg_l0 -> prev_l1_raw -> (outer join) -> next_l0_raw`.
            let use_outer_miter = denom_f > 1e-4
                && match self.join {
                    IrLineJoin::Miter => {
                        (2.0 / denom_f) <= (self.miter_limit * self.miter_limit) * (1.0 + 1e-6)
                    },
                    IrLineJoin::Round => dot_t >= self.round_chord_dot_thresh,
                    IrLineJoin::Bevel => false,
                };
            if use_outer_miter {
                let m_out = (v.0 + (-prev_dir.1 - dir.1) * k_f, v.1 + (prev_dir.0 + dir.0) * k_f);
                if m_out.0.is_finite() && m_out.1.is_finite() {
                    self.emit_edge(self.seg_l0, m_out);
                    next_l0 = m_out;
                } else {
                    self.emit_edge(self.seg_l0, prev_l1_raw);
                    self.emit_outer_join_edges(
                        v,
                        prev_l1_raw,
                        next_l0_raw,
                        (-prev_dir.1, prev_dir.0),
                        (-dir.1, dir.0),
                    );
                }
            } else {
                self.emit_edge(self.seg_l0, prev_l1_raw);
                self.emit_outer_join_edges(
                    v,
                    prev_l1_raw,
                    next_l0_raw,
                    (-prev_dir.1, prev_dir.0),
                    (-dir.1, dir.0),
                );
            }
        }

        self.seg_p0 = p0;
        self.seg_p1 = p1;
        self.seg_dir = dir;
        self.seg_len = seg_len;
        self.seg_l0 = next_l0;
        self.seg_r0 = next_r0;
        self.seg_trim_l = next_trim_l;
        self.seg_trim_r = next_trim_r;
    }

    fn flush_open_run_end(&mut self) {
        let v = self.seg_p1;
        let dir = self.seg_dir;
        let n = (-dir.1 * self.hw, dir.0 * self.hw);
        let l1 = (v.0 + n.0, v.1 + n.1);
        let r1 = (v.0 - n.0, v.1 - n.1);
        self.emit_edge(self.seg_l0, l1);
        self.emit_edge(r1, self.seg_r0);
        self.emit_open_cap(v, l1, r1, dir);
    }

    /// Terminates an active run at a dash gap or band clip while deferring the subpath-origin
    /// start cap until `finish_subpath` determines whether a closed seam joins it.
    fn end_run_at_gap(&mut self) {
        self.pending_gap_end = false;
        if !self.run_active {
            return;
        }
        self.flush_open_run_end();
        if self.run_is_subpath_origin {
            self.first_run_deferred_start_cap = true;
        } else {
            self.emit_open_cap(
                self.run_start,
                self.run_start_r,
                self.run_start_l,
                (-self.run_first_dir.0, -self.run_first_dir.1),
            );
        }
        self.run_active = false;
        self.run_is_subpath_origin = false;
    }

    #[inline]
    fn end_run_for_clip(&mut self) {
        self.end_run_at_gap();
    }

    fn end_run_on_finish(&mut self, closed: bool) {
        self.pending_gap_end = false;
        if closed && self.subpath_origin_started_on && self.run_active {
            let reached_origin = fabsf(self.seg_p1.0 - self.subpath_start.0) <= 1e-3
                && fabsf(self.seg_p1.1 - self.subpath_start.1) <= 1e-3;
            if reached_origin {
                if !self.run_is_subpath_origin {
                    self.emit_open_cap(
                        self.run_start,
                        self.run_start_r,
                        self.run_start_l,
                        (-self.run_first_dir.0, -self.run_first_dir.1),
                    );
                }
                let v = self.subpath_start;
                let last_dir = self.seg_dir;
                let last_n = (-last_dir.1 * self.hw, last_dir.0 * self.hw);
                let last_l1 = (v.0 + last_n.0, v.1 + last_n.1);
                let last_r1 = (v.0 - last_n.0, v.1 - last_n.1);
                self.emit_edge(self.seg_l0, last_l1);
                self.emit_edge(last_r1, self.seg_r0);

                if let Some(first_dir) = self.subpath_first_dir {
                    let first_n = (-first_dir.1 * self.hw, first_dir.0 * self.hw);
                    let first_l0 = (v.0 + first_n.0, v.1 + first_n.1);
                    let first_r0 = (v.0 - first_n.0, v.1 - first_n.1);
                    let cross_t = last_dir.0 * first_dir.1 - last_dir.1 * first_dir.0;
                    let dot_t = last_dir.0 * first_dir.0 + last_dir.1 * first_dir.1;
                    if fabsf(cross_t) < 1e-5 {
                        if dot_t < 0.0 {
                            if matches!(self.join, IrLineJoin::Round) {
                                let a0 = atan2f(last_n.1, last_n.0);
                                self.emit_arc_polyline(v, last_l1, last_r1, a0, -PI);
                            } else {
                                self.emit_edge(last_l1, last_r1);
                            }
                            self.emit_edge(first_r0, first_l0);
                        } else {
                            self.emit_edge(last_l1, first_l0);
                            self.emit_edge(first_r0, last_r1);
                        }
                    } else if cross_t > 0.0 {
                        self.emit_edge(last_l1, v);
                        self.emit_edge(v, first_l0);
                        self.emit_outer_join_edges(
                            v,
                            first_r0,
                            last_r1,
                            (first_dir.1, -first_dir.0),
                            (last_dir.1, -last_dir.0),
                        );
                    } else {
                        self.emit_edge(first_r0, v);
                        self.emit_edge(v, last_r1);
                        self.emit_outer_join_edges(
                            v,
                            last_l1,
                            first_l0,
                            (-last_dir.1, last_dir.0),
                            (-first_dir.1, first_dir.0),
                        );
                    }
                } else {
                    self.emit_open_cap(v, last_l1, last_r1, last_dir);
                }
                self.run_active = false;
                self.run_is_subpath_origin = false;
                self.first_run_deferred_start_cap = false;
                return;
            }
        }
        if self.first_run_deferred_start_cap {
            self.first_run_deferred_start_cap = false;
            if let Some(dir) = self.subpath_first_dir {
                let n = (-dir.1 * self.hw, dir.0 * self.hw);
                let l0 = (self.subpath_start.0 + n.0, self.subpath_start.1 + n.1);
                let r0 = (self.subpath_start.0 - n.0, self.subpath_start.1 - n.1);
                self.emit_open_cap(self.subpath_start, r0, l0, (-dir.0, -dir.1));
            }
        }
        if !self.run_active {
            return;
        }
        self.flush_open_run_end();
        self.emit_open_cap(
            self.run_start,
            self.run_start_r,
            self.run_start_l,
            (-self.run_first_dir.0, -self.run_first_dir.1),
        );
        self.run_active = false;
        self.run_is_subpath_origin = false;
    }

    fn finish_subpath(&mut self, closed: bool) {
        if !self.subpath_open {
            return;
        }
        if !self.subpath_has_segs {
            // Zero-length subpath with a draw/close command (e.g. `M x y Z` or `M x y L x y`):
            // SVG draws Round/Square cap dot, whereas MoveTo-only subpaths emit nothing.
            if self.subpath_has_draw_cmd
                && matches!(self.cap, IrLineCap::Round | IrLineCap::Square)
                && (!self.has_dashes || self.dash_on)
            {
                self.emit_dot_cap(self.subpath_start, self.dot_dir);
            }
        } else {
            self.end_run_on_finish(closed);
        }
        self.subpath_open = false;
        self.subpath_has_segs = false;
        self.subpath_has_draw_cmd = false;
        self.subpath_at_origin = false;
        self.subpath_origin_started_on = false;
        self.subpath_first_dir = None;
        self.first_run_deferred_start_cap = false;
        self.run_active = false;
        self.run_is_subpath_origin = false;
    }

    /// Emits an open cap contour connecting `p_from` to `p_to` around endpoint `p` in direction `out_dir`.
    fn emit_open_cap(&mut self, p: (f32, f32), p_from: (f32, f32), p_to: (f32, f32), out_dir: (f32, f32)) {
        match self.cap {
            IrLineCap::Butt => {
                self.emit_edge(p_from, p_to);
            },
            IrLineCap::Square => {
                let c0 = (p_from.0 + out_dir.0 * self.hw, p_from.1 + out_dir.1 * self.hw);
                let c1 = (p_to.0 + out_dir.0 * self.hw, p_to.1 + out_dir.1 * self.hw);
                self.emit_edge(p_from, c0);
                self.emit_edge(c0, c1);
                self.emit_edge(c1, p_to);
            },
            IrLineCap::Round => {
                let a0 = atan2f(p_from.1 - p.1, p_from.0 - p.0);
                self.emit_arc_polyline(p, p_from, p_to, a0, -PI);
            },
        }
    }

    fn emit_dot_cap(&mut self, p: (f32, f32), dir: (f32, f32)) {
        match self.cap {
            IrLineCap::Butt => {},
            IrLineCap::Square => {
                let a = (p.0 - dir.0 * self.hw, p.1 - dir.1 * self.hw);
                let b = (p.0 + dir.0 * self.hw, p.1 + dir.1 * self.hw);
                let nx = -dir.1 * self.hw;
                let ny = dir.0 * self.hw;
                let q0 = (a.0 + nx, a.1 + ny);
                let q1 = (b.0 + nx, b.1 + ny);
                let q2 = (b.0 - nx, b.1 - ny);
                let q3 = (a.0 - nx, a.1 - ny);
                self.emit_edge(q0, q1);
                self.emit_edge(q1, q2);
                self.emit_edge(q2, q3);
                self.emit_edge(q3, q0);
            },
            IrLineCap::Round => {
                let start = (p.0 + self.hw, p.1);
                self.emit_arc_polyline(p, start, start, 0.0, -2.0 * PI);
            },
        }
    }

    /// Emits outer join contour edges from `q_from` to `q_to` around corner `v` (no interior spokes).
    fn emit_outer_join_edges(
        &mut self,
        v: (f32, f32),
        q_from: (f32, f32),
        q_to: (f32, f32),
        u_from: (f32, f32),
        u_to: (f32, f32),
    ) {
        match self.join {
            IrLineJoin::Bevel => {
                self.emit_edge(q_from, q_to);
            },
            IrLineJoin::Miter => {
                let dot = u_from.0 * u_to.0 + u_from.1 * u_to.1;
                if dot >= self.miter_chord_dot_thresh {
                    self.emit_edge(q_from, q_to);
                    return;
                }
                let denom_f = 1.0 + dot;
                if denom_f > 1e-4 {
                    let ml = self.miter_limit;
                    if (2.0 / denom_f) <= (ml * ml) * (1.0 + 1e-6) {
                        let k = self.hw / denom_f;
                        let mx = v.0 + (u_from.0 + u_to.0) * k;
                        let my = v.1 + (u_from.1 + u_to.1) * k;
                        if mx.is_finite() && my.is_finite() {
                            let m = (mx, my);
                            self.emit_edge(q_from, m);
                            self.emit_edge(m, q_to);
                            return;
                        }
                    }
                    self.emit_edge(q_from, q_to);
                    return;
                }
                let denom =
                    1.0 + f64::from(u_from.0) * f64::from(u_to.0) + f64::from(u_from.1) * f64::from(u_to.1);
                let ml = f64::from(self.miter_limit);
                if denom > 0.0 && (2.0 / denom) <= (ml * ml) * (1.0 + 1e-6) {
                    let k = f64::from(self.hw) / denom;
                    let mx = f64::from(v.0) + (f64::from(u_from.0) + f64::from(u_to.0)) * k;
                    let my = f64::from(v.1) + (f64::from(u_from.1) + f64::from(u_to.1)) * k;
                    if mx.is_finite() && my.is_finite() {
                        let m = (mx as f32, my as f32);
                        self.emit_edge(q_from, m);
                        self.emit_edge(m, q_to);
                        return;
                    }
                }
                self.emit_edge(q_from, q_to);
            },
            IrLineJoin::Round => {
                // Smooth flattened Bezier vertices turn by a few degrees: when a single chord's
                // sagitta is already within `DEVICE_FLATNESS`, skip all trig calls completely.
                let dot = u_from.0 * u_to.0 + u_from.1 * u_to.1;
                if dot >= self.round_chord_dot_thresh {
                    self.emit_edge(q_from, q_to);
                    return;
                }
                let a0 = atan2f(u_from.1, u_from.0);
                let a1 = atan2f(u_to.1, u_to.0);
                let mut sweep = a1 - a0;
                while sweep > 0.0 {
                    sweep -= 2.0 * PI;
                }
                while sweep <= -2.0 * PI {
                    sweep += 2.0 * PI;
                }
                self.emit_arc_polyline(v, q_from, q_to, a0, sweep);
            },
        }
    }

    fn emit_arc_polyline(
        &mut self,
        center: (f32, f32),
        p_from: (f32, f32),
        p_to: (f32, f32),
        start_angle: f32,
        sweep: f32,
    ) {
        let abs_sweep = fabsf(sweep);
        if abs_sweep < 1e-5 {
            self.emit_edge(p_from, p_to);
            return;
        }
        // Choose segment count so chord sagitta error <= 0.15 px in device space.
        let radius = self.hw_dev.max(0.5);
        let max_step = if radius > DEVICE_FLATNESS {
            let cos_half = (1.0 - DEVICE_FLATNESS / radius).clamp(-1.0, 1.0);
            (2.0 * sqrtf((2.0 * (1.0 - cos_half)).max(1e-6))).max(0.04)
        } else {
            0.7
        };
        let steps = (ceilf(abs_sweep / max_step) as u32).clamp(1, 160);
        if steps == 1 {
            self.emit_edge(p_from, p_to);
            return;
        }
        let d_angle = sweep / steps as f32;
        let cd = cosf(d_angle);
        let sd = sinf(d_angle);
        let mut rx = cosf(start_angle) * self.hw;
        let mut ry = sinf(start_angle) * self.hw;

        let mut prev = p_from;
        for _ in 1..steps {
            let nrx = rx * cd - ry * sd;
            let nry = rx * sd + ry * cd;
            rx = nrx;
            ry = nry;
            let next = (center.0 + rx, center.1 + ry);
            self.emit_edge(prev, next);
            prev = next;
        }
        self.emit_edge(prev, p_to);
    }
}
