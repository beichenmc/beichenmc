#!/usr/bin/env python3
"""Stage 7 end-to-end verification suite for XBeichen (MC 26.4 / protocol 778).

Stdlib-only, event-driven verification reusing stage2_e2e, stage3_e2e, stage4_e2e,
and stage5_e2e helpers without modifying them.

Suites:
  1. Build (unless --skip-build) & `xb_probe stage7` parity matrix (6/6 required cases)
  2. Live Brigadier commands, /tick, gamerule, worldborder, scoreboard, execute selector,
     setblock (PLAY_CB_BLOCK_UPDATE = 9), time, weather & give via RCON with 2 live clients
  3. Optional live `beichenmc-proxy` -> `xbeichen` Brigadier slash-command check (--proxy-bin)

Use --self-test to verify all probe parsers, RCON response validators, wire checks,
and CLI builders offline with no server binary needed.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402
import stage3_e2e as s3  # noqa: E402
import stage4_e2e as s4  # noqa: E402
import stage5_e2e as s5  # noqa: E402

E2EError = s2.E2EError
REPO_ROOT = s2.REPO_ROOT

# MC 26.4 (protocol 778) ClientboundBlockUpdatePacket ID.
# Verified against pkg/xb_proto/play_packets.blood and stage2_e2e/stage4_e2e (id 9, not 8).
PLAY_CB_BLOCK_UPDATE = s4.PLAY_CB_BLOCK_UPDATE  # 9
PLAY_SB_CHAT_COMMAND = s2.PLAY_SB_CHAT_COMMAND  # 7

DEFAULT_RCON_PASSWORD = "xbtest"
DEFAULT_PROXY_SECRET = "proxy-s7-vel-secret-264"

REQUIRED_STAGE7_CASES = (
    "loot_fortune_silk",
    "loot_vanilla_load",
    "brigadier_parse_selectors",
    "tick_controller_freeze_step_sprint",
    "worldborder_damage_shrink",
    "advancements_scoreboard",
)

# ---------------------------------------------------------------------------
# Probe & RCON Parsers / Validators
# ---------------------------------------------------------------------------

STAGE7_CASE_RE = re.compile(
    r"^stage7_case\s+name=(\S+)\s+pass=(true|false)(?:\s+.*)?$"
)
STAGE7_SUMMARY_RE = re.compile(
    r"^stage7_summary\s+passed=(\d+)\s+total=(\d+)(?:\s+.*)?$"
)

_CMD_ERROR_RE = re.compile(
    r"^\s*(?:unknown command|error:|usage:|invalid\b|syntax error|expected\b|"
    r"failed\b|cannot\b|no entity was found|no player was found|"
    r"unknown gamerule|unknown objective|unknown block|unknown item)",
    re.IGNORECASE,
)

_TICK_RATE_PATTERNS = (
    re.compile(r"\brate\s*=\s*([0-9]+(?:\.[0-9]+)?)", re.IGNORECASE),
    re.compile(r"target_rate\s*=\s*([0-9]+(?:\.[0-9]+)?)", re.IGNORECASE),
    re.compile(r"target\s+tick\s+rate\s*:\s*([0-9]+(?:\.[0-9]+)?)", re.IGNORECASE),
    re.compile(r"\b([0-9]+(?:\.[0-9]+)?)\s*tps\b", re.IGNORECASE),
    re.compile(r"\b([0-9]+(?:\.[0-9]+)?)\s+per\s+second\b", re.IGNORECASE),
)

_GAMERULE_VAL_RE = re.compile(
    r"(?:currently\s+set\s+to\s*:?\s*|set\s+to\s*:?\s*|is\s*|=|\s)(true|false)\b",
    re.IGNORECASE,
)

_WORLDBORDER_SIZE_PATTERNS = (
    re.compile(r"currently\s+([0-9]+(?:\.[0-9]+)?)\s+block", re.IGNORECASE),
    re.compile(r"\b(?:size|worldborder|border)\s*[:=]\s*([0-9]+(?:\.[0-9]+)?)", re.IGNORECASE),
    re.compile(r"^\s*([0-9]+(?:\.[0-9]+)?)\s*$"),
    re.compile(r"\b([0-9]+(?:\.[0-9]+)?)\b"),
)

_SCORE_GET_PATTERNS = (
    re.compile(r"\bhas\s+(-?\d+)\b", re.IGNORECASE),
    re.compile(r"\bscore\s*[:=]\s*(-?\d+)\b", re.IGNORECASE),
    re.compile(r"=\s*(-?\d+)\s*$"),
    re.compile(r"^\s*(-?\d+)\s*$"),
)


def assert_cmd_ok(cmd: str, reply: str) -> str:
    """Assert that a command response is non-empty and not an error message."""
    text = reply.strip()
    if not text:
        raise E2EError(f"command {cmd!r} returned empty response")
    if _CMD_ERROR_RE.search(text):
        raise E2EError(f"command {cmd!r} failed: {text!r}")
    return text


def parse_stage7_probe_output(stdout: str) -> dict[str, Any]:
    """Parse `xb_probe stage7` output and enforce all 6 required passing cases."""
    cases: dict[str, bool] = {}
    summary: Optional[tuple[int, int]] = None

    for raw_line in stdout.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        mc = STAGE7_CASE_RE.match(line)
        if mc is not None:
            name, passed_str = mc.group(1), mc.group(2)
            cases[name] = passed_str == "true"
            continue
        ms = STAGE7_SUMMARY_RE.match(line)
        if ms is not None:
            summary = (int(ms.group(1)), int(ms.group(2)))

    if summary is None:
        raise E2EError(
            f"xb_probe stage7 missing 'stage7_summary passed=<N> total=<N>':\n{stdout}"
        )
    passed, total = summary

    failed_cases = sorted(name for name, ok in cases.items() if not ok)
    if failed_cases:
        raise E2EError(f"xb_probe stage7 had failing case(s): {failed_cases}\n{stdout}")

    missing = [name for name in REQUIRED_STAGE7_CASES if name not in cases]
    if missing:
        raise E2EError(f"xb_probe stage7 missing required case(s): {missing}\n{stdout}")

    if passed < 6 or passed != total:
        raise E2EError(
            f"xb_probe stage7 summary mismatch: passed={passed} total={total} (need >= 6 and passed == total)\n{stdout}"
        )

    parsed_passed = sum(1 for ok in cases.values() if ok)
    if parsed_passed != passed or len(cases) != total:
        raise E2EError(
            f"xb_probe stage7 case count mismatch: parsed {parsed_passed}/{len(cases)} vs summary {passed}/{total}\n{stdout}"
        )

    return {"cases": cases, "passed": passed, "total": total}


def parse_tick_query_output(reply: str) -> dict[str, Any]:
    """Parse `/tick query` reply into `{frozen: bool, rate: Optional[float], raw: str}`."""
    text = assert_cmd_ok("tick query", reply)
    lower = text.lower()

    frozen: Optional[bool]
    if "frozen=true" in lower or "is frozen" in lower or "game is frozen" in lower:
        frozen = True
    elif (
        "frozen=false" in lower
        or "unfrozen" in lower
        or "running normally" in lower
        or "game is running" in lower
        or "sprinting" in lower
        or "stepping" in lower
        or re.search(r"\bstate\s*=\s*running\b", lower)
    ):
        frozen = False
    else:
        raise E2EError(f"could not determine frozen state from tick query: {text!r}")

    rate: Optional[float] = None
    for pat in _TICK_RATE_PATTERNS:
        m = pat.search(text)
        if m is not None:
            rate = float(m.group(1))
            break

    return {"frozen": frozen, "rate": rate, "raw": text}


def assert_tick_action_ok(cmd: str, reply: str) -> str:
    """Validate `/tick freeze|step|rate|sprint|unfreeze` command responses."""
    return assert_cmd_ok(cmd, reply)


def parse_gamerule_bool_output(rule_name: str, reply: str) -> bool:
    """Parse a boolean gamerule query/set output."""
    text = assert_cmd_ok(f"gamerule {rule_name}", reply)
    stripped = text.strip().lower()
    if stripped in ("true", "false"):
        return stripped == "true"
    m = _GAMERULE_VAL_RE.search(text)
    if m is None:
        raise E2EError(
            f"could not parse boolean gamerule {rule_name!r} from: {text!r}"
        )
    return m.group(1).lower() == "true"


def parse_worldborder_size_output(reply: str) -> float:
    """Parse `/worldborder get` numeric diameter."""
    text = assert_cmd_ok("worldborder get", reply)
    for pat in _WORLDBORDER_SIZE_PATTERNS:
        m = pat.search(text)
        if m is not None:
            return float(m.group(1))
    raise E2EError(f"could not parse worldborder size from: {text!r}")


def parse_scoreboard_get_output(reply: str) -> int:
    """Parse `/scoreboard players get <holder> <obj>` integer value."""
    text = assert_cmd_ok("scoreboard players get", reply)
    for pat in _SCORE_GET_PATTERNS:
        m = pat.search(text)
        if m is not None:
            return int(m.group(1))
    raise E2EError(f"could not parse scoreboard integer from: {text!r}")


def validate_time_set_output(reply: str) -> str:
    return assert_cmd_ok("time set", reply)


def validate_weather_output(reply: str) -> str:
    return assert_cmd_ok("weather", reply)


def validate_give_output(reply: str) -> str:
    return assert_cmd_ok("give", reply)


# ---------------------------------------------------------------------------
# CLI Builders & Process Helpers
# ---------------------------------------------------------------------------


def build_xb_probe_stage7_cmd(probe_bin: str, vanilla_data: Optional[str] = None) -> list[str]:
    cmd = [probe_bin, "stage7"]
    if vanilla_data:
        cmd.extend(["--vanilla-data", vanilla_data])
    return cmd


def build_xbeichen_s7_cmd(
    binary: str,
    work_dir: str,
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
    return s5.build_xbeichen_s5_cmd(
        binary=binary,
        work_dir=work_dir,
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


def start_xbeichen_s7(
    binary: str, work_dir: str, **kwargs: Any
) -> tuple[s2.ManagedProcess, int, int, str]:
    cmd = build_xbeichen_s7_cmd(binary, work_dir, **kwargs)
    mp = s2.ManagedProcess(cmd, ready_regex=s2.READY_RE, label="xbeichen")
    m = mp.wait_ready(timeout=20.0)
    return mp, int(m.group(1)), int(m.group(2)), m.group(4)


def rcon_exec_pumped(
    rcon: s2.RconClient, clients: list[s5.Stage5MCClient], cmd: str
) -> str:
    """Drain connected clients around an RCON call so keep-alives stay healthy."""
    for c in clients:
        c.drain_pending()
    reply = rcon.exec(cmd)
    for c in clients:
        c.drain_pending()
    return reply


def _has_block_update(
    client: s5.Stage5MCClient, start_idx: int, pos: tuple[int, int, int]
) -> Optional[dict[str, Any]]:
    for upd in client.play.block_updates[start_idx:]:
        if upd["pos"] == pos:
            return upd
    return None


def _is_tick_query_chat(text: str) -> bool:
    low = text.lower()
    return (
        "frozen" in low
        or "running" in low
        or "tick rate" in low
        or "tps" in low
        or "per second" in low
    )


# ---------------------------------------------------------------------------
# Suite 1 — Build & `xb_probe stage7` Parity Matrix
# ---------------------------------------------------------------------------


def suite_1_build_and_stage7_probe(
    build_dir: str,
    skip_build: bool,
    vanilla_data: Optional[str],
    xbeichen_bin: Optional[str] = None,
    probe_bin: Optional[str] = None,
) -> tuple[str, str]:
    os.makedirs(build_dir, exist_ok=True)
    resolved_probe = os.path.abspath(probe_bin) if probe_bin else os.path.join(build_dir, "xb_probe")
    resolved_server = (
        os.path.abspath(xbeichen_bin) if xbeichen_bin else os.path.join(build_dir, "xbeichen")
    )

    if skip_build:
        for p in (resolved_probe, resolved_server):
            if not os.path.isfile(p):
                raise E2EError(f"--skip-build requested but missing artifact: {p}")
        print(f"[build] reusing artifacts: probe={resolved_probe} server={resolved_server}")
    else:
        if not probe_bin:
            s4.build_xb_probe(resolved_probe)
        elif not os.path.isfile(resolved_probe):
            raise E2EError(f"--probe-bin not found: {resolved_probe}")
        if not xbeichen_bin:
            s2.build_xbeichen(resolved_server)
        elif not os.path.isfile(resolved_server):
            raise E2EError(f"--xbeichen-bin not found: {resolved_server}")

    probe_cmd = build_xb_probe_stage7_cmd(resolved_probe, vanilla_data=vanilla_data)
    res = subprocess.run(probe_cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise E2EError(
            f"xb_probe stage7 failed (rc={res.returncode}):\nstdout:\n{res.stdout}\nstderr:\n{res.stderr}"
        )

    parsed = parse_stage7_probe_output(res.stdout)
    print(
        f"PASS [Suite 1] xb_probe stage7 parity matrix "
        f"(stage7_summary passed={parsed['passed']} total={parsed['total']})"
    )
    return resolved_server, resolved_probe


# ---------------------------------------------------------------------------
# Suite 2 — Live Brigadier Commands, /tick, GameRules, WorldBorder & Scoreboard
# ---------------------------------------------------------------------------


def suite_2_brigadier_tick_rules_scoreboard(
    server_bin: str, vanilla_data: Optional[str]
) -> None:
    with tempfile.TemporaryDirectory(prefix="xb_s7_cmd_") as tmp:
        work_dir = os.path.join(tmp, "work")
        os.makedirs(work_dir, exist_ok=True)
        mp, port, rcon_port, _ = start_xbeichen_s7(
            server_bin,
            work_dir,
            port=0,
            rcon_port=0,
            rcon_password=DEFAULT_RCON_PASSWORD,
            forwarding="none",
            vanilla_data=vanilla_data,
            view_distance=2,
            compression=256,
            accept_eula=True,
        )
        alice: Optional[s5.Stage5MCClient] = None
        bob: Optional[s5.Stage5MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            alice = s5.connect_stage5_player("127.0.0.1", port, "Alice")
            bob = s5.connect_stage5_player("127.0.0.1", port, "Bob")
            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)
            clients = [alice, bob]

            # 1. /tick freeze -> query -> step -> rate -> sprint -> unfreeze -> query
            assert_tick_action_ok("tick freeze", rcon_exec_pumped(rcon, clients, "tick freeze"))
            tq_frozen = parse_tick_query_output(rcon_exec_pumped(rcon, clients, "tick query"))
            if not tq_frozen["frozen"]:
                raise E2EError(f"expected tick query frozen=true after 'tick freeze', got {tq_frozen}")

            assert_tick_action_ok("tick step 5", rcon_exec_pumped(rcon, clients, "tick step 5"))
            assert_tick_action_ok("tick rate 40", rcon_exec_pumped(rcon, clients, "tick rate 40"))
            assert_tick_action_ok("tick sprint 20", rcon_exec_pumped(rcon, clients, "tick sprint 20"))
            assert_tick_action_ok("tick unfreeze", rcon_exec_pumped(rcon, clients, "tick unfreeze"))

            tq_after = parse_tick_query_output(rcon_exec_pumped(rcon, clients, "tick query"))
            if tq_after["frozen"]:
                raise E2EError(
                    f"expected tick query frozen=false after 'tick unfreeze', got {tq_after}"
                )
            if tq_after["rate"] is None or tq_after["rate"] <= 0.0:
                raise E2EError(
                    f"expected readable positive tick rate in final 'tick query', got {tq_after}"
                )

            # 2. /gamerule advance_time false -> query
            assert_cmd_ok(
                "gamerule advance_time false",
                rcon_exec_pumped(rcon, clients, "gamerule advance_time false"),
            )
            gr_val = parse_gamerule_bool_output(
                "advance_time",
                rcon_exec_pumped(rcon, clients, "gamerule advance_time"),
            )
            if gr_val is not False:
                raise E2EError(f"expected gamerule advance_time=false, got {gr_val}")

            # 3. /worldborder set 200 -> get
            assert_cmd_ok(
                "worldborder set 200",
                rcon_exec_pumped(rcon, clients, "worldborder set 200"),
            )
            wb_size = parse_worldborder_size_output(
                rcon_exec_pumped(rcon, clients, "worldborder get")
            )
            if abs(wb_size - 200.0) > 1e-3:
                raise E2EError(f"expected worldborder size 200.0, got {wb_size}")

            # 4. /scoreboard objectives & players
            assert_cmd_ok(
                "scoreboard objectives add kills dummy",
                rcon_exec_pumped(rcon, clients, "scoreboard objectives add kills dummy"),
            )
            assert_cmd_ok(
                "scoreboard players set Alice kills 5",
                rcon_exec_pumped(rcon, clients, "scoreboard players set Alice kills 5"),
            )
            assert_cmd_ok(
                "scoreboard players add Alice kills 3",
                rcon_exec_pumped(rcon, clients, "scoreboard players add Alice kills 3"),
            )
            score_8 = parse_scoreboard_get_output(
                rcon_exec_pumped(rcon, clients, "scoreboard players get Alice kills")
            )
            if score_8 != 8:
                raise E2EError(f"expected Alice kills == 8, got {score_8}")

            # 5. /execute as @a[name=Alice] run scoreboard players add @s kills 2
            assert_cmd_ok(
                "execute as @a[name=Alice] run scoreboard players add @s kills 2",
                rcon_exec_pumped(
                    rcon,
                    clients,
                    "execute as @a[name=Alice] run scoreboard players add @s kills 2",
                ),
            )
            score_10 = parse_scoreboard_get_output(
                rcon_exec_pumped(rcon, clients, "scoreboard players get Alice kills")
            )
            if score_10 != 10:
                raise E2EError(f"expected Alice kills == 10 after execute, got {score_10}")

            # 6. /setblock 0 65 0 minecraft:stone -> live BlockUpdate (PLAY_CB_BLOCK_UPDATE = 9)
            alice_bu_idx = len(alice.play.block_updates)
            bob_bu_idx = len(bob.play.block_updates)
            assert_cmd_ok(
                "setblock 0 65 0 minecraft:stone",
                rcon_exec_pumped(rcon, clients, "setblock 0 65 0 minecraft:stone"),
            )
            alice.pump_until(
                lambda: _has_block_update(alice, alice_bu_idx, (0, 65, 0)) is not None,
                "Alice receives BlockUpdate (id 9) at (0, 65, 0)",
                timeout=5.0,
            )
            bob.pump_until(
                lambda: _has_block_update(bob, bob_bu_idx, (0, 65, 0)) is not None,
                "Bob receives BlockUpdate (id 9) at (0, 65, 0)",
                timeout=5.0,
            )
            bu = _has_block_update(alice, alice_bu_idx, (0, 65, 0))
            assert bu is not None
            if bu["state_id"] <= 0:
                raise E2EError(
                    f"expected non-air state_id (> 0) for minecraft:stone at (0, 65, 0), got {bu}"
                )

            # 7. /time set 6000 & /weather rain
            validate_time_set_output(rcon_exec_pumped(rcon, clients, "time set 6000"))
            validate_weather_output(rcon_exec_pumped(rcon, clients, "weather rain"))

            # 8. /give Alice minecraft:diamond 3
            validate_give_output(
                rcon_exec_pumped(rcon, clients, "give Alice minecraft:diamond 3")
            )

            # Verify both clients stayed connected & healthy.
            s5.pump_all_for(clients, 0.15)
            list_reply = assert_cmd_ok("list", rcon_exec_pumped(rcon, clients, "list"))
            if "Alice" not in list_reply or "Bob" not in list_reply:
                raise E2EError(
                    f"expected Alice and Bob still online after Suite 2, got: {list_reply!r}"
                )

            alice.close()
            alice = None
            bob.close()
            bob = None
            s4.wait_for_clean_stop(mp, rcon)
            rcon = None
        finally:
            if rcon is not None:
                rcon.close()
            if alice is not None:
                alice.close()
            if bob is not None:
                bob.close()
            mp.stop()

    print(
        "PASS [Suite 2] Live Brigadier /tick, gamerule, worldborder, scoreboard, "
        f"execute selector, setblock (id={PLAY_CB_BLOCK_UPDATE}), time, weather & give"
    )


# ---------------------------------------------------------------------------
# Suite 3 — Live beichenmc-proxy -> xbeichen Brigadier Commands
# ---------------------------------------------------------------------------


def suite_3_proxy_brigadier_commands(
    server_bin: str, proxy_bin: str, vanilla_data: Optional[str]
) -> None:
    if not os.path.isfile(proxy_bin):
        raise E2EError(f"proxy binary not found: {proxy_bin}")
    proxy_port = s2.pick_free_loopback_port()

    with tempfile.TemporaryDirectory(prefix="xb_s7_proxy_") as tmp:
        be_work = os.path.join(tmp, "backend")
        px_dir = os.path.join(tmp, "proxy")
        os.makedirs(be_work, exist_ok=True)
        os.makedirs(px_dir, exist_ok=True)

        be_mp, be_port, rcon_port, _ = start_xbeichen_s7(
            server_bin,
            be_work,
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
        alice: Optional[s5.Stage5MCClient] = None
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

            alice = s5.connect_stage5_player("127.0.0.1", proxy_port, "Alice")
            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)

            # Non-op Alice running /setblock must get permission denied!
            deny_chat_idx = len(alice.play.system_chats)
            s3.send_command(alice, "/setblock 1 65 0 minecraft:stone")
            alice.pump_until(
                lambda: any(
                    "permission denied" in txt.lower()
                    for txt, _ in alice.play.system_chats[deny_chat_idx:]
                ),
                "non-op Alice receives permission denied for /setblock through beichenmc-proxy",
                timeout=5.0,
            )

            # Grant OP via RCON before running privileged commands.
            op_reply = assert_cmd_ok("op Alice", rcon_exec_pumped(rcon, [alice], "op Alice"))
            if "operator" not in op_reply.lower():
                raise E2EError(f"expected operator confirmation from RCON op Alice, got: {op_reply!r}")

            # /setblock through proxy -> client receives BlockUpdate
            bu_idx = len(alice.play.block_updates)
            s3.send_command(alice, "/setblock 1 65 0 minecraft:stone")
            alice.pump_until(
                lambda: _has_block_update(alice, bu_idx, (1, 65, 0)) is not None,
                "Alice receives BlockUpdate at (1, 65, 0) through beichenmc-proxy",
                timeout=5.0,
            )
            bu = _has_block_update(alice, bu_idx, (1, 65, 0))
            assert bu is not None
            if bu["state_id"] <= 0:
                raise E2EError(
                    f"expected non-air state_id through proxy for (1, 65, 0), got {bu}"
                )

            # /scoreboard through proxy -> verify authoritative state via RCON
            s3.send_command(alice, "/scoreboard objectives add pxkills dummy")
            s3.send_command(alice, "/scoreboard players set Alice pxkills 7")
            s5.pump_all_for([alice], 0.25)
            px_score = parse_scoreboard_get_output(
                rcon_exec_pumped(rcon, [alice], "scoreboard players get Alice pxkills")
            )
            if px_score != 7:
                raise E2EError(
                    f"expected Alice pxkills == 7 after /scoreboard via proxy, got {px_score}"
                )

            # /tick query through proxy -> client receives SystemChat feedback
            chat_idx = len(alice.play.system_chats)
            s3.send_command(alice, "/tick query")
            alice.pump_until(
                lambda: any(
                    _is_tick_query_chat(txt) for txt, _ in alice.play.system_chats[chat_idx:]
                ),
                "Alice receives /tick query response chat through beichenmc-proxy",
                timeout=5.0,
            )

            # Verify client stays healthy through proxy.
            s5.pump_all_for([alice], 0.15)
            list_reply = assert_cmd_ok("list", rcon_exec_pumped(rcon, [alice], "list"))
            if "Alice" not in list_reply:
                raise E2EError(
                    f"expected Alice still online through proxy after Suite 3, got: {list_reply!r}"
                )

            alice.close()
            alice = None
            s4.wait_for_clean_stop(be_mp, rcon)
            rcon = None
            px_mp.stop()
            px_mp = None
        finally:
            if rcon is not None:
                rcon.close()
            if alice is not None:
                alice.close()
            if px_mp is not None:
                px_mp.stop()
            be_mp.stop()

    print(
        "PASS [Suite 3] Live beichenmc-proxy -> xbeichen Brigadier /setblock, /scoreboard & /tick query"
    )


# ---------------------------------------------------------------------------
# Offline Self-Test (zero server required)
# ---------------------------------------------------------------------------


def _expect_e2e_error(label: str, fn: Any, *args: Any) -> None:
    try:
        fn(*args)
    except E2EError:
        return
    raise AssertionError(f"expected E2EError for {label}")


def run_self_test() -> None:
    # 1. CLI parsing & command builders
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

    assert build_xb_probe_stage7_cmd("/tmp/xb_probe") == ["/tmp/xb_probe", "stage7"]
    assert build_xb_probe_stage7_cmd("/tmp/xb_probe", "/vd") == [
        "/tmp/xb_probe",
        "stage7",
        "--vanilla-data",
        "/vd",
    ]
    srv_cmd = build_xbeichen_s7_cmd(
        "/tmp/xbeichen",
        "/tmp/work",
        port=0,
        rcon_port=0,
        rcon_password="xbtest",
        vanilla_data="/vd",
    )
    assert "--rcon-password" in srv_cmd and "xbtest" in srv_cmd
    assert "--vanilla-data" in srv_cmd and "/vd" in srv_cmd
    assert "--accept-eula" in srv_cmd

    # 2. Verify MC 26.4 packet constants match xb_proto
    assert PLAY_CB_BLOCK_UPDATE == 9
    assert PLAY_SB_CHAT_COMMAND == 7
    assert s3.encode_chat_command("/tick query") == b"\x0atick query"

    # 3. `xb_probe stage7` parser (positive & negative)
    good_probe = "\n".join(
        [
            "stage7_case name=loot_fortune_silk pass=true detail=ok",
            "stage7_case name=loot_vanilla_load pass=true vanilla_data=yes",
            "stage7_case name=brigadier_parse_selectors pass=true",
            "stage7_case name=tick_controller_freeze_step_sprint pass=true",
            "stage7_case name=worldborder_damage_shrink pass=true",
            "stage7_case name=advancements_scoreboard pass=true",
            "stage7_summary passed=6 total=6",
        ]
    )
    p = parse_stage7_probe_output(good_probe)
    assert p["passed"] == 6 and p["total"] == 6 and len(p["cases"]) == 6

    extra_probe = (
        good_probe.replace("stage7_summary passed=6 total=6", "")
        + "stage7_case name=extra_check pass=true\nstage7_summary passed=7 total=7\n"
    )
    p7 = parse_stage7_probe_output(extra_probe)
    assert p7["passed"] == 7 and p7["total"] == 7

    _expect_e2e_error("missing summary", parse_stage7_probe_output, "stage7_case name=a pass=true")
    _expect_e2e_error(
        "failing case",
        parse_stage7_probe_output,
        good_probe.replace(
            "name=loot_fortune_silk pass=true", "name=loot_fortune_silk pass=false"
        ).replace("passed=6 total=6", "passed=5 total=6"),
    )
    _expect_e2e_error(
        "missing required case",
        parse_stage7_probe_output,
        "\n".join(
            [
                "stage7_case name=loot_fortune_silk pass=true",
                "stage7_case name=loot_vanilla_load pass=true",
                "stage7_case name=brigadier_parse_selectors pass=true",
                "stage7_case name=tick_controller_freeze_step_sprint pass=true",
                "stage7_case name=worldborder_damage_shrink pass=true",
                "stage7_case name=other_case pass=true",
                "stage7_summary passed=6 total=6",
            ]
        ),
    )
    _expect_e2e_error(
        "summary mismatch",
        parse_stage7_probe_output,
        good_probe.replace("passed=6 total=6", "passed=5 total=6"),
    )

    # 4. RCON command validators
    assert assert_cmd_ok("time set 6000", "Set the time to 6000") == "Set the time to 6000"
    _expect_e2e_error("empty reply", assert_cmd_ok, "time set 6000", "   ")
    _expect_e2e_error("unknown cmd", assert_cmd_ok, "tick freeze", "Unknown command: tick freeze")
    _expect_e2e_error("usage error", assert_cmd_ok, "tick step 5", "Usage: tick step <n>")

    tq1 = parse_tick_query_output("The game is frozen\nTarget tick rate: 20.0 per second")
    assert tq1["frozen"] is True and abs(tq1["rate"] - 20.0) < 1e-6
    tq2 = parse_tick_query_output("Tick state: running frozen=false rate=40.0")
    assert tq2["frozen"] is False and abs(tq2["rate"] - 40.0) < 1e-6
    tq3 = parse_tick_query_output("The game is running normally\nTarget tick rate: 20.0 per second")
    assert tq3["frozen"] is False and abs(tq3["rate"] - 20.0) < 1e-6
    _expect_e2e_error("bad tick query", parse_tick_query_output, "Nothing to see here")

    assert parse_gamerule_bool_output("doDaylightCycle", "Gamerule doDaylightCycle is currently set to: false") is False
    assert parse_gamerule_bool_output("doDaylightCycle", "doDaylightCycle=true") is True
    assert parse_gamerule_bool_output("doDaylightCycle", "false") is False
    _expect_e2e_error("bad gamerule", parse_gamerule_bool_output, "doDaylightCycle", "42")

    assert abs(parse_worldborder_size_output("The world border is currently 200.0 block(s) wide") - 200.0) < 1e-6
    assert abs(parse_worldborder_size_output("worldborder=200") - 200.0) < 1e-6
    assert abs(parse_worldborder_size_output("200") - 200.0) < 1e-6
    _expect_e2e_error("bad worldborder", parse_worldborder_size_output, "border unchanged")

    assert parse_scoreboard_get_output("Alice has 8 [kills]") == 8
    assert parse_scoreboard_get_output("Alice kills = 10") == 10
    assert parse_scoreboard_get_output("score=-3") == -3
    assert parse_scoreboard_get_output("42") == 42
    _expect_e2e_error("bad score", parse_scoreboard_get_output, "Alice has no scores")

    assert validate_time_set_output("Set the time to 6000") == "Set the time to 6000"
    assert validate_weather_output("Set the weather to rain") == "Set the weather to rain"
    assert validate_give_output("Gave 3 [Diamond] to Alice") == "Gave 3 [Diamond] to Alice"

    # 5. Live client BlockUpdate (id 9) & tick query chat tracking
    c = s5.Stage5MCClient.__new__(s5.Stage5MCClient)
    c.name = "SelfTest"
    c.play = s5.Stage5PlayState()
    c._action_seq = 0

    bu_w = s2.PacketWriter()
    bu_w.write_position(0, 65, 0)
    bu_w.write_varint(1)
    c.handle_play_packet(PLAY_CB_BLOCK_UPDATE, bu_w.to_bytes())
    bu = _has_block_update(c, 0, (0, 65, 0))
    assert bu == {"pos": (0, 65, 0), "state_id": 1}
    assert _is_tick_query_chat("The game is running normally (20.0 TPS)") is True
    assert _is_tick_query_chat("Hello world") is False

    print(
        "PASS --self-test: Stage 7 probe parser, RCON validators (/tick, gamerule, worldborder, "
        "scoreboard, time, weather, give), BlockUpdate (id=9) tracking & CLI builders"
    )


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="XBeichen Stage 7 Loot, Brigadier Commands & Rules E2E suite"
    )
    ap.add_argument(
        "--self-test",
        action="store_true",
        help="run offline parser and command validator self-tests",
    )
    ap.add_argument(
        "--skip-build",
        action="store_true",
        help="reuse pre-built xb_probe & xbeichen binaries",
    )
    ap.add_argument(
        "--vanilla-data",
        default=None,
        help="optional path to vanilla-data/",
    )
    ap.add_argument(
        "--proxy-bin",
        default=None,
        help="optional path to beichenmc-proxy binary for Suite 3",
    )
    ap.add_argument(
        "--xbeichen-bin",
        default=None,
        help="optional path to pre-built xbeichen binary",
    )
    ap.add_argument(
        "--probe-bin",
        default=None,
        help="optional path to pre-built xb_probe binary",
    )
    ap.add_argument(
        "--build-dir",
        default=None,
        help="directory for built xb_probe and xbeichen binaries",
    )
    ap.add_argument(
        "--keep-tmp",
        action="store_true",
        help="keep temp build directory",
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

    tmp_obj: Optional[tempfile.TemporaryDirectory[str]] = None
    try:
        if args.build_dir:
            build_dir = os.path.abspath(args.build_dir)
        elif args.skip_build:
            build_dir = os.path.join(REPO_ROOT, "build")
        elif args.keep_tmp:
            build_dir = tempfile.mkdtemp(prefix="xb_s7_build_")
            print(f"[tmp] keeping build artifacts in {build_dir}")
        else:
            tmp_obj = tempfile.TemporaryDirectory(prefix="xb_s7_build_")
            build_dir = tmp_obj.name

        server_bin, _probe_bin = suite_1_build_and_stage7_probe(
            build_dir,
            skip_build=args.skip_build,
            vanilla_data=vanilla_data,
            xbeichen_bin=args.xbeichen_bin,
            probe_bin=args.probe_bin,
        )
        suite_2_brigadier_tick_rules_scoreboard(server_bin, vanilla_data)
        if args.proxy_bin:
            suite_3_proxy_brigadier_commands(server_bin, args.proxy_bin, vanilla_data)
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
