#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# PM-runnable prototype runner for BeichenMC's strict portable Linux lab.
#
# Reuses tools/stage_release.sh, real OpenSSL 3, unmodified blood-dev
# release-check, tools/plugin_guard.sh, tools/test_release_archive.py,
# tools/test_geyser_addon.py, tools/check-eula.sh, and tools/check-arch.sh.
#
# Zero fake libraries, zero copied dependencies, zero suppressed errors.
# Exit codes:
#   0  = requested profile(s) passed natively with zero strict blockers
#   1  = verification failure or missing prerequisite/tool
#   2  = invalid CLI usage
#   10 = shared-openssl3 passed, strict profile is HOLD (real blockers reported)
set -euo pipefail

if [ "${BASH_VERSINFO[0]:-0}" -lt 4 ]; then
    echo "FAIL: Bash 4+ is required" >&2
    exit 1
fi

CALLER_PWD="$(pwd)"
SCRIPT_DIR="$(cd -- "$(dirname -- "$0")" && pwd)"
ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd)"
LAB_PY="$SCRIPT_DIR/portable_lab.py"

MODE=""
VERSION=""
OUT_DIR=""
ARCH=""
PLUGIN_SET=""
PROFILE="both"
MAX_GLIBC="2.38"
BIN_DIR=""
BUNDLE_DIR=""
ARCHIVE=""
SUMS_FILE=""
OPENSSL_PREFIX=""
BLOOD_DEV="blood-dev"
CHECK_PLUGINS_BLOOD_DEV=0

usage() {
    cat <<'USAGE'
usage: tools/portable_lab/run_portable_lab.sh --mode build|stage|check --out DIR [options]
  --mode build              Probe OpenSSL 3 dev+runtime, build/stage generic bundle via stage_release.sh, verify
  --mode stage              Probe OpenSSL 3 runtime, stage prebuilt --bin-dir via stage_release.sh, verify
  --mode check              Verify an existing extracted --bundle DIR or --archive TAR.GZ
  --out DIR                 Output directory for staged bundle (build/stage) and reports (required)
  --version VER             Release version label (required for build/stage)
  --arch ARCH               linux-x86_64 or linux-arm64 (default: host arch)
  --plugin-set SET          full (27), priority (14), or auto (check mode only; default: full/auto)
  --profile PROFILE         shared-openssl3, strict, or both (default: both)
  --max-glibc X.Y           Maximum allowed GLIBC symbol version (default: 2.38)
  --bin-dir DIR             Prebuilt binary directory (required for --mode stage)
  --bundle DIR              Extracted beichenmc-<ver>-linux-<arch> directory (for --mode check)
  --archive PATH            Release .tar.gz archive (for --mode check; verified via test_release_archive.py)
  --sums PATH               Optional SHA256SUMS path paired with --archive
  --openssl-prefix DIR      Optional explicit real OpenSSL 3 prefix (never copied or faked)
  --blood-dev PATH          blood-dev CLI executable name or path (default: blood-dev)
  --check-plugins-with-blood-dev
                            Also pass staged plugins/*.so to blood-dev release-check --strict
  -h, --help                Show this help

Environment (build mode):
  BLOOD_CPU must be unset or "generic" (alpha.6 generic baseline enforced).
  BLOOD_OBJ_CACHE is forced to 0 so non-generic cached objects cannot leak in.
USAGE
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

resolve_caller_path() {
    case "$1" in
        /*) printf '%s\n' "$1" ;;
        *) printf '%s/%s\n' "$CALLER_PWD" "$1" ;;
    esac
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --mode) require_value "$1" "$#" "${2:-}"; MODE="$2"; shift 2 ;;
        --out) require_value "$1" "$#" "${2:-}"; OUT_DIR="$2"; shift 2 ;;
        --version) require_value "$1" "$#" "${2:-}"; VERSION="$2"; shift 2 ;;
        --arch) require_value "$1" "$#" "${2:-}"; ARCH="$2"; shift 2 ;;
        --plugin-set) require_value "$1" "$#" "${2:-}"; PLUGIN_SET="$2"; shift 2 ;;
        --profile) require_value "$1" "$#" "${2:-}"; PROFILE="$2"; shift 2 ;;
        --max-glibc) require_value "$1" "$#" "${2:-}"; MAX_GLIBC="$2"; shift 2 ;;
        --bin-dir) require_value "$1" "$#" "${2:-}"; BIN_DIR="$2"; shift 2 ;;
        --bundle) require_value "$1" "$#" "${2:-}"; BUNDLE_DIR="$2"; shift 2 ;;
        --archive) require_value "$1" "$#" "${2:-}"; ARCHIVE="$2"; shift 2 ;;
        --sums) require_value "$1" "$#" "${2:-}"; SUMS_FILE="$2"; shift 2 ;;
        --openssl-prefix) require_value "$1" "$#" "${2:-}"; OPENSSL_PREFIX="$2"; shift 2 ;;
        --blood-dev) require_value "$1" "$#" "${2:-}"; BLOOD_DEV="$2"; shift 2 ;;
        --check-plugins-with-blood-dev) CHECK_PLUGINS_BLOOD_DEV=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) die_usage "unknown option: $1" ;;
    esac
done

case "$MODE" in
    build|stage|check) ;;
    *) die_usage "--mode must be one of: build, stage, check" ;;
esac
[ -n "$OUT_DIR" ] || die_usage "--out DIR is required"
case "$PROFILE" in
    shared-openssl3|strict|both) ;;
    *) die_usage "--profile must be shared-openssl3, strict, or both" ;;
esac

if [ -z "$ARCH" ]; then
    case "$(uname -m)" in
        x86_64|amd64) ARCH="linux-x86_64" ;;
        aarch64|arm64) ARCH="linux-arm64" ;;
        *) echo "FAIL: unsupported host uname -m: $(uname -m)" >&2; exit 1 ;;
    esac
else
    case "$ARCH" in
        linux-x86_64|linux-amd64) ARCH="linux-x86_64" ;;
        linux-arm64|linux-aarch64) ARCH="linux-arm64" ;;
        *) die_usage "unsupported --arch '$ARCH' (expected linux-x86_64 or linux-arm64)" ;;
    esac
fi

if [ -z "$PLUGIN_SET" ]; then
    if [ "$MODE" = "check" ]; then
        PLUGIN_SET="auto"
    else
        PLUGIN_SET="full"
    fi
fi
case "$PLUGIN_SET" in
    full|priority|auto) ;;
    *) die_usage "invalid --plugin-set '$PLUGIN_SET'" ;;
esac
if [ "$MODE" != "check" ] && [ "$PLUGIN_SET" = "auto" ]; then
    die_usage "--plugin-set auto is valid only with --mode check"
fi

if [ "$MODE" = "build" ] || [ "$MODE" = "stage" ]; then
    [ -n "$VERSION" ] || die_usage "--version VER is required for --mode $MODE"
    [ -z "$BUNDLE_DIR" ] && [ -z "$ARCHIVE" ] || die_usage "--bundle/--archive are only valid with --mode check"
fi
if [ "$MODE" = "stage" ] && [ -z "$BIN_DIR" ]; then
    die_usage "--bin-dir DIR is required for --mode stage"
fi
if [ "$MODE" = "build" ] && [ -n "$BIN_DIR" ]; then
    die_usage "--bin-dir is only valid with --mode stage"
fi
if [ "$MODE" = "check" ]; then
    if [ -n "$BUNDLE_DIR" ] && [ -n "$ARCHIVE" ]; then
        die_usage "pass only one of --bundle or --archive"
    fi
    if [ -z "$BUNDLE_DIR" ] && [ -z "$ARCHIVE" ]; then
        die_usage "--mode check requires --bundle DIR or --archive PATH"
    fi
    if [ -n "$SUMS_FILE" ] && [ -z "$ARCHIVE" ]; then
        die_usage "--sums is only valid with --archive"
    fi
fi

# Resolve caller-relative paths before changing directory.
OUT_DIR="$(resolve_caller_path "$OUT_DIR")"
[ -n "$BIN_DIR" ] && BIN_DIR="$(resolve_caller_path "$BIN_DIR")"
[ -n "$BUNDLE_DIR" ] && BUNDLE_DIR="$(resolve_caller_path "$BUNDLE_DIR")"
[ -n "$ARCHIVE" ] && ARCHIVE="$(resolve_caller_path "$ARCHIVE")"
[ -n "$SUMS_FILE" ] && SUMS_FILE="$(resolve_caller_path "$SUMS_FILE")"
[ -n "$OPENSSL_PREFIX" ] && OPENSSL_PREFIX="$(resolve_caller_path "$OPENSSL_PREFIX")"

if [ "$OUT_DIR" = "/" ]; then
    echo "FAIL: refusing to use / as --out directory" >&2
    exit 1
fi
mkdir -p -- "$OUT_DIR"
OUT_DIR="$(cd -- "$OUT_DIR" && pwd)"
REPORT_DIR="$OUT_DIR/reports"
mkdir -p -- "$REPORT_DIR"

TMP_EXTRACT=""
cleanup() {
    local rc=$?
    if [ -n "$TMP_EXTRACT" ] && [ "$TMP_EXTRACT" != "/" ] && [ ! -L "$TMP_EXTRACT" ] && [ -d "$TMP_EXTRACT" ]; then
        rm -rf -- "$TMP_EXTRACT"
    fi
    return "$rc"
}
trap cleanup EXIT

cd -- "$ROOT"

# Refuse non-generic BLOOD_CPU in build mode; disable object cache reuse across ISAs.
if [ "$MODE" = "build" ]; then
    if [ -n "${BLOOD_CPU:-}" ] && [ "$BLOOD_CPU" != "generic" ]; then
        echo "FAIL: BLOOD_CPU='$BLOOD_CPU' rejected; portable lab enforces BLOOD_CPU=generic" >&2
        exit 1
    fi
    export BLOOD_CPU="generic"
    export BLOOD_OBJ_CACHE="0"
fi

# 1. Probe real OpenSSL 3 (never fake, never copy).
PROBE_ARGS=(probe-openssl --arch "$ARCH" --json-out "$REPORT_DIR/openssl3-probe.json")
if [ "$MODE" = "build" ]; then
    PROBE_ARGS+=(--require-dev)
fi
if [ -n "$OPENSSL_PREFIX" ]; then
    PROBE_ARGS+=(--openssl-prefix "$OPENSSL_PREFIX")
fi
echo "=== [1/4] Probing real OpenSSL 3 ==="
python3 "$LAB_PY" "${PROBE_ARGS[@]}"

# If caller supplied an explicit real OpenSSL 3 prefix for building, wire headers/libs
# without adding RPATH or LD_LIBRARY_PATH (keeps binaries portable).
if [ "$MODE" = "build" ] && [ -n "$OPENSSL_PREFIX" ]; then
    eval "$(python3 - "$REPORT_DIR/openssl3-probe.json" <<'PY'
import json, shlex, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
inc = data.get("include_dir")
lib_dirs = data.get("lib_dirs") or []
pc_dir = data.get("pkg_config_dir")
if inc:
    print(f"export CPATH={shlex.quote(inc)}\"${{CPATH:+:$CPATH}}\"")
if lib_dirs:
    print(f"export LIBRARY_PATH={shlex.quote(':'.join(lib_dirs))}\"${{LIBRARY_PATH:+:$LIBRARY_PATH}}\"")
if pc_dir:
    print(f"export PKG_CONFIG_PATH={shlex.quote(pc_dir)}\"${{PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}}\"")
PY
)"
fi

# 2. Run repo hygiene/policy gates and safely verify archive before extraction.
echo "=== [2/4] Running repo hygiene/policy gates ==="
bash "$ROOT/tools/check-eula.sh"
bash "$ROOT/tools/check-arch.sh" --skip-lint

STAGE_OUT="$OUT_DIR/stage"
if [ "$MODE" = "build" ] || [ "$MODE" = "stage" ]; then
    echo "=== [3/4] Staging bundle via tools/stage_release.sh (BLOOD_CPU=${BLOOD_CPU:-generic}, plugin-set=$PLUGIN_SET) ==="
    STAGE_CMD=(
        bash "$ROOT/tools/stage_release.sh"
        --version "$VERSION"
        --arch "$ARCH"
        --plugin-set "$PLUGIN_SET"
        --out "$STAGE_OUT"
        --keep-staging
    )
    if [ "$MODE" = "stage" ]; then
        STAGE_CMD+=(--skip-build --bin-dir "$BIN_DIR")
    fi
    "${STAGE_CMD[@]}"
    BUNDLE_NAME="beichenmc-${VERSION}-${ARCH}"
    BUNDLE_DIR="$STAGE_OUT/$BUNDLE_NAME"
    ARCHIVE="$STAGE_OUT/${BUNDLE_NAME}.tar.gz"
    SUMS_FILE="$STAGE_OUT/SHA256SUMS"
    python3 "$ROOT/tools/test_release_archive.py" \
        --archive "$ARCHIVE" \
        --sums "$SUMS_FILE" \
        --plugin-set "$PLUGIN_SET"
else
    echo "=== [3/4] Preparing check target ==="
    if [ -n "$ARCHIVE" ]; then
        case "$ARCHIVE" in
            *.tar.gz) ;;
            *) echo "FAIL: --archive must end with .tar.gz: $ARCHIVE" >&2; exit 1 ;;
        esac
        [ -f "$ARCHIVE" ] && [ ! -L "$ARCHIVE" ] || { echo "FAIL: invalid --archive: $ARCHIVE" >&2; exit 1; }
        VERIFY_ARCH_ARGS=("$ROOT/tools/test_release_archive.py" --archive "$ARCHIVE")
        if [ -n "$SUMS_FILE" ]; then
            VERIFY_ARCH_ARGS+=(--sums "$SUMS_FILE")
        fi
        if [ "$PLUGIN_SET" != "auto" ]; then
            VERIFY_ARCH_ARGS+=(--plugin-set "$PLUGIN_SET")
        else
            so_cnt="$(tar -tzf "$ARCHIVE" | awk '/\/plugins\/[^\/]+\.so$/ { c++ } END { print c + 0 }')"
            if [ "$so_cnt" -eq 27 ]; then
                VERIFY_ARCH_ARGS+=(--plugin-set full)
            elif [ "$so_cnt" -eq 14 ]; then
                VERIFY_ARCH_ARGS+=(--plugin-set priority)
            else
                echo "FAIL: unexpected plugin count in archive: $so_cnt (expected 27 or 14)" >&2
                exit 1
            fi
        fi
        python3 "${VERIFY_ARCH_ARGS[@]}"
        TMP_EXTRACT="$(mktemp -d "$OUT_DIR/.extract.XXXXXX")"
        tar -xzf "$ARCHIVE" -C "$TMP_EXTRACT"
        base_name="$(basename -- "$ARCHIVE")"
        BUNDLE_NAME="${base_name%.tar.gz}"
        BUNDLE_DIR="$TMP_EXTRACT/$BUNDLE_NAME"
    fi
    [ -d "$BUNDLE_DIR" ] && [ ! -L "$BUNDLE_DIR" ] || { echo "FAIL: invalid bundle directory: $BUNDLE_DIR" >&2; exit 1; }
fi

# 4. Run portable_lab.py verify (preserves exact exit code: 0, 1, 2, or 10).
echo "=== [4/4] Verifying strict portable Linux profiles ==="
VERIFY_ARGS=(
    verify
    --bundle "$BUNDLE_DIR"
    --report-dir "$REPORT_DIR"
    --repo-root "$ROOT"
    --arch "$ARCH"
    --plugin-set "$PLUGIN_SET"
    --max-glibc "$MAX_GLIBC"
    --profile "$PROFILE"
    --blood-dev "$BLOOD_DEV"
)
if [ -n "$OPENSSL_PREFIX" ]; then
    VERIFY_ARGS+=(--openssl-prefix "$OPENSSL_PREFIX")
fi
if [ "$CHECK_PLUGINS_BLOOD_DEV" -eq 1 ]; then
    VERIFY_ARGS+=(--check-plugins-with-blood-dev)
fi

rc=0
python3 "$LAB_PY" "${VERIFY_ARGS[@]}" || rc=$?
echo "=== portable_lab finished with exit code $rc (reports: $REPORT_DIR) ==="
exit "$rc"
