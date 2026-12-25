#!/usr/bin/env python3
"""Stage 4 end-to-end verification suite for XBeichen (MC 26.4 / protocol 778).

Stdlib-only, event-driven verification reusing stage2_e2e MC 26.4 / RCON / proxy helpers
without modifying stage2_e2e.py.

Suites:
  1. Build `xb_probe` & `xbeichen` (--export-rt) and run `xb_probe light` parity matrix
  2. Live Anvil persistence (`--world-dir`), strict Python NBT/.mca inspection, cold restart
  3. Dynamic chunk streaming (SetChunkCacheCenter, LevelChunkWithLight, ForgetLevelChunk)
     & chat interaction tail latency (p50/p99) under movement
  4. Optional live `beichenmc-proxy` -> `xbeichen` persistence, lighting & streaming (--proxy-bin)

Use --self-test to verify the Anvil/NBT inspector, Stage 4 packet decoders, and CLI builders offline.
"""

from __future__ import annotations

import argparse
import gzip
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from dataclasses import dataclass, field
from typing import Any, Callable, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402

E2EError = s2.E2EError
REPO_ROOT = s2.REPO_ROOT

# ---------------------------------------------------------------------------
# MC 26.4 Stage 4 Constants
# ---------------------------------------------------------------------------

DATA_VERSION = 5141
VERSION_NAME = "26.4.1"

PLAY_CB_BLOCK_UPDATE = s2.PLAY_CB_BLOCK_UPDATE                    # 9
PLAY_CB_FORGET_LEVEL_CHUNK = s2.PLAY_CB_FORGET_LEVEL_CHUNK        # 39
PLAY_CB_LEVEL_CHUNK_WITH_LIGHT = s2.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT  # 47
PLAY_CB_LIGHT_UPDATE = 50
PLAY_CB_SECTION_BLOCKS_UPDATE = s2.PLAY_CB_SECTION_BLOCKS_UPDATE  # 87
PLAY_CB_SET_CHUNK_CACHE_CENTER = s2.PLAY_CB_SET_CHUNK_CACHE_CENTER  # 97

PLAY_SB_CHUNK_BATCH_RECEIVED = s2.PLAY_SB_CHUNK_BATCH_RECEIVED    # 11
PLAY_SB_MOVE_PLAYER_POS = s2.PLAY_SB_MOVE_PLAYER_POS              # 30

ANVIL_SECTOR_BYTES = 4096
ANVIL_HEADER_BYTES = 8192
ANVIL_COMPRESSION_GZIP = 1
ANVIL_COMPRESSION_ZLIB = 2
ANVIL_COMPRESSION_NONE = 3

DEFAULT_RCON_PASSWORD = "xbtest"
DEFAULT_PROXY_SECRET = "proxy-s4-vel-secret-264"
STREAMING_LATENCY_P99_BUDGET_MS = 250.0

SAVE_ALL_RE = re.compile(r"Saved\s+(\d+)\s+dirty\s+chunks", re.IGNORECASE)
XSETBLOCK_RE = re.compile(
    r"Set\s+\(\s*(-?\d+)\s*,\s*(-?\d+)\s*,\s*(-?\d+)\s*\)\s*->\s*state\s*=\s*(\d+)"
)
XGETBLOCK_RE = re.compile(
    r"Block\s+\(\s*(-?\d+)\s*,\s*(-?\d+)\s*,\s*(-?\d+)\s*\)\s*=\s*state\s*=\s*(\d+)"
)
XLIGHT_RE = re.compile(
    r"Light\s+\(\s*(-?\d+)\s*,\s*(-?\d+)\s*,\s*(-?\d+)\s*\)\s+sky\s*=\s*(\d+)\s+block\s*=\s*(\d+)"
)
XCHUNKS_RE = re.compile(
    r"Loaded\s+chunks\s*=\s*(\d+)\s+dirty\s*=\s*(\d+)\s+tickets\s*=\s*(\d+)\s+pending_flushes\s*=\s*(\d+)"
)


# ---------------------------------------------------------------------------
# Coordinate Packing (exact match to pkg/xb_math/math.blood)
# ---------------------------------------------------------------------------


def pack_chunk_pos(cx: int, cz: int) -> int:
    """MC ChunkPos.asLong: (x as u32) | ((z as u32) << 32), big-endian i64 on wire."""
    lo = cx & 0xFFFFFFFF
    hi = cz & 0xFFFFFFFF
    u = lo | (hi << 32)
    return u - (1 << 64) if u >= (1 << 63) else u


def unpack_chunk_pos(packed: int) -> tuple[int, int]:
    """Inverse of pack_chunk_pos (wire bytes are i32_be z followed by i32_be x)."""
    u = packed & 0xFFFFFFFFFFFFFFFF
    x = u & 0xFFFFFFFF
    if x >= 0x80000000:
        x -= 0x100000000
    z = (u >> 32) & 0xFFFFFFFF
    if z >= 0x80000000:
        z -= 0x100000000
    return x, z


def pack_section_pos(sx: int, sy: int, sz: int) -> int:
    """MC SectionPos.asLong: ((x & 0x3FFFFF) << 42) | ((z & 0x3FFFFF) << 20) | (y & 0xFFFFF)."""
    u = ((sx & 0x3FFFFF) << 42) | ((sz & 0x3FFFFF) << 20) | (sy & 0xFFFFF)
    return u - (1 << 64) if u >= (1 << 63) else u


def unpack_section_pos(packed: int) -> tuple[int, int, int]:
    """Inverse of pack_section_pos (22-bit X, 22-bit Z, 20-bit Y)."""
    u = packed & 0xFFFFFFFFFFFFFFFF
    x = (u >> 42) & 0x3FFFFF
    if x >= (1 << 21):
        x -= 1 << 22
    z = (u >> 20) & 0x3FFFFF
    if z >= (1 << 21):
        z -= 1 << 22
    y = u & 0xFFFFF
    if y >= (1 << 19):
        y -= 1 << 20
    return x, y, z


def region_coords_for_chunk(cx: int, cz: int) -> tuple[int, int]:
    """Region coordinates (rx, rz) using arithmetic floor shift."""
    return cx >> 5, cz >> 5


def region_filename(rx: int, rz: int) -> str:
    return f"r.{rx}.{rz}.mca"


def chunk_index_in_region(cx: int, cz: int) -> int:
    return (cx & 31) + (cz & 31) * 32


def extract_nibble(arr: bytes, lx: int, ly: int, lz: int) -> int:
    """Extract a 4-bit light nibble from a 2048-byte MC YZX-ordered light array."""
    if len(arr) != s2.LIGHT_LAYER_BYTES:
        raise E2EError(f"light array length {len(arr)} != {s2.LIGHT_LAYER_BYTES}")
    idx = (ly << 8) | (lz << 4) | lx
    b = arr[idx >> 1]
    return (b & 0x0F) if (idx & 1) == 0 else ((b >> 4) & 0x0F)


def set_nibble(arr: bytearray, lx: int, ly: int, lz: int, value: int) -> None:
    """Set a 4-bit light nibble in a 2048-byte MC YZX-ordered light array."""
    if not (0 <= value <= 15):
        raise ValueError(f"nibble value out of range: {value}")
    idx = (ly << 8) | (lz << 4) | lx
    bi = idx >> 1
    if (idx & 1) == 0:
        arr[bi] = (arr[bi] & 0xF0) | value
    else:
        arr[bi] = (arr[bi] & 0x0F) | (value << 4)


def mask_bytes_to_int(raw: bytes) -> int:
    return int.from_bytes(raw, "little") if raw else 0


def count_set_bits(raw: bytes) -> int:
    return sum(b.bit_count() for b in raw)


# ---------------------------------------------------------------------------
# Pure-Python Named NBT Encoder/Decoder & Anvil Inspector
# ---------------------------------------------------------------------------


def read_named_nbt(data: bytes) -> tuple[str, Any]:
    """Parse a standard named NBT root tag (used in level.dat and .mca chunks)."""
    r = s2.PacketReader(data)
    tag_id = r.read_u8()
    if tag_id == 0:
        return "", None
    name_len = r.read_u16_be()
    name = s2.decode_mutf8(r.read_bytes(name_len))
    val = r.read_nbt_payload(tag_id)
    if r.remaining() != 0:
        raise E2EError(f"named NBT {name!r}: {r.remaining()} trailing bytes")
    return name, val


@dataclass(frozen=True)
class _NbtTag:
    tag_id: int
    value: Any


def _nbt_byte(v: int) -> _NbtTag:
    return _NbtTag(1, v)


def _nbt_short(v: int) -> _NbtTag:
    return _NbtTag(2, v)


def _nbt_int(v: int) -> _NbtTag:
    return _NbtTag(3, v)


def _nbt_long(v: int) -> _NbtTag:
    return _NbtTag(4, v)


def _nbt_bytes(v: bytes) -> _NbtTag:
    return _NbtTag(7, v)


def _nbt_str(v: str) -> _NbtTag:
    return _NbtTag(8, v)


def _nbt_list(elem_tag_id: int, items: list[Any]) -> _NbtTag:
    return _NbtTag(9, (elem_tag_id, items))


def _nbt_compound(fields: dict[str, Any]) -> _NbtTag:
    return _NbtTag(10, fields)


def _nbt_long_array(vals: list[int]) -> _NbtTag:
    return _NbtTag(12, vals)


def _encode_nbt_str_bytes(w: s2.PacketWriter, s: str) -> None:
    enc = s.encode("utf-8")
    w.write_u16_be(len(enc))
    w.write_bytes(enc)


def _write_nbt_value(w: s2.PacketWriter, tag_id: int, value: Any) -> None:
    if tag_id == 0:
        return
    if tag_id == 1:
        w.write_i8(value)
    elif tag_id == 2:
        w.write_i16_be(value)
    elif tag_id == 3:
        w.write_i32_be(value)
    elif tag_id == 4:
        w.write_i64_be(value)
    elif tag_id == 5:
        w.write_f32_be(value)
    elif tag_id == 6:
        w.write_f64_be(value)
    elif tag_id == 7:
        w.write_i32_be(len(value))
        w.write_bytes(value)
    elif tag_id == 8:
        _encode_nbt_str_bytes(w, value)
    elif tag_id == 9:
        elem_id, items = value
        w.write_u8(elem_id)
        w.write_i32_be(len(items))
        for item in items:
            raw = item.value if isinstance(item, _NbtTag) else item
            _write_nbt_value(w, elem_id, raw)
    elif tag_id == 10:
        for k, v in value.items():
            if not isinstance(v, _NbtTag):
                raise TypeError(f"NBT compound field {k!r} must be wrapped with _NbtTag")
            w.write_u8(v.tag_id)
            _encode_nbt_str_bytes(w, k)
            _write_nbt_value(w, v.tag_id, v.value)
        w.write_u8(0)
    elif tag_id == 11:
        w.write_i32_be(len(value))
        for x in value:
            w.write_i32_be(x)
    elif tag_id == 12:
        w.write_i32_be(len(value))
        for x in value:
            w.write_i64_be(x)
    else:
        raise ValueError(f"unsupported NBT tag id {tag_id}")


def encode_named_nbt(name: str, root: _NbtTag) -> bytes:
    """Encode a typed named NBT tag (used for offline self-test fixtures)."""
    w = s2.PacketWriter()
    w.write_u8(root.tag_id)
    _encode_nbt_str_bytes(w, name)
    _write_nbt_value(w, root.tag_id, root.value)
    return w.to_bytes()


def inspect_level_dat(path: str) -> dict[str, Any]:
    """Read and validate MC 26.4 level.dat (gzipped named NBT)."""
    if not os.path.isfile(path):
        raise E2EError(f"level.dat not found: {path}")
    with open(path, "rb") as fh:
        raw_gz = fh.read()
    try:
        raw_nbt = gzip.decompress(raw_gz)
    except OSError as exc:
        raise E2EError(f"level.dat is not valid gzip: {exc}") from exc

    _root_name, root = read_named_nbt(raw_nbt)
    if not isinstance(root, dict) or not isinstance(root.get("Data"), dict):
        raise E2EError("level.dat missing root Data compound")
    data: dict[str, Any] = root["Data"]

    dv = data.get("DataVersion")
    if dv != DATA_VERSION:
        raise E2EError(f"level.dat Data.DataVersion={dv!r}, expected {DATA_VERSION}")

    ver = data.get("Version")
    if not isinstance(ver, dict):
        raise E2EError(f"level.dat Data.Version missing or invalid: {ver!r}")
    if ver.get("Name") != VERSION_NAME:
        raise E2EError(
            f"level.dat Data.Version.Name={ver.get('Name')!r}, expected {VERSION_NAME!r}"
        )
    if "Id" in ver and ver["Id"] != DATA_VERSION:
        raise E2EError(
            f"level.dat Data.Version.Id={ver['Id']!r}, expected {DATA_VERSION}"
        )

    level_name = data.get("LevelName")
    if not isinstance(level_name, str) or not level_name:
        raise E2EError(f"level.dat Data.LevelName missing or empty: {level_name!r}")

    spawn_y = data.get("SpawnY")
    if spawn_y is None and isinstance(data.get("spawn"), dict):
        pos = data["spawn"].get("pos")
        if isinstance(pos, (list, tuple)) and len(pos) == 3:
            spawn_y = pos[1]
    if not isinstance(spawn_y, int) or isinstance(spawn_y, bool) or not (-64 <= spawn_y <= 320):
        raise E2EError(f"level.dat Data.SpawnY / Data.spawn.pos[1] invalid: {spawn_y!r}")

    return data


def read_mca_chunks(mca_path: str, require_zlib: bool = True) -> dict[tuple[int, int], dict[str, Any]]:
    """Parse an Anvil .mca region file with strict 4 KiB sector alignment & overlap checks."""
    if not os.path.isfile(mca_path):
        raise E2EError(f"Anvil region file not found: {mca_path}")

    base = os.path.basename(mca_path)
    m = re.match(r"^r\.(-?\d+)\.(-?\d+)\.mca$", base)
    if m is None:
        raise E2EError(f"unexpected region filename format: {base!r}")
    rx, rz = int(m.group(1)), int(m.group(2))

    with open(mca_path, "rb") as fh:
        blob = fh.read()

    if len(blob) < ANVIL_HEADER_BYTES:
        raise E2EError(f"{base}: truncated header ({len(blob)} < {ANVIL_HEADER_BYTES})")
    if len(blob) % ANVIL_SECTOR_BYTES != 0:
        raise E2EError(
            f"{base}: file size {len(blob)} is not 4 KiB sector-aligned"
        )

    total_sectors = len(blob) // ANVIL_SECTOR_BYTES
    used_sectors: dict[int, int] = {}
    chunks: dict[tuple[int, int], dict[str, Any]] = {}

    for idx in range(1024):
        (loc,) = struct.unpack_from(">I", blob, idx * 4)
        if loc == 0:
            continue
        offset = loc >> 8
        count = loc & 0xFF
        if offset < 2 or count < 1:
            raise E2EError(
                f"{base}: slot {idx} invalid sector entry offset={offset} count={count}"
            )
        if offset + count > total_sectors:
            raise E2EError(
                f"{base}: slot {idx} sectors [{offset}, {offset + count}) exceed file sectors {total_sectors}"
            )
        for sec in range(offset, offset + count):
            prev = used_sectors.get(sec)
            if prev is not None:
                raise E2EError(
                    f"{base}: sector {sec} overlaps between slots {prev} and {idx}"
                )
            used_sectors[sec] = idx

        start = offset * ANVIL_SECTOR_BYTES
        (byte_len,) = struct.unpack_from(">I", blob, start)
        if byte_len < 1 or 4 + byte_len > count * ANVIL_SECTOR_BYTES:
            raise E2EError(
                f"{base}: slot {idx} invalid chunk length {byte_len} in {count} sector(s)"
            )
        comp = blob[start + 4]
        payload = blob[start + 5 : start + 4 + byte_len]
        if require_zlib and comp != ANVIL_COMPRESSION_ZLIB:
            raise E2EError(
                f"{base}: slot {idx} expected zlib compression ({ANVIL_COMPRESSION_ZLIB}), got {comp}"
            )
        try:
            if comp == ANVIL_COMPRESSION_ZLIB:
                raw_nbt = zlib.decompress(payload)
            elif comp == ANVIL_COMPRESSION_GZIP:
                raw_nbt = gzip.decompress(payload)
            elif comp == ANVIL_COMPRESSION_NONE:
                raw_nbt = payload
            else:
                raise E2EError(f"{base}: slot {idx} unsupported compression type {comp}")
        except (zlib.error, OSError) as exc:
            raise E2EError(f"{base}: slot {idx} decompression failed: {exc}") from exc

        _root_name, chunk = read_named_nbt(raw_nbt)
        if not isinstance(chunk, dict):
            raise E2EError(f"{base}: slot {idx} chunk root is not an NBT compound")

        local_x = idx & 31
        local_z = (idx >> 5) & 31
        expected_cx = rx * 32 + local_x
        expected_cz = rz * 32 + local_z
        cx = chunk.get("xPos")
        cz = chunk.get("zPos")
        if cx != expected_cx or cz != expected_cz:
            raise E2EError(
                f"{base}: slot {idx} chunk pos mismatch: NBT ({cx},{cz}) != expected ({expected_cx},{expected_cz})"
            )
        chunks[(cx, cz)] = chunk

    return chunks


def _section_map(chunk: dict[str, Any]) -> dict[int, dict[str, Any]]:
    secs = chunk.get("sections")
    if not isinstance(secs, list) or not secs:
        raise E2EError("chunk missing non-empty 'sections' list")
    out: dict[int, dict[str, Any]] = {}
    for sec in secs:
        if not isinstance(sec, dict) or not isinstance(sec.get("Y"), int):
            raise E2EError(f"invalid chunk section entry: {sec!r}")
        out[sec["Y"]] = sec
    return out


def _palette_entry_name(entry: Any) -> Optional[str]:
    if isinstance(entry, str):
        return entry
    if isinstance(entry, dict):
        if isinstance(entry.get("id"), str):
            return entry["id"]
        if isinstance(entry.get("Name"), str):
            return entry["Name"]
    return None


def _palette_block_names(sec: dict[str, Any]) -> list[str]:
    bs = sec.get("block_states")
    if not isinstance(bs, dict):
        return []
    pal = bs.get("palette")
    if not isinstance(pal, list):
        return []
    names: list[str] = []
    for entry in pal:
        name = _palette_entry_name(entry)
        if name is not None:
            names.append(name)
    return names


def get_block_name_from_anvil_chunk(
    chunk: dict[str, Any], wx: int, wy: int, wz: int
) -> Optional[str]:
    """Read a block's palette Name at world coords from a decoded Anvil chunk compound."""
    sy = wy >> 4
    sec = _section_map(chunk).get(sy)
    if sec is None:
        return None
    bs = sec.get("block_states")
    if not isinstance(bs, dict):
        return None
    pal = bs.get("palette")
    if not isinstance(pal, list) or not pal:
        return None
    if len(pal) == 1:
        return _palette_entry_name(pal[0])
    data = bs.get("data")
    if not isinstance(data, list):
        raise E2EError(f"section Y={sy} has {len(pal)} palette entries but no 'data' long array")
    bits = max(4, (len(pal) - 1).bit_length())
    vals_per_long = 64 // bits
    expected_longs = (4096 + vals_per_long - 1) // vals_per_long
    if len(data) != expected_longs:
        raise E2EError(
            f"section Y={sy} block_states.data has {len(data)} longs, expected {expected_longs} for bits={bits}"
        )
    lx, ly, lz = wx & 15, wy & 15, wz & 15
    idx = (ly << 8) | (lz << 4) | lx
    long_idx = idx // vals_per_long
    bit_off = (idx % vals_per_long) * bits
    mask = (1 << bits) - 1
    pal_idx = ((data[long_idx] & 0xFFFFFFFFFFFFFFFF) >> bit_off) & mask
    if pal_idx >= len(pal):
        raise E2EError(f"section Y={sy} palette index {pal_idx} out of range (len={len(pal)})")
    return _palette_entry_name(pal[pal_idx])


def get_light_from_anvil_chunk(
    chunk: dict[str, Any], layer: str, wx: int, wy: int, wz: int
) -> Optional[int]:
    """Read a light nibble from `BlockLight` or `SkyLight` at world coords."""
    sy = wy >> 4
    sec = _section_map(chunk).get(sy)
    if sec is None:
        return None
    arr = sec.get(layer)
    if arr is None:
        return None
    if not isinstance(arr, bytes) or len(arr) != s2.LIGHT_LAYER_BYTES:
        raise E2EError(f"section Y={sy} {layer} invalid type/length")
    return extract_nibble(arr, wx & 15, wy & 15, wz & 15)


def validate_anvil_chunk(
    chunk: dict[str, Any],
    expected_cx: int,
    expected_cz: int,
    required_blocks: tuple[str, ...] = (),
    require_block_light: bool = False,
    require_sky_light: bool = False,
) -> dict[str, Any]:
    """Strict vanilla MC 26.4 Anvil chunk schema verification."""
    label = f"chunk ({expected_cx},{expected_cz})"
    if chunk.get("DataVersion") != DATA_VERSION:
        raise E2EError(f"{label}: DataVersion={chunk.get('DataVersion')!r}, expected {DATA_VERSION}")
    chunk_status = chunk.get("status", chunk.get("Status"))
    if chunk_status != "minecraft:full":
        raise E2EError(f"{label}: status={chunk_status!r}, expected 'minecraft:full'")
    if chunk.get("xPos") != expected_cx or chunk.get("zPos") != expected_cz:
        raise E2EError(
            f"{label}: xPos/zPos=({chunk.get('xPos')},{chunk.get('zPos')}) mismatch"
        )
    hm = chunk.get("Heightmaps")
    if not isinstance(hm, dict) or not hm:
        raise E2EError(f"{label}: missing or empty Heightmaps compound")

    sec_map = _section_map(chunk)
    palette_names: set[str] = set()
    block_light_sections = 0
    sky_light_sections = 0
    nonempty_block_light_sections = 0
    nonempty_sky_light_sections = 0

    for sy, sec in sec_map.items():
        palette_names.update(_palette_block_names(sec))
        bl = sec.get("BlockLight")
        if bl is not None:
            if not isinstance(bl, bytes) or len(bl) != s2.LIGHT_LAYER_BYTES:
                raise E2EError(
                    f"{label} sec Y={sy}: BlockLight must be 2048-byte array"
                )
            block_light_sections += 1
            if any(bl):
                nonempty_block_light_sections += 1
        sl = sec.get("SkyLight")
        if sl is not None:
            if not isinstance(sl, bytes) or len(sl) != s2.LIGHT_LAYER_BYTES:
                raise E2EError(
                    f"{label} sec Y={sy}: SkyLight must be 2048-byte array"
                )
            sky_light_sections += 1
            if any(sl):
                nonempty_sky_light_sections += 1

    for req in required_blocks:
        if req not in palette_names:
            raise E2EError(
                f"{label}: required block {req!r} missing from section palettes {sorted(palette_names)[:20]}"
            )
    if require_block_light and nonempty_block_light_sections == 0:
        raise E2EError(
            f"{label}: expected non-empty 2048-byte BlockLight section (saw {block_light_sections} arrays, all zero)"
        )
    if require_sky_light and nonempty_sky_light_sections == 0:
        raise E2EError(
            f"{label}: expected non-empty 2048-byte SkyLight section (saw {sky_light_sections} arrays, all zero)"
        )

    return {
        "x": expected_cx,
        "z": expected_cz,
        "sections": len(sec_map),
        "palette_names": sorted(palette_names),
        "block_light_sections": block_light_sections,
        "nonempty_block_light_sections": nonempty_block_light_sections,
        "sky_light_sections": sky_light_sections,
        "nonempty_sky_light_sections": nonempty_sky_light_sections,
    }


def write_mca_fixture(
    mca_path: str, rx: int, rz: int, chunks: dict[tuple[int, int], _NbtTag]
) -> None:
    """Write a valid 4 KiB-aligned zlib Anvil .mca file for offline self-tests."""
    locations = bytearray(4096)
    timestamps = bytearray(4096)
    body = bytearray()
    next_sector = 2
    now_ts = int(time.time()) & 0xFFFFFFFF

    for (cx, cz), root in sorted(chunks.items()):
        if region_coords_for_chunk(cx, cz) != (rx, rz):
            raise ValueError(f"chunk ({cx},{cz}) does not belong in region ({rx},{rz})")
        raw_nbt = encode_named_nbt("", root)
        comp_nbt = zlib.compress(raw_nbt, level=2)
        chunk_len = 1 + len(comp_nbt)
        entry = struct.pack(">IB", chunk_len, ANVIL_COMPRESSION_ZLIB) + comp_nbt
        sectors = (len(entry) + ANVIL_SECTOR_BYTES - 1) // ANVIL_SECTOR_BYTES
        padded = entry + b"\x00" * (sectors * ANVIL_SECTOR_BYTES - len(entry))
        body.extend(padded)

        idx = chunk_index_in_region(cx, cz)
        struct.pack_into(">I", locations, idx * 4, (next_sector << 8) | sectors)
        struct.pack_into(">I", timestamps, idx * 4, now_ts)
        next_sector += sectors

    os.makedirs(os.path.dirname(mca_path), exist_ok=True)
    with open(mca_path, "wb") as fh:
        fh.write(locations)
        fh.write(timestamps)
        fh.write(body)


# ---------------------------------------------------------------------------
# Stage 4 Packet Decoders & Encoders
# ---------------------------------------------------------------------------


def parse_light_update_data(r: s2.PacketReader) -> dict[str, Any]:
    """Parse MC 26.4 LightUpdatePacketData (used in both packets 47 and 50)."""
    sky_mask = r.read_bitset()
    block_mask = r.read_bitset()
    empty_sky_mask = r.read_bitset()
    empty_block_mask = r.read_bitset()

    sky_count = r.read_varint()
    if sky_count < 0:
        raise E2EError(f"LightUpdateData: negative sky_light_count {sky_count}")
    sky_arrays: list[bytes] = []
    for i in range(sky_count):
        arr = r.read_byte_array()
        if len(arr) != s2.LIGHT_LAYER_BYTES:
            raise E2EError(
                f"LightUpdateData: sky array[{i}] len {len(arr)} != {s2.LIGHT_LAYER_BYTES}"
            )
        sky_arrays.append(arr)

    block_count = r.read_varint()
    if block_count < 0:
        raise E2EError(f"LightUpdateData: negative block_light_count {block_count}")
    block_arrays: list[bytes] = []
    for i in range(block_count):
        arr = r.read_byte_array()
        if len(arr) != s2.LIGHT_LAYER_BYTES:
            raise E2EError(
                f"LightUpdateData: block array[{i}] len {len(arr)} != {s2.LIGHT_LAYER_BYTES}"
            )
        block_arrays.append(arr)

    sky_pop = count_set_bits(sky_mask)
    block_pop = count_set_bits(block_mask)
    if sky_count != sky_pop:
        raise E2EError(
            f"LightUpdateData: sky_light_count={sky_count} != sky_mask popcount={sky_pop}"
        )
    if block_count != block_pop:
        raise E2EError(
            f"LightUpdateData: block_light_count={block_count} != block_mask popcount={block_pop}"
        )

    return {
        "sky_mask": sky_mask,
        "block_mask": block_mask,
        "empty_sky_mask": empty_sky_mask,
        "empty_block_mask": empty_block_mask,
        "sky_mask_bits": mask_bytes_to_int(sky_mask),
        "block_mask_bits": mask_bytes_to_int(block_mask),
        "empty_sky_mask_bits": mask_bytes_to_int(empty_sky_mask),
        "empty_block_mask_bits": mask_bytes_to_int(empty_block_mask),
        "sky_light_count": sky_count,
        "block_light_count": block_count,
        "sky_light_arrays": sky_arrays,
        "block_light_arrays": block_arrays,
    }


def parse_level_chunk_with_light_full(
    payload: bytes, expected_sections: int = s2.OVERWORLD_SECTIONS
) -> dict[str, Any]:
    """Parse MC 26.4 LevelChunkWithLight (id 47), retaining light nibble arrays."""
    r = s2.PacketReader(payload)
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
            raise E2EError(
                f"chunk ({chunk_x},{chunk_z}): invalid heightmap long_count {long_count}"
            )
        r.read_bytes(long_count * 8)
        heightmaps.append((hm_type, long_count))

    sections_byte_len = r.read_varint()
    if sections_byte_len < 0:
        raise E2EError(f"chunk ({chunk_x},{chunk_z}): negative sections_byte_len")
    sec_bytes = r.read_bytes(sections_byte_len)
    sr = s2.PacketReader(sec_bytes)
    sections = []
    for _si in range(expected_sections):
        non_empty = sr.read_u16_be()
        fluid_count = sr.read_u16_be()
        blocks = s2._parse_paletted_container(sr, is_block=True)
        biomes = s2._parse_paletted_container(sr, is_block=False)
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

    light = parse_light_update_data(r)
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
        **light,
    }


def parse_light_update(payload: bytes) -> dict[str, Any]:
    """Parse MC 26.4 ClientboundLightUpdatePacket (id 50)."""
    r = s2.PacketReader(payload)
    cx = r.read_varint()
    cz = r.read_varint()
    light = parse_light_update_data(r)
    if r.remaining() != 0:
        raise E2EError(f"LightUpdate ({cx},{cz}): {r.remaining()} trailing bytes")
    return {"x": cx, "z": cz, **light}


def parse_forget_level_chunk(payload: bytes) -> tuple[int, int]:
    """Parse MC 26.4 ClientboundForgetLevelChunkPacket (id 39): packed ChunkPos i64_be."""
    r = s2.PacketReader(payload)
    packed = r.read_i64_be()
    if r.remaining() != 0:
        raise E2EError(f"ForgetLevelChunk: {r.remaining()} trailing bytes")
    return unpack_chunk_pos(packed)


def parse_set_chunk_cache_center(payload: bytes) -> tuple[int, int]:
    """Parse MC 26.4 ClientboundSetChunkCacheCenterPacket (id 97): VarInt(cx), VarInt(cz)."""
    r = s2.PacketReader(payload)
    cx = r.read_varint()
    cz = r.read_varint()
    if r.remaining() != 0:
        raise E2EError(f"SetChunkCacheCenter: {r.remaining()} trailing bytes")
    return cx, cz


def parse_block_update(payload: bytes) -> dict[str, Any]:
    """Parse MC 26.4 ClientboundBlockUpdatePacket (id 9)."""
    r = s2.PacketReader(payload)
    pos = r.read_position()
    state_id = r.read_varint()
    if r.remaining() != 0:
        raise E2EError(f"BlockUpdate: {r.remaining()} trailing bytes")
    return {"pos": pos, "state_id": state_id}


def parse_section_blocks_update(payload: bytes) -> dict[str, Any]:
    """Parse MC 26.4 ClientboundSectionBlocksUpdatePacket (id 87)."""
    r = s2.PacketReader(payload)
    sx, sy, sz = unpack_section_pos(r.read_i64_be())
    count = r.read_varint()
    if count < 0:
        raise E2EError(f"SectionBlocksUpdate: negative change count {count}")
    changes: list[tuple[int, int, int, int]] = []
    for _ in range(count):
        packed = r.read_varlong()
        local_pos = packed & 0xFFF
        state_id = (packed & 0xFFFFFFFFFFFFFFFF) >> 12
        lx = (local_pos >> 8) & 0xF
        lz = (local_pos >> 4) & 0xF
        ly = local_pos & 0xF
        changes.append((lx, ly, lz, state_id))
    if r.remaining() != 0:
        raise E2EError(f"SectionBlocksUpdate: {r.remaining()} trailing bytes")
    return {"section": (sx, sy, sz), "changes": changes}


def encode_move_player_pos(
    x: float,
    y: float,
    z: float,
    on_ground: bool = True,
    horizontal_collision: bool = False,
) -> bytes:
    """Encode MC 26.4 ServerboundMovePlayerPacket.Pos (id 30)."""
    flags = (1 if on_ground else 0) | (2 if horizontal_collision else 0)
    w = s2.PacketWriter()
    w.write_f64_be(x)
    w.write_f64_be(y)
    w.write_f64_be(z)
    w.write_u8(flags)
    return w.to_bytes()


def encode_chunk_batch_received(desired_chunks_per_tick: float = 25.0) -> bytes:
    """Encode MC 26.4 ServerboundChunkBatchReceivedPacket (id 11)."""
    w = s2.PacketWriter()
    w.write_f32_be(desired_chunks_per_tick)
    return w.to_bytes()


# ---------------------------------------------------------------------------
# Stage 4 Extended Play State & MCClient Subclass
# ---------------------------------------------------------------------------


@dataclass
class Stage4PlayState(s2.PlayState):
    chunk_centers: list[tuple[int, int]] = field(default_factory=list)
    current_chunk_center: Optional[tuple[int, int]] = None
    received_chunks_order: list[tuple[int, int]] = field(default_factory=list)
    received_chunks_set: set[tuple[int, int]] = field(default_factory=set)
    forgotten_chunks: list[tuple[int, int]] = field(default_factory=list)
    forgotten_chunks_set: set[tuple[int, int]] = field(default_factory=set)
    light_updates: list[dict[str, Any]] = field(default_factory=list)
    block_updates: list[dict[str, Any]] = field(default_factory=list)
    section_blocks_updates: list[dict[str, Any]] = field(default_factory=list)
    chunk_batches_received: int = 0

    @property
    def total_block_updates(self) -> int:
        return len(self.block_updates) + len(self.section_blocks_updates)


class Stage4MCClient(s2.MCClient):
    """Subclass of stage2_e2e.MCClient tracking chunks, light, cache center, and block updates."""

    def __init__(self, host: str, port: int, name: str, timeout: float = 5.0) -> None:
        super().__init__(host, port, name, timeout=timeout)
        self.play: Stage4PlayState = Stage4PlayState()

    def send_chunk_batch_received(self, desired_chunks_per_tick: float = 25.0) -> None:
        self.send(PLAY_SB_CHUNK_BATCH_RECEIVED, encode_chunk_batch_received(desired_chunks_per_tick))

    def send_move_pos(
        self,
        x: float,
        y: float,
        z: float,
        on_ground: bool = True,
        horizontal_collision: bool = False,
    ) -> None:
        self.send(
            PLAY_SB_MOVE_PLAYER_POS,
            encode_move_player_pos(x, y, z, on_ground=on_ground, horizontal_collision=horizontal_collision),
        )

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        st = self.play
        if pkt_id == PLAY_CB_LEVEL_CHUNK_WITH_LIGHT:
            parsed = parse_level_chunk_with_light_full(
                payload, expected_sections=s2.OVERWORLD_SECTIONS
            )
            coord = (parsed["x"], parsed["z"])
            st.chunks[coord] = parsed
            st.received_chunks_order.append(coord)
            st.received_chunks_set.add(coord)
            return
        if pkt_id == PLAY_CB_LIGHT_UPDATE:
            st.light_updates.append(parse_light_update(payload))
            return
        if pkt_id == PLAY_CB_FORGET_LEVEL_CHUNK:
            coord = parse_forget_level_chunk(payload)
            st.forgotten_chunks.append(coord)
            st.forgotten_chunks_set.add(coord)
            st.chunks.pop(coord, None)
            return
        if pkt_id == PLAY_CB_SET_CHUNK_CACHE_CENTER:
            center = parse_set_chunk_cache_center(payload)
            st.saw_chunk_center = True
            st.current_chunk_center = center
            st.chunk_centers.append(center)
            return
        if pkt_id == PLAY_CB_BLOCK_UPDATE:
            st.block_updates.append(parse_block_update(payload))
            return
        if pkt_id == PLAY_CB_SECTION_BLOCKS_UPDATE:
            st.section_blocks_updates.append(parse_section_blocks_update(payload))
            return
        if pkt_id == s2.PLAY_CB_CHUNK_BATCH_FINISHED:
            st.chunk_batches_received += 1
            super().handle_play_packet(pkt_id, payload)
            return
        super().handle_play_packet(pkt_id, payload)


# ---------------------------------------------------------------------------
# CLI & RCON Helpers
# ---------------------------------------------------------------------------


def build_xbeichen_s4_cmd(
    binary: str,
    work_dir: str,
    world_dir: str,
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
        "--world-dir",
        world_dir,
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


def start_xbeichen_s4(
    binary: str, work_dir: str, world_dir: str, **kwargs: Any
) -> tuple[s2.ManagedProcess, int, int, str]:
    cmd = build_xbeichen_s4_cmd(binary, work_dir, world_dir, **kwargs)
    mp = s2.ManagedProcess(cmd, ready_regex=s2.READY_RE, label="xbeichen")
    m = mp.wait_ready(timeout=20.0)
    return mp, int(m.group(1)), int(m.group(2)), m.group(4)


def parse_save_all_output(text: str) -> int:
    m = SAVE_ALL_RE.search(text)
    if m is None:
        raise E2EError(f"unexpected save-all output: {text!r}")
    return int(m.group(1))


def parse_xsetblock_output(text: str) -> tuple[int, int, int, int]:
    m = XSETBLOCK_RE.search(text)
    if m is None:
        raise E2EError(f"unexpected xsetblock output: {text!r}")
    return int(m.group(1)), int(m.group(2)), int(m.group(3)), int(m.group(4))


def parse_xgetblock_output(text: str) -> tuple[int, int, int, int]:
    m = XGETBLOCK_RE.search(text)
    if m is None:
        raise E2EError(f"unexpected xgetblock output: {text!r}")
    return int(m.group(1)), int(m.group(2)), int(m.group(3)), int(m.group(4))


def parse_xlight_output(text: str) -> tuple[int, int, int, int, int]:
    m = XLIGHT_RE.search(text)
    if m is None:
        raise E2EError(f"unexpected xlight output: {text!r}")
    return int(m.group(1)), int(m.group(2)), int(m.group(3)), int(m.group(4)), int(m.group(5))


def parse_xchunks_output(text: str) -> dict[str, int]:
    m = XCHUNKS_RE.search(text)
    if m is None:
        raise E2EError(f"unexpected xchunks output: {text!r}")
    return {
        "loaded": int(m.group(1)),
        "dirty": int(m.group(2)),
        "tickets": int(m.group(3)),
        "pending_flushes": int(m.group(4)),
    }


def compute_percentiles(samples_ms: list[float]) -> tuple[float, float, float]:
    """Return nearest-rank (p50, p95, p99) in milliseconds."""
    if not samples_ms:
        raise E2EError("cannot compute percentiles over empty samples")
    ordered = sorted(samples_ms)
    n = len(ordered)

    def pick(pct: float) -> float:
        rank = max(1, min(n, int((pct / 100.0) * n + 0.999999)))
        return ordered[rank - 1]

    return pick(50.0), pick(95.0), pick(99.0)


def connect_rcon(port: int, password: str) -> s2.RconClient:
    rcon = s2.RconClient("127.0.0.1", port)
    req_id, resp_id = rcon.auth(password)
    if resp_id != req_id:
        rcon.close()
        raise E2EError(f"RCON auth failed: resp_id={resp_id}, expected {req_id}")
    return rcon


def wait_for_clean_stop(mp: s2.ManagedProcess, rcon: s2.RconClient) -> None:
    rcon.exec("stop")
    rcon.close()
    rc = mp.wait_exit(timeout=10.0)
    if rc != 0:
        raise E2EError(
            f"expected clean exit code 0 after RCON stop, got {rc}\nstderr:\n{mp.stderr_text()}"
        )


def build_xb_probe(output_path: str) -> str:
    print(f"[build] building xb_probe -> {output_path}")
    cmd = ["blood", "build", "--release", "xb_probe.main", "-o", output_path]
    res = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise E2EError(f"blood build xb_probe failed (rc={res.returncode}):\n{res.stdout}\n{res.stderr}")
    return output_path


def wait_chat_exact_tag(
    client: Stage4MCClient, tag: str, timeout: float = 5.0
) -> float:
    """Pump client until chat message containing `tag` arrives; return arrival monotonic time."""
    def matched() -> bool:
        return any(tag in txt for txt, _ in client.play.system_chats)

    client.pump_until(matched, f"{client.name} receives chat echo {tag!r}", timeout=timeout)
    return time.monotonic()


# ---------------------------------------------------------------------------
# Suite 1 — Build & Vanilla-Schema Lighting Probe Verification
# ---------------------------------------------------------------------------


def suite_1_build_and_probe(
    build_dir: str, skip_build: bool, vanilla_data: Optional[str]
) -> tuple[str, str]:
    os.makedirs(build_dir, exist_ok=True)
    probe_bin = os.path.join(build_dir, "xb_probe")
    server_bin = os.path.join(build_dir, "xbeichen")

    if skip_build:
        for p in (probe_bin, server_bin):
            if not os.path.isfile(p):
                raise E2EError(f"--skip-build requested but missing artifact: {p}")
        print(f"[build] reusing artifacts from {build_dir}")
    else:
        build_xb_probe(probe_bin)
        s2.build_xbeichen(server_bin)

    probe_cmd = [probe_bin, "light"]
    if vanilla_data:
        probe_cmd.extend(["--vanilla-data", vanilla_data])
    res = subprocess.run(probe_cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise E2EError(
            f"xb_probe light failed (rc={res.returncode}):\nstdout:\n{res.stdout}\nstderr:\n{res.stderr}"
        )
    if "PASS" not in res.stdout:
        raise E2EError(
            f"xb_probe light exited 0 without PASS summary:\nstdout:\n{res.stdout}\nstderr:\n{res.stderr}"
        )
    summary_line = next(
        (ln.strip() for ln in reversed(res.stdout.splitlines()) if "PASS" in ln), res.stdout.strip()
    )
    print(f"PASS [Suite 1] xb_probe light parity matrix ({summary_line})")
    return server_bin, probe_bin


# ---------------------------------------------------------------------------
# Suite 2 — Live Anvil Persistence, Save Inspection & Cold Restart
# ---------------------------------------------------------------------------


def suite_2_persistence_and_restart(server_bin: str, vanilla_data: Optional[str]) -> None:
    with tempfile.TemporaryDirectory(prefix="xb_s4_persist_") as tmp:
        work_dir = os.path.join(tmp, "work")
        world_dir = os.path.join(tmp, "world")
        os.makedirs(work_dir, exist_ok=True)
        os.makedirs(world_dir, exist_ok=True)

        # ---- Phase A: mutate, verify live packets & lighting, save-all, stop ----
        mp, port, rcon_port, _ = start_xbeichen_s4(
            server_bin,
            work_dir,
            world_dir,
            port=0,
            rcon_port=0,
            rcon_password=DEFAULT_RCON_PASSWORD,
            forwarding="none",
            vanilla_data=vanilla_data,
            view_distance=2,
            compression=256,
            accept_eula=True,
        )
        alice: Optional[Stage4MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            alice = Stage4MCClient("127.0.0.1", port, "Alice")
            alice.complete_login(forwarding_secret=None)
            alice.complete_configuration(echo_known_packs=True)
            alice.wait_play_ready(expected_chunks=25)

            rcon = connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)
            base_block_updates = alice.play.total_block_updates
            base_light_updates = len(alice.play.light_updates)

            # Positive (0,0), cross-chunk border (0,0)->(1,0), and negative (-1,-1)
            _, _, _, state_glow = parse_xsetblock_output(
                rcon.exec("xsetblock 2 -60 3 minecraft:glowstone")
            )
            _, _, _, state_torch = parse_xsetblock_output(
                rcon.exec("xsetblock 15 -60 0 minecraft:torch")
            )
            _, _, _, state_stone = parse_xsetblock_output(
                rcon.exec("xsetblock -5 -60 -5 minecraft:stone")
            )

            alice.pump_until(
                lambda: alice.play.total_block_updates >= base_block_updates + 3
                and len(alice.play.light_updates) > base_light_updates,
                "Alice receives all 3 block updates and LightUpdate (id 50)",
                timeout=5.0,
            )

            _, _, _, _, blk_glow = parse_xlight_output(rcon.exec("xlight 2 -60 3"))
            if blk_glow != 15:
                raise E2EError(f"expected glowstone block light 15 at (2,-60,3), got {blk_glow}")

            _, _, _, _, blk_cross = parse_xlight_output(rcon.exec("xlight 16 -60 0"))
            if blk_cross != 13:
                raise E2EError(
                    f"expected cross-chunk torch block light 13 at (16,-60,0), got {blk_cross}"
                )

            _, _, _, sky_above, _ = parse_xlight_output(rcon.exec("xlight 2 -59 3"))
            if sky_above != 15:
                raise E2EError(f"expected sky light 15 at (2,-59,3), got {sky_above}")

            saved_dirty = parse_save_all_output(rcon.exec("save-all"))
            if saved_dirty <= 0:
                raise E2EError(f"expected save-all to flush > 0 dirty chunks, got {saved_dirty}")

            block_upd_delta = alice.play.total_block_updates - base_block_updates
            light_upd_delta = len(alice.play.light_updates) - base_light_updates

            alice.close()
            alice = None
            wait_for_clean_stop(mp, rcon)
            rcon = None
        finally:
            if rcon is not None:
                rcon.close()
            if alice is not None:
                alice.close()
            mp.stop()

        # ---- Phase B: independent Python Anvil disk inspection ----
        level_data = inspect_level_dat(os.path.join(world_dir, "level.dat"))

        ov_region_dir = os.path.join(world_dir, "dimensions", "minecraft", "overworld", "region")
        if not os.path.isdir(ov_region_dir):
            ov_region_dir = os.path.join(world_dir, "region")
        r00_path = os.path.join(ov_region_dir, region_filename(0, 0))
        r00 = read_mca_chunks(r00_path, require_zlib=True)
        if (0, 0) not in r00 or (1, 0) not in r00:
            raise E2EError(
                f"r.0.0.mca missing expected chunks (0,0)/(1,0); got {sorted(r00.keys())[:10]}"
            )
        validate_anvil_chunk(
            r00[(0, 0)],
            0,
            0,
            required_blocks=("minecraft:glowstone", "minecraft:torch"),
            require_block_light=True,
            require_sky_light=True,
        )
        validate_anvil_chunk(
            r00[(1, 0)],
            1,
            0,
            required_blocks=(),
            require_block_light=True,
            require_sky_light=True,
        )
        if get_block_name_from_anvil_chunk(r00[(0, 0)], 2, -60, 3) != "minecraft:glowstone":
            raise E2EError("r.0.0.mca chunk (0,0) block at (2,-60,3) is not minecraft:glowstone")
        if get_block_name_from_anvil_chunk(r00[(0, 0)], 15, -60, 0) != "minecraft:torch":
            raise E2EError("r.0.0.mca chunk (0,0) block at (15,-60,0) is not minecraft:torch")
        disk_glow = get_light_from_anvil_chunk(r00[(0, 0)], "BlockLight", 2, -60, 3)
        disk_cross = get_light_from_anvil_chunk(r00[(1, 0)], "BlockLight", 16, -60, 0)
        if disk_glow != 15:
            raise E2EError(f"r.0.0.mca BlockLight at (2,-60,3)={disk_glow!r}, expected 15")
        if disk_cross != 13:
            raise E2EError(f"r.0.0.mca BlockLight at (16,-60,0)={disk_cross!r}, expected 13")

        rm1_path = os.path.join(ov_region_dir, region_filename(-1, -1))
        rm1 = read_mca_chunks(rm1_path, require_zlib=True)
        if (-1, -1) not in rm1:
            raise E2EError(
                f"r.-1.-1.mca missing expected chunk (-1,-1); got {sorted(rm1.keys())[:10]}"
            )
        validate_anvil_chunk(
            rm1[(-1, -1)],
            -1,
            -1,
            required_blocks=("minecraft:stone",),
            require_block_light=False,
            require_sky_light=True,
        )
        if get_block_name_from_anvil_chunk(rm1[(-1, -1)], -5, -60, -5) != "minecraft:stone":
            raise E2EError("r.-1.-1.mca chunk (-1,-1) block at (-5,-60,-5) is not minecraft:stone")

        # ---- Phase C: cold restart verification against same world-dir ----
        mp2, port2, rcon_port2, _ = start_xbeichen_s4(
            server_bin,
            work_dir,
            world_dir,
            port=0,
            rcon_port=0,
            rcon_password=DEFAULT_RCON_PASSWORD,
            forwarding="none",
            vanilla_data=vanilla_data,
            view_distance=2,
            compression=256,
            accept_eula=True,
        )
        alice2: Optional[Stage4MCClient] = None
        rcon2: Optional[s2.RconClient] = None
        try:
            alice2 = Stage4MCClient("127.0.0.1", port2, "Alice")
            alice2.complete_login(forwarding_secret=None)
            alice2.complete_configuration(echo_known_packs=True)
            alice2.wait_play_ready(expected_chunks=25)

            rcon2 = connect_rcon(rcon_port2, DEFAULT_RCON_PASSWORD)
            _, _, _, got_glow = parse_xgetblock_output(rcon2.exec("xgetblock 2 -60 3"))
            _, _, _, got_torch = parse_xgetblock_output(rcon2.exec("xgetblock 15 -60 0"))
            _, _, _, got_stone = parse_xgetblock_output(rcon2.exec("xgetblock -5 -60 -5"))

            if got_glow != state_glow:
                raise E2EError(
                    f"restart mismatch at (2,-60,3): got state={got_glow}, expected {state_glow}"
                )
            if got_torch != state_torch:
                raise E2EError(
                    f"restart mismatch at (15,-60,0): got state={got_torch}, expected {state_torch}"
                )
            if got_stone != state_stone:
                raise E2EError(
                    f"restart mismatch at (-5,-60,-5): got state={got_stone}, expected {state_stone}"
                )

            _, _, _, _, cross_after = parse_xlight_output(rcon2.exec("xlight 16 -60 0"))
            if cross_after != 13:
                raise E2EError(
                    f"restart cross-chunk torch light at (16,-60,0)={cross_after}, expected 13"
                )

            alice2.close()
            alice2 = None
            wait_for_clean_stop(mp2, rcon2)
            rcon2 = None
        finally:
            if rcon2 is not None:
                rcon2.close()
            if alice2 is not None:
                alice2.close()
            mp2.stop()

    print(
        f"PASS [Suite 2] Anvil persistence, schema & cold restart "
        f"(LevelName={level_data['LevelName']!r}, saved={saved_dirty}, "
        f"blk_upd={block_upd_delta}, light_upd={light_upd_delta}, "
        f"r.0.0={len(r00)} chunks, r.-1.-1={len(rm1)} chunks)"
    )


# ---------------------------------------------------------------------------
# Suite 3 — Dynamic Chunk Streaming & Interaction Tail Latency
# ---------------------------------------------------------------------------


def suite_3_chunk_streaming_and_latency(server_bin: str, vanilla_data: Optional[str]) -> None:
    with tempfile.TemporaryDirectory(prefix="xb_s4_stream_") as tmp:
        work_dir = os.path.join(tmp, "work")
        world_dir = os.path.join(tmp, "world")
        os.makedirs(work_dir, exist_ok=True)
        os.makedirs(world_dir, exist_ok=True)

        mp, port, rcon_port, _ = start_xbeichen_s4(
            server_bin,
            work_dir,
            world_dir,
            port=0,
            rcon_port=0,
            rcon_password=DEFAULT_RCON_PASSWORD,
            forwarding="none",
            vanilla_data=vanilla_data,
            view_distance=2,
            compression=256,
            accept_eula=True,
        )
        alice: Optional[Stage4MCClient] = None
        bob: Optional[Stage4MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            alice = Stage4MCClient("127.0.0.1", port, "Alice")
            alice.complete_login(forwarding_secret=None)
            alice.complete_configuration(echo_known_packs=True)
            alice.wait_play_ready(expected_chunks=25)

            bob = Stage4MCClient("127.0.0.1", port, "Bob")
            bob.complete_login(forwarding_secret=None)
            bob.complete_configuration(echo_known_packs=True)
            bob.wait_play_ready(expected_chunks=25)

            rcon = connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)
            initial_chunks = parse_xchunks_output(rcon.exec("xchunks"))

            latencies_ms: list[float] = []
            # Walk across 4 chunk borders: cx = 1, 2, 3, 4 (with view distance 2)
            for cx in (1, 2, 3, 4):
                wx = cx * 16.0 + 0.5
                alice.send_move_pos(wx, -60.0, 0.5, on_ground=True)

                # Send concurrent chat interactions during active chunk streaming
                for ping_i in range(3):
                    tag = f"s4ping-{cx}-{ping_i}"
                    t0 = time.monotonic()
                    alice.send_chat(tag)
                    t1 = wait_chat_exact_tag(alice, tag, timeout=5.0)
                    latencies_ms.append((t1 - t0) * 1000.0)

                expected_center = (cx, 0)
                expected_new = (cx + 2, 0)
                expected_old = (cx - 3, 0)
                alice.pump_until(
                    lambda c=expected_center, nc=expected_new, oc=expected_old: (
                        c in alice.play.chunk_centers
                        and nc in alice.play.received_chunks_set
                        and oc in alice.play.forgotten_chunks_set
                        and len(alice.play.chunks) == 25
                    ),
                    f"chunk streaming settle at center {expected_center} "
                    f"(new={expected_new}, forget={expected_old}, active=25)",
                    timeout=8.0,
                )

            # Verify every expected center, added chunk, and forgotten chunk
            for cx in (1, 2, 3, 4):
                if (cx, 0) not in alice.play.chunk_centers:
                    raise E2EError(
                        f"missing SetChunkCacheCenter {(cx, 0)}; saw {alice.play.chunk_centers}"
                    )
                if (cx + 2, 0) not in alice.play.received_chunks_set:
                    raise E2EError(f"missing newly streamed chunk {(cx + 2, 0)}")
                if (cx - 3, 0) not in alice.play.forgotten_chunks_set:
                    raise E2EError(f"missing ForgetLevelChunk {(cx - 3, 0)}")

            if len(alice.play.chunks) != 25:
                raise E2EError(
                    f"active chunk leak on Alice: expected 25, got {len(alice.play.chunks)}"
                )

            # Confirm Bob also received the last streaming chat message
            bob.pump_until(
                lambda: any("s4ping-4-2" in txt for txt, _ in bob.play.system_chats),
                "Bob receives Alice's final streaming chat ping",
                timeout=5.0,
            )

            settled_chunks = parse_xchunks_output(rcon.exec("xchunks"))
            p50, p95, p99 = compute_percentiles(latencies_ms)
            print(
                f"  [latency] chat RTT during streaming (n={len(latencies_ms)}): "
                f"p50={p50:.1f}ms p95={p95:.1f}ms p99={p99:.1f}ms "
                f"(budget<{STREAMING_LATENCY_P99_BUDGET_MS:.0f}ms)"
            )
            if p99 >= STREAMING_LATENCY_P99_BUDGET_MS:
                raise E2EError(
                    f"chat interaction p99 latency {p99:.1f}ms exceeded budget "
                    f"{STREAMING_LATENCY_P99_BUDGET_MS:.0f}ms"
                )

            alice.close()
            alice = None
            bob.close()
            bob = None
            wait_for_clean_stop(mp, rcon)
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
        f"PASS [Suite 3] Chunk streaming (4 borders, active=25, zero leaks, "
        f"loaded={initial_chunks['loaded']}->{settled_chunks['loaded']}, "
        f"chat p50={p50:.1f}ms p99={p99:.1f}ms)"
    )


# ---------------------------------------------------------------------------
# Suite 4 — Live beichenmc-proxy + Persistent World, Lighting & Streaming
# ---------------------------------------------------------------------------


def suite_4_proxy_persistence_and_streaming(
    server_bin: str, proxy_bin: str, vanilla_data: Optional[str]
) -> None:
    if not os.path.isfile(proxy_bin):
        raise E2EError(f"proxy binary not found: {proxy_bin}")
    proxy_port = s2.pick_free_loopback_port()

    with tempfile.TemporaryDirectory(prefix="xb_s4_proxy_") as tmp:
        be_work = os.path.join(tmp, "backend")
        be_world = os.path.join(tmp, "world")
        px_dir = os.path.join(tmp, "proxy")
        os.makedirs(be_work, exist_ok=True)
        os.makedirs(be_world, exist_ok=True)
        os.makedirs(px_dir, exist_ok=True)

        be_mp, be_port, rcon_port, _ = start_xbeichen_s4(
            server_bin,
            be_work,
            be_world,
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
        charlie: Optional[Stage4MCClient] = None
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

            charlie = Stage4MCClient("127.0.0.1", proxy_port, "Charlie")
            charlie.complete_login(forwarding_secret=None, timeout=10.0)
            charlie.complete_configuration(echo_known_packs=True, timeout=10.0)
            charlie.wait_play_ready(expected_chunks=25, timeout=10.0)

            rcon = connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)
            base_blk = charlie.play.total_block_updates
            base_light = len(charlie.play.light_updates)
            parse_xsetblock_output(rcon.exec("xsetblock 2 -60 3 minecraft:glowstone"))

            charlie.pump_until(
                lambda: charlie.play.total_block_updates > base_blk
                and len(charlie.play.light_updates) > base_light,
                "Charlie receives block + light update through proxy",
                timeout=5.0,
            )

            # Walk across one chunk border through beichenmc-proxy
            charlie.send_move_pos(16.5, -60.0, 0.5, on_ground=True)
            charlie.pump_until(
                lambda: (1, 0) in charlie.play.chunk_centers
                and (3, 0) in charlie.play.received_chunks_set
                and (-2, 0) in charlie.play.forgotten_chunks_set
                and len(charlie.play.chunks) == 25,
                "Charlie sees chunk streaming across border (0,0)->(1,0) through proxy",
                timeout=8.0,
            )

            saved_dirty = parse_save_all_output(rcon.exec("save-all"))
            if saved_dirty <= 0:
                raise E2EError(f"proxy suite save-all flushed {saved_dirty} dirty chunks")

            charlie.close()
            charlie = None
            wait_for_clean_stop(be_mp, rcon)
            rcon = None
            px_mp.stop()
            px_mp = None
        finally:
            if rcon is not None:
                rcon.close()
            if charlie is not None:
                charlie.close()
            if px_mp is not None:
                px_mp.stop()
            be_mp.stop()

        inspect_level_dat(os.path.join(be_world, "level.dat"))
        be_reg_dir = os.path.join(be_world, "dimensions", "minecraft", "overworld", "region")
        if not os.path.isdir(be_reg_dir):
            be_reg_dir = os.path.join(be_world, "region")
        r00 = read_mca_chunks(
            os.path.join(be_reg_dir, region_filename(0, 0)), require_zlib=True
        )
        validate_anvil_chunk(
            r00[(0, 0)],
            0,
            0,
            required_blocks=("minecraft:glowstone",),
            require_block_light=True,
            require_sky_light=True,
        )
        if get_block_name_from_anvil_chunk(r00[(0, 0)], 2, -60, 3) != "minecraft:glowstone":
            raise E2EError("proxy world r.0.0.mca missing glowstone at (2,-60,3)")

    print(
        f"PASS [Suite 4] Live beichenmc-proxy + persistence, lighting & streaming "
        f"(saved={saved_dirty}, chunks_in_r00={len(r00)})"
    )


# ---------------------------------------------------------------------------
# Offline Self-Test (zero server required)
# ---------------------------------------------------------------------------


def _make_section_fixture(
    sy: int,
    palette_names: list[str],
    overrides: dict[tuple[int, int, int], int] | None = None,
    block_light: bytes | None = None,
    sky_light: bytes | None = None,
) -> _NbtTag:
    bs_fields: dict[str, Any] = {
        "palette": _nbt_list(10, [{"Name": _nbt_str(n)} for n in palette_names])
    }
    if len(palette_names) > 1:
        bits = max(4, (len(palette_names) - 1).bit_length())
        vals_per_long = 64 // bits
        long_count = (4096 + vals_per_long - 1) // vals_per_long
        longs = [0] * long_count
        mask = (1 << bits) - 1
        for (lx, ly, lz), pal_idx in (overrides or {}).items():
            idx = (ly << 8) | (lz << 4) | lx
            li = idx // vals_per_long
            off = (idx % vals_per_long) * bits
            longs[li] = (longs[li] & ~(mask << off)) | ((pal_idx & mask) << off)
        signed_longs = [x - (1 << 64) if x >= (1 << 63) else x for x in longs]
        bs_fields["data"] = _nbt_long_array(signed_longs)
    sec_fields: dict[str, Any] = {
        "Y": _nbt_byte(sy),
        "block_states": _nbt_compound(bs_fields),
    }
    if block_light is not None:
        sec_fields["BlockLight"] = _nbt_bytes(block_light)
    if sky_light is not None:
        sec_fields["SkyLight"] = _nbt_bytes(sky_light)
    return _nbt_compound(sec_fields)


def _make_chunk_fixture(
    cx: int,
    cz: int,
    sections: list[_NbtTag],
) -> _NbtTag:
    return _nbt_compound(
        {
            "DataVersion": _nbt_int(DATA_VERSION),
            "Status": _nbt_str("minecraft:full"),
            "xPos": _nbt_int(cx),
            "zPos": _nbt_int(cz),
            "Heightmaps": _nbt_compound({"WORLD_SURFACE": _nbt_long_array([0] * 37)}),
            "sections": _nbt_list(10, sections),
        }
    )


def _encode_light_update_fixture(
    cx: int,
    cz: int,
    sky_sec_indices: tuple[int, ...],
    block_sec_indices: tuple[int, ...],
    sky_arrays: list[bytes],
    block_arrays: list[bytes],
    empty_sky: int = 0,
    empty_block: int = 0,
) -> bytes:
    sky_mask = 0
    for idx in sky_sec_indices:
        sky_mask |= 1 << idx
    block_mask = 0
    for idx in block_sec_indices:
        block_mask |= 1 << idx

    def write_bm(w: s2.PacketWriter, val: int) -> None:
        raw = val.to_bytes((val.bit_length() + 7) // 8, "little") if val else b""
        w.write_varint(len(raw))
        w.write_bytes(raw)

    w = s2.PacketWriter()
    w.write_varint(cx)
    w.write_varint(cz)
    write_bm(w, sky_mask)
    write_bm(w, block_mask)
    write_bm(w, empty_sky)
    write_bm(w, empty_block)
    w.write_varint(len(sky_arrays))
    for arr in sky_arrays:
        w.write_varint(len(arr))
        w.write_bytes(arr)
    w.write_varint(len(block_arrays))
    for arr in block_arrays:
        w.write_varint(len(arr))
        w.write_bytes(arr)
    return w.to_bytes()


def run_self_test() -> None:
    # 1. CLI arg parsing & command builder
    parsed = parse_args(
        [
            "--vanilla-data",
            "/vd",
            "--proxy-bin",
            "/px",
            "--keep-tmp",
            "--skip-build",
            "--build-dir",
            "/bd",
        ]
    )
    assert parsed.vanilla_data == "/vd"
    assert parsed.proxy_bin == "/px"
    assert parsed.keep_tmp is True
    assert parsed.skip_build is True
    assert parsed.build_dir == "/bd"
    assert parsed.self_test is False

    argv = build_xbeichen_s4_cmd(
        "/tmp/xbeichen",
        "/tmp/work",
        "/tmp/world",
        rcon_port=0,
        rcon_password="xbtest",
        vanilla_data="/vd",
        view_distance=2,
    )
    assert "--world-dir" in argv and "/tmp/world" in argv
    assert "--rcon-password" in argv and "xbtest" in argv
    assert "--vanilla-data" in argv and "/vd" in argv
    assert "--accept-eula" in argv

    # 2. ChunkPos / SectionPos pack/unpack (matching xb_math/math.blood)
    for cx, cz in ((0, 0), (1, 0), (-1, -1), (-33, 45), (12345, -67890)):
        packed = pack_chunk_pos(cx, cz)
        assert unpack_chunk_pos(packed) == (cx, cz)
        # Verify exact wire byte order: i32_be(z) followed by i32_be(x)
        wire = struct.pack(">q", packed)
        assert wire == struct.pack(">ii", cz, cx)

    for sx, sy, sz in ((0, -4, 0), (1, 0, -1), (-20, 15, 31), (2097151, -524288, -2097152)):
        packed = pack_section_pos(sx, sy, sz)
        assert unpack_section_pos(packed) == (sx, sy, sz)

    assert region_coords_for_chunk(0, 0) == (0, 0)
    assert region_coords_for_chunk(-1, -1) == (-1, -1)
    assert region_coords_for_chunk(-32, -33) == (-1, -2)
    assert region_filename(-1, -1) == "r.-1.-1.mca"

    # 3. Nibble get/set
    nib = bytearray(s2.LIGHT_LAYER_BYTES)
    set_nibble(nib, 2, 4, 3, 15)
    set_nibble(nib, 3, 4, 3, 9)
    set_nibble(nib, 0, 4, 0, 13)
    assert extract_nibble(bytes(nib), 2, 4, 3) == 15
    assert extract_nibble(bytes(nib), 3, 4, 3) == 9
    assert extract_nibble(bytes(nib), 0, 4, 0) == 13
    assert extract_nibble(bytes(nib), 1, 4, 3) == 0

    # 4. Packet decoders: LightUpdate, LevelChunkWithLight, ForgetLevelChunk,
    #    SetChunkCacheCenter, SectionBlocksUpdate, BlockUpdate, MovePlayerPos, ChunkBatchReceived
    bl_arr = bytearray(s2.LIGHT_LAYER_BYTES)
    set_nibble(bl_arr, 2, 4, 3, 15)
    sl_arr = bytes([0xFF] * s2.LIGHT_LAYER_BYTES)
    lu_wire = _encode_light_update_fixture(-1, 2, (1, 25), (1,), [sl_arr, sl_arr], [bytes(bl_arr)])
    lu = parse_light_update(lu_wire)
    assert lu["x"] == -1 and lu["z"] == 2
    assert lu["sky_light_count"] == 2 and lu["block_light_count"] == 1
    assert extract_nibble(lu["block_light_arrays"][0], 2, 4, 3) == 15
    assert extract_nibble(lu["sky_light_arrays"][0], 0, 0, 0) == 15

    # LevelChunkWithLight full parse retaining nibble arrays
    lc_wire = s2._encode_chunk_fixture(-2, 3)
    lc = parse_level_chunk_with_light_full(lc_wire, expected_sections=s2.OVERWORLD_SECTIONS)
    assert lc["x"] == -2 and lc["z"] == 3 and len(lc["sky_light_arrays"]) == 26
    assert extract_nibble(lc["sky_light_arrays"][0], 7, 8, 9) == 15

    # ForgetLevelChunk (packed i64 ChunkPos)
    flc_w = s2.PacketWriter()
    flc_w.write_i64_be(pack_chunk_pos(-2, 5))
    assert parse_forget_level_chunk(flc_w.to_bytes()) == (-2, 5)

    # SetChunkCacheCenter (VarInt cx, cz)
    ccc_w = s2.PacketWriter()
    ccc_w.write_varint(-3)
    ccc_w.write_varint(4)
    assert parse_set_chunk_cache_center(ccc_w.to_bytes()) == (-3, 4)

    # SectionBlocksUpdate
    sbu_w = s2.PacketWriter()
    sbu_w.write_i64_be(pack_section_pos(-1, -4, 2))
    sbu_w.write_varint(2)
    sbu_w.write_varlong((42 << 12) | ((2 << 8) | (3 << 4) | 4))
    sbu_w.write_varlong((100 << 12) | ((15 << 8) | (0 << 4) | 4))
    sbu = parse_section_blocks_update(sbu_w.to_bytes())
    assert sbu["section"] == (-1, -4, 2)
    assert sbu["changes"] == [(2, 4, 3, 42), (15, 4, 0, 100)]

    # BlockUpdate
    bu_w = s2.PacketWriter()
    bu_w.write_position(15, -60, -5)
    bu_w.write_varint(77)
    bu = parse_block_update(bu_w.to_bytes())
    assert bu == {"pos": (15, -60, -5), "state_id": 77}

    # MovePlayerPos & ChunkBatchReceived encoders
    mp_raw = encode_move_player_pos(16.5, -60.0, 0.5, on_ground=True, horizontal_collision=False)
    mr = s2.PacketReader(mp_raw)
    assert (mr.read_f64_be(), mr.read_f64_be(), mr.read_f64_be(), mr.read_u8()) == (
        16.5,
        -60.0,
        0.5,
        1,
    )
    assert mr.remaining() == 0
    cbr_raw = encode_chunk_batch_received(25.0)
    assert s2.PacketReader(cbr_raw).read_f32_be() == 25.0

    # 5. Stage4MCClient state tracking (in-memory, zero socket needed)
    client = Stage4MCClient.__new__(Stage4MCClient)
    client.name = "SelfTest"
    client.play = Stage4PlayState()
    client.handle_play_packet(PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, lc_wire)
    assert (-2, 3) in client.play.chunks and (-2, 3) in client.play.received_chunks_set
    client.handle_play_packet(PLAY_CB_LIGHT_UPDATE, lu_wire)
    assert len(client.play.light_updates) == 1
    client.handle_play_packet(PLAY_CB_SET_CHUNK_CACHE_CENTER, ccc_w.to_bytes())
    assert client.play.current_chunk_center == (-3, 4)
    client.handle_play_packet(PLAY_CB_BLOCK_UPDATE, bu_w.to_bytes())
    client.handle_play_packet(PLAY_CB_SECTION_BLOCKS_UPDATE, sbu_w.to_bytes())
    assert client.play.total_block_updates == 2
    flc_w2 = s2.PacketWriter()
    flc_w2.write_i64_be(pack_chunk_pos(-2, 3))
    client.handle_play_packet(PLAY_CB_FORGET_LEVEL_CHUNK, flc_w2.to_bytes())
    assert (-2, 3) in client.play.forgotten_chunks_set and (-2, 3) not in client.play.chunks

    # 6. Anvil level.dat & .mca inspector (positive + negative regions + schema checks)
    with tempfile.TemporaryDirectory(prefix="xb_s4_selftest_") as tmp:
        level_path = os.path.join(tmp, "level.dat")
        level_nbt = encode_named_nbt(
            "",
            _nbt_compound(
                {
                    "Data": _nbt_compound(
                        {
                            "DataVersion": _nbt_int(DATA_VERSION),
                            "Version": _nbt_compound(
                                {"Id": _nbt_int(DATA_VERSION), "Name": _nbt_str(VERSION_NAME)}
                            ),
                            "LevelName": _nbt_str("world"),
                            "SpawnX": _nbt_int(0),
                            "SpawnY": _nbt_int(-60),
                            "SpawnZ": _nbt_int(0),
                        }
                    )
                }
            ),
        )
        with open(level_path, "wb") as fh:
            fh.write(gzip.compress(level_nbt))
        ld = inspect_level_dat(level_path)
        assert ld["DataVersion"] == DATA_VERSION and ld["SpawnY"] == -60

        # Negative test: wrong DataVersion must fail loudly
        bad_level = os.path.join(tmp, "bad_level.dat")
        bad_nbt = encode_named_nbt(
            "",
            _nbt_compound(
                {
                    "Data": _nbt_compound(
                        {
                            "DataVersion": _nbt_int(9999),
                            "Version": _nbt_compound({"Name": _nbt_str(VERSION_NAME)}),
                            "LevelName": _nbt_str("bad"),
                            "SpawnY": _nbt_int(0),
                        }
                    )
                }
            ),
        )
        with open(bad_level, "wb") as fh:
            fh.write(gzip.compress(bad_nbt))
        try:
            inspect_level_dat(bad_level)
            raise E2EError("inspect_level_dat should reject wrong DataVersion")
        except E2EError:
            pass

        # Region r.0.0.mca with chunks (0,0) and (1,0)
        bl0 = bytearray(s2.LIGHT_LAYER_BYTES)
        set_nibble(bl0, 2, 4, 3, 15)
        bl1 = bytearray(s2.LIGHT_LAYER_BYTES)
        set_nibble(bl1, 0, 4, 0, 13)
        sl = bytes([0xFF] * s2.LIGHT_LAYER_BYTES)

        sec_c00 = _make_section_fixture(
            -4,
            ["minecraft:air", "minecraft:glowstone", "minecraft:torch"],
            overrides={(2, 4, 3): 1, (15, 4, 0): 2},
            block_light=bytes(bl0),
            sky_light=sl,
        )
        sec_c10 = _make_section_fixture(
            -4,
            ["minecraft:air"],
            block_light=bytes(bl1),
            sky_light=sl,
        )
        r00_path = os.path.join(tmp, "region", "r.0.0.mca")
        write_mca_fixture(
            r00_path,
            0,
            0,
            {
                (0, 0): _make_chunk_fixture(0, 0, [sec_c00]),
                (1, 0): _make_chunk_fixture(1, 0, [sec_c10]),
            },
        )
        r00 = read_mca_chunks(r00_path, require_zlib=True)
        validate_anvil_chunk(
            r00[(0, 0)],
            0,
            0,
            required_blocks=("minecraft:glowstone", "minecraft:torch"),
            require_block_light=True,
            require_sky_light=True,
        )
        validate_anvil_chunk(
            r00[(1, 0)], 1, 0, require_block_light=True, require_sky_light=True
        )
        assert get_block_name_from_anvil_chunk(r00[(0, 0)], 2, -60, 3) == "minecraft:glowstone"
        assert get_block_name_from_anvil_chunk(r00[(0, 0)], 15, -60, 0) == "minecraft:torch"
        assert get_light_from_anvil_chunk(r00[(0, 0)], "BlockLight", 2, -60, 3) == 15
        assert get_light_from_anvil_chunk(r00[(1, 0)], "BlockLight", 16, -60, 0) == 13

        # Region r.-1.-1.mca with chunk (-1,-1) containing minecraft:stone at (-5,-60,-5)
        sec_cm1 = _make_section_fixture(
            -4,
            ["minecraft:air", "minecraft:stone"],
            overrides={(-5 & 15, -60 & 15, -5 & 15): 1},
            sky_light=sl,
        )
        rm1_path = os.path.join(tmp, "region", "r.-1.-1.mca")
        write_mca_fixture(rm1_path, -1, -1, {(-1, -1): _make_chunk_fixture(-1, -1, [sec_cm1])})
        rm1 = read_mca_chunks(rm1_path, require_zlib=True)
        validate_anvil_chunk(
            rm1[(-1, -1)], -1, -1, required_blocks=("minecraft:stone",), require_sky_light=True
        )
        assert get_block_name_from_anvil_chunk(rm1[(-1, -1)], -5, -60, -5) == "minecraft:stone"

        # Negative test: unaligned .mca file must fail
        unaligned = os.path.join(tmp, "region", "r.9.9.mca")
        with open(unaligned, "wb") as fh:
            fh.write(b"\x00" * (ANVIL_HEADER_BYTES + 17))
        try:
            read_mca_chunks(unaligned)
            raise E2EError("read_mca_chunks should reject non-4KiB-aligned file")
        except E2EError:
            pass

    # 7. RCON parsers & percentile helper
    assert parse_save_all_output("Saved 25 dirty chunks") == 25
    assert parse_xsetblock_output("Set (2,-60,3) -> state=1234") == (2, -60, 3, 1234)
    assert parse_xgetblock_output("Block (-5,-60,-5) = state=1 minecraft:stone") == (-5, -60, -5, 1)
    assert parse_xlight_output("Light (16,-60,0) sky=15 block=13") == (16, -60, 0, 15, 13)
    assert parse_xchunks_output("Loaded chunks=25 dirty=3 tickets=25 pending_flushes=0") == {
        "loaded": 25,
        "dirty": 3,
        "tickets": 25,
        "pending_flushes": 0,
    }
    p50, p95, p99 = compute_percentiles([1.0, 2.0, 3.0, 4.0, 10.0])
    assert p50 == 3.0 and p95 == 10.0 and p99 == 10.0

    print(
        "PASS --self-test: Anvil/level.dat/NBT inspector, LightUpdate/LevelChunkWithLight/"
        "ForgetLevelChunk/SetChunkCacheCenter/SectionBlocksUpdate/BlockUpdate decoders, "
        "Stage4MCClient tracking, RCON parsers & CLI builder"
    )


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="XBeichen Stage 4 World Persistence, Chunk Lifecycle & Lighting E2E suite"
    )
    ap.add_argument("--self-test", action="store_true", help="run offline codec & Anvil self-tests")
    ap.add_argument("--vanilla-data", default=None, help="optional path to vanilla-data/")
    ap.add_argument("--proxy-bin", default=None, help="optional path to beichenmc-proxy binary")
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
            build_dir = tempfile.mkdtemp(prefix="xb_s4_build_")
            print(f"[tmp] keeping build artifacts in {build_dir}")
        else:
            tmp_obj = tempfile.TemporaryDirectory(prefix="xb_s4_build_")
            build_dir = tmp_obj.name

        server_bin, _probe_bin = suite_1_build_and_probe(
            build_dir, skip_build=args.skip_build, vanilla_data=vanilla_data
        )
        suite_2_persistence_and_restart(server_bin, vanilla_data)
        suite_3_chunk_streaming_and_latency(server_bin, vanilla_data)
        if args.proxy_bin:
            suite_4_proxy_persistence_and_streaming(server_bin, args.proxy_bin, vanilla_data)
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
