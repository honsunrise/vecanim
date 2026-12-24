//! Dual-core ESP32-P4 Core 1 parallel band & work-stealing 1:1 tile rasterizer.
//!
//! - **Live2D (1:1 native pixels)**: Core 0 and Core 1 dynamically work-steal `224x64` tiles
//!   (each 128-byte L2 cache-line aligned in rotated PSRAM FB), rasterizing into disjoint HP-SRAM
//!   tile buffers and blitting 1:1 directly into the framebuffer in parallel with zero false sharing.
//! - **Bad Apple (720x540)**: Core 0 renders top band (`y = 0..90`) while Core 1 renders bottom
//!   band (`y = 90..180`) in parallel.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use alloc::vec;
use esp_hal::peripherals::CPU_CTRL;
use esp_hal::system::{AppCoreGuard, CpuControl, Stack};
use vecanim::{
    AssetRef, CompiledAsset, EvaluatedScene, NodeOverride, PreparedVectorStrips, RenderOptions,
    Rgb565Surface, render_evaluated_tile_with_bounds, render_stream_tile,
};
use vecanim_mesh::{
    PreparedRigFrame, RigRenderOptions, RigRenderScratch, render_prepared_rig_tile,
};
use vecanim_rig::EvaluatedRig;

use crate::canvas::{LOG_H, LOG_W, PHYS_H, PHYS_W};

const STATE_IDLE: u32 = 0;
const STATE_READY: u32 = 1;
const STATE_DONE: u32 = 2;

static JOB_STATE: AtomicU32 = AtomicU32::new(STATE_IDLE);
static NEXT_TILE: AtomicUsize = AtomicUsize::new(0);
static CORE1_PREP_OK: AtomicBool = AtomicBool::new(false);
static mut APP_CORE_STACK: Stack<16384> = Stack::new();

struct SyncCore1Strips(UnsafeCell<Option<PreparedVectorStrips>>);
unsafe impl Sync for SyncCore1Strips {}
static CORE1_STRIPS: SyncCore1Strips = SyncCore1Strips(UnsafeCell::new(None));

#[derive(Clone, Copy)]
enum JobKind {
    None,
    /// Phase 1: Core 1 flattens `[first_strip .. first_strip + strip_count)` into `CORE1_STRIPS`.
    PrepareVectorStripRange {
        asset: *const CompiledAsset,
        eval: *const EvaluatedScene<'static>,
        bounds_ptr: *const Option<[f32; 4]>,
        bounds_len: usize,
        full_w: u32,
        full_h: u32,
        tile_h: u32,
        first_strip: usize,
        strip_count: usize,
        opts: RenderOptions,
    },
    /// Phase 2: Dynamic work-stealing across all `0..total_strips` spanning `[top_strips, CORE1_STRIPS]`.
    SplitPreparedVectorStripBatch {
        top_strips: *const PreparedVectorStrips,
        bot_strips: *const PreparedVectorStrips,
        split_strip: usize,
        total_strips: usize,
        tile_w: u32,
        tile_h: u32,
        stage_x: i32,
        stage_y: i32,
        bg: u16,
        fb_ptr: *mut u16,
        core1_tile_ptr: *mut u16,
    },
    /// Pre-flattened 1:1 horizontal strip batch for solid-fill Route A vector puppets.
    PreparedVectorStripBatch {
        strips: *const PreparedVectorStrips,
        tile_w: u32,
        tile_h: u32,
        total_strips: usize,
        stage_x: i32,
        stage_y: i32,
        bg: u16,
        fb_ptr: *mut u16,
        core1_tile_ptr: *mut u16,
    },
    /// Work-stealing 1:1 tile batch for Route A vector puppets (Core 0 + Core 1 race on `NEXT_TILE`).
    VectorTileBatch {
        asset: *const CompiledAsset,
        eval: *const EvaluatedScene<'static>,
        bounds_ptr: *const Option<[f32; 4]>,
        bounds_len: usize,
        full_w: u32,
        full_h: u32,
        tile_w: u32,
        tile_h: u32,
        cols: usize,
        total_tiles: usize,
        stage_x: i32,
        stage_y: i32,
        bg: u16,
        fb_ptr: *mut u16,
        core1_tile_ptr: *mut u16,
        opts: RenderOptions,
    },
    /// Work-stealing 1:1 tile batch for Route B mesh puppets (Core 0 + Core 1 race on `NEXT_TILE`).
    RigMeshTileBatch {
        asset: *const CompiledAsset,
        eval: *const EvaluatedRig,
        prepared: *const PreparedRigFrame,
        tile_w: u32,
        tile_h: u32,
        cols: usize,
        total_tiles: usize,
        stage_x: i32,
        stage_y: i32,
        bg: u16,
        fb_ptr: *mut u16,
        core1_tile_ptr: *mut u16,
        opts: RigRenderOptions,
    },
    /// Single bottom-half band for Bad Apple zero-alloc streaming.
    StreamTile {
        va01_ptr: *const u8,
        va01_len: usize,
        full_w: u32,
        full_h: u32,
        tile_y: i32,
        dst_ptr: *mut u16,
        dst_h: u32,
        opts: RenderOptions,
    },
}

struct SyncJobCell(UnsafeCell<JobKind>);
unsafe impl Sync for SyncJobCell {}

static JOB_SLOT: SyncJobCell = SyncJobCell(UnsafeCell::new(JobKind::None));

/// Blits a logical `(w x h)` RGB565 tile 1:1 directly into the rotated physical framebuffer.
///
/// # Safety
/// Caller must ensure `(dst_x..dst_x+w, dst_y..dst_y+h)` is disjoint from any concurrent writer's
/// cache lines in `fb_ptr` (`dst_y` and `h` multiples of 32 guarantee 64-byte L2 cache-line alignment).
#[inline]
pub unsafe fn blit_tile_1x_raw(
    fb_ptr: *mut u16,
    dst_x: i32,
    dst_y: i32,
    w: usize,
    h: usize,
    src: &[u16],
) {
    let x0 = dst_x.max(0);
    let y0 = dst_y.max(0);
    let x1 = (dst_x + w as i32).min(LOG_W);
    let y1 = (dst_y + h as i32).min(LOG_H);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let y_start = y0 as usize;
    let y_end = y1 as usize;
    let sy0 = (y0 - dst_y) as usize;
    let len = y_end - y_start;
    let aligned_u32 = y_start.is_multiple_of(2)
        && y_end.is_multiple_of(2)
        && (fb_ptr as usize).is_multiple_of(core::mem::align_of::<u32>());
    let stride2 = w * 2;
    for lx in x0..x1 {
        let sx = (lx - dst_x) as usize;
        let row_off = ((PHYS_H as i32 - 1 - lx) as usize) * PHYS_W + y_start;
        let dst_ptr = unsafe { fb_ptr.add(row_off) };
        let mut src_idx = sy0 * w + sx;
        if aligned_u32 {
            let dst32 = unsafe { core::slice::from_raw_parts_mut(dst_ptr as *mut u32, len / 2) };
            for d in dst32 {
                let p0 = src[src_idx] as u32;
                let p1 = src[src_idx + w] as u32;
                *d = p0 | (p1 << 16);
                src_idx += stride2;
            }
        } else {
            let dst16 = unsafe { core::slice::from_raw_parts_mut(dst_ptr, len) };
            for dst in dst16 {
                *dst = src[src_idx];
                src_idx += w;
            }
        }
    }
}

/// Dynamically work-steals strips across `[0..total_strips)` from the two parallel-prepared halves
/// (`top_strips` covers `0..split_strip`, `bot_strips` covers `split_strip..total_strips`),
/// eliminating all static load-balance stalls between Core 0 and Core 1.
#[inline]
#[allow(clippy::too_many_arguments)]
fn run_split_prepared_vector_strip_worker(
    top_strips: &PreparedVectorStrips,
    bot_strips: &PreparedVectorStrips,
    split_strip: usize,
    total_strips: usize,
    tile_w: u32,
    tile_h: u32,
    stage_x: i32,
    stage_y: i32,
    bg: u16,
    fb_ptr: *mut u16,
    local_tile: &mut [u16],
    scratch: &mut vecanim::RenderScratch,
) {
    let tw = tile_w as usize;
    let th = tile_h as usize;
    loop {
        let idx = NEXT_TILE.fetch_add(1, Ordering::Relaxed);
        if idx >= total_strips {
            break;
        }
        let ty = (idx * th) as i32;
        local_tile[..tw * th].fill(bg);
        if let Some(mut surf) = Rgb565Surface::new(tile_w, tile_h, &mut local_tile[..tw * th]) {
            if idx < split_strip {
                top_strips.render_strip(idx, &mut surf, scratch.cells_mut());
            } else {
                bot_strips.render_strip(idx - split_strip, &mut surf, scratch.cells_mut());
            }
        }
        unsafe {
            blit_tile_1x_raw(fb_ptr, stage_x, stage_y + ty, tw, th, &local_tile[..tw * th]);
        }
    }
}

/// Runs the work-stealing loop for one core (called by both Core 0 and Core 1 concurrently).
#[inline]
#[allow(clippy::too_many_arguments)]
fn run_prepared_vector_strip_worker(
    strips: &PreparedVectorStrips,
    tile_w: u32,
    tile_h: u32,
    total_strips: usize,
    stage_x: i32,
    stage_y: i32,
    bg: u16,
    fb_ptr: *mut u16,
    local_tile: &mut [u16],
    scratch: &mut vecanim::RenderScratch,
) {
    let tw = tile_w as usize;
    let th = tile_h as usize;
    loop {
        let idx = NEXT_TILE.fetch_add(1, Ordering::Relaxed);
        if idx >= total_strips {
            break;
        }
        let ty = (idx * th) as i32;
        local_tile[..tw * th].fill(bg);
        if let Some(mut surf) = Rgb565Surface::new(tile_w, tile_h, &mut local_tile[..tw * th]) {
            strips.render_strip(idx, &mut surf, scratch.cells_mut());
        }
        unsafe {
            blit_tile_1x_raw(fb_ptr, stage_x, stage_y + ty, tw, th, &local_tile[..tw * th]);
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn run_vector_tile_worker(
    asset: &CompiledAsset,
    eval: &EvaluatedScene<'_>,
    node_bounds: Option<&[Option<[f32; 4]>]>,
    full_w: u32,
    full_h: u32,
    tile_w: u32,
    tile_h: u32,
    cols: usize,
    total_tiles: usize,
    stage_x: i32,
    stage_y: i32,
    bg: u16,
    fb_ptr: *mut u16,
    local_tile: &mut [u16],
    opts: RenderOptions,
    scratch: &mut vecanim::RenderScratch,
) {
    let tw = tile_w as usize;
    let th = tile_h as usize;
    loop {
        let idx = NEXT_TILE.fetch_add(1, Ordering::Relaxed);
        if idx >= total_tiles {
            break;
        }
        let col = idx % cols;
        let row = idx / cols;
        let tx = (col * tw) as i32;
        let ty = (row * th) as i32;
        local_tile[..tw * th].fill(bg);
        if let Some(mut surf) = Rgb565Surface::new(tile_w, tile_h, &mut local_tile[..tw * th]) {
            render_evaluated_tile_with_bounds(
                asset,
                eval,
                node_bounds,
                full_w,
                full_h,
                tx,
                ty,
                opts,
                &mut surf,
                scratch,
            );
        }
        unsafe {
            blit_tile_1x_raw(fb_ptr, stage_x + tx, stage_y + ty, tw, th, &local_tile[..tw * th]);
        }
    }
}

/// Runs the work-stealing loop for one core on Route B Inochi2D mesh puppets.
#[inline]
#[allow(clippy::too_many_arguments)]
fn run_rig_mesh_tile_worker(
    asset: &CompiledAsset,
    eval: &EvaluatedRig,
    prepared: &PreparedRigFrame,
    tile_w: u32,
    tile_h: u32,
    cols: usize,
    total_tiles: usize,
    stage_x: i32,
    stage_y: i32,
    bg: u16,
    fb_ptr: *mut u16,
    local_tile: &mut [u16],
    opts: RigRenderOptions,
    scratch: &mut RigRenderScratch,
) {
    let tw = tile_w as usize;
    let th = tile_h as usize;
    loop {
        let idx = NEXT_TILE.fetch_add(1, Ordering::Relaxed);
        if idx >= total_tiles {
            break;
        }
        let col = idx % cols;
        let row = idx / cols;
        let tx = (col * tw) as i32;
        let ty = (row * th) as i32;
        local_tile[..tw * th].fill(bg);
        if let Some(mut surf) = Rgb565Surface::new(tile_w, tile_h, &mut local_tile[..tw * th]) {
            render_prepared_rig_tile(asset, eval, prepared, tx, ty, opts, &mut surf, scratch);
        }
        unsafe {
            blit_tile_1x_raw(fb_ptr, stage_x + tx, stage_y + ty, tw, th, &local_tile[..tw * th]);
        }
    }
}

/// Starts Core 1 with a pre-allocated HP-SRAM-pinned `RigRenderScratch`.
pub fn start_core1(
    cpu_ctrl: CPU_CTRL<'static>,
    mut rig_scratch: RigRenderScratch,
) -> AppCoreGuard<'static> {
    let mut ctrl = CpuControl::new(cpu_ctrl);
    let mut overrides = vec![NodeOverride::default(); 32];
    unsafe {
        *CORE1_STRIPS.0.get() = Some(PreparedVectorStrips::new());
    }
    #[allow(static_mut_refs)]
    let stack = unsafe { &mut APP_CORE_STACK };
    ctrl.start_app_core(stack, move || {
        loop {
            while JOB_STATE.load(Ordering::Acquire) != STATE_READY {
                core::hint::spin_loop();
            }
            let job = unsafe { *JOB_SLOT.0.get() };
            match job {
                JobKind::None => {}
                JobKind::PrepareVectorStripRange {
                    asset,
                    eval,
                    bounds_ptr,
                    bounds_len,
                    full_w,
                    full_h,
                    tile_h,
                    first_strip,
                    strip_count,
                    opts,
                } => {
                    let asset_ref = unsafe { &*asset };
                    let eval_ref = unsafe { &*eval };
                    let bounds_opt = if !bounds_ptr.is_null() && bounds_len > 0 {
                        Some(unsafe { core::slice::from_raw_parts(bounds_ptr, bounds_len) })
                    } else {
                        None
                    };
                    let ok = unsafe { (*CORE1_STRIPS.0.get()).as_mut() }.is_some_and(|s| {
                        s.prepare_strip_range(
                            asset_ref,
                            eval_ref,
                            bounds_opt,
                            full_w,
                            full_h,
                            tile_h,
                            first_strip,
                            strip_count,
                            opts,
                        )
                    });
                    CORE1_PREP_OK.store(ok, Ordering::Relaxed);
                }
                JobKind::SplitPreparedVectorStripBatch {
                    top_strips,
                    bot_strips,
                    split_strip,
                    total_strips,
                    tile_w,
                    tile_h,
                    stage_x,
                    stage_y,
                    bg,
                    fb_ptr,
                    core1_tile_ptr,
                } => {
                    let top_ref = unsafe { &*top_strips };
                    let bot_ref = unsafe { &*bot_strips };
                    let local_tile = unsafe {
                        core::slice::from_raw_parts_mut(
                            core1_tile_ptr,
                            (tile_w * tile_h) as usize,
                        )
                    };
                    run_split_prepared_vector_strip_worker(
                        top_ref,
                        bot_ref,
                        split_strip,
                        total_strips,
                        tile_w,
                        tile_h,
                        stage_x,
                        stage_y,
                        bg,
                        fb_ptr,
                        local_tile,
                        &mut rig_scratch.vector_scratch,
                    );
                }
                JobKind::PreparedVectorStripBatch {
                    strips,
                    tile_w,
                    tile_h,
                    total_strips,
                    stage_x,
                    stage_y,
                    bg,
                    fb_ptr,
                    core1_tile_ptr,
                } => {
                    let strips_ref = unsafe { &*strips };
                    let local_tile = unsafe {
                        core::slice::from_raw_parts_mut(
                            core1_tile_ptr,
                            (tile_w * tile_h) as usize,
                        )
                    };
                    run_prepared_vector_strip_worker(
                        strips_ref,
                        tile_w,
                        tile_h,
                        total_strips,
                        stage_x,
                        stage_y,
                        bg,
                        fb_ptr,
                        local_tile,
                        &mut rig_scratch.vector_scratch,
                    );
                }
                JobKind::VectorTileBatch {
                    asset,
                    eval,
                    bounds_ptr,
                    bounds_len,
                    full_w,
                    full_h,
                    tile_w,
                    tile_h,
                    cols,
                    total_tiles,
                    stage_x,
                    stage_y,
                    bg,
                    fb_ptr,
                    core1_tile_ptr,
                    opts,
                } => {
                    let asset_ref = unsafe { &*asset };
                    let eval_ref = unsafe { &*eval };
                    let bounds_opt = if !bounds_ptr.is_null() && bounds_len > 0 {
                        Some(unsafe { core::slice::from_raw_parts(bounds_ptr, bounds_len) })
                    } else {
                        None
                    };
                    let local_tile = unsafe {
                        core::slice::from_raw_parts_mut(
                            core1_tile_ptr,
                            (tile_w * tile_h) as usize,
                        )
                    };
                    run_vector_tile_worker(
                        asset_ref,
                        eval_ref,
                        bounds_opt,
                        full_w,
                        full_h,
                        tile_w,
                        tile_h,
                        cols,
                        total_tiles,
                        stage_x,
                        stage_y,
                        bg,
                        fb_ptr,
                        local_tile,
                        opts,
                        &mut rig_scratch.vector_scratch,
                    );
                }
                JobKind::RigMeshTileBatch {
                    asset,
                    eval,
                    prepared,
                    tile_w,
                    tile_h,
                    cols,
                    total_tiles,
                    stage_x,
                    stage_y,
                    bg,
                    fb_ptr,
                    core1_tile_ptr,
                    opts,
                } => {
                    let asset_ref = unsafe { &*asset };
                    let eval_ref = unsafe { &*eval };
                    let prepared_ref = unsafe { &*prepared };
                    let local_tile = unsafe {
                        core::slice::from_raw_parts_mut(
                            core1_tile_ptr,
                            (tile_w * tile_h) as usize,
                        )
                    };
                    run_rig_mesh_tile_worker(
                        asset_ref,
                        eval_ref,
                        prepared_ref,
                        tile_w,
                        tile_h,
                        cols,
                        total_tiles,
                        stage_x,
                        stage_y,
                        bg,
                        fb_ptr,
                        local_tile,
                        opts,
                        &mut rig_scratch,
                    );
                }
                JobKind::StreamTile {
                    va01_ptr,
                    va01_len,
                    full_w,
                    full_h,
                    tile_y,
                    dst_ptr,
                    dst_h,
                    opts,
                } => {
                    let va01 = unsafe { core::slice::from_raw_parts(va01_ptr, va01_len) };
                    let dst = unsafe {
                        core::slice::from_raw_parts_mut(dst_ptr, (full_w * dst_h) as usize)
                    };
                    if let Ok(aref) = AssetRef::parse(va01)
                        && let Some(mut surf) = Rgb565Surface::new(full_w, dst_h, dst)
                    {
                        let _ = render_stream_tile(
                            &aref,
                            full_w,
                            full_h,
                            0,
                            tile_y,
                            opts,
                            &mut surf,
                            rig_scratch.vector_scratch.cells_mut(),
                            &mut overrides,
                            None,
                        );
                    }
                }
            }
            JOB_STATE.store(STATE_DONE, Ordering::Release);
        }
    })
    .expect("Failed to start ESP32-P4 Core 1")
}

/// Renders a full 1:1 Route A vector stage across Core 0 + Core 1 via dynamic tile work-stealing,
/// blitting each tile directly into `fb_ptr`.
/// Flattens and rasterizes a full 1:1 Route A vector stage across Core 0 and Core 1 in parallel
/// (`0..split_strip` on Core 0, `split_strip..total_strips` on Core 1), parallelizing both
/// curve subdivision (`prepare_strip_range`) and single-pass dense scanline rasterization.
#[allow(clippy::too_many_arguments)]
pub fn render_vector_stage_parallel_strips_1x_dual_core(
    core0_strips: &mut PreparedVectorStrips,
    asset: &CompiledAsset,
    eval: &EvaluatedScene<'_>,
    node_bounds: Option<&[Option<[f32; 4]>]>,
    full_w: u32,
    full_h: u32,
    tile_w: u32,
    tile_h: u32,
    stage_x: i32,
    stage_y: i32,
    bg: u16,
    fb_ptr: *mut u16,
    core0_tile: &mut [u16],
    core1_tile: &mut [u16],
    opts: RenderOptions,
    core0_scratch: &mut vecanim::RenderScratch,
) {
    let total_strips = full_h.div_ceil(tile_h) as usize;
    // Strip 0..1 has minimal sky/ahoge geometry while strips 2..11 hold hair/face/torso:
    // splitting preparation at 7 / 5 balances curve subdivision evenly across Core 0 and Core 1,
    // and Phase 2 then dynamically work-steals all 12 strips across both cores!
    let split_strip = (total_strips * 7 / 12).clamp(1, total_strips.saturating_sub(1));
    let eval_erased: *const EvaluatedScene<'static> = (eval as *const EvaluatedScene<'_>).cast();
    let (bounds_ptr, bounds_len) = match node_bounds {
        Some(b) => (b.as_ptr(), b.len()),
        None => (core::ptr::null(), 0),
    };
    if total_strips > split_strip {
        unsafe {
            *JOB_SLOT.0.get() = JobKind::PrepareVectorStripRange {
                asset: asset as *const CompiledAsset,
                eval: eval_erased,
                bounds_ptr,
                bounds_len,
                full_w,
                full_h,
                tile_h,
                first_strip: split_strip,
                strip_count: total_strips - split_strip,
                opts,
            };
        }
        JOB_STATE.store(STATE_READY, Ordering::Release);
    }

    let c0_ok = core0_strips.prepare_strip_range(
        asset,
        eval,
        node_bounds,
        full_w,
        full_h,
        tile_h,
        0,
        split_strip.max(1).min(total_strips),
        opts,
    );

    let c1_ok = if total_strips > split_strip {
        wait_core1();
        CORE1_PREP_OK.load(Ordering::Relaxed)
    } else {
        true
    };

    if c0_ok && c1_ok {
        let Some(bot_strips) = (unsafe { (*CORE1_STRIPS.0.get()).as_ref() }) else {
            return;
        };
        NEXT_TILE.store(0, Ordering::Relaxed);
        unsafe {
            *JOB_SLOT.0.get() = JobKind::SplitPreparedVectorStripBatch {
                top_strips: core0_strips as *const PreparedVectorStrips,
                bot_strips: bot_strips as *const PreparedVectorStrips,
                split_strip,
                total_strips,
                tile_w,
                tile_h,
                stage_x,
                stage_y,
                bg,
                fb_ptr,
                core1_tile_ptr: core1_tile.as_mut_ptr(),
            };
        }
        JOB_STATE.store(STATE_READY, Ordering::Release);

        run_split_prepared_vector_strip_worker(
            core0_strips,
            bot_strips,
            split_strip,
            total_strips,
            tile_w,
            tile_h,
            stage_x,
            stage_y,
            bg,
            fb_ptr,
            core0_tile,
            core0_scratch,
        );
        wait_core1();
    } else {
        render_vector_stage_1x_dual_core(
            asset,
            eval,
            node_bounds,
            full_w,
            full_h,
            tile_w,
            tile_h,
            stage_x,
            stage_y,
            bg,
            fb_ptr,
            core0_tile,
            core1_tile,
            opts,
            core0_scratch,
        );
    }
}

/// Renders a pre-flattened [`PreparedVectorStrips`] batch across Core 0 + Core 1 via dynamic
/// strip work-stealing, blitting each strip 1:1 directly into `fb_ptr`.
#[allow(clippy::too_many_arguments)]
pub fn render_prepared_vector_strips_1x_dual_core(
    strips: &PreparedVectorStrips,
    tile_w: u32,
    tile_h: u32,
    stage_x: i32,
    stage_y: i32,
    bg: u16,
    fb_ptr: *mut u16,
    core0_tile: &mut [u16],
    core1_tile: &mut [u16],
    core0_scratch: &mut vecanim::RenderScratch,
) {
    let total_strips = strips.num_strips();
    NEXT_TILE.store(0, Ordering::Relaxed);
    unsafe {
        *JOB_SLOT.0.get() = JobKind::PreparedVectorStripBatch {
            strips: strips as *const PreparedVectorStrips,
            tile_w,
            tile_h,
            total_strips,
            stage_x,
            stage_y,
            bg,
            fb_ptr,
            core1_tile_ptr: core1_tile.as_mut_ptr(),
        };
    }
    JOB_STATE.store(STATE_READY, Ordering::Release);

    run_prepared_vector_strip_worker(
        strips,
        tile_w,
        tile_h,
        total_strips,
        stage_x,
        stage_y,
        bg,
        fb_ptr,
        core0_tile,
        core0_scratch,
    );
    wait_core1();
}

#[allow(clippy::too_many_arguments)]
pub fn render_vector_stage_1x_dual_core(
    asset: &CompiledAsset,
    eval: &EvaluatedScene<'_>,
    node_bounds: Option<&[Option<[f32; 4]>]>,
    full_w: u32,
    full_h: u32,
    tile_w: u32,
    tile_h: u32,
    stage_x: i32,
    stage_y: i32,
    bg: u16,
    fb_ptr: *mut u16,
    core0_tile: &mut [u16],
    core1_tile: &mut [u16],
    opts: RenderOptions,
    core0_scratch: &mut vecanim::RenderScratch,
) {
    let cols = (full_w / tile_w) as usize;
    let rows = (full_h / tile_h) as usize;
    let total_tiles = cols * rows;
    NEXT_TILE.store(0, Ordering::Relaxed);
    let eval_erased: *const EvaluatedScene<'static> =
        (eval as *const EvaluatedScene<'_>).cast();
    let (bounds_ptr, bounds_len) = match node_bounds {
        Some(b) => (b.as_ptr(), b.len()),
        None => (core::ptr::null(), 0),
    };
    unsafe {
        *JOB_SLOT.0.get() = JobKind::VectorTileBatch {
            asset: asset as *const CompiledAsset,
            eval: eval_erased,
            bounds_ptr,
            bounds_len,
            full_w,
            full_h,
            tile_w,
            tile_h,
            cols,
            total_tiles,
            stage_x,
            stage_y,
            bg,
            fb_ptr,
            core1_tile_ptr: core1_tile.as_mut_ptr(),
            opts,
        };
    }
    JOB_STATE.store(STATE_READY, Ordering::Release);

    run_vector_tile_worker(
        asset,
        eval,
        node_bounds,
        full_w,
        full_h,
        tile_w,
        tile_h,
        cols,
        total_tiles,
        stage_x,
        stage_y,
        bg,
        fb_ptr,
        core0_tile,
        opts,
        core0_scratch,
    );
    wait_core1();
}

/// Renders a full 1:1 Route B Inochi2D mesh stage across Core 0 + Core 1 via dynamic tile
/// work-stealing over a pre-projected [`PreparedRigFrame`], blitting each tile directly into `fb_ptr`.
#[allow(clippy::too_many_arguments)]
pub fn render_rig_mesh_stage_1x_dual_core(
    asset: &CompiledAsset,
    eval: &EvaluatedRig,
    prepared: &PreparedRigFrame,
    full_w: u32,
    full_h: u32,
    tile_w: u32,
    tile_h: u32,
    stage_x: i32,
    stage_y: i32,
    bg: u16,
    fb_ptr: *mut u16,
    core0_tile: &mut [u16],
    core1_tile: &mut [u16],
    opts: RigRenderOptions,
    core0_scratch: &mut RigRenderScratch,
) {
    let cols = (full_w / tile_w) as usize;
    let rows = (full_h / tile_h) as usize;
    let total_tiles = cols * rows;
    NEXT_TILE.store(0, Ordering::Relaxed);
    unsafe {
        *JOB_SLOT.0.get() = JobKind::RigMeshTileBatch {
            asset: asset as *const CompiledAsset,
            eval: eval as *const EvaluatedRig,
            prepared: prepared as *const PreparedRigFrame,
            tile_w,
            tile_h,
            cols,
            total_tiles,
            stage_x,
            stage_y,
            bg,
            fb_ptr,
            core1_tile_ptr: core1_tile.as_mut_ptr(),
            opts,
        };
    }
    JOB_STATE.store(STATE_READY, Ordering::Release);

    run_rig_mesh_tile_worker(
        asset,
        eval,
        prepared,
        tile_w,
        tile_h,
        cols,
        total_tiles,
        stage_x,
        stage_y,
        bg,
        fb_ptr,
        core0_tile,
        opts,
        core0_scratch,
    );
    wait_core1();
}

/// Dispatches a bottom-half zero-alloc stream band to Core 1. Caller MUST call [`wait_core1`]
/// before `dst` is read or dropped.
#[allow(clippy::too_many_arguments)]
pub unsafe fn dispatch_stream_band(
    va01: &'static [u8],
    full_w: u32,
    full_h: u32,
    tile_y: i32,
    dst: &mut [u16],
    dst_h: u32,
    opts: RenderOptions,
) {
    unsafe {
        *JOB_SLOT.0.get() = JobKind::StreamTile {
            va01_ptr: va01.as_ptr(),
            va01_len: va01.len(),
            full_w,
            full_h,
            tile_y,
            dst_ptr: dst.as_mut_ptr(),
            dst_h,
            opts,
        };
    }
    JOB_STATE.store(STATE_READY, Ordering::Release);
}

/// Waits until Core 1 finishes the dispatched job.
#[inline]
pub fn wait_core1() {
    while JOB_STATE.load(Ordering::Acquire) != STATE_DONE {
        core::hint::spin_loop();
    }
    JOB_STATE.store(STATE_IDLE, Ordering::Release);
}
