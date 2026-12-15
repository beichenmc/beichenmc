#!/usr/bin/env bash
# install.sh — install BeichenMC SMP ops (scripts + systemd units + config
# example) on a Linux host. Run manually by an operator; nothing is enabled
# or started unless --enable-timers is given explicitly.
#
#   sudo bash install.sh [--enable-timers] [--dry-run]
#
# Overrides: PREFIX (default /usr/local/lib/beichen-smp),
#            SYSTEMD_DIR (default /etc/systemd/system),
#            CONFIG_DIR (default /etc/beichen-smp)
# Safety: requires root (except --dry-run); never overwrites an existing
# /etc/beichen-smp/smp.env or an operator-edited quiesce-hook.sh; never
# starts the snapshot/canary services; never touches the live server dir.
set -eu

PREFIX="${PREFIX:-/usr/local/lib/beichen-smp}"
SYSTEMD_DIR="${SYSTEMD_DIR:-/etc/systemd/system}"
CONFIG_DIR="${CONFIG_DIR:-/etc/beichen-smp}"
DRY_RUN=0; ENABLE_TIMERS=0
for a in "$@"; do
  case "$a" in
    --dry-run) DRY_RUN=1 ;;
    --enable-timers) ENABLE_TIMERS=1 ;;
    *) printf 'unknown argument: %s\n' "$a" >&2; exit 2 ;;
  esac
done

HERE="$(CDPATH='' cd -- "$(dirname "$0")" && pwd)"
run() {
  if [ "$DRY_RUN" -eq 1 ]; then printf 'DRY-RUN:'; printf ' %q' "$@"; printf '\n';
  else "$@"; fi
}

if [ "$DRY_RUN" -eq 0 ] && [ "$(id -u)" -ne 0 ]; then
  printf '%s\n' "install.sh must run as root (or use --dry-run to preview)." >&2; exit 1
fi

# Dedicated system user (idempotent).
if [ "$DRY_RUN" -eq 0 ] && ! id beichen-smp >/dev/null 2>&1; then
  run useradd --system --user-group --home-dir /srv/beichen-smp --shell /usr/sbin/nologin beichen-smp
else
  run id beichen-smp
fi

run install -d -o beichen-smp -g beichen-smp -m 0750 \
  /srv/beichen-smp/snapshots /srv/beichen-smp/canary-work
run install -d -m 0755 "$PREFIX/bin" "$PREFIX/config" "$CONFIG_DIR"
run install -m 0755 \
  "$HERE/bin/lib.sh" "$HERE/bin/snapshot.sh" "$HERE/bin/restore-snapshot.sh" \
  "$HERE/bin/canary.sh" "$HERE/bin/check-boot-log.sh" "$PREFIX/bin/"
run install -m 0644 "$HERE/config/excludes.txt" "$HERE/config/smp.env.example" "$PREFIX/config/"

# Operator-owned hook: install only if absent.
if [ -e "$PREFIX/bin/quiesce-hook.sh" ]; then
  printf 'keeping existing (operator-edited) %s\n' "$PREFIX/bin/quiesce-hook.sh" >&2
else
  run install -m 0755 "$HERE/bin/quiesce-hook.sh" "$PREFIX/bin/quiesce-hook.sh"
fi

# Live config: install the example only if absent; operator fills the pins.
if [ -e "$CONFIG_DIR/smp.env" ]; then
  printf 'keeping existing %s (not overwritten)\n' "$CONFIG_DIR/smp.env" >&2
else
  run install -m 0600 "$HERE/config/smp.env.example" "$CONFIG_DIR/smp.env"
fi

for u in beichen-smp-snapshot.service beichen-smp-snapshot.timer \
         beichen-smp-canary.service beichen-smp-canary.timer; do
  run install -m 0644 "$HERE/systemd/$u" "$SYSTEMD_DIR/$u"
done

run systemctl daemon-reload
if [ "$ENABLE_TIMERS" -eq 1 ]; then
  run systemctl enable --now beichen-smp-snapshot.timer beichen-smp-canary.timer
  printf '%s\n' "timers enabled; set the snapshot consistency mode and all canary pins in $CONFIG_DIR/smp.env" >&2
else
  printf '%s\n' "installed only. Set pins and snapshot consistency in $CONFIG_DIR/smp.env before enabling timers." >&2
fi
