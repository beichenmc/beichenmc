#!/usr/bin/env python3
"""Stage 6 end-to-end verification suite for XBeichen (MC 26.4 / protocol 778).

Stdlib-only, event-driven verification reusing stage2_e2e and stage4_e2e helpers
without modifying them.

Suites:
  1. Build `xb_probe` & `xbeichen` (unless --skip-build) and run `xb_probe stage6`
     parity matrix (6/6 required cases)
  2. Live Stage 6 mechanics & Anvil block-entity cold restart:
     - Falling block (`sand`) drops in midair and sends live BlockUpdate (id 9)
     - Water + lava interaction converts to obsidian/cobblestone
     - Redstone circuit propagation (`s6_redstone_demo` + `s6_redstone_power`)
     - Hopper + furnace block entities (`s6_be_demo` + `s6_be_info`), `save-all`,
       on-disk Anvil `.mca` `block_entities` check, and cold-restart persistence
  3. Optional live `beichenmc-proxy` -> `xbeichen` Stage 6 BlockUpdate check (--proxy-bin)

Use --self-test to verify all parsers, validators, and CLI builders offline with no
compiled binaries required.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile
import time
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402
import stage4_e2e as s4  # noqa: E402

E2EError = s2.E2EError
REPO_ROOT = s2.REPO_ROOT

# MC 26.4 (protocol 778) packet ID from pkg/xb_proto/play_packets.blood (line 7).
PLAY_CB_BLOCK_UPDATE = s4.PLAY_CB_BLOCK_UPDATE  # 9

DEFAULT_RCON_PASSWORD = "xbtest"
DEFAULT_PROXY_SECRET = "proxy-s6-vel-secret-264"

# Flat-world surface in XBeichen default world is y = -60 (floor block at y = -61).
FLAT_SURFACE_Y = -60

REQUIRED_STAGE6_CASES: tuple[str, ...] = (
    "blocks_harvest_falling",
    "fluid_flow_interactions",
    "redstone_repeater_piston_observer",
    "hopper_8t_7t_chain",
    "furnace_smelt_200t_100t",
    "be_anvil_roundtrip",
)

# ---------------------------------------------------------------------------
# Strict Regex Contracts (shared 1:1 with xb_probe stage6 & server-s6 RCON)
# ---------------------------------------------------------------------------

STAGE6_CASE_RE = re.compile(
    r"^stage6_case\s+name=(\S+)\s+pass=(true|false)(?:\s+(.*))?$"
)
STAGE6_SUMMARY_RE = re.compile(
    r"^stage6_summary\s+passed=(\d+)\s+total=(\d+)(?:\s+(.*))?$"
)

S6_PLACE_RE = re.compile(
    r"^s6_place\s+x=(-?\d+)\s+y=(-?\d+)\s+z=(-?\d+)\s+block=(\S+)\s+state=(\d+)(?:\s+(.*))?$"
)
S6_GET_RE = re.compile(
    r"^s6_get\s+x=(-?\d+)\s+y=(-?\d+)\s+z=(-?\d+)\s+block=(\S+)\s+state=(\d+)(?:\s+(.*))?$"
)
S6_STEP_RE = re.compile(
    r"^s6_step\s+ticks=(\d+)\s+tick=(\d+)(?:\s+(.*))?$"
)
S6_REDSTONE_POWER_RE = re.compile(
    r"^s6_redstone_power\s+x=(-?\d+)\s+y=(-?\d+)\s+z=(-?\d+)\s+"
    r"power=(\d+)\s+powered=(true|false)(?:\s+(.*))?$"
)
S6_REDSTONE_DEMO_RE = re.compile(
    r"^s6_redstone_demo\s+ok=(true|false)\s+"
    r"lever=(-?\d+),(-?\d+),(-?\d+)\s+"
    r"lamp=(-?\d+),(-?\d+),(-?\d+)\s+"
    r"power=(\d+)\s+powered=(true|false)(?:\s+(.*))?$"
)
S6_BE_DEMO_RE = re.compile(
    r"^s6_be_demo\s+ok=(true|false)\s+"
    r"chest=(-?\d+),(-?\d+),(-?\d+)\s+"
    r"hopper=(-?\d+),(-?\d+),(-?\d+)\s+"
    r"furnace=(-?\d+),(-?\d+),(-?\d+)\s+"
    r"transferred=(\d+)\s+smelt_progress=(\d+)(?:\s+(.*))?$"
)
S6_BE_INFO_RE = re.compile(
    r"^s6_be_info\s+x=(-?\d+)\s+y=(-?\d+)\s+z=(-?\d+)\s+"
    r"kind=(\S+)\s+items=(\d+)\s+progress=(\d+)\s+burn=(\d+)(?:\s+(.*))?$"
)


# ---------------------------------------------------------------------------
# Normalization & Extra KV Parsing Helpers
# ---------------------------------------------------------------------------


def normalize_block_name(name: str) -> str:
    """Strip optional `minecraft:` prefix and lower-case for comparison."""
    cleaned = name.strip().lower()
    if cleaned.startswith("minecraft:"):
        return cleaned[len("minecraft:") :]
    return cleaned


def _parse_extra_kv(raw: Optional[str]) -> dict[str, str]:
    if not raw:
        return {}
    out: dict[str, str] = {}
    for tok in raw.split():
        if "=" in tok:
            k, v = tok.split("=", 1)
            out[k] = v
    return out


# ---------------------------------------------------------------------------
# `xb_probe stage6` Output Parsers
# ---------------------------------------------------------------------------


def parse_stage6_case_line(line: str) -> dict[str, Any]:
    m = STAGE6_CASE_RE.match(line.strip())
    if m is None:
        raise E2EError(f"unexpected stage6_case line: {line!r}")
    return {
        "name": m.group(1),
        "pass": m.group(2) == "true",
        "extra": _parse_extra_kv(m.group(3)),
    }


def parse_stage6_summary_line(line: str) -> dict[str, Any]:
    m = STAGE6_SUMMARY_RE.match(line.strip())
    if m is None:
        raise E2EError(f"unexpected stage6_summary line: {line!r}")
    return {
        "passed": int(m.group(1)),
        "total": int(m.group(2)),
        "extra": _parse_extra_kv(m.group(3)),
    }


def parse_stage6_probe_output(
    stdout: str,
    required_cases: tuple[str, ...] = REQUIRED_STAGE6_CASES,
    require_vanilla_data: bool = False,
) -> dict[str, Any]:
    cases: dict[str, dict[str, Any]] = {}
    summary: Optional[dict[str, Any]] = None

    for raw_line in stdout.splitlines():
        line = raw_line.strip()
        if line.startswith("stage6_case "):
            parsed = parse_stage6_case_line(line)
            cases[parsed["name"]] = parsed
        elif line.startswith("stage6_summary "):
            summary = parse_stage6_summary_line(line)

    if summary is None:
        raise E2EError(f"xb_probe stage6 output missing stage6_summary line:\n{stdout}")
    if summary["total"] < 6 or summary["passed"] < 6:
        raise E2EError(
            f"xb_probe stage6 expected passed>=6 and total>=6, got {summary}"
        )
    if summary["passed"] != summary["total"]:
        failed = sorted(name for name, rec in cases.items() if not rec["pass"])
        raise E2EError(
            f"xb_probe stage6 parity failure: {summary['passed']}/{summary['total']} "
            f"(failed={failed})"
        )

    for req in required_cases:
        rec = cases.get(req)
        if rec is None:
            raise E2EError(
                f"xb_probe stage6 missing required case {req!r}; saw {sorted(cases.keys())}"
            )
        if not rec["pass"]:
            raise E2EError(f"xb_probe stage6 required case {req!r} failed: {rec}")

    if require_vanilla_data:
        vd = summary["extra"].get("vanilla_data")
        if vd not in ("yes", "true", "1"):
            raise E2EError(
                f"xb_probe stage6 missing vanilla_data=yes in summary when --vanilla-data passed: {summary}"
            )

    return {"cases": cases, "summary": summary}


# ---------------------------------------------------------------------------
# Stage 6 RCON Output Parsers
# ---------------------------------------------------------------------------


def parse_s6_place_output(text: str) -> dict[str, Any]:
    m = S6_PLACE_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected s6_place output: {text!r}")
    return {
        "x": int(m.group(1)),
        "y": int(m.group(2)),
        "z": int(m.group(3)),
        "block": m.group(4),
        "state": int(m.group(5)),
        "extra": _parse_extra_kv(m.group(6)),
    }


def parse_s6_get_output(text: str) -> dict[str, Any]:
    m = S6_GET_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected s6_get output: {text!r}")
    return {
        "x": int(m.group(1)),
        "y": int(m.group(2)),
        "z": int(m.group(3)),
        "block": m.group(4),
        "state": int(m.group(5)),
        "extra": _parse_extra_kv(m.group(6)),
    }


def parse_s6_step_output(text: str) -> dict[str, Any]:
    m = S6_STEP_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected s6_step output: {text!r}")
    return {
        "ticks": int(m.group(1)),
        "tick": int(m.group(2)),
        "extra": _parse_extra_kv(m.group(3)),
    }


def parse_s6_redstone_power_output(text: str) -> dict[str, Any]:
    m = S6_REDSTONE_POWER_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected s6_redstone_power output: {text!r}")
    power = int(m.group(4))
    if not (0 <= power <= 15):
        raise E2EError(f"s6_redstone_power out of range [0..15]: {power}")
    return {
        "x": int(m.group(1)),
        "y": int(m.group(2)),
        "z": int(m.group(3)),
        "power": power,
        "powered": m.group(5) == "true",
        "extra": _parse_extra_kv(m.group(6)),
    }


def parse_s6_redstone_demo_output(text: str) -> dict[str, Any]:
    m = S6_REDSTONE_DEMO_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected s6_redstone_demo output: {text!r}")
    power = int(m.group(8))
    if not (0 <= power <= 15):
        raise E2EError(f"s6_redstone_demo power out of range [0..15]: {power}")
    return {
        "ok": m.group(1) == "true",
        "lever": (int(m.group(2)), int(m.group(3)), int(m.group(4))),
        "lamp": (int(m.group(5)), int(m.group(6)), int(m.group(7))),
        "power": power,
        "powered": m.group(9) == "true",
        "extra": _parse_extra_kv(m.group(10)),
    }


def parse_s6_be_demo_output(text: str) -> dict[str, Any]:
    m = S6_BE_DEMO_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected s6_be_demo output: {text!r}")
    return {
        "ok": m.group(1) == "true",
        "chest": (int(m.group(2)), int(m.group(3)), int(m.group(4))),
        "hopper": (int(m.group(5)), int(m.group(6)), int(m.group(7))),
        "furnace": (int(m.group(8)), int(m.group(9)), int(m.group(10))),
        "transferred": int(m.group(11)),
        "smelt_progress": int(m.group(12)),
        "extra": _parse_extra_kv(m.group(13)),
    }


def parse_s6_be_info_output(text: str) -> dict[str, Any]:
    m = S6_BE_INFO_RE.match(text.strip())
    if m is None:
        raise E2EError(f"unexpected s6_be_info output: {text!r}")
    return {
        "x": int(m.group(1)),
        "y": int(m.group(2)),
        "z": int(m.group(3)),
        "kind": m.group(4),
        "items": int(m.group(5)),
        "progress": int(m.group(6)),
        "burn": int(m.group(7)),
        "extra": _parse_extra_kv(m.group(8)),
    }


# ---------------------------------------------------------------------------
# CLI Builders & Binary Resolution Helpers
# ---------------------------------------------------------------------------


def build_xb_probe_stage6_cmd(
    probe_bin: str, vanilla_data: Optional[str] = None
) -> list[str]:
    cmd = [probe_bin, "stage6"]
    if vanilla_data:
        cmd.extend(["--vanilla-data", vanilla_data])
    return cmd


def build_xbeichen_s6_cmd(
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
    return s4.build_xbeichen_s4_cmd(
        binary,
        work_dir,
        world_dir,
        port=port,
        rcon_port=rcon_port,
        rcon_password=rcon_password,
        forwarding=forwarding,
        velocity_secret=velocity_secret,
        vanilla_data=vanilla_data,
        view_distance=view_distance,
        compression=compression,
        max_players=max_players,
        accept_eula=accept_eula,
    )


def resolve_binaries(
    build_dir: str,
    skip_build: bool,
    xbeichen_bin: Optional[str] = None,
    probe_bin: Optional[str] = None,
) -> tuple[str, str]:
    resolved_server = (
        os.path.abspath(xbeichen_bin)
        if xbeichen_bin
        else os.path.join(build_dir, "xbeichen")
    )
    resolved_probe = (
        os.path.abspath(probe_bin)
        if probe_bin
        else os.path.join(build_dir, "xb_probe")
    )
    if skip_build:
        for path, flag in (
            (resolved_probe, "--probe-bin"),
            (resolved_server, "--xbeichen-bin"),
        ):
            if not os.path.isfile(path):
                raise E2EError(
                    f"--skip-build requested but missing artifact {path} (override with {flag})"
                )
        return resolved_server, resolved_probe

    os.makedirs(build_dir, exist_ok=True)
    if not probe_bin:
        s4.build_xb_probe(resolved_probe)
    elif not os.path.isfile(resolved_probe):
        raise E2EError(f"--probe-bin not found: {resolved_probe}")

    if not xbeichen_bin:
        s2.build_xbeichen(resolved_server)
    elif not os.path.isfile(resolved_server):
        raise E2EError(f"--xbeichen-bin not found: {resolved_server}")

    return resolved_server, resolved_probe


def _wait_block_update_at(
    client: s4.Stage4MCClient,
    target_pos: Optional[tuple[int, int, int]] = None,
    min_index: int = 0,
    timeout: float = 5.0,
    expected_state_id: Optional[int] = None,
) -> dict[str, Any]:
    """Wait until client receives a BlockUpdate (id 9) at `target_pos` (optionally matching `expected_state_id`)."""
    matched: dict[str, Any] = {}

    def pred() -> bool:
        for upd in client.play.block_updates[min_index:]:
            if (target_pos is None or upd["pos"] == target_pos) and (
                expected_state_id is None or upd["state_id"] == expected_state_id
            ):
                matched["pkt"] = upd
                return True
        return False

    label = f"BlockUpdate at {target_pos}" if target_pos is not None else "BlockUpdate"
    if expected_state_id is not None:
        label = f"{label} state={expected_state_id}"
    client.pump_until(pred, f"{client.name} receives {label}", timeout=timeout)
    return matched["pkt"]


def _verify_anvil_block_entities(
    world_dir: str,
    expected_positions: dict[tuple[int, int, int], str],
) -> int:
    """Validate Anvil `.mca` files contain block_entities entries at expected positions."""
    by_region: dict[tuple[int, int], list[tuple[int, int, int, str]]] = {}
    for (bx, by, bz), kind in expected_positions.items():
        rx, rz = s4.region_coords_for_chunk(bx >> 4, bz >> 4)
        by_region.setdefault((rx, rz), []).append((bx, by, bz, kind))

    verified = 0
    for (rx, rz), items in sorted(by_region.items()):
        ov_region_dir = os.path.join(world_dir, "dimensions", "minecraft", "overworld", "region")
        if not os.path.isdir(ov_region_dir):
            ov_region_dir = os.path.join(world_dir, "region")
        mca_path = os.path.join(ov_region_dir, s4.region_filename(rx, rz))
        chunks = s4.read_mca_chunks(mca_path, require_zlib=True)
        for bx, by, bz, expected_kind in items:
            coord = (bx >> 4, bz >> 4)
            chunk = chunks.get(coord)
            if chunk is None:
                raise E2EError(
                    f"{s4.region_filename(rx, rz)} missing chunk {coord} for BE at {(bx, by, bz)}"
                )
            s4.validate_anvil_chunk(chunk, coord[0], coord[1])
            be_list = chunk.get("block_entities")
            if not isinstance(be_list, list) or not be_list:
                raise E2EError(
                    f"chunk {coord} missing non-empty 'block_entities' NBT list"
                )
            found = None
            for entry in be_list:
                if (
                    isinstance(entry, dict)
                    and entry.get("x") == bx
                    and entry.get("y") == by
                    and entry.get("z") == bz
                ):
                    found = entry
                    break
            if found is None:
                raise E2EError(
                    f"chunk {coord} block_entities missing entry at {(bx, by, bz)}; "
                    f"saw {[(e.get('x'), e.get('y'), e.get('z'), e.get('id')) for e in be_list[:10] if isinstance(e, dict)]}"
                )
            be_id = str(found.get("id", ""))
            if normalize_block_name(be_id) != normalize_block_name(expected_kind):
                raise E2EError(
                    f"chunk {coord} BE at {(bx, by, bz)} id={be_id!r}, expected {expected_kind!r}"
                )
            verified += 1
    return verified


def _pump_for(client: s4.Stage4MCClient, duration_s: float) -> None:
    deadline = time.monotonic() + duration_s
    while time.monotonic() < deadline:
        client.sock.settimeout(min(0.05, max(0.005, deadline - time.monotonic())))
        try:
            chunk = client.sock.recv(65536)
        except (TimeoutError, BlockingIOError, InterruptedError):
            continue
        if not chunk:
            raise EOFError(f"[{client.name}] server closed TCP connection")
        client.buf.extend(chunk)
        while True:
            unframed = s2.try_unframe_packet(client.buf, client.compression_threshold)
            if unframed is None:
                break
            pkt_id, payload, consumed = unframed
            del client.buf[:consumed]
            client.handle_play_packet(pkt_id, payload)


# ---------------------------------------------------------------------------
# Suite 1 — Build & `xb_probe stage6` Parity Matrix
# ---------------------------------------------------------------------------


def suite_1_build_and_probe(
    build_dir: str,
    skip_build: bool,
    vanilla_data: Optional[str],
    xbeichen_bin: Optional[str] = None,
    probe_bin: Optional[str] = None,
) -> tuple[str, str]:
    server_bin, resolved_probe = resolve_binaries(
        build_dir,
        skip_build=skip_build,
        xbeichen_bin=xbeichen_bin,
        probe_bin=probe_bin,
    )
    if skip_build:
        print(f"[build] reusing server={server_bin} probe={resolved_probe}")

    probe_cmd = build_xb_probe_stage6_cmd(resolved_probe, vanilla_data=vanilla_data)
    res = subprocess.run(probe_cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise E2EError(
            f"xb_probe stage6 failed (rc={res.returncode}):\nstdout:\n{res.stdout}\nstderr:\n{res.stderr}"
        )
    parsed = parse_stage6_probe_output(
        res.stdout,
        required_cases=REQUIRED_STAGE6_CASES,
        require_vanilla_data=bool(vanilla_data),
    )
    summary = parsed["summary"]
    print(
        f"PASS [Suite 1] xb_probe stage6 parity matrix "
        f"(passed={summary['passed']}/{summary['total']}, cases={len(parsed['cases'])})"
    )
    return server_bin, resolved_probe


# ---------------------------------------------------------------------------
# Suite 2 — Live Stage 6 Mechanics & Anvil Block-Entity Cold Restart
# ---------------------------------------------------------------------------


def suite_2_live_stage6_and_cold_restart(
    server_bin: str, vanilla_data: Optional[str]
) -> None:
    with tempfile.TemporaryDirectory(prefix="xb_s6_live_") as tmp:
        work_dir = os.path.join(tmp, "work")
        world_dir = os.path.join(tmp, "world")
        os.makedirs(work_dir, exist_ok=True)
        os.makedirs(world_dir, exist_ok=True)

        # ---- Phase A: falling block, fluid reaction, redstone, BE demo, save-all ----
        mp, port, rcon_port, _ = s4.start_xbeichen_s4(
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
        alice: Optional[s4.Stage4MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            alice = s4.Stage4MCClient("127.0.0.1", port, "Alice")
            alice.complete_login(forwarding_secret=None)
            alice.complete_configuration(echo_known_packs=True)
            alice.wait_play_ready(expected_chunks=25)

            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)

            # 2a. Falling block: place sand 4 blocks above flat ground (y=-56 -> lands at y=-60).
            sand_x, sand_top_y, sand_land_y, sand_z = 4, FLAT_SURFACE_Y + 4, FLAT_SURFACE_Y, 0
            setup_air_base = len(alice.play.block_updates)
            parse_s6_place_output(rcon.exec(f"s6_place {sand_x} {sand_land_y} {sand_z} air"))
            _wait_block_update_at(
                alice, (sand_x, sand_land_y, sand_z), min_index=setup_air_base, expected_state_id=0, timeout=5.0
            )
            bu_base = len(alice.play.block_updates)
            placed_sand = parse_s6_place_output(
                rcon.exec(f"s6_place {sand_x} {sand_top_y} {sand_z} sand")
            )
            if normalize_block_name(placed_sand["block"]) != "sand":
                raise E2EError(f"expected placed block sand, got {placed_sand}")

            parse_s6_step_output(rcon.exec("s6_step 30"))
            land_pkt_s2 = _wait_block_update_at(alice, (sand_x, sand_land_y, sand_z), min_index=bu_base, timeout=5.0)
            if land_pkt_s2["state_id"] == 0 or land_pkt_s2["state_id"] != placed_sand["state"]:
                raise E2EError(
                    f"falling sand BlockUpdate state mismatch: got={land_pkt_s2['state_id']} "
                    f"expected={placed_sand['state']}"
                )
            sand_top = parse_s6_get_output(rcon.exec(f"s6_get {sand_x} {sand_top_y} {sand_z}"))
            sand_bot = parse_s6_get_output(rcon.exec(f"s6_get {sand_x} {sand_land_y} {sand_z}"))
            if normalize_block_name(sand_top["block"]) != "air":
                raise E2EError(
                    f"falling sand did not vacate origin {(sand_x, sand_top_y, sand_z)}: {sand_top}"
                )
            if normalize_block_name(sand_bot["block"]) != "sand":
                raise E2EError(
                    f"falling sand did not land at {(sand_x, sand_land_y, sand_z)}: {sand_bot}"
                )

            # 2b. Water + lava interaction -> obsidian at lava source pos.
            fx, fy, fz = 8, FLAT_SURFACE_Y, 0
            parse_s6_place_output(rcon.exec(f"s6_place {fx} {fy} {fz} lava"))
            parse_s6_place_output(rcon.exec(f"s6_place {fx + 1} {fy} {fz} water"))
            parse_s6_step_output(rcon.exec("s6_step 20"))
            fluid_result = parse_s6_get_output(rcon.exec(f"s6_get {fx} {fy} {fz}"))
            fluid_adj = parse_s6_get_output(rcon.exec(f"s6_get {fx + 1} {fy} {fz}"))
            if normalize_block_name(fluid_result["block"]) != "obsidian":
                raise E2EError(
                    f"water+lava interaction did not produce obsidian at lava source pos {(fx, fy, fz)}: "
                    f"lava_pos={fluid_result} water_pos={fluid_adj}"
                )
            reacted_block = fluid_result["block"]

            # 2c. Redstone circuit demo & power query.
            rs_demo = parse_s6_redstone_demo_output(rcon.exec("s6_redstone_demo"))
            if not rs_demo["ok"] or not rs_demo["powered"] or rs_demo["power"] <= 0:
                raise E2EError(f"redstone demo did not propagate power: {rs_demo}")
            lx, ly, lz = rs_demo["lamp"]
            lamp_pwr = parse_s6_redstone_power_output(rcon.exec(f"s6_redstone_power {lx} {ly} {lz}"))
            if not lamp_pwr["powered"] or lamp_pwr["power"] <= 0:
                raise E2EError(f"redstone lamp at {(lx, ly, lz)} not powered: {lamp_pwr}")

            # 2d. Hopper & furnace block entities demo, query, save-all, and stop.
            be_demo = parse_s6_be_demo_output(rcon.exec("s6_be_demo"))
            if not be_demo["ok"]:
                raise E2EError(f"s6_be_demo failed: {be_demo}")
            if be_demo["transferred"] < 1:
                raise E2EError(f"expected hopper transferred >= 1, got {be_demo}")
            if be_demo["smelt_progress"] < 1:
                raise E2EError(f"expected furnace smelt_progress >= 1, got {be_demo}")

            chest_pos = be_demo["chest"]
            hopper_pos = be_demo["hopper"]
            furnace_pos = be_demo["furnace"]

            chest_before = parse_s6_be_info_output(
                rcon.exec(f"s6_be_info {chest_pos[0]} {chest_pos[1]} {chest_pos[2]}")
            )
            hopper_before = parse_s6_be_info_output(
                rcon.exec(f"s6_be_info {hopper_pos[0]} {hopper_pos[1]} {hopper_pos[2]}")
            )
            furnace_before = parse_s6_be_info_output(
                rcon.exec(f"s6_be_info {furnace_pos[0]} {furnace_pos[1]} {furnace_pos[2]}")
            )
            if normalize_block_name(chest_before["kind"]) != "chest":
                raise E2EError(f"expected chest BE before save, got {chest_before}")
            if normalize_block_name(hopper_before["kind"]) != "hopper":
                raise E2EError(f"expected hopper BE before save, got {hopper_before}")
            if normalize_block_name(furnace_before["kind"]) != "furnace":
                raise E2EError(f"expected furnace BE before save, got {furnace_before}")
            total_items_before = (
                chest_before["items"] + hopper_before["items"] + furnace_before["items"]
            )
            if total_items_before <= 0:
                raise E2EError(
                    f"expected > 0 total items in BE demo before save: "
                    f"chest={chest_before} hopper={hopper_before} furnace={furnace_before}"
                )

            saved_dirty = s4.parse_save_all_output(rcon.exec("save-all"))
            if saved_dirty <= 0:
                raise E2EError(f"expected save-all to flush > 0 dirty chunks, got {saved_dirty}")

            alice.close()
            alice = None
            s4.wait_for_clean_stop(mp, rcon)
            rcon = None
        finally:
            if rcon is not None:
                rcon.close()
            if alice is not None:
                alice.close()
            mp.stop()

        # ---- Phase B: inspect on-disk Anvil .mca block_entities ----
        s4.inspect_level_dat(os.path.join(world_dir, "level.dat"))
        be_count_disk = _verify_anvil_block_entities(
            world_dir,
            {
                chest_pos: chest_before["kind"],
                hopper_pos: hopper_before["kind"],
                furnace_pos: furnace_before["kind"],
            },
        )

        # ---- Phase C: cold restart on the same --world-dir ----
        mp2, port2, rcon_port2, _ = s4.start_xbeichen_s4(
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
        alice2: Optional[s4.Stage4MCClient] = None
        rcon2: Optional[s2.RconClient] = None
        try:
            alice2 = s4.Stage4MCClient("127.0.0.1", port2, "Alice")
            alice2.complete_login(forwarding_secret=None)
            alice2.complete_configuration(echo_known_packs=True)
            alice2.wait_play_ready(expected_chunks=25)

            rcon2 = s4.connect_rcon(rcon_port2, DEFAULT_RCON_PASSWORD)
            chest_after = parse_s6_be_info_output(
                rcon2.exec(f"s6_be_info {chest_pos[0]} {chest_pos[1]} {chest_pos[2]}")
            )
            hopper_after = parse_s6_be_info_output(
                rcon2.exec(f"s6_be_info {hopper_pos[0]} {hopper_pos[1]} {hopper_pos[2]}")
            )
            furnace_after = parse_s6_be_info_output(
                rcon2.exec(f"s6_be_info {furnace_pos[0]} {furnace_pos[1]} {furnace_pos[2]}")
            )
            for label, before, after in (
                ("chest", chest_before, chest_after),
                ("hopper", hopper_before, hopper_after),
                ("furnace", furnace_before, furnace_after),
            ):
                if normalize_block_name(after["kind"]) != normalize_block_name(before["kind"]):
                    raise E2EError(
                        f"cold restart {label} kind mismatch: before={before} after={after}"
                    )
                if after["items"] != before["items"]:
                    raise E2EError(
                        f"cold restart {label} item count mismatch: before={before} after={after}"
                    )
            if (
                furnace_before["progress"] <= 0
                or furnace_before["burn"] <= 0
                or furnace_after["progress"] < furnace_before["progress"]
                or furnace_after["burn"] <= 0
                or furnace_after["burn"] > furnace_before["burn"]
                or (furnace_after["progress"] - furnace_before["progress"])
                > (furnace_before["burn"] - furnace_after["burn"]) + 200
            ):
                raise E2EError(
                    f"cold restart furnace progress/burn mismatch: before={furnace_before} after={furnace_after}"
                )
            total_items_after = (
                chest_after["items"] + hopper_after["items"] + furnace_after["items"]
            )
            if total_items_after != total_items_before:
                raise E2EError(
                    f"cold restart BE item conservation mismatch: before={total_items_before} "
                    f"after={total_items_after} (chest={chest_after} hopper={hopper_after} "
                    f"furnace={furnace_after})"
                )
            if furnace_after["items"] == 0 and hopper_after["items"] == 0 and chest_after["items"] == 0:
                raise E2EError("cold restart lost all BE items")

            alice2.close()
            alice2 = None
            s4.wait_for_clean_stop(mp2, rcon2)
            rcon2 = None
        finally:
            if rcon2 is not None:
                rcon2.close()
            if alice2 is not None:
                alice2.close()
            mp2.stop()

    print(
        f"PASS [Suite 2] Live Stage 6 mechanics & Anvil BE cold restart "
        f"(fluid={reacted_block}, rs_power={lamp_pwr['power']}, "
        f"transferred={be_demo['transferred']}, smelt={be_demo['smelt_progress']}, "
        f"disk_be={be_count_disk}, items={total_items_after})"
    )


# ---------------------------------------------------------------------------
# Suite 3 — Optional Live `beichenmc-proxy` -> `xbeichen` Stage 6 BlockUpdates
# ---------------------------------------------------------------------------


def suite_3_proxy_stage6_block_updates(
    server_bin: str, proxy_bin: str, vanilla_data: Optional[str]
) -> None:
    if not os.path.isfile(proxy_bin):
        raise E2EError(f"proxy binary not found: {proxy_bin}")
    proxy_port = s2.pick_free_loopback_port()

    with tempfile.TemporaryDirectory(prefix="xb_s6_proxy_") as tmp:
        be_work = os.path.join(tmp, "backend")
        be_world = os.path.join(tmp, "world")
        px_dir = os.path.join(tmp, "proxy")
        os.makedirs(be_work, exist_ok=True)
        os.makedirs(be_world, exist_ok=True)
        os.makedirs(px_dir, exist_ok=True)

        be_mp, be_port, rcon_port, _ = s4.start_xbeichen_s4(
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
        charlie: Optional[s4.Stage4MCClient] = None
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

            charlie = s4.Stage4MCClient("127.0.0.1", proxy_port, "Charlie")
            charlie.complete_login(forwarding_secret=None, timeout=10.0)
            charlie.complete_configuration(echo_known_packs=True, timeout=10.0)
            charlie.wait_play_ready(expected_chunks=25, timeout=10.0)

            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)
            # Trigger falling sand over the proxy path and verify live BlockUpdate arrives.
            sand_x, sand_top_y, sand_land_y, sand_z = 3, FLAT_SURFACE_Y + 3, FLAT_SURFACE_Y, 2
            setup_air_base = len(charlie.play.block_updates)
            parse_s6_place_output(rcon.exec(f"s6_place {sand_x} {sand_land_y} {sand_z} air"))
            _wait_block_update_at(
                charlie, (sand_x, sand_land_y, sand_z), min_index=setup_air_base, expected_state_id=0, timeout=5.0
            )
            bu_base = len(charlie.play.block_updates)
            placed_sand = parse_s6_place_output(
                rcon.exec(f"s6_place {sand_x} {sand_top_y} {sand_z} sand")
            )
            parse_s6_step_output(rcon.exec("s6_step 25"))

            land_pkt = _wait_block_update_at(
                charlie, (sand_x, sand_land_y, sand_z), min_index=bu_base, timeout=5.0
            )
            if land_pkt["state_id"] == 0 or land_pkt["state_id"] != placed_sand["state"]:
                raise E2EError(
                    f"proxy falling sand BlockUpdate state mismatch: got={land_pkt['state_id']} "
                    f"expected={placed_sand['state']}"
                )
            sand_now = parse_s6_get_output(rcon.exec(f"s6_get {sand_x} {sand_land_y} {sand_z}"))
            if normalize_block_name(sand_now["block"]) != "sand":
                raise E2EError(
                    f"proxy falling sand missing at landing pos {(sand_x, sand_land_y, sand_z)}: {sand_now}"
                )

            # Keep connection healthy after mutation via redstone demo + ping pump.
            rs_demo = parse_s6_redstone_demo_output(rcon.exec("s6_redstone_demo"))
            if not rs_demo["ok"] or not rs_demo["powered"]:
                raise E2EError(f"proxy redstone demo failed: {rs_demo}")
            _pump_for(charlie, 0.2)

            charlie.close()
            charlie = None
            s4.wait_for_clean_stop(be_mp, rcon)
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

    print(
        f"PASS [Suite 3] Live beichenmc-proxy Stage 6 BlockUpdates "
        f"(land_state={land_pkt['state_id']}, rs_power={rs_demo['power']})"
    )


# ---------------------------------------------------------------------------
# Offline Self-Test (zero compiled binaries required)
# ---------------------------------------------------------------------------


def run_self_test() -> None:
    # 1. CLI arg parsing & builders
    parsed = parse_args(
        [
            "--skip-build",
            "--vanilla-data",
            "/vd",
            "--proxy-bin",
            "/px",
            "--xbeichen-bin",
            "/xb",
            "--probe-bin",
            "/pr",
            "--build-dir",
            "/bd",
            "--keep-tmp",
        ]
    )
    assert parsed.skip_build is True
    assert parsed.vanilla_data == "/vd"
    assert parsed.proxy_bin == "/px"
    assert parsed.xbeichen_bin == "/xb"
    assert parsed.probe_bin == "/pr"
    assert parsed.build_dir == "/bd"
    assert parsed.keep_tmp is True
    assert parsed.self_test is False

    assert build_xb_probe_stage6_cmd("/pr", "/vd") == [
        "/pr",
        "stage6",
        "--vanilla-data",
        "/vd",
    ]
    assert build_xb_probe_stage6_cmd("/pr") == ["/pr", "stage6"]

    srv_cmd = build_xbeichen_s6_cmd(
        "/xb",
        "/tmp/work",
        "/tmp/world",
        port=0,
        rcon_port=0,
        rcon_password="xbtest",
        vanilla_data="/vd",
    )
    assert "--world-dir" in srv_cmd and "/tmp/world" in srv_cmd
    assert "--rcon-password" in srv_cmd and "xbtest" in srv_cmd
    assert "--vanilla-data" in srv_cmd and "/vd" in srv_cmd
    assert "--accept-eula" in srv_cmd

    # 2. Verify MC 26.4 BlockUpdate packet ID matches pkg/xb_proto/play_packets.blood
    assert PLAY_CB_BLOCK_UPDATE == 9

    # 3. `xb_probe stage6` parsers (positive + negative)
    good_probe = "\n".join(
        [
            "stage6_case name=blocks_harvest_falling pass=true landed_y=-60",
            "stage6_case name=fluid_flow_interactions pass=true result=obsidian",
            "stage6_case name=redstone_repeater_piston_observer pass=true power=15",
            "stage6_case name=hopper_8t_7t_chain pass=true cooldown=8",
            "stage6_case name=furnace_smelt_200t_100t pass=true smelt=200",
            "stage6_case name=be_anvil_roundtrip pass=true roundtrip=ok",
            "stage6_summary passed=6 total=6 vanilla_data=yes",
        ]
    )
    probe_res = parse_stage6_probe_output(good_probe, require_vanilla_data=True)
    assert probe_res["summary"]["passed"] == 6
    assert probe_res["summary"]["total"] == 6
    assert probe_res["cases"]["fluid_flow_interactions"]["extra"]["result"] == "obsidian"

    for bad_stdout in (
        # Missing summary
        "stage6_case name=blocks_harvest_falling pass=true",
        # passed != total
        good_probe.replace("pass=true cooldown=8", "pass=false cooldown=7").replace(
            "passed=6 total=6", "passed=5 total=6"
        ),
        # Missing required case
        "\n".join(
            [
                "stage6_case name=blocks_harvest_falling pass=true",
                "stage6_case name=fluid_flow_interactions pass=true",
                "stage6_case name=redstone_repeater_piston_observer pass=true",
                "stage6_case name=hopper_8t_7t_chain pass=true",
                "stage6_case name=furnace_smelt_200t_100t pass=true",
                "stage6_case name=extra_case pass=true",
                "stage6_summary passed=6 total=6",
            ]
        ),
        # Too few cases (< 6)
        "stage6_summary passed=5 total=5",
    ):
        try:
            parse_stage6_probe_output(bad_stdout)
            raise E2EError(f"parse_stage6_probe_output should reject:\n{bad_stdout}")
        except E2EError:
            pass

    # 4. RCON parsers (positive + negative)
    assert parse_s6_place_output(
        "s6_place x=4 y=-56 z=0 block=minecraft:sand state=12"
    ) == {"x": 4, "y": -56, "z": 0, "block": "minecraft:sand", "state": 12, "extra": {}}

    assert parse_s6_get_output(
        "s6_get x=8 y=-60 z=0 block=minecraft:obsidian state=83"
    ) == {"x": 8, "y": -60, "z": 0, "block": "minecraft:obsidian", "state": 83, "extra": {}}

    assert parse_s6_step_output("s6_step ticks=30 tick=45") == {
        "ticks": 30,
        "tick": 45,
        "extra": {},
    }

    assert parse_s6_redstone_power_output(
        "s6_redstone_power x=1 y=-60 z=2 power=15 powered=true"
    ) == {"x": 1, "y": -60, "z": 2, "power": 15, "powered": True, "extra": {}}

    assert parse_s6_redstone_demo_output(
        "s6_redstone_demo ok=true lever=0,-60,4 lamp=4,-60,4 power=14 powered=true"
    ) == {
        "ok": True,
        "lever": (0, -60, 4),
        "lamp": (4, -60, 4),
        "power": 14,
        "powered": True,
        "extra": {},
    }

    assert parse_s6_be_demo_output(
        "s6_be_demo ok=true chest=0,-60,-4 hopper=0,-60,-3 furnace=0,-60,-2 "
        "transferred=1 smelt_progress=24"
    ) == {
        "ok": True,
        "chest": (0, -60, -4),
        "hopper": (0, -60, -3),
        "furnace": (0, -60, -2),
        "transferred": 1,
        "smelt_progress": 24,
        "extra": {},
    }

    assert parse_s6_be_info_output(
        "s6_be_info x=0 y=-60 z=-2 kind=minecraft:furnace items=3 progress=24 burn=1576 slot0=iron_ore:2"
    ) == {
        "x": 0,
        "y": -60,
        "z": -2,
        "kind": "minecraft:furnace",
        "items": 3,
        "progress": 24,
        "burn": 1576,
        "extra": {"slot0": "iron_ore:2"},
    }

    assert normalize_block_name("minecraft:obsidian") == "obsidian"
    assert normalize_block_name("Sand") == "sand"

    for bad_fn, bad_txt in (
        (parse_stage6_case_line, "stage6_case name=foo"),
        (parse_stage6_summary_line, "stage6_summary passed=6"),
        (parse_s6_get_output, "Block (0,0,0) = stone"),
        (parse_s6_redstone_power_output, "s6_redstone_power x=0 y=0 z=0 power=16 powered=true"),
        (parse_s6_be_info_output, "s6_be_info x=0 y=0 z=0 kind=chest"),
    ):
        try:
            bad_fn(bad_txt)
            raise E2EError(f"{bad_fn.__name__} should reject {bad_txt!r}")
        except E2EError:
            pass

    # 5. Offline Anvil block_entities verification test using stage4 fixture writers
    with tempfile.TemporaryDirectory(prefix="xb_s6_selftest_") as tmp:
        sec_pos = s4._make_section_fixture(-4, ["minecraft:air", "minecraft:chest"])
        chunk_pos = s4._nbt_compound(
            {
                "DataVersion": s4._nbt_int(s4.DATA_VERSION),
                "Status": s4._nbt_str("minecraft:full"),
                "xPos": s4._nbt_int(0),
                "zPos": s4._nbt_int(0),
                "Heightmaps": s4._nbt_compound({"WORLD_SURFACE": s4._nbt_long_array([0] * 37)}),
                "sections": s4._nbt_list(10, [sec_pos]),
                "block_entities": s4._nbt_list(
                    10,
                    [
                        {
                            "id": s4._nbt_str("minecraft:chest"),
                            "x": s4._nbt_int(0),
                            "y": s4._nbt_int(-60),
                            "z": s4._nbt_int(4),
                        }
                    ],
                ),
            }
        )
        sec_neg = s4._make_section_fixture(-4, ["minecraft:air", "minecraft:hopper"])
        chunk_neg = s4._nbt_compound(
            {
                "DataVersion": s4._nbt_int(s4.DATA_VERSION),
                "Status": s4._nbt_str("minecraft:full"),
                "xPos": s4._nbt_int(0),
                "zPos": s4._nbt_int(-1),
                "Heightmaps": s4._nbt_compound({"WORLD_SURFACE": s4._nbt_long_array([0] * 37)}),
                "sections": s4._nbt_list(10, [sec_neg]),
                "block_entities": s4._nbt_list(
                    10,
                    [
                        {
                            "id": s4._nbt_str("minecraft:hopper"),
                            "x": s4._nbt_int(0),
                            "y": s4._nbt_int(-60),
                            "z": s4._nbt_int(-4),
                        }
                    ],
                ),
            }
        )
        s4.write_mca_fixture(
            os.path.join(tmp, "region", "r.0.0.mca"), 0, 0, {(0, 0): chunk_pos}
        )
        s4.write_mca_fixture(
            os.path.join(tmp, "region", "r.0.-1.mca"), 0, -1, {(0, -1): chunk_neg}
        )
        assert (
            _verify_anvil_block_entities(
                tmp, {(0, -60, 4): "chest", (0, -60, -4): "minecraft:hopper"}
            )
            == 2
        )

    print(
        "PASS --self-test: Stage 6 probe/RCON parsers, Anvil BE verifier & CLI builders"
    )


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="XBeichen Stage 6 Blocks, Redstone, Fluids & Block Entities E2E suite"
    )
    ap.add_argument("--self-test", action="store_true", help="run offline parser & CLI self-tests")
    ap.add_argument("--skip-build", action="store_true", help="reuse pre-built binaries")
    ap.add_argument("--vanilla-data", default=None, help="optional path to vanilla-data/")
    ap.add_argument("--proxy-bin", default=None, help="optional path to beichenmc-proxy binary")
    ap.add_argument("--xbeichen-bin", default=None, help="explicit path to xbeichen binary")
    ap.add_argument("--probe-bin", default=None, help="explicit path to xb_probe binary")
    ap.add_argument("--build-dir", default=None, help="directory for built xb_probe & xbeichen")
    ap.add_argument("--keep-tmp", action="store_true", help="keep temp build directory")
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
            build_dir = tempfile.mkdtemp(prefix="xb_s6_build_")
            print(f"[tmp] keeping build artifacts in {build_dir}")
        else:
            tmp_obj = tempfile.TemporaryDirectory(prefix="xb_s6_build_")
            build_dir = tmp_obj.name

        server_bin, _probe_bin = suite_1_build_and_probe(
            build_dir,
            skip_build=args.skip_build,
            vanilla_data=vanilla_data,
            xbeichen_bin=args.xbeichen_bin,
            probe_bin=args.probe_bin,
        )
        suite_2_live_stage6_and_cold_restart(server_bin, vanilla_data)
        if args.proxy_bin:
            suite_3_proxy_stage6_block_updates(server_bin, args.proxy_bin, vanilla_data)
        else:
            print("SKIP [Suite 3] --proxy-bin not provided")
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
