{ pkgs }:
let
  inherit (pkgs) lib stdenv rustPlatform;

  cargoToml = builtins.fromTOML (builtins.readFile ../Cargo.toml);
  version = cargoToml.workspace.package.version;

  workspaceSrc = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../LICENSE
      ../README.md
      ../crates
    ];
  };

  libsPrivateStd =
    if stdenv.hostPlatform.isLinux then
      "-lpthread -ldl -lm"
    else if stdenv.hostPlatform.isDarwin then
      "-lm"
    else
      "-lm";

  cmakeLinkLibsStd =
    if stdenv.hostPlatform.isLinux then
      "pthread;dl;m"
    else
      "";

  mkLibvecanim =
    {
      pname ? "libvecanim",
      zeroAlloc ? false,
    }:
    rustPlatform.buildRustPackage {
      inherit pname version;
      src = workspaceSrc;
      cargoLock.lockFile = ../Cargo.lock;

      cargoBuildFlags =
        [
          "-p"
          "vecanim-c"
        ]
        ++ lib.optionals zeroAlloc [
          "--no-default-features"
          "--features"
          "c-panic"
        ];

      env = lib.optionalAttrs zeroAlloc {
        RUSTFLAGS = "-C panic=abort";
      };

      # `c_abi_e2e.rs` invokes nested cargo builds; Nix end-to-end verification runs in `checks`.
      doCheck = false;

      installPhase = ''
        runHook preInstall

        mkdir -p "$out/include" "$out/lib/pkgconfig" "$out/lib/cmake/vecanim"
        cp crates/vecanim-c/include/vecanim.h "$out/include/vecanim.h"

        lib_src=$(find target -name "libvecanim_c.a" -path "*/release/*" | head -n 1)
        if [ -z "$lib_src" ]; then
          echo "libvecanim_c.a not found under target/" >&2
          exit 1
        fi
        cp "$lib_src" "$out/lib/libvecanim.a"

        libs_priv="${if zeroAlloc then "-lm" else libsPrivateStd}"
        cmake_libs="${if zeroAlloc then "m" else cmakeLinkLibsStd}"

        substitute crates/vecanim-c/vecanim.pc.in "$out/lib/pkgconfig/vecanim.pc" \
          --replace-fail "@VECANIM_PC_PREFIX@" "$out" \
          --replace-fail "@VECANIM_PC_LIBDIR@" "\''${prefix}/lib" \
          --replace-fail "@VECANIM_PC_INCLUDEDIR@" "\''${prefix}/include" \
          --replace-fail "@VECANIM_VERSION@" "${version}" \
          --replace-fail "@VECANIM_LIBS_PRIVATE@" "$libs_priv"

        substitute crates/vecanim-c/cmake/vecanimConfig.cmake.in "$out/lib/cmake/vecanim/vecanimConfig.cmake" \
          --replace-fail "@VECANIM_CMAKE_TO_PREFIX@" "../../.." \
          --replace-fail "@VECANIM_REL_LIBDIR@" "lib" \
          --replace-fail "@VECANIM_REL_INCLUDEDIR@" "include" \
          --replace-fail "@VECANIM_HAS_ZERO_ALLOC@" "FALSE" \
          --replace-fail "@VECANIM_CMAKE_LINK_LIBS@" "$cmake_libs"

        runHook postInstall
      '';

      meta = {
        description = "C99/C++11 vector animation and 2D character rigging engine (libvecanim)";
        homepage = "https://github.com/honsunrise/vecanim";
        license = lib.licenses.mit;
        platforms = lib.platforms.unix;
      };
    };

  libvecanim = mkLibvecanim { };

  libvecanim-zero-alloc = mkLibvecanim {
    pname = "libvecanim-zero-alloc";
    zeroAlloc = true;
  };

  vecanimc = rustPlatform.buildRustPackage {
    pname = "vecanimc";
    inherit version;
    src = workspaceSrc;
    cargoLock.lockFile = ../Cargo.lock;

    cargoBuildFlags = [
      "-p"
      "vecanim-compiler"
      "--bin"
      "vecanimc"
    ];

    doCheck = false;

    meta = {
      description = "Ahead-of-time SVG / Lottie / Inochi2D compiler CLI for vecanim";
      homepage = "https://github.com/honsunrise/vecanim";
      license = lib.licenses.mit;
      mainProgram = "vecanimc";
      platforms = lib.platforms.unix;
    };
  };

  vecanim = pkgs.runCommand "vecanim-${version}" {
    pname = "vecanim";
    inherit version;
    passthru = {
      inherit libvecanim libvecanim-zero-alloc vecanimc;
    };
    meta = {
      description = "vecanim C/C++ SDK (libvecanim + vecanim.h + pkg-config + CMake) and vecanimc CLI";
      homepage = "https://github.com/honsunrise/vecanim";
      license = lib.licenses.mit;
      mainProgram = "vecanimc";
      platforms = lib.platforms.unix;
    };
  } ''
    mkdir -p "$out/bin" "$out/include" "$out/lib/pkgconfig" "$out/lib/cmake/vecanim"
    ln -s "${vecanimc}/bin/vecanimc" "$out/bin/vecanimc"
    cp "${libvecanim}/include/vecanim.h" "$out/include/vecanim.h"
    cp "${libvecanim}/lib/libvecanim.a" "$out/lib/libvecanim.a"
    cp "${libvecanim-zero-alloc}/lib/libvecanim.a" "$out/lib/libvecanim_zero_alloc.a"
    sed "s|^set(VECANIM_HAS_ZERO_ALLOC FALSE)|set(VECANIM_HAS_ZERO_ALLOC TRUE)|" \
      "${libvecanim}/lib/cmake/vecanim/vecanimConfig.cmake" > "$out/lib/cmake/vecanim/vecanimConfig.cmake"
    sed "s|^prefix=.*|prefix=$out|" "${libvecanim}/lib/pkgconfig/vecanim.pc" > "$out/lib/pkgconfig/vecanim.pc"
  '';

  cSdkCheck = pkgs.runCommand "vecanim-c-sdk-check" {
    nativeBuildInputs = [
      pkgs.pkg-config
      pkgs.cmake
      stdenv.cc
      vecanimc
    ];
    buildInputs = [ vecanim ];
  } ''
    cat > icon.svg <<'EOF'
    <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
      <circle cx="12" cy="12" r="9" fill="currentColor"/>
    </svg>
    EOF

    vecanimc icon.svg --c-header --symbol TEST_ICON_VA -o test_icon_va.h

    cat > main.c <<'EOF'
    #include <vecanim.h>
    #include "test_icon_va.h"
    #include <stdint.h>
    #include <stdio.h>

    static uint8_t s_work[VA_STREAM_WORK_BYTES(512, 16)] __attribute__((aligned(16)));

    int main(void) {
        va_asset_info_t info;
        va_stream_scratch_t sc;
        uint16_t fb[32 * 32];
        va_surface_t surf = { VA_PIXEL_RGB565_LE, 32, 32, 0, fb };
        va_render_opts_t opts = va_render_opts_default();
        size_t i, lit = 0;

        if (va_inspect_asset(TEST_ICON_VA, TEST_ICON_VA_LEN, &info) != VA_OK) return 1;
        if (va_stream_scratch_init(&sc, s_work, sizeof(s_work), 512, 16) != VA_OK) return 2;
        opts.has_color = 1;
        opts.color_r = 0x38;
        opts.color_g = 0xBD;
        opts.color_b = 0xF8;
        if (va_surface_clear(&surf, 0, 0, 0, 255) != VA_OK) return 3;
        if (va_render_stream(TEST_ICON_VA, TEST_ICON_VA_LEN, &opts, &surf, &sc) != VA_OK) return 4;
        for (i = 0; i < 32 * 32; ++i) {
            if (fb[i] != 0) lit++;
        }
        return (lit > 100) ? 0 : 5;
    }
    EOF

    # 1. Verify pkg-config static linking
    cflags=$(pkg-config --cflags vecanim)
    libs=$(pkg-config --static --libs vecanim)
    $CC -std=c99 -O2 -Wall -Wextra -Werror $cflags main.c $libs -o test_pkgconfig
    ./test_pkgconfig

    # 2. Verify CMake find_package(vecanim REQUIRED) + vecanim::vecanim
    cat > CMakeLists.txt <<'EOF'
    cmake_minimum_required(VERSION 3.16)
    project(vecanim_nix_consumer LANGUAGES C)
    find_package(vecanim REQUIRED)
    add_executable(test_cmake main.c)
    target_link_libraries(test_cmake PRIVATE vecanim::vecanim)
    EOF

    cmake -S . -B build
    cmake --build build
    ./build/test_cmake

    touch "$out"
  '';
in
{
  inherit
    libvecanim
    libvecanim-zero-alloc
    vecanimc
    vecanim
    cSdkCheck
    ;
}
