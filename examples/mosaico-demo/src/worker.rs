//! Lock-free dual-core `240x40` horizontal band work-stealing between Core 1 (render coordinator)
//! and Core 0 (USB-HS CDC task idle helper) on ESP32-S31.

use alloc::{vec, vec::Vec};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use vecanim::{
    AssetRef, CompiledAsset, EvaluatedScene, NodeOverride, PreparedVectorStrips, RenderOptions,
    RenderScratch, Rgb565Surface, render_evaluated_tile_with_bounds, render_stream_tile,
};

pub const STAGE_W: usize = 240;
pub const STAGE_H: usize = 240;
pub const BAND_H: usize = 40;
pub const NUM_BANDS: usize = STAGE_H / BAND_H; // 6 bands of 240x40
pub const BAND_PIXELS: usize = STAGE_W * BAND_H; // 9,600 pixels (19,200 bytes)

static JOB_ACTIVE: AtomicBool = AtomicBool::new(false);
static CORE0_IN_JOB: AtomicBool = AtomicBool::new(false);
static NEXT_BAND: AtomicUsize = AtomicUsize::new(0);
static DONE_BANDS: AtomicUsize = AtomicUsize::new(0);
static TOTAL_WORK_ITEMS: AtomicUsize = AtomicUsize::new(NUM_BANDS);

#[derive(Clone, Copy)]
enum BandJob {
    None,
    /// Two-half parallel flatten (`prepare_strip_range`) + rasterization (`0..3` and `3..6`).
    ParallelHalves {
        asset: *const CompiledAsset,
        eval: *const EvaluatedScene<'static>,
        bounds_ptr: *const Option<[f32; 4]>,
        bounds_len: usize,
        bg: u16,
        opts: RenderOptions,
        dst_be_ptr: *mut u8,
    },
    PreparedStrips {
        strips: *const PreparedVectorStrips,
        bg: u16,
        dst_be_ptr: *mut u8,
    },
    Evaluated {
        asset: *const CompiledAsset,
        eval: *const EvaluatedScene<'static>,
        bounds_ptr: *const Option<[f32; 4]>,
        bounds_len: usize,
        bg: u16,
        opts: RenderOptions,
        dst_be_ptr: *mut u8,
    },
    Stream {
        va01_ptr: *const u8,
        va01_len: usize,
        bg: u16,
        opts: RenderOptions,
        dst_be_ptr: *mut u8,
    },
}

struct SyncJob(UnsafeCell<BandJob>);
unsafe impl Sync for SyncJob {}

static JOB_SLOT: SyncJob = SyncJob(UnsafeCell::new(BandJob::None));

struct Core0Scratch {
    tile: Vec<u16>,
    scratch: RenderScratch,
    strips: PreparedVectorStrips,
    overrides: Vec<NodeOverride<'static>>,
}

struct SyncCore0Scratch(UnsafeCell<Option<Core0Scratch>>);
unsafe impl Sync for SyncCore0Scratch {}

static CORE0_SCRATCH: SyncCore0Scratch = SyncCore0Scratch(UnsafeCell::new(None));

/// Pre-allocates Core 0's private `240x40` band buffer and 2600-cell single-pass dense rasterizer
/// scratch in fast 320 MHz internal SRAM at boot.
pub fn init_core0_scratch() {
    let tile = vec![0u16; BAND_PIXELS];
    let scratch = RenderScratch::with_capacity(2600, 2, 4096);
    let strips = PreparedVectorStrips::new();
    let overrides = vec![NodeOverride::default(); 64];
    unsafe {
        *CORE0_SCRATCH.0.get() = Some(Core0Scratch {
            tile,
            scratch,
            strips,
            overrides,
        });
    }
}

/// Converts native-endian RGB565 pixels in `src` (internal SRAM) into big-endian RGB565 bytes
/// in `dst_be` 2 pixels (`u32`) at a time.
#[inline]
pub fn copy_rgb565_to_be_bytes(src: &[u16], dst_be: &mut [u8]) {
    let n = src.len();
    debug_assert!(dst_be.len() >= n * 2);
    if (src.as_ptr() as usize).is_multiple_of(4) && (dst_be.as_mut_ptr() as usize).is_multiple_of(4)
    {
        let words = n / 2;
        let src32 = unsafe { core::slice::from_raw_parts(src.as_ptr().cast::<u32>(), words) };
        let dst32 =
            unsafe { core::slice::from_raw_parts_mut(dst_be.as_mut_ptr().cast::<u32>(), words) };
        for (d, &w) in dst32.iter_mut().zip(src32.iter()) {
            *d = ((w >> 8) & 0x00FF_00FF) | ((w & 0x00FF_00FF) << 8);
        }
        if !n.is_multiple_of(2) {
            let be = src[n - 1].to_be_bytes();
            dst_be[(n - 1) * 2] = be[0];
            dst_be[(n - 1) * 2 + 1] = be[1];
        }
    } else {
        for (i, &px) in src.iter().enumerate() {
            let be = px.to_be_bytes();
            dst_be[i * 2] = be[0];
            dst_be[i * 2 + 1] = be[1];
        }
    }
}

#[inline]
fn execute_parallel_half(
    half_idx: usize,
    asset: &CompiledAsset,
    eval: &EvaluatedScene<'_>,
    node_bounds: Option<&[Option<[f32; 4]>]>,
    bg: u16,
    opts: RenderOptions,
    dst_be_ptr: *mut u8,
    strips: &mut PreparedVectorStrips,
    tile: &mut [u16],
    scratch: &mut RenderScratch,
) {
    let half_bands = NUM_BANDS / 2;
    // Item 0 (claimed first by Core 1) = bottom half (3..6); Item 1 (available for Core 0) = top half (0..3).
    let (first_strip, strip_count) = if half_idx == 0 {
        (half_bands, NUM_BANDS - half_bands)
    } else {
        (0, half_bands)
    };
    let ok = strips.prepare_strip_range(
        asset,
        eval,
        node_bounds,
        STAGE_W as u32,
        STAGE_H as u32,
        BAND_H as u32,
        first_strip,
        strip_count,
        opts,
    );
    for local_idx in 0..strip_count {
        let global_band = first_strip + local_idx;
        tile[..BAND_PIXELS].fill(bg);
        if let Some(mut surf) =
            Rgb565Surface::new(STAGE_W as u32, BAND_H as u32, &mut tile[..BAND_PIXELS])
        {
            if ok {
                strips.render_strip(local_idx, &mut surf, scratch.cells_mut());
            } else {
                render_evaluated_tile_with_bounds(
                    asset,
                    eval,
                    node_bounds,
                    STAGE_W as u32,
                    STAGE_H as u32,
                    0,
                    (global_band * BAND_H) as i32,
                    opts,
                    &mut surf,
                    scratch,
                );
            }
        }
        let dst_be = unsafe {
            core::slice::from_raw_parts_mut(
                dst_be_ptr.add(global_band * BAND_PIXELS * 2),
                BAND_PIXELS * 2,
            )
        };
        copy_rgb565_to_be_bytes(&tile[..BAND_PIXELS], dst_be);
    }
    DONE_BANDS.fetch_add(1, Ordering::Release);
}

#[inline]
fn execute_one_band(
    job: BandJob,
    band_idx: usize,
    strips_scratch: &mut PreparedVectorStrips,
    tile: &mut [u16],
    scratch: &mut RenderScratch,
    overrides: &mut [NodeOverride<'static>],
) {
    if let BandJob::ParallelHalves {
        asset,
        eval,
        bounds_ptr,
        bounds_len,
        bg,
        opts,
        dst_be_ptr,
    } = job
    {
        let asset_ref = unsafe { &*asset };
        let eval_ref = unsafe { &*eval };
        let bounds_opt = if !bounds_ptr.is_null() && bounds_len > 0 {
            Some(unsafe { core::slice::from_raw_parts(bounds_ptr, bounds_len) })
        } else {
            None
        };
        execute_parallel_half(
            band_idx,
            asset_ref,
            eval_ref,
            bounds_opt,
            bg,
            opts,
            dst_be_ptr,
            strips_scratch,
            tile,
            scratch,
        );
        return;
    }

    let ty = (band_idx * BAND_H) as i32;
    let dst_be = unsafe {
        match job {
            BandJob::None | BandJob::ParallelHalves { .. } => return,
            BandJob::PreparedStrips { dst_be_ptr, .. }
            | BandJob::Evaluated { dst_be_ptr, .. }
            | BandJob::Stream { dst_be_ptr, .. } => {
                core::slice::from_raw_parts_mut(
                    dst_be_ptr.add(band_idx * BAND_PIXELS * 2),
                    BAND_PIXELS * 2,
                )
            }
        }
    };

    match job {
        BandJob::None | BandJob::ParallelHalves { .. } => return,
        BandJob::PreparedStrips { strips, bg, .. } => {
            tile[..BAND_PIXELS].fill(bg);
            let strips_ref = unsafe { &*strips };
            if let Some(mut surf) =
                Rgb565Surface::new(STAGE_W as u32, BAND_H as u32, &mut tile[..BAND_PIXELS])
            {
                strips_ref.render_strip(band_idx, &mut surf, scratch.cells_mut());
            }
        }
        BandJob::Evaluated {
            asset,
            eval,
            bounds_ptr,
            bounds_len,
            bg,
            opts,
            ..
        } => {
            tile[..BAND_PIXELS].fill(bg);
            let asset_ref = unsafe { &*asset };
            let eval_ref = unsafe { &*eval };
            let bounds_opt = if !bounds_ptr.is_null() && bounds_len > 0 {
                Some(unsafe { core::slice::from_raw_parts(bounds_ptr, bounds_len) })
            } else {
                None
            };
            if let Some(mut surf) =
                Rgb565Surface::new(STAGE_W as u32, BAND_H as u32, &mut tile[..BAND_PIXELS])
            {
                render_evaluated_tile_with_bounds(
                    asset_ref,
                    eval_ref,
                    bounds_opt,
                    STAGE_W as u32,
                    STAGE_H as u32,
                    0,
                    ty,
                    opts,
                    &mut surf,
                    scratch,
                );
            }
        }
        BandJob::Stream {
            va01_ptr,
            va01_len,
            bg,
            opts,
            ..
        } => {
            tile[..BAND_PIXELS].fill(bg);
            let va01 = unsafe { core::slice::from_raw_parts(va01_ptr, va01_len) };
            if let Ok(aref) = AssetRef::parse(va01)
                && let Some(mut surf) =
                    Rgb565Surface::new(STAGE_W as u32, BAND_H as u32, &mut tile[..BAND_PIXELS])
            {
                let _ = render_stream_tile(
                    &aref,
                    STAGE_W as u32,
                    STAGE_H as u32,
                    0,
                    ty,
                    opts,
                    &mut surf,
                    scratch.cells_mut(),
                    overrides,
                    None,
                );
            }
        }
    }

    copy_rgb565_to_be_bytes(&tile[..BAND_PIXELS], dst_be);
    DONE_BANDS.fetch_add(1, Ordering::Release);
}

/// Called cooperatively by Core 0 between USB-HS polls: steals at most 1 `240x40` band (~1.5 ms)
/// so USB-HS packets stay immediately responsive.
#[inline]
pub fn core0_help_one_band() -> bool {
    if !JOB_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    CORE0_IN_JOB.store(true, Ordering::SeqCst);
    if !JOB_ACTIVE.load(Ordering::SeqCst) {
        CORE0_IN_JOB.store(false, Ordering::Release);
        return false;
    }

    let total = TOTAL_WORK_ITEMS.load(Ordering::Relaxed);
    let idx = NEXT_BAND.fetch_add(1, Ordering::Relaxed);
    let did_work = if idx < total {
        let job = unsafe { *JOB_SLOT.0.get() };
        if let Some(c0) = unsafe { (*CORE0_SCRATCH.0.get()).as_mut() } {
            execute_one_band(
                job,
                idx,
                &mut c0.strips,
                &mut c0.tile,
                &mut c0.scratch,
                &mut c0.overrides,
            );
            true
        } else {
            // Fallback safety if Core 0 scratch was not initialized: mark band untouched so Core 1 never deadlocks.
            DONE_BANDS.fetch_add(1, Ordering::Release);
            false
        }
    } else {
        false
    };

    CORE0_IN_JOB.store(false, Ordering::Release);
    did_work
}

/// Parallelizes BOTH curve subdivision (`prepare_strip_range`) and single-pass dense scanline
/// rasterization + RGB565->BE conversion across Core 1 (`y = 120..240`) and Core 0 (`y = 0..120`),
/// with automatic lock-free work-stealing if Core 0 is busy servicing USB-HS packets.
#[allow(clippy::too_many_arguments)]
pub fn render_parallel_vector_stage_dual_core(
    asset: &CompiledAsset,
    eval: &EvaluatedScene<'_>,
    node_bounds: Option<&[Option<[f32; 4]>]>,
    bg: u16,
    opts: RenderOptions,
    dst_be: &mut [u8],
    core1_strips: &mut PreparedVectorStrips,
    core1_tile: &mut [u16],
    core1_scratch: &mut RenderScratch,
    core1_overrides: &mut [NodeOverride<'static>],
) {
    debug_assert!(dst_be.len() >= STAGE_W * STAGE_H * 2);
    let eval_erased: *const EvaluatedScene<'static> = (eval as *const EvaluatedScene<'_>).cast();
    let (bounds_ptr, bounds_len) = match node_bounds {
        Some(b) => (b.as_ptr(), b.len()),
        None => (core::ptr::null(), 0),
    };
    let job = BandJob::ParallelHalves {
        asset: asset as *const CompiledAsset,
        eval: eval_erased,
        bounds_ptr,
        bounds_len,
        bg,
        opts,
        dst_be_ptr: dst_be.as_mut_ptr(),
    };
    run_coordinator(job, 2, core1_strips, core1_tile, core1_scratch, core1_overrides);
}

pub fn render_prepared_strips_stage_dual_core(
    strips: &PreparedVectorStrips,
    bg: u16,
    dst_be: &mut [u8],
    core1_tile: &mut [u16],
    core1_scratch: &mut RenderScratch,
    core1_overrides: &mut [NodeOverride<'static>],
) {
    debug_assert!(dst_be.len() >= STAGE_W * STAGE_H * 2);
    let job = BandJob::PreparedStrips {
        strips: strips as *const PreparedVectorStrips,
        bg,
        dst_be_ptr: dst_be.as_mut_ptr(),
    };
    let mut unused_strips = PreparedVectorStrips::new();
    run_coordinator(
        job,
        NUM_BANDS,
        &mut unused_strips,
        core1_tile,
        core1_scratch,
        core1_overrides,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn render_evaluated_stage_dual_core(
    asset: &CompiledAsset,
    eval: &EvaluatedScene<'_>,
    node_bounds: Option<&[Option<[f32; 4]>]>,
    bg: u16,
    opts: RenderOptions,
    dst_be: &mut [u8],
    core1_tile: &mut [u16],
    core1_scratch: &mut RenderScratch,
    core1_overrides: &mut [NodeOverride<'static>],
) {
    debug_assert!(dst_be.len() >= STAGE_W * STAGE_H * 2);
    let eval_erased: *const EvaluatedScene<'static> = (eval as *const EvaluatedScene<'_>).cast();
    let (bounds_ptr, bounds_len) = match node_bounds {
        Some(b) => (b.as_ptr(), b.len()),
        None => (core::ptr::null(), 0),
    };
    let job = BandJob::Evaluated {
        asset: asset as *const CompiledAsset,
        eval: eval_erased,
        bounds_ptr,
        bounds_len,
        bg,
        opts,
        dst_be_ptr: dst_be.as_mut_ptr(),
    };
    let mut unused_strips = PreparedVectorStrips::new();
    run_coordinator(
        job,
        NUM_BANDS,
        &mut unused_strips,
        core1_tile,
        core1_scratch,
        core1_overrides,
    );
}

pub fn render_stream_stage_dual_core(
    va01: &'static [u8],
    bg: u16,
    opts: RenderOptions,
    dst_be: &mut [u8],
    core1_tile: &mut [u16],
    core1_scratch: &mut RenderScratch,
    core1_overrides: &mut [NodeOverride<'static>],
) {
    debug_assert!(dst_be.len() >= STAGE_W * STAGE_H * 2);
    let job = BandJob::Stream {
        va01_ptr: va01.as_ptr(),
        va01_len: va01.len(),
        bg,
        opts,
        dst_be_ptr: dst_be.as_mut_ptr(),
    };
    let mut unused_strips = PreparedVectorStrips::new();
    run_coordinator(
        job,
        NUM_BANDS,
        &mut unused_strips,
        core1_tile,
        core1_scratch,
        core1_overrides,
    );
}

fn run_coordinator(
    job: BandJob,
    total_items: usize,
    core1_strips: &mut PreparedVectorStrips,
    core1_tile: &mut [u16],
    core1_scratch: &mut RenderScratch,
    core1_overrides: &mut [NodeOverride<'static>],
) {
    TOTAL_WORK_ITEMS.store(total_items, Ordering::Relaxed);
    DONE_BANDS.store(0, Ordering::Relaxed);
    // Reserve item 0 immediately for Core 1 so Core 0 grabs item 1 right away with zero contention!
    NEXT_BAND.store(1, Ordering::Relaxed);
    unsafe {
        *JOB_SLOT.0.get() = job;
    }
    JOB_ACTIVE.store(true, Ordering::SeqCst);

    execute_one_band(
        job,
        0,
        core1_strips,
        core1_tile,
        core1_scratch,
        core1_overrides,
    );

    loop {
        let idx = NEXT_BAND.fetch_add(1, Ordering::Relaxed);
        if idx >= total_items {
            break;
        }
        execute_one_band(
            job,
            idx,
            core1_strips,
            core1_tile,
            core1_scratch,
            core1_overrides,
        );
    }

    while DONE_BANDS.load(Ordering::Acquire) < total_items {
        core::hint::spin_loop();
    }
    JOB_ACTIVE.store(false, Ordering::SeqCst);
    while CORE0_IN_JOB.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    unsafe {
        *JOB_SLOT.0.get() = BandJob::None;
    }
}
