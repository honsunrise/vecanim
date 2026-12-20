//! Pixel surface abstractions and built-in zero-allocation framebuffers (`Rgba8888`, `Rgb565`, `Alpha8`, streaming spans).

#[cfg(feature = "alloc")]
use alloc::{vec, vec::Vec};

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

impl Surface for Rgba8888Surface<'_> {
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
        let end = x.saturating_add(len).min(self.width);
        let src = premul_with_cov(rgba, cov);
        if src[3] == 0 {
            return;
        }
        let row_off = (y as usize) * (self.width as usize) * 4;
        if src[3] == 255 {
            for px in x..end {
                let idx = row_off + (px as usize) * 4;
                self.data[idx..idx + 4].copy_from_slice(&src);
            }
            return;
        }
        for px in x..end {
            let idx = row_off + (px as usize) * 4;
            let mut dst = [
                self.data[idx],
                self.data[idx + 1],
                self.data[idx + 2],
                self.data[idx + 3],
            ];
            blend_premul_over(&mut dst, src);
            self.data[idx..idx + 4].copy_from_slice(&dst);
        }
    }

    fn blend_rgba_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], cov: u8) {
        if y >= self.height || x >= self.width || pixels.is_empty() || cov == 0 {
            return;
        }
        let max_len = (self.width - x) as usize;
        let count = pixels.len().min(max_len);
        let row_off = (y as usize) * (self.width as usize) * 4;
        for (i, &rgba) in pixels[..count].iter().enumerate() {
            let src = premul_with_cov(rgba, cov);
            if src[3] == 0 {
                continue;
            }
            let idx = row_off + (x as usize + i) * 4;
            if src[3] == 255 {
                self.data[idx..idx + 4].copy_from_slice(&src);
            } else {
                let mut dst = [
                    self.data[idx],
                    self.data[idx + 1],
                    self.data[idx + 2],
                    self.data[idx + 3],
                ];
                blend_premul_over(&mut dst, src);
                self.data[idx..idx + 4].copy_from_slice(&dst);
            }
        }
    }

    fn blend_premul_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]]) {
        if y >= self.height || x >= self.width || pixels.is_empty() {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize) * 4;
        for (i, &src) in pixels[..count].iter().enumerate() {
            if src[3] == 0 {
                continue;
            }
            let idx = row_off + (x as usize + i) * 4;
            if src[3] == 255 {
                self.data[idx..idx + 4].copy_from_slice(&src);
            } else {
                let mut dst = [
                    self.data[idx],
                    self.data[idx + 1],
                    self.data[idx + 2],
                    self.data[idx + 3],
                ];
                blend_premul_over(&mut dst, src);
                self.data[idx..idx + 4].copy_from_slice(&dst);
            }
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

    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8) {
        if y >= self.height || x >= self.width || len == 0 || cov == 0 || rgba[3] == 0 {
            return;
        }
        let end = x.saturating_add(len).min(self.width);
        let a = div255(rgba[3] as u32 * cov as u32);
        if a == 0 {
            return;
        }
        let row_off = (y as usize) * (self.width as usize);
        if a == 255 {
            let solid = rgb888_to_rgb565(rgba[0], rgba[1], rgba[2]);
            self.data[row_off + x as usize..row_off + end as usize].fill(solid);
            return;
        }
        for px in x..end {
            let idx = row_off + px as usize;
            self.data[idx] = blend_over_rgb565(self.data[idx], rgba, cov);
        }
    }

    fn blend_rgba_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], cov: u8) {
        if y >= self.height || x >= self.width || pixels.is_empty() || cov == 0 {
            return;
        }
        let count = pixels.len().min((self.width - x) as usize);
        let row_off = (y as usize) * (self.width as usize);
        for (i, &rgba) in pixels[..count].iter().enumerate() {
            let idx = row_off + x as usize + i;
            self.data[idx] = blend_over_rgb565(self.data[idx], rgba, cov);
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
    pub fn new(
        width: u32,
        height: u32,
        order: Rgb565ByteOrder,
        data: &'a mut [u8],
    ) -> Option<Self> {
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

    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8) {
        if y >= self.height || x >= self.width || len == 0 || cov == 0 || rgba[3] == 0 {
            return;
        }
        let end = x.saturating_add(len).min(self.width);
        let sa = div255(rgba[3] as u32 * cov as u32);
        if sa == 0 {
            return;
        }
        let row_off = (y as usize) * (self.width as usize);
        if sa == 255 {
            self.data[row_off + x as usize..row_off + end as usize].fill(255);
            return;
        }
        let inv = 255u32 - sa as u32;
        for px in x..end {
            let idx = row_off + px as usize;
            self.data[idx] = sa.saturating_add(div255(self.data[idx] as u32 * inv));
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

    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8) {
        if let Some(mut view) = Rgba8888Surface::new(self.width, self.height, &mut self.data) {
            view.blend_solid_span(y, x, len, rgba, cov);
        }
    }

    fn blend_rgba_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], cov: u8) {
        if let Some(mut view) = Rgba8888Surface::new(self.width, self.height, &mut self.data) {
            view.blend_rgba_span(y, x, pixels, cov);
        }
    }

    fn blend_premul_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]]) {
        if let Some(mut view) = Rgba8888Surface::new(self.width, self.height, &mut self.data) {
            view.blend_premul_span(y, x, pixels);
        }
    }
}

/// Composites a premultiplied pixmap at `(dst_x, dst_y)` over an arbitrary [`Surface`],
/// modulated by `opacity` and an optional parent `alpha_mask` (`(mask_bytes, parent_stride)`).
#[cfg(feature = "alloc")]
pub(crate) fn blit_premul_pixmap_to_surface(
    src: &Pixmap,
    dst_x: u32,
    dst_y: u32,
    opacity: u8,
    alpha_mask: Option<(&[u8], u32)>,
    surface: &mut impl Surface,
) {
    if opacity == 0 || dst_x >= surface.width() || dst_y >= surface.height() {
        return;
    }
    let w = src.width.min(surface.width() - dst_x);
    let h = src.height.min(surface.height() - dst_y);
    let mut row_buf = [[0u8; 4]; 64];
    for y in 0..h {
        let ty = dst_y + y;
        let mut x = 0u32;
        while x < w {
            let chunk = ((w - x) as usize).min(row_buf.len());
            let mut any_visible = false;
            for (i, dst) in row_buf[..chunk].iter_mut().enumerate() {
                let src_idx = (y as usize) * (src.width as usize) + (x as usize) + i;
                let off = src_idx * 4;
                let pa = src.data[off + 3];
                if pa == 0 {
                    *dst = [0, 0, 0, 0];
                    continue;
                }
                let m = match alpha_mask {
                    Some((mask, stride)) => {
                        let tx = dst_x + x + i as u32;
                        let mask_val = mask
                            .get((ty as usize) * (stride as usize) + tx as usize)
                            .copied()
                            .unwrap_or(0);
                        div255(opacity as u32 * mask_val as u32)
                    }
                    None => opacity,
                };
                if m == 0 {
                    *dst = [0, 0, 0, 0];
                    continue;
                }
                if m == 255 {
                    *dst = [
                        src.data[off],
                        src.data[off + 1],
                        src.data[off + 2],
                        pa,
                    ];
                    any_visible = true;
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
                        any_visible = true;
                    }
                }
            }
            if any_visible {
                surface.blend_premul_span(ty, dst_x + x, &row_buf[..chunk]);
            }
            x += chunk as u32;
        }
    }
}
