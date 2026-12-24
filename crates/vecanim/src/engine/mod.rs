//! High-level rendering entry points for both zero-allocation `#![no_std]` Flash streaming
//! and `alloc`-enabled full compositing (groups, nested clips, luminance/alpha masks).

use core::ops::Range;

use vecanim_ir::math::{ceilf, floorf, hypotf, mul_affine};
use vecanim_ir::{
    AssetRef, IDENTITY_TRANSFORM, IrError, IrPaint, MAX_TREE_DEPTH, NodeOverride, NodeRef, Rgb, SceneRef,
    ShapeRef, StreamCodecScratch, secs_to_ms_round,
};

#[cfg(feature = "alloc")]
use alloc::vec::Vec;
#[cfg(feature = "alloc")]
use vecanim_ir::math::roundf;
#[cfg(feature = "alloc")]
use vecanim_ir::{
    CompiledAsset, EvaluatedScene, GeomRef, IrClipPath, IrGeom, IrMask, IrNode, IrPayload, IrShape,
};

#[cfg(feature = "alloc")]
use crate::geom::OwnedFilledGeom;
use crate::geom::{FilledGeom, geom_fast_bounds, geom_tight_bounds, transform_bounds, union_bounds};
use crate::paint::{GradientInput, ResolvedShader, resolve_paint};
use crate::raster::{CellNode, ClipMaskRef, FillRule, rasterize_banded};
#[cfg(feature = "alloc")]
use crate::stroke::OwnedStrokedGeom;
use crate::stroke::{StrokeDash, StrokeStyle, StrokedGeom};
use crate::surface::{Alpha8Surface, Surface};

#[cfg(feature = "alloc")]
use crate::surface::{Luma8Surface, Pixmap, blit_premul_pixmap_to_surface, div255, rgb_luminance};

/// Default cell buffer size for `alloc` rendering (1024 cells = 16 KB).
#[cfg(feature = "alloc")]
pub(super) const DEFAULT_ALLOC_CELLS: usize = 2048;

/// Maximum nested mask evaluation depth.
#[cfg(feature = "alloc")]
pub(super) const MAX_MASK_DEPTH: u8 = 4;

/// Options controlling scene evaluation and rendering.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderOptions {
    /// Animation sample timestamp in integer milliseconds (1ms resolution), taking precedence
    /// over `time_secs` when `Some`. Preferred for `#![no_std]` / embedded callers.
    pub time_ms: Option<u32>,
    /// Convenience animation timestamp in seconds (rounded to integer milliseconds when
    /// `time_ms` is `None`), or `None` for the representative static pose.
    pub time_secs: Option<f32>,
    /// Explicit colour overriding `currentColor`, or `None` for default black (`#000000`).
    pub color: Option<Rgb>,
    /// Optional positive finite `stroke-width` override in SVG user units (non-positive values
    /// leave authored stroke widths unchanged; ignored for `NoDerivatives` assets).
    pub stroke_width: Option<f32>,
    /// Expands the viewBox symmetrically by `anim.bleed_fraction` whenever the asset carries
    /// animation bleed metadata (including static poses for consistent framing).
    pub apply_bleed: bool,
    /// When `true`, resolves `currentColor` to opaque white `#ffffff` for live tint-mask rendering.
    pub white_tint_mask: bool,
}

impl RenderOptions {
    /// Resolves the target integer-millisecond animation timestamp, or `None` for the static pose.
    #[inline]
    pub fn resolved_time_ms(self) -> Option<u32> {
        if let Some(ms) = self.time_ms {
            Some(ms)
        } else {
            self.time_secs.map(|s| secs_to_ms_round(f64::from(s)))
        }
    }
}

/// Computes the `preserveAspectRatio="xMidYMid meet"` root affine matrix mapping `view_box`
/// into a `(width x height)` pixel viewport.
pub(crate) fn fit_view_box(view_box: [f32; 4], width: u32, height: u32) -> Option<[f32; 6]> {
    let [vx, vy, vw, vh] = view_box;
    if !(vw.is_finite() && vh.is_finite() && vw > 0.0 && vh > 0.0) || width == 0 || height == 0 {
        return None;
    }
    let scale = (width as f32 / vw).min(height as f32 / vh);
    let tx = (width as f32 - vw * scale) * 0.5 - vx * scale;
    let ty = (height as f32 - vh * scale) * 0.5 - vy * scale;
    Some([scale, 0.0, 0.0, scale, tx, ty])
}

pub(crate) fn expand_view_box_in_place(vb: &mut [f32; 4], bleed: f32) {
    if bleed > 0.0 && bleed.is_finite() {
        let dx = vb[2] * bleed;
        let dy = vb[3] * bleed;
        vb[0] -= dx;
        vb[1] -= dy;
        vb[2] += dx * 2.0;
        vb[3] += dy * 2.0;
    }
}

#[inline]
pub(super) fn resolve_current_color(is_no_derivatives: bool, opts: RenderOptions) -> [u8; 4] {
    if opts.white_tint_mask {
        [255, 255, 255, 255]
    } else if !is_no_derivatives {
        if let Some(rgb) = opts.color {
            let [r, g, b] = rgb.channels();
            [r, g, b, 255]
        } else {
            [0, 0, 0, 255]
        }
    } else {
        [0, 0, 0, 255]
    }
}

#[inline]
pub(super) fn resolve_stroke_override(is_no_derivatives: bool, opts: RenderOptions) -> Option<f32> {
    if is_no_derivatives {
        None
    } else {
        opts.stroke_width.filter(|w| w.is_finite() && *w > 0.0)
    }
}

#[inline]
pub(super) fn stroke_device_pad_xy(width: f32, miter_limit: f32, ctm: [f32; 6]) -> (f32, f32) {
    // Cauchy-Schwarz exact upper bound on axis displacement under arbitrary sheared affine matrices.
    let user_reach = width * 0.5 * miter_limit.max(1.5);
    let sx = hypotf(ctm[0], ctm[2]);
    let sy = hypotf(ctm[1], ctm[3]);
    (user_reach * sx + 2.0, user_reach * sy + 2.0)
}

#[inline]
pub(super) fn device_xy_bounds(
    local_bounds: Option<[f32; 4]>,
    ctm: [f32; 6],
    pad_x: f32,
    pad_y: f32,
) -> Option<(i32, i32, i32, i32)> {
    let b = local_bounds?;
    let d = transform_bounds(b, ctm);
    if !(d[0].is_finite()
        && d[1].is_finite()
        && d[2].is_finite()
        && d[3].is_finite()
        && pad_x.is_finite()
        && pad_y.is_finite())
    {
        return None;
    }
    let x0 = (floorf(d[0] - pad_x) as i32).saturating_sub(1);
    let y0 = (floorf(d[1] - pad_y) as i32).saturating_sub(1);
    let x1 = (ceilf(d[2] + pad_x) as i32).saturating_add(1);
    let y1 = (ceilf(d[3] + pad_y) as i32).saturating_add(1);
    Some((x0, y0, x1, y1))
}

#[cfg(feature = "alloc")]
mod compositor;
mod stream;
#[cfg(feature = "alloc")]
mod strips;

#[cfg(feature = "svg")]
pub(crate) use self::compositor::eval_range_device_bounds;
#[cfg(feature = "alloc")]
pub(crate) use self::compositor::ir_geom_tight_bounds;
#[cfg(feature = "alloc")]
pub use self::compositor::{
    RenderScratch, compute_evaluated_fast_bounds, eval_asset_into, rasterize_rgba, render_asset,
    render_asset_tile_with_scratch, render_asset_with_scratch, render_evaluated_subrange_tile_with_bounds,
    render_evaluated_tile_with_bounds, render_evaluated_tile_with_scratch,
};
pub use self::stream::{
    render_stream, render_stream_tile, render_stream_tile_with_codec, render_stream_with_codec,
};
#[cfg(feature = "alloc")]
pub use self::strips::PreparedVectorStrips;
