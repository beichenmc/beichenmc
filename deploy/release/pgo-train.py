#!/usr/bin/env python3
"""
pgo-train.py — Standalone local PGO training workload for BeichenMC.

Runs an instrumented `beichenmc` binary in a throwaway temp directory bound to
127.0.0.1 ephemeral ports with a dedicated training seed (default: 20261127,
distinct from measurement seed 332303982), exercising BOTH:
  1. Multi-dimension live `/pregen` (overworld, the_nether, the_end) — covers
     worldgen noise, aquifers, carvers, surface rules, structures, features,
     lighting, streaming NBT encoding, zlib framing, and Anvil region I/O.
  2. Live server tick-loop workload via RCON (entity spawns/AI/physics, block
     edits/lighting, chunk queries, forced saves, profiling, commands) — ensures
     LLVM PGO keeps live-tick MSPT paths hot alongside chunk generation.

Clean `/stop` flushes LLVM `.profraw` files to `--prof-dir`.
"""
import argparse
import hashlib
import math
import os
import re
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


# Minecraft 26.4 protocol constants (verified against crates/data/src/{lib,packets}.rs).
MC_PROTOCOL_VERSION = 778
# Login
S2C_LOGIN_DISCONNECT = 0
S2C_LOGIN_FINISHED = 2
S2C_LOGIN_COMPRESSION = 3
C2S_LOGIN_HELLO = 0
C2S_LOGIN_ACK = 3
# Configuration
S2C_CFG_FINISH = 3
S2C_CFG_KEEP_ALIVE = 4
S2C_CFG_SELECT_KNOWN_PACKS = 15
C2S_CFG_CLIENT_INFO = 0
C2S_CFG_FINISH = 3
C2S_CFG_KEEP_ALIVE = 4
C2S_CFG_SELECT_KNOWN_PACKS = 7
# Play
S2C_PLAY_CHUNK_BATCH_FINISHED = 12
S2C_PLAY_DISCONNECT = 33
S2C_PLAY_GAME_EVENT = 40
S2C_PLAY_KEEP_ALIVE = 46
S2C_PLAY_PLAYER_POSITION = 74
C2S_PLAY_ACCEPT_TELEPORT = 0
C2S_PLAY_CHUNK_BATCH_RECEIVED = 11
C2S_PLAY_CLIENT_TICK_END = 13
C2S_PLAY_KEEP_ALIVE = 28
C2S_PLAY_MOVE_POS_ROT = 31
C2S_PLAY_PLAYER_LOADED = 44


def _enc_varint(val: int) -> bytes:
    val &= 0xFFFFFFFF
    out = bytearray()
    while True:
        b = val & 0x7F
        val >>= 7
        if val:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def _dec_varint(buf: bytes, off: int = 0):
    res = 0
    shift = 0
    while True:
        b = buf[off]
        off += 1
        res |= (b & 0x7F) << shift
        if not (b & 0x80):
            if res & 0x80000000:
                res -= 0x100000000
            return res, off
        shift += 7
        if shift >= 35:
            raise ValueError("VarInt too long")


def _enc_str(s: str) -> bytes:
    raw = s.encode("utf-8")
    return _enc_varint(len(raw)) + raw


def _offline_uuid(name: str) -> bytes:
    raw = bytearray(hashlib.md5(f"OfflinePlayer:{name}".encode("utf-8")).digest())
    raw[6] = (raw[6] & 0x0F) | 0x30
    raw[8] = (raw[8] & 0x3F) | 0x80
    return bytes(raw)


class LoopbackPlayBot:
    """Minimal pure-Python Java 26.4 TCP client for PGO training of beichen-net,
    zlib packet framing, chunk batch streaming, entity sync, and movement ticks."""

    def __init__(self, host: str, port: int, name: str, idx: int, patrol_radius: float = 48.0):
        self.host = host
        self.port = port
        self.name = name
        self.idx = idx
        self.patrol_radius = patrol_radius
        self.threshold = -1
        self.joined = False
        self.rx_packets = 0
        self.rx_bytes = 0
        self.tx_moves = 0
        self.err = None

    def _recv_exact(self, sock: socket.socket, n: int) -> bytes:
        buf = bytearray()
        while len(buf) < n:
            chunk = sock.recv(n - len(buf))
            if not chunk:
                raise EOFError("closed")
            buf.extend(chunk)
        return bytes(buf)

    def _read_varint_sock(self, sock: socket.socket) -> int:
        res = 0
        shift = 0
        while True:
            b = self._recv_exact(sock, 1)[0]
            res |= (b & 0x7F) << shift
            if not (b & 0x80):
                return res
            shift += 7
            if shift >= 35:
                raise ValueError("VarInt too long")

    def _send_packet(self, sock: socket.socket, pkt_id: int, payload: bytes = b"") -> None:
        raw = _enc_varint(pkt_id) + payload
        if self.threshold >= 0:
            if len(raw) >= self.threshold:
                comp = zlib.compress(raw, level=1)
                frame = _enc_varint(len(raw)) + comp
            else:
                frame = b"\x00" + raw
        else:
            frame = raw
        sock.sendall(_enc_varint(len(frame)) + frame)

    def _recv_packet(self, sock: socket.socket, poll_timeout: float = None):
        if poll_timeout is not None:
            sock.settimeout(poll_timeout)
        first = self._recv_exact(sock, 1)[0]
        if poll_timeout is not None:
            sock.settimeout(5.0)
        res = first & 0x7F
        shift = 7
        b = first
        while b & 0x80:
            if shift >= 35:
                raise ValueError("VarInt too long")
            b = self._recv_exact(sock, 1)[0]
            res |= (b & 0x7F) << shift
            shift += 7
        frame_len = res
        frame = self._recv_exact(sock, frame_len)
        self.rx_bytes += frame_len
        if self.threshold >= 0:
            uncomp_len, off = _dec_varint(frame, 0)
            body = frame[off:] if uncomp_len == 0 else zlib.decompress(frame[off:])
        else:
            body = frame
        pkt_id, off = _dec_varint(body, 0)
        self.rx_packets += 1
        return pkt_id, body[off:]

    def run(self, stop_evt: threading.Event) -> None:
        sock = None
        try:
            sock = socket.create_connection((self.host, self.port), timeout=10.0)
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            sock.settimeout(5.0)

            # 1. Handshake (Intention = 2 Login) + Login Hello
            hs = (
                _enc_varint(MC_PROTOCOL_VERSION)
                + _enc_str(self.host)
                + struct.pack(">H", self.port)
                + _enc_varint(2)
            )
            self._send_packet(sock, 0, hs)
            self._send_packet(sock, C2S_LOGIN_HELLO, _enc_str(self.name) + _offline_uuid(self.name))

            # 2. Login loop (26.4 defers compression activation until LoginFinished/LoginAck)
            pending_threshold = -1
            while not stop_evt.is_set():
                pid, data = self._recv_packet(sock)
                if pid == S2C_LOGIN_COMPRESSION:
                    pending_threshold, _ = _dec_varint(data, 0)
                elif pid == S2C_LOGIN_FINISHED:
                    self._send_packet(sock, C2S_LOGIN_ACK)
                    if pending_threshold >= 0 and data and (data[-1] & 2):
                        self.threshold = pending_threshold
                    break
                elif pid == S2C_LOGIN_DISCONNECT:
                    self.err = "login_disconnect"
                    return

            # 3. Configuration phase
            client_info = (
                _enc_str("en_us")
                + struct.pack(">b", 6)        # view_distance = 6
                + _enc_varint(0)              # chat_visibility = FULL
                + struct.pack(">BB", 1, 0x7F) # chat_colors=true, skin parts
                + _enc_varint(1)              # main_hand = RIGHT
                + struct.pack(">BB", 0, 1)    # text_filtering=false, allows_listing=true
                + _enc_varint(0)              # particle_status = ALL
            )
            self._send_packet(sock, C2S_CFG_CLIENT_INFO, client_info)

            while not stop_evt.is_set():
                pid, data = self._recv_packet(sock)
                if pid == S2C_CFG_SELECT_KNOWN_PACKS:
                    self._send_packet(sock, C2S_CFG_SELECT_KNOWN_PACKS, data)
                elif pid == S2C_CFG_KEEP_ALIVE:
                    self._send_packet(sock, C2S_CFG_KEEP_ALIVE, data)
                elif pid == S2C_CFG_FINISH:
                    self._send_packet(sock, C2S_CFG_FINISH)
                    break

            # 4. Play phase: drain incoming chunks/entity updates & walk smoothly across
            # chunk borders (~48-block radius patrol) to exercise chunk streaming, view
            # ticket shifts, entity-sync pairing, and movement physics.
            self.joined = True
            origin = None
            cur_x, cur_y, cur_z = 0.0, 64.0, 0.0
            loaded_sent = False
            next_move = time.monotonic() + 0.25
            tick_i = 0

            while not stop_evt.is_set():
                try:
                    pid, data = self._recv_packet(sock, poll_timeout=0.05)
                    if pid == S2C_PLAY_KEEP_ALIVE:
                        self._send_packet(sock, C2S_PLAY_KEEP_ALIVE, data)
                    elif pid == S2C_PLAY_CHUNK_BATCH_FINISHED:
                        self._send_packet(sock, C2S_PLAY_CHUNK_BATCH_RECEIVED, struct.pack(">f", 25.0))
                    elif pid == S2C_PLAY_PLAYER_POSITION:
                        tp_id, off = _dec_varint(data, 0)
                        x, y, z, y_rot, x_rot = 0.0, 64.0, 0.0, 0.0, 0.0
                        if len(data) >= off + 56:
                            x, y, z, _dx, _dy, _dz, y_rot, x_rot = struct.unpack_from(">ddddddff", data, off)
                            cur_x, cur_y, cur_z = x, y, z
                            if origin is None:
                                origin = (x, y, z)
                        elif len(data) >= off + 24:
                            x, y, z = struct.unpack_from(">ddd", data, off)
                            cur_x, cur_y, cur_z = x, y, z
                            if origin is None:
                                origin = (x, y, z)
                        ack = _enc_varint(tp_id) + struct.pack(">dddff", x, y, z, y_rot, x_rot)
                        self._send_packet(sock, C2S_PLAY_ACCEPT_TELEPORT, ack)
                    elif pid == S2C_PLAY_GAME_EVENT:
                        if data and data[0] == 13 and not loaded_sent:
                            self._send_packet(sock, C2S_PLAY_PLAYER_LOADED)
                            loaded_sent = True
                    elif pid == S2C_PLAY_DISCONNECT:
                        break
                except socket.timeout:
                    pass

                now = time.monotonic()
                if origin is not None and now >= next_move:
                    if not loaded_sent:
                        self._send_packet(sock, C2S_PLAY_PLAYER_LOADED)
                        loaded_sent = True
                    next_move = now + 0.05
                    tick_i += 1
                    # Smooth <=0.22 block/tick walk along a wide figure-8/orbit crossing
                    # multiple 16x16 chunk boundaries per bot.
                    heading = (self.idx * 0.785398) + (tick_i * 0.025)
                    target_x = origin[0] + math.cos(heading) * self.patrol_radius
                    target_z = origin[2] + math.sin(heading * 2.0) * (self.patrol_radius * 0.75)
                    dx = target_x - cur_x
                    dz = target_z - cur_z
                    dist = math.hypot(dx, dz)
                    step_len = min(0.22, dist)
                    if dist > 1e-4:
                        cur_x += (dx / dist) * step_len
                        cur_z += (dz / dist) * step_len
                    yaw = (math.degrees(math.atan2(-dx, dz))) % 360.0
                    move_payload = struct.pack(">dddffB", cur_x, cur_y, cur_z, yaw, 0.0, 1)
                    self._send_packet(sock, C2S_PLAY_MOVE_POS_ROT, move_payload)
                    self._send_packet(sock, C2S_PLAY_CLIENT_TICK_END)
                    self.tx_moves += 1
        except Exception as e:
            if not stop_evt.is_set():
                self.err = str(e)
        finally:
            if sock is not None:
                try:
                    sock.close()
                except OSError:
                    pass


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class RconClient:
    def __init__(self, host: str, port: int, password: str, timeout: float = 10.0):
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        self.req_id = 1
        self._send(3, password)
        rid, rtype, _ = self._recv()
        if rid == -1:
            raise RuntimeError("RCON authentication failed")

    def _send(self, ptype: int, payload: str) -> int:
        rid = self.req_id
        self.req_id += 1
        data = payload.encode("utf-8") + b"\x00\x00"
        pkt = struct.pack("<iii", len(data) + 8, rid, ptype) + data
        self.sock.sendall(pkt)
        return rid

    def _recv_exact(self, n: int) -> bytes:
        buf = bytearray()
        while len(buf) < n:
            chunk = self.sock.recv(n - len(buf))
            if not chunk:
                raise EOFError("RCON connection closed")
            buf.extend(chunk)
        return bytes(buf)

    def _recv(self):
        (length,) = struct.unpack("<i", self._recv_exact(4))
        body = self._recv_exact(length)
        rid, ptype = struct.unpack("<ii", body[:8])
        text = body[8:-2].decode("utf-8", errors="replace")
        return rid, ptype, text

    def cmd(self, command: str) -> str:
        self._send(2, command)
        _, _, text = self._recv()
        return text

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


def wait_for_rcon(port: int, password: str, proc: subprocess.Popen, log_path: Path, timeout_s: float = 90.0) -> RconClient:
    deadline = time.monotonic() + timeout_s
    last_err = None
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            tail = log_path.read_text(errors="replace")[-1500:] if log_path.exists() else ""
            raise RuntimeError(f"beichenmc exited prematurely (rc={proc.returncode}):\n{tail}")
        try:
            client = RconClient("127.0.0.1", port, password, timeout=5.0)
            client.sock.settimeout(30.0)
            return client
        except Exception as e:
            last_err = e
            time.sleep(0.25)
    tail = log_path.read_text(errors="replace")[-1500:] if log_path.exists() else ""
    raise RuntimeError(f"Timed out waiting for RCON on 127.0.0.1:{port}: {last_err}\n{tail}")


def run_pregen(rcon: RconClient, dim: str, radius: int, timeout_s: float = 600.0) -> float:
    t0 = time.monotonic()
    resp = rcon.cmd(f"pregen start {dim} square 0 0 {radius}").strip()
    print(f"[pgo-train] pregen {dim} r={radius}: {resp}", flush=True)
    if "no tiene" in resp.lower() or "error" in resp.lower() or "no encontr" in resp.lower():
        raise RuntimeError(f"pregen start failed for {dim}: {resp}")

    deadline = t0 + timeout_s
    seen_running = False
    while time.monotonic() < deadline:
        time.sleep(0.5)
        st = rcon.cmd("pregen progress").strip()
        if "Tarea en curso" in st or "%" in st:
            seen_running = True
        elif "No hay tareas" in st:
            if seen_running or (time.monotonic() - t0) > 1.5:
                dt = time.monotonic() - t0
                print(f"[pgo-train] pregen {dim} r={radius} done in {dt:.2f}s", flush=True)
                return dt
    raise RuntimeError(f"Timed out waiting for pregen {dim} r={radius}")


def stage_profile(repo_root: Path, dst_profiles: Path, seed: int, gen_threads: int) -> None:
    src = repo_root / "profiles" / "survival.toml"
    text = src.read_text(encoding="utf-8")
    # Strip plugins so standalone training does not require prebuilt wasm guests
    text = re.sub(r'^plugins\s*=.*$', 'plugins = []', text, flags=re.MULTILINE)
    if re.search(r'^seed\s*=', text, flags=re.MULTILINE):
        text = re.sub(r'^seed\s*=.*$', f'seed = {seed}', text, flags=re.MULTILINE)
    else:
        text = re.sub(r'^(\[world\])', f'\\1\nseed = {seed}', text, count=1, flags=re.MULTILINE)
    if re.search(r'^gen_threads\s*=', text, flags=re.MULTILINE):
        text = re.sub(r'^gen_threads\s*=.*$', f'gen_threads = {gen_threads}', text, flags=re.MULTILINE)
    else:
        text = re.sub(r'^(\[world\])', f'\\1\ngen_threads = {gen_threads}', text, count=1, flags=re.MULTILINE)
    dst_profiles.mkdir(parents=True, exist_ok=True)
    (dst_profiles / "survival.toml").write_text(text, encoding="utf-8")
    src_yml = repo_root / "profiles" / "survival.yml"
    if src_yml.is_file():
        (dst_profiles / "survival.yml").write_text(src_yml.read_text(encoding="utf-8"), encoding="utf-8")


def main() -> int:
    ap = argparse.ArgumentParser(description="Standalone PGO training runner for BeichenMC")
    ap.add_argument("--bin", required=True, help="Path to instrumented beichenmc binary")
    ap.add_argument("--prof-dir", required=True, help="Directory to write LLVM .profraw files")
    ap.add_argument("--repo", default=str(Path(__file__).resolve().parents[2]), help="BeichenMC repo root")
    ap.add_argument("--seed", type=int, default=20261127, help="Training world seed (default: 20261127)")
    ap.add_argument("--threads", type=int, default=4, help="world gen_threads (default: 4)")
    ap.add_argument("--overworld-radius", type=int, default=256, help="Overworld pregen radius in blocks")
    ap.add_argument("--nether-radius", type=int, default=192, help="Nether pregen radius in blocks")
    ap.add_argument("--end-radius", type=int, default=192, help="End pregen radius in blocks")
    ap.add_argument("--tick-seconds", type=float, default=12.0, help="Live tick workload duration in seconds")
    ap.add_argument("--readback-seconds", type=float, default=6.0, help="Post-restart Anvil .mca read-back workload duration in seconds (0 to disable)")
    ap.add_argument("--clients", type=int, default=8, help="Loopback Java 26.4 bot clients during live tick & read-back phases (0 to disable)")
    ap.add_argument("--mobs", type=int, default=160, help="Mob entities summoned for AI/physics/parallel entity-sync PGO coverage")
    ap.add_argument("--keep-workdir", action="store_true", help="Keep temporary server directory")
    args = ap.parse_args()

    bin_path = Path(args.bin).resolve()
    repo_root = Path(args.repo).resolve()
    prof_dir = Path(args.prof_dir).resolve()
    prof_dir.mkdir(parents=True, exist_ok=True)
    for old in prof_dir.glob("*.profraw"):
        old.unlink()

    game_port = pick_free_port()
    rcon_port = pick_free_port()
    rcon_pass = "beichen_pgo_train"

    workdir = Path(tempfile.mkdtemp(prefix="beichen_pgo_train_"))
    (workdir / "plugins").mkdir(exist_ok=True)
    stage_profile(repo_root, workdir / "profiles", args.seed, args.threads)

    (workdir / "eula.txt").write_text("eula=true\n", encoding="utf-8")
    (workdir / "server.properties").write_text(
        f"""server-ip=127.0.0.1
server-port={game_port}
online-mode=false
level-name=world
level-seed={args.seed}
enable-rcon=true
rcon.port={rcon_port}
rcon.password={rcon_pass}
view-distance=8
simulation-distance=6
spawn-protection=0
""",
        encoding="utf-8",
    )
    (workdir / "server.toml").write_text(
        """profile = "survival"
profiles_dir = "profiles"
plugins_dir = "plugins"

[rcon]
bind = "127.0.0.1"
""",
        encoding="utf-8",
    )

    print(f"[pgo-train] bin={bin_path} workdir={workdir} game={game_port} rcon={rcon_port} seed={args.seed}", flush=True)

    env = os.environ.copy()
    env["LLVM_PROFILE_FILE"] = str(prof_dir / "beichenmc-%p-%m.profraw")
    env["RUST_LOG"] = "info"

    log_path = workdir / "server.log"
    log_f = open(log_path, "wb")
    proc = subprocess.Popen(
        [str(bin_path), str(workdir / "server.toml")],
        cwd=str(workdir),
        env=env,
        stdout=log_f,
        stderr=subprocess.STDOUT,
    )

    try:
        rcon = wait_for_rcon(rcon_port, rcon_pass, proc, log_path, timeout_s=90.0)
        try:
            # Phase 1: Multi-dimension chunk generation + streaming NBT + zlib + Anvil IO
            if args.overworld_radius > 0:
                run_pregen(rcon, "minecraft:overworld", args.overworld_radius)
            if args.nether_radius > 0:
                run_pregen(rcon, "minecraft:the_nether", args.nether_radius)
            if args.end_radius > 0:
                run_pregen(rcon, "minecraft:the_end", args.end_radius)

            # Phase 2: Live tick-loop workload (entities, AI, physics, lighting, redstone,
            # fluids, TNT explosions, combat/damage, commands, saves) + loopback Java 26.4
            # bot clients crossing chunk borders to exercise beichen-net, zlib framing,
            # chunk streaming, entity sync, and player movement ticks.
            print(f"[pgo-train] starting live tick workload ({args.tick_seconds:.1f}s, clients={args.clients}, mobs={args.mobs})...", flush=True)
            setup_cmds = [
                "forceload add -80 -80 80 80",
                "time set day",
                "weather clear",
                "fill -16 100 -16 16 104 16 minecraft:stone",
                "fill -14 101 -14 14 103 14 minecraft:air",
                "fill -4 101 -4 4 101 4 minecraft:glowstone",
                # Redstone wire + repeater + piston circuit & flowing water for block/fluid ticks.
                "fill -10 105 -2 -4 105 -2 minecraft:redstone_wire",
                "setblock -11 105 -2 minecraft:redstone_block",
                "setblock -3 105 -2 minecraft:repeater[facing=west,delay=2]",
                "setblock -2 105 -2 minecraft:piston[facing=east]",
                "setblock -1 105 -2 minecraft:stone",
                "setblock 0 106 8 minecraft:water",
                "fill -2 105 6 2 105 10 minecraft:air",
            ]
            mob_types = ("zombie", "skeleton", "cow", "sheep", "pig", "chicken", "creeper", "spider")
            mob_count = max(0, args.mobs)
            for idx in range(mob_count):
                mob = mob_types[idx % len(mob_types)]
                ring = idx // len(mob_types)
                x = -40 + (idx % 10) * 9
                z = -40 + (ring % 10) * 9
                setup_cmds.append(f"summon minecraft:{mob} {x} 106 {z}")

            for c in setup_cmds:
                try:
                    rcon.cmd(c)
                except Exception as e:
                    print(f"[pgo-train] note: cmd '{c}' -> {e}", flush=True)

            def run_bot_wave(duration_s: float, label: str, extra_cmds: list) -> None:
                bot_stop = threading.Event()
                bots = []
                bot_threads = []
                for i in range(max(0, args.clients)):
                    bot = LoopbackPlayBot("127.0.0.1", game_port, f"PgoBot{i}", i, patrol_radius=48.0)
                    bots.append(bot)
                    t = threading.Thread(target=bot.run, args=(bot_stop,), daemon=True)
                    t.start()
                    bot_threads.append(t)

                t_end = time.monotonic() + duration_s
                step = 0
                while time.monotonic() < t_end:
                    time.sleep(1.5)
                    step += 1
                    try:
                        if step <= len(extra_cmds):
                            rcon.cmd(extra_cmds[step - 1])
                        elif step % 2 == 1:
                            rcon.cmd("tps")
                        else:
                            rcon.cmd("time add 200")
                    except Exception:
                        pass

                bot_stop.set()
                for t in bot_threads:
                    t.join(timeout=3.0)
                if bots:
                    joined = sum(1 for b in bots if b.joined)
                    rx_pkts = sum(b.rx_packets for b in bots)
                    rx_kib = sum(b.rx_bytes for b in bots) / 1024.0
                    tx_moves = sum(b.tx_moves for b in bots)
                    errs = [b.err for b in bots if b.err]
                    print(
                        f"[pgo-train] {label} loopback clients: {joined}/{len(bots)} joined play, "
                        f"rx={rx_pkts} packets ({rx_kib:.1f} KiB), tx={tx_moves} move ticks"
                        + (f", notes={errs[:2]}" if errs else ""),
                        flush=True,
                    )

            # Live phase dynamic commands: toggle redstone, detonate TNT, apply combat damage & effects.
            live_cmds = [
                "setblock -11 105 -2 minecraft:air",
                "summon minecraft:tnt 10 106 10",
                "setblock -11 105 -2 minecraft:redstone_block",
                "damage @e[type=minecraft:zombie,limit=12] 4 minecraft:generic",
                "effect give @e[type=minecraft:skeleton,limit=8] minecraft:speed 10 1",
                "setblock -11 105 -2 minecraft:air",
            ]
            run_bot_wave(args.tick_seconds, "live", live_cmds)

            try:
                rcon.cmd("save-all")
                time.sleep(1.0)
                rcon.cmd("stop")
            except Exception:
                pass
        finally:
            rcon.close()

        try:
            rc = proc.wait(timeout=45.0)
        except subprocess.TimeoutExpired:
            proc.terminate()
            rc = proc.wait(timeout=15.0)
        print(f"[pgo-train] phase 1+2 server exited rc={rc}", flush=True)

        # Phase 3: Cold restart against the saved Anvil `.mca` world so chunk
        # disk load, zlib inflate, NBT chunk decode, light read-back, and chunk
        # streaming from disk receive PGO coverage alongside fresh chunkgen.
        if args.readback_seconds > 0 and rc == 0:
            print(f"[pgo-train] phase 3: restarting against saved Anvil regions ({args.readback_seconds:.1f}s read-back)...", flush=True)
            proc = subprocess.Popen(
                [str(bin_path), str(workdir / "server.toml")],
                cwd=str(workdir),
                env=env,
                stdout=log_f,
                stderr=subprocess.STDOUT,
            )
            rcon = wait_for_rcon(rcon_port, rcon_pass, proc, log_path, timeout_s=90.0)
            try:
                # Spread bots across already-persisted regions to force Anvil `.mca` read-back.
                readback_cmds = [
                    "forceload add -160 -160 160 160",
                    "tps",
                    "forceload remove all",
                ]
                run_bot_wave(args.readback_seconds, "readback", readback_cmds)
                try:
                    rcon.cmd("stop")
                except Exception:
                    pass
            finally:
                rcon.close()
            try:
                rc = proc.wait(timeout=45.0)
            except subprocess.TimeoutExpired:
                proc.terminate()
                rc = proc.wait(timeout=15.0)
            print(f"[pgo-train] phase 3 read-back server exited rc={rc}", flush=True)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        log_f.close()
        if not args.keep_workdir:
            shutil.rmtree(workdir, ignore_errors=True)

    raws = sorted(prof_dir.glob("*.profraw"))
    total_bytes = sum(p.stat().st_size for p in raws)
    print(f"[pgo-train] collected {len(raws)} .profraw file(s), {total_bytes / (1024 * 1024):.2f} MiB total", flush=True)
    if not raws or total_bytes == 0:
        print("[pgo-train] ERROR: no non-empty .profraw files produced!", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
