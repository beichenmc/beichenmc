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
#   MFS                : 1 to enable LLVM Machine Function Splitting (-split-machine-functions)
#                        on x86_64 PGO-use builds (default: 1 when PGO=1, 0 to disable)
#   BOLT               : 1 to emit linker relocations (-Wl,--emit-relocs) and apply llvm-bolt
#                        when BOLT_FDATA is set (default: 0)
#   BOLT_FDATA         : Path to perf2bolt .fdata profile collected on bare metal (optional)
#   BOLT_BIN           : Path to llvm-bolt binary (default: llvm-bolt)
#   BUILD_PREGEN       : 1 to also build `beichen-pregen-<tier>` (default: 0)
#   PROFILE            : Cargo profile (default: dist)
#   PGO_GEN_PROFILE    : Cargo profile for throwaway PGO instrumentation build
#                        (default: dist-pgo-gen when PROFILE=dist, else $PROFILE;
#                        lossless debug=0 while preserving lto="thin" + cgu=1)
#   PGO_WARN_MISSING   : 1 to pass -C llvm-args=-pgo-warn-missing-function on
#                        PGO-use builds and log mismatch counts (default: 1)
#   USE_MOLD           : auto (use mold on PGO-gen / non-LLD links when installed),
#                        1 (require mold on PGO-gen / non-LLD links), or 0 (disable) (default: auto)
#   USE_LLD_FINAL      : 1 to link final x86_64 dist builds with sysroot rust-lld for
#                        cdsort, safe ICF, RELR, and 2 MiB hot-text segment layout (default: 1)
#   PACK_RELR          : 1 to pass -Wl,-z,pack-relative-relocs (glibc >= 2.36; default: 1)
#   PARALLEL_TIERS     : auto (2-way concurrent tiers when >=2 tiers & >=24 GiB RAM),
#                        1 (force 2-way parallel), or 0 (sequential) (default: auto)
#   FEATURES           : Cargo features for beichen-server (default: wasm-plugins,tls,mimalloc,signal-profiler,vanilla-aot)
#   NO_DEFAULT_FEATURES: 1 to pass --no-default-features (default: 1, runtime-only .cwasm without Cranelift)
#   JOBS               : Cargo -j parallelism (default: 10)
#   AARCH64_TARGET_CPU : Target CPU for aarch64 tier (default: neoverse-n1)
#   TRAIN_OVERWORLD_R  : Overworld PGO training radius (default: 256)
#   TRAIN_NETHER_R     : Nether PGO training radius (default: 192)
#   TRAIN_END_R        : End PGO training radius (default: 192)
#   TRAIN_THREADS      : Worldgen threads during PGO training (default: 4)
#   TRAIN_CLIENTS      : Loopback Java 26.4 bot clients during PGO live tick phase (default: 8)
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
MFS="${MFS:-1}"
BOLT="${BOLT:-0}"
BOLT_FDATA="${BOLT_FDATA:-}"
BOLT_BIN="${BOLT_BIN:-llvm-bolt}"
BUILD_PREGEN="${BUILD_PREGEN:-0}"
PROFILE="${PROFILE:-dist}"
if [ -z "${PGO_GEN_PROFILE:-}" ]; then
  if [ "$PROFILE" = "dist" ]; then
    PGO_GEN_PROFILE="dist-pgo-gen"
  else
    PGO_GEN_PROFILE="$PROFILE"
  fi
fi
PGO_WARN_MISSING="${PGO_WARN_MISSING:-1}"
USE_MOLD="${USE_MOLD:-auto}"
USE_LLD_FINAL="${USE_LLD_FINAL:-1}"
PACK_RELR="${PACK_RELR:-1}"
PARALLEL_TIERS="${PARALLEL_TIERS:-auto}"
FEATURES="${FEATURES:-wasm-plugins,tls,mimalloc,signal-profiler,vanilla-aot}"
NO_DEFAULT_FEATURES="${NO_DEFAULT_FEATURES:-1}"
JOBS="${JOBS:-10}"

if [ "$BOLT" = "1" ] && [ "$MFS" = "1" ]; then
  echo "[build-tiers] note: forcing MFS=0 when BOLT=1 (MFS conflicts with BOLT function splitting)."
  MFS=0
fi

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
TRAIN_CLIENTS="${TRAIN_CLIENTS:-8}"

# True when the build host supports x86-64-v4 (AVX-512F/VL/BW/DQ) so PGO
# training can compile at x86-64-v4 when x86_64-v4 is among the requested tiers.
host_supports_avx512() {
  [ -r /proc/cpuinfo ] || return 1
  local flags
  flags=$(awk -F: '/^flags[[:space:]]*:/ { print $2; exit }' /proc/cpuinfo)
  case " $flags " in
    *" avx512f "*) ;;
    *) return 1 ;;
  esac
  case " $flags " in
    *" avx512vl "*) ;;
    *) return 1 ;;
  esac
  case " $flags " in
    *" avx512bw "*) ;;
    *) return 1 ;;
  esac
  case " $flags " in
    *" avx512dq "*) ;;
    *) return 1 ;;
  esac
  return 0
}

# True when the comma-separated FEATURES list enables `signal-profiler`.
features_has_signal_profiler() {
  case ",${FEATURES}," in
    *,signal-profiler,*) return 0 ;;
    *) return 1 ;;
  esac
}

case "$HOST_ARCH" in
  aarch64|arm64) HOST_TRIPLE="aarch64-unknown-linux-gnu" ;;
  *)             HOST_TRIPLE="x86_64-unknown-linux-gnu" ;;
esac

SYSROOT=$(rustc --print sysroot)
PROFDATA_BIN="$SYSROOT/lib/rustlib/$HOST_TRIPLE/bin/llvm-profdata"
# Keep frame pointers for perf/async-profiler; enable LLVM DFA jump-threading for
# protocol/NBT/chunk state-machine loops (verified on rustc 1.98.1 / LLVM 22;
# re-audit rust-lang/rust#165528 before upgrading dist to LLVM 23 / Rust 1.99+).
BASE_FLAGS="-C force-frame-pointers=yes -C llvm-args=-enable-dfa-jump-thread"

MOLD_BIN=""
if [ "$USE_MOLD" != "0" ]; then
  MOLD_BIN=$(command -v mold || true)
  if [ "$USE_MOLD" = "1" ] && [ -z "$MOLD_BIN" ]; then
    echo "[build-tiers] ERROR: USE_MOLD=1 requested, but 'mold' was not found in PATH." >&2
    exit 1
  fi
fi

# Populate LINKER_OVERRIDE and MOLD_LINK_FLAGS for a target triple when mold is
# enabled and paired with a compatible compiler driver (clang --ld-path on x86_64
# with -C linker-features=-lld so rustc 1.90+ does not silently fall back to
# rust-lld; GCC >= 12 -fuse-ld=mold on aarch64).
resolve_mold_linker() {
  local triple="$1"
  local gcc_driver="${2:-}"
  LINKER_OVERRIDE=""
  MOLD_LINK_FLAGS=""
  if [ "$USE_MOLD" = "0" ] || [ -z "$MOLD_BIN" ]; then
    return 0
  fi
  case "$triple" in
    x86_64-unknown-linux-gnu)
      if [ -n "${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER:-}" ]; then
        return 0
      fi
      if command -v clang >/dev/null 2>&1; then
        LINKER_OVERRIDE="clang"
        MOLD_LINK_FLAGS="-C linker-features=-lld -C link-arg=--ld-path=$MOLD_BIN"
      elif [ "$USE_MOLD" = "1" ]; then
        echo "[build-tiers] ERROR: USE_MOLD=1 on x86_64 requires 'clang' for --ld-path=$MOLD_BIN." >&2
        exit 1
      else
        echo "[build-tiers] note: mold found at $MOLD_BIN, but 'clang' not in PATH; keeping default rust-lld for x86_64."
      fi
      ;;
    aarch64-unknown-linux-gnu)
      local drv="${gcc_driver:-gcc}"
      if ! command -v "$drv" >/dev/null 2>&1; then
        return 0
      fi
      local gcc_major
      gcc_major=$("$drv" -dumpversion 2>/dev/null | cut -d. -f1 || echo 0)
      if [ "${gcc_major:-0}" -ge 12 ] && (command -v ld.mold >/dev/null 2>&1 || [ -x "$MOLD_BIN" ]); then
        MOLD_LINK_FLAGS="-C link-arg=-fuse-ld=mold"
      elif [ "$USE_MOLD" = "1" ]; then
        echo "[build-tiers] ERROR: USE_MOLD=1 on aarch64 requires GCC >= 12 with -fuse-ld=mold (found $drv major=${gcc_major:-0})." >&2
        exit 1
      else
        echo "[build-tiers] note: $drv major=${gcc_major:-0} < 12; keeping default linker for aarch64."
      fi
      ;;
  esac
}

mkdir -p "$OUT_DIR" "$WORK_DIR"
cd "$REPO"
SHA=$(git rev-parse --short=9 HEAD 2>/dev/null || echo "unknown")
echo "[build-tiers] repo=$REPO sha=$SHA host=$HOST_ARCH tiers=($TIERS) profile=$PROFILE pgo=$PGO pgo_gen=$PGO_GEN_PROFILE mold=${MOLD_BIN:-off} parallel=$PARALLEL_TIERS"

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
        TRAIN_CPU="${TRAIN_CPU:-$AARCH64_TARGET_CPU}"
        TRAIN_FEATURES=""
        TRAIN_ENV_VAR="CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
        ;;
      *)
        if [ -z "${TRAIN_CPU:-}" ]; then
          if [[ " $TIERS " == *" x86_64-v4 "* ]] && host_supports_avx512; then
            TRAIN_CPU="x86-64-v4"
          else
            TRAIN_CPU="x86-64-v3"
          fi
        fi
        TRAIN_FEATURES="-C target-feature=+aes,+pclmulqdq"
        TRAIN_ENV_VAR="CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
        ;;
    esac

    resolve_mold_linker "$HOST_TRIPLE" ""
    INSTR_FLAGS="$BASE_FLAGS -C target-cpu=$TRAIN_CPU $TRAIN_FEATURES -C profile-generate=$PROF_DIR"
    if [ -n "$MOLD_LINK_FLAGS" ]; then
      INSTR_FLAGS="$INSTR_FLAGS $MOLD_LINK_FLAGS"
    fi
    INSTR_ENV=("$TRAIN_ENV_VAR=$INSTR_FLAGS" "CARGO_TARGET_DIR=$WORK_DIR/target-pgo-instr")
    if [ -n "$LINKER_OVERRIDE" ]; then
      if [ "$HOST_TRIPLE" = "x86_64-unknown-linux-gnu" ]; then
        INSTR_ENV+=("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=$LINKER_OVERRIDE")
      else
        INSTR_ENV+=("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=$LINKER_OVERRIDE")
      fi
    fi
    echo "[build-tiers] PGO step 1/3: building instrumented beichenmc ($HOST_TRIPLE, cpu=$TRAIN_CPU, profile=$PGO_GEN_PROFILE, mold=$([ -n "$MOLD_LINK_FLAGS" ] && echo yes || echo no))..."
    env "${INSTR_ENV[@]}" \
      cargo build -j "$JOBS" --target "$HOST_TRIPLE" \
        -p beichen-server --bin beichenmc \
        --profile "$PGO_GEN_PROFILE" "${CARGO_FEAT_ARGS[@]}"

    INSTR_BIN="$WORK_DIR/target-pgo-instr/$HOST_TRIPLE/$PGO_GEN_PROFILE/beichenmc"
    echo "[build-tiers] PGO step 2/3: running standalone training workload..."
    python3 "$HERE/pgo-train.py" \
      --bin "$INSTR_BIN" \
      --repo "$REPO" \
      --prof-dir "$PROF_DIR" \
      --threads "$TRAIN_THREADS" \
      --clients "$TRAIN_CLIENTS" \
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
  local tier_jobs="${2:-$JOBS}"
  local triple="" cpu="" env_var="" linker_env="" strip_bin="strip" objcopy_bin="objcopy"

  local extra_target_features=""

  case "$tier" in
    x86_64-v3)
      triple="x86_64-unknown-linux-gnu"
      cpu="x86-64-v3"
      # x86-64 psABI v3 omits AES-NI/PCLMULQDQ; Haswell+/Zen1+ all support them.
      extra_target_features="-C target-feature=+aes,+pclmulqdq"
      env_var="CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
      ;;
    x86_64-v4)
      triple="x86_64-unknown-linux-gnu"
      cpu="x86-64-v4"
      # Keep VAES runtime-dispatched via aes 0.9 so Skylake-X/Cascade Lake never SIGILL.
      extra_target_features="-C target-feature=+aes,+pclmulqdq"
      env_var="CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
      ;;
    aarch64)
      triple="aarch64-unknown-linux-gnu"
      cpu="$AARCH64_TARGET_CPU"
      # Keep ARMv8 AES runtime-detected (AT_HWCAP in aes 0.9) so non-crypto ARM64 SKUs never SIGILL.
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

  # Final x86_64 release builds default to rustc's sysroot rust-lld (no clang
  # required — works natively on WSL2 Ubuntu 24.04) so PGO call-graph profile
  # sorting (cdsort), safe ICF, RELR dynamic relocations, and 2 MiB-aligned
  # hot `.text` segments are applied. Non-x86_64 or USE_LLD_FINAL=0 can still
  # opt into mold via resolve_mold_linker.
  LINKER_OVERRIDE=""
  MOLD_LINK_FLAGS=""
  local lld_final_active="no"
  if [ "$triple" = "x86_64-unknown-linux-gnu" ] && [ "$USE_LLD_FINAL" = "1" ]; then
    lld_final_active="yes"
    # Override any user ~/.cargo/config.toml linker wrapper (e.g. cc-mold) so
    # rustc's `-B<sysroot>/bin/gcc-ld -fuse-ld=lld` actually invokes sysroot rust-lld.
    if [ -z "${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER:-}" ]; then
      LINKER_OVERRIDE="cc"
    fi
  else
    resolve_mold_linker "$triple" "$linker_env"
  fi
  local flags="$BASE_FLAGS -C target-cpu=$cpu"
  if [ -n "$extra_target_features" ]; then
    flags="$flags $extra_target_features"
  fi
  if [ "$lld_final_active" = "yes" ]; then
    flags="$flags -C link-arg=-Wl,--call-graph-profile-sort=cdsort"
    flags="$flags -C link-arg=-Wl,--icf=safe"
    if [ "$PACK_RELR" = "1" ]; then
      flags="$flags -C link-arg=-Wl,-z,pack-relative-relocs"
    fi
    flags="$flags -C link-arg=-Wl,-z,keep-text-section-prefix"
    flags="$flags -C link-arg=-Wl,-z,separate-loadable-segments"
    flags="$flags -C link-arg=-Wl,-z,max-page-size=0x200000"
  elif [ -n "$MOLD_LINK_FLAGS" ]; then
    flags="$flags $MOLD_LINK_FLAGS"
  fi
  local mfs_active="no"
  if [ -n "$MERGED_PROF" ]; then
    flags="$flags -C profile-use=$MERGED_PROF"
    if [ "$PGO_WARN_MISSING" = "1" ]; then
      flags="$flags -C llvm-args=-pgo-warn-missing-function"
    fi
    if [ "$MFS" = "1" ] && [ "$BOLT" != "1" ] && [ "$triple" = "x86_64-unknown-linux-gnu" ]; then
      flags="$flags -C llvm-args=-split-machine-functions"
      mfs_active="yes"
    fi
  fi
  if [ "$BOLT" = "1" ]; then
    flags="$flags -C link-arg=-Wl,--emit-relocs"
  fi

  local tdir="$WORK_DIR/target-$tier"
  echo "[build-tiers] building tier=$tier triple=$triple cpu=$cpu jobs=$tier_jobs pgo=$([ -n "$MERGED_PROF" ] && echo yes || echo no) mfs=$mfs_active bolt=$([ "$BOLT" = "1" ] && echo yes || echo no) linker=$([ "$lld_final_active" = "yes" ] && echo rust-lld || ([ -n "$MOLD_LINK_FLAGS" ] && echo mold || echo default))"

  local extra_env=()
  extra_env+=("$env_var=$flags")
  extra_env+=("CARGO_TARGET_DIR=$tdir")
  if [ -n "$linker_env" ]; then
    extra_env+=("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=$linker_env")
    extra_env+=("CC_aarch64_unknown_linux_gnu=$linker_env")
  elif [ -n "$LINKER_OVERRIDE" ]; then
    if [ "$triple" = "x86_64-unknown-linux-gnu" ]; then
      extra_env+=("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=$LINKER_OVERRIDE")
    else
      extra_env+=("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=$LINKER_OVERRIDE")
    fi
  fi

  local build_log="$WORK_DIR/build-$tier.log"
  env "${extra_env[@]}" \
    cargo build -j "$tier_jobs" --target "$triple" \
      -p beichen-server --bin beichenmc \
      --profile "$PROFILE" "${CARGO_FEAT_ARGS[@]}" 2>&1 | tee "$build_log"

  if [ -n "$MERGED_PROF" ] && [ "$PGO_WARN_MISSING" = "1" ]; then
    local miss_count
    miss_count=$(grep -c -E 'no profile data available for function|function control flow change detected' "$build_log" || true)
    echo "[build-tiers] tier=$tier pgo-profile-warnings=$miss_count (full log: $build_log)"
  fi

  local src="$tdir/$triple/$PROFILE/beichenmc"
  local dst="$OUT_DIR/beichenmc-$tier"
  cp "$src" "$dst"
  if [ "$BOLT" = "1" ]; then
    if [ -n "$BOLT_FDATA" ] && [ -f "$BOLT_FDATA" ]; then
      if command -v "$BOLT_BIN" >/dev/null 2>&1; then
        echo "[build-tiers] applying llvm-bolt with $BOLT_FDATA -> $dst"
        "$BOLT_BIN" "$dst" -o "$dst.bolt" \
          --data="$BOLT_FDATA" \
          --lite=1 \
          --hugify \
          --reorder-blocks=ext-tsp \
          --reorder-functions=cdsort \
          --split-functions \
          --split-all-cold \
          --split-eh \
          --update-debug-sections \
          --dyno-stats
        mv "$dst.bolt" "$dst"
      else
        echo "[build-tiers] WARNING: BOLT=1 and BOLT_FDATA set, but '$BOLT_BIN' not found in PATH; keeping --emit-relocs binary." >&2
      fi
    else
      echo "[build-tiers] BOLT=1 without BOLT_FDATA: preserved --emit-relocs in $dst."
      echo "[build-tiers] Collect bare-metal LBR profile: perf record -e cycles:u -j any,u -o perf.data -- $dst server.toml"
      echo "[build-tiers] Convert via: perf2bolt -p perf.data -o beichenmc.fdata $dst  (then rebuild with BOLT=1 BOLT_FDATA=beichenmc.fdata)"
    fi
  fi
  # Preserve `.symtab` (`--strip-debug`) when `signal-profiler` is enabled so
  # in-process stack walks resolve dependency symbols; otherwise strip `.symtab`
  # too (`--strip-all`) while retaining the detached `.debug` sidecar.
  local strip_flag="--strip-all"
  if features_has_signal_profiler; then
    strip_flag="--strip-debug"
  fi
  if command -v "$objcopy_bin" >/dev/null 2>&1; then
    (
      cd "$OUT_DIR"
      "$objcopy_bin" --only-keep-debug "beichenmc-$tier" "beichenmc-$tier.debug"
      "$strip_bin" "$strip_flag" "beichenmc-$tier"
      "$objcopy_bin" --add-gnu-debuglink="beichenmc-$tier.debug" "beichenmc-$tier"
    )
    ls -lh "$dst.debug"
  else
    "$strip_bin" "$strip_flag" "$dst"
  fi
  chmod +x "$dst"
  ls -lh "$dst"

  if [ "$BUILD_PREGEN" = "1" ]; then
    env "${extra_env[@]}" \
      cargo build -j "$tier_jobs" --target "$triple" \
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

read -r -a TIER_LIST <<< "$TIERS"
use_parallel=0
if [ "${#TIER_LIST[@]}" -ge 2 ]; then
  case "$PARALLEL_TIERS" in
    1|true|yes) use_parallel=1 ;;
    0|false|no) use_parallel=0 ;;
    auto)
      mem_kb=$(awk '/^MemTotal:/ {print $2}' /proc/meminfo 2>/dev/null || echo 0)
      if [ "${mem_kb:-0}" -ge 25165824 ]; then
        use_parallel=1
      fi
      ;;
  esac
fi

if [ "$use_parallel" = "1" ]; then
  par_jobs=$(( JOBS / 2 ))
  if [ "$par_jobs" -lt 4 ]; then
    par_jobs=4
  fi
  echo "[build-tiers] 2-way parallel tier scheduling enabled (jobs/tier=$par_jobs)"
  idx=0
  while [ "$idx" -lt "${#TIER_LIST[@]}" ]; do
    t1="${TIER_LIST[$idx]}"
    idx=$(( idx + 1 ))
    if [ "$idx" -lt "${#TIER_LIST[@]}" ]; then
      t2="${TIER_LIST[$idx]}"
      idx=$(( idx + 1 ))
      build_one_tier "$t1" "$par_jobs" &
      pid1=$!
      build_one_tier "$t2" "$par_jobs" &
      pid2=$!
      rc1=0; wait "$pid1" || rc1=$?
      rc2=0; wait "$pid2" || rc2=$?
      if [ "$rc1" -ne 0 ] || [ "$rc2" -ne 0 ]; then
        echo "[build-tiers] ERROR: parallel tier build failed ($t1=$rc1, $t2=$rc2)" >&2
        exit 1
      fi
    else
      build_one_tier "$t1" "$JOBS"
    fi
  done
else
  for t in "${TIER_LIST[@]}"; do
    build_one_tier "$t" "$JOBS"
  done
fi

# Copy launcher & write checksum manifest
cp "$HERE/beichenmc-launch.sh" "$OUT_DIR/beichenmc-launch.sh"
chmod +x "$OUT_DIR/beichenmc-launch.sh"

(
  cd "$OUT_DIR"
  sha256sum beichenmc-* beichen-pregen-* 2>/dev/null | sort > SHA256SUMS || true
)

echo "[build-tiers] DONE -> $OUT_DIR"
cat "$OUT_DIR/SHA256SUMS"
