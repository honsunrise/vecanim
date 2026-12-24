//! Pure-Rust `#![no_std]` analytical scanline vector & animation engine.
//!
//! `vecanim` executes compact `VA01` binary scenes (compiled ahead-of-time from SVG/SMIL/CSS
//! or Lottie JSON by `vecanim-compiler`) across bare-metal microcontrollers, embedded displays,
//! desktop apps, and WebAssembly:
//!
//! - **Zero-allocation bare-metal mode** (`default-features = false`): streams `VA01` assets
//!   directly from Flash/ROM via [`AssetRef`] and [`render_stream`] onto [`Rgb565Surface`],
//!   [`Rgb565BytesSurface`], [`Rgba8888Surface`], [`Alpha8Surface`], or [`SpanCallbackSurface`].
//! - **Full compositing `alloc` mode** (`feature = "alloc"`): adds isolated group opacity,
//!   nested clip paths, luminance/alpha masks, Lottie track mattes, [`render_asset`], and
//!   [`rasterize_rgba`].
//! - **Zero-parse canonical SVG mode** (`feature = "svg"`): emits standalone SVG via [`emit_svg`].

#![no_std]
#![deny(missing_docs)]

#[cfg(feature = "alloc")]
extern crate alloc;

mod engine;
mod geom;
mod paint;
mod raster;
mod stroke;
mod surface;

#[cfg(feature = "svg")]
mod svg;

pub use vecanim_ir as ir;
pub use vecanim_ir::{
    AnimationSpec, AssetFlags, AssetHeaderInfo, AssetRef, BlockCompression, CodecConfig, ColorError,
    DEFAULT_GOP_SIZE, Easing, IrAnimHeader, IrError, MAX_GOP_SIZE, NodeOverride, PathCodec, PlaybackMode,
    PlaybackOptions, QPathCmd, RepeatMode, RestAnchor, Rgb, SceneRef, StreamCodecScratch, VA01_MIN_VERSION,
    VA01_VERSION, clip_playback_spec,
};

#[cfg(feature = "alloc")]
pub use vecanim_ir::{CompiledAsset, EvaluatedScene, IrPayload, IrScene, OwnedStreamCodecScratch};

#[cfg(feature = "alloc")]
pub use crate::engine::{
    PreparedVectorStrips, RenderScratch, compute_evaluated_fast_bounds, eval_asset_into, rasterize_rgba,
    render_asset, render_asset_tile_with_scratch, render_asset_with_scratch,
    render_evaluated_subrange_tile_with_bounds, render_evaluated_tile_with_bounds,
    render_evaluated_tile_with_scratch,
};
pub use crate::engine::{
    RenderOptions, render_stream, render_stream_tile, render_stream_tile_with_codec, render_stream_with_codec,
};
pub use crate::raster::{CellNode, FillRule};
#[cfg(feature = "alloc")]
pub use crate::surface::Pixmap;
pub use crate::surface::{
    Alpha8Surface, Rgb565ByteOrder, Rgb565BytesSurface, Rgb565Surface, Rgba8888Surface, SpanCallbackSurface,
    Surface, rgb565_to_rgb888, rgb888_to_rgb565, unpremultiply_rgba_slice,
};
#[cfg(feature = "svg")]
pub use crate::svg::{emit_svg, replace_current_color_fast};
