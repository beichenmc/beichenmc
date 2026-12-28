#!/usr/bin/env python3
"""Stage 2 end-to-end verification suite for XBeichen (MC 26.4 / protocol 778).

Stdlib-only, event-driven (zero-sleep) verification covering:
  1. EULA gate refusal & eula=true clean startup
  2. Status ping/pong & protocol version mismatch rejection
  3. Velocity Modern Forwarding v4 HMAC security (negative + 2-player positive)
  4. Multi-player interaction (PlayerInfoUpdate, AddEntity, movement sync, chat, disconnect)
  5. Source RCON authentication, list, say, tps, and graceful stop
  6. Optional live beichenmc-proxy -> xbeichen end-to-end check (--proxy-bin)

Use --self-test to verify all wire codecs offline with no server binary needed.
"""

from __future__ import annotations

import argparse
import hashlib
import hmac
import json
import os
import re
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
from typing import Any, Callable, Optional

# ---------------------------------------------------------------------------
# Protocol 778 (MC 26.4) Constants
# ---------------------------------------------------------------------------

PROTOCOL_VERSION = 778
VERSION_NAME = "26.4"

INTENT_STATUS = 1
INTENT_LOGIN = 2

HANDSHAKE_SB_INTENTION = 0

STATUS_CB_STATUS_RESPONSE = 0
STATUS_CB_PONG_RESPONSE = 1
STATUS_SB_STATUS_REQUEST = 0
STATUS_SB_PING_REQUEST = 1

LOGIN_CB_DISCONNECT = 0
LOGIN_CB_KEY = 1
LOGIN_CB_LOGIN_FINISHED = 2
LOGIN_CB_SETUP_COMPRESSION = 3
LOGIN_CB_CUSTOM_QUERY = 4
LOGIN_CB_COOKIE_REQUEST = 5

LOGIN_SB_HELLO = 0
LOGIN_SB_CUSTOM_QUERY_ANSWER = 2
LOGIN_SB_LOGIN_ACKNOWLEDGED = 3

CONNECTION_OPT_ENCRYPTION = 1
CONNECTION_OPT_COMPRESSION = 2

VELOCITY_CHANNEL = "velocity:player_info"
VELOCITY_VERSION_MODERN_LAZY_SESSION = 4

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

PLAY_CB_ADD_ENTITY = 1
PLAY_CB_BLOCK_UPDATE = 9
PLAY_CB_CHANGE_DIFFICULTY = 11
PLAY_CB_CHUNK_BATCH_FINISHED = 12
PLAY_CB_CHUNK_BATCH_START = 13
PLAY_CB_DISCONNECT = 33
PLAY_CB_ENTITY_POSITION_SYNC = 36
PLAY_CB_FORGET_LEVEL_CHUNK = 39
PLAY_CB_GAME_EVENT = 40
PLAY_CB_KEEP_ALIVE = 46
PLAY_CB_LEVEL_CHUNK_WITH_LIGHT = 47
PLAY_CB_LOGIN = 51
PLAY_CB_MOVE_ENTITY_POS = 55
PLAY_CB_MOVE_ENTITY_POS_ROT = 56
PLAY_CB_MOVE_ENTITY_ROT = 58
PLAY_CB_PLAYER_ABILITIES = 66
PLAY_CB_PLAYER_INFO_REMOVE = 71
PLAY_CB_PLAYER_INFO_UPDATE = 72
PLAY_CB_PLAYER_POSITION = 74
PLAY_CB_REMOVE_ENTITIES = 79
PLAY_CB_ROTATE_HEAD = 86
PLAY_CB_SECTION_BLOCKS_UPDATE = 87
PLAY_CB_SET_CHUNK_CACHE_CENTER = 97
PLAY_CB_SET_DEFAULT_SPAWN_POSITION = 100
PLAY_CB_SET_HELD_SLOT = 108
PLAY_CB_DISGUISED_CHAT = 34
PLAY_CB_PLAYER_CHAT = 67
PLAY_CB_SYSTEM_CHAT = 125
PLAY_CB_TELEPORT_ENTITY = 129

PLAY_SB_ACCEPT_TELEPORTATION = 0
PLAY_SB_CHAT_COMMAND = 7
PLAY_SB_CHAT = 9
PLAY_SB_CHUNK_BATCH_RECEIVED = 11
PLAY_SB_KEEP_ALIVE = 28
PLAY_SB_MOVE_PLAYER_POS = 30
PLAY_SB_MOVE_PLAYER_POS_ROT = 31
PLAY_SB_MOVE_PLAYER_ROT = 32
PLAY_SB_MOVE_PLAYER_STATUS_ONLY = 33
PLAY_SB_PLAYER_LOADED = 44

PI_ADD_PLAYER = 1 << 0
PI_INITIALIZE_CHAT = 1 << 1
PI_UPDATE_GAME_MODE = 1 << 2
PI_UPDATE_LISTED = 1 << 3
PI_UPDATE_LATENCY = 1 << 4
PI_UPDATE_DISPLAY_NAME = 1 << 5
PI_UPDATE_LIST_ORDER = 1 << 6
PI_UPDATE_HAT = 1 << 7

RCON_AUTH = 3
RCON_AUTH_RESPONSE = 2
RCON_EXEC = 2
RCON_RESPONSE = 0
RCON_MIN_PACKET_LEN = 10
RCON_MAX_PACKET_LEN = 4110
# Server responses are split at 4096 UTF-16 code units, not bytes. A BMP
# scalar may occupy three UTF-8 bytes; the envelope remains ten bytes.
RCON_MAX_REPLY_LEN = 4096 * 3 + RCON_MIN_PACKET_LEN

OVERWORLD_SECTIONS = 24
LIGHT_LAYER_BYTES = 2048
MAX_PACKET_BYTES = 2_097_152
MAX_UNCOMPRESSED_BYTES = 8_388_608

READY_RE = re.compile(
    r"^READY\s+port=(\d+)\s+rcon_port=(\d+)\s+forwarding=(\S+)\s+vanilla_data=(\S+)\s*$"
)
PROXY_READY_RE = re.compile(r"Listening on /")

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
DEFAULT_VANILLA_DATA = os.environ.get("XBEICHEN_VANILLA_DATA") or (
    os.path.join(REPO_ROOT, "vanilla-data")
    if os.path.isdir(os.path.join(REPO_ROOT, "vanilla-data"))
    else os.path.abspath(os.path.join(REPO_ROOT, "..", "beichen", "beichenmc", "vanilla-data"))
)
DEFAULT_SERVER_BIN = os.path.join(REPO_ROOT, "build", "xbeichen")
TEST_VELOCITY_SECRET = "test-vel-secret-264"
TEST_RCON_PASSWORD = "xb_secret"


class E2EError(AssertionError):
    """Raised when an E2E protocol or behavioral assertion fails."""


# ---------------------------------------------------------------------------
# Low-level Wire Primitives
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


def try_decode_varint(
    buf: bytes | bytearray, pos: int = 0, max_bytes: int = 5
) -> Optional[tuple[int, int]]:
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
    """Exact Minecraft offline UUIDv3: MD5('OfflinePlayer:' + name) with v3/RFC4122 bits."""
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
    """Decode Java Modified UTF-8 (handles 2-byte NUL and 3-byte surrogate pairs)."""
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
                raise ValueError("truncated MUTF-8 2-byte sequence")
            b1 = raw[i + 1]
            cp = ((b0 & 0x1F) << 6) | (b1 & 0x3F)
            out.append(cp)
            i += 2
        elif (b0 & 0xF0) == 0xE0:
            if i + 2 >= n:
                raise ValueError("truncated MUTF-8 3-byte sequence")
            b1 = raw[i + 1]
            b2 = raw[i + 2]
            cp = ((b0 & 0x0F) << 12) | ((b1 & 0x3F) << 6) | (b2 & 0x3F)
            if 0xD800 <= cp <= 0xDBFF and i + 5 < n and raw[i + 3] == 0xED:
                b4 = raw[i + 4]
                b5 = raw[i + 5]
                low = ((raw[i + 3] & 0x0F) << 12) | ((b4 & 0x3F) << 6) | (b5 & 0x3F)
                if 0xDC00 <= low <= 0xDFFF:
                    full = 0x10000 + ((cp - 0xD800) << 10) + (low - 0xDC00)
                    out.append(full)
                    i += 6
                    continue
            out.append(cp)
            i += 3
        else:
            raise ValueError(f"invalid MUTF-8 lead byte 0x{b0:02x}")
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
            raise EOFError(
                f"need {n} bytes at pos {self.pos}, only {self.remaining()} remaining"
            )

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
        val, next_pos = decode_varint(self.data, self.pos)
        self.pos = next_pos
        return val

    def read_varlong(self) -> int:
        val, next_pos = decode_varlong(self.data, self.pos)
        self.pos = next_pos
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
            raise ValueError(f"invalid string byte length {byte_len}")
        return self.read_bytes(byte_len).decode("utf-8")

    def read_byte_array(self) -> bytes:
        n = self.read_varint()
        if n < 0:
            raise ValueError(f"negative byte array length {n}")
        return self.read_bytes(n)

    def read_bitset(self) -> bytes:
        return self.read_byte_array()

    def read_position(self) -> tuple[int, int, int]:
        return unpack_block_pos(self.read_i64_be())

    def read_varint_array(self) -> list[int]:
        n = self.read_varint()
        if n < 0:
            raise ValueError(f"negative varint array length {n}")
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
            length = self.read_i32_be()
            if length < 0:
                raise ValueError(f"negative NBT byte array len {length}")
            return self.read_bytes(length)
        if tag_id == 8:
            length = self.read_u16_be()
            return decode_mutf8(self.read_bytes(length))
        if tag_id == 9:
            elem_type = self.read_u8()
            length = self.read_i32_be()
            if length < 0:
                raise ValueError(f"negative NBT list len {length}")
            return [self.read_nbt_payload(elem_type) for _ in range(length)]
        if tag_id == 10:
            comp: dict[str, Any] = {}
            while True:
                tid = self.read_u8()
                if tid == 0:
                    break
                name_len = self.read_u16_be()
                name = decode_mutf8(self.read_bytes(name_len))
                comp[name] = self.read_nbt_payload(tid)
            return comp
        if tag_id == 11:
            length = self.read_i32_be()
            if length < 0:
                raise ValueError(f"negative NBT int array len {length}")
            return [self.read_i32_be() for _ in range(length)]
        if tag_id == 12:
            length = self.read_i32_be()
            if length < 0:
                raise ValueError(f"negative NBT long array len {length}")
            return [self.read_i64_be() for _ in range(length)]
        raise ValueError(f"unknown NBT tag id {tag_id}")

    def read_nbt_network_tag(self) -> Any:
        """Read MC 1.20.2+/26.4 rootless network NBT tag."""
        tag_id = self.read_u8()
        return self.read_nbt_payload(tag_id)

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
    """Flatten a decoded NBT TextComponent (str or compound) into plain text."""
    if obj is None:
        return ""
    if isinstance(obj, str):
        return obj
    if isinstance(obj, dict):
        parts = []
        t = obj.get("text")
        if isinstance(t, str):
            parts.append(t)
        extra = obj.get("extra")
        if isinstance(extra, list):
            for item in extra:
                parts.append(text_component_plain(item))
        return "".join(parts)
    if isinstance(obj, list):
        return "".join(text_component_plain(x) for x in obj)
    return str(obj)


# ---------------------------------------------------------------------------
# Framing & Compression (MC 26.4 VarInt21 + zlib threshold)
# ---------------------------------------------------------------------------


def frame_packet(packet_id: int, payload: bytes, compression_threshold: int = -1) -> bytes:
    raw = encode_varint(packet_id) + payload
    if compression_threshold < 0:
        if len(raw) >= MAX_PACKET_BYTES:
            raise ValueError(f"packet too large: {len(raw)}")
        return encode_varint(len(raw)) + raw
    if len(raw) < compression_threshold:
        body = b"\x00" + raw
        if len(body) >= MAX_PACKET_BYTES:
            raise ValueError(f"packet too large: {len(body)}")
        return encode_varint(len(body)) + body
    compressed = zlib.compress(raw, level=2)
    body = encode_varint(len(raw)) + compressed
    if len(body) >= MAX_PACKET_BYTES:
        raise ValueError(f"compressed packet too large: {len(body)}")
    return encode_varint(len(body)) + body


def try_unframe_packet(
    buf: bytearray, compression_threshold: int = -1
) -> Optional[tuple[int, bytes, int]]:
    res = try_decode_varint(buf, 0, max_bytes=3)
    if res is None:
        return None
    frame_len, body_start = res
    if frame_len < 0 or frame_len >= MAX_PACKET_BYTES:
        raise ValueError(f"invalid frame length {frame_len}")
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
        raise ValueError(f"invalid uncompressed length {data_len}")
    if data_len < compression_threshold:
        raise ValueError(
            f"compressed packet declared length {data_len} < threshold {compression_threshold}"
        )
    raw = zlib.decompress(body[after_dl:])
    if len(raw) != data_len:
        raise ValueError(f"decompressed length mismatch: got {len(raw)}, expected {data_len}")
    pkt_id, payload_start = decode_varint(raw, 0)
    return pkt_id, raw[payload_start:], body_end


# ---------------------------------------------------------------------------
# Velocity Modern Forwarding v4
# ---------------------------------------------------------------------------


def build_modern_forwarding_payload(
    secret: bytes | str,
    requested_version: int,
    client_ip: str,
    player_uuid: uuid.UUID,
    username: str,
    properties: list[tuple[str, str, Optional[str]]] | None = None,
) -> bytes:
    """Byte-exact match to beichen-proxy/src/forwarding.rs and xb_proto/velocity.blood."""
    secret_bytes = secret.encode("utf-8") if isinstance(secret, str) else secret
    negotiated = VELOCITY_VERSION_MODERN_LAZY_SESSION if requested_version >= 4 else 1
    props = properties or []

    w = PacketWriter()
    w.write_varint(negotiated)
    w.write_str(client_ip)
    w.write_uuid(player_uuid)
    w.write_str(username)
    w.write_varint(len(props))
    for name, value, sig in props:
        w.write_str(name)
        w.write_str(value)
        if sig is not None:
            w.write_bool(True)
            w.write_str(sig)
        else:
            w.write_bool(False)
    data = w.to_bytes()
    mac = hmac.new(secret_bytes, data, hashlib.sha256).digest()
    return mac + data


# ---------------------------------------------------------------------------
# MC 26.4 Packet Decoders & Validators
# ---------------------------------------------------------------------------


def decode_profile_properties(r: PacketReader) -> list[tuple[str, str, Optional[str]]]:
    count = r.read_varint()
    if count < 0 or count > 16:
        raise E2EError(f"invalid profile property count: {count}")
    out = []
    for _ in range(count):
        name = r.read_str(64)
        value = r.read_str(32767)
        has_sig = r.read_bool()
        sig = r.read_str(1024) if has_sig else None
        out.append((name, value, sig))
    return out


def parse_registry_data(payload: bytes) -> tuple[str, list[tuple[str, Any]]]:
    r = PacketReader(payload)
    reg_id = r.read_str()
    count = r.read_varint()
    if count < 0:
        raise E2EError(f"RegistryData {reg_id}: negative entry count {count}")
    entries = []
    for _ in range(count):
        entry_id = r.read_str()
        has_data = r.read_bool()
        data = r.read_nbt_network_tag() if has_data else None
        entries.append((entry_id, data))
    if r.remaining() != 0:
        raise E2EError(f"RegistryData {reg_id}: {r.remaining()} trailing bytes")
    return reg_id, entries


def parse_update_tags(payload: bytes) -> dict[str, dict[str, list[int]]]:
    r = PacketReader(payload)
    reg_count = r.read_varint()
    if reg_count < 0:
        raise E2EError(f"UpdateTags: negative registry count {reg_count}")
    out: dict[str, dict[str, list[int]]] = {}
    for _ in range(reg_count):
        reg_name = r.read_str()
        tag_count = r.read_varint()
        if tag_count < 0:
            raise E2EError(f"UpdateTags {reg_name}: negative tag count {tag_count}")
        tags: dict[str, list[int]] = {}
        for _ in range(tag_count):
            tag_name = r.read_str()
            ids = r.read_varint_array()
            tags[tag_name] = ids
        out[reg_name] = tags
    if r.remaining() != 0:
        raise E2EError(f"UpdateTags: {r.remaining()} trailing bytes")
    return out


def _packed_long_count(bits: int, entry_count: int) -> int:
    values_per_long = 64 // bits
    return (entry_count + values_per_long - 1) // values_per_long


def _parse_paletted_container(r: PacketReader, is_block: bool) -> dict[str, Any]:
    bits = r.read_u8()
    if bits == 0:
        val = r.read_varint()
        return {"mode": "single", "bits": 0, "value": val}
    # 26.4 packs 4096 entries in both containers. Biomes start at one
    # bit, but share the same eight-bit maximum local palette as blocks.
    if is_block and bits < 4:
        raise E2EError(f"invalid local block width {bits}")
    if bits <= 8:
        palette_len = r.read_varint()
        if palette_len < 0:
            raise E2EError(f"negative palette len {palette_len}")
        palette = [r.read_varint() for _ in range(palette_len)]
        longs = _packed_long_count(bits, 4096)
        r.read_bytes(longs * 8)
        return {"mode": "indirect", "bits": bits, "palette_len": palette_len, "palette": palette, "longs": longs}
    longs = _packed_long_count(bits, 4096)
    r.read_bytes(longs * 8)
    return {"mode": "direct", "bits": bits, "longs": longs}


def parse_level_chunk_with_light(
    payload: bytes, expected_sections: int = OVERWORLD_SECTIONS
) -> dict[str, Any]:
    """Fully parse and validate MC 26.4 LevelChunkWithLight (packet ID 47)."""
    r = PacketReader(payload)
    chunk_x = r.read_i32_be()
    chunk_z = r.read_i32_be()

    hm_count = r.read_varint()
    if hm_count < 0 or hm_count > 16:
        raise E2EError(f"chunk ({chunk_x},{chunk_z}): invalid heightmap count {hm_count}")
    heightmaps = []
    for _ in range(hm_count):
        hm_type = r.read_varint()
        long_count = r.read_varint()
        if long_count < 0 or long_count > 128:
            raise E2EError(f"chunk ({chunk_x},{chunk_z}): invalid heightmap long_count {long_count}")
        r.read_bytes(long_count * 8)
        heightmaps.append((hm_type, long_count))

    sections_byte_len = r.read_varint()
    if sections_byte_len < 0:
        raise E2EError(f"chunk ({chunk_x},{chunk_z}): negative sections_byte_len")
    sec_bytes = r.read_bytes(sections_byte_len)
    sr = PacketReader(sec_bytes)
    sections = []
    for si in range(expected_sections):
        non_empty = sr.read_u16_be()
        fluid_count = sr.read_u16_be()
        blocks = _parse_paletted_container(sr, is_block=True)
        biomes = _parse_paletted_container(sr, is_block=False)
        sections.append((non_empty, fluid_count, blocks, biomes))
    if sr.remaining() != 0:
        raise E2EError(
            f"chunk ({chunk_x},{chunk_z}): {sr.remaining()} trailing bytes in section buffer"
        )

    be_count = r.read_varint()
    if be_count < 0 or be_count > 65536:
        raise E2EError(f"chunk ({chunk_x},{chunk_z}): invalid block entity count {be_count}")
    for _ in range(be_count):
        _packed_xz = r.read_u8()
        _y = r.read_i16_be()
        _be_type = r.read_varint()
        _nbt = r.read_nbt_network_tag()

    sky_mask = r.read_bitset()
    block_mask = r.read_bitset()
    empty_sky_mask = r.read_bitset()
    empty_block_mask = r.read_bitset()

    sky_light_count = r.read_varint()
    if sky_light_count < 0:
        raise E2EError(f"chunk ({chunk_x},{chunk_z}): negative sky_light_count")
    for _ in range(sky_light_count):
        arr = r.read_byte_array()
        if len(arr) != LIGHT_LAYER_BYTES:
            raise E2EError(
                f"chunk ({chunk_x},{chunk_z}): sky light array len {len(arr)} != {LIGHT_LAYER_BYTES}"
            )

    block_light_count = r.read_varint()
    if block_light_count < 0:
        raise E2EError(f"chunk ({chunk_x},{chunk_z}): negative block_light_count")
    for _ in range(block_light_count):
        arr = r.read_byte_array()
        if len(arr) != LIGHT_LAYER_BYTES:
            raise E2EError(
                f"chunk ({chunk_x},{chunk_z}): block light array len {len(arr)} != {LIGHT_LAYER_BYTES}"
            )

    if r.remaining() != 0:
        raise E2EError(
            f"chunk ({chunk_x},{chunk_z}): {r.remaining()} trailing bytes in LevelChunkWithLight"
        )

    return {
        "x": chunk_x,
        "z": chunk_z,
        "heightmaps": heightmaps,
        "section_count": len(sections),
        "sections_byte_len": sections_byte_len,
        "sky_mask": sky_mask,
        "block_mask": block_mask,
        "empty_sky_mask": empty_sky_mask,
        "empty_block_mask": empty_block_mask,
        "sky_light_count": sky_light_count,
        "block_light_count": block_light_count,
    }


def parse_login_finished(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    player_uuid = r.read_uuid()
    name = r.read_str(16)
    props = decode_profile_properties(r)
    session_id = r.read_uuid()
    options = r.read_u8()
    if r.remaining() != 0:
        raise E2EError(f"LoginFinished: {r.remaining()} trailing bytes")
    return {
        "uuid": player_uuid,
        "name": name,
        "properties": props,
        "session_id": session_id,
        "options": options,
    }


def parse_login_play(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    player_id = r.read_i32_be()
    hardcore = r.read_bool()
    level_count = r.read_varint()
    levels = [r.read_str() for _ in range(level_count)]
    max_players = r.read_varint()
    chunk_radius = r.read_varint()
    sim_distance = r.read_varint()
    reduced_debug = r.read_bool()
    show_death = r.read_bool()
    limited_crafting = r.read_bool()
    dim_type = r.read_varint()
    dim_name = r.read_str()
    game_type = r.read_varint()
    prev_game_type_raw = r.read_varint()
    is_flat = r.read_bool()
    has_death = r.read_bool()
    if has_death:
        _death_dim = r.read_str()
        _death_pos = r.read_position()
    portal_cooldown = r.read_varint()
    sea_level = r.read_varint()
    online_mode = r.read_bool()
    enforces_secure_chat = r.read_bool()
    if r.remaining() != 0:
        raise E2EError(f"Play Login: {r.remaining()} trailing bytes")
    return {
        "player_id": player_id,
        "hardcore": hardcore,
        "levels": levels,
        "max_players": max_players,
        "chunk_radius": chunk_radius,
        "sim_distance": sim_distance,
        "dim_type": dim_type,
        "dim_name": dim_name,
        "game_type": game_type,
        "prev_game_type": None if prev_game_type_raw <= 0 else prev_game_type_raw - 1,
        "is_flat": is_flat,
        "portal_cooldown": portal_cooldown,
        "sea_level": sea_level,
        "online_mode": online_mode,
        "enforces_secure_chat": enforces_secure_chat,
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
    if r.remaining() != 0:
        raise E2EError(f"PlayerPosition: {r.remaining()} trailing bytes")
    return {
        "teleport_id": teleport_id,
        "x": x,
        "y": y,
        "z": z,
        "dx": dx,
        "dy": dy,
        "dz": dz,
        "y_rot": y_rot,
        "x_rot": x_rot,
        "relatives": relatives,
    }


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
    if r.remaining() != 0:
        raise E2EError(f"AddEntity: {r.remaining()} trailing bytes")
    return {
        "id": eid,
        "uuid": euuid,
        "entity_type": etype,
        "x": x,
        "y": y,
        "z": z,
        "vx": vx,
        "vy": vy,
        "vz": vz,
        "x_rot": x_rot,
        "y_rot": y_rot,
        "y_head_rot": y_head_rot,
        "data": data,
    }


def parse_player_info_update(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    mask = r.read_u8()
    count = r.read_varint()
    entries = []
    for _ in range(count):
        pid = r.read_uuid()
        name = ""
        props: list[tuple[str, str, Optional[str]]] = []
        game_mode = None
        listed = None
        latency = None
        display_name = None
        list_order = None
        show_hat = None
        if mask & PI_ADD_PLAYER:
            name = r.read_str(16)
            props = decode_profile_properties(r)
        if mask & PI_INITIALIZE_CHAT:
            has_chat = r.read_bool()
            if has_chat:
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
            list_order = r.read_varint()
        if mask & PI_UPDATE_HAT:
            show_hat = r.read_bool()
        entries.append(
            {
                "uuid": pid,
                "name": name,
                "properties": props,
                "game_mode": game_mode,
                "listed": listed,
                "latency": latency,
                "display_name": display_name,
                "list_order": list_order,
                "show_hat": show_hat,
            }
        )
    if r.remaining() != 0:
        raise E2EError(f"PlayerInfoUpdate: {r.remaining()} trailing bytes")
    return {"mask": mask, "entries": entries}


def parse_entity_position_sync(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    eid = r.read_varint()
    kind = r.read_varint()
    if kind == 1:
        count = r.read_varint()
        steps = []
        for _ in range(count):
            sx, sy, sz = r.read_f64_be(), r.read_f64_be(), r.read_f64_be()
            tick_offset = r.read_varint()
            steps.append((sx, sy, sz, tick_offset))
        _start_imm = r.read_bool()
        x, y, z = steps[-1][0], steps[-1][1], steps[-1][2]
    else:
        x, y, z = r.read_f64_be(), r.read_f64_be(), r.read_f64_be()
    y_rot = r.read_f32_be()
    x_rot = r.read_f32_be()
    y_head_rot = r.read_f32_be()
    on_ground = r.read_bool()
    if r.remaining() != 0:
        raise E2EError(f"EntityPositionSync: {r.remaining()} trailing bytes")
    return {
        "id": eid,
        "x": x,
        "y": y,
        "z": z,
        "y_rot": y_rot,
        "x_rot": x_rot,
        "y_head_rot": y_head_rot,
        "on_ground": on_ground,
    }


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
        _start_imm = r.read_bool()
        xa = ya = za = 0
        for _ in range(step_count):
            _ticks = r.read_varint()
            xa += r.read_i16_be()
            ya += r.read_i16_be()
            za += r.read_i16_be()
    y_rot = r.read_u8() if has_rot else None
    x_rot = r.read_u8() if has_rot else None
    if r.remaining() != 0:
        raise E2EError(f"MoveEntity*: {r.remaining()} trailing bytes")
    return {
        "id": eid,
        "dx": xa / 4096.0,
        "dy": ya / 4096.0,
        "dz": za / 4096.0,
        "y_rot": y_rot,
        "x_rot": x_rot,
        "on_ground": on_ground,
    }


def parse_teleport_entity(payload: bytes) -> dict[str, Any]:
    r = PacketReader(payload)
    eid = r.read_varint()
    x, y, z = r.read_f64_be(), r.read_f64_be(), r.read_f64_be()
    dx, dy, dz = r.read_f64_be(), r.read_f64_be(), r.read_f64_be()
    y_rot = r.read_f32_be()
    x_rot = r.read_f32_be()
    relatives = r.read_i32_be()
    on_ground = r.read_bool()
    if r.remaining() != 0:
        raise E2EError(f"TeleportEntity: {r.remaining()} trailing bytes")
    return {
        "id": eid,
        "x": x,
        "y": y,
        "z": z,
        "dx": dx,
        "dy": dy,
        "dz": dz,
        "y_rot": y_rot,
        "x_rot": x_rot,
        "relatives": relatives,
        "on_ground": on_ground,
    }


def parse_system_chat(payload: bytes) -> tuple[str, bool]:
    r = PacketReader(payload)
    text = text_component_plain(r.read_nbt_network_tag())
    overlay = r.read_bool()
    if r.remaining() != 0:
        raise E2EError(f"SystemChat: {r.remaining()} trailing bytes")
    return text, overlay


def parse_disguised_chat(payload: bytes) -> tuple[str, bool]:
    r = PacketReader(payload)
    msg = text_component_plain(r.read_nbt_network_tag())
    _chat_type_id = r.read_varint()
    sender_name = text_component_plain(r.read_nbt_network_tag())
    if r.read_bool():
        _target = r.read_nbt_network_tag()
    return f"[{sender_name}] {msg}", False


def parse_player_chat(payload: bytes) -> tuple[str, bool]:
    r = PacketReader(payload)
    _global_idx = r.read_varint()
    _sender = r.read_uuid()
    _index = r.read_varint()
    if r.read_bool():
        r.read_bytes(256)
    content = r.read_str()
    _timestamp = r.read_i64_be()
    _salt = r.read_i64_be()
    prev_count = r.read_varint()
    for _ in range(prev_count):
        mid = r.read_varint()
        if mid == 0:
            r.read_bytes(256)
    if r.read_bool():
        _unsigned = r.read_nbt_network_tag()
    filter_type = r.read_varint()
    if filter_type == 2:
        n_longs = r.read_varint()
        for _ in range(n_longs):
            _ = r.read_i64_be()
    _chat_type_id = r.read_varint()
    sender_name = text_component_plain(r.read_nbt_network_tag())
    if r.read_bool():
        _target = r.read_nbt_network_tag()
    return f"<{sender_name}> {content}", False


def parse_remove_entities(payload: bytes) -> list[int]:
    r = PacketReader(payload)
    ids = r.read_varint_array()
    if r.remaining() != 0:
        raise E2EError(f"RemoveEntities: {r.remaining()} trailing bytes")
    return ids


def parse_player_info_remove(payload: bytes) -> list[uuid.UUID]:
    r = PacketReader(payload)
    count = r.read_varint()
    ids = [r.read_uuid() for _ in range(count)]
    if r.remaining() != 0:
        raise E2EError(f"PlayerInfoRemove: {r.remaining()} trailing bytes")
    return ids


# ---------------------------------------------------------------------------
# Source RCON Codec & Client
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
        raise ValueError(f"RCON bad packet length {pkt_len}")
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
            raise E2EError(
                f"RCON unexpected response for {command!r}: id={resp_id} (expected {req_id}), kind={kind}"
            )
        return body


# ---------------------------------------------------------------------------
# Event-Driven MC 26.4 TCP Client
# ---------------------------------------------------------------------------


@dataclass
class PlayState:
    player_id: int = 0
    login_data: Optional[dict[str, Any]] = None
    saw_difficulty: bool = False
    saw_abilities: bool = False
    saw_held_slot: bool = False
    saw_spawn_pos: bool = False
    saw_chunk_center: bool = False
    saw_game_event_13: bool = False
    saw_chunk_batch_start: bool = False
    saw_chunk_batch_finished: bool = False
    chunk_batch_size: int = 0
    chunks: dict[tuple[int, int], dict[str, Any]] = field(default_factory=dict)
    player_position: Optional[dict[str, Any]] = None
    player_info: dict[uuid.UUID, dict[str, Any]] = field(default_factory=dict)
    added_entities: dict[int, dict[str, Any]] = field(default_factory=dict)
    entity_positions: dict[int, tuple[float, float, float]] = field(default_factory=dict)
    removed_entities: list[int] = field(default_factory=list)
    removed_players: list[uuid.UUID] = field(default_factory=list)
    system_chats: list[tuple[str, bool]] = field(default_factory=list)
    keep_alives_answered: int = 0


class MCClient:
    def __init__(self, host: str, port: int, name: str, timeout: float = 5.0) -> None:
        self.host = host
        self.port = port
        self.name = name
        self.uuid = offline_player_uuid(name)
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.buf = bytearray()
        self.compression_threshold = -1
        self.play = PlayState()
        self.registry_packets: list[tuple[str, int]] = []
        self.saw_update_tags = False
        self.update_tags_count = 0

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass

    def send(self, packet_id: int, payload: bytes = b"") -> None:
        frame = frame_packet(packet_id, payload, self.compression_threshold)
        self.sock.sendall(frame)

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
            self.sock.settimeout(rem)
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError(f"[{self.name}] server closed TCP connection")
            self.buf.extend(chunk)

    def expect_eof(self, timeout: float = 3.0) -> None:
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise E2EError(f"[{self.name}] expected connection close, still open")
            self.sock.settimeout(rem)
            try:
                chunk = self.sock.recv(4096)
            except (ConnectionResetError, BrokenPipeError):
                return
            if not chunk:
                return
            self.buf.extend(chunk)

    def send_handshake(self, protocol: int, next_state: int, host: str = "127.0.0.1") -> None:
        w = PacketWriter()
        w.write_varint(protocol)
        w.write_str(host)
        w.write_u16_be(self.port)
        w.write_varint(next_state)
        self.send(HANDSHAKE_SB_INTENTION, w.to_bytes())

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

    def send_accept_teleport(
        self, teleport_id: int, x: float, y: float, z: float, y_rot: float, x_rot: float
    ) -> None:
        w = PacketWriter()
        w.write_varint(teleport_id)
        w.write_f64_be(x)
        w.write_f64_be(y)
        w.write_f64_be(z)
        w.write_f32_be(y_rot)
        w.write_f32_be(x_rot)
        self.send(PLAY_SB_ACCEPT_TELEPORTATION, w.to_bytes())

    def send_chunk_batch_received(self, desired_chunks_per_tick: float = 25.0) -> None:
        w = PacketWriter()
        w.write_f32_be(desired_chunks_per_tick)
        self.send(PLAY_SB_CHUNK_BATCH_RECEIVED, w.to_bytes())

    def send_player_loaded(self) -> None:
        self.send(PLAY_SB_PLAYER_LOADED, b"")

    def send_move_pos_rot(
        self,
        x: float,
        y: float,
        z: float,
        y_rot: float,
        x_rot: float,
        on_ground: bool = True,
        horizontal_collision: bool = False,
    ) -> None:
        flags = (1 if on_ground else 0) | (2 if horizontal_collision else 0)
        w = PacketWriter()
        w.write_f64_be(x)
        w.write_f64_be(y)
        w.write_f64_be(z)
        w.write_f32_be(y_rot)
        w.write_f32_be(x_rot)
        w.write_u8(flags)
        self.send(PLAY_SB_MOVE_PLAYER_POS_ROT, w.to_bytes())

    def send_chat(self, message: str) -> None:
        w = PacketWriter()
        w.write_str(message)
        w.write_i64_be(int(time.time() * 1000))
        w.write_i64_be(0)
        w.write_bool(False)  # no signature
        w.write_varint(0)    # last_seen_offset
        w.write_bytes(b"\x00\x00\x00")  # last_seen_acknowledged
        w.write_i8(0)        # last_seen_checksum
        self.send(PLAY_SB_CHAT, w.to_bytes())

    def complete_login(
        self,
        forwarding_secret: Optional[str] = None,
        client_ip: str = "127.0.0.1",
        timeout: float = 5.0,
    ) -> dict[str, Any]:
        self.send_handshake(PROTOCOL_VERSION, INTENT_LOGIN)
        self.send_hello()
        staged_compression: Optional[int] = None
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] login timed out")
            pkt_id, payload = self.recv_packet(timeout=rem)
            if pkt_id == LOGIN_CB_DISCONNECT:
                r = PacketReader(payload)
                reason = r.read_str(262144)
                raise E2EError(f"[{self.name}] unexpected LoginDisconnect: {reason}")
            if pkt_id == LOGIN_CB_CUSTOM_QUERY:
                r = PacketReader(payload)
                msg_id = r.read_varint()
                channel = r.read_str()
                data = r.read_remaining()
                if channel != VELOCITY_CHANNEL:
                    self.send_custom_query_answer(msg_id, None)
                    continue
                if forwarding_secret is None:
                    raise E2EError(
                        f"[{self.name}] server requested {VELOCITY_CHANNEL} but no secret provided"
                    )
                req_ver = data[0] if data else 4
                signed = build_modern_forwarding_payload(
                    forwarding_secret, req_ver, client_ip, self.uuid, self.name, []
                )
                self.send_custom_query_answer(msg_id, signed)
            elif pkt_id == LOGIN_CB_SETUP_COMPRESSION:
                r = PacketReader(payload)
                staged_compression = r.read_varint()
                # MC 26.4: SetupCompression only stages the threshold; wire compression
                # activates on both directions ONLY AFTER LoginAcknowledged is sent/received.
            elif pkt_id == LOGIN_CB_LOGIN_FINISHED:
                info = parse_login_finished(payload)
                if info["name"] != self.name:
                    raise E2EError(
                        f"[{self.name}] LoginFinished name mismatch: {info['name']!r}"
                    )
                self.uuid = info["uuid"]
                # Send LoginAcknowledged STILL uncompressed!
                self.send_login_ack()
                if staged_compression is not None and staged_compression >= 0:
                    if (info["options"] & CONNECTION_OPT_COMPRESSION) == 0:
                        raise E2EError(
                            f"[{self.name}] SetupCompression({staged_compression}) sent without "
                            f"CONNECTION_OPT_COMPRESSION bit in LoginFinished.options={info['options']}"
                        )
                    self.compression_threshold = staged_compression
                return info
            elif pkt_id == LOGIN_CB_KEY:
                raise E2EError(f"[{self.name}] unexpected encryption request (online mode?)")
            else:
                raise E2EError(f"[{self.name}] unexpected Login packet id={pkt_id}")

    def complete_configuration(
        self, echo_known_packs: bool = True, timeout: float = 10.0
    ) -> None:
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] configuration phase timed out")
            pkt_id, payload = self.recv_packet(timeout=rem)
            if pkt_id == CONFIG_CB_DISCONNECT:
                r = PacketReader(payload)
                reason = text_component_plain(r.read_nbt_network_tag())
                raise E2EError(f"[{self.name}] ConfigDisconnect: {reason}")
            elif pkt_id == CONFIG_CB_SELECT_KNOWN_PACKS:
                r = PacketReader(payload)
                count = r.read_varint()
                packs = [(r.read_str(), r.read_str(), r.read_str()) for _ in range(count)]
                w = PacketWriter()
                if echo_known_packs:
                    w.write_varint(len(packs))
                    for ns, pid, ver in packs:
                        w.write_str(ns)
                        w.write_str(pid)
                        w.write_str(ver)
                else:
                    w.write_varint(0)
                self.send(CONFIG_SB_SELECT_KNOWN_PACKS, w.to_bytes())
            elif pkt_id == CONFIG_CB_REGISTRY_DATA:
                reg_id, entries = parse_registry_data(payload)
                self.registry_packets.append((reg_id, len(entries)))
            elif pkt_id == CONFIG_CB_UPDATE_TAGS:
                tags = parse_update_tags(payload)
                self.saw_update_tags = True
                self.update_tags_count = len(tags)
            elif pkt_id == CONFIG_CB_KEEP_ALIVE:
                self.send(CONFIG_SB_KEEP_ALIVE, payload)
            elif pkt_id == CONFIG_CB_PING:
                self.send(CONFIG_SB_PONG, payload)
            elif pkt_id == CONFIG_CB_FINISH_CONFIGURATION:
                if not self.registry_packets:
                    raise E2EError(f"[{self.name}] received zero RegistryData packets")
                if not self.saw_update_tags:
                    raise E2EError(f"[{self.name}] missing UpdateTags (ID 14) before FinishConfig")
                self.send(CONFIG_SB_FINISH_CONFIGURATION, b"")
                return
            elif pkt_id in (
                CONFIG_CB_COOKIE_REQUEST,
                CONFIG_CB_CUSTOM_PAYLOAD,
                CONFIG_CB_RESET_CHAT,
                CONFIG_CB_UPDATE_ENABLED_FEATURES,
            ):
                continue
            else:
                raise E2EError(f"[{self.name}] unexpected Config packet id={pkt_id}")

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        st = self.play
        if pkt_id == PLAY_CB_DISCONNECT:
            r = PacketReader(payload)
            reason = text_component_plain(r.read_nbt_network_tag())
            raise E2EError(f"[{self.name}] PlayDisconnect: {reason}")
        elif pkt_id == PLAY_CB_KEEP_ALIVE:
            self.send(PLAY_SB_KEEP_ALIVE, payload)
            st.keep_alives_answered += 1
        elif pkt_id == PLAY_CB_LOGIN:
            info = parse_login_play(payload)
            st.login_data = info
            st.player_id = info["player_id"]
        elif pkt_id == PLAY_CB_CHANGE_DIFFICULTY:
            r = PacketReader(payload)
            _diff = r.read_varint()
            _locked = r.read_bool()
            st.saw_difficulty = True
        elif pkt_id == PLAY_CB_PLAYER_ABILITIES:
            r = PacketReader(payload)
            _flags = r.read_u8()
            _fly = r.read_f32_be()
            _walk = r.read_f32_be()
            st.saw_abilities = True
        elif pkt_id == PLAY_CB_SET_HELD_SLOT:
            r = PacketReader(payload)
            _slot = r.read_varint()
            st.saw_held_slot = True
        elif pkt_id == PLAY_CB_SET_DEFAULT_SPAWN_POSITION:
            r = PacketReader(payload)
            _dim = r.read_str()
            _pos = r.read_position()
            _yaw = r.read_f32_be()
            _pitch = r.read_f32_be()
            st.saw_spawn_pos = True
        elif pkt_id == PLAY_CB_SET_CHUNK_CACHE_CENTER:
            r = PacketReader(payload)
            _cx = r.read_varint()
            _cz = r.read_varint()
            st.saw_chunk_center = True
        elif pkt_id == PLAY_CB_GAME_EVENT:
            r = PacketReader(payload)
            ev = r.read_u8()
            _param = r.read_f32_be()
            if ev == 13:
                st.saw_game_event_13 = True
        elif pkt_id == PLAY_CB_CHUNK_BATCH_START:
            st.saw_chunk_batch_start = True
        elif pkt_id == PLAY_CB_LEVEL_CHUNK_WITH_LIGHT:
            parsed = parse_level_chunk_with_light(payload, expected_sections=OVERWORLD_SECTIONS)
            st.chunks[(parsed["x"], parsed["z"])] = parsed
        elif pkt_id == PLAY_CB_CHUNK_BATCH_FINISHED:
            r = PacketReader(payload)
            st.chunk_batch_size = r.read_varint()
            st.saw_chunk_batch_finished = True
            self.send_chunk_batch_received(25.0)
        elif pkt_id == PLAY_CB_PLAYER_POSITION:
            pos = parse_player_position(payload)
            st.player_position = pos
            self.send_accept_teleport(
                pos["teleport_id"], pos["x"], pos["y"], pos["z"], pos["y_rot"], pos["x_rot"]
            )
            self.send_player_loaded()
        elif pkt_id == PLAY_CB_PLAYER_INFO_UPDATE:
            upd = parse_player_info_update(payload)
            for entry in upd["entries"]:
                existing = st.player_info.setdefault(entry["uuid"], {})
                if entry["name"]:
                    existing["name"] = entry["name"]
                if entry["game_mode"] is not None:
                    existing["game_mode"] = entry["game_mode"]
                if entry["listed"] is not None:
                    existing["listed"] = entry["listed"]
        elif pkt_id == PLAY_CB_ADD_ENTITY:
            ent = parse_add_entity(payload)
            st.added_entities[ent["id"]] = ent
            st.entity_positions[ent["id"]] = (ent["x"], ent["y"], ent["z"])
        elif pkt_id == PLAY_CB_ENTITY_POSITION_SYNC:
            sync = parse_entity_position_sync(payload)
            st.entity_positions[sync["id"]] = (sync["x"], sync["y"], sync["z"])
        elif pkt_id == PLAY_CB_TELEPORT_ENTITY:
            tp = parse_teleport_entity(payload)
            st.entity_positions[tp["id"]] = (tp["x"], tp["y"], tp["z"])
        elif pkt_id == PLAY_CB_MOVE_ENTITY_POS:
            mv = parse_move_entity_delta(payload, has_rot=False)
            cur = st.entity_positions.get(mv["id"], (0.0, 0.0, 0.0))
            st.entity_positions[mv["id"]] = (cur[0] + mv["dx"], cur[1] + mv["dy"], cur[2] + mv["dz"])
        elif pkt_id == PLAY_CB_MOVE_ENTITY_POS_ROT:
            mv = parse_move_entity_delta(payload, has_rot=True)
            cur = st.entity_positions.get(mv["id"], (0.0, 0.0, 0.0))
            st.entity_positions[mv["id"]] = (cur[0] + mv["dx"], cur[1] + mv["dy"], cur[2] + mv["dz"])
        elif pkt_id == PLAY_CB_SYSTEM_CHAT:
            st.system_chats.append(parse_system_chat(payload))
        elif pkt_id == PLAY_CB_PLAYER_CHAT:
            st.system_chats.append(parse_player_chat(payload))
        elif pkt_id == PLAY_CB_DISGUISED_CHAT:
            st.system_chats.append(parse_disguised_chat(payload))
        elif pkt_id == PLAY_CB_REMOVE_ENTITIES:
            st.removed_entities.extend(parse_remove_entities(payload))
        elif pkt_id == PLAY_CB_PLAYER_INFO_REMOVE:
            st.removed_players.extend(parse_player_info_remove(payload))
        # Other benign play packets (MoveEntityRot, RotateHead, BlockUpdate, etc.) are ignored.

    def pump_until(self, predicate: Callable[[], bool], desc: str, timeout: float = 10.0) -> None:
        if predicate():
            return
        deadline = time.monotonic() + timeout
        while True:
            if predicate():
                return
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] timed out waiting for: {desc}")
            pkt_id, payload = self.recv_packet(timeout=rem)
            self.handle_play_packet(pkt_id, payload)

    def wait_play_ready(self, expected_chunks: int = 25, timeout: float = 10.0) -> None:
        def ready() -> bool:
            st = self.play
            return (
                st.login_data is not None
                and st.saw_difficulty
                and st.saw_abilities
                and st.saw_held_slot
                and st.saw_spawn_pos
                and st.saw_chunk_center
                and st.saw_game_event_13
                and st.saw_chunk_batch_start
                and st.saw_chunk_batch_finished
                and len(st.chunks) >= expected_chunks
                and st.player_position is not None
            )

        self.pump_until(ready, f"full Play join sequence ({expected_chunks} chunks)", timeout=timeout)
        if len(self.play.chunks) != expected_chunks:
            raise E2EError(
                f"[{self.name}] expected {expected_chunks} chunks, got {len(self.play.chunks)}"
            )


# ---------------------------------------------------------------------------
# Managed Subprocesses (event-driven READY handshake, zero sleep)
# ---------------------------------------------------------------------------


class ManagedProcess:
    def __init__(
        self,
        cmd: list[str],
        cwd: Optional[str] = None,
        env: Optional[dict[str, str]] = None,
        ready_regex: Optional[re.Pattern[str]] = None,
        label: str = "proc",
    ) -> None:
        self.cmd = cmd
        self.label = label
        self.ready_regex = ready_regex
        self.ready_match: Optional[re.Match[str]] = None
        self.ready_event = threading.Event()
        self.stdout_lines: deque[str] = deque(maxlen=500)
        self.stderr_lines: deque[str] = deque(maxlen=500)
        self.proc = subprocess.Popen(
            cmd,
            cwd=cwd,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        self._out_thread = threading.Thread(
            target=self._drain, args=(self.proc.stdout, self.stdout_lines, True), daemon=True
        )
        self._err_thread = threading.Thread(
            target=self._drain, args=(self.proc.stderr, self.stderr_lines, False), daemon=True
        )
        self._out_thread.start()
        self._err_thread.start()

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

    def wait_ready(self, timeout: float = 15.0) -> re.Match[str]:
        deadline = time.monotonic() + timeout
        while not self.ready_event.is_set():
            if self.proc.poll() is not None:
                self._out_thread.join(timeout=1.0)
                self._err_thread.join(timeout=1.0)
                raise E2EError(
                    f"[{self.label}] exited early with code {self.proc.returncode}\n"
                    f"stdout:\n{self.stdout_text()}\nstderr:\n{self.stderr_text()}"
                )
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise E2EError(
                    f"[{self.label}] timed out waiting for READY line\n"
                    f"stdout:\n{self.stdout_text()}\nstderr:\n{self.stderr_text()}"
                )
            self.ready_event.wait(timeout=min(0.1, rem))
        assert self.ready_match is not None
        return self.ready_match

    def wait_exit(self, timeout: float = 10.0) -> int:
        rc = self.proc.wait(timeout=timeout)
        self._out_thread.join(timeout=2.0)
        self._err_thread.join(timeout=2.0)
        return rc

    def stop(self, timeout: float = 5.0) -> None:
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=2.0)
        self._out_thread.join(timeout=1.0)
        self._err_thread.join(timeout=1.0)

    def stdout_text(self) -> str:
        return "\n".join(self.stdout_lines)

    def stderr_text(self) -> str:
        return "\n".join(self.stderr_lines)


def start_xbeichen(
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
    max_ticks: Optional[int] = None,
) -> tuple[ManagedProcess, int, int, str]:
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
    if max_ticks is not None:
        cmd.extend(["--max-ticks", str(max_ticks)])

    mp = ManagedProcess(cmd, ready_regex=READY_RE, label="xbeichen")
    m = mp.wait_ready(timeout=20.0)
    actual_port = int(m.group(1))
    actual_rcon = int(m.group(2))
    has_vd = m.group(4)
    return mp, actual_port, actual_rcon, has_vd


def pick_free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def build_proxy_toml(proxy_port: int, backend_port: int, secret_file: str) -> str:
    return f"""bind = "127.0.0.1:{proxy_port}"
motd = "XBeichen E2E Proxy"
show-max-players = 10
online-mode = false
force-key-authentication = false
player-info-forwarding-mode = "modern"
forwarding-secret-file = {json.dumps(secret_file)}

[servers]
xbeichen = "127.0.0.1:{backend_port}"
try = ["xbeichen"]

[advanced]
compression-threshold = 256
login-ratelimit = 0
connection-timeout = 5000
read-timeout = 15000

[via]
enabled = true
min-protocol = {PROTOCOL_VERSION}
max-protocol = {PROTOCOL_VERSION + 1}
default-backend-protocol = {PROTOCOL_VERSION}

[via.backend-protocols]
xbeichen = {PROTOCOL_VERSION}

[auth]
mode = "disabled"

[bans]
enabled = false

[skins]
enabled = false

[luckperms]
enabled = false

[antibot]
enabled = false

[limbo]
enabled = false

[geyser]
enabled = false

[telemetry]
tcp-info-enabled = false
"""


def build_xbeichen(output_path: str) -> str:
    print(f"[build] building xbeichen -> {output_path}")
    cmd = ["blood"]
    blood_db = os.environ.get("BLOOD_DB")
    if blood_db:
        cmd += ["--db", blood_db]
    cmd += ["build", "--release", "--export-rt", "xbeichen.main", "-o", output_path]
    res = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True)
    if res.returncode != 0:
        raise E2EError(f"blood build failed (rc={res.returncode}):\n{res.stdout}\n{res.stderr}")
    return output_path


# ---------------------------------------------------------------------------
# E2E Tests
# ---------------------------------------------------------------------------


def test_1_eula_gate(binary: str) -> None:
    with tempfile.TemporaryDirectory(prefix="xb_e2e_eula_") as tmp:
        res = subprocess.run(
            [binary, "--bind", "127.0.0.1", "--port", "0", "--work-dir", tmp],
            capture_output=True,
            text=True,
            timeout=10.0,
        )
        if res.returncode == 0:
            raise E2EError("EULA gate: expected non-zero exit without --accept-eula")
        eula_path = os.path.join(tmp, "eula.txt")
        if not os.path.isfile(eula_path):
            raise E2EError(f"EULA gate: {eula_path} was not created")
        with open(eula_path, "r", encoding="utf-8") as fh:
            eula_text = fh.read()
        if "eula=false" not in eula_text.lower():
            raise E2EError(f"EULA gate: expected eula=false in template, got:\n{eula_text}")
        if "eula.txt" not in res.stderr:
            raise E2EError(f"EULA gate: stderr did not mention eula.txt:\n{res.stderr}")

        with open(eula_path, "w", encoding="utf-8") as fh:
            fh.write("eula=true\n")

        mp, port, _, _ = start_xbeichen(
            binary, tmp, port=0, accept_eula=False, max_ticks=2
        )
        try:
            if port <= 0:
                raise E2EError(f"EULA gate: expected valid ephemeral port, got {port}")
            rc = mp.wait_exit(timeout=10.0)
            if rc != 0:
                raise E2EError(
                    f"EULA gate: expected clean exit 0 after --max-ticks 2, got {rc}\n"
                    f"stderr:\n{mp.stderr_text()}"
                )
        finally:
            mp.stop()
    print("PASS [1/5] EULA gate refusal & eula=true clean startup")


def test_2_status_and_mismatch(port: int) -> None:
    c = MCClient("127.0.0.1", port, "PingTester")
    try:
        c.send_handshake(PROTOCOL_VERSION, INTENT_STATUS)
        c.send(STATUS_SB_STATUS_REQUEST, b"")
        pkt_id, payload = c.recv_packet(timeout=5.0)
        if pkt_id != STATUS_CB_STATUS_RESPONSE:
            raise E2EError(f"expected StatusResponse (0), got {pkt_id}")
        r = PacketReader(payload)
        status = json.loads(r.read_str())
        if status.get("version", {}).get("protocol") != PROTOCOL_VERSION:
            raise E2EError(f"unexpected status protocol: {status}")
        if status.get("version", {}).get("name") != VERSION_NAME:
            raise E2EError(f"unexpected status version name: {status}")
        if status.get("players", {}).get("online") != 0:
            raise E2EError(f"expected 0 online players, got: {status}")

        nonce = 123456789
        pw = PacketWriter()
        pw.write_i64_be(nonce)
        c.send(STATUS_SB_PING_REQUEST, pw.to_bytes())
        pkt_id, payload = c.recv_packet(timeout=5.0)
        if pkt_id != STATUS_CB_PONG_RESPONSE:
            raise E2EError(f"expected PongResponse (1), got {pkt_id}")
        got = PacketReader(payload).read_i64_be()
        if got != nonce:
            raise E2EError(f"Pong nonce mismatch: got {got}, expected {nonce}")
    finally:
        c.close()

    # Protocol mismatch check (760 vs 778)
    bad = MCClient("127.0.0.1", port, "OldClient")
    try:
        bad.send_handshake(760, INTENT_LOGIN)
        bad.send_hello()
        pkt_id, payload = bad.recv_packet(timeout=5.0)
        if pkt_id != LOGIN_CB_DISCONNECT:
            raise E2EError(f"protocol mismatch: expected LoginDisconnect (0), got {pkt_id}")
        reason = PacketReader(payload).read_str(262144)
        if not reason:
            raise E2EError("protocol mismatch: empty LoginDisconnect reason")
        bad.expect_eof(timeout=3.0)
    finally:
        bad.close()
    print("PASS [2/5] Status ping/pong & protocol mismatch rejection")


def test_3_velocity_forwarding_and_join(
    port: int, secret: str
) -> tuple[MCClient, MCClient]:
    # Negative A: tampered HMAC
    neg_tamper = MCClient("127.0.0.1", port, "BadHmac")
    try:
        neg_tamper.send_handshake(PROTOCOL_VERSION, INTENT_LOGIN)
        neg_tamper.send_hello()
        pkt_id, payload = neg_tamper.recv_packet(timeout=5.0)
        if pkt_id != LOGIN_CB_CUSTOM_QUERY:
            raise E2EError(f"tamper check: expected CustomQuery (4), got {pkt_id}")
        r = PacketReader(payload)
        msg_id = r.read_varint()
        channel = r.read_str()
        data = r.read_remaining()
        if channel != VELOCITY_CHANNEL or (len(data) > 0 and data[0] != 4):
            raise E2EError(f"tamper check: unexpected query channel={channel!r} data={data!r}")
        good = bytearray(
            build_modern_forwarding_payload(
                secret, 4, "127.0.0.1", neg_tamper.uuid, neg_tamper.name, []
            )
        )
        good[31] ^= 0xFF  # flip last byte of HMAC-SHA256
        neg_tamper.send_custom_query_answer(msg_id, bytes(good))
        pkt_id, _ = neg_tamper.recv_packet(timeout=5.0)
        if pkt_id != LOGIN_CB_DISCONNECT:
            raise E2EError(f"tamper check: expected LoginDisconnect (0), got {pkt_id}")
        neg_tamper.expect_eof(timeout=3.0)
    finally:
        neg_tamper.close()

    # Negative B: has_payload = false
    neg_empty = MCClient("127.0.0.1", port, "NoPayload")
    try:
        neg_empty.send_handshake(PROTOCOL_VERSION, INTENT_LOGIN)
        neg_empty.send_hello()
        pkt_id, payload = neg_empty.recv_packet(timeout=5.0)
        if pkt_id != LOGIN_CB_CUSTOM_QUERY:
            raise E2EError(f"empty check: expected CustomQuery (4), got {pkt_id}")
        msg_id = PacketReader(payload).read_varint()
        neg_empty.send_custom_query_answer(msg_id, None)
        pkt_id, _ = neg_empty.recv_packet(timeout=5.0)
        if pkt_id != LOGIN_CB_DISCONNECT:
            raise E2EError(f"empty check: expected LoginDisconnect (0), got {pkt_id}")
        neg_empty.expect_eof(timeout=3.0)
    finally:
        neg_empty.close()

    # Positive: simultaneous Alice and Bob
    alice = MCClient("127.0.0.1", port, "Alice")
    bob = MCClient("127.0.0.1", port, "Bob")
    try:
        alice.complete_login(forwarding_secret=secret)
        bob.complete_login(forwarding_secret=secret)

        if alice.compression_threshold != 256 or bob.compression_threshold != 256:
            raise E2EError(
                f"expected compression threshold 256, got alice={alice.compression_threshold}, bob={bob.compression_threshold}"
            )

        alice.complete_configuration(echo_known_packs=True)
        bob.complete_configuration(echo_known_packs=True)

        alice.wait_play_ready(expected_chunks=25)
        bob.wait_play_ready(expected_chunks=25)
    except Exception:
        alice.close()
        bob.close()
        raise

    print(
        f"PASS [3/5] Velocity v4 HMAC security & 2-player Play join "
        f"(Alice regs={len(alice.registry_packets)} tags={alice.update_tags_count} chunks={len(alice.play.chunks)}, "
        f"Bob chunks={len(bob.play.chunks)})"
    )
    return alice, bob


def test_4_multiplayer_interaction(alice: MCClient, bob: MCClient) -> None:
    alice.pump_until(
        lambda: bob.uuid in alice.play.player_info
        and bob.play.player_id in alice.play.added_entities,
        "Alice sees Bob PlayerInfoUpdate + AddEntity",
        timeout=5.0,
    )
    bob.pump_until(
        lambda: alice.uuid in bob.play.player_info
        and alice.play.player_id in bob.play.added_entities,
        "Bob sees Alice PlayerInfoUpdate + AddEntity",
        timeout=5.0,
    )

    # Movement sync
    tx, ty, tz = 4.5, -60.0, -3.25
    alice.send_move_pos_rot(tx, ty, tz, y_rot=90.0, x_rot=15.0, on_ground=True)

    def bob_sees_alice_moved() -> bool:
        pos = bob.play.entity_positions.get(alice.play.player_id)
        if pos is None:
            return False
        return (
            abs(pos[0] - tx) < 0.02
            and abs(pos[1] - ty) < 0.02
            and abs(pos[2] - tz) < 0.02
        )

    bob.pump_until(
        bob_sees_alice_moved,
        f"Bob sees Alice move to ({tx}, {ty}, {tz})",
        timeout=5.0,
    )

    # Chat broadcast
    msg = "hello from xbeichen"
    alice.send_chat(msg)
    alice.pump_until(
        lambda: any("Alice" in txt and msg in txt for txt, _ in alice.play.system_chats),
        "Alice receives own chat broadcast",
        timeout=5.0,
    )
    bob.pump_until(
        lambda: any("Alice" in txt and msg in txt for txt, _ in bob.play.system_chats),
        "Bob receives Alice chat broadcast",
        timeout=5.0,
    )

    # Disconnect cleanup
    bob_eid = bob.play.player_id
    bob_uuid = bob.uuid
    bob.close()
    alice.pump_until(
        lambda: bob_eid in alice.play.removed_entities
        and bob_uuid in alice.play.removed_players,
        "Alice sees Bob RemoveEntities + PlayerInfoRemove",
        timeout=5.0,
    )
    print("PASS [4/5] Multi-player spawn, movement sync, chat broadcast & disconnect cleanup")


def test_5_rcon_and_shutdown(
    mp: ManagedProcess, rcon_port: int, rcon_password: str, alice: MCClient
) -> None:
    if rcon_port <= 0:
        raise E2EError(f"invalid rcon_port={rcon_port}")

    # Wrong password check
    bad_rcon = RconClient("127.0.0.1", rcon_port)
    try:
        _, resp_id = bad_rcon.auth("definitely-wrong-password")
        if resp_id != -1:
            raise E2EError(f"RCON bad password: expected request_id=-1, got {resp_id}")
    finally:
        bad_rcon.close()

    # Authenticated commands + clean shutdown
    rcon = RconClient("127.0.0.1", rcon_port)
    try:
        req_id, resp_id = rcon.auth(rcon_password)
        if resp_id != req_id:
            raise E2EError(f"RCON auth failed: resp_id={resp_id}, expected {req_id}")

        list_out = rcon.exec("list")
        if "Alice" not in list_out or "1" not in list_out:
            raise E2EError(f"RCON list unexpected output: {list_out!r}")

        say_msg = "server broadcast test"
        rcon.exec(f"say {say_msg}")
        alice.pump_until(
            lambda: any(say_msg in txt for txt, _ in alice.play.system_chats),
            "Alice receives RCON say broadcast",
            timeout=5.0,
        )

        tps_out = rcon.exec("tps")
        if not tps_out.strip():
            raise E2EError("RCON tps returned empty response")

        rcon.exec("stop")
    finally:
        rcon.close()

    rc = mp.wait_exit(timeout=10.0)
    if rc != 0:
        raise E2EError(f"RCON stop: expected clean exit code 0, got {rc}\nstderr:\n{mp.stderr_text()}")
    print(f"PASS [5/5] RCON auth/list/say/tps/stop (tps={tps_out.strip()!r})")


def test_6_proxy_e2e(
    binary: str, proxy_bin: str, vanilla_data: Optional[str]
) -> None:
    if not os.path.isfile(proxy_bin):
        raise E2EError(f"proxy binary not found: {proxy_bin}")
    secret = "proxy-e2e-vel-secret-264"
    proxy_port = pick_free_loopback_port()

    with tempfile.TemporaryDirectory(prefix="xb_e2e_proxy_") as tmp:
        be_dir = os.path.join(tmp, "backend")
        px_dir = os.path.join(tmp, "proxy")
        os.makedirs(be_dir, exist_ok=True)
        os.makedirs(px_dir, exist_ok=True)

        be_mp, be_port, _, _ = start_xbeichen(
            binary,
            be_dir,
            port=0,
            forwarding="modern",
            velocity_secret=secret,
            vanilla_data=vanilla_data,
            view_distance=2,
            compression=256,
            accept_eula=True,
        )
        px_mp: Optional[ManagedProcess] = None
        client: Optional[MCClient] = None
        try:
            secret_file = os.path.join(px_dir, "forwarding.secret")
            with open(secret_file, "w", encoding="utf-8") as fh:
                fh.write(secret)
            os.chmod(secret_file, 0o600)

            cfg_file = os.path.join(px_dir, "velocity.toml")
            with open(cfg_file, "w", encoding="utf-8") as fh:
                fh.write(build_proxy_toml(proxy_port, be_port, secret_file))

            px_cmd = [proxy_bin, "--config", cfg_file, "--accept-eula"]
            if vanilla_data:
                px_cmd.extend(["--data-dir", vanilla_data])
            env = os.environ.copy()
            env["BEICHEN_DISABLE_UPDATE_CHECK"] = "1"
            px_mp = ManagedProcess(px_cmd, cwd=px_dir, env=env, ready_regex=PROXY_READY_RE, label="beichenmc-proxy")
            px_mp.wait_ready(timeout=20.0)

            client = MCClient("127.0.0.1", proxy_port, "Charlie")
            client.complete_login(forwarding_secret=None, timeout=10.0)
            client.complete_configuration(echo_known_packs=True, timeout=10.0)
            client.wait_play_ready(expected_chunks=25, timeout=10.0)

            msg = "hello via proxy"
            client.send_chat(msg)
            client.pump_until(
                lambda: any("Charlie" in txt and msg in txt for txt, _ in client.play.system_chats),
                "Charlie receives own chat through beichenmc-proxy",
                timeout=5.0,
            )
            print(f"PASS [6/6] Live beichenmc-proxy -> xbeichen E2E (chunks={len(client.play.chunks)})")
        finally:
            if client is not None:
                client.close()
            if px_mp is not None:
                px_mp.stop()
            be_mp.stop()


# ---------------------------------------------------------------------------
# Offline Self-Test (zero server required)
# ---------------------------------------------------------------------------


def _encode_nbt_string_tag(s: str) -> bytes:
    enc = s.encode("utf-8")
    return b"\x08" + struct.pack(">H", len(enc)) + enc


def _encode_chunk_fixture(cx: int, cz: int, sections: int = OVERWORLD_SECTIONS) -> bytes:
    w = PacketWriter()
    w.write_i32_be(cx)
    w.write_i32_be(cz)
    # 2 heightmaps (WORLD_SURFACE=1, MOTION_BLOCKING=4), 37 longs each
    w.write_varint(2)
    for hm_type in (1, 4):
        w.write_varint(hm_type)
        w.write_varint(37)
        w.write_bytes(b"\x00" * (37 * 8))

    sec = PacketWriter()
    for si in range(sections):
        if si == 0:
            sec.write_u16_be(4096)  # non-empty blocks
            sec.write_u16_be(0)     # fluids
            sec.write_u8(0)         # SingleValue block palette
            sec.write_varint(1)     # stone
            sec.write_u8(0)         # SingleValue biome palette
            sec.write_varint(0)     # plains
        elif si == 1:
            sec.write_u16_be(16)
            sec.write_u16_be(0)
            sec.write_u8(4)         # Indirect block palette (4 bits)
            sec.write_varint(2)
            sec.write_varint(0)
            sec.write_varint(9)
            sec.write_bytes(b"\x00" * (256 * 8))  # 4096 / 16 = 256 longs
            sec.write_u8(1)         # Indirect biome palette (1 bit, expanded 4096 entries!)
            sec.write_varint(2)
            sec.write_varint(0)
            sec.write_varint(1)
            sec.write_bytes(b"\x00" * (64 * 8))   # 4096 / 64 = 64 longs
        else:
            sec.write_u16_be(0)
            sec.write_u16_be(0)
            sec.write_u8(0)
            sec.write_varint(0)
            sec.write_u8(0)
            sec.write_varint(0)
    sec_bytes = sec.to_bytes()
    w.write_varint(len(sec_bytes))
    w.write_bytes(sec_bytes)
    w.write_varint(0)  # 0 block entities

    light_sections = sections + 2
    mask = (1 << light_sections) - 1
    mask_bytes = mask.to_bytes((light_sections + 7) // 8, "little")
    for bm in (mask_bytes, b"", b"", mask_bytes):
        w.write_varint(len(bm))
        w.write_bytes(bm)
    w.write_varint(light_sections)
    for _ in range(light_sections):
        w.write_varint(LIGHT_LAYER_BYTES)
        w.write_bytes(b"\xFF" * LIGHT_LAYER_BYTES)
    w.write_varint(0)  # block light arrays
    return w.to_bytes()


def run_self_test() -> None:
    # 1. VarInt / VarLong edges
    for val in (0, 1, 127, 128, 255, 2147483647, -1, -2147483648, 0x0F0F0F0F):
        enc = encode_varint(val)
        got, nxt = decode_varint(enc)
        assert got == val and nxt == len(enc), f"VarInt failed for {val}: {got}"
    assert encode_varint(-1) == b"\xFF\xFF\xFF\xFF\x0F"

    for val in (0, 1, 127, 128, -1, (1 << 63) - 1, -(1 << 63)):
        enc = encode_varlong(val)
        got, nxt = decode_varlong(enc)
        assert got == val and nxt == len(enc), f"VarLong failed for {val}: {got}"

    # 2. Offline UUIDv3 vectors (matching xb_proto/proto_tests.blood)
    assert str(offline_player_uuid("Notch")) == "b50ad385-829d-3141-a216-7e7d7539ba7f"
    assert str(offline_player_uuid("Steve")) == "5627dd98-e6be-3c21-b8a8-e92344183641"

    # 3. BlockPos pack/unpack
    for pos in ((0, 0, 0), (-100, -64, 250), (33554431, 2047, -33554432)):
        assert unpack_block_pos(pack_block_pos(*pos)) == pos

    # 4. Framing: uncompressed, below-threshold, compressed, partial stream
    small = b"hi"
    big = bytes(i & 0xFF for i in range(512))
    for threshold in (-1, 256):
        for pkt_id, payload in ((0, small), (47, big)):
            framed = frame_packet(pkt_id, payload, threshold)
            buf = bytearray(framed[:1])
            assert try_unframe_packet(buf, threshold) is None
            buf.extend(framed[1:])
            out = try_unframe_packet(buf, threshold)
            assert out is not None
            gid, gpay, consumed = out
            assert gid == pkt_id and gpay == payload and consumed == len(framed)

    # 5. Velocity Modern Forwarding v4 HMAC-SHA256 verification
    secret = b"super-secret-velocity-key-32-chars!!"
    puuid = offline_player_uuid("Alice")
    props = [("textures", "eyJ0ZXh0dXJlcyI6e319", "sig123"), ("flag", "1", None)]
    payload = build_modern_forwarding_payload(secret, 4, "127.0.0.1", puuid, "Alice", props)
    sig, data = payload[:32], payload[32:]
    expected_mac = hmac.new(secret, data, hashlib.sha256).digest()
    assert hmac.compare_digest(sig, expected_mac)
    r = PacketReader(data)
    assert r.read_varint() == 4
    assert r.read_str() == "127.0.0.1"
    assert r.read_uuid() == puuid
    assert r.read_str() == "Alice"
    assert decode_profile_properties(r) == props
    assert r.remaining() == 0

    # 6. LoginFinished (MC 26.4)
    sid = uuid.uuid4()
    lw = PacketWriter()
    lw.write_uuid(puuid)
    lw.write_str("Alice")
    lw.write_varint(0)
    lw.write_uuid(sid)
    lw.write_u8(2)
    lf = parse_login_finished(lw.to_bytes())
    assert lf["uuid"] == puuid and lf["name"] == "Alice" and lf["session_id"] == sid and lf["options"] == 2

    # 7. RegistryData (with NBT compound & None) and UpdateTags
    rw = PacketWriter()
    rw.write_str("minecraft:worldgen/biome")
    rw.write_varint(2)
    rw.write_str("minecraft:plains")
    rw.write_bool(False)
    rw.write_str("minecraft:desert")
    rw.write_bool(True)
    rw.write_bytes(b"\x0A\x01\x00\x05has_p\x00\x00")
    reg_id, entries = parse_registry_data(rw.to_bytes())
    assert reg_id == "minecraft:worldgen/biome" and len(entries) == 2
    assert entries[0] == ("minecraft:plains", None)
    assert entries[1] == ("minecraft:desert", {"has_p": 0})

    tw = PacketWriter()
    tw.write_varint(1)
    tw.write_str("minecraft:block")
    tw.write_varint(1)
    tw.write_str("minecraft:logs")
    tw.write_varint(2)
    tw.write_varint(10)
    tw.write_varint(11)
    tags = parse_update_tags(tw.to_bytes())
    assert tags == {"minecraft:block": {"minecraft:logs": [10, 11]}}

    # 8. LevelChunkWithLight (24 sections, single + indirect palettes, full sky light)
    chunk_wire = _encode_chunk_fixture(-2, 3)
    parsed = parse_level_chunk_with_light(chunk_wire, expected_sections=OVERWORLD_SECTIONS)
    assert parsed["x"] == -2 and parsed["z"] == 3 and parsed["section_count"] == 24
    assert parsed["sky_light_count"] == 26 and parsed["block_light_count"] == 0
    for bits, indirect in ((4, True), (8, True), (9, False)):
        palette = b"\x02\x00\x01" if indirect else b""
        data = bytes(8 * _packed_long_count(bits, 4096))
        reader = PacketReader(bytes([bits]) + palette + data + b"\x7b")
        section = _parse_paletted_container(reader, is_block=False)
        assert section["mode"] == ("indirect" if indirect else "direct")
        assert reader.read_u8() == 123 and reader.remaining() == 0

    # 9. Play packets: AddEntity, PlayerInfoUpdate, EntityPositionSync, MoveEntityPosRot, SystemChat, Remove*
    aw = PacketWriter()
    aw.write_varint(7)
    aw.write_uuid(puuid)
    aw.write_varint(148)
    aw.write_f64_be(1.5)
    aw.write_f64_be(-60.0)
    aw.write_f64_be(-2.5)
    aw.write_u8(0)  # zero LpVec3
    aw.write_u8(0)
    aw.write_u8(64)
    aw.write_u8(64)
    aw.write_varint(0)
    ent = parse_add_entity(aw.to_bytes())
    assert ent["id"] == 7 and ent["uuid"] == puuid and ent["x"] == 1.5

    sw = PacketWriter()
    sw.write_varint(7)
    sw.write_varint(0)  # Linear PositionPath
    sw.write_f64_be(4.5)
    sw.write_f64_be(-60.0)
    sw.write_f64_be(-3.25)
    sw.write_f32_be(90.0)
    sw.write_f32_be(15.0)
    sw.write_f32_be(90.0)
    sw.write_bool(True)
    sync = parse_entity_position_sync(sw.to_bytes())
    assert sync["id"] == 7 and sync["x"] == 4.5 and sync["z"] == -3.25

    mw = PacketWriter()
    mw.write_varint(7)
    mw.write_varint(1)  # on_ground=true, step_count=0
    mw.write_i16_be(4096)
    mw.write_i16_be(0)
    mw.write_i16_be(-2048)
    mw.write_u8(64)
    mw.write_u8(16)
    mv = parse_move_entity_delta(mw.to_bytes(), has_rot=True)
    assert mv["dx"] == 1.0 and mv["dy"] == 0.0 and mv["dz"] == -0.5

    cw = PacketWriter()
    cw.write_bytes(_encode_nbt_string_tag("<Alice> hello"))
    cw.write_bool(False)
    chat_txt, overlay = parse_system_chat(cw.to_bytes())
    assert chat_txt == "<Alice> hello" and not overlay

    rmw = PacketWriter()
    rmw.write_varint(1)
    rmw.write_varint(7)
    assert parse_remove_entities(rmw.to_bytes()) == [7]

    pi_rm = PacketWriter()
    pi_rm.write_varint(1)
    pi_rm.write_uuid(puuid)
    assert parse_player_info_remove(pi_rm.to_bytes()) == [puuid]

    # 10. Source RCON codec
    raw_rcon = encode_rcon_packet(42, RCON_EXEC, "list")
    dec = decode_rcon_packet(bytearray(raw_rcon[:3]))
    assert dec is None
    dec = decode_rcon_packet(bytearray(raw_rcon))
    assert dec == (42, RCON_EXEC, "list", len(raw_rcon))
    # The complete frame can arrive in fragments, and may be immediately
    # followed by the status sentinel for a multi-part response.
    unicode_part = "界" * 4096
    wire = bytearray(struct.pack("<iii", RCON_MAX_REPLY_LEN, 73, RCON_RESPONSE))
    wire.extend(unicode_part.encode("utf-8") + b"\x00\x00")
    assert decode_rcon_packet(wire[:-1]) is None
    assert decode_rcon_packet(wire + wire[:4]) == (73, RCON_RESPONSE, unicode_part, len(wire))

    # 11. Proxy TOML builder sanity
    toml_txt = build_proxy_toml(25577, 25566, "/tmp/forwarding.secret")
    assert 'player-info-forwarding-mode = "modern"' in toml_txt
    assert "xbeichen = 778" in toml_txt

    # 12. MC 26.4 deferred compression activation (SetupCompression -> LoginFinished -> LoginAck -> compress)
    c_sock, s_sock = socket.socketpair()
    try:
        client = MCClient.__new__(MCClient)
        client.host = "127.0.0.1"
        client.port = 25565
        client.name = "Alice"
        client.uuid = puuid
        client.sock = c_sock
        client.buf = bytearray()
        client.compression_threshold = -1
        client.play = PlayState()
        client.registry_packets = []
        client.saw_update_tags = False
        client.update_tags_count = 0

        # Pre-queue uncompressed SetupCompression(256) and LoginFinished(options=2)
        scw = PacketWriter()
        scw.write_varint(256)
        lfw = PacketWriter()
        lfw.write_uuid(puuid)
        lfw.write_str("Alice")
        lfw.write_varint(0)
        lfw.write_uuid(sid)
        lfw.write_u8(CONNECTION_OPT_COMPRESSION)
        s_sock.sendall(
            frame_packet(LOGIN_CB_SETUP_COMPRESSION, scw.to_bytes(), -1)
            + frame_packet(LOGIN_CB_LOGIN_FINISHED, lfw.to_bytes(), -1)
        )
        info = client.complete_login(forwarding_secret=None, timeout=2.0)
        assert info["options"] == CONNECTION_OPT_COMPRESSION
        assert client.compression_threshold == 256

        # Server must receive Intention, Hello, and LoginAcknowledged ALL uncompressed!
        s_buf = bytearray(s_sock.recv(4096))
        ids = []
        while True:
            u = try_unframe_packet(s_buf, -1)
            if u is None:
                break
            pid, _pay, cons = u
            ids.append(pid)
            del s_buf[:cons]
        assert ids == [HANDSHAKE_SB_INTENTION, LOGIN_SB_HELLO, LOGIN_SB_LOGIN_ACKNOWLEDGED], f"got {ids}"
        assert len(s_buf) == 0
    finally:
        c_sock.close()
        s_sock.close()

    print("PASS --self-test: VarInt/VarLong, UUIDv3, BlockPos, zlib framing, deferred compression, Velocity v4 HMAC, MC 26.4 codecs, Chunk parser, RCON codec")


def main() -> int:
    parser = argparse.ArgumentParser(description="XBeichen Stage 2 MC 26.4 E2E suite")
    parser.add_argument("--self-test", action="store_true", help="Run offline codec self-tests only")
    parser.add_argument(
        "--vanilla-data",
        default=os.environ.get("XBEICHEN_VANILLA_DATA")
        or (DEFAULT_VANILLA_DATA if os.path.isdir(DEFAULT_VANILLA_DATA) else None),
        help="Path to extracted vanilla 26.4 data directory",
    )
    parser.add_argument("--binary", default=None, help="Path to compiled xbeichen binary")
    parser.add_argument("--proxy-bin", default=None, help="Optional path to beichenmc-proxy binary for Test 6")
    args = parser.parse_args()

    if args.self_test:
        run_self_test()
        return 0

    binary = args.binary if args.binary else build_xbeichen(DEFAULT_SERVER_BIN)
    if not os.path.isfile(binary):
        raise E2EError(f"xbeichen binary not found: {binary}")

    vanilla_data = args.vanilla_data if (args.vanilla_data and os.path.isdir(args.vanilla_data)) else None
    print(f"[e2e] binary={binary} vanilla_data={vanilla_data or 'none'} proxy_bin={args.proxy_bin or 'none'}")

    test_1_eula_gate(binary)

    with tempfile.TemporaryDirectory(prefix="xb_e2e_main_") as work_dir:
        mp, port, rcon_port, has_vd = start_xbeichen(
            binary,
            work_dir,
            port=0,
            rcon_port=0,
            rcon_password=TEST_RCON_PASSWORD,
            forwarding="modern",
            velocity_secret=TEST_VELOCITY_SECRET,
            vanilla_data=vanilla_data,
            view_distance=2,
            compression=256,
            accept_eula=True,
        )
        alice: Optional[MCClient] = None
        bob: Optional[MCClient] = None
        try:
            print(f"[e2e] server READY port={port} rcon_port={rcon_port} vanilla_data={has_vd}")
            test_2_status_and_mismatch(port)
            alice, bob = test_3_velocity_forwarding_and_join(port, TEST_VELOCITY_SECRET)
            test_4_multiplayer_interaction(alice, bob)
            test_5_rcon_and_shutdown(mp, rcon_port, TEST_RCON_PASSWORD, alice)
        finally:
            if alice is not None:
                alice.close()
            if bob is not None:
                bob.close()
            mp.stop()

    if args.proxy_bin:
        test_6_proxy_e2e(binary, args.proxy_bin, vanilla_data)

    print("ALL STAGE 2 E2E TESTS PASSED")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except E2EError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        sys.exit(1)
