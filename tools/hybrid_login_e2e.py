#!/usr/bin/env python3
"""Targeted live TCP E2E harness for XBeichen Proxy hybrid/offline auth.

Reuses wire/process helpers from ``tools/mod_visibility_e2e.py`` and drives real
TCP Minecraft 26.4 (protocol 778) offline clients (plus a legacy pre-26.4 client
for the hybrid Mojang-challenge check) against an isolated proxy instance and a
recording mock backend.

Database URL configuration:
  Pass the isolated scratch MySQL URL via the ``XB_AUTH_TEST_DATABASE``
  environment variable (``mysql://...``). Passing database URLs or credentials
  on the command line via ``--database`` is intentionally rejected, and all
  secrets/passwords/URLs are redacted from output and proxy logs.

Checks performed:
  1. Offline mode (``auth.mode = "offline"``, ``schema = "authme_fastlogin"``,
     ``sessions-enabled = false``, ``registration-enabled = true``):
     - Unregistered fixture player enters Auth Limbo and receives a registration
       prompt (``/register``); backend receives zero connections before login.
     - Registering via ``/register`` triggers ``StartConfiguration``; backend
       is NOT accepted before ``ConfigurationAcknowledged`` is sent, IS accepted
       only after, and no password bytes appear in backend traffic or logs.
     - Reconnecting the same fixture player enters Auth Limbo with a login
       prompt (``/login``); backend receives zero connections before login.
     - Wrong password is rejected and backend still receives zero connections.
     - Correct password triggers ``StartConfiguration``; backend is NOT accepted
       before ``ConfigurationAcknowledged`` is sent, IS accepted only after,
       Play relay works, and neither the real nor wrong password is ever
       forwarded to the backend or printed in proxy logs.
  2. Hybrid mode (``auth.mode = "hybrid"``, ``schema = "authme_fastlogin"``,
     ``sessions-enabled = false``):
     - Preseeded premium user ``VerifiedUser`` receives a Mojang encryption/auth
       challenge (``LoginKey`` with X25519 SPKI + ``should_auth=1`` on modern
       26.4 / proto 778, and ``EncryptionRequest`` / ``LoginHello`` with RSA DER
       + verify token + ``should_auth=1`` on legacy proto 767 by default) rather
       than Auth Limbo or immediate ``LoginFinished``, and the backend receives
       zero connections. No real Mojang credentials are requested or sent.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import secrets
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from pathlib import Path
from typing import Optional

_TOOLS_DIR = Path(__file__).resolve().parent
if str(_TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(_TOOLS_DIR))

from mod_visibility_e2e import (  # noqa: E402
    FrameConn,
    PROTO,
    PROXY_HOST,
    decode_text_component as _base_decode_text_component,
    default_proxy_bin,
    encode_frame,
    encode_nbt_string,
    read_string,
    read_varint_bytes,
    stop_proxy,
    write_string,
    write_varint,
)

# Canonical BVIA0002 packet IDs (table index = phase * 2 + (0 if s2c else 1)).
# Phases: 0 = Login, 1 = Config, 2 = Play.
CANON_LOGIN_S2C_COOKIE_REQUEST = 1
CANON_LOGIN_S2C_CUSTOM_QUERY = 2
CANON_LOGIN_S2C_HELLO = 3
CANON_LOGIN_S2C_KEY = 4
CANON_LOGIN_S2C_LOGIN_COMPRESSION = 5
CANON_LOGIN_S2C_DISCONNECT = 6
CANON_LOGIN_S2C_FINISHED = 7
CANON_LOGIN_S2C_SETUP_COMPRESSION = 8

CANON_LOGIN_C2S_COOKIE_RESPONSE = 0
CANON_LOGIN_C2S_CUSTOM_QUERY_ANSWER = 1
CANON_LOGIN_C2S_HELLO = 2
CANON_LOGIN_C2S_KEY = 3
CANON_LOGIN_C2S_ACK = 4

CANON_CONFIG_S2C_DISCONNECT = 6
CANON_CONFIG_S2C_FINISH = 7
CANON_CONFIG_S2C_KEEP_ALIVE = 8
CANON_CONFIG_S2C_PING = 9
CANON_CONFIG_S2C_SELECT_KNOWN_PACKS = 16

CANON_CONFIG_C2S_FINISH = 5
CANON_CONFIG_C2S_KEEP_ALIVE = 6
CANON_CONFIG_C2S_PONG = 7
CANON_CONFIG_C2S_SELECT_KNOWN_PACKS = 9

CANON_PLAY_S2C_DISCONNECT = 38
CANON_PLAY_S2C_DISGUISED_CHAT = 39
CANON_PLAY_S2C_KEEP_ALIVE = 50
CANON_PLAY_S2C_LOGIN = 55
CANON_PLAY_S2C_PLAYER_POSITION = 78
CANON_PLAY_S2C_SET_SUBTITLE_TEXT = 124
CANON_PLAY_S2C_SET_TITLE_TEXT = 126
CANON_PLAY_S2C_START_CONFIGURATION = 131
CANON_PLAY_S2C_SYSTEM_CHAT = 135

CANON_PLAY_C2S_ACCEPT_TELEPORTATION = 0
CANON_PLAY_C2S_CHAT = 6
CANON_PLAY_C2S_CHAT_COMMAND = 8
CANON_PLAY_C2S_CHAT_COMMAND_SIGNED = 9
CANON_PLAY_C2S_CONFIGURATION_ACK = 16
CANON_PLAY_C2S_KEEP_ALIVE = 30

# RFC 8410 X25519 SubjectPublicKeyInfo prefix (12 bytes + 32-byte key = 44 bytes).
X25519_SPKI_PREFIX = bytes.fromhex("302a300506032b656e032100")

# Formatting code stripper (§x / &x).
_FMT_RE = re.compile(r"[§&][0-9a-fA-Fk-oK-OrR]")
_URL_RE = re.compile(r"(?:mysql|mariadb)://[^\s\"']+", re.IGNORECASE)

_VERIFIED_USER = "VerifiedUser"
_DEFAULT_LEGACY_PROTO = 767  # Minecraft 1.21.1 (< 778, uses RSA EncryptionRequest + should_auth)


def strip_formatting(text: str) -> str:
    return _FMT_RE.sub("", text)


def redact_secrets(text: str, extra_secrets: tuple[str, ...] = ()) -> str:
    out = _URL_RE.sub("mysql://<redacted>", text)
    for sec in extra_secrets:
        if sec:
            out = out.replace(sec, "<redacted>")
    return out


def escape_toml_str(s: str) -> str:
    return s.replace("\\", "\\\\").replace('"', '\\"')


def pick_free_port(host: str = PROXY_HOST) -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind((host, 0))
        return int(s.getsockname()[1])


def write_private_text(path: Path, text: str) -> None:
    fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    f = None
    try:
        f = os.fdopen(fd, "w", encoding="utf-8")
        f.write(text)
    finally:
        if f is not None:
            f.close()
        else:
            os.close(fd)


def extract_db_secret_parts(db_url: str) -> tuple[str, ...]:
    """Return sensitive substrings from a mysql:// URL for log redaction."""
    parts = [db_url]
    try:
        if "://" in db_url:
            rest = db_url.split("://", 1)[1]
            auth = rest.split("/", 1)[0]
            if "@" in auth:
                userinfo = auth.rsplit("@", 1)[0]
                parts.append(userinfo)
                if ":" in userinfo:
                    pw = userinfo.split(":", 1)[1]
                    if pw:
                        parts.append(pw)
    except Exception:
        pass
    return tuple(p for p in parts if len(p) >= 3)


class PacketTables:
    """Minimal BVIA0002 packet-ID table loader with 778 fallbacks."""

    def __init__(self, tables: list[list[list[int]]], min_proto: int = 763):
        self._tables = tables
        self._min_proto = min_proto

    @classmethod
    def load_from_archive(cls, archive_path: Path) -> "PacketTables":
        raw = zlib.decompress(archive_path.read_bytes())
        if len(raw) < 16 or raw[:8] != b"BVIA0002":
            raise ValueError(f"invalid BVIA0002 header in {archive_path}")
        pos = 8
        n_vers, n_tables = struct.unpack_from("<II", raw, pos)
        pos += 8
        if n_vers not in (16, 17) or n_tables != 6:
            raise ValueError(f"unexpected BVIA0002 dimensions: n_vers={n_vers}, n_tables={n_tables}")
        tables: list[list[list[int]]] = []
        for _ in range(n_tables):
            (n_canon,) = struct.unpack_from("<I", raw, pos)
            pos += 4
            if n_canon > 4096:
                raise ValueError(f"unexpected n_canon={n_canon}")
            per_ver: list[list[int]] = []
            for _ in range(n_vers):
                byte_len = n_canon * 2
                if pos + byte_len > len(raw):
                    raise ValueError("truncated BVIA0002 packet table")
                per_ver.append(list(struct.unpack_from(f"<{n_canon}h", raw, pos)))
                pos += byte_len
            if n_vers == 16:
                per_ver.append(list(per_ver[15]))
            tables.append(per_ver)
        return cls(tables)

    def raw_id(self, phase: int, clientbound: bool, proto: int, canon: int) -> Optional[int]:
        tidx = phase * 2 + (0 if clientbound else 1)
        vidx = proto - self._min_proto
        if 0 <= tidx < len(self._tables):
            per_ver = self._tables[tidx]
            if 0 <= vidx < len(per_ver):
                row = per_ver[vidx]
                if 0 <= canon < len(row):
                    val = row[canon]
                    return val if val >= 0 else None
        return _fallback_raw_id(phase, clientbound, proto, canon)

    def canon_id(self, phase: int, clientbound: bool, proto: int, raw_id: int) -> Optional[int]:
        tidx = phase * 2 + (0 if clientbound else 1)
        vidx = proto - self._min_proto
        if 0 <= tidx < len(self._tables):
            per_ver = self._tables[tidx]
            if 0 <= vidx < len(per_ver):
                row = per_ver[vidx]
                for ci, rv in enumerate(row):
                    if rv == raw_id:
                        return ci
                return None
        return None


def _fallback_raw_id(phase: int, clientbound: bool, proto: int, canon: int) -> Optional[int]:
    if phase == 0:
        if clientbound:
            return {
                CANON_LOGIN_S2C_DISCONNECT: 0,
                CANON_LOGIN_S2C_HELLO: 1,
                CANON_LOGIN_S2C_KEY: 1,
                CANON_LOGIN_S2C_FINISHED: 2,
                CANON_LOGIN_S2C_LOGIN_COMPRESSION: 3,
                CANON_LOGIN_S2C_SETUP_COMPRESSION: 3,
                CANON_LOGIN_S2C_CUSTOM_QUERY: 4,
                CANON_LOGIN_S2C_COOKIE_REQUEST: 5,
            }.get(canon)
        return {
            CANON_LOGIN_C2S_HELLO: 0,
            CANON_LOGIN_C2S_KEY: 1,
            CANON_LOGIN_C2S_CUSTOM_QUERY_ANSWER: 2,
            CANON_LOGIN_C2S_ACK: 3,
            CANON_LOGIN_C2S_COOKIE_RESPONSE: 4,
        }.get(canon)
    if proto == 778 and phase == 2:
        if clientbound:
            return {
                CANON_PLAY_S2C_DISCONNECT: 33,
                CANON_PLAY_S2C_START_CONFIGURATION: 121,
                CANON_PLAY_S2C_SYSTEM_CHAT: 125,
            }.get(canon)
        return {
            CANON_PLAY_C2S_CHAT_COMMAND: 7,
            CANON_PLAY_C2S_CHAT: 9,
            CANON_PLAY_C2S_CONFIGURATION_ACK: 16,
        }.get(canon)
    if phase == 1:
        if clientbound and canon == CANON_CONFIG_S2C_FINISH:
            return 3 if proto >= 766 else 2
        if not clientbound and canon == CANON_CONFIG_C2S_FINISH:
            return 3 if proto >= 766 else 2
    return None


def _read_nbt_payload(buf: bytes, pos: int, tag_type: int, depth: int = 0):
    if depth > 32:
        return None, pos
    if tag_type == 0:
        return None, pos
    if tag_type == 1:
        if pos + 1 > len(buf):
            return None, len(buf)
        return struct.unpack_from(">b", buf, pos)[0], pos + 1
    if tag_type == 2:
        if pos + 2 > len(buf):
            return None, len(buf)
        return struct.unpack_from(">h", buf, pos)[0], pos + 2
    if tag_type == 3:
        if pos + 4 > len(buf):
            return None, len(buf)
        return struct.unpack_from(">i", buf, pos)[0], pos + 4
    if tag_type == 4:
        if pos + 8 > len(buf):
            return None, len(buf)
        return struct.unpack_from(">q", buf, pos)[0], pos + 8
    if tag_type == 5:
        if pos + 4 > len(buf):
            return None, len(buf)
        return struct.unpack_from(">f", buf, pos)[0], pos + 4
    if tag_type == 6:
        if pos + 8 > len(buf):
            return None, len(buf)
        return struct.unpack_from(">d", buf, pos)[0], pos + 8
    if tag_type == 7:
        if pos + 4 > len(buf):
            return None, len(buf)
        (n,) = struct.unpack_from(">i", buf, pos)
        pos += 4
        if n < 0 or pos + n > len(buf):
            return None, len(buf)
        return buf[pos : pos + n], pos + n
    if tag_type == 8:
        if pos + 2 > len(buf):
            return None, len(buf)
        (n,) = struct.unpack_from(">H", buf, pos)
        pos += 2
        if pos + n > len(buf):
            return None, len(buf)
        return buf[pos : pos + n].decode("utf-8", errors="replace"), pos + n
    if tag_type == 9:
        if pos + 5 > len(buf):
            return None, len(buf)
        elem_type = buf[pos]
        (n,) = struct.unpack_from(">i", buf, pos + 1)
        pos += 5
        if n < 0 or n > 4096:
            return [], len(buf)
        items = []
        for _ in range(n):
            v, pos = _read_nbt_payload(buf, pos, elem_type, depth + 1)
            items.append(v)
        return items, pos
    if tag_type == 10:
        obj = {}
        while pos < len(buf):
            t = buf[pos]
            pos += 1
            if t == 0:
                break
            if pos + 2 > len(buf):
                break
            (klen,) = struct.unpack_from(">H", buf, pos)
            pos += 2
            if pos + klen > len(buf):
                break
            key = buf[pos : pos + klen].decode("utf-8", errors="replace")
            pos += klen
            v, pos = _read_nbt_payload(buf, pos, t, depth + 1)
            obj[key] = v
        return obj, pos
    if tag_type == 11:
        if pos + 4 > len(buf):
            return None, len(buf)
        (n,) = struct.unpack_from(">i", buf, pos)
        pos += 4
        if n < 0 or pos + n * 4 > len(buf):
            return None, len(buf)
        return [], pos + n * 4
    if tag_type == 12:
        if pos + 4 > len(buf):
            return None, len(buf)
        (n,) = struct.unpack_from(">i", buf, pos)
        pos += 4
        if n < 0 or pos + n * 8 > len(buf):
            return None, len(buf)
        return [], pos + n * 8
    return None, len(buf)


def _flatten_component_obj(obj) -> str:
    if isinstance(obj, str):
        return obj
    if isinstance(obj, list):
        return "".join(_flatten_component_obj(x) for x in obj)
    if isinstance(obj, dict):
        parts: list[str] = []
        if "text" in obj and obj["text"] is not None:
            parts.append(str(obj["text"]))
        if "translate" in obj and obj["translate"] is not None:
            parts.append(str(obj["translate"]))
        if "with" in obj and isinstance(obj["with"], list):
            parts.extend(_flatten_component_obj(x) for x in obj["with"])
        if "extra" in obj and isinstance(obj["extra"], list):
            parts.extend(_flatten_component_obj(x) for x in obj["extra"])
        return "".join(parts)
    return ""


def decode_text_component(body: bytes) -> str:
    if not body:
        return ""
    if body[0] == 0x0A:
        obj, _ = _read_nbt_payload(body, 1, 10)
        if obj is not None:
            return _flatten_component_obj(obj)
    if body[0] == 0x08 and len(body) >= 3:
        (ln,) = struct.unpack_from(">H", body, 1)
        raw = body[3 : 3 + ln].decode("utf-8", errors="replace")
        try:
            obj = json.loads(raw)
            flat = _flatten_component_obj(obj)
            return flat if flat else raw
        except Exception:
            return raw
    base = _base_decode_text_component(body)
    try:
        obj = json.loads(base)
        flat = _flatten_component_obj(obj)
        return flat if flat else base
    except Exception:
        return base


class WireConn(FrameConn):
    """Extends ``mod_visibility_e2e.FrameConn`` with optional zlib compression."""

    def __init__(self, sock: socket.socket):
        super().__init__(sock)
        self.compression = -1

    def send_packet(self, pid: int, body: bytes):
        if self.compression < 0:
            self.sock.sendall(encode_frame(pid, body))
            return
        payload = write_varint(pid) + body
        if len(payload) < self.compression:
            inner = b"\x00" + payload
        else:
            inner = write_varint(len(payload)) + zlib.compress(payload)
        self.sock.sendall(write_varint(len(inner)) + inner)

    def recv_packet(self, timeout: float = 5.0):
        deadline = time.monotonic() + timeout
        while True:
            if self.buf:
                try:
                    res = read_varint_bytes(self.buf, 0)
                except ValueError:
                    return None
                if res is not None:
                    length, start = res
                    end = start + length
                    if len(self.buf) >= end:
                        frame = bytes(self.buf[start:end])
                        del self.buf[:end]
                        if self.compression >= 0:
                            dl_res = read_varint_bytes(frame, 0)
                            if dl_res is None:
                                return None
                            declared, after = dl_res
                            if declared == 0:
                                payload = frame[after:]
                            else:
                                payload = zlib.decompress(frame[after:])
                        else:
                            payload = frame
                        pid_res = read_varint_bytes(payload, 0)
                        if pid_res is None:
                            return None
                        pid, body_at = pid_res
                        return pid, payload[body_at:]
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError("timed out waiting for packet")
            self.sock.settimeout(rem)
            chunk = self.sock.recv(65536)
            if not chunk:
                return None
            self.buf.extend(chunk)


class AuthRecordingBackend:
    """Mock MC 26.4 backend that records accept timestamps and all raw bytes."""

    def __init__(self, port: int, tables: PacketTables, proto: int = PROTO):
        self.port = port
        self.tables = tables
        self.proto = proto
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind((PROXY_HOST, port))
        self.sock.listen(32)
        self.stop_evt = threading.Event()
        self.lock = threading.Lock()
        self.accepted: list[dict] = []
        self.raw_bytes = bytearray()
        self.chat_events: list[tuple[str, str]] = []
        self.thread = threading.Thread(target=self._accept_loop, daemon=True)
        self.thread.start()

    def _record_raw(self, data: bytes) -> None:
        if not data:
            return
        with self.lock:
            if len(self.raw_bytes) < 2_000_000:
                self.raw_bytes.extend(data)

    def _accept_loop(self) -> None:
        self.sock.settimeout(0.2)
        while not self.stop_evt.is_set():
            try:
                csock, _ = self.sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            accepted_at = time.monotonic()
            t = threading.Thread(target=self._handle_conn, args=(csock, accepted_at), daemon=True)
            t.start()

    def _handle_conn(self, csock: socket.socket, accepted_at: float) -> None:
        fc = WireConn(csock)
        username = ""
        try:
            hs = fc.recv_packet(timeout=5.0)
            if not hs:
                return
            self._record_raw(hs[1])
            if hs[0] != 0:
                return
            ls = fc.recv_packet(timeout=5.0)
            if not ls:
                return
            self._record_raw(ls[1])
            hello_c2s = self.tables.raw_id(0, False, self.proto, CANON_LOGIN_C2S_HELLO) or 0
            if ls[0] != hello_c2s:
                return
            name_res = read_string(ls[1], 0)
            if not name_res:
                return
            username, pos = name_res
            uuid_bytes = ls[1][pos : pos + 16]
            if len(uuid_bytes) != 16:
                uuid_bytes = b"\x00" * 16
            with self.lock:
                self.accepted.append({"username": username, "accepted_at": accepted_at})

            fin_s2c = self.tables.raw_id(0, True, self.proto, CANON_LOGIN_S2C_FINISHED)
            if fin_s2c is None:
                fin_s2c = 2
            fin = uuid_bytes + write_string(username) + write_varint(0)
            if self.proto >= 776:
                fin += b"\x01" * 16
            if self.proto >= 778:
                fin += b"\x00"
            elif self.proto in (766, 767):
                fin += b"\x00"
            fc.send_packet(fin_s2c, fin)

            ack_c2s = self.tables.raw_id(0, False, self.proto, CANON_LOGIN_C2S_ACK) or 3
            ack = fc.recv_packet(timeout=5.0)
            if not ack:
                return
            self._record_raw(ack[1])
            if ack[0] != ack_c2s:
                return

            if self.proto >= 764:
                cfg_fin_s2c = self.tables.raw_id(1, True, self.proto, CANON_CONFIG_S2C_FINISH)
                cfg_fin_c2s = self.tables.raw_id(1, False, self.proto, CANON_CONFIG_C2S_FINISH)
                if cfg_fin_s2c is None:
                    cfg_fin_s2c = 3 if self.proto >= 766 else 2
                if cfg_fin_c2s is None:
                    cfg_fin_c2s = 3 if self.proto >= 766 else 2
                fc.send_packet(cfg_fin_s2c, b"")
                deadline = time.monotonic() + 5.0
                while time.monotonic() < deadline:
                    pkt = fc.recv_packet(timeout=max(0.1, deadline - time.monotonic()))
                    if pkt is None:
                        return
                    self._record_raw(pkt[1])
                    if pkt[0] == cfg_fin_c2s:
                        break
                else:
                    return

            chat_c2s = self.tables.raw_id(2, False, self.proto, CANON_PLAY_C2S_CHAT) or 9
            sys_chat_s2c = self.tables.raw_id(2, True, self.proto, CANON_PLAY_S2C_SYSTEM_CHAT) or 125
            while not self.stop_evt.is_set():
                try:
                    pkt = fc.recv_packet(timeout=0.5)
                except TimeoutError:
                    continue
                if pkt is None:
                    break
                pid, body = pkt
                self._record_raw(body)
                if pid == chat_c2s:
                    msg_res = read_string(body, 0)
                    msg = msg_res[0] if msg_res else ""
                    with self.lock:
                        self.chat_events.append((username, msg))
                    reply = encode_nbt_string(json.dumps({"text": f"BACKEND_ECHO:{msg}"})) + b"\x00"
                    fc.send_packet(sys_chat_s2c, reply)
        except (OSError, TimeoutError):
            pass
        finally:
            fc.close()

    def accepted_for(self, username: str) -> list[dict]:
        with self.lock:
            return [e for e in self.accepted if e["username"].lower() == username.lower()]

    def has_raw_bytes(self, needle: bytes) -> bool:
        with self.lock:
            return needle in self.raw_bytes

    def has_chat(self, username: str, msg: str) -> bool:
        with self.lock:
            return any(u.lower() == username.lower() and m == msg for u, m in self.chat_events)

    def clear_events(self) -> None:
        with self.lock:
            self.accepted.clear()
            self.raw_bytes.clear()
            self.chat_events.clear()

    def close(self) -> None:
        self.stop_evt.set()
        try:
            self.sock.close()
        except OSError:
            pass


def parse_modern_key_challenge(body: bytes) -> tuple[bool, str]:
    """Validate MC 26.4+ LoginKey challenge: salt[8] | server_id | pub_spki | should_auth."""
    if len(body) < 8:
        return False, f"LoginKey too short ({len(body)} bytes)"
    pos = 8  # salt[8]
    sid_res = read_string(body, pos)
    if not sid_res:
        return False, "LoginKey missing server_id string"
    server_id, pos = sid_res
    if not server_id:
        return False, "LoginKey has empty server_id"
    pub_len_res = read_varint_bytes(body, pos)
    if not pub_len_res:
        return False, "LoginKey missing public key length"
    pub_len, pos = pub_len_res
    if pub_len != 44 or pos + pub_len > len(body):
        return False, f"LoginKey unexpected X25519 SPKI length {pub_len}"
    spki = body[pos : pos + pub_len]
    pos += pub_len
    if not spki.startswith(X25519_SPKI_PREFIX):
        return False, "LoginKey public key does not carry X25519 SPKI prefix"
    if pos >= len(body):
        return False, "LoginKey missing should_authenticate byte"
    should_auth = body[pos]
    if should_auth != 1:
        return False, f"LoginKey should_authenticate={should_auth}, expected 1"
    return True, f"modern LoginKey challenge verified (server_id={server_id!r}, spki=44B, should_auth=1)"


def parse_legacy_encryption_challenge(body: bytes, proto: int) -> tuple[bool, str]:
    """Validate legacy EncryptionRequest: server_id | pub_der | verify_token [| should_auth]."""
    sid_res = read_string(body, 0)
    if not sid_res:
        return False, "EncryptionRequest missing server_id string"
    _server_id, pos = sid_res
    pub_len_res = read_varint_bytes(body, pos)
    if not pub_len_res:
        return False, "EncryptionRequest missing public key length"
    pub_len, pos = pub_len_res
    if pub_len < 128 or pos + pub_len > len(body):
        return False, f"EncryptionRequest unexpected RSA DER length {pub_len}"
    pub_der = body[pos : pos + pub_len]
    pos += pub_len
    if pub_der[0] != 0x30:
        return False, f"EncryptionRequest public key is not ASN.1 DER (lead byte 0x{pub_der[0]:02x})"
    tok_len_res = read_varint_bytes(body, pos)
    if not tok_len_res:
        return False, "EncryptionRequest missing verify_token length"
    tok_len, pos = tok_len_res
    if tok_len < 4 or pos + tok_len > len(body):
        return False, f"EncryptionRequest unexpected verify_token length {tok_len}"
    pos += tok_len
    if proto >= 766:
        if pos >= len(body):
            return False, "EncryptionRequest missing should_authenticate byte"
        should_auth = body[pos]
        if should_auth != 1:
            return False, f"EncryptionRequest should_authenticate={should_auth}, expected 1"
        return True, f"legacy EncryptionRequest verified (proto={proto}, rsa_der={pub_len}B, tok={tok_len}B, should_auth=1)"
    return True, f"legacy EncryptionRequest verified (proto={proto}, rsa_der={pub_len}B, tok={tok_len}B)"


class AuthTestClient:
    """Synchronous step-driven TCP client supporting Login, Config, Auth Limbo, and Play."""

    def __init__(self, username: str, tables: PacketTables, proto: int = PROTO):
        self.username = username
        self.tables = tables
        self.proto = proto
        self.conn: Optional[WireConn] = None
        self.messages: list[str] = []
        self.disconnect_msg: Optional[str] = None
        self.disconnected = False
        self.phase = "disconnected"
        self.pending_compression = -1

    def connect_login_phase(self, port: int, timeout: float = 5.0) -> tuple[str, Optional[tuple[int, bytes]]]:
        """Connect, send Handshake + LoginStart, and return outcome before Config.

        Outcomes:
          - ("challenge", (canon_id, body)) : Mojang auth/encryption request received
          - ("finished", None)              : LoginFinished received and LoginAck sent
          - ("disconnect", None)            : LoginDisconnect received (see ``disconnect_msg``)
          - ("eof", None)                   : connection closed cleanly
        """
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.settimeout(timeout)
        sock.connect((PROXY_HOST, port))
        self.conn = WireConn(sock)
        self.phase = "login"

        hs = write_varint(self.proto) + write_string(PROXY_HOST) + struct.pack(">H", port) + write_varint(2)
        self.conn.send_packet(0, hs)

        hello_id = self.tables.raw_id(0, False, self.proto, CANON_LOGIN_C2S_HELLO) or 0
        if self.proto == 763:
            ls = write_string(self.username) + b"\x01" + (b"\x00" * 16)
        else:
            ls = write_string(self.username) + (b"\x00" * 16)
        self.conn.send_packet(hello_id, ls)

        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"{self.username}: timed out waiting for login response (proto={self.proto})")
            pkt = self.conn.recv_packet(timeout=rem)
            if pkt is None:
                self.disconnected = True
                return "eof", None
            raw_id, body = pkt
            canon = self.tables.canon_id(0, True, self.proto, raw_id)
            if canon is None:
                canon = {
                    0: CANON_LOGIN_S2C_DISCONNECT,
                    1: CANON_LOGIN_S2C_KEY if self.proto >= 778 else CANON_LOGIN_S2C_HELLO,
                    2: CANON_LOGIN_S2C_FINISHED,
                    3: CANON_LOGIN_S2C_SETUP_COMPRESSION if self.proto >= 778 else CANON_LOGIN_S2C_LOGIN_COMPRESSION,
                    4: CANON_LOGIN_S2C_CUSTOM_QUERY,
                    5: CANON_LOGIN_S2C_COOKIE_REQUEST,
                }.get(raw_id)

            if canon == CANON_LOGIN_S2C_DISCONNECT:
                self.disconnect_msg = decode_text_component(body)
                self.disconnected = True
                return "disconnect", None

            if canon == CANON_LOGIN_S2C_COOKIE_REQUEST:
                key_res = read_string(body, 0)
                if key_res:
                    resp_id = self.tables.raw_id(0, False, self.proto, CANON_LOGIN_C2S_COOKIE_RESPONSE) or 4
                    self.conn.send_packet(resp_id, write_string(key_res[0]) + b"\x00")
                continue

            if canon == CANON_LOGIN_S2C_CUSTOM_QUERY:
                mid_res = read_varint_bytes(body, 0)
                if mid_res:
                    ans_id = self.tables.raw_id(0, False, self.proto, CANON_LOGIN_C2S_CUSTOM_QUERY_ANSWER) or 2
                    self.conn.send_packet(ans_id, write_varint(mid_res[0]) + b"\x00")
                continue

            if canon in (CANON_LOGIN_S2C_LOGIN_COMPRESSION, CANON_LOGIN_S2C_SETUP_COMPRESSION):
                thr_res = read_varint_bytes(body, 0)
                if thr_res is None:
                    raise RuntimeError(f"{self.username}: malformed compression packet")
                if self.proto >= 778:
                    self.pending_compression = thr_res[0]
                else:
                    self.conn.compression = thr_res[0]
                continue

            if canon in (CANON_LOGIN_S2C_KEY, CANON_LOGIN_S2C_HELLO):
                return "challenge", (canon, body)

            if canon == CANON_LOGIN_S2C_FINISHED:
                ack_id = self.tables.raw_id(0, False, self.proto, CANON_LOGIN_C2S_ACK) or 3
                self.conn.send_packet(ack_id, b"")
                if self.proto >= 778 and body and (body[-1] & 2) != 0 and self.pending_compression >= 0:
                    self.conn.compression = self.pending_compression
                    self.pending_compression = -1
                self.phase = "config" if self.proto >= 764 else "play"
                return "finished", None

            raise RuntimeError(f"{self.username}: unexpected login packet raw={raw_id} canon={canon}")

    def complete_config_to_play(self, timeout: float = 10.0) -> bool:
        """Handle Config packets (SelectKnownPacks, KeepAlive, Ping, Finish) until Play."""
        if self.phase == "play":
            return True
        assert self.conn is not None
        deadline = time.monotonic() + timeout
        skp_s2c = self.tables.raw_id(1, True, self.proto, CANON_CONFIG_S2C_SELECT_KNOWN_PACKS)
        skp_c2s = self.tables.raw_id(1, False, self.proto, CANON_CONFIG_C2S_SELECT_KNOWN_PACKS)
        ka_s2c = self.tables.raw_id(1, True, self.proto, CANON_CONFIG_S2C_KEEP_ALIVE)
        ka_c2s = self.tables.raw_id(1, False, self.proto, CANON_CONFIG_C2S_KEEP_ALIVE)
        ping_s2c = self.tables.raw_id(1, True, self.proto, CANON_CONFIG_S2C_PING)
        pong_c2s = self.tables.raw_id(1, False, self.proto, CANON_CONFIG_C2S_PONG)
        disc_s2c = self.tables.raw_id(1, True, self.proto, CANON_CONFIG_S2C_DISCONNECT)
        fin_s2c = self.tables.raw_id(1, True, self.proto, CANON_CONFIG_S2C_FINISH)
        fin_c2s = self.tables.raw_id(1, False, self.proto, CANON_CONFIG_C2S_FINISH)
        if fin_s2c is None:
            fin_s2c = 3 if self.proto >= 766 else 2
        if fin_c2s is None:
            fin_c2s = 3 if self.proto >= 766 else 2

        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"{self.username}: timed out waiting for Config FinishConfiguration")
            pkt = self.conn.recv_packet(timeout=rem)
            if pkt is None:
                self.disconnected = True
                return False
            raw_id, body = pkt
            if disc_s2c is not None and raw_id == disc_s2c:
                self.disconnect_msg = decode_text_component(body)
                self.disconnected = True
                return False
            if skp_s2c is not None and raw_id == skp_s2c and skp_c2s is not None:
                self.conn.send_packet(skp_c2s, body)
                continue
            if ka_s2c is not None and raw_id == ka_s2c and ka_c2s is not None:
                self.conn.send_packet(ka_c2s, body)
                continue
            if ping_s2c is not None and raw_id == ping_s2c and pong_c2s is not None:
                self.conn.send_packet(pong_c2s, body)
                continue
            if raw_id == fin_s2c:
                self.conn.send_packet(fin_c2s, b"")
                self.phase = "play"
                return True

    def pump_play_once(self, timeout: float = 0.2) -> Optional[str]:
        """Read and handle one Play packet. Returns event tag or None on timeout."""
        assert self.conn is not None
        ka_s2c = self.tables.raw_id(2, True, self.proto, CANON_PLAY_S2C_KEEP_ALIVE)
        ka_c2s = self.tables.raw_id(2, False, self.proto, CANON_PLAY_C2S_KEEP_ALIVE)
        pos_s2c = self.tables.raw_id(2, True, self.proto, CANON_PLAY_S2C_PLAYER_POSITION)
        tp_c2s = self.tables.raw_id(2, False, self.proto, CANON_PLAY_C2S_ACCEPT_TELEPORTATION)
        disc_s2c = self.tables.raw_id(2, True, self.proto, CANON_PLAY_S2C_DISCONNECT)
        sys_chat_s2c = self.tables.raw_id(2, True, self.proto, CANON_PLAY_S2C_SYSTEM_CHAT)
        disg_chat_s2c = self.tables.raw_id(2, True, self.proto, CANON_PLAY_S2C_DISGUISED_CHAT)
        title_s2c = self.tables.raw_id(2, True, self.proto, CANON_PLAY_S2C_SET_TITLE_TEXT)
        subtitle_s2c = self.tables.raw_id(2, True, self.proto, CANON_PLAY_S2C_SET_SUBTITLE_TEXT)
        start_cfg_s2c = self.tables.raw_id(2, True, self.proto, CANON_PLAY_S2C_START_CONFIGURATION)

        try:
            pkt = self.conn.recv_packet(timeout=timeout)
        except TimeoutError:
            return None
        if pkt is None:
            self.disconnected = True
            return "eof"
        raw_id, body = pkt
        if disc_s2c is not None and raw_id == disc_s2c:
            self.disconnect_msg = decode_text_component(body)
            self.disconnected = True
            return "disconnect"
        if ka_s2c is not None and raw_id == ka_s2c and ka_c2s is not None:
            self.conn.send_packet(ka_c2s, body)
            return "keepalive"
        if pos_s2c is not None and raw_id == pos_s2c and tp_c2s is not None and self.proto >= 768:
            tp_res = read_varint_bytes(body, 0)
            if tp_res is not None:
                self.conn.send_packet(tp_c2s, write_varint(tp_res[0]))
            return "position"
        if (sys_chat_s2c is not None and raw_id == sys_chat_s2c) or (
            disg_chat_s2c is not None and raw_id == disg_chat_s2c
        ):
            self.messages.append(strip_formatting(decode_text_component(body)))
            return "chat"
        if (title_s2c is not None and raw_id == title_s2c) or (
            subtitle_s2c is not None and raw_id == subtitle_s2c
        ):
            self.messages.append(strip_formatting(decode_text_component(body)))
            return "title"
        if start_cfg_s2c is not None and raw_id == start_cfg_s2c:
            return "start_configuration"
        return "other"

    def drain_messages(self) -> list[str]:
        out = list(self.messages)
        self.messages.clear()
        return out

    def wait_for_any_message(self, keywords: tuple[str, ...], timeout: float = 5.0) -> Optional[str]:
        deadline = time.monotonic() + timeout
        lowered = tuple(k.lower() for k in keywords)
        while time.monotonic() < deadline:
            for m in self.messages:
                ml = m.lower()
                if any(k in ml for k in lowered):
                    return m
            ev = self.pump_play_once(timeout=min(0.2, max(0.05, deadline - time.monotonic())))
            if ev in ("eof", "disconnect"):
                if self.disconnect_msg:
                    dl = self.disconnect_msg.lower()
                    if any(k in dl for k in lowered):
                        return self.disconnect_msg
                return None
        return None

    def pump_quiet(self, duration: float = 0.5) -> None:
        deadline = time.monotonic() + duration
        while time.monotonic() < deadline and not self.disconnected:
            ev = self.pump_play_once(timeout=min(0.15, max(0.05, deadline - time.monotonic())))
            if ev in ("eof", "disconnect"):
                break

    def wait_for_start_configuration(self, timeout: float = 6.0) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            ev = self.pump_play_once(timeout=min(0.2, max(0.05, deadline - time.monotonic())))
            if ev == "start_configuration":
                return True
            if ev in ("eof", "disconnect"):
                return False
        return False

    def send_configuration_ack(self) -> float:
        assert self.conn is not None
        ack_id = self.tables.raw_id(2, False, self.proto, CANON_PLAY_C2S_CONFIGURATION_ACK)
        if ack_id is None:
            ack_id = 16
        sent_before = time.monotonic()
        self.conn.send_packet(ack_id, b"")
        self.phase = "config"
        return sent_before

    def send_command(self, cmd: str) -> None:
        assert self.conn is not None
        cmd_no_slash = cmd[1:] if cmd.startswith("/") else cmd
        cmd_id = self.tables.raw_id(2, False, self.proto, CANON_PLAY_C2S_CHAT_COMMAND)
        if cmd_id is None:
            cmd_id = 7
        self.conn.send_packet(cmd_id, write_string(cmd_no_slash))

    def send_chat(self, msg: str) -> None:
        assert self.conn is not None
        chat_id = self.tables.raw_id(2, False, self.proto, CANON_PLAY_C2S_CHAT)
        if chat_id is None:
            chat_id = 9
        body = (
            write_string(msg)
            + struct.pack(">q", int(time.time() * 1000))
            + struct.pack(">q", 0)
            + b"\x00"
            + write_varint(0)
            + b"\x00\x00\x00"
            + b"\x00"
        )
        self.conn.send_packet(chat_id, body)

    def close(self) -> None:
        self.disconnected = True
        if self.conn is not None:
            self.conn.close()
            self.conn = None


def stage_data_dir(src_data_dir: Path, registry_path: Path, dst_data_dir: Path) -> None:
    dst_data_dir.mkdir(parents=True, exist_ok=True)
    via_src = src_data_dir / "via"
    via_dst = dst_data_dir / "via"
    if not via_dst.exists():
        os.symlink(str(via_src.resolve()), str(via_dst))
    reg_dst = dst_data_dir / "auth-registries.bin"
    if not reg_dst.exists():
        os.symlink(str(registry_path.resolve()), str(reg_dst))


def write_proxy_config(
    cfg_path: Path,
    proxy_port: int,
    backend_port: int,
    auth_mode: str,
    db_url: str,
) -> None:
    db_escaped = escape_toml_str(db_url)
    auto_detect = "true" if auth_mode == "hybrid" else "false"
    toml_text = f"""bind = "{PROXY_HOST}:{proxy_port}"
motd = "XBeichen Auth E2E"
show-max-players = 20
online-mode = false
player-info-forwarding-mode = "none"

[servers]
lobby = "{PROXY_HOST}:{backend_port}"
try = ["lobby"]

[advanced]
compression-threshold = -1
login-ratelimit = 0
connection-timeout = 5000
read-timeout = 30000

[via]
enabled = true
min-protocol = 763
max-protocol = 779
default-backend-protocol = 778

[auth]
mode = "{auth_mode}"
database = "{db_escaped}"
schema = "authme_fastlogin"
write-hash = "auto"
rehash-on-login = false
sessions-enabled = false
registration-enabled = true
kick-non-registered = false
register-require-confirm = true
auto-register-unknown = true
auto-detect-mojang-premium = {auto_detect}
auto-login-premium = true
fail-closed-on-mojang-error = true
force-single-session = true
prevent-other-case = true
min-password-len = 8
max-password-len = 30
max-login-attempts = 5
kick-on-wrong-password = false
auth-timeout-secs = 60
reminder-interval-secs = 10
"""
    write_private_text(cfg_path, toml_text)


def start_proxy_instance(
    proxy_bin: Path,
    cfg_path: Path,
    data_dir: Path,
    secrets_to_redact: tuple[str, ...],
) -> tuple[subprocess.Popen, list[str]]:
    proc = subprocess.Popen(
        [str(proxy_bin), "--config", str(cfg_path), "--data-dir", str(data_dir), "--accept-eula"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        bufsize=1,
    )
    lines: list[str] = []
    ready = threading.Event()

    def reader() -> None:
        assert proc.stdout is not None
        for line in proc.stdout:
            lines.append(line.rstrip("\n"))
            if "Listening on" in line:
                ready.set()

    t = threading.Thread(target=reader, daemon=True)
    t.start()
    if not ready.wait(timeout=10.0):
        stop_proxy(proc)
        redacted = redact_secrets("\n".join(lines), secrets_to_redact)
        raise RuntimeError(f"proxy failed to start:\n{redacted}")
    return proc, lines


def run_offline_suite(
    proxy_bin: Path,
    staged_data: Path,
    db_url: str,
    tables: PacketTables,
    proxy_port: int,
    backend_port: int,
    work_dir: Path,
) -> None:
    test_pw = f"XbOff!{secrets.token_hex(6)}"
    wrong_pw = f"XbBad!{secrets.token_hex(6)}"
    if wrong_pw == test_pw:
        wrong_pw += "x"
    fixture_user = f"E2e{secrets.token_hex(5)}"
    secrets_tuple = extract_db_secret_parts(db_url) + (test_pw, wrong_pw)

    cfg_path = work_dir / "offline_proxy.toml"
    write_proxy_config(cfg_path, proxy_port, backend_port, "offline", db_url)
    backend = AuthRecordingBackend(backend_port, tables, PROTO)
    proc = None
    logs: list[str] = []
    clients: list[AuthTestClient] = []
    try:
        proc, logs = start_proxy_instance(proxy_bin, cfg_path, staged_data, secrets_tuple)

        # 1. Registration prompt + no backend accept before registration.
        c_reg = AuthTestClient(fixture_user, tables, PROTO)
        clients.append(c_reg)
        outcome, _ = c_reg.connect_login_phase(proxy_port)
        assert outcome == "finished", f"offline register: expected finished, got {outcome} ({c_reg.disconnect_msg})"
        assert c_reg.complete_config_to_play(), f"offline register: config failed ({c_reg.disconnect_msg})"
        prompt = c_reg.wait_for_any_message(("/register", "regístrate", "register"), timeout=5.0)
        assert prompt is not None, f"offline register: missing /register prompt; saw {c_reg.messages}"
        c_reg.pump_quiet(0.5)
        assert not backend.accepted_for(fixture_user), "backend accepted player BEFORE /register!"

        # Register via command -> StartConfiguration -> ConfigurationAcknowledged -> backend accept.
        c_reg.send_command(f"/register {test_pw} {test_pw}")
        assert c_reg.wait_for_start_configuration(timeout=6.0), (
            f"offline register: missing StartConfiguration; msgs={c_reg.messages} disc={c_reg.disconnect_msg}"
        )
        time.sleep(0.15)
        assert not backend.accepted_for(fixture_user), (
            "backend accepted player BEFORE ConfigurationAcknowledged on /register!"
        )
        ack_before = c_reg.send_configuration_ack()
        assert c_reg.complete_config_to_play(timeout=8.0), (
            f"offline register: post-auth config failed ({c_reg.disconnect_msg})"
        )
        reg_accepts = backend.accepted_for(fixture_user)
        assert len(reg_accepts) == 1, f"offline register: expected 1 backend accept, got {len(reg_accepts)}"
        assert reg_accepts[0]["accepted_at"] >= ack_before, (
            "offline register: backend accepted before ConfigurationAcknowledged was sent"
        )
        c_reg.send_chat("after_reg_ok")
        assert c_reg.wait_for_any_message(("BACKEND_ECHO:after_reg_ok",), timeout=4.0), (
            "offline register: Play relay did not reach backend or echo back"
        )
        assert not backend.has_raw_bytes(test_pw.encode("utf-8")), (
            "SECURITY: registration password bytes appeared in backend traffic!"
        )
        c_reg.close()
        time.sleep(0.25)
        print("[PASS] 1. Offline /register prompt, pre-auth backend block, StartConfiguration ack, no password leak")

        # 2. Login prompt + no backend accept before login + wrong password rejected + valid login.
        backend.clear_events()
        c_log = AuthTestClient(fixture_user, tables, PROTO)
        clients.append(c_log)
        outcome, _ = c_log.connect_login_phase(proxy_port)
        assert outcome == "finished", f"offline login: expected finished, got {outcome} ({c_log.disconnect_msg})"
        assert c_log.complete_config_to_play(), f"offline login: config failed ({c_log.disconnect_msg})"
        lprompt = c_log.wait_for_any_message(("/login", "inicia sesión", "login"), timeout=5.0)
        assert lprompt is not None, f"offline login: missing /login prompt; saw {c_log.messages}"
        c_log.pump_quiet(0.5)
        assert not backend.accepted_for(fixture_user), "backend accepted player BEFORE /login!"

        c_log.drain_messages()
        c_log.send_command(f"/login {wrong_pw}")
        rej = c_log.wait_for_any_message(("incorrect", "wrong", "inválid", "invalid", "contraseña"), timeout=5.0)
        assert rej is not None or c_log.disconnected, (
            f"offline login: wrong password was not visibly rejected; msgs={c_log.messages}"
        )
        if not c_log.disconnected:
            c_log.pump_quiet(0.5)
        assert not backend.accepted_for(fixture_user), "backend accepted player after WRONG password!"
        assert not backend.has_raw_bytes(wrong_pw.encode("utf-8")), (
            "SECURITY: wrong password bytes appeared in backend traffic!"
        )

        if c_log.disconnected:
            c_log = AuthTestClient(fixture_user, tables, PROTO)
            clients.append(c_log)
            outcome, _ = c_log.connect_login_phase(proxy_port)
            assert outcome == "finished", f"offline re-login: expected finished, got {outcome}"
            assert c_log.complete_config_to_play(), "offline re-login: config failed"
            assert c_log.wait_for_any_message(("/login", "inicia sesión", "login"), timeout=5.0)

        c_log.send_command(f"/login {test_pw}")
        assert c_log.wait_for_start_configuration(timeout=6.0), (
            f"offline login: missing StartConfiguration after valid login; msgs={c_log.messages} disc={c_log.disconnect_msg}"
        )
        time.sleep(0.15)
        assert not backend.accepted_for(fixture_user), (
            "backend accepted player BEFORE ConfigurationAcknowledged on /login!"
        )
        ack_before = c_log.send_configuration_ack()
        assert c_log.complete_config_to_play(timeout=8.0), (
            f"offline login: post-auth config failed ({c_log.disconnect_msg})"
        )
        log_accepts = backend.accepted_for(fixture_user)
        assert len(log_accepts) == 1, f"offline login: expected 1 backend accept, got {len(log_accepts)}"
        assert log_accepts[0]["accepted_at"] >= ack_before, (
            "offline login: backend accepted before ConfigurationAcknowledged was sent"
        )
        c_log.send_chat("after_login_ok")
        assert c_log.wait_for_any_message(("BACKEND_ECHO:after_login_ok",), timeout=4.0), (
            "offline login: Play relay did not reach backend or echo back"
        )
        assert not backend.has_raw_bytes(test_pw.encode("utf-8")), (
            "SECURITY: login password bytes appeared in backend traffic!"
        )
        assert not backend.has_raw_bytes(wrong_pw.encode("utf-8")), (
            "SECURITY: wrong password bytes appeared in backend traffic!"
        )
        joined_logs = "\n".join(logs)
        assert test_pw not in joined_logs, "SECURITY: test password appeared in proxy logs!"
        assert wrong_pw not in joined_logs, "SECURITY: wrong password appeared in proxy logs!"
        print("[PASS] 2. Offline /login prompt, wrong-password rejection, StartConfiguration ack, no password leak")
    except Exception:
        if logs:
            print("--- Offline proxy log (redacted) ---", file=sys.stderr)
            print(redact_secrets("\n".join(logs[-60:]), secrets_tuple), file=sys.stderr)
        raise
    finally:
        for c in clients:
            c.close()
        if proc is not None:
            stop_proxy(proc)
        backend.close()


def run_hybrid_suite(
    proxy_bin: Path,
    staged_data: Path,
    db_url: str,
    tables: PacketTables,
    proxy_port: int,
    backend_port: int,
    legacy_proto: int,
    work_dir: Path,
) -> None:
    secrets_tuple = extract_db_secret_parts(db_url)
    cfg_path = work_dir / "hybrid_proxy.toml"
    write_proxy_config(cfg_path, proxy_port, backend_port, "hybrid", db_url)
    backend = AuthRecordingBackend(backend_port, tables, PROTO)
    proc = None
    logs: list[str] = []
    clients: list[AuthTestClient] = []
    try:
        proc, logs = start_proxy_instance(proxy_bin, cfg_path, staged_data, secrets_tuple)

        # 3a. Modern 26.4 (proto 778) preseeded VerifiedUser -> LoginKey challenge.
        c_mod = AuthTestClient(_VERIFIED_USER, tables, PROTO)
        clients.append(c_mod)
        outcome, detail = c_mod.connect_login_phase(proxy_port)
        assert outcome == "challenge" and detail is not None, (
            f"hybrid modern ({_VERIFIED_USER}, proto={PROTO}): expected Mojang LoginKey challenge, "
            f"got {outcome!r} (disc={c_mod.disconnect_msg!r})"
        )
        canon, body = detail
        assert canon == CANON_LOGIN_S2C_KEY, (
            f"hybrid modern: expected CANON_LOGIN_S2C_KEY ({CANON_LOGIN_S2C_KEY}), got canon={canon}"
        )
        ok, info = parse_modern_key_challenge(body)
        assert ok, f"hybrid modern: invalid challenge payload: {info}"
        c_mod.close()
        time.sleep(0.2)
        assert not backend.accepted_for(_VERIFIED_USER), (
            "hybrid modern: backend accepted VerifiedUser before Mojang verification!"
        )
        print(f"[PASS] 3a. Hybrid VerifiedUser (proto {PROTO}): {info}; zero backend accepts")

        # 3b. Legacy pre-26.4 preseeded VerifiedUser -> RSA EncryptionRequest challenge.
        if legacy_proto:
            c_leg = AuthTestClient(_VERIFIED_USER, tables, legacy_proto)
            clients.append(c_leg)
            outcome, detail = c_leg.connect_login_phase(proxy_port)
            assert outcome == "challenge" and detail is not None, (
                f"hybrid legacy ({_VERIFIED_USER}, proto={legacy_proto}): expected Mojang EncryptionRequest challenge, "
                f"got {outcome!r} (disc={c_leg.disconnect_msg!r})"
            )
            canon, body = detail
            assert canon == CANON_LOGIN_S2C_HELLO, (
                f"hybrid legacy: expected CANON_LOGIN_S2C_HELLO ({CANON_LOGIN_S2C_HELLO}), got canon={canon}"
            )
            ok, info = parse_legacy_encryption_challenge(body, legacy_proto)
            assert ok, f"hybrid legacy: invalid challenge payload: {info}"
            c_leg.close()
            time.sleep(0.2)
            assert not backend.accepted_for(_VERIFIED_USER), (
                "hybrid legacy: backend accepted VerifiedUser before Mojang verification!"
            )
            print(f"[PASS] 3b. Hybrid VerifiedUser (proto {legacy_proto}): {info}; zero backend accepts")
    except Exception:
        if logs:
            print("--- Hybrid proxy log (redacted) ---", file=sys.stderr)
            print(redact_secrets("\n".join(logs[-60:]), secrets_tuple), file=sys.stderr)
        raise
    finally:
        for c in clients:
            c.close()
        if proc is not None:
            stop_proxy(proc)
        backend.close()


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description=(
            "Live TCP E2E harness for XBeichen Proxy offline/hybrid auth. "
            "Provide the isolated mysql:// scratch database URL via the "
            "XB_AUTH_TEST_DATABASE environment variable (never on the command line)."
        )
    )
    p.add_argument(
        "--proxy-bin",
        "--bin",
        dest="bin",
        default=None,
        help=(
            "Path to the built xbeichen_proxy binary (default: $XB_PROXY_BIN, "
            "canonical shipped sibling xbeichen_proxy, core dist/ or build/, or PATH)."
        ),
    )
    p.add_argument(
        "--data-dir",
        default=os.environ.get("BEICHEN_DATA_DIR", ""),
        help="Extracted vanilla-data root containing via/mappings.bin.zlib (default: $BEICHEN_DATA_DIR).",
    )
    p.add_argument(
        "--registry",
        default="",
        help="Optional path to auth-registries.bin (default: <data-dir>/auth-registries.bin).",
    )
    p.add_argument(
        "--database",
        default=None,
        help="Disabled for secret safety: set XB_AUTH_TEST_DATABASE instead (mysql://...).",
    )
    p.add_argument(
        "--legacy-proto",
        type=int,
        default=_DEFAULT_LEGACY_PROTO,
        help=f"Legacy protocol (<778) for hybrid Mojang challenge check (default: {_DEFAULT_LEGACY_PROTO}; 0 to skip).",
    )
    p.add_argument("--proxy-port", type=int, default=0, help="Offline proxy port (0 = auto).")
    p.add_argument("--backend-port", type=int, default=0, help="Offline mock backend port (0 = auto).")
    p.add_argument("--hybrid-proxy-port", type=int, default=0, help="Hybrid proxy port (0 = auto).")
    p.add_argument("--hybrid-backend-port", type=int, default=0, help="Hybrid mock backend port (0 = auto).")
    return p.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)

    if args.database is not None:
        print(
            "ERROR: do not pass database URLs or credentials via --database; "
            "set the XB_AUTH_TEST_DATABASE environment variable instead (mysql://...).",
            file=sys.stderr,
        )
        return 2

    db_url = os.environ.get("XB_AUTH_TEST_DATABASE", "").strip()
    if not db_url:
        print("ERROR: XB_AUTH_TEST_DATABASE environment variable is not set.", file=sys.stderr)
        return 2
    if not db_url.lower().startswith("mysql://"):
        print("ERROR: XB_AUTH_TEST_DATABASE must be an isolated mysql:// URL.", file=sys.stderr)
        return 2

    raw_bin = args.bin if args.bin is not None else default_proxy_bin()
    if not raw_bin:
        print(
            "ERROR: --proxy-bin/--bin <xbeichen_proxy> (or XB_PROXY_BIN) is required.",
            file=sys.stderr,
        )
        return 2
    proxy_bin = Path(raw_bin)
    if not proxy_bin.is_file():
        print(f"ERROR: proxy binary not found: {proxy_bin}", file=sys.stderr)
        return 2
    if not os.access(proxy_bin, os.X_OK):
        print(f"ERROR: proxy binary is not executable: {proxy_bin}", file=sys.stderr)
        return 2

    if not args.data_dir:
        print("ERROR: --data-dir <extracted vanilla-data root> (or BEICHEN_DATA_DIR) is required.", file=sys.stderr)
        return 2
    data_dir = Path(args.data_dir)
    via_archive = data_dir / "via" / "mappings.bin.zlib"
    if not via_archive.is_file():
        print(f"ERROR: missing Via mappings archive: {via_archive}", file=sys.stderr)
        return 2

    registry_path = Path(args.registry) if args.registry else (data_dir / "auth-registries.bin")
    if not registry_path.is_file() or registry_path.stat().st_size == 0:
        print(f"ERROR: missing or empty auth-registries.bin: {registry_path}", file=sys.stderr)
        return 2

    if args.legacy_proto != 0 and not (763 <= args.legacy_proto < 778):
        print(f"ERROR: --legacy-proto must be 0 or in 763..777 (got {args.legacy_proto})", file=sys.stderr)
        return 2

    tables = PacketTables.load_from_archive(via_archive)
    tmp = Path(tempfile.mkdtemp(prefix="xb_auth_e2e_"))
    try:
        staged_data = tmp / "data"
        stage_data_dir(data_dir, registry_path, staged_data)

        off_proxy_port = args.proxy_port or pick_free_port()
        off_backend_port = args.backend_port or pick_free_port()
        hyb_proxy_port = args.hybrid_proxy_port or pick_free_port()
        hyb_backend_port = args.hybrid_backend_port or pick_free_port()

        run_offline_suite(
            proxy_bin=proxy_bin,
            staged_data=staged_data,
            db_url=db_url,
            tables=tables,
            proxy_port=off_proxy_port,
            backend_port=off_backend_port,
            work_dir=tmp,
        )
        run_hybrid_suite(
            proxy_bin=proxy_bin,
            staged_data=staged_data,
            db_url=db_url,
            tables=tables,
            proxy_port=hyb_proxy_port,
            backend_port=hyb_backend_port,
            legacy_proto=args.legacy_proto,
            work_dir=tmp,
        )
        print("ALL HYBRID/OFFLINE AUTH E2E CHECKS PASSED")
        return 0
    except Exception as exc:
        secrets_tuple = extract_db_secret_parts(db_url)
        print(f"FAIL: {redact_secrets(str(exc), secrets_tuple)}", file=sys.stderr)
        return 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
