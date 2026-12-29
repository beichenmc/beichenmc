#!/usr/bin/env bash
# Source checks live in the tier/capability gate. For a built host additionally
# check that each hot image can bind to this specific exported Blood runtime.
set -euo pipefail
root=$(cd -- "$(dirname -- "$0")/.." && pwd)
case $# in
    0) exec "$root/tools/check-arch.sh" --skip-lint ;;
    1) echo 'usage: plugin_guard.sh [HOST PLUGIN.so ...]' >&2; exit 2 ;;
esac
host=$1
shift
export LC_ALL=C
symbols=$(mktemp -d)
trap 'rm -rf -- "$symbols"' EXIT
nm -D --defined-only -- "$host" | awk '{print $NF}' | sort -u > "$symbols/host"
grep -Eq '^(__blood_|blood_rt_)' "$symbols/host" || { echo 'Missing host Blood runtime; build with --export-rt' >&2; exit 1; }
for image in "$@"; do
    nm -D --defined-only -- "$image" | awk '$2 == "T" {print $NF}' > "$symbols/functions"
    grep -Fxq xb_plugin_on_event "$symbols/functions" || { echo "Missing plugin entry: $image" >&2; exit 1; }
    nm -D --undefined-only -- "$image" | awk '$1 == "U" && $2 ~ /^(__blood_|blood_rt_|\.)/ {print $2}' | sort -u > "$symbols/imports"
    missing=$(comm -23 "$symbols/imports" "$symbols/host")
    if [[ -n $missing ]]; then
        printf 'Unresolved host runtime imports for %s:\n%s\n' "$image" "$missing" >&2
        exit 1
    fi
done
printf 'ok: %d plugin entry points and host runtime imports\n' "$#"
