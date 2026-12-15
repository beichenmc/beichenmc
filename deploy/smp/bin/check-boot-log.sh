#!/usr/bin/env bash
# check-boot-log.sh — fail if a boot log contains load warnings/errors.
#
#   check-boot-log.sh <logfile> [--require-done]
#
# Default deny patterns (a line matching any of them fails the check):
#   ERROR / FATAL / WARN level tags, Java exceptions, failed load/bind, causes.
# CANARY_LOG_ALLOWLIST may point at a file of ERE patterns (one per line,
# # comments allowed); lines matching an allow pattern are exempted. The
# default allowlist is empty: fail-closed.
# Exit 0 = clean, 1 = offending lines found (printed, capped), 2 = usage/IO.
set -u
# shellcheck disable=SC1091
. "$(dirname "$0")/lib.sh"

REQUIRE_DONE=0
LOG=""
for a in "$@"; do
  case "$a" in
    --require-done) REQUIRE_DONE=1 ;;
    *) [ -z "$LOG" ] || die "unexpected argument: $a"; LOG="$a" ;;
  esac
done
[ -n "$LOG" ] || { printf '%s\n' "usage: check-boot-log.sh <logfile> [--require-done]" >&2; exit 2; }
[ -f "$LOG" ] || { log "FATAL: log file not found: $LOG"; exit 2; }

DENY_RE='(^|[^A-Za-z])(ERROR|FATAL|WARN)([^A-Za-z]|$)|Exception|Failed to (load|start|bind)|Caused by:'

ALLOW_FILE="${CANARY_LOG_ALLOWLIST:-}"
ALLOW_RE=""
if [ -n "$ALLOW_FILE" ]; then
  [ -f "$ALLOW_FILE" ] || { log "FATAL: allowlist file not found: $ALLOW_FILE"; exit 2; }
  ALLOW_RE="$(grep -Ev '^[[:space:]]*(#|$)' "$ALLOW_FILE" | paste -sd'|' - || true)"
fi

if [ "$REQUIRE_DONE" -eq 1 ]; then
  grep -Eq 'Done \([^)]*\)!' "$LOG" || { log "FATAL: boot log has no 'Done (...)' completion marker: $LOG"; exit 1; }
fi

HITS="$(grep -EnE "$DENY_RE" "$LOG" || true)"
if [ -n "$ALLOW_RE" ] && [ -n "$HITS" ]; then
  HITS="$(printf '%s\n' "$HITS" | grep -Ev "$ALLOW_RE" || true)"
fi

if [ -n "$HITS" ]; then
  N="$(printf '%s\n' "$HITS" | wc -l)"
  printf 'boot-log check FAILED: %s warning/error line(s) in %s:\n' "$N" "$LOG" >&2
  printf '%s\n' "$HITS" | head -n 50 >&2
  exit 1
fi
printf 'boot-log check OK: %s (no warnings/errors)\n' "$LOG"
