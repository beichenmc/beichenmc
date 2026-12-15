#!/usr/bin/env bash
# restore-snapshot.sh — restore a COMPLETE snapshot to a NEW path only.
#
#   restore-snapshot.sh [--verify-only] <stamp|snapshot-dir> <new-dest-dir>
#
# Fail-closed rules:
#   * destination must not exist at all (never overwrites, never merges,
#     never touches the live dir or the snapshot store);
#   * snapshot must be complete (.complete marker) and pass SHA-256 manifest
#     verification before anything is copied;
#   * the copy is a real copy (no --link-dest): restored files never share
#     inodes with the snapshot, so later writes cannot corrupt the snapshot;
#   * a provenance file (.beichen-smp-restore.txt) is written into the copy.
# This script never swaps the restored tree into the live path and never
# stops/starts the server — pointing the service at the new path is a
# separate, deliberate operator action.
set -u
# shellcheck disable=SC1091
. "$(dirname "$0")/lib.sh"
load_config
require_cmd rsync; require_cmd sha256sum

VERIFY_ONLY=0
if [ "${1:-}" = "--verify-only" ]; then VERIFY_ONLY=1; shift; fi
[ "$#" -ge 1 ] || die "usage: restore-snapshot.sh [--verify-only] <stamp|snapshot-dir> [new-dest-dir]"
SRC_ARG="$1"; DEST_ARG="${2:-}"
if [ "$VERIFY_ONLY" -eq 0 ] && [ -z "$DEST_ARG" ]; then
  die "usage: restore-snapshot.sh <stamp|snapshot-dir> <new-dest-dir> (destination is required and must be a NEW path)"
fi
if [ "$VERIFY_ONLY" -eq 1 ] && [ -n "$DEST_ARG" ]; then
  die "--verify-only takes no destination"
fi

mkdir -p -- "$SMP_SNAPSHOT_DIR" 2>/dev/null || true

# Resolve stamp from a stamp name or a snapshot directory path.
STAMP=""
if is_stamp "$SRC_ARG"; then
  STAMP="$SRC_ARG"
elif [ -d "$SRC_ARG" ]; then
  CAND="$(basename -- "$SRC_ARG")"
  is_stamp "$CAND" || die "snapshot dir basename is not a stamp: $SRC_ARG"
  [ "$(abs_path "$SRC_ARG")" = "$(abs_path "$SMP_SNAPSHOT_DIR/$CAND")" ] \
    || die "snapshot dir is not inside the snapshot store ($SMP_SNAPSHOT_DIR): $SRC_ARG"
  STAMP="$CAND"
else
  die "expected a snapshot stamp or snapshot dir, got: $SRC_ARG"
fi

verify_snapshot "$STAMP"
SNAP_DIR="$SMP_SNAPSHOT_DIR/$STAMP"
log "verified snapshot $STAMP against manifest"

if [ "$VERIFY_ONLY" -eq 1 ]; then
  log "verify-only OK: $STAMP"
  exit 0
fi

# Destination must be brand new and must not alias live/snapshot trees.
[ ! -e "$DEST_ARG" ] || die "destination already exists, refusing: $DEST_ARG (restore targets must be NEW paths; choose a fresh path)"
DEST_ABS="$(abs_path "$DEST_ARG")"
SRC_LIVE_ABS="$(abs_path "$SMP_SOURCE_DIR")"
SNAP_ABS="$(abs_path "$SMP_SNAPSHOT_DIR")"
inside_or_eq "$DEST_ABS" "$SRC_LIVE_ABS" && die "destination is inside/equal to the live dir; refusing: $DEST_ABS"
inside_or_eq "$SRC_LIVE_ABS" "$DEST_ABS" && die "destination would contain the live dir; refusing: $DEST_ABS"
inside_or_eq "$DEST_ABS" "$SNAP_ABS" && die "destination is inside/equal to the snapshot store; refusing: $DEST_ABS"
inside_or_eq "$SNAP_ABS" "$DEST_ABS" && die "destination would contain the snapshot store; refusing: $DEST_ABS"

mkdir -- "$DEST_ABS" || die "cannot create new destination: $DEST_ABS"
# Real copy: deliberately no --link-dest, so no shared inodes with the snapshot.
rsync -aH --numeric-ids -- "$SNAP_DIR/" "$DEST_ABS/" \
  || die "restore copy failed (partial tree left at $DEST_ABS for inspection; live dir untouched)"
# Compare with the original manifest before adding restore-only metadata.
verify_tree "$DEST_ABS" "$SMP_SNAPSHOT_DIR/$STAMP.sha256"

{
  printf 'restored_from_stamp=%s\n' "$STAMP"
  printf 'restored_utc=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  printf 'snapshot_complete_marker=%s.complete\n' "$STAMP"
} > "$DEST_ABS/.beichen-smp-restore.txt" || die "cannot write restore provenance"
fsync_path "$DEST_ABS"
log "restore OK: $STAMP -> $DEST_ABS (verified; live dir untouched — repoint the service deliberately to adopt)"
