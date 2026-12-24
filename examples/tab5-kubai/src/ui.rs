//! M5Stack Tab5 1280x720 landscape Motion Studio UI rendered with pure-Rust vecanim.
//!
//! Top-level modes:
//! 1. `KUBAI`     — Kubai Icon Studio (sub-filters + Auto Tour + 3x2 gallery + live inspector)
//! 2. `BAD APPLE` — Dedicated 4:3 vector cinema (640x480 stage, 320x240 2x integer blit)
//! 3. `LIVE2D`    — Dedicated 2D Character Studio (480x480 interactive stage + controls)

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use vecanim::ir::IrNode;
use vecanim::{
    AssetRef, CellNode, CompiledAsset, IrPayload, NodeOverride, PreparedVectorStrips,
    RenderOptions, RenderScratch, Rgb, Rgb565Surface, eval_asset_into, render_asset_with_scratch,
    render_evaluated_tile_with_scratch, render_stream, render_stream_tile,
};
use vecanim_mesh::{PreparedRigFrame, RigRenderOptions, RigRenderScratch, TextureFilter};
use vecanim_rig::{EvaluatedRig, RigRuntime, VectorSceneScratch, eval_vector_scene_with_bounds};

use crate::canvas::{LOG_H, LOG_W, LandscapeCanvas, rgb565};
use crate::kubai_assets::{IconStyleKind, KUBAI_ASSETS, KubaiAsset};
use crate::worker;

// Braun / Rim dark anodized instrument palette
const COL_PAPER: u16 = rgb565(0x11, 0x12, 0x14);
const COL_PAPER_2: u16 = rgb565(0x18, 0x1A, 0x1E);
const COL_PAPER_3: u16 = rgb565(0x0B, 0x0C, 0x0E);
const COL_SELECTED: u16 = rgb565(0x21, 0x1A, 0x16);
const COL_RULE: u16 = rgb565(0x2C, 0x2F, 0x36);
const COL_RULE_2: u16 = rgb565(0x1F, 0x22, 0x28);
const COL_INK: u16 = rgb565(0xF2, 0xF1, 0xEC);
const COL_INK_2: u16 = rgb565(0xC8, 0xC9, 0xCE);
const COL_MUTED: u16 = rgb565(0x7E, 0x82, 0x8C);
const COL_ACCENT: u16 = rgb565(0xFF, 0x5A, 0x1F);
const COL_SKY: u16 = rgb565(0x38, 0xBD, 0xF8);
const COL_EMERALD: u16 = rgb565(0x34, 0xD3, 0x99);
const COL_AMBER: u16 = rgb565(0xFB, 0xBF, 0x24);

/// Custom tint colors shown to the right of the vertical divider after the Default swatch (`tint_idx = 0`).
const CUSTOM_TINTS: [[u8; 3]; 5] = [
    [0xFF, 0x5A, 0x1F], // Signal vermilion
    [0x38, 0xBD, 0xF8], // Instrument sky
    [0x34, 0xD3, 0x99], // Emerald
    [0xFB, 0xBF, 0x24], // Amber
    [0xF2, 0xF1, 0xEC], // Warm ivory
];

/// Number of PSRAM framebuffers used by Tab5 DPI triple-buffering.
const NUM_FBS: u8 = 3;
/// Number of completed animation cycles before Auto Tour advances to the next icon.
const AUTO_TOUR_LOOPS: u8 = 3;

// --- Top Bar (1280 x 64) ---
const TOP_H: i32 = 64;
const MODE_TAB_X0: i32 = 310;
const MODE_TAB_Y: i32 = 12;
const MODE_TAB_W: i32 = 192;
const MODE_TAB_H: i32 = 40;
const MODE_TAB_GAP: i32 = 14;

const TOP_BAR_DIRTY_RECT: LogicalRect = LogicalRect {
    x: 0,
    y: 0,
    w: LOG_W as usize,
    h: (TOP_H + 1) as usize,
};

const TOP_FPS_DIRTY_RECT: LogicalRect = LogicalRect {
    x: 1000,
    y: 32,
    w: 260,
    h: 22,
};

// --- Mode 1: KUBAI Icon Studio ---
const SUB_FILTER_X0: i32 = 24;
const SUB_FILTER_Y: i32 = 78;
const SUB_FILTER_W: i32 = 136;
const SUB_FILTER_H: i32 = 38;
const SUB_FILTER_GAP: i32 = 10;
const AUTO_BTN_X: i32 = 616;
const AUTO_BTN_W: i32 = 152;

const GRID_X: i32 = 24;
const GRID_Y: i32 = 128;
const CARD_W: i32 = 236;
const CARD_H: i32 = 176;
const CARD_GAP_X: i32 = 18;
const CARD_GAP_Y: i32 = 16;
const GRID_COLS: i32 = 3;
const CARDS_PER_PAGE: usize = 6;
const PAGER_Y: i32 = 510;
const FOOTER_Y: i32 = 568;

const KUBAI_STAGE_X: i32 = 796;
const KUBAI_STAGE_Y: i32 = 78;
const KUBAI_STAGE_W: i32 = 460;
const KUBAI_STAGE_H: i32 = 620;
const KUBAI_HERO_SIZE: usize = 128;
const KUBAI_HERO_X: i32 = KUBAI_STAGE_X + (KUBAI_STAGE_W - KUBAI_HERO_SIZE as i32) / 2;
const KUBAI_HERO_Y: i32 = KUBAI_STAGE_Y + 46 + (236 - KUBAI_HERO_SIZE as i32) / 2;

const KUBAI_BAR_X: i32 = KUBAI_STAGE_X + 20;
const KUBAI_BAR_Y: i32 = KUBAI_STAGE_Y + 296;
const KUBAI_BAR_W: i32 = KUBAI_STAGE_W - 148;

const SWATCH_Y: i32 = KUBAI_STAGE_Y + 396;
const SWATCH_H: i32 = 42;
const DEFAULT_SWATCH_X: i32 = KUBAI_STAGE_X + 20;
const DEFAULT_SWATCH_W: i32 = 64;
const SWATCH_DIV_X: i32 = KUBAI_STAGE_X + 94;
const CUSTOM_SWATCH_X0: i32 = KUBAI_STAGE_X + 106;
const CUSTOM_SWATCH_STEP: i32 = 50;
const CUSTOM_SWATCH_W: i32 = 42;

const CARD_TILE_SIZE: usize = 84;
const CARD_TILE_PIXELS: usize = CARD_TILE_SIZE * CARD_TILE_SIZE;

const KUBAI_SUBBAR_DIRTY_RECT: LogicalRect = LogicalRect {
    x: 20,
    y: 74,
    w: 752,
    h: 46,
};

const KUBAI_GALLERY_DIRTY_RECT: LogicalRect = LogicalRect {
    x: (GRID_X - 4) as usize,
    y: (GRID_Y - 4) as usize,
    w: 752,
    h: 436,
};

const KUBAI_STAGE_DIRTY_RECT: LogicalRect = LogicalRect {
    x: (KUBAI_STAGE_X - 4) as usize,
    y: (KUBAI_STAGE_Y - 4) as usize,
    w: (KUBAI_STAGE_W + 8) as usize,
    h: (KUBAI_STAGE_H + 8) as usize,
};

const KUBAI_HERO_DIRTY_RECT: LogicalRect = LogicalRect {
    x: KUBAI_HERO_X as usize,
    y: KUBAI_HERO_Y as usize,
    w: KUBAI_HERO_SIZE,
    h: KUBAI_HERO_SIZE,
};

const KUBAI_TIME_TEXT_RECT: LogicalRect = LogicalRect {
    x: (KUBAI_STAGE_X + KUBAI_STAGE_W - 124) as usize,
    y: (KUBAI_BAR_Y - 2) as usize,
    w: 106,
    h: 18,
};

const KUBAI_RASTER_CELL_RECT: LogicalRect = LogicalRect {
    x: (KUBAI_STAGE_X + KUBAI_STAGE_W / 2 + 14) as usize,
    y: (KUBAI_STAGE_Y + 456 + 30) as usize,
    w: 196,
    h: 24,
};

// --- Mode 2: BAD APPLE Dedicated Vector Cinema ---
const BA_SRC_W: usize = 240;
const BA_SRC_H: usize = 180;
const BA_SCALE: usize = 3;
const BA_DST_W: usize = BA_SRC_W * BA_SCALE; // 720
const BA_DST_H: usize = BA_SRC_H * BA_SCALE; // 540
const BA_FRAME_X: i32 = (LOG_W - (BA_DST_W as i32 + 16)) / 2;
const BA_FRAME_Y: i32 = 70;
const BA_FRAME_W: i32 = BA_DST_W as i32 + 16;
const BA_FRAME_H: i32 = BA_DST_H as i32 + 16;
const BA_STAGE_X: i32 = BA_FRAME_X + 8;
const BA_STAGE_Y: i32 = BA_FRAME_Y + 8;

const BA_CTRL_X: i32 = 120;
const BA_CTRL_Y: i32 = 634;
const BA_CTRL_W: i32 = 1040;
const BA_CTRL_H: i32 = 78;
const BA_BAR_X: i32 = BA_CTRL_X + 24;
const BA_BAR_Y: i32 = BA_CTRL_Y + 10;
const BA_BAR_W: i32 = 856;

const BA_STAGE_DIRTY_RECT: LogicalRect = LogicalRect {
    x: BA_STAGE_X as usize,
    y: BA_STAGE_Y as usize,
    w: BA_DST_W,
    h: BA_DST_H,
};

const BA_CTRL_DIRTY_RECT: LogicalRect = LogicalRect {
    x: BA_CTRL_X as usize,
    y: BA_CTRL_Y as usize,
    w: BA_CTRL_W as usize,
    h: BA_CTRL_H as usize,
};

const BA_TIME_TEXT_RECT: LogicalRect = LogicalRect {
    x: (BA_CTRL_X + BA_CTRL_W - 148) as usize,
    y: (BA_BAR_Y - 2) as usize,
    w: 128,
    h: 18,
};

const BA_RASTER_TEXT_RECT: LogicalRect = LogicalRect {
    x: (BA_CTRL_X + BA_CTRL_W - 220) as usize,
    y: (BA_CTRL_Y + 38) as usize,
    w: 200,
    h: 24,
};

// --- Mode 3: LIVE2D Dedicated Character Studio (True 1:1 Native Pixels, Zero Upscaling) ---
const LIVE2D_DST_SIZE: usize = 384;
/// 384x32 full-width horizontal strips (1x12 = 12 strips, cols = 1):
/// - Zero horizontal tile splitting (`width = 384 <= MAX_DENSE_WIDTH = 512`)
/// - 1 single dense pass per strip (`397 * 32 = 12_704 i32s <= 3200 CellNodes = 12_800 i32s`)
/// - Height = 32 px (64 bytes = 1 exact L2 cache line in rotated PSRAM FB) for zero false sharing.
const L2D_TILE_W: usize = 384;
const L2D_TILE_H: usize = 32;

const L2D_PANEL_X: i32 = 28;
const L2D_PANEL_Y: i32 = 78;
const L2D_PANEL_W: i32 = 656;
const L2D_PANEL_H: i32 = 620;
const L2D_STAGE_X: i32 = L2D_PANEL_X + (L2D_PANEL_W - LIVE2D_DST_SIZE as i32) / 2;
/// Exact multiple of 32 (320 bytes = 5x L2 cache lines) so every 96-px tile is 64-byte aligned.
const L2D_STAGE_Y: i32 = 160;

const L2D_CTRL_X: i32 = 708;
const L2D_CTRL_Y: i32 = 78;
const L2D_CTRL_W: i32 = 544;
const L2D_CTRL_H: i32 = 620;

const L2D_BTN_X0: i32 = L2D_CTRL_X + 20;
const L2D_BTN_X1: i32 = L2D_CTRL_X + 280;
const L2D_BTN_W: i32 = 244;
const L2D_BTN_H: i32 = 52;

const L2D_MODEL_Y: i32 = L2D_CTRL_Y + 36;
const L2D_ACT_ROW0_Y: i32 = L2D_CTRL_Y + 126;
const L2D_ACT_ROW1_Y: i32 = L2D_CTRL_Y + 192;
const L2D_BAR_X: i32 = L2D_CTRL_X + 20;
const L2D_BAR_Y: i32 = L2D_CTRL_Y + 290;
const L2D_BAR_W: i32 = 396;
const L2D_PLAY_Y: i32 = L2D_CTRL_Y + 326;
const L2D_TELEM_Y: i32 = L2D_CTRL_Y + 420;

const L2D_STAGE_DIRTY_RECT: LogicalRect = LogicalRect {
    x: L2D_STAGE_X as usize,
    y: L2D_STAGE_Y as usize,
    w: LIVE2D_DST_SIZE,
    h: LIVE2D_DST_SIZE,
};

const L2D_PANEL_DIRTY_RECT: LogicalRect = LogicalRect {
    x: (L2D_PANEL_X - 4) as usize,
    y: (L2D_PANEL_Y - 4) as usize,
    w: (L2D_PANEL_W + 8) as usize,
    h: (L2D_PANEL_H + 8) as usize,
};

const L2D_CTRL_DIRTY_RECT: LogicalRect = LogicalRect {
    x: (L2D_CTRL_X - 4) as usize,
    y: (L2D_CTRL_Y - 4) as usize,
    w: (L2D_CTRL_W + 8) as usize,
    h: (L2D_CTRL_H + 8) as usize,
};

const L2D_MOUTH_TEXT_RECT: LogicalRect = LogicalRect {
    x: (L2D_CTRL_X + L2D_CTRL_W - 122) as usize,
    y: (L2D_BAR_Y - 2) as usize,
    w: 104,
    h: 18,
};

const L2D_RASTER_CELL_RECT: LogicalRect = LogicalRect {
    x: (L2D_CTRL_X + L2D_CTRL_W / 2 + 14) as usize,
    y: (L2D_TELEM_Y + 30) as usize,
    w: 224,
    h: 24,
};

/// 30-second Bad Apple!! highlight (0:44..1:14 @ 15 FPS, 450 keyframes) streamed zero-alloc from Flash.
const BAD_APPLE_ASSET: KubaiAsset = KubaiAsset {
    id: "bad_apple_30s",
    label: "Bad Apple!! 30s",
    category: "Stream",
    style: IconStyleKind::Line,
    accent: [0xF4, 0xF3, 0xEE],
    recolorable: true,
    cycle_ms: 30_000,
    source_bytes: 9_820_855,
    zero_alloc: true,
    va01: include_bytes!("../../assets/va/bad_apple_30s.va"),
};

/// Route A original 17-layer cel-vector anime puppet ("Sora": gaze + blink + breath + WarpGrid physics).
const PUPPET_VECTOR_ASSET: KubaiAsset = KubaiAsset {
    id: "puppet_vector",
    label: "Sora (Route A Vec)",
    category: "Live2D",
    style: IconStyleKind::Layered,
    accent: [0x38, 0xBD, 0xF8],
    recolorable: false,
    cycle_ms: 4_000,
    source_bytes: 6_291_456,
    zero_alloc: false,
    va01: include_bytes!("../../assets/va/puppet_vector.va"),
};

/// Route B real Inochi2D model ("Aka" by seagetch, CC-BY 4.0: 76 ArtMeshes + 19 physics chains).
const PUPPET_MESH_ASSET: KubaiAsset = KubaiAsset {
    id: "puppet_mesh",
    label: "Aka (Route B Mesh)",
    category: "Live2D",
    style: IconStyleKind::Duotone,
    accent: [0xFF, 0x6B, 0x2B],
    recolorable: false,
    cycle_ms: 4_000,
    source_bytes: 17_731_911,
    zero_alloc: false,
    va01: include_bytes!("../../assets/va/puppet_mesh.va"),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StudioTab {
    Kubai,
    BadApple,
    Live2d,
}

impl StudioTab {
    const ALL: [Self; 3] = [Self::Kubai, Self::BadApple, Self::Live2d];

    const fn label(self) -> &'static str {
        match self {
            Self::Kubai => "KUBAI",
            Self::BadApple => "BAD APPLE",
            Self::Live2d => "LIVE2D",
        }
    }

    const fn accent(self) -> u16 {
        match self {
            Self::Kubai => COL_ACCENT,
            Self::BadApple => COL_AMBER,
            Self::Live2d => COL_EMERALD,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RigModel {
    SoraVector,
    AkaMesh,
}

impl RigModel {
    const fn asset(self) -> &'static KubaiAsset {
        match self {
            Self::SoraVector => &PUPPET_VECTOR_ASSET,
            Self::AkaMesh => &PUPPET_MESH_ASSET,
        }
    }
}

/// Logical dirty rectangle `(lx, ly, w, h)` to flush to PSRAM via `flush_back_rect`.
#[derive(Clone, Copy)]
pub struct LogicalRect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl LogicalRect {
    pub const ZERO: Self = Self { x: 0, y: 0, w: 0, h: 0 };

    /// Converts logical landscape `(x, y, w, h)` into physical `(row_start, row_end, x_byte_start, x_byte_len)`.
    #[inline]
    pub const fn to_phys_flush(self) -> (usize, usize, usize, usize) {
        let row_start = crate::canvas::PHYS_H.saturating_sub(self.x + self.w);
        let row_end = crate::canvas::PHYS_H.saturating_sub(self.x);
        (row_start, row_end, self.y * 2, self.h * 2)
    }
}

/// Compact list of dirty rectangles produced by a single frame.
pub struct FrameFlush {
    pub full_commit: bool,
    pub rects: [LogicalRect; 12],
    pub count: usize,
}

impl FrameFlush {
    fn new(full_commit: bool) -> Self {
        Self {
            full_commit,
            rects: [LogicalRect::ZERO; 12],
            count: 0,
        }
    }

    #[inline]
    fn push(&mut self, rect: LogicalRect) {
        if self.count < self.rects.len() && rect.w > 0 && rect.h > 0 {
            self.rects[self.count] = rect;
            self.count += 1;
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[LogicalRect] {
        &self.rects[..self.count]
    }
}

const SPEED_STEPS: [(u32, &str); 3] = [(5, "SPEED: 0.5X"), (10, "SPEED: 1.0X"), (20, "SPEED: 2.0X")];

#[inline]
fn resolve_asset_tint_rgb(asset: &KubaiAsset, tint_idx: usize) -> Option<[u8; 3]> {
    if !asset.recolorable {
        return None;
    }
    Some(if tint_idx == 0 {
        asset.accent
    } else {
        CUSTOM_TINTS[(tint_idx - 1).min(CUSTOM_TINTS.len() - 1)]
    })
}

#[inline]
fn resolve_asset_tint(asset: &KubaiAsset, tint_idx: usize) -> Option<Rgb> {
    resolve_asset_tint_rgb(asset, tint_idx).map(|c| Rgb::new(c[0], c[1], c[2]))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FilterKind {
    All,
    Layered,
    Duotone,
    Line,
}

impl FilterKind {
    const ALL: [Self; 4] = [Self::All, Self::Layered, Self::Duotone, Self::Line];

    const fn label(self) -> &'static str {
        match self {
            Self::All => "ALL 18",
            Self::Layered => "LAYERED 6",
            Self::Duotone => "DUOTONE 6",
            Self::Line => "LINE 6",
        }
    }

    fn matches(self, asset: &KubaiAsset) -> bool {
        match self {
            Self::All => true,
            Self::Layered => asset.style == IconStyleKind::Layered,
            Self::Duotone => asset.style == IconStyleKind::Duotone,
            Self::Line => asset.style == IconStyleKind::Line,
        }
    }
}

pub struct StudioState {
    pub tab: StudioTab,
    pub filter: FilterKind,
    pub page: usize,
    pub selected_idx: usize,
    /// `0` = Default color, `1..=5` = Custom tint swatches.
    pub tint_idx: usize,
    pub speed_idx: usize,
    pub playing: bool,
    pub auto_tour: bool,
    pub rig_model: RigModel,
    pub anim_time_ms: u32,
    pub anim_loops: u8,
    pub last_raster_us: u32,
    pub fps_x10: u32,
    pub board_name: &'static str,
    // Manual blink pulse timer in ms (for Live2D BLINK button).
    blink_pulse_ms: u32,
    // Granular triple-buffered dirty counters (avoid 1.84 MB full-screen PSRAM writeback storms).
    boot_full_frames: u8,
    dirty_top_frames: u8,
    dirty_subbar_frames: u8,
    dirty_gallery_frames: u8,
    dirty_card_slots: [u8; CARDS_PER_PAGE],
    dirty_stage_frames: u8,
    dirty_ctrl_frames: u8,
    // Snapshotted telemetry values so all triple-buffer slots render identical digits.
    shown_time_ms: u32,
    shown_fps_x10: u32,
    shown_raster_us: u32,
    telemetry_slot: u8,
    telemetry_slot_frames: u8,
    telemetry_elapsed_ms: u32,
    /// Previously drawn progress bar fill width per framebuffer slot (for O(delta) redraw/flush).
    prev_bar_fill: [i32; 3],
    fb_toggle: usize,
    /// Lazily decoded active Kubai asset.
    decoded_idx: Option<usize>,
    decoded_asset: Option<CompiledAsset>,
    rig_loaded_model: Option<RigModel>,
    rig_asset: Option<CompiledAsset>,
    rig_runtime: Option<RigRuntime>,
    rig_eval: EvaluatedRig,
    stage_drag_active: bool,
    eval_nodes: Vec<IrNode>,
    /// Single unified HP-SRAM-pinned scratch shared by Kubai, Bad Apple, and Live2D (Core 0).
    rig_scratch: RigRenderScratch,
    /// Reusable Route A deformed vector scene buffer shared read-only with Core 1 during rendering.
    vector_scene_scratch: VectorSceneScratch,
    /// Reusable Route A pre-flattened horizontal strip edge table shared read-only across Core 0 + Core 1.
    prepared_vector_strips: PreparedVectorStrips,
    /// Reusable Route B pre-projected mesh & Composite table shared read-only across Core 0 + Core 1.
    prepared_rig_frame: PreparedRigFrame,
    overrides: Vec<NodeOverride<'static>>,
    /// HP-SRAM-pinned RGB565 buffer sized for two 384x32 Live2D 1:1 strips (48 KB, also covers 128x128 Kubai).
    tile_buf: Vec<u16>,
    /// PSRAM RGB565 buffer for 240x180 Bad Apple stage (84.4 KB, already >130 FPS ceiling).
    ba_tile_buf: Vec<u16>,
    /// Contiguous PSRAM cache for static 84x84 card thumbnails (unselected + selected per asset).
    card_thumbs: Vec<u16>,
    card_thumb_keys: Vec<u32>,
}

impl StudioState {
    /// Initializes studio state and returns `(StudioState, core1_rig_scratch)` with both cores'
    /// hot cell buffers and `tile_buf` pinned in 360 MHz internal HP SRAM.
    pub fn new(board_name: &'static str) -> (Self, RigRenderScratch) {
        // Pin hot buffers in fast 360 MHz internal HP SRAM (220 KB heap):
        //   tile_buf:          2*384*32*2 = 48.0 KB (two 384x32 1:1 Live2D strips; also >= 128x128=32 KB Kubai)
        //   Core 0 scratch:    3200 cells (51.2 KB) + 2x4 KB masks (8 KB) + 12 KB pixmap = 71.2 KB
        //   Core 1 scratch:    3200 cells (51.2 KB) -> fits full 384x32 strip in 1 single dense pass!
        //   Remaining ~50 KB HP SRAM holds Sora's hot decoded vector paths!
        let tile_buf = vec![0u16; L2D_TILE_W * L2D_TILE_H * 2];
        let mut core0_vec = RenderScratch::with_capacity(3200, 2, 4 * 1024);
        core0_vec.reserve_pixmap(12 * 1024);
        let rig_scratch = RigRenderScratch::with_vector_scratch(core0_vec);
        let core1_vec = RenderScratch::with_capacity(3200, 0, 0);
        let core1_scratch = RigRenderScratch::with_vector_scratch(core1_vec);
        let overrides = vec![NodeOverride::default(); 32];
        let eval_nodes = Vec::with_capacity(32);

        // Decode Sora upfront while HP SRAM still has ~50 KB free before PSRAM caches!
        let initial_sora = CompiledAsset::decode(PUPPET_VECTOR_ASSET.va01).ok();

        // 36 * 84 * 84 * 2 = 508 KB + 84.4 KB Bad Apple buffer -> routed straight to 32 MB PSRAM.
        let thumb_slots = KUBAI_ASSETS.len() * 2;
        let card_thumbs = vec![0u16; thumb_slots * CARD_TILE_PIXELS];
        let card_thumb_keys = vec![u32::MAX; thumb_slots];
        let ba_tile_buf = vec![0u16; BA_SRC_W * BA_SRC_H];

        let mut rig_eval = EvaluatedRig::new();
        let mut rig_runtime = None;
        let mut rig_loaded_model = None;
        if let Some(ref decoded) = initial_sora
            && let IrPayload::Rigged(ref rig) = decoded.payload
        {
            let rt = RigRuntime::new(rig);
            rt.eval_only(rig, &mut rig_eval);
            rig_runtime = Some(rt);
            rig_loaded_model = Some(RigModel::SoraVector);
        }

        let mut state = Self {
            tab: StudioTab::Live2d,
            filter: FilterKind::All,
            page: 0,
            selected_idx: 0,
            tint_idx: 0,
            speed_idx: 1, // 1.0x
            playing: true,
            auto_tour: false,
            rig_model: RigModel::SoraVector,
            anim_time_ms: 0,
            anim_loops: 0,
            last_raster_us: 0,
            fps_x10: 600,
            board_name,
            blink_pulse_ms: 0,
            boot_full_frames: NUM_FBS,
            dirty_top_frames: 0,
            dirty_subbar_frames: 0,
            dirty_gallery_frames: 0,
            dirty_card_slots: [0; CARDS_PER_PAGE],
            dirty_stage_frames: 0,
            dirty_ctrl_frames: 0,
            shown_time_ms: 0,
            shown_fps_x10: 600,
            shown_raster_us: 0,
            telemetry_slot: 0,
            telemetry_slot_frames: 0,
            telemetry_elapsed_ms: 0,
            prev_bar_fill: [-1; 3],
            fb_toggle: 0,
            decoded_idx: None,
            decoded_asset: None,
            rig_loaded_model,
            rig_asset: initial_sora,
            rig_runtime,
            rig_eval,
            stage_drag_active: false,
            eval_nodes,
            rig_scratch,
            vector_scene_scratch: VectorSceneScratch::new(),
            prepared_vector_strips: PreparedVectorStrips::new(),
            prepared_rig_frame: PreparedRigFrame::new(),
            overrides,
            tile_buf,
            ba_tile_buf,
            card_thumbs,
            card_thumb_keys,
        };
        state.ensure_rig_loaded();
        (state, core1_scratch)
    }

    pub fn debug_ptrs(&self) -> (*const u16, *const CellNode) {
        (self.tile_buf.as_ptr(), self.rig_scratch.vector_scratch.cells_ptr())
    }

    #[inline]
    pub fn active_asset(&self) -> &'static KubaiAsset {
        match self.tab {
            StudioTab::Kubai => &KUBAI_ASSETS[self.selected_idx],
            StudioTab::BadApple => &BAD_APPLE_ASSET,
            StudioTab::Live2d => self.rig_model.asset(),
        }
    }

    #[inline]
    pub fn active_asset_id(&self) -> &'static str {
        self.active_asset().id
    }

    pub fn switch_tab(&mut self, next_tab: StudioTab) {
        if self.tab == next_tab {
            return;
        }
        self.tab = next_tab;
        self.stage_drag_active = false;
        self.anim_time_ms = 0;
        self.anim_loops = 0;
        self.playing = true;
        if next_tab == StudioTab::Live2d {
            self.decoded_asset = None;
            self.decoded_idx = None;
            self.eval_nodes.clear();
            self.ensure_rig_loaded();
        } else {
            // Free large decoded rig + cached mesh table when leaving Live2D so SRAM/PSRAM stays clean.
            self.rig_asset = None;
            self.rig_runtime = None;
            self.rig_loaded_model = None;
            self.prepared_rig_frame = PreparedRigFrame::new();
        }
        self.boot_full_frames = NUM_FBS;
    }

    /// Marks all triple-buffer slots for a full UI chrome redraw on the next `NUM_FBS` commits.
    pub fn invalidate_all_fbs(&mut self) {
        self.boot_full_frames = NUM_FBS;
        self.fb_toggle = 0;
        self.prev_bar_fill = [-1; 3];
    }

    pub fn set_rig_model(&mut self, model: RigModel) {
        if self.rig_model == model && self.rig_loaded_model == Some(model) {
            return;
        }
        self.rig_model = model;
        self.stage_drag_active = false;
        self.blink_pulse_ms = 0;
        self.ensure_rig_loaded();
        self.dirty_stage_frames = NUM_FBS;
        self.dirty_ctrl_frames = NUM_FBS;
        self.snapshot_all_telemetry();
    }

    fn ensure_rig_loaded(&mut self) {
        if self.tab != StudioTab::Live2d {
            return;
        }
        if self.rig_loaded_model == Some(self.rig_model) && self.rig_asset.is_some() {
            return;
        }
        self.rig_asset = None;
        self.rig_runtime = None;
        self.prepared_rig_frame = PreparedRigFrame::new();
        let bytes = self.rig_model.asset().va01;
        if let Ok(decoded) = CompiledAsset::decode(bytes)
            && let IrPayload::Rigged(ref rig) = decoded.payload
        {
            let rt = RigRuntime::new(rig);
            rt.eval_only(rig, &mut self.rig_eval);
            self.rig_runtime = Some(rt);
            self.rig_asset = Some(decoded);
            self.rig_loaded_model = Some(self.rig_model);
        }
    }

    fn ensure_decoded_selected(&mut self) {
        if self.decoded_idx == Some(self.selected_idx) && self.decoded_asset.is_some() {
            return;
        }
        self.eval_nodes.clear();
        self.decoded_asset = None;
        let va01 = KUBAI_ASSETS[self.selected_idx].va01;
        self.decoded_asset = CompiledAsset::decode(va01).ok();
        self.decoded_idx = Some(self.selected_idx);
    }

    pub fn filtered_indices(&self) -> Vec<usize> {
        KUBAI_ASSETS
            .iter()
            .enumerate()
            .filter(|(_, a)| self.filter.matches(a))
            .map(|(i, _)| i)
            .collect()
    }

    pub fn page_count(&self, total: usize) -> usize {
        total.div_ceil(CARDS_PER_PAGE).max(1)
    }

    fn snapshot_all_telemetry(&mut self) {
        self.shown_time_ms = self.anim_time_ms;
        self.shown_fps_x10 = self.fps_x10;
        self.shown_raster_us = self.last_raster_us;
    }

    fn mark_stage_dirty(&mut self) {
        self.dirty_stage_frames = NUM_FBS;
        self.snapshot_all_telemetry();
    }

    fn select_icon(&mut self, new_idx: usize, new_page: usize) {
        let old_idx = self.selected_idx;
        let old_page = self.page;
        self.selected_idx = new_idx;
        self.page = new_page;
        self.anim_time_ms = 0;
        self.anim_loops = 0;
        self.mark_stage_dirty();

        if old_page != new_page {
            self.dirty_gallery_frames = NUM_FBS;
            self.dirty_card_slots = [0; CARDS_PER_PAGE];
        } else if old_idx != new_idx {
            let list = self.filtered_indices();
            let start = self.page * CARDS_PER_PAGE;
            let end = (start + CARDS_PER_PAGE).min(list.len());
            for (slot, &idx) in list[start..end].iter().enumerate() {
                if idx == old_idx || idx == new_idx {
                    self.dirty_card_slots[slot] = NUM_FBS;
                }
            }
        }
    }

    pub fn advance(&mut self, dt_ms: u32) {
        self.telemetry_elapsed_ms += dt_ms;
        if self.telemetry_elapsed_ms >= 500 && self.telemetry_slot_frames == 0 {
            self.telemetry_elapsed_ms = 0;
            self.telemetry_slot = (self.telemetry_slot + 1) % 3;
            match self.telemetry_slot {
                0 => self.shown_time_ms = self.anim_time_ms,
                1 => {
                    self.shown_fps_x10 = self.fps_x10;
                    self.shown_raster_us = self.last_raster_us;
                }
                _ => self.shown_raster_us = self.last_raster_us,
            }
            self.telemetry_slot_frames = NUM_FBS;
        }

        if self.tab == StudioTab::Live2d {
            self.ensure_rig_loaded();
            if self.blink_pulse_ms > 0 {
                self.blink_pulse_ms = self.blink_pulse_ms.saturating_sub(dt_ms);
                if let Some(rt) = self.rig_runtime.as_mut() {
                    let b = if self.blink_pulse_ms > 0 { 1.0 } else { 0.0 };
                    rt.controllers.set_blink(b);
                }
            }
            if self.playing
                && let (Some(asset), Some(rt)) =
                    (self.rig_asset.as_ref(), self.rig_runtime.as_mut())
                && let IrPayload::Rigged(ref rig) = asset.payload
            {
                let speed = SPEED_STEPS[self.speed_idx].0 as f32 * 0.1;
                let dt_secs = ((dt_ms.min(64) as f32) * 0.001 * speed).min(0.1);
                rt.step_and_eval(rig, dt_secs, &mut self.rig_eval);
            }
        }

        if self.playing {
            let cycle = self.active_asset().cycle_ms.max(1);
            let scaled_dt = (dt_ms.saturating_mul(SPEED_STEPS[self.speed_idx].0)) / 10;
            let next = self.anim_time_ms.saturating_add(scaled_dt.max(1));
            if next >= cycle {
                self.anim_time_ms = next % cycle;
                self.anim_loops = self.anim_loops.saturating_add(1);
            } else {
                self.anim_time_ms = next;
            }
        }

        if self.tab == StudioTab::Kubai
            && self.auto_tour
            && self.playing
            && self.anim_loops >= AUTO_TOUR_LOOPS
        {
            let list = self.filtered_indices();
            if let Some(pos) = list.iter().position(|&i| i == self.selected_idx) {
                let next_pos = (pos + 1) % list.len();
                let next_idx = list[next_pos];
                let next_page = next_pos / CARDS_PER_PAGE;
                self.playing = true;
                self.select_icon(next_idx, next_page);
            } else {
                self.anim_loops = 0;
            }
        }
    }

    pub fn handle_tap(&mut self, x: i32, y: i32) {
        if self.boot_full_frames > 0 {
            return;
        }
        self.stage_drag_active = false;

        // 0) Top-level 3 mode tabs: KUBAI | BAD APPLE | LIVE2D
        for (i, tab) in StudioTab::ALL.iter().enumerate() {
            let tx = MODE_TAB_X0 + (i as i32) * (MODE_TAB_W + MODE_TAB_GAP);
            if in_rect(x, y, tx, MODE_TAB_Y, MODE_TAB_W, MODE_TAB_H) {
                self.switch_tab(*tab);
                return;
            }
        }

        match self.tab {
            StudioTab::Kubai => self.handle_tap_kubai(x, y),
            StudioTab::BadApple => self.handle_tap_bad_apple(x, y),
            StudioTab::Live2d => self.handle_tap_live2d(x, y),
        }
    }

    fn handle_tap_kubai(&mut self, x: i32, y: i32) {
        // Sub-filter buttons
        for (i, kind) in FilterKind::ALL.iter().enumerate() {
            let bx = SUB_FILTER_X0 + (i as i32) * (SUB_FILTER_W + SUB_FILTER_GAP);
            if in_rect(x, y, bx, SUB_FILTER_Y, SUB_FILTER_W, SUB_FILTER_H) {
                self.filter = *kind;
                self.page = 0;
                let list = self.filtered_indices();
                if let Some(&first) = list.first() {
                    self.selected_idx = first;
                }
                self.anim_time_ms = 0;
                self.anim_loops = 0;
                self.auto_tour = false;
                self.playing = true;
                self.dirty_subbar_frames = NUM_FBS;
                self.dirty_gallery_frames = NUM_FBS;
                self.dirty_card_slots = [0; CARDS_PER_PAGE];
                self.mark_stage_dirty();
                return;
            }
        }

        // AUTO toggle
        if in_rect(x, y, AUTO_BTN_X, SUB_FILTER_Y, AUTO_BTN_W, SUB_FILTER_H) {
            self.auto_tour = !self.auto_tour;
            self.anim_loops = 0;
            if self.auto_tour {
                self.playing = true;
                self.mark_stage_dirty();
            }
            self.dirty_subbar_frames = NUM_FBS;
            return;
        }

        // 3x2 Gallery cards
        let list = self.filtered_indices();
        let start = self.page * CARDS_PER_PAGE;
        let end = (start + CARDS_PER_PAGE).min(list.len());
        for (slot, &asset_idx) in list[start..end].iter().enumerate() {
            let (cx, cy) = card_origin(slot);
            if in_rect(x, y, cx, cy, CARD_W, CARD_H) {
                self.playing = true;
                if self.auto_tour {
                    self.auto_tour = false;
                    self.dirty_subbar_frames = NUM_FBS;
                }
                self.select_icon(asset_idx, self.page);
                return;
            }
        }

        // Pager
        let pages = self.page_count(list.len());
        if pages > 1 {
            if in_rect(x, y, GRID_X, PAGER_Y, 140, 44) {
                self.page = if self.page == 0 { pages - 1 } else { self.page - 1 };
                if self.auto_tour {
                    self.auto_tour = false;
                    self.dirty_subbar_frames = NUM_FBS;
                }
                self.dirty_gallery_frames = NUM_FBS;
                self.dirty_card_slots = [0; CARDS_PER_PAGE];
                return;
            }
            if in_rect(x, y, GRID_X + 604, PAGER_Y, 140, 44) {
                self.page = (self.page + 1) % pages;
                if self.auto_tour {
                    self.auto_tour = false;
                    self.dirty_subbar_frames = NUM_FBS;
                }
                self.dirty_gallery_frames = NUM_FBS;
                self.dirty_card_slots = [0; CARDS_PER_PAGE];
                return;
            }
        }

        // Hero viewport tap -> replay from 0 ms
        if in_rect(x, y, KUBAI_STAGE_X + 20, KUBAI_STAGE_Y + 46, KUBAI_STAGE_W - 40, 236) {
            self.anim_time_ms = 0;
            self.anim_loops = 0;
            if !self.playing {
                self.playing = true;
                self.mark_stage_dirty();
            }
            return;
        }

        // Timeline bar scrub
        if in_rect(x, y, KUBAI_BAR_X, KUBAI_BAR_Y - 8, KUBAI_BAR_W, 28) {
            let rel = (x - KUBAI_BAR_X).clamp(0, KUBAI_BAR_W);
            let cycle = self.active_asset().cycle_ms.max(1);
            self.anim_time_ms = ((rel as u64 * cycle as u64) / KUBAI_BAR_W as u64) as u32;
            self.anim_loops = 0;
            if self.auto_tour {
                self.auto_tour = false;
                self.dirty_subbar_frames = NUM_FBS;
            }
            return;
        }

        // Play/Pause & Speed
        if in_rect(x, y, KUBAI_STAGE_X + 20, KUBAI_STAGE_Y + 326, 198, 44) {
            self.playing = !self.playing;
            if !self.playing && self.auto_tour {
                self.auto_tour = false;
                self.dirty_subbar_frames = NUM_FBS;
            }
            self.mark_stage_dirty();
            return;
        }
        if in_rect(x, y, KUBAI_STAGE_X + 236, KUBAI_STAGE_Y + 326, 204, 44) {
            self.speed_idx = (self.speed_idx + 1) % SPEED_STEPS.len();
            self.mark_stage_dirty();
            return;
        }

        // Swatches
        if in_rect(x, y, DEFAULT_SWATCH_X, SWATCH_Y, DEFAULT_SWATCH_W, SWATCH_H) {
            if self.tint_idx != 0 {
                self.tint_idx = 0;
                self.mark_stage_dirty();
                self.dirty_gallery_frames = NUM_FBS;
                self.dirty_card_slots = [0; CARDS_PER_PAGE];
            }
            return;
        }
        for i in 0..CUSTOM_TINTS.len() {
            let sx = CUSTOM_SWATCH_X0 + (i as i32) * CUSTOM_SWATCH_STEP;
            if in_rect(x, y, sx, SWATCH_Y, CUSTOM_SWATCH_W, SWATCH_H) {
                let target_tint = i + 1;
                if self.tint_idx != target_tint {
                    self.tint_idx = target_tint;
                    self.mark_stage_dirty();
                    self.dirty_gallery_frames = NUM_FBS;
                    self.dirty_card_slots = [0; CARDS_PER_PAGE];
                }
                return;
            }
        }
    }

    fn handle_tap_bad_apple(&mut self, x: i32, y: i32) {
        // Tap cinema screen -> toggle play/pause
        if in_rect(x, y, BA_STAGE_X, BA_STAGE_Y, BA_DST_W as i32, BA_DST_H as i32) {
            self.playing = !self.playing;
            self.dirty_ctrl_frames = NUM_FBS;
            return;
        }
        // Scrub timeline bar
        if in_rect(x, y, BA_BAR_X, BA_BAR_Y - 10, BA_BAR_W, 36) {
            let rel = (x - BA_BAR_X).clamp(0, BA_BAR_W);
            let cycle = BAD_APPLE_ASSET.cycle_ms.max(1);
            self.anim_time_ms = ((rel as u64 * cycle as u64) / BA_BAR_W as u64) as u32;
            self.anim_loops = 0;
            return;
        }
        // Play / Pause
        if in_rect(x, y, BA_CTRL_X + 24, BA_CTRL_Y + 30, 136, 40) {
            self.playing = !self.playing;
            self.dirty_ctrl_frames = NUM_FBS;
            return;
        }
        // Speed
        if in_rect(x, y, BA_CTRL_X + 172, BA_CTRL_Y + 30, 168, 40) {
            self.speed_idx = (self.speed_idx + 1) % SPEED_STEPS.len();
            self.dirty_ctrl_frames = NUM_FBS;
            return;
        }
        // Replay
        if in_rect(x, y, BA_CTRL_X + 352, BA_CTRL_Y + 30, 124, 40) {
            self.anim_time_ms = 0;
            self.anim_loops = 0;
            self.playing = true;
            self.dirty_ctrl_frames = NUM_FBS;
        }
    }

    fn handle_tap_live2d(&mut self, x: i32, y: i32) {
        // Large 480x480 character stage -> start gaze drag immediately
        if in_rect(x, y, L2D_STAGE_X, L2D_STAGE_Y, LIVE2D_DST_SIZE as i32, LIVE2D_DST_SIZE as i32) {
            self.stage_drag_active = true;
            self.update_live2d_gaze(x, y);
            return;
        }

        // Model switcher: SORA (VEC) | AKA (MESH)
        if in_rect(x, y, L2D_BTN_X0, L2D_MODEL_Y, L2D_BTN_W, L2D_BTN_H) {
            self.set_rig_model(RigModel::SoraVector);
            return;
        }
        if in_rect(x, y, L2D_BTN_X1, L2D_MODEL_Y, L2D_BTN_W, L2D_BTN_H) {
            self.set_rig_model(RigModel::AkaMesh);
            return;
        }

        // Action row 0: SMILE | BLINK
        if in_rect(x, y, L2D_BTN_X0, L2D_ACT_ROW0_Y, L2D_BTN_W, L2D_BTN_H) {
            if let Some(rt) = self.rig_runtime.as_mut() {
                let next_m = if rt.controllers.target_mouth > 0.3 { 0.0 } else { 0.85 };
                rt.controllers.set_mouth(next_m);
                self.snap_if_paused();
            }
            self.dirty_ctrl_frames = NUM_FBS;
            return;
        }
        if in_rect(x, y, L2D_BTN_X1, L2D_ACT_ROW0_Y, L2D_BTN_W, L2D_BTN_H) {
            self.blink_pulse_ms = 240;
            if let Some(rt) = self.rig_runtime.as_mut() {
                rt.controllers.set_blink(1.0);
                self.snap_if_paused();
            }
            return;
        }

        // Action row 1: BOUNCE | RESET
        if in_rect(x, y, L2D_BTN_X0, L2D_ACT_ROW1_Y, L2D_BTN_W, L2D_BTN_H) {
            if let (Some(asset), Some(rt)) = (self.rig_asset.as_ref(), self.rig_runtime.as_mut())
                && let IrPayload::Rigged(ref rig) = asset.payload
            {
                rt.trigger_impulse(rig, 1.4, -0.9);
            }
            return;
        }
        if in_rect(x, y, L2D_BTN_X1, L2D_ACT_ROW1_Y, L2D_BTN_W, L2D_BTN_H) {
            self.blink_pulse_ms = 0;
            if let (Some(asset), Some(rt)) = (self.rig_asset.as_ref(), self.rig_runtime.as_mut())
                && let IrPayload::Rigged(ref rig) = asset.payload
            {
                rt.reset(rig);
                rt.eval_only(rig, &mut self.rig_eval);
            }
            self.dirty_ctrl_frames = NUM_FBS;
            return;
        }

        // Mouth slider scrub
        if in_rect(x, y, L2D_BAR_X, L2D_BAR_Y - 10, L2D_BAR_W, 34) {
            let rel = (x - L2D_BAR_X).clamp(0, L2D_BAR_W);
            if let Some(rt) = self.rig_runtime.as_mut() {
                rt.controllers.set_mouth(rel as f32 / L2D_BAR_W.max(1) as f32);
                self.snap_if_paused();
            }
            return;
        }

        // Play/Pause & Speed
        if in_rect(x, y, L2D_BTN_X0, L2D_PLAY_Y, L2D_BTN_W, 48) {
            self.playing = !self.playing;
            self.dirty_ctrl_frames = NUM_FBS;
            return;
        }
        if in_rect(x, y, L2D_BTN_X1, L2D_PLAY_Y, L2D_BTN_W, 48) {
            self.speed_idx = (self.speed_idx + 1) % SPEED_STEPS.len();
            self.dirty_ctrl_frames = NUM_FBS;
        }
    }

    fn snap_if_paused(&mut self) {
        if !self.playing
            && let (Some(asset), Some(rt)) = (self.rig_asset.as_ref(), self.rig_runtime.as_mut())
            && let IrPayload::Rigged(ref rig) = asset.payload
        {
            rt.snap_controllers_and_eval(rig, &mut self.rig_eval);
        }
    }

    fn update_live2d_gaze(&mut self, x: i32, y: i32) {
        let cx = L2D_STAGE_X + (LIVE2D_DST_SIZE as i32) / 2;
        let cy = L2D_STAGE_Y + (LIVE2D_DST_SIZE as i32) / 2;
        let half = (LIVE2D_DST_SIZE as f32) * 0.5;
        let nx = ((x - cx) as f32 / half).clamp(-1.0, 1.0);
        let ny = ((y - cy) as f32 / half).clamp(-1.0, 1.0);
        if let Some(rt) = self.rig_runtime.as_mut() {
            rt.controllers.set_gaze(nx, ny);
            self.snap_if_paused();
        }
    }

    /// Continuous finger-drag handler for interactive Live2D gaze tracking on the stage.
    pub fn handle_touch_hold(&mut self, x: i32, y: i32) {
        if self.tab != StudioTab::Live2d || self.boot_full_frames > 0 || !self.stage_drag_active {
            return;
        }
        self.update_live2d_gaze(x, y);
    }

    /// Touch release handler: ends stage drag and smoothly returns Live2D gaze to neutral.
    pub fn handle_touch_release(&mut self) {
        let was_dragging = self.stage_drag_active;
        self.stage_drag_active = false;
        if was_dragging
            && self.tab == StudioTab::Live2d
            && let Some(rt) = self.rig_runtime.as_mut()
        {
            rt.controllers.set_gaze(0.0, 0.0);
            self.snap_if_paused();
        }
    }

    /// Renders only touched UI regions and the active live stage into `fb_bytes`,
    /// returning the exact set of dirty rectangles to flush to PSRAM.
    pub fn render_frame(
        &mut self,
        fb_bytes: &mut [u8],
        measure_us: impl FnOnce(&mut dyn FnMut()) -> u32,
    ) -> FrameFlush {
        let mut canvas = LandscapeCanvas::from_bytes(fb_bytes);
        let fb_slot = self.fb_toggle % (NUM_FBS as usize);
        self.fb_toggle = (self.fb_toggle + 1) % (NUM_FBS as usize);

        let boot_full = self.boot_full_frames > 0;
        let mut flush = FrameFlush::new(boot_full);

        if boot_full {
            if self.boot_full_frames == NUM_FBS {
                self.snapshot_all_telemetry();
            }
            self.boot_full_frames -= 1;
            self.dirty_top_frames = 0;
            self.dirty_subbar_frames = 0;
            self.dirty_gallery_frames = 0;
            self.dirty_card_slots = [0; CARDS_PER_PAGE];
            self.dirty_stage_frames = 0;
            self.dirty_ctrl_frames = 0;
            self.prev_bar_fill[fb_slot] = -1;
            self.draw_full_chrome(&mut canvas);
            self.draw_all_telemetry_numbers(&mut canvas);
        } else {
            if self.dirty_top_frames > 0 {
                self.dirty_top_frames -= 1;
                self.draw_top_bar(&mut canvas);
                self.draw_telemetry_slot(&mut canvas, 1);
                flush.push(TOP_BAR_DIRTY_RECT);
            }
            match self.tab {
                StudioTab::Kubai => {
                    if self.dirty_subbar_frames > 0 {
                        self.dirty_subbar_frames -= 1;
                        self.draw_kubai_subbar(&mut canvas);
                        flush.push(KUBAI_SUBBAR_DIRTY_RECT);
                    }
                    if self.dirty_gallery_frames > 0 {
                        self.dirty_gallery_frames -= 1;
                        self.draw_kubai_gallery(&mut canvas);
                        flush.push(KUBAI_GALLERY_DIRTY_RECT);
                    } else if self.dirty_card_slots.iter().any(|&c| c > 0) {
                        let list = self.filtered_indices();
                        let start = self.page * CARDS_PER_PAGE;
                        let end = (start + CARDS_PER_PAGE).min(list.len());
                        for slot in 0..CARDS_PER_PAGE {
                            if self.dirty_card_slots[slot] > 0 {
                                self.dirty_card_slots[slot] -= 1;
                                let (cx, cy) = card_origin(slot);
                                canvas.fill_rect(cx - 4, cy - 4, CARD_W + 8, CARD_H + 8, COL_PAPER);
                                if start + slot < end {
                                    let asset_idx = list[start + slot];
                                    self.draw_card(&mut canvas, slot, asset_idx);
                                }
                                flush.push(LogicalRect {
                                    x: (cx - 4) as usize,
                                    y: (cy - 4) as usize,
                                    w: (CARD_W + 8) as usize,
                                    h: (CARD_H + 8) as usize,
                                });
                            }
                        }
                    }
                    if self.dirty_stage_frames > 0 {
                        self.dirty_stage_frames -= 1;
                        self.prev_bar_fill[fb_slot] = -1;
                        self.draw_kubai_stage(&mut canvas);
                        self.draw_telemetry_slot(&mut canvas, 0);
                        self.draw_telemetry_slot(&mut canvas, 2);
                        flush.push(KUBAI_STAGE_DIRTY_RECT);
                    }
                }
                StudioTab::BadApple => {
                    if self.dirty_ctrl_frames > 0 {
                        self.dirty_ctrl_frames -= 1;
                        self.prev_bar_fill[fb_slot] = -1;
                        self.draw_bad_apple_controls(&mut canvas);
                        self.draw_telemetry_slot(&mut canvas, 0);
                        self.draw_telemetry_slot(&mut canvas, 2);
                        flush.push(BA_CTRL_DIRTY_RECT);
                    }
                }
                StudioTab::Live2d => {
                    if self.dirty_stage_frames > 0 {
                        self.dirty_stage_frames -= 1;
                        self.draw_live2d_stage_panel(&mut canvas);
                        flush.push(L2D_PANEL_DIRTY_RECT);
                    }
                    if self.dirty_ctrl_frames > 0 {
                        self.dirty_ctrl_frames -= 1;
                        self.prev_bar_fill[fb_slot] = -1;
                        self.draw_live2d_controls(&mut canvas);
                        self.draw_telemetry_slot(&mut canvas, 0);
                        self.draw_telemetry_slot(&mut canvas, 2);
                        flush.push(L2D_CTRL_DIRTY_RECT);
                    }
                }
            }
        }

        // Render active live stage into fast HP SRAM tile_buf and blit to PSRAM FB.
        let stage_rect = match self.tab {
            StudioTab::Kubai => {
                let asset = self.active_asset();
                if !asset.zero_alloc {
                    self.ensure_decoded_selected();
                }
                let tint = resolve_asset_tint(asset, self.tint_idx);
                let time_ms = self.anim_time_ms;
                let px_count = KUBAI_HERO_SIZE * KUBAI_HERO_SIZE;
                let mut render_fn = || {
                    self.tile_buf[..px_count].fill(COL_PAPER_3);
                    let mut surf = Rgb565Surface::new(
                        KUBAI_HERO_SIZE as u32,
                        KUBAI_HERO_SIZE as u32,
                        &mut self.tile_buf[..px_count],
                    )
                    .unwrap();
                    let opts = RenderOptions {
                        time_ms: Some(time_ms),
                        color: tint,
                        ..Default::default()
                    };
                    if asset.zero_alloc {
                        if let Ok(aref) = AssetRef::parse(asset.va01) {
                            let _ = render_stream(
                                &aref,
                                opts,
                                &mut surf,
                                self.rig_scratch.vector_scratch.cells_mut(),
                                &mut self.overrides,
                                None,
                            );
                        }
                    } else if let Some(decoded) = self.decoded_asset.as_ref()
                        && let Some(eval) = eval_asset_into(decoded, opts, &mut self.eval_nodes)
                    {
                        render_evaluated_tile_with_scratch(
                            decoded,
                            &eval,
                            KUBAI_HERO_SIZE as u32,
                            KUBAI_HERO_SIZE as u32,
                            0,
                            0,
                            opts,
                            &mut surf,
                            &mut self.rig_scratch.vector_scratch,
                        );
                    }
                };
                self.last_raster_us = measure_us(&mut render_fn);
                canvas.blit_rgb565_tile(
                    KUBAI_HERO_X,
                    KUBAI_HERO_Y,
                    KUBAI_HERO_SIZE,
                    KUBAI_HERO_SIZE,
                    &self.tile_buf[..px_count],
                );
                KUBAI_HERO_DIRTY_RECT
            }
            StudioTab::BadApple => {
                let tint = resolve_asset_tint(&BAD_APPLE_ASSET, self.tint_idx);
                let time_ms = self.anim_time_ms;
                let px_count = BA_SRC_W * BA_SRC_H;
                let mid_y = BA_SRC_H / 2;
                let top_px = BA_SRC_W * mid_y;
                let mut render_fn = || {
                    self.ba_tile_buf[..px_count].fill(COL_PAPER_3);
                    let opts = RenderOptions {
                        time_ms: Some(time_ms),
                        color: tint,
                        ..Default::default()
                    };
                    let (top_buf, bot_buf) = self.ba_tile_buf[..px_count].split_at_mut(top_px);
                    unsafe {
                        worker::dispatch_stream_band(
                            BAD_APPLE_ASSET.va01,
                            BA_SRC_W as u32,
                            BA_SRC_H as u32,
                            mid_y as i32,
                            bot_buf,
                            (BA_SRC_H - mid_y) as u32,
                            opts,
                        );
                    }
                    if let Ok(aref) = AssetRef::parse(BAD_APPLE_ASSET.va01)
                        && let Some(mut surf) =
                            Rgb565Surface::new(BA_SRC_W as u32, mid_y as u32, top_buf)
                    {
                        let _ = render_stream_tile(
                            &aref,
                            BA_SRC_W as u32,
                            BA_SRC_H as u32,
                            0,
                            0,
                            opts,
                            &mut surf,
                            self.rig_scratch.vector_scratch.cells_mut(),
                            &mut self.overrides,
                            None,
                        );
                    }
                    worker::wait_core1();
                };
                self.last_raster_us = measure_us(&mut render_fn);
                canvas.blit_rgb565_tile_scaled(
                    BA_STAGE_X,
                    BA_STAGE_Y,
                    BA_SRC_W,
                    BA_SRC_H,
                    BA_SCALE,
                    &self.ba_tile_buf[..px_count],
                );
                BA_STAGE_DIRTY_RECT
            }
            StudioTab::Live2d => {
                self.ensure_rig_loaded();
                let tile_px = L2D_TILE_W * L2D_TILE_H;
                let fb_ptr = canvas.fb_mut_ptr();
                let is_vector = self.rig_model == RigModel::SoraVector;
                let mut render_fn = || {
                    let Some(rig_asset) = self.rig_asset.as_ref() else {
                        return;
                    };
                    let (core0_tile, rest) = self.tile_buf.split_at_mut(tile_px);
                    let core1_tile = &mut rest[..tile_px];
                    if is_vector {
                        if let IrPayload::Rigged(ref rig) = rig_asset.payload
                            && let Some((ev_scene, node_bounds)) = eval_vector_scene_with_bounds(
                                rig,
                                &self.rig_eval,
                                rig_asset.view_box,
                                true,
                                &mut self.vector_scene_scratch,
                            )
                        {
                            worker::render_vector_stage_parallel_strips_1x_dual_core(
                                &mut self.prepared_vector_strips,
                                rig_asset,
                                &ev_scene,
                                Some(node_bounds),
                                LIVE2D_DST_SIZE as u32,
                                LIVE2D_DST_SIZE as u32,
                                L2D_TILE_W as u32,
                                L2D_TILE_H as u32,
                                L2D_STAGE_X,
                                L2D_STAGE_Y,
                                COL_PAPER_3,
                                fb_ptr,
                                core0_tile,
                                core1_tile,
                                RenderOptions::default(),
                                &mut self.rig_scratch.vector_scratch,
                            );
                        }
                    } else if self.prepared_rig_frame.prepare(
                        rig_asset,
                        &self.rig_eval,
                        LIVE2D_DST_SIZE as u32,
                        LIVE2D_DST_SIZE as u32,
                    ) {
                        let ropts = RigRenderOptions {
                            color: None,
                            filter: TextureFilter::Nearest,
                        };
                        worker::render_rig_mesh_stage_1x_dual_core(
                            rig_asset,
                            &self.rig_eval,
                            &self.prepared_rig_frame,
                            LIVE2D_DST_SIZE as u32,
                            LIVE2D_DST_SIZE as u32,
                            L2D_TILE_W as u32,
                            L2D_TILE_H as u32,
                            L2D_STAGE_X,
                            L2D_STAGE_Y,
                            COL_PAPER_3,
                            fb_ptr,
                            core0_tile,
                            core1_tile,
                            ropts,
                            &mut self.rig_scratch,
                        );
                    }
                };
                self.last_raster_us = measure_us(&mut render_fn);
                L2D_STAGE_DIRTY_RECT
            }
        };

        if !boot_full {
            flush.push(stage_rect);
        }

        // Incrementally update only the changed slice of the active progress/mouth bar.
        if let Some(bar_rect) = self.draw_progress_bar_delta(&mut canvas, fb_slot)
            && !boot_full
        {
            flush.push(bar_rect);
        }

        // Stagger one telemetry text slot at a time (snapshotted across all 3 FBs).
        if !boot_full && self.telemetry_slot_frames > 0 {
            self.telemetry_slot_frames -= 1;
            let rect = self.draw_telemetry_slot(&mut canvas, self.telemetry_slot);
            flush.push(rect);
        }

        flush
    }

    fn get_or_render_card_thumb(&mut self, asset_idx: usize, selected: bool) -> &[u16] {
        let asset = &KUBAI_ASSETS[asset_idx];
        let cache_slot = asset_idx * 2 + usize::from(selected);
        let key = if asset.recolorable {
            self.tint_idx as u32
        } else {
            0
        };
        let off = cache_slot * CARD_TILE_PIXELS;
        if self.card_thumb_keys[cache_slot] != key {
            let bg = if selected { COL_SELECTED } else { COL_PAPER_2 };
            let tint = resolve_asset_tint(asset, self.tint_idx);
            self.tile_buf[..CARD_TILE_PIXELS].fill(bg);
            let mut surf = Rgb565Surface::new(
                CARD_TILE_SIZE as u32,
                CARD_TILE_SIZE as u32,
                &mut self.tile_buf[..CARD_TILE_PIXELS],
            )
            .unwrap();
            let opts = RenderOptions {
                time_ms: Some(0),
                color: tint,
                ..Default::default()
            };
            if asset.zero_alloc {
                if let Ok(aref) = AssetRef::parse(asset.va01) {
                    let _ = render_stream(
                        &aref,
                        opts,
                        &mut surf,
                        self.rig_scratch.vector_scratch.cells_mut(),
                        &mut self.overrides,
                        None,
                    );
                }
            } else if let Ok(decoded) = CompiledAsset::decode(asset.va01) {
                render_asset_with_scratch(
                    &decoded,
                    opts,
                    &mut surf,
                    &mut self.rig_scratch.vector_scratch,
                );
            }
            self.card_thumbs[off..off + CARD_TILE_PIXELS]
                .copy_from_slice(&self.tile_buf[..CARD_TILE_PIXELS]);
            self.card_thumb_keys[cache_slot] = key;
        }
        &self.card_thumbs[off..off + CARD_TILE_PIXELS]
    }

    fn draw_full_chrome(&mut self, canvas: &mut LandscapeCanvas<'_>) {
        canvas.clear(COL_PAPER);
        self.draw_top_bar(canvas);
        match self.tab {
            StudioTab::Kubai => {
                self.draw_kubai_subbar(canvas);
                self.draw_kubai_gallery(canvas);
                self.draw_kubai_footer(canvas);
                self.draw_kubai_stage(canvas);
            }
            StudioTab::BadApple => {
                self.draw_bad_apple_frame(canvas);
                self.draw_bad_apple_controls(canvas);
            }
            StudioTab::Live2d => {
                self.draw_live2d_stage_panel(canvas);
                self.draw_live2d_controls(canvas);
            }
        }
    }

    fn draw_top_bar(&self, canvas: &mut LandscapeCanvas<'_>) {
        canvas.fill_rect(0, 0, LOG_W, TOP_H, COL_PAPER_2);
        canvas.hline(0, TOP_H, LOG_W, COL_RULE);

        // Minimal vecanim 3-step brand mark
        canvas.fill_rect(24, 14, 36, 36, COL_PAPER_3);
        canvas.stroke_rect(24, 14, 36, 36, 1, COL_RULE);
        canvas.fill_rect(31, 25, 6, 14, rgb565(0x5A, 0x5E, 0x66));
        canvas.fill_rect(39, 23, 6, 18, rgb565(0x9E, 0xA2, 0xAA));
        canvas.fill_rect(47, 21, 7, 22, COL_ACCENT);

        canvas.draw_text(72, 14, 3, COL_INK, "vecanim");
        canvas.draw_text(72, 42, 1, COL_MUTED, "TAB5 MOTION STUDIO");

        // 3 clean, spacious top-level mode tabs
        for (i, tab) in StudioTab::ALL.iter().enumerate() {
            let tx = MODE_TAB_X0 + (i as i32) * (MODE_TAB_W + MODE_TAB_GAP);
            let active = self.tab == *tab;
            let accent = tab.accent();
            canvas.fill_rect(
                tx,
                MODE_TAB_Y,
                MODE_TAB_W,
                MODE_TAB_H,
                if active { COL_PAPER_3 } else { COL_PAPER },
            );
            canvas.stroke_rect(
                tx,
                MODE_TAB_Y,
                MODE_TAB_W,
                MODE_TAB_H,
                if active { 2 } else { 1 },
                if active { accent } else { COL_RULE },
            );
            if active {
                canvas.fill_rect(tx + 2, MODE_TAB_Y + MODE_TAB_H - 4, MODE_TAB_W - 4, 2, accent);
            }
            canvas.draw_text_centered(
                tx,
                MODE_TAB_Y,
                MODE_TAB_W,
                MODE_TAB_H,
                2,
                if active { COL_INK } else { COL_INK_2 },
                tab.label(),
            );
        }

        // Board label in top right
        canvas.draw_text_right(LOG_W - 24, 14, 1, COL_MUTED, self.board_name);
    }

    // --- KUBAI Mode Drawing ---

    fn draw_kubai_subbar(&self, canvas: &mut LandscapeCanvas<'_>) {
        canvas.fill_rect(
            KUBAI_SUBBAR_DIRTY_RECT.x as i32,
            KUBAI_SUBBAR_DIRTY_RECT.y as i32,
            KUBAI_SUBBAR_DIRTY_RECT.w as i32,
            KUBAI_SUBBAR_DIRTY_RECT.h as i32,
            COL_PAPER,
        );
        for (i, kind) in FilterKind::ALL.iter().enumerate() {
            let bx = SUB_FILTER_X0 + (i as i32) * (SUB_FILTER_W + SUB_FILTER_GAP);
            let active = self.filter == *kind;
            canvas.fill_rect(
                bx,
                SUB_FILTER_Y,
                SUB_FILTER_W,
                SUB_FILTER_H,
                if active { COL_PAPER_3 } else { COL_PAPER_2 },
            );
            canvas.stroke_rect(
                bx,
                SUB_FILTER_Y,
                SUB_FILTER_W,
                SUB_FILTER_H,
                if active { 2 } else { 1 },
                if active { COL_ACCENT } else { COL_RULE },
            );
            canvas.draw_text_centered(
                bx,
                SUB_FILTER_Y,
                SUB_FILTER_W,
                SUB_FILTER_H,
                2,
                if active { COL_INK } else { COL_INK_2 },
                kind.label(),
            );
        }

        let auto_border = if self.auto_tour { COL_SKY } else { COL_RULE };
        canvas.fill_rect(
            AUTO_BTN_X,
            SUB_FILTER_Y,
            AUTO_BTN_W,
            SUB_FILTER_H,
            if self.auto_tour { COL_PAPER_3 } else { COL_PAPER_2 },
        );
        canvas.stroke_rect(
            AUTO_BTN_X,
            SUB_FILTER_Y,
            AUTO_BTN_W,
            SUB_FILTER_H,
            if self.auto_tour { 2 } else { 1 },
            auto_border,
        );
        canvas.draw_text_centered(
            AUTO_BTN_X,
            SUB_FILTER_Y,
            AUTO_BTN_W,
            SUB_FILTER_H,
            2,
            if self.auto_tour { COL_SKY } else { COL_MUTED },
            if self.auto_tour { "AUTO: ON" } else { "AUTO: OFF" },
        );
    }

    fn draw_card(&mut self, canvas: &mut LandscapeCanvas<'_>, slot: usize, asset_idx: usize) {
        let (cx, cy) = card_origin(slot);
        let asset = &KUBAI_ASSETS[asset_idx];
        let selected = asset_idx == self.selected_idx;
        let bg = if selected { COL_SELECTED } else { COL_PAPER_2 };

        canvas.fill_rect(cx, cy, CARD_W, CARD_H, bg);
        canvas.stroke_rect(
            cx,
            cy,
            CARD_W,
            CARD_H,
            if selected { 2 } else { 1 },
            if selected { COL_ACCENT } else { COL_RULE },
        );
        if selected {
            canvas.corner_ticks(cx - 4, cy - 4, CARD_W + 8, CARD_H + 8, 10, COL_ACCENT);
        }

        let style_col = match asset.style {
            IconStyleKind::Layered => COL_ACCENT,
            IconStyleKind::Duotone => COL_SKY,
            IconStyleKind::Line => COL_EMERALD,
        };
        canvas.draw_text(cx + 12, cy + 12, 1, style_col, asset.style.label());
        canvas.draw_text_right(
            cx + CARD_W - 12,
            cy + 12,
            1,
            COL_MUTED,
            if asset.zero_alloc { "STREAM" } else { "ALLOC" },
        );

        let thumb = self.get_or_render_card_thumb(asset_idx, selected);
        canvas.blit_rgb565_tile(
            cx + (CARD_W - CARD_TILE_SIZE as i32) / 2,
            cy + 34,
            CARD_TILE_SIZE,
            CARD_TILE_SIZE,
            thumb,
        );

        canvas.hline(cx + 12, cy + CARD_H - 36, CARD_W - 24, COL_RULE_2);
        canvas.draw_text(cx + 12, cy + CARD_H - 24, 2, COL_INK, asset.label);
        let sz = fmt_bytes(asset.va01.len());
        canvas.draw_text_right(cx + CARD_W - 12, cy + CARD_H - 21, 1, COL_MUTED, &sz);
    }

    fn draw_kubai_gallery(&mut self, canvas: &mut LandscapeCanvas<'_>) {
        canvas.fill_rect(
            KUBAI_GALLERY_DIRTY_RECT.x as i32,
            KUBAI_GALLERY_DIRTY_RECT.y as i32,
            KUBAI_GALLERY_DIRTY_RECT.w as i32,
            KUBAI_GALLERY_DIRTY_RECT.h as i32,
            COL_PAPER,
        );

        let list = self.filtered_indices();
        let start = self.page * CARDS_PER_PAGE;
        let end = (start + CARDS_PER_PAGE).min(list.len());

        for (slot, &asset_idx) in list[start..end].iter().enumerate() {
            self.draw_card(canvas, slot, asset_idx);
        }

        let pages = self.page_count(list.len());
        if pages > 1 {
            canvas.fill_rect(GRID_X, PAGER_Y, 140, 44, COL_PAPER_2);
            canvas.stroke_rect(GRID_X, PAGER_Y, 140, 44, 1, COL_RULE);
            canvas.draw_text_centered(GRID_X, PAGER_Y, 140, 44, 2, COL_INK, "< PREV");

            let page_str = format!("PAGE {} / {}", self.page + 1, pages);
            canvas.draw_text_centered(GRID_X + 150, PAGER_Y, 444, 44, 2, COL_INK_2, &page_str);

            canvas.fill_rect(GRID_X + 604, PAGER_Y, 140, 44, COL_PAPER_2);
            canvas.stroke_rect(GRID_X + 604, PAGER_Y, 140, 44, 1, COL_RULE);
            canvas.draw_text_centered(GRID_X + 604, PAGER_Y, 140, 44, 2, COL_INK, "NEXT >");
        } else {
            let summary = format!("SHOWING ALL {} ICONS IN {}", list.len(), self.filter.label());
            canvas.draw_text(GRID_X, PAGER_Y + 14, 2, COL_MUTED, &summary);
        }
    }

    fn draw_kubai_footer(&self, canvas: &mut LandscapeCanvas<'_>) {
        canvas.fill_rect(GRID_X, FOOTER_Y, 744, 130, COL_PAPER_2);
        canvas.stroke_rect(GRID_X, FOOTER_Y, 744, 130, 1, COL_RULE);
        canvas.draw_text(GRID_X + 20, FOOTER_Y + 16, 2, COL_INK, "NSH-ICONS KUBAI -> VA01 AOT PIPELINE");
        canvas.draw_text(
            GRID_X + 20,
            FOOTER_Y + 44,
            1,
            COL_INK_2,
            "18 ANIMATED KUBAI ICONS (LAYERED / DUOTONE / LINE) COMPILED AOT TO 76 KB FLASH.",
        );
        canvas.draw_text(
            GRID_X + 20,
            FOOTER_Y + 64,
            1,
            COL_MUTED,
            "ZERO XML/JSON/JS ON ESP32-P4. 256-LEVEL ANALYTICAL AA ON RGB565 MIPI-DSI.",
        );
        let total_va01: usize = KUBAI_ASSETS.iter().map(|a| a.va01.len()).sum();
        let footer_stats = format!(
            "FLASH TOTAL: {}   |   TAP ANY ICON TO INSPECT   |   PURE NO_STD RUST",
            fmt_bytes(total_va01)
        );
        canvas.hline(GRID_X + 20, FOOTER_Y + 90, 704, COL_RULE_2);
        canvas.draw_text(GRID_X + 20, FOOTER_Y + 104, 1, COL_SKY, &footer_stats);
    }

    fn draw_kubai_stage(&self, canvas: &mut LandscapeCanvas<'_>) {
        let asset = &KUBAI_ASSETS[self.selected_idx];
        canvas.fill_rect(
            KUBAI_STAGE_DIRTY_RECT.x as i32,
            KUBAI_STAGE_DIRTY_RECT.y as i32,
            KUBAI_STAGE_DIRTY_RECT.w as i32,
            KUBAI_STAGE_DIRTY_RECT.h as i32,
            COL_PAPER,
        );
        canvas.fill_rect(KUBAI_STAGE_X, KUBAI_STAGE_Y, KUBAI_STAGE_W, KUBAI_STAGE_H, COL_PAPER_2);
        canvas.stroke_rect(KUBAI_STAGE_X, KUBAI_STAGE_Y, KUBAI_STAGE_W, KUBAI_STAGE_H, 1, COL_RULE);
        canvas.corner_ticks(
            KUBAI_STAGE_X - 4,
            KUBAI_STAGE_Y - 4,
            KUBAI_STAGE_W + 8,
            KUBAI_STAGE_H + 8,
            12,
            COL_MUTED,
        );

        canvas.draw_text(KUBAI_STAGE_X + 20, KUBAI_STAGE_Y + 16, 2, COL_INK, asset.label);
        let cat = format!("{} / {}", asset.style.label(), asset.category);
        canvas.draw_text_right(KUBAI_STAGE_X + KUBAI_STAGE_W - 20, KUBAI_STAGE_Y + 20, 1, COL_ACCENT, &cat);

        // Sunken stage viewport well
        canvas.fill_rect(KUBAI_STAGE_X + 20, KUBAI_STAGE_Y + 46, KUBAI_STAGE_W - 40, 236, COL_PAPER_3);
        canvas.stroke_rect(KUBAI_STAGE_X + 20, KUBAI_STAGE_Y + 46, KUBAI_STAGE_W - 40, 236, 1, COL_RULE);

        // Timeline bar frame
        canvas.fill_rect(KUBAI_BAR_X, KUBAI_BAR_Y, KUBAI_BAR_W, 12, COL_PAPER_3);
        canvas.stroke_rect(KUBAI_BAR_X, KUBAI_BAR_Y, KUBAI_BAR_W, 12, 1, COL_RULE);

        // Play/Pause + Speed
        let play_bg = if self.playing { COL_ACCENT } else { COL_PAPER };
        let play_fg = if self.playing { COL_PAPER_3 } else { COL_INK };
        canvas.fill_rect(KUBAI_STAGE_X + 20, KUBAI_STAGE_Y + 326, 198, 44, play_bg);
        canvas.stroke_rect(
            KUBAI_STAGE_X + 20,
            KUBAI_STAGE_Y + 326,
            198,
            44,
            1,
            if self.playing { COL_ACCENT } else { COL_RULE },
        );
        canvas.draw_text_centered(
            KUBAI_STAGE_X + 20,
            KUBAI_STAGE_Y + 326,
            198,
            44,
            2,
            play_fg,
            if self.playing { "PAUSE" } else { "PLAY" },
        );

        let speed_active = self.speed_idx != 1;
        canvas.fill_rect(KUBAI_STAGE_X + 236, KUBAI_STAGE_Y + 326, 204, 44, COL_PAPER);
        canvas.stroke_rect(
            KUBAI_STAGE_X + 236,
            KUBAI_STAGE_Y + 326,
            204,
            44,
            if speed_active { 2 } else { 1 },
            if speed_active { COL_AMBER } else { COL_RULE },
        );
        canvas.draw_text_centered(
            KUBAI_STAGE_X + 236,
            KUBAI_STAGE_Y + 326,
            204,
            44,
            2,
            if speed_active { COL_AMBER } else { COL_INK_2 },
            SPEED_STEPS[self.speed_idx].1,
        );

        // Color swatches
        canvas.draw_text(
            KUBAI_STAGE_X + 20,
            KUBAI_STAGE_Y + 380,
            1,
            COL_MUTED,
            if asset.recolorable {
                "COLOR: DEFAULT  |  CUSTOM TINTS"
            } else {
                "PALETTE: DEFAULT  |  CUSTOM (LINE SET)"
            },
        );

        let def_active = self.tint_idx == 0;
        canvas.fill_rect(DEFAULT_SWATCH_X, SWATCH_Y, DEFAULT_SWATCH_W, SWATCH_H, COL_PAPER);
        canvas.stroke_rect(
            DEFAULT_SWATCH_X,
            SWATCH_Y,
            DEFAULT_SWATCH_W,
            SWATCH_H,
            if def_active { 2 } else { 1 },
            if def_active { COL_INK } else { COL_RULE },
        );
        if asset.recolorable {
            let a = asset.accent;
            canvas.fill_rect(DEFAULT_SWATCH_X + 8, SWATCH_Y + 8, 12, 26, rgb565(a[0], a[1], a[2]));
        } else {
            canvas.fill_rect(DEFAULT_SWATCH_X + 8, SWATCH_Y + 8, 4, 26, COL_ACCENT);
            canvas.fill_rect(DEFAULT_SWATCH_X + 12, SWATCH_Y + 8, 4, 26, COL_SKY);
            canvas.fill_rect(DEFAULT_SWATCH_X + 16, SWATCH_Y + 8, 4, 26, COL_EMERALD);
        }
        canvas.draw_text_centered(
            DEFAULT_SWATCH_X + 22,
            SWATCH_Y,
            DEFAULT_SWATCH_W - 24,
            SWATCH_H,
            1,
            if def_active { COL_INK } else { COL_INK_2 },
            "DEF",
        );

        canvas.fill_rect(SWATCH_DIV_X, SWATCH_Y + 4, 2, SWATCH_H - 8, COL_RULE);
        for (i, rgb) in CUSTOM_TINTS.iter().enumerate() {
            let sx = CUSTOM_SWATCH_X0 + (i as i32) * CUSTOM_SWATCH_STEP;
            let active = self.tint_idx == i + 1;
            canvas.fill_rect(sx, SWATCH_Y, CUSTOM_SWATCH_W, SWATCH_H, COL_PAPER);
            canvas.stroke_rect(
                sx,
                SWATCH_Y,
                CUSTOM_SWATCH_W,
                SWATCH_H,
                if active { 2 } else { 1 },
                if active { COL_INK } else { COL_RULE },
            );
            canvas.fill_rect(sx + 8, SWATCH_Y + 8, 26, 26, rgb565(rgb[0], rgb[1], rgb[2]));
        }

        // 2x2 Telemetry grid
        let ty = KUBAI_STAGE_Y + 456;
        canvas.hline(KUBAI_STAGE_X + 20, ty, KUBAI_STAGE_W - 40, COL_RULE);
        canvas.hline(KUBAI_STAGE_X + 20, ty + 72, KUBAI_STAGE_W - 40, COL_RULE_2);
        canvas.vline(KUBAI_STAGE_X + KUBAI_STAGE_W / 2, ty + 6, 134, COL_RULE_2);

        canvas.draw_text(KUBAI_STAGE_X + 20, ty + 14, 1, COL_MUTED, "VA01 FLASH");
        let va_str = fmt_bytes(asset.va01.len());
        canvas.draw_text(KUBAI_STAGE_X + 20, ty + 34, 2, COL_INK, &va_str);

        canvas.draw_text(KUBAI_STAGE_X + KUBAI_STAGE_W / 2 + 16, ty + 14, 1, COL_MUTED, "RASTER TIME");

        canvas.draw_text(KUBAI_STAGE_X + 20, ty + 86, 1, COL_MUTED, "RENDER PATH");
        canvas.draw_text(
            KUBAI_STAGE_X + 20,
            ty + 106,
            2,
            if asset.zero_alloc { COL_EMERALD } else { COL_AMBER },
            if asset.zero_alloc { "ZERO-ALLOC" } else { "ALLOC MASK" },
        );

        canvas.draw_text(KUBAI_STAGE_X + KUBAI_STAGE_W / 2 + 16, ty + 86, 1, COL_MUTED, "CYCLE");
        let cyc_str = format!("{} MS", asset.cycle_ms);
        canvas.draw_text(KUBAI_STAGE_X + KUBAI_STAGE_W / 2 + 16, ty + 106, 2, COL_INK, &cyc_str);
    }

    // --- BAD APPLE Mode Drawing ---

    fn draw_bad_apple_frame(&self, canvas: &mut LandscapeCanvas<'_>) {
        canvas.fill_rect(BA_FRAME_X, BA_FRAME_Y, BA_FRAME_W, BA_FRAME_H, COL_PAPER_2);
        canvas.stroke_rect(BA_FRAME_X, BA_FRAME_Y, BA_FRAME_W, BA_FRAME_H, 1, COL_RULE);
        canvas.corner_ticks(
            BA_FRAME_X - 4,
            BA_FRAME_Y - 4,
            BA_FRAME_W + 8,
            BA_FRAME_H + 8,
            14,
            COL_AMBER,
        );
        canvas.fill_rect(BA_STAGE_X, BA_STAGE_Y, BA_DST_W as i32, BA_DST_H as i32, COL_PAPER_3);
    }

    fn draw_bad_apple_controls(&self, canvas: &mut LandscapeCanvas<'_>) {
        canvas.fill_rect(BA_CTRL_X, BA_CTRL_Y, BA_CTRL_W, BA_CTRL_H, COL_PAPER_2);
        canvas.stroke_rect(BA_CTRL_X, BA_CTRL_Y, BA_CTRL_W, BA_CTRL_H, 1, COL_RULE);

        // Timeline bar frame
        canvas.fill_rect(BA_BAR_X, BA_BAR_Y, BA_BAR_W, 12, COL_PAPER_3);
        canvas.stroke_rect(BA_BAR_X, BA_BAR_Y, BA_BAR_W, 12, 1, COL_RULE);

        // Play / Pause
        let play_bg = if self.playing { COL_AMBER } else { COL_PAPER };
        let play_fg = if self.playing { COL_PAPER_3 } else { COL_INK };
        canvas.fill_rect(BA_CTRL_X + 24, BA_CTRL_Y + 30, 136, 40, play_bg);
        canvas.stroke_rect(
            BA_CTRL_X + 24,
            BA_CTRL_Y + 30,
            136,
            40,
            1,
            if self.playing { COL_AMBER } else { COL_RULE },
        );
        canvas.draw_text_centered(
            BA_CTRL_X + 24,
            BA_CTRL_Y + 30,
            136,
            40,
            2,
            play_fg,
            if self.playing { "PAUSE" } else { "PLAY" },
        );

        // Speed
        let speed_active = self.speed_idx != 1;
        canvas.fill_rect(BA_CTRL_X + 172, BA_CTRL_Y + 30, 168, 40, COL_PAPER);
        canvas.stroke_rect(
            BA_CTRL_X + 172,
            BA_CTRL_Y + 30,
            168,
            40,
            if speed_active { 2 } else { 1 },
            if speed_active { COL_AMBER } else { COL_RULE },
        );
        canvas.draw_text_centered(
            BA_CTRL_X + 172,
            BA_CTRL_Y + 30,
            168,
            40,
            2,
            if speed_active { COL_AMBER } else { COL_INK_2 },
            SPEED_STEPS[self.speed_idx].1,
        );

        // Replay
        canvas.fill_rect(BA_CTRL_X + 352, BA_CTRL_Y + 30, 124, 40, COL_PAPER);
        canvas.stroke_rect(BA_CTRL_X + 352, BA_CTRL_Y + 30, 124, 40, 1, COL_RULE);
        canvas.draw_text_centered(BA_CTRL_X + 352, BA_CTRL_Y + 30, 124, 40, 2, COL_INK_2, "REPLAY");

        // Info summary
        canvas.draw_text(
            BA_CTRL_X + 496,
            BA_CTRL_Y + 34,
            1,
            COL_INK_2,
            "BAD APPLE!! 30S  |  720X540 (3X)  |  STREAM",
        );
        let flash_info = format!(
            "FLASH: {} (450 KEYFRAMES @ 15 FPS)",
            fmt_bytes(BAD_APPLE_ASSET.va01.len())
        );
        canvas.draw_text(BA_CTRL_X + 496, BA_CTRL_Y + 52, 1, COL_MUTED, &flash_info);
    }

    // --- LIVE2D Mode Drawing ---

    fn draw_live2d_stage_panel(&self, canvas: &mut LandscapeCanvas<'_>) {
        let asset = self.rig_model.asset();
        canvas.fill_rect(
            L2D_PANEL_DIRTY_RECT.x as i32,
            L2D_PANEL_DIRTY_RECT.y as i32,
            L2D_PANEL_DIRTY_RECT.w as i32,
            L2D_PANEL_DIRTY_RECT.h as i32,
            COL_PAPER,
        );
        canvas.fill_rect(L2D_PANEL_X, L2D_PANEL_Y, L2D_PANEL_W, L2D_PANEL_H, COL_PAPER_2);
        canvas.stroke_rect(L2D_PANEL_X, L2D_PANEL_Y, L2D_PANEL_W, L2D_PANEL_H, 1, COL_RULE);
        canvas.corner_ticks(
            L2D_PANEL_X - 4,
            L2D_PANEL_Y - 4,
            L2D_PANEL_W + 8,
            L2D_PANEL_H + 8,
            12,
            COL_EMERALD,
        );

        canvas.draw_text(L2D_PANEL_X + 20, L2D_PANEL_Y + 16, 2, COL_INK, asset.label);
        canvas.draw_text_right(
            L2D_PANEL_X + L2D_PANEL_W - 20,
            L2D_PANEL_Y + 20,
            1,
            COL_EMERALD,
            "DRAG STAGE TO TRACK GAZE",
        );

        // Sunken 480x480 stage well
        canvas.fill_rect(
            L2D_STAGE_X - 2,
            L2D_STAGE_Y - 2,
            LIVE2D_DST_SIZE as i32 + 4,
            LIVE2D_DST_SIZE as i32 + 4,
            COL_PAPER_3,
        );
        canvas.stroke_rect(
            L2D_STAGE_X - 2,
            L2D_STAGE_Y - 2,
            LIVE2D_DST_SIZE as i32 + 4,
            LIVE2D_DST_SIZE as i32 + 4,
            1,
            COL_RULE,
        );

        // Bottom stage caption
        let desc = match self.rig_model {
            RigModel::SoraVector => "17-LAYER CEL-VECTOR + WARPGRID PHYSICS  |  ZERO-ALLOC EVAL",
            RigModel::AkaMesh => "76 ARTMESHES + 19 PHYSICS CHAINS  |  INOCHI2D CC-BY 4.0",
        };
        canvas.draw_text_centered(
            L2D_PANEL_X + 20,
            L2D_STAGE_Y + LIVE2D_DST_SIZE as i32 + 12,
            L2D_PANEL_W - 40,
            28,
            1,
            COL_MUTED,
            desc,
        );
    }

    fn draw_live2d_controls(&self, canvas: &mut LandscapeCanvas<'_>) {
        let asset = self.rig_model.asset();
        canvas.fill_rect(
            L2D_CTRL_DIRTY_RECT.x as i32,
            L2D_CTRL_DIRTY_RECT.y as i32,
            L2D_CTRL_DIRTY_RECT.w as i32,
            L2D_CTRL_DIRTY_RECT.h as i32,
            COL_PAPER,
        );
        canvas.fill_rect(L2D_CTRL_X, L2D_CTRL_Y, L2D_CTRL_W, L2D_CTRL_H, COL_PAPER_2);
        canvas.stroke_rect(L2D_CTRL_X, L2D_CTRL_Y, L2D_CTRL_W, L2D_CTRL_H, 1, COL_RULE);

        // Section 1: MODEL SWITCHER
        canvas.draw_text(L2D_BTN_X0, L2D_CTRL_Y + 16, 1, COL_MUTED, "CHARACTER MODEL");

        let sora_on = self.rig_model == RigModel::SoraVector;
        canvas.fill_rect(
            L2D_BTN_X0,
            L2D_MODEL_Y,
            L2D_BTN_W,
            L2D_BTN_H,
            if sora_on { COL_PAPER_3 } else { COL_PAPER },
        );
        canvas.stroke_rect(
            L2D_BTN_X0,
            L2D_MODEL_Y,
            L2D_BTN_W,
            L2D_BTN_H,
            if sora_on { 2 } else { 1 },
            if sora_on { COL_EMERALD } else { COL_RULE },
        );
        canvas.draw_text_centered(
            L2D_BTN_X0,
            L2D_MODEL_Y,
            L2D_BTN_W,
            L2D_BTN_H,
            2,
            if sora_on { COL_EMERALD } else { COL_INK_2 },
            "SORA (VEC)",
        );

        let aka_on = self.rig_model == RigModel::AkaMesh;
        canvas.fill_rect(
            L2D_BTN_X1,
            L2D_MODEL_Y,
            L2D_BTN_W,
            L2D_BTN_H,
            if aka_on { COL_PAPER_3 } else { COL_PAPER },
        );
        canvas.stroke_rect(
            L2D_BTN_X1,
            L2D_MODEL_Y,
            L2D_BTN_W,
            L2D_BTN_H,
            if aka_on { 2 } else { 1 },
            if aka_on { COL_SKY } else { COL_RULE },
        );
        canvas.draw_text_centered(
            L2D_BTN_X1,
            L2D_MODEL_Y,
            L2D_BTN_W,
            L2D_BTN_H,
            2,
            if aka_on { COL_SKY } else { COL_INK_2 },
            "AKA (MESH)",
        );

        // Section 2: EXPRESSIONS & ACTIONS
        canvas.draw_text(L2D_BTN_X0, L2D_CTRL_Y + 106, 1, COL_MUTED, "EXPRESSIONS & PHYSICS");

        let smiling = self
            .rig_runtime
            .as_ref()
            .is_some_and(|rt| rt.controllers.target_mouth > 0.3);
        canvas.fill_rect(
            L2D_BTN_X0,
            L2D_ACT_ROW0_Y,
            L2D_BTN_W,
            L2D_BTN_H,
            if smiling { COL_PAPER_3 } else { COL_PAPER },
        );
        canvas.stroke_rect(
            L2D_BTN_X0,
            L2D_ACT_ROW0_Y,
            L2D_BTN_W,
            L2D_BTN_H,
            if smiling { 2 } else { 1 },
            if smiling { COL_ACCENT } else { COL_RULE },
        );
        canvas.draw_text_centered(
            L2D_BTN_X0,
            L2D_ACT_ROW0_Y,
            L2D_BTN_W,
            L2D_BTN_H,
            2,
            if smiling { COL_ACCENT } else { COL_INK },
            if smiling { "SMILE: ON" } else { "SMILE" },
        );

        canvas.fill_rect(L2D_BTN_X1, L2D_ACT_ROW0_Y, L2D_BTN_W, L2D_BTN_H, COL_PAPER);
        canvas.stroke_rect(L2D_BTN_X1, L2D_ACT_ROW0_Y, L2D_BTN_W, L2D_BTN_H, 1, COL_RULE);
        canvas.draw_text_centered(L2D_BTN_X1, L2D_ACT_ROW0_Y, L2D_BTN_W, L2D_BTN_H, 2, COL_INK, "BLINK");

        canvas.fill_rect(L2D_BTN_X0, L2D_ACT_ROW1_Y, L2D_BTN_W, L2D_BTN_H, COL_PAPER);
        canvas.stroke_rect(L2D_BTN_X0, L2D_ACT_ROW1_Y, L2D_BTN_W, L2D_BTN_H, 1, COL_AMBER);
        canvas.draw_text_centered(
            L2D_BTN_X0,
            L2D_ACT_ROW1_Y,
            L2D_BTN_W,
            L2D_BTN_H,
            2,
            COL_AMBER,
            "BOUNCE",
        );

        canvas.fill_rect(L2D_BTN_X1, L2D_ACT_ROW1_Y, L2D_BTN_W, L2D_BTN_H, COL_PAPER);
        canvas.stroke_rect(L2D_BTN_X1, L2D_ACT_ROW1_Y, L2D_BTN_W, L2D_BTN_H, 1, COL_RULE);
        canvas.draw_text_centered(L2D_BTN_X1, L2D_ACT_ROW1_Y, L2D_BTN_W, L2D_BTN_H, 2, COL_INK_2, "RESET");

        // Section 3: MOUTH & PLAYBACK
        canvas.draw_text(L2D_BTN_X0, L2D_CTRL_Y + 266, 1, COL_MUTED, "MOUTH OPENNESS & PLAYBACK");
        canvas.fill_rect(L2D_BAR_X, L2D_BAR_Y, L2D_BAR_W, 14, COL_PAPER_3);
        canvas.stroke_rect(L2D_BAR_X, L2D_BAR_Y, L2D_BAR_W, 14, 1, COL_RULE);

        let play_bg = if self.playing { COL_EMERALD } else { COL_PAPER };
        let play_fg = if self.playing { COL_PAPER_3 } else { COL_INK };
        canvas.fill_rect(L2D_BTN_X0, L2D_PLAY_Y, L2D_BTN_W, 48, play_bg);
        canvas.stroke_rect(
            L2D_BTN_X0,
            L2D_PLAY_Y,
            L2D_BTN_W,
            48,
            1,
            if self.playing { COL_EMERALD } else { COL_RULE },
        );
        canvas.draw_text_centered(
            L2D_BTN_X0,
            L2D_PLAY_Y,
            L2D_BTN_W,
            48,
            2,
            play_fg,
            if self.playing { "PAUSE" } else { "PLAY" },
        );

        let speed_active = self.speed_idx != 1;
        canvas.fill_rect(L2D_BTN_X1, L2D_PLAY_Y, L2D_BTN_W, 48, COL_PAPER);
        canvas.stroke_rect(
            L2D_BTN_X1,
            L2D_PLAY_Y,
            L2D_BTN_W,
            48,
            if speed_active { 2 } else { 1 },
            if speed_active { COL_AMBER } else { COL_RULE },
        );
        canvas.draw_text_centered(
            L2D_BTN_X1,
            L2D_PLAY_Y,
            L2D_BTN_W,
            48,
            2,
            if speed_active { COL_AMBER } else { COL_INK_2 },
            SPEED_STEPS[self.speed_idx].1,
        );

        // Section 4: 2x2 Telemetry grid
        let ty = L2D_TELEM_Y;
        canvas.hline(L2D_CTRL_X + 20, ty, L2D_CTRL_W - 40, COL_RULE);
        canvas.hline(L2D_CTRL_X + 20, ty + 84, L2D_CTRL_W - 40, COL_RULE_2);
        canvas.vline(L2D_CTRL_X + L2D_CTRL_W / 2, ty + 8, 156, COL_RULE_2);

        canvas.draw_text(L2D_CTRL_X + 20, ty + 14, 1, COL_MUTED, "VA01 FLASH");
        let va_str = fmt_bytes(asset.va01.len());
        canvas.draw_text(L2D_CTRL_X + 20, ty + 34, 2, COL_INK, &va_str);

        canvas.draw_text(L2D_CTRL_X + L2D_CTRL_W / 2 + 16, ty + 14, 1, COL_MUTED, "RASTER TIME");

        canvas.draw_text(L2D_CTRL_X + 20, ty + 98, 1, COL_MUTED, "NATIVE 1:1 STAGE");
        let st_str = format!("{}X{} (1:1)", LIVE2D_DST_SIZE, LIVE2D_DST_SIZE);
        canvas.draw_text(L2D_CTRL_X + 20, ty + 118, 2, COL_INK, &st_str);

        canvas.draw_text(L2D_CTRL_X + L2D_CTRL_W / 2 + 16, ty + 98, 1, COL_MUTED, "ENGINE PATH");
        canvas.draw_text(
            L2D_CTRL_X + L2D_CTRL_W / 2 + 16,
            ty + 118,
            2,
            if sora_on { COL_EMERALD } else { COL_SKY },
            if sora_on { "ROUTE A VEC" } else { "ROUTE B MESH" },
        );
    }

    // --- Incremental Progress / Mouth Bar Delta ---

    fn draw_progress_bar_delta(
        &mut self,
        canvas: &mut LandscapeCanvas<'_>,
        fb_slot: usize,
    ) -> Option<LogicalRect> {
        let (bar_x, bar_y, bar_w, bar_h, fill_col, fill_w) = match self.tab {
            StudioTab::Kubai => {
                let max_fill = KUBAI_BAR_W - 4;
                let cycle = self.active_asset().cycle_ms.max(1);
                let fw = (((self.anim_time_ms as u64) * (max_fill as u64)) / (cycle as u64)) as i32;
                (KUBAI_BAR_X, KUBAI_BAR_Y, KUBAI_BAR_W, 8, COL_ACCENT, fw.clamp(0, max_fill))
            }
            StudioTab::BadApple => {
                let max_fill = BA_BAR_W - 4;
                let cycle = BAD_APPLE_ASSET.cycle_ms.max(1);
                let fw = (((self.anim_time_ms as u64) * (max_fill as u64)) / (cycle as u64)) as i32;
                (BA_BAR_X, BA_BAR_Y, BA_BAR_W, 8, COL_AMBER, fw.clamp(0, max_fill))
            }
            StudioTab::Live2d => {
                let max_fill = L2D_BAR_W - 4;
                let mouth = self
                    .rig_runtime
                    .as_ref()
                    .map_or(0.0, |rt| rt.controllers.target_mouth);
                let fw = ((mouth.clamp(0.0, 1.0) * max_fill as f32) as i32).clamp(0, max_fill);
                (L2D_BAR_X, L2D_BAR_Y, L2D_BAR_W, 10, COL_EMERALD, fw)
            }
        };

        let max_fill = bar_w - 4;
        let prev = self.prev_bar_fill[fb_slot];
        if prev == fill_w {
            return None;
        }
        self.prev_bar_fill[fb_slot] = fill_w;
        let inner_x = bar_x + 2;
        let inner_y = bar_y + 2;
        if prev < 0 {
            canvas.fill_rect(inner_x, inner_y, max_fill, bar_h, COL_PAPER_3);
            if fill_w > 0 {
                canvas.fill_rect(inner_x, inner_y, fill_w, bar_h, fill_col);
            }
            return Some(LogicalRect {
                x: inner_x as usize,
                y: inner_y as usize,
                w: max_fill as usize,
                h: bar_h as usize,
            });
        }
        if fill_w > prev {
            canvas.fill_rect(inner_x + prev, inner_y, fill_w - prev, bar_h, fill_col);
            Some(LogicalRect {
                x: (inner_x + prev) as usize,
                y: inner_y as usize,
                w: (fill_w - prev) as usize,
                h: bar_h as usize,
            })
        } else {
            canvas.fill_rect(inner_x + fill_w, inner_y, prev - fill_w, bar_h, COL_PAPER_3);
            Some(LogicalRect {
                x: (inner_x + fill_w) as usize,
                y: inner_y as usize,
                w: (prev - fill_w) as usize,
                h: bar_h as usize,
            })
        }
    }

    // --- Staggered Telemetry Readouts ---

    fn draw_all_telemetry_numbers(&self, canvas: &mut LandscapeCanvas<'_>) {
        for slot in 0..3 {
            self.draw_telemetry_slot(canvas, slot);
        }
    }

    fn draw_telemetry_slot(&self, canvas: &mut LandscapeCanvas<'_>, slot: u8) -> LogicalRect {
        match slot {
            0 => match self.tab {
                StudioTab::Kubai => {
                    canvas.fill_rect(
                        KUBAI_TIME_TEXT_RECT.x as i32,
                        KUBAI_TIME_TEXT_RECT.y as i32,
                        KUBAI_TIME_TEXT_RECT.w as i32,
                        KUBAI_TIME_TEXT_RECT.h as i32,
                        COL_PAPER_2,
                    );
                    let t_str = format!("{:>4} MS", self.shown_time_ms);
                    canvas.draw_text_right(
                        KUBAI_STAGE_X + KUBAI_STAGE_W - 20,
                        KUBAI_BAR_Y + 2,
                        1,
                        COL_INK_2,
                        &t_str,
                    );
                    KUBAI_TIME_TEXT_RECT
                }
                StudioTab::BadApple => {
                    canvas.fill_rect(
                        BA_TIME_TEXT_RECT.x as i32,
                        BA_TIME_TEXT_RECT.y as i32,
                        BA_TIME_TEXT_RECT.w as i32,
                        BA_TIME_TEXT_RECT.h as i32,
                        COL_PAPER_2,
                    );
                    let s = self.shown_time_ms / 1000;
                    let d = (self.shown_time_ms % 1000) / 100;
                    let t_str = format!("{:>2}.{}S / 30.0S", s, d);
                    canvas.draw_text_right(
                        BA_CTRL_X + BA_CTRL_W - 24,
                        BA_BAR_Y + 2,
                        1,
                        COL_INK_2,
                        &t_str,
                    );
                    BA_TIME_TEXT_RECT
                }
                StudioTab::Live2d => {
                    canvas.fill_rect(
                        L2D_MOUTH_TEXT_RECT.x as i32,
                        L2D_MOUTH_TEXT_RECT.y as i32,
                        L2D_MOUTH_TEXT_RECT.w as i32,
                        L2D_MOUTH_TEXT_RECT.h as i32,
                        COL_PAPER_2,
                    );
                    let pct = self
                        .rig_runtime
                        .as_ref()
                        .map_or(0, |rt| (rt.controllers.target_mouth * 100.0 + 0.5) as u32);
                    let t_str = format!("MOUTH {:>3}%", pct.min(100));
                    canvas.draw_text_right(
                        L2D_CTRL_X + L2D_CTRL_W - 20,
                        L2D_BAR_Y + 3,
                        1,
                        COL_INK_2,
                        &t_str,
                    );
                    L2D_MOUTH_TEXT_RECT
                }
            },
            1 => {
                canvas.fill_rect(
                    TOP_FPS_DIRTY_RECT.x as i32,
                    TOP_FPS_DIRTY_RECT.y as i32,
                    TOP_FPS_DIRTY_RECT.w as i32,
                    TOP_FPS_DIRTY_RECT.h as i32,
                    COL_PAPER_2,
                );
                let fps_str = format!(
                    "{}.{} FPS  {}.{} MS",
                    self.shown_fps_x10 / 10,
                    self.shown_fps_x10 % 10,
                    self.shown_raster_us / 1000,
                    (self.shown_raster_us % 1000) / 100
                );
                canvas.draw_text_right(LOG_W - 24, 36, 1, COL_SKY, &fps_str);
                TOP_FPS_DIRTY_RECT
            }
            _ => match self.tab {
                StudioTab::Kubai => {
                    let ty = KUBAI_STAGE_Y + 456;
                    canvas.fill_rect(
                        KUBAI_RASTER_CELL_RECT.x as i32,
                        KUBAI_RASTER_CELL_RECT.y as i32,
                        KUBAI_RASTER_CELL_RECT.w as i32,
                        KUBAI_RASTER_CELL_RECT.h as i32,
                        COL_PAPER_2,
                    );
                    let r_str = format!(
                        "{}.{:02} MS",
                        self.shown_raster_us / 1000,
                        (self.shown_raster_us % 1000) / 10
                    );
                    canvas.draw_text(
                        KUBAI_STAGE_X + KUBAI_STAGE_W / 2 + 16,
                        ty + 34,
                        2,
                        COL_SKY,
                        &r_str,
                    );
                    KUBAI_RASTER_CELL_RECT
                }
                StudioTab::BadApple => {
                    canvas.fill_rect(
                        BA_RASTER_TEXT_RECT.x as i32,
                        BA_RASTER_TEXT_RECT.y as i32,
                        BA_RASTER_TEXT_RECT.w as i32,
                        BA_RASTER_TEXT_RECT.h as i32,
                        COL_PAPER_2,
                    );
                    let r_str = format!(
                        "RASTER {}.{:02} MS",
                        self.shown_raster_us / 1000,
                        (self.shown_raster_us % 1000) / 10
                    );
                    canvas.draw_text_right(
                        BA_CTRL_X + BA_CTRL_W - 24,
                        BA_CTRL_Y + 42,
                        2,
                        COL_SKY,
                        &r_str,
                    );
                    BA_RASTER_TEXT_RECT
                }
                StudioTab::Live2d => {
                    canvas.fill_rect(
                        L2D_RASTER_CELL_RECT.x as i32,
                        L2D_RASTER_CELL_RECT.y as i32,
                        L2D_RASTER_CELL_RECT.w as i32,
                        L2D_RASTER_CELL_RECT.h as i32,
                        COL_PAPER_2,
                    );
                    let r_str = format!(
                        "{}.{:02} MS",
                        self.shown_raster_us / 1000,
                        (self.shown_raster_us % 1000) / 10
                    );
                    canvas.draw_text(
                        L2D_CTRL_X + L2D_CTRL_W / 2 + 16,
                        L2D_TELEM_Y + 34,
                        2,
                        COL_SKY,
                        &r_str,
                    );
                    L2D_RASTER_CELL_RECT
                }
            },
        }
    }
}

#[inline]
const fn card_origin(slot: usize) -> (i32, i32) {
    let col = (slot as i32) % GRID_COLS;
    let row = (slot as i32) / GRID_COLS;
    (
        GRID_X + col * (CARD_W + CARD_GAP_X),
        GRID_Y + row * (CARD_H + CARD_GAP_Y),
    )
}

#[inline]
const fn in_rect(px: i32, py: i32, x: i32, y: i32, w: i32, h: i32) -> bool {
    px >= x && px < x + w && py >= y && py < y + h
}

fn fmt_bytes(n: usize) -> alloc::string::String {
    if n >= 1024 * 1024 {
        format!("{}.{} MB", n / (1024 * 1024), ((n % (1024 * 1024)) * 10) / (1024 * 1024))
    } else if n >= 1024 {
        format!("{}.{} KB", n / 1024, ((n % 1024) * 10) / 1024)
    } else {
        format!("{n} B")
    }
}

const _: () = assert!(LOG_H == 720 && LOG_W == 1280);
