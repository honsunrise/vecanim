//! High-level rendering entry points for both zero-allocation `#![no_std]` Flash streaming
//! and `alloc`-enabled full compositing (groups, nested clips, luminance/alpha masks).

use core::ops::Range;

use vecanim_ir::math::{ceilf, floorf, hypotf, mul_affine};
use vecanim_ir::{
    AssetRef, IDENTITY_TRANSFORM, IrError, IrPaint, MAX_TREE_DEPTH, NodeOverride, NodeRef, Rgb,
    SceneRef, ShapeRef, secs_to_ms_round,
};

#[cfg(feature = "alloc")]
use alloc::{vec, vec::Vec};
#[cfg(feature = "alloc")]
use vecanim_ir::math::roundf;
#[cfg(feature = "alloc")]
use vecanim_ir::{
    CompiledAsset, EvaluatedScene, GeomRef, IrClipPath, IrGeom, IrMask, IrNode, IrPayload, IrShape,
};

use crate::geom::{feed_filled_geom, geom_tight_bounds, transform_bounds, union_bounds};
#[cfg(feature = "alloc")]
use crate::geom::feed_owned_filled_geom;
use crate::paint::{GradientInput, resolve_paint};
use crate::raster::{CellNode, FillRule, rasterize_banded};
use crate::stroke::{StrokeDash, StrokeStyle, feed_stroked_geom};
#[cfg(feature = "alloc")]
use crate::stroke::feed_owned_stroked_geom;
use crate::surface::{Alpha8Surface, Surface};

#[cfg(feature = "alloc")]
use crate::surface::{Pixmap, blit_premul_pixmap_to_surface, div255};

/// Default cell buffer size for `alloc` rendering (1024 cells = 16 KB).
#[cfg(feature = "alloc")]
const DEFAULT_ALLOC_CELLS: usize = 1024;

/// Maximum nested mask evaluation depth.
#[cfg(feature = "alloc")]
const MAX_MASK_DEPTH: u8 = 4;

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
fn resolve_current_color(is_no_derivatives: bool, opts: RenderOptions) -> [u8; 4] {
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
fn resolve_stroke_override(is_no_derivatives: bool, opts: RenderOptions) -> Option<f32> {
    if is_no_derivatives {
        None
    } else {
        opts.stroke_width.filter(|w| w.is_finite() && *w > 0.0)
    }
}

#[inline]
fn stroke_device_pad_xy(width: f32, miter_limit: f32, ctm: [f32; 6]) -> (f32, f32) {
    // Cauchy-Schwarz exact upper bound on axis displacement under arbitrary sheared affine matrices.
    let user_reach = width * 0.5 * miter_limit.max(1.5);
    let sx = hypotf(ctm[0], ctm[2]);
    let sy = hypotf(ctm[1], ctm[3]);
    (user_reach * sx + 2.0, user_reach * sy + 2.0)
}

#[inline]
fn device_y_bounds(local_bounds: Option<[f32; 4]>, ctm: [f32; 6], pad: f32) -> Option<(i32, i32)> {
    let b = local_bounds?;
    let d = transform_bounds(b, ctm);
    if !(d[1].is_finite() && d[3].is_finite() && pad.is_finite()) {
        return None;
    }
    let y0 = (floorf(d[1] - pad) as i32).saturating_sub(1);
    let y1 = (ceilf(d[3] + pad) as i32).saturating_add(1);
    Some((y0, y1))
}

// ============================================================================
// Zero-allocation `#![no_std]` Flash/ROM streaming renderer
// ============================================================================

/// Renders a `VA01` [`AssetRef`] directly from Flash/ROM onto `surface` with **zero heap allocation**.
///
/// The caller supplies:
/// - `cells`: reusable analytical scanline cell buffer (e.g. `[CellNode::default(); 512]` = 8 KB).
///   Smaller buffers automatically trigger band bisection without dropping geometry.
/// - `overrides`: reusable per-node animation override slots (`[NodeOverride::default(); N]`).
///   Can be empty `&mut []` for static assets.
/// - `clip_buf`: optional `width * height` scratch byte buffer to enable `clipPath` masking in
///   zero-allocation mode (pass `None` when not needed or RAM is tight).
pub fn render_stream<'a>(
    asset: &AssetRef<'a>,
    opts: RenderOptions,
    surface: &mut impl Surface,
    cells: &mut [CellNode],
    overrides: &mut [NodeOverride<'a>],
    clip_buf: Option<&mut [u8]>,
) -> Result<(), IrError> {
    let mut view_box = asset
        .scene
        .eval_overrides_into(asset.view_box, opts.resolved_time_ms(), overrides)?;
    if opts.apply_bleed
        && let Some(anim) = asset.anim
    {
        expand_view_box_in_place(&mut view_box, anim.bleed_fraction);
    }
    let Some(root_ctm) = fit_view_box(view_box, surface.width(), surface.height()) else {
        return Ok(());
    };
    let current_color = resolve_current_color(asset.is_no_derivatives(), opts);
    let stroke_override = resolve_stroke_override(asset.is_no_derivatives(), opts);

    let mut ctx = StreamCtx {
        scene: &asset.scene,
        overrides,
        current_color,
        stroke_override,
        cells,
        ancestors: [0; (MAX_TREE_DEPTH as usize) * 2 + 2],
        visit_budget: asset.scene.node_count().saturating_mul(8).max(256),
    };
    ctx.draw_range(
        asset.scene.root_children.clone(),
        root_ctm,
        1.0,
        surface,
        clip_buf,
        false,
        0,
    )
}

struct StreamCtx<'a, 's> {
    scene: &'s SceneRef<'a>,
    overrides: &'s [NodeOverride<'a>],
    current_color: [u8; 4],
    stroke_override: Option<f32>,
    cells: &'s mut [CellNode],
    ancestors: [u32; (MAX_TREE_DEPTH as usize) * 2 + 2],
    visit_budget: usize,
}

impl<'a> StreamCtx<'a, '_> {
    #[allow(clippy::too_many_arguments)]
    fn draw_range(
        &mut self,
        range: Range<u32>,
        parent_ctm: [f32; 6],
        inherited_opacity: f32,
        surface: &mut impl Surface,
        mut clip_buf: Option<&mut [u8]>,
        clip_active: bool,
        depth: u8,
    ) -> Result<(), IrError> {
        if depth > MAX_TREE_DEPTH.saturating_mul(2) || self.visit_budget == 0 {
            return Ok(());
        }
        let end = range.end.min(self.scene.node_count() as u32);
        let clamped = range.start.min(end)..end;
        for entry in self.scene.iter_nodes(clamped)? {
            if self.visit_budget == 0 {
                return Ok(());
            }
            self.visit_budget -= 1;
            let (idx, node) = entry?;
            let ov = self.overrides.get(idx as usize);
            match node {
                NodeRef::Group(mut g) => {
                    let d = depth as usize;
                    if self.ancestors[..d].contains(&idx) {
                        continue;
                    }
                    self.ancestors[d] = idx;
                    if let Some(ov) = ov {
                        ov.apply_group(&mut g);
                    }
                    let op = (g.opacity * inherited_opacity).clamp(0.0, 1.0);
                    if !g.visible || op <= 0.0 {
                        continue;
                    }
                    let ctm = mul_affine(parent_ctm, g.transform);
                    let px_count = (surface.width() as usize).checked_mul(surface.height() as usize);
                    let use_local_clip = !clip_active
                        && g.clip_id.is_some()
                        && px_count.is_some_and(|n| clip_buf.as_ref().is_some_and(|b| b.len() >= n));
                    if use_local_clip {
                        let cid = g.clip_id.unwrap();
                        if let Some(buf) = clip_buf.as_deref_mut() {
                            let w = surface.width();
                            let h = surface.height();
                            let ok = self.rasterize_stream_clip(
                                cid,
                                ctm,
                                w,
                                h,
                                buf,
                                |ctx| ctx.stream_group_bbox(g.children.clone(), 0),
                            )?;
                            self.draw_range(
                                g.children,
                                ctm,
                                op,
                                surface,
                                Some(buf),
                                ok,
                                depth + 1,
                            )?;
                        }
                    } else {
                        self.draw_range(
                            g.children,
                            ctm,
                            op,
                            surface,
                            clip_buf.as_deref_mut(),
                            clip_active,
                            depth + 1,
                        )?;
                    }
                }
                NodeRef::Shape(mut s) => {
                    if let Some(ov) = ov {
                        ov.apply_shape(&mut s);
                    }
                    let op = (s.opacity * inherited_opacity).clamp(0.0, 1.0);
                    if !s.visible || op <= 0.0 {
                        continue;
                    }
                    let ctm = mul_affine(parent_ctm, s.transform);
                    let w = surface.width();
                    let h = surface.height();
                    let px_count = (w as usize).checked_mul(h as usize);
                    let use_local_clip = !clip_active
                        && s.clip_id.is_some()
                        && px_count.is_some_and(|n| clip_buf.as_ref().is_some_and(|b| b.len() >= n));
                    if use_local_clip {
                        let cid = s.clip_id.unwrap();
                        let px_n = px_count.unwrap();
                        if let Some(buf) = clip_buf.as_deref_mut() {
                            let ok = self.rasterize_stream_clip(cid, ctm, w, h, buf, |_| {
                                geom_tight_bounds(s.geom)
                            })?;
                            let active_mask = if ok { Some(&buf[..px_n]) } else { None };
                            self.paint_stream_shape(&s, ctm, op, surface, active_mask)?;
                        }
                    } else {
                        let active_mask = if clip_active {
                            clip_buf
                                .as_deref()
                                .map(|b| &b[..(w as usize) * (h as usize)])
                        } else {
                            None
                        };
                        self.paint_stream_shape(&s, ctm, op, surface, active_mask)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn rasterize_stream_clip(
        &mut self,
        clip_id: u16,
        ctm: [f32; 6],
        width: u32,
        height: u32,
        buf: &mut [u8],
        get_bbox: impl FnOnce(&Self) -> Option<[f32; 4]>,
    ) -> Result<bool, IrError> {
        let Some(mut mask_surf) = Alpha8Surface::new(width, height, buf) else {
            return Ok(false);
        };
        mask_surf.clear();
        let cp = self.scene.read_clip_path(clip_id as usize)?;
        let cp_ctm = if cp.user_space_on_use {
            mul_affine(ctm, cp.transform)
        } else {
            let Some(b) = get_bbox(self) else {
                return Ok(false);
            };
            let bw = b[2] - b[0];
            let bh = b[3] - b[1];
            if bw <= 0.0 || bh <= 0.0 || !bw.is_finite() || !bh.is_finite() {
                return Ok(false);
            }
            mul_affine(mul_affine(ctm, cp.transform), [bw, 0.0, 0.0, bh, b[0], b[1]])
        };
        let cells = &mut self.cells;
        cp.for_each_item(|item| {
            let item_ctm = mul_affine(cp_ctm, item.transform);
            let y_bounds = device_y_bounds(geom_tight_bounds(item.geom), item_ctm, 1.0);
            let rule = if item.even_odd {
                FillRule::EvenOdd
            } else {
                FillRule::Winding
            };
            rasterize_banded(
                width,
                height,
                y_bounds,
                rule,
                cells,
                None,
                |sink| feed_filled_geom(item.geom, item_ctm, sink),
                |y, x, len, cov| {
                    mask_surf.blend_solid_span(y, x, len, [255, 255, 255, 255], cov);
                },
            );
        })?;
        Ok(true)
    }

    fn stream_group_bbox(&self, range: Range<u32>, depth: u8) -> Option<[f32; 4]> {
        let mut ancestors = [0u32; (MAX_TREE_DEPTH as usize) + 2];
        let mut budget = self.scene.node_count().saturating_mul(8).max(256);
        self.stream_group_bbox_with_ctm(
            range,
            IDENTITY_TRANSFORM,
            depth,
            &mut ancestors,
            &mut budget,
        )
    }

    fn stream_group_bbox_with_ctm(
        &self,
        range: Range<u32>,
        rel_ctm: [f32; 6],
        depth: u8,
        ancestors: &mut [u32; (MAX_TREE_DEPTH as usize) + 2],
        budget: &mut usize,
    ) -> Option<[f32; 4]> {
        if depth > MAX_TREE_DEPTH || *budget == 0 {
            return None;
        }
        let mut acc: Option<[f32; 4]> = None;
        let end = range.end.min(self.scene.node_count() as u32);
        let clamped = range.start.min(end)..end;
        let Ok(iter) = self.scene.iter_nodes(clamped) else {
            return None;
        };
        for entry in iter {
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            let Ok((idx, node)) = entry else {
                continue;
            };
            let ov = self.overrides.get(idx as usize);
            match node {
                NodeRef::Group(mut g) => {
                    let d = depth as usize;
                    if ancestors[..d].contains(&idx) {
                        continue;
                    }
                    ancestors[d] = idx;
                    if let Some(ov) = ov {
                        ov.apply_group(&mut g);
                    }
                    if !g.visible {
                        continue;
                    }
                    let ctm = mul_affine(rel_ctm, g.transform);
                    if let Some(b) = self.stream_group_bbox_with_ctm(
                        g.children,
                        ctm,
                        depth + 1,
                        ancestors,
                        budget,
                    ) {
                        acc = union_bounds(acc, Some(b));
                    }
                }
                NodeRef::Shape(mut s) => {
                    if let Some(ov) = ov {
                        ov.apply_shape(&mut s);
                    }
                    if !s.visible {
                        continue;
                    }
                    let ctm = mul_affine(rel_ctm, s.transform);
                    if let Some(b) = crate::geom::geom_transformed_tight_bounds(s.geom, ctm) {
                        acc = union_bounds(acc, Some(b));
                    }
                }
            }
        }
        acc
    }

    fn paint_stream_shape(
        &mut self,
        s: &ShapeRef<'a>,
        ctm: [f32; 6],
        node_opacity: f32,
        surface: &mut impl Surface,
        clip_mask: Option<&[u8]>,
    ) -> Result<(), IrError> {
        let local_bounds = geom_tight_bounds(s.geom);
        if s.paint_order_stroke_first {
            self.paint_stream_stroke(s, local_bounds, ctm, node_opacity, surface, clip_mask)?;
            self.paint_stream_fill(s, local_bounds, ctm, node_opacity, surface, clip_mask)?;
        } else {
            self.paint_stream_fill(s, local_bounds, ctm, node_opacity, surface, clip_mask)?;
            self.paint_stream_stroke(s, local_bounds, ctm, node_opacity, surface, clip_mask)?;
        }
        Ok(())
    }

    fn paint_stream_fill(
        &mut self,
        s: &ShapeRef<'a>,
        local_bounds: Option<[f32; 4]>,
        ctm: [f32; 6],
        node_opacity: f32,
        surface: &mut impl Surface,
        clip_mask: Option<&[u8]>,
    ) -> Result<(), IrError> {
        if matches!(s.fill, IrPaint::None) {
            return Ok(());
        }
        let grad_opt = match s.fill {
            IrPaint::Gradient(gid) => match self.scene.read_gradient(gid as usize) {
                Ok(g) => Some(g),
                Err(IrError::InvalidRange) => None,
                Err(e) => return Err(e),
            },
            _ => None,
        };
        let alpha = (s.fill_opacity * node_opacity).clamp(0.0, 1.0);
        let Some(shader) = resolve_paint(
            s.fill,
            alpha,
            self.current_color,
            ctm,
            || local_bounds,
            |_| grad_opt.map(GradientInput::Stream),
        ) else {
            return Ok(());
        };
        let rule = if s.fill_rule_evenodd {
            FillRule::EvenOdd
        } else {
            FillRule::Winding
        };
        let y_bounds = device_y_bounds(local_bounds, ctm, 1.0);
        rasterize_banded(
            surface.width(),
            surface.height(),
            y_bounds,
            rule,
            self.cells,
            clip_mask,
            |sink| feed_filled_geom(s.geom, ctm, sink),
            |y, x, len, cov| shader.shade_span(y, x, len, cov, surface),
        );
        Ok(())
    }

    fn paint_stream_stroke(
        &mut self,
        s: &ShapeRef<'a>,
        local_bounds: Option<[f32; 4]>,
        ctm: [f32; 6],
        node_opacity: f32,
        surface: &mut impl Surface,
        clip_mask: Option<&[u8]>,
    ) -> Result<(), IrError> {
        if matches!(s.stroke, IrPaint::None) {
            return Ok(());
        }
        let width = self.stroke_override.unwrap_or(s.stroke_width);
        if !width.is_finite() || width <= 0.0 {
            return Ok(());
        }
        let grad_opt = match s.stroke {
            IrPaint::Gradient(gid) => match self.scene.read_gradient(gid as usize) {
                Ok(g) => Some(g),
                Err(IrError::InvalidRange) => None,
                Err(e) => return Err(e),
            },
            _ => None,
        };
        let alpha = (s.stroke_opacity * node_opacity).clamp(0.0, 1.0);
        let Some(shader) = resolve_paint(
            s.stroke,
            alpha,
            self.current_color,
            ctm,
            || local_bounds,
            |_| grad_opt.map(GradientInput::Stream),
        ) else {
            return Ok(());
        };
        let style = StrokeStyle {
            width,
            cap: s.stroke_linecap,
            join: s.stroke_linejoin,
            miter_limit: s.stroke_miterlimit,
            dasharray: StrokeDash::Stream(s.stroke_dasharray),
            dashoffset: s.stroke_dashoffset,
        };
        let (_, pad_y) = stroke_device_pad_xy(width, s.stroke_miterlimit, ctm);
        let y_bounds = device_y_bounds(local_bounds, ctm, pad_y);
        rasterize_banded(
            surface.width(),
            surface.height(),
            y_bounds,
            FillRule::Winding,
            self.cells,
            clip_mask,
            |sink| feed_stroked_geom(s.geom, style, ctm, sink),
            |y, x, len, cov| shader.shade_span(y, x, len, cov, surface),
        );
        Ok(())
    }
}

// ============================================================================
// Full-featured `alloc` compositing renderer (groups, nested clips, masks)
// ============================================================================

/// Reusable scratch buffers for `alloc` rendering.
///
/// Reuses evaluated scene node vectors (including path/dash capacities) and rasterizer cells
/// across frames; isolated opacity/mask groups still allocate temporary dirty-rect pixmaps.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, Default)]
pub struct RenderScratch {
    nodes: Vec<IrNode>,
    cells: Vec<CellNode>,
}

/// Renders a decoded [`CompiledAsset`] onto any [`Surface`] with full offscreen compositing
/// (isolated group opacity, nested `clipPath`, luminance/alpha `<mask>` and Lottie track mattes).
///
/// Returns `false` when `asset.payload` is [`IrPayload::BakedFrames`] or surface dimensions are zero.
#[cfg(feature = "alloc")]
pub fn render_asset(
    asset: &CompiledAsset,
    opts: RenderOptions,
    surface: &mut impl Surface,
) -> bool {
    let mut scratch = RenderScratch::default();
    render_asset_with_scratch(asset, opts, surface, &mut scratch)
}

/// Renders a decoded [`CompiledAsset`] onto `surface`, reusing `scratch` storage for evaluated
/// nodes and rasterizer cells across frames.
#[cfg(feature = "alloc")]
pub fn render_asset_with_scratch(
    asset: &CompiledAsset,
    opts: RenderOptions,
    surface: &mut impl Surface,
    scratch: &mut RenderScratch,
) -> bool {
    let w = surface.width();
    let h = surface.height();
    if w == 0 || h == 0 {
        return false;
    }
    let IrPayload::Vector(scene) = &asset.payload else {
        return false;
    };
    let mut eval = match opts.resolved_time_ms() {
        Some(t_ms) => scene.eval_at_into(asset.view_box, t_ms, &mut scratch.nodes),
        None => scene.eval_static_into(asset.view_box, &mut scratch.nodes),
    };
    if opts.apply_bleed
        && let Some(anim) = asset.anim
    {
        expand_view_box_in_place(&mut eval.view_box, anim.bleed_fraction);
    }
    let Some(root_ctm) = fit_view_box(eval.view_box, w, h) else {
        return false;
    };

    if scratch.cells.len() < DEFAULT_ALLOC_CELLS {
        scratch.cells.resize(DEFAULT_ALLOC_CELLS, CellNode::default());
    }
    let mut ctx = AllocCtx {
        eval: &eval,
        current_color: resolve_current_color(asset.is_no_derivatives(), opts),
        stroke_override: resolve_stroke_override(asset.is_no_derivatives(), opts),
        cells: &mut scratch.cells,
        ancestors: [0; (MAX_TREE_DEPTH as usize) * 2 + 2],
        visit_budget: eval.nodes.len().saturating_mul(16).max(512),
    };
    ctx.draw_range_to_surface(scene.root_children.clone(), root_ctm, surface, None, 0, 0);
    true
}

/// Evaluates and rasterizes `asset` into a straight (unpremultiplied) RGBA8 pixel buffer
/// of `width x height` pixels (`width * height * 4` bytes).
///
/// Returns `None` for [`IrPayload::BakedFrames`] or zero dimensions.
#[cfg(feature = "alloc")]
pub fn rasterize_rgba(
    asset: &CompiledAsset,
    width: u32,
    height: u32,
    opts: RenderOptions,
) -> Option<Vec<u8>> {
    let mut pixmap = Pixmap::new(width, height)?;
    if !render_asset(asset, opts, &mut pixmap) {
        return None;
    }
    Some(pixmap.into_straight_rgba())
}

#[cfg(feature = "alloc")]
struct AllocCtx<'a, 'c> {
    eval: &'a EvaluatedScene<'a>,
    current_color: [u8; 4],
    stroke_override: Option<f32>,
    cells: &'c mut [CellNode],
    ancestors: [usize; (MAX_TREE_DEPTH as usize) * 2 + 2],
    visit_budget: usize,
}

#[cfg(feature = "alloc")]
impl<'a> AllocCtx<'a, '_> {
    fn draw_range_to_surface(
        &mut self,
        range: Range<u32>,
        parent_ctm: [f32; 6],
        target: &mut impl Surface,
        clip_mask: Option<&[u8]>,
        depth: u8,
        mask_depth: u8,
    ) {
        if depth > MAX_TREE_DEPTH.saturating_mul(2)
            || mask_depth > MAX_MASK_DEPTH
            || self.visit_budget == 0
        {
            return;
        }
        let tw = target.width();
        let th = target.height();
        let start = range.start as usize;
        let end = (range.end as usize).min(self.eval.nodes.len());
        for idx in start..end {
            if self.visit_budget == 0 {
                return;
            }
            self.visit_budget -= 1;
            match &self.eval.nodes[idx] {
                IrNode::Group(g) => {
                    let d = depth as usize;
                    if self.ancestors[..d].contains(&idx) {
                        continue;
                    }
                    self.ancestors[d] = idx;
                    if !g.visible || g.opacity <= 0.0 {
                        continue;
                    }
                    let ctm = mul_affine(parent_ctm, g.transform);
                    let eval = self.eval;
                    let needs_offscreen =
                        g.opacity < 1.0 - 1e-4 || g.mask_id.is_some() || g.clip_id.is_some();
                    if !needs_offscreen {
                        self.draw_range_to_surface(
                            g.children.clone(),
                            ctm,
                            target,
                            clip_mask,
                            depth + 1,
                            mask_depth,
                        );
                    } else {
                        let dev_bounds = eval_range_device_bounds(
                            eval,
                            g.children.clone(),
                            ctm,
                            self.stroke_override,
                            0,
                        );
                        let Some((rx0, ry0, rw, rh)) = clamped_dirty_rect(dev_bounds, tw, th)
                        else {
                            continue;
                        };
                        let Some(mut scratch) = Pixmap::new(rw, rh) else {
                            continue;
                        };
                        let local_ctm =
                            mul_affine([1.0, 0.0, 0.0, 1.0, -(rx0 as f32), -(ry0 as f32)], ctm);
                        self.draw_range_to_surface(
                            g.children.clone(),
                            local_ctm,
                            &mut scratch,
                            None,
                            depth + 1,
                            mask_depth,
                        );
                        if let Some(cid) = g.clip_id
                            && let Some(local_clip) =
                                self.build_clip_mask(cid, local_ctm, rw, rh, None, || {
                                    eval_group_bbox(eval, g.children.clone(), 0)
                                })
                        {
                            apply_alpha_mask_to_pixmap(&mut scratch, &local_clip);
                        }
                        if let Some(mid) = g.mask_id
                            && let Some(mask_alpha) = self.build_mask_alpha(
                                mid,
                                local_ctm,
                                rw,
                                rh,
                                || eval_group_bbox(eval, g.children.clone(), 0),
                                mask_depth + 1,
                            )
                        {
                            apply_alpha_mask_to_pixmap(&mut scratch, &mask_alpha);
                        }
                        let op_u8 = roundf(g.opacity.clamp(0.0, 1.0) * 255.0) as u8;
                        blit_premul_pixmap_to_surface(
                            &scratch,
                            rx0,
                            ry0,
                            op_u8,
                            clip_mask.map(|m| (m, tw)),
                            target,
                        );
                    }
                }
                IrNode::Shape(s) => {
                    if !s.visible || s.opacity <= 0.0 {
                        continue;
                    }
                    self.draw_shape(s, parent_ctm, target, clip_mask, mask_depth);
                }
            }
        }
    }

    fn draw_shape(
        &mut self,
        s: &IrShape,
        parent_ctm: [f32; 6],
        target: &mut impl Surface,
        clip_mask: Option<&[u8]>,
        mask_depth: u8,
    ) {
        let tw = target.width();
        let th = target.height();
        let ctm = mul_affine(parent_ctm, s.transform);
        let has_both = !matches!(s.fill, IrPaint::None) && !matches!(s.stroke, IrPaint::None);
        let needs_offscreen =
            s.mask_id.is_some() || (has_both && (s.opacity < 1.0 - 1e-4 || s.clip_id.is_some()));

        if !needs_offscreen {
            let local_clip = s.clip_id.and_then(|cid| {
                self.build_clip_mask(cid, ctm, tw, th, clip_mask, || {
                    ir_geom_tight_bounds(&s.geom)
                })
            });
            let active_clip = local_clip.as_deref().or(clip_mask);
            self.paint_shape_direct(s, ctm, s.opacity, target, active_clip);
        } else {
            let dev_bounds = eval_shape_device_bounds(s, ctm, self.stroke_override);
            let Some((rx0, ry0, rw, rh)) = clamped_dirty_rect(dev_bounds, tw, th) else {
                return;
            };
            let Some(mut scratch) = Pixmap::new(rw, rh) else {
                return;
            };
            let local_ctm = mul_affine([1.0, 0.0, 0.0, 1.0, -(rx0 as f32), -(ry0 as f32)], ctm);
            self.paint_shape_direct(s, local_ctm, 1.0, &mut scratch, None);
            if let Some(cid) = s.clip_id
                && let Some(local_clip) =
                    self.build_clip_mask(cid, local_ctm, rw, rh, None, || {
                        ir_geom_tight_bounds(&s.geom)
                    })
            {
                apply_alpha_mask_to_pixmap(&mut scratch, &local_clip);
            }
            if let Some(mid) = s.mask_id
                && let Some(mask_alpha) = self.build_mask_alpha(
                    mid,
                    local_ctm,
                    rw,
                    rh,
                    || ir_geom_tight_bounds(&s.geom),
                    mask_depth + 1,
                )
            {
                apply_alpha_mask_to_pixmap(&mut scratch, &mask_alpha);
            }
            let op_u8 = roundf(s.opacity.clamp(0.0, 1.0) * 255.0) as u8;
            blit_premul_pixmap_to_surface(
                &scratch,
                rx0,
                ry0,
                op_u8,
                clip_mask.map(|m| (m, tw)),
                target,
            );
        }
    }

    fn paint_shape_direct(
        &mut self,
        s: &IrShape,
        ctm: [f32; 6],
        node_opacity: f32,
        target: &mut impl Surface,
        clip_mask: Option<&[u8]>,
    ) {
        let local_bounds = ir_geom_tight_bounds(&s.geom);
        if s.paint_order_stroke_first {
            self.paint_owned_stroke(s, local_bounds, ctm, node_opacity, target, clip_mask);
            self.paint_owned_fill(s, local_bounds, ctm, node_opacity, target, clip_mask);
        } else {
            self.paint_owned_fill(s, local_bounds, ctm, node_opacity, target, clip_mask);
            self.paint_owned_stroke(s, local_bounds, ctm, node_opacity, target, clip_mask);
        }
    }

    fn paint_owned_fill(
        &mut self,
        s: &IrShape,
        local_bounds: Option<[f32; 4]>,
        ctm: [f32; 6],
        node_opacity: f32,
        target: &mut impl Surface,
        clip_mask: Option<&[u8]>,
    ) {
        if matches!(s.fill, IrPaint::None) {
            return;
        }
        let alpha = (s.fill_opacity * node_opacity).clamp(0.0, 1.0);
        let grads = &self.eval.scene.gradients;
        let Some(shader) = resolve_paint(
            s.fill,
            alpha,
            self.current_color,
            ctm,
            || local_bounds,
            |gid| grads.get(gid as usize).map(GradientInput::Owned),
        ) else {
            return;
        };
        let rule = if s.fill_rule_evenodd {
            FillRule::EvenOdd
        } else {
            FillRule::Winding
        };
        let y_bounds = device_y_bounds(local_bounds, ctm, 1.0);
        rasterize_banded(
            target.width(),
            target.height(),
            y_bounds,
            rule,
            self.cells,
            clip_mask,
            |sink| feed_owned_filled_geom(&s.geom, ctm, sink),
            |y, x, len, cov| shader.shade_span(y, x, len, cov, target),
        );
    }

    fn paint_owned_stroke(
        &mut self,
        s: &IrShape,
        local_bounds: Option<[f32; 4]>,
        ctm: [f32; 6],
        node_opacity: f32,
        target: &mut impl Surface,
        clip_mask: Option<&[u8]>,
    ) {
        if matches!(s.stroke, IrPaint::None) {
            return;
        }
        let width = self.stroke_override.unwrap_or(s.stroke_width);
        if !width.is_finite() || width <= 0.0 {
            return;
        }
        let alpha = (s.stroke_opacity * node_opacity).clamp(0.0, 1.0);
        let grads = &self.eval.scene.gradients;
        let Some(shader) = resolve_paint(
            s.stroke,
            alpha,
            self.current_color,
            ctm,
            || local_bounds,
            |gid| grads.get(gid as usize).map(GradientInput::Owned),
        ) else {
            return;
        };
        let style = StrokeStyle {
            width,
            cap: s.stroke_linecap,
            join: s.stroke_linejoin,
            miter_limit: s.stroke_miterlimit,
            dasharray: StrokeDash::Slice(&s.stroke_dasharray),
            dashoffset: s.stroke_dashoffset,
        };
        let (_, pad_y) = stroke_device_pad_xy(width, s.stroke_miterlimit, ctm);
        let y_bounds = device_y_bounds(local_bounds, ctm, pad_y);
        rasterize_banded(
            target.width(),
            target.height(),
            y_bounds,
            FillRule::Winding,
            self.cells,
            clip_mask,
            |sink| feed_owned_stroked_geom(&s.geom, style, ctm, sink),
            |y, x, len, cov| shader.shade_span(y, x, len, cov, target),
        );
    }

    fn build_clip_mask(
        &mut self,
        clip_id: u16,
        ctm: [f32; 6],
        width: u32,
        height: u32,
        parent_clip: Option<&[u8]>,
        get_bbox: impl FnOnce() -> Option<[f32; 4]>,
    ) -> Option<Vec<u8>> {
        let cp: &IrClipPath = self.eval.scene.clip_paths.get(clip_id as usize)?;
        let len = (width as usize).checked_mul(height as usize)?;
        if len > isize::MAX as usize {
            return None;
        }
        let mut buf = vec![0u8; len];
        let mut mask_surf = Alpha8Surface::new(width, height, &mut buf)?;

        let cp_ctm = if cp.user_space_on_use {
            mul_affine(ctm, cp.transform)
        } else {
            let b = get_bbox()?;
            let bw = b[2] - b[0];
            let bh = b[3] - b[1];
            if bw <= 0.0 || bh <= 0.0 || !bw.is_finite() || !bh.is_finite() {
                return None;
            }
            mul_affine(mul_affine(ctm, cp.transform), [bw, 0.0, 0.0, bh, b[0], b[1]])
        };
        for item in &cp.items {
            let item_ctm = mul_affine(cp_ctm, item.transform);
            let y_bounds = device_y_bounds(ir_geom_tight_bounds(&item.geom), item_ctm, 1.0);
            let rule = if item.even_odd {
                FillRule::EvenOdd
            } else {
                FillRule::Winding
            };
            rasterize_banded(
                width,
                height,
                y_bounds,
                rule,
                self.cells,
                None,
                |sink| feed_owned_filled_geom(&item.geom, item_ctm, sink),
                |y, x, run_len, cov| {
                    mask_surf.blend_solid_span(y, x, run_len, [255, 255, 255, 255], cov);
                },
            );
        }
        if let Some(parent) = parent_clip {
            for (dst, &p) in buf.iter_mut().zip(parent.iter()) {
                *dst = div255(*dst as u32 * p as u32);
            }
        }
        Some(buf)
    }

    fn build_mask_alpha(
        &mut self,
        mask_id: u16,
        ctm: [f32; 6],
        width: u32,
        height: u32,
        get_bbox: impl FnOnce() -> Option<[f32; 4]>,
        mask_depth: u8,
    ) -> Option<Vec<u8>> {
        let m: &IrMask = self.eval.scene.masks.get(mask_id as usize)?;
        let px_count = (width as usize).checked_mul(height as usize)?;
        if mask_depth > MAX_MASK_DEPTH {
            return Some(vec![if m.inverted { 255 } else { 0 }; px_count]);
        }

        let bbox = if !m.mask_units_user_space || !m.content_units_user_space {
            let Some(b) = get_bbox() else {
                return Some(vec![if m.inverted { 255 } else { 0 }; px_count]);
            };
            let bw = b[2] - b[0];
            let bh = b[3] - b[1];
            if bw <= 0.0 || bh <= 0.0 || !bw.is_finite() || !bh.is_finite() {
                return Some(vec![if m.inverted { 255 } else { 0 }; px_count]);
            }
            Some(b)
        } else {
            None
        };

        let content_ctm = if m.content_units_user_space {
            ctm
        } else {
            let b = bbox?;
            mul_affine(ctm, [b[2] - b[0], 0.0, 0.0, b[3] - b[1], b[0], b[1]])
        };

        // Optional mask region clip.
        let region_clip = m.bounds.and_then(|[mx, my, mw, mh]| {
            let rect_ctm = if m.mask_units_user_space {
                ctm
            } else {
                let b = bbox?;
                mul_affine(ctm, [b[2] - b[0], 0.0, 0.0, b[3] - b[1], b[0], b[1]])
            };
            let mut buf = vec![0u8; px_count];
            let mut surf = Alpha8Surface::new(width, height, &mut buf)?;
            let geom = GeomRef::Rect {
                x: mx,
                y: my,
                w: mw,
                h: mh,
                rx: 0.0,
                ry: 0.0,
            };
            let y_bounds = device_y_bounds(geom_tight_bounds(geom), rect_ctm, 1.0);
            rasterize_banded(
                width,
                height,
                y_bounds,
                FillRule::Winding,
                self.cells,
                None,
                |sink| feed_filled_geom(geom, rect_ctm, sink),
                |y, x, run_len, cov| {
                    surf.blend_solid_span(y, x, run_len, [255, 255, 255, 255], cov);
                },
            );
            Some(buf)
        });

        if m.alpha_mask {
            // Source-over alpha accumulation is independent of RGB; render directly to 1-bpp Alpha8,
            // then apply region_clip ONCE so overlapping children never double-multiply boundary AA.
            let mut out = vec![0u8; px_count];
            let saved_anc = self.ancestors;
            let saved_budget = self.visit_budget;
            self.visit_budget = self.eval.nodes.len().saturating_mul(8).max(256);
            {
                let mut alpha_surf = Alpha8Surface::new(width, height, &mut out)?;
                self.draw_range_to_surface(
                    m.children.clone(),
                    content_ctm,
                    &mut alpha_surf,
                    None,
                    0,
                    mask_depth,
                );
            }
            self.ancestors = saved_anc;
            self.visit_budget = saved_budget;
            if m.inverted {
                if let Some(rc) = region_clip.as_deref() {
                    for (v, &r) in out.iter_mut().zip(rc.iter()) {
                        *v = div255((255 - *v) as u32 * r as u32);
                    }
                } else {
                    for v in &mut out {
                        *v = 255 - *v;
                    }
                }
            } else if let Some(rc) = region_clip.as_deref() {
                for (v, &r) in out.iter_mut().zip(rc.iter()) {
                    *v = div255(*v as u32 * r as u32);
                }
            }
            return Some(out);
        }

        let mut mask_pm = Pixmap::new(width, height)?;
        let saved_anc = self.ancestors;
        let saved_budget = self.visit_budget;
        self.visit_budget = self.eval.nodes.len().saturating_mul(8).max(256);
        self.draw_range_to_surface(
            m.children.clone(),
            content_ctm,
            &mut mask_pm,
            None,
            0,
            mask_depth,
        );
        self.ancestors = saved_anc;
        self.visit_budget = saved_budget;

        let mut out = vec![0u8; px_count];
        let src = mask_pm.data();
        for (i, dst) in out.iter_mut().enumerate() {
            let off = i * 4;
            // SVG luminance on premultiplied RGBA equals straight_luma * alpha.
            let pr = src[off] as f32;
            let pg = src[off + 1] as f32;
            let pb = src[off + 2] as f32;
            let val = roundf(0.2126 * pr + 0.7152 * pg + 0.0722 * pb).clamp(0.0, 255.0) as u8;
            let eff = if m.inverted { 255 - val } else { val };
            *dst = match region_clip.as_deref() {
                Some(rc) => div255(eff as u32 * rc[i] as u32),
                None => eff,
            };
        }
        Some(out)
    }
}

#[cfg(feature = "alloc")]
fn eval_shape_device_bounds(
    s: &IrShape,
    ctm: [f32; 6],
    stroke_override: Option<f32>,
) -> Option<[f32; 4]> {
    let b = ir_geom_tight_bounds(&s.geom)?;
    let mut d = transform_bounds(b, ctm);
    let mut pad_x = 1.0f32;
    let mut pad_y = 1.0f32;
    if !matches!(s.stroke, IrPaint::None) {
        let w = stroke_override.unwrap_or(s.stroke_width);
        if w.is_finite() && w > 0.0 {
            let (sx, sy) = stroke_device_pad_xy(w, s.stroke_miterlimit, ctm);
            pad_x = pad_x.max(sx);
            pad_y = pad_y.max(sy);
        }
    }
    d[0] -= pad_x;
    d[1] -= pad_y;
    d[2] += pad_x;
    d[3] += pad_y;
    Some(d)
}

#[cfg(feature = "alloc")]
pub(crate) fn eval_range_device_bounds(
    eval: &EvaluatedScene<'_>,
    range: Range<u32>,
    parent_ctm: [f32; 6],
    stroke_override: Option<f32>,
    depth: u8,
) -> Option<[f32; 4]> {
    let mut ancestors = [0usize; (MAX_TREE_DEPTH as usize) * 2 + 2];
    let mut budget = eval.nodes.len().saturating_mul(8).max(256);
    eval_range_device_bounds_inner(
        eval,
        range,
        parent_ctm,
        stroke_override,
        depth,
        &mut ancestors,
        &mut budget,
    )
}

#[cfg(feature = "alloc")]
fn eval_range_device_bounds_inner(
    eval: &EvaluatedScene<'_>,
    range: Range<u32>,
    parent_ctm: [f32; 6],
    stroke_override: Option<f32>,
    depth: u8,
    ancestors: &mut [usize; (MAX_TREE_DEPTH as usize) * 2 + 2],
    budget: &mut usize,
) -> Option<[f32; 4]> {
    if depth > MAX_TREE_DEPTH.saturating_mul(2) || *budget == 0 {
        return None;
    }
    let mut acc: Option<[f32; 4]> = None;
    let start = range.start as usize;
    let end = (range.end as usize).min(eval.nodes.len());
    for idx in start..end {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        match &eval.nodes[idx] {
            IrNode::Group(g) => {
                let d = depth as usize;
                if ancestors[..d].contains(&idx) {
                    continue;
                }
                ancestors[d] = idx;
                if !g.visible || g.opacity <= 0.0 {
                    continue;
                }
                let ctm = mul_affine(parent_ctm, g.transform);
                acc = union_bounds(
                    acc,
                    eval_range_device_bounds_inner(
                        eval,
                        g.children.clone(),
                        ctm,
                        stroke_override,
                        depth + 1,
                        ancestors,
                        budget,
                    ),
                );
            }
            IrNode::Shape(s) => {
                if !s.visible || s.opacity <= 0.0 {
                    continue;
                }
                let ctm = mul_affine(parent_ctm, s.transform);
                acc = union_bounds(acc, eval_shape_device_bounds(s, ctm, stroke_override));
            }
        }
    }
    acc
}

#[cfg(feature = "alloc")]
fn clamped_dirty_rect(bounds: Option<[f32; 4]>, tw: u32, th: u32) -> Option<(u32, u32, u32, u32)> {
    let b = bounds?;
    if !(b[0].is_finite() && b[1].is_finite() && b[2].is_finite() && b[3].is_finite()) {
        return Some((0, 0, tw, th));
    }
    let max_x = i64::from(tw);
    let max_y = i64::from(th);
    let x0 = (floorf(b[0]) as i64).clamp(0, max_x) as u32;
    let y0 = (floorf(b[1]) as i64).clamp(0, max_y) as u32;
    let x1 = (ceilf(b[2]) as i64).clamp(0, max_x) as u32;
    let y1 = (ceilf(b[3]) as i64).clamp(0, max_y) as u32;
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    Some((x0, y0, x1 - x0, y1 - y0))
}

#[cfg(feature = "alloc")]
fn eval_group_bbox(eval: &EvaluatedScene<'_>, range: Range<u32>, depth: u8) -> Option<[f32; 4]> {
    let mut ancestors = [0usize; (MAX_TREE_DEPTH as usize) + 2];
    let mut budget = eval.nodes.len().saturating_mul(8).max(256);
    eval_group_bbox_with_ctm(
        eval,
        range,
        IDENTITY_TRANSFORM,
        depth,
        &mut ancestors,
        &mut budget,
    )
}

#[cfg(feature = "alloc")]
fn eval_group_bbox_with_ctm(
    eval: &EvaluatedScene<'_>,
    range: Range<u32>,
    rel_ctm: [f32; 6],
    depth: u8,
    ancestors: &mut [usize; (MAX_TREE_DEPTH as usize) + 2],
    budget: &mut usize,
) -> Option<[f32; 4]> {
    if depth > MAX_TREE_DEPTH || *budget == 0 {
        return None;
    }
    let mut acc: Option<[f32; 4]> = None;
    let start = range.start as usize;
    let end = (range.end as usize).min(eval.nodes.len());
    for idx in start..end {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        match &eval.nodes[idx] {
            IrNode::Group(g) => {
                let d = depth as usize;
                if ancestors[..d].contains(&idx) {
                    continue;
                }
                ancestors[d] = idx;
                if !g.visible {
                    continue;
                }
                let ctm = mul_affine(rel_ctm, g.transform);
                if let Some(b) = eval_group_bbox_with_ctm(
                    eval,
                    g.children.clone(),
                    ctm,
                    depth + 1,
                    ancestors,
                    budget,
                ) {
                    acc = union_bounds(acc, Some(b));
                }
            }
            IrNode::Shape(s) => {
                if !s.visible {
                    continue;
                }
                let ctm = mul_affine(rel_ctm, s.transform);
                if let Some(b) = crate::geom::ir_geom_transformed_tight_bounds(&s.geom, ctm) {
                    acc = union_bounds(acc, Some(b));
                }
            }
        }
    }
    acc
}

#[cfg(feature = "alloc")]
fn apply_alpha_mask_to_pixmap(pm: &mut Pixmap, mask: &[u8]) {
    let data = pm.data_mut();
    for (px, &m) in data.as_chunks_mut::<4>().0.iter_mut().zip(mask.iter()) {
        if m == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
            px[3] = 0;
        } else if m < 255 {
            let mu = m as u32;
            px[0] = div255(px[0] as u32 * mu);
            px[1] = div255(px[1] as u32 * mu);
            px[2] = div255(px[2] as u32 * mu);
            px[3] = div255(px[3] as u32 * mu);
        }
    }
}

#[cfg(feature = "alloc")]
pub(crate) fn ir_geom_tight_bounds(geom: &IrGeom) -> Option<[f32; 4]> {
    match geom {
        IrGeom::Rect { x, y, w, h, rx, ry } => geom_tight_bounds(GeomRef::Rect {
            x: *x,
            y: *y,
            w: *w,
            h: *h,
            rx: *rx,
            ry: *ry,
        }),
        IrGeom::Circle { cx, cy, r } => geom_tight_bounds(GeomRef::Circle {
            cx: *cx,
            cy: *cy,
            r: *r,
        }),
        IrGeom::Ellipse { cx, cy, rx, ry } => geom_tight_bounds(GeomRef::Ellipse {
            cx: *cx,
            cy: *cy,
            rx: *rx,
            ry: *ry,
        }),
        IrGeom::Line { x1, y1, x2, y2 } => geom_tight_bounds(GeomRef::Line {
            x1: *x1,
            y1: *y1,
            x2: *x2,
            y2: *y2,
        }),
        IrGeom::Path(cmds) => crate::geom::path_tight_bounds(cmds.iter().copied()),
    }
}
