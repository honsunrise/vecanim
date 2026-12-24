//! Landscape 1280x720 RGB565 software canvas mapped onto the physical 720x1280 Tab5 DPI panel.

use crate::font::{GLYPH_H, GLYPH_W, glyph, text_width};

pub const PHYS_W: usize = 720;
pub const PHYS_H: usize = 1280;
pub const LOG_W: i32 = 1280;
pub const LOG_H: i32 = 720;

#[inline]
pub const fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    (((r as u16) & 0xF8) << 8) | (((g as u16) & 0xFC) << 3) | ((b as u16) >> 3)
}

#[inline]
pub fn blend_rgb565(bg: u16, fg: u16, alpha: u8) -> u16 {
    if alpha == 0 {
        return bg;
    }
    if alpha == 255 {
        return fg;
    }
    let a = alpha as u32;
    let inv = 255 - a;
    let br = ((bg >> 11) & 0x1F) as u32;
    let bg_ = ((bg >> 5) & 0x3F) as u32;
    let bb = (bg & 0x1F) as u32;
    let fr = ((fg >> 11) & 0x1F) as u32;
    let fg_ = ((fg >> 5) & 0x3F) as u32;
    let fb = (fg & 0x1F) as u32;
    let r = (fr * a + br * inv + 127) / 255;
    let g = (fg_ * a + bg_ * inv + 127) / 255;
    let b = (fb * a + bb * inv + 127) / 255;
    ((r as u16) << 11) | ((g as u16) << 5) | (b as u16)
}

/// View over a physical 720x1280 RGB565 framebuffer exposed as logical 1280x720 landscape.
///
/// Mapping (270 deg clockwise / 90 deg CCW so Tab5 landscape is upright):
///   phys_x = ly
///   phys_y = 1279 - lx
pub struct LandscapeCanvas<'a> {
    fb: &'a mut [u16],
}

impl<'a> LandscapeCanvas<'a> {
    pub fn from_bytes(bytes: &'a mut [u8]) -> Self {
        assert!(bytes.len() >= PHYS_W * PHYS_H * 2);
        assert!(
            (bytes.as_ptr() as usize).is_multiple_of(core::mem::align_of::<u16>()),
            "framebuffer bytes must be 2-byte aligned for RGB565"
        );
        let ptr = bytes.as_mut_ptr() as *mut u16;
        let fb = unsafe { core::slice::from_raw_parts_mut(ptr, PHYS_W * PHYS_H) };
        Self { fb }
    }

    #[inline]
    pub fn fb_mut_ptr(&mut self) -> *mut u16 {
        self.fb.as_mut_ptr()
    }

    #[inline]
    pub fn set_pixel(&mut self, lx: i32, ly: i32, color: u16) {
        if lx < 0 || ly < 0 || lx >= LOG_W || ly >= LOG_H {
            return;
        }
        let px = ly as usize;
        let py = (PHYS_H as i32 - 1 - lx) as usize;
        self.fb[py * PHYS_W + px] = color;
    }

    pub fn clear(&mut self, color: u16) {
        self.fb.fill(color);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u16) {
        let x0 = x.clamp(0, LOG_W);
        let y0 = y.clamp(0, LOG_H);
        let x1 = (x + w).clamp(0, LOG_W);
        let y1 = (y + h).clamp(0, LOG_H);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // In rotated coordinates, constant lx = constant physical row py = 1279 - lx,
        // and ly in [y0..y1) maps to contiguous px in [y0..y1).
        let px_start = y0 as usize;
        let px_end = y1 as usize;
        for lx in x0..x1 {
            let row_off = ((PHYS_H as i32 - 1 - lx) as usize) * PHYS_W;
            self.fb[row_off + px_start..row_off + px_end].fill(color);
        }
    }

    pub fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, thickness: i32, color: u16) {
        if w <= 0 || h <= 0 || thickness <= 0 {
            return;
        }
        self.fill_rect(x, y, w, thickness, color);
        self.fill_rect(x, y + h - thickness, w, thickness, color);
        self.fill_rect(x, y, thickness, h, color);
        self.fill_rect(x + w - thickness, y, thickness, h, color);
    }

    pub fn hline(&mut self, x: i32, y: i32, len: i32, color: u16) {
        self.fill_rect(x, y, len, 1, color);
    }

    pub fn vline(&mut self, x: i32, y: i32, len: i32, color: u16) {
        self.fill_rect(x, y, 1, len, color);
    }

    /// Rim / Braun industrial precision corner ticks outside or flush on a frame.
    pub fn corner_ticks(&mut self, x: i32, y: i32, w: i32, h: i32, arm: i32, color: u16) {
        // Top-left
        self.fill_rect(x, y, arm, 2, color);
        self.fill_rect(x, y, 2, arm, color);
        // Top-right
        self.fill_rect(x + w - arm, y, arm, 2, color);
        self.fill_rect(x + w - 2, y, 2, arm, color);
        // Bottom-left
        self.fill_rect(x, y + h - 2, arm, 2, color);
        self.fill_rect(x, y + h - arm, 2, arm, color);
        // Bottom-right
        self.fill_rect(x + w - arm, y + h - 2, arm, 2, color);
        self.fill_rect(x + w - 2, y + h - arm, 2, arm, color);
    }

    /// Blits a logical row-major RGB565 tile (w x h) into the rotated PSRAM framebuffer.
    pub fn blit_rgb565_tile(&mut self, dst_x: i32, dst_y: i32, w: usize, h: usize, src: &[u16]) {
        debug_assert!(src.len() >= w * h);
        let x0 = dst_x.max(0);
        let y0 = dst_y.max(0);
        let x1 = (dst_x + w as i32).min(LOG_W);
        let y1 = (dst_y + h as i32).min(LOG_H);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let y_start = y0 as usize;
        let y_end = y1 as usize;
        let sy0 = (y0 - dst_y) as usize;
        let aligned_u32 = y_start.is_multiple_of(2)
            && y_end.is_multiple_of(2)
            && (self.fb.as_ptr() as usize).is_multiple_of(core::mem::align_of::<u32>());
        for lx in x0..x1 {
            let sx = (lx - dst_x) as usize;
            let row_off = ((PHYS_H as i32 - 1 - lx) as usize) * PHYS_W;
            let dst_row = &mut self.fb[row_off + y_start..row_off + y_end];
            let mut src_idx = sy0 * w + sx;
            if aligned_u32
                && (dst_row.as_ptr() as usize).is_multiple_of(core::mem::align_of::<u32>())
            {
                let dst32 = unsafe {
                    core::slice::from_raw_parts_mut(
                        dst_row.as_mut_ptr() as *mut u32,
                        dst_row.len() / 2,
                    )
                };
                let stride2 = w * 2;
                for d in dst32 {
                    let p0 = src[src_idx] as u32;
                    let p1 = src[src_idx + w] as u32;
                    *d = p0 | (p1 << 16);
                    src_idx += stride2;
                }
            } else {
                for dst in dst_row {
                    *dst = src[src_idx];
                    src_idx += w;
                }
            }
        }
    }

    /// Fast integer-upscaled blit (`scale >= 1`) of a logical row-major RGB565 tile `(src_w x src_h)`
    /// into the rotated PSRAM framebuffer using contiguous physical-row copies.
    pub fn blit_rgb565_tile_scaled(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src_w: usize,
        src_h: usize,
        scale: usize,
        src: &[u16],
    ) {
        if scale <= 1 {
            self.blit_rgb565_tile(dst_x, dst_y, src_w, src_h, src);
            return;
        }
        debug_assert!(src.len() >= src_w * src_h);
        let dst_w = src_w * scale;
        let dst_h = src_h * scale;
        debug_assert!(dst_h <= LOG_H as usize);
        let y0 = dst_y.max(0);
        let y1 = (dst_y + dst_h as i32).min(LOG_H);
        if y0 >= y1 || dst_x + dst_w as i32 <= 0 || dst_x >= LOG_W {
            return;
        }
        let y_start = y0 as usize;
        let y_end = y1 as usize;
        let col_start = (y0 - dst_y) as usize;
        let col_end = (y1 - dst_y) as usize;

        let mut col_buf = [0u16; LOG_H as usize];
        for sx in 0..src_w {
            let base_lx = dst_x + (sx * scale) as i32;
            if base_lx + (scale as i32) <= 0 || base_lx >= LOG_W {
                continue;
            }
            let mut src_idx = sx;
            match scale {
                2 => {
                    for sy in 0..src_h {
                        let px = src[src_idx];
                        src_idx += src_w;
                        let di = sy * 2;
                        col_buf[di] = px;
                        col_buf[di + 1] = px;
                    }
                }
                3 => {
                    for sy in 0..src_h {
                        let px = src[src_idx];
                        src_idx += src_w;
                        let di = sy * 3;
                        col_buf[di] = px;
                        col_buf[di + 1] = px;
                        col_buf[di + 2] = px;
                    }
                }
                4 => {
                    for sy in 0..src_h {
                        let px = src[src_idx];
                        src_idx += src_w;
                        let di = sy * 4;
                        col_buf[di] = px;
                        col_buf[di + 1] = px;
                        col_buf[di + 2] = px;
                        col_buf[di + 3] = px;
                    }
                }
                _ => {
                    for sy in 0..src_h {
                        let px = src[src_idx];
                        src_idx += src_w;
                        let di = sy * scale;
                        col_buf[di..di + scale].fill(px);
                    }
                }
            }
            let slice = &col_buf[col_start..col_end];
            for k in 0..scale {
                let lx = base_lx + k as i32;
                if lx >= 0 && lx < LOG_W {
                    let row_off = ((PHYS_H as i32 - 1 - lx) as usize) * PHYS_W;
                    self.fb[row_off + y_start..row_off + y_end].copy_from_slice(slice);
                }
            }
        }
    }

    pub fn draw_text(&mut self, x: i32, y: i32, scale: i32, color: u16, text: &str) {
        let mut cx = x;
        for b in text.bytes() {
            let rows = glyph(b);
            for (ry, &bits) in rows.iter().enumerate() {
                if bits == 0 {
                    continue;
                }
                for rx in 0..GLYPH_W {
                    if (bits & (1 << (GLYPH_W - 1 - rx))) != 0 {
                        self.fill_rect(
                            cx + rx * scale,
                            y + (ry as i32) * scale,
                            scale,
                            scale,
                            color,
                        );
                    }
                }
            }
            cx += (GLYPH_W + 1) * scale;
        }
    }

    pub fn draw_text_centered(&mut self, x: i32, y: i32, w: i32, h: i32, scale: i32, color: u16, text: &str) {
        let tw = text_width(text, scale);
        let th = GLYPH_H * scale;
        let tx = x + (w - tw) / 2;
        let ty = y + (h - th) / 2;
        self.draw_text(tx, ty, scale, color, text);
    }

    pub fn draw_text_right(&mut self, right_x: i32, y: i32, scale: i32, color: u16, text: &str) {
        let tw = text_width(text, scale);
        self.draw_text(right_x - tw, y, scale, color, text);
    }
}

/// Converts raw physical touch coordinates (portrait 720x1280) to logical 1280x720 landscape.
#[inline]
pub fn map_touch_to_landscape(phys_x: u16, phys_y: u16) -> (i32, i32) {
    let lx = ((PHYS_H as i32 - 1) - (phys_y as i32)).clamp(0, LOG_W - 1);
    let ly = (phys_x as i32).clamp(0, LOG_H - 1);
    (lx, ly)
}
