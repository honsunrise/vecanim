use core::ffi::c_void;

use vecanim::{AssetFlags, IrError, RenderOptions, Rgb};

pub const VA_ABI_VERSION: u32 = 1;

pub const VA_FLAG_SUPPORTS_COLOR: u16 = AssetFlags::SUPPORTS_COLOR;
pub const VA_FLAG_PURE_CURRENT_COLOR: u16 = AssetFlags::PURE_CURRENT_COLOR;
pub const VA_FLAG_WHITE_ONLY: u16 = AssetFlags::WHITE_ONLY;
pub const VA_FLAG_NEEDS_RASTER: u16 = AssetFlags::NEEDS_RASTER;
pub const VA_FLAG_ANIMATED: u16 = AssetFlags::ANIMATED;
pub const VA_FLAG_LOOPS: u16 = AssetFlags::LOOPS;
pub const VA_FLAG_NO_DERIVATIVES: u16 = AssetFlags::NO_DERIVATIVES;
pub const VA_FLAG_HAS_STROKE_WIDTH: u16 = AssetFlags::HAS_STROKE_WIDTH;
pub const VA_FLAG_MIXED_CURRENT_COLOR: u16 = AssetFlags::MIXED_CURRENT_COLOR;
pub const VA_FLAG_BAKED_COLOR_SLOTS: u16 = AssetFlags::BAKED_COLOR_SLOTS;
pub const VA_FLAG_RIGGED: u16 = AssetFlags::RIGGED;

/// Fixed-width 32-bit signed status code across the C ABI boundary (immune to `-fshort-enums`
/// and immune to Rust enum-discriminant UB when C callers pass arbitrary `int32_t` values).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaStatus(pub i32);

#[allow(non_upper_case_globals)]
impl VaStatus {
    pub const Ok: Self = Self(0);
    pub const ErrNullPtr: Self = Self(-1);
    pub const ErrInvalidArg: Self = Self(-2);
    pub const ErrCorruptAsset: Self = Self(-3);
    pub const ErrUnsupportedVersion: Self = Self(-4);
    pub const ErrUnsupportedPayload: Self = Self(-5);
    pub const ErrBufferTooSmall: Self = Self(-6);
    pub const ErrNotRigged: Self = Self(-7);
    pub const ErrFeatureDisabled: Self = Self(-8);

    #[inline]
    pub const fn from_ir_error(err: IrError) -> Self {
        match err {
            IrError::UnsupportedVersion(_) => Self::ErrUnsupportedVersion,
            IrError::UnsupportedPayload => Self::ErrUnsupportedPayload,
            IrError::CodecRequiresScratch | IrError::ScratchTooSmall => Self::ErrBufferTooSmall,
            IrError::InvalidMagic
            | IrError::UnexpectedEof
            | IrError::InvalidTag(_, _)
            | IrError::InvalidUtf8
            | IrError::LimitExceeded(_)
            | IrError::InvalidRange
            | IrError::InvalidCompressedBlock => Self::ErrCorruptAsset,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PixelFormat {
    Rgb565Le,
    Rgb565Be,
    Rgba8888Premul,
    Rgba8888Straight,
    Alpha8,
}

impl PixelFormat {
    #[inline]
    pub(crate) const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb565Le | Self::Rgb565Be => 2,
            Self::Rgba8888Premul | Self::Rgba8888Straight => 4,
            Self::Alpha8 => 1,
        }
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaPixelFormat(pub u32);

#[allow(non_upper_case_globals)]
impl VaPixelFormat {
    pub const Rgb565Le: Self = Self(0);
    pub const Rgb565Be: Self = Self(1);
    pub const Rgba8888Premul: Self = Self(2);
    pub const Rgba8888Straight: Self = Self(3);
    pub const Alpha8: Self = Self(4);

    #[inline]
    pub(crate) const fn decode(self) -> Result<PixelFormat, VaStatus> {
        match self.0 {
            0 => Ok(PixelFormat::Rgb565Le),
            1 => Ok(PixelFormat::Rgb565Be),
            2 => Ok(PixelFormat::Rgba8888Premul),
            3 => Ok(PixelFormat::Rgba8888Straight),
            4 => Ok(PixelFormat::Alpha8),
            _ => Err(VaStatus::ErrInvalidArg),
        }
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaPayloadKind(pub u32);

#[allow(non_upper_case_globals)]
impl VaPayloadKind {
    pub const Vector: Self = Self(0);
    pub const BakedFrames: Self = Self(1);
    pub const Rigged: Self = Self(2);
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaTextureFilter(pub u32);

#[allow(non_upper_case_globals)]
impl VaTextureFilter {
    pub const Nearest: Self = Self(0);
    pub const Bilinear: Self = Self(1);
    pub const BilinearFast: Self = Self(2);
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VaAssetInfo {
    pub schema_version: u8,
    pub codec_byte: u8,
    pub flags: u16,
    pub payload_kind: VaPayloadKind,
    pub view_box: [f32; 4],
    pub width: f32,
    pub height: f32,
    pub duration_ms: f32,
    pub frame_count: u32,
    pub node_count: u32,
    pub track_count: u32,
    pub loops: u8,
    pub is_streamable: u8,
    pub requires_codec_scratch: u8,
    pub reserved: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VaSurface {
    pub format: VaPixelFormat,
    pub width: u32,
    pub height: u32,
    pub stride_bytes: u32,
    pub pixels: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VaRenderOpts {
    pub time_ms: u32,
    pub use_time_ms: u8,
    pub has_color: u8,
    pub color_r: u8,
    pub color_g: u8,
    pub color_b: u8,
    pub apply_bleed: u8,
    pub reserved: [u8; 2],
    pub stroke_width: f32,
}

impl Default for VaRenderOpts {
    fn default() -> Self {
        Self {
            time_ms: 0,
            use_time_ms: 0,
            has_color: 0,
            color_r: 0,
            color_g: 0,
            color_b: 0,
            apply_bleed: 0,
            reserved: [0; 2],
            stroke_width: 0.0,
        }
    }
}

impl VaRenderOpts {
    #[inline]
    pub fn to_engine(self) -> RenderOptions {
        RenderOptions {
            time_ms: (self.use_time_ms != 0).then_some(self.time_ms),
            time_secs: None,
            color: (self.has_color != 0).then_some(Rgb::new(self.color_r, self.color_g, self.color_b)),
            apply_bleed: self.apply_bleed != 0,
            stroke_width: (self.stroke_width.is_finite() && self.stroke_width > 0.0)
                .then_some(self.stroke_width),
            white_tint_mask: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VaRigRenderOpts {
    pub filter: VaTextureFilter,
    pub has_color: u8,
    pub color_r: u8,
    pub color_g: u8,
    pub color_b: u8,
}

impl Default for VaRigRenderOpts {
    fn default() -> Self {
        Self {
            filter: VaTextureFilter::Bilinear,
            has_color: 0,
            color_r: 0,
            color_g: 0,
            color_b: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VaRigParamInfo {
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub min: [f32; 2],
    pub max: [f32; 2],
    pub default_val: [f32; 2],
    pub is_2d: u8,
    pub reserved: [u8; 3],
}

pub type VaSpanFn = Option<
    unsafe extern "C" fn(
        y: u32,
        x: u32,
        len: u32,
        r: u8,
        g: u8,
        b: u8,
        a: u8,
        coverage: u8,
        user_data: *mut c_void,
    ),
>;

#[cfg(feature = "alloc")]
#[inline]
pub(crate) unsafe fn write_status(out_status: *mut VaStatus, status: VaStatus) {
    if !out_status.is_null() {
        unsafe {
            *out_status = status;
        }
    }
}
