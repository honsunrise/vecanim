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
#![deny(clippy::large_stack_frames)]

use core::mem::MaybeUninit;
use core::panic::PanicInfo;
use esp_alloc::{HeapRegion, MemoryCapability};
use esp_hal::{
    clock::CpuClock,
    main,
    psram::Psram,
    system::{CpuControl, Stack},
    time::Instant,
};
use log::info;
use mosaico_demo::{
    bsp::{MosaicoBoard, MosaicoPins},
    ui::MosaicoUi,
    usb_console, worker,
};

extern crate alloc;

esp_bootloader_esp_idf::esp_app_desc!();

#[repr(C, align(16))]
struct HeapStorage(MaybeUninit<[u8; 256 * 1024]>);
static mut INTERNAL_HEAP: HeapStorage = HeapStorage(MaybeUninit::uninit());
static mut CORE1_STACK: Stack<49152> = Stack::new();

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    usb_console::print(format_args!("[PANIC] {info}\r\n"));
    usb_console::serve_from_panic()
}

#[allow(
    clippy::large_stack_frames,
    reason = "CO5300 QSPI transfer buffer and UI init live on Core 1 stack"
)]
#[main]
fn main() -> ! {
    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    usb_console::init_logger();

    // 1. Register 256 KB internal 320 MHz SRAM heap + 16 MB external PSRAM heap.
    unsafe {
        esp_alloc::HEAP.add_region(HeapRegion::new(
            core::ptr::addr_of_mut!(INTERNAL_HEAP).cast(),
            256 * 1024,
            MemoryCapability::Internal.into(),
        ));
    }

    // Pin Core 0's 240x40 band buffer and 2600-cell rasterizer scratch in internal SRAM first.
    worker::init_core0_scratch();

    let psram = Psram::new(peripherals.PSRAM, Default::default());
    let (psram_ptr, psram_bytes) = psram.raw_parts();
    if psram_bytes > 0 {
        unsafe {
            esp_alloc::HEAP.add_region(HeapRegion::new(
                psram_ptr,
                psram_bytes,
                MemoryCapability::External.into(),
            ));
        }
    }

    info!(
        "vecanim ESP-Mosaico (ESP32-S31) booting... PSRAM={} MB",
        psram_bytes / (1024 * 1024)
    );

    let pins = MosaicoPins {
        vcc_3v3: peripherals.GPIO60,
        spi3: peripherals.SPI3,
        dma_axi_ch0: peripherals.DMA_AXI_CH0,
        i2c0: peripherals.I2C0,
        gpio42: peripherals.GPIO42,
        gpio44: peripherals.GPIO44,
        lcd_cs: peripherals.GPIO50,
        lcd_d0: peripherals.GPIO36,
        lcd_d1: peripherals.GPIO51,
        lcd_d2: peripherals.GPIO35,
        lcd_d3: peripherals.GPIO9,
        #[cfg(not(feature = "board-v1-0"))]
        touch_sda: peripherals.GPIO56,
        #[cfg(not(feature = "board-v1-0"))]
        touch_scl: peripherals.GPIO3,
        #[cfg(feature = "board-v1-0")]
        touch_sda: peripherals.GPIO0,
        #[cfg(feature = "board-v1-0")]
        touch_scl: peripherals.GPIO1,
        ai_btn: peripherals.GPIO7,
    };

    // 2. Run display + vecanim render loop on Core 1 so Core 0 serves USB-HS CDC-ACM console
    //    (matching esp-dl-rs, where USB_HS interrupts are handled on Core 0).
    let mut cpu_ctrl = CpuControl::new(peripherals.CPU_CTRL);
    let _core1 = unsafe {
        cpu_ctrl.start_app_core(&mut *core::ptr::addr_of_mut!(CORE1_STACK), move || {
            // Wait 1.5s so Core 0 finishes USB-HS CDC enumeration before display power-on.
            let boot_wait = Instant::now();
            while boot_wait.elapsed() < esp_hal::time::Duration::from_millis(1500) {}

            info!("Core 1: initializing MosaicoBoard (VCC_3V3 + CO5300 + CST9220)...");
            let mut board = MosaicoBoard::init(pins);
            info!("Core 1: initializing MosaicoUi...");
            let mut ui = MosaicoUi::new();
            info!("UI ready: {} (CO5300 480x480)", ui.active_label());

            // Boot-time hardware benchmark across Rig, Zero-Alloc Stream, and Layered Kubai.
            for idx in [1usize, 2, 0] {
                while ui.active_scene_idx() != idx {
                    ui.next_scene();
                }
                // Warm frame (draws chrome once), then timed steady-state frame.
                ui.step_and_render(16, &mut board.display);
                let tb = Instant::now();
                ui.step_and_render(16, &mut board.display);
                let us = tb.elapsed().as_micros() as u32;
                let ceil_x10 = 10_000_000 / us.max(1);
                info!(
                    "Mosaico bench {:<12}: {}.{:02} ms (~{}.{} FPS)",
                    ui.active_label(),
                    us / 1000,
                    (us % 1000) / 10,
                    ceil_x10 / 10,
                    ceil_x10 % 10
                );
            }

            let mut prev = Instant::now();
            let mut last_touch_poll = prev;
            let mut stat_start = prev;
            let mut frame_count: u32 = 0;

            loop {
                let now = Instant::now();
                let dt_ms = (now - prev).as_millis().clamp(1, 100) as u32;
                prev = now;

                if board.ai_button.take_press() {
                    ui.next_scene();
                    info!("Scene -> {}", ui.active_label());
                }

                // Poll capacitive touch at 50 Hz (every 20 ms) so I2C doesn't tax high-FPS frames.
                if (now - last_touch_poll) >= esp_hal::time::Duration::from_millis(20) {
                    last_touch_poll = now;
                    let touch = board.touch.poll();
                    ui.handle_touch(touch);
                }

                let t0 = Instant::now();
                ui.step_and_render(dt_ms, &mut board.display);
                let raster_us = t0.elapsed().as_micros() as u32;

                frame_count = frame_count.saturating_add(1);
                let stat_elapsed_ms = stat_start.elapsed().as_millis() as u32;
                if stat_elapsed_ms >= 1000 {
                    let fps_x10 = (frame_count * 10_000) / stat_elapsed_ms.max(1);
                    ui.update_telemetry(fps_x10, raster_us);
                    info!(
                        "Mosaico live: {}.{} FPS | frame {}.{} ms | {}",
                        fps_x10 / 10,
                        fps_x10 % 10,
                        raster_us / 1000,
                        (raster_us % 1000) / 100,
                        ui.active_label()
                    );
                    frame_count = 0;
                    stat_start = Instant::now();
                }
            }
        })
    };

    // Keep PSRAM handle and Core 1 guard alive while Core 0 serves USB-HS CDC console.
    let _keep = (&psram, &_core1);
    usb_console::serve(peripherals.USB_HS)
}
