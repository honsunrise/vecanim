# Bad Apple!! Pure-Vector `VA01 v5` Example

Demonstrates streaming the full **3m39s (3,202 keyframes @ 15 FPS)** *Bad Apple!!* 3-tone cubic-Bézier animation as a single pure-vector `VA01 v5` `.va` binary with header-declared intra/inter-frame compression (`QPathIntra`, `QPathGop1Hop`, `QPathGopChain`, optional `#![no_std]` per-GOP `LZ4`, O(log G) GOP seek table, `FillRule::EvenOdd`, runtime `currentColor` recolorable).

## Native Terminal Player & Streaming Benchmark

Play the compiled full-length vector `.va` directly in any truecolor terminal:

```bash
cd tools/bad-apple
cargo run --release -- play
```

Run the streaming throughput benchmark (no terminal output):

```bash
cargo run --release -- play --bench
```

Custom resolution, frame rate, or runtime `currentColor` tint:

```bash
cargo run --release -- play --width 100 --fps 15 --color FF6B2B
```

## Regenerating `bad_apple.va` and `bad_apple_30s.va`

Extract native 480×360 grayscale frames at 15 FPS into the raw header format (`[u16 w][u16 h][u16 fps][u32 count][w*h*count u8]`), for example with `ffmpeg` + Python or macOS `AVFoundation`, then run:

```bash
cargo run --release -- pack /path/to/badapple_15fps.bin --bench-codecs
```

Supported `--codec` / `--clip-codec` values (written into `VA01 v5` header byte 5):
- `raw` — uncompressed IEEE-754 `f32` (`0` extra RAM)
- `qpath` — quantized relative zigzag-varint intra-frame + GOP seek table (`0` extra RAM)
- `gop-1hop` — GOP I-frame + single-hop P-frame `Keep`/`Translate`/`New` (`0` extra RAM, Flash XIP)
- `gop-chain` — GOP I-frame + chained P-frame `Keep`/`Translate`/`MorphDelta`/`New` (fixed `StreamCodecScratch`)
- `gop-1hop-lz4` / `gop-chain-lz4` — per-GOP `#![no_std]` LZ4 raw-block compression (fixed `StreamCodecScratch`)

Outputs:
- `site/assets/va/bad_apple.va` — Full 3m39s vector animation (`gop-chain+lz4`, ~2.1 MB) for WebAssembly Pages and native playback.
- `examples/assets/va/bad_apple_30s.va` — Compact 30-second highlight sequence (`0:44–1:14`, `gop-1hop`, ~369 KB, zero extra RAM) for embedded ESP32-P4 Flash playback.
