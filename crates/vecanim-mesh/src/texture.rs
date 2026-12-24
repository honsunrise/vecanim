//! `#![no_std]` zero-allocation texture view, UV sampling, and compact embedded pixel format helpers
//! (`Rgba8888`, `Rgb565A8`, `Indexed8Rgba`).

#[cfg(feature = "alloc")]
use alloc::vec::Vec;

use vecanim::rgb565_to_rgb888;
#[cfg(feature = "alloc")]
use vecanim::rgb888_to_rgb565;
#[cfg(feature = "alloc")]
use vecanim_ir::IrRigTexture;
use vecanim_ir::IrTextureFormat;

/// UV texture sampling filter for 2D triangle rasterization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextureFilter {
    /// Fast nearest-texel sampling (lowest CPU cost).
    Nearest = 0,
    /// Smooth 2x2 soft-border bilinear interpolation with adaptive 4-tap RGSS minification
    /// supersampling (default for desktop and WebAssembly).
    #[default]
    Bilinear = 1,
    /// Single-tap 2x2 soft-border bilinear interpolation without RGSS minification supersampling
    /// (balanced quality and speed for embedded MCUs).
    BilinearFast = 2,
}

/// Zero-allocation borrowed texture view usable in both `#![no_std]` ROM mode and `alloc` mode.
#[derive(Clone, Copy, Debug)]
pub struct TextureView<'a> {
    /// Texture width in pixels.
    pub width: u16,
    /// Texture height in pixels.
    pub height: u16,
    /// Pixel encoding format.
    pub format: IrTextureFormat,
    /// Optional RGBA palette (for `Indexed8Rgba`).
    pub palette: &'a [[u8; 4]],
    /// Raw pixel bytes.
    pub data: &'a [u8],
}

impl<'a> TextureView<'a> {
    /// Borrows an owned [`IrRigTexture`] as a [`TextureView`].
    #[cfg(feature = "alloc")]
    #[inline]
    pub fn from_ir(tex: &'a IrRigTexture) -> Self {
        Self {
            width: tex.width,
            height: tex.height,
            format: tex.format,
            palette: &tex.palette,
            data: &tex.data,
        }
    }
}

/// Fetches a single straight `RGBA8888` texel at `(x, y)` from `tex` (clamped to bounds).
#[inline]
pub fn fetch_texel(tex: TextureView<'_>, x: usize, y: usize) -> [u8; 4] {
    let w = tex.width as usize;
    let h = tex.height as usize;
    if w == 0 || h == 0 {
        return [0, 0, 0, 0];
    }
    let cx = x.min(w - 1);
    let cy = y.min(h - 1);
    let idx = cy * w + cx;
    match tex.format {
        IrTextureFormat::Rgba8888 => {
            let off = idx * 4;
            if off + 4 <= tex.data.len() {
                [
                    tex.data[off],
                    tex.data[off + 1],
                    tex.data[off + 2],
                    tex.data[off + 3],
                ]
            } else {
                [0, 0, 0, 0]
            }
        },
        IrTextureFormat::Rgb565A8 => {
            let px_count = w * h;
            let a_off = px_count * 2 + idx;
            if a_off < tex.data.len() {
                let a = tex.data[a_off];
                if a == 0 {
                    return [0, 0, 0, 0];
                }
                let c_off = idx * 2;
                let rgb565 = u16::from_le_bytes([tex.data[c_off], tex.data[c_off + 1]]);
                let [r, g, b] = rgb565_to_rgb888(rgb565);
                [r, g, b, a]
            } else {
                [0, 0, 0, 0]
            }
        },
        IrTextureFormat::Indexed8Rgba => {
            if let Some(&pal_idx) = tex.data.get(idx) {
                tex.palette.get(pal_idx as usize).copied().unwrap_or([0, 0, 0, 0])
            } else {
                [0, 0, 0, 0]
            }
        },
    }
}

/// Fetches a single straight `RGBA8888` texel at signed `(x, y)` returning transparent `[0, 0, 0, 0]`
/// when outside `[0..width) x [0..height)` (true `GL_CLAMP_TO_BORDER`).
#[inline]
fn fetch_texel_border(tex: TextureView<'_>, x: i32, y: i32) -> [u8; 4] {
    if x < 0 || y < 0 || x >= tex.width as i32 || y >= tex.height as i32 {
        return [0, 0, 0, 0];
    }
    fetch_texel(tex, x as usize, y as usize)
}

/// Fetches only the alpha channel at signed `(x, y)` with transparent border `0`.
#[inline]
fn fetch_alpha_border(tex: TextureView<'_>, x: i32, y: i32) -> u8 {
    if x < 0 || y < 0 || x >= tex.width as i32 || y >= tex.height as i32 {
        return 0;
    }
    let w = tex.width as usize;
    let h = tex.height as usize;
    let idx = (y as usize) * w + (x as usize);
    match tex.format {
        IrTextureFormat::Rgba8888 => tex.data.get(idx * 4 + 3).copied().unwrap_or(0),
        IrTextureFormat::Rgb565A8 => tex.data.get(w * h * 2 + idx).copied().unwrap_or(0),
        IrTextureFormat::Indexed8Rgba => tex
            .data
            .get(idx)
            .and_then(|&p| tex.palette.get(p as usize))
            .map_or(0, |c| c[3]),
    }
}

#[inline]
fn floor_i32(v: f32) -> i32 {
    let i = v as i32;
    if (i as f32) > v { i - 1 } else { i }
}

/// Samples `tex` at normalized `(u, v)` in `0.0..=1.0` returning straight `RGBA8888`.
///
/// Uses true transparent-border (`GL_CLAMP_TO_BORDER`) interpolation so bilinear filtering
/// smoothly anti-aliases UV boundaries instead of producing a hard 1-bit cutoff.
#[inline]
pub fn sample_texture(tex: TextureView<'_>, u: f32, v: f32, filter: TextureFilter) -> [u8; 4] {
    let w = tex.width as usize;
    let h = tex.height as usize;
    if w == 0 || h == 0 {
        return [0, 0, 0, 0];
    }
    match filter {
        TextureFilter::Nearest => {
            if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                return [0, 0, 0, 0];
            }
            let x = ((u * w as f32) as usize).min(w - 1);
            let y = ((v * h as f32) as usize).min(h - 1);
            fetch_texel(tex, x, y)
        },
        TextureFilter::Bilinear | TextureFilter::BilinearFast => {
            let fx = u * (w as f32) - 0.5;
            let fy = v * (h as f32) - 0.5;
            if fx <= -1.0 || fy <= -1.0 || fx >= w as f32 || fy >= h as f32 {
                return [0, 0, 0, 0];
            }
            let x0 = floor_i32(fx);
            let y0 = floor_i32(fy);
            let tx = ((fx - x0 as f32) * 256.0) as u32;
            let ty = ((fy - y0 as f32) * 256.0) as u32;
            let itx = 256 - tx;
            let ity = 256 - ty;

            let c00 = fetch_texel_border(tex, x0, y0);
            let c10 = fetch_texel_border(tex, x0 + 1, y0);
            let c01 = fetch_texel_border(tex, x0, y0 + 1);
            let c11 = fetch_texel_border(tex, x0 + 1, y0 + 1);

            let w00 = itx * ity;
            let w10 = tx * ity;
            let w01 = itx * ty;
            let w11 = tx * ty;

            // Interpolate premultiplied RGB to prevent dark fringe bleeding around transparent edges.
            let a_sum = c00[3] as u32 * w00 + c10[3] as u32 * w10 + c01[3] as u32 * w01 + c11[3] as u32 * w11;
            let out_a = ((a_sum + 32768) >> 16).min(255) as u8;
            if out_a == 0 {
                return [0, 0, 0, 0];
            }

            let interp_ch = |ch: usize| -> u8 {
                let num = (c00[ch] as u32 * c00[3] as u32) * w00
                    + (c10[ch] as u32 * c10[3] as u32) * w10
                    + (c01[ch] as u32 * c01[3] as u32) * w01
                    + (c11[ch] as u32 * c11[3] as u32) * w11;
                let denom = a_sum.max(1);
                ((num + denom / 2) / denom).min(255) as u8
            };
            [interp_ch(0), interp_ch(1), interp_ch(2), out_a]
        },
    }
}

/// Fast alpha-only soft-border bilinear sampling for anti-aliased mesh clip masks.
#[inline]
pub fn sample_texture_alpha_bilinear(tex: TextureView<'_>, u: f32, v: f32) -> u8 {
    let w = tex.width as usize;
    let h = tex.height as usize;
    if w == 0 || h == 0 {
        return 0;
    }
    let fx = u * (w as f32) - 0.5;
    let fy = v * (h as f32) - 0.5;
    sample_alpha_bilinear_texel_coords(tex, fx, fy)
}

/// Fast alpha-only soft-border bilinear sampling in pre-scaled texel space (`fx = u * w - 0.5`).
#[inline(always)]
pub(crate) fn sample_alpha_bilinear_texel_coords(tex: TextureView<'_>, fx: f32, fy: f32) -> u8 {
    let w = tex.width as i32;
    let h = tex.height as i32;
    if fx <= -1.0 || fy <= -1.0 || fx >= w as f32 || fy >= h as f32 {
        return 0;
    }
    let x0 = floor_i32(fx);
    let y0 = floor_i32(fy);
    let tx = ((fx - x0 as f32) * 256.0) as u32;
    let ty = ((fy - y0 as f32) * 256.0) as u32;
    let itx = 256 - tx;
    let ity = 256 - ty;

    // Fast in-bounds path for Rgb565A8 (contiguous alpha plane, zero bounds branches).
    if x0 >= 0 && y0 >= 0 && x0 + 1 < w && y0 + 1 < h {
        let wu = w as usize;
        let idx = (y0 as usize) * wu + (x0 as usize);
        let (a00, a10, a01, a11) = match tex.format {
            IrTextureFormat::Rgb565A8 => {
                let base = wu * (h as usize) * 2;
                let d = tex.data;
                if base + idx + wu + 1 < d.len() {
                    (
                        d[base + idx] as u32,
                        d[base + idx + 1] as u32,
                        d[base + idx + wu] as u32,
                        d[base + idx + wu + 1] as u32,
                    )
                } else {
                    (0, 0, 0, 0)
                }
            },
            IrTextureFormat::Rgba8888 => {
                let d = tex.data;
                let o0 = idx * 4;
                let o1 = (idx + wu) * 4;
                if o1 + 7 < d.len() {
                    (d[o0 + 3] as u32, d[o0 + 7] as u32, d[o1 + 3] as u32, d[o1 + 7] as u32)
                } else {
                    (0, 0, 0, 0)
                }
            },
            IrTextureFormat::Indexed8Rgba => (
                fetch_alpha_border(tex, x0, y0) as u32,
                fetch_alpha_border(tex, x0 + 1, y0) as u32,
                fetch_alpha_border(tex, x0, y0 + 1) as u32,
                fetch_alpha_border(tex, x0 + 1, y0 + 1) as u32,
            ),
        };
        if (a00 | a10 | a01 | a11) == 0 {
            return 0;
        }
        let a_sum = a00 * (itx * ity) + a10 * (tx * ity) + a01 * (itx * ty) + a11 * (tx * ty);
        return ((a_sum + 32768) >> 16).min(255) as u8;
    }

    let a00 = fetch_alpha_border(tex, x0, y0) as u32;
    let a10 = fetch_alpha_border(tex, x0 + 1, y0) as u32;
    let a01 = fetch_alpha_border(tex, x0, y0 + 1) as u32;
    let a11 = fetch_alpha_border(tex, x0 + 1, y0 + 1) as u32;
    if (a00 | a10 | a01 | a11) == 0 {
        return 0;
    }
    let a_sum = a00 * (itx * ity) + a10 * (tx * ity) + a01 * (itx * ty) + a11 * (tx * ty);
    ((a_sum + 32768) >> 16).min(255) as u8
}

#[inline(always)]
fn div255_u32(x: u32) -> u8 {
    let t = x + 128;
    ((t + (t >> 8)) >> 8) as u8
}

/// Zero-division soft-border bilinear sampling directly returning **premultiplied** `RGBA8888`
/// from pre-scaled texel coordinates (`fx = u * w - 0.5`, `fy = v * h - 0.5`).
///
/// Rejects fully transparent 2x2 texel neighborhoods using only alpha loads before unpacking
/// any RGB565 color channels, eliminating all integer divisions from the hot pixel loop.
#[inline(always)]
pub(crate) fn sample_premul_bilinear_texel_coords(tex: TextureView<'_>, fx: f32, fy: f32) -> [u8; 4] {
    let w = tex.width as i32;
    let h = tex.height as i32;
    if fx <= -1.0 || fy <= -1.0 || fx >= w as f32 || fy >= h as f32 {
        return [0, 0, 0, 0];
    }
    let x0 = floor_i32(fx);
    let y0 = floor_i32(fy);
    let tx = ((fx - x0 as f32) * 256.0) as u32;
    let ty = ((fy - y0 as f32) * 256.0) as u32;
    let itx = 256 - tx;
    let ity = 256 - ty;
    let w00 = itx * ity;
    let w10 = tx * ity;
    let w01 = itx * ty;
    let w11 = tx * ty;

    // Fast in-bounds path (98% of pixels): check alpha first, unpack RGB only for non-zero alphas.
    if x0 >= 0 && y0 >= 0 && x0 + 1 < w && y0 + 1 < h {
        let wu = w as usize;
        let idx = (y0 as usize) * wu + (x0 as usize);
        match tex.format {
            IrTextureFormat::Rgb565A8 => {
                let d = tex.data;
                let a_base = wu * (h as usize) * 2;
                if a_base + idx + wu + 1 >= d.len() {
                    return [0, 0, 0, 0];
                }
                let a00 = d[a_base + idx] as u32;
                let a10 = d[a_base + idx + 1] as u32;
                let a01 = d[a_base + idx + wu] as u32;
                let a11 = d[a_base + idx + wu + 1] as u32;
                if (a00 | a10 | a01 | a11) == 0 {
                    return [0, 0, 0, 0];
                }
                let a_sum = a00 * w00 + a10 * w10 + a01 * w01 + a11 * w11;
                let out_a = ((a_sum + 32768) >> 16).min(255) as u8;
                if out_a == 0 {
                    return [0, 0, 0, 0];
                }
                let mut r_acc = 0u32;
                let mut g_acc = 0u32;
                let mut b_acc = 0u32;
                if a00 != 0 {
                    let c = rgb565_to_rgb888(u16::from_le_bytes([d[idx * 2], d[idx * 2 + 1]]));
                    let f = a00 * w00;
                    r_acc += c[0] as u32 * f;
                    g_acc += c[1] as u32 * f;
                    b_acc += c[2] as u32 * f;
                }
                if a10 != 0 {
                    let o = (idx + 1) * 2;
                    let c = rgb565_to_rgb888(u16::from_le_bytes([d[o], d[o + 1]]));
                    let f = a10 * w10;
                    r_acc += c[0] as u32 * f;
                    g_acc += c[1] as u32 * f;
                    b_acc += c[2] as u32 * f;
                }
                if a01 != 0 {
                    let o = (idx + wu) * 2;
                    let c = rgb565_to_rgb888(u16::from_le_bytes([d[o], d[o + 1]]));
                    let f = a01 * w01;
                    r_acc += c[0] as u32 * f;
                    g_acc += c[1] as u32 * f;
                    b_acc += c[2] as u32 * f;
                }
                if a11 != 0 {
                    let o = (idx + wu + 1) * 2;
                    let c = rgb565_to_rgb888(u16::from_le_bytes([d[o], d[o + 1]]));
                    let f = a11 * w11;
                    r_acc += c[0] as u32 * f;
                    g_acc += c[1] as u32 * f;
                    b_acc += c[2] as u32 * f;
                }
                // `r_acc` is `sum(R_i * A_i * w_i)` where `sum(w_i) == 65536`; dividing by 65536*255
                // gives exact premultiplied 8-bit `R_pm <= out_a` with zero divisions!
                return [
                    div255_u32((r_acc + 32768) >> 16).min(out_a),
                    div255_u32((g_acc + 32768) >> 16).min(out_a),
                    div255_u32((b_acc + 32768) >> 16).min(out_a),
                    out_a,
                ];
            },
            IrTextureFormat::Rgba8888 => {
                let d = tex.data;
                let o00 = idx * 4;
                let o10 = o00 + 4;
                let o01 = (idx + wu) * 4;
                let o11 = o01 + 4;
                if o11 + 3 >= d.len() {
                    return [0, 0, 0, 0];
                }
                let a00 = d[o00 + 3] as u32;
                let a10 = d[o10 + 3] as u32;
                let a01 = d[o01 + 3] as u32;
                let a11 = d[o11 + 3] as u32;
                if (a00 | a10 | a01 | a11) == 0 {
                    return [0, 0, 0, 0];
                }
                let a_sum = a00 * w00 + a10 * w10 + a01 * w01 + a11 * w11;
                let out_a = ((a_sum + 32768) >> 16).min(255) as u8;
                if out_a == 0 {
                    return [0, 0, 0, 0];
                }
                let f00 = a00 * w00;
                let f10 = a10 * w10;
                let f01 = a01 * w01;
                let f11 = a11 * w11;
                let r_acc =
                    d[o00] as u32 * f00 + d[o10] as u32 * f10 + d[o01] as u32 * f01 + d[o11] as u32 * f11;
                let g_acc = d[o00 + 1] as u32 * f00
                    + d[o10 + 1] as u32 * f10
                    + d[o01 + 1] as u32 * f01
                    + d[o11 + 1] as u32 * f11;
                let b_acc = d[o00 + 2] as u32 * f00
                    + d[o10 + 2] as u32 * f10
                    + d[o01 + 2] as u32 * f01
                    + d[o11 + 2] as u32 * f11;
                return [
                    div255_u32((r_acc + 32768) >> 16).min(out_a),
                    div255_u32((g_acc + 32768) >> 16).min(out_a),
                    div255_u32((b_acc + 32768) >> 16).min(out_a),
                    out_a,
                ];
            },
            IrTextureFormat::Indexed8Rgba => {},
        }
    }

    // Border or Indexed8 fallback (still zero-division premultiplied).
    let c00 = fetch_texel_border(tex, x0, y0);
    let c10 = fetch_texel_border(tex, x0 + 1, y0);
    let c01 = fetch_texel_border(tex, x0, y0 + 1);
    let c11 = fetch_texel_border(tex, x0 + 1, y0 + 1);
    let a00 = c00[3] as u32;
    let a10 = c10[3] as u32;
    let a01 = c01[3] as u32;
    let a11 = c11[3] as u32;
    if (a00 | a10 | a01 | a11) == 0 {
        return [0, 0, 0, 0];
    }
    let a_sum = a00 * w00 + a10 * w10 + a01 * w01 + a11 * w11;
    let out_a = ((a_sum + 32768) >> 16).min(255) as u8;
    if out_a == 0 {
        return [0, 0, 0, 0];
    }
    let f00 = a00 * w00;
    let f10 = a10 * w10;
    let f01 = a01 * w01;
    let f11 = a11 * w11;
    let r_acc = c00[0] as u32 * f00 + c10[0] as u32 * f10 + c01[0] as u32 * f01 + c11[0] as u32 * f11;
    let g_acc = c00[1] as u32 * f00 + c10[1] as u32 * f10 + c01[1] as u32 * f01 + c11[1] as u32 * f11;
    let b_acc = c00[2] as u32 * f00 + c10[2] as u32 * f10 + c01[2] as u32 * f01 + c11[2] as u32 * f11;
    [
        div255_u32((r_acc + 32768) >> 16).min(out_a),
        div255_u32((g_acc + 32768) >> 16).min(out_a),
        div255_u32((b_acc + 32768) >> 16).min(out_a),
        out_a,
    ]
}

/// Zero-division 16.16 fixed-point nearest-texel sampling returning premultiplied `RGBA8888`.
#[inline(always)]
pub(crate) fn sample_premul_nearest_q16(
    tex: TextureView<'_>,
    tx_q16: i32,
    ty_q16: i32,
    max_x_q16: i32,
    max_y_q16: i32,
) -> [u8; 4] {
    if (tx_q16 as u32) > (max_x_q16 as u32) || (ty_q16 as u32) > (max_y_q16 as u32) {
        return [0, 0, 0, 0];
    }
    let w = tex.width as usize;
    let h = tex.height as usize;
    let x = ((tx_q16 >> 16) as usize).min(w - 1);
    let y = ((ty_q16 >> 16) as usize).min(h - 1);
    let idx = y * w + x;
    let c = match tex.format {
        IrTextureFormat::Rgb565A8 => {
            let a_off = w * h * 2 + idx;
            let Some(&a) = tex.data.get(a_off) else {
                return [0, 0, 0, 0];
            };
            if a == 0 {
                return [0, 0, 0, 0];
            }
            let c_off = idx * 2;
            let rgb565 = u16::from_le_bytes([tex.data[c_off], tex.data[c_off + 1]]);
            let [r, g, b] = rgb565_to_rgb888(rgb565);
            [r, g, b, a]
        },
        IrTextureFormat::Rgba8888 => {
            let off = idx * 4;
            if off + 4 <= tex.data.len() {
                let a = tex.data[off + 3];
                if a == 0 {
                    return [0, 0, 0, 0];
                }
                [tex.data[off], tex.data[off + 1], tex.data[off + 2], a]
            } else {
                return [0, 0, 0, 0];
            }
        },
        IrTextureFormat::Indexed8Rgba => {
            let Some(&pal_idx) = tex.data.get(idx) else {
                return [0, 0, 0, 0];
            };
            let c = tex.palette.get(pal_idx as usize).copied().unwrap_or([0, 0, 0, 0]);
            if c[3] == 0 {
                return [0, 0, 0, 0];
            }
            c
        },
    };
    let a = c[3];
    if a == 255 {
        return c;
    }
    let au = a as u32;
    [
        div255_u32(c[0] as u32 * au),
        div255_u32(c[1] as u32 * au),
        div255_u32(c[2] as u32 * au),
        a,
    ]
}

/// 16.16 fixed-point nearest-texel alpha-only sampling for fast embedded clip masks.
#[inline(always)]
pub(crate) fn sample_alpha_nearest_q16(
    tex: TextureView<'_>,
    tx_q16: i32,
    ty_q16: i32,
    max_x_q16: i32,
    max_y_q16: i32,
) -> u8 {
    if (tx_q16 as u32) > (max_x_q16 as u32) || (ty_q16 as u32) > (max_y_q16 as u32) {
        return 0;
    }
    let w = tex.width as usize;
    let h = tex.height as usize;
    let x = ((tx_q16 >> 16) as usize).min(w - 1);
    let y = ((ty_q16 >> 16) as usize).min(h - 1);
    let idx = y * w + x;
    match tex.format {
        IrTextureFormat::Rgb565A8 => tex.data.get(w * h * 2 + idx).copied().unwrap_or(0),
        IrTextureFormat::Rgba8888 => tex.data.get(idx * 4 + 3).copied().unwrap_or(0),
        IrTextureFormat::Indexed8Rgba => tex
            .data
            .get(idx)
            .and_then(|&p| tex.palette.get(p as usize))
            .map_or(0, |c| c[3]),
    }
}

/// Encodes straight `RGBA8888` pixels into `IrTextureFormat::Rgb565A8` planar layout
/// (`width * height * 2` bytes RGB565 LE followed by `width * height` bytes A8).
#[cfg(feature = "alloc")]
pub fn encode_rgb565a8(rgba: &[u8], width: u16, height: u16) -> Vec<u8> {
    let px = (width as usize) * (height as usize);
    let mut out = Vec::with_capacity(px * 3);
    for chunk in rgba.as_chunks::<4>().0.iter().take(px) {
        let c = rgb888_to_rgb565(chunk[0], chunk[1], chunk[2]);
        out.extend_from_slice(&c.to_le_bytes());
    }
    for chunk in rgba.as_chunks::<4>().0.iter().take(px) {
        out.push(chunk[3]);
    }
    out
}
