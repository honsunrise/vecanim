#!/usr/bin/env sh
# Install the vecanim C/C++ library (`libvecanim.a` / `vecanim.lib`, `vecanim.h`, `vecanim.pc`,
# `vecanimConfig.cmake`, and optional `vecanimc` CLI) from GitHub Releases, a local SDK tarball,
# or a local git checkout (`--from-source`).

set -eu

REPO="honsunrise/vecanim"
VERSION="latest"
TARGET=""
PREFIX=""
ARCHIVE=""
FROM_SOURCE=0
MODE="auto"
NO_CLI=0

usage() {
    cat <<'EOF'
Usage: install.sh [OPTIONS]

Options:
  --prefix <DIR>        Installation prefix (default: /usr/local if writable, else ~/.local)
  --version <TAG>       Release tag such as v0.2.0, or 'latest' (default: latest)
  --target <TRIPLE>     Target Rust triple (auto-detected on Linux/macOS; override for MCU SDKs,
                        e.g. riscv32imafc-unknown-none-elf or thumbv7em-none-eabihf)
  --archive <TAR.GZ>    Install directly from a local prebuilt SDK archive
  --from-source         Build and install from the current local repository checkout (requires cargo)
  --mode <MODE>         Build mode for --from-source: auto | std | c-allocator | zero-alloc
  --no-cli              Skip installing `bin/vecanimc`
  --repo <OWNER/NAME>   GitHub repository (default: honsunrise/vecanim)
  -h, --help            Show this help message
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix)
            PREFIX="$2"
            shift 2
            ;;
        --version)
            VERSION="$2"
            shift 2
            ;;
        --target)
            TARGET="$2"
            shift 2
            ;;
        --archive)
            ARCHIVE="$2"
            shift 2
            ;;
        --from-source)
            FROM_SOURCE=1
            shift
            ;;
        --mode)
            MODE="$2"
            shift 2
            ;;
        --no-cli)
            NO_CLI=1
            shift
            ;;
        --repo)
            REPO="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "install.sh: unknown option '$1'" >&2
            exit 2
            ;;
    esac
done

detect_host_triple() {
    os=$(uname -s)
    arch=$(uname -m)
    case "${arch}" in
        x86_64|amd64) cpu="x86_64" ;;
        aarch64|arm64) cpu="aarch64" ;;
        *)
            echo "install.sh: unsupported host CPU '${arch}'; pass --target explicitly" >&2
            exit 1
            ;;
    esac
    case "${os}" in
        Linux) echo "${cpu}-unknown-linux-gnu" ;;
        Darwin) echo "${cpu}-apple-darwin" ;;
        *)
            echo "install.sh: unsupported host OS '${os}'; pass --target explicitly" >&2
            exit 1
            ;;
    esac
}

if [ -z "${PREFIX}" ]; then
    if [ -d "/usr/local" ] && [ -w "/usr/local" ]; then
        PREFIX="/usr/local"
    else
        PREFIX="${HOME}/.local"
    fi
fi

mkdir -p "${PREFIX}"
PREFIX=$(CDPATH= cd -- "${PREFIX}" && pwd)

TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/vecanim-install.XXXXXX")
cleanup() {
    rm -rf "${TMP_DIR}"
}
trap cleanup EXIT INT TERM

fetch_url() {
    url="$1"
    dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "${url}" -o "${dest}"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "${dest}" "${url}"
    else
        echo "install.sh: either curl or wget is required to download releases" >&2
        exit 1
    fi
}

verify_sha256() {
    file="$1"
    expected=$(printf '%s' "$2" | tr 'A-F' 'a-f')
    if ! printf '%s\n' "${expected}" | grep -Eq '^[0-9a-f]{64}$'; then
        echo "install.sh: invalid SHA-256 digest '${expected}' for $(basename "${file}")" >&2
        exit 1
    fi
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum "${file}" | awk '{print $1}' | tr 'A-F' 'a-f')
    elif command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 "${file}" | awk '{print $1}' | tr 'A-F' 'a-f')
    elif command -v openssl >/dev/null 2>&1; then
        actual=$(openssl dgst -sha256 "${file}" | awk '{print $NF}' | tr 'A-F' 'a-f')
    else
        echo "install.sh: sha256sum, shasum, or openssl is required to verify download integrity" >&2
        exit 1
    fi
    if [ "${actual}" != "${expected}" ]; then
        echo "install.sh: SHA-256 mismatch for $(basename "${file}")" >&2
        echo "  expected: ${expected}" >&2
        echo "  actual:   ${actual}" >&2
        exit 1
    fi
}

find_unique_sdk_dir() {
    parent="$1"
    if [ -f "${parent}/include/vecanim.h" ]; then
        printf '%s\n' "${parent}"
        return 0
    fi
    found=""
    count=0
    for d in "${parent}"/*; do
        if [ -d "${d}" ]; then
            found="${d}"
            count=$((count + 1))
        fi
    done
    if [ "${count}" -ne 1 ]; then
        echo "install.sh: expected exactly one top-level SDK directory in '${parent}', found ${count}" >&2
        exit 1
    fi
    printf '%s\n' "${found}"
}

validate_sdk_dir() {
    root="$1"
    if [ ! -f "${root}/include/vecanim.h" ]; then
        echo "install.sh: missing include/vecanim.h in '${root}'" >&2
        exit 1
    fi
    if [ ! -f "${root}/lib/pkgconfig/vecanim.pc" ]; then
        echo "install.sh: missing lib/pkgconfig/vecanim.pc in '${root}'" >&2
        exit 1
    fi
    if [ ! -f "${root}/lib/cmake/vecanim/vecanimConfig.cmake" ]; then
        echo "install.sh: missing lib/cmake/vecanim/vecanimConfig.cmake in '${root}'" >&2
        exit 1
    fi
    if [ ! -f "${root}/lib/libvecanim.a" ] && [ ! -f "${root}/lib/vecanim.lib" ]; then
        echo "install.sh: missing primary static library (libvecanim.a or vecanim.lib) in '${root}/lib'" >&2
        exit 1
    fi
}

SDK_ROOT=""

if [ "${FROM_SOURCE}" -eq 1 ]; then
    SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
    REPO_ROOT=$(CDPATH= cd -- "${SCRIPT_DIR}/.." && pwd)
    if [ ! -f "${REPO_ROOT}/crates/vecanim-c/Cargo.toml" ]; then
        echo "install.sh: --from-source must be run from a vecanim git checkout" >&2
        exit 1
    fi
    set -- --out-dir "${TMP_DIR}/dist" --dir-only --mode "${MODE}"
    if [ -n "${TARGET}" ]; then
        set -- "$@" --target "${TARGET}"
    fi
    if [ "${NO_CLI}" -eq 1 ]; then
        set -- "$@" --no-cli
    fi
    sh "${REPO_ROOT}/scripts/package-c-sdk.sh" "$@"
    SDK_ROOT=$(find_unique_sdk_dir "${TMP_DIR}/dist")
elif [ -n "${ARCHIVE}" ]; then
    if [ ! -f "${ARCHIVE}" ]; then
        echo "install.sh: archive '${ARCHIVE}' does not exist" >&2
        exit 1
    fi
    if [ -f "${ARCHIVE}.sha256" ]; then
        EXPECTED=$(awk '{print $1}' "${ARCHIVE}.sha256" | head -n 1)
        verify_sha256 "${ARCHIVE}" "${EXPECTED}"
    fi
    mkdir -p "${TMP_DIR}/unpack"
    tar -xzf "${ARCHIVE}" -C "${TMP_DIR}/unpack"
    SDK_ROOT=$(find_unique_sdk_dir "${TMP_DIR}/unpack")
else
    if [ -z "${TARGET}" ]; then
        TARGET=$(detect_host_triple)
    fi
    if [ "${VERSION}" = "latest" ]; then
        API_JSON="${TMP_DIR}/release.json"
        fetch_url "https://api.github.com/repos/${REPO}/releases/latest" "${API_JSON}"
        TAG=$(sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "${API_JSON}" | head -n 1)
        if [ -z "${TAG}" ]; then
            echo "install.sh: failed to query latest release tag from GitHub (${REPO})" >&2
            exit 1
        fi
    else
        case "${VERSION}" in
            v*) TAG="${VERSION}" ;;
            *) TAG="v${VERSION}" ;;
        esac
    fi
    VER_NUM="${TAG#v}"
    ASSET_NAME="vecanim-${VER_NUM}-${TARGET}.tar.gz"
    BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
    TARBALL="${TMP_DIR}/${ASSET_NAME}"

    echo "==> Downloading ${BASE_URL}/${ASSET_NAME}"
    fetch_url "${BASE_URL}/${ASSET_NAME}" "${TARBALL}"

    SUM_FILE="${TMP_DIR}/${ASSET_NAME}.sha256"
    if ! fetch_url "${BASE_URL}/${ASSET_NAME}.sha256" "${SUM_FILE}"; then
        echo "install.sh: failed to download required checksum ${BASE_URL}/${ASSET_NAME}.sha256" >&2
        exit 1
    fi
    EXPECTED=$(awk '{print $1}' "${SUM_FILE}" | head -n 1)
    verify_sha256 "${TARBALL}" "${EXPECTED}"

    mkdir -p "${TMP_DIR}/unpack"
    tar -xzf "${TARBALL}" -C "${TMP_DIR}/unpack"
    SDK_ROOT="${TMP_DIR}/unpack/vecanim-${VER_NUM}-${TARGET}"
fi

validate_sdk_dir "${SDK_ROOT}"

mkdir -p "${PREFIX}/include" "${PREFIX}/lib/pkgconfig" "${PREFIX}/lib/cmake/vecanim"
cp "${SDK_ROOT}/include/vecanim.h" "${PREFIX}/include/vecanim.h"

# Remove any static library variants from a prior SDK installation under this prefix so
# switching targets or modes cannot leave behind a stale `libvecanim_zero_alloc.a`.
rm -f \
    "${PREFIX}/lib/libvecanim.a" \
    "${PREFIX}/lib/libvecanim_zero_alloc.a" \
    "${PREFIX}/lib/vecanim.lib" \
    "${PREFIX}/lib/vecanim_zero_alloc.lib"

PRIMARY_LIB=""
for libfile in "${SDK_ROOT}/lib"/libvecanim* "${SDK_ROOT}/lib"/vecanim.lib; do
    if [ -f "${libfile}" ]; then
        base_lib=$(basename "${libfile}")
        cp "${libfile}" "${PREFIX}/lib/${base_lib}"
        if [ -z "${PRIMARY_LIB}" ] || [ "${base_lib}" = "libvecanim.a" ] || [ "${base_lib}" = "vecanim.lib" ]; then
            PRIMARY_LIB="${PREFIX}/lib/${base_lib}"
        fi
    fi
done

cp "${SDK_ROOT}/lib/cmake/vecanim/vecanimConfig.cmake" \
    "${PREFIX}/lib/cmake/vecanim/vecanimConfig.cmake"

VA_PREFIX="${PREFIX}" awk 'BEGIN { p = ENVIRON["VA_PREFIX"] } /^prefix=/ { print "prefix=" p; next } { print }' \
    "${SDK_ROOT}/lib/pkgconfig/vecanim.pc" > "${PREFIX}/lib/pkgconfig/vecanim.pc"

INSTALLED_CLI=""
if [ "${NO_CLI}" -eq 0 ]; then
    for clibin in vecanimc vecanimc.exe; do
        if [ -f "${SDK_ROOT}/bin/${clibin}" ]; then
            mkdir -p "${PREFIX}/bin"
            cp "${SDK_ROOT}/bin/${clibin}" "${PREFIX}/bin/${clibin}"
            chmod +x "${PREFIX}/bin/${clibin}"
            INSTALLED_CLI="${PREFIX}/bin/${clibin}"
            break
        fi
    done
fi

echo "==> Installed vecanim C SDK to ${PREFIX}"
echo "    Header:     ${PREFIX}/include/vecanim.h"
echo "    Library:    ${PRIMARY_LIB}"
echo "    pkg-config: ${PREFIX}/lib/pkgconfig/vecanim.pc"
echo "    CMake:      ${PREFIX}/lib/cmake/vecanim/vecanimConfig.cmake"
if [ -n "${INSTALLED_CLI}" ]; then
    echo "    CLI:        ${INSTALLED_CLI}"
fi

case ":${PKG_CONFIG_PATH:-}:" in
    *":${PREFIX}/lib/pkgconfig:"*) ;;
    *)
        if [ "${PREFIX}" != "/usr" ] && [ "${PREFIX}" != "/usr/local" ]; then
            echo ""
            echo "To use with pkg-config and CMake, export:"
            echo "  export PKG_CONFIG_PATH=\"${PREFIX}/lib/pkgconfig\${PKG_CONFIG_PATH:+:\$PKG_CONFIG_PATH}\""
            echo "  export CMAKE_PREFIX_PATH=\"${PREFIX}\${CMAKE_PREFIX_PATH:+:\$CMAKE_PREFIX_PATH}\""
        fi
        ;;
esac
