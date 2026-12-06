#!/usr/bin/env bash
# Import FastAsyncWorldEdit schematics into a beichenmc server root.
#
# usage: tools/worldedit/import-fawe-schematics.sh <snapshot-dir> <server-root>
#   <snapshot-dir>  directory containing `plugins/FastAsyncWorldEdit/schematics`
#   <server-root>   the directory the server runs from; schematics land in
#                   <server-root>/schematics/ (`[worldedit] schematics_dir`)
#
# Copies *.schem files only, never overwrites an existing schematic, and skips
# names the server rejects (letters, digits, '_' and '-' only). Legacy
# `.schematic` (MCEdit) files are not Sponge format and are reported, not copied.
# Schematic files are data: they are never committed to git.
set -euo pipefail

if [ "$#" -ne 2 ]; then
  sed -n '2,12p' "$0" >&2
  exit 2
fi

src="$1/plugins/FastAsyncWorldEdit/schematics"
dst="$2/schematics"

if [ ! -d "$src" ]; then
  echo "no FAWE schematics directory at $src" >&2
  exit 1
fi

mkdir -p "$dst"
copied=0; existing=0; rejected=0; legacy=0
shopt -s nullglob
for f in "$src"/*; do
  base="$(basename "$f")"
  case "$base" in
    *.schem) ;;
    *.schematic) legacy=$((legacy + 1)); echo "skip (legacy MCEdit format): $base"; continue ;;
    *) continue ;;
  esac
  name="${base%.schem}"
  if ! [[ "$name" =~ ^[A-Za-z0-9_-]{1,64}$ ]]; then
    rejected=$((rejected + 1)); echo "skip (name the server rejects): $base"; continue
  fi
  if [ -e "$dst/$base" ]; then
    existing=$((existing + 1)); continue
  fi
  # `--update=none` = never overwrite (coreutils ≥ 9.2; the documented deploy
  # hosts, Ubuntu 24.04 and Fedora 44, both ship it). The `[ -e ]` check above
  # already guarantees it — this is belt and braces against a race.
  cp --update=none -- "$f" "$dst/$base"
  copied=$((copied + 1))
done
shopt -u nullglob

echo "imported $copied schematic(s) into $dst; already present: $existing; rejected names: $rejected; legacy skipped: $legacy"
