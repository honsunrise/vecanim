use core::marker::PhantomData;
use core::{ptr, slice};

use vecanim::ir::IrBlendMode;
use vecanim::{
    Alpha8Surface, Rgb565ByteOrder, Rgb565BytesSurface, Rgb565Surface, Rgba8888Surface, Surface,
    rgb565_to_rgb888, rgb888_to_rgb565, unpremultiply_rgba_slice,
};

use crate::types::{PixelFormat, VaStatus, VaSurface};

/// Raw-pointer-backed mutable surface view over a C framebuffer or strided sub-rectangle.
///
/// Never materializes a Rust `&mut [u8]` over uninitialized C memory during `va_surface_clear`
/// or across inter-row stride padding bytes, and blends `Rgba8888Straight` spans locally in-place
/// so untouched pixels are never modified or quantized.
pub struct CSurfaceMut<'a> {
    format: PixelFormat,
    width: u32,
    height: u32,
    stride_bytes: usize,
    base_ptr: *mut u8,
    _marker: PhantomData<&'a mut [u8]>,
}

struct ValidatedDesc {
    format: PixelFormat,
    width: u32,
    height: u32,
    row_bytes: usize,
    stride_bytes: usize,
    base_ptr: *mut u8,
}

fn validate_desc(desc: &VaSurface) -> Result<ValidatedDesc, VaStatus> {
    if desc.pixels.is_null() {
        return Err(VaStatus::ErrNullPtr);
    }
    if desc.width == 0 || desc.height == 0 {
        return Err(VaStatus::ErrInvalidArg);
    }
    let format = desc.format.decode()?;
    let bpp = format.bytes_per_pixel();
    let row_bytes = (desc.width as usize)
        .checked_mul(bpp)
        .ok_or(VaStatus::ErrInvalidArg)?;
    let stride = if desc.stride_bytes == 0 {
        row_bytes
    } else {
        desc.stride_bytes as usize
    };
    if stride < row_bytes {
        return Err(VaStatus::ErrInvalidArg);
    }
    if format == PixelFormat::Rgb565Le
        && (!(desc.pixels as usize).is_multiple_of(2) || !stride.is_multiple_of(2))
    {
        return Err(VaStatus::ErrInvalidArg);
    }
    let total = stride
        .checked_mul((desc.height as usize) - 1)
        .and_then(|prefix| prefix.checked_add(row_bytes))
        .ok_or(VaStatus::ErrInvalidArg)?;
    if total > isize::MAX as usize {
        return Err(VaStatus::ErrInvalidArg);
    }
    Ok(ValidatedDesc {
        format,
        width: desc.width,
        height: desc.height,
        row_bytes,
        stride_bytes: stride,
        base_ptr: desc.pixels.cast::<u8>(),
    })
}

#[inline]
fn premul_rgba_in_place(bytes: &mut [u8]) {
    for px in bytes.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 0 {
            *px = [0, 0, 0, 0];
        } else if a < 255 {
            let au = a as u32;
            px[0] = ((px[0] as u32 * au + 127) / 255) as u8;
            px[1] = ((px[1] as u32 * au + 127) / 255) as u8;
            px[2] = ((px[2] as u32 * au + 127) / 255) as u8;
        }
    }
}

impl<'a> CSurfaceMut<'a> {
    /// # Safety
    /// `desc.pixels` must be valid for reads and writes of active pixel spans across `height`
    /// rows at `stride_bytes` spacing.
    pub unsafe fn from_desc(desc: &VaSurface) -> Result<Self, VaStatus> {
        let v = validate_desc(desc)?;
        Ok(Self {
            format: v.format,
            width: v.width,
            height: v.height,
            stride_bytes: v.stride_bytes,
            base_ptr: v.base_ptr,
            _marker: PhantomData,
        })
    }

    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Initializes every active pixel in `desc` via raw pointer writes without ever forming a
    /// Rust reference/slice over uninitialized C memory or touching inter-row stride padding.
    ///
    /// # Safety
    /// `desc.pixels` must be writable across `height` active rows of `width * bpp` bytes.
    pub unsafe fn clear_raw(desc: &VaSurface, r: u8, g: u8, b: u8, a: u8) -> VaStatus {
        let v = match validate_desc(desc) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let w = v.width as usize;
        let h = v.height as usize;
        match v.format {
            PixelFormat::Rgb565Le => {
                let le = rgb888_to_rgb565(r, g, b).to_le_bytes();
                for y in 0..h {
                    let row_ptr = unsafe { v.base_ptr.add(y * v.stride_bytes) };
                    for x in 0..w {
                        unsafe {
                            ptr::write(row_ptr.add(x * 2), le[0]);
                            ptr::write(row_ptr.add(x * 2 + 1), le[1]);
                        }
                    }
                }
            },
            PixelFormat::Rgb565Be => {
                let be = rgb888_to_rgb565(r, g, b).to_be_bytes();
                for y in 0..h {
                    let row_ptr = unsafe { v.base_ptr.add(y * v.stride_bytes) };
                    for x in 0..w {
                        unsafe {
                            ptr::write(row_ptr.add(x * 2), be[0]);
                            ptr::write(row_ptr.add(x * 2 + 1), be[1]);
                        }
                    }
                }
            },
            PixelFormat::Rgba8888Premul => {
                let au = a as u32;
                let pm = [
                    ((r as u32 * au + 127) / 255) as u8,
                    ((g as u32 * au + 127) / 255) as u8,
                    ((b as u32 * au + 127) / 255) as u8,
                    a,
                ];
                for y in 0..h {
                    let row_ptr = unsafe { v.base_ptr.add(y * v.stride_bytes).cast::<[u8; 4]>() };
                    for x in 0..w {
                        unsafe {
                            ptr::write(row_ptr.add(x), pm);
                        }
                    }
                }
            },
            PixelFormat::Rgba8888Straight => {
                let px = [r, g, b, a];
                for y in 0..h {
                    let row_ptr = unsafe { v.base_ptr.add(y * v.stride_bytes).cast::<[u8; 4]>() };
                    for x in 0..w {
                        unsafe {
                            ptr::write(row_ptr.add(x), px);
                        }
                    }
                }
            },
            PixelFormat::Alpha8 => {
                for y in 0..h {
                    let row_ptr = unsafe { v.base_ptr.add(y * v.stride_bytes) };
                    unsafe {
                        ptr::write_bytes(row_ptr, a, v.row_bytes);
                    }
                }
            },
        }
        VaStatus::Ok
    }

    /// Invokes `f` on a 1-row [`Surface`] covering ONLY `[x0 .. x0 + span_w)` on row `y`.
    ///
    /// For `Rgba8888Straight`, converts only the active `[x0 .. x0 + span_w)` slice to
    /// premultiplied space before blending and unpremultiplies that exact span afterward,
    /// leaving all untouched pixels 100% unmodified.
    #[inline]
    fn with_clipped_span_surface(
        &mut self,
        y: u32,
        x: u32,
        len: u32,
        mut f: impl FnMut(&mut dyn Surface, u32),
    ) {
        if y >= self.height || x >= self.width || len == 0 {
            return;
        }
        let max_len = self.width - x;
        let span_w = len.min(max_len);
        let span_wu = span_w as usize;
        let bpp = self.format.bytes_per_pixel();
        let byte_off = (y as usize) * self.stride_bytes + (x as usize) * bpp;
        let span_bytes = unsafe { slice::from_raw_parts_mut(self.base_ptr.add(byte_off), span_wu * bpp) };

        match self.format {
            PixelFormat::Rgb565Le => {
                if cfg!(target_endian = "little") {
                    let u16s =
                        unsafe { slice::from_raw_parts_mut(span_bytes.as_mut_ptr().cast::<u16>(), span_wu) };
                    if let Some(mut s) = Rgb565Surface::new(span_w, 1, u16s) {
                        f(&mut s, span_w);
                    }
                } else if let Some(mut s) =
                    Rgb565BytesSurface::new(span_w, 1, Rgb565ByteOrder::LittleEndian, span_bytes)
                {
                    f(&mut s, span_w);
                }
            },
            PixelFormat::Rgb565Be => {
                if let Some(mut s) =
                    Rgb565BytesSurface::new(span_w, 1, Rgb565ByteOrder::BigEndian, span_bytes)
                {
                    f(&mut s, span_w);
                }
            },
            PixelFormat::Rgba8888Premul => {
                if let Some(mut s) = Rgba8888Surface::new(span_w, 1, span_bytes) {
                    f(&mut s, span_w);
                }
            },
            PixelFormat::Rgba8888Straight => {
                premul_rgba_in_place(span_bytes);
                if let Some(mut s) = Rgba8888Surface::new(span_w, 1, span_bytes) {
                    f(&mut s, span_w);
                }
                unpremultiply_rgba_slice(span_bytes);
            },
            PixelFormat::Alpha8 => {
                if let Some(mut s) = Alpha8Surface::new(span_w, 1, span_bytes) {
                    f(&mut s, span_w);
                }
            },
        }
    }
}

#[inline(always)]
fn div255(x: u32) -> u8 {
    let t = x + 128;
    ((t + (t >> 8)) >> 8) as u8
}

impl Surface for CSurfaceMut<'_> {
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
        if len == 0 || y >= self.height || x >= self.width || div255((rgba[3] as u32) * (cov as u32)) == 0 {
            return;
        }
        // Fast exact path for opaque solid spans on Straight RGBA (zero premul/unpremul division).
        if self.format == PixelFormat::Rgba8888Straight && rgba[3] == 255 && cov == 255 {
            let span_wu = len.min(self.width - x) as usize;
            let byte_off = (y as usize) * self.stride_bytes + (x as usize) * 4;
            let span_bytes = unsafe { slice::from_raw_parts_mut(self.base_ptr.add(byte_off), span_wu * 4) };
            for slot in span_bytes.as_chunks_mut::<4>().0 {
                *slot = rgba;
            }
            return;
        }
        self.with_clipped_span_surface(y, x, len, |s, sw| {
            s.blend_solid_span(0, 0, sw, rgba, cov);
        });
    }

    #[inline]
    fn blend_rgba_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], cov: u8) {
        if cov == 0 || pixels.is_empty() || y >= self.height || x >= self.width {
            return;
        }
        let max_len = (self.width - x) as usize;
        let clipped = &pixels[..pixels.len().min(max_len)];
        if self.format == PixelFormat::Rgba8888Straight {
            // Skip pixels whose effective rounded alpha `div255(alpha * cov)` is zero so
            // untouched low-alpha background RGBA never undergoes premul/unpremul quantization.
            let cov_u = cov as u32;
            let mut i = 0usize;
            while i < clipped.len() {
                if div255((clipped[i][3] as u32) * cov_u) == 0 {
                    i += 1;
                    continue;
                }
                let start = i;
                while i < clipped.len() && div255((clipped[i][3] as u32) * cov_u) != 0 {
                    i += 1;
                }
                let sub = &clipped[start..i];
                self.with_clipped_span_surface(y, x + start as u32, sub.len() as u32, |s, _| {
                    s.blend_rgba_span(0, 0, sub, cov);
                });
            }
            return;
        }
        self.with_clipped_span_surface(y, x, clipped.len() as u32, |s, _| {
            s.blend_rgba_span(0, 0, clipped, cov);
        });
    }

    #[inline]
    fn blend_premul_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]]) {
        if pixels.is_empty() || y >= self.height || x >= self.width {
            return;
        }
        let max_len = (self.width - x) as usize;
        let clipped = &pixels[..pixels.len().min(max_len)];
        if self.format == PixelFormat::Rgba8888Straight {
            let mut i = 0usize;
            while i < clipped.len() {
                if clipped[i] == [0, 0, 0, 0] {
                    i += 1;
                    continue;
                }
                let start = i;
                while i < clipped.len() && clipped[i] != [0, 0, 0, 0] {
                    i += 1;
                }
                let sub = &clipped[start..i];
                self.with_clipped_span_surface(y, x + start as u32, sub.len() as u32, |s, _| {
                    s.blend_premul_span(0, 0, sub);
                });
            }
            return;
        }
        self.with_clipped_span_surface(y, x, clipped.len() as u32, |s, _| {
            s.blend_premul_span(0, 0, clipped);
        });
    }

    #[inline]
    fn blend_premul_mode_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], mode: IrBlendMode) {
        if pixels.is_empty() || y >= self.height || x >= self.width {
            return;
        }
        let max_len = (self.width - x) as usize;
        let clipped = &pixels[..pixels.len().min(max_len)];
        if self.format == PixelFormat::Rgba8888Straight {
            let mut i = 0usize;
            while i < clipped.len() {
                if clipped[i] == [0, 0, 0, 0] {
                    i += 1;
                    continue;
                }
                let start = i;
                while i < clipped.len() && clipped[i] != [0, 0, 0, 0] {
                    i += 1;
                }
                let sub = &clipped[start..i];
                self.with_clipped_span_surface(y, x + start as u32, sub.len() as u32, |s, _| {
                    s.blend_premul_mode_span(0, 0, sub, mode);
                });
            }
            return;
        }
        self.with_clipped_span_surface(y, x, clipped.len() as u32, |s, _| {
            s.blend_premul_mode_span(0, 0, clipped, mode);
        });
    }
}

/// # Safety
/// `surface` must point to a valid [`VaSurface`] with writable pixel memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_surface_clear(surface: *const VaSurface, r: u8, g: u8, b: u8, a: u8) -> VaStatus {
    if surface.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let desc = unsafe { &*surface };
    unsafe { CSurfaceMut::clear_raw(desc, r, g, b, a) }
}

#[unsafe(no_mangle)]
pub extern "C" fn va_rgb888_to_rgb565(r: u8, g: u8, b: u8) -> u16 {
    rgb888_to_rgb565(r, g, b)
}

/// # Safety
/// `out_rgb` must be non-null and valid for writes of 3 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rgb565_to_rgb888(rgb565: u16, out_rgb: *mut u8) {
    if out_rgb.is_null() {
        return;
    }
    let [r, g, b] = rgb565_to_rgb888(rgb565);
    unsafe {
        *out_rgb = r;
        *out_rgb.add(1) = g;
        *out_rgb.add(2) = b;
    }
}
