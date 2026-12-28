#!/usr/bin/env python3
"""Live behavior-bot & soak sweep: Vanilla 26.4.1 vs XBeichen (protocol 779).

Orchestrates ALL 13 BeichenMC behavior bots plus the sustained multi-bot soak
against real Vanilla 26.4.1 and real XBeichen servers on isolated loopback
ports, preserving raw logs and raw verdicts without editing any external repo
or modifying any bot assertion/check/threshold:

  Two-endpoint *_diff bots (run once per fresh pair via loopback Via fronts):
    crafting_diff, menus_diff, anvil_diff, furnace_diff, brewing_diff

  Single-endpoint bots (run once on Vanilla and once on XBeichen, compared):
    combat, kb_diff, consumables, clicksync, portal_diff,
    metadata_sweep, playtest_checklist, survival_run

  Sustained multi-bot soak (run once on Vanilla and once on XBeichen):
    soak (tools/smp/soak.mjs)

Transport architecture:
  - The 13 Mineflayer bots run on the unmodified 26.1 (protocol 775) dependency
    tree (--node-modules) through two dedicated loopback xbeichen_proxy Via
    fronts (one per backend, [via].default-backend-protocol=779, offline mode,
    player-info-forwarding-mode="none").
  - The scripts are staged into a unique scratch subpath under --scratch-root
    (or system temp / $TMPDIR); the source BeichenMC repo is never written to.
  - Unmodified Mineflayer 4.39.0 (26.1, protocol 775) never emits `tick_end`
    (0x0d), and xbeichen_proxy only synthesizes ClientTickEnd for <1.21.2
    clients, causing Vanilla 26.4.1 to disconnect with "Invalid move player
    packet received" on the second movement packet in one tick (e.g. teleport
    position_look followed by physics position). In the scratch copy of
    tools/bots/lib/harness.js ONLY, a guarded per-client wrapper
    (`attachTickEndCompat`) is applied on BOTH endpoints (protocol >= 1.21.2,
    packet_tick_end present in active minecraft-data, play state, WeakSet
    deduped, no duplicate tick_end in the same turn) to emit real `tick_end`
    ({}) once after each movement packet (position, position_look, look,
    flying) including teleport responses, without filtering/dropping positions.
  - In the scratch copy of tools/bots/lib/harness.js ONLY, `setupPlatform`
    forceloads the platform chunks (-16..15) before filling (falling back to
    tp only if still unloaded) and immediately re-teleports bots onto (0,201,0)
    after fill so earlier teleports never leave bots falling during fill.
    Scratch copies of crafting_diff.js, menus_diff.js, and anvil_diff.js also
    run setupPlatform before their initial tp to (0.5,201,0.5).
  - clicksync.js uses 26.1 window_click schema for the 2 raw offhand swap
    writes and dumps `bot.inventory.slots` (0..45 incl. armor 5..8 and offhand
    45) instead of `bot.inventory.items()` (9..44 only); both armor (slots 5/6)
    and offhand (slot 45 swap-in and clear) are explicitly validated on both
    endpoints.
  - brewing_diff.js hardcodes 26.3's potion_contents wire component id (53)
    while defaulting BEICHEN_BOT_PROTOCOL='26.3'. In the scratch copy ONLY,
    when running on the 26.1 proxy stack, BEICHEN_BOT_PROTOCOL=26.1 is set and
    the single raw wire-skipper constant `id !== 53` is adapted to `id !== 51`
    (26.1's potion_contents id, noted in brewing_diff.js itself). No brew
    assertion, duration tolerance, fuel check, or byte comparison is altered.
  - soak.mjs uses java263_client.mjs (778). Because 778 and 779 are
    wire-identical clientbound and differ only in unused serverbound
    SetGameRule, the default `--soak-transport direct-779` adapts only the
    single handshake constant `JAVA_PROTOCOL_778 = 778` -> `779` in the scratch
    copy (pass `--soak-transport proxy-778` to run unmodified 778 through the
    Via proxies instead).
  - playtest_checklist.js checks literal brand === "beichenmc", which fails on
    Vanilla by design. Its raw verdict and raw check lines are preserved
    verbatim on both servers and explicitly annotated — never rewritten.
  - Parallel execution: single-endpoint bots and soak run Vanilla and XBeichen
    concurrently by default (`--parallel-engines` / `--no-parallel-engines`)
    with isolated per-engine scratch/results dirs; `--jobs N` (default 1)
    additionally runs multiple bots concurrently.

Usage:
  python3 tools/live_bots_sweep.py \\
      --xbeichen /path/to/xbeichen \\
      --vanilla-jar /path/to/vanilla-26.4.1.jar \\
      --vanilla-data /path/to/vanilla-data-2641 \\
      --beichen-root /path/to/beichenmc \\
      --node-modules /path/to/node_modules \\
      --proxy-bin /path/to/xbeichen_proxy \\
      [--proxy-data-dir DIR] [--only combat,kb_diff] \\
      [--jobs 1] [--no-parallel-engines] \\
      [--soak-seconds 120] [--soak-bots 2] [--json-out report.json]
  python3 tools/live_bots_sweep.py --self-test
"""

from __future__ import annotations

import argparse
import datetime
import json
import math
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from collections import deque
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass, field
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.abspath(os.path.join(SCRIPT_DIR, ".."))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import lockstep_xbeichen as lsx  # noqa: E402
import wire_parity_diff as wpd  # noqa: E402

E2EError = wpd.E2EError

DEFAULT_BEICHEN_ROOT = os.path.abspath(
    os.path.join(SCRIPT_DIR, "..", "..", "beichen", "beichenmc")
)
DEFAULT_SOAK_SECONDS = 120
MIN_SOAK_SECONDS = 30
MAX_SOAK_SECONDS = 3600
DEFAULT_SOAK_BOTS = 2
DEFAULT_SOAK_SEED = 20261214
MAX_CAPTURED_LOG_BYTES = 262_144
ORACLE_LOCK_PORTS = frozenset({25591, 25595})
PROTOCOL_779 = 779
PROTOCOL_26_1 = "26.1"

CLICKSYNC_LABELS = (
    "after-pickup-place",
    "after-shift-pickaxe",
    "after-shift-armor",
    "after-swap-offhand",
    "after-swap-back",
    "after-number-swap",
)

CLICKSYNC_ARMOR_EXPECTED = {
    "5": "diamond_helmetx1",
    "6": "diamond_chestplatex1",
}
CLICKSYNC_ARMOR_LABELS = (
    "after-shift-armor",
    "after-swap-offhand",
    "after-swap-back",
    "after-number-swap",
)

PLAYTEST_CHECKS = ("brand", "firstjoin", "relog", "sleep")

DIFF_SCENARIOS: dict[str, tuple[str, ...]] = {
    "crafting_diff": ("grid2x2", "table_pickaxe", "table_close"),
    "menus_diff": ("enchant_sword", "smithing_netherite", "grindstone_disenchant"),
    "anvil_diff": (
        "sword_sword_merge",
        "sword_sharp5_book",
        "sword_smite5_book",
        "sharp3_upgrade_to_4",
        "book_merge_sharp5",
        "incompatible_all",
        "plain_book_left_rejected",
        "rename_only",
        "repair_cost_tax",
        "diamond_repair_material",
        "iron_pick_iron_ingot",
        "shield_planks",
    ),
    "furnace_diff": ("smelt_iron",),
    "brewing_diff": ("brew_chain", "close_keeps"),
}

ALL_BOTS: tuple[str, ...] = (
    "combat",
    "kb_diff",
    "consumables",
    "crafting_diff",
    "clicksync",
    "menus_diff",
    "anvil_diff",
    "furnace_diff",
    "brewing_diff",
    "portal_diff",
    "metadata_sweep",
    "playtest_checklist",
    "survival_run",
    "soak",
)

BOT_TIMEOUTS_S: dict[str, float] = {
    "combat": 330.0,
    "kb_diff": 270.0,
    "consumables": 330.0,
    "crafting_diff": 300.0,
    "clicksync": 150.0,
    "menus_diff": 360.0,
    "anvil_diff": 420.0,
    "furnace_diff": 480.0,
    "brewing_diff": 540.0,
    "portal_diff": 450.0,
    "metadata_sweep": 180.0,
    "playtest_checklist": 180.0,
    "survival_run": 930.0,
}

# H.finish() result filename stem for scripts that call H.finish().
FINISH_SCENARIO_FILE: dict[str, str] = {
    "combat": "combat",
    "consumables": "consumables",
    "portal_diff": "portal-diff",
    "survival_run": "survival-run",
}

DIFF_BOTS = frozenset(DIFF_SCENARIOS.keys())
FINISH_BOTS = frozenset(FINISH_SCENARIO_FILE.keys())
SINGLE_BOTS = frozenset(
    name for name in ALL_BOTS if name not in DIFF_BOTS and name != "soak"
)

_READY_PROXY_RE = re.compile(r"Listening on", re.IGNORECASE)
_DIFF_ROW_RE = re.compile(
    r"^[ \t]*(OK|DIFF|FAIL)[ \t]+([A-Za-z0-9_]+)(?::[ \t]*(.*))?[ \t]*$"
)
_DIFF_DATA_RE = re.compile(r"^\s+(oracle|ours)\s+(\{.*\})\s*$", re.IGNORECASE)
_DIFF_SUMMARY_RE = re.compile(r"^(\d+)/(\d+)\s+scenarios identical\s*$")
_DIFF_DECODE_RE = re.compile(r"^client decode errors:\s*(\{.*\})\s*$")
_CLICKSYNC_ROW_RE = re.compile(r"^([a-z-]+)\s+(\{.*\})\s*$")
_META_SUMMARY_RE = re.compile(r"^summoned=(\d+)\s+decodeErrors=(\d+)\s*$")
_PLAYTEST_ROW_RE = re.compile(r"^(PASS|FAIL)\s+(brand|firstjoin|relog|sleep)\s+(.*)$")
_PLAYTEST_DECODE_RE = re.compile(r"^FAIL\s+client_decode_errors\s+(.*)$")
_PLAYTEST_KICKS_RE = re.compile(r"^kicks=(\d+)\s*$")
_PLAYTEST_END_RE = re.compile(r"^(PASS|FAIL)\s+playtest_checklist(?::\s*(.*))?\s*$")
_BRAND_VAL_RE = re.compile(r'brand=("(?:[^"\\]|\\.)*"|null)(?=\s|$)')
_ABSORB_NUM_RE = re.compile(r"(-?\d+(?:\.\d+)?)f?\s*$")

_BREWING_OLD_LINE = "  if (id !== 53) throw new Error(`no skip rule for component id ${id}`);"
_BREWING_NEW_LINE = (
    "  if (id !== 51) throw new Error(`no skip rule for component id ${id}`);"
    " // sweep transport adapt: 26.1 wire id"
)
_CLICKSYNC_DUMP_OLD_BLOCK = (
    "    const dump = (label) => {\n"
    "      const slots = {};\n"
    "      for (const it of bot.inventory.items()) slots[it.slot] = `${it.name}x${it.count}`;\n"
    "      console.log(label, JSON.stringify(slots));\n"
    "    };"
)
_CLICKSYNC_DUMP_NEW_BLOCK = (
    "    const dump = (label) => {\n"
    "      const slots = {};\n"
    "      for (let s = 0; s < bot.inventory.slots.length; s++) {\n"
    "        const it = bot.inventory.slots[s];\n"
    "        if (it) slots[s] = `${it.name}x${it.count}`;\n"
    "      }\n"
    "      console.log(label, JSON.stringify(slots));\n"
    "    }; // sweep adapt: include armor (5-8) and offhand (45) from inventory.slots"
)
_CLICKSYNC_OLD_BLOCK = (
    "    bot._client.write('container_click', {\n"
    "      windowId: 0, stateId: bot.inventory.stateId ?? 1, slot: shield.slot,\n"
    "      mouseButton: 40, mode: 2, changedSlots: {}, carriedItem: null,\n"
    "    });"
)
_CLICKSYNC_NEW_BLOCK = (
    "    bot._client.write('window_click', {\n"
    "      windowId: 0, stateId: bot.inventory.stateId ?? 1, slot: shield.slot,\n"
    "      mouseButton: 40, mode: 2, changedSlots: [], cursorItem: null,\n"
    "    }); // sweep transport adapt: 26.1 window_click schema"
)
_HARNESS_CREATEBOT_OLD = (
    "function createBot(options) {\n"
    "  const version = options.version || VERSION;\n"
    "  const bot = mineflayerFor(version).createBot({ ...options, version });\n"
    "  if (bot._client) versionOfClient.set(bot._client, version);\n"
    "  attachDecodeGuard(bot, options.username);\n"
    "  return bot;\n"
    "}"
)
_HARNESS_CREATEBOT_NEW = (
    "// sweep transport compat: Mineflayer 4.39.0 (26.1, protocol 775) never sends\n"
    "// tick_end (0x0d), and xbeichen-proxy only synthesizes ClientTickEnd for <1.21.2.\n"
    "// Vanilla 26.4.1 disconnects on a second movement packet in one tick (e.g.\n"
    "// teleport position_look followed by physics position). Emit one real tick_end\n"
    "// after each movement packet without filtering positions or duplicating tick_end.\n"
    "const _sweepTickEndClients = new WeakSet();\n"
    "const _sweepMovePackets = new Set(['position', 'position_look', 'look', 'flying']);\n"
    "function _sweepHasTickEndPacket(version) {\n"
    "  if (Number(PROTOCOL[version] || 0) < 768) return false;\n"
    "  try {\n"
    "    if (!mcDataByVersion.has(version)) {\n"
    "      mcDataByVersion.set(version, requireFrom(stackRootFor(version), 'minecraft-data')(version));\n"
    "    }\n"
    "    const mcData = mcDataByVersion.get(version);\n"
    "    const types = mcData && mcData.protocol && mcData.protocol.play &&\n"
    "      mcData.protocol.play.toServer && mcData.protocol.play.toServer.types;\n"
    "    return Boolean(types && types.packet_tick_end);\n"
    "  } catch (_) {\n"
    "    return false;\n"
    "  }\n"
    "}\n"
    "function attachTickEndCompat(botOrClient, version) {\n"
    "  try {\n"
    "    const v = version || VERSION;\n"
    "    if (!_sweepHasTickEndPacket(v)) return;\n"
    "    const client = (botOrClient && botOrClient._client) || botOrClient;\n"
    "    if (!client || typeof client.write !== 'function' || _sweepTickEndClients.has(client)) return;\n"
    "    _sweepTickEndClients.add(client);\n"
    "    const origWrite = client.write.bind(client);\n"
    "    let emittingTickEnd = false;\n"
    "    let autoTickEndInTurn = false;\n"
    "    let clearScheduled = false;\n"
    "    let emittedCount = 0;\n"
    "    const scheduleClear = () => {\n"
    "      if (clearScheduled) return;\n"
    "      clearScheduled = true;\n"
    "      queueMicrotask(() => {\n"
    "        clearScheduled = false;\n"
    "        autoTickEndInTurn = false;\n"
    "      });\n"
    "    };\n"
    "    client.__sweepTickEndCount = () => emittedCount;\n"
    "    client.write = function (name) {\n"
    "      if (name === 'tick_end') {\n"
    "        if (emittingTickEnd) return origWrite.apply(this, arguments);\n"
    "        if (autoTickEndInTurn) {\n"
    "          autoTickEndInTurn = false;\n"
    "          return undefined;\n"
    "        }\n"
    "        return origWrite.apply(this, arguments);\n"
    "      }\n"
    "      const res = origWrite.apply(this, arguments);\n"
    "      const state = this.protocolState || this.state;\n"
    "      if (\n"
    "        _sweepMovePackets.has(name) &&\n"
    "        state === 'play' &&\n"
    "        !this.ended &&\n"
    "        (!this.socket || !this.socket.destroyed) &&\n"
    "        !emittingTickEnd\n"
    "      ) {\n"
    "        emittingTickEnd = true;\n"
    "        try {\n"
    "          origWrite('tick_end', {});\n"
    "          emittedCount++;\n"
    "          autoTickEndInTurn = true;\n"
    "          scheduleClear();\n"
    "        } finally {\n"
    "          emittingTickEnd = false;\n"
    "        }\n"
    "      }\n"
    "      return res;\n"
    "    };\n"
    "  } catch (_) { /* compat guard must never break spawn */ }\n"
    "}\n"
    "function createBot(options) {\n"
    "  const version = options.version || VERSION;\n"
    "  const bot = mineflayerFor(version).createBot({ ...options, version });\n"
    "  if (bot._client) versionOfClient.set(bot._client, version);\n"
    "  attachDecodeGuard(bot, options.username);\n"
    "  attachTickEndCompat(bot, version);\n"
    "  return bot;\n"
    "}"
)
_HARNESS_SETUP_PLATFORM_OLD = (
    "async function setupPlatform(rc, names) {\n"
    "  for (const n of names) await rc.cmd(`tp ${n} 0 201 0`);\n"
    "  await sleep(500); // let the platform chunk become resident before filling\n"
    "  await rc.cmds([\n"
    "    'fill -15 199 -15 15 199 15 minecraft:bedrock',\n"
    "    'fill -15 200 -15 15 200 15 minecraft:stone',\n"
    "    'fill -15 201 -15 15 215 15 minecraft:air',\n"
    "    'difficulty normal',\n"
    "    'weather clear',\n"
    "    'time set 6000'\n"
    "  ]);\n"
    "  for (const n of names) {\n"
    "    await rc.cmds([\n"
    "      `gamemode survival ${n}`,\n"
    "      `clear ${n}`,\n"
    "      `effect clear ${n}`\n"
    "    ]);\n"
    "  }\n"
    "  await sleep(500); // let gamemode/clear settle before tp\n"
    "  for (const n of names) await rc.cmd(`tp ${n} 0 201 0`);\n"
    "}"
)
_HARNESS_SETUP_PLATFORM_NEW = (
    "async function setupPlatform(rc, names) {\n"
    "  // sweep adapt: forceload platform chunks before tp/fill so bots do not fall\n"
    "  // through empty air while fill runs; fallback to tp only if still unloaded.\n"
    "  await rc.cmd('forceload add -16 -16 15 15').catch(() => {});\n"
    "  let platformLoaded = false;\n"
    "  for (let attempt = 0; attempt < 15; attempt++) {\n"
    "    const r1 = String(await rc.cmd('fill -15 199 -15 15 199 15 minecraft:bedrock'));\n"
    "    const r2 = /not loaded/i.test(r1) ? r1 : String(await rc.cmd('fill -15 200 -15 15 200 15 minecraft:stone'));\n"
    "    const r3 = /not loaded/i.test(r2) ? r2 : String(await rc.cmd('fill -15 201 -15 15 215 15 minecraft:air'));\n"
    "    if (!/not loaded/i.test(r3)) { platformLoaded = true; break; }\n"
    "    if (attempt === 5) {\n"
    "      for (const n of names) await rc.cmd(`tp ${n} 0 201 0`);\n"
    "    }\n"
    "    await sleep(150);\n"
    "  }\n"
    "  if (!platformLoaded) {\n"
    "    throw new Error('setupPlatform: platform chunks still not loaded after 15 fill attempts');\n"
    "  }\n"
    "  await rc.cmds([\n"
    "    'difficulty normal',\n"
    "    'weather clear',\n"
    "    'time set 6000'\n"
    "  ]);\n"
    "  for (const n of names) await rc.cmd(`tp ${n} 0 201 0`);\n"
    "  for (const n of names) {\n"
    "    await rc.cmds([\n"
    "      `gamemode survival ${n}`,\n"
    "      `clear ${n}`,\n"
    "      `effect clear ${n}`\n"
    "    ]);\n"
    "  }\n"
    "  await sleep(500); // let gamemode/clear settle before final tp\n"
    "  for (const n of names) await rc.cmd(`tp ${n} 0 201 0`);\n"
    "}"
)
_PREP_TP_BEFORE_PLATFORM_CRAFT_MENUS_OLD = (
    "  await rc.cmd(`tp ${name} 0.5 201 0.5`);\n"
    "  await H.waitFor(\n"
    "    () => bot.entity && bot.entity.position.distanceTo(new H.Vec3(0.5, 201, 0.5)) < 1.5,\n"
    "    { label: 'tp landed' }\n"
    "  );\n"
    "  await H.setupPlatform(rc, [name]);"
)
_PREP_TP_BEFORE_PLATFORM_CRAFT_MENUS_NEW = (
    "  await H.setupPlatform(rc, [name]); // sweep adapt: build platform before initial tp\n"
    "  await rc.cmd(`tp ${name} 0.5 201 0.5`);\n"
    "  await H.waitFor(\n"
    "    () => bot.entity && bot.entity.position.distanceTo(new H.Vec3(0.5, 201, 0.5)) < 1.5,\n"
    "    { label: 'tp landed' }\n"
    "  );"
)
_PREP_TP_BEFORE_PLATFORM_ANVIL_OLD = (
    "    // tp must come after spawn — the player entity doesn't exist before.\n"
    "    await rc.cmd(`tp ${name} 0.5 201 0.5`);\n"
    "    // Wait until the bot's physics position reflects the tp — activating the\n"
    "    // anvil from the pre-tp position is out of reach and silently ignored.\n"
    "    await H.waitFor(\n"
    "      () => bot.entity && bot.entity.position.distanceTo(new H.Vec3(0.5, 201, 0.5)) < 1.5,\n"
    "      { label: 'tp landed' }\n"
    "    );\n"
    "    // Platform + a fresh anvil only now: vanilla unloads the spawn chunk\n"
    "    // while the server is empty, and `fill`/`setblock` into an unloaded chunk\n"
    "    // fails (\"That position is not loaded\"). A fresh anvil per scenario also\n"
    "    // undoes the previous scenario's damage roll.\n"
    "    await H.setupPlatform(rc, [name]);"
)
_PREP_TP_BEFORE_PLATFORM_ANVIL_NEW = (
    "    // sweep adapt: build/forceload platform before initial tp so bot does not fall during fill.\n"
    "    await H.setupPlatform(rc, [name]);\n"
    "    await rc.cmd(`tp ${name} 0.5 201 0.5`);\n"
    "    await H.waitFor(\n"
    "      () => bot.entity && bot.entity.position.distanceTo(new H.Vec3(0.5, 201, 0.5)) < 1.5,\n"
    "      { label: 'tp landed' }\n"
    "    );"
)
_JAVA263_OLD_LINE = "export const JAVA_PROTOCOL_778 = 778;"
_JAVA263_NEW_LINE = (
    "export const JAVA_PROTOCOL_778 = 779;"
    " // sweep transport adapt: 778/779 wire-identical clientbound; SB SetGameRule unused"
)

_INTERRUPTED: Optional[str] = None
_PORT_LOCK = threading.Lock()
_PRINT_LOCK = threading.Lock()
_TRANSPORT_MINEFLAYER = "proxy-26.1-via-779"


# ---------------------------------------------------------------------------
# Helpers: defaults, validation, redaction, logs
# ---------------------------------------------------------------------------


def default_beichen_root() -> str:
    env = os.environ.get("BEICHENMC_ROOT")
    if env and os.path.isdir(env):
        return os.path.abspath(env)
    return DEFAULT_BEICHEN_ROOT


def default_node_modules(beichen_root: str) -> str:
    env = os.environ.get("BEICHEN_NODE_MODULES")
    if env:
        return env
    return os.path.join(beichen_root, "tools", "bots", "node_modules")


def default_proxy_bin(xbeichen_bin: Optional[str] = None) -> str:
    env_bin = os.environ.get("XB_PROXY_BIN", "").strip()
    if env_bin:
        return env_bin
    candidates: list[str] = []
    if xbeichen_bin:
        candidates.append(
            os.path.join(
                os.path.dirname(os.path.abspath(xbeichen_bin)),
                "xbeichen_proxy",
            )
        )
    candidates.extend(
        [
            os.path.join(REPO_ROOT, "xbeichen_proxy"),
            os.path.join(REPO_ROOT, "dist", "xbeichen_proxy"),
            os.path.join(REPO_ROOT, "build", "xbeichen_proxy"),
        ]
    )
    for cand in candidates:
        if os.path.isfile(cand) and os.access(cand, os.X_OK):
            return cand
    return shutil.which("xbeichen_proxy") or ""


def parse_only_list(raw: str) -> list[str]:
    text = (raw or "").strip()
    if not text or text.lower() == "all":
        return list(ALL_BOTS)
    names = [part.strip() for part in text.split(",") if part.strip()]
    if not names:
        raise ValueError("--only requires at least one bot name")
    seen: set[str] = set()
    out: list[str] = []
    bad: list[str] = []
    for name in names:
        if name not in ALL_BOTS:
            bad.append(name)
        elif name not in seen:
            seen.add(name)
            out.append(name)
    if bad:
        raise ValueError(
            f"unknown bot(s): {', '.join(bad)}; valid: {', '.join(ALL_BOTS)}"
        )
    return out


def bounded_int(raw: str, lo: int, hi: int, label: str) -> int:
    try:
        val = int(raw)
    except ValueError as exc:
        raise argparse.ArgumentTypeError(
            f"{label} must be an integer in [{lo}, {hi}], got {raw!r}"
        ) from exc
    if val < lo or val > hi:
        raise argparse.ArgumentTypeError(
            f"{label} must be in [{lo}, {hi}], got {val}"
        )
    return val


def redact_secret(text: str, secret: str) -> str:
    if not secret:
        return text
    return text.replace(secret, "<rcon-password>")


def cap_text(text: str, limit: int = MAX_CAPTURED_LOG_BYTES) -> str:
    raw = text.encode("utf-8", errors="replace")
    if len(raw) <= limit:
        return text
    head_len = limit // 3
    tail_len = limit - head_len
    marker = f"\n... [truncated {len(raw) - limit} bytes] ...\n"
    head = raw[:head_len].decode("utf-8", errors="replace")
    tail = raw[-tail_len:].decode("utf-8", errors="replace")
    return head + marker + tail


def pick_safe_port(port_cursor: Optional[list[int]] = None) -> int:
    with _PORT_LOCK:
        for _ in range(32):
            port = (
                lsx.pick_port(port_cursor)
                if port_cursor is not None
                else wpd.pick_free_loopback_port()
            )
            if port not in ORACLE_LOCK_PORTS:
                return port
    raise E2EError("could not allocate a loopback port outside oracle lock set")


def build_port_cursor(port_base: Optional[int]) -> Optional[list[int]]:
    if port_base is None:
        return None
    if port_base < 1024 or port_base > 65000:
        raise E2EError(f"--port-base out of range: {port_base}")
    return [port_base]


def short_token() -> str:
    return uuid.uuid4().hex[:6]


def unique_bot_name(prefix: str, token: str) -> str:
    # Offline Minecraft usernames must be <= 16 ASCII [A-Za-z0-9_] chars.
    name = f"{prefix}{token}"
    if not re.fullmatch(r"[A-Za-z0-9_]{1,16}", name):
        raise E2EError(f"invalid generated bot username: {name!r}")
    return name


def save_raw_artifact(
    log_dir: Optional[str],
    bot: str,
    filename: str,
    content: str,
) -> Optional[str]:
    if not log_dir:
        return None
    target_dir = os.path.join(log_dir, bot)
    os.makedirs(target_dir, exist_ok=True)
    path = os.path.join(target_dir, filename)
    with open(path, "w", encoding="utf-8", errors="replace") as fh:
        fh.write(content)
    return path


def resolve_executable(candidate: str, label: str) -> Optional[str]:
    if not candidate:
        return None
    if os.path.sep in candidate:
        return os.path.abspath(candidate) if os.path.isfile(candidate) and os.access(candidate, os.X_OK) else None
    found = shutil.which(candidate)
    if found:
        return found
    if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
        return os.path.abspath(candidate)
    return None


def validate_prerequisites(
    args: argparse.Namespace,
    selected: list[str],
    node_modules: str,
    proxy_bin: str,
    proxy_data_dir: str,
) -> tuple[Optional[str], Optional[str], list[str]]:
    errors: list[str] = []
    if not os.path.isfile(args.xbeichen):
        errors.append(f"--xbeichen not found: {args.xbeichen}")
    if not os.path.isfile(args.vanilla_jar):
        errors.append(f"--vanilla-jar not found: {args.vanilla_jar}")
    if not os.path.isdir(args.vanilla_data):
        errors.append(f"--vanilla-data directory not found: {args.vanilla_data}")

    node_bin = resolve_executable(args.node_bin, "--node-bin")
    if node_bin is None:
        errors.append(f"--node-bin executable not found: {args.node_bin}")
    java_bin = resolve_executable(args.java_bin, "--java-bin")
    if java_bin is None:
        errors.append(f"--java-bin executable not found: {args.java_bin}")

    bots_dir = os.path.join(args.beichen_root, "tools", "bots")
    if not os.path.isdir(args.beichen_root):
        errors.append(f"--beichen-root directory not found: {args.beichen_root}")
    else:
        need_mineflayer = any(b != "soak" for b in selected)
        if need_mineflayer:
            harness_path = os.path.join(bots_dir, "lib", "harness.js")
            if not os.path.isfile(harness_path):
                errors.append(f"missing harness: {harness_path}")
            for b in selected:
                if b == "soak":
                    continue
                script = os.path.join(bots_dir, f"{b}.js")
                if not os.path.isfile(script):
                    errors.append(f"missing bot script: {script}")
        if "soak" in selected:
            for rel in (
                os.path.join("tools", "smp", "soak.mjs"),
                os.path.join("tools", "smp", "soak-lib.mjs"),
                os.path.join("tools", "bedrock-bots", "java263_client.mjs"),
                os.path.join("tools", "bench", "rcon.js"),
            ):
                full = os.path.join(args.beichen_root, rel)
                if not os.path.isfile(full):
                    errors.append(f"missing soak dependency: {full}")

    need_mineflayer = any(b != "soak" for b in selected)
    if need_mineflayer and not os.path.isdir(node_modules):
        errors.append(f"--node-modules directory not found: {node_modules}")

    need_proxy = need_mineflayer or (
        "soak" in selected and args.soak_transport == "proxy-778"
    )
    if need_proxy:
        if not proxy_bin or not os.path.isfile(proxy_bin):
            errors.append(
                f"--proxy-bin not found: {proxy_bin or '<unset>'}"
            )
        elif not os.access(proxy_bin, os.X_OK):
            errors.append(f"--proxy-bin is not executable: {proxy_bin}")
        via_map = os.path.join(proxy_data_dir, "via", "mappings.bin.zlib")
        if not os.path.isfile(via_map):
            errors.append(
                f"proxy via mappings not found: {via_map} "
                "(pass --proxy-data-dir or --vanilla-data with via/mappings.bin.zlib)"
            )

    return node_bin, java_bin, errors


# ---------------------------------------------------------------------------
# Isolated scratch staging (never modifies source repos)
# ---------------------------------------------------------------------------


@dataclass
class StagedSuite:
    root: str
    bots_dir: str
    results_dir: str
    smp_dir: str
    adaptations: list[dict[str, str]] = field(default_factory=list)


def _replace_exact(text: str, old: str, new: str, expected: int, label: str) -> str:
    count = text.count(old)
    if count != expected:
        raise E2EError(f"{label} expected {expected} match(es), found {count}")
    return text.replace(old, new, expected)


def adapt_harness_js(text: str) -> tuple[str, list[dict[str, str]]]:
    text = _replace_exact(
        text,
        _HARNESS_CREATEBOT_OLD,
        _HARNESS_CREATEBOT_NEW,
        1,
        "harness.js createBot tick_end transport compat",
    )
    text = _replace_exact(
        text,
        _HARNESS_SETUP_PLATFORM_OLD,
        _HARNESS_SETUP_PLATFORM_NEW,
        1,
        "harness.js setupPlatform forceload/re-tp guard",
    )
    return text, [
        {
            "file": "tools/bots/lib/harness.js",
            "reason": (
                "Transport compat on BOTH endpoints (Vanilla and XBeichen): "
                "unmodified Mineflayer 4.39.0 (26.1, protocol 775) never sends "
                "tick_end (0x0d) and xbeichen-proxy only synthesizes ClientTickEnd "
                "for <1.21.2, so Vanilla 26.4.1 disconnects with 'Invalid move "
                "player packet received' on the second movement packet in one tick. "
                "Guarded attachTickEndCompat (protocol >= 1.21.2, packet_tick_end "
                "in minecraft-data, play state, live socket, WeakSet dedupe, "
                "same-turn duplicate tick_end suppression) emits real tick_end ({}) "
                "once after each movement packet (position, position_look, look, "
                "flying) including teleport responses; no position packet is "
                "filtered, dropped, or delayed."
            ),
        },
        {
            "file": "tools/bots/lib/harness.js",
            "reason": (
                "setupPlatform forceloads platform chunks (-16..15) before filling "
                "(retrying unloaded chunks, tp fallback only after 5 attempts) and "
                "immediately re-teleports bots to (0,201,0) after fill so earlier "
                "teleports never leave bots falling during fill."
            ),
        },
    ]


def adapt_clicksync_js(text: str) -> tuple[str, list[dict[str, str]]]:
    text = _replace_exact(
        text,
        _CLICKSYNC_DUMP_OLD_BLOCK,
        _CLICKSYNC_DUMP_NEW_BLOCK,
        1,
        "clicksync.js dump inventory.slots adaptation",
    )
    text = _replace_exact(
        text,
        _CLICKSYNC_OLD_BLOCK,
        _CLICKSYNC_NEW_BLOCK,
        2,
        "clicksync.js container_click offhand swap writes",
    )
    return text, [
        {
            "file": "tools/bots/clicksync.js",
            "reason": (
                "26.1 minecraft-data defines window_click (0x12) with changedSlots "
                "array and cursorItem option; replaced 2 raw container_click writes "
                "(changedSlots: {}, carriedItem: null) preserving slot/button/mode/"
                "state. Also changed dump() from bot.inventory.items() (slots 9-44 "
                "only, excluding armor and offhand) to bot.inventory.slots (0-45 "
                "incl. armor 5-8 and offhand 45). Both armor (slots 5/6) and "
                "offhand (slot 45 swap-in and clear) are explicitly validated on "
                "both engines to prevent no-op false matches."
            ),
        }
    ]


def adapt_prep_order_js(bot_name: str, text: str) -> tuple[str, list[dict[str, str]]]:
    if bot_name in ("crafting_diff", "menus_diff"):
        text = _replace_exact(
            text,
            _PREP_TP_BEFORE_PLATFORM_CRAFT_MENUS_OLD,
            _PREP_TP_BEFORE_PLATFORM_CRAFT_MENUS_NEW,
            1,
            f"{bot_name}.js prep setupPlatform-before-tp adaptation",
        )
    elif bot_name == "anvil_diff":
        text = _replace_exact(
            text,
            _PREP_TP_BEFORE_PLATFORM_ANVIL_OLD,
            _PREP_TP_BEFORE_PLATFORM_ANVIL_NEW,
            1,
            "anvil_diff.js prep setupPlatform-before-tp adaptation",
        )
    else:
        return text, []
    return text, [
        {
            "file": f"tools/bots/{bot_name}.js",
            "reason": (
                "Reordered prep() to run H.setupPlatform before the initial "
                "tp to (0.5,201,0.5) so the bot does not fall through empty air "
                "while platform fill runs. Scenario assertions unchanged."
            ),
        }
    ]


def adapt_brewing_diff_js(text: str) -> tuple[str, list[dict[str, str]]]:
    text = _replace_exact(
        text,
        _BREWING_OLD_LINE,
        _BREWING_NEW_LINE,
        1,
        "brewing_diff.js potion_contents id 53 guard",
    )
    return text, [
        {
            "file": "tools/bots/brewing_diff.js",
            "reason": (
                "BEICHEN_BOT_PROTOCOL=26.1 runs through xbeichen-proxy Via "
                "(779 -> 775); 26.1 wire id for potion_contents is 51 "
                "(26.3 id 53 is hardcoded in the raw frame skipper). "
                "Assertions, brew durations, fuel and byte comparisons unchanged."
            ),
        }
    ]


def adapt_java263_client_mjs(text: str) -> tuple[str, list[dict[str, str]]]:
    text = _replace_exact(
        text,
        _JAVA263_OLD_LINE,
        _JAVA263_NEW_LINE,
        1,
        "java263_client.mjs JAVA_PROTOCOL_778 constant",
    )
    return text, [
        {
            "file": "tools/bedrock-bots/java263_client.mjs",
            "reason": (
                "Handshake protocol constant adapted from 778 to 779 for direct "
                "26.4.1 soak connections (778/779 are wire-identical clientbound "
                "and differ only in unused SB SetGameRule). All soak cases and "
                "assertions unchanged."
            ),
        }
    ]


def _dedupe_adaptations(items: list[dict[str, str]]) -> list[dict[str, str]]:
    seen: set[tuple[str, str]] = set()
    out: list[dict[str, str]] = []
    for item in items:
        key = (item.get("file", ""), item.get("reason", ""))
        if key not in seen:
            seen.add(key)
            out.append(item)
    return out


def build_transport_shim_info(
    selected: list[str], soak_transport: str
) -> dict[str, Any]:
    """Structured disclosure of any client transport shim applied during a run."""
    mineflayer_selected = any(b != "soak" for b in selected)
    soak_selected = "soak" in selected
    soak_bump = soak_selected and soak_transport == "direct-779"
    return {
        "active": mineflayer_selected,
        "name": "attachTickEndCompat" if mineflayer_selected else None,
        "packet": "tick_end (0x0d)" if mineflayer_selected else None,
        "endpoints": ["vanilla", "xbeichen"] if mineflayer_selected else [],
        "drops_or_filters_position_packets": False,
        "dedupes_same_turn_tick_end": mineflayer_selected,
        "soak_protocol_bump": soak_bump,
        "soak_transport": soak_transport if soak_selected else None,
        "summary": (
            "tick_end(0x0d) on vanilla+xbeichen"
            if mineflayer_selected
            else "none"
        ),
    }


def _safe_print(msg: str) -> None:
    with _PRINT_LOCK:
        print(msg)
        sys.stdout.flush()


def stage_beichen_tools(
    beichen_root: str,
    node_modules: str,
    selected: list[str],
    soak_transport: str,
    run_scratch: str,
) -> StagedSuite:
    stage_root = os.path.join(run_scratch, "beichen_stage")
    bots_src = os.path.join(beichen_root, "tools", "bots")
    bots_dst = os.path.join(stage_root, "tools", "bots")
    lib_dst = os.path.join(bots_dst, "lib")
    results_dst = os.path.join(bots_dst, "results")
    smp_dst = os.path.join(stage_root, "tools", "smp")
    bedrock_dst = os.path.join(stage_root, "tools", "bedrock-bots")
    bench_dst = os.path.join(stage_root, "tools", "bench")
    adaptations: list[dict[str, str]] = []

    need_mineflayer = any(b != "soak" for b in selected)
    if need_mineflayer:
        os.makedirs(lib_dst, exist_ok=True)
        os.makedirs(results_dst, exist_ok=True)
        pkg_json = os.path.join(bots_src, "package.json")
        if os.path.isfile(pkg_json):
            shutil.copyfile(pkg_json, os.path.join(bots_dst, "package.json"))
        lib_src = os.path.join(bots_src, "lib")
        for entry in sorted(os.listdir(lib_src)):
            src_file = os.path.join(lib_src, entry)
            if os.path.isfile(src_file) and entry.endswith(".js"):
                dst_file = os.path.join(lib_dst, entry)
                if entry == "harness.js":
                    with open(src_file, "r", encoding="utf-8") as fh:
                        text = fh.read()
                    text, h_adapts = adapt_harness_js(text)
                    with open(dst_file, "w", encoding="utf-8") as fh:
                        fh.write(text)
                    adaptations.extend(h_adapts)
                else:
                    shutil.copyfile(src_file, dst_file)
        for b in selected:
            if b == "soak":
                continue
            src_script = os.path.join(bots_src, f"{b}.js")
            dst_script = os.path.join(bots_dst, f"{b}.js")
            if b == "brewing_diff":
                with open(src_script, "r", encoding="utf-8") as fh:
                    text = fh.read()
                text, b_adapts = adapt_brewing_diff_js(text)
                with open(dst_script, "w", encoding="utf-8") as fh:
                    fh.write(text)
                adaptations.extend(b_adapts)
            elif b == "clicksync":
                with open(src_script, "r", encoding="utf-8") as fh:
                    text = fh.read()
                text, c_adapts = adapt_clicksync_js(text)
                with open(dst_script, "w", encoding="utf-8") as fh:
                    fh.write(text)
                adaptations.extend(c_adapts)
            elif b in ("crafting_diff", "menus_diff", "anvil_diff"):
                with open(src_script, "r", encoding="utf-8") as fh:
                    text = fh.read()
                text, p_adapts = adapt_prep_order_js(b, text)
                with open(dst_script, "w", encoding="utf-8") as fh:
                    fh.write(text)
                adaptations.extend(p_adapts)
            else:
                shutil.copyfile(src_script, dst_script)
        os.symlink(
            os.path.abspath(node_modules),
            os.path.join(bots_dst, "node_modules"),
        )

    if "soak" in selected:
        os.makedirs(smp_dst, exist_ok=True)
        os.makedirs(bedrock_dst, exist_ok=True)
        os.makedirs(bench_dst, exist_ok=True)
        for rel in (
            os.path.join("tools", "smp", "soak.mjs"),
            os.path.join("tools", "smp", "soak-lib.mjs"),
            os.path.join("tools", "bench", "rcon.js"),
        ):
            shutil.copyfile(
                os.path.join(beichen_root, rel),
                os.path.join(stage_root, rel),
            )
        src_client = os.path.join(
            beichen_root, "tools", "bedrock-bots", "java263_client.mjs"
        )
        dst_client = os.path.join(bedrock_dst, "java263_client.mjs")
        if soak_transport == "direct-779":
            with open(src_client, "r", encoding="utf-8") as fh:
                text = fh.read()
            text, j_adapts = adapt_java263_client_mjs(text)
            with open(dst_client, "w", encoding="utf-8") as fh:
                fh.write(text)
            adaptations.extend(j_adapts)
        else:
            shutil.copyfile(src_client, dst_client)
            adaptations.append(
                {
                    "file": "tools/bedrock-bots/java263_client.mjs",
                    "reason": (
                        "Unmodified 778 soak client routed through loopback "
                        "xbeichen-proxy Via fronts (default-backend-protocol=779)."
                    ),
                }
            )

    return StagedSuite(
        root=stage_root,
        bots_dir=bots_dst,
        results_dir=results_dst,
        smp_dir=smp_dst,
        adaptations=adaptations,
    )


def clear_dir_files(path: str) -> None:
    if not os.path.isdir(path):
        return
    for name in os.listdir(path):
        full = os.path.join(path, name)
        try:
            if os.path.isdir(full) and not os.path.islink(full):
                shutil.rmtree(full)
            else:
                os.unlink(full)
        except OSError:
            pass


# ---------------------------------------------------------------------------
# Proxy endpoint lifecycle (loopback only, forwarding none, Via -> 779)
# ---------------------------------------------------------------------------


def render_proxy_toml(*, proxy_port: int, backend_port: int, label: str) -> str:
    return (
        f'bind = "127.0.0.1:{proxy_port}"\n'
        f'motd = "XBeichen Live Bots ({label})"\n'
        "show-max-players = 20\n"
        "online-mode = false\n"
        'player-info-forwarding-mode = "none"\n'
        "\n"
        "[servers]\n"
        f'backend = "127.0.0.1:{backend_port}"\n'
        'try = ["backend"]\n'
        "\n"
        "[advanced]\n"
        "compression-threshold = 256\n"
        "login-ratelimit = 0\n"
        "connection-timeout = 5000\n"
        "read-timeout = 120000\n"
        "\n"
        "[via]\n"
        "enabled = true\n"
        "min-protocol = 763\n"
        "max-protocol = 779\n"
        f"default-backend-protocol = {PROTOCOL_779}\n"
    )


def _kill_process_group(proc: subprocess.Popen[str], sig: int) -> None:
    try:
        os.killpg(proc.pid, sig)
    except OSError:
        try:
            if sig == signal.SIGTERM:
                proc.terminate()
            else:
                proc.kill()
        except OSError:
            pass


class ProxyEndpoint:
    def __init__(
        self,
        label: str,
        port: int,
        backend_port: int,
        proc: subprocess.Popen[str],
        work_dir: str,
    ) -> None:
        self.label = label
        self.port = port
        self.backend_port = backend_port
        self.proc = proc
        self.work_dir = work_dir
        self._lock = threading.Lock()
        self._lines: deque[str] = deque(maxlen=2000)
        self._ready = threading.Event()
        self._thread = threading.Thread(target=self._drain, daemon=True)
        self._thread.start()

    def _drain(self) -> None:
        stream = self.proc.stdout
        if stream is None:
            return
        for raw in stream:
            line = raw.rstrip("\r\n")
            with self._lock:
                self._lines.append(line)
            if not self._ready.is_set() and _READY_PROXY_RE.search(line):
                self._ready.set()

    def wait_ready(self, timeout: float = 15.0) -> None:
        deadline = time.monotonic() + timeout
        while not self._ready.is_set():
            if self.proc.poll() is not None:
                self._thread.join(timeout=1.0)
                raise E2EError(
                    f"[proxy:{self.label}] exited rc={self.proc.returncode}\n"
                    f"{self.log_text()}"
                )
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise E2EError(
                    f"[proxy:{self.label}] timed out waiting for 'Listening on'\n"
                    f"{self.log_text()}"
                )
            self._ready.wait(timeout=min(0.05, rem))
        tcp_deadline = time.monotonic() + 10.0
        while time.monotonic() < tcp_deadline:
            if self.proc.poll() is not None:
                self._thread.join(timeout=1.0)
                raise E2EError(
                    f"[proxy:{self.label}] exited before TCP ready "
                    f"rc={self.proc.returncode}\n{self.log_text()}"
                )
            try:
                with socket.create_connection(("127.0.0.1", self.port), timeout=0.25):
                    return
            except OSError:
                time.sleep(0.05)
        raise E2EError(
            f"[proxy:{self.label}] timed out waiting TCP 127.0.0.1:{self.port}\n"
            f"{self.log_text()}"
        )

    def log_text(self) -> str:
        with self._lock:
            return "\n".join(self._lines)

    def alive(self) -> bool:
        return self.proc.poll() is None

    def close(self, keep_work_dir: bool = False) -> None:
        if self.proc.poll() is None:
            try:
                if self.proc.stdin is not None:
                    self.proc.stdin.write("stop\n")
                    self.proc.stdin.flush()
            except (OSError, ValueError):
                pass
            try:
                self.proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                _kill_process_group(self.proc, signal.SIGTERM)
                try:
                    self.proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    _kill_process_group(self.proc, signal.SIGKILL)
                    try:
                        self.proc.wait(timeout=2.0)
                    except subprocess.TimeoutExpired:
                        pass
        self._thread.join(timeout=1.0)
        if not keep_work_dir:
            shutil.rmtree(self.work_dir, ignore_errors=True)


def launch_proxy(
    *,
    label: str,
    proxy_bin: str,
    proxy_data_dir: str,
    backend_port: int,
    run_scratch: str,
    port_cursor: Optional[list[int]] = None,
) -> ProxyEndpoint:
    work_dir = tempfile.mkdtemp(prefix=f"xb_proxy_{label}_", dir=run_scratch)
    proxy_port = pick_safe_port(port_cursor)
    proxy: Optional[ProxyEndpoint] = None
    try:
        with open(os.path.join(work_dir, "eula.txt"), "w", encoding="utf-8") as fh:
            fh.write("eula=true\n")
        cfg_path = os.path.join(work_dir, "proxy.toml")
        with open(cfg_path, "w", encoding="utf-8") as fh:
            fh.write(
                render_proxy_toml(
                    proxy_port=proxy_port,
                    backend_port=backend_port,
                    label=label,
                )
            )
        cmd = [
            os.path.abspath(proxy_bin),
            "--config",
            cfg_path,
            "--data-dir",
            os.path.abspath(proxy_data_dir),
            "--accept-eula",
        ]
        env = os.environ.copy()
        env["TMPDIR"] = run_scratch
        proc = subprocess.Popen(
            cmd,
            cwd=work_dir,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
            start_new_session=True,
        )
        proxy = ProxyEndpoint(label, proxy_port, backend_port, proc, work_dir)
        proxy.wait_ready(timeout=15.0)
        return proxy
    except Exception:
        if proxy is not None:
            proxy.close()
        else:
            shutil.rmtree(work_dir, ignore_errors=True)
        raise


# ---------------------------------------------------------------------------
# Server-pair context & subprocess execution
# ---------------------------------------------------------------------------


@dataclass
class EngineBundle:
    label: str
    endpoint: lsx.Endpoint
    proxy: Optional[ProxyEndpoint] = None

    @property
    def client_port(self) -> int:
        return self.proxy.port if self.proxy is not None else self.endpoint.port

    def check_health(self) -> list[str]:
        issues: list[str] = []
        if self.endpoint.mp.proc.poll() is not None:
            issues.append(
                f"{self.label} server exited rc={self.endpoint.mp.proc.returncode}"
            )
        if self.proxy is not None and not self.proxy.alive():
            issues.append(
                f"{self.label} proxy exited rc={self.proxy.proc.returncode}"
            )
        return issues

    def snapshot_logs(self) -> dict[str, Any]:
        snap: dict[str, Any] = {
            "server_rc": self.endpoint.mp.proc.poll(),
            "server_stdout": cap_text(self.endpoint.mp.stdout_text()),
            "server_stderr": cap_text(self.endpoint.mp.stderr_text()),
        }
        if self.proxy is not None:
            snap["proxy_rc"] = self.proxy.proc.poll()
            snap["proxy_log"] = cap_text(self.proxy.log_text())
        return snap

    def close(self) -> None:
        if self.proxy is not None:
            try:
                self.proxy.close()
            except Exception:
                pass
            self.proxy = None
        try:
            self.endpoint.close()
        except Exception:
            pass


def launch_engine_bundle(
    *,
    label: str,
    args: argparse.Namespace,
    java_bin: str,
    proxy_bin: str,
    proxy_data_dir: str,
    need_proxy: bool,
    run_scratch: str,
    port_cursor: Optional[list[int]],
) -> EngineBundle:
    if label == "vanilla":
        ep = lsx.launch_vanilla(
            args.vanilla_jar,
            args.seed,
            smp=False,
            java_bin=java_bin,
            port_cursor=port_cursor,
        )
    elif label == "xbeichen":
        ep = lsx.launch_xbeichen(
            args.xbeichen,
            args.vanilla_data,
            smp=False,
            seed=args.seed,
            port_cursor=port_cursor,
        )
    else:
        raise E2EError(f"unknown engine label: {label}")
    proxy: Optional[ProxyEndpoint] = None
    if need_proxy:
        try:
            proxy = launch_proxy(
                label=label,
                proxy_bin=proxy_bin,
                proxy_data_dir=proxy_data_dir,
                backend_port=ep.port,
                run_scratch=run_scratch,
                port_cursor=port_cursor,
            )
        except Exception:
            ep.close()
            raise
    return EngineBundle(label=label, endpoint=ep, proxy=proxy)


def clean_bot_env(
    *,
    node_modules: str,
    run_scratch: str,
    oracle_spec: Optional[str] = None,
    rcon_password: Optional[str] = None,
) -> dict[str, str]:
    env = os.environ.copy()
    for stale in (
        "BEICHEN_BOT_PROTOCOL",
        "BEICHEN_OLD_CLIENT_PROTOCOL",
        "BEICHEN_ORACLE",
        "SURVIVAL_ONLY",
        "SURVIVAL_DEBUG",
        "ANVIL_DEBUG",
        "SMP_RCON_PASSWORD",
        "NODE_PATH",
    ):
        env.pop(stale, None)
    env["BEICHEN_BOT_PROTOCOL"] = PROTOCOL_26_1
    env["BEICHEN_DISABLE_UPDATE_CHECK"] = "1"
    env["TMPDIR"] = run_scratch
    if node_modules:
        env["NODE_PATH"] = os.path.abspath(node_modules)
    if oracle_spec is not None:
        env["BEICHEN_ORACLE"] = oracle_spec
    if rcon_password is not None:
        env["SMP_RCON_PASSWORD"] = rcon_password
    return env


def run_node_command(
    cmd: list[str],
    *,
    cwd: str,
    env: dict[str, str],
    timeout_s: float,
    graceful_sigterm: bool = False,
) -> dict[str, Any]:
    started = time.monotonic()
    timed_out = False
    proc = subprocess.Popen(
        cmd,
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    stdout = ""
    stderr = ""
    try:
        try:
            stdout, stderr = proc.communicate(timeout=timeout_s)
        except subprocess.TimeoutExpired:
            timed_out = True
            _kill_process_group(proc, signal.SIGTERM)
            grace = 10.0 if graceful_sigterm else 3.0
            try:
                stdout, stderr = proc.communicate(timeout=grace)
            except subprocess.TimeoutExpired:
                _kill_process_group(proc, signal.SIGKILL)
                try:
                    stdout, stderr = proc.communicate(timeout=5.0)
                except subprocess.TimeoutExpired:
                    stdout = stdout or ""
                    stderr = stderr or ""
    except BaseException:
        if proc.poll() is None:
            _kill_process_group(proc, signal.SIGKILL)
            try:
                proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                pass
        raise
    return {
        "rc": proc.returncode,
        "timed_out": timed_out,
        "elapsed_s": round(time.monotonic() - started, 3),
        "stdout": stdout or "",
        "stderr": stderr or "",
        "cmd_display": redact_secret(" ".join(cmd), lsx.DEFAULT_RCON_PASSWORD),
    }


def extract_harness_warnings(stdout: str, stderr: str) -> dict[str, list[str]]:
    decode_lines: list[str] = []
    chunk_lines: list[str] = []
    chat_gap_lines: list[str] = []
    for text in (stdout, stderr):
        for line in text.splitlines():
            s = line.strip()
            if s.startswith("DECODE-ERROR"):
                decode_lines.append(s)
            elif s.startswith("CHUNK-RANGE"):
                chunk_lines.append(s)
            elif s.startswith("CHAT-GAP"):
                chat_gap_lines.append(s)
    return {
        "decode_error_lines": decode_lines,
        "chunk_range_lines": chunk_lines,
        "chat_gap_lines": chat_gap_lines,
    }


# ---------------------------------------------------------------------------
# Output parsers (pure / offline-testable)
# ---------------------------------------------------------------------------


def _try_parse_json_object(text: str) -> Optional[dict[str, Any]]:
    try:
        obj = json.loads(text)
    except Exception:
        return None
    return obj if isinstance(obj, dict) else None


def parse_diff_bot_output(
    stdout: str,
    expected_scenarios: tuple[str, ...],
) -> dict[str, Any]:
    rows: dict[str, dict[str, Any]] = {}
    order: list[str] = []
    last_name: Optional[str] = None
    summary_identical: Optional[int] = None
    summary_total: Optional[int] = None
    decode_summary: Optional[dict[str, Any]] = None
    unknown_scenarios: list[str] = []
    for raw_line in stdout.splitlines():
        m_row = _DIFF_ROW_RE.match(raw_line)
        if m_row is not None:
            status, name, detail = m_row.group(1), m_row.group(2), (m_row.group(3) or "").strip()
            row: dict[str, Any] = {"status": status, "detail": detail}
            if status == "FAIL" and detail.lower().startswith("oracle:"):
                row["invalid_reference"] = True
            rows[name] = row
            order.append(name)
            last_name = name
            continue
        m_data = _DIFF_DATA_RE.match(raw_line)
        if m_data is not None and last_name is not None:
            side = m_data.group(1).lower()
            parsed = _try_parse_json_object(m_data.group(2))
            rows[last_name][side] = parsed if parsed is not None else m_data.group(2)
            continue
        m_sum = _DIFF_SUMMARY_RE.match(raw_line.strip())
        if m_sum is not None:
            summary_identical = int(m_sum.group(1))
            summary_total = int(m_sum.group(2))
            continue
        m_dec = _DIFF_DECODE_RE.match(raw_line.strip())
        if m_dec is not None:
            decode_summary = _try_parse_json_object(m_dec.group(1))
            continue
        if raw_line.strip().startswith("unknown scenario "):
            unknown_scenarios.append(raw_line.strip())
    missing = [s for s in expected_scenarios if s not in rows]
    extra = [s for s in order if s not in expected_scenarios]
    invalid_ref = [n for n, r in rows.items() if r.get("invalid_reference")]
    decode_count = int(decode_summary.get("count", 0)) if decode_summary else 0
    return {
        "scenarios": rows,
        "missing_scenarios": missing,
        "extra_scenarios": extra,
        "unknown_scenarios": unknown_scenarios,
        "summary_identical": summary_identical,
        "summary_total": summary_total,
        "expected_total": len(expected_scenarios),
        "decode_summary": decode_summary,
        "decode_error_count": decode_count,
        "invalid_reference_scenarios": invalid_ref,
    }


def parse_kb_diff_output(stdout: str) -> Optional[dict[str, Any]]:
    match = re.search(r"(?m)^\{", stdout)
    if match is None:
        return None
    try:
        obj, _ = json.JSONDecoder().raw_decode(stdout, match.start())
    except Exception:
        return None
    return obj if isinstance(obj, dict) else None


def parse_clicksync_output(stdout: str) -> dict[str, Any]:
    snapshots: dict[str, dict[str, Any]] = {}
    parse_errors: list[str] = []
    done = False
    for line in stdout.splitlines():
        s = line.strip()
        if s == "DONE clicksync":
            done = True
            continue
        m = _CLICKSYNC_ROW_RE.match(s)
        if m is not None and m.group(1) in CLICKSYNC_LABELS:
            parsed = _try_parse_json_object(m.group(2))
            if parsed is None:
                parse_errors.append(f"bad JSON for {m.group(1)}")
            else:
                snapshots[m.group(1)] = parsed
    missing = [lbl for lbl in CLICKSYNC_LABELS if lbl not in snapshots]
    return {
        "done": done,
        "snapshots": snapshots,
        "missing_labels": missing,
        "parse_errors": parse_errors,
    }


def parse_metadata_sweep_stdout(stdout: str) -> dict[str, Optional[int]]:
    summoned: Optional[int] = None
    decode_errors: Optional[int] = None
    for line in stdout.splitlines():
        m = _META_SUMMARY_RE.match(line.strip())
        if m is not None:
            summoned = int(m.group(1))
            decode_errors = int(m.group(2))
    return {"summoned": summoned, "decode_errors": decode_errors}


def parse_playtest_output(stdout: str) -> dict[str, Any]:
    checks: dict[str, dict[str, Any]] = {}
    client_decode_fail_line: Optional[str] = None
    kicks: Optional[int] = None
    kick_lines: list[str] = []
    final_status: Optional[str] = None
    final_detail: str = ""
    for line in stdout.splitlines():
        s = line.strip()
        if s.startswith("KICKED "):
            kick_lines.append(s)
            continue
        m_row = _PLAYTEST_ROW_RE.match(s)
        if m_row is not None:
            status, name, detail = m_row.group(1), m_row.group(2), m_row.group(3).strip()
            entry: dict[str, Any] = {"ok": status == "PASS", "status": status, "detail": detail}
            if name == "brand":
                mb = _BRAND_VAL_RE.search(detail)
                if mb is not None:
                    raw_val = mb.group(1)
                    try:
                        entry["brand_value"] = json.loads(raw_val)
                    except Exception:
                        entry["brand_value"] = raw_val
            checks[name] = entry
            continue
        m_dec = _PLAYTEST_DECODE_RE.match(s)
        if m_dec is not None:
            client_decode_fail_line = s
            continue
        m_k = _PLAYTEST_KICKS_RE.match(s)
        if m_k is not None:
            kicks = int(m_k.group(1))
            continue
        m_end = _PLAYTEST_END_RE.match(s)
        if m_end is not None:
            final_status = m_end.group(1)
            final_detail = (m_end.group(2) or "").strip()
    missing = [name for name in PLAYTEST_CHECKS if name not in checks]
    return {
        "checks": checks,
        "missing_checks": missing,
        "client_decode_fail_line": client_decode_fail_line,
        "kicks": kicks,
        "kick_lines": kick_lines,
        "final_status": final_status,
        "final_detail": final_detail,
    }


# ---------------------------------------------------------------------------
# Substantive parity comparators (pure / offline-testable)
# ---------------------------------------------------------------------------


def _num_close(a: Any, b: Any, tol: float) -> bool:
    if not isinstance(a, (int, float)) or not isinstance(b, (int, float)):
        return False
    if isinstance(a, bool) or isinstance(b, bool):
        return False
    if not (math.isfinite(a) and math.isfinite(b)):
        return False
    return abs(float(a) - float(b)) <= tol


def _parse_trailing_float(raw: Any) -> Optional[float]:
    if isinstance(raw, (int, float)) and not isinstance(raw, bool):
        return float(raw) if math.isfinite(raw) else None
    if not isinstance(raw, str):
        return None
    m = _ABSORB_NUM_RE.search(raw.strip())
    if m is None:
        return None
    try:
        val = float(m.group(1))
    except ValueError:
        return None
    return val if math.isfinite(val) else None


def _compare_finish_checks(
    vn_data: dict[str, Any],
    xb_data: dict[str, Any],
) -> tuple[bool, list[dict[str, Any]]]:
    vn_map = {c.get("name"): bool(c.get("pass")) for c in vn_data.get("checks", [])}
    xb_map = {c.get("name"): bool(c.get("pass")) for c in xb_data.get("checks", [])}
    diffs: list[dict[str, Any]] = []
    for name in sorted(set(vn_map) | set(xb_map)):
        if vn_map.get(name) != xb_map.get(name):
            diffs.append(
                {
                    "check": name,
                    "vanilla": vn_map.get(name),
                    "xbeichen": xb_map.get(name),
                }
            )
    return len(diffs) == 0, diffs


def _compare_metric_table(
    vn_metrics: dict[str, Any],
    xb_metrics: dict[str, Any],
    strict_exact: tuple[str, ...],
    strict_tol: tuple[tuple[str, float], ...],
    informational: tuple[str, ...],
) -> tuple[bool, list[dict[str, Any]], dict[str, Any]]:
    mismatches: list[dict[str, Any]] = []
    info: dict[str, Any] = {}
    for key in strict_exact:
        va = vn_metrics.get(key)
        xb = xb_metrics.get(key)
        if va != xb:
            mismatches.append({"metric": key, "vanilla": va, "xbeichen": xb})
    for key, tol in strict_tol:
        va = vn_metrics.get(key)
        xb = xb_metrics.get(key)
        if not _num_close(va, xb, tol):
            mismatches.append(
                {"metric": key, "vanilla": va, "xbeichen": xb, "tolerance": tol}
            )
    for key in informational:
        info[key] = {"vanilla": vn_metrics.get(key), "xbeichen": xb_metrics.get(key)}
    return len(mismatches) == 0, mismatches, info


def compare_combat(vn_data: dict[str, Any], xb_data: dict[str, Any]) -> dict[str, Any]:
    chk_ok, chk_diffs = _compare_finish_checks(vn_data, xb_data)
    met_ok, met_diffs, info = _compare_metric_table(
        vn_data.get("metrics") or {},
        xb_data.get("metrics") or {},
        strict_exact=("shield_disabled", "victim_blocking_flags", "axe_shield_flags"),
        strict_tol=(
            ("full_damage", 0.05),
            ("crit_damage", 0.05),
            ("armored_damage", 0.05),
            ("shielded_damage", 0.05),
            ("knockback_y", 0.005),
            ("arrow_knockback_y", 0.005),
        ),
        informational=(
            "plain_hits",
            "crit_hits",
            "spam_damage",
            "knockback_impulse",
            "knockback_bps",
            "knockback_z",
            "arrow_knockback_impulse",
            "arrow_knockback_z",
            "axe_vs_shield_damage",
        ),
    )
    return {
        "match": chk_ok and met_ok,
        "check_diffs": chk_diffs,
        "metric_mismatches": met_diffs,
        "informational_metrics": info,
    }


def compare_consumables(
    vn_data: dict[str, Any], xb_data: dict[str, Any]
) -> dict[str, Any]:
    chk_ok, chk_diffs = _compare_finish_checks(vn_data, xb_data)
    vn_m = vn_data.get("metrics") or {}
    xb_m = xb_data.get("metrics") or {}
    mismatches: list[dict[str, Any]] = []
    vn_abs = _parse_trailing_float(vn_m.get("absorption_after_gap"))
    xb_abs = _parse_trailing_float(xb_m.get("absorption_after_gap"))
    if vn_abs is None or xb_abs is None or not _num_close(vn_abs, xb_abs, 0.01):
        mismatches.append(
            {
                "metric": "absorption_after_gap",
                "vanilla": vn_m.get("absorption_after_gap"),
                "xbeichen": xb_m.get("absorption_after_gap"),
                "tolerance": 0.01,
            }
        )
    info = {
        k: {"vanilla": vn_m.get(k), "xbeichen": xb_m.get(k)}
        for k in (
            "pre_food",
            "pre_health",
            "health_after_gap",
            "beef_food_gain",
            "apple_effects_never_applied",
        )
    }
    return {
        "match": chk_ok and len(mismatches) == 0,
        "check_diffs": chk_diffs,
        "metric_mismatches": mismatches,
        "informational_metrics": info,
    }


def compare_portal_diff(
    vn_data: dict[str, Any], xb_data: dict[str, Any]
) -> dict[str, Any]:
    chk_ok, chk_diffs = _compare_finish_checks(vn_data, xb_data)
    met_ok, met_diffs, info = _compare_metric_table(
        vn_data.get("metrics") or {},
        xb_data.get("metrics") or {},
        strict_exact=(
            "client_dim_at_nether",
            "client_dim_at_return",
            "client_dim_at_end",
            "return_within_3_of_portal",
            "end_platform_floor",
            "end_platform_above",
            "created_portal_count",
        ),
        strict_tol=(
            ("arrival_end_x", 0.1),
            ("arrival_end_y", 0.5),
            ("arrival_end_z", 0.1),
        ),
        informational=(
            "arrival_nether_x",
            "arrival_nether_y",
            "arrival_nether_z",
            "return_overworld_x",
            "return_overworld_y",
            "return_overworld_z",
            "created_portal_corner",
            "nether_forceload",
            "end_forceload",
        ),
    )
    return {
        "match": chk_ok and met_ok,
        "check_diffs": chk_diffs,
        "metric_mismatches": met_diffs,
        "informational_metrics": info,
    }


def compare_survival_run(
    vn_data: dict[str, Any], xb_data: dict[str, Any]
) -> dict[str, Any]:
    chk_ok, chk_diffs = _compare_finish_checks(vn_data, xb_data)
    vn_steps = {
        s.get("label"): s for s in ((vn_data.get("metrics") or {}).get("steps") or [])
    }
    xb_steps = {
        s.get("label"): s for s in ((xb_data.get("metrics") or {}).get("steps") or [])
    }
    step_diffs: list[dict[str, Any]] = []
    for label in sorted(set(vn_steps) | set(xb_steps)):
        vs = vn_steps.get(label)
        xs = xb_steps.get(label)
        if not vs or not xs or bool(vs.get("ok")) != bool(xs.get("ok")):
            step_diffs.append({"step": label, "vanilla": vs, "xbeichen": xs})
    return {
        "match": chk_ok and len(step_diffs) == 0 and len(vn_steps) == 12 and len(xb_steps) == 12,
        "vanilla_step_count": len(vn_steps),
        "xbeichen_step_count": len(xb_steps),
        "check_diffs": chk_diffs,
        "step_diffs": step_diffs,
    }


def compare_kb_diff(
    vn_data: dict[str, Any], xb_data: dict[str, Any]
) -> dict[str, Any]:
    vn_by_kind = {
        row.get("kind"): row for row in (vn_data.get("out") or []) if isinstance(row, dict)
    }
    xb_by_kind = {
        row.get("kind"): row for row in (xb_data.get("out") or []) if isinstance(row, dict)
    }
    mismatches: list[dict[str, Any]] = []
    details: dict[str, Any] = {}
    for kind in ("melee", "arrow"):
        vr = vn_by_kind.get(kind)
        xr = xb_by_kind.get(kind)
        if vr is None or xr is None:
            mismatches.append({"kind": kind, "reason": "missing_kind"})
            continue
        vm = vr.get("motions") or []
        xm = xr.get("motions") or []
        if not vm or not xm:
            mismatches.append(
                {
                    "kind": kind,
                    "reason": "missing_motions",
                    "vanilla_count": len(vm),
                    "xbeichen_count": len(xm),
                }
            )
            continue
        vv = vm[0].get("v")
        xv = xm[0].get("v")
        if (
            not isinstance(vv, list)
            or not isinstance(xv, list)
            or len(vv) != 3
            or len(xv) != 3
        ):
            mismatches.append({"kind": kind, "reason": "invalid_vector", "vanilla": vv, "xbeichen": xv})
            continue
        v_speed = math.sqrt(sum(float(c) ** 2 for c in vv))
        x_speed = math.sqrt(sum(float(c) ** 2 for c in xv))
        details[kind] = {
            "vanilla_v": vv,
            "xbeichen_v": xv,
            "vanilla_speed": round(v_speed, 5),
            "xbeichen_speed": round(x_speed, 5),
            "vanilla_moved": vr.get("victim_moved"),
            "xbeichen_moved": xr.get("victim_moved"),
            "vanilla_health": vr.get("health"),
            "xbeichen_health": xr.get("health"),
        }
        if kind == "melee":
            for axis, idx in (("x", 0), ("y", 1), ("z", 2)):
                if not _num_close(vv[idx], xv[idx], 1e-3):
                    mismatches.append(
                        {
                            "kind": kind,
                            "axis": axis,
                            "vanilla": vv[idx],
                            "xbeichen": xv[idx],
                            "tolerance": 1e-3,
                        }
                    )
        else:
            # Arrow shots have random x spread (Projectile random.triangle); compare y, z and speed.
            if not _num_close(vv[1], xv[1], 1e-3):
                mismatches.append(
                    {
                        "kind": kind,
                        "axis": "y",
                        "vanilla": vv[1],
                        "xbeichen": xv[1],
                        "tolerance": 1e-3,
                    }
                )
            if not _num_close(vv[2], xv[2], 0.02):
                mismatches.append(
                    {
                        "kind": kind,
                        "axis": "z",
                        "vanilla": vv[2],
                        "xbeichen": xv[2],
                        "tolerance": 0.02,
                    }
                )
            if not _num_close(v_speed, x_speed, 0.02):
                mismatches.append(
                    {
                        "kind": kind,
                        "metric": "speed",
                        "vanilla": round(v_speed, 5),
                        "xbeichen": round(x_speed, 5),
                        "tolerance": 0.02,
                    }
                )
        if not _num_close(vr.get("health"), xr.get("health"), 0.05):
            mismatches.append(
                {
                    "kind": kind,
                    "metric": "health",
                    "vanilla": vr.get("health"),
                    "xbeichen": xr.get("health"),
                    "tolerance": 0.05,
                }
            )
    return {"match": len(mismatches) == 0, "mismatches": mismatches, "details": details}


def clicksync_offhand_issues(
    label: str, snapshots: dict[str, dict[str, Any]]
) -> list[str]:
    issues: list[str] = []
    swap_on = snapshots.get("after-swap-offhand")
    swap_back = snapshots.get("after-swap-back")
    if isinstance(swap_on, dict):
        slot45 = swap_on.get("45")
        if not (isinstance(slot45, str) and slot45.startswith("shieldx")):
            issues.append(
                f"{label} clicksync after-swap-offhand slot 45={slot45!r} (expected shieldx*)"
            )
    if isinstance(swap_back, dict) and "45" in swap_back:
        issues.append(
            f"{label} clicksync after-swap-back slot 45 not cleared: {swap_back.get('45')!r}"
        )
    return issues


def clicksync_armor_issues(
    label: str, snapshots: dict[str, dict[str, Any]]
) -> list[str]:
    issues: list[str] = []
    for snap_name in CLICKSYNC_ARMOR_LABELS:
        snap = snapshots.get(snap_name)
        if not isinstance(snap, dict):
            continue
        for slot_key, expected in CLICKSYNC_ARMOR_EXPECTED.items():
            actual = snap.get(slot_key)
            if actual != expected:
                issues.append(
                    f"{label} clicksync {snap_name} slot {slot_key}={actual!r} "
                    f"(expected {expected!r})"
                )
    return issues


def compare_clicksync(
    vn_snaps: dict[str, dict[str, Any]],
    xb_snaps: dict[str, dict[str, Any]],
) -> dict[str, Any]:
    diffs: list[dict[str, Any]] = []
    for label in CLICKSYNC_LABELS:
        vs = vn_snaps.get(label)
        xs = xb_snaps.get(label)
        if vs != xs:
            v_keys = set(vs.keys()) if isinstance(vs, dict) else set()
            x_keys = set(xs.keys()) if isinstance(xs, dict) else set()
            diffs.append(
                {
                    "label": label,
                    "only_vanilla": (
                        {k: vs[k] for k in sorted(v_keys - x_keys)}
                        if isinstance(vs, dict)
                        else vs
                    ),
                    "only_xbeichen": (
                        {k: xs[k] for k in sorted(x_keys - v_keys)}
                        if isinstance(xs, dict)
                        else xs
                    ),
                    "changed": (
                        {
                            k: {"vanilla": vs[k], "xbeichen": xs[k]}
                            for k in sorted(v_keys & x_keys)
                            if vs[k] != xs[k]
                        }
                        if isinstance(vs, dict) and isinstance(xs, dict)
                        else None
                    ),
                }
            )
    vn_swap_issues = clicksync_offhand_issues("vanilla", vn_snaps)
    xb_swap_issues = clicksync_offhand_issues("xbeichen", xb_snaps)
    vn_armor_issues = clicksync_armor_issues("vanilla", vn_snaps)
    xb_armor_issues = clicksync_armor_issues("xbeichen", xb_snaps)
    swap_ok = not vn_swap_issues and not xb_swap_issues
    armor_ok = not vn_armor_issues and not xb_armor_issues
    return {
        "match": len(diffs) == 0 and swap_ok and armor_ok,
        "offhand_swap_ok": swap_ok,
        "vanilla_offhand_issues": vn_swap_issues,
        "xbeichen_offhand_issues": xb_swap_issues,
        "armor_equip_ok": armor_ok,
        "vanilla_armor_issues": vn_armor_issues,
        "xbeichen_armor_issues": xb_armor_issues,
        "diffs": diffs,
    }


def compare_metadata_sweep(
    vn_data: dict[str, Any],
    xb_data: dict[str, Any],
) -> dict[str, Any]:
    vn_types = sorted({r.get("t") for r in (vn_data.get("types") or []) if r.get("t")})
    xb_types = sorted({r.get("t") for r in (xb_data.get("types") or []) if r.get("t")})
    vn_summon_errs = [r for r in (vn_data.get("types") or []) if r.get("summon") != "ok"]
    xb_summon_errs = [r for r in (xb_data.get("types") or []) if r.get("summon") != "ok"]
    vn_dec = vn_data.get("decodeErrors") or []
    xb_dec = xb_data.get("decodeErrors") or []
    match = (
        vn_types == xb_types
        and len(vn_types) > 0
        and len(vn_summon_errs) == 0
        and len(xb_summon_errs) == 0
        and len(vn_dec) == 0
        and len(xb_dec) == 0
    )
    return {
        "match": match,
        "vanilla_type_count": len(vn_types),
        "xbeichen_type_count": len(xb_types),
        "vanilla_summon_errors": vn_summon_errs,
        "xbeichen_summon_errors": xb_summon_errs,
        "vanilla_decode_error_count": len(vn_dec),
        "xbeichen_decode_error_count": len(xb_dec),
    }


def validate_soak_report(data: Any) -> list[str]:
    issues: list[str] = []
    if not isinstance(data, dict):
        return ["soak report missing or not a JSON object"]
    if data.get("schema") != 1:
        issues.append(f"unexpected soak schema={data.get('schema')!r}")
    if data.get("completed") is not True:
        issues.append(f"soak completed={data.get('completed')!r}")
    if data.get("verdict") != "PASS":
        issues.append(f"soak verdict={data.get('verdict')!r}")
    if data.get("fatal") is not None:
        issues.append(f"soak fatal={data.get('fatal')!r}")
    cycles = data.get("cycles_completed")
    if not isinstance(cycles, int) or isinstance(cycles, bool) or cycles < 1:
        issues.append(f"soak cycles_completed={cycles!r} (expected >= 1)")
    if data.get("failure_total", 1) != 0:
        issues.append(f"soak failure_total={data.get('failure_total')!r}")
    if data.get("disconnect_total", 1) != 0:
        issues.append(f"soak disconnect_total={data.get('disconnect_total')!r}")
    cases = data.get("cases")
    if not isinstance(cases, dict) or not cases:
        issues.append("soak cases missing or empty")
    else:
        for cname, st in sorted(cases.items()):
            if not isinstance(st, dict) or st.get("fail", 1) != 0:
                issues.append(f"soak case {cname} failed: {st!r}")
    final_checks = data.get("final_checks")
    if not isinstance(final_checks, list) or not final_checks:
        issues.append("soak final_checks missing or empty")
    else:
        for rec in final_checks:
            if not isinstance(rec, dict) or rec.get("ok") is not True:
                issues.append(f"soak final_check failed: {rec!r}")
    return issues


def compare_soak(vn_data: dict[str, Any], xb_data: dict[str, Any]) -> dict[str, Any]:
    vn_cases = vn_data.get("cases") or {}
    xb_cases = xb_data.get("cases") or {}
    case_names = sorted(set(vn_cases.keys()) | set(xb_cases.keys()))
    case_diffs: list[dict[str, Any]] = []
    for cname in case_names:
        vc = vn_cases.get(cname)
        xc = xb_cases.get(cname)
        if vc is None or xc is None:
            case_diffs.append({"case": cname, "vanilla": vc, "xbeichen": xc})
        elif (vc.get("fail", 0) != 0) != (xc.get("fail", 0) != 0) or (
            xc.get("fail", 0) != 0
        ):
            case_diffs.append({"case": cname, "vanilla": vc, "xbeichen": xc})
    return {
        "match": len(case_diffs) == 0 and set(vn_cases.keys()) == set(xb_cases.keys()),
        "vanilla_cycles": vn_data.get("cycles_completed"),
        "xbeichen_cycles": xb_data.get("cycles_completed"),
        "vanilla_cases": vn_cases,
        "xbeichen_cases": xb_cases,
        "case_diffs": case_diffs,
        "vanilla_metrics": vn_data.get("metrics"),
        "xbeichen_metrics": xb_data.get("metrics"),
    }


# ---------------------------------------------------------------------------
# Bot runners
# ---------------------------------------------------------------------------


def _record_engine_run(
    log_dir: Optional[str],
    bot_name: str,
    tag: str,
    run_info: dict[str, Any],
    bundle: EngineBundle,
    health_issues: list[str],
    *,
    transport: str,
    parsed: Any = None,
    result_json: Any = None,
) -> dict[str, Any]:
    logs = bundle.snapshot_logs()
    warnings = extract_harness_warnings(run_info["stdout"], run_info["stderr"])
    save_raw_artifact(log_dir, bot_name, f"{tag}.stdout.log", run_info["stdout"])
    save_raw_artifact(log_dir, bot_name, f"{tag}.stderr.log", run_info["stderr"])
    save_raw_artifact(log_dir, bot_name, f"{tag}.server.stdout.log", logs["server_stdout"])
    save_raw_artifact(log_dir, bot_name, f"{tag}.server.stderr.log", logs["server_stderr"])
    if "proxy_log" in logs:
        save_raw_artifact(log_dir, bot_name, f"{tag}.proxy.log", logs["proxy_log"])
    if result_json is not None:
        save_raw_artifact(
            log_dir,
            bot_name,
            f"{tag}.result.json",
            json.dumps(result_json, indent=2),
        )
    return {
        "rc": run_info["rc"],
        "timed_out": run_info["timed_out"],
        "elapsed_s": run_info["elapsed_s"],
        "cmd": run_info["cmd_display"],
        "transport": transport,
        "backend_port": bundle.endpoint.port,
        "rcon_port": bundle.endpoint.rcon_port,
        "proxy_port": bundle.proxy.port if bundle.proxy is not None else None,
        "health_issues": health_issues,
        "harness_warnings": warnings,
        "parsed": parsed,
        "result_json": result_json,
        "stdout": cap_text(run_info["stdout"]),
        "stderr": cap_text(run_info["stderr"]),
        "server_logs": logs,
    }


def run_diff_bot(
    bot_name: str,
    *,
    args: argparse.Namespace,
    staged: StagedSuite,
    node_bin: str,
    java_bin: str,
    node_modules: str,
    proxy_bin: str,
    proxy_data_dir: str,
    run_scratch: str,
    port_cursor: Optional[list[int]],
) -> dict[str, Any]:
    started = time.monotonic()
    rec: dict[str, Any] = {
        "bot": bot_name,
        "mode": "two_endpoint_diff",
        "status": "error",
        "ok": False,
        "invalid_reference": False,
        "reasons": [],
    }
    vn_bundle: Optional[EngineBundle] = None
    xb_bundle: Optional[EngineBundle] = None
    try:
        vn_bundle = launch_engine_bundle(
            label="vanilla",
            args=args,
            java_bin=java_bin,
            proxy_bin=proxy_bin,
            proxy_data_dir=proxy_data_dir,
            need_proxy=True,
            run_scratch=run_scratch,
            port_cursor=port_cursor,
        )
        xb_bundle = launch_engine_bundle(
            label="xbeichen",
            args=args,
            java_bin=java_bin,
            proxy_bin=proxy_bin,
            proxy_data_dir=proxy_data_dir,
            need_proxy=True,
            run_scratch=run_scratch,
            port_cursor=port_cursor,
        )
        clear_dir_files(staged.results_dir)
        oracle_spec = (
            f"127.0.0.1:{vn_bundle.client_port}:{vn_bundle.endpoint.rcon_port}:"
            f"{lsx.DEFAULT_RCON_PASSWORD}"
        )
        ours_spec = (
            f"127.0.0.1:{xb_bundle.client_port}:{xb_bundle.endpoint.rcon_port}:"
            f"{lsx.DEFAULT_RCON_PASSWORD}"
        )
        bot_user = unique_bot_name(
            {
                "crafting_diff": "Cr",
                "menus_diff": "Mn",
                "anvil_diff": "Av",
                "furnace_diff": "Fn",
                "brewing_diff": "Br",
            }[bot_name],
            short_token(),
        )
        cmd = [
            node_bin,
            os.path.join(staged.bots_dir, f"{bot_name}.js"),
            "--oracle",
            oracle_spec,
            "--ours",
            ours_spec,
            "--name",
            bot_user,
        ]
        env = clean_bot_env(
            node_modules=node_modules,
            run_scratch=run_scratch,
            oracle_spec=oracle_spec,
        )
        run_info = run_node_command(
            cmd,
            cwd=staged.bots_dir,
            env=env,
            timeout_s=BOT_TIMEOUTS_S[bot_name],
        )
        health_vn = vn_bundle.check_health()
        health_xb = xb_bundle.check_health()
        parsed = parse_diff_bot_output(run_info["stdout"], DIFF_SCENARIOS[bot_name])
        warnings = extract_harness_warnings(run_info["stdout"], run_info["stderr"])
        vn_logs = vn_bundle.snapshot_logs()
        xb_logs = xb_bundle.snapshot_logs()
        save_raw_artifact(args.log_dir, bot_name, "stdout.log", run_info["stdout"])
        save_raw_artifact(args.log_dir, bot_name, "stderr.log", run_info["stderr"])
        save_raw_artifact(args.log_dir, bot_name, "vanilla.server.stdout.log", vn_logs["server_stdout"])
        save_raw_artifact(args.log_dir, bot_name, "vanilla.server.stderr.log", vn_logs["server_stderr"])
        save_raw_artifact(args.log_dir, bot_name, "xbeichen.server.stdout.log", xb_logs["server_stdout"])
        save_raw_artifact(args.log_dir, bot_name, "xbeichen.server.stderr.log", xb_logs["server_stderr"])
        if "proxy_log" in vn_logs:
            save_raw_artifact(args.log_dir, bot_name, "vanilla.proxy.log", vn_logs["proxy_log"])
        if "proxy_log" in xb_logs:
            save_raw_artifact(args.log_dir, bot_name, "xbeichen.proxy.log", xb_logs["proxy_log"])

        rec.update(
            {
                "rc": run_info["rc"],
                "timed_out": run_info["timed_out"],
                "cmd": run_info["cmd_display"],
                "transport": _TRANSPORT_MINEFLAYER,
                "transport_shim": "tick_end_compat_both",
                "bot_user": bot_user,
                "vanilla_backend_port": vn_bundle.endpoint.port,
                "vanilla_rcon_port": vn_bundle.endpoint.rcon_port,
                "vanilla_proxy_port": vn_bundle.client_port,
                "xbeichen_backend_port": xb_bundle.endpoint.port,
                "xbeichen_rcon_port": xb_bundle.endpoint.rcon_port,
                "xbeichen_proxy_port": xb_bundle.client_port,
                "health_issues": health_vn + health_xb,
                "harness_warnings": warnings,
                "parsed": parsed,
                "stdout": cap_text(run_info["stdout"]),
                "stderr": cap_text(run_info["stderr"]),
                "vanilla_logs": vn_logs,
                "xbeichen_logs": xb_logs,
            }
        )

        reasons: list[str] = []
        if run_info["timed_out"]:
            reasons.append("timed out")
        if run_info["rc"] != 0:
            reasons.append(f"exit rc={run_info['rc']}")
        if health_vn or health_xb:
            reasons.extend(health_vn + health_xb)
        if parsed["missing_scenarios"]:
            reasons.append(f"missing scenarios: {parsed['missing_scenarios']}")
        if parsed["unknown_scenarios"]:
            reasons.append(f"unknown scenarios: {parsed['unknown_scenarios']}")
        if parsed["summary_identical"] != parsed["expected_total"] or (
            parsed["summary_total"] != parsed["expected_total"]
        ):
            reasons.append(
                f"summary {parsed['summary_identical']}/{parsed['summary_total']} "
                f"(expected {parsed['expected_total']}/{parsed['expected_total']})"
            )
        if parsed["decode_error_count"] > 0 or warnings["decode_error_lines"]:
            reasons.append(
                f"decode errors: count={parsed['decode_error_count']} "
                f"lines={len(warnings['decode_error_lines'])}"
            )
        if warnings["chunk_range_lines"]:
            reasons.append(f"chunk range violations: {len(warnings['chunk_range_lines'])}")
        if warnings["chat_gap_lines"]:
            reasons.append(f"chat index gaps: {len(warnings['chat_gap_lines'])}")
        if parsed["invalid_reference_scenarios"]:
            rec["invalid_reference"] = True
            reasons.append(
                f"invalid vanilla reference in: {parsed['invalid_reference_scenarios']}"
            )
        non_ok = [
            f"{n}:{r['status']}"
            for n, r in parsed["scenarios"].items()
            if r["status"] != "OK"
        ]
        if non_ok:
            reasons.append(f"non-OK scenarios: {', '.join(non_ok)}")

        rec["reasons"] = reasons
        if rec["invalid_reference"] or health_vn:
            rec["status"] = "invalid_reference"
        elif not reasons:
            rec["status"] = "pass"
            rec["ok"] = True
        elif any(r["status"] == "DIFF" for r in parsed["scenarios"].values()) and not (
            run_info["timed_out"] or health_xb
        ):
            rec["status"] = "diff"
        else:
            rec["status"] = "fail"
    except Exception as exc:
        rec["status"] = "error"
        rec["reasons"] = [f"{type(exc).__name__}: {exc}"]
    finally:
        if xb_bundle is not None:
            xb_bundle.close()
        if vn_bundle is not None:
            vn_bundle.close()
        rec["elapsed_s"] = round(time.monotonic() - started, 3)
    return rec


def _validate_finish_json(
    label: str,
    run_info: dict[str, Any],
    result_path: str,
    health_issues: list[str],
    warnings: dict[str, list[str]],
) -> tuple[Optional[dict[str, Any]], list[str]]:
    issues: list[str] = list(health_issues)
    if run_info["timed_out"]:
        issues.append(f"{label} timed out")
    if run_info["rc"] != 0:
        issues.append(f"{label} exit rc={run_info['rc']}")
    data: Optional[dict[str, Any]] = None
    if not os.path.isfile(result_path):
        issues.append(f"{label} missing result JSON: {result_path}")
    else:
        try:
            with open(result_path, "r", encoding="utf-8") as fh:
                loaded = json.load(fh)
            if not isinstance(loaded, dict):
                issues.append(f"{label} result JSON is not an object")
            else:
                data = loaded
        except Exception as exc:
            issues.append(f"{label} bad result JSON: {exc}")
    if data is not None:
        if data.get("pass") is not True:
            failed = [
                c.get("name") for c in (data.get("checks") or []) if not c.get("pass")
            ]
            issues.append(f"{label} H.finish pass={data.get('pass')!r} failed={failed}")
        if data.get("decodeErrors"):
            issues.append(f"{label} decodeErrors={len(data['decodeErrors'])}")
        if data.get("chunkViolations"):
            issues.append(f"{label} chunkViolations={len(data['chunkViolations'])}")
        if data.get("chatGaps"):
            issues.append(f"{label} chatGaps={len(data['chatGaps'])}")
    if warnings["decode_error_lines"]:
        issues.append(
            f"{label} DECODE-ERROR lines={len(warnings['decode_error_lines'])}"
        )
    if warnings["chunk_range_lines"]:
        issues.append(
            f"{label} CHUNK-RANGE lines={len(warnings['chunk_range_lines'])}"
        )
    if warnings["chat_gap_lines"]:
        issues.append(f"{label} CHAT-GAP lines={len(warnings['chat_gap_lines'])}")
    return data, issues


def run_dual_single_bot(
    bot_name: str,
    *,
    args: argparse.Namespace,
    node_bin: str,
    java_bin: str,
    node_modules: str,
    proxy_bin: str,
    proxy_data_dir: str,
    run_scratch: str,
    port_cursor: Optional[list[int]],
) -> dict[str, Any]:
    started = time.monotonic()
    rec: dict[str, Any] = {
        "bot": bot_name,
        "mode": "dual_single_endpoint",
        "transport": _TRANSPORT_MINEFLAYER,
        "transport_shim": "tick_end_compat_both",
        "status": "error",
        "ok": False,
        "invalid_reference": False,
        "reasons": [],
        "engines": {},
        "comparison": None,
    }
    if bot_name == "playtest_checklist":
        rec["verdict_policy"] = (
            "playtest_checklist.js checks literal brand === 'beichenmc', which fails "
            "on Vanilla by design (and on non-'beichenmc' servers). Raw check verdicts "
            "and raw exit codes are preserved verbatim on both engines. Brand-only "
            "failures are separated from gameplay/reference errors: Vanilla is a valid "
            "reference when firstjoin, relog, and sleep PASS with 0 kicks and 0 decode "
            "errors; if both engines pass all non-brand checks and only brand fails, "
            "status is 'brand_mismatch' (exit 1) rather than 'fail'/'invalid_reference'."
        )
    token = short_token()

    def _run_one(label: str) -> dict[str, Any]:
        eng_scratch = os.path.join(run_scratch, f"stage_{bot_name}_{label}_{short_token()}")
        staged = stage_beichen_tools(
            args.beichen_root,
            node_modules,
            [bot_name],
            args.soak_transport,
            eng_scratch,
        )
        bundle: Optional[EngineBundle] = None
        brand_fail = False
        try:
            bundle = launch_engine_bundle(
                label=label,
                args=args,
                java_bin=java_bin,
                proxy_bin=proxy_bin,
                proxy_data_dir=proxy_data_dir,
                need_proxy=True,
                run_scratch=eng_scratch,
                port_cursor=port_cursor,
            )
            clear_dir_files(staged.results_dir)
            cmd = [
                node_bin,
                os.path.join(staged.bots_dir, f"{bot_name}.js"),
                "127.0.0.1",
                str(bundle.client_port),
                str(bundle.endpoint.rcon_port),
                lsx.DEFAULT_RCON_PASSWORD,
            ]
            if bot_name == "clicksync":
                cmd.append(unique_bot_name("Cs", token))
            env = clean_bot_env(
                node_modules=node_modules,
                run_scratch=eng_scratch,
            )
            run_info = run_node_command(
                cmd,
                cwd=staged.bots_dir,
                env=env,
                timeout_s=BOT_TIMEOUTS_S[bot_name],
            )
            health = bundle.check_health()
            warnings = extract_harness_warnings(
                run_info["stdout"], run_info["stderr"]
            )
            issues: list[str] = []
            parsed: Any = None
            result_json: Any = None

            if bot_name in FINISH_BOTS:
                stem = FINISH_SCENARIO_FILE[bot_name]
                rpath = os.path.join(
                    staged.results_dir,
                    f"{stem}-127.0.0.1-{bundle.client_port}.json",
                )
                result_json, issues = _validate_finish_json(
                    label, run_info, rpath, health, warnings
                )
                if bot_name == "survival_run" and result_json is not None:
                    steps = (result_json.get("metrics") or {}).get("steps") or []
                    if len(steps) != 12 or any(not s.get("ok") for s in steps):
                        issues.append(
                            f"{label} survival_run steps incomplete/failed "
                            f"({sum(1 for s in steps if s.get('ok'))}/{len(steps)})"
                        )
                payload = result_json
            elif bot_name == "kb_diff":
                issues.extend(health)
                if run_info["timed_out"]:
                    issues.append(f"{label} timed out")
                if run_info["rc"] != 0:
                    issues.append(f"{label} exit rc={run_info['rc']}")
                if warnings["decode_error_lines"]:
                    issues.append(
                        f"{label} DECODE-ERROR lines={len(warnings['decode_error_lines'])}"
                    )
                parsed = parse_kb_diff_output(run_info["stdout"])
                if parsed is None:
                    issues.append(f"{label} failed to parse kb_diff JSON output")
                else:
                    kinds = {
                        r.get("kind"): r
                        for r in (parsed.get("out") or [])
                        if isinstance(r, dict)
                    }
                    for kind in ("melee", "arrow"):
                        if kind not in kinds:
                            issues.append(f"{label} kb_diff missing {kind}")
                        elif not (kinds[kind].get("motions") or []):
                            issues.append(
                                f"{label} kb_diff empty motions for {kind}"
                            )
                payload = parsed
            elif bot_name == "clicksync":
                issues.extend(health)
                if run_info["timed_out"]:
                    issues.append(f"{label} timed out")
                if run_info["rc"] != 0:
                    issues.append(f"{label} exit rc={run_info['rc']}")
                if warnings["decode_error_lines"]:
                    issues.append(
                        f"{label} DECODE-ERROR lines={len(warnings['decode_error_lines'])}"
                    )
                parsed = parse_clicksync_output(run_info["stdout"])
                if not parsed["done"]:
                    issues.append(f"{label} missing 'DONE clicksync'")
                if parsed["missing_labels"]:
                    issues.append(
                        f"{label} missing labels: {parsed['missing_labels']}"
                    )
                if parsed["parse_errors"]:
                    issues.append(f"{label} parse errors: {parsed['parse_errors']}")
                issues.extend(clicksync_armor_issues(label, parsed["snapshots"]))
                issues.extend(clicksync_offhand_issues(label, parsed["snapshots"]))
                payload = parsed["snapshots"]
            elif bot_name == "metadata_sweep":
                issues.extend(health)
                if run_info["timed_out"]:
                    issues.append(f"{label} timed out")
                if run_info["rc"] != 0:
                    issues.append(f"{label} exit rc={run_info['rc']}")
                if warnings["decode_error_lines"]:
                    issues.append(
                        f"{label} DECODE-ERROR lines={len(warnings['decode_error_lines'])}"
                    )
                parsed = parse_metadata_sweep_stdout(run_info["stdout"])
                rpath = os.path.join(staged.results_dir, "metadata_sweep.json")
                if not os.path.isfile(rpath):
                    issues.append(f"{label} missing metadata_sweep.json")
                else:
                    try:
                        with open(rpath, "r", encoding="utf-8") as fh:
                            loaded = json.load(fh)
                        if isinstance(loaded, dict):
                            result_json = loaded
                        else:
                            issues.append(f"{label} metadata_sweep.json not object")
                    except Exception as exc:
                        issues.append(f"{label} bad metadata_sweep.json: {exc}")
                if result_json is not None:
                    s_errs = [
                        r
                        for r in (result_json.get("types") or [])
                        if r.get("summon") != "ok"
                    ]
                    if not (result_json.get("types") or []):
                        issues.append(f"{label} metadata_sweep types empty")
                    if s_errs:
                        issues.append(
                            f"{label} summon errors: {[r.get('t') for r in s_errs]}"
                        )
                    if result_json.get("decodeErrors"):
                        issues.append(
                            f"{label} decodeErrors={len(result_json['decodeErrors'])}"
                        )
                if parsed["decode_errors"] not in (None, 0):
                    issues.append(
                        f"{label} stdout decodeErrors={parsed['decode_errors']}"
                    )
                payload = result_json
            elif bot_name == "playtest_checklist":
                issues.extend(health)
                if run_info["timed_out"]:
                    issues.append(f"{label} timed out")
                parsed = parse_playtest_output(run_info["stdout"])
                if parsed["missing_checks"]:
                    issues.append(
                        f"{label} missing checks: {parsed['missing_checks']}"
                    )
                if parsed["client_decode_fail_line"] or warnings["decode_error_lines"]:
                    issues.append(f"{label} client decode errors present")
                if parsed["kicks"] is None:
                    issues.append(f"{label} missing kicks=<N> summary line")
                elif parsed["kicks"] != 0:
                    issues.append(f"{label} kicks={parsed['kicks']}")
                for cname in ("firstjoin", "relog", "sleep"):
                    ch = parsed["checks"].get(cname)
                    if ch is not None and not ch.get("ok"):
                        issues.append(f"{label} {cname} FAIL: {ch.get('detail')}")
                bch = parsed["checks"].get("brand")
                brand_failed = bch is not None and not bch.get("ok")
                if label == "xbeichen":
                    if brand_failed:
                        brand_fail = True
                        parsed["xbeichen_brand_contract_fail"] = True
                    elif run_info["rc"] != 0 and not issues:
                        issues.append(
                            f"xbeichen exit rc={run_info['rc']} without brand mismatch"
                        )
                else:
                    if brand_failed:
                        brand_fail = True
                        parsed["vanilla_brand_expected_fail_by_design"] = True
                    elif run_info["rc"] != 0 and not issues:
                        issues.append(
                            f"vanilla exit rc={run_info['rc']} without brand mismatch"
                        )
                payload = parsed
            else:
                raise E2EError(f"unhandled bot: {bot_name}")

            engine_rec = _record_engine_run(
                args.log_dir,
                bot_name,
                label,
                run_info,
                bundle,
                health,
                transport=_TRANSPORT_MINEFLAYER,
                parsed=parsed,
                result_json=result_json,
            )
            engine_rec["issues"] = issues
            return {
                "label": label,
                "engine_rec": engine_rec,
                "issues": issues,
                "payload": payload,
                "brand_fail": brand_fail,
            }
        finally:
            if bundle is not None:
                bundle.close()
            if not args.keep_scratch:
                shutil.rmtree(eng_scratch, ignore_errors=True)

    try:
        outcomes: dict[str, dict[str, Any]] = {}
        if args.parallel_engines:
            with ThreadPoolExecutor(max_workers=2) as pool:
                futs = {pool.submit(_run_one, lbl): lbl for lbl in ("vanilla", "xbeichen")}
                for fut in as_completed(futs):
                    lbl = futs[fut]
                    outcomes[lbl] = fut.result()
        else:
            for lbl in ("vanilla", "xbeichen"):
                outcomes[lbl] = _run_one(lbl)

        for lbl in ("vanilla", "xbeichen"):
            rec["engines"][lbl] = outcomes[lbl]["engine_rec"]
        vn_issues = outcomes["vanilla"]["issues"]
        xb_issues = outcomes["xbeichen"]["issues"]
        vn_payload = outcomes["vanilla"]["payload"]
        xb_payload = outcomes["xbeichen"]["payload"]
        vn_brand_fail = outcomes["vanilla"]["brand_fail"]
        xb_brand_fail = outcomes["xbeichen"]["brand_fail"]

        # Substantive comparison (always run when both payloads exist)
        comparison: Optional[dict[str, Any]] = None
        if vn_payload is not None and xb_payload is not None:
            if bot_name == "combat":
                comparison = compare_combat(vn_payload, xb_payload)
            elif bot_name == "consumables":
                comparison = compare_consumables(vn_payload, xb_payload)
            elif bot_name == "portal_diff":
                comparison = compare_portal_diff(vn_payload, xb_payload)
            elif bot_name == "survival_run":
                comparison = compare_survival_run(vn_payload, xb_payload)
            elif bot_name == "kb_diff":
                comparison = compare_kb_diff(vn_payload, xb_payload)
            elif bot_name == "clicksync":
                comparison = compare_clicksync(vn_payload, xb_payload)
            elif bot_name == "metadata_sweep":
                comparison = compare_metadata_sweep(vn_payload, xb_payload)
            elif bot_name == "playtest_checklist":
                vn_ch = vn_payload["checks"]
                xb_ch = xb_payload["checks"]
                non_brand_ok = (
                    not vn_issues
                    and not xb_payload["missing_checks"]
                    and not xb_payload["client_decode_fail_line"]
                    and xb_payload["kicks"] == 0
                    and all(
                        bool(xb_ch.get(k, {}).get("ok"))
                        for k in ("firstjoin", "relog", "sleep")
                    )
                )
                vn_brand = vn_ch.get("brand", {})
                xb_brand = xb_ch.get("brand", {})
                comparison = {
                    "match": non_brand_ok and bool(xb_brand.get("ok")),
                    "non_brand_parity_ok": non_brand_ok,
                    "vanilla_raw_rc": rec["engines"]["vanilla"]["rc"],
                    "xbeichen_raw_rc": rec["engines"]["xbeichen"]["rc"],
                    "vanilla_brand_raw": vn_brand,
                    "vanilla_brand_fail_by_design": vn_brand_fail,
                    "xbeichen_brand_raw": xb_brand,
                    "xbeichen_brand_fail": xb_brand_fail,
                    "brand_only_mismatch": non_brand_ok and (vn_brand_fail or xb_brand_fail),
                    "checks_raw": {
                        k: {
                            "vanilla": vn_ch.get(k),
                            "xbeichen": xb_ch.get(k),
                        }
                        for k in PLAYTEST_CHECKS
                    },
                }
        rec["comparison"] = comparison

        reasons: list[str] = []
        if vn_issues:
            rec["invalid_reference"] = True
            reasons.extend(vn_issues)
        if xb_issues:
            reasons.extend(xb_issues)
        if bot_name == "playtest_checklist":
            if vn_brand_fail:
                reasons.append(
                    f"vanilla brand raw FAIL (expected by design): "
                    f"{(vn_payload or {}).get('checks', {}).get('brand', {}).get('detail', '')}"
                )
            if xb_brand_fail:
                reasons.append(
                    f"xbeichen brand raw FAIL (brand-only contract): "
                    f"{(xb_payload or {}).get('checks', {}).get('brand', {}).get('detail', '')}"
                )
        elif comparison is not None and not comparison.get("match"):
            reasons.append("substantive comparison mismatch")
        rec["reasons"] = reasons
        if vn_issues:
            rec["status"] = "invalid_reference"
        elif xb_issues:
            rec["status"] = "fail"
        elif bot_name == "playtest_checklist" and xb_brand_fail:
            rec["status"] = "brand_mismatch"
        elif not reasons or (
            bot_name == "playtest_checklist"
            and comparison is not None
            and comparison.get("match")
        ):
            rec["status"] = "pass"
            rec["ok"] = True
        elif comparison is not None and not comparison.get("match"):
            rec["status"] = "diff"
        else:
            rec["status"] = "fail"
    except Exception as exc:
        rec["status"] = "error"
        rec["reasons"] = [f"{type(exc).__name__}: {exc}"]
    finally:
        rec["elapsed_s"] = round(time.monotonic() - started, 3)
    return rec


def run_soak_bot(
    *,
    args: argparse.Namespace,
    node_bin: str,
    java_bin: str,
    node_modules: str,
    proxy_bin: str,
    proxy_data_dir: str,
    run_scratch: str,
    port_cursor: Optional[list[int]],
) -> dict[str, Any]:
    started = time.monotonic()
    need_proxy = args.soak_transport == "proxy-778"
    rec: dict[str, Any] = {
        "bot": "soak",
        "mode": f"dual_soak_{args.soak_transport}",
        "transport": args.soak_transport,
        "transport_shim": None,
        "soak_seconds": args.soak_seconds,
        "soak_bots": args.soak_bots,
        "soak_seed": args.soak_seed,
        "status": "error",
        "ok": False,
        "invalid_reference": False,
        "reasons": [],
        "engines": {},
        "comparison": None,
    }

    def _run_one(label: str) -> dict[str, Any]:
        eng_scratch = os.path.join(run_scratch, f"stage_soak_{label}_{short_token()}")
        staged = stage_beichen_tools(
            args.beichen_root,
            node_modules,
            ["soak"],
            args.soak_transport,
            eng_scratch,
        )
        bundle: Optional[EngineBundle] = None
        try:
            bundle = launch_engine_bundle(
                label=label,
                args=args,
                java_bin=java_bin,
                proxy_bin=proxy_bin,
                proxy_data_dir=proxy_data_dir,
                need_proxy=need_proxy,
                run_scratch=eng_scratch,
                port_cursor=port_cursor,
            )
            out_json = os.path.join(eng_scratch, f"soak_{label}_{short_token()}.json")
            cmd = [
                node_bin,
                os.path.join(staged.smp_dir, "soak.mjs"),
                "--host",
                "127.0.0.1",
                "--port",
                str(bundle.client_port),
                "--rcon-port",
                str(bundle.endpoint.rcon_port),
                "--bots",
                str(args.soak_bots),
                "--seconds",
                str(args.soak_seconds),
                "--seed",
                str(args.soak_seed),
                "--out",
                out_json,
            ]
            env = clean_bot_env(
                node_modules=node_modules if need_proxy else "",
                run_scratch=eng_scratch,
                rcon_password=lsx.DEFAULT_RCON_PASSWORD,
            )
            run_info = run_node_command(
                cmd,
                cwd=staged.smp_dir,
                env=env,
                timeout_s=float(args.soak_seconds) + 240.0,
                graceful_sigterm=True,
            )
            health = bundle.check_health()
            report_data: Optional[dict[str, Any]] = None
            if os.path.isfile(out_json):
                try:
                    with open(out_json, "r", encoding="utf-8") as fh:
                        loaded = json.load(fh)
                    if isinstance(loaded, dict):
                        report_data = loaded
                except Exception as exc:
                    report_data = {"parse_error": str(exc)}
            issues = list(health)
            if run_info["timed_out"]:
                issues.append(f"{label} soak timed out")
            if run_info["rc"] != 0:
                issues.append(f"{label} soak exit rc={run_info['rc']}")
            issues.extend(validate_soak_report(report_data))
            engine_rec = _record_engine_run(
                args.log_dir,
                "soak",
                label,
                run_info,
                bundle,
                health,
                transport=args.soak_transport,
                result_json=report_data,
            )
            engine_rec["issues"] = issues
            return {
                "label": label,
                "engine_rec": engine_rec,
                "issues": issues,
                "report": report_data if isinstance(report_data, dict) else None,
            }
        finally:
            if bundle is not None:
                bundle.close()
            if not args.keep_scratch:
                shutil.rmtree(eng_scratch, ignore_errors=True)

    try:
        outcomes: dict[str, dict[str, Any]] = {}
        if args.parallel_engines:
            with ThreadPoolExecutor(max_workers=2) as pool:
                futs = {pool.submit(_run_one, lbl): lbl for lbl in ("vanilla", "xbeichen")}
                for fut in as_completed(futs):
                    lbl = futs[fut]
                    outcomes[lbl] = fut.result()
        else:
            for lbl in ("vanilla", "xbeichen"):
                outcomes[lbl] = _run_one(lbl)

        for lbl in ("vanilla", "xbeichen"):
            rec["engines"][lbl] = outcomes[lbl]["engine_rec"]
        vn_issues = outcomes["vanilla"]["issues"]
        xb_issues = outcomes["xbeichen"]["issues"]
        vn_report = outcomes["vanilla"]["report"]
        xb_report = outcomes["xbeichen"]["report"]

        comparison: Optional[dict[str, Any]] = None
        if vn_report is not None and xb_report is not None:
            comparison = compare_soak(vn_report, xb_report)
        rec["comparison"] = comparison

        reasons: list[str] = []
        if vn_issues:
            rec["invalid_reference"] = True
            reasons.extend(vn_issues)
        if xb_issues:
            reasons.extend(xb_issues)
        if comparison is not None and not comparison.get("match"):
            reasons.append("soak case comparison mismatch")
        rec["reasons"] = reasons
        if vn_issues:
            rec["status"] = "invalid_reference"
        elif not reasons:
            rec["status"] = "pass"
            rec["ok"] = True
        else:
            rec["status"] = "fail"
    except Exception as exc:
        rec["status"] = "error"
        rec["reasons"] = [f"{type(exc).__name__}: {exc}"]
    finally:
        rec["elapsed_s"] = round(time.monotonic() - started, 3)
    return rec


# ---------------------------------------------------------------------------
# Report writer & offline self-test
# ---------------------------------------------------------------------------


def write_report(path: str, payload: dict[str, Any]) -> None:
    parent = os.path.dirname(os.path.abspath(path))
    if parent:
        os.makedirs(parent, exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(payload, fh, indent=2, default=str)
        fh.write("\n")


def run_self_test() -> None:
    assert parse_only_list("") == list(ALL_BOTS)
    assert parse_only_list("all") == list(ALL_BOTS)
    assert parse_only_list("combat, kb_diff, combat") == ["combat", "kb_diff"]
    assert len(ALL_BOTS) == 14
    try:
        parse_only_list("nope")
        raise E2EError("parse_only_list should reject unknown bot")
    except ValueError:
        pass

    assert redact_secret("node x 127.0.0.1 1 2 secretpw", "secretpw") == (
        "node x 127.0.0.1 1 2 <rcon-password>"
    )
    assert unique_bot_name("Cr", "a1b2c3") == "Cra1b2c3"
    assert _parse_trailing_float("BotEatA has the following entity data: 4.0f") == 4.0
    assert _parse_trailing_float("4f") == 4.0

    # diff parser (exact crafting_diff.js spacing + unindented status rows)
    sample_diff = (
        "  OK  grid2x2\n"
        '   oracle {"inv":"oak_planksx12"}\n'
        '   ours   {"inv":"oak_planksx12"}\n'
        " DIFF table_pickaxe\n"
        '   oracle {"result":"wooden_pickaxex1"}\n'
        '   ours   {"result":null}\n'
        " FAIL table_close: oracle: timeout\n"
        "\n"
        "1/3 scenarios identical\n"
        'client decode errors: {"count":2,"byPacket":{"play.x":2}}\n'
    )
    pd = parse_diff_bot_output(sample_diff, DIFF_SCENARIOS["crafting_diff"])
    assert pd["summary_identical"] == 1 and pd["summary_total"] == 3
    assert pd["decode_error_count"] == 2
    assert pd["invalid_reference_scenarios"] == ["table_close"]
    assert pd["scenarios"]["grid2x2"]["status"] == "OK"
    assert pd["scenarios"]["table_pickaxe"]["status"] == "DIFF"
    assert pd["scenarios"]["table_pickaxe"]["ours"]["result"] is None
    assert pd["scenarios"]["table_close"]["status"] == "FAIL"
    assert pd["scenarios"]["table_close"]["detail"] == "oracle: timeout"
    assert pd["scenarios"]["grid2x2"]["oracle"]["inv"] == "oak_planksx12"

    sample_diff_unindented = (
        "OK  grid2x2\n"
        '   oracle {"inv":"oak_planksx12"}\n'
        '   ours   {"inv":"oak_planksx12"}\n'
        "DIFF table_pickaxe\n"
        '   oracle {"result":"wooden_pickaxex1"}\n'
        '   ours   {"result":null}\n'
        "FAIL table_close: oracle: timeout\n"
        "\n"
        "1/3 scenarios identical\n"
    )
    pdu = parse_diff_bot_output(sample_diff_unindented, DIFF_SCENARIOS["crafting_diff"])
    assert pdu["summary_identical"] == 1 and pdu["summary_total"] == 3
    assert pdu["invalid_reference_scenarios"] == ["table_close"]
    assert pdu["scenarios"]["grid2x2"]["status"] == "OK"
    assert pdu["scenarios"]["table_pickaxe"]["status"] == "DIFF"
    assert pdu["scenarios"]["table_close"]["status"] == "FAIL"
    assert pdu["scenarios"]["table_close"]["detail"] == "oracle: timeout"

    # anvil inline detail format (exact anvil_diff.js OK + DIFF + ORACLE/OURS)
    sample_anvil = (
        '  OK  sword_sword_merge: result={"name":"diamond_sword","count":1} cost=2 xpDrain=2\n'
        ' DIFF book_merge_sharp5: result={"name":"enchanted_book","count":1} cost=1 xpDrain=1\n'
        '  ORACLE {"result":{"name":"enchanted_book","count":1},"cost":1,"xpDrain":1}\n'
        '  OURS   {"result":null,"cost":0,"xpDrain":0}\n'
        "\n"
        "1/2 scenarios identical\n"
    )
    pa = parse_diff_bot_output(sample_anvil, ("sword_sword_merge", "book_merge_sharp5"))
    assert pa["scenarios"]["sword_sword_merge"]["status"] == "OK"
    assert (
        pa["scenarios"]["sword_sword_merge"]["detail"]
        == 'result={"name":"diamond_sword","count":1} cost=2 xpDrain=2'
    )
    assert pa["scenarios"]["book_merge_sharp5"]["status"] == "DIFF"
    assert (
        pa["scenarios"]["book_merge_sharp5"]["detail"]
        == 'result={"name":"enchanted_book","count":1} cost=1 xpDrain=1'
    )
    assert pa["scenarios"]["book_merge_sharp5"]["oracle"]["cost"] == 1
    assert pa["scenarios"]["book_merge_sharp5"]["ours"]["result"] is None
    assert pa["summary_identical"] == 1 and pa["summary_total"] == 2
    assert not pa["missing_scenarios"] and not pa["extra_scenarios"]
    assert pa["invalid_reference_scenarios"] == []

    # kb_diff parser & comparator (exact harness.js DECODE-ERROR + kb_diff.js JSON)
    kb_vn = parse_kb_diff_output(
        "DECODE-ERROR  bot=x state=play packet=y  boom\n"
        "{\n"
        ' "host": "127.0.0.1",\n'
        ' "port": 1,\n'
        ' "out": [\n'
        "  {\n"
        '   "kind": "melee",\n'
        '   "victim_eid": 2,\n'
        '   "motions": [{"who": "victim", "id": 2, "v": [0, 0.3608, 0.4]}],\n'
        '   "victim_moved": [0, 0, 1.2],\n'
        '   "health": 13\n'
        "  },\n"
        "  {\n"
        '   "kind": "arrow",\n'
        '   "victim_eid": 2,\n'
        '   "motions": [{"who": "victim", "id": 2, "v": [0.01, 0.2752, 0.2184]}],\n'
        '   "victim_moved": [0, 0, 0.8],\n'
        '   "health": 14\n'
        "  }\n"
        " ]\n"
        "}\n"
    )
    assert kb_vn is not None and len(kb_vn["out"]) == 2
    kb_xb = {
        "out": [
            {"kind": "melee", "motions": [{"v": [0, 0.3608, 0.4]}], "health": 13},
            {"kind": "arrow", "motions": [{"v": [-0.02, 0.2752, 0.2184]}], "health": 14},
        ]
    }
    assert compare_kb_diff(kb_vn, kb_xb)["match"] is True
    kb_bad = {
        "out": [
            {"kind": "melee", "motions": [{"v": [0, 0.2, 0.4]}], "health": 13},
            {"kind": "arrow", "motions": [{"v": [0.0, 0.2752, 0.2184]}], "health": 14},
        ]
    }
    assert compare_kb_diff(kb_vn, kb_bad)["match"] is False

    # clicksync parser, armor & offhand validators, comparator
    def _make_cs_snaps(
        *,
        include_armor: bool = True,
        include_offhand: bool = True,
        leave_offhand_after_back: bool = False,
        drop_armor_on_swap: bool = False,
    ) -> dict[str, dict[str, Any]]:
        out: dict[str, dict[str, Any]] = {}
        for lbl in CLICKSYNC_LABELS:
            d: dict[str, Any] = {"36": "cobblestonex1"}
            if include_armor and lbl in CLICKSYNC_ARMOR_LABELS:
                if not (drop_armor_on_swap and lbl == "after-swap-offhand"):
                    d["5"] = "diamond_helmetx1"
                    d["6"] = "diamond_chestplatex1"
            if include_offhand and lbl == "after-swap-offhand":
                d["45"] = "shieldx1"
            if leave_offhand_after_back and lbl == "after-swap-back":
                d["45"] = "shieldx1"
            out[lbl] = d
        return out

    cs_good = _make_cs_snaps()
    cs_lines = "\n".join(f"{lbl} {json.dumps(cs_good[lbl])}" for lbl in CLICKSYNC_LABELS)
    cs_lines += "\nDONE clicksync\n"
    cs = parse_clicksync_output(cs_lines)
    assert cs["done"] and not cs["missing_labels"] and not cs["parse_errors"]
    cs_cmp = compare_clicksync(cs["snapshots"], cs["snapshots"])
    assert cs_cmp["match"] is True
    assert cs_cmp["offhand_swap_ok"] is True and cs_cmp["armor_equip_ok"] is True

    cs_no_offhand = _make_cs_snaps(include_offhand=False)
    assert clicksync_offhand_issues("vanilla", cs_no_offhand)
    assert compare_clicksync(cs_no_offhand, cs_no_offhand)["match"] is False
    assert compare_clicksync(cs_no_offhand, cs_no_offhand)["offhand_swap_ok"] is False

    cs_sticky_offhand = _make_cs_snaps(leave_offhand_after_back=True)
    assert clicksync_offhand_issues("xbeichen", cs_sticky_offhand)
    assert compare_clicksync(cs_sticky_offhand, cs_sticky_offhand)["match"] is False

    cs_no_armor = _make_cs_snaps(include_armor=False)
    assert len(clicksync_armor_issues("vanilla", cs_no_armor)) == 8
    assert compare_clicksync(cs_no_armor, cs_no_armor)["match"] is False
    assert compare_clicksync(cs_no_armor, cs_no_armor)["armor_equip_ok"] is False

    cs_dropped_armor = _make_cs_snaps(drop_armor_on_swap=True)
    assert len(clicksync_armor_issues("xbeichen", cs_dropped_armor)) == 2
    assert compare_clicksync(cs_good, cs_dropped_armor)["match"] is False
    assert compare_clicksync(cs_good, cs_dropped_armor)["armor_equip_ok"] is False

    # staged JS adaptation transforms (offline anchor checks)
    cs_src = (
        _CLICKSYNC_DUMP_OLD_BLOCK + "\n"
        + _CLICKSYNC_OLD_BLOCK + "\n"
        + _CLICKSYNC_OLD_BLOCK + "\n"
    )
    cs_out, cs_adapts = adapt_clicksync_js(cs_src)
    assert "bot.inventory.slots" in cs_out and "bot.inventory.items()" not in cs_out
    assert (
        cs_out.count("bot._client.write('window_click',") == 2
        and "container_click" not in cs_out
    )
    assert len(cs_adapts) == 1

    h_out, h_adapts = adapt_harness_js(
        _HARNESS_CREATEBOT_OLD + "\n" + _HARNESS_SETUP_PLATFORM_OLD + "\n"
    )
    assert "attachTickEndCompat(bot, version);" in h_out
    assert "origWrite('tick_end', {});" in h_out
    assert "forceload add -16 -16 15 15" in h_out
    assert "platformLoaded" in h_out
    assert "setupPlatform: platform chunks still not loaded" in h_out
    assert len(h_adapts) == 2

    # transport shim disclosure helper
    shim_mf = build_transport_shim_info(["combat", "soak"], "direct-779")
    assert shim_mf["active"] is True
    assert shim_mf["endpoints"] == ["vanilla", "xbeichen"]
    assert shim_mf["drops_or_filters_position_packets"] is False
    assert shim_mf["dedupes_same_turn_tick_end"] is True
    assert shim_mf["soak_protocol_bump"] is True
    shim_soak = build_transport_shim_info(["soak"], "proxy-778")
    assert shim_soak["active"] is False and shim_soak["summary"] == "none"
    assert shim_soak["soak_protocol_bump"] is False

    # Execute generated attachTickEndCompat + setupPlatform JS in Node when present
    node_bin = shutil.which("node")
    if node_bin is not None:
        js_test = r"""
const assert = require('node:assert/strict');
const PROTOCOL = { '26.1': 775, '26.3': 777, '1.21.1': 767 };
const mcDataByVersion = new Map();
const versionOfClient = new WeakMap();
const stackRootFor = (v) => v;
const requireFrom = (_root, name) => (name === 'minecraft-data' ? (ver) => ({
  protocol: {
    play: {
      toServer: {
        types: ver === 'no-pkt' ? {} : { packet_tick_end: ['container', []] },
      },
    },
  },
}) : null);
const attachDecodeGuard = () => {};
const mineflayerFor = () => ({ createBot: (opts) => opts.bot });
const sleep = async () => {};
const VERSION = '26.1';
""" + h_out + r"""
(async () => {
  const makeClient = (state = 'play') => {
    const writes = [];
    let throwNextTickEnd = false;
    const client = {
      protocolState: state,
      ended: false,
      socket: { destroyed: false },
      writes,
      setThrowNextTickEnd(v) { throwNextTickEnd = v; },
      write(name, data) {
        if (name === 'tick_end' && throwNextTickEnd) {
          throwNextTickEnd = false;
          throw new Error('simulated tick_end write error');
        }
        writes.push([name, data]);
        return true;
      },
    };
    return client;
  };

  // 1. Teleport position_look + immediate physics position + look + flying
  const c1 = makeClient('play');
  attachTickEndCompat({ _client: c1 }, '26.1');
  attachTickEndCompat({ _client: c1 }, '26.1'); // WeakSet dedupe
  c1.write('teleport_confirm', { teleportId: 1 });
  c1.write('position_look', { x: 0, y: 201, z: 0 });
  c1.write('position', { x: 0, y: 201, z: 0 });
  c1.write('look', { yaw: 0, pitch: 0 });
  c1.write('flying', { onGround: true });
  c1.write('tick_end', {}); // duplicate in same turn -> suppressed
  assert.deepEqual(c1.writes.map((w) => w[0]), [
    'teleport_confirm',
    'position_look', 'tick_end',
    'position', 'tick_end',
    'look', 'tick_end',
    'flying', 'tick_end',
  ]);
  assert.equal(c1.__sweepTickEndCount(), 4);

  // Next microtask turn allows an explicit tick_end again
  await new Promise((r) => queueMicrotask(r));
  c1.write('tick_end', {});
  assert.equal(c1.writes.filter((w) => w[0] === 'tick_end').length, 5);

  // Throw during auto tick_end must not suppress later explicit tick_end
  c1.setThrowNextTickEnd(true);
  assert.throws(() => c1.write('position', { x: 1, y: 201, z: 0 }), /simulated tick_end/);
  c1.write('tick_end', {});
  assert.equal(c1.writes.filter((w) => w[0] === 'tick_end').length, 6);

  // 2. Non-play state never emits tick_end
  const c2 = makeClient('configuration');
  attachTickEndCompat({ _client: c2 }, '26.1');
  c2.write('position', { x: 0, y: 0, z: 0 });
  assert.deepEqual(c2.writes.map((w) => w[0]), ['position']);

  // 3. Protocol < 1.21.2 never wrapped
  const c3 = makeClient('play');
  attachTickEndCompat({ _client: c3 }, '1.21.1');
  c3.write('position', { x: 0, y: 0, z: 0 });
  assert.deepEqual(c3.writes.map((w) => w[0]), ['position']);

  // 4. Missing packet_tick_end in minecraft-data never wrapped
  const c4 = makeClient('play');
  PROTOCOL['no-pkt'] = 775;
  attachTickEndCompat({ _client: c4 }, 'no-pkt');
  c4.write('position', { x: 0, y: 0, z: 0 });
  assert.deepEqual(c4.writes.map((w) => w[0]), ['position']);

  // 5. setupPlatform: immediate forceload fill succeeds & re-teleports
  const cmds1 = [];
  await setupPlatform({
    cmd: async (c) => { cmds1.push(c); return 'ok'; },
    cmds: async (cs) => { cmds1.push(...cs); return cs.map(() => 'ok'); },
  }, ['BotA']);
  assert.equal(cmds1[0], 'forceload add -16 -16 15 15');
  assert.equal(cmds1[cmds1.length - 1], 'tp BotA 0 201 0');

  // 6. setupPlatform: persistent 'not loaded' throws loudly instead of dropping bot
  await assert.rejects(
    setupPlatform({
      cmd: async (c) => (c.startsWith('fill ') ? 'That position is not loaded' : 'ok'),
      cmds: async (cs) => cs.map(() => 'ok'),
    }, ['BotA']),
    /still not loaded/
  );
})();
"""
        proc = subprocess.run(
            [node_bin, "-e", js_test],
            capture_output=True,
            text=True,
            timeout=15.0,
            check=False,
        )
        if proc.returncode != 0:
            raise E2EError(
                f"node harness compat self-test failed rc={proc.returncode}:\n"
                f"stdout={proc.stdout}\nstderr={proc.stderr}"
            )

    cm_out, cm_adapts = adapt_prep_order_js(
        "crafting_diff", _PREP_TP_BEFORE_PLATFORM_CRAFT_MENUS_OLD
    )
    assert cm_out.index("setupPlatform") < cm_out.index("tp ${name} 0.5 201 0.5")
    assert len(cm_adapts) == 1
    av_out, av_adapts = adapt_prep_order_js(
        "anvil_diff", _PREP_TP_BEFORE_PLATFORM_ANVIL_OLD
    )
    assert av_out.index("setupPlatform") < av_out.index("tp ${name} 0.5 201 0.5")
    assert len(av_adapts) == 1
    assert _dedupe_adaptations(h_adapts + h_adapts) == h_adapts

    # playtest_checklist parser (vanilla brand fails by design)
    pt_txt = (
        'FAIL brand  brand="vanilla" (expected "beichenmc")\n'
        "PASS firstjoin  pos=(0, 201, 0) onGround=true below=stone feetClear=true\n"
        "PASS relog  before=(5.5, 201, 5.5) after=(5.5, 201, 5.5) dist=0.00 onGround=true\n"
        "PASS sleep  isSleeping=true\n"
        "kicks=0\n"
        "FAIL playtest_checklist: brand\n"
    )
    pt = parse_playtest_output(pt_txt)
    assert pt["checks"]["brand"]["ok"] is False
    assert pt["checks"]["brand"]["brand_value"] == "vanilla"
    assert pt["checks"]["firstjoin"]["ok"] is True
    assert pt["kicks"] == 0 and not pt["missing_checks"]

    # soak validator
    good_soak = {
        "schema": 1,
        "completed": True,
        "verdict": "PASS",
        "fatal": None,
        "cycles_completed": 1,
        "failure_total": 0,
        "disconnect_total": 0,
        "cases": {"place-break": {"runs": 1, "pass": 1, "fail": 0, "last_error": None}},
        "final_checks": [{"bot": "smpb0", "ok": True}],
        "metrics": {},
    }
    assert validate_soak_report(good_soak) == []
    bad_soak = dict(good_soak, completed=False)
    assert validate_soak_report(bad_soak)

    # proxy TOML sanity
    toml = render_proxy_toml(proxy_port=34001, backend_port=34002, label="vanilla")
    assert 'player-info-forwarding-mode = "none"' in toml
    assert "default-backend-protocol = 779" in toml
    assert "login-ratelimit = 0" in toml

    print(
        "PASS live_bots_sweep --self-test: CLI selection, redaction, parsers, "
        "comparators, clicksync armor+offhand, staging adaptations, soak validator, proxy config"
    )


# ---------------------------------------------------------------------------
# CLI entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description=(
            "Run all 13 BeichenMC behavior bots + soak against real Vanilla 26.4.1 "
            "and real XBeichen (protocol 779)."
        )
    )
    ap.add_argument("--xbeichen", metavar="BIN", default=None, help="XBeichen server binary")
    ap.add_argument(
        "--vanilla-jar",
        metavar="JAR",
        default=None,
        help="Vanilla 26.4.1 server jar reference",
    )
    ap.add_argument(
        "--vanilla-data",
        metavar="DIR",
        default=wpd.DEFAULT_VANILLA_DATA,
        help="vanilla-data directory for XBeichen (and default proxy data dir)",
    )
    ap.add_argument(
        "--beichen-root",
        metavar="DIR",
        default=default_beichen_root(),
        help="BeichenMC repo root containing tools/bots and tools/smp",
    )
    ap.add_argument(
        "--node-modules",
        metavar="DIR",
        default=None,
        help="node_modules tree with unmodified 26.1 mineflayer stack "
        "(env: BEICHEN_NODE_MODULES; default: <beichen-root>/tools/bots/node_modules)",
    )
    ap.add_argument(
        "--proxy-bin",
        metavar="BIN",
        default=None,
        help=(
            "xbeichen_proxy binary (env: XB_PROXY_BIN; default: sibling of "
            "--xbeichen, core dist/ or build/, or PATH)"
        ),
    )
    ap.add_argument(
        "--proxy-data-dir",
        metavar="DIR",
        default=None,
        help="proxy data dir containing via/mappings.bin.zlib (default: --vanilla-data)",
    )
    ap.add_argument("--node-bin", default="node", help="Node.js binary")
    ap.add_argument("--java-bin", default=lsx.DEFAULT_JAVA_BIN, help="Java binary")
    ap.add_argument(
        "--only",
        default="",
        help=f"comma-separated bot names or 'all' (valid: {', '.join(ALL_BOTS)})",
    )
    ap.add_argument(
        "--soak-seconds",
        type=lambda s: bounded_int(s, MIN_SOAK_SECONDS, MAX_SOAK_SECONDS, "--soak-seconds"),
        default=DEFAULT_SOAK_SECONDS,
        help=f"bounded soak duration in seconds [{MIN_SOAK_SECONDS}..{MAX_SOAK_SECONDS}] "
        f"(default: {DEFAULT_SOAK_SECONDS}; must allow setup + >=1 full cycle)",
    )
    ap.add_argument(
        "--soak-bots",
        type=lambda s: bounded_int(s, 1, 16, "--soak-bots"),
        default=DEFAULT_SOAK_BOTS,
        help=f"soak bot count [1..16] (default: {DEFAULT_SOAK_BOTS})",
    )
    ap.add_argument("--soak-seed", type=int, default=DEFAULT_SOAK_SEED, help="soak RNG seed")
    ap.add_argument(
        "--soak-transport",
        choices=("direct-779", "proxy-778"),
        default="direct-779",
        help="soak wire transport: direct-779 (scratch 778->779 handshake bump, default) "
        "or proxy-778 (unmodified java263_client.mjs via loopback Via proxy)",
    )
    ap.add_argument(
        "--jobs",
        type=lambda s: bounded_int(s, 1, 8, "--jobs"),
        default=1,
        help="concurrent bot workers [1..8] (default: 1; each worker uses isolated staging)",
    )
    ap.add_argument(
        "--parallel-engines",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="run Vanilla and XBeichen concurrently within single-endpoint bots and soak "
        "(default: on; pass --no-parallel-engines to serialize)",
    )
    ap.add_argument(
        "--port-base",
        type=int,
        default=None,
        help="optional starting loopback TCP port cursor (skips oracle lock ports)",
    )
    ap.add_argument("--seed", type=int, default=lsx.DEFAULT_SEED, help="flat world seed")
    ap.add_argument(
        "--scratch-root",
        default=None,
        help="parent dir for unique scratch subdir (default: system temp / $TMPDIR)",
    )
    ap.add_argument(
        "--log-dir",
        default=None,
        help="optional directory to save full unmodified per-bot stdout/stderr/server/proxy logs",
    )
    ap.add_argument("--keep-scratch", action="store_true", help="keep scratch directory on exit")
    ap.add_argument("--json-out", default=None, help="write detailed JSON report to this path")
    ap.add_argument("--self-test", action="store_true", help="run offline self-tests (no servers)")
    return ap.parse_args(argv)


def _install_signal_handlers() -> None:
    def _handle(signum: int, _frame: Any) -> None:
        global _INTERRUPTED
        _INTERRUPTED = signal.Signals(signum).name

    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, _handle)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        run_self_test()
        return 0

    if not args.xbeichen or not args.vanilla_jar:
        print(
            "error: --xbeichen and --vanilla-jar are required (or --self-test)",
            file=sys.stderr,
        )
        return 2
    try:
        selected = parse_only_list(args.only)
        port_cursor = build_port_cursor(args.port_base)
    except (ValueError, E2EError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    node_modules = args.node_modules or default_node_modules(args.beichen_root)
    proxy_bin = (
        args.proxy_bin
        if args.proxy_bin is not None
        else default_proxy_bin(args.xbeichen)
    )
    proxy_data_dir = args.proxy_data_dir or args.vanilla_data

    node_bin, java_bin, prereq_errors = validate_prerequisites(
        args, selected, node_modules, proxy_bin, proxy_data_dir
    )
    if prereq_errors:
        print("missing prerequisites:", file=sys.stderr)
        for err in prereq_errors:
            print(f"  - {err}", file=sys.stderr)
        return 2
    assert node_bin is not None and java_bin is not None

    scratch_root = args.scratch_root or tempfile.gettempdir()
    os.makedirs(scratch_root, exist_ok=True)
    run_scratch = tempfile.mkdtemp(prefix="live_bots_sweep_", dir=scratch_root)
    prev_tempdir = tempfile.tempdir
    tempfile.tempdir = run_scratch

    _install_signal_handlers()
    started_at = datetime.datetime.now(datetime.timezone.utc).isoformat()
    t0 = time.monotonic()
    results_by_bot: dict[str, dict[str, Any]] = {}
    fatal_error: Optional[str] = None
    adaptations: list[dict[str, str]] = []

    def _run_selected_bot(bot_name: str) -> dict[str, Any]:
        _safe_print(f"[run] {bot_name} ...")
        if bot_name in DIFF_BOTS:
            bot_scratch = os.path.join(run_scratch, f"stage_{bot_name}_{short_token()}")
            try:
                staged = stage_beichen_tools(
                    args.beichen_root,
                    node_modules,
                    [bot_name],
                    args.soak_transport,
                    bot_scratch,
                )
                res = run_diff_bot(
                    bot_name,
                    args=args,
                    staged=staged,
                    node_bin=node_bin,
                    java_bin=java_bin,
                    node_modules=node_modules,
                    proxy_bin=proxy_bin,
                    proxy_data_dir=proxy_data_dir,
                    run_scratch=bot_scratch,
                    port_cursor=port_cursor,
                )
            finally:
                if not args.keep_scratch:
                    shutil.rmtree(bot_scratch, ignore_errors=True)
        elif bot_name == "soak":
            res = run_soak_bot(
                args=args,
                node_bin=node_bin,
                java_bin=java_bin,
                node_modules=node_modules,
                proxy_bin=proxy_bin,
                proxy_data_dir=proxy_data_dir,
                run_scratch=run_scratch,
                port_cursor=port_cursor,
            )
        else:
            res = run_dual_single_bot(
                bot_name,
                args=args,
                node_bin=node_bin,
                java_bin=java_bin,
                node_modules=node_modules,
                proxy_bin=proxy_bin,
                proxy_data_dir=proxy_data_dir,
                run_scratch=run_scratch,
                port_cursor=port_cursor,
            )
        tag = res["status"].upper()
        tail = f" ({'; '.join(res['reasons'][:3])})" if res["reasons"] else ""
        _safe_print(f"[{tag:<17}] {bot_name:<20} {res.get('elapsed_s', 0.0):>6.1f}s{tail}")
        return res

    try:
        # Stage once up front purely to validate anchors and disclose all transport
        # adaptations before launching any servers; each bot/engine then gets its
        # own isolated staging dir to avoid results_dir races during parallel runs.
        probe_scratch = os.path.join(run_scratch, "stage_manifest")
        manifest = stage_beichen_tools(
            args.beichen_root,
            node_modules,
            selected,
            args.soak_transport,
            probe_scratch,
        )
        adaptations = _dedupe_adaptations(manifest.adaptations)
        if not args.keep_scratch:
            shutil.rmtree(probe_scratch, ignore_errors=True)
        for item in adaptations:
            _safe_print(f"[adapt] {item['file']}: {item['reason']}")

        if args.jobs > 1 and len(selected) > 1:
            with ThreadPoolExecutor(max_workers=min(args.jobs, len(selected))) as pool:
                pending = {}
                for bot_name in selected:
                    if _INTERRUPTED is not None:
                        fatal_error = f"interrupted by {_INTERRUPTED}"
                        break
                    pending[pool.submit(_run_selected_bot, bot_name)] = bot_name
                for fut in as_completed(pending):
                    bot_name = pending[fut]
                    results_by_bot[bot_name] = fut.result()
        else:
            for bot_name in selected:
                if _INTERRUPTED is not None:
                    fatal_error = f"interrupted by {_INTERRUPTED}"
                    break
                results_by_bot[bot_name] = _run_selected_bot(bot_name)
    except Exception as exc:
        fatal_error = f"{type(exc).__name__}: {exc}"
        print(f"live_bots_sweep: {fatal_error}", file=sys.stderr)
    finally:
        tempfile.tempdir = prev_tempdir
        if not args.keep_scratch:
            shutil.rmtree(run_scratch, ignore_errors=True)

    results = [results_by_bot[b] for b in selected if b in results_by_bot]

    summary = {
        "total_selected": len(selected),
        "total_run": len(results),
        "passed": sum(1 for r in results if r["status"] == "pass"),
        "brand_mismatch": sum(1 for r in results if r["status"] == "brand_mismatch"),
        "diff": sum(1 for r in results if r["status"] == "diff"),
        "failed": sum(1 for r in results if r["status"] == "fail"),
        "invalid_reference": sum(
            1 for r in results if r["status"] == "invalid_reference"
        ),
        "errored": sum(1 for r in results if r["status"] == "error"),
    }
    transport_shim = build_transport_shim_info(selected, args.soak_transport)
    report = {
        "tool": "tools/live_bots_sweep.py",
        "protocol_backend": PROTOCOL_779,
        "protocol_mineflayer_client": PROTOCOL_26_1,
        "transport_shim": transport_shim,
        "soak_transport": args.soak_transport,
        "soak_seconds": args.soak_seconds,
        "soak_bots": args.soak_bots,
        "soak_seed": args.soak_seed,
        "started_at": started_at,
        "ended_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "elapsed_s": round(time.monotonic() - t0, 3),
        "selected": selected,
        "config": {
            "xbeichen": os.path.abspath(args.xbeichen),
            "vanilla_jar": os.path.abspath(args.vanilla_jar),
            "vanilla_data": os.path.abspath(args.vanilla_data),
            "beichen_root": os.path.abspath(args.beichen_root),
            "node_modules": os.path.abspath(node_modules) if node_modules else None,
            "proxy_bin": os.path.abspath(proxy_bin) if proxy_bin else None,
            "proxy_data_dir": os.path.abspath(proxy_data_dir) if proxy_data_dir else None,
            "seed": args.seed,
            "jobs": args.jobs,
            "parallel_engines": bool(args.parallel_engines),
            "log_dir": os.path.abspath(args.log_dir) if args.log_dir else None,
            "scratch_kept": bool(args.keep_scratch),
            "scratch_dir": run_scratch if args.keep_scratch else None,
        },
        "transport_adaptations": adaptations,
        "fatal": fatal_error,
        "summary": summary,
        "bots": results,
    }
    if args.json_out:
        write_report(args.json_out, report)
        print(f"JSON report written to {args.json_out}")

    print(
        f"live_bots_sweep: {summary['passed']}/{summary['total_selected']} passed, "
        f"{summary['brand_mismatch']} brand_mismatch, "
        f"{summary['diff']} diff, {summary['failed']} failed, "
        f"{summary['invalid_reference']} invalid_reference, {summary['errored']} errored "
        f"[transport_shim={transport_shim['summary']}]"
    )
    if fatal_error is not None or summary["errored"] > 0:
        return 2
    if summary["total_run"] != summary["total_selected"]:
        return 1
    if (
        summary["brand_mismatch"] > 0
        or summary["diff"] > 0
        or summary["failed"] > 0
        or summary["invalid_reference"] > 0
    ):
        return 1
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except E2EError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        raise SystemExit(1)
