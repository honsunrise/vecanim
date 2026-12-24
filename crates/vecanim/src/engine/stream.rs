use super::*;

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
    let w = surface.width();
    let h = surface.height();
    render_stream_tile_with_codec(asset, w, h, 0, 0, opts, surface, cells, overrides, clip_buf, None)
}

/// Renders a `VA01` [`AssetRef`] (including `VA01 v5` `QPathGopChain` and `BlockCompression::Lz4`
/// assets) directly onto `surface` with **zero heap allocation**, using an optional caller-owned
/// [`StreamCodecScratch`].
#[allow(clippy::too_many_arguments)]
pub fn render_stream_with_codec<'a, 'o>(
    asset: &AssetRef<'a>,
    opts: RenderOptions,
    surface: &mut impl Surface,
    cells: &mut [CellNode],
    overrides: &mut [NodeOverride<'o>],
    clip_buf: Option<&mut [u8]>,
    codec_scratch: Option<&'o mut StreamCodecScratch<'_>>,
) -> Result<(), IrError>
where
    'a: 'o,
{
    let w = surface.width();
    let h = surface.height();
    render_stream_tile_with_codec(asset, w, h, 0, 0, opts, surface, cells, overrides, clip_buf, codec_scratch)
}

/// Renders a sub-tile `(tile_x, tile_y)` of a `(full_width x full_height)` viewport directly
/// from Flash/ROM onto `surface` (whose dimensions define the tile size) with zero heap allocation.
///
/// Enables tiled strip rendering on low-RAM displays and parallel multi-core tile rasterization.
#[allow(clippy::too_many_arguments)]
pub fn render_stream_tile<'a>(
    asset: &AssetRef<'a>,
    full_width: u32,
    full_height: u32,
    tile_x: i32,
    tile_y: i32,
    opts: RenderOptions,
    surface: &mut impl Surface,
    cells: &mut [CellNode],
    overrides: &mut [NodeOverride<'a>],
    clip_buf: Option<&mut [u8]>,
) -> Result<(), IrError> {
    render_stream_tile_with_codec(
        asset,
        full_width,
        full_height,
        tile_x,
        tile_y,
        opts,
        surface,
        cells,
        overrides,
        clip_buf,
        None,
    )
}

/// Renders a sub-tile `(tile_x, tile_y)` of a `(full_width x full_height)` viewport directly
/// onto `surface` with zero heap allocation, supporting all `VA01 v5` codecs via `codec_scratch`.
#[allow(clippy::too_many_arguments)]
pub fn render_stream_tile_with_codec<'a, 'o>(
    asset: &AssetRef<'a>,
    full_width: u32,
    full_height: u32,
    tile_x: i32,
    tile_y: i32,
    opts: RenderOptions,
    surface: &mut impl Surface,
    cells: &mut [CellNode],
    overrides: &mut [NodeOverride<'o>],
    clip_buf: Option<&mut [u8]>,
    codec_scratch: Option<&'o mut StreamCodecScratch<'_>>,
) -> Result<(), IrError>
where
    'a: 'o,
{
    if surface.width() == 0 || surface.height() == 0 {
        return Ok(());
    }
    let mut view_box = asset.scene.eval_overrides_into_with_scratch(
        asset.view_box,
        opts.resolved_time_ms(),
        overrides,
        codec_scratch,
    )?;
    if opts.apply_bleed
        && let Some(anim) = asset.anim
    {
        expand_view_box_in_place(&mut view_box, anim.bleed_fraction);
    }
    let Some(mut root_ctm) = fit_view_box(view_box, full_width, full_height) else {
        return Ok(());
    };
    root_ctm[4] -= tile_x as f32;
    root_ctm[5] -= tile_y as f32;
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
    ctx.draw_range(asset.scene.root_children.clone(), root_ctm, 1.0, surface, clip_buf, false, 0)
}

pub(super) struct StreamCtx<'a, 'o, 's>
where
    'a: 'o,
{
    scene: &'s SceneRef<'a>,
    overrides: &'s [NodeOverride<'o>],
    current_color: [u8; 4],
    stroke_override: Option<f32>,
    cells: &'s mut [CellNode],
    ancestors: [u32; (MAX_TREE_DEPTH as usize) * 2 + 2],
    visit_budget: usize,
}

impl<'a, 'o> StreamCtx<'a, 'o, '_>
where
    'a: 'o,
{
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
                            let ok = self.rasterize_stream_clip(cid, ctm, w, h, buf, |ctx| {
                                ctx.stream_group_bbox(g.children.clone(), 0)
                            })?;
                            self.draw_range(g.children, ctm, op, surface, Some(buf), ok, depth + 1)?;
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
                },
                NodeRef::Shape(s) => {
                    let mut s: ShapeRef<'o> = s;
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
                            let ok = self
                                .rasterize_stream_clip(cid, ctm, w, h, buf, |_| geom_tight_bounds(s.geom))?;
                            let active_mask = if ok { Some(&buf[..px_n]) } else { None };
                            self.paint_stream_shape(&s, ctm, op, surface, active_mask)?;
                        }
                    } else {
                        let active_mask = if clip_active {
                            clip_buf.as_deref().map(|b| &b[..(w as usize) * (h as usize)])
                        } else {
                            None
                        };
                        self.paint_stream_shape(&s, ctm, op, surface, active_mask)?;
                    }
                },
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
            let bounds = device_xy_bounds(geom_tight_bounds(item.geom), item_ctm, 1.0, 1.0);
            let rule = if item.even_odd {
                FillRule::EvenOdd
            } else {
                FillRule::Winding
            };
            rasterize_banded(
                width,
                height,
                bounds,
                rule,
                cells,
                None,
                FilledGeom {
                    geom: item.geom,
                    ctm: item_ctm,
                },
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
        self.stream_group_bbox_with_ctm(range, IDENTITY_TRANSFORM, depth, &mut ancestors, &mut budget)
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
                    if let Some(b) =
                        self.stream_group_bbox_with_ctm(g.children, ctm, depth + 1, ancestors, budget)
                    {
                        acc = union_bounds(acc, Some(b));
                    }
                },
                NodeRef::Shape(s) => {
                    let mut s: ShapeRef<'o> = s;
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
                },
            }
        }
        acc
    }

    fn paint_stream_shape(
        &mut self,
        s: &ShapeRef<'o>,
        ctm: [f32; 6],
        node_opacity: f32,
        surface: &mut impl Surface,
        clip_mask: Option<&[u8]>,
    ) -> Result<(), IrError> {
        let fast_bounds = geom_fast_bounds(s.geom);
        if s.paint_order_stroke_first {
            self.paint_stream_stroke(s, fast_bounds, ctm, node_opacity, surface, clip_mask)?;
            self.paint_stream_fill(s, fast_bounds, ctm, node_opacity, surface, clip_mask)?;
        } else {
            self.paint_stream_fill(s, fast_bounds, ctm, node_opacity, surface, clip_mask)?;
            self.paint_stream_stroke(s, fast_bounds, ctm, node_opacity, surface, clip_mask)?;
        }
        Ok(())
    }

    fn paint_stream_fill(
        &mut self,
        s: &ShapeRef<'o>,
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
            || geom_tight_bounds(s.geom),
            |_| grad_opt.map(GradientInput::Stream),
        ) else {
            return Ok(());
        };
        let rule = if s.fill_rule_evenodd {
            FillRule::EvenOdd
        } else {
            FillRule::Winding
        };
        let bounds = device_xy_bounds(local_bounds, ctm, 1.0, 1.0);
        let clip_ref = clip_mask.map(|m| ClipMaskRef::full(m, surface.width(), surface.height()));
        match shader {
            ResolvedShader::Solid(rgba) => {
                rasterize_banded(
                    surface.width(),
                    surface.height(),
                    bounds,
                    rule,
                    self.cells,
                    clip_ref,
                    FilledGeom { geom: s.geom, ctm },
                    |y, x, len, cov| surface.blend_solid_span(y, x, len, rgba, cov),
                );
            },
            _ => {
                let mut row_cache = (u32::MAX, [0u8; 4]);
                rasterize_banded(
                    surface.width(),
                    surface.height(),
                    bounds,
                    rule,
                    self.cells,
                    clip_ref,
                    FilledGeom { geom: s.geom, ctm },
                    |y, x, len, cov| shader.shade_span(y, x, len, cov, &mut row_cache, surface),
                );
            },
        }
        Ok(())
    }

    fn paint_stream_stroke(
        &mut self,
        s: &ShapeRef<'o>,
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
            || geom_tight_bounds(s.geom),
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
        let (pad_x, pad_y) = stroke_device_pad_xy(width, s.stroke_miterlimit, ctm);
        let bounds = device_xy_bounds(local_bounds, ctm, pad_x, pad_y);
        let clip_ref = clip_mask.map(|m| ClipMaskRef::full(m, surface.width(), surface.height()));
        match shader {
            ResolvedShader::Solid(rgba) => {
                rasterize_banded(
                    surface.width(),
                    surface.height(),
                    bounds,
                    FillRule::Winding,
                    self.cells,
                    clip_ref,
                    StrokedGeom {
                        geom: s.geom,
                        style,
                        ctm,
                    },
                    |y, x, len, cov| surface.blend_solid_span(y, x, len, rgba, cov),
                );
            },
            _ => {
                let mut row_cache = (u32::MAX, [0u8; 4]);
                rasterize_banded(
                    surface.width(),
                    surface.height(),
                    bounds,
                    FillRule::Winding,
                    self.cells,
                    clip_ref,
                    StrokedGeom {
                        geom: s.geom,
                        style,
                        ctm,
                    },
                    |y, x, len, cov| shader.shade_span(y, x, len, cov, &mut row_cache, surface),
                );
            },
        }
        Ok(())
    }
}
