#!/usr/bin/env python3
"""End-to-end verification suite for the XBeichen Pure-Blood Modding SDK (MC 26.4.1 / proto 778).

Stdlib-only, event-driven verification reusing stage2_e2e and stage3_e2e helpers.

Suites:
  1. Build host (`--export-rt`), `libexample.so` (v1), `xb_demo_hot.so`, and 3 temp `.so`
     variants (`v2`, `bad_schema`, `bad_health`) with zero mutations to tracked files
  2. Live `.xbmod` bundle discovery, Phase 1 registry freeze, and `xmods` verification
  3. MC 26.4.1 Configuration `RegistryData` check (custom biome, enchantment, damage_type with NBT)
  4. Auto-merged server resource pack (`PLAY_CB_RESOURCE_PACK_PUSH` id 83, HTTP fetch, SHA-1,
     ZIP layout, Bedrock manifest) and `beichen:mod/handshake`
  5. Custom item give/use, custom Polymer block place/interact, custom entity spawn
  6. Typed `beichen:mod/example` binary-framed custom payload ping/pong roundtrip
  7. Live logic `/xreload` preserving frozen registry fingerprint and live counters
  8. `ABI_SCHEMA_HASH` drift rejection, health-check auto-rollback, 3-fault quarantine isolation
     (verifying companion `xb_demo_hot` stays live), and `xunquarantine` recovery
  9. Clean RCON `stop` shutdown with exit code 0

Use --self-test for fast offline codec, framing, patcher, and parser checks.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import tomllib
import urllib.request
import zipfile
from typing import Any, Callable, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402
import stage3_e2e as s3  # noqa: E402

E2EError = s2.E2EError
REPO_ROOT = s2.REPO_ROOT
DEFAULT_RCON_PASSWORD = "xbtest"

# Verified MC 26.4.1 (protocol 778) Play packet IDs.
PLAY_CB_ADD_ENTITY = 1
PLAY_CB_CONTAINER_SET_SLOT = 21
PLAY_CB_CUSTOM_PAYLOAD = 25
PLAY_CB_RESOURCE_PACK_PUSH = 83
PLAY_CB_SET_ACTION_BAR_TEXT = 90
PLAY_SB_CUSTOM_PAYLOAD = 22

# Verified MC 26.4.1 data component type IDs (`pkg/xb_proto/component_wire.blood`).
COMP_CUSTOM_DATA = 0
COMP_MAX_STACK_SIZE = 1
COMP_MAX_DAMAGE = 2
COMP_CUSTOM_NAME = 6
COMP_ITEM_MODEL = 10
COMP_LORE = 11
COMP_CUSTOM_MODEL_DATA = 17
COMP_ENCHANTMENT_GLINT_OVERRIDE = 21

# Typed mod custom payload framing (`pkg/xb_api/mod_sdk.blood`).
MOD_CHANNEL_PREFIX = "beichen:mod/"
MOD_HANDSHAKE_CHANNEL = "beichen:mod/handshake"
MOD_CHANNEL_EXAMPLE = "beichen:mod/example"
MOD_PAYLOAD_MAGIC = 0x584D
MOD_PAYLOAD_VERSION = 1
MOD_PAYLOAD_FMT_BIN = 0
MOD_PAYLOAD_FMT_JSON = 1

# Intentional incompatibility for the live reload rejection case.
DRIFTED_SCHEMA_HASH_LITERAL = "0x1111_2222_3333_4444u64"

# Source patch patterns for temp `.so` variants (zero tracked-file mutation).
MOD_VERSION_RE = re.compile(r'(pub const MOD_LOGIC_VERSION\s*:\s*str\s*=\s*)"v1"')
ABI_PROBES_RE = re.compile(r"xb_api\.handle_abi_probes\(ctx_handle\)")
HEALTH_CHECK_RE = re.compile(
    r"(if\s+ctx\.event_kind\s*==\s*xb_api\.HOT_EVENT_HEALTH_CHECK\s*\{\s*)"
    r"if\s+ctx\.flags\.lookup\(\"simulate_unhealthy\"\)\s*\?\?\s*false\s*\{\s*"
    r"return\s+xb_api\.HOT_RET_ERROR\s*\}\s*return\s+xb_api\.HOT_RET_ALLOW"
)
SHA1_HEX_RE = re.compile(r"^[0-9a-f]{40}$")
PACK_URL_RE = re.compile(r"^http://127\.0\.0\.1:(\d+)/pack/([0-9a-f]{40})\.zip$")


# ---------------------------------------------------------------------------
# Wire Codecs (Mod Payload, ResourcePackPush, Custom Item Components)
# ---------------------------------------------------------------------------


def encode_mod_payload(msg_type: str, fmt: int, body: bytes) -> bytes:
    """Encodes a typed `beichen:mod/<id>` frame matching `pkg/xb_api/mod_sdk.blood`."""
    type_bytes = msg_type.encode("utf-8")
    if fmt not in (MOD_PAYLOAD_FMT_BIN, MOD_PAYLOAD_FMT_JSON):
        raise ValueError(f"invalid mod payload format: {fmt}")
    if len(type_bytes) > 0xFFFF:
        raise ValueError(f"mod payload msg_type too long: {len(type_bytes)}")
    return (
        struct.pack(">HBBH", MOD_PAYLOAD_MAGIC, MOD_PAYLOAD_VERSION, fmt, len(type_bytes))
        + type_bytes
        + struct.pack(">I", len(body))
        + body
    )


def encode_mod_json_payload(msg_type: str, json_body: str) -> bytes:
    """Encodes a JSON-mode typed mod payload frame."""
    return encode_mod_payload(msg_type, MOD_PAYLOAD_FMT_JSON, json_body.encode("utf-8"))


def decode_mod_payload(raw: bytes) -> dict[str, Any]:
    """Strictly decodes and validates a typed `beichen:mod/<id>` frame."""
    if len(raw) < 10:
        raise E2EError(f"mod payload too short: {len(raw)} bytes")
    magic, version, fmt, type_len = struct.unpack_from(">HBBH", raw, 0)
    if magic != MOD_PAYLOAD_MAGIC:
        raise E2EError(f"mod payload bad magic: 0x{magic:04x} (expected 0x{MOD_PAYLOAD_MAGIC:04x})")
    if version != MOD_PAYLOAD_VERSION:
        raise E2EError(f"mod payload bad version: {version} (expected {MOD_PAYLOAD_VERSION})")
    if fmt not in (MOD_PAYLOAD_FMT_BIN, MOD_PAYLOAD_FMT_JSON):
        raise E2EError(f"mod payload bad format: {fmt}")
    type_end = 6 + type_len
    if type_end + 4 > len(raw):
        raise E2EError("mod payload truncated before body length")
    msg_type = raw[6:type_end].decode("utf-8")
    (body_len,) = struct.unpack_from(">I", raw, type_end)
    body_start = type_end + 4
    if body_start + body_len != len(raw):
        raise E2EError(
            f"mod payload length mismatch: declared body_len={body_len}, actual={len(raw) - body_start}"
        )
    body = raw[body_start:]
    return {"version": version, "format": fmt, "msg_type": msg_type, "body": body}


def decode_resource_pack_push(payload: bytes) -> dict[str, Any]:
    """Decodes MC 26.4.1 `ClientboundResourcePackPushPacket` (Play ID 83)."""
    r = s2.PacketReader(payload)
    pack_uuid = r.read_uuid()
    url = r.read_str()
    sha1_hex = r.read_str()
    forced = r.read_bool()
    has_prompt = r.read_bool()
    prompt = s2.text_component_plain(r.read_nbt_network_tag()) if has_prompt else None
    if r.remaining() != 0:
        raise E2EError(f"ResourcePackPush: {r.remaining()} trailing bytes")
    return {
        "uuid": pack_uuid,
        "url": url,
        "sha1": sha1_hex,
        "forced": forced,
        "prompt": prompt,
    }


def decode_custom_item_slot(payload: bytes) -> dict[str, Any]:
    """Decodes MC 26.4.1 `ClientboundContainerSetSlotPacket` (ID 21) including mod components."""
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
            "added": 0,
            "removed": 0,
            "components": {},
        }

    item_id = r.read_varint()
    added = r.read_varint()
    removed = r.read_varint()
    if added < 0 or removed < 0:
        raise E2EError(f"ContainerSetSlot slot={slot}: negative patch counts {added}/{removed}")

    components: dict[int, Any] = {}
    parsed_all = True
    for _ in range(added):
        comp_id = r.read_varint()
        if comp_id == COMP_CUSTOM_DATA:
            components[comp_id] = r.read_nbt_network_tag()
        elif comp_id in (COMP_MAX_STACK_SIZE, COMP_MAX_DAMAGE):
            components[comp_id] = r.read_varint()
        elif comp_id == COMP_CUSTOM_NAME:
            components[comp_id] = s2.text_component_plain(r.read_nbt_network_tag())
        elif comp_id == COMP_ITEM_MODEL:
            components[comp_id] = r.read_str()
        elif comp_id == COMP_LORE:
            n_lines = r.read_varint()
            if n_lines < 0:
                raise E2EError(f"ContainerSetSlot lore: negative line count {n_lines}")
            components[comp_id] = [
                s2.text_component_plain(r.read_nbt_network_tag()) for _ in range(n_lines)
            ]
        elif comp_id == COMP_CUSTOM_MODEL_DATA:
            nf = r.read_varint()
            floats = [r.read_f32_be() for _ in range(nf)]
            nb = r.read_varint()
            flags = [r.read_bool() for _ in range(nb)]
            ns = r.read_varint()
            strings = [r.read_str() for _ in range(ns)]
            nc = r.read_varint()
            colors = [r.read_i32_be() for _ in range(nc)]
            components[comp_id] = {
                "floats": floats,
                "flags": flags,
                "strings": strings,
                "colors": colors,
            }
        elif comp_id == COMP_ENCHANTMENT_GLINT_OVERRIDE:
            components[comp_id] = r.read_bool()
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
        "added": added,
        "removed": removed,
        "components": components,
        "parsed_all": parsed_all,
    }


def parse_kv_tokens(text: str) -> dict[str, str]:
    """Extracts whitespace-separated `key=value` tokens from an RCON status line."""
    out: dict[str, str] = {}
    for tok in text.strip().split():
        if "=" in tok:
            k, v = tok.split("=", 1)
            out[k] = v
    return out


# ---------------------------------------------------------------------------
# Source Patchers for Isolated Temp `.so` Variants
# ---------------------------------------------------------------------------


def patch_mod_v2(source: str) -> str:
    """Bumps `MOD_LOGIC_VERSION` from `"v1"` to `"v2"` keeping `ABI_SCHEMA_HASH` unchanged."""
    patched, n = MOD_VERSION_RE.subn(r'\g<1>"v2"', source)
    if n != 1:
        raise E2EError(f"patch_mod_v2: expected 1 MOD_LOGIC_VERSION replacement, got {n}")
    return patched


def patch_mod_bad_schema(source: str) -> str:
    """Switches ABI probe handler to return drifted 64-bit hash `0x1111_2222_3333_4444`."""
    patched, n = ABI_PROBES_RE.subn(
        f"xb_api.handle_abi_probes_with_hash(ctx_handle, {DRIFTED_SCHEMA_HASH_LITERAL})",
        source,
    )
    if n != 1:
        raise E2EError(f"patch_mod_bad_schema: expected 1 handle_abi_probes replacement, got {n}")
    return patched


def patch_mod_bad_health(source: str) -> str:
    """Produces a v3 variant whose `HOT_EVENT_HEALTH_CHECK` always returns `HOT_RET_ERROR`."""
    patched, n_ver = MOD_VERSION_RE.subn(r'\g<1>"v3"', source)
    if n_ver != 1:
        raise E2EError(f"patch_mod_bad_health: expected 1 MOD_LOGIC_VERSION replacement, got {n_ver}")
    patched, n_hc = HEALTH_CHECK_RE.subn(r"\g<1>return xb_api.HOT_RET_ERROR", patched)
    if n_hc != 1:
        raise E2EError(
            f"patch_mod_bad_health: expected 1 HOT_EVENT_HEALTH_CHECK replacement, got {n_hc}"
        )
    return patched


# ---------------------------------------------------------------------------
# MC 26.4.1 Client Capturing Full RegistryData, CustomPayload, Pack Push
# ---------------------------------------------------------------------------


class ModE2EClient(s2.MCClient):
    """MCClient subclass capturing full `RegistryData` entries and Play modding packets."""

    def __init__(self, host: str, port: int, name: str, timeout: float = 10.0) -> None:
        super().__init__(host, port, name, timeout=timeout)
        self.registries: dict[str, dict[str, tuple[bool, Any]]] = {}
        self.raw_packets: dict[int, list[bytes]] = {}
        self.custom_payloads: list[tuple[str, bytes]] = []
        self.resource_pack_pushes: list[dict[str, Any]] = []
        self.action_bars: list[str] = []

    def complete_configuration(
        self, echo_known_packs: bool = True, timeout: float = 10.0
    ) -> None:
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] configuration phase timed out")
            pkt_id, payload = self.recv_packet(timeout=rem)
            if pkt_id == s2.CONFIG_CB_DISCONNECT:
                r = s2.PacketReader(payload)
                reason = s2.text_component_plain(r.read_nbt_network_tag())
                raise E2EError(f"[{self.name}] ConfigDisconnect: {reason}")
            elif pkt_id == s2.CONFIG_CB_SELECT_KNOWN_PACKS:
                r = s2.PacketReader(payload)
                count = r.read_varint()
                packs = [(r.read_str(), r.read_str(), r.read_str()) for _ in range(count)]
                w = s2.PacketWriter()
                if echo_known_packs:
                    w.write_varint(len(packs))
                    for ns, pid, ver in packs:
                        w.write_str(ns)
                        w.write_str(pid)
                        w.write_str(ver)
                else:
                    w.write_varint(0)
                self.send(s2.CONFIG_SB_SELECT_KNOWN_PACKS, w.to_bytes())
            elif pkt_id == s2.CONFIG_CB_REGISTRY_DATA:
                reg_id, entries = s2.parse_registry_data(payload)
                self.registry_packets.append((reg_id, len(entries)))
                reg_map = self.registries.setdefault(reg_id, {})
                for entry_id, data in entries:
                    reg_map[entry_id] = (data is not None, data)
            elif pkt_id == s2.CONFIG_CB_UPDATE_TAGS:
                tags = s2.parse_update_tags(payload)
                self.saw_update_tags = True
                self.update_tags_count = len(tags)
            elif pkt_id == s2.CONFIG_CB_KEEP_ALIVE:
                self.send(s2.CONFIG_SB_KEEP_ALIVE, payload)
            elif pkt_id == s2.CONFIG_CB_PING:
                self.send(s2.CONFIG_SB_PONG, payload)
            elif pkt_id == s2.CONFIG_CB_FINISH_CONFIGURATION:
                if not self.registry_packets:
                    raise E2EError(f"[{self.name}] received zero RegistryData packets")
                if not self.saw_update_tags:
                    raise E2EError(f"[{self.name}] missing UpdateTags (ID 14) before FinishConfig")
                self.send(s2.CONFIG_SB_FINISH_CONFIGURATION, b"")
                return
            elif pkt_id in (
                s2.CONFIG_CB_COOKIE_REQUEST,
                s2.CONFIG_CB_CUSTOM_PAYLOAD,
                s2.CONFIG_CB_RESET_CHAT,
                s2.CONFIG_CB_UPDATE_ENABLED_FEATURES,
            ):
                continue
            else:
                raise E2EError(f"[{self.name}] unexpected Config packet id={pkt_id}")

    def send_custom_payload(self, channel: str, data: bytes) -> None:
        w = s2.PacketWriter()
        w.write_str(channel)
        w.write_bytes(data)
        self.send(PLAY_SB_CUSTOM_PAYLOAD, w.to_bytes())

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        self.raw_packets.setdefault(pkt_id, []).append(payload)
        if pkt_id == PLAY_CB_CUSTOM_PAYLOAD:
            r = s2.PacketReader(payload)
            ch = r.read_str()
            data = r.read_remaining()
            self.custom_payloads.append((ch, data))
            return
        if pkt_id == PLAY_CB_RESOURCE_PACK_PUSH:
            self.resource_pack_pushes.append(decode_resource_pack_push(payload))
            return
        if pkt_id == PLAY_CB_SET_ACTION_BAR_TEXT:
            r = s2.PacketReader(payload)
            txt = s2.text_component_plain(r.read_nbt_network_tag())
            self.action_bars.append(txt)
            return
        super().handle_play_packet(pkt_id, payload)


def wait_raw_packet(
    client: ModE2EClient,
    pkt_id: int,
    predicate: Optional[Callable[[bytes], bool]] = None,
    start_idx: int = 0,
    timeout: float = 6.0,
    desc: Optional[str] = None,
) -> bytes:
    def find_match() -> Optional[bytes]:
        pkts = client.raw_packets.get(pkt_id, [])
        for raw in pkts[start_idx:]:
            if predicate is None or predicate(raw):
                return raw
        return None

    client.pump_until(
        lambda: find_match() is not None,
        desc or f"{client.name} receives play packet id={pkt_id}",
        timeout=timeout,
    )
    found = find_match()
    assert found is not None
    return found


def wait_mod_payload(
    client: ModE2EClient,
    channel: str,
    msg_type: Optional[str] = None,
    start_idx: int = 0,
    timeout: float = 6.0,
    desc: Optional[str] = None,
) -> dict[str, Any]:
    def find_match() -> Optional[dict[str, Any]]:
        for ch, raw in client.custom_payloads[start_idx:]:
            if ch != channel:
                continue
            dec = decode_mod_payload(raw)
            if msg_type is None or dec["msg_type"] == msg_type:
                return dec
        return None

    client.pump_until(
        lambda: find_match() is not None,
        desc or f"{client.name} receives mod payload {channel!r} type={msg_type!r}",
        timeout=timeout,
    )
    found = find_match()
    assert found is not None
    return found


def http_get(url: str, timeout: float = 5.0) -> tuple[int, bytes, dict[str, str]]:
    with urllib.request.urlopen(url, timeout=timeout) as resp:
        headers = {k.lower(): v for k, v in resp.headers.items()}
        return int(resp.status), resp.read(), headers


# ---------------------------------------------------------------------------
# Build & Bundle Staging (Zero Tracked-File Mutation)
# ---------------------------------------------------------------------------


def build_blood_dylib(
    pkg_entry: str,
    output_so: str,
    cwd: str,
    blood_db: Optional[str] = None,
) -> str:
    os.makedirs(os.path.dirname(output_so), exist_ok=True)
    cmd = ["blood"]
    if blood_db:
        cmd.extend(["--db", blood_db])
    cmd.extend(
        [
            "build",
            "--release",
            "--emit",
            "dylib",
            "--state-type",
            "xb_api.HotPluginContext",
            pkg_entry,
            "-o",
            output_so,
        ]
    )
    env = os.environ.copy()
    if blood_db:
        env["BLOOD_DB"] = blood_db
    else:
        env.pop("BLOOD_DB", None)
    res = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise E2EError(f"blood build {pkg_entry} failed (rc={res.returncode}):\n{res.stdout}\n{res.stderr}")
    s3.check_dylib_exports(output_so, ("xb_plugin_on_event",))
    return output_so


def build_temp_mod_variant(
    build_root: str,
    variant_name: str,
    patch_fn: Callable[[str], str],
    output_so: str,
) -> str:
    ws = os.path.join(build_root, f"ws_{variant_name}")
    if os.path.exists(ws):
        shutil.rmtree(ws)
    os.makedirs(ws, exist_ok=True)
    with open(os.path.join(ws, "workspace.blood"), "w", encoding="utf-8") as fh:
        fh.write('Workspace {\n    members: ["pkg/*", "plugins/*"]\n}\n')
    s3.copy_blood_pkg(os.path.join(REPO_ROOT, "pkg", "xb_math"), os.path.join(ws, "pkg", "xb_math"))
    s3.copy_blood_pkg(os.path.join(REPO_ROOT, "pkg", "xb_api"), os.path.join(ws, "pkg", "xb_api"))

    src_mod = os.path.join(REPO_ROOT, "plugins", "xb_mod_example")
    dst_mod = os.path.join(ws, "plugins", "xb_mod_example")
    s3.copy_blood_pkg(src_mod, dst_mod)
    shutil.copy2(os.path.join(src_mod, "package.blood"), os.path.join(dst_mod, "package.blood"))

    main_path = os.path.join(dst_mod, "main.blood")
    with open(main_path, "r", encoding="utf-8") as fh:
        src_text = fh.read()
    with open(main_path, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(patch_fn(src_text))

    variant_db = os.path.join(build_root, f"db_{variant_name}")
    print(f"[build] building variant {variant_name} -> {output_so}")
    return build_blood_dylib("xb_mod_example.on_event", output_so, cwd=ws, blood_db=variant_db)


def stage_example_xbmod_bundle(work_dir: str, libexample_so: str) -> str:
    src_mod = os.path.join(REPO_ROOT, "plugins", "xb_mod_example")
    bundle_dir = os.path.join(work_dir, "mods", "example.xbmod")
    os.makedirs(bundle_dir, exist_ok=True)
    shutil.copy2(os.path.join(src_mod, "mod.toml"), os.path.join(bundle_dir, "mod.toml"))
    shutil.copy2(libexample_so, os.path.join(bundle_dir, "libexample.so"))
    shutil.copytree(os.path.join(src_mod, "assets"), os.path.join(bundle_dir, "assets"))
    shutil.copytree(os.path.join(src_mod, "data"), os.path.join(bundle_dir, "data"))
    return bundle_dir


def suite_1_build(build_dir: str, work_dir: str) -> dict[str, str]:
    server_bin = os.path.join(build_dir, "xbeichen")
    plugin_dir = os.path.join(work_dir, "plugins")
    variants_dir = os.path.join(work_dir, ".xbmod_cache", "variants")
    os.makedirs(plugin_dir, exist_ok=True)
    os.makedirs(variants_dir, exist_ok=True)

    # 1a. Host binary
    s2.build_xbeichen(server_bin)

    # 1b. Companion non-mod plugin (proves quarantine isolation)
    repo_db = os.environ.get("BLOOD_DB")
    demo_hot_so = os.path.join(plugin_dir, "xb_demo_hot.so")
    print(f"[build] building xb_demo_hot -> {demo_hot_so}")
    build_blood_dylib("xb_demo_hot.on_event", demo_hot_so, cwd=REPO_ROOT, blood_db=repo_db)

    # 1c. Reference mod v1 + real `.xbmod` bundle
    libexample_v1 = os.path.join(build_dir, "libexample_v1.so")
    print(f"[build] building xb_mod_example v1 -> {libexample_v1}")
    build_blood_dylib("xb_mod_example.on_event", libexample_v1, cwd=REPO_ROOT, blood_db=repo_db)
    bundle_dir = stage_example_xbmod_bundle(work_dir, libexample_v1)

    # 1d. Temp `.so` variants inside `<work_dir>/.xbmod_cache/variants/` (confined & allowed by xreload)
    v2_so = build_temp_mod_variant(
        build_dir, "v2", patch_mod_v2, os.path.join(variants_dir, "libexample_v2.so")
    )
    bad_schema_so = build_temp_mod_variant(
        build_dir,
        "bad_schema",
        patch_mod_bad_schema,
        os.path.join(variants_dir, "libexample_bad_schema.so"),
    )
    bad_health_so = build_temp_mod_variant(
        build_dir,
        "bad_health",
        patch_mod_bad_health,
        os.path.join(variants_dir, "libexample_bad_health.so"),
    )

    print("PASS [Stage 1] Built xbeichen, example.xbmod (v1), xb_demo_hot.so, and 3 temp variants")
    return {
        "server_bin": server_bin,
        "plugin_dir": plugin_dir,
        "bundle_dir": bundle_dir,
        "v2_so": v2_so,
        "bad_schema_so": bad_schema_so,
        "bad_health_so": bad_health_so,
    }


def start_server(
    server_bin: str,
    work_dir: str,
    plugin_dir: str,
    vanilla_data: Optional[str],
) -> tuple[s2.ManagedProcess, int, int]:
    cmd = [
        server_bin,
        "--bind",
        "127.0.0.1",
        "--port",
        "0",
        "--rcon-port",
        "0",
        "--rcon-password",
        DEFAULT_RCON_PASSWORD,
        "--work-dir",
        work_dir,
        "--plugin-dir",
        plugin_dir,
        "--forwarding",
        "none",
        "--view-distance",
        "2",
        "--compression",
        "256",
        "--max-players",
        "20",
        "--accept-eula",
    ]
    if vanilla_data:
        cmd.extend(["--vanilla-data", vanilla_data])
    mp = s2.ManagedProcess(cmd, ready_regex=s2.READY_RE, label="xbeichen")
    m = mp.wait_ready(timeout=25.0)
    return mp, int(m.group(1)), int(m.group(2))


# ---------------------------------------------------------------------------
# Live End-to-End Suites (Stages 2–9)
# ---------------------------------------------------------------------------


def run_live_suites(artifacts: dict[str, str], work_dir: str, vanilla_data: Optional[str]) -> None:
    mp, port, rcon_port = start_server(
        artifacts["server_bin"], work_dir, artifacts["plugin_dir"], vanilla_data
    )
    alice: Optional[ModE2EClient] = None
    rcon: Optional[s2.RconClient] = None
    try:
        # Stage 2: Live boot & Phase 1 registry freeze
        rcon = s2.RconClient("127.0.0.1", rcon_port)
        req_id, resp_id = rcon.auth(DEFAULT_RCON_PASSWORD)
        if resp_id != req_id:
            raise E2EError(f"RCON auth failed: resp_id={resp_id}, expected {req_id}")

        xmods_out = s3.assert_rcon_ok_exec(rcon, "xmods")
        kv = parse_kv_tokens(xmods_out)
        if kv.get("mods") != "1":
            raise E2EError(f"xmods expected mods=1: {xmods_out!r}")
        if kv.get("frozen") != "true":
            raise E2EError(f"xmods expected frozen=true: {xmods_out!r}")
        fp_before = kv.get("fp", "")
        if not fp_before.startswith("0x") or int(fp_before, 16) == 0:
            raise E2EError(f"xmods expected non-zero fp=<hex>: {xmods_out!r}")
        for key, minimum in (
            ("items", 1),
            ("blocks", 1),
            ("entities", 1),
            ("recipes", 1),
            ("synced", 3),
            ("channels", 1),
        ):
            val = int(kv.get(key, "0"))
            if val < minimum:
                raise E2EError(f"xmods expected {key}>={minimum}, got {val}: {xmods_out!r}")
        print(f"PASS [Stage 2] Boot & Phase 1 registry freeze ({xmods_out})")

        # Stage 3: MC 26.4.1 Configuration RegistryData verification (known-pack client)
        alice = ModE2EClient("127.0.0.1", port, "Alice")
        alice.complete_login(forwarding_secret=None)
        alice.complete_configuration(echo_known_packs=True)

        required_synced = (
            ("minecraft:worldgen/biome", "example:crimson_vale"),
            ("minecraft:enchantment", "example:blood_drain"),
            ("minecraft:damage_type", "example:blood_ritual"),
        )
        for reg_id, entry_id in required_synced:
            reg_map = alice.registries.get(reg_id, {})
            if entry_id not in reg_map:
                raise E2EError(
                    f"RegistryData {reg_id!r} missing {entry_id!r} (keys={sorted(reg_map.keys())[:10]}...)"
                )
            has_nbt, data = reg_map[entry_id]
            if not has_nbt or data is None:
                raise E2EError(
                    f"RegistryData {reg_id!r} entry {entry_id!r} expected has_nbt=True, got {has_nbt}"
                )
        print(
            "PASS [Stage 3] Configuration RegistryData verified "
            "(crimson_vale, blood_drain, blood_ritual with NBT)"
        )

        # Stage 4: Play join, resource pack push, HTTP fetch, SHA-1, ZIP, Bedrock manifest
        alice.wait_play_ready(expected_chunks=25)
        alice.pump_until(
            lambda: len(alice.resource_pack_pushes) >= 1,
            "Alice receives PLAY_CB_RESOURCE_PACK_PUSH (83)",
            timeout=6.0,
        )
        pack_push = alice.resource_pack_pushes[0]
        url_match = PACK_URL_RE.match(pack_push["url"])
        if not url_match:
            raise E2EError(f"unexpected resource pack URL: {pack_push['url']!r}")
        pack_port = int(url_match.group(1))
        url_sha1 = url_match.group(2)
        sha1_hex = pack_push["sha1"]
        if not SHA1_HEX_RE.match(sha1_hex) or sha1_hex != url_sha1:
            raise E2EError(f"resource pack SHA-1 mismatch: push={sha1_hex!r}, url={url_sha1!r}")
        if pack_push["uuid"].int == 0:
            raise E2EError("resource pack push UUID must be non-zero")

        hs_msg = wait_mod_payload(
            alice,
            MOD_HANDSHAKE_CHANNEL,
            msg_type="handshake",
            timeout=6.0,
            desc="Alice receives beichen:mod/handshake",
        )
        hs_json = json.loads(hs_msg["body"].decode("utf-8"))
        if "example" not in hs_json.get("mods", []) or MOD_CHANNEL_EXAMPLE not in hs_json.get(
            "channels", []
        ):
            raise E2EError(f"unexpected handshake payload JSON: {hs_json!r}")

        xmod_pack_out = s3.assert_rcon_ok_exec(rcon, "xmod_pack")
        pkv = parse_kv_tokens(xmod_pack_out)
        if pkv.get("sha1") != sha1_hex or pkv.get("url") != pack_push["url"]:
            raise E2EError(f"xmod_pack mismatch: out={xmod_pack_out!r}, push={pack_push!r}")

        base_http = f"http://127.0.0.1:{pack_port}"
        st_zip, zip_bytes, _ = http_get(pack_push["url"])
        if st_zip != 200:
            raise E2EError(f"GET {pack_push['url']} returned HTTP {st_zip}")
        actual_sha1 = hashlib.sha1(zip_bytes).hexdigest()
        if actual_sha1 != sha1_hex:
            raise E2EError(f"pack ZIP SHA-1 mismatch: got {actual_sha1}, expected {sha1_hex}")

        st_alias, alias_bytes, _ = http_get(f"{base_http}/pack.zip")
        if st_alias != 200 or alias_bytes != zip_bytes:
            raise E2EError(f"GET /pack.zip mismatch: status={st_alias}, len={len(alias_bytes)}")

        with zipfile.ZipFile(io.BytesIO(zip_bytes), "r") as zf:
            names = set(zf.namelist())
            required_zip_entries = (
                "pack.mcmeta",
                "assets/example/items/blood_blade.json",
                "assets/example/textures/item/blood_blade.png",
                "assets/example/models/item/blood_blade.json",
                "assets/example/models/block/blood_altar.json",
            )
            missing = [p for p in required_zip_entries if p not in names]
            if missing:
                raise E2EError(f"resource pack ZIP missing entries {missing} (found={sorted(names)})")
            mcmeta = json.loads(zf.read("pack.mcmeta").decode("utf-8"))
            if mcmeta.get("pack", {}).get("pack_format") != 55:
                raise E2EError(f"pack.mcmeta expected pack_format=55, got {mcmeta!r}")

        st_bm, bm_bytes, _ = http_get(f"{base_http}/bedrock-manifest.json")
        if st_bm != 200:
            raise E2EError(f"GET /bedrock-manifest.json returned HTTP {st_bm}")
        bm = json.loads(bm_bytes.decode("utf-8"))
        if bm.get("format_version") != 2:
            raise E2EError(f"bedrock manifest expected format_version=2: {bm!r}")
        if bm.get("header", {}).get("min_engine_version") != [1, 26, 70]:
            raise E2EError(f"bedrock manifest expected min_engine_version=[1,26,70]: {bm!r}")
        if bm.get("xbeichen_java_sha1") != sha1_hex:
            raise E2EError(f"bedrock manifest xbeichen_java_sha1 mismatch: {bm!r}")

        st_hz, hz_bytes, _ = http_get(f"{base_http}/healthz")
        if st_hz != 200 or b"ok" not in hz_bytes:
            raise E2EError(f"GET /healthz failed: status={st_hz}, body={hz_bytes!r}")

        print(
            f"PASS [Stage 4] Resource pack push + HTTP + SHA-1 ({sha1_hex[:12]}...) "
            "+ ZIP + Bedrock manifest + handshake"
        )

        # Stage 5: Custom item give/use, custom Polymer block place/interact, custom entity spawn
        slot_start = len(alice.raw_packets.get(PLAY_CB_CONTAINER_SET_SLOT, []))
        give_out = s3.assert_rcon_ok_exec(rcon, "xmod_give Alice example:blood_blade 1")
        if "Gave 1x example:blood_blade to Alice" not in give_out:
            raise E2EError(f"unexpected xmod_give output: {give_out!r}")

        def is_blood_blade_slot(raw: bytes) -> bool:
            dec = decode_custom_item_slot(raw)
            cd = dec["components"].get(COMP_CUSTOM_DATA)
            return isinstance(cd, dict) and cd.get("beichen:item_id") == "example:blood_blade"

        raw_slot = wait_raw_packet(
            alice,
            PLAY_CB_CONTAINER_SET_SLOT,
            predicate=is_blood_blade_slot,
            start_idx=slot_start,
            desc="Alice receives Blood Blade ContainerSetSlot",
        )
        slot_pkt = decode_custom_item_slot(raw_slot)
        comps = slot_pkt["components"]
        if comps.get(COMP_CUSTOM_DATA, {}).get("beichen:item_id") != "example:blood_blade":
            raise E2EError(f"missing custom_data beichen:item_id: {comps!r}")
        if comps.get(COMP_ITEM_MODEL) != "example:blood_blade":
            raise E2EError(f"missing/wrong item_model: {comps!r}")
        if 26401.0 not in comps.get(COMP_CUSTOM_MODEL_DATA, {}).get("floats", []):
            raise E2EError(f"missing/wrong custom_model_data: {comps!r}")
        if comps.get(COMP_CUSTOM_NAME) != "Blood Blade":
            raise E2EError(f"missing/wrong custom_name: {comps!r}")
        if comps.get(COMP_ENCHANTMENT_GLINT_OVERRIDE) is not True:
            raise E2EError(f"missing/wrong enchantment_glint_override: {comps!r}")

        chat_start = len(alice.play.system_chats)
        ab_start = len(alice.action_bars)
        cp_start = len(alice.custom_payloads)
        use_out = s3.assert_rcon_ok_exec(rcon, "xmod_use Alice example:blood_blade")
        if "Used custom item example:blood_blade" not in use_out:
            raise E2EError(f"unexpected xmod_use output: {use_out!r}")
        s3.wait_chat_substr(alice, "Blood Blade surged!", start_idx=chat_start, timeout=5.0)
        alice.pump_until(
            lambda: any("Blood Blade surged!" in t for t in alice.action_bars[ab_start:]),
            "Alice receives Blood Blade actionbar",
            timeout=5.0,
        )
        surge_msg = wait_mod_payload(alice, MOD_CHANNEL_EXAMPLE, msg_type="blade_surge", start_idx=cp_start)
        surge_body = json.loads(surge_msg["body"].decode("utf-8"))
        if surge_body.get("version") != "v1" or surge_body.get("uses", 0) < 1:
            raise E2EError(f"unexpected blade_surge body: {surge_body!r}")

        place_out = s3.assert_rcon_ok_exec(rcon, "xmod_place world 4 -60 4 example:blood_altar")
        if "Placed example:blood_altar" not in place_out or "note_block" not in place_out:
            raise E2EError(f"unexpected xmod_place output: {place_out!r}")

        chat_start = len(alice.play.system_chats)
        cp_start = len(alice.custom_payloads)
        int_out = s3.assert_rcon_ok_exec(rcon, "xmod_interact Alice world 4 -60 4")
        if "Interacted custom block example:blood_altar" not in int_out:
            raise E2EError(f"unexpected xmod_interact output: {int_out!r}")
        s3.wait_chat_substr(alice, "Blood Altar channeled!", start_idx=chat_start, timeout=5.0)
        pulse_msg = wait_mod_payload(alice, MOD_CHANNEL_EXAMPLE, msg_type="altar_pulse", start_idx=cp_start)
        pulse_body = json.loads(pulse_msg["body"].decode("utf-8"))
        if pulse_body.get("charges", 0) < 1:
            raise E2EError(f"unexpected altar_pulse body: {pulse_body!r}")

        ent_start = len(alice.raw_packets.get(PLAY_CB_ADD_ENTITY, []))
        spawn_out = s3.assert_rcon_ok_exec(
            rcon, "xmod_spawn sentinel:1 example:blood_sentinel world 6 -60 6"
        )
        if "Spawned example:blood_sentinel" not in spawn_out or "id=" not in spawn_out:
            raise E2EError(f"unexpected xmod_spawn output: {spawn_out!r}")
        spawned_eid = int(parse_kv_tokens(spawn_out)["id"])
        wait_raw_packet(
            alice,
            PLAY_CB_ADD_ENTITY,
            predicate=lambda raw: s2.parse_add_entity(raw)["id"] == spawned_eid,
            start_idx=ent_start,
            desc=f"Alice receives AddEntity for custom sentinel id={spawned_eid}",
        )
        print(
            "PASS [Stage 5] Custom item (give+use+components), Polymer block "
            "(place+interact), and custom entity spawn verified"
        )

        # Stage 6: Typed `beichen:mod/example` custom payload roundtrip over TCP
        cp_start = len(alice.custom_payloads)
        ping_frame = encode_mod_json_payload("ping", '{"seq":42}')
        alice.send_custom_payload(MOD_CHANNEL_EXAMPLE, ping_frame)
        pong_msg = wait_mod_payload(
            alice,
            MOD_CHANNEL_EXAMPLE,
            msg_type="pong",
            start_idx=cp_start,
            timeout=6.0,
            desc="Alice receives pong on beichen:mod/example",
        )
        if pong_msg["format"] != MOD_PAYLOAD_FMT_JSON:
            raise E2EError(f"pong expected JSON format=1, got {pong_msg['format']}")
        pong_json = json.loads(pong_msg["body"].decode("utf-8"))
        if pong_json.get("ok") is not True or pong_json.get("version") != "v1":
            raise E2EError(f"unexpected pong JSON payload: {pong_json!r}")
        print("PASS [Stage 6] Typed beichen:mod/example ping/pong roundtrip over MC 26.4.1 TCP")

        # Stage 7: Live logic `/xreload` preserving frozen registry IDs & counters
        status_v1 = s3.assert_rcon_ok_exec(rcon, "xplugin_cmd Alice bloodmod status")
        if "[BloodMod v1]" not in status_v1:
            raise E2EError(f"expected v1 status before reload, got {status_v1!r}")

        chat_start = len(alice.play.system_chats)
        reload_out = s3.assert_rcon_ok_exec(rcon, f"xreload example {artifacts['v2_so']}")
        if "Reloaded plugin example (reloads=1)" not in reload_out:
            raise E2EError(f"unexpected xreload v2 output: {reload_out!r}")
        s3.wait_chat_substr(
            alice,
            "[BloodMod v2] Hot-reloaded! reloads=1",
            start_idx=chat_start,
            timeout=5.0,
            desc="Alice receives v2 hot-reload broadcast without disconnect",
        )

        xmods_after = s3.assert_rcon_ok_exec(rcon, "xmods")
        fp_after = parse_kv_tokens(xmods_after).get("fp", "")
        if fp_after != fp_before:
            raise E2EError(f"frozen fingerprint drifted across xreload: {fp_before} -> {fp_after}")

        status_v2 = s3.assert_rcon_ok_exec(rcon, "xplugin_cmd Alice bloodmod status")
        if "[BloodMod v2]" not in status_v2:
            raise E2EError(f"expected v2 status after reload, got {status_v2!r}")
        skv = parse_kv_tokens(status_v2.split("reply=", 1)[-1])
        for cname in ("blade_uses", "altar_uses", "payload_pings"):
            if int(skv.get(cname, "0")) < 1:
                raise E2EError(f"expected preserved counter {cname}>=1 after reload: {status_v2!r}")

        # Confirm Alice's live TCP session stayed connected post-reload
        chat_start = len(alice.play.system_chats)
        s3.send_command(alice, "bloodmod status")
        s3.wait_chat_substr(
            alice,
            "[BloodMod v2] reloads=1",
            start_idx=chat_start,
            timeout=5.0,
            desc="Alice remains connected and receives /bloodmod status after reload",
        )
        print(f"PASS [Stage 7] Live /xreload v1->v2 preserved fp={fp_after} and live counters")

        # Stage 8: ABI_SCHEMA_HASH drift rejection + auto-rollback + 3-fault quarantine
        bad_schema_out = s3.assert_rcon_ok_exec(rcon, f"xreload example {artifacts['bad_schema_so']}")
        if "ABI_SCHEMA_HASH" not in bad_schema_out or "Error reloading plugin example:" not in bad_schema_out:
            raise E2EError(f"expected ABI_SCHEMA_HASH rejection diagnostic, got {bad_schema_out!r}")
        status_after_bad_schema = s3.assert_rcon_ok_exec(rcon, "xplugin_cmd Alice bloodmod status")
        if "[BloodMod v2]" not in status_after_bad_schema:
            raise E2EError(
                f"expected example to stay live on v2 after bad schema reject: {status_after_bad_schema!r}"
            )

        bad_health_out = s3.assert_rcon_ok_exec(rcon, f"xreload example {artifacts['bad_health_so']}")
        if "rolled back" not in bad_health_out.lower() or "Error reloading plugin example:" not in bad_health_out:
            raise E2EError(f"expected auto-rollback diagnostic on bad health, got {bad_health_out!r}")
        status_after_rollback = s3.assert_rcon_ok_exec(rcon, "xplugin_cmd Alice bloodmod status")
        if "[BloodMod v2]" not in status_after_rollback:
            raise E2EError(
                f"expected example to stay live on v2 after auto-rollback: {status_after_rollback!r}"
            )
        # Verify Alice stayed connected with zero drop after failed reload + auto-rollback
        chat_start = len(alice.play.system_chats)
        s3.send_command(alice, "bloodmod status")
        s3.wait_chat_substr(
            alice,
            "[BloodMod v2]",
            start_idx=chat_start,
            timeout=5.0,
            desc="Alice stays connected after auto-rollback",
        )

        # Trigger 3 faults -> automatic quarantine isolating `example`
        for attempt in range(1, 4):
            _ = s3.assert_rcon_ok_exec(rcon, "xplugin_cmd Alice bloodmod fault")
        safety_out = s3.assert_rcon_ok_exec(rcon, "xmod_safety")
        safety_kv = parse_kv_tokens(safety_out.splitlines()[0])
        if safety_kv.get("quarantined") != "1":
            raise E2EError(f"expected quarantined=1 after 3 faults, got {safety_out!r}")
        quar_status = s3.assert_rcon_ok_exec(rcon, "xplugin_cmd Alice bloodmod status")
        if "handled=false" not in quar_status:
            raise E2EError(f"expected quarantined example to ignore commands, got {quar_status!r}")
        xplugins_quar = s3.assert_rcon_ok_exec(rcon, "xplugins")
        if "example (tier=B" not in xplugins_quar or "xb_demo_hot (tier=B" not in xplugins_quar:
            raise E2EError(f"unexpected xplugins during quarantine: {xplugins_quar!r}")
        if not any(
            seg.strip().startswith("example (") and "quarantined=true" in seg
            for seg in xplugins_quar.split(";")
        ):
            raise E2EError(f"expected xplugins to mark example as quarantined=true: {xplugins_quar!r}")
        if any(
            seg.strip().startswith("xb_demo_hot (") and "quarantined=true" in seg
            for seg in xplugins_quar.split(";")
        ):
            raise E2EError(f"companion xb_demo_hot must not be quarantined: {xplugins_quar!r}")

        # Companion non-mod plugin keeps running cleanly while `example` is quarantined
        tag_out = s3.assert_rcon_ok_exec(rcon, "xplugin_cmd Alice tag")
        if "handled=true" not in tag_out or "[Arena v1] Alice tagged!" not in tag_out:
            raise E2EError(f"companion xb_demo_hot disrupted by quarantine: {tag_out!r}")

        # Recover with `xunquarantine example`
        unq_out = s3.assert_rcon_ok_exec(rcon, "xunquarantine example")
        if "Unquarantined plugin example" not in unq_out:
            raise E2EError(f"unexpected xunquarantine output: {unq_out!r}")
        safety_after = s3.assert_rcon_ok_exec(rcon, "xmod_safety")
        if parse_kv_tokens(safety_after.splitlines()[0]).get("quarantined") != "0":
            raise E2EError(f"expected quarantined=0 after xunquarantine, got {safety_after!r}")
        recovered_status = s3.assert_rcon_ok_exec(rcon, "xplugin_cmd Alice bloodmod status")
        if "handled=true" not in recovered_status or "[BloodMod v2]" not in recovered_status:
            raise E2EError(f"example did not recover after xunquarantine: {recovered_status!r}")
        print(
            "PASS [Stage 8] ABI_SCHEMA_HASH reject, health-check auto-rollback, "
            "3-fault quarantine isolation (xb_demo_hot unaffected), and xunquarantine"
        )

        # Stage 9: Clean shutdown
        rcon.exec("stop")
        rcon.close()
        rcon = None
        rc = mp.wait_exit(timeout=10.0)
        if rc != 0:
            raise E2EError(
                f"expected clean exit code 0 after RCON stop, got {rc}\nstderr:\n{mp.stderr_text()}"
            )
        print("PASS [Stage 9] Clean RCON stop shutdown (exit code 0)")
    finally:
        if rcon is not None:
            rcon.close()
        if alice is not None:
            alice.close()
        mp.stop()


# ---------------------------------------------------------------------------
# Offline Self-Test
# ---------------------------------------------------------------------------


def run_self_test() -> None:
    # 1. Typed mod payload framing roundtrip + rejection checks
    frame = encode_mod_json_payload("ping", '{"seq":42}')
    dec = decode_mod_payload(frame)
    assert dec["version"] == MOD_PAYLOAD_VERSION
    assert dec["format"] == MOD_PAYLOAD_FMT_JSON
    assert dec["msg_type"] == "ping"
    assert json.loads(dec["body"].decode("utf-8")) == {"seq": 42}

    bin_frame = encode_mod_payload("sync", MOD_PAYLOAD_FMT_BIN, b"\x01\x02\xfe")
    bdec = decode_mod_payload(bin_frame)
    assert bdec["format"] == MOD_PAYLOAD_FMT_BIN and bdec["body"] == b"\x01\x02\xfe"

    for bad in (b"", b"\x00" + frame[1:], frame[:2] + b"\x09" + frame[3:], frame + b"\x00"):
        try:
            decode_mod_payload(bad)
        except E2EError:
            pass
        else:
            raise E2EError(f"expected decode_mod_payload to reject {bad!r}")

    # 2. ResourcePackPush codec roundtrip
    pw = s2.PacketWriter()
    test_uuid = s2.offline_player_uuid("test_pack")
    test_sha1 = "a" * 40
    test_url = f"http://127.0.0.1:12345/pack/{test_sha1}.zip"
    pw.write_uuid(test_uuid)
    pw.write_str(test_url)
    pw.write_str(test_sha1)
    pw.write_bool(False)
    pw.write_bool(True)
    prompt_bytes = b"Test Pack"
    pw.write_u8(0x08)
    pw.write_u16_be(len(prompt_bytes))
    pw.write_bytes(prompt_bytes)
    pp = decode_resource_pack_push(pw.to_bytes())
    assert pp["uuid"] == test_uuid and pp["url"] == test_url and pp["sha1"] == test_sha1
    assert pp["forced"] is False and pp["prompt"] == "Test Pack"

    # 3. Custom item ContainerSetSlot codec roundtrip (all 8 components)
    sw = s2.PacketWriter()
    sw.write_varint(0)
    sw.write_varint(1)
    sw.write_i16_be(36)
    sw.write_varint(1)
    sw.write_varint(855)
    sw.write_varint(8)
    sw.write_varint(0)
    # 0: custom_data compound { beichen:item_id: "example:blood_blade" }
    sw.write_varint(COMP_CUSTOM_DATA)
    sw.write_u8(0x0A)
    k = b"beichen:item_id"
    v = b"example:blood_blade"
    sw.write_u8(0x08)
    sw.write_u16_be(len(k))
    sw.write_bytes(k)
    sw.write_u16_be(len(v))
    sw.write_bytes(v)
    sw.write_u8(0x00)
    # 1: max_stack_size
    sw.write_varint(COMP_MAX_STACK_SIZE)
    sw.write_varint(1)
    # 2: max_damage
    sw.write_varint(COMP_MAX_DAMAGE)
    sw.write_varint(2031)
    # 6: custom_name
    sw.write_varint(COMP_CUSTOM_NAME)
    nm = b"Blood Blade"
    sw.write_u8(0x08)
    sw.write_u16_be(len(nm))
    sw.write_bytes(nm)
    # 10: item_model
    sw.write_varint(COMP_ITEM_MODEL)
    sw.write_str("example:blood_blade")
    # 11: lore
    sw.write_varint(COMP_LORE)
    sw.write_varint(1)
    lore_line = b"Line 1"
    sw.write_u8(0x08)
    sw.write_u16_be(len(lore_line))
    sw.write_bytes(lore_line)
    # 17: custom_model_data
    sw.write_varint(COMP_CUSTOM_MODEL_DATA)
    sw.write_varint(1)
    sw.write_f32_be(26401.0)
    sw.write_varint(0)
    sw.write_varint(1)
    sw.write_str("example:blood_blade")
    sw.write_varint(0)
    # 21: enchantment_glint_override
    sw.write_varint(COMP_ENCHANTMENT_GLINT_OVERRIDE)
    sw.write_bool(True)
    slot_dec = decode_custom_item_slot(sw.to_bytes())
    assert slot_dec["parsed_all"] is True
    assert slot_dec["components"][COMP_CUSTOM_DATA]["beichen:item_id"] == "example:blood_blade"
    assert slot_dec["components"][COMP_ITEM_MODEL] == "example:blood_blade"
    assert slot_dec["components"][COMP_CUSTOM_MODEL_DATA]["floats"] == [26401.0]
    assert slot_dec["components"][COMP_CUSTOM_NAME] == "Blood Blade"
    assert slot_dec["components"][COMP_ENCHANTMENT_GLINT_OVERRIDE] is True

    # 4. Patcher self-test against real `plugins/xb_mod_example/main.blood` (read-only)
    example_main = os.path.join(REPO_ROOT, "plugins", "xb_mod_example", "main.blood")
    with open(example_main, "r", encoding="utf-8") as fh:
        src = fh.read()
    assert '"v2"' in patch_mod_v2(src)
    assert DRIFTED_SCHEMA_HASH_LITERAL in patch_mod_bad_schema(src)
    bh = patch_mod_bad_health(src)
    assert '"v3"' in bh and "if ctx.event_kind == xb_api.HOT_EVENT_HEALTH_CHECK {\n        return xb_api.HOT_RET_ERROR" in bh

    # 5. `parse_kv_tokens` & `mod.toml` ABI hash check
    kv = parse_kv_tokens("mods=1 frozen=true fp=0x1234 items=1")
    assert kv["mods"] == "1" and kv["frozen"] == "true" and kv["fp"] == "0x1234"
    mod_toml = os.path.join(REPO_ROOT, "plugins", "xb_mod_example", "mod.toml")
    with open(mod_toml, "rb") as fh:
        declared_hash = tomllib.load(fh)["abi_hash"]
    assert re.fullmatch(r"[a-f0-9]{16}", declared_hash)
    assert int(declared_hash, 16) != int(DRIFTED_SCHEMA_HASH_LITERAL.removesuffix("u64"), 0)

    print("PASS [self-test] Mod payload, ResourcePackPush, item components, patchers, and manifest checks")


# ---------------------------------------------------------------------------
# Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="XBeichen Pure-Blood Modding SDK E2E suite")
    ap.add_argument(
        "--vanilla-data",
        default=None,
        help="Path to vanilla-data directory (auto-detects default if present)",
    )
    ap.add_argument(
        "--self-test",
        action="store_true",
        help="Run offline codec, framing, and patcher self-tests only",
    )
    ap.add_argument(
        "--keep-tmp",
        action="store_true",
        help="Preserve temporary build/work directory for debugging",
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

    if args.keep_tmp:
        root_tmp = tempfile.mkdtemp(prefix="xb_mod_e2e_")
        print(f"[tmp] keeping temp dir: {root_tmp}")
        build_dir = os.path.join(root_tmp, "build")
        work_dir = os.path.join(root_tmp, "work")
        os.makedirs(build_dir, exist_ok=True)
        os.makedirs(work_dir, exist_ok=True)
        artifacts = suite_1_build(build_dir, work_dir)
        run_live_suites(artifacts, work_dir, vanilla_data)
    else:
        with tempfile.TemporaryDirectory(prefix="xb_mod_e2e_") as root_tmp:
            build_dir = os.path.join(root_tmp, "build")
            work_dir = os.path.join(root_tmp, "work")
            os.makedirs(build_dir, exist_ok=True)
            os.makedirs(work_dir, exist_ok=True)
            artifacts = suite_1_build(build_dir, work_dir)
            run_live_suites(artifacts, work_dir, vanilla_data)

    print("ALL MODDING SDK E2E SUITES PASSED")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except E2EError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        raise SystemExit(1)
