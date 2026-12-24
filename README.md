<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/hero-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/hero-light.svg" />
    <img alt="vecanim — Zero-allocation vector animation and 2D rigging engine" src="assets/hero-light.svg" width="100%" />
  </picture>
</p>

<p align="center">
  <a href="https://github.com/honsunrise/vecanim/actions/workflows/ci.yml"><img src="https://github.com/honsunrise/vecanim/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://crates.io/crates/vecanim"><img src="https://img.shields.io/crates/v/vecanim.svg" alt="crates.io" /></a>
  <a href="https://docs.rs/vecanim"><img src="https://docs.rs/vecanim/badge.svg" alt="docs.rs" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT" /></a>
</p>

---

**vecanim** compiles **SVG / SMIL / CSS `@keyframes`** and **Lottie (Bodymovin) JSON** ahead of time into a compact binary scene format (`VA01`), then executes and rasterizes those scenes at runtime in pure Rust with zero XML, JSON, CSS, or JavaScript dependencies.

The runtime separates scene evaluation from analytical 256-level anti-aliased scanline rasterization (`ftgrays`-style cell accumulation with automatic horizontal band bisection). On microcontrollers without a heap, `render_stream` reads `VA01` scenes directly from Flash/ROM using a fixed stack scratch buffer. On desktop and WebAssembly, the `alloc` feature adds offscreen compositing for group opacity, nested clip paths, luminance/alpha masks, Lottie track mattes, and zero-parse SVG serialization.

## Workspace Crates

| Crate | `no_std` | Zero-Alloc | Description |
| :--- | :---: | :---: | :--- |
| [`vecanim-ir`](crates/vecanim-ir) | Yes | Yes (`default-features = false`) | Compact `VA01` binary IR format, Flash/ROM streaming reader (`AssetRef`, `SceneRef`, LZ4/GOP codecs), integer-millisecond timing evaluator, and optional `alloc` scene evaluator |
| [`vecanim`](crates/vecanim) | Yes | Yes (`default-features = false`) | Analytical 256-level AA scanline rasterizer, non-overlapping streaming stroke expander, linear/radial gradient shaders, `Rgba8888`/`Rgb565`/`Alpha8`/span-callback surfaces, `alloc` offscreen compositing, and `emit_svg` (`svg` feature) |
| [`vecanim-rig`](crates/vecanim-rig) | Yes | No (`alloc`) | 2D hierarchical transform tree, 1D/2D parameter grid blend solver, spring-pendulum physics, and gaze/blink/breath/mouth controllers |
| [`vecanim-mesh`](crates/vecanim-mesh) | Yes | No (`alloc`) | Subpixel fixed-point deformable textured triangle mesh rasterizer and unified `RigRuntime` / `PreparedRigFrame` for vector and Inochi2D characters |
| [`vecanim-eg`](crates/vecanim-eg) | Yes | Yes | `embedded-graphics-core` `DrawTarget` adapter supporting `Rgb565`, `Rgb888`, `Gray8`, and `BinaryColor` |
| [`vecanim-c`](crates/vecanim-c) | Yes | Yes (`default-features = false`) | Self-contained C99 / C++11 SDK (`libvecanim.a`, `vecanim.h`, `vecanim.pc`, `vecanimConfig.cmake`) and dual-mode ESP-IDF / CMake integration exposing zero-alloc streaming, full `alloc` compositing, and 2D rigged characters |
| [`vecanim-compiler`](crates/vecanim-compiler) | No (`std`) | No | Offline AOT compiler library and `vecanimc` CLI lowering SVG/SMIL/CSS, Lottie JSON (including AOT After Effects JS expressions), and Inochi2D `.inp` puppets into `.va` binaries or C headers |

## Architecture

```text
  SVG / SMIL / CSS ──┐
                     ├──▶ vecanim-compiler (offline, std) ──▶ VA01 binary bytes
  Lottie JSON (+JS) ─┘                                             │
                                                                   ▼
                                                     vecanim-ir (no_std, zero-alloc)
                                                                   │
                                     ┌─────────────────────────────┴────────────────────────────┐
                                     ▼                                                          ▼
                     render_stream (zero-alloc MCU)                             rasterize_rgba / emit_svg (alloc)
                       │                        │                                  │                       │
                       ▼                        ▼                                  ▼                       ▼
               Rgb565 / Alpha8 /        vecanim-eg DrawTarget               Desktop / WASM           Canonical SVG
               SpanCallbackSurface      (embedded-graphics-core)            RGBA8888 Pixmap          (browsers/DOM)
```

## Quick Start

### 1. Zero-Allocation Bare-Metal (`#![no_std]`)

```toml
[dependencies]
vecanim = { version = "0.2", default-features = false }
```

```rust
#![no_std]

use vecanim::{
    AssetRef, CellNode, NodeOverride, RenderOptions, Rgb, Rgb565Surface, render_stream,
};

// Precompiled VA01 binary (.va) placed directly in Flash/ROM.
static ICON_VA: &[u8] = include_bytes!("icon.va");

pub fn draw_frame(framebuffer: &mut [u16; 64 * 64], time_ms: u32) {
    let asset = AssetRef::parse(ICON_VA).expect("valid VA01");
    let mut surface = Rgb565Surface::new(64, 64, framebuffer).unwrap();
    let mut cells = [CellNode::default(); 512]; // 6 KB stack scratch; auto-bisects if full
    let mut overrides = [NodeOverride::default(); 32];

    render_stream(
        &asset,
        RenderOptions {
            time_ms: Some(time_ms),
            color: Some(Rgb::new(0x38, 0xbd, 0xf8)),
            ..Default::default()
        },
        &mut surface,
        &mut cells,
        &mut overrides,
        None,
    )
    .expect("render");
}
```

### 2. `embedded-graphics` Display Adapter (`vecanim-eg`)

```toml
[dependencies]
vecanim-eg = "0.2"
```

```rust
use embedded_graphics_core::prelude::Point;
use vecanim::{AssetRef, CellNode, NodeOverride, RenderOptions};
use vecanim_eg::draw_asset_zero_alloc;

pub fn draw_to_display<D>(display: &mut D, va01: &[u8], time_ms: u32) -> Result<(), D::Error>
where
    D: embedded_graphics_core::draw_target::DrawTarget<
        Color = embedded_graphics_core::pixelcolor::Rgb565,
    >,
{
    let asset = AssetRef::parse(va01).expect("valid VA01");
    let mut cells = [CellNode::default(); 512];
    let mut overrides = [NodeOverride::default(); 32];
    draw_asset_zero_alloc(
        display,
        Point::new(0, 0),
        64,
        64,
        &asset,
        RenderOptions {
            time_ms: Some(time_ms),
            ..Default::default()
        },
        &mut cells,
        &mut overrides,
        None,
    )
    .expect("valid asset")
}
```

### 3. Offline Compilation & Desktop / WebAssembly Rendering (`alloc`)

```toml
[dependencies]
vecanim = "0.2"
vecanim-compiler = "0.2"
```

> `vecanimc` / `vecanim-compiler` `0.2+` emits `VA01` schema v5 (quantized `QPath` / GOP inter-frame / LZ4 + 2D Rig payloads), which requires a `0.2+` runtime (`vecanim` `0.2+` remains backward-compatible with `VA01` schema v4 assets).

```rust
use vecanim::{CompiledAsset, RenderOptions, Rgb, emit_svg, rasterize_rgba};
use vecanim_compiler::{CompileOptions, LottieOptions, compile_lottie_to_bytes, compile_svg_to_bytes};

// Compile Lottie JSON (including AOT JS expressions) to VA01 bytes
let lottie_bytes = compile_lottie_to_bytes(lottie_json, LottieOptions::default())?;
let lottie_asset = CompiledAsset::decode(&lottie_bytes)?;
let rgba = rasterize_rgba(
    &lottie_asset,
    128,
    128,
    RenderOptions {
        time_ms: Some(500),
        ..Default::default()
    },
)
.unwrap();

// Compile SVG / SMIL / CSS to VA01 bytes and recolor at runtime
let svg_bytes = compile_svg_to_bytes(svg_markup, CompileOptions::default())?;
let svg_asset = CompiledAsset::decode(&svg_bytes)?;
let frame_svg = emit_svg(
    &svg_asset,
    RenderOptions {
        time_ms: Some(250),
        color: Some(Rgb::new(0x0f, 0x17, 0x2a)),
        ..Default::default()
    },
);
```

### 4. C / C++ SDK, `pkg-config`, Installer & Nix (`libvecanim`)

`crates/vecanim-c` packages the C ABI as **`libvecanim.a`** (`-lvecanim`), [`include/vecanim.h`](crates/vecanim-c/include/vecanim.h), `lib/pkgconfig/vecanim.pc`, and `lib/cmake/vecanim/vecanimConfig.cmake` (`vecanim::vecanim`), paired with the offline `vecanimc` compiler CLI:

- **One-line prebuilt install (no Rust toolchain required)**:
  ```bash
  curl -fsSL https://raw.githubusercontent.com/honsunrise/vecanim/main/scripts/install.sh | sh
  # Bare-metal MCU SDK (installs libvecanim.a + libvecanim_zero_alloc.a):
  sh scripts/install.sh --target riscv32imafc-unknown-none-elf --prefix ./vendor/vecanim
  # Local source build & install:
  sh scripts/install.sh --from-source --prefix "$HOME/.local"
  ```
- **Nix / NixOS (`flake.nix` & `default.nix`)**:
  ```bash
  nix build .#vecanim                 # Full C SDK (libvecanim.a + vecanim.h + vecanim.pc + vecanimc)
  nix build .#libvecanim              # C library + header + pkg-config + CMake config only
  nix build .#libvecanim-zero-alloc   # Pure #![no_std] zero-allocation C static library
  nix run .#vecanimc -- icon.svg --c-header --symbol ICON_VA -o icon_va.h
  ```
- **`pkg-config` / Makefile / Meson**:
  ```bash
  vecanimc icon.svg --c-header --symbol ICON_VA -o icon_va.h
  cc -std=c99 -O2 $(pkg-config --cflags vecanim) main.c $(pkg-config --static --libs vecanim) -o app
  ```
- **CMake (`find_package` or `add_subdirectory`) & ESP-IDF**:
  - Installed / prebuilt SDK: `find_package(vecanim REQUIRED)` and `target_link_libraries(app PRIVATE vecanim::vecanim)`.
  - Source subproject: `add_subdirectory(/path/to/vecanim/crates/vecanim-c vecanim)` and `target_link_libraries(app PRIVATE vecanim::vecanim)` (pass `-DVECANIM_RUST_TARGET=thumbv7em-none-eabihf` or `riscv32imafc-unknown-none-elf` for bare-metal cross-builds).
  - ESP-IDF component: `list(APPEND EXTRA_COMPONENT_DIRS "/path/to/vecanim/crates/vecanim-c")` and `REQUIRES vecanim-c`.

```c
#include "vecanim.h"

/* Zero-heap static .bss arena for bare-metal Flash/ROM streaming */
static uint8_t s_work_ram[VA_STREAM_WORK_BYTES(1024, 64)] __attribute__((aligned(16)));

void draw_icon_rgb565(uint16_t *fb_64x64, const uint8_t *icon_va, size_t icon_len, uint32_t t_ms) {
    va_stream_scratch_t scratch;
    va_stream_scratch_init(&scratch, s_work_ram, sizeof(s_work_ram), 1024, 64);

    va_surface_t surf = {
        .format       = VA_PIXEL_RGB565_LE, /* or VA_PIXEL_RGB565_BE for SPI/QSPI LCDs */
        .width        = 64,
        .height       = 64,
        .stride_bytes = 0,
        .pixels       = fb_64x64,
    };
    va_render_opts_t opts = va_render_opts_default();
    opts.use_time_ms = 1;
    opts.time_ms     = t_ms;
    opts.has_color   = 1;
    opts.color_r     = 0x38;
    opts.color_g     = 0xBD;
    opts.color_b     = 0xF8;

    va_surface_clear(&surf, 0x10, 0x12, 0x18, 0xFF);
    va_render_stream(icon_va, icon_len, &opts, &surf, &scratch);
}
```

## Supported Formats & Features

### SVG / SMIL / CSS (`compile_svg`)

- **Geometry & Styling**: `<path>`, `<rect>` (rounded), `<circle>`, `<ellipse>`, `<line>`, `<polyline>`, `<polygon>`, `<g>`, `<use>`, `<defs>`, `<clipPath>`, `<mask>`, `fill-rule`, `paint-order`, `stroke-linecap`, `stroke-linejoin`, `stroke-miterlimit`, `stroke-dasharray` / `stroke-dashoffset`, `pathLength`, and `currentColor` runtime recoloring.
- **Paint Servers & Compositing**: Linear and radial gradients (`userSpaceOnUse` and `objectBoundingBox`, `href` inheritance, `pad`/`reflect`/`repeat`), luminance and alpha masks, group opacity, and nested clipping.
- **Animation**: CSS cascade, custom properties, `@keyframes`, SMIL `<animate>`, `<animateTransform>`, `<animateMotion>`, `<set>` (including `to`-only, `calcMode`, `keyTimes`, `keySplines`, `fill="freeze"`, syncbase timing), with automatic `BakedFrames` fallback when a document uses non-vector SVG features (filters, patterns, text, or no-derivatives restrictions).

### Lottie / Bodymovin JSON (`compile_lottie`)

- **Layers & Timing**: Shape (`ty=4`), Solid (`ty=1`), Null (`ty=3`), and Precomp (`ty=0`) layers; multi-level parent chains; `ip`/`op` visibility windows; precomp clipping, time offset (`st`), positive/negative time stretch (`sr`), and Time Remapping (`tm`); `loops` and `static_pose_secs` options.
- **Shapes, Modifiers & Paints**: Bezier paths with smooth and discrete morphing (`sh`), rectangles (`rc`), ellipses (`el`), polystars (`sr`), nested groups (`gr` + `tr`), Repeater (`rp`), Merge Paths (`mm` Add/Subtract/Intersect/Exclude), Trim Paths (`tm` simultaneous and individual), solid & linear/radial gradient fills and strokes (`fl`, `st`, `gf`, `gs`), caps/joins/miters, and animated dashes.
- **Transforms, Masks & Mattes**: Separated XY position (`p.s`), spatial Bezier motion paths (`to`/`ti`), Auto-Orient (`ao`), skew (`sk`/`sa`), cubic-bezier / overshoot / split-axis / hold keyframes, Lottie 4.x omitted-`a` keyframes, layer `masksProperties` (`a`/`s`/`i`/`n`, `inv`, opacity, animated paths), and Alpha / AlphaInverted / Luma / LumaInverted Track Mattes (`tt=1..4`, explicit `tp`).
- **AOT Expressions**: Ahead-of-time sandboxed JS evaluation of `"x"` expressions (`loopOut`/`loopIn`/`loop_out`/`loop_in`, `wiggle`, `seedRandom`/`random`/`gaussRandom`, `linear`/`ease`/`easeIn`/`easeOut`, `valueAtTime`/`velocity`/`speed`, `createPath`/`points`/`pointOnPath`/`tangentOnPath`/`normalOnPath`, `toComp`/`fromComp`/`fromCompToSurface`, `comp()`, `effect()` including Layer Control, `content()`, `mask()`, and `propertyGroup()`) baked into pure numeric/Bezier keyframes so the runtime contains zero JS engine.

## Feature Flags

| Crate | Feature | Default | Effect |
| :--- | :--- | :---: | :--- |
| `vecanim-ir` | `alloc` | Yes | Enables owned `CompiledAsset`, `IrScene`, `encode`/`decode`, and `SceneEval` |
| `vecanim-ir` | `std` | No | Enables `std` error/float integration |
| `vecanim` | `alloc` | Yes | Enables `Pixmap`, `rasterize_rgba`, and offscreen group opacity/clip/mask compositing |
| `vecanim` | `svg` | Yes | Enables zero-parse `emit_svg` serialization |
| `vecanim` | `std` | No | Enables `std` support |
| `vecanim-eg` | `alloc` | No | Enables `alloc`-backed helpers alongside zero-alloc `draw_asset_zero_alloc` |
| `vecanim-c` | `alloc` | Yes | Enables `va_asset_decode`, `va_render_asset*`, and multi-core `va_asset_eval` / `va_render_evaluated_tile` |
| `vecanim-c` | `rig` | Yes | Enables 2D interactive character rigging (`va_rig_*` and multi-core `va_prepared_rig_*`) |
| `vecanim-c` | `svg` | Yes | Enables `va_emit_svg` / `va_string_free` |
| `vecanim-c` | `c-allocator` | No | Routes `#![no_std]` `alloc` through C `malloc`/`free` when `std` is disabled |
| `vecanim-c` | `c-panic` | No | Provides a `#![no_std]` panic handler calling C `abort()` when `std` is disabled |
| `vecanim-c` | `std` | Yes | Links Rust `std` allocator and panic runtime for desktop C/C++ hosts |

## Verification

```bash
# TOML formatting & Clippy lints
taplo check
cargo clippy --workspace --all-targets -- -D warnings

# Host tests (SVG fidelity vs resvg, 77 Lottie E2E tests + 20 embedded real Lottie fixtures, embedded-graphics)
RUSTFLAGS="-D warnings" cargo test --workspace

# Bare-metal zero-alloc #![no_std] checks
cargo check -p vecanim-ir -p vecanim -p vecanim-eg --no-default-features --target thumbv7em-none-eabihf
cargo check -p vecanim-ir -p vecanim --no-default-features --target riscv32imafc-unknown-none-elf

# WebAssembly check
cargo check -p vecanim --no-default-features --features alloc --target wasm32-unknown-unknown
```

## License

Licensed under the [MIT License](LICENSE).
