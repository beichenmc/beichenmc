#!/usr/bin/env bash
# Package or install any BeichenMC guest component.
#   plugin-bundle.sh <name> bundle <checkout> <out dir> [--tier x86_64-v3|x86_64-v4|aarch64] [--keep-unwind]
#   plugin-bundle.sh <name> install <server root> <bundle>
#
# Target tier selection for `bundle` (highest priority first):
#   1. `--tier <tier>` CLI flag (`x86_64-v3`, `x86_64-v4`, `aarch64`)
#   2. `BEICHEN_PLUGIN_TARGET_CPU` (explicit Cranelift CPU preset override)
#   3. `BEICHEN_PLUGIN_TIER` env var (`x86_64-v3`, `x86_64-v4`, `aarch64`)
#   4. Default: `x86-64-v3` (backward compatible)
#
# Production bundles pass --strip-unwind to beichen-plugin-compile by default
# (smaller .cwasm: no native unwind info / guest address maps). Pass
# --keep-unwind (or BEICHEN_PLUGIN_KEEP_UNWIND=1) to preserve them for
# debug/backtrace/perf attribution. Manifest verification is unchanged.
#
# Bundles contain <name>.cwasm (AOT-compiled via beichen-plugin-compile),
# manifest.txt (SHA-256 verification manifest), <name>.toml, and <name>/ seeded data.
# Installation verifies <name>.cwasm against manifest.txt before copying, merges the
# entry into <plugins_dir>/manifest.txt, preserves replaced files as unique .bak-<stamp>
# files, keeps existing plugin data, migrates the world's legacy <name>/ store without
# deleting it, and updates a legacy mode profile. The server must be stopped.
#
# Build the guest PER PACKAGE before bundling, from plugins/:
#   cargo build --release --target wasm32-wasip2 -p <name>
# Never a whole-workspace build (`--workspace`, or a bare `cargo build` in
# plugins/): native library features can unify into the wasm32-wasip2 guest
# and trap at runtime.
set -euo pipefail
stamp=$(date -u +%Y%m%dT%H%M)
name=${1:-}
[[ $name =~ ^[a-zA-Z0-9_-]+$ ]] || { echo "expected a plugin name" >&2; exit 2; }

resolve_compiler() {
  local co=$1
  if [ -n "${BEICHEN_PLUGIN_COMPILE:-}" ] && [ -x "$BEICHEN_PLUGIN_COMPILE" ]; then
    printf '%s\n' "$BEICHEN_PLUGIN_COMPILE"
    return 0
  fi
  for cand in \
    "$co/target/release/beichen-plugin-compile" \
    "$co/target/dist/beichen-plugin-compile"; do
    if [ -x "$cand" ]; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  if command -v beichen-plugin-compile >/dev/null 2>&1; then
    command -v beichen-plugin-compile
    return 0
  fi
  cargo build --manifest-path "$co/Cargo.toml" -p beichen-plugin-compile --bin beichen-plugin-compile --release >&2
  printf '%s\n' "$co/target/release/beichen-plugin-compile"
}

verify_manifest_entry() {
  local man=$1 file=$2 fname=$3 expected actual
  [ -f "$man" ] || { echo "no $man" >&2; exit 2; }
  [ -f "$file" ] || { echo "no $file" >&2; exit 2; }
  expected=$(awk -v f="$fname" 'length($0) >= 67 && substr($0, 65, 2) == "  " && substr($0, 67) == f { print tolower(substr($0, 1, 64)); exit }' "$man")
  [[ $expected =~ ^[0-9a-f]{64}$ ]] || { echo "no valid SHA-256 entry for $fname in $man" >&2; exit 2; }
  actual=$(sha256sum "$file")
  actual=${actual%% *}
  [ "$actual" = "$expected" ] || { echo "sha256 mismatch for $fname against $man (expected $expected, got $actual)" >&2; exit 2; }
  printf '%s\n' "$actual"
}

merge_manifest_entry() {
  local dest=$1 hash=$2 fname=$3 tmp
  tmp=$(mktemp "$dest.XXXXXX")
  {
    if [ -f "$dest" ]; then
      awk -v f="$fname" '!(length($0) >= 67 && substr($0, 65, 2) == "  " && substr($0, 67) == f)' "$dest"
    fi
    printf '%s  %s\n' "$hash" "$fname"
  } | LC_ALL=C sort -u > "$tmp"
  if [ ! -f "$dest" ] || ! cmp -s "$tmp" "$dest"; then
    keep "$dest"
    mv "$tmp" "$dest"
    echo "updated $dest ($fname)"
  else
    rm -f "$tmp"
  fi
}

bundle() {
  local co=$1 out=$2
  shift 2
  local cli_tier=""
  local keep_unwind=0
  case "${BEICHEN_PLUGIN_KEEP_UNWIND:-}" in
    ""|0|false|FALSE|no|NO) ;;
    1|true|TRUE|yes|YES) keep_unwind=1 ;;
    *) echo "BEICHEN_PLUGIN_KEEP_UNWIND must be 1/true/yes to keep unwind info (got '${BEICHEN_PLUGIN_KEEP_UNWIND}')" >&2; exit 2 ;;
  esac
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --tier)
        cli_tier=${2:?--tier requires a value (x86_64-v3|x86_64-v4|aarch64)}
        shift 2
        ;;
      --tier=*)
        cli_tier=${1#--tier=}
        shift
        ;;
      --keep-unwind)
        keep_unwind=1
        shift
        ;;
      --strip-unwind)
        keep_unwind=0
        shift
        ;;
      *)
        echo "unknown bundle option: $1" >&2
        exit 2
        ;;
    esac
  done

  local target=${BEICHEN_PLUGIN_WASM_DIR:-$co/plugins/target}
  local wasm=$target/wasm32-wasip2/release/$name.wasm
  local target_cpu=${BEICHEN_PLUGIN_TARGET_CPU:-}
  local target_triple=${BEICHEN_PLUGIN_TARGET:-}
  local effective_tier=${cli_tier:-${BEICHEN_PLUGIN_TIER:-}}
  if [ -n "$cli_tier" ] || [ -z "$target_cpu" ]; then
    case "${effective_tier:-x86_64-v3}" in
      x86_64-v3|x86-64-v3)
        target_cpu="x86-64-v3"
        ;;
      x86_64-v4|x86-64-v4)
        target_cpu="x86-64-v4"
        ;;
      aarch64|arm64|neoverse-n1)
        target_cpu="neoverse-n1"
        [ -z "$target_triple" ] && target_triple="aarch64-unknown-linux-gnu"
        ;;
      *)
        echo "unsupported plugin tier '$effective_tier' (expected x86_64-v3, x86_64-v4, or aarch64)" >&2
        exit 2
        ;;
    esac
  fi
  [ -f "$wasm" ] || { echo "no $wasm (build the release guest first: cargo build --release --target wasm32-wasip2 -p $name, from plugins/)" >&2; exit 2; }
  local compiler
  compiler=$(resolve_compiler "$co")
  rm -rf "$out"; mkdir -p "$out/$name"
  local -a compile_args=(--out-dir "$out" --target-cpu "$target_cpu")
  [ "$keep_unwind" -eq 0 ] && compile_args+=(--strip-unwind)
  [ -n "$target_triple" ] && compile_args+=(--target "$target_triple")
  "$compiler" "${compile_args[@]}" "$wasm"
  cp "$co/plugins/$name/plugin.toml" "$out/$name.toml"
  [ -d "$co/plugins/$name/data" ] && cp -r "$co/plugins/$name/data/." "$out/$name/"
  local sha
  sha=$(verify_manifest_entry "$out/manifest.txt" "$out/$name.cwasm" "$name.cwasm")
  local unwind_state=stripped
  [ "$keep_unwind" -eq 1 ] && unwind_state=kept
  echo "bundle: $(git -C "$co" rev-parse --short=9 HEAD) $name.cwasm cpu=$target_cpu unwind=$unwind_state sha256 ${sha:0:16} -> $out"
}

keep() {
  [ -e "$1" ] || return 0
  local backup=$1.bak-$stamp n=0
  while [ -e "$backup" ]; do
    n=$((n + 1))
    backup=$1.bak-$stamp-$n
  done
  cp -p "$1" "$backup"
  echo "kept $backup"
}
toml_value() { grep -oP "^$2\s*=\s*\"\K[^\"]+" "$1" | head -1 || true; }

install_bundle() {
  local root=$1 b=$2
  [ -f "$root/server.toml" ] || { echo "no $root/server.toml" >&2; exit 2; }
  for f in "$name.cwasm" "manifest.txt" "$name.toml"; do [ -f "$b/$f" ] || { echo "no $b/$f" >&2; exit 2; }; done
  local cwasm_sha
  cwasm_sha=$(verify_manifest_entry "$b/manifest.txt" "$b/$name.cwasm" "$name.cwasm")
  local owner; owner=$(stat -c %u:%g "$root")
  local world profiles profile plugins
  world=$(toml_value "$root/server.toml" world_dir)
  [ -z "$world" ] && [ -f "$root/server.properties" ] && world=$(grep -oP '^level-name=\K.*' "$root/server.properties" | head -1 || true)
  world=${world:-world}
  profiles=$(toml_value "$root/server.toml" profiles_dir); profiles=${profiles:-profiles}
  profile=$(toml_value "$root/server.toml" profile)
  plugins=$(toml_value "$root/server.toml" plugins_dir)
  if [ -z "$plugins" ]; then
    keep "$root/server.toml"
    awk 'BEGIN{done=0} /^\[/ && !done {print "plugins_dir = \"plugins\""; done=1} {print} END{if(!done) print "plugins_dir = \"plugins\""}' \
      "$root/server.toml" > "$root/server.toml.new" && mv "$root/server.toml.new" "$root/server.toml"
    plugins=plugins
    echo 'server.toml: plugins_dir = "plugins"'
  fi
  local pdir=$root/$plugins
  mkdir -p "$pdir/$name"
  for f in "$name.cwasm" "$name.toml"; do
    if ! cmp -s "$b/$f" "$pdir/$f"; then keep "$pdir/$f"; cp "$b/$f" "$pdir/$f"; echo "installed $pdir/$f"; fi
  done
  merge_manifest_entry "$pdir/manifest.txt" "$cwasm_sha" "$name.cwasm"
  verify_manifest_entry "$pdir/manifest.txt" "$pdir/$name.cwasm" "$name.cwasm" >/dev/null
  [ -d "$b/$name" ] && cp -rn "$b/$name/." "$pdir/$name/" && echo "data: $b/$name -> $pdir/$name (existing kept)"
  if [ -d "$root/$world/$name" ]; then
    cp -rn "$root/$world/$name/." "$pdir/$name/"
    echo "migrated: $root/$world/$name -> $pdir/$name (existing kept; the old folder stays)"
  fi
  if [ -n "$profile" ] && [ -f "$root/$profiles/$profile.toml" ]; then
    local pf=$root/$profiles/$profile.toml
    if grep -qE "^mode\s*=\s*\"$name\"" "$pf"; then
      keep "$pf"
      awk -v name="$name" '$0 ~ "^mode[[:space:]]*=[[:space:]]*\"" name "\"" {print "plugins = [\"" name "\"]"; next} {print}' \
        "$pf" > "$pf.new" && mv "$pf.new" "$pf"
      echo "profile: $pf now loads the guest"
    elif ! grep -qE "^plugins\s*=.*\"$name\"" "$pf"; then
      echo "profile $pf neither compiled $name nor loading the guest; left alone" >&2
    fi
  fi
  chown -R "$owner" "$pdir" "$root/server.toml" "$root/$profiles" 2>/dev/null || true
  [ -f "$root/server.properties" ] && chown "$owner" "$root/server.properties" "$root/beichenmc.yml" 2>/dev/null || true
  echo "install: $root ready ($name.cwasm sha256 ${cwasm_sha:0:16})"
}

case ${2:-} in
  bundle)
    co=${3:?checkout required}
    out=${4:?output directory required}
    shift 4
    bundle "$co" "$out" "$@"
    ;;
  install) install_bundle "${3:?server root required}" "${4:?bundle required}" ;;
  *) echo "usage: $0 <name> bundle|install <checkout|server root> <out dir|bundle> [--tier x86_64-v3|x86_64-v4|aarch64] [--keep-unwind]" >&2; exit 2 ;;
esac
