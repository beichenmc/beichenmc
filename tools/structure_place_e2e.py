#!/usr/bin/env python3
"""Live TCP+RCON E2E verification for /forceload, /place template, and /place structure.

Reuses ManagedProcess, RconClient, and WireParityClient from tools/wire_parity_diff.py.
Uses port band 32200-32299 by default.

Usage:
  python3 tools/structure_place_e2e.py \
      --bin /tmp/xbeichen-structure \
      --vanilla-data ../beichen/beichenmc/vanilla-data
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import sys
import tempfile
import time
from typing import Any, Optional

TOOLS_DIR = os.path.dirname(os.path.abspath(__file__))
if TOOLS_DIR not in sys.path:
    sys.path.insert(0, TOOLS_DIR)

import wire_parity_diff as wpd  # noqa: E402

DEFAULT_VANILLA_DATA = os.environ.get("XBEICHEN_VANILLA_DATA") or (
    os.path.join(os.path.dirname(TOOLS_DIR), "vanilla-data")
    if os.path.isdir(os.path.join(os.path.dirname(TOOLS_DIR), "vanilla-data"))
    else os.path.abspath(os.path.join(TOOLS_DIR, "..", "..", "beichen", "beichenmc", "vanilla-data"))
)
DEFAULT_PORT = 32210
DEFAULT_RCON_PORT = 32211
DEFAULT_RCON_PASSWORD = "structure-e2e-pw"
DEFAULT_SEED = 2026

PLAY_CB_BLOCK_UPDATE = 9
PLAY_CB_SECTION_BLOCKS_UPDATE = 87
READY_RE = wpd.READY_XB_RE

PLACED_COUNT_RE = re.compile(r"\((\d+)\s+blocks,\s*(\d+)\s+block entities\)")


def parse_section_blocks_update(payload: bytes) -> dict[str, Any]:
    r = wpd.PacketReader(payload)
    section = r.read_i64_be()
    sx = section >> 42
    if sx >= (1 << 21):
        sx -= 1 << 22
    sz = (section >> 20) & ((1 << 22) - 1)
    if sz >= (1 << 21):
        sz -= 1 << 22
    sy = section & ((1 << 20) - 1)
    if sy >= (1 << 19):
        sy -= 1 << 20
    count = r.read_varint()
    changes = []
    for _ in range(count):
        packed = r.read_varlong()
        state_id = packed >> 12
        local = packed & 0xFFF
        lx = (local >> 8) & 0xF
        lz = (local >> 4) & 0xF
        ly = local & 0xF
        changes.append({
            "pos": ((sx << 4) + lx, (sy << 4) + ly, (sz << 4) + lz),
            "state": state_id,
        })
    return {"section": (sx, sy, sz), "changes": changes}


class TrackingClient(wpd.WireParityClient):
    def __init__(self, *args: Any, **kwargs: Any) -> None:
        super().__init__(*args, **kwargs)
        self.section_updates: list[dict[str, Any]] = []
        self.changed_blocks: set[tuple[int, int, int]] = set()

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        if pkt_id == PLAY_CB_SECTION_BLOCKS_UPDATE:
            try:
                upd = parse_section_blocks_update(payload)
                self.section_updates.append(upd)
                for ch in upd["changes"]:
                    self.changed_blocks.add(ch["pos"])
            except Exception as exc:
                self.decode_errors.append({"packet_id": pkt_id, "error": str(exc)})
            return
        if pkt_id == PLAY_CB_BLOCK_UPDATE:
            super().handle_play_packet(pkt_id, payload)
            if self.play.block_updates:
                b = self.play.block_updates[-1]
                pos = b.get("pos")
                if isinstance(pos, (tuple, list)) and len(pos) == 3:
                    self.changed_blocks.add((pos[0], pos[1], pos[2]))
            return
        super().handle_play_packet(pkt_id, payload)


class TestEnv:
    def __init__(
        self,
        bin_path: str,
        vanilla_data: str,
        port: int,
        rcon_port: int,
        rcon_password: str,
        seed: int,
    ) -> None:
        self.bin_path = bin_path
        self.vanilla_data = vanilla_data
        self.port = port
        self.rcon_port = rcon_port
        self.rcon_password = rcon_password
        self.seed = seed
        self.work_dir = tempfile.mkdtemp(prefix="xb-structure-e2e-")
        self.proc: Optional[wpd.ManagedProcess] = None
        self.rcon: Optional[wpd.RconClient] = None
        self.clients: list[TrackingClient] = []

    def _write_config(self) -> None:
        props = "\n".join([
            f"server-port={self.port}",
            f"rcon.port={self.rcon_port}",
            f"rcon.password={self.rcon_password}",
            "enable-rcon=true",
            "online-mode=false",
            "view-distance=4",
            "simulation-distance=4",
            "max-players=10",
            "gamemode=creative",
            "difficulty=normal",
            "spawn-protection=0",
            "",
        ])
        with open(os.path.join(self.work_dir, "server.properties"), "w", encoding="utf-8") as fh:
            fh.write(props)

    def start(self) -> None:
        if not os.path.isfile(self.bin_path):
            raise FileNotFoundError(f"Binary not found: {self.bin_path}")
        self._write_config()
        cmd = [
            self.bin_path,
            "--bind", "127.0.0.1",
            "--port", str(self.port),
            "--work-dir", self.work_dir,
            "--world-dir", os.path.join(self.work_dir, "world"),
            "--forwarding", "none",
            "--view-distance", "4",
            "--compression", "256",
            "--max-players", "10",
            "--rcon-port", str(self.rcon_port),
            "--rcon-password", self.rcon_password,
            "--vanilla-data", self.vanilla_data,
            "--generator", "flat",
            "--seed", str(self.seed),
            "--accept-eula",
        ]
        self.proc = wpd.ManagedProcess(cmd, cwd=self.work_dir, ready_regex=READY_RE, label="xbeichen")
        m = self.proc.wait_ready(timeout=25.0)
        self.port = int(m.group(1))
        self.rcon_port = int(m.group(2))
        self.rcon = wpd.connect_rcon_retry(self.rcon_port, self.rcon_password)

    def stop(self) -> None:
        for c in list(self.clients):
            try:
                c.close()
            except Exception:
                pass
        self.clients.clear()
        if self.rcon is not None:
            try:
                self.rcon.close()
            except Exception:
                pass
            self.rcon = None
        if self.proc is not None:
            self.proc.stop(timeout=5.0)
            self.proc = None
        shutil.rmtree(self.work_dir, ignore_errors=True)

    def cmd(self, command: str) -> str:
        assert self.rcon is not None
        return self.rcon.exec(command).strip()

    def connect(self, name: str) -> TrackingClient:
        c = TrackingClient("127.0.0.1", self.port, name, protocol=778)
        c.connect_and_join(timeout=15.0)
        self.clients.append(c)
        return c


def assert_contains(reply: str, needle: str, label: str) -> None:
    if needle.lower() not in reply.lower():
        raise AssertionError(f"{label}: expected {needle!r} in reply {reply!r}")


def parse_placed_counts(reply: str, label: str) -> tuple[int, int]:
    m = PLACED_COUNT_RE.search(reply)
    if not m:
        raise AssertionError(f"{label}: could not parse placed counts from {reply!r}")
    return int(m.group(1)), int(m.group(2))


def check_block_is(env: TestEnv, x: int, y: int, z: int, block: str) -> bool:
    reply = env.cmd(f"execute if block {x} {y} {z} {block}")
    return "test passed" in reply.lower()


def scan_region_for_any(env: TestEnv, x0: int, y0: int, z0: int, x1: int, y1: int, z1: int, blocks: list[str]) -> Optional[str]:
    for b in blocks:
        r = env.cmd(f"fill {x0} {y0} {z0} {x1} {y1} {z1} {b} replace {b}")
        if "0 blocks" not in r and "No blocks were filled" not in r and "Changed" in r:
            return b
    return None


def verify_placed_region_has_block(env: TestEnv, ox: int, oy: int, oz: int, dx: int, dy: int, dz: int, candidates: list[str], label: str) -> str:
    # Probe via execute if block across a fast, dense-enough non-destructive grid.
    step_x = 1 if dx <= 20 else 2
    step_y = 1 if dy <= 12 else 2
    step_z = 1 if dz <= 20 else 2
    for y in range(oy, oy + dy + 1, step_y):
        for x in range(ox, ox + dx + 1, step_x):
            for z in range(oz, oz + dz + 1, step_z):
                for b in candidates:
                    if check_block_is(env, x, y, z, b):
                        return f"{b}@({x},{y},{z})"
    raise AssertionError(f"{label}: none of {candidates} found in ({ox}..{ox+dx},{oy}..{oy+dy},{oz}..{oz+dz})")


def run_suite(env: TestEnv) -> None:
    passed: list[str] = []

    def step(name: str, fn: Any) -> None:
        t0 = time.monotonic()
        detail = fn()
        dt = (time.monotonic() - t0) * 1000.0
        print(f"PASS {name} ({dt:.0f}ms): {detail}")
        passed.append(name)

    # 1. /forceload full lifecycle (negative, range, query, remove, remove all, relative ~)
    def test_forceload() -> str:
        r1 = env.cmd("forceload add -32 -16 0 0")
        assert_contains(r1, "marked", "forceload add range")
        r2 = env.cmd("forceload query -32 -16")
        assert_contains(r2, "is marked for force loading", "forceload query pos")
        r3 = env.cmd("forceload query")
        assert_contains(r3, "force loaded chunk", "forceload query all")
        assert_contains(r3, "[-2, -1]", "forceload query negative chunk")
        r4 = env.cmd("forceload remove -32 -16")
        assert_contains(r4, "unmarked", "forceload remove single")
        r5 = env.cmd("forceload query -32 -16")
        assert_contains(r5, "is not marked", "forceload query after remove")
        r6 = env.cmd("forceload remove all")
        assert_contains(r6, "unmarked all", "forceload remove all")
        r7 = env.cmd("forceload query")
        assert_contains(r7, "no force loaded chunks", "forceload query empty")
        # Relative coords via execute positioned
        r8 = env.cmd("execute positioned 48 0 -48 run forceload add ~ ~ ~16 ~16")
        assert_contains(r8, "marked", "forceload add relative")
        r9 = env.cmd("forceload query 48 -48")
        assert_contains(r9, "is marked for force loading", "forceload query relative pos")
        env.cmd("forceload remove all")
        return "add/range/query/remove/remove-all/relative ok"

    step("forceload_lifecycle", test_forceload)

    # 2. Live TCP player receives block/section updates for /place template igloo/top
    alice = env.connect("BuilderBot")
    env.cmd("tp BuilderBot 8 -60 8")
    wpd.pump_all([alice], duration=0.8)

    def test_place_template_live() -> str:
        before_sec = len(alice.section_updates)
        before_blk = len(alice.play.block_updates)
        before_coords = len(alice.changed_blocks)
        r = env.cmd("place template minecraft:igloo/top 10 -60 10 clockwise_90 left_right 1.0 77")
        assert_contains(r, "placed the template", "place template reply")
        placed, _ = parse_placed_counts(r, "place template igloo/top")
        if placed < 50:
            raise AssertionError(f"igloo/top placed too few blocks: {placed} ({r})")
        wpd.wait_until(
            [alice],
            lambda: len(alice.section_updates) > before_sec or len(alice.play.block_updates) > before_blk,
            "live TCP player receives block/section updates from /place template",
            timeout=5.0,
        )
        found = verify_placed_region_has_block(
            env, 10, -60, 10, 10, 6, 10,
            ["minecraft:snow_block", "minecraft:ice", "minecraft:white_carpet"],
            "igloo/top rotated+mirrored",
        )
        new_coords = len(alice.changed_blocks) - before_coords
        return f"placed={placed}, found={found}, sec_pkts=+{len(alice.section_updates)-before_sec}, coords=+{new_coords}"

    step("place_template_igloo_live_broadcast", test_place_template_live)

    # 3. /place template invalid args error cleanly
    def test_place_errors() -> str:
        r1 = env.cmd("place template minecraft:does/not/exist 0 64 0")
        assert_contains(r1, "no template", "missing template")
        r2 = env.cmd("place template minecraft:igloo/top 0 64 0 spin")
        if "placed" in r2.lower():
            raise AssertionError(f"expected error for invalid rotation, got {r2!r}")
        r3 = env.cmd("place structure minecraft:not_a_real_structure 0 64 0")
        assert_contains(r3, "no structure", "missing structure")
        return "missing/invalid errors handled cleanly"

    step("place_error_handling", test_place_errors)

    # 4. All required /place structure targets spaced cleanly apart
    structures = [
        ("minecraft:bastion_remnant", 200, 0, 0, (48, 30, 48), [
            "minecraft:polished_blackstone_bricks", "minecraft:blackstone",
            "minecraft:gilded_blackstone", "minecraft:cracked_polished_blackstone_bricks",
            "minecraft:basalt", "minecraft:gold_block",
        ]),
        ("minecraft:fortress", 400, 40, 0, (36, 10, 36), [
            "minecraft:nether_bricks", "minecraft:nether_brick_fence", "minecraft:soul_sand",
        ]),
        ("minecraft:end_city", 600, 0, 0, (24, 30, 45), [
            "minecraft:purpur_block", "minecraft:purpur_pillar", "minecraft:end_stone_bricks",
        ]),
        ("minecraft:village_plains", 800, 0, 0, (32, 12, 32), [
            "minecraft:cobblestone", "minecraft:oak_planks", "minecraft:oak_log",
            "minecraft:dirt_path", "minecraft:mossy_cobblestone", "minecraft:water",
            "minecraft:bell", "minecraft:hay_block", "minecraft:oak_fence",
        ]),
        ("minecraft:ruined_portal", 1000, 0, 0, (12, 12, 12), [
            "minecraft:obsidian", "minecraft:crying_obsidian", "minecraft:netherrack",
            "minecraft:stone_bricks",
        ]),
        ("minecraft:pillager_outpost", 1200, 0, 0, (24, 16, 24), [
            "minecraft:dark_oak_log", "minecraft:birch_planks", "minecraft:cobblestone",
            "minecraft:dark_oak_planks",
        ]),
        ("minecraft:mansion", 1400, 0, 0, (32, 20, 32), [
            "minecraft:dark_oak_planks", "minecraft:cobblestone", "minecraft:birch_planks",
            "minecraft:dark_oak_log",
        ]),
        ("minecraft:monument", 1600, 0, 0, (30, 18, 30), [
            "minecraft:prismarine", "minecraft:prismarine_bricks", "minecraft:dark_prismarine",
            "minecraft:gold_block",
        ]),
        ("minecraft:ancient_city", 1800, 0, 0, (48, 32, 48), [
            "minecraft:deepslate_bricks", "minecraft:deepslate_tiles", "minecraft:deepslate",
            "minecraft:cobbled_deepslate", "minecraft:polished_deepslate", "minecraft:sculk",
        ]),
    ]

    for sid, ox, oy, oz, (dx, dy, dz), expected_blocks in structures:
        slug = sid.split(":", 1)[1]

        def _run(s: str = sid, x: int = ox, y: int = oy, z: int = oz,
                 sx: int = dx, sy: int = dy, sz: int = dz,
                 cands: list[str] = expected_blocks) -> str:
            r = env.cmd(f"place structure {s} {x} {y} {z}")
            assert_contains(r, "placed the structure", f"place structure {s}")
            placed, bes = parse_placed_counts(r, f"place structure {s}")
            if placed < 10:
                raise AssertionError(f"{s} placed too few blocks: {placed} ({r})")
            # Check center-shifted origin (for fortress/monument centered around ox,oz)
            rx0 = x - 18 if s in ("minecraft:fortress", "minecraft:monument") else (x - 8 if s == "minecraft:bastion_remnant" else x)
            rz0 = z - 18 if s in ("minecraft:fortress", "minecraft:monument") else (z - 8 if s == "minecraft:bastion_remnant" else z)
            ry0 = y + 1 if s == "minecraft:pillager_outpost" else y
            found = verify_placed_region_has_block(env, rx0, ry0, rz0, sx + 12, sy, sz + 12, cands, s)
            return f"placed={placed} bes={bes} found={found}"

        step(f"place_structure_{slug}", _run)

    # Extra explicit verification: fortress blaze spawner + monument gold core
    def test_procedural_features() -> str:
        if not check_block_is(env, 414, 42, 0, "minecraft:spawner"):
            raise AssertionError("fortress blaze spawner missing at (414, 42, 0)")
        if not check_block_is(env, 1600, 4, 0, "minecraft:gold_block"):
            raise AssertionError("monument gold core missing at (1600, 4, 0)")
        if not check_block_is(env, 386, 41, 0, "minecraft:nether_wart"):
            raise AssertionError("fortress nether wart missing at (386, 41, 0)")
        spawner_nbt = env.cmd("data get block 414 42 0")
        assert_contains(spawner_nbt, "minecraft:blaze", "fortress spawner SpawnData")
        chest_nbt = env.cmd("data get block 416 41 -2")
        assert_contains(chest_nbt, "Items:", "fortress loot chest Items")
        return "fortress blaze spawner/wart/loot-chest + monument gold core verified"

    step("procedural_structure_features", test_procedural_features)
    print(f"\nALL {len(passed)}/{len(passed)} structure_place_e2e checks PASSED")


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Live TCP+RCON E2E for /place & /forceload")
    p.add_argument("--bin", required=True, help="Path to xbeichen binary")
    p.add_argument("--vanilla-data", default=DEFAULT_VANILLA_DATA, help="Path to vanilla-data dir")
    p.add_argument("--port", type=int, default=DEFAULT_PORT, help="TCP game port (32200-32299)")
    p.add_argument("--rcon-port", type=int, default=DEFAULT_RCON_PORT, help="RCON port (32200-32299)")
    p.add_argument("--rcon-password", default=DEFAULT_RCON_PASSWORD)
    p.add_argument("--seed", type=int, default=DEFAULT_SEED)
    return p.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    env = TestEnv(
        bin_path=args.bin,
        vanilla_data=args.vanilla_data,
        port=args.port,
        rcon_port=args.rcon_port,
        rcon_password=args.rcon_password,
        seed=args.seed,
    )
    try:
        print(f"Starting {args.bin} on port={args.port} rcon={args.rcon_port} ...")
        env.start()
        run_suite(env)
        return 0
    finally:
        env.stop()


if __name__ == "__main__":
    raise SystemExit(main())
