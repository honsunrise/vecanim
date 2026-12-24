use super::*;

// ============================================================================
// Full-featured `alloc` compositing renderer (groups, nested clips, masks)
// ============================================================================

/// Reusable scratch buffers for `alloc` rendering.
///
/// Reuses evaluated scene node vectors (including path/dash capacities), rasterizer cells,
/// and temporary mask/compositing buffers across frames.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, Default)]
pub struct RenderScratch {
    pub(super) nodes: Vec<IrNode>,
    pub(super) cells: Vec<CellNode>,
    pub(super) mask_pool: Vec<Vec<u8>>,
    pub(super) pixmap_pool: Vec<Vec<u8>>,
}

#[cfg(feature = "alloc")]
impl RenderScratch {
    /// Pre-allocates rasterizer cell and mask buffers up front (useful on embedded targets
    /// to pin hot scratch buffers in fast internal SRAM before loading larger assets).
    pub fn with_capacity(cell_count: usize, mask_buffers: usize, mask_bytes: usize) -> Self {
        let mut cells = Vec::new();
        cells.resize(cell_count.max(256), CellNode::default());
        let mut mask_pool = Vec::with_capacity(mask_buffers);
        for _ in 0..mask_buffers {
            mask_pool.push(Vec::with_capacity(mask_bytes));
        }
        Self {
            nodes: Vec::with_capacity(32),
            cells,
            mask_pool,
            pixmap_pool: Vec::with_capacity(2),
        }
    }

    /// Fallibly pre-allocates rasterizer cell and mask buffers up front without panicking on
    /// capacity overflow or out-of-memory (intended for FFI and untrusted capacity callers).
    pub fn try_with_capacity(cell_count: usize, mask_buffers: usize, mask_bytes: usize) -> Option<Self> {
        const MAX_SCRATCH_BYTES: usize = 256 * 1024 * 1024;
        let target_cells = cell_count.max(256);
        let cell_bytes = target_cells.checked_mul(core::mem::size_of::<CellNode>())?;
        let total_mask_bytes = mask_buffers.checked_mul(mask_bytes)?;
        if cell_bytes.checked_add(total_mask_bytes)? > MAX_SCRATCH_BYTES || mask_buffers > 64 {
            return None;
        }
        let mut cells = Vec::new();
        cells.try_reserve_exact(target_cells).ok()?;
        cells.resize(target_cells, CellNode::default());
        let mut mask_pool = Vec::new();
        mask_pool.try_reserve_exact(mask_buffers).ok()?;
        for _ in 0..mask_buffers {
            let mut m = Vec::new();
            m.try_reserve_exact(mask_bytes).ok()?;
            mask_pool.push(m);
        }
        let mut nodes = Vec::new();
        nodes.try_reserve_exact(32).ok()?;
        let mut pixmap_pool = Vec::new();
        pixmap_pool.try_reserve_exact(2).ok()?;
        Some(Self {
            nodes,
            cells,
            mask_pool,
            pixmap_pool,
        })
    }

    /// Pre-allocates an offscreen RGBA pixmap buffer in the internal pool (callable up to 4 times
    /// for nested groups on embedded targets to pin compositing surfaces in fast internal SRAM).
    pub fn reserve_pixmap(&mut self, bytes: usize) {
        let _ = self.try_reserve_pixmap(bytes);
    }

    /// Fallibly pre-allocates an offscreen RGBA pixmap buffer without panicking on capacity overflow.
    pub fn try_reserve_pixmap(&mut self, bytes: usize) -> bool {
        const MAX_PIXMAP_BYTES: usize = 256 * 1024 * 1024;
        if bytes > MAX_PIXMAP_BYTES {
            return false;
        }
        if self.pixmap_pool.len() < 4 && bytes > 0 {
            let mut buf = Vec::new();
            if buf.try_reserve_exact(bytes).is_err() {
                return false;
            }
            self.pixmap_pool.push(buf);
        }
        true
    }

    /// Returns the base pointer of the internal cell buffer (for memory placement diagnostics).
    #[inline]
    pub fn cells_ptr(&self) -> *const CellNode {
        self.cells.as_ptr()
    }

    /// Mutable access to the internal cell buffer so callers can reuse it for streaming renders.
    #[inline]
    pub fn cells_mut(&mut self) -> &mut [CellNode] {
        &mut self.cells
    }

    /// Mutable raw byte view (`cells.len() * 16` bytes) of the internal cell buffer so non-vector
    /// passes (such as Route B MCU texture staging) can temporarily reuse pinned internal SRAM.
    /// Zeroes the buffer via [`Self::clear_cells_after_raw_bytes`] before subsequent vector use.
    #[inline]
    pub fn cells_bytes_mut(&mut self) -> &mut [u8] {
        let byte_len = self.cells.len() * core::mem::size_of::<CellNode>();
        // SAFETY: `CellNode` is `#[repr(transparent)]` over `[i32; 4]` (16 POD bytes, no padding).
        unsafe { core::slice::from_raw_parts_mut(self.cells.as_mut_ptr().cast::<u8>(), byte_len) }
    }

    /// Restores the zeroed invariant on `cells` after temporary raw-byte reuse.
    #[inline]
    pub fn clear_cells_after_raw_bytes(&mut self, dirty_bytes: usize) {
        let dirty_cells = dirty_bytes
            .div_ceil(core::mem::size_of::<CellNode>())
            .min(self.cells.len());
        self.cells[..dirty_cells].fill(CellNode::default());
    }
}

/// Renders a decoded [`CompiledAsset`] onto any [`Surface`] with full offscreen compositing
/// (isolated group opacity, nested `clipPath`, luminance/alpha `<mask>` and Lottie track mattes).
///
/// Returns `false` when `asset.payload` is [`IrPayload::BakedFrames`] or surface dimensions are zero.
#[cfg(feature = "alloc")]
pub fn render_asset(asset: &CompiledAsset, opts: RenderOptions, surface: &mut impl Surface) -> bool {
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
    render_asset_tile_with_scratch(asset, w, h, 0, 0, opts, surface, scratch)
}

/// Evaluates `asset` at the timestamp in `opts` into `scratch_nodes`, returning a reusable
/// [`EvaluatedScene`] that can be rasterized across multiple tiles or CPU cores in parallel
/// via [`render_evaluated_tile_with_scratch`].
///
/// Callers reusing `scratch_nodes` across different assets must call `scratch_nodes.clear()`
/// whenever switching to a different [`CompiledAsset`] so static nodes are re-initialized.
#[cfg(feature = "alloc")]
pub fn eval_asset_into<'a>(
    asset: &'a CompiledAsset,
    opts: RenderOptions,
    scratch_nodes: &'a mut Vec<IrNode>,
) -> Option<EvaluatedScene<'a>> {
    let IrPayload::Vector(scene) = &asset.payload else {
        return None;
    };
    let mut eval = match opts.resolved_time_ms() {
        Some(t_ms) => scene.eval_at_into_reuse(asset.view_box, t_ms, scratch_nodes),
        None => scene.eval_static_into(asset.view_box, scratch_nodes),
    };
    if opts.apply_bleed
        && let Some(anim) = asset.anim
    {
        expand_view_box_in_place(&mut eval.view_box, anim.bleed_fraction);
    }
    Some(eval)
}

/// Returns `true` when an unclipped/unmasked translucent group contains at most 1 visible leaf
/// shape (without both fill+stroke), so group opacity can fold directly into that single shape
/// without allocating an isolated offscreen RGBA8888 `Pixmap`.
#[cfg(feature = "alloc")]
pub(super) fn group_allows_opacity_fold(
    eval: &EvaluatedScene<'_>,
    range: Range<u32>,
    stroke_override: Option<f32>,
    depth: u8,
) -> bool {
    let mut visible_leaves = 0usize;
    count_foldable_leaves(eval, range, stroke_override, depth, &mut visible_leaves) && visible_leaves <= 1
}

#[cfg(feature = "alloc")]
pub(super) fn count_foldable_leaves(
    eval: &EvaluatedScene<'_>,
    range: Range<u32>,
    stroke_override: Option<f32>,
    depth: u8,
    count: &mut usize,
) -> bool {
    if depth > MAX_TREE_DEPTH {
        return false;
    }
    let start = range.start as usize;
    let end = (range.end as usize).min(eval.nodes.len());
    for idx in start..end {
        match &eval.nodes[idx] {
            IrNode::Group(cg) => {
                if !cg.visible || cg.opacity <= 0.0 {
                    continue;
                }
                if cg.mask_id.is_some() || cg.clip_id.is_some() {
                    return false;
                }
                if !count_foldable_leaves(eval, cg.children.clone(), stroke_override, depth + 1, count) {
                    return false;
                }
            },
            IrNode::Shape(cs) => {
                if !cs.visible || cs.opacity <= 0.0 {
                    continue;
                }
                if cs.mask_id.is_some() || cs.clip_id.is_some() {
                    return false;
                }
                let has_fill = !matches!(cs.fill, IrPaint::None);
                let has_stroke =
                    !matches!(cs.stroke, IrPaint::None) && stroke_override.unwrap_or(cs.stroke_width) > 0.0;
                if has_fill && has_stroke {
                    return false;
                }
                if has_fill || has_stroke {
                    *count += 1;
                    if *count > 1 {
                        return false;
                    }
                }
            },
        }
    }
    true
}

/// Precomputes conservative local bounding hulls `[min_x, min_y, max_x, max_y]` aligned 1:1
/// with `eval.nodes` into `out` so multi-tile / multi-core callers of
/// [`render_evaluated_tile_with_bounds`] can cull shapes and simple unclipped groups in O(1)
/// without re-scanning path commands per tile.
#[cfg(feature = "alloc")]
pub fn compute_evaluated_fast_bounds(eval: &EvaluatedScene<'_>, out: &mut Vec<Option<[f32; 4]>>) {
    out.clear();
    out.resize(eval.nodes.len(), None);
    for (idx, node) in eval.nodes.iter().enumerate() {
        if let IrNode::Shape(s) = node {
            out[idx] = ir_geom_fast_bounds(&s.geom);
        }
    }
    for idx in (0..eval.nodes.len()).rev() {
        let IrNode::Group(g) = &eval.nodes[idx] else {
            continue;
        };
        if g.clip_id.is_some() || g.mask_id.is_some() {
            continue;
        }
        let start = g.children.start as usize;
        let end = (g.children.end as usize).min(eval.nodes.len());
        if start >= end {
            continue;
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut all_valid = true;
        for (child_node, &child_bounds) in eval.nodes[start..end].iter().zip(&out[start..end]) {
            match child_node {
                IrNode::Shape(cs) => {
                    if !cs.visible || cs.opacity <= 0.0 {
                        continue;
                    }
                    if !matches!(cs.stroke, IrPaint::None) || cs.clip_id.is_some() || cs.mask_id.is_some() {
                        all_valid = false;
                        break;
                    }
                    if let Some(cb) = child_bounds {
                        if let Some((x0, y0, x1, y1)) = transform_local_bounds(cb, cs.transform) {
                            min_x = min_x.min(x0);
                            min_y = min_y.min(y0);
                            max_x = max_x.max(x1);
                            max_y = max_y.max(y1);
                        } else {
                            all_valid = false;
                            break;
                        }
                    }
                },
                IrNode::Group(cg) => {
                    if !cg.visible || cg.opacity <= 0.0 {
                        continue;
                    }
                    if let Some(cb) = child_bounds
                        && let Some((x0, y0, x1, y1)) = transform_local_bounds(cb, cg.transform)
                    {
                        min_x = min_x.min(x0);
                        min_y = min_y.min(y0);
                        max_x = max_x.max(x1);
                        max_y = max_y.max(y1);
                    } else {
                        all_valid = false;
                        break;
                    }
                },
            }
        }
        if all_valid && min_x <= max_x && min_y <= max_y {
            out[idx] = Some([min_x, min_y, max_x, max_y]);
        }
    }
}

#[cfg(feature = "alloc")]
#[inline]
pub(super) fn transform_local_bounds(b: [f32; 4], m: [f32; 6]) -> Option<(f32, f32, f32, f32)> {
    let corners = [(b[0], b[1]), (b[2], b[1]), (b[0], b[3]), (b[2], b[3])];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (x, y) in corners {
        let (tx, ty) = vecanim_ir::transform_point(m, x, y);
        if !tx.is_finite() || !ty.is_finite() {
            return None;
        }
        min_x = min_x.min(tx);
        min_y = min_y.min(ty);
        max_x = max_x.max(tx);
        max_y = max_y.max(ty);
    }
    Some((min_x, min_y, max_x, max_y))
}

/// Renders a sub-tile `(tile_x, tile_y)` of a pre-evaluated [`EvaluatedScene`] onto `surface`.
///
/// Paired with [`eval_asset_into`], this lets multi-core renderers evaluate animation tracks
/// once per frame and rasterize disjoint tiles concurrently with zero duplicated evaluation.
#[cfg(feature = "alloc")]
#[allow(clippy::too_many_arguments)]
pub fn render_evaluated_tile_with_scratch(
    asset: &CompiledAsset,
    eval: &EvaluatedScene<'_>,
    full_width: u32,
    full_height: u32,
    tile_x: i32,
    tile_y: i32,
    opts: RenderOptions,
    surface: &mut impl Surface,
    scratch: &mut RenderScratch,
) -> bool {
    render_evaluated_tile_with_bounds(
        asset,
        eval,
        None,
        full_width,
        full_height,
        tile_x,
        tile_y,
        opts,
        surface,
        scratch,
    )
}

/// Renders a sub-tile `(tile_x, tile_y)` of a pre-evaluated [`EvaluatedScene`] onto `surface`,
/// using optional precomputed per-node local bounding hulls `node_bounds` (from
/// [`compute_evaluated_fast_bounds`] or `vecanim-rig`) for O(1) tile culling.
#[cfg(feature = "alloc")]
#[allow(clippy::too_many_arguments)]
pub fn render_evaluated_tile_with_bounds(
    asset: &CompiledAsset,
    eval: &EvaluatedScene<'_>,
    node_bounds: Option<&[Option<[f32; 4]>]>,
    full_width: u32,
    full_height: u32,
    tile_x: i32,
    tile_y: i32,
    opts: RenderOptions,
    surface: &mut impl Surface,
    scratch: &mut RenderScratch,
) -> bool {
    render_evaluated_subrange_tile_with_bounds(
        asset,
        eval,
        eval.scene.root_children.clone(),
        1.0,
        node_bounds,
        full_width,
        full_height,
        tile_x,
        tile_y,
        opts,
        surface,
        scratch,
    )
}

/// Renders an explicit `root_range` of nodes from a pre-evaluated [`EvaluatedScene`] onto the
/// tile `(tile_x, tile_y)` inside `(full_width x full_height)` without cloning the underlying
/// [`vecanim_ir::IrScene`] (used by hybrid rig `VectorRef` layers).
#[cfg(feature = "alloc")]
#[allow(clippy::too_many_arguments)]
pub fn render_evaluated_subrange_tile_with_bounds(
    asset: &CompiledAsset,
    eval: &EvaluatedScene<'_>,
    root_range: Range<u32>,
    root_opacity: f32,
    node_bounds: Option<&[Option<[f32; 4]>]>,
    full_width: u32,
    full_height: u32,
    tile_x: i32,
    tile_y: i32,
    opts: RenderOptions,
    surface: &mut impl Surface,
    scratch: &mut RenderScratch,
) -> bool {
    let w = surface.width();
    let h = surface.height();
    if w == 0 || h == 0 || full_width == 0 || full_height == 0 {
        return false;
    }
    let op = if root_opacity.is_finite() {
        root_opacity.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if op <= 0.0 {
        return true;
    }
    let Some(mut root_ctm) = fit_view_box(eval.view_box, full_width, full_height) else {
        return false;
    };
    root_ctm[4] -= tile_x as f32;
    root_ctm[5] -= tile_y as f32;

    if scratch.cells.is_empty() {
        scratch.cells.resize(DEFAULT_ALLOC_CELLS, CellNode::default());
    }
    let valid_bounds = node_bounds.filter(|b| b.len() == eval.nodes.len());
    let mut ctx = AllocCtx {
        eval,
        node_bounds: valid_bounds,
        current_color: resolve_current_color(asset.is_no_derivatives(), opts),
        stroke_override: resolve_stroke_override(asset.is_no_derivatives(), opts),
        cells: &mut scratch.cells,
        mask_pool: &mut scratch.mask_pool,
        pixmap_pool: &mut scratch.pixmap_pool,
        ancestors: [0; (MAX_TREE_DEPTH as usize) * 2 + 2],
        visit_budget: eval.nodes.len().saturating_mul(16).max(512),
    };
    ctx.draw_range_to_surface(root_range, root_ctm, op, surface, None, 0, 0);
    true
}

/// Renders a sub-tile `(tile_x, tile_y)` of a `(full_width x full_height)` viewport onto
/// `surface` (whose dimensions define the tile size), reusing `scratch` storage across frames.
///
/// The rendered pixels are bit-identical to cropping a full `(full_width x full_height)` render,
/// enabling parallel multi-core half/band rendering and low-RAM tiled display output.
#[cfg(feature = "alloc")]
#[allow(clippy::too_many_arguments)]
pub fn render_asset_tile_with_scratch(
    asset: &CompiledAsset,
    full_width: u32,
    full_height: u32,
    tile_x: i32,
    tile_y: i32,
    opts: RenderOptions,
    surface: &mut impl Surface,
    scratch: &mut RenderScratch,
) -> bool {
    let w = surface.width();
    let h = surface.height();
    if w == 0 || h == 0 || full_width == 0 || full_height == 0 {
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
    let Some(mut root_ctm) = fit_view_box(eval.view_box, full_width, full_height) else {
        return false;
    };
    root_ctm[4] -= tile_x as f32;
    root_ctm[5] -= tile_y as f32;

    if scratch.cells.is_empty() {
        scratch.cells.resize(DEFAULT_ALLOC_CELLS, CellNode::default());
    }
    let mut ctx = AllocCtx {
        eval: &eval,
        node_bounds: None,
        current_color: resolve_current_color(asset.is_no_derivatives(), opts),
        stroke_override: resolve_stroke_override(asset.is_no_derivatives(), opts),
        cells: &mut scratch.cells,
        mask_pool: &mut scratch.mask_pool,
        pixmap_pool: &mut scratch.pixmap_pool,
        ancestors: [0; (MAX_TREE_DEPTH as usize) * 2 + 2],
        visit_budget: eval.nodes.len().saturating_mul(16).max(512),
    };
    ctx.draw_range_to_surface(scene.root_children.clone(), root_ctm, 1.0, surface, None, 0, 0);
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
pub(super) struct AllocCtx<'a, 'c> {
    pub(super) eval: &'a EvaluatedScene<'a>,
    pub(super) node_bounds: Option<&'a [Option<[f32; 4]>]>,
    pub(super) current_color: [u8; 4],
    pub(super) stroke_override: Option<f32>,
    pub(super) cells: &'c mut [CellNode],
    pub(super) mask_pool: &'c mut Vec<Vec<u8>>,
    pub(super) pixmap_pool: &'c mut Vec<Vec<u8>>,
    pub(super) ancestors: [usize; (MAX_TREE_DEPTH as usize) * 2 + 2],
    pub(super) visit_budget: usize,
}

#[cfg(feature = "alloc")]
impl<'a> AllocCtx<'a, '_> {
    #[inline]
    pub(super) fn take_mask_buf(&mut self, len: usize, fill: u8) -> Vec<u8> {
        let mut buf = take_best_fit_buf(self.mask_pool, len);
        buf.clear();
        buf.resize(len, fill);
        buf
    }

    #[inline]
    pub(super) fn put_mask_buf(&mut self, buf: Vec<u8>) {
        if self.mask_pool.len() < 8 {
            self.mask_pool.push(buf);
        }
    }

    #[inline]
    pub(super) fn take_pixmap(&mut self, width: u32, height: u32) -> Option<Pixmap> {
        let needed = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        let backing = take_best_fit_buf(self.pixmap_pool, needed);
        Pixmap::from_reused_vec(width, height, backing)
    }

    #[inline]
    pub(super) fn put_pixmap(&mut self, pm: Pixmap) {
        if self.pixmap_pool.len() < 4 {
            self.pixmap_pool.push(pm.into_vec());
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_range_to_surface(
        &mut self,
        range: Range<u32>,
        parent_ctm: [f32; 6],
        inherited_opacity: f32,
        target: &mut impl Surface,
        clip_mask: Option<ClipMaskRef<'_>>,
        depth: u8,
        mask_depth: u8,
    ) {
        if depth > MAX_TREE_DEPTH.saturating_mul(2) || mask_depth > MAX_MASK_DEPTH || self.visit_budget == 0 {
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
                    let eff_group_op = (inherited_opacity * g.opacity).clamp(0.0, 1.0);
                    if !g.visible || eff_group_op <= 0.0 {
                        continue;
                    }
                    let ctm = mul_affine(parent_ctm, g.transform);
                    let eval = self.eval;
                    let can_fold_opacity = g.mask_id.is_none()
                        && g.clip_id.is_none()
                        && (g.opacity >= 1.0 - 1e-4
                            || (tw <= crate::raster::MAX_SURFACE_DIM
                                && th <= crate::raster::MAX_SURFACE_DIM
                                && group_allows_opacity_fold(
                                    eval,
                                    g.children.clone(),
                                    self.stroke_override,
                                    0,
                                )));
                    let needs_offscreen = !can_fold_opacity;
                    if !needs_offscreen {
                        let tw_i = tw.min(i32::MAX as u32) as i32;
                        let th_i = th.min(i32::MAX as u32) as i32;
                        if let Some(Some(gb)) = self.node_bounds.and_then(|b| b.get(idx))
                            && let Some((x0, y0, x1, y1)) = device_xy_bounds(Some(*gb), ctm, 1.0, 1.0)
                            && (x1 <= 0 || x0 >= tw_i || y1 <= 0 || y0 >= th_i)
                        {
                            continue;
                        }
                        self.draw_range_to_surface(
                            g.children.clone(),
                            ctm,
                            eff_group_op,
                            target,
                            clip_mask,
                            depth + 1,
                            mask_depth,
                        );
                    } else {
                        let dev_bounds =
                            eval_range_device_bounds(eval, g.children.clone(), ctm, self.stroke_override, 0);
                        let Some((mut rx0, mut ry0, mut rw, mut rh)) = clamped_dirty_rect(dev_bounds, tw, th)
                        else {
                            continue;
                        };
                        if let Some(cm) = clip_mask {
                            let Some(clamped) =
                                intersect_rects((rx0, ry0, rw, rh), (cm.x0, cm.y0, cm.width, cm.height))
                            else {
                                continue;
                            };
                            (rx0, ry0, rw, rh) = clamped;
                        }
                        let local_ctm = mul_affine([1.0, 0.0, 0.0, 1.0, -(rx0 as f32), -(ry0 as f32)], ctm);

                        // Fast path: opaque group with only a mask (no clip, opacity == 1.0).
                        // Evaluate the compact 1-bpp mask first so tiles where the mask is all-zero
                        // skip the entire group and tiles where the mask is all-255 render directly
                        // onto `target` with zero offscreen RGBA Pixmap allocation or blit.
                        let mut skip_group = false;
                        let prebuilt_mask = if g.opacity >= 1.0 - 1e-4 && g.clip_id.is_none() {
                            if let Some(mid) = g.mask_id {
                                let mask_alpha = self.build_mask_alpha(
                                    mid,
                                    local_ctm,
                                    rw,
                                    rh,
                                    || eval_group_bbox(eval, g.children.clone(), 0),
                                    mask_depth + 1,
                                );
                                match mask_alpha {
                                    Some(buf) => match mask_uniform_value(&buf) {
                                        Some(0) => {
                                            self.put_mask_buf(buf);
                                            skip_group = true;
                                            Some(None)
                                        },
                                        // Full-white mask omits per-pixel modulation while preserving
                                        // offscreen RGBA8888 group compositing parity across surfaces.
                                        Some(255) => {
                                            self.put_mask_buf(buf);
                                            Some(None)
                                        },
                                        _ => Some(Some(buf)),
                                    },
                                    None => Some(None),
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if skip_group {
                            continue;
                        }

                        let Some(mut scratch) = self.take_pixmap(rw, rh) else {
                            if let Some(Some(buf)) = prebuilt_mask {
                                self.put_mask_buf(buf);
                            }
                            continue;
                        };
                        self.draw_range_to_surface(
                            g.children.clone(),
                            local_ctm,
                            1.0,
                            &mut scratch,
                            None,
                            depth + 1,
                            mask_depth,
                        );
                        let mut local_mask: Option<Vec<u8>> = None;
                        if let Some(cid) = g.clip_id
                            && let Some(local_clip) =
                                self.build_clip_mask(cid, local_ctm, rw, rh, None, || {
                                    eval_group_bbox(eval, g.children.clone(), 0)
                                })
                        {
                            local_mask = Some(local_clip);
                        }
                        let mask_opt = match prebuilt_mask {
                            Some(m) => m,
                            None => g.mask_id.and_then(|mid| {
                                self.build_mask_alpha(
                                    mid,
                                    local_ctm,
                                    rw,
                                    rh,
                                    || eval_group_bbox(eval, g.children.clone(), 0),
                                    mask_depth + 1,
                                )
                            }),
                        };
                        if let Some(mask_alpha) = mask_opt {
                            if let Some(ref mut lm) = local_mask {
                                for (a, &b) in lm.iter_mut().zip(mask_alpha.iter()) {
                                    *a = div255(*a as u32 * b as u32);
                                }
                                self.put_mask_buf(mask_alpha);
                            } else {
                                local_mask = Some(mask_alpha);
                            }
                        }
                        let op_u8 = roundf(eff_group_op * 255.0) as u8;
                        let parent_alpha = clip_mask.and_then(|m| {
                            if !m.data.is_empty() && m.x0 == 0 && m.y0 == 0 && m.width == tw {
                                Some((m.data, tw))
                            } else {
                                None
                            }
                        });
                        if parent_alpha.is_none()
                            && let Some(m) = clip_mask
                        {
                            if let Some(ref mut lm) = local_mask {
                                intersect_with_parent_clip(lm, rx0, ry0, rw, rh, m);
                            } else {
                                apply_clip_ref_to_pixmap(&mut scratch, rx0, ry0, m);
                            }
                        }
                        blit_premul_pixmap_to_surface(
                            &scratch,
                            rx0,
                            ry0,
                            op_u8,
                            parent_alpha,
                            local_mask.as_deref(),
                            target,
                        );
                        if let Some(lm) = local_mask {
                            self.put_mask_buf(lm);
                        }
                        self.put_pixmap(scratch);
                    }
                },
                IrNode::Shape(s) => {
                    let eff_shape_op = (inherited_opacity * s.opacity).clamp(0.0, 1.0);
                    if !s.visible || eff_shape_op <= 0.0 {
                        continue;
                    }
                    let pre_bounds = self.node_bounds.and_then(|b| b.get(idx).copied());
                    self.draw_shape(s, eff_shape_op, pre_bounds, parent_ctm, target, clip_mask, mask_depth);
                },
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_shape(
        &mut self,
        s: &IrShape,
        shape_opacity: f32,
        pre_bounds: Option<Option<[f32; 4]>>,
        parent_ctm: [f32; 6],
        target: &mut impl Surface,
        clip_mask: Option<ClipMaskRef<'_>>,
        mask_depth: u8,
    ) {
        let tw = target.width();
        let th = target.height();
        let ctm = mul_affine(parent_ctm, s.transform);
        let has_both = !matches!(s.fill, IrPaint::None) && !matches!(s.stroke, IrPaint::None);
        let needs_offscreen =
            has_both && (shape_opacity < 1.0 - 1e-4 || s.clip_id.is_some() || s.mask_id.is_some());

        if !needs_offscreen {
            if s.mask_id.is_none() && s.clip_id.is_none() {
                self.paint_shape_direct(s, pre_bounds, ctm, shape_opacity, target, clip_mask);
                return;
            }
            let dev_bounds = eval_shape_device_bounds(s, ctm, self.stroke_override);
            let Some((mut rx0, mut ry0, mut rw, mut rh)) = clamped_dirty_rect(dev_bounds, tw, th) else {
                return;
            };
            if let Some(cm) = clip_mask {
                let Some(clamped) = intersect_rects((rx0, ry0, rw, rh), (cm.x0, cm.y0, cm.width, cm.height))
                else {
                    return;
                };
                (rx0, ry0, rw, rh) = clamped;
            }
            let local_ctm = mul_affine([1.0, 0.0, 0.0, 1.0, -(rx0 as f32), -(ry0 as f32)], ctm);
            let mut combined: Option<Vec<u8>> = None;

            if let Some(mid) = s.mask_id {
                combined = self.build_mask_alpha(
                    mid,
                    local_ctm,
                    rw,
                    rh,
                    || ir_geom_tight_bounds(&s.geom),
                    mask_depth + 1,
                );
            }
            if let Some(cid) = s.clip_id
                && let Some(local_clip) =
                    self.build_clip_mask(cid, local_ctm, rw, rh, None, || ir_geom_tight_bounds(&s.geom))
            {
                if let Some(ref mut acc) = combined {
                    for (a, &b) in acc.iter_mut().zip(local_clip.iter()) {
                        *a = div255(*a as u32 * b as u32);
                    }
                    self.put_mask_buf(local_clip);
                } else {
                    combined = Some(local_clip);
                }
            }
            if let Some(mut mask_buf) = combined {
                match mask_uniform_value(&mask_buf) {
                    Some(0) => {
                        self.put_mask_buf(mask_buf);
                        return;
                    },
                    Some(255) => {
                        self.put_mask_buf(mask_buf);
                        self.paint_shape_direct(s, pre_bounds, ctm, shape_opacity, target, clip_mask);
                        return;
                    },
                    _ => {},
                }
                if let Some(parent) = clip_mask {
                    intersect_with_parent_clip(&mut mask_buf, rx0, ry0, rw, rh, parent);
                }
                let clip_ref = ClipMaskRef {
                    data: &mask_buf,
                    x0: rx0,
                    y0: ry0,
                    width: rw,
                    height: rh,
                };
                self.paint_shape_direct(s, pre_bounds, ctm, shape_opacity, target, Some(clip_ref));
                self.put_mask_buf(mask_buf);
            } else {
                self.paint_shape_direct(s, pre_bounds, ctm, shape_opacity, target, clip_mask);
            }
        } else {
            let dev_bounds = eval_shape_device_bounds(s, ctm, self.stroke_override);
            let Some((mut rx0, mut ry0, mut rw, mut rh)) = clamped_dirty_rect(dev_bounds, tw, th) else {
                return;
            };
            if let Some(cm) = clip_mask {
                let Some(clamped) = intersect_rects((rx0, ry0, rw, rh), (cm.x0, cm.y0, cm.width, cm.height))
                else {
                    return;
                };
                (rx0, ry0, rw, rh) = clamped;
            }
            let Some(mut scratch) = self.take_pixmap(rw, rh) else {
                return;
            };
            let local_ctm = mul_affine([1.0, 0.0, 0.0, 1.0, -(rx0 as f32), -(ry0 as f32)], ctm);
            self.paint_shape_direct(s, pre_bounds, local_ctm, 1.0, &mut scratch, None);
            let mut local_mask: Option<Vec<u8>> = None;
            if let Some(cid) = s.clip_id
                && let Some(local_clip) =
                    self.build_clip_mask(cid, local_ctm, rw, rh, None, || ir_geom_tight_bounds(&s.geom))
            {
                local_mask = Some(local_clip);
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
                if let Some(ref mut lm) = local_mask {
                    for (a, &b) in lm.iter_mut().zip(mask_alpha.iter()) {
                        *a = div255(*a as u32 * b as u32);
                    }
                    self.put_mask_buf(mask_alpha);
                } else {
                    local_mask = Some(mask_alpha);
                }
            }
            let op_u8 = roundf(shape_opacity.clamp(0.0, 1.0) * 255.0) as u8;
            let parent_alpha = clip_mask.and_then(|m| {
                if !m.data.is_empty() && m.x0 == 0 && m.y0 == 0 && m.width == tw {
                    Some((m.data, tw))
                } else {
                    None
                }
            });
            if parent_alpha.is_none()
                && let Some(m) = clip_mask
            {
                if let Some(ref mut lm) = local_mask {
                    intersect_with_parent_clip(lm, rx0, ry0, rw, rh, m);
                } else {
                    apply_clip_ref_to_pixmap(&mut scratch, rx0, ry0, m);
                }
            }
            blit_premul_pixmap_to_surface(
                &scratch,
                rx0,
                ry0,
                op_u8,
                parent_alpha,
                local_mask.as_deref(),
                target,
            );
            if let Some(lm) = local_mask {
                self.put_mask_buf(lm);
            }
            self.put_pixmap(scratch);
        }
    }

    pub(super) fn paint_shape_direct(
        &mut self,
        s: &IrShape,
        pre_bounds: Option<Option<[f32; 4]>>,
        ctm: [f32; 6],
        node_opacity: f32,
        target: &mut impl Surface,
        clip_mask: Option<ClipMaskRef<'_>>,
    ) {
        let fast_bounds = pre_bounds.unwrap_or_else(|| ir_geom_fast_bounds(&s.geom));
        if s.paint_order_stroke_first {
            self.paint_owned_stroke(s, fast_bounds, ctm, node_opacity, target, clip_mask);
            self.paint_owned_fill(s, fast_bounds, ctm, node_opacity, target, clip_mask);
        } else {
            self.paint_owned_fill(s, fast_bounds, ctm, node_opacity, target, clip_mask);
            self.paint_owned_stroke(s, fast_bounds, ctm, node_opacity, target, clip_mask);
        }
    }

    pub(super) fn paint_owned_fill(
        &mut self,
        s: &IrShape,
        fast_bounds: Option<[f32; 4]>,
        ctm: [f32; 6],
        node_opacity: f32,
        target: &mut impl Surface,
        clip_mask: Option<ClipMaskRef<'_>>,
    ) {
        if matches!(s.fill, IrPaint::None) {
            return;
        }
        let bounds = device_xy_bounds(fast_bounds, ctm, 1.0, 1.0);
        let tw_cap = target.width().min(i32::MAX as u32);
        let th_cap = target.height().min(i32::MAX as u32);
        let (clip_x0, clip_y0, clip_x1, clip_y1) = match clip_mask {
            Some(m) => (
                m.x0.min(i32::MAX as u32) as i32,
                m.y0.min(i32::MAX as u32) as i32,
                m.x0.saturating_add(m.width).min(tw_cap) as i32,
                m.y0.saturating_add(m.height).min(th_cap) as i32,
            ),
            None => (0, 0, tw_cap as i32, th_cap as i32),
        };
        if let Some((x0, y0, x1, y1)) = bounds
            && (x1 <= clip_x0 || x0 >= clip_x1 || y1 <= clip_y0 || y0 >= clip_y1)
        {
            return;
        }
        let alpha = (s.fill_opacity * node_opacity).clamp(0.0, 1.0);
        let grads = &self.eval.scene.gradients;
        let Some(shader) = resolve_paint(
            s.fill,
            alpha,
            self.current_color,
            ctm,
            || ir_geom_tight_bounds(&s.geom),
            |gid| grads.get(gid as usize).map(GradientInput::Owned),
        ) else {
            return;
        };
        // Fast path: unrounded rectangle completely covering the target surface under any
        // affine transform (including rotation/shear, e.g. animated SVG mask white backdrops).
        if clip_mask.is_none()
            && let ResolvedShader::Solid(rgba) = shader
            && let IrGeom::Rect { x, y, w, h, rx, ry } = s.geom
            && w > 0.0
            && h > 0.0
            && (rx <= 0.0 || ry <= 0.0)
            && rect_encloses_viewport(ctm, x, y, w, h, target.width(), target.height())
        {
            let tw = target.width();
            let th = target.height();
            for row in 0..th {
                target.blend_solid_span(row, 0, tw, rgba, 255);
            }
            return;
        }
        let rule = if s.fill_rule_evenodd {
            FillRule::EvenOdd
        } else {
            FillRule::Winding
        };
        match shader {
            ResolvedShader::Solid(rgba) => {
                rasterize_banded(
                    target.width(),
                    target.height(),
                    bounds,
                    rule,
                    self.cells,
                    clip_mask,
                    OwnedFilledGeom { geom: &s.geom, ctm },
                    |y, x, len, cov| target.blend_solid_span(y, x, len, rgba, cov),
                );
            },
            _ => {
                let mut row_cache = (u32::MAX, [0u8; 4]);
                rasterize_banded(
                    target.width(),
                    target.height(),
                    bounds,
                    rule,
                    self.cells,
                    clip_mask,
                    OwnedFilledGeom { geom: &s.geom, ctm },
                    |y, x, len, cov| shader.shade_span(y, x, len, cov, &mut row_cache, target),
                );
            },
        }
    }

    pub(super) fn paint_owned_stroke(
        &mut self,
        s: &IrShape,
        fast_bounds: Option<[f32; 4]>,
        ctm: [f32; 6],
        node_opacity: f32,
        target: &mut impl Surface,
        clip_mask: Option<ClipMaskRef<'_>>,
    ) {
        if matches!(s.stroke, IrPaint::None) {
            return;
        }
        let width = self.stroke_override.unwrap_or(s.stroke_width);
        if !width.is_finite() || width <= 0.0 {
            return;
        }
        let (pad_x, pad_y) = stroke_device_pad_xy(width, s.stroke_miterlimit, ctm);
        let bounds = device_xy_bounds(fast_bounds, ctm, pad_x, pad_y);
        let tw_cap = target.width().min(i32::MAX as u32);
        let th_cap = target.height().min(i32::MAX as u32);
        let (clip_x0, clip_y0, clip_x1, clip_y1) = match clip_mask {
            Some(m) => (
                m.x0.min(i32::MAX as u32) as i32,
                m.y0.min(i32::MAX as u32) as i32,
                m.x0.saturating_add(m.width).min(tw_cap) as i32,
                m.y0.saturating_add(m.height).min(th_cap) as i32,
            ),
            None => (0, 0, tw_cap as i32, th_cap as i32),
        };
        if let Some((x0, y0, x1, y1)) = bounds
            && (x1 <= clip_x0 || x0 >= clip_x1 || y1 <= clip_y0 || y0 >= clip_y1)
        {
            return;
        }
        let alpha = (s.stroke_opacity * node_opacity).clamp(0.0, 1.0);
        let grads = &self.eval.scene.gradients;
        let Some(shader) = resolve_paint(
            s.stroke,
            alpha,
            self.current_color,
            ctm,
            || ir_geom_tight_bounds(&s.geom),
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
        match shader {
            ResolvedShader::Solid(rgba) => {
                rasterize_banded(
                    target.width(),
                    target.height(),
                    bounds,
                    FillRule::Winding,
                    self.cells,
                    clip_mask,
                    OwnedStrokedGeom {
                        geom: &s.geom,
                        style,
                        ctm,
                    },
                    |y, x, len, cov| target.blend_solid_span(y, x, len, rgba, cov),
                );
            },
            _ => {
                let mut row_cache = (u32::MAX, [0u8; 4]);
                rasterize_banded(
                    target.width(),
                    target.height(),
                    bounds,
                    FillRule::Winding,
                    self.cells,
                    clip_mask,
                    OwnedStrokedGeom {
                        geom: &s.geom,
                        style,
                        ctm,
                    },
                    |y, x, len, cov| shader.shade_span(y, x, len, cov, &mut row_cache, target),
                );
            },
        }
    }

    pub(super) fn build_clip_mask(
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
        let mut buf = self.take_mask_buf(len, 0);
        let mut mask_surf = Alpha8Surface::new(width, height, &mut buf)?;

        let cp_ctm = if cp.user_space_on_use {
            mul_affine(ctm, cp.transform)
        } else {
            let b = get_bbox()?;
            let bw = b[2] - b[0];
            let bh = b[3] - b[1];
            if bw <= 0.0 || bh <= 0.0 || !bw.is_finite() || !bh.is_finite() {
                self.put_mask_buf(buf);
                return None;
            }
            mul_affine(mul_affine(ctm, cp.transform), [bw, 0.0, 0.0, bh, b[0], b[1]])
        };
        for item in &cp.items {
            let item_ctm = mul_affine(cp_ctm, item.transform);
            let bounds = device_xy_bounds(ir_geom_fast_bounds(&item.geom), item_ctm, 1.0, 1.0);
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
                self.cells,
                None,
                OwnedFilledGeom {
                    geom: &item.geom,
                    ctm: item_ctm,
                },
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

    pub(super) fn build_mask_alpha(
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
            return Some(self.take_mask_buf(px_count, if m.inverted { 255 } else { 0 }));
        }

        let bbox = if !m.mask_units_user_space || !m.content_units_user_space {
            let Some(b) = get_bbox() else {
                return Some(self.take_mask_buf(px_count, if m.inverted { 255 } else { 0 }));
            };
            let bw = b[2] - b[0];
            let bh = b[3] - b[1];
            if bw <= 0.0 || bh <= 0.0 || !bw.is_finite() || !bh.is_finite() {
                return Some(self.take_mask_buf(px_count, if m.inverted { 255 } else { 0 }));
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

        // Optional mask region clip (skipped when the transformed mask rect covers the full tile).
        let region_clip = m.bounds.and_then(|[mx, my, mw, mh]| {
            let rect_ctm = if m.mask_units_user_space {
                ctm
            } else {
                let b = bbox?;
                mul_affine(ctm, [b[2] - b[0], 0.0, 0.0, b[3] - b[1], b[0], b[1]])
            };
            if mw > 0.0 && mh > 0.0 && rect_encloses_viewport(rect_ctm, mx, my, mw, mh, width, height) {
                return None;
            }
            let mut buf = self.take_mask_buf(px_count, 0);
            let mut surf = Alpha8Surface::new(width, height, &mut buf)?;
            let geom = GeomRef::Rect {
                x: mx,
                y: my,
                w: mw,
                h: mh,
                rx: 0.0,
                ry: 0.0,
            };
            let bounds = device_xy_bounds(geom_fast_bounds(geom), rect_ctm, 1.0, 1.0);
            rasterize_banded(
                width,
                height,
                bounds,
                FillRule::Winding,
                self.cells,
                None,
                FilledGeom { geom, ctm: rect_ctm },
                |y, x, run_len, cov| {
                    surf.blend_solid_span(y, x, run_len, [255, 255, 255, 255], cov);
                },
            );
            Some(buf)
        });

        // 1-bpp Luma8Surface is bit-identical to RGBA8888 compositing for grayscale masks
        // (`r == g == b`); colored or gradient luminance masks retain full RGBA8888 accumulation
        // so low-alpha colored shapes never quantize to zero before luminance conversion.
        let use_luma8 =
            !m.alpha_mask && range_is_grayscale_mask(self.eval, m.children.clone(), self.current_color);

        // Fast-init: when the first mask child is an opaque enclosing solid rectangle (e.g. the
        // white backdrop of an SVG cutout mask), initialize `out` directly with its mask value and
        // skip drawing that child row-by-row.
        let mut init_fill = 0u8;
        let mut child_range = m.children.clone();
        if (m.alpha_mask || use_luma8)
            && child_range.start < child_range.end
            && let Some(IrNode::Shape(s)) = self.eval.nodes.get(child_range.start as usize)
            && s.visible
            && s.mask_id.is_none()
            && s.clip_id.is_none()
            && matches!(s.stroke, IrPaint::None)
            && let IrPaint::Solid(c) = s.fill
            && let IrGeom::Rect { x, y, w, h, rx, ry } = s.geom
            && w > 0.0
            && h > 0.0
            && (rx <= 0.0 || ry <= 0.0)
        {
            let rgba = c.resolve(self.current_color);
            let eff_alpha =
                roundf(rgba[3] as f32 * (s.opacity * s.fill_opacity).clamp(0.0, 1.0)).clamp(0.0, 255.0) as u8;
            if eff_alpha == 255
                && rect_encloses_viewport(mul_affine(content_ctm, s.transform), x, y, w, h, width, height)
            {
                init_fill = if m.alpha_mask {
                    255
                } else {
                    rgb_luminance(rgba[0], rgba[1], rgba[2])
                };
                child_range.start += 1;
            }
        }

        let mut out = self.take_mask_buf(px_count, init_fill);
        if child_range.start < child_range.end {
            let saved_anc = self.ancestors;
            let saved_budget = self.visit_budget;
            self.visit_budget = self.eval.nodes.len().saturating_mul(8).max(256);
            if m.alpha_mask {
                let mut alpha_surf = Alpha8Surface::new(width, height, &mut out)?;
                self.draw_range_to_surface(
                    child_range,
                    content_ctm,
                    1.0,
                    &mut alpha_surf,
                    None,
                    0,
                    mask_depth,
                );
            } else if use_luma8 {
                let mut luma_surf = Luma8Surface::new(width, height, &mut out)?;
                self.draw_range_to_surface(
                    child_range,
                    content_ctm,
                    1.0,
                    &mut luma_surf,
                    None,
                    0,
                    mask_depth,
                );
            } else {
                let Some(mut mask_pm) = self.take_pixmap(width, height) else {
                    self.ancestors = saved_anc;
                    self.visit_budget = saved_budget;
                    self.put_mask_buf(out);
                    if let Some(rc) = region_clip {
                        self.put_mask_buf(rc);
                    }
                    return None;
                };
                self.draw_range_to_surface(child_range, content_ctm, 1.0, &mut mask_pm, None, 0, mask_depth);
                let src = mask_pm.data();
                for (i, dst) in out.iter_mut().enumerate() {
                    let off = i * 4;
                    let pr = src[off] as f32;
                    let pg = src[off + 1] as f32;
                    let pb = src[off + 2] as f32;
                    *dst = roundf(0.2126 * pr + 0.7152 * pg + 0.0722 * pb).clamp(0.0, 255.0) as u8;
                }
                self.put_pixmap(mask_pm);
            }
            self.ancestors = saved_anc;
            self.visit_budget = saved_budget;
        }

        if m.inverted {
            if let Some(rc) = region_clip {
                for (v, &r) in out.iter_mut().zip(rc.iter()) {
                    *v = div255((255 - *v) as u32 * r as u32);
                }
                self.put_mask_buf(rc);
            } else {
                for v in &mut out {
                    *v = 255 - *v;
                }
            }
        } else if let Some(rc) = region_clip {
            for (v, &r) in out.iter_mut().zip(rc.iter()) {
                *v = div255(*v as u32 * r as u32);
            }
            self.put_mask_buf(rc);
        }
        Some(out)
    }
}

#[cfg(feature = "alloc")]
pub(super) fn eval_shape_device_bounds(
    s: &IrShape,
    ctm: [f32; 6],
    stroke_override: Option<f32>,
) -> Option<[f32; 4]> {
    let b = ir_geom_fast_bounds(&s.geom)?;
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
pub(super) fn eval_range_device_bounds_inner(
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
            },
            IrNode::Shape(s) => {
                if !s.visible || s.opacity <= 0.0 {
                    continue;
                }
                let ctm = mul_affine(parent_ctm, s.transform);
                acc = union_bounds(acc, eval_shape_device_bounds(s, ctm, stroke_override));
            },
        }
    }
    acc
}

#[cfg(feature = "alloc")]
pub(super) fn clamped_dirty_rect(bounds: Option<[f32; 4]>, tw: u32, th: u32) -> Option<(u32, u32, u32, u32)> {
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
pub(super) fn eval_group_bbox(eval: &EvaluatedScene<'_>, range: Range<u32>, depth: u8) -> Option<[f32; 4]> {
    let mut ancestors = [0usize; (MAX_TREE_DEPTH as usize) + 2];
    let mut budget = eval.nodes.len().saturating_mul(8).max(256);
    eval_group_bbox_with_ctm(eval, range, IDENTITY_TRANSFORM, depth, &mut ancestors, &mut budget)
}

#[cfg(feature = "alloc")]
pub(super) fn eval_group_bbox_with_ctm(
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
                if let Some(b) =
                    eval_group_bbox_with_ctm(eval, g.children.clone(), ctm, depth + 1, ancestors, budget)
                {
                    acc = union_bounds(acc, Some(b));
                }
            },
            IrNode::Shape(s) => {
                if !s.visible {
                    continue;
                }
                let ctm = mul_affine(rel_ctm, s.transform);
                if let Some(b) = crate::geom::ir_geom_transformed_tight_bounds(&s.geom, ctm) {
                    acc = union_bounds(acc, Some(b));
                }
            },
        }
    }
    acc
}

#[cfg(feature = "alloc")]
pub(super) fn intersect_with_parent_clip(
    mask: &mut [u8],
    rx0: u32,
    ry0: u32,
    rw: u32,
    rh: u32,
    parent: ClipMaskRef<'_>,
) {
    let px1 = parent.x0.saturating_add(parent.width);
    let py1 = parent.y0.saturating_add(parent.height);
    if parent.data.is_empty() {
        for y in 0..rh {
            let ty = ry0 + y;
            let row = &mut mask[(y as usize) * (rw as usize)..(y as usize + 1) * (rw as usize)];
            if ty < parent.y0 || ty >= py1 {
                row.fill(0);
                continue;
            }
            for (x, dst) in row.iter_mut().enumerate() {
                let tx = rx0 + x as u32;
                if tx < parent.x0 || tx >= px1 {
                    *dst = 0;
                }
            }
        }
        return;
    }
    for y in 0..rh {
        let ty = ry0 + y;
        let row = &mut mask[(y as usize) * (rw as usize)..(y as usize + 1) * (rw as usize)];
        if ty < parent.y0 || ty >= py1 {
            row.fill(0);
            continue;
        }
        let p_row_off = ((ty - parent.y0) as usize) * (parent.width as usize);
        for (x, dst) in row.iter_mut().enumerate() {
            let tx = rx0 + x as u32;
            if tx < parent.x0 || tx >= px1 {
                *dst = 0;
            } else if *dst > 0 {
                let p = parent.data[p_row_off + (tx - parent.x0) as usize];
                if p == 0 {
                    *dst = 0;
                } else if p < 255 {
                    *dst = div255(*dst as u32 * p as u32);
                }
            }
        }
    }
}

#[cfg(feature = "alloc")]
pub(super) fn apply_clip_ref_to_pixmap(pm: &mut Pixmap, rx0: u32, ry0: u32, parent: ClipMaskRef<'_>) {
    let rw = pm.width();
    let rh = pm.height();
    let px1 = parent.x0.saturating_add(parent.width);
    let py1 = parent.y0.saturating_add(parent.height);
    if parent.data.is_empty()
        && rx0 >= parent.x0
        && ry0 >= parent.y0
        && rx0.saturating_add(rw) <= px1
        && ry0.saturating_add(rh) <= py1
    {
        return;
    }
    let data = pm.data_mut();
    for y in 0..rh {
        let ty = ry0 + y;
        let row_bytes = &mut data[(y as usize) * (rw as usize) * 4..(y as usize + 1) * (rw as usize) * 4];
        if ty < parent.y0 || ty >= py1 {
            row_bytes.fill(0);
            continue;
        }
        if parent.data.is_empty() {
            for (x, px) in row_bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let tx = rx0 + x as u32;
                if tx < parent.x0 || tx >= px1 {
                    *px = [0, 0, 0, 0];
                }
            }
            continue;
        }
        let p_row_off = ((ty - parent.y0) as usize) * (parent.width as usize);
        for (x, px) in row_bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let tx = rx0 + x as u32;
            if tx < parent.x0 || tx >= px1 {
                *px = [0, 0, 0, 0];
            } else {
                let m = parent.data[p_row_off + (tx - parent.x0) as usize];
                if m == 0 {
                    *px = [0, 0, 0, 0];
                } else if m < 255 {
                    let mu = m as u32;
                    px[0] = div255(px[0] as u32 * mu);
                    px[1] = div255(px[1] as u32 * mu);
                    px[2] = div255(px[2] as u32 * mu);
                    px[3] = div255(px[3] as u32 * mu);
                }
            }
        }
    }
}

#[cfg(feature = "alloc")]
pub(crate) fn ir_geom_fast_bounds(geom: &IrGeom) -> Option<[f32; 4]> {
    match geom {
        IrGeom::Rect { x, y, w, h, rx, ry } => geom_fast_bounds(GeomRef::Rect {
            x: *x,
            y: *y,
            w: *w,
            h: *h,
            rx: *rx,
            ry: *ry,
        }),
        IrGeom::Circle { cx, cy, r } => geom_fast_bounds(GeomRef::Circle {
            cx: *cx,
            cy: *cy,
            r: *r,
        }),
        IrGeom::Ellipse { cx, cy, rx, ry } => geom_fast_bounds(GeomRef::Ellipse {
            cx: *cx,
            cy: *cy,
            rx: *rx,
            ry: *ry,
        }),
        IrGeom::Line { x1, y1, x2, y2 } => geom_fast_bounds(GeomRef::Line {
            x1: *x1,
            y1: *y1,
            x2: *x2,
            y2: *y2,
        }),
        IrGeom::Path(cmds) => crate::geom::path_fast_bounds(cmds.iter().copied()),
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

/// Returns `true` when the transformed unrounded rectangle `[x, x+w] x [y, y+h]` completely
/// encloses the viewport `[0, width] x [0, height]` (including rotated/sheared transforms).
#[cfg(feature = "alloc")]
#[inline]
pub(super) fn rect_encloses_viewport(
    ctm: [f32; 6],
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    width: u32,
    height: u32,
) -> bool {
    let fw = width as f32;
    let fh = height as f32;
    if ctm[1] == 0.0 && ctm[2] == 0.0 {
        let dx0 = ctm[0] * x + ctm[4];
        let dx1 = ctm[0] * (x + w) + ctm[4];
        let dy0 = ctm[3] * y + ctm[5];
        let dy1 = ctm[3] * (y + h) + ctm[5];
        return dx0.min(dx1) <= 0.0 && dx0.max(dx1) >= fw && dy0.min(dy1) <= 0.0 && dy0.max(dy1) >= fh;
    }
    let det = ctm[0] * ctm[3] - ctm[1] * ctm[2];
    if !det.is_finite() || det == 0.0 {
        return false;
    }
    let inv_det = 1.0 / det;
    let ia = ctm[3] * inv_det;
    let ib = -ctm[1] * inv_det;
    let ic = -ctm[2] * inv_det;
    let id = ctm[0] * inv_det;
    // Conservative inward safety margin (1e-3 in local units) prevents any f32 rounding edge leak.
    let x_min = x + 1e-3;
    let x_max = x + w - 1e-3;
    let y_min = y + 1e-3;
    let y_max = y + h - 1e-3;
    if x_min >= x_max || y_min >= y_max {
        return false;
    }
    for (vx, vy) in [(0.0f32, 0.0f32), (fw, 0.0), (fw, fh), (0.0, fh)] {
        let tx = vx - ctm[4];
        let ty = vy - ctm[5];
        let ux = ia * tx + ic * ty;
        let uy = ib * tx + id * ty;
        if !(ux >= x_min && ux <= x_max && uy >= y_min && uy <= y_max) {
            return false;
        }
    }
    true
}

/// Intersects two axis-aligned pixel rectangles `(x, y, w, h)`.
#[cfg(feature = "alloc")]
#[inline]
pub(super) fn intersect_rects(
    a: (u32, u32, u32, u32),
    b: (u32, u32, u32, u32),
) -> Option<(u32, u32, u32, u32)> {
    let x0 = a.0.max(b.0);
    let y0 = a.1.max(b.1);
    let x1 = a.0.saturating_add(a.2).min(b.0.saturating_add(b.2));
    let y1 = a.1.saturating_add(a.3).min(b.1.saturating_add(b.3));
    if x0 >= x1 || y0 >= y1 {
        None
    } else {
        Some((x0, y0, x1 - x0, y1 - y0))
    }
}

/// Selects the smallest pooled buffer with capacity >= `needed` (or the largest available buffer
/// when none meets `needed`) to prevent small buffers from being popped for large offscreen rects
/// and spilling into slow external RAM on embedded targets.
#[cfg(feature = "alloc")]
#[inline]
pub(super) fn take_best_fit_buf(pool: &mut Vec<Vec<u8>>, needed: usize) -> Vec<u8> {
    if pool.is_empty() {
        return Vec::new();
    }
    let mut best_fit: Option<(usize, usize)> = None;
    let mut largest = (0usize, pool[0].capacity());
    for (i, buf) in pool.iter().enumerate() {
        let cap = buf.capacity();
        if cap >= needed && best_fit.is_none_or(|(_, c)| cap < c) {
            best_fit = Some((i, cap));
        }
        if cap > largest.1 {
            largest = (i, cap);
        }
    }
    let idx = best_fit.map_or(largest.0, |(i, _)| i);
    pool.swap_remove(idx)
}

/// Returns `Some(0)` if every byte in `buf` is `0`, `Some(255)` if every byte is `255`,
/// or `None` if the mask contains mixed values.
#[cfg(feature = "alloc")]
#[inline]
pub(super) fn mask_uniform_value(buf: &[u8]) -> Option<u8> {
    let first = *buf.first()?;
    if first != 0 && first != 255 {
        return None;
    }
    let word = if first == 0 { 0u32 } else { u32::MAX };
    let (chunks, rem) = buf.as_chunks::<4>();
    for &c in chunks {
        if u32::from_ne_bytes(c) != word {
            return None;
        }
    }
    if rem.iter().any(|&b| b != first) {
        return None;
    }
    Some(first)
}

#[cfg(feature = "alloc")]
#[inline]
pub(super) fn paint_is_grayscale(paint: IrPaint, current_color: [u8; 4]) -> bool {
    match paint {
        IrPaint::None => true,
        IrPaint::Solid(c) => {
            let [r, g, b, _] = c.resolve(current_color);
            r == g && g == b
        },
        IrPaint::Gradient(_) => false,
    }
}

#[cfg(feature = "alloc")]
pub(super) fn range_is_grayscale_mask(
    eval: &EvaluatedScene<'_>,
    range: Range<u32>,
    current_color: [u8; 4],
) -> bool {
    let mut ancestors = [0usize; (MAX_TREE_DEPTH as usize) + 2];
    let mut budget = eval.nodes.len().saturating_mul(8).max(256);
    range_is_grayscale_mask_inner(eval, range, current_color, 0, &mut ancestors, &mut budget)
}

#[cfg(feature = "alloc")]
pub(super) fn range_is_grayscale_mask_inner(
    eval: &EvaluatedScene<'_>,
    range: Range<u32>,
    current_color: [u8; 4],
    depth: u8,
    ancestors: &mut [usize; (MAX_TREE_DEPTH as usize) + 2],
    budget: &mut usize,
) -> bool {
    if depth > MAX_TREE_DEPTH || *budget == 0 {
        return false;
    }
    let start = range.start as usize;
    let end = (range.end as usize).min(eval.nodes.len());
    for idx in start..end {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        match &eval.nodes[idx] {
            IrNode::Group(g) => {
                if !g.visible || g.opacity <= 0.0 {
                    continue;
                }
                if g.mask_id.is_some() || g.clip_id.is_some() {
                    return false;
                }
                let d = depth as usize;
                if ancestors[..d].contains(&idx) {
                    continue;
                }
                ancestors[d] = idx;
                if !range_is_grayscale_mask_inner(
                    eval,
                    g.children.clone(),
                    current_color,
                    depth + 1,
                    ancestors,
                    budget,
                ) {
                    return false;
                }
            },
            IrNode::Shape(s) => {
                if !s.visible || s.opacity <= 0.0 {
                    continue;
                }
                if s.mask_id.is_some()
                    || s.clip_id.is_some()
                    || !paint_is_grayscale(s.fill, current_color)
                    || !paint_is_grayscale(s.stroke, current_color)
                {
                    return false;
                }
            },
        }
    }
    true
}
