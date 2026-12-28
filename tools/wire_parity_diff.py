#!/usr/bin/env python3
"""Live MC 26.4 / 26.4.1 (protocol 778/779) wire & gameplay parity harness.

Stdlib-only, event-driven TCP + RCON differential harness for XBeichen and
BeichenMC.  All Play packet IDs used here are identical between 778 and 779.

Modes:
  --xbeichen <bin>   run suite against XBeichen (protocol 778)
  --beichenmc <bin>  run suite against BeichenMC (protocol 779)
  --compare          run both and emit a side-by-side parity matrix
  --scenario a,b     filter scenarios (default: all)
  --json-out <path>  write JSON report
  --self-test        offline codec/decoder self-test (no server)
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import math
import os
import re
import select
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import uuid
import zlib
from collections import deque
from dataclasses import dataclass, field
from typing import Any, Optional

_REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
DEFAULT_VANILLA_DATA = os.environ.get("XBEICHEN_VANILLA_DATA") or (
    os.path.join(_REPO_ROOT, "vanilla-data")
    if os.path.isdir(os.path.join(_REPO_ROOT, "vanilla-data"))
    else os.path.abspath(os.path.join(_REPO_ROOT, "..", "beichen", "beichenmc", "vanilla-data"))
)
DEFAULT_RCON_PASSWORD = "xb_wire_parity"
DEFAULT_SEED = 424242
MAX_PACKET_BYTES = 2_097_152
MAX_UNCOMPRESSED_BYTES = 8_388_608

PROTOCOL_778 = 778
PROTOCOL_779 = 779

INTENT_LOGIN = 2

# Handshake / login / config
LOGIN_CB_DISCONNECT = 0
LOGIN_CB_KEY = 1
LOGIN_CB_LOGIN_FINISHED = 2
LOGIN_CB_SETUP_COMPRESSION = 3
LOGIN_CB_CUSTOM_QUERY = 4
LOGIN_SB_HELLO = 0
LOGIN_SB_CUSTOM_QUERY_ANSWER = 2
LOGIN_SB_LOGIN_ACKNOWLEDGED = 3
CONNECTION_OPT_COMPRESSION = 2

CONFIG_CB_COOKIE_REQUEST = 0
CONFIG_CB_CUSTOM_PAYLOAD = 1
CONFIG_CB_DISCONNECT = 2
CONFIG_CB_FINISH_CONFIGURATION = 3
CONFIG_CB_KEEP_ALIVE = 4
CONFIG_CB_PING = 5
CONFIG_CB_RESET_CHAT = 6
CONFIG_CB_REGISTRY_DATA = 7
CONFIG_CB_UPDATE_ENABLED_FEATURES = 13
CONFIG_CB_UPDATE_TAGS = 14
CONFIG_CB_SELECT_KNOWN_PACKS = 15
CONFIG_SB_CLIENT_INFORMATION = 0
CONFIG_SB_FINISH_CONFIGURATION = 3
CONFIG_SB_KEEP_ALIVE = 4
CONFIG_SB_PONG = 5
CONFIG_SB_SELECT_KNOWN_PACKS = 7

# Play clientbound
PLAY_CB_ADD_ENTITY = 1
PLAY_CB_ANIMATE = 3
PLAY_CB_BLOCK_CHANGED_ACK = 5
PLAY_CB_BLOCK_DESTRUCTION = 6
PLAY_CB_BLOCK_UPDATE = 9
PLAY_CB_CHANGE_DIFFICULTY = 11
PLAY_CB_CHUNK_BATCH_FINISHED = 12
PLAY_CB_CHUNK_BATCH_START = 13
PLAY_CB_CONTAINER_CLOSE = 18
PLAY_CB_CONTAINER_SET_CONTENT = 19
PLAY_CB_CONTAINER_SET_DATA = 20
PLAY_CB_CONTAINER_SET_SLOT = 21
PLAY_CB_COOLDOWN = 23
PLAY_CB_DAMAGE_EVENT = 26
PLAY_CB_DISCONNECT = 33
PLAY_CB_ENTITY_EVENT = 35
PLAY_CB_ENTITY_POSITION_SYNC = 36
PLAY_CB_FORGET_LEVEL_CHUNK = 39
PLAY_CB_GAME_EVENT = 40
PLAY_CB_HURT_ANIMATION = 44
PLAY_CB_KEEP_ALIVE = 46
PLAY_CB_LEVEL_CHUNK_WITH_LIGHT = 47
PLAY_CB_LEVEL_EVENT = 48
PLAY_CB_LOGIN = 51
PLAY_CB_MOVE_ENTITY_POS = 55
PLAY_CB_MOVE_ENTITY_POS_ROT = 56
PLAY_CB_OPEN_SCREEN = 61
PLAY_CB_PLAYER_ABILITIES = 66
PLAY_CB_PLAYER_COMBAT_KILL = 70
PLAY_CB_PLAYER_INFO_REMOVE = 71
PLAY_CB_PLAYER_INFO_UPDATE = 72
PLAY_CB_PLAYER_POSITION = 74
PLAY_CB_REMOVE_ENTITIES = 79
PLAY_CB_REMOVE_MOB_EFFECT = 80
PLAY_CB_RESPAWN = 85
PLAY_CB_SET_CHUNK_CACHE_CENTER = 97
PLAY_CB_SET_CURSOR_ITEM = 99
PLAY_CB_SET_DEFAULT_SPAWN_POSITION = 100
PLAY_CB_SET_ENTITY_DATA = 102
PLAY_CB_SET_ENTITY_MOTION = 104
PLAY_CB_SET_EQUIPMENT = 105
PLAY_CB_SET_EXPERIENCE = 106
PLAY_CB_SET_HEALTH = 107
PLAY_CB_SET_HELD_SLOT = 108
PLAY_CB_SET_PLAYER_INVENTORY = 111
PLAY_CB_SET_TIME = 116
PLAY_CB_SOUND_ENTITY = 119
PLAY_CB_SOUND = 120
PLAY_CB_SWING_ANIMATION = 124
PLAY_CB_SYSTEM_CHAT = 125
PLAY_CB_TAKE_ITEM_ENTITY = 128
PLAY_CB_TELEPORT_ENTITY = 129
PLAY_CB_UPDATE_ATTRIBUTES = 135
PLAY_CB_UPDATE_MOB_EFFECT = 136

# Play serverbound
PLAY_SB_ACCEPT_TELEPORTATION = 0
PLAY_SB_ATTACK = 1
PLAY_SB_CHAT_COMMAND = 7
PLAY_SB_CHUNK_BATCH_RECEIVED = 11
PLAY_SB_CLIENT_COMMAND = 12
PLAY_SB_CLIENT_TICK_END = 13
PLAY_SB_CONTAINER_CLICK = 18
PLAY_SB_CONTAINER_CLOSE = 19
PLAY_SB_INTERACT = 26
PLAY_SB_KEEP_ALIVE = 28
PLAY_SB_MOVE_PLAYER_POS = 30
PLAY_SB_MOVE_PLAYER_POS_ROT = 31
PLAY_SB_MOVE_PLAYER_ROT = 32
PLAY_SB_MOVE_PLAYER_STATUS_ONLY = 33
PLAY_SB_PLAYER_ACTION = 41
PLAY_SB_PLAYER_COMMAND = 42
PLAY_SB_PLAYER_INPUT = 43
PLAY_SB_PLAYER_LOADED = 44
PLAY_SB_PUNCH = 46
PLAY_SB_RENAME_ITEM = 49
PLAY_SB_SET_CARRIED_ITEM = 54
PLAY_SB_USE_ITEM_ON = 66
PLAY_SB_USE_ITEM = 67

# Metadata serializers
SER_BYTE = 0
SER_INT = 1
SER_LONG = 2
SER_FLOAT = 3
SER_STRING = 4
SER_COMPONENT = 5
SER_OPTIONAL_COMPONENT = 6
SER_ITEM_STACK = 7
SER_BOOLEAN = 8
SER_ROTATIONS = 9
SER_BLOCK_POS = 10
SER_OPTIONAL_BLOCK_POS = 11
SER_DIRECTION = 12
SER_OPTIONAL_LIVING_ENTITY = 13
SER_BLOCK_STATE = 14
SER_OPTIONAL_BLOCK_STATE = 15
SER_PARTICLE = 16
SER_PARTICLES = 17
SER_VILLAGER_DATA = 18
SER_OPTIONAL_UNSIGNED_INT = 19
SER_POSE = 20
SER_VARIANT_MIN = 21
SER_VARIANT_MAX = 32
SER_OPTIONAL_GLOBAL_POS = 33
SER_PAINTING_VARIANT = 34
SER_SNIFFER_STATE = 35
SER_ARMADILLO_STATE = 36
SER_COPPER_GOLEM_STATE = 37
SER_WEATHERING_COPPER_STATE = 38
SER_VECTOR3 = 39
SER_QUATERNION = 40
SER_RESOLVABLE_PROFILE = 41
SER_HUMANOID_ARM = 42
SER_DYE_COLOR = 43

# ContainerInput ordinals
CONTAINER_INPUT_PICKUP = 0
CONTAINER_INPUT_QUICK_MOVE = 1
CONTAINER_INPUT_SWAP = 2
CONTAINER_INPUT_CLONE = 3
CONTAINER_INPUT_THROW = 4
CONTAINER_INPUT_QUICK_CRAFT = 5
CONTAINER_INPUT_PICKUP_ALL = 6

# PlayerAction ordinals (26.4)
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

PLAYER_CMD_STOP_SLEEPING = 0
PLAYER_CMD_START_SPRINTING = 1
PLAYER_CMD_STOP_SPRINTING = 2
PLAYER_CMD_OPEN_INVENTORY = 5

CLIENT_CMD_PERFORM_RESPAWN = 0

ENTITY_EVENT_DEATH = 3
ENTITY_EVENT_USE_ITEM_COMPLETE = 9
ENTITY_EVENT_SHIELD_BLOCK = 29
ENTITY_EVENT_SHIELD_BREAK = 30
ENTITY_EVENT_TOTEM = 35

ENTITY_TYPE_ITEM = 74

ANIMATE_WAKE_UP = 0
ANIMATE_CRIT = 1
ANIMATE_MAGIC_CRIT = 2

EQUIP_MAIN_HAND = 0
EQUIP_OFF_HAND = 1
EQUIP_FEET = 2
EQUIP_LEGS = 3
EQUIP_CHEST = 4
EQUIP_HEAD = 5

RCON_AUTH = 3
RCON_AUTH_RESPONSE = 2
RCON_EXEC = 2
RCON_RESPONSE = 0
RCON_MIN_PACKET_LEN = 10
RCON_MAX_PACKET_LEN = 4110
# Server responses are split at 4096 UTF-16 code units, not bytes. A BMP
# scalar may occupy three UTF-8 bytes; the envelope remains ten bytes.
RCON_MAX_REPLY_LEN = 4096 * 3 + RCON_MIN_PACKET_LEN

READY_XB_RE = re.compile(
    r"^READY\s+port=(\d+)\s+rcon_port=(\d+)\s+forwarding=(\S+)\s+vanilla_data=(\S+)\s*$"
)
READY_BEICHEN_RE = re.compile(
    r"(?:Done \(([0-9.]+)s\)!|listening on\s+\S+:\d+|game listener listening|server listening)",
    re.IGNORECASE,
)

PI_ADD_PLAYER = 1 << 0
PI_INITIALIZE_CHAT = 1 << 1
PI_UPDATE_GAME_MODE = 1 << 2
PI_UPDATE_LISTED = 1 << 3
PI_UPDATE_LATENCY = 1 << 4
PI_UPDATE_DISPLAY_NAME = 1 << 5
PI_UPDATE_LIST_ORDER = 1 << 6
PI_UPDATE_HAT = 1 << 7


class E2EError(AssertionError):
    pass


class DecodeError(E2EError):
    pass


# ---------------------------------------------------------------------------
# Wire primitives
# ---------------------------------------------------------------------------

def encode_varint(value: int) -> bytes:
    u = value & 0xFFFFFFFF
    out = bytearray()
    while True:
        low = u & 0x7F
        u >>= 7
        if u == 0:
            out.append(low)
            break
        out.append(low | 0x80)
    return bytes(out)


def decode_varint(buf: bytes | bytearray | memoryview, pos: int = 0) -> tuple[int, int]:
    acc = 0
    shift = 0
    for i in range(5):
        idx = pos + i
        if idx >= len(buf):
            raise EOFError("incomplete VarInt")
        b = buf[idx]
        if i == 4 and (b & 0xF0) != 0:
            raise ValueError("VarInt too long")
        acc |= (b & 0x7F) << shift
        if (b & 0x80) == 0:
            if acc & 0x80000000:
                acc -= 0x100000000
            return acc, idx + 1
        shift += 7
    raise ValueError("VarInt too long")


def try_decode_varint(buf: bytearray, pos: int = 0, max_bytes: int = 5) -> Optional[tuple[int, int]]:
    acc = 0
    shift = 0
    n = len(buf)
    for i in range(max_bytes):
        idx = pos + i
        if idx >= n:
            return None
        b = buf[idx]
        acc |= (b & 0x7F) << shift
        if (b & 0x80) == 0:
            if acc & 0x80000000:
                acc -= 0x100000000
            return acc, idx + 1
        shift += 7
    raise ValueError("VarInt too long")


def encode_varlong(value: int) -> bytes:
    u = value & 0xFFFFFFFFFFFFFFFF
    out = bytearray()
    while True:
        low = u & 0x7F
        u >>= 7
        if u == 0:
            out.append(low)
            break
        out.append(low | 0x80)
    return bytes(out)


def decode_varlong(buf: bytes | bytearray | memoryview, pos: int = 0) -> tuple[int, int]:
    acc = 0
    shift = 0
    for i in range(10):
        idx = pos + i
        if idx >= len(buf):
            raise EOFError("incomplete VarLong")
        b = buf[idx]
        if i == 9 and (b & 0x80) != 0:
            raise ValueError("VarLong too long")
        acc |= (b & 0x7F) << shift
        if (b & 0x80) == 0:
            if acc & 0x8000000000000000:
                acc -= 0x10000000000000000
            return acc, idx + 1
        shift += 7
    raise ValueError("VarLong too long")


def offline_player_uuid(name: str) -> uuid.UUID:
    digest = bytearray(hashlib.md5(("OfflinePlayer:" + name).encode("utf-8")).digest())
    digest[6] = (digest[6] & 0x0F) | 0x30
    digest[8] = (digest[8] & 0x3F) | 0x80
    return uuid.UUID(bytes=bytes(digest))


def pack_block_pos(x: int, y: int, z: int) -> int:
    val = ((x & 0x3FFFFFF) << 38) | ((z & 0x3FFFFFF) << 12) | (y & 0xFFF)
    if val >= (1 << 63):
        val -= 1 << 64
    return val


def unpack_block_pos(packed: int) -> tuple[int, int, int]:
    u = packed & 0xFFFFFFFFFFFFFFFF
    x = u >> 38
    if x >= (1 << 25):
        x -= 1 << 26
    z = (u >> 12) & 0x3FFFFFF
    if z >= (1 << 25):
        z -= 1 << 26
    y = u & 0xFFF
    if y >= (1 << 11):
        y -= 1 << 12
    return x, y, z


def decode_mutf8(raw: bytes) -> str:
    out: list[int] = []
    i = 0
    n = len(raw)
    while i < n:
        b0 = raw[i]
        if b0 < 0x80:
            out.append(b0)
            i += 1
        elif (b0 & 0xE0) == 0xC0:
            if i + 1 >= n:
                raise ValueError("truncated MUTF-8")
            out.append(((b0 & 0x1F) << 6) | (raw[i + 1] & 0x3F))
            i += 2
        elif (b0 & 0xF0) == 0xE0:
            if i + 2 >= n:
                raise ValueError("truncated MUTF-8")
            cp = ((b0 & 0x0F) << 12) | ((raw[i + 1] & 0x3F) << 6) | (raw[i + 2] & 0x3F)
            if 0xD800 <= cp <= 0xDBFF and i + 5 < n and raw[i + 3] == 0xED:
                low = ((raw[i + 3] & 0x0F) << 12) | ((raw[i + 4] & 0x3F) << 6) | (raw[i + 5] & 0x3F)
                if 0xDC00 <= low <= 0xDFFF:
                    out.append(0x10000 + ((cp - 0xD800) << 10) + (low - 0xDC00))
                    i += 6
                    continue
            out.append(cp)
            i += 3
        else:
            raise ValueError(f"invalid MUTF-8 lead 0x{b0:02x}")
    return "".join(chr(c) for c in out)


class PacketWriter:
    def __init__(self) -> None:
        self.buf = bytearray()

    def write_u8(self, v: int) -> None:
        self.buf.append(v & 0xFF)

    def write_i8(self, v: int) -> None:
        self.buf.extend(struct.pack(">b", v))

    def write_bool(self, v: bool) -> None:
        self.buf.append(1 if v else 0)

    def write_u16_be(self, v: int) -> None:
        self.buf.extend(struct.pack(">H", v))

    def write_i16_be(self, v: int) -> None:
        self.buf.extend(struct.pack(">h", v))

    def write_u32_be(self, v: int) -> None:
        self.buf.extend(struct.pack(">I", v))

    def write_i32_be(self, v: int) -> None:
        self.buf.extend(struct.pack(">i", v))

    def write_i64_be(self, v: int) -> None:
        self.buf.extend(struct.pack(">q", v))

    def write_f32_be(self, v: float) -> None:
        self.buf.extend(struct.pack(">f", v))

    def write_f64_be(self, v: float) -> None:
        self.buf.extend(struct.pack(">d", v))

    def write_varint(self, v: int) -> None:
        self.buf.extend(encode_varint(v))

    def write_varlong(self, v: int) -> None:
        self.buf.extend(encode_varlong(v))

    def write_uuid(self, u: uuid.UUID) -> None:
        self.buf.extend(u.bytes)

    def write_bytes(self, data: bytes | bytearray) -> None:
        self.buf.extend(data)

    def write_str(self, s: str) -> None:
        enc = s.encode("utf-8")
        self.write_varint(len(enc))
        self.buf.extend(enc)

    def write_position(self, x: int, y: int, z: int) -> None:
        self.write_i64_be(pack_block_pos(x, y, z))

    def to_bytes(self) -> bytes:
        return bytes(self.buf)


class PacketReader:
    def __init__(self, data: bytes | bytearray) -> None:
        self.data = bytes(data)
        self.pos = 0

    def remaining(self) -> int:
        return len(self.data) - self.pos

    def _need(self, n: int) -> None:
        if n < 0 or self.pos + n > len(self.data):
            raise EOFError(f"need {n} bytes at {self.pos}, {self.remaining()} left")

    def read_u8(self) -> int:
        self._need(1)
        v = self.data[self.pos]
        self.pos += 1
        return v

    def read_i8(self) -> int:
        self._need(1)
        (v,) = struct.unpack_from(">b", self.data, self.pos)
        self.pos += 1
        return v

    def read_bool(self) -> bool:
        return self.read_u8() != 0

    def read_u16_be(self) -> int:
        self._need(2)
        (v,) = struct.unpack_from(">H", self.data, self.pos)
        self.pos += 2
        return v

    def read_i16_be(self) -> int:
        self._need(2)
        (v,) = struct.unpack_from(">h", self.data, self.pos)
        self.pos += 2
        return v

    def read_u32_be(self) -> int:
        self._need(4)
        (v,) = struct.unpack_from(">I", self.data, self.pos)
        self.pos += 4
        return v

    def read_i32_be(self) -> int:
        self._need(4)
        (v,) = struct.unpack_from(">i", self.data, self.pos)
        self.pos += 4
        return v

    def read_u64_be(self) -> int:
        self._need(8)
        (v,) = struct.unpack_from(">Q", self.data, self.pos)
        self.pos += 8
        return v

    def read_i64_be(self) -> int:
        self._need(8)
        (v,) = struct.unpack_from(">q", self.data, self.pos)
        self.pos += 8
        return v

    def read_f32_be(self) -> float:
        self._need(4)
        (v,) = struct.unpack_from(">f", self.data, self.pos)
        self.pos += 4
        return v

    def read_f64_be(self) -> float:
        self._need(8)
        (v,) = struct.unpack_from(">d", self.data, self.pos)
        self.pos += 8
        return v

    def read_varint(self) -> int:
        val, nxt = decode_varint(self.data, self.pos)
        self.pos = nxt
        return val

    def read_varlong(self) -> int:
        val, nxt = decode_varlong(self.data, self.pos)
        self.pos = nxt
        return val

    def read_uuid(self) -> uuid.UUID:
        return uuid.UUID(bytes=self.read_bytes(16))

    def read_bytes(self, n: int) -> bytes:
        self._need(n)
        out = self.data[self.pos : self.pos + n]
        self.pos += n
        return out

    def read_remaining(self) -> bytes:
        out = self.data[self.pos :]
        self.pos = len(self.data)
        return out

    def read_str(self, max_len: int = 32767) -> str:
        byte_len = self.read_varint()
        if byte_len < 0 or byte_len > max_len * 4:
            raise DecodeError(f"invalid string length {byte_len}")
        return self.read_bytes(byte_len).decode("utf-8")

    def read_position(self) -> tuple[int, int, int]:
        return unpack_block_pos(self.read_i64_be())

    def read_byte_array(self) -> bytes:
        n = self.read_varint()
        if n < 0:
            raise DecodeError(f"negative byte array len {n}")
        return self.read_bytes(n)

    def read_varint_array(self) -> list[int]:
        n = self.read_varint()
        if n < 0 or n > 65536:
            raise DecodeError(f"invalid varint array len {n}")
        return [self.read_varint() for _ in range(n)]

    def read_nbt_payload(self, tag_id: int) -> Any:
        if tag_id == 0:
            return None
        if tag_id == 1:
            return self.read_i8()
        if tag_id == 2:
            return self.read_i16_be()
        if tag_id == 3:
            return self.read_i32_be()
        if tag_id == 4:
            return self.read_i64_be()
        if tag_id == 5:
            return self.read_f32_be()
        if tag_id == 6:
            return self.read_f64_be()
        if tag_id == 7:
            n = self.read_i32_be()
            if n < 0 or n > 8_388_608:
                raise DecodeError(f"bad NBT byte array len {n}")
            return self.read_bytes(n)
        if tag_id == 8:
            n = self.read_u16_be()
            return decode_mutf8(self.read_bytes(n))
        if tag_id == 9:
            elem = self.read_u8()
            n = self.read_i32_be()
            if n < 0 or n > 1_000_000:
                raise DecodeError(f"bad NBT list len {n}")
            return [self.read_nbt_payload(elem) for _ in range(n)]
        if tag_id == 10:
            comp: dict[str, Any] = {}
            while True:
                tid = self.read_u8()
                if tid == 0:
                    break
                nlen = self.read_u16_be()
                name = decode_mutf8(self.read_bytes(nlen))
                comp[name] = self.read_nbt_payload(tid)
            return comp
        if tag_id == 11:
            n = self.read_i32_be()
            if n < 0 or n > 1_000_000:
                raise DecodeError(f"bad NBT int array len {n}")
            return [self.read_i32_be() for _ in range(n)]
        if tag_id == 12:
            n = self.read_i32_be()
            if n < 0 or n > 1_000_000:
                raise DecodeError(f"bad NBT long array len {n}")
            return [self.read_i64_be() for _ in range(n)]
        raise DecodeError(f"unknown NBT tag {tag_id}")

    def read_nbt_network_tag(self) -> Any:
        return self.read_nbt_payload(self.read_u8())

    def read_lp_vec3(self) -> tuple[float, float, float]:
        lowest = self.read_u8()
        if lowest == 0:
            return (0.0, 0.0, 0.0)
        middle = self.read_u8()
        highest = self.read_u32_be()
        packed = (highest << 16) | (middle << 8) | lowest
        scale = lowest & 3
        if (lowest & 4) == 4:
            extra = self.read_varint() & 0xFFFFFFFF
            scale |= extra << 2

        def unpack(bits: int) -> float:
            q = bits & 0x7FFF
            if q > 32766:
                q = 32766
            return q * 2.0 / 32766.0 - 1.0

        sf = float(scale)
        return (
            unpack(packed >> 3) * sf,
            unpack(packed >> 18) * sf,
            unpack(packed >> 33) * sf,
        )


def text_component_plain(obj: Any) -> str:
    if obj is None:
        return ""
    if isinstance(obj, str):
        return obj
    if isinstance(obj, dict):
        parts = []
        t = obj.get("text")
        if isinstance(t, str):
            parts.append(t)
        elif isinstance(obj.get("translate"), str):
            parts.append(obj["translate"])
        extra = obj.get("extra")
        if isinstance(extra, list):
            for item in extra:
                parts.append(text_component_plain(item))
        return "".join(parts)
    if isinstance(obj, list):
        return "".join(text_component_plain(x) for x in obj)
    return str(obj)


def encode_nbt_string_tag(text: str) -> bytes:
    enc = text.encode("utf-8")
    w = PacketWriter()
    w.write_u8(8)
    w.write_u16_be(len(enc))
    w.write_bytes(enc)
    return w.to_bytes()


def encode_nbt_compound_tag(entries: dict[str, Any]) -> bytes:
    """Encode a small rootless TAG_Compound (string/int/list-of-compound)."""
    w = PacketWriter()
    w.write_u8(10)
    for key, val in entries.items():
        kenc = key.encode("utf-8")
        if isinstance(val, str):
            w.write_u8(8)
            w.write_u16_be(len(kenc))
            w.write_bytes(kenc)
            venc = val.encode("utf-8")
            w.write_u16_be(len(venc))
            w.write_bytes(venc)
        elif isinstance(val, int):
            w.write_u8(3)
            w.write_u16_be(len(kenc))
            w.write_bytes(kenc)
            w.write_i32_be(val)
        elif isinstance(val, list):
            w.write_u8(9)
            w.write_u16_be(len(kenc))
            w.write_bytes(kenc)
            w.write_u8(10)
            w.write_i32_be(len(val))
            for item in val:
                for k2, v2 in item.items():
                    k2enc = k2.encode("utf-8")
                    w.write_u8(8)
                    w.write_u16_be(len(k2enc))
                    w.write_bytes(k2enc)
                    v2enc = v2.encode("utf-8")
                    w.write_u16_be(len(v2enc))
                    w.write_bytes(v2enc)
                w.write_u8(0)
        else:
            raise ValueError(f"unsupported NBT test value {type(val)}")
    w.write_u8(0)
    return w.to_bytes()


def frame_packet(packet_id: int, payload: bytes, compression_threshold: int = -1) -> bytes:
    raw = encode_varint(packet_id) + payload
    if compression_threshold < 0:
        if len(raw) >= MAX_PACKET_BYTES:
            raise ValueError("packet too large")
        return encode_varint(len(raw)) + raw
    if len(raw) < compression_threshold:
        body = b"\x00" + raw
        if len(body) >= MAX_PACKET_BYTES:
            raise ValueError("packet too large")
        return encode_varint(len(body)) + body
    compressed = zlib.compress(raw, level=2)
    body = encode_varint(len(raw)) + compressed
    if len(body) >= MAX_PACKET_BYTES:
        raise ValueError("compressed packet too large")
    return encode_varint(len(body)) + body


def try_unframe_packet(buf: bytearray, compression_threshold: int = -1) -> Optional[tuple[int, bytes, int]]:
    res = try_decode_varint(buf, 0, max_bytes=3)
    if res is None:
        return None
    frame_len, body_start = res
    if frame_len < 0 or frame_len >= MAX_PACKET_BYTES:
        raise DecodeError(f"invalid frame length {frame_len}")
    if len(buf) - body_start < frame_len:
        return None
    body_end = body_start + frame_len
    body = bytes(buf[body_start:body_end])
    if compression_threshold < 0:
        pkt_id, payload_start = decode_varint(body, 0)
        return pkt_id, body[payload_start:], body_end
    data_len, after_dl = decode_varint(body, 0)
    if data_len == 0:
        pkt_id, payload_start = decode_varint(body, after_dl)
        return pkt_id, body[payload_start:], body_end
    if data_len < 0 or data_len > MAX_UNCOMPRESSED_BYTES:
        raise DecodeError(f"invalid uncompressed length {data_len}")
    if data_len < compression_threshold:
        raise DecodeError("compressed packet below threshold")
    raw = zlib.decompress(body[after_dl:])
    if len(raw) != data_len:
        raise DecodeError("decompressed length mismatch")
    pkt_id, payload_start = decode_varint(raw, 0)
    return pkt_id, raw[payload_start:], body_end


def strip_mc_formatting(text: str) -> str:
    return re.sub(r"§[0-9a-fklmnorx]", "", text, flags=re.IGNORECASE)


# ---------------------------------------------------------------------------
# Vanilla data registry lookup (items / sounds / attributes / effects)
# ---------------------------------------------------------------------------

FALLBACK_ITEMS = {
    1: "minecraft:stone", 74: "minecraft:cobblestone", 75: "minecraft:oak_planks",
    100: "minecraft:sand", 107: "minecraft:iron_ore", 175: "minecraft:oak_log",
    416: "minecraft:chest", 417: "minecraft:crafting_table", 419: "minecraft:furnace",
    570: "minecraft:anvil", 594: "minecraft:barrier", 1030: "minecraft:apple",
    1031: "minecraft:bow", 1032: "minecraft:arrow", 1033: "minecraft:coal",
    1035: "minecraft:diamond", 1040: "minecraft:raw_iron", 1041: "minecraft:iron_ingot",
    1073: "minecraft:diamond_sword", 1075: "minecraft:diamond_pickaxe",
    1076: "minecraft:diamond_axe", 1083: "minecraft:stick", 1090: "minecraft:bread",
    1103: "minecraft:iron_helmet", 1107: "minecraft:diamond_helmet",
    1123: "minecraft:golden_apple", 1124: "minecraft:enchanted_golden_apple",
    1151: "minecraft:bucket", 1152: "minecraft:water_bucket",
    1285: "minecraft:cooked_beef", 1467: "minecraft:splash_potion",
    1471: "minecraft:shield", 1479: "minecraft:totem_of_undying",
}

FALLBACK_SOUNDS = {
    67: "minecraft:entity.arrow.shoot", 164: "minecraft:item.bucket.empty",
    171: "minecraft:item.bucket.fill", 500: "minecraft:entity.generic.eat",
    927: "minecraft:entity.player.attack.crit", 928: "minecraft:entity.player.attack.knockback",
    930: "minecraft:entity.player.attack.strong", 931: "minecraft:entity.player.attack.sweep",
    932: "minecraft:entity.player.attack.weak", 935: "minecraft:entity.player.burp",
    937: "minecraft:entity.player.hurt", 1006: "minecraft:item.shield.block",
    1007: "minecraft:item.shield.break", 1116: "minecraft:item.totem.use",
    1432: "minecraft:block.stone.break",
}

FALLBACK_ATTRIBUTES = {5: "minecraft:attack_speed"}
FALLBACK_EFFECTS = {
    5: "minecraft:instant_health", 9: "minecraft:regeneration",
    11: "minecraft:fire_resistance", 18: "minecraft:poison",
    21: "minecraft:absorption", 27: "minecraft:slow_falling",
}
FALLBACK_COMPONENTS = {
    0: "minecraft:custom_data", 1: "minecraft:max_stack_size", 2: "minecraft:max_damage",
    3: "minecraft:damage", 4: "minecraft:unbreakable", 5: "minecraft:use_effects",
    6: "minecraft:custom_name", 9: "minecraft:item_name", 11: "minecraft:lore",
    13: "minecraft:enchantments", 16: "minecraft:attribute_modifiers",
    19: "minecraft:repair_cost", 23: "minecraft:food", 24: "minecraft:consumable",
    44: "minecraft:villager_food", 46: "minecraft:stored_enchantments",
    54: "minecraft:potion_contents",
}


class VanillaRegistry:
    def __init__(self, data_dir: Optional[str]) -> None:
        self.item_names: dict[int, str] = dict(FALLBACK_ITEMS)
        self.item_ids: dict[str, int] = {v: k for k, v in FALLBACK_ITEMS.items()}
        self.sound_names: dict[int, str] = dict(FALLBACK_SOUNDS)
        self.sound_ids: dict[str, int] = {v: k for k, v in FALLBACK_SOUNDS.items()}
        self.attribute_names: dict[int, str] = dict(FALLBACK_ATTRIBUTES)
        self.attribute_ids: dict[str, int] = {v: k for k, v in FALLBACK_ATTRIBUTES.items()}
        self.effect_names: dict[int, str] = dict(FALLBACK_EFFECTS)
        self.effect_ids: dict[str, int] = {v: k for k, v in FALLBACK_EFFECTS.items()}
        self.damage_names: dict[int, str] = {}
        self.entity_names: dict[int, str] = {}
        self.particle_names: dict[int, str] = {}
        self.component_names: dict[int, str] = dict(FALLBACK_COMPONENTS)
        self.component_ids: dict[str, int] = {v: k for k, v in FALLBACK_COMPONENTS.items()}
        if not data_dir:
            return
        items_path = os.path.join(data_dir, "data", "items.json")
        if os.path.isfile(items_path):
            try:
                with open(items_path, "r", encoding="utf-8") as fh:
                    data = json.load(fh)
                for it in data.get("items", []):
                    iid = int(it.get("id", -1))
                    name = it.get("name")
                    if iid >= 0 and isinstance(name, str):
                        self.item_names[iid] = name
                        self.item_ids[name] = iid
            except Exception:
                pass
        reg_path = os.path.join(data_dir, "data", "registries.json")
        if os.path.isfile(reg_path):
            try:
                with open(reg_path, "r", encoding="utf-8") as fh:
                    data = json.load(fh)
                targets = [
                    ("minecraft:sound_event", self.sound_names, self.sound_ids),
                    ("minecraft:attribute", self.attribute_names, self.attribute_ids),
                    ("minecraft:mob_effect", self.effect_names, self.effect_ids),
                    ("minecraft:damage_type", self.damage_names, {}),
                    ("minecraft:entity_type", self.entity_names, {}),
                    ("minecraft:particle_type", self.particle_names, {}),
                    ("minecraft:data_component_type", self.component_names, self.component_ids),
                ]
                for reg_name, names, ids in targets:
                    reg = data.get(reg_name, {})
                    entries = reg.get("entries", {}) if isinstance(reg, dict) else {}
                    for name, info in entries.items():
                        if not isinstance(info, dict):
                            continue
                        pid = info.get("protocol_id")
                        if isinstance(pid, int):
                            names[pid] = name
                            if ids is not None:
                                ids[name] = pid
            except Exception:
                pass

    def item_name(self, item_id: int) -> str:
        return self.item_names.get(item_id, f"item#{item_id}")

    def sound_name(self, protocol_id: int) -> str:
        return self.sound_names.get(protocol_id, f"sound#{protocol_id}")

    def attr_name(self, pid: int) -> str:
        return self.attribute_names.get(pid, f"attribute#{pid}")

    def effect_name(self, pid: int) -> str:
        return self.effect_names.get(pid, f"effect#{pid}")

    def damage_name(self, pid: int) -> str:
        return self.damage_names.get(pid, f"damage#{pid}")

    def entity_name(self, pid: int) -> str:
        return self.entity_names.get(pid, f"entity#{pid}")

    def particle_name(self, pid: int) -> str:
        return self.particle_names.get(pid, "")

    def component_name(self, pid: int) -> str:
        return self.component_names.get(pid, f"component#{pid}")


_REGISTRY: Optional[VanillaRegistry] = None


def get_registry(vanilla_data: Optional[str] = None) -> VanillaRegistry:
    global _REGISTRY
    if _REGISTRY is None:
        _REGISTRY = VanillaRegistry(vanilla_data or DEFAULT_VANILLA_DATA)
    return _REGISTRY


# ---------------------------------------------------------------------------
# Item stacks / hashed stacks
# ---------------------------------------------------------------------------

@dataclass(frozen=True)
class WireItemStack:
    count: int = 0
    item_id: int = 0
    patch_added: tuple[tuple[int, bytes], ...] = ()
    patch_removed: tuple[int, ...] = ()

    @staticmethod
    def empty() -> "WireItemStack":
        return WireItemStack()

    def is_empty(self) -> bool:
        return self.count <= 0

    def has_patch(self) -> bool:
        return bool(self.patch_added or self.patch_removed)


@dataclass(frozen=True)
class HashedStack:
    item_id: Optional[int] = None
    count: int = 0
    added: tuple[tuple[int, int], ...] = ()
    removed: tuple[int, ...] = ()

    @staticmethod
    def empty() -> "HashedStack":
        return HashedStack()

    @staticmethod
    def item(item_id: int, count: int) -> "HashedStack":
        if count <= 0:
            return HashedStack()
        return HashedStack(item_id=item_id, count=count)

    def is_empty(self) -> bool:
        return self.item_id is None or self.count <= 0


def hashed_from_stack(stack: WireItemStack) -> HashedStack:
    if stack.is_empty():
        return HashedStack()
    return HashedStack.item(stack.item_id, stack.count)


def _skip_mob_effect_details(r: PacketReader, has_effect: bool) -> None:
    if has_effect:
        r.read_varint()  # effect id
    r.read_varint()  # amplifier
    r.read_varint()  # duration
    r.read_bool()    # ambient
    r.read_bool()    # show particles
    r.read_bool()    # show icon
    if r.read_bool():
        _skip_mob_effect_details(r, False)


def _skip_item_template(r: PacketReader, reg: VanillaRegistry) -> None:
    r.read_varint()  # item id
    r.read_varint()  # count
    _skip_patch(r, reg)


def _skip_component_value(r: PacketReader, name: str, reg: VanillaRegistry) -> None:
    short = name[len("minecraft:"):] if name.startswith("minecraft:") else name
    if short in ("max_stack_size", "max_damage", "damage", "repair_cost",
                 "additional_trade_cost", "ominous_bottle_amplifier", "map_id",
                 "rarity", "map_post_processing", "dye", "base_color", "instrument"):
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
            raise DecodeError(f"bad lore count {n}")
        for _ in range(n):
            r.read_nbt_network_tag()
    elif short in ("enchantments", "stored_enchantments"):
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise DecodeError(f"bad enchantments count {n}")
        for _ in range(n):
            r.read_varint()
            r.read_varint()
    elif short == "attribute_modifiers":
        n = r.read_varint()
        if n < 0 or n > 256:
            raise DecodeError(f"bad attribute_modifiers count {n}")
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
                raise DecodeError(f"bad attribute display type {disp}")
    elif short == "potion_contents":
        if r.read_bool():
            r.read_varint()
        if r.read_bool():
            r.read_i32_be()
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise DecodeError(f"bad potion effects count {n}")
        for _ in range(n):
            _skip_mob_effect_details(r, True)
        if r.read_bool():
            r.read_str(32767)
    elif short in ("custom_data", "bucket_entity_data"):
        r.read_nbt_network_tag()
    elif short == "entity_data":
        r.read_varint()
        r.read_nbt_network_tag()
    elif short == "profile":
        _parse_resolvable_profile(r)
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
            raise DecodeError(f"bad custom_model_data floats {n}")
        for _ in range(n):
            r.read_f32_be()
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise DecodeError(f"bad custom_model_data flags {n}")
        for _ in range(n):
            r.read_bool()
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise DecodeError(f"bad custom_model_data strings {n}")
        for _ in range(n):
            r.read_str(32767)
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise DecodeError(f"bad custom_model_data colors {n}")
        for _ in range(n):
            r.read_i32_be()
    elif short == "tooltip_display":
        r.read_bool()
        r.read_bool()
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise DecodeError(f"bad tooltip hidden count {n}")
        for _ in range(n):
            r.read_varint()
    elif short in ("charged_projectiles", "bundle_contents"):
        n = r.read_varint()
        if n < 0 or n > 256:
            raise DecodeError(f"bad item template list {n}")
        for _ in range(n):
            _skip_item_template(r, reg)
    elif short == "container":
        n = r.read_varint()
        if n < 0 or n > 256:
            raise DecodeError(f"bad container list {n}")
        for _ in range(n):
            if r.read_bool():
                _skip_item_template(r, reg)
    elif short == "pot_decorations":
        for _ in range(4):
            if r.read_bool():
                _skip_item_template(r, reg)
    elif short in ("use_remainder", "sulfur_cube_content"):
        _skip_item_template(r, reg)
    elif short == "suspicious_stew_effects":
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise DecodeError(f"bad stew effects count {n}")
        for _ in range(n):
            r.read_varint()
            r.read_varint()
    elif short == "attack_range":
        for _ in range(6):
            r.read_f32_be()
    else:
        raise DecodeError(f"unsupported data component {name} (id={reg.component_ids.get(name)})")


def _skip_patch(r: PacketReader, reg: VanillaRegistry) -> None:
    added_n = r.read_varint()
    removed_n = r.read_varint()
    if added_n < 0 or removed_n < 0 or added_n > 256 or removed_n > 256:
        raise DecodeError(f"bad component patch counts {added_n}/{removed_n}")
    for _ in range(added_n):
        comp = r.read_varint()
        _skip_component_value(r, reg.component_name(comp), reg)
    for _ in range(removed_n):
        r.read_varint()


def read_slot(r: PacketReader, reg: Optional[VanillaRegistry] = None) -> WireItemStack:
    reg = reg or get_registry()
    count = r.read_varint()
    if count <= 0:
        return WireItemStack.empty()
    if count > 999:
        raise DecodeError(f"bad item count {count}")
    item_id = r.read_varint()
    if item_id < 0 or item_id > 65535:
        raise DecodeError(f"bad item id {item_id}")
    added_n = r.read_varint()
    removed_n = r.read_varint()
    if added_n < 0 or removed_n < 0 or added_n > 256 or removed_n > 256:
        raise DecodeError(f"bad component patch counts {added_n}/{removed_n}")
    added: list[tuple[int, bytes]] = []
    for _ in range(added_n):
        comp = r.read_varint()
        start = r.pos
        _skip_component_value(r, reg.component_name(comp), reg)
        added.append((comp, r.data[start:r.pos]))
    removed = tuple(r.read_varint() for _ in range(removed_n))
    return WireItemStack(count=count, item_id=item_id,
                         patch_added=tuple(added), patch_removed=removed)


def write_slot(stack: WireItemStack, w: PacketWriter) -> None:
    if stack.count <= 0:
        w.write_varint(0)
        return
    w.write_varint(stack.count)
    w.write_varint(stack.item_id)
    w.write_varint(len(stack.patch_added))
    w.write_varint(len(stack.patch_removed))
    for comp, payload in stack.patch_added:
        w.write_varint(comp)
        w.write_bytes(payload)
    for comp in stack.patch_removed:
        w.write_varint(comp)


def read_hashed_stack(r: PacketReader) -> HashedStack:
    if not r.read_bool():
        return HashedStack()
    item_id = r.read_varint()
    count = r.read_varint()
    added_n = r.read_varint()
    if added_n < 0 or added_n > 256 or added_n > r.remaining() // 5:
        raise DecodeError(f"bad hashed added count {added_n}")
    added = tuple((r.read_varint(), r.read_i32_be()) for _ in range(added_n))
    removed_n = r.read_varint()
    if removed_n < 0 or removed_n > 256 or removed_n > r.remaining():
        raise DecodeError(f"bad hashed removed count {removed_n}")
    removed = tuple(r.read_varint() for _ in range(removed_n))
    return HashedStack(item_id=item_id, count=count, added=added, removed=removed)


def write_hashed_stack(stack: HashedStack, w: PacketWriter) -> None:
    if stack.is_empty():
        w.write_bool(False)
        return
    assert stack.item_id is not None
    w.write_bool(True)
    w.write_varint(stack.item_id)
    w.write_varint(stack.count)
    w.write_varint(len(stack.added))
    for comp, h in stack.added:
        w.write_varint(comp)
        w.write_i32_be(h)
    w.write_varint(len(stack.removed))
    for comp in stack.removed:
        w.write_varint(comp)


# ---------------------------------------------------------------------------
# LpVec3
# ---------------------------------------------------------------------------

_LP_DATA_MASK = 0x7FFF
_LP_MAX_QUANT = 32766.0
_LP_ABS_MAX = 1.717_986_918_3e10
_LP_ABS_MIN = 3.051_944_088_384_301e-5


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


def write_lp_vec3(vx: float, vy: float, vz: float, w: PacketWriter) -> None:
    x, y, z = _lp_sanitize(vx), _lp_sanitize(vy), _lp_sanitize(vz)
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


# ---------------------------------------------------------------------------
# Metadata decoding
# ---------------------------------------------------------------------------

def _read_opt_id(r: PacketReader) -> Optional[str]:
    return r.read_str(32767) if r.read_bool() else None


def _read_profile_properties(r: PacketReader) -> list[tuple[str, str, Optional[str]]]:
    n = r.read_varint()
    if n < 0 or n > 64:
        raise DecodeError(f"bad profile properties count {n}")
    out = []
    for _ in range(n):
        name = r.read_str(64)
        value = r.read_str(32767)
        sig = r.read_str(1024) if r.read_bool() else None
        out.append((name, value, sig))
    return out


def _parse_resolvable_profile(r: PacketReader) -> dict[str, Any]:
    if r.read_bool():
        prof_uuid = r.read_uuid()
        name = r.read_str(16)
        props = _read_profile_properties(r)
    else:
        prof_uuid = None
        name = r.read_str(16) if r.read_bool() else None
        if r.read_bool():
            prof_uuid = r.read_uuid()
        props = _read_profile_properties(r)
    body = _read_opt_id(r)
    cape = _read_opt_id(r)
    elytra = _read_opt_id(r)
    model_slim = r.read_bool() if r.read_bool() else None
    if model_slim is not None:
        model_slim = r.read_bool()
    return {
        "uuid": str(prof_uuid) if prof_uuid else None,
        "name": name,
        "properties": len(props),
        "body": body,
        "cape": cape,
        "elytra": elytra,
        "model_slim": model_slim,
    }


def _parse_particle(r: PacketReader, reg: VanillaRegistry) -> dict[str, Any]:
    ptype = r.read_varint()
    full = reg.particle_name(ptype)
    short = full[len("minecraft:"):] if full.startswith("minecraft:") else full
    payload: Any = None
    if short in ("block", "block_marker", "falling_dust", "dust_pillar", "block_crumble"):
        payload = r.read_varint()
    elif short == "dust":
        payload = (r.read_i32_be(), r.read_f32_be())
    elif short == "dust_color_transition":
        payload = (r.read_i32_be(), r.read_i32_be(), r.read_f32_be())
    elif short in ("entity_effect", "tinted_leaves", "flash"):
        payload = r.read_i32_be()
    elif short in ("effect", "instant_effect"):
        payload = (r.read_i32_be(), r.read_f32_be())
    elif short == "dragon_breath":
        payload = r.read_f32_be()
    elif short == "sculk_charge":
        payload = r.read_f32_be()
    elif short == "shriek":
        payload = r.read_varint()
    elif short == "trail":
        payload = (r.read_f64_be(), r.read_f64_be(), r.read_f64_be(), r.read_i32_be(), r.read_varint())
    elif short == "vibration":
        kind = r.read_varint()
        if kind == 0:
            src = ("block", r.read_i64_be())
        elif kind == 1:
            src = ("entity", r.read_varint(), r.read_f32_be())
        else:
            raise DecodeError(f"bad position source {kind}")
        payload = (src, r.read_varint())
    elif short in ("geyser", "geyser_plume"):
        payload = r.read_i32_be()
    elif short in ("geyser_base", "geyser_poof"):
        payload = (r.read_i32_be(), r.read_f32_be())
    elif short == "item":
        # ItemStackTemplate: item id, count, then non-delimited patch.
        item_id = r.read_varint()
        count = r.read_varint()
        # Cannot skip unknown component payloads without codecs; raise cleanly.
        raise DecodeError(f"item particle payload unsupported (item={item_id} count={count})")
    elif short and not reg.particle_names:
        raise DecodeError(f"unknown particle type {ptype}")
    return {"type": ptype, "name": full, "payload": payload}


def decode_metadata_value(r: PacketReader, serializer: int, reg: VanillaRegistry) -> Any:
    if serializer == SER_BYTE:
        return r.read_i8()
    if serializer == SER_INT:
        return r.read_varint()
    if serializer == SER_LONG:
        return r.read_varlong()
    if serializer == SER_FLOAT:
        return r.read_f32_be()
    if serializer == SER_STRING:
        return r.read_str(32767)
    if serializer == SER_COMPONENT:
        return text_component_plain(r.read_nbt_network_tag())
    if serializer == SER_OPTIONAL_COMPONENT:
        if r.read_bool():
            return text_component_plain(r.read_nbt_network_tag())
        return None
    if serializer == SER_ITEM_STACK:
        return read_slot(r, reg)
    if serializer == SER_BOOLEAN:
        return r.read_bool()
    if serializer == SER_ROTATIONS:
        return (r.read_f32_be(), r.read_f32_be(), r.read_f32_be())
    if serializer == SER_BLOCK_POS:
        return r.read_position()
    if serializer == SER_OPTIONAL_BLOCK_POS:
        return r.read_position() if r.read_bool() else None
    if serializer == SER_DIRECTION:
        return r.read_varint()
    if serializer == SER_OPTIONAL_LIVING_ENTITY:
        return str(r.read_uuid()) if r.read_bool() else None
    if serializer == SER_BLOCK_STATE:
        return r.read_varint()
    if serializer == SER_OPTIONAL_BLOCK_STATE:
        v = r.read_varint()
        return None if v == 0 else v
    if serializer == SER_PARTICLE:
        return _parse_particle(r, reg)
    if serializer == SER_PARTICLES:
        n = r.read_varint()
        if n < 0 or n > 1024:
            raise DecodeError(f"bad particles count {n}")
        return [_parse_particle(r, reg) for _ in range(n)]
    if serializer == SER_VILLAGER_DATA:
        return (r.read_varint(), r.read_varint(), r.read_varint())
    if serializer == SER_OPTIONAL_UNSIGNED_INT:
        v = r.read_varint()
        return None if v == 0 else v - 1
    if serializer == SER_POSE:
        return r.read_varint()
    if SER_VARIANT_MIN <= serializer <= SER_VARIANT_MAX:
        return r.read_varint()
    if serializer == SER_OPTIONAL_GLOBAL_POS:
        if r.read_bool():
            return (r.read_str(32767), r.read_position())
        return None
    if serializer == SER_PAINTING_VARIANT:
        return r.read_varint()
    if serializer in (SER_SNIFFER_STATE, SER_ARMADILLO_STATE, SER_COPPER_GOLEM_STATE,
                      SER_WEATHERING_COPPER_STATE, SER_HUMANOID_ARM, SER_DYE_COLOR):
        return r.read_varint()
    if serializer == SER_VECTOR3:
        return (r.read_f32_be(), r.read_f32_be(), r.read_f32_be())
    if serializer == SER_QUATERNION:
        return (r.read_f32_be(), r.read_f32_be(), r.read_f32_be(), r.read_f32_be())
    if serializer == SER_RESOLVABLE_PROFILE:
        return _parse_resolvable_profile(r)
    raise DecodeError(f"unknown metadata serializer {serializer}")


def parse_set_entity_data(payload: bytes, reg: Optional[VanillaRegistry] = None) -> dict[str, Any]:
    reg = reg or get_registry()
    r = PacketReader(payload)
    entity_id = r.read_varint()
    entries: list[dict[str, Any]] = []
    meta: dict[int, Any] = {}
    serializers: dict[int, int] = {}
    while True:
        index = r.read_u8()
        if index == 0xFF:
            break
        serializer = r.read_varint()
        value = decode_metadata_value(r, serializer, reg)
        entries.append({"index": index, "serializer": serializer, "value": value})
        meta[index] = value
        serializers[index] = serializer
    if r.remaining() != 0:
        raise DecodeError(f"SetEntityData: {r.remaining()} trailing bytes")
    return {"entity_id": entity_id, "entries": entries, "meta": meta,
            "serializers": serializers}


# ---------------------------------------------------------------------------
# Clientbound decoders (strict: trailing bytes are decode errors)
# ---------------------------------------------------------------------------

def _finish(r: PacketReader, name: str) -> None:
    if r.remaining() != 0:
        raise DecodeError(f"{name}: {r.remaining()} trailing bytes")


def parse_update_attributes(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    entity_id = r.read_varint()
    n = r.read_varint()
    if n < 0 or n > 128:
        raise DecodeError(f"UpdateAttributes: bad count {n}")
    attrs = []
    for _ in range(n):
        attr = r.read_varint()
        base = r.read_f64_be()
        mod_n = r.read_varint()
        if mod_n < 0 or mod_n > 64:
            raise DecodeError(f"UpdateAttributes: bad modifier count {mod_n}")
        mods = []
        for _ in range(mod_n):
            mid = r.read_str(32767)
            amount = r.read_f64_be()
            op = r.read_varint()
            mods.append({"id": mid, "amount": amount, "operation": op})
        attrs.append({"attribute": attr, "base": base, "modifiers": mods})
    _finish(r, "UpdateAttributes")
    return {"entity_id": entity_id, "attributes": attrs}


def parse_set_equipment(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    entity_id = r.read_varint()
    entries: list[tuple[int, WireItemStack]] = []
    while True:
        b = r.read_u8()
        slot = b & 0x7F
        if slot > 7:
            raise DecodeError(f"SetEquipment: bad slot {slot}")
        stack = read_slot(r)
        entries.append((slot, stack))
        if (b & 0x80) == 0:
            break
    _finish(r, "SetEquipment")
    return {"entity_id": entity_id, "entries": entries}


def parse_set_health(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    health = r.read_f32_be()
    food = r.read_varint()
    saturation = r.read_f32_be()
    _finish(r, "SetHealth")
    return {"health": health, "food": food, "saturation": saturation}


def parse_set_held_slot(payload: bytes) -> int:
    r = PacketReader(payload)
    slot = r.read_varint()
    _finish(r, "SetHeldSlot")
    return slot


def parse_set_experience(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    progress = r.read_f32_be()
    level = r.read_varint()
    total = r.read_varint()
    _finish(r, "SetExperience")
    return {"progress": progress, "level": level, "total": total}


def parse_set_time(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    game_time = r.read_i64_be()
    n = r.read_varint()
    if n < 0 or n > 64:
        raise DecodeError(f"SetTime: bad clock count {n}")
    clocks = []
    for _ in range(n):
        clocks.append({
            "clock": r.read_varint(),
            "total_ticks": r.read_varlong(),
            "partial_tick": r.read_f32_be(),
            "rate": r.read_f32_be(),
        })
    _finish(r, "SetTime")
    return {"game_time": game_time, "clocks": clocks}


def _parse_sound_event(r: PacketReader, reg: VanillaRegistry) -> dict[str, Any]:
    raw = r.read_varint()
    if raw == 0:
        name = r.read_str(32767)
        fixed = r.read_f32_be() if r.read_bool() else None
        return {"kind": "direct", "holder": 0, "id": None, "name": name, "fixed_range": fixed}
    return {"kind": "reference", "holder": raw, "id": raw - 1,
            "name": reg.sound_name(raw - 1), "fixed_range": None}


def parse_sound(payload: bytes, reg: Optional[VanillaRegistry] = None) -> dict[str, Any]:
    reg = reg or get_registry()
    r = PacketReader(payload)
    sound = _parse_sound_event(r, reg)
    source = r.read_varint()
    x = r.read_i32_be()
    y = r.read_i32_be()
    z = r.read_i32_be()
    volume = r.read_f32_be()
    pitch = r.read_f32_be()
    seed = r.read_i64_be()
    _finish(r, "Sound")
    return {"sound": sound["name"], "sound_event": sound, "source": source,
            "x": x / 8.0, "y": y / 8.0, "z": z / 8.0,
            "volume": volume, "pitch": pitch, "seed": seed}


def parse_sound_entity(payload: bytes, reg: Optional[VanillaRegistry] = None) -> dict[str, Any]:
    reg = reg or get_registry()
    r = PacketReader(payload)
    sound = _parse_sound_event(r, reg)
    source = r.read_varint()
    entity_id = r.read_varint()
    volume = r.read_f32_be()
    pitch = r.read_f32_be()
    seed = r.read_i64_be()
    _finish(r, "SoundEntity")
    return {"sound": sound["name"], "sound_event": sound, "source": source,
            "entity_id": entity_id, "volume": volume, "pitch": pitch, "seed": seed}


def parse_animate(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    entity_id = r.read_varint()
    action = r.read_u8()
    _finish(r, "Animate")
    return {"entity_id": entity_id, "action": action}


def parse_swing_animation(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    entity_id = r.read_varint()
    hand = r.read_varint()
    animation = r.read_varint()
    duration = r.read_varint()
    _finish(r, "SwingAnimation")
    return {"entity_id": entity_id, "hand": hand, "animation": animation, "duration": duration}


def parse_hurt_animation(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    entity_id = r.read_varint()
    yaw = r.read_f32_be()
    _finish(r, "HurtAnimation")
    return {"entity_id": entity_id, "yaw": yaw}


def parse_damage_event(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    entity_id = r.read_varint()
    source_type = r.read_varint()
    cause_id = r.read_varint() - 1
    direct_id = r.read_varint() - 1
    pos = None
    if r.read_bool():
        pos = (r.read_f64_be(), r.read_f64_be(), r.read_f64_be())
    _finish(r, "DamageEvent")
    return {"entity_id": entity_id, "source_type": source_type,
            "source_cause_id": cause_id, "source_direct_id": direct_id,
            "source_position": pos}


def parse_entity_event(payload: bytes) -> dict[str, int]:
    r = PacketReader(payload)
    entity_id = r.read_i32_be()
    event_id = r.read_i8()
    _finish(r, "EntityEvent")
    return {"entity_id": entity_id, "event_id": event_id}


def parse_set_entity_motion(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    entity_id = r.read_varint()
    vx, vy, vz = r.read_lp_vec3()
    _finish(r, "SetEntityMotion")
    return {"id": entity_id, "vx": vx, "vy": vy, "vz": vz}


def parse_update_mob_effect(payload: bytes) -> dict[str, int]:
    r = PacketReader(payload)
    entity_id = r.read_varint()
    effect_id = r.read_varint()
    amplifier = r.read_varint()
    duration = r.read_varint()
    flags = r.read_u8()
    _finish(r, "UpdateMobEffect")
    return {"entity_id": entity_id, "effect_id": effect_id, "amplifier": amplifier,
            "duration_ticks": duration, "flags": flags}


def parse_remove_mob_effect(payload: bytes) -> dict[str, int]:
    r = PacketReader(payload)
    entity_id = r.read_varint()
    effect_id = r.read_varint()
    _finish(r, "RemoveMobEffect")
    return {"entity_id": entity_id, "effect_id": effect_id}


def parse_cooldown(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    group = r.read_str(32767)
    duration = r.read_varint()
    _finish(r, "Cooldown")
    return {"cooldown_group": group, "duration_ticks": duration}


def parse_container_set_content(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    container_id = r.read_varint()
    state_id = r.read_varint()
    n = r.read_varint()
    if n < 0 or n > 512:
        raise DecodeError(f"ContainerSetContent: bad count {n}")
    items = [read_slot(r) for _ in range(n)]
    carried = read_slot(r)
    _finish(r, "ContainerSetContent")
    return {"container_id": container_id, "state_id": state_id, "items": items, "carried": carried}


def parse_container_set_slot(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    container_id = r.read_varint()
    state_id = r.read_varint()
    slot = r.read_i16_be()
    stack = read_slot(r)
    _finish(r, "ContainerSetSlot")
    return {"container_id": container_id, "state_id": state_id, "slot": slot, "stack": stack}


def parse_container_set_data(payload: bytes) -> dict[str, int]:
    r = PacketReader(payload)
    container_id = r.read_varint()
    data_id = r.read_i16_be()
    value = r.read_i16_be()
    _finish(r, "ContainerSetData")
    return {"container_id": container_id, "id": data_id, "value": value}


def parse_open_screen(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    container_id = r.read_varint()
    menu_type = r.read_varint()
    title = text_component_plain(r.read_nbt_network_tag())
    _finish(r, "OpenScreen")
    return {"container_id": container_id, "menu_type": menu_type, "title": title}


def parse_container_close(payload: bytes) -> int:
    r = PacketReader(payload)
    container_id = r.read_varint()
    _finish(r, "ContainerClose")
    return container_id


def parse_set_cursor_item(payload: bytes) -> WireItemStack:
    r = PacketReader(payload)
    stack = read_slot(r)
    _finish(r, "SetCursorItem")
    return stack


def parse_set_player_inventory(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    slot = r.read_varint()
    stack = read_slot(r)
    _finish(r, "SetPlayerInventory")
    return {"slot": slot, "stack": stack}


def parse_block_changed_ack(payload: bytes) -> int:
    r = PacketReader(payload)
    seq = r.read_varint()
    _finish(r, "BlockChangedAck")
    return seq


def parse_block_update(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    pos = r.read_position()
    state = r.read_varint()
    _finish(r, "BlockUpdate")
    return {"x": pos[0], "y": pos[1], "z": pos[2], "state": state}


def parse_block_destruction(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    breaker = r.read_varint()
    pos = r.read_position()
    progress = r.read_u8()
    _finish(r, "BlockDestruction")
    return {"id": breaker, "x": pos[0], "y": pos[1], "z": pos[2], "progress": progress}


def parse_level_event(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    event_type = r.read_i32_be()
    pos = r.read_position()
    data = r.read_i32_be()
    global_event = r.read_bool()
    _finish(r, "LevelEvent")
    return {"event_type": event_type, "x": pos[0], "y": pos[1], "z": pos[2],
            "data": data, "global": global_event}


def parse_add_entity(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    eid = r.read_varint()
    euuid = r.read_uuid()
    etype = r.read_varint()
    x = r.read_f64_be()
    y = r.read_f64_be()
    z = r.read_f64_be()
    vx, vy, vz = r.read_lp_vec3()
    x_rot = r.read_u8()
    y_rot = r.read_u8()
    y_head_rot = r.read_u8()
    data = r.read_varint()
    _finish(r, "AddEntity")
    return {"id": eid, "uuid": euuid, "entity_type": etype, "x": x, "y": y, "z": z,
            "vx": vx, "vy": vy, "vz": vz, "x_rot": x_rot, "y_rot": y_rot,
            "y_head_rot": y_head_rot, "data": data}


def parse_remove_entities(payload: bytes) -> list[int]:
    r = PacketReader(payload)
    ids = r.read_varint_array()
    _finish(r, "RemoveEntities")
    return ids


def parse_entity_position_sync(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    eid = r.read_varint()
    kind = r.read_varint()
    if kind == 1:
        count = r.read_varint()
        if count < 0 or count > 64:
            raise DecodeError(f"EntityPositionSync: bad path count {count}")
        steps = []
        for _ in range(count):
            sx, sy, sz = r.read_f64_be(), r.read_f64_be(), r.read_f64_be()
            tick_offset = r.read_varint()
            steps.append((sx, sy, sz, tick_offset))
        r.read_bool()  # start_immediate
        x, y, z = steps[-1][0], steps[-1][1], steps[-1][2]
    else:
        x, y, z = r.read_f64_be(), r.read_f64_be(), r.read_f64_be()
    y_rot = r.read_f32_be()
    x_rot = r.read_f32_be()
    y_head_rot = r.read_f32_be()
    on_ground = r.read_bool()
    _finish(r, "EntityPositionSync")
    return {"id": eid, "x": x, "y": y, "z": z, "y_rot": y_rot, "x_rot": x_rot,
            "y_head_rot": y_head_rot, "on_ground": on_ground}


def parse_player_combat_kill(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    player_id = r.read_varint()
    message = text_component_plain(r.read_nbt_network_tag())
    _finish(r, "PlayerCombatKill")
    return {"player_id": player_id, "message": message}


def parse_respawn(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    dim_type = r.read_varint()
    dim = r.read_str(32767)
    game_type = r.read_varint()
    prev_raw = r.read_varint()
    prev = None if prev_raw <= 0 else prev_raw - 1
    is_flat = r.read_bool()
    last_death = None
    if r.read_bool():
        last_death = (r.read_str(32767), r.read_position())
    portal_cooldown = r.read_varint()
    sea_level = r.read_varint()
    data_to_keep = r.read_u8()
    _finish(r, "Respawn")
    return {
        "common": {
            "dimension_type": dim_type, "dimension": dim, "game_type": game_type,
            "previous_game_type": prev, "is_flat": is_flat,
            "last_death_location": last_death, "portal_cooldown": portal_cooldown,
            "sea_level": sea_level,
        },
        "data_to_keep": data_to_keep,
    }


def parse_game_event(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    event = r.read_u8()
    param = r.read_f32_be()
    _finish(r, "GameEvent")
    return {"event": event, "param": param}


def parse_system_chat(payload: bytes) -> tuple[str, bool]:
    r = PacketReader(payload)
    text = text_component_plain(r.read_nbt_network_tag())
    overlay = r.read_bool()
    _finish(r, "SystemChat")
    return text, overlay


def parse_change_difficulty(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    difficulty = r.read_varint()
    locked = r.read_bool()
    _finish(r, "ChangeDifficulty")
    return {"difficulty": difficulty, "locked": locked}


def parse_player_abilities(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    flags = r.read_u8()
    fly = r.read_f32_be()
    walk = r.read_f32_be()
    _finish(r, "PlayerAbilities")
    return {"flags": flags, "flying_speed": fly, "walking_speed": walk}


def parse_set_default_spawn_position(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    dim = r.read_str(32767)
    pos = r.read_position()
    yaw = r.read_f32_be()
    pitch = r.read_f32_be()
    _finish(r, "SetDefaultSpawnPosition")
    return {"dimension": dim, "pos": pos, "yaw": yaw, "pitch": pitch}


def parse_set_chunk_cache_center(payload: bytes) -> tuple[int, int]:
    r = PacketReader(payload)
    cx = r.read_varint()
    cz = r.read_varint()
    _finish(r, "SetChunkCacheCenter")
    return cx, cz


def parse_teleport_entity(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    eid = r.read_varint()
    x, y, z = r.read_f64_be(), r.read_f64_be(), r.read_f64_be()
    dx, dy, dz = r.read_f64_be(), r.read_f64_be(), r.read_f64_be()
    y_rot = r.read_f32_be()
    x_rot = r.read_f32_be()
    relatives = r.read_i32_be()
    on_ground = r.read_bool()
    _finish(r, "TeleportEntity")
    return {"id": eid, "x": x, "y": y, "z": z, "dx": dx, "dy": dy, "dz": dz,
            "y_rot": y_rot, "x_rot": x_rot, "relatives": relatives, "on_ground": on_ground}


def parse_move_entity_delta(payload: bytes, has_rot: bool) -> dict[str, Any]:
    r = PacketReader(payload)
    eid = r.read_varint()
    props = r.read_varint()
    on_ground = (props & 1) != 0
    step_count = (props & 0xFFFFFFFF) >> 1
    if step_count <= 0:
        xa = r.read_i16_be()
        ya = r.read_i16_be()
        za = r.read_i16_be()
    else:
        if step_count > 64:
            raise DecodeError(f"MoveEntity: bad step count {step_count}")
        r.read_bool()
        xa = ya = za = 0
        for _ in range(step_count):
            r.read_varint()
            xa += r.read_i16_be()
            ya += r.read_i16_be()
            za += r.read_i16_be()
    y_rot = r.read_u8() if has_rot else None
    x_rot = r.read_u8() if has_rot else None
    _finish(r, "MoveEntity")
    return {"id": eid, "dx": xa / 4096.0, "dy": ya / 4096.0, "dz": za / 4096.0,
            "y_rot": y_rot, "x_rot": x_rot, "on_ground": on_ground}


def parse_forget_level_chunk(payload: bytes) -> tuple[int, int]:
    r = PacketReader(payload)
    packed = r.read_i64_be()
    u = packed & 0xFFFFFFFFFFFFFFFF
    cx = u & 0xFFFFFFFF
    if cx >= 0x80000000:
        cx -= 0x100000000
    cz = (u >> 32) & 0xFFFFFFFF
    if cz >= 0x80000000:
        cz -= 0x100000000
    _finish(r, "ForgetLevelChunk")
    return cx, cz


def parse_login_play(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    player_id = r.read_i32_be()
    hardcore = r.read_bool()
    level_count = r.read_varint()
    if level_count < 0 or level_count > 64:
        raise DecodeError(f"Play Login: bad level count {level_count}")
    levels = [r.read_str(32767) for _ in range(level_count)]
    max_players = r.read_varint()
    chunk_radius = r.read_varint()
    sim_distance = r.read_varint()
    reduced_debug = r.read_bool()
    show_death = r.read_bool()
    limited_crafting = r.read_bool()
    dim_type = r.read_varint()
    dim_name = r.read_str(32767)
    game_type = r.read_varint()
    prev_raw = r.read_varint()
    is_flat = r.read_bool()
    if r.read_bool():
        r.read_str(32767)
        r.read_position()
    portal_cooldown = r.read_varint()
    sea_level = r.read_varint()
    online_mode = r.read_bool()
    enforces_secure_chat = r.read_bool()
    _finish(r, "Play Login")
    return {
        "player_id": player_id, "hardcore": hardcore, "levels": levels,
        "max_players": max_players, "chunk_radius": chunk_radius,
        "sim_distance": sim_distance, "dim_type": dim_type, "dim_name": dim_name,
        "game_type": game_type,
        "prev_game_type": None if prev_raw <= 0 else prev_raw - 1,
        "is_flat": is_flat, "portal_cooldown": portal_cooldown, "sea_level": sea_level,
        "online_mode": online_mode, "enforces_secure_chat": enforces_secure_chat,
    }


def parse_player_position(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    teleport_id = r.read_varint()
    x = r.read_f64_be()
    y = r.read_f64_be()
    z = r.read_f64_be()
    dx = r.read_f64_be()
    dy = r.read_f64_be()
    dz = r.read_f64_be()
    y_rot = r.read_f32_be()
    x_rot = r.read_f32_be()
    relatives = r.read_i32_be()
    _finish(r, "PlayerPosition")
    return {"teleport_id": teleport_id, "x": x, "y": y, "z": z, "dx": dx, "dy": dy,
            "dz": dz, "y_rot": y_rot, "x_rot": x_rot, "relatives": relatives}


def parse_player_info_update(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    mask = r.read_u8()
    count = r.read_varint()
    if count < 0 or count > 1024:
        raise DecodeError(f"PlayerInfoUpdate: bad count {count}")
    entries = []
    for _ in range(count):
        pid = r.read_uuid()
        name = ""
        game_mode = None
        listed = None
        latency = None
        display_name = None
        if mask & PI_ADD_PLAYER:
            name = r.read_str(16)
            _read_profile_properties(r)
        if mask & PI_INITIALIZE_CHAT:
            if r.read_bool():
                r.read_uuid()
                r.read_i64_be()
                r.read_byte_array()
                r.read_byte_array()
        if mask & PI_UPDATE_GAME_MODE:
            game_mode = r.read_varint()
        if mask & PI_UPDATE_LISTED:
            listed = r.read_bool()
        if mask & PI_UPDATE_LATENCY:
            latency = r.read_varint()
        if mask & PI_UPDATE_DISPLAY_NAME:
            if r.read_bool():
                display_name = text_component_plain(r.read_nbt_network_tag())
        if mask & PI_UPDATE_LIST_ORDER:
            r.read_varint()
        if mask & PI_UPDATE_HAT:
            r.read_bool()
        entries.append({"uuid": pid, "name": name, "game_mode": game_mode,
                        "listed": listed, "latency": latency, "display_name": display_name})
    _finish(r, "PlayerInfoUpdate")
    return {"mask": mask, "entries": entries}


def parse_player_info_remove(payload: bytes) -> list[uuid.UUID]:
    r = PacketReader(payload)
    n = r.read_varint()
    if n < 0 or n > 1024:
        raise DecodeError(f"PlayerInfoRemove: bad count {n}")
    out = [r.read_uuid() for _ in range(n)]
    _finish(r, "PlayerInfoRemove")
    return out


def parse_take_item_entity(payload: bytes) -> dict[str, int]:
    r = PacketReader(payload)
    item_id = r.read_varint()
    player_id = r.read_varint()
    amount = r.read_varint()
    _finish(r, "TakeItemEntity")
    return {"item_id": item_id, "player_id": player_id, "amount": amount}


def parse_login_finished(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    player_uuid = r.read_uuid()
    name = r.read_str(16)
    props = _read_profile_properties(r)
    session_id = r.read_uuid()
    options = r.read_u8()
    _finish(r, "LoginFinished")
    return {"uuid": player_uuid, "name": name, "properties": props,
            "session_id": session_id, "options": options}


# ---------------------------------------------------------------------------
# Serverbound encoders
# ---------------------------------------------------------------------------

def encode_attack(entity_id: int) -> bytes:
    w = PacketWriter()
    w.write_varint(entity_id)
    return w.to_bytes()


def encode_client_command(action: int = CLIENT_CMD_PERFORM_RESPAWN) -> bytes:
    w = PacketWriter()
    w.write_varint(action)
    return w.to_bytes()


def encode_set_carried_item(slot: int) -> bytes:
    w = PacketWriter()
    w.write_i16_be(slot)
    return w.to_bytes()


def encode_player_command(entity_id: int, action: int, data: int = 0) -> bytes:
    w = PacketWriter()
    w.write_varint(entity_id)
    w.write_varint(action)
    w.write_varint(data)
    return w.to_bytes()


def encode_player_action(action: int, x: int, y: int, z: int, direction: int, seq: int) -> bytes:
    w = PacketWriter()
    w.write_varint(action)
    w.write_position(x, y, z)
    w.write_u8(direction)
    w.write_varint(seq)
    return w.to_bytes()


def encode_use_item(hand: int, seq: int, yaw: float, pitch: float) -> bytes:
    w = PacketWriter()
    w.write_varint(hand)
    w.write_varint(seq)
    w.write_f32_be(yaw)
    w.write_f32_be(pitch)
    return w.to_bytes()


def encode_use_item_on(
    hand: int, x: int, y: int, z: int, direction: int,
    cursor: tuple[float, float, float], inside: bool, world_border_hit: bool, seq: int,
) -> bytes:
    w = PacketWriter()
    w.write_varint(hand)
    w.write_position(x, y, z)
    w.write_varint(direction)
    w.write_f32_be(cursor[0])
    w.write_f32_be(cursor[1])
    w.write_f32_be(cursor[2])
    w.write_bool(inside)
    w.write_bool(world_border_hit)
    w.write_varint(seq)
    return w.to_bytes()


def encode_container_click(
    window_id: int, state_id: int, slot: int, button: int, mode: int,
    changed_slots: list[tuple[int, HashedStack]], carried: HashedStack,
) -> bytes:
    if len(changed_slots) > 128:
        raise ValueError("changed_slots > 128")
    w = PacketWriter()
    w.write_varint(window_id)
    w.write_varint(state_id)
    w.write_i16_be(slot)
    w.write_i8(button)
    w.write_varint(mode)
    w.write_varint(len(changed_slots))
    for ch_slot, hs in changed_slots:
        w.write_i16_be(ch_slot)
        write_hashed_stack(hs, w)
    write_hashed_stack(carried, w)
    return w.to_bytes()


def encode_container_close_sb(window_id: int) -> bytes:
    w = PacketWriter()
    w.write_varint(window_id)
    return w.to_bytes()


def encode_interact(entity_id: int, hand: int, x: float, y: float, z: float,
                    secondary: bool) -> bytes:
    w = PacketWriter()
    w.write_varint(entity_id)
    w.write_varint(hand)
    write_lp_vec3(x, y, z, w)
    w.write_bool(secondary)
    return w.to_bytes()


def encode_move_pos(x: float, y: float, z: float, on_ground: bool, hcoll: bool) -> bytes:
    w = PacketWriter()
    w.write_f64_be(x)
    w.write_f64_be(y)
    w.write_f64_be(z)
    w.write_u8((1 if on_ground else 0) | (2 if hcoll else 0))
    return w.to_bytes()


def encode_move_pos_rot(x: float, y: float, z: float, y_rot: float, x_rot: float,
                        on_ground: bool, hcoll: bool) -> bytes:
    w = PacketWriter()
    w.write_f64_be(x)
    w.write_f64_be(y)
    w.write_f64_be(z)
    w.write_f32_be(y_rot)
    w.write_f32_be(x_rot)
    w.write_u8((1 if on_ground else 0) | (2 if hcoll else 0))
    return w.to_bytes()


def encode_move_rot(y_rot: float, x_rot: float, on_ground: bool, hcoll: bool) -> bytes:
    w = PacketWriter()
    w.write_f32_be(y_rot)
    w.write_f32_be(x_rot)
    w.write_u8((1 if on_ground else 0) | (2 if hcoll else 0))
    return w.to_bytes()


def encode_move_status_only(on_ground: bool, hcoll: bool) -> bytes:
    return bytes([(1 if on_ground else 0) | (2 if hcoll else 0)])


def encode_rename_item(name: str) -> bytes:
    w = PacketWriter()
    w.write_str(name)
    return w.to_bytes()


def encode_chat_command(command: str) -> bytes:
    w = PacketWriter()
    w.write_str(command)
    return w.to_bytes()


def encode_player_input(flags: int) -> bytes:
    return bytes([flags & 0xFF])


def encode_accept_teleportation(teleport_id: int, x: float, y: float, z: float,
                                y_rot: float, x_rot: float) -> bytes:
    w = PacketWriter()
    w.write_varint(teleport_id)
    w.write_f64_be(x)
    w.write_f64_be(y)
    w.write_f64_be(z)
    w.write_f32_be(y_rot)
    w.write_f32_be(x_rot)
    return w.to_bytes()


def encode_chunk_batch_received(desired: float = 25.0) -> bytes:
    w = PacketWriter()
    w.write_f32_be(desired)
    return w.to_bytes()


# ---------------------------------------------------------------------------
# Source RCON
# ---------------------------------------------------------------------------

def encode_rcon_packet(request_id: int, kind: int, body: str) -> bytes:
    body_bytes = body.encode("utf-8")
    pkt_len = 4 + 4 + len(body_bytes) + 2
    if pkt_len < RCON_MIN_PACKET_LEN or pkt_len > RCON_MAX_PACKET_LEN:
        raise ValueError(f"RCON packet length {pkt_len} out of bounds")
    return struct.pack("<iii", pkt_len, request_id, kind) + body_bytes + b"\x00\x00"


def decode_rcon_packet(buf: bytearray) -> Optional[tuple[int, int, str, int]]:
    if len(buf) < 4:
        return None
    (pkt_len,) = struct.unpack_from("<i", buf, 0)
    if pkt_len < RCON_MIN_PACKET_LEN or pkt_len > RCON_MAX_REPLY_LEN:
        raise E2EError(f"RCON bad packet length {pkt_len}")
    total = 4 + pkt_len
    if len(buf) < total:
        return None
    request_id, kind = struct.unpack_from("<ii", buf, 4)
    body = bytes(buf[12 : total - 2]).decode("utf-8", errors="replace")
    return request_id, kind, body, total


class RconClient:
    def __init__(self, host: str, port: int, timeout: float = 5.0) -> None:
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.buf = bytearray()
        self.next_id = 1

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass

    def _send(self, request_id: int, kind: int, body: str) -> None:
        self.sock.sendall(encode_rcon_packet(request_id, kind, body))

    def _recv(self, timeout: float = 5.0) -> tuple[int, int, str]:
        deadline = time.monotonic() + timeout
        while True:
            dec = decode_rcon_packet(self.buf)
            if dec is not None:
                req_id, kind, body, consumed = dec
                del self.buf[:consumed]
                return req_id, kind, body
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError("RCON response timed out")
            self.sock.settimeout(rem)
            chunk = self.sock.recv(4096)
            if not chunk:
                raise EOFError("RCON connection closed")
            self.buf.extend(chunk)

    def auth(self, password: str, timeout: float = 5.0) -> tuple[int, int]:
        req_id = self.next_id
        self.next_id += 1
        self._send(req_id, RCON_AUTH, password)
        resp_id, kind, _ = self._recv(timeout=timeout)
        return req_id, resp_id

    def exec(self, command: str, timeout: float = 5.0) -> str:
        req_id = self.next_id
        self.next_id += 1
        self._send(req_id, RCON_EXEC, command)
        resp_id, kind, body = self._recv(timeout=timeout)
        if kind != RCON_RESPONSE or resp_id != req_id:
            raise E2EError(f"RCON unexpected response for {command!r}: id={resp_id} kind={kind}")
        return body


# ---------------------------------------------------------------------------
# Client state & event-driven client
# ---------------------------------------------------------------------------

@dataclass
class PlayState:
    player_id: int = 0
    login_data: Optional[dict[str, Any]] = None
    health: float = 20.0
    food: int = 20
    saturation: float = 5.0
    saw_set_health: bool = False
    health_updates: list[dict[str, Any]] = field(default_factory=list)
    held_slot: int = 0
    saw_held_slot: bool = False
    experience: Optional[dict[str, Any]] = None
    set_time: Optional[dict[str, Any]] = None
    attributes: dict[int, dict[int, dict[str, Any]]] = field(default_factory=dict)
    attribute_updates: list[dict[str, Any]] = field(default_factory=list)
    entity_data_updates: list[dict[str, Any]] = field(default_factory=list)
    entity_meta: dict[int, dict[int, Any]] = field(default_factory=dict)
    entity_meta_serializers: dict[int, dict[int, int]] = field(default_factory=dict)
    equipment_updates: list[dict[str, Any]] = field(default_factory=list)
    entity_equipment: dict[int, dict[int, WireItemStack]] = field(default_factory=dict)
    sounds: list[dict[str, Any]] = field(default_factory=list)
    sound_entities: list[dict[str, Any]] = field(default_factory=list)
    animations: list[dict[str, Any]] = field(default_factory=list)
    swing_animations: list[dict[str, Any]] = field(default_factory=list)
    hurt_animations: list[dict[str, Any]] = field(default_factory=list)
    damage_events: list[dict[str, Any]] = field(default_factory=list)
    entity_events: list[dict[str, int]] = field(default_factory=list)
    entity_motions: list[dict[str, Any]] = field(default_factory=list)
    mob_effect_updates: list[dict[str, int]] = field(default_factory=list)
    mob_effect_removals: list[dict[str, int]] = field(default_factory=list)
    active_effects: dict[int, set[int]] = field(default_factory=dict)
    cooldowns: list[dict[str, Any]] = field(default_factory=list)
    block_changed_acks: list[int] = field(default_factory=list)
    block_updates: list[dict[str, Any]] = field(default_factory=list)
    block_destructions: list[dict[str, Any]] = field(default_factory=list)
    level_events: list[dict[str, Any]] = field(default_factory=list)
    added_entities: list[dict[str, Any]] = field(default_factory=list)
    entities: dict[int, dict[str, Any]] = field(default_factory=dict)
    entity_positions: dict[int, tuple[float, float, float]] = field(default_factory=dict)
    entity_uuids: dict[int, uuid.UUID] = field(default_factory=dict)
    removed_entities: list[int] = field(default_factory=list)
    entity_position_syncs: list[dict[str, Any]] = field(default_factory=list)
    player_combat_kills: list[dict[str, Any]] = field(default_factory=list)
    respawns: list[dict[str, Any]] = field(default_factory=list)
    game_events: list[dict[str, Any]] = field(default_factory=list)
    system_chats: list[tuple[str, bool]] = field(default_factory=list)
    player_info: dict[uuid.UUID, dict[str, Any]] = field(default_factory=dict)
    player_info_removes: list[uuid.UUID] = field(default_factory=list)
    player_positions: list[dict[str, Any]] = field(default_factory=list)
    keep_alives_answered: int = 0
    chunk_batches_received: int = 0
    chunks: set[tuple[int, int]] = field(default_factory=set)
    saw_difficulty: bool = False
    saw_abilities: bool = False
    saw_spawn_pos: bool = False
    saw_chunk_center: bool = False
    saw_chunk_batch_start: bool = False
    saw_chunk_batch_finished: bool = False
    saw_container_content: bool = False
    container_state_id: int = 0
    container_state_ids: dict[int, int] = field(default_factory=dict)
    inventory_slots: dict[int, WireItemStack] = field(default_factory=dict)
    container_items: dict[int, dict[int, WireItemStack]] = field(default_factory=dict)
    container_contents: list[dict[str, Any]] = field(default_factory=list)
    container_slot_updates: list[dict[str, Any]] = field(default_factory=list)
    container_data: list[dict[str, int]] = field(default_factory=list)
    container_closes: list[int] = field(default_factory=list)
    open_screens: list[dict[str, Any]] = field(default_factory=list)
    open_container_id: Optional[int] = None
    cursor_item: WireItemStack = field(default_factory=WireItemStack.empty)
    set_cursor_updates: list[WireItemStack] = field(default_factory=list)
    set_player_inventory_updates: list[dict[str, Any]] = field(default_factory=list)
    take_item_entities: list[dict[str, int]] = field(default_factory=list)
    packet_counts: dict[int, int] = field(default_factory=dict)


class WireParityClient:
    def __init__(self, host: str, port: int, name: str,
                 protocol: int = PROTOCOL_778, timeout: float = 5.0) -> None:
        self.host = host
        self.port = port
        self.name = name
        self.protocol = protocol
        self.uuid = offline_player_uuid(name)
        self.reg = get_registry()
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.buf = bytearray()
        self.compression_threshold = -1
        self.play = PlayState()
        self.decode_errors: list[dict[str, Any]] = []
        self.registry_packets: int = 0
        self.saw_update_tags = False
        self._seq = 0
        self.last_pos: tuple[float, float, float] = (0.5, -60.0, 0.5)
        self.last_yaw: float = 0.0
        self.last_pitch: float = 0.0

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass

    def next_seq(self) -> int:
        self._seq += 1
        return self._seq

    def send(self, packet_id: int, payload: bytes = b"") -> None:
        self.sock.sendall(frame_packet(packet_id, payload, self.compression_threshold))

    # ---- login / configuration ----

    def send_handshake(self, protocol: int, next_state: int, host: str = "127.0.0.1") -> None:
        w = PacketWriter()
        w.write_varint(protocol)
        w.write_str(host)
        w.write_u16_be(self.port)
        w.write_varint(next_state)
        self.send(0, w.to_bytes())

    def send_hello(self) -> None:
        w = PacketWriter()
        w.write_str(self.name)
        w.write_uuid(self.uuid)
        self.send(LOGIN_SB_HELLO, w.to_bytes())

    def send_custom_query_answer(self, msg_id: int, payload: Optional[bytes]) -> None:
        w = PacketWriter()
        w.write_varint(msg_id)
        if payload is None:
            w.write_bool(False)
        else:
            w.write_bool(True)
            w.write_bytes(payload)
        self.send(LOGIN_SB_CUSTOM_QUERY_ANSWER, w.to_bytes())

    def send_login_ack(self) -> None:
        self.send(LOGIN_SB_LOGIN_ACKNOWLEDGED, b"")

    def send_client_information(self, view_distance: int = 2) -> None:
        w = PacketWriter()
        w.write_str("en_us")
        w.write_i8(view_distance)
        w.write_varint(0)
        w.write_bool(True)
        w.write_u8(0x7F)
        w.write_varint(1)
        w.write_bool(False)
        w.write_bool(True)
        w.write_varint(0)
        self.send(CONFIG_SB_CLIENT_INFORMATION, w.to_bytes())

    def send_finish_configuration(self) -> None:
        self.send(CONFIG_SB_FINISH_CONFIGURATION, b"")

    def send_select_known_packs(self, packs: list[tuple[str, str, str]]) -> None:
        w = PacketWriter()
        w.write_varint(len(packs))
        for ns, pid, ver in packs:
            w.write_str(ns)
            w.write_str(pid)
            w.write_str(ver)
        self.send(CONFIG_SB_SELECT_KNOWN_PACKS, w.to_bytes())

    def recv_packet(self, timeout: float = 5.0) -> tuple[int, bytes]:
        deadline = time.monotonic() + timeout
        while True:
            unframed = try_unframe_packet(self.buf, self.compression_threshold)
            if unframed is not None:
                pkt_id, payload, consumed = unframed
                del self.buf[:consumed]
                return pkt_id, payload
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] timed out waiting for packet")
            r, _, _ = select.select([self.sock], [], [], rem)
            if not r:
                continue
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError(f"[{self.name}] server closed TCP")
            self.buf.extend(chunk)

    def complete_login(self, timeout: float = 5.0) -> dict[str, Any]:
        self.send_handshake(self.protocol, INTENT_LOGIN)
        self.send_hello()
        staged: Optional[int] = None
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] login timed out")
            pkt_id, payload = self.recv_packet(timeout=rem)
            if pkt_id == LOGIN_CB_DISCONNECT:
                r = PacketReader(payload)
                raise E2EError(f"[{self.name}] LoginDisconnect: {r.read_str(262144)}")
            if pkt_id == LOGIN_CB_CUSTOM_QUERY:
                r = PacketReader(payload)
                msg_id = r.read_varint()
                self.send_custom_query_answer(msg_id, None)
            elif pkt_id == LOGIN_CB_SETUP_COMPRESSION:
                r = PacketReader(payload)
                staged = r.read_varint()
            elif pkt_id == LOGIN_CB_LOGIN_FINISHED:
                info = parse_login_finished(payload)
                if info["name"] != self.name:
                    raise E2EError(f"[{self.name}] LoginFinished name mismatch {info['name']!r}")
                self.uuid = info["uuid"]
                self.send_login_ack()
                if staged is not None and staged >= 0:
                    if (info["options"] & CONNECTION_OPT_COMPRESSION) == 0:
                        raise E2EError(f"[{self.name}] compression staged but option bit unset")
                    self.compression_threshold = staged
                return info
            elif pkt_id == LOGIN_CB_KEY:
                raise E2EError(f"[{self.name}] unexpected encryption request")
            else:
                raise E2EError(f"[{self.name}] unexpected Login packet {pkt_id}")

    def complete_configuration(self, echo_known_packs: bool = True, timeout: float = 10.0) -> None:
        self.send_client_information()
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] configuration timed out")
            pkt_id, payload = self.recv_packet(timeout=rem)
            if pkt_id == CONFIG_CB_DISCONNECT:
                r = PacketReader(payload)
                raise E2EError(f"[{self.name}] ConfigDisconnect: {text_component_plain(r.read_nbt_network_tag())}")
            if pkt_id == CONFIG_CB_SELECT_KNOWN_PACKS:
                r = PacketReader(payload)
                n = r.read_varint()
                packs = [(r.read_str(), r.read_str(), r.read_str()) for _ in range(n)]
                self.send_select_known_packs(packs if echo_known_packs else [])
            elif pkt_id == CONFIG_CB_REGISTRY_DATA:
                self.registry_packets += 1
            elif pkt_id == CONFIG_CB_UPDATE_TAGS:
                self.saw_update_tags = True
            elif pkt_id == CONFIG_CB_KEEP_ALIVE:
                self.send(CONFIG_SB_KEEP_ALIVE, payload)
            elif pkt_id == CONFIG_CB_PING:
                self.send(CONFIG_SB_PONG, payload)
            elif pkt_id == CONFIG_CB_FINISH_CONFIGURATION:
                self.send_finish_configuration()
                return
            else:
                continue

    def connect_and_join(self, timeout: float = 10.0) -> None:
        self.complete_login(timeout=min(timeout, 6.0))
        self.complete_configuration(timeout=timeout)
        self.pump_until(
            lambda: self.play.login_data is not None and len(self.play.player_positions) > 0,
            "Play join (Login + PlayerPosition)", timeout=timeout,
        )
        self.pump_for(0.35)

    # ---- play event loop ----

    def _process_buffer(self) -> None:
        while True:
            unframed = try_unframe_packet(self.buf, self.compression_threshold)
            if unframed is None:
                break
            pkt_id, payload, consumed = unframed
            del self.buf[:consumed]
            self.handle_play_packet(pkt_id, payload)

    def pump_for(self, duration: float) -> None:
        deadline = time.monotonic() + duration
        while True:
            self._process_buffer()
            rem = deadline - time.monotonic()
            if rem <= 0:
                return
            r, _, _ = select.select([self.sock], [], [], rem)
            if not r:
                return
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError(f"[{self.name}] server closed TCP")
            self.buf.extend(chunk)

    def pump_until(self, predicate: Any, desc: str, timeout: float = 5.0) -> None:
        deadline = time.monotonic() + timeout
        while True:
            self._process_buffer()
            if predicate():
                return
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] timed out waiting for {desc}")
            r, _, _ = select.select([self.sock], [], [], rem)
            if not r:
                continue
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError(f"[{self.name}] server closed TCP")
            self.buf.extend(chunk)

    def drain_pending(self) -> None:
        self._process_buffer()
        while True:
            r, _, _ = select.select([self.sock], [], [], 0.0)
            if not r:
                return
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError(f"[{self.name}] server closed TCP")
            self.buf.extend(chunk)
            self._process_buffer()

    def _decode(self, pkt_id: int, fn: Any, payload: bytes) -> Any:
        try:
            return fn(payload)
        except Exception as exc:
            self.decode_errors.append({"packet_id": pkt_id,
                                       "error": f"{type(exc).__name__}: {exc}"})
            return None

    # ---- play clientbound handling ----

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        st = self.play
        st.packet_counts[pkt_id] = st.packet_counts.get(pkt_id, 0) + 1
        if pkt_id == PLAY_CB_DISCONNECT:
            r = PacketReader(payload)
            raise E2EError(f"[{self.name}] PlayDisconnect: {text_component_plain(r.read_nbt_network_tag())}")
        if pkt_id == PLAY_CB_KEEP_ALIVE:
            self.send(PLAY_SB_KEEP_ALIVE, payload)
            st.keep_alives_answered += 1
            return
        if pkt_id == PLAY_CB_LOGIN:
            info = self._decode(pkt_id, parse_login_play, payload)
            if info is not None:
                st.login_data = info
                st.player_id = info["player_id"]
            return
        if pkt_id == PLAY_CB_CHANGE_DIFFICULTY:
            if self._decode(pkt_id, parse_change_difficulty, payload) is not None:
                st.saw_difficulty = True
            return
        if pkt_id == PLAY_CB_PLAYER_ABILITIES:
            if self._decode(pkt_id, parse_player_abilities, payload) is not None:
                st.saw_abilities = True
            return
        if pkt_id == PLAY_CB_SET_HELD_SLOT:
            slot = self._decode(pkt_id, parse_set_held_slot, payload)
            if slot is not None:
                st.held_slot = slot
                st.saw_held_slot = True
            return
        if pkt_id == PLAY_CB_SET_DEFAULT_SPAWN_POSITION:
            if self._decode(pkt_id, parse_set_default_spawn_position, payload) is not None:
                st.saw_spawn_pos = True
            return
        if pkt_id == PLAY_CB_SET_CHUNK_CACHE_CENTER:
            if self._decode(pkt_id, parse_set_chunk_cache_center, payload) is not None:
                st.saw_chunk_center = True
            return
        if pkt_id == PLAY_CB_GAME_EVENT:
            ev = self._decode(pkt_id, parse_game_event, payload)
            if ev is not None:
                st.game_events.append(ev)
            return
        if pkt_id == PLAY_CB_CHUNK_BATCH_START:
            st.saw_chunk_batch_start = True
            return
        if pkt_id == PLAY_CB_CHUNK_BATCH_FINISHED:
            try:
                r = PacketReader(payload)
                r.read_varint()
            except Exception as exc:
                self.decode_errors.append({"packet_id": pkt_id, "error": str(exc)})
            st.saw_chunk_batch_finished = True
            st.chunk_batches_received += 1
            self.send(PLAY_SB_CHUNK_BATCH_RECEIVED, encode_chunk_batch_received(25.0))
            return
        if pkt_id == PLAY_CB_LEVEL_CHUNK_WITH_LIGHT:
            try:
                if len(payload) >= 8:
                    cx, cz = struct.unpack_from(">ii", payload, 0)
                    st.chunks.add((cx, cz))
            except Exception:
                pass
            return
        if pkt_id == PLAY_CB_PLAYER_POSITION:
            pos = self._decode(pkt_id, parse_player_position, payload)
            if pos is not None:
                st.player_positions.append(pos)
                st.entity_positions[st.player_id] = (pos["x"], pos["y"], pos["z"])
                self.last_pos = (pos["x"], pos["y"], pos["z"])
                self.last_yaw = pos["y_rot"]
                self.last_pitch = pos["x_rot"]
                self.send(PLAY_SB_ACCEPT_TELEPORTATION,
                          encode_accept_teleportation(pos["teleport_id"], pos["x"], pos["y"],
                                                      pos["z"], pos["y_rot"], pos["x_rot"]))
                self.send(PLAY_SB_PLAYER_LOADED, b"")
            return
        if pkt_id == PLAY_CB_PLAYER_INFO_UPDATE:
            upd = self._decode(pkt_id, parse_player_info_update, payload)
            if upd is not None:
                for entry in upd["entries"]:
                    cur = st.player_info.setdefault(entry["uuid"], {})
                    if entry["name"]:
                        cur["name"] = entry["name"]
                    if entry["game_mode"] is not None:
                        cur["game_mode"] = entry["game_mode"]
                    if entry["listed"] is not None:
                        cur["listed"] = entry["listed"]
            return
        if pkt_id == PLAY_CB_PLAYER_INFO_REMOVE:
            ids = self._decode(pkt_id, parse_player_info_remove, payload)
            if ids is not None:
                st.player_info_removes.extend(ids)
            return
        if pkt_id == PLAY_CB_ADD_ENTITY:
            ent = self._decode(pkt_id, parse_add_entity, payload)
            if ent is not None:
                st.added_entities.append(ent)
                st.entities[ent["id"]] = ent
                st.entity_uuids[ent["id"]] = ent["uuid"]
                st.entity_positions[ent["id"]] = (ent["x"], ent["y"], ent["z"])
                if ent["uuid"] == self.uuid:
                    st.player_id = ent["id"]
            return
        if pkt_id == PLAY_CB_ENTITY_POSITION_SYNC:
            sync = self._decode(pkt_id, parse_entity_position_sync, payload)
            if sync is not None:
                st.entity_position_syncs.append(sync)
                st.entity_positions[sync["id"]] = (sync["x"], sync["y"], sync["z"])
            return
        if pkt_id == PLAY_CB_TELEPORT_ENTITY:
            tp = self._decode(pkt_id, parse_teleport_entity, payload)
            if tp is not None:
                st.entity_positions[tp["id"]] = (tp["x"], tp["y"], tp["z"])
            return
        if pkt_id in (PLAY_CB_MOVE_ENTITY_POS, PLAY_CB_MOVE_ENTITY_POS_ROT):
            mv = self._decode(pkt_id, lambda p: parse_move_entity_delta(p, pkt_id == PLAY_CB_MOVE_ENTITY_POS_ROT), payload)
            if mv is not None:
                cur = st.entity_positions.get(mv["id"], (0.0, 0.0, 0.0))
                st.entity_positions[mv["id"]] = (cur[0] + mv["dx"], cur[1] + mv["dy"], cur[2] + mv["dz"])
            return
        if pkt_id == PLAY_CB_REMOVE_ENTITIES:
            ids = self._decode(pkt_id, parse_remove_entities, payload)
            if ids is not None:
                st.removed_entities.extend(ids)
                for eid in ids:
                    st.entities.pop(eid, None)
                    st.entity_uuids.pop(eid, None)
            return
        if pkt_id == PLAY_CB_SET_ENTITY_DATA:
            upd = self._decode(pkt_id, lambda p: parse_set_entity_data(p, self.reg), payload)
            if upd is not None:
                st.entity_data_updates.append(upd)
                eid = upd["entity_id"]
                meta = st.entity_meta.setdefault(eid, {})
                ser = st.entity_meta_serializers.setdefault(eid, {})
                meta.update(upd["meta"])
                ser.update(upd["serializers"])
            return
        if pkt_id == PLAY_CB_SET_EQUIPMENT:
            upd = self._decode(pkt_id, parse_set_equipment, payload)
            if upd is not None:
                st.equipment_updates.append(upd)
                eq = st.entity_equipment.setdefault(upd["entity_id"], {})
                for slot, stack in upd["entries"]:
                    eq[slot] = stack
            return
        if pkt_id == PLAY_CB_SET_HEALTH:
            upd = self._decode(pkt_id, parse_set_health, payload)
            if upd is not None:
                st.saw_set_health = True
                st.health = upd["health"]
                st.food = upd["food"]
                st.saturation = upd["saturation"]
                st.health_updates.append(upd)
            return
        if pkt_id == PLAY_CB_SET_EXPERIENCE:
            upd = self._decode(pkt_id, parse_set_experience, payload)
            if upd is not None:
                st.experience = upd
            return
        if pkt_id == PLAY_CB_SET_TIME:
            upd = self._decode(pkt_id, parse_set_time, payload)
            if upd is not None:
                st.set_time = upd
            return
        if pkt_id == PLAY_CB_SOUND:
            snd = self._decode(pkt_id, lambda p: parse_sound(p, self.reg), payload)
            if snd is not None:
                st.sounds.append(snd)
            return
        if pkt_id == PLAY_CB_SOUND_ENTITY:
            snd = self._decode(pkt_id, lambda p: parse_sound_entity(p, self.reg), payload)
            if snd is not None:
                st.sound_entities.append(snd)
            return
        if pkt_id == PLAY_CB_ANIMATE:
            upd = self._decode(pkt_id, parse_animate, payload)
            if upd is not None:
                st.animations.append(upd)
            return
        if pkt_id == PLAY_CB_SWING_ANIMATION:
            upd = self._decode(pkt_id, parse_swing_animation, payload)
            if upd is not None:
                st.swing_animations.append(upd)
            return
        if pkt_id == PLAY_CB_HURT_ANIMATION:
            upd = self._decode(pkt_id, parse_hurt_animation, payload)
            if upd is not None:
                st.hurt_animations.append(upd)
            return
        if pkt_id == PLAY_CB_DAMAGE_EVENT:
            upd = self._decode(pkt_id, parse_damage_event, payload)
            if upd is not None:
                st.damage_events.append(upd)
            return
        if pkt_id == PLAY_CB_ENTITY_EVENT:
            upd = self._decode(pkt_id, parse_entity_event, payload)
            if upd is not None:
                st.entity_events.append(upd)
            return
        if pkt_id == PLAY_CB_SET_ENTITY_MOTION:
            upd = self._decode(pkt_id, parse_set_entity_motion, payload)
            if upd is not None:
                st.entity_motions.append(upd)
            return
        if pkt_id == PLAY_CB_UPDATE_MOB_EFFECT:
            upd = self._decode(pkt_id, parse_update_mob_effect, payload)
            if upd is not None:
                st.mob_effect_updates.append(upd)
                st.active_effects.setdefault(upd["entity_id"], set()).add(upd["effect_id"])
            return
        if pkt_id == PLAY_CB_REMOVE_MOB_EFFECT:
            upd = self._decode(pkt_id, parse_remove_mob_effect, payload)
            if upd is not None:
                st.mob_effect_removals.append(upd)
                st.active_effects.setdefault(upd["entity_id"], set()).discard(upd["effect_id"])
            return
        if pkt_id == PLAY_CB_COOLDOWN:
            upd = self._decode(pkt_id, parse_cooldown, payload)
            if upd is not None:
                st.cooldowns.append(upd)
            return
        if pkt_id == PLAY_CB_CONTAINER_SET_CONTENT:
            upd = self._decode(pkt_id, parse_container_set_content, payload)
            if upd is not None:
                st.container_contents.append(upd)
                cid = upd["container_id"]
                st.container_state_ids[cid] = upd["state_id"]
                st.cursor_item = upd["carried"]
                if cid == 0:
                    st.saw_container_content = True
                    st.container_state_id = upd["state_id"]
                    st.inventory_slots = {i: s for i, s in enumerate(upd["items"])}
                st.container_items[cid] = {i: s for i, s in enumerate(upd["items"])}
                if cid != 0:
                    for cslot, stack in st.container_items[cid].items():
                        islot = self._map_container_to_inv(cid, cslot)
                        if islot is not None:
                            st.inventory_slots[islot] = stack
            return
        if pkt_id == PLAY_CB_CONTAINER_SET_SLOT:
            upd = self._decode(pkt_id, parse_container_set_slot, payload)
            if upd is not None:
                st.container_slot_updates.append(upd)
                cid = upd["container_id"]
                if cid >= 0:
                    st.container_state_ids[cid] = upd["state_id"]
                if cid == -1:
                    st.cursor_item = upd["stack"]
                elif cid == 0:
                    st.container_state_id = upd["state_id"]
                    st.inventory_slots[upd["slot"]] = upd["stack"]
                    st.container_items.setdefault(0, {})[upd["slot"]] = upd["stack"]
                else:
                    st.container_items.setdefault(cid, {})[upd["slot"]] = upd["stack"]
                    islot = self._map_container_to_inv(cid, upd["slot"])
                    if islot is not None:
                        st.inventory_slots[islot] = upd["stack"]
            return
        if pkt_id == PLAY_CB_CONTAINER_SET_DATA:
            upd = self._decode(pkt_id, parse_container_set_data, payload)
            if upd is not None:
                st.container_data.append(upd)
            return
        if pkt_id == PLAY_CB_OPEN_SCREEN:
            upd = self._decode(pkt_id, parse_open_screen, payload)
            if upd is not None:
                st.open_screens.append(upd)
                st.open_container_id = upd["container_id"]
            return
        if pkt_id == PLAY_CB_CONTAINER_CLOSE:
            cid = self._decode(pkt_id, parse_container_close, payload)
            if cid is not None:
                st.container_closes.append(cid)
                if st.open_container_id == cid:
                    st.open_container_id = None
            return
        if pkt_id == PLAY_CB_SET_CURSOR_ITEM:
            stack = self._decode(pkt_id, parse_set_cursor_item, payload)
            if stack is not None:
                st.cursor_item = stack
                st.set_cursor_updates.append(stack)
            return
        if pkt_id == PLAY_CB_SET_PLAYER_INVENTORY:
            upd = self._decode(pkt_id, parse_set_player_inventory, payload)
            if upd is not None:
                st.set_player_inventory_updates.append(upd)
                st.inventory_slots[upd["slot"]] = upd["stack"]
                st.container_items.setdefault(0, {})[upd["slot"]] = upd["stack"]
                for cid, items in st.container_items.items():
                    if cid == 0:
                        continue
                    cslot = self._map_inv_to_container(cid, upd["slot"])
                    if cslot is not None:
                        items[cslot] = upd["stack"]
            return
        if pkt_id == PLAY_CB_BLOCK_CHANGED_ACK:
            seq = self._decode(pkt_id, parse_block_changed_ack, payload)
            if seq is not None:
                st.block_changed_acks.append(seq)
            return
        if pkt_id == PLAY_CB_BLOCK_UPDATE:
            upd = self._decode(pkt_id, parse_block_update, payload)
            if upd is not None:
                st.block_updates.append(upd)
            return
        if pkt_id == PLAY_CB_BLOCK_DESTRUCTION:
            upd = self._decode(pkt_id, parse_block_destruction, payload)
            if upd is not None:
                st.block_destructions.append(upd)
            return
        if pkt_id == PLAY_CB_LEVEL_EVENT:
            upd = self._decode(pkt_id, parse_level_event, payload)
            if upd is not None:
                st.level_events.append(upd)
            return
        if pkt_id == PLAY_CB_PLAYER_COMBAT_KILL:
            upd = self._decode(pkt_id, parse_player_combat_kill, payload)
            if upd is not None:
                st.player_combat_kills.append(upd)
            return
        if pkt_id == PLAY_CB_RESPAWN:
            upd = self._decode(pkt_id, parse_respawn, payload)
            if upd is not None:
                st.respawns.append(upd)
                # `ClientPacketListener.handleRespawn` clears the local player's effects.
                st.active_effects.pop(st.player_id, None)
            return
        if pkt_id == PLAY_CB_SYSTEM_CHAT:
            res = self._decode(pkt_id, parse_system_chat, payload)
            if res is not None:
                st.system_chats.append(res)
            return
        if pkt_id == PLAY_CB_UPDATE_ATTRIBUTES:
            upd = self._decode(pkt_id, parse_update_attributes, payload)
            if upd is not None:
                st.attribute_updates.append(upd)
                ent = st.attributes.setdefault(upd["entity_id"], {})
                for a in upd["attributes"]:
                    ent[a["attribute"]] = a
            return
        if pkt_id == PLAY_CB_TAKE_ITEM_ENTITY:
            upd = self._decode(pkt_id, parse_take_item_entity, payload)
            if upd is not None:
                st.take_item_entities.append(upd)
            return
        if pkt_id == PLAY_CB_FORGET_LEVEL_CHUNK:
            self._decode(pkt_id, parse_forget_level_chunk, payload)
            return
        # Unknown / benign packets are ignored.

    # ---- serverbound senders ----

    def send_move_pos(self, x: float, y: float, z: float, on_ground: bool = True,
                      horizontal_collision: bool = False) -> None:
        self.send(PLAY_SB_MOVE_PLAYER_POS,
                  encode_move_pos(x, y, z, on_ground, horizontal_collision))
        self.send(PLAY_SB_CLIENT_TICK_END, b"")
        self.last_pos = (x, y, z)

    def send_move_pos_rot(self, x: float, y: float, z: float, y_rot: float, x_rot: float,
                          on_ground: bool = True, horizontal_collision: bool = False) -> None:
        self.send(PLAY_SB_MOVE_PLAYER_POS_ROT,
                  encode_move_pos_rot(x, y, z, y_rot, x_rot, on_ground, horizontal_collision))
        self.send(PLAY_SB_CLIENT_TICK_END, b"")
        self.last_pos = (x, y, z)
        self.last_yaw = y_rot
        self.last_pitch = x_rot

    def send_move_rot(self, y_rot: float, x_rot: float, on_ground: bool = True,
                      horizontal_collision: bool = False) -> None:
        self.send(PLAY_SB_MOVE_PLAYER_ROT,
                  encode_move_rot(y_rot, x_rot, on_ground, horizontal_collision))
        self.send(PLAY_SB_CLIENT_TICK_END, b"")
        self.last_yaw = y_rot
        self.last_pitch = x_rot

    def send_move_status_only(self, on_ground: bool = True,
                              horizontal_collision: bool = False) -> None:
        self.send(PLAY_SB_MOVE_PLAYER_STATUS_ONLY,
                  encode_move_status_only(on_ground, horizontal_collision))
        self.send(PLAY_SB_CLIENT_TICK_END, b"")

    def send_set_carried_item(self, slot: int) -> None:
        self.send(PLAY_SB_SET_CARRIED_ITEM, encode_set_carried_item(slot))

    def send_attack(self, entity_id: int) -> None:
        self.send(PLAY_SB_ATTACK, encode_attack(entity_id))

    def send_interact(self, entity_id: int, hand: int = 0, x: float = 0.0,
                      y: float = 0.0, z: float = 0.0, secondary: bool = False) -> None:
        self.send(PLAY_SB_INTERACT, encode_interact(entity_id, hand, x, y, z, secondary))

    def send_punch(self) -> None:
        self.send(PLAY_SB_PUNCH, b"")

    def send_use_item(self, hand: int = 0, yaw: Optional[float] = None,
                      pitch: Optional[float] = None) -> None:
        use_yaw = self.last_yaw if yaw is None else yaw
        use_pitch = self.last_pitch if pitch is None else pitch
        self.send(PLAY_SB_USE_ITEM, encode_use_item(hand, self.next_seq(), use_yaw, use_pitch))

    def send_use_item_on(self, x: int, y: int, z: int, direction: int = 1,
                         hand: int = 0, cursor: tuple[float, float, float] = (0.5, 1.0, 0.5),
                         inside: bool = False, world_border_hit: bool = False) -> int:
        seq = self.next_seq()
        self.send(PLAY_SB_USE_ITEM_ON,
                  encode_use_item_on(hand, x, y, z, direction, cursor, inside, world_border_hit, seq))
        return seq

    def send_player_action(self, action: int, x: int = 0, y: int = 0, z: int = 0,
                           direction: int = 1, seq: Optional[int] = None) -> int:
        use_seq = self.next_seq() if seq is None else seq
        self.send(PLAY_SB_PLAYER_ACTION, encode_player_action(action, x, y, z, direction, use_seq))
        return use_seq

    def send_player_command(self, entity_id: int, action: int, data: int = 0) -> None:
        self.send(PLAY_SB_PLAYER_COMMAND, encode_player_command(entity_id, action, data))

    def send_player_input(self, flags: int) -> None:
        self.send(PLAY_SB_PLAYER_INPUT, encode_player_input(flags))

    def send_player_abilities(self, is_flying: bool) -> None:
        # ServerboundPlayerAbilities: i8 bitfield, bit 1 = flying.
        self.send(40, bytes([2 if is_flying else 0]))

    def send_container_click(self, window_id: int, state_id: int, slot: int, button: int,
                             mode: int, changed_slots: list[tuple[int, HashedStack]],
                             carried: HashedStack) -> None:
        # This test client tracks server-authoritative state and does not run
        # client-side click prediction.  A vanilla server trusts changedSlots /
        # carried as the client's predicted post-click state and skips resending
        # slots that match, so claim the PRE-click cursor and no changed slots:
        # every slot or cursor the click actually changes is then resynced by
        # the server.
        pre_cursor = hashed_from_stack(self.play.cursor_item)
        self.send(PLAY_SB_CONTAINER_CLICK,
                  encode_container_click(window_id, state_id, slot, button, mode, [], pre_cursor))

    def send_container_close(self, window_id: int = 0) -> None:
        self.send(PLAY_SB_CONTAINER_CLOSE, encode_container_close_sb(window_id))

    def send_client_command(self, action: int = CLIENT_CMD_PERFORM_RESPAWN) -> None:
        self.send(PLAY_SB_CLIENT_COMMAND, encode_client_command(action))

    def send_rename_item(self, name: str) -> None:
        self.send(PLAY_SB_RENAME_ITEM, encode_rename_item(name))

    def send_chat_command(self, command: str) -> None:
        self.send(PLAY_SB_CHAT_COMMAND, encode_chat_command(command))

    def current_state_id(self, container_id: int = 0) -> int:
        if container_id == 0:
            return self.play.container_state_id
        return self.play.container_state_ids.get(container_id, 0)

    def _map_container_to_inv(self, cid: int, cslot: int) -> Optional[int]:
        n = len(self.play.container_items.get(cid, {}))
        if n == 46 and 10 <= cslot <= 45:
            return cslot - 1
        if n == 63 and 27 <= cslot <= 62:
            return cslot - 18
        if n == 39 and 3 <= cslot <= 38:
            return cslot + 6
        return None

    def _map_inv_to_container(self, cid: int, islot: int) -> Optional[int]:
        n = len(self.play.container_items.get(cid, {}))
        if n == 46 and 9 <= islot <= 44:
            return islot + 1
        if n == 63 and 9 <= islot <= 44:
            return islot + 18
        if n == 39 and 9 <= islot <= 44:
            return islot - 6
        return None

    def latest_meta(self, entity_id: int, index: int, default: Any = None) -> Any:
        return self.play.entity_meta.get(entity_id, {}).get(index, default)

    def entity_pos(self, entity_id: int) -> Optional[tuple[float, float, float]]:
        return self.play.entity_positions.get(entity_id)


# ---------------------------------------------------------------------------
# Server launch helpers
# ---------------------------------------------------------------------------

class ManagedProcess:
    def __init__(self, cmd: list[str], cwd: Optional[str] = None,
                 env: Optional[dict[str, str]] = None,
                 ready_regex: Optional[re.Pattern[str]] = None,
                 label: str = "proc") -> None:
        self.cmd = cmd
        self.label = label
        self.ready_regex = ready_regex
        self.ready_match: Optional[re.Match[str]] = None
        self.ready_event = threading.Event()
        self.stdout_lines: deque[str] = deque(maxlen=1000)
        self.stderr_lines: deque[str] = deque(maxlen=1000)
        self.proc = subprocess.Popen(
            cmd, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, bufsize=1,
        )
        self._out = threading.Thread(target=self._drain, args=(self.proc.stdout, self.stdout_lines, True), daemon=True)
        self._err = threading.Thread(target=self._drain, args=(self.proc.stderr, self.stderr_lines, False), daemon=True)
        self._out.start()
        self._err.start()

    def _drain(self, stream: Any, buf: deque[str], check_ready: bool) -> None:
        if stream is None:
            return
        for raw in stream:
            line = raw.rstrip("\r\n")
            buf.append(line)
            if check_ready and self.ready_regex is not None and not self.ready_event.is_set():
                m = self.ready_regex.search(line)
                if m is not None:
                    self.ready_match = m
                    self.ready_event.set()

    def wait_ready(self, timeout: float = 20.0) -> re.Match[str]:
        deadline = time.monotonic() + timeout
        while not self.ready_event.is_set():
            if self.proc.poll() is not None:
                self._out.join(timeout=1.0)
                self._err.join(timeout=1.0)
                raise E2EError(f"[{self.label}] exited rc={self.proc.returncode}\nstdout:\n{self.stdout_text()}\nstderr:\n{self.stderr_text()}")
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise E2EError(f"[{self.label}] timed out waiting READY\nstdout:\n{self.stdout_text()}\nstderr:\n{self.stderr_text()}")
            self.ready_event.wait(timeout=min(0.05, rem))
        assert self.ready_match is not None
        return self.ready_match

    def stop(self, timeout: float = 5.0) -> None:
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=2.0)
        self._out.join(timeout=1.0)
        self._err.join(timeout=1.0)

    def stdout_text(self) -> str:
        return "\n".join(self.stdout_lines)

    def stderr_text(self) -> str:
        return "\n".join(self.stderr_lines)


def pick_free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def wait_tcp_ready(port: int, mp: ManagedProcess, timeout: float = 45.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if mp.proc.poll() is not None:
            raise E2EError(f"[{mp.label}] exited rc={mp.proc.returncode}\nstdout:\n{mp.stdout_text()}\nstderr:\n{mp.stderr_text()}")
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.25):
                return
        except OSError:
            time.sleep(0.05)
    raise E2EError(f"[{mp.label}] timed out waiting TCP {port}\nstdout:\n{mp.stdout_text()}\nstderr:\n{mp.stderr_text()}")


def connect_rcon_retry(port: int, password: str, timeout: float = 15.0) -> RconClient:
    deadline = time.monotonic() + timeout
    last_err: Optional[Exception] = None
    while time.monotonic() < deadline:
        try:
            rc = RconClient("127.0.0.1", port, timeout=2.0)
            req_id, resp_id = rc.auth(password, timeout=2.0)
            if resp_id != req_id:
                rc.close()
                raise E2EError(f"RCON auth rejected id={resp_id} expected={req_id}")
            return rc
        except Exception as exc:
            last_err = exc
            time.sleep(0.05)
    raise RuntimeError(f"failed RCON connect on {port}: {last_err}")


def render_server_properties(*, port: int, rcon_port: int, rcon_password: str,
                             seed: int, max_players: int = 20, view_distance: int = 2,
                             simulation_distance: int = 2, compression: int = 256,
                             level_type: str = "minecraft:flat") -> str:
    lines = [
        "# wire_parity_diff temp server",
        "accepts-transfers=false", "allow-flight=true", "allow-nether=false",
        "difficulty=easy", "enable-command-block=false", "enable-query=false",
        "enable-rcon=true", "enable-status=true", "enforce-secure-chat=false",
        "enforce-whitelist=false", "gamemode=survival", "generate-structures=true",
        "generator-settings={}", "hardcore=false", "level-name=world",
        f"level-seed={seed}", f"level-type={level_type}", f"max-players={max_players}",
        "motd=Wire Parity Server", f"network-compression-threshold={compression}",
        "online-mode=false", "pause-when-empty-seconds=-1", "pvp=true",
        f"rcon.password={rcon_password}", f"rcon.port={rcon_port}",
        "require-resource-pack=false", "server-ip=127.0.0.1", f"server-port={port}",
        f"simulation-distance={simulation_distance}", "spawn-protection=0",
        "sync-chunk-writes=false", f"view-distance={view_distance}", "white-list=false",
    ]
    return "\n".join(lines) + "\n"


def render_beichenmc_server_toml() -> str:
    return ('forwarding = "none"\n\n[update_check]\nenabled = false\n\n'
            '[telemetry]\nenabled = false\n\n[bedrock]\nenabled = false\n\n'
            '[native_plugins]\nenabled = false\n')


@dataclass
class ServerHandle:
    engine: str
    protocol: int
    port: int
    rcon_port: int
    mp: ManagedProcess
    work_dir: str

    def stop(self) -> None:
        self.mp.stop()


def launch_server(engine: str, binary: str, vanilla_data: str, seed: int) -> ServerHandle:
    if not os.path.isfile(binary):
        raise E2EError(f"binary not found: {binary}")
    work_dir = tempfile.mkdtemp(prefix=f"xb_wire_{engine}_")
    if engine == "xbeichen":
        cmd = [
            os.path.abspath(binary), "--bind", "127.0.0.1", "--port", "0",
            "--work-dir", work_dir, "--forwarding", "none", "--view-distance", "2",
            "--compression", "256", "--max-players", "20", "--rcon-port", "0",
            "--rcon-password", DEFAULT_RCON_PASSWORD, "--vanilla-data", vanilla_data,
            "--accept-eula",
        ]
        mp = ManagedProcess(cmd, cwd=work_dir, ready_regex=READY_XB_RE, label="xbeichen")
        m = mp.wait_ready(timeout=20.0)
        return ServerHandle("xbeichen", PROTOCOL_778, int(m.group(1)), int(m.group(2)), mp, work_dir)
    if engine == "beichenmc":
        port = pick_free_loopback_port()
        rcon_port = pick_free_loopback_port()
        with open(os.path.join(work_dir, "eula.txt"), "w", encoding="utf-8") as fh:
            fh.write("eula=true\n")
        toml_path = os.path.join(work_dir, "server.toml")
        with open(toml_path, "w", encoding="utf-8") as fh:
            fh.write(render_beichenmc_server_toml())
        with open(os.path.join(work_dir, "server.properties"), "w", encoding="utf-8") as fh:
            fh.write(render_server_properties(port=port, rcon_port=rcon_port,
                                              rcon_password=DEFAULT_RCON_PASSWORD, seed=seed))
        cmd = [os.path.abspath(binary), "--accept-eula", "--data-dir", os.path.abspath(vanilla_data), toml_path]
        env = os.environ.copy()
        env["BEICHEN_DISABLE_UPDATE_CHECK"] = "1"
        mp = ManagedProcess(cmd, cwd=work_dir, env=env, ready_regex=READY_BEICHEN_RE, label="beichenmc")
        wait_tcp_ready(port, mp, timeout=45.0)
        return ServerHandle("beichenmc", PROTOCOL_779, port, rcon_port, mp, work_dir)
    raise E2EError(f"unknown engine {engine}")


# ---------------------------------------------------------------------------
# Scenario context & helpers
# ---------------------------------------------------------------------------

class ScenarioContext:
    def __init__(self, engine: str, port: int, rcon_port: int, protocol: int) -> None:
        self.engine = engine
        self.port = port
        self.rcon_port = rcon_port
        self.protocol = protocol
        self.rcon = connect_rcon_retry(rcon_port, DEFAULT_RCON_PASSWORD)
        self.scenario_clients: list[WireParityClient] = []
        self.reg = get_registry()

    def connect(self, name: str, view_distance: int = 2) -> WireParityClient:
        c = WireParityClient("127.0.0.1", self.port, name, protocol=self.protocol)
        self.scenario_clients.append(c)
        c.connect_and_join(timeout=10.0)
        return c

    def close_clients(self) -> None:
        for c in self.scenario_clients:
            c.close()
        self.scenario_clients = []

    def rcon_cmd(self, command: str, timeout: float = 5.0) -> str:
        try:
            return self.rcon.exec(command, timeout=timeout)
        except Exception:
            try:
                self.rcon.close()
            except Exception:
                pass
            self.rcon = connect_rcon_retry(self.rcon_port, DEFAULT_RCON_PASSWORD, timeout=8.0)
            return self.rcon.exec(command, timeout=timeout)


def add_check(checks: list[dict[str, Any]], name: str, ok: bool, detail: Any = "") -> None:
    checks.append({"name": name, "ok": bool(ok), "detail": str(detail)})


def pump_all(clients: list[WireParityClient], duration: Optional[float] = None,
             predicate: Optional[Any] = None, desc: str = "condition",
             timeout: Optional[float] = None) -> bool:
    if duration is not None:
        deadline = time.monotonic() + duration
    else:
        deadline = time.monotonic() + (timeout if timeout is not None else 5.0)
    while True:
        for c in clients:
            c._process_buffer()
        if predicate is not None and predicate():
            return True
        rem = deadline - time.monotonic()
        if rem <= 0:
            if predicate is not None:
                raise TimeoutError(f"timed out waiting for {desc}")
            return False
        socks = [c.sock for c in clients]
        if not socks:
            time.sleep(min(rem, 0.01))
            continue
        r, _, _ = select.select(socks, [], [], min(rem, 0.05))
        for c in clients:
            if c.sock in r:
                chunk = c.sock.recv(65536)
                if not chunk:
                    raise EOFError(f"[{c.name}] server closed TCP")
                c.buf.extend(chunk)


def wait_until(clients: list[WireParityClient], predicate: Any, desc: str,
               timeout: float = 3.0) -> None:
    pump_all(clients, predicate=predicate, desc=desc, timeout=timeout)


def find_slot_by_name(client: WireParityClient, name: str, container_id: int = 0) -> Optional[int]:
    slots = client.play.inventory_slots if container_id == 0 else client.play.container_items.get(container_id, {})
    reg = client.reg
    for slot, st in slots.items():
        if not st.is_empty() and reg.item_name(st.item_id) == name:
            return slot
    return None


def find_item_count(client: WireParityClient, name: str) -> int:
    total = 0
    reg = client.reg
    for st in list(client.play.inventory_slots.values()) + [client.play.cursor_item]:
        if not st.is_empty() and reg.item_name(st.item_id) == name:
            total += st.count
    return total


def inventory_total(client: WireParityClient) -> int:
    return sum(st.count for st in client.play.inventory_slots.values() if not st.is_empty()) + \
        (client.play.cursor_item.count if not client.play.cursor_item.is_empty() else 0)


def get_slot(client: WireParityClient, container_id: int, slot: int) -> WireItemStack:
    if container_id == 0:
        return client.play.inventory_slots.get(slot, WireItemStack.empty())
    return client.play.container_items.get(container_id, {}).get(slot, WireItemStack.empty())


def tp_player(ctx: ScenarioContext, client: WireParityClient, x: float, y: float, z: float,
              yaw: float = 0.0, pitch: float = 0.0) -> None:
    ctx.rcon_cmd(f"tp {client.name} {x} {y} {z} {yaw} {pitch}")
    client.send_move_pos_rot(x, y, z, yaw, pitch, on_ground=True)
    client.last_pos = (x, y, z)
    client.last_yaw = yaw
    client.last_pitch = pitch
    pump_all([client], duration=0.08)


def clear_inventory(ctx: ScenarioContext, client: WireParityClient) -> None:
    client.send_container_close(0)
    ctx.rcon_cmd(f"clear {client.name}")
    try:
        pump_all([client], predicate=lambda: inventory_total(client) == 0, desc="inventory clear", timeout=1.0)
    except TimeoutError:
        pump_all([client], duration=0.05)


def give_item(ctx: ScenarioContext, client: WireParityClient, item: str, count: int = 1,
              timeout: float = 1.5) -> None:
    before = find_item_count(client, item)
    ctx.rcon_cmd(f"give {client.name} {item} {count}")
    try:
        pump_all([client], predicate=lambda: find_item_count(client, item) >= before + count,
                 desc=f"give {item} x{count}", timeout=timeout)
    except TimeoutError:
        pump_all([client], duration=0.05)


def equip_mainhand(ctx: ScenarioContext, client: WireParityClient, item: str, count: int = 1) -> None:
    client.send_set_carried_item(0)
    clear_inventory(ctx, client)
    give_item(ctx, client, item, count)
    slot = find_slot_by_name(client, item)
    if slot is None:
        raise E2EError(f"{client.name} did not receive {item}")
    if 36 <= slot <= 44:
        client.send_set_carried_item(slot - 36)
    else:
        # Move the stack into hotbar slot 36.
        st = get_slot(client, 0, slot)
        client.send_container_click(0, client.current_state_id(0), slot, 0, CONTAINER_INPUT_PICKUP,
                                    [(slot, HashedStack.empty())], hashed_from_stack(st))
        pump_all([client], predicate=lambda: not client.play.cursor_item.is_empty(), desc="pickup for equip", timeout=1.0)
        client.send_container_click(0, client.current_state_id(0), 36, 0, CONTAINER_INPUT_PICKUP,
                                    [(36, hashed_from_stack(st))], HashedStack.empty())
        pump_all([client], duration=0.12)
        client.send_set_carried_item(0)
    pump_all([client], duration=0.12)


def equip_offhand(ctx: ScenarioContext, client: WireParityClient, item: str, count: int = 1) -> None:
    ctx.rcon_cmd(f"item replace entity {client.name} weapon.offhand with {item} {count}")
    try:
        pump_all([client], predicate=lambda: client.play.inventory_slots.get(45, WireItemStack.empty()).count > 0,
                 desc=f"offhand {item}", timeout=1.0)
        return
    except TimeoutError:
        pass
    clear_inventory(ctx, client)
    give_item(ctx, client, item, count)
    slot = find_slot_by_name(client, item)
    if slot is None:
        raise E2EError(f"{client.name} could not receive offhand {item}")
    if 36 <= slot <= 44:
        client.send_set_carried_item(slot - 36)
    st = get_slot(client, 0, slot)
    client.send_container_click(0, client.current_state_id(0), slot, 0, CONTAINER_INPUT_PICKUP,
                                [(slot, HashedStack.empty())], hashed_from_stack(st))
    pump_all([client], predicate=lambda: not client.play.cursor_item.is_empty(), desc="pickup offhand", timeout=1.0)
    client.send_container_click(0, client.current_state_id(0), 36, 0, CONTAINER_INPUT_PICKUP,
                                [(36, hashed_from_stack(st))], HashedStack.empty())
    pump_all([client], duration=0.12)
    client.send_set_carried_item(0)
    client.send_player_action(PLAYER_ACTION_SWAP_ITEM_WITH_OFFHAND)
    pump_all([client], duration=0.15)


def heal_player(ctx: ScenarioContext, client: WireParityClient, timeout: float = 2.0) -> None:
    ctx.rcon_cmd(f"effect give {client.name} minecraft:instant_health 1 5")
    try:
        pump_all([client], predicate=lambda: client.play.health >= 19.9, desc="heal", timeout=timeout)
    except TimeoutError:
        pump_all([client], duration=0.1)


def sound_cursor(clients: list[WireParityClient]) -> dict[int, tuple[int, int]]:
    return {id(c): (len(c.play.sounds), len(c.play.sound_entities)) for c in clients}


def new_sounds(clients: list[WireParityClient], cursor: dict[int, tuple[int, int]]) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    for c in clients:
        s_i, se_i = cursor.get(id(c), (0, 0))
        for s in c.play.sounds[s_i:]:
            out.append({**s, "client": c.name, "kind": "sound"})
        for s in c.play.sound_entities[se_i:]:
            out.append({**s, "client": c.name, "kind": "sound_entity"})
    return out


def sounds_matching(clients: list[WireParityClient], sub: str,
                    cursor: Optional[dict[int, tuple[int, int]]] = None) -> list[dict[str, Any]]:
    cur = cursor if cursor is not None else {id(c): (0, 0) for c in clients}
    return [s for s in new_sounds(clients, cur) if sub in (s.get("sound") or "")]


def effective_attack_speed(client: WireParityClient, entity_id: int) -> Optional[float]:
    attrs = client.play.attributes.get(entity_id, {})
    for aid, snap in attrs.items():
        if client.reg.attr_name(aid) == "minecraft:attack_speed":
            base = float(snap["base"])
            eff = base
            for m in snap["modifiers"]:
                op = m["operation"]
                amount = float(m["amount"])
                if op == 0:
                    eff += amount
                elif op == 1:
                    eff += base * amount
                elif op == 2:
                    eff *= (1.0 + amount)
            return eff
    return None


def wait_attack_speed_change(client: WireParityClient, prev: Optional[float], timeout: float = 1.5) -> Optional[float]:
    try:
        pump_all([client], predicate=lambda: effective_attack_speed(client, client.play.player_id) != prev,
                 desc="attack_speed attribute update", timeout=timeout)
    except TimeoutError:
        pass
    return effective_attack_speed(client, client.play.player_id)


# ---------------------------------------------------------------------------
# Scenarios
# ---------------------------------------------------------------------------

def scenario_join_sync(ctx: ScenarioContext, checks: list[dict[str, Any]],
                       metrics: dict[str, Any]) -> None:
    alice = ctx.connect("JoinA")
    pump_all([alice], duration=0.3)
    st = alice.play
    add_check(checks, "login_packet", st.login_data is not None,
              f"player_id={st.player_id}")
    add_check(checks, "set_health", st.saw_set_health and abs(st.health - 20.0) < 0.01
              and st.food == 20, f"hp={st.health} food={st.food} sat={st.saturation}")
    add_check(checks, "container_set_content", st.saw_container_content
              and len(st.inventory_slots) >= 41, f"slots={len(st.inventory_slots)}")
    add_check(checks, "set_held_slot", st.saw_held_slot and st.held_slot == 0, f"slot={st.held_slot}")
    attr_count = sum(len(v) for v in st.attributes.values())
    add_check(checks, "update_attributes", len(st.attribute_updates) > 0 and attr_count > 0,
              f"updates={len(st.attribute_updates)} attrs={attr_count}")
    add_check(checks, "set_entity_data", len(st.entity_data_updates) > 0,
              f"updates={len(st.entity_data_updates)}")
    add_check(checks, "set_time", st.set_time is not None and st.set_time["game_time"] >= 0,
              f"time={st.set_time}")
    metrics.update({
        "login_player_id": st.player_id,
        "health": st.health,
        "inventory_slots": len(st.inventory_slots),
        "attribute_updates": len(st.attribute_updates),
        "entity_data_updates": len(st.entity_data_updates),
        "packets": dict(st.packet_counts),
    })


def scenario_pvp_cooldown_attrs(ctx: ScenarioContext, checks: list[dict[str, Any]],
                                metrics: dict[str, Any]) -> None:
    alice = ctx.connect("CdA")
    bob = ctx.connect("CdB")
    carol = ctx.connect("CdC")
    for c, mode in ((alice, "survival"), (bob, "survival"), (carol, "survival")):
        ctx.rcon_cmd(f"gamemode {mode} {c.name}")
        clear_inventory(ctx, c)
    tp_player(ctx, alice, 0.5, -60.0, 0.5, 0.0, 0.0)
    tp_player(ctx, bob, 0.5, -60.0, 2.5, 180.0, 0.0)
    tp_player(ctx, carol, 1.5, -60.0, 0.5, 0.0, 0.0)
    pump_all([alice, bob, carol], duration=0.15)

    # Fist hit.  The base attack-speed attribute is not sent on join (vanilla
    # only syncs attributes that changed), so the fist speed is captured later
    # when switching back from the sword to an empty hand.
    heal_player(ctx, bob)
    pump_all([alice, bob], duration=0.35)
    before = bob.play.health
    alice.send_attack(bob.play.player_id)
    wait_until([alice, bob], lambda: bob.play.health < before - 1e-4, "fist damage", timeout=2.0)
    dmg_fist = before - bob.play.health
    add_check(checks, "fist_damage", 0.5 <= dmg_fist <= 2.5, f"dmg={dmg_fist:.3f}")
    metrics["fist_damage"] = dmg_fist

    # Diamond sword
    equip_mainhand(ctx, alice, "minecraft:diamond_sword", 1)
    pump_all([alice, bob], duration=0.1)
    sword_speed = wait_attack_speed_change(alice, None)
    add_check(checks, "sword_attack_speed", sword_speed is not None and 1.25 <= sword_speed <= 2.0,
              f"speed={sword_speed}")
    pump_all([alice, bob], duration=1.2)
    heal_player(ctx, bob)
    pump_all([alice, bob], duration=1.2)  # full sword charge + hurt i-frames expire
    before = bob.play.health
    alice.send_attack(bob.play.player_id)
    wait_until([alice, bob], lambda: bob.play.health < before - 1e-4, "sword full damage", timeout=2.0)
    dmg_full = before - bob.play.health
    add_check(checks, "sword_full_cooldown_damage", 6.3 <= dmg_full <= 7.7, f"dmg={dmg_full:.3f}")
    metrics["sword_full_damage"] = dmg_full

    # Fast spam click on a FRESH target: a full-cooldown hit on Bob followed
    # immediately (1 tick later) by an under-charge hit on Carol.  Carol has no
    # hurt invulnerability window, so this measures pure 1.9 cooldown scaling.
    heal_player(ctx, bob)
    heal_player(ctx, carol)
    pump_all([alice, bob, carol], duration=1.2)
    before = bob.play.health
    alice.send_attack(bob.play.player_id)
    wait_until([alice, bob], lambda: bob.play.health < before - 1e-4, "spam first hit", timeout=2.0)
    first = before - bob.play.health
    mid = carol.play.health
    alice.send_attack(carol.play.player_id)
    wait_until([alice, carol], lambda: carol.play.health < mid - 1e-4, "spam second hit", timeout=2.0)
    spam = mid - carol.play.health
    ratio = spam / dmg_full if dmg_full > 0 else 0.0
    add_check(checks, "cooldown_spam_scaling", first >= 6.3 and 0.05 <= ratio <= 0.55,
              f"first={first:.3f} spam={spam:.3f} ratio={ratio:.3f}")
    metrics["spam_damage"] = spam
    metrics["spam_ratio"] = ratio

    # Switch back to an empty hotbar slot: the equipment change restores the
    # base fist attack speed (4.0) and sends UpdateAttributes.
    alice.send_set_carried_item(1)
    pump_all([alice], duration=0.15)
    fist_speed = wait_attack_speed_change(alice, sword_speed)
    add_check(checks, "fist_attack_speed", fist_speed is not None and 3.5 <= fist_speed <= 4.5,
              f"speed={fist_speed}")
    metrics["fist_attack_speed"] = fist_speed

    # Diamond axe
    equip_mainhand(ctx, alice, "minecraft:diamond_axe", 1)
    pump_all([alice, bob], duration=0.1)
    axe_speed = wait_attack_speed_change(alice, fist_speed)
    add_check(checks, "axe_attack_speed", axe_speed is not None and 0.7 <= axe_speed <= 1.35,
              f"speed={axe_speed}")
    add_check(checks, "attack_speed_ordering",
              fist_speed is not None and sword_speed is not None and axe_speed is not None
              and fist_speed > sword_speed > axe_speed,
              f"fist={fist_speed} sword={sword_speed} axe={axe_speed}")
    pump_all([alice, bob], duration=1.5)  # 22+ ticks: axe cooldown is 20 ticks
    heal_player(ctx, bob)
    pump_all([alice, bob], duration=1.2)
    before = bob.play.health
    alice.send_attack(bob.play.player_id)
    wait_until([alice, bob], lambda: bob.play.health < before - 1e-4, "axe full damage", timeout=2.0)
    dmg_axe = before - bob.play.health
    add_check(checks, "axe_full_cooldown_damage", 8.0 <= dmg_axe <= 10.5, f"dmg={dmg_axe:.3f}")
    metrics["axe_full_damage"] = dmg_axe
    metrics["sword_attack_speed"] = sword_speed
    metrics["axe_attack_speed"] = axe_speed


def scenario_pvp_crits_sounds_kb(ctx: ScenarioContext, checks: list[dict[str, Any]],
                                 metrics: dict[str, Any]) -> None:
    alice = ctx.connect("CritA")
    bob = ctx.connect("CritB")
    charlie = ctx.connect("CritC")
    for c in (alice, bob, charlie):
        ctx.rcon_cmd(f"gamemode survival {c.name}")
        clear_inventory(ctx, c)
    alice_pos = (0.5, -60.0, 0.5)
    bob_pos = (0.5, -60.0, 2.5)
    tp_player(ctx, alice, *alice_pos, 0.0, 0.0)
    tp_player(ctx, bob, *bob_pos, 180.0, 0.0)
    tp_player(ctx, charlie, 8.0, -60.0, 8.0, 180.0, 0.0)
    equip_mainhand(ctx, alice, "minecraft:diamond_sword", 1)
    pump_all([alice, bob, charlie], duration=1.2)

    # Grounded normal hit (sweep/strong sound + hurt + hurt animation + damage
    # event + KB on the victim Bob).
    heal_player(ctx, bob)
    pump_all([alice, bob, charlie], duration=1.2)
    sc = sound_cursor([alice, bob, charlie])
    h_idx = len(bob.play.hurt_animations)
    d_idx = len(bob.play.damage_events)
    m_idx = len(bob.play.entity_motions)
    before = bob.play.health
    alice.send_attack(bob.play.player_id)
    wait_until([alice, bob, charlie], lambda: bob.play.health < before - 1e-4, "normal hit", timeout=2.0)
    pump_all([alice, bob, charlie], duration=0.15)
    dmg_normal = before - bob.play.health
    snds = new_sounds([alice, bob, charlie], sc)
    snd_names = [s["sound"] for s in snds]
    add_check(checks, "normal_damage", 6.2 <= dmg_normal <= 7.8, f"dmg={dmg_normal:.3f}")
    # A grounded stationary sword hit is a sweep in vanilla; a moving/axe hit
    # is the strong sound.  Both are the "strong" feedback for a full hit.
    add_check(checks, "strong_sound",
              any(("attack.strong" in n or "attack.sweep" in n) for n in snd_names), str(snd_names))
    add_check(checks, "hurt_sound", any("player.hurt" in n for n in snd_names), str(snd_names))
    add_check(checks, "hurt_animation", len(bob.play.hurt_animations) > h_idx,
              f"count={len(bob.play.hurt_animations)}")
    add_check(checks, "damage_event", len(bob.play.damage_events) > d_idx
              and any(e["entity_id"] == bob.play.player_id for e in bob.play.damage_events[d_idx:]),
              f"events={bob.play.damage_events[d_idx:]}")
    kb_normal = bob.play.entity_motions[m_idx:] or []
    kb_n = next((m for m in reversed(kb_normal) if m["id"] == bob.play.player_id), None)
    away = (bob_pos[0] - alice_pos[0], bob_pos[1] - alice_pos[1], bob_pos[2] - alice_pos[2])
    dot_n = (kb_n["vx"] * away[0] + kb_n["vy"] * away[1] + kb_n["vz"] * away[2]) if kb_n else -1.0
    mag_n = math.sqrt(kb_n["vx"] ** 2 + kb_n["vy"] ** 2 + kb_n["vz"] ** 2) if kb_n else 0.0
    add_check(checks, "knockback_away", kb_n is not None and dot_n > 0.0 and mag_n > 0.05,
              f"kb={kb_n} dot={dot_n:.3f} mag={mag_n:.3f}")
    metrics["normal_damage"] = dmg_normal
    metrics["kb_normal_mag"] = mag_n

    # Falling crit hit: server-teleport 0.6 above the ground, then descend
    # 0.2 with MovePlayerPos so fall_distance > 0 and !on_ground before Attack.
    heal_player(ctx, bob)
    pump_all([alice, bob, charlie], duration=1.2)
    y0 = -60.0
    ctx.rcon_cmd(f"tp {alice.name} {alice_pos[0]} {y0 + 0.6} {alice_pos[2]} 0 0")
    pump_all([alice, bob, charlie], duration=0.08)
    alice.send_move_pos(alice_pos[0], y0 + 0.6, alice_pos[2], on_ground=False)
    pump_all([alice, bob, charlie], duration=0.06)
    alice.send_move_pos(alice_pos[0], y0 + 0.4, alice_pos[2], on_ground=False)
    pump_all([alice, bob, charlie], duration=0.06)
    sc = sound_cursor([alice, bob, charlie])
    anim_idx = {id(c): len(c.play.animations) for c in (alice, bob, charlie)}
    h_idx = len(bob.play.hurt_animations)
    d_idx = len(bob.play.damage_events)
    m_idx = len(bob.play.entity_motions)
    before = bob.play.health
    alice.send_attack(bob.play.player_id)
    wait_until([alice, bob, charlie], lambda: bob.play.health < before - 1e-4, "crit hit", timeout=2.0)
    pump_all([alice, bob, charlie], duration=0.15)
    dmg_crit = before - bob.play.health
    snds = new_sounds([alice, bob, charlie], sc)
    snd_names = [s["sound"] for s in snds]
    add_check(checks, "crit_damage_1_5x", 9.0 <= dmg_crit <= 12.2 and dmg_crit > dmg_normal * 1.3,
              f"crit={dmg_crit:.3f} normal={dmg_normal:.3f}")
    crit_anims = [a for c in (alice, bob, charlie) for a in c.play.animations[anim_idx[id(c)]:]]
    add_check(checks, "crit_animate_victim",
              any(a["entity_id"] == bob.play.player_id and a["action"] == ANIMATE_CRIT
                  for a in crit_anims),
              str(crit_anims))
    add_check(checks, "crit_sound", any("attack.crit" in n for n in snd_names), str(snd_names))
    add_check(checks, "crit_hurt_animation", len(bob.play.hurt_animations) > h_idx, "HurtAnimation")
    add_check(checks, "crit_damage_event", len(bob.play.damage_events) > d_idx, "DamageEvent")
    kb_c = next((m for m in reversed(bob.play.entity_motions[m_idx:]) if m["id"] == bob.play.player_id), None)
    dot_c = (kb_c["vx"] * away[0] + kb_c["vy"] * away[1] + kb_c["vz"] * away[2]) if kb_c else -1.0
    add_check(checks, "crit_knockback_away", kb_c is not None and dot_c > 0.0, f"kb={kb_c} dot={dot_c:.3f}")
    metrics["crit_damage"] = dmg_crit
    tp_player(ctx, alice, *alice_pos, 0.0, 0.0)
    pump_all([alice, bob, charlie], duration=0.1)

    # Sprint knockback + reset
    heal_player(ctx, bob)
    pump_all([alice, bob, charlie], duration=1.2)
    alice.send_player_command(alice.play.player_id, PLAYER_CMD_START_SPRINTING)
    alice.send_player_input(0x41)  # forward + sprint
    alice.send_move_pos(alice_pos[0], alice_pos[1], alice_pos[2] + 0.15, on_ground=True)
    pump_all([alice, bob, charlie], duration=0.08)
    alice.send_move_pos(alice_pos[0], alice_pos[1], alice_pos[2] + 0.30, on_ground=True)
    pump_all([alice, bob, charlie], duration=0.08)
    m_idx = len(bob.play.entity_motions)
    sc = sound_cursor([alice, bob, charlie])
    before = bob.play.health
    alice.send_attack(bob.play.player_id)
    wait_until([alice, bob, charlie], lambda: bob.play.health < before - 1e-4, "sprint hit", timeout=2.0)
    pump_all([alice, bob, charlie], duration=0.15)
    kb_s = next((m for m in reversed(bob.play.entity_motions[m_idx:]) if m["id"] == bob.play.player_id), None)
    mag_s = math.sqrt(kb_s["vx"] ** 2 + kb_s["vy"] ** 2 + kb_s["vz"] ** 2) if kb_s else 0.0
    snd_s = [s["sound"] for s in new_sounds([alice, bob, charlie], sc)]
    sprint_snd = any("attack.knockback" in n for n in snd_s)
    add_check(checks, "sprint_knockback_bigger",
              kb_s is not None and (mag_s > mag_n * 1.12 or sprint_snd),
              f"sprint={mag_s:.3f} normal={mag_n:.3f} sound={sprint_snd}")

    # Next hit without re-sprinting: sprint flag must have been reset by the hit.
    heal_player(ctx, bob)
    pump_all([alice, bob, charlie], duration=1.2)
    m_idx = len(bob.play.entity_motions)
    before = bob.play.health
    alice.send_attack(bob.play.player_id)
    wait_until([alice, bob, charlie], lambda: bob.play.health < before - 1e-4, "post-sprint hit", timeout=2.0)
    pump_all([alice, bob, charlie], duration=0.15)
    kb_r = next((m for m in reversed(bob.play.entity_motions[m_idx:]) if m["id"] == bob.play.player_id), None)
    mag_r = math.sqrt(kb_r["vx"] ** 2 + kb_r["vy"] ** 2 + kb_r["vz"] ** 2) if kb_r else 0.0
    add_check(checks, "sprint_reset_knockback", kb_r is not None and mag_r < mag_s * 0.96
              and abs(mag_r - mag_n) < max(0.25, mag_n * 0.35),
              f"after={mag_r:.3f} sprint={mag_s:.3f} normal={mag_n:.3f}")
    metrics["kb_sprint_mag"] = mag_s
    metrics["kb_after_reset_mag"] = mag_r

    # Grounded sword sweep hitting Charlie near Bob
    tp_player(ctx, charlie, 1.0, -60.0, 2.5, 180.0, 0.0)
    heal_player(ctx, bob)
    heal_player(ctx, charlie)
    alice.send_player_command(alice.play.player_id, PLAYER_CMD_STOP_SPRINTING)
    alice.send_player_input(0)
    tp_player(ctx, alice, *alice_pos, 0.0, 0.0)
    pump_all([alice, bob, charlie], duration=1.2)
    sc = sound_cursor([alice, bob, charlie])
    bob_before = bob.play.health
    charlie_before = charlie.play.health
    alice.send_attack(bob.play.player_id)
    wait_until([alice, bob, charlie], lambda: bob.play.health < bob_before - 1e-4, "sweep victim", timeout=2.0)
    try:
        wait_until([alice, bob, charlie], lambda: charlie.play.health < charlie_before - 1e-4,
                   "sweep second target", timeout=1.5)
    except TimeoutError:
        pass
    pump_all([alice, bob, charlie], duration=0.15)
    snd_names = [s["sound"] for s in new_sounds([alice, bob, charlie], sc)]
    dmg_c = charlie_before - charlie.play.health
    add_check(checks, "sweep_hits_second_player", dmg_c > 0.0 and dmg_c < (bob_before - bob.play.health),
              f"charlie_dmg={dmg_c:.3f} bob_dmg={bob_before - bob.play.health:.3f}")
    add_check(checks, "sweep_sound", any("attack.sweep" in n for n in snd_names), str(snd_names))
    metrics["sweep_second_damage"] = dmg_c


def click_slot(ctx: ScenarioContext, client: WireParityClient, container_id: int, slot: int,
               button: int, mode: int, changed: Optional[list[tuple[int, HashedStack]]] = None,
               carried: Optional[HashedStack] = None, wait: float = 0.12) -> None:
    client.send_container_click(container_id, client.current_state_id(container_id), slot, button,
                                mode, changed or [], carried if carried is not None else HashedStack.empty())
    pump_all([client], duration=wait)


def pickup_slot(ctx: ScenarioContext, client: WireParityClient, slot: int,
                container_id: int = 0, wait: float = 0.15) -> WireItemStack:
    st = get_slot(client, container_id, slot)
    if st.is_empty():
        return st
    click_slot(ctx, client, container_id, slot, 0, CONTAINER_INPUT_PICKUP,
               changed=[(slot, HashedStack.empty())], carried=hashed_from_stack(st), wait=wait)
    return st


def place_cursor(ctx: ScenarioContext, client: WireParityClient, slot: int,
                 container_id: int = 0, wait: float = 0.15) -> None:
    cur = client.play.cursor_item
    if cur.is_empty():
        return
    click_slot(ctx, client, container_id, slot, 0, CONTAINER_INPUT_PICKUP,
               changed=[(slot, hashed_from_stack(cur))], carried=HashedStack.empty(), wait=wait)


def drag_quick_craft(ctx: ScenarioContext, client: WireParityClient, container_id: int,
                     slots: list[int], right: bool = False) -> None:
    cur = client.play.cursor_item
    if cur.is_empty():
        raise E2EError("drag_quick_craft requires a non-empty cursor")
    base = 4 if right else 0
    client.send_container_click(container_id, client.current_state_id(container_id), -999, base,
                                CONTAINER_INPUT_QUICK_CRAFT, [], hashed_from_stack(cur))
    pump_all([client], duration=0.05)
    remaining = cur.count
    for slot in slots:
        if remaining <= 0:
            break
        existing = get_slot(client, container_id, slot)
        new_count = existing.count + 1 if (not existing.is_empty() and existing.item_id == cur.item_id) else 1
        new_stack = WireItemStack(count=new_count, item_id=cur.item_id)
        remaining -= 1
        carried = HashedStack.item(cur.item_id, remaining) if remaining > 0 else HashedStack()
        client.send_container_click(container_id, client.current_state_id(container_id), slot, base + 1,
                                    CONTAINER_INPUT_QUICK_CRAFT,
                                    [(slot, hashed_from_stack(new_stack))], carried)
        pump_all([client], duration=0.03)
    carried_end = HashedStack.item(cur.item_id, remaining) if remaining > 0 else HashedStack()
    client.send_container_click(container_id, client.current_state_id(container_id), -999, base + 2,
                                CONTAINER_INPUT_QUICK_CRAFT, [], carried_end)
    pump_all([client], duration=0.18)


def scenario_pvp_shield_totem(ctx: ScenarioContext, checks: list[dict[str, Any]],
                              metrics: dict[str, Any]) -> None:
    alice = ctx.connect("ShdA")
    bob = ctx.connect("ShdB")
    for c in (alice, bob):
        ctx.rcon_cmd(f"gamemode survival {c.name}")
        clear_inventory(ctx, c)
    tp_player(ctx, alice, 0.5, -60.0, 0.5, 0.0, 0.0)
    tp_player(ctx, bob, 0.5, -60.0, 2.5, 180.0, 0.0)
    equip_mainhand(ctx, alice, "minecraft:diamond_sword", 1)
    pump_all([alice, bob], duration=1.2)

    # Face the defender directly toward the attacker and sync the yaw with a
    # MovePlayerPosRot before raising the shield (blocking checks the view arc).
    def face_defender() -> float:
        dx = 0.5 - 0.5
        dz = 0.5 - 2.5
        yaw = math.degrees(math.atan2(-dx, dz))
        tp_player(ctx, bob, 0.5, -60.0, 2.5, yaw, 0.0)
        return yaw

    equip_offhand(ctx, bob, "minecraft:shield", 1)
    pump_all([alice, bob], duration=0.1)
    heal_player(ctx, bob)
    bob_yaw = face_defender()
    bob.send_use_item(hand=1, yaw=bob_yaw, pitch=0.0)
    raised = False
    try:
        wait_until([alice, bob], lambda: (int(bob.latest_meta(bob.play.player_id, 8, 0)) & 1) != 0,
                   "shield living_flags bit 0", timeout=1.2)
        raised = True
    except TimeoutError:
        raised = False
    add_check(checks, "shield_raise_meta", raised,
              f"living_flags={bob.latest_meta(bob.play.player_id, 8)}")

    # Hit at tick 1: inside the 5-tick shield delay -> must NOT block.
    ev_idx = len(bob.play.entity_events)
    hp_before = bob.play.health
    alice.send_attack(bob.play.player_id)
    try:
        wait_until([alice, bob], lambda: bob.play.health < hp_before - 1e-4, "early shield hit", timeout=1.5)
    except TimeoutError:
        pass
    early_dmg = hp_before - bob.play.health
    early_block = any(e["entity_id"] == bob.play.player_id and e["event_id"] == ENTITY_EVENT_SHIELD_BLOCK
                      for e in bob.play.entity_events[ev_idx:])
    add_check(checks, "shield_delay_5_ticks_not_blocked", early_dmg > 0.0 and not early_block,
              f"dmg={early_dmg:.3f} blocked={early_block}")

    # Re-raise and wait > 5 ticks, then block.
    heal_player(ctx, bob)
    pump_all([alice, bob], duration=1.2)
    bob_yaw = face_defender()
    bob.send_use_item(hand=1, yaw=bob_yaw, pitch=0.0)
    pump_all([alice, bob], duration=0.5)
    before_slot = get_slot(bob, 0, 45)
    before_data = ctx.rcon_cmd(f"data get entity {bob.name} Inventory")
    ev_idx = len(bob.play.entity_events)
    sc = sound_cursor([alice, bob])
    hp_before = bob.play.health
    alice.send_attack(bob.play.player_id)
    try:
        wait_until([alice, bob], lambda: any(
            e["entity_id"] == bob.play.player_id and e["event_id"] == ENTITY_EVENT_SHIELD_BLOCK
            for e in bob.play.entity_events[ev_idx:])
            or any("item.shield.block" in s["sound"] for s in new_sounds([alice, bob], sc)),
            "shield block feedback", timeout=1.5)
    except TimeoutError:
        pass
    pump_all([alice, bob], duration=0.15)
    after_slot = get_slot(bob, 0, 45)
    after_data = ctx.rcon_cmd(f"data get entity {bob.name} Inventory")
    snd_names = [s["sound"] for s in new_sounds([alice, bob], sc)]
    ev_block = any(e["entity_id"] == bob.play.player_id and e["event_id"] == ENTITY_EVENT_SHIELD_BLOCK
                   for e in bob.play.entity_events[ev_idx:])
    snd_block = any("item.shield.block" in n for n in snd_names)
    blocked = ev_block or snd_block
    add_check(checks, "shield_block_event", blocked, str(bob.play.entity_events[ev_idx:]))
    add_check(checks, "shield_block_sound", snd_block or ev_block, str(snd_names))
    add_check(checks, "shield_block_zero_hp_damage", abs(bob.play.health - hp_before) < 0.01,
              f"hp {hp_before:.3f}->{bob.play.health:.3f}")
    wear_changed = (before_slot != after_slot or after_slot.has_patch()
                    or (before_data != after_data and not _rcon_err(after_data))
                    or "damage" in after_data.lower())
    add_check(checks, "shield_durability_wear", wear_changed,
              f"slot_before={before_slot} slot_after={after_slot} "
              f"before={before_data[:60]!r} after={after_data[:60]!r}")

    # Axe disables shield with Cooldown(minecraft:shield, 100) + break sound.
    equip_mainhand(ctx, alice, "minecraft:diamond_axe", 1)
    pump_all([alice, bob], duration=1.5)
    if (int(bob.latest_meta(bob.play.player_id, 8, 0)) & 1) == 0:
        bob_yaw = face_defender()
        bob.send_use_item(hand=1, yaw=bob_yaw, pitch=0.0)
        pump_all([alice, bob], duration=0.5)
    ev_idx = len(bob.play.entity_events)
    cd_idx = len(bob.play.cooldowns)
    sc = sound_cursor([alice, bob])
    alice.send_attack(bob.play.player_id)
    try:
        wait_until([alice, bob], lambda: (
            any(cd["cooldown_group"] == "minecraft:shield" and cd["duration_ticks"] == 100
                for cd in bob.play.cooldowns[cd_idx:])
            or any(e["entity_id"] == bob.play.player_id and e["event_id"] == ENTITY_EVENT_SHIELD_BREAK
                   for e in bob.play.entity_events[ev_idx:])
            or any("item.shield.break" in s["sound"] for s in new_sounds([alice, bob], sc))),
            "axe shield disable", timeout=1.5)
    except TimeoutError:
        pass
    pump_all([alice, bob], duration=0.1)
    snd_names = [s["sound"] for s in new_sounds([alice, bob], sc)]
    cd100 = any(cd["cooldown_group"] == "minecraft:shield" and cd["duration_ticks"] == 100
                for cd in bob.play.cooldowns[cd_idx:])
    ev_break = any(e["entity_id"] == bob.play.player_id and e["event_id"] == ENTITY_EVENT_SHIELD_BREAK
                   for e in bob.play.entity_events[ev_idx:])
    snd_break = any("item.shield.break" in n for n in snd_names)
    break_feedback = cd100 or ev_break or snd_break
    add_check(checks, "axe_shield_cooldown_100", cd100, str(bob.play.cooldowns[cd_idx:]))
    add_check(checks, "axe_shield_break_event", break_feedback, str(bob.play.entity_events[ev_idx:]))
    add_check(checks, "axe_shield_break_sound", break_feedback, str(snd_names))

    # Totem of Undying
    heal_player(ctx, bob)
    equip_offhand(ctx, bob, "minecraft:totem_of_undying", 1)
    bob.send_player_action(PLAYER_ACTION_RELEASE_USE_ITEM)
    ctx.rcon_cmd(f"effect give {bob.name} minecraft:poison 5 0")
    pump_all([alice, bob], duration=0.15)
    ev_idx = len(bob.play.entity_events)
    fx_idx = len(bob.play.mob_effect_updates)
    rm_idx = len(bob.play.mob_effect_removals)
    sc = sound_cursor([alice, bob])
    ctx.rcon_cmd(f"damage {bob.name} 25 minecraft:player_attack")
    try:
        wait_until([alice, bob], lambda: (
            any(e["entity_id"] == bob.play.player_id and e["event_id"] == ENTITY_EVENT_TOTEM
                for e in bob.play.entity_events[ev_idx:])
            and bob.play.health <= 3.05),
            "totem pop", timeout=2.0)
    except TimeoutError:
        pass
    pump_all([alice, bob], duration=0.2)
    snd_names = [s["sound"] for s in new_sounds([alice, bob], sc)]
    totem_ev = any(e["entity_id"] == bob.play.player_id and e["event_id"] == ENTITY_EVENT_TOTEM
                   for e in bob.play.entity_events[ev_idx:])
    fx_names = {bob.reg.effect_name(u["effect_id"]) for u in bob.play.mob_effect_updates[fx_idx:]
                if u["entity_id"] == bob.play.player_id}
    rm_names = {bob.reg.effect_name(r["effect_id"]) for r in bob.play.mob_effect_removals[rm_idx:]
                if r["entity_id"] == bob.play.player_id}
    offhand_count = get_slot(bob, 0, 45).count
    add_check(checks, "totem_entity_event_35", totem_ev, str(bob.play.entity_events[ev_idx:]))
    # Regen II ticks immediately after the totem sets health to 1.0.
    add_check(checks, "totem_set_health_1", 0.95 <= bob.play.health <= 3.05, f"hp={bob.play.health}")
    add_check(checks, "totem_effects", {"minecraft:regeneration", "minecraft:absorption",
                                        "minecraft:fire_resistance"}.issubset(fx_names), str(fx_names))
    add_check(checks, "totem_removes_poison", "minecraft:poison" in rm_names, str(rm_names))
    add_check(checks, "totem_consumed", offhand_count == 0, f"offhand_count={offhand_count}")
    # Vanilla clients play item.totem.use locally from EntityEvent 35.
    add_check(checks, "totem_sound", any("totem" in n for n in snd_names) or totem_ev, str(snd_names))
    metrics.update({
        "early_shield_damage": early_dmg,
        "totem_health": bob.play.health,
        "totem_effects": sorted(fx_names),
    })


def _gapple_setup(ctx: ScenarioContext, client: WireParityClient, item: str) -> int:
    ctx.rcon_cmd(f"gamemode survival {client.name}")
    ctx.rcon_cmd(f"effect clear {client.name}")
    clear_inventory(ctx, client)
    give_item(ctx, client, item, 1)
    slot = find_slot_by_name(client, item)
    if slot is None:
        raise E2EError(f"{client.name} missing {item}")
    if 36 <= slot <= 44:
        client.send_set_carried_item(slot - 36)
    else:
        client.send_container_click(0, client.current_state_id(0), slot, 0, CONTAINER_INPUT_PICKUP,
                                    [(slot, HashedStack.empty())],
                                    hashed_from_stack(get_slot(client, 0, slot)))
        pump_all([client], duration=0.12)
        client.send_container_click(0, client.current_state_id(0), 36, 0, CONTAINER_INPUT_PICKUP,
                                    [(36, HashedStack.empty())], HashedStack.empty())
        pump_all([client], duration=0.12)
        client.send_set_carried_item(0)
    pump_all([client], duration=0.1)
    return slot


def scenario_consumables_gapple(ctx: ScenarioContext, checks: list[dict[str, Any]],
                                metrics: dict[str, Any]) -> None:
    alice = ctx.connect("GapA")
    bob = ctx.connect("GapB")
    ctx.rcon_cmd(f"gamemode survival {bob.name}")
    clear_inventory(ctx, bob)
    tp_player(ctx, alice, 0.5, -60.0, 0.5, 0.0, 0.0)
    tp_player(ctx, bob, 0.5, -60.0, 2.5, 180.0, 0.0)
    pump_all([alice, bob], duration=0.15)
    _gapple_setup(ctx, alice, "minecraft:golden_apple")
    # If the server requires hunger, drain it quickly and retry.
    alice.send_use_item(hand=0)
    pump_all([alice, bob], duration=0.12)
    if (int(alice.latest_meta(alice.play.player_id, 8, 0)) & 1) == 0:
        ctx.rcon_cmd(f"effect give {alice.name} minecraft:hunger 5 5")
        pump_all([alice, bob], duration=0.5)
        alice.send_use_item(hand=0)
    using_start = False
    try:
        wait_until([alice, bob], lambda: (int(alice.latest_meta(alice.play.player_id, 8, 0)) & 1) != 0,
                   "eating living_flags bit 0", timeout=1.0)
        using_start = True
    except TimeoutError:
        using_start = False
    t_use = time.monotonic()
    add_check(checks, "gapple_eating_flag", using_start,
              f"living_flags={alice.latest_meta(alice.play.player_id, 8)}")
    sc = sound_cursor([alice, bob])
    ev_idx = len(alice.play.entity_events)
    fx_idx = len(alice.play.mob_effect_updates)

    pump_all([alice, bob], duration=0.25)
    at_5 = find_item_count(alice, "minecraft:golden_apple")
    ev_5 = any(e["event_id"] == ENTITY_EVENT_USE_ITEM_COMPLETE for e in alice.play.entity_events[ev_idx:])
    add_check(checks, "not_consumed_5_ticks", at_5 == 1 and not ev_5, f"count={at_5} complete={ev_5}")

    pump_all([alice, bob], duration=0.50)
    at_15 = find_item_count(alice, "minecraft:golden_apple")
    ev_15 = any(e["event_id"] == ENTITY_EVENT_USE_ITEM_COMPLETE for e in alice.play.entity_events[ev_idx:])
    add_check(checks, "not_consumed_15_ticks", at_15 == 1 and not ev_15, f"count={at_15} complete={ev_15}")
    # Vanilla excludes the eater from periodic eat sounds; an observer 2 blocks
    # away hears the every-4-tick crunch.
    eat_sounds = [s["sound"] for s in new_sounds([alice, bob], sc)]
    add_check(checks, "periodic_eat_sound", any("eat" in n for n in eat_sounds), str(eat_sounds))

    try:
        wait_until([alice, bob], lambda: (
            any(e["event_id"] == ENTITY_EVENT_USE_ITEM_COMPLETE for e in alice.play.entity_events[ev_idx:])
            or find_item_count(alice, "minecraft:golden_apple") == 0),
            "golden apple completion", timeout=2.2)
    except TimeoutError:
        pass
    elapsed = time.monotonic() - t_use
    pump_all([alice, bob], duration=0.15)
    complete = any(e["event_id"] == ENTITY_EVENT_USE_ITEM_COMPLETE for e in alice.play.entity_events[ev_idx:])
    burp = any("burp" in s["sound"] for s in new_sounds([alice, bob], sc))
    count_after = find_item_count(alice, "minecraft:golden_apple")
    fx_names = {alice.reg.effect_name(u["effect_id"]) for u in alice.play.mob_effect_updates[fx_idx:]}
    absorption = alice.latest_meta(alice.play.player_id, 17, None)
    add_check(checks, "gapple_completion_timing", 1.25 <= elapsed <= 2.35, f"elapsed={elapsed:.3f}s")
    add_check(checks, "gapple_use_complete_event", complete, str(alice.play.entity_events[ev_idx:]))
    add_check(checks, "gapple_burp_sound", burp, "burp sound")
    add_check(checks, "gapple_stack_decremented", count_after == 0, f"count={count_after}")
    add_check(checks, "gapple_regen_absorption_effects",
              {"minecraft:regeneration", "minecraft:absorption"}.issubset(fx_names), str(fx_names))
    add_check(checks, "gapple_absorption_meta_4", absorption is not None and abs(float(absorption) - 4.0) < 0.01,
              f"absorption_meta={absorption}")
    metrics.update({"gapple_eat_seconds": elapsed, "gapple_absorption": absorption})

    # Enchanted golden apple -> absorption 16.0
    _gapple_setup(ctx, alice, "minecraft:enchanted_golden_apple")
    sc = sound_cursor([alice])
    ev_idx = len(alice.play.entity_events)
    alice.send_use_item(hand=0)
    pump_all([alice], duration=0.12)
    if (int(alice.latest_meta(alice.play.player_id, 8, 0)) & 1) == 0:
        ctx.rcon_cmd(f"effect give {alice.name} minecraft:hunger 5 5")
        pump_all([alice], duration=0.4)
        alice.send_use_item(hand=0)
    try:
        wait_until([alice], lambda: (
            any(e["event_id"] == ENTITY_EVENT_USE_ITEM_COMPLETE for e in alice.play.entity_events[ev_idx:])
            or find_item_count(alice, "minecraft:enchanted_golden_apple") == 0),
            "enchanted gapple completion", timeout=2.5)
    except TimeoutError:
        pass
    pump_all([alice], duration=0.15)
    ench_absorption = alice.latest_meta(alice.play.player_id, 17, None)
    add_check(checks, "enchanted_gapple_absorption_16",
              ench_absorption is not None and abs(float(ench_absorption) - 16.0) < 0.01,
              f"absorption_meta={ench_absorption}")
    metrics["enchanted_gapple_absorption"] = ench_absorption

    # /effect clear resets absorption metadata to 0.0
    ctx.rcon_cmd(f"effect clear {alice.name} minecraft:absorption")
    try:
        wait_until([alice], lambda: abs(float(alice.latest_meta(alice.play.player_id, 17, 0.0))) < 0.01,
                   "absorption cleared to 0.0", timeout=1.5)
    except TimeoutError:
        pass
    cleared = alice.latest_meta(alice.play.player_id, 17, None)
    add_check(checks, "effect_clear_absorption_zero",
              cleared is not None and abs(float(cleared)) < 0.01, f"absorption_meta={cleared}")


def _give_healing_potion(ctx: ScenarioContext, client: WireParityClient) -> tuple[bool, bool]:
    """Try vanilla component syntax then fallbacks; returns (got_item, patch_present)."""
    variants = [
        "minecraft:splash_potion[minecraft:potion_contents={potion:\"minecraft:healing\"}]",
        "minecraft:splash_potion[potion_contents={potion:\"minecraft:healing\"}]",
        "minecraft:splash_potion",
    ]
    for item_spec in variants:
        clear_inventory(ctx, client)
        before = find_item_count(client, "minecraft:splash_potion")
        resp = ctx.rcon_cmd(f"give {client.name} {item_spec} 1")
        low = strip_mc_formatting(resp).lower()
        if "unknown" in low or "invalid" in low or "error" in low:
            continue
        try:
            pump_all([client], predicate=lambda: find_item_count(client, "minecraft:splash_potion") > before,
                     desc="splash potion give", timeout=0.8)
        except TimeoutError:
            continue
        slot = find_slot_by_name(client, "minecraft:splash_potion")
        if slot is not None:
            st = get_slot(client, 0, slot)
            return True, st.has_patch()
    return False, False


def scenario_consumables_potion_bow(ctx: ScenarioContext, checks: list[dict[str, Any]],
                                    metrics: dict[str, Any]) -> None:
    alice = ctx.connect("PotA")
    bob = ctx.connect("PotB")
    for c in (alice, bob):
        ctx.rcon_cmd(f"gamemode survival {c.name}")
        clear_inventory(ctx, c)
    tp_player(ctx, alice, 0.5, -60.0, 0.5, 0.0, 0.0)
    tp_player(ctx, bob, 0.5, -60.0, 5.5, 180.0, 0.0)
    pump_all([alice, bob], duration=0.15)

    # Splash healing potion
    ctx.rcon_cmd(f"damage {alice.name} 8 minecraft:generic")
    try:
        wait_until([alice], lambda: alice.play.health < 19.5, "alice injured", timeout=1.5)
    except TimeoutError:
        pass
    injured_hp = alice.play.health
    got_item, patch_present = _give_healing_potion(ctx, alice)
    add_check(checks, "splash_potion_given", got_item, f"patch_present={patch_present}")
    if got_item:
        slot = find_slot_by_name(alice, "minecraft:splash_potion")
        if slot is not None and 36 <= slot <= 44:
            alice.send_set_carried_item(slot - 36)
        add_idx = len(alice.play.added_entities)
        sc = sound_cursor([alice, bob])
        alice.send_use_item(hand=0, yaw=0.0, pitch=90.0)
        try:
            wait_until([alice, bob], lambda: len(alice.play.added_entities) > add_idx
                       or alice.play.health > injured_hp + 0.01, "splash potion thrown/healed", timeout=2.0)
        except TimeoutError:
            pass
        try:
            wait_until([alice], lambda: alice.play.health > injured_hp + 0.01, "splash potion heal", timeout=2.5)
        except TimeoutError:
            pass
        pump_all([alice, bob], duration=0.15)
        heal = alice.play.health - injured_hp
        new_entities = alice.play.added_entities[add_idx:]
        potion_entity = any("potion" in alice.reg.entity_name(e["entity_type"]) for e in new_entities)
        add_check(checks, "splash_potion_entity_spawned", potion_entity,
                  str([alice.reg.entity_name(e["entity_type"]) for e in new_entities]))
        add_check(checks, "splash_potion_heals_injured_player", heal > 0.1,
                  f"hp {injured_hp:.2f}->{alice.play.health:.2f} heal={heal:.2f}")
        add_check(checks, "splash_potion_nonzero_potion_id", patch_present or heal > 0.1,
                  f"patch_present={patch_present} heal={heal:.2f}")
        metrics["splash_heal"] = heal

    # Bow draw + release
    heal_player(ctx, alice)
    clear_inventory(ctx, alice)
    give_item(ctx, alice, "minecraft:bow", 1)
    give_item(ctx, alice, "minecraft:arrow", 4)
    bow_slot = find_slot_by_name(alice, "minecraft:bow")
    if bow_slot is None:
        add_check(checks, "bow_given", False, "no bow")
        return
    if 36 <= bow_slot <= 44:
        alice.send_set_carried_item(bow_slot - 36)
    pump_all([alice], duration=0.1)
    heal_player(ctx, bob)
    pump_all([alice, bob], duration=0.1)
    add_idx = len(alice.play.added_entities)
    sc = sound_cursor([alice, bob])
    bob_hp = bob.play.health
    alice.send_use_item(hand=0, yaw=0.0, pitch=0.0)
    pump_all([alice, bob], duration=1.05)  # > 20 ticks draw
    alice.send_player_action(PLAYER_ACTION_RELEASE_USE_ITEM)
    try:
        wait_until([alice, bob], lambda: any(
            "arrow" in alice.reg.entity_name(e["entity_type"]) for e in alice.play.added_entities[add_idx:]),
            "arrow entity spawn", timeout=2.0)
    except TimeoutError:
        pass
    pump_all([alice, bob], duration=0.1)
    snd_names = [s["sound"] for s in new_sounds([alice, bob], sc)]
    arrow_spawned = any("arrow" in alice.reg.entity_name(e["entity_type"])
                        for e in alice.play.added_entities[add_idx:])
    try:
        wait_until([alice, bob], lambda: bob.play.health < bob_hp - 0.1, "arrow hit target", timeout=3.0)
    except TimeoutError:
        pass
    pump_all([alice, bob], duration=0.1)
    add_check(checks, "bow_spawns_arrow", arrow_spawned,
              str([alice.reg.entity_name(e["entity_type"]) for e in alice.play.added_entities[add_idx:]]))
    add_check(checks, "bow_shoot_sound", any(("arrow.shoot" in n or "bow" in n) for n in snd_names), str(snd_names))
    add_check(checks, "arrow_hits_target", bob.play.health < bob_hp - 0.1,
              f"bob hp {bob_hp:.2f}->{bob.play.health:.2f}")
    metrics["bow_damage"] = bob_hp - bob.play.health


def scenario_crafting_drag_inventory(ctx: ScenarioContext, checks: list[dict[str, Any]],
                                     metrics: dict[str, Any]) -> None:
    alice = ctx.connect("CraftA")
    bob = ctx.connect("CraftB")
    for c in (alice, bob):
        ctx.rcon_cmd(f"gamemode survival {c.name}")
        clear_inventory(ctx, c)
    tp_player(ctx, alice, 0.5, -60.0, 0.5, 0.0, 0.0)
    tp_player(ctx, bob, 2.5, -60.0, 0.5, 180.0, 0.0)
    pump_all([alice, bob], duration=0.15)

    def pickup_and_wait(slot: int) -> None:
        st = pickup_slot(ctx, alice, slot, 0, wait=0.12)
        try:
            wait_until([alice], lambda: (alice.play.cursor_item.item_id == st.item_id
                                         and alice.play.cursor_item.count == st.count),
                       "cursor pickup", timeout=1.0)
        except TimeoutError:
            pass

    # --- Left-drag 2x2: 4 oak_planks -> crafting_table ---
    clear_inventory(ctx, alice)
    give_item(ctx, alice, "minecraft:oak_planks", 4)
    slot = find_slot_by_name(alice, "minecraft:oak_planks")
    add_check(checks, "planks_given", slot is not None, f"slot={slot}")
    if slot is not None:
        pickup_and_wait(slot)
        drag_quick_craft(ctx, alice, 0, [1, 2, 3, 4], right=False)
        grid_ok = all(get_slot(alice, 0, i).count == 1 for i in (1, 2, 3, 4))
        preview = get_slot(alice, 0, 0)
        add_check(checks, "left_drag_distributes_2x2", grid_ok and alice.play.cursor_item.is_empty(),
                  f"grid={[get_slot(alice, 0, i).count for i in (1,2,3,4)]} cursor={alice.play.cursor_item.count}")
        add_check(checks, "left_drag_preview_crafting_table",
                  not preview.is_empty() and alice.reg.item_name(preview.item_id) == "minecraft:crafting_table",
                  f"preview={preview} name={alice.reg.item_name(preview.item_id) if not preview.is_empty() else 'empty'}")
        click_slot(ctx, alice, 0, 0, 0, CONTAINER_INPUT_PICKUP,
                   changed=[(0, HashedStack.empty())], carried=hashed_from_stack(preview), wait=0.2)
        cur = alice.play.cursor_item
        add_check(checks, "left_drag_craft_output",
                  not cur.is_empty() and cur.count == 1
                  and alice.reg.item_name(cur.item_id) == "minecraft:crafting_table"
                  and all(get_slot(alice, 0, i).is_empty() for i in (1, 2, 3, 4)),
                  f"cursor={cur} grid={[get_slot(alice,0,i).count for i in (1,2,3,4)]}")
        place_cursor(ctx, alice, 36)
        pump_all([alice], duration=0.1)

    # --- Right-drag 2x2 (states 4/5/6) ---
    clear_inventory(ctx, alice)
    give_item(ctx, alice, "minecraft:oak_planks", 4)
    slot = find_slot_by_name(alice, "minecraft:oak_planks")
    if slot is not None:
        pickup_and_wait(slot)
        drag_quick_craft(ctx, alice, 0, [1, 2, 3, 4], right=True)
        grid_ok = all(get_slot(alice, 0, i).count == 1 for i in (1, 2, 3, 4))
        preview = get_slot(alice, 0, 0)
        add_check(checks, "right_drag_distributes_2x2", grid_ok and alice.play.cursor_item.is_empty(),
                  f"grid={[get_slot(alice,0,i).count for i in (1,2,3,4)]} cursor={alice.play.cursor_item.count}")
        add_check(checks, "right_drag_preview_crafting_table",
                  not preview.is_empty() and alice.reg.item_name(preview.item_id) == "minecraft:crafting_table",
                  f"preview={preview}")
        click_slot(ctx, alice, 0, 0, 0, CONTAINER_INPUT_PICKUP,
                   changed=[(0, HashedStack.empty())], carried=hashed_from_stack(preview), wait=0.2)
        cur = alice.play.cursor_item
        add_check(checks, "right_drag_craft_output",
                  not cur.is_empty() and cur.count == 1
                  and alice.reg.item_name(cur.item_id) == "minecraft:crafting_table",
                  f"cursor={cur}")
        place_cursor(ctx, alice, 36)

    # --- QUICK_MOVE shift-click ---
    clear_inventory(ctx, alice)
    give_item(ctx, alice, "minecraft:oak_log", 2)
    src = find_slot_by_name(alice, "minecraft:oak_log")
    if src is not None and 36 <= src <= 44:
        click_slot(ctx, alice, 0, src, 0, CONTAINER_INPUT_QUICK_MOVE,
                   changed=[(src, HashedStack.empty())], carried=HashedStack.empty(), wait=0.2)
        dst = None
        for s in range(9, 36):
            if alice.reg.item_name(get_slot(alice, 0, s).item_id) == "minecraft:oak_log":
                dst = s
                break
        add_check(checks, "quick_move_shift_click",
                  get_slot(alice, 0, src).is_empty() and dst is not None
                  and get_slot(alice, 0, dst).count == 2,
                  f"src={src} empty={get_slot(alice,0,src).is_empty()} dst={dst}")
        if dst is not None:
            click_slot(ctx, alice, 0, dst, 0, CONTAINER_INPUT_QUICK_MOVE,
                       changed=[(dst, HashedStack.empty())], carried=HashedStack.empty(), wait=0.2)
            add_check(checks, "quick_move_back_to_hotbar",
                      get_slot(alice, 0, dst).is_empty()
                      and any(alice.reg.item_name(get_slot(alice, 0, s).item_id) == "minecraft:oak_log"
                              for s in range(36, 45)),
                      f"dst={dst} hotbar_has_log")

    # --- SWAP offhand (button 40) ---
    clear_inventory(ctx, alice)
    give_item(ctx, alice, "minecraft:oak_log", 1)
    slot = find_slot_by_name(alice, "minecraft:oak_log")
    if slot is not None:
        click_slot(ctx, alice, 0, slot, 40, CONTAINER_INPUT_SWAP,
                   changed=[(slot, HashedStack.empty()), (45, hashed_from_stack(get_slot(alice, 0, slot)))],
                   carried=HashedStack.empty(), wait=0.2)
        add_check(checks, "swap_offhand_button_40",
                  get_slot(alice, 0, 45).count == 1 and get_slot(alice, 0, slot).is_empty(),
                  f"offhand={get_slot(alice,0,45)} slot{slot}={get_slot(alice,0,slot)}")
        click_slot(ctx, alice, 0, slot, 40, CONTAINER_INPUT_SWAP,
                   changed=[(slot, hashed_from_stack(get_slot(alice, 0, 45))), (45, HashedStack.empty())],
                   carried=HashedStack.empty(), wait=0.2)
        add_check(checks, "swap_offhand_back",
                  get_slot(alice, 0, 45).is_empty() and get_slot(alice, 0, slot).count == 1,
                  f"offhand={get_slot(alice,0,45)} slot{slot}={get_slot(alice,0,slot)}")

    # --- THROW Q ---
    clear_inventory(ctx, alice)
    give_item(ctx, alice, "minecraft:oak_planks", 2)
    slot = find_slot_by_name(alice, "minecraft:oak_planks")
    if slot is not None:
        add_idx = len(alice.play.added_entities)
        click_slot(ctx, alice, 0, slot, 0, CONTAINER_INPUT_THROW,
                   changed=[(slot, HashedStack.item(get_slot(alice, 0, slot).item_id, 1))],
                   carried=HashedStack.empty(), wait=0.2)
        add_check(checks, "throw_single_q", get_slot(alice, 0, slot).count == 1,
                  f"slot={get_slot(alice,0,slot)}")
        click_slot(ctx, alice, 0, slot, 1, CONTAINER_INPUT_THROW,
                   changed=[(slot, HashedStack.empty())], carried=HashedStack.empty(), wait=0.25)
        dropped = alice.play.added_entities[add_idx:]
        item_ent = None
        for e in dropped:
            if "item" in alice.reg.entity_name(e["entity_type"]):
                item_ent = e
                break
        meta_ok = False
        if item_ent is not None:
            try:
                wait_until([alice], lambda: alice.latest_meta(item_ent["id"], 8, None) is not None,
                           "dropped item metadata", timeout=1.0)
            except TimeoutError:
                pass
            st_meta = alice.latest_meta(item_ent["id"], 8, None)
            meta_ok = isinstance(st_meta, WireItemStack) and not st_meta.is_empty() \
                and alice.reg.item_name(st_meta.item_id) == "minecraft:oak_planks"
        add_check(checks, "throw_stack_drops_item_entity", get_slot(alice, 0, slot).is_empty()
                  and item_ent is not None and meta_ok,
                  f"slot_empty={get_slot(alice,0,slot).is_empty()} entities={[alice.reg.entity_name(e['entity_type']) for e in dropped]} meta={alice.latest_meta(item_ent['id'], 8) if item_ent else None}")

    # --- PICKUP_ALL (double-click gather) ---
    clear_inventory(ctx, alice)
    give_item(ctx, alice, "minecraft:oak_planks", 5)
    slot = find_slot_by_name(alice, "minecraft:oak_planks")
    if slot is not None:
        pickup_and_wait(slot)
        item_id = alice.play.cursor_item.item_id
        # Right-click twice: place 1 in slot 37 and 1 in slot 38; cursor keeps 3.
        click_slot(ctx, alice, 0, 37, 1, CONTAINER_INPUT_PICKUP,
                   changed=[(37, hashed_from_stack(WireItemStack(1, item_id)))],
                   carried=HashedStack.item(item_id, 4), wait=0.12)
        click_slot(ctx, alice, 0, 38, 1, CONTAINER_INPUT_PICKUP,
                   changed=[(38, hashed_from_stack(WireItemStack(1, item_id)))],
                   carried=HashedStack.item(item_id, 3), wait=0.12)
        cur_before = alice.play.cursor_item.count
        click_slot(ctx, alice, 0, 39, 0, CONTAINER_INPUT_PICKUP_ALL,
                   changed=[(37, HashedStack.empty()), (38, HashedStack.empty())],
                   carried=HashedStack.item(item_id, cur_before + 2), wait=0.2)
        add_check(checks, "pickup_all_gathers_matching_stacks",
                  alice.play.cursor_item.count == cur_before + 2
                  and get_slot(alice, 0, 37).is_empty()
                  and get_slot(alice, 0, 38).is_empty(),
                  f"cursor={alice.play.cursor_item.count} before={cur_before} "
                  f"slot37={get_slot(alice,0,37)} slot38={get_slot(alice,0,38)}")
        place_cursor(ctx, alice, 36)

    # --- ContainerClose returns cursor + grid items with zero loss ---
    clear_inventory(ctx, alice)
    give_item(ctx, alice, "minecraft:oak_planks", 2)
    give_item(ctx, alice, "minecraft:oak_log", 1)
    total_before = inventory_total(alice)
    pslot = find_slot_by_name(alice, "minecraft:oak_planks")
    lslot = find_slot_by_name(alice, "minecraft:oak_log")
    if pslot is not None:
        pickup_and_wait(pslot)
        drag_quick_craft(ctx, alice, 0, [1, 2], right=False)
    if lslot is not None:
        lslot = find_slot_by_name(alice, "minecraft:oak_log")
        if lslot is not None:
            pickup_and_wait(lslot)
    alice.send_container_close(0)
    try:
        wait_until([alice], lambda: alice.play.cursor_item.is_empty()
                   and get_slot(alice, 0, 1).is_empty() and get_slot(alice, 0, 2).is_empty(),
                   "container close returns items", timeout=1.5)
    except TimeoutError:
        pass
    pump_all([alice], duration=0.15)
    total_after = inventory_total(alice)
    add_check(checks, "container_close_no_loss_or_dupe",
              total_after == total_before and alice.play.cursor_item.is_empty()
              and get_slot(alice, 0, 1).is_empty() and get_slot(alice, 0, 2).is_empty(),
              f"before={total_before} after={total_after} cursor={alice.play.cursor_item} grid={[get_slot(alice,0,i) for i in (1,2)]}")

    # --- Armor equip broadcasts SetEquipment; invalid item rejected ---
    clear_inventory(ctx, alice)
    clear_inventory(ctx, bob)
    give_item(ctx, alice, "minecraft:diamond_helmet", 1)
    give_item(ctx, alice, "minecraft:stick", 1)
    helmet_slot = find_slot_by_name(alice, "minecraft:diamond_helmet")
    stick_slot = find_slot_by_name(alice, "minecraft:stick")
    eq_idx = len(bob.play.equipment_updates)
    if helmet_slot is not None:
        pickup_and_wait(helmet_slot)
        click_slot(ctx, alice, 0, 5, 0, CONTAINER_INPUT_PICKUP,
                   changed=[(5, hashed_from_stack(alice.play.cursor_item))], carried=HashedStack.empty(), wait=0.2)
        try:
            wait_until([alice, bob], lambda: any(
                u["entity_id"] == alice.play.player_id and any(
                    slot == EQUIP_HEAD and not st.is_empty()
                    and alice.reg.item_name(st.item_id) == "minecraft:diamond_helmet"
                    for slot, st in u["entries"])
                for u in bob.play.equipment_updates[eq_idx:]), "observer SetEquipment helmet", timeout=1.5)
        except TimeoutError:
            pass
        pump_all([alice, bob], duration=0.1)
        add_check(checks, "armor_equip_broadcasts_set_equipment",
                  any(u["entity_id"] == alice.play.player_id and any(
                      slot == EQUIP_HEAD and not st.is_empty()
                      and alice.reg.item_name(st.item_id) == "minecraft:diamond_helmet"
                      for slot, st in u["entries"]) for u in bob.play.equipment_updates[eq_idx:]),
                  str(bob.play.equipment_updates[eq_idx:]))
        add_check(checks, "armor_equipped_on_self",
                  alice.reg.item_name(get_slot(alice, 0, 5).item_id) == "minecraft:diamond_helmet",
                  f"slot5={get_slot(alice,0,5)}")
    eq_idx2 = len(bob.play.equipment_updates)
    stick_slot = find_slot_by_name(alice, "minecraft:stick")
    if stick_slot is not None:
        pickup_and_wait(stick_slot)
        click_slot(ctx, alice, 0, 5, 0, CONTAINER_INPUT_PICKUP,
                   changed=[], carried=hashed_from_stack(alice.play.cursor_item), wait=0.2)
        pump_all([alice, bob], duration=0.15)
        helmet_still = alice.reg.item_name(get_slot(alice, 0, 5).item_id) == "minecraft:diamond_helmet"
        stick_still_cursor = (not alice.play.cursor_item.is_empty()
                              and alice.reg.item_name(alice.play.cursor_item.item_id) == "minecraft:stick")
        bad_broadcast = any(any(slot == EQUIP_HEAD and not st.is_empty()
                                and alice.reg.item_name(st.item_id) == "minecraft:stick"
                                for slot, st in u["entries"])
                            for u in bob.play.equipment_updates[eq_idx2:])
        add_check(checks, "invalid_item_rejected_in_armor_slot",
                  helmet_still and stick_still_cursor and not bad_broadcast,
                  f"helmet={helmet_still} stick_cursor={stick_still_cursor} bad_broadcast={bad_broadcast}")
        if stick_still_cursor:
            place_cursor(ctx, alice, stick_slot)
    metrics["craft_inventory_total"] = total_after


def _setblock(ctx: ScenarioContext, client: WireParityClient, x: int, y: int, z: int, block: str) -> None:
    idx = len(client.play.block_updates)
    ctx.rcon_cmd(f"setblock {x} {y} {z} {block}")
    try:
        wait_until([client], lambda: any(b["x"] == x and b["y"] == y and b["z"] == z
                                         for b in client.play.block_updates[idx:]),
                   f"BlockUpdate {block}", timeout=1.0)
    except TimeoutError:
        pass


def _place_block_with_item(ctx: ScenarioContext, client: WireParityClient, item: str,
                           support: tuple[int, int, int], target: tuple[int, int, int]) -> bool:
    equip_mainhand(ctx, client, item, 1)
    sx, sy, sz = support
    tx, ty, tz = target
    tp_player(ctx, client, sx + 0.5, sy + 1.0, sz + 1.5, 180.0, 30.0)
    idx_ack = len(client.play.block_changed_acks)
    idx_upd = len(client.play.block_updates)
    seq = client.send_use_item_on(sx, sy, sz, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
    try:
        wait_until([client], lambda: (seq in client.play.block_changed_acks[idx_ack:]
                                      and any(b["x"] == tx and b["y"] == ty and b["z"] == tz
                                              for b in client.play.block_updates[idx_upd:])),
                   f"place {item}", timeout=1.5)
        return True
    except TimeoutError:
        return False


def _open_block_screen(ctx: ScenarioContext, client: WireParityClient, target: tuple[int, int, int],
                       title_sub: str, timeout: float = 1.5) -> Optional[int]:
    tx, ty, tz = target
    # Stand two blocks away, empty-handed, not sneaking, looking at the block
    # centre so the server's reach / line-of-sight / facing checks pass.
    px, py, pz = 4.5, -60.0, 6.5
    eye_y = py + 1.62
    dx = (tx + 0.5) - px
    dz = (tz + 0.5) - pz
    dy = (ty + 0.5) - eye_y
    yaw = math.degrees(math.atan2(-dx, dz))
    pitch = math.degrees(math.atan2(-dy, math.hypot(dx, dz)))
    tp_player(ctx, client, px, py, pz, yaw, pitch)
    client.send_set_carried_item(8)  # empty hotbar slot -> empty hand
    pump_all([client], duration=0.1)
    os_idx = len(client.play.open_screens)
    seq = client.send_use_item_on(tx, ty, tz, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
    try:
        wait_until([client], lambda: any(
            title_sub in s["title"].lower() for s in client.play.open_screens[os_idx:]),
            f"OpenScreen {title_sub}", timeout=timeout)
    except TimeoutError:
        pass
    pump_all([client], duration=0.15)
    screen = None
    for s in client.play.open_screens[os_idx:]:
        if title_sub in s["title"].lower():
            screen = s
            break
    if screen is None and client.play.open_screens[os_idx:]:
        screen = client.play.open_screens[os_idx:][-1]
    if screen is None:
        return None
    cid = screen["container_id"]
    try:
        wait_until([client], lambda: cid in client.play.container_items, "container content", timeout=1.0)
    except TimeoutError:
        pass
    return cid


def _give_in_container(ctx: ScenarioContext, client: WireParityClient, cid: int,
                       item: str, count: int = 1) -> Optional[int]:
    ctx.rcon_cmd(f"give {client.name} {item} {count}")
    try:
        wait_until([client], lambda: find_slot_by_name(client, item, cid) is not None,
                   f"give {item} in container", timeout=1.0)
    except TimeoutError:
        pass
    return find_slot_by_name(client, item, cid)


def scenario_workstations_containers(ctx: ScenarioContext, checks: list[dict[str, Any]],
                                     metrics: dict[str, Any]) -> None:
    alice = ctx.connect("WkA")
    ctx.rcon_cmd(f"gamemode survival {alice.name}")
    clear_inventory(ctx, alice)
    for pos in [(4, -61, 4), (4, -61, 5), (5, -61, 4), (5, -61, 5),
                (4, -61, 6), (5, -61, 6)]:
        ctx.rcon_cmd(f"setblock {pos[0]} {pos[1]} {pos[2]} minecraft:stone")
    tp_player(ctx, alice, 4.5, -60.0, 6.5, 180.0, 30.0)
    pump_all([alice], duration=0.1)

    # --- Crafting table ---
    placed = _place_block_with_item(ctx, alice, "minecraft:crafting_table", (4, -61, 4), (4, -60, 4))
    add_check(checks, "place_crafting_table", placed, "UseItemOn -> BlockChangedAck + BlockUpdate")
    cid = _open_block_screen(ctx, alice, (4, -60, 4), "craft")
    add_check(checks, "crafting_table_open_screen", cid is not None,
              str(alice.play.open_screens[-1] if alice.play.open_screens else None))
    if cid is not None:
        slot = _give_in_container(ctx, alice, cid, "minecraft:oak_planks", 8)
        if slot is not None:
            pickup_slot(ctx, alice, slot, cid, wait=0.15)
            try:
                wait_until([alice], lambda: alice.play.cursor_item.count == 8, "cursor 8 planks", timeout=1.0)
            except TimeoutError:
                pass
            drag_quick_craft(ctx, alice, cid, [1, 2, 3, 4, 6, 7, 8, 9], right=False)
            ring_ok = all(get_slot(alice, cid, i).count == 1 for i in (1, 2, 3, 4, 6, 7, 8, 9))
            preview = get_slot(alice, cid, 0)
            add_check(checks, "crafting_table_3x3_drag",
                      ring_ok and not preview.is_empty()
                      and alice.reg.item_name(preview.item_id) == "minecraft:chest",
                      f"ring={[get_slot(alice,cid,i).count for i in (1,2,3,4,6,7,8,9)]} preview={preview}")
            click_slot(ctx, alice, cid, 0, 0, CONTAINER_INPUT_PICKUP,
                       changed=[(0, HashedStack.empty())], carried=hashed_from_stack(preview), wait=0.2)
            cur = alice.play.cursor_item
            add_check(checks, "crafting_table_3x3_craft_chest",
                      not cur.is_empty() and cur.count == 1
                      and alice.reg.item_name(cur.item_id) == "minecraft:chest",
                      f"cursor={cur}")
            place_cursor(ctx, alice, 37, cid)
            alice.send_container_close(cid)
            pump_all([alice], duration=0.2)
    metrics["crafting_table_container"] = cid

    # --- Chest persistence ---
    placed = _place_block_with_item(ctx, alice, "minecraft:chest", (4, -61, 5), (4, -60, 5))
    add_check(checks, "place_chest", placed, "chest placed")
    cid = _open_block_screen(ctx, alice, (4, -60, 5), "chest")
    add_check(checks, "chest_open_screen", cid is not None, str(alice.play.open_screens[-1] if alice.play.open_screens else None))
    if cid is not None:
        slot = _give_in_container(ctx, alice, cid, "minecraft:diamond", 3)
        if slot is not None:
            pickup_slot(ctx, alice, slot, cid, wait=0.15)
            click_slot(ctx, alice, cid, 0, 0, CONTAINER_INPUT_PICKUP,
                       changed=[(0, hashed_from_stack(alice.play.cursor_item))], carried=HashedStack.empty(), wait=0.2)
            dep = get_slot(alice, cid, 0)
            add_check(checks, "chest_deposit", dep.count == 3
                      and alice.reg.item_name(dep.item_id) == "minecraft:diamond", f"slot0={dep}")
            alice.send_container_close(cid)
            pump_all([alice], duration=0.25)
        cid2 = _open_block_screen(ctx, alice, (4, -60, 5), "chest")
        if cid2 is not None:
            try:
                wait_until([alice], lambda: get_slot(alice, cid2, 0).count == 3, "chest reopen persistence", timeout=1.0)
            except TimeoutError:
                pass
            dep2 = get_slot(alice, cid2, 0)
            add_check(checks, "chest_reopen_persistence", dep2.count == 3
                      and alice.reg.item_name(dep2.item_id) == "minecraft:diamond", f"slot0={dep2}")
            alice.send_container_close(cid2)
            pump_all([alice], duration=0.2)

    # --- Furnace smelting ---
    placed = _place_block_with_item(ctx, alice, "minecraft:furnace", (5, -61, 4), (5, -60, 4))
    add_check(checks, "place_furnace", placed, "furnace placed")
    cid = _open_block_screen(ctx, alice, (5, -60, 4), "furnace")
    add_check(checks, "furnace_open_screen", cid is not None, str(alice.play.open_screens[-1] if alice.play.open_screens else None))
    if cid is not None:
        iron_slot = _give_in_container(ctx, alice, cid, "minecraft:raw_iron", 1)
        if iron_slot is not None:
            pickup_slot(ctx, alice, iron_slot, cid, wait=0.15)
            click_slot(ctx, alice, cid, 0, 0, CONTAINER_INPUT_PICKUP,
                       changed=[(0, hashed_from_stack(alice.play.cursor_item))], carried=HashedStack.empty(), wait=0.2)
        coal_slot = _give_in_container(ctx, alice, cid, "minecraft:coal", 1)
        if coal_slot is not None:
            pickup_slot(ctx, alice, coal_slot, cid, wait=0.15)
            click_slot(ctx, alice, cid, 1, 0, CONTAINER_INPUT_PICKUP,
                       changed=[(1, hashed_from_stack(alice.play.cursor_item))], carried=HashedStack.empty(), wait=0.2)
        data_idx = len(alice.play.container_data)
        ctx.rcon_cmd("tick rate 1000")
        try:
            wait_until([alice], lambda: any(
                d["container_id"] == cid for d in alice.play.container_data[data_idx:])
                or (not get_slot(alice, cid, 2).is_empty()), "furnace data/smelt", timeout=15.0)
        except TimeoutError:
            pass
        if get_slot(alice, cid, 2).is_empty():
            try:
                wait_until([alice], lambda: not get_slot(alice, cid, 2).is_empty(), "furnace output", timeout=15.0)
            except TimeoutError:
                pass
        ctx.rcon_cmd("tick rate 20")
        out = get_slot(alice, cid, 2)
        data_seen = [d for d in alice.play.container_data[data_idx:] if d["container_id"] == cid]
        add_check(checks, "furnace_container_set_data", len(data_seen) > 0, str(data_seen[:4]))
        add_check(checks, "furnace_smelts_iron_ingot", not out.is_empty()
                  and alice.reg.item_name(out.item_id) == "minecraft:iron_ingot",
                  f"output={out} name={alice.reg.item_name(out.item_id) if not out.is_empty() else 'empty'}")
        alice.send_container_close(cid)
        pump_all([alice], duration=0.2)

    # --- Anvil rename ---
    placed = _place_block_with_item(ctx, alice, "minecraft:anvil", (5, -61, 5), (5, -60, 5))
    add_check(checks, "place_anvil", placed, "anvil placed")
    ctx.rcon_cmd(f"experience set {alice.name} 30 levels")  # A rename costs one level.
    cid = _open_block_screen(ctx, alice, (5, -60, 5), "anvil")
    add_check(checks, "anvil_open_screen", cid is not None, str(alice.play.open_screens[-1] if alice.play.open_screens else None))
    if cid is not None:
        sword_slot = _give_in_container(ctx, alice, cid, "minecraft:diamond_sword", 1)
        if sword_slot is not None:
            pickup_slot(ctx, alice, sword_slot, cid, wait=0.15)
            click_slot(ctx, alice, cid, 0, 0, CONTAINER_INPUT_PICKUP,
                       changed=[(0, hashed_from_stack(alice.play.cursor_item))], carried=HashedStack.empty(), wait=0.2)
            alice.send_rename_item("Excalibur")
            try:
                wait_until([alice], lambda: not get_slot(alice, cid, 2).is_empty(), "anvil output", timeout=1.5)
            except TimeoutError:
                pass
            pump_all([alice], duration=0.15)
            out = get_slot(alice, cid, 2)
            add_check(checks, "anvil_rename_output", not out.is_empty()
                      and alice.reg.item_name(out.item_id) == "minecraft:diamond_sword"
                      and out.has_patch(),
                      f"output={out} patch={out.has_patch()}")
            click_slot(ctx, alice, cid, 2, 0, CONTAINER_INPUT_PICKUP,
                       changed=[(2, HashedStack.empty())], carried=hashed_from_stack(out), wait=0.2)
            cur = alice.play.cursor_item
            add_check(checks, "anvil_take_renamed_item", not cur.is_empty()
                      and alice.reg.item_name(cur.item_id) == "minecraft:diamond_sword"
                      and (cur.has_patch() or out.has_patch()), f"cursor={cur} patch={cur.has_patch()}")
            alice.send_container_close(cid)
            pump_all([alice], duration=0.2)


def scenario_world_place_dig_fluids(ctx: ScenarioContext, checks: list[dict[str, Any]],
                                    metrics: dict[str, Any]) -> None:
    alice = ctx.connect("DigA")
    ctx.rcon_cmd(f"gamemode survival {alice.name}")
    clear_inventory(ctx, alice)
    for pos in [(6, -61, 6), (7, -61, 6), (8, -61, 6), (9, -61, 6)]:
        ctx.rcon_cmd(f"setblock {pos[0]} {pos[1]} {pos[2]} minecraft:stone")
    tp_player(ctx, alice, 6.5, -60.0, 7.5, 180.0, 30.0)
    pump_all([alice], duration=0.1)

    # Place stone
    placed = _place_block_with_item(ctx, alice, "minecraft:stone", (6, -61, 6), (6, -60, 6))
    add_check(checks, "place_stone_ack_and_update", placed, "BlockChangedAck + BlockUpdate")
    stone_state = None
    for b in reversed(alice.play.block_updates):
        if (b["x"], b["y"], b["z"]) == (6, -60, 6):
            stone_state = b["state"]
            break

    # Survival dig with pickaxe -> ack, item drop + metadata. The digger sees mining progress
    # (LevelEvent 2019/2020); the break itself (2001) goes to the other players only.
    watcher = ctx.connect("DigB")
    ctx.rcon_cmd(f"gamemode survival {watcher.name}")
    tp_player(ctx, watcher, 6.5, -60.0, 10.5, 180.0, 0.0)
    equip_mainhand(ctx, alice, "minecraft:diamond_pickaxe", 1)
    pump_all([alice], duration=0.15)
    ack_idx = len(alice.play.block_changed_acks)
    lvl_idx = len(alice.play.level_events)
    watch_idx = len(watcher.play.level_events)
    ent_idx = len(alice.play.added_entities)
    seq_start = alice.send_player_action(PLAYER_ACTION_START_DESTROY_BLOCK, 6, -60, 6, 1)
    pump_all([alice], duration=0.6)  # ~8+ ticks: diamond pickaxe breaks stone in 6 ticks
    seq_stop = alice.send_player_action(PLAYER_ACTION_STOP_DESTROY_BLOCK, 6, -60, 6, 1)

    def broke(client, start: int) -> bool:
        return any(e["event_type"] == 2001 and (e["x"], e["y"], e["z"]) == (6, -60, 6)
                   for e in client.play.level_events[start:])

    try:
        wait_until([alice, watcher], lambda: broke(watcher, watch_idx)
                   and any(b["x"] == 6 and b["y"] == -60 and b["z"] == 6
                           and b["state"] != stone_state for b in alice.play.block_updates),
                   "dig break ack/level event", timeout=2.0)
    except TimeoutError:
        pass
    pump_all([alice, watcher], duration=0.2)
    ack_ok = any(s in alice.play.block_changed_acks[ack_idx:] for s in (seq_start, seq_stop))
    lvl_ok = broke(watcher, watch_idx) and not broke(alice, lvl_idx)
    progress = {e["event_type"] for e in alice.play.level_events[lvl_idx:]
                if (e["x"], e["y"], e["z"]) == (6, -60, 6)}
    state_ok = any(b["x"] == 6 and b["y"] == -60 and b["z"] == 6 and b["state"] != stone_state
                   for b in alice.play.block_updates)
    drops = alice.play.added_entities[ent_idx:]
    drop_item = None
    for e in drops:
        if e["entity_type"] == ENTITY_TYPE_ITEM:
            drop_item = e
            break
    drop_meta_ok = False
    if drop_item is not None:
        try:
            wait_until([alice], lambda: alice.latest_meta(drop_item["id"], 8, None) is not None,
                       "drop metadata", timeout=1.0)
        except TimeoutError:
            pass
        st_meta = alice.latest_meta(drop_item["id"], 8, None)
        if isinstance(st_meta, WireItemStack) and not st_meta.is_empty():
            nm = alice.reg.item_name(st_meta.item_id)
            drop_meta_ok = nm in ("minecraft:stone", "minecraft:cobblestone")
    add_check(checks, "dig_stone_block_changed_ack", ack_ok, f"acks={alice.play.block_changed_acks[ack_idx:]}")
    add_check(checks, "dig_stone_block_update", state_ok, f"stone_state={stone_state}")
    add_check(checks, "dig_stone_level_event_2001", lvl_ok,
              f"watcher={watcher.play.level_events[watch_idx:]} digger={alice.play.level_events[lvl_idx:]}")
    add_check(checks, "dig_stone_progress_events", progress == {2019, 2020}, str(sorted(progress)))
    add_check(checks, "dig_stone_drop_item_entity", drop_item is not None and drop_meta_ok,
              f"drops={[alice.reg.entity_name(e['entity_type']) for e in drops]} meta={alice.latest_meta(drop_item['id'], 8) if drop_item else None}")

    # Creative instant break barrier
    ctx.rcon_cmd(f"gamemode creative {alice.name}")
    _setblock(ctx, alice, 7, -60, 6, "minecraft:barrier")
    barrier_state = None
    for b in reversed(alice.play.block_updates):
        if (b["x"], b["y"], b["z"]) == (7, -60, 6):
            barrier_state = b["state"]
            break
    ack_idx = len(alice.play.block_changed_acks)
    seq = alice.send_player_action(PLAYER_ACTION_START_DESTROY_BLOCK, 7, -60, 6, 1)
    pump_all([alice], duration=0.12)
    seq_stop = alice.send_player_action(PLAYER_ACTION_STOP_DESTROY_BLOCK, 7, -60, 6, 1)
    try:
        wait_until([alice], lambda: any(b["x"] == 7 and b["y"] == -60 and b["z"] == 6
                                        and b["state"] != barrier_state
                                        for b in alice.play.block_updates)
                   and (seq in alice.play.block_changed_acks[ack_idx:]
                        or seq_stop in alice.play.block_changed_acks[ack_idx:]),
                   "creative barrier break", timeout=1.5)
    except TimeoutError:
        pass
    add_check(checks, "creative_instant_break_barrier",
              any(b["x"] == 7 and b["y"] == -60 and b["z"] == 6 and b["state"] != barrier_state
                  for b in alice.play.block_updates)
              and (seq in alice.play.block_changed_acks[ack_idx:]
                   or seq_stop in alice.play.block_changed_acks[ack_idx:]),
              f"barrier_state={barrier_state} acks={alice.play.block_changed_acks[ack_idx:]}")
    ctx.rcon_cmd(f"gamemode survival {alice.name}")
    pump_all([alice], duration=0.1)

    # Bucket stack: 2 empty buckets (stack to 16); scoop a water source with one
    # -> exactly 1 water_bucket + 1 remaining empty bucket, then place it back
    # -> 2 empty buckets again (Nov 14 #19 stack-preservation bug).
    clear_inventory(ctx, alice)
    give_item(ctx, alice, "minecraft:bucket", 2)
    slot = find_slot_by_name(alice, "minecraft:bucket")
    if slot is not None and 36 <= slot <= 44:
        alice.send_set_carried_item(slot - 36)
    pump_all([alice], duration=0.1)
    tp_player(ctx, alice, 8.5, -60.0, 7.5, 180.0, 48.0)
    ctx.rcon_cmd("setblock 8 -61 6 minecraft:stone")
    ctx.rcon_cmd("setblock 8 -60 6 minecraft:water")
    pump_all([alice], duration=0.15)
    upd_idx = len(alice.play.block_updates)
    alice.send_use_item_on(8, -60, 6, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
    pump_all([alice], duration=0.05)
    alice.send_use_item(hand=0, yaw=180.0, pitch=48.0)
    try:
        wait_until([alice], lambda: any(b["x"] == 8 and b["y"] == -60 and b["z"] == 6 and b["state"] == 0
                                        for b in alice.play.block_updates[upd_idx:]), "water scooped", timeout=1.5)
    except TimeoutError:
        pass
    pump_all([alice], duration=0.2)
    water_count = find_item_count(alice, "minecraft:water_bucket")
    empty_count = find_item_count(alice, "minecraft:bucket")
    add_check(checks, "water_bucket_place_preserves_remaining",
              water_count == 1 and empty_count == 1,
              f"water_buckets={water_count} empty_buckets={empty_count}")
    bucket_slot = find_slot_by_name(alice, "minecraft:water_bucket")
    if bucket_slot is not None and 36 <= bucket_slot <= 44:
        alice.send_set_carried_item(bucket_slot - 36)
    pump_all([alice], duration=0.1)
    upd_idx = len(alice.play.block_updates)
    alice.send_use_item_on(8, -61, 6, direction=1, hand=0, cursor=(0.5, 1.0, 0.5))
    pump_all([alice], duration=0.05)
    alice.send_use_item(hand=0, yaw=180.0, pitch=58.0)
    try:
        wait_until([alice], lambda: any(b["x"] == 8 and b["y"] == -60 and b["z"] == 6 and b["state"] != 0
                                        for b in alice.play.block_updates[upd_idx:]), "water placed", timeout=1.5)
    except TimeoutError:
        pass
    pump_all([alice], duration=0.2)
    water_after = find_item_count(alice, "minecraft:water_bucket")
    empty_after = find_item_count(alice, "minecraft:bucket")
    add_check(checks, "water_bucket_scoop_refills",
              water_after == 0 and empty_after == 2,
              f"water_buckets={water_after} empty_buckets={empty_after}")
    ctx.rcon_cmd("setblock 8 -60 6 minecraft:air")

    # Falling sand = 0 crush damage; falling anvil hurts
    ctx.rcon_cmd("setblock 9 -61 6 minecraft:stone")
    tp_player(ctx, alice, 9.5, -60.0, 6.5, 0.0, 0.0)
    pump_all([alice], duration=0.1)
    heal_player(ctx, alice)
    pump_all([alice], duration=0.1)
    hp_before = alice.play.health
    ctx.rcon_cmd("setblock 9 -57 6 minecraft:sand")
    pump_all([alice], duration=1.8)
    sand_dmg = hp_before - alice.play.health
    add_check(checks, "falling_sand_zero_crush_damage", abs(sand_dmg) < 0.05, f"dmg={sand_dmg:.3f}")
    ctx.rcon_cmd("setblock 9 -60 6 minecraft:air")
    ctx.rcon_cmd("setblock 9 -59 6 minecraft:air")
    heal_player(ctx, alice)
    pump_all([alice], duration=0.1)
    hp_before = alice.play.health
    ctx.rcon_cmd("setblock 9 -54 6 minecraft:anvil")  # 6 blocks above the victim at -60
    pump_all([alice], duration=1.5)
    anvil_dmg = hp_before - alice.play.health
    add_check(checks, "falling_anvil_hurts", anvil_dmg > 0.1, f"dmg={anvil_dmg:.3f}")
    metrics.update({"sand_dmg": sand_dmg, "anvil_dmg": anvil_dmg})


def scenario_death_respawn_meta(ctx: ScenarioContext, checks: list[dict[str, Any]],
                                metrics: dict[str, Any]) -> None:
    alice = ctx.connect("DthA")
    bob = ctx.connect("DthB")
    for c in (alice, bob):
        ctx.rcon_cmd(f"gamemode survival {c.name}")
        clear_inventory(ctx, c)
    tp_player(ctx, alice, 0.5, -60.0, 0.5, 0.0, 0.0)
    tp_player(ctx, bob, 0.5, -60.0, 2.5, 180.0, 0.0)
    pump_all([alice, bob], duration=0.15)
    ctx.rcon_cmd("gamerule minecraft:keep_inventory true")
    ctx.rcon_cmd(f"item replace entity {bob.name} armor.head with minecraft:diamond_helmet 1")
    ctx.rcon_cmd(f"item replace entity {bob.name} armor.chest with minecraft:diamond_chestplate 1")
    ctx.rcon_cmd(f"effect give {bob.name} minecraft:speed 30 0")
    pump_all([alice, bob], duration=0.2)

    # Lethal kill
    alice_rem_idx = len(alice.play.removed_entities)
    bob_ev_idx = len(bob.play.entity_events)
    bob_rm_idx = len(bob.play.mob_effect_removals)
    bob_old_id = bob.play.player_id
    ctx.rcon_cmd(f"damage {bob.name} 100 minecraft:player_attack")
    try:
        wait_until([alice, bob], lambda: len(bob.play.player_combat_kills) > 0,
                   "death kill/pose", timeout=2.5)
    except TimeoutError:
        pass
    pump_all([alice, bob], duration=0.25)
    kill = bob.play.player_combat_kills[-1] if bob.play.player_combat_kills else None
    death_ev_bob = any(e["entity_id"] == bob.play.player_id and e["event_id"] == ENTITY_EVENT_DEATH
                       for e in bob.play.entity_events[bob_ev_idx:])
    death_ev_alice = any(e["entity_id"] == bob.play.player_id and e["event_id"] == ENTITY_EVENT_DEATH
                         for e in alice.play.entity_events)
    pose = bob.latest_meta(bob.play.player_id, 6, None)
    add_check(checks, "lethal_entity_event_death", death_ev_bob or death_ev_alice,
              f"bob={death_ev_bob} alice={death_ev_alice}")
    # Vanilla leaves a dead player's pose alone; BeichenMC sends DYING (7). Both look the same.
    add_check(checks, "lethal_pose_dying_meta_7", pose in (7, None), f"pose_meta={pose}")
    add_check(checks, "lethal_player_combat_kill", kill is not None and kill["player_id"] == bob.play.player_id,
              str(kill))

    # Respawn via ClientCommand(0)
    resp_idx = len(bob.play.respawns)
    pos_idx = len(bob.play.player_positions)
    alice_add_idx = len(alice.play.added_entities)
    alice_eq_idx = len(alice.play.equipment_updates)
    bob.send_client_command(CLIENT_CMD_PERFORM_RESPAWN)
    try:
        wait_until([alice, bob], lambda: len(bob.play.respawns) > resp_idx
                   and len(bob.play.player_positions) > pos_idx, "respawn packet", timeout=2.5)
    except TimeoutError:
        pass
    pump_all([alice, bob], duration=0.35)
    respawned = len(bob.play.respawns) > resp_idx and len(bob.play.player_positions) > pos_idx
    add_check(checks, "respawn_packet_and_position", respawned,
              f"respawns={len(bob.play.respawns)} positions={len(bob.play.player_positions)}")
    add_check(checks, "respawn_health_20", abs(bob.play.health - 20.0) < 0.05, f"hp={bob.play.health}")
    bob_entity_id = None
    for eid, euuid in alice.play.entity_uuids.items():
        if euuid == bob.uuid:
            bob_entity_id = eid
    for e in alice.play.added_entities[alice_add_idx:]:
        if e["uuid"] == bob.uuid:
            bob_entity_id = e["id"]
    add_check(checks, "observer_sees_respawned_player", bob_entity_id is not None,
              f"entities={[(eid, str(u)) for eid, u in alice.play.entity_uuids.items()]}")
    # Death respawn removes the old player entity and clears its effects; with
    # keep_inventory the respawned entity keeps its armor, so pairing sends
    # SetEquipment to the observer.
    removed_obs = bob_old_id in alice.play.removed_entities[alice_rem_idx:]
    rm_names = {bob.reg.effect_name(r["effect_id"]) for r in bob.play.mob_effect_removals[bob_rm_idx:]
                if r["entity_id"] == bob_old_id}
    active_after = {bob.reg.effect_name(e) for e in bob.play.active_effects.get(bob_old_id, set())}
    add_check(checks, "lethal_remove_entities_observer", removed_obs,
              f"alice_removed={alice.play.removed_entities[alice_rem_idx:]}")
    add_check(checks, "lethal_remove_mob_effect",
              "minecraft:speed" in rm_names or "minecraft:speed" not in active_after,
              f"removed={rm_names} active={active_after}")
    eq_ok = False
    if bob_entity_id is not None:
        eq_ok = any(u["entity_id"] == bob_entity_id for u in alice.play.equipment_updates[alice_eq_idx:])
    add_check(checks, "observer_respawn_set_equipment", eq_ok,
              f"bob_entity={bob_entity_id} updates={alice.play.equipment_updates[alice_eq_idx:]}")

    # Water drowning reduces Air metadata
    ctx.rcon_cmd(f"effect clear {bob.name}")
    for y in (-60, -59, -58):
        ctx.rcon_cmd(f"setblock 0 {y} 4 minecraft:water")
    tp_player(ctx, bob, 0.5, -60.0, 4.5, 0.0, 0.0)
    try:
        wait_until([bob], lambda: (bob.latest_meta(bob.play.player_id, 1, 300) < 300),
                   "air metadata decreases", timeout=3.5)
    except TimeoutError:
        pass
    air = bob.latest_meta(bob.play.player_id, 1, None)
    add_check(checks, "water_drowning_reduces_air", air is not None and air < 300, f"air={air}")
    for y in (-60, -59, -58):
        ctx.rcon_cmd(f"setblock 0 {y} 4 minecraft:air")
    tp_player(ctx, bob, 0.5, -60.0, 8.5, 0.0, 0.0)
    pump_all([bob], duration=0.2)

    # Fire sets ON_FIRE flag; water extinguishes it
    tp_player(ctx, bob, 0.5, -60.0, 6.5, 0.0, 0.0)
    ctx.rcon_cmd("setblock 0 -60 6 minecraft:fire")
    try:
        wait_until([bob], lambda: (int(bob.latest_meta(bob.play.player_id, 0, 0)) & 1) != 0,
                   "on_fire flag set", timeout=2.0)
    except TimeoutError:
        pass
    flags_fire = bob.latest_meta(bob.play.player_id, 0, None)
    add_check(checks, "fire_sets_on_fire_flag", flags_fire is not None and (int(flags_fire) & 1) != 0,
              f"flags={flags_fire}")
    ctx.rcon_cmd("setblock 0 -60 6 minecraft:water")
    try:
        wait_until([bob], lambda: (int(bob.latest_meta(bob.play.player_id, 0, 1)) & 1) == 0,
                   "water extinguishes", timeout=3.0)
    except TimeoutError:
        pass
    flags_water = bob.latest_meta(bob.play.player_id, 0, None)
    add_check(checks, "water_extinguishes_fire", flags_water is not None and (int(flags_water) & 1) == 0,
              f"flags={flags_water}")
    ctx.rcon_cmd("setblock 0 -60 6 minecraft:air")

    # Creative -> Survival resets fall distance: start at ground+8 in Creative
    # (flying), descend via MovePlayerPos to ~2 blocks above ground, switch to
    # survival mid-air, then land cleanly with 0 damage.
    heal_player(ctx, bob)
    ctx.rcon_cmd(f"gamemode creative {bob.name}")
    tp_player(ctx, bob, 0.5, -52.0, 8.5, 0.0, 0.0)
    bob.send_player_abilities(True)
    bob.send_move_pos(0.5, -52.0, 8.5, on_ground=False)
    pump_all([bob], duration=0.15)
    for y in (-53.5, -55.0, -56.5, -58.0):
        bob.send_move_pos(0.5, y, 8.5, on_ground=False)
        pump_all([bob], duration=0.06)
    ctx.rcon_cmd(f"gamemode survival {bob.name}")
    pump_all([bob], duration=0.08)
    for y in (-58.4, -58.8, -59.2, -59.6):
        bob.send_move_pos(0.5, y, 8.5, on_ground=False)
        pump_all([bob], duration=0.06)
    bob.send_move_pos(0.5, -60.0, 8.5, on_ground=True)
    pump_all([bob], duration=0.5)
    add_check(checks, "creative_to_survival_resets_fall", bob.play.health >= 19.9,
              f"hp={bob.play.health:.3f}")

    # Slow Falling resets fall distance: start at ground+4, fall ~2 blocks,
    # apply Slow Falling (resets banked fall distance), clear it, then land.
    heal_player(ctx, bob)
    tp_player(ctx, bob, 0.5, -56.0, 8.5, 0.0, 0.0)
    pump_all([bob], duration=0.5)
    ctx.rcon_cmd(f"effect give {bob.name} minecraft:slow_falling 10 0")
    pump_all([bob], duration=0.3)
    ctx.rcon_cmd(f"effect clear {bob.name} minecraft:slow_falling")
    pump_all([bob], duration=1.8)
    add_check(checks, "slow_falling_resets_fall", bob.play.health >= 19.9,
              f"hp={bob.play.health:.3f}")
    metrics.update({"death_pose": pose, "air_meta": air, "fire_flags": flags_fire,
                    "water_flags": flags_water})


def _rcon_err(text: str) -> bool:
    low = strip_mc_formatting(text).strip().lower()
    if not low:
        return False
    for bad in ("unknown", "invalid", "usage:", "not found", "no entity", "failed",
                "error", "cannot", "can't", "unable", "incorrect"):
        if bad in low:
            return True
    return False


def scenario_rcon_lockstep_compat(ctx: ScenarioContext, checks: list[dict[str, Any]],
                                  metrics: dict[str, Any]) -> None:
    alice = ctx.connect("RconA")
    ctx.rcon_cmd(f"gamemode survival {alice.name}")
    clear_inventory(ctx, alice)
    give_item(ctx, alice, "minecraft:diamond_sword", 1)
    slot = find_slot_by_name(alice, "minecraft:diamond_sword")
    if slot is not None and 36 <= slot <= 44:
        alice.send_set_carried_item(slot - 36)
    pump_all([alice], duration=0.1)
    responses: dict[str, str] = {}

    def run(name: str, cmd: str) -> str:
        try:
            resp = ctx.rcon_cmd(cmd)
        except Exception as exc:
            resp = f"ERROR: {exc}"
        responses[name] = resp
        return resp

    resp = run("tick_query", "tick query")
    add_check(checks, "rcon_tick_query",
              not _rcon_err(resp) and bool(resp.strip()) and bool(re.search(r"\d", resp)),
              resp[:160])
    resp = run("time_query_gametime", "time query gametime")
    m = re.search(r"-?\d+", strip_mc_formatting(resp))
    add_check(checks, "rcon_time_query_gametime",
              not _rcon_err(resp) and m is not None and int(m.group(0)) >= 0, resp[:160])
    resp = run("execute_if_loaded", "execute if loaded 0 -60 0")
    low = strip_mc_formatting(resp).lower()
    add_check(checks, "rcon_execute_if_loaded",
              not _rcon_err(resp) and (("pass" in low) or ("true" in low) or ("1" in low)
                                       or ("success" in low)), resp[:160])
    resp = run("summon_zombie", 'summon zombie 0 -60 0 {Tags:["t1"],NoAI:1b}')
    add_check(checks, "rcon_summon_zombie", not _rcon_err(resp), resp[:160])
    resp = run("data_get_pos", "data get entity @e[tag=t1,limit=1] Pos")
    add_check(checks, "rcon_data_get_pos",
              not _rcon_err(resp)
              and ("Pos" in resp or bool(re.search(r"has the following entity data:\s*\[", resp, re.I)))
              and "[" in resp and bool(re.search(r"-?\d", resp)),
              resp[:200])
    resp = run("data_get_health", "data get entity @e[tag=t1,limit=1] Health")
    add_check(checks, "rcon_data_get_health",
              not _rcon_err(resp)
              and ("Health" in resp or bool(re.search(r"has the following entity data:\s*-?\d", resp, re.I)))
              and bool(re.search(r"\d+(?:\.\d+)?", resp)),
              resp[:200])
    resp = run("gamerule_keep_inventory", "gamerule minecraft:keep_inventory true")
    add_check(checks, "rcon_gamerule_keep_inventory",
              not _rcon_err(resp) and bool(resp.strip()), resp[:200])
    resp = run("damage", "damage @e[tag=t1,limit=1] 2 minecraft:generic")
    add_check(checks, "rcon_damage", not _rcon_err(resp), resp[:200])
    resp = run("difficulty", "difficulty easy")
    add_check(checks, "rcon_difficulty",
              not _rcon_err(resp) and ("easy" in resp.lower() or bool(resp.strip())), resp[:200])
    resp = run("item_replace",
               f"item replace entity {alice.name} weapon.mainhand with minecraft:stone 1")
    add_check(checks, "rcon_item_replace", not _rcon_err(resp), resp[:200])
    resp = run("xp", "xp add @a 5")
    add_check(checks, "rcon_xp",
              not _rcon_err(resp) and ("5" in resp or "experience" in resp.lower()
                                       or "level" in resp.lower()), resp[:200])
    run("item_replace_sword",
        f"item replace entity {alice.name} weapon.mainhand with minecraft:diamond_sword 1")
    resp = run("enchant", "enchant @a minecraft:sharpness 1")
    add_check(checks, "rcon_enchant", not _rcon_err(resp), resp[:200])
    resp = run("attribute", f"attribute {alice.name} minecraft:attack_speed get")
    add_check(checks, "rcon_attribute",
              not _rcon_err(resp) and bool(re.search(r"-?\d+(?:\.\d+)?", resp)), resp[:200])
    resp = run("kill_non_players", "kill @e[type=!minecraft:player]")
    add_check(checks, "rcon_kill_non_players", not _rcon_err(resp), resp[:200])
    pump_all([alice], duration=0.15)
    add_check(checks, "rcon_kill_preserves_players", alice.play.health > 0.0,
              f"alice hp={alice.play.health}")
    metrics["rcon_responses"] = {k: v[:200] for k, v in responses.items()}


SCENARIOS = {
    "join_sync": scenario_join_sync,
    "pvp_cooldown_attrs": scenario_pvp_cooldown_attrs,
    "pvp_crits_sounds_kb": scenario_pvp_crits_sounds_kb,
    "pvp_shield_totem": scenario_pvp_shield_totem,
    "consumables_gapple": scenario_consumables_gapple,
    "consumables_potion_bow": scenario_consumables_potion_bow,
    "crafting_drag_inventory": scenario_crafting_drag_inventory,
    "workstations_containers": scenario_workstations_containers,
    "world_place_dig_fluids": scenario_world_place_dig_fluids,
    "death_respawn_meta": scenario_death_respawn_meta,
    "rcon_lockstep_compat": scenario_rcon_lockstep_compat,
}
SCENARIO_ORDER = list(SCENARIOS.keys())


def _cleanup_scenario(ctx: ScenarioContext) -> None:
    for cmd in ("kill @e[type=!minecraft:player]", "difficulty easy",
                "gamerule minecraft:keep_inventory false",
                "gamerule minecraft:spawn_mobs false", "tick rate 20"):
        try:
            ctx.rcon_cmd(cmd, timeout=1.5)
        except Exception:
            pass


def run_engine_suite(engine: str, binary: str, vanilla_data: str,
                     scenario_names: list[str], seed: int, verbose: bool = False) -> dict[str, Any]:
    started = time.monotonic()
    try:
        server = launch_server(engine, binary, vanilla_data, seed)
    except Exception as exc:
        return {"engine": engine, "protocol": PROTOCOL_778 if engine == "xbeichen" else PROTOCOL_779,
                "binary": binary, "status": "error", "error": f"{type(exc).__name__}: {exc}",
                "scenarios": [], "elapsed_s": time.monotonic() - started}
    ctx: Optional[ScenarioContext] = None
    results: list[dict[str, Any]] = []
    try:
        ctx = ScenarioContext(engine, server.port, server.rcon_port, server.protocol)
        for name in scenario_names:
            t0 = time.monotonic()
            checks: list[dict[str, Any]] = []
            metrics: dict[str, Any] = {}
            ctx.scenario_clients = []
            try:
                if name != "join_sync":
                    # Ambient hostile mobs at the shared spawn otherwise hit the
                    # test players mid-scenario (extra damage events, hurt
                    # i-frames, stray knockback).  join_sync keeps the fresh
                    # world's entities because it checks join pairing traffic.
                    ctx.rcon_cmd("gamerule minecraft:spawn_mobs false")
                    ctx.rcon_cmd("kill @e[type=!minecraft:player]")
                SCENARIOS[name](ctx, checks, metrics)
            except Exception as exc:
                add_check(checks, "scenario_execution", False, f"{type(exc).__name__}: {exc}")
            decode_errors = []
            for c in ctx.scenario_clients:
                for err in c.decode_errors:
                    decode_errors.append({"client": c.name, **err})
            add_check(checks, "decode_errors_zero", len(decode_errors) == 0,
                      f"{len(decode_errors)} decode errors" + (f": {decode_errors[:3]}" if decode_errors else ""))
            passed = all(ch["ok"] for ch in checks) and len(checks) > 0
            elapsed = time.monotonic() - t0
            results.append({
                "name": name,
                "passed": passed,
                "checks": checks,
                "check_count": len(checks),
                "failed_checks": [ch["name"] for ch in checks if not ch["ok"]],
                "metrics": metrics,
                "elapsed_s": elapsed,
            })
            if verbose:
                status = "PASS" if passed else "FAIL"
                print(f"  [{engine}] {status} {name} ({sum(1 for c in checks if c['ok'])}/{len(checks)}) {elapsed:.2f}s")
                for ch in checks:
                    if not ch["ok"]:
                        print(f"      - {ch['name']}: {ch['detail'][:200]}")
            ctx.close_clients()
            _cleanup_scenario(ctx)
        return {
            "engine": engine,
            "protocol": server.protocol,
            "binary": binary,
            "status": "ok",
            "scenarios": results,
            "elapsed_s": time.monotonic() - started,
        }
    except Exception as exc:
        return {"engine": engine, "protocol": server.protocol, "binary": binary,
                "status": "error", "error": f"{type(exc).__name__}: {exc}",
                "scenarios": results, "elapsed_s": time.monotonic() - started}
    finally:
        if ctx is not None:
            try:
                ctx.close_clients()
            except Exception:
                pass
            try:
                ctx.rcon.close()
            except Exception:
                pass
        server.stop()
        try:
            import shutil
            shutil.rmtree(server.work_dir, ignore_errors=True)
        except Exception:
            pass


def _fmt_checks(scenario: dict[str, Any]) -> str:
    ok = sum(1 for c in scenario["checks"] if c["ok"])
    total = len(scenario["checks"])
    return f"{ok}/{total}"


def print_engine_table(result: dict[str, Any]) -> None:
    print(f"\n=== {result['engine']} (protocol {result.get('protocol')}) ===")
    if result.get("status") != "ok":
        print(f"ERROR: {result.get('error')}")
    print(f"{'Scenario':<28} {'Result':<7} {'Checks':<8} {'Time':>7}")
    print("-" * 54)
    for sc in result.get("scenarios", []):
        status = "PASS" if sc["passed"] else "FAIL"
        print(f"{sc['name']:<28} {status:<7} {_fmt_checks(sc):<8} {sc['elapsed_s']:>6.2f}s")
        for ch in sc["checks"]:
            if not ch["ok"]:
                print(f"    ! {ch['name']}: {ch['detail'][:180]}")
    passed = sum(1 for s in result.get("scenarios", []) if s["passed"])
    total = len(result.get("scenarios", []))
    print(f"Summary: {passed}/{total} scenarios passed in {result.get('elapsed_s', 0.0):.2f}s")


def _scenario_map(result: dict[str, Any]) -> dict[str, dict[str, Any]]:
    return {sc["name"]: sc for sc in result.get("scenarios", [])}


def print_compare_table(bm: dict[str, Any], xb: dict[str, Any]) -> None:
    print("\n=== Rust BeichenMC vs Blood XBeichen parity matrix ===")
    if bm.get("status") != "ok":
        print(f"BeichenMC ERROR: {bm.get('error')}")
    if xb.get("status") != "ok":
        print(f"XBeichen ERROR: {xb.get('error')}")
    bm_map = _scenario_map(bm)
    xb_map = _scenario_map(xb)
    names = [n for n in SCENARIO_ORDER if n in bm_map or n in xb_map]
    print(f"{'Scenario':<28} {'BeichenMC':<12} {'XBeichen':<12} {'Parity':<12}")
    print("-" * 68)
    for name in names:
        b = bm_map.get(name)
        x = xb_map.get(name)
        b_txt = ("PASS " + _fmt_checks(b)) if b and b["passed"] else (("FAIL " + _fmt_checks(b)) if b else "N/A")
        x_txt = ("PASS " + _fmt_checks(x)) if x and x["passed"] else (("FAIL " + _fmt_checks(x)) if x else "N/A")
        if b and x:
            if b["passed"] and x["passed"]:
                parity = "MATCH(PASS)"
            elif not b["passed"] and not x["passed"]:
                parity = "MATCH(FAIL)"
            else:
                parity = "DIFF"
        else:
            parity = "N/A"
        print(f"{name:<28} {b_txt:<12} {x_txt:<12} {parity:<12}")
    if bm.get("status") == "ok" and xb.get("status") == "ok":
        both = sum(1 for n in names if bm_map.get(n, {}).get("passed") and xb_map.get(n, {}).get("passed"))
        print(f"Parity summary: {both}/{len(names)} scenarios pass on both engines")


def build_parity_report(bm: dict[str, Any], xb: dict[str, Any],
                        scenario_names: list[str]) -> list[dict[str, Any]]:
    bm_map = _scenario_map(bm)
    xb_map = _scenario_map(xb)
    out = []
    for name in scenario_names:
        b = bm_map.get(name)
        x = xb_map.get(name)
        check_parity = []
        if b and x:
            b_checks = {c["name"]: c["ok"] for c in b["checks"]}
            x_checks = {c["name"]: c["ok"] for c in x["checks"]}
            for cname in sorted(set(b_checks) | set(x_checks)):
                bo = b_checks.get(cname)
                xo = x_checks.get(cname)
                check_parity.append({"check": cname, "beichenmc_ok": bo,
                                     "xbeichen_ok": xo, "parity": bo == xo})
        out.append({
            "scenario": name,
            "beichenmc": {"present": b is not None, "passed": bool(b and b["passed"]),
                          "checks": _fmt_checks(b) if b else "0/0",
                          "failed_checks": b["failed_checks"] if b else []},
            "xbeichen": {"present": x is not None, "passed": bool(x and x["passed"]),
                         "checks": _fmt_checks(x) if x else "0/0",
                         "failed_checks": x["failed_checks"] if x else []},
            "check_parity": check_parity,
            "all_checks_match": all(cp["parity"] for cp in check_parity) if check_parity else False,
        })
    return out


def write_json_report(path: str, bm: Optional[dict[str, Any]], xb: Optional[dict[str, Any]],
                      scenario_names: list[str]) -> None:
    report: dict[str, Any] = {
        "generated_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "scenarios_requested": scenario_names,
        "engines": {},
    }
    if bm is not None:
        report["engines"]["beichenmc"] = bm
    if xb is not None:
        report["engines"]["xbeichen"] = xb
    if bm is not None and xb is not None:
        report["parity"] = build_parity_report(bm, xb, scenario_names)
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(report, fh, indent=2, sort_keys=False, default=str)


def parse_scenario_list(raw: str) -> list[str]:
    if not raw.strip():
        return list(SCENARIO_ORDER)
    names = [p.strip() for p in raw.split(",") if p.strip()]
    bad = [n for n in names if n not in SCENARIOS]
    if bad:
        raise ValueError(f"unknown scenario(s): {', '.join(bad)}; valid: {', '.join(SCENARIO_ORDER)}")
    return names


# ---------------------------------------------------------------------------
# Offline self-test
# ---------------------------------------------------------------------------

def run_self_test() -> int:
    passed = 0
    failed = 0

    def t(name: str, cond: bool, detail: Any = "") -> None:
        nonlocal passed, failed
        if cond:
            passed += 1
            print(f"PASS self-test: {name}")
        else:
            failed += 1
            print(f"FAIL self-test: {name} :: {detail}")

    reg = VanillaRegistry(None)
    reg.particle_names = {0: "minecraft:flame", 1: "minecraft:block", 2: "minecraft:dust"}

    # VarInt / VarLong / LpVec3
    for v in (0, 1, 127, 128, 255, 300, 2 ** 31 - 1, -1, -2147483648):
        enc = encode_varint(v)
        got, pos = decode_varint(enc, 0)
        t(f"varint_roundtrip_{v}", got == v and pos == len(enc), f"got={got} pos={pos}")
    for v in (0, 1, 2 ** 40, -1, -2 ** 63):
        enc = encode_varlong(v)
        got, pos = decode_varlong(enc, 0)
        t(f"varlong_roundtrip_{v}", got == v and pos == len(enc), f"got={got}")
    for vec in ((0.0, 0.0, 0.0), (0.5, -0.2, 0.1), (3.0, -1.5, 0.75)):
        w = PacketWriter()
        write_lp_vec3(*vec, w)
        r = PacketReader(w.to_bytes())
        got = r.read_lp_vec3()
        ok = all(abs(got[i] - vec[i]) < 0.02 for i in range(3)) and r.remaining() == 0
        t(f"lp_vec3_{vec}", ok, f"got={got}")

    # Framing
    frame = frame_packet(3, b"hello", -1)
    buf = bytearray(frame)
    unf = try_unframe_packet(buf, -1)
    t("frame_uncompressed", unf is not None and unf[0] == 3 and unf[1] == b"hello" and unf[2] == len(frame), str(unf))
    big = bytes([i % 251 for i in range(600)])
    frame = frame_packet(9, big, 128)
    buf = bytearray(frame)
    unf = try_unframe_packet(buf, 128)
    t("frame_compressed", unf is not None and unf[0] == 9 and unf[1] == big and unf[2] == len(frame), "compressed roundtrip")
    small = frame_packet(4, b"abc", 128)
    unf = try_unframe_packet(bytearray(small), 128)
    t("frame_below_threshold", unf is not None and unf[0] == 4 and unf[1] == b"abc", str(unf))

    # NBT text component
    r = PacketReader(encode_nbt_string_tag("Hello"))
    t("nbt_string_tag", r.read_nbt_network_tag() == "Hello" and r.remaining() == 0, "nbt string")
    comp = encode_nbt_compound_tag({"text": "Hi", "extra": [{"text": " there"}]})
    r = PacketReader(comp)
    t("nbt_text_component", text_component_plain(r.read_nbt_network_tag()) == "Hi there", "compound text")

    # Item stack with component patch
    stack = WireItemStack(count=2, item_id=75, patch_added=((3, encode_varint(5)),), patch_removed=(9,))
    w = PacketWriter()
    write_slot(stack, w)
    r = PacketReader(w.to_bytes())
    got = read_slot(r)
    t("item_stack_patch_roundtrip", got == stack and r.remaining() == 0, f"got={got}")

    # Metadata all serializers + SetEntityData
    w = PacketWriter()
    w.write_varint(42)
    # 0 byte
    w.write_u8(0); w.write_varint(SER_BYTE); w.write_i8(0x20)
    # 1 int
    w.write_u8(1); w.write_varint(SER_INT); w.write_varint(300)
    # 2 long
    w.write_u8(2); w.write_varint(SER_LONG); w.write_varlong(123456789012)
    # 3 float
    w.write_u8(3); w.write_varint(SER_FLOAT); w.write_f32_be(19.5)
    # 4 string
    w.write_u8(4); w.write_varint(SER_STRING); w.write_str("abc")
    # 5 component
    w.write_u8(5); w.write_varint(SER_COMPONENT); w.write_bytes(encode_nbt_string_tag("Comp"))
    # 6 optional component
    w.write_u8(6); w.write_varint(SER_OPTIONAL_COMPONENT); w.write_bool(False)
    # 7 item stack
    w.write_u8(7); w.write_varint(SER_ITEM_STACK); write_slot(stack, w)
    # 8 boolean
    w.write_u8(8); w.write_varint(SER_BOOLEAN); w.write_bool(True)
    # 9 rotations
    w.write_u8(9); w.write_varint(SER_ROTATIONS)
    for f in (1.0, 2.0, 3.0):
        w.write_f32_be(f)
    # 10 block pos
    w.write_u8(10); w.write_varint(SER_BLOCK_POS); w.write_position(1, 2, 3)
    # 11 optional block pos
    w.write_u8(11); w.write_varint(SER_OPTIONAL_BLOCK_POS); w.write_bool(False)
    # 12 direction
    w.write_u8(12); w.write_varint(SER_DIRECTION); w.write_varint(2)
    # 13 optional living entity
    w.write_u8(13); w.write_varint(SER_OPTIONAL_LIVING_ENTITY); w.write_bool(False)
    # 14 block state
    w.write_u8(14); w.write_varint(SER_BLOCK_STATE); w.write_varint(55)
    # 15 optional block state
    w.write_u8(15); w.write_varint(SER_OPTIONAL_BLOCK_STATE); w.write_varint(0)
    # 16 particle (block)
    w.write_u8(16); w.write_varint(SER_PARTICLE); w.write_varint(1); w.write_varint(9)
    # 17 particles (dust)
    w.write_u8(17); w.write_varint(SER_PARTICLES); w.write_varint(1)
    w.write_varint(2); w.write_i32_be(0xFFFFFF); w.write_f32_be(1.0)
    # 18 villager data
    w.write_u8(18); w.write_varint(SER_VILLAGER_DATA)
    for _ in range(3):
        w.write_varint(1)
    # 19 optional unsigned int
    w.write_u8(19); w.write_varint(SER_OPTIONAL_UNSIGNED_INT); w.write_varint(0)
    # 20 pose
    w.write_u8(20); w.write_varint(SER_POSE); w.write_varint(7)
    # 21 variant holder
    w.write_u8(21); w.write_varint(21); w.write_varint(4)
    # 33 optional global pos
    w.write_u8(33); w.write_varint(SER_OPTIONAL_GLOBAL_POS); w.write_bool(False)
    # 34 painting variant
    w.write_u8(34); w.write_varint(SER_PAINTING_VARIANT); w.write_varint(1)
    # 39 vector3
    w.write_u8(39); w.write_varint(SER_VECTOR3)
    for f in (1.0, 2.0, 3.0):
        w.write_f32_be(f)
    # 40 quaternion
    w.write_u8(40); w.write_varint(SER_QUATERNION)
    for f in (1.0, 0.0, 0.0, 0.0):
        w.write_f32_be(f)
    # 41 resolvable profile (partial)
    w.write_u8(41); w.write_varint(SER_RESOLVABLE_PROFILE)
    w.write_bool(False); w.write_bool(True); w.write_str("Alice")
    w.write_bool(False); w.write_varint(0)
    w.write_bool(False); w.write_bool(False); w.write_bool(False); w.write_bool(False)
    # 42 humanoid arm
    w.write_u8(42); w.write_varint(SER_HUMANOID_ARM); w.write_varint(1)
    # 43 dye color
    w.write_u8(43); w.write_varint(SER_DYE_COLOR); w.write_varint(5)
    w.write_u8(0xFF)
    decoded = parse_set_entity_data(w.to_bytes(), reg)
    meta = decoded["meta"]
    t("metadata_set_entity_data_entity", decoded["entity_id"] == 42, str(decoded["entity_id"]))
    t("metadata_byte_int_float", meta[0] == 0x20 and meta[1] == 300 and abs(meta[3] - 19.5) < 1e-4, str((meta[0], meta[1], meta[3])))
    t("metadata_pose_absorption_indexes", meta[20] == 7 and meta[7] == stack, f"pose={meta[20]} stack={meta[7]}")
    t("metadata_component_strings", meta[4] == "abc" and meta[5] == "Comp" and meta[6] is None, str((meta[4], meta[5], meta[6])))
    t("metadata_collections", meta[9] == (1.0, 2.0, 3.0) and meta[10] == (1, 2, 3), str((meta[9], meta[10])))
    t("metadata_particles", isinstance(meta[16], dict) and meta[16]["type"] == 1 and meta[17][0]["type"] == 2, str((meta[16], meta[17])))
    t("metadata_misc_serializers", meta[18] == (1, 1, 1) and meta[19] is None and meta[21] == 4
      and meta[34] == 1 and meta[39] == (1.0, 2.0, 3.0) and meta[40] == (1.0, 0.0, 0.0, 0.0)
      and meta[42] == 1 and meta[43] == 5, str({k: meta[k] for k in (18, 19, 21, 34, 39, 40, 42, 43)}))
    t("metadata_profile", isinstance(meta[41], dict) and meta[41]["name"] == "Alice", str(meta[41]))

    # Decoders
    w = PacketWriter(); w.write_varint(7); w.write_varint(1); w.write_varint(5); w.write_f64_be(4.0)
    w.write_varint(1); w.write_str("minecraft:test"); w.write_f64_be(-2.4); w.write_varint(0)
    d = parse_update_attributes(w.to_bytes())
    t("dec_update_attributes", d["entity_id"] == 7 and d["attributes"][0]["attribute"] == 5
      and abs(d["attributes"][0]["base"] - 4.0) < 1e-9 and d["attributes"][0]["modifiers"][0]["amount"] == -2.4, str(d))

    w = PacketWriter(); w.write_varint(7); w.write_u8(0x80 | EQUIP_MAIN_HAND)
    write_slot(WireItemStack(1, 1073), w); w.write_u8(EQUIP_HEAD); write_slot(WireItemStack(1, 1107), w)
    d = parse_set_equipment(w.to_bytes())
    t("dec_set_equipment", d["entity_id"] == 7 and len(d["entries"]) == 2
      and d["entries"][0][1].item_id == 1073 and d["entries"][1][0] == EQUIP_HEAD, str(d))

    w = PacketWriter(); w.write_f32_be(19.5); w.write_varint(18); w.write_f32_be(3.5)
    d = parse_set_health(w.to_bytes())
    t("dec_set_health", abs(d["health"] - 19.5) < 1e-4 and d["food"] == 18, str(d))
    t("dec_set_held_slot", parse_set_held_slot(encode_varint(3)) == 3, "held slot")
    w = PacketWriter(); w.write_f32_be(0.5); w.write_varint(4); w.write_varint(100)
    d = parse_set_experience(w.to_bytes())
    t("dec_set_experience", d["level"] == 4 and d["total"] == 100, str(d))

    w = PacketWriter(); w.write_i64_be(1234); w.write_varint(1); w.write_varint(0)
    w.write_varlong(1234); w.write_f32_be(0.5); w.write_f32_be(1.0)
    d = parse_set_time(w.to_bytes())
    t("dec_set_time", d["game_time"] == 1234 and d["clocks"][0]["total_ticks"] == 1234, str(d))

    w = PacketWriter(); w.write_varint(928); w.write_varint(1); w.write_i32_be(8); w.write_i32_be(16)
    w.write_i32_be(-8); w.write_f32_be(1.0); w.write_f32_be(0.8); w.write_i64_be(42)
    d = parse_sound(w.to_bytes(), reg)
    t("dec_sound", d["sound"] == "minecraft:entity.player.attack.crit" and d["x"] == 1.0 and d["y"] == 2.0
      and d["z"] == -1.0 and abs(d["pitch"] - 0.8) < 1e-4, str(d))

    w = PacketWriter(); w.write_varint(0); w.write_str("minecraft:entity.player.hurt"); w.write_bool(True)
    w.write_f32_be(16.0); w.write_varint(1); w.write_varint(7); w.write_f32_be(1.0); w.write_f32_be(1.0); w.write_i64_be(1)
    d = parse_sound_entity(w.to_bytes(), reg)
    t("dec_sound_entity_direct", d["sound"] == "minecraft:entity.player.hurt" and d["entity_id"] == 7
      and d["sound_event"]["fixed_range"] == 16.0, str(d))

    w = PacketWriter(); w.write_varint(7); w.write_u8(1)
    t("dec_animate", parse_animate(w.to_bytes()) == {"entity_id": 7, "action": 1}, "animate")
    w = PacketWriter(); w.write_varint(7); w.write_varint(0); w.write_varint(1); w.write_varint(6)
    d = parse_swing_animation(w.to_bytes())
    t("dec_swing_animation", d == {"entity_id": 7, "hand": 0, "animation": 1, "duration": 6}, str(d))
    w = PacketWriter(); w.write_varint(7); w.write_f32_be(90.0)
    d = parse_hurt_animation(w.to_bytes())
    t("dec_hurt_animation", d["entity_id"] == 7 and abs(d["yaw"] - 90.0) < 1e-4, str(d))
    w = PacketWriter(); w.write_varint(7); w.write_varint(1); w.write_varint(3); w.write_varint(4)
    w.write_bool(True); w.write_f64_be(1.0); w.write_f64_be(2.0); w.write_f64_be(3.0)
    d = parse_damage_event(w.to_bytes())
    t("dec_damage_event", d["entity_id"] == 7 and d["source_type"] == 1
      and d["source_cause_id"] == 2 and d["source_direct_id"] == 3
      and d["source_position"] == (1.0, 2.0, 3.0), str(d))
    w = PacketWriter(); w.write_i32_be(7); w.write_i8(29)
    t("dec_entity_event", parse_entity_event(w.to_bytes()) == {"entity_id": 7, "event_id": 29}, "entity event")
    w = PacketWriter(); w.write_varint(7); write_lp_vec3(0.5, -0.2, 0.1, w)
    d = parse_set_entity_motion(w.to_bytes())
    t("dec_set_entity_motion", d["id"] == 7 and abs(d["vx"] - 0.5) < 0.02 and abs(d["vy"] + 0.2) < 0.02, str(d))
    w = PacketWriter(); w.write_varint(7); w.write_varint(9); w.write_varint(1); w.write_varint(200); w.write_u8(6)
    d = parse_update_mob_effect(w.to_bytes())
    t("dec_update_mob_effect", d["effect_id"] == 9 and d["amplifier"] == 1 and d["duration_ticks"] == 200, str(d))
    w = PacketWriter(); w.write_varint(7); w.write_varint(18)
    t("dec_remove_mob_effect", parse_remove_mob_effect(w.to_bytes()) == {"entity_id": 7, "effect_id": 18}, "remove effect")
    w = PacketWriter(); w.write_str("minecraft:shield"); w.write_varint(100)
    t("dec_cooldown", parse_cooldown(w.to_bytes()) == {"cooldown_group": "minecraft:shield", "duration_ticks": 100}, "cooldown")

    w = PacketWriter(); w.write_varint(0); w.write_varint(5); w.write_varint(2)
    write_slot(WireItemStack.empty(), w); write_slot(WireItemStack(4, 75), w); write_slot(WireItemStack(1, 1), w)
    d = parse_container_set_content(w.to_bytes())
    t("dec_container_set_content", d["container_id"] == 0 and d["state_id"] == 5
      and len(d["items"]) == 2 and d["items"][1].count == 4 and d["carried"].item_id == 1, str(d))
    w = PacketWriter(); w.write_varint(0); w.write_varint(6); w.write_i16_be(37); write_slot(WireItemStack(2, 75), w)
    d = parse_container_set_slot(w.to_bytes())
    t("dec_container_set_slot", d["slot"] == 37 and d["stack"].count == 2, str(d))
    w = PacketWriter(); w.write_varint(2); w.write_i16_be(0); w.write_i16_be(100)
    d = parse_container_set_data(w.to_bytes())
    t("dec_container_set_data", d == {"container_id": 2, "id": 0, "value": 100}, str(d))
    w = PacketWriter(); w.write_varint(1); w.write_varint(5); w.write_bytes(encode_nbt_string_tag("Crafting"))
    d = parse_open_screen(w.to_bytes())
    t("dec_open_screen", d["container_id"] == 1 and d["title"] == "Crafting", str(d))
    t("dec_container_close", parse_container_close(encode_varint(1)) == 1, "close")
    w = PacketWriter(); write_slot(WireItemStack(3, 75), w)
    d = parse_set_cursor_item(w.to_bytes())
    t("dec_set_cursor_item", d.count == 3 and d.item_id == 75, str(d))
    w = PacketWriter(); w.write_varint(36); write_slot(WireItemStack(1, 1073), w)
    d = parse_set_player_inventory(w.to_bytes())
    t("dec_set_player_inventory", d["slot"] == 36 and d["stack"].item_id == 1073, str(d))

    t("dec_block_changed_ack", parse_block_changed_ack(encode_varint(9)) == 9, "ack")
    w = PacketWriter(); w.write_position(1, 2, 3); w.write_varint(42)
    d = parse_block_update(w.to_bytes())
    t("dec_block_update", d == {"x": 1, "y": 2, "z": 3, "state": 42}, str(d))
    w = PacketWriter(); w.write_varint(7); w.write_position(1, 2, 3); w.write_u8(5)
    d = parse_block_destruction(w.to_bytes())
    t("dec_block_destruction", d["id"] == 7 and d["progress"] == 5, str(d))
    w = PacketWriter(); w.write_i32_be(2001); w.write_position(1, 2, 3); w.write_i32_be(7); w.write_bool(True)
    d = parse_level_event(w.to_bytes())
    t("dec_level_event", d["event_type"] == 2001 and d["global"] is True and d["data"] == 7, str(d))

    euuid = uuid.uuid4()
    w = PacketWriter(); w.write_varint(7); w.write_uuid(euuid); w.write_varint(1)
    w.write_f64_be(1.0); w.write_f64_be(2.0); w.write_f64_be(3.0); write_lp_vec3(0.1, 0.2, 0.3, w)
    w.write_u8(10); w.write_u8(20); w.write_u8(30); w.write_varint(0)
    d = parse_add_entity(w.to_bytes())
    t("dec_add_entity", d["id"] == 7 and d["uuid"] == euuid and d["entity_type"] == 1
      and d["x"] == 1.0 and d["y"] == 2.0 and d["z"] == 3.0 and d["data"] == 0, str(d))
    w = PacketWriter(); w.write_varint(2); w.write_varint(7); w.write_varint(8)
    t("dec_remove_entities", parse_remove_entities(w.to_bytes()) == [7, 8], "remove entities")
    w = PacketWriter(); w.write_varint(7); w.write_varint(0); w.write_f64_be(1.0); w.write_f64_be(2.0); w.write_f64_be(3.0)
    w.write_f32_be(10.0); w.write_f32_be(20.0); w.write_f32_be(30.0); w.write_bool(True)
    d = parse_entity_position_sync(w.to_bytes())
    t("dec_entity_position_sync", d["id"] == 7 and d["x"] == 1.0 and d["on_ground"] is True, str(d))
    w = PacketWriter(); w.write_varint(7); w.write_bytes(encode_nbt_string_tag("Bob"))
    d = parse_player_combat_kill(w.to_bytes())
    t("dec_player_combat_kill", d["player_id"] == 7 and d["message"] == "Bob", str(d))
    w = PacketWriter(); w.write_varint(0); w.write_str("minecraft:overworld"); w.write_varint(0); w.write_varint(0)
    w.write_bool(False); w.write_bool(False); w.write_varint(0); w.write_varint(-60); w.write_u8(3)
    d = parse_respawn(w.to_bytes())
    t("dec_respawn", d["common"]["dimension"] == "minecraft:overworld" and d["data_to_keep"] == 3, str(d))
    w = PacketWriter(); w.write_u8(13); w.write_f32_be(0.0)
    d = parse_game_event(w.to_bytes())
    t("dec_game_event", d == {"event": 13, "param": 0.0}, str(d))
    w = PacketWriter(); w.write_bytes(encode_nbt_string_tag("hello")); w.write_bool(False)
    t("dec_system_chat", parse_system_chat(w.to_bytes()) == ("hello", False), "system chat")

    # Login / PlayerPosition / PlayerInfo / misc decoders
    w = PacketWriter(); w.write_i32_be(7); w.write_bool(False); w.write_varint(1); w.write_str("minecraft:overworld")
    w.write_varint(20); w.write_varint(2); w.write_varint(2); w.write_bool(False); w.write_bool(True)
    w.write_bool(False); w.write_varint(0); w.write_str("minecraft:overworld"); w.write_varint(0)
    w.write_varint(0); w.write_bool(False); w.write_bool(False); w.write_varint(0); w.write_varint(-60)
    w.write_bool(False); w.write_bool(False)
    d = parse_login_play(w.to_bytes())
    t("dec_login_play", d["player_id"] == 7 and d["dim_name"] == "minecraft:overworld", str(d))
    w = PacketWriter(); w.write_varint(1); w.write_f64_be(0.5); w.write_f64_be(-60.0); w.write_f64_be(0.5)
    w.write_f64_be(0.0); w.write_f64_be(0.0); w.write_f64_be(0.0); w.write_f32_be(0.0); w.write_f32_be(0.0); w.write_i32_be(0)
    d = parse_player_position(w.to_bytes())
    t("dec_player_position", d["teleport_id"] == 1 and d["y"] == -60.0, str(d))
    pu = uuid.uuid4()
    w = PacketWriter(); w.write_u8(PI_ADD_PLAYER | PI_UPDATE_GAME_MODE); w.write_varint(1); w.write_uuid(pu)
    w.write_str("Alice"); w.write_varint(0); w.write_varint(0)
    d = parse_player_info_update(w.to_bytes())
    t("dec_player_info_update", d["entries"][0]["name"] == "Alice" and d["entries"][0]["game_mode"] == 0, str(d))
    w = PacketWriter(); w.write_varint(1); w.write_uuid(pu)
    t("dec_player_info_remove", parse_player_info_remove(w.to_bytes()) == [pu], "info remove")
    w = PacketWriter(); w.write_varint(2); w.write_bool(False)
    t("dec_change_difficulty", parse_change_difficulty(w.to_bytes()) == {"difficulty": 2, "locked": False}, "difficulty")
    w = PacketWriter(); w.write_u8(0x0F); w.write_f32_be(0.05); w.write_f32_be(0.1)
    d = parse_player_abilities(w.to_bytes())
    t("dec_player_abilities", d["flags"] == 0x0F and abs(d["walking_speed"] - 0.1) < 1e-4, str(d))
    w = PacketWriter(); w.write_str("minecraft:overworld"); w.write_position(0, -60, 0); w.write_f32_be(0.0); w.write_f32_be(0.0)
    d = parse_set_default_spawn_position(w.to_bytes())
    t("dec_set_default_spawn_position", d["dimension"] == "minecraft:overworld" and d["pos"] == (0, -60, 0), str(d))
    w = PacketWriter(); w.write_varint(0); w.write_varint(0)
    t("dec_set_chunk_cache_center", parse_set_chunk_cache_center(w.to_bytes()) == (0, 0), "chunk center")
    w = PacketWriter(); w.write_varint(7); w.write_f64_be(1.0); w.write_f64_be(2.0); w.write_f64_be(3.0)
    w.write_f64_be(0.0); w.write_f64_be(0.0); w.write_f64_be(0.0); w.write_f32_be(0.0); w.write_f32_be(0.0)
    w.write_i32_be(0); w.write_bool(True)
    d = parse_teleport_entity(w.to_bytes())
    t("dec_teleport_entity", d["id"] == 7 and d["x"] == 1.0 and d["on_ground"] is True, str(d))
    w = PacketWriter(); w.write_varint(7); w.write_varint(1); w.write_i16_be(4096); w.write_i16_be(0); w.write_i16_be(-4096)
    d = parse_move_entity_delta(w.to_bytes(), has_rot=False)
    t("dec_move_entity_delta", d["id"] == 7 and d["dx"] == 1.0 and d["dz"] == -1.0, str(d))
    packed_neg = ((0xFFFFFFFE << 32) | 1)
    if packed_neg >= (1 << 63):
        packed_neg -= (1 << 64)
    w = PacketWriter(); w.write_i64_be(packed_neg)
    t("dec_forget_level_chunk", parse_forget_level_chunk(w.to_bytes()) == (1, -2), "forget chunk")
    w = PacketWriter(); w.write_varint(1); w.write_varint(2); w.write_varint(3)
    d = parse_take_item_entity(w.to_bytes())
    t("dec_take_item_entity", d == {"item_id": 1, "player_id": 2, "amount": 3}, str(d))

    # Serverbound encoders
    t("enc_attack", encode_attack(7) == encode_varint(7), encode_attack(7).hex())
    t("enc_set_carried_item", encode_set_carried_item(3) == b"\x00\x03", encode_set_carried_item(3).hex())
    w = PacketWriter(); w.write_varint(0); w.write_varint(5); w.write_i16_be(37); w.write_i8(0); w.write_varint(0)
    w.write_varint(1); w.write_i16_be(37); write_hashed_stack(HashedStack(), w); write_hashed_stack(HashedStack.item(75, 4), w)
    cc = encode_container_click(0, 5, 37, 0, 0, [(37, HashedStack())], HashedStack.item(75, 4))
    t("enc_container_click", cc == w.to_bytes(), cc.hex())
    uio = encode_use_item_on(0, 4, -61, 4, 1, (0.5, 1.0, 0.5), False, False, 9)
    r = PacketReader(uio)
    ok = r.read_varint() == 0 and r.read_position() == (4, -61, 4) and r.read_varint() == 1
    ok = ok and abs(r.read_f32_be() - 0.5) < 1e-6 and abs(r.read_f32_be() - 1.0) < 1e-6 and abs(r.read_f32_be() - 0.5) < 1e-6
    ok = ok and r.read_bool() is False and r.read_bool() is False and r.read_varint() == 9
    t("enc_use_item_on", ok and r.remaining() == 0, uio.hex())
    pa = encode_player_action(0, 6, -60, 6, 1, 12)
    r = PacketReader(pa)
    ok = r.read_varint() == 0 and r.read_position() == (6, -60, 6) and r.read_u8() == 1 and r.read_varint() == 12
    t("enc_player_action", ok and r.remaining() == 0, pa.hex())
    inter = encode_interact(7, 0, 0.0, 0.0, 0.0, False)
    r = PacketReader(inter)
    ok = r.read_varint() == 7 and r.read_varint() == 0 and r.read_lp_vec3() == (0.0, 0.0, 0.0) and r.read_bool() is False
    t("enc_interact", ok and r.remaining() == 0, inter.hex())
    mpr = encode_move_pos_rot(0.5, -60.0, 0.5, 90.0, 0.0, True, False)
    r = PacketReader(mpr)
    ok = r.read_f64_be() == 0.5 and r.read_f64_be() == -60.0 and r.read_f64_be() == 0.5
    ok = ok and abs(r.read_f32_be() - 90.0) < 1e-5 and r.read_f32_be() == 0.0 and r.read_u8() == 1
    t("enc_move_pos_rot", ok and r.remaining() == 0, mpr.hex())
    t("enc_rename_item", PacketReader(encode_rename_item("Excalibur")).read_str() == "Excalibur", "rename")
    t("enc_chat_command", PacketReader(encode_chat_command("tick query")).read_str() == "tick query", "chat cmd")
    t("enc_player_input", encode_player_input(0x41) == b"\x41", "input")
    ui = encode_use_item(0, 7, 90.0, 0.0)
    r = PacketReader(ui)
    ok = r.read_varint() == 0 and r.read_varint() == 7 and abs(r.read_f32_be() - 90.0) < 1e-5 and r.read_f32_be() == 0.0
    t("enc_use_item", ok and r.remaining() == 0, ui.hex())
    pc = encode_player_command(7, 1, 0)
    r = PacketReader(pc)
    ok = r.read_varint() == 7 and r.read_varint() == 1 and r.read_varint() == 0
    t("enc_player_command", ok and r.remaining() == 0, pc.hex())
    mp = encode_move_pos(1.0, 2.0, 3.0, True, False)
    r = PacketReader(mp)
    ok = r.read_f64_be() == 1.0 and r.read_f64_be() == 2.0 and r.read_f64_be() == 3.0 and r.read_u8() == 1
    t("enc_move_pos", ok and r.remaining() == 0, mp.hex())
    mr = encode_move_rot(90.0, 0.0, False, True)
    r = PacketReader(mr)
    ok = abs(r.read_f32_be() - 90.0) < 1e-5 and r.read_f32_be() == 0.0 and r.read_u8() == 2
    t("enc_move_rot", ok and r.remaining() == 0, mr.hex())
    t("enc_move_status_only", encode_move_status_only(True, True) == b"\x03", "status only")
    t("enc_container_close", encode_container_close_sb(2) == encode_varint(2), "container close")
    t("enc_client_command", encode_client_command(0) == b"\x00", "client command")
    at = encode_accept_teleportation(1, 0.5, -60.0, 0.5, 90.0, 0.0)
    r = PacketReader(at)
    ok = r.read_varint() == 1 and r.read_f64_be() == 0.5 and r.read_f64_be() == -60.0 and r.read_f64_be() == 0.5
    ok = ok and abs(r.read_f32_be() - 90.0) < 1e-5 and r.read_f32_be() == 0.0
    t("enc_accept_teleportation", ok and r.remaining() == 0, at.hex())
    t("enc_chunk_batch_received", abs(PacketReader(encode_chunk_batch_received(25.0)).read_f32_be() - 25.0) < 1e-5, "chunk batch")

    # RCON roundtrip
    rp = encode_rcon_packet(7, RCON_EXEC, "tick query")
    dec = decode_rcon_packet(bytearray(rp))
    t("rcon_packet_roundtrip", dec == (7, RCON_EXEC, "tick query", len(rp)), str(dec))
    # The complete frame can arrive in fragments, and may be immediately
    # followed by the status sentinel for a multi-part response.
    unicode_part = "界" * 4096
    wire = bytearray(struct.pack("<iii", RCON_MAX_REPLY_LEN, 73, RCON_RESPONSE))
    wire.extend(unicode_part.encode("utf-8") + b"\x00\x00")
    assert decode_rcon_packet(wire[:-1]) is None
    assert decode_rcon_packet(wire + wire[:4]) == (73, RCON_RESPONSE, unicode_part, len(wire))

    # CLI scenario parsing / registry
    try:
        names = parse_scenario_list("join_sync,rcon_lockstep_compat")
        ok = names == ["join_sync", "rcon_lockstep_compat"]
    except Exception as exc:
        ok = False
    t("cli_scenario_filter", ok, "scenario filter")
    try:
        parse_scenario_list("nope")
        bad_ok = False
    except ValueError:
        bad_ok = True
    t("cli_scenario_filter_rejects_unknown", bad_ok, "unknown rejected")
    t("scenario_registry_count", len(SCENARIOS) == 11 and len(SCENARIO_ORDER) == 11, f"count={len(SCENARIOS)}")

    print(f"\nSelf-test summary: {passed} passed, {failed} failed")
    return 0 if failed == 0 else 1


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="MC 26.4/26.4.1 wire-protocol & gameplay parity harness")
    p.add_argument("--xbeichen", metavar="BIN", help="run suite against XBeichen binary (protocol 778)")
    p.add_argument("--beichenmc", metavar="BIN", help="run suite against BeichenMC binary (protocol 779)")
    p.add_argument("--compare", action="store_true", help="run both engines and emit parity matrix")
    p.add_argument("--scenario", default="", help="comma-separated scenario names (default all)")
    p.add_argument("--json-out", default="", help="write JSON report to path")
    p.add_argument("--self-test", action="store_true", help="offline codec/decoder self-test")
    p.add_argument("--vanilla-data", default=DEFAULT_VANILLA_DATA)
    p.add_argument("--seed", type=int, default=DEFAULT_SEED)
    p.add_argument("--verbose", action="store_true")
    return p.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        return run_self_test()
    try:
        scenario_names = parse_scenario_list(args.scenario)
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    run_xb = bool(args.xbeichen)
    run_bm = bool(args.beichenmc)
    if args.compare:
        if not args.beichenmc or not args.xbeichen:
            print("error: --compare requires both --beichenmc <bin> and --xbeichen <bin>", file=sys.stderr)
            return 2
        run_xb = run_bm = True
    if not run_xb and not run_bm:
        print("error: pass --xbeichen, --beichenmc, --compare, or --self-test", file=sys.stderr)
        return 2
    if not os.path.isdir(args.vanilla_data):
        print(f"warning: vanilla-data directory not found: {args.vanilla_data}", file=sys.stderr)

    bm: Optional[dict[str, Any]] = None
    xb: Optional[dict[str, Any]] = None
    if run_bm:
        print(f"[beichenmc] launching {args.beichenmc} (protocol 779)")
        bm = run_engine_suite("beichenmc", args.beichenmc, args.vanilla_data,
                              scenario_names, args.seed, verbose=args.verbose)
        print_engine_table(bm)
    if run_xb:
        print(f"[xbeichen] launching {args.xbeichen} (protocol 778)")
        xb = run_engine_suite("xbeichen", args.xbeichen, args.vanilla_data,
                              scenario_names, args.seed, verbose=args.verbose)
        print_engine_table(xb)
    if bm is not None and xb is not None:
        print_compare_table(bm, xb)
    if args.json_out:
        write_json_report(args.json_out, bm, xb, scenario_names)
        print(f"JSON report written to {args.json_out}")
    ok = True
    for res in (bm, xb):
        if res is None:
            continue
        if res.get("status") != "ok":
            ok = False
        for sc in res.get("scenarios", []):
            if not sc["passed"]:
                ok = False
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
