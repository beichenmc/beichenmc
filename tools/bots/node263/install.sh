#!/usr/bin/env bash
# Installs the 26.3 bot stack. `npm ci` runs postinstall which replays local `patches/` if present
# (with `--error-on-fail`, so upstream version drift fails loudly). `patches/` is gitignored and
# must be generated locally because minecraft-data patches contain Mojang-derived data tables.
#
#   bash tools/bots/node263/install.sh                    # in place: tools/bots/node263/node_modules
#   bash tools/bots/node263/install.sh /path/to/shared-dir  # optional shared install directory
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
dest=${1:-$here}
if [ "$dest" != "$here" ]; then
  mkdir -p "$dest"
  cp -r "$here/package.json" "$here/package-lock.json" "$dest/"
  if [ -d "$here/patches" ]; then
    cp -r "$here/patches" "$dest/"
  fi
fi
cd "$dest"
npm ci --no-audit --no-fund
if [ ! -d "$dest/patches" ]; then
  echo "node263: no local patches/ directory present; skipping 26.3 patch verification (generate patches locally under tools/bots/node263/patches/ if targeting unpatched npm packages)."
  exit 0
fi
node -e '
const md = require("minecraft-data")("26.3")
if (md.version.version !== 777) throw new Error("26.3 data missing")
const nmp = require("minecraft-protocol")
if (!nmp.supportedVersions.includes("26.3")) throw new Error("minecraft-protocol does not list 26.3")
const cd = md.protocol.play.toServer.types.packet_update_light || md.protocol.play.toClient.types.packet_update_light
console.log("node263 ok: minecraft-data 26.3 =", md.version.version, "play packets =", Object.keys(md.protocol.play.toClient.types).length)
'
