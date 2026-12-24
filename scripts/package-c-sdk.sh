#!/usr/bin/env sh
# Package a relocatable C/C++ SDK directory and archive for vecanim:
#   vecanim-<version>-<target>/
#     ├── bin/vecanimc                  (host targets unless --no-cli)
#     ├── include/vecanim.h
#     └── lib/
#         ├── libvecanim.a              (or vecanim.lib on Windows MSVC)
#         ├── libvecanim_zero_alloc.a   (bundled on bare-metal targets)
#         ├── cmake/vecanim/vecanimConfig.cmake
#         └── pkgconfig/vecanim.pc

set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT_DIR=$(CDPATH= cd -- "${SCRIPT_DIR}/.." && pwd)

TARGET=""
MODE="auto"
OUT_DIR="${ROOT_DIR}/dist"
INCLUDE_CLI="auto"
MAKE_TARBALL=1

usage() {
    cat <<'EOF'
Usage: scripts/package-c-sdk.sh [OPTIONS]

Options:
  --target <TRIPLE>     Rust target triple (defaults to host `rustc -vV` host triple)
  --mode <MODE>         auto (default) | std | c-allocator | zero-alloc
  --out-dir <DIR>       Output directory for staged SDK and .tar.gz (default: ./dist)
  --no-cli              Do not build or bundle `bin/vecanimc`
  --dir-only            Stage the SDK directory without creating .tar.gz / .sha256
  -h, --help            Show this help message
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --target)
            TARGET="$2"
            shift 2
            ;;
        --mode)
            MODE="$2"
            shift 2
            ;;
        --out-dir)
            OUT_DIR="$2"
            shift 2
            ;;
        --no-cli)
            INCLUDE_CLI="no"
            shift
            ;;
        --dir-only)
            MAKE_TARBALL=0
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "package-c-sdk.sh: unknown option '$1'" >&2
            exit 2
            ;;
    esac
done

HOST_TRIPLE=$(rustc -vV | sed -n 's/^host: //p')
if [ -z "${TARGET}" ]; then
    TARGET="${HOST_TRIPLE}"
fi

VERSION=$(sed -n 's/^version = "\([^"]*\)".*/\1/p' "${ROOT_DIR}/Cargo.toml" | head -n 1)
if [ -z "${VERSION}" ]; then
    echo "package-c-sdk.sh: failed to parse workspace version from Cargo.toml" >&2
    exit 1
fi

IS_BARE_METAL=0
case "${TARGET}" in
    *-none-*|*-none)
        IS_BARE_METAL=1
        ;;
esac

if [ "${MODE}" = "auto" ]; then
    if [ "${IS_BARE_METAL}" -eq 1 ]; then
        MODE="c-allocator"
    else
        MODE="std"
    fi
fi

if [ "${INCLUDE_CLI}" = "auto" ]; then
    if [ "${TARGET}" = "${HOST_TRIPLE}" ] && [ "${IS_BARE_METAL}" -eq 0 ]; then
        INCLUDE_CLI="yes"
    else
        INCLUDE_CLI="no"
    fi
fi

PKG_NAME="vecanim-${VERSION}-${TARGET}"
mkdir -p "${OUT_DIR}"
OUT_DIR=$(CDPATH= cd -- "${OUT_DIR}" && pwd)
STAGE_DIR="${OUT_DIR}/${PKG_NAME}"
rm -rf "${STAGE_DIR}"
mkdir -p "${STAGE_DIR}/include" "${STAGE_DIR}/lib/pkgconfig" "${STAGE_DIR}/lib/cmake/vecanim"

CARGO_TARGET_ARGS="--target ${TARGET}"
PANIC_ARGS=""
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    mkdir -p "${CARGO_TARGET_DIR}"
    BUILD_TARGET_DIR=$(CDPATH= cd -- "${CARGO_TARGET_DIR}" && pwd)
else
    BUILD_TARGET_DIR="${ROOT_DIR}/target"
fi

case "${TARGET}" in
    *-windows-msvc)
        SRC_LIB_NAME="vecanim_c.lib"
        DST_LIB_NAME="vecanim.lib"
        ;;
    *)
        SRC_LIB_NAME="libvecanim_c.a"
        DST_LIB_NAME="libvecanim.a"
        ;;
esac

case "${MODE}" in
    std)
        FEATURE_ARGS=""
        ;;
    c-allocator)
        FEATURE_ARGS="--no-default-features --features alloc,rig,svg,c-allocator,c-panic"
        if [ "${IS_BARE_METAL}" -eq 0 ]; then
            PANIC_ARGS="--config profile.release.panic=\"abort\""
        fi
        ;;
    zero-alloc)
        FEATURE_ARGS="--no-default-features --features c-panic"
        if [ "${IS_BARE_METAL}" -eq 0 ]; then
            PANIC_ARGS="--config profile.release.panic=\"abort\""
        fi
        ;;
    *)
        echo "package-c-sdk.sh: invalid --mode '${MODE}' (expected auto|std|c-allocator|zero-alloc)" >&2
        exit 2
        ;;
esac

echo "==> Building libvecanim (${TARGET}, mode=${MODE})"
# shellcheck disable=SC2086
cargo build --manifest-path "${ROOT_DIR}/crates/vecanim-c/Cargo.toml" \
    --target-dir "${BUILD_TARGET_DIR}" \
    --release ${CARGO_TARGET_ARGS} ${FEATURE_ARGS} ${PANIC_ARGS}

cp "${BUILD_TARGET_DIR}/${TARGET}/release/${SRC_LIB_NAME}" "${STAGE_DIR}/lib/${DST_LIB_NAME}"

# On bare-metal targets in c-allocator mode, also bundle the zero-alloc variant for ultra-tiny SRAM firmware.
HAS_ZERO_ALLOC="FALSE"
if [ "${IS_BARE_METAL}" -eq 1 ] && [ "${MODE}" = "c-allocator" ]; then
    echo "==> Building libvecanim_zero_alloc.a (${TARGET}, mode=zero-alloc)"
    CARGO_ZERO_DIR="${BUILD_TARGET_DIR}/zero_alloc_sdk"
    cargo build --manifest-path "${ROOT_DIR}/crates/vecanim-c/Cargo.toml" \
        --target-dir "${CARGO_ZERO_DIR}" \
        --release --target "${TARGET}" --no-default-features --features c-panic
    cp "${CARGO_ZERO_DIR}/${TARGET}/release/${SRC_LIB_NAME}" "${STAGE_DIR}/lib/libvecanim_zero_alloc.a"
    HAS_ZERO_ALLOC="TRUE"
fi

if [ "${INCLUDE_CLI}" = "yes" ]; then
    echo "==> Building vecanimc CLI (${TARGET})"
    mkdir -p "${STAGE_DIR}/bin"
    BIN_EXT=""
    case "${TARGET}" in
        *-windows-*) BIN_EXT=".exe" ;;
    esac
    cargo build --manifest-path "${ROOT_DIR}/crates/vecanim-compiler/Cargo.toml" \
        --target-dir "${BUILD_TARGET_DIR}" \
        --bin vecanimc --release --target "${TARGET}"
    cp "${BUILD_TARGET_DIR}/${TARGET}/release/vecanimc${BIN_EXT}" "${STAGE_DIR}/bin/vecanimc${BIN_EXT}"
fi

cp "${ROOT_DIR}/crates/vecanim-c/include/vecanim.h" "${STAGE_DIR}/include/vecanim.h"
cp "${ROOT_DIR}/LICENSE" "${STAGE_DIR}/LICENSE"

LIBS_PRIVATE="-lm"
CMAKE_LINK_LIBS="m"
if [ "${MODE}" = "std" ]; then
    case "${TARGET}" in
        *-linux-*)
            LIBS_PRIVATE="-lpthread -ldl -lm"
            CMAKE_LINK_LIBS="pthread;dl;m"
            ;;
        *-apple-darwin*)
            LIBS_PRIVATE="-lm"
            CMAKE_LINK_LIBS=""
            ;;
        *-windows-*)
            LIBS_PRIVATE="-lws2_32 -luserenv -lbcrypt -lntdll -ladvapi32"
            CMAKE_LINK_LIBS="ws2_32;userenv;bcrypt;ntdll;advapi32"
            ;;
    esac
else
    case "${TARGET}" in
        *-apple-darwin*)
            LIBS_PRIVATE="-lm"
            CMAKE_LINK_LIBS=""
            ;;
        *-windows-*)
            LIBS_PRIVATE=""
            CMAKE_LINK_LIBS=""
            ;;
    esac
fi

# Relocatable pkg-config file (`${pcfiledir}/../..` resolves automatically in pkg-config & pkgconf;
# `scripts/install.sh` rewrites `prefix=` to the installed absolute prefix).
sed \
    -e 's|@VECANIM_PC_PREFIX@|${pcfiledir}/../..|g' \
    -e 's|@VECANIM_PC_LIBDIR@|${prefix}/lib|g' \
    -e 's|@VECANIM_PC_INCLUDEDIR@|${prefix}/include|g' \
    -e "s|@VECANIM_VERSION@|${VERSION}|g" \
    -e "s|@VECANIM_LIBS_PRIVATE@|${LIBS_PRIVATE}|g" \
    "${ROOT_DIR}/crates/vecanim-c/vecanim.pc.in" > "${STAGE_DIR}/lib/pkgconfig/vecanim.pc"

sed \
    -e 's|@VECANIM_CMAKE_TO_PREFIX@|../../..|g' \
    -e 's|@VECANIM_REL_LIBDIR@|lib|g' \
    -e 's|@VECANIM_REL_INCLUDEDIR@|include|g' \
    -e "s|@VECANIM_HAS_ZERO_ALLOC@|${HAS_ZERO_ALLOC}|g" \
    -e "s|@VECANIM_CMAKE_LINK_LIBS@|${CMAKE_LINK_LIBS}|g" \
    "${ROOT_DIR}/crates/vecanim-c/cmake/vecanimConfig.cmake.in" > "${STAGE_DIR}/lib/cmake/vecanim/vecanimConfig.cmake"

if [ "${MAKE_TARBALL}" -eq 1 ]; then
    ARCHIVE="${OUT_DIR}/${PKG_NAME}.tar.gz"
    tar -C "${OUT_DIR}" -czf "${ARCHIVE}" "${PKG_NAME}"
    if command -v sha256sum >/dev/null 2>&1; then
        (cd "${OUT_DIR}" && sha256sum "${PKG_NAME}.tar.gz" > "${PKG_NAME}.tar.gz.sha256")
    elif command -v shasum >/dev/null 2>&1; then
        (cd "${OUT_DIR}" && shasum -a 256 "${PKG_NAME}.tar.gz" > "${PKG_NAME}.tar.gz.sha256")
    fi
    echo "==> Packaged ${ARCHIVE}"
else
    echo "==> Staged ${STAGE_DIR}"
fi
