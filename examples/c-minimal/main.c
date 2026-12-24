#include <vecanim.h>

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

/* Zero-heap static .bss arena (mirrors bare-metal MCU firmware layout). */
#if defined(__GNUC__) || defined(__clang__)
#define VA_ALIGN16 __attribute__((aligned(16)))
#else
#define VA_ALIGN16
#endif

static uint8_t  s_work_ram[VA_STREAM_WORK_BYTES(1024, 64)] VA_ALIGN16;
static uint16_t s_framebuffer[128 * 128];

static uint8_t *load_file(const char *path, size_t *out_len) {
    FILE *f = fopen(path, "rb");
    long sz;
    uint8_t *buf;
    if (!f) return NULL;
    if (fseek(f, 0, SEEK_END) != 0) {
        fclose(f);
        return NULL;
    }
    sz = ftell(f);
    if (sz <= 0 || fseek(f, 0, SEEK_SET) != 0) {
        fclose(f);
        return NULL;
    }
    buf = (uint8_t *)malloc((size_t)sz);
    if (!buf || fread(buf, 1, (size_t)sz, f) != (size_t)sz) {
        free(buf);
        fclose(f);
        return NULL;
    }
    fclose(f);
    *out_len = (size_t)sz;
    return buf;
}

int main(int argc, char **argv) {
    const char *va_path  = (argc > 1) ? argv[1] : "../assets/va/line_cloud_sync.va";
    const char *out_path = (argc > 2) ? argv[2] : "cloud_sync.ppm";
    size_t va_len = 0;
    uint8_t *va_bytes = load_file(va_path, &va_len);
    va_asset_info_t info;
    va_stream_scratch_t scratch;
    va_surface_t surf;
    va_render_opts_t opts;
    va_status_t st;
    FILE *ppm;
    size_t i;

    if (!va_bytes) {
        fprintf(stderr, "Failed to open '%s'\n", va_path);
        return 1;
    }

    st = va_inspect_asset(va_bytes, va_len, &info);
    if (st != VA_OK) {
        fprintf(stderr, "va_inspect_asset failed: %s\n", va_status_str(st));
        free(va_bytes);
        return 1;
    }
    printf("Loaded %s (VA01 v%u, %.0fx%.0f, %.0f ms, streamable=%u)\n",
           va_path, info.schema_version, info.width, info.height,
           info.duration_ms, info.is_streamable);

    st = va_stream_scratch_init(&scratch, s_work_ram, sizeof(s_work_ram), 1024, 64);
    if (st != VA_OK) {
        fprintf(stderr, "va_stream_scratch_init failed: %s\n", va_status_str(st));
        free(va_bytes);
        return 1;
    }

    surf.format       = VA_PIXEL_RGB565_LE;
    surf.width        = 128;
    surf.height       = 128;
    surf.stride_bytes = 0;
    surf.pixels       = s_framebuffer;

    opts = va_render_opts_default();
    opts.use_time_ms = 1;
    opts.time_ms     = 350;
    opts.has_color   = 1;
    opts.color_r     = 0x34;
    opts.color_g     = 0xD3;
    opts.color_b     = 0x99;

    va_surface_clear(&surf, 0x11, 0x12, 0x16, 0xFF);
    st = va_render_stream(va_bytes, va_len, &opts, &surf, &scratch);
    free(va_bytes);
    if (st != VA_OK) {
        fprintf(stderr, "va_render_stream failed: %s\n", va_status_str(st));
        return 1;
    }

    ppm = fopen(out_path, "wb");
    if (!ppm) {
        fprintf(stderr, "Failed to open output '%s'\n", out_path);
        return 1;
    }
    fprintf(ppm, "P6\n128 128\n255\n");
    for (i = 0; i < 128 * 128; ++i) {
        uint8_t rgb[3];
        va_rgb565_to_rgb888(s_framebuffer[i], rgb);
        fwrite(rgb, 1, 3, ppm);
    }
    fclose(ppm);
    printf("Rendered 128x128 RGB565 frame -> %s\n", out_path);
    return 0;
}
