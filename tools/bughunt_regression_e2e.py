#!/usr/bin/env python3
"""Executable live TCP+RCON regression suite for XBeichen core-engine parity.

Replays concrete core gameplay and protocol bugs mined from historical audits,
playtests, and crossplay E2E checks against a real running XBeichen server
binary over MC 26.4 / 26.4.1 TCP + Source RCON.

Usage:
  python3 tools/bughunt_regression_e2e.py \
      --bin /tmp/xbeichen-base-6b3fe28 \
      --vanilla-data ../beichen/beichenmc/vanilla-data
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import sys
import tempfile
import time
from dataclasses import asdict, dataclass
from typing import Any, Callable, Optional

TOOLS_DIR = os.path.dirname(os.path.abspath(__file__))
if TOOLS_DIR not in sys.path:
    sys.path.insert(0, TOOLS_DIR)

import wire_parity_diff as wpd  # noqa: E402

DEFAULT_VANILLA_DATA = os.environ.get("XBEICHEN_VANILLA_DATA") or (
    os.path.join(os.path.dirname(TOOLS_DIR), "vanilla-data")
    if os.path.isdir(os.path.join(os.path.dirname(TOOLS_DIR), "vanilla-data"))
    else os.path.abspath(os.path.join(TOOLS_DIR, "..", "..", "beichen", "beichenmc", "vanilla-data"))
)
DEFAULT_PORT = 32510
DEFAULT_RCON_PORT = 32511
DEFAULT_RCON_PASSWORD = "bughunt-parity-pw"
DEFAULT_SEED = 42

# Additional MC 26.4 (778) / 26.4.1 (779) Play S2C packet IDs not in wire_parity_diff
PLAY_CB_SET_CAMERA = 96
PLAY_CB_SET_PASSENGERS = 110
PLAY_CB_EXPLODE = 37

# C2S PlayerInput flag bits (protocol 778/779: bit 5 = shift/sneak)
INPUT_SHIFT = 0x20

# EntityEvent IDs
ENTITY_EVENT_TOTEM = 35
ENTITY_EVENT_SHIELD_BLOCK = 29

# Player action IDs (MC 26.4 protocol 778/779: CANCEL_USE_ITEM inserted at 7)
PLAYER_ACTION_START_DESTROY = 0
PLAYER_ACTION_CHANGE_DESTROY = 1
PLAYER_ACTION_ABORT_DESTROY = 2
PLAYER_ACTION_STOP_DESTROY = 3
PLAYER_ACTION_DROP_ALL = 4
PLAYER_ACTION_DROP_ITEM = 5
PLAYER_ACTION_RELEASE_USE_ITEM = 6
PLAYER_ACTION_CANCEL_USE_ITEM = 7

# MC 26.4/26.4.1 mob effect protocol IDs (0-indexed)
EFFECT_ID_HASTE = 2
EFFECT_ID_MINING_FATIGUE = 3
EFFECT_ID_REGENERATION = 9
EFFECT_ID_ABSORPTION = 21

READY_RE = wpd.READY_XB_RE
# Flat generator surface top in XBeichen: bedrock=-64, dirt=-63..-62, grass=-61, feet=-60
FLAT_FLOOR_Y = -61
FLAT_FEET_Y = -60.0

POS_RE = re.compile(
    r"\[\s*(-?\d+(?:\.\d+)?)[dDfF]?\s*,\s*(-?\d+(?:\.\d+)?)[dDfF]?\s*,\s*(-?\d+(?:\.\d+)?)[dDfF]?\s*\]"
)
PICKUP_DELAY_RE = re.compile(r"(-?\d+)[sS]?")
TRANSLATE_PLACEHOLDER_RE = re.compile(r"%(?:(\d+)\$)?([s%])")


def _load_lang_map(vanilla_data: str) -> dict[str, str]:
    """Load translation key -> format string mapping from vanilla-data en_us.json."""
    path = os.path.join(vanilla_data, "data", "en_us.json")
    if not os.path.isfile(path):
        return {}
    try:
        with open(path, "r", encoding="utf-8") as fh:
            raw = json.load(fh)
    except Exception:
        return {}
    if not isinstance(raw, dict):
        return {}
    return {k: v for k, v in raw.items() if isinstance(k, str) and isinstance(v, str)}


def _format_translate(template: str, args: list[str]) -> str:
    """Substitute Minecraft `%s`, `%N$s`, and `%%` placeholders into `template`."""
    seq = 0

    def _repl(match: re.Match[str]) -> str:
        nonlocal seq
        kind = match.group(2)
        if kind == "%":
            return "%"
        idx_raw = match.group(1)
        if idx_raw is not None:
            idx = int(idx_raw) - 1
        else:
            idx = seq
            seq += 1
        if 0 <= idx < len(args):
            return args[idx]
        return match.group(0)

    return TRANSLATE_PLACEHOLDER_RE.sub(_repl, template)


def flatten_text_component(obj: Any, lang: Optional[dict[str, str]] = None) -> str:
    """Recursively flatten a decoded NBT TextComponent (including `translate`/`with`) into text."""
    if obj is None:
        return ""
    if isinstance(obj, str):
        return obj
    if isinstance(obj, bool):
        return "true" if obj else "false"
    if isinstance(obj, (int, float)):
        return str(obj)
    if isinstance(obj, dict):
        parts: list[str] = []
        t = obj.get("text")
        if isinstance(t, str):
            parts.append(t)
        elif isinstance(obj.get("translate"), str):
            key = obj["translate"]
            raw_with = obj.get("with")
            args = (
                [flatten_text_component(item, lang) for item in raw_with]
                if isinstance(raw_with, list)
                else []
            )
            tpl = lang.get(key) if lang else None
            if isinstance(tpl, str):
                parts.append(_format_translate(tpl, args))
            elif isinstance(obj.get("fallback"), str):
                parts.append(_format_translate(obj["fallback"], args))
            elif args:
                parts.append(f"{key}({', '.join(args)})")
            else:
                parts.append(key)
        extra = obj.get("extra")
        if isinstance(extra, list):
            for item in extra:
                parts.append(flatten_text_component(item, lang))
        return "".join(parts)
    if isinstance(obj, list):
        return "".join(flatten_text_component(x, lang) for x in obj)
    return str(obj)


def parse_system_chat(
    payload: bytes, lang: Optional[dict[str, str]] = None
) -> tuple[str, bool]:
    r = wpd.PacketReader(payload)
    text = flatten_text_component(r.read_nbt_network_tag(), lang)
    overlay = r.read_bool()
    wpd._finish(r, "SystemChat")
    return text, overlay


def parse_set_camera(payload: bytes) -> int:
    r = wpd.PacketReader(payload)
    return r.read_varint()


def parse_set_passengers(payload: bytes) -> dict[str, Any]:
    r = wpd.PacketReader(payload)
    vehicle_id = r.read_varint()
    passengers = r.read_varint_array()
    return {"vehicle_id": vehicle_id, "passengers": passengers}


def parse_explode_header(payload: bytes) -> dict[str, Any]:
    r = wpd.PacketReader(payload)
    cx = r.read_f64_be()
    cy = r.read_f64_be()
    cz = r.read_f64_be()
    radius = r.read_f32_be()
    block_count = r.read_i32_be()
    return {
        "center": (cx, cy, cz),
        "radius": radius,
        "block_count": block_count,
    }


def _load_block_state_map(vanilla_data: str) -> dict[int, str]:
    """Load state_id -> block registry name mapping from vanilla-data blocks.json."""
    out: dict[int, str] = {}
    path = os.path.join(vanilla_data, "data", "blocks.json")
    if not os.path.isfile(path):
        return out
    try:
        with open(path, "r", encoding="utf-8") as fh:
            raw = json.load(fh)
    except Exception:
        return out
    if isinstance(raw, dict):
        blocks = raw.get("blocks")
        if isinstance(blocks, list) and isinstance(raw.get("states"), list):
            count = len(raw["states"])
            for entry in blocks:
                lo, hi = entry["state_min"], entry["state_max"]
                if not 0 <= lo <= hi < count:
                    raise ValueError(f"invalid state range for {entry['name']}: {lo}..{hi}")
                name = entry["name"]
                full_name = name if ":" in name else f"minecraft:{name}"
                for sid in range(lo, hi + 1):
                    out[sid] = full_name
            if len(out) != count:
                raise ValueError(f"block state map covers {len(out)} of {count} states")
            return out
        if isinstance(blocks, dict):
            raw = blocks
        for name, entry in raw.items():
            if not isinstance(entry, dict):
                continue
            states = entry.get("states")
            if isinstance(states, list):
                full_name = name if ":" in name else f"minecraft:{name}"
                for st in states:
                    if isinstance(st, dict) and isinstance(st.get("id"), int):
                        out[st["id"]] = full_name
            elif isinstance(entry.get("default_state_id"), int):
                full_name = name if ":" in name else f"minecraft:{name}"
                out[entry["default_state_id"]] = full_name
    return out


class BughuntClient(wpd.WireParityClient):
    """WireParityClient extended to capture camera, passenger, and explode packets."""

    def __init__(
        self,
        host: str,
        port: int,
        name: str,
        protocol: int = wpd.PROTOCOL_778,
        timeout: float = 5.0,
        lang: Optional[dict[str, str]] = None,
    ) -> None:
        super().__init__(host, port, name, protocol=protocol, timeout=timeout)
        self.lang: dict[str, str] = lang if lang is not None else {}
        self.camera_events: list[int] = []
        self.passenger_events: list[dict[str, Any]] = []
        self.explode_events: list[dict[str, Any]] = []

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        if pkt_id == wpd.PLAY_CB_SYSTEM_CHAT:
            self.play.packet_counts[pkt_id] = self.play.packet_counts.get(pkt_id, 0) + 1
            res = self._decode(pkt_id, lambda buf: parse_system_chat(buf, self.lang), payload)
            if res is not None:
                self.play.system_chats.append(res)
            return
        if pkt_id == PLAY_CB_SET_CAMERA:
            self.play.packet_counts[pkt_id] = self.play.packet_counts.get(pkt_id, 0) + 1
            eid = self._decode(pkt_id, parse_set_camera, payload)
            if eid is not None:
                self.camera_events.append(eid)
            return
        if pkt_id == PLAY_CB_SET_PASSENGERS:
            self.play.packet_counts[pkt_id] = self.play.packet_counts.get(pkt_id, 0) + 1
            ev = self._decode(pkt_id, parse_set_passengers, payload)
            if ev is not None:
                self.passenger_events.append(ev)
            return
        if pkt_id == PLAY_CB_EXPLODE:
            self.play.packet_counts[pkt_id] = self.play.packet_counts.get(pkt_id, 0) + 1
            ev = self._decode(pkt_id, parse_explode_header, payload)
            if ev is not None:
                self.explode_events.append(ev)
            return
        super().handle_play_packet(pkt_id, payload)

    def clear_logs(self) -> None:
        st = self.play
        self.camera_events.clear()
        self.passenger_events.clear()
        self.explode_events.clear()
        st.sounds.clear()
        st.sound_entities.clear()
        st.game_events.clear()
        st.equipment_updates.clear()
        st.mob_effect_updates.clear()
        st.mob_effect_removals.clear()
        st.entity_motions.clear()
        st.entity_events.clear()
        st.damage_events.clear()
        st.block_updates.clear()
        st.block_changed_acks.clear()
        st.level_events.clear()
        st.open_screens.clear()
        st.container_contents.clear()
        st.container_slot_updates.clear()
        st.system_chats.clear()
        st.added_entities.clear()
        st.removed_entities.clear()
        st.take_item_entities.clear()
        st.health_updates.clear()
        st.entity_position_syncs.clear()
        st.player_positions.clear()
        st.respawns.clear()

    def connect_and_join_flat(self, timeout: float = 10.0) -> None:
        self.connect_and_join(timeout=timeout)
        self.pump_for(0.15)


@dataclass
class TestResult:
    name: str
    category: str
    source: str
    status: str  # PASS | FAIL | SKIP
    expected: str
    observed: str
    duration_ms: float


class SuiteEnv:
    def __init__(
        self,
        bin_path: str,
        vanilla_data: str,
        port: int,
        rcon_port: int,
        rcon_password: str,
        seed: int,
    ) -> None:
        self.bin_path = os.path.abspath(bin_path)
        self.vanilla_data = os.path.abspath(vanilla_data)
        self.port = port
        self.rcon_port = rcon_port
        self.rcon_password = rcon_password
        self.seed = seed
        self.work_dir = tempfile.mkdtemp(prefix="xb_bughunt_")
        self.proc: Optional[wpd.ManagedProcess] = None
        self.rcon: Optional[wpd.RconClient] = None
        self.reg: wpd.VanillaRegistry = wpd.VanillaRegistry(self.vanilla_data)
        self.lang: dict[str, str] = _load_lang_map(self.vanilla_data)
        self.block_states: dict[int, str] = _load_block_state_map(self.vanilla_data)
        self.clients: dict[str, BughuntClient] = {}
        wpd._GLOBAL_REGISTRY = self.reg  # type: ignore[attr-defined]

    def _write_initial_config(self) -> None:
        ops = [
            {
                "uuid": str(wpd.offline_player_uuid("AliceOp")),
                "name": "AliceOp",
                "level": 4,
                "bypassesPlayerLimit": False,
            },
            {
                "uuid": str(wpd.offline_player_uuid("CarolOp")),
                "name": "CarolOp",
                "level": 4,
                "bypassesPlayerLimit": False,
            },
        ]
        with open(os.path.join(self.work_dir, "ops.json"), "w", encoding="utf-8") as fh:
            json.dump(ops, fh, indent=2)
        props = "\n".join([
            f"server-port={self.port}",
            f"rcon.port={self.rcon_port}",
            f"rcon.password={self.rcon_password}",
            "enable-rcon=true",
            "broadcast-rcon-to-ops=true",
            "broadcast-console-to-ops=true",
            "online-mode=false",
            "gamemode=survival",
            "difficulty=normal",
            "spawn-protection=0",
            "",
        ])
        with open(os.path.join(self.work_dir, "server.properties"), "w", encoding="utf-8") as fh:
            fh.write(props)

    def start(self) -> None:
        if not os.path.isfile(self.bin_path):
            raise FileNotFoundError(f"XBeichen binary not found: {self.bin_path}")
        self._write_initial_config()
        cmd = [
            self.bin_path,
            "--bind", "127.0.0.1",
            "--port", str(self.port),
            "--work-dir", self.work_dir,
            "--forwarding", "none",
            "--view-distance", "2",
            "--compression", "256",
            "--max-players", "20",
            "--rcon-port", str(self.rcon_port),
            "--rcon-password", self.rcon_password,
            "--vanilla-data", self.vanilla_data,
            "--generator", "flat",
            "--seed", str(self.seed),
            "--accept-eula",
        ]
        self.proc = wpd.ManagedProcess(cmd, cwd=self.work_dir, ready_regex=READY_RE, label="xbeichen")
        m = self.proc.wait_ready(timeout=25.0)
        self.port = int(m.group(1))
        self.rcon_port = int(m.group(2))
        self.rcon = wpd.connect_rcon_retry(self.rcon_port, self.rcon_password)
        # Keep daytime clear and quiet for deterministic tests
        self.cmd("gamerule advance_weather false")
        self.cmd("gamerule doWeatherCycle false")
        self.cmd("gamerule doMobSpawning false")
        self.cmd("gamerule advance_time false")
        self.cmd("time set 6000")
        self.cmd("weather clear")
        self.cmd("difficulty normal")

    def stop(self) -> None:
        for c in list(self.clients.values()):
            c.close()
        self.clients.clear()
        if self.rcon is not None:
            try:
                self.rcon.close()
            except Exception:
                pass
            self.rcon = None
        if self.proc is not None:
            self.proc.stop(timeout=5.0)
            self.proc = None
        shutil.rmtree(self.work_dir, ignore_errors=True)

    def cmd(self, command: str) -> str:
        assert self.rcon is not None
        return self.rcon.exec(command, timeout=5.0)

    def connect(
        self,
        name: str,
        x: float = 0.5,
        y: float = FLAT_FEET_Y,
        z: float = 0.5,
        mode: str = "survival",
    ) -> BughuntClient:
        if name in self.clients:
            try:
                self.clients[name].close()
            except Exception:
                pass
        c = BughuntClient("127.0.0.1", self.port, name, protocol=wpd.PROTOCOL_778, lang=self.lang)
        c.connect_and_join_flat(timeout=10.0)
        self.clients[name] = c
        self.cmd(f"gamemode {mode} {name}")
        self.tp(c, x, y, z)
        self.pump_all(0.1)
        c.clear_logs()
        return c

    def disconnect(self, name: str) -> None:
        c = self.clients.pop(name, None)
        if c is not None:
            c.close()
        self.pump_all(0.15)

    def pump_all(self, duration: float = 0.2) -> None:
        deadline = time.monotonic() + duration
        while time.monotonic() < deadline:
            rem = max(0.01, min(0.05, deadline - time.monotonic()))
            for c in list(self.clients.values()):
                try:
                    c.pump_for(rem)
                except Exception:
                    pass

    def tp(
        self,
        c: BughuntClient,
        x: float,
        y: float,
        z: float,
        yaw: float = 0.0,
        pitch: float = 0.0,
    ) -> None:
        self.cmd(f"tp {c.name} {x} {y} {z} {yaw} {pitch}")
        self.pump_all(0.12)
        c.send_move_pos_rot(x, y, z, yaw, pitch, on_ground=True)
        c.last_pos = (x, y, z)
        c.last_yaw = yaw
        c.last_pitch = pitch
        self.pump_all(0.08)

    def parse_health(self, target: str) -> Optional[float]:
        out = self.cmd(f"data get entity {target} Health")
        if ":" not in out:
            return None
        m = re.search(r"(-?\d+(?:\.\d+)?)[fFdD]?", out.split(":", 1)[1])
        return float(m.group(1)) if m else None

    def parse_pos(self, target: str) -> Optional[tuple[float, float, float]]:
        out = self.cmd(f"data get entity {target} Pos")
        m = POS_RE.search(out)
        if not m:
            return None
        return float(m.group(1)), float(m.group(2)), float(m.group(3))

    def parse_pickup_delay(self, selector: str) -> Optional[int]:
        out = self.cmd(f"data get entity {selector} PickupDelay")
        if ":" not in out:
            return None
        tail = out.split(":", 1)[1].strip()
        m = PICKUP_DELAY_RE.search(tail)
        return int(m.group(1)) if m else None

    def test_block_is(self, x: int, y: int, z: int, block: str) -> bool:
        out = self.cmd(f"execute if block {x} {y} {z} {block}")
        return "Test passed" in out


def _assert(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def _ensure_players(env: SuiteEnv) -> tuple[BughuntClient, BughuntClient]:
    """Return standard (AliceOp, BobUser) positioned cleanly on flat ground."""
    alice = env.clients.get("AliceOp")
    if alice is None:
        alice = env.connect("AliceOp", 0.5, FLAT_FEET_Y, 0.5, mode="survival")
    else:
        env.cmd("gamemode survival AliceOp")
        env.cmd("effect clear AliceOp")
        env.cmd("clear AliceOp")
        env.cmd("kill @e[type=!player]")
        env.tp(alice, 0.5, FLAT_FEET_Y, 0.5)
    bob = env.clients.get("BobUser")
    if bob is None:
        bob = env.connect("BobUser", 2.5, FLAT_FEET_Y, 0.5, mode="survival")
    else:
        env.cmd("gamemode survival BobUser")
        env.cmd("effect clear BobUser")
        env.cmd("clear BobUser")
        env.cmd("kill @e[type=!player]")
        env.tp(bob, 2.5, FLAT_FEET_Y, 0.5)
    env.cmd("effect give AliceOp minecraft:instant_health 1 10 true")
    env.cmd("effect give BobUser minecraft:instant_health 1 10 true")
    env.pump_all(0.15)
    env.cmd("effect clear AliceOp")
    env.cmd("effect clear BobUser")
    env.pump_all(0.1)
    alice.clear_logs()
    bob.clear_logs()
    return alice, bob


# ---------------------------------------------------------------------------
# Regression Tests
# ---------------------------------------------------------------------------

def test_block_place_break_sync(env: SuiteEnv) -> tuple[str, str]:
    alice, bob = _ensure_players(env)
    bx, bz = 4, 4
    by = FLAT_FLOOR_Y + 1
    env.cmd(f"setblock {bx} {by} {bz} minecraft:air")
    env.cmd(f"setblock {bx} {FLAT_FLOOR_Y} {bz} minecraft:stone")
    env.tp(alice, bx + 0.5, FLAT_FEET_Y, bz + 2.5, yaw=180.0, pitch=20.0)
    env.tp(bob, bx + 0.5, FLAT_FEET_Y, bz - 2.5, yaw=0.0, pitch=0.0)
    env.cmd("item replace entity AliceOp weapon.mainhand with minecraft:cobblestone 4")
    env.pump_all(0.15)
    alice.clear_logs()
    bob.clear_logs()

    seq = alice.send_use_item_on(bx, FLAT_FLOOR_Y, bz, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
    env.pump_all(0.35)
    placed = env.test_block_is(bx, by, bz, "minecraft:cobblestone")
    ack_ok = seq in alice.play.block_changed_acks

    # Creative instant break of barrier (playtest-1212 RCA7)
    env.cmd("gamemode creative AliceOp")
    env.cmd(f"setblock {bx} {by} {bz} minecraft:barrier")
    env.pump_all(0.1)
    alice.clear_logs()
    alice.send_player_action(PLAYER_ACTION_START_DESTROY, bx, by, bz, direction=1)
    env.pump_all(0.35)
    barrier_broken = env.test_block_is(bx, by, bz, "minecraft:air")
    env.cmd("gamemode survival AliceOp")
    env.cmd(f"setblock {bx} {by} {bz} minecraft:air")

    _assert(placed, f"expected cobblestone at ({bx},{by},{bz}) after USE_ITEM_ON; acks={alice.play.block_changed_acks}")
    _assert(barrier_broken, f"expected creative break of barrier at ({bx},{by},{bz}) to become air (RCA7)")

    return (
        "USE_ITEM_ON places cobblestone + ACK; creative breaks barrier",
        f"placed={placed}, ack_ok={ack_ok}, barrier_broken={barrier_broken}",
    )


def test_block_slab_stair_bed_waterlog(env: SuiteEnv) -> tuple[str, str]:
    _ensure_players(env)
    # Use world coords inside spawn chunk (0, -60, 0) where chunks are guaranteed loaded; wait a moment for bed placement
    alice = env.clients["AliceOp"]
    bx, bz = -4, 4
    by = FLAT_FLOOR_Y + 1
    env.cmd(f"fill {bx-2} {by} {bz-2} {bx+4} {by+2} {bz+2} minecraft:air")
    env.cmd(f"fill {bx-2} {FLAT_FLOOR_Y} {bz-2} {bx+4} {FLAT_FLOOR_Y} {bz+2} minecraft:stone")
    env.tp(alice, bx + 0.5, FLAT_FEET_Y, bz + 2.5, yaw=180.0, pitch=20.0)
    env.pump_all(0.1)

    # 1. Slab place -> bottom then double slab
    env.cmd("item replace entity AliceOp weapon.mainhand with minecraft:oak_slab 4")
    env.pump_all(0.1)
    alice.send_use_item_on(bx, FLAT_FLOOR_Y, bz, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
    env.pump_all(0.25)
    slab1 = env.test_block_is(bx, by, bz, "minecraft:oak_slab")
    alice.send_use_item_on(bx, by, bz, direction=1, hand=0, cursor=(0.5, 0.5, 0.5))
    env.pump_all(0.25)
    slab_double = env.test_block_is(bx, by, bz, "minecraft:oak_slab[type=double]")

    # 2. Stair placement
    env.cmd("item replace entity AliceOp weapon.mainhand with minecraft:oak_stairs 2")
    env.pump_all(0.1)
    alice.send_use_item_on(bx + 1, FLAT_FLOOR_Y, bz, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
    env.pump_all(0.25)
    stair_ok = env.test_block_is(bx + 1, by, bz, "minecraft:oak_stairs")

    # 3. Bed placement (both halves)
    env.cmd("item replace entity AliceOp weapon.mainhand with minecraft:red_bed 1")
    env.pump_all(0.1)
    alice.send_use_item_on(bx + 2, FLAT_FLOOR_Y, bz, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
    env.pump_all(0.25)
    bed_foot = env.test_block_is(bx + 2, by, bz, "minecraft:red_bed[part=foot]")
    bed_head_n = env.test_block_is(bx + 2, by, bz - 1, "minecraft:red_bed[part=head]")
    bed_head_s = env.test_block_is(bx + 2, by, bz + 1, "minecraft:red_bed[part=head]")
    bed_head_e = env.test_block_is(bx + 3, by, bz, "minecraft:red_bed[part=head]")
    bed_head_w = env.test_block_is(bx + 1, by, bz, "minecraft:red_bed[part=head]")
    bed_ok = bed_foot and (bed_head_n or bed_head_s or bed_head_e or bed_head_w)

    # 4. Waterlogged slab via setblock & state preservation
    env.cmd(f"setblock {bx + 3} {by} {bz} minecraft:oak_slab[type=bottom,waterlogged=true]")
    env.pump_all(0.2)
    wl_ok = env.test_block_is(bx + 3, by, bz, "minecraft:oak_slab[waterlogged=true]")

    env.cmd(f"fill {bx-2} {by} {bz-2} {bx+4} {by+2} {bz+2} minecraft:air")
    _assert(slab1 and slab_double, f"slab placement failed: single={slab1}, double={slab_double}")
    _assert(stair_ok, f"stair placement failed: stair_ok={stair_ok}")
    _assert(bed_ok, f"bed two-half placement failed: foot={bed_foot}, heads=({bed_head_n},{bed_head_s},{bed_head_e},{bed_head_w})")
    _assert(wl_ok, f"waterlogged slab state not preserved: wl_ok={wl_ok}")

    return (
        "slab single+double, stair, 2-half bed, waterlogged slab all preserved",
        f"slab1={slab1}, double={slab_double}, stair={stair_ok}, bed={bed_ok}, waterlogged={wl_ok}",
    )


def test_falling_sand_no_crush_damage(env: SuiteEnv) -> tuple[str, str]:
    alice, _ = _ensure_players(env)
    bx, bz = 6, -6
    env.cmd(f"fill {bx-1} {FLAT_FLOOR_Y+1} {bz-1} {bx+1} {FLAT_FLOOR_Y+14} {bz+1} minecraft:air")
    env.tp(alice, bx + 0.5, FLAT_FEET_Y, bz + 0.5)
    hp_before_sand = env.parse_health("AliceOp")
    _assert(hp_before_sand is not None, "could not read AliceOp Health via data get")

    # Drop sand from 10 blocks above
    env.cmd(f"setblock {bx} {FLAT_FLOOR_Y+11} {bz} minecraft:sand")
    env.pump_all(1.4)
    hp_after_sand = env.parse_health("AliceOp")
    sand_landed = env.test_block_is(bx, FLAT_FLOOR_Y + 1, bz, "minecraft:sand")

    # Reset and drop anvil from 10 blocks above
    env.cmd(f"setblock {bx} {FLAT_FLOOR_Y+1} {bz} minecraft:air")
    env.cmd("effect give AliceOp minecraft:instant_health 1 10 true")
    env.pump_all(0.15)
    env.cmd("effect clear AliceOp")
    env.tp(alice, bx + 0.5, FLAT_FEET_Y, bz + 0.5)
    hp_before_anvil = env.parse_health("AliceOp")
    env.cmd(f"setblock {bx} {FLAT_FLOOR_Y+11} {bz} minecraft:anvil")
    env.pump_all(1.4)
    hp_after_anvil = env.parse_health("AliceOp")

    env.cmd(f"setblock {bx} {FLAT_FLOOR_Y+1} {bz} minecraft:air")
    sand_dmg = (hp_before_sand - hp_after_sand) if hp_after_sand is not None else -1.0
    anvil_dmg = (hp_before_anvil - hp_after_anvil) if (hp_before_anvil is not None and hp_after_anvil is not None) else -1.0
    _assert(sand_dmg == 0.0, f"falling sand dealt {sand_dmg} dmg (expected 0; C1 regression)")
    _assert(anvil_dmg > 0.0, f"falling anvil dealt {anvil_dmg} dmg (expected > 0 crush damage)")

    return (
        "falling sand deals 0 crush dmg; falling anvil deals > 0 dmg",
        f"sand_landed={sand_landed}, sand_dmg={sand_dmg:.1f}, anvil_dmg={anvil_dmg:.1f}",
    )


def test_boat_horse_mount_dismount(env: SuiteEnv) -> tuple[str, str]:
    alice, _ = _ensure_players(env)
    bx, bz = -6, -6
    env.cmd("kill @e[type=!player]")
    env.tp(alice, bx + 0.5, FLAT_FEET_Y, bz + 0.5)
    alice.clear_logs()

    env.cmd(f"summon minecraft:oak_boat {bx + 0.5} {FLAT_FEET_Y} {bz + 2.0}")
    env.pump_all(0.35)
    boat_eid = None
    for ent in alice.play.added_entities:
        if "boat" in env.reg.entity_name(ent["entity_type"]):
            boat_eid = ent["id"]
    _assert(boat_eid is not None, f"oak_boat ADD_ENTITY not received; added={len(alice.play.added_entities)}")

    # Mount boat via INTERACT
    alice.clear_logs()
    alice.send_interact(boat_eid, hand=0, x=0.0, y=0.2, z=0.0)
    env.pump_all(0.35)
    mounted = any(
        ev["vehicle_id"] == boat_eid and alice.play.player_id in ev["passengers"]
        for ev in alice.passenger_events
    )

    # Dismount via shift INPUT
    alice.clear_logs()
    alice.send_player_input(INPUT_SHIFT)
    env.pump_all(0.25)
    alice.send_player_input(0)
    env.pump_all(0.2)
    dismounted = any(
        ev["vehicle_id"] == boat_eid and alice.play.player_id not in ev["passengers"]
        for ev in alice.passenger_events
    )

    # Test /tp dismounts a riding player (R6-21)
    alice.send_interact(boat_eid, hand=0, x=0.0, y=0.2, z=0.0)
    env.pump_all(0.25)
    alice.clear_logs()
    env.cmd(f"tp AliceOp {bx + 5.5} {FLAT_FEET_Y} {bz + 0.5}")
    env.pump_all(0.35)
    tp_dismounted = any(
        ev["vehicle_id"] == boat_eid and alice.play.player_id not in ev["passengers"]
        for ev in alice.passenger_events
    )

    # Horse summon & mount check (plus Variant check for RCA6)
    alice.clear_logs()
    env.cmd(f"summon minecraft:horse {bx + 5.5} {FLAT_FEET_Y} {bz + 2.0}")
    env.pump_all(0.35)
    horse_eid = None
    for ent in alice.play.added_entities:
        if "horse" in env.reg.entity_name(ent["entity_type"]):
            horse_eid = ent["id"]
    horse_mounted = False
    if horse_eid is not None:
        alice.clear_logs()
        alice.send_interact(horse_eid, hand=0, x=0.0, y=0.5, z=0.0)
        env.pump_all(0.35)
        horse_mounted = any(
            ev["vehicle_id"] == horse_eid and alice.play.player_id in ev["passengers"]
            for ev in alice.passenger_events
        )
        alice.send_player_input(INPUT_SHIFT)
        env.pump_all(0.2)
        alice.send_player_input(0)
        env.pump_all(0.15)

    env.cmd("kill @e[type=!player]")
    _assert(mounted, f"boat mount failed (no SET_PASSENGERS with player); events={alice.passenger_events}")
    _assert(dismounted, f"boat shift-dismount failed; events={alice.passenger_events}")
    _assert(tp_dismounted, "/tp did not emit dismount SET_PASSENGERS (R6-21)")
    _assert(horse_eid is not None and horse_mounted, f"horse summon/mount failed: eid={horse_eid}, mounted={horse_mounted}")

    return (
        "boat mount+shift-dismount+/tp-dismount and horse mount emit SET_PASSENGERS",
        f"boat_mount={mounted}, dismount={dismounted}, tp_dismount={tp_dismounted}, horse_mount={horse_mounted}",
    )


def test_shield_delay_kb_vector(env: SuiteEnv) -> tuple[str, str]:
    alice, bob = _ensure_players(env)
    # Alice at (0.5, y, 2.5) facing NORTH (yaw=180) toward Bob at (0.5, y, 0.5)
    # Knockback on Alice MUST push her +Z (away from Bob), NEVER -Z (toward Bob, RCA2).
    env.tp(alice, 0.5, FLAT_FEET_Y, 2.5, yaw=180.0, pitch=0.0)
    env.tp(bob, 0.5, FLAT_FEET_Y, 0.5, yaw=0.0, pitch=0.0)
    env.cmd("item replace entity AliceOp weapon.offhand with minecraft:shield 1")
    env.cmd("item replace entity BobUser weapon.mainhand with minecraft:iron_sword 1")
    env.pump_all(0.15)
    alice.clear_logs()
    bob.clear_logs()
    hp_before = env.parse_health("AliceOp") or 20.0

    # Alice raises shield (hand=1 offhand) and holds for > 5 ticks (~0.45s)
    alice.send_use_item(hand=1, yaw=180.0, pitch=0.0)
    env.pump_all(0.45)

    bob.send_attack(alice.play.player_id)
    env.pump_all(0.4)
    hp_after = env.parse_health("AliceOp") or 0.0
    motions = [m for m in alice.play.entity_motions if m["id"] == alice.play.player_id]
    bad_vz = [m for m in motions if m["vz"] < -0.01]
    shield_event = any(
        ev["entity_id"] == alice.play.player_id and ev["event_id"] == ENTITY_EVENT_SHIELD_BLOCK
        for ev in alice.play.entity_events
    )
    alice.send_player_action(PLAYER_ACTION_RELEASE_USE_ITEM)
    env.pump_all(0.1)

    _assert(not bad_vz, f"shield KB pulled defender toward attacker (negative vz={bad_vz}; RCA2)")
    _assert(hp_after >= hp_before - 0.5, f"raised shield failed to block melee hit: hp {hp_before}->{hp_after}, shield_ev={shield_event}")

    return (
        "raised shield (>5t) blocks hit; KB never pulls defender toward attacker",
        f"hp={hp_before:.1f}->{hp_after:.1f}, shield_ev={shield_event}, motions={len(motions)}",
    )


def test_totem_gapple_arrow_combat(env: SuiteEnv) -> tuple[str, str]:
    alice, bob = _ensure_players(env)
    # 1. Golden apple eat timing & effects
    env.cmd("item replace entity AliceOp weapon.mainhand with minecraft:golden_apple 2")
    env.cmd("effect clear AliceOp")
    env.pump_all(0.15)
    alice.clear_logs()
    alice.send_use_item(hand=0)
    env.pump_all(0.2)
    instant_eaten = any(u["effect_id"] == EFFECT_ID_ABSORPTION for u in alice.play.mob_effect_updates)
    env.pump_all(1.85)  # total ~2.05s > 32 ticks
    gapple_eff = any(
        u["effect_id"] in (EFFECT_ID_REGENERATION, EFFECT_ID_ABSORPTION)
        for u in alice.play.mob_effect_updates
    )
    alice.send_player_action(PLAYER_ACTION_RELEASE_USE_ITEM)

    # 2. Totem of Undying saves from lethal damage
    env.cmd("item replace entity AliceOp weapon.offhand with minecraft:totem_of_undying 1")
    env.pump_all(0.15)
    alice.clear_logs()
    env.cmd("damage AliceOp 50 minecraft:generic")
    env.pump_all(0.4)
    totem_ev = any(ev["event_id"] == ENTITY_EVENT_TOTEM for ev in alice.play.entity_events)
    hp_totem = env.parse_health("AliceOp") or 0.0

    # 3. Bow shoot spawns arrow entity
    env.cmd("item replace entity BobUser weapon.mainhand with minecraft:bow 1")
    env.cmd("give BobUser minecraft:arrow 16")
    env.tp(bob, 0.5, FLAT_FEET_Y, 0.5, yaw=0.0, pitch=-10.0)
    env.pump_all(0.15)
    bob.clear_logs()
    bob.send_use_item(hand=0, yaw=0.0, pitch=-10.0)
    env.pump_all(0.6)
    bob.send_player_action(PLAYER_ACTION_RELEASE_USE_ITEM)
    env.pump_all(0.4)
    arrow_spawned = any("arrow" in env.reg.entity_name(e["entity_type"]) for e in bob.play.added_entities)

    # 4. Slow Falling prevents melee critical hit (discord P3)
    env.tp(alice, 0.5, FLAT_FEET_Y, 2.0, yaw=180.0, pitch=0.0)
    env.tp(bob, 0.5, FLAT_FEET_Y, 0.5, yaw=0.0, pitch=0.0)
    env.cmd("effect give AliceOp minecraft:instant_health 1 10 true")
    env.cmd("effect give BobUser minecraft:slow_falling 10 0 true")
    env.cmd("item replace entity BobUser weapon.mainhand with minecraft:wooden_sword 1")
    env.pump_all(0.15)
    env.cmd("effect clear AliceOp")
    bob.send_move_pos_rot(0.5, FLAT_FEET_Y + 1.0, 0.5, 0.0, 0.0, on_ground=False)
    env.pump_all(0.05)
    bob.send_move_pos_rot(0.5, FLAT_FEET_Y + 0.6, 0.5, 0.0, 0.0, on_ground=False)
    hp_crit_pre = env.parse_health("AliceOp") or 20.0
    bob.clear_logs()
    bob.send_attack(alice.play.player_id)
    env.pump_all(0.3)
    hp_crit_post = env.parse_health("AliceOp") or 20.0
    sf_dmg = hp_crit_pre - hp_crit_post
    sf_no_crit = sf_dmg <= 4.5
    env.cmd("effect clear BobUser")

    _assert(not instant_eaten, "golden apple was consumed instantaneously (<0.2s, expected ~32t)")
    _assert(gapple_eff, "golden apple did not apply Regen/Absorption effects after 32+ ticks")
    _assert(totem_ev and hp_totem > 0.0, f"totem failed to save player: event={totem_ev}, hp={hp_totem}")
    _assert(arrow_spawned, "bow charge+release did not spawn arrow ADD_ENTITY")
    _assert(sf_no_crit, f"slow_falling player landed crit damage={sf_dmg:.2f} (expected <= 4.5; P3)")

    return (
        "gapple ~32t + effects, totem save (ev 35), arrow spawn, slow_falling blocks crit",
        f"instant={instant_eaten}, gapple_eff={gapple_eff}, totem={totem_ev}(hp={hp_totem:.1f}), arrow={arrow_spawned}, sf_dmg={sf_dmg:.2f}",
    )


def test_fire_lava_no_velocity_slam(env: SuiteEnv) -> tuple[str, str]:
    alice, _ = _ensure_players(env)
    bx, bz = 8, 8
    env.cmd(f"setblock {bx} {FLAT_FLOOR_Y+1} {bz} minecraft:fire")
    env.tp(alice, bx + 0.5, FLAT_FEET_Y, bz + 0.5)
    env.pump_all(0.1)
    alice.clear_logs()
    env.pump_all(1.8)
    env.cmd(f"setblock {bx} {FLAT_FLOOR_Y+1} {bz} minecraft:air")
    env.cmd(f"tp AliceOp 0.5 {FLAT_FEET_Y} 0.5")
    motions = [m for m in alice.play.entity_motions if m["id"] == alice.play.player_id]
    slam_motions = [m for m in motions if m["vy"] <= 0.0]
    _assert(not slam_motions, f"fire tick sent spurious non-positive SET_ENTITY_MOTION ({slam_motions}; C3)")
    return (
        "fire damage ticks send zero spurious downward/zero SET_ENTITY_MOTION",
        f"motions={len(motions)}, slams={len(slam_motions)}",
    )


def test_tnt_creeper_explosion_damage(env: SuiteEnv) -> tuple[str, str]:
    alice, _ = _ensure_players(env)
    bx, bz = -8, 8
    env.cmd(f"fill {bx-2} {FLAT_FLOOR_Y} {bz-2} {bx+2} {FLAT_FLOOR_Y} {bz+2} minecraft:stone")
    env.cmd(f"fill {bx-2} {FLAT_FLOOR_Y+1} {bz-2} {bx+2} {FLAT_FLOOR_Y+3} {bz+2} minecraft:air")
    env.cmd(f"setblock {bx+1} {FLAT_FLOOR_Y+1} {bz} minecraft:cobblestone")
    # Stand 2.5 blocks away on stone floor (takes heavy blast damage; check damage_events too if lethal)
    env.tp(alice, bx + 0.5, FLAT_FEET_Y, bz + 2.5)
    env.pump_all(0.1)
    env.cmd("effect give AliceOp minecraft:instant_health 1 10 true")
    env.pump_all(0.15)
    env.cmd("effect clear AliceOp")
    hp_pre = env.parse_health("AliceOp") or 20.0
    alice.clear_logs()

    env.cmd(f"summon minecraft:tnt {bx + 0.5} {FLAT_FEET_Y} {bz + 0.5} {{fuse:10}}")
    env.pump_all(1.1)
    hp_post = env.parse_health("AliceOp") or 0.0
    saw_explode = len(alice.explode_events) > 0
    saw_dmg_ev = any(e["entity_id"] == alice.play.player_id for e in alice.play.damage_events)
    block_gone = env.test_block_is(bx + 1, FLAT_FLOOR_Y + 1, bz, "minecraft:air")
    tnt_dmg = hp_pre - hp_post
    if hp_post <= 0.0:
        # Respawn Alice cleanly before creeper sub-check
        alice.send_client_command(wpd.CLIENT_CMD_PERFORM_RESPAWN)
        env.pump_all(0.35)
        env.tp(alice, bx + 0.5, FLAT_FEET_Y, bz + 2.5)

    env.cmd("effect give AliceOp minecraft:instant_health 1 10 true")
    env.pump_all(0.1)
    env.cmd("effect clear AliceOp")
    alice.clear_logs()
    env.cmd(f"summon minecraft:creeper {bx + 0.5} {FLAT_FEET_Y} {bz + 0.5} {{ignited:1b,Fuse:10s}}")
    env.pump_all(1.1)
    creeper_explode = len(alice.explode_events) > 0
    if (env.parse_health("AliceOp") or 0.0) <= 0.0:
        alice.send_client_command(wpd.CLIENT_CMD_PERFORM_RESPAWN)
        env.pump_all(0.3)
    env.cmd(f"fill {bx-2} {FLAT_FLOOR_Y} {bz-2} {bx+2} {FLAT_FLOOR_Y} {bz+2} minecraft:grass_block")
    env.cmd(f"fill {bx-2} {FLAT_FLOOR_Y+1} {bz-2} {bx+2} {FLAT_FLOOR_Y+3} {bz+2} minecraft:air")

    _assert(saw_explode, "TNT explosion did not emit PLAY_CB_EXPLODE")
    _assert(block_gone, "TNT explosion did not break adjacent cobblestone")
    _assert(tnt_dmg > 0.0 or saw_dmg_ev, f"TNT explosion dealt {tnt_dmg:.1f} dmg (hp {hp_pre:.1f}->{hp_post:.1f}, dmg_ev={saw_dmg_ev}, explodes={alice.explode_events}, expected > 0)")
    _assert(creeper_explode, "ignited creeper did not emit PLAY_CB_EXPLODE")

    return (
        "TNT & creeper emit EXPLODE, destroy blocks, and damage nearby player",
        f"tnt_explode={saw_explode}, block_gone={block_gone}, tnt_dmg={tnt_dmg:.1f}, creeper_explode={creeper_explode}",
    )


def test_portal_nether_end_behavior(env: SuiteEnv) -> tuple[str, str]:
    alice, _ = _ensure_players(env)
    alice.clear_logs()
    out_nether = env.cmd("execute in minecraft:the_nether run tp AliceOp 0.5 70.0 0.5")
    env.pump_all(0.5)
    saw_nether_respawn = any("nether" in str(r.get("common", {}).get("dimension", "")) for r in alice.play.respawns)
    env.cmd("execute in minecraft:the_end run tp AliceOp 0.5 70.0 0.5")
    env.pump_all(0.5)
    saw_end_respawn = any("end" in str(r.get("common", {}).get("dimension", "")) for r in alice.play.respawns)
    env.cmd(f"execute in minecraft:overworld run tp AliceOp 0.5 {FLAT_FEET_Y} 0.5")
    env.pump_all(0.5)

    bx, bz = 12, -4
    env.cmd(f"setblock {bx} {FLAT_FLOOR_Y+1} {bz} minecraft:obsidian")
    portal_out = env.cmd(f"setblock {bx} {FLAT_FLOOR_Y+2} {bz} minecraft:nether_portal[axis=x]")
    portal_ok = env.test_block_is(bx, FLAT_FLOOR_Y + 2, bz, "minecraft:nether_portal")
    env.cmd(f"setblock {bx} {FLAT_FLOOR_Y+2} {bz} minecraft:air")
    env.cmd(f"setblock {bx} {FLAT_FLOOR_Y+1} {bz} minecraft:air")

    _assert("error" not in out_nether.lower() and "unknown" not in out_nether.lower(), f"nether execute failed: {out_nether}")
    _assert(saw_nether_respawn, f"nether dim transfer did not send RESPAWN(the_nether); respawns={alice.play.respawns}")
    _assert(saw_end_respawn, f"end dim transfer did not send RESPAWN(the_end); respawns={alice.play.respawns}")
    _assert(portal_ok, f"nether_portal block failed to place: {portal_out}")

    return (
        "nether & end dimension transfers emit RESPAWN; nether_portal block valid",
        f"nether_respawn={saw_nether_respawn}, end_respawn={saw_end_respawn}, portal_ok={portal_ok}",
    )


def test_anvil_chest_hopper_sync(env: SuiteEnv) -> tuple[str, str]:
    alice, bob = _ensure_players(env)
    bx, bz = -10, 0
    by = FLAT_FLOOR_Y + 1
    env.cmd(f"fill {bx-1} {by} {bz-1} {bx+3} {by+2} {bz+1} minecraft:air")
    env.cmd(f"setblock {bx} {by} {bz} minecraft:chest")
    env.cmd(f"item replace block {bx} {by} {bz} container.0 with minecraft:gold_ingot 64")
    env.cmd("item replace entity AliceOp weapon.mainhand with minecraft:air")
    env.cmd("item replace entity BobUser weapon.mainhand with minecraft:air")
    env.tp(alice, bx + 0.5, FLAT_FEET_Y, bz + 1.5, yaw=180.0, pitch=25.0)
    env.tp(bob, bx + 0.5, FLAT_FEET_Y, bz - 1.5, yaw=0.0, pitch=25.0)
    env.pump_all(0.2)
    alice.clear_logs()
    bob.clear_logs()

    alice.send_use_item_on(bx, by, bz, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
    bob.send_use_item_on(bx, by, bz, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
    env.pump_all(0.4)
    _assert(len(alice.play.open_screens) > 0, f"Alice chest OPEN_SCREEN not received (acks={alice.play.block_changed_acks}, chats={alice.play.system_chats})")
    _assert(len(bob.play.open_screens) > 0, "Bob chest OPEN_SCREEN not received")
    aw = alice.play.open_screens[-1]["container_id"]
    bw = bob.play.open_screens[-1]["container_id"]

    # R6-01 concurrent double-pickup ABA dupe check on slot 0
    alice.send_container_click(aw, alice.current_state_id(aw), 0, 0, 0, [], wpd.HashedStack.empty())
    bob.send_container_click(bw, bob.current_state_id(bw), 0, 0, 0, [], wpd.HashedStack.empty())
    env.pump_all(0.25)
    alice.send_container_click(aw, alice.current_state_id(aw), 0, 0, 0, [], wpd.HashedStack.empty())
    bob.send_container_click(bw, bob.current_state_id(bw), 0, 0, 0, [], wpd.HashedStack.empty())
    env.pump_all(0.25)
    alice.send_container_close(aw)
    bob.send_container_close(bw)
    env.pump_all(0.25)

    chest_data = env.cmd(f"data get block {bx} {by} {bz} Items")
    alice_inv = env.cmd("data get entity AliceOp Inventory")
    bob_inv = env.cmd("data get entity BobUser Inventory")
    total_gold = 0
    for txt in (chest_data, alice_inv, bob_inv):
        for m in re.finditer(r"gold_ingot[^}]*count:\s*(\d+)b?|count:\s*(\d+)b?[^}]*gold_ingot", txt):
            total_gold += int(m.group(1) or m.group(2))

    # Anvil open + rename sync
    env.cmd(f"setblock {bx+2} {by} {bz} minecraft:anvil")
    env.tp(alice, bx + 2.5, FLAT_FEET_Y, bz + 2.0, yaw=180.0, pitch=20.0)
    alice.clear_logs()
    alice.send_use_item_on(bx + 2, by, bz, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
    env.pump_all(0.3)
    anvil_opened = len(alice.play.open_screens) > 0
    if anvil_opened:
        anvil_w = alice.play.open_screens[-1]["container_id"]
        alice.send_rename_item("Blade")
        env.pump_all(0.15)
        alice.send_container_close(anvil_w)
        env.pump_all(0.15)

    # Hopper feeding chest
    env.cmd(f"setblock {bx} {by} {bz} minecraft:chest")
    env.cmd(f"setblock {bx} {by+1} {bz} minecraft:hopper[facing=down]")
    env.cmd(f"item replace block {bx} {by+1} {bz} container.0 with minecraft:diamond 1")
    env.pump_all(1.0)
    hopper_chest = env.cmd(f"data get block {bx} {by} {bz} Items")
    hopper_moved = "diamond" in hopper_chest

    env.cmd(f"fill {bx-1} {by} {bz-1} {bx+3} {by+2} {bz+1} minecraft:air")
    _assert(total_gold <= 64, f"R6-01 chest dupe detected: total gold={total_gold} > 64")
    _assert(anvil_opened, "anvil OPEN_SCREEN not received")
    _assert(hopper_moved, f"hopper did not push diamond into chest; chest Items={hopper_chest}")

    return (
        "chest concurrent clicks conserve (<=64), anvil opens, hopper pushes to chest",
        f"total_gold={total_gold}, anvil_opened={anvil_opened}, hopper_moved={hopper_moved}",
    )


def test_spectator_click_to_pov(env: SuiteEnv) -> tuple[str, str]:
    alice, bob = _ensure_players(env)
    env.cmd("gamemode spectator AliceOp")
    env.tp(alice, 0.5, FLAT_FEET_Y, 0.5)
    env.tp(bob, 2.5, FLAT_FEET_Y, 0.5)
    env.pump_all(0.2)
    alice.clear_logs()

    # 1. Right-click / INTERACT enters Bob's POV
    alice.send_interact(bob.play.player_id, hand=0)
    env.pump_all(0.25)
    inter_pov = bob.play.player_id in alice.camera_events

    # 2. Sneak exits back to Alice's own camera
    alice.clear_logs()
    alice.send_player_input(INPUT_SHIFT)
    env.pump_all(0.25)
    alice.send_player_input(0)
    env.pump_all(0.15)
    sneak_exit_1 = alice.play.player_id in alice.camera_events

    # 3. Left-click / ATTACK enters Bob's POV (C2 / player-reported bug)
    alice.clear_logs()
    alice.send_attack(bob.play.player_id)
    env.pump_all(0.25)
    attack_pov = bob.play.player_id in alice.camera_events

    # 4. Sneak exits back to Alice's own camera
    alice.clear_logs()
    alice.send_player_input(INPUT_SHIFT)
    env.pump_all(0.25)
    alice.send_player_input(0)
    env.pump_all(0.15)
    sneak_exit_2 = alice.play.player_id in alice.camera_events

    # 5. Control: /spectate command path
    alice.clear_logs()
    spec_reply = env.cmd("execute as AliceOp run spectate BobUser")
    env.pump_all(0.25)
    cmd_pov = bob.play.player_id in alice.camera_events
    if not cmd_pov:
        alice.send_chat_command("spectate BobUser")
        env.pump_all(0.25)
        cmd_pov = bob.play.player_id in alice.camera_events
    alice.send_chat_command("spectate")
    env.pump_all(0.15)

    env.cmd("gamemode survival AliceOp")
    _assert(
        inter_pov and attack_pov and sneak_exit_1 and sneak_exit_2,
        f"spectator click-to-POV incomplete: interact={inter_pov}, sneak1={sneak_exit_1}, "
        f"attack={attack_pov}, sneak2={sneak_exit_2}, cmd_pov={cmd_pov} (reply={spec_reply!r})",
    )

    return (
        "INTERACT & ATTACK -> SET_CAMERA(target); SHIFT -> SET_CAMERA(self)",
        f"interact={inter_pov}, sneak1={sneak_exit_1}, attack={attack_pov}, sneak2={sneak_exit_2}, cmd_pov={cmd_pov}",
    )


def test_place_structure_template_forceload(env: SuiteEnv) -> tuple[str, str]:
    _ensure_players(env)
    fl_add = env.cmd("forceload add 0 0")
    fl_query = env.cmd("forceload query")
    fl_rm = env.cmd("forceload remove 0 0")
    fl_ok = ("unknown" not in fl_add.lower() and "marked" in fl_add.lower()) or ("0, 0" in fl_query)

    place_struct = env.cmd("place structure minecraft:village_plains 32 64 32")
    place_tmpl = env.cmd("place template minecraft:village/plains/town_centers/plains_fountain_01 32 64 32")
    struct_ok = "unknown" not in place_struct.lower() and "syntax error" not in place_struct.lower()
    tmpl_ok = "unknown" not in place_tmpl.lower() and "syntax error" not in place_tmpl.lower()

    _assert(fl_ok, f"/forceload failed: add={fl_add!r}, query={fl_query!r}, rm={fl_rm!r}")
    _assert(struct_ok, f"/place structure unavailable or failed: {place_struct!r}")
    _assert(tmpl_ok, f"/place template unavailable or failed: {place_tmpl!r}")

    return (
        "/forceload add/query/remove, /place structure, /place template all supported",
        f"forceload={fl_ok}, structure={place_struct[:40]!r}, template={place_tmpl[:40]!r}",
    )


def test_t9_effects_haste_mining_fatigue(env: SuiteEnv) -> tuple[str, str]:
    alice, _ = _ensure_players(env)
    alice.clear_logs()
    r1 = env.cmd("effect give AliceOp minecraft:haste 30 1")
    r2 = env.cmd("effect give AliceOp minecraft:mining_fatigue 30 0")
    env.pump_all(0.35)

    haste_pkts = [
        u for u in alice.play.mob_effect_updates
        if u["entity_id"] == alice.play.player_id and u["effect_id"] == EFFECT_ID_HASTE
    ]
    fatigue_pkts = [
        u for u in alice.play.mob_effect_updates
        if u["entity_id"] == alice.play.player_id and u["effect_id"] == EFFECT_ID_MINING_FATIGUE
    ]
    env.cmd("effect clear AliceOp")

    _assert(
        bool(haste_pkts) and haste_pkts[-1]["amplifier"] == 1 and haste_pkts[-1]["duration_ticks"] > 0,
        f"Haste(2) UPDATE_MOB_EFFECT missing/wrong: reply={r1!r}, pkts={haste_pkts}",
    )
    _assert(
        bool(fatigue_pkts) and fatigue_pkts[-1]["amplifier"] == 0 and fatigue_pkts[-1]["duration_ticks"] > 0,
        f"MiningFatigue(3) UPDATE_MOB_EFFECT missing/wrong: reply={r2!r}, pkts={fatigue_pkts}",
    )

    return (
        "Haste(2) & MiningFatigue(3) emit PLAY_CB_UPDATE_MOB_EFFECT with matching id/amp/duration",
        f"haste={haste_pkts[-1]}, fatigue={fatigue_pkts[-1]}",
    )


def test_t6_weather_game_event_and_playsound(env: SuiteEnv) -> tuple[str, str]:
    alice, _ = _ensure_players(env)
    alice.clear_logs()
    env.cmd("weather rain")
    env.pump_all(0.35)
    rain_events = [e for e in alice.play.game_events if e["event"] in (1, 2, 7, 8)]

    alice.clear_logs()
    env.cmd("weather clear")
    env.pump_all(0.35)
    clear_events = [e for e in alice.play.game_events if e["event"] in (1, 2, 7, 8)]

    alice.clear_logs()
    ps_reply = env.cmd("playsound minecraft:entity.experience_orb.pickup master AliceOp ~ ~ ~ 1 1")
    env.pump_all(0.3)
    sound_pkts = alice.play.sounds

    _assert(bool(rain_events), f"/weather rain emitted no PLAY_CB_GAME_EVENT (events={alice.play.game_events})")
    _assert(bool(clear_events), f"/weather clear emitted no PLAY_CB_GAME_EVENT (events={alice.play.game_events})")
    _assert(bool(sound_pkts), f"/playsound emitted no PLAY_CB_SOUND (reply={ps_reply!r})")

    return (
        "/weather rain/clear emit PLAY_CB_GAME_EVENT; /playsound emits PLAY_CB_SOUND",
        f"rain_evs={len(rain_events)}, clear_evs={len(clear_events)}, sounds={len(sound_pkts)}",
    )


def test_t7_item_replace_entity_equipment(env: SuiteEnv) -> tuple[str, str]:
    alice, bob = _ensure_players(env)
    env.tp(alice, 0.5, FLAT_FEET_Y, 0.5)
    env.tp(bob, 2.5, FLAT_FEET_Y, 0.5)
    env.pump_all(0.15)
    alice.clear_logs()
    bob.clear_logs()

    r1 = env.cmd("item replace entity AliceOp weapon.mainhand with minecraft:diamond_sword")
    r2 = env.cmd("item replace entity AliceOp armor.head with minecraft:diamond_helmet")
    env.pump_all(0.35)

    bob_eq = [e for e in bob.play.equipment_updates if e["entity_id"] == alice.play.player_id]
    _assert(
        bool(bob_eq),
        f"tracker Bob received ZERO PLAY_CB_SET_EQUIPMENT for Alice after item replace entity (r1={r1!r}, r2={r2!r}; T7)",
    )
    slots_seen = {slot for ev in bob_eq for slot, _ in ev.get("entries", [])}
    _assert(0 in slots_seen and 5 in slots_seen, f"expected mainhand(0) and head(5) in SET_EQUIPMENT, got slots={slots_seen}")

    return (
        "item replace entity broadcasts PLAY_CB_SET_EQUIPMENT to trackers for mainhand+armor",
        f"bob_eq_pkts={len(bob_eq)}, slots={sorted(slots_seen)}",
    )


def test_t3_item_drop_floor_y_and_pickup_delay(env: SuiteEnv) -> tuple[str, str]:
    alice, _ = _ensure_players(env)
    bx, bz = 0, -10
    plat_y = 80
    env.cmd("kill @e[type=item]")
    env.cmd(f"fill {bx-2} {plat_y} {bz-2} {bx+2} {plat_y} {bz+2} minecraft:stone")
    env.cmd(f"fill {bx-2} {plat_y+1} {bz-2} {bx+2} {plat_y+5} {bz+2} minecraft:air")
    env.tp(alice, bx + 2.0, plat_y + 1.0, bz + 2.0)
    env.pump_all(0.15)

    env.cmd(
        f"summon minecraft:item {bx + 0.5} {plat_y + 3.0} {bz + 0.5} "
        '{Item:{id:"minecraft:diamond",count:1},PickupDelay:40s}'
    )
    env.pump_all(1.0)
    pos = env.parse_pos("@e[type=item,limit=1]")
    pd_initial = env.parse_pickup_delay("@e[type=item,limit=1]")

    _assert(pos is not None, "could not query dropped item Pos via /data get")
    item_y = pos[1]
    on_platform = (plat_y + 0.8) <= item_y <= (plat_y + 1.5)

    env.cmd("kill @e[type=item]")
    env.tp(alice, bx + 0.5, plat_y + 1.0, bz + 0.5)
    env.cmd("item replace entity AliceOp weapon.mainhand with minecraft:emerald 1")
    env.pump_all(0.15)
    alice.clear_logs()
    alice.send_player_action(PLAYER_ACTION_DROP_ITEM)
    env.pump_all(0.25)
    instant_pickup = bool(alice.play.take_item_entities)
    thrown_pd = env.parse_pickup_delay("@e[type=item,limit=1]")

    env.cmd("kill @e[type=item]")
    env.cmd(f"fill {bx-2} {plat_y} {bz-2} {bx+2} {plat_y} {bz+2} minecraft:air")
    _assert(on_platform, f"item dropped above y={plat_y} platform ended at y={item_y:.2f} instead of ~{plat_y+1}.0 (T3)")
    _assert(not instant_pickup, f"thrown item was picked up immediately (<0.25s; PickupDelay={thrown_pd})")

    return (
        "item lands on real terrain y=81.0 (not spawn_y) and respects pickup delay",
        f"item_y={item_y:.2f}, pd_initial={pd_initial}, thrown_pd={thrown_pd}, instant_pickup={instant_pickup}",
    )


def test_command_feedback_ops_only(env: SuiteEnv) -> tuple[str, str]:
    alice, bob = _ensure_players(env)
    carol = env.connect("CarolOp", -2.5, FLAT_FEET_Y, 0.5, mode="survival")
    try:
        alice.clear_logs()
        bob.clear_logs()
        carol.clear_logs()

        # 1. OP Alice runs admin command
        alice.send_chat_command("gamemode creative AliceOp")
        env.pump_all(0.35)
        alice_saw_reply = any("creative" in msg.lower() for msg, _ in alice.play.system_chats)
        carol_saw_admin = any("[aliceop:" in msg.lower() for msg, _ in carol.play.system_chats)
        bob_saw_admin = any("[aliceop:" in msg.lower() or "creative" in msg.lower() for msg, _ in bob.play.system_chats)

        # 2. RCON runs admin command (broadcast-rcon-to-ops=true)
        alice.clear_logs()
        bob.clear_logs()
        carol.clear_logs()
        env.cmd("gamemode survival AliceOp")
        env.pump_all(0.35)
        bob_saw_rcon = any("[server:" in msg.lower() or "survival" in msg.lower() for msg, _ in bob.play.system_chats)
        carol_saw_rcon = any("[server:" in msg.lower() for msg, _ in carol.play.system_chats)

        _assert(not bob_saw_admin, f"non-op Bob received OP command feedback: {bob.play.system_chats}")
        _assert(not bob_saw_rcon, f"non-op Bob received RCON command feedback: {bob.play.system_chats}")
        _assert(alice_saw_reply, f"sender AliceOp did not receive own command reply: {alice.play.system_chats}")
        _assert(carol_saw_admin, f"OP CarolOp did not receive [AliceOp: ...] feedback: {carol.play.system_chats}")
        _assert(carol_saw_rcon, f"OP CarolOp did not receive [Server: ...] feedback: {carol.play.system_chats}")
        return (
            "admin/RCON feedback relayed to OPs only; non-OP receives none",
            f"alice_reply={alice_saw_reply}, carol_admin={carol_saw_admin}, carol_rcon={carol_saw_rcon}, bob_leak={bob_saw_admin or bob_saw_rcon}",
        )
    finally:
        env.disconnect("CarolOp")


def test_extra_historical_fixes_smoke(env: SuiteEnv) -> tuple[str, str]:
    alice, bob = _ensure_players(env)
    # 1. Non-op command privilege check
    bob.clear_logs()
    bob.send_chat_command("gamemode creative BobUser")
    env.pump_all(0.25)
    bob_denied = any("permission" in m.lower() or "unknown" in m.lower() for m, _ in bob.play.system_chats)

    # 2. Out-of-range pitch clamp / no crash (R6-45)
    bob.send_move_rot(0.0, 150.0, on_ground=True)
    env.pump_all(0.2)
    rot_out = env.cmd("data get entity BobUser Rotation")
    m_rot = re.search(r"\[\s*(-?\d+(?:\.\d+)?)[fFdD]?\s*,\s*(-?\d+(?:\.\d+)?)[fFdD]?\s*\]", rot_out)
    pitch_clamped = m_rot is not None and abs(float(m_rot.group(2))) <= 90.01

    # 3. Spectator reconnect stays clean spectator (discord R1)
    env.cmd("gamemode spectator AliceOp")
    env.pump_all(0.15)
    env.disconnect("AliceOp")
    env.connect("AliceOp", 0.5, FLAT_FEET_Y, 0.5, mode="spectator")
    spec_ok = True
    gm_data = env.cmd("data get entity AliceOp playerGameType")
    if ":" in gm_data and "3" not in gm_data:
        spec_ok = False
    env.cmd("gamemode survival AliceOp")

    # 4. /data get entity format check (parity matrix)
    dg = env.cmd("data get entity BobUser Health")
    dg_ok = "has the following entity data" in dg

    _assert(bob_denied, f"non-op Bob was not denied /gamemode creative: {bob.play.system_chats}")
    _assert(dg_ok, f"/data get entity reply format unexpected: {dg!r}")
    _assert(pitch_clamped, f"pitch 150.0 was not clamped to [-90, 90] (R6-45): {rot_out!r}")
    _assert(spec_ok, f"spectator reconnect lost spectator gamemode (R1): {gm_data!r}")

    return (
        "non-op denied, /data get format ok, pitch clamped <=90, spec reconnect clean",
        f"bob_denied={bob_denied}, dg_ok={dg_ok}, pitch_clamped={pitch_clamped}, spec_ok={spec_ok}",
    )


ALL_TESTS: list[tuple[str, str, str, Callable[[SuiteEnv], tuple[str, str]]]] = [
    ("block_place_break_sync", "blocks", "parity-matrix / playtest-1212 RCA7", test_block_place_break_sync),
    ("block_slab_stair_bed_waterlog", "blocks", "parity-matrix / block placement", test_block_slab_stair_bed_waterlog),
    ("falling_sand_no_crush_damage", "blocks", "72h-audit C1", test_falling_sand_no_crush_damage),
    ("boat_horse_mount_dismount", "vehicles", "core / R6-21 / RCA6", test_boat_horse_mount_dismount),
    ("shield_delay_kb_vector", "combat", "RCA2 / discord P6", test_shield_delay_kb_vector),
    ("totem_gapple_arrow_combat", "combat", "core / discord P3 / R6-06", test_totem_gapple_arrow_combat),
    ("fire_lava_no_velocity_slam", "combat", "72h-audit C3", test_fire_lava_no_velocity_slam),
    ("tnt_creeper_explosion_damage", "explosions", "core / 72h-audit C5 / R6-08", test_tnt_creeper_explosion_damage),
    ("portal_nether_end_behavior", "portals", "core / playtest-1212 B1", test_portal_nether_end_behavior),
    ("anvil_chest_hopper_sync", "containers", "core / round6 R6-01 / R6-04 / B6.1", test_anvil_chest_hopper_sync),
    ("spectator_click_to_pov", "spectator", "72h-audit C2 / U1", test_spectator_click_to_pov),
    ("place_structure_template_forceload", "commands", "core / /place + /forceload", test_place_structure_template_forceload),
    ("t9_effects_haste_mining_fatigue", "effects", "crossplay-E2E T9", test_t9_effects_haste_mining_fatigue),
    ("t6_weather_game_event_and_playsound", "weather_audio", "crossplay-E2E T6", test_t6_weather_game_event_and_playsound),
    ("t7_item_replace_entity_equipment", "equipment", "crossplay-E2E T7", test_t7_item_replace_entity_equipment),
    ("t3_item_drop_floor_y_and_pickup_delay", "items", "crossplay-E2E T3", test_t3_item_drop_floor_y_and_pickup_delay),
    ("command_feedback_ops_only", "commands", "core / admin feedback broadcast", test_command_feedback_ops_only),
    ("extra_historical_fixes_smoke", "misc", "parity-matrix / R6-45 / discord R1", test_extra_historical_fixes_smoke),
]


def run_self_test() -> int:
    w = wpd.PacketWriter()
    w.write_varint(42)
    assert parse_set_camera(w.to_bytes()) == 42

    wp = wpd.PacketWriter()
    wp.write_varint(7)
    wp.write_varint(2)
    wp.write_varint(11)
    wp.write_varint(12)
    parsed = parse_set_passengers(wp.to_bytes())
    assert parsed == {"vehicle_id": 7, "passengers": [11, 12]}, parsed

    we = wpd.PacketWriter()
    we.write_f64_be(1.5)
    we.write_f64_be(64.0)
    we.write_f64_be(-2.5)
    we.write_f32_be(4.0)
    we.write_i32_be(12)
    ex = parse_explode_header(we.to_bytes())
    assert ex["radius"] == 4.0 and ex["block_count"] == 12, ex

    syn_lang = {
        "chat.type.admin": "[%s: %s]",
        "commands.gamemode.success.self": "Set own game mode to %s",
        "commands.gamemode.success.other": "Set %s's game mode to %s",
        "gameMode.creative": "Creative Mode",
        "gameMode.survival": "Survival Mode",
        "test.pos": "%2$s before %1$s (100%%)",
    }
    gm_self = {
        "translate": "commands.gamemode.success.self",
        "with": [{"translate": "gameMode.creative"}],
        "fallback": "Set own game mode to Creative Mode",
    }
    assert flatten_text_component(gm_self, syn_lang) == "Set own game mode to Creative Mode"
    assert flatten_text_component(gm_self, None) == "Set own game mode to Creative Mode"
    assert (
        flatten_text_component(
            {"translate": "commands.gamemode.success.self", "with": [{"translate": "gameMode.creative"}]},
            None,
        )
        == "commands.gamemode.success.self(gameMode.creative)"
    )
    admin_tc = {
        "translate": "chat.type.admin",
        "with": [
            "AliceOp",
            {
                "translate": "commands.gamemode.success.other",
                "with": ["BobUser", {"translate": "gameMode.survival"}],
            },
        ],
    }
    assert flatten_text_component(admin_tc, syn_lang) == "[AliceOp: Set BobUser's game mode to Survival Mode]"
    assert flatten_text_component({"translate": "test.pos", "with": ["A", "B"]}, syn_lang) == "B before A (100%)"
    assert flatten_text_component({"text": "hi ", "extra": [gm_self]}, syn_lang) == "hi Set own game mode to Creative Mode"

    ws = wpd.PacketWriter()
    ws.write_bytes(
        wpd.encode_nbt_compound_tag(
            {
                "translate": "commands.gamemode.success.self",
                "with": [{"translate": "gameMode.creative"}],
            }
        )
    )
    ws.write_bool(False)
    decoded_msg, decoded_ov = parse_system_chat(ws.to_bytes(), syn_lang)
    assert decoded_msg == "Set own game mode to Creative Mode" and decoded_ov is False, (decoded_msg, decoded_ov)

    print(f"self-test OK ({len(ALL_TESTS)} regression tests registered)")
    return 0


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="XBeichen historical bughunt live E2E regression suite")
    ap.add_argument("--bin", default="/tmp/xbeichen-base-6b3fe28", help="Path to xbeichen binary")
    ap.add_argument("--vanilla-data", default=DEFAULT_VANILLA_DATA, help="Path to vanilla-data directory")
    ap.add_argument("--port", type=int, default=DEFAULT_PORT, help="TCP game port (default 32510)")
    ap.add_argument("--rcon-port", type=int, default=DEFAULT_RCON_PORT, help="RCON port (default 32511)")
    ap.add_argument("--rcon-password", default=DEFAULT_RCON_PASSWORD, help="RCON password")
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED, help="World seed")
    ap.add_argument("--only", default="", help="Comma-separated subset of test names to run")
    ap.add_argument("--json-out", default="", help="Optional path to write JSON report")
    ap.add_argument("--self-test", action="store_true", help="Run offline codec self-test only")
    return ap.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        return run_self_test()

    only_set = {x.strip() for x in args.only.split(",") if x.strip()}
    selected = [t for t in ALL_TESTS if not only_set or t[0] in only_set]
    if not selected:
        print(f"No tests matched --only={args.only!r}", file=sys.stderr)
        return 2

    env = SuiteEnv(
        bin_path=args.bin,
        vanilla_data=args.vanilla_data,
        port=args.port,
        rcon_port=args.rcon_port,
        rcon_password=args.rcon_password,
        seed=args.seed,
    )
    results: list[TestResult] = []
    try:
        print(f"Starting {args.bin} on port={args.port} rcon={args.rcon_port} seed={args.seed} ...")
        env.start()
        print(f"Server ready (actual port={env.port} rcon={env.rcon_port}). Running {len(selected)} tests.\n")
        for name, category, source, fn in selected:
            t0 = time.monotonic()
            try:
                expected, observed = fn(env)
                status = "PASS"
            except Exception as exc:
                expected = f"see {name}"
                observed = f"{type(exc).__name__}: {exc}"
                status = "FAIL"
            dt_ms = (time.monotonic() - t0) * 1000.0
            res = TestResult(
                name=name,
                category=category,
                source=source,
                status=status,
                expected=expected,
                observed=observed,
                duration_ms=round(dt_ms, 1),
            )
            results.append(res)
            print(f"[{status:4s}] {name:40s} ({dt_ms:6.1f} ms)  {observed}")
    finally:
        env.stop()

    passed = sum(1 for r in results if r.status == "PASS")
    failed = sum(1 for r in results if r.status == "FAIL")
    print(f"\nSummary: {passed}/{len(results)} PASS, {failed} FAIL")
    if args.json_out:
        with open(args.json_out, "w", encoding="utf-8") as fh:
            json.dump({"passed": passed, "failed": failed, "results": [asdict(r) for r in results]}, fh, indent=2)
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
