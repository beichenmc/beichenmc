#!/usr/bin/env bash
# A DEDICATED vanilla oracle for one worker. The shared oracle
# (`beichen-oracle`, 25590/25591) is used by the wave gate and by every
# worker's bots, and every bot scenario fills and kills fixed cells on its
# platform, so concurrent runs corrupt each other's rows (wave61: a pickup
# read as `give_diff enchantments_empty`'s second set_slot, and another bot's
# drop as `crafting_diff grid2x2`). This starts a second oracle from the same
# jar with its own world copy and ports.
#
#   tools/oracle-dedicated.sh start|stop|status [--port <gamePort>] [--version <ver>]
#
#   # one dedicated oracle per worker, two ports apart
#   tools/oracle-dedicated.sh start --port 25560
#   export BEICHEN_ORACLE=127.0.0.1:25560:25561:oracle   # bots
#   LOCKSTEP_ORACLE=127.0.0.1:25561:oracle@25560 node tools/lockstep/lockstep.js ... all
#   tools/oracle-dedicated.sh stop --port 25560
#
# Ports: game `--port` (default `BEICHEN_DEDICATED_ORACLE_PORT`, else 25560),
# RCON = game+1, query = game+6; RCON password `oracle`. The world lives at
# `run/oracle-dedicated/<gamePort>/world` (fresh on first start — the same
# seed as the shared oracle; delete the directory to reset). Stop with
# SIGTERM so the JVM saves and exits. Never point this at 25590/25591.
#
# Version: `--version <ver>` (or `BEICHEN_ORACLE_VERSION`) picks the vanilla
# tree: 26.2/older read `.vanilla` (the active release); 26.3+ read the tree
# named after the version, `.vanilla-<ver>` (`.vanilla-26.3` today). The
# default stays `.vanilla`, so nothing changes for existing worker oracles.
#   26.3: tools/oracle-dedicated.sh start --port 25570 --version 26.3
#         export BEICHEN_ORACLE=127.0.0.1:25570:25571:oracle
#
# `tools/lockstep/oracle-dedicated.sh` is this script with the lockstep
# defaults (it used to be its own copy).
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cmd=${1:-status}
shift || true
game_port=${BEICHEN_DEDICATED_ORACLE_PORT:-25560}
version=${BEICHEN_ORACLE_VERSION:-}
while [ $# -gt 0 ]; do
  case "$1" in
    --port) game_port=${2:?--port needs a number}; shift 2 ;;
    --version) version=${2:?--version needs a value}; shift 2 ;;
    *) echo "oracle-dedicated: unknown flag $1" >&2; exit 2 ;;
  esac
done
rcon_port=$((game_port + 1))
query_port=$((game_port + 6))
dir="$root/run/oracle-dedicated/$game_port"
pidfile="$dir/oracle.pid"
# The tree holding <version>'s jar and libraries. `.vanilla` is the ACTIVE release (26.2 today);
# a newer staged tree lives beside it as `.vanilla-<ver>` (`.vanilla-26.3`), the same layout the
# decode tap and the extractor read through VANILLA_DIR.
vanilla="$root/.vanilla"
if [ -n "$version" ]; then
  if [ -d "$root/.vanilla-$version" ]; then
    vanilla="$root/.vanilla-$version"
  elif [ "$version" != "$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["id"])' "$vanilla/version.json")" ]; then
    echo "oracle-dedicated: no vanilla tree for $version (.vanilla-$version missing)" >&2
    exit 1
  fi
fi
ver=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["id"])' "$vanilla/version.json")
jar=${BEICHEN_ORACLE_JAR:-$vanilla/server-$ver.jar}
java=${ORACLE_JAVA:-${JAVA_HOME:+$JAVA_HOME/bin/java}}
java=${java:-$(command -v java || echo "$HOME/jdk/jdk-25/bin/java")}

running() { [ -f "$pidfile" ] && kill -0 "$(cat "$pidfile")" 2>/dev/null; }

case "$cmd" in
start)
  if running; then echo "oracle-dedicated: already running (pid $(cat "$pidfile"), game $game_port)"; exit 0; fi
  [ -x "$java" ] || { echo "oracle-dedicated: JDK 25 not found at $java (set ORACLE_JAVA)" >&2; exit 1; }
  [ -f "$jar" ] || { echo "oracle-dedicated: server jar not found: $jar" >&2; exit 1; }
  if ss -ltn | grep -qE ":($game_port|$rcon_port|$query_port) "; then
    echo "oracle-dedicated: ports $game_port/$rcon_port/$query_port already in use" >&2; exit 1
  fi
  mkdir -p "$dir"
  # Same properties as the shared oracle, with this instance's ports.
  python3 - "$vanilla/oracle/server.properties" "$dir/server.properties" "$game_port" "$rcon_port" "$query_port" <<'PY'
import sys
src, dst, game, rcon, query = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
over = {'server-port': game, 'rcon.port': rcon, 'query.port': query, 'level-name': 'world',
        'motd': 'dedicated oracle (worker)'}
seen = set()
out = []
for line in open(src):
    key = line.split('=', 1)[0]
    if key in over:
        out.append(f'{key}={over[key]}\n')
        seen.add(key)
    else:
        out.append(line)
for key, val in over.items():
    if key not in seen:
        out.append(f'{key}={val}\n')
open(dst, 'w').write(''.join(out))
PY
  echo "eula=true" > "$dir/eula.txt"
  # The bundler jar extracts `libraries/` and `versions/<id>/server-<id>.jar` next to itself and
  # refuses to run when it finds a dangling entry there, so link only to a source that exists:
  # the active tree keeps its extraction under `oracle/`, while a staged newer tree
  # (`.vanilla-26.3`) keeps it at the tree root.
  for d in libraries versions; do
    [ -e "$dir/$d" ] && continue
    if [ -d "$vanilla/oracle/$d" ]; then
      ln -s "$vanilla/oracle/$d" "$dir/$d"
    elif [ -d "$vanilla/$d" ]; then
      ln -s "$vanilla/$d" "$dir/$d"
    else
      echo "oracle-dedicated: neither $vanilla/oracle/$d nor $vanilla/$d exists" >&2
      exit 1
    fi
  done
  cd "$dir"
  # Optional systemd memory-capped scope when BEICHEN_ORACLE_SYSTEMD_SCOPE=1 is set.
  scope=()
  if [ "${BEICHEN_ORACLE_SYSTEMD_SCOPE:-0}" = "1" ] && command -v systemd-run > /dev/null; then
    scope=(systemd-run --scope --quiet --collect "--unit=beichen-oracle-d$game_port"
      -p MemoryMax=3G --)
  fi
  # The pidfile holds the JVM's own pid. `setsid` forks when its caller is a process-group leader (a job-control
  # shell's background job), so `$!` would be the short-lived launcher and the liveness check would fail while the JVM
  # runs. The wrapper records its own pid and `exec`s the JVM (inside the systemd scope when there is one), so the
  # recorded pid is the JVM's, and it is the pid `stop` signals.
  rm -f "$pidfile"
  setsid nohup "${scope[@]}" bash -c 'echo "$BASHPID" > "$0"; exec "$@"' "$pidfile" "$java" -Xmx2g -jar "$jar" nogui > "$dir/server.out" 2>&1 < /dev/null &
  for _ in $(seq 1 50); do [ -s "$pidfile" ] && break; sleep 0.2; done
  for _ in $(seq 1 240); do
    if grep -q 'Done (' "$dir/logs/latest.log" 2>/dev/null && ss -ltn | grep -q ":$rcon_port "; then
      echo "oracle-dedicated: up (pid $(cat "$pidfile"), game $game_port, rcon $rcon_port)"
      echo "oracle-dedicated: export BEICHEN_ORACLE=127.0.0.1:$game_port:$rcon_port:oracle"
      exit 0
    fi
    running || { echo "oracle-dedicated: JVM exited during start; see $dir/server.out" >&2; exit 1; }
    sleep 1
  done
  echo "oracle-dedicated: not ready after 240s; see $dir/server.out" >&2
  exit 1
  ;;
stop)
  if ! running; then echo "oracle-dedicated: not running"; rm -f "$pidfile"; exit 0; fi
  pid=$(cat "$pidfile")
  kill -TERM "$pid"
  for _ in $(seq 1 120); do
    kill -0 "$pid" 2>/dev/null || { rm -f "$pidfile"; echo "oracle-dedicated: stopped"; exit 0; }
    sleep 1
  done
  echo "oracle-dedicated: pid $pid still alive after 120s (SIGTERM)" >&2
  exit 1
  ;;
status)
  if running; then echo "oracle-dedicated: running pid $(cat "$pidfile"), game $game_port, rcon $rcon_port"; else echo "oracle-dedicated: stopped"; fi
  ;;
*)
  echo "usage: oracle-dedicated.sh start|stop|status [--port <gamePort>]" >&2
  exit 2
  ;;
esac
