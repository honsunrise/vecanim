use super::compositor::group_allows_opacity_fold;
use super::*;
use crate::geom::{flatten_cubic_y_clipped, flatten_quad_y_clipped, for_each_owned_geom_cmd};
use crate::raster::{EdgeFeeder, EdgeSink};

#[derive(Clone, Copy, Debug)]
pub(super) struct StripDrawCmd {
    pub(super) rgba: [u8; 4],
    pub(super) rule: FillRule,
}

#[cfg(feature = "alloc")]
#[derive(Clone, Copy, Debug)]
pub(super) struct StripShapeRun {
    pub(super) cmd_idx: u32,
    pub(super) edge_start: u32,
    pub(super) edge_end: u32,
    pub(super) min_x: f32,
    pub(super) max_x: f32,
}

#[cfg(feature = "alloc")]
pub(super) struct PreFlattenedFeeder<'a> {
    pub(super) edges: &'a [[f32; 4]],
}

#[cfg(feature = "alloc")]
impl EdgeFeeder for PreFlattenedFeeder<'_> {
    #[inline]
    fn feed<S: EdgeSink>(&mut self, sink: &mut S) {
        for &[x1, y1, x2, y2] in self.edges {
            sink.line_to_edge(x1, y1, x2, y2);
        }
    }
}

/// Pre-flattened horizontal strip batch for multi-core / multi-band rendering of solid-fill
/// evaluated vector scenes (such as 17-layer cel-shaded Route A vector puppets).
///
/// Transforms and flattens all visible curves **once per frame** in full-viewport coordinates
/// and partitions only intersecting line segments into `0..num_strips` horizontal strips,
/// eliminating repeated `IrPathCmd` traversal, matrix transforms, and Bézier subdivisions across
/// tiles while sharing `&PreparedVectorStrips` immutably across CPU cores.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, Default)]
pub struct PreparedVectorStrips {
    pub(super) strip_w: u32,
    pub(super) strip_h: u32,
    pub(super) first_strip: usize,
    pub(super) num_strips: usize,
    pub(super) cmds: Vec<StripDrawCmd>,
    pub(super) strip_edges: Vec<Vec<[f32; 4]>>,
    pub(super) strip_runs: Vec<Vec<StripShapeRun>>,
}

/// Flattening tolerance in device pixels for pre-binned real-time strips (unified with [`crate::geom::DEVICE_FLATNESS`]).
#[cfg(feature = "alloc")]
pub(super) const STRIP_DEVICE_FLATNESS: f32 = crate::geom::DEVICE_FLATNESS;

#[cfg(feature = "alloc")]
impl PreparedVectorStrips {
    /// Creates an empty reusable [`PreparedVectorStrips`] scratch container.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of horizontal strips prepared in this container.
    #[inline]
    pub fn num_strips(&self) -> usize {
        self.num_strips
    }

    /// Prepares all `full_height.div_ceil(strip_height)` horizontal strips for `eval`.
    pub fn prepare(
        &mut self,
        asset: &CompiledAsset,
        eval: &EvaluatedScene<'_>,
        full_width: u32,
        full_height: u32,
        strip_height: u32,
        opts: RenderOptions,
    ) -> bool {
        if full_height == 0 || strip_height == 0 {
            return false;
        }
        let total = full_height.div_ceil(strip_height) as usize;
        self.prepare_strip_range(asset, eval, None, full_width, full_height, strip_height, 0, total, opts)
    }

    /// Prepares a contiguous sub-range of horizontal strips `[first_strip .. first_strip + strip_count)`
    /// (enabling Core 0 and Core 1 to flatten and rasterize disjoint screen halves in parallel!),
    /// using optional `node_bounds` to O(1)-skip entire layers outside `[y_slice_0 .. y_slice_1)`.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_strip_range(
        &mut self,
        asset: &CompiledAsset,
        eval: &EvaluatedScene<'_>,
        node_bounds: Option<&[Option<[f32; 4]>]>,
        full_width: u32,
        full_height: u32,
        strip_height: u32,
        first_strip: usize,
        strip_count: usize,
        opts: RenderOptions,
    ) -> bool {
        if full_width == 0 || full_height == 0 || strip_height == 0 || strip_count == 0 {
            return false;
        }
        let Some(root_ctm) = fit_view_box(eval.view_box, full_width, full_height) else {
            return false;
        };
        let total_strips = full_height.div_ceil(strip_height) as usize;
        if first_strip >= total_strips || strip_count > 256 {
            return false;
        }
        let count = strip_count.min(total_strips - first_strip);

        self.strip_w = full_width;
        self.strip_h = strip_height;
        self.first_strip = first_strip;
        self.num_strips = count;
        self.cmds.clear();
        if self.strip_edges.len() < count {
            self.strip_edges.resize_with(count, Vec::new);
            self.strip_runs.resize_with(count, Vec::new);
        }
        for b in 0..count {
            self.strip_edges[b].clear();
            self.strip_runs[b].clear();
        }

        let valid_bounds = node_bounds.filter(|b| b.len() == eval.nodes.len());
        let current_color = resolve_current_color(asset.is_no_derivatives(), opts);
        let stroke_override = resolve_stroke_override(asset.is_no_derivatives(), opts);
        let mut ancestors = [0usize; (MAX_TREE_DEPTH as usize) * 2 + 2];
        let mut budget = eval.nodes.len().saturating_mul(16).max(512);
        let slice_y0 = (first_strip as u32).saturating_mul(strip_height).min(full_height) as f32;
        let slice_y1 = ((first_strip + count) as u32)
            .saturating_mul(strip_height)
            .min(full_height) as f32;

        self.collect_range(
            eval,
            valid_bounds,
            eval.scene.root_children.clone(),
            root_ctm,
            1.0,
            current_color,
            stroke_override,
            full_width as f32,
            slice_y0,
            slice_y1,
            0,
            &mut ancestors,
            &mut budget,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn collect_range(
        &mut self,
        eval: &EvaluatedScene<'_>,
        node_bounds: Option<&[Option<[f32; 4]>]>,
        range: Range<u32>,
        parent_ctm: [f32; 6],
        inherited_opacity: f32,
        current_color: [u8; 4],
        stroke_override: Option<f32>,
        full_w_f: f32,
        slice_y0: f32,
        slice_y1: f32,
        depth: u8,
        ancestors: &mut [usize; (MAX_TREE_DEPTH as usize) * 2 + 2],
        budget: &mut usize,
    ) -> bool {
        if depth > MAX_TREE_DEPTH.saturating_mul(2) || *budget == 0 {
            return true;
        }
        let slice_y0_i = slice_y0 as i32;
        let slice_y1_i = slice_y1 as i32;
        let full_w_i = self.strip_w.min(i32::MAX as u32) as i32;
        let start = range.start as usize;
        let end = (range.end as usize).min(eval.nodes.len());
        for idx in start..end {
            if *budget == 0 {
                return true;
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
                    if g.mask_id.is_some() || g.clip_id.is_some() {
                        return false;
                    }
                    let op = (inherited_opacity * g.opacity).clamp(0.0, 1.0);
                    if op <= 0.0 {
                        continue;
                    }
                    if g.opacity < 1.0 - 1e-4
                        && !group_allows_opacity_fold(eval, g.children.clone(), stroke_override, 0)
                    {
                        return false;
                    }
                    let ctm = mul_affine(parent_ctm, g.transform);
                    if let Some(Some(gb)) = node_bounds.and_then(|b| b.get(idx))
                        && let Some((x0, y0, x1, y1)) = device_xy_bounds(Some(*gb), ctm, 1.0, 1.0)
                        && (x1 <= 0 || x0 >= full_w_i || y1 <= slice_y0_i || y0 >= slice_y1_i)
                    {
                        continue;
                    }
                    if !self.collect_range(
                        eval,
                        node_bounds,
                        g.children.clone(),
                        ctm,
                        op,
                        current_color,
                        stroke_override,
                        full_w_f,
                        slice_y0,
                        slice_y1,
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
                    if s.mask_id.is_some() || s.clip_id.is_some() {
                        return false;
                    }
                    let has_stroke =
                        !matches!(s.stroke, IrPaint::None) && stroke_override.unwrap_or(s.stroke_width) > 0.0;
                    if has_stroke {
                        return false;
                    }
                    let mut rgba = match s.fill {
                        IrPaint::None => continue,
                        IrPaint::Gradient(_) => return false,
                        IrPaint::Solid(c) => c.resolve(current_color),
                    };
                    let alpha = (inherited_opacity * s.opacity * s.fill_opacity).clamp(0.0, 1.0);
                    rgba[3] = roundf(rgba[3] as f32 * alpha) as u8;
                    if rgba[3] == 0 {
                        continue;
                    }
                    let ctm = mul_affine(parent_ctm, s.transform);
                    if let Some(Some(sb)) = node_bounds.and_then(|b| b.get(idx))
                        && let Some((x0, y0, x1, y1)) = device_xy_bounds(Some(*sb), ctm, 1.0, 1.0)
                        && (x1 <= 0 || x0 >= full_w_i || y1 <= slice_y0_i || y0 >= slice_y1_i)
                    {
                        continue;
                    }
                    let rule = if s.fill_rule_evenodd {
                        FillRule::EvenOdd
                    } else {
                        FillRule::Winding
                    };
                    let cmd_idx = self.cmds.len() as u32;
                    self.cmds.push(StripDrawCmd { rgba, rule });
                    self.flatten_and_bin_shape(&s.geom, ctm, cmd_idx, full_w_f, slice_y0, slice_y1);
                },
            }
        }
        true
    }

    pub(super) fn flatten_and_bin_shape(
        &mut self,
        geom: &IrGeom,
        ctm: [f32; 6],
        cmd_idx: u32,
        full_w_f: f32,
        slice_y0: f32,
        slice_y1: f32,
    ) {
        let tol_sq = STRIP_DEVICE_FLATNESS * STRIP_DEVICE_FLATNESS;
        let strip_h = self.strip_h;
        let strip_h_f = strip_h as f32;
        let inv_strip_h = 1.0 / strip_h_f;
        let first_strip = self.first_strip;
        let num_strips = self.num_strips;
        let max_local = num_strips - 1;
        let mut right_overflow_mask = [0u64; 4];

        let mut emit_seg = |x1: f32, y1: f32, x2: f32, y2: f32| {
            if y1 == y2 || !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
                return;
            }
            let y_lo = y1.min(y2);
            let y_hi = y1.max(y2);
            if y_hi <= slice_y0 || y_lo >= slice_y1 {
                return;
            }
            // 1/128-px pad guarantees exact 24.8 subpixel rounding parity across strip seams.
            let pad = 1.0 / 128.0;
            let rel_lo = (y_lo - pad - slice_y0).max(0.0);
            let rel_hi = (y_hi + pad - slice_y0).min(slice_y1 - slice_y0 - 1e-4).max(0.0);
            let b0 = ((rel_lo * inv_strip_h) as usize).min(max_local);
            let b1 = ((rel_hi * inv_strip_h) as usize).min(max_local);
            if x1 >= full_w_f && x2 >= full_w_f {
                for b in b0..=b1 {
                    right_overflow_mask[b >> 6] |= 1u64 << (b & 63);
                }
                return;
            }
            let seg_min_x = x1.min(x2);
            let seg_max_x = x1.max(x2);

            for b in b0..=b1 {
                let y_off = ((first_strip + b) as u32).saturating_mul(strip_h) as f32;
                let edges = &mut self.strip_edges[b];
                let idx = edges.len() as u32;
                edges.push([x1, y1 - y_off, x2, y2 - y_off]);
                let runs = &mut self.strip_runs[b];
                if let Some(last) = runs.last_mut()
                    && last.cmd_idx == cmd_idx
                {
                    last.edge_end = idx + 1;
                    if seg_min_x < last.min_x {
                        last.min_x = seg_min_x;
                    }
                    if seg_max_x > last.max_x {
                        last.max_x = seg_max_x;
                    }
                } else {
                    runs.push(StripShapeRun {
                        cmd_idx,
                        edge_start: idx,
                        edge_end: idx + 1,
                        min_x: seg_min_x,
                        max_x: seg_max_x,
                    });
                }
            }
        };

        let mut start = (0.0f32, 0.0f32);
        let mut cur = (0.0f32, 0.0f32);
        let mut has_subpath = false;
        let mut has_cur = false;

        for_each_owned_geom_cmd(geom, |cmd| match cmd {
            vecanim_ir::IrPathCmd::MoveTo(x, y) => {
                if has_subpath && (cur.0 != start.0 || cur.1 != start.1) {
                    emit_seg(cur.0, cur.1, start.0, start.1);
                }
                let p = vecanim_ir::transform_point(ctm, x, y);
                start = p;
                cur = p;
                has_subpath = true;
                has_cur = true;
            },
            vecanim_ir::IrPathCmd::LineTo(x, y) => {
                let p = vecanim_ir::transform_point(ctm, x, y);
                if has_subpath {
                    emit_seg(cur.0, cur.1, p.0, p.1);
                } else if has_cur {
                    start = cur;
                    has_subpath = true;
                    emit_seg(cur.0, cur.1, p.0, p.1);
                } else {
                    start = p;
                    has_subpath = true;
                    has_cur = true;
                }
                cur = p;
            },
            vecanim_ir::IrPathCmd::QuadTo(x1, y1, x, y) => {
                let p1 = vecanim_ir::transform_point(ctm, x1, y1);
                let p2 = vecanim_ir::transform_point(ctm, x, y);
                if !has_subpath && has_cur {
                    start = cur;
                    has_subpath = true;
                }
                if has_subpath {
                    flatten_quad_y_clipped(cur, p1, p2, tol_sq, slice_y0, slice_y1, &mut emit_seg);
                } else {
                    start = p2;
                    has_subpath = true;
                    has_cur = true;
                }
                cur = p2;
            },
            vecanim_ir::IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                let p1 = vecanim_ir::transform_point(ctm, x1, y1);
                let p2 = vecanim_ir::transform_point(ctm, x2, y2);
                let p3 = vecanim_ir::transform_point(ctm, x, y);
                if !has_subpath && has_cur {
                    start = cur;
                    has_subpath = true;
                }
                if has_subpath {
                    flatten_cubic_y_clipped(cur, p1, p2, p3, tol_sq, slice_y0, slice_y1, &mut emit_seg);
                } else {
                    start = p3;
                    has_subpath = true;
                    has_cur = true;
                }
                cur = p3;
            },
            vecanim_ir::IrPathCmd::Close => {
                if has_subpath && (cur.0 != start.0 || cur.1 != start.1) {
                    emit_seg(cur.0, cur.1, start.0, start.1);
                }
                cur = start;
                has_subpath = false;
            },
        });

        if has_subpath && (cur.0 != start.0 || cur.1 != start.1) {
            emit_seg(cur.0, cur.1, start.0, start.1);
        }

        // Any strip where this closed contour had an edge at `x >= full_w_f` (culled above) AND at
        // least one edge at `x < full_w_f` has active winding extending to the right viewport edge.
        if (right_overflow_mask[0] | right_overflow_mask[1] | right_overflow_mask[2] | right_overflow_mask[3])
            != 0
        {
            for b in 0..num_strips {
                if (right_overflow_mask[b >> 6] & (1u64 << (b & 63))) != 0
                    && let Some(last) = self.strip_runs[b].last_mut()
                    && last.cmd_idx == cmd_idx
                    && last.max_x < full_w_f
                {
                    last.max_x = full_w_f;
                }
            }
        }
    }

    /// Rasterizes local strip `local_strip_idx` (`0..self.num_strips()`) onto `surface`.
    pub fn render_strip(&self, local_strip_idx: usize, surface: &mut impl Surface, cells: &mut [CellNode]) {
        let Some(runs) = self.strip_runs.get(local_strip_idx) else {
            return;
        };
        let edges = &self.strip_edges[local_strip_idx];
        let w = surface.width();
        let h = surface.height();
        let wi = w.min(i32::MAX as u32) as i32;
        let hi = h.min(i32::MAX as u32) as i32;
        for &run in runs {
            let x0 = (floorf(run.min_x) as i32).saturating_sub(2).clamp(0, wi);
            let x1 = (ceilf(run.max_x) as i32).saturating_add(2).clamp(0, wi);
            if x0 >= x1 {
                continue;
            }
            let cmd = self.cmds[run.cmd_idx as usize];
            let slice = &edges[run.edge_start as usize..run.edge_end as usize];
            rasterize_banded(
                w,
                h,
                Some((x0, 0, x1, hi)),
                cmd.rule,
                cells,
                None,
                PreFlattenedFeeder { edges: slice },
                |y, x, len, cov| surface.blend_solid_span(y, x, len, cmd.rgba, cov),
            );
        }
    }
}
