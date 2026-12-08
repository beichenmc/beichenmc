#!/bin/sh
# beichenmc-launch.sh — Hardware-detecting POSIX launcher for the 3-tier BeichenMC release matrix.
#
# Selects the optimal prebuilt tier binary in the same directory (or $BEICHEN_BIN_DIR)
# and `exec`s it directly so BeichenMC keeps PID 1 for clean SIGTERM/SIGINT handling
# under Pterodactyl, Docker, and systemd.
#
# Tiers:
#   beichenmc-aarch64   : ARM64 servers (Ampere Altra A1, GCP Tau T2A, GCP Axion C4A, Graviton 2/3/4)
#   beichenmc-x86_64-v4 : Fast AVX-512 x86_64 CPUs (Zen 4/5: Ryzen 9 7900/9900X/9950X3D, EPYC Genoa/Turin;
#                         Intel Ice Lake / Sapphire Rapids / Emerald Rapids / Granite Rapids)
#   beichenmc-x86_64-v3 : AVX2+BMI2 x86_64 CPUs (Zen 3, EPYC Milan, Haswell-Raptor Lake,
#                         and older downclocking AVX-512 Xeons like Skylake-X / Cascade Lake)
#   beichenmc           : Fallback portable binary if tier binaries are absent
#
# Environment overrides:
#   BEICHEN_TIER          : Force tier (auto | x86_64-v4 | x86_64-v3 | aarch64 | portable)
#   BEICHEN_BIN_DIR       : Directory containing tier binaries (default: script directory)
#   BEICHEN_LAUNCH_QUIET  : Set to 1 to suppress the 1-line stderr selection log
#
# Diagnostic flags (for testing / CI, must appear before server args):
#   --detect-only         : Print `tier=<tier> bin=<path>` and exit 0 without executing
#   --dry-run             : Print the resolved exec command and exit 0
#   --arch <arch>         : Override `uname -m` for testing
#   --cpuinfo <path>      : Override `/proc/cpuinfo` path for testing
#
# Recommended bare-metal Linux THP host sysctl (avoids synchronous compaction stalls
# while allowing asynchronous 64 KiB mTHP / 2 MiB THP promotion under mimalloc v3):
#   echo madvise > /sys/kernel/mm/transparent_hugepage/enabled
#   echo defer   > /sys/kernel/mm/transparent_hugepage/defrag
#   echo madvise > /sys/kernel/mm/transparent_hugepage/hugepages-64kB/enabled  # Linux >= 6.8
# (If defrag stays `[madvise]`/`[always]`, BeichenMC automatically disables mimalloc THP
# hinting at boot unless overridden via `MIMALLOC_ALLOW_THP=1`.)
set -eu

DETECT_ONLY=0
DRY_RUN=0
ARCH_OVERRIDE=""
CPUINFO_PATH="/proc/cpuinfo"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --detect-only)
      DETECT_ONLY=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --arch)
      [ "$#" -ge 2 ] || { echo "beichenmc-launch: --arch requires a value" >&2; exit 2; }
      ARCH_OVERRIDE="$2"
      shift 2
      ;;
    --cpuinfo)
      [ "$#" -ge 2 ] || { echo "beichenmc-launch: --cpuinfo requires a value" >&2; exit 2; }
      CPUINFO_PATH="$2"
      shift 2
      ;;
    --)
      shift
      break
      ;;
    *)
      break
      ;;
  esac
done

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
BIN_DIR="${BEICHEN_BIN_DIR:-$SCRIPT_DIR}"
ARCH="${ARCH_OVERRIDE:-$(uname -m)}"
REQ_TIER="${BEICHEN_TIER:-auto}"

has_flag() {
  case " $CPU_FLAGS " in
    *" $1 "*) return 0 ;;
    *) return 1 ;;
  esac
}

detect_x86_tier() {
  CPU_FLAGS=""
  if [ -r "$CPUINFO_PATH" ]; then
    CPU_FLAGS=$(awk -F: '/^flags[[:space:]]*:/ { print $2; exit }' "$CPUINFO_PATH" | tr '\t\r\n' '   ')
  fi

  # Fast AVX-512 gate (matches mc_worldgen::has_fast_avx512):
  # Requires AVX-512 F/VL/BW/DQ + VNNI + VBMI2 so Zen 4/5 and Intel Ice Lake / Sapphire Rapids+
  # run x86_64-v4, while older AVX-512 Xeons that suffer 512-bit downclocking (Skylake-X,
  # Cascade Lake) stay on x86_64-v3.
  if has_flag avx512f && has_flag avx512vl && has_flag avx512bw && has_flag avx512dq \
     && has_flag avx512_vnni && has_flag avx512_vbmi2; then
    echo "x86_64-v4"
    return 0
  fi

  # x86-64-v3 floor: AVX2 + BMI1 + BMI2 + FMA + MOVBE + F16C + POPCNT.
  if has_flag avx2 && has_flag bmi1 && has_flag bmi2 && has_flag fma \
     && has_flag movbe && has_flag f16c && has_flag popcnt; then
    echo "x86_64-v3"
    return 0
  fi

  echo "portable"
}

detect_tier() {
  case "$ARCH" in
    aarch64|arm64)
      echo "aarch64"
      ;;
    x86_64|amd64)
      detect_x86_tier
      ;;
    *)
      echo "portable"
      ;;
  esac
}

if [ "$REQ_TIER" = "auto" ] || [ -z "$REQ_TIER" ]; then
  TIER=$(detect_tier)
else
  case "$REQ_TIER" in
    x86_64-v4|x86_64-v3|aarch64|portable)
      TIER="$REQ_TIER"
      ;;
    *)
      echo "beichenmc-launch: invalid BEICHEN_TIER='$REQ_TIER' (expected auto|x86_64-v4|x86_64-v3|aarch64|portable)" >&2
      exit 2
      ;;
  esac
fi

resolve_bin() {
  for cand in "$@"; do
    if [ -x "$BIN_DIR/$cand" ]; then
      echo "$BIN_DIR/$cand"
      return 0
    fi
  done
  return 1
}

BIN=""
case "$TIER" in
  x86_64-v4)
    BIN=$(resolve_bin beichenmc-x86_64-v4 beichenmc-x86_64-v3 beichenmc || true)
    ;;
  x86_64-v3)
    BIN=$(resolve_bin beichenmc-x86_64-v3 beichenmc || true)
    ;;
  aarch64)
    BIN=$(resolve_bin beichenmc-aarch64 beichenmc || true)
    ;;
  portable)
    BIN=$(resolve_bin beichenmc || true)
    ;;
esac

if [ -z "$BIN" ]; then
  echo "beichenmc-launch: no executable binary found in '$BIN_DIR' for arch='$ARCH' tier='$TIER'" >&2
  exit 127
fi

if [ "$DETECT_ONLY" = 1 ]; then
  echo "tier=$TIER bin=$BIN"
  exit 0
fi

if [ "$DRY_RUN" = 1 ]; then
  echo "exec $BIN $*"
  exit 0
fi

if [ "${BEICHEN_LAUNCH_QUIET:-0}" != 1 ]; then
  echo "[beichenmc-launch] arch=$ARCH tier=$TIER bin=$BIN" >&2
fi

exec "$BIN" "$@"
