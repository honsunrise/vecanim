#ifndef VECANIM_H
#define VECANIM_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define VA_ABI_VERSION 1u

#define VA_FLAG_SUPPORTS_COLOR      (1u << 0)
#define VA_FLAG_PURE_CURRENT_COLOR  (1u << 1)
#define VA_FLAG_WHITE_ONLY          (1u << 2)
#define VA_FLAG_NEEDS_RASTER        (1u << 3)
#define VA_FLAG_ANIMATED            (1u << 4)
#define VA_FLAG_LOOPS               (1u << 5)
#define VA_FLAG_NO_DERIVATIVES      (1u << 6)
#define VA_FLAG_HAS_STROKE_WIDTH    (1u << 7)
#define VA_FLAG_MIXED_CURRENT_COLOR (1u << 8)
#define VA_FLAG_BAKED_COLOR_SLOTS   (1u << 9)
#define VA_FLAG_RIGGED              (1u << 10)

/* Conservative compile-time upper bounds for static/stack `.bss` arenas in zero-alloc C firmware.
 * Dynamic callers may also query exact byte counts via `va_stream_work_bytes()` /
 * `va_stream_codec_work_bytes()`. */
#define VA_STREAM_WORK_BYTES(cell_count, override_count) \
    ((size_t)(cell_count) * 16u + (size_t)(override_count) * 512u + 64u)

#define VA_STREAM_CODEC_WORK_BYTES(cell_count, override_count, lz4_bytes, max_cmds, max_contours) \
    (VA_STREAM_WORK_BYTES((cell_count), (override_count)) + 256u + (size_t)(lz4_bytes) +          \
     (size_t)(max_cmds) * 96u + (size_t)(max_contours) * 16u + 128u)

/* Fixed-width integer ABI types keep struct layouts and status pointers identical
 * even when embedded C toolchains compile with `-fshort-enums`. */
typedef int32_t va_status_t;
enum {
    VA_OK                      =  0,
    VA_ERR_NULL_PTR            = -1,
    VA_ERR_INVALID_ARG         = -2,
    VA_ERR_CORRUPT_ASSET       = -3,
    VA_ERR_UNSUPPORTED_VERSION = -4,
    VA_ERR_UNSUPPORTED_PAYLOAD = -5,
    VA_ERR_BUFFER_TOO_SMALL    = -6,
    VA_ERR_NOT_RIGGED          = -7,
    VA_ERR_FEATURE_DISABLED    = -8
};

typedef uint32_t va_pixel_format_t;
enum {
    VA_PIXEL_RGB565_LE         = 0,
    VA_PIXEL_RGB565_BE         = 1,
    VA_PIXEL_RGBA8888_PREMUL   = 2,
    VA_PIXEL_RGBA8888_STRAIGHT = 3,
    VA_PIXEL_ALPHA8            = 4
};

typedef uint32_t va_payload_kind_t;
enum {
    VA_PAYLOAD_VECTOR       = 0,
    VA_PAYLOAD_BAKED_FRAMES = 1,
    VA_PAYLOAD_RIGGED       = 2
};

typedef uint32_t va_texture_filter_t;
enum {
    VA_FILTER_NEAREST       = 0,
    VA_FILTER_BILINEAR      = 1,
    VA_FILTER_BILINEAR_FAST = 2
};

typedef struct va_asset_info_t {
    uint8_t           schema_version;
    uint8_t           codec_byte;
    uint16_t          flags;
    va_payload_kind_t payload_kind;
    float             view_box[4];
    float             width;
    float             height;
    float             duration_ms;
    uint32_t          frame_count;
    uint32_t          node_count;
    uint32_t          track_count;
    uint8_t           loops;
    uint8_t           is_streamable;
    uint8_t           requires_codec_scratch;
    uint8_t           reserved;
} va_asset_info_t;

typedef struct va_surface_t {
    va_pixel_format_t format;
    uint32_t          width;
    uint32_t          height;
    uint32_t          stride_bytes; /* 0 = tight row stride (width * bytes_per_pixel) */
    void             *pixels;
} va_surface_t;

typedef struct va_render_opts_t {
    uint32_t time_ms;
    uint8_t  use_time_ms;
    uint8_t  has_color;
    uint8_t  color_r;
    uint8_t  color_g;
    uint8_t  color_b;
    uint8_t  apply_bleed;
    uint8_t  reserved[2];
    float    stroke_width; /* <= 0.0f keeps authored stroke widths; > 0.0f overrides in SVG units */
} va_render_opts_t;

typedef struct va_rig_render_opts_t {
    va_texture_filter_t filter;
    uint8_t             has_color;
    uint8_t             color_r;
    uint8_t             color_g;
    uint8_t             color_b;
} va_rig_render_opts_t;

typedef struct va_rig_param_info_t {
    const uint8_t *name_ptr; /* UTF-8 bytes (not NUL-terminated; length is `name_len`) */
    size_t         name_len;
    float          min[2];
    float          max[2];
    float          default_val[2];
    uint8_t        is_2d;
    uint8_t        reserved[3];
} va_rig_param_info_t;

typedef void (*va_span_fn)(
    uint32_t y,
    uint32_t x,
    uint32_t len,
    uint8_t  r,
    uint8_t  g,
    uint8_t  b,
    uint8_t  a,
    uint8_t  coverage,
    void    *user_data
);

/* Zero-allocation Flash/ROM streaming handle placed on stack or `.bss`. */
typedef struct va_stream_scratch_t {
    uint32_t magic;
    uint32_t has_codec;
    void    *cells_ptr;
    size_t   cell_count;
    void    *overrides_ptr;
    size_t   override_count;
    void    *codec_ptr;
    uint8_t *clip_ptr;
    size_t   clip_bytes;
} va_stream_scratch_t;

/* Opaque handles available when built with `alloc` / `rig` features. */
typedef struct va_asset_t        va_asset_t;
typedef struct va_scratch_t      va_scratch_t;
typedef struct va_eval_scene_t   va_eval_scene_t;
typedef struct va_rig_t          va_rig_t;
typedef struct va_rig_scratch_t  va_rig_scratch_t;
typedef struct va_prepared_rig_t va_prepared_rig_t;

/* --------------------------------------------------------------------------
 * Common Metadata & Pixel Helpers (Always Available, Zero-Alloc)
 * -------------------------------------------------------------------------- */

uint32_t             va_abi_version(void);
const char          *va_status_str(va_status_t status);
va_render_opts_t     va_render_opts_default(void);
va_rig_render_opts_t va_rig_render_opts_default(void);

va_status_t va_inspect_asset(
    const uint8_t   *va_bytes,
    size_t           va_len,
    va_asset_info_t *out_info
);

va_status_t va_surface_clear(
    const va_surface_t *surface,
    uint8_t             r,
    uint8_t             g,
    uint8_t             b,
    uint8_t             a
);

uint16_t va_rgb888_to_rgb565(uint8_t r, uint8_t g, uint8_t b);
void     va_rgb565_to_rgb888(uint16_t rgb565, uint8_t out_rgb[3]);

/* --------------------------------------------------------------------------
 * Tier 1: Zero-Allocation Bare-Metal Flash/ROM Streaming (Always Available)
 * -------------------------------------------------------------------------- */

size_t va_stream_work_bytes(size_t cell_count, size_t override_count);

size_t va_stream_codec_work_bytes(
    size_t cell_count,
    size_t override_count,
    size_t lz4_bytes,
    size_t max_frame_cmds,
    size_t max_contours
);

va_status_t va_stream_scratch_init(
    va_stream_scratch_t *out_scratch,
    void                *work_mem,
    size_t               work_bytes,
    size_t               cell_count,
    size_t               override_count
);

va_status_t va_stream_scratch_init_with_codec(
    va_stream_scratch_t *out_scratch,
    void                *work_mem,
    size_t               work_bytes,
    size_t               cell_count,
    size_t               override_count,
    size_t               lz4_bytes,
    size_t               max_frame_cmds,
    size_t               max_contours
);

va_status_t va_stream_scratch_invalidate_codec(va_stream_scratch_t *scratch);

/* Optional `tile_width * tile_height` Alpha8 clip mask scratch buffer enabling zero-heap
 * streaming of vector assets with single-level `<clipPath>` elements. Pass `(NULL, 0)` to detach. */
va_status_t va_stream_scratch_set_clip_buf(
    va_stream_scratch_t *scratch,
    uint8_t             *clip_buf,
    size_t               clip_bytes
);

va_status_t va_render_stream(
    const uint8_t          *va_bytes,
    size_t                  va_len,
    const va_render_opts_t *opts,
    const va_surface_t     *surface,
    va_stream_scratch_t    *scratch
);

va_status_t va_render_stream_tile(
    const uint8_t          *va_bytes,
    size_t                  va_len,
    uint32_t                full_width,
    uint32_t                full_height,
    int32_t                 tile_x,
    int32_t                 tile_y,
    const va_render_opts_t *opts,
    const va_surface_t     *surface,
    va_stream_scratch_t    *scratch
);

va_status_t va_render_stream_tile_spans(
    const uint8_t          *va_bytes,
    size_t                  va_len,
    uint32_t                full_width,
    uint32_t                full_height,
    int32_t                 tile_x,
    int32_t                 tile_y,
    uint32_t                tile_width,
    uint32_t                tile_height,
    const va_render_opts_t *opts,
    va_stream_scratch_t    *scratch,
    va_span_fn              span_cb,
    void                   *user_data
);

/* --------------------------------------------------------------------------
 * Tier 2: Full Vector & Lottie Compositor + Multi-Core Bands (`alloc` feature)
 * -------------------------------------------------------------------------- */

va_asset_t *va_asset_decode(
    const uint8_t *va_bytes,
    size_t         va_len,
    va_status_t   *out_status
);
void        va_asset_free(va_asset_t *asset);
va_status_t va_asset_get_info(const va_asset_t *asset, va_asset_info_t *out_info);

va_scratch_t *va_scratch_new(size_t cell_count, size_t mask_buffers, size_t mask_bytes);
va_status_t   va_scratch_reserve_pixmap(va_scratch_t *scratch, size_t bytes);
void          va_scratch_free(va_scratch_t *scratch);

va_status_t va_render_asset(
    const va_asset_t       *asset,
    const va_render_opts_t *opts,
    const va_surface_t     *surface,
    va_scratch_t           *scratch
);

va_status_t va_render_asset_tile(
    const va_asset_t       *asset,
    uint32_t                full_width,
    uint32_t                full_height,
    int32_t                 tile_x,
    int32_t                 tile_y,
    const va_render_opts_t *opts,
    const va_surface_t     *surface,
    va_scratch_t           *scratch
);

va_status_t va_render_asset_spans(
    const va_asset_t       *asset,
    uint32_t                width,
    uint32_t                height,
    const va_render_opts_t *opts,
    va_scratch_t           *scratch,
    va_span_fn              span_cb,
    void                   *user_data
);

va_eval_scene_t *va_eval_scene_new(void);
void             va_eval_scene_free(va_eval_scene_t *eval);

va_status_t va_asset_eval(
    const va_asset_t       *asset,
    const va_render_opts_t *opts,
    uint32_t                full_width,
    uint32_t                full_height,
    uint32_t                strip_height,
    va_eval_scene_t        *eval
);

va_status_t va_render_evaluated_tile(
    const va_asset_t       *asset,
    const va_eval_scene_t  *eval,
    uint32_t                full_width,
    uint32_t                full_height,
    int32_t                 tile_x,
    int32_t                 tile_y,
    const va_render_opts_t *opts,
    const va_surface_t     *surface,
    va_scratch_t           *scratch
);

/* Available when `svg` feature is enabled: */
char *va_emit_svg(const va_asset_t *asset, const va_render_opts_t *opts, size_t *out_len);
void  va_string_free(char *s);

/* --------------------------------------------------------------------------
 * Tier 3: Interactive 2D Character Rigging — Route A & Route B (`rig` feature)
 * -------------------------------------------------------------------------- */

va_rig_t         *va_rig_new(const va_asset_t *asset, va_status_t *out_status);
void              va_rig_free(va_rig_t *rig);
va_rig_scratch_t *va_rig_scratch_new(size_t vector_cell_count);
void              va_rig_scratch_free(va_rig_scratch_t *scratch);

va_status_t va_rig_reset(va_rig_t *rig, const va_asset_t *asset);
va_status_t va_rig_set_gaze(va_rig_t *rig, float gaze_x, float gaze_y);
va_status_t va_rig_set_mouth(va_rig_t *rig, float openness);
va_status_t va_rig_set_blink(va_rig_t *rig, float closed);
va_status_t va_rig_set_auto_blink(va_rig_t *rig, uint8_t enabled);
va_status_t va_rig_set_auto_breath(va_rig_t *rig, uint8_t enabled, float manual_value);
va_status_t va_rig_set_physics_enabled(va_rig_t *rig, uint8_t enabled);
va_status_t va_rig_trigger_impulse(
    va_rig_t         *rig,
    const va_asset_t *asset,
    float             impulse_x,
    float             impulse_y
);

size_t      va_rig_param_count(const va_asset_t *asset);
va_status_t va_rig_param_info(
    const va_asset_t    *asset,
    size_t               param_idx,
    va_rig_param_info_t *out_info
);
int32_t     va_rig_find_param(const va_asset_t *asset, const char *name_cstr);
va_status_t va_rig_set_param(
    va_rig_t         *rig,
    const va_asset_t *asset,
    size_t            param_idx,
    float             x,
    float             y
);

va_status_t va_rig_step(va_rig_t *rig, const va_asset_t *asset, float dt_secs);

va_status_t va_rig_render(
    const va_rig_t             *rig,
    const va_asset_t           *asset,
    const va_rig_render_opts_t *opts,
    const va_surface_t         *surface,
    va_rig_scratch_t           *scratch
);

va_status_t va_rig_render_tile(
    const va_rig_t             *rig,
    const va_asset_t           *asset,
    uint32_t                    full_width,
    uint32_t                    full_height,
    int32_t                     tile_x,
    int32_t                     tile_y,
    const va_rig_render_opts_t *opts,
    const va_surface_t         *surface,
    va_rig_scratch_t           *scratch
);

va_prepared_rig_t *va_prepared_rig_new(void);
void               va_prepared_rig_free(va_prepared_rig_t *prep);

va_status_t va_prepared_rig_prepare(
    va_prepared_rig_t          *prep,
    const va_rig_t             *rig,
    const va_asset_t           *asset,
    uint32_t                    full_width,
    uint32_t                    full_height,
    uint32_t                    strip_height,
    const va_rig_render_opts_t *opts
);

va_status_t va_prepared_rig_render_tile(
    const va_prepared_rig_t    *prep,
    const va_rig_t             *rig,
    const va_asset_t           *asset,
    int32_t                     tile_x,
    int32_t                     tile_y,
    const va_rig_render_opts_t *opts,
    const va_surface_t         *surface,
    va_rig_scratch_t           *scratch
);

#ifdef __cplusplus
}
#endif

#endif /* VECANIM_H */
