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
pub mod math;
#[cfg(feature = "alloc")]
mod scene;
mod stream;
mod timing;
mod types;

pub use color::{ColorError, Rgb};
pub use math::{IDENTITY_TRANSFORM, invert_affine, mul_affine, transform_point};
#[cfg(feature = "alloc")]
pub use scene::{
    CompiledAsset, EvaluatedScene, IrClipItem, IrClipPath, IrGeom, IrGradient, IrGroup,
    IrKeyframe, IrMask, IrNode, IrPayload, IrScene, IrShape, IrStaticOverride, IrTrack,
    IrTrackValue,
};
pub use stream::{
    AssetRef, ClipItemRef, ClipPathRef, F32Iter, GeomRef, GradientRef, GradientStopIter,
    GroupRef, MaskRef, NodeOverride, NodeRangeIter, NodeRef, PathCmdIter, SceneRef, ShapeRef,
};
pub use timing::{
    AnimationSpec, Easing, PlaybackMode, PlaybackOptions, RepeatMode, RestAnchor,
    clip_playback_spec, solve_cubic_bezier,
};
pub use types::{
    AssetFlags, BAKED_COLOR_SLOT, IrAnimHeader, IrChannel, IrColor, IrDirection, IrError,
    IrGradientKind, IrGradientStop, IrLineCap, IrLineJoin, IrPaint, IrPathCmd, IrSegEasing,
    IrSpreadMethod, IrStepPos, IrTrackTiming, IrTransformOp, MAX_CLIP_ITEMS, MAX_CMDS, MAX_DASHES,
    MAX_FRAMES, MAX_KEYFRAMES, MAX_NODES, MAX_STOPS, MAX_STRING_BYTES, MAX_TRACKS, MAX_TREE_DEPTH,
    VA01_MAGIC, VA01_VERSION, eval_track_time, eval_transform_parts, lerp_color, lerp_f32,
    secs_to_ms_ceil, secs_to_ms_floor, secs_to_ms_round, secs_to_ms_round_i32,
};
