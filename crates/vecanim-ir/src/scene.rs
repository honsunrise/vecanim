//! Owned `alloc` representation, binary `VA01` encoder/decoder, and scene evaluator.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use crate::math::{IDENTITY_TRANSFORM, mul_affine};
use crate::qpath::{DEFAULT_GOP_SIZE, decode_gop_track_owned, encode_gop_track};
use crate::rig::{IrRigScene, decode_rig_scene, encode_rig_scene};
use crate::stream::{
    Reader, decode_channel, decode_color, decode_opt_anim_header, decode_paint, decode_path_cmd,
    decode_seg_easing, decode_track_timing,
};
use crate::timing::{AnimationSpec, Easing, PlaybackMode, RestAnchor};
use crate::types::{
    AssetFlags, CodecConfig, IrAnimHeader, IrChannel, IrColor, IrDirection, IrError, IrGradientKind,
    IrGradientStop, IrLineCap, IrLineJoin, IrPaint, IrPathCmd, IrSegEasing, IrSpreadMethod, IrStepPos,
    IrTrackTiming, IrTransformOp, MAX_CLIP_ITEMS, MAX_CMDS, MAX_DASHES, MAX_FRAMES, MAX_KEYFRAMES, MAX_NODES,
    MAX_STOPS, MAX_STRING_BYTES, MAX_TRACKS, MAX_TREE_DEPTH, PathCodec, VA01_MAGIC, VA01_MIN_VERSION,
    VA01_VERSION, eval_transform_parts, lerp_color, lerp_f32,
};

/// Top-level owned `VA01` compiled vector/animation asset.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledAsset {
    /// Precomputed capability flags.
    pub flags: AssetFlags,
    /// Authored viewBox `[x, y, width, height]`.
    pub view_box: [f32; 4],
    /// Optional authored width in user units.
    pub width: Option<f32>,
    /// Optional authored height in user units.
    pub height: Option<f32>,
    /// Optional precomputed animation header.
    pub anim: Option<IrAnimHeader>,
    /// Scene graph or baked SVG frames.
    pub payload: IrPayload,
}

impl CompiledAsset {
    /// Returns `true` when `bytes` begins with the `VA01` magic prefix.
    #[inline]
    pub fn is_va01(bytes: &[u8]) -> bool {
        bytes.len() >= 5 && bytes[..4] == VA01_MAGIC
    }

    /// Encodes this compiled asset into deterministic `VA01` binary bytes using [`CodecConfig::RAW`].
    pub fn encode(&self) -> Vec<u8> {
        self.encode_with_codec(CodecConfig::RAW, DEFAULT_GOP_SIZE)
    }

    /// Encodes this compiled asset into `VA01 v5` binary bytes using the header-declared `codec`
    /// and GOP interval `gop_size` (used for discrete `PathMorph` tracks when `codec.path_codec != RawF32`).
    pub fn encode_with_codec(&self, codec: CodecConfig, gop_size: u8) -> Vec<u8> {
        let mut w = Writer::new();
        w.bytes(&VA01_MAGIC);
        w.u8(VA01_VERSION);
        w.u8(codec.to_byte());
        w.u16(self.flags.0);
        w.f32_arr4(self.view_box);
        w.opt_f32(self.width);
        w.opt_f32(self.height);
        encode_opt_anim_header(&mut w, self.anim);
        match &self.payload {
            IrPayload::Vector(scene) => {
                w.u8(0);
                encode_scene(&mut w, scene, codec, gop_size);
            },
            IrPayload::BakedFrames {
                static_svg,
                anim_frames,
            } => {
                w.u8(1);
                w.str(static_svg);
                w.var_usize(anim_frames.len());
                for (t_ms, svg) in anim_frames {
                    w.var_u32(*t_ms);
                    w.str(svg);
                }
            },
            IrPayload::Rigged(rig) => {
                w.u8(2);
                encode_rig_scene(&mut w, rig, codec, gop_size);
            },
        }
        w.buf
    }

    /// Decodes a `VA01` binary payload (versions 4 and 5) with full bounds validation.
    pub fn decode(bytes: &[u8]) -> Result<Self, IrError> {
        let (asset, _version, _codec) = Self::decode_with_header(bytes)?;
        Ok(asset)
    }

    /// Decodes a `VA01` binary payload and also returns `(schema_version, codec)` from the header.
    pub fn decode_with_header(bytes: &[u8]) -> Result<(Self, u8, CodecConfig), IrError> {
        let mut r = Reader::new(bytes);
        if r.fixed::<4>()? != VA01_MAGIC {
            return Err(IrError::InvalidMagic);
        }
        let version = r.u8()?;
        if !(VA01_MIN_VERSION..=VA01_VERSION).contains(&version) {
            return Err(IrError::UnsupportedVersion(version));
        }
        let codec = if version >= 5 {
            CodecConfig::from_byte(r.u8()?)?
        } else {
            CodecConfig::RAW
        };
        let flags = AssetFlags(r.u16()?);
        let view_box = r.f32_arr4()?;
        let width = r.opt_f32()?;
        let height = r.opt_f32()?;
        let anim = decode_opt_anim_header(&mut r)?;
        let payload = match r.u8()? {
            0 => IrPayload::Vector(decode_scene(&mut r, codec)?),
            1 => {
                let static_svg = read_string(&mut r, MAX_STRING_BYTES)?;
                let count = r.var_usize(MAX_FRAMES)?;
                let mut anim_frames = Vec::with_capacity(count);
                for _ in 0..count {
                    let t_ms = r.var_u32()?;
                    let svg = read_string(&mut r, MAX_STRING_BYTES)?;
                    anim_frames.push((t_ms, svg));
                }
                IrPayload::BakedFrames {
                    static_svg,
                    anim_frames,
                }
            },
            2 => IrPayload::Rigged(Box::new(decode_rig_scene(&mut r, codec)?)),
            tag => return Err(IrError::InvalidTag("payload", tag)),
        };
        if r.pos != r.bytes.len() {
            return Err(IrError::InvalidTag("trailing", r.bytes[r.pos]));
        }
        Ok((
            Self {
                flags,
                view_box,
                width,
                height,
                anim,
                payload,
            },
            version,
            codec,
        ))
    }

    /// Whether this asset accepts adaptive colour tinting.
    #[inline]
    pub const fn supports_color(&self) -> bool {
        self.flags.contains(AssetFlags::SUPPORTS_COLOR) && !self.flags.contains(AssetFlags::NO_DERIVATIVES)
    }

    /// Whether every visible paint uses `currentColor`.
    #[inline]
    pub const fn is_pure_current_color(&self) -> bool {
        self.flags.contains(AssetFlags::PURE_CURRENT_COLOR)
    }

    /// Whether every visible paint is opaque white.
    #[inline]
    pub const fn is_white_only(&self) -> bool {
        self.flags.contains(AssetFlags::WHITE_ONLY)
    }

    /// Whether this asset requires raster compositing (mask/filter/pattern/image/text).
    #[inline]
    pub const fn needs_raster(&self) -> bool {
        self.flags.contains(AssetFlags::NEEDS_RASTER)
    }

    /// Whether this asset is animated.
    #[inline]
    pub const fn is_animated(&self) -> bool {
        self.flags.contains(AssetFlags::ANIMATED)
    }

    /// Whether this asset is covered by a no-derivatives license.
    #[inline]
    pub const fn is_no_derivatives(&self) -> bool {
        self.flags.contains(AssetFlags::NO_DERIVATIVES)
    }

    /// Whether this asset is an interactive rigged 2D puppet (`IrPayload::Rigged`).
    #[inline]
    pub const fn is_rigged(&self) -> bool {
        self.flags.contains(AssetFlags::RIGGED)
    }

    /// Returns the precomputed [`AnimationSpec`], if animated.
    #[inline]
    pub const fn animation_spec(&self) -> Option<AnimationSpec> {
        match self.anim {
            Some(h) => Some(h.spec),
            None => None,
        }
    }
}

/// Decoded payload inside a [`CompiledAsset`].
#[derive(Clone, Debug, PartialEq)]
pub enum IrPayload {
    /// Native vector scene graph + typed animation tracks.
    Vector(IrScene),
    /// AOT-baked standalone static SVG frames (for unsupported SVG filters/patterns/text or ND assets).
    BakedFrames {
        /// Representative static pose SVG template (color slots marked with [`crate::BAKED_COLOR_SLOT`]).
        static_svg: String,
        /// Optional pre-sampled `(time_ms, svg)` animation frames.
        anim_frames: Vec<(u32, String)>,
    },
    /// Interactive parameter-driven 2D rigged puppet (Vector and/or textured Mesh parts).
    Rigged(Box<IrRigScene>),
}

/// Owned gradient paint server stored in `IrScene::gradients`.
#[derive(Clone, Debug, PartialEq)]
pub struct IrGradient {
    /// Linear or radial geometry.
    pub kind: IrGradientKind,
    /// `true` for `userSpaceOnUse`, `false` for `objectBoundingBox`.
    pub user_space_on_use: bool,
    /// Spread method.
    pub spread: IrSpreadMethod,
    /// Gradient affine transform.
    pub transform: [f32; 6],
    /// Ordered colour stops.
    pub stops: Vec<IrGradientStop>,
}

/// Owned vector shape geometry.
#[derive(Clone, Debug, PartialEq)]
pub enum IrGeom {
    /// Arbitrary path commands.
    Path(Vec<IrPathCmd>),
    /// Axis-aligned rectangle.
    Rect {
        /// Left coordinate.
        x: f32,
        /// Top coordinate.
        y: f32,
        /// Width.
        w: f32,
        /// Height.
        h: f32,
        /// Horizontal corner radius.
        rx: f32,
        /// Vertical corner radius.
        ry: f32,
    },
    /// Circle.
    Circle {
        /// Centre X.
        cx: f32,
        /// Centre Y.
        cy: f32,
        /// Radius.
        r: f32,
    },
    /// Ellipse.
    Ellipse {
        /// Centre X.
        cx: f32,
        /// Centre Y.
        cy: f32,
        /// X radius.
        rx: f32,
        /// Y radius.
        ry: f32,
    },
    /// Line segment.
    Line {
        /// Start X.
        x1: f32,
        /// Start Y.
        y1: f32,
        /// End X.
        x2: f32,
        /// End Y.
        y2: f32,
    },
}

/// One clip shape inside an [`IrClipPath`].
#[derive(Clone, Debug, PartialEq)]
pub struct IrClipItem {
    /// Clip shape geometry.
    pub geom: IrGeom,
    /// `true` for `evenodd` clip rule.
    pub even_odd: bool,
    /// Local transform.
    pub transform: [f32; 6],
}

/// Owned clip path definition.
#[derive(Clone, Debug, PartialEq)]
pub struct IrClipPath {
    /// `true` for `userSpaceOnUse`, `false` for `objectBoundingBox`.
    pub user_space_on_use: bool,
    /// Clip path transform.
    pub transform: [f32; 6],
    /// Union of clip shapes.
    pub items: Vec<IrClipItem>,
}

/// Owned mask / track matte definition.
#[derive(Clone, Debug, PartialEq)]
pub struct IrMask {
    /// `true` for alpha mask, `false` for luminance mask.
    pub alpha_mask: bool,
    /// `true` when mask coverage is inverted (`1.0 - mask`, e.g. Lottie AlphaInverted/LumaInverted matte).
    pub inverted: bool,
    /// `true` for `userSpaceOnUse`, `false` for `objectBoundingBox`.
    pub mask_units_user_space: bool,
    /// `true` for `userSpaceOnUse`, `false` for `objectBoundingBox`.
    pub content_units_user_space: bool,
    /// Optional mask region `[x, y, w, h]`.
    pub bounds: Option<[f32; 4]>,
    /// Child node range in `IrScene::nodes`.
    pub children: Range<u32>,
}

/// Container group node.
#[derive(Clone, Debug, PartialEq)]
pub struct IrGroup {
    /// Local 2D affine matrix.
    pub transform: [f32; 6],
    /// Group opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Visibility flag.
    pub visible: bool,
    /// Optional clip path index.
    pub clip_id: Option<u16>,
    /// Optional mask index.
    pub mask_id: Option<u16>,
    /// Contiguous range of child node indices in `IrScene::nodes`.
    pub children: Range<u32>,
}

/// Drawable vector shape node.
#[derive(Clone, Debug, PartialEq)]
pub struct IrShape {
    /// Shape geometry.
    pub geom: IrGeom,
    /// Fill paint.
    pub fill: IrPaint,
    /// Fill opacity in `0.0..=1.0`.
    pub fill_opacity: f32,
    /// `true` for `evenodd` fill rule.
    pub fill_rule_evenodd: bool,
    /// Stroke paint.
    pub stroke: IrPaint,
    /// Stroke opacity in `0.0..=1.0`.
    pub stroke_opacity: f32,
    /// Stroke width in user units.
    pub stroke_width: f32,
    /// Stroke line cap.
    pub stroke_linecap: IrLineCap,
    /// Stroke line join.
    pub stroke_linejoin: IrLineJoin,
    /// Stroke miter limit.
    pub stroke_miterlimit: f32,
    /// Dash pattern lengths.
    pub stroke_dasharray: Vec<f32>,
    /// Dash offset.
    pub stroke_dashoffset: f32,
    /// `true` when stroke paints before fill.
    pub paint_order_stroke_first: bool,
    /// Local 2D affine matrix.
    pub transform: [f32; 6],
    /// Node opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Visibility flag.
    pub visible: bool,
    /// Optional clip path index.
    pub clip_id: Option<u16>,
    /// Optional mask index.
    pub mask_id: Option<u16>,
}

/// Flat arena node inside `IrScene::nodes`.
#[derive(Clone, Debug, PartialEq)]
pub enum IrNode {
    /// Container group.
    Group(IrGroup),
    /// Leaf shape.
    Shape(IrShape),
}

/// Typed keyframe payload stored in an [`IrKeyframe`].
#[derive(Clone, Debug, PartialEq)]
pub enum IrTrackValue {
    /// Single `f32`.
    Scalar(f32),
    /// 2D vector `[x, y]`.
    Vec2([f32; 2]),
    /// 3D vector `[a, b, c]`.
    Vec3([f32; 3]),
    /// 4D vector `[a, b, c, d]`.
    Vec4([f32; 4]),
    /// 2D affine matrix `[a, b, c, d, e, f]`.
    Mat6([f32; 6]),
    /// Colour (`CurrentColor` or fixed RGBA).
    Color(IrColor),
    /// Dash array lengths.
    FloatList(Vec<f32>),
    /// Aligned path commands for morphing.
    PathCmds(Vec<IrPathCmd>),
}

/// Single keyframe in an [`IrTrack`].
#[derive(Clone, Debug, PartialEq)]
pub struct IrKeyframe {
    /// Local cycle timestamp in integer milliseconds (`0..=timing.dur_ms`).
    pub time_ms: u32,
    /// Easing for the segment starting at this keyframe.
    pub easing: IrSegEasing,
    /// Target value.
    pub value: IrTrackValue,
}

/// One compiled animation track targeting a node in `IrScene::nodes` (or `u32::MAX` for root).
#[derive(Clone, Debug, PartialEq)]
pub struct IrTrack {
    /// Index into `IrScene::nodes`, or `u32::MAX` for root `viewBox`.
    pub target_node: u32,
    /// Target property channel.
    pub channel: IrChannel,
    /// Timing parameters.
    pub timing: IrTrackTiming,
    /// Ordered keyframes.
    pub keyframes: Vec<IrKeyframe>,
}

/// Static pose override applied on top of `IrScene` when constructing the representative still pose.
#[derive(Clone, Debug, PartialEq)]
pub struct IrStaticOverride {
    /// Target node index in `IrScene::nodes` (or `u32::MAX` for root).
    pub target_node: u32,
    /// Target channel.
    pub channel: IrChannel,
    /// Frozen representative static value.
    pub value: IrTrackValue,
}

/// Native owned vector scene graph + animation tracks stored inside [`IrPayload::Vector`].
#[derive(Clone, Debug, PartialEq)]
pub struct IrScene {
    /// Gradients referenced by `IrPaint::Gradient`.
    pub gradients: Vec<IrGradient>,
    /// Clip paths referenced by `clip_id`.
    pub clip_paths: Vec<IrClipPath>,
    /// Masks referenced by `mask_id`.
    pub masks: Vec<IrMask>,
    /// Flat node arena.
    pub nodes: Vec<IrNode>,
    /// Top-level root child node indices.
    pub root_children: Range<u32>,
    /// Representative static pose sample time in integer milliseconds (`None` for base pose).
    pub static_pose_time_ms: Option<u32>,
    /// Optional explicit static pose overrides.
    pub static_overrides: Vec<IrStaticOverride>,
    /// Compiled animation tracks evaluated in order.
    pub tracks: Vec<IrTrack>,
}

/// Evaluated snapshot of an [`IrScene`] at a single timestamp.
#[derive(Clone, Debug)]
pub struct EvaluatedScene<'a> {
    /// Source scene (gradients, clip_paths, masks, topology).
    pub scene: &'a IrScene,
    /// Evaluated viewBox `[x, y, w, h]`.
    pub view_box: [f32; 4],
    /// Evaluated nodes (borrowed directly from `scene.nodes` when static, or owned/scratch when animated).
    pub nodes: Cow<'a, [IrNode]>,
}

impl IrScene {
    /// Returns `true` when every vector, command, stop, clip item, dasharray, track, and
    /// keyframe count in this scene satisfies the `VA01` binary decoder safety caps.
    pub fn validate_limits(&self) -> bool {
        if self.gradients.len() > MAX_NODES
            || self.clip_paths.len() > MAX_NODES
            || self.masks.len() > MAX_NODES
            || self.nodes.len() > MAX_NODES
            || self.static_overrides.len() > MAX_TRACKS
            || self.tracks.len() > MAX_TRACKS
        {
            return false;
        }
        if self.gradients.iter().any(|g| g.stops.len() > MAX_STOPS) {
            return false;
        }
        for cp in &self.clip_paths {
            if cp.items.len() > MAX_CLIP_ITEMS {
                return false;
            }
            for item in &cp.items {
                if let IrGeom::Path(cmds) = &item.geom
                    && cmds.len() > MAX_CMDS
                {
                    return false;
                }
            }
        }
        for node in &self.nodes {
            if let IrNode::Shape(s) = node {
                if s.stroke_dasharray.len() > MAX_DASHES {
                    return false;
                }
                if let IrGeom::Path(cmds) = &s.geom
                    && cmds.len() > MAX_CMDS
                {
                    return false;
                }
            }
        }
        let val_ok = |v: &IrTrackValue| match v {
            IrTrackValue::FloatList(list) => list.len() <= MAX_DASHES,
            IrTrackValue::PathCmds(cmds) => cmds.len() <= MAX_CMDS,
            _ => true,
        };
        if self.static_overrides.iter().any(|ov| !val_ok(&ov.value)) {
            return false;
        }
        for tr in &self.tracks {
            if tr.keyframes.len() > MAX_KEYFRAMES || tr.keyframes.iter().any(|kf| !val_ok(&kf.value)) {
                return false;
            }
        }
        true
    }

    /// Evaluates the scene graph at integer millisecond timestamp `time_ms`.
    pub fn eval_at(&self, base_view_box: [f32; 4], time_ms: u32) -> EvaluatedScene<'_> {
        if self.tracks.is_empty() {
            return EvaluatedScene {
                scene: self,
                view_box: base_view_box,
                nodes: Cow::Borrowed(&self.nodes),
            };
        }
        let mut nodes = self.nodes.clone();
        let view_box = self.apply_tracks_into(base_view_box, time_ms, &mut nodes);
        EvaluatedScene {
            scene: self,
            view_box,
            nodes: Cow::Owned(nodes),
        }
    }

    /// Evaluates the scene graph at `time_ms` reusing caller-provided `scratch` storage.
    pub fn eval_at_into<'a>(
        &'a self,
        base_view_box: [f32; 4],
        time_ms: u32,
        scratch: &'a mut Vec<IrNode>,
    ) -> EvaluatedScene<'a> {
        if self.tracks.is_empty() {
            return EvaluatedScene {
                scene: self,
                view_box: base_view_box,
                nodes: Cow::Borrowed(&self.nodes),
            };
        }
        reset_nodes_from(scratch, &self.nodes);
        let view_box = self.apply_tracks_into(base_view_box, time_ms, scratch);
        EvaluatedScene {
            scene: self,
            view_box,
            nodes: Cow::Borrowed(scratch.as_slice()),
        }
    }

    /// Evaluates the scene graph at `time_ms` reusing `scratch` that was ALREADY initialized
    /// from this exact `IrScene` (only resetting nodes targeted by `self.tracks`).
    ///
    /// Falls back to full initialization when `scratch.len() != self.nodes.len()`.
    pub fn eval_at_into_reuse<'a>(
        &'a self,
        base_view_box: [f32; 4],
        time_ms: u32,
        scratch: &'a mut Vec<IrNode>,
    ) -> EvaluatedScene<'a> {
        if self.tracks.is_empty() {
            return EvaluatedScene {
                scene: self,
                view_box: base_view_box,
                nodes: Cow::Borrowed(&self.nodes),
            };
        }
        if scratch.len() != self.nodes.len() {
            reset_nodes_from(scratch, &self.nodes);
        } else {
            for ov in &self.static_overrides {
                let idx = ov.target_node as usize;
                if idx < self.nodes.len() {
                    reset_single_node(&mut scratch[idx], &self.nodes[idx]);
                }
            }
            for track in &self.tracks {
                let idx = track.target_node as usize;
                if idx < self.nodes.len() {
                    reset_single_node(&mut scratch[idx], &self.nodes[idx]);
                }
            }
        }
        let view_box = self.apply_tracks_into(base_view_box, time_ms, scratch);
        EvaluatedScene {
            scene: self,
            view_box,
            nodes: Cow::Borrowed(scratch.as_slice()),
        }
    }

    fn apply_tracks_into(&self, base_view_box: [f32; 4], time_ms: u32, nodes: &mut [IrNode]) -> [f32; 4] {
        let mut view_box = base_view_box;
        for track in &self.tracks {
            let Some((local_ms, is_before_start)) = crate::types::eval_track_time_ext(track.timing, time_ms)
            else {
                continue;
            };
            apply_sampled_track_in_place(
                nodes,
                &mut view_box,
                track.target_node,
                track.channel,
                &track.keyframes,
                local_ms,
                is_before_start,
            );
        }
        view_box
    }

    /// Evaluates the representative static pose of this scene.
    pub fn eval_static(&self, base_view_box: [f32; 4]) -> EvaluatedScene<'_> {
        if self.static_overrides.is_empty() {
            if self.tracks.is_empty() {
                return EvaluatedScene {
                    scene: self,
                    view_box: base_view_box,
                    nodes: Cow::Borrowed(&self.nodes),
                };
            }
            let Some(t_ms) = self.static_pose_time_ms else {
                return EvaluatedScene {
                    scene: self,
                    view_box: base_view_box,
                    nodes: Cow::Borrowed(&self.nodes),
                };
            };
            return self.eval_at(base_view_box, t_ms);
        }
        let mut nodes = self.nodes.clone();
        let mut view_box = base_view_box;
        for ov in &self.static_overrides {
            apply_channel_value(&mut nodes, &mut view_box, ov.target_node, ov.channel, ov.value.clone());
        }
        EvaluatedScene {
            scene: self,
            view_box,
            nodes: Cow::Owned(nodes),
        }
    }

    /// Evaluates the representative static pose reusing caller-provided `scratch` storage.
    pub fn eval_static_into<'a>(
        &'a self,
        base_view_box: [f32; 4],
        scratch: &'a mut Vec<IrNode>,
    ) -> EvaluatedScene<'a> {
        if self.static_overrides.is_empty() {
            if self.tracks.is_empty() {
                return EvaluatedScene {
                    scene: self,
                    view_box: base_view_box,
                    nodes: Cow::Borrowed(&self.nodes),
                };
            }
            let Some(t_ms) = self.static_pose_time_ms else {
                return EvaluatedScene {
                    scene: self,
                    view_box: base_view_box,
                    nodes: Cow::Borrowed(&self.nodes),
                };
            };
            return self.eval_at_into(base_view_box, t_ms, scratch);
        }
        reset_nodes_from(scratch, &self.nodes);
        let mut view_box = base_view_box;
        for ov in &self.static_overrides {
            apply_channel_value(scratch, &mut view_box, ov.target_node, ov.channel, ov.value.clone());
        }
        EvaluatedScene {
            scene: self,
            view_box,
            nodes: Cow::Borrowed(scratch.as_slice()),
        }
    }

    /// Inspects streaming capabilities (`nested clips` and `isolated group opacity`) across
    /// reachable nodes, static overrides, and animation tracks.
    pub fn stream_caps(&self) -> crate::stream::StreamSceneCaps {
        let mut caps = crate::stream::StreamSceneCaps::default();
        let has_dyn = self.static_overrides.iter().any(|o| {
            matches!(
                o.channel,
                IrChannel::Opacity | IrChannel::Visibility | IrChannel::FillColor | IrChannel::StrokeColor
            )
        }) || self.tracks.iter().any(|t| {
            matches!(
                t.channel,
                IrChannel::Opacity | IrChannel::Visibility | IrChannel::FillColor | IrChannel::StrokeColor
            )
        });
        let mut ancestors = [0usize; (MAX_TREE_DEPTH as usize) * 2 + 3];
        let mut budget = self.nodes.len().saturating_mul(8).max(256);
        self.inspect_range_stream_caps(
            self.root_children.clone(),
            false,
            0,
            has_dyn,
            &mut ancestors,
            &mut budget,
            &mut caps,
        );
        caps
    }

    #[allow(clippy::too_many_arguments)]
    fn inspect_range_stream_caps(
        &self,
        range: Range<u32>,
        clip_active: bool,
        depth: u8,
        has_dyn: bool,
        ancestors: &mut [usize; (MAX_TREE_DEPTH as usize) * 2 + 3],
        budget: &mut usize,
        caps: &mut crate::stream::StreamSceneCaps,
    ) {
        if depth > MAX_TREE_DEPTH.saturating_mul(2) || *budget == 0 {
            return;
        }
        let start = range.start as usize;
        let end = (range.end as usize).min(self.nodes.len());
        for idx in start.min(end)..end {
            if *budget == 0 || (caps.has_nested_clips && caps.has_isolated_group_opacity) {
                return;
            }
            *budget -= 1;
            let summary = if has_dyn {
                self.owned_node_track_summary(idx as u32)
            } else {
                crate::stream::NodeTrackSummary::default()
            };
            match &self.nodes[idx] {
                IrNode::Group(g) => {
                    let d = depth as usize;
                    if ancestors[..d].contains(&idx) {
                        continue;
                    }
                    let can_be_vis = (g.visible || summary.can_be_visible)
                        && (g.opacity > 0.0 || summary.can_have_positive_opacity);
                    if !can_be_vis {
                        continue;
                    }
                    if g.clip_id.is_some() && clip_active {
                        caps.has_nested_clips = true;
                    }
                    let can_be_translucent =
                        (g.opacity > 0.0 && g.opacity < 1.0 - 1e-4) || summary.can_be_translucent;
                    if can_be_translucent
                        && !caps.has_isolated_group_opacity
                        && !self.owned_group_allows_opacity_fold(g.children.clone(), has_dyn)
                    {
                        caps.has_isolated_group_opacity = true;
                    }
                    if d + 1 < ancestors.len() {
                        ancestors[d] = idx;
                        self.inspect_range_stream_caps(
                            g.children.clone(),
                            clip_active || g.clip_id.is_some(),
                            depth + 1,
                            has_dyn,
                            ancestors,
                            budget,
                            caps,
                        );
                    }
                },
                IrNode::Shape(s) => {
                    let can_be_vis = (s.visible || summary.can_be_visible)
                        && (s.opacity > 0.0 || summary.can_have_positive_opacity);
                    if can_be_vis && clip_active && s.clip_id.is_some() {
                        caps.has_nested_clips = true;
                    }
                },
            }
        }
    }

    fn owned_group_allows_opacity_fold(&self, range: Range<u32>, has_dyn: bool) -> bool {
        let mut leaves = 0usize;
        let mut ancestors = [0usize; (MAX_TREE_DEPTH as usize) + 2];
        let mut budget = self.nodes.len().saturating_mul(4).max(128);
        self.count_owned_foldable_leaves(range, 0, has_dyn, &mut ancestors, &mut budget, &mut leaves)
            && leaves <= 1
    }

    fn count_owned_foldable_leaves(
        &self,
        range: Range<u32>,
        depth: u8,
        has_dyn: bool,
        ancestors: &mut [usize; (MAX_TREE_DEPTH as usize) + 2],
        budget: &mut usize,
        leaves: &mut usize,
    ) -> bool {
        if depth > MAX_TREE_DEPTH || *budget == 0 {
            return false;
        }
        let start = range.start as usize;
        let end = (range.end as usize).min(self.nodes.len());
        for idx in start.min(end)..end {
            if *budget == 0 {
                return false;
            }
            *budget -= 1;
            let summary = if has_dyn {
                self.owned_node_track_summary(idx as u32)
            } else {
                crate::stream::NodeTrackSummary::default()
            };
            match &self.nodes[idx] {
                IrNode::Group(cg) => {
                    let d = depth as usize;
                    if ancestors[..d].contains(&idx) {
                        continue;
                    }
                    let can_be_vis = (cg.visible || summary.can_be_visible)
                        && (cg.opacity > 0.0 || summary.can_have_positive_opacity);
                    if !can_be_vis {
                        continue;
                    }
                    if cg.mask_id.is_some() || cg.clip_id.is_some() || d + 1 >= ancestors.len() {
                        return false;
                    }
                    ancestors[d] = idx;
                    if !self.count_owned_foldable_leaves(
                        cg.children.clone(),
                        depth + 1,
                        has_dyn,
                        ancestors,
                        budget,
                        leaves,
                    ) {
                        return false;
                    }
                },
                IrNode::Shape(cs) => {
                    let can_be_vis = (cs.visible || summary.can_be_visible)
                        && (cs.opacity > 0.0 || summary.can_have_positive_opacity);
                    if !can_be_vis {
                        continue;
                    }
                    if cs.mask_id.is_some() || cs.clip_id.is_some() {
                        return false;
                    }
                    let can_fill = !matches!(cs.fill, IrPaint::None) || summary.has_fill_paint;
                    let can_stroke = !matches!(cs.stroke, IrPaint::None) || summary.has_stroke_paint;
                    if can_fill && can_stroke {
                        return false;
                    }
                    if can_fill || can_stroke {
                        *leaves += 1;
                        if *leaves > 1 {
                            return false;
                        }
                    }
                },
            }
        }
        true
    }

    fn owned_node_track_summary(&self, target: u32) -> crate::stream::NodeTrackSummary {
        let mut out = crate::stream::NodeTrackSummary::default();
        for ov in &self.static_overrides {
            if ov.target_node != target {
                continue;
            }
            match ov.channel {
                IrChannel::Opacity => {
                    if let IrTrackValue::Scalar(v) = ov.value {
                        let c = v.clamp(0.0, 1.0);
                        if c > 0.0 {
                            out.can_have_positive_opacity = true;
                        }
                        if c > 0.0 && c < 1.0 - 1e-4 {
                            out.can_be_translucent = true;
                        }
                    }
                },
                IrChannel::Visibility => {
                    if let IrTrackValue::Scalar(v) = ov.value
                        && v >= 0.5
                    {
                        out.can_be_visible = true;
                    }
                },
                IrChannel::FillColor => out.has_fill_paint = true,
                IrChannel::StrokeColor => out.has_stroke_paint = true,
                _ => {},
            }
        }
        for tr in &self.tracks {
            if tr.target_node != target {
                continue;
            }
            let mut prev_op: Option<(f32, IrSegEasing)> = None;
            for kf in &tr.keyframes {
                match tr.channel {
                    IrChannel::Opacity => {
                        if let IrTrackValue::Scalar(v) = kf.value {
                            let c = v.clamp(0.0, 1.0);
                            if c > 0.0 {
                                out.can_have_positive_opacity = true;
                            }
                            if c > 0.0 && c < 1.0 - 1e-4 {
                                out.can_be_translucent = true;
                            }
                            if let Some((pc, pe)) = prev_op
                                && !matches!(
                                    pe,
                                    IrSegEasing::Discrete
                                        | IrSegEasing::Steps(1, IrStepPos::JumpStart | IrStepPos::JumpEnd)
                                )
                                && (pc - c).abs() > 1e-4
                                && pc.max(c) > 0.0
                            {
                                out.can_be_translucent = true;
                            }
                            prev_op = Some((c, kf.easing));
                        }
                    },
                    IrChannel::Visibility => {
                        if let IrTrackValue::Scalar(v) = kf.value
                            && v >= 0.5
                        {
                            out.can_be_visible = true;
                        }
                    },
                    IrChannel::FillColor => out.has_fill_paint = true,
                    IrChannel::StrokeColor => out.has_stroke_paint = true,
                    _ => {},
                }
            }
        }
        out
    }
}

#[inline]
fn reset_single_node(dst: &mut IrNode, src: &IrNode) {
    match (dst, src) {
        (IrNode::Group(d), IrNode::Group(s)) => {
            d.transform = s.transform;
            d.opacity = s.opacity;
            d.visible = s.visible;
            d.clip_id = s.clip_id;
            d.mask_id = s.mask_id;
            d.children = s.children.clone();
        },
        (IrNode::Shape(d), IrNode::Shape(s)) => {
            match (&mut d.geom, &s.geom) {
                (IrGeom::Path(dc), IrGeom::Path(sc)) => dc.clone_from(sc),
                _ => d.geom = s.geom.clone(),
            }
            d.fill = s.fill;
            d.fill_opacity = s.fill_opacity;
            d.fill_rule_evenodd = s.fill_rule_evenodd;
            d.stroke = s.stroke;
            d.stroke_opacity = s.stroke_opacity;
            d.stroke_width = s.stroke_width;
            d.stroke_linecap = s.stroke_linecap;
            d.stroke_linejoin = s.stroke_linejoin;
            d.stroke_miterlimit = s.stroke_miterlimit;
            d.stroke_dasharray.clone_from(&s.stroke_dasharray);
            d.stroke_dashoffset = s.stroke_dashoffset;
            d.paint_order_stroke_first = s.paint_order_stroke_first;
            d.transform = s.transform;
            d.opacity = s.opacity;
            d.visible = s.visible;
            d.clip_id = s.clip_id;
            d.mask_id = s.mask_id;
        },
        (d, s) => *d = s.clone(),
    }
}

fn reset_nodes_from(dst: &mut Vec<IrNode>, src: &[IrNode]) {
    let shared = dst.len().min(src.len());
    for i in 0..shared {
        reset_single_node(&mut dst[i], &src[i]);
    }
    if dst.len() > src.len() {
        dst.truncate(src.len());
    } else if dst.len() < src.len() {
        dst.extend_from_slice(&src[shared..]);
    }
}

fn lerp_track_value(channel: IrChannel, a: &IrTrackValue, b: &IrTrackValue, t: f32) -> IrTrackValue {
    if t == 0.0 {
        return a.clone();
    }
    if t == 1.0 {
        return b.clone();
    }
    match (a, b) {
        (IrTrackValue::Scalar(x), IrTrackValue::Vec3(y))
            if matches!(
                channel,
                IrChannel::Transform {
                    op: IrTransformOp::Rotate,
                    ..
                }
            ) =>
        {
            let IrChannel::Transform { origin, .. } = channel else {
                unreachable!()
            };
            IrTrackValue::Vec3([
                lerp_f32(*x, y[0], t),
                lerp_f32(origin[0], y[1], t),
                lerp_f32(origin[1], y[2], t),
            ])
        },
        (IrTrackValue::Vec3(x), IrTrackValue::Scalar(y))
            if matches!(
                channel,
                IrChannel::Transform {
                    op: IrTransformOp::Rotate,
                    ..
                }
            ) =>
        {
            let IrChannel::Transform { origin, .. } = channel else {
                unreachable!()
            };
            IrTrackValue::Vec3([
                lerp_f32(x[0], *y, t),
                lerp_f32(x[1], origin[0], t),
                lerp_f32(x[2], origin[1], t),
            ])
        },
        (IrTrackValue::Scalar(x), IrTrackValue::Scalar(y)) => IrTrackValue::Scalar(lerp_f32(*x, *y, t)),
        (IrTrackValue::Vec2(x), IrTrackValue::Vec2(y)) => {
            IrTrackValue::Vec2([lerp_f32(x[0], y[0], t), lerp_f32(x[1], y[1], t)])
        },
        (IrTrackValue::Vec3(x), IrTrackValue::Vec3(y)) => IrTrackValue::Vec3([
            lerp_f32(x[0], y[0], t),
            lerp_f32(x[1], y[1], t),
            lerp_f32(x[2], y[2], t),
        ]),
        (IrTrackValue::Vec4(x), IrTrackValue::Vec4(y)) => IrTrackValue::Vec4([
            lerp_f32(x[0], y[0], t),
            lerp_f32(x[1], y[1], t),
            lerp_f32(x[2], y[2], t),
            lerp_f32(x[3], y[3], t),
        ]),
        (IrTrackValue::Mat6(x), IrTrackValue::Mat6(y)) => IrTrackValue::Mat6([
            lerp_f32(x[0], y[0], t),
            lerp_f32(x[1], y[1], t),
            lerp_f32(x[2], y[2], t),
            lerp_f32(x[3], y[3], t),
            lerp_f32(x[4], y[4], t),
            lerp_f32(x[5], y[5], t),
        ]),
        (IrTrackValue::Color(x), IrTrackValue::Color(y)) => IrTrackValue::Color(lerp_color(*x, *y, t)),
        (IrTrackValue::FloatList(x), IrTrackValue::FloatList(y)) => {
            if let Some(len) = crate::stream::dash_list_lcm(x.len(), y.len()) {
                IrTrackValue::FloatList(
                    (0..len)
                        .map(|i| lerp_f32(x[i % x.len()], y[i % y.len()], t))
                        .collect(),
                )
            } else if t >= 0.5 {
                IrTrackValue::FloatList(y.clone())
            } else {
                IrTrackValue::FloatList(x.clone())
            }
        },
        (IrTrackValue::PathCmds(x), IrTrackValue::PathCmds(y)) if x.len() == y.len() => {
            let mut out = Vec::with_capacity(x.len());
            for (ca, cb) in x.iter().zip(y.iter()) {
                let cmd = match (*ca, *cb) {
                    (IrPathCmd::MoveTo(x1, y1), IrPathCmd::MoveTo(x2, y2)) => {
                        IrPathCmd::MoveTo(lerp_f32(x1, x2, t), lerp_f32(y1, y2, t))
                    },
                    (IrPathCmd::LineTo(x1, y1), IrPathCmd::LineTo(x2, y2)) => {
                        IrPathCmd::LineTo(lerp_f32(x1, x2, t), lerp_f32(y1, y2, t))
                    },
                    (IrPathCmd::QuadTo(ax1, ay1, ax, ay), IrPathCmd::QuadTo(bx1, by1, bx, by)) => {
                        IrPathCmd::QuadTo(
                            lerp_f32(ax1, bx1, t),
                            lerp_f32(ay1, by1, t),
                            lerp_f32(ax, bx, t),
                            lerp_f32(ay, by, t),
                        )
                    },
                    (
                        IrPathCmd::CubicTo(ax1, ay1, ax2, ay2, ax, ay),
                        IrPathCmd::CubicTo(bx1, by1, bx2, by2, bx, by),
                    ) => IrPathCmd::CubicTo(
                        lerp_f32(ax1, bx1, t),
                        lerp_f32(ay1, by1, t),
                        lerp_f32(ax2, bx2, t),
                        lerp_f32(ay2, by2, t),
                        lerp_f32(ax, bx, t),
                        lerp_f32(ay, by, t),
                    ),
                    (IrPathCmd::Close, IrPathCmd::Close) => IrPathCmd::Close,
                    _ => return if t >= 1.0 { b.clone() } else { a.clone() },
                };
                out.push(cmd);
            }
            IrTrackValue::PathCmds(out)
        },
        _ => {
            if t >= 1.0 {
                b.clone()
            } else {
                a.clone()
            }
        },
    }
}

fn apply_sampled_track_in_place(
    nodes: &mut [IrNode],
    view_box: &mut [f32; 4],
    target_node: u32,
    channel: IrChannel,
    keyframes: &[IrKeyframe],
    local_ms: u32,
    is_before_start: bool,
) {
    let Some(first) = keyframes.first() else {
        return;
    };
    let (a_val, b_val, t) =
        if keyframes.len() == 1 || local_ms < first.time_ms || (is_before_start && local_ms == first.time_ms)
        {
            (&first.value, &first.value, 0.0f32)
        } else {
            let Some(last) = keyframes.last() else {
                return;
            };
            if local_ms >= last.time_ms {
                (&last.value, &last.value, 0.0f32)
            } else {
                let right = keyframes.partition_point(|kf| kf.time_ms <= local_ms);
                let a = &keyframes[right - 1];
                let b = &keyframes[right];
                if matches!(a.easing, IrSegEasing::Discrete) {
                    (&a.value, &a.value, 0.0f32)
                } else {
                    let span = b.time_ms.saturating_sub(a.time_ms);
                    let dt = local_ms.saturating_sub(a.time_ms);
                    let eased = a.easing.evaluate_ms_with_before(dt, span, is_before_start);
                    (&a.value, &b.value, eased)
                }
            }
        };

    // Zero-allocation in-place fast paths for `PathMorph` and `StrokeDasharray`
    // (reuses the target shape's existing `Vec` capacity across frames).
    if matches!(channel, IrChannel::PathMorph) {
        if let Some(IrNode::Shape(s)) = nodes.get_mut(target_node as usize) {
            match (a_val, b_val) {
                (IrTrackValue::PathCmds(xa), IrTrackValue::PathCmds(xb)) => {
                    let dst = match &mut s.geom {
                        IrGeom::Path(v) => v,
                        geom => {
                            *geom = IrGeom::Path(Vec::with_capacity(xa.len()));
                            let IrGeom::Path(v) = geom else {
                                unreachable!()
                            };
                            v
                        },
                    };
                    if t == 0.0 {
                        dst.clone_from(xa);
                    } else if t == 1.0 {
                        dst.clone_from(xb);
                    } else if xa.len() == xb.len() {
                        dst.clear();
                        dst.reserve(xa.len());
                        let mut matched = true;
                        for (ca, cb) in xa.iter().zip(xb.iter()) {
                            let cmd = match (*ca, *cb) {
                                (IrPathCmd::MoveTo(x1, y1), IrPathCmd::MoveTo(x2, y2)) => {
                                    IrPathCmd::MoveTo(lerp_f32(x1, x2, t), lerp_f32(y1, y2, t))
                                },
                                (IrPathCmd::LineTo(x1, y1), IrPathCmd::LineTo(x2, y2)) => {
                                    IrPathCmd::LineTo(lerp_f32(x1, x2, t), lerp_f32(y1, y2, t))
                                },
                                (
                                    IrPathCmd::QuadTo(ax1, ay1, ax, ay),
                                    IrPathCmd::QuadTo(bx1, by1, bx, by),
                                ) => IrPathCmd::QuadTo(
                                    lerp_f32(ax1, bx1, t),
                                    lerp_f32(ay1, by1, t),
                                    lerp_f32(ax, bx, t),
                                    lerp_f32(ay, by, t),
                                ),
                                (
                                    IrPathCmd::CubicTo(ax1, ay1, ax2, ay2, ax, ay),
                                    IrPathCmd::CubicTo(bx1, by1, bx2, by2, bx, by),
                                ) => IrPathCmd::CubicTo(
                                    lerp_f32(ax1, bx1, t),
                                    lerp_f32(ay1, by1, t),
                                    lerp_f32(ax2, bx2, t),
                                    lerp_f32(ay2, by2, t),
                                    lerp_f32(ax, bx, t),
                                    lerp_f32(ay, by, t),
                                ),
                                (IrPathCmd::Close, IrPathCmd::Close) => IrPathCmd::Close,
                                _ => {
                                    matched = false;
                                    break;
                                },
                            };
                            dst.push(cmd);
                        }
                        if !matched {
                            if t >= 1.0 {
                                dst.clone_from(xb);
                            } else {
                                dst.clone_from(xa);
                            }
                        }
                    } else if t >= 1.0 {
                        dst.clone_from(xb);
                    } else {
                        dst.clone_from(xa);
                    }
                },
                _ => {
                    let chosen = if t >= 1.0 { b_val } else { a_val };
                    if let IrTrackValue::PathCmds(cmds) = chosen {
                        match &mut s.geom {
                            IrGeom::Path(dst) => dst.clone_from(cmds),
                            geom => *geom = IrGeom::Path(cmds.clone()),
                        }
                    }
                },
            }
        }
        return;
    }

    if matches!(channel, IrChannel::StrokeDasharray) {
        if let Some(IrNode::Shape(s)) = nodes.get_mut(target_node as usize)
            && let (IrTrackValue::FloatList(xa), IrTrackValue::FloatList(xb)) = (a_val, b_val)
        {
            if t == 0.0 {
                s.stroke_dasharray.clone_from(xa);
            } else if t == 1.0 {
                s.stroke_dasharray.clone_from(xb);
            } else if let Some(len) = crate::stream::dash_list_lcm(xa.len(), xb.len()) {
                s.stroke_dasharray.clear();
                s.stroke_dasharray.reserve(len);
                for i in 0..len {
                    s.stroke_dasharray
                        .push(lerp_f32(xa[i % xa.len()], xb[i % xb.len()], t));
                }
            } else if t >= 0.5 {
                s.stroke_dasharray.clone_from(xb);
            } else {
                s.stroke_dasharray.clone_from(xa);
            }
        }
        return;
    }

    let val = lerp_track_value(channel, a_val, b_val, t);
    apply_channel_value(nodes, view_box, target_node, channel, val);
}

fn eval_transform_op(op: IrTransformOp, val: &IrTrackValue, origin: [f32; 2]) -> [f32; 6] {
    let (data, len) = match *val {
        IrTrackValue::Scalar(x) => ([x, 0.0, 0.0, 0.0, 0.0, 0.0], 1),
        IrTrackValue::Vec2([x, y]) => ([x, y, 0.0, 0.0, 0.0, 0.0], 2),
        IrTrackValue::Vec3([x, y, z]) => ([x, y, z, 0.0, 0.0, 0.0], 3),
        IrTrackValue::Mat6(m) => (m, 6),
        _ => (IDENTITY_TRANSFORM, 0),
    };
    eval_transform_parts(op, origin, data, len)
}

fn apply_channel_value(
    nodes: &mut [IrNode],
    view_box: &mut [f32; 4],
    target_node: u32,
    channel: IrChannel,
    val: IrTrackValue,
) {
    if matches!(channel, IrChannel::ViewBox) {
        if target_node == u32::MAX
            && let IrTrackValue::Vec4(vb) = val
        {
            *view_box = vb;
        }
        return;
    }
    let Some(node) = nodes.get_mut(target_node as usize) else {
        return;
    };
    match (channel, node, val) {
        (IrChannel::Opacity, IrNode::Group(g), IrTrackValue::Scalar(v)) => {
            g.opacity = v.clamp(0.0, 1.0);
        },
        (IrChannel::Opacity, IrNode::Shape(s), IrTrackValue::Scalar(v)) => {
            s.opacity = v.clamp(0.0, 1.0);
        },
        (IrChannel::Visibility, IrNode::Group(g), IrTrackValue::Scalar(v)) => {
            g.visible = v >= 0.5;
        },
        (IrChannel::Visibility, IrNode::Shape(s), IrTrackValue::Scalar(v)) => {
            s.visible = v >= 0.5;
        },
        (IrChannel::Transform { op, origin, additive }, node, val) => {
            let m = eval_transform_op(op, &val, origin);
            let slot = match node {
                IrNode::Group(g) => &mut g.transform,
                IrNode::Shape(s) => &mut s.transform,
            };
            if additive {
                *slot = mul_affine(*slot, m);
            } else {
                *slot = m;
            }
        },
        (IrChannel::FillOpacity, IrNode::Shape(s), IrTrackValue::Scalar(v)) => {
            s.fill_opacity = v.clamp(0.0, 1.0);
        },
        (IrChannel::StrokeOpacity, IrNode::Shape(s), IrTrackValue::Scalar(v)) => {
            s.stroke_opacity = v.clamp(0.0, 1.0);
        },
        (IrChannel::StrokeDashoffset, IrNode::Shape(s), IrTrackValue::Scalar(v)) => {
            s.stroke_dashoffset = v;
        },
        (IrChannel::StrokeWidth, IrNode::Shape(s), IrTrackValue::Scalar(v)) => {
            s.stroke_width = v.max(0.0);
        },
        (IrChannel::StrokeDasharray, IrNode::Shape(s), IrTrackValue::FloatList(list)) => {
            s.stroke_dasharray = list;
        },
        (IrChannel::FillColor, IrNode::Shape(s), IrTrackValue::Color(c)) => {
            s.fill = IrPaint::Solid(c);
        },
        (IrChannel::StrokeColor, IrNode::Shape(s), IrTrackValue::Color(c)) => {
            s.stroke = IrPaint::Solid(c);
        },
        (IrChannel::PathMorph, IrNode::Shape(s), IrTrackValue::PathCmds(cmds)) => {
            s.geom = IrGeom::Path(cmds);
        },
        (
            IrChannel::RectX,
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect { x, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *x = v,
        (
            IrChannel::RectY,
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect { y, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *y = v,
        (
            IrChannel::RectW,
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect { w, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *w = v.max(0.0),
        (
            IrChannel::RectH,
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect { h, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *h = v.max(0.0),
        (
            IrChannel::RectRx,
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect { rx, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *rx = v.max(0.0),
        (
            IrChannel::RectRy,
            IrNode::Shape(IrShape {
                geom: IrGeom::Rect { ry, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *ry = v.max(0.0),
        (
            IrChannel::CircleCx,
            IrNode::Shape(IrShape {
                geom: IrGeom::Circle { cx, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *cx = v,
        (
            IrChannel::CircleCy,
            IrNode::Shape(IrShape {
                geom: IrGeom::Circle { cy, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *cy = v,
        (
            IrChannel::CircleR,
            IrNode::Shape(IrShape {
                geom: IrGeom::Circle { r, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *r = v.max(0.0),
        (
            IrChannel::EllipseCx,
            IrNode::Shape(IrShape {
                geom: IrGeom::Ellipse { cx, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *cx = v,
        (
            IrChannel::EllipseCy,
            IrNode::Shape(IrShape {
                geom: IrGeom::Ellipse { cy, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *cy = v,
        (
            IrChannel::EllipseRx,
            IrNode::Shape(IrShape {
                geom: IrGeom::Ellipse { rx, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *rx = v.max(0.0),
        (
            IrChannel::EllipseRy,
            IrNode::Shape(IrShape {
                geom: IrGeom::Ellipse { ry, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *ry = v.max(0.0),
        (
            IrChannel::LineX1,
            IrNode::Shape(IrShape {
                geom: IrGeom::Line { x1, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *x1 = v,
        (
            IrChannel::LineY1,
            IrNode::Shape(IrShape {
                geom: IrGeom::Line { y1, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *y1 = v,
        (
            IrChannel::LineX2,
            IrNode::Shape(IrShape {
                geom: IrGeom::Line { x2, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *x2 = v,
        (
            IrChannel::LineY2,
            IrNode::Shape(IrShape {
                geom: IrGeom::Line { y2, .. },
                ..
            }),
            IrTrackValue::Scalar(v),
        ) => *y2 = v,
        _ => {},
    }
}

// --- Compact Binary Writer & Owned Decoder ----------------------------------

pub(crate) struct Writer {
    pub(crate) buf: Vec<u8>,
}

impl Writer {
    pub(crate) fn new() -> Self {
        Self {
            buf: Vec::with_capacity(256),
        }
    }

    pub(crate) fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub(crate) fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }

    pub(crate) fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn f32_arr2(&mut self, v: [f32; 2]) {
        for x in v {
            self.f32(x);
        }
    }

    pub(crate) fn f32_arr4(&mut self, v: [f32; 4]) {
        for x in v {
            self.f32(x);
        }
    }

    pub(crate) fn f32_arr6(&mut self, v: [f32; 6]) {
        for x in v {
            self.f32(x);
        }
    }

    pub(crate) fn opt_f32(&mut self, v: Option<f32>) {
        match v {
            Some(x) => {
                self.u8(1);
                self.f32(x);
            },
            None => self.u8(0),
        }
    }

    pub(crate) fn opt_var_u32(&mut self, v: Option<u32>) {
        match v {
            Some(x) => {
                self.u8(1);
                self.var_u32(x);
            },
            None => self.u8(0),
        }
    }

    pub(crate) fn opt_u16(&mut self, v: Option<u16>) {
        match v {
            Some(x) => {
                self.u8(1);
                self.u16(x);
            },
            None => self.u8(0),
        }
    }

    pub(crate) fn var_u32(&mut self, mut v: u32) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            self.buf.push(b);
            if v == 0 {
                break;
            }
        }
    }

    pub(crate) fn var_usize(&mut self, v: usize) {
        self.var_u32(v.min(u32::MAX as usize) as u32);
    }

    pub(crate) fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    pub(crate) fn str(&mut self, s: &str) {
        self.var_usize(s.len());
        self.bytes(s.as_bytes());
    }

    pub(crate) fn range(&mut self, r: &Range<u32>) {
        self.var_u32(r.start);
        self.var_u32(r.end);
    }

    pub(crate) fn write_length_prefixed(&mut self, f: impl FnOnce(&mut Writer)) {
        let mut sub = Writer::new();
        f(&mut sub);
        self.var_usize(sub.buf.len());
        self.bytes(&sub.buf);
    }
}

pub(crate) fn read_string(r: &mut Reader<'_>, max: usize) -> Result<String, IrError> {
    let len = r.var_usize(max)?;
    let slice = r.sub_slice(len)?;
    let s = core::str::from_utf8(slice).map_err(|_| IrError::InvalidUtf8)?;
    Ok(String::from(s))
}

fn encode_easing(w: &mut Writer, e: Easing) {
    match e {
        Easing::Linear => w.u8(0),
        Easing::EaseOutCubic => w.u8(1),
        Easing::CubicBezier(a, b, c, d) => {
            w.u8(2);
            w.f32_arr4([a, b, c, d]);
        },
    }
}

fn encode_opt_anim_header(w: &mut Writer, anim: Option<IrAnimHeader>) {
    let Some(h) = anim else {
        w.u8(0);
        return;
    };
    w.u8(1);
    w.var_usize(h.spec.frame_count);
    match h.spec.mode {
        PlaybackMode::Reversible {
            forward_ms,
            reverse_ms,
            forward_easing,
            reverse_easing,
        } => {
            w.u8(0);
            w.f32(forward_ms);
            w.f32(reverse_ms);
            encode_easing(w, forward_easing);
            encode_easing(w, reverse_easing);
        },
        PlaybackMode::Phased {
            forward_ms,
            reverse_ms,
            forward_count,
        } => {
            w.u8(1);
            w.f32(forward_ms);
            w.f32(reverse_ms);
            w.var_usize(forward_count);
        },
        PlaybackMode::OneShot {
            duration_ms,
            reset_on_end,
        } => {
            w.u8(2);
            w.f32(duration_ms);
            w.bool(reset_on_end);
        },
        PlaybackMode::Loop { duration_ms } => {
            w.u8(3);
            w.f32(duration_ms);
        },
        PlaybackMode::IntroLoop {
            intro_ms,
            loop_ms,
            intro_frames,
        } => {
            w.u8(4);
            w.f32(intro_ms);
            w.f32(loop_ms);
            w.var_usize(intro_frames);
        },
    }
    w.var_u32(h.loop_steady_offset_ms);
    match h.rest_anchor {
        RestAnchor::Start => w.u8(0),
        RestAnchor::End => w.u8(1),
        RestAnchor::LoopPhase(p) => {
            w.u8(2);
            w.f32(p);
        },
    }
    w.f32(h.bleed_fraction);
}

fn encode_color(w: &mut Writer, c: IrColor) {
    match c {
        IrColor::CurrentColor => w.u8(0),
        IrColor::Rgba(v) => {
            w.u8(1);
            w.u32(v);
        },
    }
}

fn encode_paint(w: &mut Writer, p: IrPaint) {
    match p {
        IrPaint::None => w.u8(0),
        IrPaint::Solid(c) => {
            w.u8(1);
            encode_color(w, c);
        },
        IrPaint::Gradient(id) => {
            w.u8(2);
            w.u16(id);
        },
    }
}

fn encode_path_cmds(w: &mut Writer, cmds: &[IrPathCmd]) {
    w.var_usize(cmds.len());
    for cmd in cmds {
        match *cmd {
            IrPathCmd::MoveTo(x, y) => {
                w.u8(0);
                w.f32(x);
                w.f32(y);
            },
            IrPathCmd::LineTo(x, y) => {
                w.u8(1);
                w.f32(x);
                w.f32(y);
            },
            IrPathCmd::QuadTo(x1, y1, x, y) => {
                w.u8(2);
                w.f32_arr4([x1, y1, x, y]);
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                w.u8(3);
                w.f32_arr6([x1, y1, x2, y2, x, y]);
            },
            IrPathCmd::Close => w.u8(4),
        }
    }
}

fn decode_path_cmds(r: &mut Reader<'_>) -> Result<Vec<IrPathCmd>, IrError> {
    let count = r.var_usize(MAX_CMDS)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(decode_path_cmd(r)?);
    }
    Ok(out)
}

fn encode_geom(w: &mut Writer, g: &IrGeom) {
    match g {
        IrGeom::Path(cmds) => {
            w.u8(0);
            encode_path_cmds(w, cmds);
        },
        IrGeom::Rect {
            x,
            y,
            w: rw,
            h,
            rx,
            ry,
        } => {
            w.u8(1);
            w.f32_arr6([*x, *y, *rw, *h, *rx, *ry]);
        },
        IrGeom::Circle { cx, cy, r } => {
            w.u8(2);
            w.f32(*cx);
            w.f32(*cy);
            w.f32(*r);
        },
        IrGeom::Ellipse { cx, cy, rx, ry } => {
            w.u8(3);
            w.f32_arr4([*cx, *cy, *rx, *ry]);
        },
        IrGeom::Line { x1, y1, x2, y2 } => {
            w.u8(4);
            w.f32_arr4([*x1, *y1, *x2, *y2]);
        },
    }
}

fn decode_geom(r: &mut Reader<'_>) -> Result<IrGeom, IrError> {
    match r.u8()? {
        0 => Ok(IrGeom::Path(decode_path_cmds(r)?)),
        1 => {
            let [x, y, w, h, rx, ry] = r.f32_arr6()?;
            Ok(IrGeom::Rect { x, y, w, h, rx, ry })
        },
        2 => Ok(IrGeom::Circle {
            cx: r.f32()?,
            cy: r.f32()?,
            r: r.f32()?,
        }),
        3 => {
            let [cx, cy, rx, ry] = r.f32_arr4()?;
            Ok(IrGeom::Ellipse { cx, cy, rx, ry })
        },
        4 => {
            let [x1, y1, x2, y2] = r.f32_arr4()?;
            Ok(IrGeom::Line { x1, y1, x2, y2 })
        },
        t => Err(IrError::InvalidTag("geom", t)),
    }
}

fn encode_channel(w: &mut Writer, ch: IrChannel) {
    match ch {
        IrChannel::Opacity => w.u8(0),
        IrChannel::FillOpacity => w.u8(1),
        IrChannel::StrokeOpacity => w.u8(2),
        IrChannel::StrokeDashoffset => w.u8(3),
        IrChannel::StrokeWidth => w.u8(4),
        IrChannel::Visibility => w.u8(5),
        IrChannel::StrokeDasharray => w.u8(6),
        IrChannel::FillColor => w.u8(7),
        IrChannel::StrokeColor => w.u8(8),
        IrChannel::Transform { op, origin, additive } => {
            w.u8(9);
            w.u8(match op {
                IrTransformOp::Translate => 0,
                IrTransformOp::Rotate => 1,
                IrTransformOp::Scale => 2,
                IrTransformOp::SkewX => 3,
                IrTransformOp::SkewY => 4,
                IrTransformOp::Matrix => 5,
            });
            w.f32_arr2(origin);
            w.bool(additive);
        },
        IrChannel::PathMorph => w.u8(10),
        IrChannel::RectX => w.u8(11),
        IrChannel::RectY => w.u8(12),
        IrChannel::RectW => w.u8(13),
        IrChannel::RectH => w.u8(14),
        IrChannel::RectRx => w.u8(15),
        IrChannel::RectRy => w.u8(16),
        IrChannel::CircleCx => w.u8(17),
        IrChannel::CircleCy => w.u8(18),
        IrChannel::CircleR => w.u8(19),
        IrChannel::EllipseCx => w.u8(20),
        IrChannel::EllipseCy => w.u8(21),
        IrChannel::EllipseRx => w.u8(22),
        IrChannel::EllipseRy => w.u8(23),
        IrChannel::LineX1 => w.u8(24),
        IrChannel::LineY1 => w.u8(25),
        IrChannel::LineX2 => w.u8(26),
        IrChannel::LineY2 => w.u8(27),
        IrChannel::ViewBox => w.u8(28),
    }
}

fn encode_track_value(w: &mut Writer, v: &IrTrackValue) {
    match v {
        IrTrackValue::Scalar(x) => {
            w.u8(0);
            w.f32(*x);
        },
        IrTrackValue::Vec2(x) => {
            w.u8(1);
            w.f32_arr2(*x);
        },
        IrTrackValue::Vec3(x) => {
            w.u8(2);
            w.f32(x[0]);
            w.f32(x[1]);
            w.f32(x[2]);
        },
        IrTrackValue::Vec4(x) => {
            w.u8(3);
            w.f32_arr4(*x);
        },
        IrTrackValue::Mat6(x) => {
            w.u8(4);
            w.f32_arr6(*x);
        },
        IrTrackValue::Color(c) => {
            w.u8(5);
            encode_color(w, *c);
        },
        IrTrackValue::FloatList(list) => {
            w.u8(6);
            w.var_usize(list.len());
            for x in list {
                w.f32(*x);
            }
        },
        IrTrackValue::PathCmds(cmds) => {
            w.u8(7);
            encode_path_cmds(w, cmds);
        },
    }
}

fn decode_track_value(r: &mut Reader<'_>) -> Result<IrTrackValue, IrError> {
    match r.u8()? {
        0 => Ok(IrTrackValue::Scalar(r.f32()?)),
        1 => Ok(IrTrackValue::Vec2(r.f32_arr2()?)),
        2 => Ok(IrTrackValue::Vec3([r.f32()?, r.f32()?, r.f32()?])),
        3 => Ok(IrTrackValue::Vec4(r.f32_arr4()?)),
        4 => Ok(IrTrackValue::Mat6(r.f32_arr6()?)),
        5 => Ok(IrTrackValue::Color(decode_color(r)?)),
        6 => {
            let n = r.var_usize(MAX_DASHES)?;
            let mut list = Vec::with_capacity(n);
            for _ in 0..n {
                list.push(r.f32()?);
            }
            Ok(IrTrackValue::FloatList(list))
        },
        7 => Ok(IrTrackValue::PathCmds(decode_path_cmds(r)?)),
        t => Err(IrError::InvalidTag("track_value", t)),
    }
}

pub(crate) fn encode_scene(w: &mut Writer, scene: &IrScene, codec: CodecConfig, gop_size: u8) {
    // 1. Gradients section (length-prefixed, each item length-prefixed for zero-alloc streaming)
    w.write_length_prefixed(|sec| {
        sec.var_usize(scene.gradients.len());
        for g in &scene.gradients {
            sec.write_length_prefixed(|iw| {
                match g.kind {
                    IrGradientKind::Linear { x1, y1, x2, y2 } => {
                        iw.u8(0);
                        iw.f32_arr4([x1, y1, x2, y2]);
                    },
                    IrGradientKind::Radial { cx, cy, r, fx, fy } => {
                        iw.u8(1);
                        iw.f32_arr4([cx, cy, r, fx]);
                        iw.f32(fy);
                    },
                }
                iw.bool(g.user_space_on_use);
                iw.u8(match g.spread {
                    IrSpreadMethod::Pad => 0,
                    IrSpreadMethod::Reflect => 1,
                    IrSpreadMethod::Repeat => 2,
                });
                iw.f32_arr6(g.transform);
                iw.var_usize(g.stops.len());
                for s in &g.stops {
                    iw.f32(s.offset);
                    encode_color(iw, s.color);
                    iw.f32(s.opacity);
                }
            });
        }
    });

    // 2. ClipPaths section
    w.write_length_prefixed(|sec| {
        sec.var_usize(scene.clip_paths.len());
        for cp in &scene.clip_paths {
            sec.write_length_prefixed(|iw| {
                iw.bool(cp.user_space_on_use);
                iw.f32_arr6(cp.transform);
                iw.var_usize(cp.items.len());
                for item in &cp.items {
                    encode_geom(iw, &item.geom);
                    iw.bool(item.even_odd);
                    iw.f32_arr6(item.transform);
                }
            });
        }
    });

    // 3. Nodes section
    w.write_length_prefixed(|sec| {
        sec.var_usize(scene.nodes.len());
        for node in &scene.nodes {
            sec.write_length_prefixed(|iw| match node {
                IrNode::Group(g) => {
                    iw.u8(0);
                    iw.f32_arr6(g.transform);
                    iw.f32(g.opacity);
                    iw.bool(g.visible);
                    iw.opt_u16(g.clip_id);
                    iw.opt_u16(g.mask_id);
                    iw.range(&g.children);
                },
                IrNode::Shape(s) => {
                    iw.u8(1);
                    encode_geom(iw, &s.geom);
                    encode_paint(iw, s.fill);
                    iw.f32(s.fill_opacity);
                    iw.bool(s.fill_rule_evenodd);
                    encode_paint(iw, s.stroke);
                    iw.f32(s.stroke_opacity);
                    iw.f32(s.stroke_width);
                    iw.u8(match s.stroke_linecap {
                        IrLineCap::Butt => 0,
                        IrLineCap::Round => 1,
                        IrLineCap::Square => 2,
                    });
                    iw.u8(match s.stroke_linejoin {
                        IrLineJoin::Miter => 0,
                        IrLineJoin::Round => 1,
                        IrLineJoin::Bevel => 2,
                    });
                    iw.f32(s.stroke_miterlimit);
                    iw.var_usize(s.stroke_dasharray.len());
                    for d in &s.stroke_dasharray {
                        iw.f32(*d);
                    }
                    iw.f32(s.stroke_dashoffset);
                    iw.bool(s.paint_order_stroke_first);
                    iw.f32_arr6(s.transform);
                    iw.f32(s.opacity);
                    iw.bool(s.visible);
                    iw.opt_u16(s.clip_id);
                    iw.opt_u16(s.mask_id);
                },
            });
        }
    });

    // 4. Masks section
    w.write_length_prefixed(|sec| {
        sec.var_usize(scene.masks.len());
        for m in &scene.masks {
            sec.write_length_prefixed(|iw| {
                let mut mflags = 0u8;
                if m.alpha_mask {
                    mflags |= 1 << 0;
                }
                if m.mask_units_user_space {
                    mflags |= 1 << 1;
                }
                if m.content_units_user_space {
                    mflags |= 1 << 2;
                }
                if m.inverted {
                    mflags |= 1 << 3;
                }
                iw.u8(mflags);
                match m.bounds {
                    Some(b) => {
                        iw.u8(1);
                        iw.f32_arr4(b);
                    },
                    None => iw.u8(0),
                }
                iw.range(&m.children);
            });
        }
    });

    w.range(&scene.root_children);
    w.opt_var_u32(scene.static_pose_time_ms);

    // 5. Static overrides section
    w.write_length_prefixed(|sec| {
        sec.var_usize(scene.static_overrides.len());
        for ov in &scene.static_overrides {
            sec.u32(ov.target_node);
            encode_channel(sec, ov.channel);
            encode_track_value(sec, &ov.value);
        }
    });

    // 6. Tracks section
    w.write_length_prefixed(|sec| {
        sec.var_usize(scene.tracks.len());
        for tr in &scene.tracks {
            sec.u32(tr.target_node);
            encode_channel(sec, tr.channel);
            let mut tflags = match tr.timing.direction {
                IrDirection::Normal => 0u8,
                IrDirection::Reverse => 1,
                IrDirection::Alternate => 2,
                IrDirection::AlternateReverse => 3,
            };
            if tr.timing.fill_forwards {
                tflags |= 0x04;
            }
            if tr.timing.fill_backwards {
                tflags |= 0x08;
            }
            if tr.timing.open_start_closed_end {
                tflags |= 0x10;
            }
            if tr.timing.cycle_period_ms.is_some() {
                tflags |= 0x20;
            }
            if tr.timing.active_dur_ms.is_some() {
                tflags |= 0x40;
            }
            sec.u8(tflags);
            let zz_begin = ((tr.timing.begin_ms << 1) ^ (tr.timing.begin_ms >> 31)) as u32;
            sec.var_u32(zz_begin);
            sec.var_u32(tr.timing.dur_ms);
            if let Some(p) = tr.timing.cycle_period_ms {
                sec.var_u32(p);
            }
            if let Some(a) = tr.timing.active_dur_ms {
                sec.var_u32(a);
            }
            let use_gop_codec =
                codec.path_codec != PathCodec::RawF32 && matches!(tr.channel, IrChannel::PathMorph);
            if use_gop_codec {
                let can_gop = !tr.keyframes.is_empty()
                    && tr.keyframes.iter().all(|kf| {
                        matches!(kf.easing, IrSegEasing::Discrete)
                            && matches!(kf.value, IrTrackValue::PathCmds(_))
                    });
                if can_gop && let Some(gop_bytes) = encode_gop_track(&tr.keyframes, codec, gop_size) {
                    sec.u8(1);
                    sec.bytes(&gop_bytes);
                    continue;
                }
                sec.u8(0);
            }
            sec.var_usize(tr.keyframes.len());
            let mut prev_ms = 0u32;
            for kf in &tr.keyframes {
                let t_ms = kf.time_ms.max(prev_ms);
                sec.var_u32(t_ms - prev_ms);
                prev_ms = t_ms;
                match kf.easing {
                    IrSegEasing::Linear => sec.u8(0),
                    IrSegEasing::CubicBezier(pts) => {
                        sec.u8(1);
                        sec.f32_arr4(pts);
                    },
                    IrSegEasing::Steps(cnt, pos) => {
                        sec.u8(2);
                        sec.var_u32(cnt);
                        sec.u8(match pos {
                            IrStepPos::JumpStart => 0,
                            IrStepPos::JumpEnd => 1,
                            IrStepPos::JumpBoth => 2,
                            IrStepPos::JumpNone => 3,
                        });
                    },
                    IrSegEasing::Discrete => sec.u8(3),
                }
                encode_track_value(sec, &kf.value);
            }
        }
    });
}

pub(crate) fn decode_scene(r: &mut Reader<'_>, codec: CodecConfig) -> Result<IrScene, IrError> {
    // 1. Gradients
    let grad_sec = r.section()?;
    let mut gr = Reader::new(grad_sec);
    let grad_count = gr.var_usize(MAX_NODES)?;
    let mut gradients = Vec::with_capacity(grad_count);
    for _ in 0..grad_count {
        let item_bytes = gr.section()?;
        let mut ir = Reader::new(item_bytes);
        let kind = match ir.u8()? {
            0 => {
                let [x1, y1, x2, y2] = ir.f32_arr4()?;
                IrGradientKind::Linear { x1, y1, x2, y2 }
            },
            1 => {
                let [cx, cy, rad, fx] = ir.f32_arr4()?;
                let fy = ir.f32()?;
                IrGradientKind::Radial {
                    cx,
                    cy,
                    r: rad,
                    fx,
                    fy,
                }
            },
            t => return Err(IrError::InvalidTag("gradient_kind", t)),
        };
        let user_space_on_use = ir.bool()?;
        let spread = match ir.u8()? {
            0 => IrSpreadMethod::Pad,
            1 => IrSpreadMethod::Reflect,
            2 => IrSpreadMethod::Repeat,
            t => return Err(IrError::InvalidTag("spread", t)),
        };
        let transform = ir.f32_arr6()?;
        let stop_count = ir.var_usize(MAX_STOPS)?;
        let mut stops = Vec::with_capacity(stop_count);
        for _ in 0..stop_count {
            stops.push(IrGradientStop {
                offset: ir.f32()?,
                color: decode_color(&mut ir)?,
                opacity: ir.f32()?,
            });
        }
        gradients.push(IrGradient {
            kind,
            user_space_on_use,
            spread,
            transform,
            stops,
        });
    }

    // 2. ClipPaths
    let cp_sec = r.section()?;
    let mut cr = Reader::new(cp_sec);
    let cp_count = cr.var_usize(MAX_NODES)?;
    let mut clip_paths = Vec::with_capacity(cp_count);
    for _ in 0..cp_count {
        let item_bytes = cr.section()?;
        let mut ir = Reader::new(item_bytes);
        let user_space_on_use = ir.bool()?;
        let transform = ir.f32_arr6()?;
        let item_count = ir.var_usize(MAX_CLIP_ITEMS)?;
        let mut items = Vec::with_capacity(item_count);
        for _ in 0..item_count {
            items.push(IrClipItem {
                geom: decode_geom(&mut ir)?,
                even_odd: ir.bool()?,
                transform: ir.f32_arr6()?,
            });
        }
        clip_paths.push(IrClipPath {
            user_space_on_use,
            transform,
            items,
        });
    }

    // 3. Nodes
    let node_sec = r.section()?;
    let mut nr = Reader::new(node_sec);
    let node_count = nr.var_usize(MAX_NODES)?;
    let mut nodes = Vec::with_capacity(node_count);
    for _ in 0..node_count {
        let item_bytes = nr.section()?;
        let mut ir = Reader::new(item_bytes);
        let node = match ir.u8()? {
            0 => IrNode::Group(IrGroup {
                transform: ir.f32_arr6()?,
                opacity: ir.f32()?,
                visible: ir.bool()?,
                clip_id: ir.opt_u16()?,
                mask_id: ir.opt_u16()?,
                children: ir.range(node_count)?,
            }),
            1 => {
                let geom = decode_geom(&mut ir)?;
                let fill = decode_paint(&mut ir)?;
                let fill_opacity = ir.f32()?;
                let fill_rule_evenodd = ir.bool()?;
                let stroke = decode_paint(&mut ir)?;
                let stroke_opacity = ir.f32()?;
                let stroke_width = ir.f32()?;
                let stroke_linecap = match ir.u8()? {
                    0 => IrLineCap::Butt,
                    1 => IrLineCap::Round,
                    2 => IrLineCap::Square,
                    t => return Err(IrError::InvalidTag("linecap", t)),
                };
                let stroke_linejoin = match ir.u8()? {
                    0 => IrLineJoin::Miter,
                    1 => IrLineJoin::Round,
                    2 => IrLineJoin::Bevel,
                    t => return Err(IrError::InvalidTag("linejoin", t)),
                };
                let stroke_miterlimit = ir.f32()?;
                let da_len = ir.var_usize(MAX_DASHES)?;
                let mut stroke_dasharray = Vec::with_capacity(da_len);
                for _ in 0..da_len {
                    stroke_dasharray.push(ir.f32()?);
                }
                let stroke_dashoffset = ir.f32()?;
                let paint_order_stroke_first = ir.bool()?;
                let transform = ir.f32_arr6()?;
                let opacity = ir.f32()?;
                let visible = ir.bool()?;
                let clip_id = ir.opt_u16()?;
                let mask_id = ir.opt_u16()?;
                IrNode::Shape(IrShape {
                    geom,
                    fill,
                    fill_opacity,
                    fill_rule_evenodd,
                    stroke,
                    stroke_opacity,
                    stroke_width,
                    stroke_linecap,
                    stroke_linejoin,
                    stroke_miterlimit,
                    stroke_dasharray,
                    stroke_dashoffset,
                    paint_order_stroke_first,
                    transform,
                    opacity,
                    visible,
                    clip_id,
                    mask_id,
                })
            },
            t => return Err(IrError::InvalidTag("node", t)),
        };
        nodes.push(node);
    }

    // 4. Masks
    let mask_sec = r.section()?;
    let mut mr = Reader::new(mask_sec);
    let mask_count = mr.var_usize(MAX_NODES)?;
    let mut masks = Vec::with_capacity(mask_count);
    for _ in 0..mask_count {
        let item_bytes = mr.section()?;
        let mut ir = Reader::new(item_bytes);
        let mflags = ir.u8()?;
        let alpha_mask = (mflags & (1 << 0)) != 0;
        let mask_units_user_space = (mflags & (1 << 1)) != 0;
        let content_units_user_space = (mflags & (1 << 2)) != 0;
        let inverted = (mflags & (1 << 3)) != 0;
        let bounds = match ir.u8()? {
            0 => None,
            1 => Some(ir.f32_arr4()?),
            t => return Err(IrError::InvalidTag("mask_bounds", t)),
        };
        let children = ir.range(node_count)?;
        masks.push(IrMask {
            alpha_mask,
            inverted,
            mask_units_user_space,
            content_units_user_space,
            bounds,
            children,
        });
    }

    let root_children = r.range(node_count)?;
    let static_pose_time_ms = r.opt_var_u32()?;

    // 5. Static overrides
    let ov_sec = r.section()?;
    let mut ovr = Reader::new(ov_sec);
    let ov_count = ovr.var_usize(MAX_TRACKS)?;
    let mut static_overrides = Vec::with_capacity(ov_count);
    for _ in 0..ov_count {
        static_overrides.push(IrStaticOverride {
            target_node: ovr.u32()?,
            channel: decode_channel(&mut ovr)?,
            value: decode_track_value(&mut ovr)?,
        });
    }

    // 6. Tracks
    let tr_sec = r.section()?;
    let mut trr = Reader::new(tr_sec);
    let track_count = trr.var_usize(MAX_TRACKS)?;
    let mut tracks = Vec::with_capacity(track_count);
    for _ in 0..track_count {
        let target_node = trr.u32()?;
        let channel = decode_channel(&mut trr)?;
        let timing = decode_track_timing(&mut trr)?;
        if codec.path_codec != PathCodec::RawF32 && matches!(channel, IrChannel::PathMorph) {
            match trr.u8()? {
                0 => {},
                1 => {
                    let (keyframes, consumed) =
                        decode_gop_track_owned(trr.remaining(), codec, timing.dur_ms)?;
                    let _ = trr.sub_slice(consumed)?;
                    tracks.push(IrTrack {
                        target_node,
                        channel,
                        timing,
                        keyframes,
                    });
                    continue;
                },
                tag => return Err(IrError::InvalidTag("track_encoding", tag)),
            }
        }
        let kf_count = trr.var_usize(MAX_KEYFRAMES)?;
        let mut keyframes = Vec::with_capacity(kf_count);
        let mut acc_ms = 0u32;
        for _ in 0..kf_count {
            let delta_ms = trr.var_u32()?;
            acc_ms = acc_ms.checked_add(delta_ms).ok_or(IrError::InvalidRange)?;
            if acc_ms > timing.dur_ms {
                return Err(IrError::InvalidRange);
            }
            let easing = decode_seg_easing(&mut trr)?;
            let value = decode_track_value(&mut trr)?;
            keyframes.push(IrKeyframe {
                time_ms: acc_ms,
                easing,
                value,
            });
        }
        tracks.push(IrTrack {
            target_node,
            channel,
            timing,
            keyframes,
        });
    }

    let check_opt_ref = |opt: Option<u16>, len: usize| -> Result<(), IrError> {
        if let Some(id) = opt
            && usize::from(id) >= len
        {
            return Err(IrError::InvalidRange);
        }
        Ok(())
    };
    let check_paint_ref = |paint: IrPaint, grad_len: usize| -> Result<(), IrError> {
        if let IrPaint::Gradient(id) = paint
            && usize::from(id) >= grad_len
        {
            return Err(IrError::InvalidRange);
        }
        Ok(())
    };
    for node in &nodes {
        match node {
            IrNode::Group(g) => {
                check_opt_ref(g.clip_id, clip_paths.len())?;
                check_opt_ref(g.mask_id, masks.len())?;
            },
            IrNode::Shape(s) => {
                check_opt_ref(s.clip_id, clip_paths.len())?;
                check_opt_ref(s.mask_id, masks.len())?;
                check_paint_ref(s.fill, gradients.len())?;
                check_paint_ref(s.stroke, gradients.len())?;
            },
        }
    }
    for ov in &static_overrides {
        if matches!(ov.channel, IrChannel::ViewBox) {
            if ov.target_node != u32::MAX {
                return Err(IrError::InvalidRange);
            }
        } else if u64::from(ov.target_node) >= nodes.len() as u64 {
            return Err(IrError::InvalidRange);
        }
    }
    for tr in &tracks {
        if matches!(tr.channel, IrChannel::ViewBox) {
            if tr.target_node != u32::MAX {
                return Err(IrError::InvalidRange);
            }
        } else if u64::from(tr.target_node) >= nodes.len() as u64 {
            return Err(IrError::InvalidRange);
        }
    }

    Ok(IrScene {
        gradients,
        clip_paths,
        masks,
        nodes,
        root_children,
        static_pose_time_ms,
        static_overrides,
        tracks,
    })
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use crate::stream::{AssetRef, NodeOverride, NodeRef};

    #[test]
    fn va01_roundtrip_and_zero_alloc_streaming_parity() {
        let scene = IrScene {
            gradients: vec![],
            clip_paths: vec![],
            masks: vec![],
            nodes: vec![IrNode::Shape(IrShape {
                geom: IrGeom::Path(vec![IrPathCmd::MoveTo(2.0, 12.0), IrPathCmd::LineTo(22.0, 12.0)]),
                fill: IrPaint::None,
                fill_opacity: 1.0,
                fill_rule_evenodd: false,
                stroke: IrPaint::Solid(IrColor::CurrentColor),
                stroke_opacity: 1.0,
                stroke_width: 2.0,
                stroke_linecap: IrLineCap::Round,
                stroke_linejoin: IrLineJoin::Round,
                stroke_miterlimit: 4.0,
                stroke_dasharray: vec![20.0],
                stroke_dashoffset: 20.0,
                paint_order_stroke_first: false,
                transform: IDENTITY_TRANSFORM,
                opacity: 1.0,
                visible: true,
                clip_id: None,
                mask_id: None,
            })],
            root_children: 0..1,
            static_pose_time_ms: None,
            static_overrides: vec![],
            tracks: vec![
                IrTrack {
                    target_node: 0,
                    channel: IrChannel::StrokeDashoffset,
                    timing: IrTrackTiming {
                        begin_ms: 0,
                        dur_ms: 1000,
                        cycle_period_ms: None,
                        active_dur_ms: Some(1000),
                        fill_forwards: true,
                        fill_backwards: false,
                        open_start_closed_end: false,
                        direction: IrDirection::Normal,
                    },
                    keyframes: vec![
                        IrKeyframe {
                            time_ms: 0,
                            easing: IrSegEasing::Linear,
                            value: IrTrackValue::Scalar(20.0),
                        },
                        IrKeyframe {
                            time_ms: 1000,
                            easing: IrSegEasing::Linear,
                            value: IrTrackValue::Scalar(0.0),
                        },
                    ],
                },
                IrTrack {
                    target_node: 0,
                    channel: IrChannel::PathMorph,
                    timing: IrTrackTiming {
                        begin_ms: 0,
                        dur_ms: 1000,
                        cycle_period_ms: None,
                        active_dur_ms: Some(1000),
                        fill_forwards: true,
                        fill_backwards: false,
                        open_start_closed_end: false,
                        direction: IrDirection::Normal,
                    },
                    keyframes: vec![
                        IrKeyframe {
                            time_ms: 0,
                            easing: IrSegEasing::Linear,
                            value: IrTrackValue::PathCmds(vec![
                                IrPathCmd::MoveTo(2.0, 12.0),
                                IrPathCmd::LineTo(22.0, 12.0),
                            ]),
                        },
                        IrKeyframe {
                            time_ms: 1000,
                            easing: IrSegEasing::Linear,
                            value: IrTrackValue::PathCmds(vec![
                                IrPathCmd::MoveTo(2.0, 4.0),
                                IrPathCmd::LineTo(22.0, 20.0),
                            ]),
                        },
                    ],
                },
            ],
        };

        let asset = CompiledAsset {
            flags: AssetFlags(
                AssetFlags::SUPPORTS_COLOR
                    | AssetFlags::PURE_CURRENT_COLOR
                    | AssetFlags::ANIMATED
                    | AssetFlags::HAS_STROKE_WIDTH,
            ),
            view_box: [0.0, 0.0, 24.0, 24.0],
            width: Some(24.0),
            height: Some(24.0),
            anim: Some(IrAnimHeader {
                spec: AnimationSpec::new(
                    PlaybackMode::OneShot {
                        duration_ms: 1000.0,
                        reset_on_end: false,
                    },
                    24,
                ),
                loop_steady_offset_ms: 0,
                rest_anchor: RestAnchor::End,
                bleed_fraction: 0.0,
            }),
            payload: IrPayload::Vector(scene),
        };

        let bytes = asset.encode();
        assert!(CompiledAsset::is_va01(&bytes));
        assert!(AssetRef::is_va01(&bytes));

        // Owned decode & eval
        let decoded = CompiledAsset::decode(&bytes).expect("decode");
        assert_eq!(decoded, asset);
        let IrPayload::Vector(ref dec_scene) = decoded.payload else {
            panic!("expected vector");
        };
        let owned_mid = dec_scene.eval_at(decoded.view_box, 500);

        // Zero-alloc streaming parse & eval
        let streamed = AssetRef::parse(&bytes).expect("zero-alloc parse");
        let mut ov_buf = [NodeOverride::default(); 4];
        let vb = streamed
            .scene
            .eval_overrides_into(streamed.view_box, Some(500), &mut ov_buf)
            .expect("zero-alloc eval");
        assert_eq!(vb, owned_mid.view_box);
        let NodeRef::Shape(mut sh_ref) = streamed.scene.read_node(0).expect("node 0") else {
            panic!("expected shape");
        };
        ov_buf[0].apply_shape(&mut sh_ref);
        let IrNode::Shape(ref sh_owned) = owned_mid.nodes[0] else {
            panic!("expected owned shape");
        };
        assert!((sh_ref.stroke_dashoffset - sh_owned.stroke_dashoffset).abs() < 1e-4);
        let crate::stream::GeomRef::Path(cmds_ref) = sh_ref.geom else {
            panic!("expected morphed path");
        };
        let IrGeom::Path(ref cmds_owned) = sh_owned.geom else {
            panic!("expected owned path");
        };
        let collected: Vec<IrPathCmd> = cmds_ref.collect();
        assert_eq!(collected, *cmds_owned);
    }
}
