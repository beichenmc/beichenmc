#!/usr/bin/env bash
# Prove that a world our server saved can be opened by vanilla 26.2.
#
#   tools/oracle_load_check.sh <world-dir> [--port 25575]
#
# This is the acceptance gate for `data/minecraft/world_gen_settings.dat`
# (`docs/plan/notes/save-format.md`): vanilla reads that file BEFORE the level
# exists, and a world without it aborts the boot:
#
#   [Worker-Main-9/ERROR]: Unable to read or access the world gen settings
#     file! Falling back to the default settings with a random world seed.
#     ./world/data/minecraft/world_gen_settings.dat
#   Caused by: java.lang.IllegalStateException: Overworld settings missing
#
# (The `world_gen_settings.dat` file is required by the reference server's saved-data storage.)
#
# The check is deliberately end-to-end: it starts a real dedicated oracle on a
# COPY of the world, waits for `Done (`, greps its log for the two failure
# lines, then stops it. Exit 0 = vanilla booted the world.
#
# Why a script and not a cargo test: the proof needs a JVM, and the testkit
# never forks one (no cargo test may depend on the vanilla jar being present).
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
world=${1:?usage: oracle_load_check.sh <world-dir> [--port N]}
shift || true
port=${BEICHEN_ORACLE_LOAD_PORT:-25575}
while [ $# -gt 0 ]; do
  case "$1" in
    --port) port=${2:?--port needs a number}; shift 2 ;;
    *) echo "oracle_load_check: unknown flag $1" >&2; exit 2 ;;
  esac
done
world=$(cd "$world" && pwd)
trap '"$root/tools/oracle-dedicated.sh" stop --port '"$port"' >/dev/null 2>&1 || true' EXIT

if [ ! -d "$world" ]; then
  echo "oracle_load_check: no such world: $world" >&2
  exit 2
fi
if [ ! -f "$world/data/minecraft/world_gen_settings.dat" ]; then
  echo "oracle_load_check: FAIL: $world has no data/minecraft/world_gen_settings.dat" >&2
  echo "  vanilla cannot open this world without world_gen_settings.dat." >&2
  exit 1
fi

# The oracle owns `run/oracle-dedicated/<port>/world`; put the world in place
# BEFORE the first start so the JVM never sees a stale one.
"$root/tools/oracle-dedicated.sh" stop --port "$port" >/dev/null 2>&1 || true
dst="$root/run/oracle-dedicated/$port/world"
rm -rf "$dst"
mkdir -p "$(dirname "$dst")"
cp -r "$world" "$dst"

log="$root/run/oracle-dedicated/$port/server.out"
rm -f "$log"
if ! "$root/tools/oracle-dedicated.sh" start --port "$port" >/tmp/oracle_load_check.start 2>&1; then
  echo "oracle_load_check: FAIL: the vanilla JVM exited during start" >&2
  sed -n '1,40p' "$log" >&2 || true
  exit 1
fi

# `oracle-dedicated.sh start` returns once the JVM is up; `Done (` in its log is
# the level having finished loading, i.e. `world_gen_settings.dat` parsed.
for _ in $(seq 1 120); do
  if grep -q 'Done (' "$log" 2>/dev/null; then break; fi
  sleep 1
done

fail=0
for needle in "Unable to read or access the world gen settings file" "Overworld settings missing"; do
  if grep -q "$needle" "$log" 2>/dev/null; then
    echo "oracle_load_check: FAIL: $needle" >&2
    grep -n "$needle" "$log" >&2 || true
    fail=1
  fi
done
if ! grep -q 'Done (' "$log" 2>/dev/null; then
  echo "oracle_load_check: FAIL: the level never finished loading (no 'Done (')" >&2
  sed -n '1,40p' "$log" >&2 || true
  fail=1
fi

"$root/tools/oracle-dedicated.sh" stop --port "$port" >/dev/null 2>&1 || true
if [ "$fail" -ne 0 ]; then
  exit 1
fi
echo "oracle_load_check: OK: vanilla 26.2 booted $world"
