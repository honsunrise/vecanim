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
const MAX_BAND_HEIGHT: usize = 128;
const MAX_DENSE_WIDTH: usize = 512;
const NULL_NODE: u32 = u32::MAX;
pub(crate) const MAX_SURFACE_DIM: u32 = (i32::MAX >> (PIXEL_BITS + 1)) as u32;

/// Borrowed 8-bit clip/alpha mask covering a sub-rectangle `[x0..x0+width) x [y0..y0+height)`.
#[derive(Clone, Copy)]
pub(crate) struct ClipMaskRef<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) x0: u32,
    pub(crate) y0: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl<'a> ClipMaskRef<'a> {
    #[inline]
    pub(crate) const fn full(data: &'a [u8], width: u32, height: u32) -> Self {
        Self {
            data,
            x0: 0,
            y0: 0,
            width,
            height,
        }
    }
}

/// Fill winding rule for rasterization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillRule {
    /// Non-zero winding rule.
    Winding,
    /// Even-odd parity rule.
    EvenOdd,
}

/// One 16-byte analytical rasterization scratch slot inside the caller-supplied zero-allocation buffer.
///
/// Serves both the 1-bit-per-crossing dense prefix-sum rasterizer (4× `i32` finite-difference slots)
/// and the linked-list fallback rasterizer for tiny buffers or very wide surfaces.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub struct CellNode([i32; 4]);

#[inline(always)]
fn cells_as_i32_mut(cells: &mut [CellNode]) -> &mut [i32] {
    let len = cells.len().checked_mul(4).expect("cell buffer length overflow");
    // SAFETY: `CellNode` is `#[repr(transparent)]` over `[i32; 4]`, so `&mut [CellNode]`
    // has identical alignment and contiguous layout to `[i32; cells.len() * 4]`.
    unsafe { core::slice::from_raw_parts_mut(cells.as_mut_ptr().cast::<i32>(), len) }
}

impl CellNode {
    #[inline(always)]
    const fn new_sparse(x: i32, cover: i32, area: i32, next: u32) -> Self {
        Self([x, cover, area, next as i32])
    }

    #[inline(always)]
    const fn x(self) -> i32 {
        self.0[0]
    }

    #[inline(always)]
    const fn cover(self) -> i32 {
        self.0[1]
    }

    #[inline(always)]
    const fn area(self) -> i32 {
        self.0[2]
    }

    #[inline(always)]
    const fn next(self) -> u32 {
        self.0[3] as u32
    }

    #[inline(always)]
    fn add_cover_area(&mut self, cover: i32, area: i32) {
        self.0[1] = self.0[1].saturating_add(cover);
        self.0[2] = self.0[2].saturating_add(area);
    }

    #[inline(always)]
    fn set_next(&mut self, next: u32) {
        self.0[3] = next as i32;
    }
}

impl Default for CellNode {
    #[inline]
    fn default() -> Self {
        Self([0; 4])
    }
}

/// Monomorphized edge receiver implemented by [`SparseDenseRasterizer`] and [`BandRasterizer`].
pub(crate) trait EdgeSink {
    fn line_to_edge(&mut self, x1: f32, y1: f32, x2: f32, y2: f32);
    fn clip_bounds(&self) -> Option<(f32, f32, f32, f32)>;
}

/// Monomorphized edge generator dispatched to either dense or sparse rasterizers with zero branches.
pub(crate) trait EdgeFeeder {
    fn feed<S: EdgeSink>(&mut self, sink: &mut S);
}

/// 1-bit-per-crossing dense analytical prefix-sum rasterizer:
/// - Zero linked lists, zero sorting, O(1) branchless finite-difference accumulation.
/// - 1 dirty bit per pixel crossing (halves sweep iterations vs 2-bit delta tracking and
///   eliminates word-boundary branches via exact carry-forwarding of `delta[col + 1]`).
/// - Flat `&mut [i32]` row-interleaved layout `[dirty_words | delta[0..=width]]` in the same
///   cache lines with zero stack memset and on-the-fly zeroing during `ctz` sweep.
/// - Incremental row pointer stepping (`rb += rb_step`), edge-level `row_dirty` range marking,
///   and branchless `f32` DDA for in-bounds segments.
pub(crate) struct SparseDenseRasterizer<'a> {
    clip_x0: i32,
    clip_x1: i32,
    band_y0: i32,
    band_y1: i32,
    width: usize,
    words_per_row: usize,
    /// Total `i32` slots per row: `words_per_row` dirty words followed immediately by `width + 1` deltas.
    row_stride: usize,
    row_dirty: [u32; 4],
    edge_count: u32,
    overflowed: bool,
    buf: &'a mut [i32],
}

/// Safe edge cap per dense band so `i32` delta/prefix-sum accumulation (`<= 131_072` per edge)
/// can never wrap signed 32-bit bounds (`16_000 * 131_072 < i32::MAX`).
const MAX_DENSE_EDGES: u32 = 16_000;

impl Drop for SparseDenseRasterizer<'_> {
    fn drop(&mut self) {
        if self.row_dirty == [0; 4] {
            return;
        }
        let row_stride = self.row_stride;
        for r_word in 0..4usize {
            let mut r_bits = self.row_dirty[r_word];
            if r_bits == 0 {
                continue;
            }
            self.row_dirty[r_word] = 0;
            let row_base_idx = r_word << 5;
            while r_bits != 0 {
                let r_bit = r_bits.trailing_zeros() as usize;
                r_bits &= r_bits - 1;
                let row = row_base_idx + r_bit;
                let row_off = row * row_stride;
                self.buf[row_off..row_off + row_stride].fill(0);
            }
        }
    }
}

impl<'a> SparseDenseRasterizer<'a> {
    #[inline]
    fn new(clip_x0: i32, clip_x1: i32, band_y0: i32, band_y1: i32, buf: &'a mut [i32]) -> Self {
        let width = (clip_x1 - clip_x0) as usize;
        let words_per_row = (width + 31) >> 5;
        let row_stride = words_per_row + width + 1;
        Self {
            clip_x0,
            clip_x1,
            band_y0,
            band_y1,
            width,
            words_per_row,
            row_stride,
            row_dirty: [0; 4],
            edge_count: 0,
            overflowed: false,
            buf,
        }
    }

    #[inline(always)]
    fn mark_row(&mut self, row: usize) {
        self.row_dirty[row >> 5] |= 1u32 << (row & 31);
    }

    #[inline(always)]
    fn mark_rows(&mut self, r_lo: usize, r_hi: usize) {
        let w0 = r_lo >> 5;
        let w1 = r_hi >> 5;
        let b0 = r_lo & 31;
        let b1 = r_hi & 31;
        if w0 == w1 {
            self.row_dirty[w0] |= (!0u32 << b0) & (!0u32 >> (31 - b1));
        } else {
            self.row_dirty[w0] |= !0u32 << b0;
            let mut w = w0 + 1;
            while w < w1 {
                self.row_dirty[w] = !0u32;
                w += 1;
            }
            self.row_dirty[w1] |= !0u32 >> (31 - b1);
        }
    }

    #[inline(always)]
    fn add_left_cover_rb(&mut self, rb: usize, d: i32) {
        if d == 0 {
            return;
        }
        let di = rb + self.words_per_row;
        self.buf[di] = self.buf[di].wrapping_add(d << (PIXEL_BITS + 1));
        self.buf[rb] = ((self.buf[rb] as u32) | 1u32) as i32;
    }

    #[inline(always)]
    fn add_delta_rb(&mut self, rb: usize, col: usize, d_lo: i32, d_hi: i32) {
        let di = rb + self.words_per_row + col;
        self.buf[di] = self.buf[di].wrapping_add(d_lo);
        self.buf[di + 1] = self.buf[di + 1].wrapping_add(d_hi);
        let wi = rb + (col >> 5);
        self.buf[wi] = ((self.buf[wi] as u32) | (1u32 << (col & 31))) as i32;
    }

    #[inline(never)]
    fn render_scanline_inbounds_rb(&mut self, rb: usize, lx1: i32, y1: i32, lx2: i32, y2: i32) {
        let col1 = (lx1 >> PIXEL_BITS) as usize;
        let col2 = (lx2 >> PIXEL_BITS) as usize;
        if col1 == col2 {
            let base = (col1 as i32) << PIXEL_BITS;
            let d = y2 - y1;
            let a = (lx1 - base + lx2 - base) * d;
            self.add_delta_rb(rb, col1, (d << (PIXEL_BITS + 1)) - a, a);
            return;
        }
        let step: i32 = if lx2 > lx1 { 1 } else { -1 };
        let inv_slope = (y2 - y1) as f32 / (lx2 - lx1) as f32;
        let y_lo = y1.min(y2);
        let y_hi = y1.max(y2);
        let first_bx = if step > 0 {
            (col1 as i32 + 1) << PIXEL_BITS
        } else {
            (col1 as i32) << PIXEL_BITS
        };

        if col1 as i32 + step == col2 as i32 {
            let next_y =
                (y1 + round_half_away_f32_i32((first_bx - lx1) as f32 * inv_slope)).clamp(y_lo, y_hi);
            let base = (col1 as i32) << PIXEL_BITS;
            let d = next_y - y1;
            if d != 0 {
                let a = (lx1 - base + first_bx - base) * d;
                self.add_delta_rb(rb, col1, (d << (PIXEL_BITS + 1)) - a, a);
            }
            let base2 = (col2 as i32) << PIXEL_BITS;
            let d2 = y2 - next_y;
            if d2 != 0 {
                let a2 = (first_bx - base2 + lx2 - base2) * d2;
                self.add_delta_rb(rb, col2, (d2 << (PIXEL_BITS + 1)) - a2, a2);
            }
            return;
        }

        let mut col = col1 as i32;
        let mut cur_x = lx1;
        let mut cur_y = y1;
        let mut boundary_x = first_bx;
        let bx_step = step << PIXEL_BITS;
        let mut yf = y1 as f32 + (first_bx - lx1) as f32 * inv_slope + 0.5;
        let y_step = (bx_step as f32) * inv_slope;

        while col != col2 as i32 {
            let next_y = (yf as i32).clamp(y_lo, y_hi);
            let d = next_y - cur_y;
            if d != 0 {
                let base = col << PIXEL_BITS;
                let a = (cur_x - base + boundary_x - base) * d;
                self.add_delta_rb(rb, col as usize, (d << (PIXEL_BITS + 1)) - a, a);
            }
            cur_x = boundary_x;
            cur_y = next_y;
            col += step;
            boundary_x += bx_step;
            yf += y_step;
        }
        let d = y2 - cur_y;
        if d != 0 {
            let base = (col2 as i32) << PIXEL_BITS;
            let a = (cur_x - base + lx2 - base) * d;
            self.add_delta_rb(rb, col2, (d << (PIXEL_BITS + 1)) - a, a);
        }
    }

    #[inline(never)]
    fn render_scanline_clipped_rb(&mut self, rb: usize, mut x1: i32, mut y1: i32, mut x2: i32, mut y2: i32) {
        let delta = y2 - y1;
        if delta == 0 {
            return;
        }
        let min_x = self.clip_x0 << PIXEL_BITS;
        let max_x = self.clip_x1 << PIXEL_BITS;

        if x1 <= min_x && x2 <= min_x {
            self.add_left_cover_rb(rb, delta);
            return;
        }
        if x1 >= max_x && x2 >= max_x {
            return;
        }

        let y_lo = y1.min(y2);
        let y_hi = y1.max(y2);
        if x1 < min_x {
            let y_mid = (y1
                + round_half_away_f32_i32((y2 - y1) as f32 * (min_x - x1) as f32 / (x2 - x1) as f32))
            .clamp(y_lo, y_hi);
            self.add_left_cover_rb(rb, y_mid - y1);
            x1 = min_x;
            y1 = y_mid;
        } else if x2 < min_x {
            let y_mid = (y1
                + round_half_away_f32_i32((y2 - y1) as f32 * (min_x - x1) as f32 / (x2 - x1) as f32))
            .clamp(y_lo, y_hi);
            self.add_left_cover_rb(rb, y2 - y_mid);
            x2 = min_x;
            y2 = y_mid;
        }

        if x1 > max_x {
            let y_mid = (y1
                + round_half_away_f32_i32((y2 - y1) as f32 * (max_x - x1) as f32 / (x2 - x1) as f32))
            .clamp(y_lo, y_hi);
            x1 = max_x;
            y1 = y_mid;
        } else if x2 > max_x {
            let y_mid = (y1
                + round_half_away_f32_i32((y2 - y1) as f32 * (max_x - x1) as f32 / (x2 - x1) as f32))
            .clamp(y_lo, y_hi);
            x2 = max_x;
            y2 = y_mid;
        }

        if y1 == y2 || (x1 == max_x && x2 == max_x) {
            return;
        }

        let lx1 = x1 - min_x;
        let lx2 = x2 - min_x;
        let max_lx = (self.width as i32) << PIXEL_BITS;
        let col1 = if lx1 == max_lx {
            self.width - 1
        } else {
            (lx1 >> PIXEL_BITS) as usize
        };
        let col2 = if lx2 == max_lx {
            self.width - 1
        } else {
            (lx2 >> PIXEL_BITS) as usize
        };

        if col1 == col2 {
            let base = (col1 as i32) << PIXEL_BITS;
            let d = y2 - y1;
            let a = (lx1 - base + lx2 - base) * d;
            self.add_delta_rb(rb, col1, (d << (PIXEL_BITS + 1)) - a, a);
            return;
        }

        let step = if lx2 > lx1 { 1 } else { -1 };
        let inv_slope = (y2 - y1) as f32 / (lx2 - lx1) as f32;
        let mut col = col1 as i32;
        let mut cur_x = lx1;
        let mut cur_y = y1;
        let mut boundary_x = if step > 0 {
            (col + 1) << PIXEL_BITS
        } else {
            col << PIXEL_BITS
        };
        let bx_step = step << PIXEL_BITS;
        let mut yf = y1 as f32 + (boundary_x - lx1) as f32 * inv_slope + 0.5;
        let y_step = (bx_step as f32) * inv_slope;

        while col != col2 as i32 {
            let next_y = (yf as i32).clamp(y_lo, y_hi);
            let d = next_y - cur_y;
            if d != 0 {
                let base = col << PIXEL_BITS;
                let a = (cur_x - base + boundary_x - base) * d;
                self.add_delta_rb(rb, col as usize, (d << (PIXEL_BITS + 1)) - a, a);
            }
            cur_x = boundary_x;
            cur_y = next_y;
            col += step;
            boundary_x += bx_step;
            yf += y_step;
        }
        let d = y2 - cur_y;
        if d != 0 {
            let base = (col2 as i32) << PIXEL_BITS;
            let a = (cur_x - base + lx2 - base) * d;
            self.add_delta_rb(rb, col2, (d << (PIXEL_BITS + 1)) - a, a);
        }
    }

    #[inline]
    fn render_line_dense(&mut self, fx1: i32, fy1: i32, fx2: i32, fy2: i32) {
        if fy1 == fy2 {
            return;
        }
        let slope = (fx2 - fx1) as f32 / (fy2 - fy1) as f32;
        self.render_line_dense_with_origin(fx1, fy1, slope, fx1, fy1, fx2, fy2);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_line_dense_with_origin(
        &mut self,
        orig_fx1: i32,
        orig_fy1: i32,
        slope: f32,
        fx1: i32,
        fy1: i32,
        fx2: i32,
        fy2: i32,
    ) {
        if fy1 == fy2 {
            return;
        }
        let min_x = self.clip_x0 << PIXEL_BITS;
        let max_x = self.clip_x1 << PIXEL_BITS;
        if fx1 >= max_x && fx2 >= max_x {
            return;
        }

        let step = if fy2 > fy1 { 1 } else { -1 };
        let ey_start = if step > 0 {
            fy1 >> PIXEL_BITS
        } else {
            (fy1 - 1) >> PIXEL_BITS
        };
        let ey_end = if step > 0 {
            (fy2 - 1) >> PIXEL_BITS
        } else {
            fy2 >> PIXEL_BITS
        };
        let r_start = (ey_start - self.band_y0) as usize;
        let r_end = (ey_end - self.band_y0) as usize;
        if r_start == r_end {
            self.mark_row(r_start);
        } else if step > 0 {
            self.mark_rows(r_start, r_end);
        } else {
            self.mark_rows(r_end, r_start);
        }

        let mut rb = r_start * self.row_stride;
        let rb_step = if step > 0 {
            self.row_stride
        } else {
            self.row_stride.wrapping_neg()
        };

        // Fast fully-left-clipped path
        if fx1 <= min_x && fx2 <= min_x {
            if ey_start == ey_end {
                self.add_left_cover_rb(rb, fy2 - fy1);
                return;
            }
            let first_by = if step > 0 {
                (ey_start + 1) << PIXEL_BITS
            } else {
                ey_start << PIXEL_BITS
            };
            self.add_left_cover_rb(rb, first_by - fy1);
            rb = rb.wrapping_add(rb_step);
            let full_d = if step > 0 {
                1 << PIXEL_BITS
            } else {
                -(1 << PIXEL_BITS)
            };
            let mut ey = ey_start + step;
            while ey != ey_end {
                self.add_left_cover_rb(rb, full_d);
                rb = rb.wrapping_add(rb_step);
                ey += step;
            }
            let last_by = if step > 0 {
                ey_end << PIXEL_BITS
            } else {
                (ey_end + 1) << PIXEL_BITS
            };
            self.add_left_cover_rb(rb, fy2 - last_by);
            return;
        }

        // Fast fully-in-X-bounds path (zero X-clip checks, non-negative local X, branchless DDA).
        if fx1 >= min_x && fx1 < max_x && fx2 >= min_x && fx2 < max_x {
            let lx1 = fx1 - min_x;
            let lx2 = fx2 - min_x;
            if ey_start == ey_end {
                let col1 = (lx1 >> PIXEL_BITS) as usize;
                let col2 = (lx2 >> PIXEL_BITS) as usize;
                if col1 == col2 {
                    let base = (col1 as i32) << PIXEL_BITS;
                    let d = fy2 - fy1;
                    let a = (lx1 - base + lx2 - base) * d;
                    self.add_delta_rb(rb, col1, (d << (PIXEL_BITS + 1)) - a, a);
                    return;
                }
                let base_y = ey_start << PIXEL_BITS;
                self.render_scanline_inbounds_rb(rb, lx1, fy1 - base_y, lx2, fy2 - base_y);
                return;
            }

            let orig_lx1 = orig_fx1 - min_x;
            let first_by = if step > 0 {
                (ey_start + 1) << PIXEL_BITS
            } else {
                ey_start << PIXEL_BITS
            };
            let max_lx_m1 = ((self.width as i32) << PIXEL_BITS) - 1;

            if ey_start + step == ey_end {
                let nx = (orig_lx1 + round_half_away_f32_i32((first_by - orig_fy1) as f32 * slope))
                    .clamp(0, max_lx_m1);
                let c0a = (lx1 >> PIXEL_BITS) as usize;
                let c0b = (nx >> PIXEL_BITS) as usize;
                if c0a == c0b {
                    let base = (c0a as i32) << PIXEL_BITS;
                    let d = first_by - fy1;
                    let a = (lx1 - base + nx - base) * d;
                    self.add_delta_rb(rb, c0a, (d << (PIXEL_BITS + 1)) - a, a);
                } else {
                    let base_y0 = ey_start << PIXEL_BITS;
                    self.render_scanline_inbounds_rb(rb, lx1, fy1 - base_y0, nx, first_by - base_y0);
                }
                rb = rb.wrapping_add(rb_step);
                let c1a = (nx >> PIXEL_BITS) as usize;
                let c1b = (lx2 >> PIXEL_BITS) as usize;
                if c1a == c1b {
                    let base = (c1a as i32) << PIXEL_BITS;
                    let d = fy2 - first_by;
                    let a = (nx - base + lx2 - base) * d;
                    self.add_delta_rb(rb, c1a, (d << (PIXEL_BITS + 1)) - a, a);
                    return;
                }
                let base_y1 = ey_end << PIXEL_BITS;
                self.render_scanline_inbounds_rb(rb, nx, first_by - base_y1, lx2, fy2 - base_y1);
                return;
            }

            let mut ey = ey_start;
            let mut cur_x = lx1;
            let mut cur_y = fy1;
            let mut boundary_y = first_by;
            let by_step = step << PIXEL_BITS;
            let full_d_shifted = if step > 0 {
                1 << (PIXEL_BITS * 2 + 1)
            } else {
                -(1 << (PIXEL_BITS * 2 + 1))
            };
            let mut is_first = true;

            while ey != ey_end {
                let nx = (orig_lx1 + round_half_away_f32_i32((boundary_y - orig_fy1) as f32 * slope))
                    .clamp(0, max_lx_m1);
                let c1 = (cur_x >> PIXEL_BITS) as usize;
                let c2 = (nx >> PIXEL_BITS) as usize;
                if c1 == c2 {
                    let base = (c1 as i32) << PIXEL_BITS;
                    let sum_x = (cur_x - base) + (nx - base);
                    if is_first {
                        let d = boundary_y - cur_y;
                        let a = sum_x * d;
                        self.add_delta_rb(rb, c1, (d << (PIXEL_BITS + 1)) - a, a);
                    } else {
                        let a = if step > 0 {
                            sum_x << PIXEL_BITS
                        } else {
                            -(sum_x << PIXEL_BITS)
                        };
                        self.add_delta_rb(rb, c1, full_d_shifted - a, a);
                    }
                } else {
                    let base_y = ey << PIXEL_BITS;
                    self.render_scanline_inbounds_rb(rb, cur_x, cur_y - base_y, nx, boundary_y - base_y);
                }
                is_first = false;
                cur_x = nx;
                cur_y = boundary_y;
                ey += step;
                boundary_y += by_step;
                rb = rb.wrapping_add(rb_step);
            }

            let c1 = (cur_x >> PIXEL_BITS) as usize;
            let c2 = (lx2 >> PIXEL_BITS) as usize;
            if c1 == c2 {
                let base = (c1 as i32) << PIXEL_BITS;
                let d = fy2 - cur_y;
                let a = (cur_x - base + lx2 - base) * d;
                self.add_delta_rb(rb, c1, (d << (PIXEL_BITS + 1)) - a, a);
                return;
            }
            let base_y = ey_end << PIXEL_BITS;
            self.render_scanline_inbounds_rb(rb, cur_x, cur_y - base_y, lx2, fy2 - base_y);
            return;
        }

        // Partially X-clipped edge path
        if ey_start == ey_end {
            let base_y = ey_start << PIXEL_BITS;
            self.render_scanline_clipped_rb(rb, fx1, fy1 - base_y, fx2, fy2 - base_y);
            return;
        }
        let first_by = if step > 0 {
            (ey_start + 1) << PIXEL_BITS
        } else {
            ey_start << PIXEL_BITS
        };
        let mut ey = ey_start;
        let mut cur_x = fx1;
        let mut cur_y = fy1;
        let mut boundary_y = first_by;
        let by_step = step << PIXEL_BITS;
        while ey != ey_end {
            let nx = orig_fx1 + round_half_away_f32_i32((boundary_y - orig_fy1) as f32 * slope);
            let base_y = ey << PIXEL_BITS;
            self.render_scanline_clipped_rb(rb, cur_x, cur_y - base_y, nx, boundary_y - base_y);
            cur_x = nx;
            cur_y = boundary_y;
            ey += step;
            boundary_y += by_step;
            rb = rb.wrapping_add(rb_step);
        }
        let base_y = ey_end << PIXEL_BITS;
        self.render_scanline_clipped_rb(rb, cur_x, cur_y - base_y, fx2, fy2 - base_y);
    }

    #[inline(never)]
    fn line_to_edge_slow(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) {
        // When both endpoints fit in 24.8 range, quantize BEFORE vertical band clipping so
        // tiled/banded renders intersect the band boundary at the exact same subpixel X as
        // unbanded full-surface renders.
        if x1 > -16_000.0
            && x1 < 16_000.0
            && x2 > -16_000.0
            && x2 < 16_000.0
            && y1 > -16_000.0
            && y1 < 16_000.0
            && y2 > -16_000.0
            && y2 < 16_000.0
        {
            const SCALE: f32 = ONE_PIXEL as f32;
            let fy1 = round_half_away_f32_i32(y1 * SCALE);
            let fy2 = round_half_away_f32_i32(y2 * SCALE);
            if fy1 == fy2 {
                return;
            }
            let band_top = self.band_y0 << PIXEL_BITS;
            let band_bot = self.band_y1 << PIXEL_BITS;
            if (fy1 <= band_top && fy2 <= band_top) || (fy1 >= band_bot && fy2 >= band_bot) {
                return;
            }
            let fx1 = round_half_away_f32_i32(x1 * SCALE);
            let fx2 = round_half_away_f32_i32(x2 * SCALE);
            let slope = (fx2 - fx1) as f32 / (fy2 - fy1) as f32;
            let (mut cx1, mut cy1) = (fx1, fy1);
            let (mut cx2, mut cy2) = (fx2, fy2);
            if cy1 < band_top {
                cx1 = fx1 + round_half_away_f32_i32((band_top - fy1) as f32 * slope);
                cy1 = band_top;
            } else if cy1 > band_bot {
                cx1 = fx1 + round_half_away_f32_i32((band_bot - fy1) as f32 * slope);
                cy1 = band_bot;
            }
            if cy2 < band_top {
                cx2 = fx1 + round_half_away_f32_i32((band_top - fy1) as f32 * slope);
                cy2 = band_top;
            } else if cy2 > band_bot {
                cx2 = fx1 + round_half_away_f32_i32((band_bot - fy1) as f32 * slope);
                cy2 = band_bot;
            }
            if cy1 != cy2 {
                self.render_line_dense_with_origin(fx1, fy1, slope, cx1, cy1, cx2, cy2);
            }
            return;
        }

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
        let lx = self.clip_x0 as f64;
        let rx = self.clip_x1 as f64;
        if ax >= rx && bx >= rx {
            return;
        }
        let emit_seg = |rast: &mut SparseDenseRasterizer<'_>, sx0: f64, sy0: f64, sx1: f64, sy1: f64| {
            let fy0 = round_f64(sy0 * ONE_PIXEL as f64) as i32;
            let fy1 = round_f64(sy1 * ONE_PIXEL as f64) as i32;
            if fy0 == fy1 {
                return;
            }
            let fx0 = round_f64(sx0.clamp(lx, rx) * ONE_PIXEL as f64) as i32;
            let fx1 = round_f64(sx1.clamp(lx, rx) * ONE_PIXEL as f64) as i32;
            rast.render_line_dense(fx0, fy0, fx1, fy1);
        };
        if (ax <= lx && bx <= lx) || (ax >= lx && ax <= rx && bx >= lx && bx <= rx) {
            emit_seg(self, ax, ay, bx, by);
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
            for bound in [lx, rx] {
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
            if w[0].0 >= rx && w[1].0 >= rx {
                continue;
            }
            emit_seg(self, w[0].0, w[0].1, w[1].0, w[1].1);
        }
    }

    #[inline]
    fn sweep_winding_unmasked(&mut self, emit_span: &mut impl FnMut(u32, u32, u32, u8)) {
        let width = self.width;
        let words = self.words_per_row;
        let row_stride = self.row_stride;
        let clip_x0 = self.clip_x0 as usize;

        for r_word in 0..4usize {
            let mut r_bits = self.row_dirty[r_word];
            if r_bits == 0 {
                continue;
            }
            let row_base_idx = r_word << 5;
            while r_bits != 0 {
                let r_bit = r_bits.trailing_zeros() as usize;
                r_bits &= r_bits - 1;
                let row = row_base_idx + r_bit;
                let y = (self.band_y0 + row as i32) as u32;
                let row_off = row * row_stride;
                let row_slice = &mut self.buf[row_off..row_off + row_stride];
                let (mask_slice, delta) = row_slice.split_at_mut(words);
                let mut acc: i32 = 0;
                let mut prev_x: usize = 0;
                for (w_idx, mask_word) in mask_slice.iter_mut().enumerate().take(words) {
                    let mut bits = *mask_word as u32;
                    if bits == 0 {
                        continue;
                    }
                    *mask_word = 0;
                    let x_base = w_idx << 5;
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let col = x_base + bit;
                        if col > prev_x && acc != 0 {
                            let cov = (acc.unsigned_abs() >> (PIXEL_BITS + 1)).min(255) as u8;
                            if cov > 0 {
                                emit_span(y, (clip_x0 + prev_x) as u32, (col - prev_x) as u32, cov);
                            }
                        }
                        let d0 = delta[col];
                        delta[col] = 0;
                        acc = acc.wrapping_add(d0);
                        let cov = (acc.unsigned_abs() >> (PIXEL_BITS + 1)).min(255) as u8;
                        if cov > 0 {
                            emit_span(y, (clip_x0 + col) as u32, 1, cov);
                        }
                        let d1 = delta[col + 1];
                        delta[col + 1] = 0;
                        acc = acc.wrapping_add(d1);
                        prev_x = col + 1;
                    }
                }
                if prev_x < width && acc != 0 {
                    let cov = (acc.unsigned_abs() >> (PIXEL_BITS + 1)).min(255) as u8;
                    if cov > 0 {
                        emit_span(y, (clip_x0 + prev_x) as u32, (width - prev_x) as u32, cov);
                    }
                }
                self.row_dirty[r_word] &= !(1u32 << r_bit);
            }
        }
    }

    #[inline]
    fn sweep_evenodd_unmasked(&mut self, emit_span: &mut impl FnMut(u32, u32, u32, u8)) {
        let width = self.width;
        let words = self.words_per_row;
        let row_stride = self.row_stride;
        let clip_x0 = self.clip_x0 as usize;

        for r_word in 0..4usize {
            let mut r_bits = self.row_dirty[r_word];
            if r_bits == 0 {
                continue;
            }
            let row_base_idx = r_word << 5;
            while r_bits != 0 {
                let r_bit = r_bits.trailing_zeros() as usize;
                r_bits &= r_bits - 1;
                let row = row_base_idx + r_bit;
                let y = (self.band_y0 + row as i32) as u32;
                let row_off = row * row_stride;
                let row_slice = &mut self.buf[row_off..row_off + row_stride];
                let (mask_slice, delta) = row_slice.split_at_mut(words);
                let mut acc: i32 = 0;
                let mut prev_x: usize = 0;
                for (w_idx, mask_word) in mask_slice.iter_mut().enumerate().take(words) {
                    let mut bits = *mask_word as u32;
                    if bits == 0 {
                        continue;
                    }
                    *mask_word = 0;
                    let x_base = w_idx << 5;
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let col = x_base + bit;
                        if col > prev_x && acc != 0 {
                            let mut c = (acc.unsigned_abs() >> (PIXEL_BITS + 1)) & 511;
                            if c >= 256 {
                                c = 511 - c;
                            }
                            let cov = c as u8;
                            if cov > 0 {
                                emit_span(y, (clip_x0 + prev_x) as u32, (col - prev_x) as u32, cov);
                            }
                        }
                        let d0 = delta[col];
                        delta[col] = 0;
                        acc = acc.wrapping_add(d0);
                        let mut c0 = (acc.unsigned_abs() >> (PIXEL_BITS + 1)) & 511;
                        if c0 >= 256 {
                            c0 = 511 - c0;
                        }
                        let cov = c0 as u8;
                        if cov > 0 {
                            emit_span(y, (clip_x0 + col) as u32, 1, cov);
                        }
                        let d1 = delta[col + 1];
                        delta[col + 1] = 0;
                        acc = acc.wrapping_add(d1);
                        prev_x = col + 1;
                    }
                }
                if prev_x < width && acc != 0 {
                    let mut c = (acc.unsigned_abs() >> (PIXEL_BITS + 1)) & 511;
                    if c >= 256 {
                        c = 511 - c;
                    }
                    let cov = c as u8;
                    if cov > 0 {
                        emit_span(y, (clip_x0 + prev_x) as u32, (width - prev_x) as u32, cov);
                    }
                }
                self.row_dirty[r_word] &= !(1u32 << r_bit);
            }
        }
    }

    #[inline(never)]
    fn sweep_general(
        &mut self,
        fill_rule: FillRule,
        clip_mask: Option<ClipMaskRef<'_>>,
        emit_span: &mut impl FnMut(u32, u32, u32, u8),
    ) {
        let width = self.width;
        let words = self.words_per_row;
        let row_stride = self.row_stride;
        let clip_x0 = self.clip_x0 as usize;

        for r_word in 0..4usize {
            let mut r_bits = self.row_dirty[r_word];
            if r_bits == 0 {
                continue;
            }
            let row_base_idx = r_word << 5;
            while r_bits != 0 {
                let r_bit = r_bits.trailing_zeros() as usize;
                r_bits &= r_bits - 1;
                let row = row_base_idx + r_bit;
                let y = (self.band_y0 + row as i32) as u32;
                let mask_row = clip_mask.and_then(|m| {
                    if m.data.is_empty() || y < m.y0 || y >= m.y0.saturating_add(m.height) {
                        None
                    } else {
                        let off = ((y - m.y0) as usize) * (m.width as usize);
                        m.data.get(off..off + m.width as usize).map(|s| (m.x0, s))
                    }
                });
                let row_off = row * row_stride;
                let row_slice = &mut self.buf[row_off..row_off + row_stride];
                let (mask_slice, delta) = row_slice.split_at_mut(words);
                let mut acc: i32 = 0;
                let mut prev_x: usize = 0;
                for (w_idx, mask_word) in mask_slice.iter_mut().enumerate().take(words) {
                    let mut bits = *mask_word as u32;
                    if bits == 0 {
                        continue;
                    }
                    *mask_word = 0;
                    let x_base = w_idx << 5;
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let col = x_base + bit;
                        if col > prev_x && acc != 0 {
                            let cov = coverage_from_area_i32(acc, fill_rule);
                            if cov > 0 {
                                emit_row_clipped_span(
                                    y,
                                    (clip_x0 + prev_x) as u32,
                                    (col - prev_x) as u32,
                                    cov,
                                    mask_row,
                                    emit_span,
                                );
                            }
                        }
                        let d0 = delta[col];
                        delta[col] = 0;
                        acc = acc.wrapping_add(d0);
                        let cov = coverage_from_area_i32(acc, fill_rule);
                        if cov > 0 {
                            let px = (clip_x0 + col) as u32;
                            if let Some((mx0, mrow)) = mask_row {
                                if px >= mx0 && ((px - mx0) as usize) < mrow.len() {
                                    let m = mrow[(px - mx0) as usize];
                                    if m == 255 {
                                        emit_span(y, px, 1, cov);
                                    } else if m != 0 {
                                        let eff = div255(cov as u32 * m as u32);
                                        if eff > 0 {
                                            emit_span(y, px, 1, eff);
                                        }
                                    }
                                }
                            } else {
                                emit_span(y, px, 1, cov);
                            }
                        }
                        let d1 = delta[col + 1];
                        delta[col + 1] = 0;
                        acc = acc.wrapping_add(d1);
                        prev_x = col + 1;
                    }
                }
                if prev_x < width && acc != 0 {
                    let cov = coverage_from_area_i32(acc, fill_rule);
                    if cov > 0 {
                        emit_row_clipped_span(
                            y,
                            (clip_x0 + prev_x) as u32,
                            (width - prev_x) as u32,
                            cov,
                            mask_row,
                            emit_span,
                        );
                    }
                }
                self.row_dirty[r_word] &= !(1u32 << r_bit);
            }
        }
    }

    #[inline]
    fn sweep(
        &mut self,
        fill_rule: FillRule,
        clip_mask: Option<ClipMaskRef<'_>>,
        emit_span: &mut impl FnMut(u32, u32, u32, u8),
    ) {
        if clip_mask.is_none() {
            match fill_rule {
                FillRule::Winding => self.sweep_winding_unmasked(emit_span),
                FillRule::EvenOdd => self.sweep_evenodd_unmasked(emit_span),
            }
        } else {
            self.sweep_general(fill_rule, clip_mask, emit_span);
        }
    }
}

impl EdgeSink for SparseDenseRasterizer<'_> {
    #[inline]
    fn line_to_edge(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) {
        if self.overflowed {
            return;
        }
        self.edge_count += 1;
        if self.edge_count > MAX_DENSE_EDGES {
            self.overflowed = true;
            return;
        }
        let top_f = self.band_y0 as f32;
        let bot_f = self.band_y1 as f32;
        if y1 >= top_f
            && y1 <= bot_f
            && y2 >= top_f
            && y2 <= bot_f
            && x1 > -16_000.0
            && x1 < 16_000.0
            && x2 > -16_000.0
            && x2 < 16_000.0
        {
            if y1 == y2 {
                return;
            }
            const SCALE: f32 = ONE_PIXEL as f32;
            let fy0 = round_half_away_f32_i32(y1 * SCALE);
            let fy1 = round_half_away_f32_i32(y2 * SCALE);
            if fy0 != fy1 {
                let fx0 = round_half_away_f32_i32(x1 * SCALE);
                let fx1 = round_half_away_f32_i32(x2 * SCALE);
                self.render_line_dense(fx0, fy0, fx1, fy1);
            }
            return;
        }
        if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
            return;
        }
        if (y1 <= top_f && y2 <= top_f) || (y1 >= bot_f && y2 >= bot_f) || y1 == y2 {
            return;
        }
        self.line_to_edge_slow(x1, y1, x2, y2);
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

/// Banded analytical scanline rasterizer operating on a borrowed `&mut [CellNode]` scratch slice
/// over an active pixel tile `[clip_x0 .. clip_x1) x [band_y0 .. band_y1)`.
pub(crate) struct BandRasterizer<'a> {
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
    fn new(clip_x0: i32, clip_x1: i32, band_y0: i32, band_y1: i32, cells: &'a mut [CellNode]) -> Self {
        Self {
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

    #[inline(always)]
    fn add_cell_in_bounds(&mut self, ex: i32, ey: i32, cover: i32, area: i32) {
        if self.overflowed || (cover == 0 && area == 0) {
            return;
        }
        let row_idx = (ey - self.band_y0) as usize;
        let mut prev = NULL_NODE;
        let mut cur = self.row_heads[row_idx];
        while cur != NULL_NODE {
            let node = &mut self.cells[cur as usize];
            if node.x() == ex {
                node.add_cover_area(cover, area);
                return;
            }
            if node.x() > ex {
                break;
            }
            prev = cur;
            cur = node.next();
        }

        if self.used >= self.cells.len() {
            self.overflowed = true;
            return;
        }
        let new_idx = self.used as u32;
        self.used += 1;
        self.cells[new_idx as usize] = CellNode::new_sparse(ex, cover, area, cur);
        if prev == NULL_NODE {
            self.row_heads[row_idx] = new_idx;
        } else {
            self.cells[prev as usize].set_next(new_idx);
        }
    }

    #[inline]
    fn add_cell(&mut self, ex: i32, ey: i32, cover: i32, area: i32) {
        if ey < self.band_y0 || ey >= self.band_y1 || ex < self.clip_x0 || ex >= self.clip_x1 {
            return;
        }
        self.add_cell_in_bounds(ex, ey, cover, area);
    }

    /// Pure 32-bit scanline rasterizer for edges with `|x1|, |x2| < 4_194_304` (16,384 px),
    /// using the exact same hardware-`f32` DDA as [`SparseDenseRasterizer`] for bit-exact parity.
    fn render_scanline_i32(&mut self, ey: i32, mut x1: i32, mut y1: i32, mut x2: i32, mut y2: i32) {
        let delta = y2 - y1;
        if delta == 0 || self.overflowed {
            return;
        }
        let min_x = self.clip_x0 << PIXEL_BITS;
        let max_x = self.clip_x1 << PIXEL_BITS;

        if x1 <= min_x && x2 <= min_x {
            self.add_cell_in_bounds(self.clip_x0, ey, delta, 0);
            return;
        }
        if x1 >= max_x && x2 >= max_x {
            return;
        }

        let y_lo = y1.min(y2);
        let y_hi = y1.max(y2);
        if x1 < min_x {
            let y_mid = (y1
                + round_half_away_f32_i32((y2 - y1) as f32 * (min_x - x1) as f32 / (x2 - x1) as f32))
            .clamp(y_lo, y_hi);
            self.add_cell_in_bounds(self.clip_x0, ey, y_mid - y1, 0);
            x1 = min_x;
            y1 = y_mid;
        } else if x2 < min_x {
            let y_mid = (y1
                + round_half_away_f32_i32((y2 - y1) as f32 * (min_x - x1) as f32 / (x2 - x1) as f32))
            .clamp(y_lo, y_hi);
            self.add_cell_in_bounds(self.clip_x0, ey, y2 - y_mid, 0);
            x2 = min_x;
            y2 = y_mid;
        }

        if x1 > max_x {
            let y_mid = (y1
                + round_half_away_f32_i32((y2 - y1) as f32 * (max_x - x1) as f32 / (x2 - x1) as f32))
            .clamp(y_lo, y_hi);
            x1 = max_x;
            y1 = y_mid;
        } else if x2 > max_x {
            let y_mid = (y1
                + round_half_away_f32_i32((y2 - y1) as f32 * (max_x - x1) as f32 / (x2 - x1) as f32))
            .clamp(y_lo, y_hi);
            x2 = max_x;
            y2 = y_mid;
        }

        if y1 == y2 || (x1 == max_x && x2 == max_x) {
            return;
        }

        let ex1 = if x1 == max_x {
            self.clip_x1 - 1
        } else {
            x1 >> PIXEL_BITS
        };
        let ex2 = if x2 == max_x {
            self.clip_x1 - 1
        } else {
            x2 >> PIXEL_BITS
        };

        if ex1 == ex2 {
            let base = ex1 << PIXEL_BITS;
            let fx1 = x1 - base;
            let fx2 = x2 - base;
            let d = y2 - y1;
            self.add_cell_in_bounds(ex1, ey, d, (fx1 + fx2) * d);
            return;
        }

        let dx = x2 - x1;
        let dy = y2 - y1;
        let step = if dx > 0 { 1 } else { -1 };
        let inv_slope = dy as f32 / dx as f32;
        let first_bx = if step > 0 {
            (ex1 + 1) << PIXEL_BITS
        } else {
            ex1 << PIXEL_BITS
        };

        if ex1 + step == ex2 {
            let next_y = (y1 + round_half_away_f32_i32((first_bx - x1) as f32 * inv_slope)).clamp(y_lo, y_hi);
            let base = ex1 << PIXEL_BITS;
            let d = next_y - y1;
            self.add_cell_in_bounds(ex1, ey, d, (x1 - base + first_bx - base) * d);
            let base2 = ex2 << PIXEL_BITS;
            let d2 = y2 - next_y;
            self.add_cell_in_bounds(ex2, ey, d2, (first_bx - base2 + x2 - base2) * d2);
            return;
        }

        let mut ex = ex1;
        let mut cur_x = x1;
        let mut cur_y = y1;
        let mut boundary_x = first_bx;
        let bx_step = step << PIXEL_BITS;
        let mut yf = y1 as f32 + (first_bx - x1) as f32 * inv_slope;
        let y_step = (bx_step as f32) * inv_slope;
        while ex != ex2 {
            let next_y = round_half_away_f32_i32(yf).clamp(y_lo, y_hi);
            let base = ex << PIXEL_BITS;
            let d = next_y - cur_y;
            self.add_cell_in_bounds(ex, ey, d, (cur_x - base + boundary_x - base) * d);
            cur_x = boundary_x;
            cur_y = next_y;
            ex += step;
            boundary_x += bx_step;
            yf += y_step;
        }
        let base = ex2 << PIXEL_BITS;
        let d = y2 - cur_y;
        self.add_cell_in_bounds(ex2, ey, d, (cur_x - base + x2 - base) * d);
    }

    /// Pure 32-bit line rasterizer for edges already vertically inside `[band_y0..band_y1]`
    /// with `|x1|, |x2| < 4_194_304`, matching [`SparseDenseRasterizer`] bit-for-bit.
    fn render_line_i32(&mut self, fx1: i32, fy1: i32, fx2: i32, fy2: i32) {
        if fy1 == fy2 || self.overflowed {
            return;
        }
        let min_x = self.clip_x0 << PIXEL_BITS;
        let max_x = self.clip_x1 << PIXEL_BITS;
        if fx1 >= max_x && fx2 >= max_x {
            return;
        }
        let step = if fy2 > fy1 { 1 } else { -1 };
        let ey_start = if step > 0 {
            fy1 >> PIXEL_BITS
        } else {
            (fy1 - 1) >> PIXEL_BITS
        };
        let ey_end = if step > 0 {
            (fy2 - 1) >> PIXEL_BITS
        } else {
            fy2 >> PIXEL_BITS
        };

        if ey_start == ey_end {
            if fx1 >= min_x && fx1 < max_x && fx2 >= min_x && fx2 < max_x {
                let ex1 = fx1 >> PIXEL_BITS;
                let ex2 = fx2 >> PIXEL_BITS;
                if ex1 == ex2 {
                    let base_x = ex1 << PIXEL_BITS;
                    let d = fy2 - fy1;
                    self.add_cell_in_bounds(ex1, ey_start, d, (fx1 - base_x + fx2 - base_x) * d);
                    return;
                }
            }
            let base_y = ey_start << PIXEL_BITS;
            self.render_scanline_i32(ey_start, fx1, fy1 - base_y, fx2, fy2 - base_y);
            return;
        }

        let slope = (fx2 - fx1) as f32 / (fy2 - fy1) as f32;
        let first_by = if step > 0 {
            (ey_start + 1) << PIXEL_BITS
        } else {
            ey_start << PIXEL_BITS
        };

        if ey_start + step == ey_end {
            let next_x = fx1 + round_half_away_f32_i32((first_by - fy1) as f32 * slope);
            let base_y0 = ey_start << PIXEL_BITS;
            self.render_scanline_i32(ey_start, fx1, fy1 - base_y0, next_x, first_by - base_y0);
            let base_y1 = ey_end << PIXEL_BITS;
            self.render_scanline_i32(ey_end, next_x, first_by - base_y1, fx2, fy2 - base_y1);
            return;
        }

        let mut ey = ey_start;
        let mut cur_x = fx1;
        let mut cur_y = fy1;
        let mut boundary_y = first_by;
        let by_step = step << PIXEL_BITS;
        let full_d = if step > 0 {
            1 << PIXEL_BITS
        } else {
            -(1 << PIXEL_BITS)
        };
        let mut is_first = true;
        while ey != ey_end {
            let next_x = fx1 + round_half_away_f32_i32((boundary_y - fy1) as f32 * slope);
            if cur_x >= min_x && cur_x < max_x && next_x >= min_x && next_x < max_x {
                let ex1 = cur_x >> PIXEL_BITS;
                let ex2 = next_x >> PIXEL_BITS;
                if ex1 == ex2 {
                    let base_x = ex1 << PIXEL_BITS;
                    let sum_x = cur_x - base_x + next_x - base_x;
                    if is_first {
                        let d = boundary_y - cur_y;
                        self.add_cell_in_bounds(ex1, ey, d, sum_x * d);
                    } else {
                        let area = if step > 0 {
                            sum_x << PIXEL_BITS
                        } else {
                            -(sum_x << PIXEL_BITS)
                        };
                        self.add_cell_in_bounds(ex1, ey, full_d, area);
                    }
                } else {
                    let base_y = ey << PIXEL_BITS;
                    self.render_scanline_i32(ey, cur_x, cur_y - base_y, next_x, boundary_y - base_y);
                }
            } else {
                let base_y = ey << PIXEL_BITS;
                self.render_scanline_i32(ey, cur_x, cur_y - base_y, next_x, boundary_y - base_y);
            }
            is_first = false;
            cur_x = next_x;
            cur_y = boundary_y;
            ey += step;
            boundary_y += by_step;
        }

        let base_y = ey_end << PIXEL_BITS;
        self.render_scanline_i32(ey_end, cur_x, cur_y - base_y, fx2, fy2 - base_y);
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

        // Exact integer DDA stepping when `|x1|, |x2| < 4_194_304` (avoids per-pixel division).
        if x1.abs() < 4_194_304 && x2.abs() < 4_194_304 {
            let adx = (dx as i32).unsigned_abs();
            let dy32 = y2 - y1;
            let ady = dy32.unsigned_abs();
            let first_bx = if step > 0 {
                (ex + 1) << PIXEL_BITS
            } else {
                ex << PIXEL_BITS
            };
            let d0_abs = (first_bx - x1 as i32).unsigned_abs();
            let init_num = ady * d0_abs;
            let mut q = (init_num / adx) as i32;
            let mut r = init_num % adx;
            let step_num = ady << PIXEL_BITS;
            let q_step = (step_num / adx) as i32;
            let r_step = step_num % adx;
            let mut boundary_x = first_bx;
            let bx_step = step << PIXEL_BITS;
            let mut cur_x32 = cur_x as i32;
            while ex != ex2 {
                let next_y = if dy32 >= 0 { y1 + q } else { y1 - q };
                let base = ex << PIXEL_BITS;
                let fx1 = cur_x32 - base;
                let fx2 = boundary_x - base;
                let d = next_y - cur_y;
                self.add_cell(ex, ey, d, (fx1 + fx2) * d);
                cur_x32 = boundary_x;
                cur_y = next_y;
                ex += step;
                boundary_x += bx_step;
                q += q_step;
                r += r_step;
                if r >= adx {
                    r -= adx;
                    q += 1;
                }
            }
            cur_x = cur_x32 as i64;
        } else {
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
            self.render_scanline(ey_start, cx1, (cy1 - base_y) as i32, cx2, (cy2 - base_y) as i32);
            return;
        }

        let mut ey = ey_start;
        let mut cur_x = cx1;
        let mut cur_y = cy1;

        // Exact integer DDA stepping when `|dx| * |dy| < u32::MAX` (avoids per-scanline division).
        if fx1.abs() <= 1_000_000 && fy1.abs() <= 1_000_000 && dx.abs() <= 65_535 && dy.abs() <= 32_767 {
            let dx32 = dx as i32;
            let adx = dx32.unsigned_abs();
            let ady = (dy as i32).unsigned_abs();
            let fx1_32 = fx1 as i32;
            let fy1_32 = fy1 as i32;
            let first_by = if step > 0 {
                (ey + 1) << PIXEL_BITS
            } else {
                ey << PIXEL_BITS
            };
            let d0_abs = (first_by - fy1_32).unsigned_abs();
            let init_num = adx * d0_abs;
            let mut q = (init_num / ady) as i32;
            let mut r = init_num % ady;
            let step_num = adx << PIXEL_BITS;
            let q_step = (step_num / ady) as i32;
            let r_step = step_num % ady;
            let mut boundary_y = first_by;
            let by_step = step << PIXEL_BITS;
            let mut cur_y32 = cur_y as i32;
            while ey != ey_end {
                let next_x = (if dx32 >= 0 { fx1_32 + q } else { fx1_32 - q }) as i64;
                let base_y = ey << PIXEL_BITS;
                self.render_scanline(ey, cur_x, cur_y32 - base_y, next_x, boundary_y - base_y);
                cur_x = next_x;
                cur_y32 = boundary_y;
                ey += step;
                boundary_y += by_step;
                q += q_step;
                r += r_step;
                if r >= ady {
                    r -= ady;
                    q += 1;
                }
            }
            cur_y = cur_y32 as i64;
        } else {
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
        }

        let base_y = (ey_end as i64) << PIXEL_BITS;
        self.render_scanline(ey_end, cur_x, (cur_y - base_y) as i32, cx2, (cy2 - base_y) as i32);
    }

    fn sweep(
        &self,
        fill_rule: FillRule,
        clip_mask: Option<ClipMaskRef<'_>>,
        emit_span: &mut impl FnMut(u32, u32, u32, u8),
    ) {
        let band_h = (self.band_y1 - self.band_y0) as usize;
        if clip_mask.is_none() && matches!(fill_rule, FillRule::Winding) {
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
                    let cx = cell.x();

                    if cx > prev_x && cover_acc != 0 {
                        let cov = cover_acc.unsigned_abs().min(255) as u8;
                        if cov > 0 {
                            emit_span(y, prev_x as u32, (cx - prev_x) as u32, cov);
                        }
                    }

                    cover_acc += cell.cover() as i64;
                    let cov = if (cover_acc.wrapping_add(1 << 21) as u64) < (1 << 22) {
                        let area = ((cover_acc as i32) << (PIXEL_BITS + 1)).wrapping_sub(cell.area());
                        (area.unsigned_abs() >> (PIXEL_BITS + 1)).min(255) as u8
                    } else {
                        let area = (cover_acc << (PIXEL_BITS + 1)) - cell.area() as i64;
                        (area.unsigned_abs() >> (PIXEL_BITS + 1)).min(255) as u8
                    };
                    if cov > 0 {
                        emit_span(y, cx as u32, 1, cov);
                    }

                    prev_x = cx + 1;
                    cur = cell.next();
                }

                if prev_x < self.clip_x1 && cover_acc != 0 {
                    let cov = cover_acc.unsigned_abs().min(255) as u8;
                    if cov > 0 {
                        emit_span(y, prev_x as u32, (self.clip_x1 - prev_x) as u32, cov);
                    }
                }
            }
            return;
        }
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
                let cx = cell.x();

                if cx > prev_x && cover_acc != 0 {
                    let cov = coverage_from_cover(cover_acc, fill_rule);
                    if cov > 0 {
                        emit_clipped_span(y, prev_x as u32, (cx - prev_x) as u32, cov, clip_mask, emit_span);
                    }
                }

                cover_acc += cell.cover() as i64;
                let cov = if (cover_acc.wrapping_add(1 << 21) as u64) < (1 << 22) {
                    let area = ((cover_acc as i32) << (PIXEL_BITS + 1)).wrapping_sub(cell.area());
                    coverage_from_area_i32(area, fill_rule)
                } else {
                    let area = (cover_acc << (PIXEL_BITS + 1)) - cell.area() as i64;
                    coverage_from_area(area, fill_rule)
                };
                if cov > 0 {
                    emit_clipped_span(y, cx as u32, 1, cov, clip_mask, emit_span);
                }

                prev_x = cx + 1;
                cur = cell.next();
            }

            if prev_x < self.clip_x1 && cover_acc != 0 {
                let cov = coverage_from_cover(cover_acc, fill_rule);
                if cov > 0 {
                    emit_clipped_span(
                        y,
                        prev_x as u32,
                        (self.clip_x1 - prev_x) as u32,
                        cov,
                        clip_mask,
                        emit_span,
                    );
                }
            }
        }
    }
}

#[inline(always)]
fn round_half_away_f32_i32(v: f32) -> i32 {
    if v >= 0.0 {
        (v + 0.5) as i32
    } else {
        (v - 0.5) as i32
    }
}

impl BandRasterizer<'_> {
    #[inline(never)]
    fn line_to_edge_slow(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) {
        if x1 > -16_000.0
            && x1 < 16_000.0
            && x2 > -16_000.0
            && x2 < 16_000.0
            && y1 > -16_000.0
            && y1 < 16_000.0
            && y2 > -16_000.0
            && y2 < 16_000.0
        {
            const SCALE: f32 = ONE_PIXEL as f32;
            let fy1 = round_half_away_f32_i32(y1 * SCALE);
            let fy2 = round_half_away_f32_i32(y2 * SCALE);
            if fy1 == fy2 {
                return;
            }
            let band_top = self.band_y0 << PIXEL_BITS;
            let band_bot = self.band_y1 << PIXEL_BITS;
            if (fy1 <= band_top && fy2 <= band_top) || (fy1 >= band_bot && fy2 >= band_bot) {
                return;
            }
            let fx1 = round_half_away_f32_i32(x1 * SCALE);
            let fx2 = round_half_away_f32_i32(x2 * SCALE);
            let slope = (fx2 - fx1) as f32 / (fy2 - fy1) as f32;
            let (mut cx1, mut cy1) = (fx1, fy1);
            let (mut cx2, mut cy2) = (fx2, fy2);
            if cy1 < band_top {
                cx1 = fx1 + round_half_away_f32_i32((band_top - fy1) as f32 * slope);
                cy1 = band_top;
            } else if cy1 > band_bot {
                cx1 = fx1 + round_half_away_f32_i32((band_bot - fy1) as f32 * slope);
                cy1 = band_bot;
            }
            if cy2 < band_top {
                cx2 = fx1 + round_half_away_f32_i32((band_top - fy1) as f32 * slope);
                cy2 = band_top;
            } else if cy2 > band_bot {
                cx2 = fx1 + round_half_away_f32_i32((band_bot - fy1) as f32 * slope);
                cy2 = band_bot;
            }
            if cy1 != cy2 {
                let dx = cx2.wrapping_sub(cx1);
                let dy = cy2.wrapping_sub(cy1);
                if dx.abs() <= 65_535 && dy.abs() <= 32_767 {
                    self.render_line_i32(cx1, cy1, cx2, cy2);
                } else {
                    self.render_line(cx1 as i64, cy1 as i64, cx2 as i64, cy2 as i64);
                }
            }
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
            if fx0.abs() < 4_194_304
                && fx1.abs() < 4_194_304
                && (fx1 - fx0).abs() <= 65_535
                && (fy1 - fy0).abs() <= 32_767
            {
                raster.render_line_i32(fx0 as i32, fy0 as i32, fx1 as i32, fy1 as i32);
            } else {
                raster.render_line(fx0, fy0, fx1, fy1);
            }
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
}

impl EdgeSink for BandRasterizer<'_> {
    #[inline]
    fn line_to_edge(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) {
        if self.overflowed {
            return;
        }
        let top_f = self.band_y0 as f32;
        let bot_f = self.band_y1 as f32;
        // Fast hardware-f32 -> pure-32-bit path for edges already inside the current band.
        // Note: any NaN or Inf fails the range comparisons automatically.
        if y1 >= top_f
            && y1 <= bot_f
            && y2 >= top_f
            && y2 <= bot_f
            && x1 > -16_000.0
            && x1 < 16_000.0
            && x2 > -16_000.0
            && x2 < 16_000.0
        {
            if y1 == y2 {
                return;
            }
            const SCALE: f32 = ONE_PIXEL as f32;
            let fy0 = round_half_away_f32_i32(y1 * SCALE);
            let fy1 = round_half_away_f32_i32(y2 * SCALE);
            if fy0 != fy1 {
                let fx0 = round_half_away_f32_i32(x1 * SCALE);
                let fx1 = round_half_away_f32_i32(x2 * SCALE);
                let dx = fx1.wrapping_sub(fx0);
                let dy = fy1.wrapping_sub(fy0);
                if dx.abs() <= 65_535 && dy.abs() <= 32_767 {
                    self.render_line_i32(fx0, fy0, fx1, fy1);
                } else {
                    self.render_line(fx0 as i64, fy0 as i64, fx1 as i64, fy1 as i64);
                }
            }
            return;
        }
        if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
            return;
        }
        if (y1 <= top_f && y2 <= top_f) || (y1 >= bot_f && y2 >= bot_f) || y1 == y2 {
            return;
        }
        self.line_to_edge_slow(x1, y1, x2, y2);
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
fn coverage_from_cover(cover: i64, fill_rule: FillRule) -> u8 {
    let mut cov = cover.unsigned_abs();
    match fill_rule {
        FillRule::Winding => {
            if cov >= 256 {
                255
            } else {
                cov as u8
            }
        },
        FillRule::EvenOdd => {
            cov &= 511;
            if cov >= 256 {
                cov = 511 - cov;
            }
            cov as u8
        },
    }
}

#[inline(always)]
fn coverage_from_area_i32(area: i32, fill_rule: FillRule) -> u8 {
    let mut cov = area.unsigned_abs() >> (PIXEL_BITS + 1);
    match fill_rule {
        FillRule::Winding => {
            if cov >= 256 {
                255
            } else {
                cov as u8
            }
        },
        FillRule::EvenOdd => {
            cov &= 511;
            if cov >= 256 {
                cov = 511 - cov;
            }
            cov as u8
        },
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
        },
        FillRule::EvenOdd => {
            cov &= 511;
            if cov >= 256 {
                cov = 511 - cov;
            }
            cov as u8
        },
    }
}

#[inline]
fn emit_clipped_span(
    y: u32,
    x: u32,
    len: u32,
    cov: u8,
    clip_mask: Option<ClipMaskRef<'_>>,
    emit_span: &mut impl FnMut(u32, u32, u32, u8),
) {
    let Some(mask) = clip_mask else {
        emit_span(y, x, len, cov);
        return;
    };
    if mask.data.is_empty() {
        emit_span(y, x, len, cov);
        return;
    }
    if y < mask.y0 || y >= mask.y0.saturating_add(mask.height) {
        return;
    }
    if len == 1 {
        if x >= mask.x0 && x < mask.x0.saturating_add(mask.width) {
            let idx = ((y - mask.y0) as usize) * (mask.width as usize) + (x - mask.x0) as usize;
            let m = *mask.data.get(idx).unwrap_or(&0);
            if m == 255 {
                emit_span(y, x, 1, cov);
            } else if m != 0 {
                let eff = div255(cov as u32 * m as u32);
                if eff > 0 {
                    emit_span(y, x, 1, eff);
                }
            }
        }
        return;
    }
    let sx = x.max(mask.x0);
    let ex = x.saturating_add(len).min(mask.x0.saturating_add(mask.width));
    if sx >= ex {
        return;
    }
    let row_off = ((y - mask.y0) as usize) * (mask.width as usize);
    let rel_start = (sx - mask.x0) as usize;
    let span_len = (ex - sx) as usize;
    let Some(mask_row) = mask.data.get(row_off + rel_start..row_off + rel_start + span_len) else {
        return;
    };
    let mut i = 0usize;
    let n = mask_row.len();
    while i < n {
        let m = mask_row[i];
        if m == 0 {
            i += 1;
            while i + 4 <= n
                && u32::from_ne_bytes([mask_row[i], mask_row[i + 1], mask_row[i + 2], mask_row[i + 3]]) == 0
            {
                i += 4;
            }
            while i < n && mask_row[i] == 0 {
                i += 1;
            }
            continue;
        }
        if m == 255 {
            let start = i;
            i += 1;
            while i + 4 <= n
                && u32::from_ne_bytes([mask_row[i], mask_row[i + 1], mask_row[i + 2], mask_row[i + 3]])
                    == u32::MAX
            {
                i += 4;
            }
            while i < n && mask_row[i] == 255 {
                i += 1;
            }
            emit_span(y, sx + start as u32, (i - start) as u32, cov);
            continue;
        }
        let start = i;
        let run_cov = div255(cov as u32 * m as u32);
        i += 1;
        while i < n && mask_row[i] == m {
            i += 1;
        }
        if run_cov > 0 {
            emit_span(y, sx + start as u32, (i - start) as u32, run_cov);
        }
    }
}

#[inline]
fn emit_row_clipped_span(
    y: u32,
    x: u32,
    len: u32,
    cov: u8,
    mask_row: Option<(u32, &[u8])>,
    emit_span: &mut impl FnMut(u32, u32, u32, u8),
) {
    let Some((mx0, mrow)) = mask_row else {
        emit_span(y, x, len, cov);
        return;
    };
    let sx = x.max(mx0);
    let ex = x.saturating_add(len).min(mx0.saturating_add(mrow.len() as u32));
    if sx >= ex {
        return;
    }
    let rel_start = (sx - mx0) as usize;
    let span_len = (ex - sx) as usize;
    let slice = &mrow[rel_start..rel_start + span_len];
    let mut i = 0usize;
    let n = slice.len();
    while i < n {
        let m = slice[i];
        if m == 0 {
            i += 1;
            while i + 4 <= n && u32::from_ne_bytes([slice[i], slice[i + 1], slice[i + 2], slice[i + 3]]) == 0
            {
                i += 4;
            }
            while i < n && slice[i] == 0 {
                i += 1;
            }
            continue;
        }
        if m == 255 {
            let start = i;
            i += 1;
            while i + 4 <= n
                && u32::from_ne_bytes([slice[i], slice[i + 1], slice[i + 2], slice[i + 3]]) == u32::MAX
            {
                i += 4;
            }
            while i < n && slice[i] == 255 {
                i += 1;
            }
            emit_span(y, sx + start as u32, (i - start) as u32, cov);
            continue;
        }
        let start = i;
        let run_cov = div255(cov as u32 * m as u32);
        i += 1;
        while i < n && slice[i] == m {
            i += 1;
        }
        if run_cov > 0 {
            emit_span(y, sx + start as u32, (i - start) as u32, run_cov);
        }
    }
}

/// Rasterizes edges emitted by `feeder` across `bounds` (or `[0..width) x [0..height)`),
/// automatically using the O(1) 1-bit-per-crossing dense prefix-sum rasterizer when the clipped
/// band fits in `cells` (zero linked lists, zero sorting, on-the-fly zeroing) and falling back to
/// bisected linked-list scanline rasterization for tiny buffers or very wide surfaces.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rasterize_banded(
    width: u32,
    height: u32,
    bounds: Option<(i32, i32, i32, i32)>,
    fill_rule: FillRule,
    cells: &mut [CellNode],
    clip_mask: Option<ClipMaskRef<'_>>,
    mut feeder: impl EdgeFeeder,
    mut emit_span: impl FnMut(u32, u32, u32, u8),
) {
    if width == 0 || height == 0 || cells.is_empty() {
        return;
    }
    let w = width.min(MAX_SURFACE_DIM) as i32;
    let h = height.min(MAX_SURFACE_DIM) as i32;
    let (mut x_start, mut y_start, mut x_end, mut y_end) = match bounds {
        Some((bx0, by0, bx1, by1)) => (bx0.clamp(0, w), by0.clamp(0, h), bx1.clamp(0, w), by1.clamp(0, h)),
        None => (0, 0, w, h),
    };
    if let Some(m) = clip_mask {
        x_start = x_start.max(m.x0 as i32);
        x_end = x_end.min(m.x0.saturating_add(m.width) as i32);
        y_start = y_start.max(m.y0 as i32);
        y_end = y_end.min(m.y0.saturating_add(m.height) as i32);
    }
    if x_start >= x_end || y_start >= y_end {
        return;
    }

    let mut fallback_y0 = y_start;
    let tile_w = (x_end - x_start) as usize;
    let tile_h = (y_end - y_start) as usize;
    if tile_w <= MAX_DENSE_WIDTH {
        let words_per_row = (tile_w + 31) >> 5;
        let row_stride = words_per_row + tile_w + 1;
        let total_slots = cells.len().saturating_mul(4);
        let max_band_h = (total_slots / row_stride).min(MAX_BAND_HEIGHT);
        // Use the dense 1-bit prefix-sum path whenever the whole shape fits in <= 2 bands
        // (avoids repeated curve flattening when a tiny caller buffer forces many narrow bands).
        if max_band_h > 0 && (max_band_h >= tile_h || max_band_h.saturating_mul(2) >= tile_h) {
            let mut dense_overflowed = false;
            {
                let buf = cells_as_i32_mut(cells);
                let mut y0 = y_start;
                while y0 < y_end {
                    let y1 = (y0 + max_band_h as i32).min(y_end);
                    let mut dense = SparseDenseRasterizer::new(x_start, x_end, y0, y1, buf);
                    feeder.feed(&mut dense);
                    if dense.overflowed {
                        drop(dense);
                        fallback_y0 = y0;
                        dense_overflowed = true;
                        break;
                    }
                    dense.sweep(fill_rule, clip_mask, &mut emit_span);
                    y0 = y1;
                }
            }
            if !dense_overflowed {
                return;
            }
        }
    }

    // Fallback: unbounded linked-list BandRasterizer with vertical/horizontal bisection.
    rasterize_sparse_fallback(
        x_start,
        fallback_y0,
        x_end,
        y_end,
        fill_rule,
        cells,
        clip_mask,
        feeder,
        emit_span,
    );
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn rasterize_sparse_fallback(
    x_start: i32,
    y_start: i32,
    x_end: i32,
    y_end: i32,
    fill_rule: FillRule,
    cells: &mut [CellNode],
    clip_mask: Option<ClipMaskRef<'_>>,
    mut feeder: impl EdgeFeeder,
    mut emit_span: impl FnMut(u32, u32, u32, u8),
) {
    struct CellZeroGuard<'a> {
        cells: &'a mut [CellNode],
        dirty_len: usize,
    }
    impl Drop for CellZeroGuard<'_> {
        fn drop(&mut self) {
            if self.dirty_len > 0 {
                self.cells[..self.dirty_len].fill(CellNode::default());
            }
        }
    }

    let mut guard = CellZeroGuard { cells, dirty_len: 0 };
    let mut stack: [(i32, i32, i32, i32); 32] = [(0, 0, 0, 0); 32];
    let mut y0 = y_start;

    while y0 < y_end {
        let y1 = (y0 + MAX_BAND_HEIGHT as i32).min(y_end);
        stack[0] = (y0, y1, x_start, x_end);
        let mut sp = 1usize;

        while sp > 0 {
            sp -= 1;
            let (by0, by1, bx0, bx1) = stack[sp];
            let mut rast = BandRasterizer::new(bx0, bx1, by0, by1, guard.cells);
            feeder.feed(&mut rast);
            let used = rast.used;
            if used > guard.dirty_len {
                guard.dirty_len = used;
            }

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
