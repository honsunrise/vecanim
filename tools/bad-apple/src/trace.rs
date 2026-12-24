//! Pure-Rust smooth Bézier silhouette vectorizer for binary/grayscale video frames.
//!
//! Pipeline per frame:
//! 1. Pad the `(w x h)` frame with a 1-pixel zero border so boundary silhouettes close cleanly.
//! 2. Extract iso-contours via Marching Squares with linear edge interpolation at threshold `128`.
//! 3. Chain directed cell segments into closed loops in O(E) and discard sub-pixel speckles.
//! 4. Detect sharp corners (angle threshold) so blades, wings, and ribbons stay crisp while
//!    continuous arcs (apples, faces, moons, hair) receive tangent-preserving smoothing.
//! 5. Fit smooth `CubicTo` Bézier curves (Schneider least-squares fitter) between corners,
//!    emitting compact `LineTo` segments wherever the chord already lies within `tol`.

use std::collections::HashMap;
use vecanim_ir::IrPathCmd;

type EdgeKey = (bool, u16, u16);
type Point = (f32, f32);
type DirectedSeg = (EdgeKey, Point, Point);
type AdjacencyMap = HashMap<EdgeKey, Vec<DirectedSeg>>;

/// Traces silhouette contours at `threshold` (`>= threshold`) of a `(w x h)` grayscale frame into
/// smooth `IrPathCmd` sequences (`LineTo` for straight edges, `CubicTo` for curves) for `FillRule::EvenOdd`.
pub fn trace_frame_contours_at(
    frame: &[u8],
    w: usize,
    h: usize,
    threshold: u8,
    tol: f32,
    min_area: f32,
) -> Vec<IrPathCmd> {
    debug_assert_eq!(frame.len(), w * h);
    let thresh_f = threshold as f32;
    let pw = w + 2;
    let ph = h + 2;
    let mut padded = vec![0u8; pw * ph];
    let mut white_count = 0usize;
    for y in 0..h {
        let src_row = &frame[y * w..(y + 1) * w];
        let dst_row = &mut padded[(y + 1) * pw + 1..(y + 1) * pw + 1 + w];
        for (dst, &v) in dst_row.iter_mut().zip(src_row.iter()) {
            *dst = v;
            if v >= threshold {
                white_count += 1;
            }
        }
    }
    if white_count == 0 {
        return Vec::new();
    }
    if white_count == w * h {
        return vec![
            IrPathCmd::MoveTo(0.0, 0.0),
            IrPathCmd::LineTo(w as f32, 0.0),
            IrPathCmd::LineTo(w as f32, h as f32),
            IrPathCmd::LineTo(0.0, h as f32),
            IrPathCmd::Close,
        ];
    }

    let mut adj: AdjacencyMap = HashMap::new();
    let mut edge_count = 0usize;

    let sample = |gx: usize, gy: usize| -> f32 { padded[gy * pw + gx] as f32 };
    let interp = |v0: f32, v1: f32| -> f32 {
        let denom = v1 - v0;
        if denom.abs() < 1e-3 {
            0.5
        } else {
            ((thresh_f - v0) / denom).clamp(0.02, 0.98)
        }
    };

    for gy in 0..(ph - 1) {
        for gx in 0..(pw - 1) {
            let v_tl = sample(gx, gy);
            let v_tr = sample(gx + 1, gy);
            let v_br = sample(gx + 1, gy + 1);
            let v_bl = sample(gx, gy + 1);

            let c = ((v_tl >= thresh_f) as u8)
                | (((v_tr >= thresh_f) as u8) << 1)
                | (((v_br >= thresh_f) as u8) << 2)
                | (((v_bl >= thresh_f) as u8) << 3);
            if c == 0 || c == 15 {
                continue;
            }

            let x0 = gx as f32 - 0.5;
            let y0 = gy as f32 - 0.5;
            let clamp_pt = |px: f32, py: f32| (px.clamp(0.0, w as f32), py.clamp(0.0, h as f32));

            let e_top = (false, gx as u16, gy as u16);
            let e_right = (true, (gx + 1) as u16, gy as u16);
            let e_bot = (false, gx as u16, (gy + 1) as u16);
            let e_left = (true, gx as u16, gy as u16);

            let p_top = || clamp_pt(x0 + interp(v_tl, v_tr), y0);
            let p_right = || clamp_pt(x0 + 1.0, y0 + interp(v_tr, v_br));
            let p_bot = || clamp_pt(x0 + interp(v_bl, v_br), y0 + 1.0);
            let p_left = || clamp_pt(x0, y0 + interp(v_tl, v_bl));

            let mut push_seg = |a: EdgeKey, pa: Point, b: EdgeKey, pb: Point| {
                adj.entry(a).or_default().push((b, pa, pb));
                edge_count += 1;
            };

            match c {
                1 => push_seg(e_top, p_top(), e_left, p_left()),
                2 => push_seg(e_right, p_right(), e_top, p_top()),
                3 => push_seg(e_right, p_right(), e_left, p_left()),
                4 => push_seg(e_bot, p_bot(), e_right, p_right()),
                5 => {
                    let center = 0.25 * (v_tl + v_tr + v_br + v_bl);
                    if center >= thresh_f {
                        push_seg(e_top, p_top(), e_right, p_right());
                        push_seg(e_bot, p_bot(), e_left, p_left());
                    } else {
                        push_seg(e_top, p_top(), e_left, p_left());
                        push_seg(e_bot, p_bot(), e_right, p_right());
                    }
                },
                6 => push_seg(e_bot, p_bot(), e_top, p_top()),
                7 => push_seg(e_bot, p_bot(), e_left, p_left()),
                8 => push_seg(e_left, p_left(), e_bot, p_bot()),
                9 => push_seg(e_top, p_top(), e_bot, p_bot()),
                10 => {
                    let center = 0.25 * (v_tl + v_tr + v_br + v_bl);
                    if center >= thresh_f {
                        push_seg(e_right, p_right(), e_bot, p_bot());
                        push_seg(e_left, p_left(), e_top, p_top());
                    } else {
                        push_seg(e_right, p_right(), e_top, p_top());
                        push_seg(e_left, p_left(), e_bot, p_bot());
                    }
                },
                11 => push_seg(e_right, p_right(), e_bot, p_bot()),
                12 => push_seg(e_left, p_left(), e_right, p_right()),
                13 => push_seg(e_top, p_top(), e_right, p_right()),
                14 => push_seg(e_left, p_left(), e_top, p_top()),
                _ => {},
            }
        }
    }

    if edge_count == 0 {
        return Vec::new();
    }

    let mut keys: Vec<EdgeKey> = adj.keys().copied().collect();
    keys.sort_unstable();

    let mut cmds = Vec::new();
    for start_key in keys {
        while let Some(first) = adj.get_mut(&start_key).and_then(Vec::pop) {
            let mut ring = Vec::with_capacity(64);
            ring.push(first.1);
            let mut cur_key = first.0;
            let mut last_pt = first.2;
            let mut steps = 0usize;
            while cur_key != start_key && steps <= edge_count {
                steps += 1;
                if dist_sq(*ring.last().unwrap(), last_pt) > 1e-4 {
                    ring.push(last_pt);
                }
                let Some(next) = adj.get_mut(&cur_key).and_then(Vec::pop) else {
                    break;
                };
                cur_key = next.0;
                last_pt = next.2;
            }
            if ring.len() > 2 && dist_sq(ring[0], *ring.last().unwrap()) <= 1e-4 {
                ring.pop();
            }
            if ring.len() < 3 || polygon_area(&ring).abs() < min_area {
                continue;
            }
            emit_smooth_closed_ring(&ring, w as f32, h as f32, tol, &mut cmds);
        }
    }
    cmds
}

fn emit_smooth_closed_ring(raw_ring: &[Point], max_x: f32, max_y: f32, tol: f32, out: &mut Vec<IrPathCmd>) {
    let n = raw_ring.len();
    if n <= 4 {
        out.push(IrPathCmd::MoveTo(q(raw_ring[0].0), q(raw_ring[0].1)));
        for &p in &raw_ring[1..] {
            out.push(IrPathCmd::LineTo(q(p.0), q(p.1)));
        }
        out.push(IrPathCmd::Close);
        return;
    }

    // 1. Identify frame-border vertices (must stay pinned flush to viewport edges) and real
    //    corners using a two-scale detector on a lightly denoised copy of the ring so pixel
    //    staircases and smooth rounded arcs (apples, apple cores, faces) never get false kinks,
    //    while genuine sharp tips (stems, swords, wings, ribbons) stay razor-crisp.
    let on_border = |p: Point| p.0 <= 0.05 || p.0 >= max_x - 0.05 || p.1 <= 0.05 || p.1 >= max_y - 0.05;

    // Lightly denoise raw Marching Squares staircase before measuring angles/tangents.
    let mut smooth_for_angle = raw_ring.to_vec();
    if n >= 12 {
        let mut tmp = vec![(0.0f32, 0.0f32); n];
        for i in 0..n {
            if on_border(raw_ring[i]) {
                tmp[i] = raw_ring[i];
            } else {
                let prev = raw_ring[(i + n - 1) % n];
                let cur = raw_ring[i];
                let next = raw_ring[(i + 1) % n];
                tmp[i] = (
                    0.2 * prev.0 + 0.6 * cur.0 + 0.2 * next.0,
                    0.2 * prev.1 + 0.6 * cur.1 + 0.2 * next.1,
                );
            }
        }
        smooth_for_angle = tmp;
    }

    let k_med = (n / 16).clamp(3, 5).min(n / 2).max(1);
    let k_fine = 2usize.min(n / 2).max(1);
    let mut corner_score = vec![0.0f32; n];
    // Medium-scale corner threshold: ~58 deg (cos = 0.53) avoids false corners on smooth oval caps.
    const MED_CORNER_COS: f32 = 0.53;
    // Fine-scale spike threshold: ~95 deg (cos = -0.09) catches narrow tips like apple stems & hair tips.
    const FINE_SPIKE_COS: f32 = -0.09;
    for i in 0..n {
        let p_cur = smooth_for_angle[i];
        let v1_m = normalize((
            p_cur.0 - smooth_for_angle[(i + n - k_med) % n].0,
            p_cur.1 - smooth_for_angle[(i + n - k_med) % n].1,
        ));
        let v2_m = normalize((
            smooth_for_angle[(i + k_med) % n].0 - p_cur.0,
            smooth_for_angle[(i + k_med) % n].1 - p_cur.1,
        ));
        let dot_m = v1_m.0 * v2_m.0 + v1_m.1 * v2_m.1;

        let v1_f = normalize((
            p_cur.0 - smooth_for_angle[(i + n - k_fine) % n].0,
            p_cur.1 - smooth_for_angle[(i + n - k_fine) % n].1,
        ));
        let v2_f = normalize((
            smooth_for_angle[(i + k_fine) % n].0 - p_cur.0,
            smooth_for_angle[(i + k_fine) % n].1 - p_cur.1,
        ));
        let dot_f = v1_f.0 * v2_f.0 + v1_f.1 * v2_f.1;

        // Require medium corner to also turn locally (dot_f < 0.80) so broad smooth arcs stay G1.
        if (dot_m < MED_CORNER_COS && dot_f < 0.80) || dot_f < FINE_SPIKE_COS {
            corner_score[i] = (1.0 - dot_m).max(1.0 - dot_f);
        }
    }

    // Non-maximum suppression within `k_fine` neighbors to pick exact corner peaks without
    // swallowing adjacent corners on narrow stems or notches.
    let nms_win = k_fine;
    let mut is_corner = vec![false; n];
    for i in 0..n {
        let border_corner = on_border(raw_ring[i])
            && (!on_border(raw_ring[(i + n - 1) % n]) || !on_border(raw_ring[(i + 1) % n]));
        if border_corner {
            is_corner[i] = true;
            continue;
        }
        let s = corner_score[i];
        if s <= 0.0 {
            continue;
        }
        let mut is_peak = true;
        for d in 1..=nms_win {
            if corner_score[(i + n - d) % n] > s || corner_score[(i + d) % n] >= s {
                is_peak = false;
                break;
            }
        }
        if is_peak {
            is_corner[i] = true;
        }
    }

    // 2. Bounded Taubin micro-smoothing (`<= 0.28 px` max drift from raw Marching Squares vertex,
    //    skipped on tiny rings `n < 14`) removes sub-pixel grid ripple without shrinking small
    //    shapes (apple cores, stems, seeds, hair strands).
    let mut ring = raw_ring.to_vec();
    if n >= 14 {
        let mut tmp = vec![(0.0f32, 0.0f32); n];
        const MAX_SHIFT: f32 = 0.28;
        const MAX_SHIFT_SQ: f32 = MAX_SHIFT * MAX_SHIFT;
        for weight in [0.32f32, -0.30f32, 0.24f32, -0.22f32] {
            for i in 0..n {
                if is_corner[i] || on_border(raw_ring[i]) {
                    tmp[i] = ring[i];
                } else {
                    let prev = ring[(i + n - 1) % n];
                    let cur = ring[i];
                    let next = ring[(i + 1) % n];
                    let avg_x = 0.5 * (prev.0 + next.0);
                    let avg_y = 0.5 * (prev.1 + next.1);
                    let cand = (
                        (cur.0 + weight * (avg_x - cur.0)).clamp(0.0, max_x),
                        (cur.1 + weight * (avg_y - cur.1)).clamp(0.0, max_y),
                    );
                    let dx = cand.0 - raw_ring[i].0;
                    let dy = cand.1 - raw_ring[i].1;
                    let d2 = dx * dx + dy * dy;
                    tmp[i] = if d2 <= MAX_SHIFT_SQ {
                        cand
                    } else {
                        let s = MAX_SHIFT / d2.sqrt();
                        (raw_ring[i].0 + dx * s, raw_ring[i].1 + dy * s)
                    };
                }
            }
            core::mem::swap(&mut ring, &mut tmp);
        }
    }

    // Collect corner indices; if the loop is completely smooth (e.g. a round apple or moon!),
    // split cleanly into 2 opposite anchor vertices with matched G1 tangents so the fitted cubic
    // curves form a perfectly smooth closed oval/circle.
    let mut corners: Vec<usize> = is_corner
        .iter()
        .enumerate()
        .filter_map(|(i, &c)| c.then_some(i))
        .collect();
    let smooth_closed = corners.is_empty();
    if smooth_closed {
        corners.push(0);
        corners.push(n / 2);
    }

    let first_pt = ring[corners[0]];
    out.push(IrPathCmd::MoveTo(q(first_pt.0), q(first_pt.1)));

    let num_spans = corners.len();
    for s in 0..num_spans {
        let i0 = corners[s];
        let i1 = corners[(s + 1) % num_spans];
        let mut span = Vec::new();
        let mut idx = i0;
        loop {
            span.push(ring[idx]);
            if idx == i1 && span.len() > 1 {
                break;
            }
            idx = (idx + 1) % n;
            if span.len() > n + 1 {
                break;
            }
        }
        if span.len() < 2 {
            continue;
        }
        let t_left = if smooth_closed {
            ring_tangent(&ring, i0, true)
        } else {
            endpoint_tangent(&span, true)
        };
        let t_right = if smooth_closed {
            ring_tangent(&ring, i1, false)
        } else {
            endpoint_tangent(&span, false)
        };
        fit_cubic_span(&span, t_left, t_right, tol * tol, 0, out);
    }
    out.push(IrPathCmd::Close);
}

fn ring_tangent(ring: &[Point], idx: usize, forward: bool) -> Point {
    let n = ring.len();
    let step = (n / 16).clamp(1, 3);
    let prev = ring[(idx + n - step) % n];
    let next = ring[(idx + step) % n];
    let dir = (next.0 - prev.0, next.1 - prev.1);
    if forward {
        normalize(dir)
    } else {
        normalize((-dir.0, -dir.1))
    }
}

fn endpoint_tangent(pts: &[Point], start: bool) -> Point {
    let n = pts.len();
    if n <= 2 {
        return if start {
            normalize((pts[n - 1].0 - pts[0].0, pts[n - 1].1 - pts[0].1))
        } else {
            normalize((pts[0].0 - pts[n - 1].0, pts[0].1 - pts[n - 1].1))
        };
    }
    // Weighted 2-step local derivative stays tangent to tight arcs (like apple core waists)
    // instead of cutting across chords.
    if start {
        let d1 = (pts[1].0 - pts[0].0, pts[1].1 - pts[0].1);
        let d2 = (pts[2].0 - pts[0].0, pts[2].1 - pts[0].1);
        normalize((0.65 * d1.0 + 0.35 * d2.0 * 0.5, 0.65 * d1.1 + 0.35 * d2.1 * 0.5))
    } else {
        let d1 = (pts[n - 2].0 - pts[n - 1].0, pts[n - 2].1 - pts[n - 1].1);
        let d2 = (pts[n - 3].0 - pts[n - 1].0, pts[n - 3].1 - pts[n - 1].1);
        normalize((0.65 * d1.0 + 0.35 * d2.0 * 0.5, 0.65 * d1.1 + 0.35 * d2.1 * 0.5))
    }
}

/// Schneider's least-squares cubic Bézier fitter with automatic straight-line simplification.
fn fit_cubic_span(
    pts: &[Point],
    t_left: Point,
    t_right: Point,
    tol_sq: f32,
    depth: u8,
    out: &mut Vec<IrPathCmd>,
) {
    let n = pts.len();
    if n <= 2 {
        let end = pts[n - 1];
        out.push(IrPathCmd::LineTo(q(end.0), q(end.1)));
        return;
    }

    let p0 = pts[0];
    let p3 = pts[n - 1];

    // Strict straight-segment check: only collapse to `LineTo` when chord deviation is <= 0.4x
    // curve tolerance so gentle arcs (apple caps, concave core waists) emit smooth `CubicTo`
    // instead of flat polygonal bevels.
    let line_tol_sq = tol_sq * 0.16;
    let mut max_line_err = 0.0f32;
    for &p in &pts[1..n - 1] {
        let d = point_seg_dist_sq(p, p0, p3);
        if d > max_line_err {
            max_line_err = d;
        }
    }
    if max_line_err <= line_tol_sq {
        out.push(IrPathCmd::LineTo(q(p3.0), q(p3.1)));
        return;
    }

    // Chord-length parameterization u in [0, 1].
    let mut u = vec![0.0f32; n];
    for i in 1..n {
        u[i] = u[i - 1] + dist_sq(pts[i - 1], pts[i]).sqrt();
    }
    let total_len = u[n - 1];
    if total_len <= 1e-4 {
        out.push(IrPathCmd::LineTo(q(p3.0), q(p3.1)));
        return;
    }
    for v in &mut u[1..] {
        *v /= total_len;
    }

    let mut bez = generate_cubic(pts, &u, t_left, t_right);
    let (mut max_err, mut split_idx) = compute_max_error(pts, bez, &u);
    if max_err <= tol_sq {
        emit_cubic(bez, out);
        return;
    }

    // Up to 2 Newton-Raphson reparameterization iterations if within 4x tolerance.
    if max_err < tol_sq * 4.0 {
        for _ in 0..2 {
            reparameterize(pts, bez, &mut u);
            bez = generate_cubic(pts, &u, t_left, t_right);
            let (err, idx) = compute_max_error(pts, bez, &u);
            max_err = err;
            split_idx = idx;
            if max_err <= tol_sq {
                emit_cubic(bez, out);
                return;
            }
        }
    }

    if depth >= 10 || split_idx == 0 || split_idx >= n - 1 {
        emit_cubic(bez, out);
        return;
    }

    // Split at the worst-error sample with a shared centered unit tangent for G1 continuity.
    let t_center = normalize((
        pts[split_idx + 1].0 - pts[split_idx - 1].0,
        pts[split_idx + 1].1 - pts[split_idx - 1].1,
    ));
    fit_cubic_span(&pts[..=split_idx], t_left, (-t_center.0, -t_center.1), tol_sq, depth + 1, out);
    fit_cubic_span(&pts[split_idx..], t_center, t_right, tol_sq, depth + 1, out);
}

#[inline]
fn emit_cubic(bez: [Point; 4], out: &mut Vec<IrPathCmd>) {
    out.push(IrPathCmd::CubicTo(
        q(bez[1].0),
        q(bez[1].1),
        q(bez[2].0),
        q(bez[2].1),
        q(bez[3].0),
        q(bez[3].1),
    ));
}

fn generate_cubic(pts: &[Point], u: &[f32], t_left: Point, t_right: Point) -> [Point; 4] {
    let p0 = pts[0];
    let p3 = pts[pts.len() - 1];
    let mut c00 = 0.0f32;
    let mut c01 = 0.0f32;
    let mut c11 = 0.0f32;
    let mut x0 = 0.0f32;
    let mut x1 = 0.0f32;

    for (i, &p) in pts.iter().enumerate() {
        let t = u[i];
        let s = 1.0 - t;
        let b0 = s * s * s;
        let b1 = 3.0 * s * s * t;
        let b2 = 3.0 * s * t * t;
        let b3 = t * t * t;

        let a1 = (t_left.0 * b1, t_left.1 * b1);
        let a2 = (t_right.0 * b2, t_right.1 * b2);

        c00 += a1.0 * a1.0 + a1.1 * a1.1;
        c01 += a1.0 * a2.0 + a1.1 * a2.1;
        c11 += a2.0 * a2.0 + a2.1 * a2.1;

        let base_x = p0.0 * (b0 + b1) + p3.0 * (b2 + b3);
        let base_y = p0.1 * (b0 + b1) + p3.1 * (b2 + b3);
        let tmp = (p.0 - base_x, p.1 - base_y);
        x0 += a1.0 * tmp.0 + a1.1 * tmp.1;
        x1 += a2.0 * tmp.0 + a2.1 * tmp.1;
    }

    let det_c = c00 * c11 - c01 * c01;
    let chord = dist_sq(p0, p3).sqrt();
    let default_alpha = chord / 3.0;
    let (alpha_l, alpha_r) = if det_c.abs() > 1e-6 {
        let al = (x0 * c11 - x1 * c01) / det_c;
        let ar = (c00 * x1 - c01 * x0) / det_c;
        let eps = 1e-4 * chord;
        if al < eps || ar < eps || al > chord * 1.5 || ar > chord * 1.5 {
            (default_alpha, default_alpha)
        } else {
            (al, ar)
        }
    } else {
        (default_alpha, default_alpha)
    };

    let p1 = (p0.0 + t_left.0 * alpha_l, p0.1 + t_left.1 * alpha_l);
    let p2 = (p3.0 + t_right.0 * alpha_r, p3.1 + t_right.1 * alpha_r);
    [p0, p1, p2, p3]
}

fn eval_cubic(bez: [Point; 4], t: f32) -> Point {
    let s = 1.0 - t;
    let s2 = s * s;
    let t2 = t * t;
    let b0 = s2 * s;
    let b1 = 3.0 * s2 * t;
    let b2 = 3.0 * s * t2;
    let b3 = t2 * t;
    (
        b0 * bez[0].0 + b1 * bez[1].0 + b2 * bez[2].0 + b3 * bez[3].0,
        b0 * bez[0].1 + b1 * bez[1].1 + b2 * bez[2].1 + b3 * bez[3].1,
    )
}

fn compute_max_error(pts: &[Point], bez: [Point; 4], u: &[f32]) -> (f32, usize) {
    let mut max_err = 0.0f32;
    let mut split_idx = pts.len() / 2;
    for i in 1..pts.len() - 1 {
        let q_pt = eval_cubic(bez, u[i]);
        let d = dist_sq(q_pt, pts[i]);
        if d >= max_err {
            max_err = d;
            split_idx = i;
        }
    }
    (max_err, split_idx)
}

fn reparameterize(pts: &[Point], bez: [Point; 4], u: &mut [f32]) {
    let q1 = [
        (3.0 * (bez[1].0 - bez[0].0), 3.0 * (bez[1].1 - bez[0].1)),
        (3.0 * (bez[2].0 - bez[1].0), 3.0 * (bez[2].1 - bez[1].1)),
        (3.0 * (bez[3].0 - bez[2].0), 3.0 * (bez[3].1 - bez[2].1)),
    ];
    let q2 = [
        (2.0 * (q1[1].0 - q1[0].0), 2.0 * (q1[1].1 - q1[0].1)),
        (2.0 * (q1[2].0 - q1[1].0), 2.0 * (q1[2].1 - q1[1].1)),
    ];
    for i in 1..pts.len() - 1 {
        let t = u[i];
        let s = 1.0 - t;
        let p = eval_cubic(bez, t);
        let d1 = (
            s * s * q1[0].0 + 2.0 * s * t * q1[1].0 + t * t * q1[2].0,
            s * s * q1[0].1 + 2.0 * s * t * q1[1].1 + t * t * q1[2].1,
        );
        let d2 = (s * q2[0].0 + t * q2[1].0, s * q2[0].1 + t * q2[1].1);
        let diff = (p.0 - pts[i].0, p.1 - pts[i].1);
        let num = diff.0 * d1.0 + diff.1 * d1.1;
        let denom = d1.0 * d1.0 + d1.1 * d1.1 + diff.0 * d2.0 + diff.1 * d2.1;
        if denom.abs() > 1e-6 {
            u[i] = (t - num / denom).clamp(0.0, 1.0);
        }
    }
}

#[inline]
fn q(v: f32) -> f32 {
    (v * 8.0).round() * 0.125
}

#[inline]
fn normalize(v: Point) -> Point {
    let len = (v.0 * v.0 + v.1 * v.1).sqrt();
    if len <= 1e-6 {
        (1.0, 0.0)
    } else {
        (v.0 / len, v.1 / len)
    }
}

fn polygon_area(pts: &[Point]) -> f32 {
    let n = pts.len();
    if n < 3 {
        return 0.0;
    }
    let mut acc = 0.0f32;
    for i in 0..n {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % n];
        acc += x0 * y1 - x1 * y0;
    }
    0.5 * acc
}

#[inline]
fn dist_sq(a: Point, b: Point) -> f32 {
    let dx = a.0 - b.0;
    let dy = a.1 - b.1;
    dx * dx + dy * dy
}

#[inline]
fn point_seg_dist_sq(p: Point, a: Point, b: Point) -> f32 {
    let vx = b.0 - a.0;
    let vy = b.1 - a.1;
    let len_sq = vx * vx + vy * vy;
    if len_sq <= 1e-6 {
        return dist_sq(p, a);
    }
    let t = (((p.0 - a.0) * vx + (p.1 - a.1) * vy) / len_sq).clamp(0.0, 1.0);
    let proj = (a.0 + vx * t, a.1 + vy * t);
    dist_sq(p, proj)
}

struct ContourInfo<'a> {
    cmds: &'a [IrPathCmd],
    bbox: [f32; 4],
    samples: Vec<Point>,
}

fn split_contours(cmds: &[IrPathCmd]) -> Vec<&[IrPathCmd]> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_contour = false;
    for (i, cmd) in cmds.iter().enumerate() {
        match cmd {
            IrPathCmd::MoveTo(_, _) => {
                if in_contour && i > start {
                    out.push(&cmds[start..i]);
                }
                start = i;
                in_contour = true;
            },
            IrPathCmd::Close if in_contour => {
                out.push(&cmds[start..=i]);
                in_contour = false;
            },
            _ => {},
        }
    }
    if in_contour && start < cmds.len() {
        out.push(&cmds[start..]);
    }
    out
}

fn contour_info<'a>(cmds: &'a [IrPathCmd]) -> ContourInfo<'a> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut samples = Vec::with_capacity(cmds.len() * 3);
    let mut cur = (0.0f32, 0.0f32);
    let mut start_pt = (0.0f32, 0.0f32);

    let mut push_pt = |p: Point| {
        min_x = min_x.min(p.0);
        min_y = min_y.min(p.1);
        max_x = max_x.max(p.0);
        max_y = max_y.max(p.1);
        samples.push(p);
    };

    for &cmd in cmds {
        match cmd {
            IrPathCmd::MoveTo(x, y) => {
                cur = (x, y);
                start_pt = cur;
                push_pt(cur);
            },
            IrPathCmd::LineTo(x, y) => {
                let mid = ((cur.0 + x) * 0.5, (cur.1 + y) * 0.5);
                push_pt(mid);
                cur = (x, y);
                push_pt(cur);
            },
            IrPathCmd::QuadTo(x1, y1, x2, y2) => {
                let p0 = cur;
                let p1 = (x1, y1);
                let p2 = (x2, y2);
                for &t in &[0.25f32, 0.5, 0.75] {
                    let s = 1.0 - t;
                    push_pt((
                        s * s * p0.0 + 2.0 * s * t * p1.0 + t * t * p2.0,
                        s * s * p0.1 + 2.0 * s * t * p1.1 + t * t * p2.1,
                    ));
                }
                cur = p2;
                push_pt(cur);
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x3, y3) => {
                let bez = [cur, (x1, y1), (x2, y2), (x3, y3)];
                for &t in &[0.25f32, 0.5, 0.75] {
                    push_pt(eval_cubic(bez, t));
                }
                cur = (x3, y3);
                push_pt(cur);
            },
            IrPathCmd::Close => {
                if dist_sq(cur, start_pt) > 1e-4 {
                    push_pt(((cur.0 + start_pt.0) * 0.5, (cur.1 + start_pt.1) * 0.5));
                }
            },
        }
    }

    if samples.is_empty() {
        min_x = 0.0;
        min_y = 0.0;
        max_x = 0.0;
        max_y = 0.0;
    }

    ContourInfo {
        cmds,
        bbox: [min_x, min_y, max_x, max_y],
        samples,
    }
}

fn contour_within_hausdorff(a: &[Point], b: &[Point], dx: f32, dy: f32, max_d2: f32) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    for &pa in a {
        let mut best = f32::INFINITY;
        for &pb in b {
            let d2 = dist_sq(pa, (pb.0 + dx, pb.1 + dy));
            if d2 < best {
                best = d2;
                if best <= max_d2 {
                    break;
                }
            }
        }
        if best > max_d2 {
            return false;
        }
    }
    for &pb in b {
        let shifted = (pb.0 + dx, pb.1 + dy);
        let mut best = f32::INFINITY;
        for &pa in a {
            let d2 = dist_sq(pa, shifted);
            if d2 < best {
                best = d2;
                if best <= max_d2 {
                    break;
                }
            }
        }
        if best > max_d2 {
            return false;
        }
    }
    true
}

fn push_translated_contour(cmds: &[IrPathCmd], dx: f32, dy: f32, out: &mut Vec<IrPathCmd>) {
    for &cmd in cmds {
        out.push(match cmd {
            IrPathCmd::MoveTo(x, y) => IrPathCmd::MoveTo(q(x + dx), q(y + dy)),
            IrPathCmd::LineTo(x, y) => IrPathCmd::LineTo(q(x + dx), q(y + dy)),
            IrPathCmd::QuadTo(x1, y1, x2, y2) => {
                IrPathCmd::QuadTo(q(x1 + dx), q(y1 + dy), q(x2 + dx), q(y2 + dy))
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x3, y3) => {
                IrPathCmd::CubicTo(q(x1 + dx), q(y1 + dy), q(x2 + dx), q(y2 + dy), q(x3 + dx), q(y3 + dy))
            },
            IrPathCmd::Close => IrPathCmd::Close,
        });
    }
}

/// Stabilizes traced contours against `ref_cmds` so sub-pixel H.264 jitter (`<= max_drift` px)
/// snaps cleanly to exact `Keep` or rigid `Translate` matches without blurring real motion.
///
/// Returns `(stabilized_cmds, kept_contours, translated_contours)`.
pub fn stabilize_contours(
    cur_cmds: &[IrPathCmd],
    ref_cmds: &[IrPathCmd],
    max_drift: f32,
) -> (Vec<IrPathCmd>, usize, usize) {
    if cur_cmds.is_empty() || ref_cmds.is_empty() || max_drift <= 0.0 {
        return (cur_cmds.to_vec(), 0, 0);
    }
    let cur_list: Vec<ContourInfo<'_>> = split_contours(cur_cmds).into_iter().map(contour_info).collect();
    let ref_list: Vec<ContourInfo<'_>> = split_contours(ref_cmds).into_iter().map(contour_info).collect();

    let max_d2 = max_drift * max_drift;
    let bbox_tol = max_drift + 0.75;
    let mut out = Vec::with_capacity(cur_cmds.len());
    let mut kept = 0usize;
    let mut translated = 0usize;

    for c in &cur_list {
        let cw = c.bbox[2] - c.bbox[0];
        let ch = c.bbox[3] - c.bbox[1];
        let mut matched = false;

        // 1. Exact/near-static contour match (`Keep`).
        for r in &ref_list {
            if (c.bbox[0] - r.bbox[0]).abs() <= bbox_tol
                && (c.bbox[1] - r.bbox[1]).abs() <= bbox_tol
                && (c.bbox[2] - r.bbox[2]).abs() <= bbox_tol
                && (c.bbox[3] - r.bbox[3]).abs() <= bbox_tol
                && contour_within_hausdorff(&c.samples, &r.samples, 0.0, 0.0, max_d2)
            {
                out.extend_from_slice(r.cmds);
                kept += 1;
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }

        // 2. Rigid translation match (`Translate`).
        for r in &ref_list {
            let rw = r.bbox[2] - r.bbox[0];
            let rh = r.bbox[3] - r.bbox[1];
            if (cw - rw).abs() > bbox_tol || (ch - rh).abs() > bbox_tol {
                continue;
            }
            let dx = q(((c.bbox[0] + c.bbox[2]) - (r.bbox[0] + r.bbox[2])) * 0.5);
            let dy = q(((c.bbox[1] + c.bbox[3]) - (r.bbox[1] + r.bbox[3])) * 0.5);
            if dx == 0.0 && dy == 0.0 {
                continue;
            }
            if dx.abs() + dy.abs() > 28.0 {
                continue;
            }
            if contour_within_hausdorff(&c.samples, &r.samples, dx, dy, max_d2) {
                push_translated_contour(r.cmds, dx, dy, &mut out);
                translated += 1;
                matched = true;
                break;
            }
        }
        if !matched {
            out.extend_from_slice(c.cmds);
        }
    }

    (out, kept, translated)
}
