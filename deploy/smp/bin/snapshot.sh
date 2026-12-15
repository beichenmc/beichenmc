#!/usr/bin/env bash
# snapshot.sh — hourly, fail-closed, consistent BeichenMC SMP snapshot.
#
# Consistency modes (SMP_QUIESCE_MODE):
#   attest  Operator attests that the source is stable throughout the copy.
#           The scheduled service additionally requires a per-run check.
#   btrfs   Takes a read-only btrfs subvolume snapshot of SMP_SOURCE_DIR
#           (which must be a btrfs subvolume) and rsyncs from that atomic
#           image. Strongly consistent; needs privileges for btrfs.
#   (A read-only ZFS/LVM snapshot bind/mount presented at SMP_SOURCE_DIR is
#    covered by mode=attest with SMP_ATTEST_QUIESCED=1 set by the hook that
#    creates the mount.)
#
# Copy-on-write: rsync --link-dest=<previous complete snapshot> hardlinks
# unchanged files, so each hourly snapshot stores only changed files.
# The snapshot becomes visible atomically: staging dir -> manifest ->
# .complete marker -> rename. Incomplete dirs are never used by restore/canary.
set -u
cd "$(dirname "$0")/.." 2>/dev/null || true
# shellcheck disable=SC1091
. "$(dirname "$0")/lib.sh"
load_config

require_cmd rsync; require_cmd sha256sum; require_cmd find; require_cmd sort; require_cmd xargs

trap release_lock EXIT INT TERM

[ -d "$SMP_SOURCE_DIR" ] || die "source dir does not exist: $SMP_SOURCE_DIR"
[ -n "$(ls -A -- "$SMP_SOURCE_DIR" 2>/dev/null)" ] || die "source dir is empty: $SMP_SOURCE_DIR"
case "$SMP_RETENTION_KEEP" in (*[!0-9]*|'') die "SMP_RETENTION_KEEP must be a positive integer, got: $SMP_RETENTION_KEEP";; esac
[ "$SMP_RETENTION_KEEP" -ge 1 ] || die "SMP_RETENTION_KEEP must be >= 1"
[ -f "$SMP_EXCLUDES_FILE" ] || die "excludes file missing: $SMP_EXCLUDES_FILE"

SRC_ABS="$(abs_path "$SMP_SOURCE_DIR")"
mkdir -p -- "$SMP_SNAPSHOT_DIR" || die "cannot create snapshot dir: $SMP_SNAPSHOT_DIR"
SNAP_ABS="$(abs_path "$SMP_SNAPSHOT_DIR")"
inside_or_eq "$SNAP_ABS" "$SRC_ABS" && die "snapshot dir must not be inside the live source dir"
inside_or_eq "$SRC_ABS" "$SNAP_ABS" && die "live source dir must not be inside the snapshot dir"

acquire_lock "$SNAP_ABS/.snapshot.lock"

STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
is_stamp "$STAMP" || die "internal: bad stamp $STAMP"
if [ -e "$SNAP_ABS/$STAMP" ] || [ -e "$SNAP_ABS/$STAMP.complete" ]; then
  die "snapshot stamp collision: $STAMP (clock skew? wait a second and retry)"
fi

PREV_STAMP="$(newest_complete_stamp || true)"

# --- quiesce ---------------------------------------------------------------
SRC_READ="$SRC_ABS"
BTRFS_SNAP=""
cleanup_btrfs() {
  if [ -n "$BTRFS_SNAP" ] && [ -e "$BTRFS_SNAP" ]; then
    btrfs property set -ts "$BTRFS_SNAP" ro false >/dev/null 2>&1 || true
    btrfs subvolume delete "$BTRFS_SNAP" >/dev/null 2>&1 \
      || log "WARNING: could not delete btrfs snapshot $BTRFS_SNAP (manual cleanup needed)"
  fi
}
trap 'cleanup_btrfs; release_lock' EXIT INT TERM

case "$SMP_QUIESCE_MODE" in
  attest)
    [ "${SMP_ATTEST_QUIESCED:-}" = "1" ] || die \
      "SMP_QUIESCE_MODE=attest requires SMP_ATTEST_QUIESCED=1 (set by the quiesce hook after flushing/stopping the server). Refusing an inconsistent snapshot."
    if [ -n "${SMP_PRE_SNAPSHOT_HOOK:-}" ]; then
      log "running pre-snapshot quiescence check"
      bash -c "$SMP_PRE_SNAPSHOT_HOOK" || die "pre-snapshot hook failed; refusing snapshot"
    fi
    ;;
  btrfs)
    require_cmd btrfs
    btrfs subvolume show "$SRC_ABS" >/dev/null 2>&1 \
      || die "SMP_QUIESCE_MODE=btrfs but $SRC_ABS is not a btrfs subvolume"
    BTRFS_SNAP="$SNAP_ABS/.btrfs-src-$STAMP"
    btrfs subvolume snapshot -r -- "$SRC_ABS" "$BTRFS_SNAP" >/dev/null \
      || die "btrfs snapshot failed for $SRC_ABS"
    SRC_READ="$BTRFS_SNAP"
    ;;
  *) die "unknown SMP_QUIESCE_MODE: $SMP_QUIESCE_MODE (expected attest|btrfs)" ;;
esac

# --- rsync into staging ------------------------------------------------------
STAGE="$SNAP_ABS/.stage.$STAMP.$$"
mkdir -p -- "$STAGE" || die "cannot create staging dir: $STAGE"

# -c/--checksum: --link-dest matching must verify content, never trust
# size+mtime quick-check (a same-size edit inside one mtime tick would
# otherwise silently hardlink stale bytes into the new snapshot).
RSYNC_ARGS=(-aHc --numeric-ids --one-file-system --delete
  --exclude=/.beichen-smp-complete.txt --exclude=/.beichen-smp-restore.txt
  --exclude-from="$SMP_EXCLUDES_FILE" --protect-args)
if [ -n "$PREV_STAMP" ]; then
  RSYNC_ARGS+=("--link-dest=$SNAP_ABS/$PREV_STAMP")
fi
log "snapshotting $SRC_READ -> $STAMP (link-dest: ${PREV_STAMP:-none}, mode: $SMP_QUIESCE_MODE)"
rsync "${RSYNC_ARGS[@]}" -- "$SRC_READ/" "$STAGE/" \
  || die "rsync failed; staging dir left for inspection: $STAGE"

# A snapshot taken from a live-but-quiesced tree must at least contain a world.
find "$STAGE" -maxdepth 2 -name 'level.dat' -type f -print -quit | grep -q . \
  || die "staging snapshot has no level.dat within depth 2; refusing (wrong source layout?). Staging left: $STAGE"

# --- manifest + complete marker + atomic publish -----------------------------
{
  printf 'stamp=%s\n' "$STAMP"
  printf 'created_utc=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  printf 'source=%s\n' "$SRC_ABS"
  printf 'mode=%s\n' "$SMP_QUIESCE_MODE"
  printf 'link_dest=%s\n' "${PREV_STAMP:-none}"
} > "$STAGE/.beichen-smp-complete.txt" || die "cannot write snapshot provenance"
write_manifest "$STAGE" "$SNAP_ABS/$STAMP.sha256"
mv -- "$STAGE" "$SNAP_ABS/$STAMP" || die "atomic publish rename failed"
printf '%s\n' "$STAMP" > "$SNAP_ABS/$STAMP.complete.tmp.$$"
mv -- "$SNAP_ABS/$STAMP.complete.tmp.$$" "$SNAP_ABS/$STAMP.complete" \
  || die "writing .complete marker failed (snapshot dir exists but is unmarked/incomplete)"
fsync_path "$SNAP_ABS/$STAMP" "$SNAP_ABS/$STAMP.complete" "$SNAP_ABS"
log "snapshot complete: $STAMP"

cleanup_btrfs; BTRFS_SNAP=""

# --- retention (never the newest; only complete, stamp-shaped dirs) ----------
TOTAL=0
for s in $(complete_stamps_oldest_first); do TOTAL=$((TOTAL+1)); done
PRUNE_FAILED=0
if [ "$TOTAL" -gt "$SMP_RETENTION_KEEP" ]; then
  DELETE_N=$((TOTAL - SMP_RETENTION_KEEP))
  for s in $(complete_stamps_oldest_first); do
    [ "$DELETE_N" -gt 0 ] || break
    [ "$s" = "$STAMP" ] && continue
    is_stamp "$s" || continue
    rm -rf -- "${SNAP_ABS:?}/${s:?}" || PRUNE_FAILED=1
    rm -f -- "$SNAP_ABS/$s.complete" "$SNAP_ABS/$s.sha256" || PRUNE_FAILED=1
    log "pruned old snapshot $s"
    DELETE_N=$((DELETE_N-1))
  done
fi
fsync_path "$SNAP_ABS"
[ "$PRUNE_FAILED" -eq 0 ] || die "snapshot $STAMP is complete and valid, but retention prune failed (disk full?); investigate before next run"
release_lock
trap - EXIT INT TERM
log "done: $STAMP"
