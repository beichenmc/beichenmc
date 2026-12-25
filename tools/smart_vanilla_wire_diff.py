#!/usr/bin/env python3
"""Live Vanilla 26.4.1 vs XBeichen packet-by-packet wire-diff harness.

Zero-dependency (stdlib-only) differential harness that boots real Vanilla
`server-26.4.1.jar` and XBeichen side by side on ephemeral loopback ports in
clean temp worlds, connects protocol-779 clients to both, captures every
relevant S2C packet, semantically normalizes entity IDs, float noise (1e-5),
and volatile sequence/state/timestamp counters, and compares packet-by-packet
plus RCON state across 10 high-yield blind-spot scenarios:

  1. metadata_variants      - SetEntityData field indices, serializer types, values
  2. container_clicks       - chest + crafting_table clicks & final inventories
  3. anvil_furnace_brewing  - anvil rename/XP, furnace cook/lit, brewing fuel/brew
  4. projectiles_knockback  - arrow/trident/pearl/fireball/snowball + melee KB
  5. portal_respawn         - death/respawn + Nether dimension Respawn/tp
  6. block_fluid_updates    - place/break, waterlog, fluids, cauldron, piston, BEs
  7. mob_interact_events    - shear, milk, tame, breed, villager MerchantOffers
  8. tracking_order         - out-of-range RemoveEntities & re-entry packet order
  9. effects_attributes_drops - effects, attributes, XP orb & item pickup
 10. command_tree_feedback  - Commands tree + live command feedback & state

Usage:
  python3 tools/smart_vanilla_wire_diff.py --self-test
  python3 tools/smart_vanilla_wire_diff.py \\
      --vanilla-jar /path/to/server-26.4.1.jar \\
      --xbeichen /path/to/xbeichen \\
      --vanilla-data /path/to/vanilla-data \\
      --scenarios all \\
      --json-out /tmp/xb_v3_build/smart_wire_diff_report.json
"""

from __future__ import annotations

import argparse
import datetime
import json
import math
import os
import re
import struct
import sys
import time
from dataclasses import dataclass, field
from typing import Any, Callable, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import lockstep_xbeichen as ls  # noqa: E402
import wire_parity_diff as wpd  # noqa: E402

E2EError = wpd.E2EError
DecodeError = wpd.DecodeError
PacketReader = wpd.PacketReader
PROTOCOL_779 = wpd.PROTOCOL_779

# Additional MC 26.4.1 (protocol 779) clientbound packet IDs beyond wire_parity_diff.py
CONFIG_CB_COMMANDS = 21
PLAY_CB_ADD_ENTITY_MOTION = 2
PLAY_CB_BLOCK_ENTITY_DATA = 7
PLAY_CB_BLOCK_EVENT = 8
PLAY_CB_COMMANDS = 17
PLAY_CB_DISGUISED_CHAT = 34
PLAY_CB_MERCHANT_OFFERS = 54
PLAY_CB_SECTION_BLOCKS_UPDATE = 87

DEFAULT_FLOAT_TOL = 1e-5
BOT_NAME = "SmartWireBot"
STAGE_Y = 200  # stone floor block y; feet stand at y=201.0
T7_PEER_NAME = "T7PeerJava"

EQUIP_SLOT_NAMES: dict[int, str] = {
    0: "mainhand",
    1: "offhand",
    2: "feet",
    3: "legs",
    4: "chest",
    5: "head",
    6: "body",
    7: "saddle",
}

OPTIONAL_SCENARIO_NAMES = [
    "t7_observer",
]

SCENARIO_NAMES = [
    "metadata_variants",
    "container_clicks",
    "anvil_furnace_brewing",
    "projectiles_knockback",
    "portal_respawn",
    "block_fluid_updates",
    "mob_interact_events",
    "tracking_order",
    "effects_attributes_drops",
    "command_tree_feedback",
]

PACKET_NAMES: dict[int, str] = {
    wpd.PLAY_CB_ADD_ENTITY: "AddEntity",
    PLAY_CB_ADD_ENTITY_MOTION: "AddEntityMotion",
    wpd.PLAY_CB_ANIMATE: "Animate",
    wpd.PLAY_CB_BLOCK_CHANGED_ACK: "BlockChangedAck",
    wpd.PLAY_CB_BLOCK_DESTRUCTION: "BlockDestruction",
    PLAY_CB_BLOCK_ENTITY_DATA: "BlockEntityData",
    PLAY_CB_BLOCK_EVENT: "BlockEvent",
    wpd.PLAY_CB_BLOCK_UPDATE: "BlockUpdate",
    wpd.PLAY_CB_CHANGE_DIFFICULTY: "ChangeDifficulty",
    PLAY_CB_COMMANDS: "Commands",
    wpd.PLAY_CB_CONTAINER_CLOSE: "ContainerClose",
    wpd.PLAY_CB_CONTAINER_SET_CONTENT: "ContainerSetContent",
    wpd.PLAY_CB_CONTAINER_SET_DATA: "ContainerSetData",
    wpd.PLAY_CB_CONTAINER_SET_SLOT: "ContainerSetSlot",
    wpd.PLAY_CB_COOLDOWN: "Cooldown",
    wpd.PLAY_CB_DAMAGE_EVENT: "DamageEvent",
    PLAY_CB_DISGUISED_CHAT: "DisguisedChat",
    wpd.PLAY_CB_ENTITY_EVENT: "EntityEvent",
    wpd.PLAY_CB_ENTITY_POSITION_SYNC: "EntityPositionSync",
    wpd.PLAY_CB_FORGET_LEVEL_CHUNK: "ForgetLevelChunk",
    wpd.PLAY_CB_GAME_EVENT: "GameEvent",
    wpd.PLAY_CB_HURT_ANIMATION: "HurtAnimation",
    wpd.PLAY_CB_LEVEL_EVENT: "LevelEvent",
    wpd.PLAY_CB_LOGIN: "Login",
    PLAY_CB_MERCHANT_OFFERS: "MerchantOffers",
    wpd.PLAY_CB_MOVE_ENTITY_POS: "MoveEntityPos",
    wpd.PLAY_CB_MOVE_ENTITY_POS_ROT: "MoveEntityPosRot",
    wpd.PLAY_CB_OPEN_SCREEN: "OpenScreen",
    wpd.PLAY_CB_PLAYER_ABILITIES: "PlayerAbilities",
    wpd.PLAY_CB_PLAYER_COMBAT_KILL: "PlayerCombatKill",
    wpd.PLAY_CB_PLAYER_POSITION: "PlayerPosition",
    wpd.PLAY_CB_REMOVE_ENTITIES: "RemoveEntities",
    wpd.PLAY_CB_REMOVE_MOB_EFFECT: "RemoveMobEffect",
    wpd.PLAY_CB_RESPAWN: "Respawn",
    PLAY_CB_SECTION_BLOCKS_UPDATE: "SectionBlocksUpdate",
    wpd.PLAY_CB_SET_CHUNK_CACHE_CENTER: "SetChunkCacheCenter",
    wpd.PLAY_CB_SET_CURSOR_ITEM: "SetCursorItem",
    wpd.PLAY_CB_SET_DEFAULT_SPAWN_POSITION: "SetDefaultSpawnPosition",
    wpd.PLAY_CB_SET_ENTITY_DATA: "SetEntityData",
    wpd.PLAY_CB_SET_ENTITY_MOTION: "SetEntityMotion",
    wpd.PLAY_CB_SET_EQUIPMENT: "SetEquipment",
    wpd.PLAY_CB_SET_EXPERIENCE: "SetExperience",
    wpd.PLAY_CB_SET_HEALTH: "SetHealth",
    wpd.PLAY_CB_SET_HELD_SLOT: "SetHeldSlot",
    wpd.PLAY_CB_SET_PLAYER_INVENTORY: "SetPlayerInventory",
    wpd.PLAY_CB_SET_TIME: "SetTime",
    wpd.PLAY_CB_SOUND: "Sound",
    wpd.PLAY_CB_SOUND_ENTITY: "SoundEntity",
    wpd.PLAY_CB_SWING_ANIMATION: "SwingAnimation",
    wpd.PLAY_CB_SYSTEM_CHAT: "SystemChat",
    wpd.PLAY_CB_TAKE_ITEM_ENTITY: "TakeItemEntity",
    wpd.PLAY_CB_TELEPORT_ENTITY: "TeleportEntity",
    wpd.PLAY_CB_UPDATE_ATTRIBUTES: "UpdateAttributes",
    wpd.PLAY_CB_UPDATE_MOB_EFFECT: "UpdateMobEffect",
}

# ---------------------------------------------------------------------------
# Extra vanilla-data lookups (block state names, menu types, block entities)
# ---------------------------------------------------------------------------


class SmartRegistry:
    def __init__(self, vanilla_data: str):
        self.vanilla_data = vanilla_data
        self.base = wpd.get_registry(vanilla_data)
        self.state_to_block: list[str] = []
        self.state_props_map: list[dict[str, str]] = []
        self.block_entries: dict[str, dict[str, Any]] = {}
        self.blocks_loaded: bool = False
        self.menu_names: dict[int, str] = {}
        self.be_names: dict[int, str] = {}
        self.entity_ids: dict[str, int] = {
            name: pid for pid, name in self.base.entity_names.items()
        }
        self.packet_ids: dict[tuple[str, str], dict[str, int]] = {}
        self.cb_play_names: dict[int, str] = {}
        self.packets_loaded: bool = False
        self._load_blocks(os.path.join(vanilla_data, "data", "blocks.json"))
        self._load_extra_registries(os.path.join(vanilla_data, "data", "registries.json"))
        self._load_packets(os.path.join(vanilla_data, "data", "packets.json"))

    def _load_blocks(self, path: str) -> None:
        if not os.path.isfile(path):
            return
        try:
            with open(path, "r", encoding="utf-8") as fh:
                data = json.load(fh)
            blocks = data.get("blocks", []) if isinstance(data, dict) else []
            state_fields = data.get("state_fields", []) if isinstance(data, dict) else []
            states = data.get("states", []) if isinstance(data, dict) else []
            props_idx = state_fields.index("props") if isinstance(state_fields, list) and "props" in state_fields else -1
            max_state = 0
            for b in blocks:
                if isinstance(b, dict):
                    smax = int(b.get("state_max", 0))
                    if smax > max_state:
                        max_state = smax
            names = [""] * (max_state + 1)
            props_list: list[dict[str, str]] = [{} for _ in range(max_state + 1)]
            entries: dict[str, dict[str, Any]] = {}
            for b in blocks:
                if not isinstance(b, dict):
                    continue
                bname = str(b.get("name", ""))
                smin = int(b.get("state_min", 0))
                smax = int(b.get("state_max", -1))
                pkeys = [str(k) for k in (b.get("property_keys") or [])]
                if bname:
                    entries[bname] = {
                        "state_min": smin,
                        "state_max": smax,
                        "default_state": int(b.get("default_state", smin)),
                        "property_keys": pkeys,
                    }
                for sid in range(smin, smax + 1):
                    if 0 <= sid < len(names):
                        names[sid] = bname
                        if pkeys and props_idx >= 0 and sid < len(states):
                            row = states[sid]
                            if isinstance(row, list) and props_idx < len(row):
                                pvals = row[props_idx]
                                if isinstance(pvals, list) and len(pvals) == len(pkeys):
                                    props_list[sid] = {
                                        k: str(v) for k, v in zip(pkeys, pvals)
                                    }
            self.state_to_block = names
            self.state_props_map = props_list
            self.block_entries = entries
            self.blocks_loaded = bool(entries)
        except Exception:
            self.state_to_block = []
            self.state_props_map = []
            self.block_entries = {}
            self.blocks_loaded = False

    def _load_packets(self, path: str) -> None:
        if not os.path.isfile(path):
            return
        try:
            with open(path, "r", encoding="utf-8") as fh:
                data = json.load(fh)
            if not isinstance(data, dict):
                return
            pmap: dict[tuple[str, str], dict[str, int]] = {}
            cb_names: dict[int, str] = {}
            for phase, dirs in data.items():
                if not isinstance(dirs, dict):
                    continue
                for direction, entries in dirs.items():
                    if not isinstance(entries, dict):
                        continue
                    sub: dict[str, int] = {}
                    for name, info in entries.items():
                        if isinstance(info, dict) and isinstance(info.get("protocol_id"), int):
                            pid = int(info["protocol_id"])
                            sub[str(name)] = pid
                            if phase == "play" and direction == "clientbound":
                                cb_names[pid] = str(name)
                    pmap[(str(phase), str(direction))] = sub
            self.packet_ids = pmap
            self.cb_play_names = cb_names
            self.packets_loaded = ("play", "clientbound") in pmap and bool(pmap[("play", "clientbound")])
        except Exception:
            self.packet_ids = {}
            self.cb_play_names = {}
            self.packets_loaded = False

    def _load_extra_registries(self, path: str) -> None:
        if not os.path.isfile(path):
            return
        try:
            with open(path, "r", encoding="utf-8") as fh:
                data = json.load(fh)
            for reg_key, target in (
                ("minecraft:menu", self.menu_names),
                ("minecraft:block_entity_type", self.be_names),
            ):
                entries = data.get(reg_key, {}).get("entries", {})
                if isinstance(entries, dict):
                    for name, info in entries.items():
                        if isinstance(info, dict) and isinstance(info.get("protocol_id"), int):
                            target[info["protocol_id"]] = name
        except Exception:
            pass

    def packet_id(self, phase: str, direction: str, name: str, fallback: Optional[int] = None) -> int:
        if self.packets_loaded:
            table = self.packet_ids.get((phase, direction), {})
            if name in table:
                return table[name]
            raise E2EError(f"packets.json missing {phase}/{direction}/{name}")
        if fallback is not None:
            return fallback
        raise E2EError(f"packets.json not loaded; cannot resolve {phase}/{direction}/{name}")

    def play_cb_id(self, name: str, fallback: Optional[int] = None) -> int:
        return self.packet_id("play", "clientbound", name, fallback)

    def cfg_cb_id(self, name: str, fallback: Optional[int] = None) -> int:
        return self.packet_id("configuration", "clientbound", name, fallback)

    def play_sb_id(self, name: str, fallback: Optional[int] = None) -> int:
        return self.packet_id("play", "serverbound", name, fallback)

    def play_cb_name(self, pkt_id: int) -> str:
        if pkt_id in self.cb_play_names:
            return self.cb_play_names[pkt_id]
        return PACKET_NAMES.get(pkt_id, f"pkt#{pkt_id}")

    def block_name_for_state(self, state_id: int) -> str:
        if 0 <= state_id < len(self.state_to_block) and self.state_to_block[state_id]:
            return self.state_to_block[state_id]
        return f"state#{state_id}"

    def state_props(self, state_id: int) -> dict[str, str]:
        if 0 <= state_id < len(self.state_props_map):
            return dict(self.state_props_map[state_id])
        return {}

    def block_state_spec(self, state_id: int) -> str:
        bname = self.block_name_for_state(state_id)
        props = self.state_props(state_id)
        if not props:
            return bname
        pstr = ",".join(f"{k}={props[k]}" for k in sorted(props.keys()))
        return f"{bname}[{pstr}]"

    def resolve_block_state_ids(self, name: str, props: Optional[dict[str, str]] = None) -> list[int]:
        entry = self.block_entries.get(name)
        if entry is None:
            return []
        want = {str(k): str(v) for k, v in (props or {}).items()}
        out: list[int] = []
        for sid in range(entry["state_min"], entry["state_max"] + 1):
            sp = self.state_props_map[sid] if 0 <= sid < len(self.state_props_map) else {}
            if all(sp.get(k) == v for k, v in want.items()):
                out.append(sid)
        return out

    def menu_name(self, menu_id: int) -> str:
        return self.menu_names.get(menu_id, f"menu#{menu_id}")

    def be_name(self, be_id: int) -> str:
        return self.be_names.get(be_id, f"block_entity#{be_id}")

    def item_name(self, item_id: int) -> str:
        return self.base.item_name(item_id)

    def item_id(self, name: str) -> Optional[int]:
        return self.base.item_ids.get(name)

    def entity_name(self, entity_type_id: int) -> str:
        return self.base.entity_name(entity_type_id)

    def entity_type_id(self, name: str) -> Optional[int]:
        return self.entity_ids.get(name)

    def effect_name(self, effect_id: int) -> str:
        return self.base.effect_name(effect_id)

    def attr_name(self, attr_id: int) -> str:
        return self.base.attr_name(attr_id)


def audit_protocol_779_constants(sreg: SmartRegistry) -> dict[str, Any]:
    """Verify harness packet constants against vanilla-data/data/packets.json (protocol 779)."""
    if not sreg.packets_loaded:
        return {"loaded": False, "ok": False, "mismatches": [{"error": "packets.json not loaded"}]}
    checks = [
        ("configuration", "clientbound", "minecraft:commands", CONFIG_CB_COMMANDS),
        ("play", "clientbound", "minecraft:add_entity", wpd.PLAY_CB_ADD_ENTITY),
        ("play", "clientbound", "minecraft:add_entity_motion", PLAY_CB_ADD_ENTITY_MOTION),
        ("play", "clientbound", "minecraft:block_changed_ack", wpd.PLAY_CB_BLOCK_CHANGED_ACK),
        ("play", "clientbound", "minecraft:block_entity_data", PLAY_CB_BLOCK_ENTITY_DATA),
        ("play", "clientbound", "minecraft:block_event", PLAY_CB_BLOCK_EVENT),
        ("play", "clientbound", "minecraft:block_update", wpd.PLAY_CB_BLOCK_UPDATE),
        ("play", "clientbound", "minecraft:commands", PLAY_CB_COMMANDS),
        ("play", "clientbound", "minecraft:container_set_slot", wpd.PLAY_CB_CONTAINER_SET_SLOT),
        ("play", "clientbound", "minecraft:disguised_chat", PLAY_CB_DISGUISED_CHAT),
        ("play", "clientbound", "minecraft:entity_position_sync", wpd.PLAY_CB_ENTITY_POSITION_SYNC),
        ("play", "clientbound", "minecraft:level_chunk_with_light", wpd.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT),
        ("play", "clientbound", "minecraft:merchant_offers", PLAY_CB_MERCHANT_OFFERS),
        ("play", "clientbound", "minecraft:move_entity_pos", wpd.PLAY_CB_MOVE_ENTITY_POS),
        ("play", "clientbound", "minecraft:move_entity_pos_rot", wpd.PLAY_CB_MOVE_ENTITY_POS_ROT),
        ("play", "clientbound", "minecraft:player_info_remove", wpd.PLAY_CB_PLAYER_INFO_REMOVE),
        ("play", "clientbound", "minecraft:player_info_update", wpd.PLAY_CB_PLAYER_INFO_UPDATE),
        ("play", "clientbound", "minecraft:player_position", wpd.PLAY_CB_PLAYER_POSITION),
        ("play", "clientbound", "minecraft:remove_entities", wpd.PLAY_CB_REMOVE_ENTITIES),
        ("play", "clientbound", "minecraft:section_blocks_update", PLAY_CB_SECTION_BLOCKS_UPDATE),
        ("play", "clientbound", "minecraft:set_equipment", wpd.PLAY_CB_SET_EQUIPMENT),
        ("play", "clientbound", "minecraft:set_player_inventory", wpd.PLAY_CB_SET_PLAYER_INVENTORY),
        ("play", "clientbound", "minecraft:system_chat", wpd.PLAY_CB_SYSTEM_CHAT),
        ("play", "clientbound", "minecraft:teleport_entity", wpd.PLAY_CB_TELEPORT_ENTITY),
    ]
    mismatches: list[dict[str, Any]] = []
    for phase, direction, name, const_val in checks:
        table = sreg.packet_ids.get((phase, direction), {})
        reg_val = table.get(name)
        if reg_val != const_val:
            mismatches.append({
                "phase": phase,
                "direction": direction,
                "name": name,
                "harness_id": const_val,
                "registry_id": reg_val,
            })
    key_t7 = {
        "minecraft:block_event": sreg.packet_ids.get(("play", "clientbound"), {}).get("minecraft:block_event"),
        "minecraft:block_update": sreg.packet_ids.get(("play", "clientbound"), {}).get("minecraft:block_update"),
        "minecraft:section_blocks_update": sreg.packet_ids.get(("play", "clientbound"), {}).get("minecraft:section_blocks_update"),
        "minecraft:set_equipment": sreg.packet_ids.get(("play", "clientbound"), {}).get("minecraft:set_equipment"),
    }
    return {
        "loaded": True,
        "protocol": PROTOCOL_779,
        "checked": len(checks),
        "ok": len(mismatches) == 0,
        "mismatches": mismatches,
        "key_t7_ids": key_t7,
    }


# ---------------------------------------------------------------------------
# Extra protocol-779 S2C packet decoders (stdlib-only)
# ---------------------------------------------------------------------------


def _sign_extend(val: int, bits: int) -> int:
    sign = 1 << (bits - 1)
    return (val & ((1 << bits) - 1)) - ((val & sign) << 1)


def parse_section_blocks_update(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    packed_sec = r.read_i64_be()
    # SectionPos.asLong: x (22 bits) << 42 | z (22 bits) << 20 | y (20 bits)
    sx = _sign_extend(packed_sec >> 42, 22)
    sz = _sign_extend((packed_sec >> 20) & 0x3FFFFF, 22)
    sy = _sign_extend(packed_sec & 0xFFFFF, 20)
    count = r.read_varint()
    if count < 0 or count > 4096:
        raise DecodeError(f"SectionBlocksUpdate: bad count {count}")
    changes: list[dict[str, int]] = []
    for _ in range(count):
        raw = r.read_varlong()
        if raw < 0:
            raise DecodeError(f"SectionBlocksUpdate: negative block entry {raw}")
        state = raw >> 12
        rel = raw & 0xFFF
        lx = (rel >> 8) & 0xF
        lz = (rel >> 4) & 0xF
        ly = rel & 0xF
        changes.append({
            "x": sx * 16 + lx,
            "y": sy * 16 + ly,
            "z": sz * 16 + lz,
            "state": state,
        })
    wpd._finish(r, "SectionBlocksUpdate")
    return {"section": (sx, sy, sz), "changes": changes}


def parse_section_blocks_update_strict(payload: bytes) -> dict[str, Any]:
    upd = parse_section_blocks_update(payload)
    if not upd["changes"]:
        raise DecodeError("SectionBlocksUpdate: empty change list")
    seen: set[tuple[int, int, int]] = set()
    for ch in upd["changes"]:
        pos = (int(ch["x"]), int(ch["y"]), int(ch["z"]))
        if pos in seen:
            raise DecodeError(f"SectionBlocksUpdate: duplicate cell {pos}")
        seen.add(pos)
    return upd


def parse_set_equipment_strict(payload: bytes, reg: wpd.VanillaRegistry) -> dict[str, Any]:
    r = PacketReader(payload)
    entity_id = r.read_varint()
    entries: list[dict[str, Any]] = []
    seen_slots: set[int] = set()
    while True:
        b = r.read_u8()
        slot = b & 0x7F
        if slot > 7:
            raise DecodeError(f"SetEquipment: bad slot {slot}")
        if slot in seen_slots:
            raise DecodeError(f"SetEquipment: duplicate slot {slot} in single packet")
        seen_slots.add(slot)
        stack = wpd.read_slot(r, reg)
        if stack.is_empty():
            entries.append({
                "slot": slot,
                "slot_name": EQUIP_SLOT_NAMES.get(slot, f"slot#{slot}"),
                "item_id": 0,
                "item": "minecraft:air",
                "count": 0,
                "has_patch": False,
            })
        else:
            entries.append({
                "slot": slot,
                "slot_name": EQUIP_SLOT_NAMES.get(slot, f"slot#{slot}"),
                "item_id": int(stack.item_id),
                "item": reg.item_name(int(stack.item_id)),
                "count": int(stack.count),
                "has_patch": bool(stack.has_patch()),
            })
        if (b & 0x80) == 0:
            break
    wpd._finish(r, "SetEquipment")
    return {"entity_id": entity_id, "entries": entries}


def _apply_vec_delta_step(
    cur: tuple[float, float, float],
    dxa: int,
    dya: int,
    dza: int,
) -> tuple[float, float, float]:
    out: list[float] = []
    for base, delta in zip(cur, (dxa, dya, dza)):
        if delta != 0:
            # Matches Java Math.round(x) = floor(x + 0.5) for VecDeltaCodec quantization.
            out.append((math.floor(base * 4096.0 + 0.5) + delta) / 4096.0)
        else:
            out.append(base)
    return (out[0], out[1], out[2])


def parse_move_entity_delta_strict(payload: bytes, has_rot: bool) -> dict[str, Any]:
    r = PacketReader(payload)
    eid = r.read_varint()
    props = r.read_varint()
    if props < 0:
        raise DecodeError(f"MoveEntity: negative properties {props}")
    on_ground = (props & 1) != 0
    step_count = (props & 0xFFFFFFFF) >> 1
    steps: list[tuple[int, int, int]] = []
    start_immediate: Optional[bool] = None
    if step_count == 0:
        steps.append((r.read_i16_be(), r.read_i16_be(), r.read_i16_be()))
    elif step_count <= 64:
        start_immediate = r.read_bool()
        for _ in range(step_count):
            r.read_varint()  # tick offset
            steps.append((r.read_i16_be(), r.read_i16_be(), r.read_i16_be()))
    else:
        raise DecodeError(f"MoveEntity: bad step count {step_count}")
    y_rot = r.read_u8() if has_rot else None
    x_rot = r.read_u8() if has_rot else None
    wpd._finish(r, "MoveEntityPosRot" if has_rot else "MoveEntityPos")
    return {
        "id": eid,
        "on_ground": on_ground,
        "step_count": step_count,
        "start_immediate": start_immediate,
        "steps": steps,
        "y_rot": y_rot,
        "x_rot": x_rot,
    }


def parse_block_event(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    pos = r.read_position()
    b0 = r.read_u8()
    b1 = r.read_u8()
    block_id = r.read_varint()
    wpd._finish(r, "BlockEvent")
    return {"x": pos[0], "y": pos[1], "z": pos[2], "b0": b0, "b1": b1, "block_id": block_id}


def parse_block_entity_data(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    pos = r.read_position()
    be_type = r.read_varint()
    tag = r.read_nbt_network_tag()
    wpd._finish(r, "BlockEntityData")
    return {"x": pos[0], "y": pos[1], "z": pos[2], "entity_type": be_type, "tag": tag}


def _read_exact_predicate(r: PacketReader, reg: wpd.VanillaRegistry) -> list[int]:
    count = r.read_varint()
    if count < 0 or count > 65536:
        raise DecodeError(f"DataComponentExactPredicate: bad count {count}")
    ids: list[int] = []
    for _ in range(count):
        cid = r.read_varint()
        ids.append(cid)
        wpd._skip_component_value(r, reg.component_name(cid), reg)
    return ids


def _read_item_cost(r: PacketReader, reg: wpd.VanillaRegistry) -> dict[str, Any]:
    item_id = r.read_varint()
    count = r.read_varint()
    comp_ids = _read_exact_predicate(r, reg)
    return {
        "item": reg.item_name(item_id),
        "count": count,
        "component_ids": sorted(comp_ids),
    }


def parse_merchant_offers(payload: bytes, reg: wpd.VanillaRegistry) -> dict[str, Any]:
    r = PacketReader(payload)
    container_id = r.read_varint()
    offer_count = r.read_varint()
    if offer_count < 0 or offer_count > 1024:
        raise DecodeError(f"MerchantOffers: bad count {offer_count}")
    offers: list[dict[str, Any]] = []
    for _ in range(offer_count):
        cost_a = _read_item_cost(r, reg)
        result = wpd.read_slot(r, reg)
        cost_b = _read_item_cost(r, reg) if r.read_bool() else None
        out_of_stock = r.read_u8() != 0
        uses = r.read_i32_be()
        max_uses = r.read_i32_be()
        xp = r.read_i32_be()
        special_price_diff = r.read_i32_be()
        price_multiplier = r.read_f32_be()
        demand = r.read_i32_be()
        offers.append({
            "cost_a": cost_a,
            "cost_b": cost_b,
            "result": _stack_summary(result, reg),
            "out_of_stock": out_of_stock,
            "uses": uses,
            "max_uses": max_uses,
            "xp": xp,
            "special_price_diff": special_price_diff,
            "price_multiplier": price_multiplier,
            "demand": demand,
        })
    villager_level = r.read_varint()
    villager_xp = r.read_varint()
    show_progress = r.read_bool()
    can_restock = r.read_bool()
    wpd._finish(r, "MerchantOffers")
    return {
        "container_id": container_id,
        "offers": offers,
        "villager_level": villager_level,
        "villager_xp": villager_xp,
        "show_progress": show_progress,
        "can_restock": can_restock,
    }


def _skip_command_arg_properties(parser_id: int, r: PacketReader) -> None:
    # MC 26.4.1 minecraft:command_argument_type registry ids (0..=62).
    if parser_id in (11,):  # double
        flags = r.read_u8()
        if flags & 1:
            r.read_f64_be()
        if flags & 2:
            r.read_f64_be()
    elif parser_id in (12,):  # entity
        r.read_u8()
    elif parser_id in (15,):  # float
        flags = r.read_u8()
        if flags & 1:
            r.read_f32_be()
        if flags & 2:
            r.read_f32_be()
    elif parser_id in (24, 58):  # integer, time
        flags = r.read_u8()
        if flags & 1:
            r.read_i32_be()
        if flags & 2:
            r.read_i32_be()
    elif parser_id in (29,):  # long
        flags = r.read_u8()
        if flags & 1:
            r.read_i64_be()
        if flags & 2:
            r.read_i64_be()
    elif parser_id in (7, 8, 30, 31, 32, 50):  # context_key_set varint
        r.read_varint()
    elif parser_id == 41:  # pattern: str + opt text
        r.read_str(32767)
        if r.read_bool():
            r.read_nbt_network_tag()
    elif parser_id in (43, 45, 46):  # resource / resource_or_tag / resource_selector
        r.read_str(32767)
    elif parser_id == 48:  # score_holder flags
        r.read_u8()
    elif parser_id in (60, 61):  # vec2 / vec3 center-corrected bool
        r.read_bool()
    elif parser_id in (
        0, 1, 2, 3, 4, 5, 6, 9, 10, 13, 14, 16, 17, 18, 19, 20, 21, 22, 23,
        25, 26, 27, 28, 33, 34, 35, 36, 37, 38, 39, 40, 42, 44, 47, 49, 51,
        52, 53, 54, 55, 56, 57, 59, 62,
    ):
        return
    else:
        raise DecodeError(f"Commands: unknown command_argument_type id {parser_id}")


def parse_commands(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    count = r.read_varint()
    if count < 0 or count > 65536:
        raise DecodeError(f"Commands: bad node count {count}")
    nodes: list[dict[str, Any]] = []
    for _ in range(count):
        flags = r.read_u8()
        ntype = flags & 0x03
        executable = (flags & 0x04) != 0
        has_redirect = (flags & 0x08) != 0
        has_suggestions = (flags & 0x10) != 0
        restricted = (flags & 0x20) != 0
        clen = r.read_varint()
        if clen < 0 or clen > 65536:
            raise DecodeError(f"Commands: bad children count {clen}")
        children = [r.read_varint() for _ in range(clen)]
        redirect = r.read_varint() if has_redirect else None
        node: dict[str, Any] = {
            "type": ntype,
            "executable": executable,
            "restricted": restricted,
            "children": children,
            "redirect": redirect,
        }
        if ntype == 0:
            node["kind"] = "root"
        elif ntype == 1:
            node["kind"] = "literal"
            node["name"] = r.read_str(32767)
        elif ntype == 2:
            node["kind"] = "argument"
            node["name"] = r.read_str(32767)
            pid = r.read_varint()
            node["parser_id"] = pid
            _skip_command_arg_properties(pid, r)
            if has_suggestions:
                sid = r.read_varint()
                node["suggestion_id"] = sid
                if sid == 4:  # minecraft:literal
                    scount = r.read_varint()
                    if scount < 0 or scount > 65536:
                        raise DecodeError(f"Commands: bad literal suggestion count {scount}")
                    for _ in range(scount):
                        r.read_str(32767)
        else:
            raise DecodeError(f"Commands: invalid node type {ntype}")
        nodes.append(node)
    root_index = r.read_varint()
    wpd._finish(r, "Commands")
    root_cmds: list[str] = []
    if 0 <= root_index < len(nodes):
        for ci in nodes[root_index]["children"]:
            if 0 <= ci < len(nodes) and nodes[ci]["kind"] == "literal":
                root_cmds.append(nodes[ci]["name"])
    return {
        "node_count": len(nodes),
        "root_index": root_index,
        "executable_count": sum(1 for n in nodes if n["executable"]),
        "root_commands": sorted(root_cmds),
        "nodes": nodes,
    }


def parse_disguised_chat(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    msg = wpd.text_component_plain(r.read_nbt_network_tag())
    return {"message": msg}


def _stack_summary(stack: Optional[wpd.WireItemStack], reg: wpd.VanillaRegistry) -> dict[str, Any]:
    if stack is None or stack.is_empty():
        return {"item": "minecraft:air", "count": 0, "has_patch": False}
    return {
        "item": reg.item_name(stack.item_id),
        "count": int(stack.count),
        "has_patch": bool(stack.has_patch()),
    }


# ---------------------------------------------------------------------------
# Semantic normalization & comparison helpers (offline-testable)
# ---------------------------------------------------------------------------


def normalize_value(val: Any, tol: float = DEFAULT_FLOAT_TOL) -> Any:
    """Recursively convert values into JSON-safe canonical forms."""
    if isinstance(val, bool) or val is None or isinstance(val, int):
        return val
    if isinstance(val, float):
        if math.isnan(val):
            return "NaN"
        if math.isinf(val):
            return "Inf" if val > 0 else "-Inf"
        if abs(val) < tol:
            return 0.0
        return round(val, 6)
    if isinstance(val, str):
        return val
    if isinstance(val, bytes):
        return val.hex()
    if isinstance(val, (tuple, list)):
        return [normalize_value(x, tol) for x in val]
    if isinstance(val, set):
        return sorted(normalize_value(x, tol) for x in val)
    if isinstance(val, dict):
        out: dict[str, Any] = {}
        for k in sorted(val.keys(), key=str):
            out[str(k)] = normalize_value(val[k], tol)
        return out
    if hasattr(val, "item_id") and hasattr(val, "count"):
        return {"item_id": int(val.item_id), "count": int(val.count)}
    return repr(val)


def values_equal(a: Any, b: Any, tol: float = DEFAULT_FLOAT_TOL) -> bool:
    """Semantic equality with float tolerance and int/float neutrality only when same numeric kind."""
    if isinstance(a, bool) or isinstance(b, bool):
        return isinstance(a, bool) and isinstance(b, bool) and a == b
    if isinstance(a, float) or isinstance(b, float):
        if not isinstance(a, (int, float)) or not isinstance(b, (int, float)):
            return False
        fa, fb = float(a), float(b)
        if math.isnan(fa) and math.isnan(fb):
            return True
        if math.isinf(fa) or math.isinf(fb):
            return fa == fb
        return abs(fa - fb) <= tol * max(1.0, abs(fa), abs(fb))
    if isinstance(a, (list, tuple)) and isinstance(b, (list, tuple)):
        if len(a) != len(b):
            return False
        return all(values_equal(x, y, tol) for x, y in zip(a, b))
    if isinstance(a, dict) and isinstance(b, dict):
        if set(a.keys()) != set(b.keys()):
            return False
        return all(values_equal(a[k], b[k], tol) for k in a.keys())
    return a == b


def diff_dicts(
    path: str,
    vanilla: Any,
    xbeichen: Any,
    tol: float = DEFAULT_FLOAT_TOL,
    limit: int = 30,
) -> list[dict[str, Any]]:
    """Structured recursive diff returning concrete mismatches."""
    diffs: list[dict[str, Any]] = []

    def walk(p: str, a: Any, b: Any) -> None:
        if len(diffs) >= limit:
            return
        if isinstance(a, dict) and isinstance(b, dict):
            ak = set(a.keys())
            bk = set(b.keys())
            for k in sorted(ak - bk, key=str):
                if len(diffs) >= limit:
                    return
                diffs.append({"path": f"{p}.{k}" if p else str(k), "kind": "missing_in_xbeichen", "vanilla": normalize_value(a[k], tol)})
            for k in sorted(bk - ak, key=str):
                if len(diffs) >= limit:
                    return
                diffs.append({"path": f"{p}.{k}" if p else str(k), "kind": "extra_in_xbeichen", "xbeichen": normalize_value(b[k], tol)})
            for k in sorted(ak & bk, key=str):
                walk(f"{p}.{k}" if p else str(k), a[k], b[k])
            return
        if isinstance(a, (list, tuple)) and isinstance(b, (list, tuple)):
            if len(a) != len(b):
                diffs.append({"path": p, "kind": "length_mismatch", "vanilla": len(a), "xbeichen": len(b),
                              "vanilla_sample": normalize_value(a[:6], tol), "xbeichen_sample": normalize_value(b[:6], tol)})
                for i in range(min(len(a), len(b))):
                    walk(f"{p}[{i}]", a[i], b[i])
                return
            for i, (x, y) in enumerate(zip(a, b)):
                walk(f"{p}[{i}]", x, y)
            return
        if not values_equal(a, b, tol):
            diffs.append({"path": p, "kind": "value_mismatch",
                          "vanilla": normalize_value(a, tol),
                          "xbeichen": normalize_value(b, tol)})

    walk(path, vanilla, xbeichen)
    return diffs


def remap_entity_id(raw_id: int, player_id: int, eid_map: dict[int, str]) -> str:
    if raw_id == player_id:
        return "player"
    return eid_map.get(raw_id, f"other#{raw_id}")


def command_subtree_summary(cmd_tree: Optional[dict[str, Any]], root_name: str) -> Optional[dict[str, Any]]:
    if not cmd_tree or "nodes" not in cmd_tree:
        return None
    nodes = cmd_tree["nodes"]
    root_idx = cmd_tree["root_index"]
    if not (0 <= root_idx < len(nodes)):
        return None
    start = None
    for ci in nodes[root_idx]["children"]:
        if 0 <= ci < len(nodes) and nodes[ci]["kind"] == "literal" and nodes[ci]["name"] == root_name:
            start = ci
            break
    if start is None:
        return None
    seen: set[int] = set()
    stack = [start]
    literals: set[str] = set()
    args: set[str] = set()
    exec_count = 0
    while stack:
        idx = stack.pop()
        if idx in seen or not (0 <= idx < len(nodes)):
            continue
        seen.add(idx)
        n = nodes[idx]
        if n["executable"]:
            exec_count += 1
        if n["kind"] == "literal":
            literals.add(n["name"])
        elif n["kind"] == "argument":
            args.add(f"{n['name']}:p{n['parser_id']}")
        for ci in n["children"]:
            if ci not in seen:
                stack.append(ci)
    return {
        "node_count": len(seen),
        "executable": exec_count,
        "literals": sorted(literals),
        "args": sorted(args),
    }


def _meta_value_norm(entry: Any, reg: wpd.VanillaRegistry) -> Any:
    if isinstance(entry, dict) and "serializer" in entry and "value" in entry:
        ser = int(entry["serializer"])
        val = entry["value"]
        if isinstance(val, wpd.WireItemStack):
            val = _stack_summary(val, reg)
        return {"ser": ser, "val": normalize_value(val)}
    if isinstance(entry, wpd.WireItemStack):
        return _stack_summary(entry, reg)
    return normalize_value(entry)


def normalize_meta_map(
    raw_meta: dict[int, Any],
    raw_ser: dict[int, int],
    reg: wpd.VanillaRegistry,
) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for idx in sorted(raw_meta.keys()):
        ser = raw_ser.get(idx, -1)
        val = raw_meta[idx]
        if isinstance(val, wpd.WireItemStack):
            nval: Any = _stack_summary(val, reg)
        elif isinstance(val, dict) and "item_id" in val and "count" in val:
            nval = {"item": reg.item_name(int(val["item_id"])), "count": int(val["count"])}
        else:
            nval = normalize_value(val)
        out[str(idx)] = {"ser": int(ser), "val": nval}
    return out


# ---------------------------------------------------------------------------
# SmartWireClient: WireParityClient + ordered packet capture & extra codecs
# ---------------------------------------------------------------------------


class SmartWireClient(wpd.WireParityClient):
    def __init__(self, host: str, port: int, name: str, sreg: SmartRegistry, timeout: float = 10.0):
        super().__init__(host, port, name, protocol=PROTOCOL_779, timeout=timeout)
        self.sreg = sreg
        self.reg = sreg.base
        self.packet_log: list[dict[str, Any]] = []
        self.commands_tree: Optional[dict[str, Any]] = None
        self.config_commands_tree: Optional[dict[str, Any]] = None
        self.extra_decode_errors: list[dict[str, Any]] = []
        self.record_enabled: bool = True
        # Registry-resolved protocol 779 packet IDs (falls back only when packets.json absent).
        self.pkt_cfg_commands = sreg.cfg_cb_id("minecraft:commands", CONFIG_CB_COMMANDS)
        self.pkt_play_commands = sreg.play_cb_id("minecraft:commands", PLAY_CB_COMMANDS)
        self.pkt_play_block_update = sreg.play_cb_id("minecraft:block_update", wpd.PLAY_CB_BLOCK_UPDATE)
        self.pkt_play_section_blocks_update = sreg.play_cb_id(
            "minecraft:section_blocks_update", PLAY_CB_SECTION_BLOCKS_UPDATE
        )
        self.pkt_play_block_event = sreg.play_cb_id("minecraft:block_event", PLAY_CB_BLOCK_EVENT)
        self.pkt_play_block_entity_data = sreg.play_cb_id(
            "minecraft:block_entity_data", PLAY_CB_BLOCK_ENTITY_DATA
        )
        self.pkt_play_merchant_offers = sreg.play_cb_id("minecraft:merchant_offers", PLAY_CB_MERCHANT_OFFERS)
        self.pkt_play_disguised_chat = sreg.play_cb_id("minecraft:disguised_chat", PLAY_CB_DISGUISED_CHAT)
        self.pkt_play_set_equipment = sreg.play_cb_id("minecraft:set_equipment", wpd.PLAY_CB_SET_EQUIPMENT)
        self.pkt_play_add_entity = sreg.play_cb_id("minecraft:add_entity", wpd.PLAY_CB_ADD_ENTITY)
        self.pkt_play_remove_entities = sreg.play_cb_id("minecraft:remove_entities", wpd.PLAY_CB_REMOVE_ENTITIES)
        self.pkt_play_move_entity_pos = sreg.play_cb_id("minecraft:move_entity_pos", wpd.PLAY_CB_MOVE_ENTITY_POS)
        self.pkt_play_move_entity_pos_rot = sreg.play_cb_id(
            "minecraft:move_entity_pos_rot", wpd.PLAY_CB_MOVE_ENTITY_POS_ROT
        )
        self.pkt_play_entity_position_sync = sreg.play_cb_id(
            "minecraft:entity_position_sync", wpd.PLAY_CB_ENTITY_POSITION_SYNC
        )
        self.pkt_play_teleport_entity = sreg.play_cb_id("minecraft:teleport_entity", wpd.PLAY_CB_TELEPORT_ENTITY)
        self.pkt_play_player_info_update = sreg.play_cb_id(
            "minecraft:player_info_update", wpd.PLAY_CB_PLAYER_INFO_UPDATE
        )
        self.pkt_play_player_info_remove = sreg.play_cb_id(
            "minecraft:player_info_remove", wpd.PLAY_CB_PLAYER_INFO_REMOVE
        )
        self.pkt_play_set_player_inventory = sreg.play_cb_id(
            "minecraft:set_player_inventory", wpd.PLAY_CB_SET_PLAYER_INVENTORY
        )
        self.pkt_play_container_set_slot = sreg.play_cb_id(
            "minecraft:container_set_slot", wpd.PLAY_CB_CONTAINER_SET_SLOT
        )
        self.pkt_play_level_chunk_with_light = sreg.play_cb_id(
            "minecraft:level_chunk_with_light", wpd.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT
        )
        self.pkt_play_block_changed_ack = sreg.play_cb_id(
            "minecraft:block_changed_ack", wpd.PLAY_CB_BLOCK_CHANGED_ACK
        )
        # Opt-in uncapped T7 observer state (disabled during the 10 baseline scenarios).
        self.t7_capture_enabled: bool = False
        self.t7_events: list[dict[str, Any]] = []
        self.t7_event_total: int = 0
        self.t7_decode_errors: list[dict[str, Any]] = []
        self.t7_tracked_entities: dict[int, dict[str, Any]] = {}
        self.t7_player_info: dict[str, dict[str, Any]] = {}
        self.t7_peer_local_offhand_clobbers: list[dict[str, Any]] = []

    def enable_t7_capture(self) -> None:
        self.t7_events = []
        self.t7_event_total = 0
        self.t7_decode_errors = []
        self.t7_tracked_entities = {}
        self.t7_player_info = {}
        self.t7_peer_local_offhand_clobbers = []
        self.t7_capture_enabled = True

    def disable_t7_capture(self) -> None:
        self.t7_capture_enabled = False

    def t7_mark(self) -> int:
        return len(self.t7_events)

    def t7_events_since(self, mark: int, names: Optional[set[str]] = None) -> list[dict[str, Any]]:
        evs = self.t7_events[mark:]
        if names is None:
            return evs
        return [e for e in evs if e["name"] in names]

    def _t7_append(self, pkt_id: int, name: str, data: Any) -> None:
        seq = self.t7_event_total
        self.t7_event_total += 1
        self.t7_events.append({
            "seq": seq,
            "packet_id": pkt_id,
            "packet_name": self.sreg.play_cb_name(pkt_id),
            "name": name,
            "data": data,
        })

    def _t7_rec_err(self, pkt_id: int, exc: Exception) -> None:
        self.t7_decode_errors.append({
            "packet_id": pkt_id,
            "packet_name": self.sreg.play_cb_name(pkt_id),
            "error": f"{type(exc).__name__}: {exc}",
        })

    def _record_t7_packet(self, pkt_id: int, payload: bytes) -> None:
        try:
            if pkt_id == self.pkt_play_player_info_update:
                upd = wpd.parse_player_info_update(payload)
                norm_entries: list[dict[str, Any]] = []
                for entry in upd["entries"]:
                    ustr = str(entry["uuid"])
                    cur = self.t7_player_info.setdefault(ustr, {})
                    if entry["name"]:
                        cur["name"] = entry["name"]
                    if entry["game_mode"] is not None:
                        cur["game_mode"] = entry["game_mode"]
                    if entry["listed"] is not None:
                        cur["listed"] = entry["listed"]
                    norm_entries.append({
                        "uuid": ustr,
                        "name": entry["name"],
                        "game_mode": entry["game_mode"],
                        "listed": entry["listed"],
                    })
                self._t7_append(pkt_id, "PlayerInfoUpdate", {"mask": upd["mask"], "entries": norm_entries})
            elif pkt_id == self.pkt_play_player_info_remove:
                ids = [str(u) for u in wpd.parse_player_info_remove(payload)]
                for ustr in ids:
                    self.t7_player_info.pop(ustr, None)
                self._t7_append(pkt_id, "PlayerInfoRemove", {"uuids": ids})
            elif pkt_id == self.pkt_play_add_entity:
                ent = wpd.parse_add_entity(payload)
                eid = int(ent["id"])
                ustr = str(ent["uuid"])
                etype = int(ent["entity_type"])
                etype_name = self.sreg.entity_name(etype)
                pos = (float(ent["x"]), float(ent["y"]), float(ent["z"]))
                prev = self.t7_tracked_entities.get(eid)
                add_count = (int(prev["add_count"]) + 1) if prev else 1
                self.t7_tracked_entities[eid] = {
                    "id": eid,
                    "uuid": ustr,
                    "entity_type": etype,
                    "entity_type_name": etype_name,
                    "pos": pos,
                    "on_ground": None,
                    "add_count": add_count,
                    "move_count": int(prev["move_count"]) if prev else 0,
                    "equipment": dict(prev["equipment"]) if prev else {},
                }
                self._t7_append(pkt_id, "AddEntity", {
                    "id": eid,
                    "uuid": ustr,
                    "entity_type": etype,
                    "entity_type_name": etype_name,
                    "pos": list(pos),
                })
            elif pkt_id == self.pkt_play_remove_entities:
                ids = wpd.parse_remove_entities(payload)
                for eid in ids:
                    self.t7_tracked_entities.pop(eid, None)
                self._t7_append(pkt_id, "RemoveEntities", {"ids": ids})
            elif pkt_id in (self.pkt_play_move_entity_pos, self.pkt_play_move_entity_pos_rot):
                has_rot = pkt_id == self.pkt_play_move_entity_pos_rot
                mv = parse_move_entity_delta_strict(payload, has_rot)
                eid = int(mv["id"])
                ent = self.t7_tracked_entities.get(eid)
                pos_before = ent["pos"] if ent is not None else None
                pos_after = pos_before
                if ent is not None:
                    cur = ent["pos"]
                    for xa, ya, za in mv["steps"]:
                        cur = _apply_vec_delta_step(cur, xa, ya, za)
                    ent["pos"] = cur
                    ent["on_ground"] = mv["on_ground"]
                    ent["move_count"] += 1
                    pos_after = cur
                self._t7_append(pkt_id, "MoveEntityPosRot" if has_rot else "MoveEntityPos", {
                    "id": eid,
                    "step_count": mv["step_count"],
                    "steps": [list(s) for s in mv["steps"]],
                    "pos_before": list(pos_before) if pos_before is not None else None,
                    "pos_after": list(pos_after) if pos_after is not None else None,
                    "on_ground": mv["on_ground"],
                })
            elif pkt_id == self.pkt_play_entity_position_sync:
                sync = wpd.parse_entity_position_sync(payload)
                eid = int(sync["id"])
                pos = (float(sync["x"]), float(sync["y"]), float(sync["z"]))
                ent = self.t7_tracked_entities.get(eid)
                if ent is not None:
                    ent["pos"] = pos
                    ent["on_ground"] = sync["on_ground"]
                    ent["move_count"] += 1
                self._t7_append(pkt_id, "EntityPositionSync", {
                    "id": eid,
                    "pos": list(pos),
                    "on_ground": sync["on_ground"],
                })
            elif pkt_id == self.pkt_play_teleport_entity:
                tp = wpd.parse_teleport_entity(payload)
                eid = int(tp["id"])
                rel = int(tp["relatives"])
                ent = self.t7_tracked_entities.get(eid)
                if ent is not None:
                    bx, by, bz = ent["pos"]
                    nx = (bx + float(tp["x"])) if (rel & 0x01) else float(tp["x"])
                    ny = (by + float(tp["y"])) if (rel & 0x02) else float(tp["y"])
                    nz = (bz + float(tp["z"])) if (rel & 0x04) else float(tp["z"])
                    ent["pos"] = (nx, ny, nz)
                    ent["on_ground"] = tp["on_ground"]
                    ent["move_count"] += 1
                    pos_after: Optional[list[float]] = [nx, ny, nz]
                else:
                    pos_after = [float(tp["x"]), float(tp["y"]), float(tp["z"])]
                self._t7_append(pkt_id, "TeleportEntity", {
                    "id": eid,
                    "pos": pos_after,
                    "relatives": rel,
                    "on_ground": tp["on_ground"],
                })
            elif pkt_id == self.pkt_play_set_equipment:
                upd = parse_set_equipment_strict(payload, self.reg)
                eid = int(upd["entity_id"])
                ent = self.t7_tracked_entities.get(eid)
                if ent is not None:
                    for item_entry in upd["entries"]:
                        ent["equipment"][item_entry["slot_name"]] = dict(item_entry)
                self._t7_append(pkt_id, "SetEquipment", upd)
            elif pkt_id == self.pkt_play_block_update:
                upd = wpd.parse_block_update(payload)
                sid = int(upd["state"])
                self._t7_append(pkt_id, "BlockUpdate", {
                    "kind": "single",
                    "cell_count": 1,
                    "x": int(upd["x"]),
                    "y": int(upd["y"]),
                    "z": int(upd["z"]),
                    "state": sid,
                    "block": self.sreg.block_name_for_state(sid),
                    "state_spec": self.sreg.block_state_spec(sid),
                    "props": self.sreg.state_props(sid),
                })
            elif pkt_id == self.pkt_play_section_blocks_update:
                upd = parse_section_blocks_update_strict(payload)
                changes: list[dict[str, Any]] = []
                for ch in upd["changes"]:
                    sid = int(ch["state"])
                    changes.append({
                        "x": int(ch["x"]),
                        "y": int(ch["y"]),
                        "z": int(ch["z"]),
                        "state": sid,
                        "block": self.sreg.block_name_for_state(sid),
                        "state_spec": self.sreg.block_state_spec(sid),
                        "props": self.sreg.state_props(sid),
                    })
                self._t7_append(pkt_id, "SectionBlocksUpdate", {
                    "kind": "section",
                    "cell_count": len(changes),
                    "section": list(upd["section"]),
                    "changes": changes,
                })
            elif pkt_id == self.pkt_play_block_event:
                upd = parse_block_event(payload)
                self._t7_append(pkt_id, "BlockEvent", upd)
            elif pkt_id == self.pkt_play_block_changed_ack:
                seq_ack = wpd.parse_block_changed_ack(payload)
                self._t7_append(pkt_id, "BlockChangedAck", {"seq": seq_ack})
            elif pkt_id == self.pkt_play_level_chunk_with_light:
                if len(payload) < 8:
                    raise DecodeError(f"LevelChunkWithLight: truncated header ({len(payload)} bytes)")
                cx, cz = struct.unpack_from(">ii", payload, 0)
                self._t7_append(pkt_id, "LevelChunkWithLight", {"cx": cx, "cz": cz})
            elif pkt_id == self.pkt_play_set_player_inventory:
                upd = wpd.parse_set_player_inventory(payload)
                slot = int(upd["slot"])
                info = {"source": "SetPlayerInventory", "slot": slot, "stack": _stack_summary(upd["stack"], self.reg)}
                if slot == 40:
                    self.t7_peer_local_offhand_clobbers.append(info)
                self._t7_append(pkt_id, "SetPlayerInventory", info)
            elif pkt_id == self.pkt_play_container_set_slot:
                upd = wpd.parse_container_set_slot(payload)
                cid = int(upd["container_id"])
                slot = int(upd["slot"])
                info = {
                    "source": "ContainerSetSlot",
                    "container_id": cid,
                    "slot": slot,
                    "stack": _stack_summary(upd["stack"], self.reg),
                }
                if cid == 0 and slot == 45:
                    self.t7_peer_local_offhand_clobbers.append(info)
                self._t7_append(pkt_id, "ContainerSetSlot", info)
        except Exception as exc:
            self._t7_rec_err(pkt_id, exc)

    def mark(self) -> int:
        return len(self.packet_log)

    def events_since(self, mark: int, names: Optional[set[str]] = None) -> list[dict[str, Any]]:
        evs = self.packet_log[mark:]
        if names is None:
            return evs
        return [e for e in evs if e["name"] in names]

    def complete_configuration(self, echo_known_packs: bool = True, timeout: float = 15.0) -> None:
        self.send_client_information(view_distance=5)
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] configuration timed out")
            pkt_id, payload = self.recv_packet(timeout=rem)
            if pkt_id == wpd.CONFIG_CB_DISCONNECT:
                r = PacketReader(payload)
                raise E2EError(f"[{self.name}] ConfigDisconnect: {wpd.text_component_plain(r.read_nbt_network_tag())}")
            if pkt_id == wpd.CONFIG_CB_SELECT_KNOWN_PACKS:
                r = PacketReader(payload)
                n = r.read_varint()
                packs = [(r.read_str(), r.read_str(), r.read_str()) for _ in range(n)]
                self.send_select_known_packs(packs if echo_known_packs else [])
            elif pkt_id == wpd.CONFIG_CB_REGISTRY_DATA:
                self.registry_packets += 1
            elif pkt_id == wpd.CONFIG_CB_UPDATE_TAGS:
                self.saw_update_tags = True
            elif pkt_id == self.pkt_cfg_commands:
                try:
                    self.config_commands_tree = parse_commands(payload)
                except Exception as exc:
                    self.extra_decode_errors.append({"phase": "config", "packet_id": pkt_id, "error": f"{type(exc).__name__}: {exc}"})
            elif pkt_id == wpd.CONFIG_CB_KEEP_ALIVE:
                self.send(wpd.CONFIG_SB_KEEP_ALIVE, payload)
            elif pkt_id == wpd.CONFIG_CB_PING:
                self.send(wpd.CONFIG_SB_PONG, payload)
            elif pkt_id == wpd.CONFIG_CB_FINISH_CONFIGURATION:
                self.send_finish_configuration()
                return

    def _rec(self, pkt_id: int, data: Any) -> None:
        if not self.record_enabled:
            return
        self.packet_log.append({
            "id": pkt_id,
            "name": PACKET_NAMES.get(pkt_id, f"pkt#{pkt_id}"),
            "data": data,
        })

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        if self.t7_capture_enabled:
            self._record_t7_packet(pkt_id, payload)
        # Handle packets not decoded by WireParityClient first, then delegate.
        if pkt_id == self.pkt_play_commands:
            try:
                tree = parse_commands(payload)
                self.commands_tree = tree
                self._rec(pkt_id, {"node_count": tree["node_count"], "root_count": len(tree["root_commands"])})
            except Exception as exc:
                self.extra_decode_errors.append({"phase": "play", "packet_id": pkt_id, "error": f"{type(exc).__name__}: {exc}"})
                self._rec(pkt_id, {"decode_error": f"{type(exc).__name__}: {exc}"})
            return
        if pkt_id == self.pkt_play_section_blocks_update:
            try:
                upd = parse_section_blocks_update(payload)
                self._rec(pkt_id, upd)
            except Exception as exc:
                self.extra_decode_errors.append({"phase": "play", "packet_id": pkt_id, "error": f"{type(exc).__name__}: {exc}"})
            return
        if pkt_id == self.pkt_play_block_entity_data:
            try:
                upd = parse_block_entity_data(payload)
                self._rec(pkt_id, upd)
            except Exception as exc:
                self.extra_decode_errors.append({"phase": "play", "packet_id": pkt_id, "error": f"{type(exc).__name__}: {exc}"})
            return
        if pkt_id == self.pkt_play_block_event:
            try:
                upd = parse_block_event(payload)
                self._rec(pkt_id, upd)
            except Exception as exc:
                self.extra_decode_errors.append({"phase": "play", "packet_id": pkt_id, "error": f"{type(exc).__name__}: {exc}"})
            return
        if pkt_id == self.pkt_play_merchant_offers:
            try:
                upd = parse_merchant_offers(payload, self.reg)
                self._rec(pkt_id, upd)
            except Exception as exc:
                self.extra_decode_errors.append({"phase": "play", "packet_id": pkt_id, "error": f"{type(exc).__name__}: {exc}"})
            return
        if pkt_id == self.pkt_play_disguised_chat:
            try:
                self._rec(pkt_id, parse_disguised_chat(payload))
            except Exception:
                pass
            return

        # Track decoded snapshot for packets handled by superclass
        super().handle_play_packet(pkt_id, payload)
        if not self.record_enabled:
            return
        st = self.play
        if pkt_id == wpd.PLAY_CB_ADD_ENTITY and st.added_entities:
            self._rec(pkt_id, dict(st.added_entities[-1]))
        elif pkt_id == wpd.PLAY_CB_REMOVE_ENTITIES:
            try:
                self._rec(pkt_id, {"ids": wpd.parse_remove_entities(payload)})
            except Exception:
                pass
        elif pkt_id == wpd.PLAY_CB_SET_ENTITY_DATA and st.entity_data_updates:
            self._rec(pkt_id, st.entity_data_updates[-1])
        elif pkt_id == wpd.PLAY_CB_SET_EQUIPMENT and st.equipment_updates:
            self._rec(pkt_id, st.equipment_updates[-1])
        elif pkt_id == wpd.PLAY_CB_SET_ENTITY_MOTION and st.entity_motions:
            self._rec(pkt_id, st.entity_motions[-1])
        elif pkt_id == wpd.PLAY_CB_HURT_ANIMATION and st.hurt_animations:
            self._rec(pkt_id, st.hurt_animations[-1])
        elif pkt_id == wpd.PLAY_CB_DAMAGE_EVENT and st.damage_events:
            self._rec(pkt_id, st.damage_events[-1])
        elif pkt_id == wpd.PLAY_CB_ENTITY_EVENT and st.entity_events:
            self._rec(pkt_id, st.entity_events[-1])
        elif pkt_id == wpd.PLAY_CB_ANIMATE and st.animations:
            self._rec(pkt_id, st.animations[-1])
        elif pkt_id == wpd.PLAY_CB_SWING_ANIMATION and st.swing_animations:
            self._rec(pkt_id, st.swing_animations[-1])
        elif pkt_id == wpd.PLAY_CB_OPEN_SCREEN and st.open_screens:
            self._rec(pkt_id, st.open_screens[-1])
        elif pkt_id == wpd.PLAY_CB_CONTAINER_SET_CONTENT and st.container_contents:
            self._rec(pkt_id, st.container_contents[-1])
        elif pkt_id == wpd.PLAY_CB_CONTAINER_SET_SLOT and st.container_slot_updates:
            self._rec(pkt_id, st.container_slot_updates[-1])
        elif pkt_id == wpd.PLAY_CB_CONTAINER_SET_DATA and st.container_data:
            self._rec(pkt_id, st.container_data[-1])
        elif pkt_id == wpd.PLAY_CB_CONTAINER_CLOSE and st.container_closes:
            self._rec(pkt_id, {"container_id": st.container_closes[-1]})
        elif pkt_id == wpd.PLAY_CB_SET_CURSOR_ITEM:
            self._rec(pkt_id, _stack_summary(st.cursor_item, self.reg))
        elif pkt_id == wpd.PLAY_CB_BLOCK_UPDATE and st.block_updates:
            self._rec(pkt_id, st.block_updates[-1])
        elif pkt_id == wpd.PLAY_CB_BLOCK_CHANGED_ACK and st.block_changed_acks:
            self._rec(pkt_id, {"seq": st.block_changed_acks[-1]})
        elif pkt_id == wpd.PLAY_CB_LEVEL_EVENT and st.level_events:
            self._rec(pkt_id, st.level_events[-1])
        elif pkt_id == wpd.PLAY_CB_PLAYER_COMBAT_KILL and st.player_combat_kills:
            self._rec(pkt_id, st.player_combat_kills[-1])
        elif pkt_id == wpd.PLAY_CB_RESPAWN and st.respawns:
            self._rec(pkt_id, st.respawns[-1])
        elif pkt_id == wpd.PLAY_CB_SET_HEALTH and st.health_updates:
            self._rec(pkt_id, st.health_updates[-1])
        elif pkt_id == wpd.PLAY_CB_SET_CHUNK_CACHE_CENTER:
            try:
                self._rec(pkt_id, wpd.parse_set_chunk_cache_center(payload))
            except Exception:
                pass
        elif pkt_id == wpd.PLAY_CB_PLAYER_POSITION and st.player_positions:
            self._rec(pkt_id, st.player_positions[-1])
        elif pkt_id == wpd.PLAY_CB_UPDATE_MOB_EFFECT and st.mob_effect_updates:
            self._rec(pkt_id, st.mob_effect_updates[-1])
        elif pkt_id == wpd.PLAY_CB_REMOVE_MOB_EFFECT and st.mob_effect_removals:
            self._rec(pkt_id, st.mob_effect_removals[-1])
        elif pkt_id == wpd.PLAY_CB_UPDATE_ATTRIBUTES and st.attribute_updates:
            self._rec(pkt_id, st.attribute_updates[-1])
        elif pkt_id == wpd.PLAY_CB_TAKE_ITEM_ENTITY and st.take_item_entities:
            self._rec(pkt_id, st.take_item_entities[-1])
        elif pkt_id == wpd.PLAY_CB_SET_EXPERIENCE and st.experience is not None:
            self._rec(pkt_id, dict(st.experience))
        elif pkt_id == wpd.PLAY_CB_SYSTEM_CHAT and st.system_chats:
            txt, ov = st.system_chats[-1]
            self._rec(pkt_id, {"text": txt, "overlay": ov})


# ---------------------------------------------------------------------------
# Dual-server session helper
# ---------------------------------------------------------------------------


@dataclass
class DualRig:
    vn: ls.Endpoint
    xb: ls.Endpoint
    sreg: SmartRegistry

    @property
    def eps(self) -> list[ls.Endpoint]:
        return [self.vn, self.xb]

    @property
    def vn_bot(self) -> SmartWireClient:
        assert isinstance(self.vn.bot, SmartWireClient)
        return self.vn.bot

    @property
    def xb_bot(self) -> SmartWireClient:
        assert isinstance(self.xb.bot, SmartWireClient)
        return self.xb.bot

    def step(self, n: int = 1, pump_s: float = 0.08) -> None:
        ls.step_endpoints(self.eps, n)
        for ep in self.eps:
            if ep.bot is not None:
                ep.bot.pump_for(pump_s)

    def cmd_both(self, cmd: str) -> tuple[str, str]:
        return (
            wpd.strip_mc_formatting(self.vn.cmd(cmd)).strip(),
            wpd.strip_mc_formatting(self.xb.cmd(cmd)).strip(),
        )

    def close(self) -> None:
        for ep in self.eps:
            ep.close()


def _connect_smart_bot(ep: ls.Endpoint, sreg: SmartRegistry) -> SmartWireClient:
    bot = SmartWireClient("127.0.0.1", ep.port, BOT_NAME, sreg, timeout=15.0)
    bot.connect_and_join(timeout=20.0)
    ep.bot = bot
    return bot


def _wait_for_pos(ep: ls.Endpoint, target: tuple[float, float, float], timeout: float = 5.0) -> None:
    bot = ep.bot
    assert bot is not None
    deadline = time.monotonic() + timeout
    while math.dist(bot.last_pos, target) > 0.05:
        if time.monotonic() >= deadline:
            break
        bot.pump_for(0.03)
    # Send one position confirm so server processes subsequent interactions.
    bot.send_move_pos_rot(bot.last_pos[0], bot.last_pos[1], bot.last_pos[2], bot.last_yaw, bot.last_pitch, on_ground=True)
    bot.pump_for(0.05)


def _setup_stage(rig: DualRig, x0: int = -16, z0: int = -16, x1: int = 40, z1: int = 20) -> None:
    for ep in rig.eps:
        ep.cmd("tick unfreeze")
    for ep in rig.eps:
        ls.wait_for_chunks(ep, -16, -16, 40, 20, timeout=30.0)
        ep.cmd("difficulty normal")
        ep.cmd("gamerule spawn_mobs false")
        ep.cmd("gamerule advance_time false")
        ep.cmd("gamerule advance_weather false")
        ep.cmd("time set 6000")
        ep.cmd("weather clear")
        ep.cmd(f"op {BOT_NAME}")
        ep.cmd(f"fill {x0} {STAGE_Y} {z0} {x1} {STAGE_Y} {z1} minecraft:stone")
        ep.cmd(f"fill {x0} {STAGE_Y + 1} {z0} {x1} {STAGE_Y + 8} {z1} minecraft:air")
        ep.cmd(f"clear {BOT_NAME}")
        ep.cmd(f"gamemode creative {BOT_NAME}")
        ep.cmd(f"tp {BOT_NAME} 0.5 {STAGE_Y + 1}.0 0.5 0 0")
        ep.cmd("tick freeze")
    for ep in rig.eps:
        _wait_for_pos(ep, (0.5, float(STAGE_Y + 1), 0.5))
    rig.step(2, pump_s=0.1)


def _reset_player(rig: DualRig, mode: str = "creative", x: float = 0.5, y: float = STAGE_Y + 1.0,
                  z: float = 0.5, yaw: float = 0.0, pitch: float = 0.0) -> None:
    for ep in rig.eps:
        ep.cmd(f"execute in minecraft:overworld run kill @e[tag=swd]")
        ep.cmd("execute in minecraft:overworld run kill @e[type=minecraft:experience_orb]")
        ep.cmd("execute in minecraft:overworld run kill @e[type=minecraft:item]")
        ep.cmd(f"effect clear {BOT_NAME}")
        ep.cmd(f"clear {BOT_NAME}")
        ep.cmd(f"gamemode {mode} {BOT_NAME}")
        ep.cmd(f"attribute {BOT_NAME} minecraft:max_health base set 20")
        ep.cmd(f"attribute {BOT_NAME} minecraft:movement_speed base set 0.1")
        ep.cmd(f"xp set {BOT_NAME} 0 levels")
        ep.cmd(f"xp set {BOT_NAME} 0 points")
        ep.cmd(f"execute in minecraft:overworld run tp {BOT_NAME} {x} {y} {z} {yaw} {pitch}")
        if ep.bot is not None and ep.bot.play.open_container_id is not None:
            ep.bot.send_container_close(ep.bot.play.open_container_id)
    for ep in rig.eps:
        _wait_for_pos(ep, (x, y, z))
    rig.step(2, pump_s=0.20)


def _wait_event(bot: SmartWireClient, mark: int, pred: Callable[[dict[str, Any]], bool],
                timeout: float = 2.0) -> Optional[dict[str, Any]]:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        for ev in bot.packet_log[mark:]:
            if pred(ev):
                return ev
        bot.pump_for(0.03)
    return None


def _summarize_container_event(ev: dict[str, Any], reg: wpd.VanillaRegistry) -> dict[str, Any]:
    name = ev["name"]
    d = ev["data"]
    if name == "OpenScreen":
        return {"pkt": name, "menu_id": d["menu_type"], "title": d["title"]}
    if name == "ContainerSetContent":
        nonempty = {
            str(i): _stack_summary(s, reg)
            for i, s in enumerate(d["items"])
            if not s.is_empty()
        }
        return {"pkt": name, "slot_count": len(d["items"]), "items": nonempty, "carried": _stack_summary(d["carried"], reg)}
    if name == "ContainerSetSlot":
        return {"pkt": name, "slot": d["slot"], "stack": _stack_summary(d["stack"], reg)}
    if name == "ContainerSetData":
        return {"pkt": name, "id": d["id"], "value": d["value"]}
    if name == "SetCursorItem":
        return {"pkt": name, "cursor": d}
    return {"pkt": name, "data": normalize_value(d)}


def _result(name: str, vanilla: Any, xbeichen: Any, diffs: list[dict[str, Any]],
            notes: Optional[list[str]] = None) -> dict[str, Any]:
    status = "PASS" if not diffs else "DIFF"
    return {
        "scenario": name,
        "status": status,
        "diff_count": len(diffs),
        "diffs": diffs,
        "notes": notes or [],
        "vanilla": vanilla,
        "xbeichen": xbeichen,
    }


def _open_block(rig: DualRig, x: int, y: int, z: int) -> tuple[dict[str, Any], dict[str, Any]]:
    outs: list[dict[str, Any]] = []
    for ep in rig.eps:
        bot = ep.bot
        assert isinstance(bot, SmartWireClient)
        mark = bot.mark()
        # Ensure facing/near block
        bot.send_use_item_on(x, y, z, direction=1, cursor=(0.5, 1.0, 0.5))
        rig.step(2, pump_s=0.12)
        opens = bot.events_since(mark, {"OpenScreen"})
        contents = bot.events_since(mark, {"ContainerSetContent"})
        cid = opens[-1]["data"]["container_id"] if opens else bot.play.open_container_id
        outs.append({
            "container_id": cid,
            "open_screen": (
                {
                    "menu": bot.sreg.menu_name(opens[-1]["data"]["menu_type"]),
                    "menu_id": opens[-1]["data"]["menu_type"],
                    "title": opens[-1]["data"]["title"],
                }
                if opens else None
            ),
            "initial_content": (
                _summarize_container_event(contents[-1], bot.reg) if contents else None
            ),
        })
    return outs[0], outs[1]


def _parse_inv_summary(rcon_text: str) -> dict[str, int]:
    """Sum item counts from `data get entity ... Inventory` reply."""
    totals: dict[str, int] = {}
    for m in re.finditer(r'id:\s*"([^"]+)"[^}]*?count:\s*(\d+)', rcon_text):
        totals[m.group(1)] = totals.get(m.group(1), 0) + int(m.group(2))
    for m in re.finditer(r'count:\s*(\d+)[^}]*?id:\s*"([^"]+)"', rcon_text):
        if m.group(2) not in totals:
            totals[m.group(2)] = int(m.group(1))
    return dict(sorted(totals.items()))


def _parse_container_items_rcon(ep: ls.Endpoint, x: int, y: int, z: int) -> dict[str, Any]:
    raw = wpd.strip_mc_formatting(ep.cmd(f"data get block {x} {y} {z} Items")).strip()
    items: list[tuple[int, str, int]] = []
    for chunk in re.findall(r"\{[^{}]*\}", raw):
        sm = re.search(r"Slot:\s*(-?\d+)", chunk)
        im = re.search(r'id:\s*"([^"]+)"', chunk)
        cm = re.search(r"count:\s*(\d+)", chunk)
        if sm and im and cm:
            items.append((int(sm.group(1)), im.group(1), int(cm.group(1))))
    items.sort()
    return {str(s): {"item": it, "count": c} for s, it, c in items}


def _find_inv_slot(bot: SmartWireClient, item_name: str) -> Optional[int]:
    for slot, stack in sorted(bot.play.inventory_slots.items()):
        if not stack.is_empty() and bot.reg.item_name(stack.item_id) == item_name:
            return slot
    return None


def _select_item_hotbar(rig: DualRig, item_name: str) -> tuple[bool, bool]:
    ok: list[bool] = []
    for ep in rig.eps:
        bot = ep.bot
        assert isinstance(bot, SmartWireClient)
        ep.cmd(f"item replace entity {BOT_NAME} hotbar.0 with {item_name}")
        rig.step(1, pump_s=0.06)
        bot.send_set_carried_item(0)
        rig.step(1, pump_s=0.06)
        ok.append(True)
    return ok[0], ok[1]


def _get_summoned_eid(bot: SmartWireClient, mark: int, entity_type: str) -> Optional[int]:
    for ev in bot.packet_log[mark:]:
        if ev["name"] == "AddEntity":
            if bot.reg.entity_name(ev["data"]["entity_type"]) == entity_type:
                return int(ev["data"]["id"])
    return None


# ---------------------------------------------------------------------------
# 10 Live Blind-Spot Parity Scenarios
# ---------------------------------------------------------------------------


def sc_metadata_variants(rig: DualRig) -> dict[str, Any]:
    _reset_player(rig, "creative", 0.5, STAGE_Y + 1.0, 0.5)
    specs = [
        ("sheep_red_sheared", "minecraft:sheep", '{NoAI:1b,Color:14b,Sheared:1b,Tags:["swd"]}'),
        ("cat_all_black", "minecraft:cat", '{NoAI:1b,variant:"minecraft:all_black",Tags:["swd"]}'),
        ("zombie_baby", "minecraft:zombie", '{NoAI:1b,IsBaby:1b,Tags:["swd"]}'),
        ("slime_size4", "minecraft:slime", '{NoAI:1b,Size:3,Tags:["swd"]}'),
        ("villager_lib3", "minecraft:villager", '{NoAI:1b,VillagerData:{profession:"minecraft:librarian",level:3,type:"minecraft:plains"},Tags:["swd"]}'),
        ("enderman", "minecraft:enderman", '{NoAI:1b,carriedBlockState:{Name:"minecraft:grass_block"},Tags:["swd"]}'),
        ("creeper_powered", "minecraft:creeper", '{NoAI:1b,powered:1b,Tags:["swd"]}'),
        ("armor_stand", "minecraft:armor_stand", '{ShowArms:1b,Small:1b,NoBasePlate:1b,Tags:["swd"]}'),
        ("text_display", "minecraft:text_display", '{text:\'"hello"\',Tags:["swd"]}'),
    ]
    vn_out: dict[str, Any] = {}
    xb_out: dict[str, Any] = {}
    notes: list[str] = []
    for i, (label, etype, nbt) in enumerate(specs):
        x = 2.5 + (i % 5) * 2.0
        z = 2.5 + (i // 5) * 2.0
        marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
        replies = rig.cmd_both(f"summon {etype} {x} {STAGE_Y + 1} {z} {nbt}")
        rig.step(3, pump_s=0.12)
        for idx, (ep, bot, mark, out_d) in enumerate(
            ((rig.vn, rig.vn_bot, marks[0], vn_out), (rig.xb, rig.xb_bot, marks[1], xb_out))
        ):
            eid = _get_summoned_eid(bot, mark, etype)
            if eid is None:
                out_d[label] = {"error": f"AddEntity not seen for {etype}", "rcon": replies[idx]}
                continue
            meta = bot.play.entity_meta.get(eid, {})
            ser = bot.play.entity_meta_serializers.get(eid, {})
            out_d[label] = {
                "entity_type": etype,
                "meta": normalize_meta_map(meta, ser, bot.reg),
            }
            if idx == 0 and "unable" in replies[0].lower():
                notes.append(f"vanilla summon warning for {label}: {replies[0]}")
    diffs = diff_dicts("metadata", vn_out, xb_out, limit=80)
    return _result("metadata_variants", vn_out, xb_out, diffs, notes)


def sc_container_clicks(rig: DualRig) -> dict[str, Any]:
    _reset_player(rig, "survival", 2.5, STAGE_Y + 1.0, 2.5)
    for ep in rig.eps:
        ep.cmd(f"setblock 2 {STAGE_Y + 1} 0 minecraft:chest")
        ep.cmd(f"setblock 4 {STAGE_Y + 1} 0 minecraft:crafting_table")
        ep.cmd(f"data merge block 2 {STAGE_Y + 1} 0 {{Items:[{{Slot:0b,id:\"minecraft:diamond\",count:8}},{{Slot:2b,id:\"minecraft:iron_ingot\",count:16}},{{Slot:3b,id:\"minecraft:gold_ingot\",count:4}},{{Slot:6b,id:\"minecraft:emerald\",count:6}}]}}")
        ep.cmd(f"item replace entity {BOT_NAME} hotbar.0 with minecraft:cobblestone 5")
        ep.cmd(f"item replace entity {BOT_NAME} hotbar.1 with minecraft:oak_log 2")
    rig.step(2, pump_s=0.1)

    vn_chest, xb_chest = _open_block(rig, 2, STAGE_Y + 1, 0)
    vn_clicks: list[dict[str, Any]] = []
    xb_clicks: list[dict[str, Any]] = []

    def do_click(label: str, slot: int, button: int, mode: int) -> None:
        marks: list[tuple[ls.Endpoint, int, Optional[int]]] = []
        for ep in rig.eps:
            bot = ep.bot
            assert isinstance(bot, SmartWireClient)
            cid = bot.play.open_container_id
            m0 = bot.mark()
            if cid is not None:
                bot.send_container_click(cid, bot.current_state_id(cid), slot, button, mode, [], wpd.HashedStack.empty())
            marks.append((ep, m0, cid))
        rig.step(2, pump_s=0.1)
        for (ep, m0, cid), out_list in zip(marks, (vn_clicks, xb_clicks)):
            bot = ep.bot
            assert isinstance(bot, SmartWireClient)
            if cid is None:
                out_list.append({"step": label, "error": "no open container"})
                continue
            evs = bot.events_since(m0, {"ContainerSetContent", "ContainerSetSlot", "SetCursorItem"})
            citems = {
                str(s): _stack_summary(st, bot.reg)
                for s, st in sorted(bot.play.container_items.get(cid, {}).items())
                if not st.is_empty() and s < 27
            }
            out_list.append({
                "step": label,
                "packet_types": [e["name"] for e in evs],
                "cursor": _stack_summary(bot.play.cursor_item, bot.reg),
                "chest_slots": citems,
            })

    do_click("pickup_slot0", 0, 0, wpd.CONTAINER_INPUT_PICKUP)
    do_click("place_slot1", 1, 0, wpd.CONTAINER_INPUT_PICKUP)
    do_click("shift_quick_move_slot2", 2, 0, wpd.CONTAINER_INPUT_QUICK_MOVE)
    do_click("swap_slot3_hotbar0", 3, 0, wpd.CONTAINER_INPUT_SWAP)
    # Pick up 6 emeralds from slot 6 and drag-split across slots 4 & 5
    do_click("pickup_slot6_for_drag", 6, 0, wpd.CONTAINER_INPUT_PICKUP)
    do_click("drag_start", -999, 0, wpd.CONTAINER_INPUT_QUICK_CRAFT)
    do_click("drag_slot4", 4, 1, wpd.CONTAINER_INPUT_QUICK_CRAFT)
    do_click("drag_slot5", 5, 1, wpd.CONTAINER_INPUT_QUICK_CRAFT)
    do_click("drag_end", -999, 2, wpd.CONTAINER_INPUT_QUICK_CRAFT)

    # Close chest and check RCON state
    for ep in rig.eps:
        if ep.bot and ep.bot.play.open_container_id is not None:
            ep.bot.send_container_close(ep.bot.play.open_container_id)
    rig.step(2, pump_s=0.1)
    vn_chest_rcon = _parse_container_items_rcon(rig.vn, 2, STAGE_Y + 1, 0)
    xb_chest_rcon = _parse_container_items_rcon(rig.xb, 2, STAGE_Y + 1, 0)
    vn_inv_rcon = _parse_inv_summary(rig.vn.cmd(f"data get entity {BOT_NAME} Inventory"))
    xb_inv_rcon = _parse_inv_summary(rig.xb.cmd(f"data get entity {BOT_NAME} Inventory"))

    # Open crafting_table, move oak_log (in crafting table inv slots: hotbar 1 is slot 37) into slot 1 -> expect 4 oak_planks in slot 0
    vn_craft, xb_craft = _open_block(rig, 4, STAGE_Y + 1, 0)
    vn_craft_res: dict[str, Any] = {}
    xb_craft_res: dict[str, Any] = {}
    craft_marks: list[tuple[SmartWireClient, int, Optional[int]]] = []
    for ep in rig.eps:
        bot = ep.bot
        assert isinstance(bot, SmartWireClient)
        cid = bot.play.open_container_id
        m0 = bot.mark()
        if cid is not None:
            bot.send_container_click(cid, bot.current_state_id(cid), 1, 1, wpd.CONTAINER_INPUT_SWAP, [], wpd.HashedStack.empty())
        craft_marks.append((bot, m0, cid))
    rig.step(2, pump_s=0.1)
    for (bot, m0, cid), out_d in zip(craft_marks, (vn_craft_res, xb_craft_res)):
        if cid is None:
            out_d["error"] = "crafting table did not open"
            continue
        out_slot0 = bot.play.container_items.get(cid, {}).get(0)
        out_d["result_slot0"] = _stack_summary(out_slot0, bot.reg)
        out_d["input_slot1"] = _stack_summary(bot.play.container_items.get(cid, {}).get(1), bot.reg)
        out_d["saw_slot_updates"] = len(bot.events_since(m0, {"ContainerSetSlot", "ContainerSetContent"})) > 0
        bot.send_container_close(cid)
    rig.step(1, pump_s=0.05)

    vn = {
        "chest_open": vn_chest,
        "clicks": vn_clicks,
        "final_chest_rcon": vn_chest_rcon,
        "final_inv_rcon": vn_inv_rcon,
        "craft_open": vn_craft,
        "craft_test": vn_craft_res,
    }
    xb = {
        "chest_open": xb_chest,
        "clicks": xb_clicks,
        "final_chest_rcon": xb_chest_rcon,
        "final_inv_rcon": xb_inv_rcon,
        "craft_open": xb_craft,
        "craft_test": xb_craft_res,
    }
    diffs = diff_dicts("container_clicks", vn, xb)
    return _result("container_clicks", vn, xb, diffs)


def sc_anvil_furnace_brewing(rig: DualRig) -> dict[str, Any]:
    _reset_player(rig, "survival", 12.5, STAGE_Y + 1.0, 2.5)
    for ep in rig.eps:
        ep.cmd(f"setblock 10 {STAGE_Y + 1} 0 minecraft:anvil")
        ep.cmd(f"setblock 12 {STAGE_Y + 1} 0 minecraft:furnace")
        ep.cmd(f"setblock 14 {STAGE_Y + 1} 0 minecraft:brewing_stand")
        ep.cmd(f"xp set {BOT_NAME} 10 levels")
        ep.cmd(f"item replace entity {BOT_NAME} hotbar.0 with minecraft:iron_sword 1")
        ep.cmd(f"data merge block 12 {STAGE_Y + 1} 0 {{Items:[{{Slot:0b,id:\"minecraft:raw_iron\",count:2}},{{Slot:1b,id:\"minecraft:coal\",count:1}}]}}")
        ep.cmd(f"data merge block 14 {STAGE_Y + 1} 0 {{Fuel:0b,Items:[{{Slot:0b,id:\"minecraft:potion\",count:1,components:{{\"minecraft:potion_contents\":{{potion:\"minecraft:water\"}}}}}},{{Slot:3b,id:\"minecraft:nether_wart\",count:1}},{{Slot:4b,id:\"minecraft:blaze_powder\",count:1}}]}}")
    rig.step(2, pump_s=0.1)

    # 1. Anvil rename
    vn_anvil_open, xb_anvil_open = _open_block(rig, 10, STAGE_Y + 1, 0)
    vn_anvil: dict[str, Any] = {"open": vn_anvil_open["open_screen"]}
    xb_anvil: dict[str, Any] = {"open": xb_anvil_open["open_screen"]}
    anvil_marks: list[tuple[SmartWireClient, int, Optional[int]]] = []
    for ep in rig.eps:
        bot = ep.bot
        assert isinstance(bot, SmartWireClient)
        cid = bot.play.open_container_id
        m0 = bot.mark()
        if cid is not None:
            bot.send_container_click(cid, bot.current_state_id(cid), 0, 0, wpd.CONTAINER_INPUT_SWAP, [], wpd.HashedStack.empty())
        anvil_marks.append((bot, m0, cid))
    rig.step(2, pump_s=0.1)
    for bot, _, cid in anvil_marks:
        if cid is not None:
            bot.send_rename_item("BladeX")
    rig.step(2, pump_s=0.1)
    for (bot, m0, cid), out_d in zip(anvil_marks, (vn_anvil, xb_anvil)):
        if cid is None:
            out_d["error"] = "anvil did not open"
            continue
        data_evs = {str(e["data"]["id"]): e["data"]["value"] for e in bot.events_since(m0, {"ContainerSetData"})}
        out_slot2 = bot.play.container_items.get(cid, {}).get(2)
        out_d["data_slots"] = data_evs
        out_d["output_slot2"] = _stack_summary(out_slot2, bot.reg)
        bot.send_container_close(cid)
    rig.step(1, pump_s=0.05)

    # 2. Furnace cook/lit data slots
    vn_furn_open, xb_furn_open = _open_block(rig, 12, STAGE_Y + 1, 0)
    vn_furn: dict[str, Any] = {"open": vn_furn_open["open_screen"], "data_slots": {}}
    xb_furn: dict[str, Any] = {"open": xb_furn_open["open_screen"], "data_slots": {}}
    marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.step(15, pump_s=0.12)
    for bot, mark, out_d in ((rig.vn_bot, marks[0], vn_furn), (rig.xb_bot, marks[1], xb_furn)):
        dmap: dict[str, int] = {}
        for e in bot.events_since(mark, {"ContainerSetData"}):
            dmap[str(e["data"]["id"])] = e["data"]["value"]
        out_d["data_slots"] = dict(sorted(dmap.items()))
        if bot.play.open_container_id is not None:
            bot.send_container_close(bot.play.open_container_id)
    rig.step(1, pump_s=0.05)

    # 3. Brewing stand brew/fuel data slots
    vn_brew_open, xb_brew_open = _open_block(rig, 14, STAGE_Y + 1, 0)
    vn_brew: dict[str, Any] = {"open": vn_brew_open["open_screen"], "data_slots": {}}
    xb_brew: dict[str, Any] = {"open": xb_brew_open["open_screen"], "data_slots": {}}
    marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.step(15, pump_s=0.12)
    for bot, mark, out_d in ((rig.vn_bot, marks[0], vn_brew), (rig.xb_bot, marks[1], xb_brew)):
        dmap: dict[str, int] = {}
        for e in bot.events_since(mark, {"ContainerSetData"}):
            dmap[str(e["data"]["id"])] = e["data"]["value"]
        out_d["data_slots"] = dict(sorted(dmap.items()))
        if bot.play.open_container_id is not None:
            bot.send_container_close(bot.play.open_container_id)
    rig.step(1, pump_s=0.05)

    vn = {"anvil": vn_anvil, "furnace": vn_furn, "brewing_stand": vn_brew}
    xb = {"anvil": xb_anvil, "furnace": xb_furn, "brewing_stand": xb_brew}
    diffs = diff_dicts("workstations", vn, xb)
    return _result("anvil_furnace_brewing", vn, xb, diffs)


def sc_projectiles_knockback(rig: DualRig) -> dict[str, Any]:
    _reset_player(rig, "creative", 0.5, STAGE_Y + 1.0, 0.5, yaw=0.0, pitch=0.0)
    projs = [
        ("arrow", "minecraft:arrow", '{Motion:[0.0d,0.3d,0.8d],Tags:["swd"]}'),
        ("trident", "minecraft:trident", '{Motion:[0.0d,0.2d,0.7d],Tags:["swd"]}'),
        ("ender_pearl", "minecraft:ender_pearl", '{Motion:[0.0d,0.25d,0.6d],Tags:["swd"]}'),
        ("fireball", "minecraft:fireball", '{Motion:[0.0d,0.0d,0.5d],power:[0.0d,0.0d,0.1d],Tags:["swd"]}'),
        ("snowball", "minecraft:snowball", '{Motion:[0.0d,0.2d,0.5d],Tags:["swd"]}'),
    ]
    vn_projs: dict[str, Any] = {}
    xb_projs: dict[str, Any] = {}
    for label, etype, nbt in projs:
        marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
        rig.cmd_both(f"summon {etype} 0.5 {STAGE_Y + 2.5} 3.5 {nbt}")
        rig.step(2, pump_s=0.25)
        for bot, mark, out_d in ((rig.vn_bot, marks[0], vn_projs), (rig.xb_bot, marks[1], xb_projs)):
            eid = _get_summoned_eid(bot, mark, etype)
            adds = [e["data"] for e in bot.events_since(mark, {"AddEntity"}) if bot.reg.entity_name(e["data"]["entity_type"]) == etype]
            motions = [e["data"] for e in bot.events_since(mark, {"SetEntityMotion"}) if eid is not None and e["data"]["id"] == eid]
            if not adds:
                out_d[label] = {"error": "AddEntity missing"}
            else:
                a = adds[0]
                out_d[label] = {
                    "entity_type": etype,
                    "add_vel": normalize_value([a["vx"], a["vy"], a["vz"]]),
                    "add_data": int(a["data"]),
                    "add_rot": [int(a["x_rot"]), int(a["y_rot"])],
                    "motion_packets": len(motions),
                    "first_motion": normalize_value([motions[0]["vx"], motions[0]["vy"], motions[0]["vz"]]) if motions else None,
                }
        rig.cmd_both("kill @e[tag=swd]")
        rig.step(1, pump_s=0.05)

    # Melee knockback hit on zombie directly ahead
    _reset_player(rig, "survival", 0.5, STAGE_Y + 1.0, 0.5, yaw=0.0, pitch=0.0)
    marks_z = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.cmd_both(f'summon minecraft:zombie 0.5 {STAGE_Y + 1} 2.5 {{NoAI:1b,Health:20f,Tags:["swd"]}}')
    rig.step(2, pump_s=0.1)
    vn_kb: dict[str, Any] = {}
    xb_kb: dict[str, Any] = {}
    kb_targets: list[tuple[SmartWireClient, int, Optional[int]]] = []
    for bot, m0 in ((rig.vn_bot, marks_z[0]), (rig.xb_bot, marks_z[1])):
        zeid = _get_summoned_eid(bot, m0, "minecraft:zombie")
        m1 = bot.mark()
        if zeid is not None:
            bot.send_attack(zeid)
        kb_targets.append((bot, m1, zeid))
    rig.step(3, pump_s=0.25)
    for bot, m1, zeid in kb_targets:
        if zeid is not None:
            _wait_event(
                bot,
                m1,
                lambda ev, _z=zeid: ev["name"] == "DamageEvent" and ev["data"].get("entity_id") == _z,
                timeout=0.5,
            )
    for (bot, m1, zeid), out_d in zip(kb_targets, (vn_kb, xb_kb)):
        if zeid is None:
            out_d["error"] = "zombie missing"
            continue
        motions = [e["data"] for e in bot.events_since(m1, {"SetEntityMotion"}) if e["data"]["id"] == zeid]
        hurts = [e["data"] for e in bot.events_since(m1, {"HurtAnimation"}) if e["data"]["id"] == zeid]
        dmgs = [e["data"] for e in bot.events_since(m1, {"DamageEvent"}) if e["data"]["entity_id"] == zeid]
        evs = [e["data"]["event_id"] for e in bot.events_since(m1, {"EntityEvent"}) if e["data"]["entity_id"] == zeid]
        out_d["hurt_count"] = len(hurts)
        out_d["damage_event_count"] = len(dmgs)
        out_d["damage_source_types"] = [bot.reg.damage_name(d["source_type"]) for d in dmgs]
        out_d["entity_events"] = evs
        out_d["motion_count"] = len(motions)
        out_d["first_motion"] = normalize_value([motions[0]["vx"], motions[0]["vy"], motions[0]["vz"]]) if motions else None
    rig.cmd_both("kill @e[tag=swd]")
    rig.cmd_both("kill @e[type=minecraft:experience_orb]")

    vn = {"projectiles": vn_projs, "melee_kb": vn_kb}
    xb = {"projectiles": xb_projs, "melee_kb": xb_kb}
    diffs = diff_dicts("projectiles_knockback", vn, xb)
    return _result("projectiles_knockback", vn, xb, diffs)


def sc_portal_respawn(rig: DualRig) -> dict[str, Any]:
    _reset_player(rig, "survival", 0.5, STAGE_Y + 1.0, 0.5)
    marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.cmd_both(f"kill {BOT_NAME}")
    rig.step(3, pump_s=0.15)
    vn_death: dict[str, Any] = {}
    xb_death: dict[str, Any] = {}
    for bot, m0, out_d in ((rig.vn_bot, marks[0], vn_death), (rig.xb_bot, marks[1], xb_death)):
        kills = bot.events_since(m0, {"PlayerCombatKill"})
        healths = [e["data"]["health"] for e in bot.events_since(m0, {"SetHealth"})]
        death_evs = [e["data"]["event_id"] for e in bot.events_since(m0, {"EntityEvent"}) if e["data"]["entity_id"] == bot.play.player_id]
        out_d["combat_kill_count"] = len(kills)
        out_d["health_sequence"] = normalize_value(healths)
        out_d["death_events"] = death_evs

    marks_r = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.vn_bot.send_client_command(wpd.CLIENT_CMD_PERFORM_RESPAWN)
    rig.xb_bot.send_client_command(wpd.CLIENT_CMD_PERFORM_RESPAWN)
    rig.step(4, pump_s=0.2)
    vn_resp: dict[str, Any] = {}
    xb_resp: dict[str, Any] = {}
    for bot, m0, out_d in ((rig.vn_bot, marks_r[0], vn_resp), (rig.xb_bot, marks_r[1], xb_resp)):
        resps = bot.events_since(m0, {"Respawn"})
        healths = bot.events_since(m0, {"SetHealth"})
        centers = bot.events_since(m0, {"SetChunkCacheCenter"})
        positions = bot.events_since(m0, {"PlayerPosition"})
        if resps:
            c = resps[-1]["data"]["common"]
            out_d["respawn"] = {
                "dimension": c["dimension"],
                "dimension_type": c["dimension_type"],
                "game_type": c["game_type"],
                "is_flat": c["is_flat"],
                "sea_level": c["sea_level"],
                "data_to_keep": resps[-1]["data"]["data_to_keep"],
            }
        else:
            out_d["respawn"] = None
        out_d["saw_set_health"] = len(healths) > 0
        out_d["final_health"] = normalize_value(healths[-1]["data"]["health"]) if healths else None
        out_d["saw_chunk_center"] = len(centers) > 0
        out_d["saw_player_position"] = len(positions) > 0

    # Nether dimension switch via execute in minecraft:the_nether run tp
    marks_n = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.cmd_both(f"execute in minecraft:the_nether run tp {BOT_NAME} 0.5 64 0.5")
    rig.step(5, pump_s=0.25)
    vn_nether: dict[str, Any] = {}
    xb_nether: dict[str, Any] = {}
    for bot, m0, out_d in ((rig.vn_bot, marks_n[0], vn_nether), (rig.xb_bot, marks_n[1], xb_nether)):
        resps = bot.events_since(m0, {"Respawn"})
        centers = bot.events_since(m0, {"SetChunkCacheCenter"})
        positions = bot.events_since(m0, {"PlayerPosition"})
        if resps:
            c = resps[-1]["data"]["common"]
            out_d["respawn"] = {
                "dimension": c["dimension"],
                "dimension_type": c["dimension_type"],
                "game_type": c["game_type"],
                "is_flat": c["is_flat"],
                "sea_level": c["sea_level"],
                "data_to_keep": resps[-1]["data"]["data_to_keep"],
            }
        else:
            out_d["respawn"] = None
        out_d["saw_chunk_center"] = len(centers) > 0
        out_d["saw_player_position"] = len(positions) > 0

    # Return player to overworld for subsequent scenarios
    rig.cmd_both(f"execute in minecraft:overworld run tp {BOT_NAME} 0.5 {STAGE_Y + 1}.0 0.5")
    rig.step(3, pump_s=0.15)

    vn = {"death": vn_death, "respawn": vn_resp, "nether_switch": vn_nether}
    xb = {"death": xb_death, "respawn": xb_resp, "nether_switch": xb_nether}
    diffs = diff_dicts("portal_respawn", vn, xb)
    return _result("portal_respawn", vn, xb, diffs)


def sc_block_fluid_updates(rig: DualRig) -> dict[str, Any]:
    _reset_player(rig, "creative", 22.5, STAGE_Y + 1.0, 2.5)
    for ep in rig.eps:
        ep.cmd(f"fill 20 {STAGE_Y + 1} -1 30 {STAGE_Y + 5} 6 minecraft:air")
    rig.step(2, pump_s=0.1)

    def collect_blocks(bot: SmartWireClient, m0: int) -> dict[str, str]:
        out: dict[str, str] = {}
        for ev in bot.packet_log[m0:]:
            if ev["name"] == "BlockUpdate":
                d = ev["data"]
                out[f"{d['x']},{d['y']},{d['z']}"] = bot.sreg.block_name_for_state(int(d["state"]))
            elif ev["name"] == "SectionBlocksUpdate":
                for c in ev["data"]["changes"]:
                    out[f"{c['x']},{c['y']},{c['z']}"] = bot.sreg.block_name_for_state(int(c["state"]))
        return dict(sorted(out.items()))

    # 1. Place & break via player packets
    _select_item_hotbar(rig, "minecraft:stone")
    marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.vn_bot.send_use_item_on(20, STAGE_Y, 0, direction=1)
    rig.xb_bot.send_use_item_on(20, STAGE_Y, 0, direction=1)
    rig.step(2, pump_s=0.1)
    vn_place = collect_blocks(rig.vn_bot, marks[0])
    xb_place = collect_blocks(rig.xb_bot, marks[1])

    marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.vn_bot.send_player_action(wpd.PLAYER_ACTION_START_DESTROY_BLOCK, 20, STAGE_Y + 1, 0, direction=1)
    rig.xb_bot.send_player_action(wpd.PLAYER_ACTION_START_DESTROY_BLOCK, 20, STAGE_Y + 1, 0, direction=1)
    rig.step(2, pump_s=0.1)
    vn_break = {
        "blocks": collect_blocks(rig.vn_bot, marks[0]),
        "level_events": [e["data"]["event_type"] for e in rig.vn_bot.events_since(marks[0], {"LevelEvent"})],
    }
    xb_break = {
        "blocks": collect_blocks(rig.xb_bot, marks[1]),
        "level_events": [e["data"]["event_type"] for e in rig.xb_bot.events_since(marks[1], {"LevelEvent"})],
    }

    # 2. Waterlog stairs + cauldron fill
    for ep in rig.eps:
        ep.cmd(f"setblock 22 {STAGE_Y + 1} 0 minecraft:oak_stairs[waterlogged=false]")
        ep.cmd(f"setblock 24 {STAGE_Y + 1} 0 minecraft:cauldron")
    rig.step(1, pump_s=0.05)
    _select_item_hotbar(rig, "minecraft:water_bucket")
    marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.vn_bot.send_use_item_on(22, STAGE_Y + 1, 0, direction=1)
    rig.xb_bot.send_use_item_on(22, STAGE_Y + 1, 0, direction=1)
    rig.step(2, pump_s=0.1)
    vn_wl = collect_blocks(rig.vn_bot, marks[0])
    xb_wl = collect_blocks(rig.xb_bot, marks[1])

    _select_item_hotbar(rig, "minecraft:water_bucket")
    marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.vn_bot.send_use_item_on(24, STAGE_Y + 1, 0, direction=1)
    rig.xb_bot.send_use_item_on(24, STAGE_Y + 1, 0, direction=1)
    rig.step(2, pump_s=0.1)
    vn_caul = collect_blocks(rig.vn_bot, marks[0])
    xb_caul = collect_blocks(rig.xb_bot, marks[1])

    # 3. Multi-block fill -> SectionBlocksUpdate + water/lava setblock
    marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.cmd_both(f"fill 20 {STAGE_Y + 2} 2 23 {STAGE_Y + 3} 5 minecraft:oak_planks")
    rig.step(2, pump_s=0.1)
    vn_fill = {
        "saw_section_update": len(rig.vn_bot.events_since(marks[0], {"SectionBlocksUpdate"})) > 0,
        "changed_count": len(collect_blocks(rig.vn_bot, marks[0])),
    }
    xb_fill = {
        "saw_section_update": len(rig.xb_bot.events_since(marks[1], {"SectionBlocksUpdate"})) > 0,
        "changed_count": len(collect_blocks(rig.xb_bot, marks[1])),
    }

    # 4. Piston push
    for ep in rig.eps:
        ep.cmd(f"setblock 26 {STAGE_Y + 1} 0 minecraft:piston[facing=east]")
        ep.cmd(f"setblock 27 {STAGE_Y + 1} 0 minecraft:stone")
    rig.step(1, pump_s=0.05)
    marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.cmd_both(f"setblock 25 {STAGE_Y + 1} 0 minecraft:redstone_block")
    rig.step(6, pump_s=0.12)
    vn_piston = {
        "blocks": collect_blocks(rig.vn_bot, marks[0]),
        "block_event_count": len(rig.vn_bot.events_since(marks[0], {"BlockEvent"})),
    }
    xb_piston = {
        "blocks": collect_blocks(rig.xb_bot, marks[1]),
        "block_event_count": len(rig.xb_bot.events_since(marks[1], {"BlockEvent"})),
    }

    # 5. Sign + chest block entities
    marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.cmd_both(f"setblock 29 {STAGE_Y + 1} 0 minecraft:oak_sign")
    rig.step(1, pump_s=0.08)
    rig.cmd_both(f'data merge block 29 {STAGE_Y + 1} 0 {{front_text:{{messages:["hi","","",""]}}}}')
    rig.cmd_both(f"setblock 30 {STAGE_Y + 1} 0 minecraft:chest")
    rig.step(2, pump_s=0.1)
    vn_be = [
        {"pos": (e["data"]["x"], e["data"]["y"], e["data"]["z"]),
         "type": rig.sreg.be_name(e["data"]["entity_type"])}
        for e in rig.vn_bot.events_since(marks[0], {"BlockEntityData"})
    ]
    xb_be = [
        {"pos": (e["data"]["x"], e["data"]["y"], e["data"]["z"]),
         "type": rig.sreg.be_name(e["data"]["entity_type"])}
        for e in rig.xb_bot.events_since(marks[1], {"BlockEntityData"})
    ]

    vn = {"place": vn_place, "break": vn_break, "waterlog": vn_wl, "cauldron": vn_caul,
          "fill": vn_fill, "piston": vn_piston, "block_entities": vn_be}
    xb = {"place": xb_place, "break": xb_break, "waterlog": xb_wl, "cauldron": xb_caul,
          "fill": xb_fill, "piston": xb_piston, "block_entities": xb_be}
    diffs = diff_dicts("block_fluid_updates", vn, xb)
    return _result("block_fluid_updates", vn, xb, diffs)


def sc_mob_interact_events(rig: DualRig) -> dict[str, Any]:
    _reset_player(rig, "survival", 0.5, STAGE_Y + 1.0, 0.5)

    def interact_mob(label: str, etype: str, nbt: str, item: str, repeat: int = 1) -> tuple[dict[str, Any], dict[str, Any]]:
        rig.cmd_both("execute in minecraft:overworld run tp @e[tag=swd] 0 -1000 0")
        rig.cmd_both("kill @e[tag=swd]")
        rig.cmd_both("kill @e[type=item]")
        _select_item_hotbar(rig, item)
        m_spawn = (rig.vn_bot.mark(), rig.xb_bot.mark())
        rig.cmd_both(f"summon {etype} 0.5 {STAGE_Y + 1} 2.0 {nbt}")
        rig.step(2, pump_s=0.1)
        targets: list[tuple[ls.Endpoint, int, Optional[int]]] = []
        for ep, ms in ((rig.vn, m_spawn[0]), (rig.xb, m_spawn[1])):
            bot = ep.bot
            assert isinstance(bot, SmartWireClient)
            eid = _get_summoned_eid(bot, ms, etype)
            targets.append((ep, bot.mark(), eid))
        for _ in range(repeat):
            for ep, _, eid in targets:
                if eid is not None:
                    assert isinstance(ep.bot, SmartWireClient)
                    ep.bot.send_interact(eid, hand=0, x=0.0, y=0.5, z=0.0, secondary=False)
            rig.step(2, pump_s=0.1)
        outs: list[dict[str, Any]] = []
        for ep, m_int, eid in targets:
            bot = ep.bot
            assert isinstance(bot, SmartWireClient)
            if eid is None:
                outs.append({"error": f"{etype} not spawned"})
                continue
            evs = [e["data"]["event_id"] for e in bot.events_since(m_int, {"EntityEvent"}) if e["data"]["entity_id"] == eid]
            meta_updates = len([e for e in bot.events_since(m_int, {"SetEntityData"}) if e["data"]["entity_id"] == eid])
            offers = bot.events_since(m_int, {"MerchantOffers"})
            inv_out = _parse_inv_summary(ep.cmd(f"data get entity {BOT_NAME} Inventory"))
            entry: dict[str, Any] = {
                "entity_events": evs,
                "meta_update_packets": meta_updates,
                "inv_after": inv_out,
                "saw_merchant_offers": len(offers) > 0,
            }
            if offers:
                od = offers[-1]["data"]
                entry["merchant"] = {
                    "offer_count": len(od["offers"]),
                    "villager_level": od["villager_level"],
                    "villager_xp": od["villager_xp"],
                    "show_progress": od["show_progress"],
                    "can_restock": od["can_restock"],
                }
            outs.append(entry)
        rig.cmd_both("execute in minecraft:overworld run tp @e[tag=swd] 0 -1000 0")
        rig.cmd_both("kill @e[tag=swd]")
        rig.cmd_both("kill @e[type=item]")
        return outs[0], outs[1]

    vn_shear, xb_shear = interact_mob("shear", "minecraft:sheep", '{NoAI:1b,Sheared:0b,Tags:["swd"]}', "minecraft:shears")
    vn_milk, xb_milk = interact_mob("milk", "minecraft:cow", '{NoAI:1b,Tags:["swd"]}', "minecraft:bucket")
    vn_tame, xb_tame = interact_mob("tame", "minecraft:wolf", '{NoAI:1b,Tags:["swd"]}', "minecraft:bone 16", repeat=1)
    vn_breed, xb_breed = interact_mob("breed", "minecraft:cow", '{NoAI:1b,InLove:0,Tags:["swd"]}', "minecraft:wheat 4")
    vn_trade, xb_trade = interact_mob(
        "trade",
        "minecraft:villager",
        '{NoAI:1b,VillagerData:{profession:"minecraft:farmer",level:1,type:"minecraft:plains"},Offers:{Recipes:[{buy:{id:"minecraft:emerald",count:1},sell:{id:"minecraft:bread",count:6},maxUses:16,xp:2}]},Tags:["swd"]}',
        "minecraft:air",
    )

    def _norm_tame(entry: dict[str, Any]) -> dict[str, Any]:
        if "error" in entry:
            return entry
        evs = entry.get("entity_events", [])
        meta = entry.get("meta_update_packets", -1)
        out = dict(entry)
        if (evs == [6] and meta == 0) or (evs == [7] and meta >= 1):
            out["tame_outcome"] = "valid_tame_roll"
            out.pop("entity_events", None)
            out.pop("meta_update_packets", None)
        else:
            out["tame_outcome"] = f"invalid(evs={evs},meta={meta})"
        return out

    vn = {"shear": vn_shear, "milk": vn_milk, "tame_attempt": _norm_tame(vn_tame), "breed": vn_breed, "villager_trade": vn_trade}
    xb = {"shear": xb_shear, "milk": xb_milk, "tame_attempt": _norm_tame(xb_tame), "breed": xb_breed, "villager_trade": xb_trade}
    diffs = diff_dicts("mob_interact_events", vn, xb)
    return _result("mob_interact_events", vn, xb, diffs)


def sc_tracking_order(rig: DualRig) -> dict[str, Any]:
    _reset_player(rig, "creative", 0.5, STAGE_Y + 1.0, 0.5)
    m_spawn = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.cmd_both(
        f'summon minecraft:zombie 0.5 {STAGE_Y + 1} 2.5 '
        '{NoAI:1b,equipment:{head:{id:"minecraft:iron_helmet",count:1},mainhand:{id:"minecraft:iron_sword",count:1}},Tags:["swd"]}'
    )
    rig.step(3, pump_s=0.12)

    vn_eid = _get_summoned_eid(rig.vn_bot, m_spawn[0], "minecraft:zombie")
    xb_eid = _get_summoned_eid(rig.xb_bot, m_spawn[1], "minecraft:zombie")

    def entity_order(bot: SmartWireClient, m0: int, eid: Optional[int]) -> list[str]:
        if eid is None:
            return []
        seq: list[str] = []
        for ev in bot.packet_log[m0:]:
            nm = ev["name"]
            d = ev["data"]
            match = False
            if nm == "AddEntity" and d.get("id") == eid:
                match = True
            elif nm == "SetEntityData" and d.get("entity_id") == eid:
                match = True
            elif nm == "SetEquipment" and d.get("entity_id") == eid:
                match = True
            elif nm == "UpdateAttributes" and d.get("entity_id") == eid:
                match = True
            elif nm == "RemoveEntities" and eid in d.get("ids", []):
                match = True
            if match:
                seq.append(nm)
        return seq

    vn_init = entity_order(rig.vn_bot, m_spawn[0], vn_eid)
    xb_init = entity_order(rig.xb_bot, m_spawn[1], xb_eid)

    # Move far out of tracking range
    m_out = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.cmd_both(f"tp {BOT_NAME} 500.5 {STAGE_Y + 1}.0 500.5")
    rig.step(5, pump_s=0.15)
    vn_out_seq = entity_order(rig.vn_bot, m_out[0], vn_eid)
    xb_out_seq = entity_order(rig.xb_bot, m_out[1], xb_eid)

    # Return into tracking range
    m_back = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.cmd_both(f"tp {BOT_NAME} 0.5 {STAGE_Y + 1}.0 0.5")
    rig.step(6, pump_s=0.2)
    vn_back_seq = entity_order(rig.vn_bot, m_back[0], vn_eid)
    xb_back_seq = entity_order(rig.xb_bot, m_back[1], xb_eid)

    rig.cmd_both("kill @e[tag=swd]")
    vn = {
        "initial_bundle": vn_init[:4],
        "initial_followup_set": sorted(set(vn_init[4:])),
        "out_of_range": vn_out_seq,
        "reentry_order": vn_back_seq,
    }
    xb = {
        "initial_bundle": xb_init[:4],
        "initial_followup_set": sorted(set(xb_init[4:])),
        "out_of_range": xb_out_seq,
        "reentry_order": xb_back_seq,
    }
    diffs = diff_dicts("tracking_order", vn, xb)
    return _result("tracking_order", vn, xb, diffs)


def sc_effects_attributes_drops(rig: DualRig) -> dict[str, Any]:
    _reset_player(rig, "survival", 0.5, STAGE_Y + 1.0, 0.5)
    # Effects give + clear
    marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
    for eff, amp, dur in (("minecraft:speed", 1, 30), ("minecraft:haste", 0, 30), ("minecraft:absorption", 0, 30), ("minecraft:poison", 0, 10)):
        rig.cmd_both(f"effect give {BOT_NAME} {eff} {dur} {amp}")
    rig.cmd_both(f"effect clear {BOT_NAME} minecraft:speed")
    rig.step(3, pump_s=0.12)

    # Attributes
    marks_attr = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.cmd_both(f"attribute {BOT_NAME} minecraft:max_health base set 30")
    rig.cmd_both(f"attribute {BOT_NAME} minecraft:movement_speed base set 0.15")
    rig.step(2, pump_s=0.1)

    # XP orb + item drop pickup
    marks_drop = (rig.vn_bot.mark(), rig.xb_bot.mark())
    rig.cmd_both(f'summon minecraft:experience_orb 0.5 {STAGE_Y + 1.2} 0.5 {{Value:17,Tags:["swd"]}}')
    rig.cmd_both(f'summon minecraft:item 0.5 {STAGE_Y + 1.2} 0.5 {{Item:{{id:"minecraft:diamond",count:3}},PickupDelay:0s,Tags:["swd"]}}')
    rig.step(12, pump_s=0.15)

    outs: list[dict[str, Any]] = []
    for ep, me, ma, md in (
        (rig.vn, marks[0], marks_attr[0], marks_drop[0]),
        (rig.xb, marks[1], marks_attr[1], marks_drop[1]),
    ):
        bot = ep.bot
        assert isinstance(bot, SmartWireClient)
        eff_adds = [
            {
                "effect": bot.reg.effect_name(e["data"]["effect_id"]),
                "amp": e["data"]["amplifier"],
                "dur": e["data"]["duration_ticks"],
                "flags": e["data"]["flags"],
            }
            for e in bot.events_since(me, {"UpdateMobEffect"})
            if e["data"]["entity_id"] == bot.play.player_id
        ]
        eff_rems = [
            bot.reg.effect_name(e["data"]["effect_id"])
            for e in bot.events_since(me, {"RemoveMobEffect"})
            if e["data"]["entity_id"] == bot.play.player_id
        ]
        attrs: dict[str, Any] = {}
        for e in bot.events_since(ma, {"UpdateAttributes"}):
            if e["data"]["entity_id"] == bot.play.player_id:
                for a in e["data"]["attributes"]:
                    attrs[bot.reg.attr_name(a["attribute"])] = normalize_value(a["base"])
        takes = sorted(e["data"]["amount"] for e in bot.events_since(md, {"TakeItemEntity"}))
        exps = bot.events_since(md, {"SetExperience"})
        xp_final = normalize_value(exps[-1]["data"]) if exps else None
        inv_final = _parse_inv_summary(ep.cmd(f"data get entity {BOT_NAME} Inventory"))
        outs.append({
            "effects_added": eff_adds,
            "effects_removed": eff_rems,
            "attributes": dict(sorted(attrs.items())),
            "take_item_amounts": takes,
            "xp_final": xp_final,
            "inv_final": inv_final,
        })
    rig.cmd_both("kill @e[tag=swd]")
    diffs = diff_dicts("effects_attributes_drops", outs[0], outs[1])
    return _result("effects_attributes_drops", outs[0], outs[1], diffs)


def sc_command_tree_feedback(rig: DualRig) -> dict[str, Any]:
    _reset_player(rig, "creative", 0.5, STAGE_Y + 1.0, 0.5)
    rig.step(2, pump_s=0.15)
    vn_tree = rig.vn_bot.commands_tree or rig.vn_bot.config_commands_tree
    xb_tree = rig.xb_bot.commands_tree or rig.xb_bot.config_commands_tree
    vn_roots = set(vn_tree["root_commands"]) if vn_tree else set()
    xb_roots = set(xb_tree["root_commands"]) if xb_tree else set()
    key_cmds = ["gamemode", "tp", "give", "effect", "scoreboard", "weather", "time", "gamerule"]

    tree_cmp = {
        "vanilla_node_count": vn_tree["node_count"] if vn_tree else None,
        "xbeichen_node_count": xb_tree["node_count"] if xb_tree else None,
        "vanilla_root_count": len(vn_roots),
        "xbeichen_root_count": len(xb_roots),
        "missing_roots_in_xbeichen": sorted(vn_roots - xb_roots),
        "extra_roots_in_xbeichen": sorted(xb_roots - vn_roots),
        "key_subtrees_vanilla": {k: command_subtree_summary(vn_tree, k) for k in key_cmds},
        "key_subtrees_xbeichen": {k: command_subtree_summary(xb_tree, k) for k in key_cmds},
        "vanilla_decode_errors": rig.vn_bot.extra_decode_errors,
        "xbeichen_decode_errors": rig.xb_bot.extra_decode_errors,
    }

    cmds = [
        ("gamemode_ok", f"gamemode survival {BOT_NAME}"),
        ("gamemode_bad", f"gamemode banana {BOT_NAME}"),
        ("tp_ok", f"tp {BOT_NAME} 1.5 {STAGE_Y + 1} 1.5"),
        ("give_ok", f"give {BOT_NAME} minecraft:apple 2"),
        ("effect_ok", f"effect give {BOT_NAME} minecraft:night_vision 10 0"),
        ("scoreboard_ok", "scoreboard objectives add swd_obj dummy"),
        ("weather_ok", "weather rain 200"),
        ("time_ok", "time set 1000"),
        ("gamerule_ok", "gamerule spawn_mobs false"),
    ]
    vn_fb: dict[str, Any] = {}
    xb_fb: dict[str, Any] = {}
    for label, cmd in cmds:
        marks = (rig.vn_bot.mark(), rig.xb_bot.mark())
        rig.vn_bot.send_chat_command(cmd)
        rig.xb_bot.send_chat_command(cmd)
        rig.step(2, pump_s=0.1)
        for bot, m0, out_d in ((rig.vn_bot, marks[0], vn_fb), (rig.xb_bot, marks[1], xb_fb)):
            chats = [e["data"]["text"] for e in bot.events_since(m0, {"SystemChat"})]
            joined = " | ".join(chats)
            out_d[label] = {
                "reply": joined,
                "saw_chat": len(chats) > 0,
                "is_error": ls.rejected(joined) if joined else True,
            }
    # Cleanup scoreboard & weather
    rig.cmd_both("scoreboard objectives remove swd_obj")
    rig.cmd_both("weather clear")

    vn = {"tree_roots": sorted(vn_roots), "tree_node_count": tree_cmp["vanilla_node_count"],
          "key_subtrees": tree_cmp["key_subtrees_vanilla"], "feedback": vn_fb}
    xb = {"tree_roots": sorted(xb_roots), "tree_node_count": tree_cmp["xbeichen_node_count"],
          "key_subtrees": tree_cmp["key_subtrees_xbeichen"], "feedback": xb_fb}
    diffs = diff_dicts("command_tree_feedback", vn, xb, limit=80)
    notes = []
    if tree_cmp["missing_roots_in_xbeichen"]:
        notes.append(f"missing roots in XBeichen: {', '.join(tree_cmp['missing_roots_in_xbeichen'][:20])}")
    if tree_cmp["extra_roots_in_xbeichen"]:
        notes.append(f"extra roots in XBeichen: {', '.join(tree_cmp['extra_roots_in_xbeichen'][:20])}")
    res = _result("command_tree_feedback", vn, xb, diffs, notes)
    res["tree_summary"] = tree_cmp
    return res


SCENARIO_FNS: dict[str, Callable[[DualRig], dict[str, Any]]] = {
    "metadata_variants": sc_metadata_variants,
    "container_clicks": sc_container_clicks,
    "anvil_furnace_brewing": sc_anvil_furnace_brewing,
    "projectiles_knockback": sc_projectiles_knockback,
    "portal_respawn": sc_portal_respawn,
    "block_fluid_updates": sc_block_fluid_updates,
    "mob_interact_events": sc_mob_interact_events,
    "tracking_order": sc_tracking_order,
    "effects_attributes_drops": sc_effects_attributes_drops,
    "command_tree_feedback": sc_command_tree_feedback,
}


# ---------------------------------------------------------------------------
# Opt-in live T7 two-client observer TCP scenario (not in baseline 10)
# ---------------------------------------------------------------------------


def _step_with_clients(
    rig: DualRig,
    peers: list[SmartWireClient],
    n: int = 1,
    pump_s: float = 0.08,
) -> None:
    ls.step_endpoints(rig.eps, n)
    for ep in rig.eps:
        if ep.bot is not None:
            ep.bot.pump_for(pump_s)
    for peer in peers:
        peer.pump_for(pump_s)


def _wait_for_client_pos(
    bot: SmartWireClient,
    target: tuple[float, float, float],
    observer: Optional[SmartWireClient] = None,
    timeout: float = 5.0,
) -> bool:
    deadline = time.monotonic() + timeout
    while math.dist(bot.last_pos, target) > 0.05:
        if time.monotonic() >= deadline:
            return False
        bot.pump_for(0.03)
        if observer is not None:
            observer.pump_for(0.02)
    bot.send_move_pos_rot(
        bot.last_pos[0], bot.last_pos[1], bot.last_pos[2],
        bot.last_yaw, bot.last_pitch, on_ground=True,
    )
    bot.pump_for(0.05)
    if observer is not None:
        observer.pump_for(0.05)
    return True


def _read_rcon_entity_pos(ep: ls.Endpoint, entity_name: str) -> Optional[tuple[float, float, float]]:
    reply = wpd.strip_mc_formatting(ep.cmd(f"data get entity {entity_name} Pos")).strip()
    m = ls._POS_RE.search(reply)
    if m is None:
        return None
    return (float(m.group(1)), float(m.group(2)), float(m.group(3)))


def _rcon_block_matches(ep: ls.Endpoint, x: int, y: int, z: int, spec: str) -> tuple[bool, str]:
    reply = wpd.strip_mc_formatting(ep.cmd(f"execute if block {x} {y} {z} {spec}")).strip()
    return reply.lower().startswith("test passed"), reply


def _analyze_t7_equipment_window(
    events: list[dict[str, Any]],
    peer_eid: int,
    expected_entries: dict[int, tuple[str, int]],
    offhand_clobbers: Optional[list[dict[str, Any]]] = None,
) -> dict[str, Any]:
    """Validate SetEquipment (ID 105) packets for peer_eid with missing/wrong/dup checks."""
    eq_evs = [e for e in events if e["name"] == "SetEquipment"]
    counts: dict[tuple[int, str, int], int] = {}
    wrong_entries: list[dict[str, Any]] = []
    foreign_entries: list[dict[str, Any]] = []
    packet_grouping: list[dict[str, Any]] = []
    for ev in eq_evs:
        eid = int(ev["data"]["entity_id"])
        pkt_items: list[dict[str, Any]] = []
        for entry in ev["data"]["entries"]:
            slot = int(entry["slot"])
            item = str(entry["item"])
            count = int(entry["count"])
            norm = {
                "slot": slot,
                "slot_name": str(entry["slot_name"]),
                "item": item,
                "count": count,
            }
            pkt_items.append(norm)
            if eid != peer_eid:
                foreign_entries.append({"entity_id": eid, **norm})
                continue
            exp = expected_entries.get(slot)
            if exp is None or exp != (item, count):
                wrong_entries.append({"entity_id": eid, **norm})
                continue
            key = (slot, item, count)
            counts[key] = counts.get(key, 0) + 1
        packet_grouping.append({"entity_id": eid, "packet_id": int(ev["packet_id"]), "entries": pkt_items})
    missing_entries = [
        {"slot": s, "slot_name": EQUIP_SLOT_NAMES.get(s, f"slot#{s}"), "item": it, "count": cnt}
        for s, (it, cnt) in sorted(expected_entries.items())
        if counts.get((s, it, cnt), 0) == 0
    ]
    duplicate_entries = [
        {"slot": s, "slot_name": EQUIP_SLOT_NAMES.get(s, f"slot#{s}"), "item": it, "count": cnt, "seen": seen}
        for (s, it, cnt), seen in sorted(counts.items())
        if seen > 1
    ]
    clobbers = list(offhand_clobbers or [])
    ok = (
        not missing_entries
        and not duplicate_entries
        and not wrong_entries
        and not foreign_entries
        and not clobbers
    )
    return {
        "ok": ok,
        "packet_count": len(eq_evs),
        "packet_grouping": packet_grouping,
        "missing_entries": missing_entries,
        "duplicate_entries": duplicate_entries,
        "wrong_entries": wrong_entries,
        "foreign_entries": foreign_entries,
        "observer_offhand_clobbers": clobbers,
    }


def _analyze_t7_single_block_window(
    events: list[dict[str, Any]],
    target_pos: tuple[int, int, int],
    expected_block: str,
    expected_state_ids: set[int],
    expected_props: dict[str, str],
    block_update_id: int,
    section_update_id: int,
    block_event_id: int,
) -> dict[str, Any]:
    """Validate single-cell BlockUpdate (ID 9), rejecting SectionBlocksUpdate (87) & BlockEvent (8)."""
    tx, ty, tz = target_pos
    matching: list[dict[str, Any]] = []
    wrong_state: list[dict[str, Any]] = []
    wrong_pos: list[dict[str, Any]] = []
    unexpected_section: list[dict[str, Any]] = []
    unexpected_block_events: list[dict[str, Any]] = []
    bad_packet_ids: list[dict[str, Any]] = []
    for ev in events:
        nm = ev["name"]
        pid = int(ev["packet_id"])
        d = ev["data"]
        if nm == "BlockUpdate":
            if pid != block_update_id:
                bad_packet_ids.append({"name": nm, "packet_id": pid, "expected": block_update_id})
            pos = (int(d["x"]), int(d["y"]), int(d["z"]))
            sid = int(d["state"])
            entry = {
                "packet_id": pid,
                "pos": list(pos),
                "state": sid,
                "block": d["block"],
                "state_spec": d["state_spec"],
            }
            if pos != (tx, ty, tz):
                wrong_pos.append(entry)
                continue
            props_ok = all(d.get("props", {}).get(k) == v for k, v in expected_props.items())
            state_ok = (sid in expected_state_ids) if expected_state_ids else True
            if d["block"] == expected_block and state_ok and props_ok:
                matching.append(entry)
            else:
                wrong_state.append(entry)
        elif nm == "SectionBlocksUpdate":
            if pid != section_update_id:
                bad_packet_ids.append({"name": nm, "packet_id": pid, "expected": section_update_id})
            unexpected_section.append({
                "packet_id": pid,
                "section": d["section"],
                "cell_count": d["cell_count"],
                "hits_target": any(
                    (int(c["x"]), int(c["y"]), int(c["z"])) == (tx, ty, tz) for c in d["changes"]
                ),
            })
        elif nm == "BlockEvent":
            if pid != block_event_id:
                bad_packet_ids.append({"name": nm, "packet_id": pid, "expected": block_event_id})
            unexpected_block_events.append({"packet_id": pid, "pos": [d["x"], d["y"], d["z"]], "block_id": d["block_id"]})
    ok = (
        len(matching) == 1
        and not wrong_state
        and not wrong_pos
        and not unexpected_section
        and not unexpected_block_events
        and not bad_packet_ids
    )
    return {
        "ok": ok,
        "matching_count": len(matching),
        "matching": matching,
        "wrong_state": wrong_state,
        "wrong_pos": wrong_pos,
        "unexpected_section_updates": unexpected_section,
        "unexpected_block_events": unexpected_block_events,
        "bad_packet_ids": bad_packet_ids,
    }


def _analyze_t7_multi_block_window(
    events: list[dict[str, Any]],
    expected_cells: set[tuple[int, int, int]],
    expected_state_ids: set[int],
    expected_block: str,
    expected_section: tuple[int, int, int],
    block_update_id: int,
    section_update_id: int,
    block_event_id: int,
) -> dict[str, Any]:
    """Validate legitimate multi-cell SectionBlocksUpdate (ID 87) semantics with no truncation."""
    seen_counts: dict[tuple[int, int, int], int] = {}
    wrong_pos: list[dict[str, Any]] = []
    wrong_state: list[dict[str, Any]] = []
    invalid_section_packets: list[dict[str, Any]] = []
    unexpected_block_events: list[dict[str, Any]] = []
    level_chunk_resends: list[dict[str, Any]] = []
    single_block_updates: list[dict[str, Any]] = []
    section_packet_cell_counts: list[int] = []
    bad_packet_ids: list[dict[str, Any]] = []
    for ev in events:
        nm = ev["name"]
        pid = int(ev["packet_id"])
        d = ev["data"]
        if nm == "SectionBlocksUpdate":
            if pid != section_update_id:
                bad_packet_ids.append({"name": nm, "packet_id": pid, "expected": section_update_id})
            sec = tuple(int(v) for v in d["section"])
            ccount = int(d["cell_count"])
            section_packet_cell_counts.append(ccount)
            if sec != expected_section or ccount < 2:
                invalid_section_packets.append({"packet_id": pid, "section": list(sec), "cell_count": ccount})
            for c in d["changes"]:
                pos = (int(c["x"]), int(c["y"]), int(c["z"]))
                sid = int(c["state"])
                if pos not in expected_cells:
                    wrong_pos.append({"source": "SectionBlocksUpdate", "pos": list(pos), "state": sid, "block": c["block"]})
                    continue
                if c["block"] != expected_block or (expected_state_ids and sid not in expected_state_ids):
                    wrong_state.append({"source": "SectionBlocksUpdate", "pos": list(pos), "state": sid, "block": c["block"]})
                seen_counts[pos] = seen_counts.get(pos, 0) + 1
        elif nm == "BlockUpdate":
            if pid != block_update_id:
                bad_packet_ids.append({"name": nm, "packet_id": pid, "expected": block_update_id})
            pos = (int(d["x"]), int(d["y"]), int(d["z"]))
            sid = int(d["state"])
            single_block_updates.append({"pos": list(pos), "state": sid, "block": d["block"]})
            if pos not in expected_cells:
                wrong_pos.append({"source": "BlockUpdate", "pos": list(pos), "state": sid, "block": d["block"]})
            else:
                if d["block"] != expected_block or (expected_state_ids and sid not in expected_state_ids):
                    wrong_state.append({"source": "BlockUpdate", "pos": list(pos), "state": sid, "block": d["block"]})
                seen_counts[pos] = seen_counts.get(pos, 0) + 1
        elif nm == "BlockEvent":
            if pid != block_event_id:
                bad_packet_ids.append({"name": nm, "packet_id": pid, "expected": block_event_id})
            unexpected_block_events.append({"packet_id": pid, "pos": [d["x"], d["y"], d["z"]], "block_id": d["block_id"]})
        elif nm == "LevelChunkWithLight":
            level_chunk_resends.append({"cx": d["cx"], "cz": d["cz"]})
    missing_cells = [list(p) for p in sorted(expected_cells) if seen_counts.get(p, 0) == 0]
    duplicate_cells = [
        {"pos": list(p), "seen": seen} for p, seen in sorted(seen_counts.items()) if seen > 1
    ]
    ok = (
        len(section_packet_cell_counts) >= 1
        and not invalid_section_packets
        and not missing_cells
        and not duplicate_cells
        and not wrong_pos
        and not wrong_state
        and not unexpected_block_events
        and not level_chunk_resends
        and not bad_packet_ids
    )
    return {
        "ok": ok,
        "expected_cell_count": len(expected_cells),
        "unique_cells_seen": len(seen_counts),
        "section_packet_count": len(section_packet_cell_counts),
        "section_packet_cell_counts": section_packet_cell_counts,
        "single_block_update_count": len(single_block_updates),
        "invalid_section_packets": invalid_section_packets,
        "missing_cells": missing_cells,
        "duplicate_cells": duplicate_cells,
        "wrong_pos": wrong_pos,
        "wrong_state": wrong_state,
        "unexpected_block_events": unexpected_block_events,
        "level_chunk_resends": level_chunk_resends,
        "bad_packet_ids": bad_packet_ids,
    }


def _t7_collect_failures(label: str, report: dict[str, Any]) -> list[dict[str, Any]]:
    failures: list[dict[str, Any]] = []
    for key, val in report.items():
        if isinstance(val, dict) and "ok" in val and not val["ok"]:
            failures.append({"path": f"{label}.{key}", "kind": "assertion_failed", "detail": val})
        elif key in ("decode_errors", "client_errors", "wire_decode_errors") and val:
            failures.append({"path": f"{label}.{key}", "kind": "decode_error", "detail": val})
    return failures


def sc_t7_observer(rig: DualRig) -> dict[str, Any]:
    """Explicit opt-in live two-client T7 observer TCP assertion against Vanilla 26.4.1 & XBeichen."""
    sreg = rig.sreg
    reg_audit = audit_protocol_779_constants(sreg)
    if not sreg.packets_loaded or not reg_audit["ok"]:
        raise E2EError(f"protocol 779 packets.json audit failed: {reg_audit}")
    if not sreg.blocks_loaded:
        raise E2EError("blocks.json with properties is required for t7_observer")

    pkt_block_event = sreg.play_cb_id("minecraft:block_event")
    pkt_block_update = sreg.play_cb_id("minecraft:block_update")
    pkt_section_update = sreg.play_cb_id("minecraft:section_blocks_update")
    pkt_set_equipment = sreg.play_cb_id("minecraft:set_equipment")

    player_type_id = sreg.entity_type_id("minecraft:player")
    if player_type_id is None:
        raise E2EError("registries.json missing minecraft:player entity_type")
    oak_leaves_persistent_ids = set(sreg.resolve_block_state_ids("minecraft:oak_leaves", {"persistent": "true"}))
    oak_leaves_persistent_dry_ids = set(
        sreg.resolve_block_state_ids("minecraft:oak_leaves", {"persistent": "true", "waterlogged": "false"})
    )
    air_ids = set(sreg.resolve_block_state_ids("minecraft:air"))
    cobble_ids = set(sreg.resolve_block_state_ids("minecraft:cobblestone"))
    planks_ids = set(sreg.resolve_block_state_ids("minecraft:oak_planks"))
    if not (oak_leaves_persistent_dry_ids and air_ids and cobble_ids and planks_ids):
        raise E2EError("blocks.json missing required T7 block states (oak_leaves/air/cobblestone/oak_planks)")
    for req_item in (
        "minecraft:air",
        "minecraft:diamond_sword",
        "minecraft:diamond_chestplate",
        "minecraft:shield",
        "minecraft:cobblestone",
    ):
        if sreg.item_id(req_item) is None:
            raise E2EError(f"items.json missing required T7 item {req_item}")

    test_block = (1, STAGE_Y + 1, 2)
    test_section = (test_block[0] >> 4, test_block[1] >> 4, test_block[2] >> 4)
    multi4_cells = {(x, STAGE_Y + 1, 2) for x in range(3, 7)}
    # Two ticks of 56 cells (< 64 chunk-resend threshold per tick) => 112 > 100 uncapped cells.
    uncapped_batch1 = {(x, y, z) for x in range(3, 10) for y in (STAGE_Y + 2, STAGE_Y + 3) for z in range(2, 6)}
    uncapped_batch2 = {(x, y, z) for x in range(3, 10) for y in (STAGE_Y + 2, STAGE_Y + 3) for z in range(6, 10)}
    uncapped_all = uncapped_batch1 | uncapped_batch2
    assert len(uncapped_batch1) == 56 and len(uncapped_batch2) == 56 and len(uncapped_all) == 112

    peer_uuid_str = str(wpd.offline_player_uuid(T7_PEER_NAME))
    obs_start = (0.5, float(STAGE_Y + 1), 0.5)
    peer_start = (2.5, float(STAGE_Y + 1), 0.5)

    _reset_player(rig, "survival", obs_start[0], obs_start[1], obs_start[2], yaw=0.0, pitch=0.0)
    for ep in rig.eps:
        ep.cmd(f"setblock {test_block[0]} {STAGE_Y} {test_block[2]} minecraft:stone")
        ep.cmd(f"setblock {test_block[0]} {test_block[1]} {test_block[2]} minecraft:air")
        ep.cmd(f"fill 3 {STAGE_Y + 1} 2 10 {STAGE_Y + 3} 9 minecraft:air")
    rig.step(2, pump_s=0.08)

    peers: list[SmartWireClient] = []
    vn_report: dict[str, Any] = {}
    xb_report: dict[str, Any] = {}
    peer_eids: list[Optional[int]] = [None, None]
    extra_err_marks = (len(rig.vn_bot.extra_decode_errors), len(rig.xb_bot.extra_decode_errors))
    wire_err_marks = (len(rig.vn_bot.decode_errors), len(rig.xb_bot.decode_errors))
    try:
        for bot in (rig.vn_bot, rig.xb_bot):
            bot.enable_t7_capture()

        for ep in rig.eps:
            peer = SmartWireClient("127.0.0.1", ep.port, T7_PEER_NAME, sreg, timeout=15.0)
            peer.record_enabled = False
            peer.connect_and_join(timeout=20.0)
            peers.append(peer)

        for ep, peer in zip(rig.eps, peers):
            ep.cmd(f"gamemode survival {T7_PEER_NAME}")
            ep.cmd(f"clear {T7_PEER_NAME}")
            ep.cmd(f"tp {T7_PEER_NAME} {peer_start[0]} {peer_start[1]} {peer_start[2]} 0 0")
        for ep, obs, peer in zip(rig.eps, (rig.vn_bot, rig.xb_bot), peers):
            if not _wait_for_client_pos(peer, peer_start, observer=obs, timeout=5.0):
                raise E2EError(f"[{ep.label}] T7 peer did not settle at teleport pos {peer_start}")
        _step_with_clients(rig, peers, 6, pump_s=0.12)

        # Phase 1: Actual tracked peer identity, eid, entity type, position, zero dup AddEntity.
        phase1_pos: list[Optional[tuple[float, float, float]]] = [None, None]
        for idx, (ep, obs, peer, rep) in enumerate(zip(rig.eps, (rig.vn_bot, rig.xb_bot), peers, (vn_report, xb_report))):
            pinfo_adds = [
                e for e in obs.t7_events
                if e["name"] == "PlayerInfoUpdate"
                and (e["data"]["mask"] & wpd.PI_ADD_PLAYER) != 0
                and any(en["uuid"] == peer_uuid_str and en["name"] == T7_PEER_NAME for en in e["data"]["entries"])
            ]
            spawn_adds = [
                e for e in obs.t7_events
                if e["name"] == "AddEntity" and e["data"]["uuid"] == peer_uuid_str
            ]
            eid = int(spawn_adds[0]["data"]["id"]) if spawn_adds else None
            peer_eids[idx] = eid
            tracked = obs.t7_tracked_entities.get(eid) if eid is not None else None
            rcon_pos = _read_rcon_entity_pos(ep, T7_PEER_NAME)
            obs_pos = tuple(tracked["pos"]) if tracked is not None else None
            phase1_pos[idx] = obs_pos
            pos_err = math.dist(obs_pos, rcon_pos) if (obs_pos is not None and rcon_pos is not None) else None
            p1_ok = (
                len(pinfo_adds) == 1
                and len(spawn_adds) == 1
                and eid is not None
                and eid > 0
                and eid != obs.play.player_id
                and eid == peer.play.player_id
                and tracked is not None
                and int(tracked["entity_type"]) == player_type_id
                and int(tracked["add_count"]) == 1
                and pos_err is not None
                and pos_err <= 0.005
            )
            rep["peer_spawn"] = {
                "ok": p1_ok,
                "player_info_add_count": len(pinfo_adds),
                "add_entity_count": len(spawn_adds),
                "eid_distinct_from_observer": (eid is not None and eid != obs.play.player_id),
                "eid_matches_peer_login": (eid is not None and eid == peer.play.player_id),
                "entity_type": tracked["entity_type_name"] if tracked is not None else None,
                "tracked_pos": normalize_value(obs_pos, tol=DEFAULT_FLOAT_TOL) if obs_pos is not None else None,
                "rcon_pos": normalize_value(rcon_pos, tol=DEFAULT_FLOAT_TOL) if rcon_pos is not None else None,
                "pos_error": round(pos_err, 6) if pos_err is not None else None,
            }

        # Phase 2: Peer movement (3 x +0.12 X) independently tracked vs RCON Pos.
        move_marks = (rig.vn_bot.t7_mark(), rig.xb_bot.t7_mark())
        for _ in range(3):
            for peer in peers:
                px, py, pz = peer.last_pos
                peer.send_move_pos(px + 0.12, py, pz, on_ground=True)
            _step_with_clients(rig, peers, 2, pump_s=0.08)
        for idx, (ep, obs, mark, rep) in enumerate(zip(rig.eps, (rig.vn_bot, rig.xb_bot), move_marks, (vn_report, xb_report))):
            eid = peer_eids[idx]
            move_evs = [
                e for e in obs.t7_events[mark:]
                if e["name"] in ("MoveEntityPos", "MoveEntityPosRot", "EntityPositionSync", "TeleportEntity")
                and eid is not None
                and int(e["data"]["id"]) == eid
            ]
            dup_adds = [
                e for e in obs.t7_events[mark:]
                if e["name"] == "AddEntity" and e["data"]["uuid"] == peer_uuid_str
            ]
            tracked = obs.t7_tracked_entities.get(eid) if eid is not None else None
            rcon_pos = _read_rcon_entity_pos(ep, T7_PEER_NAME)
            obs_pos = tuple(tracked["pos"]) if tracked is not None else None
            pos_err = math.dist(obs_pos, rcon_pos) if (obs_pos is not None and rcon_pos is not None) else None
            delta_x_obs = (obs_pos[0] - phase1_pos[idx][0]) if (obs_pos is not None and phase1_pos[idx] is not None) else None
            p2_ok = (
                eid is not None
                and len(move_evs) >= 1
                and not dup_adds
                and pos_err is not None
                and pos_err <= 0.005
                and delta_x_obs is not None
                and abs(delta_x_obs - 0.36) <= 0.005
            )
            rep["peer_move"] = {
                "ok": p2_ok,
                "move_packet_count": len(move_evs),
                "move_packet_types": [e["name"] for e in move_evs],
                "dup_add_entity_count": len(dup_adds),
                "delta_x_tracked": round(delta_x_obs, 6) if delta_x_obs is not None else None,
                "tracked_pos": normalize_value(obs_pos, tol=DEFAULT_FLOAT_TOL) if obs_pos is not None else None,
                "rcon_pos": normalize_value(rcon_pos, tol=DEFAULT_FLOAT_TOL) if rcon_pos is not None else None,
                "pos_error": round(pos_err, 6) if pos_err is not None else None,
            }

        # Player ticks continue during /tick freeze. Give every mutation a
        # separate flush boundary on both servers; otherwise RCON timing alone
        # decides whether two slots share a SetEquipment packet.
        def replace_and_step(slot: str, item: str, ticks: int = 1) -> None:
            rig.cmd_both(f"item replace entity {T7_PEER_NAME} {slot} with minecraft:{item}")
            _step_with_clients(rig, peers, ticks, pump_s=0.12)

        # Phase 3a: Equip mainhand diamond_sword + chest diamond_chestplate.
        m3a = (rig.vn_bot.t7_mark(), rig.xb_bot.t7_mark())
        replace_and_step("weapon.mainhand", "diamond_sword")
        replace_and_step("armor.chest", "diamond_chestplate", 2)
        for idx, (obs, mark, rep) in enumerate(zip((rig.vn_bot, rig.xb_bot), m3a, (vn_report, xb_report))):
            eid = peer_eids[idx]
            if eid is None:
                rep["equip_main_chest"] = {"ok": False, "error": "missing peer_eid"}
            else:
                rep["equip_main_chest"] = _analyze_t7_equipment_window(
                    obs.t7_events[mark:],
                    eid,
                    {0: ("minecraft:diamond_sword", 1), 4: ("minecraft:diamond_chestplate", 1)},
                )

        # Phase 3b: Equip offhand shield (must not clobber observer local offhand slot 40/45).
        m3b = (rig.vn_bot.t7_mark(), rig.xb_bot.t7_mark())
        clobber_marks = (
            len(rig.vn_bot.t7_peer_local_offhand_clobbers),
            len(rig.xb_bot.t7_peer_local_offhand_clobbers),
        )
        replace_and_step("weapon.offhand", "shield", 3)
        for idx, (obs, mark, cmark, rep) in enumerate(zip((rig.vn_bot, rig.xb_bot), m3b, clobber_marks, (vn_report, xb_report))):
            eid = peer_eids[idx]
            if eid is None:
                rep["equip_offhand"] = {"ok": False, "error": "missing peer_eid"}
            else:
                rep["equip_offhand"] = _analyze_t7_equipment_window(
                    obs.t7_events[mark:],
                    eid,
                    {1: ("minecraft:shield", 1)},
                    offhand_clobbers=obs.t7_peer_local_offhand_clobbers[cmark:],
                )

        # Phase 3c: Clear mainhand, chest, offhand back to minecraft:air (count 0).
        m3c = (rig.vn_bot.t7_mark(), rig.xb_bot.t7_mark())
        for slot in ("weapon.mainhand", "armor.chest", "weapon.offhand"):
            replace_and_step(slot, "air")
        for idx, (obs, mark, rep) in enumerate(zip((rig.vn_bot, rig.xb_bot), m3c, (vn_report, xb_report))):
            eid = peer_eids[idx]
            if eid is None:
                rep["clear_equipment"] = {"ok": False, "error": "missing peer_eid"}
            else:
                res_clear = _analyze_t7_equipment_window(
                    obs.t7_events[mark:],
                    eid,
                    {0: ("minecraft:air", 0), 1: ("minecraft:air", 0), 4: ("minecraft:air", 0)},
                )
                tracked = obs.t7_tracked_entities.get(eid, {})
                eq_after = tracked.get("equipment", {})
                cleared_ok = all(
                    eq_after.get(sname, {}).get("item") == "minecraft:air"
                    and eq_after.get(sname, {}).get("count") == 0
                    for sname in ("mainhand", "offhand", "chest")
                )
                res_clear["tracked_after"] = {
                    sname: eq_after.get(sname) for sname in ("mainhand", "offhand", "chest")
                }
                res_clear["tracked_all_cleared"] = cleared_ok
                res_clear["ok"] = bool(res_clear["ok"] and cleared_ok)
                rep["clear_equipment"] = res_clear

        # Phase 4a: Single-cell RCON setblock oak_leaves[persistent=true] -> BlockUpdate (ID 9).
        tx, ty, tz = test_block
        m4a = (rig.vn_bot.t7_mark(), rig.xb_bot.t7_mark())
        for ep in rig.eps:
            ep.cmd(f"setblock {tx} {ty} {tz} minecraft:oak_leaves[persistent=true]")
        _step_with_clients(rig, peers, 3, pump_s=0.12)
        for ep, obs, mark, rep in zip(rig.eps, (rig.vn_bot, rig.xb_bot), m4a, (vn_report, xb_report)):
            res_4a = _analyze_t7_single_block_window(
                obs.t7_events[mark:],
                test_block,
                "minecraft:oak_leaves",
                oak_leaves_persistent_dry_ids or oak_leaves_persistent_ids,
                {"persistent": "true", "waterlogged": "false"},
                pkt_block_update,
                pkt_section_update,
                pkt_block_event,
            )
            rcon_ok, rcon_msg = _rcon_block_matches(ep, tx, ty, tz, "minecraft:oak_leaves[persistent=true,waterlogged=false]")
            res_4a["rcon_ok"] = rcon_ok
            res_4a["rcon_reply"] = rcon_msg
            res_4a["ok"] = bool(res_4a["ok"] and rcon_ok)
            rep["single_setblock_leaves"] = res_4a

        # Phase 4b: Peer breaks oak_leaves (survival) -> BlockUpdate(air, ID 9).
        for peer in peers:
            ls.aim_at_top(peer, tx, STAGE_Y, tz)
        _step_with_clients(rig, peers, 1, pump_s=0.05)
        m4b = (rig.vn_bot.t7_mark(), rig.xb_bot.t7_mark())
        peer_ack_marks = [len(p.play.block_changed_acks) for p in peers]
        break_seqs = [
            peer.send_player_action(wpd.PLAYER_ACTION_START_DESTROY_BLOCK, tx, ty, tz, direction=1)
            for peer in peers
        ]
        # 24 ticks in 4 chunks covers both 6-tick and 20-tick bare-hand leaves break timings.
        for _ in range(4):
            _step_with_clients(rig, peers, 6, pump_s=0.05)
        stop_seqs = [
            peer.send_player_action(wpd.PLAYER_ACTION_STOP_DESTROY_BLOCK, tx, ty, tz, direction=1)
            for peer in peers
        ]
        _step_with_clients(rig, peers, 3, pump_s=0.12)
        for ep, obs, peer, mark, amark, s_start, s_stop, rep in zip(
            rig.eps, (rig.vn_bot, rig.xb_bot), peers, m4b, peer_ack_marks, break_seqs, stop_seqs, (vn_report, xb_report)
        ):
            res_4b = _analyze_t7_single_block_window(
                obs.t7_events[mark:],
                test_block,
                "minecraft:air",
                air_ids,
                {},
                pkt_block_update,
                pkt_section_update,
                pkt_block_event,
            )
            rcon_ok, rcon_msg = _rcon_block_matches(ep, tx, ty, tz, "minecraft:air")
            acks = peer.play.block_changed_acks[amark:]
            res_4b["peer_acks_seen"] = len(acks)
            res_4b["peer_acked_break_seq"] = (s_start in acks or s_stop in acks)
            res_4b["rcon_ok"] = rcon_ok
            res_4b["rcon_reply"] = rcon_msg
            res_4b["ok"] = bool(res_4b["ok"] and rcon_ok and len(acks) > 0)
            rep["single_break_leaves"] = res_4b

        # Phase 4c: Equip cobblestone 4 (SetEquipment check) + peer USE_ITEM_ON -> BlockUpdate(cobblestone, ID 9).
        m4c_eq = (rig.vn_bot.t7_mark(), rig.xb_bot.t7_mark())
        for ep in rig.eps:
            ep.cmd(f"item replace entity {T7_PEER_NAME} weapon.mainhand with minecraft:cobblestone 4")
        _step_with_clients(rig, peers, 2, pump_s=0.1)
        for peer in peers:
            peer.send_set_carried_item(0)
        _step_with_clients(rig, peers, 1, pump_s=0.05)
        for idx, (obs, mark, rep) in enumerate(zip((rig.vn_bot, rig.xb_bot), m4c_eq, (vn_report, xb_report))):
            eid = peer_eids[idx]
            if eid is None:
                rep["equip_cobblestone"] = {"ok": False, "error": "missing peer_eid"}
            else:
                rep["equip_cobblestone"] = _analyze_t7_equipment_window(
                    obs.t7_events[mark:],
                    eid,
                    {0: ("minecraft:cobblestone", 4)},
                )

        m4c_pl = (rig.vn_bot.t7_mark(), rig.xb_bot.t7_mark())
        place_ack_marks = [len(p.play.block_changed_acks) for p in peers]
        place_seqs = [
            peer.send_use_item_on(tx, STAGE_Y, tz, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
            for peer in peers
        ]
        _step_with_clients(rig, peers, 3, pump_s=0.12)
        for ep, obs, peer, mark, amark, pseq, rep in zip(
            rig.eps, (rig.vn_bot, rig.xb_bot), peers, m4c_pl, place_ack_marks, place_seqs, (vn_report, xb_report)
        ):
            res_4c = _analyze_t7_single_block_window(
                obs.t7_events[mark:],
                test_block,
                "minecraft:cobblestone",
                cobble_ids,
                {},
                pkt_block_update,
                pkt_section_update,
                pkt_block_event,
            )
            rcon_ok, rcon_msg = _rcon_block_matches(ep, tx, ty, tz, "minecraft:cobblestone")
            acks = peer.play.block_changed_acks[amark:]
            res_4c["peer_acks_seen"] = len(acks)
            res_4c["peer_acked_place_seq"] = pseq in acks
            res_4c["rcon_ok"] = rcon_ok
            res_4c["rcon_reply"] = rcon_msg
            res_4c["ok"] = bool(res_4c["ok"] and rcon_ok and len(acks) > 0)
            rep["single_place_cobblestone"] = res_4c

        # Ordered 3-step sequence at test_block across Phases 4a..4c.
        for obs, mstart, rep in zip((rig.vn_bot, rig.xb_bot), m4a, (vn_report, xb_report)):
            seq_blocks = [
                {
                    "packet_id": int(e["packet_id"]),
                    "block": e["data"]["block"],
                    "state": int(e["data"]["state"]),
                }
                for e in obs.t7_events[mstart:]
                if e["name"] == "BlockUpdate"
                and (int(e["data"]["x"]), int(e["data"]["y"]), int(e["data"]["z"])) == test_block
            ]
            rep["test_block_sequence"] = {
                "ok": (
                    len(seq_blocks) == 3
                    and [s["block"] for s in seq_blocks] == ["minecraft:oak_leaves", "minecraft:air", "minecraft:cobblestone"]
                    and all(s["packet_id"] == pkt_block_update for s in seq_blocks)
                ),
                "events": seq_blocks,
            }

        # Phase 4d: Legitimate multi-cell same-section fill (4 cells) -> SectionBlocksUpdate (ID 87).
        m4d = (rig.vn_bot.t7_mark(), rig.xb_bot.t7_mark())
        for ep in rig.eps:
            ep.cmd(f"fill 3 {STAGE_Y + 1} 2 6 {STAGE_Y + 1} 2 minecraft:cobblestone")
        _step_with_clients(rig, peers, 3, pump_s=0.12)
        for obs, mark, rep in zip((rig.vn_bot, rig.xb_bot), m4d, (vn_report, xb_report)):
            rep["multi_section_update_4"] = _analyze_t7_multi_block_window(
                obs.t7_events[mark:],
                multi4_cells,
                cobble_ids,
                "minecraft:cobblestone",
                test_section,
                pkt_block_update,
                pkt_section_update,
                pkt_block_event,
            )

        # Phase 4e: Uncapped >100-cell multi-cell check (2 ticks x 56 cells = 112 cells > 100).
        m4e = (rig.vn_bot.t7_mark(), rig.xb_bot.t7_mark())
        for ep in rig.eps:
            ep.cmd(f"fill 3 {STAGE_Y + 2} 2 9 {STAGE_Y + 3} 5 minecraft:oak_planks")
        _step_with_clients(rig, peers, 2, pump_s=0.12)
        for ep in rig.eps:
            ep.cmd(f"fill 3 {STAGE_Y + 2} 6 9 {STAGE_Y + 3} 9 minecraft:oak_planks")
        _step_with_clients(rig, peers, 3, pump_s=0.12)
        for obs, mark, rep in zip((rig.vn_bot, rig.xb_bot), m4e, (vn_report, xb_report)):
            res_4e = _analyze_t7_multi_block_window(
                obs.t7_events[mark:],
                uncapped_all,
                planks_ids,
                "minecraft:oak_planks",
                test_section,
                pkt_block_update,
                pkt_section_update,
                pkt_block_event,
            )
            seq_monotonic = (
                len(obs.t7_events) == obs.t7_event_total
                and [e["seq"] for e in obs.t7_events] == list(range(obs.t7_event_total))
            )
            res_4e["uncapped_event_total"] = obs.t7_event_total
            res_4e["uncapped_seq_monotonic"] = seq_monotonic
            res_4e["ok"] = bool(res_4e["ok"] and seq_monotonic and res_4e["unique_cells_seen"] == 112)
            rep["uncapped_multi_112"] = res_4e
            rep["decode_errors"] = list(obs.t7_decode_errors)
            err_mark = extra_err_marks[0] if obs is rig.vn_bot else extra_err_marks[1]
            werr_mark = wire_err_marks[0] if obs is rig.vn_bot else wire_err_marks[1]
            rep["client_errors"] = list(obs.extra_decode_errors[err_mark:])
            rep["wire_decode_errors"] = list(obs.decode_errors[werr_mark:])
    finally:
        for bot in (rig.vn_bot, rig.xb_bot):
            bot.disable_t7_capture()
        for peer in peers:
            try:
                peer.close()
            except Exception:
                pass
        for ep in rig.eps:
            try:
                ep.cmd(f"fill 3 {STAGE_Y + 1} 2 10 {STAGE_Y + 3} 9 minecraft:air")
                ep.cmd(f"setblock {test_block[0]} {test_block[1]} {test_block[2]} minecraft:air")
                ep.cmd("kill @e[type=item]")
            except Exception:
                pass
        rig.step(2, pump_s=0.05)

    def _norm_for_diff(rep: dict[str, Any], obs_eid: int, peer_eid: Optional[int]) -> dict[str, Any]:
        eid_map = {peer_eid: "peer"} if peer_eid is not None else {}

        def norm_obj(obj: Any) -> Any:
            if isinstance(obj, dict):
                out: dict[str, Any] = {}
                for k, v in obj.items():
                    if k == "entity_id" and isinstance(v, int):
                        out[k] = remap_entity_id(v, obs_eid, eid_map)
                    else:
                        out[k] = norm_obj(v)
                return out
            if isinstance(obj, list):
                return [norm_obj(x) for x in obj]
            return obj

        return {
            k: norm_obj(v)
            for k, v in rep.items()
            if k not in ("decode_errors", "client_errors", "wire_decode_errors")
        }

    failures = _t7_collect_failures("vanilla", vn_report) + _t7_collect_failures("xbeichen", xb_report)
    cmp_vn = _norm_for_diff(vn_report, rig.vn_bot.play.player_id, peer_eids[0])
    cmp_xb = _norm_for_diff(xb_report, rig.xb_bot.play.player_id, peer_eids[1])
    parity_diffs = diff_dicts("t7_observer", cmp_vn, cmp_xb, limit=120)
    diffs = failures + parity_diffs
    res = _result("t7_observer", vn_report, xb_report, diffs, [])
    res["protocol_779_registry_audit"] = reg_audit
    return res


OPTIONAL_SCENARIO_FNS: dict[str, Callable[[DualRig], dict[str, Any]]] = {
    "t7_observer": sc_t7_observer,
}


# ---------------------------------------------------------------------------
# Offline self-test
# ---------------------------------------------------------------------------


def _build_section_blocks_update_payload(sx: int, sy: int, sz: int, changes: list[tuple[int, int, int, int]]) -> bytes:
    w = wpd.PacketWriter()
    packed = ((sx & 0x3FFFFF) << 42) | ((sz & 0x3FFFFF) << 20) | (sy & 0xFFFFF)
    w.write_bytes(struct.pack(">Q", packed))
    w.write_varint(len(changes))
    for lx, ly, lz, st in changes:
        rel = ((lx & 0xF) << 8) | ((lz & 0xF) << 4) | (ly & 0xF)
        w.write_varlong((st << 12) | rel)
    return w.to_bytes()


def _build_commands_payload() -> bytes:
    w = wpd.PacketWriter()
    w.write_varint(3)
    # 0: root -> [1]
    w.write_u8(0)
    w.write_varint(1)
    w.write_varint(1)
    # 1: literal "tp" (executable) -> [2]
    w.write_u8(1 | 0x04)
    w.write_varint(1)
    w.write_varint(2)
    w.write_str("tp")
    # 2: argument "target" parser=12 (entity), flags=1 (single), executable, suggestion=0
    w.write_u8(2 | 0x04 | 0x10)
    w.write_varint(0)
    w.write_str("target")
    w.write_varint(12)
    w.write_u8(1)
    w.write_varint(0)
    # root_index = 0
    w.write_varint(0)
    return w.to_bytes()


def _build_merchant_offers_payload() -> bytes:
    w = wpd.PacketWriter()
    w.write_varint(3)  # container_id
    w.write_varint(1)  # 1 offer
    w.write_varint(5)  # base_cost_a item_id
    w.write_varint(2)  # count
    w.write_varint(0)  # empty exact predicate
    w.write_varint(1)  # result count
    w.write_varint(7)  # result item_id
    w.write_varint(0)  # added comps
    w.write_varint(0)  # removed comps
    w.write_bool(False)  # no cost_b
    w.write_u8(0)  # not exhausted
    w.write_i32_be(1)  # uses
    w.write_i32_be(12)  # max_uses
    w.write_i32_be(5)  # xp
    w.write_i32_be(0)  # special_price_diff
    w.write_f32_be(0.05)  # price_multiplier
    w.write_i32_be(0)  # demand
    w.write_varint(2)  # villager_level
    w.write_varint(15)  # villager_xp
    w.write_bool(True)  # show_progress
    w.write_bool(True)  # can_restock
    return w.to_bytes()


def run_self_test() -> None:
    # 1. Float tolerance & recursive normalization
    assert values_equal(1.0, 1.000005, 1e-5)
    assert not values_equal(1.0, 1.001, 1e-5)
    assert values_equal({"a": [0.0, 1.0]}, {"a": [1e-7, 1.000001]}, 1e-5)
    diffs = diff_dicts("m", {"a": 1, "b": 2}, {"a": 1, "c": 3})
    assert len(diffs) == 2

    # 2. SectionBlocksUpdate roundtrip (negative section coords!)
    sec_bytes = _build_section_blocks_update_payload(-2, -1, 3, [(1, 2, 3, 42), (15, 0, 14, 99)])
    sec = parse_section_blocks_update(sec_bytes)
    assert sec["section"] == (-2, -1, 3)
    assert sec["changes"][0] == {"x": -31, "y": -14, "z": 51, "state": 42}
    assert sec["changes"][1] == {"x": -17, "y": -16, "z": 62, "state": 99}

    # 3. Commands tree decoder + subtree summary
    cmd_tree = parse_commands(_build_commands_payload())
    assert cmd_tree["node_count"] == 3
    assert cmd_tree["root_commands"] == ["tp"]
    sub = command_subtree_summary(cmd_tree, "tp")
    assert sub is not None and sub["node_count"] == 2 and sub["executable"] == 2
    assert sub["args"] == ["target:p12"]

    # 4. MerchantOffers decoder
    reg = wpd.get_registry(wpd.DEFAULT_VANILLA_DATA)
    mo = parse_merchant_offers(_build_merchant_offers_payload(), reg)
    assert mo["container_id"] == 3 and len(mo["offers"]) == 1
    assert mo["offers"][0]["max_uses"] == 12 and mo["villager_level"] == 2
    assert mo["show_progress"] is True and mo["can_restock"] is True

    # 5. BlockEvent + EntityId remapping + parse_scenarios
    w = wpd.PacketWriter()
    w.write_position(10, 64, -5)
    w.write_u8(1)
    w.write_u8(2)
    w.write_varint(33)
    be = parse_block_event(w.to_bytes())
    assert be == {"x": 10, "y": 64, "z": -5, "b0": 1, "b1": 2, "block_id": 33}
    assert remap_entity_id(42, 42, {}) == "player"
    assert remap_entity_id(99, 42, {99: "zombie#1"}) == "zombie#1"
    assert parse_scenarios("all") == SCENARIO_NAMES
    assert parse_scenarios("metadata_variants,tracking_order") == ["metadata_variants", "tracking_order"]

    # 6. CLI defaults + SmartRegistry loading if vanilla-data exists
    parsed_defaults = parse_args([])
    assert parsed_defaults.vanilla_data == wpd.DEFAULT_VANILLA_DATA
    if os.path.isfile(DEFAULT_VANILLA_JAR):
        assert parsed_defaults.vanilla_jar == DEFAULT_VANILLA_JAR
    else:
        assert parsed_defaults.vanilla_jar is None
    parsed_override = parse_args(["--vanilla-jar", "/tmp/custom.jar", "--vanilla-data", "/tmp/custom-data"])
    assert parsed_override.vanilla_jar == "/tmp/custom.jar"
    assert parsed_override.vanilla_data == "/tmp/custom-data"
    if os.path.isdir(wpd.DEFAULT_VANILLA_DATA):
        sreg = SmartRegistry(wpd.DEFAULT_VANILLA_DATA)
        assert sreg.block_name_for_state(0) == "minecraft:air"
        assert sreg.menu_name(0).startswith("minecraft:") or sreg.menu_name(0).startswith("menu#")

    # 7. T7 strict decoders, synthetic registry loading & fail-closed window analyzers (no external paths)
    import tempfile
    with tempfile.TemporaryDirectory() as td:
        ddata = os.path.join(td, "data")
        os.makedirs(ddata, exist_ok=True)
        with open(os.path.join(ddata, "packets.json"), "w", encoding="utf-8") as fh:
            json.dump({
                "configuration": {"clientbound": {"minecraft:commands": {"protocol_id": CONFIG_CB_COMMANDS}}},
                "play": {"clientbound": {
                    "minecraft:add_entity": {"protocol_id": wpd.PLAY_CB_ADD_ENTITY},
                    "minecraft:add_entity_motion": {"protocol_id": PLAY_CB_ADD_ENTITY_MOTION},
                    "minecraft:block_changed_ack": {"protocol_id": wpd.PLAY_CB_BLOCK_CHANGED_ACK},
                    "minecraft:block_entity_data": {"protocol_id": PLAY_CB_BLOCK_ENTITY_DATA},
                    "minecraft:block_event": {"protocol_id": PLAY_CB_BLOCK_EVENT},
                    "minecraft:block_update": {"protocol_id": wpd.PLAY_CB_BLOCK_UPDATE},
                    "minecraft:commands": {"protocol_id": PLAY_CB_COMMANDS},
                    "minecraft:container_set_slot": {"protocol_id": wpd.PLAY_CB_CONTAINER_SET_SLOT},
                    "minecraft:disguised_chat": {"protocol_id": PLAY_CB_DISGUISED_CHAT},
                    "minecraft:entity_position_sync": {"protocol_id": wpd.PLAY_CB_ENTITY_POSITION_SYNC},
                    "minecraft:level_chunk_with_light": {"protocol_id": wpd.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT},
                    "minecraft:merchant_offers": {"protocol_id": PLAY_CB_MERCHANT_OFFERS},
                    "minecraft:move_entity_pos": {"protocol_id": wpd.PLAY_CB_MOVE_ENTITY_POS},
                    "minecraft:move_entity_pos_rot": {"protocol_id": wpd.PLAY_CB_MOVE_ENTITY_POS_ROT},
                    "minecraft:player_info_remove": {"protocol_id": wpd.PLAY_CB_PLAYER_INFO_REMOVE},
                    "minecraft:player_info_update": {"protocol_id": wpd.PLAY_CB_PLAYER_INFO_UPDATE},
                    "minecraft:player_position": {"protocol_id": wpd.PLAY_CB_PLAYER_POSITION},
                    "minecraft:remove_entities": {"protocol_id": wpd.PLAY_CB_REMOVE_ENTITIES},
                    "minecraft:section_blocks_update": {"protocol_id": PLAY_CB_SECTION_BLOCKS_UPDATE},
                    "minecraft:set_equipment": {"protocol_id": wpd.PLAY_CB_SET_EQUIPMENT},
                    "minecraft:set_player_inventory": {"protocol_id": wpd.PLAY_CB_SET_PLAYER_INVENTORY},
                    "minecraft:system_chat": {"protocol_id": wpd.PLAY_CB_SYSTEM_CHAT},
                    "minecraft:teleport_entity": {"protocol_id": wpd.PLAY_CB_TELEPORT_ENTITY},
                }},
            }, fh)
        with open(os.path.join(ddata, "blocks.json"), "w", encoding="utf-8") as fh:
            json.dump({
                "state_fields": ["props"],
                "blocks": [
                    {"name": "minecraft:air", "state_min": 0, "state_max": 0, "default_state": 0, "property_keys": []},
                    {"name": "minecraft:oak_leaves", "state_min": 1, "state_max": 2, "default_state": 2, "property_keys": ["persistent", "waterlogged"]},
                ],
                "states": [[[]], [["true", "false"]], [["false", "false"]]],
            }, fh)
        syn_reg = SmartRegistry(td)
        assert syn_reg.packets_loaded and audit_protocol_779_constants(syn_reg)["ok"]
        assert syn_reg.play_cb_id("minecraft:block_event") == 8
        assert syn_reg.play_cb_id("minecraft:block_update") == 9
        assert syn_reg.play_cb_id("minecraft:section_blocks_update") == 87
        assert syn_reg.play_cb_id("minecraft:set_equipment") == 105
        assert syn_reg.resolve_block_state_ids("minecraft:oak_leaves", {"persistent": "true", "waterlogged": "false"}) == [1]
        assert syn_reg.block_state_spec(1) == "minecraft:oak_leaves[persistent=true,waterlogged=false]"

    t7_vreg = wpd.VanillaRegistry(None)
    t7_vreg.item_names[1073] = "minecraft:diamond_sword"
    t7_vreg.item_ids["minecraft:diamond_sword"] = 1073
    w_eq = wpd.PacketWriter()
    w_eq.write_varint(42)
    w_eq.write_u8(0 | 0x80)  # mainhand + continue
    w_eq.write_varint(1)
    w_eq.write_varint(1073)
    w_eq.write_varint(0)
    w_eq.write_varint(0)
    w_eq.write_u8(4)  # chest (end)
    w_eq.write_varint(0)  # empty (air)
    eq_ok = parse_set_equipment_strict(w_eq.to_bytes(), t7_vreg)
    assert eq_ok["entity_id"] == 42 and len(eq_ok["entries"]) == 2
    assert eq_ok["entries"][1]["item"] == "minecraft:air" and eq_ok["entries"][1]["count"] == 0
    w_eq_dup = wpd.PacketWriter()
    w_eq_dup.write_varint(42)
    w_eq_dup.write_u8(0 | 0x80)
    w_eq_dup.write_varint(0)
    w_eq_dup.write_u8(0)
    w_eq_dup.write_varint(0)
    try:
        parse_set_equipment_strict(w_eq_dup.to_bytes(), t7_vreg)
        raise AssertionError("duplicate SetEquipment slot must raise DecodeError")
    except DecodeError:
        pass

    sec_strict = parse_section_blocks_update_strict(sec_bytes)
    assert len(sec_strict["changes"]) == 2
    try:
        parse_section_blocks_update_strict(
            _build_section_blocks_update_payload(0, 12, 0, [(1, 2, 3, 14), (1, 2, 3, 14)])
        )
        raise AssertionError("duplicate SectionBlocksUpdate cell must raise DecodeError")
    except DecodeError:
        pass

    w_mv = wpd.PacketWriter()
    w_mv.write_varint(7)
    w_mv.write_varint(1)  # on_ground=True, step_count=0
    w_mv.write_i16_be(492)
    w_mv.write_i16_be(0)
    w_mv.write_i16_be(0)
    mv_ok = parse_move_entity_delta_strict(w_mv.to_bytes(), has_rot=False)
    assert mv_ok["id"] == 7 and mv_ok["steps"] == [(492, 0, 0)]
    pos_after = _apply_vec_delta_step((2.5, 201.0, 0.5), 492, 0, 0)
    assert abs(pos_after[0] - 2.6201171875) < 1e-9

    assert parse_scenarios("t7_observer") == ["t7_observer"]
    eq_fail = _analyze_t7_equipment_window(
        [{"packet_id": 105, "name": "SetEquipment", "data": eq_ok}],
        42,
        {0: ("minecraft:diamond_sword", 1), 4: ("minecraft:diamond_chestplate", 1)},
    )
    assert not eq_fail["ok"] and len(eq_fail["wrong_entries"]) == 1 and len(eq_fail["missing_entries"]) == 1
    bu_fail = _analyze_t7_single_block_window(
        [{"packet_id": 8, "name": "BlockEvent", "data": {"x": 1, "y": 201, "z": 2, "block_id": 1}}],
        (1, 201, 2),
        "minecraft:oak_leaves",
        {292},
        {"persistent": "true", "waterlogged": "false"},
        9,
        87,
        8,
    )
    assert not bu_fail["ok"] and len(bu_fail["unexpected_block_events"]) == 1
    sec_for_single = _analyze_t7_single_block_window(
        [{
            "packet_id": 87,
            "name": "SectionBlocksUpdate",
            "data": {"section": [0, 12, 0], "cell_count": 1, "changes": [{"x": 1, "y": 201, "z": 2}]},
        }],
        (1, 201, 2),
        "minecraft:oak_leaves",
        {292},
        {"persistent": "true", "waterlogged": "false"},
        9,
        87,
        8,
    )
    assert not sec_for_single["ok"] and len(sec_for_single["unexpected_section_updates"]) == 1

    print(
        "PASS smart_vanilla_wire_diff --self-test: normalization, diff_dicts, "
        "SectionBlocksUpdate, Commands, MerchantOffers, BlockEvent, SmartRegistry, T7"
    )


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_scenarios(raw: str) -> list[str]:
    text = (raw or "all").strip()
    if not text or text.lower() == "all":
        return list(SCENARIO_NAMES)
    valid = {**SCENARIO_FNS, **OPTIONAL_SCENARIO_FNS}
    names = [s.strip() for s in text.split(",") if s.strip()]
    for n in names:
        if n not in valid:
            raise ValueError(
                f"unknown scenario {n!r}; valid: {', '.join(SCENARIO_NAMES + OPTIONAL_SCENARIO_NAMES)}"
            )
    return names


DEFAULT_VANILLA_JAR = os.path.join(
    os.path.dirname(wpd.DEFAULT_VANILLA_DATA),
    ".vanilla-cache",
    "26.4.1",
    "server-26.4.1.jar",
)


def default_vanilla_jar() -> Optional[str]:
    if os.path.isfile(DEFAULT_VANILLA_JAR):
        return DEFAULT_VANILLA_JAR
    return None


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="Live Vanilla 26.4.1 vs XBeichen packet-by-packet wire-diff harness (protocol 779)"
    )
    ap.add_argument(
        "--vanilla-jar",
        metavar="JAR",
        default=default_vanilla_jar(),
        help=f"Vanilla 26.4.1 server jar (default: {DEFAULT_VANILLA_JAR} if present)",
    )
    ap.add_argument("--java-bin", default=ls.DEFAULT_JAVA_BIN, help="Java binary for --vanilla-jar")
    ap.add_argument("--xbeichen", metavar="BIN", default=None, help="XBeichen server binary")
    ap.add_argument(
        "--vanilla-data",
        default=wpd.DEFAULT_VANILLA_DATA,
        help=f"vanilla-data directory (default: {wpd.DEFAULT_VANILLA_DATA})",
    )
    ap.add_argument(
        "--scenarios",
        default="all",
        help="all (original 10 baseline scenarios) or comma-separated scenario names (incl. opt-in t7_observer)",
    )
    ap.add_argument(
        "--t7-observer",
        action="store_true",
        help="opt in to live two-client T7 observer TCP assertions (appends t7_observer)",
    )
    ap.add_argument("--seed", type=int, default=ls.DEFAULT_SEED, help="flat world seed")
    ap.add_argument("--json-out", default=None, help="write structured JSON report to this path")
    ap.add_argument("--self-test", action="store_true", help="run offline decoder/normalization tests")
    return ap.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        run_self_test()
        return 0
    if not args.vanilla_jar or not args.xbeichen:
        print("error: --vanilla-jar and --xbeichen are required (or --self-test)", file=sys.stderr)
        return 2
    for flag, path in (("--vanilla-jar", args.vanilla_jar), ("--xbeichen", args.xbeichen)):
        if not os.path.isfile(path):
            print(f"error: {flag} not found: {path}", file=sys.stderr)
            return 2
    if not os.path.isdir(args.vanilla_data):
        print(f"error: vanilla-data directory not found: {args.vanilla_data}", file=sys.stderr)
        return 2
    try:
        names = parse_scenarios(args.scenarios)
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    if args.t7_observer and "t7_observer" not in names:
        names.append("t7_observer")

    sreg = SmartRegistry(args.vanilla_data)
    vn: Optional[ls.Endpoint] = None
    xb: Optional[ls.Endpoint] = None
    results: list[dict[str, Any]] = []
    launch_error: Optional[str] = None
    try:
        print(f"Launching Vanilla 26.4.1 ({args.vanilla_jar}) and XBeichen ({args.xbeichen})...", flush=True)
        vn = ls.launch_vanilla(args.vanilla_jar, args.seed, smp=False, java_bin=args.java_bin)
        xb = ls.launch_xbeichen(args.xbeichen, args.vanilla_data, smp=False, seed=args.seed)
        _connect_smart_bot(vn, sreg)
        _connect_smart_bot(xb, sreg)
        rig = DualRig(vn, xb, sreg)
        _setup_stage(rig)
        for name in names:
            t0 = time.monotonic()
            try:
                if name == "t7_observer":
                    res = sc_t7_observer(rig)
                else:
                    res = SCENARIO_FNS[name](rig)
            except Exception as exc:
                res = {
                    "scenario": name,
                    "status": "ERROR",
                    "diff_count": 0,
                    "diffs": [],
                    "notes": [],
                    "error": f"{type(exc).__name__}: {exc}",
                }
            res["elapsed_s"] = round(time.monotonic() - t0, 2)
            results.append(res)
            tag = res["status"]
            extra = f"({res['diff_count']} diffs)" if tag == "DIFF" else (res.get("error", "") if tag == "ERROR" else "")
            print(f"{tag:5s} {name:26s} {res['elapsed_s']:5.2f}s {extra}", flush=True)
    except Exception as exc:
        launch_error = f"{type(exc).__name__}: {exc}"
        print(f"FATAL: {launch_error}", file=sys.stderr)
    finally:
        for ep in (vn, xb):
            if ep is not None:
                ep.close()

    summary = {
        "total": len(results),
        "pass": sum(1 for r in results if r["status"] == "PASS"),
        "diff": sum(1 for r in results if r["status"] == "DIFF"),
        "error": sum(1 for r in results if r["status"] == "ERROR"),
        "total_diffs": sum(r.get("diff_count", 0) for r in results),
    }
    report: dict[str, Any] = {
        "timestamp_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "protocol": PROTOCOL_779,
        "summary": summary,
        "vanilla_jar": os.path.abspath(args.vanilla_jar),
        "xbeichen": os.path.abspath(args.xbeichen),
        "scenarios": results,
    }
    if launch_error:
        report["launch_error"] = launch_error
    if args.json_out:
        parent = os.path.dirname(os.path.abspath(args.json_out))
        if parent:
            os.makedirs(parent, exist_ok=True)
        with open(args.json_out, "w", encoding="utf-8") as fh:
            json.dump(report, fh, indent=2)
            fh.write("\n")
        print(f"JSON report written to {args.json_out}")
    print(
        f"smart_vanilla_wire_diff: {summary['pass']} pass, {summary['diff']} diff, "
        f"{summary['error']} error ({summary['total_diffs']} total diffs)"
    )
    if launch_error or summary["error"]:
        return 2
    if summary["diff"]:
        return 1
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except E2EError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        raise SystemExit(1)
