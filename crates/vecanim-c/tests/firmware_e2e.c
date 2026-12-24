#include "vecanim.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(cond, msg)                                                        \
    do {                                                                        \
        if (!(cond)) {                                                          \
            fprintf(stderr, "FAIL [%s:%d]: %s\n", __FILE__, __LINE__, (msg));   \
            return 1;                                                           \
        }                                                                       \
    } while (0)

static uint8_t *read_file_bytes(const char *path, size_t *out_len) {
    FILE *f = fopen(path, "rb");
    long sz;
    uint8_t *buf;
    if (!f) {
        return NULL;
    }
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
    if (!buf) {
        fclose(f);
        return NULL;
    }
    if (fread(buf, 1, (size_t)sz, f) != (size_t)sz) {
        free(buf);
        fclose(f);
        return NULL;
    }
    fclose(f);
    *out_len = (size_t)sz;
    return buf;
}

typedef struct span_acc_t {
    size_t   calls;
    uint64_t covered_px;
} span_acc_t;

static void on_span_cb(
    uint32_t y,
    uint32_t x,
    uint32_t len,
    uint8_t  r,
    uint8_t  g,
    uint8_t  b,
    uint8_t  a,
    uint8_t  coverage,
    void    *user_data
) {
    span_acc_t *acc = (span_acc_t *)user_data;
    (void)y;
    (void)x;
    (void)r;
    (void)g;
    (void)b;
    if (a > 0 && coverage > 0) {
        acc->calls += 1;
        acc->covered_px += (uint64_t)len;
    }
}

/* Static `.bss` zero-allocation scratch arenas (exact MCU firmware pattern). */
#if defined(__GNUC__) || defined(__clang__)
#define VA_ALIGN16 __attribute__((aligned(16)))
#else
#define VA_ALIGN16
#endif

static uint8_t s_icon_work_ram[VA_STREAM_WORK_BYTES(1024, 64)] VA_ALIGN16;
static uint8_t s_video_work_ram[VA_STREAM_CODEC_WORK_BYTES(2048, 64, 262144, 16384, 2048)] VA_ALIGN16;

static int test_error_guards(const uint8_t *icon_va, size_t icon_len) {
    va_asset_info_t info;
    uint8_t bad_bytes[16] = { 'B', 'A', 'D', '!', 5, 0, 0, 0 };
    uint8_t tiny_ram[64];
    va_stream_scratch_t sc;
    uint16_t dummy_fb[16];
    va_surface_t surf;
    size_t i;

    /* ABI width invariants must hold even under `-fshort-enums`. */
    CHECK(sizeof(va_status_t) == 4, "sizeof(va_status_t) == 4");
    CHECK(sizeof(va_pixel_format_t) == 4, "sizeof(va_pixel_format_t) == 4");
    CHECK(sizeof(va_payload_kind_t) == 4, "sizeof(va_payload_kind_t) == 4");
    CHECK(sizeof(va_texture_filter_t) == 4, "sizeof(va_texture_filter_t) == 4");

    CHECK(va_abi_version() == VA_ABI_VERSION, "ABI version mismatch");
    CHECK(strcmp(va_status_str(VA_OK), "ok") == 0, "va_status_str(VA_OK)");
    CHECK(strcmp(va_status_str((va_status_t)-999), "unknown status") == 0,
          "va_status_str out-of-range status");
    CHECK(va_inspect_asset(NULL, 10, &info) == VA_ERR_NULL_PTR, "null va_bytes rejected");
    CHECK(va_inspect_asset(icon_va, icon_len, NULL) == VA_ERR_NULL_PTR, "null out_info rejected");
    CHECK(va_inspect_asset(bad_bytes, sizeof(bad_bytes), &info) == VA_ERR_CORRUPT_ASSET,
          "bad magic rejected");

    /* Invalid pixel format discriminant must return VA_ERR_INVALID_ARG without UB. */
    surf.format = (va_pixel_format_t)99u;
    surf.width = 4;
    surf.height = 4;
    surf.stride_bytes = 0;
    surf.pixels = dummy_fb;
    CHECK(va_surface_clear(&surf, 0, 0, 0, 255) == VA_ERR_INVALID_ARG,
          "invalid pixel format rejected by va_surface_clear");

    /* Failed re-init on an already-initialized VaStreamScratch must invalidate magic
       AND never clobber the undersized work_mem buffer before validation completes. */
    CHECK(va_stream_scratch_init_with_codec(
              &sc, s_video_work_ram, sizeof(s_video_work_ram), 2048, 64, 262144, 16384, 2048) ==
              VA_OK,
          "initial codec scratch init succeeds");
    memset(tiny_ram, 0xA5, sizeof(tiny_ram));
    CHECK(va_stream_scratch_init(&sc, tiny_ram, sizeof(tiny_ram), 512, 32) ==
              VA_ERR_BUFFER_TOO_SMALL,
          "undersized scratch re-init rejected");
    CHECK(sc.magic == 0, "failed re-init invalidates scratch magic");
    for (i = 0; i < sizeof(tiny_ram); ++i) {
        CHECK(tiny_ram[i] == 0xA5u, "failed scratch init does not clobber work_mem");
    }
    surf.format = VA_PIXEL_RGB565_LE;
    CHECK(va_render_stream(icon_va, icon_len, NULL, &surf, &sc) == VA_ERR_INVALID_ARG,
          "invalidated scratch rejected by va_render_stream");
    return 0;
}

static int test_zero_alloc_streaming(
    const uint8_t *icon_va,
    size_t         icon_len,
    const uint8_t *video_va,
    size_t         video_len
) {
    va_asset_info_t info;
    va_stream_scratch_t sc;
    va_render_opts_t opts;
    uint16_t full_le[64 * 64];
    uint16_t tiled_le[64 * 64];
    uint8_t full_be[64 * 64 * 2];
    uint8_t alpha_buf[64 * 64];
    uint16_t big_fb[128 * 128];
    va_surface_t surf;
    span_acc_t acc;
    size_t non_bg = 0;
    size_t i, x, y;

    CHECK(va_stream_work_bytes(1024, 64) <= sizeof(s_icon_work_ram),
          "VA_STREAM_WORK_BYTES upper bound holds");
    CHECK(va_inspect_asset(icon_va, icon_len, &info) == VA_OK, "inspect streamable icon");
    CHECK(info.payload_kind == VA_PAYLOAD_VECTOR, "icon payload kind is vector");
    CHECK(info.is_streamable == 1, "icon is zero-alloc streamable");
    CHECK(info.requires_codec_scratch == 0, "icon needs no codec scratch");
    CHECK((info.flags & VA_FLAG_ANIMATED) != 0, "icon animated flag set");

    CHECK(va_stream_scratch_init(&sc, s_icon_work_ram, sizeof(s_icon_work_ram), 1024, 64) == VA_OK,
          "init zero-alloc stream scratch");

    opts = va_render_opts_default();
    opts.use_time_ms = 1;
    opts.time_ms = 350;
    opts.has_color = 1;
    opts.color_r = 0x38;
    opts.color_g = 0xBD;
    opts.color_b = 0xF8;

    /* 1. Full 64x64 RGB565_LE render */
    surf.format = VA_PIXEL_RGB565_LE;
    surf.width = 64;
    surf.height = 64;
    surf.stride_bytes = 0;
    surf.pixels = full_le;
    CHECK(va_surface_clear(&surf, 0x10, 0x12, 0x18, 0xFF) == VA_OK, "clear RGB565_LE");
    CHECK(va_render_stream(icon_va, icon_len, &opts, &surf, &sc) == VA_OK,
          "render_stream RGB565_LE");

    uint16_t bg565 = va_rgb888_to_rgb565(0x10, 0x12, 0x18);
    for (i = 0; i < 64 * 64; ++i) {
        if (full_le[i] != bg565) {
            non_bg += 1;
        }
    }
    CHECK(non_bg > 120, "streamed icon painted foreground pixels");

    /* 2. 4 horizontal 64x16 bands must match full 64x64 render bit-for-bit */
    for (i = 0; i < 4; ++i) {
        va_surface_t band_surf;
        band_surf.format = VA_PIXEL_RGB565_LE;
        band_surf.width = 64;
        band_surf.height = 16;
        band_surf.stride_bytes = 0;
        band_surf.pixels = &tiled_le[i * 64 * 16];
        CHECK(va_surface_clear(&band_surf, 0x10, 0x12, 0x18, 0xFF) == VA_OK, "clear band");
        CHECK(va_render_stream_tile(
                  icon_va, icon_len, 64, 64, 0, (int32_t)(i * 16), &opts, &band_surf, &sc) == VA_OK,
              "render_stream_tile band");
    }
    CHECK(memcmp(full_le, tiled_le, sizeof(full_le)) == 0,
          "4-band tiled stream render matches full frame bit-for-bit");

    /* 3. Big-endian RGB565_BE for QSPI/SPI LCDs matches byte-swapped RGB565_LE */
    surf.format = VA_PIXEL_RGB565_BE;
    surf.pixels = full_be;
    CHECK(va_surface_clear(&surf, 0x10, 0x12, 0x18, 0xFF) == VA_OK, "clear RGB565_BE");
    CHECK(va_render_stream(icon_va, icon_len, &opts, &surf, &sc) == VA_OK,
          "render_stream RGB565_BE");
    for (i = 0; i < 64 * 64; ++i) {
        uint16_t px = full_le[i];
        CHECK(full_be[i * 2] == (uint8_t)(px >> 8) && full_be[i * 2 + 1] == (uint8_t)(px & 0xFF),
              "RGB565_BE byte-exact match with RGB565_LE");
    }

    /* 4. Arbitrary-stride sub-rectangle directly inside a 128x128 display framebuffer */
    for (i = 0; i < 128 * 128; ++i) {
        big_fb[i] = 0xCAFEu;
    }
    surf.format = VA_PIXEL_RGB565_LE;
    surf.width = 64;
    surf.height = 64;
    surf.stride_bytes = 128 * 2;
    surf.pixels = &big_fb[20 * 128 + 32];
    CHECK(va_surface_clear(&surf, 0x10, 0x12, 0x18, 0xFF) == VA_OK, "clear sub-rect");
    CHECK(va_render_stream(icon_va, icon_len, &opts, &surf, &sc) == VA_OK,
          "render_stream into strided sub-rect");
    for (y = 0; y < 128; ++y) {
        for (x = 0; x < 128; ++x) {
            if (x >= 32 && x < 96 && y >= 20 && y < 84) {
                CHECK(big_fb[y * 128 + x] == full_le[(y - 20) * 64 + (x - 32)],
                      "strided sub-rect interior matches tight render");
            } else {
                CHECK(big_fb[y * 128 + x] == 0xCAFEu,
                      "strided sub-rect never clobbers outside framebuffer pixels");
            }
        }
    }

    /* 5. Alpha8 surface + zero-framebuffer span callback + Straight RGBA preservation */
    {
        /* Strided RGBA8888_STRAIGHT buffer (32x32 with 16 bytes inter-row padding):
           untouched translucent/zero-alpha pixels and stride padding must stay byte-identical. */
        uint8_t strided_rgba[32 * (32 * 4 + 16)];
        uint8_t expected_rgba[sizeof(strided_rgba)];
        uint8_t corrupt_va[16] = { 'V', 'A', '0', '1', 99, 0, 0, 0 };
        va_surface_t srgba;
        for (y = 0; y < 32; ++y) {
            uint8_t *row = &strided_rgba[y * (32 * 4 + 16)];
            for (x = 0; x < 32; ++x) {
                if ((x + y) % 3 == 0) {
                    row[x * 4 + 0] = 100;
                    row[x * 4 + 1] = 0;
                    row[x * 4 + 2] = 0;
                    row[x * 4 + 3] = 1;
                } else if ((x + y) % 3 == 1) {
                    row[x * 4 + 0] = 200;
                    row[x * 4 + 1] = 100;
                    row[x * 4 + 2] = 50;
                    row[x * 4 + 3] = 10;
                } else {
                    row[x * 4 + 0] = 123;
                    row[x * 4 + 1] = 45;
                    row[x * 4 + 2] = 67;
                    row[x * 4 + 3] = 0;
                }
            }
            memset(&row[32 * 4], 0xDD, 16);
        }
        memcpy(expected_rgba, strided_rgba, sizeof(strided_rgba));

        srgba.format = VA_PIXEL_RGBA8888_STRAIGHT;
        srgba.width = 32;
        srgba.height = 32;
        srgba.stride_bytes = 32 * 4 + 16;
        srgba.pixels = strided_rgba;

        /* Failed render and completely off-screen tile must leave every byte untouched. */
        CHECK(va_render_stream(corrupt_va, sizeof(corrupt_va), &opts, &srgba, &sc) != VA_OK,
              "corrupt stream render fails");
        CHECK(memcmp(strided_rgba, expected_rgba, sizeof(strided_rgba)) == 0,
              "failed render leaves RGBA8888_STRAIGHT buffer 100% untouched");
        CHECK(va_render_stream_tile(icon_va, icon_len, 32, 32, 256, 256, &opts, &srgba, &sc) == VA_OK,
              "offscreen tile render succeeds");
        CHECK(memcmp(strided_rgba, expected_rgba, sizeof(strided_rgba)) == 0,
              "offscreen tile leaves RGBA8888_STRAIGHT pixels & padding byte-identical");

        /* Normal stream render must never touch the 16-byte inter-row stride padding. */
        CHECK(va_render_stream(icon_va, icon_len, &opts, &srgba, &sc) == VA_OK,
              "strided RGBA8888_STRAIGHT render succeeds");
        for (y = 0; y < 32; ++y) {
            const uint8_t *pad = &strided_rgba[y * (32 * 4 + 16) + 32 * 4];
            for (x = 0; x < 16; ++x) {
                CHECK(pad[x] == 0xDDu, "RGBA8888_STRAIGHT stride padding untouched");
            }
        }
    }

    surf.format = VA_PIXEL_ALPHA8;
    surf.width = 64;
    surf.height = 64;
    surf.stride_bytes = 0;
    surf.pixels = alpha_buf;
    CHECK(va_surface_clear(&surf, 0, 0, 0, 0) == VA_OK, "clear Alpha8");
    CHECK(va_render_stream(icon_va, icon_len, &opts, &surf, &sc) == VA_OK, "render Alpha8");

    memset(&acc, 0, sizeof(acc));
    CHECK(va_render_stream_tile_spans(
              icon_va, icon_len, 64, 64, 0, 0, 64, 64, &opts, &sc, on_span_cb, &acc) == VA_OK,
          "va_render_stream_tile_spans");
    CHECK(acc.calls > 20 && acc.covered_px > 120, "span callback received foreground spans");

    /* 6. Zero-heap LZ4 + interframe GOP stream (`bad_apple_30s.va`) */
    CHECK(va_inspect_asset(video_va, video_len, &info) == VA_OK, "inspect Bad Apple stream");
    CHECK(info.is_streamable == 1 && info.requires_codec_scratch == 1,
          "Bad Apple flagged as requiring codec scratch");
    /* Calling without codec scratch must fail cleanly with VA_ERR_BUFFER_TOO_SMALL */
    surf.format = VA_PIXEL_RGB565_LE;
    surf.width = 64;
    surf.height = 48;
    surf.stride_bytes = 0;
    surf.pixels = full_le;
    CHECK(va_render_stream(video_va, video_len, &opts, &surf, &sc) == VA_ERR_BUFFER_TOO_SMALL,
          "LZ4 GOP stream without codec scratch returns VA_ERR_BUFFER_TOO_SMALL");

    va_stream_scratch_t video_sc;
    CHECK(va_stream_codec_work_bytes(2048, 64, 262144, 16384, 2048) <= sizeof(s_video_work_ram),
          "VA_STREAM_CODEC_WORK_BYTES upper bound holds");
    CHECK(va_stream_scratch_init_with_codec(
              &video_sc, s_video_work_ram, sizeof(s_video_work_ram), 2048, 64, 262144, 16384, 2048) ==
              VA_OK,
          "init codec stream scratch");
    opts.time_ms = 12400;
    CHECK(va_surface_clear(&surf, 0, 0, 0, 0xFF) == VA_OK, "clear Bad Apple surface");
    CHECK(va_render_stream(video_va, video_len, &opts, &surf, &video_sc) == VA_OK,
          "zero-heap Bad Apple render_stream at t=12.4s");
    non_bg = 0;
    for (i = 0; i < 64 * 48; ++i) {
        if (full_le[i] != 0) {
            non_bg += 1;
        }
    }
    CHECK(non_bg > 200, "Bad Apple rendered lit silhouette pixels");
    return 0;
}

#ifndef VA_ZERO_ALLOC_ONLY
static int test_compositor_and_rigs(
    const uint8_t *icon_va,
    size_t         icon_len,
    const uint8_t *folder_va,
    size_t         folder_len,
    const uint8_t *sora_va,
    size_t         sora_len,
    const uint8_t *aka_va,
    size_t         aka_len
) {
    va_status_t st = VA_ERR_INVALID_ARG;
    va_asset_t *folder = va_asset_decode(folder_va, folder_len, &st);
    va_scratch_t *sc0, *sc1;
    va_eval_scene_t *ev;
    va_render_opts_t opts;
    uint8_t full_rgba[96 * 96 * 4];
    uint8_t strip_rgba[96 * 96 * 4];
    va_surface_t surf;
    size_t svg_len = 0;
    char *svg_str;
    size_t i, lit = 0;

    /* Overflow allocation requests must return NULL / VA_ERR_INVALID_ARG without panicking. */
    CHECK(va_scratch_new((size_t)-1, 2, 1024) == NULL, "va_scratch_new(SIZE_MAX) returns NULL");
    CHECK(va_rig_scratch_new((size_t)-1) == NULL, "va_rig_scratch_new(SIZE_MAX) returns NULL");

    CHECK(folder != NULL && st == VA_OK, "decode layered_folder.va");
    CHECK(va_rig_new(folder, &st) == NULL && st == VA_ERR_NOT_RIGGED,
          "non-rigged asset rejected by va_rig_new");

    sc0 = va_scratch_new(2048, 2, 8192);
    sc1 = va_scratch_new(2048, 2, 8192);
    CHECK(sc0 != NULL && sc1 != NULL, "allocate compositor scratches");
    CHECK(va_scratch_reserve_pixmap(sc0, 32768) == VA_OK, "reserve pixmap");
    CHECK(va_scratch_reserve_pixmap(sc0, (size_t)-1) == VA_ERR_INVALID_ARG,
          "va_scratch_reserve_pixmap(SIZE_MAX) returns VA_ERR_INVALID_ARG");

    opts = va_render_opts_default();
    opts.use_time_ms = 1;
    opts.time_ms = 480;

    memset(full_rgba, 0, sizeof(full_rgba));
    surf.format = VA_PIXEL_RGBA8888_STRAIGHT;
    surf.width = 96;
    surf.height = 96;
    surf.stride_bytes = 0;
    surf.pixels = full_rgba;
    CHECK(va_render_asset(folder, &opts, &surf, sc0) == VA_OK, "va_render_asset RGBA8888_STRAIGHT");
    for (i = 0; i < 96 * 96; ++i) {
        if (full_rgba[i * 4 + 3] > 16) {
            lit += 1;
        }
    }
    CHECK(lit > 500, "layered_folder painted visible RGBA pixels");

    /* Evaluate once + render 3 strips across 2 independent scratches */
    ev = va_eval_scene_new();
    CHECK(ev != NULL, "va_eval_scene_new");
    CHECK(va_asset_eval(folder, &opts, 96, 96, 32, ev) == VA_OK, "va_asset_eval");
    memset(strip_rgba, 0, sizeof(strip_rgba));
    for (i = 0; i < 3; ++i) {
        va_surface_t bs;
        bs.format = VA_PIXEL_RGBA8888_STRAIGHT;
        bs.width = 96;
        bs.height = 32;
        bs.stride_bytes = 0;
        bs.pixels = &strip_rgba[i * 96 * 32 * 4];
        CHECK(va_render_evaluated_tile(
                  folder, ev, 96, 96, 0, (int32_t)(i * 32), &opts, &bs, (i & 1) ? sc1 : sc0) ==
                  VA_OK,
              "va_render_evaluated_tile strip");
    }
    CHECK(memcmp(full_rgba, strip_rgba, sizeof(full_rgba)) == 0,
          "evaluated 3-strip render matches full asset render");

    svg_str = va_emit_svg(folder, &opts, &svg_len);
    CHECK(svg_str != NULL && svg_len > 64 && strstr(svg_str, "<svg") != NULL, "va_emit_svg");
    va_string_free(svg_str);

    /* Freeing `folder` and decoding `icon_va` must NOT allow stale `ev` reuse (ABA guard),
       AND per-tile `opts.color` override on an evaluated currentColor asset must take effect! */
    va_asset_free(folder);
    {
        va_asset_t *icon_asset = va_asset_decode(icon_va, icon_len, &st);
        va_render_opts_t red_opts = va_render_opts_default();
        va_render_opts_t blue_opts = va_render_opts_default();
        uint8_t blue_full[64 * 64 * 4];
        uint8_t blue_strips[64 * 64 * 4];
        va_surface_t isurf;

        CHECK(icon_asset != NULL && st == VA_OK, "decode icon_va");
        isurf.format = VA_PIXEL_RGBA8888_STRAIGHT;
        isurf.width = 96;
        isurf.height = 32;
        isurf.stride_bytes = 0;
        isurf.pixels = strip_rgba;
        CHECK(va_render_evaluated_tile(icon_asset, ev, 96, 96, 0, 0, &opts, &isurf, sc0) ==
                  VA_ERR_INVALID_ARG,
              "stale VaEvalScene rejected on newly decoded asset (ABA safe)");

        red_opts.use_time_ms = 1;
        red_opts.time_ms = 350;
        red_opts.has_color = 1;
        red_opts.color_r = 0xFF;
        red_opts.color_g = 0x00;
        red_opts.color_b = 0x00;

        blue_opts = red_opts;
        blue_opts.color_r = 0x00;
        blue_opts.color_b = 0xFF;

        CHECK(va_asset_eval(icon_asset, &red_opts, 64, 64, 32, ev) == VA_OK,
              "va_asset_eval with red color");
        memset(blue_full, 0, sizeof(blue_full));
        isurf.width = 64;
        isurf.height = 64;
        isurf.pixels = blue_full;
        CHECK(va_render_asset(icon_asset, &blue_opts, &isurf, sc0) == VA_OK,
              "va_render_asset with blue color");

        memset(blue_strips, 0, sizeof(blue_strips));
        for (i = 0; i < 2; ++i) {
            va_surface_t bs;
            bs.format = VA_PIXEL_RGBA8888_STRAIGHT;
            bs.width = 64;
            bs.height = 32;
            bs.stride_bytes = 0;
            bs.pixels = &blue_strips[i * 64 * 32 * 4];
            CHECK(va_render_evaluated_tile(
                      icon_asset, ev, 64, 64, 0, (int32_t)(i * 32), &blue_opts, &bs, sc0) == VA_OK,
                  "va_render_evaluated_tile with overridden blue color");
        }
        CHECK(memcmp(blue_full, blue_strips, sizeof(blue_full)) == 0,
              "va_render_evaluated_tile honors per-call color override");

        va_asset_free(icon_asset);
    }

    va_eval_scene_free(ev);
    va_scratch_free(sc0);
    va_scratch_free(sc1);

    /* Route A (Sora pure vector rig) & Route B (Aka textured Inochi2D mesh rig) */
    {
        const uint8_t *rig_blobs[2] = { sora_va, aka_va };
        size_t rig_lens[2] = { sora_len, aka_len };
        int m;

        for (m = 0; m < 2; ++m) {
            va_asset_info_t rinfo;
            va_asset_t *rasset;
            va_rig_t *rig;
            va_rig_scratch_t *rsc0, *rsc1;
            va_prepared_rig_t *prep;
            va_rig_render_opts_t ropts = va_rig_render_opts_default();
            uint16_t pose_a[128 * 128];
            uint16_t pose_b[128 * 128];
            size_t diff_px = 0;

            CHECK(va_inspect_asset(rig_blobs[m], rig_lens[m], &rinfo) == VA_OK,
                  "inspect rigged asset");
            CHECK(rinfo.payload_kind == VA_PAYLOAD_RIGGED && (rinfo.flags & VA_FLAG_RIGGED) != 0,
                  "rigged flags reported by va_inspect_asset");

            rasset = va_asset_decode(rig_blobs[m], rig_lens[m], &st);
            CHECK(rasset != NULL && st == VA_OK, "decode rigged asset");
            CHECK(va_rig_param_count(rasset) >= 4, "rig has parameters");
            if (m == 0) {
                int32_t yaw_idx = va_rig_find_param(rasset, "Head::YawPitch");
                va_rig_param_info_t pinfo;
                char long_name[1100];
                CHECK(yaw_idx >= 0, "find Head::YawPitch param");
                CHECK(va_rig_param_info(rasset, (size_t)yaw_idx, &pinfo) == VA_OK && pinfo.is_2d == 1,
                      "Head::YawPitch is 2D");
                memset(long_name, 'X', sizeof(long_name) - 1);
                memcpy(long_name, "Head::YawPitch", 14);
                long_name[300] = '\0';
                CHECK(va_rig_find_param(rasset, long_name) == -1,
                      ">256-byte non-matching param name returns -1");
                long_name[300] = 'X';
                long_name[sizeof(long_name) - 1] = '\0';
                CHECK(va_rig_find_param(rasset, long_name) == -1,
                      ">1024-byte param name returns -1 without over-read");
            }

            rig = va_rig_new(rasset, &st);
            CHECK(rig != NULL && st == VA_OK, "va_rig_new");
            rsc0 = va_rig_scratch_new(2048);
            rsc1 = va_rig_scratch_new(2048);
            prep = va_prepared_rig_new();
            CHECK(rsc0 != NULL && rsc1 != NULL && prep != NULL, "rig scratches & prepared rig");

            /* Invalid texture filter discriminant must return VA_ERR_INVALID_ARG cleanly. */
            ropts.filter = (va_texture_filter_t)77u;
            CHECK(va_prepared_rig_prepare(prep, rig, rasset, 128, 128, 32, &ropts) ==
                      VA_ERR_INVALID_ARG,
                  "invalid filter rejected by va_prepared_rig_prepare");

            ropts.filter = VA_FILTER_NEAREST;

            /* Rest pose rendered via 4 parallel-ready 128x32 strips */
            CHECK(va_rig_step(rig, rasset, 0.016f) == VA_OK, "va_rig_step rest");
            CHECK(va_prepared_rig_prepare(prep, rig, rasset, 128, 128, 32, &ropts) == VA_OK,
                  "va_prepared_rig_prepare rest");
            for (i = 0; i < 4; ++i) {
                va_surface_t bs;
                bs.format = VA_PIXEL_RGB565_LE;
                bs.width = 128;
                bs.height = 32;
                bs.stride_bytes = 0;
                bs.pixels = &pose_a[i * 128 * 32];
                CHECK(va_surface_clear(&bs, 0x18, 0x1A, 0x20, 0xFF) == VA_OK, "clear rig strip");
                CHECK(va_prepared_rig_render_tile(
                          prep, rig, rasset, 0, (int32_t)(i * 32), &ropts, &bs,
                          (i & 1) ? rsc1 : rsc0) == VA_OK,
                      "va_prepared_rig_render_tile");
            }

            /* Steer gaze + open mouth + impulse, step 12 frames, verify pixels deform */
            /* Also verify:
               (a) pre-first-step `va_rig_trigger_impulse` on a freshly created rig is preserved,
               (b) paused `set_blink(1) -> step(0) -> set_blink(0) -> step(0)` reopens eyes, and
               (c) `va_prepared_rig_render_tile` rejects a different `va_rig_t` or a mutated pose! */
            {
                va_rig_t *rig2 = va_rig_new(rasset, &st);
                va_surface_t bs0;
                CHECK(rig2 != NULL && st == VA_OK, "va_rig_new rig2");
                bs0.format = VA_PIXEL_RGB565_LE;
                bs0.width = 128;
                bs0.height = 32;
                bs0.stride_bytes = 0;
                bs0.pixels = pose_b;
                CHECK(va_prepared_rig_render_tile(prep, rig2, rasset, 0, 0, &ropts, &bs0, rsc0) ==
                          VA_ERR_INVALID_ARG,
                      "va_prepared_rig_render_tile rejects mismatched VaRig instance");

                /* Pre-first-step impulse on fresh `rig2` must move physics vs un-impulsed fresh `rig3`. */
                {
                    va_rig_t *rig3 = va_rig_new(rasset, &st);
                    uint16_t imp_fb[64 * 64];
                    uint16_t quiet_fb[64 * 64];
                    va_surface_t s64;
                    CHECK(rig3 != NULL && st == VA_OK, "va_rig_new rig3");
                    CHECK(va_rig_set_auto_breath(rig2, 0, 0.0f) == VA_OK, "disable auto breath 2");
                    CHECK(va_rig_set_auto_breath(rig3, 0, 0.0f) == VA_OK, "disable auto breath 3");
                    CHECK(va_rig_set_auto_blink(rig2, 0) == VA_OK, "disable auto blink 2");
                    CHECK(va_rig_set_auto_blink(rig3, 0) == VA_OK, "disable auto blink 3");
                    CHECK(va_rig_trigger_impulse(rig2, rasset, 1.8f, 0.0f) == VA_OK,
                          "pre-step impulse");
                    CHECK(va_rig_step(rig2, rasset, 0.032f) == VA_OK, "first step with impulse");
                    CHECK(va_rig_step(rig3, rasset, 0.032f) == VA_OK, "first step without impulse");
                    s64.format = VA_PIXEL_RGB565_LE;
                    s64.width = 64;
                    s64.height = 64;
                    s64.stride_bytes = 0;
                    s64.pixels = imp_fb;
                    va_surface_clear(&s64, 0, 0, 0, 255);
                    va_rig_render(rig2, rasset, &ropts, &s64, rsc0);
                    s64.pixels = quiet_fb;
                    va_surface_clear(&s64, 0, 0, 0, 255);
                    va_rig_render(rig3, rasset, &ropts, &s64, rsc0);
                    CHECK(memcmp(imp_fb, quiet_fb, sizeof(imp_fb)) != 0,
                          "pre-first-step va_rig_trigger_impulse must deform first stepped frame");

                    /* Paused manual blink 0 -> 1 -> 0 with auto-blink enabled must close and reopen eyes! */
                    {
                        uint16_t closed_fb[64 * 64];
                        CHECK(va_rig_reset(rig3, rasset) == VA_OK, "reset rig3");
                        CHECK(va_rig_set_blink(rig3, 0.0f) == VA_OK, "manual blink initial open");
                        CHECK(va_rig_step(rig3, rasset, 0.0f) == VA_OK, "snap initial open while paused");
                        s64.pixels = quiet_fb;
                        va_surface_clear(&s64, 0, 0, 0, 255);
                        va_rig_render(rig3, rasset, &ropts, &s64, rsc0);

                        CHECK(va_rig_set_blink(rig3, 1.0f) == VA_OK, "manual blink close");
                        CHECK(va_rig_step(rig3, rasset, 0.0f) == VA_OK, "snap closed while paused");
                        s64.pixels = closed_fb;
                        va_surface_clear(&s64, 0, 0, 0, 255);
                        va_rig_render(rig3, rasset, &ropts, &s64, rsc0);
                        CHECK(memcmp(closed_fb, quiet_fb, sizeof(quiet_fb)) != 0,
                              "paused manual blink 1 must visibly close eyes");

                        CHECK(va_rig_set_blink(rig3, 0.0f) == VA_OK, "manual blink reopen");
                        CHECK(va_rig_step(rig3, rasset, 0.0f) == VA_OK, "snap reopened while paused");
                        s64.pixels = imp_fb;
                        va_surface_clear(&s64, 0, 0, 0, 255);
                        va_rig_render(rig3, rasset, &ropts, &s64, rsc0);
                        CHECK(memcmp(imp_fb, quiet_fb, sizeof(imp_fb)) == 0,
                              "paused manual blink 1 -> 0 with auto-blink enabled must reopen eyes");
                    }

                    va_rig_free(rig3);
                }
                va_rig_free(rig2);
            }

            CHECK(va_rig_set_gaze(rig, 0.85f, -0.45f) == VA_OK, "va_rig_set_gaze");
            {
                /* Extreme INT32_MIN / INT32_MAX tile coordinates on a valid prepared rig must
                   never overflow signed subtraction or abort across FFI. */
                uint16_t untouched[16 * 16];
                va_surface_t ext_surf;
                size_t ui;
                for (ui = 0; ui < 16 * 16; ++ui) untouched[ui] = 0x5A5Au;
                ext_surf.format = VA_PIXEL_RGB565_LE;
                ext_surf.width = 16;
                ext_surf.height = 16;
                ext_surf.stride_bytes = 0;
                ext_surf.pixels = untouched;
                CHECK(va_prepared_rig_render_tile(
                          prep, rig, rasset, INT32_MIN, 0, &ropts, &ext_surf, rsc0) == VA_OK,
                      "va_prepared_rig_render_tile(INT32_MIN, 0)");
                CHECK(va_prepared_rig_render_tile(
                          prep, rig, rasset, 0, INT32_MIN, &ropts, &ext_surf, rsc0) == VA_OK,
                      "va_prepared_rig_render_tile(0, INT32_MIN)");
                CHECK(va_prepared_rig_render_tile(
                          prep, rig, rasset, INT32_MAX - 8, INT32_MAX - 8, &ropts, &ext_surf, rsc0) == VA_OK,
                      "va_prepared_rig_render_tile(INT32_MAX-8, INT32_MAX-8)");
                for (ui = 0; ui < 16 * 16; ++ui) {
                    CHECK(untouched[ui] == 0x5A5Au, "extreme out-of-range tile left buffer untouched");
                }
            }
            CHECK(va_rig_set_mouth(rig, 0.9f) == VA_OK, "va_rig_set_mouth");
            CHECK(va_rig_trigger_impulse(rig, rasset, 1.2f, -0.8f) == VA_OK,
                  "va_rig_trigger_impulse");
            for (i = 0; i < 12; ++i) {
                CHECK(va_rig_step(rig, rasset, 0.016f) == VA_OK, "va_rig_step active");
            }
            {
                /* Stepping `rig` invalidates the older `prep` snapshot until re-prepared! */
                va_surface_t bs0;
                bs0.format = VA_PIXEL_RGB565_LE;
                bs0.width = 128;
                bs0.height = 32;
                bs0.stride_bytes = 0;
                bs0.pixels = pose_b;
                CHECK(va_prepared_rig_render_tile(prep, rig, rasset, 0, 0, &ropts, &bs0, rsc0) ==
                          VA_ERR_INVALID_ARG,
                      "va_prepared_rig_render_tile rejects stale pose after va_rig_step");
            }
            surf.format = VA_PIXEL_RGB565_LE;
            surf.width = 128;
            surf.height = 128;
            surf.stride_bytes = 0;
            surf.pixels = pose_b;
            CHECK(va_surface_clear(&surf, 0x18, 0x1A, 0x20, 0xFF) == VA_OK, "clear rig full");
            CHECK(va_rig_render(rig, rasset, &ropts, &surf, rsc0) == VA_OK, "va_rig_render");

            for (i = 0; i < 128 * 128; ++i) {
                if (pose_a[i] != pose_b[i]) {
                    diff_px += 1;
                }
            }
            CHECK(diff_px > 250, "rig gaze/mouth/physics deformed rendered character");

            va_prepared_rig_free(prep);
            va_rig_scratch_free(rsc0);
            va_rig_scratch_free(rsc1);
            va_rig_free(rig);
            va_asset_free(rasset);
        }
    }
    return 0;
}
#endif

int main(int argc, char **argv) {
    size_t icon_len = 0, video_len = 0;
    uint8_t *icon_va, *video_va;
    int rc;

    if (argc < 3) {
        fprintf(stderr, "usage: %s <icon.va> <bad_apple.va> [folder.va sora.va aka.va]\n", argv[0]);
        return 2;
    }
    icon_va = read_file_bytes(argv[1], &icon_len);
    video_va = read_file_bytes(argv[2], &video_len);
    CHECK(icon_va != NULL && video_va != NULL, "load stream test .va files");

    rc = test_error_guards(icon_va, icon_len);
    if (rc != 0) {
        return rc;
    }
    rc = test_zero_alloc_streaming(icon_va, icon_len, video_va, video_len);
    if (rc != 0) {
        return rc;
    }

#ifndef VA_ZERO_ALLOC_ONLY
    {
        size_t folder_len = 0, sora_len = 0, aka_len = 0;
        uint8_t *folder_va, *sora_va, *aka_va;
        CHECK(argc >= 6, "full E2E mode requires folder.va, sora.va, aka.va");
        folder_va = read_file_bytes(argv[3], &folder_len);
        sora_va = read_file_bytes(argv[4], &sora_len);
        aka_va = read_file_bytes(argv[5], &aka_len);
        CHECK(folder_va != NULL && sora_va != NULL && aka_va != NULL, "load alloc/rig .va files");
        rc = test_compositor_and_rigs(
            icon_va, icon_len, folder_va, folder_len, sora_va, sora_len, aka_va, aka_len);
        free(folder_va);
        free(sora_va);
        free(aka_va);
        if (rc != 0) {
            return rc;
        }
    }
#endif

    free(icon_va);
    free(video_va);
    printf("vecanim-c E2E C99 firmware smoke suite PASSED\n");
    return 0;
}
