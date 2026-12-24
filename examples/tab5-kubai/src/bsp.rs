//! M5Stack Tab5 board support (ESP32-P4, PI4IOE5V6408 IO expander, auto-detected MIPI-DSI panel & touch).

use alloc::alloc::Layout;
use core::slice;

use esp_hal::{
    Blocking,
    clock::ll::{MipiDsiPhyPllRefclkConfig, MipiDsiPhyPllRefclkSclk},
    delay::Delay,
    gpio::{Level, Output, OutputConfig},
    i2c::master::{Config as I2cConfig, I2c},
    mipi_dsi::{
        Config as DsiConfig, DataLanes, MipiDsi,
        dpi::{ColorFormat, DpiClockSource, DpiConfig, DsiDpi, FrameTiming},
    },
    peripherals::{GPIO22, GPIO23, GPIO31, GPIO32, I2C0, MIPI_DSI, PSRAM, VDMA_CH0},
    psram,
    time::Rate,
};
use log::{info, warn};

use crate::canvas::{PHYS_H, PHYS_W, map_touch_to_landscape};
use crate::panel_cmds::{DsiCmd, ILI9881C_INIT, ST7121_INIT, ST7123_INIT};

const PI4IOE_ADDR_0: u8 = 0x43;
const PI4IO_REG_CHIP_RESET: u8 = 0x01;
const PI4IO_REG_IO_DIR: u8 = 0x03;
const PI4IO_REG_OUT_SET: u8 = 0x05;
const PI4IO_REG_OUT_H_IM: u8 = 0x07;
const PI4IO_REG_PULL_EN: u8 = 0x0B;
const PI4IO_REG_PULL_SEL: u8 = 0x0D;

const ST7123_TOUCH_ADDR: u8 = 0x55;
const GT911_ADDR_BACKUP: u8 = 0x14;
const GT911_ADDR_PRIMARY: u8 = 0x5D;

const FB_SIZE: usize = PHYS_W * PHYS_H * 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoardKind {
    Ili9881cGt911 { touch_addr: u8 },
    St7123,
    St7121,
}

impl BoardKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ili9881cGt911 { .. } => "TAB5 ILI9881C+GT911",
            Self::St7123 => "TAB5 ST7123 TDDI",
            Self::St7121 => "TAB5 ST7121 TDDI",
        }
    }
}

pub struct Tab5Board {
    pub board: BoardKind,
    pub dpi: DsiDpi<'static>,
    i2c: I2c<'static, Blocking>,
    _backlight: Output<'static>,
    _touch_int: Option<Output<'static>>,
    was_pressed: bool,
}

pub struct Tab5Pins {
    pub psram: PSRAM<'static>,
    pub i2c0: I2C0<'static>,
    pub sda: GPIO31<'static>,
    pub scl: GPIO32<'static>,
    pub backlight: GPIO22<'static>,
    pub touch_int: GPIO23<'static>,
    pub mipi_dsi: MIPI_DSI<'static>,
    pub vdma_ch0: VDMA_CH0<'static>,
}

impl Tab5Board {
    #[inline(never)]
    pub fn init(pins: Tab5Pins) -> Self {
        let delay = Delay::new();

        // Fast internal HP SRAM heap (204 KB, leaving ~24 KB for main stack + 16 KB Core 1 stack)
        // so Live2D dual-core strip buffers (48 KB), both cores' 3200-cell single-pass dense
        // buffers (102 KB), and ~34 KB of Sora's hot vector paths stay at 360 MHz SRAM speed.
        esp_alloc::heap_allocator!(size: 204 * 1024);

        // Initialize 32 MB Hex PSRAM with a timing preset that divides the active MPLL cleanly:
        // pre-v3 silicon uses 400 MHz MPLL (200 MHz PSRAM); v3.0+ uses 500 MHz MPLL (250 MHz PSRAM).
        let mut psram_cfg = psram::PsramConfig::default();
        #[cfg(esp32p4_rev_lt_v3)]
        {
            psram_cfg.timing = psram::PsramTimingParams::MHZ_200;
        }
        #[cfg(not(esp32p4_rev_lt_v3))]
        {
            psram_cfg.timing = psram::PsramTimingParams::MHZ_250;
        }
        let psram_dev = psram::Psram::new(pins.psram, psram_cfg);
        let (psram_start, psram_size) = psram_dev.raw_parts();
        assert!(
            psram_size > 0,
            "PSRAM init failed (0 bytes mapped; check MPLL / PSRAM timing divider)"
        );
        unsafe {
            esp_alloc::HEAP.add_region(esp_alloc::HeapRegion::new(
                psram_start,
                psram_size,
                esp_alloc::MemoryCapability::External.into(),
            ));
        }
        info!(
            "Heap ready: 204 KB internal SRAM + {} MB PSRAM ({} MHz Hex)",
            psram_size / (1024 * 1024),
            psram_cfg.timing.clock
        );

        // Keep backlight off during panel reset & DBI init so the panel never flashes white;
        // enabled right after DPI starts streaming dark background frames.
        let mut backlight = Output::new(pins.backlight, Level::Low, OutputConfig::default());

        // I2C0 on GPIO31 (SDA) / GPIO32 (SCL) @ 400 kHz.
        let mut i2c = I2c::new(
            pins.i2c0,
            I2cConfig::default().with_frequency(Rate::from_khz(400)),
        )
        .expect("I2C0 init failed")
        .with_sda(pins.sda)
        .with_scl(pins.scl);

        // Power up LCD & Touch via PI4IOE5V6408 IO expander @ 0x43.
        init_pi4ioe_lcd_touch(&mut i2c, &delay);

        // Allow touch & panel controllers to come out of reset.
        delay.delay_millis(500);

        let board = detect_board(&mut i2c);
        info!("Detected board: {}", board.name());

        // For rev 1 (GT911), hold GPIO23 low so external pull-up does not block touch.
        let touch_int = match board {
            BoardKind::Ili9881cGt911 { .. } => {
                Some(Output::new(pins.touch_int, Level::Low, OutputConfig::default()))
            }
            _ => None,
        };

        let (lane_mbps, pixel_clk_mhz, timing, cmds): (f32, f32, FrameTiming, &[DsiCmd]) =
            match board {
                BoardKind::Ili9881cGt911 { .. } => (
                    1000.0,
                    60.0,
                    FrameTiming {
                        h_active: PHYS_W as u32,
                        hsw: 40,
                        hbp: 140,
                        hfp: 40,
                        v_active: PHYS_H as u32,
                        vsw: 4,
                        vbp: 20,
                        vfp: 20,
                    },
                    ILI9881C_INIT,
                ),
                BoardKind::St7123 => (
                    965.0,
                    80.0,
                    FrameTiming {
                        h_active: PHYS_W as u32,
                        hsw: 2,
                        hbp: 40,
                        hfp: 40,
                        v_active: PHYS_H as u32,
                        vsw: 2,
                        vbp: 8,
                        vfp: 220,
                    },
                    ST7123_INIT,
                ),
                BoardKind::St7121 => (
                    965.0,
                    80.0,
                    FrameTiming {
                        h_active: PHYS_W as u32,
                        hsw: 2,
                        hbp: 40,
                        hfp: 40,
                        v_active: PHYS_H as u32,
                        vsw: 20,
                        vbp: 24,
                        vfp: 200,
                    },
                    ST7121_INIT,
                ),
            };

        let mut bus = MipiDsi::new(
            pins.mipi_dsi,
            pins.vdma_ch0,
            DsiConfig::default()
                .with_num_data_lanes(DataLanes::_2)
                .with_lane_bit_rate_mbps(lane_mbps)
                .with_phy_pll_refclk(MipiDsiPhyPllRefclkConfig::new(
                    MipiDsiPhyPllRefclkSclk::Xtal,
                    0,
                ))
                .with_force_clock_lane_hs(false),
        )
        .expect("MIPI-DSI bus init failed");
        info!("MIPI-DSI bus up ({} Mbps x 2 lanes)", lane_mbps as u32);

        // Keep clock lane in LP mode while sending DBI panel init commands (matches ESP-IDF
        // esp_lcd_new_dsi_bus), then switch back to auto HS right before starting DPI video mode.
        let host = esp_hal::peripherals::MIPI_DSI_HOST::regs();
        host.lpclk_ctrl().modify(|_, w| {
            w.auto_clklane_ctrl().clear_bit();
            w.phy_txrequestclkhs().clear_bit()
        });

        {
            let mut dbi = bus.dbi(0);
            match board {
                BoardKind::Ili9881cGt911 { .. } => {
                    // Page 1 -> 2-lane config -> Page 0 -> SLPOUT -> MADCTL + RGB565 -> vendor cmds -> DISPON
                    let _ = dbi.write_cmd(0xFF, &[0x98, 0x81, 0x01]);
                    let _ = dbi.write_cmd(0xB7, &[0x03]);
                    let _ = dbi.write_cmd(0xFF, &[0x98, 0x81, 0x00]);
                    let _ = dbi.write_cmd(0x11, &[]);
                    delay.delay_millis(120);
                    let _ = dbi.write_cmd(0x36, &[0x00]);
                    let _ = dbi.write_cmd(0x3A, &[0x55]);
                    for c in cmds {
                        let _ = dbi.write_cmd(c.cmd, c.data);
                        if c.delay_ms > 0 {
                            delay.delay_millis(c.delay_ms);
                        }
                    }
                    let _ = dbi.write_cmd(0xFF, &[0x98, 0x81, 0x00]);
                    let _ = dbi.write_cmd(0x29, &[]);
                    delay.delay_millis(20);
                }
                BoardKind::St7123 | BoardKind::St7121 => {
                    // Matches esp_lcd_st7123: SWRESET (120 ms) -> vendor init cmds (each + 5 ms)
                    // -> INVOFF -> MADCTL -> DISPON.
                    let _ = dbi.write_cmd(0x01, &[]);
                    delay.delay_millis(120);
                    for c in cmds {
                        let _ = dbi.write_cmd(c.cmd, c.data);
                        if c.delay_ms > 0 {
                            delay.delay_millis(c.delay_ms);
                        }
                        delay.delay_millis(5);
                    }
                    let _ = dbi.write_cmd(0x20, &[]); // INVOFF
                    delay.delay_millis(5);
                    let _ = dbi.write_cmd(0x36, &[0x00]); // MADCTL (RGB, no mirror)
                    delay.delay_millis(5);
                    let _ = dbi.write_cmd(0x29, &[]); // DISPON
                    delay.delay_millis(20);
                }
            }
        }
        let dbi_st0 = host.int_st0().read().bits();
        let dbi_st1 = host.int_st1().read().bits();
        info!(
            "Panel DBI init complete (host int_st0={:#010x} int_st1={:#010x})",
            dbi_st0, dbi_st1
        );

        // Keep clock lane continuously in HS mode for rock-steady DPI video sync
        // (avoids HS<->LP clock lane resync flicker on ST7121).
        host.lpclk_ctrl().modify(|_, w| {
            w.auto_clklane_ctrl().clear_bit();
            w.phy_txrequestclkhs().set_bit()
        });

        let fb1 = alloc_psram_fb();
        let fb2 = alloc_psram_fb();
        let fb3 = alloc_psram_fb();
        // Pre-fill all three framebuffers with dark paper background so startup has no flash.
        let bg_bytes = crate::canvas::rgb565(0x11, 0x12, 0x14).to_le_bytes();
        for fb in [&mut *fb1, &mut *fb2, &mut *fb3] {
            for chunk in fb.chunks_exact_mut(2) {
                chunk.copy_from_slice(&bg_bytes);
            }
        }
        info!(
            "Allocated PSRAM FBs: fb1={:p}, fb2={:p}, fb3={:p} ({} bytes each)",
            fb1.as_ptr(),
            fb2.as_ptr(),
            fb3.as_ptr(),
            FB_SIZE
        );
        let fbs: [&'static mut [u8]; 3] = [fb1, fb2, fb3];

        let dpi_cfg = DpiConfig {
            virtual_channel: 0,
            pixel_clock_mhz: pixel_clk_mhz,
            dpi_clk_src: DpiClockSource::PllF240m,
            in_color_format: ColorFormat::Rgb565,
            out_color_format: ColorFormat::Rgb565,
            timing,
        };
        let dpi = bus.dpi(dpi_cfg, &fbs).expect("MIPI-DSI DPI start failed");
        // Let 2 dark background frames scan out before enabling the backlight (eliminates white flash).
        delay.delay_millis(40);
        backlight.set_high();
        info!("Backlight enabled on GPIO22");
        if matches!(board, BoardKind::St7121 | BoardKind::St7123) {
            log_st7123_touch_info(&mut i2c);
        }

        Self {
            board,
            dpi,
            i2c,
            _backlight: backlight,
            _touch_int: touch_int,
            was_pressed: false,
        }
    }

    /// Returns `(rising_edge_tap, active_touch_pos, released)` in logical 1280x720 landscape coordinates.
    pub fn poll_touch(&mut self) -> (Option<(i32, i32)>, Option<(i32, i32)>, bool) {
        let sample = match self.board {
            BoardKind::Ili9881cGt911 { touch_addr } => read_gt911(&mut self.i2c, touch_addr),
            BoardKind::St7123 | BoardKind::St7121 => read_st7123(&mut self.i2c),
        };
        match sample {
            TouchSample::Pressed(x, y) => {
                let tap = if !self.was_pressed { Some((x, y)) } else { None };
                self.was_pressed = true;
                (tap, Some((x, y)), false)
            }
            TouchSample::Released => {
                let released = self.was_pressed;
                self.was_pressed = false;
                (None, None, released)
            }
            TouchSample::NoUpdate => (None, None, false),
        }
    }

    /// Returns a newly pressed touch point in logical 1280x720 landscape coordinates (rising edge).
    pub fn poll_tap(&mut self) -> Option<(i32, i32)> {
        self.poll_touch().0
    }
}

fn alloc_psram_fb() -> &'static mut [u8] {
    let layout = Layout::from_size_align(FB_SIZE, 64).expect("fb layout");
    let ptr = unsafe {
        esp_alloc::HEAP.alloc_caps(esp_alloc::MemoryCapability::External.into(), layout)
    };
    assert!(!ptr.is_null(), "PSRAM framebuffer allocation failed");
    unsafe {
        ptr.write_bytes(0, FB_SIZE);
        slice::from_raw_parts_mut(ptr, FB_SIZE)
    }
}

fn init_pi4ioe_lcd_touch(i2c: &mut I2c<'_, Blocking>, delay: &Delay) {
    // Reset PI4IOE5V6408 @ 0x43
    if let Err(e) = i2c.write(PI4IOE_ADDR_0, &[PI4IO_REG_CHIP_RESET, 0xFF]) {
        warn!("PI4IOE5V6408 reset write failed: {:?}", e);
        return;
    }
    delay.delay_millis(10);
    let mut dummy = [0u8; 1];
    let _ = i2c.write_read(PI4IOE_ADDR_0, &[PI4IO_REG_CHIP_RESET], &mut dummy);

    // Pulse P4 (BSP_LCD_EN / LCD_RST) low briefly to cleanly reset the panel from any prior state.
    let _ = i2c.write(PI4IOE_ADDR_0, &[PI4IO_REG_OUT_SET, 0x00]);
    let _ = i2c.write(PI4IOE_ADDR_0, &[PI4IO_REG_IO_DIR, (1 << 4) | (1 << 5)]);
    let _ = i2c.write(PI4IOE_ADDR_0, &[PI4IO_REG_OUT_H_IM, !((1 << 4) | (1 << 5))]);
    delay.delay_millis(20);

    // P4 (BSP_LCD_EN): input + open-drain + pull-up (matches esp-bsp bsp_feature_enable)
    // P5 (BSP_TOUCH_EN): output + push-pull + high
    let _ = i2c.write(PI4IOE_ADDR_0, &[PI4IO_REG_PULL_SEL, 1 << 4]);
    let _ = i2c.write(PI4IOE_ADDR_0, &[PI4IO_REG_PULL_EN, 1 << 4]);
    let _ = i2c.write(PI4IOE_ADDR_0, &[PI4IO_REG_OUT_SET, 1 << 5]);
    let _ = i2c.write(PI4IOE_ADDR_0, &[PI4IO_REG_IO_DIR, 1 << 5]);
    let _ = i2c.write(PI4IOE_ADDR_0, &[PI4IO_REG_OUT_H_IM, !(1 << 5)]);
    delay.delay_millis(10);
    let mut in_sta = [0u8; 1];
    let _ = i2c.write_read(PI4IOE_ADDR_0, &[0x0F], &mut in_sta);
    info!("PI4IOE5V6408 LCD + Touch power enabled (IN_STA={:#04x})", in_sta[0]);
}

fn detect_board(i2c: &mut I2c<'_, Blocking>) -> BoardKind {
    // 1) Check ST712x TDDI @ 0x55
    let mut fw = [0u8; 1];
    if i2c
        .write_read(ST7123_TOUCH_ADDR, &[0x00, 0x00], &mut fw)
        .is_ok()
    {
        info!("I2C 0x55 responded with ST712x FW version {}", fw[0]);
        if fw[0] == 1 {
            return BoardKind::St7121;
        }
        return BoardKind::St7123;
    }

    // 2) Check GT911 @ 0x14 (Tab5 default) or 0x5D
    let mut prod = [0u8; 4];
    if i2c
        .write_read(GT911_ADDR_BACKUP, &[0x81, 0x40], &mut prod)
        .is_ok()
    {
        info!("I2C 0x14 GT911 detected");
        return BoardKind::Ili9881cGt911 {
            touch_addr: GT911_ADDR_BACKUP,
        };
    }
    if i2c
        .write_read(GT911_ADDR_PRIMARY, &[0x81, 0x40], &mut prod)
        .is_ok()
    {
        info!("I2C 0x5D GT911 detected");
        return BoardKind::Ili9881cGt911 {
            touch_addr: GT911_ADDR_PRIMARY,
        };
    }

    warn!("No touch controller acknowledged on I2C; defaulting to ILI9881C");
    BoardKind::Ili9881cGt911 {
        touch_addr: GT911_ADDR_BACKUP,
    }
}

#[derive(Clone, Copy, Debug)]
enum TouchSample {
    Pressed(i32, i32),
    Released,
    NoUpdate,
}

fn read_gt911(i2c: &mut I2c<'_, Blocking>, addr: u8) -> TouchSample {
    let mut status = [0u8; 1];
    if i2c.write_read(addr, &[0x81, 0x4E], &mut status).is_err() {
        return TouchSample::NoUpdate;
    }
    let ready = (status[0] & 0x80) != 0;
    let count = status[0] & 0x0F;
    if !ready {
        return TouchSample::NoUpdate;
    }
    let result = if count > 0 {
        let mut buf = [0u8; 8];
        if i2c.write_read(addr, &[0x81, 0x4F], &mut buf).is_ok() {
            let px = u16::from_le_bytes([buf[1], buf[2]]);
            let py = u16::from_le_bytes([buf[3], buf[4]]);
            let (lx, ly) = map_touch_to_landscape(px, py);
            TouchSample::Pressed(lx, ly)
        } else {
            TouchSample::NoUpdate
        }
    } else {
        TouchSample::Released
    };
    let _ = i2c.write(addr, &[0x81, 0x4E, 0x00]);
    result
}

fn log_st7123_touch_info(i2c: &mut I2c<'_, Blocking>) {
    let mut ver = [0u8; 1];
    let mut cfg = [0u8; 5]; // 0x0005..=0x0009: max_x_h, max_x_l, max_y_h, max_y_l, max_touches
    let mut adv = [0u8; 1];
    let ok_v = i2c.write_read(ST7123_TOUCH_ADDR, &[0x00, 0x00], &mut ver).is_ok();
    let ok_c = i2c.write_read(ST7123_TOUCH_ADDR, &[0x00, 0x05], &mut cfg).is_ok();
    let ok_a = i2c.write_read(ST7123_TOUCH_ADDR, &[0x00, 0x10], &mut adv).is_ok();
    let max_x = u16::from_be_bytes([cfg[0], cfg[1]]);
    let max_y = u16::from_be_bytes([cfg[2], cfg[3]]);
    info!(
        "ST712x touch post-init: ok=({},{},{}) fw={} max={}x{} max_touches={} adv={:#04x}",
        ok_v, ok_c, ok_a, ver[0], max_x, max_y, cfg[4], adv[0]
    );
}

fn read_st7123(i2c: &mut I2c<'_, Blocking>) -> TouchSample {
    let mut adv = [0u8; 1];
    if i2c.write_read(ST7123_TOUCH_ADDR, &[0x00, 0x10], &mut adv).is_err() {
        return TouchSample::NoUpdate;
    }
    // bit 3 = with_coord
    if (adv[0] & 0x08) == 0 {
        return TouchSample::Released;
    }
    let mut max_touches = [0u8; 1];
    let count = if i2c
        .write_read(ST7123_TOUCH_ADDR, &[0x00, 0x09], &mut max_touches)
        .is_ok()
    {
        (max_touches[0] as usize).clamp(1, 10)
    } else {
        5
    };
    let mut reports = [0u8; 70];
    let byte_len = count * 7;
    if i2c
        .write_read(ST7123_TOUCH_ADDR, &[0x00, 0x14], &mut reports[..byte_len])
        .is_err()
    {
        return TouchSample::NoUpdate;
    }
    for slot in reports[..byte_len].chunks_exact(7) {
        // bit 7 of byte 0 = valid
        if (slot[0] & 0x80) != 0 {
            let px = (((slot[0] & 0x3F) as u16) << 8) | (slot[1] as u16);
            let py = ((slot[2] as u16) << 8) | (slot[3] as u16);
            let (lx, ly) = map_touch_to_landscape(px, py);
            return TouchSample::Pressed(lx, ly);
        }
    }
    TouchSample::Released
}
