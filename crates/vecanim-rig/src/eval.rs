//! Rig parameter evaluation, 1D/2D keyform interpolation, lattice warp deformation,
//! and Route A vector scene deformation.

use alloc::vec;
use alloc::vec::Vec;
use libm::{cosf, sinf};

use vecanim_ir::{
    EvaluatedScene, IDENTITY_TRANSFORM, IrBindingTarget, IrBindingValues, IrBlendMode, IrGeom,
    IrGradientKind, IrInterpMode, IrLineCap, IrLineJoin, IrNode, IrPaint, IrPathCmd, IrRigBinding,
    IrRigNodeKind, IrRigParam, IrRigScene, IrSpreadMethod, IrWarpGrid, MAX_TREE_DEPTH, invert_affine,
    mul_affine, transform_point,
};

use crate::controller::AutoControllers;
use crate::physics::{PhysicsBodyState, step_physics_all};

/// Live mutable runtime state for a rigged [`IrRigScene`] (parameters, controllers, physics).
#[derive(Clone, Debug)]
pub struct RigRuntime {
    values: Vec<[f32; 2]>,
    /// Built-in interactive controllers (gaze tracking, blink, breath, lip-sync).
    pub controllers: AutoControllers,
    /// Enables or disables secondary-motion pendulum/spring physics integration.
    pub physics_enabled: bool,
    physics_bodies: Vec<PhysicsBodyState>,
}

impl RigRuntime {
    /// Creates a new runtime initialized to every parameter's authored resting `default` value.
    pub fn new(rig: &IrRigScene) -> Self {
        let values = rig.params.iter().map(|p| p.default).collect();
        let physics_bodies = vec![PhysicsBodyState::default(); rig.physics.len()];
        Self {
            values,
            controllers: AutoControllers::default(),
            physics_enabled: true,
            physics_bodies,
        }
    }

    /// Resets all parameters to their authored resting defaults and resets physics state.
    pub fn reset(&mut self, rig: &IrRigScene) {
        self.values.clear();
        self.values.extend(rig.params.iter().map(|p| p.default));
        self.controllers = AutoControllers::default();
        for b in &mut self.physics_bodies {
            *b = PhysicsBodyState::default();
        }
    }

    /// Injects a normalized impulse `(ix, iy)` into all secondary-motion physics chains
    /// (scaled by each chain's rest length so hair/ear bounce feels consistent across rigs).
    pub fn trigger_impulse(&mut self, rig: &IrRigScene, ix: f32, iy: f32) {
        if !ix.is_finite() || !iy.is_finite() {
            return;
        }
        if self.physics_bodies.len() != rig.physics.len() {
            self.physics_bodies
                .resize(rig.physics.len(), PhysicsBodyState::default());
        }
        for (ph, body) in rig.physics.iter().zip(self.physics_bodies.iter_mut()) {
            let scale = ph.length.abs().max(24.0) * 6.5;
            body.vel[0] += ix.clamp(-2.0, 2.0) * scale;
            body.vel[1] += iy.clamp(-2.0, 2.0) * scale;
        }
    }

    /// Returns the current `[x, y]` value of parameter `index`.
    #[inline]
    pub fn param_value(&self, index: usize) -> Option<[f32; 2]> {
        self.values.get(index).copied()
    }

    /// Sets parameter `index` to `[x, y]`, clamped to the parameter's authored `[min, max]`.
    pub fn set_param(&mut self, rig: &IrRigScene, index: usize, x: f32, y: f32) {
        if let (Some(p), Some(slot)) = (rig.params.get(index), self.values.get_mut(index)) {
            slot[0] = safe_clamp_param(x, p.min[0], p.max[0], p.default[0]);
            slot[1] = if p.is_2d {
                safe_clamp_param(y, p.min[1], p.max[1], p.default[1])
            } else if p.default[1].is_finite() {
                p.default[1]
            } else {
                0.0
            };
        }
    }

    #[inline]
    pub(crate) fn set_param_raw(&mut self, index: usize, x: f32, y: f32) {
        if let Some(slot) = self.values.get_mut(index) {
            *slot = [x, y];
        }
    }

    /// Finds a parameter by exact name and updates its `[x, y]` value.
    pub fn set_param_by_name(&mut self, rig: &IrRigScene, name: &str, x: f32, y: f32) -> bool {
        if let Some(idx) = rig.params.iter().position(|p| p.name == name) {
            self.set_param(rig, idx, x, y);
            true
        } else {
            false
        }
    }

    /// Steps interactive controllers and physics by `dt_secs`, then evaluates the rig into `out`.
    pub fn step_and_eval(&mut self, rig: &IrRigScene, dt_secs: f32, out: &mut EvaluatedRig) {
        self.controllers.step(dt_secs);
        self.apply_controllers(rig);
        if self.physics_enabled && !rig.physics.is_empty() {
            // Fast transform-only pass to compute physics driver anchor positions without
            // allocating or deforming mesh vertices twice.
            out.eval_transforms_only(rig, &self.values);
            let mut bodies = core::mem::take(&mut self.physics_bodies);
            step_physics_all(rig, out, &mut bodies, self, dt_secs);
            self.physics_bodies = bodies;
        }
        out.eval_from_params(rig, &self.values);
    }

    /// Snaps explicit manual controller targets (gaze, mouth, blink, breath) and re-evaluates
    /// the rig without advancing auto-blink, auto-breath, or physics timers.
    pub fn snap_controllers_and_eval(&mut self, rig: &IrRigScene, out: &mut EvaluatedRig) {
        self.controllers.snap_manual_targets();
        self.apply_controllers(rig);
        out.eval_from_params(rig, &self.values);
    }

    /// Evaluates the current parameter snapshot into `out` without stepping physics/controllers.
    pub fn eval_only(&self, rig: &IrRigScene, out: &mut EvaluatedRig) {
        out.eval_from_params(rig, &self.values);
    }

    /// Computes a 64-bit FNV-1a digest of the current evaluated pose state (`rig` identity,
    /// parameter vector, controller state, and physics chain state).
    pub fn pose_digest(&self, rig: &IrRigScene) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        let mut mix = |v: u64| {
            h = (h ^ v).wrapping_mul(0x0100_0000_01b3);
        };
        mix(core::ptr::from_ref(rig) as usize as u64);
        mix(u64::from(self.physics_enabled));
        mix(self.values.len() as u64);
        for &[vx, vy] in &self.values {
            mix((u64::from(vx.to_bits()) << 32) | u64::from(vy.to_bits()));
        }
        mix((u64::from(self.controllers.smooth_gaze[0].to_bits()) << 32)
            | u64::from(self.controllers.smooth_gaze[1].to_bits()));
        mix((u64::from(self.controllers.blink_closed.to_bits()) << 32)
            | u64::from(self.controllers.smooth_mouth.to_bits()));
        mix(u64::from(self.controllers.breath_wave.to_bits()));
        for b in &self.physics_bodies {
            mix((u64::from(b.bob[0].to_bits()) << 32) | u64::from(b.bob[1].to_bits()));
            mix(u64::from(b.initialized));
        }
        h
    }

    fn apply_controllers(&mut self, rig: &IrRigScene) {
        let gx = self.controllers.smooth_gaze[0];
        let gy = self.controllers.smooth_gaze[1];
        let blink = self.controllers.blink_closed;
        let breath = self.controllers.breath_wave;
        let mouth = self.controllers.smooth_mouth;

        for (idx, p) in rig.params.iter().enumerate() {
            let Some(slot) = self.values.get_mut(idx) else {
                continue;
            };
            let map_range = |norm: f32, lo: f32, hi: f32| -> f32 {
                let u = ((norm + 1.0) * 0.5).clamp(0.0, 1.0);
                lo + (hi - lo) * u
            };
            let map_01 = |u: f32, lo: f32, hi: f32| -> f32 { lo + (hi - lo) * u.clamp(0.0, 1.0) };
            let name = p.name.as_str();

            if eq_param_any(name, &["Head::YawPitch", "Head::Yaw-Pitch", "Head"]) && p.is_2d {
                slot[0] = map_range(gx, p.min[0], p.max[0]);
                slot[1] = map_range(gy, p.min[1], p.max[1]);
            } else if eq_param_any(name, &["Body::YawPitch", "Body::Yaw-Pitch"]) && p.is_2d {
                slot[0] = map_range(gx * 0.45, p.min[0], p.max[0]);
                slot[1] = map_range(gy * 0.35, p.min[1], p.max[1]);
            } else if eq_param_any(name, &["Head::Yaw", "ParamAngleX"]) {
                slot[0] = map_range(gx, p.min[0], p.max[0]);
            } else if eq_param_any(name, &["Head::Pitch", "ParamAngleY"]) {
                slot[0] = map_range(gy, p.min[0], p.max[0]);
            } else if eq_param_any(name, &["Head::Roll", "ParamAngleZ"]) {
                slot[0] = map_range(gx * 0.45, p.min[0], p.max[0]);
            } else if eq_param_any(name, &["Body::Roll"]) {
                slot[0] = map_range(gx * 0.25, p.min[0], p.max[0]);
            } else if eq_param_any(name, &["Eye::Gaze", "Eye::Look", "Gaze"]) && p.is_2d {
                slot[0] = map_range(gx, p.min[0], p.max[0]);
                slot[1] = map_range(gy, p.min[1], p.max[1]);
            } else if eq_param_any(name, &["Eye::Left::Move", "Eye::Right::Move"]) {
                slot[0] = map_range(gx, p.min[0], p.max[0]);
                if p.is_2d {
                    slot[1] = map_range(gy, p.min[1], p.max[1]);
                }
            } else if eq_param_any(
                name,
                &[
                    "Eye::Blink",
                    "Eyes::Blink",
                    "Blink",
                    "Eye::Left::Blink",
                    "Eye::Right::Blink",
                ],
            ) {
                slot[0] = map_01(blink, p.min[0], p.max[0]);
            } else if eq_param_any(name, &["ParamEyeLOpen", "ParamEyeROpen"]) {
                slot[0] = map_01(1.0 - blink, p.min[0], p.max[0]);
            } else if eq_param_any(name, &["Breath", "ParamBreath"]) {
                slot[0] = map_range(breath, p.min[0], p.max[0]);
            } else if eq_param_any(name, &["Mouth::Shape"]) && p.is_2d {
                // Inochi2D `Mouth:: Shape`: X = smile/width (rest 1.0), Y = mouth open (0..1).
                slot[0] = map_01(0.65 + 0.35 * mouth, p.min[0], p.max[0]);
                slot[1] = map_01(mouth, p.min[1], p.max[1]);
            } else if eq_param_any(name, &["Mouth::Open", "Mouth", "ParamMouthOpenY"]) {
                slot[0] = map_01(mouth, p.min[0], p.max[0]);
            } else if eq_param_any(name, &["Body::Sway", "Body::X::Move", "ParamBodyAngleX"]) {
                slot[0] = map_range(gx * 0.4, p.min[0], p.max[0]);
            }
        }
    }
}

/// Case- and whitespace-insensitive parameter name matcher (handles Inochi2D `"Head:: Yaw-Pitch"`
/// as well as compact `"Head::Yaw-Pitch"`).
fn eq_param_any(name: &str, candidates: &[&str]) -> bool {
    candidates.iter().any(|cand| {
        let mut a = name.bytes().filter(|b| !b.is_ascii_whitespace());
        let mut b = cand.bytes().filter(|b| !b.is_ascii_whitespace());
        loop {
            match (a.next(), b.next()) {
                (Some(x), Some(y)) if x.eq_ignore_ascii_case(&y) => continue,
                (None, None) => return true,
                _ => return false,
            }
        }
    })
}

/// Evaluated state of a single [`vecanim_ir::IrRigNode`] for one frame.
#[derive(Clone, Debug)]
pub struct EvaluatedRigNode {
    /// Local transform `[a, b, c, d, tx, ty]` after parameter bindings.
    pub local_transform: [f32; 6],
    /// Accumulated world transform `[a, b, c, d, tx, ty]`.
    pub world_transform: [f32; 6],
    /// Evaluated Z-sort depth (higher values draw earlier / further back).
    pub z_sort: f32,
    /// Accumulated opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Accumulated visibility.
    pub visible: bool,
    /// Accumulated per-vertex or per-control-point 2D deformation deltas in local space.
    pub deform_deltas: Vec<[f32; 2]>,
    /// Final world-space deformed vertices (populated for `Mesh` and `WarpGrid` nodes).
    pub world_points: Vec<[f32; 2]>,
}

impl Default for EvaluatedRigNode {
    fn default() -> Self {
        Self {
            local_transform: IDENTITY_TRANSFORM,
            world_transform: IDENTITY_TRANSFORM,
            z_sort: 0.0,
            opacity: 1.0,
            visible: true,
            deform_deltas: Vec::new(),
            world_points: Vec::new(),
        }
    }
}

/// Reusable per-frame evaluated rig output (world transforms, deformed meshes, warp grids, draw order).
#[derive(Clone, Debug, Default)]
pub struct EvaluatedRig {
    /// Per-node evaluated state aligned 1:1 with `IrRigScene::nodes`.
    pub nodes: Vec<EvaluatedRigNode>,
    /// Top-level drawable node indices (`Mesh`, `VectorRef`, `Composite` not inside another
    /// `Composite`) sorted back-to-front (highest `z_sort` first).
    pub draw_order: Vec<usize>,
    /// For each node, the nearest ancestor `Composite` node index (if any).
    pub composite_owner: Vec<Option<usize>>,
    /// Internal scratch per-node pre-matrix transform deltas `(tx, ty, rot, sx, sy)`.
    local_trs: Vec<[f32; 5]>,
    resolved: Vec<u8>,
    warp_invs: Vec<(usize, [f32; 6], [f32; 6])>,
}

impl EvaluatedRig {
    /// Creates an empty reusable [`EvaluatedRig`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Collects direct drawable descendants of `composite_idx` sorted back-to-front into `out`.
    pub fn fill_composite_draw_order(&self, rig: &IrRigScene, composite_idx: usize, out: &mut Vec<usize>) {
        out.clear();
        for (i, node) in rig.nodes.iter().enumerate() {
            if self.composite_owner.get(i).copied().flatten() == Some(composite_idx)
                && matches!(
                    node.kind,
                    IrRigNodeKind::Mesh(_) | IrRigNodeKind::VectorRef { .. } | IrRigNodeKind::Composite
                )
            {
                out.push(i);
            }
        }
        let nodes_ref = &self.nodes;
        out.sort_by(|&a, &b| {
            nodes_ref[b]
                .z_sort
                .total_cmp(&nodes_ref[a].z_sort)
                .then_with(|| a.cmp(&b))
        });
    }

    /// Evaluates only node world transforms (skipping deform tables, mesh vertices, and draw order),
    /// used internally before stepping physics chains.
    pub fn eval_transforms_only(&mut self, rig: &IrRigScene, values: &[[f32; 2]]) {
        self.eval_core(rig, values, false);
    }

    /// Evaluates `rig` at the given parameter `values` slice (aligned with `rig.params`).
    pub fn eval_from_params(&mut self, rig: &IrRigScene, values: &[[f32; 2]]) {
        self.eval_core(rig, values, true);
    }

    fn eval_core(&mut self, rig: &IrRigScene, values: &[[f32; 2]], include_geometry: bool) {
        let n = rig.nodes.len();
        if self.nodes.len() != n {
            self.nodes.resize_with(n, EvaluatedRigNode::default);
        }
        self.local_trs.clear();
        self.local_trs.reserve(n);
        self.resolved.clear();
        self.resolved.resize(n, 0);
        self.composite_owner.clear();
        self.composite_owner.resize(n, None);

        // 1. Reset to rest pose.
        for (node, out) in rig.nodes.iter().zip(self.nodes.iter_mut()) {
            self.local_trs.push([
                node.translation[0],
                node.translation[1],
                node.rotation,
                node.scale[0],
                node.scale[1],
            ]);
            out.z_sort = node.z_sort;
            out.opacity = node.opacity.clamp(0.0, 1.0);
            out.visible = node.visible;
            if include_geometry {
                let needed_pts = match &node.kind {
                    IrRigNodeKind::Mesh(m) => m.verts.len(),
                    IrRigNodeKind::WarpGrid(g) => g.rest_points.len(),
                    // Sized lazily in step 2 only when a Deform binding actually targets a VectorRef.
                    IrRigNodeKind::VectorRef { .. } | IrRigNodeKind::Transform | IrRigNodeKind::Composite => {
                        0
                    },
                };
                out.deform_deltas.clear();
                out.deform_deltas.resize(needed_pts, [0.0, 0.0]);
            }
        }

        // 2. Apply all parameter bindings.
        for (p_idx, param) in rig.params.iter().enumerate() {
            let val = values.get(p_idx).copied().unwrap_or(param.default);
            let norm = normalize_param(param, val);
            for binding in &param.bindings {
                let target_idx = binding.target_node as usize;
                if target_idx >= n {
                    continue;
                }
                match binding.target {
                    IrBindingTarget::Deform => {
                        if include_geometry
                            && let Some(deltas) =
                                self.nodes.get_mut(target_idx).map(|nd| &mut nd.deform_deltas)
                        {
                            if deltas.is_empty()
                                && let IrRigNodeKind::VectorRef { scene_node } = rig.nodes[target_idx].kind
                                && let Some(sc) = rig.vector_scene.as_ref()
                            {
                                let needed = count_scene_node_points(&sc.nodes, scene_node as usize, 0);
                                deltas.resize(needed, [0.0, 0.0]);
                            }
                            sample_binding_deform(param, binding, norm, deltas);
                        }
                    },
                    other => {
                        let Some(s) = sample_binding_scalar(param, binding, norm) else {
                            continue;
                        };
                        let trs = &mut self.local_trs[target_idx];
                        let out = &mut self.nodes[target_idx];
                        match other {
                            IrBindingTarget::TransformTx => {
                                trs[0] = if binding.additive { trs[0] + s } else { s };
                            },
                            IrBindingTarget::TransformTy => {
                                trs[1] = if binding.additive { trs[1] + s } else { s };
                            },
                            IrBindingTarget::TransformRotZ => {
                                trs[2] = if binding.additive { trs[2] + s } else { s };
                            },
                            IrBindingTarget::TransformSx => {
                                trs[3] = if binding.additive { trs[3] + s } else { trs[3] * s };
                            },
                            IrBindingTarget::TransformSy => {
                                trs[4] = if binding.additive { trs[4] + s } else { trs[4] * s };
                            },
                            IrBindingTarget::ZSort => {
                                out.z_sort = if binding.additive { out.z_sort + s } else { s };
                            },
                            IrBindingTarget::Opacity => {
                                out.opacity = if binding.additive {
                                    (out.opacity + s).clamp(0.0, 1.0)
                                } else {
                                    (out.opacity * s).clamp(0.0, 1.0)
                                };
                            },
                            IrBindingTarget::Deform => {},
                        }
                    },
                }
            }
        }

        // 3. Build local matrices and resolve world hierarchy (cycle-safe).
        for i in 0..n {
            let [tx, ty, rot, sx, sy] = self.local_trs[i];
            let c = cosf(rot);
            let s = sinf(rot);
            self.nodes[i].local_transform = [c * sx, s * sx, -s * sy, c * sy, tx, ty];
        }
        for i in 0..n {
            self.resolve_world_node(rig, i, 0);
        }

        if !include_geometry {
            return;
        }

        // 4. Compute deformed local lattice points and world/inverse transforms for every WarpGrid.
        self.warp_invs.clear();
        for (i, node) in rig.nodes.iter().enumerate() {
            if let IrRigNodeKind::WarpGrid(grid) = &node.kind {
                let wm = self.nodes[i].world_transform;
                let out = &mut self.nodes[i];
                out.world_points.clear();
                out.world_points.reserve(grid.rest_points.len());
                for (pt, delta) in grid.rest_points.iter().zip(out.deform_deltas.iter()) {
                    out.world_points.push([pt[0] + delta[0], pt[1] + delta[1]]);
                }
                if let Some(inv) = invert_affine(wm) {
                    self.warp_invs.push((i, wm, inv));
                }
            }
        }

        // 5. Compute final world-space deformed vertices for every Mesh node (reusing capacity).
        let mut mesh_warps: Vec<(usize, [f32; 6], [f32; 6])> = Vec::new();
        for (i, node) in rig.nodes.iter().enumerate() {
            let IrRigNodeKind::Mesh(mesh) = &node.kind else {
                continue;
            };
            mesh_warps.clear();
            for &(gi, grid_wm, grid_inv) in &self.warp_invs {
                if let IrRigNodeKind::WarpGrid(grid) = &rig.nodes[gi].kind
                    && grid.target_nodes.contains(&(i as u32))
                {
                    mesh_warps.push((gi, grid_wm, grid_inv));
                }
            }
            let world_m = self.nodes[i].world_transform;
            let mut pts = core::mem::take(&mut self.nodes[i].world_points);
            pts.clear();
            pts.reserve(mesh.verts.len());
            for (vi, &v) in mesh.verts.iter().enumerate() {
                let d = self.nodes[i].deform_deltas.get(vi).copied().unwrap_or([0.0, 0.0]);
                let lx = v[0] - mesh.origin[0] + d[0];
                let ly = v[1] - mesh.origin[1] + d[1];
                let (mut wx, mut wy) = transform_point(world_m, lx, ly);

                // Apply any WarpGrid targeting this node in grid-local coordinates.
                for &(gi, grid_wm, grid_inv) in &mesh_warps {
                    if let IrRigNodeKind::WarpGrid(grid) = &rig.nodes[gi].kind {
                        let (gx, gy) = transform_point(grid_inv, wx, wy);
                        let warped = apply_warp_grid_point(grid, &self.nodes[gi].world_points, [gx, gy]);
                        let (nwx, nwy) = transform_point(grid_wm, warped[0], warped[1]);
                        wx = nwx;
                        wy = nwy;
                    }
                }
                pts.push([wx, wy]);
            }
            self.nodes[i].world_points = pts;
        }

        // 6. Compute top-level back-to-front draw order (excluding nodes owned by a Composite,
        // which are rendered inside their Composite's offscreen buffer).
        self.draw_order.clear();
        for (i, node) in rig.nodes.iter().enumerate() {
            if self.composite_owner[i].is_none()
                && matches!(
                    node.kind,
                    IrRigNodeKind::Mesh(_) | IrRigNodeKind::VectorRef { .. } | IrRigNodeKind::Composite
                )
            {
                self.draw_order.push(i);
            }
        }
        let nodes_ref = &self.nodes;
        self.draw_order.sort_by(|&a, &b| {
            nodes_ref[b]
                .z_sort
                .total_cmp(&nodes_ref[a].z_sort)
                .then_with(|| a.cmp(&b))
        });
    }

    fn resolve_world_node(&mut self, rig: &IrRigScene, idx: usize, depth: u8) {
        if self.resolved[idx] == 2 {
            return;
        }
        if self.resolved[idx] == 1 || depth > MAX_TREE_DEPTH {
            // Cycle or depth guard: treat as root.
            self.nodes[idx].world_transform = self.nodes[idx].local_transform;
            self.composite_owner[idx] = None;
            self.resolved[idx] = 2;
            return;
        }
        self.resolved[idx] = 1;
        if let Some(parent_u32) = rig.nodes[idx].parent {
            let p = parent_u32 as usize;
            if p < rig.nodes.len() {
                self.resolve_world_node(rig, p, depth + 1);
                let pm = self.nodes[p].world_transform;
                let p_is_composite = matches!(rig.nodes[p].kind, IrRigNodeKind::Composite);
                let pop = self.nodes[p].opacity;
                let pvis = self.nodes[p].visible;
                let pz = self.nodes[p].z_sort;
                let lm = self.nodes[idx].local_transform;
                self.nodes[idx].world_transform = mul_affine(pm, lm);
                // Composite groups apply group opacity once when compositing their offscreen
                // buffer onto the destination surface, rather than per-child.
                if !p_is_composite {
                    self.nodes[idx].opacity *= pop;
                }
                self.nodes[idx].visible &= pvis;
                self.nodes[idx].z_sort += pz;
                self.composite_owner[idx] = if p_is_composite {
                    Some(p)
                } else {
                    self.composite_owner[p]
                };
                self.resolved[idx] = 2;
                return;
            }
        }
        self.nodes[idx].world_transform = self.nodes[idx].local_transform;
        self.composite_owner[idx] = None;
        self.resolved[idx] = 2;
    }
}

/// Defensively clamps `val` into `[lo, hi]` without panicking even if a caller constructs an
/// unvalidated [`IrRigParam`] with `lo > hi` or non-finite bounds.
#[inline]
pub(crate) fn safe_clamp_param(val: f32, lo: f32, hi: f32, default: f32) -> f32 {
    let d = if default.is_finite() { default } else { 0.0 };
    let v = if val.is_finite() { val } else { d };
    if lo.is_finite() && hi.is_finite() {
        let (a, b) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        v.clamp(a, b)
    } else {
        v
    }
}

/// Reusable scratch buffers for zero-allocation Route A vector puppet evaluation.
#[derive(Clone, Debug, Default)]
pub struct VectorSceneScratch {
    source_digest: u64,
    has_source: bool,
    nodes: Vec<IrNode>,
    base_fast_bounds: Vec<Option<[f32; 4]>>,
    fast_bounds: Vec<Option<[f32; 4]>>,
    deformed: Vec<bool>,
    deformed_this_frame: Vec<bool>,
    reordered: bool,
    reordered_only_groups: bool,
    reordered_groups: Vec<IrNode>,
    reordered_group_bounds: Vec<Option<[f32; 4]>>,
    warps: Vec<(usize, [f32; 6], [f32; 6])>,
    matching_warps: Vec<(usize, [f32; 6], [f32; 6])>,
    root_z: Vec<(u32, f32, usize)>,
    seen: Vec<bool>,
}

impl VectorSceneScratch {
    /// Creates an empty reusable [`VectorSceneScratch`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the most recently evaluated `IrNode` slice stored in this scratch buffer.
    #[inline]
    pub fn nodes(&self) -> &[IrNode] {
        &self.nodes
    }

    /// Returns the precomputed per-node fast bounding hulls aligned 1:1 with [`Self::nodes`].
    #[inline]
    pub fn fast_bounds(&self) -> &[Option<[f32; 4]>] {
        &self.fast_bounds
    }
}

fn local_geom_fast_bounds(geom: &IrGeom) -> Option<[f32; 4]> {
    match *geom {
        IrGeom::Rect { x, y, w, h, .. } => {
            if w <= 0.0 || h <= 0.0 {
                None
            } else {
                Some([x, y, x + w, y + h])
            }
        },
        IrGeom::Circle { cx, cy, r } => {
            if r <= 0.0 {
                None
            } else {
                Some([cx - r, cy - r, cx + r, cy + r])
            }
        },
        IrGeom::Ellipse { cx, cy, rx, ry } => {
            if rx <= 0.0 || ry <= 0.0 {
                None
            } else {
                Some([cx - rx, cy - ry, cx + rx, cy + ry])
            }
        },
        IrGeom::Line { x1, y1, x2, y2 } => Some([x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)]),
        IrGeom::Path(ref cmds) => path_cmds_fast_bounds(cmds),
    }
}

fn path_cmds_fast_bounds(cmds: &[IrPathCmd]) -> Option<[f32; 4]> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut push = |x: f32, y: f32| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    };
    for &cmd in cmds {
        match cmd {
            IrPathCmd::MoveTo(x, y) | IrPathCmd::LineTo(x, y) => push(x, y),
            IrPathCmd::QuadTo(x1, y1, x2, y2) => {
                push(x1, y1);
                push(x2, y2);
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x3, y3) => {
                push(x1, y1);
                push(x2, y2);
                push(x3, y3);
            },
            IrPathCmd::Close => {},
        }
    }
    if min_x <= max_x && min_y <= max_y {
        Some([min_x, min_y, max_x, max_y])
    } else {
        None
    }
}

#[inline]
fn xform_bounds(b: [f32; 4], m: [f32; 6]) -> Option<[f32; 4]> {
    let corners = [(b[0], b[1]), (b[2], b[1]), (b[0], b[3]), (b[2], b[3])];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (x, y) in corners {
        let (tx, ty) = transform_point(m, x, y);
        if !tx.is_finite() || !ty.is_finite() {
            return None;
        }
        min_x = min_x.min(tx);
        min_y = min_y.min(ty);
        max_x = max_x.max(tx);
        max_y = max_y.max(ty);
    }
    Some([min_x, min_y, max_x, max_y])
}

fn compute_group_fast_bounds(nodes: &[IrNode], bounds: &[Option<[f32; 4]>], idx: usize) -> Option<[f32; 4]> {
    let IrNode::Group(g) = nodes.get(idx)? else {
        return None;
    };
    if g.clip_id.is_some() || g.mask_id.is_some() {
        return None;
    }
    let start = g.children.start as usize;
    let end = (g.children.end as usize).min(nodes.len());
    if start >= end {
        return None;
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for c_idx in start..end {
        match &nodes[c_idx] {
            IrNode::Shape(cs) => {
                if !cs.visible || cs.opacity <= 0.0 {
                    continue;
                }
                if !matches!(cs.stroke, IrPaint::None) || cs.clip_id.is_some() || cs.mask_id.is_some() {
                    return None;
                }
                if let Some(cb) = bounds[c_idx] {
                    let tb = xform_bounds(cb, cs.transform)?;
                    min_x = min_x.min(tb[0]);
                    min_y = min_y.min(tb[1]);
                    max_x = max_x.max(tb[2]);
                    max_y = max_y.max(tb[3]);
                }
            },
            IrNode::Group(cg) => {
                if !cg.visible || cg.opacity <= 0.0 {
                    continue;
                }
                let cb = bounds[c_idx]?;
                let tb = xform_bounds(cb, cg.transform)?;
                min_x = min_x.min(tb[0]);
                min_y = min_y.min(tb[1]);
                max_x = max_x.max(tb[2]);
                max_y = max_y.max(tb[3]);
            },
        }
    }
    if min_x <= max_x && min_y <= max_y {
        Some([min_x, min_y, max_x, max_y])
    } else {
        None
    }
}

/// Evaluates a Route A vector puppet into reusable `scratch` buffers (zero per-frame heap
/// allocations on steady-state frames), returning a borrowed [`EvaluatedScene`].
pub fn eval_vector_scene_into<'a>(
    rig: &'a IrRigScene,
    eval: &EvaluatedRig,
    view_box: [f32; 4],
    reorder_roots: bool,
    scratch: &'a mut VectorSceneScratch,
) -> Option<EvaluatedScene<'a>> {
    eval_vector_scene_with_bounds(rig, eval, view_box, reorder_roots, scratch).map(|(ev, _)| ev)
}

fn compute_vector_scene_digest(scene: &vecanim_ir::IrScene) -> u64 {
    #[inline]
    fn mix(h: &mut u64, v: u64) {
        *h = (*h ^ v).wrapping_mul(0x0100_0000_01b3);
    }
    #[inline]
    fn mix_f32(h: &mut u64, f: f32) {
        mix(h, u64::from(f.to_bits()));
    }
    #[inline]
    fn mix_color(h: &mut u64, c: vecanim_ir::IrColor) {
        match c {
            vecanim_ir::IrColor::CurrentColor => mix(h, 1),
            vecanim_ir::IrColor::Rgba(rgba) => mix(h, 2 | (u64::from(rgba) << 8)),
        }
    }
    #[inline]
    fn mix_paint(h: &mut u64, p: IrPaint) {
        match p {
            IrPaint::None => mix(h, 0),
            IrPaint::Solid(c) => mix_color(h, c),
            IrPaint::Gradient(id) => mix(h, 3 | (u64::from(id) << 8)),
        }
    }
    fn mix_geom(h: &mut u64, geom: &IrGeom) {
        match geom {
            IrGeom::Rect {
                x,
                y,
                w,
                h: rh,
                rx,
                ry,
            } => {
                mix(h, 10);
                for &v in &[x, y, w, rh, rx, ry] {
                    mix_f32(h, *v);
                }
            },
            IrGeom::Circle { cx, cy, r } => {
                mix(h, 11);
                for &v in &[cx, cy, r] {
                    mix_f32(h, *v);
                }
            },
            IrGeom::Ellipse { cx, cy, rx, ry } => {
                mix(h, 12);
                for &v in &[cx, cy, rx, ry] {
                    mix_f32(h, *v);
                }
            },
            IrGeom::Line { x1, y1, x2, y2 } => {
                mix(h, 13);
                for &v in &[x1, y1, x2, y2] {
                    mix_f32(h, *v);
                }
            },
            IrGeom::Path(cmds) => {
                mix(h, 14 | ((cmds.len() as u64) << 8));
                for cmd in cmds {
                    match *cmd {
                        IrPathCmd::MoveTo(x, y) => {
                            mix(h, (u64::from(x.to_bits()) << 32) | u64::from(y.to_bits()));
                        },
                        IrPathCmd::LineTo(x, y) => {
                            mix(h, 0x1000_0001 ^ ((u64::from(x.to_bits()) << 32) | u64::from(y.to_bits())));
                        },
                        IrPathCmd::QuadTo(x1, y1, x2, y2) => {
                            mix(h, (u64::from(x1.to_bits()) << 32) | u64::from(y1.to_bits()));
                            mix(h, (u64::from(x2.to_bits()) << 32) | u64::from(y2.to_bits()));
                        },
                        IrPathCmd::CubicTo(x1, y1, x2, y2, x3, y3) => {
                            mix(h, (u64::from(x1.to_bits()) << 32) | u64::from(y1.to_bits()));
                            mix(h, (u64::from(x2.to_bits()) << 32) | u64::from(y2.to_bits()));
                            mix(h, (u64::from(x3.to_bits()) << 32) | u64::from(y3.to_bits()));
                        },
                        IrPathCmd::Close => mix(h, 0x7fff_ffff),
                    }
                }
            },
        }
    }

    let mut h = 0xcbf2_9ce4_8422_2325u64;
    mix(&mut h, scene.nodes.as_ptr() as usize as u64);
    mix(&mut h, scene.nodes.len() as u64);
    mix(
        &mut h,
        (u64::from(scene.root_children.start) << 32) | u64::from(scene.root_children.end),
    );
    mix(
        &mut h,
        ((scene.gradients.len() as u64) << 32)
            | ((scene.clip_paths.len() as u64) << 16)
            | (scene.masks.len() as u64),
    );
    for grad in &scene.gradients {
        match grad.kind {
            IrGradientKind::Linear { x1, y1, x2, y2 } => {
                mix(&mut h, 0x20);
                for v in [x1, y1, x2, y2] {
                    mix_f32(&mut h, v);
                }
            },
            IrGradientKind::Radial { cx, cy, r, fx, fy } => {
                mix(&mut h, 0x21);
                for v in [cx, cy, r, fx, fy] {
                    mix_f32(&mut h, v);
                }
            },
        }
        let spread_tag = match grad.spread {
            IrSpreadMethod::Pad => 0u64,
            IrSpreadMethod::Reflect => 1u64,
            IrSpreadMethod::Repeat => 2u64,
        };
        mix(
            &mut h,
            u64::from(grad.user_space_on_use) | (spread_tag << 2) | ((grad.stops.len() as u64) << 8),
        );
        for &m in &grad.transform {
            mix_f32(&mut h, m);
        }
        for st in &grad.stops {
            mix_f32(&mut h, st.offset);
            mix_color(&mut h, st.color);
            mix_f32(&mut h, st.opacity);
        }
    }
    for cp in &scene.clip_paths {
        mix(
            &mut h,
            0x30 | (u64::from(cp.user_space_on_use) << 8) | ((cp.items.len() as u64) << 16),
        );
        for &m in &cp.transform {
            mix_f32(&mut h, m);
        }
        for item in &cp.items {
            mix(&mut h, u64::from(item.even_odd));
            for &m in &item.transform {
                mix_f32(&mut h, m);
            }
            mix_geom(&mut h, &item.geom);
        }
    }
    for mk in &scene.masks {
        mix(
            &mut h,
            0x40 | (u64::from(mk.alpha_mask) << 8)
                | (u64::from(mk.inverted) << 9)
                | (u64::from(mk.mask_units_user_space) << 10)
                | (u64::from(mk.content_units_user_space) << 11)
                | (u64::from(mk.children.start) << 16)
                | (u64::from(mk.children.end) << 40),
        );
        if let Some(b) = mk.bounds {
            mix(&mut h, 1);
            for v in b {
                mix_f32(&mut h, v);
            }
        } else {
            mix(&mut h, 0);
        }
    }
    for node in &scene.nodes {
        match node {
            IrNode::Group(g) => {
                mix(
                    &mut h,
                    1 | (u64::from(g.visible) << 8)
                        | (u64::from(g.children.start) << 16)
                        | (u64::from(g.children.end) << 40),
                );
                mix(
                    &mut h,
                    (u64::from(g.clip_id.unwrap_or(u16::MAX)) << 16)
                        | u64::from(g.mask_id.unwrap_or(u16::MAX)),
                );
                mix_f32(&mut h, g.opacity);
                for &m in &g.transform {
                    mix_f32(&mut h, m);
                }
            },
            IrNode::Shape(s) => {
                let cap_tag = match s.stroke_linecap {
                    IrLineCap::Butt => 0u64,
                    IrLineCap::Round => 1u64,
                    IrLineCap::Square => 2u64,
                };
                let join_tag = match s.stroke_linejoin {
                    IrLineJoin::Miter => 0u64,
                    IrLineJoin::Round => 1u64,
                    IrLineJoin::Bevel => 2u64,
                };
                mix(
                    &mut h,
                    2 | (u64::from(s.fill_rule_evenodd) << 8)
                        | (u64::from(s.paint_order_stroke_first) << 9)
                        | (u64::from(s.visible) << 10)
                        | (cap_tag << 11)
                        | (join_tag << 13)
                        | (u64::from(s.clip_id.unwrap_or(u16::MAX)) << 16)
                        | (u64::from(s.mask_id.unwrap_or(u16::MAX)) << 32),
                );
                mix_paint(&mut h, s.fill);
                mix_paint(&mut h, s.stroke);
                mix_f32(&mut h, s.opacity);
                mix_f32(&mut h, s.fill_opacity);
                mix_f32(&mut h, s.stroke_opacity);
                mix_f32(&mut h, s.stroke_width);
                mix_f32(&mut h, s.stroke_miterlimit);
                mix_f32(&mut h, s.stroke_dashoffset);
                mix(&mut h, s.stroke_dasharray.len() as u64);
                for &d in &s.stroke_dasharray {
                    mix_f32(&mut h, d);
                }
                for &m in &s.transform {
                    mix_f32(&mut h, m);
                }
                mix_geom(&mut h, &s.geom);
            },
        }
    }
    h
}

/// Returns `true` when `rig` is a pure vector puppet whose [`IrRigNodeKind::VectorRef`] nodes
/// map 1:1 onto `vector_scene.root_children` with no `Mesh` or `Composite` nodes and no per-node
/// `tint`, `screen_tint`, non-`Normal` `blend_mode`, or rig `masks`.
pub fn is_pure_simple_vector_rig(rig: &IrRigScene) -> bool {
    let Some(base_scene) = rig.vector_scene.as_ref() else {
        return false;
    };
    if !rig.textures.is_empty() {
        return false;
    }
    let r_start = base_scene.root_children.start as usize;
    let r_end = base_scene.root_children.end as usize;
    if r_start > r_end || r_end > base_scene.nodes.len() {
        return false;
    }
    let root_count = r_end - r_start;
    let mut seen = vec![false; root_count];
    let mut ref_count = 0usize;
    for node in &rig.nodes {
        match node.kind {
            IrRigNodeKind::Mesh(_) | IrRigNodeKind::Composite => return false,
            IrRigNodeKind::Transform | IrRigNodeKind::WarpGrid(_) => {},
            IrRigNodeKind::VectorRef { scene_node } => {
                if !node.masks.is_empty() || node.blend_mode != IrBlendMode::Normal {
                    return false;
                }
                if (node.tint[0] - 1.0).abs() > 1e-4
                    || (node.tint[1] - 1.0).abs() > 1e-4
                    || (node.tint[2] - 1.0).abs() > 1e-4
                    || node.screen_tint[0].abs() > 1e-4
                    || node.screen_tint[1].abs() > 1e-4
                    || node.screen_tint[2].abs() > 1e-4
                {
                    return false;
                }
                let sn = scene_node as usize;
                if sn < r_start || sn >= r_end {
                    return false;
                }
                let slot = sn - r_start;
                if seen[slot] {
                    return false;
                }
                seen[slot] = true;
                ref_count += 1;
            },
        }
    }
    ref_count == root_count
}

/// Returns `true` when two or more [`IrRigNodeKind::VectorRef`] nodes reference overlapping
/// nodes in `rig.vector_scene`.
pub fn rig_has_duplicate_vector_refs(rig: &IrRigScene) -> bool {
    let Some(base_scene) = rig.vector_scene.as_ref() else {
        return false;
    };
    let mut claimed = vec![false; base_scene.nodes.len()];
    for node in &rig.nodes {
        let IrRigNodeKind::VectorRef { scene_node } = node.kind else {
            continue;
        };
        let sn = scene_node as usize;
        if sn >= claimed.len() {
            continue;
        }
        if claimed[sn] {
            return true;
        }
        claimed[sn] = true;
        if let IrNode::Group(g) = &base_scene.nodes[sn] {
            let cs = (g.children.start as usize).min(claimed.len());
            let ce = (g.children.end as usize).min(claimed.len());
            for c in &mut claimed[cs..ce] {
                if *c {
                    return true;
                }
                *c = true;
            }
        }
    }
    false
}

/// Evaluates a Route A vector puppet into reusable `scratch` buffers and also returns
/// precomputed per-node local bounding hulls aligned 1:1 with `EvaluatedScene::nodes`
/// for O(1) multi-band / multi-core tile culling.
pub fn eval_vector_scene_with_bounds<'a>(
    rig: &'a IrRigScene,
    eval: &EvaluatedRig,
    view_box: [f32; 4],
    reorder_roots: bool,
    scratch: &'a mut VectorSceneScratch,
) -> Option<(EvaluatedScene<'a>, &'a [Option<[f32; 4]>])> {
    eval_vector_scene_filtered(rig, eval, view_box, reorder_roots, None, scratch)
}

/// Evaluates `rig.vector_scene` applying only the single [`IrRigNodeKind::VectorRef`] node
/// at `target_rig_idx` (used when two `VectorRef` rig nodes share one `scene_node`).
pub fn eval_single_vector_ref_with_bounds<'a>(
    rig: &'a IrRigScene,
    eval: &EvaluatedRig,
    target_rig_idx: usize,
    view_box: [f32; 4],
    scratch: &'a mut VectorSceneScratch,
) -> Option<(EvaluatedScene<'a>, &'a [Option<[f32; 4]>])> {
    eval_vector_scene_filtered(rig, eval, view_box, false, Some(target_rig_idx), scratch)
}

fn eval_vector_scene_filtered<'a>(
    rig: &'a IrRigScene,
    eval: &EvaluatedRig,
    view_box: [f32; 4],
    reorder_roots: bool,
    only_rig_idx: Option<usize>,
    scratch: &'a mut VectorSceneScratch,
) -> Option<(EvaluatedScene<'a>, &'a [Option<[f32; 4]>])> {
    let base_scene = rig.vector_scene.as_ref()?;
    let src_digest = compute_vector_scene_digest(base_scene);
    let r_start = base_scene.root_children.start as usize;
    let r_end = (base_scene.root_children.end as usize).min(base_scene.nodes.len());

    if !scratch.has_source
        || scratch.source_digest != src_digest
        || scratch.nodes.len() != base_scene.nodes.len()
        || (scratch.reordered && !scratch.reordered_only_groups)
    {
        scratch.nodes.clone_from(&base_scene.nodes);
        scratch.deformed.clear();
        scratch.deformed.resize(base_scene.nodes.len(), false);
        scratch.deformed_this_frame.clear();
        scratch.deformed_this_frame.resize(base_scene.nodes.len(), false);
        scratch.base_fast_bounds.clear();
        scratch.base_fast_bounds.resize(base_scene.nodes.len(), None);
        for (i, n) in scratch.nodes.iter().enumerate() {
            if let IrNode::Shape(s) = n {
                scratch.base_fast_bounds[i] = local_geom_fast_bounds(&s.geom);
            }
        }
        for i in (0..scratch.nodes.len()).rev() {
            if matches!(scratch.nodes[i], IrNode::Group(_)) {
                scratch.base_fast_bounds[i] =
                    compute_group_fast_bounds(&scratch.nodes, &scratch.base_fast_bounds, i);
            }
        }
        scratch.fast_bounds.clone_from(&scratch.base_fast_bounds);
        scratch.source_digest = src_digest;
        scratch.has_source = true;
        scratch.reordered = false;
        scratch.reordered_only_groups = false;
    } else {
        if scratch.reordered && scratch.reordered_only_groups {
            // Root entries were pure lightweight IrGroup headers: restore them in-place
            // without cloning any leaf Vec<IrPathCmd> buffers!
            for idx in r_start..r_end {
                if let (IrNode::Group(dg), IrNode::Group(sg)) =
                    (&mut scratch.nodes[idx], &base_scene.nodes[idx])
                {
                    *dg = sg.clone();
                }
                scratch.fast_bounds[idx] = scratch.base_fast_bounds[idx];
            }
            scratch.reordered = false;
            scratch.reordered_only_groups = false;
        }
        scratch.deformed_this_frame.fill(false);
        for (idx, (dst, src)) in scratch.nodes.iter_mut().zip(base_scene.nodes.iter()).enumerate() {
            match (dst, src) {
                (IrNode::Group(dg), IrNode::Group(sg)) => {
                    dg.transform = sg.transform;
                    dg.opacity = sg.opacity;
                    dg.visible = sg.visible;
                    scratch.fast_bounds[idx] = scratch.base_fast_bounds[idx];
                },
                (IrNode::Shape(ds), IrNode::Shape(ss)) => {
                    ds.transform = ss.transform;
                    ds.opacity = ss.opacity;
                    ds.visible = ss.visible;
                },
                (d, s) => {
                    *d = s.clone();
                    scratch.fast_bounds[idx] = scratch.base_fast_bounds[idx];
                    scratch.deformed[idx] = false;
                },
            }
        }
    }

    // Precompute WarpGrid world/inverse transforms once (skipping singular or zero-displacement grids).
    scratch.warps.clear();
    for (gi, gnode) in rig.nodes.iter().enumerate() {
        if matches!(gnode.kind, IrRigNodeKind::WarpGrid(_))
            && let Some(gev) = eval.nodes.get(gi)
            && gev
                .deform_deltas
                .iter()
                .any(|d| d[0].abs() > 1e-4 || d[1].abs() > 1e-4)
            && let Some(inv) = invert_affine(gev.world_transform)
        {
            scratch.warps.push((gi, gev.world_transform, inv));
        }
    }

    scratch.root_z.clear();

    for (rig_idx, rnode) in rig.nodes.iter().enumerate() {
        if let Some(target_idx) = only_rig_idx
            && rig_idx != target_idx
        {
            continue;
        }
        let IrRigNodeKind::VectorRef { scene_node } = rnode.kind else {
            continue;
        };
        let Some(ev) = eval.nodes.get(rig_idx) else {
            continue;
        };
        let sn = scene_node as usize;
        if sn >= scratch.nodes.len() {
            continue;
        }
        match &mut scratch.nodes[sn] {
            IrNode::Group(g) => {
                g.transform = mul_affine(ev.world_transform, g.transform);
                g.opacity = (g.opacity * ev.opacity).clamp(0.0, 1.0);
                g.visible &= ev.visible;
            },
            IrNode::Shape(s) => {
                s.transform = mul_affine(ev.world_transform, s.transform);
                s.opacity = (s.opacity * ev.opacity).clamp(0.0, 1.0);
                s.visible &= ev.visible;
            },
        }

        scratch.matching_warps.clear();
        for &(gi, grid_wm, grid_inv) in &scratch.warps {
            if let IrRigNodeKind::WarpGrid(g) = &rig.nodes[gi].kind
                && g.target_nodes.contains(&(rig_idx as u32))
            {
                scratch.matching_warps.push((gi, grid_wm, grid_inv));
            }
        }
        let has_warp = !scratch.matching_warps.is_empty();
        let has_delta = ev.deform_deltas.iter().any(|d| d[0] != 0.0 || d[1] != 0.0);
        if has_warp || has_delta {
            let mut delta_cursor = 0usize;
            deform_scene_subtree(
                &base_scene.nodes,
                &mut scratch.nodes,
                &mut scratch.fast_bounds,
                &mut scratch.deformed,
                &mut scratch.deformed_this_frame,
                sn,
                IDENTITY_TRANSFORM,
                &ev.deform_deltas,
                &mut delta_cursor,
                rig,
                eval,
                &scratch.matching_warps,
                0,
            );
        }

        if reorder_roots && base_scene.root_children.contains(&scene_node) {
            scratch.root_z.push((scene_node, ev.z_sort, rig_idx));
        }
    }

    // Restore any shape that was deformed on an earlier frame but had zero deformation this frame.
    for idx in 0..scratch.nodes.len() {
        if scratch.deformed[idx] && !scratch.deformed_this_frame[idx] {
            if let (IrNode::Shape(ds), IrNode::Shape(ss)) = (&mut scratch.nodes[idx], &base_scene.nodes[idx])
                && let (IrGeom::Path(dc), IrGeom::Path(sc)) = (&mut ds.geom, &ss.geom)
            {
                dc.clear();
                dc.extend_from_slice(sc);
            }
            scratch.fast_bounds[idx] = scratch.base_fast_bounds[idx];
            scratch.deformed[idx] = false;
        }
    }

    if reorder_roots {
        let root_count = r_end.saturating_sub(r_start);
        if !scratch.root_z.is_empty() && r_end <= scratch.nodes.len() {
            scratch.seen.clear();
            scratch.seen.resize(root_count, false);
            let mut unique_all = true;
            for &(sn, _, _) in &scratch.root_z {
                let slot = (sn as usize) - r_start;
                if scratch.seen[slot] {
                    unique_all = false;
                    break;
                }
                scratch.seen[slot] = true;
            }
            if unique_all {
                for (slot, &was_seen) in scratch.seen.iter().enumerate() {
                    if !was_seen {
                        scratch
                            .root_z
                            .push(((r_start + slot) as u32, 0.0, usize::MAX - root_count + slot));
                    }
                }
                scratch
                    .root_z
                    .sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
                let already_ordered = scratch
                    .root_z
                    .iter()
                    .enumerate()
                    .all(|(slot, &(sn, _, _))| sn as usize == r_start + slot);
                if !already_ordered {
                    let only_groups = scratch.nodes[r_start..r_end]
                        .iter()
                        .all(|n| matches!(n, IrNode::Group(_)));
                    scratch.reordered_groups.clear();
                    scratch.reordered_group_bounds.clear();
                    for &(sn, _, _) in &scratch.root_z {
                        scratch.reordered_groups.push(scratch.nodes[sn as usize].clone());
                        scratch
                            .reordered_group_bounds
                            .push(scratch.fast_bounds[sn as usize]);
                    }
                    scratch.nodes[r_start..r_end].clone_from_slice(&scratch.reordered_groups);
                    scratch.fast_bounds[r_start..r_end].copy_from_slice(&scratch.reordered_group_bounds);
                    scratch.reordered = true;
                    scratch.reordered_only_groups = only_groups;
                }
            }
        }
    }

    Some((
        EvaluatedScene {
            scene: base_scene,
            view_box,
            nodes: alloc::borrow::Cow::Borrowed(&scratch.nodes),
        },
        &scratch.fast_bounds,
    ))
}

/// Evaluates a Route A vector puppet by applying `eval` (transforms, opacities, `DeformDelta`,
/// `WarpGrid` lattice deformations, and `z_sort` root draw order) onto `rig.vector_scene`,
/// producing an [`EvaluatedScene`] ready for `vecanim::render_evaluated_tile_with_scratch`.
pub fn eval_vector_scene<'a>(
    rig: &'a IrRigScene,
    eval: &EvaluatedRig,
    view_box: [f32; 4],
) -> Option<EvaluatedScene<'a>> {
    let mut scratch = VectorSceneScratch::new();
    eval_vector_scene_into(rig, eval, view_box, true, &mut scratch)?;
    let base_scene = rig.vector_scene.as_ref()?;
    Some(EvaluatedScene {
        scene: base_scene,
        view_box,
        nodes: alloc::borrow::Cow::Owned(scratch.nodes),
    })
}

/// Same as [`eval_vector_scene`], but keeps `vector_scene.nodes` at their original indices
/// (for hybrid A+B rendering that iterates `eval.draw_order` one `VectorRef` at a time).
pub fn eval_vector_scene_unordered<'a>(
    rig: &'a IrRigScene,
    eval: &EvaluatedRig,
    view_box: [f32; 4],
) -> Option<EvaluatedScene<'a>> {
    let mut scratch = VectorSceneScratch::new();
    eval_vector_scene_into(rig, eval, view_box, false, &mut scratch)?;
    let base_scene = rig.vector_scene.as_ref()?;
    Some(EvaluatedScene {
        scene: base_scene,
        view_box,
        nodes: alloc::borrow::Cow::Owned(scratch.nodes),
    })
}

fn count_scene_node_points(nodes: &[IrNode], idx: usize, depth: u8) -> usize {
    if depth > MAX_TREE_DEPTH {
        return 0;
    }
    let Some(node) = nodes.get(idx) else {
        return 0;
    };
    match node {
        IrNode::Group(g) => {
            let mut sum = 0usize;
            for child in g.children.clone() {
                sum += count_scene_node_points(nodes, child as usize, depth + 1);
            }
            sum
        },
        IrNode::Shape(s) => {
            let IrGeom::Path(cmds) = &s.geom else {
                return 0;
            };
            let mut n = 0usize;
            for cmd in cmds {
                n += match cmd {
                    IrPathCmd::MoveTo(_, _) | IrPathCmd::LineTo(_, _) => 1,
                    IrPathCmd::QuadTo(_, _, _, _) => 2,
                    IrPathCmd::CubicTo(_, _, _, _, _, _) => 3,
                    IrPathCmd::Close => 0,
                };
            }
            n
        },
    }
}

#[inline]
fn is_identity_affine(m: [f32; 6]) -> bool {
    (m[0] - 1.0).abs() <= 1e-5
        && m[1].abs() <= 1e-5
        && m[2].abs() <= 1e-5
        && (m[3] - 1.0).abs() <= 1e-5
        && m[4].abs() <= 1e-5
        && m[5].abs() <= 1e-5
}

#[allow(clippy::too_many_arguments)]
fn deform_scene_subtree(
    base_nodes: &[IrNode],
    nodes: &mut [IrNode],
    fast_bounds: &mut [Option<[f32; 4]>],
    deformed: &mut [bool],
    deformed_this_frame: &mut [bool],
    idx: usize,
    parent_to_world: [f32; 6],
    deltas: &[[f32; 2]],
    delta_cursor: &mut usize,
    rig: &IrRigScene,
    eval: &EvaluatedRig,
    matching_warps: &[(usize, [f32; 6], [f32; 6])],
    depth: u8,
) {
    if depth > MAX_TREE_DEPTH || idx >= nodes.len() {
        return;
    }
    match &mut nodes[idx] {
        IrNode::Group(g) => {
            let cur_world = mul_affine(parent_to_world, g.transform);
            let children = g.children.clone();
            for child in children {
                deform_scene_subtree(
                    base_nodes,
                    nodes,
                    fast_bounds,
                    deformed,
                    deformed_this_frame,
                    child as usize,
                    cur_world,
                    deltas,
                    delta_cursor,
                    rig,
                    eval,
                    matching_warps,
                    depth + 1,
                );
            }
            fast_bounds[idx] = compute_group_fast_bounds(nodes, fast_bounds, idx);
        },
        IrNode::Shape(s) => {
            let shape_to_world = mul_affine(parent_to_world, s.transform);
            let world_to_shape = if is_identity_affine(shape_to_world) {
                IDENTITY_TRANSFORM
            } else {
                invert_affine(shape_to_world).unwrap_or(IDENTITY_TRANSFORM)
            };
            if let (IrGeom::Path(dst_cmds), Some(IrNode::Shape(base_s))) = (&mut s.geom, base_nodes.get(idx))
                && let IrGeom::Path(src_cmds) = &base_s.geom
            {
                deformed[idx] = true;
                deformed_this_frame[idx] = true;
                fast_bounds[idx] = deform_path_cmds_stream(
                    src_cmds,
                    dst_cmds,
                    deltas,
                    delta_cursor,
                    shape_to_world,
                    world_to_shape,
                    rig,
                    eval,
                    matching_warps,
                );
            }
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn deform_path_cmds_stream(
    src_cmds: &[IrPathCmd],
    dst_cmds: &mut Vec<IrPathCmd>,
    deltas: &[[f32; 2]],
    delta_cursor: &mut usize,
    shape_to_world: [f32; 6],
    world_to_shape: [f32; 6],
    rig: &IrRigScene,
    eval: &EvaluatedRig,
    matching_warps: &[(usize, [f32; 6], [f32; 6])],
) -> Option<[f32; 4]> {
    let single_warp = if matching_warps.len() == 1 {
        let (gi, grid_wm, grid_inv) = matching_warps[0];
        if let IrRigNodeKind::WarpGrid(grid) = &rig.nodes[gi].kind {
            let cols = usize::from(grid.cols);
            let rows = usize::from(grid.rows);
            let [x0, y0, x1, y1] = grid.bounds;
            let bw = x1 - x0;
            let bh = y1 - y0;
            let deltas_slice = eval.nodes[gi].deform_deltas.as_slice();
            if cols >= 2
                && rows >= 2
                && deltas_slice.len() == cols * rows
                && bw.abs() >= 1e-6
                && bh.abs() >= 1e-6
            {
                let s2g = mul_affine(grid_inv, shape_to_world);
                let g2s = mul_affine(world_to_shape, grid_wm);
                let is_id = is_identity_affine(s2g) && is_identity_affine(g2s);
                Some((
                    cols,
                    rows,
                    x0,
                    y0,
                    (cols - 1) as f32 / bw,
                    (rows - 1) as f32 / bh,
                    deltas_slice,
                    s2g,
                    g2s,
                    is_id,
                ))
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let has_deltas = !deltas.is_empty();
    let mut map_pt = |x: f32, y: f32| -> (f32, f32) {
        let (lx, ly) = if has_deltas {
            let d = deltas.get(*delta_cursor).copied().unwrap_or([0.0, 0.0]);
            *delta_cursor += 1;
            (x + d[0], y + d[1])
        } else {
            (x, y)
        };
        if let Some((
            cols,
            rows,
            x0,
            y0,
            scale_u,
            scale_v,
            grid_deltas,
            shape_to_grid,
            grid_to_shape,
            is_id,
        )) = single_warp
        {
            let (gx, gy) = if is_id {
                (lx, ly)
            } else {
                transform_point(shape_to_grid, lx, ly)
            };
            let u = ((gx - x0) * scale_u).clamp(0.0, (cols - 1) as f32);
            let v = ((gy - y0) * scale_v).clamp(0.0, (rows - 1) as f32);
            let cx = (u as usize).min(cols - 2);
            let cy = (v as usize).min(rows - 2);
            let fx = u - cx as f32;
            let fy = v - cy as f32;
            let r0 = cy * cols + cx;
            let r1 = r0 + cols;
            let d00 = grid_deltas[r0];
            let d10 = grid_deltas[r0 + 1];
            let d01 = grid_deltas[r1];
            let d11 = grid_deltas[r1 + 1];
            let top_x = d00[0] + (d10[0] - d00[0]) * fx;
            let top_y = d00[1] + (d10[1] - d00[1]) * fx;
            let bot_x = d01[0] + (d11[0] - d01[0]) * fx;
            let bot_y = d01[1] + (d11[1] - d01[1]) * fx;
            let wx = gx + top_x + (bot_x - top_x) * fy;
            let wy = gy + top_y + (bot_y - top_y) * fy;
            return if is_id {
                (wx, wy)
            } else {
                transform_point(grid_to_shape, wx, wy)
            };
        }
        if matching_warps.is_empty() {
            return (lx, ly);
        }
        let (mut wx, mut wy) = transform_point(shape_to_world, lx, ly);
        for &(gi, grid_wm, grid_inv) in matching_warps {
            if let IrRigNodeKind::WarpGrid(grid) = &rig.nodes[gi].kind {
                let (gx, gy) = transform_point(grid_inv, wx, wy);
                let warped = apply_warp_grid_point(grid, &eval.nodes[gi].world_points, [gx, gy]);
                let (nwx, nwy) = transform_point(grid_wm, warped[0], warped[1]);
                wx = nwx;
                wy = nwy;
            }
        }
        transform_point(world_to_shape, wx, wy)
    };

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut acc_pt = |x: f32, y: f32| {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    };

    dst_cmds.clear();
    dst_cmds.reserve(src_cmds.len());
    for &cmd in src_cmds {
        let out = match cmd {
            IrPathCmd::MoveTo(x, y) => {
                let (nx, ny) = map_pt(x, y);
                acc_pt(nx, ny);
                IrPathCmd::MoveTo(nx, ny)
            },
            IrPathCmd::LineTo(x, y) => {
                let (nx, ny) = map_pt(x, y);
                acc_pt(nx, ny);
                IrPathCmd::LineTo(nx, ny)
            },
            IrPathCmd::QuadTo(x1, y1, x2, y2) => {
                let (nx1, ny1) = map_pt(x1, y1);
                let (nx2, ny2) = map_pt(x2, y2);
                acc_pt(nx1, ny1);
                acc_pt(nx2, ny2);
                IrPathCmd::QuadTo(nx1, ny1, nx2, ny2)
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x3, y3) => {
                let (nx1, ny1) = map_pt(x1, y1);
                let (nx2, ny2) = map_pt(x2, y2);
                let (nx3, ny3) = map_pt(x3, y3);
                acc_pt(nx1, ny1);
                acc_pt(nx2, ny2);
                acc_pt(nx3, ny3);
                IrPathCmd::CubicTo(nx1, ny1, nx2, ny2, nx3, ny3)
            },
            IrPathCmd::Close => IrPathCmd::Close,
        };
        dst_cmds.push(out);
    }

    if min_x <= max_x && min_y <= max_y {
        Some([min_x, min_y, max_x, max_y])
    } else {
        None
    }
}

/// Bilinearly maps a 2D point `pt` through a deformed [`IrWarpGrid`] (`deformed_pts` aligned 1:1
/// with `grid.rest_points`).
pub fn apply_warp_grid_point(grid: &IrWarpGrid, deformed_pts: &[[f32; 2]], pt: [f32; 2]) -> [f32; 2] {
    let cols = usize::from(grid.cols);
    let rows = usize::from(grid.rows);
    if cols < 2 || rows < 2 || deformed_pts.len() != cols * rows {
        return pt;
    }
    let [x0, y0, x1, y1] = grid.bounds;
    let bw = x1 - x0;
    let bh = y1 - y0;
    if bw.abs() < 1e-6 || bh.abs() < 1e-6 {
        return pt;
    }

    let u_raw = (pt[0] - x0) / bw;
    let v_raw = (pt[1] - y0) / bh;
    let u = u_raw.clamp(0.0, 1.0) * (cols - 1) as f32;
    let v = v_raw.clamp(0.0, 1.0) * (rows - 1) as f32;

    let cx = (u as usize).min(cols - 2);
    let cy = (v as usize).min(rows - 2);
    let fx = u - cx as f32;
    let fy = v - cy as f32;

    let p00 = deformed_pts[cy * cols + cx];
    let p10 = deformed_pts[cy * cols + cx + 1];
    let p01 = deformed_pts[(cy + 1) * cols + cx];
    let p11 = deformed_pts[(cy + 1) * cols + cx + 1];

    let r00 = grid.rest_points[cy * cols + cx];
    let r10 = grid.rest_points[cy * cols + cx + 1];
    let r01 = grid.rest_points[(cy + 1) * cols + cx];
    let r11 = grid.rest_points[(cy + 1) * cols + cx + 1];

    // Interpolate displacement rather than absolute position so points slightly outside bounds
    // extrapolate smoothly without snapping to the grid boundary.
    let d00 = [p00[0] - r00[0], p00[1] - r00[1]];
    let d10 = [p10[0] - r10[0], p10[1] - r10[1]];
    let d01 = [p01[0] - r01[0], p01[1] - r01[1]];
    let d11 = [p11[0] - r11[0], p11[1] - r11[1]];

    let top_x = d00[0] + (d10[0] - d00[0]) * fx;
    let top_y = d00[1] + (d10[1] - d00[1]) * fx;
    let bot_x = d01[0] + (d11[0] - d01[0]) * fx;
    let bot_y = d01[1] + (d11[1] - d01[1]) * fx;

    [
        pt[0] + top_x + (bot_x - top_x) * fy,
        pt[1] + top_y + (bot_y - top_y) * fy,
    ]
}

fn normalize_param(p: &IrRigParam, val: [f32; 2]) -> [f32; 2] {
    let vx = if val[0].is_finite() { val[0] } else { p.default[0] };
    let vy = if val[1].is_finite() { val[1] } else { p.default[1] };
    let nx = if (p.max[0] - p.min[0]).abs() > 1e-6 {
        ((vx - p.min[0]) / (p.max[0] - p.min[0])).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ny = if p.is_2d && (p.max[1] - p.min[1]).abs() > 1e-6 {
        ((vy - p.min[1]) / (p.max[1] - p.min[1])).clamp(0.0, 1.0)
    } else {
        0.0
    };
    [nx, ny]
}

fn locate_axis(axis: &[f32], u: f32, interp: IrInterpMode) -> (usize, usize, f32) {
    let n = axis.len();
    if n <= 1 || u <= axis[0] {
        return (0, 0, 0.0);
    }
    if u >= axis[n - 1] {
        return (n - 1, n - 1, 0.0);
    }
    let mut lo = 0usize;
    let mut hi = n - 1;
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if axis[mid] <= u {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let span = (axis[hi] - axis[lo]).max(1e-6);
    let raw_t = ((u - axis[lo]) / span).clamp(0.0, 1.0);
    let t = match interp {
        IrInterpMode::Linear => raw_t,
        IrInterpMode::Cubic => raw_t * raw_t * (3.0 - 2.0 * raw_t),
        IrInterpMode::Nearest => {
            if raw_t < 0.5 {
                0.0
            } else {
                1.0
            }
        },
    };
    (lo, hi, t)
}

/// Samples a scalar [`IrRigBinding`] at normalized parameter coordinate `norm` in `0.0..=1.0`.
pub fn sample_binding_scalar(param: &IrRigParam, binding: &IrRigBinding, norm: [f32; 2]) -> Option<f32> {
    let IrBindingValues::Scalar(vals) = &binding.values else {
        return None;
    };
    let nx = param.axis_x.len();
    let ny = param.axis_y.len();
    if nx == 0 || ny == 0 || vals.len() != nx * ny {
        return None;
    }
    let (x0, x1, tx) = locate_axis(&param.axis_x, norm[0], binding.interpolate);
    let (y0, y1, ty) = locate_axis(&param.axis_y, norm[1], binding.interpolate);

    let v00 = vals[y0 * nx + x0];
    let v10 = vals[y0 * nx + x1];
    let v01 = vals[y1 * nx + x0];
    let v11 = vals[y1 * nx + x1];

    let top = v00 + (v10 - v00) * tx;
    let bot = v01 + (v11 - v01) * tx;
    Some(top + (bot - top) * ty)
}

/// Samples a 2D deformation [`IrRigBinding`] at normalized coordinate `norm` and accumulates into `dst`.
pub fn sample_binding_deform(
    param: &IrRigParam,
    binding: &IrRigBinding,
    norm: [f32; 2],
    dst: &mut [[f32; 2]],
) {
    let IrBindingValues::Deform(cells) = &binding.values else {
        return;
    };
    let nx = param.axis_x.len();
    let ny = param.axis_y.len();
    if nx == 0 || ny == 0 || cells.len() != nx * ny {
        return;
    }
    let (x0, x1, tx) = locate_axis(&param.axis_x, norm[0], binding.interpolate);
    let (y0, y1, ty) = locate_axis(&param.axis_y, norm[1], binding.interpolate);

    // Fast specialized 0D / 1D / 2D paths avoid reading zero-weight cells from PSRAM.
    if tx == 0.0 && ty == 0.0 {
        let c00 = &cells[y0 * nx + x0];
        if binding.additive {
            for (dst_pt, &p) in dst.iter_mut().zip(c00.iter()) {
                dst_pt[0] += p[0];
                dst_pt[1] += p[1];
            }
        } else {
            let n = dst.len().min(c00.len());
            dst[..n].copy_from_slice(&c00[..n]);
            dst[n..].fill([0.0, 0.0]);
        }
        return;
    }

    if ty == 0.0 {
        let c00 = &cells[y0 * nx + x0];
        let c10 = &cells[y0 * nx + x1];
        let count = dst.len().min(c00.len().max(c10.len()));
        let w0 = 1.0 - tx;
        if binding.additive {
            for (i, dst_pt) in dst.iter_mut().enumerate().take(count) {
                let p0 = c00.get(i).copied().unwrap_or([0.0, 0.0]);
                let p1 = c10.get(i).copied().unwrap_or([0.0, 0.0]);
                dst_pt[0] += p0[0] * w0 + p1[0] * tx;
                dst_pt[1] += p0[1] * w0 + p1[1] * tx;
            }
        } else {
            for (i, dst_pt) in dst.iter_mut().enumerate().take(count) {
                let p0 = c00.get(i).copied().unwrap_or([0.0, 0.0]);
                let p1 = c10.get(i).copied().unwrap_or([0.0, 0.0]);
                dst_pt[0] = p0[0] * w0 + p1[0] * tx;
                dst_pt[1] = p0[1] * w0 + p1[1] * tx;
            }
            dst[count..].fill([0.0, 0.0]);
        }
        return;
    }

    if tx == 0.0 {
        let c00 = &cells[y0 * nx + x0];
        let c01 = &cells[y1 * nx + x0];
        let count = dst.len().min(c00.len().max(c01.len()));
        let w0 = 1.0 - ty;
        if binding.additive {
            for (i, dst_pt) in dst.iter_mut().enumerate().take(count) {
                let p0 = c00.get(i).copied().unwrap_or([0.0, 0.0]);
                let p1 = c01.get(i).copied().unwrap_or([0.0, 0.0]);
                dst_pt[0] += p0[0] * w0 + p1[0] * ty;
                dst_pt[1] += p0[1] * w0 + p1[1] * ty;
            }
        } else {
            for (i, dst_pt) in dst.iter_mut().enumerate().take(count) {
                let p0 = c00.get(i).copied().unwrap_or([0.0, 0.0]);
                let p1 = c01.get(i).copied().unwrap_or([0.0, 0.0]);
                dst_pt[0] = p0[0] * w0 + p1[0] * ty;
                dst_pt[1] = p0[1] * w0 + p1[1] * ty;
            }
            dst[count..].fill([0.0, 0.0]);
        }
        return;
    }

    let c00 = &cells[y0 * nx + x0];
    let c10 = &cells[y0 * nx + x1];
    let c01 = &cells[y1 * nx + x0];
    let c11 = &cells[y1 * nx + x1];

    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;

    let max_cell = c00.len().max(c10.len()).max(c01.len()).max(c11.len());
    let count = dst.len().min(max_cell);
    for (i, dst_pt) in dst.iter_mut().enumerate().take(count) {
        let p00 = c00.get(i).copied().unwrap_or([0.0, 0.0]);
        let p10 = c10.get(i).copied().unwrap_or([0.0, 0.0]);
        let p01 = c01.get(i).copied().unwrap_or([0.0, 0.0]);
        let p11 = c11.get(i).copied().unwrap_or([0.0, 0.0]);
        let dx = p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11;
        let dy = p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11;
        if binding.additive {
            dst_pt[0] += dx;
            dst_pt[1] += dy;
        } else {
            dst_pt[0] = dx;
            dst_pt[1] = dy;
        }
    }
    if !binding.additive {
        dst[count..].fill([0.0, 0.0]);
    }
}
