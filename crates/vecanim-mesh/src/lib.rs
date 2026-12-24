//! Pure-Rust `#![no_std]` 2D textured triangle mesh rasterizer and unified `VA01` rigged puppet
//! renderer supporting both **Route A (Vector Puppets)** and **Route B (Inochi2D Mesh Puppets)**
//! on any [`vecanim::Surface`].

#![no_std]
#![deny(missing_docs)]

#[cfg(feature = "alloc")]
extern crate alloc;

pub mod raster;
pub mod texture;

pub use raster::{MeshDrawParams, rasterize_mesh_alpha_mask, rasterize_textured_mesh};
pub use texture::{TextureFilter, TextureView, fetch_texel, sample_texture};

#[cfg(feature = "alloc")]
pub use texture::encode_rgb565a8;

#[cfg(feature = "alloc")]
mod renderer {
    use alloc::borrow::Cow;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::ops::Range;

    use vecanim::{
        CompiledAsset, IrPayload, RenderOptions, RenderScratch, Rgb, Rgba8888Surface, Surface,
        render_evaluated_tile_with_bounds,
    };
    use vecanim_ir::{
        EvaluatedScene, IrBlendMode, IrRigMaskMode, IrRigMaskRef, IrRigNodeKind, IrRigScene, MAX_TREE_DEPTH,
        transform_point,
    };
    use vecanim_rig::{
        EvaluatedRig, VectorSceneScratch, eval_single_vector_ref_with_bounds, eval_vector_scene_with_bounds,
        is_pure_simple_vector_rig, rig_has_duplicate_vector_refs,
    };

    use crate::raster::{
        MeshDrawParams, ScopedClipMask, rasterize_mesh_alpha_mask_rect, rasterize_textured_mesh_scoped,
    };
    use crate::texture::{TextureFilter, TextureView};

    #[inline(always)]
    fn div255(x: u32) -> u8 {
        let t = x + 128;
        ((t + (t >> 8)) >> 8) as u8
    }

    #[inline(always)]
    fn floor_i32(v: f32) -> i32 {
        const LIM_LO: f32 = -1_073_741_824.0;
        const LIM_HI: f32 = 1_073_741_824.0;
        let vc = v.clamp(LIM_LO, LIM_HI);
        let i = vc as i32;
        if (i as f32) > vc { i - 1 } else { i }
    }

    #[inline(always)]
    fn ceil_i32(v: f32) -> i32 {
        const LIM_LO: f32 = -1_073_741_824.0;
        const LIM_HI: f32 = 1_073_741_824.0;
        let vc = v.clamp(LIM_LO, LIM_HI);
        let i = vc as i32;
        if (i as f32) < vc { i + 1 } else { i }
    }

    /// Clipped screen-space bounding rectangle `[x0..x1) x [y0..y1)` inside `[0..sw) x [0..sh)`.
    #[derive(Clone, Copy, Debug)]
    struct ScreenRect {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    }

    impl ScreenRect {
        #[inline]
        fn width(self) -> i32 {
            self.x1 - self.x0
        }

        #[inline]
        fn height(self) -> i32 {
            self.y1 - self.y0
        }

        #[inline]
        fn is_empty(self) -> bool {
            self.x0 >= self.x1 || self.y0 >= self.y1
        }

        /// Intersects this full-viewport rectangle with tile `[tx..tx+tw) x [ty..ty+th)` and
        /// returns the clipped rectangle in **tile-local** coordinates `[0..tw) x [0..th)`.
        #[inline]
        fn clip_to_tile(self, tx: i32, ty: i32, tw: i32, th: i32) -> Option<Self> {
            let tw64 = i64::from(tw.max(0));
            let th64 = i64::from(th.max(0));
            let x0 = (i64::from(self.x0) - i64::from(tx)).clamp(0, tw64) as i32;
            let y0 = (i64::from(self.y0) - i64::from(ty)).clamp(0, th64) as i32;
            let x1 = (i64::from(self.x1) - i64::from(tx)).clamp(0, tw64) as i32;
            let y1 = (i64::from(self.y1) - i64::from(ty)).clamp(0, th64) as i32;
            if x0 >= x1 || y0 >= y1 {
                None
            } else {
                Some(Self { x0, y0, x1, y1 })
            }
        }
    }

    /// Frame-wide pre-projected Route B mesh & Composite index table shared read-only across
    /// tiles or CPU cores so vertices and Composite draw lists are computed once per frame
    /// instead of once per tile.
    #[derive(Clone, Debug, Default)]
    pub struct PreparedRigFrame {
        full_w: i32,
        full_h: i32,
        root_ctm: [f32; 6],
        proj_verts: Vec<[f32; 2]>,
        vert_ranges: Vec<Range<usize>>,
        mesh_rects: Vec<Option<ScreenRect>>,
        comp_children: Vec<usize>,
        comp_ranges: Vec<Range<usize>>,
        comp_vis_rects: Vec<Option<ScreenRect>>,
        comp_mask_rects: Vec<Option<ScreenRect>>,
        comp_passthrough: Vec<bool>,
        tmp_order: Vec<usize>,
        vec_scene_scratch: VectorSceneScratch,
        has_prepared_vec: bool,
        has_dup_vec_refs: bool,
        /// One-time interleaved premultiplied `[pr, pg, pb, a]` texel cache keyed by a 64-bit content digest.
        cached_tex_digest: u64,
        has_tex_cache: bool,
        premul_texels: Vec<[u8; 4]>,
        premul_tex_ranges: Vec<Range<usize>>,
    }

    fn compute_textures_digest(textures: &[vecanim_ir::IrRigTexture]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (textures.len() as u64);
        for t in textures {
            let hdr = (u64::from(t.width) << 32) | (u64::from(t.height) << 16) | (t.format as u8 as u64);
            h = (h ^ hdr).wrapping_mul(0x0100_0000_01b3);
            let (chunks, rem) = t.data.as_chunks::<8>();
            for c in chunks {
                h = (h ^ u64::from_le_bytes(*c)).wrapping_mul(0x0100_0000_01b3);
            }
            for &b in rem {
                h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            }
            for &pal in &t.palette {
                h = (h ^ u64::from(u32::from_le_bytes(pal))).wrapping_mul(0x0100_0000_01b3);
            }
        }
        h
    }

    impl PreparedRigFrame {
        /// Creates a new reusable [`PreparedRigFrame`].
        pub fn new() -> Self {
            Self::default()
        }

        /// Pre-projects all deformed meshes and Composite draw lists for `(full_width x full_height)`
        /// into reusable internal buffers (zero heap allocations on steady-state frames).
        pub fn prepare(
            &mut self,
            asset: &CompiledAsset,
            eval: &EvaluatedRig,
            full_width: u32,
            full_height: u32,
        ) -> bool {
            let IrPayload::Rigged(rig) = &asset.payload else {
                return false;
            };
            let (Ok(sw), Ok(sh)) = (i32::try_from(full_width), i32::try_from(full_height)) else {
                return false;
            };
            if sw <= 0 || sh <= 0 {
                return false;
            }
            let Some(root_ctm) = fit_view_box(asset.view_box, full_width, full_height) else {
                return false;
            };
            let n = rig.nodes.len();

            self.full_w = sw;
            self.full_h = sh;
            self.root_ctm = root_ctm;
            self.proj_verts.clear();
            self.vert_ranges.clear();
            self.vert_ranges.resize(n, 0..0);
            self.mesh_rects.clear();
            self.mesh_rects.resize(n, None);

            for (idx, (node, ev)) in rig.nodes.iter().zip(eval.nodes.iter()).enumerate() {
                if matches!(node.kind, IrRigNodeKind::Mesh(_)) && !ev.world_points.is_empty() {
                    let start = self.proj_verts.len();
                    let mut min_x = f32::INFINITY;
                    let mut min_y = f32::INFINITY;
                    let mut max_x = f32::NEG_INFINITY;
                    let mut max_y = f32::NEG_INFINITY;
                    for &p in &ev.world_points {
                        let (sx, sy) = transform_point(root_ctm, p[0], p[1]);
                        self.proj_verts.push([sx, sy]);
                        if sx.is_finite() && sy.is_finite() {
                            min_x = min_x.min(sx);
                            min_y = min_y.min(sy);
                            max_x = max_x.max(sx);
                            max_y = max_y.max(sy);
                        }
                    }
                    let end = self.proj_verts.len();
                    self.vert_ranges[idx] = start..end;
                    if min_x.is_finite() {
                        let x0 = floor_i32(min_x).saturating_sub(1).clamp(0, sw);
                        let y0 = floor_i32(min_y).saturating_sub(1).clamp(0, sh);
                        let x1 = ceil_i32(max_x).saturating_add(1).clamp(0, sw);
                        let y1 = ceil_i32(max_y).saturating_add(1).clamp(0, sh);
                        if x0 < x1 && y0 < y1 {
                            self.mesh_rects[idx] = Some(ScreenRect { x0, y0, x1, y1 });
                        }
                    }
                }
            }

            self.comp_children.clear();
            self.comp_ranges.clear();
            self.comp_ranges.resize(n, 0..0);
            self.comp_vis_rects.clear();
            self.comp_vis_rects.resize(n, None);
            self.comp_mask_rects.clear();
            self.comp_mask_rects.resize(n, None);
            self.comp_passthrough.clear();
            self.comp_passthrough.resize(n, false);

            for (idx, node) in rig.nodes.iter().enumerate() {
                if matches!(node.kind, IrRigNodeKind::Composite) {
                    self.tmp_order.clear();
                    eval.fill_composite_draw_order(rig, idx, &mut self.tmp_order);
                    let start = self.comp_children.len();
                    self.comp_children.extend_from_slice(&self.tmp_order);
                    let end = self.comp_children.len();
                    self.comp_ranges[idx] = start..end;
                }
            }

            let tex_digest = compute_textures_digest(&rig.textures);
            if !self.has_tex_cache || self.cached_tex_digest != tex_digest {
                self.premul_texels.clear();
                self.premul_tex_ranges.clear();
                let mut total_px = 0usize;
                for t in &rig.textures {
                    let expected_bytes = t.format.byte_len(t.width, t.height);
                    if expected_bytes > vecanim_ir::MAX_RIG_TEXTURE_BYTES || t.data.len() < expected_bytes {
                        self.has_tex_cache = false;
                        return false;
                    }
                    let Some(px) = (t.width as usize).checked_mul(t.height as usize) else {
                        self.has_tex_cache = false;
                        return false;
                    };
                    let Some(sum) = total_px.checked_add(px) else {
                        self.has_tex_cache = false;
                        return false;
                    };
                    total_px = sum;
                }
                if self.premul_texels.try_reserve(total_px).is_err()
                    || self.premul_tex_ranges.try_reserve(rig.textures.len()).is_err()
                {
                    self.has_tex_cache = false;
                    return false;
                }
                self.has_tex_cache = true;
                self.cached_tex_digest = tex_digest;
                for t in &rig.textures {
                    let start = self.premul_texels.len();
                    let w = t.width as usize;
                    let h = t.height as usize;
                    let tview = TextureView::from_ir(t);
                    for y in 0..h {
                        for x in 0..w {
                            let c = crate::texture::fetch_texel(tview, x, y);
                            let a = c[3];
                            let pm = if a == 0 {
                                [0, 0, 0, 0]
                            } else if a == 255 {
                                c
                            } else {
                                let au = a as u32;
                                [
                                    div255(c[0] as u32 * au),
                                    div255(c[1] as u32 * au),
                                    div255(c[2] as u32 * au),
                                    a,
                                ]
                            };
                            self.premul_texels.push(pm);
                        }
                    }
                    let end = self.premul_texels.len();
                    self.premul_tex_ranges.push(start..end);
                }
            }

            for idx in (0..n).rev() {
                if matches!(rig.nodes[idx].kind, IrRigNodeKind::Composite) {
                    self.comp_vis_rects[idx] = self.compute_comp_rect(rig, eval, idx, false, 0);
                    self.comp_mask_rects[idx] = self.compute_comp_rect(rig, eval, idx, true, 0);
                    self.comp_passthrough[idx] = self.compute_comp_passthrough(rig, eval, idx, 0);
                }
            }

            self.has_dup_vec_refs = rig_has_duplicate_vector_refs(rig);
            self.has_prepared_vec = if rig.vector_scene.is_some() && !self.has_dup_vec_refs {
                eval_vector_scene_with_bounds(rig, eval, asset.view_box, false, &mut self.vec_scene_scratch)
                    .is_some()
            } else {
                false
            };

            true
        }

        /// Returns `true` when an opaque unmasked Normal-blend Composite contains only Normal-blend
        /// children (so Porter-Duff `source-over` associativity lets children draw straight onto
        /// the target surface with zero offscreen RGBA8888 buffer allocation or blit).
        fn compute_comp_passthrough(
            &self,
            rig: &IrRigScene,
            eval: &EvaluatedRig,
            comp_idx: usize,
            depth: u8,
        ) -> bool {
            if depth > MAX_TREE_DEPTH {
                return false;
            }
            let (Some(cnode), Some(cev)) = (rig.nodes.get(comp_idx), eval.nodes.get(comp_idx)) else {
                return false;
            };
            if cnode.blend_mode != IrBlendMode::Normal
                || !cnode.masks.is_empty()
                || cev.opacity < 0.999
                || (cnode.tint[0] - 1.0).abs() > 1e-3
                || (cnode.tint[1] - 1.0).abs() > 1e-3
                || (cnode.tint[2] - 1.0).abs() > 1e-3
                || cnode.screen_tint[0].abs() > 1e-3
                || cnode.screen_tint[1].abs() > 1e-3
                || cnode.screen_tint[2].abs() > 1e-3
            {
                return false;
            }
            let range = self.comp_ranges[comp_idx].clone();
            for &c_idx in &self.comp_children[range] {
                let (Some(node), Some(ev)) = (rig.nodes.get(c_idx), eval.nodes.get(c_idx)) else {
                    continue;
                };
                if !ev.visible || ev.opacity <= 0.0 {
                    continue;
                }
                if node.blend_mode != IrBlendMode::Normal {
                    return false;
                }
                if matches!(node.kind, IrRigNodeKind::Composite)
                    && !self.compute_comp_passthrough(rig, eval, c_idx, depth + 1)
                {
                    return false;
                }
            }
            true
        }

        fn compute_comp_rect(
            &self,
            rig: &IrRigScene,
            eval: &EvaluatedRig,
            comp_idx: usize,
            mask_source_mode: bool,
            depth: u8,
        ) -> Option<ScreenRect> {
            if depth > MAX_TREE_DEPTH {
                return None;
            }
            let range = self.comp_ranges.get(comp_idx)?.clone();
            let mut min_x = i32::MAX;
            let mut min_y = i32::MAX;
            let mut max_x = i32::MIN;
            let mut max_y = i32::MIN;
            for &c_idx in &self.comp_children[range] {
                let (Some(node), Some(ev)) = (rig.nodes.get(c_idx), eval.nodes.get(c_idx)) else {
                    continue;
                };
                let is_vis = if mask_source_mode {
                    node.visible
                } else {
                    ev.visible
                };
                if !is_vis || ev.opacity <= 0.0 {
                    continue;
                }
                let r_opt = match node.kind {
                    IrRigNodeKind::Mesh(_) => self.mesh_rects[c_idx],
                    IrRigNodeKind::Composite => {
                        self.compute_comp_rect(rig, eval, c_idx, mask_source_mode, depth + 1)
                    },
                    IrRigNodeKind::VectorRef { .. } => Some(ScreenRect {
                        x0: 0,
                        y0: 0,
                        x1: self.full_w,
                        y1: self.full_h,
                    }),
                    IrRigNodeKind::Transform | IrRigNodeKind::WarpGrid(_) => None,
                };
                if let Some(r) = r_opt {
                    min_x = min_x.min(r.x0);
                    min_y = min_y.min(r.y0);
                    max_x = max_x.max(r.x1);
                    max_y = max_y.max(r.y1);
                }
            }
            if min_x < max_x && min_y < max_y {
                Some(ScreenRect {
                    x0: min_x,
                    y0: min_y,
                    x1: max_x,
                    y1: max_y,
                })
            } else {
                None
            }
        }
    }

    /// Computes tile-clipped screen-space bounding box of full-viewport `screen_verts` (padded by 1px for AA edges).
    fn verts_screen_rect_tile(
        verts: &[[f32; 2]],
        off_x: i32,
        off_y: i32,
        sw: i32,
        sh: i32,
    ) -> Option<ScreenRect> {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &p in verts {
            if p[0].is_finite() && p[1].is_finite() {
                if p[0] < min_x {
                    min_x = p[0];
                }
                if p[1] < min_y {
                    min_y = p[1];
                }
                if p[0] > max_x {
                    max_x = p[0];
                }
                if p[1] > max_y {
                    max_y = p[1];
                }
            }
        }
        if !min_x.is_finite() {
            return None;
        }
        let full_rect = ScreenRect {
            x0: floor_i32(min_x).saturating_sub(1),
            y0: floor_i32(min_y).saturating_sub(1),
            x1: ceil_i32(max_x).saturating_add(1),
            y1: ceil_i32(max_y).saturating_add(1),
        };
        full_rect.clip_to_tile(off_x, off_y, sw, sh)
    }

    /// Computes the union tile-local bounding box of a Composite node's visible descendants
    /// so offscreen buffers only allocate/clear/scan the active region instead of the full canvas.
    #[allow(clippy::too_many_arguments)]
    fn composite_screen_rect(
        rig: &IrRigScene,
        eval: &EvaluatedRig,
        child_order: &[usize],
        full_root_ctm: [f32; 6],
        off_x: i32,
        off_y: i32,
        viewport: [i32; 2],
        mask_source_mode: bool,
        depth: u8,
    ) -> Option<ScreenRect> {
        let [sw, sh] = viewport;
        if depth > MAX_TREE_DEPTH {
            return None;
        }
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;

        for &idx in child_order {
            let (Some(node), Some(ev)) = (rig.nodes.get(idx), eval.nodes.get(idx)) else {
                continue;
            };
            let is_vis = if mask_source_mode {
                node.visible
            } else {
                ev.visible
            };
            if !is_vis || ev.opacity <= 0.0 {
                continue;
            }
            match &node.kind {
                IrRigNodeKind::Mesh(_) => {
                    let mut mnx = f32::INFINITY;
                    let mut mny = f32::INFINITY;
                    let mut mxx = f32::NEG_INFINITY;
                    let mut mxy = f32::NEG_INFINITY;
                    for &p in &ev.world_points {
                        let (sx, sy) = transform_point(full_root_ctm, p[0], p[1]);
                        if sx.is_finite() && sy.is_finite() {
                            if sx < mnx {
                                mnx = sx;
                            }
                            if sy < mny {
                                mny = sy;
                            }
                            if sx > mxx {
                                mxx = sx;
                            }
                            if sy > mxy {
                                mxy = sy;
                            }
                        }
                    }
                    if mnx.is_finite() {
                        let full_r = ScreenRect {
                            x0: floor_i32(mnx).saturating_sub(1),
                            y0: floor_i32(mny).saturating_sub(1),
                            x1: ceil_i32(mxx).saturating_add(1),
                            y1: ceil_i32(mxy).saturating_add(1),
                        };
                        if let Some(cr) = full_r.clip_to_tile(off_x, off_y, sw, sh) {
                            min_x = min_x.min(cr.x0);
                            min_y = min_y.min(cr.y0);
                            max_x = max_x.max(cr.x1);
                            max_y = max_y.max(cr.y1);
                        }
                    }
                },
                IrRigNodeKind::Composite => {
                    let mut nested = Vec::new();
                    eval.fill_composite_draw_order(rig, idx, &mut nested);
                    if let Some(r) = composite_screen_rect(
                        rig,
                        eval,
                        &nested,
                        full_root_ctm,
                        off_x,
                        off_y,
                        viewport,
                        mask_source_mode,
                        depth + 1,
                    ) {
                        min_x = min_x.min(r.x0);
                        min_y = min_y.min(r.y0);
                        max_x = max_x.max(r.x1);
                        max_y = max_y.max(r.y1);
                    }
                },
                IrRigNodeKind::VectorRef { .. } => {
                    // VectorRef inside a Composite uses full canvas bounds cleanly.
                    return Some(ScreenRect {
                        x0: 0,
                        y0: 0,
                        x1: sw,
                        y1: sh,
                    });
                },
                IrRigNodeKind::Transform | IrRigNodeKind::WarpGrid(_) => {},
            }
        }
        if min_x < max_x && min_y < max_y {
            Some(ScreenRect {
                x0: min_x,
                y0: min_y,
                x1: max_x,
                y1: max_y,
            })
        } else {
            None
        }
    }

    /// Reusable scratch memory for rendering rigged puppets (both Route A vector and Route B mesh).
    #[derive(Clone, Debug)]
    pub struct RigRenderScratch {
        /// Reusable `vecanim` analytical vector scratch (used for Route A `VectorRef` parts).
        pub vector_scratch: RenderScratch,
        /// Reusable Route A deformed vector scene buffer (avoids per-frame `IrNode` cloning).
        vector_scene_scratch: VectorSceneScratch,
        /// Reusable evaluated rig state.
        pub eval: EvaluatedRig,
        /// Reusable screen-space projected vertices buffer.
        screen_verts: Vec<[f32; 2]>,
        /// Reusable screen-space projected vertices buffer for clip mask sources.
        mask_verts: Vec<[f32; 2]>,
        /// Reusable per-part positive/combined alpha clip mask buffer (`rect_w * rect_h` bytes).
        mask_buf: Vec<u8>,
        /// Reusable per-part inverted dodge mask buffer (`rect_w * rect_h` bytes).
        dodge_buf: Vec<u8>,
        /// Reusable offscreen RGBA8888 buffer for top-level `Composite` groups.
        composite_buf: Vec<u8>,
        /// Per-strip single-mask cache key `(off_x, off_y, sw, sh, src_node, filter_u8)`.
        cached_strip_mask_key: Option<(i32, i32, i32, i32, u32, u8)>,
        /// Tile-local bounding rectangle of `cached_strip_mask_buf`.
        cached_strip_mask_rect: ScreenRect,
        /// Cached rasterized alpha mask for a shared single `IrRigMaskMode::Mask` source on the active strip.
        cached_strip_mask_buf: Vec<u8>,
    }

    impl Default for RigRenderScratch {
        fn default() -> Self {
            Self::new()
        }
    }

    impl RigRenderScratch {
        /// Creates a new reusable scratch with sensible embedded/desktop defaults.
        pub fn new() -> Self {
            Self::with_vector_scratch(RenderScratch::with_capacity(2048, 2, 16 * 1024))
        }

        /// Creates a new reusable scratch wrapping a caller-sized [`RenderScratch`] (e.g. pinned
        /// in fast internal MCU SRAM).
        pub fn with_vector_scratch(vector_scratch: RenderScratch) -> Self {
            Self {
                vector_scratch,
                vector_scene_scratch: VectorSceneScratch::new(),
                eval: EvaluatedRig::new(),
                screen_verts: Vec::with_capacity(256),
                mask_verts: Vec::with_capacity(256),
                mask_buf: Vec::new(),
                dodge_buf: Vec::new(),
                composite_buf: Vec::new(),
                cached_strip_mask_key: None,
                cached_strip_mask_rect: ScreenRect {
                    x0: 0,
                    y0: 0,
                    x1: 0,
                    y1: 0,
                },
                cached_strip_mask_buf: Vec::new(),
            }
        }
    }

    /// Options controlling rigged puppet rendering.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct RigRenderOptions {
        /// Optional `currentColor` tint for Route A vector parts.
        pub color: Option<Rgb>,
        /// Texture sampling filter for Route B mesh parts (`Bilinear` default, `BilinearFast` / `Nearest` for MCU).
        pub filter: TextureFilter,
    }

    fn fit_view_box(view_box: [f32; 4], width: u32, height: u32) -> Option<[f32; 6]> {
        let [vx, vy, vw, vh] = view_box;
        if !(vw.is_finite() && vh.is_finite() && vw > 0.0 && vh > 0.0) || width == 0 || height == 0 {
            return None;
        }
        let scale = (width as f32 / vw).min(height as f32 / vh);
        let tx = (width as f32 - vw * scale) * 0.5 - vx * scale;
        let ty = (height as f32 - vh * scale) * 0.5 - vy * scale;
        Some([scale, 0.0, 0.0, scale, tx, ty])
    }

    /// Renders an evaluated rigged [`CompiledAsset`] (`IrPayload::Rigged` — Route A Vector Puppet,
    /// Route B Mesh Puppet, or hybrid) onto `surface`.
    ///
    /// Returns `false` when `asset.payload` is not [`IrPayload::Rigged`] or surface dimensions are zero.
    pub fn render_rig_asset(
        asset: &CompiledAsset,
        eval: &EvaluatedRig,
        opts: RigRenderOptions,
        surface: &mut impl Surface,
        scratch: &mut RigRenderScratch,
    ) -> bool {
        let w = surface.width();
        let h = surface.height();
        render_rig_asset_tile(asset, eval, w, h, 0, 0, opts, surface, scratch)
    }

    /// Renders a sub-tile `(tile_x, tile_y)` of a `(full_width x full_height)` rigged puppet
    /// viewport onto `surface`, enabling multi-core parallel band rendering for both Route A
    /// vector puppets and Route B Inochi2D mesh puppets.
    #[allow(clippy::too_many_arguments)]
    pub fn render_rig_asset_tile(
        asset: &CompiledAsset,
        eval: &EvaluatedRig,
        full_width: u32,
        full_height: u32,
        tile_x: i32,
        tile_y: i32,
        opts: RigRenderOptions,
        surface: &mut impl Surface,
        scratch: &mut RigRenderScratch,
    ) -> bool {
        let IrPayload::Rigged(rig) = &asset.payload else {
            return false;
        };
        if surface.width() == 0 || surface.height() == 0 {
            return false;
        }
        let Some(full_root_ctm) = fit_view_box(asset.view_box, full_width, full_height) else {
            return false;
        };

        // Pure simple Route A fast path: deform embedded `IrScene` into reusable scratch (reordered
        // by z_sort) and render with `vecanim`'s analytical vector compositor + O(1) bounds.
        if is_pure_simple_vector_rig(rig) {
            if let Some((ev_scene, node_bounds)) = eval_vector_scene_with_bounds(
                rig,
                eval,
                asset.view_box,
                true,
                &mut scratch.vector_scene_scratch,
            ) {
                let vopts = RenderOptions {
                    color: opts.color,
                    ..Default::default()
                };
                render_evaluated_tile_with_bounds(
                    asset,
                    &ev_scene,
                    Some(node_bounds),
                    full_width,
                    full_height,
                    tile_x,
                    tile_y,
                    vopts,
                    surface,
                    &mut scratch.vector_scratch,
                );
            }
            return true;
        }

        // Route B, Composite, non-simple VectorRef, or Hybrid A+B path: walk `eval.draw_order`.
        let has_dup_vec = rig_has_duplicate_vector_refs(rig);
        let mut taken_vec_scratch = core::mem::take(&mut scratch.vector_scene_scratch);
        let vec_eval_pair = if rig.vector_scene.is_some() && !has_dup_vec {
            eval_vector_scene_with_bounds(rig, eval, asset.view_box, false, &mut taken_vec_scratch)
        } else {
            None
        };

        scratch.cached_strip_mask_key = None;
        render_node_list(
            asset,
            rig,
            eval,
            None,
            [full_width, full_height],
            tile_x,
            tile_y,
            &eval.draw_order,
            vec_eval_pair.as_ref().map(|(ev, bounds)| (ev, Some(*bounds))),
            full_root_ctm,
            opts,
            surface,
            scratch,
            0,
            false,
        );
        scratch.vector_scene_scratch = taken_vec_scratch;
        true
    }

    /// Renders a sub-tile `(tile_x, tile_y)` of a pre-projected [`PreparedRigFrame`] onto `surface`.
    ///
    /// Both `asset`, `eval`, and `prepared` are shared immutably so multiple CPU cores can
    /// rasterize disjoint tiles or horizontal strips concurrently with zero duplicate vertex
    /// projection and zero heap allocations on steady-state frames.
    #[allow(clippy::too_many_arguments)]
    pub fn render_prepared_rig_tile(
        asset: &CompiledAsset,
        eval: &EvaluatedRig,
        prepared: &PreparedRigFrame,
        tile_x: i32,
        tile_y: i32,
        opts: RigRenderOptions,
        surface: &mut impl Surface,
        scratch: &mut RigRenderScratch,
    ) -> bool {
        let IrPayload::Rigged(rig) = &asset.payload else {
            return false;
        };
        if surface.width() == 0 || surface.height() == 0 || prepared.full_w <= 0 || prepared.full_h <= 0 {
            return false;
        }
        let prepared_vec_eval = if prepared.has_prepared_vec
            && let Some(base_scene) = rig.vector_scene.as_ref()
        {
            Some(EvaluatedScene {
                scene: base_scene,
                view_box: asset.view_box,
                nodes: Cow::Borrowed(prepared.vec_scene_scratch.nodes()),
            })
        } else {
            None
        };

        scratch.cached_strip_mask_key = None;
        render_node_list(
            asset,
            rig,
            eval,
            Some(prepared),
            [prepared.full_w as u32, prepared.full_h as u32],
            tile_x,
            tile_y,
            &eval.draw_order,
            prepared_vec_eval
                .as_ref()
                .map(|ev| (ev, Some(prepared.vec_scene_scratch.fast_bounds()))),
            prepared.root_ctm,
            opts,
            surface,
            scratch,
            0,
            false,
        );
        true
    }

    type FastNodeBounds<'a> = &'a [Option<[f32; 4]>];
    type VecEvalRef<'a> = (&'a EvaluatedScene<'a>, Option<FastNodeBounds<'a>>);

    /// Builds a combined effective alpha clip mask in `scratch.mask_buf[..rect_px]` scoped strictly
    /// to `rect`, supporting arbitrary combinations of `Mask` and `DodgeMask` over `Mesh` or `Composite`.
    #[allow(clippy::too_many_arguments)]
    fn build_combined_mask(
        asset: &CompiledAsset,
        rig: &IrRigScene,
        eval: &EvaluatedRig,
        prepared: Option<&PreparedRigFrame>,
        full_viewport: [u32; 2],
        off_x: i32,
        off_y: i32,
        vec_eval_opt: Option<VecEvalRef<'_>>,
        masks: &[IrRigMaskRef],
        full_root_ctm: [f32; 6],
        opts: RigRenderOptions,
        rect: ScreenRect,
        scratch: &mut RigRenderScratch,
        depth: u8,
    ) -> bool {
        if masks.is_empty() || rect.is_empty() || depth > MAX_TREE_DEPTH {
            return false;
        }
        let rw = rect.width();
        let rh = rect.height();
        let Some(rect_px) = (rw as usize).checked_mul(rh as usize) else {
            return false;
        };
        let has_pos = masks.iter().any(|m| m.mode == IrRigMaskMode::Mask);
        let has_dodge = masks.iter().any(|m| m.mode == IrRigMaskMode::DodgeMask);

        if scratch.mask_buf.len() < rect_px {
            scratch.mask_buf.resize(rect_px, 0);
        }
        scratch.mask_buf[..rect_px].fill(0);

        if has_dodge {
            if scratch.dodge_buf.len() < rect_px {
                scratch.dodge_buf.resize(rect_px, 0);
            }
            scratch.dodge_buf[..rect_px].fill(0);
        }

        let gx0 = i64::from(off_x) + i64::from(rect.x0);
        let gx1 = i64::from(off_x) + i64::from(rect.x1);
        let gy0 = i64::from(off_y) + i64::from(rect.y0);
        let gy1 = i64::from(off_y) + i64::from(rect.y1);
        let mut mask_verts = core::mem::take(&mut scratch.mask_verts);
        for mref in masks {
            let src_i = mref.source_node as usize;
            let (Some(src_node), Some(src_ev)) = (rig.nodes.get(src_i), eval.nodes.get(src_i)) else {
                continue;
            };
            match &src_node.kind {
                IrRigNodeKind::Mesh(src_mesh) => {
                    if let Some(prep) = prepared {
                        let Some(src_rect) = prep.mesh_rects.get(src_i).copied().flatten() else {
                            continue;
                        };
                        if i64::from(src_rect.x1) <= gx0
                            || i64::from(src_rect.x0) >= gx1
                            || i64::from(src_rect.y1) <= gy0
                            || i64::from(src_rect.y0) >= gy1
                        {
                            continue;
                        }
                    }
                    if let Some(src_tex) = rig.textures.get(src_mesh.texture_id as usize) {
                        let verts_slice: &[[f32; 2]] = if let Some(prep) = prepared
                            && let Some(vr) = prep.vert_ranges.get(src_i)
                            && !vr.is_empty()
                        {
                            &prep.proj_verts[vr.clone()]
                        } else {
                            mask_verts.clear();
                            mask_verts.extend(src_ev.world_points.iter().map(|&p| {
                                let (x, y) = transform_point(full_root_ctm, p[0], p[1]);
                                [x, y]
                            }));
                            &mask_verts
                        };
                        let dst_buf = match mref.mode {
                            IrRigMaskMode::Mask => &mut scratch.mask_buf[..rect_px],
                            IrRigMaskMode::DodgeMask => &mut scratch.dodge_buf[..rect_px],
                        };
                        rasterize_mesh_alpha_mask_rect(
                            verts_slice,
                            [off_x, off_y],
                            &src_mesh.uvs,
                            &src_mesh.indices,
                            TextureView::from_ir(src_tex),
                            src_ev.opacity,
                            rect.x0,
                            rect.y0,
                            rw,
                            rh,
                            opts.filter,
                            dst_buf,
                        );
                    }
                },
                IrRigNodeKind::Composite => {
                    if let Some(prep) = prepared {
                        let Some(src_rect) = prep.comp_mask_rects.get(src_i).copied().flatten() else {
                            continue;
                        };
                        if i64::from(src_rect.x1) <= gx0
                            || i64::from(src_rect.x0) >= gx1
                            || i64::from(src_rect.y1) <= gy0
                            || i64::from(src_rect.y0) >= gy1
                        {
                            continue;
                        }
                    }
                    let (Ok(sub_off_x), Ok(sub_off_y)) = (i32::try_from(gx0), i32::try_from(gy0)) else {
                        continue;
                    };
                    let Some(rgba_len) = rect_px.checked_mul(4) else {
                        continue;
                    };
                    let fallback_order;
                    let child_slice: &[usize] = if let Some(prep) = prepared
                        && let Some(cr) = prep.comp_ranges.get(src_i)
                    {
                        &prep.comp_children[cr.clone()]
                    } else {
                        let mut v = Vec::new();
                        eval.fill_composite_draw_order(rig, src_i, &mut v);
                        fallback_order = v;
                        &fallback_order
                    };
                    if child_slice.is_empty() {
                        continue;
                    }
                    let saved_mask = core::mem::take(&mut scratch.mask_buf);
                    let saved_dodge = core::mem::take(&mut scratch.dodge_buf);
                    let saved_screen_verts = core::mem::take(&mut scratch.screen_verts);
                    scratch.cached_strip_mask_key = None;
                    let mut tmp_rgba = vec![0u8; rgba_len];
                    if let Some(mut offscreen) = Rgba8888Surface::new(rw as u32, rh as u32, &mut tmp_rgba) {
                        render_node_list(
                            asset,
                            rig,
                            eval,
                            prepared,
                            full_viewport,
                            sub_off_x,
                            sub_off_y,
                            child_slice,
                            vec_eval_opt,
                            full_root_ctm,
                            opts,
                            &mut offscreen,
                            scratch,
                            depth + 1,
                            true,
                        );
                    }
                    scratch.mask_buf = saved_mask;
                    scratch.dodge_buf = saved_dodge;
                    scratch.screen_verts = saved_screen_verts;
                    scratch.cached_strip_mask_key = None;
                    let op_u8 = (src_ev.opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                    let dst_buf = match mref.mode {
                        IrRigMaskMode::Mask => &mut scratch.mask_buf[..rect_px],
                        IrRigMaskMode::DodgeMask => &mut scratch.dodge_buf[..rect_px],
                    };
                    for i in 0..rect_px {
                        let a = div255(tmp_rgba[i * 4 + 3] as u32 * op_u8);
                        if a > dst_buf[i] {
                            dst_buf[i] = a;
                        }
                    }
                },
                _ => {},
            }
        }
        scratch.mask_verts = mask_verts;

        if has_dodge {
            if has_pos {
                for (p, &d) in scratch.mask_buf[..rect_px]
                    .iter_mut()
                    .zip(scratch.dodge_buf[..rect_px].iter())
                {
                    *p = div255((*p as u32) * (255u32 - d as u32));
                }
            } else {
                for (p, &d) in scratch.mask_buf[..rect_px]
                    .iter_mut()
                    .zip(scratch.dodge_buf[..rect_px].iter())
                {
                    *p = 255 - d;
                }
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn render_node_list(
        asset: &CompiledAsset,
        rig: &IrRigScene,
        eval: &EvaluatedRig,
        prepared: Option<&PreparedRigFrame>,
        full_viewport: [u32; 2],
        off_x: i32,
        off_y: i32,
        order: &[usize],
        vec_eval_opt: Option<VecEvalRef<'_>>,
        full_root_ctm: [f32; 6],
        opts: RigRenderOptions,
        surface: &mut impl Surface,
        scratch: &mut RigRenderScratch,
        depth: u8,
        mask_source_mode: bool,
    ) {
        if depth > MAX_TREE_DEPTH {
            return;
        }
        let w = surface.width();
        let h = surface.height();
        let sw = w as i32;
        let sh = h as i32;

        for &node_idx in order {
            let Some(node) = rig.nodes.get(node_idx) else {
                continue;
            };
            let Some(ev) = eval.nodes.get(node_idx) else {
                continue;
            };
            let is_vis = if mask_source_mode {
                node.visible
            } else {
                ev.visible
            };
            if !is_vis || ev.opacity <= 0.0 {
                continue;
            }

            match &node.kind {
                IrRigNodeKind::Mesh(mesh) => {
                    let Some(tex) = rig.textures.get(mesh.texture_id as usize) else {
                        continue;
                    };

                    let bbox = if let Some(prep) = prepared {
                        let Some(full_r) = prep.mesh_rects.get(node_idx).copied().flatten() else {
                            continue;
                        };
                        let Some(clipped) = full_r.clip_to_tile(off_x, off_y, sw, sh) else {
                            continue;
                        };
                        clipped
                    } else {
                        scratch.screen_verts.clear();
                        scratch.screen_verts.extend(ev.world_points.iter().map(|&p| {
                            let (x, y) = transform_point(full_root_ctm, p[0], p[1]);
                            [x, y]
                        }));
                        let Some(r) = verts_screen_rect_tile(&scratch.screen_verts, off_x, off_y, sw, sh)
                        else {
                            continue;
                        };
                        r
                    };

                    // Fast per-strip single-mask cache: when multiple consecutive parts on the
                    // same tile/strip/composite share one positive Mesh mask (e.g. hair_base / sclera),
                    // rasterize that mask source once over its strip-clipped rect and reuse it.
                    let single_cached = if let Some(prep) = prepared
                        && node.masks.len() == 1
                        && node.masks[0].mode == IrRigMaskMode::Mask
                    {
                        let src_i = node.masks[0].source_node as usize;
                        if let (Some(src_node), Some(src_ev)) = (rig.nodes.get(src_i), eval.nodes.get(src_i))
                            && let IrRigNodeKind::Mesh(src_mesh) = &src_node.kind
                        {
                            let key = (off_x, off_y, sw, sh, src_i as u32, opts.filter as u8);
                            if scratch.cached_strip_mask_key != Some(key) {
                                scratch.cached_strip_mask_key = Some(key);
                                if let Some(full_sr) = prep.mesh_rects.get(src_i).copied().flatten()
                                    && let Some(mrect) = full_sr.clip_to_tile(off_x, off_y, sw, sh)
                                    && let Some(src_tex) = rig.textures.get(src_mesh.texture_id as usize)
                                {
                                    let mpx = (mrect.width() as usize) * (mrect.height() as usize);
                                    if scratch.cached_strip_mask_buf.len() < mpx {
                                        scratch.cached_strip_mask_buf.resize(mpx, 0);
                                    }
                                    scratch.cached_strip_mask_buf[..mpx].fill(0);
                                    let vr = prep.vert_ranges[src_i].clone();
                                    rasterize_mesh_alpha_mask_rect(
                                        &prep.proj_verts[vr],
                                        [off_x, off_y],
                                        &src_mesh.uvs,
                                        &src_mesh.indices,
                                        TextureView::from_ir(src_tex),
                                        src_ev.opacity,
                                        mrect.x0,
                                        mrect.y0,
                                        mrect.width(),
                                        mrect.height(),
                                        opts.filter,
                                        &mut scratch.cached_strip_mask_buf[..mpx],
                                    );
                                    scratch.cached_strip_mask_rect = mrect;
                                } else {
                                    scratch.cached_strip_mask_rect = ScreenRect {
                                        x0: 0,
                                        y0: 0,
                                        x1: 0,
                                        y1: 0,
                                    };
                                }
                            }
                            Some(())
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    let clip_mask = if single_cached.is_some() {
                        let mr = scratch.cached_strip_mask_rect;
                        if mr.is_empty() {
                            continue;
                        }
                        let mpx = (mr.width() as usize) * (mr.height() as usize);
                        Some(ScopedClipMask {
                            data: &scratch.cached_strip_mask_buf[..mpx],
                            x0: mr.x0,
                            y0: mr.y0,
                            width: mr.width(),
                            height: mr.height(),
                            mode: IrRigMaskMode::Mask,
                        })
                    } else {
                        let has_mask = build_combined_mask(
                            asset,
                            rig,
                            eval,
                            prepared,
                            full_viewport,
                            off_x,
                            off_y,
                            vec_eval_opt,
                            &node.masks,
                            full_root_ctm,
                            opts,
                            bbox,
                            scratch,
                            depth + 1,
                        );
                        if has_mask {
                            let rect_px = (bbox.width() as usize) * (bbox.height() as usize);
                            Some(ScopedClipMask {
                                data: &scratch.mask_buf[..rect_px],
                                x0: bbox.x0,
                                y0: bbox.y0,
                                width: bbox.width(),
                                height: bbox.height(),
                                mode: IrRigMaskMode::Mask,
                            })
                        } else {
                            None
                        }
                    };

                    let premul_slice = prepared.and_then(|prep| {
                        let r = prep.premul_tex_ranges.get(mesh.texture_id as usize)?.clone();
                        let expected = (tex.width as usize) * (tex.height as usize);
                        let slice = prep.premul_texels.get(r)?;
                        (slice.len() == expected).then_some(slice)
                    });
                    let verts_slice: &[[f32; 2]] = if let Some(prep) = prepared {
                        &prep.proj_verts[prep.vert_ranges[node_idx].clone()]
                    } else {
                        &scratch.screen_verts
                    };
                    rasterize_textured_mesh_scoped(
                        verts_slice,
                        [off_x, off_y],
                        &mesh.uvs,
                        &mesh.indices,
                        MeshDrawParams {
                            texture: TextureView::from_ir(tex),
                            filter: opts.filter,
                            opacity: ev.opacity,
                            tint: node.tint,
                            screen_tint: node.screen_tint,
                            blend_mode: node.blend_mode,
                            clip_mask: None,
                        },
                        premul_slice,
                        clip_mask,
                        surface,
                    );
                },
                IrRigNodeKind::VectorRef { scene_node } => {
                    let mut single_vec_scratch = VectorSceneScratch::new();
                    let resolved_vec: Option<(EvaluatedScene<'_>, Option<FastNodeBounds<'_>>)> =
                        if let Some((base_ev, bounds)) = vec_eval_opt {
                            Some((
                                EvaluatedScene {
                                    scene: base_ev.scene,
                                    view_box: base_ev.view_box,
                                    nodes: Cow::Borrowed(&base_ev.nodes),
                                },
                                bounds,
                            ))
                        } else if rig.vector_scene.is_some() {
                            single_vec_scratch = core::mem::take(&mut scratch.vector_scene_scratch);
                            eval_single_vector_ref_with_bounds(
                                rig,
                                eval,
                                node_idx,
                                asset.view_box,
                                &mut single_vec_scratch,
                            )
                            .map(|(ev_s, b)| (ev_s, Some(b)))
                        } else {
                            None
                        };
                    let restore_single_scratch = vec_eval_opt.is_none() && rig.vector_scene.is_some();
                    if let Some((ref base_ev, node_bounds)) = resolved_vec {
                        let vopts = RenderOptions {
                            color: opts.color,
                            ..Default::default()
                        };
                        let tr = (node.tint[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                        let tg = (node.tint[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                        let tb = (node.tint[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                        let sr = (node.screen_tint[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                        let sg = (node.screen_tint[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                        let sb = (node.screen_tint[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                        let has_tint = tr != 255 || tg != 255 || tb != 255;
                        let has_screen = sr != 0 || sg != 0 || sb != 0;

                        if node.masks.is_empty()
                            && node.blend_mode == vecanim_ir::IrBlendMode::Normal
                            && !has_tint
                            && !has_screen
                        {
                            vecanim::render_evaluated_subrange_tile_with_bounds(
                                asset,
                                base_ev,
                                *scene_node..(*scene_node + 1),
                                1.0,
                                node_bounds,
                                full_viewport[0],
                                full_viewport[1],
                                off_x,
                                off_y,
                                vopts,
                                surface,
                                &mut scratch.vector_scratch,
                            );
                        } else if let Some(rect_px) = (w as usize).checked_mul(h as usize)
                            && let Some(rgba_len) = rect_px.checked_mul(4)
                            && rgba_len > 0
                        {
                            let mut tmp_rgba = vec![0u8; rgba_len];
                            if let Some(mut offscreen) = Rgba8888Surface::new(w, h, &mut tmp_rgba) {
                                vecanim::render_evaluated_subrange_tile_with_bounds(
                                    asset,
                                    base_ev,
                                    *scene_node..(*scene_node + 1),
                                    1.0,
                                    node_bounds,
                                    full_viewport[0],
                                    full_viewport[1],
                                    off_x,
                                    off_y,
                                    vopts,
                                    &mut offscreen,
                                    &mut scratch.vector_scratch,
                                );
                            }
                            let tile_rect = ScreenRect {
                                x0: 0,
                                y0: 0,
                                x1: sw,
                                y1: sh,
                            };
                            let has_mask = build_combined_mask(
                                asset,
                                rig,
                                eval,
                                prepared,
                                full_viewport,
                                off_x,
                                off_y,
                                vec_eval_opt,
                                &node.masks,
                                full_root_ctm,
                                opts,
                                tile_rect,
                                scratch,
                                depth + 1,
                            );
                            // `eval_vector_scene_unordered` already applied `ev.opacity` onto the
                            // vector node; only apply `mask_buf`, `tint`, `screen_tint`, and `blend_mode`.
                            let mut span_buf = [[0u8; 4]; 64];
                            let wu = w as usize;
                            for ly in 0..h {
                                let row_px = (ly as usize) * wu;
                                let mut span_start = 0u32;
                                let mut span_len = 0usize;
                                for lx in 0..wu {
                                    let off = (row_px + lx) * 4;
                                    let sa = tmp_rgba[off + 3];
                                    if sa == 0 {
                                        if span_len > 0 {
                                            surface.blend_premul_mode_span(
                                                ly,
                                                span_start,
                                                &span_buf[..span_len],
                                                node.blend_mode,
                                            );
                                            span_len = 0;
                                        }
                                        continue;
                                    }
                                    let scale = if has_mask {
                                        scratch.mask_buf[row_px + lx] as u32
                                    } else {
                                        255
                                    };
                                    if scale == 0 {
                                        if span_len > 0 {
                                            surface.blend_premul_mode_span(
                                                ly,
                                                span_start,
                                                &span_buf[..span_len],
                                                node.blend_mode,
                                            );
                                            span_len = 0;
                                        }
                                        continue;
                                    }
                                    let mut pixel = if scale == 255 {
                                        [tmp_rgba[off], tmp_rgba[off + 1], tmp_rgba[off + 2], sa]
                                    } else {
                                        [
                                            div255(tmp_rgba[off] as u32 * scale),
                                            div255(tmp_rgba[off + 1] as u32 * scale),
                                            div255(tmp_rgba[off + 2] as u32 * scale),
                                            div255(sa as u32 * scale),
                                        ]
                                    };
                                    if pixel[3] == 0 {
                                        if span_len > 0 {
                                            surface.blend_premul_mode_span(
                                                ly,
                                                span_start,
                                                &span_buf[..span_len],
                                                node.blend_mode,
                                            );
                                            span_len = 0;
                                        }
                                        continue;
                                    }
                                    if has_tint {
                                        pixel[0] = div255(pixel[0] as u32 * tr);
                                        pixel[1] = div255(pixel[1] as u32 * tg);
                                        pixel[2] = div255(pixel[2] as u32 * tb);
                                    }
                                    if has_screen {
                                        let a = pixel[3] as u32;
                                        pixel[0] = pixel[0]
                                            .saturating_add(div255(a.saturating_sub(pixel[0] as u32) * sr));
                                        pixel[1] = pixel[1]
                                            .saturating_add(div255(a.saturating_sub(pixel[1] as u32) * sg));
                                        pixel[2] = pixel[2]
                                            .saturating_add(div255(a.saturating_sub(pixel[2] as u32) * sb));
                                    }
                                    if span_len == 0 {
                                        span_start = lx as u32;
                                    }
                                    span_buf[span_len] = pixel;
                                    span_len += 1;
                                    if span_len == span_buf.len() {
                                        surface.blend_premul_mode_span(
                                            ly,
                                            span_start,
                                            &span_buf,
                                            node.blend_mode,
                                        );
                                        span_len = 0;
                                    }
                                }
                                if span_len > 0 {
                                    surface.blend_premul_mode_span(
                                        ly,
                                        span_start,
                                        &span_buf[..span_len],
                                        node.blend_mode,
                                    );
                                }
                            }
                        }
                    }
                    drop(resolved_vec);
                    if restore_single_scratch {
                        scratch.vector_scene_scratch = single_vec_scratch;
                    }
                },
                IrRigNodeKind::Composite => {
                    let fallback_order;
                    let (child_slice, bbox) = if let Some(prep) = prepared {
                        let full_opt = if mask_source_mode {
                            prep.comp_mask_rects.get(node_idx).copied().flatten()
                        } else {
                            prep.comp_vis_rects.get(node_idx).copied().flatten()
                        };
                        let Some(full_r) = full_opt else {
                            continue;
                        };
                        let Some(clipped) = full_r.clip_to_tile(off_x, off_y, sw, sh) else {
                            continue;
                        };
                        let cr = prep.comp_ranges[node_idx].clone();
                        if cr.is_empty() {
                            continue;
                        }
                        (&prep.comp_children[cr], clipped)
                    } else {
                        let mut v = Vec::new();
                        eval.fill_composite_draw_order(rig, node_idx, &mut v);
                        if v.is_empty() {
                            continue;
                        }
                        let Some(r) = composite_screen_rect(
                            rig,
                            eval,
                            &v,
                            full_root_ctm,
                            off_x,
                            off_y,
                            [sw, sh],
                            mask_source_mode,
                            depth + 1,
                        ) else {
                            continue;
                        };
                        fallback_order = v;
                        (fallback_order.as_slice(), r)
                    };

                    // Associative Porter-Duff `source-over` passthrough: opaque, unmasked, untinted
                    // Normal-blend Composite folders whose children all use Normal blend draw directly
                    // onto `surface` without allocating or clearing an offscreen RGBA8888 buffer.
                    if !mask_source_mode
                        && let Some(prep) = prepared
                        && prep.comp_passthrough.get(node_idx).copied().unwrap_or(false)
                    {
                        render_node_list(
                            asset,
                            rig,
                            eval,
                            prepared,
                            full_viewport,
                            off_x,
                            off_y,
                            child_slice,
                            vec_eval_opt,
                            full_root_ctm,
                            opts,
                            surface,
                            scratch,
                            depth + 1,
                            false,
                        );
                        continue;
                    }

                    let (Ok(sub_off_x), Ok(sub_off_y)) = (
                        i32::try_from(i64::from(off_x) + i64::from(bbox.x0)),
                        i32::try_from(i64::from(off_y) + i64::from(bbox.y0)),
                    ) else {
                        continue;
                    };
                    let bw = bbox.width() as u32;
                    let bh = bbox.height() as u32;
                    let Some(rect_px) = (bw as usize).checked_mul(bh as usize) else {
                        continue;
                    };
                    let Some(rgba_len) = rect_px.checked_mul(4) else {
                        continue;
                    };
                    if rgba_len == 0 {
                        continue;
                    }

                    // Reuse `scratch.composite_buf` at top level, sized strictly to the tight `bbox`.
                    let mut comp_bytes = if depth == 0 {
                        let mut buf = core::mem::take(&mut scratch.composite_buf);
                        if buf.len() < rgba_len {
                            buf.resize(rgba_len, 0);
                        }
                        buf[..rgba_len].fill(0);
                        buf
                    } else {
                        vec![0u8; rgba_len]
                    };

                    if let Some(mut offscreen) = Rgba8888Surface::new(bw, bh, &mut comp_bytes[..rgba_len]) {
                        render_node_list(
                            asset,
                            rig,
                            eval,
                            prepared,
                            full_viewport,
                            sub_off_x,
                            sub_off_y,
                            child_slice,
                            vec_eval_opt,
                            full_root_ctm,
                            opts,
                            &mut offscreen,
                            scratch,
                            depth + 1,
                            mask_source_mode,
                        );
                    }

                    let has_mask = build_combined_mask(
                        asset,
                        rig,
                        eval,
                        prepared,
                        full_viewport,
                        off_x,
                        off_y,
                        vec_eval_opt,
                        &node.masks,
                        full_root_ctm,
                        opts,
                        bbox,
                        scratch,
                        depth + 1,
                    );
                    let op_u8 = (ev.opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                    let tr = (node.tint[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                    let tg = (node.tint[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                    let tb = (node.tint[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                    let sr = (node.screen_tint[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                    let sg = (node.screen_tint[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                    let sb = (node.screen_tint[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                    let has_tint = tr != 255 || tg != 255 || tb != 255;
                    let has_screen = sr != 0 || sg != 0 || sb != 0;
                    let mut span_buf = [[0u8; 4]; 64];
                    let bw_usize = bw as usize;

                    for ly in 0..bh {
                        let dst_y = bbox.y0 as u32 + ly;
                        let row_px = (ly as usize) * bw_usize;
                        let mut span_start = 0u32;
                        let mut span_len = 0usize;
                        for lx in 0..bw_usize {
                            let off = (row_px + lx) * 4;
                            let sa = comp_bytes[off + 3];
                            if sa == 0 {
                                if span_len > 0 {
                                    surface.blend_premul_mode_span(
                                        dst_y,
                                        span_start,
                                        &span_buf[..span_len],
                                        node.blend_mode,
                                    );
                                    span_len = 0;
                                }
                                continue;
                            }
                            let mut scale = op_u8;
                            if has_mask {
                                scale = div255(scale * (scratch.mask_buf[row_px + lx] as u32)) as u32;
                            }
                            let mut pixel = if scale == 255 {
                                [comp_bytes[off], comp_bytes[off + 1], comp_bytes[off + 2], sa]
                            } else if scale == 0 {
                                [0, 0, 0, 0]
                            } else {
                                [
                                    div255(comp_bytes[off] as u32 * scale),
                                    div255(comp_bytes[off + 1] as u32 * scale),
                                    div255(comp_bytes[off + 2] as u32 * scale),
                                    div255(sa as u32 * scale),
                                ]
                            };
                            if pixel[3] > 0 {
                                if has_tint {
                                    pixel[0] = div255(pixel[0] as u32 * tr);
                                    pixel[1] = div255(pixel[1] as u32 * tg);
                                    pixel[2] = div255(pixel[2] as u32 * tb);
                                }
                                if has_screen {
                                    let a = pixel[3] as u32;
                                    pixel[0] = pixel[0]
                                        .saturating_add(div255(a.saturating_sub(pixel[0] as u32) * sr));
                                    pixel[1] = pixel[1]
                                        .saturating_add(div255(a.saturating_sub(pixel[1] as u32) * sg));
                                    pixel[2] = pixel[2]
                                        .saturating_add(div255(a.saturating_sub(pixel[2] as u32) * sb));
                                }
                            }
                            if pixel[3] > 0 {
                                if span_len == 0 {
                                    span_start = bbox.x0 as u32 + lx as u32;
                                }
                                span_buf[span_len] = pixel;
                                span_len += 1;
                                if span_len == span_buf.len() {
                                    surface.blend_premul_mode_span(
                                        dst_y,
                                        span_start,
                                        &span_buf[..span_len],
                                        node.blend_mode,
                                    );
                                    span_len = 0;
                                }
                            } else if span_len > 0 {
                                surface.blend_premul_mode_span(
                                    dst_y,
                                    span_start,
                                    &span_buf[..span_len],
                                    node.blend_mode,
                                );
                                span_len = 0;
                            }
                        }
                        if span_len > 0 {
                            surface.blend_premul_mode_span(
                                dst_y,
                                span_start,
                                &span_buf[..span_len],
                                node.blend_mode,
                            );
                        }
                    }

                    if depth == 0 {
                        scratch.composite_buf = comp_bytes;
                    }
                },
                IrRigNodeKind::Transform | IrRigNodeKind::WarpGrid(_) => {},
            }
        }
    }
}

#[cfg(feature = "alloc")]
pub use renderer::{
    PreparedRigFrame, RigRenderOptions, RigRenderScratch, render_prepared_rig_tile, render_rig_asset,
    render_rig_asset_tile,
};
