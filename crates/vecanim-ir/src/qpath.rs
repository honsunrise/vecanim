//! Quantized relative-varint path encoding (`QPath`) and GOP inter-frame codec (`VA01 v5`).
//!
//! Supports all four header-declared [`PathCodec`] modes and optional [`BlockCompression::Lz4`]:
//! - [`PathCodec::QPathIntra`]: quantized zigzag-varint relative contours + O(1) GOP seek table (`0` RAM).
//! - [`PathCodec::QPathGop1Hop`]: I-frame + single-hop P-frame (`Keep` / `Translate` / `New`) (`0` RAM).
//! - [`PathCodec::QPathGopChain`]: I-frame + chained P-frame (`Keep` / `Translate` / `MorphDelta` / `New`).
//! - [`BlockCompression::Lz4`]: per-GOP `#![no_std]` LZ4 raw-block compression.

#[cfg(feature = "alloc")]
use alloc::vec;
#[cfg(feature = "alloc")]
use alloc::vec::Vec;

use crate::lz4;
use crate::types::{BlockCompression, CodecConfig, IrError, IrPathCmd, MAX_CMDS, MAX_KEYFRAMES, PathCodec};

/// Default number of frames per GOP in `VA01 v5` compressed path tracks.
pub const DEFAULT_GOP_SIZE: u8 = 16;

/// Maximum frames allowed in a single GOP.
pub const MAX_GOP_SIZE: u8 = 64;

/// Maximum contours in a single frame.
const MAX_CONTOURS: usize = 8_192;

/// Maximum decompressed GOP payload size (safety guard against malformed length fields).
const MAX_GOP_RAW_BYTES: usize = 2 * 1024 * 1024;

// ── Low-level reader/writer helpers ──────────────────────────────────────────

#[cfg(feature = "alloc")]
#[inline]
pub(crate) fn zigzag_encode(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

#[inline]
pub(crate) fn zigzag_decode(v: u32) -> i32 {
    ((v >> 1) as i32) ^ -((v & 1) as i32)
}

#[derive(Clone, Copy, Debug)]
struct QReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> QReader<'a> {
    #[inline]
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    #[inline]
    fn u8(&mut self) -> Result<u8, IrError> {
        let b = *self.bytes.get(self.pos).ok_or(IrError::UnexpectedEof)?;
        self.pos += 1;
        Ok(b)
    }

    #[inline]
    fn var_u32(&mut self) -> Result<u32, IrError> {
        let mut out: u32 = 0;
        let mut shift: u32 = 0;
        for _ in 0..5 {
            let b = self.u8()?;
            out |= u32::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return Ok(out);
            }
            shift += 7;
        }
        Err(IrError::InvalidRange)
    }

    #[inline]
    fn zz_i32(&mut self) -> Result<i32, IrError> {
        Ok(zigzag_decode(self.var_u32()?))
    }

    #[inline]
    fn sub_slice(&mut self, len: usize) -> Result<&'a [u8], IrError> {
        let end = self.pos.checked_add(len).ok_or(IrError::UnexpectedEof)?;
        if end > self.bytes.len() {
            return Err(IrError::UnexpectedEof);
        }
        let s = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(s)
    }
}

#[cfg(feature = "alloc")]
fn push_var_u32(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push(((v & 0x7F) as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[cfg(feature = "alloc")]
#[inline]
fn push_zz_i32(out: &mut Vec<u8>, v: i32) {
    push_var_u32(out, zigzag_encode(v));
}

#[cfg(feature = "alloc")]
#[inline]
fn checked_quantize_f32(v: f32, scale: f32) -> Option<i32> {
    if !v.is_finite() {
        return None;
    }
    let scaled = crate::math::roundf(v * scale);
    // Keep within half of i32 range so pairwise deltas never overflow i32.
    const HALF_MIN: f32 = -1_073_741_824.0;
    const HALF_MAX: f32 = 1_073_741_823.0;
    if !(HALF_MIN..=HALF_MAX).contains(&scaled) {
        return None;
    }
    Some(scaled as i32)
}

/// Quantized integer-domain path command used internally by [`StreamCodecScratch`] for
/// drift-free chained P-frame (`QPathGopChain`) reconstruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QPathCmd {
    /// Quantized `MoveTo(x, y)`.
    MoveTo(i32, i32),
    /// Quantized `LineTo(x, y)`.
    LineTo(i32, i32),
    /// Quantized `QuadTo(x1, y1, x2, y2)`.
    QuadTo(i32, i32, i32, i32),
    /// Quantized `CubicTo(x1, y1, x2, y2, x3, y3)`.
    CubicTo(i32, i32, i32, i32, i32, i32),
    /// Close current contour.
    Close,
}

impl QPathCmd {
    #[inline]
    fn translate(self, dx: i32, dy: i32) -> Self {
        match self {
            Self::MoveTo(x, y) => Self::MoveTo(x.wrapping_add(dx), y.wrapping_add(dy)),
            Self::LineTo(x, y) => Self::LineTo(x.wrapping_add(dx), y.wrapping_add(dy)),
            Self::QuadTo(x1, y1, x2, y2) => Self::QuadTo(
                x1.wrapping_add(dx),
                y1.wrapping_add(dy),
                x2.wrapping_add(dx),
                y2.wrapping_add(dy),
            ),
            Self::CubicTo(x1, y1, x2, y2, x3, y3) => Self::CubicTo(
                x1.wrapping_add(dx),
                y1.wrapping_add(dy),
                x2.wrapping_add(dx),
                y2.wrapping_add(dy),
                x3.wrapping_add(dx),
                y3.wrapping_add(dy),
            ),
            Self::Close => Self::Close,
        }
    }

    #[inline]
    fn to_ir(self, inv_scale: f32) -> IrPathCmd {
        match self {
            Self::MoveTo(x, y) => IrPathCmd::MoveTo(x as f32 * inv_scale, y as f32 * inv_scale),
            Self::LineTo(x, y) => IrPathCmd::LineTo(x as f32 * inv_scale, y as f32 * inv_scale),
            Self::QuadTo(x1, y1, x2, y2) => IrPathCmd::QuadTo(
                x1 as f32 * inv_scale,
                y1 as f32 * inv_scale,
                x2 as f32 * inv_scale,
                y2 as f32 * inv_scale,
            ),
            Self::CubicTo(x1, y1, x2, y2, x3, y3) => IrPathCmd::CubicTo(
                x1 as f32 * inv_scale,
                y1 as f32 * inv_scale,
                x2 as f32 * inv_scale,
                y2 as f32 * inv_scale,
                x3 as f32 * inv_scale,
                y3 as f32 * inv_scale,
            ),
            Self::Close => IrPathCmd::Close,
        }
    }
}

// ── Zero-allocation QPath contour iterator ───────────────────────────────────

/// Zero-allocation iterator decoding a single `QPath` contour slice into [`IrPathCmd`]s,
/// with optional quantized translation `(tx_q, ty_q)`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct QPathContourIter<'a> {
    is_closed: bool,
    emitted_move: bool,
    emitted_close: bool,
    seg_idx: usize,
    seg_count: usize,
    tag_bytes: &'a [u8],
    deltas: QReader<'a>,
    cur_x: i32,
    cur_y: i32,
    tx_q: i32,
    ty_q: i32,
    inv_scale: f32,
}

impl<'a> QPathContourIter<'a> {
    #[inline]
    pub(crate) fn empty() -> Self {
        Self {
            is_closed: false,
            emitted_move: true,
            emitted_close: true,
            seg_idx: 0,
            seg_count: 0,
            tag_bytes: &[],
            deltas: QReader::new(&[]),
            cur_x: 0,
            cur_y: 0,
            tx_q: 0,
            ty_q: 0,
            inv_scale: 1.0,
        }
    }

    pub(crate) fn parse(bytes: &'a [u8], tx_q: i32, ty_q: i32, quant_shift: u8) -> Result<Self, IrError> {
        let mut r = QReader::new(bytes);
        let flags_and_segs = r.var_u32()?;
        let is_closed = (flags_and_segs & 1) != 0;
        let seg_count = (flags_and_segs >> 1) as usize;
        if seg_count > MAX_CMDS {
            return Err(IrError::LimitExceeded("qpath_segs"));
        }
        let x0 = r.zz_i32()?;
        let y0 = r.zz_i32()?;
        let tag_len = (seg_count.saturating_mul(2)).div_ceil(8);
        let tag_bytes = r.sub_slice(tag_len)?;
        // Validate every 2-bit segment tag and variable-length delta upfront so truncated
        // streams or reserved tag `3` fail deterministically in both zero-alloc and owned modes.
        let mut check_r = r;
        for seg_idx in 0..seg_count {
            let bit_pos = seg_idx * 2;
            let tag = (tag_bytes[bit_pos >> 3] >> (bit_pos & 7)) & 0x03;
            let coord_count = match tag {
                0 => 2,
                1 => 4,
                2 => 6,
                _ => return Err(IrError::InvalidTag("qpath_seg", tag)),
            };
            for _ in 0..coord_count {
                let _ = check_r.zz_i32()?;
            }
        }
        if check_r.pos != check_r.bytes.len() {
            return Err(IrError::InvalidRange);
        }
        let inv_scale = 1.0 / ((1u32 << quant_shift) as f32);
        Ok(Self {
            is_closed,
            emitted_move: false,
            emitted_close: !is_closed,
            seg_idx: 0,
            seg_count,
            tag_bytes,
            deltas: r,
            cur_x: x0,
            cur_y: y0,
            tx_q,
            ty_q,
            inv_scale,
        })
    }

    #[inline]
    fn cmd_count(&self) -> usize {
        1 + self.seg_count + usize::from(self.is_closed)
    }

    #[inline]
    fn remaining(&self) -> usize {
        let move_rem = usize::from(!self.emitted_move);
        let seg_rem = self.seg_count - self.seg_idx;
        let close_rem = usize::from(!self.emitted_close);
        move_rem + seg_rem + close_rem
    }

    fn try_next_qcmd(&mut self) -> Result<Option<QPathCmd>, IrError> {
        if !self.emitted_move {
            self.emitted_move = true;
            return Ok(Some(QPathCmd::MoveTo(
                self.cur_x.wrapping_add(self.tx_q),
                self.cur_y.wrapping_add(self.ty_q),
            )));
        }
        if self.seg_idx < self.seg_count {
            let bit_pos = self.seg_idx * 2;
            let tag = (self.tag_bytes[bit_pos >> 3] >> (bit_pos & 7)) & 0x03;
            self.seg_idx += 1;
            match tag {
                0 => {
                    let dx = self.deltas.zz_i32()?;
                    let dy = self.deltas.zz_i32()?;
                    self.cur_x = self.cur_x.wrapping_add(dx);
                    self.cur_y = self.cur_y.wrapping_add(dy);
                    Ok(Some(QPathCmd::LineTo(
                        self.cur_x.wrapping_add(self.tx_q),
                        self.cur_y.wrapping_add(self.ty_q),
                    )))
                },
                1 => {
                    let dx1 = self.deltas.zz_i32()?;
                    let dy1 = self.deltas.zz_i32()?;
                    let x1 = self.cur_x.wrapping_add(dx1);
                    let y1 = self.cur_y.wrapping_add(dy1);
                    let dx2 = self.deltas.zz_i32()?;
                    let dy2 = self.deltas.zz_i32()?;
                    let x2 = x1.wrapping_add(dx2);
                    let y2 = y1.wrapping_add(dy2);
                    self.cur_x = x2;
                    self.cur_y = y2;
                    Ok(Some(QPathCmd::QuadTo(
                        x1.wrapping_add(self.tx_q),
                        y1.wrapping_add(self.ty_q),
                        x2.wrapping_add(self.tx_q),
                        y2.wrapping_add(self.ty_q),
                    )))
                },
                2 => {
                    let dx1 = self.deltas.zz_i32()?;
                    let dy1 = self.deltas.zz_i32()?;
                    let x1 = self.cur_x.wrapping_add(dx1);
                    let y1 = self.cur_y.wrapping_add(dy1);
                    let dx2 = self.deltas.zz_i32()?;
                    let dy2 = self.deltas.zz_i32()?;
                    let x2 = x1.wrapping_add(dx2);
                    let y2 = y1.wrapping_add(dy2);
                    let dx3 = self.deltas.zz_i32()?;
                    let dy3 = self.deltas.zz_i32()?;
                    let x3 = x2.wrapping_add(dx3);
                    let y3 = y2.wrapping_add(dy3);
                    self.cur_x = x3;
                    self.cur_y = y3;
                    Ok(Some(QPathCmd::CubicTo(
                        x1.wrapping_add(self.tx_q),
                        y1.wrapping_add(self.ty_q),
                        x2.wrapping_add(self.tx_q),
                        y2.wrapping_add(self.ty_q),
                        x3.wrapping_add(self.tx_q),
                        y3.wrapping_add(self.ty_q),
                    )))
                },
                _ => Err(IrError::InvalidTag("qpath_seg", tag)),
            }
        } else if !self.emitted_close {
            self.emitted_close = true;
            Ok(Some(QPathCmd::Close))
        } else {
            Ok(None)
        }
    }

    fn next_qcmd(&mut self) -> Option<QPathCmd> {
        self.try_next_qcmd().ok().flatten()
    }
}

impl Iterator for QPathContourIter<'_> {
    type Item = IrPathCmd;

    fn next(&mut self) -> Option<Self::Item> {
        let inv = self.inv_scale;
        self.next_qcmd().map(|q| q.to_ir(inv))
    }
}

/// Zero-allocation iterator over an I-frame (`QPathIntra` or GOP frame 0) or single-hop P-frame
/// (`QPathGop1Hop`), streaming directly from Flash `&[u8]` with zero extra RAM.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Gop1HopIter<'a> {
    is_pframe: bool,
    iframe_contour_count: usize,
    iframe_offsets: &'a [u8],
    iframe_data: &'a [u8],
    ops_remaining: usize,
    ops_reader: QReader<'a>,
    cur_contour_idx: usize,
    active: QPathContourIter<'a>,
    quant_shift: u8,
}

impl<'a> Gop1HopIter<'a> {
    /// Parses an I-frame byte slice (`contour_count`, `[u32_le; contour_count + 1]`, `contours_data`).
    pub(crate) fn from_iframe(iframe_bytes: &'a [u8], quant_shift: u8) -> Result<Self, IrError> {
        let (contour_count, offsets, data) = parse_iframe_table(iframe_bytes)?;
        let mut total_cmds = 0usize;
        for idx in 0..contour_count {
            let s0 = read_u32_at(offsets, idx * 4)? as usize;
            let s1 = read_u32_at(offsets, (idx + 1) * 4)? as usize;
            if s0 > s1 || s1 > data.len() {
                return Err(IrError::InvalidRange);
            }
            let iter = QPathContourIter::parse(&data[s0..s1], 0, 0, quant_shift)?;
            total_cmds = total_cmds
                .checked_add(iter.cmd_count())
                .ok_or(IrError::LimitExceeded("path_cmds"))?;
            if total_cmds > MAX_CMDS {
                return Err(IrError::LimitExceeded("path_cmds"));
            }
        }
        Ok(Self {
            is_pframe: false,
            iframe_contour_count: contour_count,
            iframe_offsets: offsets,
            iframe_data: data,
            ops_remaining: contour_count,
            ops_reader: QReader::new(&[]),
            cur_contour_idx: 0,
            active: QPathContourIter::empty(),
            quant_shift,
        })
    }

    /// Parses a single-hop P-frame byte slice referencing `iframe_bytes`.
    pub(crate) fn from_pframe(
        iframe_bytes: &'a [u8],
        pframe_bytes: &'a [u8],
        quant_shift: u8,
    ) -> Result<Self, IrError> {
        let (contour_count, offsets, data) = parse_iframe_table(iframe_bytes)?;
        let mut pr = QReader::new(pframe_bytes);
        let op_count = pr.var_u32()? as usize;
        if op_count > MAX_CONTOURS {
            return Err(IrError::LimitExceeded("pframe_ops"));
        }
        let mut check_pr = pr;
        let mut total_cmds = 0usize;
        for _ in 0..op_count {
            let tag = check_pr.u8()?;
            let iter = match tag {
                0 => {
                    let ref_idx = check_pr.var_u32()? as usize;
                    if ref_idx >= contour_count {
                        return Err(IrError::InvalidRange);
                    }
                    let s0 = read_u32_at(offsets, ref_idx * 4)? as usize;
                    let s1 = read_u32_at(offsets, (ref_idx + 1) * 4)? as usize;
                    if s0 > s1 || s1 > data.len() {
                        return Err(IrError::InvalidRange);
                    }
                    QPathContourIter::parse(&data[s0..s1], 0, 0, quant_shift)?
                },
                1 => {
                    let ref_idx = check_pr.var_u32()? as usize;
                    let dx = check_pr.zz_i32()?;
                    let dy = check_pr.zz_i32()?;
                    if ref_idx >= contour_count {
                        return Err(IrError::InvalidRange);
                    }
                    let s0 = read_u32_at(offsets, ref_idx * 4)? as usize;
                    let s1 = read_u32_at(offsets, (ref_idx + 1) * 4)? as usize;
                    if s0 > s1 || s1 > data.len() {
                        return Err(IrError::InvalidRange);
                    }
                    QPathContourIter::parse(&data[s0..s1], dx, dy, quant_shift)?
                },
                3 => {
                    let len = check_pr.var_u32()? as usize;
                    let slice = check_pr.sub_slice(len)?;
                    QPathContourIter::parse(slice, 0, 0, quant_shift)?
                },
                t => return Err(IrError::InvalidTag("pframe_op", t)),
            };
            total_cmds = total_cmds
                .checked_add(iter.cmd_count())
                .ok_or(IrError::LimitExceeded("path_cmds"))?;
            if total_cmds > MAX_CMDS {
                return Err(IrError::LimitExceeded("path_cmds"));
            }
        }
        if check_pr.pos != check_pr.bytes.len() {
            return Err(IrError::InvalidRange);
        }
        Ok(Self {
            is_pframe: true,
            iframe_contour_count: contour_count,
            iframe_offsets: offsets,
            iframe_data: data,
            ops_remaining: op_count,
            ops_reader: pr,
            cur_contour_idx: 0,
            active: QPathContourIter::empty(),
            quant_shift,
        })
    }

    #[inline]
    fn iframe_contour(&self, idx: usize) -> Result<&'a [u8], IrError> {
        if idx >= self.iframe_contour_count {
            return Err(IrError::InvalidRange);
        }
        let s0 = read_u32_at(self.iframe_offsets, idx * 4)? as usize;
        let s1 = read_u32_at(self.iframe_offsets, (idx + 1) * 4)? as usize;
        if s0 > s1 || s1 > self.iframe_data.len() {
            return Err(IrError::InvalidRange);
        }
        Ok(&self.iframe_data[s0..s1])
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.active.remaining() == 0 && self.ops_remaining == 0
    }
}

impl Iterator for Gop1HopIter<'_> {
    type Item = IrPathCmd;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(cmd) = self.active.next() {
                return Some(cmd);
            }
            if self.ops_remaining == 0 {
                return None;
            }
            self.ops_remaining -= 1;
            if !self.is_pframe {
                let idx = self.cur_contour_idx;
                self.cur_contour_idx += 1;
                let slice = self.iframe_contour(idx).ok()?;
                self.active = QPathContourIter::parse(slice, 0, 0, self.quant_shift).ok()?;
            } else {
                let tag = self.ops_reader.u8().ok()?;
                match tag {
                    0 => {
                        let ref_idx = self.ops_reader.var_u32().ok()? as usize;
                        let slice = self.iframe_contour(ref_idx).ok()?;
                        self.active = QPathContourIter::parse(slice, 0, 0, self.quant_shift).ok()?;
                    },
                    1 => {
                        let ref_idx = self.ops_reader.var_u32().ok()? as usize;
                        let dx = self.ops_reader.zz_i32().ok()?;
                        let dy = self.ops_reader.zz_i32().ok()?;
                        let slice = self.iframe_contour(ref_idx).ok()?;
                        self.active = QPathContourIter::parse(slice, dx, dy, self.quant_shift).ok()?;
                    },
                    3 => {
                        let len = self.ops_reader.var_u32().ok()? as usize;
                        let slice = self.ops_reader.sub_slice(len).ok()?;
                        self.active = QPathContourIter::parse(slice, 0, 0, self.quant_shift).ok()?;
                    },
                    _ => return None,
                }
            }
        }
    }
}

fn parse_iframe_table(bytes: &[u8]) -> Result<(usize, &[u8], &[u8]), IrError> {
    let mut r = QReader::new(bytes);
    let count = r.var_u32()? as usize;
    if count > MAX_CONTOURS {
        return Err(IrError::LimitExceeded("iframe_contours"));
    }
    let table_bytes = count
        .checked_add(1)
        .and_then(|n| n.checked_mul(4))
        .ok_or(IrError::InvalidRange)?;
    let offsets = r.sub_slice(table_bytes)?;
    let data = &r.bytes[r.pos..];
    Ok((count, offsets, data))
}

#[inline]
fn read_u32_at(bytes: &[u8], off: usize) -> Result<u32, IrError> {
    let end = off.checked_add(4).ok_or(IrError::UnexpectedEof)?;
    if end > bytes.len() {
        return Err(IrError::UnexpectedEof);
    }
    Ok(u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]))
}

// ── Fixed-buffer `#![no_std]` scratch for Chained P-frames and LZ4 GOPs ──────

const LZ4_CACHE_SLOTS: usize = 2;

/// Caller-supplied fixed-capacity `#![no_std]` scratch buffers enabling zero-heap-allocation
/// streaming of [`PathCodec::QPathGopChain`] (`MorphDelta`) and [`BlockCompression::Lz4`] assets.
///
/// Assets encoded with [`PathCodec::RawF32`], [`PathCodec::QPathIntra`], or
/// [`PathCodec::QPathGop1Hop`] without LZ4 require **zero** scratch memory and do not need this type.
pub struct StreamCodecScratch<'a> {
    /// Decompression buffer holding up to 2 active raw GOP blocks (partitioned automatically when
    /// blocks fit within `lz4_buf.len() / 2` to prevent dual-track thrashing).
    pub lz4_buf: &'a mut [u8],
    /// Arena holding final reconstructed [`IrPathCmd`]s for all active tracks in the current frame.
    pub out_cmds: &'a mut [IrPathCmd],
    /// Ping-pong integer-domain work buffer A for drift-free chained P-frame reconstruction.
    pub work_a: &'a mut [QPathCmd],
    /// Ping-pong integer-domain work buffer B for drift-free chained P-frame reconstruction.
    pub work_b: &'a mut [QPathCmd],
    /// Contour `(start, len)` span table A for chained P-frame reconstruction.
    pub spans_a: &'a mut [(u32, u32)],
    /// Contour `(start, len)` span table B for chained P-frame reconstruction.
    pub spans_b: &'a mut [(u32, u32)],
    out_cursor: usize,
    cached_track_id: [usize; LZ4_CACHE_SLOTS],
    cached_gop_idx: [u32; LZ4_CACHE_SLOTS],
    cached_gop_off: [usize; LZ4_CACHE_SLOTS],
    cached_gop_len: [usize; LZ4_CACHE_SLOTS],
    cached_gop_tag: [u64; LZ4_CACHE_SLOTS],
}

impl<'a> StreamCodecScratch<'a> {
    /// Creates a new fixed-capacity codec scratch from caller-owned buffers.
    pub fn new(
        lz4_buf: &'a mut [u8],
        out_cmds: &'a mut [IrPathCmd],
        work_a: &'a mut [QPathCmd],
        work_b: &'a mut [QPathCmd],
        spans_a: &'a mut [(u32, u32)],
        spans_b: &'a mut [(u32, u32)],
    ) -> Self {
        Self {
            lz4_buf,
            out_cmds,
            work_a,
            work_b,
            spans_a,
            spans_b,
            out_cursor: 0,
            cached_track_id: [usize::MAX; LZ4_CACHE_SLOTS],
            cached_gop_idx: [u32::MAX; LZ4_CACHE_SLOTS],
            cached_gop_off: [0; LZ4_CACHE_SLOTS],
            cached_gop_len: [0; LZ4_CACHE_SLOTS],
            cached_gop_tag: [0; LZ4_CACHE_SLOTS],
        }
    }

    /// Resets per-frame output command arena cursor while retaining cached LZ4 GOP blocks.
    #[inline]
    pub fn begin_frame(&mut self) {
        self.out_cursor = 0;
    }

    /// Invalidates all cached LZ4 GOP blocks (call when switching to a different `AssetRef`).
    #[inline]
    pub fn invalidate_cache(&mut self) {
        self.cached_track_id = [usize::MAX; LZ4_CACHE_SLOTS];
        self.cached_gop_idx = [u32::MAX; LZ4_CACHE_SLOTS];
        self.cached_gop_off = [0; LZ4_CACHE_SLOTS];
        self.cached_gop_len = [0; LZ4_CACHE_SLOTS];
        self.cached_gop_tag = [0; LZ4_CACHE_SLOTS];
    }
}

/// Owned `alloc`-backed version of [`StreamCodecScratch`] for desktop/Wasm/MCU-with-heap callers.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug)]
pub struct OwnedStreamCodecScratch {
    lz4_buf: Vec<u8>,
    out_cmds: Vec<IrPathCmd>,
    work_a: Vec<QPathCmd>,
    work_b: Vec<QPathCmd>,
    spans_a: Vec<(u32, u32)>,
    spans_b: Vec<(u32, u32)>,
    cached_track_id: [usize; LZ4_CACHE_SLOTS],
    cached_gop_idx: [u32; LZ4_CACHE_SLOTS],
    cached_gop_off: [usize; LZ4_CACHE_SLOTS],
    cached_gop_len: [usize; LZ4_CACHE_SLOTS],
    cached_gop_tag: [u64; LZ4_CACHE_SLOTS],
}

#[cfg(feature = "alloc")]
impl OwnedStreamCodecScratch {
    /// Allocates reusable scratch buffers sized for typical vector video GOPs.
    pub fn new(lz4_bytes: usize, max_frame_cmds: usize, max_contours: usize) -> Self {
        Self {
            lz4_buf: vec![0u8; lz4_bytes],
            out_cmds: vec![IrPathCmd::Close; max_frame_cmds.saturating_mul(2)],
            work_a: vec![QPathCmd::Close; max_frame_cmds],
            work_b: vec![QPathCmd::Close; max_frame_cmds],
            spans_a: vec![(0, 0); max_contours],
            spans_b: vec![(0, 0); max_contours],
            cached_track_id: [usize::MAX; LZ4_CACHE_SLOTS],
            cached_gop_idx: [u32::MAX; LZ4_CACHE_SLOTS],
            cached_gop_off: [0; LZ4_CACHE_SLOTS],
            cached_gop_len: [0; LZ4_CACHE_SLOTS],
            cached_gop_tag: [0; LZ4_CACHE_SLOTS],
        }
    }

    /// Runs `f` with a borrowed [`StreamCodecScratch`] and automatically persists any updated
    /// LZ4 GOP cache metadata back into `self`.
    pub fn with_scratch<R>(&mut self, f: impl FnOnce(&mut StreamCodecScratch<'_>) -> R) -> R {
        let (res, track_id, gop_idx, gop_off, gop_len, gop_tag) = {
            let mut sc = StreamCodecScratch {
                lz4_buf: &mut self.lz4_buf,
                out_cmds: &mut self.out_cmds,
                work_a: &mut self.work_a,
                work_b: &mut self.work_b,
                spans_a: &mut self.spans_a,
                spans_b: &mut self.spans_b,
                out_cursor: 0,
                cached_track_id: self.cached_track_id,
                cached_gop_idx: self.cached_gop_idx,
                cached_gop_off: self.cached_gop_off,
                cached_gop_len: self.cached_gop_len,
                cached_gop_tag: self.cached_gop_tag,
            };
            let res = f(&mut sc);
            (
                res,
                sc.cached_track_id,
                sc.cached_gop_idx,
                sc.cached_gop_off,
                sc.cached_gop_len,
                sc.cached_gop_tag,
            )
        };
        self.cached_track_id = track_id;
        self.cached_gop_idx = gop_idx;
        self.cached_gop_off = gop_off;
        self.cached_gop_len = gop_len;
        self.cached_gop_tag = gop_tag;
        res
    }

    /// Invalidates all cached LZ4 GOP blocks (call when switching assets).
    #[inline]
    pub fn invalidate_cache(&mut self) {
        self.cached_track_id = [usize::MAX; LZ4_CACHE_SLOTS];
        self.cached_gop_idx = [u32::MAX; LZ4_CACHE_SLOTS];
        self.cached_gop_off = [0; LZ4_CACHE_SLOTS];
        self.cached_gop_len = [0; LZ4_CACHE_SLOTS];
        self.cached_gop_tag = [0; LZ4_CACHE_SLOTS];
    }
}

// ── GOP Track Zero-Alloc Validation & O(1) Seeking ───────────────────────────

/// Parsed view of a `VA01 v5` GOP-encoded `PathMorph` track section.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GopTrackRef<'a> {
    #[cfg(feature = "alloc")]
    pub total_frames: usize,
    pub gop_count: usize,
    pub seek_table: &'a [u8],
    pub payloads: &'a [u8],
}

impl<'a> GopTrackRef<'a> {
    /// Parses and validates a GOP track header (O(1) on parse; does not decompress blocks).
    pub(crate) fn parse(bytes: &'a [u8], codec: CodecConfig, dur_ms: u32) -> Result<(Self, usize), IrError> {
        let mut r = QReader::new(bytes);
        let total_frames = r.var_u32()? as usize;
        if total_frames == 0 || total_frames > MAX_KEYFRAMES {
            return Err(IrError::LimitExceeded("gop_frames"));
        }
        let gop_size = r.u8()?;
        if gop_size == 0 || gop_size > MAX_GOP_SIZE {
            return Err(IrError::InvalidRange);
        }
        let gop_count = r.var_u32()? as usize;
        if gop_count == 0 || gop_count > total_frames {
            return Err(IrError::InvalidRange);
        }
        let seek_len = gop_count.checked_mul(8).ok_or(IrError::InvalidRange)?;
        let seek_table = r.sub_slice(seek_len)?;
        let payloads_len = r.var_u32()? as usize;
        let payloads = r.sub_slice(payloads_len)?;

        // Validate monotonic seek table entries and payload bounds.
        let mut prev_t = 0u32;
        for g in 0..gop_count {
            let start_t = read_u32_at(seek_table, g * 8)?;
            let byte_off = read_u32_at(seek_table, g * 8 + 4)? as usize;
            if (g > 0 && start_t < prev_t) || start_t > dur_ms || byte_off >= payloads.len() {
                return Err(IrError::InvalidRange);
            }
            prev_t = start_t;
            // Quick header check of each GOP block.
            let mut gr = QReader::new(&payloads[byte_off..]);
            let raw_len = gr.var_u32()? as usize;
            if raw_len == 0 || raw_len > MAX_GOP_RAW_BYTES {
                return Err(IrError::LimitExceeded("gop_raw_bytes"));
            }
            match codec.block {
                BlockCompression::None => {
                    let _ = gr.sub_slice(raw_len)?;
                },
                BlockCompression::Lz4 => {
                    let comp_len = gr.var_u32()? as usize;
                    let _ = gr.sub_slice(comp_len)?;
                },
            }
        }

        Ok((
            Self {
                #[cfg(feature = "alloc")]
                total_frames,
                gop_count,
                seek_table,
                payloads,
            },
            r.pos,
        ))
    }

    /// Parses a previously validated GOP track header in O(1) without scanning all GOP payloads.
    pub(crate) fn parse_fast(bytes: &'a [u8]) -> Result<(Self, usize), IrError> {
        let mut r = QReader::new(bytes);
        let total_frames = r.var_u32()? as usize;
        if total_frames == 0 || total_frames > MAX_KEYFRAMES {
            return Err(IrError::LimitExceeded("gop_frames"));
        }
        let gop_size = r.u8()?;
        if gop_size == 0 || gop_size > MAX_GOP_SIZE {
            return Err(IrError::InvalidRange);
        }
        let gop_count = r.var_u32()? as usize;
        if gop_count == 0 || gop_count > total_frames {
            return Err(IrError::InvalidRange);
        }
        let seek_len = gop_count.checked_mul(8).ok_or(IrError::InvalidRange)?;
        let seek_table = r.sub_slice(seek_len)?;
        let payloads_len = r.var_u32()? as usize;
        let payloads = r.sub_slice(payloads_len)?;
        Ok((
            Self {
                #[cfg(feature = "alloc")]
                total_frames,
                gop_count,
                seek_table,
                payloads,
            },
            r.pos,
        ))
    }

    /// Binary-searches the GOP seek table in O(log G) for the GOP covering `local_ms`.
    pub(crate) fn find_gop(
        &self,
        local_ms: u32,
        is_before_start: bool,
    ) -> Result<(usize, u32, usize, bool), IrError> {
        let first_t = read_u32_at(self.seek_table, 0)?;
        if local_ms < first_t || (is_before_start && local_ms == first_t) {
            let byte_off = read_u32_at(self.seek_table, 4)? as usize;
            return Ok((0, first_t, byte_off, true));
        }
        let mut lo = 0usize;
        let mut hi = self.gop_count;
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            let mid_t = read_u32_at(self.seek_table, mid * 8)?;
            if mid_t <= local_ms {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let start_t = read_u32_at(self.seek_table, lo * 8)?;
        let byte_off = read_u32_at(self.seek_table, lo * 8 + 4)? as usize;
        Ok((lo, start_t, byte_off, false))
    }

    /// Resolves a zero-RAM direct iterator (`QPathIntra` or `QPathGop1Hop` with `BlockCompression::None`).
    pub(crate) fn resolve_direct(
        &self,
        local_ms: u32,
        is_before_start: bool,
        codec: CodecConfig,
    ) -> Result<Gop1HopIter<'a>, IrError> {
        if codec.requires_stream_scratch() {
            return Err(IrError::CodecRequiresScratch);
        }
        let (_gop_idx, gop_start_t, byte_off, pin_first) = self.find_gop(local_ms, is_before_start)?;
        let mut gr = QReader::new(&self.payloads[byte_off..]);
        let raw_len = gr.var_u32()? as usize;
        let gop_raw = gr.sub_slice(raw_len)?;
        let (frame_idx, iframe_slice, target_slice) =
            locate_frame_in_gop(gop_raw, gop_start_t, local_ms, pin_first)?;
        if frame_idx == 0 || matches!(codec.path_codec, PathCodec::QPathIntra) {
            Gop1HopIter::from_iframe(target_slice, codec.quant_shift)
        } else {
            Gop1HopIter::from_pframe(iframe_slice, target_slice, codec.quant_shift)
        }
    }

    /// Resolves ANY `VA01 v5` GOP codec (including `QPathGopChain` and `BlockCompression::Lz4`) into
    /// `scratch.out_cmds`, returning `(start, len)` inside `scratch.out_cmds`.
    pub(crate) fn resolve_into_scratch(
        &self,
        track_id: usize,
        local_ms: u32,
        is_before_start: bool,
        codec: CodecConfig,
        scratch: &mut StreamCodecScratch<'_>,
    ) -> Result<(usize, usize), IrError> {
        let (gop_idx, gop_start_t, byte_off, pin_first) = self.find_gop(local_ms, is_before_start)?;

        // Obtain uncompressed GOP bytes (either directly in Flash or via 2-slot cached LZ4 buffer).
        let gop_raw: &[u8] = match codec.block {
            BlockCompression::None => {
                let mut gr = QReader::new(&self.payloads[byte_off..]);
                let raw_len = gr.var_u32()? as usize;
                gr.sub_slice(raw_len)?
            },
            BlockCompression::Lz4 => {
                let mut gr = QReader::new(&self.payloads[byte_off..]);
                let raw_len = gr.var_u32()? as usize;
                let comp_len = gr.var_u32()? as usize;
                let comp = gr.sub_slice(comp_len)?;

                // Fingerprint GOP block source slice + full compressed bytes in 8-byte chunks so
                // switching assets (even at the same recycled buffer address) never hits stale LZ4 data.
                let mut gop_tag = 0xcbf2_9ce4_8422_2325u64;
                for v in [comp.as_ptr() as usize as u64, comp.len() as u64, raw_len as u64] {
                    gop_tag = (gop_tag ^ v).wrapping_mul(0x0100_0000_01b3);
                }
                let (chunks, rem) = comp.as_chunks::<8>();
                for c in chunks {
                    gop_tag = (gop_tag ^ u64::from_le_bytes(*c)).wrapping_mul(0x0100_0000_01b3);
                }
                for &b in rem {
                    gop_tag = (gop_tag ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
                }

                let mut hit_slot = None;
                for s in 0..LZ4_CACHE_SLOTS {
                    if scratch.cached_track_id[s] == track_id
                        && scratch.cached_gop_idx[s] == gop_idx as u32
                        && scratch.cached_gop_tag[s] == gop_tag
                    {
                        hit_slot = Some(s);
                        break;
                    }
                }
                let slot = if let Some(s) = hit_slot {
                    s
                } else {
                    if raw_len > scratch.lz4_buf.len() {
                        return Err(IrError::ScratchTooSmall);
                    }
                    let half = scratch.lz4_buf.len() / LZ4_CACHE_SLOTS;
                    let (target_slot, off) = if raw_len <= half && half > 0 {
                        // If slot 0 previously spanned across half, evict slot 0 first.
                        if scratch.cached_gop_off[0] + scratch.cached_gop_len[0] > half {
                            scratch.cached_track_id[0] = usize::MAX;
                            scratch.cached_gop_idx[0] = u32::MAX;
                            scratch.cached_gop_off[0] = 0;
                            scratch.cached_gop_len[0] = 0;
                            scratch.cached_gop_tag[0] = 0;
                        }
                        let s = track_id % LZ4_CACHE_SLOTS;
                        (s, s * half)
                    } else {
                        // Large GOP occupies full lz4_buf; evict secondary slot.
                        for s in 1..LZ4_CACHE_SLOTS {
                            scratch.cached_track_id[s] = usize::MAX;
                            scratch.cached_gop_idx[s] = u32::MAX;
                            scratch.cached_gop_off[s] = 0;
                            scratch.cached_gop_len[s] = 0;
                            scratch.cached_gop_tag[s] = 0;
                        }
                        (0, 0)
                    };
                    // Invalidate target slot BEFORE decompressing in-place so a mid-block LZ4
                    // error can never leave valid metadata pointing to partially overwritten bytes.
                    scratch.cached_track_id[target_slot] = usize::MAX;
                    scratch.cached_gop_idx[target_slot] = u32::MAX;
                    scratch.cached_gop_off[target_slot] = 0;
                    scratch.cached_gop_len[target_slot] = 0;
                    scratch.cached_gop_tag[target_slot] = 0;
                    let written = lz4::decompress_block(comp, &mut scratch.lz4_buf[off..off + raw_len])?;
                    if written != raw_len {
                        return Err(IrError::InvalidCompressedBlock);
                    }
                    scratch.cached_track_id[target_slot] = track_id;
                    scratch.cached_gop_idx[target_slot] = gop_idx as u32;
                    scratch.cached_gop_off[target_slot] = off;
                    scratch.cached_gop_len[target_slot] = raw_len;
                    scratch.cached_gop_tag[target_slot] = gop_tag;
                    target_slot
                };
                let off = scratch.cached_gop_off[slot];
                let len = scratch.cached_gop_len[slot];
                &scratch.lz4_buf[off..off + len]
            },
        };

        let (frame_idx, iframe_slice, target_slice) =
            locate_frame_in_gop(gop_raw, gop_start_t, local_ms, pin_first)?;

        let out_start = scratch.out_cursor;
        if frame_idx == 0 || matches!(codec.path_codec, PathCodec::QPathIntra | PathCodec::QPathGop1Hop) {
            let iter = if frame_idx == 0 || matches!(codec.path_codec, PathCodec::QPathIntra) {
                Gop1HopIter::from_iframe(target_slice, codec.quant_shift)?
            } else {
                Gop1HopIter::from_pframe(iframe_slice, target_slice, codec.quant_shift)?
            };
            let mut written = 0usize;
            for cmd in iter {
                let dst_idx = out_start + written;
                if dst_idx >= scratch.out_cmds.len() {
                    return Err(IrError::ScratchTooSmall);
                }
                scratch.out_cmds[dst_idx] = cmd;
                written += 1;
            }
            scratch.out_cursor = out_start + written;
            return Ok((out_start, written));
        }

        // Chained P-frame reconstruction (`QPathGopChain`): decode I-frame into integer-domain
        // `work_a`, then step P-frames 1..=frame_idx ping-ponging between (work_a, spans_a) and
        // (work_b, spans_b) without intermediate f32 rounding drift.
        let (frame_offsets, frames_data, frame_count) = parse_gop_frame_table(gop_raw)?;
        if frame_idx >= frame_count {
            return Err(IrError::InvalidRange);
        }

        let (mut cur_cmds, mut cur_contours) =
            decode_iframe_into_work(iframe_slice, codec.quant_shift, scratch.work_a, scratch.spans_a)?;
        let mut in_a = true;

        for step in 1..=frame_idx {
            let p_slice = slice_gop_frame(frame_offsets, frames_data, frame_count, step)?;
            let (next_cmds, next_contours) = if in_a {
                apply_chained_pframe(
                    p_slice,
                    codec.quant_shift,
                    &scratch.work_a[..cur_cmds],
                    &scratch.spans_a[..cur_contours],
                    scratch.work_b,
                    scratch.spans_b,
                )?
            } else {
                apply_chained_pframe(
                    p_slice,
                    codec.quant_shift,
                    &scratch.work_b[..cur_cmds],
                    &scratch.spans_b[..cur_contours],
                    scratch.work_a,
                    scratch.spans_a,
                )?
            };
            cur_cmds = next_cmds;
            cur_contours = next_contours;
            in_a = !in_a;
        }

        if out_start + cur_cmds > scratch.out_cmds.len() {
            return Err(IrError::ScratchTooSmall);
        }
        let inv = 1.0 / ((1u32 << codec.quant_shift) as f32);
        let src = if in_a {
            &scratch.work_a[..cur_cmds]
        } else {
            &scratch.work_b[..cur_cmds]
        };
        for (dst, &qcmd) in scratch.out_cmds[out_start..out_start + cur_cmds]
            .iter_mut()
            .zip(src.iter())
        {
            *dst = qcmd.to_ir(inv);
        }
        scratch.out_cursor = out_start + cur_cmds;
        Ok((out_start, cur_cmds))
    }
}

fn parse_gop_frame_table(gop_raw: &[u8]) -> Result<(&[u8], &[u8], usize), IrError> {
    let mut r = QReader::new(gop_raw);
    let frame_count = r.u8()? as usize;
    if frame_count == 0 || frame_count > MAX_GOP_SIZE as usize {
        return Err(IrError::InvalidRange);
    }
    for _ in 0..frame_count {
        let _ = r.var_u32()?;
    }
    let offsets = r.sub_slice(frame_count * 4)?;
    let frames_data = &r.bytes[r.pos..];
    Ok((offsets, frames_data, frame_count))
}

fn slice_gop_frame<'a>(
    offsets: &[u8],
    frames_data: &'a [u8],
    frame_count: usize,
    idx: usize,
) -> Result<&'a [u8], IrError> {
    let start = read_u32_at(offsets, idx * 4)? as usize;
    let end = if idx + 1 < frame_count {
        read_u32_at(offsets, (idx + 1) * 4)? as usize
    } else {
        frames_data.len()
    };
    if start > end || end > frames_data.len() {
        return Err(IrError::InvalidRange);
    }
    Ok(&frames_data[start..end])
}

fn locate_frame_in_gop(
    gop_raw: &[u8],
    gop_start_t: u32,
    local_ms: u32,
    pin_first: bool,
) -> Result<(usize, &[u8], &[u8]), IrError> {
    let mut r = QReader::new(gop_raw);
    let frame_count = r.u8()? as usize;
    if frame_count == 0 || frame_count > MAX_GOP_SIZE as usize {
        return Err(IrError::InvalidRange);
    }
    let mut acc_t = gop_start_t;
    let mut chosen = 0usize;
    for i in 0..frame_count {
        let dt = r.var_u32()?;
        acc_t = acc_t.checked_add(dt).ok_or(IrError::InvalidRange)?;
        if !pin_first && acc_t <= local_ms {
            chosen = i;
        }
    }
    let offsets = r.sub_slice(frame_count * 4)?;
    let frames_data = &r.bytes[r.pos..];
    let iframe_slice = slice_gop_frame(offsets, frames_data, frame_count, 0)?;
    let target_slice = slice_gop_frame(offsets, frames_data, frame_count, chosen)?;
    Ok((chosen, iframe_slice, target_slice))
}

fn decode_iframe_into_work(
    iframe_bytes: &[u8],
    quant_shift: u8,
    dst_cmds: &mut [QPathCmd],
    dst_spans: &mut [(u32, u32)],
) -> Result<(usize, usize), IrError> {
    let (count, offsets, data) = parse_iframe_table(iframe_bytes)?;
    if count > dst_spans.len() {
        return Err(IrError::ScratchTooSmall);
    }
    let mut cmd_pos = 0usize;
    for (i, span) in dst_spans.iter_mut().enumerate().take(count) {
        let s0 = read_u32_at(offsets, i * 4)? as usize;
        let s1 = read_u32_at(offsets, (i + 1) * 4)? as usize;
        if s0 > s1 || s1 > data.len() {
            return Err(IrError::InvalidRange);
        }
        let mut iter = QPathContourIter::parse(&data[s0..s1], 0, 0, quant_shift)?;
        let c_start = cmd_pos;
        let need = iter.cmd_count();
        if cmd_pos.saturating_add(need) > MAX_CMDS {
            return Err(IrError::LimitExceeded("path_cmds"));
        }
        if cmd_pos + need > dst_cmds.len() {
            return Err(IrError::ScratchTooSmall);
        }
        while let Some(cmd) = iter.try_next_qcmd()? {
            dst_cmds[cmd_pos] = cmd;
            cmd_pos += 1;
        }
        *span = (c_start as u32, (cmd_pos - c_start) as u32);
    }
    Ok((cmd_pos, count))
}

fn apply_chained_pframe(
    pframe_bytes: &[u8],
    quant_shift: u8,
    ref_cmds: &[QPathCmd],
    ref_spans: &[(u32, u32)],
    dst_cmds: &mut [QPathCmd],
    dst_spans: &mut [(u32, u32)],
) -> Result<(usize, usize), IrError> {
    let mut r = QReader::new(pframe_bytes);
    let op_count = r.var_u32()? as usize;
    if op_count > MAX_CONTOURS {
        return Err(IrError::LimitExceeded("pframe_ops"));
    }
    if op_count > dst_spans.len() {
        return Err(IrError::ScratchTooSmall);
    }
    let mut cmd_pos = 0usize;

    for span in dst_spans.iter_mut().take(op_count) {
        let tag = r.u8()?;
        let c_start = cmd_pos;
        match tag {
            0 => {
                // Keep
                let ref_idx = r.var_u32()? as usize;
                let &(rs, rl) = ref_spans.get(ref_idx).ok_or(IrError::InvalidRange)?;
                let src = &ref_cmds[rs as usize..(rs + rl) as usize];
                if cmd_pos.saturating_add(src.len()) > MAX_CMDS {
                    return Err(IrError::LimitExceeded("path_cmds"));
                }
                if cmd_pos + src.len() > dst_cmds.len() {
                    return Err(IrError::ScratchTooSmall);
                }
                dst_cmds[cmd_pos..cmd_pos + src.len()].copy_from_slice(src);
                cmd_pos += src.len();
            },
            1 => {
                // Translate in exact integer quantized domain
                let ref_idx = r.var_u32()? as usize;
                let dx = r.zz_i32()?;
                let dy = r.zz_i32()?;
                let &(rs, rl) = ref_spans.get(ref_idx).ok_or(IrError::InvalidRange)?;
                let src = &ref_cmds[rs as usize..(rs + rl) as usize];
                if cmd_pos.saturating_add(src.len()) > MAX_CMDS {
                    return Err(IrError::LimitExceeded("path_cmds"));
                }
                if cmd_pos + src.len() > dst_cmds.len() {
                    return Err(IrError::ScratchTooSmall);
                }
                for &cmd in src {
                    dst_cmds[cmd_pos] = cmd.translate(dx, dy);
                    cmd_pos += 1;
                }
            },
            2 => {
                // MorphDelta: exact integer quantized residual added to ref contour
                let ref_idx = r.var_u32()? as usize;
                let &(rs, rl) = ref_spans.get(ref_idx).ok_or(IrError::InvalidRange)?;
                let src = &ref_cmds[rs as usize..(rs + rl) as usize];
                if cmd_pos.saturating_add(src.len()) > MAX_CMDS {
                    return Err(IrError::LimitExceeded("path_cmds"));
                }
                if cmd_pos + src.len() > dst_cmds.len() {
                    return Err(IrError::ScratchTooSmall);
                }
                for &cmd in src {
                    dst_cmds[cmd_pos] = match cmd {
                        QPathCmd::MoveTo(x, y) => {
                            let dx = r.zz_i32()?;
                            let dy = r.zz_i32()?;
                            QPathCmd::MoveTo(x.wrapping_add(dx), y.wrapping_add(dy))
                        },
                        QPathCmd::LineTo(x, y) => {
                            let dx = r.zz_i32()?;
                            let dy = r.zz_i32()?;
                            QPathCmd::LineTo(x.wrapping_add(dx), y.wrapping_add(dy))
                        },
                        QPathCmd::QuadTo(x1, y1, x2, y2) => {
                            let dx1 = r.zz_i32()?;
                            let dy1 = r.zz_i32()?;
                            let dx2 = r.zz_i32()?;
                            let dy2 = r.zz_i32()?;
                            QPathCmd::QuadTo(
                                x1.wrapping_add(dx1),
                                y1.wrapping_add(dy1),
                                x2.wrapping_add(dx2),
                                y2.wrapping_add(dy2),
                            )
                        },
                        QPathCmd::CubicTo(x1, y1, x2, y2, x3, y3) => {
                            let dx1 = r.zz_i32()?;
                            let dy1 = r.zz_i32()?;
                            let dx2 = r.zz_i32()?;
                            let dy2 = r.zz_i32()?;
                            let dx3 = r.zz_i32()?;
                            let dy3 = r.zz_i32()?;
                            QPathCmd::CubicTo(
                                x1.wrapping_add(dx1),
                                y1.wrapping_add(dy1),
                                x2.wrapping_add(dx2),
                                y2.wrapping_add(dy2),
                                x3.wrapping_add(dx3),
                                y3.wrapping_add(dy3),
                            )
                        },
                        QPathCmd::Close => QPathCmd::Close,
                    };
                    cmd_pos += 1;
                }
            },
            3 => {
                // New QPath contour
                let len = r.var_u32()? as usize;
                let slice = r.sub_slice(len)?;
                let mut iter = QPathContourIter::parse(slice, 0, 0, quant_shift)?;
                if cmd_pos.saturating_add(iter.cmd_count()) > MAX_CMDS {
                    return Err(IrError::LimitExceeded("path_cmds"));
                }
                if cmd_pos + iter.cmd_count() > dst_cmds.len() {
                    return Err(IrError::ScratchTooSmall);
                }
                while let Some(cmd) = iter.try_next_qcmd()? {
                    dst_cmds[cmd_pos] = cmd;
                    cmd_pos += 1;
                }
            },
            t => return Err(IrError::InvalidTag("pframe_op", t)),
        }
        *span = (c_start as u32, (cmd_pos - c_start) as u32);
    }
    if r.pos != r.bytes.len() {
        return Err(IrError::InvalidRange);
    }

    Ok((cmd_pos, op_count))
}

// ── Alloc Encoder & Decoder (used by CompiledAsset::encode_with_codec / decode) ─

#[cfg(feature = "alloc")]
#[derive(Clone, PartialEq, Eq)]
struct QuantizedContour {
    is_closed: bool,
    x0: i32,
    y0: i32,
    tags: Vec<u8>,
    /// Absolute quantized coordinates after MoveTo: 2 per LineTo, 4 per QuadTo, 6 per CubicTo.
    coords: Vec<i32>,
}

#[cfg(feature = "alloc")]
impl QuantizedContour {
    fn encode_qpath(&self) -> Option<Vec<u8>> {
        let seg_count = self.tags.len();
        let mut out = Vec::with_capacity(8 + self.coords.len() * 2);
        push_var_u32(&mut out, ((seg_count as u32) << 1) | u32::from(self.is_closed));
        push_zz_i32(&mut out, self.x0);
        push_zz_i32(&mut out, self.y0);

        let tag_len = (seg_count * 2).div_ceil(8);
        let tag_start = out.len();
        out.resize(tag_start + tag_len, 0);
        for (i, &t) in self.tags.iter().enumerate() {
            let bit_pos = i * 2;
            out[tag_start + (bit_pos >> 3)] |= (t & 0x03) << (bit_pos & 7);
        }

        let mut cx = self.x0;
        let mut cy = self.y0;
        let mut ci = 0usize;
        for &t in &self.tags {
            match t {
                0 => {
                    let x = self.coords[ci];
                    let y = self.coords[ci + 1];
                    ci += 2;
                    push_zz_i32(&mut out, x.checked_sub(cx)?);
                    push_zz_i32(&mut out, y.checked_sub(cy)?);
                    cx = x;
                    cy = y;
                },
                1 => {
                    let x1 = self.coords[ci];
                    let y1 = self.coords[ci + 1];
                    let x2 = self.coords[ci + 2];
                    let y2 = self.coords[ci + 3];
                    ci += 4;
                    push_zz_i32(&mut out, x1.checked_sub(cx)?);
                    push_zz_i32(&mut out, y1.checked_sub(cy)?);
                    push_zz_i32(&mut out, x2.checked_sub(x1)?);
                    push_zz_i32(&mut out, y2.checked_sub(y1)?);
                    cx = x2;
                    cy = y2;
                },
                _ => {
                    let x1 = self.coords[ci];
                    let y1 = self.coords[ci + 1];
                    let x2 = self.coords[ci + 2];
                    let y2 = self.coords[ci + 3];
                    let x3 = self.coords[ci + 4];
                    let y3 = self.coords[ci + 5];
                    ci += 6;
                    push_zz_i32(&mut out, x1.checked_sub(cx)?);
                    push_zz_i32(&mut out, y1.checked_sub(cy)?);
                    push_zz_i32(&mut out, x2.checked_sub(x1)?);
                    push_zz_i32(&mut out, y2.checked_sub(y1)?);
                    push_zz_i32(&mut out, x3.checked_sub(x2)?);
                    push_zz_i32(&mut out, y3.checked_sub(y2)?);
                    cx = x3;
                    cy = y3;
                },
            }
        }
        Some(out)
    }

    /// Checks whether `self` equals `other` shifted by `(dx, dy)`.
    fn translation_from(&self, other: &Self) -> Option<(i32, i32)> {
        if self.is_closed != other.is_closed || self.tags != other.tags {
            return None;
        }
        let dx = self.x0.checked_sub(other.x0)?;
        let dy = self.y0.checked_sub(other.y0)?;
        for (a, b) in self
            .coords
            .as_chunks::<2>()
            .0
            .iter()
            .zip(other.coords.as_chunks::<2>().0.iter())
        {
            if a[0].checked_sub(b[0])? != dx || a[1].checked_sub(b[1])? != dy {
                return None;
            }
        }
        Some((dx, dy))
    }

    fn encode_morph_delta_from(&self, other: &Self, ref_idx: usize) -> Option<Vec<u8>> {
        if self.is_closed != other.is_closed || self.tags != other.tags {
            return None;
        }
        let mut out = Vec::with_capacity(4 + self.coords.len() * 2);
        out.push(2); // MorphDelta
        push_var_u32(&mut out, ref_idx as u32);
        push_zz_i32(&mut out, self.x0.checked_sub(other.x0)?);
        push_zz_i32(&mut out, self.y0.checked_sub(other.y0)?);
        for (&a, &b) in self.coords.iter().zip(other.coords.iter()) {
            push_zz_i32(&mut out, a.checked_sub(b)?);
        }
        Some(out)
    }
}

#[cfg(feature = "alloc")]
fn split_quantize_contours(cmds: &[IrPathCmd], scale: f32) -> Option<Vec<QuantizedContour>> {
    let mut contours = Vec::new();
    let mut cur: Option<QuantizedContour> = None;
    let mut subpath_start: Option<(i32, i32)> = None;

    fn ensure_contour(
        cur: &mut Option<QuantizedContour>,
        subpath_start: Option<(i32, i32)>,
    ) -> Option<&mut QuantizedContour> {
        if cur.is_none()
            && let Some((sx, sy)) = subpath_start
        {
            *cur = Some(QuantizedContour {
                is_closed: false,
                x0: sx,
                y0: sy,
                tags: Vec::new(),
                coords: Vec::new(),
            });
        }
        cur.as_mut()
    }

    for &cmd in cmds {
        match cmd {
            IrPathCmd::MoveTo(x, y) => {
                if let Some(c) = cur.take() {
                    contours.push(c);
                }
                let qx = checked_quantize_f32(x, scale)?;
                let qy = checked_quantize_f32(y, scale)?;
                subpath_start = Some((qx, qy));
                cur = Some(QuantizedContour {
                    is_closed: false,
                    x0: qx,
                    y0: qy,
                    tags: Vec::new(),
                    coords: Vec::new(),
                });
            },
            IrPathCmd::LineTo(x, y) => {
                let qx = checked_quantize_f32(x, scale)?;
                let qy = checked_quantize_f32(y, scale)?;
                if let Some(c) = ensure_contour(&mut cur, subpath_start) {
                    c.tags.push(0);
                    c.coords.push(qx);
                    c.coords.push(qy);
                }
            },
            IrPathCmd::QuadTo(x1, y1, x2, y2) => {
                let qx1 = checked_quantize_f32(x1, scale)?;
                let qy1 = checked_quantize_f32(y1, scale)?;
                let qx2 = checked_quantize_f32(x2, scale)?;
                let qy2 = checked_quantize_f32(y2, scale)?;
                if let Some(c) = ensure_contour(&mut cur, subpath_start) {
                    c.tags.push(1);
                    c.coords.push(qx1);
                    c.coords.push(qy1);
                    c.coords.push(qx2);
                    c.coords.push(qy2);
                }
            },
            IrPathCmd::CubicTo(x1, y1, x2, y2, x3, y3) => {
                let qx1 = checked_quantize_f32(x1, scale)?;
                let qy1 = checked_quantize_f32(y1, scale)?;
                let qx2 = checked_quantize_f32(x2, scale)?;
                let qy2 = checked_quantize_f32(y2, scale)?;
                let qx3 = checked_quantize_f32(x3, scale)?;
                let qy3 = checked_quantize_f32(y3, scale)?;
                if let Some(c) = ensure_contour(&mut cur, subpath_start) {
                    c.tags.push(2);
                    c.coords.push(qx1);
                    c.coords.push(qy1);
                    c.coords.push(qx2);
                    c.coords.push(qy2);
                    c.coords.push(qx3);
                    c.coords.push(qy3);
                }
            },
            IrPathCmd::Close => {
                if let Some(mut c) = cur.take() {
                    c.is_closed = true;
                    contours.push(c);
                }
            },
        }
    }
    if let Some(c) = cur.take() {
        contours.push(c);
    }
    if contours.len() > MAX_CONTOURS {
        return None;
    }
    Some(contours)
}

#[cfg(feature = "alloc")]
fn encode_iframe_contours(contours: &[QuantizedContour]) -> Option<Vec<u8>> {
    if contours.len() > MAX_CONTOURS {
        return None;
    }
    let mut encoded: Vec<Vec<u8>> = Vec::with_capacity(contours.len());
    for c in contours {
        encoded.push(c.encode_qpath()?);
    }
    let mut out = Vec::new();
    push_var_u32(&mut out, contours.len() as u32);
    let mut off = 0u32;
    out.extend_from_slice(&off.to_le_bytes());
    for e in &encoded {
        off = off.checked_add(e.len() as u32)?;
        out.extend_from_slice(&off.to_le_bytes());
    }
    for e in encoded.drain(..) {
        out.extend_from_slice(&e);
    }
    Some(out)
}

#[cfg(feature = "alloc")]
fn encode_pframe_contours(
    cur: &[QuantizedContour],
    ref_contours: &[QuantizedContour],
    allow_morph_delta: bool,
) -> Option<Vec<u8>> {
    if cur.len() > MAX_CONTOURS {
        return None;
    }
    let mut out = Vec::new();
    push_var_u32(&mut out, cur.len() as u32);

    for c in cur {
        // 1. Exact contour match (`Keep`)
        if let Some(idx) = ref_contours.iter().position(|r| r == c) {
            out.push(0);
            push_var_u32(&mut out, idx as u32);
            continue;
        }
        // 2. Rigid translation match (`Translate`)
        let mut trans_match: Option<(usize, i32, i32)> = None;
        for (idx, r) in ref_contours.iter().enumerate() {
            if let Some((dx, dy)) = c.translation_from(r) {
                trans_match = Some((idx, dx, dy));
                break;
            }
        }
        if let Some((idx, dx, dy)) = trans_match {
            out.push(1);
            push_var_u32(&mut out, idx as u32);
            push_zz_i32(&mut out, dx);
            push_zz_i32(&mut out, dy);
            continue;
        }

        let new_bytes = c.encode_qpath()?;
        // 3. Same-topology control-point residual (`MorphDelta`, chained mode only): pick smallest!
        if allow_morph_delta {
            let mut best_delta: Option<Vec<u8>> = None;
            let mut best_len = 1 + 4 + new_bytes.len();
            for (idx, r) in ref_contours.iter().enumerate() {
                if let Some(d) = c.encode_morph_delta_from(r, idx)
                    && d.len() < best_len
                {
                    best_len = d.len();
                    best_delta = Some(d);
                }
            }
            if let Some(delta) = best_delta {
                out.extend_from_slice(&delta);
                continue;
            }
        }

        // 4. Fallback: `New` QPath contour
        out.push(3);
        push_var_u32(&mut out, new_bytes.len() as u32);
        out.extend_from_slice(&new_bytes);
    }
    Some(out)
}

#[cfg(feature = "alloc")]
fn assemble_raw_gop(gop_kfs: &[crate::scene::IrKeyframe], frame_blobs: &[Vec<u8>]) -> Vec<u8> {
    let mut raw_gop = Vec::new();
    raw_gop.push(gop_kfs.len() as u8);
    let mut prev_t = gop_kfs[0].time_ms;
    for kf in gop_kfs {
        push_var_u32(&mut raw_gop, kf.time_ms.saturating_sub(prev_t));
        prev_t = kf.time_ms;
    }
    let mut f_off = 0u32;
    for blob in frame_blobs {
        raw_gop.extend_from_slice(&f_off.to_le_bytes());
        f_off += blob.len() as u32;
    }
    for blob in frame_blobs {
        raw_gop.extend_from_slice(blob);
    }
    raw_gop
}

/// Encodes a discrete `IrChannel::PathMorph` keyframe sequence as a `VA01 v5` GOP stream.
///
/// Returns `None` if any frame exceeds decoder limits (`MAX_CONTOURS`, `MAX_GOP_RAW_BYTES`, or
/// quantized coordinate bounds), allowing the caller to fall back to `track_encoding = 0`.
#[cfg(feature = "alloc")]
pub(crate) fn encode_gop_track(
    keyframes: &[crate::scene::IrKeyframe],
    codec: CodecConfig,
    gop_size: u8,
) -> Option<Vec<u8>> {
    let gop_size = gop_size.clamp(1, MAX_GOP_SIZE) as usize;
    let scale = (1u32 << codec.quant_shift) as f32;
    let total_frames = keyframes.len();
    if total_frames == 0 || total_frames > MAX_KEYFRAMES {
        return None;
    }

    // Pre-quantize all frames and enforce per-frame contour limits up front.
    let mut quantized_frames: Vec<Vec<QuantizedContour>> = Vec::with_capacity(total_frames);
    for kf in keyframes {
        let cmds = match &kf.value {
            crate::scene::IrTrackValue::PathCmds(c) => c.as_slice(),
            _ => &[],
        };
        quantized_frames.push(split_quantize_contours(cmds, scale)?);
    }

    let mut seek_table: Vec<(u32, u32)> = Vec::new();
    let mut payloads: Vec<u8> = Vec::new();

    let mut start = 0usize;
    while start < total_frames {
        let gop_start_t = keyframes[start].time_ms;
        let gop_byte_off = u32::try_from(payloads.len()).ok()?;
        let mut frame_blobs: Vec<Vec<u8>> = Vec::with_capacity(gop_size);
        let iframe_contours = &quantized_frames[start];
        let iframe_blob = encode_iframe_contours(iframe_contours)?;
        frame_blobs.push(iframe_blob);
        // Check single-frame GOP fits within decoder limit.
        let mut est_raw_bytes = 1 + 5 + 4 + frame_blobs[0].len();
        if est_raw_bytes > MAX_GOP_RAW_BYTES
            && assemble_raw_gop(&keyframes[start..start + 1], &frame_blobs).len() > MAX_GOP_RAW_BYTES
        {
            return None;
        }

        let mut end = start + 1;
        while end < total_frames && (end - start) < gop_size {
            let q_contours = &quantized_frames[end];
            let blob = match codec.path_codec {
                PathCodec::QPathIntra => encode_iframe_contours(q_contours)?,
                PathCodec::QPathGop1Hop => encode_pframe_contours(q_contours, iframe_contours, false)?,
                PathCodec::QPathGopChain => {
                    encode_pframe_contours(q_contours, &quantized_frames[end - 1], true)?
                },
                _ => encode_iframe_contours(q_contours)?,
            };
            let next_est = est_raw_bytes + 5 + 4 + blob.len();
            if next_est > MAX_GOP_RAW_BYTES {
                // Split GOP early so the decoded GOP never exceeds `MAX_GOP_RAW_BYTES`.
                break;
            }
            est_raw_bytes = next_est;
            frame_blobs.push(blob);
            end += 1;
        }

        let raw_gop = assemble_raw_gop(&keyframes[start..end], &frame_blobs);
        if raw_gop.is_empty() || raw_gop.len() > MAX_GOP_RAW_BYTES {
            return None;
        }
        seek_table.push((gop_start_t, gop_byte_off));
        push_var_u32(&mut payloads, raw_gop.len() as u32);
        match codec.block {
            BlockCompression::None => {
                payloads.extend_from_slice(&raw_gop);
            },
            BlockCompression::Lz4 => {
                let comp = lz4::compress_block(&raw_gop);
                push_var_u32(&mut payloads, comp.len() as u32);
                payloads.extend_from_slice(&comp);
            },
        }
        start = end;
    }

    let mut out = Vec::new();
    push_var_u32(&mut out, total_frames as u32);
    out.push(gop_size as u8);
    push_var_u32(&mut out, seek_table.len() as u32);
    for (st, off) in seek_table {
        out.extend_from_slice(&st.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
    }
    push_var_u32(&mut out, payloads.len() as u32);
    out.extend_from_slice(&payloads);
    Some(out)
}

/// Decodes a `VA01 v5` GOP track back into owned [`crate::scene::IrKeyframe`]s for [`crate::CompiledAsset`].
#[cfg(feature = "alloc")]
pub(crate) fn decode_gop_track_owned(
    bytes: &[u8],
    codec: CodecConfig,
    dur_ms: u32,
) -> Result<(Vec<crate::scene::IrKeyframe>, usize), IrError> {
    let (track, consumed) = GopTrackRef::parse(bytes, codec, dur_ms)?;
    let mut keyframes = Vec::with_capacity(track.total_frames);
    let mut lz4_buf: Vec<u8> = Vec::new();
    let inv = 1.0 / ((1u32 << codec.quant_shift) as f32);

    for g in 0..track.gop_count {
        let gop_start_t = read_u32_at(track.seek_table, g * 8)?;
        let byte_off = read_u32_at(track.seek_table, g * 8 + 4)? as usize;
        let mut gr = QReader::new(&track.payloads[byte_off..]);
        let raw_len = gr.var_u32()? as usize;
        let gop_raw: &[u8] = match codec.block {
            BlockCompression::None => gr.sub_slice(raw_len)?,
            BlockCompression::Lz4 => {
                let comp_len = gr.var_u32()? as usize;
                let comp = gr.sub_slice(comp_len)?;
                lz4_buf.resize(raw_len, 0);
                let written = lz4::decompress_block(comp, &mut lz4_buf)?;
                if written != raw_len {
                    return Err(IrError::InvalidCompressedBlock);
                }
                &lz4_buf[..raw_len]
            },
        };

        let mut r = QReader::new(gop_raw);
        let frame_count = r.u8()? as usize;
        if frame_count == 0
            || frame_count > MAX_GOP_SIZE as usize
            || keyframes.len().saturating_add(frame_count) > track.total_frames
        {
            return Err(IrError::InvalidRange);
        }
        let mut times = Vec::with_capacity(frame_count);
        let mut acc_t = gop_start_t;
        for _ in 0..frame_count {
            let dt = r.var_u32()?;
            acc_t = acc_t.checked_add(dt).ok_or(IrError::InvalidRange)?;
            if acc_t > dur_ms {
                return Err(IrError::InvalidRange);
            }
            times.push(acc_t);
        }
        let offsets = r.sub_slice(frame_count * 4)?;
        let frames_data = &r.bytes[r.pos..];
        let iframe_slice = slice_gop_frame(offsets, frames_data, frame_count, 0)?;

        // For chained P-frames, maintain previous frame in exact integer quantized coordinates.
        let mut prev_qcmds: Vec<QPathCmd> = Vec::new();
        let mut prev_spans: Vec<(u32, u32)> = Vec::new();

        for (fi, &time_ms) in times.iter().enumerate() {
            let f_slice = slice_gop_frame(offsets, frames_data, frame_count, fi)?;
            let cmds: Vec<IrPathCmd> = if fi == 0 || matches!(codec.path_codec, PathCodec::QPathIntra) {
                let (c_count, c_offs, c_data) = parse_iframe_table(f_slice)?;
                let mut out_qcmds = Vec::new();
                let mut out_spans = Vec::with_capacity(c_count);
                for ci in 0..c_count {
                    let s0 = read_u32_at(c_offs, ci * 4)? as usize;
                    let s1 = read_u32_at(c_offs, (ci + 1) * 4)? as usize;
                    if s0 > s1 || s1 > c_data.len() {
                        return Err(IrError::InvalidRange);
                    }
                    let c_start = out_qcmds.len() as u32;
                    let mut iter = QPathContourIter::parse(&c_data[s0..s1], 0, 0, codec.quant_shift)?;
                    if out_qcmds.len().saturating_add(iter.cmd_count()) > MAX_CMDS {
                        return Err(IrError::LimitExceeded("path_cmds"));
                    }
                    while let Some(qcmd) = iter.try_next_qcmd()? {
                        out_qcmds.push(qcmd);
                    }
                    out_spans.push((c_start, out_qcmds.len() as u32 - c_start));
                }
                let out_ir: Vec<IrPathCmd> = out_qcmds.iter().map(|q| q.to_ir(inv)).collect();
                if matches!(codec.path_codec, PathCodec::QPathGopChain) {
                    prev_qcmds = out_qcmds;
                    prev_spans = out_spans;
                }
                out_ir
            } else if matches!(codec.path_codec, PathCodec::QPathGop1Hop) {
                Gop1HopIter::from_pframe(iframe_slice, f_slice, codec.quant_shift)?.collect()
            } else {
                // QPathGopChain owned decode in exact integer quantized domain
                let mut pr = QReader::new(f_slice);
                let op_count = pr.var_u32()? as usize;
                if op_count > MAX_CONTOURS {
                    return Err(IrError::LimitExceeded("pframe_ops"));
                }
                let mut out_qcmds = Vec::with_capacity(prev_qcmds.len().min(MAX_CMDS));
                let mut out_spans = Vec::with_capacity(op_count);
                for _ in 0..op_count {
                    let tag = pr.u8()?;
                    let c_start = out_qcmds.len() as u32;
                    match tag {
                        0 => {
                            let ref_idx = pr.var_u32()? as usize;
                            let &(rs, rl) = prev_spans.get(ref_idx).ok_or(IrError::InvalidRange)?;
                            let rl_u = rl as usize;
                            if out_qcmds.len().saturating_add(rl_u) > MAX_CMDS {
                                return Err(IrError::LimitExceeded("path_cmds"));
                            }
                            out_qcmds.extend_from_slice(&prev_qcmds[rs as usize..(rs as usize + rl_u)]);
                        },
                        1 => {
                            let ref_idx = pr.var_u32()? as usize;
                            let dx = pr.zz_i32()?;
                            let dy = pr.zz_i32()?;
                            let &(rs, rl) = prev_spans.get(ref_idx).ok_or(IrError::InvalidRange)?;
                            let rl_u = rl as usize;
                            if out_qcmds.len().saturating_add(rl_u) > MAX_CMDS {
                                return Err(IrError::LimitExceeded("path_cmds"));
                            }
                            for &qcmd in &prev_qcmds[rs as usize..(rs as usize + rl_u)] {
                                out_qcmds.push(qcmd.translate(dx, dy));
                            }
                        },
                        2 => {
                            let ref_idx = pr.var_u32()? as usize;
                            let &(rs, rl) = prev_spans.get(ref_idx).ok_or(IrError::InvalidRange)?;
                            let rl_u = rl as usize;
                            if out_qcmds.len().saturating_add(rl_u) > MAX_CMDS {
                                return Err(IrError::LimitExceeded("path_cmds"));
                            }
                            for &qcmd in &prev_qcmds[rs as usize..(rs as usize + rl_u)] {
                                out_qcmds.push(match qcmd {
                                    QPathCmd::MoveTo(x, y) => QPathCmd::MoveTo(
                                        x.wrapping_add(pr.zz_i32()?),
                                        y.wrapping_add(pr.zz_i32()?),
                                    ),
                                    QPathCmd::LineTo(x, y) => QPathCmd::LineTo(
                                        x.wrapping_add(pr.zz_i32()?),
                                        y.wrapping_add(pr.zz_i32()?),
                                    ),
                                    QPathCmd::QuadTo(x1, y1, x2, y2) => QPathCmd::QuadTo(
                                        x1.wrapping_add(pr.zz_i32()?),
                                        y1.wrapping_add(pr.zz_i32()?),
                                        x2.wrapping_add(pr.zz_i32()?),
                                        y2.wrapping_add(pr.zz_i32()?),
                                    ),
                                    QPathCmd::CubicTo(x1, y1, x2, y2, x3, y3) => QPathCmd::CubicTo(
                                        x1.wrapping_add(pr.zz_i32()?),
                                        y1.wrapping_add(pr.zz_i32()?),
                                        x2.wrapping_add(pr.zz_i32()?),
                                        y2.wrapping_add(pr.zz_i32()?),
                                        x3.wrapping_add(pr.zz_i32()?),
                                        y3.wrapping_add(pr.zz_i32()?),
                                    ),
                                    QPathCmd::Close => QPathCmd::Close,
                                });
                            }
                        },
                        3 => {
                            let len = pr.var_u32()? as usize;
                            let slice = pr.sub_slice(len)?;
                            let mut iter = QPathContourIter::parse(slice, 0, 0, codec.quant_shift)?;
                            if out_qcmds.len().saturating_add(iter.cmd_count()) > MAX_CMDS {
                                return Err(IrError::LimitExceeded("path_cmds"));
                            }
                            while let Some(qcmd) = iter.try_next_qcmd()? {
                                out_qcmds.push(qcmd);
                            }
                        },
                        t => return Err(IrError::InvalidTag("pframe_op", t)),
                    }
                    out_spans.push((c_start, out_qcmds.len() as u32 - c_start));
                }
                if pr.pos != pr.bytes.len() {
                    return Err(IrError::InvalidRange);
                }
                let out_ir: Vec<IrPathCmd> = out_qcmds.iter().map(|q| q.to_ir(inv)).collect();
                prev_qcmds = out_qcmds;
                prev_spans = out_spans;
                out_ir
            };

            keyframes.push(crate::scene::IrKeyframe {
                time_ms,
                value: crate::scene::IrTrackValue::PathCmds(cmds),
                easing: crate::types::IrSegEasing::Discrete,
            });
        }
    }
    if keyframes.len() != track.total_frames {
        return Err(IrError::InvalidRange);
    }

    Ok((keyframes, consumed))
}
