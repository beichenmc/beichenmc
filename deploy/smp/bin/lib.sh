#!/usr/bin/env bash
# lib.sh — shared helpers for BeichenMC SMP ops (snapshot / restore / canary).
# Sourced, not executed. Fail-closed: every check dies nonzero with a reason.
set -u
umask 027

log() { printf '%s [beichen-smp] %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >&2; }
die() { log "FATAL: $*"; exit 1; }

# --- config ---------------------------------------------------------------
# Environment wins over SMP_ENV_FILE (default /etc/beichen-smp/smp.env).
# Preset env vars are captured, the file is sourced, presets re-applied.
_CFG_KEYS="SMP_SOURCE_DIR SMP_SNAPSHOT_DIR SMP_RETENTION_KEEP SMP_QUIESCE_MODE \
SMP_ATTEST_QUIESCED SMP_PRE_SNAPSHOT_HOOK SMP_EXCLUDES_FILE \
CANARY_RUNTIME CANARY_IMAGE VANILLA_JAR VANILLA_JAR_SHA256 CANARY_WORK_BASE \
CANARY_TIMEOUT_SEC CANARY_MEMORY CANARY_CPUS CANARY_JAVA_OPTS \
CANARY_LOG_ALLOWLIST"
load_config() {
  local k saved=""
  for k in $_CFG_KEYS; do
    if [ -n "${!k:-}" ]; then eval "__preset_$k=\${$k}"; saved="$saved $k"; fi
  done
  local f="${SMP_ENV_FILE:-/etc/beichen-smp/smp.env}"
  if [ -f "$f" ] && [ -r "$f" ]; then
    set -a
    # shellcheck source=/dev/null
    . "$f" || die "cannot load config: $f"
    set +a
  fi
  for k in $saved; do eval "$k=\${__preset_$k}"; done

  : "${SMP_SOURCE_DIR:=/srv/beichen-smp/live}"
  : "${SMP_SNAPSHOT_DIR:=/srv/beichen-smp/snapshots}"
  : "${SMP_RETENTION_KEEP:=72}"
  : "${SMP_QUIESCE_MODE:=attest}"
  : "${SMP_EXCLUDES_FILE:=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/config/excludes.txt}"
  : "${CANARY_RUNTIME:=podman}"
  : "${CANARY_TIMEOUT_SEC:=600}"
  : "${CANARY_MEMORY:=2g}"
  : "${CANARY_CPUS:=2}"
  : "${CANARY_JAVA_OPTS:=-Xmx1536M}"
}

require_cmd() { command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"; }

# --- paths ------------------------------------------------------------------
STAMP_RE='^[0-9]{8}T[0-9]{6}Z$'
is_stamp() { printf '%s' "$1" | grep -Eq "$STAMP_RE"; }

# Canonical absolute path without requiring the target to exist.
abs_path() {
  local p="$1" dir base
  dir="$(dirname -- "$p")"; base="$(basename -- "$p")"
  [ -d "$dir" ] || die "parent directory does not exist: $dir"
  printf '%s/%s' "$(CDPATH='' cd -- "$dir" && pwd -P)" "$base"
}

# Is $1 equal to or inside $2? (both absolute)
inside_or_eq() {
  case "$1" in "$2"|"$2"/*) return 0;; *) return 1;; esac
}

newest_complete_stamp() {
  local d s best=""
  [ -d "$SMP_SNAPSHOT_DIR" ] || return 1
  for d in "$SMP_SNAPSHOT_DIR"/*/; do
    [ -d "$d" ] || continue
    s="$(basename -- "$d")"
    is_stamp "$s" || continue
    [ -f "$SMP_SNAPSHOT_DIR/$s.complete" ] || continue
    if [ -z "$best" ] || [[ "$s" > "$best" ]]; then best="$s"; fi
  done
  [ -n "$best" ] || return 1
  printf '%s' "$best"
}

# All complete stamps, oldest first.
complete_stamps_oldest_first() {
  local d s
  [ -d "$SMP_SNAPSHOT_DIR" ] || return 0
  for d in "$SMP_SNAPSHOT_DIR"/*/; do
    [ -d "$d" ] || continue
    s="$(basename -- "$d")"
    is_stamp "$s" || continue
    [ -f "$SMP_SNAPSHOT_DIR/$s.complete" ] || continue
    printf '%s\n' "$s"
  done | sort
}

# --- integrity ---------------------------------------------------------------
# Verify a completed snapshot against its <stamp>.sha256 manifest.
# $1 = snapshot stamp. Dies on any problem.
verify_snapshot() {
  local stamp="$1" dir="$SMP_SNAPSHOT_DIR/$1"
  is_stamp "$stamp" || die "not a snapshot stamp: $stamp"
  [ -d "$dir" ] || die "snapshot directory missing: $dir"
  [ -f "$SMP_SNAPSHOT_DIR/$stamp.complete" ] || \
    die "snapshot is INCOMPLETE (no .complete marker): $stamp"
  [ -f "$SMP_SNAPSHOT_DIR/$stamp.sha256" ] || \
    die "snapshot manifest missing: $stamp.sha256"
  verify_tree "$dir" "$SMP_SNAPSHOT_DIR/$stamp.sha256"
}

# Recompute the sorted file list too: sha256sum --check alone ignores additions.
manifest() (
  set -o pipefail
  CDPATH='' cd -- "$1" && find . -type f -print0 \
    | LC_ALL=C sort -z | xargs -0 -r sha256sum --
)

verify_tree() {
  ( set -o pipefail; manifest "$1" | cmp -s -- "$2" - ) \
    || die "manifest verification FAILED: $1"
}

write_manifest() { # $1 = dir, $2 = manifest path (outside the dir)
  local dir="$1" out="$2" tmp="$2.tmp.$$"
  manifest "$dir" > "$tmp" \
    || die "manifest generation failed in $dir"
  [ -s "$tmp" ] || die "manifest would be empty for $dir (empty snapshot?)"
  mv -- "$tmp" "$out" || die "cannot publish manifest: $out"
}

fsync_path() { # best-effort durability for files/dirs on filesystems w/o sync cmd
  if command -v sync >/dev/null 2>&1; then sync -- "$@" 2>/dev/null || sync; fi
}

acquire_lock() { # $1 = lockdir path; atomic mkdir lock, fail-closed on contention
  local lock="$1"
  mkdir -- "$lock" 2>/dev/null || \
    die "another run holds the lock ($lock); refusing to race. If stale, remove it manually after confirming no run is active."
  LOCKDIR_HELD="$lock"
}
release_lock() {
  if [ -n "${LOCKDIR_HELD:-}" ]; then
    rmdir -- "$LOCKDIR_HELD" || log "WARNING: could not release lock $LOCKDIR_HELD"
  fi
  LOCKDIR_HELD=""
}
