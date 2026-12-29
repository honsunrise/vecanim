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
    AnimationSpec, AssetFlags, CompiledAsset, IDENTITY_TRANSFORM, IrAnimHeader, IrChannel, IrClipItem,
    IrClipPath, IrColor, IrDirection, IrGeom, IrGradient, IrGradientKind, IrGradientStop, IrGroup,
    IrKeyframe, IrLineCap, IrLineJoin, IrMask, IrNode, IrPaint, IrPathCmd, IrPayload, IrScene, IrSegEasing,
    IrShape, IrSpreadMethod, IrTrack, IrTrackTiming, IrTrackValue, IrTransformOp, MAX_CMDS, MAX_KEYFRAMES,
    MAX_NODES, MAX_STOPS, MAX_TREE_DEPTH, PlaybackMode, RestAnchor, lerp_color, mul_affine,
};

use crate::expr_engine::{JsExprEngineFactory, default_expr_engine_factory};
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

/// Compiles a Lottie (Bodymovin) JSON document into a [`CompiledAsset`] (`VA01`),
/// using [`default_expr_engine_factory`] for any `"x"` expressions.
pub fn compile_lottie(json: &str, opts: LottieOptions) -> Result<CompiledAsset, CompileError> {
    compile_lottie_with_expr_engine(json, opts, default_expr_engine_factory())
}

/// Compiles a Lottie (Bodymovin) JSON document into a [`CompiledAsset`] (`VA01`) using an
/// explicitly selected [`JsExprEngineFactory`].
///
/// Passing `None` skips `"x"` expression evaluation and falls back to authored static/keyframed
/// values with zero JavaScript engine overhead.
pub fn compile_lottie_with_expr_engine(
    json: &str,
    opts: LottieOptions,
    expr_engine: Option<&dyn JsExprEngineFactory>,
) -> Result<CompiledAsset, CompileError> {
    let raw_root: Value =
        serde_json::from_str(json).map_err(|e| CompileError::InvalidLottie(e.to_string()))?;
    let root_cow = crate::lottie_expr::preprocess_lottie_expressions(&raw_root, expr_engine)?;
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
            PlaybackMode::Loop { duration_ms: dur_ms }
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

/// Convenience helper compiling Lottie JSON directly to encoded `VA01` bytes with an explicit
/// [`JsExprEngineFactory`].
pub fn compile_lottie_to_bytes_with_expr_engine(
    json: &str,
    opts: LottieOptions,
    expr_engine: Option<&dyn JsExprEngineFactory>,
) -> Result<Vec<u8>, CompileError> {
    let asset = compile_lottie_with_expr_engine(json, opts, expr_engine)?;
    Ok(asset.encode())
}

// ============================================================================
// Internal tree representation before flattening
// ============================================================================

#[derive(Clone)]
pub(super) struct TreeNode {
    pub(super) prov_id: u32,
    pub(super) kind: TreeKind,
}

#[derive(Clone)]
pub(super) enum TreeKind {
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

pub(super) struct PendingMask {
    pub(super) alpha_mask: bool,
    pub(super) inverted: bool,
    pub(super) children: Vec<TreeNode>,
}

pub(super) fn flatten_tree(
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
            },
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

pub(super) struct LowerCtx {
    pub(super) fr: f32,
    pub(super) comp_ip: f32,
    pub(super) comp_op: f32,
    pub(super) duration: f32,
    pub(super) loops: bool,
    pub(super) precomps: HashMap<String, Vec<Value>>,
    pub(super) gradients: Vec<IrGradient>,
    pub(super) clip_paths: Vec<IrClipPath>,
    pub(super) masks: Vec<PendingMask>,
    pub(super) tracks: Vec<IrTrack>,
    pub(super) has_stroke: bool,
    pub(super) payload_too_large: bool,
    pub(super) next_prov_id: u32,
}

mod layers;
mod paints;
mod parsers;
mod props;
mod shapes;
mod time_remap;
mod trim_and_tracks;

use self::parsers::*;
