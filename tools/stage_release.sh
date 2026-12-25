#!/usr/bin/env bash
# Release bundler for BeichenMC (Blood 0.0.23).
#
# Builds:
#   - xbeichen host binary (--release --export-rt xbeichen.main)
#   - xb_pregen CLI binary (--release xb_pregen.main)
#   - All 27 built-in MIT Pure-Blood hot-reload plugins (--release --emit dylib)
#
# Verifies:
#   - Dynamic plugin entry symbol exports (xb_plugin_on_event)
#   - Host runtime symbol exports (--export-rt)
#   - No embedded build/home paths in released binaries/plugins
#   - Zero Mojang/EULA assets inside the packaged tarball
#   - ./tools/check-eula.sh passes
#   - SHA256SUMS generated and verified
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

MIT_PLUGINS=(
    xb_perms
    xb_chat
    xb_chatcolor
    xb_anvilcolors
    xb_cmdhide
    xb_startcommands
    xb_sit
    xb_vanish
    xb_feather
    xb_voice
    xb_invwatch
    xb_invrollback
    xb_blocklog
    xb_builder
    xb_basics
    xb_teams
    xb_tab
    xb_worlds
    xb_npcs
    xb_menus
    xb_customcmd
    xb_combattag
    xb_regions
    xb_claims
    xb_holograms
    xb_graves
    xb_discordbridge
)

VERSION=""
OUT_DIR="dist/release"
ARCH=""
SKIP_BUILD=0
BIN_DIR=""
DO_STRIP=1
KEEP_STAGING=0
SKIP_PATH_CHECK=0

usage() {
    cat <<'USAGE'
usage: tools/stage_release.sh [options]
  --version VER       Release version label (default: git describe or dev-<sha>)
  --out DIR           Output directory for tarball and SHA256SUMS (default: dist/release)
  --arch LABEL        Platform label in archive name (default: linux-<uname -m>)
  --skip-build        Package prebuilt artifacts from --bin-dir instead of compiling
  --bin-dir DIR       Directory containing prebuilt xbeichen, xb_pregen, and plugins/*.so
  --no-strip          Do not run `strip --strip-unneeded` on binaries and plugins
  --keep-staging      Keep the unpacked staging directory alongside the tarball
  --skip-path-check   Downgrade embedded build/home path check from error to warning
  -h, --help          Show this help
USAGE
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version) [ "$#" -ge 2 ] || { echo "FAIL: --version requires a value" >&2; exit 1; }; VERSION="$2"; shift 2 ;;
        --out) [ "$#" -ge 2 ] || { echo "FAIL: --out requires a value" >&2; exit 1; }; OUT_DIR="$2"; shift 2 ;;
        --arch) [ "$#" -ge 2 ] || { echo "FAIL: --arch requires a value" >&2; exit 1; }; ARCH="$2"; shift 2 ;;
        --skip-build) SKIP_BUILD=1; shift ;;
        --bin-dir) [ "$#" -ge 2 ] || { echo "FAIL: --bin-dir requires a value" >&2; exit 1; }; BIN_DIR="$2"; shift 2 ;;
        --no-strip) DO_STRIP=0; shift ;;
        --keep-staging) KEEP_STAGING=1; shift ;;
        --skip-path-check) SKIP_PATH_CHECK=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "FAIL: unknown option: $1" >&2; usage >&2; exit 1 ;;
    esac
done

if [ -z "$VERSION" ]; then
    VERSION="$(git describe --tags --always --dirty 2>/dev/null || echo "dev")"
fi

if [ -z "$ARCH" ]; then
    os_name="$(uname -s | tr '[:upper:]' '[:lower:]')"
    mach="$(uname -m)"
    ARCH="${os_name}-${mach}"
fi

# Sanitize archive filename tokens.
if ! [[ "$VERSION" =~ ^[A-Za-z0-9._+-]+$ ]]; then
    echo "FAIL: invalid --version label: $VERSION" >&2
    exit 1
fi
if ! [[ "$ARCH" =~ ^[A-Za-z0-9._-]+$ ]]; then
    echo "FAIL: invalid --arch label: $ARCH" >&2
    exit 1
fi

case "$OUT_DIR" in
    /*) ;;
    *) OUT_DIR="$ROOT/$OUT_DIR" ;;
esac
mkdir -p "$OUT_DIR"

BUNDLE_NAME="beichenmc-${VERSION}-${ARCH}"
STAGING_DIR="$OUT_DIR/$BUNDLE_NAME"
TARBALL="$OUT_DIR/${BUNDLE_NAME}.tar.gz"
SUMS_FILE="$OUT_DIR/SHA256SUMS"

rm -rf "$STAGING_DIR" "$TARBALL"
mkdir -p "$STAGING_DIR/plugins"

BLOOD_ARGS=()
if [ -n "${BLOOD_DB:-}" ]; then
    BLOOD_ARGS+=("--db" "$BLOOD_DB")
fi

if [ "$SKIP_BUILD" -eq 0 ]; then
    if ! command -v blood >/dev/null 2>&1; then
        echo "FAIL: blood compiler not found on PATH" >&2
        exit 1
    fi
    echo "=== Building BeichenMC release bundle ($BUNDLE_NAME) ==="
    echo "blood version: $(blood --version)"

    echo "[1/3] Building xbeichen (--release --export-rt)..."
    blood "${BLOOD_ARGS[@]}" build --release --export-rt xbeichen.main -o "$STAGING_DIR/xbeichen"

    echo "[2/3] Building xb_pregen (--release)..."
    blood "${BLOOD_ARGS[@]}" build --release xb_pregen.main -o "$STAGING_DIR/xb_pregen"

    echo "[3/3] Building ${#MIT_PLUGINS[@]} MIT Pure-Blood hot-reload plugins (--release --emit dylib)..."
    idx=0
    for plugin in "${MIT_PLUGINS[@]}"; do
        idx=$((idx + 1))
        so_out="$STAGING_DIR/plugins/${plugin}.so"
        if [ ! -f "plugins/${plugin}/main.blood" ]; then
            echo "FAIL: missing plugin source plugins/${plugin}/main.blood" >&2
            exit 1
        fi
        printf '  (%2d/%2d) %s\n' "$idx" "${#MIT_PLUGINS[@]}" "$plugin"
        blood "${BLOOD_ARGS[@]}" build --release --emit dylib \
            --state-type xb_api.HotPluginContext \
            "${plugin}.on_event" \
            -o "$so_out"
    done
else
    if [ -z "$BIN_DIR" ]; then
        echo "FAIL: --skip-build requires --bin-dir DIR" >&2
        exit 1
    fi
    echo "=== Packaging prebuilt artifacts from $BIN_DIR ($BUNDLE_NAME) ==="
    cp -f "$BIN_DIR/xbeichen" "$STAGING_DIR/xbeichen"
    cp -f "$BIN_DIR/xb_pregen" "$STAGING_DIR/xb_pregen"
    for plugin in "${MIT_PLUGINS[@]}"; do
        src_so="$BIN_DIR/plugins/${plugin}.so"
        if [ ! -f "$src_so" ]; then
            echo "FAIL: missing prebuilt plugin: $src_so" >&2
            exit 1
        fi
        cp -f "$src_so" "$STAGING_DIR/plugins/${plugin}.so"
    done
fi

chmod 0755 "$STAGING_DIR/xbeichen" "$STAGING_DIR/xb_pregen" "$STAGING_DIR"/plugins/*.so

# Strip debug/local symbols while preserving .dynsym required by --export-rt and plugins.
if [ "$DO_STRIP" -eq 1 ]; then
    if command -v strip >/dev/null 2>&1; then
        echo "=== Stripping unneeded symbols (preserving .dynsym) ==="
        strip --strip-unneeded "$STAGING_DIR/xbeichen" "$STAGING_DIR/xb_pregen" "$STAGING_DIR"/plugins/*.so
    else
        echo "WARN: strip not found; leaving binaries unstripped" >&2
    fi
fi

# Verify exported symbols on host and every plugin.
if command -v nm >/dev/null 2>&1; then
    echo "=== Verifying dynamic exports ==="
    if ! nm -D --defined-only "$STAGING_DIR/xbeichen" | grep -E ' (_*blood_rt_|xb_hot_)' >/dev/null; then
        echo "FAIL: missing runtime exports in xbeichen" >&2
        exit 1
    fi
    for plugin in "${MIT_PLUGINS[@]}"; do
        so_path="$STAGING_DIR/plugins/${plugin}.so"
        if ! nm -D --defined-only "$so_path" | grep -E ' xb_plugin_on_event$' >/dev/null; then
            echo "FAIL: plugin $plugin missing exported symbol xb_plugin_on_event" >&2
            exit 1
        fi
    done
    echo "ok: all ${#MIT_PLUGINS[@]} plugins export xb_plugin_on_event"
else
    echo "WARN: nm not found; skipping export symbol verification" >&2
fi

# Check binaries and plugins for leaked local build/home paths.
if command -v strings >/dev/null 2>&1; then
    echo "=== Checking binaries for leaked build/home paths ==="
    path_leaks=0
    leak_re="(/home/|/Users/|$(printf '%s' "$ROOT" | sed 's/[.[\*^$()+?{|\\]/\\&/g'))"
    if [ -n "${HOME:-}" ] && [ "$HOME" != "/" ]; then
        esc_home="$(printf '%s' "$HOME" | sed 's/[.[\*^$()+?{|\\]/\\&/g')"
        leak_re="${leak_re}|${esc_home}"
    fi
    for bin in "$STAGING_DIR/xbeichen" "$STAGING_DIR/xb_pregen" "$STAGING_DIR"/plugins/*.so; do
        hits="$(strings "$bin" | grep -E "$leak_re" | head -n 5 || true)"
        if [ -n "$hits" ]; then
            path_leaks=$((path_leaks + 1))
            echo "LEAK in $(basename "$bin"):" >&2
            echo "$hits" | sed 's/^/  /' >&2
        fi
    done
    if [ "$path_leaks" -gt 0 ]; then
        if [ "$SKIP_PATH_CHECK" -eq 1 ]; then
            echo "WARN: $path_leaks artifact(s) contain build/home path strings (--skip-path-check set)" >&2
        else
            echo "FAIL: $path_leaks artifact(s) contain leaked build/home path strings" >&2
            exit 1
        fi
    else
        echo "ok: zero build/home paths found in binaries and plugins"
    fi
else
    echo "WARN: strings not found; skipping build/home path check" >&2
fi

# Include repository documentation and license files.
for doc in LICENSE README.md CHANGELOG.md; do
    if [ -f "$ROOT/$doc" ]; then
        cp -f "$ROOT/$doc" "$STAGING_DIR/$doc"
    fi
done

echo "=== Packaging $TARBALL ==="
tar --owner=0 --group=0 --numeric-owner -C "$OUT_DIR" -czf "$TARBALL" "$BUNDLE_NAME"

# Verify zero Mojang / EULA-restricted assets inside the archive.
echo "=== Verifying archive contents (zero Mojang assets) ==="
bad_entries="$(tar -tzf "$TARBALL" | grep -E '(^|/)(vanilla-data|\.vanilla|\.vanilla-cache|en_us\.json|eula\.txt)(/|$)|\.(jar|class|nbt|mca|mcr|mcc)$' || true)"
if [ -n "$bad_entries" ]; then
    echo "FAIL: forbidden Mojang/EULA entries detected in tarball:" >&2
    echo "$bad_entries" >&2
    rm -f "$TARBALL"
    exit 1
fi

# Confirm expected entry count in archive.
so_count="$(tar -tzf "$TARBALL" | grep -cE '/plugins/[^/]+\.so$' || true)"
if [ "$so_count" -ne "${#MIT_PLUGINS[@]}" ]; then
    echo "FAIL: expected ${#MIT_PLUGINS[@]} plugins in tarball, found $so_count" >&2
    rm -f "$TARBALL"
    exit 1
fi

# Run EULA / clean-room hygiene gate on repo.
echo "=== Running ./tools/check-eula.sh ==="
./tools/check-eula.sh

# Write and verify SHA256SUMS.
(
    cd "$OUT_DIR"
    sha256sum "$(basename "$TARBALL")" > "$SUMS_FILE"
    sha256sum -c "$SUMS_FILE"
)

if [ "$KEEP_STAGING" -eq 0 ]; then
    rm -rf "$STAGING_DIR"
fi

echo "=== Release staged successfully ==="
ls -lh "$TARBALL" "$SUMS_FILE"
cat "$SUMS_FILE"
