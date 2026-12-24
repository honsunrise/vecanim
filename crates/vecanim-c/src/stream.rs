use core::ffi::c_void;
use core::{mem, ptr, slice};

use vecanim::ir::IrPathCmd;
use vecanim::{
    AssetFlags, AssetRef, CellNode, NodeOverride, QPathCmd, SpanCallbackSurface, StreamCodecScratch,
    render_stream_tile_with_codec, render_stream_with_codec,
};

use crate::surface::CSurfaceMut;
use crate::types::{VaRenderOpts, VaSpanFn, VaStatus, VaSurface};

pub const VA_CELL_MAX_BYTES: usize = 16;
pub const VA_NODE_OVERRIDE_MAX_BYTES: usize = 512;
pub const VA_CODEC_HEADER_MAX_BYTES: usize = 256;
pub const VA_PATH_CMD_MAX_BYTES: usize = 32;

const _: () = {
    assert!(mem::size_of::<CellNode>() == VA_CELL_MAX_BYTES);
    assert!(mem::align_of::<CellNode>() <= 16);
    assert!(mem::size_of::<NodeOverride<'static>>() <= VA_NODE_OVERRIDE_MAX_BYTES);
    assert!(mem::align_of::<NodeOverride<'static>>() <= 16);
    assert!(mem::size_of::<StreamCodecScratch<'static>>() <= VA_CODEC_HEADER_MAX_BYTES);
    assert!(mem::align_of::<StreamCodecScratch<'static>>() <= 16);
    assert!(mem::size_of::<IrPathCmd>() <= VA_PATH_CMD_MAX_BYTES);
    assert!(mem::size_of::<QPathCmd>() <= VA_PATH_CMD_MAX_BYTES);
};

const STREAM_SCRATCH_MAGIC: u32 = 0x5641_5353; // "VASS"

#[repr(C)]
pub struct VaStreamScratch {
    magic: u32,
    has_codec: u32,
    cells_ptr: *mut c_void,
    cell_count: usize,
    overrides_ptr: *mut c_void,
    override_count: usize,
    codec_ptr: *mut c_void,
    clip_ptr: *mut u8,
    clip_bytes: usize,
}

#[inline]
const fn align_up(addr: usize, align: usize) -> Option<usize> {
    let mask = align - 1;
    let Some(sum) = addr.checked_add(mask) else {
        return None;
    };
    Some(sum & !mask)
}

fn carve_region<T>(cursor: &mut usize, end: usize, count: usize) -> Option<*mut T> {
    let aligned = align_up(*cursor, mem::align_of::<T>())?;
    let bytes = count.checked_mul(mem::size_of::<T>())?;
    let next = aligned.checked_add(bytes)?;
    if next > end {
        return None;
    }
    *cursor = next;
    Some(aligned as *mut T)
}

fn compute_work_bytes(
    cell_count: usize,
    override_count: usize,
    with_codec: bool,
    lz4_bytes: usize,
    max_frame_cmds: usize,
    max_contours: usize,
) -> Option<usize> {
    if cell_count == 0 {
        return None;
    }
    let mut off = 16usize; // 16-byte worst-case initial alignment slack
    off = align_up(off, mem::align_of::<CellNode>())?
        .checked_add(cell_count.checked_mul(mem::size_of::<CellNode>())?)?;
    off = align_up(off, mem::align_of::<NodeOverride<'static>>())?
        .checked_add(override_count.checked_mul(mem::size_of::<NodeOverride<'static>>())?)?;
    if with_codec {
        off = align_up(off, mem::align_of::<StreamCodecScratch<'static>>())?
            .checked_add(mem::size_of::<StreamCodecScratch<'static>>())?;
        off = off.checked_add(lz4_bytes)?;
        off = align_up(off, mem::align_of::<IrPathCmd>())?
            .checked_add(max_frame_cmds.checked_mul(mem::size_of::<IrPathCmd>())?)?;
        off = align_up(off, mem::align_of::<QPathCmd>())?
            .checked_add(max_frame_cmds.checked_mul(mem::size_of::<QPathCmd>())?)?;
        off = align_up(off, mem::align_of::<QPathCmd>())?
            .checked_add(max_frame_cmds.checked_mul(mem::size_of::<QPathCmd>())?)?;
        off = align_up(off, mem::align_of::<(u32, u32)>())?
            .checked_add(max_contours.checked_mul(mem::size_of::<(u32, u32)>())?)?;
        off = align_up(off, mem::align_of::<(u32, u32)>())?
            .checked_add(max_contours.checked_mul(mem::size_of::<(u32, u32)>())?)?;
    }
    Some(off)
}

#[unsafe(no_mangle)]
pub extern "C" fn va_stream_work_bytes(cell_count: usize, override_count: usize) -> usize {
    compute_work_bytes(cell_count, override_count, false, 0, 0, 0).unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn va_stream_codec_work_bytes(
    cell_count: usize,
    override_count: usize,
    lz4_bytes: usize,
    max_frame_cmds: usize,
    max_contours: usize,
) -> usize {
    compute_work_bytes(cell_count, override_count, true, lz4_bytes, max_frame_cmds, max_contours).unwrap_or(0)
}

/// # Safety
/// `out_scratch` must be valid for writes and `work_mem` must remain valid and exclusively
/// owned by `out_scratch` for `work_bytes` bytes across all subsequent stream render calls.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_stream_scratch_init(
    out_scratch: *mut VaStreamScratch,
    work_mem: *mut c_void,
    work_bytes: usize,
    cell_count: usize,
    override_count: usize,
) -> VaStatus {
    unsafe {
        va_stream_scratch_init_internal(
            out_scratch,
            work_mem,
            work_bytes,
            cell_count,
            override_count,
            false,
            0,
            0,
            0,
        )
    }
}

/// # Safety
/// `out_scratch` must be valid for writes and `work_mem` must remain valid and exclusively
/// owned by `out_scratch` for `work_bytes` bytes across all subsequent stream render calls.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_stream_scratch_init_with_codec(
    out_scratch: *mut VaStreamScratch,
    work_mem: *mut c_void,
    work_bytes: usize,
    cell_count: usize,
    override_count: usize,
    lz4_bytes: usize,
    max_frame_cmds: usize,
    max_contours: usize,
) -> VaStatus {
    unsafe {
        va_stream_scratch_init_internal(
            out_scratch,
            work_mem,
            work_bytes,
            cell_count,
            override_count,
            true,
            lz4_bytes,
            max_frame_cmds,
            max_contours,
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn va_stream_scratch_init_internal(
    out_scratch: *mut VaStreamScratch,
    work_mem: *mut c_void,
    work_bytes: usize,
    cell_count: usize,
    override_count: usize,
    with_codec: bool,
    lz4_bytes: usize,
    max_frame_cmds: usize,
    max_contours: usize,
) -> VaStatus {
    if out_scratch.is_null() {
        return VaStatus::ErrNullPtr;
    }
    // Invalidate any prior handle immediately so a failed re-init never leaves a stale valid magic.
    unsafe {
        ptr::addr_of_mut!((*out_scratch).magic).write(0);
    }
    if work_mem.is_null() {
        return VaStatus::ErrNullPtr;
    }
    if cell_count == 0 {
        return VaStatus::ErrInvalidArg;
    }
    let base = work_mem as usize;
    let Some(end) = base.checked_add(work_bytes) else {
        return VaStatus::ErrInvalidArg;
    };
    let mut cursor = base;

    // Validate all required arena regions upfront before performing any writes into `work_mem`.
    let Some(cells_ptr) = carve_region::<CellNode>(&mut cursor, end, cell_count) else {
        return VaStatus::ErrBufferTooSmall;
    };
    let Some(overrides_ptr) = carve_region::<NodeOverride<'static>>(&mut cursor, end, override_count) else {
        return VaStatus::ErrBufferTooSmall;
    };

    let codec_regions = if with_codec {
        let Some(hdr_ptr) = carve_region::<StreamCodecScratch<'static>>(&mut cursor, end, 1) else {
            return VaStatus::ErrBufferTooSmall;
        };
        let Some(lz4_ptr) = carve_region::<u8>(&mut cursor, end, lz4_bytes) else {
            return VaStatus::ErrBufferTooSmall;
        };
        let Some(out_cmds_ptr) = carve_region::<IrPathCmd>(&mut cursor, end, max_frame_cmds) else {
            return VaStatus::ErrBufferTooSmall;
        };
        let Some(work_a_ptr) = carve_region::<QPathCmd>(&mut cursor, end, max_frame_cmds) else {
            return VaStatus::ErrBufferTooSmall;
        };
        let Some(work_b_ptr) = carve_region::<QPathCmd>(&mut cursor, end, max_frame_cmds) else {
            return VaStatus::ErrBufferTooSmall;
        };
        let Some(spans_a_ptr) = carve_region::<(u32, u32)>(&mut cursor, end, max_contours) else {
            return VaStatus::ErrBufferTooSmall;
        };
        let Some(spans_b_ptr) = carve_region::<(u32, u32)>(&mut cursor, end, max_contours) else {
            return VaStatus::ErrBufferTooSmall;
        };
        Some((hdr_ptr, lz4_ptr, out_cmds_ptr, work_a_ptr, work_b_ptr, spans_a_ptr, spans_b_ptr))
    } else {
        None
    };

    for i in 0..cell_count {
        unsafe {
            ptr::write(cells_ptr.add(i), CellNode::default());
        }
    }
    for i in 0..override_count {
        unsafe {
            ptr::write(overrides_ptr.add(i), NodeOverride::default());
        }
    }

    let mut codec_slot: *mut c_void = ptr::null_mut();
    if let Some((hdr_ptr, lz4_ptr, out_cmds_ptr, work_a_ptr, work_b_ptr, spans_a_ptr, spans_b_ptr)) =
        codec_regions
    {
        for i in 0..lz4_bytes {
            unsafe {
                ptr::write(lz4_ptr.add(i), 0);
            }
        }
        for i in 0..max_frame_cmds {
            unsafe {
                ptr::write(out_cmds_ptr.add(i), IrPathCmd::Close);
                ptr::write(work_a_ptr.add(i), QPathCmd::Close);
                ptr::write(work_b_ptr.add(i), QPathCmd::Close);
            }
        }
        for i in 0..max_contours {
            unsafe {
                ptr::write(spans_a_ptr.add(i), (0, 0));
                ptr::write(spans_b_ptr.add(i), (0, 0));
            }
        }

        let codec = unsafe {
            StreamCodecScratch::new(
                slice::from_raw_parts_mut(lz4_ptr, lz4_bytes),
                slice::from_raw_parts_mut(out_cmds_ptr, max_frame_cmds),
                slice::from_raw_parts_mut(work_a_ptr, max_frame_cmds),
                slice::from_raw_parts_mut(work_b_ptr, max_frame_cmds),
                slice::from_raw_parts_mut(spans_a_ptr, max_contours),
                slice::from_raw_parts_mut(spans_b_ptr, max_contours),
            )
        };
        unsafe {
            ptr::write(hdr_ptr, codec);
        }
        codec_slot = hdr_ptr.cast::<c_void>();
    }

    unsafe {
        ptr::write(
            out_scratch,
            VaStreamScratch {
                magic: STREAM_SCRATCH_MAGIC,
                has_codec: u32::from(with_codec),
                cells_ptr: cells_ptr.cast::<c_void>(),
                cell_count,
                overrides_ptr: overrides_ptr.cast::<c_void>(),
                override_count,
                codec_ptr: codec_slot,
                clip_ptr: ptr::null_mut(),
                clip_bytes: 0,
            },
        );
    }
    VaStatus::Ok
}

/// Attaches (or detaches when `clip_buf == null && clip_bytes == 0`) an optional `Alpha8` clip
/// mask buffer enabling zero-heap streaming of vector scenes containing single-level `<clipPath>`.
///
/// # Safety
/// `scratch` must be an initialized [`VaStreamScratch`], and when `clip_bytes > 0`, `clip_buf`
/// must remain valid and exclusively writable for `clip_bytes` bytes across subsequent stream calls.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_stream_scratch_set_clip_buf(
    scratch: *mut VaStreamScratch,
    clip_buf: *mut u8,
    clip_bytes: usize,
) -> VaStatus {
    if scratch.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let sc = unsafe { &mut *scratch };
    if sc.magic != STREAM_SCRATCH_MAGIC {
        return VaStatus::ErrInvalidArg;
    }
    if clip_buf.is_null() && clip_bytes > 0 {
        return VaStatus::ErrNullPtr;
    }
    sc.clip_ptr = if clip_bytes == 0 {
        ptr::null_mut()
    } else {
        clip_buf
    };
    sc.clip_bytes = clip_bytes;
    VaStatus::Ok
}

/// # Safety
/// `scratch` must be an initialized [`VaStreamScratch`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_stream_scratch_invalidate_codec(scratch: *mut VaStreamScratch) -> VaStatus {
    if scratch.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let sc = unsafe { &mut *scratch };
    if sc.magic != STREAM_SCRATCH_MAGIC {
        return VaStatus::ErrInvalidArg;
    }
    if sc.has_codec != 0 && !sc.codec_ptr.is_null() {
        let codec = unsafe { &mut *sc.codec_ptr.cast::<StreamCodecScratch<'static>>() };
        codec.invalidate_cache();
    }
    VaStatus::Ok
}

#[allow(clippy::type_complexity)]
unsafe fn unpack_stream_scratch<'s, 'a>(
    scratch: *mut VaStreamScratch,
) -> Result<
    (
        &'s mut [CellNode],
        &'s mut [NodeOverride<'a>],
        Option<&'s mut [u8]>,
        Option<&'s mut StreamCodecScratch<'s>>,
    ),
    VaStatus,
> {
    if scratch.is_null() {
        return Err(VaStatus::ErrNullPtr);
    }
    let sc = unsafe { &mut *scratch };
    if sc.magic != STREAM_SCRATCH_MAGIC || sc.cells_ptr.is_null() || sc.cell_count == 0 {
        return Err(VaStatus::ErrInvalidArg);
    }
    let cells = unsafe { slice::from_raw_parts_mut(sc.cells_ptr.cast::<CellNode>(), sc.cell_count) };
    let overrides = if sc.override_count == 0 {
        &mut [][..]
    } else {
        unsafe { slice::from_raw_parts_mut(sc.overrides_ptr.cast::<NodeOverride<'a>>(), sc.override_count) }
    };
    let clip = if !sc.clip_ptr.is_null() && sc.clip_bytes > 0 {
        Some(unsafe { slice::from_raw_parts_mut(sc.clip_ptr, sc.clip_bytes) })
    } else {
        None
    };
    let codec = if sc.has_codec != 0 && !sc.codec_ptr.is_null() {
        Some(unsafe { &mut *sc.codec_ptr.cast::<StreamCodecScratch<'s>>() })
    } else {
        None
    };
    Ok((cells, overrides, clip, codec))
}

fn validate_stream_scene_caps(
    aref: &AssetRef<'_>,
    tile_w: u32,
    tile_h: u32,
    clip_len: usize,
) -> Result<(), VaStatus> {
    if aref.flags.contains(AssetFlags::NEEDS_RASTER) || aref.scene.mask_count() > 0 {
        return Err(VaStatus::ErrUnsupportedPayload);
    }
    let caps = aref.scene.stream_caps().map_err(VaStatus::from_ir_error)?;
    if caps.has_nested_clips || caps.has_isolated_group_opacity {
        return Err(VaStatus::ErrUnsupportedPayload);
    }
    if aref.scene.clip_path_count() > 0 {
        let Some(need_px) = (tile_w as usize).checked_mul(tile_h as usize) else {
            return Err(VaStatus::ErrInvalidArg);
        };
        if clip_len < need_px {
            return Err(VaStatus::ErrBufferTooSmall);
        }
    }
    Ok(())
}

/// # Safety
/// `va_bytes` must be readable for `va_len` bytes, `surface` must point to a valid writable
/// surface, and `scratch` must be an initialized [`VaStreamScratch`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_render_stream(
    va_bytes: *const u8,
    va_len: usize,
    opts: *const VaRenderOpts,
    surface: *const VaSurface,
    scratch: *mut VaStreamScratch,
) -> VaStatus {
    if surface.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let desc = unsafe { &*surface };
    unsafe { va_render_stream_tile(va_bytes, va_len, desc.width, desc.height, 0, 0, opts, surface, scratch) }
}

/// # Safety
/// `va_bytes` must be readable for `va_len` bytes, `surface` must point to a valid writable
/// surface, and `scratch` must be an initialized [`VaStreamScratch`].
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn va_render_stream_tile(
    va_bytes: *const u8,
    va_len: usize,
    full_width: u32,
    full_height: u32,
    tile_x: i32,
    tile_y: i32,
    opts: *const VaRenderOpts,
    surface: *const VaSurface,
    scratch: *mut VaStreamScratch,
) -> VaStatus {
    if va_bytes.is_null() || surface.is_null() || scratch.is_null() {
        return VaStatus::ErrNullPtr;
    }
    if va_len == 0 || full_width == 0 || full_height == 0 {
        return VaStatus::ErrInvalidArg;
    }
    let bytes = unsafe { slice::from_raw_parts(va_bytes, va_len) };
    let aref = match AssetRef::parse(bytes) {
        Ok(a) => a,
        Err(e) => return VaStatus::from_ir_error(e),
    };
    let ropts = if opts.is_null() {
        VaRenderOpts::default().to_engine()
    } else {
        unsafe { (*opts).to_engine() }
    };
    let desc = unsafe { &*surface };
    let mut csurf = match unsafe { CSurfaceMut::from_desc(desc) } {
        Ok(s) => s,
        Err(e) => return e,
    };
    let (cells, overrides, clip, codec) = match unsafe { unpack_stream_scratch(scratch) } {
        Ok(v) => v,
        Err(e) => return e,
    };
    let clip_len = clip.as_ref().map_or(0, |b| b.len());
    if let Err(e) = validate_stream_scene_caps(&aref, csurf.width(), csurf.height(), clip_len) {
        return e;
    }
    if aref.codec.requires_stream_scratch() && codec.is_none() {
        return VaStatus::ErrBufferTooSmall;
    }
    let res = if tile_x == 0 && tile_y == 0 && full_width == csurf.width() && full_height == csurf.height() {
        render_stream_with_codec(&aref, ropts, &mut csurf, cells, overrides, clip, codec)
    } else {
        render_stream_tile_with_codec(
            &aref,
            full_width,
            full_height,
            tile_x,
            tile_y,
            ropts,
            &mut csurf,
            cells,
            overrides,
            clip,
            codec,
        )
    };
    match res {
        Ok(()) => VaStatus::Ok,
        Err(e) => VaStatus::from_ir_error(e),
    }
}

/// # Safety
/// `va_bytes` must be readable for `va_len` bytes, `span_cb` must be a valid C function pointer,
/// and `scratch` must be an initialized [`VaStreamScratch`].
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn va_render_stream_tile_spans(
    va_bytes: *const u8,
    va_len: usize,
    full_width: u32,
    full_height: u32,
    tile_x: i32,
    tile_y: i32,
    tile_width: u32,
    tile_height: u32,
    opts: *const VaRenderOpts,
    scratch: *mut VaStreamScratch,
    span_cb: VaSpanFn,
    user_data: *mut c_void,
) -> VaStatus {
    if va_bytes.is_null() || scratch.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let Some(cb) = span_cb else {
        return VaStatus::ErrNullPtr;
    };
    if va_len == 0 || full_width == 0 || full_height == 0 || tile_width == 0 || tile_height == 0 {
        return VaStatus::ErrInvalidArg;
    }
    let bytes = unsafe { slice::from_raw_parts(va_bytes, va_len) };
    let aref = match AssetRef::parse(bytes) {
        Ok(a) => a,
        Err(e) => return VaStatus::from_ir_error(e),
    };
    let ropts = if opts.is_null() {
        VaRenderOpts::default().to_engine()
    } else {
        unsafe { (*opts).to_engine() }
    };
    let (cells, overrides, clip, codec) = match unsafe { unpack_stream_scratch(scratch) } {
        Ok(v) => v,
        Err(e) => return e,
    };
    let clip_len = clip.as_ref().map_or(0, |b| b.len());
    if let Err(e) = validate_stream_scene_caps(&aref, tile_width, tile_height, clip_len) {
        return e;
    }
    if aref.codec.requires_stream_scratch() && codec.is_none() {
        return VaStatus::ErrBufferTooSmall;
    }
    let mut surf = SpanCallbackSurface::new(tile_width, tile_height, |y, x, len, rgba, cov| unsafe {
        cb(y, x, len, rgba[0], rgba[1], rgba[2], rgba[3], cov, user_data);
    });
    let res = render_stream_tile_with_codec(
        &aref,
        full_width,
        full_height,
        tile_x,
        tile_y,
        ropts,
        &mut surf,
        cells,
        overrides,
        clip,
        codec,
    );
    match res {
        Ok(()) => VaStatus::Ok,
        Err(e) => VaStatus::from_ir_error(e),
    }
}
