//! 480x480 Square AMOLED Vector Studio UI for ESP-Mosaico.

use alloc::{vec, vec::Vec};
use core::fmt::Write;
use vecanim::ir::IrNode;
use vecanim::{
    CompiledAsset, IrPayload, NodeOverride, PreparedVectorStrips, RenderOptions, RenderScratch,
    Rgb, compute_evaluated_fast_bounds, eval_asset_into,
};
use vecanim_rig::{
    EvaluatedRig, RigRuntime, VectorSceneScratch, eval_vector_scene_with_bounds,
};

use crate::{
    bsp::{Co5300Display, LCD_H, LCD_W, TouchPoint},
    font::{draw_text, rgb565, text_width},
    worker::{self, BAND_PIXELS},
};

const BG_PURE: u16 = rgb565(0, 0, 0);
const BG_PANEL: u16 = rgb565(18, 20, 24);
const BG_BTN: u16 = rgb565(26, 29, 36);
const BORDER: u16 = rgb565(56, 60, 70);
const INK: u16 = rgb565(242, 241, 236);
const MUTED: u16 = rgb565(140, 146, 158);
const ACCENT: u16 = rgb565(255, 107, 43);
const SKY: u16 = rgb565(56, 189, 248);

const HEADER_H: u16 = 52;
const STAGE_SIZE: u16 = 240;
const STAGE_X: u16 = (LCD_W - STAGE_SIZE) / 2; // 120 (4-pixel aligned)
const STAGE_Y: u16 = 78;
const FOOTER_Y: u16 = 356;
const FOOTER_H: u16 = LCD_H - FOOTER_Y; // 124

const TINTS: &[Option<[u8; 3]>] = &[
    None,
    Some([0xFF, 0x6B, 0x2B]),
    Some([0x38, 0xBD, 0xF8]),
    Some([0x34, 0xD3, 0x99]),
    Some([0xFB, 0xBF, 0x24]),
];

pub struct DemoScene {
    pub label: &'static str,
    pub kind_tag: &'static str,
    pub cycle_ms: u32,
    pub zero_alloc: bool,
    pub is_rig: bool,
    pub default_accent: [u8; 3],
    pub va01: &'static [u8],
}

pub const SCENES: &[DemoScene] = &[
    DemoScene {
        label: "SORA RIG",
        kind_tag: "VECTOR RIG",
        cycle_ms: 4000,
        zero_alloc: false,
        is_rig: true,
        default_accent: [0x38, 0xBD, 0xF8],
        va01: include_bytes!("../../assets/va/puppet_vector.va"),
    },
    DemoScene {
        label: "CLOUD SYNC",
        kind_tag: "ZERO-ALLOC",
        cycle_ms: 1050,
        zero_alloc: true,
        is_rig: false,
        default_accent: [0x34, 0xD3, 0x99],
        va01: include_bytes!("../../assets/va/line_cloud_sync.va"),
    },
    DemoScene {
        label: "FOLDER",
        kind_tag: "LAYERED",
        cycle_ms: 1440,
        zero_alloc: false,
        is_rig: false,
        default_accent: [0xFF, 0x6B, 0x2B],
        va01: include_bytes!("../../assets/va/layered_folder.va"),
    },
    DemoScene {
        label: "CLOUD SUN",
        kind_tag: "LAYERED",
        cycle_ms: 1440,
        zero_alloc: false,
        is_rig: false,
        default_accent: [0x60, 0xA5, 0xFA],
        va01: include_bytes!("../../assets/va/layered_cloud_sun.va"),
    },
    DemoScene {
        label: "BELL RING",
        kind_tag: "LAYERED",
        cycle_ms: 1440,
        zero_alloc: false,
        is_rig: false,
        default_accent: [0xF5, 0x9E, 0x0B],
        va01: include_bytes!("../../assets/va/layered_bell_ring.va"),
    },
    DemoScene {
        label: "FLAME",
        kind_tag: "ZERO-ALLOC",
        cycle_ms: 1600,
        zero_alloc: true,
        is_rig: false,
        default_accent: [0xF9, 0x73, 0x16],
        va01: include_bytes!("../../assets/va/duotone_flame.va"),
    },
    DemoScene {
        label: "COMPASS",
        kind_tag: "DUOTONE",
        cycle_ms: 1800,
        zero_alloc: false,
        is_rig: false,
        default_accent: [0x38, 0xBD, 0xF8],
        va01: include_bytes!("../../assets/va/duotone_compass.va"),
    },
    DemoScene {
        label: "BLUETOOTH",
        kind_tag: "ZERO-ALLOC",
        cycle_ms: 900,
        zero_alloc: true,
        is_rig: false,
        default_accent: [0x38, 0xBD, 0xF8],
        va01: include_bytes!("../../assets/va/line_bluetooth_searching.va"),
    },
];

struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStr<N> {
    const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> Write for StackStr<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() {
            if self.len < N {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

pub struct MosaicoUi {
    scene_idx: usize,
    tint_idx: usize,
    anim_ms: u32,
    fps_x10: u32,
    raster_us: u32,
    chrome_dirty: bool,
    header_dirty: bool,
    touch_down: bool,
    core1_tile: Vec<u16>,
    scratch: RenderScratch,
    overrides: Vec<NodeOverride<'static>>,
    eval_nodes: Vec<IrNode>,
    node_bounds: Vec<Option<[f32; 4]>>,
    vector_scene_scratch: VectorSceneScratch,
    prepared_strips: PreparedVectorStrips,
    decoded_idx: Option<usize>,
    decoded_asset: Option<CompiledAsset>,
    rig_runtime: Option<RigRuntime>,
    rig_eval: EvaluatedRig,
    stage_be_buf: Vec<u8>,
    band_buf: Vec<u16>,
}

impl MosaicoUi {
    pub fn new() -> Self {
        // Allocate hot rasterizer buffers and initial Sora rig FIRST so they land inside
        // 320 MHz zero-wait-state internal SRAM (256 KB region) before PSRAM buffers!
        let core1_tile = vec![BG_PURE; BAND_PIXELS];
        let scratch = RenderScratch::with_capacity(2600, 2, 4096);
        let overrides = vec![NodeOverride::default(); 64];
        let eval_nodes = Vec::with_capacity(32);
        let node_bounds = Vec::with_capacity(128);
        let vector_scene_scratch = VectorSceneScratch::new();
        let prepared_strips = PreparedVectorStrips::new();
        let mut rig_eval = EvaluatedRig::new();
        let initial_sora = CompiledAsset::decode(SCENES[0].va01).ok();
        let mut rig_runtime = None;
        if let Some(ref decoded) = initial_sora
            && let IrPayload::Rigged(ref rig) = decoded.payload
        {
            let rt = RigRuntime::new(rig);
            rt.eval_only(rig, &mut rig_eval);
            rig_runtime = Some(rt);
        }

        // Large QSPI output & chrome buffers spill cleanly into 16 MB PSRAM.
        let stage_be_buf = vec![0u8; (STAGE_SIZE as usize) * (STAGE_SIZE as usize) * 2];
        let band_buf = vec![BG_PURE; (LCD_W as usize) * (FOOTER_H as usize)];

        Self {
            scene_idx: 0, // Boot straight into Sora Vector Rig
            tint_idx: 0,
            anim_ms: 0,
            fps_x10: 600,
            raster_us: 0,
            chrome_dirty: true,
            header_dirty: true,
            touch_down: false,
            core1_tile,
            scratch,
            overrides,
            eval_nodes,
            node_bounds,
            vector_scene_scratch,
            prepared_strips,
            decoded_idx: Some(0),
            decoded_asset: initial_sora,
            rig_runtime,
            rig_eval,
            stage_be_buf,
            band_buf,
        }
    }

    pub fn active_label(&self) -> &'static str {
        SCENES[self.scene_idx].label
    }

    pub fn active_scene_idx(&self) -> usize {
        self.scene_idx
    }

    pub fn next_scene(&mut self) {
        self.scene_idx = (self.scene_idx + 1) % SCENES.len();
        self.anim_ms = 0;
        self.ensure_loaded();
        self.chrome_dirty = true;
        self.header_dirty = true;
    }

    pub fn prev_scene(&mut self) {
        self.scene_idx = (self.scene_idx + SCENES.len() - 1) % SCENES.len();
        self.anim_ms = 0;
        self.ensure_loaded();
        self.chrome_dirty = true;
        self.header_dirty = true;
    }

    pub fn toggle_sora(&mut self) {
        self.scene_idx = if self.scene_idx == 0 { 1 } else { 0 };
        self.anim_ms = 0;
        self.ensure_loaded();
        self.chrome_dirty = true;
        self.header_dirty = true;
    }

    pub fn cycle_tint(&mut self) {
        self.tint_idx = (self.tint_idx + 1) % TINTS.len();
        self.chrome_dirty = true;
    }

    pub fn handle_touch(&mut self, pt: Option<TouchPoint>) {
        let Some(p) = pt else {
            self.touch_down = false;
            return;
        };

        // Dragging on the stage steers Sora's gaze continuously.
        if SCENES[self.scene_idx].is_rig && p.y >= HEADER_H && p.y < FOOTER_Y {
            if let Some(rt) = self.rig_runtime.as_mut() {
                let nx = ((p.x as f32 / LCD_W as f32) * 2.0 - 1.0).clamp(-1.0, 1.0);
                let ny = (((p.y - HEADER_H) as f32 / (FOOTER_Y - HEADER_H) as f32) * 2.0 - 1.0)
                    .clamp(-1.0, 1.0);
                rt.controllers.set_gaze(nx, ny);
                if !self.touch_down {
                    let next_m = if rt.controllers.target_mouth > 0.3 { 0.0 } else { 0.85 };
                    rt.controllers.set_mouth(next_m);
                }
            }
            self.touch_down = true;
            return;
        }

        if self.touch_down {
            return;
        }
        self.touch_down = true;

        // Bottom 4-button touch deck (y >= 384)
        if p.y >= 384 {
            let col = (p.x / 120).min(3);
            match col {
                0 => self.prev_scene(),
                1 => self.next_scene(),
                2 => self.toggle_sora(),
                _ => self.cycle_tint(),
            }
        }
    }

    pub fn update_telemetry(&mut self, fps_x10: u32, raster_us: u32) {
        self.fps_x10 = fps_x10;
        self.raster_us = raster_us;
        self.header_dirty = true;
    }

    pub fn step_and_render(&mut self, dt_ms: u32, display: &mut Co5300Display<'_>) {
        let scene = &SCENES[self.scene_idx];
        self.anim_ms = self.anim_ms.wrapping_add(dt_ms);
        let cycle = scene.cycle_ms.max(1);
        let t_ms = self.anim_ms % cycle;

        if self.chrome_dirty {
            display.fill_rect(0, 0, LCD_W, LCD_H, BG_PURE);
            self.draw_footer(display);
            self.chrome_dirty = false;
            self.header_dirty = true;
        }
        if self.header_dirty {
            self.draw_header(display);
            self.header_dirty = false;
        }

        let tint = TINTS[self.tint_idx].unwrap_or(scene.default_accent);
        let color = Some(Rgb::new(tint[0], tint[1], tint[2]));

        if scene.is_rig {
            if let (Some(asset), Some(rt)) = (&self.decoded_asset, self.rig_runtime.as_mut())
                && let IrPayload::Rigged(ref rig) = asset.payload
            {
                let dt_secs = (dt_ms as f32 * 0.001).clamp(0.004, 0.05);
                rt.step_and_eval(rig, dt_secs, &mut self.rig_eval);
                if let Some((ev_scene, node_bounds)) = eval_vector_scene_with_bounds(
                    rig,
                    &self.rig_eval,
                    asset.view_box,
                    true,
                    &mut self.vector_scene_scratch,
                ) {
                    let vopts = RenderOptions {
                        color,
                        ..Default::default()
                    };
                    worker::render_parallel_vector_stage_dual_core(
                        asset,
                        &ev_scene,
                        Some(node_bounds),
                        BG_PURE,
                        vopts,
                        &mut self.stage_be_buf,
                        &mut self.prepared_strips,
                        &mut self.core1_tile,
                        &mut self.scratch,
                        &mut self.overrides,
                    );
                }
            }
        } else if scene.zero_alloc {
            worker::render_stream_stage_dual_core(
                scene.va01,
                BG_PURE,
                RenderOptions {
                    time_ms: Some(t_ms),
                    color,
                    ..Default::default()
                },
                &mut self.stage_be_buf,
                &mut self.core1_tile,
                &mut self.scratch,
                &mut self.overrides,
            );
        } else if let Some(asset) = &self.decoded_asset {
            let opts = RenderOptions {
                time_ms: Some(t_ms),
                color,
                ..Default::default()
            };
            if let Some(ev) = eval_asset_into(asset, opts, &mut self.eval_nodes) {
                compute_evaluated_fast_bounds(&ev, &mut self.node_bounds);
                worker::render_parallel_vector_stage_dual_core(
                    asset,
                    &ev,
                    Some(&self.node_bounds),
                    BG_PURE,
                    opts,
                    &mut self.stage_be_buf,
                    &mut self.prepared_strips,
                    &mut self.core1_tile,
                    &mut self.scratch,
                    &mut self.overrides,
                );
            }
        }

        display.blit_rgb565_be_rect(STAGE_X, STAGE_Y, STAGE_SIZE, STAGE_SIZE, &self.stage_be_buf);
    }

    fn ensure_loaded(&mut self) {
        if self.decoded_idx == Some(self.scene_idx) {
            return;
        }
        self.eval_nodes.clear();
        self.decoded_asset = None;
        self.rig_runtime = None;
        let scene = &SCENES[self.scene_idx];
        if !scene.zero_alloc {
            if let Ok(decoded) = CompiledAsset::decode(scene.va01) {
                if let IrPayload::Rigged(ref rig) = decoded.payload {
                    self.rig_runtime = Some(RigRuntime::new(rig));
                }
                self.decoded_asset = Some(decoded);
            }
        }
        self.decoded_idx = Some(self.scene_idx);
    }

    fn draw_header(&mut self, display: &mut Co5300Display<'_>) {
        let w = LCD_W as usize;
        let h = HEADER_H as usize;
        let buf = &mut self.band_buf[..w * h];
        buf.fill(BG_PANEL);
        for x in 0..w {
            buf[(h - 1) * w + x] = BORDER;
        }

        let scene = &SCENES[self.scene_idx];
        draw_text(buf, w, h, 16, 18, "VECANIM", ACCENT, 2);
        draw_text(buf, w, h, 114, 18, scene.label, INK, 2);

        let mut stat = StackStr::<28>::new();
        let _ = write!(
            stat,
            "{}.{}FPS {}.{}MS",
            self.fps_x10 / 10,
            self.fps_x10 % 10,
            self.raster_us / 1000,
            (self.raster_us % 1000) / 100
        );
        let sw = text_width(stat.as_str(), 1);
        draw_text(buf, w, h, w.saturating_sub(sw + 16), 22, stat.as_str(), SKY, 1);

        display.blit_rgb565_rect(0, 0, LCD_W, HEADER_H, buf);
    }

    fn draw_footer(&mut self, display: &mut Co5300Display<'_>) {
        let w = LCD_W as usize;
        let h = FOOTER_H as usize;
        let buf = &mut self.band_buf[..w * h];
        buf.fill(BG_PURE);

        let scene = &SCENES[self.scene_idx];
        let mut subtitle = StackStr::<40>::new();
        let _ = write!(
            subtitle,
            "{} | {} KB | AI BTN: NEXT",
            scene.kind_tag,
            (scene.va01.len() + 512) / 1024
        );
        let tw = text_width(subtitle.as_str(), 1);
        draw_text(buf, w, h, (w.saturating_sub(tw)) / 2, 10, subtitle.as_str(), MUTED, 1);

        let labels = ["PREV", "NEXT", "SORA", "TINT"];
        for (i, &label) in labels.iter().enumerate() {
            let bx = 12 + i * 116;
            let by = 36;
            let bw = 108;
            let bh = 68;
            let active = (i == 2 && scene.is_rig) || (i == 3 && self.tint_idx > 0);
            let border_col = if active { ACCENT } else { BORDER };

            for y in by..(by + bh) {
                for x in bx..(bx + bw) {
                    let is_edge = y == by || y == by + bh - 1 || x == bx || x == bx + bw - 1;
                    buf[y * w + x] = if is_edge { border_col } else { BG_BTN };
                }
            }
            let lw = text_width(label, 2);
            let tx = bx + (bw.saturating_sub(lw)) / 2;
            let ty = by + (bh.saturating_sub(14)) / 2;
            draw_text(
                buf,
                w,
                h,
                tx,
                ty,
                label,
                if active { ACCENT } else { INK },
                2,
            );
        }

        display.blit_rgb565_rect(0, FOOTER_Y, LCD_W, FOOTER_H, buf);
    }
}
