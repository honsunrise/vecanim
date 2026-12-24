use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn staticlib_filename() -> &'static str {
    if cfg!(all(target_os = "windows", target_env = "msvc")) {
        "vecanim_c.lib"
    } else {
        "libvecanim_c.a"
    }
}

#[test]
fn c99_and_cxx17_link_and_render_all_tiers_end_to_end() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = workspace_root();
    let include_dir = manifest_dir.join("include");
    let header_path = include_dir.join("vecanim.h");
    let c_src = manifest_dir.join("tests/firmware_e2e.c");

    let out_dir = root.join("target/vecanim_c_e2e_test");
    fs::create_dir_all(&out_dir).expect("create temp test output dir");

    // 1. Verify C++17 header compatibility (`extern "C"`, strict pedantic warnings + `-fshort-enums`).
    let cxx = env::var("CXX").unwrap_or_else(|_| "c++".to_string());
    for extra_flag in ["-fno-short-enums", "-fshort-enums"] {
        let cxx_status = Command::new(&cxx)
            .args([
                "-std=c++17",
                extra_flag,
                "-Wall",
                "-Wextra",
                "-Werror",
                "-pedantic",
                "-fsyntax-only",
                "-x",
                "c++",
            ])
            .arg(&header_path)
            .status()
            .expect("invoke C++17 compiler on vecanim.h");
        assert!(
            cxx_status.success(),
            "vecanim.h must pass strict C++17 ({extra_flag}) -Wall -Wextra -Werror"
        );
    }

    // 2. Build full-featured `libvecanim_c.a` (Tier 1 + Tier 2 + Tier 3) and link with C99 executable.
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let full_target_dir = out_dir.join("cargo_full");
    let status = Command::new(&cargo)
        .args(["build", "--manifest-path"])
        .arg(manifest_dir.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&full_target_dir)
        .status()
        .expect("build full vecanim-c staticlib");
    assert!(status.success(), "cargo build vecanim-c failed");

    let full_lib = full_target_dir.join("debug").join(staticlib_filename());
    assert!(full_lib.is_file(), "expected staticlib at {}", full_lib.display());

    let cc = env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let full_exe = out_dir.join("firmware_e2e_full");
    let mut cc_cmd = Command::new(&cc);
    cc_cmd
        .args([
            "-std=c99",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-pedantic",
            "-I",
        ])
        .arg(&include_dir)
        .arg(&c_src)
        .arg(&full_lib)
        .arg("-o")
        .arg(&full_exe);
    if cfg!(target_os = "linux") {
        cc_cmd.args(["-lpthread", "-ldl", "-lm"]);
    }
    let cc_status = cc_cmd.status().expect("compile & link C99 firmware_e2e");
    assert!(cc_status.success(), "C99 compilation or linking against libvecanim_c.a failed");

    let tab5_va = root.join("examples/assets/va");
    let site_va = root.join("site/assets/va");
    let run_out = Command::new(&full_exe)
        .arg(tab5_va.join("line_cloud_sync.va"))
        .arg(site_va.join("bad_apple.va"))
        .arg(tab5_va.join("layered_folder.va"))
        .arg(tab5_va.join("puppet_vector.va"))
        .arg(tab5_va.join("puppet_mesh.va"))
        .output()
        .expect("execute C99 firmware_e2e_full binary");
    assert!(
        run_out.status.success(),
        "firmware_e2e_full failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr),
    );

    // 2b. Compile and execute `firmware_e2e.c` with `-fshort-enums` (common embedded ARM/GCC flag)
    //     against the SAME `libvecanim_c.a` to prove fixed-width FFI enum ABI immunity!
    let short_enum_exe = out_dir.join("firmware_e2e_short_enums");
    let mut cc_short = Command::new(&cc);
    cc_short
        .args([
            "-std=c99",
            "-fshort-enums",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-pedantic",
            "-I",
        ])
        .arg(&include_dir)
        .arg(&c_src)
        .arg(&full_lib)
        .arg("-o")
        .arg(&short_enum_exe);
    if cfg!(target_os = "linux") {
        cc_short.args(["-lpthread", "-ldl", "-lm"]);
    }
    assert!(
        cc_short.status().expect("compile C99 -fshort-enums").success(),
        "C99 -fshort-enums compilation against libvecanim_c.a failed"
    );
    let run_short = Command::new(&short_enum_exe)
        .arg(tab5_va.join("line_cloud_sync.va"))
        .arg(site_va.join("bad_apple.va"))
        .arg(tab5_va.join("layered_folder.va"))
        .arg(tab5_va.join("puppet_vector.va"))
        .arg(tab5_va.join("puppet_mesh.va"))
        .output()
        .expect("execute C99 -fshort-enums binary");
    assert!(
        run_short.status.success(),
        "firmware_e2e_short_enums failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_short.stdout),
        String::from_utf8_lossy(&run_short.stderr),
    );

    // 3. Build 100% `#![no_std]` zero-alloc bare-metal `libvecanim_c.a` (`--no-default-features --features c-panic`)
    //    and link + execute `firmware_e2e.c` (`-DVA_ZERO_ALLOC_ONLY`) with zero Rust std runtime!
    let noalloc_target_dir = out_dir.join("cargo_noalloc");
    let noalloc_status = Command::new(&cargo)
        .args(["build", "--manifest-path"])
        .arg(manifest_dir.join("Cargo.toml"))
        .args([
            "--no-default-features",
            "--features",
            "c-panic",
            "--config",
            "profile.dev.panic=\"abort\"",
            "--target-dir",
        ])
        .arg(&noalloc_target_dir)
        .status()
        .expect("build zero-alloc no_std vecanim-c staticlib");
    assert!(noalloc_status.success(), "zero-alloc no_std vecanim-c build failed");

    let noalloc_lib = noalloc_target_dir.join("debug").join(staticlib_filename());
    let noalloc_exe = out_dir.join("firmware_e2e_noalloc");
    let mut cc_noalloc = Command::new(&cc);
    cc_noalloc
        .args([
            "-std=c99",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-pedantic",
            "-DVA_ZERO_ALLOC_ONLY",
            "-I",
        ])
        .arg(&include_dir)
        .arg(&c_src)
        .arg(&noalloc_lib)
        .arg("-o")
        .arg(&noalloc_exe);
    if cfg!(unix) {
        cc_noalloc.arg("-lm");
    }
    let cc_noalloc_status = cc_noalloc.status().expect("compile & link zero-alloc C99 binary");
    assert!(
        cc_noalloc_status.success(),
        "zero-alloc no_std staticlib must link cleanly with plain C99 + libm only"
    );

    let run_noalloc = Command::new(&noalloc_exe)
        .arg(tab5_va.join("line_cloud_sync.va"))
        .arg(site_va.join("bad_apple.va"))
        .output()
        .expect("execute zero-alloc C99 binary");
    assert!(
        run_noalloc.status.success(),
        "firmware_e2e_noalloc failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_noalloc.stdout),
        String::from_utf8_lossy(&run_noalloc.stderr),
    );

    // 4. Build `#![no_std]` C-malloc-backed `libvecanim_c.a` (`--no-default-features --features alloc,rig,svg,c-allocator,c-panic`)
    //    and link + execute the FULL 3-tier suite (including Sora + Aka Live2D rigs!) using only C's `malloc`/`free`!
    let cmalloc_target_dir = out_dir.join("cargo_cmalloc");
    let cmalloc_status = Command::new(&cargo)
        .args(["build", "--manifest-path"])
        .arg(manifest_dir.join("Cargo.toml"))
        .args([
            "--no-default-features",
            "--features",
            "alloc,rig,svg,c-allocator,c-panic",
            "--config",
            "profile.dev.panic=\"abort\"",
            "--target-dir",
        ])
        .arg(&cmalloc_target_dir)
        .status()
        .expect("build no_std c-allocator vecanim-c staticlib");
    assert!(cmalloc_status.success(), "no_std c-allocator vecanim-c build failed");

    let cmalloc_lib = cmalloc_target_dir.join("debug").join(staticlib_filename());
    let cmalloc_exe = out_dir.join("firmware_e2e_cmalloc");
    let mut cc_cmalloc = Command::new(&cc);
    cc_cmalloc
        .args([
            "-std=c99",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-pedantic",
            "-I",
        ])
        .arg(&include_dir)
        .arg(&c_src)
        .arg(&cmalloc_lib)
        .arg("-o")
        .arg(&cmalloc_exe);
    if cfg!(unix) {
        cc_cmalloc.arg("-lm");
    }
    let cc_cmalloc_status = cc_cmalloc
        .status()
        .expect("compile & link no_std c-allocator C99 binary");
    assert!(
        cc_cmalloc_status.success(),
        "no_std c-allocator staticlib must link cleanly with plain C99 libc + libm only"
    );

    let run_cmalloc = Command::new(&cmalloc_exe)
        .arg(tab5_va.join("line_cloud_sync.va"))
        .arg(site_va.join("bad_apple.va"))
        .arg(tab5_va.join("layered_folder.va"))
        .arg(tab5_va.join("puppet_vector.va"))
        .arg(tab5_va.join("puppet_mesh.va"))
        .output()
        .expect("execute no_std c-allocator C99 binary");
    assert!(
        run_cmalloc.status.success(),
        "firmware_e2e_cmalloc failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_cmalloc.stdout),
        String::from_utf8_lossy(&run_cmalloc.stderr),
    );
}

#[cfg(unix)]
#[test]
fn package_install_pkgconfig_cmake_and_vecanimc_e2e() {
    let root = workspace_root();
    let work = root.join("target/vecanim_c_sdk_e2e");
    let _ = fs::remove_dir_all(&work);
    let dist_dir = work.join("dist");
    let custom_target_dir = work.join("custom_cargo_target");
    // Use an ampersand in the install prefix to verify `install.sh` never corrupts `prefix=` via sed `&`!
    let prefix_dir = work.join("prefix_R&D_sdk");
    let consumer_dir = work.join("consumer");
    fs::create_dir_all(&consumer_dir).expect("create consumer dir");

    // 1. Package relocatable C SDK archive with a custom `CARGO_TARGET_DIR`.
    let pkg_status = Command::new("sh")
        .env("CARGO_TARGET_DIR", &custom_target_dir)
        .arg(root.join("scripts/package-c-sdk.sh"))
        .arg("--out-dir")
        .arg(&dist_dir)
        .status()
        .expect("run scripts/package-c-sdk.sh");
    assert!(pkg_status.success(), "package-c-sdk.sh with CARGO_TARGET_DIR failed");

    let archive = fs::read_dir(&dist_dir)
        .expect("read dist dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with(".tar.gz"))
        .expect("expected .tar.gz SDK archive");

    // 1b. Verify `install.sh` rejects an archive whose `.sha256` sidecar has a mismatched digest.
    let bad_dir = work.join("bad_checksum");
    fs::create_dir_all(&bad_dir).expect("create bad_checksum dir");
    let bad_archive = bad_dir.join(archive.file_name().unwrap());
    fs::copy(&archive, &bad_archive).expect("copy archive");
    fs::write(
        format!("{}.sha256", bad_archive.display()),
        "0000000000000000000000000000000000000000000000000000000000000000  tampered.tar.gz\n",
    )
    .expect("write tampered sha256");
    let bad_inst = Command::new("sh")
        .arg(root.join("scripts/install.sh"))
        .arg("--archive")
        .arg(&bad_archive)
        .arg("--prefix")
        .arg(work.join("bad_prefix"))
        .output()
        .expect("run install.sh on tampered sha256");
    assert!(
        !bad_inst.status.success(),
        "install.sh must fail when SHA-256 digest mismatches"
    );

    // 2. Pre-seed a stale `libvecanim_zero_alloc.a` garbage file in `prefix_dir/lib` to verify
    //    `scripts/install.sh` cleans old SDK staticlib variants before installing the new package!
    fs::create_dir_all(prefix_dir.join("lib")).expect("create prefix/lib");
    fs::write(prefix_dir.join("lib/libvecanim_zero_alloc.a"), b"STALE_MCU_ZERO_ALLOC_ARCHIVE")
        .expect("seed stale zero_alloc archive");

    // Install via `scripts/install.sh --archive ... --prefix ...` (valid `.sha256` sidecar verified!).
    let inst_status = Command::new("sh")
        .arg(root.join("scripts/install.sh"))
        .arg("--archive")
        .arg(&archive)
        .arg("--prefix")
        .arg(&prefix_dir)
        .status()
        .expect("run scripts/install.sh");
    assert!(inst_status.success(), "install.sh failed");

    assert!(prefix_dir.join("include/vecanim.h").is_file());
    assert!(prefix_dir.join("lib/libvecanim.a").is_file());
    assert!(
        !prefix_dir.join("lib/libvecanim_zero_alloc.a").exists(),
        "install.sh must remove stale libvecanim_zero_alloc.a from target prefix"
    );
    assert!(prefix_dir.join("lib/pkgconfig/vecanim.pc").is_file());
    assert!(prefix_dir.join("lib/cmake/vecanim/vecanimConfig.cmake").is_file());
    let vecanimc_bin = prefix_dir.join("bin/vecanimc");
    assert!(vecanimc_bin.is_file());

    // 3. Compile an SVG (including `*/` in filename!) directly into a C99 header using `vecanimc`,
    //    and verify invalid `--gop` (>64 or 0) and reserved C/C++ `--symbol` arguments are rejected.
    for bad_args in [
        &["--gop", "0"][..],
        &["--gop", "65"][..],
        &["--gop", "128"][..],
        &["--c-header", "--symbol", "123bad"][..],
        &["--c-header", "--symbol", "int"][..],
        &["--c-header", "--symbol", "NULL"][..],
        &["--c-header", "--symbol", "and"][..],
        &["--c-header", "--symbol", "uint8_t"][..],
        &["--c-header", "--symbol", "size_t"][..],
        &["--c-header", "--symbol", "__RESERVED"][..],
        &["--c-header", "--symbol", "_Reserved"][..],
        &["--c-header", "--symbol", "ICON_LEN"][..],
        &["--c-header", "--symbol", "VECANIM_ASSET_ALIGN"][..],
    ] {
        let svg_tmp = consumer_dir.join("tmp.svg");
        fs::write(&svg_tmp, "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'/>").unwrap();
        let bad_out = Command::new(&vecanimc_bin)
            .arg(&svg_tmp)
            .args(bad_args)
            .arg("-o")
            .arg(consumer_dir.join("bad_out.h"))
            .output()
            .expect("invoke vecanimc with invalid args");
        assert!(!bad_out.status.success(), "vecanimc must reject invalid args {bad_args:?}");
    }

    let svg_path = consumer_dir.join("badge*/comment_test.svg");
    fs::create_dir_all(svg_path.parent().unwrap()).unwrap();
    let hdr_path = consumer_dir.join("badge_va.h");
    fs::write(
        &svg_path,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <circle cx="16" cy="16" r="12" fill="currentColor"/>
</svg>"#,
    )
    .expect("write test svg");
    let cli_status = Command::new(&vecanimc_bin)
        .arg(&svg_path)
        .args(["--c-header", "--symbol", "BADGE_ICON_VA", "-o"])
        .arg(&hdr_path)
        .status()
        .expect("run vecanimc --c-header");
    assert!(cli_status.success(), "vecanimc --c-header failed");

    let c_main = consumer_dir.join("main.c");
    let clip_svg_path = consumer_dir.join("clipped_half.svg");
    let clip_hdr_path = consumer_dir.join("clipped_va.h");
    fs::write(
        &clip_svg_path,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><clipPath id="left"><rect x="0" y="0" width="16" height="32"/></clipPath></defs>
  <rect x="0" y="0" width="32" height="32" fill="#ff0000" clip-path="url(#left)"/>
</svg>"##,
    )
    .expect("write clipped_half.svg");
    assert!(
        Command::new(&vecanimc_bin)
            .arg(&clip_svg_path)
            .args(["--c-header", "--symbol", "CLIPPED_HALF_VA", "-o"])
            .arg(&clip_hdr_path)
            .status()
            .expect("compile clipped_half.svg")
            .success()
    );

    let faint_svg_path = consumer_dir.join("faint_overlay.svg");
    let faint_hdr_path = consumer_dir.join("faint_va.h");
    fs::write(
        &faint_svg_path,
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
  <rect x="0" y="0" width="5.25" height="16" fill="#ffffff" fill-opacity="0.004"/>
</svg>"##,
    )
    .expect("write faint_overlay.svg");
    assert!(
        Command::new(&vecanimc_bin)
            .arg(&faint_svg_path)
            .args(["--c-header", "--symbol", "FAINT_OVERLAY_VA", "-o"])
            .arg(&faint_hdr_path)
            .status()
            .expect("compile faint_overlay.svg")
            .success()
    );

    // Stream caps E2E assets: nested clip (unsupported), multi-shape translucent group (unsupported),
    // and single-leaf translucent group (foldable -> supported!).
    for (fname, sym, hdr, svg) in [
        (
            "nested_clip.svg",
            "NESTED_CLIP_VA",
            "nested_clip_va.h",
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs>
    <clipPath id="c1"><rect x="0" y="0" width="24" height="32"/></clipPath>
    <clipPath id="c2"><rect x="0" y="0" width="32" height="24"/></clipPath>
  </defs>
  <g clip-path="url(#c1)"><g clip-path="url(#c2)"><rect width="32" height="32" fill="#ff0000"/></g></g>
</svg>"##,
        ),
        (
            "multi_op.svg",
            "MULTI_OP_VA",
            "multi_op_va.h",
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <g opacity="0.5">
    <rect x="0" y="0" width="20" height="20" fill="#ff0000"/>
    <rect x="12" y="12" width="20" height="20" fill="#00ff00"/>
  </g>
</svg>"##,
        ),
        (
            "single_op.svg",
            "SINGLE_OP_VA",
            "single_op_va.h",
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <g opacity="0.5"><rect x="4" y="4" width="24" height="24" fill="#ff0000"/></g>
</svg>"##,
        ),
    ] {
        let sp = consumer_dir.join(fname);
        let hp = consumer_dir.join(hdr);
        fs::write(&sp, svg).expect("write stream cap svg");
        assert!(
            Command::new(&vecanimc_bin)
                .arg(&sp)
                .args(["--c-header", "--symbol", sym, "-o"])
                .arg(&hp)
                .status()
                .expect("vecanimc stream cap asset")
                .success()
        );
    }

    // Verify `vecanimc --symbol` rejects `<stdint.h>`/`<stddef.h>` macro collisions (`UINT8_MAX`,
    // `SIZE_MAX`, `INT_FAST32_MIN`, `UINT64_C`) while allowing C++ contextual identifiers `final` and `override`.
    for bad_sym in [
        "UINT8_MAX",
        "SIZE_MAX",
        "INT_FAST32_MIN",
        "UINT64_C",
        "PTRDIFF_MAX",
    ] {
        let bad_status = Command::new(&vecanimc_bin)
            .arg(&faint_svg_path)
            .args(["--c-header", "--symbol", bad_sym, "-o"])
            .arg(consumer_dir.join("rejected_macro.h"))
            .status()
            .expect("invoke vecanimc with reserved macro symbol");
        assert!(!bad_status.success(), "vecanimc must reject reserved macro '{bad_sym}'");
    }
    for ctx_sym in ["final", "override"] {
        let ctx_hdr = consumer_dir.join(format!("{ctx_sym}_sym.h"));
        assert!(
            Command::new(&vecanimc_bin)
                .arg(&faint_svg_path)
                .args(["--c-header", "--symbol", ctx_sym, "-o"])
                .arg(&ctx_hdr)
                .status()
                .expect("invoke vecanimc with contextual C++ identifier")
                .success(),
            "vecanimc must allow contextual C++ identifier '{ctx_sym}'"
        );
    }
    let ctx_cpp = consumer_dir.join("check_contextual_syms.cpp");
    fs::write(
        &ctx_cpp,
        "#include \"final_sym.h\"\n#include \"override_sym.h\"\nint check_ctx(void) { return (int)final[0] + (int)override[0]; }\n",
    )
    .expect("write check_contextual_syms.cpp");
    let cxx = env::var("CXX").unwrap_or_else(|_| "c++".to_string());
    assert!(
        Command::new(&cxx)
            .args([
                "-std=c++17",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-pedantic",
                "-fsyntax-only",
            ])
            .arg(&ctx_cpp)
            .status()
            .expect("C++17 syntax check contextual symbol headers")
            .success(),
        "generated headers for 'final' and 'override' must compile cleanly in C++17"
    );

    fs::write(
        &c_main,
        r#"#include <vecanim.h>
#include "badge_va.h"
#include "clipped_va.h"
#include "faint_va.h"
#include "nested_clip_va.h"
#include "multi_op_va.h"
#include "single_op_va.h"
#include "final_sym.h"
#include "override_sym.h"
#include <stdint.h>

static void noop_span_cb(uint32_t y, uint32_t x, uint32_t len,
                         uint8_t r, uint8_t g, uint8_t b, uint8_t a,
                         uint8_t cov, void *ud) {
    (void)y; (void)x; (void)len; (void)r; (void)g; (void)b; (void)a; (void)cov;
    (*(size_t *)ud)++;
}

static uint8_t s_work[VA_STREAM_WORK_BYTES(512, 16)] __attribute__((aligned(16)));
static uint8_t s_clip[32 * 32];

int main(void) {
    va_asset_info_t info;
    va_stream_scratch_t sc;
    uint16_t fb[32 * 32];
    va_surface_t surf = { VA_PIXEL_RGB565_LE, 32, 32, 0, fb };
    va_render_opts_t opts = va_render_opts_default();
    size_t i, lit = 0;

    if (va_inspect_asset(BADGE_ICON_VA, BADGE_ICON_VA_LEN, &info) != VA_OK) return 1;
    if (va_stream_scratch_init(&sc, s_work, sizeof(s_work), 512, 16) != VA_OK) return 2;
    opts.has_color = 1;
    opts.color_r = 0x34;
    opts.color_g = 0xD3;
    opts.color_b = 0x99;
    if (va_surface_clear(&surf, 0, 0, 0, 255) != VA_OK) return 3;
    if (va_render_stream(BADGE_ICON_VA, BADGE_ICON_VA_LEN, &opts, &surf, &sc) != VA_OK) return 4;
    for (i = 0; i < 32 * 32; ++i) {
        if (fb[i] != 0) lit++;
    }
    if (lit <= 200) return 5;

    /* `<clipPath>` asset must report `is_streamable == 0` for zero-clip-buffer streaming,
       reject `va_render_stream` without a clip buffer (`VA_ERR_BUFFER_TOO_SMALL`),
       and clip the right half (`x >= 16`) accurately once `s_clip` is attached! */
    if (va_inspect_asset(CLIPPED_HALF_VA, CLIPPED_HALF_VA_LEN, &info) != VA_OK) return 6;
    if (info.is_streamable != 0) return 7;
    if (va_surface_clear(&surf, 0, 0, 0, 255) != VA_OK) return 8;
    if (va_render_stream(CLIPPED_HALF_VA, CLIPPED_HALF_VA_LEN, NULL, &surf, &sc) != VA_ERR_BUFFER_TOO_SMALL) return 9;
    if (va_stream_scratch_set_clip_buf(&sc, s_clip, sizeof(s_clip)) != VA_OK) return 10;
    if (va_render_stream(CLIPPED_HALF_VA, CLIPPED_HALF_VA_LEN, NULL, &surf, &sc) != VA_OK) return 11;
    if (fb[16 * 32 + 8] == 0) return 12;  /* left half painted red */
    if (fb[16 * 32 + 24] != 0) return 13; /* right half clipped to black! */

    /* Straight RGBA low-alpha background `[100, 50, 20, 1]` must stay untouched when
       an anti-aliased edge of `alpha = 1` (`0.004 * 255 = 1`) rounds `div255(1 * cov)` to 0! */
    {
        uint8_t srgba_buf[16 * 16 * 4];
        va_surface_t srgba = { VA_PIXEL_RGBA8888_STRAIGHT, 16, 16, 0, srgba_buf };
        va_render_opts_t fopts = va_render_opts_default();
        for (i = 0; i < 16 * 16; ++i) {
            srgba_buf[i * 4 + 0] = 100;
            srgba_buf[i * 4 + 1] = 50;
            srgba_buf[i * 4 + 2] = 20;
            srgba_buf[i * 4 + 3] = 1;
        }
        if (va_stream_scratch_set_clip_buf(&sc, NULL, 0) != VA_OK) return 14;
        (void)fopts;
        if (va_render_stream(FAINT_OVERLAY_VA, FAINT_OVERLAY_VA_LEN, NULL, &srgba, &sc) != VA_OK) return 15;
        /* Column x=5 has 0.25 px AA coverage (`cov = 64`) and `alpha = 1` (`div255(1 * 64) == 0`):
           `blend_solid_span` IS invoked on x=5, and `[100, 50, 20, 1]` must remain exact! */
        if (srgba_buf[(8 * 16 + 5) * 4 + 0] != 100 ||
            srgba_buf[(8 * 16 + 5) * 4 + 1] != 50  ||
            srgba_buf[(8 * 16 + 5) * 4 + 2] != 20  ||
            srgba_buf[(8 * 16 + 5) * 4 + 3] != 1) {
            return 16;
        }
    }

    /* Nested `<clipPath>` and multi-shape `<g opacity="0.5">` must report `is_streamable == 0`
       and return `VA_ERR_UNSUPPORTED_PAYLOAD` (even with `s_clip` attached), whereas single-leaf
       `<g opacity="0.5">` folds opacity cleanly and succeeds with `VA_OK`! */
    {
        size_t span_calls = 0;
        if (final_LEN == 0 || override_LEN == 0 || final[0] != override[0]) return 17;
        if (va_stream_scratch_set_clip_buf(&sc, s_clip, sizeof(s_clip)) != VA_OK) return 18;
        if (va_inspect_asset(NESTED_CLIP_VA, NESTED_CLIP_VA_LEN, &info) != VA_OK || info.is_streamable != 0) return 19;
        if (va_render_stream(NESTED_CLIP_VA, NESTED_CLIP_VA_LEN, NULL, &surf, &sc) != VA_ERR_UNSUPPORTED_PAYLOAD) return 20;
        if (va_render_stream_tile_spans(NESTED_CLIP_VA, NESTED_CLIP_VA_LEN, 32, 32, 0, 0, 32, 32, NULL, &sc, noop_span_cb, &span_calls) != VA_ERR_UNSUPPORTED_PAYLOAD) return 21;
        if (va_inspect_asset(MULTI_OP_VA, MULTI_OP_VA_LEN, &info) != VA_OK || info.is_streamable != 0) return 22;
        if (va_render_stream(MULTI_OP_VA, MULTI_OP_VA_LEN, NULL, &surf, &sc) != VA_ERR_UNSUPPORTED_PAYLOAD) return 23;
        if (va_render_stream_tile_spans(MULTI_OP_VA, MULTI_OP_VA_LEN, 32, 32, 0, 0, 32, 32, NULL, &sc, noop_span_cb, &span_calls) != VA_ERR_UNSUPPORTED_PAYLOAD) return 24;
        if (span_calls != 0) return 25;

        if (va_stream_scratch_set_clip_buf(&sc, NULL, 0) != VA_OK) return 26;
        if (va_inspect_asset(SINGLE_OP_VA, SINGLE_OP_VA_LEN, &info) != VA_OK || info.is_streamable != 1) return 27;
        if (va_surface_clear(&surf, 0, 0, 0, 255) != VA_OK) return 28;
        if (va_render_stream(SINGLE_OP_VA, SINGLE_OP_VA_LEN, NULL, &surf, &sc) != VA_OK) return 29;
        if (fb[16 * 32 + 16] == 0) return 30;
    }

    return 0;
}
"#,
    )
    .expect("write consumer main.c");

    // 4. Verify `pkg-config --cflags --static --libs vecanim` links `-lvecanim` cleanly.
    if Command::new("pkg-config").arg("--version").output().is_ok() {
        let pc_dir = prefix_dir.join("lib/pkgconfig");
        let cflags_out = Command::new("pkg-config")
            .env("PKG_CONFIG_PATH", &pc_dir)
            .args(["--cflags", "vecanim"])
            .output()
            .expect("pkg-config --cflags vecanim");
        assert!(cflags_out.status.success(), "pkg-config --cflags failed");
        let libs_out = Command::new("pkg-config")
            .env("PKG_CONFIG_PATH", &pc_dir)
            .args(["--static", "--libs", "vecanim"])
            .output()
            .expect("pkg-config --static --libs vecanim");
        assert!(libs_out.status.success(), "pkg-config --libs failed");

        let cflags_str = String::from_utf8_lossy(&cflags_out.stdout);
        let libs_str = String::from_utf8_lossy(&libs_out.stdout);
        let cflags_trimmed = cflags_str.trim();
        let libs_trimmed = libs_str.trim();
        assert!(libs_trimmed.contains("-lvecanim"), "expected -lvecanim in '{libs_trimmed}'");

        let cc = env::var("CC").unwrap_or_else(|_| "cc".to_string());
        let pc_exe = consumer_dir.join("consumer_pc");
        let sh_status = Command::new("sh")
            .env("CC_BIN", &cc)
            .env("MAIN_C", &c_main)
            .env("OUT_EXE", &pc_exe)
            .arg("-c")
            .arg(format!(
                "\"$CC_BIN\" -std=c99 -O2 -Wall -Wextra -Werror {cflags_trimmed} \"$MAIN_C\" {libs_trimmed} -o \"$OUT_EXE\""
            ))
            .status()
            .expect("compile via pkg-config shell expansion");
        assert!(sh_status.success());
        assert!(Command::new(&pc_exe).status().expect("run consumer_pc").success());
    }

    // 5. Verify CMake `find_package(vecanim REQUIRED)` + `vecanim::vecanim` against installed prefix.
    if Command::new("cmake").arg("--version").output().is_ok() {
        fs::write(
            consumer_dir.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.16)\n\
             project(va_consumer LANGUAGES C)\n\
             find_package(vecanim REQUIRED)\n\
             add_executable(consumer_cmake main.c)\n\
             target_link_libraries(consumer_cmake PRIVATE vecanim::vecanim)\n",
        )
        .expect("write consumer CMakeLists.txt");

        let cmake_build = consumer_dir.join("build");
        let cfg_ok = Command::new("cmake")
            .arg("-S")
            .arg(&consumer_dir)
            .arg("-B")
            .arg(&cmake_build)
            .arg(format!("-DCMAKE_PREFIX_PATH={}", prefix_dir.display()))
            .status()
            .expect("cmake configure consumer")
            .success();
        assert!(cfg_ok, "cmake find_package(vecanim REQUIRED) failed");

        let bld_ok = Command::new("cmake")
            .arg("--build")
            .arg(&cmake_build)
            .status()
            .expect("cmake build consumer")
            .success();
        assert!(bld_ok, "cmake build consumer failed");
        assert!(
            Command::new(cmake_build.join("consumer_cmake"))
                .status()
                .expect("run consumer_cmake")
                .success()
        );

        // 6. Verify standalone `crates/vecanim-c/CMakeLists.txt` with:
        //    - `VECANIM_PREBUILT_LIB` pointing to `libvecanim_c.a` (verifies `RENAME` to `libvecanim.a`),
        //    - multi-segment `CMAKE_INSTALL_LIBDIR=lib/multiarch`, AND
        //    - `cmake --install ... --prefix <relocated>` overriding the configure-time prefix!
        let prebuilt_src = work.join("libvecanim_c.a");
        fs::copy(prefix_dir.join("lib/libvecanim.a"), &prebuilt_src)
            .expect("stage libvecanim_c.a prebuilt test input");
        let sdk_cmake_bld = work.join("sdk_cmake_bld");
        let relocated_prefix = work.join("relocated_prefix");
        let sdk_cfg = Command::new("cmake")
            .arg("-S")
            .arg(root.join("crates/vecanim-c"))
            .arg("-B")
            .arg(&sdk_cmake_bld)
            .arg("-DCMAKE_INSTALL_PREFIX=/nonexistent/configure/prefix")
            .arg("-DCMAKE_INSTALL_LIBDIR=lib/multiarch")
            .arg(format!("-DVECANIM_PREBUILT_LIB={}", prebuilt_src.display()))
            .status()
            .expect("configure crates/vecanim-c CMake")
            .success();
        assert!(sdk_cfg, "crates/vecanim-c CMake configure failed");

        let sdk_inst = Command::new("cmake")
            .arg("--install")
            .arg(&sdk_cmake_bld)
            .arg("--prefix")
            .arg(&relocated_prefix)
            .status()
            .expect("cmake --install --prefix relocated")
            .success();
        assert!(sdk_inst, "cmake --install --prefix failed");
        assert!(
            relocated_prefix.join("lib/multiarch/libvecanim.a").is_file(),
            "VECANIM_PREBUILT_LIB must be installed & renamed to libvecanim.a"
        );

        if Command::new("pkg-config").arg("--version").output().is_ok() {
            let reloc_pc = Command::new("pkg-config")
                .env("PKG_CONFIG_PATH", relocated_prefix.join("lib/multiarch/pkgconfig"))
                .args(["--cflags", "--static", "--libs", "vecanim"])
                .output()
                .expect("pkg-config on relocated multiarch prefix");
            assert!(reloc_pc.status.success());
            let reloc_str = String::from_utf8_lossy(&reloc_pc.stdout);
            assert!(
                reloc_str.contains(&relocated_prefix.to_string_lossy().to_string())
                    && !reloc_str.contains("/nonexistent/configure/prefix"),
                "relocated vecanim.pc must resolve against relocated prefix, got: {reloc_str}"
            );
        }

        let multi_bld = work.join("consumer_multiarch_bld");
        assert!(
            Command::new("cmake")
                .arg("-S")
                .arg(&consumer_dir)
                .arg("-B")
                .arg(&multi_bld)
                .arg(format!(
                    "-Dvecanim_DIR={}",
                    relocated_prefix.join("lib/multiarch/cmake/vecanim").display()
                ))
                .status()
                .expect("configure consumer against multiarch relocated prefix")
                .success()
        );
        assert!(
            Command::new("cmake")
                .arg("--build")
                .arg(&multi_bld)
                .status()
                .expect("build consumer against multiarch relocated prefix")
                .success()
        );
        assert!(
            Command::new(multi_bld.join("consumer_cmake"))
                .status()
                .expect("run multiarch relocated consumer_cmake")
                .success()
        );

        // 7. Verify standalone `crates/vecanim-c/CMakeLists.txt` Cargo custom commands (`VERBATIM`
        //    quoting of `--config profile.release.panic="abort"`) in host `zero-alloc` and `c-allocator` modes!
        for mode in ["zero-alloc", "c-allocator"] {
            let mode_bld = work.join(format!("sdk_cmake_{mode}_bld"));
            assert!(
                Command::new("cmake")
                    .arg("-S")
                    .arg(root.join("crates/vecanim-c"))
                    .arg("-B")
                    .arg(&mode_bld)
                    .arg(format!("-DVECANIM_C_MODE={mode}"))
                    .status()
                    .expect("configure crates/vecanim-c mode")
                    .success(),
                "CMake configure in {mode} mode failed"
            );
            assert!(
                Command::new("cmake")
                    .arg("--build")
                    .arg(&mode_bld)
                    .status()
                    .expect("build crates/vecanim-c mode")
                    .success(),
                "CMake build in {mode} mode must preserve panic=\"abort\" quoting via VERBATIM"
            );
            assert!(mode_bld.join("lib/libvecanim.a").is_file());
        }
    }

    // 8. Verify `install.sh`:
    //    (a) rejects an archive missing primary `libvecanim.a` WITHOUT deleting an existing install,
    //    (b) installs cleanly into a `--prefix` containing spaces and links via `pkg-config`!
    let bad_stage = work.join("bad_archive_stage/vecanim-sdk-bad");
    fs::create_dir_all(bad_stage.join("include")).unwrap();
    fs::create_dir_all(bad_stage.join("lib/pkgconfig")).unwrap();
    fs::create_dir_all(bad_stage.join("lib/cmake/vecanim")).unwrap();
    fs::copy(prefix_dir.join("include/vecanim.h"), bad_stage.join("include/vecanim.h")).unwrap();
    fs::copy(
        prefix_dir.join("lib/pkgconfig/vecanim.pc"),
        bad_stage.join("lib/pkgconfig/vecanim.pc"),
    )
    .unwrap();
    fs::copy(
        prefix_dir.join("lib/cmake/vecanim/vecanimConfig.cmake"),
        bad_stage.join("lib/cmake/vecanim/vecanimConfig.cmake"),
    )
    .unwrap();
    fs::write(bad_stage.join("lib/libvecanim_zero_alloc.a"), b"dummy").unwrap();
    let bad_tar = work.join("bad_sdk.tar.gz");
    assert!(
        Command::new("tar")
            .arg("-czf")
            .arg(&bad_tar)
            .arg("-C")
            .arg(work.join("bad_archive_stage"))
            .arg("vecanim-sdk-bad")
            .status()
            .expect("pack bad_sdk.tar.gz")
            .success()
    );
    let bad_install = Command::new("sh")
        .arg(root.join("scripts/install.sh"))
        .arg("--archive")
        .arg(&bad_tar)
        .arg("--prefix")
        .arg(&prefix_dir)
        .status()
        .expect("run install.sh on bad archive");
    assert!(
        !bad_install.success(),
        "install.sh must reject archive missing primary libvecanim.a"
    );
    assert!(
        prefix_dir.join("lib/libvecanim.a").is_file(),
        "failed install.sh validation must not delete existing libvecanim.a"
    );

    let spaced_prefix = work.join("prefix with spaces");
    let archive_path = fs::read_dir(&dist_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .find(|p| p.to_string_lossy().ends_with(".tar.gz"))
        .expect("packaged .tar.gz archive");
    assert!(
        Command::new("sh")
            .arg(root.join("scripts/install.sh"))
            .arg("--archive")
            .arg(&archive_path)
            .arg("--prefix")
            .arg(&spaced_prefix)
            .status()
            .expect("install into prefix with spaces")
            .success()
    );
    if Command::new("pkg-config").arg("--version").output().is_ok() {
        let sp_pc_dir = spaced_prefix.join("lib/pkgconfig");
        let sp_flags = Command::new("pkg-config")
            .env("PKG_CONFIG_PATH", &sp_pc_dir)
            .args(["--cflags", "--static", "--libs", "vecanim"])
            .output()
            .expect("pkg-config on prefix with spaces");
        assert!(sp_flags.status.success());
        let sp_flags_str = String::from_utf8_lossy(&sp_flags.stdout);
        assert!(
            sp_flags_str.contains(r"prefix\ with\ spaces"),
            "pkg-config output must preserve escaped spaces, got: {sp_flags_str}"
        );
        let cc = env::var("CC").unwrap_or_else(|_| "cc".to_string());
        let sp_exe = consumer_dir.join("consumer_spaced_pc");
        let sp_std_sh = Command::new("sh")
            .env("CC_BIN", &cc)
            .env("MAIN_C", &c_main)
            .env("OUT_EXE", &sp_exe)
            .env("PKG_CONFIG_PATH", &sp_pc_dir)
            .arg("-c")
            .arg(
                r#"eval '"$CC_BIN" -std=c99 -O2 -Wall -Wextra -Werror '"$(pkg-config --cflags vecanim)"' "$MAIN_C" '"$(pkg-config --static --libs vecanim)"' -o "$OUT_EXE"'"#,
            )
            .status()
            .expect("compile via quoted pkg-config on spaced prefix");
        assert!(
            sp_std_sh.success(),
            "quoted pkg-config output must compile cleanly when prefix has spaces"
        );
        assert!(
            Command::new(&sp_exe)
                .status()
                .expect("run consumer_spaced_pc")
                .success()
        );
    }
}
