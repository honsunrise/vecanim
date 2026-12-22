//! Ahead-of-time Lottie (Bodymovin) JSON compiler targeting `VA01` (`vecanim-ir`).
//!
//! Compiles Lottie compositions (layers, parent transform hierarchies, precomps, track mattes,
//! shapes, path morphing, fills, strokes, linear/radial gradients, and trim paths) directly
//! into compact `VA01` binary scenes playable on bare-metal `#![no_std]` MCUs, desktop, and WASM.

use crate::math::DetFloat;
use std::collections::{HashMap, HashSet};
use std::f32::consts::PI;

use serde_json::Value;
use vecanim_ir::{
    AnimationSpec, AssetFlags, CompiledAsset, IDENTITY_TRANSFORM, IrAnimHeader, IrChannel,
    IrClipItem, IrClipPath, IrColor, IrDirection, IrGeom, IrGradient, IrGradientKind,
    IrGradientStop, IrGroup, IrKeyframe, IrLineCap, IrLineJoin, IrMask, IrNode, IrPaint, IrPathCmd,
    IrPayload, IrScene, IrSegEasing, IrShape, IrSpreadMethod, IrTrack, IrTrackTiming, IrTrackValue,
    IrTransformOp, MAX_CMDS, MAX_KEYFRAMES, MAX_NODES, MAX_STOPS, MAX_TREE_DEPTH,
    PlaybackMode, RestAnchor, lerp_color, mul_affine,
};

use crate::svg_lower::CompileError;

/// Options controlling Lottie JSON compilation into `VA01`.
#[derive(Clone, Copy, Debug)]
pub struct LottieOptions {
    /// Whether playback repeats infinitely (default `true`, matching standard Lottie players).
    pub loops: bool,
    /// Representative static pose timestamp in seconds (defaults to midpoint or `0.0`).
    pub static_pose_secs: Option<f32>,
}

impl Default for LottieOptions {
    fn default() -> Self {
        Self {
            loops: true,
            static_pose_secs: None,
        }
    }
}

/// Compiles a Lottie (Bodymovin) JSON document into a [`CompiledAsset`] (`VA01`).
pub fn compile_lottie(json: &str, opts: LottieOptions) -> Result<CompiledAsset, CompileError> {
    let raw_root: Value =
        serde_json::from_str(json).map_err(|e| CompileError::InvalidLottie(e.to_string()))?;
    let root_cow = crate::lottie_expr::preprocess_lottie_expressions(&raw_root)?;
    let root = root_cow.as_ref();
    let obj = root
        .as_object()
        .ok_or_else(|| CompileError::InvalidLottie("root JSON value must be an object".into()))?;

    let w = f32_field(obj.get("w")).unwrap_or(512.0).max(1.0);
    let h = f32_field(obj.get("h")).unwrap_or(512.0).max(1.0);
    let fr = f32_field(obj.get("fr")).unwrap_or(60.0);
    let fr = if fr.is_finite() && fr > 0.0 { fr } else { 60.0 };
    let ip = f32_field(obj.get("ip")).unwrap_or(0.0);
    let op = f32_field(obj.get("op")).unwrap_or(ip);
    let duration = ((op - ip) / fr).max(0.0);

    // Index precomp assets by `id`.
    let mut precomps: HashMap<String, Vec<Value>> = HashMap::new();
    if let Some(assets) = obj.get("assets").and_then(Value::as_array) {
        for asset in assets {
            if let (Some(id), Some(layers)) = (
                asset.get("id").and_then(Value::as_str),
                asset.get("layers").and_then(Value::as_array),
            ) {
                precomps.insert(id.to_owned(), layers.clone());
            }
        }
    }

    let layers = obj
        .get("layers")
        .and_then(Value::as_array)
        .ok_or_else(|| CompileError::InvalidLottie("missing `layers` array".into()))?;

    let mut ctx = LowerCtx {
        fr,
        comp_ip: ip,
        comp_op: op,
        duration,
        loops: opts.loops,
        precomps,
        gradients: Vec::new(),
        clip_paths: Vec::new(),
        masks: Vec::new(),
        tracks: Vec::new(),
        has_stroke: false,
        payload_too_large: false,
        next_prov_id: 1,
    };

    let tree_nodes = ctx.lower_layer_list(layers, 0.0, 1.0, 0);
    if ctx.payload_too_large {
        return Err(CompileError::PayloadTooLarge);
    }

    // Flatten tree into `IrScene`'s breadth-first contiguous-child arena.
    let mut flat_nodes: Vec<IrNode> = Vec::new();
    let mut id_remap: HashMap<u32, u32> = HashMap::new();
    let root_children = flatten_tree(tree_nodes, &mut flat_nodes, &mut id_remap)?;

    let mut ir_masks = Vec::with_capacity(ctx.masks.len());
    for m in ctx.masks {
        let children = flatten_tree(m.children, &mut flat_nodes, &mut id_remap)?;
        ir_masks.push(IrMask {
            alpha_mask: m.alpha_mask,
            inverted: m.inverted,
            mask_units_user_space: true,
            content_units_user_space: true,
            bounds: None,
            children,
        });
    }

    // Remap provisional node IDs in tracks to final flattened arena indices.
    let mut tracks = Vec::with_capacity(ctx.tracks.len());
    for mut tr in ctx.tracks {
        if let Some(&real_id) = id_remap.get(&tr.target_node) {
            tr.target_node = real_id;
            tracks.push(tr);
        }
    }

    let is_animated = duration > 1e-4 && !tracks.is_empty();
    let static_pose_time_ms = match opts.static_pose_secs {
        Some(s) => Some(vecanim_ir::secs_to_ms_round(f64::from(s))),
        None => is_animated.then_some(0),
    };

    // Fold redundant zero-length static dash entries on shapes without dasharray tracks.
    crate::svg_lower::canonicalize_static_dashes(&mut flat_nodes, &tracks);

    let mut flags = AssetFlags::default();
    if ctx.has_stroke {
        flags.insert(AssetFlags::HAS_STROKE_WIDTH);
    }
    if !ir_masks.is_empty() {
        flags.insert(AssetFlags::NEEDS_RASTER);
    }
    if is_animated {
        flags.insert(AssetFlags::ANIMATED);
        if opts.loops {
            flags.insert(AssetFlags::LOOPS);
        }
    }

    let anim = if is_animated {
        let dur_ms = duration * 1000.0;
        let frame_count = ((op - ip).round().max(2.0) as usize).min(240);
        let mode = if opts.loops {
            PlaybackMode::Loop {
                duration_ms: dur_ms,
            }
        } else {
            PlaybackMode::OneShot {
                duration_ms: dur_ms,
                reset_on_end: false,
            }
        };
        Some(IrAnimHeader {
            spec: AnimationSpec::new(mode, frame_count),
            rest_anchor: RestAnchor::Start,
            bleed_fraction: 0.0,
            loop_steady_offset_ms: 0,
        })
    } else {
        None
    };

    let scene = IrScene {
        gradients: ctx.gradients,
        clip_paths: ctx.clip_paths,
        nodes: flat_nodes,
        masks: ir_masks,
        root_children,
        static_pose_time_ms,
        static_overrides: Vec::new(),
        tracks,
    };
    if !scene.validate_limits() {
        return Err(CompileError::PayloadTooLarge);
    }

    Ok(CompiledAsset {
        flags,
        view_box: [0.0, 0.0, w, h],
        width: Some(w),
        height: Some(h),
        anim,
        payload: IrPayload::Vector(scene),
    })
}

/// Convenience helper compiling Lottie JSON directly to encoded `VA01` bytes.
pub fn compile_lottie_to_bytes(json: &str, opts: LottieOptions) -> Result<Vec<u8>, CompileError> {
    let asset = compile_lottie(json, opts)?;
    Ok(asset.encode())
}

// ============================================================================
// Internal tree representation before flattening
// ============================================================================

#[derive(Clone)]
struct TreeNode {
    prov_id: u32,
    kind: TreeKind,
}

#[derive(Clone)]
enum TreeKind {
    Group {
        transform: [f32; 6],
        opacity: f32,
        visible: bool,
        clip_id: Option<u16>,
        mask_id: Option<u16>,
        children: Vec<TreeNode>,
    },
    Shape(IrShape),
}

struct PendingMask {
    alpha_mask: bool,
    inverted: bool,
    children: Vec<TreeNode>,
}

fn flatten_tree(
    nodes: Vec<TreeNode>,
    out: &mut Vec<IrNode>,
    remap: &mut HashMap<u32, u32>,
) -> Result<std::ops::Range<u32>, CompileError> {
    let start = out.len() as u32;
    let mut pending_groups: Vec<(usize, Vec<TreeNode>)> = Vec::new();
    for node in nodes {
        if out.len() >= MAX_NODES {
            return Err(CompileError::PayloadTooLarge);
        }
        let idx = out.len() as u32;
        remap.insert(node.prov_id, idx);
        match node.kind {
            TreeKind::Group {
                transform,
                opacity,
                visible,
                clip_id,
                mask_id,
                children,
            } => {
                out.push(IrNode::Group(IrGroup {
                    transform,
                    opacity,
                    visible,
                    clip_id,
                    mask_id,
                    children: 0..0,
                }));
                pending_groups.push((idx as usize, children));
            }
            TreeKind::Shape(s) => out.push(IrNode::Shape(s)),
        }
    }
    let end = out.len() as u32;
    for (g_idx, children) in pending_groups {
        let range = flatten_tree(children, out, remap)?;
        if let IrNode::Group(g) = &mut out[g_idx] {
            g.children = range;
        }
    }
    Ok(start..end)
}

struct LowerCtx {
    fr: f32,
    comp_ip: f32,
    comp_op: f32,
    duration: f32,
    loops: bool,
    precomps: HashMap<String, Vec<Value>>,
    gradients: Vec<IrGradient>,
    clip_paths: Vec<IrClipPath>,
    masks: Vec<PendingMask>,
    tracks: Vec<IrTrack>,
    has_stroke: bool,
    payload_too_large: bool,
    next_prov_id: u32,
}

impl LowerCtx {
    fn alloc_prov_id(&mut self) -> u32 {
        let id = self.next_prov_id;
        self.next_prov_id = self.next_prov_id.wrapping_add(1);
        id
    }

    fn frame_to_u_f64(&self, frame: f32, time_offset: f32, time_stretch: f32) -> f64 {
        let stretch = if time_stretch.abs() > 1e-5 {
            f64::from(time_stretch)
        } else {
            1.0
        };
        let comp_span = (f64::from(self.comp_op) - f64::from(self.comp_ip)).max(1e-6);
        ((f64::from(frame) * stretch + f64::from(time_offset)) - f64::from(self.comp_ip))
            / comp_span
    }

    fn lower_layer_list(
        &mut self,
        layers: &[Value],
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Vec<TreeNode> {
        if depth > MAX_TREE_DEPTH / 2 {
            return Vec::new();
        }
        // Map `ind -> &Value` for parent transform chains.
        let mut by_ind: HashMap<i64, &Value> = HashMap::new();
        for layer in layers {
            if let Some(ind) = layer.get("ind").and_then(Value::as_i64) {
                by_ind.insert(ind, layer);
            }
        }

        // Identify matte source layers (which should NOT be rendered directly on stage).
        let mut matte_consumed = vec![false; layers.len()];
        let mut matte_for_layer: Vec<Option<(usize, i64)>> = vec![None; layers.len()];
        for (i, layer) in layers.iter().enumerate() {
            if layer.get("hd").and_then(Value::as_bool) == Some(true)
                && layer.get("td").and_then(Value::as_i64) != Some(1)
            {
                continue;
            }
            if let Some(tt) = layer.get("tt").and_then(Value::as_i64)
                && (1..=4).contains(&tt)
            {
                // Lottie 5.9+ `tp` matte target layer `ind`, or legacy previous layer `i - 1`.
                // When `tp` is explicitly specified, never fall back to `i - 1` if missing, and
                // keep the matte source layer visible on stage unless it declares `hd: true` or `td: 1`.
                let explicit_tp = layer.get("tp").and_then(Value::as_i64);
                let src_idx = if let Some(tp) = explicit_tp {
                    layers
                        .iter()
                        .position(|l| l.get("ind").and_then(Value::as_i64) == Some(tp))
                } else if i > 0 {
                    Some(i - 1)
                } else {
                    None
                };
                if let Some(si) = src_idx
                    && si != i
                {
                    if explicit_tp.is_none() {
                        matte_consumed[si] = true;
                    }
                    matte_for_layer[i] = Some((si, tt));
                }
            }
        }

        // Lottie renders bottom-to-top (`layers.len() - 1` down to `0`).
        let mut out = Vec::new();
        let mut visiting = vec![false; layers.len()];
        for i in (0..layers.len()).rev() {
            if matte_consumed[i] {
                continue;
            }
            let layer = &layers[i];
            if layer.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if layer.get("td").and_then(Value::as_i64) == Some(1) {
                continue;
            }

            let (mask_id, hidden_by_empty_matte) =
                if let Some((matte_idx, tt)) = matte_for_layer[i] {
                    self.lower_matte_mask(
                        matte_idx,
                        tt,
                        layers,
                        &by_ind,
                        &matte_for_layer,
                        &mut visiting,
                        time_offset,
                        time_stretch,
                        depth + 1,
                    )
                } else {
                    (None, false)
                };
            if hidden_by_empty_matte {
                continue;
            }

            if let Some(node) = self.lower_single_layer(
                layer,
                &by_ind,
                mask_id,
                time_offset,
                time_stretch,
                depth + 1,
            ) {
                out.push(node);
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_matte_mask(
        &mut self,
        matte_idx: usize,
        tt: i64,
        layers: &[Value],
        by_ind: &HashMap<i64, &Value>,
        matte_for_layer: &[Option<(usize, i64)>],
        visiting: &mut [bool],
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> (Option<u16>, bool) {
        let inverted = tt == 2 || tt == 4;
        if depth > MAX_TREE_DEPTH / 2 || visiting[matte_idx] {
            return (None, false);
        }
        visiting[matte_idx] = true;
        let (inner_mask_id, inner_hidden) =
            if let Some((outer_idx, outer_tt)) = matte_for_layer[matte_idx] {
                self.lower_matte_mask(
                    outer_idx,
                    outer_tt,
                    layers,
                    by_ind,
                    matte_for_layer,
                    visiting,
                    time_offset,
                    time_stretch,
                    depth + 1,
                )
            } else {
                (None, false)
            };
        let result = if inner_hidden {
            (None, !inverted)
        } else if let Some(matte_node) = self.lower_single_layer(
            &layers[matte_idx],
            by_ind,
            inner_mask_id,
            time_offset,
            time_stretch,
            depth + 1,
        ) {
            let mid = self.masks.len() as u16;
            self.masks.push(PendingMask {
                alpha_mask: tt == 1 || tt == 2,
                inverted,
                children: vec![matte_node],
            });
            (Some(mid), false)
        } else {
            // Normal Alpha/Luma matte with an empty source hides the target; inverted passes 100%.
            (None, !inverted)
        };
        visiting[matte_idx] = false;
        result
    }

    fn lower_single_layer(
        &mut self,
        layer: &Value,
        by_ind: &HashMap<i64, &Value>,
        mask_id: Option<u16>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Option<TreeNode> {
        let ty = layer.get("ty").and_then(Value::as_i64)?;
        let mut precomp_clip_id: Option<u16> = None;
        let children = match ty {
            // Shape layer
            4 => {
                let shapes = layer.get("shapes").and_then(Value::as_array)?;
                self.lower_shape_items(shapes, time_offset, time_stretch, depth + 1)
            }
            // Solid color layer
            1 => {
                let sw = f32_field(layer.get("sw")).unwrap_or(0.0);
                let sh = f32_field(layer.get("sh")).unwrap_or(0.0);
                let color = layer
                    .get("sc")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgba)
                    .unwrap_or(IrColor::Rgba(0x0000_00ff));
                if sw <= 0.0 || sh <= 0.0 {
                    Vec::new()
                } else {
                    vec![TreeNode {
                        prov_id: self.alloc_prov_id(),
                        kind: TreeKind::Shape(IrShape {
                            geom: IrGeom::Rect {
                                x: 0.0,
                                y: 0.0,
                                w: sw,
                                h: sh,
                                rx: 0.0,
                                ry: 0.0,
                            },
                            fill: IrPaint::Solid(color),
                            fill_opacity: 1.0,
                            fill_rule_evenodd: false,
                            stroke: IrPaint::None,
                            stroke_opacity: 1.0,
                            stroke_width: 0.0,
                            stroke_linecap: IrLineCap::Butt,
                            stroke_linejoin: IrLineJoin::Miter,
                            stroke_miterlimit: 4.0,
                            stroke_dasharray: Vec::new(),
                            stroke_dashoffset: 0.0,
                            paint_order_stroke_first: false,
                            transform: IDENTITY_TRANSFORM,
                            opacity: 1.0,
                            visible: true,
                            clip_id: None,
                            mask_id: None,
                        }),
                    }]
                }
            }
            // Precomp layer
            0 => {
                let ref_id = layer.get("refId").and_then(Value::as_str)?;
                let sub_layers = self.precomps.get(ref_id)?.clone();
                if let (Some(pw), Some(ph)) = (
                    f32_field(layer.get("w")).filter(|v| v.is_finite() && *v > 0.0),
                    f32_field(layer.get("h")).filter(|v| v.is_finite() && *v > 0.0),
                ) {
                    if self.clip_paths.len() < MAX_NODES {
                        let cid = self.clip_paths.len() as u16;
                        self.clip_paths.push(IrClipPath {
                            user_space_on_use: true,
                            transform: IDENTITY_TRANSFORM,
                            items: vec![IrClipItem {
                                geom: IrGeom::Rect {
                                    x: 0.0,
                                    y: 0.0,
                                    w: pw,
                                    h: ph,
                                    rx: 0.0,
                                    ry: 0.0,
                                },
                                even_odd: false,
                                transform: IDENTITY_TRANSFORM,
                            }],
                        });
                        precomp_clip_id = Some(cid);
                    } else {
                        self.payload_too_large = true;
                    }
                }
                let st = f32_field(layer.get("st")).unwrap_or(0.0);
                let sr = f32_field(layer.get("sr")).unwrap_or(1.0);
                if let Some(tm_val) = layer.get("tm") {
                    let tm = parse_scalar_prop(Some(tm_val), 0.0);
                    let outer_stretch = if time_stretch.abs() > 1e-5 {
                        time_stretch
                    } else {
                        1.0
                    };
                    let w0 = (self.comp_ip - time_offset) / outer_stretch;
                    let w1 = (self.comp_op - time_offset) / outer_stretch;
                    let (win_lo, win_hi) = if w0 <= w1 { (w0, w1) } else { (w1, w0) };
                    if !tm.is_animated() {
                        let frozen_lf = tm.initial() * self.fr;
                        let frozen = freeze_layers_at_frame(
                            &sub_layers,
                            frozen_lf,
                            self.comp_ip,
                            self.comp_op,
                            &self.precomps,
                            self.fr,
                            0,
                        );
                        self.lower_layer_list(&frozen, 0.0, 1.0, depth + 1)
                    } else if tm.keyframes.len() == 2
                        && matches!(tm.keyframes[0].easing, IrSegEasing::Linear)
                        && (tm.keyframes[1].frame - tm.keyframes[0].frame).abs() > 1e-5
                        && tm.keyframes[0].frame <= win_lo + 1e-4
                        && tm.keyframes[1].frame >= win_hi - 1e-4
                    {
                        let f0 = tm.keyframes[0].frame;
                        let f1 = tm.keyframes[1].frame;
                        let v0 = tm.keyframes[0].value * self.fr;
                        let v1 = tm.keyframes[1].value * self.fr;
                        let rate = (v1 - v0) / (f1 - f0);
                        if rate.abs() <= 1e-5 {
                            let frozen = freeze_layers_at_frame(
                                &sub_layers,
                                v0,
                                self.comp_ip,
                                self.comp_op,
                                &self.precomps,
                                self.fr,
                                0,
                            );
                            self.lower_layer_list(&frozen, 0.0, 1.0, depth + 1)
                        } else {
                            let sub_stretch = time_stretch / rate;
                            let sub_offset = time_offset + (f0 - v0 / rate) * time_stretch;
                            self.lower_layer_list(&sub_layers, sub_offset, sub_stretch, depth + 1)
                        }
                    } else {
                        let remapped = remap_layers_with_tm(
                            &sub_layers,
                            &tm,
                            &self.precomps,
                            self.fr,
                            self.comp_ip,
                            self.comp_op,
                            time_offset,
                            time_stretch,
                        );
                        self.lower_layer_list(&remapped, 0.0, 1.0, depth + 1)
                    }
                } else {
                    self.lower_layer_list(
                        &sub_layers,
                        time_offset + st * time_stretch,
                        time_stretch * sr,
                        depth + 1,
                    )
                }
            }
            // Null layer (`ty == 3`) or unsupported layer types (images/text)
            _ => return None,
        };

        if children.is_empty() {
            return None;
        }

        // Layer's own transform, opacity, and in/out visibility.
        let prov_id = self.alloc_prov_id();
        let auto_orient = layer.get("ao").and_then(Value::as_i64) == Some(1);
        let (transform, opacity) = self.lower_transform_inner(
            prov_id,
            layer.get("ks"),
            time_offset,
            time_stretch,
            true,
            auto_orient,
        );

        let layer_ip = f32_field(layer.get("ip")).unwrap_or(self.comp_ip);
        let layer_op = f32_field(layer.get("op")).unwrap_or(self.comp_op);
        let reversed = time_stretch < 0.0;
        let stretch_f64 = if time_stretch.abs() > 1e-5 {
            f64::from(time_stretch)
        } else {
            1.0
        };
        let mut visible = true;
        if layer_op < layer_ip {
            visible = false;
        } else if self.duration <= 1e-4 {
            let lf0 = (f64::from(self.comp_ip) - f64::from(time_offset)) / stretch_f64;
            if (layer_op - layer_ip).abs() <= 1e-6 {
                if (lf0 - f64::from(layer_ip)).abs() > 1e-9 {
                    visible = false;
                }
            } else if lf0 < f64::from(layer_ip) - 1e-9 || lf0 >= f64::from(layer_op) - 1e-12 {
                visible = false;
            }
        } else {
            let fr_64 = f64::from(self.fr);
            let comp_dur_64 =
                (f64::from(self.comp_op) - f64::from(self.comp_ip)).max(0.0) / fr_64;
            let t_a = ((f64::from(layer_ip) * stretch_f64 + f64::from(time_offset))
                - f64::from(self.comp_ip))
                / fr_64;
            let t_b = ((f64::from(layer_op) * stretch_f64 + f64::from(time_offset))
                - f64::from(self.comp_ip))
                / fr_64;
            let (t_in, t_out) = if reversed { (t_b, t_a) } else { (t_a, t_b) };
            let hidden_at_start = if reversed {
                t_in >= -1e-12
            } else {
                t_in > 1e-12
            };
            let hidden_at_end = t_out < comp_dur_64 - 1e-12;
            let empty_in_comp = if reversed {
                t_out <= t_in || t_out < -1e-12 || t_in >= comp_dur_64 - 1e-12
            } else {
                t_out <= t_in || t_out <= 1e-12 || t_in >= comp_dur_64 - 1e-12
            };
            if empty_in_comp {
                visible = false;
            } else if hidden_at_start || hidden_at_end {
                // Local-time Visibility track(s) in integer milliseconds, rounded consistently
                // with `secs_to_ms_round` query timestamps so frame boundaries align cleanly:
                // - Forward layers: `[round(t_in), round(t_out))`.
                // - Reversed layers: `(round(t_in), round(t_out)]`.
                let comp_dur_ms = self.comp_dur_ms();
                if reversed && self.loops && !hidden_at_start && hidden_at_end {
                    let win_end_ms = vecanim_ir::secs_to_ms_round(t_out.clamp(0.0, comp_dur_64))
                        .min(comp_dur_ms);
                    if win_end_ms > 0 {
                        visible = true;
                        if comp_dur_ms > win_end_ms {
                            self.tracks.push(IrTrack {
                                target_node: prov_id,
                                channel: IrChannel::Visibility,
                                timing: IrTrackTiming {
                                    begin_ms: win_end_ms.min(i32::MAX as u32) as i32,
                                    dur_ms: comp_dur_ms - win_end_ms,
                                    cycle_period_ms: Some(comp_dur_ms),
                                    active_dur_ms: Some(comp_dur_ms - win_end_ms),
                                    fill_forwards: false,
                                    fill_backwards: false,
                                    open_start_closed_end: true,
                                    direction: IrDirection::Normal,
                                },
                                keyframes: vec![IrKeyframe {
                                    time_ms: 0,
                                    value: IrTrackValue::Scalar(0.0),
                                    easing: IrSegEasing::Discrete,
                                }],
                            });
                        }
                        self.tracks.push(IrTrack {
                            target_node: prov_id,
                            channel: IrChannel::Visibility,
                            timing: IrTrackTiming {
                                begin_ms: 0,
                                dur_ms: win_end_ms,
                                cycle_period_ms: Some(comp_dur_ms),
                                active_dur_ms: Some(win_end_ms),
                                fill_forwards: false,
                                fill_backwards: false,
                                open_start_closed_end: false,
                                direction: IrDirection::Normal,
                            },
                            keyframes: vec![IrKeyframe {
                                time_ms: 0,
                                value: IrTrackValue::Scalar(1.0),
                                easing: IrSegEasing::Discrete,
                            }],
                        });
                    } else {
                        // Visible only at cycle start `t_ms == k * comp_dur_ms`.
                        visible = false;
                        self.tracks.push(IrTrack {
                            target_node: prov_id,
                            channel: IrChannel::Visibility,
                            timing: self.comp_timing(),
                            keyframes: vec![
                                IrKeyframe {
                                    time_ms: 0,
                                    value: IrTrackValue::Scalar(1.0),
                                    easing: IrSegEasing::Discrete,
                                },
                                IrKeyframe {
                                    time_ms: 1.min(comp_dur_ms),
                                    value: IrTrackValue::Scalar(0.0),
                                    easing: IrSegEasing::Discrete,
                                },
                            ],
                        });
                    }
                } else if reversed && self.loops && hidden_at_start && !hidden_at_end {
                    let win_start_ms =
                        vecanim_ir::secs_to_ms_round(t_in.max(0.0)).min(comp_dur_ms);
                    visible = false;
                    if comp_dur_ms > win_start_ms {
                        self.tracks.push(IrTrack {
                            target_node: prov_id,
                            channel: IrChannel::Visibility,
                            timing: IrTrackTiming {
                                begin_ms: win_start_ms.min(i32::MAX as u32) as i32,
                                dur_ms: comp_dur_ms - win_start_ms,
                                cycle_period_ms: Some(comp_dur_ms),
                                active_dur_ms: Some(comp_dur_ms - win_start_ms),
                                fill_forwards: false,
                                fill_backwards: false,
                                open_start_closed_end: true,
                                direction: IrDirection::Normal,
                            },
                            keyframes: vec![IrKeyframe {
                                time_ms: 0,
                                value: IrTrackValue::Scalar(1.0),
                                easing: IrSegEasing::Discrete,
                            }],
                        });
                        if win_start_ms > 0 {
                            self.tracks.push(IrTrack {
                                target_node: prov_id,
                                channel: IrChannel::Visibility,
                                timing: IrTrackTiming {
                                    begin_ms: 0,
                                    dur_ms: win_start_ms,
                                    cycle_period_ms: Some(comp_dur_ms),
                                    active_dur_ms: Some(win_start_ms),
                                    fill_forwards: false,
                                    fill_backwards: false,
                                    open_start_closed_end: false,
                                    direction: IrDirection::Normal,
                                },
                                keyframes: vec![IrKeyframe {
                                    time_ms: 0,
                                    value: IrTrackValue::Scalar(0.0),
                                    easing: IrSegEasing::Discrete,
                                }],
                            });
                        } else {
                            self.tracks.push(IrTrack {
                                target_node: prov_id,
                                channel: IrChannel::Visibility,
                                timing: self.comp_timing(),
                                keyframes: vec![
                                    IrKeyframe {
                                        time_ms: 0,
                                        value: IrTrackValue::Scalar(0.0),
                                        easing: IrSegEasing::Discrete,
                                    },
                                    IrKeyframe {
                                        time_ms: 1.min(comp_dur_ms),
                                        value: IrTrackValue::Scalar(1.0),
                                        easing: IrSegEasing::Discrete,
                                    },
                                ],
                            });
                        }
                    }
                } else {
                    visible = false;
                    if reversed {
                        // Reversed `(t_in, t_out]`: when `!hidden_at_start`, `t = 0ms` is visible
                        // too (`[0, round(t_out)]`), otherwise `(round(t_in), round(t_out)]`.
                        let win_end_ms = if hidden_at_end {
                            vecanim_ir::secs_to_ms_round(t_out.clamp(0.0, comp_dur_64))
                                .min(comp_dur_ms)
                        } else {
                            comp_dur_ms
                        };
                        if !hidden_at_start {
                            // Visible on `[0, win_end_ms]` (closed on both ends).
                            let active_len = win_end_ms.saturating_add(1);
                            self.tracks.push(IrTrack {
                                target_node: prov_id,
                                channel: IrChannel::Visibility,
                                timing: IrTrackTiming {
                                    begin_ms: 0,
                                    dur_ms: active_len,
                                    cycle_period_ms: if self.loops { Some(comp_dur_ms) } else { None },
                                    active_dur_ms: Some(active_len),
                                    fill_forwards: !hidden_at_end && !self.loops,
                                    fill_backwards: false,
                                    open_start_closed_end: false,
                                    direction: IrDirection::Normal,
                                },
                                keyframes: vec![IrKeyframe {
                                    time_ms: 0,
                                    value: IrTrackValue::Scalar(1.0),
                                    easing: IrSegEasing::Discrete,
                                }],
                            });
                        } else {
                            let win_start_ms =
                                vecanim_ir::secs_to_ms_round(t_in.max(0.0)).min(comp_dur_ms);
                            if win_end_ms > win_start_ms {
                                let len = win_end_ms - win_start_ms;
                                self.tracks.push(IrTrack {
                                    target_node: prov_id,
                                    channel: IrChannel::Visibility,
                                    timing: IrTrackTiming {
                                        begin_ms: win_start_ms.min(i32::MAX as u32) as i32,
                                        dur_ms: len,
                                        cycle_period_ms: if self.loops {
                                            Some(comp_dur_ms)
                                        } else {
                                            None
                                        },
                                        active_dur_ms: Some(len),
                                        fill_forwards: !hidden_at_end && !self.loops,
                                        fill_backwards: false,
                                        open_start_closed_end: true,
                                        direction: IrDirection::Normal,
                                    },
                                    keyframes: vec![IrKeyframe {
                                        time_ms: 0,
                                        value: IrTrackValue::Scalar(1.0),
                                        easing: IrSegEasing::Discrete,
                                    }],
                                });
                            }
                        }
                    } else {
                        let win_start_ms = if hidden_at_start {
                            vecanim_ir::secs_to_ms_round(t_in.max(0.0)).min(comp_dur_ms)
                        } else {
                            0
                        };
                        let mut win_end_ms = if hidden_at_end {
                            vecanim_ir::secs_to_ms_round(t_out.clamp(0.0, comp_dur_64))
                                .min(comp_dur_ms)
                        } else {
                            comp_dur_ms
                        };
                        if t_out > t_in && win_end_ms <= win_start_ms && win_start_ms < comp_dur_ms
                        {
                            win_end_ms = win_start_ms + 1;
                        }
                        if win_end_ms > win_start_ms {
                            let len = win_end_ms - win_start_ms;
                            self.tracks.push(IrTrack {
                                target_node: prov_id,
                                channel: IrChannel::Visibility,
                                timing: IrTrackTiming {
                                    begin_ms: win_start_ms.min(i32::MAX as u32) as i32,
                                    dur_ms: len,
                                    cycle_period_ms: if self.loops { Some(comp_dur_ms) } else { None },
                                    active_dur_ms: Some(len),
                                    fill_forwards: !hidden_at_end && !self.loops,
                                    fill_backwards: false,
                                    open_start_closed_end: false,
                                    direction: IrDirection::Normal,
                                },
                                keyframes: vec![IrKeyframe {
                                    time_ms: 0,
                                    value: IrTrackValue::Scalar(1.0),
                                    easing: IrSegEasing::Discrete,
                                }],
                            });
                        }
                    }
                }
            }
        }

        let mut layer_children = children;
        let layer_mask_ids = self.lower_layer_masks(layer, time_offset, time_stretch);
        let mut primary_layer_mask: Option<u16> = None;
        if let Some((&first_mid, rest_mids)) = layer_mask_ids.split_first() {
            primary_layer_mask = Some(first_mid);
            for &extra_mid in rest_mids {
                let wrap_id = self.alloc_prov_id();
                layer_children = vec![TreeNode {
                    prov_id: wrap_id,
                    kind: TreeKind::Group {
                        transform: IDENTITY_TRANSFORM,
                        opacity: 1.0,
                        visible: true,
                        clip_id: None,
                        mask_id: Some(extra_mid),
                        children: layer_children,
                    },
                }];
            }
        }

        let mut node = TreeNode {
            prov_id,
            kind: TreeKind::Group {
                transform,
                opacity,
                visible,
                clip_id: precomp_clip_id,
                mask_id: primary_layer_mask,
                children: layer_children,
            },
        };

        // Wrap in ancestor parent transform groups (inherits transform only, NOT opacity).
        let mut cur_parent = layer.get("parent").and_then(Value::as_i64);
        let mut chain_guard = 0u8;
        while let Some(p_ind) = cur_parent {
            chain_guard += 1;
            if chain_guard > 64 {
                break;
            }
            let Some(p_layer) = by_ind.get(&p_ind) else {
                break;
            };
            let wrap_id = self.alloc_prov_id();
            let p_auto_orient = p_layer.get("ao").and_then(Value::as_i64) == Some(1);
            let (p_ts, _) = self.lower_transform_inner(
                wrap_id,
                p_layer.get("ks"),
                time_offset,
                time_stretch,
                false,
                p_auto_orient,
            );
            node = TreeNode {
                prov_id: wrap_id,
                kind: TreeKind::Group {
                    transform: p_ts,
                    opacity: 1.0,
                    visible: true,
                    clip_id: None,
                    mask_id: None,
                    children: vec![node],
                },
            };
            cur_parent = p_layer.get("parent").and_then(Value::as_i64);
        }

        // Track mattes operate in composition space alongside the matted layer.
        if let Some(mid) = mask_id {
            node = TreeNode {
                prov_id: self.alloc_prov_id(),
                kind: TreeKind::Group {
                    transform: IDENTITY_TRANSFORM,
                    opacity: 1.0,
                    visible: true,
                    clip_id: None,
                    mask_id: Some(mid),
                    children: vec![node],
                },
            };
        }

        Some(node)
    }

    fn reversed_discrete_eps(&self) -> f32 {
        let comp_frames = (self.comp_op - self.comp_ip).abs().max(1.0);
        (0.25 / comp_frames).clamp(2.5e-6, 2e-5)
    }

    fn comp_dur_ms(&self) -> u32 {
        vecanim_ir::secs_to_ms_round(
            (self.comp_op as f64 - self.comp_ip as f64).max(0.0) / f64::from(self.fr),
        )
    }

    fn u_to_ms(&self, u: f64, after_discrete: bool) -> u32 {
        let dur_ms = self.comp_dur_ms();
        let raw = u.clamp(0.0, 1.0) * f64::from(dur_ms);
        if after_discrete {
            ((raw - 1e-9).ceil().max(0.0) as u32).min(dur_ms)
        } else {
            (raw.round().max(0.0) as u32).min(dur_ms)
        }
    }

    fn comp_timing(&self) -> IrTrackTiming {
        let dur_ms = self.comp_dur_ms();
        IrTrackTiming {
            begin_ms: 0,
            dur_ms,
            cycle_period_ms: None,
            active_dur_ms: if self.loops { None } else { Some(dur_ms) },
            fill_forwards: !self.loops,
            fill_backwards: true,
            open_start_closed_end: false,
            direction: IrDirection::Normal,
        }
    }

    /// Lowers a Lottie `ks` or `tr` transform object onto `node_id`.
    ///
    /// Returns `(static_transform, static_opacity)`. If any transform component is animated,
    /// returns `IDENTITY_TRANSFORM` and emits additive tracks in exact Lottie order
    /// `T(pos) * R(rot) * S(scale) * T(-anchor)`.
    fn lower_transform(
        &mut self,
        node_id: u32,
        ks: Option<&Value>,
        time_offset: f32,
        time_stretch: f32,
        include_opacity: bool,
    ) -> ([f32; 6], f32) {
        self.lower_transform_inner(node_id, ks, time_offset, time_stretch, include_opacity, false)
    }

    fn lower_transform_inner(
        &mut self,
        node_id: u32,
        ks: Option<&Value>,
        time_offset: f32,
        time_stretch: f32,
        include_opacity: bool,
        auto_orient: bool,
    ) -> ([f32; 6], f32) {
        let Some(ks) = ks.and_then(Value::as_object) else {
            return (IDENTITY_TRANSFORM, 1.0);
        };

        let opacity = if include_opacity {
            let op_prop = parse_scalar_prop(ks.get("o"), 100.0);
            if let Some(track) =
                self.build_scalar_track(node_id, IrChannel::Opacity, &op_prop, 0.01, time_offset, time_stretch)
            {
                self.tracks.push(track);
            }
            (op_prop.initial() * 0.01).clamp(0.0, 1.0)
        } else {
            1.0
        };

        let anchor = parse_vec2_prop(ks.get("a"), [0.0, 0.0]);
        let (pos, pos_sep) = parse_position_prop(ks.get("p"));
        let scale = parse_vec2_prop(ks.get("s"), [100.0, 100.0]);
        let mut rot = parse_scalar_prop(ks.get("r").or_else(|| ks.get("rz")), 0.0);
        if auto_orient
            && (pos.is_animated()
                || pos_sep
                    .as_ref()
                    .is_some_and(|(x, y)| x.is_animated() || y.is_animated()))
        {
            rot = combine_rot_with_auto_orient(&rot, &pos, pos_sep.as_ref(), self.comp_ip, self.comp_op);
        }
        let skew = parse_scalar_prop(ks.get("sk"), 0.0);
        let skew_axis = parse_scalar_prop(ks.get("sa"), 0.0);

        let any_anim = self.duration > 1e-4
            && (anchor.is_animated()
                || pos.is_animated()
                || pos_sep
                    .as_ref()
                    .is_some_and(|(x, y)| x.is_animated() || y.is_animated())
                || scale.is_animated()
                || rot.is_animated()
                || skew.is_animated()
                || skew_axis.is_animated());

        if !any_anim {
            let p0 = match &pos_sep {
                Some((px, py)) => [px.initial(), py.initial()],
                None => pos.initial(),
            };
            let a0 = anchor.initial();
            let s0 = scale.initial();
            let r0 = rot.initial();
            let m = compose_lottie_matrix(p0, r0, skew.initial(), skew_axis.initial(), s0, a0);
            return (m, opacity);
        }

        // Emit exact additive transform chain: T(pos) * R(rot) * Skew * S(scale) * T(-anchor).
        if let Some((px, py)) = pos_sep {
            if let Some(tr) = self.build_translate_axis_track(
                node_id,
                &px,
                true,
                time_offset,
                time_stretch,
            ) {
                self.tracks.push(tr);
            } else if px.initial().abs() > 1e-5 {
                self.push_const_transform(
                    node_id,
                    IrTransformOp::Translate,
                    IrTrackValue::Vec2([px.initial(), 0.0]),
                );
            }
            if let Some(tr) = self.build_translate_axis_track(
                node_id,
                &py,
                false,
                time_offset,
                time_stretch,
            ) {
                self.tracks.push(tr);
            } else if py.initial().abs() > 1e-5 {
                self.push_const_transform(
                    node_id,
                    IrTransformOp::Translate,
                    IrTrackValue::Vec2([0.0, py.initial()]),
                );
            }
        } else if !self.emit_vec2_transform_tracks(
            node_id,
            IrTransformOp::Translate,
            &pos,
            [1.0, 1.0],
            time_offset,
            time_stretch,
        ) {
            let p0 = pos.initial();
            if p0[0].abs() > 1e-5 || p0[1].abs() > 1e-5 {
                self.push_const_transform(node_id, IrTransformOp::Translate, IrTrackValue::Vec2(p0));
            }
        }

        if let Some(tr) = self.build_scalar_track(
            node_id,
            IrChannel::Transform {
                op: IrTransformOp::Rotate,
                origin: [0.0, 0.0],
                additive: true,
            },
            &rot,
            1.0,
            time_offset,
            time_stretch,
        ) {
            self.tracks.push(tr);
        } else if rot.initial().abs() > 1e-5 {
            self.push_const_transform(
                node_id,
                IrTransformOp::Rotate,
                IrTrackValue::Scalar(rot.initial()),
            );
        }

        if skew.is_animated() || skew_axis.is_animated() {
            let has_axis = skew_axis.is_animated() || skew_axis.initial().abs() > 1e-5;
            if has_axis {
                if let Some(tr) = self.build_scalar_track(
                    node_id,
                    IrChannel::Transform {
                        op: IrTransformOp::Rotate,
                        origin: [0.0, 0.0],
                        additive: true,
                    },
                    &skew_axis,
                    -1.0,
                    time_offset,
                    time_stretch,
                ) {
                    self.tracks.push(tr);
                } else {
                    self.push_const_transform(
                        node_id,
                        IrTransformOp::Rotate,
                        IrTrackValue::Scalar(-skew_axis.initial()),
                    );
                }
            }
            if let Some(tr) = self.build_scalar_track(
                node_id,
                IrChannel::Transform {
                    op: IrTransformOp::SkewX,
                    origin: [0.0, 0.0],
                    additive: true,
                },
                &skew,
                -1.0,
                time_offset,
                time_stretch,
            ) {
                self.tracks.push(tr);
            } else if skew.initial().abs() > 1e-5 {
                self.push_const_transform(
                    node_id,
                    IrTransformOp::SkewX,
                    IrTrackValue::Scalar(-skew.initial()),
                );
            }
            if has_axis {
                if let Some(tr) = self.build_scalar_track(
                    node_id,
                    IrChannel::Transform {
                        op: IrTransformOp::Rotate,
                        origin: [0.0, 0.0],
                        additive: true,
                    },
                    &skew_axis,
                    1.0,
                    time_offset,
                    time_stretch,
                ) {
                    self.tracks.push(tr);
                } else {
                    self.push_const_transform(
                        node_id,
                        IrTransformOp::Rotate,
                        IrTrackValue::Scalar(skew_axis.initial()),
                    );
                }
            }
        } else if skew.initial().abs() > 1e-5 {
            let sk_mat = lottie_skew_matrix(skew.initial(), skew_axis.initial());
            self.push_const_transform(node_id, IrTransformOp::Matrix, IrTrackValue::Mat6(sk_mat));
        }

        if !self.emit_vec2_transform_tracks(
            node_id,
            IrTransformOp::Scale,
            &scale,
            [0.01, 0.01],
            time_offset,
            time_stretch,
        ) {
            let s0 = scale.initial();
            if (s0[0] - 100.0).abs() > 1e-4 || (s0[1] - 100.0).abs() > 1e-4 {
                self.push_const_transform(
                    node_id,
                    IrTransformOp::Scale,
                    IrTrackValue::Vec2([s0[0] * 0.01, s0[1] * 0.01]),
                );
            }
        }

        if !self.emit_vec2_transform_tracks(
            node_id,
            IrTransformOp::Translate,
            &anchor,
            [-1.0, -1.0],
            time_offset,
            time_stretch,
        ) {
            let a0 = anchor.initial();
            if a0[0].abs() > 1e-5 || a0[1].abs() > 1e-5 {
                self.push_const_transform(
                    node_id,
                    IrTransformOp::Translate,
                    IrTrackValue::Vec2([-a0[0], -a0[1]]),
                );
            }
        }

        (IDENTITY_TRANSFORM, opacity)
    }

    fn push_const_transform(&mut self, node_id: u32, op: IrTransformOp, value: IrTrackValue) {
        self.tracks.push(IrTrack {
            target_node: node_id,
            channel: IrChannel::Transform {
                op,
                origin: [0.0, 0.0],
                additive: true,
            },
            timing: self.comp_timing(),
            keyframes: vec![IrKeyframe {
                time_ms: 0,
                value,
                easing: IrSegEasing::Linear,
            }],
        });
    }

    // ------------------------------------------------------------------------
    // Shape item list lowering (shapes + modifiers + fills/strokes)
    // ------------------------------------------------------------------------

    fn lower_shape_items(
        &mut self,
        items: &[Value],
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Vec<TreeNode> {
        self.lower_shape_items_inner(items, None, time_offset, time_stretch, depth)
    }

    fn lower_shape_items_inner(
        &mut self,
        items: &[Value],
        inherited_trim: Option<&TrimSpec>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Vec<TreeNode> {
        if depth > MAX_TREE_DEPTH {
            return Vec::new();
        }

        // Handle Lottie Repeater (`ty: "rp"`) modifiers: duplicate all preceding items in the
        // group with cumulative repeater transform and start/end opacity interpolation.
        if let Some(rp_idx) = items.iter().rposition(|it| {
            it.get("hd").and_then(Value::as_bool) != Some(true)
                && it.get("ty").and_then(Value::as_str) == Some("rp")
        }) {
            return self.lower_shape_items_with_repeater(
                items,
                rp_idx,
                inherited_trim,
                time_offset,
                time_stretch,
                depth,
            );
        }

        enum StageItem<'a> {
            Subgroup {
                sub_items: &'a [Value],
                tr_val: Option<&'a Value>,
                item_idx: usize,
            },
            Paint {
                spec: PaintSpec,
                geom_count: usize,
                subgroup_count: usize,
                merge_op: Option<(i64, usize)>,
            },
        }

        let mut geoms: Vec<LoweredGeom> = Vec::new();
        let mut geom_item_indices: Vec<usize> = Vec::new();
        let mut subgroups: Vec<(&[Value], Option<&Value>)> = Vec::new();
        let mut subgroup_item_indices: Vec<usize> = Vec::new();
        let mut trims: Vec<TrimSpec> = Vec::new();
        let mut active_merge_op: Option<(i64, usize)> = None;
        let mut stage_items: Vec<StageItem<'_>> = Vec::new();

        // In Lottie, items in a group are stacked top-to-bottom:
        // geometry items and subgroups accumulate shapes, `tm` trims shapes, and each
        // `fl`/`st`/`gf`/`gs` paints all geometry items (including preceding subgroups) above it.
        for (item_idx, item) in items.iter().enumerate() {
            if item.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(ty) = item.get("ty").and_then(Value::as_str) else {
                continue;
            };
            match ty {
                "gr" => {
                    if let Some(sub_items) = item.get("it").and_then(Value::as_array) {
                        let tr_val = sub_items
                            .iter()
                            .find(|it| it.get("ty").and_then(Value::as_str) == Some("tr"));
                        if let Some(mut flat) = try_flatten_subgroup_geoms(
                            sub_items.as_slice(),
                            tr_val,
                            IDENTITY_TRANSFORM,
                            depth + 1,
                        ) {
                            geom_item_indices.resize(geom_item_indices.len() + flat.len(), item_idx);
                            geoms.append(&mut flat);
                        } else {
                            subgroups.push((sub_items.as_slice(), tr_val));
                            subgroup_item_indices.push(item_idx);
                        }
                        stage_items.push(StageItem::Subgroup {
                            sub_items: sub_items.as_slice(),
                            tr_val,
                            item_idx,
                        });
                    }
                }
                "sh" | "rc" | "el" | "sr" => {
                    if let Some(g) = parse_shape_geom_item(ty, item) {
                        geoms.push(g);
                        geom_item_indices.push(item_idx);
                    }
                }
                "mm" => {
                    let mm = item.get("mm").and_then(Value::as_i64).unwrap_or(1);
                    active_merge_op = Some((mm, item_idx));
                }
                "tm" => {
                    trims.push(TrimSpec {
                        start: parse_scalar_prop(item.get("s"), 0.0),
                        end: parse_scalar_prop(item.get("e"), 100.0),
                        offset: parse_scalar_prop(item.get("o"), 0.0),
                        individually: item.get("m").and_then(Value::as_i64) == Some(2),
                        geom_count: geoms.len(),
                        subgroup_count: subgroups.len(),
                        item_idx,
                        ext_before_geoms: Vec::new(),
                        ext_after_geoms: Vec::new(),
                    });
                }
                "fl" => {
                    let c = parse_color_prop(item.get("c"));
                    let o = parse_scalar_prop(item.get("o"), 100.0);
                    let even_odd = item.get("r").and_then(Value::as_i64) == Some(2);
                    stage_items.push(StageItem::Paint {
                        spec: PaintSpec::Fill {
                            color: c,
                            opacity: o,
                            even_odd,
                        },
                        geom_count: geoms.len(),
                        subgroup_count: subgroups.len(),
                        merge_op: active_merge_op,
                    });
                }
                "st" => {
                    self.has_stroke = true;
                    let c = parse_color_prop(item.get("c"));
                    let o = parse_scalar_prop(item.get("o"), 100.0);
                    let w = parse_scalar_prop(item.get("w"), 1.0);
                    let cap = match item.get("lc").and_then(Value::as_i64) {
                        Some(2) => IrLineCap::Round,
                        Some(3) => IrLineCap::Square,
                        _ => IrLineCap::Butt,
                    };
                    let join = match item.get("lj").and_then(Value::as_i64) {
                        Some(2) => IrLineJoin::Round,
                        Some(3) => IrLineJoin::Bevel,
                        _ => IrLineJoin::Miter,
                    };
                    let ml = f32_field(item.get("ml")).unwrap_or(4.0).max(1.0);
                    let (dasharray, dashoffset) = parse_lottie_dashes(item.get("d"));
                    stage_items.push(StageItem::Paint {
                        spec: PaintSpec::Stroke {
                            color: c,
                            opacity: o,
                            width: w,
                            cap,
                            join,
                            miter_limit: ml,
                            dasharray,
                            dashoffset,
                        },
                        geom_count: geoms.len(),
                        subgroup_count: subgroups.len(),
                        merge_op: active_merge_op,
                    });
                }
                "gf" => {
                    if let Some(gid) = self.lower_lottie_gradient(item) {
                        let o = parse_scalar_prop(item.get("o"), 100.0);
                        let even_odd = item.get("r").and_then(Value::as_i64) == Some(2);
                        stage_items.push(StageItem::Paint {
                            spec: PaintSpec::GradFill {
                                grad_id: gid,
                                opacity: o,
                                even_odd,
                            },
                            geom_count: geoms.len(),
                            subgroup_count: subgroups.len(),
                            merge_op: active_merge_op,
                        });
                    }
                }
                "gs" => {
                    self.has_stroke = true;
                    if let Some(gid) = self.lower_lottie_gradient(item) {
                        let o = parse_scalar_prop(item.get("o"), 100.0);
                        let w = parse_scalar_prop(item.get("w"), 1.0);
                        let cap = match item.get("lc").and_then(Value::as_i64) {
                            Some(2) => IrLineCap::Round,
                            Some(3) => IrLineCap::Square,
                            _ => IrLineCap::Butt,
                        };
                        let join = match item.get("lj").and_then(Value::as_i64) {
                            Some(2) => IrLineJoin::Round,
                            Some(3) => IrLineJoin::Bevel,
                            _ => IrLineJoin::Miter,
                        };
                        let ml = f32_field(item.get("ml")).unwrap_or(4.0).max(1.0);
                        let (dasharray, dashoffset) = parse_lottie_dashes(item.get("d"));
                        stage_items.push(StageItem::Paint {
                            spec: PaintSpec::GradStroke {
                                grad_id: gid,
                                opacity: o,
                                width: w,
                                cap,
                                join,
                                miter_limit: ml,
                                dasharray,
                                dashoffset,
                            },
                            geom_count: geoms.len(),
                            subgroup_count: subgroups.len(),
                            merge_op: active_merge_op,
                        });
                    }
                }
                _ => {}
            }
        }

        if let Some(it) = inherited_trim {
            trims.push(TrimSpec {
                start: it.start.clone(),
                end: it.end.clone(),
                offset: it.offset.clone(),
                individually: it.individually,
                geom_count: geoms.len(),
                subgroup_count: subgroups.len(),
                item_idx: usize::MAX,
                ext_before_geoms: it.ext_before_geoms.clone(),
                ext_after_geoms: it.ext_after_geoms.clone(),
            });
        }

        // Precompute sibling item geometries (direct shapes + subgroups, without double-counting)
        // for outer `m: 2` (individually) trims so animated sibling path lengths update live per frame.
        let mut item_geoms: Vec<(usize, Vec<LoweredGeom>)> = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            if item.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(ty) = item.get("ty").and_then(Value::as_str) else {
                continue;
            };
            let mut sub_g = Vec::new();
            if ty == "gr" {
                if let Some(sub) = item.get("it").and_then(Value::as_array) {
                    collect_shape_items_geoms(sub, 0, &mut sub_g);
                }
            } else if let Some(g) = parse_shape_geom_item(ty, item) {
                sub_g.push(g);
            }
            if !sub_g.is_empty() {
                item_geoms.push((idx, sub_g));
            }
        }

        // Lottie renders shape items in reverse order (last item in array is at bottom).
        let mut out = Vec::new();

        for stage_item in stage_items.into_iter().rev() {
            let (paint, geom_count, subgroup_count, merge_op) = match stage_item {
                StageItem::Subgroup {
                    sub_items,
                    tr_val,
                    item_idx,
                } => {
                    let base_trim = compose_effective_trim_for_pred(&trims, |tm| {
                        item_idx < tm.item_idx
                    })
                    .or_else(|| inherited_trim.map(std::borrow::Cow::Borrowed));
                    let scoped_trim_owned: Option<TrimSpec> = base_trim.as_deref().and_then(|tm| {
                        if !tm.individually {
                            return None;
                        }
                        let mut before_geoms = tm.ext_before_geoms.clone();
                        let mut after_geoms = tm.ext_after_geoms.clone();
                        for (si_idx, sgeoms) in &item_geoms {
                            if *si_idx < tm.item_idx {
                                if *si_idx < item_idx {
                                    before_geoms.extend(sgeoms.iter().cloned());
                                } else if *si_idx > item_idx {
                                    after_geoms.extend(sgeoms.iter().cloned());
                                }
                            }
                        }
                        if !before_geoms.is_empty() || !after_geoms.is_empty() {
                            let mut cloned = tm.clone();
                            cloned.ext_before_geoms = before_geoms;
                            cloned.ext_after_geoms = after_geoms;
                            Some(cloned)
                        } else {
                            None
                        }
                    });
                    let eff_trim = scoped_trim_owned.as_ref().or(base_trim.as_deref());
                    let children = self.lower_shape_items_inner(
                        sub_items,
                        eff_trim,
                        time_offset,
                        time_stretch,
                        depth + 1,
                    );
                    if !children.is_empty() {
                        let gid = self.alloc_prov_id();
                        let (transform, opacity) =
                            self.lower_transform(gid, tr_val, time_offset, time_stretch, true);
                        out.push(TreeNode {
                            prov_id: gid,
                            kind: TreeKind::Group {
                                transform,
                                opacity,
                                visible: true,
                                clip_id: None,
                                mask_id: None,
                                children,
                            },
                        });
                    }
                    continue;
                }
                StageItem::Paint {
                    spec,
                    geom_count,
                    subgroup_count,
                    merge_op,
                } => (spec, geom_count, subgroup_count, merge_op),
            };
            // When a shared outer fill paints both sibling geometry and animated-transform
            // subgroups (or when a parent gradient fill paints even a single animated subgroup),
            // flatten animated subgroups into world-space paths so fill-rule evaluation,
            // Merge Paths (`mm`), and parent-space gradient coordinates remain exact.
            let merged_fill_with_subgroups = if matches!(
                paint,
                PaintSpec::Fill { .. } | PaintSpec::GradFill { .. }
            ) && subgroup_count > 0
                && (geom_count > 0
                    || subgroup_count > 1
                    || matches!(paint, PaintSpec::GradFill { .. })
                    || merge_op.is_some())
            {
                let mut entries: Vec<(usize, LoweredGeom)> = Vec::new();
                for (g, &idx) in geoms[..geom_count].iter().zip(&geom_item_indices[..geom_count]) {
                    entries.push((idx, g.clone()));
                }
                let mut all_ok = true;
                for (sg_idx, &(sub_items, tr_val)) in subgroups[..subgroup_count].iter().enumerate()
                {
                    let sg_item_idx = subgroup_item_indices[sg_idx];
                    if let Some(sub_geoms) = self.flatten_animated_subgroup_geoms(
                        sub_items,
                        tr_val,
                        time_offset,
                        time_stretch,
                        depth + 1,
                    ) {
                        for g in sub_geoms {
                            entries.push((sg_item_idx, g));
                        }
                    } else {
                        all_ok = false;
                        break;
                    }
                }
                if all_ok {
                    entries.sort_by_key(|(idx, _)| *idx);
                    let max_entry_idx = entries.last().map_or(0, |(idx, _)| *idx);
                    let mut remapped_trims: Vec<TrimSpec> = Vec::with_capacity(trims.len());
                    for tm in &trims {
                        let count = entries.iter().filter(|(idx, _)| *idx < tm.item_idx).count();
                        let mut cloned = tm.clone();
                        cloned.geom_count = count;
                        if cloned.individually {
                            for (si_idx, sgeoms) in &item_geoms {
                                if *si_idx < tm.item_idx && *si_idx > max_entry_idx {
                                    cloned.ext_after_geoms.extend(sgeoms.iter().cloned());
                                }
                            }
                        }
                        remapped_trims.push(cloned);
                    }
                    let combined_indices: Vec<usize> = entries.iter().map(|(idx, _)| *idx).collect();
                    let combined_geoms: Vec<LoweredGeom> =
                        entries.into_iter().map(|(_, g)| g).collect();
                    Some((combined_geoms, combined_indices, remapped_trims))
                } else {
                    None
                }
            } else {
                None
            };
            // Unified Merge Paths (`mm: 2..=5`) handling for fills (both direct geometry and
            // flattened animated subgroups), scoped strictly to geometry appearing BEFORE `mm`.
            if matches!(paint, PaintSpec::Fill { .. } | PaintSpec::GradFill { .. })
                && let Some((mm_mode, mm_idx)) = merge_op
                && matches!(mm_mode, 2..=5)
            {
                let (scope_geoms, scope_indices, scope_trims): (
                    Vec<LoweredGeom>,
                    Vec<usize>,
                    Vec<TrimSpec>,
                ) = if let Some((cg, ci, ct)) = &merged_fill_with_subgroups {
                    (cg.clone(), ci.clone(), ct.clone())
                } else if subgroup_count == 0 {
                    (
                        geoms[..geom_count].to_vec(),
                        geom_item_indices[..geom_count].to_vec(),
                        trims.clone(),
                    )
                } else {
                    (Vec::new(), Vec::new(), Vec::new())
                };
                let mm_count = scope_indices.iter().filter(|&&idx| idx < mm_idx).count();
                if mm_count >= 2 && !scope_geoms.is_empty() {
                    let before_geoms = &scope_geoms[..mm_count];
                    let after_geoms = &scope_geoms[mm_count..];
                    match mm_mode {
                        5 => {
                            let mut eo_paint = paint.clone();
                            match &mut eo_paint {
                                PaintSpec::Fill { even_odd, .. }
                                | PaintSpec::GradFill { even_odd, .. } => *even_odd = true,
                                _ => {}
                            }
                            self.paint_scope_geoms(
                                &eo_paint,
                                before_geoms,
                                &scope_geoms,
                                &scope_trims,
                                time_offset,
                                time_stretch,
                                &mut out,
                            );
                        }
                        2 => {
                            // Merge Paths Add (union): paint each closed path individually so
                            // opposite-winding subpaths union instead of canceling out, lifting
                            // semi-transparent fill opacity onto a shared compositing group.
                            let lifted_op = match &paint {
                                PaintSpec::Fill { opacity, .. }
                                | PaintSpec::GradFill { opacity, .. }
                                    if opacity.is_animated() || opacity.initial() < 99.99 =>
                                {
                                    Some(opacity.clone())
                                }
                                _ => None,
                            };
                            let mut opaque_paint = paint.clone();
                            if lifted_op.is_some() {
                                match &mut opaque_paint {
                                    PaintSpec::Fill { opacity, .. }
                                    | PaintSpec::GradFill { opacity, .. } => {
                                        *opacity = ScalarProp {
                                            static_val: 100.0,
                                            keyframes: Vec::new(),
                                        };
                                    }
                                    _ => {}
                                }
                            }
                            let mut union_nodes = Vec::new();
                            for k in 0..mm_count {
                                self.paint_scope_geoms(
                                    &opaque_paint,
                                    &before_geoms[k..k + 1],
                                    &scope_geoms,
                                    &scope_trims,
                                    time_offset,
                                    time_stretch,
                                    &mut union_nodes,
                                );
                            }
                            if let Some(orig_op) = lifted_op
                                && !union_nodes.is_empty()
                            {
                                let gid = self.alloc_prov_id();
                                if let Some(tr) = self.build_scalar_track(
                                    gid,
                                    IrChannel::Opacity,
                                    &orig_op,
                                    0.01,
                                    time_offset,
                                    time_stretch,
                                ) {
                                    self.tracks.push(tr);
                                }
                                out.push(TreeNode {
                                    prov_id: gid,
                                    kind: TreeKind::Group {
                                        transform: IDENTITY_TRANSFORM,
                                        opacity: (orig_op.initial() * 0.01).clamp(0.0, 1.0),
                                        visible: true,
                                        clip_id: None,
                                        mask_id: None,
                                        children: union_nodes,
                                    },
                                });
                            } else {
                                out.extend(union_nodes);
                            }
                        }
                        3 | 4 => {
                            let mut base_nodes = Vec::new();
                            self.paint_scope_geoms(
                                &paint,
                                &before_geoms[..1],
                                &scope_geoms,
                                &scope_trims,
                                time_offset,
                                time_stretch,
                                &mut base_nodes,
                            );
                            if !base_nodes.is_empty() {
                                let mask_paint = PaintSpec::Fill {
                                    color: ColorProp {
                                        static_val: IrColor::rgba(255, 255, 255, 255),
                                        keyframes: Vec::new(),
                                    },
                                    opacity: ScalarProp {
                                        static_val: 100.0,
                                        keyframes: Vec::new(),
                                    },
                                    even_odd: false,
                                };
                                if mm_mode == 3 && self.masks.len() < MAX_NODES {
                                    let mut sub_nodes = Vec::new();
                                    for k in 1..mm_count {
                                        self.paint_scope_geoms(
                                            &mask_paint,
                                            &before_geoms[k..k + 1],
                                            &scope_geoms,
                                            &scope_trims,
                                            time_offset,
                                            time_stretch,
                                            &mut sub_nodes,
                                        );
                                    }
                                    if !sub_nodes.is_empty() {
                                        let mid = self.masks.len() as u16;
                                        self.masks.push(PendingMask {
                                            alpha_mask: true,
                                            inverted: true,
                                            children: sub_nodes,
                                        });
                                        let gid = self.alloc_prov_id();
                                        out.push(TreeNode {
                                            prov_id: gid,
                                            kind: TreeKind::Group {
                                                transform: IDENTITY_TRANSFORM,
                                                opacity: 1.0,
                                                visible: true,
                                                clip_id: None,
                                                mask_id: Some(mid),
                                                children: base_nodes,
                                            },
                                        });
                                    } else {
                                        out.extend(base_nodes);
                                    }
                                } else {
                                    let mut cur_nodes = base_nodes;
                                    for k in 1..mm_count {
                                        if self.masks.len() >= MAX_NODES {
                                            break;
                                        }
                                        let mut inter_nodes = Vec::new();
                                        self.paint_scope_geoms(
                                            &mask_paint,
                                            &before_geoms[k..k + 1],
                                            &scope_geoms,
                                            &scope_trims,
                                            time_offset,
                                            time_stretch,
                                            &mut inter_nodes,
                                        );
                                        if inter_nodes.is_empty() {
                                            cur_nodes.clear();
                                            break;
                                        }
                                        let mid = self.masks.len() as u16;
                                        self.masks.push(PendingMask {
                                            alpha_mask: true,
                                            inverted: false,
                                            children: inter_nodes,
                                        });
                                        let gid = self.alloc_prov_id();
                                        cur_nodes = vec![TreeNode {
                                            prov_id: gid,
                                            kind: TreeKind::Group {
                                                transform: IDENTITY_TRANSFORM,
                                                opacity: 1.0,
                                                visible: true,
                                                clip_id: None,
                                                mask_id: Some(mid),
                                                children: cur_nodes,
                                            },
                                        }];
                                    }
                                    out.extend(cur_nodes);
                                }
                            }
                        }
                        _ => {}
                    }
                    if !after_geoms.is_empty() {
                        self.paint_scope_geoms(
                            &paint,
                            after_geoms,
                            &scope_geoms,
                            &scope_trims,
                            time_offset,
                            time_stretch,
                            &mut out,
                        );
                    }
                    continue;
                }
            }
            if let Some((combined_geoms, _, remapped_trims)) = merged_fill_with_subgroups {
                self.paint_scope_geoms(
                    &paint,
                    &combined_geoms,
                    &combined_geoms,
                    &remapped_trims,
                    time_offset,
                    time_stretch,
                    &mut out,
                );
                continue;
            }
            // When an outer stroke paints animated-transform subgroups, flatten those subgroups
            // into world-space animated paths BEFORE deciding opacity hoisting so a single
            // animated subgroup containing multiple overlapping shapes still lifts semi-transparent
            // stroke opacity onto a shared compositing group.
            let flattened_stroke_scope = if matches!(
                paint,
                PaintSpec::Stroke { .. } | PaintSpec::GradStroke { .. }
            ) && subgroup_count > 0
            {
                let mut entries: Vec<(usize, LoweredGeom)> = Vec::new();
                for (g, &idx) in geoms[..geom_count].iter().zip(&geom_item_indices[..geom_count]) {
                    entries.push((idx, g.clone()));
                }
                let mut all_ok = true;
                for (sg_idx, &(sub_items, tr_val)) in subgroups[..subgroup_count].iter().enumerate() {
                    let sg_item_idx = subgroup_item_indices[sg_idx];
                    if let Some(sub_geoms) = self.flatten_animated_subgroup_geoms(
                        sub_items,
                        tr_val,
                        time_offset,
                        time_stretch,
                        depth + 1,
                    ) {
                        for g in sub_geoms {
                            entries.push((sg_item_idx, g));
                        }
                    } else {
                        all_ok = false;
                        break;
                    }
                }
                if all_ok {
                    entries.sort_by_key(|(idx, _)| *idx);
                    let max_entry_idx = entries.last().map_or(0, |(idx, _)| *idx);
                    let mut remapped_trims: Vec<TrimSpec> = Vec::with_capacity(trims.len());
                    for tm in &trims {
                        let count = entries.iter().filter(|(idx, _)| *idx < tm.item_idx).count();
                        let mut cloned = tm.clone();
                        cloned.geom_count = count;
                        if cloned.individually {
                            for (si_idx, sgeoms) in &item_geoms {
                                if *si_idx < tm.item_idx && *si_idx > max_entry_idx {
                                    cloned.ext_after_geoms.extend(sgeoms.iter().cloned());
                                }
                            }
                        }
                        remapped_trims.push(cloned);
                    }
                    let combined_geoms: Vec<LoweredGeom> =
                        entries.into_iter().map(|(_, g)| g).collect();
                    Some((combined_geoms, remapped_trims))
                } else {
                    None
                }
            } else {
                None
            };
            // When a single semi-transparent stroke paints multiple shapes/subgroups, lift its
            // opacity onto a shared compositing group so overlapping strokes do not double-blend.
            let effective_stroke_items = match &flattened_stroke_scope {
                Some((combined, _)) => combined.len(),
                None => geom_count + subgroup_count,
            };
            let lifted_stroke_opacity = if effective_stroke_items > 1 {
                match &paint {
                    PaintSpec::Stroke { opacity, .. } | PaintSpec::GradStroke { opacity, .. }
                        if opacity.is_animated() || opacity.initial() < 99.99 =>
                    {
                        Some(opacity.clone())
                    }
                    _ => None,
                }
            } else {
                None
            };
            let (eff_paint, target_out, mut lifted_children) =
                if lifted_stroke_opacity.is_some() {
                    let mut opaque_paint = paint.clone();
                    match &mut opaque_paint {
                        PaintSpec::Stroke { opacity, .. }
                        | PaintSpec::GradStroke { opacity, .. } => {
                            *opacity = ScalarProp {
                                static_val: 100.0,
                                keyframes: Vec::new(),
                            };
                        }
                        _ => {}
                    }
                    (opaque_paint, true, Vec::new())
                } else {
                    (paint, false, Vec::new())
                };
            let dst = if target_out {
                &mut lifted_children
            } else {
                &mut out
            };
            if let Some((combined_geoms, remapped_trims)) = flattened_stroke_scope {
                self.paint_scope_geoms(
                    &eff_paint,
                    &combined_geoms,
                    &combined_geoms,
                    &remapped_trims,
                    time_offset,
                    time_stretch,
                    dst,
                );
            } else {
                let has_m2_with_subgroups = trims.iter().any(|tm| {
                    tm.individually
                        && item_geoms.iter().any(|(si_idx, _)| {
                            *si_idx < tm.item_idx
                                && !geom_item_indices[..geom_count].contains(si_idx)
                        })
                });
                if has_m2_with_subgroups
                    && matches!(eff_paint, PaintSpec::Stroke { .. } | PaintSpec::GradStroke { .. })
                {
                    for di in (0..geom_count).rev() {
                        let d_item_idx = geom_item_indices[di];
                        let mut per_trims: Vec<TrimSpec> = Vec::with_capacity(trims.len());
                        for tm in &trims {
                            if di >= tm.geom_count {
                                continue;
                            }
                            let mut cloned = tm.clone();
                            cloned.geom_count = 1;
                            if cloned.individually {
                                let mut before = cloned.ext_before_geoms.clone();
                                let mut after = cloned.ext_after_geoms.clone();
                                for (si_idx, sgeoms) in &item_geoms {
                                    if *si_idx < tm.item_idx {
                                        if *si_idx < d_item_idx {
                                            before.extend(sgeoms.iter().cloned());
                                        } else if *si_idx > d_item_idx {
                                            after.extend(sgeoms.iter().cloned());
                                        }
                                    }
                                }
                                cloned.ext_before_geoms = before;
                                cloned.ext_after_geoms = after;
                            }
                            per_trims.push(cloned);
                        }
                        self.paint_scope_geoms(
                            &eff_paint,
                            &geoms[di..di + 1],
                            &geoms[di..di + 1],
                            &per_trims,
                            time_offset,
                            time_stretch,
                            dst,
                        );
                    }
                } else {
                    self.paint_scope_geoms(
                        &eff_paint,
                        &geoms[..geom_count],
                        &geoms,
                        &trims,
                        time_offset,
                        time_stretch,
                        dst,
                    );
                }
                for (sg_idx, &(sub_items, tr_val)) in
                    subgroups[..subgroup_count].iter().enumerate().rev()
                {
                    let sg_item_idx = subgroup_item_indices[sg_idx];
                    let base_outer_trim =
                        compose_effective_trim_for_pred(&trims, |tm| sg_idx < tm.subgroup_count);
                    let scoped_outer_trim: Option<TrimSpec> =
                        base_outer_trim.as_deref().and_then(|tm| {
                            if !tm.individually {
                                return None;
                            }
                            let mut before_geoms = tm.ext_before_geoms.clone();
                            let mut after_geoms = tm.ext_after_geoms.clone();
                            for (si_idx, sgeoms) in &item_geoms {
                                if *si_idx < tm.item_idx {
                                    if *si_idx < sg_item_idx {
                                        before_geoms.extend(sgeoms.iter().cloned());
                                    } else if *si_idx > sg_item_idx {
                                        after_geoms.extend(sgeoms.iter().cloned());
                                    }
                                }
                            }
                            if !before_geoms.is_empty() || !after_geoms.is_empty() {
                                let mut cloned = tm.clone();
                                cloned.ext_before_geoms = before_geoms;
                                cloned.ext_after_geoms = after_geoms;
                                Some(cloned)
                            } else {
                                None
                            }
                        });
                    let outer_trim = scoped_outer_trim.as_ref().or(base_outer_trim.as_deref());
                    if let Some(node) = self.lower_subgroup_with_outer_paint(
                        sub_items,
                        tr_val,
                        &eff_paint,
                        outer_trim,
                        time_offset,
                        time_stretch,
                        depth + 1,
                    ) {
                        dst.push(node);
                    }
                }
            }
            if let Some(orig_op) = lifted_stroke_opacity
                && !lifted_children.is_empty()
            {
                let gid = self.alloc_prov_id();
                if let Some(tr) = self.build_scalar_track(
                    gid,
                    IrChannel::Opacity,
                    &orig_op,
                    0.01,
                    time_offset,
                    time_stretch,
                ) {
                    self.tracks.push(tr);
                }
                out.push(TreeNode {
                    prov_id: gid,
                    kind: TreeKind::Group {
                        transform: IDENTITY_TRANSFORM,
                        opacity: (orig_op.initial() * 0.01).clamp(0.0, 1.0),
                        visible: true,
                        clip_id: None,
                        mask_id: None,
                        children: lifted_children,
                    },
                });
            }
        }

        out
    }

    fn lower_layer_masks(
        &mut self,
        layer: &Value,
        time_offset: f32,
        time_stretch: f32,
    ) -> Vec<u16> {
        let Some(masks) = layer.get("masksProperties").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut out_ids: Vec<u16> = Vec::new();
        let mut pending_add_children: Vec<TreeNode> = Vec::new();
        let flush_add = |masks_vec: &mut Vec<PendingMask>,
                         out_ids: &mut Vec<u16>,
                         buf: &mut Vec<TreeNode>| {
            if !buf.is_empty() && masks_vec.len() < MAX_NODES {
                let mid = masks_vec.len() as u16;
                masks_vec.push(PendingMask {
                    alpha_mask: true,
                    inverted: false,
                    children: std::mem::take(buf),
                });
                out_ids.push(mid);
            }
        };

        for mask in masks {
            let mode = mask.get("mode").and_then(Value::as_str).unwrap_or("a");
            if mode == "n" {
                continue;
            }
            let Some(g) = parse_bezier_geom(mask.get("pt")) else {
                continue;
            };
            let inv = mask.get("inv").and_then(Value::as_bool).unwrap_or(false);
            let op = parse_scalar_prop(mask.get("o"), 100.0);
            let op_is_partial = op.is_animated() || (op.initial() * 0.01) < 0.9999;
            // When an inverted mask also has opacity < 100%, Lottie computes `(1 - C) * O`,
            // NOT `1 - C * O`. Represent `(1 - C) * O` as a full-bounds cover rect carrying `O`
            // masked by an inverted 100%-opacity copy of the mask shape.
            let sid = self.alloc_prov_id();
            let shape = IrShape {
                geom: g.geom,
                fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
                fill_opacity: if inv && op_is_partial {
                    1.0
                } else {
                    (op.initial() * 0.01).clamp(0.0, 1.0)
                },
                fill_rule_evenodd: false,
                stroke: IrPaint::None,
                stroke_opacity: 1.0,
                stroke_width: 0.0,
                stroke_linecap: IrLineCap::Butt,
                stroke_linejoin: IrLineJoin::Miter,
                stroke_miterlimit: 4.0,
                stroke_dasharray: Vec::new(),
                stroke_dashoffset: 0.0,
                paint_order_stroke_first: false,
                transform: IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: None,
            };
            if let Some(ref kfs) = g.morph
                && let Some(tr) = self.build_path_morph_track(sid, kfs, time_offset, time_stretch)
            {
                self.tracks.push(tr);
            }
            if !(inv && op_is_partial)
                && let Some(tr) = self.build_scalar_track(
                    sid,
                    IrChannel::FillOpacity,
                    &op,
                    0.01,
                    time_offset,
                    time_stretch,
                )
            {
                self.tracks.push(tr);
            }
            let shape_node = TreeNode {
                prov_id: sid,
                kind: TreeKind::Shape(shape),
            };
            let (eff_node, eff_inv) = if inv && op_is_partial && self.masks.len() < MAX_NODES {
                let inv_mid = self.masks.len() as u16;
                self.masks.push(PendingMask {
                    alpha_mask: true,
                    inverted: true,
                    children: vec![shape_node],
                });
                let cover_sid = self.alloc_prov_id();
                if let Some(tr) = self.build_scalar_track(
                    cover_sid,
                    IrChannel::FillOpacity,
                    &op,
                    0.01,
                    time_offset,
                    time_stretch,
                ) {
                    self.tracks.push(tr);
                }
                (
                    TreeNode {
                        prov_id: cover_sid,
                        kind: TreeKind::Shape(IrShape {
                            geom: IrGeom::Rect {
                                x: -1_000_000.0,
                                y: -1_000_000.0,
                                w: 2_000_000.0,
                                h: 2_000_000.0,
                                rx: 0.0,
                                ry: 0.0,
                            },
                            fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
                            fill_opacity: (op.initial() * 0.01).clamp(0.0, 1.0),
                            fill_rule_evenodd: false,
                            stroke: IrPaint::None,
                            stroke_opacity: 1.0,
                            stroke_width: 0.0,
                            stroke_linecap: IrLineCap::Butt,
                            stroke_linejoin: IrLineJoin::Miter,
                            stroke_miterlimit: 4.0,
                            stroke_dasharray: Vec::new(),
                            stroke_dashoffset: 0.0,
                            paint_order_stroke_first: false,
                            transform: IDENTITY_TRANSFORM,
                            opacity: 1.0,
                            visible: true,
                            clip_id: None,
                            mask_id: Some(inv_mid),
                        }),
                    },
                    false,
                )
            } else {
                (shape_node, inv)
            };
            if mode == "a" && !out_ids.is_empty() && self.masks.len() < MAX_NODES {
                // Earlier Subtract/Intersect masks produced `out_ids`; preserve `prev ∪ new_add`
                // by baking the prior mask stack onto a full-bounds cover rect inside the Add union.
                let mut prior_cover = TreeNode {
                    prov_id: self.alloc_prov_id(),
                    kind: TreeKind::Shape(IrShape {
                        geom: IrGeom::Rect {
                            x: -1_000_000.0,
                            y: -1_000_000.0,
                            w: 2_000_000.0,
                            h: 2_000_000.0,
                            rx: 0.0,
                            ry: 0.0,
                        },
                        fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
                        fill_opacity: 1.0,
                        fill_rule_evenodd: false,
                        stroke: IrPaint::None,
                        stroke_opacity: 1.0,
                        stroke_width: 0.0,
                        stroke_linecap: IrLineCap::Butt,
                        stroke_linejoin: IrLineJoin::Miter,
                        stroke_miterlimit: 4.0,
                        stroke_dasharray: Vec::new(),
                        stroke_dashoffset: 0.0,
                        paint_order_stroke_first: false,
                        transform: IDENTITY_TRANSFORM,
                        opacity: 1.0,
                        visible: true,
                        clip_id: None,
                        mask_id: None,
                    }),
                };
                for mid in out_ids.drain(..) {
                    prior_cover = TreeNode {
                        prov_id: self.alloc_prov_id(),
                        kind: TreeKind::Group {
                            transform: IDENTITY_TRANSFORM,
                            opacity: 1.0,
                            visible: true,
                            clip_id: None,
                            mask_id: Some(mid),
                            children: vec![prior_cover],
                        },
                    };
                }
                pending_add_children.push(prior_cover);
            }
            if mode == "a" && !eff_inv {
                pending_add_children.push(eff_node);
            } else if mode == "a" && eff_inv {
                let has_other_add = !pending_add_children.is_empty()
                    || masks
                        .iter()
                        .filter(|m| m.get("mode").and_then(Value::as_str).unwrap_or("a") == "a")
                        .count()
                        > 1;
                if has_other_add && self.masks.len() < MAX_NODES {
                    let inv_mid = self.masks.len() as u16;
                    self.masks.push(PendingMask {
                        alpha_mask: true,
                        inverted: true,
                        children: vec![eff_node],
                    });
                    let cover_sid = self.alloc_prov_id();
                    pending_add_children.push(TreeNode {
                        prov_id: cover_sid,
                        kind: TreeKind::Shape(IrShape {
                            geom: IrGeom::Rect {
                                x: -1_000_000.0,
                                y: -1_000_000.0,
                                w: 2_000_000.0,
                                h: 2_000_000.0,
                                rx: 0.0,
                                ry: 0.0,
                            },
                            fill: IrPaint::Solid(IrColor::rgba(255, 255, 255, 255)),
                            fill_opacity: 1.0,
                            fill_rule_evenodd: false,
                            stroke: IrPaint::None,
                            stroke_opacity: 1.0,
                            stroke_width: 0.0,
                            stroke_linecap: IrLineCap::Butt,
                            stroke_linejoin: IrLineJoin::Miter,
                            stroke_miterlimit: 4.0,
                            stroke_dasharray: Vec::new(),
                            stroke_dashoffset: 0.0,
                            paint_order_stroke_first: false,
                            transform: IDENTITY_TRANSFORM,
                            opacity: 1.0,
                            visible: true,
                            clip_id: None,
                            mask_id: Some(inv_mid),
                        }),
                    });
                } else {
                    flush_add(&mut self.masks, &mut out_ids, &mut pending_add_children);
                    if self.masks.len() < MAX_NODES {
                        let mid = self.masks.len() as u16;
                        self.masks.push(PendingMask {
                            alpha_mask: true,
                            inverted: true,
                            children: vec![eff_node],
                        });
                        out_ids.push(mid);
                    }
                }
            } else if mode == "f" && !eff_inv && !pending_add_children.is_empty() {
                let mut merged_single = false;
                if !op_is_partial
                    && g.morph.is_none()
                    && pending_add_children.len() == 1
                    && !self
                        .tracks
                        .iter()
                        .any(|tr| tr.target_node == pending_add_children[0].prov_id)
                    && let TreeKind::Shape(ref mut prev_sh) = pending_add_children[0].kind
                    && let TreeKind::Shape(ref cur_sh) = eff_node.kind
                    && prev_sh.fill_opacity >= 0.9999
                    && prev_sh.mask_id.is_none()
                {
                    let mut merged = Vec::new();
                    append_geom_as_path_cmds(&prev_sh.geom, &mut merged);
                    append_geom_as_path_cmds(&cur_sh.geom, &mut merged);
                    if merged.len() <= MAX_CMDS {
                        prev_sh.geom = IrGeom::Path(merged);
                        prev_sh.fill_rule_evenodd = true;
                        merged_single = true;
                    }
                }
                if !merged_single {
                    fn clone_with_tracks(
                        node: &TreeNode,
                        src_tracks: &[IrTrack],
                        cloned_tracks: &mut Vec<IrTrack>,
                        next_id: &mut impl FnMut() -> u32,
                    ) -> TreeNode {
                        let prov_id = next_id();
                        for tr in src_tracks {
                            if tr.target_node == node.prov_id {
                                let mut c = tr.clone();
                                c.target_node = prov_id;
                                cloned_tracks.push(c);
                            }
                        }
                        let kind = match &node.kind {
                            TreeKind::Shape(s) => TreeKind::Shape(s.clone()),
                            TreeKind::Group {
                                transform,
                                opacity,
                                visible,
                                clip_id,
                                mask_id,
                                children,
                            } => TreeKind::Group {
                                transform: *transform,
                                opacity: *opacity,
                                visible: *visible,
                                clip_id: *clip_id,
                                mask_id: *mask_id,
                                children: children
                                    .iter()
                                    .map(|c| {
                                        clone_with_tracks(c, src_tracks, cloned_tracks, next_id)
                                    })
                                    .collect(),
                            },
                        };
                        TreeNode { prov_id, kind }
                    }
                    if self.masks.len() + 2 <= MAX_NODES {
                        // Exact `A XOR B = (A \ B) U (B \ A)` supporting multiple, overlapping,
                        // partial-opacity, and animated Add/Difference masks.
                        let prev_add = std::mem::take(&mut pending_add_children);
                        let mut next_prov = self.next_prov_id;
                        let mut alloc_id = || {
                            let id = next_prov;
                            next_prov = next_prov.saturating_add(1);
                            id
                        };
                        let mut extra_tracks = Vec::new();
                        let b_clone = clone_with_tracks(
                            &eff_node,
                            &self.tracks,
                            &mut extra_tracks,
                            &mut alloc_id,
                        );
                        let a_clones: Vec<TreeNode> = prev_add
                            .iter()
                            .map(|n| {
                                clone_with_tracks(n, &self.tracks, &mut extra_tracks, &mut alloc_id)
                            })
                            .collect();
                        let g1_id = alloc_id();
                        let g2_id = alloc_id();
                        self.next_prov_id = next_prov;
                        self.tracks.extend(extra_tracks);

                        let mask_not_b = self.masks.len() as u16;
                        self.masks.push(PendingMask {
                            alpha_mask: true,
                            inverted: true,
                            children: vec![b_clone],
                        });
                        let mask_not_a = self.masks.len() as u16;
                        self.masks.push(PendingMask {
                            alpha_mask: true,
                            inverted: true,
                            children: a_clones,
                        });
                        pending_add_children.push(TreeNode {
                            prov_id: g1_id,
                            kind: TreeKind::Group {
                                transform: IDENTITY_TRANSFORM,
                                opacity: 1.0,
                                visible: true,
                                clip_id: None,
                                mask_id: Some(mask_not_b),
                                children: prev_add,
                            },
                        });
                        pending_add_children.push(TreeNode {
                            prov_id: g2_id,
                            kind: TreeKind::Group {
                                transform: IDENTITY_TRANSFORM,
                                opacity: 1.0,
                                visible: true,
                                clip_id: None,
                                mask_id: Some(mask_not_a),
                                children: vec![eff_node],
                            },
                        });
                    } else {
                        flush_add(&mut self.masks, &mut out_ids, &mut pending_add_children);
                    }
                }
            } else {
                flush_add(&mut self.masks, &mut out_ids, &mut pending_add_children);
                let inverted = match mode {
                    "s" => !eff_inv,
                    _ => eff_inv,
                };
                if self.masks.len() < MAX_NODES {
                    let mid = self.masks.len() as u16;
                    self.masks.push(PendingMask {
                        alpha_mask: true,
                        inverted,
                        children: vec![eff_node],
                    });
                    out_ids.push(mid);
                }
            }
        }
        flush_add(&mut self.masks, &mut out_ids, &mut pending_add_children);
        out_ids
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_shape_items_with_repeater(
        &mut self,
        items: &[Value],
        rp_idx: usize,
        inherited_trim: Option<&TrimSpec>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Vec<TreeNode> {
        let rp = &items[rp_idx];
        let copies_prop = parse_scalar_prop(rp.get("c"), 1.0);
        let offset_prop = parse_scalar_prop(rp.get("o"), 0.0);
        let composite_above = rp.get("m").and_then(Value::as_i64) == Some(2);
        let tr = rp.get("tr");
        let anchor = parse_vec2_prop(tr.and_then(|t| t.get("a")), [0.0, 0.0]);
        let (pos, pos_sep) = parse_position_prop(tr.and_then(|t| t.get("p")));
        let scale = parse_vec2_prop(tr.and_then(|t| t.get("s")), [100.0, 100.0]);
        let rot = parse_scalar_prop(
            tr.and_then(|t| t.get("r").or_else(|| t.get("rz"))),
            0.0,
        );
        let start_op = parse_scalar_prop(tr.and_then(|t| t.get("so")), 100.0);
        let end_op = parse_scalar_prop(tr.and_then(|t| t.get("eo")), 100.0);

        let mut max_c = copies_prop.initial();
        for kf in &copies_prop.keyframes {
            max_c = max_c.max(kf.value);
        }
        if copies_prop.is_animated() {
            let ck: Vec<(f32, IrSegEasing)> = copies_prop
                .keyframes
                .iter()
                .map(|k| (k.frame, k.easing))
                .collect();
            for knot in self.collect_sample_knots(&[&ck], time_offset, time_stretch, true) {
                max_c = max_c.max(copies_prop.eval_at_frame(knot.local_frame));
            }
        }
        let raw_max = max_c.ceil().max(0.0);
        if !raw_max.is_finite() || raw_max > MAX_NODES as f32 {
            self.payload_too_large = true;
            return Vec::new();
        }
        let max_copies = raw_max as usize;

        let before = &items[..rp_idx];
        let after = &items[rp_idx + 1..];
        let after_has_paint_or_trim = after.iter().any(|it| {
            it.get("hd").and_then(Value::as_bool) != Some(true)
                && matches!(
                    it.get("ty").and_then(Value::as_str),
                    Some("fl" | "st" | "gf" | "gs" | "tm")
                )
        });
        let repeated_items_owned: Vec<Value> = if after_has_paint_or_trim {
            let mut v = before.to_vec();
            for it in after {
                if it.get("hd").and_then(Value::as_bool) != Some(true)
                    && matches!(
                        it.get("ty").and_then(Value::as_str),
                        Some("fl" | "st" | "gf" | "gs" | "tm")
                    )
                {
                    v.push(it.clone());
                }
            }
            v
        } else {
            Vec::new()
        };
        let repeated_slice: &[Value] = if after_has_paint_or_trim {
            &repeated_items_owned
        } else {
            before
        };

        let tf_animated = offset_prop.is_animated()
            || anchor.is_animated()
            || pos.is_animated()
            || pos_sep
                .as_ref()
                .is_some_and(|(px, py)| px.is_animated() || py.is_animated())
            || scale.is_animated()
            || rot.is_animated();
        let op_animated =
            copies_prop.is_animated() || start_op.is_animated() || end_op.is_animated();

        let eval_copy_mat = |copy_idx: usize, lf: f32| -> [f32; 6] {
            let k = copy_idx as f32 + offset_prop.eval_at_frame(lf);
            let a = anchor.eval_at_frame(lf);
            let p = match &pos_sep {
                Some((px, py)) => [px.eval_at_frame(lf), py.eval_at_frame(lf)],
                None => pos.eval_at_frame(lf),
            };
            let s = scale.eval_at_frame(lf);
            let r = rot.eval_at_frame(lf);
            let pow_signed = |base_pct: f32, exp: f32| -> f32 {
                let b = base_pct * 0.01;
                if b >= 0.0 {
                    b.d_powf(exp)
                } else {
                    let sign = if (exp.round() as i32).rem_euclid(2) != 0 {
                        -1.0
                    } else {
                        1.0
                    };
                    b.abs().d_powf(exp) * sign
                }
            };
            let sx = pow_signed(s[0], k) * 100.0;
            let sy = pow_signed(s[1], k) * 100.0;
            compose_lottie_matrix(
                [p[0] * k + a[0], p[1] * k + a[1]],
                r * k,
                0.0,
                0.0,
                [sx, sy],
                a,
            )
        };
        let eval_copy_op = |copy_idx: usize, lf: f32| -> f32 {
            let n = copies_prop.eval_at_frame(lf).max(0.0);
            let cov = (n - copy_idx as f32).clamp(0.0, 1.0);
            if cov <= 0.0 {
                return 0.0;
            }
            let frac = if n <= 1.0 {
                0.0
            } else {
                (copy_idx as f32 / (n - 1.0)).clamp(0.0, 1.0)
            };
            let so = start_op.eval_at_frame(lf);
            let eo = end_op.eval_at_frame(lf);
            ((so + (eo - so) * frac) * 0.01 * cov).clamp(0.0, 1.0)
        };

        let mut tf_kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        if tf_animated {
            for sp in [&offset_prop, &rot] {
                if sp.is_animated() {
                    tf_kf_lists.push(sp.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                }
            }
            for vp in [&anchor, &pos, &scale] {
                if vp.is_animated() {
                    tf_kf_lists.push(vp.sample_knot_pairs());
                }
            }
            if let Some((px, py)) = &pos_sep {
                if px.is_animated() {
                    tf_kf_lists.push(px.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                }
                if py.is_animated() {
                    tf_kf_lists.push(py.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                }
            }
        }
        let mut op_kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        if op_animated {
            for sp in [&copies_prop, &start_op, &end_op] {
                if sp.is_animated() {
                    op_kf_lists.push(sp.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                }
            }
        }

        let copy_order: Vec<usize> = if composite_above {
            (0..max_copies).collect()
        } else {
            (0..max_copies).rev().collect()
        };

        let mut out = Vec::with_capacity(max_copies + 2);
        // Items after `rp` in Lottie shape arrays sit below the repeated items, so emit them first.
        if !after.is_empty()
            && after.iter().any(|it| {
                it.get("hd").and_then(Value::as_bool) != Some(true)
                    && matches!(
                        it.get("ty").and_then(Value::as_str),
                        Some("gr" | "sh" | "rc" | "el" | "sr")
                    )
            })
        {
            out.extend(self.lower_shape_items_inner(
                after,
                inherited_trim,
                time_offset,
                time_stretch,
                depth + 1,
            ));
        }
        for copy_idx in copy_order {
            if self.next_prov_id as usize >= MAX_NODES {
                self.payload_too_large = true;
                return Vec::new();
            }
            let children = self.lower_shape_items_inner(
                repeated_slice,
                inherited_trim,
                time_offset,
                time_stretch,
                depth + 1,
            );
            if children.is_empty() {
                continue;
            }
            let gid = self.alloc_prov_id();
            let init_f = self.comp_ip;
            let init_tf = eval_copy_mat(copy_idx, init_f);
            let init_op = eval_copy_op(copy_idx, init_f);

            if tf_animated && !tf_kf_lists.is_empty() {
                let refs: Vec<&[(f32, IrSegEasing)]> =
                    tf_kf_lists.iter().map(Vec::as_slice).collect();
                let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);
                if knots.len() >= 2 {
                    let mut ir_kfs = Vec::with_capacity(knots.len());
                    for k in &knots {
                        let prev_disc = ir_kfs
                            .last()
                            .is_some_and(|kf: &IrKeyframe| matches!(kf.easing, IrSegEasing::Discrete));
                        ir_kfs.push(IrKeyframe {
                            time_ms: self.u_to_ms(f64::from(k.u), prev_disc),
                            value: IrTrackValue::Mat6(eval_copy_mat(copy_idx, k.local_frame)),
                            easing: if k.is_pre_jump {
                                IrSegEasing::Discrete
                            } else {
                                IrSegEasing::Linear
                            },
                        });
                    }
                    if let Some(tr) = finalize_track(
                        gid,
                        IrChannel::Transform {
                            op: IrTransformOp::Matrix,
                            origin: [0.0, 0.0],
                            additive: false,
                        },
                        self.comp_timing(),
                        ir_kfs,
                    ) {
                        self.tracks.push(tr);
                    }
                }
            }
            if op_animated && !op_kf_lists.is_empty() {
                let refs: Vec<&[(f32, IrSegEasing)]> =
                    op_kf_lists.iter().map(Vec::as_slice).collect();
                let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);
                if knots.len() >= 2 {
                    let mut ir_kfs = Vec::with_capacity(knots.len());
                    for k in &knots {
                        let prev_disc = ir_kfs
                            .last()
                            .is_some_and(|kf: &IrKeyframe| matches!(kf.easing, IrSegEasing::Discrete));
                        ir_kfs.push(IrKeyframe {
                            time_ms: self.u_to_ms(f64::from(k.u), prev_disc),
                            value: IrTrackValue::Scalar(eval_copy_op(copy_idx, k.local_frame)),
                            easing: if k.is_pre_jump {
                                IrSegEasing::Discrete
                            } else {
                                IrSegEasing::Linear
                            },
                        });
                    }
                    if let Some(tr) =
                        finalize_track(gid, IrChannel::Opacity, self.comp_timing(), ir_kfs)
                    {
                        self.tracks.push(tr);
                    }
                }
            }
            out.push(TreeNode {
                prov_id: gid,
                kind: TreeKind::Group {
                    transform: init_tf,
                    opacity: init_op,
                    visible: true,
                    clip_id: None,
                    mask_id: None,
                    children,
                },
            });
        }
        out
    }

    fn flatten_animated_subgroup_geoms(
        &mut self,
        sub_items: &[Value],
        tr_val: Option<&Value>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Option<Vec<LoweredGeom>> {
        self.flatten_animated_subgroup_geoms_inner(
            sub_items,
            tr_val,
            time_offset,
            time_stretch,
            depth,
            false,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn flatten_animated_subgroup_geoms_inner(
        &mut self,
        sub_items: &[Value],
        tr_val: Option<&Value>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
        ignore_self_opacity: bool,
        mut deferred_trims: Option<&mut Vec<TrimSpec>>,
    ) -> Option<Vec<LoweredGeom>> {
        if depth > MAX_TREE_DEPTH {
            return None;
        }
        if !ignore_self_opacity
            && let Some(ks) = tr_val
        {
            let op = parse_scalar_prop(ks.get("o"), 100.0);
            if op.is_animated() || (op.initial() * 0.01) < 0.9999 {
                return None;
            }
        }
        let mut raw_geoms: Vec<LoweredGeom> = Vec::new();
        let mut inner_trims: Vec<TrimSpec> = Vec::new();
        for item in sub_items {
            if item.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(ty) = item.get("ty").and_then(Value::as_str) else {
                continue;
            };
            match ty {
                "gr" => {
                    let nested = item.get("it").and_then(Value::as_array)?;
                    let nested_tr = nested
                        .iter()
                        .find(|it| it.get("ty").and_then(Value::as_str) == Some("tr"));
                    let mut nested_geoms = self.flatten_animated_subgroup_geoms(
                        nested.as_slice(),
                        nested_tr,
                        time_offset,
                        time_stretch,
                        depth + 1,
                    )?;
                    raw_geoms.append(&mut nested_geoms);
                }
                "sh" | "rc" | "el" | "sr" => {
                    if let Some(g) = parse_shape_geom_item(ty, item) {
                        raw_geoms.push(g);
                    }
                }
                "rp" => {
                    let copies_prop = parse_scalar_prop(item.get("c"), 1.0);
                    let offset_prop = parse_scalar_prop(item.get("o"), 0.0);
                    let tr = item.get("tr");
                    let anchor = parse_vec2_prop(tr.and_then(|t| t.get("a")), [0.0, 0.0]);
                    let (pos, pos_sep) = parse_position_prop(tr.and_then(|t| t.get("p")));
                    let scale = parse_vec2_prop(tr.and_then(|t| t.get("s")), [100.0, 100.0]);
                    let rot = parse_scalar_prop(
                        tr.and_then(|t| t.get("r").or_else(|| t.get("rz"))),
                        0.0,
                    );
                    let start_op = parse_scalar_prop(tr.and_then(|t| t.get("so")), 100.0);
                    let end_op = parse_scalar_prop(tr.and_then(|t| t.get("eo")), 100.0);
                    if copies_prop.is_animated()
                        || offset_prop.is_animated()
                        || anchor.is_animated()
                        || pos.is_animated()
                        || pos_sep
                            .as_ref()
                            .is_some_and(|(px, py)| px.is_animated() || py.is_animated())
                        || scale.is_animated()
                        || rot.is_animated()
                        || start_op.is_animated()
                        || end_op.is_animated()
                        || start_op.initial() < 99.99
                        || end_op.initial() < 99.99
                    {
                        return None;
                    }
                    let raw_c = copies_prop.initial().ceil().max(0.0);
                    if !raw_c.is_finite() || raw_c > MAX_NODES as f32 {
                        return None;
                    }
                    let count = raw_c as usize;
                    let off = offset_prop.initial();
                    let a = anchor.initial();
                    let p = match &pos_sep {
                        Some((px, py)) => [px.initial(), py.initial()],
                        None => pos.initial(),
                    };
                    let s = scale.initial();
                    let r = rot.initial();
                    let base = std::mem::take(&mut raw_geoms);
                    let mut repeated = Vec::with_capacity(base.len().saturating_mul(count));
                    for copy_idx in 0..count {
                        let k = copy_idx as f32 + off;
                        let sx = (s[0] * 0.01).d_powf(k) * 100.0;
                        let sy = (s[1] * 0.01).d_powf(k) * 100.0;
                        let mat = compose_lottie_matrix(
                            [p[0] * k + a[0], p[1] * k + a[1]],
                            r * k,
                            0.0,
                            0.0,
                            [sx, sy],
                            a,
                        );
                        for g in &base {
                            repeated.push(transform_lowered_geom(g.clone(), mat)?);
                        }
                    }
                    raw_geoms = repeated;
                }
                "tm" => {
                    let tm = TrimSpec {
                        start: parse_scalar_prop(item.get("s"), 0.0),
                        end: parse_scalar_prop(item.get("e"), 100.0),
                        offset: parse_scalar_prop(item.get("o"), 0.0),
                        individually: item.get("m").and_then(Value::as_i64) == Some(2),
                        geom_count: raw_geoms.len(),
                        subgroup_count: 0,
                        item_idx: usize::MAX,
                        ext_before_geoms: Vec::new(),
                        ext_after_geoms: Vec::new(),
                    };
                    if trim_static_zero_or_full_pct(&tm) == Some(TrimRegime::Full) {
                        continue;
                    }
                    let is_anim = tm.start.is_animated()
                        || tm.end.is_animated()
                        || tm.offset.is_animated();
                    if !tm.individually || !is_anim || tm.geom_count <= 1 {
                        inner_trims.push(tm);
                    } else if let Some(ref mut out_trims) = deferred_trims {
                        out_trims.push(tm);
                    } else {
                        return None;
                    }
                }
                _ => {}
            }
        }
        let any_anim_trim = inner_trims.iter().any(|tm| {
            tm.start.is_animated() || tm.end.is_animated() || tm.offset.is_animated()
        });
        if !inner_trims.is_empty() && !any_anim_trim {
            let mut tagged: Vec<(usize, LoweredGeom)> =
                raw_geoms.into_iter().enumerate().collect();
            for tm in &inner_trims {
                if trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Full) {
                    continue;
                }
                if trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Zero) {
                    tagged.retain(|(orig_j, _)| *orig_j >= tm.geom_count);
                    continue;
                }
                struct PreparedTrimGeom {
                    cmds: Vec<IrPathCmd>,
                    segs: Vec<PathSeg>,
                    my_len: f32,
                    is_closed: bool,
                }
                let mut total_len = 0.0_f32;
                let mut per_geom_prepared: Vec<Option<PreparedTrimGeom>> =
                    Vec::with_capacity(tagged.len());
                for (orig_j, g) in &tagged {
                    if *orig_j >= tm.geom_count {
                        per_geom_prepared.push(None);
                        continue;
                    }
                    if g.morph.is_some() || g.geom_anim.is_some() {
                        return None;
                    }
                    let mut cmds = Vec::new();
                    append_geom_as_path_cmds(&g.geom, &mut cmds);
                    if g.ccw {
                        cmds = reverse_path_cmds(&cmds);
                    }
                    let is_closed = cmds.iter().any(|c| matches!(c, IrPathCmd::Close));
                    let segs = collect_path_segs(&cmds);
                    let my_len: f32 = segs.iter().map(|s| s.len()).sum();
                    total_len += my_len;
                    per_geom_prepared.push(Some(PreparedTrimGeom {
                        cmds,
                        segs,
                        my_len,
                        is_closed,
                    }));
                }
                let mut cum_before = 0.0_f32;
                let mut next_tagged = Vec::with_capacity(tagged.len());
                for ((orig_j, g), prep) in tagged.into_iter().zip(per_geom_prepared) {
                    let Some(PreparedTrimGeom {
                        cmds,
                        segs,
                        my_len,
                        is_closed,
                    }) = prep
                    else {
                        next_tagged.push((orig_j, g));
                        continue;
                    };
                    let iv = if tm.individually {
                        let iv = eval_trim_intervals(
                            total_len,
                            cum_before,
                            my_len,
                            tm.start.initial(),
                            tm.end.initial(),
                            tm.offset.initial(),
                        );
                        cum_before += my_len;
                        iv
                    } else {
                        eval_trim_intervals(
                            my_len,
                            0.0,
                            my_len,
                            tm.start.initial(),
                            tm.end.initial(),
                            tm.offset.initial(),
                        )
                    };
                    for (piece, _) in trim_path_cmds_pieces(&cmds, &segs, my_len, is_closed, iv) {
                        if !piece.is_empty() {
                            next_tagged.push((
                                orig_j,
                                LoweredGeom {
                                    geom: IrGeom::Path(piece),
                                    morph: None,
                                    geom_anim: None,
                                    ccw: false,
                                },
                            ));
                        }
                    }
                }
                tagged = next_tagged;
            }
            raw_geoms = tagged.into_iter().map(|(_, g)| g).collect();
        }
        if raw_geoms.is_empty() {
            return Some(Vec::new());
        }
        let static_tf_opt = parse_static_full_opacity_tr(tr_val);
        if !any_anim_trim
            && let Some(static_tf) = static_tf_opt
        {
            let mut out = Vec::with_capacity(raw_geoms.len());
            for g in raw_geoms {
                out.push(transform_lowered_geom(g, static_tf)?);
            }
            return Some(out);
        }

        let (anchor, pos, pos_sep, scale, rot, skew, skew_axis) = if static_tf_opt.is_some() {
            (
                parse_vec2_prop(None, [0.0, 0.0]),
                parse_vec2_prop(None, [0.0, 0.0]),
                None,
                parse_vec2_prop(None, [100.0, 100.0]),
                parse_scalar_prop(None, 0.0),
                parse_scalar_prop(None, 0.0),
                parse_scalar_prop(None, 0.0),
            )
        } else {
            let ks = tr_val?;
            let anchor = parse_vec2_prop(ks.get("a"), [0.0, 0.0]);
            let (pos, pos_sep) = parse_position_prop(ks.get("p"));
            let scale = parse_vec2_prop(ks.get("s"), [100.0, 100.0]);
            let rot = parse_scalar_prop(ks.get("r").or_else(|| ks.get("rz")), 0.0);
            let skew = parse_scalar_prop(ks.get("sk"), 0.0);
            let skew_axis = parse_scalar_prop(ks.get("sa"), 0.0);
            (anchor, pos, pos_sep, scale, rot, skew, skew_axis)
        };

        let eval_tr = |lf: f32| -> [f32; 6] {
            if let Some(stf) = static_tf_opt {
                return stf;
            }
            let p = match &pos_sep {
                Some((px, py)) => [px.eval_at_frame(lf), py.eval_at_frame(lf)],
                None => pos.eval_at_frame(lf),
            };
            compose_lottie_matrix(
                p,
                rot.eval_at_frame(lf),
                skew.eval_at_frame(lf),
                skew_axis.eval_at_frame(lf),
                scale.eval_at_frame(lf),
                anchor.eval_at_frame(lf),
            )
        };

        let mut tr_kfs: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        for p in [&anchor, &pos, &scale] {
            if p.is_animated() {
                tr_kfs.push(p.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
            }
        }
        if let Some((px, py)) = &pos_sep {
            if px.is_animated() {
                tr_kfs.push(px.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
            }
            if py.is_animated() {
                tr_kfs.push(py.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
            }
        }
        for s in [&rot, &skew, &skew_axis] {
            if s.is_animated() {
                tr_kfs.push(s.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
            }
        }

        let mut out = Vec::with_capacity(raw_geoms.len());
        for (j, g) in raw_geoms.into_iter().enumerate() {
            let geom_anim_trim = if any_anim_trim {
                compose_effective_trim(&inner_trims, j)
            } else {
                None
            };
            if let Some(ref tm_cow) = geom_anim_trim
                && trim_static_zero_or_full_pct(tm_cow) == Some(TrimRegime::Zero)
            {
                continue;
            }
            let geom_has_trim = geom_anim_trim
                .as_ref()
                .is_some_and(|tm| trim_static_zero_or_full_pct(tm) != Some(TrimRegime::Full));
            if !geom_has_trim
                && let Some(stf) = static_tf_opt
            {
                out.push(transform_lowered_geom(g, stf)?);
                continue;
            }
            let mut kf_lists = tr_kfs.clone();
            if let Some(kfs) = &g.morph {
                kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
            }
            if let Some(ga) = &g.geom_anim {
                ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
            }
            if geom_has_trim
                && let Some(ref tm_cow) = geom_anim_trim
            {
                for sp in [&tm_cow.start, &tm_cow.end, &tm_cow.offset] {
                    if sp.is_animated() {
                        kf_lists.push(sp.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                    }
                }
            }
            let refs: Vec<&[(f32, IrSegEasing)]> = kf_lists.iter().map(Vec::as_slice).collect();
            let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);
            if geom_has_trim {
                let tm = geom_anim_trim.as_deref()?;
                let mut raw_knot_cubics: Vec<(f32, IrSegEasing, [f32; 2], Vec<[f32; 6]>)> =
                    Vec::with_capacity(knots.len());
                let mut max_cubics = 0usize;
                for knot in &knots {
                    let lf = knot.local_frame;
                    let mut cmds = Vec::new();
                    if let Some(kfs) = &g.morph {
                        if let Some(c) = eval_morphed_path_cmds(kfs, lf) {
                            cmds.extend(c);
                        }
                    } else if let Some(ga) = &g.geom_anim {
                        ga.append_fixed_topology_cmds(lf, &mut cmds);
                    } else {
                        append_geom_as_path_cmds(&g.geom, &mut cmds);
                    }
                    if g.ccw {
                        cmds = reverse_path_cmds(&cmds);
                    }
                    let is_closed = cmds.iter().any(|c| matches!(c, IrPathCmd::Close));
                    let segs = collect_path_segs(&cmds);
                    let my_len: f32 = segs.iter().map(|s| s.len()).sum();
                    let iv = eval_trim_intervals(
                        my_len,
                        0.0,
                        my_len,
                        tm.start.eval_at_frame(lf),
                        tm.end.eval_at_frame(lf),
                        tm.offset.eval_at_frame(lf),
                    );
                    let pieces = trim_path_cmds_pieces(&cmds, &segs, my_len, is_closed, iv);
                    if pieces.len() != 1 {
                        return None;
                    }
                    let tcmds = transform_path_cmds(&pieces[0].0, eval_tr(lf));
                    let (start_pt, cubics) = single_subpath_to_cubics(&tcmds)?;
                    max_cubics = max_cubics.max(cubics.len());
                    raw_knot_cubics.push((
                        lf,
                        if knot.is_pre_jump {
                            IrSegEasing::Discrete
                        } else {
                            IrSegEasing::Linear
                        },
                        start_pt,
                        cubics,
                    ));
                }
                if max_cubics == 0 || max_cubics + 1 > MAX_CMDS {
                    return None;
                }
                let mut morph_kfs: Vec<Kf<Vec<IrPathCmd>>> =
                    Vec::with_capacity(raw_knot_cubics.len());
                for (lf, easing, start_pt, mut cubics) in raw_knot_cubics {
                    let end_pt = cubics
                        .last()
                        .map(|c| [c[4], c[5]])
                        .unwrap_or(start_pt);
                    while cubics.len() < max_cubics {
                        cubics.push([
                            end_pt[0], end_pt[1], end_pt[0], end_pt[1], end_pt[0], end_pt[1],
                        ]);
                    }
                    let mut padded = Vec::with_capacity(max_cubics + 1);
                    padded.push(IrPathCmd::MoveTo(start_pt[0], start_pt[1]));
                    for c in cubics {
                        padded.push(IrPathCmd::CubicTo(c[0], c[1], c[2], c[3], c[4], c[5]));
                    }
                    morph_kfs.push(Kf {
                        frame: lf,
                        value: padded,
                        easing,
                    });
                }
                let init_cmds = morph_kfs.first()?.value.clone();
                out.push(LoweredGeom {
                    geom: IrGeom::Path(init_cmds),
                    morph: Some(morph_kfs),
                    geom_anim: None,
                    ccw: false,
                });
                continue;
            }
            let mut morph_kfs: Vec<Kf<Vec<IrPathCmd>>> = Vec::with_capacity(knots.len());
            let mut expected_len: Option<usize> = None;
            for knot in &knots {
                let lf = knot.local_frame;
                let mut cmds = Vec::new();
                if let Some(kfs) = &g.morph {
                    if let Some(c) = eval_morphed_path_cmds(kfs, lf) {
                        cmds.extend(c);
                    }
                } else if let Some(ga) = &g.geom_anim {
                    ga.append_fixed_topology_cmds(lf, &mut cmds);
                } else {
                    append_geom_as_path_cmds(&g.geom, &mut cmds);
                }
                let tcmds = transform_path_cmds(&cmds, eval_tr(lf));
                if tcmds.len() > MAX_CMDS {
                    return None;
                }
                if let Some(exp) = expected_len {
                    if tcmds.len() != exp {
                        return None;
                    }
                } else {
                    expected_len = Some(tcmds.len());
                }
                morph_kfs.push(Kf {
                    frame: lf,
                    value: tcmds,
                    easing: if knot.is_pre_jump {
                        IrSegEasing::Discrete
                    } else {
                        IrSegEasing::Linear
                    },
                });
            }
            let init_cmds = morph_kfs.first()?.value.clone();
            out.push(LoweredGeom {
                geom: IrGeom::Path(init_cmds),
                morph: Some(morph_kfs),
                geom_anim: None,
                ccw: g.ccw,
            });
        }
        Some(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_subgroup_with_outer_paint(
        &mut self,
        sub_items: &[Value],
        tr_val: Option<&Value>,
        paint: &PaintSpec,
        outer_trim: Option<&TrimSpec>,
        time_offset: f32,
        time_stretch: f32,
        depth: u8,
    ) -> Option<TreeNode> {
        if depth > MAX_TREE_DEPTH {
            return None;
        }
        // For outer strokes or user-space gradient fills over a subgroup (including non-unit
        // opacity or animated multi-path `m: 2` trims), flatten the subgroup's geometry into world
        // space so stroke widths stay unscaled and gradient coordinates stay in outer space, then
        // wrap in an identity-transform group carrying only the subgroup's opacity.
        fn items_have_repeater(items: &[Value]) -> bool {
            items.iter().any(|it| {
                if it.get("hd").and_then(Value::as_bool) == Some(true) {
                    return false;
                }
                match it.get("ty").and_then(Value::as_str) {
                    Some("rp") => true,
                    Some("gr") => it
                        .get("it")
                        .and_then(Value::as_array)
                        .is_some_and(|sub| items_have_repeater(sub)),
                    _ => false,
                }
            })
        }
        let flattened_for_outer = if matches!(
            paint,
            PaintSpec::Stroke { .. } | PaintSpec::GradStroke { .. } | PaintSpec::GradFill { .. }
        ) || items_have_repeater(sub_items)
        {
            if let Some(flat_geoms) = self.flatten_animated_subgroup_geoms_inner(
                sub_items,
                tr_val,
                time_offset,
                time_stretch,
                depth + 1,
                true,
                None,
            ) {
                Some((flat_geoms, Vec::new()))
            } else {
                let mut deferred = Vec::new();
                self.flatten_animated_subgroup_geoms_inner(
                    sub_items,
                    tr_val,
                    time_offset,
                    time_stretch,
                    depth + 1,
                    true,
                    Some(&mut deferred),
                )
                .map(|flat_geoms| (flat_geoms, deferred))
            }
        } else {
            None
        };
        if let Some((flat_geoms, mut flat_trims)) = flattened_for_outer {
            if let Some(ot) = outer_trim
                && trim_static_zero_or_full_pct(ot) != Some(TrimRegime::Full)
            {
                let mut projected = ot.clone();
                projected.geom_count = flat_geoms.len();
                projected.subgroup_count = 0;
                flat_trims.push(projected);
            }
            let mut children = Vec::new();
            self.paint_scope_geoms(
                paint,
                &flat_geoms,
                &flat_geoms,
                &flat_trims,
                time_offset,
                time_stretch,
                &mut children,
            );
            if children.is_empty() {
                return None;
            }
            let gid = self.alloc_prov_id();
            let op_prop = parse_scalar_prop(tr_val.and_then(|ks| ks.get("o")), 100.0);
            if let Some(tr) = self.build_scalar_track(
                gid,
                IrChannel::Opacity,
                &op_prop,
                0.01,
                time_offset,
                time_stretch,
            ) {
                self.tracks.push(tr);
            }
            return Some(TreeNode {
                prov_id: gid,
                kind: TreeKind::Group {
                    transform: IDENTITY_TRANSFORM,
                    opacity: (op_prop.initial() * 0.01).clamp(0.0, 1.0),
                    visible: true,
                    clip_id: None,
                    mask_id: None,
                    children,
                },
            });
        }
        let mut sub_geoms: Vec<LoweredGeom> = Vec::new();
        let mut sub_groups: Vec<(&[Value], Option<&Value>)> = Vec::new();
        let mut sub_trims: Vec<TrimSpec> = Vec::new();
        let mut sub_repeaters: Vec<&Value> = Vec::new();
        for item in sub_items {
            if item.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(ty) = item.get("ty").and_then(Value::as_str) else {
                continue;
            };
            match ty {
                "gr" => {
                    if let Some(nested) = item.get("it").and_then(Value::as_array) {
                        let nested_tr = nested
                            .iter()
                            .find(|it| it.get("ty").and_then(Value::as_str) == Some("tr"));
                        sub_groups.push((nested.as_slice(), nested_tr));
                    }
                }
                "sh" | "rc" | "el" | "sr" => {
                    if let Some(g) = parse_shape_geom_item(ty, item) {
                        sub_geoms.push(g);
                    }
                }
                "rp" => {
                    sub_repeaters.push(item);
                }
                "tm" => {
                    sub_trims.push(TrimSpec {
                        start: parse_scalar_prop(item.get("s"), 0.0),
                        end: parse_scalar_prop(item.get("e"), 100.0),
                        offset: parse_scalar_prop(item.get("o"), 0.0),
                        individually: item.get("m").and_then(Value::as_i64) == Some(2),
                        geom_count: sub_geoms.len(),
                        subgroup_count: sub_groups.len(),
                        item_idx: usize::MAX,
                        ext_before_geoms: Vec::new(),
                        ext_after_geoms: Vec::new(),
                    });
                }
                _ => {}
            }
        }
        if let Some(ot) = outer_trim
            && trim_static_zero_or_full_pct(ot) != Some(TrimRegime::Full)
        {
            let mut projected = ot.clone();
            projected.geom_count = sub_geoms.len();
            projected.subgroup_count = sub_groups.len();
            sub_trims.push(projected);
        }

        let mut children = Vec::new();
        self.paint_scope_geoms(
            paint,
            &sub_geoms,
            &sub_geoms,
            &sub_trims,
            time_offset,
            time_stretch,
            &mut children,
        );
        for (sg_idx, &(nested_items, nested_tr)) in sub_groups.iter().enumerate().rev() {
            let nested_trim_cow =
                compose_effective_trim_for_pred(&sub_trims, |tm| sg_idx < tm.subgroup_count);
            let nested_trim = nested_trim_cow.as_deref().or(outer_trim);
            if let Some(node) = self.lower_subgroup_with_outer_paint(
                nested_items,
                nested_tr,
                paint,
                nested_trim,
                time_offset,
                time_stretch,
                depth + 1,
            ) {
                children.push(node);
            }
        }
        if !sub_repeaters.is_empty() && !children.is_empty() {
            fn clone_rep_subtree(
                node: &TreeNode,
                src_tracks: &[IrTrack],
                extra_tracks: &mut Vec<IrTrack>,
                next_id: &mut impl FnMut() -> u32,
            ) -> TreeNode {
                let prov_id = next_id();
                for tr in src_tracks {
                    if tr.target_node == node.prov_id {
                        let mut c = tr.clone();
                        c.target_node = prov_id;
                        extra_tracks.push(c);
                    }
                }
                let kind = match &node.kind {
                    TreeKind::Shape(s) => TreeKind::Shape(s.clone()),
                    TreeKind::Group {
                        transform,
                        opacity,
                        visible,
                        clip_id,
                        mask_id,
                        children,
                    } => TreeKind::Group {
                        transform: *transform,
                        opacity: *opacity,
                        visible: *visible,
                        clip_id: *clip_id,
                        mask_id: *mask_id,
                        children: children
                            .iter()
                            .map(|c| clone_rep_subtree(c, src_tracks, extra_tracks, next_id))
                            .collect(),
                    },
                };
                TreeNode { prov_id, kind }
            }
            for rp in sub_repeaters {
                let copies_prop = parse_scalar_prop(rp.get("c"), 1.0);
                let offset_prop = parse_scalar_prop(rp.get("o"), 0.0);
                let composite = rp.get("m").and_then(Value::as_i64).unwrap_or(1);
                let tr = rp.get("tr");
                let anchor = parse_vec2_prop(tr.and_then(|t| t.get("a")), [0.0, 0.0]);
                let (pos, pos_sep) = parse_position_prop(tr.and_then(|t| t.get("p")));
                let scale = parse_vec2_prop(tr.and_then(|t| t.get("s")), [100.0, 100.0]);
                let rot = parse_scalar_prop(
                    tr.and_then(|t| t.get("r").or_else(|| t.get("rz"))),
                    0.0,
                );
                let start_op = parse_scalar_prop(tr.and_then(|t| t.get("so")), 100.0);
                let end_op = parse_scalar_prop(tr.and_then(|t| t.get("eo")), 100.0);
                let count = copies_prop.initial().ceil().clamp(0.0, MAX_NODES as f32) as usize;
                let off = offset_prop.initial();
                let a = anchor.initial();
                let p = match &pos_sep {
                    Some((px, py)) => [px.initial(), py.initial()],
                    None => pos.initial(),
                };
                let s = scale.initial();
                let r = rot.initial();
                let so = start_op.initial();
                let eo = end_op.initial();
                let base_children = std::mem::take(&mut children);
                let mut repeated = Vec::with_capacity(count);
                let order: Vec<usize> = if composite == 2 {
                    (0..count).collect()
                } else {
                    (0..count).rev().collect()
                };
                for (emit_i, copy_idx) in order.into_iter().enumerate() {
                    let k = copy_idx as f32 + off;
                    let sx = (s[0] * 0.01).d_powf(k) * 100.0;
                    let sy = (s[1] * 0.01).d_powf(k) * 100.0;
                    let mat = compose_lottie_matrix(
                        [p[0] * k + a[0], p[1] * k + a[1]],
                        r * k,
                        0.0,
                        0.0,
                        [sx, sy],
                        a,
                    );
                    let op_pct = if count <= 1 {
                        so
                    } else {
                        let frac = copy_idx as f32 / (count - 1) as f32;
                        so + (eo - so) * frac
                    };
                    let copy_nodes = if emit_i == 0 {
                        base_children.clone()
                    } else {
                        let mut next_prov = self.next_prov_id;
                        let mut alloc_id = || {
                            let id = next_prov;
                            next_prov = next_prov.saturating_add(1);
                            id
                        };
                        let mut extra_tracks = Vec::new();
                        let cloned: Vec<TreeNode> = base_children
                            .iter()
                            .map(|n| {
                                clone_rep_subtree(n, &self.tracks, &mut extra_tracks, &mut alloc_id)
                            })
                            .collect();
                        self.next_prov_id = next_prov;
                        self.tracks.extend(extra_tracks);
                        cloned
                    };
                    let gid = self.alloc_prov_id();
                    repeated.push(TreeNode {
                        prov_id: gid,
                        kind: TreeKind::Group {
                            transform: mat,
                            opacity: (op_pct * 0.01).clamp(0.0, 1.0),
                            visible: true,
                            clip_id: None,
                            mask_id: None,
                            children: copy_nodes,
                        },
                    });
                }
                children = repeated;
            }
        }
        if children.is_empty() {
            return None;
        }
        let gid = self.alloc_prov_id();
        let (transform, opacity) =
            self.lower_transform(gid, tr_val, time_offset, time_stretch, true);
        Some(TreeNode {
            prov_id: gid,
            kind: TreeKind::Group {
                transform,
                opacity,
                visible: true,
                clip_id: None,
                mask_id: None,
                children,
            },
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_scope_geoms(
        &mut self,
        paint: &PaintSpec,
        scope_geoms: &[LoweredGeom],
        geoms: &[LoweredGeom],
        trims: &[TrimSpec],
        time_offset: f32,
        time_stretch: f32,
        out: &mut Vec<TreeNode>,
    ) {
        if scope_geoms.is_empty() {
            return;
        }
        let is_fill = matches!(paint, PaintSpec::Fill { .. } | PaintSpec::GradFill { .. });
        let has_active_fill_trim = is_fill
            && scope_geoms.iter().enumerate().any(|(j, _)| {
                compose_effective_trim(trims, j)
                    .is_some_and(|tm| trim_static_zero_or_full_pct(&tm) != Some(TrimRegime::Full))
            });
        if has_active_fill_trim {
            let sid = self.alloc_prov_id();
            let mut shape = IrShape {
                geom: IrGeom::Path(Vec::new()),
                fill: IrPaint::None,
                fill_opacity: 1.0,
                fill_rule_evenodd: false,
                stroke: IrPaint::None,
                stroke_opacity: 1.0,
                stroke_width: 0.0,
                stroke_linecap: IrLineCap::Butt,
                stroke_linejoin: IrLineJoin::Miter,
                stroke_miterlimit: 4.0,
                stroke_dasharray: Vec::new(),
                stroke_dashoffset: 0.0,
                paint_order_stroke_first: false,
                transform: IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: None,
            };
            match paint {
                PaintSpec::Fill {
                    color,
                    opacity,
                    even_odd,
                } => {
                    shape.fill = IrPaint::Solid(color.initial());
                    shape.fill_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.fill_rule_evenodd = *even_odd;
                    if let Some(tr) = self.build_color_track(
                        sid,
                        IrChannel::FillColor,
                        color,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::FillOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                }
                PaintSpec::GradFill {
                    grad_id,
                    opacity,
                    even_odd,
                } => {
                    shape.fill = IrPaint::Gradient(*grad_id);
                    shape.fill_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.fill_rule_evenodd = *even_odd;
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::FillOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                }
                _ => {}
            }
            self.apply_trim_to_fill(
                sid,
                &mut shape,
                scope_geoms,
                0,
                geoms,
                trims,
                time_offset,
                time_stretch,
            );
            out.push(TreeNode {
                prov_id: sid,
                kind: TreeKind::Shape(shape),
            });
            return;
        }
        let merged_fill = if is_fill && scope_geoms.len() > 1 {
            self.build_compound_fill_geom(scope_geoms, time_offset, time_stretch)
        } else {
            None
        };
        let merged_holder = merged_fill.as_ref().map(|(geom, _)| LoweredGeom {
            geom: geom.clone(),
            morph: None,
            geom_anim: None,
            ccw: false,
        });
        let merged_morph_track = merged_fill.and_then(|(_, kfs)| kfs);
        let geom_slice: &[LoweredGeom] = match &merged_holder {
            Some(merged) => std::slice::from_ref(merged),
            None => scope_geoms,
        };

        for (geom_idx, geom) in geom_slice.iter().enumerate() {
            let active_static_m1: Vec<&TrimSpec> = if !is_fill
                && geom.morph.is_none()
                && geom.geom_anim.is_none()
                && trims.iter().all(|tm| {
                    geom_idx >= tm.geom_count
                        || trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Full)
                        || (!tm.individually
                            && !tm.start.is_animated()
                            && !tm.end.is_animated()
                            && !tm.offset.is_animated())
                }) {
                trims
                    .iter()
                    .filter(|tm| {
                        geom_idx < tm.geom_count
                            && trim_static_zero_or_full_pct(tm) != Some(TrimRegime::Full)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let pretrimmed_cmds = if active_static_m1.len() >= 2 {
                apply_sequential_static_trims(&geom.geom, geom.ccw, &active_static_m1)
            } else {
                None
            };
            if let Some(ref cmds) = pretrimmed_cmds
                && cmds.is_empty()
            {
                continue;
            }
            let trim_cow = if pretrimmed_cmds.is_some() {
                None
            } else {
                compose_effective_trim(trims, geom_idx)
            };
            let trim = trim_cow.as_deref();
            let sid = self.alloc_prov_id();
            let mut shape = IrShape {
                geom: match pretrimmed_cmds {
                    Some(cmds) => IrGeom::Path(cmds),
                    None => geom.geom.clone(),
                },
                fill: IrPaint::None,
                fill_opacity: 1.0,
                fill_rule_evenodd: false,
                stroke: IrPaint::None,
                stroke_opacity: 1.0,
                stroke_width: 0.0,
                stroke_linecap: IrLineCap::Butt,
                stroke_linejoin: IrLineJoin::Miter,
                stroke_miterlimit: 4.0,
                stroke_dasharray: Vec::new(),
                stroke_dashoffset: 0.0,
                paint_order_stroke_first: false,
                transform: IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: None,
            };

            let dashed_stroke_geom_trim = matches!(
                paint,
                PaintSpec::Stroke { dasharray, .. } | PaintSpec::GradStroke { dasharray, .. }
                    if !dasharray.is_empty()
            ) && trim
                .is_some_and(|tm| trim_static_zero_or_full_pct(tm) != Some(TrimRegime::Full));

            let needs_oriented_path = !is_fill
                && !dashed_stroke_geom_trim
                && trim.is_some()
                && (geom.ccw
                    || matches!(geom.geom, IrGeom::Ellipse { .. } | IrGeom::Rect { .. }));
            let mut oriented_morph: Option<Vec<Kf<Vec<IrPathCmd>>>> = None;
            let mut emitted_oriented_anim = false;

            if needs_oriented_path {
                if let Some(morph_kfs) = &geom.morph {
                    if geom.ccw {
                        let rev_kfs: Vec<Kf<Vec<IrPathCmd>>> = morph_kfs
                            .iter()
                            .map(|kf| Kf {
                                frame: kf.frame,
                                value: reverse_path_cmds(&kf.value),
                                easing: kf.easing,
                            })
                            .collect();
                        if let Some(first) = rev_kfs.first()
                            && first.value.len() <= MAX_CMDS
                        {
                            shape.geom = IrGeom::Path(first.value.clone());
                            oriented_morph = Some(rev_kfs);
                        }
                    }
                } else if let Some(ga) = &geom.geom_anim {
                    let trim_allows_exact = trim.is_none_or(|tm| {
                        (!tm.individually || tm.geom_count.min(geoms.len()) <= 1)
                            && (ga.has_constant_perimeter()
                                || (!(tm.start.is_animated()
                                    || tm.end.is_animated()
                                    || tm.offset.is_animated())
                                    && (trim_static_zero_or_full_pct(tm).is_some()
                                        || ga.exact_partial_trim_perimeter_kfs(tm).is_some())))
                    });
                    if let Some((init_geom, window_kfs)) = self.build_oriented_geom_anim(
                        ga,
                        geom.ccw,
                        trim_allows_exact,
                        time_offset,
                        time_stretch,
                    ) {
                        shape.geom = init_geom;
                        if let Some(kfs) = window_kfs
                            && let Some(tr) = finalize_track(
                                sid,
                                IrChannel::PathMorph,
                                self.comp_timing(),
                                kfs,
                            )
                        {
                            self.tracks.push(tr);
                        }
                        emitted_oriented_anim = true;
                    }
                } else {
                    let mut cmds = Vec::new();
                    append_geom_as_path_cmds(&geom.geom, &mut cmds);
                    if geom.ccw {
                        cmds = reverse_path_cmds(&cmds);
                    }
                    if !cmds.is_empty() && cmds.len() <= MAX_CMDS {
                        shape.geom = IrGeom::Path(cmds);
                    }
                }
            }

            let active_morph = oriented_morph.as_deref().or(geom.morph.as_deref());
            if !dashed_stroke_geom_trim {
                if let Some(window_kfs) = merged_morph_track.as_ref() {
                    if let Some(tr) = finalize_track(
                        sid,
                        IrChannel::PathMorph,
                        self.comp_timing(),
                        window_kfs.clone(),
                    ) {
                        self.tracks.push(tr);
                    }
                } else if let Some(morph_kfs) = active_morph
                    && let Some(tr) = self.build_path_morph_track(
                        sid,
                        morph_kfs,
                        time_offset,
                        time_stretch,
                    )
                {
                    self.tracks.push(tr);
                }
                if !emitted_oriented_anim
                    && let Some(ga) = &geom.geom_anim
                {
                    self.emit_geom_anim_tracks(sid, ga, time_offset, time_stretch);
                }
            }

            match paint {
                PaintSpec::Fill {
                    color,
                    opacity,
                    even_odd,
                } => {
                    shape.fill = IrPaint::Solid(color.initial());
                    shape.fill_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.fill_rule_evenodd = *even_odd;
                    if let Some(tr) = self.build_color_track(
                        sid,
                        IrChannel::FillColor,
                        color,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::FillOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                }
                PaintSpec::GradFill {
                    grad_id,
                    opacity,
                    even_odd,
                } => {
                    shape.fill = IrPaint::Gradient(*grad_id);
                    shape.fill_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.fill_rule_evenodd = *even_odd;
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::FillOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                }
                PaintSpec::Stroke {
                    color,
                    opacity,
                    width,
                    cap,
                    join,
                    miter_limit,
                    dasharray,
                    dashoffset,
                } => {
                    shape.stroke = IrPaint::Solid(color.initial());
                    shape.stroke_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.stroke_width = width.initial().max(0.0);
                    shape.stroke_linecap = *cap;
                    shape.stroke_linejoin = *join;
                    shape.stroke_miterlimit = *miter_limit;
                    shape.stroke_dasharray = dasharray
                        .iter()
                        .map(|p| p.initial().max(0.0))
                        .collect();
                    shape.stroke_dashoffset = dashoffset.initial();

                    if let Some(tr) = self.build_color_track(
                        sid,
                        IrChannel::StrokeColor,
                        color,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::StrokeOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::StrokeWidth,
                        width,
                        1.0,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                    self.emit_stroke_dash_tracks(
                        sid,
                        dasharray,
                        dashoffset,
                        trim,
                        time_offset,
                        time_stretch,
                    );
                    if let Some(tm) = trim {
                        if dashed_stroke_geom_trim {
                            // Trim path geometry directly so the authored stroke dasharray is preserved.
                            self.apply_trim_to_fill(
                                sid,
                                &mut shape,
                                std::slice::from_ref(geom),
                                geom_idx,
                                geoms,
                                std::slice::from_ref(tm),
                                time_offset,
                                time_stretch,
                            );
                        } else {
                            let m2_scope = if tm.individually {
                                Some((&geoms[..tm.geom_count.min(geoms.len())], geom_idx))
                            } else {
                                None
                            };
                            self.apply_trim_path(
                                sid,
                                &mut shape,
                                active_morph,
                                geom.geom_anim.as_ref(),
                                tm,
                                m2_scope,
                                time_offset,
                                time_stretch,
                            );
                        }
                    }
                }
                PaintSpec::GradStroke {
                    grad_id,
                    opacity,
                    width,
                    cap,
                    join,
                    miter_limit,
                    dasharray,
                    dashoffset,
                } => {
                    shape.stroke = IrPaint::Gradient(*grad_id);
                    shape.stroke_opacity = (opacity.initial() * 0.01).clamp(0.0, 1.0);
                    shape.stroke_width = width.initial().max(0.0);
                    shape.stroke_linecap = *cap;
                    shape.stroke_linejoin = *join;
                    shape.stroke_miterlimit = *miter_limit;
                    shape.stroke_dasharray = dasharray
                        .iter()
                        .map(|p| p.initial().max(0.0))
                        .collect();
                    shape.stroke_dashoffset = dashoffset.initial();
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::StrokeOpacity,
                        opacity,
                        0.01,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) = self.build_scalar_track(
                        sid,
                        IrChannel::StrokeWidth,
                        width,
                        1.0,
                        time_offset,
                        time_stretch,
                    ) {
                        self.tracks.push(tr);
                    }
                    self.emit_stroke_dash_tracks(
                        sid,
                        dasharray,
                        dashoffset,
                        trim,
                        time_offset,
                        time_stretch,
                    );
                    if let Some(tm) = trim {
                        if dashed_stroke_geom_trim {
                            // Trim path geometry directly so the authored stroke dasharray is preserved.
                            self.apply_trim_to_fill(
                                sid,
                                &mut shape,
                                std::slice::from_ref(geom),
                                geom_idx,
                                geoms,
                                std::slice::from_ref(tm),
                                time_offset,
                                time_stretch,
                            );
                        } else {
                            let m2_scope = if tm.individually {
                                Some((&geoms[..tm.geom_count.min(geoms.len())], geom_idx))
                            } else {
                                None
                            };
                            self.apply_trim_path(
                                sid,
                                &mut shape,
                                active_morph,
                                geom.geom_anim.as_ref(),
                                tm,
                                m2_scope,
                                time_offset,
                                time_stretch,
                            );
                        }
                    }
                }
            }

            out.push(TreeNode {
                prov_id: sid,
                kind: TreeKind::Shape(shape),
            });
        }
    }

    fn emit_stroke_dash_tracks(
        &mut self,
        sid: u32,
        dasharray: &[ScalarProp],
        dashoffset: &ScalarProp,
        trim: Option<&TrimSpec>,
        time_offset: f32,
        time_stretch: f32,
    ) {
        if dasharray.is_empty()
            && !trim.is_none_or(|tm| trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Full))
        {
            return;
        }
        if let Some(tr) = self.build_scalar_track(
            sid,
            IrChannel::StrokeDashoffset,
            dashoffset,
            1.0,
            time_offset,
            time_stretch,
        ) {
            self.tracks.push(tr);
        }
        if !dasharray.iter().any(ScalarProp::is_animated) || self.duration <= 1e-4 {
            return;
        }
        let mut lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::with_capacity(dasharray.len());
        for prop in dasharray {
            if prop.is_animated() {
                let mut pairs: Vec<(f32, IrSegEasing)> = prop
                    .keyframes
                    .iter()
                    .map(|k| (k.frame, k.easing))
                    .collect();
                append_scalar_zero_crossing_knots(&prop.keyframes, &mut pairs);
                lists.push(pairs);
            }
        }
        let refs: Vec<&[(f32, IrSegEasing)]> = lists.iter().map(Vec::as_slice).collect();
        let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);
        let mut kfs: Vec<IrKeyframe> = Vec::with_capacity(knots.len());
        for knot in &knots {
            let vals: Vec<f32> = dasharray
                .iter()
                .map(|p| p.eval_at_frame(knot.local_frame).max(0.0))
                .collect();
            let easing = if knot.is_pre_jump {
                IrSegEasing::Discrete
            } else {
                IrSegEasing::Linear
            };
            let prev_disc = kfs
                .last()
                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
            kfs.push(IrKeyframe {
                time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                value: IrTrackValue::FloatList(vals),
                easing,
            });
        }
        if let Some(tr) =
            finalize_track(sid, IrChannel::StrokeDasharray, self.comp_timing(), kfs)
        {
            self.tracks.push(tr);
        }
    }

    fn build_clamped_nonneg_scalar_kfs(
        &self,
        kfs: &[Kf<f32>],
        time_offset: f32,
        time_stretch: f32,
        map: impl Fn(f32) -> f32,
    ) -> Vec<IrKeyframe> {
        if scalar_kfs_stay_in_range(kfs, 0.0, f32::INFINITY) {
            return self.clip_keyframes_to_window(
                kfs,
                time_offset,
                time_stretch,
                |a, b, t| a + (b - a) * t,
                |v| IrTrackValue::Scalar(map(v.max(0.0))),
            );
        }
        let mut pairs: Vec<(f32, IrSegEasing)> = kfs.iter().map(|k| (k.frame, k.easing)).collect();
        append_scalar_zero_crossing_knots(kfs, &mut pairs);
        let knots = self.collect_sample_knots(&[&pairs], time_offset, time_stretch, true);
        let prop = ScalarProp {
            static_val: kfs.first().map(|k| k.value).unwrap_or(0.0),
            keyframes: kfs.to_vec(),
        };
        let mut out = Vec::with_capacity(knots.len());
        for knot in &knots {
            let val = map(prop.eval_at_frame(knot.local_frame).max(0.0));
            let easing = if knot.is_pre_jump {
                IrSegEasing::Discrete
            } else {
                IrSegEasing::Linear
            };
            let prev_disc = out
                .last()
                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
            out.push(IrKeyframe {
                time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                value: IrTrackValue::Scalar(val),
                easing,
            });
        }
        out
    }

    fn build_oriented_geom_anim(
        &self,
        ga: &GeomAnim,
        ccw: bool,
        allow_exact: bool,
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<(IrGeom, Option<Vec<IrKeyframe>>)> {
        let orient = |mut cmds: Vec<IrPathCmd>| -> Option<Vec<IrPathCmd>> {
            if ccw {
                cmds = reverse_path_cmds(&cmds);
            }
            (cmds.len() <= MAX_CMDS).then_some(cmds)
        };
        if self.duration <= 1e-4 {
            let mut cmds = Vec::new();
            ga.append_fixed_topology_cmds(self.comp_ip, &mut cmds);
            return Some((IrGeom::Path(orient(cmds)?), None));
        }

        // Exact single-property fast path: when only one linear parameter animates (and radius/size
        // stays within geometric bounds, and Trim Path perimeter stays synchronized), every path
        // vertex/control point is affine in that parameter, so `clip_keyframes_to_window` preserves
        // exact source CubicBezier/Steps/Discrete easings.
        let build_exact_kfs = |path_kfs: Vec<Kf<Vec<IrPathCmd>>>| -> Option<(IrGeom, Option<Vec<IrKeyframe>>)> {
            let init = path_kfs.first()?.value.clone();
            let clipped = self.clip_keyframes_to_window(
                &path_kfs,
                time_offset,
                time_stretch,
                |a, b, t| lerp_path_cmds(a, b, t),
                |v| IrTrackValue::PathCmds(v.clone()),
            );
            Some((IrGeom::Path(init), Some(clipped)))
        };
        if allow_exact {
            match ga {
                GeomAnim::Ellipse { p, s } => {
                    if p.is_animated()
                        && !s.is_animated()
                        && !p.has_split_easing()
                        && !p.has_spatial()
                    {
                        let [w0, h0] = s.initial();
                        let rx = (w0 * 0.5).max(0.0);
                        let ry = (h0 * 0.5).max(0.0);
                        let mut path_kfs = Vec::with_capacity(p.keyframes.len());
                        for kf in &p.keyframes {
                            let mut cmds = Vec::new();
                            append_ellipse_cmds(kf.value[0], kf.value[1], rx, ry, &mut cmds);
                            path_kfs.push(Kf {
                                frame: kf.frame,
                                value: orient(cmds)?,
                                easing: kf.easing,
                            });
                        }
                        return build_exact_kfs(path_kfs);
                    }
                    if s.is_animated()
                        && !p.is_animated()
                        && !s.has_split_easing()
                        && !s.has_spatial()
                        && vec2_kfs_stay_in_min(&s.keyframes, 0.0)
                    {
                        let [cx0, cy0] = p.initial();
                        let mut path_kfs = Vec::with_capacity(s.keyframes.len());
                        for kf in &s.keyframes {
                            let mut cmds = Vec::new();
                            append_ellipse_cmds(
                                cx0,
                                cy0,
                                kf.value[0] * 0.5,
                                kf.value[1] * 0.5,
                                &mut cmds,
                            );
                            path_kfs.push(Kf {
                                frame: kf.frame,
                                value: orient(cmds)?,
                                easing: kf.easing,
                            });
                        }
                        return build_exact_kfs(path_kfs);
                    }
                }
                GeomAnim::Rect { p, s, r } => {
                    if p.is_animated()
                        && !s.is_animated()
                        && !r.is_animated()
                        && !p.has_split_easing()
                        && !p.has_spatial()
                    {
                        let [w0, h0] = s.initial();
                        let w = w0.max(0.0);
                        let h = h0.max(0.0);
                        let rad = r.initial().clamp(0.0, (w.min(h) * 0.5).max(0.0));
                        let mut path_kfs = Vec::with_capacity(p.keyframes.len());
                        for kf in &p.keyframes {
                            let mut cmds = Vec::new();
                            append_fixed_topology_rect_cmds(
                                kf.value[0] - w * 0.5,
                                kf.value[1] - h * 0.5,
                                w,
                                h,
                                rad,
                                &mut cmds,
                            );
                            path_kfs.push(Kf {
                                frame: kf.frame,
                                value: orient(cmds)?,
                                easing: kf.easing,
                            });
                        }
                        return build_exact_kfs(path_kfs);
                    }
                    if s.is_animated()
                        && !p.is_animated()
                        && !r.is_animated()
                        && !s.has_split_easing()
                        && !s.has_spatial()
                        && r.initial() >= 0.0
                        && vec2_kfs_stay_in_min(&s.keyframes, r.initial() * 2.0)
                    {
                        let [cx0, cy0] = p.initial();
                        let rad = r.initial();
                        let mut path_kfs = Vec::with_capacity(s.keyframes.len());
                        for kf in &s.keyframes {
                            let mut cmds = Vec::new();
                            append_fixed_topology_rect_cmds(
                                cx0 - kf.value[0] * 0.5,
                                cy0 - kf.value[1] * 0.5,
                                kf.value[0],
                                kf.value[1],
                                rad,
                                &mut cmds,
                            );
                            path_kfs.push(Kf {
                                frame: kf.frame,
                                value: orient(cmds)?,
                                easing: kf.easing,
                            });
                        }
                        return build_exact_kfs(path_kfs);
                    }
                    if r.is_animated() && !p.is_animated() && !s.is_animated() {
                        let [cx0, cy0] = p.initial();
                        let [w0, h0] = s.initial();
                        let w = w0.max(0.0);
                        let h = h0.max(0.0);
                        let max_r0 = (w.min(h) * 0.5).max(0.0);
                        if scalar_kfs_stay_in_range(&r.keyframes, 0.0, max_r0) {
                            let mut path_kfs = Vec::with_capacity(r.keyframes.len());
                            for kf in &r.keyframes {
                                let mut cmds = Vec::new();
                                append_fixed_topology_rect_cmds(
                                    cx0 - w * 0.5,
                                    cy0 - h * 0.5,
                                    w,
                                    h,
                                    kf.value,
                                    &mut cmds,
                                );
                                path_kfs.push(Kf {
                                    frame: kf.frame,
                                    value: orient(cmds)?,
                                    easing: kf.easing,
                                });
                            }
                            return build_exact_kfs(path_kfs);
                        }
                    }
                }
                GeomAnim::PolyStar { .. } => {}
            }
        }

        let mut kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
        let refs: Vec<&[(f32, IrSegEasing)]> = kf_lists.iter().map(Vec::as_slice).collect();
        let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);

        let mut ir_kfs: Vec<IrKeyframe> = Vec::with_capacity(knots.len());
        let mut initial_cmds: Option<Vec<IrPathCmd>> = None;
        for knot in &knots {
            let mut cmds = Vec::new();
            ga.append_fixed_topology_cmds(knot.local_frame, &mut cmds);
            let cmds = orient(cmds)?;
            if let Some(prev_kf) = ir_kfs.last_mut()
                && let IrTrackValue::PathCmds(prev_cmds) = &prev_kf.value
                && (prev_cmds.len() != cmds.len() || !cmds_tags_match(prev_cmds, &cmds))
            {
                prev_kf.easing = IrSegEasing::Discrete;
            }
            if initial_cmds.is_none() {
                initial_cmds = Some(cmds.clone());
            }
            let prev_disc = ir_kfs
                .last()
                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
            ir_kfs.push(IrKeyframe {
                time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                value: IrTrackValue::PathCmds(cmds),
                easing: if knot.is_pre_jump {
                    IrSegEasing::Discrete
                } else {
                    IrSegEasing::Linear
                },
            });
        }
        Some((IrGeom::Path(initial_cmds?), Some(ir_kfs)))
    }

    fn build_compound_fill_geom(
        &mut self,
        scope_geoms: &[LoweredGeom],
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<(IrGeom, Option<Vec<IrKeyframe>>)> {
        let all_static = scope_geoms
            .iter()
            .all(|g| g.morph.is_none() && g.geom_anim.is_none());
        if all_static || self.duration <= 1e-4 {
            let mut cmds = Vec::new();
            for g in scope_geoms {
                let start_idx = cmds.len();
                append_geom_as_path_cmds(&g.geom, &mut cmds);
                if g.ccw {
                    let rev = reverse_path_cmds(&cmds[start_idx..]);
                    cmds.truncate(start_idx);
                    cmds.extend(rev);
                }
            }
            if cmds.len() > MAX_CMDS {
                self.payload_too_large = true;
                return None;
            }
            return Some((IrGeom::Path(cmds), None));
        }

        // Animated compound fill: sample fixed-topology combined subpaths across composition-window
        // knots (preserving exact source frames and discrete holds without re-reversing in clip).
        let mut kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        for g in scope_geoms {
            if let Some(kfs) = &g.morph {
                kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
            }
            if let Some(ga) = &g.geom_anim {
                ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
            }
        }
        let refs: Vec<&[(f32, IrSegEasing)]> = kf_lists.iter().map(Vec::as_slice).collect();
        let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);

        let mut ir_kfs = Vec::with_capacity(knots.len());
        let mut expected_len: Option<usize> = None;
        let mut initial_cmds: Option<Vec<IrPathCmd>> = None;
        for knot in &knots {
            let lf = knot.local_frame;
            let mut combined = Vec::new();
            for g in scope_geoms {
                let start_idx = combined.len();
                if let Some(kfs) = &g.morph {
                    if let Some(cmds) = eval_morphed_path_cmds(kfs, lf) {
                        combined.extend(cmds);
                    }
                } else if let Some(ga) = &g.geom_anim {
                    ga.append_fixed_topology_cmds(lf, &mut combined);
                } else {
                    append_geom_as_path_cmds(&g.geom, &mut combined);
                }
                if g.ccw {
                    let rev = reverse_path_cmds(&combined[start_idx..]);
                    combined.truncate(start_idx);
                    combined.extend(rev);
                }
            }
            if combined.len() > MAX_CMDS {
                return None;
            }
            if let Some(exp) = expected_len {
                if combined.len() != exp {
                    return None;
                }
            } else {
                expected_len = Some(combined.len());
            }
            if initial_cmds.is_none() {
                initial_cmds = Some(combined.clone());
            }
            let prev_disc = ir_kfs
                .last()
                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
            ir_kfs.push(IrKeyframe {
                time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                value: IrTrackValue::PathCmds(combined),
                easing: if knot.is_pre_jump {
                    IrSegEasing::Discrete
                } else {
                    IrSegEasing::Linear
                },
            });
        }

        let initial = initial_cmds?;
        Some((IrGeom::Path(initial), Some(ir_kfs)))
    }

    fn lower_lottie_gradient(&mut self, item: &Value) -> Option<u16> {
        let gtype = item.get("t").and_then(Value::as_i64).unwrap_or(1);
        let start = parse_vec2_prop(item.get("s"), [0.0, 0.0]).initial();
        let end = parse_vec2_prop(item.get("e"), [100.0, 0.0]).initial();
        let g = item.get("g")?.as_object()?;
        let raw_stop_count = g.get("p").and_then(Value::as_u64).unwrap_or(0);
        let Ok(stop_count) = usize::try_from(raw_stop_count) else {
            return None;
        };
        if stop_count == 0 || stop_count > MAX_STOPS {
            return None;
        }
        let k_raw = g.get("k")?.get("k").or_else(|| g.get("k"))?.as_array()?;
        // Handle both static stop arrays and animated gradient keyframes (use first keyframe's `s`).
        let k_arr = if k_raw.first().and_then(Value::as_object).is_some() {
            k_raw.first()?.get("s")?.as_array()?
        } else {
            k_raw
        };
        let vals: Vec<f32> = k_arr.iter().filter_map(f32_from_val).collect();
        let needed = stop_count.checked_mul(4)?;
        if vals.len() < needed {
            return None;
        }

        let mut rgb_stops: Vec<(f32, [f32; 3])> = Vec::with_capacity(stop_count);
        for i in 0..stop_count {
            let off = vals[i * 4].clamp(0.0, 1.0);
            let r = lottie_channel_to_u8(vals[i * 4 + 1]) as f32;
            let g_c = lottie_channel_to_u8(vals[i * 4 + 2]) as f32;
            let b = lottie_channel_to_u8(vals[i * 4 + 3]) as f32;
            rgb_stops.push((off, [r, g_c, b]));
        }
        rgb_stops.sort_by(|a, b| a.0.total_cmp(&b.0));

        // Parse optional trailing alpha stops `[offset, alpha, ...]` and merge all stop offsets.
        let alpha_vals = &vals[stop_count * 4..];
        let mut alpha_stops: Vec<(f32, f32)> = Vec::new();
        for pair in alpha_vals.as_chunks::<2>().0 {
            alpha_stops.push((pair[0].clamp(0.0, 1.0), pair[1].clamp(0.0, 1.0)));
        }
        alpha_stops.sort_by(|a, b| a.0.total_cmp(&b.0));

        let mut offsets: Vec<f32> = rgb_stops
            .iter()
            .map(|s| s.0)
            .chain(alpha_stops.iter().map(|s| s.0))
            .collect();
        offsets.sort_by(|a, b| a.total_cmp(b));
        offsets.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
        if offsets.len() > MAX_STOPS {
            let n = offsets.len();
            let subsampled: Vec<f32> = (0..MAX_STOPS)
                .map(|i| offsets[i * (n - 1) / (MAX_STOPS - 1)])
                .collect();
            offsets = subsampled;
        }

        let mut stops = Vec::with_capacity(offsets.len().min(MAX_STOPS));
        let last_idx = offsets.len().saturating_sub(1);
        for (idx, off) in offsets.iter().copied().enumerate() {
            if stops.len() >= MAX_STOPS {
                break;
            }
            // Reserve the last slot for the final endpoint stop so hard-stop expansion never drops it.
            if idx < last_idx && stops.len() + 1 == MAX_STOPS {
                continue;
            }
            let [rl, gl, bl] = sample_rgb_stops_side(&rgb_stops, off, false);
            let op_l = sample_alpha_stops_side(&alpha_stops, off, false);
            let [rr, gr, br] = sample_rgb_stops_side(&rgb_stops, off, true);
            let op_r = sample_alpha_stops_side(&alpha_stops, off, true);
            stops.push(IrGradientStop {
                offset: off,
                color: IrColor::rgba(rl, gl, bl, 255),
                opacity: op_l,
            });
            let reserved_for_end = usize::from(idx < last_idx);
            if ([rl, gl, bl] != [rr, gr, br] || (op_l - op_r).abs() > 1e-4)
                && stops.len() + reserved_for_end < MAX_STOPS
            {
                stops.push(IrGradientStop {
                    offset: off,
                    color: IrColor::rgba(rr, gr, br, 255),
                    opacity: op_r,
                });
            }
        }

        let kind = if gtype == 2 {
            let dx = end[0] - start[0];
            let dy = end[1] - start[1];
            let r = dx.d_hypot(dy).max(1e-4);
            let h = parse_scalar_prop(item.get("h"), 0.0).initial();
            let a = parse_scalar_prop(item.get("a"), 0.0).initial();
            let (fx, fy) = if h.abs() > 1e-4 {
                let theta = dy.d_atan2(dx) + a.to_radians();
                let fd = (h * 0.01).clamp(-0.99, 0.99) * r;
                (start[0] + fd * theta.d_cos(), start[1] + fd * theta.d_sin())
            } else {
                (start[0], start[1])
            };
            IrGradientKind::Radial {
                cx: start[0],
                cy: start[1],
                r,
                fx,
                fy,
            }
        } else {
            IrGradientKind::Linear {
                x1: start[0],
                y1: start[1],
                x2: end[0],
                y2: end[1],
            }
        };

        let id = self.gradients.len() as u16;
        self.gradients.push(IrGradient {
            kind,
            user_space_on_use: true,
            spread: IrSpreadMethod::Pad,
            transform: IDENTITY_TRANSFORM,
            stops,
        });
        Some(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_trim_path(
        &mut self,
        shape_id: u32,
        shape: &mut IrShape,
        morph_kfs: Option<&[Kf<Vec<IrPathCmd>>]>,
        geom_anim: Option<&GeomAnim>,
        tm: &TrimSpec,
        m2_scope: Option<(&[LoweredGeom], usize)>,
        time_offset: f32,
        time_stretch: f32,
    ) {
        let base_len = estimate_geom_length(&shape.geom);
        let has_ext_m2 = !tm.ext_before_geoms.is_empty() || !tm.ext_after_geoms.is_empty();
        let is_m2 = has_ext_m2 || m2_scope.is_some_and(|(slice, _)| slice.len() > 1);
        if !is_m2 && base_len <= 1e-4 && morph_kfs.is_none() && geom_anim.is_none() {
            return;
        }
        let m2_cum_total = |lf: Option<f32>, my_len: f32| -> (f32, f32) {
            let ext_before: f32 = tm
                .ext_before_geoms
                .iter()
                .map(|g| lowered_geom_len_at(g, lf))
                .sum();
            let ext_after: f32 = tm
                .ext_after_geoms
                .iter()
                .map(|g| lowered_geom_len_at(g, lf))
                .sum();
            let mut before = ext_before;
            let mut local_total = my_len;
            if let Some((slice, idx)) = m2_scope
                && slice.len() > 1
            {
                local_total = 0.0;
                for (j, g) in slice.iter().enumerate() {
                    let lj = if j == idx {
                        my_len
                    } else {
                        lowered_geom_len_at(g, lf)
                    };
                    if j < idx {
                        before += lj;
                    }
                    local_total += lj;
                }
            }
            let total = ext_before + local_total + ext_after;
            if total > my_len + 1e-4 || before > 1e-4 {
                (before, total)
            } else {
                (0.0, my_len)
            }
        };
        let eval_dash =
            |path_len: f32, s_pct: f32, e_pct: f32, o_deg: f32| -> ([f32; 2], f32, TrimRegime) {
                if path_len <= 1e-4 {
                    return ([0.0, 10.0], 1.0, TrimRegime::Zero);
                }
                let s = (s_pct.min(e_pct) * 0.01).clamp(0.0, 1.0);
                let e = (s_pct.max(e_pct) * 0.01).clamp(0.0, 1.0);
                let span = (e - s) * path_len;
                if span <= 1e-4 {
                    // Positive dashoffset skips past the 0-length "on" dash into the gap so
                    // Round/Square linecaps do not emit a stray dot at 0% trim; 1% length margin
                    // covers cubic flattening underestimation on large ellipses.
                    return ([0.0, path_len * 1.01 + 2.0], 1.0, TrimRegime::Zero);
                }
                if span >= path_len - 1e-4 {
                    return ([path_len * 1.01 + 1.0, 0.0], 0.0, TrimRegime::Full);
                }
                let gap = (path_len - span).max(0.0);
                let shift = (s + o_deg / 360.0) * path_len;
                ([span, gap], -shift, TrimRegime::Partial)
            };
        let eval_dash_for_frame = |lf: Option<f32>,
                                   my_len: f32,
                                   s_pct: f32,
                                   e_pct: f32,
                                   o_deg: f32|
         -> ([f32; 2], f32, TrimRegime) {
            if is_m2 {
                let (cum_before, total_len) = m2_cum_total(lf, my_len);
                eval_trim_dash_slice(my_len, cum_before, total_len, s_pct, e_pct, o_deg)
            } else {
                eval_dash(my_len, s_pct, e_pct, o_deg)
            }
        };

        let ([d0, g0], off0, regime0) = eval_dash_for_frame(
            None,
            base_len,
            tm.start.initial(),
            tm.end.initial(),
            tm.offset.initial(),
        );
        let morph_animated = morph_kfs.is_some_and(|kfs| kfs.len() >= 2);
        let geom_len_animated = geom_anim.is_some_and(|ga| !ga.has_constant_perimeter());
        let sibling_len_animated = m2_scope.is_some_and(|(slice, idx)| {
            slice.iter().enumerate().any(|(j, g)| {
                j != idx
                    && (g.morph.as_ref().is_some_and(|k| k.len() >= 2)
                        || g.geom_anim
                            .as_ref()
                            .is_some_and(|ga| !ga.has_constant_perimeter()))
            })
        }) || tm
            .ext_before_geoms
            .iter()
            .chain(&tm.ext_after_geoms)
            .any(|g| {
                g.morph.as_ref().is_some_and(|k| k.len() >= 2)
                    || g.geom_anim
                        .as_ref()
                        .is_some_and(|ga| !ga.has_constant_perimeter())
            });
        // Static zero-span / full-span trim: check before mutating stroke_dasharray so static
        // full-span trim preserves any authored stroke dasharray and zero-span suppresses stroking,
        // even when the underlying path morphs or sibling paths change length.
        if !(tm.start.is_animated() || tm.end.is_animated() || tm.offset.is_animated()) {
            let static_regime = if morph_animated || geom_len_animated || sibling_len_animated {
                trim_static_zero_or_full_pct(tm)
            } else {
                match regime0 {
                    TrimRegime::Zero | TrimRegime::Full => Some(regime0),
                    TrimRegime::Partial => None,
                }
            };
            if let Some(reg) = static_regime {
                if reg == TrimRegime::Zero {
                    let morph_max = morph_kfs.map_or(0.0f32, |kfs| {
                        kfs.iter()
                            .map(|k| estimate_geom_length(&IrGeom::Path(k.value.clone())))
                            .fold(0.0f32, f32::max)
                    });
                    let max_len = geom_anim
                        .map_or(base_len, GeomAnim::max_possible_length)
                        .max(morph_max)
                        .max(base_len);
                    shape.stroke = IrPaint::None;
                    shape.stroke_dasharray = vec![0.0, max_len * 1.01 + 2.0];
                    shape.stroke_dashoffset = 1.0;
                }
                return;
            }
        }

        shape.stroke_dasharray = vec![d0, g0];
        shape.stroke_dashoffset = off0;

        if !(tm.start.is_animated()
            || tm.end.is_animated()
            || tm.offset.is_animated()
            || morph_animated
            || geom_len_animated
            || sibling_len_animated)
            || self.duration <= 1e-4
        {
            return;
        }

        // Exact synchronized fast path: when Trim Path parameters are static and `geom_anim`
        // has an affine-linear perimeter that stays strictly in `Partial`, emit `StrokeDasharray`
        // & `StrokeDashoffset` with the exact same source keyframes and analytical easings as `PathMorph`.
        if !is_m2
            && !(tm.start.is_animated() || tm.end.is_animated() || tm.offset.is_animated())
            && !morph_animated
            && let Some(ga) = geom_anim
            && let Some(len_kfs) = ga.exact_partial_trim_perimeter_kfs(tm)
        {
            let s0 = tm.start.initial();
            let e0 = tm.end.initial();
            let o0 = tm.offset.initial();
            let dash_kfs = self.clip_keyframes_to_window(
                &len_kfs,
                time_offset,
                time_stretch,
                |a, b, t| a + (b - a) * t,
                |&len| {
                    let ([d, g], _, _) = eval_dash(len, s0, e0, o0);
                    IrTrackValue::FloatList(vec![d, g])
                },
            );
            let off_kfs = self.clip_keyframes_to_window(
                &len_kfs,
                time_offset,
                time_stretch,
                |a, b, t| a + (b - a) * t,
                |&len| {
                    let (_, off, _) = eval_dash(len, s0, e0, o0);
                    IrTrackValue::Scalar(off)
                },
            );
            if let Some(tr) = finalize_track(
                shape_id,
                IrChannel::StrokeDasharray,
                self.comp_timing(),
                dash_kfs,
            ) {
                self.tracks.push(tr);
            }
            if let Some(tr) = finalize_track(
                shape_id,
                IrChannel::StrokeDashoffset,
                self.comp_timing(),
                off_kfs,
            ) {
                self.tracks.push(tr);
            }
            return;
        }

        let mut kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        let mut has_out_of_window = false;
        for prop in [&tm.start, &tm.end, &tm.offset] {
            let pairs: Vec<(f32, IrSegEasing)> = prop
                .keyframes
                .iter()
                .map(|k| {
                    let u = self.frame_to_u_f64(k.frame, time_offset, time_stretch);
                    if !(-1e-9..=1.0 + 1e-9).contains(&u) {
                        has_out_of_window = true;
                    }
                    (k.frame, k.easing)
                })
                .collect();
            kf_lists.push(pairs);
        }
        if let Some(kfs) = morph_kfs {
            kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
        }
        if geom_len_animated
            && let Some(ga) = geom_anim
        {
            ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
        }
        if let Some((slice, idx)) = m2_scope {
            for (j, g) in slice.iter().enumerate() {
                if j == idx {
                    continue;
                }
                if let Some(kfs) = &g.morph {
                    kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
                }
                if let Some(ga) = &g.geom_anim
                    && !ga.has_constant_perimeter()
                {
                    ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
                }
            }
        }
        for g in tm.ext_before_geoms.iter().chain(&tm.ext_after_geoms) {
            if let Some(kfs) = &g.morph {
                kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
            }
            if let Some(ga) = &g.geom_anim
                && !ga.has_constant_perimeter()
            {
                ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
            }
        }
        let active_count = usize::from(tm.start.is_animated())
            + usize::from(tm.end.is_animated())
            + usize::from(tm.offset.is_animated())
            + usize::from(morph_animated)
            + usize::from(geom_len_animated)
            + usize::from(sibling_len_animated);

        // Detect `start`/`end` crossing points (including CubicBezier overshoot roots) and
        // zero-span / full-span boundaries so `span` transitions cleanly without interpolating
        // sentinel `dashoffset` across visible segments, while preserving source easings on
        // unsplit segments.
        let mut crossing_knots: Vec<(f32, IrSegEasing)> = Vec::new();
        let mut bracket_frames: Vec<f32> = Vec::new();
        let mut zero_cross_frames: Vec<f32> = Vec::new();
        let stretch_abs = if time_stretch.abs() > 1e-5 {
            time_stretch.abs()
        } else {
            1.0
        };
        let base_frame_eps = ((self.comp_op - self.comp_ip).abs() / stretch_abs * 1e-4).max(1e-3);
        let static_len = !geom_len_animated && !morph_animated && !is_m2;
        let zero_band_pct = if static_len && base_len > 1e-4 {
            (1e-4 / base_len) * 100.0
        } else {
            1e-3
        };
        let mut scan_trim_boundaries = |anim_prop: &ScalarProp, target: f32, is_start: bool| {
            let t_clamped = target.clamp(0.0, 100.0);
            for pair in anim_prop.keyframes.windows(2) {
                let (a, b) = (&pair[0], &pair[1]);
                if matches!(a.easing, IrSegEasing::Discrete) || (b.frame - a.frame).abs() <= 1e-5 {
                    continue;
                }
                let (a_zero, a_full, b_zero, b_full) = if static_len {
                    let (sa, ea) = if is_start {
                        (a.value, target)
                    } else {
                        (target, a.value)
                    };
                    let (sb, eb) = if is_start {
                        (b.value, target)
                    } else {
                        (target, b.value)
                    };
                    let ra = eval_dash(base_len, sa, ea, 0.0).2;
                    let rb = eval_dash(base_len, sb, eb, 0.0).2;
                    (
                        ra == TrimRegime::Zero,
                        ra == TrimRegime::Full,
                        rb == TrimRegime::Zero,
                        rb == TrimRegime::Full,
                    )
                } else {
                    let av = a.value.clamp(0.0, 100.0);
                    let bv = b.value.clamp(0.0, 100.0);
                    (
                        (av - t_clamped).abs() <= 1e-3,
                        (av - t_clamped).abs() >= 100.0 - 1e-3,
                        (bv - t_clamped).abs() <= 1e-3,
                        (bv - t_clamped).abs() >= 100.0 - 1e-3,
                    )
                };
                let crosses = (a.value < target - zero_band_pct && b.value > target + zero_band_pct)
                    || (a.value > target + zero_band_pct && b.value < target - zero_band_pct);
                let (y_lo, y_hi) = easing_value_range(a.easing);
                let va64 = f64::from(a.value);
                let vb64 = f64::from(b.value);
                let seg_v0 = va64 + (vb64 - va64) * y_lo;
                let seg_v1 = va64 + (vb64 - va64) * y_hi;
                let seg_min = seg_v0.min(seg_v1);
                let seg_max = seg_v0.max(seg_v1);
                let mut seg_nonlinear_split = false;
                let overshoots_bounds = seg_min < 0.0
                    || seg_max > 100.0
                    || (seg_min < f64::from(target) - f64::from(zero_band_pct)
                        && seg_max > f64::from(target) + f64::from(zero_band_pct))
                    || ((y_lo < 0.0 || y_hi > 1.0)
                        && seg_min <= f64::from(target) + f64::from(zero_band_pct)
                        && seg_max >= f64::from(target) - f64::from(zero_band_pct));
                if !crosses && overshoots_bounds {
                    seg_nonlinear_split = true;
                }
                let seg_span = (b.frame - a.frame).abs();
                let val_delta = (b.value - a.value).abs();
                let min_pct = if base_len > 1e-4 {
                    (2.5e-4 / base_len) * 100.0
                } else {
                    0.0
                };
                let min_eps = if val_delta > 1e-4 {
                    (min_pct / val_delta) * seg_span
                } else {
                    0.0
                };
                let eps = base_frame_eps.max(min_eps).min(seg_span * 0.25);

                // Partition `(a.frame, b.frame)` at any interior CubicBezier y-extrema so every
                // monotonic sub-interval can be bisected to find exact target / [0, 100] crossings,
                // including double crossings created by overshoot curves.
                let (ext_xs, ext_count) = easing_extrema_x(a.easing);
                let mut sub_frames = [a.frame, b.frame, b.frame, b.frame];
                let mut sub_len = 1usize;
                for &ex in &ext_xs[..ext_count] {
                    let ef = a.frame + (ex as f32) * (b.frame - a.frame);
                    if ef > a.frame + 1e-5 && ef < b.frame - 1e-5 {
                        sub_frames[sub_len] = ef;
                        sub_len += 1;
                    }
                }
                sub_frames[sub_len] = b.frame;
                sub_len += 1;
                for w in sub_frames[..sub_len].windows(2) {
                    let (fa, fb) = (w[0], w[1]);
                    if fb - fa <= 1e-5 {
                        continue;
                    }
                    let va = anim_prop.eval_at_frame(fa);
                    let vb = anim_prop.eval_at_frame(fb);
                    let sub_span = (fb - fa).abs();
                    let sub_delta = (vb - va).abs();
                    let sub_min_eps = if sub_delta > 1e-4 {
                        (min_pct / sub_delta) * sub_span
                    } else {
                        0.0
                    };
                    let sub_eps = base_frame_eps.max(sub_min_eps).min(sub_span * 0.25);
                    let sub_crosses =
                        (va < target - zero_band_pct && vb > target + zero_band_pct)
                            || (va > target + zero_band_pct && vb < target - zero_band_pct);
                    if sub_crosses {
                        let f_cross = if matches!(a.easing, IrSegEasing::Linear) {
                            let frac = (target - va) / (vb - va);
                            fa + frac * (fb - fa)
                        } else {
                            seg_nonlinear_split = true;
                            let mut lo = fa;
                            let mut hi = fb;
                            let inc = vb > va;
                            for _ in 0..24 {
                                let mid = 0.5 * (lo + hi);
                                let v = anim_prop.eval_at_frame(mid);
                                if (v < target) == inc {
                                    lo = mid;
                                } else {
                                    hi = mid;
                                }
                            }
                            0.5 * (lo + hi)
                        };
                        if f_cross - sub_eps > fa {
                            crossing_knots.push((f_cross - sub_eps, IrSegEasing::Linear));
                            bracket_frames.push(f_cross - sub_eps);
                        }
                        crossing_knots.push((f_cross, IrSegEasing::Linear));
                        zero_cross_frames.push(f_cross);
                        if f_cross + sub_eps < fb {
                            crossing_knots.push((f_cross + sub_eps, IrSegEasing::Linear));
                            bracket_frames.push(f_cross + sub_eps);
                        }
                    } else if fa > a.frame + 1e-5 && (va - target).abs() <= zero_band_pct {
                        // Tangential extremum touching `target` (zero-span pinch).
                        seg_nonlinear_split = true;
                        if fa - sub_eps > a.frame {
                            crossing_knots.push((fa - sub_eps, IrSegEasing::Linear));
                            bracket_frames.push(fa - sub_eps);
                        }
                        crossing_knots.push((fa, IrSegEasing::Linear));
                        zero_cross_frames.push(fa);
                        if fa + sub_eps < fb {
                            crossing_knots.push((fa + sub_eps, IrSegEasing::Linear));
                            bracket_frames.push(fa + sub_eps);
                        }
                    }
                    // Also capture exact `[0, 100]` clamp boundary crossings on overshooting curves.
                    for clamp_limit in [0.0f32, 100.0f32] {
                        if (va < clamp_limit && vb > clamp_limit)
                            || (va > clamp_limit && vb < clamp_limit)
                        {
                            seg_nonlinear_split = true;
                            let mut lo = fa;
                            let mut hi = fb;
                            let inc = vb > va;
                            for _ in 0..24 {
                                let mid = 0.5 * (lo + hi);
                                let v = anim_prop.eval_at_frame(mid);
                                if (v < clamp_limit) == inc {
                                    lo = mid;
                                } else {
                                    hi = mid;
                                }
                            }
                            crossing_knots.push((0.5 * (lo + hi), IrSegEasing::Linear));
                        }
                    }
                }
                if !crosses {
                    if ((a_zero && !b_zero) || (a_full && !b_full)) && a.frame + eps < b.frame {
                        if !matches!(a.easing, IrSegEasing::Linear) {
                            seg_nonlinear_split = true;
                        }
                        crossing_knots.push((a.frame + eps, IrSegEasing::Linear));
                        bracket_frames.push(a.frame + eps);
                    }
                    if ((b_zero && !a_zero) || (b_full && !a_full)) && b.frame - eps > a.frame {
                        if !matches!(a.easing, IrSegEasing::Linear) {
                            seg_nonlinear_split = true;
                        }
                        crossing_knots.push((b.frame - eps, IrSegEasing::Linear));
                        bracket_frames.push(b.frame - eps);
                    }
                }
                if seg_nonlinear_split && sub_len > 2 {
                    // Preserve interior CubicBezier peaks/valleys as explicit knots so double
                    // crossings never collapse the peak between them.
                    for &ef in &sub_frames[1..sub_len - 1] {
                        crossing_knots.push((ef, IrSegEasing::Linear));
                    }
                }
            }
        };
        if tm.start.is_animated() && !tm.end.is_animated() {
            scan_trim_boundaries(&tm.start, tm.end.initial(), true);
        } else if tm.end.is_animated() && !tm.start.is_animated() {
            scan_trim_boundaries(&tm.end, tm.start.initial(), false);
        } else if tm.start.is_animated() && tm.end.is_animated() {
            collect_dual_trim_zero_crossings(
                &tm.start,
                &tm.end,
                zero_band_pct,
                base_len,
                base_frame_eps,
                &mut crossing_knots,
                &mut bracket_frames,
            );
        }
        if is_m2 {
            let eval_u_bounds = |f: f32| -> (f64, f64) {
                let cur_len = if let Some(kfs) = morph_kfs {
                    estimate_morphed_path_length(kfs, f).unwrap_or(base_len)
                } else if let Some(ga) = geom_anim {
                    estimate_geom_length(&ga.eval_geom_at_frame(f))
                } else {
                    base_len
                };
                let (before, total) = m2_cum_total(Some(f), cur_len);
                if total > 1e-4 {
                    (
                        f64::from(before) / f64::from(total),
                        f64::from(before + cur_len) / f64::from(total),
                    )
                } else {
                    (0.0, 0.0)
                }
            };
            collect_m2_subpath_boundary_knots(tm, eval_u_bounds, &mut crossing_knots);
        }
        if is_m2 && tm.offset.is_animated() {
            // Subdivide fast `m=2` offset rotations (e.g. 0->360 deg in 2 frames) before modulo
            // normalization collapses endpoints to identical slice intervals.
            let mut m2_budget = (MAX_KEYFRAMES / 4).min(512);
            for pair in tm.offset.keyframes.windows(2) {
                let (a, b) = (&pair[0], &pair[1]);
                if matches!(a.easing, IrSegEasing::Discrete) || (b.frame - a.frame).abs() <= 1e-5 {
                    continue;
                }
                let (y_lo, y_hi) = easing_value_range(a.easing);
                let delta =
                    (f64::from(b.value) - f64::from(a.value)).abs() * (y_hi - y_lo).max(1.0);
                let needed = (delta / 30.0).ceil() as usize;
                let crosses_mod = (f64::from(a.value) / 360.0).floor()
                    != (f64::from(b.value) / 360.0).floor();
                let desired = if crosses_mod { needed.max(2) } else { needed };
                if desired > 1 && m2_budget > 0 {
                    let steps = desired.min(32).min(m2_budget + 1);
                    for s in 1..steps {
                        if m2_budget == 0 {
                            break;
                        }
                        m2_budget -= 1;
                        let sf = a.frame + (b.frame - a.frame) * (s as f32 / steps as f32);
                        crossing_knots.push((sf, IrSegEasing::Linear));
                    }
                }
            }
        }
        if !crossing_knots.is_empty() {
            kf_lists.push(crossing_knots);
        }

        let dense = is_m2
            || active_count > 1
            || geom_len_animated
            || morph_animated
            || sibling_len_animated
            || has_out_of_window
            || time_stretch < 0.0;
        let refs: Vec<&[(f32, IrSegEasing)]> = kf_lists.iter().map(Vec::as_slice).collect();
        let mut knots = self.collect_sample_knots(&refs, time_offset, time_stretch, dense);
        zero_cross_frames.sort_by(f32::total_cmp);
        let eval_knot = |local_frame: f32| -> ([f32; 2], f32, TrimRegime) {
            let s_val = tm.start.eval_at_frame(local_frame);
            let e_val = tm.end.eval_at_frame(local_frame);
            let o_val = tm.offset.eval_at_frame(local_frame);
            let cur_len = if let Some(kfs) = morph_kfs {
                estimate_morphed_path_length(kfs, local_frame).unwrap_or(base_len)
            } else if let Some(ga) = geom_anim {
                estimate_geom_length(&ga.eval_geom_at_frame(local_frame))
            } else {
                base_len
            };
            if !zero_cross_frames.is_empty() {
                let idx = zero_cross_frames.partition_point(|&zf| zf < local_frame - 1e-5);
                if zero_cross_frames
                    .get(idx)
                    .is_some_and(|&zf| (local_frame - zf).abs() <= 1e-5)
                {
                    return eval_dash_for_frame(Some(local_frame), cur_len, e_val, e_val, o_val);
                }
            }
            eval_dash_for_frame(Some(local_frame), cur_len, s_val, e_val, o_val)
        };

        for knot in &mut knots {
            if bracket_frames
                .iter()
                .any(|&bf| (knot.local_frame - bf).abs() <= 1e-4)
                && eval_knot(knot.local_frame).2 == TrimRegime::Partial
            {
                knot.is_bracket = true;
            }
        }

        // Bracket any `Zero`/`Full` <-> `Partial` or direct `Zero` <-> `Full` transition so
        // sentinel `dashoffset` (`+1.0` / `0.0`) never interpolates across visible spans and
        // short continuous `Zero <-> Full` expansions are never collapsed into a Discrete jump.
        if knots.len() >= 2 {
            let stretch = if time_stretch.abs() > 1e-5 {
                f64::from(time_stretch)
            } else {
                1.0
            };
            let u_to_lf = |u: f32| -> f32 {
                (((f64::from(self.comp_ip)
                    + f64::from(u) * (f64::from(self.comp_op) - f64::from(self.comp_ip)))
                    - f64::from(time_offset))
                    / stretch) as f32
            };
            let mut extra = Vec::new();
            let base_eps_u = self.reversed_discrete_eps();
            // Locates the exact boundary between a `Zero`/`Full` endpoint and a `Partial`
            // endpoint (using binary search when nonlinear easing stays in `Zero`/`Full`
            // beyond `eps_u`), pushing an interior `(non_partial_edge, partial_bracket)` pair.
            let push_leaving_boundary =
                |extra: &mut Vec<SampleKnot>, u_non: f32, u_part: f32, non_reg: TrimRegime| {
                    let span_u = u_part - u_non;
                    if span_u <= 2.5e-6 {
                        return;
                    }
                    let eps_u = base_eps_u.min(span_u * 0.1).max(1.5e-6);
                    let fast_u = u_non + eps_u;
                    let fast_lf = u_to_lf(fast_u);
                    if eval_knot(fast_lf).2 == TrimRegime::Partial {
                        extra.push(SampleKnot {
                            u: fast_u,
                            local_frame: fast_lf,
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: true,
                        });
                        return;
                    }
                    // Nonlinear curve stays in `non_reg` past `fast_u`: binary-search exact transition.
                    let mut lo = fast_u;
                    let mut hi = u_part;
                    for _ in 0..16 {
                        let mid = 0.5 * (lo + hi);
                        if eval_knot(u_to_lf(mid)).2 == non_reg {
                            lo = mid;
                        } else {
                            hi = mid;
                        }
                    }
                    if hi - lo < 2.5e-6 {
                        let nudged = (lo + 2.5e-6).min(u_part);
                        if nudged < u_part - 1e-6
                            && eval_knot(u_to_lf(nudged)).2 == TrimRegime::Partial
                        {
                            hi = nudged;
                        } else {
                            lo = (hi - 2.5e-6).max(u_non);
                        }
                    }
                    if lo > u_non + 1e-6 && eval_knot(u_to_lf(lo)).2 == non_reg {
                        extra.push(SampleKnot {
                            u: lo,
                            local_frame: u_to_lf(lo),
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: false,
                        });
                    }
                    if hi > u_non + 1e-6
                        && hi < u_part - 1e-6
                        && eval_knot(u_to_lf(hi)).2 == TrimRegime::Partial
                    {
                        extra.push(SampleKnot {
                            u: hi,
                            local_frame: u_to_lf(hi),
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: true,
                        });
                    }
                };
            let push_entering_boundary =
                |extra: &mut Vec<SampleKnot>, u_part: f32, u_non: f32, non_reg: TrimRegime| {
                    let span_u = u_non - u_part;
                    if span_u <= 2.5e-6 {
                        return;
                    }
                    let eps_u = base_eps_u.min(span_u * 0.1).max(1.5e-6);
                    let fast_u = u_non - eps_u;
                    let fast_lf = u_to_lf(fast_u);
                    if eval_knot(fast_lf).2 == TrimRegime::Partial {
                        extra.push(SampleKnot {
                            u: fast_u,
                            local_frame: fast_lf,
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: true,
                        });
                        return;
                    }
                    let mut lo = u_part;
                    let mut hi = fast_u;
                    for _ in 0..16 {
                        let mid = 0.5 * (lo + hi);
                        if eval_knot(u_to_lf(mid)).2 == non_reg {
                            hi = mid;
                        } else {
                            lo = mid;
                        }
                    }
                    if hi - lo < 2.5e-6 {
                        let nudged = (hi - 2.5e-6).max(u_part);
                        if nudged > u_part + 1e-6
                            && eval_knot(u_to_lf(nudged)).2 == TrimRegime::Partial
                        {
                            lo = nudged;
                        } else {
                            hi = (lo + 2.5e-6).min(u_non);
                        }
                    }
                    if lo > u_part + 1e-6
                        && lo < u_non - 1e-6
                        && eval_knot(u_to_lf(lo)).2 == TrimRegime::Partial
                    {
                        extra.push(SampleKnot {
                            u: lo,
                            local_frame: u_to_lf(lo),
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: true,
                        });
                    }
                    if hi < u_non - 1e-6 && eval_knot(u_to_lf(hi)).2 == non_reg {
                        extra.push(SampleKnot {
                            u: hi,
                            local_frame: u_to_lf(hi),
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: false,
                        });
                    }
                };
            for pair in knots.windows(2) {
                let (ka, kb) = (pair[0], pair[1]);
                let span_u = kb.u - ka.u;
                if ka.is_pre_jump || span_u <= 2.5e-6 {
                    continue;
                }
                let (_, _, ra) = eval_knot(ka.local_frame);
                let (_, _, rb) = eval_knot(kb.local_frame);
                if ra != TrimRegime::Partial && rb != TrimRegime::Partial && ra != rb {
                    // Direct `Zero <-> Full` across `(ka, kb)`: locate an interior `Partial` point
                    // and bracket both boundaries cleanly.
                    let mid_u = 0.5 * (ka.u + kb.u);
                    let mid_lf = u_to_lf(mid_u);
                    if eval_knot(mid_lf).2 == TrimRegime::Partial {
                        push_leaving_boundary(&mut extra, ka.u, mid_u, ra);
                        extra.push(SampleKnot {
                            u: mid_u,
                            local_frame: mid_lf,
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: false,
                        });
                        push_entering_boundary(&mut extra, mid_u, kb.u, rb);
                    } else {
                        let eps_u = base_eps_u.min(span_u * 0.1).max(1.5e-6);
                        let bu_a = ka.u + eps_u;
                        let bu_b = kb.u - eps_u;
                        if bu_a < bu_b {
                            let lf_a = u_to_lf(bu_a);
                            extra.push(SampleKnot {
                                u: bu_a,
                                local_frame: lf_a,
                                is_source: true,
                                is_pre_jump: false,
                                is_bracket: eval_knot(lf_a).2 == TrimRegime::Partial,
                            });
                            let lf_b = u_to_lf(bu_b);
                            extra.push(SampleKnot {
                                u: bu_b,
                                local_frame: lf_b,
                                is_source: true,
                                is_pre_jump: false,
                                is_bracket: eval_knot(lf_b).2 == TrimRegime::Partial,
                            });
                        }
                    }
                } else if ra != TrimRegime::Partial && rb == TrimRegime::Partial && !kb.is_bracket {
                    push_leaving_boundary(&mut extra, ka.u, kb.u, ra);
                } else if ra == TrimRegime::Partial && rb != TrimRegime::Partial && !ka.is_bracket {
                    push_entering_boundary(&mut extra, ka.u, kb.u, rb);
                }
            }
            if !extra.is_empty() {
                knots.extend(extra);
                knots.sort_by(|a, b| a.u.total_cmp(&b.u));
            }
        }

        let evaluated: Vec<([f32; 2], f32, TrimRegime)> =
            knots.iter().map(|k| eval_knot(k.local_frame)).collect();
        let mut dash_kfs = Vec::with_capacity(knots.len());
        let mut off_kfs = Vec::with_capacity(knots.len());
        let single_prop = if !dense && active_count == 1 {
            if tm.start.is_animated() {
                Some(&tm.start)
            } else if tm.end.is_animated() {
                Some(&tm.end)
            } else {
                Some(&tm.offset)
            }
        } else {
            None
        };

        let dur_ms = self.comp_dur_ms();
        let stretch_f64 = if time_stretch.abs() > 1e-5 {
            f64::from(time_stretch)
        } else {
            1.0
        };
        let ms_to_local_frame = |ms: u32| -> f32 {
            let u = if dur_ms > 0 {
                f64::from(ms) / f64::from(dur_ms)
            } else {
                0.0
            };
            (((f64::from(self.comp_ip) + u * (f64::from(self.comp_op) - f64::from(self.comp_ip)))
                - f64::from(time_offset))
                / stretch_f64) as f32
        };

        let mut prev_emitted_non_partial = false;
        for (i, knot) in knots.iter().enumerate() {
            let (mut dash_pair, mut off, regime) = evaluated[i];
            let entering_non_partial = knot.is_bracket
                && regime == TrimRegime::Partial
                && knots
                    .get(i + 1)
                    .is_some_and(|_| evaluated[i + 1].2 != TrimRegime::Partial);
            let leaving_non_partial = regime != TrimRegime::Partial
                && knots
                    .get(i + 1)
                    .is_some_and(|next| next.is_bracket && evaluated[i + 1].2 == TrimRegime::Partial);
            let next_regime_jump = entering_non_partial || leaving_non_partial;
            // Align `Zero`/`Full` sentinels to nearest integer ms (never bumped past their target
            // ms by a preceding `Discrete` bracket), and keep entering/leaving `Partial` knots
            // strictly separated by at least 1ms and monotonically non-decreasing.
            let prev_disc = dash_kfs
                .last()
                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
            let mut time_ms = if regime != TrimRegime::Partial {
                self.u_to_ms(f64::from(knot.u), false)
            } else {
                self.u_to_ms(f64::from(knot.u), prev_disc)
            };
            if regime != TrimRegime::Partial {
                // Ensure no preceding `Partial` knot shares `time_ms` and shadows this sentinel.
                while dash_kfs
                    .last()
                    .is_some_and(|prev| prev.time_ms >= time_ms)
                {
                    dash_kfs.pop();
                    off_kfs.pop();
                }
                if let Some(pre_ms) = time_ms.checked_sub(1)
                    && dash_kfs.last().is_some_and(|prev| prev.time_ms < pre_ms)
                {
                    let (d_pre, off_pre, reg_pre) = eval_knot(ms_to_local_frame(pre_ms));
                    if reg_pre == TrimRegime::Partial {
                        dash_kfs.push(IrKeyframe {
                            time_ms: pre_ms,
                            value: IrTrackValue::FloatList(vec![d_pre[0], d_pre[1]]),
                            easing: IrSegEasing::Discrete,
                        });
                        off_kfs.push(IrKeyframe {
                            time_ms: pre_ms,
                            value: IrTrackValue::Scalar(off_pre),
                            easing: IrSegEasing::Discrete,
                        });
                    }
                }
                if let (Some(dp), Some(op)) = (dash_kfs.last_mut(), off_kfs.last_mut()) {
                    dp.easing = IrSegEasing::Discrete;
                    op.easing = IrSegEasing::Discrete;
                }
            } else {
                if prev_emitted_non_partial
                    && let Some(prev_kf) = dash_kfs.last()
                    && time_ms <= prev_kf.time_ms
                {
                    let next_ms = prev_kf.time_ms.saturating_add(1).min(dur_ms);
                    if next_ms == prev_kf.time_ms {
                        continue;
                    }
                    let (d_next, off_next, reg_next) = eval_knot(ms_to_local_frame(next_ms));
                    time_ms = next_ms;
                    if reg_next == TrimRegime::Partial {
                        dash_pair = d_next;
                        off = off_next;
                    }
                }
                if entering_non_partial {
                    let target_ms = self.u_to_ms(f64::from(knots[i + 1].u), false);
                    if time_ms >= target_ms {
                        let Some(pre_ms) = target_ms.checked_sub(1) else {
                            continue;
                        };
                        if dash_kfs.last().is_some_and(|prev| pre_ms <= prev.time_ms) {
                            continue;
                        }
                        let (d_pre, off_pre, reg_pre) = eval_knot(ms_to_local_frame(pre_ms));
                        time_ms = pre_ms;
                        if reg_pre == TrimRegime::Partial {
                            dash_pair = d_pre;
                            off = off_pre;
                        }
                    }
                }
                if dash_kfs.last().is_some_and(|prev| time_ms < prev.time_ms) {
                    continue;
                }
            }
            let easing = if knot.is_pre_jump || next_regime_jump {
                IrSegEasing::Discrete
            } else if let Some((p, next)) = single_prop.zip(knots.get(i + 1)) {
                p.easing_for_subinterval(knot.local_frame, next.local_frame)
                    .unwrap_or(IrSegEasing::Linear)
            } else {
                IrSegEasing::Linear
            };
            let [d, g] = dash_pair;
            dash_kfs.push(IrKeyframe {
                time_ms,
                value: IrTrackValue::FloatList(vec![d, g]),
                easing,
            });
            off_kfs.push(IrKeyframe {
                time_ms,
                value: IrTrackValue::Scalar(off),
                easing,
            });
            prev_emitted_non_partial = regime != TrimRegime::Partial;
        }

        self.tracks.push(IrTrack {
            target_node: shape_id,
            channel: IrChannel::StrokeDasharray,
            timing: self.comp_timing(),
            keyframes: dash_kfs,
        });
        self.tracks.push(IrTrack {
            target_node: shape_id,
            channel: IrChannel::StrokeDashoffset,
            timing: self.comp_timing(),
            keyframes: off_kfs,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_trim_to_fill(
        &mut self,
        shape_id: u32,
        shape: &mut IrShape,
        scope_geoms: &[LoweredGeom],
        scope_offset: usize,
        all_geoms: &[LoweredGeom],
        trims: &[TrimSpec],
        time_offset: f32,
        time_stretch: f32,
    ) {
        let eval_trimmed_subpath_sample = |j: usize, lf: Option<f32>| -> TrimFillSample {
            let global_j = scope_offset + j;
            let g = &scope_geoms[j];
            let mut cmds = lowered_geom_cmds_at(g, lf);
            if g.ccw {
                cmds = reverse_path_cmds(&cmds);
            }
            let is_closed = cmds.iter().any(|c| matches!(c, IrPathCmd::Close));
            let segs = collect_path_segs(&cmds);
            let my_len: f32 = segs.iter().map(|s| s.len()).sum();
            let start_pt = first_path_point(&cmds);
            let end_pt = last_path_point(&cmds).unwrap_or(start_pt);
            let Some(tm_cow) = compose_effective_trim(trims, global_j) else {
                let pieces = if cmds.is_empty() {
                    Vec::new()
                } else {
                    vec![(cmds, (0.0, my_len))]
                };
                return TrimFillSample {
                    total_len: my_len,
                    start_pt,
                    end_pt,
                    meet_pt: start_pt,
                    meet_at_seam: false,
                    pieces,
                };
            };
            let tm = tm_cow.as_ref();
            let (cum_before, total_len) = if tm.individually {
                let k = tm.geom_count.min(all_geoms.len());
                let ext_before: f32 = tm
                    .ext_before_geoms
                    .iter()
                    .map(|g| lowered_geom_len_at(g, lf))
                    .sum();
                let ext_after: f32 = tm
                    .ext_after_geoms
                    .iter()
                    .map(|g| lowered_geom_len_at(g, lf))
                    .sum();
                let mut before = ext_before;
                let mut total = 0.0f32;
                for (i, sg) in all_geoms[..k].iter().enumerate() {
                    let li = if i == global_j {
                        my_len
                    } else {
                        lowered_geom_len_at(sg, lf)
                    };
                    if i < global_j {
                        before += li;
                    }
                    total += li;
                }
                (before, ext_before + total + ext_after)
            } else {
                (0.0, my_len)
            };
            let (s_pct, e_pct, o_deg) = match lf {
                Some(f) => (
                    tm.start.eval_at_frame(f),
                    tm.end.eval_at_frame(f),
                    tm.offset.eval_at_frame(f),
                ),
                None => (tm.start.initial(), tm.end.initial(), tm.offset.initial()),
            };
            let (meet_dist, meet_at_seam) = eval_trim_meet_dist(
                my_len, cum_before, total_len, s_pct, e_pct, o_deg, is_closed,
            );
            let meet_pt = point_at_arclen(&segs, meet_dist, start_pt);
            let iv = eval_trim_intervals(my_len, cum_before, total_len, s_pct, e_pct, o_deg);
            let pieces = trim_path_cmds_pieces(&cmds, &segs, my_len, is_closed, iv);
            TrimFillSample {
                total_len: my_len,
                start_pt,
                end_pt,
                meet_pt,
                meet_at_seam,
                pieces,
            }
        };

        let any_animated = scope_geoms.iter().enumerate().any(|(j, g)| {
            let global_j = scope_offset + j;
            g.morph.as_ref().is_some_and(|k| k.len() >= 2)
                || g.geom_anim.is_some()
                || compose_effective_trim(trims, global_j).is_some_and(|tm_cow| {
                    let tm = tm_cow.as_ref();
                    tm.start.is_animated()
                        || tm.end.is_animated()
                        || tm.offset.is_animated()
                        || (tm.individually
                            && all_geoms[..tm.geom_count.min(all_geoms.len())]
                                .iter()
                                .chain(&tm.ext_before_geoms)
                                .chain(&tm.ext_after_geoms)
                                .any(|sg| {
                                    sg.morph.as_ref().is_some_and(|k| k.len() >= 2)
                                        || sg.geom_anim.is_some()
                                }))
                })
        });

        if !any_animated || self.duration <= 1e-4 {
            let mut combined = Vec::new();
            for j in 0..scope_geoms.len() {
                let sample = eval_trimmed_subpath_sample(j, None);
                for (piece, _) in sample.pieces {
                    combined.extend(piece);
                }
            }
            if combined.len() > MAX_CMDS {
                self.payload_too_large = true;
                shape.fill = IrPaint::None;
                shape.geom = IrGeom::Path(Vec::new());
            } else if combined.is_empty() {
                shape.fill = IrPaint::None;
                shape.geom = IrGeom::Path(Vec::new());
            } else {
                shape.geom = IrGeom::Path(combined);
            }
            return;
        }

        // Fast path: all trimmed subpaths are statically zero-span across all frames.
        let all_static_zero = scope_geoms.iter().enumerate().all(|(j, _)| {
            let global_j = scope_offset + j;
            compose_effective_trim(trims, global_j)
                .is_some_and(|tm| trim_static_zero_or_full_pct(tm.as_ref()) == Some(TrimRegime::Zero))
        });
        if all_static_zero {
            shape.fill = IrPaint::None;
            shape.geom = IrGeom::Path(Vec::new());
            return;
        }

        let mut kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
        let mut extra_fill_knots: Vec<(f32, IrSegEasing)> = Vec::new();
        let mut extra_budget = (MAX_KEYFRAMES / 4).min(512);
        for (j, g) in scope_geoms.iter().enumerate() {
            let global_j = scope_offset + j;
            if let Some(kfs) = &g.morph {
                kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
            }
            if let Some(ga) = &g.geom_anim {
                ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
            }
            if let Some(tm_cow) = compose_effective_trim(trims, global_j) {
                let tm = tm_cow.as_ref();
                if tm.individually {
                    for sg in tm.ext_before_geoms.iter().chain(&tm.ext_after_geoms) {
                        if let Some(kfs) = &sg.morph {
                            kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
                        }
                        if let Some(ga) = &sg.geom_anim {
                            ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
                        }
                    }
                }
                for (prop, step_thresh) in [
                    (&tm.start, 5.0f32),
                    (&tm.end, 5.0f32),
                    (&tm.offset, 30.0f32),
                ] {
                    kf_lists.push(prop.keyframes.iter().map(|k| (k.frame, k.easing)).collect());
                    // Subdivide fast `offset` rotations (e.g. 0->360 deg in 2 frames), large
                    // `start`/`end` sweeps, and modulo-360 wrap boundaries.
                    for pair in prop.keyframes.windows(2) {
                        let (a, b) = (&pair[0], &pair[1]);
                        if matches!(a.easing, IrSegEasing::Discrete)
                            || (b.frame - a.frame).abs() <= 1e-5
                        {
                            continue;
                        }
                        let (y_lo, y_hi) = easing_value_range(a.easing);
                        let delta = (f64::from(b.value) - f64::from(a.value)).abs()
                            * (y_hi - y_lo).max(1.0);
                        let needed = (delta / f64::from(step_thresh)).ceil() as usize;
                        let crosses_mod = step_thresh == 30.0
                            && (f64::from(a.value) / 360.0).floor()
                                != (f64::from(b.value) / 360.0).floor();
                        let desired = if crosses_mod { needed.max(2) } else { needed };
                        if desired > 1 && extra_budget > 0 {
                            let steps = desired.min(32).min(extra_budget + 1);
                            for s in 1..steps {
                                if extra_budget == 0 {
                                    break;
                                }
                                extra_budget -= 1;
                                let sf = a.frame + (b.frame - a.frame) * (s as f32 / steps as f32);
                                extra_fill_knots.push((sf, IrSegEasing::Linear));
                            }
                        }
                    }
                }
                if tm.start.is_animated() || tm.end.is_animated() {
                    let stretch_abs = if time_stretch.abs() > 1e-5 {
                        time_stretch.abs()
                    } else {
                        1.0
                    };
                    let fill_eps =
                        ((self.comp_op - self.comp_ip).abs() / stretch_abs * 1e-4).max(1e-3);
                    let mut dummy_brackets = Vec::new();
                    collect_dual_trim_zero_crossings(
                        &tm.start,
                        &tm.end,
                        1e-3,
                        lowered_geom_len_at(g, None),
                        fill_eps,
                        &mut extra_fill_knots,
                        &mut dummy_brackets,
                    );
                }
                if tm.individually {
                    let k_scope = tm.geom_count.min(all_geoms.len());
                    let eval_u_bounds = |f: f32| -> (f64, f64) {
                        let mut before = 0.0f32;
                        let mut total = 0.0f32;
                        let mut my_l = 0.0f32;
                        for (i, sg) in all_geoms[..k_scope].iter().enumerate() {
                            let li = lowered_geom_len_at(sg, Some(f));
                            if i < j {
                                before += li;
                            } else if i == j {
                                my_l = li;
                            }
                            total += li;
                        }
                        if total > 1e-4 {
                            (
                                f64::from(before) / f64::from(total),
                                f64::from(before + my_l) / f64::from(total),
                            )
                        } else {
                            (0.0, 0.0)
                        }
                    };
                    collect_m2_subpath_boundary_knots(tm, eval_u_bounds, &mut extra_fill_knots);
                    for sg in &all_geoms[..k_scope] {
                        if let Some(kfs) = &sg.morph {
                            kf_lists.push(kfs.iter().map(|k| (k.frame, k.easing)).collect());
                        }
                        if let Some(ga) = &sg.geom_anim {
                            ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
                        }
                    }
                } else if !lowered_geom_cmds_at(g, None)
                    .iter()
                    .any(|c| matches!(c, IrPathCmd::Close))
                {
                    // Sample open-path wrap crossings (`start+offset` / `end+offset` passing 0/1)
                    // so `Single -> Wrap -> Single` transitions never interpolate across the canvas.
                    collect_m2_subpath_boundary_knots(tm, |_| (0.0, 1.0), &mut extra_fill_knots);
                }
            }
        }
        if !extra_fill_knots.is_empty() {
            kf_lists.push(extra_fill_knots);
        }
        let refs: Vec<&[(f32, IrSegEasing)]> = kf_lists.iter().map(Vec::as_slice).collect();
        let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);

        // Evaluate all knots first, then assign 2 fixed-identity slots per geometry by geometric
        // continuity across adjacent frames so Single<->Wrap transitions keep existing contours
        // in their original slot and Zero trims shrink to the actual meeting point on the path.
        const SAMPLES_PER_SLOT: usize = 24;
        let geom_count = scope_geoms.len();
        let knot_count = knots.len();
        let mut samples: Vec<Vec<TrimFillSample>> = Vec::with_capacity(knot_count);
        for knot in &knots {
            let mut row = Vec::with_capacity(geom_count);
            for j in 0..geom_count {
                row.push(eval_trimmed_subpath_sample(j, Some(knot.local_frame)));
            }
            samples.push(row);
        }

        // `slot_iv[k][j][s]` holds the arc-length interval assigned to slot `s`, and
        // `slot_piece_idx[k][j][s]` holds the index into `samples[k][j].pieces`.
        let mut slot_iv: Vec<Vec<[Option<(f32, f32)>; 2]>> =
            vec![vec![[None, None]; geom_count]; knot_count];
        let mut slot_piece_idx: Vec<Vec<[Option<usize>; 2]>> =
            vec![vec![[None, None]; geom_count]; knot_count];
        for j in 0..geom_count {
            let mut prev_iv: [Option<(f32, f32)>; 2] = [None, None];
            for k in 0..knot_count {
                if k > 0 && knots[k - 1].is_pre_jump {
                    prev_iv = [None, None];
                }
                let pieces = &samples[k][j].pieces;
                match pieces.len() {
                    0 => {
                        prev_iv = [None, None];
                    }
                    1 => {
                        let iv = pieces[0].1;
                        let s = match (prev_iv[0], prev_iv[1]) {
                            (Some((a0, b0)), Some((a1, b1))) => {
                                let d0 = (iv.0 - a0).abs() + (iv.1 - b0).abs();
                                let d1 = (iv.0 - a1).abs() + (iv.1 - b1).abs();
                                usize::from(d1 < d0)
                            }
                            (Some(_), None) => 0,
                            (None, Some(_)) => 1,
                            (None, None) => 0,
                        };
                        slot_iv[k][j][s] = Some(iv);
                        slot_piece_idx[k][j][s] = Some(0);
                        prev_iv = [None, None];
                        prev_iv[s] = Some(iv);
                    }
                    _ => {
                        let iv_head = pieces[0].1;
                        let iv_tail = pieces[1].1;
                        let cost_a = prev_iv[0]
                            .map_or(0.0, |(a, b)| (iv_head.0 - a).abs() + (iv_head.1 - b).abs())
                            + prev_iv[1]
                                .map_or(0.0, |(a, b)| (iv_tail.0 - a).abs() + (iv_tail.1 - b).abs());
                        let cost_b = prev_iv[0]
                            .map_or(0.0, |(a, b)| (iv_tail.0 - a).abs() + (iv_tail.1 - b).abs())
                            + prev_iv[1]
                                .map_or(0.0, |(a, b)| (iv_head.0 - a).abs() + (iv_head.1 - b).abs());
                        if cost_b < cost_a {
                            slot_iv[k][j] = [Some(iv_tail), Some(iv_head)];
                            slot_piece_idx[k][j] = [Some(1), Some(0)];
                            prev_iv = [Some(iv_tail), Some(iv_head)];
                        } else {
                            slot_iv[k][j] = [Some(iv_head), Some(iv_tail)];
                            slot_piece_idx[k][j] = [Some(0), Some(1)];
                            prev_iv = [Some(iv_head), Some(iv_tail)];
                        }
                    }
                }
            }
        }

        let mut morph_kfs = Vec::with_capacity(knot_count);
        let mut any_non_empty = false;
        for (k, knot) in knots.iter().enumerate() {
            let mut combined = Vec::with_capacity(geom_count * 2 * (SAMPLES_PER_SLOT + 1));
            let mut combined_after: Option<Vec<IrPathCmd>> = None;
            let resolve_empty_anchor = |sample: &TrimFillSample, s: usize, iv: Option<(f32, f32)>| {
                if sample.pieces.is_empty() {
                    if sample.meet_at_seam
                        && let Some((na, nb)) = iv
                    {
                        if na <= (sample.total_len - nb) {
                            sample.start_pt
                        } else {
                            sample.end_pt
                        }
                    } else {
                        sample.meet_pt
                    }
                } else {
                    match iv {
                        Some((na, nb)) => {
                            if na <= 1e-4 {
                                sample.start_pt
                            } else if nb >= sample.total_len - 1e-4 {
                                sample.end_pt
                            } else {
                                sample.meet_pt
                            }
                        }
                        None => {
                            if s == 0 {
                                sample.start_pt
                            } else {
                                sample.end_pt
                            }
                        }
                    }
                }
            };
            let mut needs_seam_split = false;
            for (j, sample) in samples[k].iter().enumerate() {
                if sample.pieces.is_empty() && sample.meet_at_seam {
                    for s in [0usize, 1] {
                        let prev_iv = if k > 0 && !knots[k - 1].is_pre_jump {
                            slot_iv[k - 1][j][s]
                        } else {
                            None
                        };
                        let next_iv = if !knot.is_pre_jump && k + 1 < knot_count {
                            slot_iv[k + 1][j][s]
                        } else {
                            None
                        };
                        if prev_iv.is_some() && next_iv.is_some() {
                            let p_pt = resolve_empty_anchor(sample, s, prev_iv);
                            let n_pt = resolve_empty_anchor(sample, s, next_iv);
                            if (p_pt.0 - n_pt.0).d_hypot(p_pt.1 - n_pt.1) > 1e-3 {
                                needs_seam_split = true;
                            }
                        }
                    }
                }
            }
            if needs_seam_split {
                combined_after = Some(Vec::with_capacity(geom_count * 2 * (SAMPLES_PER_SLOT + 1)));
            }
            for j in 0..geom_count {
                let sample = &samples[k][j];
                if !sample.pieces.is_empty() {
                    any_non_empty = true;
                }
                for s in 0..2 {
                    if let Some(pidx) = slot_piece_idx[k][j][s] {
                        resample_one_subpath(
                            &sample.pieces[pidx].0,
                            sample.meet_pt,
                            SAMPLES_PER_SLOT,
                            &mut combined,
                        );
                        if let Some(after) = combined_after.as_mut() {
                            resample_one_subpath(
                                &sample.pieces[pidx].0,
                                sample.meet_pt,
                                SAMPLES_PER_SLOT,
                                after,
                            );
                        }
                    } else {
                        let next_iv = if !knot.is_pre_jump && k + 1 < knot_count {
                            slot_iv[k + 1][j][s]
                        } else {
                            None
                        };
                        let prev_neighbor_iv = if k > 0 && !knots[k - 1].is_pre_jump {
                            slot_iv[k - 1][j][s]
                        } else {
                            None
                        };
                        if let Some(after) = combined_after.as_mut() {
                            let left_pt =
                                resolve_empty_anchor(sample, s, prev_neighbor_iv.or(next_iv));
                            let right_pt =
                                resolve_empty_anchor(sample, s, next_iv.or(prev_neighbor_iv));
                            resample_one_subpath(&[], left_pt, SAMPLES_PER_SLOT, &mut combined);
                            resample_one_subpath(&[], right_pt, SAMPLES_PER_SLOT, after);
                        } else {
                            let fallback_pt =
                                resolve_empty_anchor(sample, s, next_iv.or(prev_neighbor_iv));
                            resample_one_subpath(&[], fallback_pt, SAMPLES_PER_SLOT, &mut combined);
                        }
                    }
                }
            }
            if combined.len() > MAX_CMDS {
                self.payload_too_large = true;
                shape.fill = IrPaint::None;
                return;
            }
            let prev_disc = morph_kfs
                .last()
                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
            let t_ms = self.u_to_ms(f64::from(knot.u), prev_disc);
            if let Some(after) = combined_after {
                morph_kfs.push(IrKeyframe {
                    time_ms: t_ms,
                    value: IrTrackValue::PathCmds(combined),
                    easing: IrSegEasing::Discrete,
                });
                morph_kfs.push(IrKeyframe {
                    time_ms: t_ms,
                    value: IrTrackValue::PathCmds(after),
                    easing: if knot.is_pre_jump {
                        IrSegEasing::Discrete
                    } else {
                        IrSegEasing::Linear
                    },
                });
            } else {
                morph_kfs.push(IrKeyframe {
                    time_ms: t_ms,
                    value: IrTrackValue::PathCmds(combined),
                    easing: if knot.is_pre_jump {
                        IrSegEasing::Discrete
                    } else {
                        IrSegEasing::Linear
                    },
                });
            }
        }
        if !any_non_empty {
            shape.fill = IrPaint::None;
            shape.geom = IrGeom::Path(Vec::new());
            return;
        }
        if let Some(IrKeyframe {
            value: IrTrackValue::PathCmds(first),
            ..
        }) = morph_kfs.first()
        {
            shape.geom = IrGeom::Path(first.clone());
        }
        if let Some(tr) = finalize_track(
            shape_id,
            IrChannel::PathMorph,
            self.comp_timing(),
            morph_kfs,
        ) {
            self.tracks.push(tr);
        }
    }

    fn emit_geom_anim_tracks(
        &mut self,
        shape_id: u32,
        ga: &GeomAnim,
        time_offset: f32,
        time_stretch: f32,
    ) {
        if self.duration <= 1e-4 {
            return;
        }

        match ga {
            GeomAnim::Rect { p, s, r } => {
                // RectW / RectH depend solely on `s`; preserve exact per-axis easings when non-negative,
                // and insert exact zero-crossing knots whenever size crosses 0.
                if s.is_animated() {
                    let sx = s.axis_keyframes(0);
                    let sy = s.axis_keyframes(1);
                    let wk = self.build_clamped_nonneg_scalar_kfs(
                        &sx,
                        time_offset,
                        time_stretch,
                        |v| v,
                    );
                    if let Some(tr) =
                        finalize_track(shape_id, IrChannel::RectW, self.comp_timing(), wk)
                    {
                        self.tracks.push(tr);
                    }
                    let hk = self.build_clamped_nonneg_scalar_kfs(
                        &sy,
                        time_offset,
                        time_stretch,
                        |v| v,
                    );
                    if let Some(tr) =
                        finalize_track(shape_id, IrChannel::RectH, self.comp_timing(), hk)
                    {
                        self.tracks.push(tr);
                    }
                }

                // RectX / RectY: preserve exact per-axis easings when only one of `p` or `s` animates
                // without spatial Bezier tangents; otherwise sample at dense knots.
                if p.is_animated() && !s.is_animated() && !p.has_spatial() {
                    let [w0, h0] = s.initial();
                    let hw = w0.max(0.0) * 0.5;
                    let hh = h0.max(0.0) * 0.5;
                    let px = p.axis_keyframes(0);
                    let py = p.axis_keyframes(1);
                    let xk = self.clip_keyframes_to_window(
                        &px,
                        time_offset,
                        time_stretch,
                        |a, b, t| a + (b - a) * t,
                        |v| IrTrackValue::Scalar(*v - hw),
                    );
                    let yk = self.clip_keyframes_to_window(
                        &py,
                        time_offset,
                        time_stretch,
                        |a, b, t| a + (b - a) * t,
                        |v| IrTrackValue::Scalar(*v - hh),
                    );
                    if let Some(tr) =
                        finalize_track(shape_id, IrChannel::RectX, self.comp_timing(), xk)
                    {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) =
                        finalize_track(shape_id, IrChannel::RectY, self.comp_timing(), yk)
                    {
                        self.tracks.push(tr);
                    }
                } else if s.is_animated() && !p.is_animated() {
                    let [cx0, cy0] = p.initial();
                    let sx = s.axis_keyframes(0);
                    let sy = s.axis_keyframes(1);
                    let xk = self.build_clamped_nonneg_scalar_kfs(
                        &sx,
                        time_offset,
                        time_stretch,
                        |v| cx0 - v * 0.5,
                    );
                    let yk = self.build_clamped_nonneg_scalar_kfs(
                        &sy,
                        time_offset,
                        time_stretch,
                        |v| cy0 - v * 0.5,
                    );
                    if let Some(tr) =
                        finalize_track(shape_id, IrChannel::RectX, self.comp_timing(), xk)
                    {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) =
                        finalize_track(shape_id, IrChannel::RectY, self.comp_timing(), yk)
                    {
                        self.tracks.push(tr);
                    }
                } else if p.is_animated() {
                    let pk = p.sample_knot_pairs();
                    let sk = s.sample_knot_pairs();
                    let knots =
                        self.collect_sample_knots(&[&pk, &sk], time_offset, time_stretch, true);
                    let mut xk = Vec::with_capacity(knots.len());
                    let mut yk = Vec::with_capacity(knots.len());
                    for knot in &knots {
                        let [cx, cy] = p.eval_at_frame(knot.local_frame);
                        let [w, h] = s.eval_at_frame(knot.local_frame);
                        let easing = if knot.is_pre_jump {
                            IrSegEasing::Discrete
                        } else {
                            IrSegEasing::Linear
                        };
                        let prev_disc = xk
                            .last()
                            .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
                        let t_ms = self.u_to_ms(f64::from(knot.u), prev_disc);
                        xk.push(IrKeyframe {
                            time_ms: t_ms,
                            value: IrTrackValue::Scalar(cx - w.max(0.0) * 0.5),
                            easing,
                        });
                        yk.push(IrKeyframe {
                            time_ms: t_ms,
                            value: IrTrackValue::Scalar(cy - h.max(0.0) * 0.5),
                            easing,
                        });
                    }
                    if let Some(tr) =
                        finalize_track(shape_id, IrChannel::RectX, self.comp_timing(), xk)
                    {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) =
                        finalize_track(shape_id, IrChannel::RectY, self.comp_timing(), yk)
                    {
                        self.tracks.push(tr);
                    }
                }

                // RectRx / RectRy: clamp uniformly to `min(w, h) * 0.5` AFTER interpolation.
                if r.is_animated() || (s.is_animated() && r.initial() > 1e-4) {
                    let [w0, h0] = s.initial();
                    let max_r0 = (w0.min(h0) * 0.5).max(0.0);
                    let r_stays_in_bounds =
                        !s.is_animated() && scalar_kfs_stay_in_range(&r.keyframes, 0.0, max_r0);
                    if r.is_animated() && r_stays_in_bounds {
                        let rk = self.clip_keyframes_to_window(
                            &r.keyframes,
                            time_offset,
                            time_stretch,
                            |a, b, t| a + (b - a) * t,
                            |v| IrTrackValue::Scalar(v.clamp(0.0, max_r0)),
                        );
                        if let Some(tr) = finalize_track(
                            shape_id,
                            IrChannel::RectRx,
                            self.comp_timing(),
                            rk.clone(),
                        ) {
                            self.tracks.push(tr);
                        }
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::RectRy, self.comp_timing(), rk)
                        {
                            self.tracks.push(tr);
                        }
                    } else {
                        let sk = s.sample_knot_pairs();
                        let mut rk_pairs: Vec<(f32, IrSegEasing)> =
                            r.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                        // Insert exact clamp-crossing frames for linear segments exceeding `max_r0`
                        // when size is static, so `min(lerp(0, 40, t), 20)` hits the knee exactly.
                        if !s.is_animated() && r.is_animated() {
                            for pair in r.keyframes.windows(2) {
                                let (a, b) = (&pair[0], &pair[1]);
                                if matches!(a.easing, IrSegEasing::Linear)
                                    && ((a.value < max_r0 && b.value > max_r0)
                                        || (a.value > max_r0 && b.value < max_r0))
                                {
                                    let frac = (max_r0 - a.value) / (b.value - a.value);
                                    let f_cross = a.frame + frac * (b.frame - a.frame);
                                    rk_pairs.push((f_cross, IrSegEasing::Linear));
                                }
                            }
                        } else if s.is_animated() {
                            // Insert exact `w == h` and `half_dim == r` crossing knots on linear
                            // size segments so `min(r, w/2, h/2)` hits the peak/knee frame cleanly.
                            for pair in s.keyframes.windows(2) {
                                let (a, b) = (&pair[0], &pair[1]);
                                if !matches!(a.easing, IrSegEasing::Linear) || b.frame <= a.frame {
                                    continue;
                                }
                                let da = a.value[0] - a.value[1];
                                let db = b.value[0] - b.value[1];
                                if (da < 0.0 && db > 0.0) || (da > 0.0 && db < 0.0) {
                                    let frac = da / (da - db);
                                    rk_pairs.push((
                                        a.frame + frac * (b.frame - a.frame),
                                        IrSegEasing::Linear,
                                    ));
                                }
                                let ra = r.eval_at_frame(a.frame);
                                let rb = r.eval_at_frame(b.frame);
                                for axis in 0..2 {
                                    let ca = a.value[axis] * 0.5 - ra;
                                    let cb = b.value[axis] * 0.5 - rb;
                                    if (ca < 0.0 && cb > 0.0) || (ca > 0.0 && cb < 0.0) {
                                        let frac = ca / (ca - cb);
                                        rk_pairs.push((
                                            a.frame + frac * (b.frame - a.frame),
                                            IrSegEasing::Linear,
                                        ));
                                    }
                                }
                            }
                        }
                        let knots = self.collect_sample_knots(
                            &[&sk, &rk_pairs],
                            time_offset,
                            time_stretch,
                            true,
                        );
                        let mut rk = Vec::with_capacity(knots.len());
                        for knot in &knots {
                            let [w, h] = s.eval_at_frame(knot.local_frame);
                            let rad = r
                                .eval_at_frame(knot.local_frame)
                                .clamp(0.0, (w.max(0.0).min(h.max(0.0)) * 0.5).max(0.0));
                            let easing = if knot.is_pre_jump {
                                IrSegEasing::Discrete
                            } else {
                                IrSegEasing::Linear
                            };
                            let prev_disc = rk
                                .last()
                                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
                            rk.push(IrKeyframe {
                                time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                                value: IrTrackValue::Scalar(rad),
                                easing,
                            });
                        }
                        if let Some(tr) = finalize_track(
                            shape_id,
                            IrChannel::RectRx,
                            self.comp_timing(),
                            rk.clone(),
                        ) {
                            self.tracks.push(tr);
                        }
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::RectRy, self.comp_timing(), rk)
                        {
                            self.tracks.push(tr);
                        }
                    }
                }
            }
            GeomAnim::Ellipse { p, s } => {
                // Ellipse center and radii are independent; preserve exact per-axis easings and discrete holds.
                if p.is_animated() {
                    if p.has_spatial() {
                        let pk = p.sample_knot_pairs();
                        let knots =
                            self.collect_sample_knots(&[&pk], time_offset, time_stretch, true);
                        let mut cxk = Vec::with_capacity(knots.len());
                        let mut cyk = Vec::with_capacity(knots.len());
                        for knot in &knots {
                            let [cx, cy] = p.eval_at_frame(knot.local_frame);
                            let easing = if knot.is_pre_jump {
                                IrSegEasing::Discrete
                            } else {
                                IrSegEasing::Linear
                            };
                            let prev_disc = cxk
                                .last()
                                .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
                            let t_ms = self.u_to_ms(f64::from(knot.u), prev_disc);
                            cxk.push(IrKeyframe {
                                time_ms: t_ms,
                                value: IrTrackValue::Scalar(cx),
                                easing,
                            });
                            cyk.push(IrKeyframe {
                                time_ms: t_ms,
                                value: IrTrackValue::Scalar(cy),
                                easing,
                            });
                        }
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::EllipseCx, self.comp_timing(), cxk)
                        {
                            self.tracks.push(tr);
                        }
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::EllipseCy, self.comp_timing(), cyk)
                        {
                            self.tracks.push(tr);
                        }
                    } else {
                        let px = p.axis_keyframes(0);
                        let py = p.axis_keyframes(1);
                        let cxk = self.clip_keyframes_to_window(
                            &px,
                            time_offset,
                            time_stretch,
                            |a, b, t| a + (b - a) * t,
                            |v| IrTrackValue::Scalar(*v),
                        );
                        let cyk = self.clip_keyframes_to_window(
                            &py,
                            time_offset,
                            time_stretch,
                            |a, b, t| a + (b - a) * t,
                            |v| IrTrackValue::Scalar(*v),
                        );
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::EllipseCx, self.comp_timing(), cxk)
                        {
                            self.tracks.push(tr);
                        }
                        if let Some(tr) =
                            finalize_track(shape_id, IrChannel::EllipseCy, self.comp_timing(), cyk)
                        {
                            self.tracks.push(tr);
                        }
                    }
                }
                if s.is_animated() {
                    let sx = s.axis_keyframes(0);
                    let sy = s.axis_keyframes(1);
                    let rxk = self.build_clamped_nonneg_scalar_kfs(
                        &sx,
                        time_offset,
                        time_stretch,
                        |v| v * 0.5,
                    );
                    let ryk = self.build_clamped_nonneg_scalar_kfs(
                        &sy,
                        time_offset,
                        time_stretch,
                        |v| v * 0.5,
                    );
                    if let Some(tr) =
                        finalize_track(shape_id, IrChannel::EllipseRx, self.comp_timing(), rxk)
                    {
                        self.tracks.push(tr);
                    }
                    if let Some(tr) =
                        finalize_track(shape_id, IrChannel::EllipseRy, self.comp_timing(), ryk)
                    {
                        self.tracks.push(tr);
                    }
                }
            }
            GeomAnim::PolyStar { .. } => {
                let mut kf_lists: Vec<Vec<(f32, IrSegEasing)>> = Vec::new();
                ga.for_each_keyframe_list(&mut |list| kf_lists.push(list.to_vec()));
                let refs: Vec<&[(f32, IrSegEasing)]> =
                    kf_lists.iter().map(Vec::as_slice).collect();
                let knots = self.collect_sample_knots(&refs, time_offset, time_stretch, true);
                let mut kfs: Vec<IrKeyframe> = Vec::with_capacity(knots.len());
                for knot in &knots {
                    let mut cmds = Vec::new();
                    ga.append_fixed_topology_cmds(knot.local_frame, &mut cmds);
                    if let Some(prev_kf) = kfs.last_mut()
                        && let IrTrackValue::PathCmds(prev_cmds) = &prev_kf.value
                        && (prev_cmds.len() != cmds.len() || !cmds_tags_match(prev_cmds, &cmds))
                    {
                        prev_kf.easing = IrSegEasing::Discrete;
                    }
                    let prev_disc = kfs
                        .last()
                        .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
                    kfs.push(IrKeyframe {
                        time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                        value: IrTrackValue::PathCmds(cmds),
                        easing: if knot.is_pre_jump {
                            IrSegEasing::Discrete
                        } else {
                            IrSegEasing::Linear
                        },
                    });
                }
                if let Some(tr) =
                    finalize_track(shape_id, IrChannel::PathMorph, self.comp_timing(), kfs)
                {
                    self.tracks.push(tr);
                }
            }
        }
    }

    fn collect_sample_knots(
        &self,
        lists: &[&[(f32, IrSegEasing)]],
        time_offset: f32,
        time_stretch: f32,
        dense: bool,
    ) -> Vec<SampleKnot> {
        let stretch = if time_stretch.abs() > 1e-5 {
            time_stretch
        } else {
            1.0
        };
        let u_to_lf = |u: f32| -> f32 {
            (((self.comp_ip as f64 + (u as f64) * (self.comp_op as f64 - self.comp_ip as f64))
                - time_offset as f64)
                / stretch as f64) as f32
        };
        let mut raw = vec![
            SampleKnot {
                u: 0.0,
                local_frame: u_to_lf(0.0),
                is_source: false,
                is_pre_jump: false,
                is_bracket: false,
            },
            SampleKnot {
                u: 1.0,
                local_frame: u_to_lf(1.0),
                is_source: false,
                is_pre_jump: false,
                is_bracket: false,
            },
        ];
        let rev_eps = self.reversed_discrete_eps();
        let rev_eps_f64 = f64::from(rev_eps);
        let curved_seg_count: usize = if dense {
            lists
                .iter()
                .map(|list| {
                    list.iter()
                        .enumerate()
                        .filter(|&(idx, &(f, easing))| {
                            matches!(easing, IrSegEasing::CubicBezier(_) | IrSegEasing::Steps(..))
                                && list.get(idx + 1).is_some_and(|&(next_f, _)| {
                                    let u = self.frame_to_u_f64(f, time_offset, time_stretch);
                                    let next_u =
                                        self.frame_to_u_f64(next_f, time_offset, time_stretch);
                                    u.max(next_u).min(1.0) - u.min(next_u).max(0.0) > 1e-5
                                })
                        })
                        .count()
                })
                .sum()
        } else {
            0
        };
        let mut curved_sub_budget = (MAX_KEYFRAMES / 4).min(512);
        let sub_steps = curved_sub_budget
            .checked_div(curved_seg_count)
            .map_or(0, |q| (q + 1).clamp(2, 8));
        for list in lists {
            for (idx, &(f, easing)) in list.iter().enumerate() {
                let u = self.frame_to_u_f64(f, time_offset, time_stretch);
                if (-1e-12..=1.0 + 1e-12).contains(&u) {
                    raw.push(SampleKnot {
                        u: u.clamp(0.0, 1.0) as f32,
                        local_frame: f,
                        is_source: true,
                        is_pre_jump: false,
                        is_bracket: false,
                    });
                }
                if dense
                    && sub_steps >= 2
                    && curved_sub_budget > 0
                    && matches!(easing, IrSegEasing::CubicBezier(_) | IrSegEasing::Steps(..))
                    && let Some(&(next_f, _)) = list.get(idx + 1)
                {
                    let next_u = self.frame_to_u_f64(next_f, time_offset, time_stretch);
                    let lo = u.min(next_u).max(0.0);
                    let hi = u.max(next_u).min(1.0);
                    if hi - lo > 1e-5 {
                        for s in 1..sub_steps {
                            if curved_sub_budget == 0 {
                                break;
                            }
                            curved_sub_budget -= 1;
                            let su = (lo + (hi - lo) * (s as f64 / sub_steps as f64)) as f32;
                            raw.push(SampleKnot {
                                u: su,
                                local_frame: u_to_lf(su),
                                is_source: false,
                                is_pre_jump: false,
                                is_bracket: false,
                            });
                        }
                    }
                }
                if matches!(easing, IrSegEasing::Discrete)
                    && let Some(&(next_f, _)) = list.get(idx + 1)
                {
                    let next_u = self.frame_to_u_f64(next_f, time_offset, time_stretch);
                    if stretch > 0.0 && next_u > rev_eps_f64 && next_u <= 1.0 + 1e-12 {
                        let pre_u = (next_u.clamp(0.0, 1.0) as f32 - rev_eps)
                            .max(u.clamp(0.0, 1.0) as f32);
                        let mut pre_lf = u_to_lf(pre_u).max(f);
                        if pre_lf >= next_f {
                            pre_lf = next_f.next_down().max(f);
                        }
                        raw.push(SampleKnot {
                            u: pre_u,
                            local_frame: pre_lf,
                            is_source: true,
                            is_pre_jump: true,
                            is_bracket: false,
                        });
                        raw.push(SampleKnot {
                            u: next_u.clamp(0.0, 1.0) as f32,
                            local_frame: next_f,
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: false,
                        });
                    } else if stretch < 0.0 && (-1e-12..1.0 - rev_eps_f64).contains(&next_u) {
                        let jump_u = next_u.clamp(0.0, 1.0) as f32;
                        let post_u = (jump_u + rev_eps).min(u.clamp(0.0, 1.0) as f32);
                        let mut post_lf = u_to_lf(post_u).max(f);
                        if post_lf >= next_f {
                            post_lf = next_f.next_down().max(f);
                        }
                        raw.push(SampleKnot {
                            u: jump_u,
                            local_frame: next_f,
                            is_source: true,
                            is_pre_jump: true,
                            is_bracket: false,
                        });
                        raw.push(SampleKnot {
                            u: post_u,
                            local_frame: post_lf,
                            is_source: true,
                            is_pre_jump: false,
                            is_bracket: false,
                        });
                    }
                }
            }
        }
        if dense {
            for i in 1..24 {
                let u = i as f32 / 24.0;
                raw.push(SampleKnot {
                    u,
                    local_frame: u_to_lf(u),
                    is_source: false,
                    is_pre_jump: false,
                    is_bracket: false,
                });
            }
        }
        raw.sort_by(|a, b| {
            a.u.total_cmp(&b.u)
                .then_with(|| b.is_pre_jump.cmp(&a.is_pre_jump))
                .then_with(|| b.is_source.cmp(&a.is_source))
        });
        let mut out: Vec<SampleKnot> = Vec::with_capacity(raw.len());
        for k in raw {
            if let Some(prev) = out.last_mut()
                && (k.u - prev.u).abs() < 1e-6
            {
                if (k.is_pre_jump && !prev.is_pre_jump)
                    || (k.is_pre_jump == prev.is_pre_jump && k.is_source && !prev.is_source)
                {
                    *prev = k;
                }
                continue;
            }
            out.push(k);
        }
        out
    }

    // ------------------------------------------------------------------------
    // Track builders (with analytical [0, duration] window clipping)
    // ------------------------------------------------------------------------

    fn clip_keyframes_to_window<T: Clone>(
        &self,
        kfs_in: &[Kf<T>],
        time_offset: f32,
        time_stretch: f32,
        lerp: impl Fn(&T, &T, f32) -> T,
        to_val: impl Fn(&T) -> IrTrackValue,
    ) -> Vec<IrKeyframe> {
        if kfs_in.is_empty() || self.duration <= 1e-4 {
            return Vec::new();
        }
        let mut ordered: Vec<&Kf<T>> = kfs_in.iter().collect();
        ordered.sort_by(|a, b| a.frame.total_cmp(&b.frame));

        // 4th element is `rev_hold`: true when a forward `Discrete` hold was reversed by `sr < 0`,
        // meaning the value is `va` at `u == ua` and `vb` across `(ua, ub]`.
        let mapped: Vec<(f64, &T, IrSegEasing, bool)> = if time_stretch < 0.0 {
            // Reversed precomp (`sr < 0`): reverse chronological order and invert segment easings.
            let n = ordered.len();
            let mut rev = Vec::with_capacity(n);
            for rev_idx in 0..n {
                let src_idx = n - 1 - rev_idx;
                let kf = ordered[src_idx];
                let u = self.frame_to_u_f64(kf.frame, time_offset, time_stretch);
                let (seg_easing, rev_hold) = if src_idx > 0 {
                    let orig = ordered[src_idx - 1].easing;
                    if matches!(orig, IrSegEasing::Discrete) {
                        (IrSegEasing::Linear, true)
                    } else {
                        (reverse_easing(orig), false)
                    }
                } else {
                    (IrSegEasing::Linear, false)
                };
                rev.push((u, &kf.value, seg_easing, rev_hold));
            }
            rev
        } else {
            ordered
                .into_iter()
                .map(|kf| {
                    let u = self.frame_to_u_f64(kf.frame, time_offset, time_stretch);
                    (u, &kf.value, kf.easing, false)
                })
                .collect()
        };

        // Fast path: all keyframes already lie within [0.0, 1.0] and contain no reversed holds.
        let dur_ms = self.comp_dur_ms();
        let has_rev_hold = mapped.iter().any(|m| m.3);
        if !has_rev_hold && mapped[0].0 >= -1e-9 && mapped.last().unwrap().0 <= 1.0 + 1e-9 {
            let mut out = Vec::with_capacity(mapped.len());
            let mut prev_disc = false;
            for (u, v, easing, _) in mapped {
                let time_ms = self.u_to_ms(u, prev_disc);
                out.push(IrKeyframe {
                    time_ms,
                    value: to_val(v),
                    easing,
                });
                prev_disc = matches!(easing, IrSegEasing::Discrete);
            }
            return out;
        }

        // Completely before or after the composition window.
        if mapped.last().unwrap().0 <= 0.0 {
            return vec![IrKeyframe {
                time_ms: 0,
                value: to_val(mapped.last().unwrap().1),
                easing: IrSegEasing::Linear,
            }];
        }
        if mapped[0].0 >= 1.0 {
            return vec![IrKeyframe {
                time_ms: 0,
                value: to_val(mapped[0].1),
                easing: IrSegEasing::Linear,
            }];
        }

        let mut out: Vec<IrKeyframe> = Vec::with_capacity(mapped.len() + 8);
        let mut last_in_window: Option<(f64, &T, bool)> = None;

        for pair in mapped.windows(2) {
            let (ua, va, easing, rev_hold) = pair[0];
            let (ub, vb, _, _) = pair[1];
            if ub <= 0.0 || ua >= 1.0 {
                continue;
            }
            if rev_hold {
                // Reversed hold: `va` at `t_ms == start_ms`, then immediately `vb` on `(start_ms, hi_ms]`.
                let hi_ms = self.u_to_ms(ub.min(1.0), false);
                if ua < -1e-12 {
                    out.push(IrKeyframe {
                        time_ms: 0,
                        value: to_val(vb),
                        easing: IrSegEasing::Linear,
                    });
                } else {
                    let start_ms = self.u_to_ms(ua, false);
                    out.push(IrKeyframe {
                        time_ms: start_ms,
                        value: to_val(va),
                        easing: IrSegEasing::Discrete,
                    });
                    let after_ms = start_ms.saturating_add(1).min(hi_ms);
                    if after_ms > start_ms && after_ms < hi_ms {
                        out.push(IrKeyframe {
                            time_ms: after_ms,
                            value: to_val(vb),
                            easing: IrSegEasing::Linear,
                        });
                    }
                }
                if ub > 1.0 {
                    out.push(IrKeyframe {
                        time_ms: dur_ms,
                        value: to_val(vb),
                        easing: IrSegEasing::Linear,
                    });
                    last_in_window = None;
                } else {
                    last_in_window = Some((ub, vb, false));
                }
                continue;
            }
            if ua >= 0.0 && ub <= 1.0 {
                let prev_disc = out
                    .last()
                    .is_some_and(|k| matches!(k.easing, IrSegEasing::Discrete));
                out.push(IrKeyframe {
                    time_ms: self.u_to_ms(ua, prev_disc),
                    value: to_val(va),
                    easing,
                });
                last_in_window = Some((ub, vb, matches!(easing, IrSegEasing::Discrete)));
                continue;
            }
            // Segment crosses 0.0 and/or 1.0: clip analytically to [lo, hi].
            let lo = ua.max(0.0);
            let hi = ub.min(1.0);
            let span = ub - ua;
            if span <= 1e-12 {
                continue;
            }
            match easing {
                IrSegEasing::Linear => {
                    let t_lo = ((lo - ua) / span).clamp(0.0, 1.0) as f32;
                    let v_lo = lerp(va, vb, t_lo);
                    out.push(IrKeyframe {
                        time_ms: self.u_to_ms(lo, false),
                        value: to_val(&v_lo),
                        easing: IrSegEasing::Linear,
                    });
                    if ub > 1.0 {
                        let t_hi = ((1.0 - ua) / span).clamp(0.0, 1.0) as f32;
                        let v_hi = lerp(va, vb, t_hi);
                        out.push(IrKeyframe {
                            time_ms: dur_ms,
                            value: to_val(&v_hi),
                            easing: IrSegEasing::Linear,
                        });
                        last_in_window = None;
                    } else {
                        last_in_window = Some((ub, vb, false));
                    }
                }
                IrSegEasing::Discrete => {
                    out.push(IrKeyframe {
                        time_ms: self.u_to_ms(lo, false),
                        value: to_val(va),
                        easing: IrSegEasing::Discrete,
                    });
                    if ub > 1.0 {
                        out.push(IrKeyframe {
                            time_ms: dur_ms,
                            value: to_val(va),
                            easing: IrSegEasing::Linear,
                        });
                        last_in_window = None;
                    } else {
                        last_in_window = Some((ub, vb, true));
                    }
                }
                IrSegEasing::CubicBezier([x1, y1, x2, y2]) => {
                    let raw_lo = ((lo - ua) / span).clamp(0.0, 1.0);
                    let raw_hi = ((hi - ua) / span).clamp(0.0, 1.0);
                    if let Some((y_lo, y_hi, clipped_cb)) =
                        clip_cubic_bezier_easing(x1, y1, x2, y2, raw_lo, raw_hi)
                    {
                        let v_lo = lerp(va, vb, y_lo);
                        out.push(IrKeyframe {
                            time_ms: self.u_to_ms(lo, false),
                            value: to_val(&v_lo),
                            easing: IrSegEasing::CubicBezier(clipped_cb),
                        });
                        if ub > 1.0 {
                            let v_hi = lerp(va, vb, y_hi);
                            out.push(IrKeyframe {
                                time_ms: dur_ms,
                                value: to_val(&v_hi),
                                easing: IrSegEasing::Linear,
                            });
                            last_in_window = None;
                        } else {
                            last_in_window = Some((ub, vb, false));
                        }
                    } else {
                        const CLIP_STEPS: usize = 32;
                        for s in 0..CLIP_STEPS {
                            let u = lo + (hi - lo) * (s as f64 / CLIP_STEPS as f64);
                            let raw = ((u - ua) / span).clamp(0.0, 1.0) as f32;
                            let t = easing.evaluate(raw);
                            let v = lerp(va, vb, t);
                            out.push(IrKeyframe {
                                time_ms: self.u_to_ms(u, false),
                                value: to_val(&v),
                                easing: IrSegEasing::Linear,
                            });
                        }
                        if ub > 1.0 {
                            let raw = ((1.0 - ua) / span).clamp(0.0, 1.0) as f32;
                            let t = easing.evaluate(raw);
                            let v = lerp(va, vb, t);
                            out.push(IrKeyframe {
                                time_ms: dur_ms,
                                value: to_val(&v),
                                easing: IrSegEasing::Linear,
                            });
                            last_in_window = None;
                        } else {
                            last_in_window = Some((ub, vb, false));
                        }
                    }
                }
                IrSegEasing::Steps(..) => {
                    const CLIP_STEPS: usize = 16;
                    for s in 0..CLIP_STEPS {
                        let u = lo + (hi - lo) * (s as f64 / CLIP_STEPS as f64);
                        let raw = ((u - ua) / span).clamp(0.0, 1.0) as f32;
                        let t = easing.evaluate(raw);
                        let v = lerp(va, vb, t);
                        out.push(IrKeyframe {
                            time_ms: self.u_to_ms(u, false),
                            value: to_val(&v),
                            easing: IrSegEasing::Linear,
                        });
                    }
                    if ub > 1.0 {
                        let raw = ((1.0 - ua) / span).clamp(0.0, 1.0) as f32;
                        let t = easing.evaluate(raw);
                        let v = lerp(va, vb, t);
                        out.push(IrKeyframe {
                            time_ms: dur_ms,
                            value: to_val(&v),
                            easing: IrSegEasing::Linear,
                        });
                        last_in_window = None;
                    } else {
                        last_in_window = Some((ub, vb, false));
                    }
                }
            }
        }

        if let Some((u_end, v_end, after_disc)) = last_in_window {
            out.push(IrKeyframe {
                time_ms: self.u_to_ms(u_end, after_disc),
                value: to_val(v_end),
                easing: IrSegEasing::Linear,
            });
        }
        out
    }

    fn build_scalar_track(
        &self,
        node_id: u32,
        channel: IrChannel,
        prop: &ScalarProp,
        scale: f32,
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<IrTrack> {
        if !prop.is_animated() || self.duration <= 1e-4 {
            return None;
        }
        let kfs = self.clip_keyframes_to_window(
            &prop.keyframes,
            time_offset,
            time_stretch,
            |a, b, t| a + (b - a) * t,
            |v| IrTrackValue::Scalar(*v * scale),
        );
        finalize_track(node_id, channel, self.comp_timing(), kfs)
    }

    fn build_translate_axis_track(
        &self,
        node_id: u32,
        prop: &ScalarProp,
        is_x: bool,
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<IrTrack> {
        if !prop.is_animated() || self.duration <= 1e-4 {
            return None;
        }
        let kfs = self.clip_keyframes_to_window(
            &prop.keyframes,
            time_offset,
            time_stretch,
            |a, b, t| a + (b - a) * t,
            |v| IrTrackValue::Vec2(if is_x { [*v, 0.0] } else { [0.0, *v] }),
        );
        finalize_track(
            node_id,
            IrChannel::Transform {
                op: IrTransformOp::Translate,
                origin: [0.0, 0.0],
                additive: true,
            },
            self.comp_timing(),
            kfs,
        )
    }

    fn emit_vec2_transform_tracks(
        &mut self,
        node_id: u32,
        op: IrTransformOp,
        prop: &Vec2Prop,
        scale: [f32; 2],
        time_offset: f32,
        time_stretch: f32,
    ) -> bool {
        if !prop.is_animated() || self.duration <= 1e-4 {
            return false;
        }
        if prop.has_spatial() {
            let pk = prop.sample_knot_pairs();
            let knots = self.collect_sample_knots(&[&pk], time_offset, time_stretch, true);
            let mut kfs = Vec::with_capacity(knots.len());
            for knot in &knots {
                let v = prop.eval_at_frame(knot.local_frame);
                let easing = if knot.is_pre_jump {
                    IrSegEasing::Discrete
                } else {
                    IrSegEasing::Linear
                };
                let prev_disc = kfs
                    .last()
                    .is_some_and(|k: &IrKeyframe| matches!(k.easing, IrSegEasing::Discrete));
                kfs.push(IrKeyframe {
                    time_ms: self.u_to_ms(f64::from(knot.u), prev_disc),
                    value: IrTrackValue::Vec2([v[0] * scale[0], v[1] * scale[1]]),
                    easing,
                });
            }
            if let Some(tr) = finalize_track(
                node_id,
                IrChannel::Transform {
                    op,
                    origin: [0.0, 0.0],
                    additive: true,
                },
                self.comp_timing(),
                kfs,
            ) {
                self.tracks.push(tr);
                return true;
            }
            return false;
        }
        if prop.has_split_easing() && matches!(op, IrTransformOp::Translate | IrTransformOp::Scale) {
            let neutral = if matches!(op, IrTransformOp::Scale) {
                1.0
            } else {
                0.0
            };
            let x_kfs = prop.axis_keyframes(0);
            let y_kfs = prop.axis_keyframes(1);
            let tx = self.clip_keyframes_to_window(
                &x_kfs,
                time_offset,
                time_stretch,
                |a, b, t| a + (b - a) * t,
                |v| IrTrackValue::Vec2([*v * scale[0], neutral]),
            );
            let ty = self.clip_keyframes_to_window(
                &y_kfs,
                time_offset,
                time_stretch,
                |a, b, t| a + (b - a) * t,
                |v| IrTrackValue::Vec2([neutral, *v * scale[1]]),
            );
            let mut emitted = false;
            if let Some(tr) = finalize_track(
                node_id,
                IrChannel::Transform {
                    op,
                    origin: [0.0, 0.0],
                    additive: true,
                },
                self.comp_timing(),
                tx,
            ) {
                self.tracks.push(tr);
                emitted = true;
            }
            if let Some(tr) = finalize_track(
                node_id,
                IrChannel::Transform {
                    op,
                    origin: [0.0, 0.0],
                    additive: true,
                },
                self.comp_timing(),
                ty,
            ) {
                self.tracks.push(tr);
                emitted = true;
            }
            return emitted;
        }
        let kfs = self.clip_keyframes_to_window(
            &prop.keyframes,
            time_offset,
            time_stretch,
            |a, b, t| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t],
            |v| IrTrackValue::Vec2([v[0] * scale[0], v[1] * scale[1]]),
        );
        if let Some(tr) = finalize_track(
            node_id,
            IrChannel::Transform {
                op,
                origin: [0.0, 0.0],
                additive: true,
            },
            self.comp_timing(),
            kfs,
        ) {
            self.tracks.push(tr);
            true
        } else {
            false
        }
    }

    fn build_color_track(
        &self,
        node_id: u32,
        channel: IrChannel,
        prop: &ColorProp,
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<IrTrack> {
        if !prop.is_animated() || self.duration <= 1e-4 {
            return None;
        }
        let kfs = self.clip_keyframes_to_window(
            &prop.keyframes,
            time_offset,
            time_stretch,
            |a, b, t| lerp_color(*a, *b, t),
            |v| IrTrackValue::Color(*v),
        );
        finalize_track(node_id, channel, self.comp_timing(), kfs)
    }

    fn build_path_morph_track(
        &self,
        node_id: u32,
        kfs_in: &[Kf<Vec<IrPathCmd>>],
        time_offset: f32,
        time_stretch: f32,
    ) -> Option<IrTrack> {
        if kfs_in.len() < 2 || self.duration <= 1e-4 {
            return None;
        }
        let kfs = self.clip_keyframes_to_window(
            kfs_in,
            time_offset,
            time_stretch,
            |a, b, t| lerp_path_cmds(a, b, t),
            |v| IrTrackValue::PathCmds(v.clone()),
        );
        finalize_track(node_id, IrChannel::PathMorph, self.comp_timing(), kfs)
    }
}

fn finalize_track(
    target_node: u32,
    channel: IrChannel,
    timing: IrTrackTiming,
    mut kfs: Vec<IrKeyframe>,
) -> Option<IrTrack> {
    if kfs.is_empty() {
        return None;
    }
    kfs.sort_by_key(|k| k.time_ms);
    if kfs[0].time_ms > 0 {
        let first = kfs[0].clone();
        kfs.insert(
            0,
            IrKeyframe {
                time_ms: 0,
                value: first.value,
                easing: IrSegEasing::Linear,
            },
        );
    }
    if kfs.last().unwrap().time_ms < timing.dur_ms {
        let last = kfs.last().unwrap().clone();
        kfs.push(IrKeyframe {
            time_ms: timing.dur_ms,
            value: last.value,
            easing: IrSegEasing::Linear,
        });
    }
    Some(IrTrack {
        target_node,
        channel,
        timing,
        keyframes: kfs,
    })
}

// ============================================================================
// Property & keyframe parsing helpers
// ============================================================================

#[derive(Clone)]
struct Kf<T> {
    frame: f32,
    value: T,
    easing: IrSegEasing,
}

#[derive(Clone)]
struct ScalarProp {
    static_val: f32,
    keyframes: Vec<Kf<f32>>,
}

impl ScalarProp {
    fn is_animated(&self) -> bool {
        self.keyframes.len() >= 2
    }

    fn initial(&self) -> f32 {
        self.keyframes
            .first()
            .map(|k| k.value)
            .unwrap_or(self.static_val)
    }

    fn eval_at_frame(&self, frame: f32) -> f32 {
        if self.keyframes.is_empty() {
            return self.static_val;
        }
        if frame <= self.keyframes[0].frame || self.keyframes.len() == 1 {
            return self.keyframes[0].value;
        }
        let last = self.keyframes.last().unwrap();
        if frame >= last.frame {
            return last.value;
        }
        for i in 0..self.keyframes.len() - 1 {
            let a = &self.keyframes[i];
            let b = &self.keyframes[i + 1];
            if frame <= b.frame {
                let span = b.frame - a.frame;
                let raw = if span > 1e-5 {
                    ((frame - a.frame) / span).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let t = a.easing.evaluate(raw);
                return a.value + (b.value - a.value) * t;
            }
        }
        last.value
    }

    fn easing_for_subinterval(&self, f0: f32, f1: f32) -> Option<IrSegEasing> {
        for pair in self.keyframes.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if f0 >= a.frame - 1e-4 && f1 <= b.frame + 1e-4 && f1 > f0 + 1e-6 {
                let span = f64::from(b.frame) - f64::from(a.frame);
                if span <= 1e-6 {
                    return Some(IrSegEasing::Linear);
                }
                let u0 = ((f64::from(f0) - f64::from(a.frame)) / span).clamp(0.0, 1.0);
                let u1 = ((f64::from(f1) - f64::from(a.frame)) / span).clamp(0.0, 1.0);
                if u0 <= 1e-6 && u1 >= 1.0 - 1e-6 {
                    return Some(a.easing);
                }
                return match a.easing {
                    IrSegEasing::CubicBezier(pts) => Some(reparameterize_cubic_bezier(pts, u0, u1)),
                    IrSegEasing::Linear => Some(IrSegEasing::Linear),
                    IrSegEasing::Discrete => Some(IrSegEasing::Discrete),
                    IrSegEasing::Steps(..) => Some(IrSegEasing::Linear),
                };
            }
        }
        None
    }
}

#[derive(Clone)]
struct Vec2Prop {
    static_val: [f32; 2],
    keyframes: Vec<Kf<[f32; 2]>>,
    y_easings: Option<Vec<IrSegEasing>>,
    spatial: Option<Vec<([f32; 2], [f32; 2])>>,
}

impl Vec2Prop {
    fn is_animated(&self) -> bool {
        self.keyframes.len() >= 2
    }

    fn has_split_easing(&self) -> bool {
        self.y_easings.is_some()
    }

    fn has_spatial(&self) -> bool {
        self.spatial.is_some()
    }

    fn y_easing(&self, idx: usize) -> IrSegEasing {
        self.y_easings
            .as_ref()
            .and_then(|v| v.get(idx).copied())
            .unwrap_or(self.keyframes[idx].easing)
    }

    fn axis_keyframes(&self, axis: usize) -> Vec<Kf<f32>> {
        self.keyframes
            .iter()
            .enumerate()
            .map(|(i, k)| Kf {
                frame: k.frame,
                value: k.value[axis],
                easing: if axis == 1 {
                    self.y_easing(i)
                } else {
                    k.easing
                },
            })
            .collect()
    }

    fn sample_knot_pairs(&self) -> Vec<(f32, IrSegEasing)> {
        self.keyframes
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let mut e = k.easing;
                if matches!(e, IrSegEasing::Linear) {
                    let ye = self.y_easing(i);
                    if !matches!(ye, IrSegEasing::Linear) {
                        e = ye;
                    } else if let Some((to, ti)) = self.spatial.as_ref().and_then(|s| s.get(i))
                        && (to[0].abs() > 1e-5
                            || to[1].abs() > 1e-5
                            || ti[0].abs() > 1e-5
                            || ti[1].abs() > 1e-5)
                    {
                        e = IrSegEasing::CubicBezier([0.5, 0.0, 0.5, 1.0]);
                    }
                }
                (k.frame, e)
            })
            .collect()
    }

    fn initial(&self) -> [f32; 2] {
        self.keyframes
            .first()
            .map(|k| k.value)
            .unwrap_or(self.static_val)
    }

    fn eval_at_frame(&self, frame: f32) -> [f32; 2] {
        if self.keyframes.is_empty() {
            return self.static_val;
        }
        if frame <= self.keyframes[0].frame || self.keyframes.len() == 1 {
            return self.keyframes[0].value;
        }
        let last = self.keyframes.last().unwrap();
        if frame >= last.frame {
            return last.value;
        }
        for i in 0..self.keyframes.len() - 1 {
            let a = &self.keyframes[i];
            let b = &self.keyframes[i + 1];
            if frame <= b.frame {
                let span = b.frame - a.frame;
                let raw = if span > 1e-5 {
                    ((frame - a.frame) / span).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if matches!(a.easing, IrSegEasing::Discrete) {
                    return if raw >= 1.0 { b.value } else { a.value };
                }
                if let Some((to, ti)) = self.spatial.as_ref().and_then(|s| s.get(i))
                    && (to[0].abs() > 1e-5
                        || to[1].abs() > 1e-5
                        || ti[0].abs() > 1e-5
                        || ti[1].abs() > 1e-5)
                {
                    let t = a.easing.evaluate(raw);
                    return eval_spatial_cubic(a.value, *to, b.value, *ti, t);
                }
                let tx = a.easing.evaluate(raw);
                let ty = self.y_easing(i).evaluate(raw);
                return [
                    a.value[0] + (b.value[0] - a.value[0]) * tx,
                    a.value[1] + (b.value[1] - a.value[1]) * ty,
                ];
            }
        }
        last.value
    }
}

fn eval_spatial_cubic(
    p0: [f32; 2],
    to: [f32; 2],
    p3: [f32; 2],
    ti: [f32; 2],
    t_arc: f32,
) -> [f32; 2] {
    let p1 = [p0[0] + to[0], p0[1] + to[1]];
    let p2 = [p3[0] + ti[0], p3[1] + ti[1]];
    let eval_b = |s: f64| -> [f64; 2] {
        let u = 1.0 - s;
        let b0 = u * u * u;
        let b1 = 3.0 * u * u * s;
        let b2 = 3.0 * u * s * s;
        let b3 = s * s * s;
        [
            b0 * f64::from(p0[0])
                + b1 * f64::from(p1[0])
                + b2 * f64::from(p2[0])
                + b3 * f64::from(p3[0]),
            b0 * f64::from(p0[1])
                + b1 * f64::from(p1[1])
                + b2 * f64::from(p2[1])
                + b3 * f64::from(p3[1]),
        ]
    };
    const N: usize = 32;
    let mut cum = [0.0f64; N + 1];
    let mut prev = eval_b(0.0);
    for k in 1..=N {
        let cur = eval_b(k as f64 / N as f64);
        cum[k] = cum[k - 1] + (cur[0] - prev[0]).d_hypot(cur[1] - prev[1]);
        prev = cur;
    }
    let total = cum[N];
    if total <= 1e-6 {
        return p0;
    }
    let target = f64::from(t_arc.clamp(0.0, 1.0)) * total;
    let mut s = 1.0f64;
    for k in 1..=N {
        if cum[k] >= target {
            let seg = cum[k] - cum[k - 1];
            let frac = if seg > 1e-9 {
                ((target - cum[k - 1]) / seg).clamp(0.0, 1.0)
            } else {
                0.0
            };
            s = ((k - 1) as f64 + frac) / N as f64;
            break;
        }
    }
    let pt = eval_b(s);
    [pt[0] as f32, pt[1] as f32]
}

#[derive(Clone)]
struct ColorProp {
    static_val: IrColor,
    keyframes: Vec<Kf<IrColor>>,
}

impl ColorProp {
    fn is_animated(&self) -> bool {
        self.keyframes.len() >= 2
    }

    fn initial(&self) -> IrColor {
        self.keyframes
            .first()
            .map(|k| k.value)
            .unwrap_or(self.static_val)
    }
}

#[derive(Clone)]
enum GeomAnim {
    Rect {
        p: Vec2Prop,
        s: Vec2Prop,
        r: ScalarProp,
    },
    Ellipse {
        p: Vec2Prop,
        s: Vec2Prop,
    },
    PolyStar {
        sy: i64,
        pt: ScalarProp,
        p: Vec2Prop,
        r: ScalarProp,
        or: ScalarProp,
        ir: ScalarProp,
        os: ScalarProp,
        is: ScalarProp,
    },
}

impl GeomAnim {
    fn eval_geom_at_frame(&self, frame: f32) -> IrGeom {
        match self {
            Self::Rect { p, s, r } => {
                let [cx, cy] = p.eval_at_frame(frame);
                let [w, h] = s.eval_at_frame(frame);
                let w = w.max(0.0);
                let h = h.max(0.0);
                let rad = r.eval_at_frame(frame).clamp(0.0, (w.min(h) * 0.5).max(0.0));
                IrGeom::Rect {
                    x: cx - w * 0.5,
                    y: cy - h * 0.5,
                    w,
                    h,
                    rx: rad,
                    ry: rad,
                }
            }
            Self::Ellipse { p, s } => {
                let [cx, cy] = p.eval_at_frame(frame);
                let [w, h] = s.eval_at_frame(frame);
                IrGeom::Ellipse {
                    cx,
                    cy,
                    rx: (w * 0.5).max(0.0),
                    ry: (h * 0.5).max(0.0),
                }
            }
            Self::PolyStar {
                sy,
                pt,
                p,
                r,
                or,
                ir,
                os,
                is,
            } => {
                let force_cubic = os.is_animated() || (*sy != 2 && is.is_animated());
                IrGeom::Path(build_polystar_cmds(
                    *sy,
                    pt.eval_at_frame(frame),
                    p.eval_at_frame(frame),
                    r.eval_at_frame(frame),
                    or.eval_at_frame(frame),
                    ir.eval_at_frame(frame),
                    os.eval_at_frame(frame),
                    is.eval_at_frame(frame),
                    force_cubic,
                ))
            }
        }
    }

    fn append_fixed_topology_cmds(&self, frame: f32, out: &mut Vec<IrPathCmd>) {
        match self {
            Self::Rect { p, s, r } => {
                let [cx, cy] = p.eval_at_frame(frame);
                let [w, h] = s.eval_at_frame(frame);
                let w = w.max(0.0);
                let h = h.max(0.0);
                let rad = r.eval_at_frame(frame).clamp(0.0, (w.min(h) * 0.5).max(0.0));
                append_fixed_topology_rect_cmds(cx - w * 0.5, cy - h * 0.5, w, h, rad, out);
            }
            Self::Ellipse { p, s } => {
                let [cx, cy] = p.eval_at_frame(frame);
                let [w, h] = s.eval_at_frame(frame);
                append_ellipse_cmds(cx, cy, (w * 0.5).max(0.0), (h * 0.5).max(0.0), out);
            }
            Self::PolyStar {
                sy,
                pt,
                p,
                r,
                or,
                ir,
                os,
                is,
            } => {
                let force_cubic = os.is_animated() || (*sy != 2 && is.is_animated());
                out.extend(build_polystar_cmds(
                    *sy,
                    pt.eval_at_frame(frame),
                    p.eval_at_frame(frame),
                    r.eval_at_frame(frame),
                    or.eval_at_frame(frame),
                    ir.eval_at_frame(frame),
                    os.eval_at_frame(frame),
                    is.eval_at_frame(frame),
                    force_cubic,
                ));
            }
        }
    }

    fn has_constant_perimeter(&self) -> bool {
        match self {
            Self::Ellipse { s, .. } => !s.is_animated(),
            Self::Rect { s, r, .. } => !s.is_animated() && !r.is_animated(),
            Self::PolyStar {
                sy,
                pt,
                or,
                ir,
                os,
                is,
                ..
            } => {
                !pt.is_animated()
                    && !or.is_animated()
                    && !os.is_animated()
                    && (*sy == 2 || (!ir.is_animated() && !is.is_animated()))
            }
        }
    }

    /// Returns source keyframes of exact perimeter length when the geometry's perimeter is
    /// an exact affine-linear function of a single animated parameter AND the resulting
    /// static partial trim stays strictly inside `TrimRegime::Partial` across all eased extrema.
    fn exact_partial_trim_perimeter_kfs(&self, tm: &TrimSpec) -> Option<Vec<Kf<f32>>> {
        let s_pct = tm.start.initial();
        let e_pct = tm.end.initial();
        let s_frac = (s_pct.min(e_pct) * 0.01).clamp(0.0, 1.0);
        let e_frac = (s_pct.max(e_pct) * 0.01).clamp(0.0, 1.0);
        let span_frac = e_frac - s_frac;
        if span_frac <= 1e-6 || span_frac >= 1.0 - 1e-6 {
            return None;
        }
        // Match `eval_dash`'s exact `1e-4` zero/full-span thresholds (no artificial inflation).
        let min_required_len = (1e-4 / span_frac)
            .max(1e-4 / (1.0 - span_frac))
            .max(1e-4)
            * (1.0 + 1e-5);

        let kfs = match self {
            Self::Ellipse { p, s } => {
                if !(s.is_animated()
                    && !p.is_animated()
                    && !s.has_split_easing()
                    && !s.has_spatial()
                    && vec2_kfs_stay_in_min(&s.keyframes, 0.0))
                {
                    return None;
                }
                let non_zero = s
                    .keyframes
                    .iter()
                    .find(|k| f64::from(k.value[0]).d_hypot(f64::from(k.value[1])) > 1e-6);
                let uniform_ratio = match non_zero {
                    None => true,
                    Some(ref_kf) => {
                        let rw = f64::from(ref_kf.value[0]);
                        let rh = f64::from(ref_kf.value[1]);
                        let r_norm = rw.d_hypot(rh);
                        s.keyframes.iter().all(|k| {
                            let kw = f64::from(k.value[0]);
                            let kh = f64::from(k.value[1]);
                            let k_norm = kw.d_hypot(kh);
                            k_norm <= 1e-6 || (kw * rh - kh * rw).abs() <= 1e-4 * k_norm * r_norm
                        })
                    }
                };
                if !uniform_ratio {
                    return None;
                }
                s.keyframes
                    .iter()
                    .map(|kf| Kf {
                        frame: kf.frame,
                        value: estimate_geom_length(&IrGeom::Ellipse {
                            cx: 0.0,
                            cy: 0.0,
                            rx: (kf.value[0] * 0.5).max(0.0),
                            ry: (kf.value[1] * 0.5).max(0.0),
                        }),
                        easing: kf.easing,
                    })
                    .collect::<Vec<_>>()
            }
            Self::Rect { p, s, r } => {
                if s.is_animated()
                    && !p.is_animated()
                    && !r.is_animated()
                    && !s.has_split_easing()
                    && !s.has_spatial()
                    && r.initial() >= 0.0
                    && vec2_kfs_stay_in_min(&s.keyframes, r.initial() * 2.0)
                {
                    let rad = r.initial();
                    s.keyframes
                        .iter()
                        .map(|kf| Kf {
                            frame: kf.frame,
                            value: estimate_geom_length(&IrGeom::Rect {
                                x: 0.0,
                                y: 0.0,
                                w: kf.value[0].max(0.0),
                                h: kf.value[1].max(0.0),
                                rx: rad,
                                ry: rad,
                            }),
                            easing: kf.easing,
                        })
                        .collect()
                } else if r.is_animated() && !p.is_animated() && !s.is_animated() {
                    let [w0, h0] = s.initial();
                    let w = w0.max(0.0);
                    let h = h0.max(0.0);
                    let max_r0 = (w.min(h) * 0.5).max(0.0);
                    if !scalar_kfs_stay_in_range(&r.keyframes, 0.0, max_r0) {
                        return None;
                    }
                    r.keyframes
                        .iter()
                        .map(|kf| Kf {
                            frame: kf.frame,
                            value: estimate_geom_length(&IrGeom::Rect {
                                x: 0.0,
                                y: 0.0,
                                w,
                                h,
                                rx: kf.value,
                                ry: kf.value,
                            }),
                            easing: kf.easing,
                        })
                        .collect()
                } else {
                    return None;
                }
            }
            Self::PolyStar { .. } => return None,
        };
        if kfs.len() >= 2 && scalar_kfs_stay_in_range(&kfs, min_required_len, f32::INFINITY) {
            Some(kfs)
        } else {
            None
        }
    }

    fn max_possible_length(&self) -> f32 {
        let max_vec2_dim = |v: &Vec2Prop| -> (f32, f32) {
            let mut mx = v.initial()[0].max(0.0);
            let mut my = v.initial()[1].max(0.0);
            for k in &v.keyframes {
                mx = mx.max(k.value[0].max(0.0));
                my = my.max(k.value[1].max(0.0));
            }
            for (i, pair) in v.keyframes.windows(2).enumerate() {
                let (a, b) = (&pair[0], &pair[1]);
                let (xlo, xhi) = easing_value_range(a.easing);
                let (ylo, yhi) = easing_value_range(v.y_easing(i));
                for x in [xlo, xhi] {
                    let vx = f64::from(a.value[0]) + (f64::from(b.value[0]) - f64::from(a.value[0])) * x;
                    mx = mx.max((vx as f32).max(0.0));
                }
                for y in [ylo, yhi] {
                    let vy = f64::from(a.value[1]) + (f64::from(b.value[1]) - f64::from(a.value[1])) * y;
                    my = my.max((vy as f32).max(0.0));
                }
            }
            (mx, my)
        };
        match self {
            Self::Ellipse { s, .. } => {
                let (mx, my) = max_vec2_dim(s);
                estimate_geom_length(&IrGeom::Ellipse {
                    cx: 0.0,
                    cy: 0.0,
                    rx: mx * 0.5,
                    ry: my * 0.5,
                })
            }
            Self::Rect { s, .. } => {
                let (mx, my) = max_vec2_dim(s);
                2.0 * (mx + my)
            }
            Self::PolyStar { pt, or, ir, .. } => {
                let max_scalar = |sp: &ScalarProp| -> f32 {
                    let mut m = sp.initial().max(0.0);
                    for k in &sp.keyframes {
                        m = m.max(k.value.max(0.0));
                    }
                    for pair in sp.keyframes.windows(2) {
                        let (a, b) = (&pair[0], &pair[1]);
                        let (lo, hi) = easing_value_range(a.easing);
                        for x in [lo, hi] {
                            let v = f64::from(a.value) + (f64::from(b.value) - f64::from(a.value)) * x;
                            m = m.max((v as f32).max(0.0));
                        }
                    }
                    m
                };
                let max_pts = max_scalar(pt).round().clamp(3.0, 64.0);
                let max_or = max_scalar(or);
                let max_ir = max_scalar(ir);
                2.0 * max_pts * (max_or + max_ir)
            }
        }
    }

    fn for_each_keyframe_list(&self, f: &mut impl FnMut(&[(f32, IrSegEasing)])) {
        match self {
            Self::Rect { p, s, r } => {
                let pk = p.sample_knot_pairs();
                let mut sk = s.sample_knot_pairs();
                append_vec2_zero_crossing_knots(s, &mut sk);
                let mut rk: Vec<_> = r.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                // Insert exact linear radius clamp-crossing frames (`0.0` and `min(w, h) * 0.5`)
                // so trimmed / compound rounded rects hit the clamp knee cleanly.
                if !s.is_animated() && r.is_animated() {
                    let [w0, h0] = s.initial();
                    let max_r0 = (w0.min(h0) * 0.5).max(0.0);
                    for pair in r.keyframes.windows(2) {
                        let (a, b) = (&pair[0], &pair[1]);
                        if matches!(a.easing, IrSegEasing::Linear)
                            && (b.value - a.value).abs() > 1e-6
                        {
                            for limit in [0.0f32, max_r0] {
                                if (a.value < limit && b.value > limit)
                                    || (a.value > limit && b.value < limit)
                                {
                                    let frac = (limit - a.value) / (b.value - a.value);
                                    let f_cross = a.frame + frac * (b.frame - a.frame);
                                    rk.push((f_cross, IrSegEasing::Linear));
                                }
                            }
                        }
                    }
                    rk.sort_by(|a, b| a.0.total_cmp(&b.0));
                }
                f(&pk);
                f(&sk);
                f(&rk);
            }
            Self::Ellipse { p, s } => {
                let pk = p.sample_knot_pairs();
                let mut sk = s.sample_knot_pairs();
                append_vec2_zero_crossing_knots(s, &mut sk);
                f(&pk);
                f(&sk);
            }
            Self::PolyStar {
                pt,
                p,
                r,
                or,
                ir,
                os,
                is,
                ..
            } => {
                let pk = p.sample_knot_pairs();
                let mut ptk: Vec<_> = pt.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                // Insert integer-crossing knots for animated polygon/star point counts so every
                // intermediate integer side count (e.g., 4 -> 5 -> 6 -> 7 -> 8) is sampled.
                for pair in pt.keyframes.windows(2) {
                    let (a, b) = (&pair[0], &pair[1]);
                    if matches!(a.easing, IrSegEasing::Discrete) || (b.frame - a.frame).abs() <= 1e-5 {
                        continue;
                    }
                    let lo_i = a.value.min(b.value).floor() as i32;
                    let hi_i = a.value.max(b.value).floor() as i32;
                    if hi_i > lo_i && (hi_i - lo_i) <= 64 {
                        let inc = b.value > a.value;
                        for k_int in (lo_i + 1)..=hi_i {
                            let target = k_int as f32;
                            let mut f0 = a.frame;
                            let mut f1 = b.frame;
                            for _ in 0..20 {
                                let fm = 0.5 * (f0 + f1);
                                let vm = pt.eval_at_frame(fm);
                                if (vm < target) == inc {
                                    f0 = fm;
                                } else {
                                    f1 = fm;
                                }
                            }
                            // Insert a pre-step bracket immediately before the vertex-count jump
                            // so position/radius/rotation interpolate continuously up to `f1`
                            // before stepping discretely to the new polygon/star topology.
                            let f_pre = (f1 - 1e-3).max(a.frame);
                            if f_pre > a.frame + 1e-4 && f_pre < f1 - 1e-5 {
                                ptk.push((f_pre, IrSegEasing::Discrete));
                            }
                            ptk.push((f1, IrSegEasing::Linear));
                            // When decreasing across an integer right at `a.frame` (e.g. `5 -> 4`),
                            // `f1` can sit so close to `a.frame` that normalized-time dedup removes
                            // it; also insert an interior post-drop sample so the new topology
                            // takes effect immediately after `a.frame`.
                            if !inc && (f1 - a.frame) < (b.frame - a.frame) * 0.01 {
                                let f_post = a.frame + (b.frame - a.frame) * 0.01;
                                ptk.push((f_post, IrSegEasing::Linear));
                            }
                        }
                    }
                }
                ptk.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut rk: Vec<_> = r.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                // Adaptively subdivide rotation spans by evaluated angle change (<= 15 deg per step)
                // so nonlinear/eased rapid rotation never shrinks a polygon/star during PathMorph.
                for pair in r.keyframes.windows(2) {
                    let (a, b) = (&pair[0], &pair[1]);
                    if matches!(a.easing, IrSegEasing::Discrete) || b.frame <= a.frame + 1e-4 {
                        continue;
                    }
                    let mut stack: Vec<(f32, f32, f32, f32, u8)> =
                        vec![(a.frame, b.frame, r.eval_at_frame(a.frame), r.eval_at_frame(b.frame), 0)];
                    let mut added = 0usize;
                    while let Some((f0, f1, v0, v1, depth)) = stack.pop() {
                        if added >= 256 || depth >= 10 || f1 - f0 <= 1e-3 {
                            continue;
                        }
                        let fm = 0.5 * (f0 + f1);
                        let vm = r.eval_at_frame(fm);
                        let span_deg = (v1 - v0).abs().max((vm - v0).abs()).max((v1 - vm).abs());
                        let mid_err = (vm - 0.5 * (v0 + v1)).abs();
                        if span_deg > 15.0 || mid_err > 5.0 {
                            rk.push((fm, IrSegEasing::Linear));
                            added += 1;
                            stack.push((fm, f1, vm, v1, depth + 1));
                            stack.push((f0, fm, v0, vm, depth + 1));
                        }
                    }
                }
                rk.sort_by(|a, b| a.0.total_cmp(&b.0));
                let ork: Vec<_> = or.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                let irk: Vec<_> = ir.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                let osk: Vec<_> = os.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                let isk: Vec<_> = is.keyframes.iter().map(|k| (k.frame, k.easing)).collect();
                f(&pk);
                f(&ptk);
                f(&rk);
                f(&ork);
                f(&irk);
                f(&osk);
                f(&isk);
            }
        }
    }
}

fn append_scalar_zero_crossing_knots(kfs: &[Kf<f32>], pairs: &mut Vec<(f32, IrSegEasing)>) {
    let mut added = false;
    for pair in kfs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if matches!(a.easing, IrSegEasing::Linear)
            && ((a.value < 0.0 && b.value > 0.0) || (a.value > 0.0 && b.value < 0.0))
        {
            let frac = -a.value / (b.value - a.value);
            let f_cross = a.frame + frac * (b.frame - a.frame);
            pairs.push((f_cross, IrSegEasing::Linear));
            added = true;
        }
    }
    if added {
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
}

fn append_vec2_zero_crossing_knots(prop: &Vec2Prop, pairs: &mut Vec<(f32, IrSegEasing)>) {
    if !prop.is_animated() {
        return;
    }
    let sx = prop.axis_keyframes(0);
    let sy = prop.axis_keyframes(1);
    append_scalar_zero_crossing_knots(&sx, pairs);
    append_scalar_zero_crossing_knots(&sy, pairs);
}

#[derive(Clone)]
struct LoweredGeom {
    geom: IrGeom,
    morph: Option<Vec<Kf<Vec<IrPathCmd>>>>,
    geom_anim: Option<GeomAnim>,
    ccw: bool,
}

#[derive(Clone, Copy)]
struct SampleKnot {
    u: f32,
    local_frame: f32,
    is_source: bool,
    is_pre_jump: bool,
    is_bracket: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrimRegime {
    Zero,
    Partial,
    Full,
}

#[derive(Clone, Copy, Debug)]
enum TrimIntervals {
    Zero,
    Full,
    Single(f32, f32),
    Wrap(f32, f32),
}

fn eval_trim_intervals(
    my_len: f32,
    cum_before: f32,
    total_len: f32,
    s_pct: f32,
    e_pct: f32,
    o_deg: f32,
) -> TrimIntervals {
    if my_len <= 1e-4 || total_len <= 1e-4 {
        return TrimIntervals::Zero;
    }
    let s_raw = (s_pct.min(e_pct) * 0.01).clamp(0.0, 1.0);
    let e_raw = (s_pct.max(e_pct) * 0.01).clamp(0.0, 1.0);
    let glob_span = e_raw - s_raw;
    let len_g = glob_span * total_len;
    if len_g <= 1e-4 {
        return TrimIntervals::Zero;
    }
    if len_g >= total_len - 1e-4 {
        return TrimIntervals::Full;
    }
    let shift = (o_deg / 360.0).rem_euclid(1.0);
    let a0 = (s_raw + shift).rem_euclid(1.0) * total_len;
    let pieces: [(f32, f32); 2] = if a0 + len_g <= total_len {
        [(a0, a0 + len_g), (0.0, 0.0)]
    } else {
        [(0.0, a0 + len_g - total_len), (a0, total_len)]
    };
    let g0 = cum_before;
    let g1 = cum_before + my_len;
    let mut hits = [(0.0f32, 0.0f32); 2];
    let mut hit_count = 0usize;
    for &(lo, hi) in &pieces {
        if hi <= lo {
            continue;
        }
        let ia = lo.max(g0) - g0;
        let ib = hi.min(g1) - g0;
        if ib - ia > 1e-5 {
            hits[hit_count] = (ia, ib);
            hit_count += 1;
        }
    }
    match hit_count {
        0 => TrimIntervals::Zero,
        1 => {
            let (ia, ib) = hits[0];
            let span = ib - ia;
            if span <= 1e-4 {
                TrimIntervals::Zero
            } else if span >= my_len - 1e-4 {
                TrimIntervals::Full
            } else {
                TrimIntervals::Single(ia, ib)
            }
        }
        _ => {
            // `pieces[0]` starts at 0 and `pieces[1]` ends at `total_len`, so `hits[0]` is
            // `(0, ib1)` and `hits[1]` is `(ia2, my_len)`.
            let (_, ib1) = hits[0];
            let (ia2, _) = hits[1];
            let span = ib1 + (my_len - ia2);
            if span <= 1e-4 {
                TrimIntervals::Zero
            } else if span >= my_len - 1e-4 {
                TrimIntervals::Full
            } else {
                TrimIntervals::Wrap(ib1, ia2)
            }
        }
    }
}

fn eval_trim_dash_slice(
    my_len: f32,
    cum_before: f32,
    total_len: f32,
    s_pct: f32,
    e_pct: f32,
    o_deg: f32,
) -> ([f32; 2], f32, TrimRegime) {
    match eval_trim_intervals(my_len, cum_before, total_len, s_pct, e_pct, o_deg) {
        TrimIntervals::Zero => ([0.0, my_len.max(1.0) * 1.01 + 2.0], 1.0, TrimRegime::Zero),
        TrimIntervals::Full => ([my_len * 1.01 + 1.0, 0.0], 0.0, TrimRegime::Full),
        TrimIntervals::Single(ia, ib) => {
            let span = ib - ia;
            ([span, (my_len - span).max(0.0)], -ia, TrimRegime::Partial)
        }
        TrimIntervals::Wrap(ib1, ia2) => {
            let span = ib1 + (my_len - ia2);
            ([span, (my_len - span).max(0.0)], -ia2, TrimRegime::Partial)
        }
    }
}

fn lowered_geom_len_at(g: &LoweredGeom, lf: Option<f32>) -> f32 {
    if let Some(f) = lf {
        if let Some(kfs) = &g.morph {
            return estimate_morphed_path_length(kfs, f)
                .unwrap_or_else(|| estimate_geom_length(&g.geom));
        }
        if let Some(ga) = &g.geom_anim {
            return estimate_geom_length(&ga.eval_geom_at_frame(f));
        }
    }
    estimate_geom_length(&g.geom)
}

fn lowered_geom_cmds_at(g: &LoweredGeom, lf: Option<f32>) -> Vec<IrPathCmd> {
    if let Some(f) = lf {
        if let Some(kfs) = &g.morph {
            return eval_path_morph_at_frame(kfs, f);
        }
        if let Some(ga) = &g.geom_anim {
            let mut cmds = Vec::new();
            append_geom_as_path_cmds(&ga.eval_geom_at_frame(f), &mut cmds);
            return cmds;
        }
    }
    let mut cmds = Vec::new();
    append_geom_as_path_cmds(&g.geom, &mut cmds);
    cmds
}

fn eval_path_morph_at_frame(kfs: &[Kf<Vec<IrPathCmd>>], frame: f32) -> Vec<IrPathCmd> {
    let Some(first) = kfs.first() else {
        return Vec::new();
    };
    if kfs.len() == 1 || frame <= first.frame {
        return first.value.clone();
    }
    let last = kfs.last().unwrap();
    if frame >= last.frame {
        return last.value.clone();
    }
    for pair in kfs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if frame < b.frame {
            let span = b.frame - a.frame;
            let raw = if span > 1e-6 {
                ((frame - a.frame) / span).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let t = a.easing.evaluate(raw);
            return lerp_path_cmds(&a.value, &b.value, t);
        }
    }
    last.value.clone()
}

#[derive(Clone, Copy)]
enum PathSeg {
    Line((f32, f32), (f32, f32), f32),
    Cubic((f32, f32), (f32, f32), (f32, f32), (f32, f32), f32),
}

impl PathSeg {
    fn len(self) -> f32 {
        match self {
            Self::Line(_, _, l) | Self::Cubic(_, _, _, _, l) => l,
        }
    }

    fn point_at_dist(self, dist: f32) -> (f32, f32) {
        match self {
            Self::Line(a, b, l) => {
                let t = if l > 1e-7 { (dist / l).clamp(0.0, 1.0) } else { 0.0 };
                (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
            }
            Self::Cubic(p0, p1, p2, p3, l) => {
                let t = cubic_t_for_arclen(p0, p1, p2, p3, dist.clamp(0.0, l));
                eval_cubic_pt(p0, p1, p2, p3, t)
            }
        }
    }
}

fn eval_cubic_pt(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    t: f32,
) -> (f32, f32) {
    let u = 1.0 - t;
    (
        u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0,
        u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1,
    )
}

fn cubic_t_for_arclen(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    target: f32,
) -> f32 {
    if target <= 0.0 {
        return 0.0;
    }
    const N: usize = 12;
    let mut acc = 0.0f32;
    let mut prev = p0;
    for i in 1..=N {
        let t1 = i as f32 / N as f32;
        let pt = eval_cubic_pt(p0, p1, p2, p3, t1);
        let seg = (pt.0 - prev.0).d_hypot(pt.1 - prev.1);
        if acc + seg >= target && seg > 1e-7 {
            let t0 = (i - 1) as f32 / N as f32;
            let frac = ((target - acc) / seg).clamp(0.0, 1.0);
            return t0 + (t1 - t0) * frac;
        }
        acc += seg;
        prev = pt;
    }
    1.0
}

fn split_cubic_sub(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    t0: f32,
    t1: f32,
) -> [(f32, f32); 4] {
    let lerp2 = |a: (f32, f32), b: (f32, f32), t: f32| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    let right = |a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32), t: f32| {
        let ab = lerp2(a, b, t);
        let bc = lerp2(b, c, t);
        let cd = lerp2(c, d, t);
        let abc = lerp2(ab, bc, t);
        let bcd = lerp2(bc, cd, t);
        let abcd = lerp2(abc, bcd, t);
        [abcd, bcd, cd, d]
    };
    let left = |a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32), t: f32| {
        let ab = lerp2(a, b, t);
        let bc = lerp2(b, c, t);
        let cd = lerp2(c, d, t);
        let abc = lerp2(ab, bc, t);
        let bcd = lerp2(bc, cd, t);
        let abcd = lerp2(abc, bcd, t);
        [a, ab, abc, abcd]
    };
    let [r0, r1, r2, r3] = right(p0, p1, p2, p3, t0);
    let rem = (1.0 - t0).max(1e-7);
    let s = ((t1 - t0) / rem).clamp(0.0, 1.0);
    left(r0, r1, r2, r3, s)
}

fn collect_path_segs(cmds: &[IrPathCmd]) -> Vec<PathSeg> {
    let mut segs = Vec::new();
    let mut cur = (0.0f32, 0.0f32);
    let mut start = (0.0f32, 0.0f32);
    for &cmd in cmds {
        match cmd {
            IrPathCmd::MoveTo(x, y) => {
                cur = (x, y);
                start = cur;
            }
            IrPathCmd::LineTo(x, y) => {
                let p = (x, y);
                let l = (p.0 - cur.0).d_hypot(p.1 - cur.1);
                if l > 1e-7 {
                    segs.push(PathSeg::Line(cur, p, l));
                }
                cur = p;
            }
            IrPathCmd::QuadTo(x1, y1, x, y) => {
                let p = (x, y);
                let c1 = (cur.0 + (x1 - cur.0) * (2.0 / 3.0), cur.1 + (y1 - cur.1) * (2.0 / 3.0));
                let c2 = (p.0 + (x1 - p.0) * (2.0 / 3.0), p.1 + (y1 - p.1) * (2.0 / 3.0));
                let l = approx_cubic_len(cur, c1, c2, p);
                if l > 1e-7 {
                    segs.push(PathSeg::Cubic(cur, c1, c2, p, l));
                }
                cur = p;
            }
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                let p = (x, y);
                let c1 = (x1, y1);
                let c2 = (x2, y2);
                let l = approx_cubic_len(cur, c1, c2, p);
                if l > 1e-7 {
                    segs.push(PathSeg::Cubic(cur, c1, c2, p, l));
                }
                cur = p;
            }
            IrPathCmd::Close => {
                let l = (start.0 - cur.0).d_hypot(start.1 - cur.1);
                if l > 1e-7 {
                    segs.push(PathSeg::Line(cur, start, l));
                }
                cur = start;
            }
        }
    }
    segs
}

fn last_path_point(cmds: &[IrPathCmd]) -> Option<(f32, f32)> {
    for &cmd in cmds.iter().rev() {
        match cmd {
            IrPathCmd::MoveTo(x, y)
            | IrPathCmd::LineTo(x, y)
            | IrPathCmd::QuadTo(_, _, x, y)
            | IrPathCmd::CubicTo(_, _, _, _, x, y) => return Some((x, y)),
            IrPathCmd::Close => {}
        }
    }
    None
}

fn append_path_interval(
    segs: &[PathSeg],
    d0: f32,
    d1: f32,
    allow_continue: bool,
    out: &mut Vec<IrPathCmd>,
) {
    if d1 - d0 <= 1e-5 {
        return;
    }
    let mut acc = 0.0f32;
    let (mut started, mut last_pt) = if allow_continue {
        match last_path_point(out) {
            Some(pt) => (true, pt),
            None => (false, (0.0f32, 0.0f32)),
        }
    } else {
        (false, (0.0f32, 0.0f32))
    };
    for &seg in segs {
        let sl = seg.len();
        let next_acc = acc + sl;
        if next_acc > d0 && acc < d1 {
            let lo = (d0 - acc).max(0.0);
            let hi = (d1 - acc).min(sl);
            if hi - lo > 1e-6 {
                match seg {
                    PathSeg::Line(a, b, l) => {
                        let t0 = (lo / l).clamp(0.0, 1.0);
                        let t1 = (hi / l).clamp(0.0, 1.0);
                        let p_start = (a.0 + (b.0 - a.0) * t0, a.1 + (b.1 - a.1) * t0);
                        let p_end = (a.0 + (b.0 - a.0) * t1, a.1 + (b.1 - a.1) * t1);
                        if !started || (p_start.0 - last_pt.0).d_hypot(p_start.1 - last_pt.1) > 1e-4 {
                            out.push(IrPathCmd::MoveTo(p_start.0, p_start.1));
                            started = true;
                        }
                        out.push(IrPathCmd::LineTo(p_end.0, p_end.1));
                        last_pt = p_end;
                    }
                    PathSeg::Cubic(p0, p1, p2, p3, _) => {
                        let t0 = cubic_t_for_arclen(p0, p1, p2, p3, lo);
                        let t1 = cubic_t_for_arclen(p0, p1, p2, p3, hi);
                        let [s0, s1, s2, s3] = split_cubic_sub(p0, p1, p2, p3, t0, t1);
                        if !started || (s0.0 - last_pt.0).d_hypot(s0.1 - last_pt.1) > 1e-4 {
                            out.push(IrPathCmd::MoveTo(s0.0, s0.1));
                            started = true;
                        }
                        out.push(IrPathCmd::CubicTo(s1.0, s1.1, s2.0, s2.1, s3.0, s3.1));
                        last_pt = s3;
                    }
                }
            }
        }
        acc = next_acc;
        if acc >= d1 {
            break;
        }
    }
}

struct TrimFillSample {
    total_len: f32,
    start_pt: (f32, f32),
    end_pt: (f32, f32),
    meet_pt: (f32, f32),
    meet_at_seam: bool,
    pieces: Vec<(Vec<IrPathCmd>, (f32, f32))>,
}

fn eval_trim_meet_dist(
    my_len: f32,
    cum_before: f32,
    total_len: f32,
    s_pct: f32,
    e_pct: f32,
    o_deg: f32,
    is_closed: bool,
) -> (f32, bool) {
    if my_len <= 1e-4 || total_len <= 1e-4 {
        return (0.0, false);
    }
    let s_raw = (s_pct.min(e_pct) * 0.01).clamp(0.0, 1.0);
    let e_raw = (s_pct.max(e_pct) * 0.01).clamp(0.0, 1.0);
    let shift = (o_deg / 360.0).rem_euclid(1.0);
    let pos_frac = 0.5 * (s_raw + e_raw) + shift;
    let rem = pos_frac.rem_euclid(1.0);
    let at_seam = !is_closed && (rem <= 1e-6 || (1.0 - rem) <= 1e-6);
    let wrapped_frac = if !is_closed && (pos_frac - 1.0).abs() <= 1e-6 {
        1.0
    } else {
        rem
    };
    let mid_global = wrapped_frac * total_len;
    ((mid_global - cum_before).clamp(0.0, my_len), at_seam)
}

fn point_at_arclen(segs: &[PathSeg], d: f32, fallback: (f32, f32)) -> (f32, f32) {
    if segs.is_empty() {
        return fallback;
    }
    if d <= 0.0 {
        return match segs[0] {
            PathSeg::Line(p0, _, _) | PathSeg::Cubic(p0, _, _, _, _) => p0,
        };
    }
    let mut acc = 0.0f32;
    let mut last_end = fallback;
    for &seg in segs {
        let sl = seg.len();
        let next_acc = acc + sl;
        if d <= next_acc || sl <= 1e-7 {
            let local = (d - acc).clamp(0.0, sl);
            return match seg {
                PathSeg::Line(p0, p1, _) => {
                    let t = if sl > 1e-7 { local / sl } else { 0.0 };
                    (p0.0 + (p1.0 - p0.0) * t, p0.1 + (p1.1 - p0.1) * t)
                }
                PathSeg::Cubic(p0, p1, p2, p3, _) => {
                    let t = cubic_t_for_arclen(p0, p1, p2, p3, local);
                    let mt = 1.0 - t;
                    let mt2 = mt * mt;
                    let t2 = t * t;
                    (
                        mt2 * mt * p0.0
                            + 3.0 * mt2 * t * p1.0
                            + 3.0 * mt * t2 * p2.0
                            + t2 * t * p3.0,
                        mt2 * mt * p0.1
                            + 3.0 * mt2 * t * p1.1
                            + 3.0 * mt * t2 * p2.1
                            + t2 * t * p3.1,
                    )
                }
            };
        }
        last_end = match seg {
            PathSeg::Line(_, p1, _) | PathSeg::Cubic(_, _, _, p1, _) => p1,
        };
        acc = next_acc;
    }
    last_end
}

fn trim_path_cmds_pieces(
    cmds: &[IrPathCmd],
    segs: &[PathSeg],
    total: f32,
    is_closed: bool,
    iv: TrimIntervals,
) -> Vec<(Vec<IrPathCmd>, (f32, f32))> {
    match iv {
        TrimIntervals::Zero => Vec::new(),
        TrimIntervals::Full => {
            if cmds.is_empty() {
                Vec::new()
            } else {
                vec![(cmds.to_vec(), (0.0, total))]
            }
        }
        TrimIntervals::Single(ia, ib) => {
            let mut piece = Vec::new();
            append_path_interval(segs, ia, ib, false, &mut piece);
            if piece.is_empty() {
                Vec::new()
            } else {
                vec![(piece, (ia, ib))]
            }
        }
        TrimIntervals::Wrap(ib1, ia2) => {
            if is_closed {
                let mut out = Vec::new();
                append_path_interval(segs, ia2, total, false, &mut out);
                append_path_interval(segs, 0.0, ib1, true, &mut out);
                if out.is_empty() {
                    Vec::new()
                } else {
                    vec![(out, (ia2, total + ib1))]
                }
            } else {
                let mut head = Vec::new();
                append_path_interval(segs, 0.0, ib1, false, &mut head);
                let mut tail = Vec::new();
                append_path_interval(segs, ia2, total, false, &mut tail);
                vec![(head, (0.0, ib1)), (tail, (ia2, total))]
            }
        }
    }
}

fn first_path_point(cmds: &[IrPathCmd]) -> (f32, f32) {
    for &cmd in cmds {
        match cmd {
            IrPathCmd::MoveTo(x, y)
            | IrPathCmd::LineTo(x, y)
            | IrPathCmd::QuadTo(_, _, x, y)
            | IrPathCmd::CubicTo(_, _, _, _, x, y) => return (x, y),
            IrPathCmd::Close => {}
        }
    }
    (0.0, 0.0)
}

fn resample_one_subpath(
    cmds: &[IrPathCmd],
    fallback_pt: (f32, f32),
    n: usize,
    out: &mut Vec<IrPathCmd>,
) {
    let segs = collect_path_segs(cmds);
    let total: f32 = segs.iter().map(|s| s.len()).sum();
    if segs.is_empty() || total <= 1e-5 {
        out.push(IrPathCmd::MoveTo(fallback_pt.0, fallback_pt.1));
        for _ in 0..n {
            out.push(IrPathCmd::LineTo(fallback_pt.0, fallback_pt.1));
        }
        return;
    }
    let mut seg_idx = 0usize;
    let mut acc = 0.0f32;
    for i in 0..=n {
        let target = total * (i as f32 / n as f32);
        while seg_idx + 1 < segs.len() && acc + segs[seg_idx].len() < target {
            acc += segs[seg_idx].len();
            seg_idx += 1;
        }
        let pt = segs[seg_idx].point_at_dist(target - acc);
        if i == 0 {
            out.push(IrPathCmd::MoveTo(pt.0, pt.1));
        } else {
            out.push(IrPathCmd::LineTo(pt.0, pt.1));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_dual_trim_zero_crossings(
    start: &ScalarProp,
    end: &ScalarProp,
    zero_band_pct: f32,
    base_len: f32,
    base_frame_eps: f32,
    crossing_knots: &mut Vec<(f32, IrSegEasing)>,
    bracket_frames: &mut Vec<f32>,
) {
    let mut union_frames: Vec<f32> = Vec::new();
    for prop in [start, end] {
        for k in &prop.keyframes {
            union_frames.push(k.frame);
        }
        for pair in prop.keyframes.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if !matches!(a.easing, IrSegEasing::Discrete) && (b.frame - a.frame).abs() > 1e-5 {
                let (ext_xs, ext_count) = easing_extrema_x(a.easing);
                for &ex in &ext_xs[..ext_count] {
                    let ef = a.frame + (ex as f32) * (b.frame - a.frame);
                    if ef > a.frame + 1e-5 && ef < b.frame - 1e-5 {
                        union_frames.push(ef);
                    }
                }
            }
        }
    }
    union_frames.sort_by(f32::total_cmp);
    union_frames.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);
    if union_frames.len() < 2 {
        return;
    }
    let min_pct = if base_len > 1e-4 {
        (2.5e-4 / base_len) * 100.0
    } else {
        0.0
    };
    let mut budget = (MAX_KEYFRAMES / 4).min(512);
    let mut probes: Vec<f32> = Vec::with_capacity(union_frames.len() * 4);
    for w in union_frames.windows(2) {
        let (fa, fb) = (w[0], w[1]);
        probes.push(fa);
        for q in 1..4 {
            probes.push(fa + (fb - fa) * (q as f32 * 0.25));
        }
    }
    if let Some(&last) = union_frames.last() {
        probes.push(last);
    }
    for w in probes.windows(2) {
        let (fa, fb) = (w[0], w[1]);
        if fb - fa <= 1e-5 || budget == 0 {
            continue;
        }
        let da = start.eval_at_frame(fa) - end.eval_at_frame(fa);
        let db = start.eval_at_frame(fb) - end.eval_at_frame(fb);
        scan_dual_trim_interval(
            start,
            end,
            &union_frames,
            zero_band_pct,
            min_pct,
            base_frame_eps,
            fa,
            fb,
            da,
            db,
            3,
            &mut budget,
            crossing_knots,
            bracket_frames,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_dual_trim_interval(
    start: &ScalarProp,
    end: &ScalarProp,
    union_frames: &[f32],
    zero_band_pct: f32,
    min_pct: f32,
    base_frame_eps: f32,
    fa: f32,
    fb: f32,
    da: f32,
    db: f32,
    depth: u8,
    budget: &mut usize,
    crossing_knots: &mut Vec<(f32, IrSegEasing)>,
    bracket_frames: &mut Vec<f32>,
) {
    if depth == 0 || fb - fa <= 1e-5 || *budget == 0 {
        return;
    }
    let eval_diff = |f: f32| start.eval_at_frame(f) - end.eval_at_frame(f);
    let golden_ext = |lo_f: f32, hi_f: f32, find_min: bool| -> (f32, f32) {
        const INV_PHI: f64 = 0.618_033_988_749_894_9;
        const INV_PHI2: f64 = 0.381_966_011_250_105_1;
        let mut a = f64::from(lo_f);
        let mut b = f64::from(hi_f);
        let mut c = a + INV_PHI2 * (b - a);
        let mut d = a + INV_PHI * (b - a);
        let mut fc = eval_diff(c as f32);
        let mut fd = eval_diff(d as f32);
        for _ in 0..24 {
            let c_better = if find_min { fc < fd } else { fc > fd };
            if c_better {
                b = d;
                d = c;
                fd = fc;
                c = a + INV_PHI2 * (b - a);
                fc = eval_diff(c as f32);
            } else {
                a = c;
                c = d;
                fc = fd;
                d = a + INV_PHI * (b - a);
                fd = eval_diff(d as f32);
            }
        }
        let f_ext = (0.5 * (a + b)) as f32;
        (f_ext, eval_diff(f_ext))
    };

    if (da < -zero_band_pct && db > zero_band_pct) || (da > zero_band_pct && db < -zero_band_pct)
    {
        let sub_span = (fb - fa).abs();
        let sub_delta = (db - da).abs();
        let sub_min_eps = if sub_delta > 1e-4 {
            (min_pct / sub_delta) * sub_span
        } else {
            0.0
        };
        let sub_eps = base_frame_eps.max(sub_min_eps).min(sub_span * 0.25);
        let mut lo = fa;
        let mut hi = fb;
        let inc = db > da;
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            let dm = eval_diff(mid);
            if (dm < 0.0) == inc {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let f_cross = 0.5 * (lo + hi);
        let f_left = (f_cross - sub_eps).max(fa);
        let f_right = (f_cross + sub_eps).min(fb);
        if f_left > fa && *budget > 0 {
            crossing_knots.push((f_left, IrSegEasing::Linear));
            bracket_frames.push(f_left);
            *budget -= 1;
        }
        if *budget > 0 {
            crossing_knots.push((f_cross, IrSegEasing::Linear));
            *budget -= 1;
        }
        if f_right < fb && *budget > 0 {
            crossing_knots.push((f_right, IrSegEasing::Linear));
            bracket_frames.push(f_right);
            *budget -= 1;
        }
        // Recurse into both sub-intervals around `f_cross` to isolate additional roots
        // (e.g. cubic difference curves with 3 roots inside one opposite-sign probe interval).
        if depth > 1 && *budget > 0 {
            if f_left - fa > 1e-5 {
                let dl = eval_diff(f_left);
                scan_dual_trim_interval(
                    start,
                    end,
                    union_frames,
                    zero_band_pct,
                    min_pct,
                    base_frame_eps,
                    fa,
                    f_left,
                    da,
                    dl,
                    depth - 1,
                    budget,
                    crossing_knots,
                    bracket_frames,
                );
            }
            if fb - f_right > 1e-5 {
                let dr = eval_diff(f_right);
                scan_dual_trim_interval(
                    start,
                    end,
                    union_frames,
                    zero_band_pct,
                    min_pct,
                    base_frame_eps,
                    f_right,
                    fb,
                    dr,
                    db,
                    depth - 1,
                    budget,
                    crossing_knots,
                    bracket_frames,
                );
            }
        }
    } else if da.abs() <= zero_band_pct && db.abs() > zero_band_pct {
        let sub_eps = base_frame_eps.min((fb - fa).abs() * 0.25);
        if !union_frames.iter().any(|&uf| (fa - uf).abs() <= 1e-5) {
            crossing_knots.push((fa, IrSegEasing::Linear));
            *budget = budget.saturating_sub(1);
            if fa + sub_eps < fb && *budget > 0 {
                crossing_knots.push((fa + sub_eps, IrSegEasing::Linear));
                bracket_frames.push(fa + sub_eps);
                *budget -= 1;
            }
        }
        // Still search `(fa + sub_eps, fb]` for any interior root (e.g. `D(u) = 48u^2 - 3u`).
        let f_next = fa + sub_eps;
        if depth > 1 && fb - f_next > 1e-5 && *budget > 0 {
            let d_next = eval_diff(f_next);
            scan_dual_trim_interval(
                start,
                end,
                union_frames,
                zero_band_pct,
                min_pct,
                base_frame_eps,
                f_next,
                fb,
                d_next,
                db,
                depth - 1,
                budget,
                crossing_knots,
                bracket_frames,
            );
        }
    } else if db.abs() <= zero_band_pct && da.abs() > zero_band_pct {
        let sub_eps = base_frame_eps.min((fb - fa).abs() * 0.25);
        if !union_frames.iter().any(|&uf| (fb - uf).abs() <= 1e-5) {
            if fb - sub_eps > fa && *budget > 0 {
                crossing_knots.push((fb - sub_eps, IrSegEasing::Linear));
                bracket_frames.push(fb - sub_eps);
                *budget -= 1;
            }
            if *budget > 0 {
                crossing_knots.push((fb, IrSegEasing::Linear));
                *budget -= 1;
            }
        }
        let f_prev = fb - sub_eps;
        if depth > 1 && f_prev - fa > 1e-5 && *budget > 0 {
            let d_prev = eval_diff(f_prev);
            scan_dual_trim_interval(
                start,
                end,
                union_frames,
                zero_band_pct,
                min_pct,
                base_frame_eps,
                fa,
                f_prev,
                da,
                d_prev,
                depth - 1,
                budget,
                crossing_knots,
                bracket_frames,
            );
        }
    } else if (da > zero_band_pct && db > zero_band_pct)
        || (da < -zero_band_pct && db < -zero_band_pct)
    {
        // Golden-section search toward 0 (plus secondary half check for bimodal curves)
        // to locate arbitrarily narrow double crossings inside a same-sign interval.
        let find_min = da > 0.0;
        let (mut f_ext, mut d_ext) = golden_ext(fa, fb, find_min);
        let is_cross = |val: f32| {
            if find_min {
                val < -zero_band_pct
            } else {
                val > zero_band_pct
            }
        };
        if !is_cross(d_ext) && d_ext.abs() > zero_band_pct && depth > 1 {
            let mid = 0.5 * (fa + fb);
            let (alt_lo, alt_hi) = if f_ext < mid { (mid, fb) } else { (fa, mid) };
            let (f2, d2) = golden_ext(alt_lo, alt_hi, find_min);
            if (find_min && d2 < d_ext) || (!find_min && d2 > d_ext) {
                f_ext = f2;
                d_ext = d2;
            }
        }
        if is_cross(d_ext) {
            scan_dual_trim_interval(
                start,
                end,
                union_frames,
                zero_band_pct,
                min_pct,
                base_frame_eps,
                fa,
                f_ext,
                da,
                d_ext,
                depth - 1,
                budget,
                crossing_knots,
                bracket_frames,
            );
            if *budget > 0 {
                crossing_knots.push((f_ext, IrSegEasing::Linear));
                *budget -= 1;
            }
            scan_dual_trim_interval(
                start,
                end,
                union_frames,
                zero_band_pct,
                min_pct,
                base_frame_eps,
                f_ext,
                fb,
                d_ext,
                db,
                depth - 1,
                budget,
                crossing_knots,
                bracket_frames,
            );
        } else if d_ext.abs() <= zero_band_pct && f_ext > fa + 1e-5 && f_ext < fb - 1e-5 {
            let sub_eps = base_frame_eps.min((fb - fa) * 0.25);
            if f_ext - sub_eps > fa && *budget > 0 {
                crossing_knots.push((f_ext - sub_eps, IrSegEasing::Linear));
                bracket_frames.push(f_ext - sub_eps);
                *budget -= 1;
            }
            if *budget > 0 {
                crossing_knots.push((f_ext, IrSegEasing::Linear));
                *budget -= 1;
            }
            if f_ext + sub_eps < fb && *budget > 0 {
                crossing_knots.push((f_ext + sub_eps, IrSegEasing::Linear));
                bracket_frames.push(f_ext + sub_eps);
                *budget -= 1;
            }
        }
    }
}

fn collect_m2_subpath_boundary_knots(
    tm: &TrimSpec,
    eval_u_bounds: impl Fn(f32) -> (f64, f64),
    out: &mut Vec<(f32, IrSegEasing)>,
) {
    let mut union_frames: Vec<f32> = Vec::new();
    for prop in [&tm.start, &tm.end, &tm.offset] {
        for k in &prop.keyframes {
            union_frames.push(k.frame);
        }
        for pair in prop.keyframes.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if !matches!(a.easing, IrSegEasing::Discrete) && (b.frame - a.frame).abs() > 1e-5 {
                let (ext_xs, ext_count) = easing_extrema_x(a.easing);
                for &ex in &ext_xs[..ext_count] {
                    let ef = a.frame + (ex as f32) * (b.frame - a.frame);
                    if ef > a.frame + 1e-5 && ef < b.frame - 1e-5 {
                        union_frames.push(ef);
                    }
                }
            }
        }
    }
    union_frames.sort_by(f32::total_cmp);
    union_frames.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);
    if union_frames.len() < 2 {
        return;
    }

    let eval_gs = |f: f32| -> f64 {
        f64::from(tm.start.eval_at_frame(f).clamp(0.0, 100.0)) * 0.01
            + f64::from(tm.offset.eval_at_frame(f)) / 360.0
    };
    let eval_ge = |f: f32| -> f64 {
        f64::from(tm.end.eval_at_frame(f).clamp(0.0, 100.0)) * 0.01
            + f64::from(tm.offset.eval_at_frame(f)) / 360.0
    };
    let mut budget = 128usize;

    let mut bisect_integer_crossings =
        |fa_seg: f32,
         fb_seg: f32,
         p0: f32,
         p1: f32,
         eval_rel: &dyn Fn(f32) -> f64,
         budget: &mut usize| {
            let seg_eps = ((fb_seg - fa_seg).abs() * 1e-4).clamp(1e-9, 1e-5);
            let mut push_unique = |t: f32, budget: &mut usize| {
                if t > fa_seg + seg_eps
                    && t < fb_seg - seg_eps
                    && *budget > 0
                    && !out.iter().any(|&(ef, _)| (ef - t).abs() <= seg_eps)
                {
                    out.push((t, IrSegEasing::Linear));
                    *budget -= 1;
                }
            };
            let va = eval_rel(p0);
            let vb = eval_rel(p1);
            let vmin = va.min(vb);
            let vmax = va.max(vb);
            if vmax - vmin <= 1e-7 || *budget == 0 {
                return;
            }
            let k_min = (vmin - 1e-7).ceil() as i64;
            let k_max = (vmax + 1e-7).floor() as i64;
            let inc = vb > va;
            for k in k_min..=k_max {
                if *budget == 0 {
                    break;
                }
                let goal = k as f64;
                if (goal - va).abs() <= 1e-7 {
                    push_unique(p0, budget);
                    continue;
                }
                if (goal - vb).abs() <= 1e-7 {
                    push_unique(p1, budget);
                    continue;
                }
                if goal < vmin || goal > vmax {
                    continue;
                }
                let mut lo = p0;
                let mut hi = p1;
                for _ in 0..20 {
                    let mid = 0.5 * (lo + hi);
                    let vm = eval_rel(mid);
                    if (vm < goal) == inc {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                push_unique(0.5 * (lo + hi), budget);
            }
        };

    for w in union_frames.windows(2) {
        let (fa, fb) = (w[0], w[1]);
        if fb - fa <= 1e-9 || budget == 0 {
            continue;
        }
        for q in 0..4 {
            let p0 = fa + (fb - fa) * (q as f32 * 0.25);
            let p1 = fa + (fb - fa) * ((q + 1) as f32 * 0.25);
            if p1 - p0 <= 1e-9 || budget == 0 {
                continue;
            }
            // Solve where `start+offset`, `end+offset`, or their midpoint cross `u_lo`, `u_hi`,
            // `u_mid`, or the open-path wrap seam (`0/1`) so short subpaths and Wrap transitions
            // are always sampled.
            bisect_integer_crossings(
                fa,
                fb,
                p0,
                p1,
                &|f| eval_gs(f) - eval_u_bounds(f).0,
                &mut budget,
            );
            bisect_integer_crossings(
                fa,
                fb,
                p0,
                p1,
                &|f| eval_gs(f) - eval_u_bounds(f).1,
                &mut budget,
            );
            bisect_integer_crossings(
                fa,
                fb,
                p0,
                p1,
                &|f| eval_ge(f) - eval_u_bounds(f).0,
                &mut budget,
            );
            bisect_integer_crossings(
                fa,
                fb,
                p0,
                p1,
                &|f| eval_ge(f) - eval_u_bounds(f).1,
                &mut budget,
            );
            bisect_integer_crossings(
                fa,
                fb,
                p0,
                p1,
                &|f| {
                    let (u0, u1) = eval_u_bounds(f);
                    0.5 * (eval_gs(f) + eval_ge(f)) - 0.5 * (u0 + u1)
                },
                &mut budget,
            );
            bisect_integer_crossings(
                fa,
                fb,
                p0,
                p1,
                &|f| 0.5 * (eval_gs(f) + eval_ge(f)) - eval_u_bounds(f).0,
                &mut budget,
            );
        }
    }
}

fn reparameterize_cubic_bezier(pts: [f32; 4], u0: f64, u1: f64) -> IrSegEasing {
    let x1 = f64::from(pts[0]).clamp(0.0, 1.0);
    let y1 = f64::from(pts[1]);
    let x2 = f64::from(pts[2]).clamp(0.0, 1.0);
    let y2 = f64::from(pts[3]);
    let solve_t = |target_x: f64| -> f64 {
        let target = target_x.clamp(0.0, 1.0);
        if target <= 0.0 {
            return 0.0;
        }
        if target >= 1.0 {
            return 1.0;
        }
        let mut lo = 0.0f64;
        let mut hi = 1.0f64;
        for _ in 0..28 {
            let mid = 0.5 * (lo + hi);
            let u = 1.0 - mid;
            let x = 3.0 * u * u * mid * x1 + 3.0 * u * mid * mid * x2 + mid * mid * mid;
            if x < target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        0.5 * (lo + hi)
    };
    let t0 = solve_t(u0);
    let t1 = solve_t(u1);
    if t1 <= t0 + 1e-9 {
        return IrSegEasing::Linear;
    }
    let lerp2 = |a: (f64, f64), b: (f64, f64), t: f64| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
    let right = |a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64), t: f64| {
        let ab = lerp2(a, b, t);
        let bc = lerp2(b, c, t);
        let cd = lerp2(c, d, t);
        let abc = lerp2(ab, bc, t);
        let bcd = lerp2(bc, cd, t);
        let abcd = lerp2(abc, bcd, t);
        [abcd, bcd, cd, d]
    };
    let left = |a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64), t: f64| {
        let ab = lerp2(a, b, t);
        let bc = lerp2(b, c, t);
        let cd = lerp2(c, d, t);
        let abc = lerp2(ab, bc, t);
        let bcd = lerp2(bc, cd, t);
        let abcd = lerp2(abc, bcd, t);
        [a, ab, abc, abcd]
    };
    let [r0, r1, r2, r3] = right((0.0, 0.0), (x1, y1), (x2, y2), (1.0, 1.0), t0);
    let s = ((t1 - t0) / (1.0 - t0).max(1e-12)).clamp(0.0, 1.0);
    let [q0, q1, q2, q3] = left(r0, r1, r2, r3, s);
    let dx = q3.0 - q0.0;
    let dy = q3.1 - q0.1;
    if dx.abs() <= 1e-7 || dy.abs() <= 1e-7 {
        return IrSegEasing::Linear;
    }
    // Preserve exact de Casteljau control points without clamping to [0, 1]: monotonic cubic
    // sub-curves remain strictly monotonic in `x(t)` even when `nx1 > 1` or `nx2 < 0`.
    let nx1 = ((q1.0 - q0.0) / dx) as f32;
    let ny1 = ((q1.1 - q0.1) / dy) as f32;
    let nx2 = ((q2.0 - q0.0) / dx) as f32;
    let ny2 = ((q2.1 - q0.1) / dy) as f32;
    if !nx1.is_finite()
        || !ny1.is_finite()
        || !nx2.is_finite()
        || !ny2.is_finite()
        || nx1.abs() > 1e4
        || ny1.abs() > 1e4
        || nx2.abs() > 1e4
        || ny2.abs() > 1e4
    {
        return IrSegEasing::Linear;
    }
    IrSegEasing::CubicBezier([nx1, ny1, nx2, ny2])
}

fn easing_extrema_x(e: IrSegEasing) -> ([f64; 2], usize) {
    let IrSegEasing::CubicBezier([x1, y1, x2, y2]) = e else {
        return ([0.0; 2], 0);
    };
    let x1 = f64::from(x1);
    let y1 = f64::from(y1);
    let x2 = f64::from(x2);
    let y2 = f64::from(y2);
    let eval_x = |t: f64| -> f64 {
        let u = 1.0 - t;
        3.0 * u * u * t * x1 + 3.0 * u * t * t * x2 + t * t * t
    };
    let a = 3.0 * y1 - 3.0 * y2 + 1.0;
    let b = -4.0 * y1 + 2.0 * y2;
    let c = y1;
    let mut xs = [0.0f64; 2];
    let mut count = 0usize;
    let mut push_root = |t: f64| {
        if t.is_finite() && t > 1e-9 && t < 1.0 - 1e-9 && count < 2 {
            let x = eval_x(t).clamp(0.0, 1.0);
            if x > 1e-9 && x < 1.0 - 1e-9 {
                xs[count] = x;
                count += 1;
            }
        }
    };
    if a.abs() <= 1e-12 {
        if b.abs() > 1e-12 {
            push_root(-c / b);
        }
    } else {
        let disc = b * b - 4.0 * a * c;
        if disc >= 0.0 {
            let sqrt_d = disc.sqrt();
            let q = -0.5 * (b + b.signum() * sqrt_d);
            push_root(q / a);
            if q.abs() > 1e-15 {
                push_root(c / q);
            }
        }
    }
    if count == 2 && xs[0] > xs[1] {
        xs.swap(0, 1);
    }
    (xs, count)
}

fn trim_static_zero_or_full_pct(tm: &TrimSpec) -> Option<TrimRegime> {
    if tm.start.is_animated() || tm.end.is_animated() || tm.offset.is_animated() {
        return None;
    }
    let span = (tm.end.initial().clamp(0.0, 100.0) - tm.start.initial().clamp(0.0, 100.0)).abs();
    if span <= 0.0 {
        Some(TrimRegime::Zero)
    } else if span >= 100.0 {
        Some(TrimRegime::Full)
    } else {
        None
    }
}

fn easing_value_range(e: IrSegEasing) -> (f64, f64) {
    let IrSegEasing::CubicBezier([_, y1, _, y2]) = e else {
        return (0.0, 1.0);
    };
    let y1 = f64::from(y1);
    let y2 = f64::from(y2);
    let mut lo = 0.0f64;
    let mut hi = 1.0f64;
    let eval_y = |t: f64| -> f64 {
        let u = 1.0 - t;
        3.0 * u * u * t * y1 + 3.0 * u * t * t * y2 + t * t * t
    };
    // y'(t) / 3 = a*t^2 + b*t + c (evaluated in f64 with Citardauq formula to avoid cancellation).
    let a = 3.0 * y1 - 3.0 * y2 + 1.0;
    let b = -4.0 * y1 + 2.0 * y2;
    let c = y1;
    let mut check_root = |t: f64| {
        if t.is_finite() && (0.0..=1.0).contains(&t) {
            let v = eval_y(t);
            lo = lo.min(v);
            hi = hi.max(v);
        }
    };
    if a.abs() <= 1e-12 {
        if b.abs() > 1e-12 {
            check_root(-c / b);
        }
    } else {
        let disc = b * b - 4.0 * a * c;
        if disc >= 0.0 {
            let sqrt_d = disc.sqrt();
            let q = -0.5 * (b + b.signum() * sqrt_d);
            check_root(q / a);
            if q.abs() > 1e-15 {
                check_root(c / q);
            }
        }
    }
    (lo, hi)
}

fn scalar_kfs_stay_in_range(kfs: &[Kf<f32>], min_v: f32, max_v: f32) -> bool {
    let min_64 = f64::from(min_v);
    let max_64 = f64::from(max_v);
    if kfs.iter().any(|k| f64::from(k.value) < min_64 || f64::from(k.value) > max_64) {
        return false;
    }
    for pair in kfs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let (y_lo, y_hi) = easing_value_range(a.easing);
        let va = f64::from(a.value);
        let vb = f64::from(b.value);
        let v0 = va + (vb - va) * y_lo;
        let v1 = va + (vb - va) * y_hi;
        if v0.min(v1) < min_64 || v0.max(v1) > max_64 {
            return false;
        }
    }
    true
}

fn vec2_kfs_stay_in_min(kfs: &[Kf<[f32; 2]>], min_v: f32) -> bool {
    let min_64 = f64::from(min_v);
    if kfs
        .iter()
        .any(|k| f64::from(k.value[0]) < min_64 || f64::from(k.value[1]) < min_64)
    {
        return false;
    }
    for pair in kfs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let (y_lo, y_hi) = easing_value_range(a.easing);
        for axis in 0..2 {
            let va = f64::from(a.value[axis]);
            let vb = f64::from(b.value[axis]);
            let v0 = va + (vb - va) * y_lo;
            let v1 = va + (vb - va) * y_hi;
            if v0.min(v1) < min_64 {
                return false;
            }
        }
    }
    true
}

fn reverse_easing(e: IrSegEasing) -> IrSegEasing {
    match e {
        IrSegEasing::Linear => IrSegEasing::Linear,
        IrSegEasing::CubicBezier([x1, y1, x2, y2]) => {
            IrSegEasing::CubicBezier([1.0 - x2, 1.0 - y2, 1.0 - x1, 1.0 - y1])
        }
        IrSegEasing::Steps(n, pos) => IrSegEasing::Steps(n, pos),
        IrSegEasing::Discrete => IrSegEasing::Discrete,
    }
}

#[derive(Clone)]
struct TrimSpec {
    start: ScalarProp,
    end: ScalarProp,
    offset: ScalarProp,
    individually: bool,
    geom_count: usize,
    subgroup_count: usize,
    item_idx: usize,
    ext_before_geoms: Vec<LoweredGeom>,
    ext_after_geoms: Vec<LoweredGeom>,
}

fn collect_shape_items_geoms(items: &[Value], depth: u8, out: &mut Vec<LoweredGeom>) {
    if depth > 16 {
        return;
    }
    for item in items {
        if item.get("hd").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(ty) = item.get("ty").and_then(Value::as_str) else {
            continue;
        };
        if ty == "gr" {
            if let Some(sub) = item.get("it").and_then(Value::as_array) {
                collect_shape_items_geoms(sub, depth + 1, out);
            }
        } else if let Some(g) = parse_shape_geom_item(ty, item) {
            out.push(g);
        }
    }
}

fn parse_static_full_opacity_tr(tr_val: Option<&Value>) -> Option<[f32; 6]> {
    let Some(ks) = tr_val else {
        return Some(IDENTITY_TRANSFORM);
    };
    let op = parse_scalar_prop(ks.get("o"), 100.0);
    if op.is_animated() || (op.initial() * 0.01) < 0.9999 {
        return None;
    }
    let anchor = parse_vec2_prop(ks.get("a"), [0.0, 0.0]);
    let (pos, pos_sep) = parse_position_prop(ks.get("p"));
    let scale = parse_vec2_prop(ks.get("s"), [100.0, 100.0]);
    let rot = parse_scalar_prop(ks.get("r").or_else(|| ks.get("rz")), 0.0);
    let skew = parse_scalar_prop(ks.get("sk"), 0.0);
    let skew_axis = parse_scalar_prop(ks.get("sa"), 0.0);
    if anchor.is_animated()
        || pos.is_animated()
        || pos_sep
            .as_ref()
            .is_some_and(|(x, y)| x.is_animated() || y.is_animated())
        || scale.is_animated()
        || rot.is_animated()
        || skew.is_animated()
        || skew_axis.is_animated()
    {
        return None;
    }
    let p0 = match &pos_sep {
        Some((px, py)) => [px.initial(), py.initial()],
        None => pos.initial(),
    };
    Some(compose_lottie_matrix(
        p0,
        rot.initial(),
        skew.initial(),
        skew_axis.initial(),
        scale.initial(),
        anchor.initial(),
    ))
}

fn transform_path_cmds(cmds: &[IrPathCmd], m: [f32; 6]) -> Vec<IrPathCmd> {
    let pt = |x: f32, y: f32| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
    cmds.iter()
        .map(|cmd| match *cmd {
            IrPathCmd::MoveTo(x, y) => {
                let (nx, ny) = pt(x, y);
                IrPathCmd::MoveTo(nx, ny)
            }
            IrPathCmd::LineTo(x, y) => {
                let (nx, ny) = pt(x, y);
                IrPathCmd::LineTo(nx, ny)
            }
            IrPathCmd::QuadTo(x1, y1, x, y) => {
                let (nx1, ny1) = pt(x1, y1);
                let (nx, ny) = pt(x, y);
                IrPathCmd::QuadTo(nx1, ny1, nx, ny)
            }
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                let (nx1, ny1) = pt(x1, y1);
                let (nx2, ny2) = pt(x2, y2);
                let (nx, ny) = pt(x, y);
                IrPathCmd::CubicTo(nx1, ny1, nx2, ny2, nx, ny)
            }
            IrPathCmd::Close => IrPathCmd::Close,
        })
        .collect()
}

fn transform_lowered_geom(mut g: LoweredGeom, tf: [f32; 6]) -> Option<LoweredGeom> {
    if tf == IDENTITY_TRANSFORM {
        return Some(g);
    }
    if g.geom_anim.is_some() {
        return None;
    }
    let mut cmds = Vec::new();
    append_geom_as_path_cmds(&g.geom, &mut cmds);
    if cmds.len() > MAX_CMDS {
        return None;
    }
    g.geom = IrGeom::Path(transform_path_cmds(&cmds, tf));
    if let Some(kfs) = g.morph {
        g.morph = Some(
            kfs.into_iter()
                .map(|kf| Kf {
                    frame: kf.frame,
                    value: transform_path_cmds(&kf.value, tf),
                    easing: kf.easing,
                })
                .collect(),
        );
    }
    Some(g)
}

fn try_flatten_subgroup_geoms(
    sub_items: &[Value],
    tr_val: Option<&Value>,
    parent_tf: [f32; 6],
    depth: u8,
) -> Option<Vec<LoweredGeom>> {
    if depth > MAX_TREE_DEPTH {
        return None;
    }
    let local_tf = parse_static_full_opacity_tr(tr_val)?;
    let tf = mul_affine(parent_tf, local_tf);
    let mut out = Vec::new();
    for item in sub_items {
        if item.get("hd").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(ty) = item.get("ty").and_then(Value::as_str) else {
            continue;
        };
        match ty {
            "gr" => {
                if let Some(nested) = item.get("it").and_then(Value::as_array) {
                    let nested_tr = nested
                        .iter()
                        .find(|it| it.get("ty").and_then(Value::as_str) == Some("tr"));
                    let mut nested_geoms =
                        try_flatten_subgroup_geoms(nested.as_slice(), nested_tr, tf, depth + 1)?;
                    out.append(&mut nested_geoms);
                }
            }
            "sh" | "rc" | "el" | "sr" => {
                if let Some(g) = parse_shape_geom_item(ty, item) {
                    out.push(transform_lowered_geom(g, tf)?);
                }
            }
            "tm" => {
                let tm = TrimSpec {
                    start: parse_scalar_prop(item.get("s"), 0.0),
                    end: parse_scalar_prop(item.get("e"), 100.0),
                    offset: parse_scalar_prop(item.get("o"), 0.0),
                    individually: item.get("m").and_then(Value::as_i64) == Some(2),
                    geom_count: out.len(),
                    subgroup_count: 0,
                    item_idx: usize::MAX,
                    ext_before_geoms: Vec::new(),
                    ext_after_geoms: Vec::new(),
                };
                if trim_static_zero_or_full_pct(&tm) != Some(TrimRegime::Full) {
                    return None;
                }
            }
            _ => {}
        }
    }
    Some(out)
}

fn parse_shape_geom_item(ty: &str, item: &Value) -> Option<LoweredGeom> {
    match ty {
        "sh" => {
            let mut g = parse_bezier_geom(item.get("ks"))?;
            g.ccw = item.get("d").and_then(Value::as_i64) == Some(3);
            Some(g)
        }
        "rc" => {
            let p = parse_vec2_prop(item.get("p"), [0.0, 0.0]);
            let s = parse_vec2_prop(item.get("s"), [0.0, 0.0]);
            let r = parse_scalar_prop(item.get("r"), 0.0);
            let ccw = item.get("d").and_then(Value::as_i64) == Some(3);
            let [cx, cy] = p.initial();
            let [w, h] = s.initial();
            let rad = r.initial().clamp(0.0, (w.min(h) * 0.5).max(0.0));
            let anim = if p.is_animated() || s.is_animated() || r.is_animated() {
                Some(GeomAnim::Rect { p, s, r })
            } else {
                None
            };
            Some(LoweredGeom {
                geom: IrGeom::Rect {
                    x: cx - w * 0.5,
                    y: cy - h * 0.5,
                    w: w.max(0.0),
                    h: h.max(0.0),
                    rx: rad,
                    ry: rad,
                },
                morph: None,
                geom_anim: anim,
                ccw,
            })
        }
        "el" => {
            let p = parse_vec2_prop(item.get("p"), [0.0, 0.0]);
            let s = parse_vec2_prop(item.get("s"), [0.0, 0.0]);
            let ccw = item.get("d").and_then(Value::as_i64) == Some(3);
            let [cx, cy] = p.initial();
            let [w, h] = s.initial();
            let anim = if p.is_animated() || s.is_animated() {
                Some(GeomAnim::Ellipse { p, s })
            } else {
                None
            };
            Some(LoweredGeom {
                geom: IrGeom::Ellipse {
                    cx,
                    cy,
                    rx: (w * 0.5).max(0.0),
                    ry: (h * 0.5).max(0.0),
                },
                morph: None,
                geom_anim: anim,
                ccw,
            })
        }
        "sr" => {
            let sy = item.get("sy").and_then(Value::as_i64).unwrap_or(1);
            let pt = parse_scalar_prop(item.get("pt"), 5.0);
            let p = parse_vec2_prop(item.get("p"), [0.0, 0.0]);
            let r = parse_scalar_prop(item.get("r"), 0.0);
            let or = parse_scalar_prop(item.get("or"), 50.0);
            let ir = parse_scalar_prop(item.get("ir"), or.initial().max(0.0) * 0.5);
            let os = parse_scalar_prop(item.get("os"), 0.0);
            let is = parse_scalar_prop(item.get("is"), 0.0);
            let ccw = item.get("d").and_then(Value::as_i64) == Some(3);
            let force_cubic = os.is_animated() || (sy != 2 && is.is_animated());
            let cmds = build_polystar_cmds(
                sy,
                pt.initial(),
                p.initial(),
                r.initial(),
                or.initial(),
                ir.initial(),
                os.initial(),
                is.initial(),
                force_cubic,
            );
            if cmds.is_empty() {
                None
            } else {
                let anim = if pt.is_animated()
                    || p.is_animated()
                    || r.is_animated()
                    || or.is_animated()
                    || os.is_animated()
                    || (sy != 2 && (ir.is_animated() || is.is_animated()))
                {
                    Some(GeomAnim::PolyStar {
                        sy,
                        pt,
                        p,
                        r,
                        or,
                        ir,
                        os,
                        is,
                    })
                } else {
                    None
                };
                Some(LoweredGeom {
                    geom: IrGeom::Path(cmds),
                    morph: None,
                    geom_anim: anim,
                    ccw,
                })
            }
        }
        _ => None,
    }
}

#[derive(Clone)]
enum PaintSpec {
    Fill {
        color: ColorProp,
        opacity: ScalarProp,
        even_odd: bool,
    },
    GradFill {
        grad_id: u16,
        opacity: ScalarProp,
        even_odd: bool,
    },
    Stroke {
        color: ColorProp,
        opacity: ScalarProp,
        width: ScalarProp,
        cap: IrLineCap,
        join: IrLineJoin,
        miter_limit: f32,
        dasharray: Vec<ScalarProp>,
        dashoffset: ScalarProp,
    },
    GradStroke {
        grad_id: u16,
        opacity: ScalarProp,
        width: ScalarProp,
        cap: IrLineCap,
        join: IrLineJoin,
        miter_limit: f32,
        dasharray: Vec<ScalarProp>,
        dashoffset: ScalarProp,
    },
}

fn is_lottie_prop_animated(obj: &serde_json::Map<String, Value>) -> bool {
    match obj.get("a").and_then(Value::as_i64) {
        Some(1) => true,
        Some(_) => false,
        None => obj
            .get("k")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_object)
            .is_some_and(|e| e.contains_key("t") || e.contains_key("s")),
    }
}

fn parse_scalar_prop(val: Option<&Value>, default: f32) -> ScalarProp {
    let Some(v) = val else {
        return ScalarProp {
            static_val: default,
            keyframes: Vec::new(),
        };
    };
    if let Some(n) = f32_from_val(v) {
        return ScalarProp {
            static_val: n,
            keyframes: Vec::new(),
        };
    }
    let Some(obj) = v.as_object() else {
        return ScalarProp {
            static_val: default,
            keyframes: Vec::new(),
        };
    };
    let animated = is_lottie_prop_animated(obj);
    let Some(k) = obj.get("k") else {
        return ScalarProp {
            static_val: default,
            keyframes: Vec::new(),
        };
    };
    if !animated {
        let s = f32_from_val(k)
            .or_else(|| k.as_array().and_then(|a| a.first()).and_then(f32_from_val))
            .unwrap_or(default);
        return ScalarProp {
            static_val: s,
            keyframes: Vec::new(),
        };
    }
    let kfs = parse_keyframe_list(k, |sv| {
        f32_from_val(sv)
            .or_else(|| sv.as_array().and_then(|a| a.first()).and_then(f32_from_val))
    });
    ScalarProp {
        static_val: kfs.first().map(|kf| kf.value).unwrap_or(default),
        keyframes: kfs,
    }
}

fn parse_vec2_prop(val: Option<&Value>, default: [f32; 2]) -> Vec2Prop {
    let static_prop = |static_val| Vec2Prop {
        static_val,
        keyframes: Vec::new(),
        y_easings: None,
        spatial: None,
    };
    let Some(v) = val else {
        return static_prop(default);
    };
    let Some(obj) = v.as_object() else {
        return static_prop(parse_vec2_value(v).unwrap_or(default));
    };
    let animated = is_lottie_prop_animated(obj);
    let Some(k) = obj.get("k") else {
        return static_prop(default);
    };
    if !animated {
        return static_prop(parse_vec2_value(k).unwrap_or(default));
    }
    let Some(arr) = k.as_array() else {
        return static_prop(default);
    };
    let mut kfs = Vec::with_capacity(arr.len());
    let mut y_easings = Vec::with_capacity(arr.len());
    let mut spatial = Vec::with_capacity(arr.len());
    let mut any_split = false;
    let mut any_spatial = false;
    for (idx, entry) in arr.iter().enumerate() {
        let Some(kf_obj) = entry.as_object() else {
            continue;
        };
        let frame = f32_field(kf_obj.get("t")).unwrap_or(0.0);
        let easing_x = parse_kf_easing_axis(kf_obj, 0);
        let easing_y = parse_kf_easing_axis(kf_obj, 1);
        let to = kf_obj
            .get("to")
            .and_then(parse_vec2_value)
            .unwrap_or([0.0, 0.0]);
        let ti = kf_obj
            .get("ti")
            .and_then(parse_vec2_value)
            .unwrap_or([0.0, 0.0]);
        if let Some(sv) = kf_obj.get("s").and_then(parse_vec2_value) {
            if easing_x != easing_y {
                any_split = true;
            }
            if to[0].abs() > 1e-5
                || to[1].abs() > 1e-5
                || ti[0].abs() > 1e-5
                || ti[1].abs() > 1e-5
            {
                any_spatial = true;
            }
            kfs.push(Kf {
                frame,
                value: sv,
                easing: easing_x,
            });
            y_easings.push(easing_y);
            spatial.push((to, ti));
            if idx + 1 == arr.len() - 1
                && let Some(next_obj) = arr[idx + 1].as_object()
                && next_obj.get("s").is_none()
                && let Some(ev) = kf_obj.get("e").and_then(parse_vec2_value)
            {
                let next_t = f32_field(next_obj.get("t")).unwrap_or(frame);
                kfs.push(Kf {
                    frame: next_t,
                    value: ev,
                    easing: IrSegEasing::Linear,
                });
                y_easings.push(IrSegEasing::Linear);
                spatial.push(([0.0, 0.0], [0.0, 0.0]));
                break;
            }
        }
    }
    Vec2Prop {
        static_val: kfs.first().map(|kf| kf.value).unwrap_or(default),
        keyframes: kfs,
        y_easings: any_split.then_some(y_easings),
        spatial: any_spatial.then_some(spatial),
    }
}

fn parse_position_prop(val: Option<&Value>) -> (Vec2Prop, Option<(ScalarProp, ScalarProp)>) {
    if let Some(obj) = val.and_then(Value::as_object)
        && obj.get("s").and_then(Value::as_bool) == Some(true)
    {
        let x = parse_scalar_prop(obj.get("x"), 0.0);
        let y = parse_scalar_prop(obj.get("y"), 0.0);
        return (
            Vec2Prop {
                static_val: [x.initial(), y.initial()],
                keyframes: Vec::new(),
                y_easings: None,
                spatial: None,
            },
            Some((x, y)),
        );
    }
    (parse_vec2_prop(val, [0.0, 0.0]), None)
}

fn clip_cubic_bezier_easing(
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    raw_lo: f64,
    raw_hi: f64,
) -> Option<(f32, f32, [f32; 4])> {
    if !(0.0..=1.0).contains(&raw_lo)
        || !(0.0..=1.0).contains(&raw_hi)
        || raw_hi <= raw_lo + 1e-9
    {
        return None;
    }
    let (x1d, y1d, x2d, y2d) = (f64::from(x1), f64::from(y1), f64::from(x2), f64::from(y2));
    let bx = |t: f64| {
        let s = 1.0 - t;
        3.0 * s * s * t * x1d + 3.0 * s * t * t * x2d + t * t * t
    };
    let by = |t: f64| {
        let s = 1.0 - t;
        3.0 * s * s * t * y1d + 3.0 * s * t * t * y2d + t * t * t
    };
    let dbx = |t: f64| {
        let s = 1.0 - t;
        3.0 * s * s * x1d + 6.0 * s * t * (x2d - x1d) + 3.0 * t * t * (1.0 - x2d)
    };
    let dby = |t: f64| {
        let s = 1.0 - t;
        3.0 * s * s * y1d + 6.0 * s * t * (y2d - y1d) + 3.0 * t * t * (1.0 - y2d)
    };
    let solve_t = |target_x: f64| {
        if target_x <= 0.0 {
            return 0.0;
        }
        if target_x >= 1.0 {
            return 1.0;
        }
        let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
        for _ in 0..54 {
            let mid = 0.5 * (lo + hi);
            if bx(mid) < target_x {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        0.5 * (lo + hi)
    };
    let t0 = solve_t(raw_lo);
    let t1 = solve_t(raw_hi);
    let dt = t1 - t0;
    if dt <= 1e-9 {
        return None;
    }
    let x0 = bx(t0);
    let x3 = bx(t1);
    let y0 = by(t0);
    let y3 = by(t1);
    let dx = x3 - x0;
    let dy = y3 - y0;
    if dx.abs() <= 1e-9 || dy.abs() <= 1e-6 {
        return None;
    }
    let q1x = x0 + (dt / 3.0) * dbx(t0);
    let q1y = y0 + (dt / 3.0) * dby(t0);
    let q2x = x3 - (dt / 3.0) * dbx(t1);
    let q2y = y3 - (dt / 3.0) * dby(t1);
    let cx1 = ((q1x - x0) / dx) as f32;
    let cy1 = ((q1y - y0) / dy) as f32;
    let cx2 = ((q2x - x0) / dx) as f32;
    let cy2 = ((q2y - y0) / dy) as f32;
    if !(cx1.is_finite()
        && cy1.is_finite()
        && cx2.is_finite()
        && cy2.is_finite()
        && (-1e-4..=1.0 + 1e-4).contains(&cx1)
        && (-1e-4..=1.0 + 1e-4).contains(&cx2))
    {
        return None;
    }
    Some((
        y0 as f32,
        y3 as f32,
        [cx1.clamp(0.0, 1.0), cy1, cx2.clamp(0.0, 1.0), cy2],
    ))
}

fn apply_sequential_static_trims_pieces(
    geom: &IrGeom,
    ccw: bool,
    active_trims: &[&TrimSpec],
) -> Option<Vec<Vec<IrPathCmd>>> {
    let mut cmds = Vec::new();
    append_geom_as_path_cmds(geom, &mut cmds);
    if ccw {
        cmds = reverse_path_cmds(&cmds);
    }
    if cmds.is_empty() {
        return Some(Vec::new());
    }
    let mut pieces = vec![cmds];
    for tm in active_trims {
        if trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Zero) {
            return Some(Vec::new());
        }
        let mut next_pieces = Vec::new();
        for piece in pieces {
            let is_closed = piece.iter().any(|c| matches!(c, IrPathCmd::Close));
            let segs = collect_path_segs(&piece);
            let my_len: f32 = segs.iter().map(|s| s.len()).sum();
            let iv = eval_trim_intervals(
                my_len,
                0.0,
                my_len,
                tm.start.initial(),
                tm.end.initial(),
                tm.offset.initial(),
            );
            for (sub, _) in trim_path_cmds_pieces(&piece, &segs, my_len, is_closed, iv) {
                if !sub.is_empty() {
                    next_pieces.push(sub);
                }
            }
        }
        pieces = next_pieces;
        if pieces.is_empty() {
            break;
        }
    }
    let total_cmds: usize = pieces.iter().map(Vec::len).sum();
    if total_cmds > MAX_CMDS {
        return None;
    }
    Some(pieces)
}

fn apply_sequential_static_trims(
    geom: &IrGeom,
    ccw: bool,
    active_trims: &[&TrimSpec],
) -> Option<Vec<IrPathCmd>> {
    let pieces = apply_sequential_static_trims_pieces(geom, ccw, active_trims)?;
    let mut combined = Vec::new();
    for piece in pieces {
        combined.extend(piece);
    }
    Some(combined)
}

fn single_subpath_to_cubics(cmds: &[IrPathCmd]) -> Option<([f32; 2], Vec<[f32; 6]>)> {
    let mut start: Option<[f32; 2]> = None;
    let mut cur = [0.0f32; 2];
    let mut cubics = Vec::new();
    for cmd in cmds {
        match *cmd {
            IrPathCmd::MoveTo(x, y) => {
                if start.is_some() {
                    return None;
                }
                start = Some([x, y]);
                cur = [x, y];
            }
            IrPathCmd::LineTo(x, y) => {
                let c1 = [cur[0] + (x - cur[0]) / 3.0, cur[1] + (y - cur[1]) / 3.0];
                let c2 = [cur[0] + 2.0 * (x - cur[0]) / 3.0, cur[1] + 2.0 * (y - cur[1]) / 3.0];
                cubics.push([c1[0], c1[1], c2[0], c2[1], x, y]);
                cur = [x, y];
            }
            IrPathCmd::QuadTo(qx, qy, x, y) => {
                let c1 = [
                    cur[0] + (2.0 / 3.0) * (qx - cur[0]),
                    cur[1] + (2.0 / 3.0) * (qy - cur[1]),
                ];
                let c2 = [
                    x + (2.0 / 3.0) * (qx - x),
                    y + (2.0 / 3.0) * (qy - y),
                ];
                cubics.push([c1[0], c1[1], c2[0], c2[1], x, y]);
                cur = [x, y];
            }
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                cubics.push([x1, y1, x2, y2, x, y]);
                cur = [x, y];
            }
            IrPathCmd::Close => {
                if let Some(s) = start
                    && (cur[0] - s[0]).d_hypot(cur[1] - s[1]) > 1e-4
                {
                    let c1 = [
                        cur[0] + (s[0] - cur[0]) / 3.0,
                        cur[1] + (s[1] - cur[1]) / 3.0,
                    ];
                    let c2 = [
                        cur[0] + 2.0 * (s[0] - cur[0]) / 3.0,
                        cur[1] + 2.0 * (s[1] - cur[1]) / 3.0,
                    ];
                    cubics.push([c1[0], c1[1], c2[0], c2[1], s[0], s[1]]);
                    cur = s;
                }
            }
        }
    }
    Some((start?, cubics))
}

fn compose_effective_trim<'a>(
    trims: &'a [TrimSpec],
    geom_idx: usize,
) -> Option<std::borrow::Cow<'a, TrimSpec>> {
    compose_effective_trim_for_pred(trims, |tm| geom_idx < tm.geom_count)
}

fn compose_effective_trim_for_pred<'a>(
    trims: &'a [TrimSpec],
    pred: impl Fn(&TrimSpec) -> bool,
) -> Option<std::borrow::Cow<'a, TrimSpec>> {
    if let Some(z) = trims
        .iter()
        .filter(|tm| pred(tm))
        .find(|tm| trim_static_zero_or_full_pct(tm) == Some(TrimRegime::Zero))
    {
        return Some(std::borrow::Cow::Borrowed(z));
    }
    let active: Vec<&TrimSpec> = trims
        .iter()
        .filter(|tm| pred(tm) && trim_static_zero_or_full_pct(tm) != Some(TrimRegime::Full))
        .collect();
    if active.len() >= 2 && active.iter().all(|tm| !tm.individually) {
        let eval_composed = |f_opt: Option<f32>| -> Option<(f32, f32, f32)> {
            let mut lo = 0.0_f32;
            let mut hi = 1.0_f32;
            for (idx, tm) in active.iter().enumerate() {
                let (s_val, e_val, o_val) = match f_opt {
                    Some(f) => (
                        tm.start.eval_at_frame(f),
                        tm.end.eval_at_frame(f),
                        tm.offset.eval_at_frame(f),
                    ),
                    None => (tm.start.initial(), tm.end.initial(), tm.offset.initial()),
                };
                let raw_s = (s_val.min(e_val) * 0.01).clamp(0.0, 1.0);
                let raw_e = (s_val.max(e_val) * 0.01).clamp(0.0, 1.0);
                if idx == 0 {
                    let o_turns = o_val / 360.0;
                    lo = raw_s + o_turns;
                    hi = raw_e + o_turns;
                    continue;
                }
                let o = (o_val / 360.0).rem_euclid(1.0);
                let mut s = raw_s + o;
                let mut e = raw_e + o;
                if s >= 1.0 - 1e-6 {
                    s -= 1.0;
                    e -= 1.0;
                }
                if e > 1.0 + 1e-4 {
                    return None;
                }
                let span = hi - lo;
                hi = lo + e.min(1.0) * span;
                lo += s.min(1.0) * span;
            }
            Some((0.0, (hi - lo).clamp(0.0, 1.0) * 100.0, lo * 360.0))
        };
        let all_static = active.iter().all(|tm| {
            !tm.start.is_animated() && !tm.end.is_animated() && !tm.offset.is_animated()
        });
        if all_static {
            if let Some((s_pct, e_pct, o_deg)) = eval_composed(None) {
                let mut composed = active[0].clone();
                composed.start = ScalarProp {
                    static_val: s_pct,
                    keyframes: Vec::new(),
                };
                composed.end = ScalarProp {
                    static_val: e_pct,
                    keyframes: Vec::new(),
                };
                composed.offset = ScalarProp {
                    static_val: o_deg,
                    keyframes: Vec::new(),
                };
                return Some(std::borrow::Cow::Owned(composed));
            }
        } else {
            let animated_trim_count = active
                .iter()
                .filter(|tm| {
                    tm.start.is_animated() || tm.end.is_animated() || tm.offset.is_animated()
                })
                .count();
            let mut knots: Vec<f32> = Vec::new();
            let mut hold_pre: Vec<f32> = Vec::new();
            for tm in &active {
                for prop in [&tm.start, &tm.end, &tm.offset] {
                    for (i, kf) in prop.keyframes.iter().enumerate() {
                        knots.push(kf.frame);
                        if let Some(next) = prop.keyframes.get(i + 1)
                            && next.frame > kf.frame + 2e-3
                        {
                            match kf.easing {
                                IrSegEasing::Discrete => {
                                    let pre = next.frame - 1e-3;
                                    knots.push(pre);
                                    hold_pre.push(pre);
                                }
                                IrSegEasing::CubicBezier(..) => {
                                    for s in 1..8 {
                                        knots.push(
                                            kf.frame
                                                + (next.frame - kf.frame) * (s as f32 / 8.0),
                                        );
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            knots.sort_by(f32::total_cmp);
            knots.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
            // Insert exact crossing knots wherever any constituent trim's `start` and `end` cross
            // (`min(s,e)` / `max(s,e)` has a zero-span kink at `s(f) == e(f)`).
            if knots.len() >= 2 {
                let mut crossings: Vec<f32> = Vec::new();
                for pair in knots.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    if b <= a + 2e-3 || hold_pre.iter().any(|&p| (p - a).abs() <= 2e-4) {
                        continue;
                    }
                    for tm in &active {
                        let da = tm.start.eval_at_frame(a) - tm.end.eval_at_frame(a);
                        let db = tm.start.eval_at_frame(b) - tm.end.eval_at_frame(b);
                        if (da < -1e-4 && db > 1e-4) || (da > 1e-4 && db < -1e-4) {
                            let mut lo = a;
                            let mut hi = b;
                            let inc = db > da;
                            for _ in 0..18 {
                                let mid = 0.5 * (lo + hi);
                                let dm = tm.start.eval_at_frame(mid) - tm.end.eval_at_frame(mid);
                                if (dm < 0.0) == inc {
                                    lo = mid;
                                } else {
                                    hi = mid;
                                }
                            }
                            crossings.push(0.5 * (lo + hi));
                        }
                    }
                }
                if !crossings.is_empty() {
                    knots.extend(crossings);
                    knots.sort_by(f32::total_cmp);
                    knots.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
                }
            }
            let any_inner_anim_offset = active.iter().skip(1).any(|tm| tm.offset.is_animated());
            if (animated_trim_count >= 2 || any_inner_anim_offset) && knots.len() >= 2 {
                // Composing two or more simultaneously animated trims produces nonlinear
                // products (e.g. `u * (1 - u)`), so subdivide every continuous span.
                let mut subdivided = Vec::with_capacity(knots.len() * 8);
                for pair in knots.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    subdivided.push(a);
                    if b > a + 2e-3
                        && !hold_pre.iter().any(|&p| (p - a).abs() <= 2e-4)
                    {
                        for s in 1..8 {
                            subdivided.push(a + (b - a) * (s as f32 / 8.0));
                        }
                    }
                }
                if let Some(&last) = knots.last() {
                    subdivided.push(last);
                }
                subdivided.sort_by(f32::total_cmp);
                subdivided.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
                if subdivided.len() <= 512 {
                    knots = subdivided;
                }
            }
            if knots.len() >= 2 && knots.len() <= 512 {
                let mut s_kfs = Vec::with_capacity(knots.len());
                let mut e_kfs = Vec::with_capacity(knots.len());
                let mut o_kfs = Vec::with_capacity(knots.len());
                let mut ok = true;
                for &f in &knots {
                    let Some((s_pct, e_pct, o_deg)) = eval_composed(Some(f)) else {
                        ok = false;
                        break;
                    };
                    let easing = if hold_pre.iter().any(|&p| (p - f).abs() <= 2e-4) {
                        IrSegEasing::Discrete
                    } else {
                        IrSegEasing::Linear
                    };
                    s_kfs.push(Kf {
                        frame: f,
                        value: s_pct,
                        easing,
                    });
                    e_kfs.push(Kf {
                        frame: f,
                        value: e_pct,
                        easing,
                    });
                    o_kfs.push(Kf {
                        frame: f,
                        value: o_deg,
                        easing,
                    });
                }
                if ok {
                    let mut composed = active[0].clone();
                    let s_varies = s_kfs
                        .iter()
                        .any(|k| (k.value - s_kfs[0].value).abs() > 1e-4);
                    let e_varies = e_kfs
                        .iter()
                        .any(|k| (k.value - e_kfs[0].value).abs() > 1e-4);
                    let o_varies = o_kfs
                        .iter()
                        .any(|k| (k.value - o_kfs[0].value).abs() > 1e-4);
                    composed.start = ScalarProp {
                        static_val: s_kfs[0].value,
                        keyframes: if s_varies { s_kfs } else { Vec::new() },
                    };
                    composed.end = ScalarProp {
                        static_val: e_kfs[0].value,
                        keyframes: if e_varies { e_kfs } else { Vec::new() },
                    };
                    composed.offset = ScalarProp {
                        static_val: o_kfs[0].value,
                        keyframes: if o_varies { o_kfs } else { Vec::new() },
                    };
                    return Some(std::borrow::Cow::Owned(composed));
                }
            }
        }
    }
    active
        .last()
        .copied()
        .or_else(|| trims.iter().rev().find(|tm| pred(tm)))
        .map(std::borrow::Cow::Borrowed)
}

fn combine_rot_with_auto_orient(
    rot: &ScalarProp,
    pos: &Vec2Prop,
    pos_sep: Option<&(ScalarProp, ScalarProp)>,
    comp_ip: f32,
    comp_op: f32,
) -> ScalarProp {
    let eval_pos = |f: f32| -> [f32; 2] {
        match pos_sep {
            Some((px, py)) => [px.eval_at_frame(f), py.eval_at_frame(f)],
            None => pos.eval_at_frame(f),
        }
    };
    let mut knots: Vec<f32> = Vec::new();
    let mut hold_pre_frames: Vec<f32> = Vec::new();
    for (i, kf) in rot.keyframes.iter().enumerate() {
        knots.push(kf.frame);
        if let Some(next) = rot.keyframes.get(i + 1)
            && next.frame > kf.frame + 2e-3
        {
            match kf.easing {
                IrSegEasing::Discrete => {
                    let pre = next.frame - 1e-3;
                    knots.push(pre);
                    hold_pre_frames.push(pre);
                }
                IrSegEasing::CubicBezier(..) => {
                    for s in 1..16 {
                        knots.push(kf.frame + (next.frame - kf.frame) * (s as f32 / 16.0));
                    }
                }
                _ => {}
            }
        }
    }
    let mut pos_kf_frames: Vec<f32> = Vec::new();
    if let Some((px, py)) = pos_sep {
        for (i, kf) in px.keyframes.iter().enumerate() {
            knots.push(kf.frame);
            pos_kf_frames.push(kf.frame);
            if let Some(next) = px.keyframes.get(i + 1)
                && next.frame > kf.frame + 2e-3
                && matches!(kf.easing, IrSegEasing::CubicBezier(..))
            {
                for s in 1..16 {
                    knots.push(kf.frame + (next.frame - kf.frame) * (s as f32 / 16.0));
                }
            }
        }
        for (i, kf) in py.keyframes.iter().enumerate() {
            knots.push(kf.frame);
            pos_kf_frames.push(kf.frame);
            if let Some(next) = py.keyframes.get(i + 1)
                && next.frame > kf.frame + 2e-3
                && matches!(kf.easing, IrSegEasing::CubicBezier(..))
            {
                for s in 1..16 {
                    knots.push(kf.frame + (next.frame - kf.frame) * (s as f32 / 16.0));
                }
            }
        }
    } else {
        let pairs = pos.sample_knot_pairs();
        for (i, &(f, easing)) in pairs.iter().enumerate() {
            knots.push(f);
            pos_kf_frames.push(f);
            if let Some(&(nf, _)) = pairs.get(i + 1)
                && nf > f + 2e-3
                && matches!(easing, IrSegEasing::CubicBezier(..))
            {
                for s in 1..16 {
                    knots.push(f + (nf - f) * (s as f32 / 16.0));
                }
            }
        }
    }
    let lo = knots.iter().copied().fold(comp_ip, f32::min);
    let hi = knots.iter().copied().fold(comp_op, f32::max);
    let span = (hi - lo).max(1.0);
    let steps = (span.ceil() as usize).clamp(8, 64);
    for i in 0..=steps {
        knots.push(lo + span * (i as f32 / steps as f32));
    }
    knots.sort_by(f32::total_cmp);
    knots.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);

    let dt = (span * 1e-3).clamp(1e-3, 0.05);
    let eval_tangent_dir = |f: f32, forward: bool| -> Option<f32> {
        let (p0, p1) = if forward {
            (eval_pos(f), eval_pos(f + dt))
        } else {
            (eval_pos(f - dt), eval_pos(f))
        };
        let mut dx = p1[0] - p0[0];
        let mut dy = p1[1] - p0[1];
        if dx.d_hypot(dy) <= 1e-5 {
            let (q0, q1) = if forward {
                (eval_pos(f), eval_pos(f + dt * 4.0))
            } else {
                (eval_pos(f - dt * 4.0), eval_pos(f))
            };
            dx = q1[0] - q0[0];
            dy = q1[1] - q0[1];
        }
        (dx.d_hypot(dy) > 1e-5).then(|| dy.d_atan2(dx).to_degrees())
    };
    let eval_tangent = |f: f32| -> Option<f32> {
        let p_a = eval_pos(f - dt);
        let p_b = eval_pos(f + dt);
        let dx = p_b[0] - p_a[0];
        let dy = p_b[1] - p_a[1];
        if dx.d_hypot(dy) <= 1e-5 {
            return eval_tangent_dir(f, true).or_else(|| eval_tangent_dir(f, false));
        }
        Some(dy.d_atan2(dx).to_degrees())
    };
    // Before the first movement (e.g. first keyframe at t > 0), adopt the initial motion tangent.
    let initial_deg = knots.iter().find_map(|&f| eval_tangent(f)).unwrap_or(0.0);
    let unwrap_deg = |mut deg: f32, reference: Option<f32>| -> f32 {
        if let Some(pd) = reference {
            while deg - pd > 180.0 {
                deg -= 360.0;
            }
            while deg - pd < -180.0 {
                deg += 360.0;
            }
        }
        deg
    };
    let mut prev_deg: Option<f32> = None;
    let mut kfs: Vec<Kf<f32>> = Vec::with_capacity(knots.len());
    for f in knots {
        let is_interior_pos_kf = f > lo + 2e-3
            && f < hi - 2e-3
            && pos_kf_frames.iter().any(|&kf| (kf - f).abs() <= 1e-4);
        if is_interior_pos_kf
            && let (Some(in_raw), Some(out_raw)) =
                (eval_tangent_dir(f, false), eval_tangent_dir(f, true))
        {
            let diff = ((out_raw - in_raw + 180.0).rem_euclid(360.0) - 180.0).abs();
            if diff > 1.0 {
                let in_deg = unwrap_deg(in_raw, prev_deg);
                let pre = f - 1e-3;
                if kfs.last().is_none_or(|k| k.frame < pre - 1e-4) {
                    kfs.push(Kf {
                        frame: pre,
                        value: rot.eval_at_frame(pre) + in_deg,
                        easing: IrSegEasing::Discrete,
                    });
                }
                let out_deg = unwrap_deg(out_raw, Some(in_deg));
                prev_deg = Some(out_deg);
                let is_hold_pre = hold_pre_frames.iter().any(|&pf| (pf - f).abs() <= 2e-4);
                kfs.push(Kf {
                    frame: f,
                    value: rot.eval_at_frame(f) + out_deg,
                    easing: if is_hold_pre {
                        IrSegEasing::Discrete
                    } else {
                        IrSegEasing::Linear
                    },
                });
                continue;
            }
        }
        let orient_deg = unwrap_deg(
            eval_tangent(f).unwrap_or_else(|| prev_deg.unwrap_or(initial_deg)),
            prev_deg,
        );
        prev_deg = Some(orient_deg);
        let is_hold_pre = hold_pre_frames.iter().any(|&pf| (pf - f).abs() <= 2e-4);
        kfs.push(Kf {
            frame: f,
            value: rot.eval_at_frame(f) + orient_deg,
            easing: if is_hold_pre {
                IrSegEasing::Discrete
            } else {
                IrSegEasing::Linear
            },
        });
    }
    let init = kfs.first().map_or(rot.initial(), |k| k.value);
    ScalarProp {
        static_val: init,
        keyframes: kfs,
    }
}

fn parse_color_prop(val: Option<&Value>) -> ColorProp {
    let default = IrColor::Rgba(0x0000_00ff);
    let Some(obj) = val.and_then(Value::as_object) else {
        return ColorProp {
            static_val: default,
            keyframes: Vec::new(),
        };
    };
    let animated = is_lottie_prop_animated(obj);
    let Some(k) = obj.get("k") else {
        return ColorProp {
            static_val: default,
            keyframes: Vec::new(),
        };
    };
    if !animated {
        return ColorProp {
            static_val: parse_lottie_color(k).unwrap_or(default),
            keyframes: Vec::new(),
        };
    }
    let kfs = parse_color_keyframe_list(k);
    ColorProp {
        static_val: kfs.first().map(|kf| kf.value).unwrap_or(default),
        keyframes: kfs,
    }
}

fn parse_color_keyframe_list(k: &Value) -> Vec<Kf<IrColor>> {
    let Some(arr) = k.as_array() else {
        return Vec::new();
    };
    let has_split_axis = arr.iter().any(|entry| {
        let Some(obj) = entry.as_object() else {
            return false;
        };
        let e0 = parse_kf_easing_axis(obj, 0);
        (1..4).any(|ax| parse_kf_easing_axis(obj, ax) != e0)
    });
    if !has_split_axis {
        return parse_keyframe_list(k, parse_lottie_color);
    }
    let mut raw: Vec<(f32, [f32; 4], [IrSegEasing; 4])> = Vec::with_capacity(arr.len());
    let to_rgba_f32 = |c: IrColor| -> [f32; 4] {
        let [r, g, b, a] = c.resolve([0, 0, 0, 255]);
        [r as f32, g as f32, b as f32, a as f32]
    };
    for (idx, entry) in arr.iter().enumerate() {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let frame = f32_field(obj.get("t")).unwrap_or(0.0);
        let easings = [
            parse_kf_easing_axis(obj, 0),
            parse_kf_easing_axis(obj, 1),
            parse_kf_easing_axis(obj, 2),
            parse_kf_easing_axis(obj, 3),
        ];
        if let Some(sv) = obj.get("s").and_then(parse_lottie_color) {
            raw.push((frame, to_rgba_f32(sv), easings));
            if idx + 1 == arr.len() - 1
                && let Some(next_obj) = arr[idx + 1].as_object()
                && next_obj.get("s").is_none()
                && let Some(ev) = obj.get("e").and_then(parse_lottie_color)
            {
                let next_t = f32_field(next_obj.get("t")).unwrap_or(frame);
                raw.push((next_t, to_rgba_f32(ev), [IrSegEasing::Linear; 4]));
            }
        }
    }
    if raw.len() < 2 {
        return parse_keyframe_list(k, parse_lottie_color);
    }
    let mut out = Vec::with_capacity(raw.len() * 8);
    let pack = |c: [f32; 4]| {
        IrColor::rgba(
            c[0].round().clamp(0.0, 255.0) as u8,
            c[1].round().clamp(0.0, 255.0) as u8,
            c[2].round().clamp(0.0, 255.0) as u8,
            c[3].round().clamp(0.0, 255.0) as u8,
        )
    };
    for pair in raw.windows(2) {
        let (f0, c0, e0) = pair[0];
        let (f1, c1, _) = pair[1];
        let split = e0[1] != e0[0] || e0[2] != e0[0] || e0[3] != e0[0];
        if !split || (f1 - f0).abs() <= 1e-5 {
            out.push(Kf {
                frame: f0,
                value: pack(c0),
                easing: e0[0],
            });
            continue;
        }
        const SUBS: usize = 16;
        for s in 0..SUBS {
            let frac = s as f64 / SUBS as f64;
            let f = f0 + (f1 - f0) * frac as f32;
            let mut ch = [0.0f32; 4];
            for ax in 0..4 {
                let u = e0[ax].evaluate_ratio_f64(frac, 1.0);
                ch[ax] = c0[ax] + (c1[ax] - c0[ax]) * u;
            }
            out.push(Kf {
                frame: f,
                value: pack(ch),
                easing: IrSegEasing::Linear,
            });
        }
    }
    if let Some(&(fl, cl, _)) = raw.last() {
        out.push(Kf {
            frame: fl,
            value: pack(cl),
            easing: IrSegEasing::Linear,
        });
    }
    out
}

fn parse_keyframe_list<T: Clone>(
    k: &Value,
    parse_val: impl Fn(&Value) -> Option<T>,
) -> Vec<Kf<T>> {
    let Some(arr) = k.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, entry) in arr.iter().enumerate() {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let frame = f32_field(obj.get("t")).unwrap_or(0.0);
        let easing = parse_kf_easing(obj);
        if let Some(sv) = obj.get("s").and_then(&parse_val) {
            out.push(Kf {
                frame,
                value: sv,
                easing,
            });
            // Legacy Bodymovin 4.x: last-1 keyframe carries `e` and last keyframe only has `t`.
            if idx + 1 == arr.len() - 1
                && let Some(next_obj) = arr[idx + 1].as_object()
                    && next_obj.get("s").is_none()
                        && let Some(ev) = obj.get("e").and_then(&parse_val) {
                            let next_t = f32_field(next_obj.get("t")).unwrap_or(frame);
                            out.push(Kf {
                                frame: next_t,
                                value: ev,
                                easing: IrSegEasing::Linear,
                            });
                            break;
                        }
        }
    }
    out
}

fn parse_kf_easing(obj: &serde_json::Map<String, Value>) -> IrSegEasing {
    parse_kf_easing_axis(obj, 0)
}

fn parse_kf_easing_axis(obj: &serde_json::Map<String, Value>, axis: usize) -> IrSegEasing {
    if obj.get("h").and_then(Value::as_i64) == Some(1) {
        return IrSegEasing::Discrete;
    }
    let extract_axis = |v: Option<&Value>, key: &str| -> Option<f32> {
        let field = v?.get(key)?;
        f32_from_val(field).or_else(|| {
            let arr = field.as_array()?;
            arr.get(axis).or_else(|| arr.first()).and_then(f32_from_val)
        })
    };
    if let (Some(ox), Some(oy), Some(ix), Some(iy)) = (
        extract_axis(obj.get("o"), "x"),
        extract_axis(obj.get("o"), "y"),
        extract_axis(obj.get("i"), "x"),
        extract_axis(obj.get("i"), "y"),
    ) {
        if (ox - oy).abs() < 1e-4 && (ix - iy).abs() < 1e-4 {
            IrSegEasing::Linear
        } else {
            IrSegEasing::CubicBezier([ox.clamp(0.0, 1.0), oy, ix.clamp(0.0, 1.0), iy])
        }
    } else {
        IrSegEasing::Linear
    }
}

fn parse_bezier_geom(ks: Option<&Value>) -> Option<LoweredGeom> {
    let obj = ks?.as_object()?;
    let animated = is_lottie_prop_animated(obj);
    let k = obj.get("k")?;
    if !animated {
        let cmds = parse_bezier_shape(k)?;
        return Some(LoweredGeom {
            geom: IrGeom::Path(cmds),
            morph: None,
            geom_anim: None,
            ccw: false,
        });
    }
    let kfs = parse_keyframe_list(k, |sv| {
        if let Some(arr) = sv.as_array() {
            arr.first().and_then(parse_bezier_shape)
        } else {
            parse_bezier_shape(sv)
        }
    });
    let first = kfs.first()?.value.clone();
    let morph_ok = kfs.len() >= 2
        && kfs.windows(2).all(|w| {
            matches!(w[0].easing, IrSegEasing::Discrete)
                || (w[0].value.len() == w[1].value.len()
                    && cmds_tags_match(&w[0].value, &w[1].value))
        });
    Some(LoweredGeom {
        geom: IrGeom::Path(first),
        morph: if morph_ok { Some(kfs) } else { None },
        geom_anim: None,
        ccw: false,
    })
}

fn parse_bezier_shape(v: &Value) -> Option<Vec<IrPathCmd>> {
    let obj = v.as_object()?;
    let verts = obj.get("v")?.as_array()?;
    let ins = obj.get("i")?.as_array()?;
    let outs = obj.get("o")?.as_array()?;
    let closed = obj.get("c").and_then(Value::as_bool).unwrap_or(false);
    let n = verts.len().min(ins.len()).min(outs.len());
    if n == 0 {
        return None;
    }
    let v_pts: Vec<[f32; 2]> = verts[..n]
        .iter()
        .map(|p| parse_vec2_value(p).unwrap_or([0.0, 0.0]))
        .collect();
    let i_pts: Vec<[f32; 2]> = ins[..n]
        .iter()
        .map(|p| parse_vec2_value(p).unwrap_or([0.0, 0.0]))
        .collect();
    let o_pts: Vec<[f32; 2]> = outs[..n]
        .iter()
        .map(|p| parse_vec2_value(p).unwrap_or([0.0, 0.0]))
        .collect();

    let mut cmds = Vec::with_capacity(n + 2);
    cmds.push(IrPathCmd::MoveTo(v_pts[0][0], v_pts[0][1]));
    let seg_count = if closed { n } else { n.saturating_sub(1) };
    for idx in 0..seg_count {
        let next = (idx + 1) % n;
        let p0 = v_pts[idx];
        let p3 = v_pts[next];
        let c1 = [p0[0] + o_pts[idx][0], p0[1] + o_pts[idx][1]];
        let c2 = [p3[0] + i_pts[next][0], p3[1] + i_pts[next][1]];
        // Always emit CubicTo so animated path morphing has consistent command tags!
        cmds.push(IrPathCmd::CubicTo(c1[0], c1[1], c2[0], c2[1], p3[0], p3[1]));
    }
    if closed {
        cmds.push(IrPathCmd::Close);
    }
    Some(cmds)
}

fn cmds_tags_match(a: &[IrPathCmd], b: &[IrPathCmd]) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| {
        matches!(
            (x, y),
            (IrPathCmd::MoveTo(..), IrPathCmd::MoveTo(..))
                | (IrPathCmd::LineTo(..), IrPathCmd::LineTo(..))
                | (IrPathCmd::QuadTo(..), IrPathCmd::QuadTo(..))
                | (IrPathCmd::CubicTo(..), IrPathCmd::CubicTo(..))
                | (IrPathCmd::Close, IrPathCmd::Close)
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn build_polystar_cmds(
    sy: i64,
    pts: f32,
    pos: [f32; 2],
    rot_deg: f32,
    or_raw: f32,
    ir_raw: f32,
    os_raw: f32,
    is_raw: f32,
    force_cubic: bool,
) -> Vec<IrPathCmd> {
    const POLYSTAR_MAGIC: f32 = 0.47829;
    let [cx, cy] = pos;
    let rot = rot_deg.to_radians() - PI * 0.5;
    let or = or_raw.max(0.0);
    let ir = ir_raw.max(0.0);
    let os = os_raw / 100.0;
    let is_r = is_raw / 100.0;

    let max_pts = (MAX_CMDS.saturating_sub(2) / 2).min(512) as f32;
    let min_pts = if sy == 2 { 3.0 } else { 2.0 };
    let count = pts.max(min_pts).floor().clamp(min_pts, max_pts) as usize;
    let has_roundness = force_cubic || os.abs() > 1e-5 || (sy != 2 && is_r.abs() > 1e-5);
    let mut cmds = Vec::with_capacity(count * 2 + 2);
    if sy == 2 {
        // Regular polygon
        let step = 2.0 * PI / count as f32;
        let cp_len = (2.0 * PI * or / count as f32) * os * 0.25;
        for i in 0..count {
            let ang = rot + (i as f32) * step;
            let (s, c) = ang.d_sin_cos();
            let x = cx + c * or;
            let y = cy + s * or;
            if i == 0 {
                cmds.push(IrPathCmd::MoveTo(x, y));
            } else if has_roundness {
                let prev_ang = rot + ((i - 1) as f32) * step;
                let (ps, pc) = prev_ang.d_sin_cos();
                let px = cx + pc * or;
                let py = cy + ps * or;
                cmds.push(IrPathCmd::CubicTo(
                    px - ps * cp_len,
                    py + pc * cp_len,
                    x + s * cp_len,
                    y - c * cp_len,
                    x,
                    y,
                ));
            } else {
                cmds.push(IrPathCmd::LineTo(x, y));
            }
        }
        if has_roundness {
            let prev_ang = rot + ((count - 1) as f32) * step;
            let (ps, pc) = prev_ang.d_sin_cos();
            let px = cx + pc * or;
            let py = cy + ps * or;
            let (s0, c0) = rot.d_sin_cos();
            let x0 = cx + c0 * or;
            let y0 = cy + s0 * or;
            cmds.push(IrPathCmd::CubicTo(
                px - ps * cp_len,
                py + pc * cp_len,
                x0 + s0 * cp_len,
                y0 - c0 * cp_len,
                x0,
                y0,
            ));
        }
    } else {
        // Star
        let total = count * 2;
        let step = PI / count as f32;
        let vertex = |idx: usize| -> (f32, f32, f32, f32, f32) {
            let ang = rot + (idx as f32) * step;
            let (s, c) = ang.d_sin_cos();
            let (rad, rnd) = if idx.is_multiple_of(2) { (or, os) } else { (ir, is_r) };
            let cp = (2.0 * PI * rad / total as f32) * rnd * POLYSTAR_MAGIC;
            (cx + c * rad, cy + s * rad, s, c, cp)
        };
        let (x0, y0, s0, c0, cp0) = vertex(0);
        cmds.push(IrPathCmd::MoveTo(x0, y0));
        let (mut px, mut py, mut ps, mut pc, mut pcp) = (x0, y0, s0, c0, cp0);
        for i in 1..total {
            let (x, y, s, c, cp) = vertex(i);
            if has_roundness {
                cmds.push(IrPathCmd::CubicTo(
                    px - ps * pcp,
                    py + pc * pcp,
                    x + s * cp,
                    y - c * cp,
                    x,
                    y,
                ));
            } else {
                cmds.push(IrPathCmd::LineTo(x, y));
            }
            (px, py, ps, pc, pcp) = (x, y, s, c, cp);
        }
        if has_roundness {
            cmds.push(IrPathCmd::CubicTo(
                px - ps * pcp,
                py + pc * pcp,
                x0 + s0 * cp0,
                y0 - c0 * cp0,
                x0,
                y0,
            ));
        }
    }
    cmds.push(IrPathCmd::Close);
    cmds
}

fn parse_lottie_dashes(d: Option<&Value>) -> (Vec<ScalarProp>, ScalarProp) {
    let mut dashes = Vec::new();
    let mut offset = ScalarProp {
        static_val: 0.0,
        keyframes: Vec::new(),
    };
    let Some(arr) = d.and_then(Value::as_array) else {
        return (dashes, offset);
    };
    for entry in arr {
        let Some(n) = entry.get("n").and_then(Value::as_str) else {
            continue;
        };
        if n == "o" {
            offset = parse_scalar_prop(entry.get("v"), 0.0);
        } else {
            dashes.push(parse_scalar_prop(entry.get("v"), 0.0));
        }
    }
    (dashes, offset)
}

fn compose_lottie_matrix(
    pos: [f32; 2],
    rot_deg: f32,
    skew_deg: f32,
    skew_axis_deg: f32,
    scale_pct: [f32; 2],
    anchor: [f32; 2],
) -> [f32; 6] {
    let mut m = [1.0, 0.0, 0.0, 1.0, pos[0], pos[1]];
    if rot_deg.abs() > 1e-5 {
        let rad = rot_deg.to_radians();
        let (s, c) = rad.d_sin_cos();
        m = mul_affine(m, [c, s, -s, c, 0.0, 0.0]);
    }
    if skew_deg.abs() > 1e-5 {
        m = mul_affine(m, lottie_skew_matrix(skew_deg, skew_axis_deg));
    }
    let sx = scale_pct[0] * 0.01;
    let sy = scale_pct[1] * 0.01;
    if (sx - 1.0).abs() > 1e-5 || (sy - 1.0).abs() > 1e-5 {
        m = mul_affine(m, [sx, 0.0, 0.0, sy, 0.0, 0.0]);
    }
    if anchor[0].abs() > 1e-5 || anchor[1].abs() > 1e-5 {
        m = mul_affine(m, [1.0, 0.0, 0.0, 1.0, -anchor[0], -anchor[1]]);
    }
    m
}

fn lottie_skew_matrix(skew_deg: f32, axis_deg: f32) -> [f32; 6] {
    let axis = axis_deg.to_radians();
    let (sa, ca) = axis.d_sin_cos();
    let tan_sk = (-skew_deg).to_radians().d_tan();
    let r_pos = [ca, sa, -sa, ca, 0.0, 0.0];
    let sh = [1.0, 0.0, tan_sk, 1.0, 0.0, 0.0];
    let r_neg = [ca, -sa, sa, ca, 0.0, 0.0];
    mul_affine(mul_affine(r_neg, sh), r_pos)
}

fn parse_vec2_value(v: &Value) -> Option<[f32; 2]> {
    let arr = v.as_array()?;
    let x = arr.first().and_then(f32_from_val)?;
    let y = arr.get(1).and_then(f32_from_val).unwrap_or(x);
    Some([x, y])
}

fn parse_lottie_color(v: &Value) -> Option<IrColor> {
    let arr = v.as_array()?;
    let rf = arr.first().and_then(f32_from_val)?;
    let gf = arr.get(1).and_then(f32_from_val)?;
    let bf = arr.get(2).and_then(f32_from_val)?;
    let is_255 = rf > 1.001 || gf > 1.001 || bf > 1.001;
    let to_u8 = |c: f32| -> u8 {
        if !c.is_finite() {
            return 0;
        }
        let scaled = if is_255 { c } else { c * 255.0 };
        scaled.round().clamp(0.0, 255.0) as u8
    };
    let r = to_u8(rf);
    let g = to_u8(gf);
    let b = to_u8(bf);
    let a = arr
        .get(3)
        .and_then(f32_from_val)
        .map(lottie_channel_to_u8)
        .unwrap_or(255);
    Some(IrColor::rgba(r, g, b, a))
}

fn lottie_channel_to_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    // Lottie stores colours in 0..=1 (modern) or 0..=255 (some legacy exporters).
    let scaled = if v > 1.001 { v } else { v * 255.0 };
    scaled.round().clamp(0.0, 255.0) as u8
}

fn parse_hex_rgba(s: &str) -> Option<IrColor> {
    let rgb = vecanim_ir::Rgb::from_hex(s).ok()?;
    let [r, g, b] = rgb.channels();
    Some(IrColor::rgba(r, g, b, 255))
}

fn sample_rgb_stops_side(stops: &[(f32, [f32; 3])], t: f32, right_side: bool) -> [u8; 3] {
    let to_rgb = |c: [f32; 3]| -> [u8; 3] {
        [
            c[0].round().clamp(0.0, 255.0) as u8,
            c[1].round().clamp(0.0, 255.0) as u8,
            c[2].round().clamp(0.0, 255.0) as u8,
        ]
    };
    if stops.is_empty() {
        return [0, 0, 0];
    }
    let exact = if right_side {
        stops.iter().rfind(|(o, _)| (*o - t).abs() < 1e-4)
    } else {
        stops.iter().find(|(o, _)| (*o - t).abs() < 1e-4)
    };
    if let Some((_, c)) = exact {
        return to_rgb(*c);
    }
    if t <= stops[0].0 || stops.len() == 1 {
        return to_rgb(stops[0].1);
    }
    let last = *stops.last().unwrap();
    if t >= last.0 {
        return to_rgb(last.1);
    }
    for i in 0..stops.len() - 1 {
        let (o0, c0) = stops[i];
        let (o1, c1) = stops[i + 1];
        if t < o1 {
            let span = o1 - o0;
            let f = if span > 1e-6 {
                ((t - o0) / span).clamp(0.0, 1.0)
            } else {
                1.0
            };
            return [
                (c0[0] + (c1[0] - c0[0]) * f).round().clamp(0.0, 255.0) as u8,
                (c0[1] + (c1[1] - c0[1]) * f).round().clamp(0.0, 255.0) as u8,
                (c0[2] + (c1[2] - c0[2]) * f).round().clamp(0.0, 255.0) as u8,
            ];
        }
    }
    to_rgb(last.1)
}

fn reverse_path_cmds(cmds: &[IrPathCmd]) -> Vec<IrPathCmd> {
    let mut out = Vec::with_capacity(cmds.len());
    let mut i = 0usize;
    while i < cmds.len() {
        let IrPathCmd::MoveTo(sx, sy) = cmds[i] else {
            i += 1;
            continue;
        };
        i += 1;
        enum Seg {
            Line((f32, f32)),
            Quad((f32, f32), (f32, f32)),
            Cubic((f32, f32), (f32, f32), (f32, f32)),
        }
        let mut segs: Vec<Seg> = Vec::new();
        let mut cur = (sx, sy);
        let mut closed = false;
        while i < cmds.len() {
            match cmds[i] {
                IrPathCmd::MoveTo(..) => break,
                IrPathCmd::LineTo(x, y) => {
                    segs.push(Seg::Line(cur));
                    cur = (x, y);
                    i += 1;
                }
                IrPathCmd::QuadTo(cx, cy, x, y) => {
                    segs.push(Seg::Quad(cur, (cx, cy)));
                    cur = (x, y);
                    i += 1;
                }
                IrPathCmd::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                    segs.push(Seg::Cubic(cur, (c1x, c1y), (c2x, c2y)));
                    cur = (x, y);
                    i += 1;
                }
                IrPathCmd::Close => {
                    closed = true;
                    i += 1;
                    break;
                }
            }
        }
        if closed && ((cur.0 - sx).abs() > 1e-6 || (cur.1 - sy).abs() > 1e-6) {
            segs.push(Seg::Line(cur));
            cur = (sx, sy);
        }
        out.push(IrPathCmd::MoveTo(cur.0, cur.1));
        for seg in segs.into_iter().rev() {
            match seg {
                Seg::Line(a) => out.push(IrPathCmd::LineTo(a.0, a.1)),
                Seg::Quad(a, c) => out.push(IrPathCmd::QuadTo(c.0, c.1, a.0, a.1)),
                Seg::Cubic(a, c1, c2) => {
                    out.push(IrPathCmd::CubicTo(c2.0, c2.1, c1.0, c1.1, a.0, a.1))
                }
            }
        }
        if closed {
            out.push(IrPathCmd::Close);
        }
    }
    out
}

fn append_geom_as_path_cmds(geom: &IrGeom, out: &mut Vec<IrPathCmd>) {
    const KAPPA: f32 = 0.552_284_8;
    match geom {
        IrGeom::Path(cmds) => out.extend_from_slice(cmds),
        IrGeom::Rect { x, y, w, h, rx, ry } => {
            if *w <= 0.0 || *h <= 0.0 {
                return;
            }
            let rx = if *rx > 0.0 && *ry > 0.0 {
                rx.min(*w * 0.5)
            } else {
                0.0
            };
            let ry = if rx > 0.0 && *ry > 0.0 {
                ry.min(*h * 0.5)
            } else {
                0.0
            };
            let x2 = *x + *w;
            let y2 = *y + *h;
            // Lottie rectangles start at the top-right corner and proceed clockwise.
            if rx <= 0.0 || ry <= 0.0 {
                out.push(IrPathCmd::MoveTo(x2, *y));
                out.push(IrPathCmd::LineTo(x2, y2));
                out.push(IrPathCmd::LineTo(*x, y2));
                out.push(IrPathCmd::LineTo(*x, *y));
                out.push(IrPathCmd::LineTo(x2, *y));
                out.push(IrPathCmd::Close);
            } else {
                let kx = rx * KAPPA;
                let ky = ry * KAPPA;
                out.push(IrPathCmd::MoveTo(x2, *y + ry));
                out.push(IrPathCmd::LineTo(x2, y2 - ry));
                out.push(IrPathCmd::CubicTo(x2, y2 - ry + ky, x2 - rx + kx, y2, x2 - rx, y2));
                out.push(IrPathCmd::LineTo(*x + rx, y2));
                out.push(IrPathCmd::CubicTo(*x + rx - kx, y2, *x, y2 - ry + ky, *x, y2 - ry));
                out.push(IrPathCmd::LineTo(*x, *y + ry));
                out.push(IrPathCmd::CubicTo(*x, *y + ry - ky, *x + rx - kx, *y, *x + rx, *y));
                out.push(IrPathCmd::LineTo(x2 - rx, *y));
                out.push(IrPathCmd::CubicTo(x2 - rx + kx, *y, x2, *y + ry - ky, x2, *y + ry));
                out.push(IrPathCmd::Close);
            }
        }
        IrGeom::Circle { cx, cy, r } => {
            if *r > 0.0 {
                append_ellipse_cmds(*cx, *cy, *r, *r, out);
            }
        }
        IrGeom::Ellipse { cx, cy, rx, ry } => {
            if *rx > 0.0 && *ry > 0.0 {
                append_ellipse_cmds(*cx, *cy, *rx, *ry, out);
            }
        }
        IrGeom::Line { x1, y1, x2, y2 } => {
            out.push(IrPathCmd::MoveTo(*x1, *y1));
            out.push(IrPathCmd::LineTo(*x2, *y2));
        }
    }
}

fn append_fixed_topology_rect_cmds(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rad: f32,
    out: &mut Vec<IrPathCmd>,
) {
    const KAPPA: f32 = 0.552_284_8;
    let r = rad.clamp(0.0, (w.min(h) * 0.5).max(0.0));
    let k = r * KAPPA;
    let x2 = x + w;
    let y2 = y + h;
    // Lottie rectangles start at the top-right corner `(x + w, y + r)` and proceed clockwise.
    out.push(IrPathCmd::MoveTo(x2, y + r));
    out.push(IrPathCmd::LineTo(x2, y2 - r));
    out.push(IrPathCmd::CubicTo(x2, y2 - r + k, x2 - r + k, y2, x2 - r, y2));
    out.push(IrPathCmd::LineTo(x + r, y2));
    out.push(IrPathCmd::CubicTo(x + r - k, y2, x, y2 - r + k, x, y2 - r));
    out.push(IrPathCmd::LineTo(x, y + r));
    out.push(IrPathCmd::CubicTo(x, y + r - k, x + r - k, y, x + r, y));
    out.push(IrPathCmd::LineTo(x2 - r, y));
    out.push(IrPathCmd::CubicTo(x2 - r + k, y, x2, y + r - k, x2, y + r));
    out.push(IrPathCmd::Close);
}

fn append_ellipse_cmds(cx: f32, cy: f32, rx: f32, ry: f32, out: &mut Vec<IrPathCmd>) {
    const KAPPA: f32 = 0.552_284_8;
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    // Lottie ellipses start at 12 o'clock (top) and proceed clockwise.
    out.push(IrPathCmd::MoveTo(cx, cy - ry));
    out.push(IrPathCmd::CubicTo(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy));
    out.push(IrPathCmd::CubicTo(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry));
    out.push(IrPathCmd::CubicTo(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy));
    out.push(IrPathCmd::CubicTo(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry));
    out.push(IrPathCmd::Close);
}

fn lerp_path_cmds(a: &[IrPathCmd], b: &[IrPathCmd], t: f32) -> Vec<IrPathCmd> {
    if a.len() != b.len() {
        return if t >= 1.0 { b.to_vec() } else { a.to_vec() };
    }
    let lerp = |u: f32, v: f32| u + (v - u) * t;
    let mut cmds = Vec::with_capacity(a.len());
    for (ca, cb) in a.iter().zip(b.iter()) {
        cmds.push(match (*ca, *cb) {
            (IrPathCmd::MoveTo(x1, y1), IrPathCmd::MoveTo(x2, y2)) => {
                IrPathCmd::MoveTo(lerp(x1, x2), lerp(y1, y2))
            }
            (IrPathCmd::LineTo(x1, y1), IrPathCmd::LineTo(x2, y2)) => {
                IrPathCmd::LineTo(lerp(x1, x2), lerp(y1, y2))
            }
            (IrPathCmd::QuadTo(ax1, ay1, ax, ay), IrPathCmd::QuadTo(bx1, by1, bx, by)) => {
                IrPathCmd::QuadTo(
                    lerp(ax1, bx1),
                    lerp(ay1, by1),
                    lerp(ax, bx),
                    lerp(ay, by),
                )
            }
            (
                IrPathCmd::CubicTo(ax1, ay1, ax2, ay2, ax, ay),
                IrPathCmd::CubicTo(bx1, by1, bx2, by2, bx, by),
            ) => IrPathCmd::CubicTo(
                lerp(ax1, bx1),
                lerp(ay1, by1),
                lerp(ax2, bx2),
                lerp(ay2, by2),
                lerp(ax, bx),
                lerp(ay, by),
            ),
            (IrPathCmd::Close, IrPathCmd::Close) => IrPathCmd::Close,
            _ => *ca,
        });
    }
    cmds
}

fn eval_morphed_path_cmds(kfs: &[Kf<Vec<IrPathCmd>>], frame: f32) -> Option<Vec<IrPathCmd>> {
    if kfs.is_empty() {
        return None;
    }
    if frame <= kfs[0].frame || kfs.len() == 1 {
        return Some(kfs[0].value.clone());
    }
    let last = kfs.last()?;
    if frame >= last.frame {
        return Some(last.value.clone());
    }
    for i in 0..kfs.len() - 1 {
        let a = &kfs[i];
        let b = &kfs[i + 1];
        if frame <= b.frame {
            let span = b.frame - a.frame;
            let raw = if span > 1e-5 {
                ((frame - a.frame) / span).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let t = a.easing.evaluate(raw);
            return Some(lerp_path_cmds(&a.value, &b.value, t));
        }
    }
    Some(last.value.clone())
}

fn estimate_morphed_path_length(kfs: &[Kf<Vec<IrPathCmd>>], frame: f32) -> Option<f32> {
    eval_morphed_path_cmds(kfs, frame).map(|cmds| estimate_geom_length(&IrGeom::Path(cmds)))
}

fn sample_alpha_stops_side(stops: &[(f32, f32)], t: f32, right_side: bool) -> f32 {
    if stops.is_empty() {
        return 1.0;
    }
    let exact = if right_side {
        stops.iter().rfind(|(o, _)| (*o - t).abs() < 1e-4)
    } else {
        stops.iter().find(|(o, _)| (*o - t).abs() < 1e-4)
    };
    if let Some((_, a)) = exact {
        return *a;
    }
    if t <= stops[0].0 || stops.len() == 1 {
        return stops[0].1;
    }
    let last = *stops.last().unwrap();
    if t >= last.0 {
        return last.1;
    }
    for i in 0..stops.len() - 1 {
        let (o0, a0) = stops[i];
        let (o1, a1) = stops[i + 1];
        if t < o1 {
            let span = o1 - o0;
            let f = if span > 1e-6 {
                ((t - o0) / span).clamp(0.0, 1.0)
            } else {
                1.0
            };
            return a0 + (a1 - a0) * f;
        }
    }
    last.1
}

fn estimate_geom_length(geom: &IrGeom) -> f32 {
    match geom {
        IrGeom::Rect { w, h, rx, ry, .. } => {
            let r = rx.min(*ry).min(w.min(*h) * 0.5).max(0.0);
            2.0 * (w + h) - 8.0 * r + 2.0 * PI * r
        }
        IrGeom::Circle { r, .. } => 2.0 * PI * r.max(0.0),
        IrGeom::Ellipse { rx, ry, .. } => {
            // Ramanujan's ellipse perimeter approximation.
            let a = rx.max(0.0);
            let b = ry.max(0.0);
            if a + b <= 0.0 {
                0.0
            } else {
                PI * (3.0 * (a + b) - ((3.0 * a + b) * (a + 3.0 * b)).sqrt())
            }
        }
        IrGeom::Line { x1, y1, x2, y2 } => (x2 - x1).d_hypot(y2 - y1),
        IrGeom::Path(cmds) => {
            let mut total = 0.0f32;
            let mut cur = (0.0f32, 0.0f32);
            let mut start = (0.0f32, 0.0f32);
            for &cmd in cmds {
                match cmd {
                    IrPathCmd::MoveTo(x, y) => {
                        cur = (x, y);
                        start = cur;
                    }
                    IrPathCmd::LineTo(x, y) => {
                        total += (x - cur.0).d_hypot(y - cur.1);
                        cur = (x, y);
                    }
                    IrPathCmd::QuadTo(x1, y1, x, y) => {
                        total += approx_quad_len(cur, (x1, y1), (x, y));
                        cur = (x, y);
                    }
                    IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                        total += approx_cubic_len(cur, (x1, y1), (x2, y2), (x, y));
                        cur = (x, y);
                    }
                    IrPathCmd::Close => {
                        total += (start.0 - cur.0).d_hypot(start.1 - cur.1);
                        cur = start;
                    }
                }
            }
            total
        }
    }
}

fn approx_quad_len(p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> f32 {
    const N: usize = 8;
    let mut len = 0.0;
    let mut prev = p0;
    for i in 1..=N {
        let t = i as f32 / N as f32;
        let u = 1.0 - t;
        let pt = (
            u * u * p0.0 + 2.0 * u * t * p1.0 + t * t * p2.0,
            u * u * p0.1 + 2.0 * u * t * p1.1 + t * t * p2.1,
        );
        len += (pt.0 - prev.0).d_hypot(pt.1 - prev.1);
        prev = pt;
    }
    len
}

fn approx_cubic_len(p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)) -> f32 {
    const N: usize = 12;
    let mut len = 0.0;
    let mut prev = p0;
    for i in 1..=N {
        let t = i as f32 / N as f32;
        let u = 1.0 - t;
        let pt = (
            u * u * u * p0.0
                + 3.0 * u * u * t * p1.0
                + 3.0 * u * t * t * p2.0
                + t * t * t * p3.0,
            u * u * u * p0.1
                + 3.0 * u * u * t * p1.1
                + 3.0 * u * t * t * p2.1
                + t * t * t * p3.1,
        );
        len += (pt.0 - prev.0).d_hypot(pt.1 - prev.1);
        prev = pt;
    }
    len
}

#[inline]
fn f32_from_val(v: &Value) -> Option<f32> {
    v.as_f64().map(|n| n as f32)
}

#[inline]
fn f32_field(v: Option<&Value>) -> Option<f32> {
    v.and_then(f32_from_val)
}

struct JsonNumericKf {
    t: f32,
    vals: Vec<f32>,
    easings: Vec<IrSegEasing>,
    to: Option<Vec<f32>>,
    ti: Option<Vec<f32>>,
}

fn eval_json_numeric_kfs(kfs: &[Value], frame: f32) -> Option<Value> {
    let mut parsed: Vec<JsonNumericKf> = Vec::with_capacity(kfs.len());
    let mut is_scalar = false;
    for (idx, kf) in kfs.iter().enumerate() {
        let obj = kf.as_object()?;
        let t = f32_field(obj.get("t")).unwrap_or(0.0);
        let s_val = obj.get("s").or_else(|| {
            if idx > 0 {
                kfs[idx - 1].get("e")
            } else {
                None
            }
        })?;
        let vals: Vec<f32> = if let Some(n) = f32_from_val(s_val) {
            is_scalar = true;
            vec![n]
        } else {
            let arr = s_val.as_array()?;
            arr.iter().filter_map(f32_from_val).collect()
        };
        if vals.is_empty() {
            return None;
        }
        let is_hold = obj.get("h").and_then(Value::as_i64) == Some(1);
        let easings: Vec<IrSegEasing> = (0..vals.len())
            .map(|axis| {
                if is_hold {
                    IrSegEasing::Discrete
                } else {
                    parse_kf_easing_axis(obj, axis)
                }
            })
            .collect();
        let to = obj
            .get("to")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(f32_from_val).collect::<Vec<f32>>())
            .filter(|v| v.iter().any(|x| x.abs() > 1e-6));
        let ti = obj
            .get("ti")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(f32_from_val).collect::<Vec<f32>>())
            .filter(|v| v.iter().any(|x| x.abs() > 1e-6));
        parsed.push(JsonNumericKf {
            t,
            vals,
            easings,
            to,
            ti,
        });
    }
    if parsed.is_empty() {
        return None;
    }
    let out_vec: Vec<f32> = if frame <= parsed[0].t || parsed.len() == 1 {
        parsed[0].vals.clone()
    } else if frame >= parsed.last().unwrap().t {
        parsed.last().unwrap().vals.clone()
    } else {
        let mut seg = 0usize;
        while seg + 2 < parsed.len() && frame >= parsed[seg + 1].t {
            seg += 1;
        }
        let a = &parsed[seg];
        let b = &parsed[seg + 1];
        let span = b.t - a.t;
        let len = a.vals.len().min(b.vals.len());
        let has_spatial = a.to.is_some() || a.ti.is_some();
        if has_spatial && len >= 2 {
            let u = if span.abs() <= 1e-6 {
                1.0
            } else {
                a.easings[0].evaluate_ratio_f64(f64::from(frame - a.t), f64::from(span))
            };
            let to = [
                a.to.as_ref().and_then(|v| v.first().copied()).unwrap_or(0.0),
                a.to.as_ref().and_then(|v| v.get(1).copied()).unwrap_or(0.0),
            ];
            let ti = [
                a.ti.as_ref().and_then(|v| v.first().copied()).unwrap_or(0.0),
                a.ti.as_ref().and_then(|v| v.get(1).copied()).unwrap_or(0.0),
            ];
            let pt2 = eval_spatial_cubic(
                [a.vals[0], a.vals[1]],
                to,
                [b.vals[0], b.vals[1]],
                ti,
                u,
            );
            let mut out = vec![pt2[0], pt2[1]];
            for i in 2..len {
                let ui = if span.abs() <= 1e-6 {
                    1.0
                } else {
                    a.easings[i].evaluate_ratio_f64(f64::from(frame - a.t), f64::from(span))
                };
                out.push(a.vals[i] + (b.vals[i] - a.vals[i]) * ui);
            }
            out
        } else {
            (0..len)
                .map(|i| {
                    let u = if span.abs() <= 1e-6 {
                        1.0
                    } else {
                        a.easings[i].evaluate_ratio_f64(f64::from(frame - a.t), f64::from(span))
                    };
                    a.vals[i] + (b.vals[i] - a.vals[i]) * u
                })
                .collect()
        }
    };
    if is_scalar && out_vec.len() == 1 {
        Some(serde_json::json!(out_vec[0]))
    } else {
        Some(serde_json::json!(out_vec))
    }
}

fn eval_json_bezier_kfs(kfs: &[Value], frame: f32) -> Option<Value> {
    fn extract_bez(v: &Value) -> Option<&serde_json::Map<String, Value>> {
        if let Some(arr) = v.as_array() {
            arr.first()?.as_object()
        } else {
            v.as_object()
        }
    }
    let mut parsed: Vec<(f32, &serde_json::Map<String, Value>, IrSegEasing)> =
        Vec::with_capacity(kfs.len());
    for (idx, kf) in kfs.iter().enumerate() {
        let obj = kf.as_object()?;
        let t = f32_field(obj.get("t")).unwrap_or(0.0);
        let s_val = obj.get("s").or_else(|| {
            if idx > 0 {
                kfs[idx - 1].get("e")
            } else {
                None
            }
        })?;
        let bez = extract_bez(s_val)?;
        if !bez.contains_key("v") {
            return None;
        }
        let easing = if obj.get("h").and_then(Value::as_i64) == Some(1) {
            IrSegEasing::Discrete
        } else {
            parse_kf_easing(obj)
        };
        parsed.push((t, bez, easing));
    }
    if parsed.is_empty() {
        return None;
    }
    if frame <= parsed[0].0 || parsed.len() == 1 {
        return Some(Value::Object(parsed[0].1.clone()));
    }
    if frame >= parsed.last().unwrap().0 {
        return Some(Value::Object(parsed.last().unwrap().1.clone()));
    }
    let mut seg = 0usize;
    while seg + 2 < parsed.len() && frame >= parsed[seg + 1].0 {
        seg += 1;
    }
    let (t0, b0, easing) = parsed[seg];
    let (t1, b1, _) = parsed[seg + 1];
    let span = t1 - t0;
    let u = if span.abs() <= 1e-6 {
        1.0
    } else {
        easing.evaluate_ratio_f64(f64::from(frame - t0), f64::from(span))
    };
    let lerp_pts = |k: &str| -> Option<Value> {
        let a = b0.get(k)?.as_array()?;
        let b = b1.get(k)?.as_array()?;
        if a.len() != b.len() {
            return Some(Value::Array(if u < 0.5 { a.clone() } else { b.clone() }));
        }
        let mut out = Vec::with_capacity(a.len());
        for (pa, pb) in a.iter().zip(b.iter()) {
            let xa = pa.get(0).and_then(f32_from_val).unwrap_or(0.0);
            let ya = pa.get(1).and_then(f32_from_val).unwrap_or(0.0);
            let xb = pb.get(0).and_then(f32_from_val).unwrap_or(0.0);
            let yb = pb.get(1).and_then(f32_from_val).unwrap_or(0.0);
            out.push(serde_json::json!([xa + (xb - xa) * u, ya + (yb - ya) * u]));
        }
        Some(Value::Array(out))
    };
    let mut res = b0.clone();
    if let Some(v) = lerp_pts("v") {
        res.insert("v".to_owned(), v);
    }
    if let Some(i) = lerp_pts("i") {
        res.insert("i".to_owned(), i);
    }
    if let Some(o) = lerp_pts("o") {
        res.insert("o".to_owned(), o);
    }
    Some(Value::Object(res))
}

fn freeze_lottie_value(val: &mut Value, frame: f32, depth: u8) {
    if depth > 48 {
        return;
    }
    match val {
        Value::Object(map) => {
            if is_lottie_prop_animated(map)
                && let Some(k_arr) = map.get("k").and_then(Value::as_array)
                && k_arr.first().and_then(Value::as_object).is_some()
                && let Some(static_k) = eval_json_numeric_kfs(k_arr, frame)
                    .or_else(|| eval_json_bezier_kfs(k_arr, frame))
            {
                map.insert("a".to_owned(), Value::from(0));
                map.insert("k".to_owned(), static_k);
                return;
            }
            for child in map.values_mut() {
                freeze_lottie_value(child, frame, depth + 1);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                freeze_lottie_value(item, frame, depth + 1);
            }
        }
        _ => {}
    }
}

fn freeze_layers_at_frame(
    layers: &[Value],
    target_lf: f32,
    comp_ip: f32,
    comp_op: f32,
    precomps: &HashMap<String, Vec<Value>>,
    fr: f32,
    depth: u8,
) -> Vec<Value> {
    if depth > MAX_TREE_DEPTH {
        return Vec::new();
    }
    // Collect parent `ind`s transitively referenced by any active or matte layer so inactive
    // parent layers are preserved as non-rendering Null (`ty: 3`) transform carriers.
    let mut by_ind: HashMap<i64, &Value> = HashMap::new();
    for layer in layers {
        if let Some(ind) = layer.get("ind").and_then(Value::as_i64) {
            by_ind.insert(ind, layer);
        }
    }
    let mut needed_parents: HashSet<i64> = HashSet::new();
    for layer in layers {
        let ty = layer.get("ty").and_then(Value::as_i64).unwrap_or(-1);
        let lip = f32_field(layer.get("ip")).unwrap_or(0.0);
        let lop = f32_field(layer.get("op")).unwrap_or(comp_op);
        let is_matte_src = layer.get("td").and_then(Value::as_i64).is_some_and(|v| v > 0);
        let active = lop > lip && target_lf >= lip - 1e-4 && target_lf < lop - 1e-4;
        if active || ty == 3 || is_matte_src {
            let mut cur_p = layer.get("parent").and_then(Value::as_i64);
            let mut guard = 0u8;
            while let Some(pid) = cur_p {
                guard += 1;
                if guard > 64 || !needed_parents.insert(pid) {
                    break;
                }
                cur_p = by_ind
                    .get(&pid)
                    .and_then(|pl| pl.get("parent").and_then(Value::as_i64));
            }
        }
    }

    let mut out = Vec::with_capacity(layers.len());
    for layer in layers {
        let ty = layer.get("ty").and_then(Value::as_i64).unwrap_or(-1);
        let lip = f32_field(layer.get("ip")).unwrap_or(0.0);
        let lop = f32_field(layer.get("op")).unwrap_or(comp_op);
        let is_null = ty == 3;
        let is_matte_src = layer.get("td").and_then(Value::as_i64).is_some_and(|v| v > 0);
        let is_needed_parent = layer
            .get("ind")
            .and_then(Value::as_i64)
            .is_some_and(|id| needed_parents.contains(&id));
        let active = lop > lip && target_lf >= lip - 1e-4 && target_lf < lop - 1e-4;
        if !active && !is_null && !is_matte_src && !is_needed_parent {
            continue;
        }
        let mut cloned = layer.clone();
        // If the layer uses auto-orient (`ao == 1`) with an animated position, bake the motion
        // tangent at `target_lf` into rotation before freezing `ks.p` to a static coordinate.
        if cloned.get("ao").and_then(Value::as_i64) == Some(1)
            && let Some(ks) = cloned.get("ks")
        {
            let (pos, pos_sep) = parse_position_prop(ks.get("p"));
            let pos_anim = pos.is_animated()
                || pos_sep
                    .as_ref()
                    .is_some_and(|(px, py)| px.is_animated() || py.is_animated());
            if pos_anim {
                let eval_p = |f: f32| -> [f32; 2] {
                    match &pos_sep {
                        Some((px, py)) => [px.eval_at_frame(f), py.eval_at_frame(f)],
                        None => pos.eval_at_frame(f),
                    }
                };
                let dt = 0.01_f32;
                // Match live `ao` corner semantics: sample outgoing (forward) tangent first,
                // falling back to incoming (backward) tangent only when stationary ahead.
                let p0 = eval_p(target_lf);
                let pf = eval_p(target_lf + dt);
                let mut dx = pf[0] - p0[0];
                let mut dy = pf[1] - p0[1];
                if dx.d_hypot(dy) <= 1e-5 {
                    let pf2 = eval_p(target_lf + dt * 4.0);
                    dx = pf2[0] - p0[0];
                    dy = pf2[1] - p0[1];
                    if dx.d_hypot(dy) <= 1e-5 {
                        let pb = eval_p(target_lf - dt);
                        dx = p0[0] - pb[0];
                        dy = p0[1] - pb[1];
                        if dx.d_hypot(dy) <= 1e-5 {
                            let pb2 = eval_p(target_lf - dt * 4.0);
                            dx = p0[0] - pb2[0];
                            dy = p0[1] - pb2[1];
                        }
                    }
                }
                if dx.d_hypot(dy) <= 1e-5 {
                    // When frozen after the last motion keyframe (or before the first), preserve
                    // the nearest non-zero motion segment's tangent just like the live `ao` path.
                    let mut kf_times: Vec<f32> = Vec::new();
                    match &pos_sep {
                        Some((px, py)) => {
                            kf_times.extend(px.keyframes.iter().map(|k| k.frame));
                            kf_times.extend(py.keyframes.iter().map(|k| k.frame));
                        }
                        None => {
                            kf_times.extend(pos.keyframes.iter().map(|k| k.frame));
                        }
                    }
                    kf_times.sort_by(|a, b| a.total_cmp(b));
                    kf_times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
                    // Search backwards from `target_lf` first.
                    for &kf in kf_times.iter().rev() {
                        if kf > target_lf + 1e-4 {
                            continue;
                        }
                        let q1 = eval_p(kf);
                        let q0 = eval_p(kf - dt * 4.0);
                        let tx = q1[0] - q0[0];
                        let ty = q1[1] - q0[1];
                        if tx.d_hypot(ty) > 1e-5 {
                            dx = tx;
                            dy = ty;
                            break;
                        }
                    }
                    // If still stationary (e.g. frozen before first keyframe), search forwards.
                    if dx.d_hypot(dy) <= 1e-5 {
                        for &kf in &kf_times {
                            if kf < target_lf - 1e-4 {
                                continue;
                            }
                            let q0 = eval_p(kf);
                            let q1 = eval_p(kf + dt * 4.0);
                            let tx = q1[0] - q0[0];
                            let ty = q1[1] - q0[1];
                            if tx.d_hypot(ty) > 1e-5 {
                                dx = tx;
                                dy = ty;
                                break;
                            }
                        }
                    }
                }
                if dx.d_hypot(dy) > 1e-5 {
                    let ao_deg = dy.d_atan2(dx).to_degrees();
                    let rot_prop =
                        parse_scalar_prop(ks.get("r").or_else(|| ks.get("rz")), 0.0);
                    let final_rot = rot_prop.eval_at_frame(target_lf) + ao_deg;
                    if let Some(ks_mut) = cloned.get_mut("ks").and_then(Value::as_object_mut) {
                        ks_mut.insert(
                            "r".to_owned(),
                            serde_json::json!({ "a": 0, "k": final_rot }),
                        );
                    }
                    if let Some(obj) = cloned.as_object_mut() {
                        obj.insert("ao".to_owned(), serde_json::json!(0));
                    }
                }
            }
        }
        freeze_lottie_value(&mut cloned, target_lf, 0);
        if let Some(obj) = cloned.as_object_mut() {
            if !active && !is_null && !is_matte_src && is_needed_parent {
                // Keep inactive parent solely as a Null transform carrier.
                obj.insert("ty".to_owned(), serde_json::json!(3));
                obj.insert("ip".to_owned(), serde_json::json!(comp_ip));
                obj.insert("op".to_owned(), serde_json::json!(comp_op));
            } else if active || is_null {
                obj.insert("ip".to_owned(), serde_json::json!(comp_ip));
                obj.insert("op".to_owned(), serde_json::json!(comp_op));
            } else {
                // Hidden matte source remains inactive across composition.
                obj.insert("ip".to_owned(), serde_json::json!(comp_op + 1.0));
                obj.insert("op".to_owned(), serde_json::json!(comp_op + 1.0));
            }
            if ty == 0
                && !obj.contains_key("tm")
                && let Some(ref_id) = obj.get("refId").and_then(Value::as_str)
                && precomps.contains_key(ref_id)
            {
                let st = f32_field(obj.get("st")).unwrap_or(0.0);
                let sr = f32_field(obj.get("sr")).unwrap_or(1.0);
                let sub_lf = if sr.abs() > 1e-5 {
                    (target_lf - st) / sr
                } else {
                    0.0
                };
                obj.insert(
                    "tm".to_owned(),
                    serde_json::json!({"a": 0, "k": sub_lf / fr}),
                );
            }
        }
        out.push(cloned);
    }
    out
}

fn remap_lottie_value_with_samples(val: &mut Value, samples: &[(f32, f32, bool)], depth: u8) {
    if depth > 48 {
        return;
    }
    match val {
        Value::Object(map) => {
            if is_lottie_prop_animated(map)
                && let Some(k_arr) = map.get("k").and_then(Value::as_array)
                && k_arr.first().and_then(Value::as_object).is_some()
            {
                let mut new_kfs = Vec::with_capacity(samples.len());
                let mut ok = true;
                let is_hold_at_local = |lf: f32| -> bool {
                    let mut active_h = false;
                    for kf in k_arr {
                        if let Some(kt) = f32_field(kf.get("t")) {
                            if kt <= lf + 1e-4 {
                                active_h = kf.get("h").and_then(Value::as_i64) == Some(1);
                            } else {
                                break;
                            }
                        }
                    }
                    active_h
                };
                for &(comp_f, local_f, is_tm_hold) in samples {
                    let Some(ev) = eval_json_numeric_kfs(k_arr, local_f)
                        .or_else(|| eval_json_bezier_kfs(k_arr, local_f))
                    else {
                        ok = false;
                        break;
                    };
                    let s_val = if ev.is_object() {
                        Value::Array(vec![ev])
                    } else {
                        ev
                    };
                    if is_tm_hold || is_hold_at_local(local_f) {
                        new_kfs.push(serde_json::json!({
                            "t": comp_f,
                            "s": s_val,
                            "h": 1,
                        }));
                    } else {
                        new_kfs.push(serde_json::json!({
                            "t": comp_f,
                            "s": s_val,
                            "i": {"x": [0.5], "y": [0.5]},
                            "o": {"x": [0.5], "y": [0.5]},
                        }));
                    }
                }
                if ok && !new_kfs.is_empty() {
                    map.insert("k".to_owned(), Value::Array(new_kfs));
                    return;
                }
            }
            for child in map.values_mut() {
                remap_lottie_value_with_samples(child, samples, depth + 1);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                remap_lottie_value_with_samples(item, samples, depth + 1);
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn remap_layers_with_tm(
    layers: &[Value],
    tm: &ScalarProp,
    precomps: &HashMap<String, Vec<Value>>,
    fr: f32,
    comp_ip: f32,
    comp_op: f32,
    time_offset: f32,
    time_stretch: f32,
) -> Vec<Value> {
    let span = (comp_op - comp_ip).max(1.0);
    let steps = (span.ceil() as usize).clamp(2, 96);
    let stretch = if time_stretch.abs() > 1e-5 {
        time_stretch
    } else {
        1.0
    };
    let eval_local_at_comp = |comp_f: f32| -> f32 {
        let precomp_outer_f = (comp_f - time_offset) / stretch;
        tm.eval_at_frame(precomp_outer_f) * fr
    };
    let is_tm_hold_at_comp = |comp_f: f32| -> bool {
        let precomp_outer_f = (comp_f - time_offset) / stretch;
        let mut active_h = false;
        for kf in &tm.keyframes {
            if kf.frame <= precomp_outer_f + 1e-4 {
                active_h = matches!(kf.easing, IrSegEasing::Discrete);
            } else {
                break;
            }
        }
        active_h
    };
    let mut comp_frames: Vec<f32> = (0..=steps)
        .map(|i| comp_ip + span * (i as f32 / steps as f32))
        .collect();
    // Include exact `tm` keyframe timestamps, pre-jump timestamps before `tm` hold transitions,
    // and dense interior subdivisions on overshoot Bezier `tm` segments.
    for (i, kf) in tm.keyframes.iter().enumerate() {
        let cf = kf.frame * stretch + time_offset;
        if cf >= comp_ip && cf <= comp_op {
            comp_frames.push(cf);
        }
        if let Some(next_kf) = tm.keyframes.get(i + 1) {
            let next_cf = next_kf.frame * stretch + time_offset;
            if matches!(kf.easing, IrSegEasing::Discrete) && next_cf > cf + 2e-3 {
                let pre = (next_cf - 1e-3).clamp(comp_ip, comp_op);
                if pre >= comp_ip && pre <= comp_op {
                    comp_frames.push(pre);
                }
            }
            if let IrSegEasing::CubicBezier([x1, y1, x2, y2]) = kf.easing
                && (y1 < 0.0 || y1 > 1.0 || y2 < 0.0 || y2 > 1.0)
                && next_cf > cf + 1e-3
            {
                // Include analytical local extrema (`dB_y/dt = 0`) so narrow overshoot peaks
                // are always present in `base_grid` before boundary crossing bisection.
                let qa = f64::from(1.0 - 3.0 * y2 + 3.0 * y1);
                let qb = f64::from(2.0 * y2 - 4.0 * y1);
                let qc = f64::from(y1);
                let mut ext_ts = [f64::NAN; 2];
                let mut ext_n = 0usize;
                if qa.abs() > 1e-12 {
                    let disc = qb * qb - 4.0 * qa * qc;
                    if disc >= 0.0 {
                        let s = disc.sqrt();
                        ext_ts[0] = (-qb - s) / (2.0 * qa);
                        ext_ts[1] = (-qb + s) / (2.0 * qa);
                        ext_n = 2;
                    }
                } else if qb.abs() > 1e-12 {
                    ext_ts[0] = -qc / qb;
                    ext_n = 1;
                }
                for &t in &ext_ts[..ext_n] {
                    if t > 1e-6 && t < 1.0 - 1e-6 {
                        let om = 1.0 - t;
                        let bx = 3.0 * om * om * t * f64::from(x1)
                            + 3.0 * om * t * t * f64::from(x2)
                            + t * t * t;
                        let f = cf + (next_cf - cf) * (bx.clamp(0.0, 1.0) as f32);
                        if f >= comp_ip && f <= comp_op {
                            comp_frames.push(f);
                        }
                    }
                }
                let sub_steps = 16usize;
                for s in 1..sub_steps {
                    let f = cf + (next_cf - cf) * (s as f32 / sub_steps as f32);
                    if f >= comp_ip && f <= comp_op {
                        comp_frames.push(f);
                    }
                }
            }
        }
    }
    comp_frames.sort_by(f32::total_cmp);
    comp_frames.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    // Solve crossings where `tm(comp_f) * fr` enters or exits any sub-layer's `[ip, op)` window
    // so short-lived (e.g., 1-frame) sub-layers are never skipped by uniform coarse sampling.
    fn collect_local_kf_times(v: &Value, out: &mut Vec<f32>, depth: u8) {
        if depth > 24 || out.len() >= 2048 {
            return;
        }
        match v {
            Value::Object(map) => {
                if is_lottie_prop_animated(map)
                    && let Some(k_arr) = map.get("k").and_then(Value::as_array)
                {
                    for (idx, kf) in k_arr.iter().enumerate() {
                        if let Some(t) = f32_field(kf.get("t")) {
                            out.push(t);
                            if out.len() >= 2048 {
                                return;
                            }
                            if let Some(next_kf) = k_arr.get(idx + 1)
                                && let Some(t_next) = f32_field(next_kf.get("t"))
                                && t_next > t + 1e-3
                            {
                                let has_spatial = [kf.get("to"), kf.get("ti")]
                                    .into_iter()
                                    .flatten()
                                    .any(|arr| {
                                        arr.as_array().is_some_and(|a| {
                                            a.iter().any(|v| {
                                                v.as_f64().is_some_and(|x| x.abs() > 1e-4)
                                            })
                                        })
                                    });
                                let has_curve_ease = kf.get("h").and_then(Value::as_i64) != Some(1)
                                    && (kf.get("o").is_some() || kf.get("i").is_some());
                                if has_spatial || has_curve_ease {
                                    let subdivs = if has_spatial { 8usize } else { 4usize };
                                    for step in 1..subdivs {
                                        if out.len() >= 2048 {
                                            return;
                                        }
                                        out.push(t + (t_next - t) * (step as f32 / subdivs as f32));
                                    }
                                }
                            }
                        }
                    }
                    return;
                }
                for child in map.values() {
                    collect_local_kf_times(child, out, depth + 1);
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    collect_local_kf_times(item, out, depth + 1);
                }
            }
            _ => {}
        }
    }
    let mut vis_bounds: Vec<f32> = Vec::new();
    let mut kf_bounds: Vec<f32> = Vec::new();
    for layer in layers {
        let lip = f32_field(layer.get("ip")).unwrap_or(0.0);
        let lop = f32_field(layer.get("op")).unwrap_or(comp_op);
        if lop > lip {
            vis_bounds.push(lip);
            vis_bounds.push(lop);
            vis_bounds.push((lip + lop) * 0.5);
        }
        collect_local_kf_times(layer, &mut kf_bounds, 0);
    }
    vis_bounds.sort_by(f32::total_cmp);
    vis_bounds.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    kf_bounds.sort_by(f32::total_cmp);
    kf_bounds.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    let base_grid = comp_frames.clone();
    let mut extra_crossings: Vec<f32> = Vec::new();
    // Solve layer `[ip, op)` visibility crossings first, scaling the budget with the number of
    // layers so many brief sub-layers never starve later layers out of the sampling grid.
    let vis_budget = (layers.len().saturating_mul(24)).clamp(192, 4096);
    let kf_budget = vis_budget.saturating_add(128).min(4096);
    for (bounds, budget) in [(&vis_bounds, vis_budget), (&kf_bounds, kf_budget)] {
        for pair in base_grid.windows(2) {
            if extra_crossings.len() >= budget {
                break;
            }
            let (c0, c1) = (pair[0], pair[1]);
            let l0 = eval_local_at_comp(c0);
            let l1 = eval_local_at_comp(c1);
            let (lo_l, hi_l) = if l0 <= l1 { (l0, l1) } else { (l1, l0) };
            for &tb in bounds {
                if tb >= lo_l - 1e-4 && tb <= hi_l + 1e-4 && (l1 - l0).abs() > 1e-6 {
                    let mut a = c0;
                    let mut b = c1;
                    let inc = l1 > l0;
                    for _ in 0..16 {
                        let mid = 0.5 * (a + b);
                        let lm = eval_local_at_comp(mid);
                        if (lm < tb) == inc {
                            a = mid;
                        } else {
                            b = mid;
                        }
                    }
                    let c_cross = 0.5 * (a + b);
                    extra_crossings.push(c_cross);
                    // Add tight ±0.01-frame neighbors around every boundary crossing so half-open
                    // `[ip, op)` visibility (including reverse `tm` entering at `op - eps`) updates promptly.
                    let c_after = (c_cross + 1e-2).min(c1);
                    if c_after > c_cross + 1e-4 {
                        extra_crossings.push(c_after);
                    }
                    let c_before = (c_cross - 1e-2).max(c0);
                    if c_before < c_cross - 1e-4 {
                        extra_crossings.push(c_before);
                    }
                    if extra_crossings.len() >= budget {
                        break;
                    }
                }
            }
        }
    }
    comp_frames.extend(extra_crossings);
    comp_frames.sort_by(f32::total_cmp);
    comp_frames.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);

    let samples: Vec<(f32, f32, bool)> = comp_frames
        .into_iter()
        .map(|comp_f| (comp_f, eval_local_at_comp(comp_f), is_tm_hold_at_comp(comp_f)))
        .collect();
    let mut by_ind: HashMap<i64, &Value> = HashMap::new();
    for layer in layers {
        if let Some(ind) = layer.get("ind").and_then(Value::as_i64) {
            by_ind.insert(ind, layer);
        }
    }
    let mut needed_parents: HashSet<i64> = HashSet::new();
    for layer in layers {
        let lip = f32_field(layer.get("ip")).unwrap_or(0.0);
        let lop = f32_field(layer.get("op")).unwrap_or(comp_op);
        let any_vis = samples
            .iter()
            .any(|&(_, lf, _)| lop > lip && lf >= lip - 1e-4 && lf < lop - 1e-4);
        if any_vis {
            let mut cur_p = layer.get("parent").and_then(Value::as_i64);
            let mut guard = 0u8;
            while let Some(pid) = cur_p {
                guard += 1;
                if guard > 64 || !needed_parents.insert(pid) {
                    break;
                }
                cur_p = by_ind
                    .get(&pid)
                    .and_then(|pl| pl.get("parent").and_then(Value::as_i64));
            }
        }
    }
    let mut out = Vec::with_capacity(layers.len());
    for layer in layers {
        let lip = f32_field(layer.get("ip")).unwrap_or(0.0);
        let lop = f32_field(layer.get("op")).unwrap_or(comp_op);
        let ty = layer.get("ty").and_then(Value::as_i64).unwrap_or(-1);
        let is_needed_parent = layer
            .get("ind")
            .and_then(Value::as_i64)
            .is_some_and(|id| needed_parents.contains(&id));
        let mut cloned = layer.clone();
        remap_lottie_value_with_samples(&mut cloned, &samples, 0);
        if let Some(obj) = cloned.as_object_mut() {
            if ty != 3 {
                // Encode exact time-remapped `[lip, lop)` visibility into `ks.o` when needed.
                let vis_flags: Vec<bool> = samples
                    .iter()
                    .map(|&(_, lf, _)| lop > lip && lf >= lip - 1e-4 && lf < lop - 1e-4)
                    .collect();
                if vis_flags.iter().all(|&v| !v) {
                    if is_needed_parent {
                        obj.insert("ty".to_owned(), serde_json::json!(3));
                        obj.insert("ip".to_owned(), serde_json::json!(comp_ip));
                        obj.insert("op".to_owned(), serde_json::json!(comp_op));
                        out.push(cloned);
                    }
                    continue;
                }
                obj.insert("ip".to_owned(), serde_json::json!(comp_ip));
                obj.insert("op".to_owned(), serde_json::json!(comp_op));
                if ty == 0
                    && !obj.contains_key("tm")
                    && let Some(ref_id) = obj.get("refId").and_then(Value::as_str)
                    && precomps.contains_key(ref_id)
                {
                    let st = f32_field(obj.get("st")).unwrap_or(0.0);
                    let sr = f32_field(obj.get("sr")).unwrap_or(1.0);
                    let sr_eff = if sr.abs() > 1e-5 { sr } else { 1.0 };
                    let mut tm_kfs = Vec::with_capacity(samples.len());
                    for &(comp_f, local_f, is_tm_hold) in &samples {
                        let sub_sec = ((local_f - st) / sr_eff) / fr;
                        if is_tm_hold {
                            tm_kfs.push(serde_json::json!({
                                "t": comp_f,
                                "s": [sub_sec],
                                "h": 1,
                            }));
                        } else {
                            tm_kfs.push(serde_json::json!({
                                "t": comp_f,
                                "s": [sub_sec],
                                "i": {"x": [0.5], "y": [0.5]},
                                "o": {"x": [0.5], "y": [0.5]},
                            }));
                        }
                    }
                    obj.insert("tm".to_owned(), serde_json::json!({"a": 1, "k": tm_kfs}));
                    obj.insert("st".to_owned(), serde_json::json!(0.0));
                    obj.insert("sr".to_owned(), serde_json::json!(1.0));
                }
                if vis_flags.iter().any(|&v| !v) {
                    let ks = obj
                        .entry("ks".to_owned())
                        .or_insert_with(|| serde_json::json!({}));
                    if let Some(ks_obj) = ks.as_object_mut() {
                        let base_o = parse_scalar_prop(ks_obj.get("o"), 100.0);
                        let is_base_hold_at = |cf: f32| -> bool {
                            let mut active_h = false;
                            for kf in &base_o.keyframes {
                                if kf.frame <= cf + 1e-4 {
                                    active_h = matches!(kf.easing, IrSegEasing::Discrete);
                                } else {
                                    break;
                                }
                            }
                            active_h
                        };
                        let mut o_kfs: Vec<Value> = Vec::with_capacity(samples.len() * 2);
                        for idx_s in 0..samples.len() {
                            let (comp_f, _, _) = samples[idx_s];
                            let vis = vis_flags[idx_s];
                            let next_vis = vis_flags.get(idx_s + 1).copied();
                            let v = if vis { base_o.eval_at_frame(comp_f) } else { 0.0 };
                            let hold_here = is_base_hold_at(comp_f);
                            match (vis, next_vis) {
                                (true, Some(true)) => {
                                    if hold_here {
                                        o_kfs.push(serde_json::json!({
                                            "t": comp_f,
                                            "s": [v],
                                            "h": 1,
                                        }));
                                    } else {
                                        o_kfs.push(serde_json::json!({
                                            "t": comp_f,
                                            "s": [v],
                                            "i": {"x": [0.5], "y": [0.5]},
                                            "o": {"x": [0.5], "y": [0.5]},
                                        }));
                                    }
                                }
                                (true, Some(false)) => {
                                    let next_f = samples[idx_s + 1].0;
                                    let pre_f = (next_f - 1e-3).max(comp_f);
                                    if !hold_here && pre_f > comp_f + 1e-4 {
                                        o_kfs.push(serde_json::json!({
                                            "t": comp_f,
                                            "s": [v],
                                            "i": {"x": [0.5], "y": [0.5]},
                                            "o": {"x": [0.5], "y": [0.5]},
                                        }));
                                        let v_pre = base_o.eval_at_frame(pre_f);
                                        o_kfs.push(serde_json::json!({
                                            "t": pre_f,
                                            "s": [v_pre],
                                            "h": 1,
                                        }));
                                    } else {
                                        o_kfs.push(serde_json::json!({
                                            "t": comp_f,
                                            "s": [v],
                                            "h": 1,
                                        }));
                                    }
                                }
                                _ => {
                                    o_kfs.push(serde_json::json!({
                                        "t": comp_f,
                                        "s": [v],
                                        "h": 1,
                                    }));
                                }
                            }
                        }
                        ks_obj.insert("o".to_owned(), serde_json::json!({ "a": 1, "k": o_kfs }));
                    }
                }
            } else {
                obj.insert("ip".to_owned(), serde_json::json!(comp_ip));
                obj.insert("op".to_owned(), serde_json::json!(comp_op));
            }
        }
        out.push(cloned);
    }
    out
}
