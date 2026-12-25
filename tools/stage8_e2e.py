#!/usr/bin/env python3
"""Stage 8 end-to-end verification suite for XBeichen (MC 26.4 / protocol 778).

Stdlib-only, event-driven verification reusing stage2_e2e, stage4_e2e, and
stage5_e2e helpers without modifying them.

Contract defined & verified by this suite:
  1. `xb_probe stage8 [--vanilla-data <dir>]` stdout lines:
       stage8_case name=<name> pass=<true|false> [k=v ...]
       perf_500_mobs mspt=<float> mobs=500 [k=v ...]
       stage8_summary passed=<N> total=<N> [k=v ...]
     Expected cases (>= 6, passed == total, mspt < 50.0):
       - astar_obstacles_doors
       - mob_ai_chase_attack
       - creeper_fuse_and_loot
       - villager_trade_restock
       - natural_spawn_mobcap
       - perf_500_mobs_tick
  2. Live RCON commands on `xbeichen`:
       summon <entity_type> <x> <y> <z>
         -> Summoned new <display name> (entity id is read back from s8_mobs)
       s8_mobs
         -> mobs count=<N>
            mob id=<eid> type=<entity_type> x=<x> y=<y> z=<z> hp=<hp> [k=v ...]
            (optional loot/item entries: `type=minecraft:item` or `item id=...`)
       s8_kill_mob <eid>
         -> Killed mob id=<eid> type=<entity_type> drops=<N>

Suites:
  1. Build (or reuse) `xb_probe` & `xbeichen` and run `xb_probe stage8` parity
     + 500-mob MSPT (< 50.0 ms) performance gate
  2. Live mob summoning (`minecraft:zombie`, `minecraft:villager`), `AddEntity`
     wire delivery, AI chase toward player, `s8_kill_mob`, count drop & `xb_loot`
     drop spawn verification
  3. Optional live `beichenmc-proxy` -> `xbeichen` mob summoning (`zombie`, `cow`)
     and `AddEntity` delivery check (`--proxy-bin`)

Use --self-test to verify all parsers, packet codecs, Stage8MCClient tracking,
and CLI builders offline with no server binary needed.
"""

from __future__ import annotations

import argparse
import math
import os
import re
import subprocess
import sys
import tempfile
import time
import uuid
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

# Re-export MC 26.4 (protocol 778) packet IDs used by Stage 8 verification.
PLAY_CB_ADD_ENTITY = s2.PLAY_CB_ADD_ENTITY  # 1
PLAY_CB_ENTITY_POSITION_SYNC = s2.PLAY_CB_ENTITY_POSITION_SYNC  # 36
PLAY_CB_MOVE_ENTITY_POS = s2.PLAY_CB_MOVE_ENTITY_POS  # 55
PLAY_CB_MOVE_ENTITY_POS_ROT = s2.PLAY_CB_MOVE_ENTITY_POS_ROT  # 56
PLAY_CB_REMOVE_ENTITIES = s2.PLAY_CB_REMOVE_ENTITIES  # 79
PLAY_CB_TELEPORT_ENTITY = s2.PLAY_CB_TELEPORT_ENTITY  # 129

DEFAULT_RCON_PASSWORD = s5.DEFAULT_RCON_PASSWORD
DEFAULT_PROXY_SECRET = "proxy-s8-vel-secret-264"

MAX_500_MOBS_MSPT = 50.0
REQUIRED_PERF_MOB_COUNT = 500
MIN_STAGE8_CASES = 6

EXPECTED_STAGE8_CASES = (
    "astar_obstacles_doors",
    "mob_ai_chase_attack",
    "creeper_fuse_and_loot",
    "villager_trade_restock",
    "natural_spawn_mobcap",
    "perf_500_mobs_tick",
)

# `xb_probe stage8` output regexes.
STAGE8_CASE_RE = re.compile(
    r"^stage8_case\s+name=(\S+)\s+pass=(true|false)(?:\s+(.*))?$"
)
PERF_500_MOBS_RE = re.compile(
    r"^perf_500_mobs\s+mspt=([-+]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][-+]?\d+)?|nan|inf|-inf)\s+mobs=(\d+)(?:\s+(.*))?$",
    re.IGNORECASE,
)
STAGE8_SUMMARY_RE = re.compile(
    r"^stage8_summary\s+passed=(\d+)\s+total=(\d+)(?:\s+(.*))?$"
)

# RCON output regexes.
SUMMON_PREFIX = "Summoned new "
S8_MOBS_HEADER_RE = re.compile(r"^mobs\s+count=(\d+)(?:\s+(.*))?$")
S8_MOB_LINE_RE = re.compile(
    r"^mob\s+id=(\d+)\s+type=(\S+)\s+"
    r"x=([-+]?\d+(?:\.\d+)?)\s+y=([-+]?\d+(?:\.\d+)?)\s+z=([-+]?\d+(?:\.\d+)?)\s+"
    r"hp=([-+]?\d+(?:\.\d+)?)(?:\s+(.*))?$"
)
S8_ITEM_LINE_RE = re.compile(
    r"^item\s+id=(\d+)\s+type=(\S+)\s+"
    r"x=([-+]?\d+(?:\.\d+)?)\s+y=([-+]?\d+(?:\.\d+)?)\s+z=([-+]?\d+(?:\.\d+)?)(?:\s+(.*))?$"
)
S8_KILL_MOB_RE = re.compile(
    r"^Killed\s+mob\s+id=(\d+)\s+type=(\S+)\s+drops=(\d+)(?:\s+(.*))?$"
)


# ---------------------------------------------------------------------------
# Helpers & Wire Encoders (for offline self-test)
# ---------------------------------------------------------------------------


def _parse_kv_tail(tail: Optional[str]) -> dict[str, str]:
    out: dict[str, str] = {}
    if not tail:
        return out
    for tok in tail.split():
        if "=" in tok:
            k, v = tok.split("=", 1)
            out[k] = v
    return out


def normalize_entity_type(entity_type: str) -> str:
    return entity_type if ":" in entity_type else f"minecraft:{entity_type}"


def horizontal_distance(a: tuple[float, float, float], b: tuple[float, float, float]) -> float:
    return math.hypot(a[0] - b[0], a[2] - b[2])


def distance_3d(a: tuple[float, float, float], b: tuple[float, float, float]) -> float:
    return math.sqrt((a[0] - b[0]) ** 2 + (a[1] - b[1]) ** 2 + (a[2] - b[2]) ** 2)


def encode_add_entity(
    entity_id: int,
    entity_uuid: uuid.UUID,
    entity_type: int,
    x: float,
    y: float,
    z: float,
    vx: float = 0.0,
    vy: float = 0.0,
    vz: float = 0.0,
    x_rot: int = 0,
    y_rot: int = 0,
    y_head_rot: int = 0,
    data: int = 0,
) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    w.write_uuid(entity_uuid)
    w.write_varint(entity_type)
    w.write_f64_be(x)
    w.write_f64_be(y)
    w.write_f64_be(z)
    s5.write_lp_vec3(vx, vy, vz, w)
    w.write_u8(x_rot)
    w.write_u8(y_rot)
    w.write_u8(y_head_rot)
    w.write_varint(data)
    return w.to_bytes()


def encode_move_entity_pos(
    entity_id: int, dx: float, dy: float, dz: float, on_ground: bool = True
) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    w.write_varint(1 if on_ground else 0)  # step_count = 0
    w.write_i16_be(int(round(dx * 4096.0)))
    w.write_i16_be(int(round(dy * 4096.0)))
    w.write_i16_be(int(round(dz * 4096.0)))
    return w.to_bytes()


def encode_teleport_entity(
    entity_id: int,
    x: float,
    y: float,
    z: float,
    dx: float = 0.0,
    dy: float = 0.0,
    dz: float = 0.0,
    y_rot: float = 0.0,
    x_rot: float = 0.0,
    relatives: int = 0,
    on_ground: bool = True,
) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    w.write_f64_be(x)
    w.write_f64_be(y)
    w.write_f64_be(z)
    w.write_f64_be(dx)
    w.write_f64_be(dy)
    w.write_f64_be(dz)
    w.write_f32_be(y_rot)
    w.write_f32_be(x_rot)
    w.write_i32_be(relatives)
    w.write_bool(on_ground)
    return w.to_bytes()


def encode_remove_entities(entity_ids: list[int]) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(len(entity_ids))
    for eid in entity_ids:
        w.write_varint(eid)
    return w.to_bytes()


# ---------------------------------------------------------------------------
# Stage 8 Play State & Client
# ---------------------------------------------------------------------------


@dataclass
class Stage8PlayState(s5.Stage5PlayState):
    add_entity_events: list[dict[str, Any]] = field(default_factory=list)
    move_entity_events: list[dict[str, Any]] = field(default_factory=list)
    remove_entity_events: list[int] = field(default_factory=list)


class Stage8MCClient(s5.Stage5MCClient):
    """MC 26.4 client extending Stage5MCClient with ordered entity event logs."""

    def __init__(self, host: str, port: int, name: str, timeout: float = 5.0) -> None:
        super().__init__(host, port, name, timeout=timeout)
        self.play: Stage8PlayState = Stage8PlayState()

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        st = self.play
        if pkt_id == PLAY_CB_ADD_ENTITY:
            ent = s2.parse_add_entity(payload)
            st.added_entities[ent["id"]] = ent
            st.entity_positions[ent["id"]] = (ent["x"], ent["y"], ent["z"])
            st.add_entity_events.append(ent)
            return
        if pkt_id == PLAY_CB_ENTITY_POSITION_SYNC:
            sync = s2.parse_entity_position_sync(payload)
            pos = (sync["x"], sync["y"], sync["z"])
            st.entity_positions[sync["id"]] = pos
            st.move_entity_events.append({"kind": "position_sync", "id": sync["id"], "pos": pos})
            return
        if pkt_id == PLAY_CB_TELEPORT_ENTITY:
            tp = s2.parse_teleport_entity(payload)
            pos = (tp["x"], tp["y"], tp["z"])
            st.entity_positions[tp["id"]] = pos
            st.move_entity_events.append({"kind": "teleport", "id": tp["id"], "pos": pos})
            return
        if pkt_id == PLAY_CB_MOVE_ENTITY_POS:
            mv = s2.parse_move_entity_delta(payload, has_rot=False)
            cur = st.entity_positions.get(mv["id"], (0.0, 0.0, 0.0))
            pos = (cur[0] + mv["dx"], cur[1] + mv["dy"], cur[2] + mv["dz"])
            st.entity_positions[mv["id"]] = pos
            st.move_entity_events.append({"kind": "move_pos", "id": mv["id"], "pos": pos})
            return
        if pkt_id == PLAY_CB_MOVE_ENTITY_POS_ROT:
            mv = s2.parse_move_entity_delta(payload, has_rot=True)
            cur = st.entity_positions.get(mv["id"], (0.0, 0.0, 0.0))
            pos = (cur[0] + mv["dx"], cur[1] + mv["dy"], cur[2] + mv["dz"])
            st.entity_positions[mv["id"]] = pos
            st.move_entity_events.append({"kind": "move_pos_rot", "id": mv["id"], "pos": pos})
            return
        if pkt_id == PLAY_CB_REMOVE_ENTITIES:
            ids = s2.parse_remove_entities(payload)
            st.removed_entities.extend(ids)
            st.remove_entity_events.extend(ids)
            return
        super().handle_play_packet(pkt_id, payload)


def connect_stage8_player(
    host: str,
    port: int,
    name: str,
    expected_chunks: int = 25,
    timeout: float = 10.0,
) -> Stage8MCClient:
    c = Stage8MCClient(host, port, name, timeout=timeout)
    c.complete_login(forwarding_secret=None, timeout=timeout)
    c.complete_configuration(echo_known_packs=True, timeout=timeout)
    s5.wait_join_survival(c, expected_chunks=expected_chunks)
    return c


# ---------------------------------------------------------------------------
# Probe & RCON Parsers
# ---------------------------------------------------------------------------


def parse_stage8_probe_output(stdout: str) -> dict[str, Any]:
    cases: dict[str, dict[str, Any]] = {}
    perf: Optional[dict[str, Any]] = None
    summary: Optional[dict[str, Any]] = None

    for raw_line in stdout.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        m_case = STAGE8_CASE_RE.match(line)
        if m_case:
            name = m_case.group(1)
            if name in cases:
                raise E2EError(f"duplicate stage8_case line for {name!r}")
            cases[name] = {
                "name": name,
                "pass": m_case.group(2) == "true",
                "meta": _parse_kv_tail(m_case.group(3)),
            }
            continue
        m_perf = PERF_500_MOBS_RE.match(line)
        if m_perf:
            if perf is not None:
                raise E2EError("duplicate perf_500_mobs line in xb_probe stage8 output")
            perf = {
                "mspt": float(m_perf.group(1)),
                "mobs": int(m_perf.group(2)),
                "meta": _parse_kv_tail(m_perf.group(3)),
            }
            continue
        m_sum = STAGE8_SUMMARY_RE.match(line)
        if m_sum:
            if summary is not None:
                raise E2EError("duplicate stage8_summary line in xb_probe stage8 output")
            summary = {
                "passed": int(m_sum.group(1)),
                "total": int(m_sum.group(2)),
                "meta": _parse_kv_tail(m_sum.group(3)),
            }

    if summary is None:
        raise E2EError(f"missing stage8_summary line in output:\n{stdout}")
    if perf is None:
        raise E2EError(f"missing perf_500_mobs line in output:\n{stdout}")

    passed = summary["passed"]
    total = summary["total"]
    if passed < MIN_STAGE8_CASES:
        raise E2EError(
            f"stage8_summary passed={passed} < required minimum {MIN_STAGE8_CASES}"
        )
    if passed != total:
        raise E2EError(f"stage8_summary mismatch: passed={passed} != total={total}")

    if len(cases) != total:
        raise E2EError(
            f"stage8_case line count {len(cases)} != stage8_summary total={total}"
        )
    failed_cases = sorted(name for name, rec in cases.items() if not rec["pass"])
    if failed_cases:
        raise E2EError(f"stage8 cases failed: {failed_cases}")
    missing_cases = [name for name in EXPECTED_STAGE8_CASES if name not in cases]
    if missing_cases:
        raise E2EError(f"missing expected stage8 cases: {missing_cases}")

    if perf["mobs"] != REQUIRED_PERF_MOB_COUNT:
        raise E2EError(
            f"perf_500_mobs mobs={perf['mobs']} != required {REQUIRED_PERF_MOB_COUNT}"
        )
    mspt = perf["mspt"]
    if not math.isfinite(mspt) or mspt < 0.0 or mspt >= MAX_500_MOBS_MSPT:
        raise E2EError(
            f"perf_500_mobs mspt={mspt} violates gate (0.0 <= mspt < {MAX_500_MOBS_MSPT})"
        )

    return {"cases": cases, "perf": perf, "summary": summary}


def parse_summon_reply(text: str) -> str:
    """Validates vanilla `/summon` feedback ("Summoned new <display name>")."""
    line = text.strip()
    if not line.startswith(SUMMON_PREFIX) or len(line) <= len(SUMMON_PREFIX):
        raise E2EError(f"unexpected summon RCON output: {text!r}")
    return line[len(SUMMON_PREFIX):]


def pick_new_mob(
    before: dict[str, Any], after: dict[str, Any], etype: str, x: float, y: float, z: float
) -> dict[str, Any]:
    """Finds the entity id of a fresh summon from `s8_mobs` snapshots."""
    etype = normalize_entity_type(etype)
    old_ids = {m["id"] for m in before["mobs"]}
    cands = [m for m in after["mobs"] if m["id"] not in old_ids and m["type"] == etype]
    if not cands:
        raise E2EError(f"freshly summoned {etype} not found in s8_mobs: {after}")
    ex, ez = x + 0.5, z + 0.5
    return min(cands, key=lambda m: abs(m["x"] - ex) + abs(m["z"] - ez))


def summon_and_locate(
    rcon: Any, cmd: str, etype: str, x: float, y: float, z: float
) -> dict[str, Any]:
    """Runs `/summon` and locates the new entity id via `s8_mobs`."""
    before = parse_s8_mobs_output(rcon.exec("s8_mobs"))
    parse_summon_reply(rcon.exec(cmd))
    after = parse_s8_mobs_output(rcon.exec("s8_mobs"))
    return pick_new_mob(before, after, etype, x, y, z)


def parse_s8_mobs_output(text: str) -> dict[str, Any]:
    lines = [ln.strip() for ln in text.splitlines() if ln.strip()]
    if not lines:
        raise E2EError("empty s8_mobs RCON output")
    m_hdr = S8_MOBS_HEADER_RE.match(lines[0])
    if m_hdr is None:
        raise E2EError(f"unexpected s8_mobs header: {lines[0]!r}")
    declared_count = int(m_hdr.group(1))
    mobs: list[dict[str, Any]] = []
    items: list[dict[str, Any]] = []

    for line in lines[1:]:
        m_mob = S8_MOB_LINE_RE.match(line)
        if m_mob is not None:
            etype = normalize_entity_type(m_mob.group(2))
            entry = {
                "id": int(m_mob.group(1)),
                "type": etype,
                "x": float(m_mob.group(3)),
                "y": float(m_mob.group(4)),
                "z": float(m_mob.group(5)),
                "hp": float(m_mob.group(6)),
                "meta": _parse_kv_tail(m_mob.group(7)),
            }
            if etype == "minecraft:item":
                items.append(entry)
            else:
                mobs.append(entry)
            continue
        m_item = S8_ITEM_LINE_RE.match(line)
        if m_item is not None:
            items.append(
                {
                    "id": int(m_item.group(1)),
                    "type": normalize_entity_type(m_item.group(2)),
                    "x": float(m_item.group(3)),
                    "y": float(m_item.group(4)),
                    "z": float(m_item.group(5)),
                    "meta": _parse_kv_tail(m_item.group(6)),
                }
            )
            continue
        raise E2EError(f"unexpected s8_mobs entry line: {line!r}")

    if len(mobs) != declared_count:
        raise E2EError(
            f"s8_mobs count mismatch: header count={declared_count}, parsed mobs={len(mobs)}"
        )

    return {
        "count": declared_count,
        "mobs": mobs,
        "items": items,
        "meta": _parse_kv_tail(m_hdr.group(2)),
    }


def parse_s8_kill_mob_output(text: str) -> dict[str, Any]:
    m = S8_KILL_MOB_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected s8_kill_mob RCON output: {text!r}")
    return {
        "id": int(m.group(1)),
        "type": normalize_entity_type(m.group(2)),
        "drops": int(m.group(3)),
        "meta": _parse_kv_tail(m.group(4)),
    }


def validate_kill_drop_delivery(
    zombie_id: int,
    kill_drops: int,
    new_add_entity_events: list[dict[str, Any]],
    new_items_in_mobs: int,
) -> None:
    if kill_drops >= 1:
        if len(new_add_entity_events) < 1 and new_items_in_mobs < 1:
            raise E2EError(
                f"expected dropped-item AddEntity (or s8_mobs item) after killing zombie id={zombie_id} "
                f"with kill_drops={kill_drops}, got new_add_entity=0 new_s8_items={new_items_in_mobs}"
            )
    elif not new_add_entity_events and new_items_in_mobs < 1:
        raise E2EError(
            f"expected xb_loot drop after killing zombie id={zombie_id}, "
            f"got kill_drops={kill_drops} new_add_entity=0 new_s8_items={new_items_in_mobs}"
        )


def verify_mob_chase_observed(
    alice_pos: tuple[float, float, float],
    initial_mob_pos: tuple[float, float, float],
    latest_mob_pos: tuple[float, float, float],
    min_delta: float = 1e-3,
) -> tuple[bool, float, float]:
    d0 = horizontal_distance(alice_pos, initial_mob_pos)
    d1 = horizontal_distance(alice_pos, latest_mob_pos)
    return (d1 < d0 - min_delta), d0, d1


def validate_summon_delivery(
    client: Stage8MCClient, add_start_idx: int, summoned: list[dict[str, Any]]
) -> list[dict[str, Any]]:
    new_events = client.play.add_entity_events[add_start_idx:]
    seen_ids = {ev["id"] for ev in new_events}
    missing = [s["id"] for s in summoned if s["id"] not in seen_ids]
    if missing:
        raise E2EError(
            f"client missing AddEntity (id={PLAY_CB_ADD_ENTITY}) for summoned entity IDs {missing}; "
            f"new_events={[ev['id'] for ev in new_events]}"
        )
    return new_events


# ---------------------------------------------------------------------------
# CLI Builders
# ---------------------------------------------------------------------------


def build_xb_probe_stage8_cmd(
    probe_bin: str, vanilla_data: Optional[str] = None
) -> list[str]:
    cmd = [probe_bin, "stage8"]
    if vanilla_data:
        cmd.extend(["--vanilla-data", vanilla_data])
    return cmd


def build_xbeichen_s8_cmd(
    binary: str,
    work_dir: str,
    port: int = 0,
    rcon_port: Optional[int] = None,
    rcon_password: Optional[str] = None,
    forwarding: str = "none",
    velocity_secret: Optional[str] = None,
    vanilla_data: Optional[str] = None,
    view_distance: int = 2,
    compression: int = 256,
    max_players: int = 20,
    accept_eula: bool = True,
) -> list[str]:
    return s5.build_xbeichen_s5_cmd(
        binary,
        work_dir,
        port=port,
        rcon_port=rcon_port,
        rcon_password=rcon_password,
        forwarding=forwarding,
        velocity_secret=velocity_secret,
        vanilla_data=vanilla_data,
        view_distance=view_distance,
        compression=compression,
        max_players=max_players,
        accept_eula=accept_eula,
    )


def resolve_binaries(
    build_dir: str,
    skip_build: bool,
    xbeichen_bin: Optional[str],
    probe_bin: Optional[str],
) -> tuple[str, str]:
    os.makedirs(build_dir, exist_ok=True)
    resolved_probe = os.path.abspath(probe_bin) if probe_bin else os.path.join(build_dir, "xb_probe")
    resolved_server = (
        os.path.abspath(xbeichen_bin) if xbeichen_bin else os.path.join(build_dir, "xbeichen")
    )

    if probe_bin:
        if not os.path.isfile(resolved_probe):
            raise E2EError(f"--probe-bin not found: {resolved_probe}")
    elif skip_build:
        if not os.path.isfile(resolved_probe):
            raise E2EError(f"--skip-build requested but missing artifact: {resolved_probe}")
    else:
        s4.build_xb_probe(resolved_probe)

    if xbeichen_bin:
        if not os.path.isfile(resolved_server):
            raise E2EError(f"--xbeichen-bin not found: {resolved_server}")
    elif skip_build:
        if not os.path.isfile(resolved_server):
            raise E2EError(f"--skip-build requested but missing artifact: {resolved_server}")
    else:
        s2.build_xbeichen(resolved_server)

    return resolved_server, resolved_probe


# ---------------------------------------------------------------------------
# Suite 1 — Build & `xb_probe stage8` Parity & 500-Mob Performance Matrix
# ---------------------------------------------------------------------------


def suite_1_probe_stage8(
    probe_bin: str, vanilla_data: Optional[str]
) -> dict[str, Any]:
    probe_cmd = build_xb_probe_stage8_cmd(probe_bin, vanilla_data=vanilla_data)
    res = subprocess.run(probe_cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise E2EError(
            f"xb_probe stage8 failed (rc={res.returncode}):\n"
            f"stdout:\n{res.stdout}\nstderr:\n{res.stderr}"
        )
    parsed = parse_stage8_probe_output(res.stdout)
    sum_info = parsed["summary"]
    perf_info = parsed["perf"]
    print(
        f"PASS [Suite 1] xb_probe stage8 ({sum_info['passed']}/{sum_info['total']} cases, "
        f"500 mobs mspt={perf_info['mspt']:.2f}ms < {MAX_500_MOBS_MSPT:.1f}ms)"
    )
    return parsed


# ---------------------------------------------------------------------------
# Suite 2 — Live Mob Summoning, AI Chase, Kill & Loot Drops
# ---------------------------------------------------------------------------


def suite_2_live_mobs_ai_kill_loot(
    server_bin: str, vanilla_data: Optional[str]
) -> None:
    with tempfile.TemporaryDirectory(prefix="xb_s8_mobs_") as tmp:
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
        alice: Optional[Stage8MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            alice = connect_stage8_player("127.0.0.1", port, "Alice")
            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)
            assert alice.play.player_position is not None
            alice_pos = (
                alice.play.player_position["x"],
                alice.play.player_position["y"],
                alice.play.player_position["z"],
            )

            # Summon zombie & villager at flat-world surface (y=-60, matching Alice's spawn) via RCON
            # and verify live AddEntity packets.
            add_idx = len(alice.play.add_entity_events)
            zombie = summon_and_locate(rcon, "summon minecraft:zombie 4 -60 0", "minecraft:zombie", 4, -60, 0)
            villager = summon_and_locate(rcon, "summon minecraft:villager -4 -60 0", "minecraft:villager", -4, -60, 0)
            if zombie["type"] != "minecraft:zombie":
                raise E2EError(f"expected minecraft:zombie summon, got {zombie}")
            if villager["type"] != "minecraft:villager":
                raise E2EError(f"expected minecraft:villager summon, got {villager}")

            summoned = [zombie, villager]
            alice.pump_until(
                lambda: len(alice.play.add_entity_events) >= add_idx + 2,
                "Alice receives AddEntity (id=1) for summoned zombie and villager",
                timeout=5.0,
            )
            validate_summon_delivery(alice, add_idx, summoned)

            # Query s8_mobs and verify count >= 2 with zombie & villager present.
            mobs_initial = parse_s8_mobs_output(rcon.exec("s8_mobs"))
            if mobs_initial["count"] < 2:
                raise E2EError(f"expected s8_mobs count >= 2, got {mobs_initial}")
            mob_by_id = {m["id"]: m for m in mobs_initial["mobs"]}
            if zombie["id"] not in mob_by_id or villager["id"] not in mob_by_id:
                raise E2EError(
                    f"expected zombie id={zombie['id']} and villager id={villager['id']} in s8_mobs: {mobs_initial}"
                )
            zombie_init = mob_by_id[zombie["id"]]
            zombie_init_pos = (zombie_init["x"], zombie_init["y"], zombie_init["z"])

            # Let ticks advance and verify zombie moves closer to Alice (AI chase).
            chase_deadline = time.monotonic() + 5.0
            chase_ok = False
            chase_source = ""
            d0 = horizontal_distance(alice_pos, zombie_init_pos)
            d1 = d0
            while time.monotonic() < chase_deadline:
                s5.pump_all_for([alice], 0.2)
                pkt_pos = alice.play.entity_positions.get(zombie["id"])
                if pkt_pos is not None:
                    ok, d0_p, d1_p = verify_mob_chase_observed(alice_pos, zombie_init_pos, pkt_pos)
                    if ok:
                        chase_ok = True
                        chase_source = "wire"
                        d0, d1 = d0_p, d1_p
                        break
                cur_mobs = parse_s8_mobs_output(rcon.exec("s8_mobs"))
                cur_zombie = next((m for m in cur_mobs["mobs"] if m["id"] == zombie["id"]), None)
                if cur_zombie is not None:
                    rcon_pos = (cur_zombie["x"], cur_zombie["y"], cur_zombie["z"])
                    ok, d0_r, d1_r = verify_mob_chase_observed(alice_pos, zombie_init_pos, rcon_pos)
                    if ok:
                        chase_ok = True
                        chase_source = "s8_mobs"
                        d0, d1 = d0_r, d1_r
                        break
            if not chase_ok:
                raise E2EError(
                    f"zombie id={zombie['id']} did not move closer to Alice at {alice_pos} "
                    f"(initial={zombie_init_pos}, d0={d0:.3f}, d1={d1:.3f})"
                )

            # Kill zombie via RCON s8_kill_mob and verify death, count drop, and xb_loot drop.
            # Vanilla zombie loot rolls 0..=2 rotten flesh, so retry up to 5 extra kills if the
            # first roll is deterministically 0 at the default world seed.
            target_zombie_id = zombie["id"]
            kill_res: dict[str, Any] = {}
            new_entities_after_kill: list[dict[str, Any]] = []
            new_items_in_mobs = 0
            saw_drop = False
            for attempt in range(6):
                if attempt > 0:
                    extra_add_idx = len(alice.play.add_entity_events)
                    extra_zombie = summon_and_locate(rcon, "summon minecraft:zombie 3 -60 0", "minecraft:zombie", 3, -60, 0)
                    target_zombie_id = extra_zombie["id"]
                    alice.pump_until(
                        lambda tid=target_zombie_id, idx=extra_add_idx: any(
                            ev.get("id") == tid for ev in alice.play.add_entity_events[idx:]
                        ),
                        f"Alice receives AddEntity for extra zombie id={target_zombie_id}",
                        timeout=5.0,
                    )

                mobs_before_kill = parse_s8_mobs_output(rcon.exec("s8_mobs"))
                add_before_kill = len(alice.play.add_entity_events)
                rm_before_kill = len(alice.play.remove_entity_events)
                items_before_kill = len(mobs_before_kill["items"])

                kill_res = parse_s8_kill_mob_output(rcon.exec(f"s8_kill_mob {target_zombie_id}"))
                if kill_res["id"] != target_zombie_id:
                    raise E2EError(
                        f"s8_kill_mob id mismatch: got {kill_res}, expected id={target_zombie_id}"
                    )

                def _kill_packets_ready(
                    tid: int = target_zombie_id,
                    rm_idx: int = rm_before_kill,
                    add_idx: int = add_before_kill,
                    drops: int = kill_res["drops"],
                ) -> bool:
                    removed = tid in alice.play.remove_entity_events[rm_idx:]
                    if drops >= 1:
                        return removed and len(alice.play.add_entity_events) > add_idx
                    return removed

                alice.pump_until(
                    _kill_packets_ready,
                    (
                        f"Alice receives RemoveEntities for killed zombie id={target_zombie_id}"
                        + (" and dropped-item AddEntity" if kill_res["drops"] >= 1 else "")
                    ),
                    timeout=5.0,
                )

                mobs_after_kill = parse_s8_mobs_output(rcon.exec("s8_mobs"))
                if mobs_after_kill["count"] >= mobs_before_kill["count"]:
                    raise E2EError(
                        f"expected mob count to drop after kill: before={mobs_before_kill['count']} "
                        f"after={mobs_after_kill['count']}"
                    )
                if any(m["id"] == target_zombie_id for m in mobs_after_kill["mobs"]):
                    raise E2EError(f"killed zombie id={target_zombie_id} still present in s8_mobs")

                new_entities_after_kill = alice.play.add_entity_events[add_before_kill:]
                new_items_in_mobs = len(mobs_after_kill["items"]) - items_before_kill
                if kill_res["drops"] >= 1 or new_entities_after_kill or new_items_in_mobs >= 1:
                    validate_kill_drop_delivery(
                        target_zombie_id,
                        kill_res["drops"],
                        new_entities_after_kill,
                        new_items_in_mobs,
                    )
                    saw_drop = True
                    break

            if not saw_drop:
                validate_kill_drop_delivery(
                    target_zombie_id,
                    kill_res["drops"],
                    new_entities_after_kill,
                    new_items_in_mobs,
                )

            alice.close()
            alice = None
            s4.wait_for_clean_stop(mp, rcon)
            rcon = None
        finally:
            if rcon is not None:
                rcon.close()
            if alice is not None:
                alice.close()
            mp.stop()

    print(
        f"PASS [Suite 2] Live summon (zombie+villager), AddEntity delivery, AI chase "
        f"({chase_source}: {d0:.2f}m -> {d1:.2f}m), s8_kill_mob & loot drop "
        f"(drops={kill_res['drops']}, add_entity={len(new_entities_after_kill)})"
    )


# ---------------------------------------------------------------------------
# Suite 3 — Optional Live `beichenmc-proxy` -> `xbeichen`
# ---------------------------------------------------------------------------


def suite_3_proxy_mobs(
    server_bin: str, proxy_bin: str, vanilla_data: Optional[str]
) -> None:
    if not os.path.isfile(proxy_bin):
        raise E2EError(f"proxy binary not found: {proxy_bin}")
    proxy_port = s2.pick_free_loopback_port()

    with tempfile.TemporaryDirectory(prefix="xb_s8_proxy_") as tmp:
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
        client: Optional[Stage8MCClient] = None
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
                px_cmd, cwd=px_dir, env=env, ready_regex=s2.PROXY_READY_RE, label="beichenmc-proxy"
            )
            px_mp.wait_ready(timeout=20.0)

            client = connect_stage8_player("127.0.0.1", proxy_port, "ProxyMob")
            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)

            add_idx = len(client.play.add_entity_events)
            zombie = summon_and_locate(rcon, "summon minecraft:zombie 3 -60 0", "minecraft:zombie", 3, -60, 0)
            cow = summon_and_locate(rcon, "summon minecraft:cow -3 -60 0", "minecraft:cow", -3, -60, 0)
            if zombie["type"] != "minecraft:zombie" or cow["type"] != "minecraft:cow":
                raise E2EError(f"unexpected proxy summon results: zombie={zombie} cow={cow}")

            client.pump_until(
                lambda: len(client.play.add_entity_events) >= add_idx + 2,
                "proxied client receives AddEntity for zombie and cow",
                timeout=5.0,
            )
            validate_summon_delivery(client, add_idx, [zombie, cow])

            mobs_state = parse_s8_mobs_output(rcon.exec("s8_mobs"))
            mob_ids = {m["id"] for m in mobs_state["mobs"]}
            if zombie["id"] not in mob_ids or cow["id"] not in mob_ids:
                raise E2EError(
                    f"expected zombie id={zombie['id']} and cow id={cow['id']} in s8_mobs: {mobs_state}"
                )

            # Confirm connection remains cleanly alive for a short tick window.
            s5.pump_all_for([client], 0.25)

            client.close()
            client = None
            s4.wait_for_clean_stop(be_mp, rcon)
            rcon = None
            px_mp.stop()
            px_mp = None
        finally:
            if rcon is not None:
                rcon.close()
            if client is not None:
                client.close()
            if px_mp is not None:
                px_mp.stop()
            be_mp.stop()

    print("PASS [Suite 3] Live beichenmc-proxy -> xbeichen summon (zombie+cow) & AddEntity delivery")


# ---------------------------------------------------------------------------
# Offline Self-Test (zero server required)
# ---------------------------------------------------------------------------


def _expect_error(fn: Any, *args: Any, desc: str = "") -> None:
    try:
        fn(*args)
    except E2EError:
        return
    raise E2EError(f"expected E2EError for {desc or fn.__name__}")


def run_self_test() -> None:
    # 1. CLI parsing & command builders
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

    assert build_xb_probe_stage8_cmd("/tmp/xb_probe") == ["/tmp/xb_probe", "stage8"]
    assert build_xb_probe_stage8_cmd("/tmp/xb_probe", "/vd") == [
        "/tmp/xb_probe",
        "stage8",
        "--vanilla-data",
        "/vd",
    ]
    srv_cmd = build_xbeichen_s8_cmd(
        "/tmp/xbeichen", "/tmp/work", port=0, rcon_port=0, rcon_password="xbtest", vanilla_data="/vd"
    )
    assert "--rcon-password" in srv_cmd and "xbtest" in srv_cmd
    assert "--vanilla-data" in srv_cmd and "/vd" in srv_cmd
    assert "--accept-eula" in srv_cmd

    # 2. xb_probe stage8 parser (positive & negative cases)
    good_probe = "\n".join(
        [
            "stage8_case name=astar_obstacles_doors pass=true nodes=27",
            "stage8_case name=mob_ai_chase_attack pass=true dmg=3.0",
            "stage8_case name=creeper_fuse_and_loot pass=true drops=2",
            "stage8_case name=villager_trade_restock pass=true trades=3",
            "stage8_case name=natural_spawn_mobcap pass=true cap=70",
            "stage8_case name=perf_500_mobs_tick pass=true ticks=100",
            "perf_500_mobs mspt=14.25 mobs=500",
            "stage8_summary passed=6 total=6",
        ]
    )
    res = parse_stage8_probe_output(good_probe)
    assert res["summary"]["passed"] == 6 and res["summary"]["total"] == 6
    assert abs(res["perf"]["mspt"] - 14.25) < 1e-6 and res["perf"]["mobs"] == 500
    assert res["cases"]["astar_obstacles_doors"]["meta"] == {"nodes": "27"}

    # Negative probe checks
    _expect_error(
        parse_stage8_probe_output,
        good_probe.replace("mspt=14.25", "mspt=50.0"),
        desc="mspt == 50.0 rejected",
    )
    _expect_error(
        parse_stage8_probe_output,
        good_probe.replace("mspt=14.25", "mspt=64.8"),
        desc="mspt > 50.0 rejected",
    )
    _expect_error(
        parse_stage8_probe_output,
        good_probe.replace("mspt=14.25", "mspt=nan"),
        desc="mspt=nan rejected",
    )
    _expect_error(
        parse_stage8_probe_output,
        good_probe.replace("mobs=500", "mobs=499"),
        desc="mobs != 500 rejected",
    )
    _expect_error(
        parse_stage8_probe_output,
        good_probe.replace("pass=true ticks=100", "pass=false ticks=100"),
        desc="failed stage8_case rejected",
    )
    _expect_error(
        parse_stage8_probe_output,
        good_probe.replace("passed=6 total=6", "passed=5 total=6"),
        desc="passed != total rejected",
    )
    _expect_error(
        parse_stage8_probe_output,
        "\n".join(ln for ln in good_probe.splitlines() if "creeper_fuse_and_loot" not in ln).replace(
            "passed=6 total=6", "passed=5 total=5"
        ),
        desc="passed < 6 rejected",
    )
    _expect_error(
        parse_stage8_probe_output,
        good_probe.replace("creeper_fuse_and_loot", "other_case"),
        desc="missing expected case rejected",
    )
    _expect_error(
        parse_stage8_probe_output,
        "\n".join(ln for ln in good_probe.splitlines() if not ln.startswith("perf_500_mobs")),
        desc="missing perf_500_mobs rejected",
    )
    _expect_error(
        parse_stage8_probe_output,
        "\n".join(ln for ln in good_probe.splitlines() if not ln.startswith("stage8_summary")),
        desc="missing stage8_summary rejected",
    )

    # 3. RCON output parsers (positive & negative cases)
    assert parse_summon_reply("Summoned new Zombie") == "Zombie"
    assert parse_summon_reply("Summoned new \"Bob\"") == "\"Bob\""
    _expect_error(parse_summon_reply, "Unknown entity foo", desc="bad summon output")
    before_mobs = {"mobs": [{"id": 100, "type": "minecraft:zombie", "x": 4.5, "y": -60.0, "z": 0.5}]}
    after_mobs = {
        "mobs": before_mobs["mobs"]
        + [{"id": 101, "type": "minecraft:zombie", "x": 3.5, "y": -60.0, "z": 0.5}]
    }
    assert pick_new_mob(before_mobs, after_mobs, "minecraft:zombie", 3, -60, 0)["id"] == 101

    mobs_txt = "\n".join(
        [
            "mobs count=2",
            "mob id=101 type=minecraft:zombie x=3.2 y=64.0 z=0.1 hp=20.0",
            "mob id=102 type=minecraft:villager x=-4.0 y=64.0 z=0.0 hp=20.0 trades=2",
            "item id=200 type=minecraft:rotten_flesh x=3.2 y=64.0 z=0.1 count=1",
        ]
    )
    mobs = parse_s8_mobs_output(mobs_txt)
    assert mobs["count"] == 2 and len(mobs["mobs"]) == 2 and len(mobs["items"]) == 1
    assert mobs["mobs"][1]["meta"] == {"trades": "2"}
    assert parse_s8_mobs_output("mobs count=0")["mobs"] == []
    _expect_error(
        parse_s8_mobs_output,
        "mobs count=3\nmob id=101 type=minecraft:zombie x=4.0 y=64.0 z=0.0 hp=20.0",
        desc="s8_mobs count mismatch",
    )
    _expect_error(parse_s8_mobs_output, "", desc="empty s8_mobs")

    k = parse_s8_kill_mob_output("Killed mob id=101 type=minecraft:zombie drops=2")
    assert k["id"] == 101 and k["type"] == "minecraft:zombie" and k["drops"] == 2
    _expect_error(parse_s8_kill_mob_output, "No mob 999", desc="bad s8_kill_mob")

    # 4. Packet validators & Stage8MCClient tracking
    u_z = uuid.uuid4()
    u_v = uuid.uuid4()
    add_z = encode_add_entity(101, u_z, 128, 4.0, 64.0, 0.0, 0.0, 0.0, 0.0, 0, 128, 128, 0)
    add_v = encode_add_entity(102, u_v, 118, -4.0, 64.0, 0.0)
    mv_z = encode_move_entity_pos(101, -0.5, 0.0, 0.0, on_ground=True)
    tp_z = encode_teleport_entity(101, 2.5, 64.0, 0.2)
    rm_z = encode_remove_entities([101])

    parsed_add = s2.parse_add_entity(add_z)
    assert parsed_add["id"] == 101 and parsed_add["uuid"] == u_z and parsed_add["entity_type"] == 128
    parsed_mv = s2.parse_move_entity_delta(mv_z, has_rot=False)
    assert parsed_mv["id"] == 101 and abs(parsed_mv["dx"] - (-0.5)) < 1e-3
    parsed_tp = s2.parse_teleport_entity(tp_z)
    assert parsed_tp["id"] == 101 and abs(parsed_tp["x"] - 2.5) < 1e-6
    assert s2.parse_remove_entities(rm_z) == [101]

    c = Stage8MCClient.__new__(Stage8MCClient)
    c.name = "SelfTest"
    c.play = Stage8PlayState()
    c._action_seq = 0

    c.handle_play_packet(PLAY_CB_ADD_ENTITY, add_z)
    c.handle_play_packet(PLAY_CB_ADD_ENTITY, add_v)
    assert len(c.play.add_entity_events) == 2
    validate_summon_delivery(c, 0, [{"id": 101}, {"id": 102}])
    _expect_error(
        validate_summon_delivery,
        c,
        0,
        [{"id": 999}],
        desc="missing summoned AddEntity ID",
    )

    c.handle_play_packet(PLAY_CB_MOVE_ENTITY_POS, mv_z)
    ok, d0, d1 = verify_mob_chase_observed((0.5, 64.0, 0.5), (4.0, 64.0, 0.0), c.play.entity_positions[101])
    assert ok and d1 < d0
    ok_bad, _, _ = verify_mob_chase_observed((0.5, 64.0, 0.5), (4.0, 64.0, 0.0), (5.0, 64.0, 0.0))
    assert not ok_bad

    c.handle_play_packet(PLAY_CB_TELEPORT_ENTITY, tp_z)
    assert abs(c.play.entity_positions[101][0] - 2.5) < 1e-6
    assert len(c.play.move_entity_events) == 2

    c.handle_play_packet(PLAY_CB_REMOVE_ENTITIES, rm_z)
    assert 101 in c.play.remove_entity_events

    validate_kill_drop_delivery(101, 2, [parsed_add], 0)
    validate_kill_drop_delivery(101, 2, [], 1)
    _expect_error(
        validate_kill_drop_delivery,
        101,
        2,
        [],
        0,
        desc="drops >= 1 without AddEntity or s8_mobs item rejected",
    )
    _expect_error(
        validate_kill_drop_delivery,
        101,
        0,
        [],
        0,
        desc="zero drops without AddEntity or s8_mobs item rejected",
    )

    print(
        "PASS --self-test: Stage 8 xb_probe/RCON parsers, AddEntity/MoveEntityPos/"
        "TeleportEntity/RemoveEntities validators, Stage8MCClient tracking & CLI builders"
    )


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="XBeichen Stage 8 AI Pathfinding, Mobs, Trading & 500-Mob Perf E2E suite"
    )
    ap.add_argument("--self-test", action="store_true", help="run offline parser & codec self-tests")
    ap.add_argument(
        "--skip-build",
        action="store_true",
        help="reuse pre-built xb_probe & xbeichen in --build-dir (or repo build/)",
    )
    ap.add_argument("--vanilla-data", default=None, help="optional path to vanilla-data/")
    ap.add_argument("--proxy-bin", default=None, help="optional path to beichenmc-proxy binary")
    ap.add_argument("--xbeichen-bin", default=None, help="optional path to pre-built xbeichen binary")
    ap.add_argument("--probe-bin", default=None, help="optional path to pre-built xb_probe binary")
    ap.add_argument("--build-dir", default=None, help="directory for built xb_probe and xbeichen binaries")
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
            build_dir = tempfile.mkdtemp(prefix="xb_s8_build_")
            print(f"[tmp] keeping build artifacts in {build_dir}")
        else:
            tmp_obj = tempfile.TemporaryDirectory(prefix="xb_s8_build_")
            build_dir = tmp_obj.name

        server_bin, probe_bin = resolve_binaries(
            build_dir,
            skip_build=args.skip_build,
            xbeichen_bin=args.xbeichen_bin,
            probe_bin=args.probe_bin,
        )
        suite_1_probe_stage8(probe_bin, vanilla_data)
        suite_2_live_mobs_ai_kill_loot(server_bin, vanilla_data)
        if args.proxy_bin:
            suite_3_proxy_mobs(server_bin, args.proxy_bin, vanilla_data)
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
