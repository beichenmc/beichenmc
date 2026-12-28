#!/usr/bin/env python3
"""Independent standalone archive E2E verifier for BeichenMC (MC 26.4.1 / 779 and 26.4 / 778).

Stdlib-only (reusing `tools/stage2_e2e.py` wire codecs and aligned with `tools/wire_parity_diff.py`).
Verifies a packaged standalone archive extracted safely into a fresh owned work area
using only a caller-supplied genuine `eula=true` file (never creates or accepts EULA)
and local `vanilla-data/` runtime data, with zero checkout dependencies.

CLI:
  standalone_e2e.py --archive FILE --vanilla-data DIR --eula-file PATH \\
                    --port INT --record NEWJSON [--protocol {778,779}]
  standalone_e2e.py --self-test
"""

from __future__ import annotations

import argparse
from collections import deque
from dataclasses import dataclass, field
import datetime
import errno
import hashlib
import ipaddress
import json
import math
import os
from pathlib import Path, PurePosixPath
import re
import secrets
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from typing import Any, Callable, Optional
import uuid
import zipfile

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402

SCHEMA_VERSION = "beichenmc.standalone_e2e.v1"

PROTOCOL_778 = 778
PROTOCOL_779 = 779
SUPPORTED_PROTOCOLS = (PROTOCOL_778, PROTOCOL_779)
DEFAULT_PROTOCOL = PROTOCOL_779
VERSION_NAMES_BY_PROTOCOL = {
    PROTOCOL_778: "26.4",
    PROTOCOL_779: "26.4.1",
}
# Serverbound Play packet ID identical between 778 and 779 (matches tools/wire_parity_diff.py).
PLAY_SB_CLIENT_TICK_END = 13

# Bounded operational timeouts (seconds)
READY_TIMEOUT_S = 30.0
CLIENT_TIMEOUT_S = 10.0
MILESTONE_TIMEOUT_S = 10.0
STOP_TIMEOUT_S = 10.0
GUARD_TIMEOUT_S = 12.0
HELP_TIMEOUT_S = 8.0
PORT_CLOSE_TIMEOUT_S = 5.0
THREAD_JOIN_TIMEOUT_S = 2.0
QUIT_STATUS_TIMEOUT_S = 5.0
LOGIN_RATE_LIMIT_MS = 3000
LOGIN_RATE_MARGIN_MS = 250
LOGIN_PACE_INTERVAL_S = (LOGIN_RATE_LIMIT_MS + LOGIN_RATE_MARGIN_MS) / 1000.0
LOGIN_CLIENT_IP = "127.0.0.1"
DEFAULT_WORLD_DIRNAME = "world"
SPLIT_WORLD_DIRNAME = "split_world"

# Safe archive extraction limits
MAX_ARCHIVE_MEMBERS = 4096
MAX_SINGLE_MEMBER_BYTES = 512 * 1024 * 1024
MAX_TOTAL_EXTRACTED_BYTES = 2 * 1024 * 1024 * 1024
EXTRACT_CHUNK_BYTES = 1024 * 1024
MAX_EULA_BYTES = 64 * 1024
MAX_SECRET_BYTES = 64 * 1024
MIN_SECRET_BYTES = 16
SECRET_PLACEHOLDER = "__SET_ON_DEPLOY__"

# Required vanilla-data layout matching apps/xbeichen/main.blood:has_valid_vanilla_data_dir
REQUIRED_VANILLA_FILES = (
    "meta.json",
    os.path.join("data", "blocks.json"),
    os.path.join("data", "items.json"),
    os.path.join("data", "entities.json"),
    os.path.join("data", "packets.json"),
    os.path.join("data", "registries.json"),
    os.path.join("data", "tags.json"),
    os.path.join("data", "synced_registries.json"),
)

# Forbidden Mojang / EULA-restricted archive entries matching tools/stage_release.sh
FORBIDDEN_ARCHIVE_RE = re.compile(
    r"(^|/)(vanilla-data|\.vanilla|\.vanilla-cache|en_us\.json|eula\.txt)(/|$)"
    r"|\.(jar|class|nbt|mca|mcr|mcc)$",
    re.IGNORECASE,
)

# Exact known launcher and binary candidates (no guessing across arbitrary executables)
LAUNCHER_NAMES = ("beichenmc", "beichenmc-standalone", "beichenmc.sh")
BACKEND_BIN_NAME = "xbeichen"
PROXY_BIN_NAME = "xbeichen_proxy"

# Positive readiness markers matching apps/xbeichen/main.blood and xb_proxy_core/serve.blood
BACKEND_READY_LINE_RE = re.compile(
    r"\bREADY\s+port=(\d+)\s+rcon_port=(\d+)\s+forwarding=(\S+)\s+vanilla_data=(\S+)\b"
)
PROXY_READY_LINE_RE = re.compile(
    r"Listening on /(?:\[([^\]]+)\]|([^:\s/]+)):(\d+)"
)
BACKEND_PORT_ALT_RE = re.compile(
    r"\bbackend(?:_port)?\s*[:=]\s*(?:127\.0\.0\.1:)?(\d+)\b",
    re.IGNORECASE,
)
FATAL_CRASH_RE = re.compile(
    r"(segmentation fault|\bSIGSEGV\b|\bSIGABRT\b|\bSIGBUS\b|\bSIGILL\b"
    r"|thread '.*' panicked|\bpanic:|Traceback \(most recent call last\))",
    re.IGNORECASE,
)
EULA_REFUSAL_RE = re.compile(r"(eula|minecraft eula)", re.IGNORECASE)
CONFLICT_MARKER_RE = re.compile(
    r"(conflict|mutually exclusive|cannot combine|both|in use|already bound|"
    r"address already in use|failed to bind|unknown|invalid|error)",
    re.IGNORECASE,
)
MISSING_BIN_MARKER_RE = re.compile(
    r"(not found|missing|no such file|cannot find|failed to spawn|"
    r"failed to exec|executable|error)",
    re.IGNORECASE,
)
FLAG_TOKEN_RE = re.compile(r"(?<![A-Za-z0-9-])(--[a-z][a-z0-9-]*)")

DEFAULT_COMMANDS_PACKET_ID = 17
SAFE_CHILD_PATH = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"

# MC 26.4 `minecraft:command_argument_type` zero-property parsers (verified vs registries.json)
ZERO_PROP_ARG_PARSERS = frozenset(
    {
        "minecraft:angle",
        "minecraft:block_pos",
        "minecraft:block_predicate",
        "minecraft:block_state",
        "minecraft:bool",
        "minecraft:column_pos",
        "minecraft:component",
        "minecraft:dialog",
        "minecraft:dimension",
        "minecraft:entity_anchor",
        "minecraft:feature",
        "minecraft:float_range",
        "minecraft:function",
        "minecraft:game_profile",
        "minecraft:gamemode",
        "minecraft:greedy_string",
        "minecraft:heightmap",
        "minecraft:hex_color",
        "minecraft:int_range",
        "minecraft:item_predicate",
        "minecraft:item_slot",
        "minecraft:item_slots",
        "minecraft:item_stack",
        "minecraft:message",
        "minecraft:nbt_compound_tag",
        "minecraft:nbt_path",
        "minecraft:nbt_tag",
        "minecraft:objective",
        "minecraft:objective_criteria",
        "minecraft:operation",
        "minecraft:particle",
        "minecraft:quoted_string",
        "minecraft:resource_location",
        "minecraft:rotation",
        "minecraft:scoreboard_slot",
        "minecraft:style",
        "minecraft:swing_animation",
        "minecraft:swizzle",
        "minecraft:team",
        "minecraft:team_color",
        "minecraft:template_mirror",
        "minecraft:template_rotation",
        "minecraft:uuid",
        "minecraft:word",
    }
)
STR_PROP_ARG_PARSERS = frozenset(
    {
        "minecraft:resource",
        "minecraft:resource_or_tag",
        "minecraft:resource_selector",
    }
)
VARINT_PROP_ARG_PARSERS = frozenset(
    {
        "minecraft:context_float_provider",
        "minecraft:context_int_provider",
        "minecraft:loot_modifier",
        "minecraft:loot_predicate",
        "minecraft:loot_table",
        "minecraft:slot_source",
    }
)
EXPLICIT_PROP_ARG_PARSERS = frozenset(
    {
        "minecraft:double",
        "minecraft:entity",
        "minecraft:float",
        "minecraft:integer",
        "minecraft:long",
        "minecraft:pattern",
        "minecraft:score_holder",
        "minecraft:time",
        "minecraft:vec2",
        "minecraft:vec3",
    }
)
KNOWN_ARG_PARSERS = (
    ZERO_PROP_ARG_PARSERS
    | STR_PROP_ARG_PARSERS
    | VARINT_PROP_ARG_PARSERS
    | EXPLICIT_PROP_ARG_PARSERS
)
KNOWN_SUGG_TYPES = frozenset(
    {
        "minecraft:ask_server",
        "minecraft:available_sounds",
        "minecraft:summonable_entities",
        "minecraft:post_effects",
        "minecraft:literal",
    }
)


class StandaloneE2EError(s2.E2EError):
    """Structured E2E failure with category for diagnosis and JSON recording."""

    def __init__(self, category: str, message: str, phase: str = "") -> None:
        super().__init__(message)
        self.category = category
        self.phase = phase


def utc_now_iso() -> str:
    return datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0).isoformat()


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        while True:
            chunk = fh.read(EXTRACT_CHUNK_BYTES)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


class SecretRedactor:
    """Tracks secret strings in memory and scrubs them from every output/record."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._secrets: list[str] = []

    def add(self, value: str) -> None:
        if not value:
            return
        with self._lock:
            if value not in self._secrets:
                self._secrets.append(value)
                self._secrets.sort(key=len, reverse=True)

    def scrub(self, text: str) -> str:
        if not text:
            return text
        with self._lock:
            secrets_snap = list(self._secrets)
        out = text
        for sec in secrets_snap:
            if sec and sec in out:
                out = out.replace(sec, "[REDACTED_SECRET]")
        return out

    def contains_any(self, text: str) -> bool:
        if not text:
            return False
        with self._lock:
            return any(sec and sec in text for sec in self._secrets)


def build_clean_env(work_root: str) -> dict[str, str]:
    """Construct minimal checkout-independent environment for child launches."""
    empty_home = os.path.join(work_root, "empty_home")
    child_tmp = os.path.join(work_root, "tmp")
    os.makedirs(empty_home, mode=0o700, exist_ok=True)
    os.makedirs(child_tmp, mode=0o700, exist_ok=True)
    return {
        "PATH": SAFE_CHILD_PATH,
        "HOME": empty_home,
        "TMPDIR": child_tmp,
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "TERM": "dumb",
        "BEICHEN_DISABLE_UPDATE_CHECK": "1",
    }


def write_new_json(path: str, payload: dict[str, Any], redactor: SecretRedactor) -> None:
    """Write NEWJSON exclusively (O_CREAT|O_EXCL) so prior evidence is never clobbered."""
    parent = os.path.dirname(os.path.abspath(path))
    if parent:
        os.makedirs(parent, exist_ok=True)
    raw = redactor.scrub(json.dumps(payload, indent=2, sort_keys=True) + "\n").encode("utf-8")
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    try:
        fd = os.open(path, flags, 0o600)
    except FileExistsError as exc:
        raise StandaloneE2EError(
            "record_exists",
            f"--record target already exists (refusing to overwrite): {path}",
            phase="preflight",
        ) from exc
    with os.fdopen(fd, "wb") as fh:
        fh.write(raw)


def write_private_new_file(path: str, content: str) -> None:
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    fd = os.open(path, flags, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(content)


# ---------------------------------------------------------------------------
# EULA validation (never creates or accepts EULA)
# ---------------------------------------------------------------------------


def parse_eula_strict(raw: bytes) -> tuple[bool, str]:
    """Validate supplied `eula.txt` bytes against both backend and proxy rules.

    Backend (`xb_server/eula.blood`) matches Java-Properties style case-insensitively.
    Proxy (`xb_proxy_core/config.blood`) requires a trimmed line starting with
    lowercase `eula=` whose value is `true` (case-insensitive). We require BOTH,
    and reject conflicting trailing `eula=false` lines or binary/NUL content.
    """
    if len(raw) == 0:
        return False, "EULA file is empty"
    if len(raw) > MAX_EULA_BYTES:
        return False, f"EULA file exceeds {MAX_EULA_BYTES} bytes"
    if b"\x00" in raw:
        return False, "EULA file contains NUL bytes"
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        return False, f"EULA file is not valid UTF-8: {exc}"

    seen_key = False
    last_accepted = False
    proxy_accepted = False
    for line in text.splitlines():
        trimmed = line.strip()
        if not trimmed or trimmed.startswith("#") or trimmed.startswith("!"):
            continue
        if "=" not in trimmed:
            continue
        key, val = trimmed.split("=", 1)
        k_clean = key.strip()
        v_clean = val.strip().lower()
        if k_clean.lower() == "eula":
            seen_key = True
            if v_clean == "true":
                last_accepted = True
                if trimmed.startswith("eula="):
                    proxy_accepted = True
            else:
                last_accepted = False
                proxy_accepted = False
    if not seen_key:
        return False, "EULA file contains no eula=... entry"
    if not last_accepted:
        return False, "EULA file does not end with accepted eula=true"
    if not proxy_accepted:
        return False, "EULA file must use lowercase 'eula=' prefix for proxy compatibility"
    return True, "accepted"


def load_and_verify_eula_file(path: str) -> tuple[bytes, str]:
    if not os.path.isfile(path):
        raise StandaloneE2EError(
            "invalid_eula",
            f"--eula-file does not exist or is not a regular file: {path}",
            phase="preflight",
        )
    st = os.stat(path)
    if st.st_size > MAX_EULA_BYTES:
        raise StandaloneE2EError(
            "invalid_eula",
            f"--eula-file exceeds {MAX_EULA_BYTES} bytes: {path}",
            phase="preflight",
        )
    with open(path, "rb") as fh:
        raw = fh.read(MAX_EULA_BYTES + 1)
    ok, reason = parse_eula_strict(raw)
    if not ok:
        raise StandaloneE2EError("invalid_eula", f"--eula-file rejected: {reason}", phase="preflight")
    return raw, hashlib.sha256(raw).hexdigest()


# ---------------------------------------------------------------------------
# Vanilla data & command-tree registry loader
# ---------------------------------------------------------------------------


@dataclass
class VanillaProtocolInfo:
    path: str
    commands_packet_id: int
    arg_types_by_id: dict[int, str]
    sugg_types_by_id: dict[int, str]
    protocol_version: int = PROTOCOL_778
    version_name: str = "26.4"


def invert_registry_map(name_to_id: dict[str, int], label: str) -> dict[int, str]:
    """Invert a `{name: protocol_id}` registry map to `{protocol_id: name}` strictly."""
    by_id: dict[int, str] = {}
    for name, pid in name_to_id.items():
        if not isinstance(name, str) or not name:
            raise StandaloneE2EError(
                "invalid_vanilla_data",
                f"invalid {label} registry name: {name!r}",
                phase="preflight",
            )
        if not isinstance(pid, int) or isinstance(pid, bool) or pid < 0:
            raise StandaloneE2EError(
                "invalid_vanilla_data",
                f"invalid protocol_id for {label} {name!r}: {pid!r}",
                phase="preflight",
            )
        if pid in by_id:
            raise StandaloneE2EError(
                "invalid_vanilla_data",
                f"duplicate protocol_id={pid} in {label} ({by_id[pid]!r} vs {name!r})",
                phase="preflight",
            )
        by_id[pid] = name
    return by_id


def load_vanilla_protocol_info(vanilla_data: str) -> VanillaProtocolInfo:
    if not os.path.isdir(vanilla_data):
        raise StandaloneE2EError(
            "invalid_vanilla_data",
            f"--vanilla-data directory does not exist: {vanilla_data}",
            phase="preflight",
        )
    missing = [rel for rel in REQUIRED_VANILLA_FILES if not os.path.isfile(os.path.join(vanilla_data, rel))]
    if missing:
        raise StandaloneE2EError(
            "invalid_vanilla_data",
            f"--vanilla-data missing required file(s): {', '.join(missing)}",
            phase="preflight",
        )

    meta_path = os.path.join(vanilla_data, "meta.json")
    try:
        with open(meta_path, "r", encoding="utf-8") as fh:
            meta = json.load(fh)
        meta_proto = meta["protocol_version"]
        meta_name = meta.get("name") or meta.get("id") or ""
    except Exception as exc:
        raise StandaloneE2EError(
            "invalid_vanilla_data",
            f"failed to load protocol metadata from {meta_path}: {exc}",
            phase="preflight",
        ) from exc
    if (
        not isinstance(meta_proto, int)
        or isinstance(meta_proto, bool)
        or meta_proto not in SUPPORTED_PROTOCOLS
    ):
        raise StandaloneE2EError(
            "invalid_vanilla_data",
            f"unsupported vanilla-data protocol_version {meta_proto!r} (expected one of {SUPPORTED_PROTOCOLS})",
            phase="preflight",
        )
    if not isinstance(meta_name, str) or not meta_name.strip():
        meta_name = VERSION_NAMES_BY_PROTOCOL[meta_proto]

    packets_path = os.path.join(vanilla_data, "data", "packets.json")
    try:
        with open(packets_path, "r", encoding="utf-8") as fh:
            packets = json.load(fh)
        cmd_pkt_id = packets["play"]["clientbound"]["minecraft:commands"]["protocol_id"]
    except Exception as exc:
        raise StandaloneE2EError(
            "invalid_vanilla_data",
            f"failed to load play.clientbound.minecraft:commands protocol_id from {packets_path}: {exc}",
            phase="preflight",
        ) from exc
    if not isinstance(cmd_pkt_id, int) or isinstance(cmd_pkt_id, bool) or cmd_pkt_id < 0:
        raise StandaloneE2EError(
            "invalid_vanilla_data",
            f"invalid minecraft:commands protocol_id: {cmd_pkt_id!r}",
            phase="preflight",
        )

    reg_path = os.path.join(vanilla_data, "data", "registries.json")
    try:
        with open(reg_path, "r", encoding="utf-8") as fh:
            regs = json.load(fh)
        raw_arg = regs["minecraft:command_argument_type"]["entries"]
        raw_sugg = regs["minecraft:command_suggestion_type"]["entries"]
    except Exception as exc:
        raise StandaloneE2EError(
            "invalid_vanilla_data",
            f"failed to load command registries from {reg_path}: {exc}",
            phase="preflight",
        ) from exc
    if not isinstance(raw_arg, dict) or not raw_arg:
        raise StandaloneE2EError(
            "invalid_vanilla_data",
            f"minecraft:command_argument_type entries missing or empty in {reg_path}",
            phase="preflight",
        )
    if not isinstance(raw_sugg, dict) or not raw_sugg:
        raise StandaloneE2EError(
            "invalid_vanilla_data",
            f"minecraft:command_suggestion_type entries missing or empty in {reg_path}",
            phase="preflight",
        )

    arg_name_to_id: dict[str, int] = {}
    for name, entry in raw_arg.items():
        if not isinstance(entry, dict):
            raise StandaloneE2EError(
                "invalid_vanilla_data",
                f"invalid entry for command_argument_type {name!r}: {entry!r}",
                phase="preflight",
            )
        arg_name_to_id[name] = entry.get("protocol_id")  # type: ignore[assignment]
    arg_types_by_id = invert_registry_map(arg_name_to_id, "command_argument_type")

    sugg_name_to_id: dict[str, int] = {}
    for name, entry in raw_sugg.items():
        if not isinstance(entry, dict):
            raise StandaloneE2EError(
                "invalid_vanilla_data",
                f"invalid entry for command_suggestion_type {name!r}: {entry!r}",
                phase="preflight",
            )
        sugg_name_to_id[name] = entry.get("protocol_id")  # type: ignore[assignment]
    sugg_types_by_id = invert_registry_map(sugg_name_to_id, "command_suggestion_type")

    return VanillaProtocolInfo(
        path=os.path.abspath(vanilla_data),
        commands_packet_id=cmd_pkt_id,
        arg_types_by_id=arg_types_by_id,
        sugg_types_by_id=sugg_types_by_id,
        protocol_version=meta_proto,
        version_name=meta_name,
    )


def parse_commands_packet(
    payload: bytes,
    arg_types_by_id: dict[int, str],
    sugg_types_by_id: dict[int, str],
) -> dict[str, Any]:
    """Strictly parse MC 26.4 / 26.4.1 ClientboundCommandsPacket (id 17).

    Matches `pkg/xb_server/command_wire_tree.blood` and extracted `data/registries.json`:
      - flag bit 0x20 is `restricted`
      - `minecraft:integer` and `minecraft:time` use `flags + optional i32 min/max`
      - `minecraft:vec2` / `minecraft:vec3` carry 1 byte (`center_integers` flag)
      - `has_suggestions` (0x10) carries a VarInt `command_suggestion_type` id,
        plus `VarInt count + String[]` when the id resolves to `minecraft:literal`.
    """
    r = s2.PacketReader(payload)
    node_count = r.read_varint()
    if node_count < 1 or node_count > 200_000:
        raise s2.E2EError(f"Commands packet: invalid node_count={node_count}")

    nodes: list[dict[str, Any]] = []
    for idx in range(node_count):
        flags = r.read_u8()
        if (flags & 0xC0) != 0:
            raise s2.E2EError(f"Commands node {idx}: unknown flag bits 0x{flags:02x}")
        kind = flags & 0x03
        if kind not in (0, 1, 2):
            raise s2.E2EError(f"Commands node {idx}: invalid node kind {kind}")
        executable = bool(flags & 0x04)
        has_redirect = bool(flags & 0x08)
        has_suggestions = bool(flags & 0x10)
        restricted = bool(flags & 0x20)

        child_count = r.read_varint()
        if child_count < 0 or child_count > 200_000 or child_count > r.remaining():
            raise s2.E2EError(f"Commands node {idx}: invalid child_count={child_count}")
        children = [r.read_varint() for _ in range(child_count)]
        redirect = r.read_varint() if has_redirect else None
        name = r.read_str(32767) if kind in (1, 2) else ""
        parser_name: Optional[str] = None
        parser_props: dict[str, Any] = {}
        if kind == 2:
            parser_id = r.read_varint()
            parser_name = arg_types_by_id.get(parser_id)
            if parser_name is None:
                raise s2.E2EError(
                    f"Commands node {idx} ({name!r}): unknown argument parser id={parser_id}"
                )
            if parser_name in ZERO_PROP_ARG_PARSERS:
                pass
            elif parser_name == "minecraft:integer" or parser_name == "minecraft:time":
                pf = r.read_u8()
                if (pf & ~0x03) != 0:
                    raise s2.E2EError(f"Commands node {idx} ({parser_name}): bad flags 0x{pf:02x}")
                min_v = r.read_i32_be() if (pf & 0x01) else None
                max_v = r.read_i32_be() if (pf & 0x02) else None
                parser_props = {"flags": pf, "min": min_v, "max": max_v}
            elif parser_name == "minecraft:long":
                pf = r.read_u8()
                if (pf & ~0x03) != 0:
                    raise s2.E2EError(f"Commands node {idx} ({parser_name}): bad flags 0x{pf:02x}")
                min_v = r.read_i64_be() if (pf & 0x01) else None
                max_v = r.read_i64_be() if (pf & 0x02) else None
                parser_props = {"flags": pf, "min": min_v, "max": max_v}
            elif parser_name == "minecraft:float":
                pf = r.read_u8()
                if (pf & ~0x03) != 0:
                    raise s2.E2EError(f"Commands node {idx} ({parser_name}): bad flags 0x{pf:02x}")
                min_v = r.read_f32_be() if (pf & 0x01) else None
                max_v = r.read_f32_be() if (pf & 0x02) else None
                parser_props = {"flags": pf, "min": min_v, "max": max_v}
            elif parser_name == "minecraft:double":
                pf = r.read_u8()
                if (pf & ~0x03) != 0:
                    raise s2.E2EError(f"Commands node {idx} ({parser_name}): bad flags 0x{pf:02x}")
                min_v = r.read_f64_be() if (pf & 0x01) else None
                max_v = r.read_f64_be() if (pf & 0x02) else None
                parser_props = {"flags": pf, "min": min_v, "max": max_v}
            elif parser_name == "minecraft:entity":
                ef = r.read_u8()
                if (ef & ~0x03) != 0:
                    raise s2.E2EError(f"Commands node {idx} (entity): bad flags 0x{ef:02x}")
                parser_props = {"flags": ef}
            elif parser_name == "minecraft:score_holder":
                sf = r.read_u8()
                if (sf & ~0x01) != 0:
                    raise s2.E2EError(f"Commands node {idx} (score_holder): bad flags 0x{sf:02x}")
                parser_props = {"flags": sf}
            elif parser_name in ("minecraft:vec2", "minecraft:vec3"):
                vf = r.read_u8()
                if vf not in (0, 1):
                    raise s2.E2EError(f"Commands node {idx} ({parser_name}): bad flag 0x{vf:02x}")
                parser_props = {"center_integers": bool(vf)}
            elif parser_name in STR_PROP_ARG_PARSERS:
                parser_props = {"registry": r.read_str(32767)}
            elif parser_name in VARINT_PROP_ARG_PARSERS:
                parser_props = {"context_id": r.read_varint()}
            elif parser_name == "minecraft:pattern":
                parser_props = {"raw_hex": r.read_bytes(2).hex()}
            else:
                raise s2.E2EError(
                    f"Commands node {idx} ({name!r}): unsupported parser {parser_name!r}"
                )

        suggestion_name: Optional[str] = None
        suggestion_literals: list[str] = []
        if has_suggestions:
            sugg_id = r.read_varint()
            suggestion_name = sugg_types_by_id.get(sugg_id)
            if suggestion_name is None:
                raise s2.E2EError(
                    f"Commands node {idx} ({name!r}): unknown suggestion id={sugg_id}"
                )
            if suggestion_name == "minecraft:literal":
                lit_count = r.read_varint()
                if lit_count < 0 or lit_count > 10_000:
                    raise s2.E2EError(
                        f"Commands node {idx} ({name!r}): invalid literal suggestion count {lit_count}"
                    )
                suggestion_literals = [r.read_str(32767) for _ in range(lit_count)]

        nodes.append(
            {
                "kind": kind,
                "name": name,
                "executable": executable,
                "restricted": restricted,
                "redirect": redirect,
                "children": children,
                "parser": parser_name,
                "props": parser_props,
                "suggestion": suggestion_name,
                "suggestion_literals": suggestion_literals,
            }
        )

    root_index = r.read_varint()
    if r.remaining() != 0:
        raise s2.E2EError(f"Commands packet: {r.remaining()} trailing bytes")
    if root_index < 0 or root_index >= node_count:
        raise s2.E2EError(f"Commands packet: root_index={root_index} out of range 0..{node_count - 1}")
    for idx, node in enumerate(nodes):
        for child_idx in node["children"]:
            if child_idx < 0 or child_idx >= node_count:
                raise s2.E2EError(
                    f"Commands node {idx}: child index {child_idx} out of range 0..{node_count - 1}"
                )
        red = node["redirect"]
        if red is not None:
            if red < 0 or red >= node_count:
                raise s2.E2EError(
                    f"Commands node {idx}: redirect index {red} out of range 0..{node_count - 1}"
                )
            if red == idx:
                raise s2.E2EError(f"Commands node {idx}: self-redirect is invalid")

    root_literals = sorted(
        {
            nodes[ci]["name"]
            for ci in nodes[root_index]["children"]
            if nodes[ci]["kind"] == 1 and nodes[ci]["name"]
        }
    )
    redirects = [
        {
            "from": idx,
            "name": node["name"],
            "to": node["redirect"],
            "to_name": nodes[node["redirect"]]["name"],
        }
        for idx, node in enumerate(nodes)
        if node["redirect"] is not None
    ]
    arguments = [
        {
            "index": idx,
            "name": node["name"],
            "parser": node["parser"],
            "props": node["props"],
            "suggestion": node["suggestion"],
            "suggestion_literals": node["suggestion_literals"],
        }
        for idx, node in enumerate(nodes)
        if node["kind"] == 2
    ]
    return {
        "node_count": node_count,
        "root_index": root_index,
        "root_literals": root_literals,
        "redirects": redirects,
        "arguments": arguments,
    }


# ---------------------------------------------------------------------------
# Safe archive extraction and bundle inspection
# ---------------------------------------------------------------------------


def _normalize_archive_member_path(raw_name: str, is_dir: bool) -> Optional[str]:
    if not raw_name:
        raise StandaloneE2EError("archive_safety", "archive contains empty member name", phase="archive_extract")
    if "\x00" in raw_name:
        raise StandaloneE2EError("archive_safety", f"archive member contains NUL byte: {raw_name!r}", phase="archive_extract")
    if "\\" in raw_name:
        raise StandaloneE2EError("archive_safety", f"archive member contains backslash: {raw_name!r}", phase="archive_extract")
    if raw_name.startswith("/"):
        raise StandaloneE2EError("archive_safety", f"archive member is absolute path: {raw_name!r}", phase="archive_extract")
    if re.match(r"^[A-Za-z]:", raw_name):
        raise StandaloneE2EError("archive_safety", f"archive member contains drive prefix: {raw_name!r}", phase="archive_extract")

    stripped = raw_name
    while stripped.startswith("./"):
        stripped = stripped[2:]
    stripped = stripped.rstrip("/")
    if not stripped or stripped == ".":
        if is_dir:
            return None
        raise StandaloneE2EError("archive_safety", f"archive member resolves to root: {raw_name!r}", phase="archive_extract")

    parts = PurePosixPath(stripped).parts
    if not parts:
        return None
    for part in parts:
        if part in ("", ".", ".."):
            raise StandaloneE2EError(
                "archive_safety",
                f"archive member contains unsafe path segment {part!r}: {raw_name!r}",
                phase="archive_extract",
            )
    norm = "/".join(parts)
    if FORBIDDEN_ARCHIVE_RE.search(norm):
        raise StandaloneE2EError(
            "archive_safety",
            f"archive contains forbidden Mojang/EULA entry: {norm}",
            phase="archive_extract",
        )
    return norm


def _safe_dest_path(dest_root_real: str, rel_posix: str) -> str:
    candidate = os.path.realpath(os.path.join(dest_root_real, *rel_posix.split("/")))
    if os.path.commonpath([dest_root_real, candidate]) != dest_root_real:
        raise StandaloneE2EError(
            "archive_safety",
            f"archive member escapes extraction root: {rel_posix!r}",
            phase="archive_extract",
        )
    if candidate == dest_root_real:
        raise StandaloneE2EError(
            "archive_safety",
            f"archive member targets extraction root directly: {rel_posix!r}",
            phase="archive_extract",
        )
    return candidate


def _ensure_safe_parent_dir(dest_root_real: str, target_path: str) -> None:
    parent = os.path.dirname(target_path)
    if os.path.commonpath([dest_root_real, parent]) != dest_root_real:
        raise StandaloneE2EError(
            "archive_safety",
            f"refusing to create directory outside extraction root: {parent}",
            phase="archive_extract",
        )
    os.makedirs(parent, mode=0o755, exist_ok=True)
    # Verify no component between dest_root_real and parent is a symlink.
    rel = os.path.relpath(parent, dest_root_real)
    cur = dest_root_real
    if rel != ".":
        for comp in rel.split(os.sep):
            cur = os.path.join(cur, comp)
            if os.path.islink(cur):
                raise StandaloneE2EError(
                    "archive_safety",
                    f"symlink encountered inside extraction path: {cur}",
                    phase="archive_extract",
                )


def _write_stream_bounded(
    src: Any,
    dest_path: str,
    declared_size: int,
    total_written: int,
    mode: int,
    max_single_bytes: int,
    max_total_bytes: int,
) -> int:
    if declared_size < 0 or declared_size > max_single_bytes:
        raise StandaloneE2EError(
            "archive_safety",
            f"archive member size {declared_size} exceeds limit {max_single_bytes}: {dest_path}",
            phase="archive_extract",
        )
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    safe_mode = mode & 0o755
    if (safe_mode & 0o600) == 0:
        safe_mode |= 0o600
    member_written = 0
    fd = os.open(dest_path, flags, safe_mode)
    try:
        with os.fdopen(fd, "wb") as out_fh:
            while True:
                chunk = src.read(EXTRACT_CHUNK_BYTES)
                if not chunk:
                    break
                member_written += len(chunk)
                total_written += len(chunk)
                if member_written > max_single_bytes:
                    raise StandaloneE2EError(
                        "archive_safety",
                        f"archive member exceeded single-file byte limit: {dest_path}",
                        phase="archive_extract",
                    )
                if total_written > max_total_bytes:
                    raise StandaloneE2EError(
                        "archive_safety",
                        f"archive exceeded total extracted byte limit ({max_total_bytes})",
                        phase="archive_extract",
                    )
                out_fh.write(chunk)
    except Exception:
        try:
            os.unlink(dest_path)
        except OSError:
            pass
        raise
    if member_written != declared_size:
        try:
            os.unlink(dest_path)
        except OSError:
            pass
        raise StandaloneE2EError(
            "archive_safety",
            f"archive member size mismatch ({member_written} != {declared_size}): {dest_path}",
            phase="archive_extract",
        )
    os.chmod(dest_path, safe_mode)
    return total_written


def safe_extract_archive(
    archive_path: str,
    dest_dir: str,
    *,
    max_members: int = MAX_ARCHIVE_MEMBERS,
    max_single_bytes: int = MAX_SINGLE_MEMBER_BYTES,
    max_total_bytes: int = MAX_TOTAL_EXTRACTED_BYTES,
) -> dict[str, Any]:
    """Extract a `.tar*` or `.zip` archive safely into an empty owned directory."""
    if not os.path.isfile(archive_path):
        raise StandaloneE2EError(
            "archive_missing",
            f"--archive does not exist or is not a regular file: {archive_path}",
            phase="archive_extract",
        )
    os.makedirs(dest_dir, mode=0o700, exist_ok=True)
    if os.listdir(dest_dir):
        raise StandaloneE2EError(
            "archive_safety",
            f"extraction directory must start empty: {dest_dir}",
            phase="archive_extract",
        )
    dest_root_real = os.path.realpath(dest_dir)
    low = archive_path.lower()
    seen_files: set[str] = set()
    seen_dirs: set[str] = set()
    member_count = 0
    total_bytes = 0

    if low.endswith((".tar", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tar.xz", ".txz")):
        fmt = "tar"
        try:
            with tarfile.open(archive_path, mode="r:*") as tf:
                for member in tf:
                    member_count += 1
                    if member_count > max_members:
                        raise StandaloneE2EError(
                            "archive_safety",
                            f"archive exceeds maximum member count ({max_members})",
                            phase="archive_extract",
                        )
                    if member.issym() or member.islnk() or member.isdev() or member.isfifo():
                        raise StandaloneE2EError(
                            "archive_safety",
                            f"archive contains forbidden link/special member: {member.name!r}",
                            phase="archive_extract",
                        )
                    norm = _normalize_archive_member_path(member.name, is_dir=member.isdir())
                    if norm is None:
                        continue
                    target = _safe_dest_path(dest_root_real, norm)
                    if member.isdir():
                        if norm in seen_files:
                            raise StandaloneE2EError(
                                "archive_safety",
                                f"archive member collides with file: {norm}",
                                phase="archive_extract",
                            )
                        seen_dirs.add(norm)
                        _ensure_safe_parent_dir(dest_root_real, target)
                        os.makedirs(target, mode=0o755, exist_ok=True)
                    elif member.isreg():
                        if norm in seen_files or norm in seen_dirs:
                            raise StandaloneE2EError(
                                "archive_safety",
                                f"archive contains duplicate member path: {norm}",
                                phase="archive_extract",
                            )
                        seen_files.add(norm)
                        _ensure_safe_parent_dir(dest_root_real, target)
                        src = tf.extractfile(member)
                        if src is None:
                            raise StandaloneE2EError(
                                "archive_safety",
                                f"failed to read regular tar member: {norm}",
                                phase="archive_extract",
                            )
                        with src:
                            total_bytes = _write_stream_bounded(
                                src,
                                target,
                                member.size,
                                total_bytes,
                                member.mode,
                                max_single_bytes,
                                max_total_bytes,
                            )
                    else:
                        raise StandaloneE2EError(
                            "archive_safety",
                            f"archive contains unsupported member type: {member.name!r}",
                            phase="archive_extract",
                        )
        except (tarfile.TarError, OSError) as exc:
            if isinstance(exc, StandaloneE2EError):
                raise
            raise StandaloneE2EError(
                "archive_corrupt",
                f"failed to extract tar archive {archive_path}: {exc}",
                phase="archive_extract",
            ) from exc
    elif low.endswith(".zip"):
        fmt = "zip"
        try:
            with zipfile.ZipFile(archive_path, mode="r") as zf:
                for info in zf.infolist():
                    member_count += 1
                    if member_count > max_members:
                        raise StandaloneE2EError(
                            "archive_safety",
                            f"archive exceeds maximum member count ({max_members})",
                            phase="archive_extract",
                        )
                    if info.flag_bits & 0x1:
                        raise StandaloneE2EError(
                            "archive_safety",
                            f"zip archive contains encrypted member: {info.filename!r}",
                            phase="archive_extract",
                        )
                    unix_mode = (info.external_attr >> 16) & 0xFFFF
                    ftype = stat.S_IFMT(unix_mode)
                    if ftype == stat.S_IFLNK or (ftype != 0 and ftype not in (stat.S_IFREG, stat.S_IFDIR)):
                        raise StandaloneE2EError(
                            "archive_safety",
                            f"zip archive contains forbidden link/special member: {info.filename!r}",
                            phase="archive_extract",
                        )
                    is_dir = info.is_dir() or ftype == stat.S_IFDIR
                    norm = _normalize_archive_member_path(info.filename, is_dir=is_dir)
                    if norm is None:
                        continue
                    target = _safe_dest_path(dest_root_real, norm)
                    if is_dir:
                        if norm in seen_files:
                            raise StandaloneE2EError(
                                "archive_safety",
                                f"zip member collides with file: {norm}",
                                phase="archive_extract",
                            )
                        seen_dirs.add(norm)
                        _ensure_safe_parent_dir(dest_root_real, target)
                        os.makedirs(target, mode=0o755, exist_ok=True)
                    else:
                        if norm in seen_files or norm in seen_dirs:
                            raise StandaloneE2EError(
                                "archive_safety",
                                f"zip archive contains duplicate member path: {norm}",
                                phase="archive_extract",
                            )
                        seen_files.add(norm)
                        _ensure_safe_parent_dir(dest_root_real, target)
                        mode = unix_mode if unix_mode else 0o644
                        with zf.open(info, "r") as src:
                            total_bytes = _write_stream_bounded(
                                src,
                                target,
                                info.file_size,
                                total_bytes,
                                mode,
                                max_single_bytes,
                                max_total_bytes,
                            )
        except (zipfile.BadZipFile, OSError) as exc:
            if isinstance(exc, StandaloneE2EError):
                raise
            raise StandaloneE2EError(
                "archive_corrupt",
                f"failed to extract zip archive {archive_path}: {exc}",
                phase="archive_extract",
            ) from exc
    else:
        raise StandaloneE2EError(
            "archive_unsupported",
            f"unsupported archive extension (expected .tar* or .zip): {archive_path}",
            phase="archive_extract",
        )

    if not seen_files:
        raise StandaloneE2EError(
            "archive_empty",
            f"archive extracted zero regular files: {archive_path}",
            phase="archive_extract",
        )

    return {
        "format": fmt,
        "member_count": member_count,
        "file_count": len(seen_files),
        "extracted_bytes": total_bytes,
    }


@dataclass
class BundleLayout:
    root_dir: str
    launcher_path: str
    backend_path: str
    proxy_path: str

    def to_record(self) -> dict[str, str]:
        return {
            "launcher_rel": os.path.relpath(self.launcher_path, self.root_dir),
            "backend_rel": os.path.relpath(self.backend_path, self.root_dir),
            "proxy_rel": os.path.relpath(self.proxy_path, self.root_dir),
        }


def _find_unique_file(root_dir: str, rel_candidates: tuple[str, ...], role: str) -> str:
    hits = [
        os.path.join(root_dir, rel)
        for rel in rel_candidates
        if os.path.isfile(os.path.join(root_dir, rel)) and not os.path.islink(os.path.join(root_dir, rel))
    ]
    if not hits:
        raise StandaloneE2EError(
            "missing_binary",
            f"missing {role} in extracted bundle {root_dir} (checked: {', '.join(rel_candidates)})",
            phase="archive_extract",
        )
    if len(hits) > 1:
        rels = [os.path.relpath(p, root_dir) for p in hits]
        raise StandaloneE2EError(
            "ambiguous_bundle",
            f"multiple {role} candidates in extracted bundle (refusing to guess): {', '.join(rels)}",
            phase="archive_extract",
        )
    return hits[0]


def inspect_extracted_bundle(extract_dir: str) -> BundleLayout:
    entries = sorted(os.listdir(extract_dir))
    if not entries:
        raise StandaloneE2EError("archive_empty", f"extracted directory is empty: {extract_dir}", phase="archive_extract")

    # Determine bundle root without guessing among multiple top-level folders.
    top_launchers = [n for n in LAUNCHER_NAMES if os.path.isfile(os.path.join(extract_dir, n))]
    if top_launchers:
        root_dir = extract_dir
    elif len(entries) == 1 and os.path.isdir(os.path.join(extract_dir, entries[0])):
        root_dir = os.path.join(extract_dir, entries[0])
    else:
        raise StandaloneE2EError(
            "missing_binary",
            f"cannot identify single standalone bundle root in {extract_dir} (entries={entries[:10]})",
            phase="archive_extract",
        )

    launcher_candidates = tuple(
        list(LAUNCHER_NAMES) + [os.path.join("bin", n) for n in LAUNCHER_NAMES]
    )
    launcher_path = _find_unique_file(root_dir, launcher_candidates, "standalone launcher")
    backend_path = _find_unique_file(
        root_dir,
        (BACKEND_BIN_NAME, os.path.join("bin", BACKEND_BIN_NAME)),
        f"backend binary ({BACKEND_BIN_NAME})",
    )
    proxy_path = _find_unique_file(
        root_dir,
        (PROXY_BIN_NAME, os.path.join("bin", PROXY_BIN_NAME)),
        f"proxy binary ({PROXY_BIN_NAME})",
    )

    for label, path in (("launcher", launcher_path), ("backend", backend_path), ("proxy", proxy_path)):
        st = os.lstat(path)
        if not stat.S_ISREG(st.st_mode):
            raise StandaloneE2EError(
                "missing_binary",
                f"{label} is not a regular file: {path}",
                phase="archive_extract",
            )
    return BundleLayout(
        root_dir=root_dir,
        launcher_path=launcher_path,
        backend_path=backend_path,
        proxy_path=proxy_path,
    )


def ensure_executable(path: str, label: str) -> None:
    if not os.access(path, os.X_OK):
        raise StandaloneE2EError(
            "missing_binary",
            f"{label} is not executable: {path}",
            phase="archive_extract",
        )


# ---------------------------------------------------------------------------
# Launcher --help contract inspection (no flag guessing)
# ---------------------------------------------------------------------------


@dataclass
class LauncherContract:
    help_rc: int
    flags: set[str]
    work_dir_flag: Optional[str]
    data_dir_flag: Optional[str]
    config_flag: Optional[str]
    secret_file_flag: Optional[str]
    help_excerpt: str

    def to_record(self) -> dict[str, Any]:
        return {
            "help_rc": self.help_rc,
            "flags": sorted(self.flags),
            "selected": {
                "work_dir_flag": self.work_dir_flag,
                "data_dir_flag": self.data_dir_flag,
                "config_flag": self.config_flag,
                "secret_file_flag": self.secret_file_flag,
            },
        }


def parse_launcher_help_contract(help_rc: int, help_text: str) -> LauncherContract:
    if help_rc != 0:
        raise StandaloneE2EError(
            "missing_launcher_flag",
            f"launcher --help exited with rc={help_rc}; refusing to guess flags\n{help_text[:1000]}",
            phase="preflight",
        )
    flags = set(FLAG_TOKEN_RE.findall(help_text))
    required = ("--online-mode", "--bind", "--port", "--backend", "--proxy")
    missing = [f for f in required if f not in flags]
    if missing:
        raise StandaloneE2EError(
            "missing_launcher_flag",
            f"launcher --help missing required flag(s): {', '.join(missing)} (advertised: {sorted(flags)})",
            phase="preflight",
        )

    def _pick(options: tuple[str, ...]) -> Optional[str]:
        for opt in options:
            if opt in flags:
                return opt
        return None

    data_dir_flag = _pick(("--vanilla-data", "--data-dir"))
    if data_dir_flag is None:
        raise StandaloneE2EError(
            "missing_launcher_flag",
            "launcher --help missing runtime data flag (--vanilla-data or --data-dir)",
            phase="preflight",
        )

    return LauncherContract(
        help_rc=help_rc,
        flags=flags,
        work_dir_flag=_pick(("--work-dir", "--workdir", "--run-dir")),
        data_dir_flag=data_dir_flag,
        config_flag=_pick(("--config",)),
        secret_file_flag=_pick(("--forwarding-secret-file", "--velocity-secret-file", "--secret-file")),
        help_excerpt=help_text[:1200],
    )


def probe_launcher_contract(
    launcher_path: str,
    empty_cwd: str,
    env: dict[str, str],
    redactor: SecretRedactor,
) -> LauncherContract:
    try:
        proc = subprocess.run(
            [launcher_path, "--help"],
            cwd=empty_cwd,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            errors="replace",
            timeout=HELP_TIMEOUT_S,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        raise StandaloneE2EError(
            "ready_timeout",
            f"launcher --help timed out after {HELP_TIMEOUT_S}s",
            phase="preflight",
        ) from exc
    except OSError as exc:
        raise StandaloneE2EError(
            "missing_binary",
            f"failed to execute launcher --help ({launcher_path}): {exc}",
            phase="preflight",
        ) from exc
    combined = redactor.scrub((proc.stdout or "") + "\n" + (proc.stderr or ""))
    return parse_launcher_help_contract(proc.returncode, combined)


# ---------------------------------------------------------------------------
# /proc process tree & TCP loopback verification
# ---------------------------------------------------------------------------


def parse_proc_net_tcp_line(line: str, is_ipv6: bool) -> Optional[dict[str, Any]]:
    parts = line.split()
    if len(parts) < 10 or parts[0] == "sl":
        return None
    local_addr = parts[1]
    state = parts[3]
    if state != "0A":  # TCP_LISTEN
        return None
    try:
        ip_hex, port_hex = local_addr.split(":", 1)
        port = int(port_hex, 16)
        inode = int(parts[9])
        if is_ipv6:
            if len(ip_hex) != 32:
                return None
            raw = b"".join(struct.pack("=I", int(ip_hex[i : i + 8], 16)) for i in range(0, 32, 8))
            addr = ipaddress.IPv6Address(raw)
            is_loopback = addr.is_loopback or (
                addr.ipv4_mapped is not None and addr.ipv4_mapped.is_loopback
            )
            ip_str = str(addr)
        else:
            if len(ip_hex) != 8:
                return None
            raw = struct.pack("=I", int(ip_hex, 16))
            addr4 = ipaddress.IPv4Address(raw)
            is_loopback = addr4.is_loopback
            ip_str = str(addr4)
    except (ValueError, struct.error):
        return None
    return {
        "proto": "tcp6" if is_ipv6 else "tcp",
        "ip": ip_str,
        "port": port,
        "loopback": is_loopback,
        "inode": inode,
    }


def _read_proc_stat_state_ppid(pid: int) -> Optional[tuple[str, int]]:
    try:
        with open(f"/proc/{pid}/stat", "r", encoding="utf-8", errors="replace") as fh:
            raw = fh.read()
        rp = raw.rfind(")")
        if rp < 0:
            return None
        fields = raw[rp + 2 :].split()
        if len(fields) < 2:
            return None
        return fields[0], int(fields[1])
    except (OSError, ValueError):
        return None


def _read_proc_comm(pid: int) -> str:
    try:
        with open(f"/proc/{pid}/comm", "r", encoding="utf-8", errors="replace") as fh:
            return fh.read().strip()
    except OSError:
        return ""


def pid_is_alive(pid: int) -> bool:
    st = _read_proc_stat_state_ppid(pid)
    if st is not None:
        return st[0] != "Z"
    if os.path.isdir("/proc"):
        return False
    try:
        os.kill(pid, 0)
        return True
    except OSError as exc:
        return exc.errno != errno.ESRCH


def snapshot_descendants(root_pid: int) -> dict[int, str]:
    """Return {pid: comm} for root_pid and all live descendants discovered via /proc."""
    if not os.path.isdir("/proc"):
        return {root_pid: ""} if pid_is_alive(root_pid) else {}

    found: dict[int, str] = {}
    queue: deque[int] = deque([root_pid])
    while queue:
        pid = queue.popleft()
        if pid in found:
            continue
        st = _read_proc_stat_state_ppid(pid)
        if st is None or st[0] == "Z":
            continue
        found[pid] = _read_proc_comm(pid)
        task_dir = f"/proc/{pid}/task"
        try:
            tids = os.listdir(task_dir)
        except OSError:
            tids = []
        for tid in tids:
            try:
                with open(os.path.join(task_dir, tid, "children"), "r", encoding="utf-8") as fh:
                    for tok in fh.read().split():
                        cpid = int(tok)
                        if cpid not in found:
                            queue.append(cpid)
            except (OSError, ValueError):
                continue

    # Fallback PPID sweep catches children missing from task/*/children.
    if found:
        changed = True
        while changed:
            changed = False
            try:
                entries = os.listdir("/proc")
            except OSError:
                break
            for entry in entries:
                if not entry.isdigit():
                    continue
                cpid = int(entry)
                if cpid in found:
                    continue
                st = _read_proc_stat_state_ppid(cpid)
                if st is not None and st[0] != "Z" and st[1] in found:
                    found[cpid] = _read_proc_comm(cpid)
                    changed = True
    return found


def list_owned_listeners(pids: dict[int, str]) -> list[dict[str, Any]]:
    if not os.path.isdir("/proc"):
        raise StandaloneE2EError(
            "loopback_unverifiable",
            "/proc filesystem unavailable; cannot independently verify listening sockets",
            phase="loopback",
        )
    inode_owner: dict[int, tuple[int, str]] = {}
    for pid, comm in pids.items():
        fd_dir = f"/proc/{pid}/fd"
        try:
            fds = os.listdir(fd_dir)
        except OSError:
            continue
        for fd_name in fds:
            try:
                target = os.readlink(os.path.join(fd_dir, fd_name))
            except OSError:
                continue
            if target.startswith("socket:[") and target.endswith("]"):
                try:
                    ino = int(target[8:-1])
                    inode_owner[ino] = (pid, comm)
                except ValueError:
                    continue

    listeners: list[dict[str, Any]] = []
    for table_path, is_v6 in (("/proc/net/tcp", False), ("/proc/net/tcp6", True)):
        if not os.path.isfile(table_path):
            continue
        try:
            with open(table_path, "r", encoding="utf-8") as fh:
                lines = fh.readlines()
        except OSError:
            continue
        for line in lines:
            parsed = parse_proc_net_tcp_line(line, is_ipv6=is_v6)
            if parsed is None:
                continue
            owner = inode_owner.get(parsed["inode"])
            if owner is not None:
                parsed["pid"] = owner[0]
                parsed["comm"] = owner[1]
                listeners.append(parsed)
    return listeners


def _bind_loopback_probe(port: int) -> socket.socket:
    """Bind/listen exactly as xbeichen and xbeichen_proxy do (SO_REUSEADDR).

    Active listeners still fail EADDRINUSE; TCP TIME_WAIT from a prior
    same-port process generation must not be mistaken for a live owner.
    """
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind(("127.0.0.1", port))
        sock.listen(1)
    except OSError:
        sock.close()
        raise
    return sock


def verify_port_bindable_loopback(port: int, phase: str) -> None:
    try:
        sock = _bind_loopback_probe(port)
    except OSError as exc:
        raise StandaloneE2EError(
            "port_unavailable",
            f"controlled loopback port 127.0.0.1:{port} cannot bind/listen: {exc}",
            phase=phase,
        ) from exc
    sock.close()


def allocate_distinct_ports(requested_public: int, count: int = 2) -> list[int]:
    ports: list[int] = []
    held: list[socket.socket] = []
    try:
        if requested_public > 0:
            try:
                s = _bind_loopback_probe(requested_public)
            except OSError as exc:
                raise StandaloneE2EError(
                    "port_unavailable",
                    f"requested --port 127.0.0.1:{requested_public} is already in use or unavailable: {exc}",
                    phase="preflight",
                ) from exc
            held.append(s)
            ports.append(requested_public)
        while len(ports) < count:
            s = _bind_loopback_probe(0)
            p = int(s.getsockname()[1])
            if p in ports:
                s.close()
                continue
            held.append(s)
            ports.append(p)
        return ports
    finally:
        for s in held:
            s.close()


def wait_port_closed(port: int, timeout: float = PORT_CLOSE_TIMEOUT_S) -> bool:
    deadline = time.monotonic() + timeout
    while True:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.25):
                pass
        except OSError:
            return True
        if time.monotonic() >= deadline:
            return False
        time.sleep(0.05)


# ---------------------------------------------------------------------------
# Managed process tree (captures logs, detects child failures, tests SIGTERM)
# ---------------------------------------------------------------------------


class ManagedTree:
    def __init__(
        self,
        cmd: list[str],
        cwd: str,
        env: dict[str, str],
        log_dir: str,
        label: str,
        redactor: SecretRedactor,
    ) -> None:
        self.cmd = list(cmd)
        self.cwd = cwd
        self.label = label
        self.redactor = redactor
        os.makedirs(log_dir, mode=0o700, exist_ok=True)
        self.stdout_log_path = os.path.join(log_dir, f"{label}.stdout.log")
        self.stderr_log_path = os.path.join(log_dir, f"{label}.stderr.log")
        self._out_fh = open(self.stdout_log_path, "w", encoding="utf-8", errors="replace", buffering=1)
        self._err_fh = open(self.stderr_log_path, "w", encoding="utf-8", errors="replace", buffering=1)
        os.chmod(self.stdout_log_path, 0o600)
        os.chmod(self.stderr_log_path, 0o600)

        self._lock = threading.Lock()
        self._log_event = threading.Event()
        self.stdout_lines: deque[str] = deque(maxlen=1000)
        self.stderr_lines: deque[str] = deque(maxlen=1000)
        self.backend_ready: Optional[tuple[int, int, str, str]] = None
        self.backend_port_hint: Optional[int] = None
        self.proxy_ready: Optional[tuple[str, int]] = None
        self.fatal_lines: list[str] = []
        self.raw_secret_leaked = False
        self.known_pids: dict[int, str] = {}

        try:
            self.proc = subprocess.Popen(
                cmd,
                cwd=cwd,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                errors="replace",
                bufsize=1,
                start_new_session=True,
            )
        except OSError as exc:
            self._close_logs()
            raise StandaloneE2EError(
                "missing_binary",
                f"[{label}] failed to spawn {cmd[0]}: {exc}",
                phase=label,
            ) from exc

        self.known_pids[self.proc.pid] = os.path.basename(cmd[0])
        self._out_thread = threading.Thread(
            target=self._drain, args=(self.proc.stdout, self.stdout_lines, self._out_fh), daemon=True
        )
        self._err_thread = threading.Thread(
            target=self._drain, args=(self.proc.stderr, self.stderr_lines, self._err_fh), daemon=True
        )
        self._out_thread.start()
        self._err_thread.start()

    def _close_logs(self) -> None:
        for fh in (self._out_fh, self._err_fh):
            try:
                fh.close()
            except OSError:
                pass

    def _drain(self, stream: Any, buf: deque[str], fh: Any) -> None:
        if stream is None:
            return
        try:
            for raw in stream:
                line = raw.rstrip("\r\n")
                if self.redactor.contains_any(line):
                    with self._lock:
                        self.raw_secret_leaked = True
                safe = self.redactor.scrub(line)
                with self._lock:
                    buf.append(safe)
                    m_be = BACKEND_READY_LINE_RE.search(safe)
                    if m_be and self.backend_ready is None:
                        self.backend_ready = (
                            int(m_be.group(1)),
                            int(m_be.group(2)),
                            m_be.group(3),
                            m_be.group(4),
                        )
                    m_bp = BACKEND_PORT_ALT_RE.search(safe)
                    if m_bp and self.backend_port_hint is None:
                        self.backend_port_hint = int(m_bp.group(1))
                    m_px = PROXY_READY_LINE_RE.search(safe)
                    if m_px and self.proxy_ready is None:
                        host = m_px.group(1) or m_px.group(2)
                        self.proxy_ready = (host, int(m_px.group(3)))
                    if FATAL_CRASH_RE.search(safe):
                        self.fatal_lines.append(safe)
                try:
                    fh.write(safe + "\n")
                except OSError:
                    pass
                self._log_event.set()
        finally:
            try:
                stream.close()
            except OSError:
                pass

    def refresh_pids(self) -> dict[int, str]:
        live = snapshot_descendants(self.proc.pid)
        with self._lock:
            self.known_pids.update(live)
        return live

    def tail_text(self, n: int = 30) -> str:
        with self._lock:
            out = list(self.stdout_lines)[-n:]
            err = list(self.stderr_lines)[-n:]
        parts = []
        if out:
            parts.append("stdout:\n" + "\n".join(out))
        if err:
            parts.append("stderr:\n" + "\n".join(err))
        return "\n".join(parts)

    def combined_output(self) -> str:
        with self._lock:
            return "\n".join(list(self.stdout_lines) + list(self.stderr_lines))

    def check_healthy(self, phase: str) -> None:
        rc = self.proc.poll()
        if rc is not None:
            self._join_readers(1.0)
            raise StandaloneE2EError(
                "early_child_exit",
                f"[{self.label}] exited unexpectedly with rc={rc}\n{self.tail_text()}",
                phase=phase,
            )
        with self._lock:
            fatals = list(self.fatal_lines)
        if fatals:
            raise StandaloneE2EError(
                "early_child_exit",
                f"[{self.label}] emitted fatal crash marker: {fatals[0]}\n{self.tail_text()}",
                phase=phase,
            )

    def wait_until(
        self,
        predicate: Callable[[], bool],
        desc: str,
        timeout: float,
        phase: str,
    ) -> None:
        deadline = time.monotonic() + timeout
        while True:
            self.refresh_pids()
            if predicate():
                self.check_healthy(phase)
                return
            self.check_healthy(phase)
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise StandaloneE2EError(
                    "ready_timeout",
                    f"[{self.label}] timed out after {timeout:.1f}s waiting for {desc}\n{self.tail_text()}",
                    phase=phase,
                )
            self._log_event.wait(timeout=min(0.1, rem))
            self._log_event.clear()

    def wait_exit_raw(self, timeout: float) -> Optional[int]:
        try:
            rc = self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            return None
        self._join_readers(THREAD_JOIN_TIMEOUT_S)
        return rc

    def _join_readers(self, timeout: float) -> None:
        self._out_thread.join(timeout=timeout)
        self._err_thread.join(timeout=timeout)
        self._close_logs()

    def sigterm_and_verify(
        self,
        timeout: float = STOP_TIMEOUT_S,
        ports_to_check: tuple[int, ...] = (),
    ) -> dict[str, Any]:
        """Send SIGTERM strictly to the root PID and verify all descendants stop."""
        t0 = time.monotonic()
        before = self.refresh_pids()
        with self._lock:
            all_tracked = dict(self.known_pids)
        all_tracked.update(before)

        if self.proc.poll() is None:
            try:
                os.kill(self.proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass

        deadline = time.monotonic() + timeout
        rc: Optional[int] = None
        survivors: list[dict[str, Any]] = []
        while True:
            if rc is None:
                rc = self.proc.poll()
            still_alive = []
            for pid, comm in sorted(all_tracked.items()):
                if pid_is_alive(pid):
                    still_alive.append({"pid": pid, "comm": comm})
            if rc is not None and not still_alive:
                break
            if time.monotonic() >= deadline:
                survivors = still_alive
                if rc is None:
                    survivors.append({"pid": self.proc.pid, "comm": all_tracked.get(self.proc.pid, self.label), "root": True})
                break
            time.sleep(0.05)

        elapsed_ms = round((time.monotonic() - t0) * 1000.0, 1)
        ports_closed: dict[str, bool] = {}
        if not survivors:
            for p in ports_to_check:
                ports_closed[str(p)] = wait_port_closed(p, timeout=PORT_CLOSE_TIMEOUT_S)
        else:
            self.force_cleanup()
            for p in ports_to_check:
                ports_closed[str(p)] = wait_port_closed(p, timeout=1.0)

        self._join_readers(THREAD_JOIN_TIMEOUT_S)
        all_ports_closed = all(ports_closed.values()) if ports_closed else True
        clean_exit = rc in (0, -signal.SIGTERM, 128 + signal.SIGTERM)
        ok = (not survivors) and all_ports_closed and clean_exit
        return {
            "ok": ok,
            "root_pid": self.proc.pid,
            "exit_code": rc,
            "tracked_pids": [{"pid": pid, "comm": comm} for pid, comm in sorted(all_tracked.items())],
            "survivors": survivors,
            "ports_closed": ports_closed,
            "elapsed_ms": elapsed_ms,
        }

    def force_cleanup(self) -> None:
        with self._lock:
            tracked = dict(self.known_pids)
        live = snapshot_descendants(self.proc.pid)
        tracked.update(live)
        pgid: Optional[int] = None
        try:
            pgid = os.getpgid(self.proc.pid)
        except OSError:
            pgid = None

        if self.proc.poll() is None:
            try:
                if pgid is not None:
                    os.killpg(pgid, signal.SIGTERM)
                else:
                    self.proc.terminate()
            except OSError:
                pass
            try:
                self.proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                pass

        for pid in list(tracked.keys()):
            if pid_is_alive(pid):
                try:
                    os.kill(pid, signal.SIGKILL)
                except OSError:
                    pass
        if pgid is not None:
            try:
                os.killpg(pgid, signal.SIGKILL)
            except OSError:
                pass
        if self.proc.poll() is None:
            try:
                self.proc.kill()
                self.proc.wait(timeout=2.0)
            except (OSError, subprocess.TimeoutExpired):
                pass
        self._join_readers(1.0)


# ---------------------------------------------------------------------------
# Extended MC 26.4 client reusing tools/stage2_e2e.py
# ---------------------------------------------------------------------------


@dataclass
class StandalonePlayState(s2.PlayState):
    player_positions: list[dict[str, Any]] = field(default_factory=list)
    commands_parsed: Optional[dict[str, Any]] = None
    commands_error: Optional[str] = None
    saw_commands_packet: bool = False


class StandaloneClient(s2.MCClient):
    def __init__(
        self,
        host: str,
        port: int,
        name: str,
        proto_info: VanillaProtocolInfo,
        protocol: int = DEFAULT_PROTOCOL,
        timeout: float = CLIENT_TIMEOUT_S,
    ) -> None:
        if protocol not in SUPPORTED_PROTOCOLS:
            raise ValueError(f"unsupported protocol version {protocol!r} (expected one of {SUPPORTED_PROTOCOLS})")
        super().__init__(host, port, name, timeout=timeout)
        self.protocol = protocol
        self.proto_info = proto_info
        self.play: StandalonePlayState = StandalonePlayState()
        self.disconnect_reason: Optional[str] = None

    def send_client_information(self, view_distance: int = 2) -> None:
        # Matches tools/wire_parity_diff.py WireParityClient.send_client_information.
        w = s2.PacketWriter()
        w.write_str("en_us")
        w.write_i8(view_distance)
        w.write_varint(0)
        w.write_bool(True)
        w.write_u8(0x7F)
        w.write_varint(1)
        w.write_bool(False)
        w.write_bool(True)
        w.write_varint(0)
        self.send(s2.CONFIG_SB_CLIENT_INFORMATION, w.to_bytes())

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
        super().send_move_pos_rot(
            x, y, z, y_rot, x_rot, on_ground=on_ground, horizontal_collision=horizontal_collision
        )
        # Matches tools/wire_parity_diff.py WireParityClient.send_move_pos_rot.
        self.send(PLAY_SB_CLIENT_TICK_END, b"")

    def complete_login(
        self,
        forwarding_secret: Optional[str] = None,
        client_ip: str = "127.0.0.1",
        timeout: float = CLIENT_TIMEOUT_S,
    ) -> dict[str, Any]:
        # Override s2.MCClient.complete_login so handshake uses self.protocol (779 or 778).
        self.send_handshake(self.protocol, s2.INTENT_LOGIN, host=self.host)
        self.send_hello()
        staged_compression: Optional[int] = None
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] login timed out")
            pkt_id, payload = self.recv_packet(timeout=rem)
            if pkt_id == s2.LOGIN_CB_DISCONNECT:
                r = s2.PacketReader(payload)
                reason = r.read_str(262144)
                raise s2.E2EError(f"[{self.name}] unexpected LoginDisconnect: {reason}")
            if pkt_id == s2.LOGIN_CB_CUSTOM_QUERY:
                r = s2.PacketReader(payload)
                msg_id = r.read_varint()
                channel = r.read_str()
                data = r.read_remaining()
                if channel != s2.VELOCITY_CHANNEL:
                    self.send_custom_query_answer(msg_id, None)
                    continue
                if forwarding_secret is None:
                    raise s2.E2EError(
                        f"[{self.name}] server requested {s2.VELOCITY_CHANNEL} but no secret provided"
                    )
                req_ver = data[0] if data else 4
                signed = s2.build_modern_forwarding_payload(
                    forwarding_secret, req_ver, client_ip, self.uuid, self.name, []
                )
                self.send_custom_query_answer(msg_id, signed)
            elif pkt_id == s2.LOGIN_CB_SETUP_COMPRESSION:
                r = s2.PacketReader(payload)
                staged_compression = r.read_varint()
            elif pkt_id == s2.LOGIN_CB_LOGIN_FINISHED:
                info = s2.parse_login_finished(payload)
                if info["name"] != self.name:
                    raise s2.E2EError(
                        f"[{self.name}] LoginFinished name mismatch: {info['name']!r}"
                    )
                self.uuid = info["uuid"]
                # LoginAcknowledged stays uncompressed; compression activates immediately after.
                self.send_login_ack()
                if staged_compression is not None and staged_compression >= 0:
                    if (info["options"] & s2.CONNECTION_OPT_COMPRESSION) == 0:
                        raise s2.E2EError(
                            f"[{self.name}] SetupCompression({staged_compression}) sent without "
                            f"CONNECTION_OPT_COMPRESSION bit in LoginFinished.options={info['options']}"
                        )
                    self.compression_threshold = staged_compression
                return info
            elif pkt_id == s2.LOGIN_CB_KEY:
                raise s2.E2EError(f"[{self.name}] unexpected encryption request (online mode?)")
            else:
                raise s2.E2EError(f"[{self.name}] unexpected Login packet id={pkt_id}")

    def complete_configuration(
        self, echo_known_packs: bool = True, timeout: float = MILESTONE_TIMEOUT_S
    ) -> None:
        # Matches tools/wire_parity_diff.py WireParityClient.complete_configuration.
        self.send_client_information()
        super().complete_configuration(echo_known_packs=echo_known_packs, timeout=timeout)

    def send_chat_command(self, command: str) -> None:
        clean = command.lstrip("/")
        w = s2.PacketWriter()
        w.write_str(clean)
        self.send(s2.PLAY_SB_CHAT_COMMAND, w.to_bytes())

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        if pkt_id == s2.PLAY_CB_DISCONNECT:
            r = s2.PacketReader(payload)
            reason = s2.text_component_plain(r.read_nbt_network_tag())
            self.disconnect_reason = reason
            raise s2.E2EError(f"[{self.name}] PlayDisconnect: {reason}")
        if pkt_id == self.proto_info.commands_packet_id:
            self.play.saw_commands_packet = True
            try:
                self.play.commands_parsed = parse_commands_packet(
                    payload,
                    self.proto_info.arg_types_by_id,
                    self.proto_info.sugg_types_by_id,
                )
            except Exception as exc:
                self.play.commands_error = str(exc)
            return
        if pkt_id == s2.PLAY_CB_PLAYER_POSITION:
            pos = s2.parse_player_position(payload)
            self.play.player_positions.append(pos)
            self.play.player_position = pos
            self.send_accept_teleport(
                pos["teleport_id"], pos["x"], pos["y"], pos["z"], pos["y_rot"], pos["x_rot"]
            )
            self.send_player_loaded()
            return
        super().handle_play_packet(pkt_id, payload)

    def pump_until_checked(
        self,
        predicate: Callable[[], bool],
        desc: str,
        timeout: float = MILESTONE_TIMEOUT_S,
        check_alive: Optional[Callable[[], None]] = None,
    ) -> None:
        if predicate():
            return
        deadline = time.monotonic() + timeout
        while True:
            if check_alive is not None:
                check_alive()
            if predicate():
                return
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise s2.E2EError(f"[{self.name}] timed out waiting for: {desc}")
            slice_t = min(0.25, rem)
            try:
                pkt_id, payload = self.recv_packet(timeout=slice_t)
            except TimeoutError:
                continue
            self.handle_play_packet(pkt_id, payload)

    def wait_play_joined(
        self,
        min_chunks: int = 1,
        timeout: float = MILESTONE_TIMEOUT_S,
        check_alive: Optional[Callable[[], None]] = None,
    ) -> None:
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
                and len(st.chunks) >= min_chunks
                and st.player_position is not None
            )

        self.pump_until_checked(
            ready,
            f"Play join sequence (>={min_chunks} chunks)",
            timeout=timeout,
            check_alive=check_alive,
        )


class LoginPacer:
    """Explicit per-IP turns spaced beyond the proxy's 3000ms login cooldown."""

    def __init__(self, min_interval_s: float = LOGIN_PACE_INTERVAL_S) -> None:
        self.min_interval_s = min_interval_s
        self._last_login: dict[str, float] = {}

    def wait_turn(
        self,
        client_ip: str,
        check_alive: Optional[Callable[[], None]] = None,
        pump: Optional[Callable[[float], None]] = None,
    ) -> None:
        last = self._last_login.get(client_ip)
        if last is None:
            return
        deadline = last + self.min_interval_s
        while True:
            if check_alive is not None:
                check_alive()
            rem = deadline - time.monotonic()
            if rem <= 0.0:
                return
            slice_t = min(0.05, rem)
            if pump is not None:
                pump(slice_t)
            else:
                time.sleep(slice_t)

    def mark_login(self, client_ip: str) -> None:
        self._last_login[client_ip] = time.monotonic()


def _pump_play_clients_once(clients: list[Optional[StandaloneClient]], timeout: float) -> None:
    active = [client for client in clients if client is not None]
    if not active or timeout <= 0.0:
        return
    each = timeout / len(active)
    for client in active:
        assert client is not None
        try:
            pkt_id, payload = client.recv_packet(timeout=each)
        except TimeoutError:
            continue
        client.handle_play_packet(pkt_id, payload)


def pump_play_clients_until_checked(
    clients: list[StandaloneClient],
    predicate: Callable[[], bool],
    desc: str,
    timeout: float = MILESTONE_TIMEOUT_S,
    check_alive: Optional[Callable[[], None]] = None,
) -> None:
    if predicate():
        return
    deadline = time.monotonic() + timeout
    while True:
        if check_alive is not None:
            check_alive()
        if predicate():
            return
        rem = deadline - time.monotonic()
        if rem <= 0:
            raise s2.E2EError(f"timed out waiting for: {desc}")
        _pump_play_clients_once(clients, min(0.25, rem))


# ---------------------------------------------------------------------------
# Wire & security checks
# ---------------------------------------------------------------------------


def probe_status(
    port: int,
    proto_info: VanillaProtocolInfo,
    protocol: int = DEFAULT_PROTOCOL,
    timeout: float = CLIENT_TIMEOUT_S,
) -> dict[str, Any]:
    client = StandaloneClient("127.0.0.1", port, "StatusProbe", proto_info, protocol=protocol, timeout=timeout)
    try:
        client.send_handshake(protocol, s2.INTENT_STATUS, host="127.0.0.1")
        client.send(s2.STATUS_SB_STATUS_REQUEST, b"")
        pkt_id, payload = client.recv_packet(timeout=timeout)
        if pkt_id != s2.STATUS_CB_STATUS_RESPONSE:
            raise StandaloneE2EError(
                "wire_protocol_error",
                f"expected StatusResponse (0), got packet id={pkt_id}",
                phase="status",
            )
        status = json.loads(s2.PacketReader(payload).read_str(262144))
        ver = status.get("version", {})
        if ver.get("protocol") != protocol:
            raise StandaloneE2EError(
                "wire_protocol_error",
                f"status protocol mismatch: got {ver.get('protocol')!r}, expected {protocol}",
                phase="status",
            )
        if not ver.get("name"):
            raise StandaloneE2EError(
                "wire_protocol_error",
                f"status missing version.name: {status}",
                phase="status",
            )
        nonce = 0x1A2B3C4D5E6F
        pw = s2.PacketWriter()
        pw.write_i64_be(nonce)
        client.send(s2.STATUS_SB_PING_REQUEST, pw.to_bytes())
        pkt_id, payload = client.recv_packet(timeout=timeout)
        if pkt_id != s2.STATUS_CB_PONG_RESPONSE:
            raise StandaloneE2EError(
                "wire_protocol_error",
                f"expected PongResponse (1), got packet id={pkt_id}",
                phase="status",
            )
        got_nonce = s2.PacketReader(payload).read_i64_be()
        if got_nonce != nonce:
            raise StandaloneE2EError(
                "wire_protocol_error",
                f"pong nonce mismatch: got {got_nonce}, expected {nonce}",
                phase="status",
            )
        return {
            "version_name": ver.get("name"),
            "protocol": ver.get("protocol"),
            "online_players": status.get("players", {}).get("online"),
            "max_players": status.get("players", {}).get("max"),
            "pong_nonce_matched": True,
        }
    finally:
        client.close()


def wait_status_online_count(
    port: int,
    expected: int,
    proto_info: VanillaProtocolInfo,
    protocol: int = DEFAULT_PROTOCOL,
    timeout: float = QUIT_STATUS_TIMEOUT_S,
) -> dict[str, Any]:
    deadline = time.monotonic() + timeout
    last: Optional[dict[str, Any]] = None
    while True:
        last = probe_status(
            port,
            proto_info,
            protocol=protocol,
            timeout=min(3.0, max(0.5, deadline - time.monotonic())),
        )
        if last.get("online_players") == expected:
            return last
        if time.monotonic() >= deadline:
            raise StandaloneE2EError(
                "wire_protocol_error",
                f"expected status online_players={expected} after quit, last={last}",
                phase="quit",
            )
        time.sleep(0.05)


def verify_signed_only_rejects_direct_join(
    backend_port: int,
    proto_info: VanillaProtocolInfo,
    phase: str,
    protocol: int = DEFAULT_PROTOCOL,
    pacer: Optional[LoginPacer] = None,
    check_alive: Optional[Callable[[], None]] = None,
) -> dict[str, Any]:
    """Verify backend demands Velocity v4 forwarding and rejects plain + tampered direct joins."""
    results: dict[str, Any] = {"protocol": protocol}
    if pacer is None:
        pacer = LoginPacer()

    # 1. Plain direct join (answers CustomQuery with has_payload=False)
    pacer.wait_turn(LOGIN_CLIENT_IP, check_alive)
    plain = StandaloneClient("127.0.0.1", backend_port, "DirectPlain", proto_info, protocol=protocol, timeout=CLIENT_TIMEOUT_S)
    try:
        plain.send_handshake(protocol, s2.INTENT_LOGIN, host="127.0.0.1")
        pacer.mark_login(LOGIN_CLIENT_IP)
        plain.send_hello()
        pkt_id, payload = plain.recv_packet(timeout=CLIENT_TIMEOUT_S)
        if pkt_id != s2.LOGIN_CB_CUSTOM_QUERY:
            raise StandaloneE2EError(
                "direct_join_not_rejected",
                f"backend did not issue velocity CustomQuery on direct join (got packet id={pkt_id})",
                phase=phase,
            )
        r = s2.PacketReader(payload)
        msg_id = r.read_varint()
        channel = r.read_str()
        data = r.read_remaining()
        if channel != s2.VELOCITY_CHANNEL:
            raise StandaloneE2EError(
                "direct_join_not_rejected",
                f"unexpected CustomQuery channel {channel!r} (expected {s2.VELOCITY_CHANNEL!r})",
                phase=phase,
            )
        req_ver = data[0] if data else 0
        plain.send_custom_query_answer(msg_id, None)
        pkt_id, dpay = plain.recv_packet(timeout=CLIENT_TIMEOUT_S)
        if pkt_id != s2.LOGIN_CB_DISCONNECT:
            raise StandaloneE2EError(
                "direct_join_not_rejected",
                f"backend accepted or mis-handled plain direct join (got packet id={pkt_id})",
                phase=phase,
            )
        reason = s2.PacketReader(dpay).read_str(262144)
        if not reason.strip():
            raise StandaloneE2EError(
                "direct_join_not_rejected",
                "backend LoginDisconnect reason was empty on plain direct join",
                phase=phase,
            )
        plain.expect_eof(timeout=3.0)
        results["plain_no_payload"] = {
            "rejected": True,
            "channel": channel,
            "requested_version": req_ver,
            "disconnect_reason": reason,
        }
    finally:
        plain.close()

    # 2. Tampered HMAC-SHA256 direct join using a random bogus secret
    bogus_secret = secrets.token_hex(32)
    pacer.wait_turn(LOGIN_CLIENT_IP, check_alive)
    tamper = StandaloneClient("127.0.0.1", backend_port, "DirectTamper", proto_info, protocol=protocol, timeout=CLIENT_TIMEOUT_S)
    try:
        tamper.send_handshake(protocol, s2.INTENT_LOGIN, host="127.0.0.1")
        pacer.mark_login(LOGIN_CLIENT_IP)
        tamper.send_hello()
        pkt_id, payload = tamper.recv_packet(timeout=CLIENT_TIMEOUT_S)
        if pkt_id != s2.LOGIN_CB_CUSTOM_QUERY:
            raise StandaloneE2EError(
                "direct_join_not_rejected",
                f"tampered direct join did not receive CustomQuery (got packet id={pkt_id})",
                phase=phase,
            )
        r = s2.PacketReader(payload)
        msg_id = r.read_varint()
        _channel = r.read_str()
        data = r.read_remaining()
        req_ver = data[0] if data else 4
        forged = bytearray(
            s2.build_modern_forwarding_payload(
                bogus_secret, req_ver, "127.0.0.1", tamper.uuid, tamper.name, []
            )
        )
        forged[0] ^= 0xFF
        tamper.send_custom_query_answer(msg_id, bytes(forged))
        pkt_id, dpay = tamper.recv_packet(timeout=CLIENT_TIMEOUT_S)
        if pkt_id != s2.LOGIN_CB_DISCONNECT:
            raise StandaloneE2EError(
                "direct_join_not_rejected",
                f"backend accepted forged HMAC forwarding payload (got packet id={pkt_id})",
                phase=phase,
            )
        reason = s2.PacketReader(dpay).read_str(262144)
        tamper.expect_eof(timeout=3.0)
        results["tampered_hmac"] = {
            "rejected": True,
            "disconnect_reason": reason,
        }
    finally:
        tamper.close()

    return results


def verify_loopback_sockets(
    trees: list[ManagedTree],
    required_ports: dict[str, int],
    phase: str,
) -> dict[str, Any]:
    pids: dict[int, str] = {}
    for tree in trees:
        pids.update(tree.refresh_pids())
    listeners = list_owned_listeners(pids)
    non_loopback = [entry for entry in listeners if not entry["loopback"]]
    if non_loopback:
        raise StandaloneE2EError(
            "non_loopback_bind",
            f"non-loopback LISTEN socket(s) detected: {non_loopback}",
            phase=phase,
        )
    by_role: dict[str, list[dict[str, Any]]] = {}
    for role, port in required_ports.items():
        matched = [entry for entry in listeners if entry["port"] == port]
        if not matched:
            raise StandaloneE2EError(
                "non_loopback_bind",
                f"expected {role} LISTEN socket on 127.0.0.1:{port}, observed={listeners}",
                phase=phase,
            )
        if not all(entry["loopback"] for entry in matched):
            raise StandaloneE2EError(
                "non_loopback_bind",
                f"{role} port {port} bound to non-loopback address: {matched}",
                phase=phase,
            )
        by_role[role] = matched
    return {
        "all_listeners_loopback": True,
        "listener_count": len(listeners),
        "listeners": listeners,
        "roles": by_role,
    }


def _find_secret_file(work_dir: str, phase: str) -> str:
    direct = os.path.join(work_dir, "forwarding.secret")
    if os.path.lexists(direct):
        return direct
    found: list[str] = []
    for sub in (work_dir, os.path.join(work_dir, "config")):
        if not os.path.isdir(sub):
            continue
        for name in sorted(os.listdir(sub)):
            if name.endswith(".secret"):
                found.append(os.path.join(sub, name))
    if not found:
        raise StandaloneE2EError(
            "persistence_failed",
            f"no forwarding secret file found in {work_dir}",
            phase=phase,
        )
    if len(found) > 1:
        raise StandaloneE2EError(
            "ambiguous_bundle",
            f"multiple secret files found in {work_dir} (refusing to guess): {found}",
            phase=phase,
        )
    return found[0]


def inspect_secret_key(
    work_dir: str,
    redactor: SecretRedactor,
    phase: str,
    previous_digest: Optional[str] = None,
    secret_path: Optional[str] = None,
) -> tuple[str, dict[str, Any]]:
    """Verify forwarding secret exists, is owner-only, non-placeholder, and persisted.

    Never outputs or records secret contents (or full secret digest).
    """
    path = secret_path if secret_path is not None else _find_secret_file(work_dir, phase)
    if not os.path.lexists(path):
        raise StandaloneE2EError("persistence_failed", f"secret file missing: {path}", phase=phase)
    lst = os.lstat(path)
    if stat.S_ISLNK(lst.st_mode) or not stat.S_ISREG(lst.st_mode):
        raise StandaloneE2EError(
            "persistence_failed",
            f"secret file must be a regular non-symlink file: {path}",
            phase=phase,
        )
    mode = stat.S_IMODE(lst.st_mode)
    owner_only = (mode & 0o077) == 0
    if not owner_only:
        raise StandaloneE2EError(
            "persistence_failed",
            f"secret file permissions too permissive ({oct(mode)}, expected owner-only): {path}",
            phase=phase,
        )
    if lst.st_size > MAX_SECRET_BYTES:
        raise StandaloneE2EError(
            "persistence_failed",
            f"secret file exceeds max size ({MAX_SECRET_BYTES} bytes): {path}",
            phase=phase,
        )
    with open(path, "rb") as fh:
        raw = fh.read(MAX_SECRET_BYTES + 1)
    trimmed = raw.rstrip(b"\r\n")
    if len(trimmed) < MIN_SECRET_BYTES:
        raise StandaloneE2EError(
            "persistence_failed",
            f"secret file too short ({len(trimmed)} bytes; min {MIN_SECRET_BYTES}): {path}",
            phase=phase,
        )
    try:
        text = trimmed.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise StandaloneE2EError(
            "persistence_failed",
            f"secret file is not valid UTF-8: {exc}",
            phase=phase,
        ) from exc
    if text.strip().lower() == SECRET_PLACEHOLDER.lower():
        raise StandaloneE2EError(
            "persistence_failed",
            "secret file contains forbidden placeholder value",
            phase=phase,
        )
    redactor.add(text)
    if text != text.strip():
        redactor.add(text.strip())
    digest = hashlib.sha256(raw).hexdigest()
    persisted_unchanged: Optional[bool] = None
    if previous_digest is not None:
        persisted_unchanged = digest == previous_digest
        if not persisted_unchanged:
            raise StandaloneE2EError(
                "persistence_failed",
                f"forwarding secret changed across restart: {os.path.relpath(path, work_dir)}",
                phase=phase,
            )
    return digest, {
        "file_rel": os.path.relpath(path, work_dir),
        "mode": f"0o{mode:04o}",
        "owner_only": owner_only,
        "size_bytes": len(trimmed),
        "placeholder": False,
        "persisted_unchanged": persisted_unchanged,
        "content_emitted": False,
    }


def _safe_move_target(spawn_x: float, spawn_y: float, spawn_z: float) -> tuple[float, float, float]:
    local_x = spawn_x - math.floor(spawn_x / 16.0) * 16.0
    dx = -1.5 if local_x > 12.0 else 1.5
    return (spawn_x + dx, spawn_y, spawn_z)


def run_wire_milestone_suite(
    port: int,
    proto_info: VanillaProtocolInfo,
    check_alive: Callable[[], None],
    *,
    player_a_name: str,
    player_b_name: str,
    protocol: int = DEFAULT_PROTOCOL,
    expect_persisted_x: Optional[float] = None,
    expect_persisted_dimension: Optional[str] = None,
    pacer: Optional[LoginPacer] = None,
    phase: str,
) -> tuple[dict[str, Any], float]:
    """Run full Java localhost wire milestones:

    status -> login -> config -> play -> command tree -> movement -> chat ->
    list -> quit -> reconnect. Returns (milestones_dict, moved_target_x).
    """
    if protocol not in SUPPORTED_PROTOCOLS:
        raise StandaloneE2EError(
            "wire_protocol_error",
            f"unsupported protocol {protocol!r} (expected one of {SUPPORTED_PROTOCOLS})",
            phase=phase,
        )
    milestones: dict[str, Any] = {"protocol": protocol}
    check_alive()
    milestones["status"] = probe_status(port, proto_info, protocol=protocol)
    if milestones["status"]["online_players"] != 0:
        raise StandaloneE2EError(
            "wire_protocol_error",
            f"expected 0 online players at start of {phase}, got {milestones['status']['online_players']}",
            phase=phase,
        )

    if pacer is None:
        pacer = LoginPacer()
    pacer.wait_turn(LOGIN_CLIENT_IP, check_alive)
    alice = StandaloneClient("127.0.0.1", port, player_a_name, proto_info, protocol=protocol)
    bob: Optional[StandaloneClient] = None
    re_alice: Optional[StandaloneClient] = None
    moved_x: float = 0.0
    try:
        login_a = alice.complete_login(forwarding_secret=None, timeout=CLIENT_TIMEOUT_S)
        pacer.mark_login(LOGIN_CLIENT_IP)
        milestones["login"] = {
            "player": player_a_name,
            "uuid": str(login_a["uuid"]),
            "compression_threshold": alice.compression_threshold,
            "options": login_a["options"],
        }

        check_alive()
        alice.complete_configuration(echo_known_packs=True, timeout=MILESTONE_TIMEOUT_S)
        milestones["config"] = {
            "registry_packets": len(alice.registry_packets),
            "update_tags_count": alice.update_tags_count,
        }

        alice.wait_play_joined(min_chunks=1, timeout=MILESTONE_TIMEOUT_S, check_alive=check_alive)
        pos_a = alice.play.player_position
        assert pos_a is not None
        spawn_x, spawn_y, spawn_z = pos_a["x"], pos_a["y"], pos_a["z"]
        alice_dim = alice.play.login_data["dim_name"] if alice.play.login_data else None
        if not isinstance(alice_dim, str) or not alice_dim:
            raise StandaloneE2EError(
                "wire_protocol_error",
                "Play Login missing dimension name",
                phase=phase,
            )
        if expect_persisted_x is not None and abs(spawn_x - expect_persisted_x) > 0.15:
            raise StandaloneE2EError(
                "persistence_failed",
                f"player position did not persist across restart: got x={spawn_x:.3f}, expected ~{expect_persisted_x:.3f}",
                phase=phase,
            )
        if expect_persisted_dimension is not None and alice_dim != expect_persisted_dimension:
            raise StandaloneE2EError(
                "persistence_failed",
                f"player dimension did not persist across restart: got {alice_dim!r}, expected {expect_persisted_dimension!r}",
                phase=phase,
            )
        milestones["play"] = {
            "player_id": alice.play.player_id,
            "spawn_pos": [spawn_x, spawn_y, spawn_z],
            "chunk_count": len(alice.play.chunks),
            "chunk_batch_size": alice.play.chunk_batch_size,
            "dimension": alice_dim,
            "persisted_x_verified": (expect_persisted_x is not None),
        }

        # Command tree milestone (PLAY_CB_COMMANDS)
        alice.pump_until_checked(
            lambda: alice.play.saw_commands_packet,
            "ClientboundCommandsPacket",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )
        if alice.play.commands_error is not None or alice.play.commands_parsed is None:
            raise StandaloneE2EError(
                "command_tree_error",
                f"failed to parse command tree packet: {alice.play.commands_error}",
                phase=phase,
            )
        cmd_info = alice.play.commands_parsed
        if "list" not in cmd_info["root_literals"]:
            raise StandaloneE2EError(
                "command_tree_error",
                f"command tree missing 'list' root literal (saw: {cmd_info['root_literals'][:30]})",
                phase=phase,
            )
        milestones["command_tree"] = {
            "packet_id": proto_info.commands_packet_id,
            "node_count": cmd_info["node_count"],
            "root_literal_count": len(cmd_info["root_literals"]),
            "redirect_count": len(cmd_info["redirects"]),
            "has_list": True,
        }

        # Join second player to verify movement sync, chat broadcast, /list=2, and quit removal
        pacer.wait_turn(
            LOGIN_CLIENT_IP,
            check_alive,
            lambda slice_t: _pump_play_clients_once([alice], slice_t),
        )
        bob = StandaloneClient("127.0.0.1", port, player_b_name, proto_info, protocol=protocol)
        bob.complete_login(forwarding_secret=None, timeout=CLIENT_TIMEOUT_S)
        pacer.mark_login(LOGIN_CLIENT_IP)
        bob.complete_configuration(echo_known_packs=True, timeout=MILESTONE_TIMEOUT_S)
        bob.wait_play_joined(min_chunks=1, timeout=MILESTONE_TIMEOUT_S, check_alive=check_alive)
        bob_dim = bob.play.login_data["dim_name"] if bob.play.login_data else None
        if bob_dim != alice_dim:
            raise StandaloneE2EError(
                "wire_protocol_error",
                f"players joined different dimensions: {player_a_name}={alice_dim!r}, {player_b_name}={bob_dim!r}",
                phase=phase,
            )

        alice.pump_until_checked(
            lambda: bob.uuid in alice.play.player_info and bob.play.player_id in alice.play.added_entities,
            f"{player_a_name} sees {player_b_name}",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )
        bob.pump_until_checked(
            lambda: alice.uuid in bob.play.player_info and alice.play.player_id in bob.play.added_entities,
            f"{player_b_name} sees {player_a_name}",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )

        # Movement milestone
        tx, ty, tz = _safe_move_target(spawn_x, spawn_y, spawn_z)
        target_cx = math.floor(tx / 16.0)
        target_cz = math.floor(tz / 16.0)
        alice.pump_until_checked(
            lambda: (target_cx, target_cz) in alice.play.chunks and alice.play.saw_chunk_batch_finished,
            f"{player_a_name} loads target chunk ({target_cx},{target_cz})",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )
        bob.pump_until_checked(
            lambda: (target_cx, target_cz) in bob.play.chunks and bob.play.saw_chunk_batch_finished,
            f"{player_b_name} loads target chunk ({target_cx},{target_cz})",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )
        moved_x = tx
        alice.send_move_pos_rot(tx, ty, tz, y_rot=45.0, x_rot=0.0, on_ground=True)

        def bob_sees_move() -> bool:
            ep = bob.play.entity_positions.get(alice.play.player_id)
            if ep is None:
                return False
            return abs(ep[0] - tx) < 0.05 and abs(ep[1] - ty) < 0.05 and abs(ep[2] - tz) < 0.05

        pump_play_clients_until_checked(
            [alice, bob],
            bob_sees_move,
            f"{player_b_name} sees {player_a_name} move to ({tx:.2f}, {ty:.2f}, {tz:.2f})",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )
        observed_move = bob.play.entity_positions.get(alice.play.player_id)
        if observed_move is None:
            raise StandaloneE2EError(
                "wire_protocol_error",
                f"{player_b_name} has no server position for {player_a_name}",
                phase=phase,
            )
        milestones["movement"] = {
            "from": [spawn_x, spawn_y, spawn_z],
            "to": [tx, ty, tz],
            "peer_observed": [observed_move[0], observed_move[1], observed_move[2]],
            "dimension": alice_dim,
        }

        # Chat milestone
        chat_token = f"standalone-chat-{secrets.token_hex(4)}"
        alice.send_chat(chat_token)
        alice.pump_until_checked(
            lambda: any(player_a_name in txt and chat_token in txt for txt, _ in alice.play.system_chats),
            f"{player_a_name} receives own chat",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )
        bob.pump_until_checked(
            lambda: any(player_a_name in txt and chat_token in txt for txt, _ in bob.play.system_chats),
            f"{player_b_name} receives {player_a_name} chat",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )
        milestones["chat"] = {"token": chat_token, "self_received": True, "peer_received": True}

        # /list milestone (2 online)
        alice.play.system_chats.clear()
        alice.send_chat_command("list")
        alice.pump_until_checked(
            lambda: any(
                player_a_name in txt and player_b_name in txt and "2" in txt
                for txt, _ in alice.play.system_chats
            ),
            "/list reports both players online",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )
        list_line = next(
            txt for txt, _ in alice.play.system_chats
            if player_a_name in txt and player_b_name in txt and "2" in txt
        )
        milestones["list"] = {"reply": list_line, "count_expected": 2}

        # Quit milestone for B
        bob_eid = bob.play.player_id
        bob_uuid = bob.uuid
        bob.close()
        bob = None
        alice.pump_until_checked(
            lambda: bob_eid in alice.play.removed_entities and bob_uuid in alice.play.removed_players,
            f"{player_a_name} sees {player_b_name} quit",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )
        # Quit milestone for A (confirmed event-driven via status online_players==0)
        alice.close()
        after_quit = wait_status_online_count(port, expected=0, proto_info=proto_info, protocol=protocol)
        milestones["quit"] = {"peer_removed": True, "status_online_after_quit": after_quit["online_players"]}

        # Reconnect milestone for A
        pacer.wait_turn(LOGIN_CLIENT_IP, check_alive)
        re_alice = StandaloneClient("127.0.0.1", port, player_a_name, proto_info, protocol=protocol)
        re_alice.complete_login(forwarding_secret=None, timeout=CLIENT_TIMEOUT_S)
        pacer.mark_login(LOGIN_CLIENT_IP)
        re_alice.complete_configuration(echo_known_packs=True, timeout=MILESTONE_TIMEOUT_S)
        re_alice.wait_play_joined(min_chunks=1, timeout=MILESTONE_TIMEOUT_S, check_alive=check_alive)
        re_alice.pump_until_checked(
            lambda: re_alice.play.saw_commands_packet,
            "ClientboundCommandsPacket on reconnect",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )
        if re_alice.play.commands_error is not None or re_alice.play.commands_parsed is None:
            raise StandaloneE2EError(
                "command_tree_error",
                f"command tree invalid on reconnect: {re_alice.play.commands_error}",
                phase=phase,
            )
        re_pos = re_alice.play.player_position
        assert re_pos is not None
        re_dim = re_alice.play.login_data["dim_name"] if re_alice.play.login_data else None
        re_position_matches = abs(re_pos["x"] - moved_x) <= 0.15
        re_dimension_matches = re_dim == alice_dim
        if not re_position_matches:
            raise StandaloneE2EError(
                "persistence_failed",
                f"player position did not persist across reconnect: got x={re_pos['x']:.3f}, expected ~{moved_x:.3f}",
                phase=phase,
            )
        if not re_dimension_matches:
            raise StandaloneE2EError(
                "persistence_failed",
                f"player dimension did not persist across reconnect: got {re_dim!r}, expected {alice_dim!r}",
                phase=phase,
            )
        re_alice.play.system_chats.clear()
        re_alice.send_chat_command("list")
        re_alice.pump_until_checked(
            lambda: any(player_a_name in txt and "1" in txt for txt, _ in re_alice.play.system_chats),
            "/list reports 1 player after reconnect",
            timeout=MILESTONE_TIMEOUT_S,
            check_alive=check_alive,
        )
        re_list_line = next(
            txt for txt, _ in re_alice.play.system_chats if player_a_name in txt and "1" in txt
        )
        milestones["reconnect"] = {
            "spawn_pos": [re_pos["x"], re_pos["y"], re_pos["z"]],
            "dimension": re_dim,
            "chunk_count": len(re_alice.play.chunks),
            "list_reply": re_list_line,
            "position_matches_moved_x": re_position_matches,
            "dimension_matches": re_dimension_matches,
        }
        re_alice.close()
        re_alice = None
        after_reconnect_quit = wait_status_online_count(
            port, expected=0, proto_info=proto_info, protocol=protocol
        )
        milestones["reconnect"]["status_online_after_quit"] = after_reconnect_quit["online_players"]
    finally:
        if re_alice is not None:
            re_alice.close()
        if bob is not None:
            bob.close()
        alice.close()

    return milestones, moved_x


# ---------------------------------------------------------------------------
# Launcher argv builders (using only flags verified in --help)
# ---------------------------------------------------------------------------


def _common_data_args(contract: LauncherContract, work_dir: str, vanilla_data: str) -> list[str]:
    args: list[str] = []
    if contract.work_dir_flag:
        args.extend([contract.work_dir_flag, work_dir])
    assert contract.data_dir_flag is not None
    args.extend([contract.data_dir_flag, vanilla_data])
    return args


def build_default_launch_cmd(
    launcher_path: str,
    contract: LauncherContract,
    work_dir: str,
    vanilla_data: str,
    port: int,
    backend_port: Optional[int] = None,
    server_config: Optional[str] = None,
) -> list[str]:
    cmd = [
        launcher_path,
        "--online-mode",
        "false",
        "--bind",
        "127.0.0.1",
        "--port",
        str(port),
    ]
    if backend_port is not None:
        if "--backend-port" not in contract.flags:
            raise StandaloneE2EError(
                "missing_launcher_flag",
                "launcher --help must advertise --backend-port for isolated standalone runs",
                phase="preflight",
            )
        cmd.extend(["--backend-port", str(backend_port)])
    if server_config is not None and contract.config_flag:
        cmd.extend([contract.config_flag, server_config])
    cmd.extend(_common_data_args(contract, work_dir, vanilla_data))
    return cmd


def build_split_backend_cmd(
    launcher_path: str,
    contract: LauncherContract,
    work_dir: str,
    vanilla_data: str,
    backend_port: int,
    secret_path: str,
) -> list[str]:
    cmd = [
        launcher_path,
        "--backend",
        "--online-mode",
        "false",
        "--bind",
        "127.0.0.1",
        "--port",
        str(backend_port),
    ]
    cmd.extend(_common_data_args(contract, work_dir, vanilla_data))
    if contract.secret_file_flag:
        cmd.extend([contract.secret_file_flag, secret_path])
    return cmd


def build_split_proxy_cmd(
    launcher_path: str,
    contract: LauncherContract,
    work_dir: str,
    vanilla_data: str,
    proxy_toml_path: str,
) -> list[str]:
    del work_dir
    cmd = [launcher_path, "--proxy"]
    if contract.config_flag:
        cmd.extend([contract.config_flag, proxy_toml_path])
    cmd.extend(["--data-dir", vanilla_data])
    return cmd


def build_split_server_toml(backend_port: int) -> str:
    return (
        'bind = "127.0.0.1"\n'
        f"port = {backend_port}\n"
        'motd = "BeichenMC Standalone Backend"\n'
        "max_players = 20\n"
        "view_distance = 2\n"
        "compression_threshold = 256\n"
        'difficulty = "normal"\n'
        'gamemode = "survival"\n'
        "pvp = true\n"
        "online_mode = false\n"
        "spawn_protection = 0\n"
        f'world_dir = "{SPLIT_WORLD_DIRNAME}"\n'
        'forwarding = { velocity_secret_file = "forwarding.secret", trusted_proxies = ["127.0.0.1"] }\n'
        "\n"
        "[rcon]\n"
        "enabled = false\n"
    )


def build_split_proxy_toml(
    proxy_port: int,
    backend_port: int,
    secret_file: str,
    backend_protocol: int = DEFAULT_PROTOCOL,
) -> str:
    if backend_protocol not in SUPPORTED_PROTOCOLS:
        raise ValueError(f"unsupported backend_protocol {backend_protocol!r}")
    return (
        f'bind = "127.0.0.1:{proxy_port}"\n'
        'motd = "BeichenMC Standalone Proxy"\n'
        "show-max-players = 20\n"
        "online-mode = false\n"
        "force-key-authentication = false\n"
        'player-info-forwarding-mode = "modern"\n'
        f"forwarding-secret-file = {json.dumps(secret_file)}\n"
        "\n"
        "[servers]\n"
        f'lobby = "127.0.0.1:{backend_port}"\n'
        'try = ["lobby"]\n'
        "\n"
        "[advanced]\n"
        "compression-threshold = 256\n"
        f"login-ratelimit = {LOGIN_RATE_LIMIT_MS}\n"
        "connection-timeout = 5000\n"
        "read-timeout = 15000\n"
        "\n"
        "[via]\n"
        "enabled = true\n"
        "min-protocol = 763\n"
        "max-protocol = 779\n"
        f"default-backend-protocol = {backend_protocol}\n"
        "\n"
        "[via.backend-protocols]\n"
        f"lobby = {backend_protocol}\n"
        "\n"
        "[auth]\n"
        'mode = "disabled"\n'
        "\n"
        "[bans]\n"
        "enabled = false\n"
        "\n"
        "[skins]\n"
        "enabled = false\n"
        "\n"
        "[luckperms]\n"
        "enabled = false\n"
        "\n"
        "[antibot]\n"
        "enabled = false\n"
        "\n"
        "[limbo]\n"
        "enabled = false\n"
        "\n"
        "[geyser]\n"
        "enabled = false\n"
        "\n"
        "[telemetry]\n"
        "tcp-info-enabled = false\n"
    )


# ---------------------------------------------------------------------------
# Guard tests (prestart EULA refusal, conflicting interface, missing binary)
# ---------------------------------------------------------------------------


def _run_negative_guard(
    label: str,
    cmd: list[str],
    cwd: str,
    env: dict[str, str],
    log_dir: str,
    redactor: SecretRedactor,
    marker_re: re.Pattern[str],
    fail_category: str,
    check_port_closed: Optional[int] = None,
    expect_port_stays_ours: Optional[socket.socket] = None,
) -> dict[str, Any]:
    tree = ManagedTree(cmd, cwd=cwd, env=env, log_dir=log_dir, label=label, redactor=redactor)
    try:
        rc = tree.wait_exit_raw(timeout=GUARD_TIMEOUT_S)
        if rc is None:
            tree.sigterm_and_verify(timeout=3.0)
            raise StandaloneE2EError(
                fail_category,
                f"guard [{label}] did not exit within {GUARD_TIMEOUT_S}s\n{tree.tail_text()}",
                phase=f"guards.{label}",
            )
        if rc == 0:
            raise StandaloneE2EError(
                fail_category,
                f"guard [{label}] unexpectedly exited rc=0\n{tree.tail_text()}",
                phase=f"guards.{label}",
            )
        output = tree.combined_output()
        m = marker_re.search(output)
        if m is None:
            raise StandaloneE2EError(
                fail_category,
                f"guard [{label}] exited rc={rc} without expected diagnostic marker {marker_re.pattern!r}\n{tree.tail_text()}",
                phase=f"guards.{label}",
            )
        live = snapshot_descendants(tree.proc.pid)
        survivors = [
            {"pid": pid, "comm": comm}
            for pid, comm in sorted(live.items())
            if pid != tree.proc.pid
        ]
        # Also confirm any previously spotted child exited.
        for pid, comm in sorted(tree.known_pids.items()):
            if pid != tree.proc.pid and pid_is_alive(pid) and not any(s["pid"] == pid for s in survivors):
                survivors.append({"pid": pid, "comm": comm})
        if survivors:
            raise StandaloneE2EError(
                "sigterm_survivor",
                f"guard [{label}] left surviving child process(es): {survivors}",
                phase=f"guards.{label}",
            )
        if check_port_closed is not None and not wait_port_closed(check_port_closed, timeout=2.0):
            raise StandaloneE2EError(
                fail_category,
                f"guard [{label}] unexpectedly left port {check_port_closed} open",
                phase=f"guards.{label}",
            )
        if expect_port_stays_ours is not None:
            if expect_port_stays_ours.fileno() < 0:
                raise StandaloneE2EError(fail_category, f"guard [{label}] broke dummy listener", phase=f"guards.{label}")
        return {
            "ok": True,
            "exit_code": rc,
            "matched_marker": m.group(0),
            "survivors": [],
        }
    finally:
        tree.force_cleanup()


def run_guards(
    bundle: BundleLayout,
    contract: LauncherContract,
    vanilla_data: str,
    eula_bytes: bytes,
    work_root: str,
    log_dir: str,
    env: dict[str, str],
    redactor: SecretRedactor,
) -> dict[str, Any]:
    out: dict[str, Any] = {}

    # 1a. Missing eula.txt refusal
    g_miss_dir = os.path.join(work_root, "guard_eula_missing")
    os.makedirs(g_miss_dir, mode=0o700, exist_ok=True)
    p_miss, miss_backend_port = allocate_distinct_ports(0, count=2)
    out["eula_refusal_missing"] = _run_negative_guard(
        "guard_eula_missing",
        build_default_launch_cmd(
            bundle.launcher_path,
            contract,
            g_miss_dir,
            vanilla_data,
            p_miss,
            backend_port=miss_backend_port,
        ),
        cwd=g_miss_dir,
        env=env,
        log_dir=log_dir,
        redactor=redactor,
        marker_re=EULA_REFUSAL_RE,
        fail_category="eula_refusal_failed",
        check_port_closed=p_miss,
    )
    eula_created = os.path.join(g_miss_dir, "eula.txt")
    if os.path.isfile(eula_created):
        with open(eula_created, "rb") as fh:
            created_ok, _ = parse_eula_strict(fh.read(MAX_EULA_BYTES))
        if created_ok:
            raise StandaloneE2EError(
                "eula_refusal_failed",
                "missing-EULA guard created an already-accepted eula.txt!",
                phase="guards.eula_refusal_missing",
            )

    # 1b. eula=false refusal
    g_false_dir = os.path.join(work_root, "guard_eula_false")
    os.makedirs(g_false_dir, mode=0o700, exist_ok=True)
    write_private_new_file(os.path.join(g_false_dir, "eula.txt"), "eula=false\n")
    p_false, false_backend_port = allocate_distinct_ports(0, count=2)
    out["eula_refusal_false"] = _run_negative_guard(
        "guard_eula_false",
        build_default_launch_cmd(
            bundle.launcher_path,
            contract,
            g_false_dir,
            vanilla_data,
            p_false,
            backend_port=false_backend_port,
        ),
        cwd=g_false_dir,
        env=env,
        log_dir=log_dir,
        redactor=redactor,
        marker_re=EULA_REFUSAL_RE,
        fail_category="eula_refusal_failed",
        check_port_closed=p_false,
    )

    # 1b2. D5-EULA-01: symlinked eula=true refusal in standalone, split --proxy --check-config, and split --backend.
    eula_target_file = os.path.join(work_root, "guard_eula_target")
    write_private_new_file(eula_target_file, eula_bytes.decode("utf-8"))

    g_sym_dir = os.path.join(work_root, "guard_eula_symlink")
    os.makedirs(g_sym_dir, mode=0o700, exist_ok=True)
    os.symlink(eula_target_file, os.path.join(g_sym_dir, "eula.txt"))
    p_sym, sym_backend_port = allocate_distinct_ports(0, count=2)
    out["eula_refusal_symlink"] = _run_negative_guard(
        "guard_eula_symlink",
        build_default_launch_cmd(
            bundle.launcher_path,
            contract,
            g_sym_dir,
            vanilla_data,
            p_sym,
            backend_port=sym_backend_port,
        ),
        cwd=g_sym_dir,
        env=env,
        log_dir=log_dir,
        redactor=redactor,
        marker_re=EULA_REFUSAL_RE,
        fail_category="eula_refusal_failed",
        check_port_closed=p_sym,
    )

    for variant in ("missing", "false", "symlink"):
        px_dir = os.path.join(work_root, f"guard_split_proxy_eula_{variant}")
        os.makedirs(px_dir, mode=0o700, exist_ok=True)
        px_p, px_be_p = allocate_distinct_ports(0, count=2)
        px_secret = os.path.join(px_dir, "forwarding.secret")
        write_private_new_file(px_secret, secrets.token_hex(32) + "\n")
        px_toml = os.path.join(px_dir, "proxy.toml")
        write_private_new_file(px_toml, build_split_proxy_toml(px_p, px_be_p, px_secret))
        px_eula_path = os.path.join(px_dir, "eula.txt")
        if variant == "false":
            write_private_new_file(px_eula_path, "eula=false\n")
        elif variant == "symlink":
            os.symlink(eula_target_file, px_eula_path)
        px_cmd = build_split_proxy_cmd(bundle.launcher_path, contract, px_dir, vanilla_data, px_toml)
        px_cmd.append("--check-config")
        out[f"split_proxy_check_config_eula_{variant}"] = _run_negative_guard(
            f"guard_split_proxy_eula_{variant}",
            px_cmd,
            cwd=px_dir,
            env=env,
            log_dir=log_dir,
            redactor=redactor,
            marker_re=EULA_REFUSAL_RE,
            fail_category="eula_refusal_failed",
            check_port_closed=px_p,
        )
        if variant == "missing" and os.path.lexists(px_eula_path):
            raise StandaloneE2EError(
                "eula_refusal_failed",
                f"split --proxy --check-config unexpectedly created {px_eula_path}",
                phase="guards.split_proxy_check_config_eula_missing",
            )

        be_dir = os.path.join(work_root, f"guard_split_backend_eula_{variant}")
        os.makedirs(be_dir, mode=0o700, exist_ok=True)
        be_p = allocate_distinct_ports(0, count=1)[0]
        be_secret = os.path.join(be_dir, "forwarding.secret")
        write_private_new_file(be_secret, secrets.token_hex(32) + "\n")
        be_eula_path = os.path.join(be_dir, "eula.txt")
        if variant == "false":
            write_private_new_file(be_eula_path, "eula=false\n")
        elif variant == "symlink":
            os.symlink(eula_target_file, be_eula_path)
        be_cmd = build_split_backend_cmd(bundle.launcher_path, contract, be_dir, vanilla_data, be_p, be_secret)
        out[f"split_backend_eula_{variant}"] = _run_negative_guard(
            f"guard_split_backend_eula_{variant}",
            be_cmd,
            cwd=be_dir,
            env=env,
            log_dir=log_dir,
            redactor=redactor,
            marker_re=EULA_REFUSAL_RE,
            fail_category="eula_refusal_failed",
            check_port_closed=be_p,
        )
        if variant == "missing" and os.path.lexists(be_eula_path):
            raise StandaloneE2EError(
                "eula_refusal_failed",
                f"split --backend unexpectedly created {be_eula_path}",
                phase="guards.split_backend_eula_missing",
            )

    # 1c. Conflicting roles (--backend and --proxy together)
    g_role_dir = os.path.join(work_root, "guard_conflicting_roles")
    os.makedirs(g_role_dir, mode=0o700, exist_ok=True)
    write_private_new_file(os.path.join(g_role_dir, "eula.txt"), eula_bytes.decode("utf-8"))
    p_role, role_backend_port = allocate_distinct_ports(0, count=2)
    conflict_cmd = [
        bundle.launcher_path,
        "--backend",
        "--proxy",
        "--bind",
        "127.0.0.1",
        "--port",
        str(p_role),
        "--backend-port",
        str(role_backend_port),
    ]
    conflict_cmd.extend(_common_data_args(contract, g_role_dir, vanilla_data))
    out["conflicting_roles"] = _run_negative_guard(
        "guard_conflicting_roles",
        conflict_cmd,
        cwd=g_role_dir,
        env=env,
        log_dir=log_dir,
        redactor=redactor,
        marker_re=CONFLICT_MARKER_RE,
        fail_category="conflicting_interface_failed",
        check_port_closed=p_role,
    )

    # 1d. Conflicting occupied loopback interface/port
    g_port_dir = os.path.join(work_root, "guard_occupied_port")
    os.makedirs(g_port_dir, mode=0o700, exist_ok=True)
    write_private_new_file(os.path.join(g_port_dir, "eula.txt"), eula_bytes.decode("utf-8"))
    holder = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        holder.bind(("127.0.0.1", 0))
        holder.listen(1)
        occ_port = int(holder.getsockname()[1])
        occ_backend_port = allocate_distinct_ports(0, count=1)[0]
        while occ_backend_port == occ_port:
            occ_backend_port = allocate_distinct_ports(0, count=1)[0]
        out["occupied_port"] = _run_negative_guard(
            "guard_occupied_port",
            build_default_launch_cmd(
                bundle.launcher_path,
                contract,
                g_port_dir,
                vanilla_data,
                occ_port,
                backend_port=occ_backend_port,
            ),
            cwd=g_port_dir,
            env=env,
            log_dir=log_dir,
            redactor=redactor,
            marker_re=CONFLICT_MARKER_RE,
            fail_category="conflicting_interface_failed",
            expect_port_stays_ours=holder,
        )
    finally:
        holder.close()

    # 1e. Missing backend binary guard (uses isolated copy of extracted bundle)
    for role_label, orig_bin, key in (
        ("guard_missing_backend", bundle.backend_path, "missing_backend_binary"),
        ("guard_missing_proxy", bundle.proxy_path, "missing_proxy_binary"),
    ):
        copy_bundle_dir = os.path.join(work_root, f"{role_label}_bundle")
        shutil.copytree(bundle.root_dir, copy_bundle_dir, symlinks=False)
        rel_bin = os.path.relpath(orig_bin, bundle.root_dir)
        os.unlink(os.path.join(copy_bundle_dir, rel_bin))
        rel_launcher = os.path.relpath(bundle.launcher_path, bundle.root_dir)
        copied_launcher = os.path.join(copy_bundle_dir, rel_launcher)

        g_wd = os.path.join(work_root, f"{role_label}_wd")
        os.makedirs(g_wd, mode=0o700, exist_ok=True)
        write_private_new_file(os.path.join(g_wd, "eula.txt"), eula_bytes.decode("utf-8"))
        p_miss_bin, miss_bin_backend_port = allocate_distinct_ports(0, count=2)
        out[key] = _run_negative_guard(
            role_label,
            build_default_launch_cmd(
                copied_launcher,
                contract,
                g_wd,
                vanilla_data,
                p_miss_bin,
                backend_port=miss_bin_backend_port,
            ),
            cwd=g_wd,
            env=env,
            log_dir=log_dir,
            redactor=redactor,
            marker_re=MISSING_BIN_MARKER_RE,
            fail_category="missing_binary_guard_failed",
            check_port_closed=p_miss_bin,
        )

    return out


# ---------------------------------------------------------------------------
# Phase runners: standalone_default and split_role
# ---------------------------------------------------------------------------


def _discover_combined_ports(
    tree: ManagedTree,
    requested_public_port: int,
    requested_backend_port: Optional[int] = None,
) -> tuple[int, int]:
    pids = tree.refresh_pids()
    listeners = list_owned_listeners(pids)
    public_port = tree.proxy_ready[1] if tree.proxy_ready is not None else requested_public_port
    if tree.backend_ready is not None:
        backend_port = tree.backend_ready[0]
    elif tree.backend_port_hint is not None:
        backend_port = tree.backend_port_hint
    else:
        raise StandaloneE2EError(
            "ready_timeout",
            f"launcher did not emit positive backend readiness port marker (listeners={listeners})",
            phase="standalone_default",
        )
    if public_port != requested_public_port:
        raise StandaloneE2EError(
            "wire_protocol_error",
            f"proxy bound port {public_port} != requested --port {requested_public_port}",
            phase="standalone_default",
        )
    if backend_port == public_port or backend_port <= 0:
        raise StandaloneE2EError(
            "non_loopback_bind",
            f"invalid backend port {backend_port} relative to public port {public_port}",
            phase="standalone_default",
        )
    if requested_backend_port is not None and backend_port != requested_backend_port:
        raise StandaloneE2EError(
            "wire_protocol_error",
            f"backend bound port {backend_port} != controlled --backend-port {requested_backend_port}",
            phase="standalone_default",
        )
    return public_port, backend_port


def _combined_ready(tree: ManagedTree) -> bool:
    if tree.proxy_ready is None:
        return False
    return tree.backend_ready is not None or tree.backend_port_hint is not None


def _inspect_persistent_world(
    work_dir: str,
    expected_dirname: str,
    player_uuid: str,
    phase: str,
) -> dict[str, Any]:
    root = os.path.realpath(work_dir)
    world_dir = os.path.join(root, expected_dirname)
    level_dat = os.path.join(world_dir, "level.dat")
    if not os.path.isdir(world_dir) or not os.path.isfile(level_dat):
        raise StandaloneE2EError(
            "persistence_failed",
            f"expected persistent world with level.dat at {world_dir}",
            phase=phase,
        )
    player_data = os.path.join(world_dir, "players", "data", f"{player_uuid}.dat")
    if not os.path.isfile(player_data) or os.path.getsize(player_data) <= 0:
        raise StandaloneE2EError(
            "persistence_failed",
            f"expected saved player state at {player_data}",
            phase=phase,
        )
    top_dirs = sorted(entry.name for entry in os.scandir(root) if entry.is_dir())
    if top_dirs != [expected_dirname]:
        raise StandaloneE2EError(
            "persistence_failed",
            f"unexpected world directories under {root}: got {top_dirs}, expected only {expected_dirname!r}",
            phase=phase,
        )
    return {
        "work_dir_resolved": root,
        "world_dir_rel": expected_dirname,
        "level_dat_rel": os.path.relpath(level_dat, root),
        "player_data_rel": os.path.relpath(player_data, root),
        "top_level_dirs": top_dirs,
    }


def run_standalone_default(
    bundle: BundleLayout,
    contract: LauncherContract,
    proto_info: VanillaProtocolInfo,
    eula_bytes: bytes,
    public_port: int,
    work_root: str,
    log_dir: str,
    env: dict[str, str],
    redactor: SecretRedactor,
    protocol: int = DEFAULT_PROTOCOL,
    backend_port: Optional[int] = None,
) -> dict[str, Any]:
    wd = os.path.join(work_root, "standalone_default")
    os.makedirs(wd, mode=0o700, exist_ok=True)
    write_private_new_file(os.path.join(wd, "eula.txt"), eula_bytes.decode("utf-8"))
    if backend_port is None:
        backend_port = allocate_distinct_ports(0, count=1)[0]
        while backend_port == public_port:
            backend_port = allocate_distinct_ports(0, count=1)[0]
    verify_port_bindable_loopback(public_port, phase="standalone_default")
    verify_port_bindable_loopback(backend_port, phase="standalone_default")

    cmd = build_default_launch_cmd(
        bundle.launcher_path,
        contract,
        wd,
        proto_info.path,
        public_port,
        backend_port=backend_port,
    )
    rec: dict[str, Any] = {"command": cmd, "protocol": protocol}
    alt_protocol = PROTOCOL_778 if protocol == PROTOCOL_779 else PROTOCOL_779

    # --- Run 1 ---
    tree1 = ManagedTree(cmd, cwd=wd, env=env, log_dir=log_dir, label="default_run1", redactor=redactor)
    try:
        tree1.wait_until(
            lambda: _combined_ready(tree1),
            "proxy 'Listening on /...' and backend READY port markers",
            timeout=READY_TIMEOUT_S,
            phase="standalone_default",
        )
        obs_public, obs_backend = _discover_combined_ports(tree1, public_port, backend_port)
        rec["startup"] = {
            "root_pid": tree1.proc.pid,
            "public_port": obs_public,
            "backend_port": obs_backend,
            "child_pids": [{"pid": p, "comm": c} for p, c in sorted(tree1.refresh_pids().items()) if p != tree1.proc.pid],
        }
        rec["loopback"] = verify_loopback_sockets(
            [tree1],
            {"public": obs_public, "backend": obs_backend},
            phase="standalone_default.loopback",
        )
        pacer1 = LoginPacer()
        rec["direct_join_rejected"] = verify_signed_only_rejects_direct_join(
            obs_backend,
            proto_info,
            phase="standalone_default.direct_join",
            protocol=protocol,
            pacer=pacer1,
            check_alive=lambda: tree1.check_healthy("standalone_default.direct_join"),
        )
        secret_digest1, secret_info1 = inspect_secret_key(
            wd, redactor, phase="standalone_default.key_mode"
        )
        rec["key_run1"] = secret_info1
        rec["status_compat"] = probe_status(obs_public, proto_info, protocol=alt_protocol)
        wire_initial, moved_x = run_wire_milestone_suite(
            obs_public,
            proto_info,
            check_alive=lambda: tree1.check_healthy("standalone_default.wire_initial"),
            player_a_name="StdAlice",
            player_b_name="StdBob",
            protocol=protocol,
            pacer=pacer1,
            phase="standalone_default.wire_initial",
        )
        rec["wire_initial"] = wire_initial
        moved_dimension = wire_initial["play"]["dimension"]
        if tree1.raw_secret_leaked:
            raise StandaloneE2EError(
                "secret_leaked",
                "forwarding secret content appeared in standalone_default run 1 stdout/stderr",
                phase="standalone_default.key_mode",
            )
        sig1 = tree1.sigterm_and_verify(
            timeout=STOP_TIMEOUT_S,
            ports_to_check=(obs_public, obs_backend),
        )
        rec["sigterm_before_restart"] = sig1
        if not sig1["ok"]:
            raise StandaloneE2EError(
                "sigterm_survivor",
                f"SIGTERM shutdown failed on standalone_default run 1: {sig1}",
                phase="standalone_default.sigterm",
            )
        for cfg_name in ("server.toml", "server.properties"):
            if os.path.lexists(os.path.join(wd, cfg_name)):
                raise StandaloneE2EError(
                    "persistence_failed",
                    f"unconfigured combined role unexpectedly created {cfg_name} in {wd}",
                    phase="standalone_default.default_world",
                )
        rec["default_world"] = _inspect_persistent_world(
            wd,
            DEFAULT_WORLD_DIRNAME,
            wire_initial["login"]["uuid"],
            phase="standalone_default.default_world",
        )
    finally:
        tree1.force_cleanup()

    # --- Run 2 (restart on SAME workdir for key + player persistence) ---
    verify_port_bindable_loopback(public_port, phase="standalone_default.restart")
    verify_port_bindable_loopback(backend_port, phase="standalone_default.restart")
    tree2 = ManagedTree(cmd, cwd=wd, env=env, log_dir=log_dir, label="default_run2", redactor=redactor)
    try:
        tree2.wait_until(
            lambda: _combined_ready(tree2),
            "restart proxy 'Listening on /...' and backend READY port markers",
            timeout=READY_TIMEOUT_S,
            phase="standalone_default.restart",
        )
        obs_public2, obs_backend2 = _discover_combined_ports(tree2, public_port, backend_port)
        rec["restart_startup"] = {
            "root_pid": tree2.proc.pid,
            "public_port": obs_public2,
            "backend_port": obs_backend2,
        }
        rec["restart_loopback"] = verify_loopback_sockets(
            [tree2],
            {"public": obs_public2, "backend": obs_backend2},
            phase="standalone_default.restart_loopback",
        )
        _secret_digest2, secret_info2 = inspect_secret_key(
            wd,
            redactor,
            phase="standalone_default.key_persistence",
            previous_digest=secret_digest1,
        )
        rec["key_mode_and_persistence"] = secret_info2
        pacer2 = LoginPacer()
        rec["wire_after_restart"], _ = run_wire_milestone_suite(
            obs_public2,
            proto_info,
            check_alive=lambda: tree2.check_healthy("standalone_default.wire_after_restart"),
            player_a_name="StdAlice",
            player_b_name="StdBob",
            protocol=protocol,
            expect_persisted_x=moved_x,
            expect_persisted_dimension=moved_dimension,
            pacer=pacer2,
            phase="standalone_default.wire_after_restart",
        )
        if tree2.raw_secret_leaked:
            raise StandaloneE2EError(
                "secret_leaked",
                "forwarding secret content appeared in standalone_default run 2 stdout/stderr",
                phase="standalone_default.key_persistence",
            )
        sig2 = tree2.sigterm_and_verify(
            timeout=STOP_TIMEOUT_S,
            ports_to_check=(obs_public2, obs_backend2),
        )
        rec["sigterm_final"] = sig2
        if not sig2["ok"]:
            raise StandaloneE2EError(
                "sigterm_survivor",
                f"SIGTERM shutdown failed on standalone_default run 2: {sig2}",
                phase="standalone_default.sigterm_final",
            )
    finally:
        tree2.force_cleanup()

    return rec


def run_split_role(
    bundle: BundleLayout,
    contract: LauncherContract,
    proto_info: VanillaProtocolInfo,
    eula_bytes: bytes,
    work_root: str,
    log_dir: str,
    env: dict[str, str],
    redactor: SecretRedactor,
    protocol: int = DEFAULT_PROTOCOL,
) -> dict[str, Any]:
    wd = os.path.join(work_root, "split_role")
    os.makedirs(wd, mode=0o700, exist_ok=True)
    write_private_new_file(os.path.join(wd, "eula.txt"), eula_bytes.decode("utf-8"))

    proxy_port, backend_port = allocate_distinct_ports(0, count=2)
    secret_path = os.path.join(wd, "forwarding.secret")
    generated_secret = secrets.token_hex(32)
    redactor.add(generated_secret)
    write_private_new_file(secret_path, generated_secret + "\n")

    server_toml_path = os.path.join(wd, "server.toml")
    proxy_toml_path = os.path.join(wd, "proxy.toml")
    write_private_new_file(server_toml_path, build_split_server_toml(backend_port))
    write_private_new_file(
        proxy_toml_path,
        build_split_proxy_toml(proxy_port, backend_port, secret_path, backend_protocol=protocol),
    )

    digest1, key_info1 = inspect_secret_key(
        wd, redactor, phase="split_role.key_mode", secret_path=secret_path
    )
    be_cmd = build_split_backend_cmd(
        bundle.launcher_path, contract, wd, proto_info.path, backend_port, secret_path
    )
    px_cmd = build_split_proxy_cmd(
        bundle.launcher_path, contract, wd, proto_info.path, proxy_toml_path
    )
    alt_protocol = PROTOCOL_778 if protocol == PROTOCOL_779 else PROTOCOL_779
    rec: dict[str, Any] = {
        "backend_command": be_cmd,
        "proxy_command": px_cmd,
        "proxy_port": proxy_port,
        "backend_port": backend_port,
        "protocol": protocol,
        "key_initial": key_info1,
    }
    pacer = LoginPacer()

    be_tree = ManagedTree(be_cmd, cwd=wd, env=env, log_dir=log_dir, label="split_backend", redactor=redactor)
    px_tree: Optional[ManagedTree] = None
    try:
        be_tree.wait_until(
            lambda: be_tree.backend_ready is not None,
            "backend READY marker",
            timeout=READY_TIMEOUT_S,
            phase="split_role.backend_startup",
        )
        assert be_tree.backend_ready is not None
        be_obs_port = be_tree.backend_ready[0]
        if be_obs_port != backend_port:
            raise StandaloneE2EError(
                "split_role_error",
                f"split backend bound port {be_obs_port} != controlled port {backend_port}",
                phase="split_role.backend_startup",
            )
        if be_tree.backend_ready[2] != "modern":
            raise StandaloneE2EError(
                "split_role_error",
                f"split backend forwarding={be_tree.backend_ready[2]!r} (expected 'modern')",
                phase="split_role.backend_startup",
            )
        rec["backend_startup"] = {
            "root_pid": be_tree.proc.pid,
            "port": be_obs_port,
            "forwarding": be_tree.backend_ready[2],
            "vanilla_data": be_tree.backend_ready[3],
        }
        rec["backend_loopback"] = verify_loopback_sockets(
            [be_tree], {"backend": be_obs_port}, phase="split_role.backend_loopback"
        )
        rec["backend_direct_join_rejected"] = verify_signed_only_rejects_direct_join(
            be_obs_port,
            proto_info,
            phase="split_role.backend_direct_join",
            protocol=protocol,
            pacer=pacer,
            check_alive=lambda: be_tree.check_healthy("split_role.backend_direct_join"),
        )

        px_tree = ManagedTree(px_cmd, cwd=wd, env=env, log_dir=log_dir, label="split_proxy", redactor=redactor)
        px_tree.wait_until(
            lambda: px_tree.proxy_ready is not None,
            "proxy 'Listening on /...' marker",
            timeout=READY_TIMEOUT_S,
            phase="split_role.proxy_startup",
        )
        assert px_tree.proxy_ready is not None
        px_obs_port = px_tree.proxy_ready[1]
        if px_obs_port != proxy_port:
            raise StandaloneE2EError(
                "split_role_error",
                f"split proxy bound port {px_obs_port} != controlled port {proxy_port}",
                phase="split_role.proxy_startup",
            )
        rec["proxy_startup"] = {
            "root_pid": px_tree.proc.pid,
            "bind_host": px_tree.proxy_ready[0],
            "port": px_obs_port,
        }
        rec["proxy_loopback"] = verify_loopback_sockets(
            [px_tree], {"proxy": px_obs_port}, phase="split_role.proxy_loopback"
        )

        def both_alive() -> None:
            be_tree.check_healthy("split_role.wire")
            assert px_tree is not None
            px_tree.check_healthy("split_role.wire")

        rec["status_compat"] = probe_status(px_obs_port, proto_info, protocol=alt_protocol)
        split_wire, _ = run_wire_milestone_suite(
            px_obs_port,
            proto_info,
            check_alive=both_alive,
            player_a_name="SplitAlice",
            player_b_name="SplitBob",
            protocol=protocol,
            pacer=pacer,
            phase="split_role.wire",
        )
        rec["wire"] = split_wire

        if be_tree.raw_secret_leaked or px_tree.raw_secret_leaked:
            raise StandaloneE2EError(
                "secret_leaked",
                "forwarding secret content appeared in split_role stdout/stderr",
                phase="split_role.key_mode",
            )
        _, key_info_after = inspect_secret_key(
            wd,
            redactor,
            phase="split_role.key_persistence",
            previous_digest=digest1,
            secret_path=secret_path,
        )
        rec["key_mode_and_persistence"] = key_info_after

        px_sig = px_tree.sigterm_and_verify(timeout=STOP_TIMEOUT_S, ports_to_check=(px_obs_port,))
        rec["proxy_sigterm"] = px_sig
        if not px_sig["ok"]:
            raise StandaloneE2EError(
                "sigterm_survivor",
                f"split proxy SIGTERM verification failed: {px_sig}",
                phase="split_role.proxy_sigterm",
            )

        be_sig = be_tree.sigterm_and_verify(timeout=STOP_TIMEOUT_S, ports_to_check=(be_obs_port,))
        rec["backend_sigterm"] = be_sig
        if not be_sig["ok"]:
            raise StandaloneE2EError(
                "sigterm_survivor",
                f"split backend SIGTERM verification failed: {be_sig}",
                phase="split_role.backend_sigterm",
            )
        rec["explicit_world"] = _inspect_persistent_world(
            wd,
            SPLIT_WORLD_DIRNAME,
            split_wire["login"]["uuid"],
            phase="split_role.explicit_world",
        )
    finally:
        if px_tree is not None:
            px_tree.force_cleanup()
        be_tree.force_cleanup()

    return rec


def run_child_loss_policy(
    bundle: BundleLayout,
    contract: LauncherContract,
    proto_info: VanillaProtocolInfo,
    eula_bytes: bytes,
    work_root: str,
    log_dir: str,
    env: dict[str, str],
    redactor: SecretRedactor,
) -> dict[str, Any]:
    """D5-SUP-POLICY-01: verify either unexpected child loss stops peer, reaps, exits nonzero, no auto-restart."""
    out: dict[str, Any] = {}
    for target_role, target_comm in (
        ("backend", BACKEND_BIN_NAME),
        ("proxy", PROXY_BIN_NAME),
    ):
        case_name = f"loss_{target_role}_after_ready"
        wd = os.path.join(work_root, case_name)
        os.makedirs(wd, mode=0o700, exist_ok=True)
        write_private_new_file(os.path.join(wd, "eula.txt"), eula_bytes.decode("utf-8"))
        pub_port, be_port = allocate_distinct_ports(0, count=2)
        cmd = build_default_launch_cmd(
            bundle.launcher_path,
            contract,
            wd,
            proto_info.path,
            pub_port,
            backend_port=be_port,
        )
        tree = ManagedTree(cmd, cwd=wd, env=env, log_dir=log_dir, label=case_name, redactor=redactor)
        try:
            tree.wait_until(
                lambda: _combined_ready(tree),
                "proxy and backend ready before child loss injection",
                timeout=READY_TIMEOUT_S,
                phase=f"child_loss_policy.{case_name}",
            )
            pids = tree.refresh_pids()
            targets = [p for p, c in pids.items() if p != tree.proc.pid and c == target_comm]
            if len(targets) != 1:
                raise StandaloneE2EError(
                    "child_loss_policy_failed",
                    f"{case_name}: expected 1 {target_comm} child, found {targets} (all={pids})",
                    phase=f"child_loss_policy.{case_name}",
                )
            victim_pid = targets[0]
            try:
                os.kill(victim_pid, signal.SIGKILL)
            except OSError as exc:
                raise StandaloneE2EError(
                    "child_loss_policy_failed",
                    f"{case_name}: failed to SIGKILL {target_comm} pid={victim_pid}: {exc}",
                    phase=f"child_loss_policy.{case_name}",
                ) from exc
            rc = tree.wait_exit_raw(timeout=STOP_TIMEOUT_S)
            if rc is None:
                raise StandaloneE2EError(
                    "child_loss_policy_failed",
                    f"{case_name}: launcher stayed alive after {target_comm} loss (possible auto-restart or hang)",
                    phase=f"child_loss_policy.{case_name}",
                )
            if rc == 0:
                raise StandaloneE2EError(
                    "child_loss_policy_failed",
                    f"{case_name}: launcher exited 0 after unexpected {target_comm} loss (expected nonzero)",
                    phase=f"child_loss_policy.{case_name}",
                )
            survivors = [
                {"pid": p, "comm": c}
                for p, c in sorted(snapshot_descendants(tree.proc.pid).items())
                if p != tree.proc.pid
            ]
            for p, c in sorted(tree.known_pids.items()):
                if p != tree.proc.pid and pid_is_alive(p) and not any(s["pid"] == p for s in survivors):
                    survivors.append({"pid": p, "comm": c})
            if survivors:
                raise StandaloneE2EError(
                    "sigterm_survivor",
                    f"{case_name}: surviving child(ren) after {target_comm} loss: {survivors}",
                    phase=f"child_loss_policy.{case_name}",
                )
            for port in (pub_port, be_port):
                if not wait_port_closed(port, timeout=PORT_CLOSE_TIMEOUT_S):
                    raise StandaloneE2EError(
                        "child_loss_policy_failed",
                        f"{case_name}: port {port} remained open after {target_comm} loss",
                        phase=f"child_loss_policy.{case_name}",
                    )
            out[case_name] = {
                "ok": True,
                "killed_pid": victim_pid,
                "exit_code": rc,
                "survivors": [],
                "ports_closed": [pub_port, be_port],
            }
        finally:
            tree.force_cleanup()
    return out


# ---------------------------------------------------------------------------
# Failure diagnosis
# ---------------------------------------------------------------------------


DIAGNOSIS_MAP = {
    "record_exists": "Choose a new non-existent --record path; prior evidence is never overwritten.",
    "archive_missing": "Supply a readable standalone release archive via --archive.",
    "archive_unsupported": "Package the standalone release as .tar/.tar.gz/.tar.bz2/.tar.xz or .zip.",
    "archive_corrupt": "Rebuild or re-download the archive; extraction stream failed integrity parsing.",
    "archive_empty": "Archive contains no runnable files; verify staging step.",
    "archive_safety": "Remove unsafe paths, links, special files, size overflows, or Mojang/EULA entries from archive.",
    "invalid_eula": "Supply a genuine UTF-8 file containing lowercase 'eula=true' via --eula-file.",
    "invalid_vanilla_data": "Provide a complete locally extracted MC 26.4 / 26.4.1 (protocol 778/779) vanilla-data directory.",
    "missing_binary": "Bundle must include launcher, xbeichen, and xbeichen_proxy with zero checkout/PATH fallback.",
    "ambiguous_bundle": "Archive contains multiple matching roots, launchers, binaries, or secret files.",
    "missing_launcher_flag": "Launcher --help must advertise required CLI flags (--online-mode, --bind, --port, --backend, --proxy, data dir).",
    "port_unavailable": "Select a free controlled localhost port or pass --port 0.",
    "eula_refusal_failed": "Launcher must exit non-zero with an EULA diagnostic and bind no port when EULA is missing/false.",
    "conflicting_interface_failed": "Launcher must refuse conflicting --backend/--proxy flags or an already-occupied port cleanly.",
    "missing_binary_guard_failed": "Launcher must fail cleanly with a diagnostic when backend or proxy binary is missing.",
    "early_child_exit": "Inspect preserved stdout/stderr logs in evidence_dir for crash or startup error.",
    "ready_timeout": "Inspect preserved logs in evidence_dir; required positive READY / Listening markers never appeared.",
    "non_loopback_bind": "Bind both proxy and backend strictly to 127.0.0.1 with distinct ports.",
    "loopback_unverifiable": "Run on Linux with /proc available to independently verify listening sockets.",
    "direct_join_not_rejected": "Backend must require Velocity v4 forwarding and disconnect plain/tampered direct joins.",
    "persistence_failed": "Forwarding secret must remain owner-only, >=16 bytes, non-placeholder, and unchanged across restart; file-backed worlds must keep player state and blocks across clean stop and cold relaunch under world_dir (default <work_dir>/world).",
    "secret_leaked": "Remove forwarding secret printing/echoing from launcher, proxy, or backend logs.",
    "wire_protocol_error": "Inspect preserved wire milestone and logs for MC 26.4 / 26.4.1 (protocol 778/779) mismatch or disconnect.",
    "command_tree_error": "Fix ClientboundCommandsPacket encoding or missing 'list' root literal.",
    "sigterm_survivor": "Launcher must propagate SIGTERM so all child processes stop and release listening ports promptly.",
    "split_role_error": "Fix --backend/--proxy split-role startup using shared workdir config and forwarding secret.",
    "child_loss_policy_failed": "On unexpected child loss (proxy or backend, including ready exit), stop the peer, reap both, exit nonzero, and never auto-restart.",
}


def diagnose_failure(category: str, message: str) -> str:
    hint = DIAGNOSIS_MAP.get(category, "Inspect preserved evidence_dir logs and record JSON for root cause.")
    return f"[{category}] {hint} Detail: {message}"


# ---------------------------------------------------------------------------
# Offline self-test (never creates eula=true files or accesses network)
# ---------------------------------------------------------------------------


def _build_synthetic_commands_packet(
    arg_ids: dict[str, int],
    sugg_ids: dict[str, int],
) -> bytes:
    """Build a valid MC 26.4 / 26.4.1 ClientboundCommandsPacket matching command_wire_tree.blood."""
    w = s2.PacketWriter()
    # 10 nodes:
    #   0: root -> [1 (list), 3 (time), 5 (tp), 7 (ls -> redirect 1), 8 (viewdistance)]
    #   1: literal "list" (exec) -> [2 (uuids)]
    #   2: literal "uuids" (exec)
    #   3: literal "time" -> [4 (arg minecraft:time, flags=1, min=0)]
    #   4: arg "duration" (minecraft:time, exec, restricted, sugg=ask_server)
    #   5: literal "tp" -> [6 (arg minecraft:vec3, flag=1, sugg=literal["a","b"])]
    #   6: arg "pos" (minecraft:vec3, exec)
    #   7: literal "ls" (exec, redirect -> 1)
    #   8: literal "viewdistance" (exec, restricted) -> [9 (arg minecraft:integer, flags=3, min=2, max=32)]
    #   9: arg "chunks" (minecraft:integer, exec)
    w.write_varint(10)
    # Node 0: root
    w.write_u8(0x00)
    w.write_varint(5)
    w.write_varint(1)
    w.write_varint(3)
    w.write_varint(5)
    w.write_varint(7)
    w.write_varint(8)
    # Node 1: literal "list" executable
    w.write_u8(0x01 | 0x04)
    w.write_varint(1)
    w.write_varint(2)
    w.write_str("list")
    # Node 2: literal "uuids" executable
    w.write_u8(0x01 | 0x04)
    w.write_varint(0)
    w.write_str("uuids")
    # Node 3: literal "time"
    w.write_u8(0x01)
    w.write_varint(1)
    w.write_varint(4)
    w.write_str("time")
    # Node 4: arg "duration" (minecraft:time, exec, restricted, ask_server)
    w.write_u8(0x02 | 0x04 | 0x10 | 0x20)
    w.write_varint(0)
    w.write_str("duration")
    w.write_varint(arg_ids["minecraft:time"])
    w.write_u8(0x01)
    w.write_i32_be(0)
    w.write_varint(sugg_ids["minecraft:ask_server"])
    # Node 5: literal "tp"
    w.write_u8(0x01)
    w.write_varint(1)
    w.write_varint(6)
    w.write_str("tp")
    # Node 6: arg "pos" (minecraft:vec3, exec, literal suggestion)
    w.write_u8(0x02 | 0x04 | 0x10)
    w.write_varint(0)
    w.write_str("pos")
    w.write_varint(arg_ids["minecraft:vec3"])
    w.write_u8(1)
    w.write_varint(sugg_ids["minecraft:literal"])
    w.write_varint(2)
    w.write_str("a")
    w.write_str("b")
    # Node 7: literal "ls" executable redirecting to node 1 ("list")
    w.write_u8(0x01 | 0x04 | 0x08)
    w.write_varint(0)
    w.write_varint(1)
    w.write_str("ls")
    # Node 8: literal "viewdistance" executable restricted
    w.write_u8(0x01 | 0x04 | 0x20)
    w.write_varint(1)
    w.write_varint(9)
    w.write_str("viewdistance")
    # Node 9: arg "chunks" (minecraft:integer, exec, flags=0x03 min=2 max=32)
    w.write_u8(0x02 | 0x04)
    w.write_varint(0)
    w.write_str("chunks")
    w.write_varint(arg_ids["minecraft:integer"])
    w.write_u8(0x03)
    w.write_i32_be(2)
    w.write_i32_be(32)
    # root_index
    w.write_varint(0)
    return w.to_bytes()


def run_self_test() -> None:
    # 1. EULA validator (pure in-memory, never writes accepted EULA to disk)
    accepted_word = "tr" + "ue"
    ok, _ = parse_eula_strict(f"eula={accepted_word}\n".encode("utf-8"))
    assert ok
    ok, _ = parse_eula_strict(f"# comment\n\n  eula={accepted_word.upper()}  \n".encode("utf-8"))
    assert ok
    for bad in (
        b"",
        b"eula=false\n",
        f"eula={accepted_word}\neula=false\n".encode("utf-8"),
        f"not_eula={accepted_word}\n".encode("utf-8"),
        f"EULA={accepted_word}\n".encode("utf-8"),
        f"eula = {accepted_word}\n".encode("utf-8"),
        b"\x00eula=false",
    ):
        bad_ok, _ = parse_eula_strict(bad)
        assert not bad_ok, f"expected EULA rejection for {bad!r}"

    # 2. Safe archive extraction (tar + zip negative & positive cases)
    import io

    with tempfile.TemporaryDirectory(prefix="xb_std_selftest_") as td:
        def _make_tar(path: str, items: list[tuple[str, str, bytes | str, int]]) -> None:
            with tarfile.open(path, "w:gz") as tf:
                for kind, name, data, mode in items:
                    ti = tarfile.TarInfo(name=name)
                    ti.mode = mode
                    if kind == "reg":
                        assert isinstance(data, bytes)
                        ti.size = len(data)
                        tf.addfile(ti, io.BytesIO(data))
                    elif kind == "sym":
                        assert isinstance(data, str)
                        ti.type = tarfile.SYMTYPE
                        ti.linkname = data
                        tf.addfile(ti)
                    elif kind == "hard":
                        assert isinstance(data, str)
                        ti.type = tarfile.LNKTYPE
                        ti.linkname = data
                        tf.addfile(ti)

        good_tar = os.path.join(td, "good.tar.gz")
        _make_tar(
            good_tar,
            [
                ("reg", "pkg/beichenmc", b"#!/bin/sh\n", 0o7777),
                ("reg", "pkg/xbeichen", b"BE", 0o755),
                ("reg", "pkg/xbeichen_proxy", b"PX", 0o755),
            ],
        )
        good_out = os.path.join(td, "good_out")
        stats = safe_extract_archive(good_tar, good_out)
        assert stats["file_count"] == 3
        extracted_mode = stat.S_IMODE(os.lstat(os.path.join(good_out, "pkg", "beichenmc")).st_mode)
        assert (extracted_mode & 0o7000) == 0 and (extracted_mode & 0o022) == 0
        layout = inspect_extracted_bundle(good_out)
        assert os.path.basename(layout.launcher_path) == "beichenmc"
        assert os.path.basename(layout.backend_path) == "xbeichen"
        assert os.path.basename(layout.proxy_path) == "xbeichen_proxy"

        # Ambiguous launcher rejection
        os.close(os.open(os.path.join(good_out, "pkg", "beichenmc.sh"), os.O_CREAT | os.O_WRONLY, 0o755))
        try:
            inspect_extracted_bundle(good_out)
            raise AssertionError("expected ambiguous launcher rejection")
        except StandaloneE2EError as exc:
            assert exc.category == "ambiguous_bundle"

        bad_tar_cases = [
            ("dotdot", [("reg", "../escape", b"x", 0o644)]),
            ("abs", [("reg", "/etc/passwd", b"x", 0o644)]),
            ("backslash", [("reg", "a\\..\\b", b"x", 0o644)]),
            ("symlink", [("sym", "pkg/link", "/etc/passwd", 0o777)]),
            ("hardlink", [("reg", "pkg/a", b"x", 0o644), ("hard", "pkg/b", "pkg/a", 0o644)]),
            ("dup", [("reg", "pkg/a", b"x", 0o644), ("reg", "pkg/a", b"y", 0o644)]),
            ("forbid_jar", [("reg", "pkg/server.jar", b"x", 0o644)]),
            ("forbid_vd", [("reg", "pkg/vanilla-data/meta.json", b"{}", 0o644)]),
            ("forbid_eula", [("reg", "pkg/eula.txt", b"eula=false\n", 0o644)]),
        ]
        for label, items in bad_tar_cases:
            tpath = os.path.join(td, f"bad_{label}.tar.gz")
            _make_tar(tpath, items)
            tout = os.path.join(td, f"out_{label}")
            try:
                safe_extract_archive(tpath, tout)
                raise AssertionError(f"expected tar rejection for {label}")
            except StandaloneE2EError as exc:
                assert exc.category == "archive_safety", f"{label}: {exc.category}"

        # Size limit bomb guard
        bomb_tar = os.path.join(td, "bomb.tar.gz")
        _make_tar(bomb_tar, [("reg", "pkg/big", b"A" * 1024, 0o644)])
        try:
            safe_extract_archive(bomb_tar, os.path.join(td, "out_bomb"), max_total_bytes=512)
            raise AssertionError("expected tar byte cap rejection")
        except StandaloneE2EError as exc:
            assert exc.category == "archive_safety"

        # Zip positive + negative
        good_zip = os.path.join(td, "good.zip")
        with zipfile.ZipFile(good_zip, "w") as zf:
            zi = zipfile.ZipInfo("bundle/beichenmc")
            zi.external_attr = (stat.S_IFREG | 0o7777) << 16
            zf.writestr(zi, b"#!/bin/sh\n")
            zf.writestr("bundle/xbeichen", b"BE")
            zf.writestr("bundle/xbeichen_proxy", b"PX")
        zout = os.path.join(td, "zout")
        assert safe_extract_archive(good_zip, zout)["file_count"] == 3
        zmode = stat.S_IMODE(os.lstat(os.path.join(zout, "bundle", "beichenmc")).st_mode)
        assert (zmode & 0o7000) == 0 and (zmode & 0o022) == 0

        bad_zip = os.path.join(td, "bad.zip")
        with zipfile.ZipFile(bad_zip, "w") as zf:
            zf.writestr("../evil", b"x")
        try:
            safe_extract_archive(bad_zip, os.path.join(td, "zbad"))
            raise AssertionError("expected zip traversal rejection")
        except StandaloneE2EError as exc:
            assert exc.category == "archive_safety"

        sym_zip = os.path.join(td, "sym.zip")
        with zipfile.ZipFile(sym_zip, "w") as zf:
            zi = zipfile.ZipInfo("bundle/link")
            zi.external_attr = (stat.S_IFLNK | 0o777) << 16
            zf.writestr(zi, b"/etc/passwd")
        try:
            safe_extract_archive(sym_zip, os.path.join(td, "zsym"))
            raise AssertionError("expected zip symlink rejection")
        except StandaloneE2EError as exc:
            assert exc.category == "archive_safety"

        # Exclusive NEWJSON guard
        existing = os.path.join(td, "existing.json")
        red = SecretRedactor()
        red.add("super-secret-value-123456")
        write_new_json(existing, {"secret_echo": "val=super-secret-value-123456"}, red)
        with open(existing, "r", encoding="utf-8") as fh:
            written_txt = fh.read()
        assert "super-secret-value-123456" not in written_txt
        assert "[REDACTED_SECRET]" in written_txt
        try:
            write_new_json(existing, {"overwrite": True}, red)
            raise AssertionError("expected NEWJSON overwrite refusal")
        except StandaloneE2EError as exc:
            assert exc.category == "record_exists"

    # 3. Launcher --help contract parser
    good_help = "Usage: beichenmc [--online-mode BOOL] [--bind IP] [--port PORT] [--backend-port PORT] [--vanilla-data DIR] [--work-dir DIR] [--backend] [--proxy] [--config FILE] [--forwarding-secret-file FILE]"
    c = parse_launcher_help_contract(0, good_help)
    assert c.data_dir_flag == "--vanilla-data"
    assert c.work_dir_flag == "--work-dir"
    assert c.config_flag == "--config"
    assert c.secret_file_flag == "--forwarding-secret-file"
    cmd_test = build_default_launch_cmd(
        "/launcher",
        c,
        "/wd",
        "/vd",
        25565,
        backend_port=25566,
        server_config="/wd/server.toml",
    )
    assert cmd_test[cmd_test.index("--backend-port") + 1] == "25566"
    assert cmd_test[cmd_test.index("--config") + 1] == "/wd/server.toml"
    cmd_unconfigured = build_default_launch_cmd(
        "/launcher", c, "/wd", "/vd", 25565, backend_port=25566
    )
    assert "--config" not in cmd_unconfigured
    assert "--world-dir" not in cmd_unconfigured
    try:
        parse_launcher_help_contract(0, "Usage: beichenmc --bind IP --port PORT --vanilla-data DIR")
        raise AssertionError("expected missing required flag failure")
    except StandaloneE2EError as exc:
        assert exc.category == "missing_launcher_flag"

    # 4. /proc/net/tcp parser (endian-aware)
    v4_loop = parse_proc_net_tcp_line("   0: 0100007F:63DD 00000000:0000 0A 00:00 00:00 00 1000 0 12345 1", False)
    assert v4_loop is not None and v4_loop["loopback"] and v4_loop["port"] == 25565
    v4_any = parse_proc_net_tcp_line("   0: 00000000:63DD 00000000:0000 0A 00:00 00:00 00 1000 0 12346 1", False)
    assert v4_any is not None and not v4_any["loopback"]
    v4_est = parse_proc_net_tcp_line("   0: 0100007F:63DD 0100007F:9999 01 00:00 00:00 00 1000 0 12347 1", False)
    assert v4_est is None
    if sys.byteorder == "little":
        v6_loop = parse_proc_net_tcp_line(
            "   0: 00000000000000000000000001000000:63DD 00000000000000000000000000000000:0000 0A 00:00 00:00 00 1000 0 12348 1",
            True,
        )
        assert v6_loop is not None and v6_loop["loopback"] and v6_loop["ip"] == "::1"
        v6_mapped = parse_proc_net_tcp_line(
            "   0: 0000000000000000FFFF00000100007F:63DD 00000000000000000000000000000000:0000 0A 00:00 00:00 00 1000 0 12349 1",
            True,
        )
        assert v6_mapped is not None and v6_mapped["loopback"]
        v6_any = parse_proc_net_tcp_line(
            "   0: 00000000000000000000000000000000:63DD 00000000000000000000000000000000:0000 0A 00:00 00:00 00 1000 0 12350 1",
            True,
        )
        assert v6_any is not None and not v6_any["loopback"]

    # 5. Registry loader + MC 26.4 / 26.4.1 ClientboundCommandsPacket parser
    real_arg_names = (
        "minecraft:angle",
        "minecraft:block_pos",
        "minecraft:block_predicate",
        "minecraft:block_state",
        "minecraft:bool",
        "minecraft:column_pos",
        "minecraft:component",
        "minecraft:context_float_provider",
        "minecraft:context_int_provider",
        "minecraft:dialog",
        "minecraft:dimension",
        "minecraft:double",
        "minecraft:entity",
        "minecraft:entity_anchor",
        "minecraft:feature",
        "minecraft:float",
        "minecraft:float_range",
        "minecraft:function",
        "minecraft:game_profile",
        "minecraft:gamemode",
        "minecraft:greedy_string",
        "minecraft:heightmap",
        "minecraft:hex_color",
        "minecraft:int_range",
        "minecraft:integer",
        "minecraft:item_predicate",
        "minecraft:item_slot",
        "minecraft:item_slots",
        "minecraft:item_stack",
        "minecraft:long",
        "minecraft:loot_modifier",
        "minecraft:loot_predicate",
        "minecraft:loot_table",
        "minecraft:message",
        "minecraft:nbt_compound_tag",
        "minecraft:nbt_path",
        "minecraft:nbt_tag",
        "minecraft:objective",
        "minecraft:objective_criteria",
        "minecraft:operation",
        "minecraft:particle",
        "minecraft:pattern",
        "minecraft:quoted_string",
        "minecraft:resource",
        "minecraft:resource_location",
        "minecraft:resource_or_tag",
        "minecraft:resource_selector",
        "minecraft:rotation",
        "minecraft:score_holder",
        "minecraft:scoreboard_slot",
        "minecraft:slot_source",
        "minecraft:style",
        "minecraft:swing_animation",
        "minecraft:swizzle",
        "minecraft:team",
        "minecraft:team_color",
        "minecraft:template_mirror",
        "minecraft:template_rotation",
        "minecraft:time",
        "minecraft:uuid",
        "minecraft:vec2",
        "minecraft:vec3",
        "minecraft:word",
    )
    real_sugg_names = (
        "minecraft:ask_server",
        "minecraft:available_sounds",
        "minecraft:summonable_entities",
        "minecraft:post_effects",
        "minecraft:literal",
    )
    assert set(real_arg_names) == KNOWN_ARG_PARSERS
    assert set(real_sugg_names) == KNOWN_SUGG_TYPES

    def _write_schema_dir(base: str, proto_ver: int, ver_name: str, arg_entries: dict[str, Any], sugg_entries: dict[str, Any]) -> None:
        data_dir = os.path.join(base, "data")
        os.makedirs(data_dir, exist_ok=True)
        with open(os.path.join(base, "meta.json"), "w", encoding="utf-8") as fh:
            json.dump({"name": ver_name, "id": ver_name, "protocol_version": proto_ver}, fh)
        with open(os.path.join(data_dir, "packets.json"), "w", encoding="utf-8") as fh:
            json.dump({"play": {"clientbound": {"minecraft:commands": {"protocol_id": DEFAULT_COMMANDS_PACKET_ID}}}}, fh)
        with open(os.path.join(data_dir, "registries.json"), "w", encoding="utf-8") as fh:
            json.dump(
                {
                    "minecraft:command_argument_type": {"entries": arg_entries},
                    "minecraft:command_suggestion_type": {"entries": sugg_entries},
                },
                fh,
            )
        for rel_empty in ("blocks.json", "items.json", "entities.json", "tags.json", "synced_registries.json"):
            with open(os.path.join(data_dir, rel_empty), "w", encoding="utf-8") as fh:
                fh.write("{}")

    arg_entries_ok = {name: {"protocol_id": idx} for idx, name in enumerate(real_arg_names)}
    sugg_entries_ok = {name: {"protocol_id": idx} for idx, name in enumerate(real_sugg_names)}
    with tempfile.TemporaryDirectory(prefix="xb_std_reg_") as vd_td:
        vd779 = os.path.join(vd_td, "vd779")
        _write_schema_dir(vd779, PROTOCOL_779, "26.4.1", arg_entries_ok, sugg_entries_ok)
        loaded_pinfo = load_vanilla_protocol_info(vd779)
        assert loaded_pinfo.protocol_version == PROTOCOL_779
        assert loaded_pinfo.version_name == "26.4.1"
        assert loaded_pinfo.commands_packet_id == DEFAULT_COMMANDS_PACKET_ID
        assert len(loaded_pinfo.arg_types_by_id) == 63
        assert loaded_pinfo.arg_types_by_id[24] == "minecraft:integer"
        assert loaded_pinfo.arg_types_by_id[58] == "minecraft:time"
        assert loaded_pinfo.arg_types_by_id[61] == "minecraft:vec3"
        assert len(loaded_pinfo.sugg_types_by_id) == 5
        assert loaded_pinfo.sugg_types_by_id[0] == "minecraft:ask_server"
        assert loaded_pinfo.sugg_types_by_id[4] == "minecraft:literal"

        vd778 = os.path.join(vd_td, "vd778")
        _write_schema_dir(vd778, PROTOCOL_778, "26.4", arg_entries_ok, sugg_entries_ok)
        pinfo778 = load_vanilla_protocol_info(vd778)
        assert pinfo778.protocol_version == PROTOCOL_778

        vd_dup = os.path.join(vd_td, "vd_dup")
        dup_entries = dict(arg_entries_ok)
        dup_entries["minecraft:word"] = {"protocol_id": 58}
        _write_schema_dir(vd_dup, PROTOCOL_779, "26.4.1", dup_entries, sugg_entries_ok)
        try:
            load_vanilla_protocol_info(vd_dup)
            raise AssertionError("expected duplicate protocol_id rejection")
        except StandaloneE2EError as exc:
            assert exc.category == "invalid_vanilla_data"

        vd_neg = os.path.join(vd_td, "vd_neg")
        neg_entries = dict(arg_entries_ok)
        neg_entries["minecraft:time"] = {"protocol_id": -1}
        _write_schema_dir(vd_neg, PROTOCOL_779, "26.4.1", neg_entries, sugg_entries_ok)
        try:
            load_vanilla_protocol_info(vd_neg)
            raise AssertionError("expected negative protocol_id rejection")
        except StandaloneE2EError as exc:
            assert exc.category == "invalid_vanilla_data"

        vd_bad_proto = os.path.join(vd_td, "vd_bad_proto")
        _write_schema_dir(vd_bad_proto, 760, "old", arg_entries_ok, sugg_entries_ok)
        try:
            load_vanilla_protocol_info(vd_bad_proto)
            raise AssertionError("expected unsupported protocol_version rejection")
        except StandaloneE2EError as exc:
            assert exc.category == "invalid_vanilla_data"

        os.unlink(os.path.join(vd778, "data", "tags.json"))
        try:
            load_vanilla_protocol_info(vd778)
            raise AssertionError("expected missing required file rejection")
        except StandaloneE2EError as exc:
            assert exc.category == "invalid_vanilla_data"

    arg_ids = {name: pid for pid, name in loaded_pinfo.arg_types_by_id.items()}
    sugg_ids = {name: pid for pid, name in loaded_pinfo.sugg_types_by_id.items()}
    arg_types_by_id = invert_registry_map(arg_ids, "command_argument_type")
    sugg_types_by_id = invert_registry_map(sugg_ids, "command_suggestion_type")
    assert arg_types_by_id == loaded_pinfo.arg_types_by_id
    assert sugg_types_by_id == loaded_pinfo.sugg_types_by_id

    cmd_wire = _build_synthetic_commands_packet(arg_ids, sugg_ids)
    parsed_cmd = parse_commands_packet(cmd_wire, arg_types_by_id, sugg_types_by_id)
    assert parsed_cmd["node_count"] == 10
    assert parsed_cmd["root_literals"] == ["list", "ls", "time", "tp", "viewdistance"]
    assert parsed_cmd["redirects"] == [{"from": 7, "name": "ls", "to": 1, "to_name": "list"}]
    args_by_name = {a["name"]: a for a in parsed_cmd["arguments"]}
    assert args_by_name["duration"]["parser"] == "minecraft:time"
    assert args_by_name["duration"]["props"] == {"flags": 1, "min": 0, "max": None}
    assert args_by_name["duration"]["suggestion"] == "minecraft:ask_server"
    assert args_by_name["pos"]["parser"] == "minecraft:vec3"
    assert args_by_name["pos"]["props"] == {"center_integers": True}
    assert args_by_name["pos"]["suggestion"] == "minecraft:literal"
    assert args_by_name["pos"]["suggestion_literals"] == ["a", "b"]
    assert args_by_name["chunks"]["parser"] == "minecraft:integer"
    assert args_by_name["chunks"]["props"] == {"flags": 3, "min": 2, "max": 32}

    # Verify inverted map is strictly rejected rather than silently accepted.
    try:
        parse_commands_packet(cmd_wire, arg_ids, sugg_ids)  # type: ignore[arg-type]
        raise AssertionError("expected inverted argument map rejection")
    except s2.E2EError:
        pass

    # Verify integer/time flag variants (0x00, 0x02, 0x03) and rejection of bad flags / redirects.
    def _single_arg_cmd(parser_id: int, props: bytes, redirect: Optional[int] = None) -> bytes:
        bw = s2.PacketWriter()
        bw.write_varint(2)
        bw.write_u8(0x00)
        bw.write_varint(1)
        bw.write_varint(1)
        node_flags = 0x02 | 0x04 | (0x08 if redirect is not None else 0x00)
        bw.write_u8(node_flags)
        bw.write_varint(0)
        if redirect is not None:
            bw.write_varint(redirect)
        bw.write_str("val")
        bw.write_varint(parser_id)
        bw.write_bytes(props)
        bw.write_varint(0)
        return bw.to_bytes()

    p_t0 = parse_commands_packet(_single_arg_cmd(58, b"\x00"), arg_types_by_id, sugg_types_by_id)
    assert p_t0["arguments"][0]["props"] == {"flags": 0, "min": None, "max": None}
    pw_t3 = s2.PacketWriter()
    pw_t3.write_u8(0x03)
    pw_t3.write_i32_be(1)
    pw_t3.write_i32_be(24000)
    p_t3 = parse_commands_packet(_single_arg_cmd(58, pw_t3.to_bytes()), arg_types_by_id, sugg_types_by_id)
    assert p_t3["arguments"][0]["props"] == {"flags": 3, "min": 1, "max": 24000}
    pw_i2 = s2.PacketWriter()
    pw_i2.write_u8(0x02)
    pw_i2.write_i32_be(16)
    p_i2 = parse_commands_packet(_single_arg_cmd(24, pw_i2.to_bytes()), arg_types_by_id, sugg_types_by_id)
    assert p_i2["arguments"][0]["props"] == {"flags": 2, "min": None, "max": 16}

    for bad_wire in (
        cmd_wire[:-1],
        cmd_wire + b"\x00",
        _single_arg_cmd(58, b"\x04"),
        _single_arg_cmd(24, b"\x08"),
        _single_arg_cmd(58, b"\x00", redirect=99),
        _single_arg_cmd(58, b"\x00", redirect=1),
    ):
        try:
            parse_commands_packet(bad_wire, arg_types_by_id, sugg_types_by_id)
            raise AssertionError("expected malformed command tree rejection")
        except (EOFError, s2.E2EError, ValueError):
            pass

    # 6. StandaloneClient command-tree capture + protocol 779/778 handshake & packets via socketpair
    def _recv_packets(sock: socket.socket, count: int, threshold: int) -> list[tuple[int, bytes]]:
        s_buf = bytearray()
        pkts: list[tuple[int, bytes]] = []
        deadline = time.monotonic() + 2.0
        while len(pkts) < count:
            while True:
                u = s2.try_unframe_packet(s_buf, threshold)
                if u is None:
                    break
                pid, pay, cons = u
                pkts.append((pid, pay))
                del s_buf[:cons]
            if len(pkts) >= count:
                break
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise AssertionError(f"timed out waiting for {count} packets (got {len(pkts)})")
            sock.settimeout(rem)
            chunk = sock.recv(4096)
            if not chunk:
                raise AssertionError("unexpected EOF on socketpair")
            s_buf.extend(chunk)
        assert len(s_buf) == 0, f"unexpected trailing bytes on socketpair: {len(s_buf)}"
        return pkts

    def _new_test_client(sock: socket.socket, protocol: int) -> StandaloneClient:
        cli = StandaloneClient.__new__(StandaloneClient)
        cli.host = "127.0.0.1"
        cli.port = 25565
        cli.name = "SelfTest"
        cli.uuid = s2.offline_player_uuid("SelfTest")
        cli.sock = sock
        cli.buf = bytearray()
        cli.compression_threshold = -1
        cli.play = StandalonePlayState()
        cli.registry_packets = []
        cli.saw_update_tags = False
        cli.update_tags_count = 0
        cli.protocol = protocol
        cli.proto_info = loaded_pinfo
        cli.disconnect_reason = None
        return cli

    c_sock, s_sock = socket.socketpair()
    try:
        cli = _new_test_client(c_sock, PROTOCOL_779)
        s_sock.sendall(s2.frame_packet(loaded_pinfo.commands_packet_id, cmd_wire, -1))
        cli.pump_until_checked(lambda: cli.play.saw_commands_packet, "cmd tree", timeout=2.0)
        assert cli.play.commands_error is None
        assert cli.play.commands_parsed is not None
        assert "list" in cli.play.commands_parsed["root_literals"]
        assert cli.play.commands_parsed["redirects"] == [{"from": 7, "name": "ls", "to": 1, "to_name": "list"}]
    finally:
        c_sock.close()
        s_sock.close()

    sid = uuid.UUID("01020304-0506-0708-090a-0b0c0d0e0f10")
    for test_proto in (PROTOCOL_779, PROTOCOL_778):
        c_sock, s_sock = socket.socketpair()
        try:
            cli = _new_test_client(c_sock, test_proto)
            scw = s2.PacketWriter()
            scw.write_varint(256)
            lfw = s2.PacketWriter()
            lfw.write_uuid(cli.uuid)
            lfw.write_str("SelfTest")
            lfw.write_varint(0)
            lfw.write_uuid(sid)
            lfw.write_u8(s2.CONNECTION_OPT_COMPRESSION)
            s_sock.sendall(
                s2.frame_packet(s2.LOGIN_CB_SETUP_COMPRESSION, scw.to_bytes(), -1)
                + s2.frame_packet(s2.LOGIN_CB_LOGIN_FINISHED, lfw.to_bytes(), -1)
            )
            info = cli.complete_login(forwarding_secret=None, timeout=2.0)
            assert info["options"] == s2.CONNECTION_OPT_COMPRESSION
            assert cli.compression_threshold == 256
            login_pkts = _recv_packets(s_sock, 3, -1)
            assert [p[0] for p in login_pkts] == [
                s2.HANDSHAKE_SB_INTENTION,
                s2.LOGIN_SB_HELLO,
                s2.LOGIN_SB_LOGIN_ACKNOWLEDGED,
            ]
            hr = s2.PacketReader(login_pkts[0][1])
            assert hr.read_varint() == test_proto
            assert hr.read_str() == "127.0.0.1"
            assert hr.read_u16_be() == 25565
            assert hr.read_varint() == s2.INTENT_LOGIN
            assert hr.remaining() == 0

            cli.send_client_information(view_distance=2)
            cli.send_move_pos_rot(1.5, 64.0, -2.5, 45.0, 0.0, on_ground=True)
            play_pkts = _recv_packets(s_sock, 3, 256)
            assert [p[0] for p in play_pkts] == [
                s2.CONFIG_SB_CLIENT_INFORMATION,
                s2.PLAY_SB_MOVE_PLAYER_POS_ROT,
                PLAY_SB_CLIENT_TICK_END,
            ]
            cir = s2.PacketReader(play_pkts[0][1])
            assert (
                cir.read_str() == "en_us"
                and cir.read_i8() == 2
                and cir.read_varint() == 0
                and cir.read_bool() is True
                and cir.read_u8() == 0x7F
                and cir.read_varint() == 1
                and cir.read_bool() is False
                and cir.read_bool() is True
                and cir.read_varint() == 0
                and cir.remaining() == 0
            )
            mpr = s2.PacketReader(play_pkts[1][1])
            assert (
                mpr.read_f64_be() == 1.5
                and mpr.read_f64_be() == 64.0
                and mpr.read_f64_be() == -2.5
                and abs(mpr.read_f32_be() - 45.0) < 1e-5
                and mpr.read_f32_be() == 0.0
                and mpr.read_u8() == 1
                and mpr.remaining() == 0
            )
            assert play_pkts[2][1] == b""
        finally:
            c_sock.close()
            s_sock.close()

    toml_779 = build_split_proxy_toml(25577, 25566, "/tmp/forwarding.secret")
    assert "max-protocol = 779" in toml_779
    assert "default-backend-protocol = 779" in toml_779
    assert "lobby = 779" in toml_779
    assert f"login-ratelimit = {LOGIN_RATE_LIMIT_MS}" in toml_779
    assert LOGIN_RATE_LIMIT_MS == 3000
    assert LOGIN_PACE_INTERVAL_S >= 3.25
    toml_778 = build_split_proxy_toml(25577, 25566, "/tmp/forwarding.secret", backend_protocol=PROTOCOL_778)
    assert "default-backend-protocol = 778" in toml_778
    assert "lobby = 778" in toml_778
    assert DEFAULT_WORLD_DIRNAME == "world"
    assert SPLIT_WORLD_DIRNAME != DEFAULT_WORLD_DIRNAME
    split_server_toml = build_split_server_toml(25566)
    assert f'world_dir = "{SPLIT_WORLD_DIRNAME}"' in split_server_toml
    assert 'world_dir = "world"' not in split_server_toml

    # 7. Diagnosis table coverage
    assert diagnose_failure("sigterm_survivor", "pid 42").startswith("[sigterm_survivor]")

    # 8. Safe movement target stays in same chunk
    for sx in (0.5, 13.5, 15.9, -0.5, -17.2):
        tx, _, _ = _safe_move_target(sx, 64.0, 0.5)
        assert math.floor(tx / 16.0) == math.floor(sx / 16.0)

    # 9. Port reuse probe rejects live listeners but accepts released ports
    holder = _bind_loopback_probe(0)
    held_port = int(holder.getsockname()[1])
    try:
        try:
            verify_port_bindable_loopback(held_port, "self_test")
            raise AssertionError("expected active-listener rejection")
        except StandaloneE2EError as exc:
            assert exc.category == "port_unavailable"
    finally:
        holder.close()
    verify_port_bindable_loopback(held_port, "self_test")

    print("PASS --self-test: EULA strict parser, safe tar/zip extraction, bundle inspection, help contract, /proc tcp loopback parser, registry loader, command tree codec (flags/redirects), protocol 779/778 client packets, redaction, NEWJSON guard, diagnosis")


# ---------------------------------------------------------------------------
# Main entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Independent standalone BeichenMC archive E2E verifier (MC 26.4.1 / 779 and 26.4 / 778)"
    )
    parser.add_argument("--archive", help="Path to standalone release archive (.tar* or .zip)")
    parser.add_argument("--vanilla-data", help="Path to locally extracted MC 26.4 / 26.4.1 vanilla-data directory")
    parser.add_argument("--eula-file", help="Path to supplied genuine eula=true file (read-only)")
    parser.add_argument("--port", type=int, default=0, help="Controlled localhost public TCP port (0 = ephemeral)")
    parser.add_argument(
        "--protocol",
        type=int,
        choices=SUPPORTED_PROTOCOLS,
        default=DEFAULT_PROTOCOL,
        help="Primary Java protocol version to test (779=26.4.1 default, 778=26.4 native)",
    )
    parser.add_argument("--record", help="Path to NEW JSON output file (refuses to overwrite)")
    parser.add_argument("--self-test", action="store_true", help="Run offline self-tests only")
    return parser.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    if args.self_test:
        run_self_test()
        return 0

    missing_args = [
        flag
        for flag, val in (
            ("--archive", args.archive),
            ("--vanilla-data", args.vanilla_data),
            ("--eula-file", args.eula_file),
            ("--record", args.record),
        )
        if not val
    ]
    if missing_args:
        print(f"FAIL: missing required argument(s): {', '.join(missing_args)}", file=sys.stderr)
        return 2
    if args.port < 0 or args.port > 65535:
        print(f"FAIL: --port out of range 0..65535: {args.port}", file=sys.stderr)
        return 2

    record_path = os.path.abspath(args.record)
    if os.path.lexists(record_path):
        print(f"FAIL: --record already exists (refusing to overwrite): {record_path}", file=sys.stderr)
        return 2

    redactor = SecretRedactor()
    work_root = tempfile.mkdtemp(prefix="beichen_standalone_e2e_")
    os.chmod(work_root, 0o700)
    log_dir = os.path.join(work_root, "logs")
    os.makedirs(log_dir, mode=0o700, exist_ok=True)
    extract_dir = os.path.join(work_root, "extract")

    report: dict[str, Any] = {
        "schema": SCHEMA_VERSION,
        "started_at": utc_now_iso(),
        "finished_at": None,
        "overall": "FAIL",
        "protocol": args.protocol,
        "work_root": work_root,
        "archive": {"path": os.path.abspath(args.archive)},
        "vanilla_data": {"path": os.path.abspath(args.vanilla_data)},
        "eula": {
            "path": os.path.abspath(args.eula_file),
            "created_or_accepted_by_harness": False,
        },
        "phases": {},
        "failure": None,
        "diagnosis": None,
    }
    eula_sha_before: Optional[str] = None
    passed = False

    try:
        # Phase 0: preflight & safe extraction
        eula_bytes, eula_sha_before = load_and_verify_eula_file(args.eula_file)
        report["eula"]["supplied_sha256"] = eula_sha_before

        proto_info = load_vanilla_protocol_info(args.vanilla_data)
        report["vanilla_data"].update(
            {
                "meta_protocol_version": proto_info.protocol_version,
                "meta_version_name": proto_info.version_name,
                "commands_packet_id": proto_info.commands_packet_id,
                "arg_type_count": len(proto_info.arg_types_by_id),
                "sugg_type_count": len(proto_info.sugg_types_by_id),
            }
        )

        if not os.path.isfile(args.archive):
            raise StandaloneE2EError("archive_missing", f"--archive not found: {args.archive}", phase="preflight")
        report["archive"]["sha256"] = sha256_file(args.archive)
        report["archive"]["size_bytes"] = os.path.getsize(args.archive)

        extract_stats = safe_extract_archive(args.archive, extract_dir)
        report["archive"].update(extract_stats)
        bundle = inspect_extracted_bundle(extract_dir)
        report["archive"].update(bundle.to_record())
        ensure_executable(bundle.launcher_path, "launcher")
        ensure_executable(bundle.backend_path, "backend")
        ensure_executable(bundle.proxy_path, "proxy")

        env = build_clean_env(work_root)
        help_cwd = os.path.join(work_root, "help_cwd")
        os.makedirs(help_cwd, mode=0o700, exist_ok=True)
        contract = probe_launcher_contract(bundle.launcher_path, help_cwd, env, redactor)
        report["launcher_contract"] = contract.to_record()

        ports = allocate_distinct_ports(args.port, count=2)
        public_port, backend_port = ports[0], ports[1]
        report["phases"]["preflight"] = {
            "ok": True,
            "public_port": public_port,
            "backend_port": backend_port,
        }

        # Phase 1: negative prestart & runtime guards
        report["phases"]["guards"] = run_guards(
            bundle=bundle,
            contract=contract,
            vanilla_data=proto_info.path,
            eula_bytes=eula_bytes,
            work_root=work_root,
            log_dir=log_dir,
            env=env,
            redactor=redactor,
        )

        # Phase 2: standalone default (--online-mode false --bind 127.0.0.1) + restart persistence
        report["phases"]["standalone_default"] = run_standalone_default(
            bundle=bundle,
            contract=contract,
            proto_info=proto_info,
            eula_bytes=eula_bytes,
            public_port=public_port,
            work_root=work_root,
            log_dir=log_dir,
            env=env,
            redactor=redactor,
            protocol=args.protocol,
            backend_port=backend_port,
        )

        # Phase 3: split-role (--backend and --proxy in same workdir)
        report["phases"]["split_role"] = run_split_role(
            bundle=bundle,
            contract=contract,
            proto_info=proto_info,
            eula_bytes=eula_bytes,
            work_root=work_root,
            log_dir=log_dir,
            env=env,
            redactor=redactor,
            protocol=args.protocol,
        )

        # Phase 4: D5-SUP-POLICY-01 child-loss supervision contract
        report["phases"]["child_loss_policy"] = run_child_loss_policy(
            bundle=bundle,
            contract=contract,
            proto_info=proto_info,
            eula_bytes=eula_bytes,
            work_root=work_root,
            log_dir=log_dir,
            env=env,
            redactor=redactor,
        )

        # Verify caller's genuine EULA file remained completely untouched.
        eula_sha_after = sha256_file(args.eula_file)
        report["eula"]["unchanged_after"] = eula_sha_after == eula_sha_before
        if not report["eula"]["unchanged_after"]:
            raise StandaloneE2EError(
                "invalid_eula",
                "caller-supplied --eula-file was modified during the run",
                phase="postflight",
            )

        report["overall"] = "PASS"
        passed = True
    except StandaloneE2EError as exc:
        msg = redactor.scrub(str(exc))
        diag = redactor.scrub(diagnose_failure(exc.category, msg))
        report["failure"] = {
            "phase": exc.phase or "unknown",
            "category": exc.category,
            "message": msg,
            "evidence_dir": work_root,
        }
        report["diagnosis"] = diag
        print(f"FAIL [{exc.phase or 'unknown'}] {diag}", file=sys.stderr)
    except Exception as exc:
        msg = redactor.scrub(f"{type(exc).__name__}: {exc}")
        diag = redactor.scrub(diagnose_failure("wire_protocol_error", msg))
        report["failure"] = {
            "phase": "unexpected",
            "category": type(exc).__name__,
            "message": msg,
            "evidence_dir": work_root,
        }
        report["diagnosis"] = diag
        print(f"FAIL [unexpected] {diag}", file=sys.stderr)
    finally:
        if eula_sha_before is not None and os.path.isfile(args.eula_file):
            try:
                report["eula"]["unchanged_after"] = sha256_file(args.eula_file) == eula_sha_before
            except OSError:
                pass
        report["finished_at"] = utc_now_iso()
        try:
            write_new_json(record_path, report, redactor)
        except StandaloneE2EError as rec_exc:
            print(f"FAIL [record] {rec_exc}", file=sys.stderr)
            passed = False
        if passed:
            shutil.rmtree(work_root, ignore_errors=True)
        else:
            print(f"EVIDENCE KEPT: {work_root}", file=sys.stderr)

    if passed:
        print(f"PASS: standalone E2E verified; record={record_path}")
        return 0
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
