# Minimal C99 Example (`libvecanim`)

Demonstrates zero-heap `VA01` vector animation streaming (`va_inspect_asset`, `va_stream_scratch_init`, `va_render_stream`) into a static `.bss` `RGB565` framebuffer and exporting a `128x128` `.ppm` image.

## Option A: Build with CMake (from repository source)

```bash
cmake -S . -B build
cmake --build build
./build/c_minimal ../assets/va/line_cloud_sync.va cloud_sync.ppm
```

## Option B: Build against an installed C SDK (`CMake` or `pkg-config`)

After installing the SDK (`sh ../../scripts/install.sh --from-source` or `nix shell ../..#libvecanim`):

```bash
# Via pkg-config + Make:
make
./c_minimal ../assets/va/line_cloud_sync.va cloud_sync.ppm

# Or via CMake find_package(vecanim):
cmake -S . -B build -DVECANIM_USE_INSTALLED=ON
cmake --build build
```
