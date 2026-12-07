#!/usr/bin/env bash
# build-tiers.sh — Shared PGO + 3-tier ISA release builder for BeichenMC.
#
# Builds standardized, Cranelift-free, stripped (`--strip-debug` + `.debug` sidecar)
# binaries for the BeichenMC fleet:
#   beichenmc-x86_64-v3 : -C target-cpu=x86-64-v3 (Zen 3, EPYC Milan, Haswell+, Skylake-X/Cascade Lake)
#   beichenmc-x86_64-v4 : -C target-cpu=x86-64-v4 (Zen 4/5: Ryzen 9 7900/9900X/9950X3D, Genoa/Turin, Sapphire+)
#   beichenmc-aarch64   : -C target-cpu=neoverse-n1 (Ampere Altra A1, GCP Tau T2A, Axion C4A, Graviton 2/3/4)
#
# Uses target-scoped `CARGO_TARGET_<TRIPLE>_RUSTFLAGS` + `--target <triple>` so host
# build scripts (`build.rs`) and proc-macros always compile for the build host while
# target crates compile for the requested tier (zero SIGILL building v4 on a v3 host).
#
# Environment variables:
#   OUT_DIR            : Output directory (default: <repo>/dist/release)
#   WORK_DIR           : Scratch/target directory (default: /tmp/beichenmc-tier-build)
#   TIERS              : Space-separated list of tiers to build (default: auto for host arch:
#                        "x86_64-v3 x86_64-v4" on x86_64, "aarch64" on aarch64)
#   PGO                : 1 to run shared PGO train+merge+use (default: 1), 0 to skip PGO
#   PGO_PROFDATA       : Reuse an existing merged .profdata file instead of retraining
#   BUILD_PREGEN       : 1 to also build `beichen-pregen-<tier>` (default: 0)
#   PROFILE            : Cargo profile (default: dist)
#   FEATURES           : Cargo features for beichen-server (default: wasm-plugins,tls,mimalloc,signal-profiler,vanilla-aot)
#   NO_DEFAULT_FEATURES: 1 to pass --no-default-features (default: 1, runtime-only .cwasm without Cranelift)
#   JOBS               : Cargo -j parallelism (default: 10)
#   AARCH64_TARGET_CPU : Target CPU for aarch64 tier (default: neoverse-n1)
#   TRAIN_OVERWORLD_R  : Overworld PGO training radius (default: 256)
#   TRAIN_NETHER_R     : Nether PGO training radius (default: 192)
#   TRAIN_END_R        : End PGO training radius (default: 192)
#   TRAIN_THREADS      : Worldgen threads during PGO training (default: 4)
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=${REPO:-$(cd "$HERE/../.." && pwd)}
HOST_ARCH=$(uname -m)

if [ -z "${TIERS:-}" ]; then
  case "$HOST_ARCH" in
    aarch64|arm64) TIERS="aarch64" ;;
    *)             TIERS="x86_64-v3 x86_64-v4" ;;
  esac
fi

OUT_DIR="${OUT_DIR:-$REPO/dist/release}"
WORK_DIR="${WORK_DIR:-/tmp/beichenmc-tier-build}"
PGO="${PGO:-1}"
PGO_PROFDATA="${PGO_PROFDATA:-}"
BUILD_PREGEN="${BUILD_PREGEN:-0}"
PROFILE="${PROFILE:-dist}"
FEATURES="${FEATURES:-wasm-plugins,tls,mimalloc,signal-profiler,vanilla-aot}"
NO_DEFAULT_FEATURES="${NO_DEFAULT_FEATURES:-1}"
JOBS="${JOBS:-10}"

CARGO_FEAT_ARGS=()
if [ "$NO_DEFAULT_FEATURES" = "1" ]; then
  CARGO_FEAT_ARGS+=(--no-default-features)
fi
if [ -n "$FEATURES" ]; then
  CARGO_FEAT_ARGS+=(--features "$FEATURES")
fi
AARCH64_TARGET_CPU="${AARCH64_TARGET_CPU:-neoverse-n1}"
TRAIN_OVERWORLD_R="${TRAIN_OVERWORLD_R:-256}"
TRAIN_NETHER_R="${TRAIN_NETHER_R:-192}"
TRAIN_END_R="${TRAIN_END_R:-192}"
TRAIN_THREADS="${TRAIN_THREADS:-4}"

case "$HOST_ARCH" in
  aarch64|arm64) HOST_TRIPLE="aarch64-unknown-linux-gnu" ;;
  *)             HOST_TRIPLE="x86_64-unknown-linux-gnu" ;;
esac

SYSROOT=$(rustc --print sysroot)
PROFDATA_BIN="$SYSROOT/lib/rustlib/$HOST_TRIPLE/bin/llvm-profdata"
BASE_FLAGS="-C force-frame-pointers=yes"

mkdir -p "$OUT_DIR" "$WORK_DIR"
cd "$REPO"
SHA=$(git rev-parse --short=9 HEAD 2>/dev/null || echo "unknown")
echo "[build-tiers] repo=$REPO sha=$SHA host=$HOST_ARCH tiers=($TIERS) profile=$PROFILE pgo=$PGO"

# --- Optional Step 1: Shared PGO instrumentation + training + merge ----------
MERGED_PROF=""
if [ "$PGO" = "1" ]; then
  if [ -n "$PGO_PROFDATA" ] && [ -f "$PGO_PROFDATA" ]; then
    MERGED_PROF="$PGO_PROFDATA"
    echo "[build-tiers] reusing provided profdata: $MERGED_PROF"
  else
    if [ ! -x "$PROFDATA_BIN" ]; then
      echo "[build-tiers] ERROR: llvm-profdata not found at $PROFDATA_BIN" >&2
      echo "[build-tiers] Install with: rustup component add llvm-tools-preview" >&2
      exit 1
    fi
    PROF_DIR="$WORK_DIR/pgo/profraw"
    MERGED_PROF="$WORK_DIR/pgo/merged.profdata"
    mkdir -p "$PROF_DIR"

    case "$HOST_ARCH" in
      aarch64|arm64)
        TRAIN_CPU="$AARCH64_TARGET_CPU"
        TRAIN_ENV_VAR="CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
        ;;
      *)
        TRAIN_CPU="x86-64-v3"
        TRAIN_ENV_VAR="CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
        ;;
    esac

    INSTR_FLAGS="$BASE_FLAGS -C target-cpu=$TRAIN_CPU -C profile-generate=$PROF_DIR"
    echo "[build-tiers] PGO step 1/3: building instrumented beichenmc ($HOST_TRIPLE, cpu=$TRAIN_CPU)..."
    env "$TRAIN_ENV_VAR=$INSTR_FLAGS" \
      CARGO_TARGET_DIR="$WORK_DIR/target-pgo-instr" \
      cargo build -j "$JOBS" --target "$HOST_TRIPLE" \
        -p beichen-server --bin beichenmc \
        --profile "$PROFILE" "${CARGO_FEAT_ARGS[@]}"

    INSTR_BIN="$WORK_DIR/target-pgo-instr/$HOST_TRIPLE/$PROFILE/beichenmc"
    echo "[build-tiers] PGO step 2/3: running standalone training workload..."
    python3 "$HERE/pgo-train.py" \
      --bin "$INSTR_BIN" \
      --repo "$REPO" \
      --prof-dir "$PROF_DIR" \
      --threads "$TRAIN_THREADS" \
      --overworld-radius "$TRAIN_OVERWORLD_R" \
      --nether-radius "$TRAIN_NETHER_R" \
      --end-radius "$TRAIN_END_R"

    echo "[build-tiers] PGO step 3/3: merging profiles -> $MERGED_PROF"
    "$PROFDATA_BIN" merge -o "$MERGED_PROF" "$PROF_DIR"/*.profraw
    ls -lh "$MERGED_PROF"
    cp "$MERGED_PROF" "$OUT_DIR/merged.profdata"
  fi
fi

# --- Step 2: Build each requested tier ---------------------------------------
build_one_tier() {
  local tier="$1"
  local triple="" cpu="" env_var="" linker_env="" strip_bin="strip" objcopy_bin="objcopy"

  case "$tier" in
    x86_64-v3)
      triple="x86_64-unknown-linux-gnu"
      cpu="x86-64-v3"
      env_var="CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
      ;;
    x86_64-v4)
      triple="x86_64-unknown-linux-gnu"
      cpu="x86-64-v4"
      env_var="CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
      ;;
    aarch64)
      triple="aarch64-unknown-linux-gnu"
      cpu="$AARCH64_TARGET_CPU"
      env_var="CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
      if [ "$HOST_ARCH" != "aarch64" ] && [ "$HOST_ARCH" != "arm64" ]; then
        if [ -n "${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER:-}" ]; then
          linker_env="$CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER"
        elif command -v aarch64-linux-gnu-gcc >/dev/null 2>&1; then
          linker_env="aarch64-linux-gnu-gcc"
        else
          echo "[build-tiers] ERROR: cross-linking aarch64 on $HOST_ARCH requires aarch64-linux-gnu-gcc (or CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER)." >&2
          echo "[build-tiers] Install via 'sudo apt install gcc-aarch64-linux-gnu' or build natively on an ARM64 host." >&2
          exit 1
        fi
        if command -v aarch64-linux-gnu-strip >/dev/null 2>&1; then
          strip_bin="aarch64-linux-gnu-strip"
        fi
        if command -v aarch64-linux-gnu-objcopy >/dev/null 2>&1; then
          objcopy_bin="aarch64-linux-gnu-objcopy"
        fi
      fi
      ;;
    *)
      echo "[build-tiers] ERROR: unknown tier '$tier'" >&2
      exit 2
      ;;
  esac

  local flags="$BASE_FLAGS -C target-cpu=$cpu"
  if [ -n "$MERGED_PROF" ]; then
    flags="$flags -C profile-use=$MERGED_PROF"
  fi

  local tdir="$WORK_DIR/target-$tier"
  echo "[build-tiers] building tier=$tier triple=$triple cpu=$cpu pgo=$([ -n "$MERGED_PROF" ] && echo yes || echo no)"

  local extra_env=()
  extra_env+=("$env_var=$flags")
  extra_env+=("CARGO_TARGET_DIR=$tdir")
  if [ -n "$linker_env" ]; then
    extra_env+=("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=$linker_env")
    extra_env+=("CC_aarch64_unknown_linux_gnu=$linker_env")
  fi

  env "${extra_env[@]}" \
    cargo build -j "$JOBS" --target "$triple" \
      -p beichen-server --bin beichenmc \
      --profile "$PROFILE" "${CARGO_FEAT_ARGS[@]}"

  local src="$tdir/$triple/$PROFILE/beichenmc"
  local dst="$OUT_DIR/beichenmc-$tier"
  cp "$src" "$dst"
  if command -v "$objcopy_bin" >/dev/null 2>&1; then
    (
      cd "$OUT_DIR"
      "$objcopy_bin" --only-keep-debug "beichenmc-$tier" "beichenmc-$tier.debug"
      "$strip_bin" --strip-debug "beichenmc-$tier"
      "$objcopy_bin" --add-gnu-debuglink="beichenmc-$tier.debug" "beichenmc-$tier"
    )
    ls -lh "$dst.debug"
  else
    "$strip_bin" --strip-debug "$dst"
  fi
  chmod +x "$dst"
  ls -lh "$dst"

  if [ "$BUILD_PREGEN" = "1" ]; then
    env "${extra_env[@]}" \
      cargo build -j "$JOBS" --target "$triple" \
        -p beichen-world --bin beichen-pregen \
        --profile "$PROFILE"
    local psrc="$tdir/$triple/$PROFILE/beichen-pregen"
    local pdst="$OUT_DIR/beichen-pregen-$tier"
    cp "$psrc" "$pdst"
    "$strip_bin" --strip-debug "$pdst"
    chmod +x "$pdst"
    ls -lh "$pdst"
  fi
}

for t in $TIERS; do
  build_one_tier "$t"
done

# Copy launcher & write checksum manifest
cp "$HERE/beichenmc-launch.sh" "$OUT_DIR/beichenmc-launch.sh"
chmod +x "$OUT_DIR/beichenmc-launch.sh"

(
  cd "$OUT_DIR"
  sha256sum beichenmc-* beichen-pregen-* 2>/dev/null | sort > SHA256SUMS || true
)

echo "[build-tiers] DONE -> $OUT_DIR"
cat "$OUT_DIR/SHA256SUMS"
