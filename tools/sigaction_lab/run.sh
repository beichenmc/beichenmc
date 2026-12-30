#!/bin/sh
# SPDX-License-Identifier: MIT
# Bounded, clean-room POSIX C11 runner for tools/sigaction_lab.
set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)
DL_HOST_C="$REPO_ROOT/pkg/xb_plugins/dl_host.c"
CC_BIN="${CC:-cc}"
RUN_STRACE=0
FILTER_ARG=""
LIST_ONLY=0

usage() {
    cat <<'EOF'
Usage: tools/sigaction_lab/run.sh [--strace] [--filter <substring>] [--list] [--help]

Compiles pkg/xb_plugins/dl_host.c (unmodified) with a --wrap=sigaction
interposer and test plugin fixtures inside a temporary directory, executes
every test case in an isolated forked subprocess with hard timeouts, and
cleans up all build artifacts on exit.
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --strace)
            RUN_STRACE=1
            shift
            ;;
        --filter)
            if [ "$#" -lt 2 ]; then
                printf 'error: --filter requires an argument\n' >&2
                exit 2
            fi
            FILTER_ARG="$2"
            shift 2
            ;;
        --list)
            LIST_ONLY=1
            shift
            ;;
        --help|-h)
            usage
            exit 0
            ;;
        *)
            printf 'error: unknown argument: %s\n' "$1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ ! -f "$DL_HOST_C" ]; then
    printf 'error: missing %s\n' "$DL_HOST_C" >&2
    exit 1
fi

if ! command -v "$CC_BIN" >/dev/null 2>&1; then
    printf 'error: C compiler not found: %s\n' "$CC_BIN" >&2
    exit 1
fi

BUILD_DIR=$(mktemp -d "${TMPDIR:-/tmp}/sigaction_lab.XXXXXX")
cleanup() {
    rm -rf "$BUILD_DIR"
}
trap cleanup EXIT INT TERM HUP

CFLAGS="-std=c11 -Wall -Wextra -Werror -O2 -g -fno-omit-frame-pointer"

# shellcheck disable=SC2086
"$CC_BIN" $CFLAGS -fPIC -shared -I"$SCRIPT_DIR" \
    -o "$BUILD_DIR/liblab_plugin.so" \
    "$SCRIPT_DIR/plugin_fixture.c" \
    -lpthread

# shellcheck disable=SC2086
"$CC_BIN" $CFLAGS -fPIC -shared -I"$SCRIPT_DIR" \
    -o "$BUILD_DIR/liblab_plugin_probe.so" \
    "$SCRIPT_DIR/plugin_abi_probe_fixture.c"

# Keep strict -Werror on all lab sources; probe -Wno-clobbered for unmodified
# dl_host.c so GCC -O2 -Wextra cannot fail on sigsetjmp false positives while
# Clang (which rejects unknown warning options under -Werror) still builds.
DL_HOST_CFLAGS="$CFLAGS"
if "$CC_BIN" -Werror -Wno-clobbered -x c -c -o "$BUILD_DIR/probe_clobbered.o" - </dev/null >/dev/null 2>&1; then
    DL_HOST_CFLAGS="$CFLAGS -Wno-clobbered"
else
    DL_HOST_CFLAGS="-std=c11 -Wall -Wextra -O2 -g -fno-omit-frame-pointer"
fi
rm -f "$BUILD_DIR/probe_clobbered.o"

# shellcheck disable=SC2086
"$CC_BIN" $DL_HOST_CFLAGS -c \
    -o "$BUILD_DIR/dl_host.o" \
    "$DL_HOST_C"

# shellcheck disable=SC2086
"$CC_BIN" $CFLAGS -I"$SCRIPT_DIR" -c \
    -o "$BUILD_DIR/sigaction_wrap.o" \
    "$SCRIPT_DIR/sigaction_wrap.c"

# shellcheck disable=SC2086
"$CC_BIN" $CFLAGS -I"$SCRIPT_DIR" -c \
    -o "$BUILD_DIR/harness_main.o" \
    "$SCRIPT_DIR/harness_main.c"

# shellcheck disable=SC2086
"$CC_BIN" $CFLAGS \
    -o "$BUILD_DIR/sigaction_harness" \
    "$BUILD_DIR/harness_main.o" \
    "$BUILD_DIR/sigaction_wrap.o" \
    "$BUILD_DIR/dl_host.o" \
    -Wl,--wrap=sigaction -ldl -lpthread

run_cmd() {
    if command -v timeout >/dev/null 2>&1; then
        timeout 120 "$@"
    else
        "$@"
    fi
}

if [ "$LIST_ONLY" -eq 1 ]; then
    run_cmd "$BUILD_DIR/sigaction_harness" \
        --plugin "$BUILD_DIR/liblab_plugin.so" \
        --probe-plugin "$BUILD_DIR/liblab_plugin_probe.so" \
        --list
    exit 0
fi

if [ -n "$FILTER_ARG" ]; then
    run_cmd "$BUILD_DIR/sigaction_harness" \
        --plugin "$BUILD_DIR/liblab_plugin.so" \
        --probe-plugin "$BUILD_DIR/liblab_plugin_probe.so" \
        --filter "$FILTER_ARG"
else
    run_cmd "$BUILD_DIR/sigaction_harness" \
        --plugin "$BUILD_DIR/liblab_plugin.so" \
        --probe-plugin "$BUILD_DIR/liblab_plugin_probe.so"
fi

if [ "$RUN_STRACE" -eq 1 ]; then
    if ! command -v strace >/dev/null 2>&1; then
        printf 'error: strace requested but not installed\n' >&2
        exit 1
    fi
    STRACE_FILTER="${FILTER_ARG:-churn_sa_siginfo_200}"
    STRACE_LOG="$BUILD_DIR/strace_rt_sigaction.log"
    printf '[STRACE] Tracing rt_sigaction for filter=%s\n' "$STRACE_FILTER"
    run_cmd strace -f -e trace=rt_sigaction -o "$STRACE_LOG" \
        "$BUILD_DIR/sigaction_harness" \
        --plugin "$BUILD_DIR/liblab_plugin.so" \
        --probe-plugin "$BUILD_DIR/liblab_plugin_probe.so" \
        --filter "$STRACE_FILTER"
    TOTAL_RT=$(grep -c 'rt_sigaction(' "$STRACE_LOG" || true)
    printf '[STRACE] total rt_sigaction lines=%s\n' "$TOTAL_RT"
    for SIG_NAME in SIGSEGV SIGBUS SIGFPE SIGILL SIGTRAP; do
        SIG_CNT=$(grep -c "rt_sigaction(${SIG_NAME}," "$STRACE_LOG" || true)
        printf '[STRACE]   %s=%s\n' "$SIG_NAME" "$SIG_CNT"
    done
    printf '[STRACE] sample (first 12 lines):\n'
    sed -n '1,12p' "$STRACE_LOG"
else
    printf '[INFO] Independent kernel verification: tools/sigaction_lab/run.sh --strace --filter churn_sa_siginfo_200\n'
fi
