//! Pixel surface abstractions and built-in zero-allocation framebuffers (`Rgba8888`, `Rgb565`, `Alpha8`, streaming spans).

#[cfg(feature = "alloc")]
use alloc::{vec, vec::Vec};

use vecanim_ir::IrBlendMode;

/// Fast exact division by 255 for `0..=65025` (`(v + 128 + ((v + 128) >> 8)) >> 8`).
#[inline(always)]
pub(crate) fn div255(v: u32) -> u8 {
    let t = v + 128;
    ((t + (t >> 8)) >> 8) as u8
}

/// Premultiplies a straight RGBA8 pixel scaled by coverage `cov` (`0..=255`).
///
/// Returns `[pr, pg, pb, pa]` where each channel is `<= pa`.
#[inline(always)]
pub(crate) fn premul_with_cov(rgba: [u8; 4], cov: u8) -> [u8; 4] {
    let a = div255(rgba[3] as u32 * cov as u32);
    if a == 0 {
        return [0, 0, 0, 0];
    }
    if a == 255 {
        return [rgba[0], rgba[1], rgba[2], 255];
    }
    let au = a as u32;
    [
        div255(rgba[0] as u32 * au),
        div255(rgba[1] as u32 * au),
        div255(rgba[2] as u32 * au),
        a,
    ]
}

/// Porter-Duff `source-over` of premultiplied `src` onto premultiplied `dst`.
#[inline(always)]
pub(crate) fn blend_premul_over(dst: &mut [u8; 4], src: [u8; 4]) {
    let sa = src[3];
    if sa == 0 {
        return;
    }
    if sa == 255 {
        *dst = src;
        return;
    }
    let inv_a = 255u32 - sa as u32;
    dst[0] = src[0].saturating_add(div255(dst[0] as u32 * inv_a));
    dst[1] = src[1].saturating_add(div255(dst[1] as u32 * inv_a));
    dst[2] = src[2].saturating_add(div255(dst[2] as u32 * inv_a));
    dst[3] = sa.saturating_add(div255(dst[3] as u32 * inv_a));
}

/// Packs 8-bit RGB into RGB565 (`RRRRR_GGGGGG_BBBBB`).
#[inline(always)]
pub const fn rgb888_to_rgb565(r: u8, g: u8, b: u8) -> u16 {
    (((r as u16) & 0xF8) << 8) | (((g as u16) & 0xFC) << 3) | ((b as u16) >> 3)
}

/// Expands RGB565 back to 8-bit RGB with bit replication for accurate blending.
#[inline(always)]
pub const fn rgb565_to_rgb888(px: u16) -> [u8; 3] {
    let r5 = ((px >> 11) & 0x1F) as u8;
    let g6 = ((px >> 5) & 0x3F) as u8;
    let b5 = (px & 0x1F) as u8;
    [
        (r5 << 3) | (r5 >> 2),
        (g6 << 2) | (g6 >> 4),
        (b5 << 3) | (b5 >> 2),
    ]
}

/// Fast integer sRGB/SVG luminance (`0.2126*R + 0.7152*G + 0.0722*B`) in `0..=255`.
///
/// Coefficients `13933 + 46871 + 4732 == 65536`, matching `round(0.2126*r + 0.7152*g + 0.0722*b)`
/// identically for grayscale and within `<= 1/65536` for arbitrary RGB.
#[cfg(feature = "alloc")]
#[inline(always)]
pub(crate) fn rgb_luminance(r: u8, g: u8, b: u8) -> u8 {
    if r == g && g == b {
        return r;
    }
    ((13_933u32 * r as u32 + 46_871u32 * g as u32 + 4_732u32 * b as u32 + 32_768) >> 16) as u8
}

/// Blends straight RGBA8 with coverage `cov` over an opaque RGB565 pixel.
#[inline(always)]
fn blend_over_rgb565(dst: u16, rgba: [u8; 4], cov: u8) -> u16 {
    let a = div255(rgba[3] as u32 * cov as u32);
    if a == 0 {
        return dst;
    }
    if a == 255 {
        return rgb888_to_rgb565(rgba[0], rgba[1], rgba[2]);
    }
    let [dr, dg, db] = rgb565_to_rgb888(dst);
    let au = a as u32;
    let inv = 255u32 - au;
    let r = div255(rgba[0] as u32 * au + dr as u32 * inv);
    let g = div255(rgba[1] as u32 * au + dg as u32 * inv);
    let b = div255(rgba[2] as u32 * au + db as u32 * inv);
    rgb888_to_rgb565(r, g, b)
}

#[inline(always)]
fn blend_premul_rgb_over_rgb565(dst: u16, sr_a: u32, sg_a: u32, sb_a: u32, inv: u32) -> u16 {
    let [dr, dg, db] = rgb565_to_rgb888(dst);
    let r = div255(sr_a + dr as u32 * inv);
    let g = div255(sg_a + dg as u32 * inv);
    let b = div255(sb_a + db as u32 * inv);
    rgb888_to_rgb565(r, g, b)
}

#[inline(always)]
fn blend_premul_mode_rgba(dst: &mut [u8; 4], src: [u8; 4], mode: IrBlendMode) {
    let sa = src[3];
    if sa == 0 {
        return;
    }
    match mode {
        IrBlendMode::Normal => {
            if sa == 255 || dst[3] == 0 {
                *dst = src;
            } else {
                blend_premul_over(dst, src);
            }
        },
        IrBlendMode::Multiply => {
            let da = dst[3];
            if da == 0 {
                *dst = src;
                return;
            }
            let inv_sa = 255u32 - sa as u32;
            let inv_da = 255u32 - da as u32;
            dst[0] = div255(src[0] as u32 * dst[0] as u32 + src[0] as u32 * inv_da + dst[0] as u32 * inv_sa);
            dst[1] = div255(src[1] as u32 * dst[1] as u32 + src[1] as u32 * inv_da + dst[1] as u32 * inv_sa);
            dst[2] = div255(src[2] as u32 * dst[2] as u32 + src[2] as u32 * inv_da + dst[2] as u32 * inv_sa);
            dst[3] = sa.saturating_add(div255(da as u32 * inv_sa));
        },
        IrBlendMode::Additive => {
            dst[0] = dst[0].saturating_add(src[0]);
            dst[1] = dst[1].saturating_add(src[1]);
            dst[2] = dst[2].saturating_add(src[2]);
            dst[3] = dst[3].saturating_add(sa);
        },
        IrBlendMode::Screen => {
            let inv_sa = 255u32 - sa as u32;
            dst[0] = (src[0] as u32 + dst[0] as u32)
                .saturating_sub(div255(src[0] as u32 * dst[0] as u32) as u32)
                .min(255) as u8;
            dst[1] = (src[1] as u32 + dst[1] as u32)
                .saturating_sub(div255(src[1] as u32 * dst[1] as u32) as u32)
                .min(255) as u8;
            dst[2] = (src[2] as u32 + dst[2] as u32)
                .saturating_sub(div255(src[2] as u32 * dst[2] as u32) as u32)
                .min(255) as u8;
            dst[3] = sa.saturating_add(div255(dst[3] as u32 * inv_sa));
        },
        IrBlendMode::ClipToLower => {
            let da = dst[3];
            if da == 0 {
                return;
            }
            let inv_sa = 255u32 - sa as u32;
            dst[0] = div255(src[0] as u32 * da as u32 + dst[0] as u32 * inv_sa);
            dst[1] = div255(src[1] as u32 * da as u32 + dst[1] as u32 * inv_sa);
            dst[2] = div255(src[2] as u32 * da as u32 + dst[2] as u32 * inv_sa);
            // Destination alpha is preserved in Porter-Duff source-atop.
        },
    }
}

#[inline(always)]
fn blend_premul_mode_rgb565(dst: u16, src: [u8; 4], mode: IrBlendMode) -> u16 {
    let sa = src[3];
    if sa == 0 {
        return dst;
    }
    match mode {
        IrBlendMode::Normal | IrBlendMode::ClipToLower => {
            if sa == 255 {
                rgb888_to_rgb565(src[0], src[1], src[2])
            } else {
                let [dr, dg, db] = rgb565_to_rgb888(dst);
                let inv = 255u32 - sa as u32;
                rgb888_to_rgb565(
                    src[0].saturating_add(div255(dr as u32 * inv)),
                    src[1].saturating_add(div255(dg as u32 * inv)),
                    src[2].saturating_add(div255(db as u32 * inv)),
                )
            }
        },
        IrBlendMode::Multiply => {
            let [dr, dg, db] = rgb565_to_rgb888(dst);
            let inv_sa = 255u32 - sa as u32;
            rgb888_to_rgb565(
                div255(src[0] as u32 * dr as u32 + dr as u32 * inv_sa),
                div255(src[1] as u32 * dg as u32 + dg as u32 * inv_sa),
                div255(src[2] as u32 * db as u32 + db as u32 * inv_sa),
            )
        },
        IrBlendMode::Additive => {
            let [dr, dg, db] = rgb565_to_rgb888(dst);
            rgb888_to_rgb565(dr.saturating_add(src[0]), dg.saturating_add(src[1]), db.saturating_add(src[2]))
        },
        IrBlendMode::Screen => {
            let [dr, dg, db] = rgb565_to_rgb888(dst);
            rgb888_to_rgb565(
                (src[0] as u32 + dr as u32)
                    .saturating_sub(div255(src[0] as u32 * dr as u32) as u32)
                    .min(255) as u8,
                (src[1] as u32 + dg as u32)
                    .saturating_sub(div255(src[1] as u32 * dg as u32) as u32)
                    .min(255) as u8,
                (src[2] as u32 + db as u32)
                    .saturating_sub(div255(src[2] as u32 * db as u32) as u32)
                    .min(255) as u8,
            )
        },
    }
}

/// Target surface receiving anti-aliased horizontal scanline spans from the rasterizer.
///
/// Implement this trait to stream spans directly to an SPI display, LVGL draw buffer,
/// `embedded-graphics` `DrawTarget`, or custom framebuffer without allocating.
pub trait Surface {
    /// Surface width in pixels.
    fn width(&self) -> u32;

    /// Surface height in pixels.
    fn height(&self) -> u32;

    /// Composites a horizontal solid-colour span `[x .. x + len)` on scanline `y`.
    ///
    /// `rgba` is straight (unpremultiplied) 8-bit sRGBA; `cov` is analytical anti-aliasing
    /// coverage in `0..=255`.
    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8);

    /// Composites a horizontal per-pixel span starting at `(x, y)` with uniform coverage `cov`.
    ///
    /// Each element of `pixels` is straight (unpremultiplied) 8-bit sRGBA.
    fn blend_rgba_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], cov: u8) {
        for (i, &px) in pixels.iter().enumerate() {
            let Some(px_x) = u32::try_from(i).ok().and_then(|o| x.checked_add(o)) else {
                break;
            };
            self.blend_solid_span(y, px_x, 1, px, cov);
        }
    }

    /// Composites a horizontal premultiplied RGBA8 span starting at `(x, y)`.
    ///
    /// Premultiplied RGBA surfaces override this to avoid per-pixel unpremultiply divisions.
    fn blend_premul_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]]) {
        let mut straight = [[0u8; 4]; 64];
        let mut off = 0usize;
        while off < pixels.len() {
            let chunk = (pixels.len() - off).min(straight.len());
            for (dst, &src) in straight[..chunk].iter_mut().zip(&pixels[off..off + chunk]) {
                let pa = src[3];
                if pa == 0 {
                    *dst = [0, 0, 0, 0];
                } else if pa == 255 {
                    *dst = src;
                } else {
                    let pau = pa as u32;
                    *dst = [
                        ((src[0] as u32 * 255 + pau / 2) / pau).min(255) as u8,
                        ((src[1] as u32 * 255 + pau / 2) / pau).min(255) as u8,
                        ((src[2] as u32 * 255 + pau / 2) / pau).min(255) as u8,
                        pa,
                    ];
                }
            }
            let Some(chunk_x) = u32::try_from(off).ok().and_then(|o| x.checked_add(o)) else {
                break;
            };
            self.blend_rgba_span(y, chunk_x, &straight[..chunk], 255);
            off += chunk;
        }
    }

    /// Composites a horizontal premultiplied RGBA8 span using `mode` (`Normal`, `Multiply`,
    /// `Additive`, or `Screen`). Defaults to standard source-over (`blend_premul_span`).
    fn blend_premul_mode_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], mode: IrBlendMode) {
        let _ = mode;
        self.blend_premul_span(y, x, pixels);
    }
}

/// Borrowed premultiplied RGBA8888 surface (`width * height * 4` bytes, zero allocation).
///
/// Stores premultiplied RGBA during rendering for exact Porter-Duff `source-over` compositing.
/// Call [`Self::unpremultiply_in_place`] after rendering if the consumer expects straight RGBA.
pub struct Rgba8888Surface<'a> {
    width: u32,
    height: u32,
    data: &'a mut [u8],
}

impl<'a> Rgba8888Surface<'a> {
    /// Wraps an existing byte buffer of at least `width * height * 4` bytes.
    ///
    /// Returns `None` if dimensions are zero, overflow, or `data` is too small.
    pub fn new(width: u32, height: u32, data: &'a mut [u8]) -> Option<Self> {
        let len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if width == 0 || height == 0 || data.len() < len {
            return None;
        }
        Some(Self {
            width,
            height,
            data: &mut data[..len],
        })
    }

    /// Clears the entire surface to transparent black (`0`).
    pub fn clear(&mut self) {
        self.data.fill(0);
    }

    /// Fills the surface with an opaque or translucent straight RGBA colour.
    pub fn clear_color(&mut self, rgba: [u8; 4]) {
        let pm = premul_with_cov(rgba, 255);
        for chunk in self.data.as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&pm);
        }
    }

    /// Borrows the underlying premultiplied RGBA pixel bytes.
    #[inline]
    pub fn data(&self) -> &[u8] {
        self.data
    }

    /// Mutably borrows the underlying premultiplied RGBA pixel bytes.
    #[inline]
    pub fn data_mut(&mut self) -> &mut [u8] {
        self.data
    }

    /// Converts premultiplied RGBA pixels in-place to straight RGBA8.
    pub fn unpremultiply_in_place(&mut self) {
        unpremultiply_rgba_slice(self.data);
    }
}

#[inline(never)]
fn blend_rgba8888_alpha_run(span: &mut [u8], src: [u8; 4]) {
    let inv_a = 255u32 - src[3] as u32;
    let pixels = span.as_chunks_mut::<4>().0;
    let mut last_dst = [0u8; 4];
    let mut last_out = src;
    for dst in pixels {
        if dst[3] == 0 {
            *dst = src;
        } else if *dst == last_dst {
            *dst = last_out;
        } else {
            let d = *dst;
            let out = [
                src[0].saturating_add(div255(d[0] as u32 * inv_a)),
                src[1].saturating_add(div255(d[1] as u32 * inv_a)),
                src[2].saturating_add(div255(d[2] as u32 * inv_a)),
                src[3].saturating_add(div255(d[3] as u32 * inv_a)),
            ];
            last_dst = d;
            last_out = out;
            *dst = out;
        }
    }
}

#[inline(never)]
fn blend_rgb565_alpha_run(dst_slice: &mut [u16], rgba: [u8; 4], a: u8) {
    let au = a as u32;
    let inv = 255u32 - au;
    let sr_a = rgba[0] as u32 * au;
    let sg_a = rgba[1] as u32 * au;
    let sb_a = rgba[2] as u32 * au;
    let first_dst = dst_slice[0];
    let mut last_dst = first_dst;
    let mut last_out = blend_premul_rgb_over_rgb565(first_dst, sr_a, sg_a, sb_a, inv);
    dst_slice[0] = last_out;
    for dst in &mut dst_slice[1..] {
        let d = *dst;
        if d == last_dst {
            *dst = last_out;
        } else {
            let out = blend_premul_rgb_over_rgb565(d, sr_a, sg_a, sb_a, inv);
            last_dst = d;
            last_out = out;
            *dst = out;
        }
    }
}

#[cfg(feature = "alloc")]
#[inline(never)]
fn blend_luma8_alpha_run(dst_slice: &mut [u8], luma: u8, sa: u8) {
    let inv = 255u32 - sa as u32;
    if luma == 0 {
        for d in dst_slice {
            *d = div255(*d as u32 * inv);
        }
        return;
    }
    let pl = if luma == 255 {
        sa
    } else {
        div255(luma as u32 * sa as u32)
    };
    for d in dst_slice {
        *d = pl.saturating_add(div255(*d as u32 * inv));
    }
}

#[inline(never)]
fn blend_alpha8_alpha_run(dst_slice: &mut [u8], sa: u8) {
    let inv = 255u32 - sa as u32;
    for d in dst_slice {
        *d = sa.saturating_add(div255(*d as u32 * inv));
    }
}

impl Surface for Rgba8888Surface<'_> {
    #[inline]
    fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    fn height(&self) -> u32 {
        self.height
    }

    #[inline(always)]
    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8) {
        if y >= self.height || x >= self.width || len == 0 || cov == 0 || rgba[3] == 0 {
            return;
        }
        let src = premul_with_cov(rgba, cov);
        if src[3] == 0 {
            return;
        }
        let row_off = (y as usize) * (self.width as usize) * 4;
        if len == 1 {
            let idx = row_off + (x as usize) * 4;
            let dst = &mut self.data[idx..idx + 4];
            if src[3] == 255 || dst[3] == 0 {
                dst.copy_from_slice(&src);
            } else {
                let inv_a = 255u32 - src[3] as u32;
                dst[0] = src[0].saturating_add(div255(dst[0] as u32 * inv_a));
                dst[1] = src[1].saturating_add(div255(dst[1] as u32 * inv_a));
                dst[2] = src[2].saturating_add(div255(dst[2] as u32 * inv_a));
                dst[3] = src[3].saturating_add(div255(dst[3] as u32 * inv_a));
            }
            return;
        }
        let end = x.saturating_add(len).min(self.width);
        let span = &mut self.data[row_off + (x as usize) * 4..row_off + (end as usize) * 4];
        if src[3] == 255 {
            span.as_chunks_mut::<4>().0.fill(src);
        } else {
            blend_rgba8888_alpha_run(span, src);
        }
    }

    fn blend_rgba_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], cov: u8) {
        if y >= self.height || x >= self.width || pixels.is_empty() || cov == 0 {
            return;
        }
        let max_len = (self.width - x) as usize;
        let count = pixels.len().min(max_len);
        let row_off = (y as usize) * (self.width as usize) * 4 + (x as usize) * 4;
        let dst_slice = &mut self.data[row_off..row_off + count * 4].as_chunks_mut::<4>().0;
        if cov == 255 {
            for (dst, &rgba) in dst_slice.iter_mut().zip(&pixels[..count]) {
                let a = rgba[3];
                if a == 255 {
                    *dst = rgba;
                } else if a != 0 {
                    let au = a as u32;
                    let src = [
                        div255(rgba[0] as u32 * au),
                        div255(rgba[1] as u32 * au),
                        div255(rgba[2] as u32 * au),
                        a,
                    ];
                    if dst[3] == 0 {
                        *dst = src;
                    } else {
                        blend_premul_over(dst, src);
                    }
                }
            }
            return;
        }
        for (dst, &rgba) in dst_slice.iter_mut().zip(&pixels[..count]) {
            let src = premul_with_cov(rgba, cov);
            if src[3] == 0 {
                continue;
            }
            if src[3] == 255 || dst[3] == 0 {
                *dst = src;
            } else {
                blend_premul_over(dst, src);
            }
        }
    }

    fn blend_premul_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]]) {
        if y >= self.height || x >= self.width || pixels.is_empty() {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize) * 4 + (x as usize) * 4;
        let dst_slice = &mut self.data[row_off..row_off + count * 4].as_chunks_mut::<4>().0;
        for (dst, &src) in dst_slice.iter_mut().zip(&pixels[..count]) {
            let sa = src[3];
            if sa == 0 {
                continue;
            }
            if sa == 255 || dst[3] == 0 {
                *dst = src;
            } else {
                blend_premul_over(dst, src);
            }
        }
    }

    fn blend_premul_mode_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], mode: IrBlendMode) {
        if matches!(mode, IrBlendMode::Normal) {
            self.blend_premul_span(y, x, pixels);
            return;
        }
        if y >= self.height || x >= self.width || pixels.is_empty() {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize) * 4 + (x as usize) * 4;
        let dst_slice = &mut self.data[row_off..row_off + count * 4].as_chunks_mut::<4>().0;
        for (dst, &src) in dst_slice.iter_mut().zip(&pixels[..count]) {
            blend_premul_mode_rgba(dst, src, mode);
        }
    }
}

/// Borrowed native-endian RGB565 surface (`width * height` `u16` pixels, zero allocation).
pub struct Rgb565Surface<'a> {
    width: u32,
    height: u32,
    data: &'a mut [u16],
}

impl<'a> Rgb565Surface<'a> {
    /// Wraps an existing `u16` framebuffer of at least `width * height` pixels.
    pub fn new(width: u32, height: u32, data: &'a mut [u16]) -> Option<Self> {
        let len = (width as usize).checked_mul(height as usize)?;
        if width == 0 || height == 0 || data.len() < len {
            return None;
        }
        Some(Self {
            width,
            height,
            data: &mut data[..len],
        })
    }

    /// Fills the framebuffer with an RGB565 colour.
    pub fn clear(&mut self, color: u16) {
        self.data.fill(color);
    }

    /// Borrows the underlying RGB565 pixel buffer.
    #[inline]
    pub fn data(&self) -> &[u16] {
        self.data
    }
}

impl Surface for Rgb565Surface<'_> {
    #[inline]
    fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    fn height(&self) -> u32 {
        self.height
    }

    #[inline(always)]
    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8) {
        if y >= self.height || x >= self.width || len == 0 || cov == 0 || rgba[3] == 0 {
            return;
        }
        let a = div255(rgba[3] as u32 * cov as u32);
        if a == 0 {
            return;
        }
        let row_off = (y as usize) * (self.width as usize);
        if len == 1 {
            let slot = &mut self.data[row_off + x as usize];
            if a == 255 {
                *slot = rgb888_to_rgb565(rgba[0], rgba[1], rgba[2]);
            } else {
                let au = a as u32;
                let inv = 255u32 - au;
                *slot = blend_premul_rgb_over_rgb565(
                    *slot,
                    rgba[0] as u32 * au,
                    rgba[1] as u32 * au,
                    rgba[2] as u32 * au,
                    inv,
                );
            }
            return;
        }
        let end = x.saturating_add(len).min(self.width);
        let dst_slice = &mut self.data[row_off + x as usize..row_off + end as usize];
        if a == 255 {
            dst_slice.fill(rgb888_to_rgb565(rgba[0], rgba[1], rgba[2]));
        } else {
            blend_rgb565_alpha_run(dst_slice, rgba, a);
        }
    }

    fn blend_rgba_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], cov: u8) {
        if y >= self.height || x >= self.width || pixels.is_empty() || cov == 0 {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize) + x as usize;
        let dst_slice = &mut self.data[row_off..row_off + count];
        if cov == 255 {
            for (dst, &rgba) in dst_slice.iter_mut().zip(&pixels[..count]) {
                let a = rgba[3];
                if a == 255 {
                    *dst = rgb888_to_rgb565(rgba[0], rgba[1], rgba[2]);
                } else if a != 0 {
                    let au = a as u32;
                    let inv = 255u32 - au;
                    *dst = blend_premul_rgb_over_rgb565(
                        *dst,
                        rgba[0] as u32 * au,
                        rgba[1] as u32 * au,
                        rgba[2] as u32 * au,
                        inv,
                    );
                }
            }
            return;
        }
        for (dst, &rgba) in dst_slice.iter_mut().zip(&pixels[..count]) {
            *dst = blend_over_rgb565(*dst, rgba, cov);
        }
    }

    fn blend_premul_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]]) {
        if y >= self.height || x >= self.width || pixels.is_empty() {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize) + x as usize;
        let dst_slice = &mut self.data[row_off..row_off + count];
        for (dst, &src) in dst_slice.iter_mut().zip(&pixels[..count]) {
            let sa = src[3];
            if sa == 0 {
                continue;
            }
            if sa == 255 {
                *dst = rgb888_to_rgb565(src[0], src[1], src[2]);
            } else {
                let [dr, dg, db] = rgb565_to_rgb888(*dst);
                let inv = 255u32 - sa as u32;
                let r = src[0].saturating_add(div255(dr as u32 * inv));
                let g = src[1].saturating_add(div255(dg as u32 * inv));
                let b = src[2].saturating_add(div255(db as u32 * inv));
                *dst = rgb888_to_rgb565(r, g, b);
            }
        }
    }

    fn blend_premul_mode_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], mode: IrBlendMode) {
        if matches!(mode, IrBlendMode::Normal) {
            self.blend_premul_span(y, x, pixels);
            return;
        }
        if y >= self.height || x >= self.width || pixels.is_empty() {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize) + x as usize;
        let dst_slice = &mut self.data[row_off..row_off + count];
        for (dst, &src) in dst_slice.iter_mut().zip(&pixels[..count]) {
            *dst = blend_premul_mode_rgb565(*dst, src, mode);
        }
    }
}

/// Byte order for [`Rgb565BytesSurface`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rgb565ByteOrder {
    /// Little-endian (`[lo, hi]`).
    LittleEndian,
    /// Big-endian (`[hi, lo]`, common for SPI LCD panels such as ST7789/ILI9341).
    BigEndian,
}

/// Borrowed byte-slice RGB565 surface (`width * height * 2` bytes, zero allocation).
pub struct Rgb565BytesSurface<'a> {
    width: u32,
    height: u32,
    order: Rgb565ByteOrder,
    data: &'a mut [u8],
}

impl<'a> Rgb565BytesSurface<'a> {
    /// Wraps a byte framebuffer of at least `width * height * 2` bytes.
    pub fn new(width: u32, height: u32, order: Rgb565ByteOrder, data: &'a mut [u8]) -> Option<Self> {
        let len = (width as usize).checked_mul(height as usize)?.checked_mul(2)?;
        if width == 0 || height == 0 || data.len() < len {
            return None;
        }
        Some(Self {
            width,
            height,
            order,
            data: &mut data[..len],
        })
    }

    /// Fills the framebuffer with an RGB565 colour.
    pub fn clear(&mut self, color: u16) {
        let bytes = match self.order {
            Rgb565ByteOrder::LittleEndian => color.to_le_bytes(),
            Rgb565ByteOrder::BigEndian => color.to_be_bytes(),
        };
        for chunk in self.data.as_chunks_mut::<2>().0 {
            chunk[0] = bytes[0];
            chunk[1] = bytes[1];
        }
    }

    #[inline]
    fn read_px(&self, idx: usize) -> u16 {
        match self.order {
            Rgb565ByteOrder::LittleEndian => u16::from_le_bytes([self.data[idx], self.data[idx + 1]]),
            Rgb565ByteOrder::BigEndian => u16::from_be_bytes([self.data[idx], self.data[idx + 1]]),
        }
    }

    #[inline]
    fn write_px(&mut self, idx: usize, v: u16) {
        let bytes = match self.order {
            Rgb565ByteOrder::LittleEndian => v.to_le_bytes(),
            Rgb565ByteOrder::BigEndian => v.to_be_bytes(),
        };
        self.data[idx] = bytes[0];
        self.data[idx + 1] = bytes[1];
    }
}

impl Surface for Rgb565BytesSurface<'_> {
    #[inline]
    fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    fn height(&self) -> u32 {
        self.height
    }

    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8) {
        if y >= self.height || x >= self.width || len == 0 || cov == 0 || rgba[3] == 0 {
            return;
        }
        let a = div255(rgba[3] as u32 * cov as u32);
        if a == 0 {
            return;
        }
        let end = x.saturating_add(len).min(self.width);
        let row_off = (y as usize) * (self.width as usize) * 2;
        if a == 255 {
            let solid = rgb888_to_rgb565(rgba[0], rgba[1], rgba[2]);
            let bytes = match self.order {
                Rgb565ByteOrder::LittleEndian => solid.to_le_bytes(),
                Rgb565ByteOrder::BigEndian => solid.to_be_bytes(),
            };
            for px in x..end {
                let idx = row_off + (px as usize) * 2;
                self.data[idx] = bytes[0];
                self.data[idx + 1] = bytes[1];
            }
            return;
        }
        for px in x..end {
            let idx = row_off + (px as usize) * 2;
            let dst = self.read_px(idx);
            let out = blend_over_rgb565(dst, rgba, cov);
            self.write_px(idx, out);
        }
    }

    fn blend_rgba_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], cov: u8) {
        if y >= self.height || x >= self.width || pixels.is_empty() || cov == 0 {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize) * 2;
        for (i, &rgba) in pixels[..count].iter().enumerate() {
            let a = div255(rgba[3] as u32 * cov as u32);
            if a == 0 {
                continue;
            }
            let idx = row_off + (x as usize + i) * 2;
            let out = if a == 255 {
                rgb888_to_rgb565(rgba[0], rgba[1], rgba[2])
            } else {
                blend_over_rgb565(self.read_px(idx), rgba, cov)
            };
            self.write_px(idx, out);
        }
    }

    fn blend_premul_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]]) {
        if y >= self.height || x >= self.width || pixels.is_empty() {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize) * 2;
        for (i, &src) in pixels[..count].iter().enumerate() {
            let sa = src[3];
            if sa == 0 {
                continue;
            }
            let idx = row_off + (x as usize + i) * 2;
            let out = if sa == 255 {
                rgb888_to_rgb565(src[0], src[1], src[2])
            } else {
                let [dr, dg, db] = rgb565_to_rgb888(self.read_px(idx));
                let inv = 255u32 - sa as u32;
                let r = src[0].saturating_add(div255(dr as u32 * inv));
                let g = src[1].saturating_add(div255(dg as u32 * inv));
                let b = src[2].saturating_add(div255(db as u32 * inv));
                rgb888_to_rgb565(r, g, b)
            };
            self.write_px(idx, out);
        }
    }

    fn blend_premul_mode_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], mode: IrBlendMode) {
        if matches!(mode, IrBlendMode::Normal) {
            self.blend_premul_span(y, x, pixels);
            return;
        }
        if y >= self.height || x >= self.width || pixels.is_empty() {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize) * 2;
        for (i, &src) in pixels[..count].iter().enumerate() {
            let idx = row_off + (x as usize + i) * 2;
            let out = blend_premul_mode_rgb565(self.read_px(idx), src, mode);
            self.write_px(idx, out);
        }
    }
}

/// Borrowed 8-bit alpha / coverage surface (`width * height` bytes, zero allocation).
///
/// Useful for monochrome OLED displays, glyph/icon masks, and internal clip masks.
pub struct Alpha8Surface<'a> {
    width: u32,
    height: u32,
    data: &'a mut [u8],
}

impl<'a> Alpha8Surface<'a> {
    /// Wraps an existing byte buffer of at least `width * height` bytes.
    pub fn new(width: u32, height: u32, data: &'a mut [u8]) -> Option<Self> {
        let len = (width as usize).checked_mul(height as usize)?;
        if width == 0 || height == 0 || data.len() < len {
            return None;
        }
        Some(Self {
            width,
            height,
            data: &mut data[..len],
        })
    }

    /// Clears the buffer to `0`.
    pub fn clear(&mut self) {
        self.data.fill(0);
    }

    /// Borrows the underlying alpha bytes.
    #[inline]
    pub fn data(&self) -> &[u8] {
        self.data
    }

    /// Mutably borrows the underlying alpha bytes.
    #[inline]
    pub fn data_mut(&mut self) -> &mut [u8] {
        self.data
    }
}

impl Surface for Alpha8Surface<'_> {
    #[inline]
    fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    fn height(&self) -> u32 {
        self.height
    }

    #[inline(always)]
    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8) {
        if y >= self.height || x >= self.width || len == 0 || cov == 0 || rgba[3] == 0 {
            return;
        }
        let sa = div255(rgba[3] as u32 * cov as u32);
        if sa == 0 {
            return;
        }
        let row_off = (y as usize) * (self.width as usize);
        if len == 1 {
            let d = &mut self.data[row_off + x as usize];
            if sa == 255 {
                *d = 255;
            } else {
                let inv = 255u32 - sa as u32;
                *d = sa.saturating_add(div255(*d as u32 * inv));
            }
            return;
        }
        let end = x.saturating_add(len).min(self.width);
        let dst_slice = &mut self.data[row_off + x as usize..row_off + end as usize];
        if sa == 255 {
            dst_slice.fill(255);
        } else {
            blend_alpha8_alpha_run(dst_slice, sa);
        }
    }

    fn blend_premul_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]]) {
        if y >= self.height || x >= self.width || pixels.is_empty() {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize);
        for (i, &src) in pixels[..count].iter().enumerate() {
            let sa = src[3];
            if sa == 0 {
                continue;
            }
            let idx = row_off + x as usize + i;
            if sa == 255 {
                self.data[idx] = 255;
            } else {
                let inv = 255u32 - sa as u32;
                self.data[idx] = sa.saturating_add(div255(self.data[idx] as u32 * inv));
            }
        }
    }
}

/// Borrowed 8-bit SVG premultiplied luminance surface (`width * height` bytes, zero allocation).
///
/// Exploits linearity of sRGB luminance under Porter-Duff `source-over`:
/// `L(src_over(A, B)) = L(A) + L(B) * (1 - alpha(A))`, allowing luminance `<mask>` rendering
/// directly in 1 byte per pixel instead of a 4-bpp RGBA8888 intermediate pixmap.
#[cfg(feature = "alloc")]
pub(crate) struct Luma8Surface<'a> {
    width: u32,
    height: u32,
    data: &'a mut [u8],
}

#[cfg(feature = "alloc")]
impl<'a> Luma8Surface<'a> {
    pub(crate) fn new(width: u32, height: u32, data: &'a mut [u8]) -> Option<Self> {
        let len = (width as usize).checked_mul(height as usize)?;
        if width == 0 || height == 0 || data.len() < len {
            return None;
        }
        Some(Self {
            width,
            height,
            data: &mut data[..len],
        })
    }
}

#[cfg(feature = "alloc")]
impl Surface for Luma8Surface<'_> {
    #[inline]
    fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    fn height(&self) -> u32 {
        self.height
    }

    #[inline(always)]
    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8) {
        if y >= self.height || x >= self.width || len == 0 || cov == 0 || rgba[3] == 0 {
            return;
        }
        let sa = div255(rgba[3] as u32 * cov as u32);
        if sa == 0 {
            return;
        }
        let luma = rgb_luminance(rgba[0], rgba[1], rgba[2]);
        let row_off = (y as usize) * (self.width as usize);
        if len == 1 {
            let d = &mut self.data[row_off + x as usize];
            if sa == 255 {
                *d = luma;
            } else {
                let inv = 255u32 - sa as u32;
                if luma == 0 {
                    *d = div255(*d as u32 * inv);
                } else {
                    let pl = if luma == 255 {
                        sa
                    } else {
                        div255(luma as u32 * sa as u32)
                    };
                    *d = pl.saturating_add(div255(*d as u32 * inv));
                }
            }
            return;
        }
        let end = x.saturating_add(len).min(self.width);
        let dst_slice = &mut self.data[row_off + x as usize..row_off + end as usize];
        if sa == 255 {
            dst_slice.fill(luma);
        } else {
            blend_luma8_alpha_run(dst_slice, luma, sa);
        }
    }

    fn blend_rgba_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], cov: u8) {
        if y >= self.height || x >= self.width || pixels.is_empty() || cov == 0 {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize) + x as usize;
        for (dst, &rgba) in self.data[row_off..row_off + count]
            .iter_mut()
            .zip(&pixels[..count])
        {
            let sa = div255(rgba[3] as u32 * cov as u32);
            if sa == 0 {
                continue;
            }
            let luma = rgb_luminance(rgba[0], rgba[1], rgba[2]);
            if sa == 255 {
                *dst = luma;
            } else {
                let pl = div255(luma as u32 * sa as u32);
                let inv = 255u32 - sa as u32;
                *dst = pl.saturating_add(div255(*dst as u32 * inv));
            }
        }
    }

    fn blend_premul_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]]) {
        if y >= self.height || x >= self.width || pixels.is_empty() {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize) + x as usize;
        for (dst, &src) in self.data[row_off..row_off + count]
            .iter_mut()
            .zip(&pixels[..count])
        {
            let sa = src[3];
            if sa == 0 {
                continue;
            }
            let pl = rgb_luminance(src[0], src[1], src[2]);
            if sa == 255 {
                *dst = pl;
            } else {
                let inv = 255u32 - sa as u32;
                *dst = pl.saturating_add(div255(*dst as u32 * inv));
            }
        }
    }
}

/// Zero-framebuffer streaming surface forwarding every rasterized span to a callback.
///
/// The callback signature is `FnMut(y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8)`.
pub struct SpanCallbackSurface<F> {
    width: u32,
    height: u32,
    callback: F,
}

impl<F> SpanCallbackSurface<F>
where
    F: FnMut(u32, u32, u32, [u8; 4], u8),
{
    /// Creates a streaming span surface of dimensions `(width, height)`.
    pub const fn new(width: u32, height: u32, callback: F) -> Self {
        Self {
            width,
            height,
            callback,
        }
    }
}

impl<F> Surface for SpanCallbackSurface<F>
where
    F: FnMut(u32, u32, u32, [u8; 4], u8),
{
    #[inline]
    fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8) {
        if y < self.height && x < self.width && len > 0 && cov > 0 && rgba[3] > 0 {
            let clamped = len.min(self.width - x);
            (self.callback)(y, x, clamped, rgba, cov);
        }
    }
}

/// Converts a premultiplied RGBA8 buffer in-place to straight RGBA8.
pub fn unpremultiply_rgba_slice(data: &mut [u8]) {
    for px in data.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            let au = a as u32;
            px[0] = ((px[0] as u32 * 255 + au / 2) / au).min(255) as u8;
            px[1] = ((px[1] as u32 * 255 + au / 2) / au).min(255) as u8;
            px[2] = ((px[2] as u32 * 255 + au / 2) / au).min(255) as u8;
        }
    }
}

/// Owned premultiplied RGBA8888 pixmap backed by `alloc::vec::Vec`.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug)]
pub struct Pixmap {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

#[cfg(feature = "alloc")]
impl Pixmap {
    /// Allocates a transparent `(width x height)` premultiplied RGBA8 pixmap.
    pub fn new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if len > isize::MAX as usize {
            return None;
        }
        Some(Self {
            width,
            height,
            data: vec![0u8; len],
        })
    }

    /// Reuses an existing backing byte vector as a cleared `(width x height)` premultiplied pixmap.
    pub(crate) fn from_reused_vec(width: u32, height: u32, mut data: Vec<u8>) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if len > isize::MAX as usize {
            return None;
        }
        data.clear();
        data.resize(len, 0);
        Some(Self { width, height, data })
    }

    /// Consumes the pixmap and returns its underlying backing vector for reuse.
    #[inline]
    pub(crate) fn into_vec(self) -> Vec<u8> {
        self.data
    }

    /// Pixmap width in pixels.
    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Pixmap height in pixels.
    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Premultiplied RGBA8 pixel buffer.
    #[inline]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Mutable premultiplied RGBA8 pixel buffer.
    #[inline]
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Consumes the pixmap and returns straight (unpremultiplied) RGBA8 bytes.
    pub fn into_straight_rgba(mut self) -> Vec<u8> {
        unpremultiply_rgba_slice(&mut self.data);
        self.data
    }
}

#[cfg(feature = "alloc")]
impl Surface for Pixmap {
    #[inline]
    fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    fn height(&self) -> u32 {
        self.height
    }

    #[inline(always)]
    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8) {
        let mut view = Rgba8888Surface {
            width: self.width,
            height: self.height,
            data: &mut self.data,
        };
        view.blend_solid_span(y, x, len, rgba, cov);
    }

    #[inline]
    fn blend_rgba_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], cov: u8) {
        let mut view = Rgba8888Surface {
            width: self.width,
            height: self.height,
            data: &mut self.data,
        };
        view.blend_rgba_span(y, x, pixels, cov);
    }

    #[inline]
    fn blend_premul_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]]) {
        let mut view = Rgba8888Surface {
            width: self.width,
            height: self.height,
            data: &mut self.data,
        };
        view.blend_premul_span(y, x, pixels);
    }

    #[inline]
    fn blend_premul_mode_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], mode: IrBlendMode) {
        let mut view = Rgba8888Surface {
            width: self.width,
            height: self.height,
            data: &mut self.data,
        };
        view.blend_premul_mode_span(y, x, pixels, mode);
    }
}

/// Composites a premultiplied pixmap at `(dst_x, dst_y)` over an arbitrary [`Surface`],
/// modulated by `opacity`, an optional parent `alpha_mask` (`(mask_bytes, parent_stride)`),
/// and an optional `local_mask` aligned to `src` (`src.width * src.height`).
#[cfg(feature = "alloc")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn blit_premul_pixmap_to_surface(
    src: &Pixmap,
    dst_x: u32,
    dst_y: u32,
    opacity: u8,
    alpha_mask: Option<(&[u8], u32)>,
    local_mask: Option<&[u8]>,
    surface: &mut impl Surface,
) {
    if opacity == 0 || dst_x >= surface.width() || dst_y >= surface.height() {
        return;
    }
    let w = src.width.min(surface.width() - dst_x);
    let h = src.height.min(surface.height() - dst_y);
    if opacity == 255 && alpha_mask.is_none() && local_mask.is_none() {
        let src_pixels = src.data.as_chunks::<4>().0;
        let stride = src.width as usize;
        let row_w = w as usize;
        for y in 0..h {
            let start = (y as usize) * stride;
            surface.blend_premul_span(dst_y + y, dst_x, &src_pixels[start..start + row_w]);
        }
        return;
    }
    if opacity == 255
        && alpha_mask.is_none()
        && let Some(lmask) = local_mask
    {
        let src_pixels = src.data.as_chunks::<4>().0;
        let stride = src.width as usize;
        let row_w = w as usize;
        let mut row_buf = [[0u8; 4]; 64];
        for y in 0..h {
            let ty = dst_y + y;
            let row_start = (y as usize) * stride;
            let row_src = &src_pixels[row_start..row_start + row_w];
            let row_m = &lmask[row_start..row_start + row_w];
            let mut x = 0usize;
            while x < row_w {
                let m = row_m[x];
                if m == 0 {
                    x += 1;
                    while x + 4 <= row_w
                        && u32::from_ne_bytes([row_m[x], row_m[x + 1], row_m[x + 2], row_m[x + 3]]) == 0
                    {
                        x += 4;
                    }
                    while x < row_w && row_m[x] == 0 {
                        x += 1;
                    }
                    continue;
                }
                if m == 255 {
                    let start = x;
                    x += 1;
                    while x + 4 <= row_w
                        && u32::from_ne_bytes([row_m[x], row_m[x + 1], row_m[x + 2], row_m[x + 3]])
                            == u32::MAX
                    {
                        x += 4;
                    }
                    while x < row_w && row_m[x] == 255 {
                        x += 1;
                    }
                    surface.blend_premul_span(ty, dst_x + start as u32, &row_src[start..x]);
                    continue;
                }
                // Partial-mask edge run (typically 1-2 AA pixels): modulate into stack buffer.
                let start = x;
                let mut count = 0usize;
                while x < row_w && count < row_buf.len() {
                    let mv = row_m[x];
                    if mv == 0 || mv == 255 {
                        break;
                    }
                    let px = row_src[x];
                    if px[3] == 0 {
                        row_buf[count] = [0, 0, 0, 0];
                    } else {
                        let mu = mv as u32;
                        let ea = div255(px[3] as u32 * mu);
                        row_buf[count] = if ea == 0 {
                            [0, 0, 0, 0]
                        } else {
                            [
                                div255(px[0] as u32 * mu),
                                div255(px[1] as u32 * mu),
                                div255(px[2] as u32 * mu),
                                ea,
                            ]
                        };
                    }
                    x += 1;
                    count += 1;
                }
                if count > 0 {
                    surface.blend_premul_span(ty, dst_x + start as u32, &row_buf[..count]);
                }
            }
        }
        return;
    }
    let mut row_buf = [[0u8; 4]; 64];
    for y in 0..h {
        let ty = dst_y + y;
        let mut x = 0u32;
        while x < w {
            let chunk = ((w - x) as usize).min(row_buf.len());
            let mut first_vis = chunk;
            let mut last_vis = 0usize;
            for (i, dst) in row_buf[..chunk].iter_mut().enumerate() {
                let src_idx = (y as usize) * (src.width as usize) + (x as usize) + i;
                let off = src_idx * 4;
                let pa = src.data[off + 3];
                if pa == 0 {
                    *dst = [0, 0, 0, 0];
                    continue;
                }
                let mut m = opacity;
                if let Some(lmask) = local_mask {
                    let lm = lmask.get(src_idx).copied().unwrap_or(0);
                    m = if m == 255 {
                        lm
                    } else {
                        div255(m as u32 * lm as u32)
                    };
                }
                if m > 0
                    && let Some((mask, stride)) = alpha_mask
                {
                    let tx = dst_x + x + i as u32;
                    let mask_val = mask
                        .get((ty as usize) * (stride as usize) + tx as usize)
                        .copied()
                        .unwrap_or(0);
                    m = if m == 255 {
                        mask_val
                    } else {
                        div255(m as u32 * mask_val as u32)
                    };
                }
                if m == 0 {
                    *dst = [0, 0, 0, 0];
                    continue;
                }
                if m == 255 {
                    *dst = [src.data[off], src.data[off + 1], src.data[off + 2], pa];
                    if first_vis == chunk {
                        first_vis = i;
                    }
                    last_vis = i + 1;
                } else {
                    let mu = m as u32;
                    let ea = div255(pa as u32 * mu);
                    if ea == 0 {
                        *dst = [0, 0, 0, 0];
                    } else {
                        *dst = [
                            div255(src.data[off] as u32 * mu),
                            div255(src.data[off + 1] as u32 * mu),
                            div255(src.data[off + 2] as u32 * mu),
                            ea,
                        ];
                        if first_vis == chunk {
                            first_vis = i;
                        }
                        last_vis = i + 1;
                    }
                }
            }
            if first_vis < last_vis {
                surface.blend_premul_span(ty, dst_x + x + first_vis as u32, &row_buf[first_vis..last_vis]);
            }
            x += chunk as u32;
        }
    }
}
