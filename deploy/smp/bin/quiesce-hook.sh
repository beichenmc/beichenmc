#!/usr/bin/env bash
# Systemd preflight. The copy script itself checks the live attestation
# under its snapshot lock. A fixed environment flag alone is insufficient.
set -u
case "${SMP_QUIESCE_MODE:-attest}" in
  btrfs) command -v btrfs >/dev/null || exit 1 ;;
  attest)
    if [[ ${SMP_ATTEST_QUIESCED:-0} != 1 || -z ${SMP_PRE_SNAPSHOT_HOOK:-} ]]; then
      echo "Hourly snapshots require both attestation and a per-run SMP_PRE_SNAPSHOT_HOOK" >&2
      exit 1
    fi ;;
  *) echo "Unknown SMP_QUIESCE_MODE" >&2; exit 1 ;;
esac
