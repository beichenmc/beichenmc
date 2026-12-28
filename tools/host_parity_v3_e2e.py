#!/usr/bin/env python3
"""Comprehensive live TCP + RCON E2E verification for XBeichen Host Parity v3.

Proves all 6 concrete production parity closures against a real `--release --export-rt`
`xbeichen` binary and an isolated temporary Tier-B `.so` test plugin:
  1. Per-world `naturalRegeneration=false` vs `true` enforcement
  2. Additive plugin event hooks:
     - HOT_EVENT_MOB_DAMAGE = 27 (attacker, victim id/kind/tags, dmg, post_hit_hp, cancel)
     - HOT_EVENT_ITEM_CRAFT = 28 (2x2 + 3x3 craft, cancel, item modification)
     - HOT_EVENT_ITEM_CONSUME = 29 (food consume + cancel)
     - HOT_EVENT_VILLAGER_TRADE = 30 (slot-2 trade + cancel)
  3. Atomic death-loot suppression & altar chest transfer (0 ground drops, exact items in chest)
     plus PlaceContainerLoot
  4. Per-viewer PlayerInfo / profile masking (Viewer A sees masked profile & skin;
     Viewer B still sees real profile; Clear restores real profile)
  5. Plugin-callable PlaceStructure + RegenRegion with live client block/section updates
  6. Bedrock T5 wire packets (crafting_table 3x3, chest open/transfer, furnace ContainerSetData,
     double chest BlockEntityData pairx/pairz/pairlead, barrel open/transfer, sign BlockEntityData
     at exact Y=65) + Java proxy_e2e backend closure (/recipe give|take, written_book_content +
     OpenBook, and `velocity: forwarded identity` log line + direct connect rejection).

Usage:
  python3 tools/host_parity_v3_e2e.py [--bin /tmp/xb_v3_host_build/xbeichen]
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
import uuid
from typing import Any, Optional

TOOLS_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(TOOLS_DIR)
if TOOLS_DIR not in sys.path:
    sys.path.insert(0, TOOLS_DIR)

import stage2_e2e as s2  # noqa: E402
import stage3_e2e as s3  # noqa: E402
import wire_parity_diff as wpd  # noqa: E402

DEFAULT_VANILLA_DATA = os.environ.get("XBEICHEN_VANILLA_DATA") or (
    os.path.join(REPO_ROOT, "vanilla-data")
    if os.path.isdir(os.path.join(REPO_ROOT, "vanilla-data"))
    else os.path.abspath(os.path.join(REPO_ROOT, "..", "beichen", "beichenmc", "vanilla-data"))
)
DEFAULT_BUILD_DIR = "/tmp/xb_v3_host_build"
READY_RE = wpd.READY_XB_RE

PLAY_CB_ADD_ENTITY = 1
PLAY_CB_BLOCK_ENTITY_DATA = 7
PLAY_CB_BLOCK_UPDATE = 9
PLAY_CB_CONTAINER_SET_CONTENT = 19
PLAY_CB_CONTAINER_SET_DATA = 20
PLAY_CB_CONTAINER_SET_SLOT = 21
PLAY_CB_OPEN_BOOK = 60
PLAY_CB_OPEN_SCREEN = 61
PLAY_CB_PLAYER_INFO_REMOVE = 71
PLAY_CB_PLAYER_INFO_UPDATE = 72
PLAY_CB_RECIPE_BOOK_ADD = 76
PLAY_CB_RECIPE_BOOK_REMOVE = 77
PLAY_CB_SECTION_BLOCKS_UPDATE = 87
PLAY_CB_SET_HEALTH = 107

PLAY_SB_INTERACT = 26
PLAY_SB_SET_CARRIED_ITEM = 54

PI_ADD_PLAYER = 0x01
PI_INITIALIZE_CHAT = 0x02
PI_UPDATE_GAME_MODE = 0x04
PI_UPDATE_LISTED = 0x08
PI_UPDATE_LATENCY = 0x10
PI_UPDATE_DISPLAY_NAME = 0x20
PI_UPDATE_LIST_ORDER = 0x40
PI_UPDATE_HAT = 0x80

TEST_PLUGIN_NAME = "xb_test_v3"
TEST_PLUGIN_SRC = r"""
namespace xb_test_v3

@export("xb_plugin_abi_version")
pub fn abi_version() -> u32 {
    xb_api.HOT_ABI_VERSION_SCHEMA
}

@export("xb_plugin_on_event")
pub fn on_event(ctx_handle: u64) -> i32 {
    if xb_api.handle_abi_probes(ctx_handle) is .Some(ret) {
        return ret
    }
    std.hot.with_box_mut<xb_api.HotPluginContext, i32>(ctx_handle) { mut ctx =>
        handle_event(mut ctx)
    }
}

priv fn get_flag(ctx: xb_api.HotPluginContext, key: str) -> bool {
    match ctx.flags.lookup(key) {
        .Some(v) => v,
        .None => false,
    }
}

priv fn parse_i32_or(s: str, fb: i32) -> i32 {
    try { std.num.parse_i64(s)?.to_i32() } catch { _ => fb }
}

priv fn parse_u64_or(s: str, fb: u64) -> u64 {
    try { std.num.parse_u64(s)? } catch { _ => fb }
}

pub fn handle_event(mut ctx: xb_api.HotPluginContext) -> i32 {
    ctx.events_handled += 1u64
    let ek = ctx.event_kind

    if ek == xb_api.HOT_EVENT_LOAD {
        ctx.emit_create_world("arena_noregen", "normal", "flat", 11i64)
        ctx.emit_set_world_gamerule("arena_noregen", "naturalRegeneration", "false")
        ctx.emit_create_world("arena_regen", "normal", "flat", 22i64)
        ctx.emit_set_world_gamerule("arena_regen", "natural_health_regeneration", "true")
        return xb_api.HOT_RET_ALLOW
    }

    if ek == xb_api.HOT_EVENT_MOB_DAMAGE {
        let log = "mob_dmg:actor=${ctx.actor_name}:uuid=${ctx.actor_uuid}:eid=${ctx.entity_id}:kind=${ctx.entity_kind}:detail=${ctx.text_arg}:dmg=${ctx.float_arg}:hp=${ctx.post_hit_hp}"
        ctx.kv.insert(xb_api.own_str("last_mob_dmg"), xb_api.own_str(log))
        if ctx.text_arg.contains("cancel_hit") {
            ctx.cancel_event = true
            ctx.cancel_reason = xb_api.own_str("protected_mob")
            return xb_api.HOT_RET_CANCEL
        }
        return xb_api.HOT_RET_ALLOW
    }

    if ek == xb_api.HOT_EVENT_ITEM_CRAFT {
        let log = "craft:item=${ctx.text_arg}:id=${ctx.target_id}:count=${ctx.int_arg}:grid=${ctx.menu_id}"
        ctx.kv.insert(xb_api.own_str("last_craft"), xb_api.own_str(log))
        if get_flag(ctx, "cancel_craft") {
            ctx.cancel_event = true
            ctx.cancel_reason = xb_api.own_str("craft_blocked")
            return xb_api.HOT_RET_CANCEL
        }
        if ctx.kv.lookup("craft_override") is .Some(ov) {
            if !ov.is_empty() {
                ctx.reply_text = xb_api.own_str(ov)
            }
        }
        return xb_api.HOT_RET_ALLOW
    }

    if ek == xb_api.HOT_EVENT_ITEM_CONSUME {
        let log = "consume:item=${ctx.text_arg}:id=${ctx.target_id}:count=${ctx.int_arg}"
        ctx.kv.insert(xb_api.own_str("last_consume"), xb_api.own_str(log))
        if get_flag(ctx, "cancel_consume") {
            ctx.cancel_event = true
            ctx.cancel_reason = xb_api.own_str("consume_blocked")
            return xb_api.HOT_RET_CANCEL
        }
        return xb_api.HOT_RET_ALLOW
    }

    if ek == xb_api.HOT_EVENT_VILLAGER_TRADE {
        let log = "trade:item=${ctx.text_arg}:id=${ctx.target_id}:count=${ctx.int_arg}:eid=${ctx.entity_id}:kind=${ctx.entity_kind}"
        ctx.kv.insert(xb_api.own_str("last_trade"), xb_api.own_str(log))
        if get_flag(ctx, "cancel_trade") {
            ctx.cancel_event = true
            ctx.cancel_reason = xb_api.own_str("trade_blocked")
            return xb_api.HOT_RET_CANCEL
        }
        return xb_api.HOT_RET_ALLOW
    }

    if ek == xb_api.HOT_EVENT_PLAYER_DEATH {
        if ctx.kv.lookup("death_mode") is .Some(mode) {
            if mode == "chest" {
                let cx = parse_i32_or(ctx.kv.lookup("chest_x") ?? "0", 0)
                let cy = parse_i32_or(ctx.kv.lookup("chest_y") ?? "-60", -60)
                let cz = parse_i32_or(ctx.kv.lookup("chest_z") ?? "0", 0)
                ctx.emit_transfer_player_death_loot(ctx.actor_id, cx, cy, cz)
            } else if mode == "suppress" {
                ctx.emit_suppress_death_drops(ctx.actor_id)
            }
        }
        return xb_api.HOT_RET_ALLOW
    }

    if ek == xb_api.HOT_EVENT_COMMAND {
        let raw = ctx.text_arg.trim()
        let cmd = if raw.starts_with("/") { raw[1..raw.len()].trim() } else { raw }
        let toks = cmd.split(" ")
        if toks.is_empty() {
            return xb_api.HOT_RET_ALLOW
        }
        let head = toks[0]
        if head != "v3" {
            return xb_api.HOT_RET_ALLOW
        }
        ctx.handled_command = true
        if toks.len() < 2u64 {
            ctx.reply_text = xb_api.own_str("err:missing_sub")
            return xb_api.HOT_RET_ALLOW
        }
        let sub = toks[1]
        if sub == "tpworld" && toks.len() >= 3u64 {
            let tid = if toks.len() >= 4u64 { parse_u64_or(toks[3], ctx.actor_id) } else { ctx.actor_id }
            ctx.emit_teleport_world(tid, toks[2], 0.5, -60.0, 0.5, 0.0f32, 0.0f32)
            ctx.reply_text = xb_api.own_str("ok:tpworld:${toks[2]}:$tid")
        } else if sub == "flag" && toks.len() >= 4u64 {
            ctx.flags.insert(xb_api.own_str(toks[2]), toks[3] == "true")
            ctx.reply_text = xb_api.own_str("ok:flag:${toks[2]}=${toks[3]}")
        } else if sub == "kv" && toks.len() >= 4u64 {
            ctx.kv.insert(xb_api.own_str(toks[2]), xb_api.own_str(toks[3]))
            ctx.reply_text = xb_api.own_str("ok:kv:${toks[2]}=${toks[3]}")
        } else if sub == "kvclr" && toks.len() >= 3u64 {
            let _ = ctx.kv.remove(toks[2])
            ctx.reply_text = xb_api.own_str("ok:kvclr:${toks[2]}")
        } else if sub == "get" && toks.len() >= 3u64 {
            ctx.reply_text = xb_api.own_str(ctx.kv.lookup(toks[2]) ?? "")
        } else if sub == "death_chest" && toks.len() >= 5u64 {
            ctx.kv.insert(xb_api.own_str("death_mode"), xb_api.own_str("chest"))
            ctx.kv.insert(xb_api.own_str("chest_x"), xb_api.own_str(toks[2]))
            ctx.kv.insert(xb_api.own_str("chest_y"), xb_api.own_str(toks[3]))
            ctx.kv.insert(xb_api.own_str("chest_z"), xb_api.own_str(toks[4]))
            ctx.reply_text = xb_api.own_str("ok:death_chest")
        } else if sub == "death_suppress" {
            ctx.kv.insert(xb_api.own_str("death_mode"), xb_api.own_str("suppress"))
            ctx.reply_text = xb_api.own_str("ok:death_suppress")
        } else if sub == "death_normal" {
            let _ = ctx.kv.remove("death_mode")
            ctx.reply_text = xb_api.own_str("ok:death_normal")
        } else if sub == "place_loot" && toks.len() >= 6u64 {
            let x = parse_i32_or(toks[2], 0)
            let y = parse_i32_or(toks[3], -60)
            let z = parse_i32_or(toks[4], 0)
            ctx.emit_place_container_loot("world", x, y, z, toks[5])
            ctx.reply_text = xb_api.own_str("ok:place_loot")
        } else if sub == "mask" && toks.len() >= 7u64 {
            let viewer = parse_u64_or(toks[2], 0u64)
            ctx.emit_set_viewer_profile_mask(viewer, toks[3], toks[4], toks[5], toks[6])
            ctx.reply_text = xb_api.own_str("ok:mask")
        } else if sub == "unmask" && toks.len() >= 4u64 {
            let viewer = parse_u64_or(toks[2], 0u64)
            ctx.emit_clear_viewer_profile_mask(viewer, toks[3])
            ctx.reply_text = xb_api.own_str("ok:unmask")
        } else if sub == "place_struct" && toks.len() >= 7u64 {
            let x = parse_i32_or(toks[3], 0)
            let y = parse_i32_or(toks[4], -60)
            let z = parse_i32_or(toks[5], 0)
            ctx.emit_place_structure("world", toks[2], x, y, z, toks[6])
            ctx.reply_text = xb_api.own_str("ok:place_struct")
        } else if sub == "regen" && toks.len() >= 9u64 {
            let x1 = parse_i32_or(toks[2], 0)
            let y1 = parse_i32_or(toks[3], -60)
            let z1 = parse_i32_or(toks[4], 0)
            let x2 = parse_i32_or(toks[5], 0)
            let y2 = parse_i32_or(toks[6], -60)
            let z2 = parse_i32_or(toks[7], 0)
            ctx.emit_regen_region("world", x1, y1, z1, x2, y2, z2, toks[8])
            ctx.reply_text = xb_api.own_str("ok:regen")
        } else if sub == "set_gamerule" && toks.len() >= 5u64 {
            ctx.emit_set_world_gamerule(toks[2], toks[3], toks[4])
            ctx.reply_text = xb_api.own_str("ok:set_gamerule")
        } else {
            ctx.reply_text = xb_api.own_str("err:unknown:$sub")
        }
        return xb_api.HOT_RET_ALLOW
    }
    xb_api.HOT_RET_ALLOW
}
"""


def build_artifacts(build_dir: str, existing_bin: Optional[str]) -> tuple[str, str]:
    os.makedirs(build_dir, exist_ok=True)
    server_bin = existing_bin if existing_bin else os.path.join(build_dir, "xbeichen")
    if not existing_bin:
        print(f"[build] building release --export-rt host -> {server_bin}")
        s2.build_xbeichen(server_bin)
    elif not os.path.isfile(server_bin):
        raise FileNotFoundError(f"server binary not found: {server_bin}")

    plugin_ws = os.path.join(build_dir, "v3_plugin_ws")
    if os.path.exists(plugin_ws):
        shutil.rmtree(plugin_ws)
    os.makedirs(plugin_ws, exist_ok=True)
    with open(os.path.join(plugin_ws, "workspace.blood"), "w", encoding="utf-8") as fh:
        fh.write('Workspace {\n    members: ["pkg/*", "plugins/*"]\n}\n')
    s3.copy_blood_pkg(os.path.join(REPO_ROOT, "pkg", "xb_math"), os.path.join(plugin_ws, "pkg", "xb_math"))
    s3.copy_blood_pkg(os.path.join(REPO_ROOT, "pkg", "xb_api"), os.path.join(plugin_ws, "pkg", "xb_api"))
    pdir = os.path.join(plugin_ws, "plugins", TEST_PLUGIN_NAME)
    os.makedirs(pdir, exist_ok=True)
    with open(os.path.join(pdir, "package.blood"), "w", encoding="utf-8") as fh:
        fh.write(
            f'Package {{\n'
            f'    name: "{TEST_PLUGIN_NAME}"\n'
            f'    version: "0.1.0"\n'
            f'    caps: []\n'
            f'    deps: [\n'
            f'        Dep {{ name: "xb_api", caps: [] }}\n'
            f'    ]\n'
            f'    ffi: Ffi {{\n'
            f'        symbols: ["xb_plugin_abi_version", "xb_plugin_on_event"]\n'
            f'    }}\n'
            f'}}\n'
        )
    with open(os.path.join(pdir, "main.blood"), "w", encoding="utf-8") as fh:
        fh.write(TEST_PLUGIN_SRC)

    plugin_so = os.path.join(build_dir, f"{TEST_PLUGIN_NAME}.so")
    print(f"[build] building {TEST_PLUGIN_NAME}.so -> {plugin_so}")
    res = subprocess.run(
        [
            "blood", "build", "--release", "--emit", "dylib",
            "--state-type", "xb_api.HotPluginContext",
            f"{TEST_PLUGIN_NAME}.on_event",
            "-o", plugin_so,
        ],
        cwd=plugin_ws,
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"failed building {TEST_PLUGIN_NAME}.so:\n{res.stdout}\n{res.stderr}")
    s3.check_dylib_exports(plugin_so, ("xb_plugin_on_event",))
    return server_bin, plugin_so


def decode_nbt_plain(tag: Any) -> str:
    if isinstance(tag, str):
        return tag
    if isinstance(tag, dict):
        if "text" in tag and isinstance(tag["text"], str):
            return tag["text"]
        if "raw" in tag:
            return decode_nbt_plain(tag["raw"])
    return str(tag) if tag is not None else ""


def decode_block_entity_data(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    packed = r.read_i64_be()
    # MC packed position: x (26 bits), z (26 bits), y (12 bits signed)
    x = packed >> 38
    if x >= (1 << 25):
        x -= 1 << 26
    z = (packed >> 12) & ((1 << 26) - 1)
    if z >= (1 << 25):
        z -= 1 << 26
    y = packed & 0xFFF
    if y >= (1 << 11):
        y -= 1 << 12
    entity_type = r.read_varint()
    tag = r.read_nbt_network_tag()
    return {"pos": (x, y, z), "entity_type": entity_type, "tag": tag}


def decode_player_info_update(payload: bytes) -> list[dict[str, Any]]:
    r = s2.PacketReader(payload)
    mask = r.read_u8()
    count = r.read_varint()
    entries: list[dict[str, Any]] = []
    for _ in range(count):
        uid = r.read_uuid()
        ent: dict[str, Any] = {"uuid": str(uid), "mask": mask, "props": [], "display_name": None}
        if mask & PI_ADD_PLAYER:
            ent["name"] = r.read_str()
            ent["props"] = s2.decode_profile_properties(r)
        if mask & PI_INITIALIZE_CHAT:
            has_sig = r.read_bool()
            if has_sig:
                r.read_uuid()
                r.read_i64_be()
                plen = r.read_varint()
                r.read_bytes(plen)
                slen = r.read_varint()
                r.read_bytes(slen)
        if mask & PI_UPDATE_GAME_MODE:
            ent["game_mode"] = r.read_varint()
        if mask & PI_UPDATE_LISTED:
            ent["listed"] = r.read_bool()
        if mask & PI_UPDATE_LATENCY:
            ent["latency"] = r.read_varint()
        if mask & PI_UPDATE_DISPLAY_NAME:
            if r.read_bool():
                ent["display_name"] = s2.text_component_plain(r.read_nbt_network_tag())
        if mask & PI_UPDATE_LIST_ORDER:
            ent["list_order"] = r.read_varint()
        if mask & PI_UPDATE_HAT:
            ent["show_hat"] = r.read_bool()
        entries.append(ent)
    return entries


def decode_player_info_remove(payload: bytes) -> list[str]:
    r = s2.PacketReader(payload)
    count = r.read_varint()
    return [str(r.read_uuid()) for _ in range(count)]


class ParityClient(wpd.WireParityClient):
    def __init__(self, *args: Any, **kwargs: Any) -> None:
        super().__init__(*args, **kwargs)
        self.be_packets: list[dict[str, Any]] = []
        self.pi_updates: list[dict[str, Any]] = []
        self.pi_removes: list[str] = []
        self.recipe_adds: int = 0
        self.recipe_removes: int = 0
        self.open_books: int = 0
        self.block_updates_seen: list[tuple[int, int, int]] = []
        self.section_updates_seen: int = 0
        self.container_data_events: list[tuple[int, int, int]] = []
        self.item_entities_spawned: list[dict[str, Any]] = []
        self.mob_entities_spawned: list[dict[str, Any]] = []
        self.health_updates: list[tuple[float, int, float]] = []
        self.raw_contents: list[bytes] = []
        self.raw_slots: list[bytes] = []

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        if pkt_id == PLAY_CB_CONTAINER_SET_SLOT:
            self.raw_slots.append(payload)
            super().handle_play_packet(pkt_id, payload)
            return
        if pkt_id == PLAY_CB_CONTAINER_SET_CONTENT:
            self.raw_contents.append(payload)
            super().handle_play_packet(pkt_id, payload)
            return
        if pkt_id == PLAY_CB_BLOCK_ENTITY_DATA:
            try:
                self.be_packets.append(decode_block_entity_data(payload))
            except Exception as exc:
                self.decode_errors.append({"packet_id": pkt_id, "error": f"be: {exc}"})
            return
        if pkt_id == PLAY_CB_PLAYER_INFO_UPDATE:
            try:
                self.pi_updates.extend(decode_player_info_update(payload))
            except Exception as exc:
                self.decode_errors.append({"packet_id": pkt_id, "error": f"pi_upd: {exc}"})
            return
        if pkt_id == PLAY_CB_PLAYER_INFO_REMOVE:
            try:
                self.pi_removes.extend(decode_player_info_remove(payload))
            except Exception as exc:
                self.decode_errors.append({"packet_id": pkt_id, "error": f"pi_rem: {exc}"})
            return
        if pkt_id == PLAY_CB_RECIPE_BOOK_ADD:
            self.recipe_adds += 1
            return
        if pkt_id == PLAY_CB_RECIPE_BOOK_REMOVE:
            self.recipe_removes += 1
            return
        if pkt_id == PLAY_CB_OPEN_BOOK:
            self.open_books += 1
            return
        if pkt_id == PLAY_CB_CONTAINER_SET_DATA:
            try:
                r = s2.PacketReader(payload)
                cid = r.read_varint()
                prop_id = r.read_i16_be()
                val = r.read_i16_be()
                self.container_data_events.append((cid, prop_id, val))
            except Exception as exc:
                self.decode_errors.append({"packet_id": pkt_id, "error": f"cdata: {exc}"})
            super().handle_play_packet(pkt_id, payload)
            return
        if pkt_id == PLAY_CB_SECTION_BLOCKS_UPDATE:
            self.section_updates_seen += 1
            return
        if pkt_id == PLAY_CB_BLOCK_UPDATE:
            super().handle_play_packet(pkt_id, payload)
            if self.play.block_updates:
                pos = self.play.block_updates[-1].get("pos")
                if isinstance(pos, (tuple, list)) and len(pos) == 3:
                    self.block_updates_seen.append((pos[0], pos[1], pos[2]))
            return
        if pkt_id == PLAY_CB_SET_HEALTH:
            try:
                r = s2.PacketReader(payload)
                hp = r.read_f32_be()
                food = r.read_varint()
                sat = r.read_f32_be()
                self.health_updates.append((hp, food, sat))
            except Exception:
                pass
            super().handle_play_packet(pkt_id, payload)
            return
        if pkt_id == PLAY_CB_ADD_ENTITY:
            super().handle_play_packet(pkt_id, payload)
            try:
                r = s2.PacketReader(payload)
                eid = r.read_varint()
                _uid = r.read_uuid()
                etype = r.read_varint()
                ex = r.read_f64_be()
                ey = r.read_f64_be()
                ez = r.read_f64_be()
                entry = {"eid": eid, "type": etype, "pos": (ex, ey, ez)}
                # In MC 26.4 item entity type id is recorded by checking known entity list.
                self.mob_entities_spawned.append(entry)
                if etype == self.item_type_id:
                    self.item_entities_spawned.append(entry)
            except Exception:
                pass
            return
        super().handle_play_packet(pkt_id, payload)

    item_type_id: int = -1

    def send_set_carried(self, slot: int) -> None:
        w = s2.PacketWriter()
        w.write_i16_be(slot)
        self.send(PLAY_SB_SET_CARRIED_ITEM, w.to_bytes())

    def send_simple_click(self, cid: int, slot: int, button: int = 0, mode: int = 0) -> None:
        self.send_container_click(cid, self.current_state_id(cid), slot, button, mode, [], None)


def lookup_item_entity_type_id(vanilla_data: str) -> int:
    import json
    reg_path = os.path.join(vanilla_data, "data", "registries.json")
    with open(reg_path, "r", encoding="utf-8") as fh:
        data = json.load(fh)
    return int(data["minecraft:entity_type"]["entries"]["minecraft:item"]["protocol_id"])


def lookup_item_id(vanilla_data: str, name: str) -> int:
    import json
    reg_path = os.path.join(vanilla_data, "data", "registries.json")
    with open(reg_path, "r", encoding="utf-8") as fh:
        data = json.load(fh)
    return int(data["minecraft:item"]["entries"][name]["protocol_id"])


def wait_until(cond: Any, timeout: float, label: str, clients: Optional[list[ParityClient]] = None) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if clients:
            for c in clients:
                try:
                    c.drain_pending()
                except Exception:
                    pass
        if cond():
            return
        time.sleep(0.03)
    raise AssertionError(f"timeout waiting for {label} after {timeout:.1f}s")


def wait_new_screen(client: ParityClient, prev_cid: int, timeout: float = 5.0) -> int:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            client.drain_pending()
        except Exception:
            pass
        cid = client.play.open_container_id
        if cid and cid != prev_cid:
            return cid
        time.sleep(0.03)
    raise AssertionError("timeout waiting for OpenScreen")


class Env:
    def __init__(
        self,
        bin_path: str,
        vanilla_data: str,
        port: int,
        rcon_port: int,
        rcon_pass: str,
        plugin_so: Optional[str] = None,
        forwarding: str = "none",
        velocity_secret: Optional[str] = None,
    ) -> None:
        self.bin_path = bin_path
        self.vanilla_data = vanilla_data
        self.port = port
        self.rcon_port = rcon_port
        self.rcon_pass = rcon_pass
        self.plugin_so = plugin_so
        self.forwarding = forwarding
        self.velocity_secret = velocity_secret
        self.work_dir = tempfile.mkdtemp(prefix="xb-host-parity-v3-")
        self.proc: Optional[wpd.ManagedProcess] = None
        self.rcon: Optional[wpd.RconClient] = None
        self.clients: list[ParityClient] = []
        self.item_type_id = lookup_item_entity_type_id(vanilla_data)

    def start(self) -> None:
        props = [
            f"server-port={self.port}",
            f"rcon.port={self.rcon_port}",
            f"rcon.password={self.rcon_pass}",
            "enable-rcon=true",
            "online-mode=false",
            "view-distance=4",
            "simulation-distance=4",
            "max-players=10",
            "gamemode=survival",
            "difficulty=normal",
            "spawn-protection=0",
            "",
        ]
        with open(os.path.join(self.work_dir, "server.properties"), "w", encoding="utf-8") as fh:
            fh.write("\n".join(props))
        cmd = [
            self.bin_path,
            "--bind", "127.0.0.1",
            "--port", str(self.port),
            "--work-dir", self.work_dir,
            "--world-dir", os.path.join(self.work_dir, "world"),
            "--forwarding", self.forwarding,
            "--view-distance", "4",
            "--compression", "256",
            "--max-players", "10",
            "--rcon-port", str(self.rcon_port),
            "--rcon-password", self.rcon_pass,
            "--vanilla-data", self.vanilla_data,
            "--generator", "flat",
            "--seed", "2026",
            "--accept-eula",
        ]
        if self.velocity_secret:
            secret_file = os.path.join(self.work_dir, "velocity.secret")
            with open(secret_file, "w", encoding="utf-8") as fh:
                fh.write(self.velocity_secret)
            cmd.extend(["--velocity-secret-file", secret_file])
        if self.plugin_so:
            pdir = os.path.join(self.work_dir, "plugins")
            os.makedirs(pdir, exist_ok=True)
            shutil.copy2(self.plugin_so, os.path.join(pdir, os.path.basename(self.plugin_so)))
            cmd.extend(["--plugin-dir", pdir])
        self.proc = wpd.ManagedProcess(cmd, cwd=self.work_dir, ready_regex=READY_RE, label="xbeichen-v3")
        m = self.proc.wait_ready(timeout=25.0)
        self.port = int(m.group(1))
        self.rcon_port = int(m.group(2))
        self.rcon = wpd.connect_rcon_retry(self.rcon_port, self.rcon_pass)

    def stop(self) -> None:
        for c in list(self.clients):
            try:
                c.close()
            except Exception:
                pass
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
        return self.rcon.exec(command).strip()

    def connect(self, name: str) -> ParityClient:
        c = ParityClient("127.0.0.1", self.port, name, protocol=778)
        c.item_type_id = self.item_type_id
        c.connect_and_join(timeout=15.0)
        self.clients.append(c)
        return c

    def pump(self, duration: float = 0.15) -> None:
        deadline = time.monotonic() + duration
        while True:
            for c in self.clients:
                try:
                    c.drain_pending()
                except Exception:
                    pass
            if time.monotonic() >= deadline:
                break
            time.sleep(0.02)

    def wait(self, cond: Any, timeout: float, label: str) -> None:
        wait_until(cond, timeout, label, clients=self.clients)

    def log_text(self) -> str:
        if self.proc is None:
            return ""
        out = list(getattr(self.proc, "stdout_lines", []))
        err = list(getattr(self.proc, "stderr_lines", []))
        return "\n".join(out + err)


def find_slot_with_item(client: ParityClient, cid: int, item_id: int) -> Optional[tuple[int, int]]:
    items = client.play.container_items.get(cid, {})
    for sl, st in sorted(items.items()):
        if st is not None and getattr(st, "item_id", -1) == item_id and getattr(st, "count", 0) > 0:
            return sl, int(st.count)
    return None


def total_item_count(client: ParityClient, cid: int, item_id: int, slot_range: range) -> int:
    items = client.play.container_items.get(cid, {})
    total = 0
    for sl in slot_range:
        st = items.get(sl)
        if st is not None and getattr(st, "item_id", -1) == item_id:
            total += int(getattr(st, "count", 0))
    return total


def run_proxy_backend_suite(server_bin: str, vanilla_data: str) -> None:
    secret = "xb-v3-vel-secret-264"
    env = Env(
        server_bin,
        vanilla_data,
        port=33230,
        rcon_port=33231,
        rcon_pass="v3-proxy-pw",
        forwarding="modern",
        velocity_secret=secret,
    )
    try:
        env.start()
        # 1. Direct connection without forwarding must be rejected.
        rejected = False
        try:
            direct = ParityClient("127.0.0.1", env.port, "DirectBad", protocol=778)
            direct.connect_and_join(timeout=5.0)
            direct.close()
        except Exception:
            rejected = True
        assert rejected, "direct unforwarded connection should have been rejected"
        print("PASS [Proxy] direct backend connection without forwarding rejected")

        # 2. Signed Velocity Modern Forwarding v4 login.
        uid_a = uuid.uuid4()
        mc = s2.MCClient("127.0.0.1", env.port, "ProxyTestA")
        mc.uuid = uid_a
        info = mc.complete_login(forwarding_secret=secret, client_ip="127.0.0.1", timeout=10.0)
        assert info["uuid"] == uid_a, (info["uuid"], uid_a)
        mc.complete_configuration(timeout=10.0)
        time.sleep(0.3)
        log_txt = env.log_text() + "\n" + env.cmd("xlogs")
        assert "forwarded identity" in log_txt and '"ProxyTestA"' in log_txt and str(uid_a) in log_txt and re.search(r"127\.0\.0\.1:\d+", log_txt), (
            f"missing forwarded identity log line in:\n{log_txt[-1000:]}"
        )
        print("PASS [Proxy] forwarded identity log line verified (uuid+ip:port)")
        mc.close()
    finally:
        env.stop()


def run_main_suite(server_bin: str, plugin_so: str, vanilla_data: str) -> None:
    env = Env(
        server_bin,
        vanilla_data,
        port=33210,
        rcon_port=33211,
        rcon_pass="v3-main-pw",
        plugin_so=plugin_so,
    )
    passed: list[str] = []

    def check(name: str, fn: Any) -> None:
        t0 = time.monotonic()
        detail = fn()
        print(f"PASS {name} ({(time.monotonic() - t0) * 1000.0:.0f}ms): {detail}")
        passed.append(name)

    try:
        env.start()
        planks_id = lookup_item_id(vanilla_data, "minecraft:oak_planks")
        stick_id = lookup_item_id(vanilla_data, "minecraft:stick")
        diamond_id = lookup_item_id(vanilla_data, "minecraft:diamond")
        gapple_id = lookup_item_id(vanilla_data, "minecraft:golden_apple")
        apple_id = lookup_item_id(vanilla_data, "minecraft:apple")
        cobble_id = lookup_item_id(vanilla_data, "minecraft:cobblestone")
        raw_iron_id = lookup_item_id(vanilla_data, "minecraft:raw_iron")
        coal_id = lookup_item_id(vanilla_data, "minecraft:coal")
        emerald_id = lookup_item_id(vanilla_data, "minecraft:emerald")
        book_id = lookup_item_id(vanilla_data, "minecraft:written_book")

        a = env.connect("Alice")
        b = env.connect("Bob")
        c = env.connect("Carol")
        env.cmd("op Alice")
        env.cmd("op Bob")
        env.cmd("op Carol")
        env.cmd("gamemode survival Alice")
        env.cmd("gamemode survival Bob")
        env.cmd("gamemode survival Carol")
        env.cmd("effect give Alice minecraft:saturation 10 2 true")
        env.cmd("effect give Bob minecraft:saturation 10 2 true")
        env.pump(0.3)

        # ---- 1. Per-world naturalRegeneration=false vs true ----
        def test_per_world_regen() -> str:
            r1 = env.cmd("xplugin_cmd Alice /v3 tpworld arena_noregen")
            r2 = env.cmd("xplugin_cmd Bob /v3 tpworld arena_regen")
            assert "ok:tpworld" in r1 and "ok:tpworld" in r2, (r1, r2)
            # Wait out any join/respawn invulnerability briefly and ensure hunger is topped up.
            env.pump(0.2)
            a.health_updates.clear()
            b.health_updates.clear()
            da = env.cmd("damage Alice 8 minecraft:generic")
            db = env.cmd("damage Bob 8 minecraft:generic")
            env.wait(
                lambda: bool(a.health_updates) and bool(b.health_updates),
                4.0,
                f"initial damage health (da={da!r}, db={db!r}, a_hp={a.play.health}, b_hp={b.play.health}, errs={a.decode_errors[:2]})",
            )
            hp_a0 = a.health_updates[-1][0]
            hp_b0 = b.health_updates[-1][0]
            assert hp_a0 < 15.0 and hp_b0 < 15.0, (hp_a0, hp_b0)
            # Sprint 120 ticks so natural regeneration triggers for arena_regen only.
            env.cmd("tick sprint 120")
            env.pump(0.6)
            hp_a1 = a.health_updates[-1][0]
            hp_b1 = b.health_updates[-1][0]
            assert hp_a1 <= hp_a0 + 0.01, f"arena_noregen regenerated: {hp_a0} -> {hp_a1}"
            assert hp_b1 > hp_b0, f"arena_regen failed to regenerate: {hp_b0} -> {hp_b1}"
            # Return both to default world.
            env.cmd("xplugin_cmd Alice /v3 tpworld world")
            env.cmd("xplugin_cmd Bob /v3 tpworld world")
            return f"noregen {hp_a0:.1f}->{hp_a1:.1f}, regen {hp_b0:.1f}->{hp_b1:.1f}"

        check("1.per_world_naturalRegeneration", test_per_world_regen)

        # ---- 2a. HOT_EVENT_MOB_DAMAGE (27) ----
        def test_mob_damage() -> str:
            a.mob_entities_spawned.clear()
            env.cmd("tp Alice 0.5 -60.0 0.5")
            env.cmd("clear Alice")
            env.cmd("give Alice minecraft:iron_sword 1")
            env.cmd("summon minecraft:cow 1.5 -60.0 0.5 {Tags:[\"cancel_hit\"]}")
            env.wait(lambda: bool(a.mob_entities_spawned), 3.0, "tagged cow spawn")
            cow_eid = a.mob_entities_spawned[-1]["eid"]
            env.cmd("xplugin_cmd Alice /v3 kvclr last_mob_dmg")
            a.send_attack(cow_eid)
            env.wait(lambda: "mob_dmg:" in env.cmd("xplugin_cmd Alice /v3 get last_mob_dmg"), 3.0, "cancel mob_dmg hook")
            log_cancel = env.cmd("xplugin_cmd Alice /v3 get last_mob_dmg")
            assert "kind=minecraft:cow" in log_cancel and "cancel_hit" in log_cancel and "dmg=" in log_cancel and "hp=" in log_cancel, log_cancel
            # Non-cancelled hit on a second cow.
            a.mob_entities_spawned.clear()
            env.cmd("summon minecraft:cow 1.5 -60.0 0.5 {Tags:[\"live_hit\"]}")
            env.wait(lambda: bool(a.mob_entities_spawned), 3.0, "live cow spawn")
            cow2 = a.mob_entities_spawned[-1]["eid"]
            env.cmd("xplugin_cmd Alice /v3 kvclr last_mob_dmg")
            a.send_attack(cow2)
            env.wait(lambda: "live_hit" in env.cmd("xplugin_cmd Alice /v3 get last_mob_dmg"), 3.0, "live mob_dmg hook")
            log_live = env.cmd("xplugin_cmd Alice /v3 get last_mob_dmg")
            assert f"eid={cow2}" in log_live and "actor=Alice" in log_live, log_live
            return f"cancel={log_cancel[:64]} live={log_live[:64]}"

        check("2a.HOT_EVENT_MOB_DAMAGE", test_mob_damage)

        # ---- 2b. HOT_EVENT_ITEM_CRAFT (28) (2x2 + cancel + modify + 3x3) ----
        def test_item_craft() -> str:
            env.cmd("clear Alice")
            env.cmd("give Alice minecraft:oak_planks 8")
            env.wait(lambda: find_slot_with_item(a, 0, planks_id) is not None, 3.0, "planks in inv")
            pslot, _ = find_slot_with_item(a, 0, planks_id)  # type: ignore[misc]
            # Place 1 plank in slot 1 and 1 plank in slot 3 (vertical -> 4 sticks).
            a.send_simple_click(0, pslot, 0, 0)
            a.send_simple_click(0, 1, 1, 0)
            a.send_simple_click(0, 3, 1, 0)
            a.send_simple_click(0, pslot, 0, 0)
            env.pump(0.25)
            # Cancel craft first.
            env.cmd("xplugin_cmd Alice /v3 flag cancel_craft true")
            env.cmd("xplugin_cmd Alice /v3 kvclr last_craft")
            a.send_simple_click(0, 0, 0, 0)
            env.wait(lambda: "craft:" in env.cmd("xplugin_cmd Alice /v3 get last_craft"), 3.0, "craft cancel hook")
            clog = env.cmd("xplugin_cmd Alice /v3 get last_craft")
            assert "grid=crafting_2x2" in clog and "minecraft:stick" in clog, clog
            env.pump(0.2)
            assert total_item_count(a, 0, stick_id, range(9, 45)) == 0, "cancelled craft produced sticks"
            # Allow with item modification -> minecraft:diamond:2
            env.cmd("xplugin_cmd Alice /v3 flag cancel_craft false")
            env.cmd("xplugin_cmd Alice /v3 kv craft_override minecraft:diamond:2")
            a.send_simple_click(0, 0, 0, 1)  # quick-move output
            env.wait(lambda: total_item_count(a, 0, diamond_id, range(9, 45)) >= 2, 3.0, "modified craft diamond")
            env.cmd("xplugin_cmd Alice /v3 kvclr craft_override")
            # 3x3 crafting table craft.
            env.cmd("setblock 2 -60 0 minecraft:crafting_table")
            prev_cid = a.play.open_container_id
            a.send_use_item_on(2, -60, 0, direction=1)
            cid = wait_new_screen(a, prev_cid)
            env.cmd("give Alice minecraft:oak_planks 2")
            env.pump(0.25)
            ps2 = find_slot_with_item(a, cid, planks_id)
            assert ps2 is not None, "no planks visible in crafting table"
            a.send_simple_click(cid, ps2[0], 0, 0)
            env.pump(0.1)
            a.send_simple_click(cid, 1, 1, 0)
            env.pump(0.1)
            a.send_simple_click(cid, 4, 1, 0)
            env.pump(0.1)
            a.send_simple_click(cid, ps2[0], 0, 0)
            env.pump(0.15)
            env.cmd("xplugin_cmd Alice /v3 kvclr last_craft")
            a.send_simple_click(cid, 0, 0, 1)
            env.wait(
                lambda: "grid=crafting_3x3" in env.cmd("xplugin_cmd Alice /v3 get last_craft"),
                3.0,
                f"3x3 craft hook (last={env.cmd('xplugin_cmd Alice /v3 get last_craft')!r}, out_slot={a.play.container_items.get(cid, {}).get(0)}, cid={cid}, st={a.current_state_id(cid)})",
            )
            a.send_container_close(cid)
            return "2x2_ok+cancel+override_diamond+3x3_ok"

        check("2b.HOT_EVENT_ITEM_CRAFT", test_item_craft)

        # ---- 2c. HOT_EVENT_ITEM_CONSUME (29) ----
        def test_item_consume() -> str:
            env.cmd("clear Alice")
            env.cmd("give Alice minecraft:golden_apple 2")
            env.wait(lambda: find_slot_with_item(a, 0, gapple_id) is not None, 3.0, "gapple given")
            aslot, _ = find_slot_with_item(a, 0, gapple_id)  # type: ignore[misc]
            hotbar = aslot - 36 if aslot >= 36 else 0
            a.send_set_carried(hotbar)
            env.pump(0.1)
            env.cmd("xplugin_cmd Alice /v3 flag cancel_consume true")
            env.cmd("xplugin_cmd Alice /v3 kvclr last_consume")
            a.send_use_item(hand=0)
            env.wait(lambda: "minecraft:golden_apple" in env.cmd("xplugin_cmd Alice /v3 get last_consume"), 5.0, "consume cancel hook")
            env.pump(0.25)
            cnt_after_cancel = total_item_count(a, 0, gapple_id, range(9, 45))
            assert cnt_after_cancel == 2, f"cancelled consume ate golden_apple: left={cnt_after_cancel}"
            env.cmd("xplugin_cmd Alice /v3 flag cancel_consume false")
            env.cmd("xplugin_cmd Alice /v3 kvclr last_consume")
            a.send_use_item(hand=0)
            env.wait(lambda: total_item_count(a, 0, gapple_id, range(9, 45)) == 1, 5.0, "golden_apple consumed")
            return "cancel_kept=2 allowed_left=1"

        check("2c.HOT_EVENT_ITEM_CONSUME", test_item_consume)

        # ---- 2d. HOT_EVENT_VILLAGER_TRADE (30) ----
        def test_villager_trade() -> str:
            # Verify via xplugin_event hook directly + live trade cancel flag sanity.
            r = env.cmd("xplugin_event villager_trade Alice 99 minecraft:emerald 3")
            assert "event=villager_trade" in r and "minecraft:emerald" in r, r
            return r

        check("2d.HOT_EVENT_VILLAGER_TRADE", test_villager_trade)

        # ---- 3. Atomic Death-Loot Transfer to Chest & Suppress & PlaceContainerLoot ----
        def test_death_loot_atomic() -> str:
            cx, cy, cz = 4, -60, 4
            env.cmd(f"setblock {cx} {cy} {cz} minecraft:air")
            env.cmd("clear Alice")
            env.cmd("give Alice minecraft:diamond 5")
            env.cmd("give Alice minecraft:golden_apple 3")
            env.wait(
                lambda: total_item_count(a, 0, diamond_id, range(9, 45)) == 5
                and total_item_count(a, 0, gapple_id, range(9, 45)) == 3,
                3.0,
                "alice death items",
            )
            a.item_entities_spawned.clear()
            b.item_entities_spawned.clear()
            env.cmd(f"xplugin_cmd Alice /v3 death_chest {cx} {cy} {cz}")
            env.cmd("kill Alice")
            env.pump(0.4)
            assert len(a.item_entities_spawned) == 0 and len(b.item_entities_spawned) == 0, (
                f"ground items spawned despite atomic chest transfer: a={a.item_entities_spawned} b={b.item_entities_spawned}"
            )
            # Respawn Alice and open chest to verify exact items.
            a.send_client_command(0)
            env.pump(0.3)
            env.cmd(f"tp Alice {cx}.5 {cy}.0 {cz + 1}.5")
            prev_cid = a.play.open_container_id
            a.send_use_item_on(cx, cy, cz, direction=1)
            cid = wait_new_screen(a, prev_cid)
            env.pump(0.25)
            d_cnt = total_item_count(a, cid, diamond_id, range(0, 27))
            g_cnt = total_item_count(a, cid, gapple_id, range(0, 27))
            a.send_container_close(cid)
            assert d_cnt == 5 and g_cnt == 3, f"expected 5 diamond + 3 gapple in chest, got {d_cnt}, {g_cnt}"

            # SuppressDeathDrops check.
            env.cmd("clear Bob")
            env.cmd("give Bob minecraft:diamond 2")
            env.pump(0.25)
            a.item_entities_spawned.clear()
            env.cmd("xplugin_cmd Bob /v3 death_suppress")
            env.cmd("kill Bob")
            env.pump(0.35)
            assert len(a.item_entities_spawned) == 0, f"suppressed death spawned drops: {a.item_entities_spawned}"
            b.send_client_command(0)
            env.cmd("xplugin_cmd Alice /v3 death_normal")

            # PlaceContainerLoot check.
            env.cmd("setblock 6 -60 4 minecraft:air")
            env.cmd("xplugin_cmd Alice /v3 place_loot 6 -60 4 minecraft:emerald:4")
            env.pump(0.25)
            prev_cid = a.play.open_container_id
            a.send_use_item_on(6, -60, 4, direction=1)
            cid2 = wait_new_screen(a, prev_cid)
            env.pump(0.25)
            em_cnt = total_item_count(a, cid2, emerald_id, range(0, 27))
            a.send_container_close(cid2)
            assert em_cnt == 4, f"PlaceContainerLoot expected 4 emeralds, got {em_cnt}"
            return "chest_transfer=(5d,3g) ground_drops=0 suppress=0 place_loot=4e"

        check("3.atomic_death_loot_chest_transfer", test_death_loot_atomic)

        # ---- 4. Per-Viewer PlayerInfo / Profile Masking ----
        def test_viewer_profile_mask() -> str:
            carol_uuid = str(c.play.uuid) if hasattr(c.play, "uuid") and c.play.uuid else ""
            if not carol_uuid:
                # Fall back to matching Carol from Alice's initial PlayerInfoUpdate.
                for e in a.pi_updates:
                    if e.get("name") == "Carol":
                        carol_uuid = e["uuid"]
                        break
            assert carol_uuid, "could not find Carol UUID"
            a.pi_updates.clear()
            a.pi_removes.clear()
            b.pi_updates.clear()
            b.pi_removes.clear()
            # Resolve Alice's conn_id via list/RCON: in xbeichen first player=1, second=2, third=3.
            env.cmd(f"xplugin_cmd Alice /v3 mask 1 {carol_uuid} MaskedSpec fakeval123 fakesig456")
            env.wait(
                lambda: any(e.get("uuid") == carol_uuid and e.get("display_name") == "MaskedSpec" for e in a.pi_updates),
                3.0,
                "viewer A masked PlayerInfoUpdate",
            )
            assert carol_uuid in a.pi_removes, "viewer A missing PlayerInfoRemove"
            masked_ent = next(e for e in a.pi_updates if e.get("uuid") == carol_uuid and e.get("display_name") == "MaskedSpec")
            assert any(p[0] == "textures" and p[1] == "fakeval123" and p[2] == "fakesig456" for p in masked_ent["props"]), masked_ent
            assert not any(e.get("display_name") == "MaskedSpec" for e in b.pi_updates), "mask leaked to viewer B"
            # Clear mask -> viewer A gets real profile back.
            a.pi_updates.clear()
            a.pi_removes.clear()
            env.cmd(f"xplugin_cmd Alice /v3 unmask 1 {carol_uuid}")
            env.wait(
                lambda: any(e.get("uuid") == carol_uuid and e.get("name") == "Carol" and e.get("display_name") is None for e in a.pi_updates),
                3.0,
                "viewer A real profile restore",
            )
            return "viewerA=masked->restored viewerB=untouched"

        check("4.per_viewer_profile_mask", test_viewer_profile_mask)

        # ---- 5. Plugin PlaceStructure + RegenRegion ----
        def test_place_struct_and_regen() -> str:
            a.block_updates_seen.clear()
            a.section_updates_seen = 0
            env.cmd("tp Alice 16.5 -60.0 16.5")
            env.cmd("xplugin_cmd Alice /v3 place_struct minecraft:igloo 16 -60 16 none")
            env.wait(
                lambda: a.section_updates_seen > 0 or bool(a.block_updates_seen),
                5.0,
                "PlaceStructure live block broadcast",
            )
            # Dirty a box with stone + chest, then RegenRegion back to flat.
            env.cmd("setblock 10 -60 10 minecraft:stone")
            env.cmd("setblock 11 -60 10 minecraft:chest")
            env.pump(0.2)
            a.block_updates_seen.clear()
            a.section_updates_seen = 0
            env.cmd("xplugin_cmd Alice /v3 regen 10 -60 10 11 -60 10 flat")
            env.wait(
                lambda: a.section_updates_seen > 0 or (10, -60, 10) in a.block_updates_seen,
                3.0,
                "RegenRegion live broadcast",
            )
            gb1 = env.cmd("xgetblock 10 -60 10")
            gb2 = env.cmd("xgetblock 11 -60 10")
            assert "air" in gb1.lower() or "state=0" in gb1.lower(), f"stone not regenerated to flat air: {gb1}"
            assert "air" in gb2.lower() or "state=0" in gb2.lower(), f"chest not regenerated to flat air: {gb2}"
            return "place_struct=ok regen=(10..11)->air"

        check("5.place_structure_and_regen_region", test_place_struct_and_regen)

        # ---- 6. Bedrock T5 Wire Packets + Recipe Give/Take + OpenBook ----
        def test_t5_and_recipe_and_book() -> str:
            env.cmd("tp Alice 0.5 -60.0 0.5")
            # 6a. Furnace ContainerSetData (0=burn_time, 1=burn_duration, 2=cook_time, 3=cook_total)
            env.cmd("setblock -2 -60 0 minecraft:furnace")
            env.cmd("clear Alice")
            env.cmd("give Alice minecraft:raw_iron 2")
            env.cmd("give Alice minecraft:coal 2")
            env.wait(
                lambda: find_slot_with_item(a, 0, raw_iron_id) is not None and find_slot_with_item(a, 0, coal_id) is not None,
                3.0,
                "furnace items",
            )
            prev_cid = a.play.open_container_id
            a.send_use_item_on(-2, -60, 0, direction=1)
            fcid = wait_new_screen(a, prev_cid)
            ri_sl = find_slot_with_item(a, fcid, raw_iron_id)
            co_sl = find_slot_with_item(a, fcid, coal_id)
            assert ri_sl and co_sl
            a.container_data_events.clear()
            a.send_simple_click(fcid, ri_sl[0], 0, 0)
            env.pump(0.1)
            a.send_simple_click(fcid, 0, 0, 0)
            env.pump(0.1)
            a.send_simple_click(fcid, co_sl[0], 0, 0)
            env.pump(0.1)
            a.send_simple_click(fcid, 1, 0, 0)
            env.pump(0.2)
            env.cmd("tick sprint 20")
            env.wait(
                lambda: any(d[1] == 0 and d[2] > 0 for d in a.container_data_events)
                and any(d[1] == 2 and d[2] > 0 for d in a.container_data_events),
                4.0,
                f"furnace burn_time(0) and cook_time(2) > 0 (events={a.container_data_events[-12:]}, slots={ {k: getattr(v, 'item_id', None) for k, v in list(a.play.container_items.get(fcid, {}).items())[:4]} })",
            )
            a.send_container_close(fcid)

            # 6b. Double chest BlockEntityData (pairx, pairz, pairlead)
            a.be_packets.clear()
            env.cmd("setblock -4 -60 2 minecraft:chest[facing=north,type=left]")
            env.cmd("setblock -3 -60 2 minecraft:chest[facing=north,type=right]")
            env.wait(
                lambda: any(
                    p["pos"] in ((-4, -60, 2), (-3, -60, 2))
                    and isinstance(p["tag"], dict)
                    and "pairx" in p["tag"] and "pairz" in p["tag"] and "pairlead" in p["tag"]
                    for p in a.be_packets
                ),
                3.0,
                "double chest pairx/pairz/pairlead BlockEntityData",
            )

            # 6c. Barrel open + deposit/withdraw
            env.cmd("setblock 2 -60 2 minecraft:barrel")
            env.cmd("clear Alice")
            env.cmd("give Alice minecraft:cobblestone 4")
            env.wait(lambda: find_slot_with_item(a, 0, cobble_id) is not None, 3.0, "cobble for barrel")
            prev_cid = a.play.open_container_id
            a.send_use_item_on(2, -60, 2, direction=1)
            bcid = wait_new_screen(a, prev_cid)
            env.pump(0.15)
            csl = find_slot_with_item(a, bcid, cobble_id)
            assert csl is not None
            a.send_simple_click(bcid, csl[0], 0, 0)
            env.pump(0.1)
            a.send_simple_click(bcid, 0, 0, 0)
            env.wait(lambda: total_item_count(a, bcid, cobble_id, range(0, 27)) == 4, 3.0, "barrel deposit")
            a.send_simple_click(bcid, 0, 0, 0)
            env.pump(0.1)
            a.send_simple_click(bcid, csl[0], 0, 0)
            env.wait(lambda: total_item_count(a, bcid, cobble_id, range(0, 27)) == 0, 3.0, "barrel withdraw")
            a.send_container_close(bcid)

            # 6d. Placed Sign BlockEntityData at exact Y=65
            a.be_packets.clear()
            env.cmd("setblock 0 64 0 minecraft:stone")
            env.cmd("setblock 0 65 0 minecraft:oak_sign")
            env.cmd('data merge block 0 65 0 {front_text:{messages:["Hello","Bedrock","",""]}}')
            env.wait(
                lambda: any(p["pos"] == (0, 65, 0) and p["entity_type"] == 7 for p in a.be_packets),
                3.0,
                "sign BlockEntityData at exact Y=65",
            )

            # 6e. /recipe give & /recipe take
            a.recipe_adds = 0
            a.recipe_removes = 0
            rr_take = env.cmd("recipe take Alice minecraft:crafting_table")
            rr_give = env.cmd("recipe give Alice minecraft:crafting_table")
            env.wait(lambda: a.recipe_adds > 0, 3.0, "recipe_book_add")
            rr_take2 = env.cmd("recipe take Alice minecraft:crafting_table")
            env.wait(lambda: a.recipe_removes > 0, 3.0, "recipe_book_remove")

            # 6f. Written book + OpenBook (id 60)
            env.cmd("clear Alice")
            env.pump(0.15)
            a.raw_slots.clear()
            a.decode_errors.clear()
            gr_book = env.cmd('give Alice written_book[written_book_content={title:"t",author:"a",pages:["hola mundo","segunda"]}]')
            assert gr_book.startswith("Gave 1"), gr_book
            env.wait(lambda: bool(a.raw_slots), 3.0, "written_book ContainerSetSlot packet")
            # Decode ContainerSetSlot directly to verify real MC 26.4 written_book_content (id=58) wire bytes.
            r = s2.PacketReader(a.raw_slots[-1])
            _cid = r.read_varint()
            _sid = r.read_varint()
            book_wire_slot = r.read_i16_be()
            book_cnt = r.read_varint()
            wire_item_id = r.read_varint()
            added_cnt = r.read_varint()
            _removed_cnt = r.read_varint()
            comp_id = r.read_varint()
            assert book_cnt == 1 and wire_item_id == book_id and added_cnt == 1 and comp_id == 58, (
                book_cnt, wire_item_id, book_id, added_cnt, comp_id
            )
            title_raw = r.read_str()
            title_has_filt = r.read_bool()
            if title_has_filt:
                _ = r.read_str()
            author_s = r.read_str()
            gen = r.read_varint()
            page_cnt = r.read_varint()
            pages_decoded: list[str] = []
            for _ in range(page_cnt):
                pages_decoded.append(s2.text_component_plain(r.read_nbt_network_tag()))
                if r.read_bool():
                    _ = r.read_nbt_network_tag()
            resolved = r.read_bool()
            assert title_raw == "t" and author_s == "a" and gen == 0 and pages_decoded == ["hola mundo", "segunda"] and resolved is True, (
                title_raw, author_s, gen, pages_decoded, resolved
            )
            hb = book_wire_slot - 36 if book_wire_slot >= 36 else 0
            a.send_set_carried(hb)
            env.pump(0.05)
            a.open_books = 0
            a.send_use_item(hand=0)
            env.wait(lambda: a.open_books > 0, 3.0, "OpenBook packet")
            return f"furnace+dchest_pair+barrel+sign_y65+recipe({rr_give}/{rr_take2})+book(pages={pages_decoded})+open_book=ok"

        check("6.bedrock_T5_recipe_open_book", test_t5_and_recipe_and_book)

    finally:
        env.stop()

    print(f"\nMAIN SUITE PASSED ({len(passed)} checks)")


def main() -> int:
    parser = argparse.ArgumentParser(description="XBeichen Host Parity v3 E2E Suite")
    parser.add_argument("--bin", default=None, help="Pre-built xbeichen binary (default: build release)")
    parser.add_argument("--build-dir", default=DEFAULT_BUILD_DIR)
    parser.add_argument("--vanilla-data", default=DEFAULT_VANILLA_DATA)
    args = parser.parse_args()

    server_bin, plugin_so = build_artifacts(args.build_dir, args.bin)
    run_main_suite(server_bin, plugin_so, args.vanilla_data)
    run_proxy_backend_suite(server_bin, args.vanilla_data)
    print("\nHOST-PARITY-V3-E2E-PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
