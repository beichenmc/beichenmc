#!/usr/bin/env python3
"""Drop-in operations end-to-end verification suite for XBeichen.

Stdlib-only, event-driven black-box suite reusing `stage2_e2e` and `stage11_e2e`
wire/RCON/process helpers against genuine compiled `xbeichen` and
`xb_discordbridge.so` artifacts.

Suites:
  1. Extractor & EULA gating (`--extract`, `--extract-eula`, `--accept-eula`,
     `--jar`, `--out`), layout/stamp/root `meta.json` validation, and live
     boot/Play from freshly extracted data (using dynamic protocol version)
  2. `--generate-config`, `--config`, `server.properties`, `server.toml` root
     precedence (`CLI > TOML > properties > defaults`), Paper YAML
     (`config/paper-global.yml`, `config/paper-world-defaults.yml`), `settings`
     log assertion, and real RCON/status/login/Play verification
  3. Live ephemeral HTTPS loopback (`openssl` SAN `discord.com` + `SSL_CERT_FILE`
     + `--http-test-loopback <port>`) with genuine `xb_discordbridge.so`:
     POST/path/SNI/Host/JSON assertions, non-blocking tick progress while the
     HTTPS response stalls, `xhttp_outbox` `status=204` redaction, TLS trust
     failure rejection, and disallowed URL rejection (zero external requests)
  4. Cold-restart access-control persistence and enforcement for `/op`, `/deop`,
     `/whitelist add/remove/on/off`, `/ban`, `/pardon`, `/ban-ip`, `/pardon-ip`,
     inspecting `ops.json`, `whitelist.json`, `banned-players.json`, and
     `banned-ips.json` on disk plus login and RCON enforcement

All temporary state lives inside a `TemporaryDirectory` under `/tmp`.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import http.server
import json
import os
import re
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402
import stage4_e2e as s4  # noqa: E402
import stage11_e2e as s11  # noqa: E402

E2EError = s2.E2EError
REPO_ROOT = s2.REPO_ROOT

# Relative sibling default avoids embedding any machine-specific home directory.
DEFAULT_JAR = os.path.normpath(
    os.path.join(
        REPO_ROOT,
        "..",
        "beichen",
        "beichenmc",
        ".vanilla-cache",
        "26.4.1",
        "server-26.4.1.jar",
    )
)
PINNED_JAR_SHA1 = "20079a472e74225dc17f924ae69eb7710b372f58"
PINNED_PROTOCOL_VERSION = 779
PINNED_VERSION_NAME = "26.4.1"
LEGACY_PROTOCOL_VERSION = 778
OPENSSL_BIN = "openssl"
DEFAULT_STALL_SECONDS = 1.5

# Synthetic test credentials and sentinel webhook tokens (never real secrets).
TEST_RCON_PASSWORD = "xb_dropin_cli_rcon"
TEST_PROPS_RCON_PASSWORD = "xb_dropin_props_rcon_wrong"
TEST_PAPER_VELOCITY_SECRET = "xb_dropin_paper_vel_secret"
TEST_WEBHOOK_ID = "123456789012345678"
TEST_WEBHOOK_TOKEN = "XbDropinFakeTok_9f8e7d6c5b4a"
TEST_TRUST_WEBHOOK_TOKEN = "XbDropinTrustTok_4d3c2b1a0f"
DISALLOWED_WEBHOOK_TOKENS = (
    "XbDropinBadHttpTok_1111",
    "XbDropinBadHostTok_2222",
    "XbDropinBadIpTok_3333",
    "XbDropinBadPortTok_4444",
    "XbDropinBadUserinfoTok_5555",
    "XbDropinBadSubdomainTok_6666",
)
ALL_WEBHOOK_TOKENS = (
    TEST_WEBHOOK_TOKEN,
    TEST_TRUST_WEBHOOK_TOKEN,
    *DISALLOWED_WEBHOOK_TOKENS,
)

COLOR_BROADCAST = 0x5865F2

SETTINGS_LOG_RE = re.compile(
    r"settings\s+"
    r"view_distance=(\d+)\s+"
    r"simulation_distance=(\d+)\s+"
    r"difficulty=(\d+)\s+"
    r"gamemode=(\d+)\s+"
    r"pvp=(true|false)\s+"
    r"online_mode=(true|false)\s+"
    r"spawn_protection=(\d+)\s+"
    r"paper_per_player_mob_spawns=(true|false|default)\s+"
    r"paper_shield_blocking_delay=(\d+|default)"
)
TPS_TICK_RE = re.compile(r"\btick=(\d+)\b")
OUTBOX_STATUS_204_RE = re.compile(r"\bstatus=204\b")
OUTBOX_STATUS_ERR_RE = re.compile(r"\bstatus=-\d+\b")

REQUIRED_EXTRACTED_FILES = (
    "meta.json",
    os.path.join("data", "meta.json"),
    os.path.join("data", "blocks.json"),
    os.path.join("data", "items.json"),
    os.path.join("data", "entities.json"),
    os.path.join("data", "entity_data.json"),
    os.path.join("data", "entity_events.json"),
    os.path.join("data", "synced_registries.json"),
    os.path.join("data", "tags.json"),
    os.path.join("data", "packets.json"),
    os.path.join("data", "registries.json"),
    os.path.join("data", "datapack_ids", "recipe.txt"),
    os.path.join("data", "recipe", "crafting_table.json"),
    os.path.join("data", "loot_table", "blocks", "stone.json"),
    os.path.join("loot", "requires_correct_tool.txt"),
    os.path.join("menu", "recipes.json"),
    os.path.join("world", "dimension_types.json"),
    "vanilla-assets-stamp.json",
    ".vanilla-assets-stamp.json",
)

PROXY_ENV_VARS = (
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
)

MAX_HTTP_BODY_BYTES = 1_048_576
OPENSSL_EXT_CONFIG = """[req]
distinguished_name = req_dn
x509_extensions = v3_ext
prompt = no

[req_dn]
CN = discord.com

[v3_ext]
basicConstraints = critical,CA:TRUE
keyUsage = critical,digitalSignature,keyEncipherment,keyCertSign
extendedKeyUsage = serverAuth
subjectAltName = DNS:discord.com
"""


# ---------------------------------------------------------------------------
# Generic Helpers (hygiene, hashing, parsing, redaction)
# ---------------------------------------------------------------------------


def redact_tokens(text: str, tokens: tuple[str, ...] = ALL_WEBHOOK_TOKENS) -> str:
    out = text
    for tok in tokens:
        if tok:
            out = out.replace(tok, "<redacted>")
    return out


def assert_no_token_leak(
    label: str,
    text: str,
    tokens: tuple[str, ...] = ALL_WEBHOOK_TOKENS,
) -> None:
    for tok in tokens:
        if tok and tok in text:
            raise E2EError(f"secret token leaked in {label} (content redacted)")


def sha1_file(path: str) -> str:
    h = hashlib.sha1()
    with open(path, "rb") as fh:
        while True:
            chunk = fh.read(65536)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest().lower()


def clean_env(extra: Optional[dict[str, str]] = None) -> dict[str, str]:
    env = os.environ.copy()
    # Never inherit an ambient legacy vanilla-data directory or HTTP proxy.
    env.pop("XBEICHEN_VANILLA_DATA", None)
    for key in PROXY_ENV_VARS:
        env.pop(key, None)
    if extra:
        env.update(extra)
    return env


def read_json_file(path: str) -> Any:
    if not os.path.isfile(path):
        raise E2EError(f"expected JSON file missing: {path}")
    with open(path, "r", encoding="utf-8") as fh:
        raw = fh.read()
    try:
        return json.loads(raw)
    except json.JSONDecodeError as exc:
        raise E2EError(f"invalid JSON in {path}: {exc}") from exc


def parse_properties_file(path: str) -> dict[str, str]:
    if not os.path.isfile(path):
        raise E2EError(f"expected properties file missing: {path}")
    out: dict[str, str] = {}
    with open(path, "r", encoding="utf-8") as fh:
        for raw_line in fh:
            line = raw_line.strip()
            if not line or line.startswith("#") or line.startswith("!"):
                continue
            sep_idx = -1
            for i, ch in enumerate(line):
                if ch in ("=", ":"):
                    sep_idx = i
                    break
            if sep_idx < 0:
                continue
            key = line[:sep_idx].strip()
            val = line[sep_idx + 1 :].strip()
            if key:
                out[key] = val
    return out


def parse_settings_log(text: str) -> Optional[dict[str, Any]]:
    m = SETTINGS_LOG_RE.search(text)
    if m is None:
        return None
    per_player_raw = m.group(8)
    shield_raw = m.group(9)
    return {
        "view_distance": int(m.group(1)),
        "simulation_distance": int(m.group(2)),
        "difficulty": int(m.group(3)),
        "gamemode": int(m.group(4)),
        "pvp": m.group(5) == "true",
        "online_mode": m.group(6) == "true",
        "spawn_protection": int(m.group(7)),
        "paper_per_player_mob_spawns": (
            "default" if per_player_raw == "default" else (per_player_raw == "true")
        ),
        "paper_shield_blocking_delay": (
            "default" if shield_raw == "default" else int(shield_raw)
        ),
        "raw": m.group(0),
    }


def read_settings_from_server(
    mp: s2.ManagedProcess,
    rcon: Optional[s2.RconClient] = None,
    timeout: float = 5.0,
) -> dict[str, Any]:
    deadline = time.monotonic() + timeout
    waiter = threading.Event()
    last_stdout = ""
    last_xlogs = ""
    while True:
        last_stdout = mp.stdout_text()
        parsed = parse_settings_log(last_stdout)
        if parsed is not None:
            return parsed
        if rcon is not None:
            try:
                last_xlogs = rcon.exec("xlogs", timeout=2.0)
            except (E2EError, OSError, TimeoutError, EOFError):
                last_xlogs = ""
            parsed = parse_settings_log(last_xlogs)
            if parsed is not None:
                return parsed
        parsed = parse_settings_log(mp.stderr_text())
        if parsed is not None:
            return parsed
        rem = deadline - time.monotonic()
        if rem <= 0:
            raise E2EError(
                "missing expected 'settings view_distance=...' log line\n"
                f"stdout:\n{redact_tokens(last_stdout)}\n"
                f"xlogs:\n{redact_tokens(last_xlogs)}\n"
                f"stderr:\n{redact_tokens(mp.stderr_text())}"
            )
        waiter.wait(timeout=min(0.1, rem))


def parse_tps_tick(tps_out: str) -> int:
    m = TPS_TICK_RE.search(tps_out)
    if m is None:
        raise E2EError(f"could not parse tick=<n> from RCON tps output: {tps_out!r}")
    return int(m.group(1))


def decode_login_disconnect_reason(raw: str) -> str:
    try:
        parsed = json.loads(raw)
    except json.JSONDecodeError:
        return raw
    return s2.text_component_plain(parsed)


def expected_chunk_count(view_distance: int) -> int:
    side = 2 * view_distance + 1
    return side * side


# ---------------------------------------------------------------------------
# Protocol-Dynamic Client & Process Helpers
# ---------------------------------------------------------------------------


class DropinClient(s11.Stage11Client):
    """Stage11Client supporting dynamic protocol version (e.g. 779) and difficulty capture."""

    def __init__(
        self,
        host: str,
        port: int,
        name: str,
        protocol_version: int = PINNED_PROTOCOL_VERSION,
        timeout: float = 10.0,
    ) -> None:
        super().__init__(host, port, name, timeout=timeout)
        self.protocol_version = protocol_version
        self.difficulty: Optional[int] = None
        self.difficulty_locked: Optional[bool] = None
        self.waiting_for_packs = False
        self.server_brand: Optional[str] = None

    def recv_packet(self, timeout: float = 5.0) -> tuple[int, bytes]:
        pkt, payload = super().recv_packet(timeout=timeout)
        if self.waiting_for_packs and pkt == s2.CONFIG_CB_CUSTOM_PAYLOAD:
            r = s2.PacketReader(payload)
            if r.read_str() == "minecraft:brand":
                self.server_brand = r.read_str()
        if self.waiting_for_packs and pkt == s2.CONFIG_CB_SELECT_KNOWN_PACKS:
            r = s2.PacketReader(payload)
            packs = [(r.read_str(), r.read_str(), r.read_str()) for _ in range(r.read_varint())]
            if ("minecraft", "core", PINNED_VERSION_NAME) not in packs:
                raise E2EError(f"server advertised the wrong core pack: {packs!r}")
            self.waiting_for_packs = False
        return pkt, payload

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        if pkt_id == s2.PLAY_CB_CHANGE_DIFFICULTY:
            r = s2.PacketReader(payload)
            self.difficulty = r.read_varint()
            self.difficulty_locked = r.read_bool()
            self.play.saw_difficulty = True
            return
        super().handle_play_packet(pkt_id, payload)

    def complete_login(
        self,
        forwarding_secret: Optional[str] = None,
        client_ip: str = "127.0.0.1",
        timeout: float = 8.0,
    ) -> dict[str, Any]:
        self.send_handshake(self.protocol_version, s2.INTENT_LOGIN)
        self.send_hello()
        staged_compression: Optional[int] = None
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] login timed out")
            pkt_id, payload = self.recv_packet(timeout=rem)
            if pkt_id == s2.LOGIN_CB_DISCONNECT:
                raw_reason = s2.PacketReader(payload).read_str(262144)
                raise E2EError(
                    f"[{self.name}] unexpected LoginDisconnect: "
                    f"{decode_login_disconnect_reason(raw_reason)}"
                )
            if pkt_id == s2.LOGIN_CB_CUSTOM_QUERY:
                r = s2.PacketReader(payload)
                msg_id = r.read_varint()
                channel = r.read_str()
                data = r.read_remaining()
                if channel != s2.VELOCITY_CHANNEL:
                    self.send_custom_query_answer(msg_id, None)
                    continue
                if forwarding_secret is None:
                    raise E2EError(
                        f"[{self.name}] server requested {s2.VELOCITY_CHANNEL} "
                        "but no forwarding secret was provided"
                    )
                req_ver = data[0] if data else 4
                signed = s2.build_modern_forwarding_payload(
                    forwarding_secret, req_ver, client_ip, self.uuid, self.name, []
                )
                self.send_custom_query_answer(msg_id, signed)
            elif pkt_id == s2.LOGIN_CB_SETUP_COMPRESSION:
                staged_compression = s2.PacketReader(payload).read_varint()
            elif pkt_id == s2.LOGIN_CB_LOGIN_FINISHED:
                info = s2.parse_login_finished(payload)
                if info["name"] != self.name:
                    raise E2EError(
                        f"[{self.name}] LoginFinished name mismatch: {info['name']!r}"
                    )
                self.uuid = info["uuid"]
                # Send LoginAcknowledged uncompressed before activating threshold.
                self.send_login_ack()
                if staged_compression is not None and staged_compression >= 0:
                    if (info["options"] & s2.CONNECTION_OPT_COMPRESSION) == 0:
                        raise E2EError(
                            f"[{self.name}] SetupCompression({staged_compression}) sent without "
                            f"CONNECTION_OPT_COMPRESSION bit in options={info['options']}"
                        )
                    self.compression_threshold = staged_compression
                return info
            elif pkt_id == s2.LOGIN_CB_KEY:
                raise E2EError(
                    f"[{self.name}] unexpected encryption request (online_mode enabled?)"
                )
            else:
                raise E2EError(f"[{self.name}] unexpected Login packet id={pkt_id}")

    def join_play(
        self,
        expected_chunks: int,
        forwarding_secret: Optional[str] = None,
        timeout: float = 12.0,
    ) -> dict[str, Any]:
        info = self.complete_login(forwarding_secret=forwarding_secret, timeout=timeout)
        self.waiting_for_packs = True
        self.complete_configuration(echo_known_packs=True, timeout=timeout)
        if self.waiting_for_packs:
            raise E2EError("missing core pack negotiation")
        self.wait_play_ready(expected_chunks=expected_chunks, timeout=timeout)
        return info


def probe_login_outcome(
    host: str,
    port: int,
    name: str,
    protocol_version: int,
    forwarding_secret: Optional[str] = None,
    answer_velocity: bool = True,
    timeout: float = 6.0,
) -> tuple[str, Any]:
    """Runs a single login attempt and classifies the server's first terminal response."""
    client = DropinClient(host, port, name, protocol_version=protocol_version, timeout=timeout)
    try:
        client.send_handshake(protocol_version, s2.INTENT_LOGIN)
        client.send_hello()
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{name}] login probe timed out")
            pkt_id, payload = client.recv_packet(timeout=rem)
            if pkt_id == s2.LOGIN_CB_DISCONNECT:
                raw = s2.PacketReader(payload).read_str(262144)
                reason = decode_login_disconnect_reason(raw)
                client.expect_eof(timeout=3.0)
                return ("disconnect", reason)
            if pkt_id == s2.LOGIN_CB_KEY:
                return ("encryption", payload)
            if pkt_id == s2.LOGIN_CB_CUSTOM_QUERY:
                r = s2.PacketReader(payload)
                msg_id = r.read_varint()
                channel = r.read_str()
                data = r.read_remaining()
                if channel != s2.VELOCITY_CHANNEL:
                    client.send_custom_query_answer(msg_id, None)
                    continue
                if not answer_velocity or forwarding_secret is None:
                    client.send_custom_query_answer(msg_id, None)
                    continue
                req_ver = data[0] if data else 4
                signed = s2.build_modern_forwarding_payload(
                    forwarding_secret, req_ver, "127.0.0.1", client.uuid, client.name, []
                )
                client.send_custom_query_answer(msg_id, signed)
            elif pkt_id == s2.LOGIN_CB_SETUP_COMPRESSION:
                continue
            elif pkt_id == s2.LOGIN_CB_LOGIN_FINISHED:
                return ("login_finished", s2.parse_login_finished(payload))
            else:
                raise E2EError(f"[{name}] unexpected login probe packet id={pkt_id}")
    finally:
        client.close()


def status_ping(
    host: str,
    port: int,
    protocol_version: int,
    timeout: float = 5.0,
) -> dict[str, Any]:
    client = DropinClient(host, port, "StatusProbe", protocol_version=protocol_version, timeout=timeout)
    try:
        client.send_handshake(protocol_version, s2.INTENT_STATUS)
        client.send(s2.STATUS_SB_STATUS_REQUEST, b"")
        pkt_id, payload = client.recv_packet(timeout=timeout)
        if pkt_id != s2.STATUS_CB_STATUS_RESPONSE:
            raise E2EError(f"expected StatusResponse (0), got {pkt_id}")
        status = json.loads(s2.PacketReader(payload).read_str())
        nonce = 987654321
        pw = s2.PacketWriter()
        pw.write_i64_be(nonce)
        client.send(s2.STATUS_SB_PING_REQUEST, pw.to_bytes())
        pkt_id, payload = client.recv_packet(timeout=timeout)
        if pkt_id != s2.STATUS_CB_PONG_RESPONSE:
            raise E2EError(f"expected PongResponse (1), got {pkt_id}")
        got = s2.PacketReader(payload).read_i64_be()
        if got != nonce:
            raise E2EError(f"Pong nonce mismatch: got {got}, expected {nonce}")
        return status
    finally:
        client.close()


def start_dropin_server(
    binary: str,
    work_dir: str,
    extra_args: Optional[list[str]] = None,
    env_extra: Optional[dict[str, str]] = None,
    vanilla_data: Optional[str] = None,
    view_distance: Optional[int] = None,
    forwarding: Optional[str] = None,
    velocity_secret: Optional[str] = None,
    rcon_port: Optional[int] = 0,
    rcon_password: Optional[str] = TEST_RCON_PASSWORD,
    accept_eula: bool = True,
    compression: Optional[int] = None,
    ready_timeout: float = 25.0,
) -> tuple[s2.ManagedProcess, int, int, str, str]:
    cmd = [
        binary,
        "--bind",
        "127.0.0.1",
        "--port",
        "0",
        "--work-dir",
        work_dir,
    ]
    if rcon_port is not None:
        cmd.extend(["--rcon-port", str(rcon_port)])
    if rcon_password is not None:
        cmd.extend(["--rcon-password", rcon_password])
    if forwarding is not None:
        cmd.extend(["--forwarding", forwarding])
    if velocity_secret is not None:
        cmd.extend(["--velocity-secret", velocity_secret])
    if vanilla_data is not None:
        cmd.extend(["--vanilla-data", vanilla_data])
    if view_distance is not None:
        cmd.extend(["--view-distance", str(view_distance)])
    if compression is not None:
        cmd.extend(["--compression", str(compression)])
    if accept_eula:
        cmd.append("--accept-eula")
    if extra_args:
        cmd.extend(extra_args)

    mp = s2.ManagedProcess(
        cmd,
        env=clean_env(env_extra),
        ready_regex=s2.READY_RE,
        label="xbeichen",
    )
    try:
        m = mp.wait_ready(timeout=ready_timeout)
    except Exception:
        mp.stop()
        raise
    return mp, int(m.group(1)), int(m.group(2)), m.group(3), m.group(4)


def stop_server_clean(
    mp: s2.ManagedProcess,
    rcon: Optional[s2.RconClient],
    rcon_password: str = TEST_RCON_PASSWORD,
    timeout: float = 10.0,
) -> None:
    own_rcon = rcon
    if own_rcon is not None:
        own_rcon.exec("stop", timeout=5.0)
        own_rcon.close()
    else:
        raise E2EError("stop_server_clean requires an authenticated RCON client")
    rc = mp.wait_exit(timeout=timeout)
    if rc != 0:
        raise E2EError(
            f"expected clean exit code 0 after RCON stop, got {rc}\n"
            f"stderr:\n{redact_tokens(mp.stderr_text())}"
        )


def connect_rcon(port: int, password: str, timeout: float = 5.0) -> s2.RconClient:
    if port <= 0:
        raise E2EError(f"invalid rcon_port={port}")
    rcon = s2.RconClient("127.0.0.1", port, timeout=timeout)
    try:
        req_id, resp_id = rcon.auth(password, timeout=timeout)
        if resp_id != req_id:
            raise E2EError(f"RCON auth failed: resp_id={resp_id}, expected {req_id}")
        return rcon
    except Exception:
        rcon.close()
        raise


def assert_rcon_rejects_password(port: int, wrong_password: str, timeout: float = 5.0) -> None:
    rcon = s2.RconClient("127.0.0.1", port, timeout=timeout)
    try:
        _, resp_id = rcon.auth(wrong_password, timeout=timeout)
        if resp_id != -1:
            raise E2EError(
                f"RCON accepted wrong password: expected resp_id=-1, got {resp_id}"
            )
    finally:
        rcon.close()


# ---------------------------------------------------------------------------
# Ephemeral OpenSSL Cert & Local HTTPS Loopback Server
# ---------------------------------------------------------------------------


def generate_self_signed_cert(
    openssl_bin: str,
    out_dir: str,
    prefix: str,
    timeout: float = 30.0,
) -> tuple[str, str]:
    os.makedirs(out_dir, exist_ok=True)
    cnf_path = os.path.join(out_dir, f"{prefix}_openssl.cnf")
    cert_path = os.path.join(out_dir, f"{prefix}_cert.pem")
    key_path = os.path.join(out_dir, f"{prefix}_key.pem")
    with open(cnf_path, "w", encoding="utf-8") as fh:
        fh.write(OPENSSL_EXT_CONFIG)

    cmd = [
        openssl_bin,
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-sha256",
        "-days",
        "1",
        "-keyout",
        key_path,
        "-out",
        cert_path,
        "-config",
        cnf_path,
        "-extensions",
        "v3_ext",
    ]
    res = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, check=False)
    if res.returncode != 0:
        raise E2EError(
            f"openssl cert generation failed (rc={res.returncode}):\n"
            f"{res.stdout}\n{res.stderr}"
        )
    os.chmod(key_path, 0o600)
    return cert_path, key_path


class LoopbackHttpsServer(http.server.ThreadingHTTPServer):
    """Ephemeral IPv4 loopback HTTPS server capturing SNI, Host, JSON, and stall timing."""

    allow_reuse_address = True
    daemon_threads = True

    def __init__(
        self,
        cert_path: str,
        key_path: str,
        stall_seconds: float = 1.5,
        response_status: int = 204,
    ) -> None:
        self.stall_seconds = stall_seconds
        self.response_status = response_status
        self.lock = threading.Lock()
        self.sni_by_peer: dict[tuple[str, int], Optional[str]] = {}
        self.requests: list[dict[str, Any]] = []
        self.tls_handshake_errors = 0
        self.first_request_event = threading.Event()
        self.release_event = threading.Event()
        self.ssl_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.ssl_ctx.minimum_version = ssl.TLSVersion.TLSv1_2
        self.ssl_ctx.load_cert_chain(certfile=cert_path, keyfile=key_path)
        self.ssl_ctx.sni_callback = self._on_sni
        self._thread: Optional[threading.Thread] = None

        super().__init__(("127.0.0.1", 0), _LoopbackHttpsHandler)
        self.port = int(self.server_address[1])

    def _on_sni(
        self,
        ssl_sock: ssl.SSLSocket,
        server_name: Optional[str],
        _ctx: ssl.SSLContext,
    ) -> None:
        try:
            peer = ssl_sock.getpeername()
        except OSError:
            return
        with self.lock:
            self.sni_by_peer[(peer[0], peer[1])] = server_name

    def get_request(self) -> tuple[Any, Any]:
        conn, addr = super().get_request()
        # Defer TLS handshake into worker thread so errors never stall accept().
        wrapped = self.ssl_ctx.wrap_socket(
            conn,
            server_side=True,
            do_handshake_on_connect=False,
        )
        return wrapped, addr

    def process_request_thread(self, request: Any, client_address: Any) -> None:
        try:
            request.settimeout(10.0)
            request.do_handshake()
        except (ssl.SSLError, OSError):
            with self.lock:
                self.tls_handshake_errors += 1
            self.shutdown_request(request)
            return
        super().process_request_thread(request, client_address)

    def handle_error(self, request: Any, client_address: Any) -> None:
        with self.lock:
            self.tls_handshake_errors += 1

    def pop_sni(self, client_address: Any) -> Optional[str]:
        key = (client_address[0], client_address[1])
        with self.lock:
            return self.sni_by_peer.pop(key, None)

    def start(self) -> None:
        self._thread = threading.Thread(
            target=self.serve_forever,
            kwargs={"poll_interval": 0.05},
            daemon=True,
        )
        self._thread.start()

    def stop(self) -> None:
        # Always unblock any stalled handler before shutting down.
        self.release_event.set()
        try:
            self.shutdown()
        finally:
            self.server_close()
            if self._thread is not None:
                self._thread.join(timeout=5.0)
                self._thread = None


class _LoopbackHttpsHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
        return

    def do_POST(self) -> None:
        srv: LoopbackHttpsServer = self.server  # type: ignore[assignment]
        received_at = time.monotonic()
        sni = srv.pop_sni(self.client_address)
        host_hdr = self.headers.get("Host")
        content_type = self.headers.get("Content-Type")
        cl_raw = self.headers.get("Content-Length")
        if cl_raw is None:
            self.send_response(411)
            self.send_header("Connection", "close")
            self.end_headers()
            return
        try:
            content_len = int(cl_raw)
        except ValueError:
            self.send_response(400)
            self.send_header("Connection", "close")
            self.end_headers()
            return
        if content_len < 0 or content_len > MAX_HTTP_BODY_BYTES:
            self.send_response(413)
            self.send_header("Connection", "close")
            self.end_headers()
            return

        raw_body = self.rfile.read(content_len) if content_len > 0 else b""
        rec: dict[str, Any] = {
            "method": self.command,
            "path": self.path,
            "sni": sni,
            "host": host_hdr,
            "content_type": content_type,
            "raw_body": raw_body,
            "received_at": received_at,
            "responded_at": None,
        }
        with srv.lock:
            srv.requests.append(rec)
        srv.first_request_event.set()

        if srv.stall_seconds > 0:
            srv.release_event.wait(timeout=srv.stall_seconds)

        responded_at = time.monotonic()
        with srv.lock:
            rec["responded_at"] = responded_at

        self.send_response(srv.response_status)
        self.send_header("Connection", "close")
        self.end_headers()


# ---------------------------------------------------------------------------
# Suite 1 — Extractor, EULA Gating, Layout/Stamp & Fresh Protocol-779 Boot
# ---------------------------------------------------------------------------


def suite_1_extractor(
    binary: str,
    jar_path: str,
    expected_jar_sha1: str,
    tmp_root: str,
) -> tuple[str, int, str]:
    if not os.path.isfile(jar_path):
        raise E2EError(f"server JAR fixture not found: {jar_path}")
    actual_sha1 = sha1_file(jar_path)
    want_sha1 = expected_jar_sha1.lower()
    if actual_sha1 != want_sha1:
        raise E2EError(
            f"fixture JAR SHA1 mismatch for {jar_path}: got {actual_sha1}, expected {want_sha1}"
        )

    # 1a. Both --extract and --extract-eula (command alias, NOT consent) require --accept-eula.
    for mode_flag in ("--extract", "--extract-eula"):
        label = mode_flag.lstrip("-")
        work_no_eula = os.path.join(tmp_root, f"{label}_no_eula_work")
        out_no_eula = os.path.join(tmp_root, f"{label}_no_eula_out")
        os.makedirs(work_no_eula, exist_ok=True)
        res_no_eula = subprocess.run(
            [binary, "--work-dir", work_no_eula, mode_flag, "--jar", jar_path, "--out", out_no_eula],
            env=clean_env(),
            capture_output=True,
            text=True,
            timeout=60.0,
            check=False,
        )
        if res_no_eula.returncode == 0:
            raise E2EError(f"expected {mode_flag} without --accept-eula to fail")
        combined_no_eula = (res_no_eula.stdout + "\n" + res_no_eula.stderr).lower()
        if "eula" not in combined_no_eula:
            raise E2EError(
                f"expected {mode_flag} without --accept-eula to mention 'eula'\n"
                f"stdout:\n{res_no_eula.stdout}\nstderr:\n{res_no_eula.stderr}"
            )
        if os.path.exists(os.path.join(out_no_eula, "meta.json")) or os.path.exists(
            os.path.join(out_no_eula, "data", "blocks.json")
        ):
            raise E2EError(f"{mode_flag} without --accept-eula emitted output files")
        eula_tpl = os.path.join(work_no_eula, "eula.txt")
        if os.path.isfile(eula_tpl):
            with open(eula_tpl, "r", encoding="utf-8") as fh:
                if "eula=true" in fh.read().lower():
                    raise E2EError(f"{mode_flag} without --accept-eula wrote eula=true")

    # 1b. Wrong JAR digest must be rejected in both --extract and --extract-eula with --accept-eula.
    bad_jar = os.path.join(tmp_root, "bad_server.jar")
    with open(bad_jar, "wb") as fh:
        fh.write(b"not-the-pinned-minecraft-server-jar")

    for mode_flag in ("--extract", "--extract-eula"):
        label = mode_flag.lstrip("-")
        work_bad = os.path.join(tmp_root, f"{label}_bad_digest_work")
        out_bad = os.path.join(tmp_root, f"{label}_bad_digest_out")
        os.makedirs(work_bad, exist_ok=True)
        res_bad = subprocess.run(
            [
                binary,
                "--work-dir",
                work_bad,
                mode_flag,
                "--accept-eula",
                "--jar",
                bad_jar,
                "--out",
                out_bad,
            ],
            env=clean_env(),
            capture_output=True,
            text=True,
            timeout=60.0,
            check=False,
        )
        if res_bad.returncode == 0:
            raise E2EError(
                f"expected {mode_flag} --accept-eula with wrong JAR digest to fail"
            )
        combined_bad = (res_bad.stdout + "\n" + res_bad.stderr).lower()
        if "eula" in combined_bad and not any(
            kw in combined_bad for kw in ("sha", "digest", "hash", "checksum", "mismatch")
        ):
            raise E2EError(
                f"{mode_flag} --accept-eula failed EULA gating instead of digest check\n"
                f"stdout:\n{res_bad.stdout}\nstderr:\n{res_bad.stderr}"
            )
        if not any(kw in combined_bad for kw in ("sha", "digest", "hash", "checksum", "mismatch")):
            raise E2EError(
                f"expected wrong-digest error to mention digest/sha/hash/checksum/mismatch "
                f"({mode_flag} --accept-eula)\n"
                f"stdout:\n{res_bad.stdout}\nstderr:\n{res_bad.stderr}"
            )
        if os.path.exists(os.path.join(out_bad, "meta.json")) or os.path.exists(
            os.path.join(out_bad, "data", "blocks.json")
        ):
            raise E2EError(f"{mode_flag} --accept-eula with wrong digest emitted output files")

    # 1c. Nonempty output directory must be refused without deleting unrelated data.
    work_nonempty = os.path.join(tmp_root, "extract_nonempty_work")
    out_nonempty = os.path.join(tmp_root, "extract_nonempty_out")
    os.makedirs(work_nonempty, exist_ok=True)
    os.makedirs(out_nonempty, exist_ok=True)
    keep_path = os.path.join(out_nonempty, "keep.txt")
    keep_sentinel = "unrelated-data-do-not-delete\n"
    with open(keep_path, "w", encoding="utf-8") as fh:
        fh.write(keep_sentinel)
    res_nonempty = subprocess.run(
        [
            binary,
            "--work-dir",
            work_nonempty,
            "--extract",
            "--accept-eula",
            "--jar",
            jar_path,
            "--out",
            out_nonempty,
        ],
        env=clean_env(),
        capture_output=True,
        text=True,
        timeout=60.0,
        check=False,
    )
    if res_nonempty.returncode == 0:
        raise E2EError("expected --extract into a nonempty output directory to fail")
    combined_nonempty = (res_nonempty.stdout + "\n" + res_nonempty.stderr).lower()
    if not any(kw in combined_nonempty for kw in ("empty", "nonempty", "non-empty", "exist", "contain", "clear")):
        raise E2EError(
            "expected nonempty output refusal message\n"
            f"stdout:\n{res_nonempty.stdout}\nstderr:\n{res_nonempty.stderr}"
        )
    if not os.path.isfile(keep_path):
        raise E2EError("nonempty output directory had unrelated file deleted")
    with open(keep_path, "r", encoding="utf-8") as fh:
        if fh.read() != keep_sentinel:
            raise E2EError("nonempty output directory modified unrelated file")
    if os.path.exists(os.path.join(out_nonempty, "meta.json")) or os.path.exists(
        os.path.join(out_nonempty, "data", "blocks.json")
    ):
        raise E2EError("--extract into nonempty output directory emitted output files")

    # 1d. Fresh --extract --accept-eula --jar <jar> --out <out>.
    work_extract = os.path.join(tmp_root, "extract_fresh_work")
    extracted_dir = os.path.join(tmp_root, "extracted_vanilla_data")
    os.makedirs(work_extract, exist_ok=True)
    started_wall = time.time()
    res_ok = subprocess.run(
        [
            binary,
            "--work-dir",
            work_extract,
            "--extract",
            "--accept-eula",
            "--jar",
            jar_path,
            "--out",
            extracted_dir,
        ],
        env=clean_env(),
        capture_output=True,
        text=True,
        timeout=300.0,
        check=False,
    )
    if res_ok.returncode != 0:
        raise E2EError(
            f"fresh --extract failed (rc={res_ok.returncode})\n"
            f"stdout:\n{res_ok.stdout}\nstderr:\n{res_ok.stderr}"
        )

    for rel in REQUIRED_EXTRACTED_FILES:
        full = os.path.join(extracted_dir, rel)
        if not os.path.isfile(full) or os.path.getsize(full) == 0:
            raise E2EError(f"missing or empty extracted artifact: {full}")

    root_meta_path = os.path.join(extracted_dir, "meta.json")
    if os.path.getmtime(root_meta_path) < started_wall - 2.0:
        raise E2EError(f"root meta.json was not freshly emitted: {root_meta_path}")
    root_meta = read_json_file(root_meta_path)
    data_meta = read_json_file(os.path.join(extracted_dir, "data", "meta.json"))
    if root_meta != data_meta:
        raise E2EError("root meta.json and data/meta.json differ")

    proto = root_meta.get("protocol_version")
    version_name = root_meta.get("name")
    if not isinstance(proto, int) or not isinstance(version_name, str) or not version_name:
        raise E2EError(f"invalid meta.json version fields: {root_meta!r}")
    if want_sha1 == PINNED_JAR_SHA1:
        if proto == LEGACY_PROTOCOL_VERSION or proto != PINNED_PROTOCOL_VERSION:
            raise E2EError(
                f"expected freshly extracted protocol_version={PINNED_PROTOCOL_VERSION} "
                f"(not legacy {LEGACY_PROTOCOL_VERSION}), got {proto!r}"
            )
        if version_name != PINNED_VERSION_NAME:
            raise E2EError(
                f"expected version name {PINNED_VERSION_NAME!r}, got {version_name!r}"
            )

    expected_stamp = {"version": version_name, "server_jar_sha1": want_sha1, "format": 2}
    for name in (".vanilla-assets-stamp.json", "vanilla-assets-stamp.json"):
        stamp_path = os.path.join(extracted_dir, name)
        if os.path.getmtime(stamp_path) < started_wall - 2.0:
            raise E2EError(f"stamp file was not freshly emitted: {stamp_path}")
        if read_json_file(stamp_path) != expected_stamp:
            raise E2EError(f"invalid version, format or server JAR SHA1 in {name}")

    # 1d. Boot and Play from freshly extracted data (never legacy vanilla-data).
    boot_work = os.path.join(tmp_root, "extract_boot_work")
    os.makedirs(boot_work, exist_ok=True)
    mp, port, rcon_port, _fwd, vd_flag = start_dropin_server(
        binary,
        boot_work,
        vanilla_data=extracted_dir,
        view_distance=2,
        compression=256,
    )
    rcon: Optional[s2.RconClient] = None
    client: Optional[DropinClient] = None
    try:
        if vd_flag != "yes":
            raise E2EError(f"expected vanilla_data=yes from freshly extracted dir, got {vd_flag!r}")
        status = status_ping("127.0.0.1", port, protocol_version=proto)
        ver = status.get("version", {})
        if ver.get("protocol") != proto:
            raise E2EError(f"status protocol mismatch: got {ver!r}, expected {proto}")
        if ver.get("name") != version_name:
            raise E2EError(f"status version name mismatch: got {ver!r}, expected {version_name!r}")

        # Unsupported old protocol must be rejected cleanly.
        outcome, reason = probe_login_outcome("127.0.0.1", port, "OldProtoProbe", 760)
        if outcome != "disconnect" or not reason:
            raise E2EError(f"expected protocol 760 disconnect, got {outcome}: {reason!r}")

        client = DropinClient("127.0.0.1", port, "ExtractPlayer", protocol_version=proto)
        client.join_play(expected_chunks=expected_chunk_count(2))
        if not client.registry_packets or not client.saw_update_tags:
            raise E2EError("freshly extracted boot missing RegistryData or UpdateTags")

        rcon = connect_rcon(rcon_port, TEST_RCON_PASSWORD)
        list_out = s11.assert_rcon_ok_exec(rcon, "list")
        if "ExtractPlayer" not in list_out:
            raise E2EError(f"expected ExtractPlayer in RCON list, got: {list_out!r}")
        _tick = parse_tps_tick(s11.assert_rcon_ok_exec(rcon, "tps"))

        client.close()
        client = None
        stop_server_clean(mp, rcon)
        rcon = None
    finally:
        if client is not None:
            client.close()
        if rcon is not None:
            rcon.close()
        mp.stop()

    print(
        f"PASS [Suite 1] Extractor EULA/--extract-eula/digest gates, layout+stamp "
        f"({os.path.basename(stamp_path)}), root meta.json (MC {version_name}/proto {proto}), "
        "and live boot/Play"
    )
    return extracted_dir, proto, version_name


# ---------------------------------------------------------------------------
# Suite 2 — Config Generation, Precedence & Paper YAML (Non-Log-Only)
# ---------------------------------------------------------------------------


def suite_2_config_and_precedence(
    binary: str,
    extracted_dir: str,
    proto: int,
    tmp_root: str,
) -> None:
    # 2a. --generate-config --work-dir <gen_dir>
    gen_dir = os.path.join(tmp_root, "cfg_gen")
    os.makedirs(gen_dir, exist_ok=True)
    res_gen = subprocess.run(
        [binary, "--generate-config", "--work-dir", gen_dir],
        env=clean_env(),
        capture_output=True,
        text=True,
        timeout=30.0,
        check=False,
    )
    if res_gen.returncode != 0:
        raise E2EError(
            f"--generate-config failed (rc={res_gen.returncode})\n"
            f"stdout:\n{res_gen.stdout}\nstderr:\n{res_gen.stderr}"
        )
    gen_props_path = os.path.join(gen_dir, "server.properties")
    gen_toml_path = os.path.join(gen_dir, "server.toml")
    gen_props = parse_properties_file(gen_props_path)
    if not gen_props:
        raise E2EError(f"generated server.properties is empty: {gen_props_path}")
    if not os.path.isfile(gen_toml_path):
        raise E2EError(f"generated server.toml missing: {gen_toml_path}")
    with open(gen_toml_path, "rb") as fh:
        gen_toml = tomllib.load(fh)
    if not gen_toml:
        raise E2EError(f"generated server.toml is empty: {gen_toml_path}")
    gen_eula = os.path.join(gen_dir, "eula.txt")
    if os.path.isfile(gen_eula):
        with open(gen_eula, "r", encoding="utf-8") as fh:
            if "eula=true" in fh.read().lower():
                raise E2EError("--generate-config must not auto-accept EULA")

    if not {"view_distance", "difficulty", "gamemode", "rcon", "forwarding"} <= gen_toml.keys():
        raise E2EError(f"generated config missing server settings: {sorted(gen_toml)}")
    if gen_props.get("white-list") != "false":
        raise E2EError("generated properties must allow first login by default")
    generated_boot = subprocess.run(
        [binary, "--work-dir", gen_dir, "--vanilla-data", extracted_dir,
         "--accept-eula", "--port", "0", "--max-ticks", "1"],
        env=clean_env(), capture_output=True, timeout=30.0, check=False,
    )
    if generated_boot.returncode or not os.path.isfile(os.path.join(gen_dir, "world", "level.dat")):
        raise E2EError("--generate-config must boot into a persistent world without --world-dir")

    with open(gen_toml_path, "a", encoding="utf-8") as fh:
        fh.write("# administrator customization\n")
    with open(gen_props_path, "a", encoding="utf-8") as fh:
        fh.write("max-players=19\n")
    def contents(path: str) -> bytes:
        with open(path, "rb") as fh:
            return fh.read()

    installed = (contents(gen_toml_path), contents(gen_props_path))
    repeat = subprocess.run(
        [binary, "--generate-config", "--work-dir", gen_dir],
        env=clean_env(), capture_output=True, timeout=30.0, check=False,
    )
    if repeat.returncode == 0 or installed != (contents(gen_toml_path), contents(gen_props_path)):
        raise E2EError("--generate-config must refuse to overwrite existing configuration")

    # 2b. Pure defaults boot (no properties, no TOML, no Paper YAML, no CLI overrides for game settings).
    defaults_dir = os.path.join(tmp_root, "cfg_defaults")
    os.makedirs(defaults_dir, exist_ok=True)
    mp, port, rcon_port, _fwd, _vd = start_dropin_server(
        binary,
        defaults_dir,
        vanilla_data=extracted_dir,
    )
    rcon: Optional[s2.RconClient] = None
    client: Optional[DropinClient] = None
    try:
        rcon = connect_rcon(rcon_port, TEST_RCON_PASSWORD)
        defaults = read_settings_from_server(mp, rcon)
        if defaults["paper_per_player_mob_spawns"] != "default":
            raise E2EError(f"expected default paper_per_player_mob_spawns, got {defaults!r}")
        if defaults["paper_shield_blocking_delay"] != "default":
            raise E2EError(f"expected default paper_shield_blocking_delay, got {defaults!r}")

        client = DropinClient("127.0.0.1", port, "DefaultPlayer", protocol_version=proto)
        client.join_play(expected_chunks=expected_chunk_count(defaults["view_distance"]))
        ld = client.play.login_data
        if ld is None:
            raise E2EError("defaults boot missing Play Login packet data")
        if ld["chunk_radius"] != defaults["view_distance"]:
            raise E2EError(
                f"defaults chunk_radius={ld['chunk_radius']} != settings view_distance={defaults['view_distance']}"
            )
        if ld["sim_distance"] != defaults["simulation_distance"]:
            raise E2EError(
                f"defaults sim_distance={ld['sim_distance']} != settings simulation_distance={defaults['simulation_distance']}"
            )
        if ld["game_type"] != defaults["gamemode"]:
            raise E2EError(
                f"defaults game_type={ld['game_type']} != settings gamemode={defaults['gamemode']}"
            )
        if client.difficulty != defaults["difficulty"]:
            raise E2EError(
                f"defaults ChangeDifficulty={client.difficulty} != settings difficulty={defaults['difficulty']}"
            )
        client.close()
        client = None
        stop_server_clean(mp, rcon)
        rcon = None
    finally:
        if client is not None:
            client.close()
        if rcon is not None:
            rcon.close()
        mp.stop()

    # 2c. Full CLI > TOML > server.properties > defaults + --config <path> + Paper YAML.
    prec_dir = os.path.join(tmp_root, "cfg_precedence")
    paper_dir = os.path.join(prec_dir, "config")
    os.makedirs(paper_dir, exist_ok=True)
    with open(os.path.join(prec_dir, "server.properties"), "w", encoding="utf-8") as fh:
        fh.write(
            "\n".join(
                [
                    "server-port=25599",
                    "view-distance=2",
                    "simulation-distance=1",
                    "difficulty=hard",
                    "gamemode=adventure",
                    "pvp=false",
                    "online-mode=true",
                    "spawn-protection=12",
                    "max-players=17",
                    "motd=PropsMOTD",
                    "level-type=minecraft:normal",
                    "hardcore=true",
                    "level-name=DropinWorld",
                    "level-seed=-7408123456789",
                    "enable-rcon=true",
                    "rcon.port=25598",
                    f"rcon.password={TEST_PROPS_RCON_PASSWORD}",
                    "",
                ]
            )
        )

    # Custom TOML lives outside work_dir to prove --config <path> is honored.
    custom_toml_path = os.path.join(tmp_root, "custom_server.toml")
    toml_lines = [
        "view_distance = 3",
        "simulation_distance = 3",
        'difficulty = "easy"',
        'gamemode = "creative"',
        "pvp = true",
        "online_mode = false",
        "max_players = 23",
        'motd = "TomlMOTD"',
        'brand = "DropinBrand"',
        'level_type = "minecraft:flat"',
        "hardcore = false",
        "max_connections = 24",
        "",
    ]
    with open(custom_toml_path, "w", encoding="utf-8") as fh:
        fh.write("\n".join(toml_lines))

    with open(os.path.join(paper_dir, "paper-global.yml"), "w", encoding="utf-8") as fh:
        fh.write(
            "proxies:\n"
            "  velocity:\n"
            "    enabled: true\n"
            f'    secret: "{TEST_PAPER_VELOCITY_SECRET}"\n'
        )
    with open(os.path.join(paper_dir, "paper-world-defaults.yml"), "w", encoding="utf-8") as fh:
        fh.write(
            "entities:\n"
            "  spawning:\n"
            "    per-player-mob-spawns: false\n"
            "misc:\n"
            "  shield-blocking-delay: 9\n"
        )

    mp, port, rcon_port, fwd_mode, _vd = start_dropin_server(
        binary,
        prec_dir,
        extra_args=["--config", custom_toml_path],
        vanilla_data=extracted_dir,
        view_distance=5,
        compression=256,
        rcon_port=0,
        rcon_password=TEST_RCON_PASSWORD,
    )
    rcon = None
    client = None
    try:
        if fwd_mode != "modern":
            raise E2EError(
                f"expected Paper YAML to enable forwarding=modern, got {fwd_mode!r}"
            )
        assert_rcon_rejects_password(rcon_port, TEST_PROPS_RCON_PASSWORD)
        rcon = connect_rcon(rcon_port, TEST_RCON_PASSWORD)

        got = read_settings_from_server(mp, rcon)
        expected = {
            "view_distance": 5,
            "simulation_distance": 3,
            "difficulty": 1,
            "gamemode": 1,
            "pvp": True,
            "online_mode": False,
            "spawn_protection": 12,
            "paper_per_player_mob_spawns": False,
            "paper_shield_blocking_delay": 9,
        }
        for key, want in expected.items():
            if got[key] != want:
                raise E2EError(
                    f"precedence mismatch for {key}: got {got[key]!r}, expected {want!r} "
                    f"(line={got['raw']!r})"
                )

        # Status ping verifies TOML max_players and motd over server.properties.
        status = status_ping("127.0.0.1", port, protocol_version=proto)
        if status.get("players", {}).get("max") != 23:
            raise E2EError(f"expected status players.max=23, got {status!r}")
        desc_plain = s2.text_component_plain(status.get("description"))
        if "TomlMOTD" not in desc_plain:
            raise E2EError(f"expected status motd 'TomlMOTD', got {desc_plain!r}")

        # Paper Velocity secret must actually be enforced on login.
        bad_vel_out, bad_vel_reason = probe_login_outcome(
            "127.0.0.1",
            port,
            "WrongPaperSec",
            protocol_version=proto,
            forwarding_secret="wrong-secret-value",
        )
        if bad_vel_out != "disconnect" or not bad_vel_reason:
            raise E2EError(
                f"expected wrong Paper velocity secret disconnect, got {bad_vel_out}: {bad_vel_reason!r}"
            )
        no_vel_out, no_vel_reason = probe_login_outcome(
            "127.0.0.1",
            port,
            "NoPaperSec",
            protocol_version=proto,
            answer_velocity=False,
        )
        if no_vel_out != "disconnect" or not no_vel_reason:
            raise E2EError(
                f"expected missing velocity answer disconnect, got {no_vel_out}: {no_vel_reason!r}"
            )

        # Positive join verifies Play Login & ChangeDifficulty packets match precedence.
        client = DropinClient("127.0.0.1", port, "PrecPlayer", protocol_version=proto)
        client.join_play(
            expected_chunks=expected_chunk_count(5),
            forwarding_secret=TEST_PAPER_VELOCITY_SECRET,
        )
        ld = client.play.login_data
        if ld is None:
            raise E2EError("precedence boot missing Play Login packet data")
        if ld["chunk_radius"] != 5:
            raise E2EError(f"expected Login.chunk_radius=5 (CLI), got {ld['chunk_radius']}")
        if ld["sim_distance"] != 3:
            raise E2EError(f"expected Login.sim_distance=3 (TOML), got {ld['sim_distance']}")
        if ld["game_type"] != 1:
            raise E2EError(f"expected Login.game_type=1 (creative/TOML), got {ld['game_type']}")
        if ld["hardcore"] or client.server_brand != "DropinBrand":
            raise E2EError(f"invalid Play hardcore={ld['hardcore']} or server brand={client.server_brand!r}")
        if ld["max_players"] != 23:
            raise E2EError(f"expected Login.max_players=23 (TOML), got {ld['max_players']}")
        if client.difficulty != 1:
            raise E2EError(f"expected ChangeDifficulty=1 (easy/TOML), got {client.difficulty}")

        seed_out = s11.assert_rcon_ok_exec(rcon, "seed")
        if "[-7408123456789]" not in seed_out:
            raise E2EError(f"server.properties level-seed did not reach the live world: {seed_out!r}")
        list_out = s11.assert_rcon_ok_exec(rcon, "list")
        if "max of 23" not in list_out or "PrecPlayer" not in list_out:
            raise E2EError(f"unexpected RCON list output for max_players=23: {list_out!r}")

        client.close()
        client = None
        stop_server_clean(mp, rcon)
        rcon = None
    finally:
        if client is not None:
            client.close()
        if rcon is not None:
            rcon.close()
        mp.stop()

    with gzip.open(os.path.join(prec_dir, "DropinWorld", "level.dat"), "rb") as fh:
        _, level = s4.read_named_nbt(fh.read())
    if level["Data"]["LevelName"] != "DropinWorld":
        raise E2EError("level-name must set both the world folder and new level.dat LevelName")

    # 2d. Verify properties > defaults for online_mode=true and pvp=false with safe login behavior.
    props_only_dir = os.path.join(tmp_root, "cfg_props_only")
    os.makedirs(props_only_dir, exist_ok=True)
    with open(os.path.join(props_only_dir, "server.properties"), "w", encoding="utf-8") as fh:
        fh.write("online-mode=true\npvp=false\n")

    standalone = subprocess.run(
        [binary, "--work-dir", props_only_dir, "--accept-eula", "--port", "0", "--max-ticks", "1"],
        env=clean_env(), capture_output=True, text=True, timeout=20.0, check=False,
    )
    if standalone.returncode == 0 or "online_mode" not in standalone.stderr:
        raise E2EError("standalone online-mode must fail closed with actionable proxy instructions")

    # A CLI secret takes precedence even if a lower-precedence secret is not mounted here.
    with open(os.path.join(props_only_dir, "server.toml"), "w", encoding="utf-8") as fh:
        fh.write('forwarding = { velocity_secret_file = "not-mounted.secret" }\n')
    secret_path = os.path.join(props_only_dir, "oversize.secret")
    with open(secret_path, "wb") as fh:
        fh.write(b"x" * 65537)
    bad_secret = subprocess.run(
        [binary, "--work-dir", props_only_dir, "--accept-eula", "--port", "0",
         "--velocity-secret-file", secret_path, "--max-ticks", "1"],
        env=clean_env(), capture_output=True, timeout=10.0, check=False,
    )
    if not bad_secret.returncode or b"--velocity-secret-file" not in bad_secret.stderr:
        raise E2EError("explicit unbounded secret file accepted or misdiagnosed")
    if b"x" * 32 in bad_secret.stdout + bad_secret.stderr:
        raise E2EError("rejected secret appeared in process output")
    mp, port, rcon_port, _fwd, _vd = start_dropin_server(
        binary,
        props_only_dir,
        vanilla_data=extracted_dir,
        view_distance=2,
        forwarding="modern",
        velocity_secret=TEST_PAPER_VELOCITY_SECRET,
    )
    rcon = None
    try:
        rcon = connect_rcon(rcon_port, TEST_RCON_PASSWORD)
        props_only = read_settings_from_server(mp, rcon)
        if props_only["online_mode"] is not True:
            raise E2EError(f"expected online_mode=true from properties, got {props_only!r}")
        if props_only["pvp"] is not False:
            raise E2EError(f"expected pvp=false from properties, got {props_only!r}")

        outcome, payload = probe_login_outcome(
            "127.0.0.1",
            port,
            "OnlineCheck",
            protocol_version=proto,
        )
        if outcome != "disconnect" or "proxy" not in str(payload).lower():
            raise E2EError(f"online-mode permitted or misclassified unsigned login: {outcome} {payload!r}")
        outcome, payload = probe_login_outcome(
            "127.0.0.1", port, "OnlineCheck", protocol_version=proto,
            forwarding_secret=TEST_PAPER_VELOCITY_SECRET,
        )
        if outcome != "login_finished" or payload["name"] != "OnlineCheck":
            raise E2EError(f"online-mode rejected signed identity: {outcome} {payload!r}")
        stop_server_clean(mp, rcon)
        rcon = None
    finally:
        if rcon is not None:
            rcon.close()
        mp.stop()

    print(
        "PASS [Suite 2] --generate-config, --config, CLI > TOML > properties > defaults, "
        "Paper YAML Velocity+spawning+shield delay, settings log, RCON/status/login/Play verified"
    )


# ---------------------------------------------------------------------------
# Suite 3 — Live Local HTTPS Loopback + xb_discordbridge + Stall + Trust
# ---------------------------------------------------------------------------


def wait_outbox_condition(
    rcon: s2.RconClient,
    predicate: Any,
    desc: str,
    timeout: float = 10.0,
) -> str:
    deadline = time.monotonic() + timeout
    waiter = threading.Event()
    last = ""
    while True:
        last = s11.assert_rcon_ok_exec(rcon, "xhttp_outbox")
        assert_no_token_leak("xhttp_outbox", last)
        if predicate(last):
            return last
        rem = deadline - time.monotonic()
        if rem <= 0:
            raise E2EError(
                f"timed out waiting for xhttp_outbox condition ({desc}); "
                f"last={redact_tokens(last)!r}"
            )
        waiter.wait(timeout=min(0.1, rem))


def outbox_status_204_lines(outbox: str) -> list[str]:
    return [
        line
        for line in outbox.splitlines()
        if "host=discord.com allowed=true" in line
        and "<redacted>" in line
        and OUTBOX_STATUS_204_RE.search(line) is not None
    ]


def outbox_status_error_lines(outbox: str) -> list[str]:
    return [
        line
        for line in outbox.splitlines()
        if "host=discord.com" in line
        and "<redacted>" in line
        and OUTBOX_STATUS_ERR_RE.search(line) is not None
    ]


def suite_3_https_discordbridge(
    binary: str,
    plugin_path: str,
    extracted_dir: str,
    proto: int,
    openssl_bin: str,
    stall_seconds: float,
    tmp_root: str,
) -> None:
    if not os.path.isfile(plugin_path):
        raise E2EError(f"xb_discordbridge plugin .so not found: {plugin_path}")

    certs_dir = os.path.join(tmp_root, "certs")
    trusted_cert, trusted_key = generate_self_signed_cert(openssl_bin, certs_dir, "trusted")
    untrusted_cert, untrusted_key = generate_self_signed_cert(openssl_bin, certs_dir, "untrusted")

    stall_cap = max(stall_seconds, 4.0)
    trusted_srv = LoopbackHttpsServer(
        trusted_cert,
        trusted_key,
        stall_seconds=stall_cap,
        response_status=204,
    )
    untrusted_srv = LoopbackHttpsServer(
        untrusted_cert,
        untrusted_key,
        stall_seconds=0.0,
        response_status=204,
    )

    trusted_srv.start()
    untrusted_srv.start()
    try:
        # 3a. Positive delivery + non-blocking stall + redaction + disallowed URL rejection.
        work_ok = os.path.join(tmp_root, "https_ok_work")
        os.makedirs(work_ok, exist_ok=True)
        mp, port, rcon_port, _fwd, _vd = start_dropin_server(
            binary,
            work_ok,
            extra_args=[
                "--plugin",
                f"xb_discordbridge={plugin_path}",
                "--http-test-loopback",
                str(trusted_srv.port),
            ],
            env_extra={"SSL_CERT_FILE": trusted_cert},
            vanilla_data=extracted_dir,
            view_distance=2,
            compression=256,
        )
        rcon: Optional[s2.RconClient] = None
        client: Optional[DropinClient] = None
        try:
            rcon = connect_rcon(rcon_port, TEST_RCON_PASSWORD)
            xplugins_out = s11.assert_rcon_ok_exec(rcon, "xplugins")
            if "xb_discordbridge (tier=B" not in xplugins_out:
                raise E2EError(f"xb_discordbridge not loaded as tier=B: {xplugins_out!r}")

            client = DropinClient("127.0.0.1", port, "DiscordTester", protocol_version=proto)
            client.join_play(expected_chunks=expected_chunk_count(2))
            s11.assert_rcon_ok_exec(rcon, "op DiscordTester")

            webhook_path = f"/api/webhooks/{TEST_WEBHOOK_ID}/{TEST_WEBHOOK_TOKEN}"
            webhook_url = f"https://discord.com{webhook_path}"
            wh_idx = len(client.play.system_chats)
            s11.send_command(client, f"/discord webhook {webhook_url}")
            wh_reply = s11.wait_chat_substr(client, "<redacted>", start_idx=wh_idx, timeout=6.0)
            assert_no_token_leak("webhook command reply", wh_reply)

            tick_before = parse_tps_tick(s11.assert_rcon_ok_exec(rcon, "tps"))
            broadcast_msg = "Dropin live HTTPS loopback broadcast"
            bcast_idx = len(client.play.system_chats)
            bcast_sent_at = time.monotonic()
            s11.send_command(client, f"/discord broadcast {broadcast_msg}")
            bcast_reply = s11.wait_chat_substr(
                client, "Broadcast queued", start_idx=bcast_idx, timeout=6.0
            )
            bcast_reply_ms = (time.monotonic() - bcast_sent_at) * 1000.0
            if bcast_reply_ms >= max(stall_seconds * 1000.0, 1000.0):
                raise E2EError(
                    f"/discord broadcast reply blocked for {bcast_reply_ms:.1f}ms"
                )
            assert_no_token_leak("broadcast command reply", bcast_reply)

            if not trusted_srv.first_request_event.wait(timeout=8.0):
                outbox_dbg = s11.assert_rcon_ok_exec(rcon, "xhttp_outbox")
                raise E2EError(
                    "local HTTPS loopback did not receive webhook POST\n"
                    f"xhttp_outbox:\n{redact_tokens(outbox_dbg)}"
                )

            # While HTTPS response is stalled, tick loop and RCON must keep advancing promptly.
            stall_obs_start = time.monotonic()
            tick_at_arrival = parse_tps_tick(s11.assert_rcon_ok_exec(rcon, "tps"))
            target_tick = tick_at_arrival + 5
            min_stall_elapsed = min(stall_seconds, 0.5)
            max_rcon_rtt = 0.0
            tick_during_stall = tick_at_arrival
            poll_wait = threading.Event()
            stall_deadline = stall_obs_start + min(stall_cap - 0.25, max(stall_seconds + 1.0, 2.0))
            while True:
                t_call = time.monotonic()
                tick_during_stall = parse_tps_tick(s11.assert_rcon_ok_exec(rcon, "tps"))
                max_rcon_rtt = max(max_rcon_rtt, time.monotonic() - t_call)
                elapsed_stall = time.monotonic() - stall_obs_start
                if tick_during_stall >= target_tick and elapsed_stall >= min_stall_elapsed:
                    break
                if time.monotonic() >= stall_deadline:
                    raise E2EError(
                        "server tick loop did not advance while HTTPS POST was stalled: "
                        f"before={tick_before}, arrival={tick_at_arrival}, "
                        f"during={tick_during_stall}, elapsed={elapsed_stall:.2f}s"
                    )
                poll_wait.wait(timeout=0.05)

            if max_rcon_rtt >= 1.0:
                raise E2EError(
                    f"RCON stalled during HTTPS response delay: max_rtt={max_rcon_rtt:.3f}s"
                )

            # Release the stalled 204 response.
            trusted_srv.release_event.set()

            with trusted_srv.lock:
                if len(trusted_srv.requests) != 1:
                    raise E2EError(
                        f"expected 1 POST to trusted loopback, got {len(trusted_srv.requests)}"
                    )
                req = dict(trusted_srv.requests[0])

            if req["method"] != "POST":
                raise E2EError(f"expected HTTP POST, got {req['method']!r}")
            if req["path"] != webhook_path:
                raise E2EError("captured HTTPS request path did not match configured webhook path")
            if req["sni"] != "discord.com":
                raise E2EError(f"expected TLS SNI 'discord.com', got {req['sni']!r}")
            host_val = (req["host"] or "").lower()
            if host_val not in ("discord.com", "discord.com:443"):
                raise E2EError(f"expected Host header 'discord.com', got {req['host']!r}")
            ctype = (req["content_type"] or "").lower()
            if "application/json" not in ctype:
                raise E2EError(f"expected JSON Content-Type, got {req['content_type']!r}")
            try:
                body_json = json.loads(req["raw_body"].decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                raise E2EError(f"captured POST body is not valid JSON: {exc}") from exc
            if body_json.get("username") != "Server":
                raise E2EError(f"unexpected webhook JSON username: {body_json!r}")
            if body_json.get("allowed_mentions") != {"parse": []}:
                raise E2EError(f"unexpected allowed_mentions: {body_json!r}")
            embeds = body_json.get("embeds")
            if not isinstance(embeds, list) or len(embeds) != 1:
                raise E2EError(f"expected single embed in webhook JSON: {body_json!r}")
            if broadcast_msg not in str(embeds[0].get("description", "")):
                raise E2EError(f"webhook embed missing broadcast message: {body_json!r}")
            if embeds[0].get("color") != COLOR_BROADCAST:
                raise E2EError(
                    f"expected embed color {COLOR_BROADCAST}, got {embeds[0].get('color')!r}"
                )

            http_out = wait_outbox_condition(
                rcon,
                lambda txt: len(outbox_status_204_lines(txt)) >= 1,
                "completed redacted host=discord.com allowed=true status=204 row",
                timeout=8.0,
            )
            http_204_total = sum(
                1 for line in http_out.splitlines() if OUTBOX_STATUS_204_RE.search(line)
            )
            if http_204_total != 1 or len(outbox_status_204_lines(http_out)) != 1:
                raise E2EError(
                    f"expected exactly 1 completed HTTP 204 row in xhttp_outbox: "
                    f"{redact_tokens(http_out)!r}"
                )

            # Hostile/disallowed URLs must be denied without leaking tokens or sending any POST.
            disallowed_urls = (
                f"http://discord.com/api/webhooks/{TEST_WEBHOOK_ID}/{DISALLOWED_WEBHOOK_TOKENS[0]}",
                f"https://evil.example.com/api/webhooks/{TEST_WEBHOOK_ID}/{DISALLOWED_WEBHOOK_TOKENS[1]}",
                f"https://127.0.0.1/api/webhooks/{TEST_WEBHOOK_ID}/{DISALLOWED_WEBHOOK_TOKENS[2]}",
                f"https://discord.com:8443/api/webhooks/{TEST_WEBHOOK_ID}/{DISALLOWED_WEBHOOK_TOKENS[3]}",
                f"https://user:pass@discord.com/api/webhooks/{TEST_WEBHOOK_ID}/{DISALLOWED_WEBHOOK_TOKENS[4]}",
                f"https://canary.discord.com/api/webhooks/{TEST_WEBHOOK_ID}/{DISALLOWED_WEBHOOK_TOKENS[5]}",
            )
            for bad_url in disallowed_urls:
                idx = len(client.play.system_chats)
                s11.send_command(client, f"/discord webhook {bad_url}")
                reply = s11.wait_chat_substr(
                    client, "Invalid webhook URL", start_idx=idx, timeout=6.0
                )
                assert_no_token_leak("disallowed webhook reply", reply)

            with trusted_srv.lock:
                if len(trusted_srv.requests) != 1:
                    raise E2EError(
                        f"disallowed URL checks triggered unexpected loopback requests: "
                        f"{len(trusted_srv.requests)}"
                    )

            http_out_after = s11.assert_rcon_ok_exec(rcon, "xhttp_outbox")
            after_204_total = sum(
                1 for line in http_out_after.splitlines() if OUTBOX_STATUS_204_RE.search(line)
            )
            if after_204_total != 1 or len(outbox_status_204_lines(http_out_after)) != 1:
                raise E2EError(
                    f"expected exactly 1 completed HTTP 204 row after hostile URL checks: "
                    f"{redact_tokens(http_out_after)!r}"
                )
            if outbox_status_error_lines(http_out_after):
                raise E2EError(
                    f"unexpected completed error status after hostile URL checks: "
                    f"{redact_tokens(http_out_after)!r}"
                )

            xlogs = s11.assert_rcon_ok_exec(rcon, "xlogs")
            assert_no_token_leak("xhttp_outbox final", http_out)
            assert_no_token_leak("xhttp_outbox after hostile URLs", http_out_after)
            assert_no_token_leak("server xlogs", xlogs)
            assert_no_token_leak("server stdout", mp.stdout_text())
            assert_no_token_leak("server stderr", mp.stderr_text())

            client.close()
            client = None
            stop_server_clean(mp, rcon)
            rcon = None
        finally:
            trusted_srv.release_event.set()
            if client is not None:
                client.close()
            if rcon is not None:
                rcon.close()
            mp.stop()

        # 3b. Untrusted TLS cert must fail verification before sending POST body.
        work_trust = os.path.join(tmp_root, "https_untrusted_work")
        os.makedirs(work_trust, exist_ok=True)
        mp2, port2, rcon_port2, _fwd2, _vd2 = start_dropin_server(
            binary,
            work_trust,
            extra_args=[
                "--plugin",
                f"xb_discordbridge={plugin_path}",
                "--http-test-loopback",
                str(untrusted_srv.port),
            ],
            env_extra={"SSL_CERT_FILE": trusted_cert},
            vanilla_data=extracted_dir,
            view_distance=2,
            compression=256,
        )
        rcon2: Optional[s2.RconClient] = None
        client2: Optional[DropinClient] = None
        try:
            rcon2 = connect_rcon(rcon_port2, TEST_RCON_PASSWORD)
            client2 = DropinClient("127.0.0.1", port2, "TrustTester", protocol_version=proto)
            client2.join_play(expected_chunks=expected_chunk_count(2))
            s11.assert_rcon_ok_exec(rcon2, "op TrustTester")

            trust_url = f"https://discord.com/api/webhooks/{TEST_WEBHOOK_ID}/{TEST_TRUST_WEBHOOK_TOKEN}"
            idx = len(client2.play.system_chats)
            s11.send_command(client2, f"/discord webhook {trust_url}")
            reply = s11.wait_chat_substr(client2, "<redacted>", start_idx=idx, timeout=6.0)
            assert_no_token_leak("trust-test webhook reply", reply)

            idx = len(client2.play.system_chats)
            s11.send_command(client2, "/discord broadcast Untrusted cert probe")
            s11.wait_chat_substr(client2, "Broadcast queued", start_idx=idx, timeout=6.0)

            outbox_trust = wait_outbox_condition(
                rcon2,
                lambda txt: len(outbox_status_error_lines(txt)) >= 1,
                "completed error status=-... row for untrusted TLS cert",
                timeout=10.0,
            )
            if any(OUTBOX_STATUS_204_RE.search(line) for line in outbox_trust.splitlines()):
                raise E2EError(
                    f"untrusted TLS certificate unexpectedly succeeded with status=204: "
                    f"{redact_tokens(outbox_trust)!r}"
                )
            with untrusted_srv.lock:
                if untrusted_srv.requests:
                    raise E2EError(
                        "untrusted TLS server received an HTTP POST body despite untrusted cert"
                    )
                if untrusted_srv.tls_handshake_errors == 0:
                    raise E2EError(
                        "expected untrusted TLS server to record a rejected handshake"
                    )

            assert_no_token_leak("trust-test xhttp_outbox", outbox_trust)
            assert_no_token_leak("trust-test xlogs", s11.assert_rcon_ok_exec(rcon2, "xlogs"))
            assert_no_token_leak("trust-test stdout", mp2.stdout_text())
            assert_no_token_leak("trust-test stderr", mp2.stderr_text())

            client2.close()
            client2 = None
            stop_server_clean(mp2, rcon2)
            rcon2 = None
        finally:
            if client2 is not None:
                client2.close()
            if rcon2 is not None:
                rcon2.close()
            mp2.stop()
    finally:
        trusted_srv.stop()
        untrusted_srv.stop()

    print(
        f"PASS [Suite 3] Live HTTPS loopback (SAN=discord.com, SSL_CERT_FILE), "
        f"non-blocking stall (ticks advanced {tick_at_arrival}->{tick_during_stall}, "
        f"max_rcon_rtt={max_rcon_rtt * 1000.0:.1f}ms), status=204 redaction, "
        "TLS trust failure & disallowed URL rejection"
    )


# ---------------------------------------------------------------------------
# Suite 4 — Cold-Restart Access Control & 4 JSON Stores
# ---------------------------------------------------------------------------


def _assert_json_list(path: str) -> list[dict[str, Any]]:
    data = read_json_file(path)
    if not isinstance(data, list):
        raise E2EError(f"expected JSON array in {path}, got {type(data).__name__}")
    for idx, item in enumerate(data):
        if not isinstance(item, dict):
            raise E2EError(f"expected JSON object at {path}[{idx}], got {type(item).__name__}")
    return data


def _find_by_name(entries: list[dict[str, Any]], name: str) -> Optional[dict[str, Any]]:
    low = name.lower()
    for e in entries:
        if str(e.get("name", "")).lower() == low:
            return e
    return None


def _assert_op_state(client: DropinClient, expected_op: bool, label: str) -> None:
    idx = len(client.play.system_chats)
    s11.send_command(client, "/whitelist list")
    if expected_op:
        reply = s11.wait_chat_substr(client, "whitelisted player(s):", start_idx=idx, timeout=6.0, desc=label)
        if "WhiteUser" not in reply:
            raise E2EError(f"{label}: operator did not see the saved whitelist: {reply!r}")
    else:
        # The command tree hides privileged roots from non-operators.
        s11.wait_chat_substr(
            client, "Unknown or incomplete command", start_idx=idx, timeout=6.0, desc=label,
        )
        if any("whitelisted player(s):" in text for text, _ in client.play.system_chats[idx:]):
            raise E2EError(f"{label}: non-operator received the whitelist")


def suite_4_cold_restart_access_control(
    binary: str,
    extracted_dir: str,
    proto: int,
    tmp_root: str,
) -> None:
    ac_dir = os.path.join(tmp_root, "ac_work")
    os.makedirs(ac_dir, exist_ok=True)
    vd_chunks = expected_chunk_count(2)

    ops_path = os.path.join(ac_dir, "ops.json")
    wl_path = os.path.join(ac_dir, "whitelist.json")
    bp_path = os.path.join(ac_dir, "banned-players.json")
    bi_path = os.path.join(ac_dir, "banned-ips.json")
    props_path = os.path.join(ac_dir, "server.properties")

    op_uuid = str(s2.offline_player_uuid("OpUser"))
    white_uuid = str(s2.offline_player_uuid("WhiteUser"))
    ban_uuid = str(s2.offline_player_uuid("BanUser"))

    # Boot 1: Seed /op, /whitelist add/remove/on, /ban.
    mp, _port, rcon_port, _fwd, _vd = start_dropin_server(
        binary,
        ac_dir,
        vanilla_data=extracted_dir,
        view_distance=2,
        compression=256,
    )
    rcon: Optional[s2.RconClient] = None
    try:
        rcon = connect_rcon(rcon_port, TEST_RCON_PASSWORD)
        out = s11.assert_rcon_ok_exec(rcon, "op OpUser")
        if "Made OpUser a server operator" not in out:
            raise E2EError(f"unexpected op OpUser reply: {out!r}")

        out = s11.assert_rcon_ok_exec(rcon, "whitelist add WhiteUser")
        if "Added WhiteUser to the whitelist" not in out:
            raise E2EError(f"unexpected whitelist add WhiteUser reply: {out!r}")

        out = s11.assert_rcon_ok_exec(rcon, "whitelist add TempWhite")
        if "Added TempWhite to the whitelist" not in out:
            raise E2EError(f"unexpected whitelist add TempWhite reply: {out!r}")

        out = s11.assert_rcon_ok_exec(rcon, "whitelist remove TempWhite")
        if "Removed TempWhite from the whitelist" not in out:
            raise E2EError(f"unexpected whitelist remove TempWhite reply: {out!r}")

        out = s11.assert_rcon_ok_exec(rcon, "whitelist on")
        if "Whitelist is now turned on" not in out:
            raise E2EError(f"unexpected whitelist on reply: {out!r}")

        out = s11.assert_rcon_ok_exec(rcon, "ban BanUser DropinBanReason")
        if "Banned BanUser" not in out:
            raise E2EError(f"unexpected ban BanUser reply: {out!r}")

        wl_out = s11.assert_rcon_ok_exec(rcon, "whitelist list")
        if "WhiteUser" not in wl_out or "TempWhite" in wl_out:
            raise E2EError(f"unexpected whitelist list after Boot 1: {wl_out!r}")
        bl_out = s11.assert_rcon_ok_exec(rcon, "banlist players")
        if "BanUser" not in bl_out or "DropinBanReason" not in bl_out:
            raise E2EError(f"unexpected banlist players after Boot 1: {bl_out!r}")

        stop_server_clean(mp, rcon)
        rcon = None
    finally:
        if rcon is not None:
            rcon.close()
        mp.stop()

    # Inspect ops.json, whitelist.json, banned-players.json, server.properties on disk.
    ops = _assert_json_list(ops_path)
    op_entry = _find_by_name(ops, "OpUser")
    if op_entry is None or op_entry.get("uuid") != op_uuid or op_entry.get("level") != 4:
        raise E2EError(f"unexpected ops.json contents: {ops!r}")
    if op_entry.get("bypassesPlayerLimit") is not False:
        raise E2EError(f"unexpected bypassesPlayerLimit in ops.json: {op_entry!r}")

    wl = _assert_json_list(wl_path)
    white_entry = _find_by_name(wl, "WhiteUser")
    if white_entry is None or white_entry.get("uuid") != white_uuid:
        raise E2EError(f"unexpected whitelist.json contents: {wl!r}")
    if _find_by_name(wl, "TempWhite") is not None:
        raise E2EError(f"TempWhite should have been removed from whitelist.json: {wl!r}")

    bp = _assert_json_list(bp_path)
    ban_entry = _find_by_name(bp, "BanUser")
    if (
        ban_entry is None
        or ban_entry.get("uuid") != ban_uuid
        or ban_entry.get("expires") != "forever"
        or "DropinBanReason" not in str(ban_entry.get("reason", ""))
        or not ban_entry.get("created")
        or not ban_entry.get("source")
    ):
        raise E2EError(f"unexpected banned-players.json contents: {bp!r}")

    props = parse_properties_file(props_path)
    if props.get("white-list", "").lower() != "true":
        raise E2EError(f"expected white-list=true in server.properties, got {props!r}")

    # Boot 2: Cold enforce Boot 1 via login + RCON, then /deop, /whitelist off, /pardon, /ban-ip.
    mp, port, rcon_port, _fwd, _vd = start_dropin_server(
        binary,
        ac_dir,
        vanilla_data=extracted_dir,
        view_distance=2,
        compression=256,
    )
    rcon = None
    white_client: Optional[DropinClient] = None
    op_client: Optional[DropinClient] = None
    try:
        outcome, reason = probe_login_outcome("127.0.0.1", port, "BanUser", proto)
        if outcome != "disconnect" or "banned" not in str(reason).lower() or "DropinBanReason" not in str(reason):
            raise E2EError(f"cold player ban login check failed: {outcome} {reason!r}")

        for blocked_name in ("Outsider", "TempWhite"):
            outcome, reason = probe_login_outcome("127.0.0.1", port, blocked_name, proto)
            if outcome != "disconnect" or "white-listed" not in str(reason).lower():
                raise E2EError(
                    f"cold whitelist login check failed for {blocked_name}: {outcome} {reason!r}"
                )

        white_client = DropinClient("127.0.0.1", port, "WhiteUser", protocol_version=proto)
        white_client.join_play(expected_chunks=vd_chunks)
        _assert_op_state(white_client, expected_op=False, label="WhiteUser non-op after cold restart")

        op_client = DropinClient("127.0.0.1", port, "OpUser", protocol_version=proto)
        op_client.join_play(expected_chunks=vd_chunks)
        _assert_op_state(op_client, expected_op=True, label="OpUser op+bypass whitelist after cold restart")

        white_client.close()
        white_client = None
        op_client.close()
        op_client = None

        rcon = connect_rcon(rcon_port, TEST_RCON_PASSWORD)
        if "BanUser" not in s11.assert_rcon_ok_exec(rcon, "banlist players"):
            raise E2EError("cold RCON banlist players missing BanUser")
        if "WhiteUser" not in s11.assert_rcon_ok_exec(rcon, "whitelist list"):
            raise E2EError("cold RCON whitelist list missing WhiteUser")

        out = s11.assert_rcon_ok_exec(rcon, "deop OpUser")
        if "no longer a server operator" not in out:
            raise E2EError(f"unexpected deop OpUser reply: {out!r}")

        out = s11.assert_rcon_ok_exec(rcon, "whitelist off")
        if "Whitelist is now turned off" not in out:
            raise E2EError(f"unexpected whitelist off reply: {out!r}")

        out = s11.assert_rcon_ok_exec(rcon, "pardon BanUser")
        if "Unbanned BanUser" not in out:
            raise E2EError(f"unexpected pardon BanUser reply: {out!r}")

        out = s11.assert_rcon_ok_exec(rcon, "ban-ip 127.0.0.1 DropinIpBanReason")
        if "Banned IP 127.0.0.1" not in out:
            raise E2EError(f"unexpected ban-ip reply: {out!r}")

        if "There are no bans" not in s11.assert_rcon_ok_exec(rcon, "banlist players"):
            raise E2EError("expected no player bans after pardon")
        bi_out = s11.assert_rcon_ok_exec(rcon, "banlist ips")
        if "127.0.0.1" not in bi_out or "DropinIpBanReason" not in bi_out:
            raise E2EError(f"unexpected banlist ips output: {bi_out!r}")

        stop_server_clean(mp, rcon)
        rcon = None
    finally:
        if white_client is not None:
            white_client.close()
        if op_client is not None:
            op_client.close()
        if rcon is not None:
            rcon.close()
        mp.stop()

    # Inspect all 4 JSON files + server.properties after Boot 2.
    ops = _assert_json_list(ops_path)
    if _find_by_name(ops, "OpUser") is not None:
        raise E2EError(f"OpUser should have been removed from ops.json: {ops!r}")
    wl = _assert_json_list(wl_path)
    if _find_by_name(wl, "WhiteUser") is None:
        raise E2EError(f"WhiteUser unexpectedly missing from whitelist.json: {wl!r}")
    bp = _assert_json_list(bp_path)
    if _find_by_name(bp, "BanUser") is not None:
        raise E2EError(f"BanUser should have been removed from banned-players.json: {bp!r}")
    bi = _assert_json_list(bi_path)
    ip_entry = next((e for e in bi if e.get("ip") == "127.0.0.1"), None)
    if (
        ip_entry is None
        or ip_entry.get("expires") != "forever"
        or "DropinIpBanReason" not in str(ip_entry.get("reason", ""))
        or not ip_entry.get("created")
        or not ip_entry.get("source")
    ):
        raise E2EError(f"unexpected banned-ips.json contents: {bi!r}")
    props = parse_properties_file(props_path)
    if props.get("white-list", "").lower() != "false":
        raise E2EError(f"expected white-list=false in server.properties, got {props!r}")

    # Boot 3: Cold enforce banned-ips.json via login + RCON, then /pardon-ip.
    mp, port, rcon_port, _fwd, _vd = start_dropin_server(
        binary,
        ac_dir,
        vanilla_data=extracted_dir,
        view_distance=2,
        compression=256,
    )
    rcon = None
    try:
        outcome, reason = probe_login_outcome("127.0.0.1", port, "Outsider", proto)
        if (
            outcome != "disconnect"
            or "ip address is banned" not in str(reason).lower()
            or "DropinIpBanReason" not in str(reason)
        ):
            raise E2EError(f"cold IP ban login check failed: {outcome} {reason!r}")

        rcon = connect_rcon(rcon_port, TEST_RCON_PASSWORD)
        if "127.0.0.1" not in s11.assert_rcon_ok_exec(rcon, "banlist ips"):
            raise E2EError("cold RCON banlist ips missing 127.0.0.1")

        out = s11.assert_rcon_ok_exec(rcon, "pardon-ip 127.0.0.1")
        if "Unbanned IP 127.0.0.1" not in out:
            raise E2EError(f"unexpected pardon-ip reply: {out!r}")
        if "There are no bans" not in s11.assert_rcon_ok_exec(rcon, "banlist ips"):
            raise E2EError("expected no IP bans after pardon-ip")

        stop_server_clean(mp, rcon)
        rcon = None
    finally:
        if rcon is not None:
            rcon.close()
        mp.stop()

    bi = _assert_json_list(bi_path)
    if bi:
        raise E2EError(f"expected empty banned-ips.json after pardon-ip, got: {bi!r}")

    # Boot 4: Cold verify /deop, /whitelist off, /pardon, and /pardon-ip persisted.
    mp, port, rcon_port, _fwd, _vd = start_dropin_server(
        binary,
        ac_dir,
        vanilla_data=extracted_dir,
        view_distance=2,
        compression=256,
    )
    rcon = None
    ban_client: Optional[DropinClient] = None
    outsider_client: Optional[DropinClient] = None
    op_client = None
    try:
        ban_client = DropinClient("127.0.0.1", port, "BanUser", protocol_version=proto)
        ban_client.join_play(expected_chunks=vd_chunks)

        outsider_client = DropinClient("127.0.0.1", port, "Outsider", protocol_version=proto)
        outsider_client.join_play(expected_chunks=vd_chunks)

        op_client = DropinClient("127.0.0.1", port, "OpUser", protocol_version=proto)
        op_client.join_play(expected_chunks=vd_chunks)
        _assert_op_state(op_client, expected_op=False, label="OpUser deop persisted after cold restart")

        ban_client.close()
        ban_client = None
        outsider_client.close()
        outsider_client = None
        op_client.close()
        op_client = None

        rcon = connect_rcon(rcon_port, TEST_RCON_PASSWORD)
        stop_server_clean(mp, rcon)
        rcon = None
    finally:
        if ban_client is not None:
            ban_client.close()
        if outsider_client is not None:
            outsider_client.close()
        if op_client is not None:
            op_client.close()
        if rcon is not None:
            rcon.close()
        mp.stop()

    print(
        "PASS [Suite 4] Cold-restart persistence & enforcement for /op, /deop, "
        "/whitelist add/remove/on/off, /ban, /pardon, /ban-ip, /pardon-ip + 4 JSON files"
    )


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="XBeichen drop-in operations E2E verification suite"
    )
    parser.add_argument(
        "--binary",
        required=True,
        help="Path to compiled xbeichen server binary",
    )
    parser.add_argument(
        "--plugin",
        required=True,
        help="Path to compiled xb_discordbridge.so Tier-B plugin",
    )
    parser.add_argument(
        "--jar",
        default=DEFAULT_JAR,
        help=(
            "Path to pinned Minecraft server JAR fixture "
            "(default: sibling beichen/beichenmc/.vanilla-cache/26.4.1/server-26.4.1.jar)"
        ),
    )
    return parser.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    binary = os.path.abspath(args.binary)
    plugin_path = os.path.abspath(args.plugin)
    jar_path = os.path.abspath(args.jar)
    if not os.path.isfile(binary):
        raise E2EError(f"xbeichen binary not found: {binary}")
    if not os.path.isfile(plugin_path):
        raise E2EError(f"xb_discordbridge plugin not found: {plugin_path}")
    if not os.path.isfile(jar_path):
        raise E2EError(f"server JAR fixture not found: {jar_path}")
    if shutil.which(OPENSSL_BIN) is None:
        raise E2EError(f"openssl executable not found in PATH: {OPENSSL_BIN}")

    with tempfile.TemporaryDirectory(prefix="xb_dropin_ops_", dir="/tmp") as tmp_root:
        extracted_dir, proto, version_name = suite_1_extractor(
            binary,
            jar_path,
            PINNED_JAR_SHA1,
            tmp_root,
        )
        suite_2_config_and_precedence(binary, extracted_dir, proto, tmp_root)
        suite_3_https_discordbridge(
            binary,
            plugin_path,
            extracted_dir,
            proto,
            OPENSSL_BIN,
            DEFAULT_STALL_SECONDS,
            tmp_root,
        )
        suite_4_cold_restart_access_control(binary, extracted_dir, proto, tmp_root)

    print(
        f"ALL DROP-IN OPS E2E SUITES PASSED (MC {version_name} / protocol {proto})"
    )
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except E2EError as exc:
        print(f"FAIL: {redact_tokens(str(exc))}", file=sys.stderr)
        sys.exit(1)
