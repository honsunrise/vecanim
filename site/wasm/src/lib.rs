use core::alloc::Layout;
use std::cell::RefCell;

use vecanim::{
    AssetRef, CellNode, CompiledAsset, IrPayload, NodeOverride, OwnedStreamCodecScratch, RenderOptions,
    RenderScratch, Rgb, Rgba8888Surface, emit_svg, render_asset_with_scratch, render_stream_with_codec,
    unpremultiply_rgba_slice,
};
use vecanim_mesh::{RigRenderOptions, RigRenderScratch, TextureFilter, render_rig_asset};
use vecanim_rig::{EvaluatedRig, RigRuntime};

struct Slot {
    raw: Vec<u8>,
    version: u8,
    codec_byte: u8,
    is_rigged: bool,
    compiled: Option<CompiledAsset>,
    rig_runtime: Option<RigRuntime>,
}

impl Slot {
    fn compiled_mut(&mut self) -> Option<&CompiledAsset> {
        if self.compiled.is_none() {
            self.compiled = CompiledAsset::decode(&self.raw).ok();
        }
        self.compiled.as_ref()
    }

    fn ensure_rig(&mut self) -> Option<(&CompiledAsset, &mut RigRuntime)> {
        if self.compiled.is_none() {
            self.compiled = CompiledAsset::decode(&self.raw).ok();
        }
        let compiled = self.compiled.as_ref()?;
        let IrPayload::Rigged(ref rig) = compiled.payload else {
            return None;
        };
        let rt = self.rig_runtime.get_or_insert_with(|| RigRuntime::new(rig));
        Some((compiled, rt))
    }
}

struct EngineState {
    slots: Vec<Slot>,
    scratch: RenderScratch,
    rig_scratch: RigRenderScratch,
    rig_eval: EvaluatedRig,
    codec_scratch: OwnedStreamCodecScratch,
    last_stream_handle: i32,
    cells: Vec<CellNode>,
    last_svg: String,
}

impl EngineState {
    fn new() -> Self {
        let mut scratch = RenderScratch::with_capacity(4096, 2, 16 * 1024);
        scratch.reserve_pixmap(64 * 1024);
        Self {
            slots: Vec::new(),
            scratch,
            rig_scratch: RigRenderScratch::new(),
            rig_eval: EvaluatedRig::new(),
            codec_scratch: OwnedStreamCodecScratch::new(256 * 1024, 16_384, 2_048),
            last_stream_handle: -1,
            cells: vec![CellNode::default(); 4096],
            last_svg: String::new(),
        }
    }
}

struct SyncCell(RefCell<Option<EngineState>>);
// Safety: wasm32-unknown-unknown without atomics is single-threaded.
unsafe impl Sync for SyncCell {}

static ENGINE: SyncCell = SyncCell(RefCell::new(None));

fn with_engine<R>(f: impl FnOnce(&mut EngineState) -> R) -> R {
    let mut guard = ENGINE.0.borrow_mut();
    let state = guard.get_or_insert_with(EngineState::new);
    f(state)
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_alloc(len: usize) -> *mut u8 {
    if len == 0 {
        return core::ptr::null_mut();
    }
    let Ok(layout) = Layout::from_size_align(len, 8) else {
        return core::ptr::null_mut();
    };
    unsafe { std::alloc::alloc_zeroed(layout) }
}

/// # Safety
/// `ptr` must have been allocated by [`wasm_alloc`] with the same `len` and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasm_dealloc(ptr: *mut u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    if let Ok(layout) = Layout::from_size_align(len, 8) {
        unsafe { std::alloc::dealloc(ptr, layout) };
    }
}

/// # Safety
/// `ptr` must point to `len` initialized bytes readable for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn load_va01(ptr: *const u8, len: usize) -> i32 {
    if ptr.is_null() || len == 0 {
        return -1;
    }
    let raw = unsafe { core::slice::from_raw_parts(ptr, len) }.to_vec();
    let (version, codec_byte, is_rigged, compiled) = if let Ok(ar) = AssetRef::parse(&raw) {
        (ar.version, ar.codec.to_byte(), false, None)
    } else {
        let Ok((c, v, codec)) = CompiledAsset::decode_with_header(&raw) else {
            return -2;
        };
        let rigged = c.is_rigged();
        (v, codec.to_byte(), rigged, Some(c))
    };
    with_engine(|eng| {
        let idx = eng.slots.len() as i32;
        eng.slots.push(Slot {
            raw,
            version,
            codec_byte,
            is_rigged,
            compiled,
            rig_runtime: None,
        });
        idx
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn is_rigged(handle: i32) -> i32 {
    if handle < 0 {
        return 0;
    }
    with_engine(|eng| {
        let Some(slot) = eng.slots.get(handle as usize) else {
            return 0;
        };
        i32::from(slot.is_rigged)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn set_rig_controls(handle: i32, gaze_x: f32, gaze_y: f32, mouth: f32) {
    if handle < 0 {
        return;
    }
    with_engine(|eng| {
        if let Some(slot) = eng.slots.get_mut(handle as usize)
            && let Some((_, rt)) = slot.ensure_rig()
        {
            rt.controllers.set_gaze(gaze_x, gaze_y);
            rt.controllers.set_mouth(mouth);
        }
    });
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn set_rig_state(
    handle: i32,
    gaze_x: f32,
    gaze_y: f32,
    mouth: f32,
    manual_blink: f32,
    auto_blink: u32,
    auto_breath: u32,
    manual_breath: f32,
    physics_enabled: u32,
) {
    if handle < 0 {
        return;
    }
    with_engine(|eng| {
        if let Some(slot) = eng.slots.get_mut(handle as usize)
            && let Some((_, rt)) = slot.ensure_rig()
        {
            rt.controllers.set_gaze(gaze_x, gaze_y);
            rt.controllers.set_mouth(mouth);
            rt.controllers.set_blink(manual_blink);
            rt.controllers.blink.enabled = auto_blink != 0;
            rt.controllers.breath.enabled = auto_breath != 0;
            rt.controllers.manual_breath = if auto_breath == 0 {
                Some(manual_breath)
            } else {
                None
            };
            rt.physics_enabled = physics_enabled != 0;
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn trigger_rig_impulse(handle: i32, ix: f32, iy: f32) {
    if handle < 0 {
        return;
    }
    with_engine(|eng| {
        if let Some(slot) = eng.slots.get_mut(handle as usize)
            && let Some((compiled, rt)) = slot.ensure_rig()
            && let IrPayload::Rigged(ref rig) = compiled.payload
        {
            rt.trigger_impulse(rig, ix, iy);
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn reset_rig(handle: i32) {
    if handle < 0 {
        return;
    }
    with_engine(|eng| {
        if let Some(slot) = eng.slots.get_mut(handle as usize)
            && let Some((compiled, rt)) = slot.ensure_rig()
            && let IrPayload::Rigged(ref rig) = compiled.payload
        {
            rt.reset(rig);
        }
    });
}

/// # Safety
/// `out_ptr` must be valid for writes of `width * height * 4` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn render_rig_rgba(
    handle: i32,
    width: u32,
    height: u32,
    dt_secs: f32,
    r: u8,
    g: u8,
    b: u8,
    use_color: u32,
    out_ptr: *mut u8,
) -> i32 {
    if handle < 0 || out_ptr.is_null() || width == 0 || height == 0 {
        return -1;
    }
    let Some(byte_len) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
    else {
        return -1;
    };
    if byte_len > isize::MAX as usize {
        return -1;
    }
    unsafe {
        out_ptr.write_bytes(0, byte_len);
    }
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, byte_len) };

    with_engine(|eng| {
        let Some(slot) = eng.slots.get_mut(handle as usize) else {
            return -2;
        };
        let Some((compiled, rt)) = slot.ensure_rig() else {
            return -3;
        };
        let IrPayload::Rigged(ref rig) = compiled.payload else {
            return -3;
        };
        if dt_secs <= 0.0 {
            rt.snap_controllers_and_eval(rig, &mut eng.rig_eval);
        } else {
            rt.step_and_eval(rig, dt_secs, &mut eng.rig_eval);
        }
        let Some(mut surface) = Rgba8888Surface::new(width, height, out) else {
            return -4;
        };
        let opts = RigRenderOptions {
            color: if use_color != 0 {
                Some(Rgb::new(r, g, b))
            } else {
                None
            },
            filter: TextureFilter::Bilinear,
        };
        if !render_rig_asset(compiled, &eng.rig_eval, opts, &mut surface, &mut eng.rig_scratch) {
            return -5;
        }
        unpremultiply_rgba_slice(out);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn asset_version(handle: i32) -> i32 {
    if handle < 0 {
        return -1;
    }
    with_engine(|eng| {
        eng.slots
            .get(handle as usize)
            .map_or(-1, |s| i32::from(s.version))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn asset_codec_byte(handle: i32) -> i32 {
    if handle < 0 {
        return -1;
    }
    with_engine(|eng| {
        eng.slots
            .get(handle as usize)
            .map_or(-1, |s| i32::from(s.codec_byte))
    })
}

/// # Safety
/// `out_ptr` must be valid for writes of `width * height * 4` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn render_rgba(
    handle: i32,
    width: u32,
    height: u32,
    time_ms: u32,
    r: u8,
    g: u8,
    b: u8,
    use_color: u32,
    force_stream: u32,
    out_ptr: *mut u8,
) -> i32 {
    if handle < 0 || out_ptr.is_null() || width == 0 || height == 0 {
        return -1;
    }
    let Some(byte_len) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
    else {
        return -1;
    };
    if byte_len > isize::MAX as usize {
        return -1;
    }
    // Zero-initialize raw destination memory before forming `&mut [u8]` to satisfy Rust's
    // slice validity invariant even if an external caller passes uninitialized memory.
    unsafe {
        out_ptr.write_bytes(0, byte_len);
    }
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, byte_len) };

    with_engine(|eng| {
        let Some(slot) = eng.slots.get_mut(handle as usize) else {
            return -2;
        };
        let opts = RenderOptions {
            time_ms: Some(time_ms),
            color: if use_color != 0 {
                Some(Rgb::new(r, g, b))
            } else {
                None
            },
            ..Default::default()
        };
        let Some(mut surface) = Rgba8888Surface::new(width, height, out) else {
            return -3;
        };

        if force_stream != 0 {
            let Ok(asset_ref) = AssetRef::parse(&slot.raw) else {
                return -4;
            };
            if eng.last_stream_handle != handle {
                eng.codec_scratch.invalidate_cache();
                eng.last_stream_handle = handle;
            }
            let res = eng.codec_scratch.with_scratch(|sc| {
                let mut overrides = [NodeOverride::default(); 64];
                render_stream_with_codec(
                    &asset_ref,
                    opts,
                    &mut surface,
                    &mut eng.cells,
                    &mut overrides,
                    None,
                    Some(sc),
                )
            });
            if res.is_err() {
                return -5;
            }
        } else {
            let Some(compiled) = slot.compiled_mut() else {
                return -6;
            };
            if !render_asset_with_scratch(compiled, opts, &mut surface, &mut eng.scratch) {
                return -7;
            }
        }
        unpremultiply_rgba_slice(out);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn emit_svg_frame(
    handle: i32,
    time_ms: u32,
    r: u8,
    g: u8,
    b: u8,
    use_color: u32,
) -> *const u8 {
    with_engine(|eng| {
        let Some(slot) = eng.slots.get_mut(handle as usize) else {
            eng.last_svg.clear();
            return core::ptr::null();
        };
        let Some(compiled) = slot.compiled_mut() else {
            eng.last_svg.clear();
            return core::ptr::null();
        };
        let opts = RenderOptions {
            time_ms: Some(time_ms),
            color: if use_color != 0 {
                Some(Rgb::new(r, g, b))
            } else {
                None
            },
            ..Default::default()
        };
        eng.last_svg = emit_svg(compiled, opts);
        eng.last_svg.as_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn last_svg_len() -> usize {
    with_engine(|eng| eng.last_svg.len())
}
