#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Build portable, symbol-prefixed Linux AWS-LC static archives from pinned source.
set -euo pipefail
umask 077

if [ "${BASH_VERSINFO[0]:-0}" -lt 4 ]; then
  echo "FAIL: Bash 4+ is required" >&2
  exit 1
fi

readonly AWSLC_VERSION="5.19.0"
readonly AWSLC_PKG_VERSION="5.19.0-1"
readonly AWSLC_COMMIT="99ba05918ab9a80159d7404f8aefc2c21fb668ed"
readonly AWSLC_SOURCE_URL="https://codeload.github.com/aws/aws-lc/tar.gz/${AWSLC_COMMIT}"
readonly AWSLC_SOURCE_SHA256="7580d3eae309b7215d3b73ac91f305c18bb87d82d854ed5b0846ad8e757b3e6e"
readonly AWSLC_SYMBOL_PREFIX="anomaly_awslc"
readonly AWSLC_LINUX_X64_ARCHIVE_SHA256="eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597"
readonly AWSLC_LINUX_ARM64_ARCHIVE_SHA256="8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699"
readonly MAX_ARCHIVE_BYTES=536870912
readonly MAX_EXTRACTED_BYTES=2147483648

usage() {
  cat <<'EOF'
Usage: build_linux_awslc.sh --arch linux-x86_64|linux-arm64 --pkg-cache PATH --out PATH [--source PATH] [--jobs N]

Options:
  --arch ARCH       Target Linux architecture: linux-x86_64 or linux-arm64
  --pkg-cache PATH  Blood package cache containing verified native/<sha256> headers
  --out PATH        Output directory (must be absent or an empty non-symlink directory)
  --source PATH     Optional local AWS-LC source tarball (still SHA-256 verified)
  --jobs N          Parallel build jobs (positive integer; default: nproc)
  -h, --help        Show this help
EOF
}

die_usage() {
  echo "USAGE ERROR: $1" >&2
  exit 2
}

require_value() {
  local flag="$1"
  local argc="$2"
  local val="${3:-}"
  if [ "$argc" -lt 2 ] || [ -z "$val" ]; then
    die_usage "$flag requires a non-empty value"
  fi
}

ARCH=""
PKG_CACHE=""
OUT_DIR=""
SOURCE_ARCHIVE=""
HAS_SOURCE=0
JOBS=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --arch)
      require_value "$1" "$#" "${2:-}"
      ARCH="$2"
      shift 2
      ;;
    --pkg-cache)
      require_value "$1" "$#" "${2:-}"
      PKG_CACHE="$2"
      shift 2
      ;;
    --out)
      require_value "$1" "$#" "${2:-}"
      OUT_DIR="$2"
      shift 2
      ;;
    --source)
      require_value "$1" "$#" "${2:-}"
      SOURCE_ARCHIVE="$2"
      HAS_SOURCE=1
      shift 2
      ;;
    --jobs)
      require_value "$1" "$#" "${2:-}"
      JOBS="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die_usage "unknown argument: $1"
      ;;
  esac
done

case "$ARCH" in
  linux-x86_64)
    PKG_TARGET="linux-x64"
    EXPECTED_ARCHIVE_SHA256="$AWSLC_LINUX_X64_ARCHIVE_SHA256"
    CPU_FLAG="-march=x86-64"
    CROSS_PROCESSOR="x86_64"
    CROSS_TRIPLE="x86_64-linux-gnu"
    ;;
  linux-arm64)
    PKG_TARGET="linux-arm64"
    EXPECTED_ARCHIVE_SHA256="$AWSLC_LINUX_ARM64_ARCHIVE_SHA256"
    CPU_FLAG="-march=armv8-a"
    CROSS_PROCESSOR="aarch64"
    CROSS_TRIPLE="aarch64-linux-gnu"
    ;;
  *)
    die_usage "--arch must be linux-x86_64 or linux-arm64 (got: '${ARCH}')"
    ;;
esac

[ -n "$PKG_CACHE" ] || die_usage "missing required --pkg-cache PATH"
[ -n "$OUT_DIR" ] || die_usage "missing required --out PATH"

if [ -z "$JOBS" ]; then
  if command -v nproc >/dev/null 2>&1; then
    JOBS="$(nproc)"
  elif command -v getconf >/dev/null 2>&1; then
    JOBS="$(getconf _NPROCESSORS_ONLN)"
  else
    JOBS="2"
  fi
fi

if ! [[ "$JOBS" =~ ^[1-9][0-9]*$ ]]; then
  die_usage "--jobs must be a positive integer (got: '${JOBS}')"
fi

OUT_STRIPPED="${OUT_DIR%"${OUT_DIR##*[!/]}"}"
if [ -z "$OUT_STRIPPED" ]; then
  die_usage "refusing unsafe --out path: '${OUT_DIR}'"
fi
case "$OUT_STRIPPED" in
  .|..|*/.|*/..)
    die_usage "refusing unsafe --out path: '${OUT_DIR}'"
    ;;
esac
OUT_DIR="$OUT_STRIPPED"

if [ -L "$OUT_DIR" ]; then
  echo "FAIL: refusing symlink --out path: '${OUT_DIR}'" >&2
  exit 1
fi
if [ -e "$OUT_DIR" ]; then
  if [ ! -d "$OUT_DIR" ]; then
    echo "FAIL: --out exists and is not a directory: '${OUT_DIR}'" >&2
    exit 1
  fi
  if [ -n "$(find "$OUT_DIR" -mindepth 1 -maxdepth 1 -print -quit)" ]; then
    echo "FAIL: --out directory is not empty: '${OUT_DIR}'" >&2
    exit 1
  fi
fi

if [ "$HAS_SOURCE" -eq 1 ]; then
  if [ -L "$SOURCE_ARCHIVE" ] || [ ! -f "$SOURCE_ARCHIVE" ]; then
    echo "FAIL: --source must be a regular non-symlink file: '${SOURCE_ARCHIVE}'" >&2
    exit 1
  fi
fi

if ! [ -d "$PKG_CACHE" ]; then
  echo "FAIL: --pkg-cache directory does not exist: '${PKG_CACHE}'" >&2
  exit 1
fi

NATIVE_DIR="${PKG_CACHE%/}/native"
if [ -L "$NATIVE_DIR" ] || [ ! -d "$NATIVE_DIR" ]; then
  echo "FAIL: missing non-symlink native archive cache directory: '${NATIVE_DIR}'" >&2
  exit 1
fi

AWSLC_PKG_DIR="${NATIVE_DIR}/${EXPECTED_ARCHIVE_SHA256}"
if [ -L "$AWSLC_PKG_DIR" ] || [ ! -d "$AWSLC_PKG_DIR" ]; then
  echo "FAIL: missing non-symlink AWS-LC ${AWSLC_PKG_VERSION} cache entry for ${PKG_TARGET}: '${AWSLC_PKG_DIR}'" >&2
  exit 1
fi

for tool in python3 tar gzip cmake ninja; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "FAIL: required tool not found in PATH: '${tool}'" >&2
    exit 1
  fi
done
if [ "$HAS_SOURCE" -eq 0 ] && ! command -v curl >/dev/null 2>&1; then
  echo "FAIL: required tool not found in PATH: 'curl'" >&2
  exit 1
fi

sha256_file() {
  local path="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -- "$path" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 -- "$path" | awk '{print $1}'
  else
    echo "FAIL: neither sha256sum nor shasum is available" >&2
    exit 1
  fi
}

escape_sq() {
  printf "'%s'" "${1//\'/\'\\\'\'}"
}

write_cc_wrapper() {
  local abs_out="$1"
  local abs_lib="${abs_out}/lib"
  local escaped_lib wrapper_path
  escaped_lib="$(escape_sq "$abs_lib")"
  wrapper_path="${abs_out}/cc"
  cat >"$wrapper_path" <<EOF
#!/usr/bin/env bash
set -eu
lib_dir=${escaped_lib}
base_cc="\${BEICHEN_BASE_CC:-clang}"
if [ "\$#" -eq 0 ]; then
  exec "\$base_cc"
fi
for arg in "\$@"; do
  case "\$arg" in
    -c|-S|-E|-fsyntax-only|-M|-MM|--version|-dumpversion|-dumpfullversion|-dumpmachine|-dump*|-print-*|--print-*|-v|-###|-help|--help)
      exec "\$base_cc" "\$@"
      ;;
  esac
done
exec "\$base_cc" "-L\${lib_dir}" "\$@" -Wl,-z,nopack-relative-relocs
EOF
  chmod 0755 -- "$wrapper_path"
}

python3 - "$AWSLC_PKG_DIR" "$EXPECTED_ARCHIVE_SHA256" "$PKG_TARGET" "$AWSLC_PKG_VERSION" "$AWSLC_COMMIT" "$AWSLC_SYMBOL_PREFIX" <<'PY'
import json
import os
import stat
import sys

slot, want_sha, want_target, want_pkg_ver, want_commit, want_prefix = sys.argv[1:7]

def fail(msg: str) -> None:
    raise SystemExit(f"FAIL: {msg}")

def require_dir(path: str, label: str) -> None:
    try:
        st = os.lstat(path)
    except OSError as exc:
        fail(f"missing {label}: {path} ({exc})")
    if not stat.S_ISDIR(st.st_mode):
        fail(f"{label} must be a non-symlink directory: {path}")

def require_file(path: str, label: str, max_bytes: int | None = None, nonempty: bool = True) -> bytes:
    try:
        st = os.lstat(path)
    except OSError as exc:
        fail(f"missing {label}: {path} ({exc})")
    if not stat.S_ISREG(st.st_mode):
        fail(f"{label} must be a regular non-symlink file: {path}")
    if nonempty and st.st_size == 0:
        fail(f"{label} is empty: {path}")
    if max_bytes is not None and st.st_size > max_bytes:
        fail(f"{label} exceeds {max_bytes} bytes: {path}")
    with open(path, "rb") as fh:
        return fh.read()

require_dir(slot, "native archive slot")

receipt_raw = require_file(os.path.join(slot, ".archive-sha256"), "archive receipt .archive-sha256", max_bytes=128)
try:
    receipt = receipt_raw.decode("ascii").strip()
except UnicodeDecodeError:
    fail("archive receipt .archive-sha256 is not valid ASCII")
if receipt != want_sha:
    fail(f"archive receipt mismatch in {slot}/.archive-sha256: expected {want_sha}, got {receipt!r}")

meta_raw = require_file(os.path.join(slot, "metadata.json"), "archive metadata.json", max_bytes=65536)
try:
    meta = json.loads(meta_raw.decode("utf-8"))
except (UnicodeDecodeError, json.JSONDecodeError) as exc:
    fail(f"invalid metadata.json in {slot}: {exc}")

if not isinstance(meta, dict):
    fail("metadata.json must be a JSON object")
if meta.get("name") != "awslc" or meta.get("version") != want_pkg_ver:
    fail(f"unexpected archive name/version in metadata.json: {meta.get('name')!r}/{meta.get('version')!r}")
if meta.get("target") != want_target:
    fail(f"archive target mismatch in metadata.json: expected {want_target!r}, got {meta.get('target')!r}")
awslc_meta = meta.get("upstream", {}).get("aws-lc", {}) if isinstance(meta.get("upstream"), dict) else {}
if not isinstance(awslc_meta, dict):
    fail("metadata.json missing upstream.aws-lc object")
if awslc_meta.get("commit") != want_commit:
    fail(f"upstream AWS-LC commit mismatch in metadata.json: expected {want_commit!r}, got {awslc_meta.get('commit')!r}")
if awslc_meta.get("symbol_prefix") != want_prefix:
    fail(f"symbol prefix mismatch in metadata.json: expected {want_prefix!r}, got {awslc_meta.get('symbol_prefix')!r}")

inc_dir = os.path.join(slot, "include")
ossl_dir = os.path.join(inc_dir, "openssl")
require_dir(inc_dir, "include directory")
require_dir(ossl_dir, "include/openssl directory")

prefix_h = require_file(os.path.join(ossl_dir, "boringssl_prefix_symbols.h"), "boringssl_prefix_symbols.h")
want_define = f"#define BORINGSSL_PREFIX {want_prefix}"
if not any(line.strip() == want_define for line in prefix_h.decode("utf-8", errors="replace").splitlines()):
    fail(f"boringssl_prefix_symbols.h does not define '{want_define}'")

require_file(os.path.join(ossl_dir, "boringssl_prefix_symbols_asm.h"), "boringssl_prefix_symbols_asm.h")
require_file(os.path.join(ossl_dir, "boringssl_prefix_symbols_nasm.inc"), "boringssl_prefix_symbols_nasm.inc")
PY

AWSLC_PKG_DIR_ABS="$(cd -- "$AWSLC_PKG_DIR" && pwd -P)"
if [[ "$AWSLC_PKG_DIR_ABS" =~ [[:space:]=] ]]; then
  echo "FAIL: AWS-LC package cache path must not contain whitespace or '=': '${AWSLC_PKG_DIR_ABS}'" >&2
  exit 1
fi
AWSLC_INCLUDE_DIR="${AWSLC_PKG_DIR_ABS}/include"

derive_cxx() {
  local cc="$1"
  local dir="" base="$cc" cxx_base=""
  if [[ "$cc" == */* ]]; then
    dir="${cc%/*}/"
    base="${cc##*/}"
  fi
  case "$base" in
    clang|clang-*) cxx_base="clang++${base#clang}" ;;
    *-clang|*-clang-*) cxx_base="${base%-clang*}-clang++${base##*-clang}" ;;
    gcc|gcc-*) cxx_base="g++${base#gcc}" ;;
    *-gcc|*-gcc-*) cxx_base="${base%-gcc*}-g++${base##*-gcc}" ;;
    *) cxx_base="clang++"; dir="" ;;
  esac
  printf '%s%s' "$dir" "$cxx_base"
}

check_tool_exec() {
  local prog="$1" label="$2"
  if [[ "$prog" == */* ]]; then
    if [ ! -x "$prog" ]; then
      echo "FAIL: ${label} is not executable: '${prog}'" >&2
      exit 1
    fi
  else
    if ! command -v "$prog" >/dev/null 2>&1; then
      echo "FAIL: ${label} not found in PATH: '${prog}'" >&2
      exit 1
    fi
  fi
}

TOOLCHAIN_FILE="${CMAKE_TOOLCHAIN_FILE:-}"
CMAKE_ARGS=()
USE_TOOLCHAIN=0
if [ -n "$TOOLCHAIN_FILE" ]; then
  if [ ! -f "$TOOLCHAIN_FILE" ] || [ ! -r "$TOOLCHAIN_FILE" ]; then
    echo "FAIL: CMAKE_TOOLCHAIN_FILE is not a readable regular file: '${TOOLCHAIN_FILE}'" >&2
    exit 1
  fi
  USE_TOOLCHAIN=1
  CMAKE_ARGS+=("-DCMAKE_TOOLCHAIN_FILE=${TOOLCHAIN_FILE}")
  if [ -n "${BEICHEN_BASE_CC:-}" ]; then
    check_tool_exec "$BEICHEN_BASE_CC" "BEICHEN_BASE_CC"
    CMAKE_ARGS+=("-DCMAKE_C_COMPILER=${BEICHEN_BASE_CC}")
  fi
  if [ -n "${BEICHEN_BASE_CXX:-}" ]; then
    check_tool_exec "$BEICHEN_BASE_CXX" "BEICHEN_BASE_CXX"
    CMAKE_ARGS+=("-DCMAKE_CXX_COMPILER=${BEICHEN_BASE_CXX}")
  fi
else
  HOST_MACH="$(uname -m)"
  case "$HOST_MACH" in
    x86_64|amd64) HOST_ARCH="linux-x86_64" ;;
    aarch64|arm64) HOST_ARCH="linux-arm64" ;;
    *)
      echo "FAIL: unsupported host architecture '${HOST_MACH}' without CMAKE_TOOLCHAIN_FILE" >&2
      exit 1
      ;;
  esac
  CMAKE_CC="${BEICHEN_BASE_CC:-clang}"
  CMAKE_CXX="${BEICHEN_BASE_CXX:-$(derive_cxx "$CMAKE_CC")}"
  check_tool_exec "$CMAKE_CC" "C compiler"
  check_tool_exec "$CMAKE_CXX" "C++ compiler"
  CMAKE_ARGS+=(
    "-DCMAKE_C_COMPILER=${CMAKE_CC}"
    "-DCMAKE_CXX_COMPILER=${CMAKE_CXX}"
  )
  if [ "$HOST_ARCH" != "$ARCH" ]; then
    CMAKE_ARGS+=(
      "-DCMAKE_SYSTEM_NAME=Linux"
      "-DCMAKE_SYSTEM_PROCESSOR=${CROSS_PROCESSOR}"
      "-DCMAKE_C_COMPILER_TARGET=${CROSS_TRIPLE}"
      "-DCMAKE_CXX_COMPILER_TARGET=${CROSS_TRIPLE}"
      "-DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY"
    )
  fi
fi

tmp_base="${TMPDIR:-$(dirname -- "$OUT_DIR")}"
tmp_base="${tmp_base%/}"
[ -n "$tmp_base" ] || tmp_base="/tmp"
mkdir -p -- "$tmp_base"
work_dir="$(mktemp -d "${tmp_base}/awslc-build.XXXXXX")"
work_dir="$(cd -- "$work_dir" && pwd -P)"
created_out_dir=0
out_committed=0

cleanup() {
  local rc=$?
  if [ "$out_committed" -eq 0 ] && [ "$created_out_dir" -eq 1 ] && [ ! -L "$OUT_DIR" ] && [ -d "$OUT_DIR" ]; then
    rm -rf -- "$OUT_DIR" || true
  fi
  if [ -n "${work_dir:-}" ] && [ ! -L "$work_dir" ] && [ -d "$work_dir" ]; then
    rm -rf -- "$work_dir" || true
  fi
  return "$rc"
}
trap cleanup EXIT

if [[ "$work_dir" =~ [[:space:]=] ]]; then
  echo "FAIL: temporary build directory must not contain whitespace or '=': '${work_dir}'" >&2
  exit 1
fi

archive_path="${work_dir}/aws-lc.tar.gz"
if [ "$HAS_SOURCE" -eq 1 ]; then
  cp -- "$SOURCE_ARCHIVE" "$archive_path"
else
  curl -fsSL \
    --proto '=https' \
    --tlsv1.2 \
    --connect-timeout 30 \
    --max-time 600 \
    --max-filesize "$MAX_ARCHIVE_BYTES" \
    --retry 3 \
    --retry-delay 2 \
    -o "$archive_path" \
    -- "$AWSLC_SOURCE_URL"
fi

if [ -L "$archive_path" ] || [ ! -f "$archive_path" ]; then
  echo "FAIL: staged source archive is not a regular non-symlink file" >&2
  exit 1
fi

actual_source_sha256="$(sha256_file "$archive_path")"
if [ "$actual_source_sha256" != "$AWSLC_SOURCE_SHA256" ]; then
  echo "FAIL: AWS-LC source SHA-256 mismatch: expected ${AWSLC_SOURCE_SHA256}, got ${actual_source_sha256}" >&2
  exit 1
fi

python3 - "$archive_path" "$MAX_EXTRACTED_BYTES" <<'PY'
import posixpath
import sys
import tarfile

archive = sys.argv[1]
max_bytes = int(sys.argv[2])
total = 0

def check_path(raw: str) -> None:
    if not raw or "\x00" in raw or "\\" in raw:
        raise SystemExit(f"FAIL: unsafe archive member path: {raw!r}")
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in raw):
        raise SystemExit(f"FAIL: control character in archive member path: {raw!r}")
    if raw.startswith("/"):
        raise SystemExit(f"FAIL: absolute archive member path: {raw!r}")
    if any(part == ".." for part in raw.split("/")):
        raise SystemExit(f"FAIL: parent traversal in archive member path: {raw!r}")
    norm = posixpath.normpath(raw)
    if norm.startswith("/") or norm == ".." or norm.startswith("../"):
        raise SystemExit(f"FAIL: escaping archive member path: {raw!r}")

with tarfile.open(archive, "r:gz") as tf:
    for info in tf.getmembers():
        check_path(info.name)
        if info.isreg():
            if info.size < 0:
                raise SystemExit(f"FAIL: negative size in archive member: {info.name!r}")
            total += info.size
            if total > max_bytes:
                raise SystemExit("FAIL: archive expanded size exceeds safety limit")
        elif not info.isdir():
            raise SystemExit(f"FAIL: unsupported non-regular archive entry: {info.name!r}")
PY

src_stage="${work_dir}/src"
build_dir="${work_dir}/objects"
mkdir -m 0700 -- "$src_stage"
tar -xzf "$archive_path" -C "$src_stage"

mapfile -t top_entries < <(find "$src_stage" -mindepth 1 -maxdepth 1 -print)
if [ "${#top_entries[@]}" -ne 1 ] || [ -L "${top_entries[0]}" ] || [ ! -d "${top_entries[0]}" ]; then
  echo "FAIL: AWS-LC source archive must contain a single top-level directory" >&2
  exit 1
fi
src_dir="${top_entries[0]}"
if [ -L "${src_dir}/CMakeLists.txt" ] || [ ! -f "${src_dir}/CMakeLists.txt" ]; then
  echo "FAIL: extracted AWS-LC source directory is missing CMakeLists.txt" >&2
  exit 1
fi

PREFIX_MAP_FLAGS="-ffile-prefix-map=${work_dir}=provider -fmacro-prefix-map=${work_dir}=provider -ffile-prefix-map=${AWSLC_PKG_DIR_ABS}=provider-headers -fmacro-prefix-map=${AWSLC_PKG_DIR_ABS}=provider-headers ${CPU_FLAG}"

COMMON_CMAKE_ARGS=(
  -G Ninja
  -S "$src_dir"
  -B "$build_dir"
  -DCMAKE_BUILD_TYPE=Release
  -DBUILD_SHARED_LIBS=OFF
  -DCMAKE_POSITION_INDEPENDENT_CODE=ON
  -DBUILD_TESTING=OFF
  -DBUILD_TOOL=OFF
  -DBUILD_LIBSSL=ON
  -DDISABLE_CPU_JITTER_ENTROPY=ON
  -DGENERATE_RUST_BINDINGS=OFF
  -DDISABLE_GO=ON
  -DOPENSSL_NO_ASM=ON
  "-DBORINGSSL_PREFIX=${AWSLC_SYMBOL_PREFIX}"
  "-DBORINGSSL_PREFIX_HEADERS=${AWSLC_INCLUDE_DIR}"
)

if [ "$USE_TOOLCHAIN" -eq 1 ]; then
  env "CFLAGS=${PREFIX_MAP_FLAGS}" "CXXFLAGS=${PREFIX_MAP_FLAGS}" \
    cmake "${COMMON_CMAKE_ARGS[@]}" ${CMAKE_ARGS[@]+"${CMAKE_ARGS[@]}"}
else
  cmake "${COMMON_CMAKE_ARGS[@]}" \
    "-DCMAKE_C_FLAGS=${PREFIX_MAP_FLAGS}" \
    "-DCMAKE_CXX_FLAGS=${PREFIX_MAP_FLAGS}" \
    ${CMAKE_ARGS[@]+"${CMAKE_ARGS[@]}"}
fi

cmake --build "$build_dir" -j "$JOBS" --target crypto ssl

for rel in "ssl/libssl.a" "crypto/libcrypto.a"; do
  if [ -L "${build_dir}/${rel}" ] || [ ! -s "${build_dir}/${rel}" ] || [ ! -f "${build_dir}/${rel}" ]; then
    echo "FAIL: expected built static archive missing or empty: '${build_dir}/${rel}'" >&2
    exit 1
  fi
done

if [ ! -e "$OUT_DIR" ]; then
  mkdir -p -m 0755 -- "$OUT_DIR"
  created_out_dir=1
fi
abs_out="$(cd -- "$OUT_DIR" && pwd -P)"
abs_lib="${abs_out}/lib"

mkdir -m 0755 -- "$abs_lib"
cp -- "${build_dir}/ssl/libssl.a" "${abs_lib}/lib${AWSLC_SYMBOL_PREFIX}_ssl.a"
cp -- "${build_dir}/crypto/libcrypto.a" "${abs_lib}/lib${AWSLC_SYMBOL_PREFIX}_crypto.a"
chmod 0644 -- "${abs_lib}/lib${AWSLC_SYMBOL_PREFIX}_ssl.a" "${abs_lib}/lib${AWSLC_SYMBOL_PREFIX}_crypto.a"

write_cc_wrapper "$abs_out"
out_committed=1

echo "ok: built AWS-LC ${AWSLC_VERSION} (${ARCH}, prefix=${AWSLC_SYMBOL_PREFIX}) into ${abs_out}"
