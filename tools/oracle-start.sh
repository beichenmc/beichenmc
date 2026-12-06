#!/usr/bin/env bash
# Start the vanilla oracle (port 25590, RCON 25591) for the version pinned in .vanilla/version.json.
# Used by the user unit tools/beichen-oracle.service (WorkingDirectory=.vanilla/oracle); also runnable by hand.
# The JVM replaces this shell (exec) so systemd's SIGTERM reaches it and the world saves on shutdown.
# Port and RCON come from .vanilla/oracle/server.properties; do not change them here.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
vanilla="$root/.vanilla"
java="${ORACLE_JAVA:-$HOME/jdk/jdk-25/bin/java}"

ver=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["id"])' "$vanilla/version.json")
jar="$vanilla/server-$ver.jar"

[ -x "$java" ] || { echo "oracle-start: JDK 25 not found at $java" >&2; exit 1; }
[ -f "$jar" ] || { echo "oracle-start: server jar not found: $jar" >&2; exit 1; }

cd "$vanilla/oracle"
exec "$java" -Xmx2g -jar "$jar" nogui
