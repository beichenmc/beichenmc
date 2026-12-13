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
#   BEICHEN_SUPERVISE     : Set to 1 to run PID 1 zero-drop hot-restart supervisor mode
#                           (supports `SIGUSR2` and `/hotrestart` with zero drops)
#   BEICHEN_EDGE_GATE     : Set to 1 for the optional standalone edge gate: this script stays
#                           PID 1 and supervises BOTH `beichenmc --supervise` (loopback-only
#                           backend) and `beichenmc-proxy` (public listener, Restart-Limbo) so
#                           the edge listener stays up through backend crash/restart. Unset
#                           (default) keeps the direct-exec path with no proxy hop.
#                           Tune with BEICHEN_GATE_BIND (default 0.0.0.0:25565),
#                           BEICHEN_GATE_BACKEND_ADDR (default 127.0.0.1:25566, loopback only),
#                           BEICHEN_GATE_DIR (default ./gate), BEICHEN_PROXY_BIN /
#                           BEICHEN_PROXY_CONFIG, BEICHEN_GATE_SECRET_FILE and
#                           BEICHEN_GATE_BACKEND_CONFIG. See docs/hot-restart.md section 6.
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

SUPERVISE_FLAG=""
case "${BEICHEN_SUPERVISE:-0}" in
  1|true|TRUE|yes|YES)
    HAS_SUP_ARG=0
    for arg in "$@"; do
      case "$arg" in
        --supervise|--no-supervise|--worker)
          HAS_SUP_ARG=1
          break
          ;;
      esac
    done
    if [ "$HAS_SUP_ARG" = 0 ]; then
      SUPERVISE_FLAG="--supervise"
    fi
    ;;
esac

# --- Optional standalone edge gate (BEICHEN_EDGE_GATE=1) -------------------------
# Inert unless BEICHEN_EDGE_GATE is set: the default path below still execs the
# server directly as PID 1 with no proxy hop. In gate mode this script remains
# PID 1 and supervises two children: the backend (`beichenmc --supervise`,
# loopback-only) and the proxy (public listener). The proxy's Restart-Limbo
# holds players across backend worker crashes, supervisor hot-restarts and
# script-level backend respawns; planned `--supervise` hot-restarts stay
# seamless (FD transfer) and never reach the limbo. See docs/hot-restart.md §6.
GATE_ON=0
case "${BEICHEN_EDGE_GATE:-0}" in
  1|true|TRUE|yes|YES) GATE_ON=1 ;;
  0|false|FALSE|no|NO) ;;
  *) echo "beichenmc-launch: invalid BEICHEN_EDGE_GATE='${BEICHEN_EDGE_GATE:-}' (expected 1|true|yes to enable, 0|false|no to disable)" >&2; exit 2 ;;
esac

if [ "$GATE_ON" = 1 ]; then
  gate_fail() { echo "[beichenmc-launch] edge gate: $1" >&2; exit "${2:-2}"; }
  gate_log() { if [ "${BEICHEN_LAUNCH_QUIET:-0}" != 1 ]; then echo "[beichenmc-launch] edge gate: $1" >&2; fi; }

  GATE_DIR="${BEICHEN_GATE_DIR:-./gate}"
  GATE_BIND="${BEICHEN_GATE_BIND:-0.0.0.0:25565}"
  GATE_BACKEND_NAME="${BEICHEN_GATE_BACKEND_NAME:-standalone}"
  GATE_BACKEND_ADDR="${BEICHEN_GATE_BACKEND_ADDR:-127.0.0.1:25566}"
  GATE_SECRET_FILE="${BEICHEN_GATE_SECRET_FILE:-$GATE_DIR/forwarding.secret}"
  PROXY_CONFIG="${BEICHEN_PROXY_CONFIG:-$GATE_DIR/proxy.toml}"
  GATE_RESPAWN=1
  case "${BEICHEN_GATE_BACKEND_RESPAWN:-1}" in
    0|false|FALSE|no|NO) GATE_RESPAWN=0 ;;
    1|true|TRUE|yes|YES) ;;
    *) gate_fail "invalid BEICHEN_GATE_BACKEND_RESPAWN='${BEICHEN_GATE_BACKEND_RESPAWN:-}' (expected 1|0)" ;;
  esac
  GATE_MAX_QUICK="${BEICHEN_GATE_BACKEND_MAX_QUICK_EXITS:-5}"
  GATE_STABLE_SECS="${BEICHEN_GATE_BACKEND_STABLE_SECS:-30}"
  case "$GATE_MAX_QUICK" in ''|*[!0-9]*) gate_fail "BEICHEN_GATE_BACKEND_MAX_QUICK_EXITS must be a non-negative integer" ;; esac
  case "$GATE_STABLE_SECS" in ''|*[!0-9]*) gate_fail "BEICHEN_GATE_BACKEND_STABLE_SECS must be a non-negative integer" ;; esac

  case "$GATE_BACKEND_ADDR" in
    127.*:*|localhost:*|::1:*|"[::1]:"*) ;;
    *) gate_fail "BEICHEN_GATE_BACKEND_ADDR='$GATE_BACKEND_ADDR' is not loopback (expected 127.0.0.1:<port>, localhost:<port> or [::1]:<port>); the gate backend must be unreachable except through the proxy" ;;
  esac
  GATE_BACKEND_PORT="${GATE_BACKEND_ADDR##*:}"
  case "$GATE_BACKEND_PORT" in ''|*[!0-9]*) gate_fail "BEICHEN_GATE_BACKEND_ADDR must end in a numeric port" ;; esac
  case "$GATE_BIND" in *:*) ;; *) gate_fail "BEICHEN_GATE_BIND='$GATE_BIND' must be host:port" ;; esac
  case "${GATE_BIND##*:}" in ''|*[!0-9]*) gate_fail "BEICHEN_GATE_BIND must end in a numeric port" ;; esac
  if [ "$GATE_BIND" = "$GATE_BACKEND_ADDR" ]; then
    gate_fail "BEICHEN_GATE_BIND and BEICHEN_GATE_BACKEND_ADDR are identical (self-loop)"
  fi

  resolve_proxy_bin() {
    if [ -n "${BEICHEN_PROXY_BIN:-}" ]; then
      if [ -x "$BEICHEN_PROXY_BIN" ]; then echo "$BEICHEN_PROXY_BIN"; return 0; fi
      return 1
    fi
    for cand in "$BIN_DIR/beichenmc-proxy-$TIER" "$BIN_DIR/beichenmc-proxy"; do
      if [ -x "$cand" ]; then echo "$cand"; return 0; fi
    done
    command -v beichenmc-proxy 2>/dev/null && return 0
    return 1
  }
  PROXY_BIN=$(resolve_proxy_bin) || gate_fail "no executable beichenmc-proxy found (set BEICHEN_PROXY_BIN, place beichenmc-proxy in '$BIN_DIR', or install it on PATH; build with: cargo build --release -p beichen-proxy)" 127

  GATE_HAS_SUPERVISE_ARG=0
  GATE_HAS_NO_SUPERVISE_ARG=0
  GATE_HAS_WORKER_ARG=0
  for arg in "$@"; do
    case "$arg" in
      --supervise) GATE_HAS_SUPERVISE_ARG=1 ;;
      --no-supervise) GATE_HAS_NO_SUPERVISE_ARG=1 ;;
      --worker|--worker=*|--control-fd|--control-fd=*|--takeover-fd|--takeover-fd=*) GATE_HAS_WORKER_ARG=1 ;;
    esac
  done
  if [ "$GATE_HAS_WORKER_ARG" = 1 ]; then
    gate_fail "--worker/--control-fd/--takeover-fd are internal supervisor arguments and must not be passed to the launcher"
  fi
  if [ "${BEICHEN_SUPERVISE+x}" = x ]; then
    case "$BEICHEN_SUPERVISE" in
      0|false|FALSE|no|NO)
        if [ "$GATE_HAS_SUPERVISE_ARG" = 0 ] && [ "$GATE_HAS_NO_SUPERVISE_ARG" = 0 ]; then
          gate_fail "BEICHEN_SUPERVISE is explicitly disabled but the edge gate needs the backend supervisor for crash absorption; unset BEICHEN_SUPERVISE (the gate enables it) or disable BEICHEN_EDGE_GATE"
        fi ;;
    esac
  fi
  BACKEND_SUPERVISE_FLAG=""
  GATE_ASSUME_SUPERVISE=0
  if [ "$GATE_HAS_SUPERVISE_ARG" = 1 ]; then
    GATE_ASSUME_SUPERVISE=1
  elif [ "$GATE_HAS_NO_SUPERVISE_ARG" = 1 ]; then
    echo "[beichenmc-launch] edge gate: WARNING --no-supervise given; no seamless SIGUSR2 hot-restart (Restart-Limbo + script respawn only)" >&2
  else
    BACKEND_SUPERVISE_FLAG="--supervise"
    GATE_ASSUME_SUPERVISE=1
  fi

  if [ "$DRY_RUN" = 1 ]; then
    echo "exec $BIN $BACKEND_SUPERVISE_FLAG $*"
    echo "exec $PROXY_BIN --config $PROXY_CONFIG"
    echo "# edge gate: secret=$GATE_SECRET_FILE (generated if missing, never printed) backend=$GATE_BACKEND_ADDR bind=$GATE_BIND (dry-run: no files generated or validated)"
    exit 0
  fi

  # Forwarding secret: generated once (mode 600), never printed, never passed
  # on a command line or through the environment — both children read the file.
  case "$GATE_SECRET_FILE" in
    */*) mkdir -p -- "$(dirname -- "$GATE_SECRET_FILE")" || gate_fail "cannot create directory for $GATE_SECRET_FILE" 1 ;;
  esac
  if [ ! -f "$GATE_SECRET_FILE" ]; then
    _tmp_secret="$GATE_SECRET_FILE.tmp.$$"
    ( umask 077; head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$_tmp_secret" ) \
      || gate_fail "failed to generate forwarding secret" 1
    chmod 600 "$_tmp_secret" 2>/dev/null || true
    mv -- "$_tmp_secret" "$GATE_SECRET_FILE" || gate_fail "failed to install forwarding secret at $GATE_SECRET_FILE" 1
    gate_log "generated forwarding secret at $GATE_SECRET_FILE (mode 600)"
  fi
  _secret_len=$(tr -d '\r\n' < "$GATE_SECRET_FILE" | wc -c | tr -d ' ') || _secret_len=0
  case "$_secret_len" in ''|*[!0-9]*) _secret_len=0 ;; esac
  if [ "$_secret_len" -lt 16 ]; then
    gate_fail "forwarding secret at $GATE_SECRET_FILE is too short (<16 bytes); regenerate it (openssl rand -hex 24)"
  fi
  if grep -q '__SET_ON_DEPLOY__' "$GATE_SECRET_FILE" 2>/dev/null; then
    gate_fail "forwarding secret at $GATE_SECRET_FILE is still the __SET_ON_DEPLOY__ placeholder"
  fi
  chmod 600 "$GATE_SECRET_FILE" 2>/dev/null \
    || echo "[beichenmc-launch] edge gate: WARNING could not chmod 600 $GATE_SECRET_FILE; ensure it is owner-only readable" >&2

  # The proxy resolves paths relative to its TOML, the backend relative
  # to the launch directory. Pass one absolute path to both.
  case "$GATE_SECRET_FILE" in /*) ;; *) GATE_SECRET_FILE="$PWD/$GATE_SECRET_FILE" ;; esac
  export BEICHEN_REQUIRED_GATE_SECRET="$GATE_SECRET_FILE" BEICHEN_GATE_BACKEND_ADDR="$GATE_BACKEND_ADDR"

  # Proxy config: generated once by the proxy's own gate generator, then always
  # validated through the same fail-closed path as a normal startup.
  case "$PROXY_CONFIG" in
    */*) mkdir -p -- "$(dirname -- "$PROXY_CONFIG")" || gate_fail "cannot create directory for $PROXY_CONFIG" 1 ;;
  esac
  if [ ! -f "$PROXY_CONFIG" ]; then
    gate_log "generating edge-gate proxy config at $PROXY_CONFIG"
    BEICHEN_GATE_BIND="$GATE_BIND" BEICHEN_GATE_BACKEND_ADDR="$GATE_BACKEND_ADDR" \
    BEICHEN_GATE_BACKEND_NAME="$GATE_BACKEND_NAME" BEICHEN_GATE_SECRET_FILE="$GATE_SECRET_FILE" \
      "$PROXY_BIN" --generate-gate-config "$PROXY_CONFIG" >/dev/null \
      || gate_fail "beichenmc-proxy --generate-gate-config failed for $PROXY_CONFIG" 1
  fi
  if ! grep -Eq '^[[:space:]]*standalone-gate[[:space:]]*=[[:space:]]*true' "$PROXY_CONFIG"; then
    gate_fail "$PROXY_CONFIG does not set [limbo] standalone-gate = true; refusing to run the edge gate on a non-gate proxy config (no silent downgrade)"
  fi
  "$PROXY_BIN" --config "$PROXY_CONFIG" --check-config >/dev/null \
    || gate_fail "proxy config $PROXY_CONFIG failed --check-config validation; backend was not started (fix the config above and restart)"
  gate_log "proxy config validated: $PROXY_CONFIG"

  # Backend config must be gate-ready, or we refuse to start anything: loopback
  # bind on the gate port, online-mode=false (proxy owns Mojang auth), and
  # Velocity forwarding against the same secret file the proxy uses.
  BACKEND_CONFIG="${BEICHEN_GATE_BACKEND_CONFIG:-}"
  if [ -z "$BACKEND_CONFIG" ]; then
    for arg in "$@"; do
      case "$arg" in *.toml) BACKEND_CONFIG="$arg"; break ;; esac
    done
  fi
  [ -n "$BACKEND_CONFIG" ] || BACKEND_CONFIG="server.toml"
  _backend_dir=$(dirname -- "$BACKEND_CONFIG")
  gate_cfg_grep() {
    grep -Eq "$1" "$BACKEND_CONFIG" 2>/dev/null && return 0
    [ "$BACKEND_CONFIG" != "$_backend_dir/server.properties" ] && grep -Eq "$1" "$_backend_dir/server.properties" 2>/dev/null
  }
  if [ ! -f "$BACKEND_CONFIG" ] && [ ! -f "$_backend_dir/server.properties" ]; then
    gate_fail "backend config $BACKEND_CONFIG not found; create it with loopback bind, port $GATE_BACKEND_PORT, online-mode=false and velocity forwarding to $GATE_SECRET_FILE (see docs/hot-restart.md section 6)"
  fi
  _gate_errors=0
  gate_err() { echo "[beichenmc-launch] edge gate: $1" >&2; _gate_errors=1; }
  if ! gate_cfg_grep '^[[:space:]]*(bind|server-ip)[[:space:]]*=[[:space:]]*"?(\[::1\]|::1|127\.[0-9]+\.[0-9]+\.[0-9]+|localhost)"?'; then
    gate_err "backend must bind loopback only (bind = \"127.0.0.1\" in $BACKEND_CONFIG); a public bind would bypass the proxy entirely"
  fi
  if ! gate_cfg_grep "^[[:space:]]*(port|server-port)[[:space:]]*=[[:space:]]*\"?$GATE_BACKEND_PORT\"?"; then
    gate_err "backend port must be $GATE_BACKEND_PORT to match BEICHEN_GATE_BACKEND_ADDR=$GATE_BACKEND_ADDR"
  fi
  if gate_cfg_grep '^[[:space:]]*online-mode[[:space:]]*=[[:space:]]*"?true'; then
    gate_err "online-mode must be false behind the gate (the proxy owns Mojang auth; online-mode=true + Velocity forwarding is refused by the backend)"
  elif ! gate_cfg_grep '^[[:space:]]*online-mode[[:space:]]*=[[:space:]]*"?false'; then
    gate_err "online-mode = false is required in $BACKEND_CONFIG behind the edge gate"
  fi
  _vel_secret=$(sed -n 's/.*velocity_secret_file[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$BACKEND_CONFIG" 2>/dev/null | head -n 1)
  if [ -z "$_vel_secret" ] && [ -f "$_backend_dir/server.properties" ]; then
    _vel_secret=$(sed -n 's/.*velocity_secret_file[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$_backend_dir/server.properties" 2>/dev/null | head -n 1)
  fi
  gate_canon() {
    _cd=$(dirname -- "$1"); _cb=$(basename -- "$1")
    if [ -d "$_cd" ]; then _cd=$(CDPATH= cd -- "$_cd" 2>/dev/null && pwd); fi
    printf '%s/%s' "$_cd" "$_cb"
  }
  if [ -z "$_vel_secret" ]; then
    gate_err "backend must configure forwarding = { velocity_secret_file = \"$GATE_SECRET_FILE\" } matching the proxy secret file"
  else
    case "$_vel_secret" in
      /*) _vel_abs="$_vel_secret" ;;
      *) _vel_abs="$PWD/$_vel_secret" ;;
    esac
    if [ "$(gate_canon "$_vel_abs")" != "$(gate_canon "$GATE_SECRET_FILE")" ]; then
      gate_err "backend velocity_secret_file does not resolve to the gate secret file $GATE_SECRET_FILE"
    fi
  fi
  if ! gate_cfg_grep 'trusted_proxies'; then
    echo "[beichenmc-launch] edge gate: WARNING backend forwarding has no trusted_proxies allowlist; the loopback bind still restricts sources to this host, but trusted_proxies = [\"127.0.0.1\"] is recommended" >&2
  fi
  if [ "$_gate_errors" != 0 ]; then
    gate_fail "backend config $BACKEND_CONFIG is not gate-ready (see above); refusing to start (no silent downgrade)"
  fi
  gate_log "backend config validated: $BACKEND_CONFIG (loopback $GATE_BACKEND_ADDR, velocity forwarding)"

  # Parent lifecycle: spawn both children, forward signals, respawn the backend
  # supervisor within a quick-crash budget (mirroring --supervise), and tear the
  # sibling down whenever either side stops for good.
  BACKEND_PID=""
  PROXY_PID=""
  SHUTTING_DOWN=0
  BACKEND_STARTED_AT=0
  GATE_QUICK_EXITS=0
  GATE_EXIT_CODE=0

  # Asynchronous POSIX shell commands otherwise inherit /dev/null.
  exec 3<&0
  gate_start_backend() {
    BACKEND_STARTED_AT=$(date +%s)
    if [ -n "$BACKEND_SUPERVISE_FLAG" ]; then
      "$BIN" "$BACKEND_SUPERVISE_FLAG" "$@" <&3 3<&- &
    else
      "$BIN" "$@" <&3 3<&- &
    fi
    BACKEND_PID=$!
    # A termination signal that landed between the spawn and the assignment
    # above saw an empty BACKEND_PID and could not stop this child; catch it
    # up now so the shutdown branch below waits on a TERMed backend.
    if [ "$SHUTTING_DOWN" = 1 ]; then kill -TERM "$BACKEND_PID" 2>/dev/null || true; fi
    gate_log "backend started pid=$BACKEND_PID bin=$BIN supervise=$GATE_ASSUME_SUPERVISE addr=$GATE_BACKEND_ADDR"
  }
  gate_start_proxy() {
    "$PROXY_BIN" --config "$PROXY_CONFIG" </dev/null 3<&- &
    PROXY_PID=$!
    if [ "$SHUTTING_DOWN" = 1 ]; then kill -TERM "$PROXY_PID" 2>/dev/null || true; fi
    gate_log "proxy started pid=$PROXY_PID bin=$PROXY_BIN bind=$GATE_BIND config=$PROXY_CONFIG"
  }
  # Every kill below is `|| true`: under `set -e` a kill that loses the race
  # against a sibling exiting on its own (ESRCH) must never abort the trap or
  # teardown path before the sibling has been waited for.
  gate_on_term() {
    if [ "$SHUTTING_DOWN" = 1 ]; then
      echo "[beichenmc-launch] edge gate: second termination signal; force-killing children" >&2
      if [ -n "$PROXY_PID" ]; then kill -KILL "$PROXY_PID" 2>/dev/null || true; fi
      if [ -n "$BACKEND_PID" ]; then kill -KILL "$BACKEND_PID" 2>/dev/null || true; fi
      return 0
    fi
    SHUTTING_DOWN=1
    echo "[beichenmc-launch] edge gate: termination signal; stopping proxy and backend" >&2
    if [ -n "$PROXY_PID" ]; then kill -TERM "$PROXY_PID" 2>/dev/null || true; fi
    if [ -n "$BACKEND_PID" ]; then kill -TERM "$BACKEND_PID" 2>/dev/null || true; fi
    return 0
  }
  gate_on_hup() {
    if [ -n "$PROXY_PID" ]; then kill -HUP "$PROXY_PID" 2>/dev/null || true; fi
    return 0
  }
  gate_on_usr2() {
    if [ "$GATE_ASSUME_SUPERVISE" = 1 ] && [ -n "$BACKEND_PID" ]; then
      kill -USR2 "$BACKEND_PID" 2>/dev/null || true
    else
      echo "[beichenmc-launch] edge gate: SIGUSR2 ignored (backend not running under --supervise)" >&2
    fi
    return 0
  }
  trap gate_on_term TERM INT
  trap gate_on_hup HUP
  trap gate_on_usr2 USR2

  gate_sleep() {
    _n="$1"
    while [ "$_n" -gt 0 ] && [ "$SHUTTING_DOWN" = 0 ]; do
      sleep 1 || true
      _n=$((_n - 1))
    done
  }
  # Reap one child, immune to trapped-signal interruption: when a trap runs
  # while `wait` is blocked, POSIX shells return from wait early (128+signo)
  # with the child still unreaped; a single wait would then clear the pid and
  # orphan a still-exiting sibling. Loop until the child is really gone (or
  # wait reports it is no longer ours, status 127 after a reap). The child's
  # exit status lands in GATE_WAIT_STATUS; always returns 0 so no caller under
  # `set -e` can abort mid-teardown before the sibling is reaped.
  GATE_WAIT_STATUS=0
  gate_wait_pid() {
    GATE_WAIT_STATUS=0
    [ -n "$1" ] || return 0
    _wait_pid="$1"
    _wait_status=0
    wait "$_wait_pid" 2>/dev/null || _wait_status=$?
    GATE_WAIT_STATUS="$_wait_status"
    while kill -0 "$_wait_pid" 2>/dev/null; do
      _prev_status="$GATE_WAIT_STATUS"
      _wait_status=0
      wait "$_wait_pid" 2>/dev/null || _wait_status=$?
      if [ "$_wait_status" = 127 ]; then
        # Already reaped (the interrupted wait, or the shell's job handling,
        # got it); a still-live pid here is an unrelated reuse we cannot wait
        # on. Keep the status that actually reaped the child.
        GATE_WAIT_STATUS="$_prev_status"
        break
      fi
      GATE_WAIT_STATUS="$_wait_status"
    done
    return 0
  }
  # TERM one sibling (tolerating that it may already have exited) and always
  # reap it before returning.
  gate_stop_pid() {
    [ -n "$1" ] || return 0
    kill -TERM "$1" 2>/dev/null || true
    gate_wait_pid "$1"
    return 0
  }
  gate_teardown_proxy() {
    GATE_EXIT_CODE="$1"
    if [ -n "$PROXY_PID" ]; then
      gate_stop_pid "$PROXY_PID"
      PROXY_PID=""
    fi
  }

  if [ "$SHUTTING_DOWN" = 0 ]; then gate_start_backend "$@"; fi
  if [ "$SHUTTING_DOWN" = 0 ]; then gate_start_proxy; fi

  while :; do
    if [ "$SHUTTING_DOWN" = 1 ]; then
      if [ -n "$BACKEND_PID" ]; then gate_wait_pid "$BACKEND_PID"; BACKEND_PID=""; fi
      if [ -n "$PROXY_PID" ]; then gate_wait_pid "$PROXY_PID"; PROXY_PID=""; fi
      GATE_EXIT_CODE=0
      break
    fi
    if [ -n "$PROXY_PID" ] && ! kill -0 "$PROXY_PID" 2>/dev/null; then
      gate_wait_pid "$PROXY_PID"
      GATE_EXIT_CODE="$GATE_WAIT_STATUS"
      PROXY_PID=""
      echo "[beichenmc-launch] edge gate: proxy exited status=$GATE_EXIT_CODE; stopping backend" >&2
      if [ -n "$BACKEND_PID" ]; then
        gate_stop_pid "$BACKEND_PID"
        BACKEND_PID=""
      fi
      if [ "$SHUTTING_DOWN" = 1 ]; then GATE_EXIT_CODE=0; fi
      break
    fi
    if [ -n "$BACKEND_PID" ] && ! kill -0 "$BACKEND_PID" 2>/dev/null; then
      gate_wait_pid "$BACKEND_PID"
      _backend_status="$GATE_WAIT_STATUS"
      BACKEND_PID=""
      if [ "$SHUTTING_DOWN" = 1 ]; then continue; fi
      _now=$(date +%s)
      _lived=$((_now - BACKEND_STARTED_AT))
      if [ "$_backend_status" = 0 ]; then
        echo "[beichenmc-launch] edge gate: backend stopped cleanly; stopping proxy" >&2
        gate_teardown_proxy 0
        break
      fi
      if [ "$GATE_RESPAWN" = 0 ]; then
        echo "[beichenmc-launch] edge gate: backend exited status=$_backend_status; respawn disabled, stopping proxy" >&2
        gate_teardown_proxy "$_backend_status"
        break
      fi
      if [ "$_lived" -lt "$GATE_STABLE_SECS" ]; then
        GATE_QUICK_EXITS=$((GATE_QUICK_EXITS + 1))
      else
        GATE_QUICK_EXITS=1
      fi
      if [ "$GATE_QUICK_EXITS" -gt "$GATE_MAX_QUICK" ]; then
        echo "[beichenmc-launch] edge gate: backend crash-loop budget exhausted (status=$_backend_status after ${_lived}s, quick exits $GATE_QUICK_EXITS/$GATE_MAX_QUICK); stopping proxy" >&2
        gate_teardown_proxy "$_backend_status"
        break
      fi
      _delay=1; _i=1
      while [ "$_i" -lt "$GATE_QUICK_EXITS" ] && [ "$_delay" -lt 30 ]; do _delay=$((_delay * 2)); _i=$((_i + 1)); done
      echo "[beichenmc-launch] edge gate: backend exited status=$_backend_status after ${_lived}s; restarting in ${_delay}s (quick exits $GATE_QUICK_EXITS/$GATE_MAX_QUICK); proxy listener stays up, players wait in Restart-Limbo" >&2
      gate_sleep "$_delay"
      if [ "$SHUTTING_DOWN" = 0 ]; then gate_start_backend "$@"; fi
      continue
    fi
    sleep 1 || true
  done
  gate_log "edge gate exiting status=$GATE_EXIT_CODE"
  exit "$GATE_EXIT_CODE"
fi

if [ "$DRY_RUN" = 1 ]; then
  if [ -n "$SUPERVISE_FLAG" ]; then
    echo "exec $BIN $SUPERVISE_FLAG $*"
  else
    echo "exec $BIN $*"
  fi
  exit 0
fi

if [ "${BEICHEN_LAUNCH_QUIET:-0}" != 1 ]; then
  if [ -n "$SUPERVISE_FLAG" ]; then
    echo "[beichenmc-launch] arch=$ARCH tier=$TIER bin=$BIN mode=supervise" >&2
  else
    echo "[beichenmc-launch] arch=$ARCH tier=$TIER bin=$BIN" >&2
  fi
fi

if [ -n "$SUPERVISE_FLAG" ]; then
  exec "$BIN" "$SUPERVISE_FLAG" "$@"
fi

exec "$BIN" "$@"
