# Tab5 Kubai Motion Studio (`vecanim` on M5Stack Tab5)

Pure `#![no_std]` Rust hardware showcase for [`vecanim`](../../crates/vecanim) running on **M5Stack Tab5 (ESP32-P4, 5" 1280×720 MIPI-DSI IPS, capacitive touch)**, scaffolded with [`esp-generate`](https://github.com/esp-rs/esp-generate) (`esp-hal` 1.3.0) and powered by **18 animated Kubai icons** compiled ahead of time from [`honsunrise/nsh-icons`](https://github.com/honsunrise/nsh-icons).

## What It Demonstrates

- **Three Kubai animation families compiled to pure vector `VA01`**:
  - **Layered (6 icons)**: `folder`, `calendar-check`, `bell-ring`, `cloud-sun`, `camera`, `alarm-clock`
  - **Duotone (6 icons)**: `cloud-lightning`, `battery-charging`, `compass`, `cpu`, `flame`, `coffee`
  - **Line (6 icons)**: `bluetooth-searching`, `bell-ring`, `clock`, `brush`, `cloud-sync`, `calendar-days` (runtime `currentColor` recolorable)
- **Compact Flash footprint**: All 18 animated Kubai icons compile from ~2.6 MB of 61-frame SVG markup down to **~76 KB** of pure binary `VA01` vector scenes embedded directly via `include_bytes!`.
- **Single-core ESP32-P4 rasterizer (68–131 FPS across all 18 icons)**: Runs purely on Core 0 at 360 MHz with hot scratch, mask, and offscreen pixmap buffers pinned in fast internal HP SRAM (`216 KB` SRAM heap + 32 MB Hex PSRAM). (`vecanim` also provides tiled multi-core APIs `eval_asset_into`, `render_evaluated_tile_with_scratch`, and `render_stream_tile` for parallel band rendering when desired.)
- **Dual execution paths**:
  - Icons without offscreen masks (`zero_alloc == true`, such as Line & unmasked Duotone icons) render via `vecanim::render_stream` directly from Flash with a fixed cell buffer (`ZERO-ALLOC`).
  - Multi-layer masked icons render via `vecanim::eval_asset_into` + `vecanim::render_evaluated_tile_with_scratch` (`ALLOC MASK`).
- **Auto-detected Tab5 hardware**: Probes the I2C bus (`GPIO31`/`GPIO32`) and PI4IOE5V6408 IO expander (`0x43`) to support all three M5Stack Tab5 panel/touch revisions (`ILI9881C + GT911`, `ST7123`, `ST7121`) over `esp_hal::mipi_dsi` triple-buffered RGB565 DPI in PSRAM with dirty-rectangle cache writeback and PSRAM-cached static gallery thumbnails.
- **Interactive 1280×720 landscape UI**: Top bar with family filter tabs (`ALL 18`, `LAYERED 6`, `DUOTONE 6`, `LINE 6`), global `AUTO` gallery tour toggle (advances automatically after 3 completed animation cycles), `BAD APPLE` button streaming a 30-second (`450`-keyframe, `369 KB` `VA01 v5` `gop-1hop`) 3-tone cubic-Bézier *Bad Apple!!* `.va` clip directly from Flash with zero extra RAM (`vecanim::render_stream`), and a `LIVE2D` toggle cycling between **Route A (`RIG: VEC`, `puppet_vector.va`, 5.5 KB pure vector)** and **Route B (`RIG: MESH`, `puppet_mesh.va`, 29 KB Inochi2D `.inp` `Rgb565A8+LZ4` ArtMesh)** with live touch-drag gaze tracking, auto-blink, breathing, mouth impulse tap, and `SpringPendulum` secondary physics. Includes a static touchable icon gallery with paging, 128×128 live animated inspector stage (tap stage to replay), scrubbable timeline progress bar, `PLAY/PAUSE` and `SPEED` (`0.5X` / `1.0X` / `2.0X`) controls, `DEF | custom` color swatch bar, and tear-free snapshotted FPS / rasterization timing telemetry.

## Regenerating Kubai `VA01` Assets

```bash
cd ../../tools/kubai-pack
cargo run --release
```

This pulls `nsh-icons-kubai` (`0.2.0`), compiles all 18 curated animated icons into `examples/assets/va/*.va`, updates `src/kubai_assets.rs`, and exports all 18 Kubai icons plus the 4 SMIL/Lottie demo scenes into `site/assets/va/` and `site/assets/va/manifest.json`.

## Building & Flashing

### ESP32-P4 Revision v3.0+ Silicon

Upstream `esp-hal 1.3.0` builds directly (using standard `DsiDpi::commit()` and 250 MHz Hex PSRAM on the 500 MHz MPLL):

```bash
RUSTC_BOOTSTRAP=1 cargo run --release
```

### ESP32-P4 Pre-v3 Silicon (e.g. Revision v1.3 / ECO2)

Early M5Stack Tab5 units ship with ESP32-P4 rev v1.3 silicon (non-standard CLIC at `0x2080_0008`, `mintstatus` at CSR `0x346`, 360 MHz CPLL, 400 MHz MPLL / 200 MHz PSRAM, pre-ECO5 ROM symbol table, top-of-SRAM L2 cache above `0x4FF8_0000`, shared 20 MHz `PLL_F20M` D-PHY PLL reference clock, and single-LLI `DMA_TFR_DONE` + AXI-ICM QoS + dirty-rect DPI scanout). Apply the included minimal patch in `patches/esp-hal-v1.3.0-p4-rev103.patch` against a shallow checkout of `esp-hal-v1.3.0` and enable `--features patched-dpi`:

```bash
git clone --depth 1 --branch esp-hal-v1.3.0 https://github.com/esp-rs/esp-hal.git /tmp/esp-hal-v1.3.0
git -C /tmp/esp-hal-v1.3.0 apply "$PWD/patches/esp-hal-v1.3.0-p4-rev103.patch"

ESP_HAL_CONFIG_MIN_CHIP_REVISION=103 RUSTC_BOOTSTRAP=1 cargo build --release \
  --features patched-dpi \
  --config 'patch.crates-io.esp-hal.path="/tmp/esp-hal-v1.3.0/esp-hal"' \
  --config 'patch.crates-io.esp-sync.path="/tmp/esp-hal-v1.3.0/esp-sync"' \
  --config 'patch.crates-io.esp-rom-sys.path="/tmp/esp-hal-v1.3.0/esp-rom-sys"' \
  --config 'patch.crates-io.esp-alloc.path="/tmp/esp-hal-v1.3.0/esp-alloc"' \
  --config 'patch.crates-io.esp-backtrace.path="/tmp/esp-hal-v1.3.0/esp-backtrace"' \
  --config 'patch.crates-io.esp-bootloader-esp-idf.path="/tmp/esp-hal-v1.3.0/esp-bootloader-esp-idf"' \
  --config 'patch.crates-io.esp-log.path="/tmp/esp-hal-v1.3.0/esp-log"' \
  --config 'patch.crates-io.esp-hal-procmacros.path="/tmp/esp-hal-v1.3.0/esp-hal-procmacros"' \
  --config 'patch.crates-io.esp-metadata-generated.path="/tmp/esp-hal-v1.3.0/esp-metadata-generated"' \
  --config 'patch.crates-io.esp-config.path="/tmp/esp-hal-v1.3.0/esp-config"' \
  --config 'patch.crates-io.esp-riscv-rt.path="/tmp/esp-hal-v1.3.0/esp-riscv-rt"'

espflash flash --chip esp32p4 --min-chip-rev 1.3 --monitor \
  target/riscv32imafc-unknown-none-elf/release/tab5-kubai
```
