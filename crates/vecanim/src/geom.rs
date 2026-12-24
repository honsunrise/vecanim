//! Zero-allocation curve flattening, primitive geometry expansion, and tight analytical Bézier bounds.

#[cfg(feature = "alloc")]
use vecanim_ir::IrGeom;
use vecanim_ir::math::{hypotf, transform_point};
use vecanim_ir::{GeomRef, IrPathCmd};

use crate::raster::{EdgeFeeder, EdgeSink};

/// Cubic Bézier approximation constant for a 90-degree circular arc: `4/3 * (sqrt(2) - 1)`.
const KAPPA: f32 = 0.552_284_8;

/// Flattening tolerance in device pixels (sub-sixth-pixel accuracy).
pub(crate) const DEVICE_FLATNESS: f32 = 0.15;

/// Squared cross-product tolerance (`|cross| <= 0.30 px^2`, `< 0.10 px^2` parabolic area error)
/// preventing long shallow curves or S-curves from collapsing onto their chord.
const AREA_TOL_SQ: f32 = 0.09;

/// Coordinate-space-aware curve flattening tolerances (device space or scaled user space).
#[derive(Clone, Copy)]
pub(crate) struct FlatnessTol {
    pub(crate) tol_sq: f32,
    pub(crate) area_tol_sq: f32,
    pub(crate) bulge_eps: f32,
}

impl FlatnessTol {
    #[inline]
    pub(crate) const fn device(tol_sq: f32) -> Self {
        Self {
            tol_sq,
            area_tol_sq: AREA_TOL_SQ,
            bulge_eps: 1.0 / 256.0,
        }
    }

    #[inline]
    pub(crate) fn scaled(device_tol: f32, scale: f32) -> Self {
        let user_tol = (device_tol / scale).clamp(1e-4, 0.5);
        let inv_scale = (user_tol / device_tol).max(1e-4);
        let inv_s2 = inv_scale * inv_scale;
        Self {
            tol_sq: user_tol * user_tol,
            area_tol_sq: AREA_TOL_SQ * inv_s2 * inv_s2,
            bulge_eps: (1.0 / 256.0) * inv_scale,
        }
    }
}

/// Maximum iterative subdivision depth per Bézier curve (zero heap, zero recursion).
const MAX_SUBDIV_DEPTH: u8 = 10;

/// Iterative DFS stack capacity for depth `MAX_SUBDIV_DEPTH` (at most `depth + 1` live frames).
const SUBDIV_STACK_CAP: usize = MAX_SUBDIV_DEPTH as usize + 2;

#[inline]
fn quad_is_flat(a: (f32, f32), b: (f32, f32), c: (f32, f32), tol: FlatnessTol) -> bool {
    let dx = a.0 - 2.0 * b.0 + c.0;
    let dy = a.1 - 2.0 * b.1 + c.1;
    if (dx * dx + dy * dy) > 16.0 * tol.tol_sq {
        return false;
    }
    let cdx = c.0 - a.0;
    let cdy = c.1 - a.1;
    let cross = cdx * (b.1 - a.1) - cdy * (b.0 - a.0);
    if cross * cross > tol.area_tol_sq {
        return false;
    }
    let eps = tol.bulge_eps;
    let horiz_bulge = cdy.abs() <= eps && (b.1 - a.1).abs() > eps;
    let vert_bulge = cdx.abs() <= eps && (b.0 - a.0).abs() > eps;
    !horiz_bulge && !vert_bulge
}

#[inline]
fn cubic_is_flat(a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32), tol: FlatnessTol) -> bool {
    let ux = 3.0 * b.0 - 2.0 * a.0 - d.0;
    let uy = 3.0 * b.1 - 2.0 * a.1 - d.1;
    let vx = 3.0 * c.0 - 2.0 * d.0 - a.0;
    let vy = 3.0 * c.1 - 2.0 * d.1 - a.1;
    if (ux * ux + uy * uy).max(vx * vx + vy * vy) > 16.0 * tol.tol_sq {
        return false;
    }
    let cdx = d.0 - a.0;
    let cdy = d.1 - a.1;
    let cross1 = cdx * (b.1 - a.1) - cdy * (b.0 - a.0);
    let cross2 = cdx * (c.1 - a.1) - cdy * (c.0 - a.0);
    if (cross1 * cross1).max(cross2 * cross2) > tol.area_tol_sq {
        return false;
    }
    let eps = tol.bulge_eps;
    let horiz_bulge = cdy.abs() <= eps && (b.1 - a.1).abs().max((c.1 - a.1).abs()) > eps;
    let vert_bulge = cdx.abs() <= eps && (b.0 - a.0).abs().max((c.0 - a.0).abs()) > eps;
    !horiz_bulge && !vert_bulge
}

/// Feeds a flattened quadratic Bézier curve `(p0, p1, p2)` into `emit_seg(ax, ay, bx, by)`.
pub(crate) fn flatten_quad(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    tol: FlatnessTol,
    emit_seg: &mut impl FnMut(f32, f32, f32, f32),
) {
    if quad_is_flat(p0, p1, p2, tol) {
        emit_seg(p0.0, p0.1, p2.0, p2.1);
        return;
    }
    let mut stack = [((0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), 0u8); SUBDIV_STACK_CAP];
    let ab0 = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    let bc0 = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
    let mid0 = ((ab0.0 + bc0.0) * 0.5, (ab0.1 + bc0.1) * 0.5);
    stack[0] = (mid0, bc0, p2, 1);
    stack[1] = (p0, ab0, mid0, 1);
    let mut sp = 2usize;

    while sp > 0 {
        sp -= 1;
        let (a, b, c, depth) = stack[sp];
        if quad_is_flat(a, b, c, tol) || depth >= MAX_SUBDIV_DEPTH || sp + 2 > stack.len() {
            emit_seg(a.0, a.1, c.0, c.1);
            continue;
        }
        let ab = ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
        let bc = ((b.0 + c.0) * 0.5, (b.1 + c.1) * 0.5);
        let mid = ((ab.0 + bc.0) * 0.5, (ab.1 + bc.1) * 0.5);
        stack[sp] = (mid, bc, c, depth + 1);
        stack[sp + 1] = (a, ab, mid, depth + 1);
        sp += 2;
    }
}

/// Feeds a flattened cubic Bézier curve `(p0, p1, p2, p3)` into `emit_seg(ax, ay, bx, by)`.
pub(crate) fn flatten_cubic(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    tol: FlatnessTol,
    emit_seg: &mut impl FnMut(f32, f32, f32, f32),
) {
    if cubic_is_flat(p0, p1, p2, p3, tol) {
        emit_seg(p0.0, p0.1, p3.0, p3.1);
        return;
    }
    let mut stack =
        [((0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), 0u8); SUBDIV_STACK_CAP];
    let ab0 = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    let bc0 = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
    let cd0 = ((p2.0 + p3.0) * 0.5, (p2.1 + p3.1) * 0.5);
    let abc0 = ((ab0.0 + bc0.0) * 0.5, (ab0.1 + bc0.1) * 0.5);
    let bcd0 = ((bc0.0 + cd0.0) * 0.5, (bc0.1 + cd0.1) * 0.5);
    let mid0 = ((abc0.0 + bcd0.0) * 0.5, (abc0.1 + bcd0.1) * 0.5);
    stack[0] = (mid0, bcd0, cd0, p3, 1);
    stack[1] = (p0, ab0, abc0, mid0, 1);
    let mut sp = 2usize;

    while sp > 0 {
        sp -= 1;
        let (a, b, c, d, depth) = stack[sp];
        if cubic_is_flat(a, b, c, d, tol) || depth >= MAX_SUBDIV_DEPTH || sp + 2 > stack.len() {
            emit_seg(a.0, a.1, d.0, d.1);
            continue;
        }
        let ab = ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
        let bc = ((b.0 + c.0) * 0.5, (b.1 + c.1) * 0.5);
        let cd = ((c.0 + d.0) * 0.5, (c.1 + d.1) * 0.5);
        let abc = ((ab.0 + bc.0) * 0.5, (ab.1 + bc.1) * 0.5);
        let bcd = ((bc.0 + cd.0) * 0.5, (bc.1 + cd.1) * 0.5);
        let mid = ((abc.0 + bcd.0) * 0.5, (abc.1 + bcd.1) * 0.5);
        stack[sp] = (mid, bcd, cd, d, depth + 1);
        stack[sp + 1] = (a, ab, abc, mid, depth + 1);
        sp += 2;
    }
}

/// Feeds a flattened quadratic Bézier curve `(p0, p1, p2)` into `emit_seg`, pruning sub-curves
/// whose control points lie completely outside `[clip_y0, clip_y1]` (exact for scanline fills).
pub(crate) fn flatten_quad_y_clipped(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    tol_sq: f32,
    clip_y0: f32,
    clip_y1: f32,
    emit_seg: &mut impl FnMut(f32, f32, f32, f32),
) {
    if p0.1.max(p1.1).max(p2.1) <= clip_y0 || p0.1.min(p1.1).min(p2.1) >= clip_y1 {
        return;
    }
    let tol = FlatnessTol::device(tol_sq);
    if quad_is_flat(p0, p1, p2, tol) {
        emit_seg(p0.0, p0.1, p2.0, p2.1);
        return;
    }
    let mut stack = [((0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), 0u8); SUBDIV_STACK_CAP];
    let ab0 = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    let bc0 = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
    let mid0 = ((ab0.0 + bc0.0) * 0.5, (ab0.1 + bc0.1) * 0.5);
    stack[0] = (mid0, bc0, p2, 1);
    stack[1] = (p0, ab0, mid0, 1);
    let mut sp = 2usize;

    while sp > 0 {
        sp -= 1;
        let (a, b, c, depth) = stack[sp];
        if a.1.max(b.1).max(c.1) <= clip_y0 || a.1.min(b.1).min(c.1) >= clip_y1 {
            continue;
        }
        if quad_is_flat(a, b, c, tol) || depth >= MAX_SUBDIV_DEPTH || sp + 2 > stack.len() {
            emit_seg(a.0, a.1, c.0, c.1);
            continue;
        }
        let ab = ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
        let bc = ((b.0 + c.0) * 0.5, (b.1 + c.1) * 0.5);
        let mid = ((ab.0 + bc.0) * 0.5, (ab.1 + bc.1) * 0.5);
        stack[sp] = (mid, bc, c, depth + 1);
        stack[sp + 1] = (a, ab, mid, depth + 1);
        sp += 2;
    }
}

/// Feeds a flattened cubic Bézier curve `(p0, p1, p2, p3)` into `emit_seg`, pruning sub-curves
/// whose control points lie completely outside `[clip_y0, clip_y1]` (exact for scanline fills).
#[allow(clippy::too_many_arguments)]
pub(crate) fn flatten_cubic_y_clipped(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    tol_sq: f32,
    clip_y0: f32,
    clip_y1: f32,
    emit_seg: &mut impl FnMut(f32, f32, f32, f32),
) {
    if p0.1.max(p1.1).max(p2.1).max(p3.1) <= clip_y0 || p0.1.min(p1.1).min(p2.1).min(p3.1) >= clip_y1 {
        return;
    }
    let tol = FlatnessTol::device(tol_sq);
    if cubic_is_flat(p0, p1, p2, p3, tol) {
        emit_seg(p0.0, p0.1, p3.0, p3.1);
        return;
    }
    let mut stack =
        [((0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), 0u8); SUBDIV_STACK_CAP];
    let ab0 = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    let bc0 = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
    let cd0 = ((p2.0 + p3.0) * 0.5, (p2.1 + p3.1) * 0.5);
    let abc0 = ((ab0.0 + bc0.0) * 0.5, (ab0.1 + bc0.1) * 0.5);
    let bcd0 = ((bc0.0 + cd0.0) * 0.5, (bc0.1 + cd0.1) * 0.5);
    let mid0 = ((abc0.0 + bcd0.0) * 0.5, (abc0.1 + bcd0.1) * 0.5);
    stack[0] = (mid0, bcd0, cd0, p3, 1);
    stack[1] = (p0, ab0, abc0, mid0, 1);
    let mut sp = 2usize;

    while sp > 0 {
        sp -= 1;
        let (a, b, c, d, depth) = stack[sp];
        if a.1.max(b.1).max(c.1).max(d.1) <= clip_y0 || a.1.min(b.1).min(c.1).min(d.1) >= clip_y1 {
            continue;
        }
        if cubic_is_flat(a, b, c, d, tol) || depth >= MAX_SUBDIV_DEPTH || sp + 2 > stack.len() {
            emit_seg(a.0, a.1, d.0, d.1);
            continue;
        }
        let ab = ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
        let bc = ((b.0 + c.0) * 0.5, (b.1 + c.1) * 0.5);
        let cd = ((c.0 + d.0) * 0.5, (c.1 + d.1) * 0.5);
        let abc = ((ab.0 + bc.0) * 0.5, (ab.1 + bc.1) * 0.5);
        let bcd = ((bc.0 + cd.0) * 0.5, (bc.1 + cd.1) * 0.5);
        let mid = ((abc.0 + bcd.0) * 0.5, (abc.1 + bcd.1) * 0.5);
        stack[sp] = (mid, bcd, cd, d, depth + 1);
        stack[sp + 1] = (a, ab, abc, mid, depth + 1);
        sp += 2;
    }
}

/// Feeds a device-space quadratic Bézier curve into `emit`, pruning sub-curves whose Y hull
/// lies strictly outside `[clip_y_min, clip_y_max]` (`None` notifies of a pruned gap).
pub(crate) fn flatten_quad_stroke_y_clipped(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    tol: FlatnessTol,
    clip_y_min: f32,
    clip_y_max: f32,
    emit: &mut impl FnMut(Option<(f32, f32, f32, f32)>),
) {
    if p0.1.max(p1.1).max(p2.1) < clip_y_min || p0.1.min(p1.1).min(p2.1) > clip_y_max {
        emit(None);
        return;
    }
    if quad_is_flat(p0, p1, p2, tol) {
        emit(Some((p0.0, p0.1, p2.0, p2.1)));
        return;
    }
    let mut stack = [((0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), 0u8); SUBDIV_STACK_CAP];
    let ab0 = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    let bc0 = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
    let mid0 = ((ab0.0 + bc0.0) * 0.5, (ab0.1 + bc0.1) * 0.5);
    stack[0] = (mid0, bc0, p2, 1);
    stack[1] = (p0, ab0, mid0, 1);
    let mut sp = 2usize;

    while sp > 0 {
        sp -= 1;
        let (a, b, c, depth) = stack[sp];
        if a.1.max(b.1).max(c.1) < clip_y_min || a.1.min(b.1).min(c.1) > clip_y_max {
            emit(None);
            continue;
        }
        if quad_is_flat(a, b, c, tol) || depth >= MAX_SUBDIV_DEPTH || sp + 2 > stack.len() {
            emit(Some((a.0, a.1, c.0, c.1)));
            continue;
        }
        let ab = ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
        let bc = ((b.0 + c.0) * 0.5, (b.1 + c.1) * 0.5);
        let mid = ((ab.0 + bc.0) * 0.5, (ab.1 + bc.1) * 0.5);
        stack[sp] = (mid, bc, c, depth + 1);
        stack[sp + 1] = (a, ab, mid, depth + 1);
        sp += 2;
    }
}

/// Feeds a device-space cubic Bézier curve into `emit`, pruning sub-curves whose Y hull
/// lies strictly outside `[clip_y_min, clip_y_max]` (`None` notifies of a pruned gap).
#[allow(clippy::too_many_arguments)]
pub(crate) fn flatten_cubic_stroke_y_clipped(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    tol: FlatnessTol,
    clip_y_min: f32,
    clip_y_max: f32,
    emit: &mut impl FnMut(Option<(f32, f32, f32, f32)>),
) {
    if p0.1.max(p1.1).max(p2.1).max(p3.1) < clip_y_min || p0.1.min(p1.1).min(p2.1).min(p3.1) > clip_y_max {
        emit(None);
        return;
    }
    if cubic_is_flat(p0, p1, p2, p3, tol) {
        emit(Some((p0.0, p0.1, p3.0, p3.1)));
        return;
    }
    let mut stack =
        [((0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), 0u8); SUBDIV_STACK_CAP];
    let ab0 = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    let bc0 = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
    let cd0 = ((p2.0 + p3.0) * 0.5, (p2.1 + p3.1) * 0.5);
    let abc0 = ((ab0.0 + bc0.0) * 0.5, (ab0.1 + bc0.1) * 0.5);
    let bcd0 = ((bc0.0 + cd0.0) * 0.5, (bc0.1 + cd0.1) * 0.5);
    let mid0 = ((abc0.0 + bcd0.0) * 0.5, (abc0.1 + bcd0.1) * 0.5);
    stack[0] = (mid0, bcd0, cd0, p3, 1);
    stack[1] = (p0, ab0, abc0, mid0, 1);
    let mut sp = 2usize;

    while sp > 0 {
        sp -= 1;
        let (a, b, c, d, depth) = stack[sp];
        if a.1.max(b.1).max(c.1).max(d.1) < clip_y_min || a.1.min(b.1).min(c.1).min(d.1) > clip_y_max {
            emit(None);
            continue;
        }
        if cubic_is_flat(a, b, c, d, tol) || depth >= MAX_SUBDIV_DEPTH || sp + 2 > stack.len() {
            emit(Some((a.0, a.1, d.0, d.1)));
            continue;
        }
        let ab = ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
        let bc = ((b.0 + c.0) * 0.5, (b.1 + c.1) * 0.5);
        let cd = ((c.0 + d.0) * 0.5, (c.1 + d.1) * 0.5);
        let abc = ((ab.0 + bc.0) * 0.5, (ab.1 + bc.1) * 0.5);
        let bcd = ((bc.0 + cd.0) * 0.5, (bc.1 + cd.1) * 0.5);
        let mid = ((abc.0 + bcd.0) * 0.5, (abc.1 + bcd.1) * 0.5);
        stack[sp] = (mid, bcd, cd, d, depth + 1);
        stack[sp + 1] = (a, ab, abc, mid, depth + 1);
        sp += 2;
    }
}

/// Feeds a user-space quadratic Bézier curve into `emit`, pruning sub-curves whose device-space
/// Y hull lies strictly outside `[clip_y_min, clip_y_max]` (`None` notifies of a pruned gap).
#[allow(clippy::too_many_arguments)]
pub(crate) fn flatten_quad_dev_y_clipped(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    tol: FlatnessTol,
    ctm: [f32; 6],
    clip_y_min: f32,
    clip_y_max: f32,
    emit: &mut impl FnMut(Option<(f32, f32, f32, f32)>),
) {
    let dy = |p: (f32, f32)| ctm[1] * p.0 + ctm[3] * p.1 + ctm[5];
    let (y0, y1, y2) = (dy(p0), dy(p1), dy(p2));
    if y0.max(y1).max(y2) < clip_y_min || y0.min(y1).min(y2) > clip_y_max {
        emit(None);
        return;
    }
    if quad_is_flat(p0, p1, p2, tol) {
        emit(Some((p0.0, p0.1, p2.0, p2.1)));
        return;
    }
    let mut stack = [((0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), 0u8); SUBDIV_STACK_CAP];
    let ab0 = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    let bc0 = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
    let mid0 = ((ab0.0 + bc0.0) * 0.5, (ab0.1 + bc0.1) * 0.5);
    stack[0] = (mid0, bc0, p2, 1);
    stack[1] = (p0, ab0, mid0, 1);
    let mut sp = 2usize;

    while sp > 0 {
        sp -= 1;
        let (a, b, c, depth) = stack[sp];
        let (ya, yb, yc) = (dy(a), dy(b), dy(c));
        if ya.max(yb).max(yc) < clip_y_min || ya.min(yb).min(yc) > clip_y_max {
            emit(None);
            continue;
        }
        if quad_is_flat(a, b, c, tol) || depth >= MAX_SUBDIV_DEPTH || sp + 2 > stack.len() {
            emit(Some((a.0, a.1, c.0, c.1)));
            continue;
        }
        let ab = ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
        let bc = ((b.0 + c.0) * 0.5, (b.1 + c.1) * 0.5);
        let mid = ((ab.0 + bc.0) * 0.5, (ab.1 + bc.1) * 0.5);
        stack[sp] = (mid, bc, c, depth + 1);
        stack[sp + 1] = (a, ab, mid, depth + 1);
        sp += 2;
    }
}

/// Feeds a user-space cubic Bézier curve into `emit`, pruning sub-curves whose device-space
/// Y hull lies strictly outside `[clip_y_min, clip_y_max]` (`None` notifies of a pruned gap).
#[allow(clippy::too_many_arguments)]
pub(crate) fn flatten_cubic_dev_y_clipped(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    tol: FlatnessTol,
    ctm: [f32; 6],
    clip_y_min: f32,
    clip_y_max: f32,
    emit: &mut impl FnMut(Option<(f32, f32, f32, f32)>),
) {
    let dy = |p: (f32, f32)| ctm[1] * p.0 + ctm[3] * p.1 + ctm[5];
    let (y0, y1, y2, y3) = (dy(p0), dy(p1), dy(p2), dy(p3));
    if y0.max(y1).max(y2).max(y3) < clip_y_min || y0.min(y1).min(y2).min(y3) > clip_y_max {
        emit(None);
        return;
    }
    if cubic_is_flat(p0, p1, p2, p3, tol) {
        emit(Some((p0.0, p0.1, p3.0, p3.1)));
        return;
    }
    let mut stack =
        [((0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), (0.0f32, 0.0f32), 0u8); SUBDIV_STACK_CAP];
    let ab0 = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    let bc0 = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
    let cd0 = ((p2.0 + p3.0) * 0.5, (p2.1 + p3.1) * 0.5);
    let abc0 = ((ab0.0 + bc0.0) * 0.5, (ab0.1 + bc0.1) * 0.5);
    let bcd0 = ((bc0.0 + cd0.0) * 0.5, (bc0.1 + cd0.1) * 0.5);
    let mid0 = ((abc0.0 + bcd0.0) * 0.5, (abc0.1 + bcd0.1) * 0.5);
    stack[0] = (mid0, bcd0, cd0, p3, 1);
    stack[1] = (p0, ab0, abc0, mid0, 1);
    let mut sp = 2usize;

    while sp > 0 {
        sp -= 1;
        let (a, b, c, d, depth) = stack[sp];
        let (ya, yb, yc, yd) = (dy(a), dy(b), dy(c), dy(d));
        if ya.max(yb).max(yc).max(yd) < clip_y_min || ya.min(yb).min(yc).min(yd) > clip_y_max {
            emit(None);
            continue;
        }
        if cubic_is_flat(a, b, c, d, tol) || depth >= MAX_SUBDIV_DEPTH || sp + 2 > stack.len() {
            emit(Some((a.0, a.1, d.0, d.1)));
            continue;
        }
        let ab = ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
        let bc = ((b.0 + c.0) * 0.5, (b.1 + c.1) * 0.5);
        let cd = ((c.0 + d.0) * 0.5, (c.1 + d.1) * 0.5);
        let abc = ((ab.0 + bc.0) * 0.5, (ab.1 + bc.1) * 0.5);
        let bcd = ((bc.0 + cd.0) * 0.5, (bc.1 + cd.1) * 0.5);
        let mid = ((abc.0 + bcd.0) * 0.5, (abc.1 + bcd.1) * 0.5);
        stack[sp] = (mid, bcd, cd, d, depth + 1);
        stack[sp + 1] = (a, ab, abc, mid, depth + 1);
        sp += 2;
    }
}

/// Streams a `GeomRef` as canonical `IrPathCmd`s without allocating.
pub(crate) fn for_each_geom_cmd(geom: GeomRef<'_>, mut f: impl FnMut(IrPathCmd)) {
    match geom {
        GeomRef::Path(iter) => {
            for cmd in iter {
                f(cmd);
            }
        },
        GeomRef::Rect { x, y, w, h, rx, ry } => {
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            // Align single-axis rounded rects (rx == 0 || ry == 0) as sharp rectangles.
            let rx = if rx > 0.0 && ry > 0.0 {
                rx.min(w * 0.5)
            } else {
                0.0
            };
            let ry = if rx > 0.0 && ry > 0.0 {
                ry.min(h * 0.5)
            } else {
                0.0
            };
            if rx <= 0.0 || ry <= 0.0 {
                f(IrPathCmd::MoveTo(x, y));
                f(IrPathCmd::LineTo(x + w, y));
                f(IrPathCmd::LineTo(x + w, y + h));
                f(IrPathCmd::LineTo(x, y + h));
                f(IrPathCmd::Close);
            } else {
                let kx = rx * KAPPA;
                let ky = ry * KAPPA;
                let x2 = x + w;
                let y2 = y + h;
                f(IrPathCmd::MoveTo(x + rx, y));
                f(IrPathCmd::LineTo(x2 - rx, y));
                f(IrPathCmd::CubicTo(x2 - rx + kx, y, x2, y + ry - ky, x2, y + ry));
                f(IrPathCmd::LineTo(x2, y2 - ry));
                f(IrPathCmd::CubicTo(x2, y2 - ry + ky, x2 - rx + kx, y2, x2 - rx, y2));
                f(IrPathCmd::LineTo(x + rx, y2));
                f(IrPathCmd::CubicTo(x + rx - kx, y2, x, y2 - ry + ky, x, y2 - ry));
                f(IrPathCmd::LineTo(x, y + ry));
                f(IrPathCmd::CubicTo(x, y + ry - ky, x + rx - kx, y, x + rx, y));
                f(IrPathCmd::Close);
            }
        },
        GeomRef::Circle { cx, cy, r } => {
            if r <= 0.0 {
                return;
            }
            emit_ellipse_cmds(cx, cy, r, r, &mut f);
        },
        GeomRef::Ellipse { cx, cy, rx, ry } => {
            if rx <= 0.0 || ry <= 0.0 {
                return;
            }
            emit_ellipse_cmds(cx, cy, rx, ry, &mut f);
        },
        GeomRef::Line { x1, y1, x2, y2 } => {
            f(IrPathCmd::MoveTo(x1, y1));
            f(IrPathCmd::LineTo(x2, y2));
        },
    }
}

fn emit_ellipse_cmds(cx: f32, cy: f32, rx: f32, ry: f32, f: &mut impl FnMut(IrPathCmd)) {
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    f(IrPathCmd::MoveTo(cx + rx, cy));
    f(IrPathCmd::CubicTo(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry));
    f(IrPathCmd::CubicTo(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy));
    f(IrPathCmd::CubicTo(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry));
    f(IrPathCmd::CubicTo(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy));
    f(IrPathCmd::Close);
}

/// Streams an owned `IrGeom` as canonical `IrPathCmd`s without allocating.
#[cfg(feature = "alloc")]
pub(crate) fn for_each_owned_geom_cmd(geom: &IrGeom, mut f: impl FnMut(IrPathCmd)) {
    match geom {
        IrGeom::Path(cmds) => {
            for &cmd in cmds {
                f(cmd);
            }
        },
        IrGeom::Rect { x, y, w, h, rx, ry } => {
            for_each_geom_cmd(
                GeomRef::Rect {
                    x: *x,
                    y: *y,
                    w: *w,
                    h: *h,
                    rx: *rx,
                    ry: *ry,
                },
                f,
            );
        },
        IrGeom::Circle { cx, cy, r } => {
            for_each_geom_cmd(
                GeomRef::Circle {
                    cx: *cx,
                    cy: *cy,
                    r: *r,
                },
                f,
            );
        },
        IrGeom::Ellipse { cx, cy, rx, ry } => {
            for_each_geom_cmd(
                GeomRef::Ellipse {
                    cx: *cx,
                    cy: *cy,
                    rx: *rx,
                    ry: *ry,
                },
                f,
            );
        },
        IrGeom::Line { x1, y1, x2, y2 } => {
            for_each_geom_cmd(
                GeomRef::Line {
                    x1: *x1,
                    y1: *y1,
                    x2: *x2,
                    y2: *y2,
                },
                f,
            );
        },
    }
}

/// Zero-cost edge feeder for a borrowed [`GeomRef`] fill.
pub(crate) struct FilledGeom<'a> {
    pub(crate) geom: GeomRef<'a>,
    pub(crate) ctm: [f32; 6],
}

impl EdgeFeeder for FilledGeom<'_> {
    #[inline]
    fn feed<S: EdgeSink>(&mut self, sink: &mut S) {
        feed_filled_with(self.ctm, sink, |f| for_each_geom_cmd(self.geom, f));
    }
}

/// Zero-cost edge feeder for an owned [`IrGeom`] fill.
#[cfg(feature = "alloc")]
pub(crate) struct OwnedFilledGeom<'a> {
    pub(crate) geom: &'a IrGeom,
    pub(crate) ctm: [f32; 6],
}

#[cfg(feature = "alloc")]
impl EdgeFeeder for OwnedFilledGeom<'_> {
    #[inline]
    fn feed<S: EdgeSink>(&mut self, sink: &mut S) {
        feed_filled_with(self.ctm, sink, |f| for_each_owned_geom_cmd(self.geom, f));
    }
}

fn feed_filled_with<S: EdgeSink>(ctm: [f32; 6], sink: &mut S, walk: impl FnOnce(&mut dyn FnMut(IrPathCmd))) {
    let tol_sq = DEVICE_FLATNESS * DEVICE_FLATNESS;
    let (clip_y0, clip_y1) = sink
        .clip_bounds()
        .map_or((f32::NEG_INFINITY, f32::INFINITY), |(_, y0, _, y1)| (y0, y1));
    let mut start = (0.0f32, 0.0f32);
    let mut cur = (0.0f32, 0.0f32);
    let mut has_subpath = false;
    let mut has_cur = false;

    walk(&mut |cmd| match cmd {
        IrPathCmd::MoveTo(x, y) => {
            if has_subpath && (cur.0 != start.0 || cur.1 != start.1) {
                sink.line_to_edge(cur.0, cur.1, start.0, start.1);
            }
            let p = transform_point(ctm, x, y);
            start = p;
            cur = p;
            has_subpath = true;
            has_cur = true;
        },
        IrPathCmd::LineTo(x, y) => {
            let p = transform_point(ctm, x, y);
            if has_subpath {
                sink.line_to_edge(cur.0, cur.1, p.0, p.1);
            } else if has_cur {
                start = cur;
                has_subpath = true;
                sink.line_to_edge(cur.0, cur.1, p.0, p.1);
            } else {
                start = p;
                has_subpath = true;
                has_cur = true;
            }
            cur = p;
        },
        IrPathCmd::QuadTo(x1, y1, x, y) => {
            let p1 = transform_point(ctm, x1, y1);
            let p2 = transform_point(ctm, x, y);
            if !has_subpath && has_cur {
                start = cur;
                has_subpath = true;
            }
            if has_subpath {
                flatten_quad_y_clipped(cur, p1, p2, tol_sq, clip_y0, clip_y1, &mut |ax, ay, bx, by| {
                    sink.line_to_edge(ax, ay, bx, by);
                });
            } else {
                start = p2;
                has_subpath = true;
                has_cur = true;
            }
            cur = p2;
        },
        IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
            let p1 = transform_point(ctm, x1, y1);
            let p2 = transform_point(ctm, x2, y2);
            let p3 = transform_point(ctm, x, y);
            if !has_subpath && has_cur {
                start = cur;
                has_subpath = true;
            }
            if has_subpath {
                flatten_cubic_y_clipped(cur, p1, p2, p3, tol_sq, clip_y0, clip_y1, &mut |ax, ay, bx, by| {
                    sink.line_to_edge(ax, ay, bx, by);
                });
            } else {
                start = p3;
                has_subpath = true;
                has_cur = true;
            }
            cur = p3;
        },
        IrPathCmd::Close => {
            if has_subpath && (cur.0 != start.0 || cur.1 != start.1) {
                sink.line_to_edge(cur.0, cur.1, start.0, start.1);
            }
            cur = start;
            has_subpath = false;
        },
    });

    if has_subpath && (cur.0 != start.0 || cur.1 != start.1) {
        sink.line_to_edge(cur.0, cur.1, start.0, start.1);
    }
}

/// Computes the maximum linear scale factor of affine matrix `m` (used for user-space curve flatness).
#[inline]
pub(crate) fn affine_max_scale(m: [f32; 6]) -> f32 {
    let sx = hypotf(m[0], m[1]);
    let sy = hypotf(m[2], m[3]);
    sx.max(sy).max(1e-4)
}

/// Computes a fast conservative bounding hull `[min_x, min_y, max_x, max_y]` in local user space
/// using control-point extrema (zero `f64` / `sqrt` work; always a superset of tight bounds).
pub(crate) fn geom_fast_bounds(geom: GeomRef<'_>) -> Option<[f32; 4]> {
    match geom {
        GeomRef::Rect { x, y, w, h, .. } => {
            if w <= 0.0 || h <= 0.0 {
                None
            } else {
                Some([x, y, x + w, y + h])
            }
        },
        GeomRef::Circle { cx, cy, r } => {
            if r <= 0.0 {
                None
            } else {
                Some([cx - r, cy - r, cx + r, cy + r])
            }
        },
        GeomRef::Ellipse { cx, cy, rx, ry } => {
            if rx <= 0.0 || ry <= 0.0 {
                None
            } else {
                Some([cx - rx, cy - ry, cx + rx, cy + ry])
            }
        },
        GeomRef::Line { x1, y1, x2, y2 } => Some([x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)]),
        GeomRef::Path(iter) => path_fast_bounds(iter),
    }
}

/// Computes a fast conservative control-point hull of an `IrPathCmd` iterator.
pub(crate) fn path_fast_bounds(iter: impl Iterator<Item = IrPathCmd>) -> Option<[f32; 4]> {
    let mut acc = BoundsAcc::new();
    for cmd in iter {
        match cmd {
            IrPathCmd::MoveTo(x, y) | IrPathCmd::LineTo(x, y) => acc.include(x, y),
            IrPathCmd::QuadTo(x1, y1, x, y) => {
                acc.include(x1, y1);
                acc.include(x, y);
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                acc.include(x1, y1);
                acc.include(x2, y2);
                acc.include(x, y);
            },
            IrPathCmd::Close => {},
        }
    }
    acc.finish()
}

/// Computes the tight analytical bounding box `[min_x, min_y, max_x, max_y]` of `geom` in local user space.
///
/// Solves quadratic and cubic Bézier extrema analytically rather than returning the looser
/// control-point hull (required for exact `objectBoundingBox` gradients, clips, and masks).
pub(crate) fn geom_tight_bounds(geom: GeomRef<'_>) -> Option<[f32; 4]> {
    match geom {
        GeomRef::Rect { x, y, w, h, .. } => {
            if w <= 0.0 || h <= 0.0 {
                None
            } else {
                Some([x, y, x + w, y + h])
            }
        },
        GeomRef::Circle { cx, cy, r } => {
            if r <= 0.0 {
                None
            } else {
                Some([cx - r, cy - r, cx + r, cy + r])
            }
        },
        GeomRef::Ellipse { cx, cy, rx, ry } => {
            if rx <= 0.0 || ry <= 0.0 {
                None
            } else {
                Some([cx - rx, cy - ry, cx + rx, cy + ry])
            }
        },
        GeomRef::Line { x1, y1, x2, y2 } => Some([x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)]),
        GeomRef::Path(iter) => path_tight_bounds(iter),
    }
}

struct BoundsAcc {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

impl BoundsAcc {
    const fn new() -> Self {
        Self {
            min_x: f32::INFINITY,
            min_y: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            max_y: f32::NEG_INFINITY,
        }
    }

    #[inline]
    fn include_x(&mut self, x: f32) {
        if x.is_finite() {
            if x < self.min_x {
                self.min_x = x;
            }
            if x > self.max_x {
                self.max_x = x;
            }
        }
    }

    #[inline]
    fn include_y(&mut self, y: f32) {
        if y.is_finite() {
            if y < self.min_y {
                self.min_y = y;
            }
            if y > self.max_y {
                self.max_y = y;
            }
        }
    }

    #[inline]
    fn include(&mut self, x: f32, y: f32) {
        self.include_x(x);
        self.include_y(y);
    }

    fn finish(self) -> Option<[f32; 4]> {
        if self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x.is_finite()
            && self.max_y.is_finite()
        {
            Some([self.min_x, self.min_y, self.max_x, self.max_y])
        } else {
            None
        }
    }
}

/// Computes the tight analytical bounding box of an `IrPathCmd` iterator in local user space.
pub(crate) fn path_tight_bounds(iter: impl Iterator<Item = IrPathCmd>) -> Option<[f32; 4]> {
    let mut acc = BoundsAcc::new();
    let mut cur = (0.0f32, 0.0f32);
    let mut start = (0.0f32, 0.0f32);
    for cmd in iter {
        match cmd {
            IrPathCmd::MoveTo(x, y) => {
                acc.include(x, y);
                cur = (x, y);
                start = cur;
            },
            IrPathCmd::LineTo(x, y) => {
                acc.include(cur.0, cur.1);
                acc.include(x, y);
                cur = (x, y);
            },
            IrPathCmd::QuadTo(x1, y1, x, y) => {
                acc.include(cur.0, cur.1);
                acc.include(x, y);
                quad_extrema_1d(cur.0, x1, x, &mut |vx| acc.include_x(vx));
                quad_extrema_1d(cur.1, y1, y, &mut |vy| acc.include_y(vy));
                cur = (x, y);
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                acc.include(cur.0, cur.1);
                acc.include(x, y);
                cubic_extrema_1d(cur.0, x1, x2, x, &mut |vx| acc.include_x(vx));
                cubic_extrema_1d(cur.1, y1, y2, y, &mut |vy| acc.include_y(vy));
                cur = (x, y);
            },
            IrPathCmd::Close => {
                cur = start;
            },
        }
    }

    acc.finish()
}

#[inline]
fn quad_extrema_1d(p0: f32, p1: f32, p2: f32, emit: &mut impl FnMut(f32)) {
    let lo = p0.min(p2);
    let hi = p0.max(p2);
    if p1 >= lo && p1 <= hi {
        return;
    }
    let (p0, p1, p2) = (p0 as f64, p1 as f64, p2 as f64);
    let denom = p0 - 2.0 * p1 + p2;
    if denom != 0.0 {
        let t = (p0 - p1) / denom;
        if t.is_finite() && t > 0.0 && t < 1.0 {
            let u = 1.0 - t;
            emit((u * u * p0 + 2.0 * u * t * p1 + t * t * p2) as f32);
        }
    }
}

#[inline]
fn cubic_extrema_1d(p0: f32, p1: f32, p2: f32, p3: f32, emit: &mut impl FnMut(f32)) {
    let lo = p0.min(p3);
    let hi = p0.max(p3);
    if p1 >= lo && p1 <= hi && p2 >= lo && p2 <= hi {
        return;
    }
    let (p0, p1, p2, p3) = (p0 as f64, p1 as f64, p2 as f64, p3 as f64);
    let a = -p0 + 3.0 * p1 - 3.0 * p2 + p3;
    let b = 2.0 * (p0 - 2.0 * p1 + p2);
    let c = p1 - p0;
    let eval = |t: f64| -> f32 {
        let u = 1.0 - t;
        (u * u * u * p0 + 3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t * p3) as f32
    };
    if libm::fabs(a) <= 1e-12 * (libm::fabs(b) + libm::fabs(c)) {
        if b != 0.0 {
            let t = -c / b;
            if t.is_finite() && t > 0.0 && t < 1.0 {
                emit(eval(t));
            }
        }
        return;
    }
    let disc = b * b - 4.0 * a * c;
    if disc < 0.0 {
        return;
    }
    let s = libm::sqrt(disc);
    // Citardauq form avoids catastrophic cancellation when |a| << |b|.
    let q = -0.5 * (b + if b >= 0.0 { s } else { -s });
    if q != 0.0 {
        let t1 = q / a;
        let t2 = c / q;
        if t1 > 0.0 && t1 < 1.0 {
            emit(eval(t1));
        }
        if t2 > 0.0 && t2 < 1.0 {
            emit(eval(t2));
        }
    } else {
        let t = -b / (2.0 * a);
        if t > 0.0 && t < 1.0 {
            emit(eval(t));
        }
    }
}

/// Computes tight bounding box of a streaming [`GeomRef`] transformed by affine matrix `m`.
pub(crate) fn geom_transformed_tight_bounds(geom: GeomRef<'_>, m: [f32; 6]) -> Option<[f32; 4]> {
    if m[1] == 0.0 && m[2] == 0.0 {
        return geom_tight_bounds(geom).map(|b| transform_bounds(b, m));
    }
    match geom {
        GeomRef::Rect { x, y, w, h, rx, ry } => rect_transformed_bounds(x, y, w, h, rx, ry, m),
        GeomRef::Circle { cx, cy, r } => ellipse_transformed_bounds(cx, cy, r, r, m),
        GeomRef::Ellipse { cx, cy, rx, ry } => ellipse_transformed_bounds(cx, cy, rx, ry, m),
        GeomRef::Line { x1, y1, x2, y2 } => {
            let p0 = transform_point(m, x1, y1);
            let p1 = transform_point(m, x2, y2);
            Some([p0.0.min(p1.0), p0.1.min(p1.1), p0.0.max(p1.0), p0.1.max(p1.1)])
        },
        GeomRef::Path(iter) => path_iter_transformed_tight_bounds(iter, m),
    }
}

/// Computes tight bounding box of an owned [`IrGeom`] transformed by affine matrix `m`.
#[cfg(feature = "alloc")]
pub(crate) fn ir_geom_transformed_tight_bounds(geom: &IrGeom, m: [f32; 6]) -> Option<[f32; 4]> {
    if m[1] == 0.0 && m[2] == 0.0 {
        return crate::engine::ir_geom_tight_bounds(geom).map(|b| transform_bounds(b, m));
    }
    match *geom {
        IrGeom::Rect { x, y, w, h, rx, ry } => rect_transformed_bounds(x, y, w, h, rx, ry, m),
        IrGeom::Circle { cx, cy, r } => ellipse_transformed_bounds(cx, cy, r, r, m),
        IrGeom::Ellipse { cx, cy, rx, ry } => ellipse_transformed_bounds(cx, cy, rx, ry, m),
        IrGeom::Line { x1, y1, x2, y2 } => {
            let p0 = transform_point(m, x1, y1);
            let p1 = transform_point(m, x2, y2);
            Some([p0.0.min(p1.0), p0.1.min(p1.1), p0.0.max(p1.0), p0.1.max(p1.1)])
        },
        IrGeom::Path(ref cmds) => path_iter_transformed_tight_bounds(cmds.iter().copied(), m),
    }
}

fn ellipse_transformed_bounds(cx: f32, cy: f32, rx: f32, ry: f32, m: [f32; 6]) -> Option<[f32; 4]> {
    if !cx.is_finite() || !cy.is_finite() || !rx.is_finite() || !ry.is_finite() || rx <= 0.0 || ry <= 0.0 {
        return None;
    }
    let (tcx, tcy) = transform_point(m, cx, cy);
    let hx = libm::hypotf(m[0] * rx, m[2] * ry);
    let hy = libm::hypotf(m[1] * rx, m[3] * ry);
    Some([tcx - hx, tcy - hy, tcx + hx, tcy + hy])
}

fn rect_transformed_bounds(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rx: f32,
    ry: f32,
    m: [f32; 6],
) -> Option<[f32; 4]> {
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let rx = if rx.is_finite() {
        rx.clamp(0.0, w * 0.5)
    } else {
        0.0
    };
    let ry = if ry.is_finite() {
        ry.clamp(0.0, h * 0.5)
    } else {
        0.0
    };
    if rx <= 0.0 || ry <= 0.0 {
        return Some(transform_bounds([x, y, x + w, y + h], m));
    }
    let hx = libm::hypotf(m[0] * rx, m[2] * ry);
    let hy = libm::hypotf(m[1] * rx, m[3] * ry);
    let inner = transform_bounds([x + rx, y + ry, x + w - rx, y + h - ry], m);
    Some([inner[0] - hx, inner[1] - hy, inner[2] + hx, inner[3] + hy])
}

fn path_iter_transformed_tight_bounds(
    cmds: impl IntoIterator<Item = IrPathCmd>,
    m: [f32; 6],
) -> Option<[f32; 4]> {
    let mut acc = BoundsAcc::new();
    let mut cur = (0.0f32, 0.0f32);
    let mut start = (0.0f32, 0.0f32);
    for cmd in cmds {
        match cmd {
            IrPathCmd::MoveTo(x, y) => {
                let p = transform_point(m, x, y);
                acc.include(p.0, p.1);
                cur = p;
                start = p;
            },
            IrPathCmd::LineTo(x, y) => {
                let p = transform_point(m, x, y);
                acc.include(p.0, p.1);
                cur = p;
            },
            IrPathCmd::QuadTo(x1, y1, x, y) => {
                let c1 = transform_point(m, x1, y1);
                let p = transform_point(m, x, y);
                acc.include(p.0, p.1);
                quad_extrema_1d(cur.0, c1.0, p.0, &mut |ex| acc.include_x(ex));
                quad_extrema_1d(cur.1, c1.1, p.1, &mut |ey| acc.include_y(ey));
                cur = p;
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                let c1 = transform_point(m, x1, y1);
                let c2 = transform_point(m, x2, y2);
                let p = transform_point(m, x, y);
                acc.include(p.0, p.1);
                cubic_extrema_1d(cur.0, c1.0, c2.0, p.0, &mut |ex| acc.include_x(ex));
                cubic_extrema_1d(cur.1, c1.1, c2.1, p.1, &mut |ey| acc.include_y(ey));
                cur = p;
            },
            IrPathCmd::Close => {
                cur = start;
            },
        }
    }
    acc.finish()
}

/// Transforms an axis-aligned local bounding box `[x0, y0, x1, y1]` through `m` and returns
/// the enclosing axis-aligned bounding box.
#[inline]
pub(crate) fn transform_bounds(b: [f32; 4], m: [f32; 6]) -> [f32; 4] {
    let corners = [
        transform_point(m, b[0], b[1]),
        transform_point(m, b[2], b[1]),
        transform_point(m, b[2], b[3]),
        transform_point(m, b[0], b[3]),
    ];
    let mut min_x = corners[0].0;
    let mut min_y = corners[0].1;
    let mut max_x = corners[0].0;
    let mut max_y = corners[0].1;
    for &(x, y) in &corners[1..] {
        if x < min_x {
            min_x = x;
        }
        if y < min_y {
            min_y = y;
        }
        if x > max_x {
            max_x = x;
        }
        if y > max_y {
            max_y = y;
        }
    }
    [min_x, min_y, max_x, max_y]
}

/// Union of two optional `[min_x, min_y, max_x, max_y]` bounding boxes.
#[inline]
pub(crate) fn union_bounds(a: Option<[f32; 4]>, b: Option<[f32; 4]>) -> Option<[f32; 4]> {
    match (a, b) {
        (Some(a), Some(b)) => Some([a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}
