#!/usr/bin/env bash
# Marrow-style architecture gate for XBeichen.
# Checks:
#   (a) Strict acyclic Package Tier DAG across pkg/*, plugins/*, apps/*
#       (and parses spikes/*/package.blood cleanly for manifest integrity).
#   (b) Plugin capability isolation: every plugins/*/package.blood declares caps: [].
#   (c) Monolith LOC hygiene: zero stage*_bridge.blood, server.blood,
#       hot_restart_*.blood, or new files > 3,000 LOC (small ratcheted allowlist
#       for untouched pre-existing legacy files only).
#   (d) Blood lint check: `blood lint pkg/xb_server pkg/xb_net` with 0 warnings/errors.
#
# Usage:
#   tools/check-arch.sh [--skip-loc] [--skip-lint] [--strict-advice] [--root DIR] [--self-test]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
DEFAULT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

ROOT="$DEFAULT_ROOT"
SKIP_LOC=0
SKIP_LINT=0
STRICT_ADVICE=0
SELF_TEST=0

while [ $# -gt 0 ]; do
    case "$1" in
        --skip-loc)
            SKIP_LOC=1
            shift
            ;;
        --skip-lint)
            SKIP_LINT=1
            shift
            ;;
        --strict-advice)
            STRICT_ADVICE=1
            shift
            ;;
        --root)
            if [ $# -lt 2 ]; then
                echo "error: --root requires a directory argument" >&2
                exit 2
            fi
            ROOT="$2"
            shift 2
            ;;
        --self-test)
            SELF_TEST=1
            shift
            ;;
        -h|--help)
            sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "error: unknown flag '$1'" >&2
            exit 2
            ;;
    esac
done

TMP_LINT_DB=""
cleanup() {
    if [ -n "$TMP_LINT_DB" ] && [ -d "$TMP_LINT_DB" ]; then
        rm -rf "$TMP_LINT_DB"
    fi
}
trap cleanup EXIT

if [ "$SELF_TEST" -eq 1 ]; then
    ARCH_SCRIPT="$0" python3 - <<'PY'
import os, shutil, subprocess, sys, tempfile, textwrap

arch_script = os.environ["ARCH_SCRIPT"]

def run_gate(root, skip_loc=False, skip_lint=True):
    cmd = [arch_script, "--root", root]
    if skip_loc:
        cmd.append("--skip-loc")
    if skip_lint:
        cmd.append("--skip-lint")
    return subprocess.run(cmd, capture_output=True, text=True, check=False)

def write_file(base, rel, content):
    path = os.path.join(base, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(textwrap.dedent(content).lstrip("\n"))

def make_valid_fixture(root):
    write_file(root, "pkg/xb_compat/package.blood", """
        Package {
            name: "xb_compat"
            version: "0.1.0"
        }
    """)
    write_file(root, "pkg/xb_api/package.blood", """
        Package {
            name: "xb_api"
            version: "0.1.0"
            deps: [
                Dep { name: "xb_compat", caps: [] } // inner brackets must parse cleanly
            ]
        }
    """)
    write_file(root, "pkg/xb_world_core/package.blood", """
        Package {
            name: "xb_world_core"
            version: "0.1.0"
            deps: [
                Dep { name: "xb_compat" }
            ]
        }
    """)
    write_file(root, "pkg/xb_server/package.blood", """
        Package {
            name: "xb_server"
            version: "0.1.0"
            deps: [
                Dep { name: "xb_api", caps: [] }
                Dep { name: "xb_world_core" }
                Dep { name: "xb_demo_static", caps: [] }
            ]
        }
    """)
    write_file(root, "plugins/xb_demo_static/package.blood", """
        Package {
            name: "xb_demo_static"
            version: "0.1.0"
            caps: []
            deps: [
                Dep { name: "xb_api", caps: [] }
            ]
        }
    """)
    write_file(root, "apps/xbeichen/package.blood", """
        Package {
            name: "xbeichen"
            version: "0.1.0"
            entry: "xbeichen.main"
            deps: [
                Dep { name: "xb_server" }
            ]
        }
    """)
    write_file(root, "spikes/spike_demo/package.blood", """
        Package {
            name: "spike_demo"
            version: "0.1.0"
            deps: [
                Dep { name: "xb_api", caps: [] }
            ]
        }
    """)
    write_file(root, "pkg/xb_server/server.blood", "fn ok() -> i32 { 0 }\n")

failures = []
def expect(name, proc, should_pass, must_contain=None):
    ok = (proc.returncode == 0) == should_pass
    if ok and must_contain and must_contain not in (proc.stdout + proc.stderr):
        ok = False
    if ok:
        print(f"  PASS  {name}")
    else:
        print(f"  FAIL  {name} (rc={proc.returncode}, expected_pass={should_pass}, must_contain={must_contain!r})")
        print(proc.stdout)
        print(proc.stderr)
        failures.append(name)

base = tempfile.mkdtemp(prefix="xb_arch_selftest_")
try:
    # 1. Valid fixture with inner Dep { caps: [] } brackets
    d1 = os.path.join(base, "valid")
    make_valid_fixture(d1)
    expect("valid fixture + nested Dep caps: []", run_gate(d1), True, "OVERALL: PASS")

    # 2. Cycle detection (same-tier cycle between xb_api and xb_net)
    d2 = os.path.join(base, "cycle")
    make_valid_fixture(d2)
    write_file(d2, "pkg/xb_api/package.blood", """
        Package {
            name: "xb_api"
            version: "0.1.0"
            deps: [ Dep { name: "xb_net", caps: [] } ]
        }
    """)
    write_file(d2, "pkg/xb_net/package.blood", """
        Package {
            name: "xb_net"
            version: "0.1.0"
            deps: [ Dep { name: "xb_api", caps: [] } ]
        }
    """)
    expect("cycle detection", run_gate(d2), False, "cycle")

    # 3. Upward-tier dependency detection (Tier 0 -> Tier 4)
    d3 = os.path.join(base, "upward")
    make_valid_fixture(d3)
    write_file(d3, "pkg/xb_compat/package.blood", """
        Package {
            name: "xb_compat"
            version: "0.1.0"
            deps: [ Dep { name: "xb_server" } ]
        }
    """)
    expect("upward-tier dep detection", run_gate(d3), False, "upward")

    # 4. Unassigned pkg/* detection
    d4 = os.path.join(base, "unassigned")
    make_valid_fixture(d4)
    write_file(d4, "pkg/xb_mystery/package.blood", """
        Package {
            name: "xb_mystery"
            version: "0.1.0"
        }
    """)
    expect("unassigned package detection", run_gate(d4), False, "unassigned")

    # 5. Non-empty plugin caps detection
    d5 = os.path.join(base, "nonempty_caps")
    make_valid_fixture(d5)
    write_file(d5, "plugins/xb_demo_static/package.blood", """
        Package {
            name: "xb_demo_static"
            version: "0.1.0"
            caps: [Fs, Net]
            deps: [ Dep { name: "xb_api", caps: [] } ]
        }
    """)
    expect("non-empty plugin caps detection", run_gate(d5), False, "non-empty caps")

    # 6. Missing plugin caps (must NOT be fooled by Dep { caps: [] }!)
    d6 = os.path.join(base, "missing_caps")
    make_valid_fixture(d6)
    write_file(d6, "plugins/xb_demo_static/package.blood", """
        Package {
            name: "xb_demo_static"
            version: "0.1.0"
            deps: [ Dep { name: "xb_api", caps: [] } ]
        }
    """)
    expect("missing plugin caps (not fooled by Dep caps)", run_gate(d6), False, "missing caps")

    # 7. stage*_bridge.blood > 3000 LOC detection
    d7 = os.path.join(base, "stage_loc")
    make_valid_fixture(d7)
    write_file(d7, "pkg/xb_server/stage9_bridge.blood", "// line\n" * 3005)
    expect("stage*_bridge.blood > 3000 LOC", run_gate(d7), False, "stage9_bridge.blood")

    # 8. New non-allowlisted file > 3000 LOC detection
    d8 = os.path.join(base, "new_loc")
    make_valid_fixture(d8)
    write_file(d8, "pkg/xb_world_core/giant_new.blood", "// line\n" * 3001)
    expect("new file > 3000 LOC", run_gate(d8), False, "giant_new.blood")

    # 9. Grandfathered legacy file allowed at/under ratchet, rejected above ratchet
    d9 = os.path.join(base, "legacy_ok")
    make_valid_fixture(d9)
    write_file(d9, "pkg/xb_server/commands_extra.blood", "// line\n" * 3500)
    expect("grandfathered legacy within ratchet", run_gate(d9), True, "OVERALL: PASS")

    d10 = os.path.join(base, "legacy_grow")
    make_valid_fixture(d10)
    write_file(d10, "pkg/xb_server/commands_extra.blood", "// line\n" * 6000)
    expect("grandfathered legacy exceeding ratchet", run_gate(d10), False, "commands_extra.blood")
finally:
    shutil.rmtree(base, ignore_errors=True)

if failures:
    print(f"SELF-TEST FAILED: {failures}")
    sys.exit(1)
print("SELF-TEST OK (10/10 cases passed)")
PY
    exit 0
fi

# Run gates (a), (b), (c) via embedded stdlib-only Python parser, then (d) blood lint.
set +e
python3 - "$ROOT" "$SKIP_LOC" <<'PY'
import glob
import os
import re
import sys

root = os.path.abspath(sys.argv[1])
skip_loc = sys.argv[2] == "1"

# Explicit acyclic Package Tier assignments.
# Lower tiers may never depend on higher tiers; same-tier edges are allowed only if acyclic.
TIER_MAP = {
    # Tier 0: Core / math / rng / compat / ABI / FFI leaf / telemetry primitives
    "xb_compat": 0,
    "xb_math": 0,
    "xb_rng": 0,
    "xb_native_abi": 0,
    "xb_tui": 0,
    "xb_profiler": 0,
    "xb_replay": 0,
    "xb_datapack": 0,
    "xb_hot_restart": 0,
    "xb_http_tls": 0,
    # Tier 1: Wire / NBT / data / registries / proto / net / rcon / config / extract / plugin API & loader
    "xb_nbt": 1,
    "xb_data": 1,
    "xb_synced_reg": 1,
    "xb_proto": 1,
    "xb_net": 1,
    "xb_rcon": 1,
    "xb_config": 1,
    "xb_extract": 1,
    "xb_api": 1,
    "xb_mod": 1,
    "xb_plugins": 1,
    # Tier 2: World core / Anvil / light / rules / world sim / worldgen noise / entity / menu
    "xb_world_core": 2,
    "xb_anvil": 2,
    "xb_light": 2,
    "xb_rules": 2,
    "xb_world_sim": 2,
    "xb_worldgen_noise": 2,
    "xb_entity": 2,
    "xb_menu": 2,
    # Tier 3: Domain engines (all plugins/* are automatically assigned Tier 3 below)
    "xb_advancements": 3,
    "xb_ai": 3,
    "xb_block_entities": 3,
    "xb_blocks": 3,
    "xb_combat": 3,
    "xb_commands": 3,
    "xb_fluids": 3,
    "xb_loot": 3,
    "xb_mobs": 3,
    "xb_player": 3,
    "xb_redstone": 3,
    "xb_survival": 3,
    "xb_worldgen": 3,
    # Tier 4: Server orchestration & native host
    "xb_server": 4,
    "xb_native_host": 4,
    # Tier 5: Applications / binaries
    "xbeichen": 5,
    "xb_pregen": 5,
    "xb_probe": 5,
    "xb_seedmap": 5,
}

MAX_LOC = 3000

# Ratcheted allowlist ONLY for untouched pre-existing legacy files outside the
# stage*_bridge / server / hot_restart_* refactor slice. Files may shrink freely
# but must never grow past their recorded baseline LOC.
# NEVER add stage*_bridge.blood, server.blood, hot_restart_*.blood, or new files here.
GRANDFATHERED_XB_SERVER = {
    "pkg/xb_server/commands_extra.blood": 5739,
    "pkg/xb_server/world_interact.blood": 5688,
    "pkg/xb_server/plugin_bridge.blood": 5171,
    "pkg/xb_server/pvp_bridge.blood": 5099,
    "pkg/xb_server/mob_smp.blood": 4753,
    "pkg/xb_server/persistence_bridge.blood": 4268,
}

GRANDFATHERED_OTHER_LEGACY = {
    "pkg/xb_commands/brigadier.blood": 10761,
    "pkg/xb_blocks/block_update.blood": 8694,
    "pkg/xb_menu/menu_engine.blood": 7634,
    "pkg/xb_proto/component_wire.blood": 5277,
    "pkg/xb_blocks/tree_growth.blood": 5130,
    "pkg/xb_light/engine.blood": 4183,
    "apps/xb_probe/main.blood": 3929,
    "pkg/xb_native_abi/protocol.blood": 3722,
    "pkg/xb_blocks/placement.blood": 3349,
    "pkg/xb_net/live.blood": 3016,
}

LEGACY_LOC_RATCHET = {**GRANDFATHERED_XB_SERVER, **GRANDFATHERED_OTHER_LEGACY}

# ---------------------------------------------------------------------------
# Proper comment/string-aware nested-bracket parser for package.blood
# ---------------------------------------------------------------------------

def strip_comments(text: str) -> str:
    out = []
    i = 0
    n = len(text)
    in_str = False
    while i < n:
        c = text[i]
        if in_str:
            out.append(c)
            if c == "\\" and i + 1 < n:
                out.append(text[i + 1])
                i += 2
                continue
            if c == '"':
                in_str = False
            i += 1
        elif c == '"':
            in_str = True
            out.append(c)
            i += 1
        elif c == "/" and i + 1 < n and text[i + 1] == "/":
            while i < n and text[i] != "\n":
                i += 1
        elif c == "/" and i + 1 < n and text[i + 1] == "*":
            i += 2
            while i + 1 < n and not (text[i] == "*" and text[i + 1] == "/"):
                if text[i] == "\n":
                    out.append("\n")
                i += 1
            i += 2
        else:
            out.append(c)
            i += 1
    return "".join(out)

def find_matching(text: str, start: int, open_ch: str, close_ch: str) -> int:
    depth = 0
    i = start
    n = len(text)
    in_str = False
    while i < n:
        c = text[i]
        if in_str:
            if c == "\\" and i + 1 < n:
                i += 2
                continue
            if c == '"':
                in_str = False
        else:
            if c == '"':
                in_str = True
            elif c == open_ch:
                depth += 1
            elif c == close_ch:
                depth -= 1
                if depth == 0:
                    return i
        i += 1
    raise ValueError(f"unmatched '{open_ch}' at offset {start}")

def iter_top_level_fields(body: str):
    """Yield (key, value_start_idx) for depth-0 `key:` entries inside a struct body."""
    i = 0
    n = len(body)
    depth = 0
    in_str = False
    while i < n:
        c = body[i]
        if in_str:
            if c == "\\" and i + 1 < n:
                i += 2
                continue
            if c == '"':
                in_str = False
            i += 1
            continue
        if c == '"':
            in_str = True
            i += 1
            continue
        if c in "{[(":
            depth += 1
            i += 1
            continue
        if c in "}])":
            depth -= 1
            if depth < 0:
                raise ValueError(f"unexpected closing '{c}' at offset {i}")
            i += 1
            continue
        if depth == 0 and (c.isalpha() or c == "_"):
            j = i
            while j < n and (body[j].isalnum() or body[j] == "_"):
                j += 1
            key = body[i:j]
            k = j
            while k < n and body[k].isspace():
                k += 1
            if k < n and body[k] == ":":
                yield key, k + 1
                i = k + 1
                continue
            i = j
            continue
        i += 1

def parse_string_literal(text: str, pos: int):
    while pos < len(text) and text[pos].isspace():
        pos += 1
    if pos >= len(text) or text[pos] != '"':
        raise ValueError(f"expected string literal at offset {pos}")
    end = pos + 1
    chars = []
    while end < len(text):
        c = text[end]
        if c == "\\" and end + 1 < len(text):
            chars.append(text[end + 1])
            end += 2
            continue
        if c == '"':
            return "".join(chars), end + 1
        chars.append(c)
        end += 1
    raise ValueError(f"unterminated string literal at offset {pos}")

def parse_dep_list(body: str, pos: int):
    """Parse `[ Dep { ... } ... ]` using nested bracket matching."""
    while pos < len(body) and body[pos].isspace():
        pos += 1
    if pos >= len(body) or body[pos] != "[":
        raise ValueError(f"expected '[' for deps list at offset {pos}")
    end = find_matching(body, pos, "[", "]")
    inner = body[pos + 1 : end]
    deps = []
    i = 0
    n = len(inner)
    while i < n:
        while i < n and (inner[i].isspace() or inner[i] == ","):
            i += 1
        if i >= n:
            break
        if inner.startswith("Dep", i) and (i + 3 >= n or not (inner[i + 3].isalnum() or inner[i + 3] == "_")):
            j = i + 3
            while j < n and inner[j].isspace():
                j += 1
            if j >= n or inner[j] != "{":
                raise ValueError(f"expected '{{' after Dep at offset {j}")
            dep_end = find_matching(inner, j, "{", "}")
            dep_body = inner[j + 1 : dep_end]
            dep_name = None
            dep_source = None
            dep_caps = None
            for dk, dv in iter_top_level_fields(dep_body):
                if dk == "name":
                    dep_name, _ = parse_string_literal(dep_body, dv)
                elif dk == "source":
                    s = dv
                    while s < len(dep_body) and dep_body[s].isspace():
                        s += 1
                    e = s
                    while e < len(dep_body) and (dep_body[e].isalnum() or dep_body[e] in "._"):
                        e += 1
                    dep_source = dep_body[s:e]
                elif dk == "caps":
                    s = dv
                    while s < len(dep_body) and dep_body[s].isspace():
                        s += 1
                    if s < len(dep_body) and dep_body[s] == "[":
                        ce = find_matching(dep_body, s, "[", "]")
                        dep_caps = dep_body[s + 1 : ce].strip()
            if dep_name is None:
                raise ValueError(f"Dep block missing name: {dep_body!r}")
            deps.append({"name": dep_name, "source": dep_source, "caps": dep_caps})
            i = dep_end + 1
        else:
            raise ValueError(f"unexpected token in deps list near: {inner[i:i+24]!r}")
    return deps

def parse_package_manifest(path: str):
    with open(path, "r", encoding="utf-8") as fh:
        raw = fh.read()
    clean = strip_comments(raw)
    m = re.search(r"\bPackage\s*\{", clean)
    if not m:
        raise ValueError("missing top-level `Package { ... }`")
    brace_start = m.end() - 1
    brace_end = find_matching(clean, brace_start, "{", "}")
    body = clean[brace_start + 1 : brace_end]

    name = None
    deps = []
    test_deps = []
    has_caps = False
    caps_raw = None

    for key, val_pos in iter_top_level_fields(body):
        if key == "name":
            name, _ = parse_string_literal(body, val_pos)
        elif key == "deps":
            deps = parse_dep_list(body, val_pos)
        elif key == "test_deps":
            test_deps = parse_dep_list(body, val_pos)
        elif key == "caps":
            has_caps = True
            s = val_pos
            while s < len(body) and body[s].isspace():
                s += 1
            if s >= len(body) or body[s] != "[":
                raise ValueError("top-level `caps:` must be a bracketed list")
            ce = find_matching(body, s, "[", "]")
            caps_raw = body[s + 1 : ce].strip()

    if not name:
        raise ValueError("Package block missing `name`")
    return {
        "name": name,
        "deps": deps,
        "test_deps": test_deps,
        "has_caps": has_caps,
        "caps_raw": caps_raw,
        "path": os.path.relpath(path, root).replace("\\", "/"),
    }

# ---------------------------------------------------------------------------
# Parse all manifests (pkg/*, plugins/*, apps/*, spikes/*)
# ---------------------------------------------------------------------------

parse_errors = []
manifests = {}   # pkg/*, plugins/*, apps/*
spikes = {}      # spikes/*

for group, pat in [
    ("pkg", "pkg/*/package.blood"),
    ("plugins", "plugins/*/package.blood"),
    ("apps", "apps/*/package.blood"),
    ("spikes", "spikes/*/package.blood"),
]:
    for path in sorted(glob.glob(os.path.join(root, pat))):
        rel = os.path.relpath(path, root).replace("\\", "/")
        try:
            info = parse_package_manifest(path)
            info["group"] = group
            if group == "spikes":
                spikes[info["name"]] = info
            else:
                if info["name"] in manifests:
                    parse_errors.append(f"duplicate package name '{info['name']}': {rel}")
                manifests[info["name"]] = info
        except Exception as exc:
            parse_errors.append(f"{rel}: {exc}")

# ---------------------------------------------------------------------------
# Gate (a): Strict acyclic Package Tier DAG across pkg/*, plugins/*, apps/*
# ---------------------------------------------------------------------------

tier_errors = []
unassigned = []
upward_deps = []
unknown_workspace_deps = []
same_tier_edges = []

tier_map = dict(TIER_MAP)
for pkg_name, info in manifests.items():
    if info["group"] == "plugins" and pkg_name not in tier_map:
        tier_map[pkg_name] = 3

for pkg_name, info in sorted(manifests.items()):
    if pkg_name not in tier_map:
        unassigned.append(f"{pkg_name} ({info['path']})")

graph = {}
edge_count = 0
for pkg_name, info in sorted(manifests.items()):
    ws_deps = []
    for dep in info["deps"]:
        src = dep["source"]
        if src is not None and src != ".Workspace":
            continue
        target = dep["name"]
        ws_deps.append(target)
        edge_count += 1
        if target not in manifests:
            unknown_workspace_deps.append(f"{pkg_name} -> {target} ({info['path']})")
            continue
        if pkg_name in tier_map and target in tier_map:
            t_from = tier_map[pkg_name]
            t_to = tier_map[target]
            if t_to > t_from:
                upward_deps.append(f"{pkg_name} (T{t_from}) -> {target} (T{t_to})")
            elif t_to == t_from:
                same_tier_edges.append(f"{pkg_name} -> {target} (T{t_from})")
    graph[pkg_name] = ws_deps

# DFS cycle detection over workspace edges
WHITE, GRAY, BLACK = 0, 1, 2
color = {k: WHITE for k in graph}
stack = []
cycles = []
seen_cycles = set()

def dfs(u: str):
    color[u] = GRAY
    stack.append(u)
    for v in graph.get(u, []):
        if v not in color:
            continue
        if color[v] == GRAY:
            idx = stack.index(v)
            cyc = stack[idx:] + [v]
            key = tuple(cyc[:-1])
            min_rot = min(key[i:] + key[:i] for i in range(len(key)))
            if min_rot not in seen_cycles:
                seen_cycles.add(min_rot)
                cycles.append(" -> ".join(cyc))
        elif color[v] == WHITE:
            dfs(v)
    stack.pop()
    color[u] = BLACK

for node in sorted(graph):
    if color[node] == WHITE:
        dfs(node)

for e in parse_errors:
    tier_errors.append(f"manifest parse error: {e}")
for u in unassigned:
    tier_errors.append(f"unassigned package (add to TIER_MAP): {u}")
for d in unknown_workspace_deps:
    tier_errors.append(f"unknown workspace dependency: {d}")
for c in cycles:
    tier_errors.append(f"dependency cycle: {c}")
for u in upward_deps:
    tier_errors.append(f"upward-tier dependency: {u}")

dag_ok = len(tier_errors) == 0

# ---------------------------------------------------------------------------
# Gate (b): Plugin capability isolation (`caps: []` mandatory on plugins/*)
# ---------------------------------------------------------------------------

plugin_errors = []
plugin_count = 0
for pkg_name, info in sorted(manifests.items()):
    if info["group"] != "plugins":
        continue
    plugin_count += 1
    if not info["has_caps"]:
        plugin_errors.append(f"{info['path']}: missing caps: [] declaration")
    elif info["caps_raw"] != "":
        plugin_errors.append(f"{info['path']}: non-empty caps: [{info['caps_raw']}] (must be [])")

caps_ok = len(plugin_errors) == 0 and len(parse_errors) == 0

# ---------------------------------------------------------------------------
# Gate (c): Monolith LOC hygiene
# ---------------------------------------------------------------------------

loc_errors = []
loc_files_checked = 0
loc_legacy_within = 0

if not skip_loc:
    for top in ("pkg", "plugins", "apps"):
        top_dir = os.path.join(root, top)
        if not os.path.isdir(top_dir):
            continue
        for dirpath, _, filenames in os.walk(top_dir):
            for fn in sorted(filenames):
                if not fn.endswith(".blood") or fn == "package.blood":
                    continue
                full = os.path.join(dirpath, fn)
                rel = os.path.relpath(full, root).replace("\\", "/")
                with open(full, "r", encoding="utf-8", errors="replace") as fh:
                    loc = sum(1 for _ in fh)
                loc_files_checked += 1
                if loc <= MAX_LOC:
                    continue
                is_stage_bridge = bool(re.match(r"^pkg/xb_server/stage\d+_bridge\.blood$", rel))
                is_core_monolith = rel == "pkg/xb_server/server.blood" or bool(
                    re.match(r"^pkg/xb_server/hot_restart_.*\.blood$", rel)
                )
                if is_stage_bridge or is_core_monolith:
                    loc_errors.append(f"{rel}: {loc} LOC (> {MAX_LOC}, must be split <= {MAX_LOC})")
                elif rel in LEGACY_LOC_RATCHET:
                    cap = LEGACY_LOC_RATCHET[rel]
                    if loc > cap:
                        loc_errors.append(f"{rel}: {loc} LOC (exceeds legacy ratchet {cap})")
                    else:
                        loc_legacy_within += 1
                else:
                    loc_errors.append(f"{rel}: {loc} LOC (> {MAX_LOC}, unallowlisted)")

loc_ok = True if skip_loc else (len(loc_errors) == 0)

# ---------------------------------------------------------------------------
# Summary output for Gates (a), (b), (c)
# ---------------------------------------------------------------------------

def badge(ok: bool, skipped: bool = False) -> str:
    if skipped:
        return "SKIP"
    return "PASS" if ok else "FAIL"

print("=== XBeichen Architecture Gate (tools/check-arch.sh) ===")
print(f"  [a] Tier DAG        : {badge(dag_ok)}  (packages={len(manifests)}, spikes_parsed={len(spikes)}, edges={edge_count}, same_tier={len(same_tier_edges)}, cycles={len(cycles)}, upward={len(upward_deps)}, unassigned={len(unassigned)})")
print(f"  [b] Plugin caps: [] : {badge(caps_ok)}  (plugins={plugin_count}, violations={len(plugin_errors)})")
if skip_loc:
    print("  [c] Monolith LOC    : SKIP  (--skip-loc)")
else:
    print(f"  [c] Monolith LOC    : {badge(loc_ok)}  (files={loc_files_checked}, max={MAX_LOC}, violations={len(loc_errors)}, grandfathered_ok={loc_legacy_within})")

for label, errs in [
    ("DAG", tier_errors),
    ("CAPS", plugin_errors),
    ("LOC", loc_errors),
]:
    if errs:
        print(f"--- {label} violations ({len(errs)}) ---")
        for e in errs:
            print(f"  - {e}")

sys.exit(0 if (dag_ok and caps_ok and loc_ok) else 1)
PY
PY_RC=$?
set -e

# ---------------------------------------------------------------------------
# Gate (d): Blood lint check on pkg/xb_server pkg/xb_net
# ---------------------------------------------------------------------------
LINT_RC=0
if [ "$SKIP_LINT" -eq 1 ]; then
    echo "  [d] Blood lint      : SKIP  (--skip-lint)"
else
    if ! command -v blood >/dev/null 2>&1; then
        echo "  [d] Blood lint      : FAIL  (blood CLI not found on PATH)"
        LINT_RC=1
    else
        if [ -z "${BLOOD_DB:-}" ]; then
            TMP_LINT_DB="$(mktemp -d /tmp/xb_arch_lint_db_XXXXXX)"
            export BLOOD_DB="$TMP_LINT_DB"
        fi
        LINT_TARGETS=()
        for t in pkg/xb_server pkg/xb_net; do
            if [ -d "$ROOT/$t" ]; then
                LINT_TARGETS+=("$t")
            fi
        done
        if [ "${#LINT_TARGETS[@]}" -eq 0 ]; then
            echo "  [d] Blood lint      : SKIP  (no target dirs under $ROOT)"
        else
            LINT_OUT="$(mktemp /tmp/xb_arch_lint_out_XXXXXX.json)"
            LINT_ERR="$(mktemp /tmp/xb_arch_lint_err_XXXXXX.log)"
            set +e
            (cd "$ROOT" && blood lint --format json "${LINT_TARGETS[@]}" >"$LINT_OUT" 2>"$LINT_ERR")
            CMD_RC=$?
            set -e
            set +e
            python3 - "$LINT_OUT" "$LINT_ERR" "$CMD_RC" "$STRICT_ADVICE" <<'PY'
import json, sys

out_path, err_path, cmd_rc_s, strict_s = sys.argv[1:5]
cmd_rc = int(cmd_rc_s)
strict_advice = strict_s == "1"

raw_out = open(out_path, "r", encoding="utf-8", errors="replace").read().strip()
raw_err = open(err_path, "r", encoding="utf-8", errors="replace").read().strip()

warnings = 0
errors = 0
advice = 0
details = []

if raw_out:
    try:
        data = json.loads(raw_out)
        warnings = int(data.get("warnings", 0))
        advice = int(data.get("advice", 0))
        diags = data.get("diagnostics") or []
        findings = data.get("findings") or []
        diag_errors = 0
        diag_warnings = 0
        for d in diags:
            sev = str(d.get("severity", d.get("level", ""))).lower()
            if sev == "error":
                diag_errors += 1
            elif sev == "warning":
                diag_warnings += 1
        errors = diag_errors
        if warnings == 0:
            warnings = diag_warnings
        items = findings if findings else diags
        for f in items:
            sev = str(f.get("severity", f.get("level", "warning"))).lower()
            if sev == "error" and not diags:
                errors += 1
            elif sev == "warning" and warnings == 0:
                warnings += 1
            if sev in ("error", "warning") or (strict_advice and sev == "advice"):
                if len(details) < 30:
                    who = f.get("def_name") or f.get("symbol") or f.get("file") or f.get("path") or "?"
                    rule = f.get("rule") or f.get("code") or ""
                    tag = f" ({rule})" if rule else ""
                    details.append(f"[{sev}] {who}{tag}: {f.get('message', '')}")
    except json.JSONDecodeError:
        errors += 1
        details.append(f"non-JSON blood lint stdout: {raw_out[:300]}")
elif cmd_rc != 0:
    errors += 1

ok = (cmd_rc == 0) and (warnings == 0) and (errors == 0) and (not strict_advice or advice == 0)
status = "PASS" if ok else "FAIL"
print(f"  [d] Blood lint      : {status}  (rc={cmd_rc}, errors={errors}, warnings={warnings}, advice={advice})")
if not ok:
    if raw_err:
        print(f"--- LINT stderr ---\n{raw_err[:1200]}")
    if details:
        print(f"--- LINT findings (showing {len(details)}) ---")
        for line in details:
            print(f"  - {line}")
sys.exit(0 if ok else 1)
PY
            LINT_RC=$?
            set -e
            rm -f "$LINT_OUT" "$LINT_ERR"
        fi
    fi
fi

if [ "$PY_RC" -eq 0 ] && [ "$LINT_RC" -eq 0 ]; then
    echo "OVERALL: PASS"
    exit 0
else
    echo "OVERALL: FAIL"
    exit 1
fi
