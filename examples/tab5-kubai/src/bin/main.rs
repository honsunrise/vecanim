#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![allow(
    renamed_and_removed_lints,
    reason = "nightly clippy renamed `large_stack_frames` to `large_unopt_stack_frames`; the old name works on both"
)]

extern crate alloc;

use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    main,
    time::{Duration, Instant},
};
use log::{info, warn};

use tab5_kubai::{
    bsp::{Tab5Board, Tab5Pins},
    ui::StudioState,
};
#[cfg(feature = "patched-dpi")]
use tab5_kubai::{canvas::PHYS_W, ui::LogicalRect};

esp_bootloader_esp_idf::esp_app_desc!();

const COMMIT_TIMEOUT: Duration = Duration::from_millis(100);
#[cfg(feature = "patched-dpi")]
const PHYS_STRIDE_BYTES: usize = PHYS_W * 2;

#[cfg(feature = "patched-dpi")]
#[inline]
fn flush_logical_rect(dpi: &esp_hal::mipi_dsi::dpi::DsiDpi<'_>, rect: LogicalRect) {
    let (row_start, row_end, x_byte_start, x_byte_len) = rect.to_phys_flush();
    dpi.flush_back_rect(row_start, row_end, PHYS_STRIDE_BYTES, x_byte_start, x_byte_len);
}

#[main]
fn main() -> ! {
    // Generated with esp-generate (2.1.0): -o esp32p4 -o unstable-hal -o alloc -o log -o esp-backtrace
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    esp_log::init_usb!(peripherals);
    // Allow USB-Serial-JTAG host monitor to attach after reset before logging bring-up steps.
    let wait_start = Instant::now();
    while wait_start.elapsed() < Duration::from_millis(1200) {}
    info!("vecanim Tab5 Kubai Motion Studio booting...");

    let mut board = Tab5Board::init(Tab5Pins {
        psram: peripherals.PSRAM,
        i2c0: peripherals.I2C0,
        sda: peripherals.GPIO31,
        scl: peripherals.GPIO32,
        backlight: peripherals.GPIO22,
        touch_int: peripherals.GPIO23,
        mipi_dsi: peripherals.MIPI_DSI,
        vdma_ch0: peripherals.VDMA_CH0,
    });

    let (mut studio, core1_scratch) = StudioState::new(board.board.name());
    let _core1_guard = tab5_kubai::worker::start_core1(peripherals.CPU_CTRL, core1_scratch);
    info!("ESP32-P4 dual-core band rasterizer active (Core 0 + Core 1)");

    let (tile_p, scratch_cells_p) = studio.debug_ptrs();
    info!(
        "UI ready ({} compiled Kubai VA01 icons) | tile={:p} scratch_cells={:p}",
        tab5_kubai::kubai_assets::KUBAI_ASSETS.len(),
        tile_p,
        scratch_cells_p,
    );

    // Quick boot-time mode verification benchmark (ending on SoraVector so Sora lands in HP SRAM).
    {
        use tab5_kubai::ui::{RigModel, StudioTab};
        let fb = board.dpi.framebuffer_mut();
        for (label, tab, model) in [
            ("Bad Apple 720x540", StudioTab::BadApple, None),
            ("Kubai Icon 128x128", StudioTab::Kubai, None),
            ("Aka  384x384 1:1", StudioTab::Live2d, Some(RigModel::AkaMesh)),
            ("Sora 384x384 1:1", StudioTab::Live2d, Some(RigModel::SoraVector)),
        ] {
            studio.switch_tab(tab);
            if let Some(m) = model {
                studio.set_rig_model(m);
            }
            // Warm frame (decodes asset & populates 1-time caches), then timed steady-state frame.
            studio.advance(16);
            let _ = studio.render_frame(fb, |f| {
                f();
                0
            });
            studio.advance(16);
            let _ = studio.render_frame(fb, |f| {
                let t0 = Instant::now();
                f();
                t0.elapsed().as_micros() as u32
            });
            let us = studio.last_raster_us;
            info!(
                "Bench {:<20}: raster {}.{:02} ms (~{}.{} FPS)",
                label,
                us / 1000,
                (us % 1000) / 10,
                10_000_000 / us.max(1) / 10,
                (10_000_000 / us.max(1)) % 10,
            );
        }
        studio.invalidate_all_fbs();
    }

    let mut last_frame = Instant::now();
    let mut last_touch = Instant::now();
    let mut fps_timer = Instant::now();
    let mut fps_frames: u32 = 0;
    #[cfg(feature = "patched-dpi")]
    let mut last_hw_frames: u32 = board.dpi.frames_done();

    loop {
        let now = Instant::now();
        let dt_ms = (now - last_frame).as_millis().min(500) as u32;
        last_frame = now;

        // Poll touch at ~50 Hz to keep response instant while minimizing I2C overhead.
        if (now - last_touch) >= Duration::from_millis(20) {
            last_touch = now;
            let (tap, hold, released) = board.poll_touch();
            if let Some((tx, ty)) = tap {
                info!("Touch tap at landscape ({}, {})", tx, ty);
                studio.handle_tap(tx, ty);
            }
            if let Some((hx, hy)) = hold {
                studio.handle_touch_hold(hx, hy);
            }
            if released {
                studio.handle_touch_release();
            }
        }

        studio.advance(dt_ms);

        // Wait until VDMA has moved off the next back buffer before writing into it.
        // On timeout, skip rendering & flipping this frame so active scanout memory is never overwritten.
        if board.dpi.wait_for_commit(COMMIT_TIMEOUT).is_err() {
            warn!("VDMA commit timeout (>100 ms); skipping frame to protect active scanout");
            continue;
        }

        let t_draw0 = Instant::now();
        let fb = board.dpi.framebuffer_mut();
        let flush = studio.render_frame(fb, |render_fn| {
            let t0 = Instant::now();
            render_fn();
            t0.elapsed().as_micros() as u32
        });
        let draw_us = t_draw0.elapsed().as_micros() as u32;

        let t_flush0 = Instant::now();
        #[cfg(feature = "patched-dpi")]
        {
            if flush.full_commit {
                board.dpi.commit();
            } else {
                for &rect in flush.as_slice() {
                    flush_logical_rect(&board.dpi, rect);
                }
                board.dpi.flip_only();
            }
        }
        #[cfg(not(feature = "patched-dpi"))]
        {
            let _ = flush;
            board.dpi.commit();
        }
        let flush_us = t_flush0.elapsed().as_micros() as u32;

        fps_frames += 1;
        let elapsed_ms = fps_timer.elapsed().as_millis() as u32;
        if elapsed_ms >= 1000 {
            studio.fps_x10 = (fps_frames * 10_000) / elapsed_ms.max(1);
            #[cfg(feature = "patched-dpi")]
            let hw_fps = {
                let hw_frames = board.dpi.frames_done();
                let delta = hw_frames.wrapping_sub(last_hw_frames);
                last_hw_frames = hw_frames;
                delta
            };
            #[cfg(not(feature = "patched-dpi"))]
            let hw_fps = 0u32;
            info!(
                "Live: {}.{} FPS (hw {} Hz) | raster {}.{:02} ms | ui {}.{:02} ms | fl {}.{:02} ms | {}",
                studio.fps_x10 / 10,
                studio.fps_x10 % 10,
                hw_fps,
                studio.last_raster_us / 1000,
                (studio.last_raster_us % 1000) / 10,
                draw_us.saturating_sub(studio.last_raster_us) / 1000,
                (draw_us.saturating_sub(studio.last_raster_us) % 1000) / 10,
                flush_us / 1000,
                (flush_us % 1000) / 10,
                studio.active_asset_id(),
            );
            fps_frames = 0;
            fps_timer = Instant::now();
        }
    }
}
