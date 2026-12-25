#!/usr/bin/env python3
"""Stage 5 end-to-end verification suite for XBeichen (MC 26.4 / protocol 778).

Stdlib-only, event-driven verification reusing stage2_e2e and stage4_e2e helpers
without modifying them. Every Stage 5 packet ID, ordinal, and byte layout matches
`pkg/xb_proto/stage5_packets.blood`.

Suites:
  1. Build `xb_probe` & `xbeichen` (--export-rt) and run `xb_probe pvp` parity matrix (6/6)
  2. Live 2-player PvP combat (sword + armor mitigation + knockback), shield block &
     axe 5s disable, Totem of Undying, lethal kill, death-drop conservation, pickup & respawn
  3. Live transactional inventory, 2x2 crafting & anti-dupe wire check + offhand swap +
     eating golden apple
  4. Optional live `beichenmc-proxy` -> `xbeichen` PvP hit, totem & respawn (--proxy-bin)

Use --self-test to verify all Stage 5 packet codecs, Stage5MCClient tracking,
RCON parsers, and CLI builders offline with no server binary needed.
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
from dataclasses import dataclass, field
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402
import stage4_e2e as s4  # noqa: E402

E2EError = s2.E2EError
REPO_ROOT = s2.REPO_ROOT

# ---------------------------------------------------------------------------
# MC 26.4 (protocol 778) Stage 5 Packet IDs & Constants
# (exact match to pkg/xb_proto/stage5_packets.blood)
# ---------------------------------------------------------------------------

PLAY_CB_ANIMATE = 3
PLAY_CB_CONTAINER_CLOSE = 18
PLAY_CB_CONTAINER_SET_CONTENT = 19
PLAY_CB_CONTAINER_SET_DATA = 20
PLAY_CB_CONTAINER_SET_SLOT = 21
PLAY_CB_COOLDOWN = 23
PLAY_CB_DAMAGE_EVENT = 26
PLAY_CB_ENTITY_EVENT = 35
PLAY_CB_HURT_ANIMATION = 44
PLAY_CB_OPEN_SCREEN = 61
PLAY_CB_PLAYER_COMBAT_KILL = 70
PLAY_CB_REMOVE_MOB_EFFECT = 80
PLAY_CB_RESPAWN = 85
PLAY_CB_SET_CURSOR_ITEM = 99
PLAY_CB_SET_ENTITY_DATA = 102
PLAY_CB_SET_ENTITY_MOTION = 104
PLAY_CB_SET_EQUIPMENT = 105
PLAY_CB_SET_HEALTH = 107
PLAY_CB_TAKE_ITEM_ENTITY = 128
PLAY_CB_UPDATE_MOB_EFFECT = 136

PLAY_SB_ATTACK = 1
PLAY_SB_CLIENT_COMMAND = 12
PLAY_SB_CONTAINER_CLICK = 18
PLAY_SB_CONTAINER_CLOSE = 19
PLAY_SB_INTERACT = 26
PLAY_SB_PLAYER_ACTION = 41
PLAY_SB_PLAYER_COMMAND = 42
PLAY_SB_PLAYER_INPUT = 43
PLAY_SB_SET_CARRIED_ITEM = 54
PLAY_SB_USE_ITEM_ON = 66
PLAY_SB_USE_ITEM = 67

# EntityEvent status byte constants.
ENTITY_EVENT_DEATH = 3
ENTITY_EVENT_USE_ITEM_COMPLETE = 9
ENTITY_EVENT_SHIELD_BLOCK = 29
ENTITY_EVENT_SHIELD_BREAK = 30
ENTITY_EVENT_TOTEM = 35

# Mob effect registry IDs (vanilla-data/data/registries.json, 0-based protocol IDs).
MOB_EFFECT_REGENERATION = 9
MOB_EFFECT_ABSORPTION = 21

# Animate action bytes (MC 26.4 protocol 778).
ANIMATE_WAKE_UP = 0
ANIMATE_CRIT = 1
ANIMATE_MAGIC_CRIT = 2

# Respawn keep-data bit flags.
RESPAWN_KEEP_ATTRIBUTE_MODIFIERS = 1
RESPAWN_KEEP_ENTITY_DATA = 2
RESPAWN_KEEP_ALL_DATA = 3

# UpdateMobEffect flags bits.
MOB_EFFECT_AMBIENT = 1
MOB_EFFECT_VISIBLE = 2
MOB_EFFECT_SHOW_ICON = 4
MOB_EFFECT_BLEND = 8

# EquipmentSlot enum ordinals (SetEquipment).
EQUIP_MAIN_HAND = 0
EQUIP_OFF_HAND = 1
EQUIP_FEET = 2
EQUIP_LEGS = 3
EQUIP_CHEST = 4
EQUIP_HEAD = 5
EQUIP_BODY = 6
EQUIP_SADDLE = 7

# ClientCommand action ordinals.
CLIENT_CMD_PERFORM_RESPAWN = 0
CLIENT_CMD_REQUEST_STATS = 1
CLIENT_CMD_REQUEST_GAMERULE_VALUES = 2

# ContainerInput ordinals (ServerboundContainerClickPacket).
CONTAINER_INPUT_PICKUP = 0
CONTAINER_INPUT_QUICK_MOVE = 1
CONTAINER_INPUT_SWAP = 2
CONTAINER_INPUT_CLONE = 3
CONTAINER_INPUT_THROW = 4
CONTAINER_INPUT_QUICK_CRAFT = 5
CONTAINER_INPUT_PICKUP_ALL = 6

# PlayerAction ordinals (MC 26.4 protocol 778; CANCEL_USE_ITEM inserted at 7).
PLAYER_ACTION_START_DESTROY_BLOCK = 0
PLAYER_ACTION_CHANGE_DESTROY_DIRECTION = 1
PLAYER_ACTION_ABORT_DESTROY_BLOCK = 2
PLAYER_ACTION_STOP_DESTROY_BLOCK = 3
PLAYER_ACTION_DROP_ALL_ITEMS = 4
PLAYER_ACTION_DROP_ITEM = 5
PLAYER_ACTION_RELEASE_USE_ITEM = 6
PLAYER_ACTION_CANCEL_USE_ITEM = 7
PLAYER_ACTION_SWAP_ITEM_WITH_OFFHAND = 8
PLAYER_ACTION_STAB = 9

# PlayerCommand ordinals (MC 26.4 protocol 778).
PLAYER_CMD_STOP_SLEEPING = 0
PLAYER_CMD_START_SPRINTING = 1
PLAYER_CMD_STOP_SPRINTING = 2
PLAYER_CMD_START_RIDING_JUMP = 3
PLAYER_CMD_STOP_RIDING_JUMP = 4
PLAYER_CMD_OPEN_INVENTORY = 5
PLAYER_CMD_START_FALL_FLYING = 6

# PlayerInput flags bits.
INPUT_FORWARD = 1
INPUT_BACKWARD = 2
INPUT_LEFT = 4
INPUT_RIGHT = 8
INPUT_JUMP = 16
INPUT_SHIFT = 32
INPUT_SPRINT = 64

MAX_HASHED_PATCH_ENTRIES = 256
MAX_CONTAINER_CHANGED_SLOTS = 128

# LpVec3 constants (exact match to pkg/xb_proto/play_packets.blood).
_LP_DATA_MASK = 0x7FFF
_LP_MAX_QUANT = 32766.0
_LP_ABS_MAX = 1.717_986_918_3e10
_LP_ABS_MIN = 3.051_944_088_384_301e-5

DEFAULT_RCON_PASSWORD = "xbtest"
DEFAULT_PROXY_SECRET = "proxy-s5-vel-secret-264"

# Expected vanilla MC 26.4 diamond sword (7.0 dmg) vs full diamond armor (20 armor, 8 toughness).
DIAMOND_SWORD_RAW_DAMAGE = 7.0
EXPECTED_DIAMOND_SWORD_ARMOR_DMG = DIAMOND_SWORD_RAW_DAMAGE * (
    1.0 - (20.0 - 7.0 / (2.0 + 8.0 / 4.0)) / 25.0
)  # 1.89

# RCON response regexes (contract shared with server-s5).
XGAMEMODE_RE = re.compile(r"^Gamemode\s+(\S+)=(\S+)\s*$")
XGIVE_RE = re.compile(r"^Gave\s+(\S+)\s+(\S+)\s+x(\d+)\s+\(slot=(-?\d+)\)\s*$")
XEQUIP_RE = re.compile(r"^Equipped\s+(\S+)\s+(\S+)\s*$")
XEFFECT_RE = re.compile(r"^Applied\s+(\S+)\s+amp=(-?\d+)\s+dur=(-?\d+)\s+to\s+(\S+)\s*$")
XHEALTH_RE = re.compile(
    r"^Health\s+(\S+)\s+hp=([-0-9.]+)\s+absorption=([-0-9.]+)\s+"
    r"food=(\d+)\s+sat=([-0-9.]+)\s+dead=(true|false)\s+gamemode=(\S+)\s*$"
)
XINV_RE = re.compile(
    r"^Inv\s+(\S+)\s+total=(\d+)\s+held_slot=(\d+)\s+held_id=(-?\d+)\s+"
    r"held_count=(\d+)\s+offhand_id=(-?\d+)\s+offhand_count=(\d+)\s+cursor_count=(\d+)\s*$"
)
XHEAL_RE = re.compile(r"^Healed\s+(\S+)\s*$")
XDAMAGE_RE = re.compile(
    r"^Damaged\s+(\S+)\s+dmg=([-0-9.]+)\s+hp=([-0-9.]+)\s+"
    r"totem=(true|false)\s+dead=(true|false)\s*$"
)


# ---------------------------------------------------------------------------
# Stage 5 Wire Types & Helper Codecs
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class WireItemStack:
    count: int = 0
    item_id: int = 0
    # MC 26.4 data-component patch: `(component_id, raw_payload_bytes)` for added
    # components and the removed component ids. Mirrors `tools/wire_parity_diff.py`.
    patch_added: tuple[tuple[int, bytes], ...] = ()
    patch_removed: tuple[int, ...] = ()

    @staticmethod
    def empty() -> "WireItemStack":
        return WireItemStack(0, 0)

    def is_empty(self) -> bool:
        return self.count <= 0

    def has_patch(self) -> bool:
        return bool(self.patch_added or self.patch_removed)


@dataclass(frozen=True)
class HashedComponentEntry:
    component_id: int
    hash_val: int


@dataclass(frozen=True)
class HashedPatchMap:
    added: tuple[HashedComponentEntry, ...] = ()
    removed: tuple[int, ...] = ()

    @staticmethod
    def empty() -> "HashedPatchMap":
        return HashedPatchMap((), ())


@dataclass(frozen=True)
class HashedStack:
    """MC 26.4 HashedStack (`bool(false)` or `bool(true) || item_id || count || patch`)."""

    item_id: Optional[int] = None
    count: int = 0
    patch: HashedPatchMap = field(default_factory=HashedPatchMap.empty)

    @staticmethod
    def empty() -> "HashedStack":
        return HashedStack(None, 0, HashedPatchMap.empty())

    @staticmethod
    def item(
        item_id: int, count: int, patch: Optional[HashedPatchMap] = None
    ) -> "HashedStack":
        if count <= 0:
            return HashedStack.empty()
        return HashedStack(item_id, count, patch if patch is not None else HashedPatchMap.empty())

    def is_empty(self) -> bool:
        return self.item_id is None or self.count <= 0


def _lp_sanitize(v: float) -> float:
    if math.isnan(v):
        return 0.0
    if v < -_LP_ABS_MAX:
        return -_LP_ABS_MAX
    if v > _LP_ABS_MAX:
        return _LP_ABS_MAX
    return v


def _lp_pack(v: float) -> int:
    return int(round((v * 0.5 + 0.5) * _LP_MAX_QUANT)) & _LP_DATA_MASK


def write_lp_vec3(vx: float, vy: float, vz: float, w: s2.PacketWriter) -> None:
    """Encode MC 26.4 LpVec3 matching pkg/xb_proto/play_packets.blood byte-for-byte."""
    x = _lp_sanitize(vx)
    y = _lp_sanitize(vy)
    z = _lp_sanitize(vz)
    chess = max(abs(x), abs(y), abs(z))
    if chess < _LP_ABS_MIN:
        w.write_u8(0)
        return
    scale = int(math.ceil(chess))
    partial = (scale & 3) != scale
    markers = ((scale & 3) | 4) if partial else scale
    sf = float(scale)
    packed = (
        markers
        | (_lp_pack(x / sf) << 3)
        | (_lp_pack(y / sf) << 18)
        | (_lp_pack(z / sf) << 33)
    )
    w.write_u8(packed & 0xFF)
    w.write_u8((packed >> 8) & 0xFF)
    w.write_u32_be((packed >> 16) & 0xFFFFFFFF)
    if partial:
        w.write_varint(scale >> 2)


def encode_nbt_string_tag(text: str) -> bytes:
    """Encode a rootless MC 1.20.2+/26.4 network NBT TAG_String (type 8)."""
    enc = text.encode("utf-8")
    w = s2.PacketWriter()
    w.write_u8(8)
    w.write_u16_be(len(enc))
    w.write_bytes(enc)
    return w.to_bytes()


def write_wire_item_stack(stack: WireItemStack, w: s2.PacketWriter) -> None:
    if stack.count <= 0:
        w.write_varint(0)
        return
    w.write_varint(stack.count)
    w.write_varint(stack.item_id)
    w.write_varint(len(stack.patch_added))
    w.write_varint(len(stack.patch_removed))
    for comp_id, payload in stack.patch_added:
        w.write_varint(comp_id)
        w.write_bytes(payload)
    for comp_id in stack.patch_removed:
        w.write_varint(comp_id)


# MC 26.4 `minecraft:data_component_type` protocol IDs (vanilla-data registries.json).
_COMPONENT_NAMES: dict[int, str] = {
    0: "custom_data", 1: "max_stack_size", 2: "max_damage", 3: "damage",
    4: "unbreakable", 5: "use_effects", 6: "custom_name", 7: "minimum_attack_charge",
    8: "damage_type", 9: "item_name", 10: "item_model", 11: "lore",
    12: "rarity", 13: "enchantments", 14: "can_place_on", 15: "can_break",
    16: "attribute_modifiers", 17: "custom_model_data", 18: "tooltip_display", 19: "repair_cost",
    20: "creative_slot_lock", 21: "enchantment_glint_override", 22: "intangible_projectile", 23: "food",
    24: "consumable", 25: "use_remainder", 26: "use_cooldown", 27: "damage_resistant",
    28: "tool", 29: "weapon", 30: "attack_range", 31: "enchantable",
    32: "equippable", 33: "repairable", 34: "glider", 35: "tooltip_style",
    36: "death_protection", 37: "blocks_attacks", 38: "piercing_weapon", 39: "kinetic_weapon",
    40: "attack_animation", 41: "interact_animation", 42: "additional_trade_cost", 43: "block_transformer",
    44: "villager_food", 45: "dispense_behavior", 46: "stored_enchantments", 47: "dye",
    48: "dyed_color", 49: "map_id", 50: "map_decorations", 51: "map_post_processing",
    52: "charged_projectiles", 53: "bundle_contents", 54: "potion_contents", 55: "potion_duration_scale",
    56: "suspicious_stew_effects", 57: "writable_book_content", 58: "written_book_content", 59: "trim",
    60: "debug_stick_state", 61: "entity_data", 62: "bucket_entity_data", 63: "block_entity_data",
    64: "instrument", 65: "provides_trim_material", 66: "ominous_bottle_amplifier", 67: "jukebox_playable",
    68: "provides_banner_patterns", 69: "recipes", 70: "lodestone_tracker", 71: "firework_explosion",
    72: "fireworks", 73: "profile", 74: "note_block_sound", 75: "banner_patterns",
    76: "base_color", 77: "pot_decorations", 78: "container", 79: "block_state",
    80: "bees", 81: "sulfur_cube_content", 82: "lock", 83: "container_loot",
    84: "break_sound", 85: "compostable", 86: "cooking_fuel", 87: "brewing_fuel",
    88: "mob_visibility", 89: "villager/variant", 90: "wolf/variant", 91: "wolf/sound_variant",
    92: "wolf/collar", 93: "fox/variant", 94: "salmon/size", 95: "parrot/variant",
    96: "tropical_fish/pattern", 97: "tropical_fish/base_color", 98: "tropical_fish/pattern_color",
    99: "mooshroom/variant", 100: "rabbit/variant", 101: "pig/variant", 102: "pig/sound_variant",
    103: "cow/variant", 104: "cow/sound_variant", 105: "chicken/variant", 106: "chicken/sound_variant",
    107: "zombie_nautilus/variant", 108: "frog/variant", 109: "horse/variant", 110: "painting/variant",
    111: "llama/variant", 112: "axolotl/variant", 113: "cat/variant", 114: "cat/sound_variant",
    115: "cat/collar", 116: "sheep/color", 117: "shulker/color", 118: "provides_pottery_pattern",
    119: "sign_text_front", 120: "sign_text_back", 121: "waxed", 122: "cushion/color",
}


def _read_opt_id(r: s2.PacketReader) -> Optional[str]:
    return r.read_str(32767) if r.read_bool() else None


def _read_profile_properties(r: s2.PacketReader) -> list[tuple[str, str, Optional[str]]]:
    n = r.read_varint()
    if n < 0 or n > 64:
        raise E2EError(f"WireItemStack: bad profile properties count {n}")
    out: list[tuple[str, str, Optional[str]]] = []
    for _ in range(n):
        name = r.read_str(64)
        value = r.read_str(32767)
        sig = r.read_str(1024) if r.read_bool() else None
        out.append((name, value, sig))
    return out


def _read_resolvable_profile(r: s2.PacketReader) -> None:
    if r.read_bool():
        r.read_uuid()
        r.read_str(16)
        _read_profile_properties(r)
    else:
        if r.read_bool():
            r.read_str(16)
        if r.read_bool():
            r.read_uuid()
        _read_profile_properties(r)
    _read_opt_id(r)  # body
    _read_opt_id(r)  # cape
    _read_opt_id(r)  # elytra
    if r.read_bool():
        r.read_bool()  # model_slim


def _read_mob_effect_details(r: s2.PacketReader, has_effect: bool) -> None:
    if has_effect:
        r.read_varint()  # effect id
    r.read_varint()  # amplifier
    r.read_varint()  # duration
    r.read_bool()    # ambient
    r.read_bool()    # show particles
    r.read_bool()    # show icon
    if r.read_bool():
        _read_mob_effect_details(r, False)


def _read_item_template(r: s2.PacketReader) -> None:
    r.read_varint()  # item id
    r.read_varint()  # count
    added_n = r.read_varint()
    removed_n = r.read_varint()
    if added_n < 0 or removed_n < 0 or added_n > 256 or removed_n > 256:
        raise E2EError(f"WireItemStack: bad nested patch counts {added_n}/{removed_n}")
    for _ in range(added_n):
        _read_component_value(r, r.read_varint())
    for _ in range(removed_n):
        r.read_varint()


def _read_component_value(r: s2.PacketReader, comp_id: int) -> None:
    """Skips one MC 26.4 data-component payload (mirrors `wire_parity_diff.py`)."""
    short = _COMPONENT_NAMES.get(comp_id, f"component#{comp_id}")
    if short in ("max_stack_size", "max_damage", "damage", "repair_cost",
                 "additional_trade_cost", "ominous_bottle_amplifier", "map_id",
                 "rarity", "map_post_processing", "dye", "dyed_color", "base_color",
                 "instrument"):
        r.read_varint()
    elif short in ("minimum_attack_charge", "potion_duration_scale"):
        r.read_f32_be()
    elif short == "enchantment_glint_override":
        r.read_bool()
    elif short in ("unbreakable", "creative_slot_lock", "glider", "waxed"):
        pass
    elif short in ("custom_name", "item_name"):
        r.read_nbt_network_tag()
    elif short in ("item_model", "tooltip_style", "note_block_sound"):
        r.read_str(32767)
    elif short == "lore":
        n = r.read_varint()
        if n < 0 or n > 256:
            raise E2EError(f"WireItemStack: bad lore count {n}")
        for _ in range(n):
            r.read_nbt_network_tag()
    elif short in ("enchantments", "stored_enchantments"):
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise E2EError(f"WireItemStack: bad enchantments count {n}")
        for _ in range(n):
            r.read_varint()
            r.read_varint()
    elif short == "attribute_modifiers":
        n = r.read_varint()
        if n < 0 or n > 256:
            raise E2EError(f"WireItemStack: bad attribute_modifiers count {n}")
        for _ in range(n):
            r.read_varint()  # attribute
            r.read_str(32767)  # modifier id
            r.read_f64_be()
            r.read_varint()  # operation
            r.read_varint()  # slot group
            disp = r.read_varint()
            if disp == 2:
                r.read_nbt_network_tag()
            elif disp not in (0, 1):
                raise E2EError(f"WireItemStack: bad attribute display type {disp}")
    elif short == "potion_contents":
        if r.read_bool():
            r.read_varint()
        if r.read_bool():
            r.read_i32_be()
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise E2EError(f"WireItemStack: bad potion effects count {n}")
        for _ in range(n):
            _read_mob_effect_details(r, True)
        if r.read_bool():
            r.read_str(32767)
    elif short in ("custom_data", "bucket_entity_data"):
        r.read_nbt_network_tag()
    elif short == "entity_data":
        r.read_varint()
        r.read_nbt_network_tag()
    elif short == "profile":
        _read_resolvable_profile(r)
    elif short == "food":
        r.read_varint()
        r.read_f32_be()
        r.read_bool()
    elif short == "use_cooldown":
        r.read_f32_be()
        if r.read_bool():
            r.read_str(32767)
    elif short == "use_effects":
        r.read_bool()
        r.read_bool()
        r.read_f32_be()
    elif short == "weapon":
        r.read_varint()
        r.read_f32_be()
    elif short == "custom_model_data":
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise E2EError(f"WireItemStack: bad custom_model_data floats {n}")
        for _ in range(n):
            r.read_f32_be()
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise E2EError(f"WireItemStack: bad custom_model_data flags {n}")
        for _ in range(n):
            r.read_bool()
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise E2EError(f"WireItemStack: bad custom_model_data strings {n}")
        for _ in range(n):
            r.read_str(32767)
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise E2EError(f"WireItemStack: bad custom_model_data colors {n}")
        for _ in range(n):
            r.read_i32_be()
    elif short == "tooltip_display":
        r.read_bool()
        r.read_bool()
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise E2EError(f"WireItemStack: bad tooltip hidden count {n}")
        for _ in range(n):
            r.read_varint()
    elif short in ("charged_projectiles", "bundle_contents"):
        n = r.read_varint()
        if n < 0 or n > 256:
            raise E2EError(f"WireItemStack: bad item template list {n}")
        for _ in range(n):
            _read_item_template(r)
    elif short == "container":
        n = r.read_varint()
        if n < 0 or n > 256:
            raise E2EError(f"WireItemStack: bad container list {n}")
        for _ in range(n):
            if r.read_bool():
                _read_item_template(r)
    elif short == "pot_decorations":
        for _ in range(4):
            if r.read_bool():
                _read_item_template(r)
    elif short in ("use_remainder", "sulfur_cube_content"):
        _read_item_template(r)
    elif short == "suspicious_stew_effects":
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise E2EError(f"WireItemStack: bad stew effects count {n}")
        for _ in range(n):
            r.read_varint()
            r.read_varint()
    elif short == "attack_range":
        for _ in range(6):
            r.read_f32_be()
    else:
        raise E2EError(f"WireItemStack: unsupported data component {short} (id={comp_id})")


def read_wire_item_stack(r: s2.PacketReader) -> WireItemStack:
    count = r.read_varint()
    if count <= 0:
        return WireItemStack.empty()
    item_id = r.read_varint()
    if item_id < 0 or item_id > 65535:
        raise E2EError(f"WireItemStack: bad item registry id {item_id}")
    added_n = r.read_varint()
    removed_n = r.read_varint()
    if added_n < 0 or removed_n < 0 or added_n > 256 or removed_n > 256:
        raise E2EError(
            f"WireItemStack: bad component patch counts added={added_n}, removed={removed_n}"
        )
    added: list[tuple[int, bytes]] = []
    for _ in range(added_n):
        comp_id = r.read_varint()
        start = r.pos
        _read_component_value(r, comp_id)
        added.append((comp_id, r.data[start:r.pos]))
    removed = tuple(r.read_varint() for _ in range(removed_n))
    return WireItemStack(
        count=count,
        item_id=item_id,
        patch_added=tuple(added),
        patch_removed=removed,
    )


def write_hashed_patch_map(patch: HashedPatchMap, w: s2.PacketWriter) -> None:
    w.write_varint(len(patch.added))
    for entry in patch.added:
        w.write_varint(entry.component_id)
        w.write_i32_be(entry.hash_val)
    w.write_varint(len(patch.removed))
    for comp_id in patch.removed:
        w.write_varint(comp_id)


def read_hashed_patch_map(r: s2.PacketReader) -> HashedPatchMap:
    added_n = r.read_varint()
    if added_n < 0 or added_n > MAX_HASHED_PATCH_ENTRIES or added_n > r.remaining() // 5:
        raise E2EError(f"HashedPatchMap: invalid added count {added_n}")
    added = tuple(
        HashedComponentEntry(r.read_varint(), r.read_i32_be()) for _ in range(added_n)
    )
    removed_n = r.read_varint()
    if removed_n < 0 or removed_n > MAX_HASHED_PATCH_ENTRIES or removed_n > r.remaining():
        raise E2EError(f"HashedPatchMap: invalid removed count {removed_n}")
    removed = tuple(r.read_varint() for _ in range(removed_n))
    return HashedPatchMap(added=added, removed=removed)


def write_hashed_stack(stack: HashedStack, w: s2.PacketWriter) -> None:
    if stack.is_empty():
        w.write_bool(False)
        return
    assert stack.item_id is not None
    w.write_bool(True)
    w.write_varint(stack.item_id)
    w.write_varint(stack.count)
    write_hashed_patch_map(stack.patch, w)


def read_hashed_stack(r: s2.PacketReader) -> HashedStack:
    if not r.read_bool():
        return HashedStack.empty()
    item_id = r.read_varint()
    count = r.read_varint()
    patch = read_hashed_patch_map(r)
    return HashedStack(item_id=item_id, count=count, patch=patch)


def _write_common_player_spawn_info(info: dict[str, Any], w: s2.PacketWriter) -> None:
    w.write_varint(info["dimension_type"])
    w.write_str(info["dimension"])
    w.write_varint(info["game_type"])
    prev = info.get("previous_game_type")
    w.write_varint(0 if prev is None else prev + 1)
    w.write_bool(bool(info["is_flat"]))
    last_death = info.get("last_death_location")
    if last_death is None:
        w.write_bool(False)
    else:
        w.write_bool(True)
        w.write_str(last_death[0])
        dx, dy, dz = last_death[1]
        w.write_position(dx, dy, dz)
    w.write_varint(info["portal_cooldown"])
    w.write_varint(info["sea_level"])


def _read_common_player_spawn_info(r: s2.PacketReader) -> dict[str, Any]:
    dim_type = r.read_varint()
    dim = r.read_str()
    game_type = r.read_varint()
    prev_raw = r.read_varint()
    prev = None if prev_raw <= 0 else prev_raw - 1
    is_flat = r.read_bool()
    last_death = None
    if r.read_bool():
        ld_dim = r.read_str()
        ld_pos = r.read_position()
        last_death = (ld_dim, ld_pos)
    portal_cooldown = r.read_varint()
    sea_level = r.read_varint()
    return {
        "dimension_type": dim_type,
        "dimension": dim,
        "game_type": game_type,
        "previous_game_type": prev,
        "is_flat": is_flat,
        "last_death_location": last_death,
        "portal_cooldown": portal_cooldown,
        "sea_level": sea_level,
    }


# ---------------------------------------------------------------------------
# Stage 5 Play Clientbound Decoders (and Encoders for self-test)
# ---------------------------------------------------------------------------


def encode_animate(entity_id: int, action: int) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    w.write_u8(action)
    return w.to_bytes()


def parse_animate(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    entity_id = r.read_varint()
    action = r.read_u8()
    if r.remaining() != 0:
        raise E2EError(f"Animate: {r.remaining()} trailing bytes")
    return {"entity_id": entity_id, "action": action}


def encode_container_close_cb(container_id: int) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(container_id)
    return w.to_bytes()


def parse_container_close_cb(payload: bytes) -> int:
    r = s2.PacketReader(payload)
    cid = r.read_varint()
    if r.remaining() != 0:
        raise E2EError(f"ContainerClose: {r.remaining()} trailing bytes")
    return cid


def encode_container_set_content(
    container_id: int,
    state_id: int,
    items: list[WireItemStack],
    carried: WireItemStack,
) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(container_id)
    w.write_varint(state_id)
    w.write_varint(len(items))
    for st in items:
        write_wire_item_stack(st, w)
    write_wire_item_stack(carried, w)
    return w.to_bytes()


def parse_container_set_content(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    container_id = r.read_varint()
    state_id = r.read_varint()
    count = r.read_varint()
    if count < 0 or count > r.remaining():
        raise E2EError(f"ContainerSetContent: invalid item count {count}")
    items = [read_wire_item_stack(r) for _ in range(count)]
    carried = read_wire_item_stack(r)
    if r.remaining() != 0:
        raise E2EError(f"ContainerSetContent: {r.remaining()} trailing bytes")
    return {
        "container_id": container_id,
        "state_id": state_id,
        "items": items,
        "carried": carried,
    }


def encode_container_set_data(container_id: int, data_id: int, value: int) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(container_id)
    w.write_i16_be(data_id)
    w.write_i16_be(value)
    return w.to_bytes()


def parse_container_set_data(payload: bytes) -> dict[str, int]:
    r = s2.PacketReader(payload)
    container_id = r.read_varint()
    data_id = r.read_i16_be()
    value = r.read_i16_be()
    if r.remaining() != 0:
        raise E2EError(f"ContainerSetData: {r.remaining()} trailing bytes")
    return {"container_id": container_id, "id": data_id, "value": value}


def encode_container_set_slot(
    container_id: int, state_id: int, slot: int, stack: WireItemStack
) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(container_id)
    w.write_varint(state_id)
    w.write_i16_be(slot)
    write_wire_item_stack(stack, w)
    return w.to_bytes()


def parse_container_set_slot(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    container_id = r.read_varint()
    state_id = r.read_varint()
    slot = r.read_i16_be()
    stack = read_wire_item_stack(r)
    if r.remaining() != 0:
        raise E2EError(f"ContainerSetSlot: {r.remaining()} trailing bytes")
    return {
        "container_id": container_id,
        "state_id": state_id,
        "slot": slot,
        "stack": stack,
    }


def encode_cooldown(group: str, duration_ticks: int) -> bytes:
    w = s2.PacketWriter()
    w.write_str(group)
    w.write_varint(duration_ticks)
    return w.to_bytes()


def parse_cooldown(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    group = r.read_str()
    duration = r.read_varint()
    if r.remaining() != 0:
        raise E2EError(f"Cooldown: {r.remaining()} trailing bytes")
    return {"cooldown_group": group, "duration_ticks": duration}


def encode_damage_event(
    entity_id: int,
    source_type: int,
    source_cause_id: int = -1,
    source_direct_id: int = -1,
    source_position: Optional[tuple[float, float, float]] = None,
) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    w.write_varint(source_type)
    w.write_varint(source_cause_id + 1)
    w.write_varint(source_direct_id + 1)
    if source_position is None:
        w.write_bool(False)
    else:
        w.write_bool(True)
        w.write_f64_be(source_position[0])
        w.write_f64_be(source_position[1])
        w.write_f64_be(source_position[2])
    return w.to_bytes()


def parse_damage_event(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    entity_id = r.read_varint()
    source_type = r.read_varint()
    cause_id = r.read_varint() - 1
    direct_id = r.read_varint() - 1
    pos = None
    if r.read_bool():
        pos = (r.read_f64_be(), r.read_f64_be(), r.read_f64_be())
    if r.remaining() != 0:
        raise E2EError(f"DamageEvent: {r.remaining()} trailing bytes")
    return {
        "entity_id": entity_id,
        "source_type": source_type,
        "source_cause_id": cause_id,
        "source_direct_id": direct_id,
        "source_position": pos,
    }


def encode_entity_event(entity_id: int, event_id: int) -> bytes:
    w = s2.PacketWriter()
    w.write_i32_be(entity_id)
    w.write_i8(event_id)
    return w.to_bytes()


def parse_entity_event(payload: bytes) -> dict[str, int]:
    r = s2.PacketReader(payload)
    entity_id = r.read_i32_be()
    event_id = r.read_i8()
    if r.remaining() != 0:
        raise E2EError(f"EntityEvent: {r.remaining()} trailing bytes")
    return {"entity_id": entity_id, "event_id": event_id}


def encode_hurt_animation(entity_id: int, yaw: float) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    w.write_f32_be(yaw)
    return w.to_bytes()


def parse_hurt_animation(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    entity_id = r.read_varint()
    yaw = r.read_f32_be()
    if r.remaining() != 0:
        raise E2EError(f"HurtAnimation: {r.remaining()} trailing bytes")
    return {"entity_id": entity_id, "yaw": yaw}


def encode_open_screen(container_id: int, menu_type: int, title: str) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(container_id)
    w.write_varint(menu_type)
    w.write_bytes(encode_nbt_string_tag(title))
    return w.to_bytes()


def parse_open_screen(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    container_id = r.read_varint()
    menu_type = r.read_varint()
    title = s2.text_component_plain(r.read_nbt_network_tag())
    if r.remaining() != 0:
        raise E2EError(f"OpenScreen: {r.remaining()} trailing bytes")
    return {"container_id": container_id, "menu_type": menu_type, "title": title}


def encode_player_combat_kill(player_id: int, message: str) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(player_id)
    w.write_bytes(encode_nbt_string_tag(message))
    return w.to_bytes()


def parse_player_combat_kill(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    player_id = r.read_varint()
    message = s2.text_component_plain(r.read_nbt_network_tag())
    if r.remaining() != 0:
        raise E2EError(f"PlayerCombatKill: {r.remaining()} trailing bytes")
    return {"player_id": player_id, "message": message}


def encode_remove_mob_effect(entity_id: int, effect_id: int) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    w.write_varint(effect_id)
    return w.to_bytes()


def parse_remove_mob_effect(payload: bytes) -> dict[str, int]:
    r = s2.PacketReader(payload)
    entity_id = r.read_varint()
    effect_id = r.read_varint()
    if r.remaining() != 0:
        raise E2EError(f"RemoveMobEffect: {r.remaining()} trailing bytes")
    return {"entity_id": entity_id, "effect_id": effect_id}


def encode_respawn(common: dict[str, Any], data_to_keep: int) -> bytes:
    w = s2.PacketWriter()
    _write_common_player_spawn_info(common, w)
    w.write_u8(data_to_keep)
    return w.to_bytes()


def parse_respawn(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    common = _read_common_player_spawn_info(r)
    data_to_keep = r.read_u8()
    if r.remaining() != 0:
        raise E2EError(f"Respawn: {r.remaining()} trailing bytes")
    return {"common": common, "data_to_keep": data_to_keep}


def encode_set_cursor_item(contents: WireItemStack) -> bytes:
    w = s2.PacketWriter()
    write_wire_item_stack(contents, w)
    return w.to_bytes()


def parse_set_cursor_item(payload: bytes) -> WireItemStack:
    r = s2.PacketReader(payload)
    contents = read_wire_item_stack(r)
    if r.remaining() != 0:
        raise E2EError(f"SetCursorItem: {r.remaining()} trailing bytes")
    return contents


def encode_set_entity_data(entity_id: int, raw_entries: bytes) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    w.write_bytes(raw_entries)
    w.write_u8(0xFF)
    return w.to_bytes()


def parse_set_entity_data(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    entity_id = r.read_varint()
    rest = r.read_remaining()
    if not rest or rest[-1] != 0xFF:
        raise E2EError("SetEntityData missing 0xFF terminator")
    return {"entity_id": entity_id, "raw_entries": rest[:-1]}


def encode_set_entity_motion(entity_id: int, vx: float, vy: float, vz: float) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    write_lp_vec3(vx, vy, vz, w)
    return w.to_bytes()


def parse_set_entity_motion(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    entity_id = r.read_varint()
    vx, vy, vz = r.read_lp_vec3()
    if r.remaining() != 0:
        raise E2EError(f"SetEntityMotion: {r.remaining()} trailing bytes")
    return {"id": entity_id, "vx": vx, "vy": vy, "vz": vz}


def encode_set_equipment(entity_id: int, entries: list[tuple[int, WireItemStack]]) -> bytes:
    if not entries:
        raise ValueError("SetEquipment requires at least one entry")
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    last = len(entries) - 1
    for i, (slot, stack) in enumerate(entries):
        if slot < 0 or slot > EQUIP_SADDLE:
            raise ValueError(f"invalid equipment slot ordinal {slot}")
        w.write_u8((slot | 0x80) if i < last else slot)
        write_wire_item_stack(stack, w)
    return w.to_bytes()


def parse_set_equipment(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    entity_id = r.read_varint()
    entries: list[tuple[int, WireItemStack]] = []
    while True:
        b = r.read_u8()
        slot = b & 0x7F
        if slot > EQUIP_SADDLE:
            raise E2EError(f"SetEquipment: invalid slot ordinal {slot}")
        stack = read_wire_item_stack(r)
        entries.append((slot, stack))
        if (b & 0x80) == 0:
            break
    if r.remaining() != 0:
        raise E2EError(f"SetEquipment: {r.remaining()} trailing bytes")
    return {"entity_id": entity_id, "entries": entries}


def encode_set_health(health: float, food: int, saturation: float) -> bytes:
    w = s2.PacketWriter()
    w.write_f32_be(health)
    w.write_varint(food)
    w.write_f32_be(saturation)
    return w.to_bytes()


def parse_set_health(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    health = r.read_f32_be()
    food = r.read_varint()
    saturation = r.read_f32_be()
    if r.remaining() != 0:
        raise E2EError(f"SetHealth: {r.remaining()} trailing bytes")
    return {"health": health, "food": food, "saturation": saturation}


def encode_take_item_entity(item_id: int, player_id: int, amount: int) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(item_id)
    w.write_varint(player_id)
    w.write_varint(amount)
    return w.to_bytes()


def parse_take_item_entity(payload: bytes) -> dict[str, int]:
    r = s2.PacketReader(payload)
    item_id = r.read_varint()
    player_id = r.read_varint()
    amount = r.read_varint()
    if r.remaining() != 0:
        raise E2EError(f"TakeItemEntity: {r.remaining()} trailing bytes")
    return {"item_id": item_id, "player_id": player_id, "amount": amount}


def encode_update_mob_effect(
    entity_id: int, effect_id: int, amplifier: int, duration_ticks: int, flags: int
) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    w.write_varint(effect_id)
    w.write_varint(amplifier)
    w.write_varint(duration_ticks)
    w.write_u8(flags)
    return w.to_bytes()


def parse_update_mob_effect(payload: bytes) -> dict[str, int]:
    r = s2.PacketReader(payload)
    entity_id = r.read_varint()
    effect_id = r.read_varint()
    amplifier = r.read_varint()
    duration_ticks = r.read_varint()
    flags = r.read_u8()
    if r.remaining() != 0:
        raise E2EError(f"UpdateMobEffect: {r.remaining()} trailing bytes")
    return {
        "entity_id": entity_id,
        "effect_id": effect_id,
        "amplifier": amplifier,
        "duration_ticks": duration_ticks,
        "flags": flags,
    }


# ---------------------------------------------------------------------------
# Stage 5 Play Serverbound Encoders (and Decoders for self-test)
# ---------------------------------------------------------------------------


def encode_attack(entity_id: int) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    return w.to_bytes()


def encode_client_command(action: int = CLIENT_CMD_PERFORM_RESPAWN) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(action)
    return w.to_bytes()


def encode_set_carried_item(slot: int) -> bytes:
    w = s2.PacketWriter()
    w.write_i16_be(slot)
    return w.to_bytes()


def encode_player_command(entity_id: int, action: int, data: int = 0) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    w.write_varint(action)
    w.write_varint(data)
    return w.to_bytes()


def encode_player_action(
    action: int,
    x: int = 0,
    y: int = 0,
    z: int = 0,
    direction: int = 0,
    seq: int = 0,
) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(action)
    w.write_position(x, y, z)
    w.write_u8(direction)
    w.write_varint(seq)
    return w.to_bytes()


def encode_use_item(
    hand: int = 0, seq: int = 0, yaw: float = 0.0, pitch: float = 0.0
) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(hand)
    w.write_varint(seq)
    w.write_f32_be(yaw)
    w.write_f32_be(pitch)
    return w.to_bytes()


def encode_container_click(
    window_id: int,
    state_id: int,
    slot: int,
    button: int,
    mode: int,
    changed_slots: list[tuple[int, HashedStack]],
    carried: HashedStack,
) -> bytes:
    if len(changed_slots) > MAX_CONTAINER_CHANGED_SLOTS:
        raise ValueError(f"changed_slots exceeds {MAX_CONTAINER_CHANGED_SLOTS}")
    w = s2.PacketWriter()
    w.write_varint(window_id)
    w.write_varint(state_id)
    w.write_i16_be(slot)
    w.write_i8(button)
    w.write_varint(mode)
    w.write_varint(len(changed_slots))
    for changed_slot, hashed in changed_slots:
        w.write_i16_be(changed_slot)
        write_hashed_stack(hashed, w)
    write_hashed_stack(carried, w)
    return w.to_bytes()


def parse_container_click(payload: bytes) -> dict[str, Any]:
    r = s2.PacketReader(payload)
    window_id = r.read_varint()
    state_id = r.read_varint()
    slot = r.read_i16_be()
    button = r.read_i8()
    mode = r.read_varint()
    n = r.read_varint()
    if n < 0 or n > MAX_CONTAINER_CHANGED_SLOTS or n > r.remaining() // 3:
        raise E2EError(f"ContainerClick: invalid changed_slots count {n}")
    changed = [(r.read_i16_be(), read_hashed_stack(r)) for _ in range(n)]
    carried = read_hashed_stack(r)
    if r.remaining() != 0:
        raise E2EError(f"ContainerClick: {r.remaining()} trailing bytes")
    return {
        "window_id": window_id,
        "state_id": state_id,
        "slot": slot,
        "button": button,
        "mode": mode,
        "changed_slots": changed,
        "carried": carried,
    }


def encode_container_close_sb(window_id: int) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(window_id)
    return w.to_bytes()


def encode_interact(
    entity_id: int,
    hand: int = 0,
    x: float = 0.0,
    y: float = 0.0,
    z: float = 0.0,
    using_secondary_action: bool = False,
) -> bytes:
    w = s2.PacketWriter()
    w.write_varint(entity_id)
    w.write_varint(hand)
    write_lp_vec3(x, y, z, w)
    w.write_bool(using_secondary_action)
    return w.to_bytes()


# ---------------------------------------------------------------------------
# Stage 5 Extended Play State & Stage5MCClient
# ---------------------------------------------------------------------------


@dataclass
class Stage5PlayState(s4.Stage4PlayState):
    saw_health: bool = False
    health: float = 20.0
    food: int = 20
    saturation: float = 5.0
    health_updates: list[dict[str, Any]] = field(default_factory=list)
    hurt_animations: list[dict[str, Any]] = field(default_factory=list)
    damage_events: list[dict[str, Any]] = field(default_factory=list)
    entity_motions: list[dict[str, Any]] = field(default_factory=list)
    entity_events: list[dict[str, int]] = field(default_factory=list)
    animations: list[dict[str, Any]] = field(default_factory=list)
    cooldowns: list[dict[str, Any]] = field(default_factory=list)
    combat_kills: list[dict[str, Any]] = field(default_factory=list)
    respawns: list[dict[str, Any]] = field(default_factory=list)
    saw_container_content: bool = False
    container_contents: list[dict[str, Any]] = field(default_factory=list)
    container_slot_updates: list[dict[str, Any]] = field(default_factory=list)
    container_state_id: int = 0
    inventory_slots: dict[int, WireItemStack] = field(default_factory=dict)
    cursor_item: WireItemStack = field(default_factory=WireItemStack.empty)
    cursor_updates: list[WireItemStack] = field(default_factory=list)
    mob_effect_updates: list[dict[str, int]] = field(default_factory=list)
    mob_effect_removals: list[dict[str, int]] = field(default_factory=list)
    take_item_entities: list[dict[str, int]] = field(default_factory=list)
    open_screens: list[dict[str, Any]] = field(default_factory=list)
    container_closes: list[int] = field(default_factory=list)
    container_data: list[dict[str, int]] = field(default_factory=list)
    equipment_updates: list[dict[str, Any]] = field(default_factory=list)
    entity_data_updates: list[dict[str, Any]] = field(default_factory=list)


class Stage5MCClient(s4.Stage4MCClient):
    """MC 26.4 client extending Stage4MCClient with full Stage 5 PvP/inventory tracking."""

    def __init__(self, host: str, port: int, name: str, timeout: float = 5.0) -> None:
        super().__init__(host, port, name, timeout=timeout)
        self.play: Stage5PlayState = Stage5PlayState()
        self._action_seq: int = 0

    def next_seq(self) -> int:
        self._action_seq += 1
        return self._action_seq

    # ---- Stage 5 Serverbound senders ----

    def send_attack(self, entity_id: int) -> None:
        self.send(PLAY_SB_ATTACK, encode_attack(entity_id))

    def send_client_command(self, action: int = CLIENT_CMD_PERFORM_RESPAWN) -> None:
        self.send(PLAY_SB_CLIENT_COMMAND, encode_client_command(action))

    def send_set_carried_item(self, slot: int) -> None:
        self.send(PLAY_SB_SET_CARRIED_ITEM, encode_set_carried_item(slot))

    def send_player_command(self, entity_id: int, action: int, data: int = 0) -> None:
        self.send(PLAY_SB_PLAYER_COMMAND, encode_player_command(entity_id, action, data))

    def send_player_action(
        self,
        action: int,
        x: int = 0,
        y: int = 0,
        z: int = 0,
        direction: int = 0,
        seq: Optional[int] = None,
    ) -> None:
        use_seq = self.next_seq() if seq is None else seq
        self.send(PLAY_SB_PLAYER_ACTION, encode_player_action(action, x, y, z, direction, use_seq))

    def send_use_item(
        self,
        hand: int = 0,
        seq: Optional[int] = None,
        yaw: float = 0.0,
        pitch: float = 0.0,
    ) -> None:
        use_seq = self.next_seq() if seq is None else seq
        self.send(PLAY_SB_USE_ITEM, encode_use_item(hand, use_seq, yaw, pitch))

    def send_container_click(
        self,
        window_id: int,
        state_id: int,
        slot: int,
        button: int,
        mode: int,
        changed_slots: list[tuple[int, HashedStack]],
        carried: HashedStack,
    ) -> None:
        self.send(
            PLAY_SB_CONTAINER_CLICK,
            encode_container_click(window_id, state_id, slot, button, mode, changed_slots, carried),
        )

    def send_container_close(self, window_id: int = 0) -> None:
        self.send(PLAY_SB_CONTAINER_CLOSE, encode_container_close_sb(window_id))

    # ---- Stage 5 Clientbound handler ----

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        st = self.play
        if pkt_id == PLAY_CB_SET_HEALTH:
            upd = parse_set_health(payload)
            st.saw_health = True
            st.health = upd["health"]
            st.food = upd["food"]
            st.saturation = upd["saturation"]
            st.health_updates.append(upd)
            return
        if pkt_id == PLAY_CB_HURT_ANIMATION:
            st.hurt_animations.append(parse_hurt_animation(payload))
            return
        if pkt_id == PLAY_CB_DAMAGE_EVENT:
            st.damage_events.append(parse_damage_event(payload))
            return
        if pkt_id == PLAY_CB_SET_ENTITY_MOTION:
            st.entity_motions.append(parse_set_entity_motion(payload))
            return
        if pkt_id == PLAY_CB_ENTITY_EVENT:
            st.entity_events.append(parse_entity_event(payload))
            return
        if pkt_id == PLAY_CB_ANIMATE:
            st.animations.append(parse_animate(payload))
            return
        if pkt_id == PLAY_CB_COOLDOWN:
            st.cooldowns.append(parse_cooldown(payload))
            return
        if pkt_id == PLAY_CB_PLAYER_COMBAT_KILL:
            st.combat_kills.append(parse_player_combat_kill(payload))
            return
        if pkt_id == PLAY_CB_RESPAWN:
            st.respawns.append(parse_respawn(payload))
            return
        if pkt_id == PLAY_CB_CONTAINER_SET_CONTENT:
            content = parse_container_set_content(payload)
            st.container_contents.append(content)
            if content["container_id"] == 0:
                st.saw_container_content = True
                st.container_state_id = content["state_id"]
                st.inventory_slots = {
                    idx: stack for idx, stack in enumerate(content["items"])
                }
                st.cursor_item = content["carried"]
            return
        if pkt_id == PLAY_CB_CONTAINER_SET_SLOT:
            slot_upd = parse_container_set_slot(payload)
            st.container_slot_updates.append(slot_upd)
            cid = slot_upd["container_id"]
            if cid == -1:
                st.cursor_item = slot_upd["stack"]
            elif cid == 0:
                st.container_state_id = slot_upd["state_id"]
                st.inventory_slots[slot_upd["slot"]] = slot_upd["stack"]
            return
        if pkt_id == PLAY_CB_SET_CURSOR_ITEM:
            cursor = parse_set_cursor_item(payload)
            st.cursor_item = cursor
            st.cursor_updates.append(cursor)
            return
        if pkt_id == PLAY_CB_UPDATE_MOB_EFFECT:
            st.mob_effect_updates.append(parse_update_mob_effect(payload))
            return
        if pkt_id == PLAY_CB_REMOVE_MOB_EFFECT:
            st.mob_effect_removals.append(parse_remove_mob_effect(payload))
            return
        if pkt_id == PLAY_CB_TAKE_ITEM_ENTITY:
            st.take_item_entities.append(parse_take_item_entity(payload))
            return
        if pkt_id == PLAY_CB_OPEN_SCREEN:
            st.open_screens.append(parse_open_screen(payload))
            return
        if pkt_id == PLAY_CB_CONTAINER_CLOSE:
            st.container_closes.append(parse_container_close_cb(payload))
            return
        if pkt_id == PLAY_CB_CONTAINER_SET_DATA:
            st.container_data.append(parse_container_set_data(payload))
            return
        if pkt_id == PLAY_CB_SET_EQUIPMENT:
            st.equipment_updates.append(parse_set_equipment(payload))
            return
        if pkt_id == PLAY_CB_SET_ENTITY_DATA:
            st.entity_data_updates.append(parse_set_entity_data(payload))
            return
        super().handle_play_packet(pkt_id, payload)

    def drain_pending(self) -> None:
        """Non-blockingly drain any already-buffered/ready Play packets."""
        while True:
            unframed = s2.try_unframe_packet(self.buf, self.compression_threshold)
            if unframed is not None:
                pkt_id, payload, consumed = unframed
                del self.buf[:consumed]
                self.handle_play_packet(pkt_id, payload)
                continue
            self.sock.settimeout(0.0)
            try:
                chunk = self.sock.recv(65536)
            except (BlockingIOError, InterruptedError):
                return
            if not chunk:
                raise EOFError(f"[{self.name}] server closed TCP connection")
            self.buf.extend(chunk)


def pump_all_for(clients: list[Stage5MCClient], duration_s: float) -> None:
    """Keep all connected clients drained (answering keep-alives) for `duration_s`."""
    deadline = time.monotonic() + duration_s
    while time.monotonic() < deadline:
        for c in clients:
            c.drain_pending()
        rem = deadline - time.monotonic()
        if rem > 0:
            time.sleep(min(0.02, rem))


# ---------------------------------------------------------------------------
# RCON Parsers & CLI Builders
# ---------------------------------------------------------------------------


def parse_xgamemode_output(text: str) -> tuple[str, str]:
    m = XGAMEMODE_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected xgamemode output: {text!r}")
    return m.group(1), m.group(2)


def parse_xgive_output(text: str) -> dict[str, Any]:
    m = XGIVE_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected xgive output: {text!r}")
    return {
        "player": m.group(1),
        "item": m.group(2),
        "count": int(m.group(3)),
        "slot": int(m.group(4)),
    }


def parse_xequip_output(text: str) -> tuple[str, str]:
    m = XEQUIP_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected xequip output: {text!r}")
    return m.group(1), m.group(2)


def parse_xeffect_output(text: str) -> dict[str, Any]:
    m = XEFFECT_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected xeffect output: {text!r}")
    return {
        "effect": m.group(1),
        "amplifier": int(m.group(2)),
        "duration": int(m.group(3)),
        "player": m.group(4),
    }


def parse_xhealth_output(text: str) -> dict[str, Any]:
    m = XHEALTH_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected xhealth output: {text!r}")
    return {
        "player": m.group(1),
        "hp": float(m.group(2)),
        "absorption": float(m.group(3)),
        "food": int(m.group(4)),
        "sat": float(m.group(5)),
        "dead": m.group(6) == "true",
        "gamemode": m.group(7),
    }


def parse_xinv_output(text: str) -> dict[str, Any]:
    m = XINV_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected xinv output: {text!r}")
    return {
        "player": m.group(1),
        "total": int(m.group(2)),
        "held_slot": int(m.group(3)),
        "held_id": int(m.group(4)),
        "held_count": int(m.group(5)),
        "offhand_id": int(m.group(6)),
        "offhand_count": int(m.group(7)),
        "cursor_count": int(m.group(8)),
    }


def parse_xheal_output(text: str) -> str:
    m = XHEAL_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected xheal output: {text!r}")
    return m.group(1)


def parse_xdamage_output(text: str) -> dict[str, Any]:
    m = XDAMAGE_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected xdamage output: {text!r}")
    return {
        "player": m.group(1),
        "dmg": float(m.group(2)),
        "hp": float(m.group(3)),
        "totem": m.group(4) == "true",
        "dead": m.group(5) == "true",
    }


def _split_top_level_snbt(text: str) -> list[str]:
    parts: list[str] = []
    start = 0
    depth = 0
    quote: Optional[str] = None
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if quote is not None:
            if ch == "\\":
                i += 2
                continue
            if ch == quote:
                quote = None
        elif ch in ("'", '"'):
            quote = ch
        elif ch in "[{":
            depth += 1
        elif ch in "]}":
            depth -= 1
        elif ch == "," and depth == 0:
            parts.append(text[start:i].strip())
            start = i + 1
        i += 1
    tail = text[start:].strip()
    if tail:
        parts.append(tail)
    return parts


def parse_inventory_item_damage(text: str, item_id: str) -> Optional[int]:
    """Extract `Damage` for `item_id` from a `data get entity ... Inventory` reply.

    Returns 0 when the item is present without a Damage tag, or None when the item
    is absent / the reply is not an Inventory SNBT list.
    """
    marker = "has the following entity data:"
    idx = text.find(marker)
    snbt = text[idx + len(marker) :].strip() if idx >= 0 else text.strip()
    if not (snbt.startswith("[") and snbt.endswith("]")):
        return None
    inner = snbt[1:-1].strip()
    if not inner:
        return None
    id_re = re.compile(rf'(?:^|[,{{])\s*id\s*:\s*["\']?{re.escape(item_id)}["\']?(?:\s*[,}}]|$)')
    dmg_re = re.compile(r'(?:^|[,{])\s*(?:Damage|"minecraft:damage"|\'minecraft:damage\')\s*:\s*(-?\d+)')
    for comp in _split_top_level_snbt(inner):
        if id_re.search(comp):
            m = dmg_re.search(comp)
            return int(m.group(1)) if m else 0
    return None


def build_xbeichen_s5_cmd(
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
    cmd = [
        binary,
        "--bind",
        "127.0.0.1",
        "--port",
        str(port),
        "--work-dir",
        work_dir,
        "--forwarding",
        forwarding,
        "--view-distance",
        str(view_distance),
        "--compression",
        str(compression),
        "--max-players",
        str(max_players),
    ]
    if rcon_port is not None:
        cmd.extend(["--rcon-port", str(rcon_port)])
    if rcon_password is not None:
        cmd.extend(["--rcon-password", rcon_password])
    if velocity_secret is not None:
        cmd.extend(["--velocity-secret", velocity_secret])
    if vanilla_data:
        cmd.extend(["--vanilla-data", vanilla_data])
    if accept_eula:
        cmd.append("--accept-eula")
    return cmd


def build_xb_probe_pvp_cmd(probe_bin: str, vanilla_data: Optional[str] = None) -> list[str]:
    cmd = [probe_bin, "pvp"]
    if vanilla_data:
        cmd.extend(["--vanilla-data", vanilla_data])
    return cmd


def start_xbeichen_s5(
    binary: str, work_dir: str, **kwargs: Any
) -> tuple[s2.ManagedProcess, int, int, str]:
    cmd = build_xbeichen_s5_cmd(binary, work_dir, **kwargs)
    mp = s2.ManagedProcess(cmd, ready_regex=s2.READY_RE, label="xbeichen")
    m = mp.wait_ready(timeout=20.0)
    return mp, int(m.group(1)), int(m.group(2)), m.group(4)


def wait_join_survival(client: Stage5MCClient, expected_chunks: int = 25) -> None:
    client.wait_play_ready(expected_chunks=expected_chunks, timeout=10.0)
    client.pump_until(
        lambda: client.play.saw_health and client.play.saw_container_content,
        f"{client.name} receives initial SetHealth and ContainerSetContent",
        timeout=5.0,
    )


def connect_stage5_player(
    host: str,
    port: int,
    name: str,
    expected_chunks: int = 25,
    timeout: float = 10.0,
) -> Stage5MCClient:
    c = Stage5MCClient(host, port, name, timeout=timeout)
    c.complete_login(forwarding_secret=None, timeout=timeout)
    c.complete_configuration(echo_known_packs=True, timeout=timeout)
    wait_join_survival(c, expected_chunks=expected_chunks)
    return c


# ---------------------------------------------------------------------------
# Suite 1 — Build & `xb_probe pvp` Parity Matrix
# ---------------------------------------------------------------------------


def resolve_s5_binaries(
    build_dir: str,
    skip_build: bool,
    xbeichen_bin: Optional[str] = None,
    probe_bin: Optional[str] = None,
) -> tuple[str, str]:
    server_bin = (
        os.path.abspath(xbeichen_bin)
        if xbeichen_bin
        else os.path.join(build_dir, "xbeichen")
    )
    resolved_probe = (
        os.path.abspath(probe_bin) if probe_bin else os.path.join(build_dir, "xb_probe")
    )
    if skip_build:
        for path, flag in (
            (server_bin, "--xbeichen-bin"),
            (resolved_probe, "--probe-bin"),
        ):
            if not os.path.isfile(path):
                raise E2EError(
                    f"--skip-build requested but missing artifact {path} (override with {flag})"
                )
        return server_bin, resolved_probe

    os.makedirs(build_dir, exist_ok=True)
    if xbeichen_bin:
        if not os.path.isfile(server_bin):
            raise E2EError(f"--xbeichen-bin not found: {server_bin}")
    else:
        s2.build_xbeichen(server_bin)

    if probe_bin:
        if not os.path.isfile(resolved_probe):
            raise E2EError(f"--probe-bin not found: {resolved_probe}")
    else:
        s4.build_xb_probe(resolved_probe)

    return server_bin, resolved_probe


def suite_1_build_and_pvp_probe(
    build_dir: str,
    skip_build: bool,
    vanilla_data: Optional[str],
    xbeichen_bin: Optional[str] = None,
    probe_bin: Optional[str] = None,
) -> tuple[str, str]:
    server_bin, resolved_probe = resolve_s5_binaries(
        build_dir,
        skip_build,
        xbeichen_bin=xbeichen_bin,
        probe_bin=probe_bin,
    )
    if skip_build:
        print(f"[build] reusing artifacts from {build_dir}")

    probe_cmd = build_xb_probe_pvp_cmd(resolved_probe, vanilla_data=vanilla_data)
    res = subprocess.run(probe_cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise E2EError(
            f"xb_probe pvp failed (rc={res.returncode}):\nstdout:\n{res.stdout}\nstderr:\n{res.stderr}"
        )
    if "PASS pvp_parity cases=6/6" not in res.stdout:
        raise E2EError(
            f"xb_probe pvp missing 'PASS pvp_parity cases=6/6':\nstdout:\n{res.stdout}\nstderr:\n{res.stderr}"
        )
    if vanilla_data and "vanilla_data=yes" not in res.stdout:
        raise E2EError(
            f"xb_probe pvp missing 'vanilla_data=yes' with --vanilla-data:\nstdout:\n{res.stdout}\nstderr:\n{res.stderr}"
        )
    print("PASS [Suite 1] xb_probe pvp parity matrix (PASS pvp_parity cases=6/6)")
    return server_bin, resolved_probe


# ---------------------------------------------------------------------------
# Suite 2 — Live 2-Player PvP, Shield/Axe, Totem, Death Drops & Respawn
# ---------------------------------------------------------------------------


def _slot_is(client: Stage5MCClient, slot: int, item_id: int, count: int) -> bool:
    st = client.play.inventory_slots.get(slot, WireItemStack.empty())
    return st.item_id == item_id and st.count == count


def suite_2_pvp_shield_totem_death_respawn(
    server_bin: str, vanilla_data: Optional[str]
) -> None:
    with tempfile.TemporaryDirectory(prefix="xb_s5_pvp_") as tmp:
        work_dir = os.path.join(tmp, "work")
        os.makedirs(work_dir, exist_ok=True)
        mp, port, rcon_port, _ = start_xbeichen_s5(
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
        alice: Optional[Stage5MCClient] = None
        bob: Optional[Stage5MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            alice = connect_stage5_player("127.0.0.1", port, "Alice")
            bob = connect_stage5_player("127.0.0.1", port, "Bob")
            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)

            # Verify initial Survival health/food/saturation.
            if (
                abs(alice.play.health - 20.0) > 1e-4
                or alice.play.food != 20
                or abs(alice.play.saturation - 5.0) > 1e-4
            ):
                raise E2EError(
                    f"unexpected Alice initial SetHealth: hp={alice.play.health} "
                    f"food={alice.play.food} sat={alice.play.saturation}"
                )
            if (
                abs(bob.play.health - 20.0) > 1e-4
                or bob.play.food != 20
                or abs(bob.play.saturation - 5.0) > 1e-4
            ):
                raise E2EError(
                    f"unexpected Bob initial SetHealth: hp={bob.play.health} "
                    f"food={bob.play.food} sat={bob.play.saturation}"
                )

            # Ensure Survival mode and position Alice & Bob 2.0m apart facing each other.
            parse_xgamemode_output(rcon.exec("xgamemode Alice survival"))
            parse_xgamemode_output(rcon.exec("xgamemode Bob survival"))
            alice.send_move_pos_rot(0.5, -60.0, 0.5, -90.0, 0.0, on_ground=True)
            bob.send_move_pos_rot(2.5, -60.0, 0.5, 90.0, 0.0, on_ground=True)
            pump_all_for([alice, bob], 0.2)

            # ---- 2a. Melee + Diamond Sword + Diamond Armor Mitigation + Knockback ----
            parse_xgive_output(rcon.exec("xgive Alice minecraft:diamond_sword 1 36"))
            parse_xequip_output(rcon.exec("xequip Bob diamond_armor"))
            alice.send_set_carried_item(0)
            pump_all_for([alice, bob], 0.75)  # Full sword attack cooldown (> 0.625s).

            hurt_idx = len(bob.play.hurt_animations)
            dmg_idx = len(bob.play.damage_events)
            mot_idx = len(bob.play.entity_motions)
            hp_idx = len(bob.play.health_updates)

            alice.send_attack(bob.play.player_id)
            bob.pump_until(
                lambda: (
                    len(bob.play.hurt_animations) > hurt_idx
                    and len(bob.play.damage_events) > dmg_idx
                    and len(bob.play.entity_motions) > mot_idx
                    and len(bob.play.health_updates) > hp_idx
                ),
                "Bob receives HurtAnimation, DamageEvent, SetEntityMotion, and SetHealth",
                timeout=5.0,
            )
            dealt = 20.0 - bob.play.health
            if not (0.0 < dealt < 7.0):
                raise E2EError(
                    f"expected diamond-armor mitigated damage (< 7.0), got dealt={dealt:.3f} (hp={bob.play.health:.3f})"
                )
            if abs(dealt - EXPECTED_DIAMOND_SWORD_ARMOR_DMG) > 0.05:
                raise E2EError(
                    f"diamond sword vs diamond armor damage mismatch: got {dealt:.3f}, "
                    f"expected ~{EXPECTED_DIAMOND_SWORD_ARMOR_DMG:.3f}"
                )
            kb = bob.play.entity_motions[-1]
            if abs(kb["vx"]) + abs(kb["vy"]) + abs(kb["vz"]) < 1e-4:
                raise E2EError(f"expected non-zero knockback velocity, got {kb}")

            # ---- 2b. Shield Block & Axe 5s Disable ----
            parse_xheal_output(rcon.exec("xheal Bob"))
            parse_xgive_output(rcon.exec("xgive Bob minecraft:shield 1 45"))
            bob.pump_until(
                lambda: abs(bob.play.health - 20.0) < 1e-3,
                "Bob healed to 20.0 before shield check",
                timeout=5.0,
            )
            bob.send_move_pos_rot(2.5, -60.0, 0.5, 90.0, 0.0, on_ground=True)
            bob.send_use_item(hand=1, yaw=90.0, pitch=0.0)  # Raise offhand shield.
            # Vanilla BlocksAttacks.block_delay_seconds=0.25 -> 5 ticks before a raised
            # shield can block; wait 0.75s (15 ticks) so the block delay has elapsed and
            # Alice's diamond-sword attack cooldown (> 0.625s) from the 2a hit is restored.
            pump_all_for([alice, bob], 0.75)

            ev_idx = len(bob.play.entity_events)
            alice.send_attack(bob.play.player_id)
            bob.pump_until(
                lambda: any(
                    ev["entity_id"] == bob.play.player_id
                    and ev["event_id"] == ENTITY_EVENT_SHIELD_BLOCK
                    for ev in bob.play.entity_events[ev_idx:]
                ),
                "Bob receives EntityEvent(29) shield block",
                timeout=5.0,
            )
            if abs(bob.play.health - 20.0) > 1e-3:
                raise E2EError(
                    f"shield block should negate sword damage (hp==20.0), got hp={bob.play.health}"
                )
            # Vanilla shield `item_damage` (threshold=3, base=1, factor=1): 0 below
            # 3.0 raw damage, otherwise 1 + floor(raw). Diamond sword raw=7.0 -> 8.
            shield_inv_text = rcon.exec("data get entity Bob Inventory")
            shield_damage = parse_inventory_item_damage(shield_inv_text, "minecraft:shield")
            expected_shield_damage = 1 + math.floor(DIAMOND_SWORD_RAW_DAMAGE)
            if shield_damage is None:
                raise E2EError(
                    f"expected Bob's shield in Inventory after block, got: {shield_inv_text}"
                )
            if shield_damage != expected_shield_damage:
                raise E2EError(
                    f"expected vanilla shield durability 1+floor(raw)="
                    f"{expected_shield_damage} (raw={DIAMOND_SWORD_RAW_DAMAGE}), "
                    f"got Damage={shield_damage} ({shield_inv_text})"
                )

            # Axe disables shield for 100 ticks (5s).
            parse_xgive_output(rcon.exec("xgive Alice minecraft:diamond_axe 1 36"))
            alice.send_set_carried_item(0)
            pump_all_for([alice, bob], 1.15)  # Full axe cooldown (> 1.0s).

            ev_idx = len(bob.play.entity_events)
            cd_idx = len(bob.play.cooldowns)
            alice.send_attack(bob.play.player_id)
            bob.pump_until(
                lambda: (
                    any(
                        cd["cooldown_group"] == "minecraft:shield"
                        and cd["duration_ticks"] == 100
                        for cd in bob.play.cooldowns[cd_idx:]
                    )
                    and any(
                        ev["entity_id"] == bob.play.player_id
                        and ev["event_id"] == ENTITY_EVENT_SHIELD_BREAK
                        for ev in bob.play.entity_events[ev_idx:]
                    )
                ),
                "Bob receives Cooldown('minecraft:shield', 100) and EntityEvent(30)",
                timeout=5.0,
            )

            # ---- 2c. Totem of Undying (clears active Poison & grants 3 buffs) ----
            bob.send_player_action(PLAYER_ACTION_RELEASE_USE_ITEM)
            parse_xequip_output(rcon.exec("xequip Bob clear"))
            parse_xgive_output(rcon.exec("xgive Bob minecraft:totem_of_undying 1 45"))
            parse_xeffect_output(rcon.exec("xeffect Bob poison 0 400"))
            pump_all_for([alice, bob], 0.15)

            ev_idx = len(bob.play.entity_events)
            fx_idx = len(bob.play.mob_effect_updates)
            rm_fx_idx = len(bob.play.mob_effect_removals)
            totem_dmg = parse_xdamage_output(rcon.exec("xdamage Bob 25.0 player_attack"))
            if not totem_dmg["totem"] or totem_dmg["dead"]:
                raise E2EError(f"expected Totem save on lethal hit, got {totem_dmg}")
            if abs(totem_dmg["hp"] - 1.0) > 1e-3:
                raise E2EError(f"expected hp=1.0 after Totem, got {totem_dmg['hp']}")

            bob.pump_until(
                lambda: (
                    any(
                        ev["entity_id"] == bob.play.player_id
                        and ev["event_id"] == ENTITY_EVENT_TOTEM
                        for ev in bob.play.entity_events[ev_idx:]
                    )
                    and any(
                        rm["entity_id"] == bob.play.player_id and rm["effect_id"] == 18
                        for rm in bob.play.mob_effect_removals[rm_fx_idx:]
                    )
                    and len(bob.play.mob_effect_updates) >= fx_idx + 3
                    and {9, 21, 11}.issubset(
                        {u["effect_id"] for u in bob.play.mob_effect_updates[fx_idx:]}
                    )
                    and abs(bob.play.health - 1.0) < 1e-3
                ),
                "Bob receives Totem EntityEvent(35), RemoveMobEffect(Poison), 3 UpdateMobEffect buffs, and SetHealth(1.0)",
                timeout=5.0,
            )
            bob_inv_after_totem = parse_xinv_output(rcon.exec("xinv Bob"))
            if bob_inv_after_totem["offhand_count"] != 0:
                raise E2EError(
                    f"expected offhand totem consumed (offhand_count=0), got {bob_inv_after_totem}"
                )

            # ---- 2d. Lethal Kill, Death Drop Conservation, Pickup & Respawn ----
            parse_xgive_output(rcon.exec("xgive Bob minecraft:diamond 5 37"))
            pump_all_for([alice, bob], 0.1)
            alice_inv_before = parse_xinv_output(rcon.exec("xinv Alice"))
            bob_inv_before = parse_xinv_output(rcon.exec("xinv Bob"))
            expected_drops = bob_inv_before["total"]
            if expected_drops < 5:
                raise E2EError(
                    f"expected Bob to hold >= 5 items before lethal kill, got {bob_inv_before}"
                )

            kill_idx = len(bob.play.combat_kills)
            lethal = parse_xdamage_output(rcon.exec("xdamage Bob 50.0 player_attack"))
            if not lethal["dead"] or lethal["totem"]:
                raise E2EError(f"expected lethal death without totem, got {lethal}")

            bob.pump_until(
                lambda: len(bob.play.combat_kills) > kill_idx,
                "Bob receives PlayerCombatKill (id 70)",
                timeout=5.0,
            )
            bob_health = parse_xhealth_output(rcon.exec("xhealth Bob"))
            if not bob_health["dead"]:
                raise E2EError(f"expected Bob dead=true after kill, got {bob_health}")
            bob_inv_dead = parse_xinv_output(rcon.exec("xinv Bob"))
            if bob_inv_dead["total"] != 0:
                raise E2EError(f"expected Bob inv total=0 on death, got {bob_inv_dead}")

            # Dead player guard: clicks, moves, and attacks from dead Bob are ignored.
            alice_hp_before_dead_atk = parse_xhealth_output(rcon.exec("xhealth Alice"))["hp"]
            bob.send_container_click(
                window_id=0,
                state_id=bob.play.container_state_id,
                slot=36,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[],
                carried=HashedStack.empty(),
            )
            bob.send_move_pos(12.5, -60.0, 12.5, on_ground=True)
            bob.send_attack(alice.play.player_id)
            pump_all_for([alice, bob], 0.15)
            bob_still_dead = parse_xhealth_output(rcon.exec("xhealth Bob"))
            bob_inv_still_dead = parse_xinv_output(rcon.exec("xinv Bob"))
            alice_hp_after_dead_atk = parse_xhealth_output(rcon.exec("xhealth Alice"))["hp"]
            if not bob_still_dead["dead"] or bob_inv_still_dead["total"] != 0:
                raise E2EError(
                    f"dead Bob mutated state: health={bob_still_dead} inv={bob_inv_still_dead}"
                )
            if abs(alice_hp_after_dead_atk - alice_hp_before_dead_atk) > 1e-3:
                raise E2EError(
                    f"dead Bob damaged Alice: {alice_hp_before_dead_atk} -> {alice_hp_after_dead_atk}"
                )

            # Alice walks to each scattered dropped item entity (vanilla death-drop velocity).
            take_idx = len(alice.play.take_item_entities)
            item_pos_re = re.compile(
                r"^item\s+id=\d+\s+type=\S+\s+x=([+-]?\d+(?:\.\d+)?)\s+y=([+-]?\d+(?:\.\d+)?)\s+z=([+-]?\d+(?:\.\d+)?)"
            )
            pump_all_for([alice, bob], 0.6)
            alice_inv_after = alice_inv_before
            for _attempt in range(8):
                mobs_txt = rcon.exec("s8_mobs")
                item_coords = [
                    (float(m.group(1)), float(m.group(2)), float(m.group(3)))
                    for line in mobs_txt.splitlines()
                    if (m := item_pos_re.match(line.strip())) is not None
                ]
                targets = item_coords if item_coords else [(2.5, -60.0, 0.5)]
                for ix, iy, iz in targets:
                    alice.send_move_pos_rot(ix, iy, iz, 90.0, 0.0, on_ground=True)
                    pump_all_for([alice, bob], 0.25)
                alice_inv_after = parse_xinv_output(rcon.exec("xinv Alice"))
                if (
                    len(alice.play.take_item_entities) > take_idx
                    and alice_inv_after["total"] - alice_inv_before["total"] == expected_drops
                ):
                    break
                pump_all_for([alice, bob], 0.3)
            if len(alice.play.take_item_entities) <= take_idx:
                raise E2EError("Alice did not receive TakeItemEntity (id 128) picking up Bob's drops")
            gained = alice_inv_after["total"] - alice_inv_before["total"]
            if gained != expected_drops:
                raise E2EError(
                    f"death drop conservation mismatch: Alice gained {gained}, expected {expected_drops} "
                    f"(before={alice_inv_before}, after={alice_inv_after})"
                )

            # Bob respawns via ClientCommand(0 = PERFORM_RESPAWN).
            respawn_idx = len(bob.play.respawns)
            hp_idx = len(bob.play.health_updates)
            bob.send_client_command(CLIENT_CMD_PERFORM_RESPAWN)
            bob.pump_until(
                lambda: (
                    len(bob.play.respawns) > respawn_idx
                    and len(bob.play.health_updates) > hp_idx
                    and abs(bob.play.health - 20.0) < 1e-3
                ),
                "Bob receives Respawn (id 85) and SetHealth(20.0, 20, 5.0)",
                timeout=5.0,
            )
            bob_post = parse_xhealth_output(rcon.exec("xhealth Bob"))
            if bob_post["dead"] or abs(bob_post["hp"] - 20.0) > 1e-3:
                raise E2EError(f"expected Bob alive at hp=20 after respawn, got {bob_post}")

            alice.close()
            alice = None
            bob.close()
            bob = None
            s4.wait_for_clean_stop(mp, rcon)
            rcon = None
        finally:
            if rcon is not None:
                rcon.close()
            if alice is not None:
                alice.close()
            if bob is not None:
                bob.close()
            mp.stop()

    print(
        f"PASS [Suite 2] PvP melee/armor (dmg={dealt:.2f}), shield block & axe 5s disable, "
        f"Totem save, death-drop conservation (+{gained}), pickup & respawn"
    )


# ---------------------------------------------------------------------------
# Suite 3 — Live Transactional Inventory, 2x2 Crafting, Anti-Dupe & Eating
# ---------------------------------------------------------------------------


def suite_3_inventory_crafting_and_apple(
    server_bin: str, vanilla_data: Optional[str]
) -> None:
    with tempfile.TemporaryDirectory(prefix="xb_s5_inv_") as tmp:
        work_dir = os.path.join(tmp, "work")
        os.makedirs(work_dir, exist_ok=True)
        mp, port, rcon_port, _ = start_xbeichen_s5(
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
        alice: Optional[Stage5MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            alice = connect_stage5_player("127.0.0.1", port, "Alice")
            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)
            parse_xgamemode_output(rcon.exec("xgamemode Alice survival"))

            # Give 2 oak logs into hotbar slot 1 (inventory index 37).
            parse_xgive_output(rcon.exec("xgive Alice minecraft:oak_log 2 37"))
            alice.pump_until(
                lambda: alice.play.inventory_slots.get(37, WireItemStack.empty()).count == 2,
                "Alice sees 2 oak logs in slot 37",
                timeout=5.0,
            )
            oak_log_id = alice.play.inventory_slots[37].item_id

            # Click 1: Left-click slot 37 -> pick up 2 oak logs into cursor.
            # Vanilla 26.4.1 skips echoing predicted slots/cursor when state_id and
            # changed_slots/carried match server computation; predict locally and
            # verify server authority via xinv.
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=37,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[(37, HashedStack.empty())],
                carried=HashedStack.item(oak_log_id, 2),
            )
            alice.play.inventory_slots[37] = WireItemStack.empty()
            alice.play.cursor_item = WireItemStack(count=2, item_id=oak_log_id)
            pump_all_for([alice], 0.15)
            inv_c1 = parse_xinv_output(rcon.exec("xinv Alice"))
            if inv_c1["cursor_count"] != 2 or inv_c1["total"] != 2:
                raise E2EError(f"server disagreed with Click 1 pickup prediction: {inv_c1}")
            if not (alice.play.cursor_item.item_id == oak_log_id and alice.play.cursor_item.count == 2):
                raise E2EError(f"cursor mismatch after Click 1: {alice.play.cursor_item}")

            # Click 2: Right-click slot 1 (2x2 crafting input) -> place 1 oak log, cursor keeps 1.
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=1,
                button=1,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[(1, HashedStack.item(oak_log_id, 1))],
                carried=HashedStack.item(oak_log_id, 1),
            )
            alice.play.inventory_slots[1] = WireItemStack(count=1, item_id=oak_log_id)
            alice.play.cursor_item = WireItemStack(count=1, item_id=oak_log_id)
            alice.pump_until(
                lambda: (
                    alice.play.cursor_item.item_id == oak_log_id
                    and alice.play.cursor_item.count == 1
                    and alice.play.inventory_slots.get(0, WireItemStack.empty()).count == 4
                ),
                "2x2 crafting preview slot 0 offers 4 oak planks",
                timeout=5.0,
            )
            planks_id = alice.play.inventory_slots[0].item_id

            # Click 3: Left-click slot 37 -> return the 1 leftover oak log so cursor is empty.
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=37,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[(37, HashedStack.item(oak_log_id, 1))],
                carried=HashedStack.empty(),
            )
            alice.play.inventory_slots[37] = WireItemStack(count=1, item_id=oak_log_id)
            alice.play.cursor_item = WireItemStack.empty()
            pump_all_for([alice], 0.15)
            inv_c3 = parse_xinv_output(rcon.exec("xinv Alice"))
            if inv_c3["cursor_count"] != 0 or inv_c3["total"] != 2:
                raise E2EError(f"server disagreed with Click 3 deposit prediction: {inv_c3}")

            # Click 4: Left-click slot 0 -> craft and take 4 oak planks into cursor.
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=0,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[(0, HashedStack.empty()), (1, HashedStack.empty())],
                carried=HashedStack.item(planks_id, 4),
            )
            alice.play.inventory_slots[0] = WireItemStack.empty()
            alice.play.inventory_slots[1] = WireItemStack.empty()
            alice.play.cursor_item = WireItemStack(count=4, item_id=planks_id)
            pump_all_for([alice], 0.15)
            inv_c4 = parse_xinv_output(rcon.exec("xinv Alice"))
            if inv_c4["cursor_count"] != 4 or inv_c4["total"] != 5:
                raise E2EError(f"server disagreed with Click 4 craft prediction: {inv_c4}")

            # Click 5: Left-click slot 38 -> deposit 4 oak planks into hotbar slot 2.
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=38,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[(38, HashedStack.item(planks_id, 4))],
                carried=HashedStack.empty(),
            )
            alice.play.inventory_slots[38] = WireItemStack(count=4, item_id=planks_id)
            alice.play.cursor_item = WireItemStack.empty()
            pump_all_for([alice], 0.15)
            if not (alice.play.cursor_item.is_empty() and _slot_is(alice, 38, planks_id, 4)):
                raise E2EError(f"slot 38 mismatch after Click 5: {alice.play.inventory_slots.get(38)}")

            craft_inv = parse_xinv_output(rcon.exec("xinv Alice"))
            if craft_inv["total"] != 5 or craft_inv["cursor_count"] != 0:
                raise E2EError(
                    f"expected 1 oak_log + 4 oak_planks (total=5, cursor=0), got {craft_inv}"
                )
            if not _slot_is(alice, 37, oak_log_id, 1) or not _slot_is(alice, 38, planks_id, 4):
                raise E2EError(
                    f"slot mismatch after 2x2 craft: slot37={alice.play.inventory_slots.get(37)} "
                    f"slot38={alice.play.inventory_slots.get(38)}"
                )

            # ---- Negative anti-dupe clicks (out-of-range slot + mismatched cursor on slot 0) ----
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=99,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[],
                carried=HashedStack.empty(),
            )
            # Place oak_log into slot 1 (preview=4 oak_planks), pick up golden_apple (slot 36)
            # into cursor so cursor mismatches craft output, then click slot 0.
            parse_xgive_output(rcon.exec("xgive Alice minecraft:golden_apple 1 36"))
            alice.send_set_carried_item(0)
            alice.pump_until(
                lambda: alice.play.inventory_slots.get(36, WireItemStack.empty()).count == 1,
                "Alice holds golden_apple in slot 36",
                timeout=5.0,
            )
            gapple_id = alice.play.inventory_slots[36].item_id
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=37,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[],
                carried=HashedStack.empty(),
            )
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=1,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[],
                carried=HashedStack.empty(),
            )
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=36,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[],
                carried=HashedStack.empty(),
            )
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=0,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[],
                carried=HashedStack.empty(),
            )
            alice.pump_until(
                lambda: (
                    _slot_is(alice, 1, oak_log_id, 1)
                    and alice.play.cursor_item.item_id == gapple_id
                    and alice.play.cursor_item.count == 1
                ),
                "mismatched cursor click on slot 0 rejected without crafting",
                timeout=5.0,
            )
            # Restore golden_apple -> slot 36 and oak_log -> slot 37.
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=36,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[],
                carried=HashedStack.empty(),
            )
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=1,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[],
                carried=HashedStack.empty(),
            )
            alice.send_container_click(
                window_id=0,
                state_id=alice.play.container_state_id,
                slot=37,
                button=0,
                mode=CONTAINER_INPUT_PICKUP,
                changed_slots=[],
                carried=HashedStack.empty(),
            )
            pump_all_for([alice], 0.15)
            neg_inv = parse_xinv_output(rcon.exec("xinv Alice"))
            if neg_inv["total"] != 6 or neg_inv["cursor_count"] != 0:
                raise E2EError(f"negative click violated conservation: {neg_inv}")

            # ---- Offhand swap (PlayerAction 8) & eating golden_apple ----
            alice.send_player_action(PLAYER_ACTION_SWAP_ITEM_WITH_OFFHAND)
            alice.pump_until(
                lambda: alice.play.inventory_slots.get(45, WireItemStack.empty()).count == 1,
                "golden_apple swapped into offhand slot 45",
                timeout=5.0,
            )
            swapped = parse_xinv_output(rcon.exec("xinv Alice"))
            if swapped["offhand_count"] != 1 or swapped["held_count"] != 0:
                raise E2EError(f"offhand swap failed: {swapped}")

            alice.send_player_action(PLAYER_ACTION_SWAP_ITEM_WITH_OFFHAND)
            alice.pump_until(
                lambda: alice.play.inventory_slots.get(36, WireItemStack.empty()).count == 1,
                "golden_apple swapped back to main hand",
                timeout=5.0,
            )

            ev_idx = len(alice.play.entity_events)
            fx_idx = len(alice.play.mob_effect_updates)
            alice.send_use_item(hand=0)
            # Vanilla golden_apple use duration is 32 ticks (1.6s); wait ~34 ticks /
            # 1.8s for completion EntityEvent(9), effects, and absorption.
            pump_all_for([alice], 1.8)
            alice.pump_until(
                lambda: (
                    any(
                        ev["entity_id"] == alice.play.player_id
                        and ev["event_id"] == ENTITY_EVENT_USE_ITEM_COMPLETE
                        for ev in alice.play.entity_events[ev_idx:]
                    )
                    and len(alice.play.mob_effect_updates) >= fx_idx + 2
                    and {MOB_EFFECT_REGENERATION, MOB_EFFECT_ABSORPTION}.issubset(
                        {u["effect_id"] for u in alice.play.mob_effect_updates[fx_idx:]}
                    )
                ),
                "Alice receives EntityEvent(9) + Regeneration + Absorption after golden_apple eating",
                timeout=2.5,
            )
            health_after_eat: Optional[dict[str, Any]] = None
            eat_deadline = time.monotonic() + 2.0
            while time.monotonic() < eat_deadline:
                alice.drain_pending()
                health_after_eat = parse_xhealth_output(rcon.exec("xhealth Alice"))
                if health_after_eat["absorption"] > 0.0:
                    break
                time.sleep(0.05)
            if health_after_eat is None or abs(health_after_eat["absorption"] - 4.0) > 1e-3:
                raise E2EError(
                    f"expected golden_apple Absorption I (4.0 absorption), got {health_after_eat}"
                )
            after_eat = parse_xinv_output(rcon.exec("xinv Alice"))
            if after_eat["held_count"] != 0:
                raise E2EError(f"expected golden_apple consumed after eating, got {after_eat}")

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
        "PASS [Suite 3] Transactional inventory, 2x2 craft (1 log + 4 planks, zero dupes), "
        "offhand swap & golden_apple consumption"
    )


# ---------------------------------------------------------------------------
# Suite 4 — Live beichenmc-proxy + PvP Combat, Totem & Respawn
# ---------------------------------------------------------------------------


def suite_4_proxy_pvp_totem_respawn(
    server_bin: str, proxy_bin: str, vanilla_data: Optional[str]
) -> None:
    if not os.path.isfile(proxy_bin):
        raise E2EError(f"proxy binary not found: {proxy_bin}")
    proxy_port = s2.pick_free_loopback_port()

    with tempfile.TemporaryDirectory(prefix="xb_s5_proxy_") as tmp:
        be_work = os.path.join(tmp, "backend")
        px_dir = os.path.join(tmp, "proxy")
        os.makedirs(be_work, exist_ok=True)
        os.makedirs(px_dir, exist_ok=True)

        be_mp, be_port, rcon_port, _ = start_xbeichen_s5(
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
        alice: Optional[Stage5MCClient] = None
        bob: Optional[Stage5MCClient] = None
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

            alice = connect_stage5_player("127.0.0.1", proxy_port, "Alice")
            bob = connect_stage5_player("127.0.0.1", proxy_port, "Bob")
            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)

            parse_xgamemode_output(rcon.exec("xgamemode Alice survival"))
            parse_xgamemode_output(rcon.exec("xgamemode Bob survival"))
            alice.send_move_pos_rot(0.5, -60.0, 0.5, -90.0, 0.0, on_ground=True)
            bob.send_move_pos_rot(2.5, -60.0, 0.5, 90.0, 0.0, on_ground=True)
            parse_xgive_output(rcon.exec("xgive Alice minecraft:diamond_sword 1 36"))
            alice.send_set_carried_item(0)
            pump_all_for([alice, bob], 0.75)

            hurt_idx = len(bob.play.hurt_animations)
            dmg_idx = len(bob.play.damage_events)
            mot_idx = len(bob.play.entity_motions)
            hp_idx = len(bob.play.health_updates)

            alice.send_attack(bob.play.player_id)
            bob.pump_until(
                lambda: (
                    len(bob.play.hurt_animations) > hurt_idx
                    and len(bob.play.damage_events) > dmg_idx
                    and len(bob.play.entity_motions) > mot_idx
                    and len(bob.play.health_updates) > hp_idx
                    and bob.play.health < 20.0
                ),
                "Bob receives PvP hit packets through beichenmc-proxy",
                timeout=5.0,
            )

            # Totem trigger through proxy.
            parse_xgive_output(rcon.exec("xgive Bob minecraft:totem_of_undying 1 45"))
            pump_all_for([alice, bob], 0.15)
            ev_idx = len(bob.play.entity_events)
            totem_res = parse_xdamage_output(rcon.exec("xdamage Bob 30.0 player_attack"))
            if not totem_res["totem"] or totem_res["dead"]:
                raise E2EError(f"proxy totem check failed: {totem_res}")
            bob.pump_until(
                lambda: any(
                    ev["entity_id"] == bob.play.player_id
                    and ev["event_id"] == ENTITY_EVENT_TOTEM
                    for ev in bob.play.entity_events[ev_idx:]
                ),
                "Bob receives EntityEvent(35) Totem through beichenmc-proxy",
                timeout=5.0,
            )

            # Lethal kill + Respawn through proxy.
            kill_idx = len(bob.play.combat_kills)
            lethal = parse_xdamage_output(rcon.exec("xdamage Bob 50.0 player_attack"))
            if not lethal["dead"]:
                raise E2EError(f"proxy lethal kill failed: {lethal}")
            bob.pump_until(
                lambda: len(bob.play.combat_kills) > kill_idx,
                "Bob receives PlayerCombatKill through beichenmc-proxy",
                timeout=5.0,
            )

            respawn_idx = len(bob.play.respawns)
            bob.send_client_command(CLIENT_CMD_PERFORM_RESPAWN)
            bob.pump_until(
                lambda: (
                    len(bob.play.respawns) > respawn_idx
                    and abs(bob.play.health - 20.0) < 1e-3
                ),
                "Bob receives Respawn (id 85) and full health through beichenmc-proxy",
                timeout=5.0,
            )

            alice.close()
            alice = None
            bob.close()
            bob = None
            s4.wait_for_clean_stop(be_mp, rcon)
            rcon = None
            px_mp.stop()
            px_mp = None
        finally:
            if rcon is not None:
                rcon.close()
            if alice is not None:
                alice.close()
            if bob is not None:
                bob.close()
            if px_mp is not None:
                px_mp.stop()
            be_mp.stop()

    print("PASS [Suite 4] Live beichenmc-proxy + PvP hit, Totem, lethal kill & Respawn")


# ---------------------------------------------------------------------------
# Offline Self-Test (zero server required)
# ---------------------------------------------------------------------------


def run_self_test() -> None:
    # 1. CLI parsing & command builders
    with tempfile.TemporaryDirectory(prefix="xb_s5_selftest_") as td:
        xb_path = os.path.join(td, "xbeichen")
        pb_path = os.path.join(td, "xb_probe")
        for p in (xb_path, pb_path):
            with open(p, "w", encoding="utf-8") as fh:
                fh.write("")
        assert resolve_s5_binaries(td, True, xb_path, pb_path) == (xb_path, pb_path)
        assert resolve_s5_binaries(td, True) == (xb_path, pb_path)
        try:
            resolve_s5_binaries(td, True, os.path.join(td, "missing"), pb_path)
            raise E2EError("resolve_s5_binaries should reject missing --xbeichen-bin")
        except E2EError:
            pass
        try:
            resolve_s5_binaries(td, True, xb_path, os.path.join(td, "missing"))
            raise E2EError("resolve_s5_binaries should reject missing --probe-bin")
        except E2EError:
            pass
    parsed = parse_args(
        [
            "--vanilla-data",
            "/vd",
            "--proxy-bin",
            "/px",
            "--xbeichen-bin",
            "/xb",
            "--probe-bin",
            "/pb",
            "--keep-tmp",
            "--skip-build",
            "--build-dir",
            "/bd",
        ]
    )
    assert parsed.vanilla_data == "/vd"
    assert parsed.proxy_bin == "/px"
    assert parsed.xbeichen_bin == "/xb"
    assert parsed.probe_bin == "/pb"
    assert parsed.keep_tmp is True
    assert parsed.skip_build is True
    assert parsed.build_dir == "/bd"
    assert parsed.self_test is False

    srv_cmd = build_xbeichen_s5_cmd(
        "/tmp/xbeichen",
        "/tmp/work",
        port=0,
        rcon_port=0,
        rcon_password="xbtest",
        vanilla_data="/vd",
        view_distance=2,
    )
    assert "--rcon-password" in srv_cmd and "xbtest" in srv_cmd
    assert "--vanilla-data" in srv_cmd and "/vd" in srv_cmd
    assert "--accept-eula" in srv_cmd
    assert build_xb_probe_pvp_cmd("/tmp/xb_probe", "/vd") == [
        "/tmp/xb_probe",
        "pvp",
        "--vanilla-data",
        "/vd",
    ]
    assert build_xb_probe_pvp_cmd("/tmp/xb_probe") == ["/tmp/xb_probe", "pvp"]

    # 2. Verify MC 26.4 ordinals match pkg/xb_proto/stage5_packets.blood
    assert PLAYER_CMD_START_SPRINTING == 1 and PLAYER_CMD_STOP_SPRINTING == 2
    assert PLAYER_ACTION_DROP_ALL_ITEMS == 4 and PLAYER_ACTION_DROP_ITEM == 5
    assert PLAYER_ACTION_RELEASE_USE_ITEM == 6 and PLAYER_ACTION_SWAP_ITEM_WITH_OFFHAND == 8
    assert ENTITY_EVENT_SHIELD_BLOCK == 29 and ENTITY_EVENT_SHIELD_BREAK == 30
    assert ENTITY_EVENT_TOTEM == 35 and ANIMATE_CRIT == 1

    # 3. Clientbound Stage 5 packet codec round-trips
    anim_wire = encode_animate(42, ANIMATE_CRIT)
    assert parse_animate(anim_wire) == {"entity_id": 42, "action": ANIMATE_CRIT}

    cc_wire = encode_container_close_cb(2)
    assert parse_container_close_cb(cc_wire) == 2

    items = [WireItemStack.empty(), WireItemStack(count=2, item_id=17), WireItemStack(count=64, item_id=5)]
    csc_wire = encode_container_set_content(0, 7, items, WireItemStack(count=1, item_id=9))
    csc = parse_container_set_content(csc_wire)
    assert csc == {
        "container_id": 0,
        "state_id": 7,
        "items": items,
        "carried": WireItemStack(count=1, item_id=9),
    }

    # MC 26.4 item component patch decode + round-trip (damage/custom_name/
    # enchantments/potion_contents), mirroring RichWireItemStack.encode.
    pw = s2.PacketWriter()
    pw.write_varint(1)
    pw.write_varint(17)
    pw.write_varint(4)
    pw.write_varint(0)
    pw.write_varint(3)
    pw.write_varint(42)
    pw.write_varint(6)
    pw.write_u8(0x08)
    name_bytes = "Blade".encode("utf-8")
    pw.write_u16_be(len(name_bytes))
    pw.write_bytes(name_bytes)
    pw.write_varint(13)
    pw.write_varint(1)
    pw.write_varint(9)
    pw.write_varint(2)
    pw.write_varint(54)
    pw.write_bool(True)
    pw.write_varint(7)
    pw.write_bool(False)
    pw.write_varint(0)
    pw.write_bool(False)
    patch_wire = pw.to_bytes()
    pr = s2.PacketReader(patch_wire)
    patched = read_wire_item_stack(pr)
    assert pr.remaining() == 0
    assert patched.count == 1 and patched.item_id == 17
    assert [cid for cid, _ in patched.patch_added] == [3, 6, 13, 54]
    assert patched.patch_removed == ()
    pw_rt = s2.PacketWriter()
    write_wire_item_stack(patched, pw_rt)
    assert pw_rt.to_bytes() == patch_wire
    pw_rm = s2.PacketWriter()
    pw_rm.write_varint(1)
    pw_rm.write_varint(17)
    pw_rm.write_varint(0)
    pw_rm.write_varint(1)
    pw_rm.write_varint(4)
    pr_rm = s2.PacketReader(pw_rm.to_bytes())
    removed_only = read_wire_item_stack(pr_rm)
    assert pr_rm.remaining() == 0
    assert removed_only.patch_added == () and removed_only.patch_removed == (4,)

    csd_wire = encode_container_set_data(3, 1, 200)
    assert parse_container_set_data(csd_wire) == {"container_id": 3, "id": 1, "value": 200}

    css_wire = encode_container_set_slot(0, 8, 37, WireItemStack(count=1, item_id=17))
    assert parse_container_set_slot(css_wire) == {
        "container_id": 0,
        "state_id": 8,
        "slot": 37,
        "stack": WireItemStack(count=1, item_id=17),
    }

    cd_wire = encode_cooldown("minecraft:shield", 100)
    assert parse_cooldown(cd_wire) == {"cooldown_group": "minecraft:shield", "duration_ticks": 100}

    dmg_wire = encode_damage_event(10, 31, 5, -1, (0.5, -60.0, 0.5))
    dmg = parse_damage_event(dmg_wire)
    assert dmg["entity_id"] == 10 and dmg["source_type"] == 31
    assert dmg["source_cause_id"] == 5 and dmg["source_direct_id"] == -1
    assert dmg["source_position"] == (0.5, -60.0, 0.5)
    dmg_nopos = parse_damage_event(encode_damage_event(10, 31, -1, -1, None))
    assert dmg_nopos["source_cause_id"] == -1 and dmg_nopos["source_position"] is None

    ev_wire = encode_entity_event(10, ENTITY_EVENT_TOTEM)
    assert parse_entity_event(ev_wire) == {"entity_id": 10, "event_id": 35}

    ha_wire = encode_hurt_animation(10, 90.0)
    assert parse_hurt_animation(ha_wire) == {"entity_id": 10, "yaw": 90.0}

    os_wire = encode_open_screen(1, 12, "Crafting")
    assert parse_open_screen(os_wire) == {"container_id": 1, "menu_type": 12, "title": "Crafting"}

    pck_wire = encode_player_combat_kill(10, "Bob was slain by Alice")
    assert parse_player_combat_kill(pck_wire) == {
        "player_id": 10,
        "message": "Bob was slain by Alice",
    }

    rme_wire = encode_remove_mob_effect(10, 22)
    assert parse_remove_mob_effect(rme_wire) == {"entity_id": 10, "effect_id": 22}

    spawn_info = {
        "dimension_type": 0,
        "dimension": "minecraft:overworld",
        "game_type": 0,
        "previous_game_type": 1,
        "is_flat": True,
        "last_death_location": ("minecraft:overworld", (2, -60, 0)),
        "portal_cooldown": 0,
        "sea_level": -63,
    }
    rsp_wire = encode_respawn(spawn_info, RESPAWN_KEEP_ATTRIBUTE_MODIFIERS)
    rsp = parse_respawn(rsp_wire)
    assert rsp["common"] == spawn_info and rsp["data_to_keep"] == 1

    cur_wire = encode_set_cursor_item(WireItemStack(count=4, item_id=18))
    assert parse_set_cursor_item(cur_wire) == WireItemStack(count=4, item_id=18)

    sed_wire = encode_set_entity_data(10, b"\x00\x00\x01")
    assert parse_set_entity_data(sed_wire) == {"entity_id": 10, "raw_entries": b"\x00\x00\x01"}

    sem_wire = encode_set_entity_motion(10, 0.4, 0.36, -0.2)
    sem = parse_set_entity_motion(sem_wire)
    assert sem["id"] == 10
    assert abs(sem["vx"] - 0.4) < 0.002 and abs(sem["vy"] - 0.36) < 0.002 and abs(sem["vz"] + 0.2) < 0.002

    seq_wire = encode_set_equipment(
        10,
        [(EQUIP_MAIN_HAND, WireItemStack(1, 200)), (EQUIP_OFF_HAND, WireItemStack(1, 300))],
    )
    assert parse_set_equipment(seq_wire) == {
        "entity_id": 10,
        "entries": [(EQUIP_MAIN_HAND, WireItemStack(1, 200)), (EQUIP_OFF_HAND, WireItemStack(1, 300))],
    }

    sh_wire = encode_set_health(18.11, 20, 5.0)
    sh = parse_set_health(sh_wire)
    assert abs(sh["health"] - 18.11) < 1e-4 and sh["food"] == 20 and abs(sh["saturation"] - 5.0) < 1e-4

    tie_wire = encode_take_item_entity(99, 1, 5)
    assert parse_take_item_entity(tie_wire) == {"item_id": 99, "player_id": 1, "amount": 5}

    ume_wire = encode_update_mob_effect(
        10, 10, 1, 900, MOB_EFFECT_VISIBLE | MOB_EFFECT_SHOW_ICON
    )
    assert parse_update_mob_effect(ume_wire) == {
        "entity_id": 10,
        "effect_id": 10,
        "amplifier": 1,
        "duration_ticks": 900,
        "flags": 6,
    }

    # 4. Serverbound Stage 5 packet codec round-trips
    assert s2.PacketReader(encode_attack(7)).read_varint() == 7
    assert s2.PacketReader(encode_client_command(CLIENT_CMD_PERFORM_RESPAWN)).read_varint() == 0
    assert s2.PacketReader(encode_set_carried_item(4)).read_i16_be() == 4

    pc_r = s2.PacketReader(encode_player_command(7, PLAYER_CMD_START_SPRINTING, 0))
    assert (pc_r.read_varint(), pc_r.read_varint(), pc_r.read_varint()) == (7, 1, 0)

    pa_r = s2.PacketReader(encode_player_action(PLAYER_ACTION_SWAP_ITEM_WITH_OFFHAND, 1, -60, 2, 3, 9))
    assert (pa_r.read_varint(), pa_r.read_position(), pa_r.read_u8(), pa_r.read_varint()) == (
        8,
        (1, -60, 2),
        3,
        9,
    )

    ui_r = s2.PacketReader(encode_use_item(hand=1, seq=4, yaw=90.0, pitch=-15.0))
    assert (ui_r.read_varint(), ui_r.read_varint(), ui_r.read_f32_be(), ui_r.read_f32_be()) == (
        1,
        4,
        90.0,
        -15.0,
    )

    patch = HashedPatchMap(added=(HashedComponentEntry(12, -123456),), removed=(4,))
    click_wire = encode_container_click(
        0,
        5,
        37,
        1,
        CONTAINER_INPUT_PICKUP,
        [(37, HashedStack.empty()), (1, HashedStack.item(17, 1, patch))],
        HashedStack.item(17, 1),
    )
    clk = parse_container_click(click_wire)
    assert clk["window_id"] == 0 and clk["state_id"] == 5 and clk["slot"] == 37
    assert clk["button"] == 1 and clk["mode"] == CONTAINER_INPUT_PICKUP
    assert clk["changed_slots"][0] == (37, HashedStack.empty())
    assert clk["changed_slots"][1] == (1, HashedStack.item(17, 1, patch))
    assert clk["carried"] == HashedStack.item(17, 1)

    # Empty ContainerClick wire bytes sanity check: [0, 0, 0x00, 0x25, 0, 0, 0, 0]
    assert encode_container_click(0, 0, 37, 0, 0, [], HashedStack.empty()) == bytes(
        [0, 0, 0, 37, 0, 0, 0, 0]
    )

    # 5. Negative codec checks
    for bad_fn, bad_arg in (
        (parse_set_health, sh_wire + b"\x00"),
        (parse_set_entity_data, b"\x0a\x00\x01"),
        (parse_entity_event, b"\x00\x00\x00\x01"),
        (parse_container_click, b"\x00\x00\x00\x00\x00\x00\x81\x00"),  # n=129 > 128
    ):
        try:
            bad_fn(bad_arg)
            raise E2EError(f"{bad_fn.__name__} should have rejected malformed input")
        except (E2EError, EOFError):
            pass

    # 6. Stage5MCClient in-memory state tracking
    c = Stage5MCClient.__new__(Stage5MCClient)
    c.name = "SelfTest"
    c.play = Stage5PlayState()
    c._action_seq = 0
    for pkt_id, payload in (
        (PLAY_CB_SET_HEALTH, sh_wire),
        (PLAY_CB_HURT_ANIMATION, ha_wire),
        (PLAY_CB_DAMAGE_EVENT, dmg_wire),
        (PLAY_CB_SET_ENTITY_MOTION, sem_wire),
        (PLAY_CB_ENTITY_EVENT, ev_wire),
        (PLAY_CB_ANIMATE, anim_wire),
        (PLAY_CB_COOLDOWN, cd_wire),
        (PLAY_CB_PLAYER_COMBAT_KILL, pck_wire),
        (PLAY_CB_RESPAWN, rsp_wire),
        (PLAY_CB_CONTAINER_SET_CONTENT, csc_wire),
        (PLAY_CB_CONTAINER_SET_SLOT, css_wire),
        (PLAY_CB_SET_CURSOR_ITEM, cur_wire),
        (PLAY_CB_UPDATE_MOB_EFFECT, ume_wire),
        (PLAY_CB_REMOVE_MOB_EFFECT, rme_wire),
        (PLAY_CB_TAKE_ITEM_ENTITY, tie_wire),
        (PLAY_CB_OPEN_SCREEN, os_wire),
        (PLAY_CB_CONTAINER_CLOSE, cc_wire),
        (PLAY_CB_CONTAINER_SET_DATA, csd_wire),
        (PLAY_CB_SET_EQUIPMENT, seq_wire),
        (PLAY_CB_SET_ENTITY_DATA, sed_wire),
    ):
        c.handle_play_packet(pkt_id, payload)
    st = c.play
    assert st.saw_health and abs(st.health - 18.11) < 1e-4
    assert len(st.hurt_animations) == 1 and len(st.damage_events) == 1
    assert len(st.entity_motions) == 1 and st.entity_events[0]["event_id"] == 35
    assert st.animations[0]["action"] == ANIMATE_CRIT
    assert st.cooldowns[0]["cooldown_group"] == "minecraft:shield"
    assert st.combat_kills[0]["message"] == "Bob was slain by Alice"
    assert len(st.respawns) == 1
    assert st.saw_container_content and st.container_state_id == 8
    assert st.inventory_slots[37] == WireItemStack(count=1, item_id=17)
    assert st.cursor_item == WireItemStack(count=4, item_id=18)
    assert len(st.mob_effect_updates) == 1 and len(st.mob_effect_removals) == 1
    assert st.take_item_entities[0]["amount"] == 5
    assert len(st.open_screens) == 1 and st.container_closes == [2]
    assert len(st.container_data) == 1 and len(st.equipment_updates) == 1
    assert len(st.entity_data_updates) == 1

    # 7. RCON output parsers
    assert parse_xgamemode_output("Gamemode Alice=survival") == ("Alice", "survival")
    assert parse_xgive_output("Gave Alice minecraft:diamond_sword x1 (slot=36)") == {
        "player": "Alice",
        "item": "minecraft:diamond_sword",
        "count": 1,
        "slot": 36,
    }
    assert parse_xequip_output("Equipped Bob diamond_armor") == ("Bob", "diamond_armor")
    assert parse_xeffect_output("Applied minecraft:regeneration amp=1 dur=900 to Bob") == {
        "effect": "minecraft:regeneration",
        "amplifier": 1,
        "duration": 900,
        "player": "Bob",
    }
    assert parse_xhealth_output(
        "Health Bob hp=18.11 absorption=0.0 food=20 sat=5.0 dead=false gamemode=survival"
    ) == {
        "player": "Bob",
        "hp": 18.11,
        "absorption": 0.0,
        "food": 20,
        "sat": 5.0,
        "dead": False,
        "gamemode": "survival",
    }
    assert parse_xinv_output(
        "Inv Alice total=5 held_slot=0 held_id=17 held_count=1 offhand_id=0 offhand_count=0 cursor_count=0"
    ) == {
        "player": "Alice",
        "total": 5,
        "held_slot": 0,
        "held_id": 17,
        "held_count": 1,
        "offhand_id": 0,
        "offhand_count": 0,
        "cursor_count": 0,
    }
    assert parse_xheal_output("Healed Bob") == "Bob"
    assert parse_xdamage_output(
        "Damaged Bob dmg=25.0 hp=1.0 totem=true dead=false"
    ) == {
        "player": "Bob",
        "dmg": 25.0,
        "hp": 1.0,
        "totem": True,
        "dead": False,
    }

    assert abs(EXPECTED_DIAMOND_SWORD_ARMOR_DMG - 1.89) < 1e-9
    assert ENTITY_EVENT_USE_ITEM_COMPLETE == 9
    assert MOB_EFFECT_REGENERATION == 9 and MOB_EFFECT_ABSORPTION == 21

    # 8. Shield durability SNBT parser (vanilla 1 + floor(raw)).
    inv_snbt = (
        'Bob has the following entity data: '
        '[{id:"minecraft:diamond_chestplate",count:1,Slot:38b},'
        '{id:"minecraft:shield",count:1,Damage:8,Slot:45b}]'
    )
    assert parse_inventory_item_damage(inv_snbt, "minecraft:shield") == 8
    assert parse_inventory_item_damage(inv_snbt, "minecraft:diamond_chestplate") == 0
    assert parse_inventory_item_damage(inv_snbt, "minecraft:totem_of_undying") is None
    assert parse_inventory_item_damage("No entity was found", "minecraft:shield") is None
    inv_264 = (
        'Bob has the following entity data: [{Slot: 40b, components: {"minecraft:damage": 8}, '
        'count: 1, id: "minecraft:shield"}]'
    )
    assert parse_inventory_item_damage(inv_264, "minecraft:shield") == 8
    assert _split_top_level_snbt('{a:1,b:{c:2,d:"x,y"}},{e:3}') == [
        '{a:1,b:{c:2,d:"x,y"}}',
        '{e:3}',
    ]

    print(
        "PASS --self-test: Stage 5 MC 26.4 CB/SB packet codecs (incl. HashedStack/LpVec3/Respawn), "
        "Stage5MCClient tracking, RCON parsers & CLI builders"
    )


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="XBeichen Stage 5 Playable PvP / UHC Milestone E2E suite"
    )
    ap.add_argument("--self-test", action="store_true", help="run offline codec & parser self-tests")
    ap.add_argument("--vanilla-data", default=None, help="optional path to vanilla-data/")
    ap.add_argument("--proxy-bin", default=None, help="optional path to beichenmc-proxy binary")
    ap.add_argument("--xbeichen-bin", default=None, help="optional path to pre-built xbeichen binary")
    ap.add_argument("--probe-bin", default=None, help="optional path to pre-built xb_probe binary")
    ap.add_argument("--keep-tmp", action="store_true", help="keep temp build directory")
    ap.add_argument(
        "--skip-build",
        action="store_true",
        help="reuse pre-built xb_probe & xbeichen in --build-dir (or repo build/)",
    )
    ap.add_argument(
        "--build-dir",
        default=None,
        help="directory for built xb_probe and xbeichen binaries",
    )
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
            build_dir = tempfile.mkdtemp(prefix="xb_s5_build_")
            print(f"[tmp] keeping build artifacts in {build_dir}")
        else:
            tmp_obj = tempfile.TemporaryDirectory(prefix="xb_s5_build_")
            build_dir = tmp_obj.name

        server_bin, _probe_bin = suite_1_build_and_pvp_probe(
            build_dir,
            skip_build=args.skip_build,
            vanilla_data=vanilla_data,
            xbeichen_bin=args.xbeichen_bin,
            probe_bin=args.probe_bin,
        )
        suite_2_pvp_shield_totem_death_respawn(server_bin, vanilla_data)
        suite_3_inventory_crafting_and_apple(server_bin, vanilla_data)
        if args.proxy_bin:
            suite_4_proxy_pvp_totem_respawn(server_bin, args.proxy_bin, vanilla_data)
        else:
            print("SKIP [Suite 4] --proxy-bin not provided")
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
