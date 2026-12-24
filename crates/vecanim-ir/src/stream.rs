//! Zero-allocation `#![no_std]` Flash/ROM streaming reader for `VA01` payloads.

use core::ops::Range;

use crate::math::{IDENTITY_TRANSFORM, mul_affine};
use crate::qpath::{Gop1HopIter, GopTrackRef, StreamCodecScratch};
use crate::timing::{AnimationSpec, Easing, PlaybackMode, RestAnchor};
use crate::types::{
    AssetFlags, CodecConfig, IrAnimHeader, IrChannel, IrColor, IrDirection, IrError, IrGradientKind,
    IrGradientStop, IrLineCap, IrLineJoin, IrPaint, IrPathCmd, IrSegEasing, IrSpreadMethod, IrStepPos,
    IrTrackTiming, IrTransformOp, MAX_CLIP_ITEMS, MAX_CMDS, MAX_DASHES, MAX_KEYFRAMES, MAX_NODES, MAX_STOPS,
    MAX_TRACKS, MAX_TREE_DEPTH, PathCodec, VA01_MAGIC, VA01_MIN_VERSION, VA01_VERSION, eval_transform_parts,
    lerp_color, lerp_f32,
};

/// Low-level bounds-checked binary reader over a byte slice (shared by streaming and owned decoders).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Reader<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) pos: usize,
}

impl<'a> Reader<'a> {
    #[inline]
    pub(crate) const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    #[inline]
    pub(crate) fn remaining(&self) -> &'a [u8] {
        &self.bytes[self.pos..]
    }

    #[inline]
    pub(crate) fn sub_slice(&mut self, len: usize) -> Result<&'a [u8], IrError> {
        let end = self.pos.checked_add(len).ok_or(IrError::UnexpectedEof)?;
        if end > self.bytes.len() {
            return Err(IrError::UnexpectedEof);
        }
        let s = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    #[inline]
    pub(crate) fn fixed<const N: usize>(&mut self) -> Result<[u8; N], IrError> {
        let slice = self.sub_slice(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    #[inline]
    pub(crate) fn u8(&mut self) -> Result<u8, IrError> {
        Ok(self.fixed::<1>()?[0])
    }

    #[inline]
    pub(crate) fn bool(&mut self) -> Result<bool, IrError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            t => Err(IrError::InvalidTag("bool", t)),
        }
    }

    #[inline]
    pub(crate) fn u16(&mut self) -> Result<u16, IrError> {
        Ok(u16::from_le_bytes(self.fixed::<2>()?))
    }

    #[inline]
    pub(crate) fn u32(&mut self) -> Result<u32, IrError> {
        Ok(u32::from_le_bytes(self.fixed::<4>()?))
    }

    #[inline]
    pub(crate) fn f32(&mut self) -> Result<f32, IrError> {
        Ok(f32::from_le_bytes(self.fixed::<4>()?))
    }

    #[inline]
    pub(crate) fn f32_arr2(&mut self) -> Result<[f32; 2], IrError> {
        Ok([self.f32()?, self.f32()?])
    }

    #[inline]
    pub(crate) fn f32_arr4(&mut self) -> Result<[f32; 4], IrError> {
        Ok([self.f32()?, self.f32()?, self.f32()?, self.f32()?])
    }

    #[inline]
    pub(crate) fn f32_arr6(&mut self) -> Result<[f32; 6], IrError> {
        Ok([
            self.f32()?,
            self.f32()?,
            self.f32()?,
            self.f32()?,
            self.f32()?,
            self.f32()?,
        ])
    }

    pub(crate) fn opt_f32(&mut self) -> Result<Option<f32>, IrError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.f32()?)),
            t => Err(IrError::InvalidTag("opt_f32", t)),
        }
    }

    pub(crate) fn opt_var_u32(&mut self) -> Result<Option<u32>, IrError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.var_u32()?)),
            t => Err(IrError::InvalidTag("opt_var_u32", t)),
        }
    }

    pub(crate) fn opt_u16(&mut self) -> Result<Option<u16>, IrError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.u16()?)),
            t => Err(IrError::InvalidTag("opt_u16", t)),
        }
    }

    pub(crate) fn var_u32(&mut self) -> Result<u32, IrError> {
        let mut out: u32 = 0;
        let mut shift = 0u32;
        for _ in 0..5 {
            let b = self.u8()?;
            if shift == 28 && b > 0x0f {
                return Err(IrError::LimitExceeded("varint"));
            }
            out |= u32::from(b & 0x7f) << shift;
            if (b & 0x80) == 0 {
                return Ok(out);
            }
            shift += 7;
        }
        Err(IrError::LimitExceeded("varint"))
    }

    pub(crate) fn var_usize(&mut self, max: usize) -> Result<usize, IrError> {
        let v = self.var_u32()? as usize;
        if v > max {
            return Err(IrError::LimitExceeded("count"));
        }
        Ok(v)
    }

    pub(crate) fn range(&mut self, max_end: usize) -> Result<Range<u32>, IrError> {
        let start = self.var_u32()?;
        let end = self.var_u32()?;
        if start > end || (end as usize) > max_end {
            return Err(IrError::InvalidRange);
        }
        Ok(start..end)
    }

    pub(crate) fn section(&mut self) -> Result<&'a [u8], IrError> {
        let byte_len = self.var_u32()? as usize;
        self.sub_slice(byte_len)
    }
}

pub(crate) fn decode_easing(r: &mut Reader<'_>) -> Result<Easing, IrError> {
    match r.u8()? {
        0 => Ok(Easing::Linear),
        1 => Ok(Easing::EaseOutCubic),
        2 => {
            let [a, b, c, d] = r.f32_arr4()?;
            Ok(Easing::CubicBezier(a, b, c, d))
        },
        t => Err(IrError::InvalidTag("easing", t)),
    }
}

pub(crate) fn decode_opt_anim_header(r: &mut Reader<'_>) -> Result<Option<IrAnimHeader>, IrError> {
    match r.u8()? {
        0 => return Ok(None),
        1 => {},
        t => return Err(IrError::InvalidTag("anim_header", t)),
    }
    const MAX_ANIM_HINT_FRAMES: usize = 1_000_000;
    let frame_count = r.var_usize(MAX_ANIM_HINT_FRAMES)?;
    let mode = match r.u8()? {
        0 => PlaybackMode::Reversible {
            forward_ms: r.f32()?,
            reverse_ms: r.f32()?,
            forward_easing: decode_easing(r)?,
            reverse_easing: decode_easing(r)?,
        },
        1 => PlaybackMode::Phased {
            forward_ms: r.f32()?,
            reverse_ms: r.f32()?,
            forward_count: r.var_usize(MAX_ANIM_HINT_FRAMES)?,
        },
        2 => PlaybackMode::OneShot {
            duration_ms: r.f32()?,
            reset_on_end: r.bool()?,
        },
        3 => PlaybackMode::Loop {
            duration_ms: r.f32()?,
        },
        4 => PlaybackMode::IntroLoop {
            intro_ms: r.f32()?,
            loop_ms: r.f32()?,
            intro_frames: r.var_usize(MAX_ANIM_HINT_FRAMES)?,
        },
        t => return Err(IrError::InvalidTag("playback_mode", t)),
    };
    let loop_steady_offset_ms = r.var_u32()?;
    let rest_anchor = match r.u8()? {
        0 => RestAnchor::Start,
        1 => RestAnchor::End,
        2 => RestAnchor::LoopPhase(r.f32()?),
        t => return Err(IrError::InvalidTag("rest_anchor", t)),
    };
    let bleed_fraction = r.f32()?;
    Ok(Some(IrAnimHeader {
        spec: AnimationSpec::new(mode, frame_count),
        loop_steady_offset_ms,
        rest_anchor,
        bleed_fraction,
    }))
}

pub(crate) fn decode_color(r: &mut Reader<'_>) -> Result<IrColor, IrError> {
    match r.u8()? {
        0 => Ok(IrColor::CurrentColor),
        1 => Ok(IrColor::Rgba(r.u32()?)),
        t => Err(IrError::InvalidTag("color", t)),
    }
}

pub(crate) fn decode_paint(r: &mut Reader<'_>) -> Result<IrPaint, IrError> {
    match r.u8()? {
        0 => Ok(IrPaint::None),
        1 => Ok(IrPaint::Solid(decode_color(r)?)),
        2 => Ok(IrPaint::Gradient(r.u16()?)),
        t => Err(IrError::InvalidTag("paint", t)),
    }
}

pub(crate) fn decode_channel(r: &mut Reader<'_>) -> Result<IrChannel, IrError> {
    match r.u8()? {
        0 => Ok(IrChannel::Opacity),
        1 => Ok(IrChannel::FillOpacity),
        2 => Ok(IrChannel::StrokeOpacity),
        3 => Ok(IrChannel::StrokeDashoffset),
        4 => Ok(IrChannel::StrokeWidth),
        5 => Ok(IrChannel::Visibility),
        6 => Ok(IrChannel::StrokeDasharray),
        7 => Ok(IrChannel::FillColor),
        8 => Ok(IrChannel::StrokeColor),
        9 => {
            let op = match r.u8()? {
                0 => IrTransformOp::Translate,
                1 => IrTransformOp::Rotate,
                2 => IrTransformOp::Scale,
                3 => IrTransformOp::SkewX,
                4 => IrTransformOp::SkewY,
                5 => IrTransformOp::Matrix,
                t => return Err(IrError::InvalidTag("transform_op", t)),
            };
            let origin = r.f32_arr2()?;
            let additive = r.bool()?;
            Ok(IrChannel::Transform { op, origin, additive })
        },
        10 => Ok(IrChannel::PathMorph),
        11 => Ok(IrChannel::RectX),
        12 => Ok(IrChannel::RectY),
        13 => Ok(IrChannel::RectW),
        14 => Ok(IrChannel::RectH),
        15 => Ok(IrChannel::RectRx),
        16 => Ok(IrChannel::RectRy),
        17 => Ok(IrChannel::CircleCx),
        18 => Ok(IrChannel::CircleCy),
        19 => Ok(IrChannel::CircleR),
        20 => Ok(IrChannel::EllipseCx),
        21 => Ok(IrChannel::EllipseCy),
        22 => Ok(IrChannel::EllipseRx),
        23 => Ok(IrChannel::EllipseRy),
        24 => Ok(IrChannel::LineX1),
        25 => Ok(IrChannel::LineY1),
        26 => Ok(IrChannel::LineX2),
        27 => Ok(IrChannel::LineY2),
        28 => Ok(IrChannel::ViewBox),
        t => Err(IrError::InvalidTag("channel", t)),
    }
}

pub(crate) fn decode_seg_easing(r: &mut Reader<'_>) -> Result<IrSegEasing, IrError> {
    match r.u8()? {
        0 => Ok(IrSegEasing::Linear),
        1 => Ok(IrSegEasing::CubicBezier(r.f32_arr4()?)),
        2 => {
            let cnt = r.var_u32()?;
            let pos = match r.u8()? {
                0 => IrStepPos::JumpStart,
                1 => IrStepPos::JumpEnd,
                2 => IrStepPos::JumpBoth,
                3 => IrStepPos::JumpNone,
                t => return Err(IrError::InvalidTag("step_pos", t)),
            };
            Ok(IrSegEasing::Steps(cnt, pos))
        },
        3 => Ok(IrSegEasing::Discrete),
        t => Err(IrError::InvalidTag("seg_easing", t)),
    }
}

pub(crate) fn decode_track_timing(r: &mut Reader<'_>) -> Result<IrTrackTiming, IrError> {
    let flags = r.u8()?;
    if (flags & 0x80) != 0 {
        return Err(IrError::InvalidTag("track_timing_flags", flags));
    }
    let direction = match flags & 0x03 {
        0 => IrDirection::Normal,
        1 => IrDirection::Reverse,
        2 => IrDirection::Alternate,
        _ => IrDirection::AlternateReverse,
    };
    let fill_forwards = (flags & 0x04) != 0;
    let fill_backwards = (flags & 0x08) != 0;
    let open_start_closed_end = (flags & 0x10) != 0;
    let has_cycle_period = (flags & 0x20) != 0;
    let has_active_dur = (flags & 0x40) != 0;
    let zz_begin = r.var_u32()?;
    let begin_ms = ((zz_begin >> 1) as i32) ^ -((zz_begin & 1) as i32);
    let dur_ms = r.var_u32()?;
    let cycle_period_ms = if has_cycle_period {
        Some(r.var_u32()?)
    } else {
        None
    };
    let active_dur_ms = if has_active_dur { Some(r.var_u32()?) } else { None };
    Ok(IrTrackTiming {
        begin_ms,
        dur_ms,
        cycle_period_ms,
        active_dur_ms,
        fill_forwards,
        fill_backwards,
        open_start_closed_end,
        direction,
    })
}

pub(crate) fn decode_path_cmd(r: &mut Reader<'_>) -> Result<IrPathCmd, IrError> {
    match r.u8()? {
        0 => Ok(IrPathCmd::MoveTo(r.f32()?, r.f32()?)),
        1 => Ok(IrPathCmd::LineTo(r.f32()?, r.f32()?)),
        2 => Ok(IrPathCmd::QuadTo(r.f32()?, r.f32()?, r.f32()?, r.f32()?)),
        3 => Ok(IrPathCmd::CubicTo(r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?)),
        4 => Ok(IrPathCmd::Close),
        t => Err(IrError::InvalidTag("path_cmd", t)),
    }
}

fn skip_path_cmds<'a>(r: &mut Reader<'a>) -> Result<(usize, &'a [u8]), IrError> {
    let count = r.var_usize(MAX_CMDS)?;
    let start = r.pos;
    for _ in 0..count {
        let extra = match r.u8()? {
            0 | 1 => 8,
            2 => 16,
            3 => 24,
            4 => 0,
            t => return Err(IrError::InvalidTag("path_cmd", t)),
        };
        let _ = r.sub_slice(extra)?;
    }
    Ok((count, &r.bytes[start..r.pos]))
}

/// Zero-allocation parsed reference to a `VA01` vector asset residing in `&[u8]` (e.g. Flash/ROM).
#[derive(Clone, Debug)]
pub struct AssetRef<'a> {
    /// Binary schema version declared in header byte 4 (`4` or `5`).
    pub version: u8,
    /// Codec configuration declared in header byte 5 (`CodecConfig::RAW` for v4 assets).
    pub codec: CodecConfig,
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
    /// Zero-allocation scene reference.
    pub scene: SceneRef<'a>,
}

/// Zero-allocation header metadata parsed from the uncompressed prefix of any `VA01` file.
#[derive(Clone, Copy, Debug)]
pub struct AssetHeaderInfo {
    /// Binary schema version (`4` or `5`).
    pub version: u8,
    /// Codec configuration (`CodecConfig::RAW` for v4 assets).
    pub codec: CodecConfig,
    /// Capability flags bitmask.
    pub flags: AssetFlags,
    /// Authored viewBox `[x, y, width, height]`.
    pub view_box: [f32; 4],
    /// Optional authored width in user units.
    pub width: Option<f32>,
    /// Optional authored height in user units.
    pub height: Option<f32>,
    /// Optional animation playback specification.
    pub anim: Option<IrAnimHeader>,
    /// Payload tag (`0` = Vector, `1` = BakedFrames, `2` = Rigged).
    pub payload_tag: u8,
}

impl<'a> AssetRef<'a> {
    /// Returns `true` when `bytes` starts with the `VA01` magic header.
    #[inline]
    pub fn is_va01(bytes: &[u8]) -> bool {
        bytes.len() >= 5 && bytes[..4] == VA01_MAGIC
    }

    /// Parses only the uncompressed `VA01` header prefix without allocating, succeeding for all
    /// payload types (`Vector`, `BakedFrames`, and `Rigged`).
    pub fn parse_header(bytes: &[u8]) -> Result<AssetHeaderInfo, IrError> {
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
        let payload_tag = r.u8()?;
        if payload_tag > 2 {
            return Err(IrError::InvalidTag("payload", payload_tag));
        }
        Ok(AssetHeaderInfo {
            version,
            codec,
            flags,
            view_box,
            width,
            height,
            anim,
            payload_tag,
        })
    }

    /// Parses a `VA01` binary asset (versions 4 and 5) in-place without allocating.
    ///
    /// Returns [`IrError::UnsupportedPayload`] for `BakedFrames` payloads (which require `alloc`).
    pub fn parse(bytes: &'a [u8]) -> Result<Self, IrError> {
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
        match r.u8()? {
            0 => {
                let scene = SceneRef::parse(&mut r, codec)?;
                if r.pos != r.bytes.len() {
                    return Err(IrError::InvalidTag("trailing", r.bytes[r.pos]));
                }
                Ok(Self {
                    version,
                    codec,
                    flags,
                    view_box,
                    width,
                    height,
                    anim,
                    scene,
                })
            },
            1 | 2 => Err(IrError::UnsupportedPayload),
            tag => Err(IrError::InvalidTag("payload", tag)),
        }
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

    /// Whether this asset is covered by a no-derivatives license.
    #[inline]
    pub const fn is_no_derivatives(&self) -> bool {
        self.flags.contains(AssetFlags::NO_DERIVATIVES)
    }

    /// Whether this asset is animated.
    #[inline]
    pub const fn is_animated(&self) -> bool {
        self.flags.contains(AssetFlags::ANIMATED)
    }
}

/// Zero-allocation reference to the binary sections of a compiled vector scene.
#[derive(Clone, Debug)]
pub struct SceneRef<'a> {
    codec: CodecConfig,
    gradients_count: usize,
    gradients_items: &'a [u8],
    clip_paths_count: usize,
    clip_paths_items: &'a [u8],
    nodes_count: usize,
    nodes_items: &'a [u8],
    masks_count: usize,
    masks_items: &'a [u8],
    /// Top-level root child node indices.
    pub root_children: Range<u32>,
    /// Representative static pose sample time in integer milliseconds (`None` for base pose).
    pub static_pose_time_ms: Option<u32>,
    static_overrides_count: usize,
    static_overrides_items: &'a [u8],
    tracks_count: usize,
    tracks_items: &'a [u8],
}

impl<'a> SceneRef<'a> {
    fn parse(r: &mut Reader<'a>, codec: CodecConfig) -> Result<Self, IrError> {
        let grad_sec = r.section()?;
        let mut gr = Reader::new(grad_sec);
        let gradients_count = gr.var_usize(MAX_NODES)?;
        let gradients_items = gr.remaining();

        let cp_sec = r.section()?;
        let mut cr = Reader::new(cp_sec);
        let clip_paths_count = cr.var_usize(MAX_NODES)?;
        let clip_paths_items = cr.remaining();

        let node_sec = r.section()?;
        let mut nr = Reader::new(node_sec);
        let nodes_count = nr.var_usize(MAX_NODES)?;
        let nodes_items = nr.remaining();

        let mask_sec = r.section()?;
        let mut mr = Reader::new(mask_sec);
        let masks_count = mr.var_usize(MAX_NODES)?;
        let masks_items = mr.remaining();

        let root_children = r.range(nodes_count)?;
        let static_pose_time_ms = r.opt_var_u32()?;

        let ov_sec = r.section()?;
        let mut ovr = Reader::new(ov_sec);
        let static_overrides_count = ovr.var_usize(MAX_TRACKS)?;
        let static_overrides_items = ovr.remaining();
        {
            let mut vr = Reader::new(static_overrides_items);
            for _ in 0..static_overrides_count {
                let target_node = vr.u32()?;
                let channel = decode_channel(&mut vr)?;
                if matches!(channel, IrChannel::ViewBox) {
                    if target_node != u32::MAX {
                        return Err(IrError::InvalidRange);
                    }
                } else if u64::from(target_node) >= nodes_count as u64 {
                    return Err(IrError::InvalidRange);
                }
                let _ = decode_stream_val(&mut vr)?;
            }
        }

        let tr_sec = r.section()?;
        let mut trr = Reader::new(tr_sec);
        let tracks_count = trr.var_usize(MAX_TRACKS)?;
        let tracks_items = trr.remaining();
        {
            let mut vr = Reader::new(tracks_items);
            for _ in 0..tracks_count {
                let target_node = vr.u32()?;
                let channel = decode_channel(&mut vr)?;
                if matches!(channel, IrChannel::ViewBox) {
                    if target_node != u32::MAX {
                        return Err(IrError::InvalidRange);
                    }
                } else if u64::from(target_node) >= nodes_count as u64 {
                    return Err(IrError::InvalidRange);
                }
                let timing = decode_track_timing(&mut vr)?;
                if codec.path_codec != PathCodec::RawF32 && matches!(channel, IrChannel::PathMorph) {
                    match vr.u8()? {
                        0 => {},
                        1 => {
                            let (_, consumed) = GopTrackRef::parse(vr.remaining(), codec, timing.dur_ms)?;
                            let _ = vr.sub_slice(consumed)?;
                            continue;
                        },
                        tag => return Err(IrError::InvalidTag("track_encoding", tag)),
                    }
                }
                let kf_count = vr.var_usize(MAX_KEYFRAMES)?;
                let mut acc_ms = 0u32;
                for _ in 0..kf_count {
                    let delta_ms = vr.var_u32()?;
                    acc_ms = acc_ms.checked_add(delta_ms).ok_or(IrError::InvalidRange)?;
                    if acc_ms > timing.dur_ms {
                        return Err(IrError::InvalidRange);
                    }
                    let _ = decode_seg_easing(&mut vr)?;
                    let _ = decode_stream_val(&mut vr)?;
                }
            }
        }

        Ok(Self {
            codec,
            gradients_count,
            gradients_items,
            clip_paths_count,
            clip_paths_items,
            nodes_count,
            nodes_items,
            masks_count,
            masks_items,
            root_children,
            static_pose_time_ms,
            static_overrides_count,
            static_overrides_items,
            tracks_count,
            tracks_items,
        })
    }

    /// Number of nodes in this scene.
    #[inline]
    pub const fn node_count(&self) -> usize {
        self.nodes_count
    }

    /// Number of gradients in this scene.
    #[inline]
    pub const fn gradient_count(&self) -> usize {
        self.gradients_count
    }

    /// Number of clip paths in this scene.
    #[inline]
    pub const fn clip_path_count(&self) -> usize {
        self.clip_paths_count
    }

    /// Number of masks in this scene.
    #[inline]
    pub const fn mask_count(&self) -> usize {
        self.masks_count
    }

    /// Number of animation tracks in this scene.
    #[inline]
    pub const fn track_count(&self) -> usize {
        self.tracks_count
    }

    /// Reads node at `index` directly from the byte stream without allocating.
    pub fn read_node(&self, index: usize) -> Result<NodeRef<'a>, IrError> {
        if index >= self.nodes_count {
            return Err(IrError::InvalidRange);
        }
        let item = slice_length_prefixed_item(self.nodes_items, index)?;
        parse_node_ref(item, self.nodes_count)
    }

    /// Streams a contiguous `range` of nodes in a single forward pass without allocating.
    pub fn iter_nodes(&self, range: Range<u32>) -> Result<NodeRangeIter<'a>, IrError> {
        let start = range.start as usize;
        let end = range.end as usize;
        if start > end || end > self.nodes_count {
            return Err(IrError::InvalidRange);
        }
        let mut reader = Reader::new(self.nodes_items);
        for _ in 0..start {
            let item_len = reader.var_u32()? as usize;
            let _ = reader.sub_slice(item_len)?;
        }
        Ok(NodeRangeIter {
            reader,
            next_index: start,
            end_index: end,
            nodes_count: self.nodes_count,
        })
    }

    /// Reads gradient at `index` directly from the byte stream without allocating.
    pub fn read_gradient(&self, index: usize) -> Result<GradientRef<'a>, IrError> {
        if index >= self.gradients_count {
            return Err(IrError::InvalidRange);
        }
        let item = slice_length_prefixed_item(self.gradients_items, index)?;
        parse_gradient_ref(item)
    }

    /// Reads clip path at `index` directly from the byte stream without allocating.
    pub fn read_clip_path(&self, index: usize) -> Result<ClipPathRef<'a>, IrError> {
        if index >= self.clip_paths_count {
            return Err(IrError::InvalidRange);
        }
        let item = slice_length_prefixed_item(self.clip_paths_items, index)?;
        parse_clip_path_ref(item)
    }

    /// Reads mask at `index` directly from the byte stream without allocating.
    pub fn read_mask(&self, index: usize) -> Result<MaskRef, IrError> {
        if index >= self.masks_count {
            return Err(IrError::InvalidRange);
        }
        let item = slice_length_prefixed_item(self.masks_items, index)?;
        parse_mask_ref(item, self.nodes_count)
    }

    /// Evaluates static pose overrides or animated tracks at `time_ms` into a caller-provided
    /// slice of [`NodeOverride`] slots (`overrides.len()` can be smaller than `node_count()`,
    /// in which case nodes beyond `overrides.len()` keep their authored base attributes).
    ///
    /// Supports zero-RAM streaming for [`PathCodec::RawF32`], [`PathCodec::QPathIntra`], and
    /// [`PathCodec::QPathGop1Hop`] without LZ4. Returns [`IrError::CodecRequiresScratch`] for
    /// [`PathCodec::QPathGopChain`] or [`BlockCompression::Lz4`]; use
    /// [`Self::eval_overrides_into_with_scratch`] for those codecs.
    pub fn eval_overrides_into(
        &self,
        base_view_box: [f32; 4],
        time_ms: Option<u32>,
        overrides: &mut [NodeOverride<'a>],
    ) -> Result<[f32; 4], IrError> {
        self.eval_overrides_into_with_scratch(base_view_box, time_ms, overrides, None)
    }

    /// Evaluates static pose overrides or animated tracks at `time_ms` with an optional
    /// caller-owned [`StreamCodecScratch`] supporting all `VA01 v5` codecs (`QPathGopChain`,
    /// `BlockCompression::Lz4`, and zero-RAM modes) with zero heap allocations.
    pub fn eval_overrides_into_with_scratch<'s>(
        &self,
        base_view_box: [f32; 4],
        time_ms: Option<u32>,
        overrides: &mut [NodeOverride<'s>],
        mut scratch: Option<&'s mut StreamCodecScratch<'_>>,
    ) -> Result<[f32; 4], IrError>
    where
        'a: 's,
    {
        for slot in overrides.iter_mut() {
            *slot = NodeOverride::default();
        }
        let mut view_box = base_view_box;
        match time_ms {
            None => {
                if self.static_overrides_count > 0 {
                    let mut r = Reader::new(self.static_overrides_items);
                    for _ in 0..self.static_overrides_count {
                        let target_node = r.u32()?;
                        let channel = decode_channel(&mut r)?;
                        let val = decode_stream_val(&mut r)?;
                        apply_stream_override(overrides, &mut view_box, target_node, channel, val, None, 0.0);
                    }
                    return Ok(view_box);
                }
                if self.tracks_count > 0
                    && let Some(t_ms) = self.static_pose_time_ms
                {
                    return self.eval_overrides_into_with_scratch(
                        base_view_box,
                        Some(t_ms),
                        overrides,
                        scratch,
                    );
                }
                Ok(view_box)
            },
            Some(t_ms) => {
                if self.tracks_count == 0 {
                    return Ok(view_box);
                }
                if let Some(sc) = scratch.as_deref_mut() {
                    sc.begin_frame();
                }
                let mut r = Reader::new(self.tracks_items);
                for track_idx in 0..self.tracks_count {
                    let target_node = r.u32()?;
                    let channel = decode_channel(&mut r)?;
                    let timing = decode_track_timing(&mut r)?;
                    let local_eval = crate::types::eval_track_time_ext(timing, t_ms);

                    if self.codec.path_codec != PathCodec::RawF32 && matches!(channel, IrChannel::PathMorph) {
                        match r.u8()? {
                            0 => {},
                            1 => {
                                let (gop, consumed) = GopTrackRef::parse_fast(r.remaining())?;
                                let _ = r.sub_slice(consumed)?;
                                if let Some((lm, is_before_start)) = local_eval
                                    && let Some(slot) = overrides.get_mut(target_node as usize)
                                {
                                    if self.codec.requires_stream_scratch() {
                                        let sc =
                                            scratch.as_deref_mut().ok_or(IrError::CodecRequiresScratch)?;
                                        let span = gop.resolve_into_scratch(
                                            track_idx,
                                            lm,
                                            is_before_start,
                                            self.codec,
                                            sc,
                                        )?;
                                        slot.path_morph = None;
                                        slot.path_morph_span = Some(span);
                                    } else {
                                        let iter = gop.resolve_direct(lm, is_before_start, self.codec)?;
                                        slot.path_morph = Some(PathCmdIter::from_gop1hop(iter));
                                        slot.path_morph_span = None;
                                    }
                                }
                                continue;
                            },
                            tag => return Err(IrError::InvalidTag("track_encoding", tag)),
                        }
                    }

                    let kf_count = r.var_usize(MAX_KEYFRAMES)?;
                    let is_last_track = track_idx + 1 == self.tracks_count;

                    // Stream through delta-encoded keyframes in-place to locate the active segment.
                    let mut chosen: Option<(StreamVal<'a>, Option<StreamVal<'a>>, f32)> = None;
                    let mut prev: Option<(u32, IrSegEasing, StreamVal<'a>)> = None;
                    let mut acc_ms: u32 = 0;

                    for kf_idx in 0..kf_count {
                        let delta_ms = r.var_u32()?;
                        acc_ms = acc_ms.checked_add(delta_ms).ok_or(IrError::InvalidRange)?;
                        if acc_ms > timing.dur_ms {
                            return Err(IrError::InvalidRange);
                        }
                        let easing = decode_seg_easing(&mut r)?;
                        let val = decode_stream_val(&mut r)?;
                        if let Some((lm, is_before_start)) = local_eval {
                            if kf_idx == 0
                                && (kf_count == 1 || lm < acc_ms || (is_before_start && lm == acc_ms))
                            {
                                chosen = Some((val, None, 0.0));
                            } else if chosen.is_none()
                                && let Some((pa, pe, pval)) = prev
                                && lm < acc_ms
                            {
                                if matches!(pe, IrSegEasing::Discrete) {
                                    chosen = Some((pval, None, 0.0));
                                } else {
                                    let span = acc_ms - pa;
                                    let dt = lm - pa;
                                    let eased = pe.evaluate_ms_with_before(dt, span, is_before_start);
                                    chosen = Some((pval, Some(val), eased));
                                }
                            }
                            if kf_idx + 1 == kf_count && chosen.is_none() {
                                chosen = Some((val, None, 0.0));
                            }
                        }
                        if is_last_track && chosen.is_some() {
                            break;
                        }
                        prev = Some((acc_ms, easing, val));
                    }

                    if let Some((va, vb, eased)) = chosen {
                        apply_stream_override(overrides, &mut view_box, target_node, channel, va, vb, eased);
                    }
                }

                if let Some(sc) = scratch {
                    let out_cmds: &'s [IrPathCmd] = sc.out_cmds;
                    for slot in overrides.iter_mut() {
                        if let Some((start, len)) = slot.path_morph_span.take() {
                            slot.path_morph = Some(PathCmdIter::from_slice(&out_cmds[start..start + len]));
                        }
                    }
                }

                Ok(view_box)
            },
        }
    }

    /// Inspects zero-allocation streaming capabilities (`nested clips` and `isolated group opacity`)
    /// across reachable nodes, static overrides, and animation tracks.
    pub fn stream_caps(&self) -> Result<StreamSceneCaps, IrError> {
        let has_dynamic_channels = self.has_any_compositing_overrides()?;
        let mut caps = StreamSceneCaps::default();
        let stack_cap = (MAX_TREE_DEPTH as usize) * 2 + 2;
        let mut stack: [(NodeRangeIter<'a>, bool, u8); (MAX_TREE_DEPTH as usize) * 2 + 3] = [const {
            (
                NodeRangeIter {
                    reader: Reader::new(&[]),
                    next_index: 0,
                    end_index: 0,
                    nodes_count: 0,
                },
                false,
                0,
            )
        };
            (MAX_TREE_DEPTH as usize) * 2 + 3];
        let mut ancestors = [0u32; (MAX_TREE_DEPTH as usize) * 2 + 3];
        let end = self.root_children.end.min(self.nodes_count as u32);
        let root_range = self.root_children.start.min(end)..end;
        stack[0] = (self.iter_nodes(root_range)?, false, 0);
        let mut sp = 1usize;
        let mut budget = self.nodes_count.saturating_mul(8).max(256);

        while sp > 0 && budget > 0 {
            let (ref mut iter, clip_active, depth) = stack[sp - 1];
            let Some(item) = iter.next() else {
                sp -= 1;
                continue;
            };
            budget -= 1;
            let (idx, node) = item?;
            let summary = if has_dynamic_channels {
                self.node_track_summary(idx)?
            } else {
                NodeTrackSummary::default()
            };
            match node {
                NodeRef::Group(g) => {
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
                        && !self
                            .group_subtree_allows_opacity_fold(g.children.clone(), has_dynamic_channels)?
                    {
                        caps.has_isolated_group_opacity = true;
                    }
                    if caps.has_nested_clips && caps.has_isolated_group_opacity {
                        return Ok(caps);
                    }
                    if d < stack_cap && sp < stack.len() {
                        ancestors[d] = idx;
                        let cend = g.children.end.min(self.nodes_count as u32);
                        let crange = g.children.start.min(cend)..cend;
                        stack[sp] = (self.iter_nodes(crange)?, clip_active || g.clip_id.is_some(), depth + 1);
                        sp += 1;
                    }
                },
                NodeRef::Shape(s) => {
                    let can_be_vis = (s.visible || summary.can_be_visible)
                        && (s.opacity > 0.0 || summary.can_have_positive_opacity);
                    if can_be_vis && clip_active && s.clip_id.is_some() {
                        caps.has_nested_clips = true;
                        if caps.has_isolated_group_opacity {
                            return Ok(caps);
                        }
                    }
                },
            }
        }
        Ok(caps)
    }

    fn group_subtree_allows_opacity_fold(
        &self,
        range: Range<u32>,
        has_dynamic_channels: bool,
    ) -> Result<bool, IrError> {
        let mut stack: [(NodeRangeIter<'a>, u8); (MAX_TREE_DEPTH as usize) + 2] = [const {
            (
                NodeRangeIter {
                    reader: Reader::new(&[]),
                    next_index: 0,
                    end_index: 0,
                    nodes_count: 0,
                },
                0,
            )
        };
            (MAX_TREE_DEPTH as usize) + 2];
        let mut ancestors = [0u32; (MAX_TREE_DEPTH as usize) + 2];
        let end = range.end.min(self.nodes_count as u32);
        stack[0] = (self.iter_nodes(range.start.min(end)..end)?, 0);
        let mut sp = 1usize;
        let mut leaf_count = 0usize;
        let mut budget = self.nodes_count.saturating_mul(4).max(128);

        while sp > 0 {
            if budget == 0 {
                return Ok(false);
            }
            let (ref mut iter, depth) = stack[sp - 1];
            let Some(item) = iter.next() else {
                sp -= 1;
                continue;
            };
            budget -= 1;
            let (idx, node) = item?;
            let summary = if has_dynamic_channels {
                self.node_track_summary(idx)?
            } else {
                NodeTrackSummary::default()
            };
            match node {
                NodeRef::Group(cg) => {
                    let d = depth as usize;
                    if ancestors[..d].contains(&idx) {
                        continue;
                    }
                    let can_be_vis = (cg.visible || summary.can_be_visible)
                        && (cg.opacity > 0.0 || summary.can_have_positive_opacity);
                    if !can_be_vis {
                        continue;
                    }
                    if cg.mask_id.is_some()
                        || cg.clip_id.is_some()
                        || depth > MAX_TREE_DEPTH
                        || sp >= stack.len()
                    {
                        return Ok(false);
                    }
                    ancestors[d] = idx;
                    let cend = cg.children.end.min(self.nodes_count as u32);
                    stack[sp] = (self.iter_nodes(cg.children.start.min(cend)..cend)?, depth + 1);
                    sp += 1;
                },
                NodeRef::Shape(cs) => {
                    let can_be_vis = (cs.visible || summary.can_be_visible)
                        && (cs.opacity > 0.0 || summary.can_have_positive_opacity);
                    if !can_be_vis {
                        continue;
                    }
                    if cs.mask_id.is_some() || cs.clip_id.is_some() {
                        return Ok(false);
                    }
                    let can_fill = !matches!(cs.fill, IrPaint::None) || summary.has_fill_paint;
                    let can_stroke = !matches!(cs.stroke, IrPaint::None) || summary.has_stroke_paint;
                    if can_fill && can_stroke {
                        return Ok(false);
                    }
                    if can_fill || can_stroke {
                        leaf_count += 1;
                        if leaf_count > 1 {
                            return Ok(false);
                        }
                    }
                },
            }
        }
        Ok(true)
    }

    fn has_any_compositing_overrides(&self) -> Result<bool, IrError> {
        if self.static_overrides_count > 0 {
            let mut r = Reader::new(self.static_overrides_items);
            for _ in 0..self.static_overrides_count {
                let _ = r.u32()?;
                let ch = decode_channel(&mut r)?;
                let _ = decode_stream_val(&mut r)?;
                if matches!(
                    ch,
                    IrChannel::Opacity
                        | IrChannel::Visibility
                        | IrChannel::FillColor
                        | IrChannel::StrokeColor
                ) {
                    return Ok(true);
                }
            }
        }
        if self.tracks_count > 0 {
            let mut r = Reader::new(self.tracks_items);
            for _ in 0..self.tracks_count {
                let _ = r.u32()?;
                let ch = decode_channel(&mut r)?;
                let _ = decode_track_timing(&mut r)?;
                if matches!(
                    ch,
                    IrChannel::Opacity
                        | IrChannel::Visibility
                        | IrChannel::FillColor
                        | IrChannel::StrokeColor
                ) {
                    return Ok(true);
                }
                if self.codec.path_codec != PathCodec::RawF32 && matches!(ch, IrChannel::PathMorph) {
                    match r.u8()? {
                        0 => {},
                        1 => {
                            let (_, consumed) = GopTrackRef::parse_fast(r.remaining())?;
                            let _ = r.sub_slice(consumed)?;
                            continue;
                        },
                        tag => return Err(IrError::InvalidTag("track_encoding", tag)),
                    }
                }
                let kf_count = r.var_usize(MAX_KEYFRAMES)?;
                for _ in 0..kf_count {
                    let _ = r.var_u32()?;
                    let _ = decode_seg_easing(&mut r)?;
                    let _ = decode_stream_val(&mut r)?;
                }
            }
        }
        Ok(false)
    }

    fn node_track_summary(&self, target: u32) -> Result<NodeTrackSummary, IrError> {
        let mut out = NodeTrackSummary::default();
        if self.static_overrides_count > 0 {
            let mut r = Reader::new(self.static_overrides_items);
            for _ in 0..self.static_overrides_count {
                let node = r.u32()?;
                let ch = decode_channel(&mut r)?;
                let val = decode_stream_val(&mut r)?;
                if node != target {
                    continue;
                }
                match ch {
                    IrChannel::Opacity => {
                        if let StreamVal::Scalar(v) = val {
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
                        if let StreamVal::Scalar(v) = val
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
        if self.tracks_count > 0 {
            let mut r = Reader::new(self.tracks_items);
            for _ in 0..self.tracks_count {
                let node = r.u32()?;
                let ch = decode_channel(&mut r)?;
                let _ = decode_track_timing(&mut r)?;
                if self.codec.path_codec != PathCodec::RawF32 && matches!(ch, IrChannel::PathMorph) {
                    match r.u8()? {
                        0 => {},
                        1 => {
                            let (_, consumed) = GopTrackRef::parse_fast(r.remaining())?;
                            let _ = r.sub_slice(consumed)?;
                            continue;
                        },
                        tag => return Err(IrError::InvalidTag("track_encoding", tag)),
                    }
                }
                let kf_count = r.var_usize(MAX_KEYFRAMES)?;
                let mut prev_op: Option<(f32, IrSegEasing)> = None;
                for _ in 0..kf_count {
                    let _ = r.var_u32()?;
                    let easing = decode_seg_easing(&mut r)?;
                    let val = decode_stream_val(&mut r)?;
                    if node != target {
                        continue;
                    }
                    match ch {
                        IrChannel::Opacity => {
                            if let StreamVal::Scalar(v) = val {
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
                                            | IrSegEasing::Steps(
                                                1,
                                                IrStepPos::JumpStart | IrStepPos::JumpEnd
                                            )
                                    )
                                    && (pc - c).abs() > 1e-4
                                    && pc.max(c) > 0.0
                                {
                                    out.can_be_translucent = true;
                                }
                                prev_op = Some((c, easing));
                            }
                        },
                        IrChannel::Visibility => {
                            if let StreamVal::Scalar(v) = val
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
        }
        Ok(out)
    }
}

/// Structural streaming capabilities of a vector scene without offscreen compositing buffers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamSceneCaps {
    /// `true` if a reachable node with `clip_id` is nested inside an ancestor `Group` that also has `clip_id`.
    pub has_nested_clips: bool,
    /// `true` if a reachable `Group` can have translucent opacity (`0.0 < opacity < 1.0`) while containing
    /// a subtree that cannot fold group opacity into a single unclipped, unmasked, single-paint leaf shape.
    pub has_isolated_group_opacity: bool,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct NodeTrackSummary {
    pub(crate) can_be_translucent: bool,
    pub(crate) can_be_visible: bool,
    pub(crate) can_have_positive_opacity: bool,
    pub(crate) has_fill_paint: bool,
    pub(crate) has_stroke_paint: bool,
}

/// Zero-allocation forward iterator over a contiguous range of nodes in a [`SceneRef`].
#[derive(Clone, Copy, Debug)]
pub struct NodeRangeIter<'a> {
    reader: Reader<'a>,
    next_index: usize,
    end_index: usize,
    nodes_count: usize,
}

impl<'a> Iterator for NodeRangeIter<'a> {
    type Item = Result<(u32, NodeRef<'a>), IrError>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.next_index >= self.end_index {
            return None;
        }
        let idx = self.next_index as u32;
        self.next_index += 1;
        let item_len = match self.reader.var_u32() {
            Ok(v) => v as usize,
            Err(e) => return Some(Err(e)),
        };
        let slice = match self.reader.sub_slice(item_len) {
            Ok(s) => s,
            Err(e) => return Some(Err(e)),
        };
        Some(parse_node_ref(slice, self.nodes_count).map(|node| (idx, node)))
    }
}

fn slice_length_prefixed_item(bytes: &[u8], index: usize) -> Result<&[u8], IrError> {
    let mut r = Reader::new(bytes);
    for i in 0..=index {
        let item_len = r.var_u32()? as usize;
        let slice = r.sub_slice(item_len)?;
        if i == index {
            return Ok(slice);
        }
    }
    Err(IrError::InvalidRange)
}

#[derive(Clone, Copy, Debug)]
enum PathCmdIterInner<'a> {
    Raw {
        count: usize,
        a: Reader<'a>,
        b: Option<Reader<'a>>,
        t: f32,
    },
    Gop1Hop(Gop1HopIter<'a>),
    Slice {
        cmds: &'a [IrPathCmd],
        idx: usize,
    },
}

/// Zero-allocation iterator over encoded `IrPathCmd`s, supporting raw `f32` streams,
/// on-the-fly path morphing, `VA01 v5` zero-RAM `QPath`/`Gop1Hop` decoding, and
/// scratch-reconstructed slices.
#[derive(Clone, Copy, Debug)]
pub struct PathCmdIter<'a> {
    inner: PathCmdIterInner<'a>,
}

impl<'a> PathCmdIter<'a> {
    /// Creates an iterator over a single static raw `f32` path byte slice.
    #[inline]
    pub const fn single(count: usize, bytes: &'a [u8]) -> Self {
        Self {
            inner: PathCmdIterInner::Raw {
                count,
                a: Reader::new(bytes),
                b: None,
                t: 0.0,
            },
        }
    }

    /// Creates an iterator interpolating between two aligned path byte slices at `t` in `0.0..=1.0`.
    #[inline]
    pub const fn morphed(count: usize, a: &'a [u8], b: &'a [u8], t: f32) -> Self {
        Self {
            inner: PathCmdIterInner::Raw {
                count,
                a: Reader::new(a),
                b: Some(Reader::new(b)),
                t,
            },
        }
    }

    /// Creates an iterator over a decoded [`IrPathCmd`] slice (e.g. from [`StreamCodecScratch`]).
    #[inline]
    pub const fn from_slice(cmds: &'a [IrPathCmd]) -> Self {
        Self {
            inner: PathCmdIterInner::Slice { cmds, idx: 0 },
        }
    }

    #[inline]
    pub(crate) const fn from_gop1hop(iter: Gop1HopIter<'a>) -> Self {
        Self {
            inner: PathCmdIterInner::Gop1Hop(iter),
        }
    }

    /// Remaining number of path commands.
    #[inline]
    pub fn len(&self) -> usize {
        match self.inner {
            PathCmdIterInner::Raw { count, .. } => count,
            PathCmdIterInner::Slice { cmds, idx } => cmds.len().saturating_sub(idx),
            PathCmdIterInner::Gop1Hop(iter) => iter.count(),
        }
    }

    /// Returns `true` when no commands remain.
    #[inline]
    pub fn is_empty(&self) -> bool {
        match self.inner {
            PathCmdIterInner::Raw { count, .. } => count == 0,
            PathCmdIterInner::Slice { cmds, idx } => idx >= cmds.len(),
            PathCmdIterInner::Gop1Hop(iter) => iter.is_empty(),
        }
    }
}

impl<'a> Iterator for PathCmdIter<'a> {
    type Item = IrPathCmd;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.inner {
            PathCmdIterInner::Gop1Hop(iter) => iter.next(),
            PathCmdIterInner::Slice { cmds, idx } => {
                let cmd = *cmds.get(*idx)?;
                *idx += 1;
                Some(cmd)
            },
            PathCmdIterInner::Raw { count, a, b, t } => {
                if *count == 0 {
                    return None;
                }
                *count -= 1;
                let ca = decode_path_cmd(a).ok()?;
                let Some(rb) = b.as_mut() else {
                    return Some(ca);
                };
                let cb = decode_path_cmd(rb).ok()?;
                if *t == 0.0 {
                    return Some(ca);
                }
                if *t == 1.0 {
                    return Some(cb);
                }
                let t = *t;
                Some(match (ca, cb) {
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
                    _ => ca,
                })
            },
        }
    }
}

/// Computes the repeatable-list LCM length for interpolating two `stroke-dasharray` lists,
/// returning `None` when either list is empty or the expanded length exceeds `MAX_DASHES`.
pub(crate) fn dash_list_lcm(na: usize, nb: usize) -> Option<usize> {
    if na == 0 || nb == 0 {
        return None;
    }
    if na == nb {
        return (na <= MAX_DASHES).then_some(na);
    }
    let ea = if na % 2 == 1 { na.checked_mul(2)? } else { na };
    let eb = if nb % 2 == 1 { nb.checked_mul(2)? } else { nb };
    let mut u = ea;
    let mut v = eb;
    while v != 0 {
        let r = u % v;
        u = v;
        v = r;
    }
    let lcm = (ea / u).checked_mul(eb)?;
    (lcm <= MAX_DASHES).then_some(lcm)
}

/// Zero-allocation iterator over encoded little-endian `f32` lists (e.g. `stroke_dasharray`).
#[derive(Clone, Copy, Debug)]
pub struct F32Iter<'a> {
    count: usize,
    idx: usize,
    a_len: usize,
    a_bytes: &'a [u8],
    b_len: usize,
    b_bytes: Option<&'a [u8]>,
    t: f32,
}

impl<'a> F32Iter<'a> {
    /// Empty dash iterator.
    #[inline]
    pub const fn empty() -> Self {
        Self {
            count: 0,
            idx: 0,
            a_len: 0,
            a_bytes: &[],
            b_len: 0,
            b_bytes: None,
            t: 0.0,
        }
    }

    /// Creates an iterator over `count` packed little-endian `f32` values.
    #[inline]
    pub const fn single(count: usize, bytes: &'a [u8]) -> Self {
        Self {
            count,
            idx: 0,
            a_len: count,
            a_bytes: bytes,
            b_len: 0,
            b_bytes: None,
            t: 0.0,
        }
    }

    /// Number of `f32` elements remaining.
    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Returns `true` when empty.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }
}

#[inline]
fn read_le_f32_at(bytes: &[u8], idx: usize) -> Option<f32> {
    let off = idx.checked_mul(4)?;
    let slice = bytes.get(off..off.checked_add(4)?)?;
    Some(f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

impl<'a> Iterator for F32Iter<'a> {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.count == 0 || self.a_len == 0 {
            return None;
        }
        let i = self.idx;
        self.idx += 1;
        self.count -= 1;
        let va = read_le_f32_at(self.a_bytes, i % self.a_len)?;
        let Some(bb) = self.b_bytes else {
            return Some(va);
        };
        if self.b_len == 0 {
            return Some(va);
        }
        let vb = read_le_f32_at(bb, i % self.b_len)?;
        Some(lerp_f32(va, vb, self.t))
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        if n >= self.count {
            self.count = 0;
            return None;
        }
        self.idx += n;
        self.count -= n;
        self.next()
    }
}

/// Zero-allocation geometry reference.
#[derive(Clone, Copy, Debug)]
pub enum GeomRef<'a> {
    /// Path command stream.
    Path(PathCmdIter<'a>),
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

/// Zero-allocation group node reference.
#[derive(Clone, Debug)]
pub struct GroupRef {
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
    /// Child node range.
    pub children: Range<u32>,
}

/// Zero-allocation shape node reference.
#[derive(Clone, Copy, Debug)]
pub struct ShapeRef<'a> {
    /// Shape geometry.
    pub geom: GeomRef<'a>,
    /// Fill paint.
    pub fill: IrPaint,
    /// Fill opacity.
    pub fill_opacity: f32,
    /// `true` for even-odd fill rule.
    pub fill_rule_evenodd: bool,
    /// Stroke paint.
    pub stroke: IrPaint,
    /// Stroke opacity.
    pub stroke_opacity: f32,
    /// Stroke width.
    pub stroke_width: f32,
    /// Stroke line cap.
    pub stroke_linecap: IrLineCap,
    /// Stroke line join.
    pub stroke_linejoin: IrLineJoin,
    /// Stroke miter limit.
    pub stroke_miterlimit: f32,
    /// Stroke dasharray stream.
    pub stroke_dasharray: F32Iter<'a>,
    /// Stroke dashoffset.
    pub stroke_dashoffset: f32,
    /// `true` when stroke paints before fill.
    pub paint_order_stroke_first: bool,
    /// Local 2D affine matrix.
    pub transform: [f32; 6],
    /// Node opacity.
    pub opacity: f32,
    /// Visibility flag.
    pub visible: bool,
    /// Optional clip path index.
    pub clip_id: Option<u16>,
    /// Optional mask index.
    pub mask_id: Option<u16>,
}

/// Zero-allocation node reference.
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum NodeRef<'a> {
    /// Container group.
    Group(GroupRef),
    /// Vector shape.
    Shape(ShapeRef<'a>),
}

/// Zero-allocation iterator over gradient colour stops.
#[derive(Clone, Copy, Debug)]
pub struct GradientStopIter<'a> {
    count: usize,
    r: Reader<'a>,
}

impl<'a> GradientStopIter<'a> {
    /// Number of stops remaining.
    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Returns `true` when empty.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }
}

impl<'a> Iterator for GradientStopIter<'a> {
    type Item = IrGradientStop;

    fn next(&mut self) -> Option<Self::Item> {
        if self.count == 0 {
            return None;
        }
        self.count -= 1;
        let offset = self.r.f32().ok()?;
        let color = decode_color(&mut self.r).ok()?;
        let opacity = self.r.f32().ok()?;
        Some(IrGradientStop {
            offset,
            color,
            opacity,
        })
    }
}

/// Zero-allocation gradient reference.
#[derive(Clone, Copy, Debug)]
pub struct GradientRef<'a> {
    /// Linear or radial geometry.
    pub kind: IrGradientKind,
    /// `true` for `userSpaceOnUse`.
    pub user_space_on_use: bool,
    /// Spread method.
    pub spread: IrSpreadMethod,
    /// Gradient affine transform.
    pub transform: [f32; 6],
    /// Colour stops iterator.
    pub stops: GradientStopIter<'a>,
}

/// Zero-allocation clip shape item reference.
#[derive(Clone, Copy, Debug)]
pub struct ClipItemRef<'a> {
    /// Clip shape geometry.
    pub geom: GeomRef<'a>,
    /// `true` for even-odd clip rule.
    pub even_odd: bool,
    /// Local transform.
    pub transform: [f32; 6],
}

/// Zero-allocation clip path reference.
#[derive(Clone, Copy, Debug)]
pub struct ClipPathRef<'a> {
    /// `true` for `userSpaceOnUse`.
    pub user_space_on_use: bool,
    /// Clip path affine transform.
    pub transform: [f32; 6],
    item_count: usize,
    items_bytes: &'a [u8],
}

impl<'a> ClipPathRef<'a> {
    /// Number of clip items.
    #[inline]
    pub const fn item_count(&self) -> usize {
        self.item_count
    }

    /// Visits every clip item in this clip path without allocating.
    pub fn for_each_item(&self, mut f: impl FnMut(ClipItemRef<'a>)) -> Result<(), IrError> {
        let mut r = Reader::new(self.items_bytes);
        for _ in 0..self.item_count {
            let geom = parse_geom_ref(&mut r)?;
            let even_odd = r.bool()?;
            let transform = r.f32_arr6()?;
            f(ClipItemRef {
                geom,
                even_odd,
                transform,
            });
        }
        Ok(())
    }
}

/// Zero-allocation mask reference.
#[derive(Clone, Debug)]
pub struct MaskRef {
    /// `true` for alpha mask, `false` for luminance mask.
    pub alpha_mask: bool,
    /// `true` when mask coverage is inverted (`1.0 - mask`).
    pub inverted: bool,
    /// `true` for `userSpaceOnUse`.
    pub mask_units_user_space: bool,
    /// `true` for `userSpaceOnUse`.
    pub content_units_user_space: bool,
    /// Optional mask bounds `[x, y, w, h]`.
    pub bounds: Option<[f32; 4]>,
    /// Child node range.
    pub children: Range<u32>,
}

/// Per-node evaluated animation override slot for zero-allocation rendering.
///
/// Callers allocate a fixed array on the stack (e.g. `[NodeOverride::default(); 64]`) and pass
/// it to [`SceneRef::eval_overrides_into`].
#[derive(Clone, Copy, Debug, Default)]
pub struct NodeOverride<'a> {
    /// Overridden opacity.
    pub opacity: Option<f32>,
    /// Overridden visibility.
    pub visible: Option<bool>,
    /// Overridden local transform (`(matrix, additive_onto_base)`).
    pub transform: Option<([f32; 6], bool)>,
    /// Overridden fill paint.
    pub fill: Option<IrPaint>,
    /// Overridden fill opacity.
    pub fill_opacity: Option<f32>,
    /// Overridden stroke paint.
    pub stroke: Option<IrPaint>,
    /// Overridden stroke opacity.
    pub stroke_opacity: Option<f32>,
    /// Overridden stroke width.
    pub stroke_width: Option<f32>,
    /// Overridden stroke dashoffset.
    pub stroke_dashoffset: Option<f32>,
    /// Overridden stroke dasharray stream.
    pub stroke_dasharray: Option<F32Iter<'a>>,
    /// Overridden morphed path command stream.
    pub path_morph: Option<PathCmdIter<'a>>,
    path_morph_span: Option<(usize, usize)>,
    /// Individual `Rect` geometry scalar overrides (`[x, y, w, h, rx, ry]`).
    pub geom_scalars: [Option<f32>; 6],
    /// Individual `Circle` geometry scalar overrides (`[cx, cy, r]`).
    circle_scalars: [Option<f32>; 3],
    /// Individual `Ellipse` geometry scalar overrides (`[cx, cy, rx, ry]`).
    ellipse_scalars: [Option<f32>; 4],
    /// Individual `Line` geometry scalar overrides (`[x1, y1, x2, y2]`).
    line_scalars: [Option<f32>; 4],
}

impl<'a> NodeOverride<'a> {
    /// Applies this override slot onto a [`GroupRef`].
    #[inline]
    pub fn apply_group(&self, g: &mut GroupRef) {
        if let Some(op) = self.opacity {
            g.opacity = op;
        }
        if let Some(v) = self.visible {
            g.visible = v;
        }
        if let Some((m, additive)) = self.transform {
            g.transform = if additive { mul_affine(g.transform, m) } else { m };
        }
    }

    /// Applies this override slot onto a [`ShapeRef`].
    #[inline]
    pub fn apply_shape(&self, s: &mut ShapeRef<'a>) {
        if let Some(op) = self.opacity {
            s.opacity = op;
        }
        if let Some(v) = self.visible {
            s.visible = v;
        }
        if let Some((m, additive)) = self.transform {
            s.transform = if additive { mul_affine(s.transform, m) } else { m };
        }
        if let Some(f) = self.fill {
            s.fill = f;
        }
        if let Some(fo) = self.fill_opacity {
            s.fill_opacity = fo;
        }
        if let Some(st) = self.stroke {
            s.stroke = st;
        }
        if let Some(so) = self.stroke_opacity {
            s.stroke_opacity = so;
        }
        if let Some(sw) = self.stroke_width {
            s.stroke_width = sw;
        }
        if let Some(doff) = self.stroke_dashoffset {
            s.stroke_dashoffset = doff;
        }
        if let Some(da) = self.stroke_dasharray {
            s.stroke_dasharray = da;
        }
        if let Some(pm) = self.path_morph {
            s.geom = GeomRef::Path(pm);
        }
        match &mut s.geom {
            GeomRef::Rect { x, y, w, h, rx, ry } => {
                if let Some(v) = self.geom_scalars[0] {
                    *x = v;
                }
                if let Some(v) = self.geom_scalars[1] {
                    *y = v;
                }
                if let Some(v) = self.geom_scalars[2] {
                    *w = v.max(0.0);
                }
                if let Some(v) = self.geom_scalars[3] {
                    *h = v.max(0.0);
                }
                if let Some(v) = self.geom_scalars[4] {
                    *rx = v.max(0.0);
                }
                if let Some(v) = self.geom_scalars[5] {
                    *ry = v.max(0.0);
                }
            },
            GeomRef::Circle { cx, cy, r } => {
                if let Some(v) = self.circle_scalars[0] {
                    *cx = v;
                }
                if let Some(v) = self.circle_scalars[1] {
                    *cy = v;
                }
                if let Some(v) = self.circle_scalars[2] {
                    *r = v.max(0.0);
                }
            },
            GeomRef::Ellipse { cx, cy, rx, ry } => {
                if let Some(v) = self.ellipse_scalars[0] {
                    *cx = v;
                }
                if let Some(v) = self.ellipse_scalars[1] {
                    *cy = v;
                }
                if let Some(v) = self.ellipse_scalars[2] {
                    *rx = v.max(0.0);
                }
                if let Some(v) = self.ellipse_scalars[3] {
                    *ry = v.max(0.0);
                }
            },
            GeomRef::Line { x1, y1, x2, y2 } => {
                if let Some(v) = self.line_scalars[0] {
                    *x1 = v;
                }
                if let Some(v) = self.line_scalars[1] {
                    *y1 = v;
                }
                if let Some(v) = self.line_scalars[2] {
                    *x2 = v;
                }
                if let Some(v) = self.line_scalars[3] {
                    *y2 = v;
                }
            },
            GeomRef::Path(_) => {},
        }
    }
}

#[derive(Clone, Copy)]
enum StreamVal<'a> {
    Scalar(f32),
    Vec2([f32; 2]),
    Vec3([f32; 3]),
    Vec4([f32; 4]),
    Mat6([f32; 6]),
    Color(IrColor),
    FloatList(usize, &'a [u8]),
    PathCmds(usize, &'a [u8]),
}

fn decode_stream_val<'a>(r: &mut Reader<'a>) -> Result<StreamVal<'a>, IrError> {
    match r.u8()? {
        0 => Ok(StreamVal::Scalar(r.f32()?)),
        1 => Ok(StreamVal::Vec2(r.f32_arr2()?)),
        2 => Ok(StreamVal::Vec3([r.f32()?, r.f32()?, r.f32()?])),
        3 => Ok(StreamVal::Vec4(r.f32_arr4()?)),
        4 => Ok(StreamVal::Mat6(r.f32_arr6()?)),
        5 => Ok(StreamVal::Color(decode_color(r)?)),
        6 => {
            let n = r.var_usize(MAX_DASHES)?;
            let bytes = r.sub_slice(n.checked_mul(4).ok_or(IrError::UnexpectedEof)?)?;
            Ok(StreamVal::FloatList(n, bytes))
        },
        7 => {
            let (count, bytes) = skip_path_cmds(r)?;
            Ok(StreamVal::PathCmds(count, bytes))
        },
        t => Err(IrError::InvalidTag("track_value", t)),
    }
}

fn eval_stream_scalar(a: StreamVal<'_>, b: Option<StreamVal<'_>>, t: f32) -> Option<f32> {
    let StreamVal::Scalar(x) = a else {
        return None;
    };
    if let Some(StreamVal::Scalar(y)) = b {
        Some(lerp_f32(x, y, t))
    } else {
        Some(x)
    }
}

fn eval_stream_transform(
    op: IrTransformOp,
    origin: [f32; 2],
    a: StreamVal<'_>,
    b: Option<StreamVal<'_>>,
    t: f32,
) -> [f32; 6] {
    let to_parts = |v: StreamVal<'_>| -> ([f32; 6], u8) {
        match v {
            StreamVal::Scalar(x) => ([x, 0.0, 0.0, 0.0, 0.0, 0.0], 1),
            StreamVal::Vec2([x, y]) => ([x, y, 0.0, 0.0, 0.0, 0.0], 2),
            StreamVal::Vec3([x, y, z]) => ([x, y, z, 0.0, 0.0, 0.0], 3),
            StreamVal::Mat6(m) => (m, 6),
            _ => (IDENTITY_TRANSFORM, 0),
        }
    };
    let (mut pa, mut la) = to_parts(a);
    let (data, len) = if let Some(bv) = b {
        let (mut pb, mut lb) = to_parts(bv);
        if matches!(op, IrTransformOp::Rotate) && ((la == 1 && lb == 3) || (la == 3 && lb == 1)) {
            if la == 1 {
                pa[1] = origin[0];
                pa[2] = origin[1];
                la = 3;
            } else {
                pb[1] = origin[0];
                pb[2] = origin[1];
                lb = 3;
            }
        }
        if la == lb {
            let mut out = [0.0_f32; 6];
            for i in 0..(la as usize) {
                out[i] = lerp_f32(pa[i], pb[i], t);
            }
            (out, la)
        } else if t >= 1.0 {
            (pb, lb)
        } else {
            (pa, la)
        }
    } else {
        (pa, la)
    };
    eval_transform_parts(op, origin, data, len)
}

fn apply_stream_override<'a>(
    overrides: &mut [NodeOverride<'a>],
    view_box: &mut [f32; 4],
    target_node: u32,
    channel: IrChannel,
    a: StreamVal<'a>,
    b: Option<StreamVal<'a>>,
    t: f32,
) {
    if matches!(channel, IrChannel::ViewBox) {
        if target_node == u32::MAX
            && let StreamVal::Vec4(va) = a
        {
            if let Some(StreamVal::Vec4(vb)) = b {
                *view_box = [
                    lerp_f32(va[0], vb[0], t),
                    lerp_f32(va[1], vb[1], t),
                    lerp_f32(va[2], vb[2], t),
                    lerp_f32(va[3], vb[3], t),
                ];
            } else {
                *view_box = va;
            }
        }
        return;
    }
    let Some(slot) = overrides.get_mut(target_node as usize) else {
        return;
    };
    match channel {
        IrChannel::Opacity => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.opacity = Some(v.clamp(0.0, 1.0));
            }
        },
        IrChannel::Visibility => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.visible = Some(v >= 0.5);
            }
        },
        IrChannel::Transform { op, origin, additive } => {
            let m = eval_stream_transform(op, origin, a, b, t);
            slot.transform = match (slot.transform, additive) {
                (Some((prev, prev_add)), true) => Some((mul_affine(prev, m), prev_add)),
                (None, true) => Some((m, true)),
                (_, false) => Some((m, false)),
            };
        },
        IrChannel::FillOpacity => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.fill_opacity = Some(v.clamp(0.0, 1.0));
            }
        },
        IrChannel::StrokeOpacity => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.stroke_opacity = Some(v.clamp(0.0, 1.0));
            }
        },
        IrChannel::StrokeDashoffset => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.stroke_dashoffset = Some(v);
            }
        },
        IrChannel::StrokeWidth => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.stroke_width = Some(v.max(0.0));
            }
        },
        IrChannel::StrokeDasharray => {
            if let StreamVal::FloatList(na, ba) = a {
                if let Some(StreamVal::FloatList(nb, bb)) = b {
                    if let Some(lcm) = dash_list_lcm(na, nb) {
                        slot.stroke_dasharray = Some(F32Iter {
                            count: lcm,
                            idx: 0,
                            a_len: na,
                            a_bytes: ba,
                            b_len: nb,
                            b_bytes: Some(bb),
                            t,
                        });
                    } else if t >= 0.5 {
                        slot.stroke_dasharray = Some(F32Iter::single(nb, bb));
                    } else {
                        slot.stroke_dasharray = Some(F32Iter::single(na, ba));
                    }
                } else {
                    slot.stroke_dasharray = Some(F32Iter::single(na, ba));
                }
            }
        },
        IrChannel::FillColor => {
            if let StreamVal::Color(ca) = a {
                let c = if let Some(StreamVal::Color(cb)) = b {
                    lerp_color(ca, cb, t)
                } else {
                    ca
                };
                slot.fill = Some(IrPaint::Solid(c));
            }
        },
        IrChannel::StrokeColor => {
            if let StreamVal::Color(ca) = a {
                let c = if let Some(StreamVal::Color(cb)) = b {
                    lerp_color(ca, cb, t)
                } else {
                    ca
                };
                slot.stroke = Some(IrPaint::Solid(c));
            }
        },
        IrChannel::PathMorph => {
            if let StreamVal::PathCmds(na, ba) = a {
                slot.path_morph_span = None;
                if let Some(StreamVal::PathCmds(nb, bb)) = b {
                    if na == nb && stream_path_cmds_tags_match(na, ba, bb) {
                        slot.path_morph = Some(PathCmdIter::morphed(na, ba, bb, t));
                    } else if t >= 1.0 {
                        slot.path_morph = Some(PathCmdIter::single(nb, bb));
                    } else {
                        slot.path_morph = Some(PathCmdIter::single(na, ba));
                    }
                } else {
                    slot.path_morph = Some(PathCmdIter::single(na, ba));
                }
            }
        },
        IrChannel::RectX => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.geom_scalars[0] = Some(v);
            }
        },
        IrChannel::RectY => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.geom_scalars[1] = Some(v);
            }
        },
        IrChannel::RectW => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.geom_scalars[2] = Some(v);
            }
        },
        IrChannel::RectH => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.geom_scalars[3] = Some(v);
            }
        },
        IrChannel::RectRx => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.geom_scalars[4] = Some(v);
            }
        },
        IrChannel::RectRy => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.geom_scalars[5] = Some(v);
            }
        },
        IrChannel::CircleCx => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.circle_scalars[0] = Some(v);
            }
        },
        IrChannel::CircleCy => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.circle_scalars[1] = Some(v);
            }
        },
        IrChannel::CircleR => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.circle_scalars[2] = Some(v);
            }
        },
        IrChannel::EllipseCx => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.ellipse_scalars[0] = Some(v);
            }
        },
        IrChannel::EllipseCy => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.ellipse_scalars[1] = Some(v);
            }
        },
        IrChannel::EllipseRx => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.ellipse_scalars[2] = Some(v);
            }
        },
        IrChannel::EllipseRy => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.ellipse_scalars[3] = Some(v);
            }
        },
        IrChannel::LineX1 => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.line_scalars[0] = Some(v);
            }
        },
        IrChannel::LineY1 => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.line_scalars[1] = Some(v);
            }
        },
        IrChannel::LineX2 => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.line_scalars[2] = Some(v);
            }
        },
        IrChannel::LineY2 => {
            if let Some(v) = eval_stream_scalar(a, b, t) {
                slot.line_scalars[3] = Some(v);
            }
        },
        IrChannel::ViewBox => {},
    }
}

fn stream_path_cmds_tags_match(count: usize, ba: &[u8], bb: &[u8]) -> bool {
    let mut ra = Reader::new(ba);
    let mut rb = Reader::new(bb);
    for _ in 0..count {
        let (Ok(ta), Ok(tb)) = (ra.u8(), rb.u8()) else {
            return false;
        };
        if ta != tb {
            return false;
        }
        let skip = match ta {
            0 | 1 => 8,
            2 => 16,
            3 => 24,
            4 => 0,
            _ => return false,
        };
        if ra.sub_slice(skip).is_err() || rb.sub_slice(skip).is_err() {
            return false;
        }
    }
    true
}

fn parse_geom_ref<'a>(r: &mut Reader<'a>) -> Result<GeomRef<'a>, IrError> {
    match r.u8()? {
        0 => {
            let (count, bytes) = skip_path_cmds(r)?;
            Ok(GeomRef::Path(PathCmdIter::single(count, bytes)))
        },
        1 => Ok(GeomRef::Rect {
            x: r.f32()?,
            y: r.f32()?,
            w: r.f32()?,
            h: r.f32()?,
            rx: r.f32()?,
            ry: r.f32()?,
        }),
        2 => Ok(GeomRef::Circle {
            cx: r.f32()?,
            cy: r.f32()?,
            r: r.f32()?,
        }),
        3 => Ok(GeomRef::Ellipse {
            cx: r.f32()?,
            cy: r.f32()?,
            rx: r.f32()?,
            ry: r.f32()?,
        }),
        4 => Ok(GeomRef::Line {
            x1: r.f32()?,
            y1: r.f32()?,
            x2: r.f32()?,
            y2: r.f32()?,
        }),
        t => Err(IrError::InvalidTag("geom", t)),
    }
}

fn parse_node_ref<'a>(bytes: &'a [u8], node_count: usize) -> Result<NodeRef<'a>, IrError> {
    let mut r = Reader::new(bytes);
    match r.u8()? {
        0 => Ok(NodeRef::Group(GroupRef {
            transform: r.f32_arr6()?,
            opacity: r.f32()?,
            visible: r.bool()?,
            clip_id: r.opt_u16()?,
            mask_id: r.opt_u16()?,
            children: r.range(node_count)?,
        })),
        1 => {
            let geom = parse_geom_ref(&mut r)?;
            let fill = decode_paint(&mut r)?;
            let fill_opacity = r.f32()?;
            let fill_rule_evenodd = r.bool()?;
            let stroke = decode_paint(&mut r)?;
            let stroke_opacity = r.f32()?;
            let stroke_width = r.f32()?;
            let stroke_linecap = match r.u8()? {
                0 => IrLineCap::Butt,
                1 => IrLineCap::Round,
                2 => IrLineCap::Square,
                t => return Err(IrError::InvalidTag("linecap", t)),
            };
            let stroke_linejoin = match r.u8()? {
                0 => IrLineJoin::Miter,
                1 => IrLineJoin::Round,
                2 => IrLineJoin::Bevel,
                t => return Err(IrError::InvalidTag("linejoin", t)),
            };
            let stroke_miterlimit = r.f32()?;
            let da_len = r.var_usize(MAX_DASHES)?;
            let da_bytes = r.sub_slice(da_len.checked_mul(4).ok_or(IrError::UnexpectedEof)?)?;
            let stroke_dasharray = F32Iter::single(da_len, da_bytes);
            let stroke_dashoffset = r.f32()?;
            let paint_order_stroke_first = r.bool()?;
            let transform = r.f32_arr6()?;
            let opacity = r.f32()?;
            let visible = r.bool()?;
            let clip_id = r.opt_u16()?;
            let mask_id = r.opt_u16()?;
            Ok(NodeRef::Shape(ShapeRef {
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
            }))
        },
        t => Err(IrError::InvalidTag("node", t)),
    }
}

fn parse_gradient_ref<'a>(bytes: &'a [u8]) -> Result<GradientRef<'a>, IrError> {
    let mut r = Reader::new(bytes);
    let kind = match r.u8()? {
        0 => {
            let [x1, y1, x2, y2] = r.f32_arr4()?;
            IrGradientKind::Linear { x1, y1, x2, y2 }
        },
        1 => {
            let [cx, cy, rad, fx] = r.f32_arr4()?;
            let fy = r.f32()?;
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
    let user_space_on_use = r.bool()?;
    let spread = match r.u8()? {
        0 => IrSpreadMethod::Pad,
        1 => IrSpreadMethod::Reflect,
        2 => IrSpreadMethod::Repeat,
        t => return Err(IrError::InvalidTag("spread", t)),
    };
    let transform = r.f32_arr6()?;
    let stop_count = r.var_usize(MAX_STOPS)?;
    // Validate every stop upfront so malformed color tags return `Err` identically to owned decode.
    let mut check = r;
    for _ in 0..stop_count {
        let _ = check.f32()?;
        let _ = decode_color(&mut check)?;
        let _ = check.f32()?;
    }
    Ok(GradientRef {
        kind,
        user_space_on_use,
        spread,
        transform,
        stops: GradientStopIter { count: stop_count, r },
    })
}

fn parse_clip_path_ref<'a>(bytes: &'a [u8]) -> Result<ClipPathRef<'a>, IrError> {
    let mut r = Reader::new(bytes);
    let user_space_on_use = r.bool()?;
    let transform = r.f32_arr6()?;
    let item_count = r.var_usize(MAX_CLIP_ITEMS)?;
    Ok(ClipPathRef {
        user_space_on_use,
        transform,
        item_count,
        items_bytes: r.remaining(),
    })
}

fn parse_mask_ref(bytes: &[u8], node_count: usize) -> Result<MaskRef, IrError> {
    let mut r = Reader::new(bytes);
    let mflags = r.u8()?;
    let alpha_mask = (mflags & (1 << 0)) != 0;
    let mask_units_user_space = (mflags & (1 << 1)) != 0;
    let content_units_user_space = (mflags & (1 << 2)) != 0;
    let inverted = (mflags & (1 << 3)) != 0;
    let bounds = match r.u8()? {
        0 => None,
        1 => Some(r.f32_arr4()?),
        t => return Err(IrError::InvalidTag("mask_bounds", t)),
    };
    let children = r.range(node_count)?;
    Ok(MaskRef {
        alpha_mask,
        inverted,
        mask_units_user_space,
        content_units_user_space,
        bounds,
        children,
    })
}
