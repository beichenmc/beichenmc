#!/usr/bin/env bash
# Kept for existing invocations: the lockstep scenario runner's dedicated
# oracle is now the shared worker script with the lockstep defaults
# (game 25560, RCON 25561). See tools/oracle-dedicated.sh for the contract;
# `BEICHEN_DEDICATED_ORACLE_PORT` / `--port` pick another port pair, which is
# what lets two workers run side by side.
#
#   tools/lockstep/oracle-dedicated.sh start|stop|status
#   LOCKSTEP_ORACLE=127.0.0.1:25561:oracle@25560 node tools/lockstep/lockstep.js ... <scenario>|all
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
exec "$here/../oracle-dedicated.sh" "$@"
