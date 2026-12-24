//! Ahead-of-time compilers for rigged 2D interactive puppets stored inside `VA01` (`.va`, payload tag 2):
//! - **Route A (`compile_vector_rig`)**: compiles named SVG layers + Rig JSON into a pure-vector
//!   parameterized puppet (`IrRigNodeKind::VectorRef`).
//! - **Route B (`compile_inochi2d_inp`)**: compiles standard open-source **Inochi2D `.inp`/`.inx`**
//!   puppet containers (`TRNSRTS\0` header, JSON node/param/physics tree, `TEX_SECT` PNG/TGA textures)
//!   into compact `VA01` binaries with optional MCU texture downsampling, `Rgb565A8`/`Indexed8Rgba`
//!   quantization, and LZ4 compression.

use std::collections::HashMap;
use std::io::Cursor;

use serde::Deserialize;
use serde_json::Value;

use vecanim_ir::{
    AssetFlags, BlockCompression, CodecConfig, CompiledAsset, DEFAULT_GOP_SIZE, IDENTITY_TRANSFORM,
    IrBindingTarget, IrBindingValues, IrBlendMode, IrGroup, IrInterpMode, IrNode, IrPaint, IrPayload,
    IrPhysicsMapMode, IrPhysicsModel, IrRigBinding, IrRigMaskMode, IrRigMaskRef, IrRigMesh, IrRigNode,
    IrRigNodeKind, IrRigParam, IrRigPhysics, IrRigScene, IrRigTexture, IrScene, IrTextureFormat, IrWarpGrid,
    MAX_NODES, MAX_RIG_TEXTURES, MAX_TREE_DEPTH, PathCodec,
};
use vecanim_rig::EvaluatedRig;

use crate::CompileError;
use crate::svg_lower::compile_svg_preserve_colors;

/// How Inochi2D `.inp`/`.inx` input texture alpha should be interpreted during compilation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InochiAlphaMode {
    /// Detect premultiplied Inochi Creator textures automatically while leaving dark straight-alpha
    /// textures untouched (requires bright opaque interior pixels before unpremultiplying).
    #[default]
    Auto,
    /// Always unpremultiply input textures from premultiplied RGBA to straight RGBA.
    Premultiplied,
    /// Treat input textures as already straight RGBA (skip unpremultiplication).
    Straight,
}

/// Options controlling rigged puppet compilation (`Route A` and `Route B`).
#[derive(Clone, Copy, Debug)]
pub struct RigCompileOptions {
    /// Optional maximum texture width/height (in pixels). Textures larger than this are
    /// proportionally downsampled using premultiplied area-box filtering (ideal for MCUs).
    pub max_texture_dim: Option<u16>,
    /// Target texture pixel format stored in the `.va` binary (`Rgba8888`, `Rgb565A8`, `Indexed8Rgba`).
    pub texture_format: IrTextureFormat,
    /// When `true`, encodes the `.va` file with `BlockCompression::Lz4` to LZ4-compress textures.
    pub lz4_compress: bool,
    /// Optional explicit `[x, y, width, height]` viewBox overriding auto-computed bounds.
    pub view_box_override: Option<[f32; 4]>,
    /// Input alpha interpretation for Inochi2D `.inp`/`.inx` textures.
    pub alpha_mode: InochiAlphaMode,
    /// When `true` and `view_box_override` is set, strips non-mask-source meshes and textures
    /// that remain strictly outside the portrait viewBox across parameter extremes.
    pub cull_outside_viewbox: bool,
}

impl Default for RigCompileOptions {
    fn default() -> Self {
        Self {
            max_texture_dim: None,
            texture_format: IrTextureFormat::Rgba8888,
            lz4_compress: true,
            view_box_override: None,
            alpha_mode: InochiAlphaMode::Auto,
            cull_outside_viewbox: false,
        }
    }
}

impl RigCompileOptions {
    /// Preset targeting embedded microcontrollers (`256px` max texture, `Rgb565A8`, LZ4 compressed).
    pub const fn embedded() -> Self {
        Self {
            max_texture_dim: Some(256),
            texture_format: IrTextureFormat::Rgb565A8,
            lz4_compress: true,
            view_box_override: None,
            alpha_mode: InochiAlphaMode::Auto,
            cull_outside_viewbox: false,
        }
    }
}

// ── Texture decoding, resizing, and encoding helpers ─────────────────────────

/// Encodes straight `RGBA8888` pixels into a standard lossless PNG byte vector.
pub fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, CompileError> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc
            .write_header()
            .map_err(|e| CompileError::InvalidRig(format!("png header: {e}")))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| CompileError::InvalidRig(format!("png write: {e}")))?;
    }
    Ok(out)
}

fn decode_png_rgba(bytes: &[u8]) -> Result<(u16, u16, Vec<u8>), CompileError> {
    let mut dec = png::Decoder::new(Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec
        .read_info()
        .map_err(|e| CompileError::InvalidRig(format!("invalid PNG texture: {e}")))?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| CompileError::InvalidRig("PNG texture buffer overflow".into()))?;
    let mut raw = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut raw)
        .map_err(|e| CompileError::InvalidRig(format!("PNG decode failed: {e}")))?;
    let w = u16::try_from(info.width).map_err(|_| CompileError::InvalidRig("PNG width > 65535".into()))?;
    let h = u16::try_from(info.height).map_err(|_| CompileError::InvalidRig("PNG height > 65535".into()))?;
    let px_count = (w as usize) * (h as usize);
    let src = &raw[..info.buffer_size()];

    let rgba = match info.color_type {
        png::ColorType::Rgba => src[..px_count * 4].to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(px_count * 4);
            for c in src.as_chunks::<3>().0.iter().take(px_count) {
                out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
            out
        },
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(px_count * 4);
            for c in src.as_chunks::<2>().0.iter().take(px_count) {
                out.extend_from_slice(&[c[0], c[0], c[0], c[1]]);
            }
            out
        },
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(px_count * 4);
            for &g in src.iter().take(px_count) {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        },
        other => {
            return Err(CompileError::InvalidRig(format!("unsupported PNG color type: {other:?}")));
        },
    };
    Ok((w, h, rgba))
}

fn decode_tga_rgba(bytes: &[u8]) -> Result<(u16, u16, Vec<u8>), CompileError> {
    if bytes.len() < 18 {
        return Err(CompileError::InvalidRig("TGA header too short".into()));
    }
    let id_len = bytes[0] as usize;
    let color_map_type = bytes[1];
    let image_type = bytes[2];
    let cm_len = u16::from_le_bytes([bytes[5], bytes[6]]) as usize;
    let cm_entry_bits = bytes[7] as usize;
    let width = u16::from_le_bytes([bytes[12], bytes[13]]);
    let height = u16::from_le_bytes([bytes[14], bytes[15]]);
    let bpp = bytes[16];
    let desc = bytes[17];
    let top_origin = (desc & 0x20) != 0;

    if color_map_type != 0 || (image_type != 2 && image_type != 10) || (bpp != 24 && bpp != 32) {
        return Err(CompileError::InvalidRig(format!(
            "unsupported TGA format (type={image_type}, bpp={bpp})"
        )));
    }
    let bytes_per_px = (bpp / 8) as usize;
    let mut pos = 18 + id_len + cm_len * cm_entry_bits.div_ceil(8);
    let px_count = (width as usize) * (height as usize);
    let mut raw = Vec::with_capacity(px_count * 4);

    if image_type == 2 {
        let need = px_count * bytes_per_px;
        if pos + need > bytes.len() {
            return Err(CompileError::InvalidRig("TGA pixel data truncated".into()));
        }
        for c in bytes[pos..pos + need].chunks_exact(bytes_per_px) {
            let a = if bytes_per_px == 4 { c[3] } else { 255 };
            raw.extend_from_slice(&[c[2], c[1], c[0], a]);
        }
    } else {
        while raw.len() < px_count * 4 {
            if pos >= bytes.len() {
                return Err(CompileError::InvalidRig("TGA RLE stream truncated".into()));
            }
            let hdr = bytes[pos];
            pos += 1;
            let count = ((hdr & 0x7F) as usize) + 1;
            if (hdr & 0x80) != 0 {
                if pos + bytes_per_px > bytes.len() {
                    return Err(CompileError::InvalidRig("TGA RLE packet truncated".into()));
                }
                let p = &bytes[pos..pos + bytes_per_px];
                pos += bytes_per_px;
                let a = if bytes_per_px == 4 { p[3] } else { 255 };
                for _ in 0..count {
                    raw.extend_from_slice(&[p[2], p[1], p[0], a]);
                }
            } else {
                let need = count * bytes_per_px;
                if pos + need > bytes.len() {
                    return Err(CompileError::InvalidRig("TGA raw packet truncated".into()));
                }
                for p in bytes[pos..pos + need].chunks_exact(bytes_per_px) {
                    let a = if bytes_per_px == 4 { p[3] } else { 255 };
                    raw.extend_from_slice(&[p[2], p[1], p[0], a]);
                }
                pos += need;
            }
        }
        raw.truncate(px_count * 4);
    }

    if !top_origin {
        let row_bytes = (width as usize) * 4;
        let mut flipped = vec![0u8; raw.len()];
        for y in 0..(height as usize) {
            let src_y = (height as usize) - 1 - y;
            flipped[y * row_bytes..(y + 1) * row_bytes]
                .copy_from_slice(&raw[src_y * row_bytes..(src_y + 1) * row_bytes]);
        }
        raw = flipped;
    }

    Ok((width, height, raw))
}

fn resize_rgba_bilinear(src: &[u8], sw: u16, sh: u16, dw: u16, dh: u16) -> Vec<u8> {
    let sw_u = sw as usize;
    let sh_u = sh as usize;
    let dw_u = dw as usize;
    let dh_u = dh as usize;
    if dw_u == 0 || dh_u == 0 || sw_u == 0 || sh_u == 0 {
        return vec![0u8; dw_u * dh_u * 4];
    }
    let mut out = vec![0u8; dw_u * dh_u * 4];
    let sx_scale = sw_u as f32 / dw_u as f32;
    let sy_scale = sh_u as f32 / dh_u as f32;

    // Exact premultiplied area-box integration when downscaling (eliminates Nyquist aliasing
    // and broken thin anime outlines when shrinking 2048px Inochi2D textures to 128-256px).
    if dw_u < sw_u || dh_u < sh_u {
        for dy in 0..dh_u {
            let y_start = dy as f32 * sy_scale;
            let y_end = ((dy + 1) as f32 * sy_scale).min(sh_u as f32);
            let iy0 = (y_start.floor() as usize).min(sh_u - 1);
            let iy1 = ((y_end.ceil() as usize).max(iy0 + 1)).min(sh_u);

            for dx in 0..dw_u {
                let x_start = dx as f32 * sx_scale;
                let x_end = ((dx + 1) as f32 * sx_scale).min(sw_u as f32);
                let ix0 = (x_start.floor() as usize).min(sw_u - 1);
                let ix1 = ((x_end.ceil() as usize).max(ix0 + 1)).min(sw_u);

                let mut r_sum = 0.0f64;
                let mut g_sum = 0.0f64;
                let mut b_sum = 0.0f64;
                let mut a_sum = 0.0f64;
                let mut area_sum = 0.0f64;

                for sy in iy0..iy1 {
                    let wy = ((sy + 1) as f32).min(y_end) - (sy as f32).max(y_start);
                    if wy <= 0.0 {
                        continue;
                    }
                    let row = sy * sw_u;
                    for sx in ix0..ix1 {
                        let wx = ((sx + 1) as f32).min(x_end) - (sx as f32).max(x_start);
                        if wx <= 0.0 {
                            continue;
                        }
                        let w = (wx * wy) as f64;
                        let off = (row + sx) * 4;
                        let a = src[off + 3] as f64;
                        let wa = w * a;
                        r_sum += src[off] as f64 * wa;
                        g_sum += src[off + 1] as f64 * wa;
                        b_sum += src[off + 2] as f64 * wa;
                        a_sum += wa;
                        area_sum += w;
                    }
                }

                let dst_off = (dy * dw_u + dx) * 4;
                if area_sum <= 1e-6 || a_sum <= 1e-3 {
                    out[dst_off..dst_off + 4].copy_from_slice(&[0, 0, 0, 0]);
                } else {
                    let out_a = (a_sum / area_sum).round().clamp(0.0, 255.0) as u8;
                    if out_a == 0 {
                        out[dst_off..dst_off + 4].copy_from_slice(&[0, 0, 0, 0]);
                    } else {
                        out[dst_off] = (r_sum / a_sum).round().clamp(0.0, 255.0) as u8;
                        out[dst_off + 1] = (g_sum / a_sum).round().clamp(0.0, 255.0) as u8;
                        out[dst_off + 2] = (b_sum / a_sum).round().clamp(0.0, 255.0) as u8;
                        out[dst_off + 3] = out_a;
                    }
                }
            }
        }
        return out;
    }

    for dy in 0..dh_u {
        let fy = ((dy as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, (sh_u - 1) as f32);
        let y0 = fy as usize;
        let y1 = (y0 + 1).min(sh_u - 1);
        let wy = fy - y0 as f32;
        for dx in 0..dw_u {
            let fx = ((dx as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, (sw_u - 1) as f32);
            let x0 = fx as usize;
            let x1 = (x0 + 1).min(sw_u - 1);
            let wx = fx - x0 as f32;

            let sample = |x: usize, y: usize| -> [f32; 4] {
                let off = (y * sw_u + x) * 4;
                let a = src[off + 3] as f32;
                [
                    src[off] as f32 * a,
                    src[off + 1] as f32 * a,
                    src[off + 2] as f32 * a,
                    a,
                ]
            };
            let c00 = sample(x0, y0);
            let c10 = sample(x1, y0);
            let c01 = sample(x0, y1);
            let c11 = sample(x1, y1);
            let w00 = (1.0 - wx) * (1.0 - wy);
            let w10 = wx * (1.0 - wy);
            let w01 = (1.0 - wx) * wy;
            let w11 = wx * wy;

            let a = c00[3] * w00 + c10[3] * w10 + c01[3] * w01 + c11[3] * w11;
            let dst_off = (dy * dw_u + dx) * 4;
            if a <= 0.5 {
                out[dst_off..dst_off + 4].copy_from_slice(&[0, 0, 0, 0]);
            } else {
                let r = ((c00[0] * w00 + c10[0] * w10 + c01[0] * w01 + c11[0] * w11) / a)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let g = ((c00[1] * w00 + c10[1] * w10 + c01[1] * w01 + c11[1] * w11) / a)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let b = ((c00[2] * w00 + c10[2] * w10 + c01[2] * w01 + c11[2] * w11) / a)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                out[dst_off..dst_off + 4].copy_from_slice(&[r, g, b, a.round().clamp(0.0, 255.0) as u8]);
            }
        }
    }
    out
}

fn encode_indexed8(rgba: &[u8], width: u16, height: u16) -> (Vec<[u8; 4]>, Vec<u8>) {
    let px_count = (width as usize) * (height as usize);
    let mut has_transparent = false;
    let mut freq: HashMap<[u8; 4], u32> = HashMap::new();
    for c in rgba.as_chunks::<4>().0.iter().take(px_count) {
        if c[3] < 8 {
            has_transparent = true;
            continue;
        }
        // Quantize non-transparent pixels to 5-bit RGBA buckets so up to 255 dominant colors
        // capture gradients cleanly while index 0 stays reserved for full transparency.
        let key = [c[0] & 0xF8, c[1] & 0xF8, c[2] & 0xF8, c[3] & 0xF8];
        *freq.entry(key).or_insert(0) += 1;
    }
    let mut ranked: Vec<([u8; 4], u32)> = freq.into_iter().collect();
    ranked.sort_by_key(|a| std::cmp::Reverse(a.1));

    let max_opaque = if has_transparent { 255 } else { 256 };
    let mut palette: Vec<[u8; 4]> = Vec::with_capacity(max_opaque + usize::from(has_transparent));
    if has_transparent {
        palette.push([0, 0, 0, 0]);
    }
    palette.extend(ranked.into_iter().take(max_opaque).map(|(c, _)| c));
    if palette.is_empty() {
        palette.push([0, 0, 0, 0]);
        has_transparent = true;
    }

    // Precompute premultiplied RGBA for accurate perceptual distance matching.
    let premul_pal: Vec<[u32; 4]> = palette
        .iter()
        .map(|p| {
            let a = p[3] as u32;
            [
                (p[0] as u32 * a + 127) / 255,
                (p[1] as u32 * a + 127) / 255,
                (p[2] as u32 * a + 127) / 255,
                a,
            ]
        })
        .collect();

    let search_start = usize::from(has_transparent && palette.len() > 1);
    let mut data = Vec::with_capacity(px_count);
    for c in rgba.as_chunks::<4>().0.iter().take(px_count) {
        if c[3] < 8 && has_transparent {
            data.push(0);
            continue;
        }
        let ca = c[3] as u32;
        let cr = (c[0] as u32 * ca + 127) / 255;
        let cg = (c[1] as u32 * ca + 127) / 255;
        let cb = (c[2] as u32 * ca + 127) / 255;
        let mut best_i = search_start as u8;
        let mut best_d = u32::MAX;
        for (i, p) in premul_pal.iter().enumerate().skip(search_start) {
            let dr = cr.abs_diff(p[0]);
            let dg = cg.abs_diff(p[1]);
            let db = cb.abs_diff(p[2]);
            let da = ca.abs_diff(p[3]);
            let d = dr * dr + dg * dg + db * db + da * da * 2;
            if d < best_d {
                best_d = d;
                best_i = i as u8;
                if d == 0 {
                    break;
                }
            }
        }
        data.push(best_i);
    }
    (palette, data)
}

/// Unpremultiplies Inochi2D premultiplied-alpha textures back to straight RGBA so downsampling
/// and bilinear texture sampling never double-premultiply semi-transparent highlights or edges.
///
/// In [`InochiAlphaMode::Auto`] mode, requires opaque interior pixels to contain bright channels
/// (`max(r, g, b) >= 120`) in addition to the premultiplied upper bound (`r, g, b <= a + 1`) so
/// straight-alpha dark outlines or shadow layers (e.g. `[64, 32, 16, 128]`) are never corrupted.
fn unpremultiply_inochi_texture(rgba: &mut [u8], mode: InochiAlphaMode) {
    match mode {
        InochiAlphaMode::Straight => return,
        InochiAlphaMode::Premultiplied => {},
        InochiAlphaMode::Auto => {
            let mut semi_count = 0usize;
            let mut premul_valid = 0usize;
            let mut has_bright_opaque = false;
            for px in rgba.as_chunks::<4>().0 {
                let a = px[3];
                if a >= 251 {
                    if px[0].max(px[1]).max(px[2]) >= 120 {
                        has_bright_opaque = true;
                    }
                } else if (4..=250).contains(&a) {
                    semi_count += 1;
                    let lim = a.saturating_add(1);
                    if px[0] <= lim && px[1] <= lim && px[2] <= lim {
                        premul_valid += 1;
                    }
                }
            }
            if !has_bright_opaque || semi_count == 0 || premul_valid * 100 < semi_count * 98 {
                return;
            }
        },
    }
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3] as u32;
        if a > 0 && a < 255 {
            let half = a / 2;
            px[0] = ((px[0] as u32 * 255 + half) / a).min(255) as u8;
            px[1] = ((px[1] as u32 * 255 + half) / a).min(255) as u8;
            px[2] = ((px[2] as u32 * 255 + half) / a).min(255) as u8;
        }
    }
}

fn prepare_texture(rgba: Vec<u8>, width: u16, height: u16, opts: RigCompileOptions) -> IrRigTexture {
    let (w, h, pixels) = if let Some(max_dim) = opts.max_texture_dim
        && (width > max_dim || height > max_dim)
        && max_dim > 0
    {
        let scale = (max_dim as f32 / width as f32).min(max_dim as f32 / height as f32);
        let nw = ((width as f32 * scale).round() as u16).max(1);
        let nh = ((height as f32 * scale).round() as u16).max(1);
        (nw, nh, resize_rgba_bilinear(&rgba, width, height, nw, nh))
    } else {
        (width, height, rgba)
    };

    match opts.texture_format {
        IrTextureFormat::Rgba8888 => IrRigTexture {
            width: w,
            height: h,
            format: IrTextureFormat::Rgba8888,
            palette: Vec::new(),
            data: pixels,
        },
        IrTextureFormat::Rgb565A8 => IrRigTexture {
            width: w,
            height: h,
            format: IrTextureFormat::Rgb565A8,
            palette: Vec::new(),
            data: vecanim_mesh::encode_rgb565a8(&pixels, w, h),
        },
        IrTextureFormat::Indexed8Rgba => {
            let (palette, data) = encode_indexed8(&pixels, w, h);
            IrRigTexture {
                width: w,
                height: h,
                format: IrTextureFormat::Indexed8Rgba,
                palette,
                data,
            }
        },
    }
}

// ── Route B: Standard Inochi2D `.inp` / `.inx` Compiler ──────────────────────

const INP_MAGIC: &[u8; 8] = b"TRNSRTS\0";
const TEX_SECT_MAGIC: &[u8; 8] = b"TEX_SECT";

/// Packs an Inochi2D JSON payload and PNG texture byte slices into a standard binary `.inp` container.
pub fn pack_inochi2d_inp(json: &str, png_textures: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(INP_MAGIC);
    out.extend_from_slice(&(json.len() as u32).to_be_bytes());
    out.extend_from_slice(json.as_bytes());
    out.extend_from_slice(TEX_SECT_MAGIC);
    out.extend_from_slice(&(png_textures.len() as u32).to_be_bytes());
    for tex in png_textures {
        out.extend_from_slice(&(tex.len() as u32).to_be_bytes());
        out.push(0); // 0 = PNG
        out.extend_from_slice(tex);
    }
    out
}

fn read_be_u32(bytes: &[u8], pos: &mut usize) -> Result<u32, CompileError> {
    let end = pos
        .checked_add(4)
        .ok_or_else(|| CompileError::InvalidRig("INP offset overflow".into()))?;
    if end > bytes.len() {
        return Err(CompileError::InvalidRig("INP unexpected EOF".into()));
    }
    let v = u32::from_be_bytes([bytes[*pos], bytes[*pos + 1], bytes[*pos + 2], bytes[*pos + 3]]);
    *pos = end;
    Ok(v)
}

/// Compiles a standard Inochi2D `.inp` / `.inx` binary puppet into a [`CompiledAsset`]
/// (`VA01` payload tag 2, `IrPayload::Rigged`).
pub fn compile_inochi2d_inp(bytes: &[u8], opts: RigCompileOptions) -> Result<CompiledAsset, CompileError> {
    if bytes.len() < 12 || &bytes[..8] != INP_MAGIC {
        return Err(CompileError::InvalidRig(
            "invalid Inochi2D container: missing TRNSRTS\\0 magic".into(),
        ));
    }
    let mut pos = 8usize;
    let json_len = read_be_u32(bytes, &mut pos)? as usize;
    let json_end = pos
        .checked_add(json_len)
        .ok_or_else(|| CompileError::InvalidRig("INP JSON length overflow".into()))?;
    if json_end > bytes.len() {
        return Err(CompileError::InvalidRig("INP JSON payload truncated".into()));
    }
    let json_str = std::str::from_utf8(&bytes[pos..json_end])
        .map_err(|e| CompileError::InvalidRig(format!("INP invalid UTF-8 JSON: {e}")))?;
    pos = json_end;

    // Decode TEX_SECT textures.
    let mut textures = Vec::new();
    if pos + 12 <= bytes.len() && &bytes[pos..pos + 8] == TEX_SECT_MAGIC {
        pos += 8;
        let tex_count = read_be_u32(bytes, &mut pos)? as usize;
        if tex_count > MAX_RIG_TEXTURES {
            return Err(CompileError::InvalidRig(format!(
                "INP texture count {tex_count} exceeds limit {MAX_RIG_TEXTURES}"
            )));
        }
        textures.reserve(tex_count.min((bytes.len() - pos) / 5));
        for ti in 0..tex_count {
            let tlen = read_be_u32(bytes, &mut pos)? as usize;
            if pos >= bytes.len() {
                return Err(CompileError::InvalidRig("INP texture encoding byte missing".into()));
            }
            let enc_type = bytes[pos];
            pos += 1;
            let tend = pos
                .checked_add(tlen)
                .ok_or_else(|| CompileError::InvalidRig("INP texture len overflow".into()))?;
            if tend > bytes.len() {
                return Err(CompileError::InvalidRig("INP texture blob truncated".into()));
            }
            let blob = &bytes[pos..tend];
            pos = tend;
            let (tw, th, mut rgba) = match enc_type {
                0 => decode_png_rgba(blob)?,
                1 => decode_tga_rgba(blob)?,
                2 => {
                    return Err(CompileError::InvalidRig(format!(
                        "INP texture #{ti} uses BC7 compression; export PNG or TGA instead"
                    )));
                },
                other => {
                    return Err(CompileError::InvalidRig(format!(
                        "unknown INP texture encoding type {other}"
                    )));
                },
            };
            unpremultiply_inochi_texture(&mut rgba, opts.alpha_mode);
            textures.push(prepare_texture(rgba, tw, th, opts));
        }
    }

    let root_val: Value = serde_json::from_str(json_str)
        .map_err(|e| CompileError::InvalidRig(format!("INP JSON parse error: {e}")))?;
    let name = root_val
        .get("meta")
        .and_then(|m| m.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("Inochi2D Puppet")
        .to_owned();

    // 1. Flatten Inochi2D recursive node tree into `IrRigNode` table.
    let mut nodes: Vec<IrRigNode> = Vec::new();
    let mut uuid_to_node_idx: HashMap<u32, u32> = HashMap::new();
    let mut deferred_masks: Vec<(usize, Vec<(u32, IrRigMaskMode)>)> = Vec::new();
    let mut deferred_physics: Vec<RawInochiPhysics> = Vec::new();

    if let Some(root_node) = root_val.get("nodes") {
        collect_inochi_node(
            root_node,
            None,
            textures.len(),
            0,
            &mut nodes,
            &mut uuid_to_node_idx,
            &mut deferred_masks,
            &mut deferred_physics,
        )?;
    }

    // Resolve deferred mask UUID references into node indices.
    for (node_i, raw_masks) in deferred_masks {
        for (src_uuid, mode) in raw_masks {
            if let Some(&src_idx) = uuid_to_node_idx.get(&src_uuid) {
                nodes[node_i].masks.push(IrRigMaskRef {
                    source_node: src_idx,
                    mode,
                });
            }
        }
    }

    // 2. Parse Inochi2D `param` definitions & bindings.
    let mut params: Vec<IrRigParam> = Vec::new();
    let mut uuid_to_param_idx: HashMap<u32, u32> = HashMap::new();
    if let Some(arr) = root_val.get("param").and_then(Value::as_array) {
        for pv in arr {
            let pid = pv.get("uuid").and_then(Value::as_u64).unwrap_or(0) as u32;
            let pname = pv
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Param")
                .to_owned();
            let is_2d = pv.get("is_vec2").and_then(Value::as_bool).unwrap_or(false);
            let raw_min = read_vec2_f32(pv.get("min"), [-1.0, -1.0]);
            let raw_max = read_vec2_f32(pv.get("max"), [1.0, 1.0]);
            let raw_def = read_vec2_f32(pv.get("defaults"), [0.0, 0.0]);
            let norm_axis = |lo: f32, hi: f32, d: f32| -> (f32, f32, f32) {
                let a = if lo.is_finite() { lo } else { -1.0 };
                let b = if hi.is_finite() { hi } else { 1.0 };
                let (mn, mx) = if a <= b { (a, b) } else { (b, a) };
                let df = if d.is_finite() { d.clamp(mn, mx) } else { mn };
                (mn, mx, df)
            };
            let (min0, max0, def0) = norm_axis(raw_min[0], raw_max[0], raw_def[0]);
            let (min1, max1, def1) = if is_2d {
                norm_axis(raw_min[1], raw_max[1], raw_def[1])
            } else {
                (0.0, 0.0, 0.0)
            };
            let min = [min0, min1];
            let max = [max0, max1];
            let default = [def0, def1];

            let (axis_x, axis_y) = parse_inochi_axis_points(pv.get("axis_points"), is_2d);
            let nx = axis_x.len();
            let ny = axis_y.len();

            let mut bindings = Vec::new();
            if let Some(b_arr) = pv.get("bindings").and_then(Value::as_array) {
                for bv in b_arr {
                    let target_uuid = bv.get("node").and_then(Value::as_u64).unwrap_or(0) as u32;
                    let Some(&target_node) = uuid_to_node_idx.get(&target_uuid) else {
                        continue;
                    };
                    let param_name = bv.get("param_name").and_then(Value::as_str).unwrap_or("");
                    let Some((target, additive)) = map_inochi_binding_target(param_name) else {
                        continue;
                    };
                    let interpolate = match bv
                        .get("interpolate_mode")
                        .and_then(Value::as_str)
                        .unwrap_or("Linear")
                    {
                        "Cubic" | "Bicubic" => IrInterpMode::Cubic,
                        "Nearest" => IrInterpMode::Nearest,
                        _ => IrInterpMode::Linear,
                    };
                    let Some(values) =
                        parse_inochi_binding_values(bv.get("values"), bv.get("isSet"), target, nx, ny, is_2d)
                    else {
                        continue;
                    };
                    bindings.push(IrRigBinding {
                        target_node,
                        target,
                        interpolate,
                        additive,
                        values,
                    });
                }
            }

            let p_idx = params.len() as u32;
            uuid_to_param_idx.insert(pid, p_idx);
            params.push(IrRigParam {
                id: pid,
                name: pname,
                is_2d,
                min,
                max,
                default,
                axis_x,
                axis_y,
                bindings,
            });
        }
    }

    // 3. Resolve `SimplePhysics` nodes into `IrRigPhysics`.
    let mut physics = Vec::new();
    for raw_ph in deferred_physics {
        let Some(&out_param) = uuid_to_param_idx.get(&raw_ph.param_uuid) else {
            continue;
        };
        physics.push(IrRigPhysics {
            model: raw_ph.model,
            map_mode: raw_ph.map_mode,
            driver_node: raw_ph.driver_node,
            output_param: out_param,
            output_axis: raw_ph.output_axis,
            gravity: raw_ph.gravity,
            length: raw_ph.length,
            frequency: raw_ph.frequency,
            angle_damping: raw_ph.angle_damping,
            length_damping: raw_ph.length_damping,
            output_scale: raw_ph.output_scale,
        });
    }

    let mut rig = IrRigScene {
        name,
        vector_scene: None,
        textures,
        nodes,
        params,
        physics,
    };
    rig.validate()
        .map_err(|e| CompileError::InvalidRig(format!("INP rig validation failed: {e:?}")))?;

    let view_box = opts.view_box_override.unwrap_or_else(|| compute_rig_bounds(&rig));

    if opts.cull_outside_viewbox && opts.view_box_override.is_some() {
        cull_rig_meshes_outside_viewbox(&mut rig, view_box);
        rig.validate()
            .map_err(|e| CompileError::InvalidRig(format!("INP culled rig validation failed: {e:?}")))?;
    }

    Ok(CompiledAsset {
        flags: AssetFlags(AssetFlags::RIGGED | AssetFlags::ANIMATED | AssetFlags::NEEDS_RASTER),
        view_box,
        width: Some(view_box[2]),
        height: Some(view_box[3]),
        anim: None,
        payload: IrPayload::Rigged(Box::new(rig)),
    })
}

/// Compiles an Inochi2D `.inp` / `.inx` container directly into `VA01 v5` `.va` bytes.
pub fn compile_inochi2d_inp_to_bytes(bytes: &[u8], opts: RigCompileOptions) -> Result<Vec<u8>, CompileError> {
    let asset = compile_inochi2d_inp(bytes, opts)?;
    let codec = if opts.lz4_compress {
        CodecConfig {
            path_codec: PathCodec::RawF32,
            block: BlockCompression::Lz4,
            quant_shift: 0,
        }
    } else {
        CodecConfig::RAW
    };
    Ok(asset.encode_with_codec(codec, DEFAULT_GOP_SIZE))
}

struct RawInochiPhysics {
    model: IrPhysicsModel,
    map_mode: IrPhysicsMapMode,
    driver_node: u32,
    param_uuid: u32,
    output_axis: u8,
    gravity: f32,
    length: f32,
    frequency: f32,
    angle_damping: f32,
    length_damping: f32,
    output_scale: [f32; 2],
}

#[allow(clippy::too_many_arguments)]
fn collect_inochi_node(
    v: &Value,
    parent: Option<u32>,
    tex_count: usize,
    depth: u8,
    nodes: &mut Vec<IrRigNode>,
    uuid_map: &mut HashMap<u32, u32>,
    deferred_masks: &mut Vec<(usize, Vec<(u32, IrRigMaskMode)>)>,
    deferred_physics: &mut Vec<RawInochiPhysics>,
) -> Result<(), CompileError> {
    if depth > MAX_TREE_DEPTH {
        return Err(CompileError::InvalidRig("INP node hierarchy exceeds maximum depth".into()));
    }
    if nodes.len() >= MAX_NODES {
        return Err(CompileError::InvalidRig(format!("INP node count exceeds limit {MAX_NODES}")));
    }
    let uuid = v.get("uuid").and_then(Value::as_u64).unwrap_or(0) as u32;
    let name = v.get("name").and_then(Value::as_str).unwrap_or("Node").to_owned();
    let ntype = v.get("type").and_then(Value::as_str).unwrap_or("Node");
    let visible = v.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let z_sort = v.get("zsort").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let opacity = v.get("opacity").and_then(Value::as_f64).unwrap_or(1.0) as f32;
    let tint = read_vec3_f32(v.get("tint"), [1.0, 1.0, 1.0]);
    let screen_tint = read_vec3_f32(v.get("screenTint"), [0.0, 0.0, 0.0]);
    let blend_mode = match v.get("blend_mode").and_then(Value::as_str).unwrap_or("Normal") {
        "Multiply" => IrBlendMode::Multiply,
        "LinearDodge" | "Additive" | "Add" => IrBlendMode::Additive,
        "Screen" => IrBlendMode::Screen,
        "ClipToLower" | "SourceAtop" => IrBlendMode::ClipToLower,
        _ => IrBlendMode::Normal,
    };

    let (translation, rotation, scale) = if let Some(tr) = v.get("transform") {
        let trans = read_vec2_f32(tr.get("trans"), [0.0, 0.0]);
        let rot_z = tr
            .get("rot")
            .and_then(Value::as_array)
            .and_then(|a| a.get(2))
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as f32;
        let sc = read_vec2_f32(tr.get("scale"), [1.0, 1.0]);
        (trans, rot_z, sc)
    } else {
        ([0.0, 0.0], 0.0, [1.0, 1.0])
    };

    let my_idx = nodes.len() as u32;
    uuid_map.insert(uuid, my_idx);

    if ntype == "SimplePhysics" {
        let param_uuid = v.get("param").and_then(Value::as_u64).unwrap_or(0) as u32;
        let model = match v.get("model_type").and_then(Value::as_str).unwrap_or("Pendulum") {
            "SpringPendulum" => IrPhysicsModel::SpringPendulum,
            _ => IrPhysicsModel::Pendulum,
        };
        let (map_mode, output_axis) = match v.get("map_mode").and_then(Value::as_str).unwrap_or("AngleLength")
        {
            "XY" => (IrPhysicsMapMode::Xy, 2),
            "Length" => (IrPhysicsMapMode::AngleLength, 1),
            "Angle" => (IrPhysicsMapMode::AngleLength, 0),
            _ => (IrPhysicsMapMode::AngleLength, 2),
        };
        deferred_physics.push(RawInochiPhysics {
            model,
            map_mode,
            // Use the SimplePhysics node's own world position as anchor so local offset under a
            // rotating parent produces real secondary-motion impulse.
            driver_node: my_idx,
            param_uuid,
            output_axis,
            gravity: v.get("gravity").and_then(Value::as_f64).unwrap_or(9.8) as f32,
            length: v.get("length").and_then(Value::as_f64).unwrap_or(100.0) as f32,
            frequency: v.get("frequency").and_then(Value::as_f64).unwrap_or(1.2) as f32,
            angle_damping: v.get("angle_damping").and_then(Value::as_f64).unwrap_or(0.5) as f32,
            length_damping: v.get("length_damping").and_then(Value::as_f64).unwrap_or(0.5) as f32,
            output_scale: read_vec2_f32(v.get("output_scale"), [1.0, 1.0]),
        });
    }

    let kind = if (ntype == "Part" || ntype == "Mask")
        && let Some(mesh_val) = v.get("mesh")
        && let Some(mesh) = parse_inochi_mesh(mesh_val, v.get("textures"), tex_count)
    {
        IrRigNodeKind::Mesh(mesh)
    } else if ntype == "Composite" {
        IrRigNodeKind::Composite
    } else {
        IrRigNodeKind::Transform
    };

    let mut raw_masks = Vec::new();
    if let Some(m_arr) = v.get("masks").and_then(Value::as_array) {
        for mv in m_arr {
            if let Some(src) = mv.get("source").and_then(Value::as_u64) {
                let mode = match mv.get("mode").and_then(Value::as_str).unwrap_or("Mask") {
                    "DodgeMask" => IrRigMaskMode::DodgeMask,
                    _ => IrRigMaskMode::Mask,
                };
                raw_masks.push((src as u32, mode));
            }
        }
    }
    if !raw_masks.is_empty() {
        deferred_masks.push((my_idx as usize, raw_masks));
    }

    nodes.push(IrRigNode {
        id: uuid,
        name,
        parent,
        translation,
        rotation,
        scale,
        z_sort,
        opacity,
        visible,
        blend_mode,
        tint,
        screen_tint,
        masks: Vec::new(),
        kind,
    });

    if let Some(children) = v.get("children").and_then(Value::as_array) {
        for ch in children {
            collect_inochi_node(
                ch,
                Some(my_idx),
                tex_count,
                depth + 1,
                nodes,
                uuid_map,
                deferred_masks,
                deferred_physics,
            )?;
        }
    }
    Ok(())
}

fn parse_inochi_mesh(mesh_val: &Value, textures_val: Option<&Value>, tex_count: usize) -> Option<IrRigMesh> {
    let verts_flat = mesh_val.get("verts")?.as_array()?;
    let uvs_flat = mesh_val.get("uvs")?.as_array()?;
    let idx_arr = mesh_val.get("indices")?.as_array()?;
    let origin = read_vec2_f32(mesh_val.get("origin"), [0.0, 0.0]);

    let tex_id = textures_val
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    if tex_id >= tex_count {
        return None;
    }

    let v_count = (verts_flat.len() / 2).min(uvs_flat.len() / 2);
    if v_count < 3 {
        return None;
    }
    let mut verts = Vec::with_capacity(v_count);
    let mut uvs = Vec::with_capacity(v_count);
    for i in 0..v_count {
        let vx = verts_flat[i * 2].as_f64().unwrap_or(0.0) as f32;
        let vy = verts_flat[i * 2 + 1].as_f64().unwrap_or(0.0) as f32;
        let u = uvs_flat[i * 2].as_f64().unwrap_or(0.0) as f32;
        let v = uvs_flat[i * 2 + 1].as_f64().unwrap_or(0.0) as f32;
        verts.push([vx, vy]);
        uvs.push([u, v]);
    }
    let mut indices = Vec::with_capacity(idx_arr.len());
    for tri in idx_arr.as_chunks::<3>().0 {
        let (Some(i0), Some(i1), Some(i2)) = (tri[0].as_u64(), tri[1].as_u64(), tri[2].as_u64()) else {
            continue;
        };
        if (i0 as usize) < v_count && (i1 as usize) < v_count && (i2 as usize) < v_count {
            indices.push(i0 as u16);
            indices.push(i1 as u16);
            indices.push(i2 as u16);
        }
    }
    if indices.is_empty() {
        return None;
    }
    Some(IrRigMesh {
        texture_id: tex_id as u16,
        origin,
        verts,
        uvs,
        indices,
    })
}

fn read_vec2_f32(v: Option<&Value>, fallback: [f32; 2]) -> [f32; 2] {
    let Some(a) = v.and_then(Value::as_array) else {
        return fallback;
    };
    [
        a.first()
            .and_then(Value::as_f64)
            .map_or(fallback[0], |x| x as f32),
        a.get(1).and_then(Value::as_f64).map_or(fallback[1], |x| x as f32),
    ]
}

fn read_vec3_f32(v: Option<&Value>, fallback: [f32; 3]) -> [f32; 3] {
    let Some(a) = v.and_then(Value::as_array) else {
        return fallback;
    };
    [
        a.first()
            .and_then(Value::as_f64)
            .map_or(fallback[0], |x| x as f32),
        a.get(1).and_then(Value::as_f64).map_or(fallback[1], |x| x as f32),
        a.get(2).and_then(Value::as_f64).map_or(fallback[2], |x| x as f32),
    ]
}

fn parse_inochi_axis_points(v: Option<&Value>, is_2d: bool) -> (Vec<f32>, Vec<f32>) {
    let mut ax = vec![0.0, 1.0];
    let mut ay = if is_2d { vec![0.0, 1.0] } else { vec![0.0] };
    if let Some(outer) = v.and_then(Value::as_array) {
        if let Some(x_arr) = outer.first().and_then(Value::as_array)
            && !x_arr.is_empty()
        {
            ax = x_arr.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect();
        }
        if is_2d
            && let Some(y_arr) = outer.get(1).and_then(Value::as_array)
            && !y_arr.is_empty()
        {
            ay = y_arr.iter().map(|y| y.as_f64().unwrap_or(0.0) as f32).collect();
        }
    }
    (ax, ay)
}

fn map_inochi_binding_target(name: &str) -> Option<(IrBindingTarget, bool)> {
    match name {
        "transform.t.x" => Some((IrBindingTarget::TransformTx, true)),
        "transform.t.y" => Some((IrBindingTarget::TransformTy, true)),
        "transform.r.z" => Some((IrBindingTarget::TransformRotZ, true)),
        "transform.s.x" => Some((IrBindingTarget::TransformSx, false)),
        "transform.s.y" => Some((IrBindingTarget::TransformSy, false)),
        "zSort" => Some((IrBindingTarget::ZSort, true)),
        "opacity" => Some((IrBindingTarget::Opacity, false)),
        "deform" => Some((IrBindingTarget::Deform, true)),
        _ => None,
    }
}

fn parse_inochi_binding_values(
    v: Option<&Value>,
    is_set_val: Option<&Value>,
    target: IrBindingTarget,
    nx: usize,
    ny: usize,
    is_2d: bool,
) -> Option<IrBindingValues> {
    let arr = v?.as_array()?;
    let cell_count = nx * ny;

    // Parse optional Inochi2D `isSet` sparse keypoint mask (`[nx][ny]` bool grid).
    let mut is_set = vec![true; cell_count];
    if let Some(set_outer) = is_set_val.and_then(Value::as_array) {
        is_set.fill(false);
        for (ix, x_slot) in set_outer.iter().enumerate().take(nx) {
            if let Some(y_arr) = x_slot.as_array() {
                for (iy, bv) in y_arr.iter().enumerate().take(ny) {
                    is_set[iy * nx + ix] = bv.as_bool().unwrap_or(false);
                }
            } else if !is_2d {
                is_set[ix] = x_slot.as_bool().unwrap_or(false);
            }
        }
    }

    match target {
        IrBindingTarget::Deform => {
            let mut cells = vec![Vec::new(); cell_count];
            for (ix, x_slot) in arr.iter().enumerate().take(nx) {
                if is_2d {
                    if let Some(y_arr) = x_slot.as_array() {
                        for (iy, cell_val) in y_arr.iter().enumerate().take(ny) {
                            let pts = parse_deform_point_list(cell_val);
                            if !pts.is_empty() {
                                cells[iy * nx + ix] = pts;
                            }
                        }
                    }
                } else {
                    // Inochi2D stores 1D bindings as `[nx][1][verts][2]` or `[nx][verts][2]`.
                    let cell_val = x_slot
                        .as_array()
                        .map(|a| {
                            if a.len() == 1
                                && a[0]
                                    .as_array()
                                    .is_some_and(|inner| inner.first().is_some_and(Value::is_array))
                            {
                                &a[0]
                            } else {
                                x_slot
                            }
                        })
                        .unwrap_or(x_slot);
                    let pts = parse_deform_point_list(cell_val);
                    if !pts.is_empty() {
                        cells[ix] = pts;
                    }
                }
            }
            if cells.iter().all(Vec::is_empty) {
                None
            } else {
                Some(IrBindingValues::Deform(cells))
            }
        },
        _ => {
            let default_v = match target {
                IrBindingTarget::TransformSx | IrBindingTarget::TransformSy | IrBindingTarget::Opacity => 1.0,
                _ => 0.0,
            };
            let mut vals = vec![default_v; cell_count];
            let mut populated = vec![false; cell_count];
            for (ix, x_slot) in arr.iter().enumerate().take(nx) {
                if let Some(y_arr) = x_slot.as_array() {
                    for (iy, sv) in y_arr.iter().enumerate().take(ny) {
                        if let Some(num) = sv.as_f64() {
                            vals[iy * nx + ix] = num as f32;
                            populated[iy * nx + ix] = true;
                        }
                    }
                } else if !is_2d && let Some(num) = x_slot.as_f64() {
                    vals[ix] = num as f32;
                    populated[ix] = true;
                }
            }
            // Only fill genuinely missing/null cells (Inochi Creator already pre-interpolates
            // non-null `values` cells even where `isSet == false`).
            if populated.iter().any(|&p| p) && populated.iter().any(|&p| !p) {
                let src = vals.clone();
                for iy in 0..ny {
                    for ix in 0..nx {
                        let idx = iy * nx + ix;
                        if populated[idx] {
                            continue;
                        }
                        let mut best_d = usize::MAX;
                        let mut best_v = default_v;
                        for sy in 0..ny {
                            for sx in 0..nx {
                                let sidx = sy * nx + sx;
                                if !populated[sidx] {
                                    continue;
                                }
                                let dx = ix.abs_diff(sx);
                                let dy = iy.abs_diff(sy);
                                let d = dx * dx + dy * dy;
                                if d < best_d {
                                    best_d = d;
                                    best_v = src[sidx];
                                }
                            }
                        }
                        vals[idx] = best_v;
                    }
                }
            }
            Some(IrBindingValues::Scalar(vals))
        },
    }
}

fn parse_deform_point_list(v: &Value) -> Vec<[f32; 2]> {
    let Some(arr) = v.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for pt in arr {
        if let Some(pair) = pt.as_array() {
            let x = pair.first().and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let y = pair.get(1).and_then(Value::as_f64).unwrap_or(0.0) as f32;
            out.push([x, y]);
        }
    }
    while out.last().is_some_and(|p| p[0] == 0.0 && p[1] == 0.0) {
        out.pop();
    }
    out
}

fn cull_rig_meshes_outside_viewbox(rig: &mut IrRigScene, vb: [f32; 4]) {
    let [vx, vy, vw, vh] = vb;
    if !(vw.is_finite() && vh.is_finite() && vw > 0.0 && vh > 0.0) {
        return;
    }
    let margin_x = vw * 0.06;
    let margin_y = vh * 0.06;
    let keep_x0 = vx - margin_x;
    let keep_y0 = vy - margin_y;
    let keep_x1 = vx + vw + margin_x;
    let keep_y1 = vy + vh + margin_y;

    let n = rig.nodes.len();
    let mut is_mask_src = vec![false; n];
    for node in &rig.nodes {
        for m in &node.masks {
            if let Some(slot) = is_mask_src.get_mut(m.source_node as usize) {
                *slot = true;
            }
        }
    }

    // Propagate mask-source protection recursively to all descendants of a Composite mask source.
    for _ in 0..MAX_TREE_DEPTH {
        let mut changed = false;
        for i in 0..n {
            if let Some(p) = rig.nodes[i].parent
                && (p as usize) < n
                && is_mask_src[p as usize]
                && !is_mask_src[i]
            {
                is_mask_src[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Sample extreme poses across interactive controller states + physics parameter extremes
    // so unused manual full-body translation parameters remain at their authored defaults.
    let mut is_phys_param = vec![false; rig.params.len()];
    for ph in &rig.physics {
        if let Some(slot) = is_phys_param.get_mut(ph.output_param as usize) {
            *slot = true;
        }
    }

    let mut rt = vecanim_rig::RigRuntime::new(rig);
    rt.physics_enabled = false;
    let mut eval = EvaluatedRig::new();
    let mut min_xs = vec![f32::INFINITY; n];
    let mut min_ys = vec![f32::INFINITY; n];
    let mut max_xs = vec![f32::NEG_INFINITY; n];
    let mut max_ys = vec![f32::NEG_INFINITY; n];

    let eval_mesh_bounds = |ev_rig: &EvaluatedRig, out: &mut [[f32; 4]]| {
        for (i, node) in rig.nodes.iter().enumerate() {
            out[i] = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
            if matches!(node.kind, IrRigNodeKind::Mesh(_))
                && let Some(ev) = ev_rig.nodes.get(i)
            {
                for &wp in &ev.world_points {
                    if wp[0].is_finite() && wp[1].is_finite() {
                        out[i][0] = out[i][0].min(wp[0]);
                        out[i][1] = out[i][1].min(wp[1]);
                        out[i][2] = out[i][2].max(wp[0]);
                        out[i][3] = out[i][3].max(wp[1]);
                    }
                }
            }
        }
    };

    let mut cur_bounds = vec![[0.0f32; 4]; n];
    let mut rest_bounds = vec![[0.0f32; 4]; n];
    rt.reset(rig);
    rt.eval_only(rig, &mut eval);
    eval_mesh_bounds(&eval, &mut rest_bounds);
    for (i, b) in rest_bounds.iter().enumerate() {
        min_xs[i] = min_xs[i].min(b[0]);
        min_ys[i] = min_ys[i].min(b[1]);
        max_xs[i] = max_xs[i].max(b[2]);
        max_ys[i] = max_ys[i].max(b[3]);
    }

    // 1. Sample every authored parameter across ALL of its axis breakpoints (plus midpoints for
    //    Cubic bindings) and accumulate conservative per-parameter Minkowski displacement bounds so
    //    interior keypoints, custom non-controller parameters, and multi-parameter combinations
    //    can never be falsely culled.
    let mut sum_neg_dx = vec![0.0f32; n];
    let mut sum_pos_dx = vec![0.0f32; n];
    let mut sum_neg_dy = vec![0.0f32; n];
    let mut sum_pos_dy = vec![0.0f32; n];
    let mut total_rot_rad = vec![0.0f32; n];
    let mut p_neg_dx = vec![0.0f32; n];
    let mut p_pos_dx = vec![0.0f32; n];
    let mut p_neg_dy = vec![0.0f32; n];
    let mut p_pos_dy = vec![0.0f32; n];
    let mut param_rot_exc = vec![0.0f32; n];

    for (pi, p) in rig.params.iter().enumerate() {
        if p.bindings.is_empty() {
            continue;
        }
        let has_cubic = p.bindings.iter().any(|b| b.interpolate == IrInterpMode::Cubic);
        let mut max_rot_span = 0.0f32;
        param_rot_exc.fill(0.0);
        for b in &p.bindings {
            if b.target == IrBindingTarget::TransformRotZ
                && let vecanim_ir::IrBindingValues::Scalar(vals) = &b.values
                && !vals.is_empty()
            {
                let mut r_min = f32::INFINITY;
                let mut r_max = f32::NEG_INFINITY;
                for &v in vals {
                    if v.is_finite() {
                        r_min = r_min.min(v);
                        r_max = r_max.max(v);
                    }
                }
                if r_min <= r_max {
                    let span = r_max - r_min;
                    max_rot_span = max_rot_span.max(span);
                    if let Some(node) = rig.nodes.get(b.target_node as usize) {
                        let exc = if b.additive {
                            (r_max - r_min).max(r_max.abs()).max(r_min.abs())
                        } else {
                            (r_max - node.rotation).abs().max((r_min - node.rotation).abs())
                        };
                        param_rot_exc[b.target_node as usize] += exc;
                    }
                }
            }
        }
        for (i, rot_slot) in total_rot_rad.iter_mut().enumerate() {
            let mut anc = Some(i);
            let mut depth = 0usize;
            let mut acc_rot = 0.0f32;
            while let Some(cur) = anc {
                if depth > n {
                    break;
                }
                acc_rot += param_rot_exc[cur];
                anc = rig.nodes[cur].parent.map(|p_idx| p_idx as usize);
                depth += 1;
            }
            *rot_slot += acc_rot;
        }

        let rot_substeps = if max_rot_span > 1e-4 {
            ((max_rot_span / (core::f32::consts::PI / 16.0)).ceil() as usize).clamp(16, 128)
        } else if has_cubic {
            2
        } else {
            1
        };
        let expand_samples = |axis: &[f32]| -> Vec<f32> {
            let mut s = Vec::with_capacity(axis.len() * rot_substeps);
            for (idx, &u) in axis.iter().enumerate() {
                let u0 = u.clamp(0.0, 1.0);
                s.push(u0);
                if rot_substeps > 1
                    && let Some(&next_u) = axis.get(idx + 1)
                {
                    let u1 = next_u.clamp(0.0, 1.0);
                    if (u1 - u0) > 1e-4 {
                        for step in 1..rot_substeps {
                            let frac = (step as f32) / (rot_substeps as f32);
                            s.push((u0 + (u1 - u0) * frac).clamp(0.0, 1.0));
                        }
                    }
                }
            }
            s
        };
        let xs = expand_samples(&p.axis_x);
        let ys = if p.is_2d {
            expand_samples(&p.axis_y)
        } else {
            vec![0.0]
        };

        p_neg_dx.fill(0.0);
        p_pos_dx.fill(0.0);
        p_neg_dy.fill(0.0);
        p_pos_dy.fill(0.0);

        rt.reset(rig);
        for &ux in &xs {
            let vx = p.min[0] + (p.max[0] - p.min[0]) * ux;
            for &uy in &ys {
                let vy = if p.is_2d {
                    p.min[1] + (p.max[1] - p.min[1]) * uy
                } else {
                    p.default[1]
                };
                rt.set_param(rig, pi, vx, vy);
                rt.eval_only(rig, &mut eval);
                eval_mesh_bounds(&eval, &mut cur_bounds);
                for i in 0..n {
                    let b = cur_bounds[i];
                    if b[0].is_finite() {
                        min_xs[i] = min_xs[i].min(b[0]);
                        min_ys[i] = min_ys[i].min(b[1]);
                        max_xs[i] = max_xs[i].max(b[2]);
                        max_ys[i] = max_ys[i].max(b[3]);
                        let rb = rest_bounds[i];
                        if rb[0].is_finite() {
                            p_neg_dx[i] = p_neg_dx[i].min(b[0] - rb[0]);
                            p_neg_dy[i] = p_neg_dy[i].min(b[1] - rb[1]);
                            p_pos_dx[i] = p_pos_dx[i].max(b[2] - rb[2]);
                            p_pos_dy[i] = p_pos_dy[i].max(b[3] - rb[3]);
                        }
                    }
                }
            }
        }

        let overshoot = if has_cubic { 1.15 } else { 1.02 };
        for i in 0..n {
            sum_neg_dx[i] += p_neg_dx[i] * overshoot;
            sum_pos_dx[i] += p_pos_dx[i] * overshoot;
            sum_neg_dy[i] += p_neg_dy[i] * overshoot;
            sum_pos_dy[i] += p_pos_dy[i] * overshoot;
        }
    }

    for i in 0..n {
        let rb = rest_bounds[i];
        if rb[0].is_finite() {
            let max_dx = sum_neg_dx[i].abs().max(sum_pos_dx[i].abs());
            let max_dy = sum_neg_dy[i].abs().max(sum_pos_dy[i].abs());
            let rot_couple = if total_rot_rad[i] > 1e-4 {
                2.0 * (total_rot_rad[i].min(core::f32::consts::PI) * 0.5).sin() * max_dx.hypot(max_dy)
            } else {
                0.0
            };
            min_xs[i] = min_xs[i].min(rb[0] + sum_neg_dx[i]) - rot_couple;
            min_ys[i] = min_ys[i].min(rb[1] + sum_neg_dy[i]) - rot_couple;
            max_xs[i] = max_xs[i].max(rb[2] + sum_pos_dx[i]) + rot_couple;
            max_ys[i] = max_ys[i].max(rb[3] + sum_pos_dy[i]) + rot_couple;
        }
    }

    // 2. Also sample combined multi-controller poses (non-linear rotation + translation composition).
    for (gx, gy, mouth, blink, breath, ph_mode) in [
        (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0i8),
        (-1.0, -1.0, 1.0, 0.0, -1.0, -1),
        (1.0, -1.0, 1.0, 1.0, 1.0, 1),
        (-1.0, 1.0, 0.0, 1.0, 1.0, -1),
        (1.0, 1.0, 1.0, 0.0, -1.0, 1),
    ] {
        rt.reset(rig);
        rt.controllers.blink.enabled = false;
        rt.controllers.breath.enabled = false;
        rt.controllers.set_gaze(gx, gy);
        rt.controllers.set_mouth(mouth);
        rt.controllers.set_blink(blink);
        rt.controllers.manual_breath = Some(breath);
        rt.snap_controllers_and_eval(rig, &mut eval);
        if ph_mode != 0 {
            let k = if ph_mode < 0 { -0.5f32 } else { 0.5f32 };
            for (pi, p) in rig.params.iter().enumerate() {
                if is_phys_param[pi] {
                    let span0 = (p.max[0] - p.min[0]) * 0.5;
                    let span1 = (p.max[1] - p.min[1]) * 0.5;
                    rt.set_param(rig, pi, p.default[0] + k * span0, p.default[1] + k * span1);
                }
            }
            rt.eval_only(rig, &mut eval);
        }
        eval_mesh_bounds(&eval, &mut cur_bounds);
        for (i, b) in cur_bounds.iter().enumerate() {
            if b[0].is_finite() {
                min_xs[i] = min_xs[i].min(b[0]);
                min_ys[i] = min_ys[i].min(b[1]);
                max_xs[i] = max_xs[i].max(b[2]);
                max_ys[i] = max_ys[i].max(b[3]);
            }
        }
    }

    let mut culled = vec![false; n];
    for i in 0..n {
        if is_mask_src[i] || !matches!(rig.nodes[i].kind, IrRigNodeKind::Mesh(_)) {
            continue;
        }
        let outside =
            max_xs[i] < keep_x0 || min_xs[i] > keep_x1 || max_ys[i] < keep_y0 || min_ys[i] > keep_y1;
        if outside {
            rig.nodes[i].kind = IrRigNodeKind::Transform;
            rig.nodes[i].masks.clear();
            culled[i] = true;
        }
    }

    if !culled.iter().any(|&c| c) {
        return;
    }

    // Drop vertex Deform bindings targeting culled lower-body nodes.
    for param in &mut rig.params {
        param.bindings.retain(|b| {
            !(b.target == IrBindingTarget::Deform
                && culled.get(b.target_node as usize).copied().unwrap_or(false))
        });
    }

    // Compact unreferenced textures and remap remaining `mesh.texture_id` indices.
    let mut tex_used = vec![false; rig.textures.len()];
    for node in &rig.nodes {
        if let IrRigNodeKind::Mesh(m) = &node.kind
            && let Some(u) = tex_used.get_mut(usize::from(m.texture_id))
        {
            *u = true;
        }
    }
    if tex_used.iter().any(|&u| !u) {
        let mut remap = vec![0u16; rig.textures.len()];
        let mut new_textures = Vec::new();
        for (old_id, tex) in core::mem::take(&mut rig.textures).into_iter().enumerate() {
            if tex_used[old_id] {
                remap[old_id] = new_textures.len() as u16;
                new_textures.push(tex);
            }
        }
        for node in &mut rig.nodes {
            if let IrRigNodeKind::Mesh(m) = &mut node.kind {
                m.texture_id = remap[usize::from(m.texture_id)];
            }
        }
        rig.textures = new_textures;
    }
}

fn compute_rig_bounds(rig: &IrRigScene) -> [f32; 4] {
    let defaults: Vec<[f32; 2]> = rig.params.iter().map(|p| p.default).collect();
    let mut eval = EvaluatedRig::new();
    eval.eval_from_params(rig, &defaults);

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for (i, n) in rig.nodes.iter().enumerate() {
        if matches!(n.kind, IrRigNodeKind::Mesh(_))
            && let Some(ev) = eval.nodes.get(i)
        {
            for &wp in &ev.world_points {
                if wp[0].is_finite() && wp[1].is_finite() {
                    min_x = min_x.min(wp[0]);
                    min_y = min_y.min(wp[1]);
                    max_x = max_x.max(wp[0]);
                    max_y = max_y.max(wp[1]);
                }
            }
        }
    }

    if !min_x.is_finite() || max_x <= min_x || max_y <= min_y {
        return [-128.0, -128.0, 256.0, 256.0];
    }
    let w = max_x - min_x;
    let h = max_y - min_y;
    let pad = w.max(h) * 0.08;
    [min_x - pad, min_y - pad, w + pad * 2.0, h + pad * 2.0]
}

// ── Route A: Layered SVG + Rig JSON Compiler ─────────────────────────────────

#[derive(Deserialize)]
struct VectorRigSpec {
    #[serde(default = "default_puppet_name")]
    name: String,
    nodes: Vec<VectorRigNodeSpec>,
    #[serde(default)]
    params: Vec<VectorRigParamSpec>,
    #[serde(default)]
    physics: Vec<VectorRigPhysicsSpec>,
}

fn default_puppet_name() -> String {
    "Vector Puppet".to_owned()
}

#[derive(Deserialize)]
struct VectorRigNodeSpec {
    name: String,
    #[serde(default)]
    parent: Option<String>,
    /// Optional SVG layer name (from `layers` argument) attached as `VectorRef`.
    #[serde(default)]
    layer: Option<String>,
    /// Optional 2D warp grid definition.
    #[serde(default)]
    warp: Option<VectorRigWarpSpec>,
    #[serde(default)]
    translation: [f32; 2],
    #[serde(default)]
    rotation: f32,
    #[serde(default = "default_scale")]
    scale: [f32; 2],
    #[serde(default)]
    z_sort: f32,
    #[serde(default = "default_one")]
    opacity: f32,
}

fn default_scale() -> [f32; 2] {
    [1.0, 1.0]
}

fn default_one() -> f32 {
    1.0
}

#[derive(Deserialize)]
struct VectorRigWarpSpec {
    cols: u8,
    rows: u8,
    bounds: [f32; 4],
    targets: Vec<String>,
}

#[derive(Deserialize)]
struct VectorRigParamSpec {
    name: String,
    #[serde(default)]
    is_2d: bool,
    #[serde(default = "default_min")]
    min: [f32; 2],
    #[serde(default = "default_max")]
    max: [f32; 2],
    #[serde(default)]
    default: [f32; 2],
    #[serde(default = "default_axis_x")]
    axis_x: Vec<f32>,
    #[serde(default)]
    axis_y: Vec<f32>,
    #[serde(default)]
    bindings: Vec<VectorRigBindingSpec>,
}

fn default_min() -> [f32; 2] {
    [-1.0, -1.0]
}
fn default_max() -> [f32; 2] {
    [1.0, 1.0]
}
fn default_axis_x() -> Vec<f32> {
    vec![0.0, 1.0]
}

#[derive(Deserialize)]
struct VectorRigBindingSpec {
    node: String,
    target: String,
    #[serde(default)]
    interpolate: Option<String>,
    #[serde(default)]
    additive: Option<bool>,
    #[serde(default)]
    scalars: Option<Vec<f32>>,
    #[serde(default)]
    deform: Option<Vec<Vec<[f32; 2]>>>,
}

#[derive(Deserialize)]
struct VectorRigPhysicsSpec {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    map_mode: Option<String>,
    driver_node: String,
    output_param: String,
    #[serde(default)]
    output_axis: u8,
    #[serde(default = "default_gravity")]
    gravity: f32,
    #[serde(default = "default_length")]
    length: f32,
    #[serde(default = "default_freq")]
    frequency: f32,
    #[serde(default = "default_damp")]
    angle_damping: f32,
    #[serde(default = "default_damp")]
    length_damping: f32,
    #[serde(default = "default_scale")]
    output_scale: [f32; 2],
}

fn default_gravity() -> f32 {
    9.8
}
fn default_length() -> f32 {
    48.0
}
fn default_freq() -> f32 {
    1.8
}
fn default_damp() -> f32 {
    0.45
}

/// Compiles named SVG layers plus a JSON rig specification into a pure-vector rigged `VA01`
/// [`CompiledAsset`] (`Route A`, `IrPayload::Rigged`).
pub fn compile_vector_rig(
    layers: &[(&str, &str)],
    view_box: [f32; 4],
    rig_json: &str,
    opts: RigCompileOptions,
) -> Result<CompiledAsset, CompileError> {
    let spec: VectorRigSpec = serde_json::from_str(rig_json)
        .map_err(|e| CompileError::InvalidRig(format!("vector rig JSON error: {e}")))?;

    // Compile each named SVG layer once and instantiate a dedicated root wrapper + cloned node
    // subtree for every `VectorRef` rig node so shared layers receive independent transforms,
    // opacities, draw ordering, and deformations without polluting `root_children` with unused layers.
    let mut compiled_layers: HashMap<&str, (IrScene, Option<(u16, u16)>)> =
        HashMap::with_capacity(layers.len());
    for &(lname, svg_src) in layers {
        let compiled = compile_svg_preserve_colors(svg_src)?;
        let IrPayload::Vector(sc) = compiled.payload else {
            return Err(CompileError::InvalidRig(format!("layer '{lname}' did not lower to Vector IR")));
        };
        compiled_layers.insert(lname, (sc, None));
    }

    let mut instance_layers: Vec<(&str, usize)> = Vec::new();
    for (ni, ns) in spec.nodes.iter().enumerate() {
        if ns.warp.is_none()
            && let Some(ref lname) = ns.layer
        {
            if !compiled_layers.contains_key(lname.as_str()) {
                return Err(CompileError::InvalidRig(format!(
                    "rig node '{}' references unknown layer '{lname}'",
                    ns.name
                )));
            }
            instance_layers.push((lname.as_str(), ni));
        }
    }

    let mut merged = IrScene {
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        nodes: Vec::new(),
        root_children: 0..0,
        static_pose_time_ms: None,
        static_overrides: Vec::new(),
        tracks: Vec::new(),
    };
    for _ in 0..instance_layers.len() {
        merged.nodes.push(IrNode::Group(IrGroup {
            transform: IDENTITY_TRANSFORM,
            opacity: 1.0,
            visible: true,
            clip_id: None,
            mask_id: None,
            children: 0..0,
        }));
    }
    merged.root_children = 0..(instance_layers.len() as u32);

    let mut node_to_scene_root: HashMap<usize, u32> = HashMap::with_capacity(instance_layers.len());
    for (slot_idx, &(lname, rig_ni)) in instance_layers.iter().enumerate() {
        let entry = compiled_layers.get_mut(lname).expect("validated layer exists");
        let (g_off, cp_off) = if let Some(offs) = entry.1 {
            offs
        } else {
            let go = merged.gradients.len() as u16;
            let co = merged.clip_paths.len() as u16;
            merged.gradients.extend(entry.0.gradients.iter().cloned());
            merged.clip_paths.extend(entry.0.clip_paths.iter().cloned());
            entry.1 = Some((go, co));
            (go, co)
        };
        let m_off = merged.masks.len() as u16;
        let n_off = merged.nodes.len() as u32;
        let sc = &entry.0;

        for m in &sc.masks {
            let mut m = m.clone();
            m.children = (m.children.start + n_off)..(m.children.end + n_off);
            merged.masks.push(m);
        }
        for node in &sc.nodes {
            let mut node = node.clone();
            match &mut node {
                IrNode::Group(g) => {
                    g.children = (g.children.start + n_off)..(g.children.end + n_off);
                    g.clip_id = g.clip_id.map(|id| id + cp_off);
                    g.mask_id = g.mask_id.map(|id| id + m_off);
                },
                IrNode::Shape(s) => {
                    s.clip_id = s.clip_id.map(|id| id + cp_off);
                    s.mask_id = s.mask_id.map(|id| id + m_off);
                    if let IrPaint::Gradient(ref mut id) = s.fill {
                        *id += g_off;
                    }
                    if let IrPaint::Gradient(ref mut id) = s.stroke {
                        *id += g_off;
                    }
                },
            }
            merged.nodes.push(node);
        }
        let child_range = (sc.root_children.start + n_off)..(sc.root_children.end + n_off);
        if let IrNode::Group(ref mut wrapper) = merged.nodes[slot_idx] {
            wrapper.children = child_range;
        }
        node_to_scene_root.insert(rig_ni, slot_idx as u32);
    }

    // Build rig node name -> index map.
    let mut name_to_idx: HashMap<&str, u32> = HashMap::new();
    for (i, n) in spec.nodes.iter().enumerate() {
        name_to_idx.insert(n.name.as_str(), i as u32);
    }

    let mut rig_nodes = Vec::with_capacity(spec.nodes.len());
    for (i, ns) in spec.nodes.iter().enumerate() {
        let parent = ns.parent.as_deref().and_then(|p| name_to_idx.get(p).copied());
        let kind = if let Some(ref wspec) = ns.warp {
            let cols = wspec.cols.max(2);
            let rows = wspec.rows.max(2);
            let [x0, y0, x1, y1] = wspec.bounds;
            let mut rest_points = Vec::with_capacity(usize::from(cols) * usize::from(rows));
            for ry in 0..rows {
                let fy = ry as f32 / (rows - 1) as f32;
                for rx in 0..cols {
                    let fx = rx as f32 / (cols - 1) as f32;
                    rest_points.push([x0 + (x1 - x0) * fx, y0 + (y1 - y0) * fy]);
                }
            }
            let target_nodes = wspec
                .targets
                .iter()
                .filter_map(|t| name_to_idx.get(t.as_str()).copied())
                .collect();
            IrRigNodeKind::WarpGrid(IrWarpGrid {
                cols,
                rows,
                bounds: wspec.bounds,
                rest_points,
                target_nodes,
            })
        } else if ns.layer.is_some() {
            let scene_node = node_to_scene_root[&i];
            IrRigNodeKind::VectorRef { scene_node }
        } else {
            IrRigNodeKind::Transform
        };

        rig_nodes.push(IrRigNode {
            id: (i + 1) as u32,
            name: ns.name.clone(),
            parent,
            translation: ns.translation,
            rotation: ns.rotation,
            scale: ns.scale,
            z_sort: ns.z_sort,
            opacity: ns.opacity,
            visible: true,
            blend_mode: IrBlendMode::Normal,
            tint: [1.0, 1.0, 1.0],
            screen_tint: [0.0, 0.0, 0.0],
            masks: Vec::new(),
            kind,
        });
    }

    let mut param_name_to_idx: HashMap<&str, u32> = HashMap::new();
    let mut rig_params = Vec::with_capacity(spec.params.len());
    for (pi, ps) in spec.params.iter().enumerate() {
        param_name_to_idx.insert(ps.name.as_str(), pi as u32);
        let axis_y = if ps.is_2d {
            if ps.axis_y.is_empty() {
                vec![0.0, 1.0]
            } else {
                ps.axis_y.clone()
            }
        } else {
            vec![0.0]
        };
        let mut bindings = Vec::new();
        for bs in &ps.bindings {
            let Some(&target_node) = name_to_idx.get(bs.node.as_str()) else {
                continue;
            };
            let Some((target, default_add)) = map_inochi_binding_target(&bs.target) else {
                continue;
            };
            let interpolate = match bs.interpolate.as_deref().unwrap_or("Linear") {
                "Cubic" => IrInterpMode::Cubic,
                "Nearest" => IrInterpMode::Nearest,
                _ => IrInterpMode::Linear,
            };
            let additive = bs.additive.unwrap_or(default_add);
            let values = if let Some(ref defs) = bs.deform {
                IrBindingValues::Deform(defs.clone())
            } else if let Some(ref sc) = bs.scalars {
                IrBindingValues::Scalar(sc.clone())
            } else {
                continue;
            };
            bindings.push(IrRigBinding {
                target_node,
                target,
                interpolate,
                additive,
                values,
            });
        }
        rig_params.push(IrRigParam {
            id: (pi + 1) as u32,
            name: ps.name.clone(),
            is_2d: ps.is_2d,
            min: ps.min,
            max: ps.max,
            default: ps.default,
            axis_x: ps.axis_x.clone(),
            axis_y,
            bindings,
        });
    }

    let mut rig_physics = Vec::new();
    for ph in &spec.physics {
        let (Some(&driver_node), Some(&output_param)) = (
            name_to_idx.get(ph.driver_node.as_str()),
            param_name_to_idx.get(ph.output_param.as_str()),
        ) else {
            continue;
        };
        let model = match ph.model.as_deref().unwrap_or("Pendulum") {
            "SpringPendulum" => IrPhysicsModel::SpringPendulum,
            _ => IrPhysicsModel::Pendulum,
        };
        let map_mode = match ph.map_mode.as_deref().unwrap_or("XY") {
            "AngleLength" => IrPhysicsMapMode::AngleLength,
            _ => IrPhysicsMapMode::Xy,
        };
        rig_physics.push(IrRigPhysics {
            model,
            map_mode,
            driver_node,
            output_param,
            output_axis: ph.output_axis,
            gravity: ph.gravity,
            length: ph.length,
            frequency: ph.frequency,
            angle_damping: ph.angle_damping,
            length_damping: ph.length_damping,
            output_scale: ph.output_scale,
        });
    }

    let vb = opts.view_box_override.unwrap_or(view_box);
    let rig = IrRigScene {
        name: spec.name,
        vector_scene: Some(merged),
        textures: Vec::new(),
        nodes: rig_nodes,
        params: rig_params,
        physics: rig_physics,
    };
    rig.validate()
        .map_err(|e| CompileError::InvalidRig(format!("vector rig validation failed: {e:?}")))?;

    Ok(CompiledAsset {
        flags: AssetFlags(AssetFlags::RIGGED | AssetFlags::ANIMATED | AssetFlags::SUPPORTS_COLOR),
        view_box: vb,
        width: Some(vb[2]),
        height: Some(vb[3]),
        anim: None,
        payload: IrPayload::Rigged(Box::new(rig)),
    })
}

/// Compiles layered SVG + Rig JSON directly into `VA01 v5` `.va` bytes.
pub fn compile_vector_rig_to_bytes(
    layers: &[(&str, &str)],
    view_box: [f32; 4],
    rig_json: &str,
    opts: RigCompileOptions,
) -> Result<Vec<u8>, CompileError> {
    let asset = compile_vector_rig(layers, view_box, rig_json, opts)?;
    Ok(asset.encode())
}
