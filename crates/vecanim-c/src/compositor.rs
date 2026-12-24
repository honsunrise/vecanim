use alloc::boxed::Box;
#[cfg(feature = "svg")]
use alloc::ffi::CString;
use alloc::vec::Vec;
#[cfg(feature = "svg")]
use core::ffi::c_char;
use core::ffi::c_void;
#[cfg(target_has_atomic = "32")]
use core::sync::atomic::{AtomicU32, Ordering};
use core::{ptr, slice};

use vecanim::ir::{IrNode, IrScene};
use vecanim::{
    CodecConfig, CompiledAsset, EvaluatedScene, IrPayload, PreparedVectorStrips, RenderScratch, Rgb,
    SpanCallbackSurface, compute_evaluated_fast_bounds, eval_asset_into, render_asset_tile_with_scratch,
    render_asset_with_scratch, render_evaluated_tile_with_bounds,
};

use crate::fill_asset_info_from_compiled;
use crate::surface::CSurfaceMut;
use crate::types::{VaAssetInfo, VaRenderOpts, VaSpanFn, VaStatus, VaSurface, write_status};

pub(crate) type AssetKey = (u32, u64);

#[cfg(target_has_atomic = "32")]
static NEXT_ASSET_GEN: AtomicU32 = AtomicU32::new(1);

pub(crate) fn next_instance_id() -> u32 {
    #[cfg(target_has_atomic = "32")]
    {
        let g = NEXT_ASSET_GEN.fetch_add(1, Ordering::Relaxed);
        if g == 0 {
            NEXT_ASSET_GEN.fetch_add(1, Ordering::Relaxed)
        } else {
            g
        }
    }
    #[cfg(not(target_has_atomic = "32"))]
    {
        1u32
    }
}

fn next_asset_key(bytes: &[u8]) -> AssetKey {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (bytes.len() as u64);
    let (chunks, rem) = bytes.as_chunks::<8>();
    for c in chunks {
        h = (h ^ u64::from_le_bytes(*c)).wrapping_mul(0x0100_0000_01b3);
    }
    for &b in rem {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    (next_instance_id(), h)
}

pub struct VaAsset {
    pub(crate) key: AssetKey,
    pub(crate) inner: CompiledAsset,
    pub(crate) version: u8,
    pub(crate) codec: CodecConfig,
}

pub struct VaScratch {
    pub(crate) inner: RenderScratch,
}

pub struct VaEvalScene {
    asset_key: AssetKey,
    view_box: [f32; 4],
    scene_clone: Option<IrScene>,
    nodes: Vec<IrNode>,
    bounds: Vec<Option<[f32; 4]>>,
    strips: PreparedVectorStrips,
    strips_ready: bool,
    strips_full_w: u32,
    strips_full_h: u32,
    strips_h: u32,
    strips_color: Option<Rgb>,
    strips_stroke_width: Option<f32>,
}

/// # Safety
/// `va_bytes` must point to `va_len` readable bytes; `out_status` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_asset_decode(
    va_bytes: *const u8,
    va_len: usize,
    out_status: *mut VaStatus,
) -> *mut VaAsset {
    if va_bytes.is_null() {
        unsafe { write_status(out_status, VaStatus::ErrNullPtr) };
        return ptr::null_mut();
    }
    if va_len == 0 {
        unsafe { write_status(out_status, VaStatus::ErrInvalidArg) };
        return ptr::null_mut();
    }
    let bytes = unsafe { slice::from_raw_parts(va_bytes, va_len) };
    match CompiledAsset::decode_with_header(bytes) {
        Ok((inner, version, codec)) => {
            let key = next_asset_key(bytes);
            unsafe { write_status(out_status, VaStatus::Ok) };
            Box::into_raw(Box::new(VaAsset {
                key,
                inner,
                version,
                codec,
            }))
        },
        Err(e) => {
            unsafe { write_status(out_status, VaStatus::from_ir_error(e)) };
            ptr::null_mut()
        },
    }
}

/// # Safety
/// `asset` must be null or a pointer returned by [`va_asset_decode`] not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_asset_free(asset: *mut VaAsset) {
    if !asset.is_null() {
        unsafe {
            drop(Box::from_raw(asset));
        }
    }
}

/// # Safety
/// `asset` and `out_info` must be valid non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_asset_get_info(asset: *const VaAsset, out_info: *mut VaAssetInfo) -> VaStatus {
    if asset.is_null() || out_info.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let a = unsafe { &*asset };
    unsafe {
        *out_info = fill_asset_info_from_compiled(&a.inner, a.version, a.codec);
    }
    VaStatus::Ok
}

#[unsafe(no_mangle)]
pub extern "C" fn va_scratch_new(
    cell_count: usize,
    mask_buffers: usize,
    mask_bytes: usize,
) -> *mut VaScratch {
    let cells = if cell_count == 0 { 2048 } else { cell_count };
    let Some(inner) = RenderScratch::try_with_capacity(cells, mask_buffers, mask_bytes) else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(VaScratch { inner }))
}

/// # Safety
/// `scratch` must be a valid pointer returned by [`va_scratch_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_scratch_reserve_pixmap(scratch: *mut VaScratch, bytes: usize) -> VaStatus {
    if scratch.is_null() {
        return VaStatus::ErrNullPtr;
    }
    if unsafe { (*scratch).inner.try_reserve_pixmap(bytes) } {
        VaStatus::Ok
    } else {
        VaStatus::ErrInvalidArg
    }
}

/// # Safety
/// `scratch` must be null or a pointer returned by [`va_scratch_new`] not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_scratch_free(scratch: *mut VaScratch) {
    if !scratch.is_null() {
        unsafe {
            drop(Box::from_raw(scratch));
        }
    }
}

/// # Safety
/// `asset` and `surface` must be valid non-null pointers; `scratch` and `opts` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_render_asset(
    asset: *const VaAsset,
    opts: *const VaRenderOpts,
    surface: *const VaSurface,
    scratch: *mut VaScratch,
) -> VaStatus {
    if asset.is_null() || surface.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let a = unsafe { &(*asset).inner };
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
    let ok = if scratch.is_null() {
        let mut temp = RenderScratch::default();
        render_asset_with_scratch(a, ropts, &mut csurf, &mut temp)
    } else {
        let sc = unsafe { &mut (*scratch).inner };
        render_asset_with_scratch(a, ropts, &mut csurf, sc)
    };
    if ok {
        VaStatus::Ok
    } else {
        VaStatus::ErrUnsupportedPayload
    }
}

/// # Safety
/// `asset` and `surface` must be valid non-null pointers; `scratch` and `opts` may be null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn va_render_asset_tile(
    asset: *const VaAsset,
    full_width: u32,
    full_height: u32,
    tile_x: i32,
    tile_y: i32,
    opts: *const VaRenderOpts,
    surface: *const VaSurface,
    scratch: *mut VaScratch,
) -> VaStatus {
    if asset.is_null() || surface.is_null() {
        return VaStatus::ErrNullPtr;
    }
    if full_width == 0 || full_height == 0 {
        return VaStatus::ErrInvalidArg;
    }
    let a = unsafe { &(*asset).inner };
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
    let ok = if scratch.is_null() {
        let mut temp = RenderScratch::default();
        render_asset_tile_with_scratch(
            a,
            full_width,
            full_height,
            tile_x,
            tile_y,
            ropts,
            &mut csurf,
            &mut temp,
        )
    } else {
        let sc = unsafe { &mut (*scratch).inner };
        render_asset_tile_with_scratch(a, full_width, full_height, tile_x, tile_y, ropts, &mut csurf, sc)
    };
    if ok {
        VaStatus::Ok
    } else {
        VaStatus::ErrUnsupportedPayload
    }
}

/// # Safety
/// `asset` must be non-null and `span_cb` must be a valid C callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_render_asset_spans(
    asset: *const VaAsset,
    width: u32,
    height: u32,
    opts: *const VaRenderOpts,
    scratch: *mut VaScratch,
    span_cb: VaSpanFn,
    user_data: *mut c_void,
) -> VaStatus {
    if asset.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let Some(cb) = span_cb else {
        return VaStatus::ErrNullPtr;
    };
    if width == 0 || height == 0 {
        return VaStatus::ErrInvalidArg;
    }
    let a = unsafe { &(*asset).inner };
    let ropts = if opts.is_null() {
        VaRenderOpts::default().to_engine()
    } else {
        unsafe { (*opts).to_engine() }
    };
    let mut surf = SpanCallbackSurface::new(width, height, |y, x, len, rgba, cov| unsafe {
        cb(y, x, len, rgba[0], rgba[1], rgba[2], rgba[3], cov, user_data);
    });
    let ok = if scratch.is_null() {
        let mut temp = RenderScratch::default();
        render_asset_with_scratch(a, ropts, &mut surf, &mut temp)
    } else {
        let sc = unsafe { &mut (*scratch).inner };
        render_asset_with_scratch(a, ropts, &mut surf, sc)
    };
    if ok {
        VaStatus::Ok
    } else {
        VaStatus::ErrUnsupportedPayload
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn va_eval_scene_new() -> *mut VaEvalScene {
    Box::into_raw(Box::new(VaEvalScene {
        asset_key: (0, 0),
        view_box: [0.0; 4],
        scene_clone: None,
        nodes: Vec::new(),
        bounds: Vec::new(),
        strips: PreparedVectorStrips::new(),
        strips_ready: false,
        strips_full_w: 0,
        strips_full_h: 0,
        strips_h: 0,
        strips_color: None,
        strips_stroke_width: None,
    }))
}

/// # Safety
/// `eval` must be null or a pointer returned by [`va_eval_scene_new`] not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_eval_scene_free(eval: *mut VaEvalScene) {
    if !eval.is_null() {
        unsafe {
            drop(Box::from_raw(eval));
        }
    }
}

/// Evaluates `asset` once for a frame (optionally pre-flattening horizontal strips when
/// `strip_height > 0`) so multiple CPU cores can call [`va_render_evaluated_tile`] concurrently
/// on `&VaEvalScene` with per-core `VaScratch` instances.
///
/// # Safety
/// `asset` and `eval` must be valid non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_asset_eval(
    asset: *const VaAsset,
    opts: *const VaRenderOpts,
    full_width: u32,
    full_height: u32,
    strip_height: u32,
    eval: *mut VaEvalScene,
) -> VaStatus {
    if eval.is_null() || asset.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let ev_box = unsafe { &mut *eval };
    let va = unsafe { &*asset };
    let a = &va.inner;
    let IrPayload::Vector(ref scene) = a.payload else {
        ev_box.asset_key = (0, 0);
        ev_box.strips_ready = false;
        return VaStatus::ErrUnsupportedPayload;
    };
    if ev_box.asset_key != va.key {
        ev_box.asset_key = (0, 0);
        ev_box.nodes.clear();
        ev_box.scene_clone = Some(scene.clone());
    }
    let ropts = if opts.is_null() {
        VaRenderOpts::default().to_engine()
    } else {
        unsafe { (*opts).to_engine() }
    };
    let scene_nodes_ptr = scene.nodes.as_ptr();
    let (view_box, copied_nodes) = {
        let Some(evaluated) = eval_asset_into(a, ropts, &mut ev_box.nodes) else {
            ev_box.asset_key = (0, 0);
            ev_box.strips_ready = false;
            return VaStatus::ErrUnsupportedPayload;
        };
        let is_static_ref =
            !scene.nodes.is_empty() && core::ptr::eq(evaluated.nodes.as_ptr(), scene_nodes_ptr);
        let copied = if matches!(evaluated.nodes, alloc::borrow::Cow::Owned(_)) || is_static_ref {
            Some(evaluated.nodes.into_owned())
        } else {
            None
        };
        (evaluated.view_box, copied)
    };
    ev_box.view_box = view_box;
    if let Some(copied) = copied_nodes {
        ev_box.nodes = copied;
    }
    let Some(ref owned_scene) = ev_box.scene_clone else {
        ev_box.asset_key = (0, 0);
        return VaStatus::ErrInvalidArg;
    };
    ev_box.asset_key = va.key;
    let borrowed = EvaluatedScene {
        scene: owned_scene,
        view_box: ev_box.view_box,
        nodes: alloc::borrow::Cow::Borrowed(&ev_box.nodes),
    };
    compute_evaluated_fast_bounds(&borrowed, &mut ev_box.bounds);

    ev_box.strips_ready = false;
    ev_box.strips_color = ropts.color;
    ev_box.strips_stroke_width = ropts.stroke_width;
    if full_width > 0 && full_height > 0 && strip_height > 0 {
        ev_box.strips_full_w = full_width;
        ev_box.strips_full_h = full_height;
        ev_box.strips_h = strip_height;
        ev_box.strips_ready =
            ev_box
                .strips
                .prepare(a, &borrowed, full_width, full_height, strip_height, ropts);
    }
    VaStatus::Ok
}

/// Thread-safe read-only tile/strip render from a pre-evaluated [`VaEvalScene`].
///
/// # Safety
/// `asset`, `eval`, `surface`, and `scratch` must be valid pointers (`scratch` must not be aliased
/// concurrently by another core; `asset` and `eval` may be shared read-only across cores).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn va_render_evaluated_tile(
    asset: *const VaAsset,
    eval: *const VaEvalScene,
    full_width: u32,
    full_height: u32,
    tile_x: i32,
    tile_y: i32,
    opts: *const VaRenderOpts,
    surface: *const VaSurface,
    scratch: *mut VaScratch,
) -> VaStatus {
    if asset.is_null() || eval.is_null() || surface.is_null() || scratch.is_null() {
        return VaStatus::ErrNullPtr;
    }
    if full_width == 0 || full_height == 0 {
        return VaStatus::ErrInvalidArg;
    }
    let va = unsafe { &*asset };
    let a = &va.inner;
    let ev = unsafe { &*eval };
    if ev.asset_key != va.key {
        return VaStatus::ErrInvalidArg;
    }
    let Some(ref owned_scene) = ev.scene_clone else {
        return VaStatus::ErrInvalidArg;
    };
    let desc = unsafe { &*surface };
    let mut csurf = match unsafe { CSurfaceMut::from_desc(desc) } {
        Ok(s) => s,
        Err(e) => return e,
    };
    let sc = unsafe { &mut (*scratch).inner };
    let ropts = if opts.is_null() {
        VaRenderOpts::default().to_engine()
    } else {
        unsafe { (*opts).to_engine() }
    };

    if ev.strips_ready
        && ropts.color == ev.strips_color
        && ropts.stroke_width == ev.strips_stroke_width
        && tile_x == 0
        && tile_y >= 0
        && full_width == ev.strips_full_w
        && full_height == ev.strips_full_h
        && csurf.width() == full_width
        && csurf.height() == ev.strips_h
        && (tile_y as u32).is_multiple_of(ev.strips_h)
    {
        let strip_idx = (tile_y as u32 / ev.strips_h) as usize;
        if strip_idx < ev.strips.num_strips() {
            ev.strips.render_strip(strip_idx, &mut csurf, sc.cells_mut());
            return VaStatus::Ok;
        }
    }

    let borrowed = EvaluatedScene {
        scene: owned_scene,
        view_box: ev.view_box,
        nodes: alloc::borrow::Cow::Borrowed(&ev.nodes),
    };
    let ok = render_evaluated_tile_with_bounds(
        a,
        &borrowed,
        Some(&ev.bounds),
        full_width,
        full_height,
        tile_x,
        tile_y,
        ropts,
        &mut csurf,
        sc,
    );
    if ok { VaStatus::Ok } else { VaStatus::ErrInvalidArg }
}

/// Serializes `asset` at `opts` into a NUL-terminated UTF-8 SVG string (free with [`va_string_free`]).
///
/// # Safety
/// `asset` must be non-null; `out_len` may be null.
#[cfg(feature = "svg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_emit_svg(
    asset: *const VaAsset,
    opts: *const VaRenderOpts,
    out_len: *mut usize,
) -> *mut c_char {
    if asset.is_null() {
        return ptr::null_mut();
    }
    let a = unsafe { &(*asset).inner };
    let ropts = if opts.is_null() {
        VaRenderOpts::default().to_engine()
    } else {
        unsafe { (*opts).to_engine() }
    };
    let svg = vecanim::emit_svg(a, ropts);
    if !out_len.is_null() {
        unsafe {
            *out_len = svg.len();
        }
    }
    match CString::new(svg) {
        Ok(cs) => cs.into_raw(),
        Err(_) => ptr::null_mut(),
    }
}

/// Frees a NUL-terminated string allocated by [`va_emit_svg`].
///
/// # Safety
/// `s` must be null or a pointer returned by [`va_emit_svg`] not yet freed.
#[cfg(feature = "svg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_string_free(s: *mut c_char) {
    if !s.is_null() {
        unsafe {
            drop(CString::from_raw(s));
        }
    }
}
