#!/usr/bin/env python3
"""Live zero-drop hot-restart end-to-end verification for XBeichen.

Reuses the wire-parity client, RCON client and ManagedProcess helpers from
tools/wire_parity_diff.py. Starts the server under `--supervised`, joins three
clients, moves them to distinct chunks, gives items, sets a block, then drives
hot restarts while the clients keep sending movement:

  1. Successful handoff: same TCP sockets, no disconnect/login/configuration
     packets, keepalives continue, positions/inventory/block intact, movement
     works afterwards, PID changed and the old PID is gone. Reports the maximum
     packet gap observed across the restart.
  2. Rejected standby (work-dir `hot_restart_reject` marker): old worker keeps
     serving with every client still connected and RCON still reachable.
  3. Two successful restarts in a row.

Persistent fixtures (named cow, dropped item, chest with items, a summoned
arrow, a configured trial spawner, a composter level, a player in the Nether,
a scoreboard value and game rules including maxBlockModifications) are checked
to exist exactly once after every restart, across two restarts in a row.

Exits non-zero on any failed assertion.
"""

from __future__ import annotations

import argparse
import math
import os
import re
import shutil
import socket
import struct
import sys
import tempfile
import time
from typing import Any, Callable, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import wire_parity_diff as w  # noqa: E402

E2EError = w.E2EError
DEFAULT_RCON_PASSWORD = w.DEFAULT_RCON_PASSWORD
READY_RE = w.READY_XB_RE


class TrackedClient(w.WireParityClient):
    """WireParityClient that records packet timestamps and post-join login/teleport."""

    def __init__(self, host: str, port: int, name: str,
                 protocol: int = w.PROTOCOL_778) -> None:
        super().__init__(host, port, name, protocol=protocol, timeout=10.0)
        self.packet_times: list[float] = []
        self.keepalive_times: list[float] = []
        self.saw_disconnect = False
        self.saw_login_after_join = False
        self.saw_position_after_join = False
        self.joined = False
        self.chunk_batch_desired = 25.0
        self.chunk_receives: list[tuple[int, int]] = []
        self.chunk_forgets: list[tuple[int, int]] = []

    def send(self, packet_id: int, payload: bytes = b"") -> None:
        if packet_id == w.PLAY_SB_CHUNK_BATCH_RECEIVED:
            payload = w.encode_chunk_batch_received(self.chunk_batch_desired)
        super().send(packet_id, payload)

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        now = time.monotonic()
        self.packet_times.append(now)
        if pkt_id == w.PLAY_CB_DISCONNECT:
            self.saw_disconnect = True
        if self.joined:
            if pkt_id == w.PLAY_CB_LOGIN:
                self.saw_login_after_join = True
            if pkt_id == w.PLAY_CB_PLAYER_POSITION:
                self.saw_position_after_join = True
        if pkt_id == w.PLAY_CB_KEEP_ALIVE:
            self.keepalive_times.append(now)
        forget: Optional[tuple[int, int]] = None
        if pkt_id == w.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT and len(payload) >= 8:
            cx, cz = struct.unpack_from(">ii", payload, 0)
            self.chunk_receives.append((cx, cz))
        elif pkt_id == w.PLAY_CB_FORGET_LEVEL_CHUNK and len(payload) >= 8:
            cz, cx = struct.unpack_from(">ii", payload, 0)
            self.chunk_forgets.append((cx, cz))
            forget = (cx, cz)
        super().handle_play_packet(pkt_id, payload)
        if forget is not None:
            self.play.chunks.discard(forget)


class Checks:
    def __init__(self) -> None:
        self.items: list[tuple[str, bool, str]] = []

    def add(self, name: str, ok: bool, detail: Any = "") -> None:
        self.items.append((name, bool(ok), str(detail)))
        mark = "ok" if ok else "FAIL"
        print(f"  [{mark}] {name}" + (f": {detail}" if detail else ""))

    def require(self, name: str, ok: bool, detail: Any = "") -> None:
        self.add(name, ok, detail)
        if not ok:
            raise E2EError(f"{name}: {detail}")

    def failed(self) -> bool:
        return any(not ok for _, ok, _ in self.items)


def pid_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def read_pid(work_dir: str) -> int:
    path = os.path.join(work_dir, "hot_restart.pid")
    try:
        with open(path, "r", encoding="utf-8") as f:
            raw = f.read().strip()
        return int(raw) if raw else 0
    except Exception:
        return 0


def wait_for_pid(work_dir: str, old_pid: int, timeout: float = 10.0) -> int:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        pid = read_pid(work_dir)
        if pid > 0 and pid != old_pid and not pid_alive(old_pid):
            return pid
        time.sleep(0.02)
    raise E2EError(
        f"hot restart did not complete: pidfile={read_pid(work_dir)} old={old_pid} "
        f"old_alive={pid_alive(old_pid)}"
    )


def wait_for_log(mp: w.ManagedProcess, needle: str, timeout: float = 10.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        for line in list(mp.stdout_lines):
            if needle in line:
                return True
        if mp.proc.poll() is not None:
            return any(needle in line for line in list(mp.stdout_lines))
        time.sleep(0.02)
    return False


def rcon_reconnect(port: int, timeout: float = 10.0) -> w.RconClient:
    return w.connect_rcon_retry(port, DEFAULT_RCON_PASSWORD, timeout=timeout)


def rcon_exec(rcon: w.RconClient, port: int, command: str,
              timeout: float = 5.0) -> tuple[str, w.RconClient]:
    try:
        return rcon.exec(command, timeout=timeout), rcon
    except Exception:
        try:
            rcon.close()
        except Exception:
            pass
        fresh = rcon_reconnect(port, timeout=10.0)
        return fresh.exec(command, timeout=timeout), fresh


def send_moves(clients: list[TrackedClient], bases: list[tuple[float, float, float]],
               drift: float) -> list[tuple[float, float, float]]:
    out: list[tuple[float, float, float]] = []
    for c, (x, y, z) in zip(clients, bases):
        nx = x + drift
        c.send_move_pos(nx, y, z, on_ground=True)
        out.append((nx, y, z))
    return out


def pump_clients(clients: list[TrackedClient], duration: float,
                 tick: Optional[Callable[[], None]] = None) -> None:
    deadline = time.monotonic() + duration
    while time.monotonic() < deadline:
        if tick is not None:
            tick()
        for c in clients:
            c.drain_pending()
        time.sleep(0.01)


def all_others_see(clients: list[TrackedClient],
                   targets: list[tuple[float, float, float]],
                   tol: float = 1.25,
                   visible: Optional[set[int]] = None) -> bool:
    for i, c in enumerate(clients):
        if visible is not None and i not in visible:
            continue
        eid = c.play.player_id
        tx, ty, tz = targets[i]
        for j, other in enumerate(clients):
            if i == j:
                continue
            if visible is not None and j not in visible:
                continue
            pos = other.play.entity_positions.get(eid)
            if pos is None:
                return False
            if abs(pos[0] - tx) > tol or abs(pos[2] - tz) > tol:
                return False
    return True


def max_packet_gap(clients: list[TrackedClient], since: float) -> float:
    gap = 0.0
    for c in clients:
        times = [t for t in c.packet_times if t >= since]
        for a, b in zip(times, times[1:]):
            if b - a > gap:
                gap = b - a
    return gap


def join_clients(port: int, names: list[str], protocol: int) -> list[TrackedClient]:
    clients: list[TrackedClient] = []
    for name in names:
        c = TrackedClient("127.0.0.1", port, name, protocol=protocol)
        c.connect_and_join(timeout=15.0)
        c.joined = True
        clients.append(c)
    return clients


def move_to_bases(clients: list[TrackedClient],
                  bases: list[tuple[float, float, float]]) -> None:
    for c, (x, y, z) in zip(clients, bases):
        c.send_move_pos(x, y, z, on_ground=True)
    w.wait_until(
        clients,
        lambda: all_others_see(clients, bases),
        "clients visible at base positions",
        timeout=8.0,
    )
    w.pump_all(clients, duration=0.5)


def expected_chunks(bases: list[tuple[float, float, float]]) -> list[tuple[int, int]]:
    return [(math.floor(x / 16.0), math.floor(z / 16.0)) for x, _, z in bases]


def trigger_restart(
    checks: Checks,
    label: str,
    mp: w.ManagedProcess,
    rcon: w.RconClient,
    rcon_port: int,
    work_dir: str,
    clients: list[TrackedClient],
    bases: list[tuple[float, float, float]],
    chunks: list[tuple[int, int]],
    protocol: int,
    visible: Optional[set[int]] = None,
    queued_expected: Optional[list[set[tuple[int, int]]]] = None,
) -> tuple[w.RconClient, int, float, list[tuple[float, float, float]]]:
    old_pid = read_pid(work_dir)
    checks.require(f"{label}: worker pid published", old_pid > 0 and pid_alive(old_pid),
                   f"pid={old_pid}")
    if old_pid == mp.proc.pid:
        raise E2EError(f"{label}: worker pid equals supervisor pid")

    before_loaded: list[set[tuple[int, int]]] = []
    chunk_recv_idx: list[int] = []
    for c in clients:
        c.drain_pending()
        before_loaded.append(set(c.play.chunks))
        chunk_recv_idx.append(len(c.chunk_receives))
        c.saw_disconnect = False
        c.saw_login_after_join = False
        c.saw_position_after_join = False

    queued = [
        (set(queued_expected[i]) - before_loaded[i])
        if queued_expected is not None else set()
        for i in range(len(clients))
    ]

    before_login_counts = [c.play.packet_counts.get(w.PLAY_CB_LOGIN, 0) for c in clients]
    before_pos_counts = [len(c.play.player_positions) for c in clients]

    trigger_time = time.monotonic()
    reply, rcon = rcon_exec(rcon, rcon_port, "hotrestart", timeout=5.0)
    checks.require(f"{label}: RCON accepted hotrestart",
                   "restart" in reply.lower(), repr(reply))

    # Keep every client sending movement while the handoff is in flight.
    step = 0
    new_pid = 0
    deadline = time.monotonic() + 12.0
    while time.monotonic() < deadline:
        step += 1
        send_moves(clients, bases, (step % 10) * 0.01)
        for c in clients:
            c.drain_pending()
        pid = read_pid(work_dir)
        if pid > 0 and pid != old_pid and not pid_alive(old_pid):
            new_pid = pid
            break
        time.sleep(0.01)
    if new_pid == 0:
        raise E2EError(
            f"{label}: hot restart timed out: pidfile={read_pid(work_dir)} "
            f"old={old_pid} old_alive={pid_alive(old_pid)}"
        )
    settled_at = time.monotonic()
    settle_until = settled_at + 1.0
    chunk_deadline = settled_at + 4.0
    while time.monotonic() < settle_until or (
        time.monotonic() < chunk_deadline
        and not all(queued[i].issubset(c.play.chunks) for i, c in enumerate(clients))
    ):
        step += 1
        send_moves(clients, bases, (step % 10) * 0.01)
        for c in clients:
            c.drain_pending()
        time.sleep(0.01)
    gap = max_packet_gap(clients, trigger_time - 0.25)
    print(f"  [{label}] max packet gap: {gap * 1000.0:.1f} ms")

    checks.require(f"{label}: PID changed", new_pid != old_pid, f"{old_pid} -> {new_pid}")
    checks.require(f"{label}: old PID gone", not pid_alive(old_pid), f"old={old_pid}")
    checks.require(f"{label}: supervisor still alive", mp.proc.poll() is None,
                   f"rc={mp.proc.poll()}")
    for i, c in enumerate(clients):
        seen_after = c.chunk_receives[chunk_recv_idx[i]:]
        resent = {p for p in seen_after if p in before_loaded[i]}
        checks.require(f"{label}: {c.name} socket still open", c.sock.fileno() != -1)
        checks.require(f"{label}: {c.name} no disconnect packet", not c.saw_disconnect)
        checks.require(f"{label}: {c.name} no login packet",
                       not c.saw_login_after_join
                       and c.play.packet_counts.get(w.PLAY_CB_LOGIN, 0) == before_login_counts[i],
                       f"count={c.play.packet_counts.get(w.PLAY_CB_LOGIN, 0)}")
        checks.require(f"{label}: {c.name} no re-teleport",
                       not c.saw_position_after_join
                       and len(c.play.player_positions) == before_pos_counts[i],
                       f"positions={len(c.play.player_positions)}")
        checks.require(f"{label}: {c.name} no chunks resent", not resent,
                       f"resent={sorted(resent)}")
        checks.require(f"{label}: {c.name} loaded chunks retained",
                       before_loaded[i].issubset(c.play.chunks),
                       f"lost={sorted(before_loaded[i] - c.play.chunks)}")
        if queued_expected is not None and queued_expected[i]:
            checks.require(f"{label}: {c.name} had queued chunks at restart", bool(queued[i]),
                           f"queued={sorted(queued[i])} before={sorted(before_loaded[i])}")
            arrived_after = {p for p in seen_after if p in queued[i]}
            missing = queued[i] - arrived_after
            checks.require(f"{label}: {c.name} queued chunks arrive", not missing,
                           f"missing={sorted(missing)}")

    # Positions are now drifted slightly; write the drifted bases back for later steps.
    drift = (step % 10) * 0.01
    new_bases = [(x + drift, y, z) for x, y, z in bases]
    for c, (x, y, z) in zip(clients, new_bases):
        c.send_move_pos(x + 0.5, y, z, on_ground=True)
    post_bases = [(x + 0.5, y, z) for x, y, z in new_bases]
    # RCON listener was rebound by the new worker.
    rcon = rcon_reconnect(rcon_port, timeout=10.0)
    # Distant overworld bases are outside each other's view distance; verify the
    # accepted positions on the server instead of requiring mutual visibility.
    pending_check = {
        i for i in range(len(clients)) if visible is None or i in visible
    }
    deadline = time.monotonic() + 5.0
    while pending_check and time.monotonic() < deadline:
        for i in list(pending_check):
            c = clients[i]
            x, y, z = post_bases[i]
            out, rcon = rcon_exec(
                rcon, rcon_port,
                f"execute if entity @a[name={c.name},x={x:.2f},y={y:.2f},z={z:.2f},distance=..1.5]")
            if "Count: 1" in out or out.startswith("Test passed"):
                pending_check.discard(i)
        if pending_check:
            w.pump_all(clients, duration=0.05)
    checks.require(
        f"{label}: movement works after restart", not pending_check,
        f"not moved={[clients[i].name for i in sorted(pending_check)]}")
    return rcon, new_pid, gap, post_bases


def stage_queued_chunks(
    clients: list[TrackedClient],
    bases: list[tuple[float, float, float]],
    chunks: list[tuple[int, int]],
) -> list[set[tuple[int, int]]]:
    """Move client 0 one chunk over under 1-chunk/tick pacing so some enter
    chunks stay queued across the next restart."""
    c = clients[0]
    x, y, z = bases[0]
    old_cx = math.floor(x / 16.0)
    old_cz = math.floor(z / 16.0)
    new_x = x + 16.0
    new_cx = old_cx + 1
    old_window = {(cx, cz) for cx in range(old_cx - 2, old_cx + 3)
                  for cz in range(old_cz - 2, old_cz + 3)}
    new_window = {(cx, cz) for cx in range(new_cx - 2, new_cx + 3)
                  for cz in range(old_cz - 2, old_cz + 3)}
    entering = new_window - old_window
    c.chunk_batch_desired = 1.0
    c.send(w.PLAY_SB_CHUNK_BATCH_RECEIVED, w.encode_chunk_batch_received(1.0))
    w.pump_all([c], duration=0.12)
    c.send_move_pos(new_x, y, z, on_ground=True)
    deadline = time.monotonic() + 4.0
    first_seen = False
    while time.monotonic() < deadline:
        c.drain_pending()
        if any(pos in entering for pos in c.play.chunks):
            first_seen = True
            break
        time.sleep(0.02)
    if not first_seen:
        raise E2EError("queued-chunk setup: first enter chunk never arrived")
    queued = entering - set(c.play.chunks)
    if not queued:
        raise E2EError("queued-chunk setup: no enter chunk stayed queued")
    bases[0] = (new_x, y, z)
    chunks[0] = (new_cx, old_cz)
    out: list[set[tuple[int, int]]] = [set() for _ in clients]
    out[0] = queued
    return out


def verify_post_restart_chunks(
    checks: Checks,
    label: str,
    rcon: w.RconClient,
    rcon_port: int,
    clients: list[TrackedClient],
) -> w.RconClient:
    """After restart: a block change in an old loaded chunk reaches the client,
    then walking 3 chunks streams the new window and forgets the old chunks."""
    c = clients[0]
    x, y, z = c.last_pos
    bx = math.floor(x) + 4
    by = int(round(y)) + 1
    bz = math.floor(z) + 4
    update_idx = len(c.play.block_updates)
    out, rcon = rcon_exec(rcon, rcon_port,
                          f"xsetblock {bx} {by} {bz} minecraft:stone")
    checks.require(f"{label}: old-chunk block changed", "Set (" in out, out)
    w.wait_until(
        [c],
        lambda: any(b["x"] == bx and b["y"] == by and b["z"] == bz
                    for b in c.play.block_updates[update_idx:]),
        f"{label}: block update in an old chunk reaches client",
        timeout=5.0,
    )
    checks.require(f"{label}: old-chunk block update reaches client", True)

    old_loaded = set(c.play.chunks)
    old_cx = math.floor(x / 16.0)
    old_cz = math.floor(z / 16.0)
    target_x = x + 48.0
    target_cx = math.floor(target_x / 16.0)
    target_cz = math.floor(z / 16.0)
    new_window = {(tx, tz) for tx in range(target_cx - 2, target_cx + 3)
                  for tz in range(target_cz - 2, target_cz + 3)}
    forget_before = len(c.chunk_forgets)
    for step in range(1, 13):
        c.send_move_pos(x + 4.0 * step, y, z, on_ground=True)
        w.pump_all([c], duration=0.05)
    w.wait_until(
        [c],
        lambda: new_window.issubset(c.play.chunks),
        f"{label}: walking 3 chunks streams new chunks",
        timeout=5.0,
    )
    expected_forget = {
        p for p in old_loaded
        if abs(p[0] - target_cx) > 2 or abs(p[1] - target_cz) > 2
    }
    w.wait_until(
        [c],
        lambda: expected_forget.issubset(set(c.chunk_forgets[forget_before:])),
        f"{label}: walking forgets the old chunks",
        timeout=5.0,
    )
    checks.require(f"{label}: walking 3 chunks streams new chunks",
                   new_window.issubset(c.play.chunks),
                   f"missing={sorted(new_window - c.play.chunks)}")
    checks.require(f"{label}: walking forgets old chunks",
                   bool(expected_forget)
                   and expected_forget.issubset(set(c.chunk_forgets[forget_before:]))
                   and expected_forget.isdisjoint(c.play.chunks),
                   f"forgotten={sorted(set(c.chunk_forgets[forget_before:]))} "
                   f"expected={sorted(expected_forget)}")
    return rcon


def _find_tracked_entity(
    c: TrackedClient,
    kind: str,
    x: float,
    z: float,
    tol: float = 3.0,
) -> Optional[int]:
    for ent in reversed(c.play.added_entities):
        eid = ent["id"]
        if eid not in c.play.entities:
            continue
        name = c.reg.entity_name(ent["entity_type"]) or ""
        if kind in name and abs(ent["x"] - x) <= tol and abs(ent["z"] - z) <= tol:
            return eid
    return None


def run_close_render_case(
    checks: Checks,
    mp: w.ManagedProcess,
    rcon: w.RconClient,
    rcon_port: int,
    work_dir: str,
    clients: list[TrackedClient],
    bases: list[tuple[float, float, float]],
    chunks: list[tuple[int, int]],
    protocol: int,
    y0: float,
) -> w.RconClient:
    """Two overworld players 6 blocks apart with item/cow/mob tracking across
    two restarts: no duplicate AddEntity, relative moves sum to server position,
    walk out -> RemoveEntities, walk back -> fresh AddEntity."""
    alice = clients[0]
    carol = clients[2]
    near_bases = [
        (8.5, y0, 8.5),
        bases[1],
        (14.5, y0, 8.5),
    ]
    for c, (x, y, z) in ((alice, near_bases[0]), (carol, near_bases[2])):
        out, rcon = rcon_exec(rcon, rcon_port, f"tp {c.name} {x} {y} {z}")
        c.send_move_pos_rot(x, y, z, 0.0, 0.0, True)
    w.pump_all(clients, duration=0.4)

    item_x, item_z = 11.5, 12.5
    cow_x, cow_z = 11.5, 14.0
    out, rcon = rcon_exec(
        rcon, rcon_port,
        f'summon minecraft:item {item_x} {y0} {item_z} {{Item:{{id:"minecraft:stone",count:1b}}}}')
    checks.require("near case: item spawned", "Summoned" in out, out)
    out, rcon = rcon_exec(
        rcon, rcon_port,
        f"summon minecraft:cow {cow_x} {y0} {cow_z} " + "{CustomName:'\"NearMoo\"',NoAI:1b}")
    checks.require("near case: cow spawned", "Summoned" in out, out)

    alice_eid = alice.play.player_id
    carol_eid = carol.play.player_id
    item_eid = -1
    cow_eid = -1

    def initial_tracked() -> bool:
        nonlocal item_eid, cow_eid
        a_item = _find_tracked_entity(alice, "item", item_x, item_z)
        a_cow = _find_tracked_entity(alice, "cow", cow_x, cow_z)
        c_item = _find_tracked_entity(carol, "item", item_x, item_z)
        c_cow = _find_tracked_entity(carol, "cow", cow_x, cow_z)
        if (a_item is not None and a_cow is not None and c_item is not None
                and c_cow is not None and carol_eid in alice.play.entities
                and alice_eid in carol.play.entities):
            item_eid = a_item
            cow_eid = a_cow
            return True
        return False

    w.wait_until([alice, carol], initial_tracked, "near case: players/item/cow tracked",
                 timeout=8.0)
    checks.require("near case: both clients track players and nearby entities",
                   initial_tracked(), f"alice_eid={alice_eid} carol_eid={carol_eid} "
                   f"item={item_eid} cow={cow_eid}")
    required_alice = {carol_eid, item_eid, cow_eid}
    required_carol = {alice_eid, item_eid, cow_eid}

    bases = list(near_bases)
    for round_no in (1, 2):
        label = f"near restart#{round_no}"
        w.pump_all(clients, duration=0.25)
        baseline_ids = {c.name: set(c.play.entities.keys()) for c in clients}
        add_idx = {c.name: len(c.play.added_entities) for c in clients}
        checks.require(f"{label}: initial tracked sets include players/entities",
                       required_alice <= baseline_ids[alice.name]
                       and required_carol <= baseline_ids[carol.name],
                       f"a_miss={sorted(required_alice - baseline_ids[alice.name])} "
                       f"c_miss={sorted(required_carol - baseline_ids[carol.name])}")
        rcon, pid, gap, bases = trigger_restart(
            checks, label, mp, rcon, rcon_port, work_dir,
            clients, bases, chunks, protocol, visible={0, 2},
        )
        w.pump_all(clients, duration=0.25)
        checks.require(f"{label}: pid changed", pid > 0)
        for c in clients:
            new_ids = {e["id"] for e in c.play.added_entities[add_idx[c.name]:]}
            dup = new_ids & baseline_ids[c.name]
            checks.require(f"{label}: {c.name} no duplicate AddEntity for tracked",
                           not dup, f"dups={sorted(dup)}")
        checks.require(f"{label}: {alice.name} still tracks Carol/item/cow",
                       required_alice <= set(alice.play.entities.keys()),
                       f"missing={sorted(required_alice - set(alice.play.entities.keys()))}")
        checks.require(f"{label}: {carol.name} still tracks Alice/item/cow",
                       required_carol <= set(carol.play.entities.keys()),
                       f"missing={sorted(required_carol - set(carol.play.entities.keys()))}")

        ax, ay, az = bases[0]
        cx, cy, cz = bases[2]
        alice.send_move_pos(ax + 0.25, ay, az, True)
        w.pump_all([alice, carol], duration=0.15)
        start_x = ax + 0.25
        rel_before = (
            carol.play.packet_counts.get(w.PLAY_CB_MOVE_ENTITY_POS, 0)
            + carol.play.packet_counts.get(w.PLAY_CB_MOVE_ENTITY_POS_ROT, 0)
        )
        final_x = start_x
        for _ in range(4):
            final_x += 0.25
            alice.send_move_pos(final_x, ay, az, True)
            w.pump_all([alice, carol], duration=0.08)
        w.pump_all([alice, carol], duration=0.2)
        rel_after = (
            carol.play.packet_counts.get(w.PLAY_CB_MOVE_ENTITY_POS, 0)
            + carol.play.packet_counts.get(w.PLAY_CB_MOVE_ENTITY_POS_ROT, 0)
        )
        seen = carol.play.entity_positions.get(alice_eid)
        checks.require(f"{label}: Carol receives relative Alice movement packets",
                       rel_after > rel_before, f"before={rel_before} after={rel_after}")
        checks.require(f"{label}: relative moves sum to Alice position",
                       seen is not None and abs(seen[0] - final_x) <= 0.05
                       and abs(seen[2] - az) <= 0.05,
                       f"seen={seen} want=({final_x},{ay},{az})")

        rem_before = len(carol.play.removed_entities)
        walk_start_x = cx
        for step in range(1, 13):
            carol.send_move_pos(walk_start_x + 4.0 * step, cy, cz, True)
            w.pump_all([alice, carol], duration=0.06)
        required_from_carol = {alice_eid, item_eid, cow_eid}

        def removed_after_walk() -> bool:
            removed = set(carol.play.removed_entities[rem_before:])
            return (required_from_carol <= removed
                    and not (required_from_carol & set(carol.play.entities.keys())))

        w.wait_until([carol], removed_after_walk,
                     f"{label}: walk out gives RemoveEntities", timeout=6.0)
        checks.require(f"{label}: walking out removed player/item/cow",
                       removed_after_walk(),
                       f"removed={sorted(set(carol.play.removed_entities[rem_before:]))}")

        carol_add_before = len(carol.play.added_entities)
        alice_add_before = len(alice.play.added_entities)
        for step in range(12, -1, -1):
            carol.send_move_pos(walk_start_x + 4.0 * step, cy, cz, True)
            w.pump_all([alice, carol], duration=0.06)

        def re_added_after_walk() -> bool:
            c_new = {e["id"] for e in carol.play.added_entities[carol_add_before:]}
            a_new = {e["id"] for e in alice.play.added_entities[alice_add_before:]}
            return (required_from_carol <= c_new
                    and required_from_carol <= set(carol.play.entities.keys())
                    and carol_eid in a_new
                    and carol_eid in alice.play.entities)

        w.wait_until([alice, carol], re_added_after_walk,
                     f"{label}: walk back re-adds entities", timeout=6.0)
        checks.require(f"{label}: walking back gave fresh AddEntity",
                       re_added_after_walk(), f"alice_new="
                       f"{[e['id'] for e in alice.play.added_entities[alice_add_before:]]} "
                       f"carol_new={[e['id'] for e in carol.play.added_entities[carol_add_before:]]}")
        bases = [(final_x, ay, az), bases[1], (walk_start_x, cy, cz)]

    return rcon


def wait_for_keepalive(checks: Checks, label: str, clients: list[TrackedClient],
                       timeout: float = 22.0) -> None:
    before = [c.play.keep_alives_answered for c in clients]
    deadline = time.monotonic() + timeout
    ok = False
    while time.monotonic() < deadline:
        for c in clients:
            c.drain_pending()
        if all(c.play.keep_alives_answered > before[i] for i, c in enumerate(clients)):
            ok = True
            break
        time.sleep(0.02)
    checks.require(f"{label}: keepalives continue", ok,
                   f"before={before} after={[c.play.keep_alives_answered for c in clients]}")


def exec_count(checks: Checks, label: str, rcon: w.RconClient, rcon_port: int,
               command: str, expected: int) -> tuple[w.RconClient, str]:
    out, rcon = rcon_exec(rcon, rcon_port, command)
    m = re.search(r"Count:\s*(\d+)", out)
    if m:
        got = int(m.group(1))
    elif out.startswith("Test passed"):
        got = 1
    else:
        got = 0
    checks.require(f"{label}: {command}", got == expected, f"got={got} out={out!r}")
    return rcon, out


def setup_fixtures(
    checks: Checks,
    rcon: w.RconClient,
    rcon_port: int,
    y0: float,
) -> tuple[
    w.RconClient,
    tuple[int, int, int],
    tuple[int, int, int],
    tuple[int, int, int],
    tuple[int, int, int],
    tuple[int, int, int],
    str,
    tuple[int, int, int],
]:
    yi = int(round(y0))
    out, rcon = rcon_exec(rcon, rcon_port, "gamerule spawn_mobs false")
    checks.require("gamerule spawn_mobs set", "now set to false" in out, out)
    out, rcon = rcon_exec(rcon, rcon_port, "gamerule keep_inventory true")
    checks.require("gamerule keep_inventory set", "now set to true" in out, out)
    out, rcon = rcon_exec(rcon, rcon_port, "gamerule max_block_modifications 1234")
    checks.require("gamerule max_block_modifications set", "now set to 1234" in out, out)

    out, rcon = rcon_exec(rcon, rcon_port, "scoreboard objectives add hot_score dummy")
    checks.require("scoreboard objective added",
                   "Created new objective" in out or "already exists" in out, out)
    out, rcon = rcon_exec(rcon, rcon_port, "scoreboard players set HotAlice hot_score 42")
    checks.require("scoreboard value set", "42" in out, out)

    cow_pos = (26, yi, 26)
    out, rcon = rcon_exec(
        rcon, rcon_port,
        f"summon minecraft:cow {cow_pos[0]} {cow_pos[1]} {cow_pos[2]} "
        "{CustomName:'\"HotMoo\"',NoAI:1b}")
    checks.require("named cow summoned", "Summoned" in out, out)

    item_pos = (30, yi, 26)
    out, rcon = rcon_exec(
        rcon, rcon_port,
        f"summon minecraft:item {item_pos[0]} {item_pos[1]} {item_pos[2]} "
        "{Item:{id:\"minecraft:diamond\",count:1}}")
    checks.require("item dropped", "Summoned" in out, out)

    chest_pos = (34, yi, 26)
    out, rcon = rcon_exec(
        rcon, rcon_port,
        f"setblock {chest_pos[0]} {chest_pos[1]} {chest_pos[2]} minecraft:chest")
    checks.require("chest placed", "Changed the block" in out, out)
    out, rcon = rcon_exec(
        rcon, rcon_port,
        f"data merge block {chest_pos[0]} {chest_pos[1]} {chest_pos[2]} "
        "{Items:[{Slot:0b,id:\"minecraft:diamond\",count:3}]}")
    checks.require("chest items merged", "Modified block data" in out, out)

    arrow_pos = (14, yi + 1, 10)
    out, rcon = rcon_exec(
        rcon, rcon_port,
        f"summon minecraft:arrow {arrow_pos[0]} {arrow_pos[1]} {arrow_pos[2]} "
        "{pickup:2b,damage:2.0,life:-1000s}")
    checks.require("arrow summoned", "Summoned" in out, out)

    composter_pos = (68, yi, 44)
    out, rcon = rcon_exec(
        rcon, rcon_port,
        f"setblock {composter_pos[0]} {composter_pos[1]} {composter_pos[2]} "
        "minecraft:composter[level=4]")
    checks.require("composter placed", "Changed the block" in out, out)
    composter_state, rcon = rcon_exec(
        rcon, rcon_port,
        f"xgetblock {composter_pos[0]} {composter_pos[1]} {composter_pos[2]}")
    checks.require("composter level readable", "level=4" in composter_state,
                   composter_state)

    trial_pos = (76, yi, 44)
    trial_spec = (
        "minecraft:trial_spawner{normal_config:{"
        "spawn_potentials:[{weight:1,data:{entity:{id:\"minecraft:sheep\"}}}],"
        "total_mobs:1,simultaneous_mobs:1,"
        "total_mobs_added_per_player:0,simultaneous_mobs_added_per_player:0,"
        "ticks_between_spawn:1,spawn_range:2},required_player_range:16}"
    )
    out, rcon = rcon_exec(
        rcon, rcon_port,
        f"setblock {trial_pos[0]} {trial_pos[1]} {trial_pos[2]} {trial_spec}")
    checks.require("trial spawner configured", "Changed the block" in out, out)
    return (rcon, cow_pos, item_pos, chest_pos, arrow_pos, composter_pos,
            composter_state.strip(), trial_pos)


def verify_fixtures(
    checks: Checks,
    label: str,
    rcon: w.RconClient,
    rcon_port: int,
    clients: list[TrackedClient],
    cow_pos: tuple[int, int, int],
    item_pos: tuple[int, int, int],
    chest_pos: tuple[int, int, int],
) -> w.RconClient:
    cx, cy, cz = cow_pos
    rcon, _ = exec_count(
        checks, label, rcon, rcon_port,
        f"execute if entity @e[type=minecraft:cow,x={cx},y={cy},z={cz},distance=..4]",
        1)
    out, rcon = rcon_exec(
        rcon, rcon_port,
        f"data get entity @e[type=minecraft:cow,x={cx},y={cy},z={cz},distance=..4,limit=1] CustomName")
    checks.require(f"{label}: cow name survives", "HotMoo" in out, out)

    ix, iy, iz = item_pos
    rcon, _ = exec_count(
        checks, label, rcon, rcon_port,
        f"execute if entity @e[type=minecraft:item,x={ix},y={iy},z={iz},distance=..4]",
        1)

    chx, chy, chz = chest_pos
    out, rcon = rcon_exec(rcon, rcon_port, f"data get block {chx} {chy} {chz} Items")
    checks.require(f"{label}: chest items survive",
                   "diamond" in out and re.search(r"count:\s*3\b", out) is not None, out)

    rcon, _ = exec_count(
        checks, label, rcon, rcon_port,
        "execute in minecraft:the_nether if entity @a[name=HotBob,distance=0..]", 1)
    rcon, _ = exec_count(
        checks, label, rcon, rcon_port,
        "execute in minecraft:overworld if entity @a[name=HotBob,distance=0..]", 0)
    checks.require(f"{label}: HotBob has nether chunks around",
                   len(clients[1].play.chunks) >= 5,
                   f"chunks={sorted(clients[1].play.chunks)}")

    out, rcon = rcon_exec(rcon, rcon_port, "scoreboard players get HotAlice hot_score")
    checks.require(f"{label}: scoreboard value survives", "42" in out, out)
    out, rcon = rcon_exec(rcon, rcon_port, "gamerule keep_inventory")
    checks.require(f"{label}: gamerule keep_inventory survives", "true" in out, out)
    out, rcon = rcon_exec(rcon, rcon_port, "gamerule spawn_mobs")
    checks.require(f"{label}: gamerule spawn_mobs survives", "false" in out, out)
    out, rcon = rcon_exec(rcon, rcon_port, "gamerule max_block_modifications")
    checks.require(f"{label}: gamerule max_block_modifications survives",
                   "1234" in out, out)
    return rcon


def verify_extra_fixtures(
    checks: Checks,
    label: str,
    rcon: w.RconClient,
    rcon_port: int,
    arrow_pos: tuple[int, int, int],
    composter_pos: tuple[int, int, int],
    composter_state: str,
    trial_pos: tuple[int, int, int],
) -> w.RconClient:
    ax, ay, az = arrow_pos
    rcon, _ = exec_count(
        checks, label, rcon, rcon_port,
        f"execute if entity @e[type=minecraft:arrow,x={ax},y={ay},z={az},distance=..4]",
        1)

    cx, cy, cz = composter_pos
    out, rcon = rcon_exec(rcon, rcon_port, f"xgetblock {cx} {cy} {cz}")
    checks.require(f"{label}: composter level survives",
                   out.strip() == composter_state and "level=4" in out,
                   f"{out!r} vs {composter_state!r}")

    tx, ty, tz = trial_pos
    out, rcon = rcon_exec(rcon, rcon_port, "gamerule spawn_mobs true")
    checks.require(f"{label}: trial check enabled mob spawning",
                   "now set to true" in out, out)
    active = False
    deadline = time.monotonic() + 8.0
    while time.monotonic() < deadline:
        out, rcon = rcon_exec(rcon, rcon_port, f"xgetblock {tx} {ty} {tz}")
        if "trial_spawner_state=active" in out:
            active = True
            break
        time.sleep(0.1)
    out, rcon = rcon_exec(rcon, rcon_port, "gamerule spawn_mobs false")
    checks.require(f"{label}: trial spawner config survives", active, out)
    _, rcon = rcon_exec(rcon, rcon_port, "kill @e[type=minecraft:sheep]")
    return rcon


def verify_inventory_and_block(
    checks: Checks,
    label: str,
    rcon: w.RconClient,
    rcon_port: int,
    clients: list[TrackedClient],
    block_pos: tuple[int, int, int],
    block_state: str,
) -> w.RconClient:
    for c in clients:
        out, rcon2 = rcon_exec(rcon, rcon_port, f"xinv {c.name}")
        rcon = rcon2
        checks.require(f"{label}: {c.name} server inventory intact",
                       "total=5" in out or "total=7" in out, out)
        checks.require(f"{label}: {c.name} client diamond count intact",
                       w.find_item_count(c, "minecraft:diamond") >= 5,
                       f"count={w.find_item_count(c, 'minecraft:diamond')}")
    bx, by, bz = block_pos
    out, rcon = rcon_exec(rcon, rcon_port, f"xgetblock {bx} {by} {bz}")
    checks.require(f"{label}: block intact after restart",
                   out.strip() == block_state, f"{out!r} vs {block_state!r}")
    return rcon


def run_case(args: argparse.Namespace) -> int:
    binary = os.path.abspath(args.xbeichen)
    if not os.path.isfile(binary):
        print(f"error: --xbeichen binary not found: {binary}", file=sys.stderr)
        return 2
    work_dir = tempfile.mkdtemp(prefix="xb_hot_restart_")
    world_dir = os.path.join(work_dir, "world")
    os.makedirs(world_dir, exist_ok=True)
    port = w.pick_free_loopback_port()
    rcon_port = w.pick_free_loopback_port()
    cmd = [
        binary, "--supervised", "--accept-eula",
        "--port", str(port), "--bind", "127.0.0.1",
        "--rcon-port", str(rcon_port), "--rcon-password", DEFAULT_RCON_PASSWORD,
        "--work-dir", work_dir, "--world-dir", world_dir,
        "--generator", "flat", "--seed", "0", "--view-distance", "2",
        "--compression", "256",
    ]
    if args.vanilla_data:
        vd_abs = os.path.abspath(args.vanilla_data)
        w.DEFAULT_VANILLA_DATA = vd_abs
        cmd.extend(["--vanilla-data", vd_abs])

    checks = Checks()
    mp: Optional[w.ManagedProcess] = None
    rcon: Optional[w.RconClient] = None
    clients: list[TrackedClient] = []
    worker_pid = 0
    try:
        mp = w.ManagedProcess(cmd, cwd=work_dir, ready_regex=READY_RE, label="xbeichen")
        match = mp.wait_ready(timeout=args.startup_timeout)
        actual_port = int(match.group(1))
        actual_rcon_port = int(match.group(2))
        w.wait_tcp_ready(actual_port, mp, timeout=10.0)
        rcon = rcon_reconnect(actual_rcon_port, timeout=15.0)

        deadline = time.monotonic() + 5.0
        while read_pid(work_dir) <= 0 and time.monotonic() < deadline:
            time.sleep(0.02)
        worker_pid = read_pid(work_dir)
        checks.require("initial worker pid published", worker_pid > 0 and pid_alive(worker_pid),
                       f"pid={worker_pid}")
        checks.require("worker pid differs from supervisor pid", worker_pid != mp.proc.pid,
                       f"supervisor={mp.proc.pid}")

        names = ["HotAlice", "HotBob", "HotCarol"]
        clients = join_clients(actual_port, names, args.protocol)
        checks.require("3 clients joined", len(clients) == 3)

        y0 = clients[0].last_pos[1]
        bases = [(8.5, y0, 8.5), (40.5, y0, 24.5), (72.5, y0, 40.5)]
        chunks = expected_chunks(bases)
        move_to_bases(clients, bases)
        w.wait_until(
            clients,
            lambda: all(chunks[i] in c.play.chunks for i, c in enumerate(clients)),
            "clients received chunks around base positions",
            timeout=10.0,
        )

        # Give items through the server command path and confirm clients saw them.
        for c in clients:
            out, rcon = rcon_exec(rcon, actual_rcon_port,
                                  f"xgive {c.name} minecraft:diamond 5")
            checks.require(f"xgive {c.name}", "Gave" in out, out)
        w.wait_until(
            clients,
            lambda: all(w.find_item_count(c, "minecraft:diamond") >= 5 for c in clients),
            "clients received diamond items",
            timeout=6.0,
        )

        # Place a block through the server and capture its exact xgetblock reply.
        block_pos = (2, int(round(y0)) + 1, 2)
        bx, by, bz = block_pos
        out, rcon = rcon_exec(rcon, actual_rcon_port,
                              f"xsetblock {bx} {by} {bz} minecraft:stone")
        checks.require("block placed", "Set (" in out, out)
        block_state, rcon = rcon_exec(rcon, actual_rcon_port, f"xgetblock {bx} {by} {bz}")
        checks.require("block readable before restart", "state=" in block_state, block_state)

        # Persistent fixtures that must survive every restart exactly once.
        (rcon, cow_pos, item_pos, chest_pos, arrow_pos, composter_pos,
         composter_state, trial_pos) = setup_fixtures(checks, rcon, actual_rcon_port, y0)
        # Move HotBob to the Nether and wait for the client to receive chunks there.
        clients[1].play.chunks.clear()
        out, rcon = rcon_exec(rcon, actual_rcon_port, "s10_portal HotBob nether")
        checks.require("HotBob teleported to the nether", "to=minecraft:the_nether" in out, out)
        w.wait_until(
            clients,
            lambda: clients[1].last_pos[1] > 0.0 and len(clients[1].play.chunks) >= 5,
            "HotBob nether position and chunks",
            timeout=8.0,
        )
        nx, ny, nz = clients[1].last_pos
        # Step out of the portal frame so the restored cooldown cannot pull the
        # player back to the Overworld during the keepalive wait.
        ox = nx + 3.0
        clients[1].send_move_pos(ox, ny, nz, on_ground=True)
        bases[1] = (ox, ny, nz)
        chunks[1] = (math.floor(ox / 16.0), math.floor(nz / 16.0))
        w.wait_until(
            clients,
            lambda: chunks[1] in clients[1].play.chunks,
            "HotBob nether chunk after stepping out",
            timeout=5.0,
        )
        w.pump_all(clients, duration=0.5)
        overworld_visible = {0, 2}
        rcon = verify_fixtures(checks, "before restart", rcon, actual_rcon_port, clients,
                               cow_pos, item_pos, chest_pos)
        rcon = verify_extra_fixtures(
            checks, "before restart", rcon, actual_rcon_port,
            arrow_pos, composter_pos, composter_state, trial_pos)

        # ---- Case 1: successful hot restart ----
        print("Case 1: zero-drop hot restart")
        rcon, pid1, gap1, bases = trigger_restart(
            checks, "restart#1", mp, rcon, actual_rcon_port, work_dir,
            clients, bases, chunks, args.protocol,
            visible=overworld_visible,
        )
        checks.require("restart#1: pid changed", pid1 != worker_pid,
                       f"{worker_pid} -> {pid1}")
        worker_pid = pid1
        rcon = verify_inventory_and_block(checks, "restart#1", rcon, actual_rcon_port,
                                          clients, block_pos, block_state)
        rcon = verify_fixtures(checks, "restart#1", rcon, actual_rcon_port, clients,
                               cow_pos, item_pos, chest_pos)
        rcon = verify_extra_fixtures(
            checks, "restart#1", rcon, actual_rcon_port,
            arrow_pos, composter_pos, composter_state, trial_pos)
        # Give another item after restart and verify the old item was carried.
        for c in clients:
            out, rcon = rcon_exec(rcon, actual_rcon_port,
                                  f"xgive {c.name} minecraft:stone 2")
            checks.require(f"restart#1: xgive stone {c.name}", "Gave" in out, out)
        w.wait_until(
            clients,
            lambda: all(w.find_item_count(c, "minecraft:stone") >= 2 for c in clients),
            "post-restart item updates",
            timeout=6.0,
        )
        wait_for_keepalive(checks, "restart#1", clients, timeout=args.keepalive_timeout)

        # ---- Case 2: rejected standby keeps old worker serving ----
        print("Case 2: standby rejection keeps old worker serving")
        reject_marker = os.path.join(work_dir, "hot_restart_reject")
        with open(reject_marker, "w", encoding="utf-8") as f:
            f.write("1\n")
        old_pid = read_pid(work_dir)
        reply, rcon = rcon_exec(rcon, actual_rcon_port, "hotrestart", timeout=5.0)
        checks.require("reject case: RCON accepted hotrestart", "restart" in reply.lower(),
                       repr(reply))
        saw_abort = wait_for_log(mp, "HOT_RESTART_ABORTED rejected:", timeout=10.0)
        checks.require("reject case: old worker logged rejection", saw_abort)
        pump_clients(clients, 1.0,
                     tick=lambda: send_moves(clients, bases, 0.05))
        checks.require("reject case: pid unchanged", read_pid(work_dir) == old_pid,
                       f"pidfile={read_pid(work_dir)} old={old_pid}")
        checks.require("reject case: old worker alive", pid_alive(old_pid), f"old={old_pid}")
        for c in clients:
            checks.require(f"reject case: {c.name} still connected",
                           c.sock.fileno() != -1 and not c.saw_disconnect)
        for c, (x, y, z) in zip(clients, bases):
            c.send_move_pos(x + 0.25, y, z, on_ground=True)
        moved = [(x + 0.25, y, z) for x, y, z in bases]
        w.wait_until(clients, lambda: all_others_see(clients, moved, visible=overworld_visible),
                     "movement after rejected handoff", timeout=5.0)
        checks.require("reject case: movement still works", True)
        out, rcon = rcon_exec(rcon, actual_rcon_port, f"xinv {clients[0].name}")
        checks.require("reject case: RCON still serving", "Inv " in out, out)
        os.remove(reject_marker)
        bases = moved

        # ---- Case 3: two restarts in a row ----
        print("Case 3: two restarts in a row")
        rcon, pid2, gap2, bases = trigger_restart(
            checks, "restart#2", mp, rcon, actual_rcon_port, work_dir,
            clients, bases, chunks, args.protocol,
            visible=overworld_visible,
        )
        checks.require("restart#2: pid changed", pid2 != old_pid, f"{old_pid} -> {pid2}")
        rcon = verify_inventory_and_block(checks, "restart#2", rcon, actual_rcon_port,
                                          clients, block_pos, block_state)
        rcon = verify_fixtures(checks, "restart#2", rcon, actual_rcon_port, clients,
                               cow_pos, item_pos, chest_pos)
        rcon = verify_extra_fixtures(
            checks, "restart#2", rcon, actual_rcon_port,
            arrow_pos, composter_pos, composter_state, trial_pos)
        queued_expected = stage_queued_chunks(clients, bases, chunks)
        rcon, pid3, gap3, bases = trigger_restart(
            checks, "restart#3", mp, rcon, actual_rcon_port, work_dir,
            clients, bases, chunks, args.protocol,
            visible=overworld_visible,
            queued_expected=queued_expected,
        )
        clients[0].chunk_batch_desired = 25.0
        checks.require("restart#3: pid changed", pid3 != pid2, f"{pid2} -> {pid3}")
        rcon = verify_inventory_and_block(checks, "restart#3", rcon, actual_rcon_port,
                                          clients, block_pos, block_state)
        rcon = verify_fixtures(checks, "restart#3", rcon, actual_rcon_port, clients,
                               cow_pos, item_pos, chest_pos)
        rcon = verify_extra_fixtures(
            checks, "restart#3", rcon, actual_rcon_port,
            arrow_pos, composter_pos, composter_state, trial_pos)
        rcon = verify_post_restart_chunks(
            checks, "restart#3", rcon, actual_rcon_port, clients)
        print("Case 4: close-range entity tracking across two restarts")
        rcon = run_close_render_case(
            checks, mp, rcon, actual_rcon_port, work_dir, clients,
            bases, chunks, args.protocol, y0)
        wait_for_keepalive(checks, "restart#3", clients, timeout=args.keepalive_timeout)

        print(
            f"SUMMARY max_packet_gap_ms restart#1={gap1 * 1000.0:.1f} "
            f"restart#2={gap2 * 1000.0:.1f} restart#3={gap3 * 1000.0:.1f} "
            f"pids={worker_pid}->{pid1}->{pid2}->{pid3}"
        )
        for c in clients:
            if c.play.packet_counts.get(w.PLAY_CB_LOGIN, 0) != 1:
                checks.add(f"{c.name} exactly one Play Login", False,
                           str(c.play.packet_counts.get(w.PLAY_CB_LOGIN, 0)))
            if c.saw_disconnect:
                checks.add(f"{c.name} never disconnected", False)
    except Exception as exc:
        checks.add("unhandled exception", False, f"{type(exc).__name__}: {exc}")
        if mp is not None:
            print("server stdout tail:\n" + "\n".join(list(mp.stdout_lines)[-40:]))
            print("server stderr tail:\n" + "\n".join(list(mp.stderr_lines)[-20:]))
    finally:
        for c in clients:
            try:
                c.close()
            except Exception:
                pass
        if rcon is not None:
            try:
                rcon.close()
            except Exception:
                pass
        if mp is not None:
            try:
                mp.stop(timeout=8.0)
            except Exception:
                pass
        # Fallback cleanup if a worker outlived the supervisor.
        for pid in (read_pid(work_dir), worker_pid):
            if pid > 0 and pid_alive(pid) and (mp is None or pid != mp.proc.pid):
                try:
                    os.kill(pid, 15)
                except Exception:
                    pass
        if not args.keep_work_dir:
            shutil.rmtree(work_dir, ignore_errors=True)
        else:
            print(f"work dir kept: {work_dir}")
    if checks.failed():
        print("FAILED")
        return 1
    print("PASSED")
    return 0


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="XBeichen zero-drop hot restart E2E")
    parser.add_argument("--xbeichen", required=True, help="path to the xbeichen binary")
    parser.add_argument("--vanilla-data", default=None, help="optional vanilla-data directory")
    parser.add_argument("--protocol", type=int, default=w.PROTOCOL_778)
    parser.add_argument("--startup-timeout", type=float, default=45.0)
    parser.add_argument("--keepalive-timeout", type=float, default=22.0)
    parser.add_argument("--keep-work-dir", action="store_true")
    args = parser.parse_args(argv)
    try:
        return run_case(args)
    except Exception as exc:
        print(f"error: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
