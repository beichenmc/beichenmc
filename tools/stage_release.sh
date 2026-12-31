#!/usr/bin/env bash
# Release bundler for BeichenMC (Blood 0.0.28, unified Java core + gateway).
#
# Builds from this single workspace (no sibling checkout or external proxy):
#   - xbeichen host binary (--release --export-rt xbeichen.main)
#   - xbeichen_proxy Java gateway binary (--release xbeichen_proxy.main)
#   - xb_pregen CLI binary (--release xb_pregen.main)
#   - Built-in MIT Pure-Blood hot-reload plugins (--release --emit dylib):
#     --plugin-set full (default): 27 shipped, 0 deferred
#     --plugin-set priority: 14 Tier-1 shipped, 13 deferred (not shipped)
#
# Stages alongside:
#   - beichenmc (deploy/release/beichenmc, Bash 5.1+ supervised launcher)
#   - beichenmc-geyser (deploy/release/beichenmc-geyser, optional add-on launcher)
#   - Required docs (docs/PROXY_SETUP.md, docs/EULA_COMPLIANCE.md, docs/GEYSER.md)
#     and standard release docs/license
#
# Verifies:
#   - Non-symlink regular files, ELF64 LE format + target e_machine, and bash syntax/local-only resolution
#   - Zero native Bedrock package dependencies/symbols/strings in release binaries
#   - Dynamic plugin entry symbol exports (xb_plugin_on_event) and host --export-rt
#   - No forbidden runtime libraries (libjvm, libpython, etc.) or RPATH/string leaks
#   - Strict archive allowlist, executable modes, zero symlinks, zero Mojang assets
#   - ./tools/check-eula.sh passes
#   - SHA256SUMS generated and verified
#
# Never destructively cleans user-supplied --out directories; each run stages in
# a fresh private temp directory inside --out and promotes outputs on success.
set -euo pipefail

if [ "${BASH_VERSINFO[0]:-0}" -lt 4 ]; then
    echo "FAIL: Bash 4+ is required to run tools/stage_release.sh" >&2
    exit 1
fi

CALLER_PWD="$(pwd)"
ROOT="$(cd -- "$(dirname -- "$0")/.." && pwd)"
cd -- "$ROOT"

MIT_PLUGINS=(
    xb_perms
    xb_chat
    xb_chatcolor
    xb_anvilcolors
    xb_cmdhide
    xb_startcommands
    xb_sit
    xb_vanish
    xb_feather
    xb_voice
    xb_invwatch
    xb_invrollback
    xb_blocklog
    xb_builder
    xb_basics
    xb_teams
    xb_tab
    xb_worlds
    xb_npcs
    xb_menus
    xb_customcmd
    xb_combattag
    xb_regions
    xb_claims
    xb_holograms
    xb_graves
    xb_discordbridge
)

PRIORITY_PLUGINS=(
    xb_perms
    xb_cmdhide
    xb_vanish
    xb_invwatch
    xb_invrollback
    xb_blocklog
    xb_builder
    xb_voice
    xb_chat
    xb_chatcolor
    xb_anvilcolors
    xb_startcommands
    xb_feather
    xb_sit
)

if [ "${#MIT_PLUGINS[@]}" -ne 27 ]; then
    echo "FAIL: expected 27 MIT plugins in release manifest, got ${#MIT_PLUGINS[@]}" >&2
    exit 1
fi
if [ "${#PRIORITY_PLUGINS[@]}" -ne 14 ]; then
    echo "FAIL: expected 14 priority MIT plugins in release manifest, got ${#PRIORITY_PLUGINS[@]}" >&2
    exit 1
fi

declare -A PRIORITY_PLUGIN_MAP=()
for _p in "${PRIORITY_PLUGINS[@]}"; do
    PRIORITY_PLUGIN_MAP["$_p"]=1
done
DEFERRED_PRIORITY_PLUGINS=()
for _p in "${MIT_PLUGINS[@]}"; do
    if [ -z "${PRIORITY_PLUGIN_MAP[$_p]+x}" ]; then
        DEFERRED_PRIORITY_PLUGINS+=("$_p")
    fi
done
if [ "${#DEFERRED_PRIORITY_PLUGINS[@]}" -ne 13 ]; then
    echo "FAIL: expected 13 deferred MIT plugins for priority set, got ${#DEFERRED_PRIORITY_PLUGINS[@]}" >&2
    exit 1
fi

declare -A ALLOWED_PLUGINS=()
SELECTED_PLUGINS=()
PLUGIN_SET="full"
PLUGIN_SET_EXPLICIT=0

REQUIRED_ROOT_DOCS=(
    LICENSE
    README.md
    CHANGELOG.md
)
OPTIONAL_ROOT_DOCS=(
    CONTRIBUTING.md
    SECURITY.md
)
REQUIRED_SUBDOCS=(
    docs/PROXY_SETUP.md
    docs/EULA_COMPLIANCE.md
    docs/GEYSER.md
)
OPTIONAL_SUBDOCS=(
    docs/ARCHITECTURE.md
    docs/PLUGIN_GUIDE.md
    docs/MODDING_GUIDE.md
)

VERSION=""
OUT_DIR=""
OUT_DIR_EXPLICIT=0
ARCH=""
SKIP_BUILD=0
BIN_DIR=""
DO_STRIP=1
KEEP_STAGING=0
SKIP_PATH_CHECK=0

usage() {
    cat <<'USAGE'
usage: tools/stage_release.sh [options]
  --version VER       Release version label (default: git describe or dev)
  --out DIR           Output directory for tarball and SHA256SUMS (default: <repo>/dist/release)
  --arch LABEL        Platform label in archive name (default: linux-x86_64 or linux-arm64;
                      linux-aarch64 is canonicalized to linux-arm64)
  --plugin-set SET    Plugin bundling policy: full (default, 27 MIT plugins) or priority (14 Tier-1 plugins)
  --skip-build        Package prebuilt binaries from --bin-dir instead of compiling
  --bin-dir DIR       Directory containing prebuilt xbeichen, xbeichen_proxy, xb_pregen, and plugins/*.so
  --no-strip          Do not run `strip --strip-unneeded` on binaries and plugins
  --keep-staging      Keep the unpacked staging directory alongside the tarball (fails if destination exists)
  --skip-path-check   Downgrade embedded build/home path check from error to warning
  -h, --help          Show this help
USAGE
}

require_value() {
    local flag="$1"
    local argc="$2"
    local val="${3:-}"
    if [ "$argc" -lt 2 ] || [ -z "$val" ]; then
        echo "FAIL: $flag requires a non-empty value" >&2
        exit 1
    fi
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version) require_value "$1" "$#" "${2:-}"; VERSION="$2"; shift 2 ;;
        --out) require_value "$1" "$#" "${2:-}"; OUT_DIR="$2"; OUT_DIR_EXPLICIT=1; shift 2 ;;
        --arch) require_value "$1" "$#" "${2:-}"; ARCH="$2"; shift 2 ;;
        --plugin-set)
            if [ "$PLUGIN_SET_EXPLICIT" -eq 1 ]; then
                echo "FAIL: duplicate --plugin-set option" >&2
                exit 1
            fi
            require_value "$1" "$#" "${2:-}"
            PLUGIN_SET="$2"
            PLUGIN_SET_EXPLICIT=1
            shift 2
            ;;
        --plugin-set=*)
            if [ "$PLUGIN_SET_EXPLICIT" -eq 1 ]; then
                echo "FAIL: duplicate --plugin-set option" >&2
                exit 1
            fi
            PLUGIN_SET="${1#--plugin-set=}"
            if [ -z "$PLUGIN_SET" ]; then
                echo "FAIL: --plugin-set requires a non-empty value" >&2
                exit 1
            fi
            PLUGIN_SET_EXPLICIT=1
            shift
            ;;
        --skip-build) SKIP_BUILD=1; shift ;;
        --bin-dir) require_value "$1" "$#" "${2:-}"; BIN_DIR="$2"; shift 2 ;;
        --no-strip) DO_STRIP=0; shift ;;
        --keep-staging) KEEP_STAGING=1; shift ;;
        --skip-path-check) SKIP_PATH_CHECK=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "FAIL: unknown option: $1" >&2; usage >&2; exit 1 ;;
    esac
done

case "$PLUGIN_SET" in
    full)
        SELECTED_PLUGINS=("${MIT_PLUGINS[@]}")
        DEFERRED_PLUGINS=()
        EXPECTED_PLUGIN_COUNT=27
        EXPECTED_DEFERRED_COUNT=0
        ;;
    priority)
        SELECTED_PLUGINS=("${PRIORITY_PLUGINS[@]}")
        DEFERRED_PLUGINS=("${DEFERRED_PRIORITY_PLUGINS[@]}")
        EXPECTED_PLUGIN_COUNT=14
        EXPECTED_DEFERRED_COUNT=13
        ;;
    *)
        echo "FAIL: invalid --plugin-set value '$PLUGIN_SET' (expected 'full' or 'priority')" >&2
        exit 1
        ;;
esac
if [ "${#SELECTED_PLUGINS[@]}" -ne "$EXPECTED_PLUGIN_COUNT" ]; then
    echo "FAIL: internal plugin-set count mismatch for '$PLUGIN_SET': got ${#SELECTED_PLUGINS[@]}, expected $EXPECTED_PLUGIN_COUNT" >&2
    exit 1
fi
if [ "${#DEFERRED_PLUGINS[@]}" -ne "$EXPECTED_DEFERRED_COUNT" ]; then
    echo "FAIL: internal deferred plugin count mismatch for '$PLUGIN_SET': got ${#DEFERRED_PLUGINS[@]}, expected $EXPECTED_DEFERRED_COUNT" >&2
    exit 1
fi
for _p in "${SELECTED_PLUGINS[@]}"; do
    ALLOWED_PLUGINS["$_p"]=1
done

if [ "$SKIP_BUILD" -eq 0 ] && [ -n "$BIN_DIR" ]; then
    echo "FAIL: --bin-dir is only valid with --skip-build" >&2
    exit 1
fi

if [ "$SKIP_BUILD" -eq 1 ] && [ -z "$BIN_DIR" ]; then
    echo "FAIL: --skip-build requires --bin-dir DIR" >&2
    exit 1
fi

if [ -z "$VERSION" ]; then
    VERSION="$(git describe --tags --always --dirty 2>/dev/null || echo "dev")"
fi

if [ -z "$ARCH" ]; then
    os_name="$(uname -s | tr '[:upper:]' '[:lower:]')"
    mach="$(uname -m)"
    case "${os_name}-${mach}" in
        linux-x86_64|linux-amd64) ARCH="linux-x86_64" ;;
        linux-aarch64|linux-arm64) ARCH="linux-arm64" ;;
        *) ARCH="${os_name}-${mach}" ;;
    esac
fi

AWSLC_VERSION="5.19.0-1"
AWSLC_COMMIT="99ba05918ab9a80159d7404f8aefc2c21fb668ed"
AWSLC_SYMBOL_PREFIX="anomaly_awslc"
AWSLC_NOTICE_SHA256="f97c469fa666b51b3dae2e1530504a5ee73bbf47b980aa76746d26c271dd591d"
AWSLC_LICENSE_SHA256="8a363c35c80246c8d0274a99ac50d33fc7ffbdf93ad3743e65fab30a277f77c6"
AWSLC_NOTICE_HEADER=$'\n--- Third-Party Notice: AWS-LC (NOTICE.aws-lc) ---\n\n'
AWSLC_LICENSE_HEADER=$'\n--- Third-Party License: AWS-LC (LICENSE.aws-lc) ---\n\n'
AWSLC_TARGET=""
AWSLC_ARCHIVE_SHA256=""

# Canonicalize Linux architecture labels and enforce expected ELF64 e_machine.
case "$ARCH" in
    linux-x86_64|linux-amd64)
        ARCH="linux-x86_64"
        EXPECTED_ELF_MACHINE=62
        AWSLC_TARGET="linux-x64"
        AWSLC_ARCHIVE_SHA256="eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597"
        ;;
    linux-arm64|linux-aarch64)
        ARCH="linux-arm64"
        EXPECTED_ELF_MACHINE=183
        AWSLC_TARGET="linux-arm64"
        AWSLC_ARCHIVE_SHA256="8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699"
        ;;
    *)
        echo "FAIL: unsupported --arch '$ARCH' for stage_release.sh (expected linux-x86_64 or linux-arm64/linux-aarch64)" >&2
        exit 1
        ;;
esac

# Default to generic CPU baseline unless explicitly overridden by the caller.
export BLOOD_CPU="${BLOOD_CPU:-generic}"
export BLOOD_JOBS="${BLOOD_JOBS:-4}"
export BLOOD_CACHE_MAX_GB="${BLOOD_CACHE_MAX_GB:-40}"

# Sanitize archive filename tokens.
if ! [[ "$VERSION" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ ]] || [[ "$VERSION" == *..* ]]; then
    echo "FAIL: invalid --version label: $VERSION" >&2
    exit 1
fi
if ! [[ "$ARCH" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || [[ "$ARCH" == *..* ]]; then
    echo "FAIL: invalid --arch label: $ARCH" >&2
    exit 1
fi

# Resolve caller-supplied relative paths against the caller's working directory.
if [ "$OUT_DIR_EXPLICIT" -eq 1 ]; then
    case "$OUT_DIR" in
        /*) ;;
        *) OUT_DIR="$CALLER_PWD/$OUT_DIR" ;;
    esac
else
    OUT_DIR="$ROOT/dist/release"
fi

if [ -n "$BIN_DIR" ]; then
    case "$BIN_DIR" in
        /*) ;;
        *) BIN_DIR="$CALLER_PWD/$BIN_DIR" ;;
    esac
    if [ ! -d "$BIN_DIR" ]; then
        echo "FAIL: --bin-dir directory not found: $BIN_DIR" >&2
        exit 1
    fi
    BIN_DIR="$(cd -- "$BIN_DIR" && pwd)"
fi

if [ "$OUT_DIR" = "/" ]; then
    echo "FAIL: refusing to use / as --out directory" >&2
    exit 1
fi
mkdir -p -- "$OUT_DIR"
OUT_DIR="$(cd -- "$OUT_DIR" && pwd)"
if [ "$OUT_DIR" = "/" ]; then
    echo "FAIL: refusing to use / as --out directory" >&2
    exit 1
fi

BUNDLE_NAME="beichenmc-${VERSION}-${ARCH}"
TARBALL_NAME="${BUNDLE_NAME}.tar.gz"
FINAL_STAGING_DIR="$OUT_DIR/$BUNDLE_NAME"
TARBALL="$OUT_DIR/$TARBALL_NAME"
SUMS_FILE="$OUT_DIR/SHA256SUMS"

# Refuse destructive overwrites of symlinks, directories, or pre-existing kept staging dirs.
if [ -L "$TARBALL" ] || [ -d "$TARBALL" ]; then
    echo "FAIL: refusing to overwrite symlink or directory at $TARBALL" >&2
    exit 1
fi
if [ -L "$SUMS_FILE" ] || [ -d "$SUMS_FILE" ]; then
    echo "FAIL: refusing to overwrite symlink or directory at $SUMS_FILE" >&2
    exit 1
fi
if [ "$KEEP_STAGING" -eq 1 ] && { [ -e "$FINAL_STAGING_DIR" ] || [ -L "$FINAL_STAGING_DIR" ]; }; then
    echo "FAIL: refusing to overwrite existing staging path $FINAL_STAGING_DIR (use a fresh --out directory)" >&2
    exit 1
fi

require_tool() {
    local tool="$1"
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "FAIL: required tool not found on PATH: $tool" >&2
        exit 1
    fi
}

REQUIRED_BLOOD_VERSION="0.0.28"

# Normalize member times, even for independently staged copies of identical inputs.
# A caller may use the source revision timestamp; no wall-clock default.
archive_epoch=${SOURCE_DATE_EPOCH-0}
if ! [[ "$archive_epoch" =~ ^[0-9]{1,10}$ ]] || (( 10#$archive_epoch > 8589934591 )); then
    echo "FAIL: SOURCE_DATE_EPOCH must be an unsigned tar timestamp (0..8589934591)" >&2
    exit 1
fi

WORK_DIR=""
cleanup() {
    local rc=$?
    if [ -n "$WORK_DIR" ] && [ "$WORK_DIR" != "/" ] && [ ! -L "$WORK_DIR" ] && [ -d "$WORK_DIR" ]; then
        rm -rf -- "$WORK_DIR"
    fi
    return "$rc"
}
trap cleanup EXIT

assert_regular_nonempty() {
    local path="$1"
    if [ -L "$path" ] || [ ! -f "$path" ]; then
        echo "FAIL: expected regular non-symlink file: $path" >&2
        exit 1
    fi
    if [ ! -s "$path" ]; then
        echo "FAIL: file is empty: $path" >&2
        exit 1
    fi
}

assert_real_dir_nofollow() {
    local path="$1"
    local label="$2"
    if [ -L "$path" ] || [ ! -d "$path" ]; then
        echo "FAIL: expected real non-symlink directory for $label: $path" >&2
        exit 1
    fi
}

require_blood_pkg_cache() {
    local pkg_cache="${BLOOD_PKG_CACHE:-}"
    if [ -z "$pkg_cache" ]; then
        echo "FAIL: BLOOD_PKG_CACHE must be set to the verified Blood package cache directory" >&2
        exit 1
    fi
    case "$pkg_cache" in
        /*) ;;
        *) pkg_cache="$CALLER_PWD/$pkg_cache" ;;
    esac
    while [ "$pkg_cache" != "/" ] && [[ "$pkg_cache" == */ ]]; do
        pkg_cache="${pkg_cache%/}"
    done
    if [ "$pkg_cache" = "/" ]; then
        echo "FAIL: refusing to use / as BLOOD_PKG_CACHE" >&2
        exit 1
    fi
    RESOLVED_BLOOD_PKG_CACHE="$pkg_cache"
}

AWSLC_NOTICE_FILE=""
AWSLC_LICENSE_FILE=""
RESOLVED_BLOOD_PKG_CACHE=""

resolve_awslc_licenses() {
    require_blood_pkg_cache
    local pkg_cache="$RESOLVED_BLOOD_PKG_CACHE"
    assert_real_dir_nofollow "$pkg_cache" "BLOOD_PKG_CACHE"
    local native_dir="$pkg_cache/native"
    assert_real_dir_nofollow "$native_dir" "AWS-LC native cache directory"
    local slot="$native_dir/$AWSLC_ARCHIVE_SHA256"
    assert_real_dir_nofollow "$slot" "pinned AWS-LC $AWSLC_TARGET archive slot ($AWSLC_ARCHIVE_SHA256)"

    local inc_dir="$slot/include"
    local lib_dir="$slot/lib"
    if [ -L "$inc_dir" ] || [ -L "$lib_dir" ]; then
        echo "FAIL: refusing symlinked include/lib directory inside AWS-LC slot: $slot" >&2
        exit 1
    fi
    if [ ! -d "$inc_dir" ] && [ ! -d "$lib_dir" ]; then
        echo "FAIL: AWS-LC archive slot missing include/ and lib/ directories: $slot" >&2
        exit 1
    fi

    local receipt="$slot/.archive-sha256"
    assert_regular_nonempty "$receipt"
    local receipt_size receipt_hex receipt_raw receipt_val
    receipt_size="$(wc -c < "$receipt" | tr -d '[:space:]')"
    if ! [[ "$receipt_size" =~ ^[0-9]+$ ]] || [ "$receipt_size" -le 0 ] || [ "$receipt_size" -gt 128 ]; then
        echo "FAIL: AWS-LC archive receipt size out of bounds ($receipt_size bytes): $receipt" >&2
        exit 1
    fi
    receipt_hex="$(od -An -tx1 -v -- "$receipt" | tr '\r\n\t' '   ')"
    if [[ " ${receipt_hex} " == *" 00 "* ]]; then
        echo "FAIL: AWS-LC archive receipt contains NUL byte: $receipt" >&2
        exit 1
    fi
    receipt_raw="$(cat -- "$receipt"; printf 'x')"
    receipt_raw="${receipt_raw%x}"
    receipt_val="${receipt_raw#"${receipt_raw%%[![:space:]]*}"}"
    receipt_val="${receipt_val%"${receipt_val##*[![:space:]]}"}"
    if [ "$receipt_val" != "$AWSLC_ARCHIVE_SHA256" ]; then
        echo "FAIL: AWS-LC archive receipt mismatch in $receipt (expected $AWSLC_ARCHIVE_SHA256)" >&2
        exit 1
    fi

    local meta_file="$slot/metadata.json"
    if [ -L "$meta_file" ]; then
        echo "FAIL: refusing symlinked AWS-LC metadata.json: $meta_file" >&2
        exit 1
    fi
    if [ -e "$meta_file" ]; then
        assert_regular_nonempty "$meta_file"
        if ! grep -Eq "\"target\"[[:space:]]*:[[:space:]]*\"${AWSLC_TARGET}\"" -- "$meta_file"; then
            echo "FAIL: AWS-LC metadata.json target mismatch in $meta_file (expected $AWSLC_TARGET)" >&2
            exit 1
        fi
        if ! grep -Eq "\"version\"[[:space:]]*:[[:space:]]*\"${AWSLC_VERSION//./\\.}\"" -- "$meta_file"; then
            echo "FAIL: AWS-LC metadata.json version mismatch in $meta_file (expected $AWSLC_VERSION)" >&2
            exit 1
        fi
        if ! grep -Eq "\"symbol_prefix\"[[:space:]]*:[[:space:]]*\"${AWSLC_SYMBOL_PREFIX}\"" -- "$meta_file"; then
            echo "FAIL: AWS-LC metadata.json symbol_prefix mismatch in $meta_file (expected $AWSLC_SYMBOL_PREFIX)" >&2
            exit 1
        fi
        if ! grep -Eq "\"commit\"[[:space:]]*:[[:space:]]*\"${AWSLC_COMMIT}\"" -- "$meta_file"; then
            echo "FAIL: AWS-LC metadata.json commit mismatch in $meta_file (expected $AWSLC_COMMIT)" >&2
            exit 1
        fi
    fi

    local licenses_dir="$slot/licenses"
    assert_real_dir_nofollow "$licenses_dir" "AWS-LC licenses directory"
    local notice_file="$licenses_dir/NOTICE.aws-lc"
    local license_file="$licenses_dir/LICENSE.aws-lc"
    assert_regular_nonempty "$notice_file"
    assert_regular_nonempty "$license_file"

    local notice_sha license_sha
    notice_sha="$(sha256sum -- "$notice_file" | awk '{print $1}')"
    if [ "$notice_sha" != "$AWSLC_NOTICE_SHA256" ]; then
        echo "FAIL: pinned AWS-LC NOTICE.aws-lc SHA-256 mismatch in $notice_file (expected $AWSLC_NOTICE_SHA256, got $notice_sha)" >&2
        exit 1
    fi
    license_sha="$(sha256sum -- "$license_file" | awk '{print $1}')"
    if [ "$license_sha" != "$AWSLC_LICENSE_SHA256" ]; then
        echo "FAIL: pinned AWS-LC LICENSE.aws-lc SHA-256 mismatch in $license_file (expected $AWSLC_LICENSE_SHA256, got $license_sha)" >&2
        exit 1
    fi

    AWSLC_NOTICE_FILE="$notice_file"
    AWSLC_LICENSE_FILE="$license_file"
}

# Fail fast on missing required prebuilt binaries before probing Linux ELF binutils.
if [ "$SKIP_BUILD" -eq 1 ]; then
    assert_regular_nonempty "$BIN_DIR/xbeichen"
    assert_regular_nonempty "$BIN_DIR/xbeichen_proxy"
    assert_regular_nonempty "$BIN_DIR/xb_pregen"
fi

require_tool cmp
require_tool tar
require_tool gzip
require_tool sha256sum
require_tool od
require_tool install
require_tool find
require_tool nm
require_tool strings
require_tool readelf
if [ "$DO_STRIP" -eq 1 ]; then
    require_tool strip
fi

if [ "$SKIP_BUILD" -eq 1 ]; then
    resolve_awslc_licenses
else
    require_blood_pkg_cache
fi

WORK_DIR="$(mktemp -d "$OUT_DIR/.stage-${BUNDLE_NAME}.XXXXXX")"
STAGING_DIR="$WORK_DIR/$BUNDLE_NAME"
WORK_TARBALL="$WORK_DIR/$TARBALL_NAME"
WORK_SUMS="$WORK_DIR/SHA256SUMS"
LEAK_PATTERNS="$WORK_DIR/leak-patterns.txt"
mkdir -p -- "$STAGING_DIR/plugins" "$STAGING_DIR/docs"

copy_regular_file() {
    local src="$1"
    local dst="$2"
    local mode="$3"
    assert_regular_nonempty "$src"
    install -m "$mode" -- "$src" "$dst"
}

assert_elf() {
    local path="$1"
    assert_regular_nonempty "$path"
    local magic
    magic="$(head -c 4 -- "$path" | od -An -tx1 | tr -d ' \n')"
    if [ "$magic" != "7f454c46" ]; then
        echo "FAIL: expected ELF binary, got magic '$magic' for $(basename -- "$path")" >&2
        exit 1
    fi
    local hdr_bytes ei_class ei_data em_lo em_hi e_machine
    read -r -a hdr_bytes <<< "$(od -An -tu1 -j 0 -N 20 -- "$path" | tr '\n' ' ')"
    if [ "${#hdr_bytes[@]}" -lt 20 ]; then
        echo "FAIL: truncated ELF header for $(basename -- "$path")" >&2
        exit 1
    fi
    ei_class="${hdr_bytes[4]}"
    ei_data="${hdr_bytes[5]}"
    if [ "$ei_class" -ne 2 ]; then
        echo "FAIL: expected ELF64 (EI_CLASS=2), got EI_CLASS=$ei_class for $(basename -- "$path")" >&2
        exit 1
    fi
    if [ "$ei_data" -ne 1 ]; then
        echo "FAIL: expected little-endian ELF (EI_DATA=1), got EI_DATA=$ei_data for $(basename -- "$path")" >&2
        exit 1
    fi
    em_lo="${hdr_bytes[18]}"
    em_hi="${hdr_bytes[19]}"
    e_machine=$(( em_lo + em_hi * 256 ))
    if [ "$e_machine" -ne "$EXPECTED_ELF_MACHINE" ]; then
        echo "FAIL: ELF e_machine mismatch for $(basename -- "$path") ($ARCH): expected $EXPECTED_ELF_MACHINE, got $e_machine" >&2
        exit 1
    fi
}

check_launcher() {
    local path="$1"
    local is_main="$2"
    local name
    name="$(basename -- "$path")"
    assert_regular_nonempty "$path"
    if LC_ALL=C grep -q $'\r' -- "$path"; then
        echo "FAIL: launcher $name contains CRLF line endings" >&2
        exit 1
    fi
    local shebang
    shebang="$(head -n 1 -- "$path")"
    if ! [[ "$shebang" =~ ^#!(/(usr/)?bin/(env[[:space:]]+)?)bash([[:space:]]|$) ]]; then
        echo "FAIL: launcher $name must use a bash shebang (got: $shebang)" >&2
        exit 1
    fi
    if ! bash -n -- "$path"; then
        echo "FAIL: launcher $name failed bash -n syntax check" >&2
        exit 1
    fi
    if [ "$is_main" -eq 1 ]; then
        if grep -vE '^[[:space:]]*#' -- "$path" | grep -E '\.\./xbeichen-proxy|command[[:space:]]+-v[[:space:]]+(xbeichen|xbeichen_proxy|xb_pregen|beichenmc-proxy)\b' >/dev/null; then
            echo "FAIL: launcher $name must resolve binaries next to launcher only (no sibling proxy or PATH fallback)" >&2
            exit 1
        fi
    fi
}

check_no_native_bedrock_symbols() {
    local bin="$1"
    local stage_label="$2"
    local hits
    hits="$({ nm --defined-only -- "$bin" 2>/dev/null || true; nm -D -- "$bin" 2>/dev/null || true; } | grep -iE 'xb_geyser|xb_bedrock_proto|xb_bedrock_raknet|xb_bedrock_nethernet' | head -n 5 || true)"
    if [ -n "$hits" ]; then
        echo "FAIL: native Bedrock symbol detected in $(basename -- "$bin") ($stage_label):" >&2
        printf '%s\n' "$hits" | sed 's/^/  /' >&2
        exit 1
    fi
}

add_leak_pattern() {
    local p="$1"
    case "$p" in
        ""|"/"|"/tmp"|"/var"|"/usr"|"/opt"|"/bin"|"/etc"|"/run") return 0 ;;
    esac
    printf '%s\n' "$p"
}

BLOOD_ARGS=()
if [ -n "${BLOOD_DB:-}" ]; then
    case "$BLOOD_DB" in
        /*) ;;
        *) BLOOD_DB="$CALLER_PWD/$BLOOD_DB" ;;
    esac
    BLOOD_ARGS+=("--db" "$BLOOD_DB")
fi

if [ "$SKIP_BUILD" -eq 0 ]; then
    require_tool blood
    for mf in "$ROOT/apps/xbeichen_proxy/package.blood" "$ROOT/pkg/xb_proxy_core/package.blood"; do
        assert_regular_nonempty "$mf"
        if sed 's|//.*||' -- "$mf" | grep -E 'xb_geyser|xb_bedrock_(proto|raknet|nethernet)' >/dev/null; then
            echo "FAIL: native Bedrock package dependency detected in $mf" >&2
            exit 1
        fi
    done

    echo "=== Building BeichenMC release bundle ($BUNDLE_NAME) ==="
    blood_ver="$(blood --version)"
    echo "blood version: $blood_ver"
    if ! [[ "$blood_ver" =~ ^blood[[:space:]]+${REQUIRED_BLOOD_VERSION//./\\.}([[:space:]]|$) ]]; then
        echo "FAIL: expected Blood ${REQUIRED_BLOOD_VERSION}, got: $blood_ver" >&2
        exit 1
    fi
    echo "BLOOD_CPU: $BLOOD_CPU (expected ELF e_machine=$EXPECTED_ELF_MACHINE)"

    echo "[1/4] Building xbeichen (--release --export-rt)..."
    blood "${BLOOD_ARGS[@]}" build --release --export-rt xbeichen.main -o "$STAGING_DIR/xbeichen"

    echo "[2/4] Building xbeichen_proxy (--release)..."
    blood "${BLOOD_ARGS[@]}" build --release xbeichen_proxy.main -o "$STAGING_DIR/xbeichen_proxy"

    echo "[3/4] Building xb_pregen (--release)..."
    blood "${BLOOD_ARGS[@]}" build --release xb_pregen.main -o "$STAGING_DIR/xb_pregen"

    echo "[4/4] Building ${#SELECTED_PLUGINS[@]} MIT Pure-Blood hot-reload plugins (plugin-set=$PLUGIN_SET, --release --emit dylib)..."
    idx=0
    for plugin in "${SELECTED_PLUGINS[@]}"; do
        idx=$((idx + 1))
        # Blood also emits a .state-abi.json build receipt. Only the
        # verified library belongs in the runtime archive.
        so_out="$WORK_DIR/${plugin}.so"
        assert_regular_nonempty "$ROOT/plugins/${plugin}/package.blood"
        assert_regular_nonempty "$ROOT/plugins/${plugin}/main.blood"
        printf '  (%2d/%2d) %s\n' "$idx" "${#SELECTED_PLUGINS[@]}" "$plugin"
        blood "${BLOOD_ARGS[@]}" build --release --emit dylib \
            --state-type xb_api.HotPluginContext \
            "${plugin}.on_event" \
            -o "$so_out"
        assert_regular_nonempty "$so_out"
        assert_regular_nonempty "$so_out.state-abi.json"
        if [ "$idx" -gt 1 ] && ! cmp -s -- "$WORK_DIR/${SELECTED_PLUGINS[0]}.so.state-abi.json" "$so_out.state-abi.json"; then
            echo "FAIL: plugin $plugin uses a different state ABI" >&2
            exit 1
        fi
        mv -- "$so_out" "$STAGING_DIR/plugins/${plugin}.so"
    done
else
    echo "=== Packaging prebuilt artifacts from $BIN_DIR ($BUNDLE_NAME, plugin-set=$PLUGIN_SET) ==="
    copy_regular_file "$BIN_DIR/xbeichen" "$STAGING_DIR/xbeichen" 0755
    copy_regular_file "$BIN_DIR/xbeichen_proxy" "$STAGING_DIR/xbeichen_proxy" 0755
    copy_regular_file "$BIN_DIR/xb_pregen" "$STAGING_DIR/xb_pregen" 0755
    if [ -d "$BIN_DIR/plugins" ]; then
        while IFS= read -r -d '' found_so; do
            found_base="$(basename -- "$found_so")"
            found_name="${found_base%.so}"
            if ! [[ "$found_name" =~ ^[a-z0-9_]+$ ]] || [ -z "${ALLOWED_PLUGINS[$found_name]+x}" ]; then
                echo "FAIL: unexpected prebuilt plugin for plugin-set='$PLUGIN_SET': $found_so" >&2
                exit 1
            fi
        done < <(find "$BIN_DIR/plugins" -maxdepth 1 \( -type f -o -type l \) -name '*.so' -print0)
    fi
    for plugin in "${SELECTED_PLUGINS[@]}"; do
        src_so="$BIN_DIR/plugins/${plugin}.so"
        if [ ! -e "$src_so" ] && [ ! -L "$src_so" ]; then
            echo "FAIL: missing prebuilt plugin: $src_so" >&2
            exit 1
        fi
        copy_regular_file "$src_so" "$STAGING_DIR/plugins/${plugin}.so" 0755
    done
fi

ALL_BINS=(
    "$STAGING_DIR/xbeichen"
    "$STAGING_DIR/xbeichen_proxy"
    "$STAGING_DIR/xb_pregen"
)
for plugin in "${SELECTED_PLUGINS[@]}"; do
    ALL_BINS+=("$STAGING_DIR/plugins/${plugin}.so")
done

# Stage launcher pair directly from this repository (never symlinks or PATH fallbacks).
echo "=== Staging and verifying launchers ==="
copy_regular_file "$ROOT/deploy/release/beichenmc" "$STAGING_DIR/beichenmc" 0755
copy_regular_file "$ROOT/deploy/release/beichenmc-geyser" "$STAGING_DIR/beichenmc-geyser" 0755
check_launcher "$STAGING_DIR/beichenmc" 1
check_launcher "$STAGING_DIR/beichenmc-geyser" 0

# Verify compiled binaries/plugins are regular non-symlink ELF64 LE objects for target arch with no native Bedrock symbols.
echo "=== Verifying ELF format (arch=$ARCH, e_machine=$EXPECTED_ELF_MACHINE) and zero native Bedrock symbols (pre-strip) ==="
for bin in "${ALL_BINS[@]}"; do
    assert_elf "$bin"
    check_no_native_bedrock_symbols "$bin" "pre-strip"
done
chmod 0755 -- "${ALL_BINS[@]}"

# Strip debug/local symbols while preserving .dynsym required by --export-rt and plugins.
if [ "$DO_STRIP" -eq 1 ]; then
    echo "=== Stripping unneeded symbols (preserving .dynsym) ==="
    strip --strip-unneeded -- "${ALL_BINS[@]}"
    chmod 0755 -- "${ALL_BINS[@]}"
fi

"$ROOT/tools/plugin_guard.sh" "$STAGING_DIR/xbeichen" "$STAGING_DIR"/plugins/*.so
for bin in "${ALL_BINS[@]}"; do
    check_no_native_bedrock_symbols "$bin" "post-strip"
    und_bedrock="$(nm -D -- "$bin" 2>/dev/null | grep -iE 'xb_geyser|xb_bedrock_proto|xb_bedrock_raknet|xb_bedrock_nethernet' | head -n 5 || true)"
    if [ -n "$und_bedrock" ]; then
        echo "FAIL: native Bedrock dynamic symbol detected in $(basename -- "$bin"):" >&2
        printf '%s\n' "$und_bedrock" | sed 's/^/  /' >&2
        exit 1
    fi
done
echo "ok: host exports, all ${#SELECTED_PLUGINS[@]} plugin exports (plugin-set=$PLUGIN_SET), and zero native Bedrock symbols verified"

# Build literal leak-pattern list (never uses regex escaping on arbitrary paths).
{
    add_leak_pattern "/home/"
    add_leak_pattern "/Users/"
    add_leak_pattern "/root/"
    add_leak_pattern "$ROOT"
    add_leak_pattern "$CALLER_PWD"
    add_leak_pattern "${HOME:-}"
    add_leak_pattern "$OUT_DIR"
    add_leak_pattern "$WORK_DIR"
    add_leak_pattern "${BIN_DIR:-}"
    add_leak_pattern "${BLOOD_DB:-}"
    add_leak_pattern "${BLOOD_PKG_CACHE:-}"
    add_leak_pattern "${BLOOD_CACHE_DIR:-}"
} | sort -u > "$LEAK_PATTERNS"

# Check ELF runtime library dependencies, RPATH/RUNPATH, native Bedrock strings, and build/home path leaks.
echo "=== Checking ELF dependencies, native Bedrock strings, and path leaks ==="
path_leaks=0
for bin in "${ALL_BINS[@]}"; do
    bin_name="$(basename -- "$bin")"
    bin_leaked=0

    # The Linux release requires glibc 2.38 or older public symbols.
    # This includes the plugins, not just the three executables.
    LC_ALL=C readelf --version-info -- "$bin" | awk '
        /Name: GLIBC_(ABI_DT_RELR|PRIVATE)([[:space:]]|$)/ {
            print "FAIL: non-portable glibc requirement in " file ": " $0 > "/dev/stderr"
            failed=1
        }
        /Name: GLIBC_[0-9]/ {
            split($0, part, "Name: GLIBC_")
            split(part[2], v, /[. ]/)
            if (v[1]+0 > 2 || (v[1]+0 == 2 && v[2]+0 > 38)) {
                print "FAIL: requires GLIBC_" v[1] "." v[2] ": " file > "/dev/stderr"
                failed=1
            }
        }
        END { exit failed }
    ' file="$bin_name"
    dyn_info="$(readelf -d -- "$bin")"
    if grep -Eq '\(RELR(SZ|ENT)?\)' <<< "$dyn_info"; then
        echo "FAIL: packed relative relocations in $bin_name" >&2
        exit 1
    fi
    bad_needed="$(printf '%s\n' "$dyn_info" | grep '(NEEDED)' | grep -iE 'libjvm|libpython|libbedrock|libgeyser|libssl|libcrypto|anomaly_awslc' | head -n 5 || true)"
    if [ -n "$bad_needed" ]; then
        echo "FAIL: forbidden runtime library dependency in $bin_name:" >&2
        printf '%s\n' "$bad_needed" | sed 's/^/  /' >&2
        exit 1
    fi

    bedrock_str="$(strings -- "$bin" | grep -E 'xb_geyser[._:/]|xb_bedrock_(proto|raknet|nethernet)|bedrock/mappings\.bin\.zlib' | head -n 5 || true)"
    if [ -n "$bedrock_str" ]; then
        echo "FAIL: native Bedrock identifier/resource string detected in $bin_name:" >&2
        printf '%s\n' "$bedrock_str" | sed 's/^/  /' >&2
        exit 1
    fi

    rpath_lines="$(printf '%s\n' "$dyn_info" | grep -E '\((RPATH|RUNPATH)\)' || true)"
    if [ -n "$rpath_lines" ]; then
        rpath_hits="$(printf '%s\n' "$rpath_lines" | grep -F -f "$LEAK_PATTERNS" | head -n 5 || true)"
        if [ -n "$rpath_hits" ]; then
            bin_leaked=1
            echo "LEAK (RPATH/RUNPATH) in $bin_name:" >&2
            printf '%s\n' "$rpath_hits" | sed 's/^/  /' >&2
        fi
    fi

    hits="$(strings -- "$bin" | grep -F -f "$LEAK_PATTERNS" | head -n 5 || true)"
    if [ -n "$hits" ]; then
        bin_leaked=1
        echo "LEAK in $bin_name:" >&2
        printf '%s\n' "$hits" | sed 's/^/  /' >&2
    fi

    if [ "$bin_leaked" -ne 0 ]; then
        path_leaks=$((path_leaks + 1))
    fi
done

if [ "$path_leaks" -gt 0 ]; then
    if [ "$SKIP_PATH_CHECK" -eq 1 ]; then
        echo "WARN: $path_leaks artifact(s) contain build/home path strings (--skip-path-check set)" >&2
    else
        echo "FAIL: $path_leaks artifact(s) contain leaked build/home path strings" >&2
        exit 1
    fi
else
    echo "ok: zero forbidden deps, native Bedrock strings, or build/home paths found"
fi

# Include required and standard release documentation and MIT license.
for doc in "${REQUIRED_ROOT_DOCS[@]}"; do
    copy_regular_file "$ROOT/$doc" "$STAGING_DIR/$doc" 0644
done
# Prepend a bundle-accurate manifest header to the packaged archive README.md (D5-PACK-DOCS-01).
shipped_list="$(printf '%s, ' "${SELECTED_PLUGINS[@]}")"
shipped_list="${shipped_list%, }"
if [ "${#DEFERRED_PLUGINS[@]}" -gt 0 ]; then
    deferred_list="$(printf '%s, ' "${DEFERRED_PLUGINS[@]}")"
    deferred_list="${deferred_list%, }"
else
    deferred_list="none"
fi
archive_readme_tmp="$WORK_DIR/README.archive.md"
{
    printf '> **Packaged Release Manifest** — Bundle: `%s` · Platform: `%s`\n' "$BUNDLE_NAME" "$ARCH"
    printf '> - **Plugin set:** `%s` (%d shipped in `./plugins/*.so`, %d deferred / not shipped)\n' "$PLUGIN_SET" "$EXPECTED_PLUGIN_COUNT" "$EXPECTED_DEFERRED_COUNT"
    printf '> - **Shipped plugins (%d):** %s\n' "$EXPECTED_PLUGIN_COUNT" "$shipped_list"
    printf '> - **Deferred plugins (%d):** %s\n' "$EXPECTED_DEFERRED_COUNT" "$deferred_list"
    printf '> - **Launch policy:** `./beichenmc` defaults to `--standalone` (unless `BEICHEN_EDGE_GATE=0`); `--backend` and `--proxy` exec adjacent binaries directly with EULA preflight and no PATH fallback. Plugins are never auto-enabled.\n'
    printf '> - **Optional Geyser prerequisite:** Java 21+ plus Python 3 with PyYAML at `/usr/bin/python3` or `/usr/local/bin/python3` (isolated `-I` mode; `PATH` is not searched for Python) to validate non-symlink `Geyser-Standalone.jar` (`PK0304`) and UTF-8 YAML mapping `config.yml`.\n\n'
    cat -- "$STAGING_DIR/README.md"
} > "$archive_readme_tmp"
install -m 0644 -- "$archive_readme_tmp" "$STAGING_DIR/README.md"
expected_readme_line="> - **Plugin set:** \`${PLUGIN_SET}\` (${EXPECTED_PLUGIN_COUNT} shipped in \`./plugins/*.so\`, ${EXPECTED_DEFERRED_COUNT} deferred / not shipped)"
if ! grep -Fq -- "$expected_readme_line" "$STAGING_DIR/README.md"; then
    echo "FAIL: staged archive README.md missing expected plugin-set manifest line" >&2
    exit 1
fi
if ! grep -q "MIT License" -- "$ROOT/LICENSE"; then
    echo "FAIL: LICENSE does not contain 'MIT License'" >&2
    exit 1
fi
if [ -z "$AWSLC_NOTICE_FILE" ] || [ -z "$AWSLC_LICENSE_FILE" ]; then
    resolve_awslc_licenses
fi
archive_license_tmp="$WORK_DIR/LICENSE.archive"
{
    cat -- "$ROOT/LICENSE"
    printf '%s' "$AWSLC_NOTICE_HEADER"
    cat -- "$AWSLC_NOTICE_FILE"
    printf '%s' "$AWSLC_LICENSE_HEADER"
    cat -- "$AWSLC_LICENSE_FILE"
} > "$archive_license_tmp"
install -m 0644 -- "$archive_license_tmp" "$STAGING_DIR/LICENSE"
root_lic_bytes="$(wc -c < "$ROOT/LICENSE" | tr -d '[:space:]')"
notice_lic_bytes="$(wc -c < "$AWSLC_NOTICE_FILE" | tr -d '[:space:]')"
awslc_lic_bytes="$(wc -c < "$AWSLC_LICENSE_FILE" | tr -d '[:space:]')"
expected_lic_bytes=$(( root_lic_bytes + ${#AWSLC_NOTICE_HEADER} + notice_lic_bytes + ${#AWSLC_LICENSE_HEADER} + awslc_lic_bytes ))
actual_lic_bytes="$(wc -c < "$STAGING_DIR/LICENSE" | tr -d '[:space:]')"
if [ "$actual_lic_bytes" -ne "$expected_lic_bytes" ]; then
    echo "FAIL: staged archive LICENSE byte length mismatch (expected $expected_lic_bytes, got $actual_lic_bytes)" >&2
    exit 1
fi
if ! cmp -n "$root_lic_bytes" -- "$ROOT/LICENSE" "$STAGING_DIR/LICENSE"; then
    echo "FAIL: staged archive LICENSE does not preserve exact root MIT LICENSE prefix" >&2
    exit 1
fi
if ! grep -Fq -- "--- Third-Party Notice: AWS-LC (NOTICE.aws-lc) ---" -- "$STAGING_DIR/LICENSE" || \
   ! grep -Fq -- "--- Third-Party License: AWS-LC (LICENSE.aws-lc) ---" -- "$STAGING_DIR/LICENSE"; then
    echo "FAIL: staged archive LICENSE missing expected AWS-LC notice/license headers" >&2
    exit 1
fi
for doc in "${OPTIONAL_ROOT_DOCS[@]}"; do
    if [ -e "$ROOT/$doc" ] || [ -L "$ROOT/$doc" ]; then
        copy_regular_file "$ROOT/$doc" "$STAGING_DIR/$doc" 0644
    fi
done
for doc in "${REQUIRED_SUBDOCS[@]}"; do
    copy_regular_file "$ROOT/$doc" "$STAGING_DIR/$doc" 0644
done
for doc in "${OPTIONAL_SUBDOCS[@]}"; do
    if [ -e "$ROOT/$doc" ] || [ -L "$ROOT/$doc" ]; then
        copy_regular_file "$ROOT/$doc" "$STAGING_DIR/$doc" 0644
    fi
done

chmod 0755 -- "$STAGING_DIR" "$STAGING_DIR/plugins" "$STAGING_DIR/docs"

# Reject symlinks or special files anywhere in the staging tree.
bad_special="$(find "$STAGING_DIR" -mindepth 1 \( -type l -o \( ! -type f -a ! -type d \) \) -print)"
if [ -n "$bad_special" ]; then
    echo "FAIL: symlink or special file detected in staging tree:" >&2
    printf '%s\n' "$bad_special" >&2
    exit 1
fi

echo "=== Packaging $TARBALL_NAME ==="
LC_ALL=C tar --sort=name --mtime="@$archive_epoch" --owner=0 --group=0 --numeric-owner \
    -C "$WORK_DIR" -cf - "$BUNDLE_NAME" | gzip -n > "$WORK_TARBALL"

# Strictly validate tarball entry types, modes, allowlist, plugin count, and required files.
echo "=== Verifying archive contents (allowlist, modes, zero symlinks, zero Mojang assets) ==="
tar_list="$(tar -tzf "$WORK_TARBALL")"
tar_verbose="$(tar -tvzf "$WORK_TARBALL")"

dup_entries="$(printf '%s\n' "$tar_list" | sort | uniq -d || true)"
if [ -n "$dup_entries" ]; then
    echo "FAIL: duplicate entries detected in tarball:" >&2
    printf '%s\n' "$dup_entries" >&2
    exit 1
fi

declare -A SEEN_FILES=()
declare -A EXEC_FILES=()
while IFS= read -r line; do
    [ -n "$line" ] || continue
    case "$line" in
        *" -> "*|*" link to "*)
            echo "FAIL: link entry detected in tarball: $line" >&2
            exit 1
            ;;
    esac
    read -r mode _ _ _ _ entry <<< "$line"
    if [ "$entry" = "$BUNDLE_NAME" ] || [ "$entry" = "${BUNDLE_NAME}/" ]; then
        case "$mode" in d*) ;; *) echo "FAIL: bundle root is not a directory: $line" >&2; exit 1 ;; esac
        continue
    fi
    case "$entry" in
        "${BUNDLE_NAME}/"*) rel="${entry#"${BUNDLE_NAME}/"}" ;;
        *) echo "FAIL: archive entry outside bundle root '$BUNDLE_NAME/': $entry" >&2; exit 1 ;;
    esac
    case "$mode" in
        d*)
            case "$rel" in
                "plugins"|"plugins/"|"docs"|"docs/") ;;
                *) echo "FAIL: unexpected directory in release tarball: $entry" >&2; exit 1 ;;
            esac
            ;;
        -*)
            SEEN_FILES["$rel"]=1
            if [[ "$mode" =~ ^-rwx[r-][w-]x[r-][w-]x[.+]?$ ]]; then
                EXEC_FILES["$rel"]=1
            fi
            ;;
        *)
            echo "FAIL: non-regular, non-directory entry in release tarball: $line" >&2
            exit 1
            ;;
    esac
done <<< "$tar_verbose"

so_count=0
while IFS= read -r entry; do
    [ -n "$entry" ] || continue
    if [ "$entry" = "$BUNDLE_NAME" ] || [ "$entry" = "${BUNDLE_NAME}/" ]; then
        continue
    fi
    case "$entry" in
        "${BUNDLE_NAME}/"*) rel="${entry#"${BUNDLE_NAME}/"}" ;;
        *) echo "FAIL: archive entry outside bundle root '$BUNDLE_NAME/': $entry" >&2; exit 1 ;;
    esac
    case "$rel" in
        "plugins"|"plugins/"|"docs"|"docs/")
            ;;
        "beichenmc"|"beichenmc-geyser"|"xbeichen"|"xbeichen_proxy"|"xb_pregen")
            ;;
        "LICENSE"|"README.md"|"CHANGELOG.md"|"CONTRIBUTING.md"|"SECURITY.md")
            ;;
        "docs/PROXY_SETUP.md"|"docs/EULA_COMPLIANCE.md"|"docs/GEYSER.md"|"docs/ARCHITECTURE.md"|"docs/PLUGIN_GUIDE.md"|"docs/MODDING_GUIDE.md")
            ;;
        plugins/*.so)
            plug_file="${rel#plugins/}"
            plug_name="${plug_file%.so}"
            if ! [[ "$plug_name" =~ ^[a-z0-9_]+$ ]] || [ -z "${ALLOWED_PLUGINS[$plug_name]+x}" ]; then
                echo "FAIL: unexpected plugin in release tarball: $entry" >&2
                exit 1
            fi
            so_count=$((so_count + 1))
            ;;
        *)
            echo "FAIL: unexpected or forbidden entry in release tarball: $entry" >&2
            exit 1
            ;;
    esac
done <<< "$tar_list"

if [ "$so_count" -ne "${#SELECTED_PLUGINS[@]}" ]; then
    echo "FAIL: expected ${#SELECTED_PLUGINS[@]} plugins for plugin-set='$PLUGIN_SET' in tarball, found $so_count" >&2
    exit 1
fi

for req_exec in beichenmc beichenmc-geyser xbeichen xbeichen_proxy xb_pregen; do
    if [ -z "${SEEN_FILES[$req_exec]+x}" ]; then
        echo "FAIL: required executable missing from tarball: $req_exec" >&2
        exit 1
    fi
    if [ -z "${EXEC_FILES[$req_exec]+x}" ]; then
        echo "FAIL: required file is not executable (0755) in tarball: $req_exec" >&2
        exit 1
    fi
done
for plugin in "${SELECTED_PLUGINS[@]}"; do
    rel="plugins/${plugin}.so"
    if [ -z "${SEEN_FILES[$rel]+x}" ] || [ -z "${EXEC_FILES[$rel]+x}" ]; then
        echo "FAIL: plugin missing or not executable (0755) in tarball: $rel" >&2
        exit 1
    fi
done
for req_doc in "${REQUIRED_ROOT_DOCS[@]}" "${REQUIRED_SUBDOCS[@]}"; do
    if [ -z "${SEEN_FILES[$req_doc]+x}" ]; then
        echo "FAIL: required document missing from tarball: $req_doc" >&2
        exit 1
    fi
done
echo "ok: tarball passed strict allowlist, mode, symlink, and EULA asset checks ($so_count plugins)"

# Run EULA / clean-room hygiene gate on repo.
echo "=== Running ./tools/check-eula.sh ==="
"$ROOT/tools/check-eula.sh"

# Write and verify SHA256SUMS inside the private staging directory before promoting.
(
    cd -- "$WORK_DIR"
    sha256sum -- "$TARBALL_NAME" > "$WORK_SUMS"
    sha256sum -c -- "$WORK_SUMS"
)

# Promote verified artifacts into OUT_DIR without destructively cleaning any other files.
if [ -L "$TARBALL" ] || [ -d "$TARBALL" ]; then
    echo "FAIL: refusing to overwrite symlink or directory at $TARBALL" >&2
    exit 1
fi
if [ -L "$SUMS_FILE" ] || [ -d "$SUMS_FILE" ]; then
    echo "FAIL: refusing to overwrite symlink or directory at $SUMS_FILE" >&2
    exit 1
fi
if [ "$KEEP_STAGING" -eq 1 ] && { [ -e "$FINAL_STAGING_DIR" ] || [ -L "$FINAL_STAGING_DIR" ]; }; then
    echo "FAIL: refusing to overwrite existing staging path $FINAL_STAGING_DIR" >&2
    exit 1
fi

mv -f -- "$WORK_TARBALL" "$TARBALL"
mv -f -- "$WORK_SUMS" "$SUMS_FILE"
if [ "$KEEP_STAGING" -eq 1 ]; then
    mv -- "$STAGING_DIR" "$FINAL_STAGING_DIR"
fi

(
    cd -- "$OUT_DIR"
    sha256sum -c -- "$(basename -- "$SUMS_FILE")"
)

echo "=== Release staged successfully ==="
ls -lh -- "$TARBALL" "$SUMS_FILE"
cat -- "$SUMS_FILE"
if [ "$KEEP_STAGING" -eq 1 ]; then
    echo "staging dir: $FINAL_STAGING_DIR"
fi
