//! Core `#![no_std]` IR value types, constants, and pure-math evaluators shared between
//! the zero-allocation streaming reader and the owned `alloc` scene graph.

use core::fmt;

use crate::math::{IDENTITY_TRANSFORM, cosf, mul_affine, roundf, sinf, tanf};
use crate::timing::{AnimationSpec, PlaybackMode, RestAnchor};

/// 4-byte magic prefix identifying a compiled `VA01` vector animation payload.
pub const VA01_MAGIC: [u8; 4] = *b"VA01";

/// Current `VA01` binary schema version (`v5`: header-declared path/GOP codec & optional LZ4 blocks;
/// decoders remain backwards-compatible with `v4`).
pub const VA01_VERSION: u8 = 5;

/// Minimum `VA01` binary schema version supported by the v5 decoder.
pub const VA01_MIN_VERSION: u8 = 4;

/// Path and inter-frame encoding scheme declared in the `VA01 v5` binary header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PathCodec {
    /// Uncompressed IEEE-754 `f32` path commands (default for exact icons & SVG).
    #[default]
    RawF32 = 0,
    /// Quantized relative zigzag-varint paths with bit-packed command tags (`0` extra RAM).
    QPathIntra = 1,
    /// GOP I-frame + single-hop P-frame (`Keep` / `Translate` / `New`) with O(1) seek table (`0` extra RAM).
    QPathGop1Hop = 2,
    /// GOP I-frame + chained P-frame (`Keep` / `Translate` / `MorphDelta` / `New`) with O(1) seek table.
    QPathGopChain = 3,
}

/// Optional GOP-level block compression declared in the `VA01 v5` binary header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlockCompression {
    /// Uncompressed blocks (direct Flash XIP streaming).
    #[default]
    None = 0,
    /// Pure `#![no_std]` LZ4 raw-block compression per GOP.
    Lz4 = 1,
}

/// Header-declared codec configuration for `VA01 v5` payloads (packed into 1 header byte).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CodecConfig {
    /// Path and inter-frame encoding mode (`bits [1:0]`).
    pub path_codec: PathCodec,
    /// Optional GOP block compression (`bits [3:2]`).
    pub block: BlockCompression,
    /// Subpixel quantization shift (`bits [7:4]`, scale = `1 << quant_shift`, valid `0..=8`).
    pub quant_shift: u8,
}

impl CodecConfig {
    /// Legacy uncompressed IEEE-754 `f32` encoding.
    pub const RAW: Self = Self {
        path_codec: PathCodec::RawF32,
        block: BlockCompression::None,
        quant_shift: 0,
    };

    /// Zero-RAM intra-frame quantized relative varint encoding (`0.25 px` step).
    pub const QPATH_INTRA: Self = Self {
        path_codec: PathCodec::QPathIntra,
        block: BlockCompression::None,
        quant_shift: 2,
    };

    /// Zero-RAM single-hop GOP I/P contour reuse (`Keep`/`Translate`/`New`, `0.25 px` step).
    pub const QPATH_GOP_1HOP: Self = Self {
        path_codec: PathCodec::QPathGop1Hop,
        block: BlockCompression::None,
        quant_shift: 2,
    };

    /// Chained GOP I/P with `MorphDelta` control-point residuals (`0.25 px` step).
    pub const QPATH_GOP_CHAIN: Self = Self {
        path_codec: PathCodec::QPathGopChain,
        block: BlockCompression::None,
        quant_shift: 2,
    };

    /// Single-hop GOP I/P combined with `#![no_std]` GOP-level LZ4 compression (`0.25 px` step).
    pub const QPATH_GOP_1HOP_LZ4: Self = Self {
        path_codec: PathCodec::QPathGop1Hop,
        block: BlockCompression::Lz4,
        quant_shift: 2,
    };

    /// Chained GOP I/P (`MorphDelta`) combined with `#![no_std]` GOP-level LZ4 compression (`0.25 px` step).
    pub const QPATH_GOP_CHAIN_LZ4: Self = Self {
        path_codec: PathCodec::QPathGopChain,
        block: BlockCompression::Lz4,
        quant_shift: 2,
    };

    /// Packs this codec configuration into the single `VA01 v5` header byte.
    #[inline]
    pub const fn to_byte(self) -> u8 {
        let p = (self.path_codec as u8) & 0x03;
        let b = ((self.block as u8) & 0x03) << 2;
        let q = (self.quant_shift & 0x0F) << 4;
        p | b | q
    }

    /// Unpacks a `VA01 v5` codec header byte with full validation.
    #[inline]
    pub const fn from_byte(byte: u8) -> Result<Self, IrError> {
        let path_codec = match byte & 0x03 {
            0 => PathCodec::RawF32,
            1 => PathCodec::QPathIntra,
            2 => PathCodec::QPathGop1Hop,
            _ => PathCodec::QPathGopChain,
        };
        let block = match (byte >> 2) & 0x03 {
            0 => BlockCompression::None,
            1 => BlockCompression::Lz4,
            _ => return Err(IrError::InvalidTag("block_compression", byte)),
        };
        let quant_shift = (byte >> 4) & 0x0F;
        if quant_shift > 8 {
            return Err(IrError::InvalidTag("quant_shift", quant_shift));
        }
        Ok(Self {
            path_codec,
            block,
            quant_shift,
        })
    }

    /// Returns `true` when streaming this codec requires a fixed scratch buffer (`StreamScratch`).
    #[inline]
    pub const fn requires_stream_scratch(self) -> bool {
        matches!(self.path_codec, PathCodec::QPathGopChain) || matches!(self.block, BlockCompression::Lz4)
    }

    /// Short human-readable label identifying the codec scheme.
    #[inline]
    pub const fn label(self) -> &'static str {
        match (self.path_codec, self.block) {
            (PathCodec::RawF32, BlockCompression::None) => "raw-f32",
            (PathCodec::RawF32, BlockCompression::Lz4) => "raw-f32+lz4",
            (PathCodec::QPathIntra, BlockCompression::None) => "qpath-intra",
            (PathCodec::QPathIntra, BlockCompression::Lz4) => "qpath-intra+lz4",
            (PathCodec::QPathGop1Hop, BlockCompression::None) => "gop-1hop",
            (PathCodec::QPathGop1Hop, BlockCompression::Lz4) => "gop-1hop+lz4",
            (PathCodec::QPathGopChain, BlockCompression::None) => "gop-chain",
            (PathCodec::QPathGopChain, BlockCompression::Lz4) => "gop-chain+lz4",
        }
    }
}

/// Control-character placeholder (`U+0001`, forbidden in XML 1.0) emitted by `vecanim-compiler`
/// into `IrPayload::BakedFrames` templates at every verified color-substitution site.
pub const BAKED_COLOR_SLOT: char = '\x01';

/// Maximum number of nodes, gradients, clip paths, or masks in a single `VA01` scene.
pub const MAX_NODES: usize = 65_536;
/// Maximum number of path commands in a single geometry or morph keyframe.
pub const MAX_CMDS: usize = 262_144;
/// Maximum number of animation tracks or static overrides in a single `VA01` scene.
pub const MAX_TRACKS: usize = 16_384;
/// Maximum number of keyframes in a single animation track.
pub const MAX_KEYFRAMES: usize = 4_096;
/// Maximum number of baked animation frames in a single `VA01` payload.
pub const MAX_FRAMES: usize = 2_048;
/// Maximum number of stops in a single gradient.
pub const MAX_STOPS: usize = 1_024;
/// Maximum number of shape items in a single clip path.
pub const MAX_CLIP_ITEMS: usize = 4_096;
/// Maximum number of dash entries in a stroke dasharray or `FloatList` keyframe.
pub const MAX_DASHES: usize = 1_024;
/// Maximum element nesting depth emitted by the compiler into `IrPayload::Vector`.
pub const MAX_TREE_DEPTH: u8 = 64;
/// Maximum byte length of any embedded SVG string inside `IrPayload::BakedFrames`.
pub const MAX_STRING_BYTES: usize = 4 * 1024 * 1024;

/// Capability and metadata bitflags precomputed at AOT compile time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AssetFlags(pub u16);

impl AssetFlags {
    /// Asset accepts adaptive color tinting (`currentColor` or normalized monochrome).
    pub const SUPPORTS_COLOR: u16 = 1 << 0;
    /// Every visible paint in the asset inherits `currentColor`.
    pub const PURE_CURRENT_COLOR: u16 = 1 << 1;
    /// Every visible paint in the asset is opaque white (needs dark preview swatch).
    pub const WHITE_ONLY: u16 = 1 << 2;
    /// Asset uses `<mask>`, `<filter>`, `<pattern>`, `<image>`, `<text>`, or Lottie mattes.
    pub const NEEDS_RASTER: u16 = 1 << 3;
    /// Asset carries animation tracks or baked animation frames.
    pub const ANIMATED: u16 = 1 << 4;
    /// Asset's default animation loops continuously.
    pub const LOOPS: u16 = 1 << 5;
    /// Asset is covered by a no-derivatives (`*-ND-*`) license.
    pub const NO_DERIVATIVES: u16 = 1 << 6;
    /// Asset has at least one stroked shape whose `stroke-width` can be adjusted.
    pub const HAS_STROKE_WIDTH: u16 = 1 << 7;
    /// Asset mixes `currentColor` with fixed chromatic paints.
    pub const MIXED_CURRENT_COLOR: u16 = 1 << 8;
    /// `BakedFrames` templates were pre-processed by `vecanim-compiler` with `BAKED_COLOR_SLOT`
    /// markers, so frames without a slot have no recolorable site or are protected by `Blocked`.
    pub const BAKED_COLOR_SLOTS: u16 = 1 << 9;
    /// Asset carries a rigged 2D interactive puppet (`IrPayload::Rigged`, payload tag `2`).
    pub const RIGGED: u16 = 1 << 10;

    /// Returns `true` when all bits in `mask` are set.
    #[inline]
    pub const fn contains(self, mask: u16) -> bool {
        (self.0 & mask) == mask
    }

    /// Sets the bits in `mask`.
    #[inline]
    pub fn insert(&mut self, mask: u16) {
        self.0 |= mask;
    }

    /// Clears the bits in `mask`.
    #[inline]
    pub fn remove(&mut self, mask: u16) {
        self.0 &= !mask;
    }
}

/// Precomputed animation playback header stored in a `VA01` asset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IrAnimHeader {
    /// Playback mode and recommended frame count.
    pub spec: AnimationSpec,
    /// Steady-state offset in milliseconds for looping animations with staggered entry.
    pub loop_steady_offset_ms: u32,
    /// Representative resting pose anchor.
    pub rest_anchor: RestAnchor,
    /// Symmetrical viewBox bleed fraction needed to prevent clipping during transforms.
    pub bleed_fraction: f32,
}

impl IrAnimHeader {
    /// Maps frame index `idx` within `0..frame_count` to its integer-millisecond timestamp.
    pub fn sample_time_ms_for_frame(&self, idx: usize, frame_count: usize) -> u32 {
        let n = frame_count.max(2);
        let i = idx.min(n - 1);
        let scale_round = |dur: u64, num: usize, denom: usize| -> u64 {
            let d = u128::from(denom as u64);
            ((u128::from(dur) * u128::from(num as u64) + d / 2) / d).min(u128::from(u64::MAX)) as u64
        };
        match self.spec.mode {
            PlaybackMode::IntroLoop {
                intro_ms,
                loop_ms,
                intro_frames,
            } => {
                let intro_dur = u64::from(secs_to_ms_round((f64::from(intro_ms) / 1000.0).max(0.0)));
                let loop_dur = u64::from(secs_to_ms_round((f64::from(loop_ms) / 1000.0).max(0.0)));
                if intro_frames == 0 {
                    let base = u64::from(self.loop_steady_offset_ms).max(intro_dur);
                    base.saturating_add(scale_round(loop_dur, i, n))
                        .min(u64::from(u32::MAX)) as u32
                } else {
                    let intro_n = intro_frames.clamp(1, n - 1);
                    let loop_n = (n - intro_n).max(1);
                    if i < intro_n {
                        scale_round(intro_dur, i, intro_n).min(u64::from(u32::MAX)) as u32
                    } else {
                        let base = u64::from(self.loop_steady_offset_ms).max(intro_dur);
                        base.saturating_add(scale_round(loop_dur, i - intro_n, loop_n))
                            .min(u64::from(u32::MAX)) as u32
                    }
                }
            },
            PlaybackMode::Phased {
                forward_ms,
                reverse_ms,
                forward_count,
            } => {
                let fwd_n = forward_count.clamp(1, n);
                let rev_n = n - fwd_n;
                let fwd_dur = u64::from(secs_to_ms_round((f64::from(forward_ms) / 1000.0).max(0.0)));
                let rev_dur = u64::from(secs_to_ms_round((f64::from(reverse_ms) / 1000.0).max(0.0)));
                if rev_n == 0 {
                    scale_round(fwd_dur, i, n - 1).min(u64::from(u32::MAX)) as u32
                } else {
                    let fwd_last = fwd_n - 1;
                    if i <= fwd_last {
                        if fwd_last == 0 {
                            0
                        } else {
                            scale_round(fwd_dur, i, fwd_last).min(u64::from(u32::MAX)) as u32
                        }
                    } else {
                        let base = if fwd_last == 0 { 0 } else { fwd_dur };
                        base.saturating_add(scale_round(rev_dur, i - fwd_last, rev_n))
                            .min(u64::from(u32::MAX)) as u32
                    }
                }
            },
            PlaybackMode::Loop { duration_ms } => {
                let dur = u64::from(secs_to_ms_round(f64::from(duration_ms) / 1000.0)).max(1);
                u64::from(self.loop_steady_offset_ms)
                    .saturating_add(scale_round(dur, i, n))
                    .min(u64::from(u32::MAX)) as u32
            },
            _ => {
                let dur = u64::from(secs_to_ms_round(f64::from(self.spec.duration_ms()) / 1000.0)).max(1);
                scale_round(dur, i, n - 1).min(u64::from(u32::MAX)) as u32
            },
        }
    }

    /// Maps frame index `idx` within `0..frame_count` to its animation timestamp in seconds.
    #[inline]
    pub fn sample_time_for_frame(&self, idx: usize, frame_count: usize) -> f32 {
        self.sample_time_ms_for_frame(idx, frame_count) as f32 / 1000.0
    }
}

/// Colour value in IR: either live `currentColor` or packed `0xRRGGBBAA`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IrColor {
    /// Dynamically bound to caller's tint color at render time.
    CurrentColor,
    /// Fixed sRGB + alpha packed as `0xRRGGBBAA`.
    Rgba(u32),
}

impl IrColor {
    /// Packs sRGB + alpha bytes into [`IrColor::Rgba`].
    #[inline]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self::Rgba(((r as u32) << 24) | ((g as u32) << 16) | ((b as u32) << 8) | (a as u32))
    }

    /// Resolves to `[r, g, b, a]` bytes, substituting `current` when [`Self::CurrentColor`].
    #[inline]
    pub const fn resolve(self, current: [u8; 4]) -> [u8; 4] {
        match self {
            Self::CurrentColor => current,
            Self::Rgba(v) => [
                ((v >> 24) & 0xff) as u8,
                ((v >> 16) & 0xff) as u8,
                ((v >> 8) & 0xff) as u8,
                (v & 0xff) as u8,
            ],
        }
    }
}

/// Gradient spread behaviour outside `0..=1`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IrSpreadMethod {
    /// Clamp to end stops.
    #[default]
    Pad,
    /// Mirror gradient beyond endpoints.
    Reflect,
    /// Tile gradient beyond endpoints.
    Repeat,
}

/// One colour stop inside an `IrGradient`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IrGradientStop {
    /// Stop offset in `0.0..=1.0`.
    pub offset: f32,
    /// Stop colour (`CurrentColor` or fixed RGBA).
    pub color: IrColor,
    /// Stop opacity in `0.0..=1.0`.
    pub opacity: f32,
}

/// Linear or radial gradient geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IrGradientKind {
    /// Linear gradient from `(x1, y1)` to `(x2, y2)`.
    Linear {
        /// Start X coordinate.
        x1: f32,
        /// Start Y coordinate.
        y1: f32,
        /// End X coordinate.
        x2: f32,
        /// End Y coordinate.
        y2: f32,
    },
    /// Radial gradient centred at `(cx, cy)` with radius `r` and focal point `(fx, fy)`.
    Radial {
        /// Centre X coordinate.
        cx: f32,
        /// Centre Y coordinate.
        cy: f32,
        /// Radius.
        r: f32,
        /// Focal X coordinate.
        fx: f32,
        /// Focal Y coordinate.
        fy: f32,
    },
}

/// Fill or stroke paint binding on a shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IrPaint {
    /// No paint (`none`).
    #[default]
    None,
    /// Solid colour (`CurrentColor` or fixed RGBA).
    Solid(IrColor),
    /// Index into the scene's gradients table.
    Gradient(u16),
}

/// Stroke line cap style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IrLineCap {
    /// Flat cap flush with endpoint.
    #[default]
    Butt,
    /// Semicircular cap.
    Round,
    /// Half-width projecting square cap.
    Square,
}

/// Stroke line join style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IrLineJoin {
    /// Sharp miter join (clipped by `stroke_miterlimit`).
    #[default]
    Miter,
    /// Circular arc join.
    Round,
    /// Flat bevel join.
    Bevel,
}

/// Canonical absolute path command (all arcs lowered to cubics at compile time).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IrPathCmd {
    /// `M x y`.
    MoveTo(f32, f32),
    /// `L x y`.
    LineTo(f32, f32),
    /// `Q x1 y1 x y`.
    QuadTo(f32, f32, f32, f32),
    /// `C x1 y1 x2 y2 x y`.
    CubicTo(f32, f32, f32, f32, f32, f32),
    /// `Z`.
    Close,
}

/// Track playback direction (CSS `animation-direction` / SMIL).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IrDirection {
    /// Forward (`0 -> 1`).
    #[default]
    Normal,
    /// Reverse (`1 -> 0`).
    Reverse,
    /// Alternating forward/reverse on even/odd cycles.
    Alternate,
    /// Alternating reverse/forward on even/odd cycles.
    AlternateReverse,
}

/// Step-function jump position (CSS `steps(n, pos)`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub enum IrStepPos {
    /// `jump-start` / `start`.
    JumpStart,
    /// `jump-end` / `end`.
    #[default]
    JumpEnd,
    /// `jump-both`.
    JumpBoth,
    /// `jump-none`.
    JumpNone,
}

/// Per-keyframe-segment interpolation easing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum IrSegEasing {
    /// Linear interpolation.
    #[default]
    Linear,
    /// Cubic Bézier `(x1, y1, x2, y2)`.
    CubicBezier([f32; 4]),
    /// Step function `(count, position)`.
    Steps(u32, IrStepPos),
    /// Step hold (no interpolation; snaps at next keyframe).
    Discrete,
}

impl IrSegEasing {
    /// Evaluates this easing function on integer-millisecond offset `dt_ms` within `span_ms`.
    ///
    /// Uses pure integer `u64` division for `Steps` so rational step boundaries are exact.
    pub fn evaluate_ms(self, dt_ms: u32, span_ms: u32) -> f32 {
        self.evaluate_ms_with_before(dt_ms, span_ms, false)
    }

    /// Evaluates this easing function on integer millisecond offset `dt_ms` within `span_ms`,
    /// applying the CSS Easing / Web Animations `before` flag at exact step boundaries.
    pub(crate) fn evaluate_ms_with_before(self, dt_ms: u32, span_ms: u32, before: bool) -> f32 {
        if span_ms == 0 {
            return match self {
                Self::Discrete => 0.0,
                _ => self.evaluate(0.0),
            };
        }
        let dt = dt_ms.min(span_ms);
        match self {
            Self::Linear => {
                if dt == 0 {
                    0.0
                } else if dt == span_ms {
                    1.0
                } else {
                    (f64::from(dt) / f64::from(span_ms)) as f32
                }
            },
            Self::Discrete => {
                if dt >= span_ms {
                    1.0
                } else {
                    0.0
                }
            },
            Self::CubicBezier([x1, y1, x2, y2]) => {
                crate::timing::solve_cubic_bezier_f64(f64::from(dt) / f64::from(span_ms), x1, y1, x2, y2)
            },
            Self::Steps(count, pos) => {
                let n = u64::from(count.max(1));
                let span = u64::from(span_ms);
                let prod = u64::from(dt) * n;
                let mut step_i = if dt >= span_ms {
                    n as i64
                } else {
                    (prod / span) as i64
                };
                if before && prod.is_multiple_of(span) {
                    step_i -= 1;
                }
                let n_f = n as f64;
                let out = match pos {
                    IrStepPos::JumpStart => ((step_i + 1).clamp(0, n as i64) as f64) / n_f,
                    IrStepPos::JumpEnd => (step_i.clamp(0, n as i64) as f64) / n_f,
                    IrStepPos::JumpBoth => ((step_i + 1).clamp(0, (n + 1) as i64) as f64) / (n_f + 1.0),
                    IrStepPos::JumpNone => {
                        if count <= 1 {
                            0.0
                        } else {
                            (step_i.clamp(0, (n - 1) as i64) as f64) / (n_f - 1.0)
                        }
                    },
                };
                out as f32
            },
        }
    }

    /// Evaluates this easing function on `t` in `0.0..=1.0`.
    pub fn evaluate(self, t: f32) -> f32 {
        self.evaluate_ratio_f64(f64::from(t).clamp(0.0, 1.0), 1.0)
    }

    /// Evaluates this easing function on `f64` local progress `t` in `0.0..=1.0`.
    pub fn evaluate_f64(self, t: f64) -> f32 {
        self.evaluate_ratio_f64(t.clamp(0.0, 1.0), 1.0)
    }

    /// Evaluates this easing function on the rational local progress `num / span` in `f64`,
    /// multiplying by step count before dividing for `Steps` so exact boundaries (`k / n`) never
    /// under-floor due to intermediate division rounding.
    pub fn evaluate_ratio_f64(self, num: f64, span: f64) -> f32 {
        let valid_span = span > 0.0 && span.is_finite() && num.is_finite();
        let t = if valid_span {
            let r = num / span;
            if r.is_finite() { r.clamp(0.0, 1.0) } else { 0.0 }
        } else {
            0.0
        };
        match self {
            Self::Linear => t as f32,
            Self::Discrete => {
                if t >= 1.0 {
                    1.0
                } else {
                    0.0
                }
            },
            Self::CubicBezier([x1, y1, x2, y2]) => crate::timing::solve_cubic_bezier_f64(t, x1, y1, x2, y2),
            Self::Steps(count, pos) => {
                let n = f64::from(count.max(1));
                let clamped_num = if valid_span { num.clamp(0.0, span) } else { 0.0 };
                let scaled = if valid_span {
                    if clamped_num >= span {
                        n
                    } else {
                        let prod = clamped_num * n;
                        let div_first = (clamped_num / span) * n;
                        let mul_first = if prod.is_finite() { prod / span } else { div_first };
                        let ratio = div_first.max(mul_first);
                        if ratio.is_finite() {
                            ratio.min(n.next_down())
                        } else {
                            0.0
                        }
                    }
                } else {
                    0.0
                };
                let mut step = libm::floor(scaled);
                if valid_span && clamped_num < span {
                    let ab_hi = clamped_num * n;
                    let ab_lo = libm::fma(clamped_num, n, -ab_hi);
                    if ab_hi.is_finite() {
                        if step + 1.0 < n {
                            let next_k = step + 1.0;
                            let cd_hi = next_k * span;
                            let cd_lo = libm::fma(next_k, span, -cd_hi);
                            if cd_hi.is_finite() && (ab_hi > cd_hi || (ab_hi == cd_hi && ab_lo >= cd_lo)) {
                                step = next_k;
                            }
                        } else if step > 0.0 {
                            let cd_hi = step * span;
                            let cd_lo = libm::fma(step, span, -cd_hi);
                            if cd_hi.is_finite() && (ab_hi < cd_hi || (ab_hi == cd_hi && ab_lo < cd_lo)) {
                                step -= 1.0;
                            }
                        }
                    }
                }
                let out = match pos {
                    IrStepPos::JumpStart => ((step + 1.0).min(n)) / n,
                    IrStepPos::JumpEnd => step / n,
                    IrStepPos::JumpBoth => ((step + 1.0).min(n + 1.0)) / (n + 1.0),
                    IrStepPos::JumpNone => {
                        if count <= 1 {
                            0.0
                        } else {
                            (step.min(n - 1.0)) / (n - 1.0)
                        }
                    },
                };
                out as f32
            },
        }
    }
}

/// Affine transform operation animated by a transform track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IrTransformOp {
    /// `translate(tx, ty)` (`Vec2`).
    Translate,
    /// `rotate(deg, cx, cy)` (`Scalar` or `Vec3`: `[deg, cx, cy]`).
    Rotate,
    /// `scale(sx, sy)` (`Vec2`).
    Scale,
    /// `skewX(deg)` (`Scalar`).
    SkewX,
    /// `skewY(deg)` (`Scalar`).
    SkewY,
    /// Full 2D affine matrix `[a, b, c, d, e, f]` (`Mat6`).
    Matrix,
}

/// Target property channel mutated by an animation track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IrChannel {
    /// Node opacity (`Scalar`).
    Opacity,
    /// Shape fill opacity (`Scalar`).
    FillOpacity,
    /// Shape stroke opacity (`Scalar`).
    StrokeOpacity,
    /// Shape stroke dashoffset (`Scalar`).
    StrokeDashoffset,
    /// Shape stroke width (`Scalar`).
    StrokeWidth,
    /// Node visibility (`Bool` via `Scalar` >= 0.5).
    Visibility,
    /// Shape stroke dasharray (`FloatList`).
    StrokeDasharray,
    /// Shape fill colour (`Color`).
    FillColor,
    /// Shape stroke colour (`Color`).
    StrokeColor,
    /// Node transform operation with pre-resolved `origin` and `additive` flag.
    Transform {
        /// Transform kind.
        op: IrTransformOp,
        /// Pre-resolved transform-origin in user space `(ox, oy)`.
        origin: [f32; 2],
        /// `true` to compose onto existing transform, `false` to replace base transform.
        additive: bool,
    },
    /// Path morph (`PathCmds`; all keyframes share identical command tags).
    PathMorph,
    /// Animated `rect.x` (`Scalar`).
    RectX,
    /// Animated `rect.y` (`Scalar`).
    RectY,
    /// Animated `rect.w` (`Scalar`).
    RectW,
    /// Animated `rect.h` (`Scalar`).
    RectH,
    /// Animated `rect.rx` (`Scalar`).
    RectRx,
    /// Animated `rect.ry` (`Scalar`).
    RectRy,
    /// Animated `circle.cx` (`Scalar`).
    CircleCx,
    /// Animated `circle.cy` (`Scalar`).
    CircleCy,
    /// Animated `circle.r` (`Scalar`).
    CircleR,
    /// Animated `ellipse.cx` (`Scalar`).
    EllipseCx,
    /// Animated `ellipse.cy` (`Scalar`).
    EllipseCy,
    /// Animated `ellipse.rx` (`Scalar`).
    EllipseRx,
    /// Animated `ellipse.ry` (`Scalar`).
    EllipseRy,
    /// Animated `line.x1` (`Scalar`).
    LineX1,
    /// Animated `line.y1` (`Scalar`).
    LineY1,
    /// Animated `line.x2` (`Scalar`).
    LineX2,
    /// Animated `line.y2` (`Scalar`).
    LineY2,
    /// Animated root `viewBox` (`Vec4`).
    ViewBox,
}

/// Integer-millisecond track timing (1ms resolution, zero floating-point boundary drift).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IrTrackTiming {
    /// Start offset in signed milliseconds (supports negative CSS `animation-delay` / SMIL `begin`).
    pub begin_ms: i32,
    /// Single-cycle duration in milliseconds (`0` for instant hold/set).
    pub dur_ms: u32,
    /// Optional outer cycle restart period in milliseconds (`None` if non-cyclic).
    pub cycle_period_ms: Option<u32>,
    /// Total active duration in milliseconds (`None` for infinite repeat; `Some(d)` for finite
    /// integer or fractional repeats, e.g. `round(dur * repeat_count)`).
    pub active_dur_ms: Option<u32>,
    /// Whether final value holds after active duration ends (`fill="freeze"` / `forwards`).
    pub fill_forwards: bool,
    /// Whether initial keyframe applies before `begin_ms` (`backwards` / `both`).
    pub fill_backwards: bool,
    /// When `true`, the active interval is half-open on the left and closed on the right
    /// `(begin_ms, end_ms]` (used for time-reversed Lottie layer visibility).
    pub open_start_closed_end: bool,
    /// Playback direction.
    pub direction: IrDirection,
}

/// Errors returned while decoding or streaming a `VA01` binary payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IrError {
    /// Bytes did not start with `b"VA01"`.
    InvalidMagic,
    /// Schema version is unsupported.
    UnsupportedVersion(u8),
    /// Unexpected end of input buffer.
    UnexpectedEof,
    /// Invalid UTF-8 string inside payload.
    InvalidUtf8,
    /// Unknown discriminant tag.
    InvalidTag(&'static str, u8),
    /// Decoded count exceeded safety cap.
    LimitExceeded(&'static str),
    /// Invalid node child range or section span.
    InvalidRange,
    /// Payload requires `alloc` feature (e.g. `BakedFrames`).
    UnsupportedPayload,
    /// Stream codec (chained P-frames or LZ4 blocks) requires a caller-supplied scratch buffer.
    CodecRequiresScratch,
    /// Caller-supplied stream scratch buffer is too small for the active GOP or frame.
    ScratchTooSmall,
    /// Corrupted LZ4 compressed block.
    InvalidCompressedBlock,
}

impl fmt::Display for IrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => f.write_str("invalid VA01 magic header"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported VA01 version {v}"),
            Self::UnexpectedEof => f.write_str("unexpected end of VA01 payload"),
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 inside VA01 payload"),
            Self::InvalidTag(kind, tag) => write!(f, "invalid VA01 {kind} tag {tag}"),
            Self::LimitExceeded(kind) => write!(f, "VA01 {kind} count exceeds safety limit"),
            Self::InvalidRange => f.write_str("invalid VA01 range"),
            Self::UnsupportedPayload => f.write_str("VA01 payload requires alloc feature"),
            Self::CodecRequiresScratch => {
                f.write_str("VA01 codec requires a StreamScratch buffer for streaming")
            },
            Self::ScratchTooSmall => f.write_str("VA01 stream scratch buffer too small"),
            Self::InvalidCompressedBlock => f.write_str("invalid VA01 LZ4 compressed block"),
        }
    }
}

impl core::error::Error for IrError {}

/// Converts signed seconds to rounded signed integer milliseconds, saturating at `i32::MIN..=i32::MAX`.
#[inline]
pub fn secs_to_ms_round_i32(secs: f64) -> i32 {
    if !secs.is_finite() {
        return 0;
    }
    let ms = libm::round(secs * 1000.0);
    if ms >= f64::from(i32::MAX) {
        i32::MAX
    } else if ms <= f64::from(i32::MIN) {
        i32::MIN
    } else {
        ms as i32
    }
}

/// Converts non-negative seconds to rounded integer milliseconds, saturating at `u32::MAX`.
#[inline]
pub fn secs_to_ms_round(secs: f64) -> u32 {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    let ms = libm::round(secs * 1000.0);
    if ms >= f64::from(u32::MAX) {
        u32::MAX
    } else if ms <= 0.0 {
        0
    } else {
        ms as u32
    }
}

/// Converts non-negative seconds to ceiling integer milliseconds, saturating at `u32::MAX`.
#[inline]
pub fn secs_to_ms_ceil(secs: f64) -> u32 {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    let ms = libm::ceil(secs * 1000.0);
    if ms >= f64::from(u32::MAX) {
        u32::MAX
    } else if ms <= 0.0 {
        0
    } else {
        ms as u32
    }
}

/// Converts non-negative seconds to floor integer milliseconds, saturating at `u32::MAX`.
#[inline]
pub fn secs_to_ms_floor(secs: f64) -> u32 {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    let ms = libm::floor(secs * 1000.0);
    if ms >= f64::from(u32::MAX) {
        u32::MAX
    } else if ms <= 0.0 {
        0
    } else {
        ms as u32
    }
}

/// Evaluates the local cycle timestamp in `0..=timing.dur_ms` (integer milliseconds) at `time_ms`,
/// or `None` when the track is inactive.
pub fn eval_track_time(timing: IrTrackTiming, time_ms: u32) -> Option<u32> {
    eval_track_time_ext(timing, time_ms).map(|(ms, _)| ms)
}

/// Evaluates the local cycle timestamp and whether `time_ms` falls in the pre-start
/// `fill_backwards` delay window (`is_before_start = true`).
pub fn eval_track_time_ext(timing: IrTrackTiming, time_ms: u32) -> Option<(u32, bool)> {
    let t = i64::from(time_ms);
    let begin = i64::from(timing.begin_ms);
    let dur = u64::from(timing.dur_ms);

    let backwards_ms = || match timing.direction {
        IrDirection::Reverse | IrDirection::AlternateReverse => timing.dur_ms,
        IrDirection::Normal | IrDirection::Alternate => 0,
    };

    if dur == 0 {
        let reversed = matches!(timing.direction, IrDirection::Reverse | IrDirection::AlternateReverse);
        let before = if timing.open_start_closed_end {
            t <= begin
        } else {
            t < begin
        };
        if before {
            return timing.fill_backwards.then_some((0, !reversed));
        }
        let elapsed = (t - begin) as u64;
        let local_elapsed = match timing.cycle_period_ms {
            Some(p) if p > 0 => {
                let p64 = u64::from(p);
                if timing.open_start_closed_end {
                    let rem = elapsed % p64;
                    if rem == 0 { p64 } else { rem }
                } else {
                    elapsed % p64
                }
            },
            _ => elapsed,
        };
        let is_active = match timing.active_dur_ms {
            None => true,
            Some(0) => false,
            Some(active) => {
                if timing.open_start_closed_end {
                    local_elapsed <= u64::from(active)
                } else {
                    local_elapsed < u64::from(active)
                }
            },
        };
        if is_active {
            return Some((0, reversed));
        }
        return timing.fill_forwards.then_some((0, reversed));
    }

    if timing.active_dur_ms == Some(0) {
        let before = if timing.open_start_closed_end {
            t <= begin
        } else {
            t < begin
        };
        if before {
            return timing.fill_backwards.then(|| (backwards_ms(), true));
        }
        return timing.fill_forwards.then(|| (backwards_ms(), false));
    }

    let before_start = if timing.open_start_closed_end {
        t <= begin
    } else {
        t < begin
    };
    if before_start {
        return timing.fill_backwards.then(|| (backwards_ms(), true));
    }

    let elapsed = (t - begin) as u64;
    let local_elapsed = match timing.cycle_period_ms {
        Some(p) if p > 0 => {
            let p64 = u64::from(p);
            if timing.open_start_closed_end {
                let rem = elapsed % p64;
                if rem == 0 { p64 } else { rem }
            } else {
                elapsed % p64
            }
        },
        _ => elapsed,
    };

    let (cycle_idx, raw_ms, past_end) = if let Some(active) = timing.active_dur_ms {
        let active64 = u64::from(active);
        let past_end = if timing.open_start_closed_end {
            local_elapsed > active64
        } else {
            local_elapsed >= active64
        };
        if past_end {
            if !timing.fill_forwards {
                return None;
            }
            let rem = active64 % dur;
            if rem == 0 {
                ((active64 / dur) - 1, dur, true)
            } else {
                (active64 / dur, rem, true)
            }
        } else if timing.open_start_closed_end {
            let cycle = (local_elapsed - 1) / dur;
            let rem = local_elapsed - cycle * dur;
            (cycle, rem, false)
        } else {
            (local_elapsed / dur, local_elapsed % dur, false)
        }
    } else if timing.open_start_closed_end {
        let cycle = (local_elapsed - 1) / dur;
        let rem = local_elapsed - cycle * dur;
        (cycle, rem, false)
    } else {
        (local_elapsed / dur, local_elapsed % dur, false)
    };

    let reversed = match timing.direction {
        IrDirection::Normal => false,
        IrDirection::Reverse => true,
        IrDirection::Alternate => (cycle_idx & 1) != 0,
        IrDirection::AlternateReverse => (cycle_idx & 1) == 0,
    };
    let final_ms = if reversed { dur - raw_ms } else { raw_ms };
    let is_before = past_end && reversed;
    Some((final_ms as u32, is_before))
}

/// Linearly interpolates two `f32` values (preserving exact endpoints at `t == 0.0` and `t == 1.0`).
#[inline]
pub fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    if t == 0.0 {
        a
    } else if t == 1.0 {
        b
    } else {
        (f64::from(a) + (f64::from(b) - f64::from(a)) * f64::from(t)) as f32
    }
}

/// Linearly interpolates two concrete [`IrColor::Rgba`] values.
///
/// Dynamic [`IrColor::CurrentColor`] and [`IrColor::BakedSlot`] endpoints cannot be blended
/// before runtime tint resolution, so mixed dynamic pairs switch discretely at `t = 0.5`.
pub fn lerp_color(a: IrColor, b: IrColor, t: f32) -> IrColor {
    match (a, b) {
        (IrColor::Rgba(ca), IrColor::Rgba(cb)) => {
            let [ra, ga, ba, aa] = IrColor::Rgba(ca).resolve([0; 4]);
            let [rb, gb, bb, ab] = IrColor::Rgba(cb).resolve([0; 4]);
            if aa == 255 && ab == 255 {
                let ch =
                    |x: u8, y: u8| roundf(lerp_f32(f32::from(x), f32::from(y), t)).clamp(0.0, 255.0) as u8;
                return IrColor::rgba(ch(ra, rb), ch(ga, gb), ch(ba, bb), 255);
            }
            // CSS Color 4 / SVG premultiplied-alpha interpolation avoids bleeding RGB from
            // transparent endpoints (e.g. `rgba(255,0,0,0) -> rgba(0,0,255,1)` stays pure blue).
            let af = f32::from(aa) / 255.0;
            let bf = f32::from(ab) / 255.0;
            let out_a = lerp_f32(af, bf, t);
            let out_a_u8 = roundf(out_a * 255.0).clamp(0.0, 255.0) as u8;
            if out_a <= 1e-6 {
                return IrColor::rgba(0, 0, 0, 0);
            }
            let ch = |x: u8, y: u8| {
                let premul = lerp_f32(f32::from(x) * af, f32::from(y) * bf, t);
                roundf(premul / out_a).clamp(0.0, 255.0) as u8
            };
            IrColor::rgba(ch(ra, rb), ch(ga, gb), ch(ba, bb), out_a_u8)
        },
        _ => {
            if t >= 0.5 {
                b
            } else {
                a
            }
        },
    }
}

/// Evaluates an [`IrTransformOp`] with `origin` and scalar/vector payload into a 2D affine matrix.
pub fn eval_transform_parts(op: IrTransformOp, origin: [f32; 2], data: [f32; 6], len: u8) -> [f32; 6] {
    let [ox, oy] = origin;
    let around = |m: [f32; 6], cx: f32, cy: f32| -> [f32; 6] {
        if cx == 0.0 && cy == 0.0 {
            m
        } else {
            mul_affine(mul_affine([1.0, 0.0, 0.0, 1.0, cx, cy], m), [1.0, 0.0, 0.0, 1.0, -cx, -cy])
        }
    };
    match op {
        IrTransformOp::Translate => {
            let tx = data[0];
            let ty = if len >= 2 { data[1] } else { 0.0 };
            [1.0, 0.0, 0.0, 1.0, tx, ty]
        },
        IrTransformOp::Rotate => {
            let deg = data[0];
            let (cx, cy) = if len >= 3 { (data[1], data[2]) } else { (ox, oy) };
            let rad = deg.to_radians();
            let c = cosf(rad);
            let s = sinf(rad);
            around([c, s, -s, c, 0.0, 0.0], cx, cy)
        },
        IrTransformOp::Scale => {
            let sx = data[0];
            let sy = if len >= 2 { data[1] } else { sx };
            around([sx, 0.0, 0.0, sy, 0.0, 0.0], ox, oy)
        },
        IrTransformOp::SkewX => {
            let sh = tanf(data[0].to_radians());
            around([1.0, 0.0, sh, 1.0, 0.0, 0.0], ox, oy)
        },
        IrTransformOp::SkewY => {
            let sh = tanf(data[0].to_radians());
            around([1.0, sh, 0.0, 1.0, 0.0, 0.0], ox, oy)
        },
        IrTransformOp::Matrix => {
            if len >= 6 {
                around(data, ox, oy)
            } else {
                IDENTITY_TRANSFORM
            }
        },
    }
}
