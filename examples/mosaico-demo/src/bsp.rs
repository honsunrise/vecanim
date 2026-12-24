//! ESP-Mosaico (ESP32-S31) Board Support Package:
//! - VCC_3V3 power rail (GPIO60, active-low)
//! - CO5300 480x480 QSPI AMOLED driver over SPI3 (40 MHz)
//! - CST9220 capacitive touch controller over I2C0 (0x5A)
//! - Onboard AI button (GPIO7, active-low)

use esp_hal::{
    Blocking,
    dma_rx_buffer, dma_tx_buffer,
    gpio::{Input, InputConfig, Level, Output, OutputConfig, Pull},
    i2c::master::{Config as I2cConfig, I2c},
    peripherals::{
        DMA_AXI_CH0, GPIO7, GPIO9, GPIO35, GPIO36, GPIO42, GPIO44, GPIO50, GPIO51, GPIO60, I2C0,
        SPI3,
    },
    spi::{
        Mode as SpiMode,
        master::{Address, Command, Config as SpiConfig, DataMode, Spi, SpiDma},
    },
    time::{Duration, Instant, Rate},
};
#[cfg(feature = "board-v1-0")]
use esp_hal::peripherals::{GPIO0, GPIO1};
#[cfg(not(feature = "board-v1-0"))]
use esp_hal::peripherals::{GPIO3, GPIO56};
use log::info;

pub const LCD_W: u16 = 480;
pub const LCD_H: u16 = 480;

const CST9220_ADDR: u8 = 0x5A;
const QSPI_CHUNK_PIXELS: usize = 1024;
/// Max bytes per AXI GDMA QSPI burst (`28,800 bytes = 230,400 bits <= 262,143-bit` hardware reg & `32,736` DMA limit).
const QSPI_DIRECT_CHUNK_BYTES: usize = 240 * 60 * 2;

pub struct MosaicoPins<'d> {
    pub vcc_3v3: GPIO60<'d>,
    pub spi3: SPI3<'d>,
    pub dma_axi_ch0: DMA_AXI_CH0<'d>,
    pub i2c0: I2C0<'d>,
    pub gpio42: GPIO42<'d>,
    pub gpio44: GPIO44<'d>,
    pub lcd_cs: GPIO50<'d>,
    pub lcd_d0: GPIO36<'d>,
    pub lcd_d1: GPIO51<'d>,
    pub lcd_d2: GPIO35<'d>,
    pub lcd_d3: GPIO9<'d>,
    #[cfg(not(feature = "board-v1-0"))]
    pub touch_sda: GPIO56<'d>,
    #[cfg(not(feature = "board-v1-0"))]
    pub touch_scl: GPIO3<'d>,
    #[cfg(feature = "board-v1-0")]
    pub touch_sda: GPIO0<'d>,
    #[cfg(feature = "board-v1-0")]
    pub touch_scl: GPIO1<'d>,
    pub ai_btn: GPIO7<'d>,
}

pub struct Co5300Display<'d> {
    spi: SpiDma<'d, Blocking>,
    _rst: Output<'d>,
    _vcc_3v3: Output<'d>,
    tx_buf: [u8; QSPI_CHUNK_PIXELS * 2],
}

pub struct Cst9220Touch<'d> {
    i2c: I2c<'d, Blocking>,
}

pub struct AiButton<'d> {
    pin: Input<'d>,
    was_pressed: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct TouchPoint {
    pub x: u16,
    pub y: u16,
}

pub struct MosaicoBoard<'d> {
    pub display: Co5300Display<'d>,
    pub touch: Cst9220Touch<'d>,
    pub ai_button: AiButton<'d>,
}

fn delay_ms(ms: u64) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(ms) {}
}

fn delay_us(us: u64) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_micros(us) {}
}

impl<'d> MosaicoBoard<'d> {
    pub fn init(p: MosaicoPins<'d>) -> Self {
        // 1. Soft-start VCC_3V3 rail (GPIO60, active-low) to bound inrush current on the high-side FET.
        let mut vcc_3v3 = Output::new(p.vcc_3v3, Level::High, OutputConfig::default());
        for step in 1..=20u64 {
            for _ in 0..8 {
                vcc_3v3.set_low();
                delay_us(step * 2);
                vcc_3v3.set_high();
                delay_us((20 - step) * 2);
            }
        }
        vcc_3v3.set_low();
        delay_ms(40);

        let dma_rx_buf = dma_rx_buffer!(64).expect("init SPI3 DMA RX buf");
        let dma_tx_buf = dma_tx_buffer!(QSPI_DIRECT_CHUNK_BYTES).expect("init SPI3 DMA TX buf");

        // 2. Pin mapping for V1.2 (default) vs V1.0 (`--features board-v1-0`).
        #[cfg(not(feature = "board-v1-0"))]
        let (mut lcd_rst, spi, i2c) = {
            let rst = Output::new(p.gpio44, Level::High, OutputConfig::default());
            let spi = Spi::new(
                p.spi3,
                SpiConfig::default()
                    .with_frequency(Rate::from_mhz(40))
                    .with_mode(SpiMode::_0),
            )
            .expect("init SPI3 for CO5300")
            .with_sck(p.gpio42)
            .with_cs(p.lcd_cs)
            .with_sio0(p.lcd_d0)
            .with_sio1(p.lcd_d1)
            .with_sio2(p.lcd_d2)
            .with_sio3(p.lcd_d3)
            .with_dma(p.dma_axi_ch0)
            .with_buffers(dma_rx_buf, dma_tx_buf);
            let i2c = I2c::new(
                p.i2c0,
                I2cConfig::default().with_frequency(Rate::from_khz(400)),
            )
            .expect("init I2C0 for CST9220")
            .with_sda(p.touch_sda)
            .with_scl(p.touch_scl);
            (rst, spi, i2c)
        };

        #[cfg(feature = "board-v1-0")]
        let (mut lcd_rst, spi, i2c) = {
            let rst = Output::new(p.gpio42, Level::High, OutputConfig::default());
            let spi = Spi::new(
                p.spi3,
                SpiConfig::default()
                    .with_frequency(Rate::from_mhz(40))
                    .with_mode(SpiMode::_0),
            )
            .expect("init SPI3 for CO5300")
            .with_sck(p.gpio44)
            .with_cs(p.lcd_cs)
            .with_sio0(p.lcd_d0)
            .with_sio1(p.lcd_d1)
            .with_sio2(p.lcd_d2)
            .with_sio3(p.lcd_d3)
            .with_dma(p.dma_axi_ch0)
            .with_buffers(dma_rx_buf, dma_tx_buf);
            let i2c = I2c::new(
                p.i2c0,
                I2cConfig::default().with_frequency(Rate::from_khz(400)),
            )
            .expect("init I2C0 for CST9220")
            .with_sda(p.touch_sda)
            .with_scl(p.touch_scl);
            (rst, spi, i2c)
        };

        // 3. Hardware reset pulse for CO5300 AMOLED panel.
        lcd_rst.set_low();
        delay_ms(20);
        lcd_rst.set_high();
        delay_ms(120);

        let mut display = Co5300Display {
            spi,
            _rst: lcd_rst,
            _vcc_3v3: vcc_3v3,
            tx_buf: [0u8; QSPI_CHUNK_PIXELS * 2],
        };
        display.init_panel();

        let ai_button = AiButton {
            pin: Input::new(p.ai_btn, InputConfig::default().with_pull(Pull::Up)),
            was_pressed: false,
        };

        let mut touch = Cst9220Touch { i2c };
        let mut probe_buf = [0u8; 2];
        let touch_ack = touch
            .i2c
            .write_read(CST9220_ADDR, &[0xD0, 0x00], &mut probe_buf)
            .is_ok();
        info!(
            "ESP-Mosaico board ready: CO5300 480x480 QSPI (40 MHz) | CST9220(0x5A) ack={}",
            touch_ack
        );
        Self {
            display,
            touch,
            ai_button,
        }
    }
}

impl Co5300Display<'_> {
    fn write_cmd(&mut self, cmd: u8, params: &[u8]) {
        let _ = self.spi.half_duplex_write(
            DataMode::Single,
            Command::_8Bit(0x02, DataMode::Single),
            Address::_24Bit((cmd as u32) << 8, DataMode::Single),
            0,
            params,
        );
    }

    /// Official ESP-Mosaico CO5300 vendor initialization sequence (`esp-mosaico-bsp/onboard/display.c`).
    fn init_panel(&mut self) {
        self.write_cmd(0x11, &[]);
        delay_ms(600);
        self.write_cmd(0xFE, &[0x20]);
        self.write_cmd(0x19, &[0x10]);
        self.write_cmd(0x1C, &[0xA0]);
        self.write_cmd(0xFE, &[0x00]);
        self.write_cmd(0xC4, &[0x80]);
        self.write_cmd(0x3A, &[0x55]); // 16-bit RGB565
        self.write_cmd(0x53, &[0x20]);
        self.write_cmd(0x51, &[0xFF]); // Max brightness
        self.write_cmd(0x63, &[0xFF]);
        self.write_cmd(0x2A, &[0x00, 0x00, 0x01, 0xDF]); // 0..479
        self.write_cmd(0x2B, &[0x00, 0x00, 0x01, 0xDF]); // 0..479
        self.write_cmd(0x29, &[]);
        delay_ms(600);
    }

    pub fn set_brightness(&mut self, level: u8) {
        self.write_cmd(0x51, &[level]);
    }

    fn set_window(&mut self, x0: u16, y0: u16, x1: u16, y1: u16) {
        self.write_cmd(
            0x2A,
            &[(x0 >> 8) as u8, x0 as u8, (x1 >> 8) as u8, x1 as u8],
        );
        self.write_cmd(
            0x2B,
            &[(y0 >> 8) as u8, y0 as u8, (y1 >> 8) as u8, y1 as u8],
        );
    }

    /// Blits a pre-swapped big-endian RGB565 byte slice (`w * h * 2` bytes, `w % 4 == 0`, `x % 4 == 0`)
    /// directly over 4-lane QSPI in 19.2 KB bursts with zero intermediate copying.
    pub fn blit_rgb565_be_rect(&mut self, x: u16, y: u16, w: u16, h: u16, be_bytes: &[u8]) {
        let total_bytes = (w as usize) * (h as usize) * 2;
        if w == 0 || h == 0 || be_bytes.len() < total_bytes {
            return;
        }
        let x1 = x.saturating_add(w).saturating_sub(1);
        let y1 = y.saturating_add(h).saturating_sub(1);
        self.set_window(x, y, x1, y1);

        let mut offset = 0usize;
        let mut first = true;
        while offset < total_bytes {
            let chunk = (total_bytes - offset).min(QSPI_DIRECT_CHUNK_BYTES);
            let addr = if first { 0x002C00 } else { 0x003C00 };
            first = false;
            let _ = self.spi.half_duplex_write(
                DataMode::Quad,
                Command::_8Bit(0x32, DataMode::Single),
                Address::_24Bit(addr, DataMode::Single),
                0,
                &be_bytes[offset..offset + chunk],
            );
            offset += chunk;
        }
    }

    /// Blits a 4-pixel-aligned RGB565 rectangle (`w % 4 == 0`, `x % 4 == 0`) over 4-lane QSPI.
    pub fn blit_rgb565_rect(&mut self, x: u16, y: u16, w: u16, h: u16, pixels: &[u16]) {
        if w == 0 || h == 0 || pixels.len() < (w as usize) * (h as usize) {
            return;
        }
        let x1 = x.saturating_add(w).saturating_sub(1);
        let y1 = y.saturating_add(h).saturating_sub(1);
        self.set_window(x, y, x1, y1);

        let total = (w as usize) * (h as usize);
        let mut offset = 0usize;
        let mut first = true;
        while offset < total {
            let count = (total - offset).min(QSPI_CHUNK_PIXELS);
            for i in 0..count {
                let be = pixels[offset + i].to_be_bytes();
                self.tx_buf[i * 2] = be[0];
                self.tx_buf[i * 2 + 1] = be[1];
            }
            let addr = if first { 0x002C00 } else { 0x003C00 };
            first = false;
            let _ = self.spi.half_duplex_write(
                DataMode::Quad,
                Command::_8Bit(0x32, DataMode::Single),
                Address::_24Bit(addr, DataMode::Single),
                0,
                &self.tx_buf[..count * 2],
            );
            offset += count;
        }
    }

    /// Fills a 4-pixel-aligned rectangle with a solid RGB565 color.
    pub fn fill_rect(&mut self, x: u16, y: u16, w: u16, h: u16, color: u16) {
        if w == 0 || h == 0 {
            return;
        }
        let x1 = x.saturating_add(w).saturating_sub(1);
        let y1 = y.saturating_add(h).saturating_sub(1);
        self.set_window(x, y, x1, y1);

        let be = color.to_be_bytes();
        let total = (w as usize) * (h as usize);
        let fill_count = total.min(QSPI_CHUNK_PIXELS);
        for i in 0..fill_count {
            self.tx_buf[i * 2] = be[0];
            self.tx_buf[i * 2 + 1] = be[1];
        }

        let mut remaining = total;
        let mut first = true;
        while remaining > 0 {
            let count = remaining.min(QSPI_CHUNK_PIXELS);
            let addr = if first { 0x002C00 } else { 0x003C00 };
            first = false;
            let _ = self.spi.half_duplex_write(
                DataMode::Quad,
                Command::_8Bit(0x32, DataMode::Single),
                Address::_24Bit(addr, DataMode::Single),
                0,
                &self.tx_buf[..count * 2],
            );
            remaining -= count;
        }
    }
}

impl Cst9220Touch<'_> {
    /// Reads the primary touch point from CST9220 register `0xD000` and sends the mandatory `0xAB` ACK.
    pub fn poll(&mut self) -> Option<TouchPoint> {
        let mut buf = [0u8; 7];
        if self.i2c.write_read(CST9220_ADDR, &[0xD0, 0x00], &mut buf).is_err() {
            return None;
        }
        // Mandatory ACK so the CST9220 releases the report buffer immediately.
        let _ = self.i2c.write(CST9220_ADDR, &[0xD0, 0x00, 0xAB]);

        // Report layout (CST9217/CST9220):
        // buf[0]: finger ID & event status (low nibble 0x06 == pressed)
        // buf[1]: X[11:4], buf[2]: Y[11:4], buf[3]: X[3:0] << 4 | Y[3:0]
        // buf[5]: finger count (low 7 bits)
        let fingers = buf[5] & 0x7F;
        let status = buf[0] & 0x0F;
        if fingers == 0 || status != 0x06 {
            return None;
        }
        let x = (((buf[1] as u16) << 4) | ((buf[3] as u16) >> 4)).min(LCD_W - 1);
        let y = (((buf[2] as u16) << 4) | ((buf[3] as u16) & 0x0F)).min(LCD_H - 1);
        Some(TouchPoint { x, y })
    }
}

impl AiButton<'_> {
    /// Returns `true` once on each falling-edge press of the onboard AI button (GPIO7).
    pub fn take_press(&mut self) -> bool {
        let pressed = self.pin.is_low();
        let edge = pressed && !self.was_pressed;
        self.was_pressed = pressed;
        edge
    }
}
