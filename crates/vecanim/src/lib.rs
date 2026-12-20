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
    AnimationSpec, AssetFlags, AssetRef, ColorError, Easing, IrAnimHeader, IrError, NodeOverride,
    PlaybackMode, PlaybackOptions, RepeatMode, RestAnchor, Rgb, SceneRef, clip_playback_spec,
};

#[cfg(feature = "alloc")]
pub use vecanim_ir::{CompiledAsset, EvaluatedScene, IrPayload, IrScene};

pub use crate::engine::{RenderOptions, render_stream};
#[cfg(feature = "alloc")]
pub use crate::engine::{RenderScratch, rasterize_rgba, render_asset, render_asset_with_scratch};
pub use crate::raster::{CellNode, FillRule};
#[cfg(feature = "alloc")]
pub use crate::surface::Pixmap;
pub use crate::surface::{
    Alpha8Surface, Rgb565ByteOrder, Rgb565BytesSurface, Rgb565Surface, Rgba8888Surface,
    SpanCallbackSurface, Surface, rgb565_to_rgb888, rgb888_to_rgb565, unpremultiply_rgba_slice,
};
#[cfg(feature = "svg")]
pub use crate::svg::{emit_svg, replace_current_color_fast};
