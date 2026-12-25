#!/usr/bin/env bash
# EULA, PII, and clean-room hygiene gate for XBeichen.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

fail=0

# 1. Verify MIT LICENSE exists
if [ ! -f LICENSE ] || ! grep -q "MIT License" LICENSE; then
    echo "FAIL: root MIT LICENSE missing"
    fail=1
fi

# 2. Check tracked files for forbidden Mojang asset extensions/paths
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    bad_files="$(git ls-files | grep -E '(^|/)(vanilla-data|\.vanilla|\.vanilla-cache|en_us\.json|eula\.txt)(/|$)|\.(jar|class|nbt|mca)$' || true)"
    if [ -n "$bad_files" ]; then
        echo "FAIL: forbidden Mojang/EULA files tracked in git:"
        echo "$bad_files"
        fail=1
    fi

    # 3. Verify git author identity has no personal PII
    # Public Rust history also uses the project's collective noreply identity.
    bad_authors="$(git log --format='%an <%ae>' | grep -Fxv -e 'hensito701 <252198132+hensito701@users.noreply.github.com>' -e 'BeichenMC Contributors <noreply@beichen.uhce.top>' || true)"
    if [ -n "$bad_authors" ]; then
        echo "FAIL: non-noreply git author found in history:"
        echo "$bad_authors"
        fail=1
    fi

    # 4. Verify zero forbidden internal references in tracked files
    if [ -n "$(git ls-files)" ]; then
        if git grep -i -E 'espectral\.uhce\.top|espectral' -- ':!tools/check-eula.sh' >/dev/null 2>&1; then
            echo "FAIL: forbidden internal string found in tracked files:"
            git grep -n -i -E 'espectral\.uhce\.top|espectral' -- ':!tools/check-eula.sh'
            fail=1
        fi
    fi
fi

if [ "$fail" -ne 0 ]; then
    exit 1
fi
echo "ok: check-eula & clean-room hygiene passed"
