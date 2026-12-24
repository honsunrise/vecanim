use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::c_char;
use core::{ptr, slice};

use vecanim::ir::{IrNode, IrRigScene, IrScene};
use vecanim::{
    EvaluatedScene, IrPayload, PreparedVectorStrips, RenderOptions, RenderScratch, Rgb,
    render_evaluated_tile_with_bounds,
};
use vecanim_mesh::{
    PreparedRigFrame, RigRenderOptions, RigRenderScratch, TextureFilter, render_prepared_rig_tile,
    render_rig_asset, render_rig_asset_tile,
};
use vecanim_rig::{
    EvaluatedRig, RigRuntime, VectorSceneScratch, eval_vector_scene_with_bounds, is_pure_simple_vector_rig,
};

use crate::compositor::{AssetKey, VaAsset, next_instance_id};
use crate::surface::CSurfaceMut;
use crate::types::{VaRigParamInfo, VaRigRenderOpts, VaStatus, VaSurface, VaTextureFilter, write_status};

const MAX_RIG_PARAM_NAME_BYTES: usize = 1024;

pub struct VaRig {
    asset_key: AssetKey,
    rig_id: u32,
    pose_epoch: u64,
    pose_digest: u64,
    runtime: RigRuntime,
    eval: EvaluatedRig,
}

pub struct VaRigScratch {
    inner: RigRenderScratch,
}

pub struct VaPreparedRig {
    asset_key: AssetKey,
    rig_id: u32,
    rig_addr: usize,
    pose_epoch: u64,
    pose_digest: u64,
    is_pure_vector: bool,
    full_w: u32,
    full_h: u32,
    strip_h: u32,
    strips_color: Option<Rgb>,
    vec_scratch: VectorSceneScratch,
    vec_scene_clone: Option<IrScene>,
    vec_view_box: [f32; 4],
    vec_nodes: Vec<IrNode>,
    vec_bounds: Vec<Option<[f32; 4]>>,
    vec_strips: PreparedVectorStrips,
    vec_strips_ready: bool,
    mesh_prepared: PreparedRigFrame,
    mesh_ready: bool,
}

#[inline]
fn to_mesh_filter(f: VaTextureFilter) -> Result<TextureFilter, VaStatus> {
    match f {
        VaTextureFilter::Nearest => Ok(TextureFilter::Nearest),
        VaTextureFilter::Bilinear => Ok(TextureFilter::Bilinear),
        VaTextureFilter::BilinearFast => Ok(TextureFilter::BilinearFast),
        _ => Err(VaStatus::ErrInvalidArg),
    }
}

#[inline]
fn to_rig_opts(opts: *const VaRigRenderOpts) -> Result<RigRenderOptions, VaStatus> {
    let o = if opts.is_null() {
        VaRigRenderOpts::default()
    } else {
        unsafe { *opts }
    };
    Ok(RigRenderOptions {
        color: (o.has_color != 0).then_some(Rgb::new(o.color_r, o.color_g, o.color_b)),
        filter: to_mesh_filter(o.filter)?,
    })
}

#[inline]
fn extract_rig(asset: &VaAsset) -> Result<&IrRigScene, VaStatus> {
    match asset.inner.payload {
        IrPayload::Rigged(ref rig) => Ok(rig),
        _ => Err(VaStatus::ErrNotRigged),
    }
}

/// # Safety
/// `asset` must be a valid [`VaAsset`] pointer; `out_status` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_new(asset: *const VaAsset, out_status: *mut VaStatus) -> *mut VaRig {
    if asset.is_null() {
        unsafe { write_status(out_status, VaStatus::ErrNullPtr) };
        return ptr::null_mut();
    }
    let a = unsafe { &*asset };
    let rig = match extract_rig(a) {
        Ok(r) => r,
        Err(e) => {
            unsafe { write_status(out_status, e) };
            return ptr::null_mut();
        },
    };
    let runtime = RigRuntime::new(rig);
    let mut eval = EvaluatedRig::new();
    runtime.eval_only(rig, &mut eval);
    let pose_digest = runtime.pose_digest(rig);
    unsafe { write_status(out_status, VaStatus::Ok) };
    Box::into_raw(Box::new(VaRig {
        asset_key: a.key,
        rig_id: next_instance_id(),
        pose_epoch: 1,
        pose_digest,
        runtime,
        eval,
    }))
}

/// # Safety
/// `rig` must be null or a pointer returned by [`va_rig_new`] not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_free(rig: *mut VaRig) {
    if !rig.is_null() {
        unsafe {
            drop(Box::from_raw(rig));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn va_rig_scratch_new(vector_cell_count: usize) -> *mut VaRigScratch {
    let cells = if vector_cell_count == 0 {
        3200
    } else {
        vector_cell_count
    };
    let Some(vec_sc) = RenderScratch::try_with_capacity(cells, 2, 8 * 1024) else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(VaRigScratch {
        inner: RigRenderScratch::with_vector_scratch(vec_sc),
    }))
}

/// # Safety
/// `scratch` must be null or a pointer returned by [`va_rig_scratch_new`] not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_scratch_free(scratch: *mut VaRigScratch) {
    if !scratch.is_null() {
        unsafe {
            drop(Box::from_raw(scratch));
        }
    }
}

/// # Safety
/// `rig` and `asset` must be valid matching pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_reset(rig: *mut VaRig, asset: *const VaAsset) -> VaStatus {
    if rig.is_null() || asset.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let r = unsafe { &mut *rig };
    let a = unsafe { &*asset };
    if r.asset_key != a.key {
        return VaStatus::ErrInvalidArg;
    }
    let scene = match extract_rig(a) {
        Ok(s) => s,
        Err(e) => return e,
    };
    r.runtime.reset(scene);
    r.runtime.eval_only(scene, &mut r.eval);
    r.pose_epoch = r.pose_epoch.wrapping_add(1);
    r.pose_digest = r.runtime.pose_digest(scene);
    VaStatus::Ok
}

/// # Safety
/// `rig` must be a valid pointer returned by [`va_rig_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_set_gaze(rig: *mut VaRig, gaze_x: f32, gaze_y: f32) -> VaStatus {
    if rig.is_null() {
        return VaStatus::ErrNullPtr;
    }
    unsafe { (*rig).runtime.controllers.set_gaze(gaze_x, gaze_y) };
    VaStatus::Ok
}

/// # Safety
/// `rig` must be a valid pointer returned by [`va_rig_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_set_mouth(rig: *mut VaRig, openness: f32) -> VaStatus {
    if rig.is_null() {
        return VaStatus::ErrNullPtr;
    }
    unsafe { (*rig).runtime.controllers.set_mouth(openness) };
    VaStatus::Ok
}

/// # Safety
/// `rig` must be a valid pointer returned by [`va_rig_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_set_blink(rig: *mut VaRig, closed: f32) -> VaStatus {
    if rig.is_null() {
        return VaStatus::ErrNullPtr;
    }
    unsafe { (*rig).runtime.controllers.set_blink(closed) };
    VaStatus::Ok
}

/// # Safety
/// `rig` must be a valid pointer returned by [`va_rig_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_set_auto_blink(rig: *mut VaRig, enabled: u8) -> VaStatus {
    if rig.is_null() {
        return VaStatus::ErrNullPtr;
    }
    unsafe { (*rig).runtime.controllers.blink.enabled = enabled != 0 };
    VaStatus::Ok
}

/// # Safety
/// `rig` must be a valid pointer returned by [`va_rig_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_set_auto_breath(rig: *mut VaRig, enabled: u8, manual_value: f32) -> VaStatus {
    if rig.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let rt = unsafe { &mut (*rig).runtime };
    rt.controllers.breath.enabled = enabled != 0;
    rt.controllers.manual_breath = (enabled == 0).then_some(manual_value);
    VaStatus::Ok
}

/// # Safety
/// `rig` must be a valid pointer returned by [`va_rig_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_set_physics_enabled(rig: *mut VaRig, enabled: u8) -> VaStatus {
    if rig.is_null() {
        return VaStatus::ErrNullPtr;
    }
    unsafe { (*rig).runtime.physics_enabled = enabled != 0 };
    VaStatus::Ok
}

/// # Safety
/// `rig` and `asset` must be valid matching pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_trigger_impulse(
    rig: *mut VaRig,
    asset: *const VaAsset,
    impulse_x: f32,
    impulse_y: f32,
) -> VaStatus {
    if rig.is_null() || asset.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let r = unsafe { &mut *rig };
    let a = unsafe { &*asset };
    if r.asset_key != a.key {
        return VaStatus::ErrInvalidArg;
    }
    let scene = match extract_rig(a) {
        Ok(s) => s,
        Err(e) => return e,
    };
    r.runtime.trigger_impulse(scene, impulse_x, impulse_y);
    VaStatus::Ok
}

/// # Safety
/// `asset` must be a valid pointer returned by `va_asset_decode`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_param_count(asset: *const VaAsset) -> usize {
    if asset.is_null() {
        return 0;
    }
    match extract_rig(unsafe { &*asset }) {
        Ok(r) => r.params.len(),
        Err(_) => 0,
    }
}

/// # Safety
/// `asset` and `out_info` must be valid non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_param_info(
    asset: *const VaAsset,
    param_idx: usize,
    out_info: *mut VaRigParamInfo,
) -> VaStatus {
    if asset.is_null() || out_info.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let rig = match extract_rig(unsafe { &*asset }) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let Some(p) = rig.params.get(param_idx) else {
        return VaStatus::ErrInvalidArg;
    };
    unsafe {
        *out_info = VaRigParamInfo {
            name_ptr: p.name.as_ptr(),
            name_len: p.name.len(),
            min: p.min,
            max: p.max,
            default_val: p.default,
            is_2d: u8::from(p.is_2d),
            reserved: [0; 3],
        };
    }
    VaStatus::Ok
}

/// Finds a rig parameter index by NUL-terminated UTF-8 name, returning `-1` if not found.
///
/// # Safety
/// `asset` must be valid and `name_cstr` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_find_param(asset: *const VaAsset, name_cstr: *const c_char) -> i32 {
    if asset.is_null() || name_cstr.is_null() {
        return -1;
    }
    let rig = match extract_rig(unsafe { &*asset }) {
        Ok(r) => r,
        Err(_) => return -1,
    };
    let mut len = 0usize;
    while len <= MAX_RIG_PARAM_NAME_BYTES && unsafe { *name_cstr.add(len) } != 0 {
        len += 1;
    }
    if len > MAX_RIG_PARAM_NAME_BYTES {
        return -1;
    }
    let target = unsafe { slice::from_raw_parts(name_cstr.cast::<u8>(), len) };
    for (idx, p) in rig.params.iter().enumerate() {
        if p.name.as_bytes() == target {
            return idx as i32;
        }
    }
    -1
}

/// # Safety
/// `rig` and `asset` must be valid matching pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_set_param(
    rig: *mut VaRig,
    asset: *const VaAsset,
    param_idx: usize,
    x: f32,
    y: f32,
) -> VaStatus {
    if rig.is_null() || asset.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let r = unsafe { &mut *rig };
    let a = unsafe { &*asset };
    if r.asset_key != a.key {
        return VaStatus::ErrInvalidArg;
    }
    let scene = match extract_rig(a) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if param_idx >= scene.params.len() {
        return VaStatus::ErrInvalidArg;
    }
    r.runtime.set_param(scene, param_idx, x, y);
    r.runtime.eval_only(scene, &mut r.eval);
    r.pose_epoch = r.pose_epoch.wrapping_add(1);
    r.pose_digest = r.runtime.pose_digest(scene);
    VaStatus::Ok
}

/// # Safety
/// `rig` and `asset` must be valid matching pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_step(rig: *mut VaRig, asset: *const VaAsset, dt_secs: f32) -> VaStatus {
    if rig.is_null() || asset.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let r = unsafe { &mut *rig };
    let a = unsafe { &*asset };
    if r.asset_key != a.key {
        return VaStatus::ErrInvalidArg;
    }
    let scene = match extract_rig(a) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if dt_secs > 0.0 {
        r.runtime.step_and_eval(scene, dt_secs, &mut r.eval);
    } else {
        r.runtime.snap_controllers_and_eval(scene, &mut r.eval);
    }
    r.pose_epoch = r.pose_epoch.wrapping_add(1);
    r.pose_digest = r.runtime.pose_digest(scene);
    VaStatus::Ok
}

/// # Safety
/// `rig`, `asset`, and `surface` must be valid pointers; `scratch` and `opts` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_rig_render(
    rig: *const VaRig,
    asset: *const VaAsset,
    opts: *const VaRigRenderOpts,
    surface: *const VaSurface,
    scratch: *mut VaRigScratch,
) -> VaStatus {
    if rig.is_null() || asset.is_null() || surface.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let r = unsafe { &*rig };
    let a = unsafe { &*asset };
    if r.asset_key != a.key {
        return VaStatus::ErrInvalidArg;
    }
    let ropts = match to_rig_opts(opts) {
        Ok(o) => o,
        Err(e) => return e,
    };
    let desc = unsafe { &*surface };
    let mut csurf = match unsafe { CSurfaceMut::from_desc(desc) } {
        Ok(s) => s,
        Err(e) => return e,
    };
    let ok = if scratch.is_null() {
        let mut tmp = RigRenderScratch::new();
        render_rig_asset(&a.inner, &r.eval, ropts, &mut csurf, &mut tmp)
    } else {
        let sc = unsafe { &mut (*scratch).inner };
        render_rig_asset(&a.inner, &r.eval, ropts, &mut csurf, sc)
    };
    if ok { VaStatus::Ok } else { VaStatus::ErrNotRigged }
}

/// # Safety
/// `rig`, `asset`, and `surface` must be valid pointers; `scratch` and `opts` may be null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn va_rig_render_tile(
    rig: *const VaRig,
    asset: *const VaAsset,
    full_width: u32,
    full_height: u32,
    tile_x: i32,
    tile_y: i32,
    opts: *const VaRigRenderOpts,
    surface: *const VaSurface,
    scratch: *mut VaRigScratch,
) -> VaStatus {
    if rig.is_null() || asset.is_null() || surface.is_null() {
        return VaStatus::ErrNullPtr;
    }
    if full_width == 0 || full_height == 0 {
        return VaStatus::ErrInvalidArg;
    }
    let r = unsafe { &*rig };
    let a = unsafe { &*asset };
    if r.asset_key != a.key {
        return VaStatus::ErrInvalidArg;
    }
    let ropts = match to_rig_opts(opts) {
        Ok(o) => o,
        Err(e) => return e,
    };
    let desc = unsafe { &*surface };
    let mut csurf = match unsafe { CSurfaceMut::from_desc(desc) } {
        Ok(s) => s,
        Err(e) => return e,
    };
    let ok = if scratch.is_null() {
        let mut tmp = RigRenderScratch::new();
        render_rig_asset_tile(
            &a.inner,
            &r.eval,
            full_width,
            full_height,
            tile_x,
            tile_y,
            ropts,
            &mut csurf,
            &mut tmp,
        )
    } else {
        let sc = unsafe { &mut (*scratch).inner };
        render_rig_asset_tile(
            &a.inner,
            &r.eval,
            full_width,
            full_height,
            tile_x,
            tile_y,
            ropts,
            &mut csurf,
            sc,
        )
    };
    if ok { VaStatus::Ok } else { VaStatus::ErrNotRigged }
}

#[unsafe(no_mangle)]
pub extern "C" fn va_prepared_rig_new() -> *mut VaPreparedRig {
    Box::into_raw(Box::new(VaPreparedRig {
        asset_key: (0, 0),
        rig_id: 0,
        rig_addr: 0,
        pose_epoch: 0,
        pose_digest: 0,
        is_pure_vector: false,
        full_w: 0,
        full_h: 0,
        strip_h: 0,
        strips_color: None,
        vec_scratch: VectorSceneScratch::new(),
        vec_scene_clone: None,
        vec_view_box: [0.0; 4],
        vec_nodes: Vec::new(),
        vec_bounds: Vec::new(),
        vec_strips: PreparedVectorStrips::new(),
        vec_strips_ready: false,
        mesh_prepared: PreparedRigFrame::new(),
        mesh_ready: false,
    }))
}

/// # Safety
/// `prep` must be null or a pointer returned by [`va_prepared_rig_new`] not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_prepared_rig_free(prep: *mut VaPreparedRig) {
    if !prep.is_null() {
        unsafe {
            drop(Box::from_raw(prep));
        }
    }
}

/// Pre-projects / pre-flattens a stepped [`VaRig`] once per frame so multiple CPU cores can
/// render disjoint horizontal strips or tiles in parallel via [`va_prepared_rig_render_tile`].
///
/// # Safety
/// `prep`, `rig`, and `asset` must be valid non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_prepared_rig_prepare(
    prep: *mut VaPreparedRig,
    rig: *const VaRig,
    asset: *const VaAsset,
    full_width: u32,
    full_height: u32,
    strip_height: u32,
    opts: *const VaRigRenderOpts,
) -> VaStatus {
    if prep.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let p = unsafe { &mut *prep };
    // Clear any prior prepared state upfront so ANY failed re-prepare invalidates `prep`
    // and never leaves a stale scene paired with a new or mismatched asset.
    p.asset_key = (0, 0);
    p.rig_id = 0;
    p.rig_addr = 0;
    p.pose_epoch = 0;
    p.pose_digest = 0;
    p.vec_scene_clone = None;
    p.vec_nodes.clear();
    p.vec_bounds.clear();
    p.vec_strips_ready = false;
    p.mesh_ready = false;

    if rig.is_null() || asset.is_null() {
        return VaStatus::ErrNullPtr;
    }
    if full_width == 0 || full_height == 0 {
        return VaStatus::ErrInvalidArg;
    }
    let r = unsafe { &*rig };
    let a = unsafe { &*asset };
    if r.asset_key != a.key {
        return VaStatus::ErrInvalidArg;
    }
    let ropts = match to_rig_opts(opts) {
        Ok(o) => o,
        Err(e) => return e,
    };
    let rig_scene = match extract_rig(a) {
        Ok(s) => s,
        Err(e) => return e,
    };

    let pure_simple_vector = is_pure_simple_vector_rig(rig_scene);

    p.is_pure_vector = pure_simple_vector;
    p.full_w = full_width;
    p.full_h = full_height;
    p.strip_h = strip_height;
    p.strips_color = ropts.color;

    if pure_simple_vector {
        let Some((ev_scene, node_bounds)) =
            eval_vector_scene_with_bounds(rig_scene, &r.eval, a.inner.view_box, true, &mut p.vec_scratch)
        else {
            return VaStatus::ErrNotRigged;
        };
        p.vec_scene_clone = Some(ev_scene.scene.clone());
        p.vec_view_box = ev_scene.view_box;
        p.vec_nodes.extend_from_slice(&ev_scene.nodes);
        p.vec_bounds.extend_from_slice(node_bounds);

        if strip_height > 0
            && let Some(ref owned_scene) = p.vec_scene_clone
        {
            let vopts = RenderOptions {
                color: ropts.color,
                ..Default::default()
            };
            let borrowed = EvaluatedScene {
                scene: owned_scene,
                view_box: p.vec_view_box,
                nodes: alloc::borrow::Cow::Borrowed(&p.vec_nodes),
            };
            p.vec_strips_ready =
                p.vec_strips
                    .prepare(&a.inner, &borrowed, full_width, full_height, strip_height, vopts);
        }
        p.asset_key = a.key;
        p.rig_id = r.rig_id;
        p.rig_addr = rig as usize;
        p.pose_epoch = r.pose_epoch;
        p.pose_digest = r.pose_digest;
        return VaStatus::Ok;
    }

    p.mesh_ready = p
        .mesh_prepared
        .prepare(&a.inner, &r.eval, full_width, full_height);
    if p.mesh_ready {
        p.asset_key = a.key;
        p.rig_id = r.rig_id;
        p.rig_addr = rig as usize;
        p.pose_epoch = r.pose_epoch;
        p.pose_digest = r.pose_digest;
        VaStatus::Ok
    } else {
        VaStatus::ErrInvalidArg
    }
}

/// Thread-safe read-only strip/tile render from a pre-prepared [`VaPreparedRig`].
///
/// # Safety
/// `prep`, `rig`, `asset`, `surface`, and `scratch` must be valid pointers (`scratch` must be
/// private to the calling CPU core; `prep`, `rig`, and `asset` may be shared read-only).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn va_prepared_rig_render_tile(
    prep: *const VaPreparedRig,
    rig: *const VaRig,
    asset: *const VaAsset,
    tile_x: i32,
    tile_y: i32,
    opts: *const VaRigRenderOpts,
    surface: *const VaSurface,
    scratch: *mut VaRigScratch,
) -> VaStatus {
    if prep.is_null() || rig.is_null() || asset.is_null() || surface.is_null() || scratch.is_null() {
        return VaStatus::ErrNullPtr;
    }
    let p = unsafe { &*prep };
    let r = unsafe { &*rig };
    let a = unsafe { &*asset };
    if p.asset_key != a.key
        || r.asset_key != a.key
        || p.rig_id != r.rig_id
        || p.rig_addr != (rig as usize)
        || p.pose_epoch != r.pose_epoch
        || p.pose_digest != r.pose_digest
    {
        return VaStatus::ErrInvalidArg;
    }
    let ropts = match to_rig_opts(opts) {
        Ok(o) => o,
        Err(e) => return e,
    };
    let desc = unsafe { &*surface };
    let mut csurf = match unsafe { CSurfaceMut::from_desc(desc) } {
        Ok(s) => s,
        Err(e) => return e,
    };
    let sc = unsafe { &mut (*scratch).inner };

    if p.is_pure_vector {
        if p.vec_strips_ready
            && ropts.color == p.strips_color
            && tile_x == 0
            && tile_y >= 0
            && p.strip_h > 0
            && csurf.width() == p.full_w
            && csurf.height() == p.strip_h
            && (tile_y as u32).is_multiple_of(p.strip_h)
        {
            let strip_idx = (tile_y as u32 / p.strip_h) as usize;
            if strip_idx < p.vec_strips.num_strips() {
                p.vec_strips
                    .render_strip(strip_idx, &mut csurf, sc.vector_scratch.cells_mut());
                return VaStatus::Ok;
            }
        }
        let Some(ref owned_scene) = p.vec_scene_clone else {
            return VaStatus::ErrInvalidArg;
        };
        let borrowed = EvaluatedScene {
            scene: owned_scene,
            view_box: p.vec_view_box,
            nodes: alloc::borrow::Cow::Borrowed(&p.vec_nodes),
        };
        let vopts = RenderOptions {
            color: ropts.color,
            ..Default::default()
        };
        let ok = render_evaluated_tile_with_bounds(
            &a.inner,
            &borrowed,
            Some(&p.vec_bounds),
            p.full_w,
            p.full_h,
            tile_x,
            tile_y,
            vopts,
            &mut csurf,
            &mut sc.vector_scratch,
        );
        return if ok { VaStatus::Ok } else { VaStatus::ErrInvalidArg };
    }

    if !p.mesh_ready {
        return VaStatus::ErrInvalidArg;
    }
    let ok =
        render_prepared_rig_tile(&a.inner, &r.eval, &p.mesh_prepared, tile_x, tile_y, ropts, &mut csurf, sc);
    if ok { VaStatus::Ok } else { VaStatus::ErrInvalidArg }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::{va_asset_decode, va_asset_free};
    use crate::types::VaPixelFormat;
    use alloc::vec;
    use vecanim::ir::{
        AssetFlags, CompiledAsset, IDENTITY_TRANSFORM, IrBlendMode, IrColor, IrGeom, IrLineCap, IrLineJoin,
        IrPaint, IrRigBinding, IrRigNode, IrRigNodeKind, IrRigParam, IrShape,
    };

    #[test]
    fn prepared_rig_rejects_same_epoch_recycled_rig_with_different_pose_digest() {
        let rig_scene = IrRigScene {
            name: "test".into(),
            nodes: vec![IrRigNode {
                id: 1,
                name: "box".into(),
                parent: None,
                translation: [0.0, 0.0],
                rotation: 0.0,
                scale: [1.0, 1.0],
                z_sort: 0.0,
                opacity: 1.0,
                visible: true,
                blend_mode: IrBlendMode::Normal,
                tint: [1.0, 1.0, 1.0],
                screen_tint: [0.0, 0.0, 0.0],
                masks: Vec::new(),
                kind: IrRigNodeKind::VectorRef { scene_node: 0 },
            }],
            params: vec![IrRigParam {
                id: 1,
                name: "tx".into(),
                is_2d: false,
                min: [0.0, 0.0],
                max: [16.0, 0.0],
                default: [0.0, 0.0],
                axis_x: vec![0.0, 1.0],
                axis_y: vec![0.0],
                bindings: vec![IrRigBinding {
                    target_node: 0,
                    target: vecanim::ir::IrBindingTarget::TransformTx,
                    interpolate: vecanim::ir::IrInterpMode::Linear,
                    additive: true,
                    values: vecanim::ir::IrBindingValues::Scalar(vec![0.0, 16.0]),
                }],
            }],
            physics: Vec::new(),
            textures: Vec::new(),
            vector_scene: Some(IrScene {
                gradients: Vec::new(),
                clip_paths: Vec::new(),
                masks: Vec::new(),
                nodes: vec![IrNode::Shape(IrShape {
                    geom: IrGeom::Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 8.0,
                        h: 8.0,
                        rx: 0.0,
                        ry: 0.0,
                    },
                    fill: IrPaint::Solid(IrColor::Rgba(0xFF00_00FF)),
                    fill_opacity: 1.0,
                    fill_rule_evenodd: false,
                    stroke: IrPaint::None,
                    stroke_opacity: 1.0,
                    stroke_width: 0.0,
                    stroke_linecap: IrLineCap::Butt,
                    stroke_linejoin: IrLineJoin::Miter,
                    stroke_miterlimit: 4.0,
                    stroke_dasharray: Vec::new(),
                    stroke_dashoffset: 0.0,
                    paint_order_stroke_first: false,
                    transform: IDENTITY_TRANSFORM,
                    opacity: 1.0,
                    visible: true,
                    clip_id: None,
                    mask_id: None,
                })],
                root_children: 0..1,
                static_pose_time_ms: None,
                static_overrides: Vec::new(),
                tracks: Vec::new(),
            }),
        };
        let bytes = CompiledAsset {
            flags: AssetFlags(AssetFlags::RIGGED),
            view_box: [0.0, 0.0, 32.0, 32.0],
            width: Some(32.0),
            height: Some(32.0),
            anim: None,
            payload: IrPayload::Rigged(Box::new(rig_scene)),
        }
        .encode();

        unsafe {
            let mut st = VaStatus::ErrInvalidArg;
            let asset = va_asset_decode(bytes.as_ptr(), bytes.len(), &mut st);
            assert!(!asset.is_null() && st == VaStatus::Ok);
            let rig = va_rig_new(asset, &mut st);
            assert!(!rig.is_null() && st == VaStatus::Ok);
            let prep = va_prepared_rig_new();
            let rsc = va_rig_scratch_new(512);
            assert_eq!(va_prepared_rig_prepare(prep, rig, asset, 32, 32, 16, ptr::null()), VaStatus::Ok);

            // Simulate non-atomic target ABA: mutate parameter pose while forcing `rig_id` and `pose_epoch`
            // back to the exact values captured inside `prep` at the same `rig` address.
            let saved_id = (*rig).rig_id;
            let saved_epoch = (*rig).pose_epoch;
            assert_eq!(va_rig_set_param(rig, asset, 0, 12.0, 0.0), VaStatus::Ok);
            (*rig).rig_id = saved_id;
            (*rig).pose_epoch = saved_epoch;

            let mut fb = [0u16; 32 * 16];
            let surf = VaSurface {
                format: VaPixelFormat::Rgb565Le,
                width: 32,
                height: 16,
                stride_bytes: 0,
                pixels: fb.as_mut_ptr().cast(),
            };
            assert_eq!(
                va_prepared_rig_render_tile(prep, rig, asset, 0, 0, ptr::null(), &surf, rsc),
                VaStatus::ErrInvalidArg,
                "pose_digest must reject stale VaPreparedRig even on identical (rig_addr, rig_id, pose_epoch)"
            );

            va_rig_scratch_free(rsc);
            va_prepared_rig_free(prep);
            va_rig_free(rig);
            va_asset_free(asset);
        }
    }
}
