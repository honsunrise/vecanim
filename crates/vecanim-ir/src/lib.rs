//! Zero-allocation `#![no_std]` compact binary vector & animation IR (`VA01`).
//!
//! - Without `alloc` (`default-features = false`): parses `VA01` headers and streams scenes,
//!   paths, gradients, clip paths, masks, and animation tracks directly from `&[u8]` in
//!   Flash/ROM with zero heap allocations ([`AssetRef`], [`SceneRef`]).
//! - With `alloc`: provides owned [`CompiledAsset`], [`IrScene`], binary encoder/decoder,
//!   and arbitrary-size scene evaluation.

#![no_std]
#![deny(missing_docs)]

#[cfg(feature = "alloc")]
extern crate alloc;

mod color;
pub mod lz4;
pub mod math;
mod qpath;
mod rig;
#[cfg(feature = "alloc")]
mod scene;
mod stream;
mod timing;
mod types;

pub use color::{ColorError, Rgb};
pub use math::{IDENTITY_TRANSFORM, invert_affine, mul_affine, transform_point};
#[cfg(feature = "alloc")]
pub use qpath::OwnedStreamCodecScratch;
pub use qpath::{DEFAULT_GOP_SIZE, MAX_GOP_SIZE, QPathCmd, StreamCodecScratch};
pub use rig::{
    IrBindingTarget, IrBlendMode, IrInterpMode, IrPhysicsMapMode, IrPhysicsModel, IrRigMaskMode,
    IrTextureFormat, MAX_RIG_AXIS_POINTS, MAX_RIG_BINDINGS, MAX_RIG_INDICES, MAX_RIG_PARAMS, MAX_RIG_PHYSICS,
    MAX_RIG_TEXTURE_BYTES, MAX_RIG_TEXTURES, MAX_RIG_VERTS,
};
#[cfg(feature = "alloc")]
pub use rig::{
    IrBindingValues, IrRigBinding, IrRigMaskRef, IrRigMesh, IrRigNode, IrRigNodeKind, IrRigParam,
    IrRigPhysics, IrRigScene, IrRigTexture, IrWarpGrid,
};
#[cfg(feature = "alloc")]
pub use scene::{
    CompiledAsset, EvaluatedScene, IrClipItem, IrClipPath, IrGeom, IrGradient, IrGroup, IrKeyframe, IrMask,
    IrNode, IrPayload, IrScene, IrShape, IrStaticOverride, IrTrack, IrTrackValue,
};
pub use stream::{
    AssetHeaderInfo, AssetRef, ClipItemRef, ClipPathRef, F32Iter, GeomRef, GradientRef, GradientStopIter,
    GroupRef, MaskRef, NodeOverride, NodeRangeIter, NodeRef, PathCmdIter, SceneRef, ShapeRef,
    StreamSceneCaps,
};
pub use timing::{
    AnimationSpec, Easing, PlaybackMode, PlaybackOptions, RepeatMode, RestAnchor, clip_playback_spec,
    solve_cubic_bezier,
};
pub use types::{
    AssetFlags, BAKED_COLOR_SLOT, BlockCompression, CodecConfig, IrAnimHeader, IrChannel, IrColor,
    IrDirection, IrError, IrGradientKind, IrGradientStop, IrLineCap, IrLineJoin, IrPaint, IrPathCmd,
    IrSegEasing, IrSpreadMethod, IrStepPos, IrTrackTiming, IrTransformOp, MAX_CLIP_ITEMS, MAX_CMDS,
    MAX_DASHES, MAX_FRAMES, MAX_KEYFRAMES, MAX_NODES, MAX_STOPS, MAX_STRING_BYTES, MAX_TRACKS,
    MAX_TREE_DEPTH, PathCodec, VA01_MAGIC, VA01_MIN_VERSION, VA01_VERSION, eval_track_time,
    eval_transform_parts, lerp_color, lerp_f32, secs_to_ms_ceil, secs_to_ms_floor, secs_to_ms_round,
    secs_to_ms_round_i32,
};
