#!/usr/bin/env bash
# Reproducible 2-stage Blood 0.0.28 PGO + LTO build pipeline for XBeichen.
#
# Steps (server mode, default `xbeichen.main`):
#   1. Build an instrumented release binary with `--pgo generate=$PROF_DIR`.
#   2. Run representative training workloads (boot, idle20, stream20, mobs500)
#      via tools/perf_v2_bench.py (with `--vanilla-preset` full Vanilla 26.4.1 by default)
#      with LLVM_PROFILE_FILE writing unique .profraw files on clean RCON `stop`.
#   3. Merge .profraw files via llvm-profdata matching the Clang major version.
#   4. Rebuild the final binary with `--pgo use=$MERGED_PROFDATA`.
#   5. Optionally run a side-by-side comparison via `--bench [--baseline-bin PATH]`.
#
# Steps (pregen mode, `--pregen` or `--entry xb_pregen.main`):
#   1. Build instrumented `xb_pregen` without `--export-rt`.
#   2. Run representative Vanilla 26.4.1 pregen workloads (4t radius 96, 1t radius 64).
#   3. Merge .profraw files via llvm-profdata.
#   4. Rebuild final PGO+LTO `xb_pregen` without `--export-rt`.
#
# Note on Blood 0.0.28 `--export-rt`:
#   `blood build --help` documents `--export-rt` as building a host executable
#   that exports the runtime for loading `--emit dylib` images built by the same
#   Blood version (it cannot combine with `--emit`). We pass `--export-rt` by
#   default for `xbeichen.main`; pregen mode always omits it, and `--no-export-rt`
#   omits it explicitly.
set -euo pipefail
export BLOOD_JOBS="${BLOOD_JOBS:-4}"
export BLOOD_CACHE_MAX_GB="${BLOOD_CACHE_MAX_GB:-40}"

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

ENTRY="xbeichen.main"
ENTRY_SET=0
OUT_BIN="/tmp/xb_pgo_build/xbeichen_pgo"
OUT_BIN_SET=0
WORK_DIR="/tmp/xb_pgo_work"
PROFDATA_OUT=""
DB_DIR=""
VANILLA_DATA="$REPO_ROOT/vanilla-data"
THREADS=4
OPT="3"
LTO="full"
SEED=424242
VD=6
PORT_BASE=31600
STREAM_PLAYERS=20
STREAM_BORDERS=6
MOBS_DURATION=5.0
IDLE_DURATION=5.0
LLVM_PROFDATA=""
EXPORT_RT=1
VANILLA_PRESET=1
PREGEN=0
SKIP_TRAIN=0
KEEP_WORK=0
DRY_RUN=0
RUN_BENCH=0
BASELINE_BIN=""
BENCH_SUITE="all"
BENCH_JSON=""

usage() {
    cat <<'USAGE'
Usage: tools/pgo_build.sh [OPTIONS]

Options:
  --entry ENTRY          Build entry point (default: xbeichen.main; xb_pregen.main with --pregen)
  --pregen               Build PGO+LTO xb_pregen (omits --export-rt, runs 4t+1t Vanilla training)
  --out PATH             Output PGO binary path (default: /tmp/xb_pgo_build/{xbeichen,xb_pregen}_pgo)
  --work-dir DIR         Scratch dir for instrumented binary & .profraw (default: /tmp/xb_pgo_work)
  --profdata-out PATH    Override merged.profdata path (default: <work-dir>/merged.profdata)
  --db DIR               Explicit BLOOD_DB directory to export for all blood invocations
  --vanilla-data DIR     Path to extracted vanilla-data (default: <repo>/vanilla-data)
  --threads N            Server worker threads for training/bench (default: 4)
  --opt LEVEL            Blood optimization level: 0|1|2|3|s|z (default: 3)
  --lto MODE             Blood LTO mode: off|thin|full (default: full)
  --seed N               World seed for server training/bench (default: 424242)
  --vd N                 View distance for server training/bench (default: 6)
  --port-base N          Base TCP port for server training/bench (default: 31600)
  --stream-players N     Player count for stream20/idle20 training (default: 20)
  --stream-borders N     Border count for stream20 training (default: 6)
  --idle-duration SEC    Duration for idle20 training (default: 5.0)
  --mobs-duration SEC    Duration for mobs500 training (default: 5.0)
  --vanilla-preset       Use full-Vanilla benchmark preset for perf_v2_bench.py (default: on)
  --no-vanilla-preset    Disable --vanilla-preset for perf_v2_bench.py
  --llvm-profdata PATH   Explicit llvm-profdata executable
  --no-export-rt         Omit --export-rt (disables Tier-B dylib hot-plugin runtime export)
  --skip-train           Skip Stage 1 + training + merge; reuse existing merged.profdata
  --keep-work            Keep instrumented binary, raw .profraw dir, and pregen scratch worlds
  --dry-run              Print commands without executing builds or benchmarks
  --bench                Run perf_v2_bench.py after Stage 2 (xbeichen.main only)
  --baseline-bin PATH    Compare PGO binary against this baseline binary when --bench is set
  --bench-suite SUITE    Suite for --bench: boot|idle20|stream20|mobs500|all (default: all)
  --bench-json PATH      Optional JSON output path for --bench
  -h, --help             Show this help message
USAGE
}

while [ $# -gt 0 ]; do
    case "$1" in
        --entry) ENTRY="$2"; ENTRY_SET=1; shift 2 ;;
        --pregen) PREGEN=1; shift ;;
        --out) OUT_BIN="$2"; OUT_BIN_SET=1; shift 2 ;;
        --work-dir) WORK_DIR="$2"; shift 2 ;;
        --profdata-out) PROFDATA_OUT="$2"; shift 2 ;;
        --db) DB_DIR="$2"; shift 2 ;;
        --vanilla-data) VANILLA_DATA="$2"; shift 2 ;;
        --threads) THREADS="$2"; shift 2 ;;
        --opt) OPT="$2"; shift 2 ;;
        --lto) LTO="$2"; shift 2 ;;
        --seed) SEED="$2"; shift 2 ;;
        --vd) VD="$2"; shift 2 ;;
        --port-base) PORT_BASE="$2"; shift 2 ;;
        --stream-players) STREAM_PLAYERS="$2"; shift 2 ;;
        --stream-borders) STREAM_BORDERS="$2"; shift 2 ;;
        --idle-duration) IDLE_DURATION="$2"; shift 2 ;;
        --mobs-duration) MOBS_DURATION="$2"; shift 2 ;;
        --vanilla-preset) VANILLA_PRESET=1; shift ;;
        --no-vanilla-preset) VANILLA_PRESET=0; shift ;;
        --llvm-profdata) LLVM_PROFDATA="$2"; shift 2 ;;
        --no-export-rt) EXPORT_RT=0; shift ;;
        --skip-train) SKIP_TRAIN=1; shift ;;
        --keep-work) KEEP_WORK=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        --bench) RUN_BENCH=1; shift ;;
        --baseline-bin) BASELINE_BIN="$2"; shift 2 ;;
        --bench-suite) BENCH_SUITE="$2"; shift 2 ;;
        --bench-json) BENCH_JSON="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *)
            echo "error: unknown flag '$1'" >&2
            usage >&2
            exit 2
            ;;
    esac
done

case "$OPT" in
    0|1|2|3|s|z) ;;
    *) echo "error: invalid --opt '$OPT' (expected 0|1|2|3|s|z)" >&2; exit 2 ;;
esac
case "$LTO" in
    off|thin|full) ;;
    *) echo "error: invalid --lto '$LTO' (expected off|thin|full)" >&2; exit 2 ;;
esac
case "$BENCH_SUITE" in
    boot|idle20|stream20|mobs500|all) ;;
    *) echo "error: invalid --bench-suite '$BENCH_SUITE'" >&2; exit 2 ;;
esac

if [ "$ENTRY" = "xb_pregen.main" ] || [ "$ENTRY" = "apps/xb_pregen/main.blood" ]; then
    PREGEN=1
fi
if [ "$PREGEN" -eq 1 ]; then
    if [ "$ENTRY_SET" -eq 0 ]; then
        ENTRY="xb_pregen.main"
    fi
    if [ "$OUT_BIN_SET" -eq 0 ]; then
        OUT_BIN="/tmp/xb_pgo_build/xb_pregen_pgo"
    fi
    EXPORT_RT=0
fi

if [ -n "$DB_DIR" ]; then
    export BLOOD_DB="$DB_DIR"
fi

find_llvm_profdata() {
    if [ -n "$LLVM_PROFDATA" ]; then
        if command -v "$LLVM_PROFDATA" >/dev/null 2>&1; then
            command -v "$LLVM_PROFDATA"
            return 0
        elif [ -x "$LLVM_PROFDATA" ]; then
            echo "$LLVM_PROFDATA"
            return 0
        fi
        echo "error: requested --llvm-profdata not found: $LLVM_PROFDATA" >&2
        return 1
    fi

    local candidates=()
    local cc="${BLOOD_CC:-clang}"
    local major=""
    if command -v "$cc" >/dev/null 2>&1; then
        major="$("$cc" --version 2>/dev/null | sed -nE 's/.*version ([0-9]+)\..*/\1/p' | head -n 1 || true)"
        if [ -n "$major" ]; then
            candidates+=("llvm-profdata-$major")
        fi
    fi
    candidates+=("llvm-profdata-19" "llvm-profdata" "llvm-profdata-20" "llvm-profdata-21" "llvm-profdata-18")

    local c
    for c in "${candidates[@]}"; do
        if command -v "$c" >/dev/null 2>&1; then
            command -v "$c"
            return 0
        fi
    done
    echo "error: could not locate llvm-profdata (tried: ${candidates[*]})" >&2
    return 1
}

PROFDATA_BIN="$(find_llvm_profdata)"
PROF_DIR="$WORK_DIR/profraw"
if [ "$PREGEN" -eq 1 ]; then
    INST_BIN="$WORK_DIR/xb_pregen_pgo_inst"
else
    INST_BIN="$WORK_DIR/xbeichen_pgo_inst"
fi
MERGED_PROFDATA="${PROFDATA_OUT:-$WORK_DIR/merged.profdata}"
WRAPPER="$PROF_DIR/run_inst.sh"
PREGEN_TRAIN_4T="$WORK_DIR/pregen_train"
PREGEN_TRAIN_1T="$WORK_DIR/pregen_train_1t"

EXTRA_BUILD_FLAGS=()
if [ "$EXPORT_RT" -eq 1 ]; then
    EXTRA_BUILD_FLAGS+=("--export-rt")
fi

BENCH_PROFILE_ARGS=()
if [ "$VANILLA_PRESET" -eq 1 ]; then
    BENCH_PROFILE_ARGS+=("--vanilla-preset")
fi

run_cmd() {
    printf '[pgo]'
    local arg
    for arg in "$@"; do
        printf ' %q' "$arg"
    done
    printf '\n'
    if [ "$DRY_RUN" -eq 0 ]; then
        "$@"
    fi
}

cleanup() {
    if [ "$DRY_RUN" -eq 0 ] && [ "$KEEP_WORK" -eq 0 ] && [ "$SKIP_TRAIN" -eq 0 ]; then
        rm -f "$INST_BIN"
        rm -rf "$PROF_DIR" "$PREGEN_TRAIN_4T" "$PREGEN_TRAIN_1T"
    fi
}
trap cleanup EXIT

echo "[pgo] repo=$REPO_ROOT"
echo "[pgo] blood_db=${BLOOD_DB:-<default>}"
echo "[pgo] entry=$ENTRY pregen=$PREGEN opt=$OPT lto=$LTO export_rt=$EXPORT_RT vanilla_preset=$VANILLA_PRESET"
echo "[pgo] llvm_profdata=$PROFDATA_BIN"
echo "[pgo] work_dir=$WORK_DIR profdata=$MERGED_PROFDATA out=$OUT_BIN"
echo "[pgo] vanilla_data=$VANILLA_DATA threads=$THREADS vd=$VD seed=$SEED"

if [ "$DRY_RUN" -eq 0 ]; then
    if [ -n "${BLOOD_DB:-}" ]; then
        mkdir -p "$BLOOD_DB"
    fi
    mkdir -p "$WORK_DIR" "$(dirname "$OUT_BIN")" "$(dirname "$MERGED_PROFDATA")"
fi

if [ "$SKIP_TRAIN" -eq 0 ]; then
    if [ "$DRY_RUN" -eq 0 ]; then
        rm -rf "$PROF_DIR"
        mkdir -p "$PROF_DIR"
        if [ ! -d "$VANILLA_DATA" ]; then
            echo "error: --vanilla-data directory not found: $VANILLA_DATA" >&2
            exit 1
        fi
    fi

    echo "[pgo] stage 1/4: build instrumented binary"
    (
        cd "$REPO_ROOT"
        run_cmd blood build "$ENTRY" -o "$INST_BIN" --release --opt "$OPT" --lto "$LTO" --pgo "generate=$PROF_DIR" "${EXTRA_BUILD_FLAGS[@]}"
    )

    if [ "$DRY_RUN" -eq 0 ]; then
        cat <<WRAP > "$WRAPPER"
#!/usr/bin/env bash
export LLVM_PROFILE_FILE="${PROF_DIR}/xb_%m_%p.profraw"
exec "${INST_BIN}" "\$@"
WRAP
        chmod +x "$WRAPPER"
    else
        echo "[pgo] (dry-run) create wrapper $WRAPPER exporting LLVM_PROFILE_FILE=${PROF_DIR}/xb_%m_%p.profraw"
    fi

    if [ "$PREGEN" -eq 1 ]; then
        echo "[pgo] stage 2/4: representative xb_pregen Vanilla 26.4.1 training (4t radius=96, 1t radius=64)"
        run_cmd "$WRAPPER" \
            --seed 20260930 --radius 96 --threads 4 \
            --vanilla-data "$VANILLA_DATA" --out "$PREGEN_TRAIN_4T" --overwrite

        run_cmd "$WRAPPER" \
            --seed 42 --radius 64 --threads 1 \
            --vanilla-data "$VANILLA_DATA" --out "$PREGEN_TRAIN_1T" --overwrite
    else
        echo "[pgo] stage 2/4: representative training workload (boot, idle20, stream20, mobs500; vanilla_preset=$VANILLA_PRESET)"
        run_cmd python3 "$REPO_ROOT/tools/perf_v2_bench.py" \
            --bin "$WRAPPER" --suite boot "${BENCH_PROFILE_ARGS[@]}" \
            --vanilla-data "$VANILLA_DATA" --seed "$SEED" --vd "$VD" \
            --threads "$THREADS" --trials 1 --port-base "$PORT_BASE"

        run_cmd python3 "$REPO_ROOT/tools/perf_v2_bench.py" \
            --bin "$WRAPPER" --suite idle20 "${BENCH_PROFILE_ARGS[@]}" \
            --vanilla-data "$VANILLA_DATA" --seed "$SEED" --vd "$VD" \
            --threads "$THREADS" --players "$STREAM_PLAYERS" \
            --idle-duration "$IDLE_DURATION" --port-base "$((PORT_BASE + 20))"

        run_cmd python3 "$REPO_ROOT/tools/perf_v2_bench.py" \
            --bin "$WRAPPER" --suite stream20 "${BENCH_PROFILE_ARGS[@]}" \
            --vanilla-data "$VANILLA_DATA" --seed "$SEED" --vd "$VD" \
            --threads "$THREADS" --players "$STREAM_PLAYERS" \
            --borders "$STREAM_BORDERS" --port-base "$((PORT_BASE + 40))"

        run_cmd python3 "$REPO_ROOT/tools/perf_v2_bench.py" \
            --bin "$WRAPPER" --suite mobs500 "${BENCH_PROFILE_ARGS[@]}" \
            --vanilla-data "$VANILLA_DATA" --seed "$SEED" --vd "$VD" \
            --threads "$THREADS" --mobs-duration "$MOBS_DURATION" \
            --port-base "$((PORT_BASE + 60))"
    fi

    echo "[pgo] stage 3/4: merge .profraw profiles"
    if [ "$DRY_RUN" -eq 0 ]; then
        mapfile -t PROFRAWS < <(find "$PROF_DIR" -type f -name '*.profraw' -size +0c | sort)
        if [ "${#PROFRAWS[@]}" -eq 0 ]; then
            echo "error: no non-empty .profraw files produced under $PROF_DIR" >&2
            exit 1
        fi
        echo "[pgo] merging ${#PROFRAWS[@]} .profraw file(s)"
        run_cmd "$PROFDATA_BIN" merge -sparse -o "$MERGED_PROFDATA" "${PROFRAWS[@]}"
    else
        run_cmd "$PROFDATA_BIN" merge -sparse -o "$MERGED_PROFDATA" "$PROF_DIR/xb_%m_%p.profraw"
    fi
else
    echo "[pgo] --skip-train: reusing $MERGED_PROFDATA"
    if [ "$DRY_RUN" -eq 0 ] && [ ! -s "$MERGED_PROFDATA" ]; then
        echo "error: merged profdata missing or empty: $MERGED_PROFDATA" >&2
        exit 1
    fi
fi

echo "[pgo] stage 4/4: build PGO-optimized binary"
(
    cd "$REPO_ROOT"
    run_cmd blood build "$ENTRY" -o "$OUT_BIN" --release --opt "$OPT" --lto "$LTO" --pgo "use=$MERGED_PROFDATA" "${EXTRA_BUILD_FLAGS[@]}"
)

if [ "$RUN_BENCH" -eq 1 ]; then
    if [ "$PREGEN" -eq 1 ]; then
        echo "[pgo] note: --bench is only supported for xbeichen.main; skipping perf_v2_bench.py"
    else
        echo "[pgo] optional comparison benchmark (suite=$BENCH_SUITE, vanilla_preset=$VANILLA_PRESET)"
        BENCH_CMD=(
            python3 "$REPO_ROOT/tools/perf_v2_bench.py"
            --suite "$BENCH_SUITE"
            "${BENCH_PROFILE_ARGS[@]}"
            --vanilla-data "$VANILLA_DATA"
            --seed "$SEED"
            --vd "$VD"
            --threads "$THREADS"
            --port-base "$((PORT_BASE + 100))"
        )
        if [ -n "$BASELINE_BIN" ]; then
            BENCH_CMD+=(
                --bin "$BASELINE_BIN" --label baseline
                --compare-bin "$OUT_BIN" --compare-label pgo
            )
        else
            BENCH_CMD+=(--bin "$OUT_BIN" --label pgo)
        fi
        if [ -n "$BENCH_JSON" ]; then
            BENCH_CMD+=(--json-out "$BENCH_JSON")
        fi
        run_cmd "${BENCH_CMD[@]}"
    fi
fi

if [ "$DRY_RUN" -eq 1 ]; then
    echo "[pgo] dry-run complete"
else
    OUT_SZ="$(du -h "$OUT_BIN" | cut -f1)"
    echo "[pgo] done: $OUT_BIN ($OUT_SZ), profdata=$MERGED_PROFDATA"
fi
