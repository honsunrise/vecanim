# ESP-Mosaico Vector Studio (`vecanim` on ESP32-S31)

Pure `#![no_std]` Rust hardware showcase for [`vecanim`](../../crates/vecanim) running on **Espressif ESP-Mosaico (ESP32-S31, 2.16" 480×480 CO5300 QSPI AMOLED + CST9220 capacitive touch)**, scaffolded with [`esp-generate`](https://github.com/esp-rs/esp-generate) (`esp-hal` 1.3.0).

## Features

- **Sora Vector Rig (Route A)**: 17-layer cel-vector anime character (`puppet_vector.va`) with live touch-drag gaze tracking, tap-to-smile, auto-blink, breathing, and `WarpGrid` spring physics.
- **Kubai Motion Icons (`VA01 v5`)**: Zero-allocation Flash streaming (`render_stream`) for `line_cloud_sync`, `line_bluetooth_searching`, and `duotone_flame`, plus full-compositing `Layered` and `Duotone` icons (`layered_folder`, `layered_cloud_sun`, `layered_bell_ring`, `duotone_compass`).
- **Hardware BSP (`src/bsp.rs`)**:
  - `VCC_3V3` power rail (`GPIO60`, active-low)
  - `CO5300` 480×480 RGB565 QSPI driver over `SPI3` @ 40 MHz (`CS=GPIO50`, `D0=GPIO36`, `D1=GPIO51`, `D2=GPIO35`, `D3=GPIO9`)
  - `CST9220` I2C touch driver (`0x5A`, register `0xD000` with mandatory `0xAB` ACK)
  - Onboard AI button (`GPIO7`, active-low) to cycle scenes hands-free

## Board Revision Pinout

| Signal | V1.2 (default) | V1.0 (`--features board-v1-0`) |
| --- | --- | --- |
| `LCD_SCL` | `GPIO42` | `GPIO44` |
| `LCD_RST` | `GPIO44` | `GPIO42` |
| `I2C0_SDA` | `GPIO56` | `GPIO0` |
| `I2C0_SCL` | `GPIO3` | `GPIO1` |

## Build & Flash

```bash
# ESP-Mosaico V1.2 (default)
RUSTC_BOOTSTRAP=1 cargo build --release
espflash flash --chip esp32s31 --monitor target/riscv32imafc-unknown-none-elf/release/mosaico-demo

# ESP-Mosaico V1.0
RUSTC_BOOTSTRAP=1 cargo build --release --features board-v1-0
```
