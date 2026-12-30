#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Canonical Linux release candidate portability verifier for BeichenMC.
#
# Delegates to tools/portable_lab/portable_lab.py verify so all three executables
# (xbeichen, xbeichen_proxy, xb_pregen) run strict ELF checks + unmodified
# blood-dev release-check, plugins/*.so are inspected separately as ELF DSOs
# (never passed to blood-dev and never executed standalone) plus plugin_guard.sh,
# and Geyser policy checks remain enforced.
#
# Profiles:
#   shared-openssl3 (default) : real Linux shipping profile (exact libssl.so.3 +
#                               libcrypto.so.3 ONLY on xbeichen/xbeichen_proxy,
#                               strict raw-byte proof required for xbeichen_proxy
#                               Mojang /users/profiles/minecraft false positive)
#   strict                    : non-shipping standalone portability profile (raw
#                               blood-dev rc=0 and zero dynamic OpenSSL 3)
#   both                      : evaluate both profiles
#
# Exit codes:
#   0  = requested profile passed
#   1  = verification failure or missing required tool (incl. blood-dev)
#   2  = invalid CLI usage
#   10 = strict/both only: shared-openssl3 passed, standalone strict is HOLD
set -euo pipefail

if [ "${BASH_VERSINFO[0]:-0}" -lt 4 ]; then
    echo "FAIL: Bash 4+ is required" >&2
    exit 1
fi

SCRIPT_DIR="$(cd -- "$(dirname -- "$0")" && pwd)"
ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd)"
LAB_PY="$ROOT/tools/portable_lab/portable_lab.py"

usage() {
    cat <<'USAGE'
usage: release_check_candidate.sh [OPTIONS] EXTRACTED_BUNDLE REPORT_DIR

Options:
  --target TARGET          linux-arm64 or linux-x86_64-baseline (default: inferred from bundle name)
  --profile PROFILE        shared-openssl3 (default), strict, or both
  --max-glibc X.Y          Maximum allowed GLIBC symbol version (default: ${MAX_GLIBC:-2.38})
  --aarch64-sysroot DIR    Sysroot passed to blood-dev on linux-arm64 (default: /; invalid on x86_64)
  --plugin-set SET         auto (default), full (27), or priority (14)
  --blood-dev PATH         blood-dev executable name or path (default: blood-dev)
  --openssl-prefix DIR     Optional explicit real OpenSSL 3 prefix (never copied or faked)
  -h, --help               Show this help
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

TARGET=""
PROFILE="shared-openssl3"
MAX_GLIBC_VAL="${MAX_GLIBC:-2.38}"
AARCH64_SYSROOT=""
HAS_AARCH64_SYSROOT=0
PLUGIN_SET="auto"
BLOOD_DEV="blood-dev"
OPENSSL_PREFIX=""
POSITIONAL=()

while [ "$#" -gt 0 ]; do
    case "$1" in
        --target) require_value "$1" "$#" "${2:-}"; TARGET="$2"; shift 2 ;;
        --profile) require_value "$1" "$#" "${2:-}"; PROFILE="$2"; shift 2 ;;
        --max-glibc) require_value "$1" "$#" "${2:-}"; MAX_GLIBC_VAL="$2"; shift 2 ;;
        --aarch64-sysroot) require_value "$1" "$#" "${2:-}"; AARCH64_SYSROOT="$2"; HAS_AARCH64_SYSROOT=1; shift 2 ;;
        --plugin-set) require_value "$1" "$#" "${2:-}"; PLUGIN_SET="$2"; shift 2 ;;
        --blood-dev) require_value "$1" "$#" "${2:-}"; BLOOD_DEV="$2"; shift 2 ;;
        --openssl-prefix) require_value "$1" "$#" "${2:-}"; OPENSSL_PREFIX="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        --) shift; POSITIONAL+=("$@"); break ;;
        -*) die_usage "unknown option: $1" ;;
        *) POSITIONAL+=("$1"); shift ;;
    esac
done

if [ "${#POSITIONAL[@]}" -ne 2 ]; then
    usage >&2
    exit 2
fi

bundle="${POSITIONAL[0]}"
reports="${POSITIONAL[1]}"
[ -n "$bundle" ] && [ -n "$reports" ] || die_usage "EXTRACTED_BUNDLE and REPORT_DIR must be non-empty"

case "$PROFILE" in
    shared-openssl3|strict|both) ;;
    *) die_usage "invalid --profile '$PROFILE' (expected shared-openssl3, strict, or both)" ;;
esac

case "$PLUGIN_SET" in
    auto|full|priority) ;;
    *) die_usage "invalid --plugin-set '$PLUGIN_SET' (expected auto, full, or priority)" ;;
esac

bundle_base="$(basename -- "$bundle")"
if [ -z "$TARGET" ]; then
    case "$bundle_base" in
        *-linux-x86_64) ARCH="linux-x86_64" ;;
        *-linux-arm64|*-linux-aarch64) ARCH="linux-arm64" ;;
        *) die_usage "Unknown Linux bundle: $bundle (pass --target linux-arm64|linux-x86_64-baseline)" ;;
    esac
else
    case "$TARGET" in
        linux-x86_64-baseline|linux-x86_64|linux-amd64) ARCH="linux-x86_64" ;;
        linux-arm64|linux-aarch64) ARCH="linux-arm64" ;;
        *) die_usage "invalid --target '$TARGET' (expected linux-arm64 or linux-x86_64-baseline)" ;;
    esac
fi

if [ "$ARCH" = "linux-x86_64" ] && [ "$HAS_AARCH64_SYSROOT" -eq 1 ]; then
    die_usage "--aarch64-sysroot is only valid for linux-arm64"
fi
if [ "$ARCH" = "linux-arm64" ] && [ "$HAS_AARCH64_SYSROOT" -eq 0 ]; then
    AARCH64_SYSROOT="/"
fi

mkdir -p -- "$reports"

CMD=(
    python3 "$LAB_PY" verify
    --bundle "$bundle"
    --report-dir "$reports"
    --repo-root "$ROOT"
    --arch "$ARCH"
    --plugin-set "$PLUGIN_SET"
    --max-glibc "$MAX_GLIBC_VAL"
    --profile "$PROFILE"
    --blood-dev "$BLOOD_DEV"
)
if [ "$ARCH" = "linux-arm64" ]; then
    CMD+=(--aarch64-sysroot "$AARCH64_SYSROOT")
fi
if [ -n "$OPENSSL_PREFIX" ]; then
    CMD+=(--openssl-prefix "$OPENSSL_PREFIX")
fi

rc=0
"${CMD[@]}" || rc=$?

# Preserve plain top-level $REPORT_DIR/<app>.log copies for backward compatibility.
for app in xbeichen xbeichen_proxy xb_pregen; do
    if [ -f "$reports/blood-dev/$app.log" ] && [ ! -L "$reports/blood-dev/$app.log" ]; then
        cp -f -- "$reports/blood-dev/$app.log" "$reports/$app.log"
    fi
done

exit "$rc"
