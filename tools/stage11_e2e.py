#!/usr/bin/env python3
"""Stage 11 end-to-end verification suite for the full 27-MIT-plugin XBeichen stack.

Stdlib-only, event-driven verification reusing stage2_e2e and stage3_e2e MC 26.4 / RCON / proxy helpers.

Suites:
  1. Build `--release --export-rt` host binary & ALL 27 MIT `.so` plugins + binary size report
  2. Live simultaneous 27-plugin load via `--plugin-dir`, full per-plugin matrix, and zero-drop `/xreload`
  3. Optional live `beichenmc-proxy` -> 27-plugin `xbeichen` verification (--proxy-bin)

Live runs require --eula-file PATH pointing to a preexisting accepted regular eula.txt
copied read-only into every temporary backend/proxy work directory. The suite never
writes or synthesizes agreement and never passes --accept-eula.
Use --self-test for offline CLI, codec, plugin manifest, EULA refusal, and assertion checks.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import secrets
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import threading
from typing import Any, Callable, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402
import stage3_e2e as s3  # noqa: E402

E2EError = s2.E2EError
REPO_ROOT = s2.REPO_ROOT
PROXY_ROLES: tuple[str, ...] = ("auto", "bundled", "independent", "external-rust")
BUNDLED_PROXY_BASENAME = "xbeichen_proxy"
LEGACY_RUST_PROXY_BASENAMES: tuple[str, ...] = ("beichenmc-proxy", "beichenmc-proxy.exe")
MAX_EULA_BYTES = 64 * 1024
S11_SERVER_READY_RE = re.compile(
    r"\bREADY\s+port=(\d+)\s+rcon_port=(\d+)\s+forwarding=(\S+)\s+vanilla_data=(\S+)\b"
)
S11_PROXY_READY_RE = re.compile(
    r"(?:Listening\s+on\s+(?:/|\S+:\d+)"
    r"|(?:XBeichen\s+Proxy|beichenmc-proxy|proxy)\s+(?:listening|ready)"
    r"|\bPROXY[_-]?READY\b"
    r"|\bREADY\s+proxy\b)",
    re.IGNORECASE,
)

# MC 26.4.1 (protocol 778) verified Play clientbound/serverbound packet IDs.
PLAY_CB_ADD_ENTITY = 1
PLAY_CB_BOSS_EVENT = 10
PLAY_CB_CONTAINER_CLOSE = 18
PLAY_CB_CONTAINER_SET_SLOT = 21
PLAY_CB_CUSTOM_PAYLOAD = 25
PLAY_CB_OPEN_SCREEN = 61
PLAY_CB_REMOVE_ENTITIES = 79
PLAY_CB_RESET_SCORE = 81
PLAY_CB_SET_DISPLAY_OBJECTIVE = 101
PLAY_CB_SET_ENTITY_DATA = 102
PLAY_CB_SET_OBJECTIVE = 109
PLAY_CB_SET_PLAYER_TEAM = 112
PLAY_CB_SET_SCORE = 113
PLAY_CB_TAB_LIST = 126
PLAY_CB_TELEPORT_ENTITY = 129
PLAY_SB_CUSTOM_PAYLOAD = 22

# Verified MC 26.4.1 registry IDs (`vanilla-data/data/registries.json`).
ENTITY_TYPE_TEXT_DISPLAY = 137
ENTITY_TYPE_VILLAGER = 145
COMPONENT_DAMAGE = 3
COMPONENT_CUSTOM_NAME = 6
COMPONENT_LORE = 11

# BossEvent action ordinals.
BOSS_ACTION_ADD = 0
BOSS_ACTION_REMOVE = 1
BOSS_ACTION_UPDATE_PROGRESS = 2
BOSS_ACTION_UPDATE_NAME = 3
BOSS_ACTION_UPDATE_STYLE = 4

# Entity metadata serializer IDs emitted by plugin_bridge.blood.
META_SER_BYTE = 0
META_SER_COMPONENT = 5
META_SER_OPT_COMPONENT = 6
META_SER_BOOLEAN = 8
META_SER_VECTOR3 = 39

# Feather Client Server API (protocol v6) wire constants.
FEATHER_CHANNEL = "feather:client"
FEATHER_PROTOCOL_VERSION = 6
FEATHER_C2S_CLIENT_HELLO = 1
FEATHER_S2C_HANDSHAKE = 0
FEATHER_PLATFORM_FABRIC = 1

# Exact 27 public MIT Tier-B plugins loaded simultaneously in Stage 11.
MIT_PLUGINS: tuple[str, ...] = (
    "xb_perms",
    "xb_chat",
    "xb_chatcolor",
    "xb_anvilcolors",
    "xb_cmdhide",
    "xb_startcommands",
    "xb_sit",
    "xb_vanish",
    "xb_feather",
    "xb_voice",
    "xb_invwatch",
    "xb_invrollback",
    "xb_blocklog",
    "xb_builder",
    "xb_basics",
    "xb_teams",
    "xb_tab",
    "xb_worlds",
    "xb_npcs",
    "xb_menus",
    "xb_customcmd",
    "xb_combattag",
    "xb_regions",
    "xb_claims",
    "xb_holograms",
    "xb_graves",
    "xb_discordbridge",
)

send_command = s3.send_command
wait_chat_substr = s3.wait_chat_substr
encode_chat_command = s3.encode_chat_command
check_dylib_exports = s3.check_dylib_exports
assert_rcon_ok_exec = s3.assert_rcon_ok_exec


# ---------------------------------------------------------------------------
# Protocol & Client Helpers
# ---------------------------------------------------------------------------


def encode_feather_client_hello(platform_ord: int, mods: list[str]) -> bytes:
    """Encodes a Feather C2SClientHello binary payload (protocol v6)."""
    w = s2.PacketWriter()
    w.write_varint(FEATHER_C2S_CLIENT_HELLO)
    w.write_varint(platform_ord)
    w.write_varint(len(mods))
    for mod_id in mods:
        w.write_str(mod_id)
    return w.to_bytes()


def decode_feather_server_hello(data: bytes) -> tuple[int, int]:
    """Decodes a Feather S2CHandshake binary payload -> (msg_id, protocol_version)."""
    r = s2.PacketReader(data)
    msg_id = r.read_varint()
    proto = r.read_varint()
    if r.remaining() != 0:
        raise E2EError(f"unexpected trailing bytes in Feather ServerHello: {r.remaining()}")
    return msg_id, proto


def decode_tab_list(payload: bytes) -> dict[str, str]:
    """Decodes MC 26.4.1 ClientboundTabListPacket (id 126)."""
    r = s2.PacketReader(payload)
    header = s2.text_component_plain(r.read_nbt_network_tag())
    footer = s2.text_component_plain(r.read_nbt_network_tag())
    if r.remaining() != 0:
        raise E2EError(f"TabList: {r.remaining()} trailing bytes")
    return {"header": header, "footer": footer}


def decode_boss_event(payload: bytes) -> dict[str, Any]:
    """Decodes MC 26.4.1 ClientboundBossEventPacket (id 10)."""
    r = s2.PacketReader(payload)
    bar_uuid = r.read_uuid()
    action = r.read_varint()
    out: dict[str, Any] = {"uuid": bar_uuid, "action": action}
    if action == BOSS_ACTION_ADD:
        out["title"] = s2.text_component_plain(r.read_nbt_network_tag())
        out["progress"] = r.read_f32_be()
        out["color"] = r.read_varint()
        out["style"] = r.read_varint()
        out["flags"] = r.read_u8()
    elif action == BOSS_ACTION_REMOVE:
        pass
    elif action == BOSS_ACTION_UPDATE_PROGRESS:
        out["progress"] = r.read_f32_be()
    elif action == BOSS_ACTION_UPDATE_NAME:
        out["title"] = s2.text_component_plain(r.read_nbt_network_tag())
    elif action == BOSS_ACTION_UPDATE_STYLE:
        out["color"] = r.read_varint()
        out["style"] = r.read_varint()
    else:
        raise E2EError(f"BossEvent: unsupported action={action}")
    if r.remaining() != 0:
        raise E2EError(f"BossEvent action={action}: {r.remaining()} trailing bytes")
    return out


def decode_set_objective(payload: bytes) -> dict[str, Any]:
    """Decodes MC 26.4.1 ClientboundSetObjectivePacket (id 109)."""
    r = s2.PacketReader(payload)
    name = r.read_str()
    method = r.read_i8()
    display_name: Optional[str] = None
    render_type: Optional[int] = None
    has_num_fmt: Optional[bool] = None
    if method in (0, 2):
        display_name = s2.text_component_plain(r.read_nbt_network_tag())
        render_type = r.read_varint()
        has_num_fmt = r.read_bool()
        if has_num_fmt:
            # Skip optional NumberFormat type/body if emitted by future server builds.
            _fmt_tail = r.read_remaining()
    elif method != 1:
        raise E2EError(f"SetObjective {name!r}: invalid method={method}")
    if r.remaining() != 0:
        raise E2EError(f"SetObjective {name!r} method={method}: {r.remaining()} trailing bytes")
    return {
        "name": name,
        "method": method,
        "display_name": display_name,
        "render_type": render_type,
        "has_num_fmt": has_num_fmt,
    }


def decode_set_display_objective(payload: bytes) -> dict[str, Any]:
    """Decodes MC 26.4.1 ClientboundSetDisplayObjectivePacket (id 101)."""
    r = s2.PacketReader(payload)
    slot = r.read_varint()
    objective_name = r.read_str()
    if r.remaining() != 0:
        raise E2EError(f"SetDisplayObjective: {r.remaining()} trailing bytes")
    return {"slot": slot, "objective_name": objective_name}


def decode_set_score(payload: bytes) -> dict[str, Any]:
    """Decodes MC 26.4.1 ClientboundSetScorePacket (id 113)."""
    r = s2.PacketReader(payload)
    owner = r.read_str()
    objective_name = r.read_str()
    score = r.read_varint()
    has_display = r.read_bool()
    display = s2.text_component_plain(r.read_nbt_network_tag()) if has_display else None
    has_num_fmt = r.read_bool()
    if has_num_fmt:
        _fmt_tail = r.read_remaining()
    if r.remaining() != 0:
        raise E2EError(f"SetScore {owner!r}/{objective_name!r}: {r.remaining()} trailing bytes")
    return {
        "owner": owner,
        "objective_name": objective_name,
        "score": score,
        "has_display": has_display,
        "display": display,
        "has_num_fmt": has_num_fmt,
    }


def decode_reset_score(payload: bytes) -> dict[str, Any]:
    """Decodes MC 26.4.1 ClientboundResetScorePacket (id 81)."""
    r = s2.PacketReader(payload)
    owner = r.read_str()
    has_obj = r.read_bool()
    objective_name = r.read_str() if has_obj else None
    if r.remaining() != 0:
        raise E2EError(f"ResetScore: {r.remaining()} trailing bytes")
    return {"owner": owner, "objective_name": objective_name}


def decode_set_player_team(payload: bytes) -> dict[str, Any]:
    """Decodes MC 26.4.1 ClientboundSetPlayerTeamPacket (id 112) as emitted by plugin_bridge."""
    r = s2.PacketReader(payload)
    team_name = r.read_str()
    method = r.read_i8()
    out: dict[str, Any] = {"team_name": team_name, "method": method}
    if method == 0:
        out["display_name"] = s2.text_component_plain(r.read_nbt_network_tag())
        out["prefix"] = s2.text_component_plain(r.read_nbt_network_tag())
        out["suffix"] = s2.text_component_plain(r.read_nbt_network_tag())
        out["nametag_vis"] = r.read_varint()
        out["collision_rule"] = r.read_varint()
        has_color = r.read_bool()
        out["color"] = r.read_varint() if has_color else None
        out["options"] = r.read_i8()
        member_count = r.read_varint()
        if member_count < 0:
            raise E2EError(f"SetPlayerTeam {team_name!r}: negative member count {member_count}")
        out["members"] = [r.read_str() for _ in range(member_count)]
        if r.remaining() != 0:
            raise E2EError(f"SetPlayerTeam {team_name!r}: {r.remaining()} trailing bytes")
    elif method == 1:
        if r.remaining() != 0:
            raise E2EError(f"SetPlayerTeam remove {team_name!r}: {r.remaining()} trailing bytes")
    return out


def decode_set_entity_data(payload: bytes) -> dict[str, Any]:
    """Decodes MC 26.4.1 ClientboundSetEntityDataPacket (id 102)."""
    r = s2.PacketReader(payload)
    entity_id = r.read_varint()
    rest_start = r.pos
    if len(payload) <= rest_start or payload[-1] != 0xFF:
        raise E2EError(f"SetEntityData eid={entity_id}: missing 0xFF terminator")
    entries: dict[int, tuple[int, Any]] = {}
    parsed_all = True
    while r.pos < len(payload):
        idx = r.read_u8()
        if idx == 0xFF:
            break
        ser = r.read_varint()
        if ser == META_SER_BYTE:
            entries[idx] = (ser, r.read_u8())
        elif ser == META_SER_COMPONENT:
            entries[idx] = (ser, s2.text_component_plain(r.read_nbt_network_tag()))
        elif ser == META_SER_OPT_COMPONENT:
            present = r.read_bool()
            val = s2.text_component_plain(r.read_nbt_network_tag()) if present else None
            entries[idx] = (ser, val)
        elif ser == META_SER_BOOLEAN:
            entries[idx] = (ser, r.read_bool())
        elif ser == META_SER_VECTOR3:
            entries[idx] = (ser, (r.read_f32_be(), r.read_f32_be(), r.read_f32_be()))
        else:
            parsed_all = False
            break
    if parsed_all and r.remaining() != 0:
        raise E2EError(f"SetEntityData eid={entity_id}: {r.remaining()} trailing bytes")
    return {
        "entity_id": entity_id,
        "entries": entries,
        "parsed_all": parsed_all,
        "raw_len": len(payload) - rest_start - 1,
    }


def decode_open_screen(payload: bytes) -> dict[str, Any]:
    """Decodes MC 26.4.1 ClientboundOpenScreenPacket (id 61)."""
    r = s2.PacketReader(payload)
    container_id = r.read_varint()
    menu_type = r.read_varint()
    title = s2.text_component_plain(r.read_nbt_network_tag())
    if r.remaining() != 0:
        raise E2EError(f"OpenScreen: {r.remaining()} trailing bytes")
    return {"container_id": container_id, "menu_type": menu_type, "title": title}


def decode_container_set_slot(payload: bytes) -> dict[str, Any]:
    """Decodes MC 26.4.1 ClientboundContainerSetSlotPacket (id 21) including custom_name/lore."""
    r = s2.PacketReader(payload)
    container_id = r.read_varint()
    state_id = r.read_varint()
    slot = r.read_i16_be()
    count = r.read_varint()
    if count <= 0:
        if r.remaining() != 0:
            raise E2EError(f"ContainerSetSlot empty: {r.remaining()} trailing bytes")
        return {
            "container_id": container_id,
            "state_id": state_id,
            "slot": slot,
            "count": count,
            "item_id": None,
            "added_components": 0,
            "removed_components": 0,
            "components": {},
            "custom_name": None,
            "custom_name_bytes_len": 0,
            "lore": [],
        }
    item_id = r.read_varint()
    added = r.read_varint()
    removed = r.read_varint()
    if added < 0 or removed < 0:
        raise E2EError(f"ContainerSetSlot slot={slot}: negative patch counts {added}/{removed}")
    components: dict[int, Any] = {}
    custom_name: Optional[str] = None
    custom_name_bytes_len = 0
    lore: list[str] = []
    parsed_all = True
    for _ in range(added):
        comp_id = r.read_varint()
        if comp_id == COMPONENT_CUSTOM_NAME:
            start = r.pos
            tag = r.read_nbt_network_tag()
            custom_name_bytes_len = r.pos - start
            custom_name = s2.text_component_plain(tag)
            components[comp_id] = custom_name
        elif comp_id == COMPONENT_LORE:
            line_count = r.read_varint()
            if line_count < 0:
                raise E2EError(f"ContainerSetSlot slot={slot}: negative lore count {line_count}")
            lore = [s2.text_component_plain(r.read_nbt_network_tag()) for _ in range(line_count)]
            components[comp_id] = lore
        elif comp_id == COMPONENT_DAMAGE:
            components[comp_id] = r.read_varint()
        else:
            components[comp_id] = None
            parsed_all = False
            break
    if parsed_all:
        for _ in range(removed):
            _ = r.read_varint()
        if r.remaining() != 0:
            raise E2EError(f"ContainerSetSlot slot={slot}: {r.remaining()} trailing bytes")
    return {
        "container_id": container_id,
        "state_id": state_id,
        "slot": slot,
        "count": count,
        "item_id": item_id,
        "added_components": added,
        "removed_components": removed,
        "components": components,
        "custom_name": custom_name,
        "custom_name_bytes_len": custom_name_bytes_len,
        "lore": lore,
    }


def _write_nbt_plain_str(w: s2.PacketWriter, text: str) -> None:
    """Encodes a plain TextComponent as rootless network NBT TAG_String (0x08 || u16_be || utf8)."""
    raw = text.encode("utf-8")
    w.write_u8(0x08)
    w.write_u16_be(len(raw))
    w.write_bytes(raw)


class Stage11Client(s2.MCClient):
    """MCClient subclass capturing all raw Play packets and CustomPayload packets."""

    def __init__(self, host: str, port: int, name: str, timeout: float = 10.0) -> None:
        super().__init__(host, port, name, timeout=timeout)
        self.custom_payloads: list[tuple[str, bytes]] = []
        self.raw_packets: dict[int, list[bytes]] = {}

    def send_custom_payload(self, channel: str, data: bytes) -> None:
        w = s2.PacketWriter()
        w.write_str(channel)
        w.write_bytes(data)
        self.send(PLAY_SB_CUSTOM_PAYLOAD, w.to_bytes())

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        self.raw_packets.setdefault(pkt_id, []).append(payload)
        if pkt_id == PLAY_CB_CUSTOM_PAYLOAD:
            r = s2.PacketReader(payload)
            channel = r.read_str()
            data = r.read_remaining()
            self.custom_payloads.append((channel, data))
            return
        super().handle_play_packet(pkt_id, payload)


def wait_raw_packet(
    client: Stage11Client,
    pkt_id: int,
    predicate: Optional[Callable[[bytes], bool]] = None,
    start_idx: int = 0,
    timeout: float = 6.0,
    desc: Optional[str] = None,
) -> bytes:
    """Pumps Play packets until a raw packet `pkt_id` matching `predicate` arrives from `start_idx`."""

    def find_match() -> Optional[bytes]:
        pkts = client.raw_packets.get(pkt_id, [])
        for raw in pkts[start_idx:]:
            if predicate is None or predicate(raw):
                return raw
        return None

    label = desc or f"{client.name} receives play packet id={pkt_id}"
    client.pump_until(lambda: find_match() is not None, label, timeout=timeout)
    found = find_match()
    assert found is not None
    return found


def wait_custom_payload(
    client: Stage11Client,
    channel: str,
    start_idx: int = 0,
    timeout: float = 6.0,
    desc: Optional[str] = None,
) -> bytes:
    """Pumps Play packets until a CustomPayload on `channel` arrives from `start_idx`."""

    def find_match() -> Optional[bytes]:
        for ch, data in client.custom_payloads[start_idx:]:
            if ch == channel:
                return data
        return None

    label = desc or f"{client.name} receives custom payload on {channel!r}"
    client.pump_until(lambda: find_match() is not None, label, timeout=timeout)
    found = find_match()
    assert found is not None
    return found


class SecretScrubber:
    """Removes ephemeral secrets from diagnostics raised or printed by this harness."""

    def __init__(self) -> None:
        self._secrets: list[str] = []

    def add(self, value: Optional[str]) -> None:
        if value and value not in self._secrets:
            self._secrets.append(value)
            self._secrets.sort(key=len, reverse=True)

    def scrub(self, text: str) -> str:
        out = text
        for value in self._secrets:
            if value and value in out:
                out = out.replace(value, "<redacted>")
        return out


def scrub_secrets(
    text: str, scrubber: Optional[SecretScrubber] = None
) -> str:
    return scrubber.scrub(text) if scrubber is not None else text


def _toml_quote(value: str) -> str:
    return json.dumps(value, ensure_ascii=False)


def parse_validated_eula_bytes(raw: bytes) -> tuple[bool, str]:
    """Accepts only a UTF-8 eula.txt satisfying both backend and proxy gates."""
    if not raw:
        return False, "EULA file is empty"
    if len(raw) > MAX_EULA_BYTES:
        return False, f"EULA file exceeds {MAX_EULA_BYTES} bytes"
    if b"\x00" in raw:
        return False, "EULA file contains NUL bytes"
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        return False, "EULA file is not valid UTF-8"

    seen_key = False
    last_accepted = False
    proxy_accepted = False
    for line in text.splitlines():
        trimmed = line.strip()
        if not trimmed or trimmed.startswith("#") or trimmed.startswith("!"):
            continue
        if "=" not in trimmed:
            continue
        key, value = trimmed.split("=", 1)
        if key.strip().lower() != "eula":
            continue
        seen_key = True
        accepted = value.strip().lower() == "true"
        last_accepted = accepted
        if accepted and trimmed.startswith("eula="):
            proxy_accepted = True
    if not seen_key:
        return False, "EULA file contains no eula=... entry"
    if not last_accepted:
        return False, "EULA file does not end with accepted eula=true"
    if not proxy_accepted:
        return False, "EULA file must contain lowercase eula=true for proxy compatibility"
    return True, "accepted"


def load_validated_eula_file(path: Optional[str]) -> tuple[bytes, str]:
    """Loads one preexisting accepted regular non-symlink eula.txt without writing it."""
    if path is None or not str(path).strip():
        raise E2EError(
            "live tests require --eula-file PATH pointing to a preexisting accepted "
            "regular eula.txt (use --self-test for offline checks)"
        )
    abs_path = os.path.abspath(path)
    try:
        st = os.lstat(abs_path)
    except OSError as exc:
        raise E2EError(
            f"--eula-file not found or inaccessible: {abs_path} ({exc.strerror or exc})"
        ) from None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise E2EError(
            f"--eula-file must be a preexisting regular non-symlink file: {abs_path}"
        )
    if st.st_size <= 0 or st.st_size > MAX_EULA_BYTES:
        raise E2EError(
            f"--eula-file size out of range (1..{MAX_EULA_BYTES} bytes): {abs_path}"
        )
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(abs_path, flags)
    except OSError as exc:
        raise E2EError(
            f"cannot read --eula-file {abs_path}: {exc.strerror or exc}"
        ) from None
    try:
        with os.fdopen(fd, "rb") as fh:
            raw = fh.read(MAX_EULA_BYTES + 1)
    except OSError as exc:
        raise E2EError(
            f"cannot read --eula-file {abs_path}: {exc.strerror or exc}"
        ) from None
    if len(raw) > MAX_EULA_BYTES:
        raise E2EError(f"--eula-file exceeds {MAX_EULA_BYTES} bytes: {abs_path}")
    ok, reason = parse_validated_eula_bytes(raw)
    if not ok:
        raise E2EError(f"--eula-file rejected: {reason}: {abs_path}")
    return raw, hashlib.sha256(raw).hexdigest()


def install_eula_copy(work_dir: str, eula_bytes: bytes) -> str:
    """Copies the one validated EULA into one private temporary work directory."""
    if not eula_bytes:
        raise E2EError("refusing to install an empty EULA copy")
    os.makedirs(work_dir, mode=0o700, exist_ok=True)
    dest = os.path.join(work_dir, "eula.txt")
    if os.path.lexists(dest):
        try:
            st = os.lstat(dest)
        except OSError as exc:
            raise E2EError(
                f"cannot inspect temporary EULA copy {dest}: {exc.strerror or exc}"
            ) from None
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
            raise E2EError(f"refusing non-regular temporary EULA path: {dest}")
        try:
            with open(dest, "rb") as fh:
                existing = fh.read(MAX_EULA_BYTES + 1)
        except OSError as exc:
            raise E2EError(
                f"cannot read temporary EULA copy {dest}: {exc.strerror or exc}"
            ) from None
        if existing != eula_bytes:
            raise E2EError(
                f"existing temporary EULA copy does not match validated source: {dest}"
            )
        try:
            os.chmod(dest, 0o600)
        except OSError as exc:
            raise E2EError(
                f"cannot secure temporary EULA copy {dest}: {exc.strerror or exc}"
            ) from None
        return dest
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(dest, flags, 0o600)
    except OSError as exc:
        raise E2EError(
            f"cannot install temporary EULA copy {dest}: {exc.strerror or exc}"
        ) from None
    try:
        os.fchmod(fd, 0o600)
        fh = os.fdopen(fd, "wb")
        fd = -1
        with fh:
            fh.write(eula_bytes)
    except OSError as exc:
        if fd >= 0:
            try:
                os.close(fd)
            except OSError:
                pass
        raise E2EError(
            f"cannot write temporary EULA copy {dest}: {exc.strerror or exc}"
        ) from None
    return dest


def write_private_file(path: str, content: str | bytes) -> None:
    """Writes/truncates an owned private config in place with mode 0600."""
    if os.path.lexists(path):
        try:
            st = os.lstat(path)
        except OSError as exc:
            raise E2EError(
                f"cannot inspect private file {path}: {exc.strerror or exc}"
            ) from None
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
            raise E2EError(f"refusing non-regular private file path: {path}")
    data = content.encode("utf-8") if isinstance(content, str) else content
    flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(path, flags, 0o600)
    except OSError as exc:
        raise E2EError(
            f"cannot open private file {path}: {exc.strerror or exc}"
        ) from None
    try:
        os.fchmod(fd, 0o600)
        fh = os.fdopen(fd, "wb")
        fd = -1
        with fh:
            fh.write(data)
    except OSError as exc:
        if fd >= 0:
            try:
                os.close(fd)
            except OSError:
                pass
        raise E2EError(
            f"cannot write private file {path}: {exc.strerror or exc}"
        ) from None


def write_new_private_file(path: str, content: str | bytes) -> None:
    """Creates a new 0600 file exclusively, refusing existing paths or symlinks."""
    data = content.encode("utf-8") if isinstance(content, str) else content
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(path, flags, 0o600)
    except OSError as exc:
        raise E2EError(
            f"cannot create private file {path}: {exc.strerror or exc}"
        ) from None
    try:
        os.fchmod(fd, 0o600)
        fh = os.fdopen(fd, "wb")
        fd = -1
        with fh:
            fh.write(data)
    except OSError as exc:
        if fd >= 0:
            try:
                os.close(fd)
            except OSError:
                pass
        raise E2EError(
            f"cannot write private file {path}: {exc.strerror or exc}"
        ) from None


def render_server_toml_s11(
    *,
    rcon_password: str,
    forwarding: str = "none",
    velocity_secret_file: Optional[str] = None,
    bind_port: int = 0,
    rcon_port: int = 0,
    view_distance: int = 2,
    compression: int = 256,
    max_players: int = 20,
) -> str:
    """Renders a private server.toml using Java-core keys and no secret argv."""
    if not rcon_password or "\n" in rcon_password or "\r" in rcon_password:
        raise E2EError("RCON password must be a non-empty single-line value")
    lines = [
        'bind = "127.0.0.1"',
        f"port = {int(bind_port)}",
        'motd = "XBeichen Stage 11"',
        f"max_players = {int(max_players)}",
        f"view_distance = {int(view_distance)}",
        f"compression_threshold = {int(compression)}",
        'difficulty = "normal"',
        'gamemode = "survival"',
        "pvp = true",
        "online_mode = false",
        "spawn_protection = 0",
        "white_list = false",
    ]
    if forwarding == "modern":
        if not velocity_secret_file:
            raise E2EError("modern forwarding requires a private forwarding secret file")
        lines.append(
            "forwarding = { velocity_secret_file = "
            f"{_toml_quote(velocity_secret_file)}, trusted_proxies = [\"127.0.0.1\"] }}"
        )
    elif forwarding == "none":
        lines.append('forwarding = "none"')
    else:
        raise E2EError(f"unsupported forwarding mode: {forwarding!r}")
    lines.extend(
        [
            "",
            "[rcon]",
            "enabled = true",
            f"port = {int(rcon_port)}",
            'bind = "127.0.0.1"',
            f"password = {_toml_quote(rcon_password)}",
            "",
        ]
    )
    return "\n".join(lines)


def render_proxy_toml_s11(
    proxy_port: int,
    backend_port: int,
    secret_file: str,
    *,
    proxy_role: str = "bundled",
) -> str:
    """Renders Java-only TOML for Blood; optional legacy Rust mode stays explicit."""
    if not secret_file:
        raise E2EError("proxy modern forwarding requires a private secret file path")
    protocol = int(getattr(s2, "PROTOCOL_VERSION", 778))
    lines = [
        f'bind = "127.0.0.1:{int(proxy_port)}"',
        'motd = "XBeichen Stage 11 Proxy"',
        "show-max-players = 10",
        "online-mode = false",
        "force-key-authentication = false",
        'player-info-forwarding-mode = "modern"',
        f"forwarding-secret-file = {_toml_quote(secret_file)}",
        "",
        "[servers]",
        f'xbeichen = "127.0.0.1:{int(backend_port)}"',
        'try = ["xbeichen"]',
        "",
        "[advanced]",
        "compression-threshold = 256",
        "login-ratelimit = 0",
        "connection-timeout = 5000",
        "read-timeout = 15000",
        "",
        "[via]",
        "enabled = true",
        f"min-protocol = {protocol}",
        f"max-protocol = {protocol + 1}",
        f"default-backend-protocol = {protocol}",
        "",
        "[via.backend-protocols]",
        f"xbeichen = {protocol}",
        "",
        "[auth]",
        'mode = "disabled"',
        "",
        "[bans]",
        "enabled = false",
        "",
        "[skins]",
        "enabled = false",
        "",
        "[luckperms]",
        "enabled = false",
        "",
        "[antibot]",
        "enabled = false",
        "",
        "[limbo]",
        "enabled = false",
        "",
        "[telemetry]",
        "tcp-info-enabled = false",
        "",
    ]
    if proxy_role == "external-rust":
        lines.extend(["[geyser]", "enabled = false", ""])
    return "\n".join(lines)


def clean_child_env(
    base_env: Optional[dict[str, str]] = None,
    *,
    proxy_vanilla_data: Optional[str] = None,
) -> dict[str, str]:
    """Sanitizes child env: no implied EULA consent, update traffic, or gate drift."""
    env = dict(os.environ if base_env is None else base_env)
    for key in list(env.keys()):
        if key.startswith("BEICHEN_"):
            env.pop(key, None)
    env["BEICHEN_DISABLE_UPDATE_CHECK"] = "1"
    if proxy_vanilla_data:
        env["BEICHEN_DATA_DIR"] = proxy_vanilla_data
    return env


def build_xbeichen_s11_cmd(
    binary: str,
    work_dir: str,
    plugin_dir: str,
    port: int = 0,
    vanilla_data: Optional[str] = None,
    view_distance: int = 2,
    compression: int = 256,
    max_players: int = 20,
    http_test_loopback_port: Optional[int] = None,
) -> list[str]:
    """Builds non-secret backend argv; RCON and forwarding live in private TOML."""
    cmd = [
        binary,
        "--bind",
        "127.0.0.1",
        "--port",
        str(port),
        "--work-dir",
        work_dir,
        "--plugin-dir",
        plugin_dir,
        "--view-distance",
        str(view_distance),
        "--compression",
        str(compression),
        "--max-players",
        str(max_players),
    ]
    if vanilla_data:
        cmd.extend(["--vanilla-data", vanilla_data])
    if http_test_loopback_port is not None:
        cmd.extend(["--http-test-loopback", str(http_test_loopback_port)])
    return cmd


def build_proxy_s11_cmd(proxy_bin: str, config_file: str) -> list[str]:
    """Builds proxy argv without Rust-only flags, data-dir assumptions, or consent flags."""
    return [proxy_bin, "--config", config_file]


def resolve_proxy_role(
    role: str,
    proxy_bin: Optional[str],
    server_bin: Optional[str] = None,
) -> str:
    if role not in PROXY_ROLES:
        raise E2EError(
            f"invalid --proxy-role {role!r}; expected one of {', '.join(PROXY_ROLES)}"
        )
    if role != "auto":
        return role
    if not proxy_bin:
        return "independent"
    name = os.path.basename(proxy_bin).lower()
    if name in LEGACY_RUST_PROXY_BASENAMES:
        return "external-rust"
    if name == BUNDLED_PROXY_BASENAME:
        if server_bin is not None:
            same_parent = os.path.realpath(
                os.path.dirname(os.path.abspath(proxy_bin))
            ) == os.path.realpath(os.path.dirname(os.path.abspath(server_bin)))
            return "bundled" if same_parent else "independent"
        return "bundled"
    return "independent"


def validate_proxy_selection(
    server_bin: str,
    proxy_bin: str,
    resolved_role: str,
) -> None:
    if resolved_role not in PROXY_ROLES or resolved_role == "auto":
        raise E2EError(f"invalid resolved proxy role: {resolved_role!r}")
    if not os.path.isfile(proxy_bin):
        raise E2EError(f"proxy binary not found: {proxy_bin}")
    if resolved_role == "bundled":
        if os.path.basename(proxy_bin) != BUNDLED_PROXY_BASENAME:
            raise E2EError(
                f"bundled proxy must be named {BUNDLED_PROXY_BASENAME}: {proxy_bin}"
            )
        if os.path.realpath(os.path.dirname(os.path.abspath(proxy_bin))) != os.path.realpath(
            os.path.dirname(os.path.abspath(server_bin))
        ):
            raise E2EError(
                "bundled proxy must live beside xbeichen in the same canonical directory"
            )


class LoopbackSink:
    """Ephemeral 127.0.0.1 TCP sink that absorbs loopback HTTP redirects safely."""

    def __init__(self) -> None:
        self._sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._sock.bind(("127.0.0.1", 0))
        self._sock.listen(8)
        self._sock.settimeout(0.1)
        self.port = int(self._sock.getsockname()[1])
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def _run(self) -> None:
        while not self._stop.is_set():
            try:
                conn, _ = self._sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            try:
                conn.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                conn.close()
            except OSError:
                pass

    def close(self) -> None:
        self._stop.set()
        try:
            self._sock.close()
        except OSError:
            pass
        self._thread.join(timeout=2.0)

    def __enter__(self) -> "LoopbackSink":
        return self

    def __exit__(self, *exc: Any) -> bool:
        self.close()
        return False


def start_xbeichen_s11(
    binary: str,
    work_dir: str,
    plugin_dir: str,
    *,
    eula_bytes: bytes,
    rcon_password: Optional[str] = None,
    forwarding: str = "none",
    velocity_secret_file: Optional[str] = None,
    vanilla_data: Optional[str] = None,
    port: int = 0,
    view_distance: int = 2,
    compression: int = 256,
    max_players: int = 20,
    http_test_loopback_port: Optional[int] = None,
    scrubber: Optional[SecretScrubber] = None,
) -> tuple[s2.ManagedProcess, int, int, str]:
    """Starts xbeichen using validated EULA copy, private TOML secrets, and loopback only."""
    if not eula_bytes:
        raise E2EError("refusing to start backend without a validated preexisting eula.txt")
    binary = os.path.abspath(binary)
    work_dir = os.path.abspath(work_dir)
    plugin_dir = os.path.abspath(plugin_dir)
    if vanilla_data:
        vanilla_data = os.path.abspath(vanilla_data)
    install_eula_copy(work_dir, eula_bytes)
    if rcon_password is None:
        rcon_password = secrets.token_hex(24)
    if not rcon_password:
        raise E2EError("RCON password must not be empty")
    if scrubber is not None:
        scrubber.add(rcon_password)
    if forwarding == "modern":
        if not velocity_secret_file or not os.path.isfile(velocity_secret_file):
            raise E2EError("modern forwarding requires an existing private secret file")
        st = os.stat(velocity_secret_file)
        if stat.S_IMODE(st.st_mode) & 0o077:
            raise E2EError("forwarding secret file permissions must be private (0600)")
    server_toml = os.path.join(work_dir, "server.toml")
    write_private_file(
        server_toml,
        render_server_toml_s11(
            rcon_password=rcon_password,
            forwarding=forwarding,
            velocity_secret_file=velocity_secret_file,
            bind_port=port,
            rcon_port=0,
            view_distance=view_distance,
            compression=compression,
            max_players=max_players,
        ),
    )
    cmd = build_xbeichen_s11_cmd(
        binary,
        work_dir,
        plugin_dir,
        port=port,
        vanilla_data=vanilla_data,
        view_distance=view_distance,
        compression=compression,
        max_players=max_players,
        http_test_loopback_port=http_test_loopback_port,
    )
    mp = s2.ManagedProcess(
        cmd,
        cwd=work_dir,
        env=clean_child_env(),
        ready_regex=S11_SERVER_READY_RE,
        label="xbeichen",
    )
    try:
        m = mp.wait_ready(timeout=25.0)
    except s2.E2EError as exc:
        mp.stop()
        raise E2EError(scrub_secrets(str(exc), scrubber)) from None
    return mp, int(m.group(1)), int(m.group(2)), m.group(4)


def assert_all_plugins_loaded(
    xplugins_out: str,
    expected: tuple[str, ...] = MIT_PLUGINS,
    expected_reloads: Optional[dict[str, int]] = None,
) -> None:
    """Verifies every expected plugin appears as tier=B in RCON `xplugins` output."""
    missing: list[str] = []
    bad_reload: list[str] = []
    for name in expected:
        needle = f"{name} (tier=B"
        if needle not in xplugins_out:
            missing.append(name)
            continue
        if expected_reloads and name in expected_reloads:
            want = expected_reloads[name]
            marker = f"{name} (tier=B, reloads={want},"
            if marker not in xplugins_out:
                bad_reload.append(f"{name}:expected reloads={want}")
    if missing:
        raise E2EError(
            f"xplugins missing {len(missing)} plugin(s): {missing}\nactual output: {xplugins_out!r}"
        )
    if bad_reload:
        raise E2EError(
            f"xplugins reload count mismatch: {bad_reload}\nactual output: {xplugins_out!r}"
        )


def format_size_table(plugin_sizes: list[tuple[str, str, int]]) -> str:
    """Formats a readable `.so` binary size report table with per-plugin and total KiB/MiB."""
    total_bytes = sum(sz for _, _, sz in plugin_sizes)
    lines = [
        f"=== Stage 11 MIT Plugin .so Size Report ({len(plugin_sizes)} plugins) ===",
        f"  {'Plugin':<20} {'Bytes':>10} {'KiB':>10} {'MiB':>8}  Path",
        f"  {'-' * 20} {'-' * 10} {'-' * 10} {'-' * 8}  {'-' * 36}",
    ]
    for name, path, size_bytes in plugin_sizes:
        kib = size_bytes / 1024.0
        mib = size_bytes / (1024.0 * 1024.0)
        lines.append(f"  {name:<20} {size_bytes:>10,d} {kib:>10.1f} {mib:>8.2f}  {path}")
    total_kib = total_bytes / 1024.0
    total_mib = total_bytes / (1024.0 * 1024.0)
    lines.append(f"  {'-' * 20} {'-' * 10} {'-' * 10} {'-' * 8}")
    lines.append(f"  {'TOTAL':<20} {total_bytes:>10,d} {total_kib:>10.1f} {total_mib:>8.2f}")
    return "\n".join(lines)


def collect_plugin_sizes(plugins_dir: str, plugins: tuple[str, ...] = MIT_PLUGINS) -> list[tuple[str, str, int]]:
    sizes: list[tuple[str, str, int]] = []
    for name in plugins:
        so_path = os.path.join(plugins_dir, f"{name}.so")
        if not os.path.isfile(so_path):
            raise E2EError(f"missing built plugin .so: {so_path}")
        sizes.append((name, so_path, os.path.getsize(so_path)))
    return sizes


def parse_xplugin_event_suggestions(reply: str) -> list[str]:
    """Parses `event=tab_complete suggestions=a,b,c` into a list of non-empty strings."""
    marker = "suggestions="
    idx = reply.find(marker)
    if idx < 0:
        raise E2EError(f"unexpected tab_complete reply format: {reply!r}")
    tail = reply[idx + len(marker) :].strip()
    if not tail:
        return []
    return [tok.strip() for tok in tail.split(",") if tok.strip()]


# ---------------------------------------------------------------------------
# Suite 1 — Build Host (`--export-rt`) & ALL 14 MIT `.so` Plugins
# ---------------------------------------------------------------------------


def suite_1_build_all(build_dir: str) -> tuple[str, str, list[tuple[str, str, int]]]:
    os.makedirs(build_dir, exist_ok=True)
    plugins_dir = os.path.join(build_dir, "plugins")
    os.makedirs(plugins_dir, exist_ok=True)
    server_bin = os.path.join(build_dir, "xbeichen")

    # 1a. Host binary with --export-rt
    s2.build_xbeichen(server_bin)

    # 1b. Build all 14 MIT plugins as release dylibs
    plugin_sizes: list[tuple[str, str, int]] = []
    for idx, name in enumerate(MIT_PLUGINS, start=1):
        src_main = os.path.join(REPO_ROOT, "plugins", name, "main.blood")
        if not os.path.isfile(src_main):
            raise E2EError(f"missing plugin source: {src_main}")
        so_path = os.path.join(plugins_dir, f"{name}.so")
        print(f"[build] ({idx:2d}/{len(MIT_PLUGINS)}) building {name} -> {so_path}")
        cmd = [
            "blood",
            "build",
            "--release",
            "--emit",
            "dylib",
            "--state-type",
            "xb_api.HotPluginContext",
            f"{name}.on_event",
            "-o",
            so_path,
        ]
        res = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
        if res.returncode != 0:
            raise E2EError(
                f"blood build {name} failed (rc={res.returncode}):\n{res.stdout}\n{res.stderr}"
            )
        check_dylib_exports(so_path, ("xb_plugin_on_event",))
        plugin_sizes.append((name, so_path, os.path.getsize(so_path)))

    print(format_size_table(plugin_sizes))
    total_mib = sum(sz for _, _, sz in plugin_sizes) / (1024.0 * 1024.0)
    print(
        f"PASS [Suite 1] Built --export-rt xbeichen + {len(MIT_PLUGINS)} MIT .so plugins "
        f"(total={total_mib:.2f} MiB)"
    )
    return server_bin, plugins_dir, plugin_sizes


# ---------------------------------------------------------------------------
# Suite 2 — Live 14-Plugin Simultaneous Load & Full Functional Matrix
# ---------------------------------------------------------------------------


def _run_cmd_and_expect(
    client: Stage11Client,
    cmd: str,
    needle: str,
    timeout: float = 6.0,
    case_insensitive: bool = False,
    desc: Optional[str] = None,
) -> str:
    idx = len(client.play.system_chats)
    send_command(client, cmd)
    return wait_chat_substr(
        client,
        needle,
        start_idx=idx,
        timeout=timeout,
        case_insensitive=case_insensitive,
        desc=desc or f"{client.name} runs {cmd!r} and receives {needle!r}",
    )


def suite_2_live_14_plugin_matrix(
    server_bin: str,
    plugins_dir: str,
    vanilla_data: Optional[str],
    eula_bytes: bytes,
    *,
    scrubber: Optional[SecretScrubber] = None,
) -> None:
    if not eula_bytes:
        raise E2EError("live suite requires a validated preexisting eula.txt")
    rcon_password = secrets.token_hex(24)
    if scrubber is not None:
        scrubber.add(rcon_password)
    with tempfile.TemporaryDirectory(prefix="xb_s11_live_") as work_dir:
        http_sink = LoopbackSink()
        try:
            mp, port, rcon_port, _ = start_xbeichen_s11(
                server_bin,
                work_dir,
                plugins_dir,
                eula_bytes=eula_bytes,
                rcon_password=rcon_password,
                forwarding="none",
                vanilla_data=vanilla_data,
                view_distance=2,
                compression=256,
                http_test_loopback_port=http_sink.port,
                scrubber=scrubber,
            )
        except Exception:
            http_sink.close()
            raise
        alice: Optional[Stage11Client] = None
        bob: Optional[Stage11Client] = None
        rcon: Optional[s2.RconClient] = None
        mp2: Optional[s2.ManagedProcess] = None
        alice2: Optional[Stage11Client] = None
        rcon2: Optional[s2.RconClient] = None
        try:
            # --- Connect Alice & Bob ---
            alice = Stage11Client("127.0.0.1", port, "Alice")
            alice.complete_login(forwarding_secret=None)
            alice.complete_configuration(echo_known_packs=True)
            alice.wait_play_ready(expected_chunks=25)

            bob = Stage11Client("127.0.0.1", port, "Bob")
            bob.complete_login(forwarding_secret=None)
            bob.complete_configuration(echo_known_packs=True)
            bob.wait_play_ready(expected_chunks=25)

            # --- RCON auth & verify ALL 14 plugins loaded simultaneously ---
            rcon = s2.RconClient("127.0.0.1", rcon_port)
            req_id, resp_id = rcon.auth(rcon_password)
            if resp_id != req_id:
                raise E2EError(f"RCON auth failed: resp_id={resp_id}, expected {req_id}")

            xplugins_out = assert_rcon_ok_exec(rcon, "xplugins")
            assert_all_plugins_loaded(
                xplugins_out,
                MIT_PLUGINS,
                expected_reloads={p: 0 for p in MIT_PLUGINS},
            )
            print(f"  [ok] xplugins confirmed all {len(MIT_PLUGINS)} MIT plugins loaded (tier=B, reloads=0)")

            # Grant Alice operator status; keep Bob non-op to exercise xb_cmdhide.
            op_out = assert_rcon_ok_exec(rcon, "op Alice")
            if "Alice" not in op_out:
                raise E2EError(f"unexpected op Alice output: {op_out!r}")

            # 1. xb_perms
            _run_cmd_and_expect(alice, "/lp group builder create", "Created group 'builder'")
            _run_cmd_and_expect(
                alice,
                "/lp group builder permission set worldedit.set true",
                "Set group 'builder' permission 'worldedit.set' = true",
            )
            _run_cmd_and_expect(
                alice,
                "/lp user Alice parent set builder",
                "primary group to 'builder'",
            )
            _run_cmd_and_expect(
                alice,
                "/lp group builder meta setprefix &a[Builder] ",
                "prefix to '&a[Builder]'",
            )
            perm_out = assert_rcon_ok_exec(rcon, "xperm Alice worldedit.set")
            if "allowed=true" not in perm_out or "source=plugin" not in perm_out:
                raise E2EError(f"xb_perms check failed: {perm_out!r}")
            print(f"  [ok] 1/{len(MIT_PLUGINS)} xb_perms: group/perm/parent/prefix + xperm allowed=true source=plugin")

            # 2 & 3. xb_chatcolor + xb_chat
            _run_cmd_and_expect(alice, "/cc aqua", "aqua", case_insensitive=True)
            bob_idx = len(bob.play.system_chats)
            alice.send_chat("s11_chat_ok")
            formatted_chat = wait_chat_substr(
                bob,
                "s11_chat_ok",
                start_idx=bob_idx,
                timeout=6.0,
                desc="Bob receives Alice's formatted chat",
            )
            if "[Builder]" not in formatted_chat or "§b" not in formatted_chat:
                raise E2EError(
                    f"xb_chat + xb_chatcolor formatting mismatch: {formatted_chat!r}"
                )
            print(f"  [ok] 2-3/{len(MIT_PLUGINS)} xb_chatcolor + xb_chat: {formatted_chat!r}")

            # 4. xb_anvilcolors
            anvil_out = assert_rcon_ok_exec(
                rcon, "xplugin_event anvil_rename Alice &c&lExcalibur"
            )
            if "§c§lExcalibur" not in anvil_out:
                raise E2EError(f"xb_anvilcolors translation failed: {anvil_out!r}")
            print(f"  [ok] 4/{len(MIT_PLUGINS)} xb_anvilcolors: {anvil_out}")

            # 5. xb_cmdhide (non-op Bob)
            _run_cmd_and_expect(bob, "/pl", "Plugins (0):")
            _run_cmd_and_expect(
                alice,
                "/cmdhide plmessage Hidden S11",
                "Hidden S11",
            )
            _run_cmd_and_expect(bob, "/pl", "Hidden S11")
            _run_cmd_and_expect(bob, "/vanish", "Unknown or incomplete command")
            tab_bob = assert_rcon_ok_exec(rcon, "xplugin_event tab_complete Bob /v")
            bob_suggs = parse_xplugin_event_suggestions(tab_bob)
            if any("vanish" in s.lower() for s in bob_suggs):
                raise E2EError(
                    f"xb_cmdhide/vanish leaked staff command in Bob tab_complete: {bob_suggs!r}"
                )
            tab_alice = assert_rcon_ok_exec(rcon, "xplugin_event tab_complete Alice /v")
            alice_suggs = parse_xplugin_event_suggestions(tab_alice)
            if not any(s.lower() == "/vanish" for s in alice_suggs):
                raise E2EError(
                    f"expected /vanish in op Alice tab_complete suggestions: {alice_suggs!r}"
                )
            print(f"  [ok] 5/{len(MIT_PLUGINS)} xb_cmdhide: custom /pl + blocked cmd + tab_complete filtered (bob={bob_suggs}, alice_count={len(alice_suggs)})")

            # 6. xb_startcommands
            _run_cmd_and_expect(
                alice,
                "/ajstartcommands addstart say s11_start_ok",
                "Added start rule",
            )
            bob_idx = len(bob.play.system_chats)
            _run_cmd_and_expect(
                alice,
                "/ajstartcommands runstart",
                "Dispatched 1 start command",
            )
            wait_chat_substr(
                bob,
                "s11_start_ok",
                start_idx=bob_idx,
                timeout=6.0,
                desc="Bob receives s11_start_ok broadcast from xb_startcommands",
            )
            print(f"  [ok] 6/{len(MIT_PLUGINS)} xb_startcommands: addstart + runstart executed 'say s11_start_ok'")

            # 7. xb_sit
            _run_cmd_and_expect(alice, "/sit", "Pose set to sit")
            _run_cmd_and_expect(alice, "/sit", "You stood up")
            print(f"  [ok] 7/{len(MIT_PLUGINS)} xb_sit: /sit mounted & dismounted cleanly")

            # 8. xb_vanish
            _run_cmd_and_expect(alice, "/vanish on", "You are now vanished")
            _run_cmd_and_expect(alice, "/vanish-list", "Alice")
            _run_cmd_and_expect(alice, "/vanish off", "You are no longer vanished")
            print(f"  [ok] 8/{len(MIT_PLUGINS)} xb_vanish: /vanish on -> /vanish-list -> /vanish off")

            # 9. xb_feather (real binary CustomPayload over MC 26.4 wire + RCON plugin_msg + /feather status)
            hello_bytes = encode_feather_client_hello(
                FEATHER_PLATFORM_FABRIC, ["sodium", "lithium"]
            )
            cp_idx = len(alice.custom_payloads)
            alice.send_custom_payload(FEATHER_CHANNEL, hello_bytes)
            reply_bytes = wait_custom_payload(
                alice,
                FEATHER_CHANNEL,
                start_idx=cp_idx,
                timeout=6.0,
                desc="Alice receives Feather S2CHandshake over MC 26.4 CustomPayload",
            )
            msg_id, proto_ver = decode_feather_server_hello(reply_bytes)
            if msg_id != FEATHER_S2C_HANDSHAKE or proto_ver != FEATHER_PROTOCOL_VERSION:
                raise E2EError(
                    f"unexpected Feather ServerHello: msg_id={msg_id}, proto={proto_ver}"
                )
            pmsg_out = assert_rcon_ok_exec(
                rcon, f"xplugin_event plugin_msg Alice {FEATHER_CHANNEL} {hello_bytes.hex()}"
            )
            if f"channel={FEATHER_CHANNEL}" not in pmsg_out:
                raise E2EError(f"unexpected xplugin_event plugin_msg reply: {pmsg_out!r}")
            feather_status = _run_cmd_and_expect(alice, "/feather status", "proto=v6")
            if "active=1" not in feather_status:
                raise E2EError(f"expected active=1 in /feather status, got: {feather_status!r}")
            print(f"  [ok] 9/{len(MIT_PLUGINS)} xb_feather: wire ClientHello->ServerHello(v{proto_ver}) + {feather_status}")

            # 10. xb_voice
            _run_cmd_and_expect(alice, "/voicechat status", "[VoiceChat")
            _run_cmd_and_expect(
                alice,
                "/voicechat create Alpha normal",
                "Created group 'Alpha'",
            )
            _run_cmd_and_expect(alice, "/voicechat list", "Alpha")
            print(f"  [ok] 10/{len(MIT_PLUGINS)} xb_voice: status + create Alpha normal + list")

            # 11. xb_invwatch
            _run_cmd_and_expect(
                alice,
                "/invgive Bob minecraft:diamond 5",
                "Gave 5 x minecraft:diamond",
            )
            _run_cmd_and_expect(
                alice,
                "/invsee Bob",
                "minecraft:diamond x5",
            )
            print(f"  [ok] 11/{len(MIT_PLUGINS)} xb_invwatch: /invgive Bob + /invsee Bob verified")

            # 12. xb_invrollback
            _run_cmd_and_expect(
                alice,
                "/ir forcebackup Alice",
                "Created force backup",
            )
            _run_cmd_and_expect(
                alice,
                "/ir list Alice force",
                "Backups for",
            )
            _run_cmd_and_expect(
                alice,
                "/ir restore Alice force",
                "Restored backup",
            )
            print(f"  [ok] 12/{len(MIT_PLUGINS)} xb_invrollback: forcebackup -> list -> restore")

            # 13. xb_blocklog
            blk_ev_out = assert_rcon_ok_exec(
                rcon, "xplugin_event block_break Alice 2 -60 2 1"
            )
            if "event=block_break decision=allow" not in blk_ev_out:
                raise E2EError(f"unexpected block_break event output: {blk_ev_out!r}")
            lookup_out = _run_cmd_and_expect(
                alice,
                "/co lookup u:Alice r:10 a:-block",
                "1 match(es)",
            )
            if "break" not in lookup_out or "@(2,-60,2)" not in lookup_out:
                raise E2EError(f"unexpected xb_blocklog lookup output: {lookup_out!r}")
            _run_cmd_and_expect(
                alice,
                "/co rollback u:Alice r:10",
                "Rollback complete: reverted 1 block change(s)",
            )
            print(f"  [ok] 13/{len(MIT_PLUGINS)} xb_blocklog: block_break -> /co lookup -> /co rollback")

            # 14. xb_builder
            _run_cmd_and_expect(alice, "//pos1 5,-60,5", "(5, -60, 5)")
            _run_cmd_and_expect(alice, "//pos2 6,-60,6", "(6, -60, 6)")
            _run_cmd_and_expect(alice, "//set stone", "Set 4 blocks")
            gb_set = assert_rcon_ok_exec(rcon, "xgetblock 5 -60 5")
            if "state=1" not in gb_set and "=1" not in gb_set and " 1" not in gb_set:
                raise E2EError(f"expected stone state 1 after //set stone, got: {gb_set!r}")
            _run_cmd_and_expect(alice, "//undo", "Undid 1 action(s) (4 blocks)")
            gb_undo = assert_rcon_ok_exec(rcon, "xgetblock 5 -60 5")
            if "state=0" not in gb_undo and "=0" not in gb_undo and " 0" not in gb_undo:
                raise E2EError(f"expected air state 0 after //undo, got: {gb_undo!r}")
            print(f"  [ok] 14/{len(MIT_PLUGINS)} xb_builder: pos1/pos2/set/undo (set={gb_set}, undo={gb_undo})")

            # 15. xb_basics
            _run_cmd_and_expect(alice, "/sethome base", "base")
            _run_cmd_and_expect(alice, "/homes", "base")
            _run_cmd_and_expect(alice, "/setwarp market", "market")
            _run_cmd_and_expect(alice, "/warps", "market")
            _run_cmd_and_expect(alice, "/eco give Alice 100", "$200.00")
            _run_cmd_and_expect(alice, "/pay Bob 25.50", "$25.50")
            _run_cmd_and_expect(alice, "/bal", "$174.50")
            _run_cmd_and_expect(alice, "/baltop", "Alice")
            _run_cmd_and_expect(alice, "/kit starter", "starter")
            print(f"  [ok] 15/{len(MIT_PLUGINS)} xb_basics: homes, warps, economy ($174.50), baltop, starter kit")

            # 16. xb_teams
            _run_cmd_and_expect(alice, "/cmdhide allow default team", "team")
            _run_cmd_and_expect(alice, "/team create Wolves", "Wolves")
            _run_cmd_and_expect(alice, "/team tag WLF", "WLF")
            _run_cmd_and_expect(alice, "/team invite Bob", "Bob")
            join_out = assert_rcon_ok_exec(rcon, "xplugin_cmd Bob /team join Wolves")
            if "Wolves" not in join_out:
                raise E2EError(f"xb_teams Bob join failed: {join_out!r}")
            ff_out = assert_rcon_ok_exec(rcon, "xplugin_event player_damage Bob Alice 4.0 player_attack")
            if "decision=cancel" not in ff_out or "friendly_fire" not in ff_out:
                raise E2EError(f"xb_teams friendly fire not cancelled: {ff_out!r}")
            _run_cmd_and_expect(alice, "/team info", "[WLF] Wolves")
            _run_cmd_and_expect(alice, "/team disband", "Wolves")
            print(f"  [ok] 16/{len(MIT_PLUGINS)} xb_teams: create/tag/invite/join + friendly_fire cancel + disband")

            # 17. xb_tab
            _run_cmd_and_expect(alice, "/tab debug Alice", "group=admin")
            _run_cmd_and_expect(alice, "/sb off", "disabled", case_insensitive=True)
            _run_cmd_and_expect(alice, "/sb on", "enabled", case_insensitive=True)
            hud_out = assert_rcon_ok_exec(rcon, "xhud")
            if "tabs=0" in hud_out:
                raise E2EError(f"xb_tab did not emit tab header/footer: {hud_out!r}")
            tab_raw = wait_raw_packet(
                alice,
                PLAY_CB_TAB_LIST,
                predicate=lambda raw: len(raw) > 0,
                start_idx=0,
                desc="Alice receives TabList (126) wire packet",
            )
            _tab_pkt = decode_tab_list(tab_raw)
            boss_raw = wait_raw_packet(
                alice,
                PLAY_CB_BOSS_EVENT,
                predicate=lambda raw: decode_boss_event(raw)["action"] == BOSS_ACTION_ADD,
                start_idx=0,
                desc="Alice receives BossEvent Add (10, action=0) wire packet",
            )
            _boss_pkt = decode_boss_event(boss_raw)
            obj_raw = wait_raw_packet(
                alice,
                PLAY_CB_SET_OBJECTIVE,
                predicate=lambda raw: decode_set_objective(raw)["method"] == 0,
                start_idx=0,
                desc="Alice receives SetObjective Add (109, method=0) wire packet",
            )
            _obj_pkt = decode_set_objective(obj_raw)
            disp_obj_raw = wait_raw_packet(
                alice,
                PLAY_CB_SET_DISPLAY_OBJECTIVE,
                predicate=lambda raw: (
                    (d := decode_set_display_objective(raw))["slot"] == 1
                    and d["objective_name"] == "xb_sb"
                ),
                start_idx=0,
                desc="Alice receives SetDisplayObjective (101, slot=1, xb_sb) wire packet",
            )
            _disp_obj_pkt = decode_set_display_objective(disp_obj_raw)
            score_raw = wait_raw_packet(
                alice,
                PLAY_CB_SET_SCORE,
                predicate=lambda raw: decode_set_score(raw)["objective_name"] == "xb_sb",
                start_idx=0,
                desc="Alice receives SetScore (113, obj=xb_sb) wire packet",
            )
            _score_pkt = decode_set_score(score_raw)
            team_raw = wait_raw_packet(
                alice,
                PLAY_CB_SET_PLAYER_TEAM,
                predicate=lambda raw: decode_set_player_team(raw)["method"] == 0,
                start_idx=0,
                desc="Alice receives SetPlayerTeam Add (112, method=0) wire packet",
            )
            _team_pkt = decode_set_player_team(team_raw)
            print(
                f"  [ok] 17/{len(MIT_PLUGINS)} xb_tab: debug + /sb toggle + wire HUD "
                f"(tab/boss/obj/display/score/team) + {hud_out}"
            )

            # 18. xb_worlds
            _run_cmd_and_expect(alice, "/mv create lobby void flat 42", "Created world 'lobby' (env=void gen=flat seed=42)")
            _run_cmd_and_expect(alice, "/mv gamerule doDaylightCycle false lobby", "Set gamerule doDaylightCycle=false in 'lobby'")
            _run_cmd_and_expect(alice, "/mv list", "lobby [void/flat,pvp]")
            worlds_out = assert_rcon_ok_exec(rcon, "xworlds")
            if "minecraft:lobby(name=lobby,env=normal,gen=flat," not in worlds_out:
                raise E2EError(f"xb_worlds host state missing configured lobby: {worlds_out!r}")
            daylight = assert_rcon_ok_exec(rcon, "execute in minecraft:lobby run gamerule advance_time")
            if not re.search(r"\badvance_time\b.*\bfalse\b", daylight):
                raise E2EError(f"xb_worlds lobby daylight override not applied: {daylight!r}")
            _run_cmd_and_expect(alice, "/mv unload lobby", "Unloaded world 'lobby'")
            if "minecraft:lobby(" in assert_rcon_ok_exec(rcon, "xworlds"):
                raise E2EError("xb_worlds host retained lobby after unload")
            print(f"  [ok] 18/{len(MIT_PLUGINS)} xb_worlds: create/gamerule/list/unload ({worlds_out})")

            # 19. xb_npcs
            npc_add_idx = len(alice.raw_packets.get(PLAY_CB_ADD_ENTITY, []))
            npc_data_idx = len(alice.raw_packets.get(PLAY_CB_SET_ENTITY_DATA, []))
            _run_cmd_and_expect(alice, "/npc create guide villager", "guide")
            npc_add_raw = wait_raw_packet(
                alice,
                PLAY_CB_ADD_ENTITY,
                predicate=lambda raw: s2.parse_add_entity(raw)["entity_type"] == ENTITY_TYPE_VILLAGER,
                start_idx=npc_add_idx,
                desc="Alice receives AddEntity (villager=145) for npc:guide",
            )
            npc_ent = s2.parse_add_entity(npc_add_raw)
            npc_eid = npc_ent["id"]
            npc_data_raw = wait_raw_packet(
                alice,
                PLAY_CB_SET_ENTITY_DATA,
                predicate=lambda raw: decode_set_entity_data(raw)["entity_id"] == npc_eid,
                start_idx=npc_data_idx,
                desc=f"Alice receives SetEntityData (102) for npc:guide eid={npc_eid}",
            )
            _npc_data = decode_set_entity_data(npc_data_raw)
            _run_cmd_and_expect(alice, "/npc action add guide [message] Hello {player}!", "[message]")
            _run_cmd_and_expect(alice, "/npc info guide", "minecraft:villager")
            disp_npc = assert_rcon_ok_exec(rcon, "xdisplays")
            if "npc:guide[" not in disp_npc:
                raise E2EError(f"xb_npcs display entity missing: {disp_npc!r}")
            alice_idx = len(alice.play.system_chats)
            npc_ev = assert_rcon_ok_exec(rcon, "xplugin_event entity_interact Alice npc:guide 0")
            if "decision=cancel" not in npc_ev:
                raise E2EError(f"xb_npcs entity_interact did not cancel: {npc_ev!r}")
            wait_chat_substr(
                alice,
                "Hello Alice!",
                start_idx=alice_idx,
                timeout=6.0,
                desc="Alice receives NPC click action message",
            )
            _run_cmd_and_expect(alice, "/npc remove guide", "guide")
            print(
                f"  [ok] 19/{len(MIT_PLUGINS)} xb_npcs: wire AddEntity(villager=145, eid={npc_eid})+"
                "SetEntityData + action/entity_interact/remove verified"
            )

            # 20. xb_menus
            open_idx = len(alice.raw_packets.get(PLAY_CB_OPEN_SCREEN, []))
            slot_idx = len(alice.raw_packets.get(PLAY_CB_CONTAINER_SET_SLOT, []))
            _run_cmd_and_expect(alice, "/gui", "main")
            open_raw = wait_raw_packet(
                alice,
                PLAY_CB_OPEN_SCREEN,
                start_idx=open_idx,
                desc="Alice receives OpenScreen (61) for /gui",
            )
            open_pkt = decode_open_screen(open_raw)
            menu_cid = open_pkt["container_id"]
            slot_raw = wait_raw_packet(
                alice,
                PLAY_CB_CONTAINER_SET_SLOT,
                predicate=lambda raw: (
                    (sl := decode_container_set_slot(raw))["container_id"] == menu_cid
                    and sl["added_components"] >= 1
                    and COMPONENT_CUSTOM_NAME in sl["components"]
                    and sl["custom_name_bytes_len"] > 0
                    and (sl["custom_name"] or "").strip() != ""
                ),
                start_idx=slot_idx,
                desc=f"Alice receives ContainerSetSlot (21) with custom_name(6) for cid={menu_cid}",
            )
            slot_pkt = decode_container_set_slot(slot_raw)
            st_menu = assert_rcon_ok_exec(rcon, "xplugin_state")
            if "open_menus=0" in st_menu:
                raise E2EError(f"xb_menus failed to open chest menu: {st_menu!r}")
            click_out = assert_rcon_ok_exec(rcon, "xplugin_event container_click Alice 0 15 0 0 main")
            if "decision=cancel" not in click_out:
                raise E2EError(f"xb_menus container_click did not cancel: {click_out!r}")
            close_out = assert_rcon_ok_exec(rcon, "xplugin_event container_close Alice 0 main")
            if "event=container_close" not in close_out:
                raise E2EError(f"xb_menus container_close failed: {close_out!r}")
            print(
                f"  [ok] 20/{len(MIT_PLUGINS)} xb_menus: wire OpenScreen(cid={menu_cid})+"
                f"ContainerSetSlot(custom_name={slot_pkt['custom_name']!r}) + click cancel + close verified"
            )

            # 21. xb_customcmd
            _run_cmd_and_expect(alice, "/customcmd add hi text Hello {player} from customcmd!", "hi")
            _run_cmd_and_expect(alice, "/hi", "Hello Alice from customcmd!")
            _run_cmd_and_expect(alice, "/menu", "menu", case_insensitive=True)
            assert_rcon_ok_exec(rcon, "xplugin_event container_close Alice 0 customcmd:menu")
            print(f"  [ok] 21/{len(MIT_PLUGINS)} xb_customcmd: /customcmd add + /hi alias + /menu chest GUI")

            # 22. xb_combattag
            _run_cmd_and_expect(alice, "/cmdhide allow default mv", "mv")
            _run_cmd_and_expect(alice, "/ct tag Bob 15", "Tagged Bob")
            _run_cmd_and_expect(alice, "/ct status Bob", "in combat")
            blocked_ct = assert_rcon_ok_exec(rcon, "xplugin_cmd Bob /mv list")
            if "handled=true" not in blocked_ct or "combat" not in blocked_ct.lower():
                raise E2EError(f"xb_combattag did not block /mv for tagged Bob: {blocked_ct!r}")
            _run_cmd_and_expect(alice, "/ct untag Bob", "Untagged Bob")
            print(f"  [ok] 22/{len(MIT_PLUGINS)} xb_combattag: /ct tag/status + blocked command + untag")

            # 23. xb_regions
            _run_cmd_and_expect(alice, "/rg pos1 100 -64 100", "Position 1")
            _run_cmd_and_expect(alice, "/rg pos2 110 80 110", "Position 2")
            _run_cmd_and_expect(alice, "/rg define arena", "arena")
            _run_cmd_and_expect(alice, "/rg flag arena block-break deny", "block-break")
            rg_blk = assert_rcon_ok_exec(rcon, "xplugin_event block_break Bob 105 -60 105 1")
            if "decision=cancel" not in rg_blk:
                raise E2EError(f"xb_regions failed to cancel Bob block_break in arena: {rg_blk!r}")
            _run_cmd_and_expect(alice, "/rg info arena", "arena")
            print(f"  [ok] 23/{len(MIT_PLUGINS)} xb_regions: pos1/pos2/define/flag + spatial block_break cancel")

            # 24. xb_claims
            _run_cmd_and_expect(alice, "/claim", "Claimed #1")
            _run_cmd_and_expect(alice, "/claimslist", "Alice: 1 claim")
            apos = alice.play.player_position or {"x": 0.0, "y": -60.0, "z": 0.0}
            cl_x, cl_z = int(apos["x"] // 1), int(apos["z"] // 1)
            cl_deny = assert_rcon_ok_exec(rcon, f"xplugin_event block_break Bob {cl_x} -60 {cl_z} 1")
            if "decision=cancel" not in cl_deny:
                raise E2EError(f"xb_claims failed to block Bob break inside Alice's claim: {cl_deny!r}")
            _run_cmd_and_expect(alice, "/trust Bob", "Bob")
            cl_allow = assert_rcon_ok_exec(rcon, f"xplugin_event block_break Bob {cl_x} -60 {cl_z} 1")
            if "decision=allow" not in cl_allow:
                raise E2EError(f"xb_claims failed to allow trusted Bob break: {cl_allow!r}")
            _run_cmd_and_expect(alice, "/unclaim", "claim", case_insensitive=True)
            print(f"  [ok] 24/{len(MIT_PLUGINS)} xb_claims: /claim + break deny + /trust Bob allow + /unclaim")

            # 25. xb_holograms
            holo_add_idx = len(alice.raw_packets.get(PLAY_CB_ADD_ENTITY, []))
            holo_data_idx = len(alice.raw_packets.get(PLAY_CB_SET_ENTITY_DATA, []))
            _run_cmd_and_expect(alice, "/holo create welcome Welcome {online}", "welcome")
            holo_add_raw = wait_raw_packet(
                alice,
                PLAY_CB_ADD_ENTITY,
                predicate=lambda raw: s2.parse_add_entity(raw)["entity_type"] == ENTITY_TYPE_TEXT_DISPLAY,
                start_idx=holo_add_idx,
                desc="Alice receives AddEntity (text_display=137) for holo:welcome",
            )
            holo_ent = s2.parse_add_entity(holo_add_raw)
            holo_eid = holo_ent["id"]
            holo_data_raw = wait_raw_packet(
                alice,
                PLAY_CB_SET_ENTITY_DATA,
                predicate=lambda raw: decode_set_entity_data(raw)["entity_id"] == holo_eid,
                start_idx=holo_data_idx,
                desc=f"Alice receives SetEntityData (102) for holo:welcome eid={holo_eid}",
            )
            _holo_data = decode_set_entity_data(holo_data_raw)
            _run_cmd_and_expect(alice, "/holo addline welcome Second Line", "welcome")
            _run_cmd_and_expect(alice, "/holo info welcome", "Second Line")
            disp_holo = assert_rcon_ok_exec(rcon, "xdisplays")
            if "holo:welcome:line:0[" not in disp_holo:
                raise E2EError(f"xb_holograms display entity missing: {disp_holo!r}")
            _run_cmd_and_expect(alice, "/holo delete welcome", "welcome")
            print(
                f"  [ok] 25/{len(MIT_PLUGINS)} xb_holograms: wire AddEntity(text_display=137, eid={holo_eid})+"
                "SetEntityData + addline/info/display/delete"
            )

            # 26. xb_graves
            death_ev = assert_rcon_ok_exec(rcon, "xplugin_event player_death Bob Bob fell")
            if "event=player_death" not in death_ev:
                raise E2EError(f"xb_graves death event failed: {death_ev!r}")
            _run_cmd_and_expect(alice, "/graves list Bob", "#1")
            _run_cmd_and_expect(alice, "/graves admin status", "active=1")
            _run_cmd_and_expect(alice, "/graves remove 1", "#1")
            print(f"  [ok] 26/{len(MIT_PLUGINS)} xb_graves: death capture + list + admin status + remove")

            # 27. xb_discordbridge
            _run_cmd_and_expect(alice, "/discord link", "6000", case_insensitive=True)
            wh_reply = _run_cmd_and_expect(
                alice,
                "/discord webhook https://discord.com/api/webhooks/123456789012345678/S11SecretWebhookTok",
                "<redacted>",
            )
            if "S11SecretWebhookTok" in wh_reply:
                raise E2EError(f"xb_discordbridge leaked webhook token in reply: {wh_reply!r}")
            _run_cmd_and_expect(alice, "/discord broadcast Live 27-plugin relay check", "broadcast", case_insensitive=True)
            http_out = assert_rcon_ok_exec(rcon, "xhttp_outbox")
            if "host=discord.com allowed=true" not in http_out or "<redacted>" not in http_out:
                raise E2EError(f"xb_discordbridge allowlisted HTTP egress missing: {http_out!r}")
            if "S11SecretWebhookTok" in http_out:
                raise E2EError(f"xhttp_outbox leaked webhook token: {http_out!r}")
            print(f"  [ok] 27/{len(MIT_PLUGINS)} xb_discordbridge: link + redacted webhook + allowlisted HTTP egress")

            # --- Live zero-drop /xreload on xb_perms AND xb_basics while Alice & Bob stay connected ---
            reload_out = assert_rcon_ok_exec(rcon, "xreload xb_perms")
            if "Reloaded plugin xb_perms (reloads=1)" not in reload_out:
                raise E2EError(f"unexpected xreload xb_perms output: {reload_out!r}")
            reload_basics = assert_rcon_ok_exec(rcon, "xreload xb_basics")
            if "Reloaded plugin xb_basics (reloads=1)" not in reload_basics:
                raise E2EError(f"unexpected xreload xb_basics output: {reload_basics!r}")
            perm_after = assert_rcon_ok_exec(rcon, "xperm Alice worldedit.set")
            if "allowed=true" not in perm_after or "source=plugin" not in perm_after:
                raise E2EError(
                    f"xb_perms state lost across live /xreload: {perm_after!r}"
                )
            _run_cmd_and_expect(alice, "/bal", "$174.50")
            _run_cmd_and_expect(alice, "/homes", "base")
            xplugins_after = assert_rcon_ok_exec(rcon, "xplugins")
            assert_all_plugins_loaded(
                xplugins_after,
                MIT_PLUGINS,
                expected_reloads={"xb_perms": 1, "xb_basics": 1},
            )
            # Confirm Alice & Bob remain live after reload without reconnecting.
            _run_cmd_and_expect(alice, "/sit", "Pose set to sit")
            bob_idx = len(bob.play.system_chats)
            alice.send_chat("post_reload_ok")
            wait_chat_substr(
                bob,
                "post_reload_ok",
                start_idx=bob_idx,
                timeout=6.0,
                desc="Bob stays connected and receives chat after live /xreload",
            )
            print("  [ok] Live zero-drop /xreload xb_perms + xb_basics (reloads=1, state preserved, Alice+Bob online)")

            # --- Write persisted state before cold restart ---
            _run_cmd_and_expect(alice, "/sethome persist_home", "persist_home")
            # Synchronize with the single-threaded server loop: `.SendChat` is written to TCP
            # inside `dispatch_plugin_command`, right before `flush_pending_console_cmds` flushes
            # dirty plugin KV stores to disk on the same event-loop turn.
            assert_rcon_ok_exec(rcon, "xplugins")
            kv_path = os.path.join(work_dir, "plugins_data", "xb_basics.kv")
            if not os.path.isfile(kv_path):
                raise E2EError(f"expected persisted KV file to exist on disk: {kv_path}")
            with open(kv_path, "r", encoding="utf-8") as fh:
                kv_text = fh.read()
            if "persist_home" not in kv_text:
                raise E2EError(f"expected 'persist_home' in {kv_path}, got: {kv_text!r}")
            print(f"  [ok] On-disk KV verified before restart: {kv_path} contains 'persist_home'")

            # --- Clean shutdown of server #1 ---
            alice.close()
            alice = None
            bob.close()
            bob = None
            rcon.exec("stop")
            rcon.close()
            rcon = None
            rc = mp.wait_exit(timeout=10.0)
            if rc != 0:
                raise E2EError(
                    scrub_secrets(
                        f"expected clean exit code 0 after RCON stop, got {rc}\n"
                        f"stderr:\n{mp.stderr_text()}",
                        scrubber,
                    )
                )

            # --- Cold-restart persistence verification (fresh server #2 on same work_dir/plugins_dir) ---
            mp2, port2, rcon_port2, _ = start_xbeichen_s11(
                server_bin,
                work_dir,
                plugins_dir,
                eula_bytes=eula_bytes,
                rcon_password=rcon_password,
                forwarding="none",
                vanilla_data=vanilla_data,
                view_distance=2,
                compression=256,
                http_test_loopback_port=http_sink.port,
                scrubber=scrubber,
            )
            alice2 = Stage11Client("127.0.0.1", port2, "Alice")
            alice2.complete_login(forwarding_secret=None)
            alice2.complete_configuration(echo_known_packs=True)
            alice2.wait_play_ready(expected_chunks=25)

            rcon2 = s2.RconClient("127.0.0.1", rcon_port2)
            req_id2, resp_id2 = rcon2.auth(rcon_password)
            if resp_id2 != req_id2:
                raise E2EError(f"server #2 RCON auth failed: resp_id={resp_id2}, expected {req_id2}")

            xplugins_s2 = assert_rcon_ok_exec(rcon2, "xplugins")
            assert_all_plugins_loaded(
                xplugins_s2,
                MIT_PLUGINS,
                expected_reloads={p: 0 for p in MIT_PLUGINS},
            )
            assert_rcon_ok_exec(rcon2, "op Alice")
            _run_cmd_and_expect(alice2, "/homes", "persist_home")
            _run_cmd_and_expect(alice2, "/bal", "$174.50")
            print("  [ok] Cold-restart persistence verified: 27 plugins (reloads=0), persist_home, $174.50")

            alice2.close()
            alice2 = None
            rcon2.exec("stop")
            rcon2.close()
            rcon2 = None
            rc2 = mp2.wait_exit(timeout=10.0)
            if rc2 != 0:
                raise E2EError(
                    scrub_secrets(
                        f"expected clean exit code 0 on server #2 after RCON stop, got {rc2}\n"
                        f"stderr:\n{mp2.stderr_text()}",
                        scrubber,
                    )
                )
            mp2 = None
            print(
                f"PASS [Suite 2] All {len(MIT_PLUGINS)} MIT plugins loaded & verified live "
                "+ wire packets + zero-drop /xreload + cold-restart KV persistence + clean stops"
            )
        finally:
            if rcon2 is not None:
                rcon2.close()
            if alice2 is not None:
                alice2.close()
            if mp2 is not None:
                mp2.stop()
            if rcon is not None:
                rcon.close()
            if alice is not None:
                alice.close()
            if bob is not None:
                bob.close()
            mp.stop()
            http_sink.close()


# ---------------------------------------------------------------------------
# Suite 3 — Live proxy -> 27-Plugin `xbeichen`
# ---------------------------------------------------------------------------


def suite_3_proxy_14_plugins(
    server_bin: str,
    proxy_bin: str,
    plugins_dir: str,
    vanilla_data: Optional[str],
    eula_bytes: bytes,
    *,
    proxy_role: str = "auto",
    scrubber: Optional[SecretScrubber] = None,
) -> None:
    if not eula_bytes:
        raise E2EError("proxy suite requires a validated preexisting eula.txt")
    abs_proxy_bin = os.path.abspath(proxy_bin)
    resolved_role = resolve_proxy_role(proxy_role, abs_proxy_bin, server_bin)
    validate_proxy_selection(server_bin, abs_proxy_bin, resolved_role)
    rcon_password = secrets.token_hex(24)
    forwarding_secret = secrets.token_hex(32)
    if scrubber is not None:
        scrubber.add(rcon_password)
        scrubber.add(forwarding_secret)
    http_sink = LoopbackSink()
    try:
        proxy_port = s2.pick_free_loopback_port()
        with tempfile.TemporaryDirectory(prefix="xb_s11_proxy_") as tmp:
            be_dir = os.path.join(tmp, "backend")
            px_dir = os.path.join(tmp, "proxy")
            os.makedirs(be_dir, mode=0o700, exist_ok=True)
            os.makedirs(px_dir, mode=0o700, exist_ok=True)
            install_eula_copy(be_dir, eula_bytes)
            install_eula_copy(px_dir, eula_bytes)
            secret_file = os.path.join(tmp, "forwarding.secret")
            write_new_private_file(secret_file, forwarding_secret)

            be_mp, be_port, rcon_port, _ = start_xbeichen_s11(
                server_bin,
                be_dir,
                plugins_dir,
                eula_bytes=eula_bytes,
                rcon_password=rcon_password,
                forwarding="modern",
                velocity_secret_file=secret_file,
                vanilla_data=vanilla_data,
                view_distance=2,
                compression=256,
                http_test_loopback_port=http_sink.port,
                scrubber=scrubber,
            )
            px_mp: Optional[s2.ManagedProcess] = None
            client: Optional[Stage11Client] = None
            rcon: Optional[s2.RconClient] = None
            try:
                cfg_file = os.path.join(px_dir, "proxy.toml")
                write_private_file(
                    cfg_file,
                    render_proxy_toml_s11(
                        proxy_port,
                        be_port,
                        secret_file,
                        proxy_role=resolved_role,
                    ),
                )
                px_cmd = build_proxy_s11_cmd(abs_proxy_bin, cfg_file)
                env = clean_child_env(
                    proxy_vanilla_data=os.path.abspath(vanilla_data) if vanilla_data else None
                )
                px_mp = s2.ManagedProcess(
                    px_cmd,
                    cwd=px_dir,
                    env=env,
                    ready_regex=S11_PROXY_READY_RE,
                    label="proxy",
                )
                try:
                    px_mp.wait_ready(timeout=20.0)
                except s2.E2EError as exc:
                    px_mp.stop()
                    raise E2EError(scrub_secrets(str(exc), scrubber)) from None

                client = Stage11Client("127.0.0.1", proxy_port, "Charlie")
                client.complete_login(forwarding_secret=None, timeout=10.0)
                client.complete_configuration(echo_known_packs=True, timeout=10.0)
                client.wait_play_ready(expected_chunks=25, timeout=10.0)

                rcon = s2.RconClient("127.0.0.1", rcon_port)
                req_id, resp_id = rcon.auth(rcon_password)
                if resp_id != req_id:
                    raise E2EError(
                        f"proxy suite RCON auth failed: resp_id={resp_id}, expected {req_id}"
                    )

                xplugins_out = assert_rcon_ok_exec(rcon, "xplugins")
                assert_all_plugins_loaded(xplugins_out, MIT_PLUGINS)

                # Non-op commands allowed through xb_cmdhide (/sit, /pl)
                _run_cmd_and_expect(client, "/sit", "Pose set to sit")
                _run_cmd_and_expect(client, "/pl", "Plugins (0):")

                # Grant op to Charlie so /cc alias & /voicechat bypass cmdhide default group
                assert_rcon_ok_exec(rcon, "op Charlie")
                _run_cmd_and_expect(client, "/cc green", "green", case_insensitive=True)
                _run_cmd_and_expect(client, "/voicechat status", "[VoiceChat")

                rcon.exec("stop")
                rcon.close()
                rcon = None
                rc = be_mp.wait_exit(timeout=10.0)
                if rc != 0:
                    raise E2EError(
                        scrub_secrets(
                            f"proxy suite backend exited {rc} after RCON stop\n"
                            f"stderr:\n{be_mp.stderr_text()}",
                            scrubber,
                        )
                    )
                px_mp.stop()
                px_mp = None
                print(
                    f"PASS [Suite 3] Live {resolved_role} proxy -> {len(MIT_PLUGINS)}-plugin xbeichen "
                    "(/sit, /pl, /cc green, /voicechat status, zero disconnects)"
                )
            finally:
                if rcon is not None:
                    rcon.close()
                if client is not None:
                    client.close()
                if px_mp is not None:
                    px_mp.stop()
                be_mp.stop()
    finally:
        http_sink.close()


# ---------------------------------------------------------------------------
# Offline Self-Test
# ---------------------------------------------------------------------------


def run_self_test() -> None:
    # 1. CLI arg parsing (unified archive invocation + explicit Rust role)
    parsed = parse_args(
        [
            "--skip-build",
            "--build-dir",
            "/tmp/unified",
            "--proxy-bin",
            "/tmp/unified/xbeichen_proxy",
            "--vanilla-data",
            "/vd",
            "--eula-file",
            "/tmp/eula.txt",
            "--keep-tmp",
        ]
    )
    assert parsed.vanilla_data == "/vd"
    assert parsed.proxy_bin == "/tmp/unified/xbeichen_proxy"
    assert parsed.build_dir == "/tmp/unified"
    assert parsed.skip_build is True
    assert parsed.keep_tmp is True
    assert parsed.self_test is False
    assert parsed.eula_file == "/tmp/eula.txt"
    assert parsed.proxy_role == "auto"
    parsed_rust = parse_args(
        ["--proxy-role", "external-rust", "--proxy-bin", "/tmp/beichenmc-proxy"]
    )
    assert parsed_rust.proxy_role == "external-rust"

    # 2. MIT plugin manifest completeness & uniqueness
    assert len(MIT_PLUGINS) == 27, f"expected 27 MIT plugins, got {len(MIT_PLUGINS)}"
    assert len(set(MIT_PLUGINS)) == 27, "duplicate entries in MIT_PLUGINS"
    for name in MIT_PLUGINS:
        main_path = os.path.join(REPO_ROOT, "plugins", name, "main.blood")
        assert os.path.isfile(main_path), f"missing plugin source: {main_path}"

    # 3. CLI command/config builders: no secret argv, no --accept-eula, Java-only Blood TOML
    argv = build_xbeichen_s11_cmd(
        "/tmp/xbeichen",
        "/tmp/work",
        "/tmp/plugins",
        port=0,
        vanilla_data="/vd",
        http_test_loopback_port=34567,
    )
    assert "--plugin-dir" in argv
    assert argv[argv.index("--plugin-dir") + 1] == "/tmp/plugins"
    assert "--bind" in argv and argv[argv.index("--bind") + 1] == "127.0.0.1"
    assert "--vanilla-data" in argv and argv[argv.index("--vanilla-data") + 1] == "/vd"
    assert "--http-test-loopback" in argv
    assert argv[argv.index("--http-test-loopback") + 1] == "34567"
    for forbidden in (
        "--accept-eula",
        "--rcon-port",
        "--rcon-password",
        "--velocity-secret",
        "--velocity-secret-file",
        "--forwarding",
    ):
        assert forbidden not in argv, f"unexpected argv flag: {forbidden}"
    fake_rcon = "unit-rcon-secret-not-argv"
    fake_forward_secret_file = "/tmp/private/forwarding.secret"
    assert fake_rcon not in argv and fake_forward_secret_file not in argv

    server_toml = render_server_toml_s11(
        rcon_password=fake_rcon,
        forwarding="modern",
        velocity_secret_file=fake_forward_secret_file,
    )
    assert "[rcon]" in server_toml and "enabled = true" in server_toml
    assert f'password = "{fake_rcon}"' in server_toml
    assert fake_forward_secret_file in server_toml
    assert 'trusted_proxies = ["127.0.0.1"]' in server_toml

    blood_cfg = render_proxy_toml_s11(
        25577, 25566, fake_forward_secret_file, proxy_role="bundled"
    )
    assert 'bind = "127.0.0.1:25577"' in blood_cfg
    assert 'xbeichen = "127.0.0.1:25566"' in blood_cfg
    assert f'forwarding-secret-file = "{fake_forward_secret_file}"' in blood_cfg
    assert "[geyser]" not in blood_cfg and "[bedrock]" not in blood_cfg
    rust_cfg = render_proxy_toml_s11(
        25577, 25566, fake_forward_secret_file, proxy_role="external-rust"
    )
    assert "[geyser]" in rust_cfg and "enabled = false" in rust_cfg

    proxy_cmd = build_proxy_s11_cmd("/tmp/xbeichen_proxy", "/tmp/proxy.toml")
    assert proxy_cmd == ["/tmp/xbeichen_proxy", "--config", "/tmp/proxy.toml"]
    assert "--data-dir" not in proxy_cmd
    assert "--accept-eula" not in proxy_cmd

    env = clean_child_env(
        {
            "PATH": "/usr/bin",
            "HOME": "/tmp",
            "BEICHEN_ACCEPT_EULA": "1",
            "BEICHEN_DATA_DIR": "/bad",
            "BEICHEN_STANDALONE_BIND": "0.0.0.0:25565",
            "BEICHEN_UPDATE_CHECK_URL": "https://example.invalid/update",
        },
        proxy_vanilla_data="/vd",
    )
    assert "BEICHEN_ACCEPT_EULA" not in env
    assert "BEICHEN_STANDALONE_BIND" not in env
    assert "BEICHEN_UPDATE_CHECK_URL" not in env
    assert env["BEICHEN_DISABLE_UPDATE_CHECK"] == "1"
    assert env["BEICHEN_DATA_DIR"] == "/vd"

    assert resolve_proxy_role(
        "auto", "/tmp/unified/xbeichen_proxy", "/tmp/unified/xbeichen"
    ) == "bundled"
    assert resolve_proxy_role(
        "auto", "/tmp/rust/beichenmc-proxy", "/tmp/unified/xbeichen"
    ) == "external-rust"
    assert resolve_proxy_role(
        "external-rust", "/tmp/custom-rust-proxy", "/tmp/unified/xbeichen"
    ) == "external-rust"
    assert S11_PROXY_READY_RE.search(
        "Listening on /127.0.0.1:25577 — Done! XBeichen Proxy listening"
    )
    assert S11_PROXY_READY_RE.search(
        "INFO Listening on /127.0.0.1:25577 — Done (0.4s)! beichenmc-proxy listening"
    )
    assert S11_PROXY_READY_RE.search("Listening on 127.0.0.1:25577")
    try:
        resolve_proxy_role("bogus", "/tmp/xbeichen_proxy")
    except E2EError:
        pass
    else:
        raise E2EError("expected invalid --proxy-role to be refused")

    # 4. Double-slash builder command encoding strips one leading slash
    raw = encode_chat_command("//pos1 5,-60,5")
    r = s2.PacketReader(raw)
    assert r.read_str() == "/pos1 5,-60,5" and r.remaining() == 0

    # 5. Feather binary codec checks
    hello = encode_feather_client_hello(FEATHER_PLATFORM_FABRIC, ["sodium", "lithium"])
    hr = s2.PacketReader(hello)
    assert hr.read_varint() == FEATHER_C2S_CLIENT_HELLO
    assert hr.read_varint() == FEATHER_PLATFORM_FABRIC
    assert hr.read_varint() == 2
    assert hr.read_str() == "sodium"
    assert hr.read_str() == "lithium"
    assert hr.remaining() == 0

    sw = s2.PacketWriter()
    sw.write_varint(FEATHER_S2C_HANDSHAKE)
    sw.write_varint(FEATHER_PROTOCOL_VERSION)
    assert decode_feather_server_hello(sw.to_bytes()) == (0, 6)

    # 6. xplugins assertion helper (positive + negative)
    fake_out = "; ".join(
        f"{p} (tier=B, reloads={1 if p == 'xb_perms' else 0}, events=10, path=/tmp/{p}.so)"
        for p in MIT_PLUGINS
    )
    assert_all_plugins_loaded(fake_out, MIT_PLUGINS, expected_reloads={"xb_perms": 1})
    try:
        assert_all_plugins_loaded(fake_out.replace("xb_builder (tier=B", "other (tier=B"), MIT_PLUGINS)
        raise E2EError("expected assert_all_plugins_loaded to fail on missing plugin")
    except E2EError:
        pass
    try:
        assert_all_plugins_loaded(fake_out, MIT_PLUGINS, expected_reloads={"xb_perms": 2})
        raise E2EError("expected assert_all_plugins_loaded to fail on wrong reload count")
    except E2EError:
        pass

    # 7. tab_complete reply parser
    assert parse_xplugin_event_suggestions("event=tab_complete suggestions=") == []
    assert parse_xplugin_event_suggestions("event=tab_complete suggestions=/vanish,/v") == [
        "/vanish",
        "/v",
    ]

    # 8. Size table formatting
    tbl = format_size_table([(p, f"/tmp/{p}.so", 1024 * (i + 1)) for i, p in enumerate(MIT_PLUGINS)])
    assert "TOTAL" in tbl and "KiB" in tbl and "MiB" in tbl and "xb_builder" in tbl

    # 9. MC 26.4.1 wire packet decoder roundtrip checks
    # 9a. TAB_LIST (126)
    tw = s2.PacketWriter()
    _write_nbt_plain_str(tw, "Header")
    _write_nbt_plain_str(tw, "Footer")
    assert decode_tab_list(tw.to_bytes()) == {"header": "Header", "footer": "Footer"}

    # 9b. BOSS_EVENT (10) Add/Remove/Progress/Name/Style
    bar_uuid = s2.offline_player_uuid("xb_boss:0:srv")
    bw = s2.PacketWriter()
    bw.write_uuid(bar_uuid)
    bw.write_varint(BOSS_ACTION_ADD)
    _write_nbt_plain_str(bw, "Event Bar")
    bw.write_f32_be(0.75)
    bw.write_varint(2)
    bw.write_varint(0)
    bw.write_u8(0)
    boss_add = decode_boss_event(bw.to_bytes())
    assert boss_add["uuid"] == bar_uuid and boss_add["action"] == 0
    assert boss_add["title"] == "Event Bar" and abs(boss_add["progress"] - 0.75) < 1e-6

    # 9c. SET_OBJECTIVE (109)
    ow = s2.PacketWriter()
    ow.write_str("xb_sb")
    ow.write_i8(0)
    _write_nbt_plain_str(ow, "Stats")
    ow.write_varint(0)
    ow.write_bool(False)
    obj = decode_set_objective(ow.to_bytes())
    assert obj["name"] == "xb_sb" and obj["method"] == 0 and obj["display_name"] == "Stats"

    # 9d. SET_DISPLAY_OBJECTIVE (101)
    dow = s2.PacketWriter()
    dow.write_varint(1)
    dow.write_str("xb_sb")
    assert decode_set_display_objective(dow.to_bytes()) == {"slot": 1, "objective_name": "xb_sb"}

    # 9e. SET_SCORE (113) & RESET_SCORE (81)
    scw = s2.PacketWriter()
    scw.write_str("Line 1")
    scw.write_str("xb_sb")
    scw.write_varint(3)
    scw.write_bool(False)
    scw.write_bool(False)
    sc = decode_set_score(scw.to_bytes())
    assert sc["owner"] == "Line 1" and sc["objective_name"] == "xb_sb" and sc["score"] == 3

    rsw = s2.PacketWriter()
    rsw.write_str("Line 1")
    rsw.write_bool(True)
    rsw.write_str("xb_sb")
    assert decode_reset_score(rsw.to_bytes()) == {"owner": "Line 1", "objective_name": "xb_sb"}

    # 9f. SET_PLAYER_TEAM (112)
    tmw = s2.PacketWriter()
    tmw.write_str("001_admin")
    tmw.write_i8(0)
    _write_nbt_plain_str(tmw, "Admins")
    _write_nbt_plain_str(tmw, "[A] ")
    _write_nbt_plain_str(tmw, "")
    tmw.write_varint(0)
    tmw.write_varint(0)
    tmw.write_bool(True)
    tmw.write_varint(12)
    tmw.write_i8(1)
    tmw.write_varint(1)
    tmw.write_str("Alice")
    tm = decode_set_player_team(tmw.to_bytes())
    assert tm["team_name"] == "001_admin" and tm["method"] == 0
    assert tm["prefix"] == "[A] " and tm["color"] == 12 and tm["members"] == ["Alice"]

    # 9g. ADD_ENTITY (1) for villager=145 & text_display=137
    aew = s2.PacketWriter()
    aew.write_varint(9001)
    aew.write_uuid(s2.offline_player_uuid("xb_disp:npc:guide"))
    aew.write_varint(ENTITY_TYPE_VILLAGER)
    aew.write_f64_be(1.5)
    aew.write_f64_be(-60.0)
    aew.write_f64_be(2.5)
    aew.write_u8(0)  # LpVec3 zero velocity
    aew.write_u8(0)
    aew.write_u8(0)
    aew.write_u8(0)
    aew.write_varint(0)
    ae = s2.parse_add_entity(aew.to_bytes())
    assert ae["id"] == 9001 and ae["entity_type"] == ENTITY_TYPE_VILLAGER

    # 9h. SET_ENTITY_DATA (102) including text_display scale/billboard/text & missing 0xFF check
    edw = s2.PacketWriter()
    edw.write_varint(9002)
    edw.write_u8(0)
    edw.write_varint(META_SER_BYTE)
    edw.write_u8(0x40)
    edw.write_u8(5)
    edw.write_varint(META_SER_BOOLEAN)
    edw.write_bool(True)
    edw.write_u8(12)
    edw.write_varint(META_SER_VECTOR3)
    edw.write_f32_be(1.5)
    edw.write_f32_be(1.5)
    edw.write_f32_be(1.5)
    edw.write_u8(15)
    edw.write_varint(META_SER_BYTE)
    edw.write_u8(3)
    edw.write_u8(23)
    edw.write_varint(META_SER_COMPONENT)
    _write_nbt_plain_str(edw, "Welcome 2")
    edw.write_u8(0xFF)
    ed = decode_set_entity_data(edw.to_bytes())
    assert ed["entity_id"] == 9002 and ed["parsed_all"] is True
    assert ed["entries"][23] == (META_SER_COMPONENT, "Welcome 2")
    assert ed["entries"][12][0] == META_SER_VECTOR3
    try:
        decode_set_entity_data(edw.to_bytes()[:-1])
        raise E2EError("expected decode_set_entity_data to fail without 0xFF terminator")
    except E2EError:
        pass

    # 9i. OPEN_SCREEN (61) & CONTAINER_SET_SLOT (21) with custom_name (6) and lore (11)
    osw = s2.PacketWriter()
    osw.write_varint(3)
    osw.write_varint(2)
    _write_nbt_plain_str(osw, "Main Menu")
    assert decode_open_screen(osw.to_bytes()) == {
        "container_id": 3,
        "menu_type": 2,
        "title": "Main Menu",
    }

    csw = s2.PacketWriter()
    csw.write_varint(3)
    csw.write_varint(1)
    csw.write_i16_be(15)
    csw.write_varint(1)
    csw.write_varint(1)  # item_id
    csw.write_varint(2)  # added components
    csw.write_varint(0)  # removed components
    csw.write_varint(COMPONENT_CUSTOM_NAME)
    _write_nbt_plain_str(csw, "Welcome")
    csw.write_varint(COMPONENT_LORE)
    csw.write_varint(1)
    _write_nbt_plain_str(csw, "Click me")
    cs = decode_container_set_slot(csw.to_bytes())
    assert cs["container_id"] == 3 and cs["slot"] == 15
    assert cs["added_components"] == 2
    assert cs["components"][COMPONENT_CUSTOM_NAME] == "Welcome"
    assert cs["custom_name_bytes_len"] > 0
    assert cs["lore"] == ["Click me"]

    # 10. Focused live invocation + preexisting EULA validation/copy + refusal checks
    valid_eula = b"# preexisting agreement\neula=true\n"
    with tempfile.TemporaryDirectory(prefix="xb_s11_selftest_") as td:
        source = os.path.join(td, "source-eula.txt")
        with open(source, "wb") as fh:
            fh.write(valid_eula)
        os.chmod(source, 0o640)
        raw, sha = load_validated_eula_file(source)
        assert raw == valid_eula and len(sha) == 64
        assert stat.S_IMODE(os.stat(source).st_mode) == 0o640

        for bad in (
            b"",
            b"eula=false\n",
            b"EULA=true\n",
            b"eula=true\neula=false\n",
            b"eula=true\x00\n",
        ):
            ok, _reason = parse_validated_eula_bytes(bad)
            assert not ok, f"unexpected EULA acceptance for {bad!r}"

        for bad_path in (os.path.join(td, "missing-eula.txt"), td):
            try:
                load_validated_eula_file(bad_path)
            except E2EError:
                continue
            raise E2EError(f"expected EULA refusal for {bad_path}")

        link_path = os.path.join(td, "symlink-eula.txt")
        os.symlink(source, link_path)
        try:
            load_validated_eula_file(link_path)
        except E2EError:
            pass
        else:
            raise E2EError("expected symlink EULA refusal")

        bad_source = os.path.join(td, "bad-eula.txt")
        with open(bad_source, "wb") as fh:
            fh.write(b"eula=false\n")
        try:
            load_validated_eula_file(bad_source)
        except E2EError as exc:
            assert "--eula-file" in str(exc)
        else:
            raise E2EError("expected declined EULA refusal")

        try:
            main(["--skip-build", "--build-dir", os.path.join(td, "missing-build")])
        except E2EError as exc:
            assert "--eula-file" in str(exc)
        else:
            raise E2EError("expected live run without --eula-file to be refused")

        try:
            main(
                [
                    "--skip-build",
                    "--build-dir",
                    os.path.join(td, "missing-build"),
                    "--eula-file",
                    bad_source,
                ]
            )
        except E2EError as exc:
            assert "rejected" in str(exc)
        else:
            raise E2EError("expected live run with declined --eula-file to be refused")

        srv_dir = os.path.join(td, "server-copy")
        proxy_dir = os.path.join(td, "proxy-copy")
        srv_eula = install_eula_copy(srv_dir, raw)
        proxy_eula = install_eula_copy(proxy_dir, raw)
        assert srv_eula != proxy_eula
        for dest in (srv_eula, proxy_eula):
            assert stat.S_IMODE(os.stat(dest).st_mode) == 0o600
            with open(dest, "rb") as fh:
                assert fh.read() == valid_eula
        install_eula_copy(srv_dir, raw)  # cold restart verifies existing copy

        secret_path = os.path.join(td, "forwarding.secret")
        write_new_private_file(secret_path, "unit-secret-value-not-argv")
        assert stat.S_IMODE(os.stat(secret_path).st_mode) == 0o600
        private_cfg = os.path.join(td, "server.toml")
        write_private_file(private_cfg, "private = true\n")
        assert stat.S_IMODE(os.stat(private_cfg).st_mode) == 0o600

        scrubber = SecretScrubber()
        scrubber.add(fake_rcon)
        scrubber.add("unit-secret-value-not-argv")
        scrubbed = scrub_secrets(
            "leak unit-secret-value-not-argv and unit-rcon-secret-not-argv", scrubber
        )
        assert "unit-secret-value-not-argv" not in scrubbed
        assert fake_rcon not in scrubbed

        with open(source, "rb") as fh:
            assert fh.read() == valid_eula
        assert stat.S_IMODE(os.stat(source).st_mode) == 0o640

    print(f"PASS [self-test] stage11_e2e offline checks verified ({len(MIT_PLUGINS)} MIT plugins)")


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="XBeichen Stage 11 full 27-MIT-plugin stack E2E verification suite"
    )
    ap.add_argument("--self-test", action="store_true", help="run offline checks only")
    ap.add_argument("--skip-build", action="store_true", help="reuse artifacts in --build-dir")
    ap.add_argument("--vanilla-data", default=None, help="optional path to vanilla-data/")
    ap.add_argument(
        "--eula-file",
        default=None,
        help="preexisting accepted regular eula.txt required for live tests (read-only)",
    )
    ap.add_argument(
        "--proxy-bin",
        default=None,
        help="optional explicit xbeichen_proxy or Rust proxy binary",
    )
    ap.add_argument(
        "--proxy-role",
        default="auto",
        choices=PROXY_ROLES,
        help="proxy mode: auto, bundled, independent, or external-rust",
    )
    ap.add_argument("--build-dir", default=None, help="directory for built xbeichen and plugins/")
    ap.add_argument("--keep-tmp", action="store_true", help="keep temp build directory")
    return ap.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        run_self_test()
        return 0

    # Live runs require one validated preexisting EULA before any build/temp/process.
    eula_bytes, eula_sha = load_validated_eula_file(args.eula_file)
    if args.proxy_role in ("independent", "external-rust") and not args.proxy_bin:
        raise E2EError(f"--proxy-role {args.proxy_role} requires --proxy-bin")
    scrubber = SecretScrubber()

    vanilla_data = args.vanilla_data
    if vanilla_data is None and os.path.isdir(s2.DEFAULT_VANILLA_DATA):
        vanilla_data = s2.DEFAULT_VANILLA_DATA
    if vanilla_data is not None:
        vanilla_data = os.path.abspath(vanilla_data)

    tmp_obj: Optional[tempfile.TemporaryDirectory[str]] = None
    try:
        if args.build_dir:
            build_dir = os.path.abspath(args.build_dir)
        elif args.skip_build:
            build_dir = os.path.join(REPO_ROOT, "build")
        elif args.keep_tmp:
            build_dir = tempfile.mkdtemp(prefix="xb_s11_build_")
            print(f"[tmp] keeping build artifacts in {build_dir}")
        else:
            tmp_obj = tempfile.TemporaryDirectory(prefix="xb_s11_build_")
            build_dir = tmp_obj.name

        if args.skip_build:
            server_bin = os.path.join(build_dir, "xbeichen")
            plugins_dir = os.path.join(build_dir, "plugins")
            if not os.path.isfile(server_bin):
                raise E2EError(f"--skip-build requested but missing binary: {server_bin}")
            if not os.path.isdir(plugins_dir):
                raise E2EError(f"--skip-build requested but missing plugins dir: {plugins_dir}")
            plugin_sizes = collect_plugin_sizes(plugins_dir, MIT_PLUGINS)
            for _, so_path, _ in plugin_sizes:
                check_dylib_exports(so_path, ("xb_plugin_on_event",))
            print(f"[build] reusing artifacts from {build_dir}")
            print(format_size_table(plugin_sizes))
        else:
            server_bin, plugins_dir, _ = suite_1_build_all(build_dir)

        if args.proxy_bin:
            abs_proxy_bin = os.path.abspath(args.proxy_bin)
            preflight_role = resolve_proxy_role(
                args.proxy_role, abs_proxy_bin, server_bin
            )
            validate_proxy_selection(server_bin, abs_proxy_bin, preflight_role)

        suite_2_live_14_plugin_matrix(
            server_bin,
            plugins_dir,
            vanilla_data,
            eula_bytes,
            scrubber=scrubber,
        )

        if args.proxy_bin:
            suite_3_proxy_14_plugins(
                server_bin,
                args.proxy_bin,
                plugins_dir,
                vanilla_data,
                eula_bytes,
                proxy_role=args.proxy_role,
                scrubber=scrubber,
            )
        else:
            print("SKIP [Suite 3] --proxy-bin not provided")

        final_eula_bytes, final_eula_sha = load_validated_eula_file(args.eula_file)
        if final_eula_bytes != eula_bytes or final_eula_sha != eula_sha:
            raise E2EError("--eula-file source was modified during the live run")
    except E2EError as exc:
        raise E2EError(scrubber.scrub(str(exc))) from None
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
