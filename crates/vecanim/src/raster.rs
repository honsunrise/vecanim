//! Pure-Rust `#![no_std]` analytical 256-level anti-aliased scanline rasterizer.
//!
//! Uses exact 24.8 fixed-point trapezoidal cell integration (the FreeType `ftgrays` /
//! `rlottie sw_engine` algorithm) with automatic vertical band bisection and horizontal
//! tile bisection so complex shapes render with 100% exactness even into tiny
//! caller-supplied cell buffers without heap allocation.

use vecanim_ir::math::round_f64;

use crate::surface::div255;

const PIXEL_BITS: i32 = 8;
const ONE_PIXEL: i64 = 1 << PIXEL_BITS;
const MAX_BAND_HEIGHT: usize = 32;
const NULL_NODE: u32 = u32::MAX;
const MAX_SURFACE_DIM: u32 = (i32::MAX >> (PIXEL_BITS + 1)) as u32;

/// Fill winding rule for rasterization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillRule {
    /// Non-zero winding rule.
    Winding,
    /// Even-odd parity rule.
    EvenOdd,
}

/// One analytical coverage cell inside the caller-supplied zero-allocation raster buffer.
///
/// Size: 16 bytes. A typical 64x64 icon needs 256–1024 cells (4–16 KB of stack or static RAM);
/// smaller buffers automatically trigger vertical and horizontal bisection without dropping geometry.
#[derive(Clone, Copy, Debug)]
pub struct CellNode {
    x: i32,
    cover: i32,
    area: i32,
    next: u32,
}

impl Default for CellNode {
    #[inline]
    fn default() -> Self {
        Self {
            x: 0,
            cover: 0,
            area: 0,
            next: NULL_NODE,
        }
    }
}

/// Edge sink invoked during band rasterization.
pub(crate) trait EdgeSink {
    /// Emits a directed straight edge `(x1, y1) -> (x2, y2)` in pixel coordinates.
    fn line_to_edge(&mut self, x1: f32, y1: f32, x2: f32, y2: f32);

    /// Active device-space raster tile `(clip_x0, band_y0, clip_x1, band_y1)` if available.
    fn clip_bounds(&self) -> Option<(f32, f32, f32, f32)> {
        None
    }
}

/// Banded analytical scanline rasterizer operating on a borrowed `&mut [CellNode]` scratch slice
/// over an active pixel tile `[clip_x0 .. clip_x1) x [band_y0 .. band_y1)`.
pub(crate) struct BandRasterizer<'a> {
    mask_stride: u32,
    clip_x0: i32,
    clip_x1: i32,
    band_y0: i32,
    band_y1: i32,
    row_heads: [u32; MAX_BAND_HEIGHT],
    cells: &'a mut [CellNode],
    used: usize,
    overflowed: bool,
}

impl<'a> BandRasterizer<'a> {
    fn new(
        mask_stride: u32,
        clip_x0: i32,
        clip_x1: i32,
        band_y0: i32,
        band_y1: i32,
        cells: &'a mut [CellNode],
    ) -> Self {
        Self {
            mask_stride,
            clip_x0,
            clip_x1,
            band_y0,
            band_y1,
            row_heads: [NULL_NODE; MAX_BAND_HEIGHT],
            cells,
            used: 0,
            overflowed: false,
        }
    }

    #[inline]
    fn add_cell(&mut self, ex: i32, ey: i32, cover: i32, area: i32) {
        if self.overflowed || (cover == 0 && area == 0) {
            return;
        }
        if ey < self.band_y0 || ey >= self.band_y1 || ex < self.clip_x0 || ex >= self.clip_x1 {
            return;
        }
        let row_idx = (ey - self.band_y0) as usize;

        let mut prev = NULL_NODE;
        let mut cur = self.row_heads[row_idx];
        while cur != NULL_NODE {
            let node = &mut self.cells[cur as usize];
            if node.x == ex {
                node.cover = node.cover.saturating_add(cover);
                node.area = node.area.saturating_add(area);
                return;
            }
            if node.x > ex {
                break;
            }
            prev = cur;
            cur = node.next;
        }

        if self.used >= self.cells.len() {
            self.overflowed = true;
            return;
        }
        let new_idx = self.used as u32;
        self.used += 1;
        self.cells[new_idx as usize] = CellNode {
            x: ex,
            cover,
            area,
            next: cur,
        };
        if prev == NULL_NODE {
            self.row_heads[row_idx] = new_idx;
        } else {
            self.cells[prev as usize].next = new_idx;
        }
    }

    fn render_scanline(&mut self, ey: i32, mut x1: i64, mut y1: i32, mut x2: i64, mut y2: i32) {
        let delta = y2 - y1;
        if delta == 0 || self.overflowed {
            return;
        }
        let min_x = (self.clip_x0 as i64) << PIXEL_BITS;
        let max_x = (self.clip_x1 as i64) << PIXEL_BITS;

        // Completely to the left of the active tile: accumulate winding at clip_x0 with zero local area.
        if x1 <= min_x && x2 <= min_x {
            self.add_cell(self.clip_x0, ey, delta, 0);
            return;
        }
        // Completely to the right of the active tile: no effect on pixels [clip_x0..clip_x1).
        if x1 >= max_x && x2 >= max_x {
            return;
        }

        // Clip left boundary (x = min_x): portion with x < min_x still contributes cover at clip_x0.
        if x1 < min_x {
            let y_mid = y1 + (((y2 - y1) as i64 * (min_x - x1)) / (x2 - x1)) as i32;
            self.add_cell(self.clip_x0, ey, y_mid - y1, 0);
            x1 = min_x;
            y1 = y_mid;
        } else if x2 < min_x {
            let y_mid = y1 + (((y2 - y1) as i64 * (min_x - x1)) / (x2 - x1)) as i32;
            self.add_cell(self.clip_x0, ey, y2 - y_mid, 0);
            x2 = min_x;
            y2 = y_mid;
        }

        // Clip right boundary (x = max_x): portion with x >= max_x is discarded.
        if x1 > max_x {
            let y_mid = y1 + (((y2 - y1) as i64 * (max_x - x1)) / (x2 - x1)) as i32;
            x1 = max_x;
            y1 = y_mid;
        } else if x2 > max_x {
            let y_mid = y1 + (((y2 - y1) as i64 * (max_x - x1)) / (x2 - x1)) as i32;
            x2 = max_x;
            y2 = y_mid;
        }

        if y1 == y2 || (x1 == max_x && x2 == max_x) {
            return;
        }

        let ex1 = if x1 == max_x {
            self.clip_x1 - 1
        } else {
            (x1 >> PIXEL_BITS) as i32
        };
        let ex2 = if x2 == max_x {
            self.clip_x1 - 1
        } else {
            (x2 >> PIXEL_BITS) as i32
        };

        if ex1 == ex2 {
            let base = (ex1 as i64) << PIXEL_BITS;
            let fx1 = (x1 - base) as i32;
            let fx2 = (x2 - base) as i32;
            let d = y2 - y1;
            self.add_cell(ex1, ey, d, (fx1 + fx2) * d);
            return;
        }

        let dx = x2 - x1;
        let dy = (y2 - y1) as i64;
        let step = if x2 > x1 { 1 } else { -1 };
        let mut ex = ex1;
        let mut cur_x = x1;
        let mut cur_y = y1;

        while ex != ex2 {
            let boundary_x = if step > 0 {
                ((ex + 1) as i64) << PIXEL_BITS
            } else {
                (ex as i64) << PIXEL_BITS
            };
            let next_y = y1 + ((dy * (boundary_x - x1)) / dx) as i32;
            let base = (ex as i64) << PIXEL_BITS;
            let fx1 = (cur_x - base) as i32;
            let fx2 = (boundary_x - base) as i32;
            let d = next_y - cur_y;
            self.add_cell(ex, ey, d, (fx1 + fx2) * d);
            cur_x = boundary_x;
            cur_y = next_y;
            ex += step;
        }

        let base = (ex2 as i64) << PIXEL_BITS;
        let fx1 = (cur_x - base) as i32;
        let fx2 = (x2 - base) as i32;
        let d = y2 - cur_y;
        self.add_cell(ex2, ey, d, (fx1 + fx2) * d);
    }

    fn render_line(&mut self, fx1: i64, fy1: i64, fx2: i64, fy2: i64) {
        if fy1 == fy2 || self.overflowed {
            return;
        }
        let band_top = (self.band_y0 as i64) << PIXEL_BITS;
        let band_bot = (self.band_y1 as i64) << PIXEL_BITS;

        if (fy1 <= band_top && fy2 <= band_top) || (fy1 >= band_bot && fy2 >= band_bot) {
            return;
        }

        let dx = fx2 - fx1;
        let dy = fy2 - fy1;

        let (mut cx1, mut cy1) = (fx1, fy1);
        let (mut cx2, mut cy2) = (fx2, fy2);

        if cy1 < band_top {
            cx1 = fx1 + (dx * (band_top - fy1)) / dy;
            cy1 = band_top;
        } else if cy1 > band_bot {
            cx1 = fx1 + (dx * (band_bot - fy1)) / dy;
            cy1 = band_bot;
        }

        if cy2 < band_top {
            cx2 = fx1 + (dx * (band_top - fy1)) / dy;
            cy2 = band_top;
        } else if cy2 > band_bot {
            cx2 = fx1 + (dx * (band_bot - fy1)) / dy;
            cy2 = band_bot;
        }

        if cy1 == cy2 {
            return;
        }

        let step = if cy2 > cy1 { 1 } else { -1 };
        let ey_start = (if step > 0 {
            cy1 >> PIXEL_BITS
        } else {
            (cy1 - 1) >> PIXEL_BITS
        }) as i32;
        let ey_end = (if step > 0 {
            (cy2 - 1) >> PIXEL_BITS
        } else {
            cy2 >> PIXEL_BITS
        }) as i32;

        if ey_start == ey_end {
            let base_y = (ey_start as i64) << PIXEL_BITS;
            self.render_scanline(
                ey_start,
                cx1,
                (cy1 - base_y) as i32,
                cx2,
                (cy2 - base_y) as i32,
            );
            return;
        }

        let mut ey = ey_start;
        let mut cur_x = cx1;
        let mut cur_y = cy1;

        while ey != ey_end {
            let boundary_y = if step > 0 {
                ((ey + 1) as i64) << PIXEL_BITS
            } else {
                (ey as i64) << PIXEL_BITS
            };
            let next_x = fx1 + (dx * (boundary_y - fy1)) / dy;
            let base_y = (ey as i64) << PIXEL_BITS;
            self.render_scanline(
                ey,
                cur_x,
                (cur_y - base_y) as i32,
                next_x,
                (boundary_y - base_y) as i32,
            );
            cur_x = next_x;
            cur_y = boundary_y;
            ey += step;
        }

        let base_y = (ey_end as i64) << PIXEL_BITS;
        self.render_scanline(
            ey_end,
            cur_x,
            (cur_y - base_y) as i32,
            cx2,
            (cy2 - base_y) as i32,
        );
    }

    fn sweep(
        &self,
        fill_rule: FillRule,
        clip_mask: Option<&[u8]>,
        emit_span: &mut impl FnMut(u32, u32, u32, u8),
    ) {
        let band_h = (self.band_y1 - self.band_y0) as usize;
        for row_idx in 0..band_h {
            let mut cur = self.row_heads[row_idx];
            if cur == NULL_NODE {
                continue;
            }
            let y = (self.band_y0 + row_idx as i32) as u32;
            let mut cover_acc: i64 = 0;
            let mut prev_x: i32 = self.clip_x0;

            while cur != NULL_NODE {
                let cell = self.cells[cur as usize];
                let cx = cell.x;

                if cx > prev_x && cover_acc != 0 {
                    let cov = coverage_from_area(cover_acc << (PIXEL_BITS + 1), fill_rule);
                    if cov > 0 {
                        emit_clipped_span(
                            y,
                            prev_x as u32,
                            (cx - prev_x) as u32,
                            cov,
                            self.mask_stride,
                            clip_mask,
                            emit_span,
                        );
                    }
                }

                cover_acc += cell.cover as i64;
                let area = (cover_acc << (PIXEL_BITS + 1)) - cell.area as i64;
                let cov = coverage_from_area(area, fill_rule);
                if cov > 0 {
                    emit_clipped_span(
                        y,
                        cx as u32,
                        1,
                        cov,
                        self.mask_stride,
                        clip_mask,
                        emit_span,
                    );
                }

                prev_x = cx + 1;
                cur = cell.next;
            }

            if prev_x < self.clip_x1 && cover_acc != 0 {
                let cov = coverage_from_area(cover_acc << (PIXEL_BITS + 1), fill_rule);
                if cov > 0 {
                    emit_clipped_span(
                        y,
                        prev_x as u32,
                        (self.clip_x1 - prev_x) as u32,
                        cov,
                        self.mask_stride,
                        clip_mask,
                        emit_span,
                    );
                }
            }
        }
    }
}

impl EdgeSink for BandRasterizer<'_> {
    #[inline]
    fn line_to_edge(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) {
        if self.overflowed || !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite()
        {
            return;
        }
        // Clip vertically to the current band in f64 before 24.8 fixed-point conversion so
        // far-off diagonal edges preserve their exact slope without integer clamping distortion.
        let top = self.band_y0 as f64;
        let bot = self.band_y1 as f64;
        let (mut ax, mut ay) = (x1 as f64, y1 as f64);
        let (mut bx, mut by) = (x2 as f64, y2 as f64);
        if (ay <= top && by <= top) || (ay >= bot && by >= bot) || ay == by {
            return;
        }
        let (orig_ax, orig_ay) = (ax, ay);
        let (orig_bx, orig_by) = (bx, by);
        let dx = orig_bx - orig_ax;
        let dy = orig_by - orig_ay;
        let clip_x = |y_clip: f64| -> f64 {
            if libm::fabs(y_clip - orig_ay) <= libm::fabs(y_clip - orig_by) {
                orig_ax + dx * ((y_clip - orig_ay) / dy)
            } else {
                orig_bx + dx * ((y_clip - orig_by) / dy)
            }
        };
        if ay < top {
            ax = clip_x(top);
            ay = top;
        } else if ay > bot {
            ax = clip_x(bot);
            ay = bot;
        }
        if by < top {
            bx = clip_x(top);
            by = top;
        } else if by > bot {
            bx = clip_x(bot);
            by = bot;
        }
        if ay == by {
            return;
        }

        // Clip horizontally against `±X_LIM_DEV` in f64 before 24.8 fixed-point conversion so
        // far-off diagonal edges preserve their exact slope while clamped exterior spans keep winding.
        const X_LIM: f64 = (1i64 << 36) as f64;
        const X_LIM_DEV: f64 = X_LIM / ONE_PIXEL as f64;
        let emit_fx = |raster: &mut BandRasterizer<'_>, x0: f64, y0: f64, x1: f64, y1: f64| {
            let fy0 = round_f64(y0 * ONE_PIXEL as f64) as i64;
            let fy1 = round_f64(y1 * ONE_PIXEL as f64) as i64;
            if fy0 == fy1 {
                return;
            }
            let fx0 = round_f64((x0 * ONE_PIXEL as f64).clamp(-X_LIM, X_LIM)) as i64;
            let fx1 = round_f64((x1 * ONE_PIXEL as f64).clamp(-X_LIM, X_LIM)) as i64;
            raster.render_line(fx0, fy0, fx1, fy1);
        };
        if (ax <= -X_LIM_DEV && bx <= -X_LIM_DEV) || (ax >= X_LIM_DEV && bx >= X_LIM_DEV) {
            emit_fx(self, ax, ay, bx, by);
            return;
        }
        if ax.abs() <= X_LIM_DEV && bx.abs() <= X_LIM_DEV {
            emit_fx(self, ax, ay, bx, by);
            return;
        }
        let seg_dx = bx - ax;
        let seg_dy = by - ay;
        let mut pts = [(0.0f64, 0.0f64); 4];
        let mut count = 0usize;
        pts[count] = (ax, ay);
        count += 1;
        let mut ts = [0.0f64; 2];
        let mut tc = 0usize;
        if seg_dx != 0.0 {
            for bound in [-X_LIM_DEV, X_LIM_DEV] {
                let t = (bound - ax) / seg_dx;
                if t > 0.0 && t < 1.0 {
                    ts[tc] = t;
                    tc += 1;
                }
            }
        }
        if tc == 2 && ts[0] > ts[1] {
            ts.swap(0, 1);
        }
        for &t in &ts[..tc] {
            pts[count] = (ax + seg_dx * t, ay + seg_dy * t);
            count += 1;
        }
        pts[count] = (bx, by);
        count += 1;
        for w in pts[..count].windows(2) {
            emit_fx(self, w[0].0, w[0].1, w[1].0, w[1].1);
        }
    }

    #[inline]
    fn clip_bounds(&self) -> Option<(f32, f32, f32, f32)> {
        Some((
            self.clip_x0 as f32,
            self.band_y0 as f32,
            self.clip_x1 as f32,
            self.band_y1 as f32,
        ))
    }
}

#[inline(always)]
fn coverage_from_area(area: i64, fill_rule: FillRule) -> u8 {
    let mut cov = area.unsigned_abs() >> (PIXEL_BITS + 1);
    match fill_rule {
        FillRule::Winding => {
            if cov >= 256 {
                255
            } else {
                cov as u8
            }
        }
        FillRule::EvenOdd => {
            cov &= 511;
            if cov >= 256 {
                cov = 511 - cov;
            }
            cov as u8
        }
    }
}

#[inline]
fn emit_clipped_span(
    y: u32,
    x: u32,
    len: u32,
    cov: u8,
    width: u32,
    clip_mask: Option<&[u8]>,
    emit_span: &mut impl FnMut(u32, u32, u32, u8),
) {
    let Some(mask) = clip_mask else {
        emit_span(y, x, len, cov);
        return;
    };
    let row_off = (y as usize) * (width as usize);
    let mut run_start = x;
    let mut run_cov = 0u8;
    let mut run_len = 0u32;

    for i in 0..len {
        let px = x + i;
        let m = mask.get(row_off + px as usize).copied().unwrap_or(0);
        let eff = if m == 255 {
            cov
        } else if m == 0 {
            0
        } else {
            div255(cov as u32 * m as u32)
        };
        if eff == run_cov {
            run_len += 1;
        } else {
            if run_len > 0 && run_cov > 0 {
                emit_span(y, run_start, run_len, run_cov);
            }
            run_start = px;
            run_cov = eff;
            run_len = 1;
        }
    }
    if run_len > 0 && run_cov > 0 {
        emit_span(y, run_start, run_len, run_cov);
    }
}

/// Rasterizes edges emitted by `feed_edges` across `y_bounds` (or `[0..height)`) in horizontal bands,
/// automatically bisecting vertically and (on single-scanline overflow) horizontally
/// so no incomplete scanline is ever committed even into minimal cell buffers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rasterize_banded(
    width: u32,
    height: u32,
    y_bounds: Option<(i32, i32)>,
    fill_rule: FillRule,
    cells: &mut [CellNode],
    clip_mask: Option<&[u8]>,
    mut feed_edges: impl FnMut(&mut dyn EdgeSink),
    mut emit_span: impl FnMut(u32, u32, u32, u8),
) {
    if width == 0 || height == 0 || cells.is_empty() {
        return;
    }
    let w = width.min(MAX_SURFACE_DIM) as i32;
    let h = height.min(MAX_SURFACE_DIM) as i32;
    let (y_start, y_end) = match y_bounds {
        Some((by0, by1)) => (by0.clamp(0, h), by1.clamp(0, h)),
        None => (0, h),
    };
    if y_start >= y_end {
        return;
    }

    // Explicit stack of `(by0, by1, bx0, bx1)` tiles; max depth is log2(32) + log2(MAX_SURFACE_DIM) <= 27.
    let mut stack: [(i32, i32, i32, i32); 32] = [(0, 0, 0, 0); 32];
    let mut y0 = y_start;

    while y0 < y_end {
        let y1 = (y0 + MAX_BAND_HEIGHT as i32).min(y_end);
        stack[0] = (y0, y1, 0, w);
        let mut sp = 1usize;

        while sp > 0 {
            sp -= 1;
            let (by0, by1, bx0, bx1) = stack[sp];
            let mut rast = BandRasterizer::new(width, bx0, bx1, by0, by1, cells);
            feed_edges(&mut rast);

            if rast.overflowed {
                if by1 - by0 > 1 && sp + 2 <= stack.len() {
                    let mid_y = by0 + (by1 - by0) / 2;
                    stack[sp] = (mid_y, by1, bx0, bx1);
                    stack[sp + 1] = (by0, mid_y, bx0, bx1);
                    sp += 2;
                    continue;
                }
                if bx1 - bx0 > 1 && sp + 2 <= stack.len() {
                    let mid_x = bx0 + (bx1 - bx0) / 2;
                    stack[sp] = (by0, by1, mid_x, bx1);
                    stack[sp + 1] = (by0, by1, bx0, mid_x);
                    sp += 2;
                    continue;
                }
                // Never sweep a corrupted/overflowed tile.
                continue;
            }
            rast.sweep(fill_rule, clip_mask, &mut emit_span);
        }

        y0 = y1;
    }
}
