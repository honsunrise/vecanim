#![no_std]

#[cfg(feature = "alloc")]
extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

use core::ffi::c_char;
use core::slice;

use vecanim::{AssetFlags, AssetRef};
#[cfg(feature = "alloc")]
use vecanim::{CodecConfig, CompiledAsset, IrPayload};

#[cfg(feature = "alloc")]
pub mod compositor;
#[cfg(feature = "rig")]
pub mod rig;
mod runtime;
pub mod stream;
pub mod surface;
pub mod types;

#[cfg(feature = "alloc")]
pub use compositor::*;
#[cfg(feature = "rig")]
pub use rig::*;
pub use stream::*;
pub use surface::{va_rgb565_to_rgb888, va_rgb888_to_rgb565, va_surface_clear};
pub use types::*;

#[unsafe(no_mangle)]
pub extern "C" fn va_abi_version() -> u32 {
    VA_ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn va_status_str(status: VaStatus) -> *const c_char {
    let bytes: &'static [u8] = match status {
        VaStatus::Ok => b"ok\0",
        VaStatus::ErrNullPtr => b"null pointer\0",
        VaStatus::ErrInvalidArg => b"invalid argument\0",
        VaStatus::ErrCorruptAsset => b"corrupt VA01 asset\0",
        VaStatus::ErrUnsupportedVersion => b"unsupported VA01 schema version\0",
        VaStatus::ErrUnsupportedPayload => b"unsupported VA01 payload for this render path\0",
        VaStatus::ErrBufferTooSmall => b"scratch buffer too small\0",
        VaStatus::ErrNotRigged => b"asset does not contain a rigged character\0",
        VaStatus::ErrFeatureDisabled => b"feature not enabled in this vecanim_c build\0",
        _ => b"unknown status\0",
    };
    bytes.as_ptr().cast::<c_char>()
}

#[unsafe(no_mangle)]
pub extern "C" fn va_render_opts_default() -> VaRenderOpts {
    VaRenderOpts::default()
}

#[unsafe(no_mangle)]
pub extern "C" fn va_rig_render_opts_default() -> VaRigRenderOpts {
    VaRigRenderOpts::default()
}

/// Inspects any `VA01` binary asset in-place with zero heap allocations.
///
/// # Safety
/// `va_bytes` must be readable for `va_len` bytes and `out_info` must be valid for writes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn va_inspect_asset(
    va_bytes: *const u8,
    va_len: usize,
    out_info: *mut VaAssetInfo,
) -> VaStatus {
    if va_bytes.is_null() || out_info.is_null() {
        return VaStatus::ErrNullPtr;
    }
    if va_len == 0 {
        return VaStatus::ErrInvalidArg;
    }
    let bytes = unsafe { slice::from_raw_parts(va_bytes, va_len) };
    let hdr = match AssetRef::parse_header(bytes) {
        Ok(h) => h,
        Err(e) => return VaStatus::from_ir_error(e),
    };
    let payload_kind = match hdr.payload_tag {
        0 => VaPayloadKind::Vector,
        1 => VaPayloadKind::BakedFrames,
        _ => VaPayloadKind::Rigged,
    };
    let (node_count, track_count, is_streamable) = if hdr.payload_tag == 0
        && let Ok(aref) = AssetRef::parse(bytes)
    {
        let zero_fb_streamable = !hdr.flags.contains(AssetFlags::NEEDS_RASTER)
            && aref.scene.clip_path_count() == 0
            && aref.scene.mask_count() == 0
            && aref
                .scene
                .stream_caps()
                .is_ok_and(|c| !c.has_nested_clips && !c.has_isolated_group_opacity);
        (
            aref.scene.node_count() as u32,
            aref.scene.track_count() as u32,
            u8::from(zero_fb_streamable),
        )
    } else {
        (0, 0, 0)
    };
    let (duration_ms, frame_count, loops) = match hdr.anim {
        Some(a) => (a.spec.duration_ms(), a.spec.frame_count as u32, u8::from(a.spec.loops())),
        None => (0.0, 0, 0),
    };
    unsafe {
        *out_info = VaAssetInfo {
            schema_version: hdr.version,
            codec_byte: hdr.codec.to_byte(),
            flags: hdr.flags.0,
            payload_kind,
            view_box: hdr.view_box,
            width: hdr.width.unwrap_or(hdr.view_box[2]),
            height: hdr.height.unwrap_or(hdr.view_box[3]),
            duration_ms,
            frame_count,
            node_count,
            track_count,
            loops,
            is_streamable,
            requires_codec_scratch: u8::from(hdr.codec.requires_stream_scratch()),
            reserved: 0,
        };
    }
    VaStatus::Ok
}

#[cfg(feature = "alloc")]
pub(crate) fn fill_asset_info_from_compiled(
    asset: &CompiledAsset,
    version: u8,
    codec: CodecConfig,
) -> VaAssetInfo {
    let (payload_kind, node_count, track_count, is_streamable) = match &asset.payload {
        IrPayload::Vector(scene) => {
            let caps = scene.stream_caps();
            let zero_fb_streamable = !asset.flags.contains(AssetFlags::NEEDS_RASTER)
                && scene.clip_paths.is_empty()
                && scene.masks.is_empty()
                && !caps.has_nested_clips
                && !caps.has_isolated_group_opacity;
            (
                VaPayloadKind::Vector,
                scene.nodes.len() as u32,
                scene.tracks.len() as u32,
                u8::from(zero_fb_streamable),
            )
        },
        IrPayload::BakedFrames { anim_frames, .. } => {
            (VaPayloadKind::BakedFrames, 0, anim_frames.len() as u32, 0u8)
        },
        IrPayload::Rigged(rig) => {
            (VaPayloadKind::Rigged, rig.nodes.len() as u32, rig.params.len() as u32, 0u8)
        },
    };
    let (duration_ms, frame_count, loops) = match asset.anim {
        Some(a) => (a.spec.duration_ms(), a.spec.frame_count as u32, u8::from(a.spec.loops())),
        None => (0.0, 0, 0),
    };
    VaAssetInfo {
        schema_version: version,
        codec_byte: codec.to_byte(),
        flags: asset.flags.0,
        payload_kind,
        view_box: asset.view_box,
        width: asset.width.unwrap_or(asset.view_box[2]),
        height: asset.height.unwrap_or(asset.view_box[3]),
        duration_ms,
        frame_count,
        node_count,
        track_count,
        loops,
        is_streamable,
        requires_codec_scratch: u8::from(codec.requires_stream_scratch()),
        reserved: 0,
    }
}
