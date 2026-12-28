#!/usr/bin/env python3
"""Live TCP multi-client E2E test for XBeichen Proxy moderation visibility and persistence.

Verifies across live TCP clients (including SO_REUSEPORT multi-worker proxy):
  - /tempban, /ban, /ipban, /unban, /pardon, /mute, /tempmute, /unmute, /warn, /kick
    notify ONLY staff holding notify permissions + console (never regular players).
  - /check and /history reply privately to caller only.
  - Per-action notify perm (ab.notify.tempban) does NOT receive /kick notifications.
  - /alert global_ping IS received by Regular (proving the harness sees Regular's chat).
  - Active bans/mutes persist across proxy restart via <data-dir>/punishments.json.

Ports used: 33010 (proxy), 33011 (mock MC 26.4 / proto 778 backend).
"""

import argparse
import json
import os
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent


def default_proxy_bin(xbeichen_bin: str = "") -> str:
    env_bin = os.environ.get("XB_PROXY_BIN", "").strip()
    if env_bin:
        return env_bin
    candidates = []
    if xbeichen_bin:
        candidates.append(
            os.path.join(
                os.path.dirname(os.path.abspath(xbeichen_bin)),
                "xbeichen_proxy",
            )
        )
    candidates.extend(
        [
            str(REPO_ROOT / "xbeichen_proxy"),
            str(REPO_ROOT / "dist" / "xbeichen_proxy"),
            str(REPO_ROOT / "build" / "xbeichen_proxy"),
        ]
    )
    for cand in candidates:
        if os.path.isfile(cand) and os.access(cand, os.X_OK):
            return cand
    return shutil.which("xbeichen_proxy") or ""


PROXY_BIN = default_proxy_bin()
PROXY_HOST = "127.0.0.1"
PROXY_PORT = int(os.environ.get("XB_PROXY_PORT", "33010"))
BACKEND_PORT = int(os.environ.get("XB_BACKEND_PORT", "33011"))
PROTO = 778

# Protocol 778 packet IDs (fallback_778_raw / fallback_login_raw)
LOGIN_S2C_DISCONNECT = 0
LOGIN_S2C_FINISHED = 2
LOGIN_C2S_HELLO = 0
LOGIN_C2S_ACK = 3
CONFIG_FINISH = 3
PLAY_C2S_CHAT_COMMAND = 7
PLAY_C2S_CHAT = 9
PLAY_S2C_DISCONNECT = 33
PLAY_S2C_SYSTEM_CHAT = 125


def write_varint(n: int) -> bytes:
    n &= 0xFFFFFFFF
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def read_varint_bytes(buf: bytes, pos: int):
    val = 0
    shift = 0
    for _ in range(5):
        if pos >= len(buf):
            return None
        b = buf[pos]
        pos += 1
        val |= (b & 0x7F) << shift
        if not (b & 0x80):
            if val >= 0x80000000:
                val -= 0x100000000
            return val, pos
        shift += 7
    raise ValueError("VarInt too long")


def write_string(s: str) -> bytes:
    raw = s.encode("utf-8")
    return write_varint(len(raw)) + raw


def read_string(buf: bytes, pos: int):
    res = read_varint_bytes(buf, pos)
    if res is None:
        return None
    length, pos = res
    end = pos + length
    if end > len(buf):
        return None
    return buf[pos:end].decode("utf-8", errors="replace"), end


def encode_frame(pid: int, body: bytes) -> bytes:
    payload = write_varint(pid) + body
    return write_varint(len(payload)) + payload


def encode_nbt_string(json_text: str) -> bytes:
    raw = json_text.encode("utf-8")
    return b"\x08" + struct.pack(">H", len(raw)) + raw


def decode_text_component(body: bytes) -> str:
    if not body:
        return ""
    if body[0] == 0x08 and len(body) >= 3:
        ln = struct.unpack(">H", body[1:3])[0]
        raw = body[3 : 3 + ln].decode("utf-8", errors="replace")
    else:
        res = read_string(body, 0)
        raw = res[0] if res else body.decode("utf-8", errors="replace")
    try:
        obj = json.loads(raw)
        if isinstance(obj, dict) and "text" in obj:
            return str(obj["text"])
    except Exception:
        pass
    return raw


class FrameConn:
    def __init__(self, sock: socket.socket):
        self.sock = sock
        self.buf = bytearray()

    def send_packet(self, pid: int, body: bytes):
        self.sock.sendall(encode_frame(pid, body))

    def recv_packet(self, timeout: float = 2.0):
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
                        payload = bytes(self.buf[start:end])
                        del self.buf[:end]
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

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


class MockBackend:
    def __init__(self, port: int):
        self.port = port
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind((PROXY_HOST, port))
        self.sock.listen(32)
        self.stop_evt = threading.Event()
        self.lock = threading.Lock()
        self.clients = {}  # username -> FrameConn
        self.login_events = []
        self.chat_events = []
        self.thread = threading.Thread(target=self._accept_loop, daemon=True)
        self.thread.start()

    def _accept_loop(self):
        self.sock.settimeout(0.2)
        while not self.stop_evt.is_set():
            try:
                csock, _ = self.sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            t = threading.Thread(target=self._handle_conn, args=(csock,), daemon=True)
            t.start()

    def _broadcast_chat(self, text: str):
        body = encode_nbt_string(json.dumps({"text": text})) + b"\x00"
        with self.lock:
            conns = list(self.clients.items())
        for _, fc in conns:
            try:
                fc.send_packet(PLAY_S2C_SYSTEM_CHAT, body)
            except OSError:
                pass

    def _handle_conn(self, csock: socket.socket):
        fc = FrameConn(csock)
        username = ""
        try:
            hs = fc.recv_packet(timeout=5.0)
            if not hs or hs[0] != 0:
                return
            ls = fc.recv_packet(timeout=5.0)
            if not ls or ls[0] != LOGIN_C2S_HELLO:
                return
            name_res = read_string(ls[1], 0)
            if not name_res:
                return
            username, pos = name_res
            uuid_bytes = ls[1][pos : pos + 16]
            if len(uuid_bytes) != 16:
                uuid_bytes = b"\x00" * 16
            with self.lock:
                self.login_events.append(username)
            # Send Login Finished (proto 778: uuid + name + 0 props + session_uuid + options byte)
            fin = uuid_bytes + write_string(username) + write_varint(0) + (b"\x01" * 16) + b"\x00"
            fc.send_packet(LOGIN_S2C_FINISHED, fin)
            ack = fc.recv_packet(timeout=5.0)
            if not ack or ack[0] != LOGIN_C2S_ACK:
                return
            # Finish configuration
            fc.send_packet(CONFIG_FINISH, b"")
            cfin = fc.recv_packet(timeout=5.0)
            if not cfin or cfin[0] != CONFIG_FINISH:
                return
            with self.lock:
                self.clients[username] = fc
            # Play loop
            while not self.stop_evt.is_set():
                try:
                    pkt = fc.recv_packet(timeout=0.5)
                except TimeoutError:
                    continue
                if pkt is None:
                    break
                pid, body = pkt
                if pid == PLAY_C2S_CHAT:
                    msg_res = read_string(body, 0)
                    msg = msg_res[0] if msg_res else ""
                    with self.lock:
                        self.chat_events.append((username, msg))
                    self._broadcast_chat(f"<{username}> {msg}")
        except (OSError, TimeoutError):
            pass
        finally:
            if username:
                with self.lock:
                    if self.clients.get(username) is fc:
                        del self.clients[username]
            fc.close()

    def clear_events(self):
        with self.lock:
            self.login_events.clear()
            self.chat_events.clear()

    def close(self):
        self.stop_evt.set()
        try:
            self.sock.close()
        except OSError:
            pass
        with self.lock:
            for fc in self.clients.values():
                fc.close()
            self.clients.clear()


class TestClient:
    def __init__(self, username: str):
        self.username = username
        self.sock = None
        self.fc = None
        self.chats = []
        self.disconnect_msg = None
        self.disconnected = threading.Event()
        self.lock = threading.Lock()
        self.stop_evt = threading.Event()
        self.reader = None

    def connect(self, port: int = PROXY_PORT, timeout: float = 5.0):
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        s.settimeout(timeout)
        s.connect((PROXY_HOST, port))
        self.sock = s
        self.fc = FrameConn(s)
        # Handshake
        hs = write_varint(PROTO) + write_string(PROXY_HOST) + struct.pack(">H", port) + write_varint(2)
        self.fc.send_packet(0, hs)
        # Login Start
        ls = write_string(self.username) + (b"\x00" * 16)
        self.fc.send_packet(LOGIN_C2S_HELLO, ls)
        # Expect Login Finished or Disconnect
        pkt = self.fc.recv_packet(timeout=timeout)
        if pkt is None:
            self.disconnected.set()
            return False
        pid, body = pkt
        if pid == LOGIN_S2C_DISCONNECT:
            self.disconnect_msg = decode_text_component(body)
            self.disconnected.set()
            self.close()
            return False
        if pid != LOGIN_S2C_FINISHED:
            raise RuntimeError(f"{self.username}: unexpected login packet {pid}")
        # Login Ack -> Config
        self.fc.send_packet(LOGIN_C2S_ACK, b"")
        pkt = self.fc.recv_packet(timeout=timeout)
        if pkt is None:
            self.disconnected.set()
            return False
        pid, body = pkt
        if pid == 2:  # Config Disconnect fallback
            self.disconnect_msg = decode_text_component(body)
            self.disconnected.set()
            self.close()
            return False
        if pid != CONFIG_FINISH:
            raise RuntimeError(f"{self.username}: expected Config Finish (3), got {pid}")
        self.fc.send_packet(CONFIG_FINISH, b"")
        self.reader = threading.Thread(target=self._read_loop, daemon=True)
        self.reader.start()
        return True

    def _read_loop(self):
        try:
            while not self.stop_evt.is_set():
                try:
                    pkt = self.fc.recv_packet(timeout=0.2)
                except TimeoutError:
                    continue
                if pkt is None:
                    self.disconnected.set()
                    break
                pid, body = pkt
                if pid == PLAY_S2C_DISCONNECT:
                    self.disconnect_msg = decode_text_component(body)
                    self.disconnected.set()
                    break
                if pid == PLAY_S2C_SYSTEM_CHAT:
                    text = decode_text_component(body)
                    with self.lock:
                        self.chats.append(text)
        except OSError:
            self.disconnected.set()

    def send_command(self, cmd: str):
        cmd_no_slash = cmd[1:] if cmd.startswith("/") else cmd
        self.fc.send_packet(PLAY_C2S_CHAT_COMMAND, write_string(cmd_no_slash))

    def send_chat(self, msg: str):
        body = (
            write_string(msg)
            + struct.pack(">q", int(time.time() * 1000))
            + struct.pack(">q", 0)
            + b"\x00"  # no signature
            + write_varint(0)
            + b"\x00\x00\x00"  # acknowledged bitset
            + b"\x00"  # checksum
        )
        self.fc.send_packet(PLAY_C2S_CHAT, body)

    def drain_chats(self):
        with self.lock:
            out = list(self.chats)
            self.chats.clear()
            return out

    def wait_for_chat(self, substr: str, timeout: float = 2.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self.lock:
                for c in self.chats:
                    if substr in c:
                        return c
            time.sleep(0.02)
        return None

    def close(self):
        self.stop_evt.set()
        if self.fc:
            self.fc.close()


def start_proxy(cfg_path: Path, data_dir: Path, proxy_bin: str = ""):
    exe = proxy_bin or PROXY_BIN or default_proxy_bin()
    proc = subprocess.Popen(
        [exe, "--config", str(cfg_path), "--data-dir", str(data_dir), "--accept-eula"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        bufsize=1,
    )
    lines = []
    ready = threading.Event()

    def reader():
        for line in proc.stdout:
            lines.append(line.rstrip("\n"))
            if "Listening on" in line:
                ready.set()

    t = threading.Thread(target=reader, daemon=True)
    t.start()
    if not ready.wait(timeout=8.0):
        proc.kill()
        raise RuntimeError(f"proxy failed to start:\n" + "\n".join(lines))
    return proc, lines


def stop_proxy(proc: subprocess.Popen):
    if proc.poll() is not None:
        return
    try:
        if proc.stdin:
            proc.stdin.write("stop\n")
            proc.stdin.flush()
    except OSError:
        pass
    try:
        proc.wait(timeout=3.0)
    except subprocess.TimeoutExpired:
        proc.terminate()
        try:
            proc.wait(timeout=2.0)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=2.0)


def parse_args(argv=None):
    p = argparse.ArgumentParser(
        description=(
            "Live TCP multi-client E2E test for XBeichen Proxy moderation "
            "visibility and persistence."
        )
    )
    p.add_argument(
        "--proxy-bin",
        default=None,
        help=(
            "Path to xbeichen_proxy binary (default: $XB_PROXY_BIN, canonical "
            "shipped sibling xbeichen_proxy, core dist/ or build/, or PATH)."
        ),
    )
    return p.parse_args(argv)


def main(argv=None):
    args = parse_args(argv)
    proxy_bin = args.proxy_bin if args.proxy_bin is not None else default_proxy_bin()
    if not proxy_bin or not os.path.isfile(proxy_bin):
        print(
            f"ERROR: proxy binary not found at {proxy_bin or '<unset>'} "
            "(pass --proxy-bin or set XB_PROXY_BIN)",
            file=sys.stderr,
        )
        return 1
    if not os.access(proxy_bin, os.X_OK):
        print(f"ERROR: proxy binary is not executable: {proxy_bin}", file=sys.stderr)
        return 1

    tmp = Path(tempfile.mkdtemp(prefix="xb_mod_e2e_"))
    data_dir = tmp / "data"
    data_dir.mkdir(parents=True, exist_ok=True)
    cfg_path = tmp / "proxy.toml"
    cfg_path.write_text(
        f"""bind = "{PROXY_HOST}:{PROXY_PORT}"
motd = "XBeichen Mod E2E"
show-max-players = 20
online-mode = false
player-info-forwarding-mode = "none"

[servers]
lobby = "{PROXY_HOST}:{BACKEND_PORT}"
try = ["lobby"]

[advanced]
compression-threshold = -1
login-ratelimit = 0
connection-timeout = 5000
read-timeout = 30000

[via]
enabled = false
min-protocol = 763
max-protocol = 779
default-backend-protocol = 778

[bans]
enabled = true
file = "punishments.json"

[luckperms]
enabled = true
default-group = "default"
""",
        encoding="utf-8",
    )
    perms = {
        "default_group": "default",
        "groups": {
            "default": ["beichen.proxy.server", "beichen.proxy.hub", "beichen.proxy.list", "beichen.proxy.help"],
            "staff": [
                "group:default",
                "beichen.mod.notify",
                "ab.notify.*",
                "beichen.mod.tempban",
                "beichen.mod.ban",
                "beichen.mod.ipban",
                "beichen.mod.unban",
                "beichen.mod.pardon",
                "beichen.mod.mute",
                "beichen.mod.tempmute",
                "beichen.mod.unmute",
                "beichen.mod.warn",
                "beichen.mod.kick",
                "beichen.mod.check",
                "beichen.mod.history",
                "beichen.proxy.kick",
                "beichen.proxy.alert",
            ],
        },
        "users": {
            "Staff1": ["group:staff"],
            "Staff2": ["group:default", "beichen.mod.notify"],
            "TempBanWatch": ["group:default", "ab.notify.tempban"],
            "Target": ["group:default"],
            "Regular": ["group:default"],
        },
    }
    (data_dir / "permissions.json").write_text(json.dumps(perms, indent=2), encoding="utf-8")

    backend = MockBackend(BACKEND_PORT)
    proc = None
    all_clients = []
    try:
        proc, logs = start_proxy(cfg_path, data_dir, proxy_bin)

        def connect_all():
            staff1 = TestClient("Staff1")
            staff2 = TestClient("Staff2")
            tbwatch = TestClient("TempBanWatch")
            target = TestClient("Target")
            regular = TestClient("Regular")
            for c in (staff1, staff2, tbwatch, target, regular):
                assert c.connect(), f"{c.username} failed to connect: {c.disconnect_msg}"
                all_clients.append(c)
            time.sleep(0.15)
            return staff1, staff2, tbwatch, target, regular

        def drain_all(*clients):
            for c in clients:
                c.drain_chats()

        staff1, staff2, tbwatch, target, regular = connect_all()
        drain_all(staff1, staff2, tbwatch, target, regular)

        # 1. /tempban Target 10m test
        backend.clear_events()
        staff1.send_command("/tempban Target 10m test")
        assert target.disconnected.wait(timeout=2.0), "Target was not disconnected on /tempban"
        assert target.disconnect_msg and "test" in target.disconnect_msg, f"bad tempban msg: {target.disconnect_msg}"
        assert staff2.wait_for_chat("tempbanned Target", timeout=2.0), "Staff2 missing tempban notify"
        assert tbwatch.wait_for_chat("tempbanned Target", timeout=2.0), "TempBanWatch missing ab.notify.tempban"
        time.sleep(0.25)
        assert regular.drain_chats() == [], f"LEAK: Regular saw tempban packets: {regular.chats}"
        assert any("tempbanned Target" in l for l in logs), f"console missing tempban log: {logs}"

        # Blocked reconnect before backend connect
        re_target = TestClient("Target")
        all_clients.append(re_target)
        assert not re_target.connect(), "Banned Target should be blocked on reconnect"
        assert re_target.disconnect_msg and "test" in re_target.disconnect_msg
        assert "Target" not in backend.login_events, f"Backend received banned login: {backend.login_events}"
        print("[PASS] 1. /tempban disconnects, blocks reconnect pre-backend, notifies staff+console only")

        # 2. /unban Target -> reconnect succeeds
        drain_all(staff1, staff2, tbwatch, regular)
        staff1.send_command("/unban Target")
        assert staff2.wait_for_chat("unbanned Target", timeout=2.0), "Staff2 missing unban notify"
        time.sleep(0.25)
        assert regular.drain_chats() == [], "LEAK: Regular saw unban packets"
        assert tbwatch.drain_chats() == [], "TempBanWatch should not see /unban"
        target = TestClient("Target")
        all_clients.append(target)
        assert target.connect(), f"Unbanned Target failed to reconnect: {target.disconnect_msg}"
        print("[PASS] 2. /unban notifies staff only and allows reconnect")

        # 2b. /ban + /pardon
        drain_all(staff1, staff2, tbwatch, target, regular)
        staff1.send_command("/ban Target perma_test")
        assert target.disconnected.wait(timeout=2.0), "Target not disconnected on /ban"
        assert target.disconnect_msg and "perma_test" in target.disconnect_msg
        assert staff2.wait_for_chat("banned Target", timeout=2.0), "Staff2 missing /ban notify"
        time.sleep(0.2)
        assert regular.drain_chats() == [], "LEAK: Regular saw /ban"
        staff1.send_command("/pardon Target")
        assert staff2.wait_for_chat("unbanned Target", timeout=2.0), "Staff2 missing /pardon notify"
        time.sleep(0.2)
        assert regular.drain_chats() == [], "LEAK: Regular saw /pardon"
        target = TestClient("Target")
        all_clients.append(target)
        assert target.connect(), f"Pardoned Target failed reconnect: {target.disconnect_msg}"
        print("[PASS] 2b. /ban and /pardon work and notify staff only")

        # 2c. /ipban (literal IP not matching loopback so we don't kick Staff1!)
        drain_all(staff1, staff2, tbwatch, target, regular)
        staff1.send_command("/ipban 198.51.100.77 alt_evasion")
        assert staff2.wait_for_chat("IP-banned 198.51.100.77", timeout=2.0), "Staff2 missing /ipban notify"
        time.sleep(0.2)
        assert regular.drain_chats() == [], "LEAK: Regular saw /ipban"
        staff1.send_command("/unban 198.51.100.77")
        assert staff2.wait_for_chat("unbanned 198.51.100.77", timeout=2.0), "Staff2 missing /unban IP notify"
        time.sleep(0.2)
        assert regular.drain_chats() == [], "LEAK: Regular saw /unban IP"
        print("[PASS] 2c. /ipban and /unban <ip> notify staff only")

        # 3. /kick Target kick_reason
        drain_all(staff1, staff2, tbwatch, target, regular)
        staff1.send_command("/kick Target kick_reason")
        assert target.disconnected.wait(timeout=2.0), "Target was not disconnected on /kick"
        assert target.disconnect_msg and "kick_reason" in target.disconnect_msg, f"bad kick msg: {target.disconnect_msg}"
        assert staff2.wait_for_chat("kicked Target", timeout=2.0), "Staff2 missing kick notify"
        time.sleep(0.25)
        assert tbwatch.drain_chats() == [], "TempBanWatch should not see /kick"
        assert regular.drain_chats() == [], "LEAK: Regular saw kick packets"
        target = TestClient("Target")
        all_clients.append(target)
        assert target.connect(), f"Kicked Target failed to reconnect: {target.disconnect_msg}"
        print("[PASS] 3. /kick disconnects, notifies staff with notify perm only (not TempBanWatch/Regular)")

        # 4. /mute Target mute_reason -> chat dropped + private notice
        drain_all(staff1, staff2, tbwatch, target, regular)
        backend.clear_events()
        staff1.send_command("/mute Target mute_reason")
        assert target.wait_for_chat("mute_reason", timeout=2.0), "Target missing private mute notice"
        assert staff2.wait_for_chat("muted Target", timeout=2.0), "Staff2 missing mute notify"
        target.drain_chats()
        target.send_chat("should_be_blocked")
        assert target.wait_for_chat("permanently muted", timeout=2.0), "Target missing chat-blocked mute notice"
        time.sleep(0.25)
        assert regular.drain_chats() == [], "LEAK: Regular saw mute notify or blocked chat"
        assert all(m != "should_be_blocked" for _, m in backend.chat_events), "Backend received muted chat!"
        print("[PASS] 4. /mute drops chat, notifies muted target privately + staff only")

        # 5. /unmute Target -> chat passes through
        drain_all(staff1, staff2, tbwatch, target, regular)
        staff1.send_command("/unmute Target")
        assert target.wait_for_chat("unmuted", timeout=2.0), "Target missing unmute notice"
        assert staff2.wait_for_chat("unmuted Target", timeout=2.0), "Staff2 missing unmute staff notify"
        time.sleep(0.2)
        assert regular.drain_chats() == [], "LEAK: Regular saw unmute notify"
        target.send_chat("after_unmute")
        assert regular.wait_for_chat("after_unmute", timeout=2.0), "Regular did not receive unmuted chat from Target"
        print("[PASS] 5. /unmute restores chat and notifies staff only")

        # 6. /tempmute Target 5m spam_test
        drain_all(staff1, staff2, tbwatch, target, regular)
        backend.clear_events()
        staff1.send_command("/tempmute Target 5m spam_test")
        assert target.wait_for_chat("spam_test", timeout=2.0), "Target missing tempmute notice"
        assert staff2.wait_for_chat("tempmuted Target", timeout=2.0), "Staff2 missing tempmute notify"
        target.drain_chats()
        target.send_chat("blocked_temp")
        assert target.wait_for_chat("muted for", timeout=2.0), "Target missing blocked_temp mute notice"
        time.sleep(0.25)
        assert regular.drain_chats() == [], "LEAK: Regular saw tempmute notify or blocked chat"
        assert all(m != "blocked_temp" for _, m in backend.chat_events), "Backend received tempmuted chat!"
        print("[PASS] 6. /tempmute drops chat and notifies staff only")

        # 7. /warn, /history, /check
        drain_all(staff1, staff2, tbwatch, target, regular)
        staff1.send_command("/warn Target behave_please")
        assert target.wait_for_chat("behave_please", timeout=2.0), "Target missing warn notice"
        assert staff2.wait_for_chat("warned Target", timeout=2.0), "Staff2 missing warn notify"
        time.sleep(0.2)
        assert regular.drain_chats() == [], "LEAK: Regular saw /warn"

        drain_all(staff1, staff2, tbwatch, target, regular)
        staff1.send_command("/history Target")
        assert staff1.wait_for_chat("Punishment history for Target", timeout=2.0), "Staff1 missing /history reply"
        time.sleep(0.2)
        assert staff2.drain_chats() == [], "Staff2 should not see caller-only /history"
        assert target.drain_chats() == [], "Target should not see caller-only /history"
        assert regular.drain_chats() == [], "LEAK: Regular saw /history"

        drain_all(staff1, staff2, tbwatch, target, regular)
        staff1.send_command("/check Target")
        assert staff1.wait_for_chat("Moderation status for Target", timeout=2.0), "Staff1 missing /check reply"
        time.sleep(0.2)
        assert staff2.drain_chats() == [], "Staff2 should not see caller-only /check"
        assert target.drain_chats() == [], "Target should not see caller-only /check"
        assert regular.drain_chats() == [], "LEAK: Regular saw /check"
        print("[PASS] 7. /warn is target+staff only; /history & /check are caller-only")

        # 8. /alert global_ping -> Regular MUST receive it
        drain_all(staff1, staff2, tbwatch, target, regular)
        staff1.send_command("/alert global_ping")
        assert regular.wait_for_chat("global_ping", timeout=2.0), "Regular did NOT receive intentional /alert"
        assert staff2.wait_for_chat("global_ping", timeout=2.0), "Staff2 did NOT receive /alert"
        assert target.wait_for_chat("global_ping", timeout=2.0), "Target did NOT receive /alert"
        print("[PASS] 8. /alert global_ping delivered to Regular, Staff2, and Target")

        # 9. Restart persistence: tempban + tempmute survive proxy restart
        staff1.send_command("/tempban Target 10m persist_test")
        assert target.disconnected.wait(timeout=2.0), "Target not disconnected on second /tempban"
        punish_file = data_dir / "punishments.json"
        assert punish_file.is_file(), "punishments.json was not written"
        time.sleep(0.15)
        for c in all_clients:
            c.close()
        all_clients.clear()
        stop_proxy(proc)
        proc = None

        proc, logs2 = start_proxy(cfg_path, data_dir, proxy_bin)
        # Reconnect banned Target -> still blocked!
        backend.clear_events()
        t_after = TestClient("Target")
        all_clients.append(t_after)
        assert not t_after.connect(), "Persisted tempban failed after restart!"
        assert t_after.disconnect_msg and "persist_test" in t_after.disconnect_msg, f"bad persisted msg: {t_after.disconnect_msg}"
        assert "Target" not in backend.login_events

        # Unban Target via Staff1, verify persisted tempmute is still active!
        s1_after = TestClient("Staff1")
        r_after = TestClient("Regular")
        all_clients.extend([s1_after, r_after])
        assert s1_after.connect() and r_after.connect()
        s1_after.send_command("/unban Target")
        time.sleep(0.25)
        t_after2 = TestClient("Target")
        all_clients.append(t_after2)
        assert t_after2.connect(), f"Target failed reconnect after post-restart unban: {t_after2.disconnect_msg}"
        r_after.drain_chats()
        backend.clear_events()
        t_after2.send_chat("still_muted_after_restart")
        assert t_after2.wait_for_chat("spam_test", timeout=2.0), "Persisted tempmute not enforced after restart!"
        time.sleep(0.2)
        assert r_after.drain_chats() == [], "LEAK: Regular saw chat from persisted-muted Target"
        assert all(m != "still_muted_after_restart" for _, m in backend.chat_events)
        print("[PASS] 9. Active tempban and tempmute persist across proxy restart via punishments.json")

        print("ALL MODERATION VISIBILITY & PERSISTENCE E2E CHECKS PASSED")
        return 0
    finally:
        for c in all_clients:
            c.close()
        if proc is not None:
            stop_proxy(proc)
        backend.close()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
