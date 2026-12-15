#!/usr/bin/env bash
# canary.sh — daily isolated-container Vanilla 26.4 boot canary.
#
#   canary.sh [--dry-run] [stamp]
#
# Boots the newest COMPLETE snapshot (or $1) in a throwaway copy under
# CANARY_WORK_BASE, inside a pinned container with NO network
# (--network none, no published ports), read-only rootfs, dropped caps.
# Fails (nonzero) on: incomplete/corrupt snapshot, unpinned or mismatched
# Vanilla jar / container image, missing operator EULA acceptance, boot
# timeout, no "Done (...)" marker, or any warning/error in the boot log
# (see check-boot-log.sh).
#
# EULA: this script NEVER creates or edits eula.txt. The snapshot must
# already contain `eula=true`, placed there by the operator accepting the
# Minecraft EULA interactively in the live dir. Absent/false => fail closed.
# Nothing is downloaded: jar and image must already exist locally, pinned
# by SHA-256 (jar file) and digest (@sha256: image reference).
#
# --dry-run performs every local validation and prints the exact container
# argv, then exits without starting a container.
set -u
# shellcheck disable=SC1091
. "$(dirname "$0")/lib.sh"
load_config

DRY_RUN=0
SNAP_ARG=""
for a in "$@"; do
  case "$a" in
    --dry-run) DRY_RUN=1 ;;
    *) [ -z "$SNAP_ARG" ] || die "unexpected argument: $a"; SNAP_ARG="$a" ;;
  esac
done

require_cmd rsync; require_cmd sha256sum; require_cmd grep

# --- pinned inputs (fail closed on placeholders / missing pins) -------------
[ -n "${VANILLA_JAR:-}" ] || die "VANILLA_JAR is unset; set it in the env file to the operator-provided Vanilla 26.4 server.jar path"
[ -f "$VANILLA_JAR" ] || die "VANILLA_JAR not found: $VANILLA_JAR (no downloads are performed)"
case "${VANILLA_JAR_SHA256:-}" in
  *[!0-9a-f]*|'') die "VANILLA_JAR_SHA256 must be the 64-hex SHA-256 pin of the Vanilla 26.4 jar (currently missing/placeholder)" ;;
esac
[ "${#VANILLA_JAR_SHA256}" -eq 64 ] || die "VANILLA_JAR_SHA256 must be 64 hex chars"
printf '%s  %s\n' "$VANILLA_JAR_SHA256" "$VANILLA_JAR" | sha256sum --check --quiet - \
  || die "Vanilla jar SHA-256 mismatch against pin: $VANILLA_JAR"

case "${CANARY_IMAGE:-}" in
  *@sha256:*[!0-9a-f]*|''|*@sha256:) die "CANARY_IMAGE must be a pinned Java 25 image (name@sha256:<64-hex>)" ;;
esac
DIGEST="${CANARY_IMAGE##*@sha256:}"
[ "${#DIGEST}" -eq 64 ] || die "CANARY_IMAGE digest must be 64 hex chars: $CANARY_IMAGE"
case "$CANARY_IMAGE" in *__SET_ON_DEPLOY__*) die "CANARY_IMAGE still contains the __SET_ON_DEPLOY__ placeholder" ;; esac

case "$CANARY_RUNTIME" in podman|docker) ;; *) die "CANARY_RUNTIME must be podman|docker, got: $CANARY_RUNTIME" ;; esac
[ -n "${CANARY_WORK_BASE:-}" ] || die "CANARY_WORK_BASE is unset (directory for throwaway canary copies)"
[ -d "$CANARY_WORK_BASE" ] || die "CANARY_WORK_BASE does not exist: $CANARY_WORK_BASE"
case "$CANARY_TIMEOUT_SEC" in (*[!0-9]*|'') die "CANARY_TIMEOUT_SEC must be a positive integer" ;; esac

# --- pick + verify a completed snapshot --------------------------------------
mkdir -p -- "$SMP_SNAPSHOT_DIR" 2>/dev/null || true
if [ -n "$SNAP_ARG" ]; then
  if is_stamp "$SNAP_ARG"; then STAMP="$SNAP_ARG";
  elif [ -d "$SNAP_ARG" ]; then
    STAMP="$(basename -- "$SNAP_ARG")"; is_stamp "$STAMP" || die "not a snapshot dir: $SNAP_ARG"
  else die "expected a snapshot stamp or dir, got: $SNAP_ARG"; fi
else
  STAMP="$(newest_complete_stamp || true)"
  [ -n "$STAMP" ] || die "no COMPLETE snapshot found in $SMP_SNAPSHOT_DIR; run snapshot.sh first"
fi
verify_snapshot "$STAMP"
SNAP_DIR="$SMP_SNAPSHOT_DIR/$STAMP"
log "canary target snapshot: $STAMP"

# --- EULA: operator-accepted in the live dir, inherited; never auto-accepted
if ! grep -Eq '^[[:space:]]*eula=true[[:space:]]*$' "$SNAP_DIR/eula.txt" 2>/dev/null; then
  die "snapshot has no operator-accepted eula.txt (eula=true). This script never auto-accepts the Minecraft EULA: an operator must accept it interactively in the live dir first, then re-snapshot."
fi

# --- build the isolated container argv ---------------------------------------
WORK_ABS="$(abs_path "$CANARY_WORK_BASE")"
RUN_ID="$(date -u +%Y%m%dT%H%M%SZ)-$$"
CONTAINER_NAME="beichen-smp-canary-$RUN_ID"
CANARY_DIR="$WORK_ABS/run-$RUN_ID"
JAR_ABS="$(abs_path "$VANILLA_JAR")"

read -r -a JAVA_OPTS_ARR <<< "$CANARY_JAVA_OPTS"
CONTAINER_CMD=("$CANARY_RUNTIME" run --pull=never --detach --name "$CONTAINER_NAME"
  --network none
  --read-only
  --cap-drop ALL
  --security-opt no-new-privileges
  --memory "$CANARY_MEMORY" --cpus "$CANARY_CPUS" --pids-limit 256
  --tmpfs "/tmp:rw,noexec,nosuid,size=256m"
  --env JAVA_TOOL_OPTIONS=
  --volume "$JAR_ABS:/opt/vanilla/server.jar:ro"
  --volume "$CANARY_DIR:/work"
  --workdir /work
  "$CANARY_IMAGE" java "${JAVA_OPTS_ARR[@]}" -jar /opt/vanilla/server.jar nogui)

if [ "$DRY_RUN" -eq 1 ]; then
  printf 'DRY-RUN container argv:'
  printf ' %q' "${CONTAINER_CMD[@]}"
  printf '\nDRY-RUN snapshot=%s work=%s\n' "$STAMP" "$CANARY_DIR"
  log "dry-run OK (no container started)"
  exit 0
fi

require_cmd "$CANARY_RUNTIME"

# --- throwaway copy (snapshot itself is never mounted writable) --------------
mkdir -- "$CANARY_DIR" || die "cannot create unique canary work dir: $CANARY_DIR"
cleanup() {
  "$CANARY_RUNTIME" rm -f -- "$CONTAINER_NAME" >/dev/null 2>&1 || true
  rm -rf -- "$CANARY_DIR"
}
trap cleanup EXIT INT TERM

rsync -aH --numeric-ids -- "$SNAP_DIR/" "$CANARY_DIR/" \
  || die "copying snapshot into canary work dir failed"
BOOT_LOG="$CANARY_DIR/boot.log"
: > "$BOOT_LOG"

log "starting canary container $CONTAINER_NAME (network: none, image: $CANARY_IMAGE)"
"${CONTAINER_CMD[@]}" >/dev/null || die "container start failed"

# Poll the container log for the Done marker until timeout or early exit.
DEADLINE=$(( $(date +%s) + CANARY_TIMEOUT_SEC ))
DONE_SEEN=0; EXITED_EARLY=0
while [ "$(date +%s)" -lt "$DEADLINE" ]; do
  "$CANARY_RUNTIME" logs "$CONTAINER_NAME" > "$BOOT_LOG.tmp" 2>/dev/null || true
  if grep -Eq 'Done \([^)]*\)!' "$BOOT_LOG.tmp"; then DONE_SEEN=1; fi
  if [ "$DONE_SEEN" -eq 1 ]; then break; fi
  if ! "$CANARY_RUNTIME" ps --format '{{.Names}}' 2>/dev/null | grep -qx "$CONTAINER_NAME"; then
    EXITED_EARLY=1; break
  fi
  sleep 5
done
"$CANARY_RUNTIME" logs "$CONTAINER_NAME" > "$BOOT_LOG" 2>/dev/null || true
rm -f -- "$BOOT_LOG.tmp"

if [ "$DONE_SEEN" -ne 1 ]; then
  "$CANARY_RUNTIME" stop --time 10 "$CONTAINER_NAME" >/dev/null 2>&1 || true
  if [ "$EXITED_EARLY" -eq 1 ]; then
    log "canary container exited before 'Done'; boot log tail:"
  else
    log "canary boot TIMED OUT after ${CANARY_TIMEOUT_SEC}s; boot log tail:"
  fi
  tail -n 50 "$BOOT_LOG" >&2 || true
  die "canary FAILED for snapshot $STAMP (no Done marker)"
fi

# Clean shutdown via SIGTERM to the container (Java handles it gracefully).
"$CANARY_RUNTIME" stop --time 60 "$CONTAINER_NAME" >/dev/null 2>&1 \
  || die "canary reached Done but clean container stop failed"
"$CANARY_RUNTIME" logs "$CONTAINER_NAME" > "$BOOT_LOG" 2>&1 || die "cannot read final container log"

# Fail on ANY load warning/error in the boot log.
bash "$(dirname "$0")/check-boot-log.sh" "$BOOT_LOG" --require-done \
  || die "canary FAILED for snapshot $STAMP: warnings/errors in boot log (see above)"

log "canary PASSED for snapshot $STAMP (booted clean, no warnings, isolated: --network none)"
