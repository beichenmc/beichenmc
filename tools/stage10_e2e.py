#!/usr/bin/env python3
"""Stage 10 end-to-end verification suite for XBeichen (MC 26.4 / protocol 778).

Stdlib-only, event-driven verification reusing stage2_e2e, stage4_e2e, and stage5_e2e
helpers without modifying them.

Suites:
  1. Build `xb_probe` & `xbeichen` (--export-rt) and run `xb_probe stage10` survival
     matrix (requiring >= 6/6 passing cases including all 6 mandatory cases)
  2. Live cross-dimension Nether/End portals & Overworld return (PLAY_CB_RESPAWN = 85),
     ray-cast explosion (PLAY_CB_BLOCK_UPDATE = 9 and/or entity motion/health),
     fishing loot roll, and active raid waves + trial vault status
  3. Optional live `beichenmc-proxy` -> `xbeichen` explosion & Overworld->Nether portal
     transfer (--proxy-bin)

Note on MC 26.4 packet IDs (exact match to pkg/xb_proto/):
  - PLAY_CB_BLOCK_UPDATE = 9 (from pkg/xb_proto/play_packets.blood)
  - PLAY_CB_LEVEL_CHUNK_WITH_LIGHT = 47
  - PLAY_CB_RESPAWN = 85 (from pkg/xb_proto/stage5_packets.blood)
  - PLAY_CB_SET_ENTITY_MOTION = 104
  - PLAY_CB_SET_HEALTH = 107

Use --self-test to verify all parsers, CLI builders, and dimension-aware packet
validators offline with no server binary needed.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402
import stage4_e2e as s4  # noqa: E402
import stage5_e2e as s5  # noqa: E402

E2EError = s2.E2EError
REPO_ROOT = s2.REPO_ROOT

# ---------------------------------------------------------------------------
# MC 26.4 (protocol 778) Stage 10 Constants
# (exact match to pkg/xb_proto/play_packets.blood & stage5_packets.blood)
# ---------------------------------------------------------------------------

PLAY_CB_BLOCK_UPDATE = s2.PLAY_CB_BLOCK_UPDATE  # 9
PLAY_CB_LEVEL_CHUNK_WITH_LIGHT = s2.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT  # 47
PLAY_CB_RESPAWN = s5.PLAY_CB_RESPAWN  # 85
PLAY_CB_SECTION_BLOCKS_UPDATE = s2.PLAY_CB_SECTION_BLOCKS_UPDATE  # 87
PLAY_CB_SET_ENTITY_MOTION = s5.PLAY_CB_SET_ENTITY_MOTION  # 104
PLAY_CB_SET_HEALTH = s5.PLAY_CB_SET_HEALTH  # 107

OVERWORLD_SECTIONS = s2.OVERWORLD_SECTIONS  # 24
NETHER_SECTIONS = 16
THE_END_SECTIONS = 16

DIM_OVERWORLD = "minecraft:overworld"
DIM_NETHER = "minecraft:the_nether"
DIM_THE_END = "minecraft:the_end"

DIMENSION_DEFAULT_SECTIONS: dict[str, int] = {
    DIM_OVERWORLD: OVERWORLD_SECTIONS,
    DIM_NETHER: NETHER_SECTIONS,
    DIM_THE_END: THE_END_SECTIONS,
}

DEFAULT_RCON_PASSWORD = "xbtest"
DEFAULT_PROXY_SECRET = "proxy-s10-vel-secret-264"

REQUIRED_STAGE10_CASES: tuple[str, ...] = (
    "nether_portal_8to1_link",
    "end_portal_platform",
    "explosion_raycast_knockback",
    "fishing_open_water_loot",
    "map_state_dirty_rect",
    "raid_waves_and_trial_vault",
)

MIN_STAGE10_CASES = len(REQUIRED_STAGE10_CASES)  # 6

# Probe output regexes (contract shared with xb_probe stage10).
STAGE10_CASE_RE = re.compile(
    r"^stage10_case\s+name=(\S+)\s+pass=(true|false)(?:\s+(.*))?$"
)
STAGE10_SUMMARY_RE = re.compile(r"^stage10_summary\s+passed=(\d+)\s+total=(\d+)\s*$")

# RCON response prefix regexes (contract shared with server-s10).
S10_EXPLODE_PREFIX = "Explode"
S10_PORTAL_PREFIX = "Portal"
S10_FISH_PREFIX = "Fish"
S10_RAID_START_PREFIX = "RaidStarted"
S10_STATUS_PREFIX = "S10Status"

_KV_TOKEN_RE = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)=(.+)$")


# ---------------------------------------------------------------------------
# Helpers: Dimensions, Key=Value Parsing, Command Builders
# ---------------------------------------------------------------------------


def normalize_dimension(raw: str) -> str:
    """Normalize shorthand or namespaced dimension IDs to MC 26.4 ResourceKeys."""
    val = raw.strip().lower()
    if val in ("overworld", "minecraft:overworld"):
        return DIM_OVERWORLD
    if val in ("nether", "the_nether", "minecraft:the_nether"):
        return DIM_NETHER
    if val in ("end", "the_end", "minecraft:the_end"):
        return DIM_THE_END
    return val if ":" in val else f"minecraft:{val}"


def _parse_kv_tokens(text: str, expected_prefix: str) -> dict[str, str]:
    """Parse `<Prefix> key1=val1 key2=val2 ...` into a string dictionary."""
    stripped = text.strip()
    if not stripped:
        raise E2EError(f"empty RCON response (expected prefix {expected_prefix!r})")
    parts = stripped.split()
    if parts[0] != expected_prefix:
        raise E2EError(
            f"unexpected RCON response prefix: got {parts[0]!r}, expected {expected_prefix!r} in {text!r}"
        )
    kv: dict[str, str] = {}
    for tok in parts[1:]:
        m = _KV_TOKEN_RE.match(tok)
        if m is None:
            raise E2EError(f"malformed key=value token {tok!r} in {text!r}")
        kv[m.group(1)] = m.group(2)
    return kv


def _require_key(kv: dict[str, str], key: str, raw: str) -> str:
    if key not in kv:
        raise E2EError(f"missing required field {key!r} in {raw!r}")
    return kv[key]


def _parse_bool(val: str, field_name: str, raw: str) -> bool:
    low = val.lower()
    if low == "true":
        return True
    if low == "false":
        return False
    raise E2EError(f"expected bool for {field_name!r}, got {val!r} in {raw!r}")


def _parse_int(val: str, field_name: str, raw: str) -> int:
    try:
        return int(val)
    except ValueError as exc:
        raise E2EError(f"expected int for {field_name!r}, got {val!r} in {raw!r}") from exc


def _parse_float(val: str, field_name: str, raw: str) -> float:
    try:
        return float(val)
    except ValueError as exc:
        raise E2EError(f"expected float for {field_name!r}, got {val!r} in {raw!r}") from exc


# ---------------------------------------------------------------------------
# Probe & RCON Output Parsers
# ---------------------------------------------------------------------------


def parse_stage10_probe_output(stdout: str) -> dict[str, Any]:
    """Parse and validate `xb_probe stage10` stdout matrix and summary."""
    cases: dict[str, dict[str, Any]] = {}
    summary: Optional[tuple[int, int]] = None

    for raw_line in stdout.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        cm = STAGE10_CASE_RE.match(line)
        if cm is not None:
            name = cm.group(1)
            passed = cm.group(2) == "true"
            extra_str = cm.group(3) or ""
            details: dict[str, str] = {}
            for tok in extra_str.split():
                km = _KV_TOKEN_RE.match(tok)
                if km is not None:
                    details[km.group(1)] = km.group(2)
            cases[name] = {"pass": passed, "details": details, "line": line}
            continue
        sm = STAGE10_SUMMARY_RE.match(line)
        if sm is not None:
            summary = (int(sm.group(1)), int(sm.group(2)))

    if summary is None:
        raise E2EError(
            f"xb_probe stage10 missing 'stage10_summary passed=<N> total=<N>':\n{stdout}"
        )
    passed_n, total_n = summary
    if passed_n < MIN_STAGE10_CASES:
        raise E2EError(
            f"xb_probe stage10 passed={passed_n} < required minimum {MIN_STAGE10_CASES}:\n{stdout}"
        )
    if passed_n != total_n:
        raise E2EError(
            f"xb_probe stage10 not all cases passed: passed={passed_n} total={total_n}:\n{stdout}"
        )
    missing = [name for name in REQUIRED_STAGE10_CASES if name not in cases]
    if missing:
        raise E2EError(f"xb_probe stage10 missing required case(s): {missing}\n{stdout}")
    failed = [name for name, info in cases.items() if not info["pass"]]
    if failed:
        raise E2EError(f"xb_probe stage10 case(s) reported pass=false: {failed}\n{stdout}")

    return {"cases": cases, "passed": passed_n, "total": total_n}


def parse_s10_explode_output(text: str) -> dict[str, Any]:
    """Parse `Explode x=<x> y=<y> z=<z> power=<p> destroyed=<N> affected=<M>`."""
    kv = _parse_kv_tokens(text, S10_EXPLODE_PREFIX)
    return {
        "x": _parse_float(_require_key(kv, "x", text), "x", text),
        "y": _parse_float(_require_key(kv, "y", text), "y", text),
        "z": _parse_float(_require_key(kv, "z", text), "z", text),
        "power": _parse_float(_require_key(kv, "power", text), "power", text),
        "destroyed": _parse_int(_require_key(kv, "destroyed", text), "destroyed", text),
        "affected": _parse_int(kv.get("affected", "0"), "affected", text),
        "raw": kv,
    }


def parse_s10_portal_output(text: str) -> dict[str, Any]:
    """Parse `Portal player=<p> from=<dim> to=<dim> x=<x> y=<y> z=<z> [platform=<bool>]`."""
    kv = _parse_kv_tokens(text, S10_PORTAL_PREFIX)
    return {
        "player": _require_key(kv, "player", text),
        "from_dim": normalize_dimension(_require_key(kv, "from", text)),
        "to_dim": normalize_dimension(_require_key(kv, "to", text)),
        "x": _parse_float(_require_key(kv, "x", text), "x", text),
        "y": _parse_float(_require_key(kv, "y", text), "y", text),
        "z": _parse_float(_require_key(kv, "z", text), "z", text),
        "platform": _parse_bool(kv["platform"], "platform", text) if "platform" in kv else None,
        "raw": kv,
    }


def parse_s10_fish_output(text: str) -> dict[str, Any]:
    """Parse `Fish player=<p> item=<id> count=<N> open_water=<bool>`."""
    kv = _parse_kv_tokens(text, S10_FISH_PREFIX)
    item = _require_key(kv, "item", text)
    if not item or item in ("none", "air", "minecraft:air"):
        raise E2EError(f"s10_fish returned no catch item: {text!r}")
    count = _parse_int(kv.get("count", "1"), "count", text)
    if count < 1:
        raise E2EError(f"s10_fish returned invalid count={count}: {text!r}")
    return {
        "player": _require_key(kv, "player", text),
        "item": item,
        "count": count,
        "open_water": (
            _parse_bool(kv["open_water"], "open_water", text) if "open_water" in kv else None
        ),
        "raw": kv,
    }


def parse_s10_raid_start_output(text: str) -> dict[str, Any]:
    """Parse `RaidStarted id=<N> x=<x> y=<y> z=<z> wave=<W> max_waves=<M> raiders=<R>`."""
    kv = _parse_kv_tokens(text, S10_RAID_START_PREFIX)
    return {
        "id": _parse_int(_require_key(kv, "id", text), "id", text),
        "x": _parse_int(_require_key(kv, "x", text), "x", text),
        "y": _parse_int(_require_key(kv, "y", text), "y", text),
        "z": _parse_int(_require_key(kv, "z", text), "z", text),
        "wave": _parse_int(_require_key(kv, "wave", text), "wave", text),
        "max_waves": _parse_int(kv.get("max_waves", "0"), "max_waves", text),
        "raiders": _parse_int(kv.get("raiders", "0"), "raiders", text),
        "raw": kv,
    }


def parse_s10_status_output(text: str) -> dict[str, Any]:
    """Parse `S10Status raids=<N> raid_wave=<W> trial_vaults=<V> vault_state=<s> [active_maps=<K>] [portals=<P>]`."""
    kv = _parse_kv_tokens(text, S10_STATUS_PREFIX)
    return {
        "raids": _parse_int(_require_key(kv, "raids", text), "raids", text),
        "raid_wave": _parse_int(_require_key(kv, "raid_wave", text), "raid_wave", text),
        "trial_vaults": _parse_int(_require_key(kv, "trial_vaults", text), "trial_vaults", text),
        "vault_state": _require_key(kv, "vault_state", text),
        "active_maps": _parse_int(kv.get("active_maps", "0"), "active_maps", text),
        "portals": _parse_int(kv.get("portals", "0"), "portals", text),
        "raw": kv,
    }


def build_xb_probe_stage10_cmd(probe_bin: str, vanilla_data: Optional[str] = None) -> list[str]:
    cmd = [probe_bin, "stage10"]
    if vanilla_data:
        cmd.extend(["--vanilla-data", vanilla_data])
    return cmd


# ---------------------------------------------------------------------------
# Dimension-Aware Chunk Parsing & Stage10MCClient
# ---------------------------------------------------------------------------


def parse_level_chunk_with_light_dim(
    payload: bytes, dimension: str = DIM_OVERWORLD
) -> dict[str, Any]:
    """Parse MC 26.4 LevelChunkWithLight (id 47) honoring exact dimension section counts.

    Enforces the dimension's canonical section count strictly (overworld=24, nether=16,
    the_end=16) so section-count mismatches fail loudly. Full heightmap, palette,
    block-entity, light, and zero-trailing-bytes checks always apply.
    """
    dim = normalize_dimension(dimension)
    expected = DIMENSION_DEFAULT_SECTIONS.get(dim, OVERWORLD_SECTIONS)
    try:
        parsed = s4.parse_level_chunk_with_light_full(payload, expected_sections=expected)
        parsed["dimension"] = dim
        return parsed
    except (E2EError, EOFError, ValueError) as exc:
        raise E2EError(
            f"LevelChunkWithLight failed validation for dim={dim} (expected sections={expected}): {exc}"
        ) from exc


@dataclass
class Stage10PlayState(s5.Stage5PlayState):
    current_dimension: str = DIM_OVERWORLD
    dimension_chunks_received: dict[str, list[tuple[int, int]]] = field(default_factory=dict)


class Stage10MCClient(s5.Stage5MCClient):
    """MC 26.4 client extending Stage5MCClient with dimension-aware respawn & chunk tracking."""

    def __init__(self, host: str, port: int, name: str, timeout: float = 5.0) -> None:
        super().__init__(host, port, name, timeout=timeout)
        self.play: Stage10PlayState = Stage10PlayState()

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        st = self.play
        if pkt_id == PLAY_CB_RESPAWN:
            rsp = s5.parse_respawn(payload)
            st.respawns.append(rsp)
            st.current_dimension = normalize_dimension(rsp["common"]["dimension"])
            return
        if pkt_id == PLAY_CB_LEVEL_CHUNK_WITH_LIGHT:
            parsed = parse_level_chunk_with_light_dim(payload, st.current_dimension)
            coord = (parsed["x"], parsed["z"])
            st.chunks[coord] = parsed
            st.received_chunks_order.append(coord)
            st.received_chunks_set.add(coord)
            st.dimension_chunks_received.setdefault(st.current_dimension, []).append(coord)
            return
        super().handle_play_packet(pkt_id, payload)


def connect_stage10_player(
    host: str,
    port: int,
    name: str,
    expected_chunks: int = 25,
    timeout: float = 10.0,
) -> Stage10MCClient:
    c = Stage10MCClient(host, port, name, timeout=timeout)
    c.complete_login(forwarding_secret=None, timeout=timeout)
    c.complete_configuration(echo_known_packs=True, timeout=timeout)
    s5.wait_join_survival(c, expected_chunks=expected_chunks)
    return c


# ---------------------------------------------------------------------------
# Shared Live Verification Steps (used by Suite 2 & Suite 3)
# ---------------------------------------------------------------------------


def _assert_explosion_live(client: Stage10MCClient, rcon: s2.RconClient) -> dict[str, Any]:
    # Place Survivor 5.5 blocks away on flat-world surface (y=-60) so the explosion
    # destroys grass/dirt (y=-61..-63) and applies knockback/damage without killing them.
    client.send_move_pos_rot(4.5, -60.0, 5.5, 0.0, 0.0, on_ground=True)
    s5.pump_all_for([client], 0.15)

    bu_idx = len(client.play.block_updates)
    sbu_idx = len(client.play.section_blocks_updates)
    mot_idx = len(client.play.entity_motions)
    hp_idx = len(client.play.health_updates)

    res = parse_s10_explode_output(rcon.exec("s10_explode 4 -60 0 4.0"))
    if res["destroyed"] < 1:
        raise E2EError(f"s10_explode expected destroyed>=1, got {res}")

    def saw_explosion_packet() -> bool:
        st = client.play
        saw_block = len(st.block_updates) > bu_idx or len(st.section_blocks_updates) > sbu_idx
        saw_entity = len(st.entity_motions) > mot_idx or len(st.health_updates) > hp_idx
        return saw_block and saw_entity

    client.pump_until(
        saw_explosion_packet,
        f"{client.name} receives BlockUpdate (id 9)/SectionBlocksUpdate AND entity motion/health from explosion",
        timeout=5.0,
    )
    return res


def _assert_portal_transfer(
    client: Stage10MCClient,
    rcon: s2.RconClient,
    player_name: str,
    target_dim: str,
    *,
    move_from: Optional[tuple[float, float, float]] = None,
    expected_pos: Optional[tuple[float, Optional[float], float]] = None,
    pos_tol: float = 2.0,
    require_fresh_chunks: bool = False,
) -> dict[str, Any]:
    norm_target = normalize_dimension(target_dim)
    if move_from is not None:
        mx, my, mz = move_from
        client.send_move_pos_rot(mx, my, mz, 0.0, 0.0, on_ground=True)
        s5.pump_all_for([client], 0.15)

    rsp_idx = len(client.play.respawns)
    chunk_idx = len(client.play.received_chunks_order)

    res = parse_s10_portal_output(rcon.exec(f"s10_portal {player_name} {target_dim}"))
    if res["to_dim"] != norm_target:
        raise E2EError(
            f"s10_portal target dim mismatch: expected {norm_target!r}, got {res['to_dim']!r} ({res})"
        )

    if expected_pos is not None:
        ex, ey, ez = expected_pos
        if abs(res["x"] - ex) > pos_tol or abs(res["z"] - ez) > pos_tol:
            raise E2EError(
                f"s10_portal {target_dim} coords mismatch: got ({res['x']}, {res['y']}, {res['z']}), "
                f"expected ~({ex}, {ey}, {ez}) tol={pos_tol}"
            )
        if ey is not None and abs(res["y"] - ey) > pos_tol:
            raise E2EError(
                f"s10_portal {target_dim} y mismatch: got y={res['y']}, expected ~{ey} tol={pos_tol}"
            )

    def arrived() -> bool:
        st = client.play
        saw_rsp = any(
            normalize_dimension(r["common"]["dimension"]) == norm_target
            for r in st.respawns[rsp_idx:]
        )
        if not saw_rsp:
            return False
        if require_fresh_chunks:
            return len(st.received_chunks_order) > chunk_idx
        return True

    desc = f"{client.name} receives PLAY_CB_RESPAWN (id 85) for {norm_target}"
    if require_fresh_chunks:
        desc += " and fresh chunks"
    client.pump_until(arrived, desc, timeout=8.0)
    res["fresh_chunks"] = len(client.play.received_chunks_order) - chunk_idx
    return res


def _assert_client_stays_connected(client: Stage10MCClient, rcon: s2.RconClient, tag: str) -> None:
    """Confirm the client connection remains healthy after portal transfer."""
    rcon.exec(f"say {tag}")
    s4.wait_chat_exact_tag(client, tag, timeout=5.0)


# ---------------------------------------------------------------------------
# Suite 1 — Build & `xb_probe stage10` Survival Matrix
# ---------------------------------------------------------------------------


def suite_1_build_and_stage10_probe(
    build_dir: str,
    skip_build: bool,
    vanilla_data: Optional[str],
    xbeichen_bin_override: Optional[str] = None,
    probe_bin_override: Optional[str] = None,
) -> tuple[str, str]:
    os.makedirs(build_dir, exist_ok=True)
    probe_bin = os.path.abspath(probe_bin_override) if probe_bin_override else os.path.join(build_dir, "xb_probe")
    server_bin = os.path.abspath(xbeichen_bin_override) if xbeichen_bin_override else os.path.join(build_dir, "xbeichen")

    if probe_bin_override:
        if not os.path.isfile(probe_bin):
            raise E2EError(f"--probe-bin not found: {probe_bin}")
    elif skip_build:
        if not os.path.isfile(probe_bin):
            raise E2EError(f"--skip-build requested but missing artifact: {probe_bin}")
    else:
        s4.build_xb_probe(probe_bin)

    if xbeichen_bin_override:
        if not os.path.isfile(server_bin):
            raise E2EError(f"--xbeichen-bin not found: {server_bin}")
    elif skip_build:
        if not os.path.isfile(server_bin):
            raise E2EError(f"--skip-build requested but missing artifact: {server_bin}")
    else:
        s2.build_xbeichen(server_bin)

    if skip_build:
        print(f"[build] using xbeichen={server_bin} xb_probe={probe_bin}")

    probe_cmd = build_xb_probe_stage10_cmd(probe_bin, vanilla_data=vanilla_data)
    res = subprocess.run(probe_cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise E2EError(
            f"xb_probe stage10 failed (rc={res.returncode}):\nstdout:\n{res.stdout}\nstderr:\n{res.stderr}"
        )
    summary = parse_stage10_probe_output(res.stdout)
    print(
        f"PASS [Suite 1] xb_probe stage10 survival matrix "
        f"(stage10_summary passed={summary['passed']} total={summary['total']})"
    )
    return server_bin, probe_bin


# ---------------------------------------------------------------------------
# Suite 2 — Live Cross-Dimension Portals, Explosions, Fishing & Raids
# ---------------------------------------------------------------------------


def suite_2_live_survival_portals_explosions_fishing_raids(
    server_bin: str, vanilla_data: Optional[str]
) -> None:
    with tempfile.TemporaryDirectory(prefix="xb_s10_live_") as tmp:
        work_dir = os.path.join(tmp, "work")
        os.makedirs(work_dir, exist_ok=True)
        mp, port, rcon_port, _ = s5.start_xbeichen_s5(
            server_bin,
            work_dir,
            port=0,
            rcon_port=0,
            rcon_password=DEFAULT_RCON_PASSWORD,
            forwarding="none",
            vanilla_data=vanilla_data,
            view_distance=2,
            compression=256,
            accept_eula=True,
        )
        survivor: Optional[Stage10MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            survivor = connect_stage10_player("127.0.0.1", port, "Survivor")
            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)
            s5.parse_xgamemode_output(rcon.exec("xgamemode Survivor survival"))

            # 2a. Ray-cast explosion.
            exp = _assert_explosion_live(survivor, rcon)

            # 2b. Overworld (80, -60, 0) -> Nether (~10, _, 0) 8:1 portal transfer + fresh chunks.
            nether = _assert_portal_transfer(
                survivor,
                rcon,
                "Survivor",
                "nether",
                move_from=(80.5, -60.0, 0.5),
                expected_pos=(10.0, None, 0.0),
                pos_tol=2.0,
                require_fresh_chunks=True,
            )

            # 2c. Nether -> Overworld return via PLAY_CB_RESPAWN.
            _assert_portal_transfer(
                survivor,
                rcon,
                "Survivor",
                "overworld",
                require_fresh_chunks=False,
            )

            # 2d. Overworld -> End portal transfer onto (100, 49, 0) obsidian platform.
            end_res = _assert_portal_transfer(
                survivor,
                rcon,
                "Survivor",
                "the_end",
                expected_pos=(100.0, 49.0, 0.0),
                pos_tol=1.0,
                require_fresh_chunks=False,
            )

            # 2e. Fishing loot roll via xb_loot.
            fish = parse_s10_fish_output(rcon.exec("s10_fish Survivor"))

            # 2f. Raid start & Trial Vault status check.
            raid = parse_s10_raid_start_output(rcon.exec("s10_raid_start 0 -60 0"))
            if raid["wave"] < 1:
                raise E2EError(f"s10_raid_start expected active wave>=1, got {raid}")
            status = parse_s10_status_output(rcon.exec("s10_status"))
            if status["raids"] < 1 or status["raid_wave"] < 1:
                raise E2EError(f"s10_status expected active raid waves, got {status}")
            if status["trial_vaults"] < 0:
                raise E2EError(f"s10_status expected trial_vaults>=0, got {status}")
            if not status["vault_state"]:
                raise E2EError(f"s10_status missing trial vault state, got {status}")

            survivor.close()
            survivor = None
            s4.wait_for_clean_stop(mp, rcon)
            rcon = None
        finally:
            if rcon is not None:
                rcon.close()
            if survivor is not None:
                survivor.close()
            mp.stop()

    print(
        f"PASS [Suite 2] Live Stage 10: explosion (destroyed={exp['destroyed']}), "
        f"Nether 8:1 portal ({nether['x']:.1f},{nether['y']:.1f},{nether['z']:.1f}, "
        f"chunks=+{nether['fresh_chunks']}), Overworld return, "
        f"End platform ({end_res['x']:.1f},{end_res['y']:.1f},{end_res['z']:.1f}), "
        f"fish ({fish['item']} x{fish['count']}), "
        f"raid (wave={status['raid_wave']}/raids={status['raids']}) & "
        f"vault ({status['vault_state']}, count={status['trial_vaults']})"
    )


# ---------------------------------------------------------------------------
# Suite 3 — Optional Live beichenmc-proxy -> xbeichen
# ---------------------------------------------------------------------------


def suite_3_proxy_explosion_and_portal(
    server_bin: str, proxy_bin: str, vanilla_data: Optional[str]
) -> None:
    if not os.path.isfile(proxy_bin):
        raise E2EError(f"proxy binary not found: {proxy_bin}")
    proxy_port = s2.pick_free_loopback_port()

    with tempfile.TemporaryDirectory(prefix="xb_s10_proxy_") as tmp:
        be_work = os.path.join(tmp, "backend")
        px_dir = os.path.join(tmp, "proxy")
        os.makedirs(be_work, exist_ok=True)
        os.makedirs(px_dir, exist_ok=True)

        be_mp, be_port, rcon_port, _ = s5.start_xbeichen_s5(
            server_bin,
            be_work,
            port=0,
            rcon_port=0,
            rcon_password=DEFAULT_RCON_PASSWORD,
            forwarding="modern",
            velocity_secret=DEFAULT_PROXY_SECRET,
            vanilla_data=vanilla_data,
            view_distance=2,
            compression=256,
            accept_eula=True,
        )
        px_mp: Optional[s2.ManagedProcess] = None
        survivor: Optional[Stage10MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            secret_file = os.path.join(px_dir, "forwarding.secret")
            with open(secret_file, "w", encoding="utf-8") as fh:
                fh.write(DEFAULT_PROXY_SECRET)
            os.chmod(secret_file, 0o600)

            cfg_file = os.path.join(px_dir, "velocity.toml")
            with open(cfg_file, "w", encoding="utf-8") as fh:
                fh.write(s2.build_proxy_toml(proxy_port, be_port, secret_file))

            px_cmd = [proxy_bin, "--config", cfg_file, "--accept-eula"]
            if vanilla_data:
                px_cmd.extend(["--data-dir", vanilla_data])
            env = os.environ.copy()
            env["BEICHEN_DISABLE_UPDATE_CHECK"] = "1"
            px_mp = s2.ManagedProcess(
                px_cmd,
                cwd=px_dir,
                env=env,
                ready_regex=s2.PROXY_READY_RE,
                label="beichenmc-proxy",
            )
            px_mp.wait_ready(timeout=20.0)

            survivor = connect_stage10_player("127.0.0.1", proxy_port, "Survivor")
            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)
            s5.parse_xgamemode_output(rcon.exec("xgamemode Survivor survival"))

            exp = _assert_explosion_live(survivor, rcon)
            nether = _assert_portal_transfer(
                survivor,
                rcon,
                "Survivor",
                "nether",
                move_from=(80.5, -60.0, 0.5),
                expected_pos=(10.0, None, 0.0),
                pos_tol=2.0,
                require_fresh_chunks=True,
            )
            _assert_client_stays_connected(survivor, rcon, "s10_proxy_ok")

            survivor.close()
            survivor = None
            s4.wait_for_clean_stop(be_mp, rcon)
            rcon = None
            px_mp.stop()
            px_mp = None
        finally:
            if rcon is not None:
                rcon.close()
            if survivor is not None:
                survivor.close()
            if px_mp is not None:
                px_mp.stop()
            be_mp.stop()

    print(
        f"PASS [Suite 3] Live beichenmc-proxy -> xbeichen: explosion (destroyed={exp['destroyed']}), "
        f"Overworld->Nether portal (chunks=+{nether['fresh_chunks']}) & clean session"
    )


# ---------------------------------------------------------------------------
# Offline Self-Test (zero server required)
# ---------------------------------------------------------------------------


def _expect_e2e_error(fn: Any, label: str) -> None:
    try:
        fn()
    except (E2EError, EOFError, ValueError):
        return
    raise E2EError(f"expected error for negative case: {label}")


def run_self_test() -> None:
    # 1. CLI argument parsing & command builders
    parsed = parse_args(
        [
            "--skip-build",
            "--vanilla-data",
            "/vd",
            "--proxy-bin",
            "/px",
            "--xbeichen-bin",
            "/xb",
            "--probe-bin",
            "/pr",
            "--build-dir",
            "/bd",
            "--keep-tmp",
        ]
    )
    assert parsed.skip_build is True
    assert parsed.vanilla_data == "/vd"
    assert parsed.proxy_bin == "/px"
    assert parsed.xbeichen_bin == "/xb"
    assert parsed.probe_bin == "/pr"
    assert parsed.build_dir == "/bd"
    assert parsed.keep_tmp is True
    assert parsed.self_test is False

    assert build_xb_probe_stage10_cmd("/tmp/xb_probe") == ["/tmp/xb_probe", "stage10"]
    assert build_xb_probe_stage10_cmd("/tmp/xb_probe", "/vd") == [
        "/tmp/xb_probe",
        "stage10",
        "--vanilla-data",
        "/vd",
    ]

    # 2. Packet ID sanity checks against pkg/xb_proto/
    assert PLAY_CB_BLOCK_UPDATE == 9
    assert PLAY_CB_LEVEL_CHUNK_WITH_LIGHT == 47
    assert PLAY_CB_RESPAWN == 85
    assert PLAY_CB_SET_ENTITY_MOTION == 104
    assert PLAY_CB_SET_HEALTH == 107

    # 3. Dimension normalization
    assert normalize_dimension("overworld") == DIM_OVERWORLD
    assert normalize_dimension("minecraft:overworld") == DIM_OVERWORLD
    assert normalize_dimension("nether") == DIM_NETHER
    assert normalize_dimension("the_nether") == DIM_NETHER
    assert normalize_dimension("minecraft:the_nether") == DIM_NETHER
    assert normalize_dimension("end") == DIM_THE_END
    assert normalize_dimension("the_end") == DIM_THE_END
    assert normalize_dimension("minecraft:the_end") == DIM_THE_END

    # 4. xb_probe stage10 matrix parser (positive + negative)
    good_probe = "\n".join(
        [
            "stage10_case name=nether_portal_8to1_link pass=true scale=8",
            "stage10_case name=end_portal_platform pass=true platform=100,49,0",
            "stage10_case name=explosion_raycast_knockback pass=true destroyed=12",
            "stage10_case name=fishing_open_water_loot pass=true open_water=true",
            "stage10_case name=map_state_dirty_rect pass=true dirty_px=16",
            "stage10_case name=raid_waves_and_trial_vault pass=true waves=3",
            "stage10_summary passed=6 total=6",
        ]
    )
    probe_res = parse_stage10_probe_output(good_probe)
    assert probe_res["passed"] == 6 and probe_res["total"] == 6
    assert set(REQUIRED_STAGE10_CASES).issubset(probe_res["cases"].keys())

    # Extra case (>6) allowed as long as passed == total
    extra_probe = good_probe.replace(
        "stage10_summary passed=6 total=6",
        "stage10_case name=trial_vault_ominous pass=true\nstage10_summary passed=7 total=7",
    )
    assert parse_stage10_probe_output(extra_probe)["passed"] == 7

    _expect_e2e_error(
        lambda: parse_stage10_probe_output(
            good_probe.replace("stage10_summary passed=6 total=6", "")
        ),
        "missing summary",
    )
    _expect_e2e_error(
        lambda: parse_stage10_probe_output(
            good_probe.replace("pass=true waves=3", "pass=false waves=3").replace(
                "passed=6 total=6", "passed=5 total=6"
            )
        ),
        "failing case",
    )
    _expect_e2e_error(
        lambda: parse_stage10_probe_output(
            good_probe.replace("name=end_portal_platform pass=true platform=100,49,0\n", "").replace(
                "passed=6 total=6", "passed=5 total=5"
            )
        ),
        "fewer than 6 cases",
    )
    _expect_e2e_error(
        lambda: parse_stage10_probe_output(
            good_probe.replace("name=end_portal_platform", "name=custom_extra_case")
        ),
        "missing required case name",
    )
    _expect_e2e_error(
        lambda: parse_stage10_probe_output(
            good_probe.replace("passed=6 total=6", "passed=6 total=7")
        ),
        "passed != total",
    )

    # 5. RCON parsers (positive + negative)
    exp = parse_s10_explode_output("Explode x=4 y=65 z=0 power=4.0 destroyed=9 affected=1")
    assert exp["destroyed"] == 9 and exp["affected"] == 1 and abs(exp["power"] - 4.0) < 1e-6
    _expect_e2e_error(lambda: parse_s10_explode_output("Boom destroyed=5"), "bad explode prefix")
    _expect_e2e_error(lambda: parse_s10_explode_output("Explode x=4 y=65 z=0 power=4.0"), "missing destroyed")

    pn = parse_s10_portal_output("Portal player=Survivor from=overworld to=the_nether x=10.5 y=64.0 z=0.5 platform=false")
    assert pn["to_dim"] == DIM_NETHER and pn["from_dim"] == DIM_OVERWORLD
    assert abs(pn["x"] - 10.5) < 1e-6 and pn["platform"] is False

    pe = parse_s10_portal_output("Portal player=Survivor from=minecraft:overworld to=minecraft:the_end x=100 y=49 z=0 platform=true")
    assert pe["to_dim"] == DIM_THE_END and pe["x"] == 100.0 and pe["y"] == 49.0 and pe["platform"] is True
    _expect_e2e_error(lambda: parse_s10_portal_output("Portal player=Survivor from=overworld"), "missing to/coords")

    fi = parse_s10_fish_output("Fish player=Survivor item=minecraft:cod count=1 open_water=true")
    assert fi["item"] == "minecraft:cod" and fi["count"] == 1 and fi["open_water"] is True
    _expect_e2e_error(
        lambda: parse_s10_fish_output("Fish player=Survivor item=minecraft:air count=1 open_water=false"),
        "air fishing catch",
    )
    _expect_e2e_error(
        lambda: parse_s10_fish_output("Fish player=Survivor item=minecraft:cod count=0 open_water=true"),
        "zero fish count",
    )

    rs = parse_s10_raid_start_output("RaidStarted id=1 x=0 y=64 z=0 wave=1 max_waves=5 raiders=4")
    assert rs["id"] == 1 and rs["wave"] == 1 and rs["max_waves"] == 5 and rs["raiders"] == 4
    _expect_e2e_error(lambda: parse_s10_raid_start_output("Raid id=1"), "bad raid prefix")

    st_out = parse_s10_status_output(
        "S10Status raids=1 raid_wave=1 trial_vaults=1 vault_state=active active_maps=1 portals=2"
    )
    assert st_out["raids"] == 1 and st_out["raid_wave"] == 1
    assert st_out["trial_vaults"] == 1 and st_out["vault_state"] == "active"
    assert st_out["active_maps"] == 1 and st_out["portals"] == 2
    _expect_e2e_error(
        lambda: parse_s10_status_output("S10Status raids=1 raid_wave=1"),
        "missing trial_vaults/vault_state",
    )

    # 6. Dimension-aware chunk parser & Stage10MCClient tracking
    ow_chunk = s2._encode_chunk_fixture(0, 0, sections=OVERWORLD_SECTIONS)
    assert parse_level_chunk_with_light_dim(ow_chunk, DIM_OVERWORLD)["section_count"] == 24

    nether_chunk = s2._encode_chunk_fixture(1, 0, sections=NETHER_SECTIONS)
    assert parse_level_chunk_with_light_dim(nether_chunk, DIM_NETHER)["section_count"] == 16

    # Section-count mismatches must fail loudly (no silent 16 -> 24 fallback).
    _expect_e2e_error(
        lambda: parse_level_chunk_with_light_dim(ow_chunk, DIM_NETHER),
        "24-section overworld chunk rejected in 16-section nether",
    )
    _expect_e2e_error(
        lambda: parse_level_chunk_with_light_dim(ow_chunk, DIM_THE_END),
        "24-section overworld chunk rejected in 16-section the_end",
    )

    end_chunk = s2._encode_chunk_fixture(6, 0, sections=THE_END_SECTIONS)
    assert parse_level_chunk_with_light_dim(end_chunk, DIM_THE_END)["section_count"] == 16

    _expect_e2e_error(
        lambda: parse_level_chunk_with_light_dim(nether_chunk + b"\x00", DIM_NETHER),
        "trailing byte in nether chunk",
    )

    # In-memory Stage10MCClient packet flow: explosion -> Nether respawn -> chunks -> End respawn
    c = Stage10MCClient.__new__(Stage10MCClient)
    c.name = "SelfTestSurvivor"
    c.play = Stage10PlayState()
    c._action_seq = 0

    bu_w = s2.PacketWriter()
    bu_w.write_position(4, 65, 0)
    bu_w.write_varint(0)
    c.handle_play_packet(PLAY_CB_BLOCK_UPDATE, bu_w.to_bytes())
    c.handle_play_packet(PLAY_CB_SET_ENTITY_MOTION, s5.encode_set_entity_motion(1, 0.2, 0.3, 0.0))
    c.handle_play_packet(PLAY_CB_SET_HEALTH, s5.encode_set_health(14.0, 20, 5.0))
    assert len(c.play.block_updates) == 1
    assert c.play.block_updates[0]["pos"] == (4, 65, 0)
    assert len(c.play.entity_motions) == 1
    assert abs(c.play.health - 14.0) < 1e-4

    nether_rsp = s5.encode_respawn(
        {
            "dimension_type": 1,
            "dimension": DIM_NETHER,
            "game_type": 0,
            "previous_game_type": 0,
            "is_flat": False,
            "last_death_location": None,
            "portal_cooldown": 300,
            "sea_level": 31,
        },
        s5.RESPAWN_KEEP_ALL_DATA,
    )
    c.handle_play_packet(PLAY_CB_RESPAWN, nether_rsp)
    assert c.play.current_dimension == DIM_NETHER
    assert len(c.play.respawns) == 1

    c.handle_play_packet(PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, nether_chunk)
    assert (1, 0) in c.play.received_chunks_set
    assert c.play.dimension_chunks_received[DIM_NETHER] == [(1, 0)]

    end_rsp = s5.encode_respawn(
        {
            "dimension_type": 2,
            "dimension": DIM_THE_END,
            "game_type": 0,
            "previous_game_type": 0,
            "is_flat": False,
            "last_death_location": None,
            "portal_cooldown": 300,
            "sea_level": 0,
        },
        s5.RESPAWN_KEEP_ALL_DATA,
    )
    c.handle_play_packet(PLAY_CB_RESPAWN, end_rsp)
    assert c.play.current_dimension == DIM_THE_END
    c.handle_play_packet(PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, end_chunk)
    assert c.play.dimension_chunks_received[DIM_THE_END] == [(6, 0)]

    print(
        "PASS --self-test: Stage 10 probe matrix parser, RCON parsers, dimension-aware "
        "chunk validator, Stage10MCClient tracking & CLI builders"
    )


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="XBeichen Stage 10 Full Survival & Cross-Dimension E2E suite"
    )
    ap.add_argument("--self-test", action="store_true", help="run offline parser & validator self-tests")
    ap.add_argument(
        "--skip-build",
        action="store_true",
        help="reuse pre-built xb_probe & xbeichen in --build-dir (or repo build/)",
    )
    ap.add_argument("--vanilla-data", default=None, help="optional path to vanilla-data/")
    ap.add_argument("--proxy-bin", default=None, help="optional path to beichenmc-proxy binary")
    ap.add_argument("--xbeichen-bin", default=None, help="explicit path to xbeichen server binary")
    ap.add_argument("--probe-bin", default=None, help="explicit path to xb_probe binary")
    ap.add_argument(
        "--build-dir",
        default=None,
        help="directory for built xb_probe and xbeichen binaries",
    )
    ap.add_argument("--keep-tmp", action="store_true", help="keep temp build directory")
    return ap.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        run_self_test()
        return 0

    vanilla_data = args.vanilla_data
    if vanilla_data is None and os.path.isdir(s2.DEFAULT_VANILLA_DATA):
        vanilla_data = s2.DEFAULT_VANILLA_DATA

    tmp_obj: Optional[tempfile.TemporaryDirectory[str]] = None
    try:
        if args.build_dir:
            build_dir = os.path.abspath(args.build_dir)
        elif args.skip_build:
            build_dir = os.path.join(REPO_ROOT, "build")
        elif args.keep_tmp:
            build_dir = tempfile.mkdtemp(prefix="xb_s10_build_")
            print(f"[tmp] keeping build artifacts in {build_dir}")
        else:
            tmp_obj = tempfile.TemporaryDirectory(prefix="xb_s10_build_")
            build_dir = tmp_obj.name

        server_bin, _probe_bin = suite_1_build_and_stage10_probe(
            build_dir,
            skip_build=args.skip_build,
            vanilla_data=vanilla_data,
            xbeichen_bin_override=args.xbeichen_bin,
            probe_bin_override=args.probe_bin,
        )
        suite_2_live_survival_portals_explosions_fishing_raids(server_bin, vanilla_data)
        if args.proxy_bin:
            suite_3_proxy_explosion_and_portal(server_bin, args.proxy_bin, vanilla_data)
        else:
            print("SKIP [Suite 3] --proxy-bin not provided")
    finally:
        if tmp_obj is not None:
            tmp_obj.cleanup()
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except E2EError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        raise SystemExit(1)
