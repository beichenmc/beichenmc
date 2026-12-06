#!/usr/bin/env bash
# Java decode tap: transparent TCP relay that decodes every packet with the vanilla server's own codecs.
# Usage: tools/decode-tap/run.sh --listen HOST:PORT --target HOST:PORT --report FILE [--capture DIR] [--stdin-exit]
#   --listen/--target  HOST:PORT (127.0.0.1 for the local harness)
#   --report           JSON report, rewritten every 10 s and on exit
#   --capture          DIR: first 8 good bodies per packet type as hex lines in DIR/<flow>-<phase>-<type>.hex
#   --stdin-exit       exit (report + final line) when stdin reaches EOF
# Env:
#   VANILLA_DIR  active vanilla tree (default .vanilla; relative paths resolve from the checkout root)
#                For 26.3 pass VANILLA_DIR=.vanilla-26.3 (or use --version 26.3, which sets it below).
#   JDK          JDK 25 home (default ~/jdk/jdk-25; falls back to java/javac on PATH)
#   DECODE_TAP_TIMELINE  FILE: also append one line per decoded packet, epoch-ms stamped (DecodeTap --timeline)
# Classes are compiled into tools/decode-tap/.classes/ (git-ignored) on every run.
# The JVM replaces this shell (exec), so SIGTERM reaches the shutdown hook that writes the final report.
set -euo pipefail

DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$DIR/../.." && pwd)"
# --version <ver>: decode with that release's own codecs. `.vanilla` is the ACTIVE tree; a staged
# newer release lives beside it as `.vanilla-<ver>` (`.vanilla-26.3` today). An explicit VANILLA_DIR
# still wins for a custom tree, and the flag is stripped before DecodeTap sees the arguments.
vanilla_dir_set=${VANILLA_DIR:+1}
VANILLA_DIR="${VANILLA_DIR:-.vanilla}"
ARGS=()
while [ $# -gt 0 ]; do
  case "$1" in
    --version)
      v=${2:?--version needs a value}
      shift 2
      if [ -z "$vanilla_dir_set" ] && [ -d "$ROOT/.vanilla-$v" ]; then VANILLA_DIR=".vanilla-$v"; fi
      ;;
    *) ARGS+=("$1"); shift ;;
  esac
done
set -- ${ARGS[@]+"${ARGS[@]}"}
case "$VANILLA_DIR" in
  /*) VANILLA="$VANILLA_DIR" ;;
  *) VANILLA="$ROOT/$VANILLA_DIR" ;;
esac

# `set -u` plus an unset HOME kills the tap before it starts: a gate started from a systemd unit
# (`systemd-run --scope`, tools/wave-bg.sh, the offload harness) inherits no HOME, and on
# 2026-10-24 that surfaced as `suite FAIL / meetups FAIL: front failed; tap exited early
# (exit status: 1)` with `run.sh: line 23: HOME: unbound variable` in run/t<N>/front/tap.log —
# a whole gate's bot steps lost to a shell variable. Default it; the JDK lookup below already
# falls back to java/javac on PATH when the path does not exist.
HOME="${HOME:-/root}"
JDK="${JDK:-$HOME/jdk/jdk-25}"
if [ -x "$JDK/bin/javac" ] && [ -x "$JDK/bin/java" ]; then
  JAVAC="$JDK/bin/javac"
  JAVA="$JDK/bin/java"
else
  JAVAC="javac"
  JAVA="java"
fi

[ -f "$VANILLA/version.json" ] || { echo "decode-tap: $VANILLA/version.json not found" >&2; exit 1; }
ID=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["id"])' "$VANILLA/version.json")
SERVER_JAR="$VANILLA/versions/$ID/server-$ID.jar"
[ -f "$SERVER_JAR" ] || { echo "decode-tap: server jar not found: $SERVER_JAR" >&2; exit 1; }

CP="$SERVER_JAR"
while IFS= read -r jar; do
  CP="$CP:$jar"
done < <(find "$VANILLA/libraries" -name '*.jar')

# The registry bootstrap is per release: the shared copy (tools/extractor/VanillaBootstrap.java) is
# written against the ACTIVE tree's API and stops compiling on 26.3 (VanillaPackResources is no longer
# a PackResources, RegistryLayer.WORLDGEN became WORLD, LootDataType lost codec()). A tree with its own
# tools/decode-tap/bootstrap-<id>/VanillaBootstrap.java uses that one instead; same class and entry point.
BOOTSTRAP="$ROOT/tools/extractor/VanillaBootstrap.java"
[ -f "$DIR/bootstrap-$ID/VanillaBootstrap.java" ] && BOOTSTRAP="$DIR/bootstrap-$ID/VanillaBootstrap.java"

CLASSES="$DIR/.classes"
mkdir -p "$CLASSES"
"$JAVAC" -proc:none -nowarn -d "$CLASSES" -cp "$CP" "$DIR/DecodeTap.java" "$DIR/TapContext.java" "$BOOTSTRAP"

exec "$JAVA" -Xmx768m -cp "$CP:$CLASSES" DecodeTap "$@" ${DECODE_TAP_TIMELINE:+--timeline "$DECODE_TAP_TIMELINE"}
