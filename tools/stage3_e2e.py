#!/usr/bin/env python3
"""Stage 3 end-to-end verification suite for XBeichen Pure-Blood Plugin Platform.

Stdlib-only, event-driven verification reusing stage2_e2e MC 26.4 / RCON / proxy helpers.

Suites:
  1. Compile-Time Capability Isolation (real `blood --json check` negative compile-fail proof)
  2. Build `--export-rt` host, Tier-B `xb_demo_hot` v1 & patched v2 `.so`, and bad-ABI `.so`
  3. Live Tier-A (`xb_demo_static`) + Tier-B (`xb_demo_hot`) + zero-drop `/xreload` + rollback
  4. Optional live `beichenmc-proxy` -> `xbeichen` with Tier-A/B & live `/xreload` (--proxy-bin)

Use --self-test to run offline script checks plus Suite 1 live against `blood check`.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402

E2EError = s2.E2EError
REPO_ROOT = s2.REPO_ROOT
DEFAULT_RCON_PASSWORD = "xbtest"
DEFAULT_PROXY_SECRET = "proxy-s3-vel-secret-264"

TAG_DELTA_RE = re.compile(r"(TAG_SCORE_DELTA\s*(?::\s*i64\s*)?=\s*)10i64\b")
VERSION_LABEL_RE = re.compile(r'(PLUGIN_VERSION_LABEL\s*(?::\s*str\s*)?=\s*)"v1"')

BAD_ABI_C_SRC = r"""
#include <stdint.h>

uint32_t xb_plugin_abi_version(void) {
    return 999u;
}

int32_t xb_plugin_on_event(uint64_t ctx_handle) {
    (void)ctx_handle;
    return 0;
}
"""


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------


def encode_chat_command(command: str) -> bytes:
    """Encodes MC 26.4 ServerboundChatCommandPacket (ID 7) payload."""
    cmd = command[1:] if command.startswith("/") else command
    w = s2.PacketWriter()
    w.write_str(cmd)
    return w.to_bytes()


def send_command(client: s2.MCClient, command: str) -> None:
    """Sends a slash command over an active Play-phase MCClient."""
    client.send(s2.PLAY_SB_CHAT_COMMAND, encode_chat_command(command))


def wait_chat_substr(
    client: s2.MCClient,
    needle: str,
    start_idx: int = 0,
    timeout: float = 6.0,
    case_insensitive: bool = False,
    desc: Optional[str] = None,
) -> str:
    """Pumps Play packets until a SystemChat message from start_idx contains needle."""
    target = needle.lower() if case_insensitive else needle

    def find_match() -> Optional[str]:
        for txt, _overlay in client.play.system_chats[start_idx:]:
            hay = txt.lower() if case_insensitive else txt
            if target in hay:
                return txt
        return None

    label = desc or f"{client.name} receives chat containing {needle!r}"
    client.pump_until(lambda: find_match() is not None, label, timeout=timeout)
    found = find_match()
    assert found is not None
    return found


def build_xbeichen_s3_cmd(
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
    enable_demo_static: bool = False,
    plugins: Optional[list[tuple[str, str]]] = None,
) -> list[str]:
    """Builds the CLI argv for starting Stage 3 xbeichen."""
    cmd = [
        binary,
        "--bind",
        "127.0.0.1",
        "--port",
        str(port),
        "--work-dir",
        work_dir,
        "--forwarding",
        forwarding,
        "--view-distance",
        str(view_distance),
        "--compression",
        str(compression),
        "--max-players",
        str(max_players),
    ]
    if rcon_port is not None:
        cmd.extend(["--rcon-port", str(rcon_port)])
    if rcon_password is not None:
        cmd.extend(["--rcon-password", rcon_password])
    if velocity_secret is not None:
        cmd.extend(["--velocity-secret", velocity_secret])
    if vanilla_data:
        cmd.extend(["--vanilla-data", vanilla_data])
    if accept_eula:
        cmd.append("--accept-eula")
    if enable_demo_static:
        cmd.append("--enable-demo-static")
    for name, so_path in plugins or []:
        cmd.extend(["--plugin", f"{name}={so_path}"])
    return cmd


def start_xbeichen_s3(
    binary: str,
    work_dir: str,
    **kwargs: Any,
) -> tuple[s2.ManagedProcess, int, int, str]:
    cmd = build_xbeichen_s3_cmd(binary, work_dir, **kwargs)
    mp = s2.ManagedProcess(cmd, ready_regex=s2.READY_RE, label="xbeichen")
    m = mp.wait_ready(timeout=20.0)
    return mp, int(m.group(1)), int(m.group(2)), m.group(4)


def copy_blood_pkg(src_dir: str, dst_dir: str, include_tests: bool = False) -> None:
    os.makedirs(dst_dir, exist_ok=True)
    for name in os.listdir(src_dir):
        if not name.endswith(".blood"):
            continue
        if not include_tests and name.endswith("_tests.blood"):
            continue
        shutil.copy2(os.path.join(src_dir, name), os.path.join(dst_dir, name))


def patch_hot_plugin_v2(source: str) -> str:
    """Patches xb_demo_hot source from v1 (+10) to v2 (+500) without mutating repo files."""
    patched, n_delta = TAG_DELTA_RE.subn(r"\g<1>500i64", source)
    if n_delta != 1:
        raise E2EError(
            f"expected exactly 1 TAG_SCORE_DELTA = 10i64 declaration, replaced {n_delta}"
        )
    patched, n_ver = VERSION_LABEL_RE.subn(r'\g<1>"v2"', patched)
    if n_ver != 1:
        raise E2EError(
            f'expected exactly 1 PLUGIN_VERSION_LABEL = "v1" declaration, replaced {n_ver}'
        )
    return patched


def check_dylib_exports(so_path: str, required: tuple[str, ...]) -> set[str]:
    """Verifies required symbols are dynamically exported via `nm -D --defined-only`."""
    if not os.path.isfile(so_path):
        raise E2EError(f"shared library not found: {so_path}")
    res = subprocess.run(
        ["nm", "-D", "--defined-only", so_path],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        raise E2EError(f"nm failed on {so_path} (rc={res.returncode}): {res.stderr}")
    exported: set[str] = set()
    for line in res.stdout.splitlines():
        parts = line.split()
        if len(parts) >= 3:
            exported.add(parts[2])
    missing = [sym for sym in required if sym not in exported]
    if missing:
        raise E2EError(
            f"{so_path} missing required dynamic exports {missing} (found={sorted(exported)[:20]})"
        )
    return exported


def build_bad_abi_so(output_so: str) -> str:
    """Builds a minimal C .so exporting xb_plugin_abi_version() -> 999."""
    c_path = os.path.join(os.path.dirname(output_so), "bad_abi.c")
    with open(c_path, "w", encoding="utf-8") as fh:
        fh.write(BAD_ABI_C_SRC)
    res = subprocess.run(
        ["clang", "-shared", "-fPIC", "-O2", "-o", output_so, c_path],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        raise E2EError(f"clang failed building bad_abi.so:\n{res.stdout}\n{res.stderr}")
    check_dylib_exports(output_so, ("xb_plugin_abi_version", "xb_plugin_on_event"))
    return output_so


def parse_blood_check_json(stdout: str) -> dict[str, Any]:
    """Extracts the JSON object from `blood --json check` output."""
    text = stdout.strip()
    if not text:
        raise E2EError("blood --json check produced empty stdout")
    for line in reversed(text.splitlines()):
        line = line.strip()
        if line.startswith("{") and line.endswith("}"):
            return json.loads(line)
    return json.loads(text)


def assert_rcon_ok_exec(rcon: s2.RconClient, cmd: str) -> str:
    out = rcon.exec(cmd)
    return out.strip()


# ---------------------------------------------------------------------------
# Suite 1 — Compile-Time Capability Isolation
# ---------------------------------------------------------------------------


def _run_cap_case(
    name: str,
    plugin_pkg: str,
    plugin_src: str,
    expect_fail: bool,
    expected_substrings: tuple[str, ...] = (),
    include_dispatcher: bool = True,
) -> str:
    with tempfile.TemporaryDirectory(prefix=f"xb_s3_cap_{name}_") as ws:
        members = ['"pkg/*"', '"plugins/*"']
        if include_dispatcher:
            members.append('"host"')
        with open(os.path.join(ws, "workspace.blood"), "w", encoding="utf-8") as fh:
            fh.write(f"Workspace {{\n    members: [{', '.join(members)}]\n}}\n")

        copy_blood_pkg(os.path.join(REPO_ROOT, "pkg", "xb_math"), os.path.join(ws, "pkg", "xb_math"))
        copy_blood_pkg(os.path.join(REPO_ROOT, "pkg", "xb_api"), os.path.join(ws, "pkg", "xb_api"))

        pdir = os.path.join(ws, "plugins", plugin_pkg)
        os.makedirs(pdir, exist_ok=True)
        with open(os.path.join(pdir, "package.blood"), "w", encoding="utf-8") as fh:
            fh.write(
                f"""Package {{
    name: "{plugin_pkg}"
    version: "0.1.0"
    caps: []
    deps: [
        Dep {{ name: "xb_api", caps: [] }}
    ]
}}
"""
            )
        with open(os.path.join(pdir, "main.blood"), "w", encoding="utf-8") as fh:
            fh.write(plugin_src)

        if include_dispatcher:
            hdir = os.path.join(ws, "host")
            os.makedirs(hdir, exist_ok=True)
            with open(os.path.join(hdir, "package.blood"), "w", encoding="utf-8") as fh:
                fh.write(
                    f"""Package {{
    name: "cap_host"
    version: "0.1.0"
    deps: [
        Dep {{ name: "xb_api", caps: [] }}
        Dep {{ name: "{plugin_pkg}", caps: [] }}
    ]
}}
"""
                )
            with open(os.path.join(hdir, "main.blood"), "w", encoding="utf-8") as fh:
                fh.write(
                    f"""namespace cap_host

pub fn dispatch_narrow(player_id: u64) needs {{ xb_api.PlayersApi }} {{
    {plugin_pkg}.on_event(player_id)
}}
"""
                )

        cap_env = os.environ.copy()
        cap_env.pop("BLOOD_DB", None)
        res = subprocess.run(
            ["blood", "--json", "check"],
            cwd=ws,
            env=cap_env,
            capture_output=True,
            text=True,
            check=False,
        )
        data: Optional[dict[str, Any]] = None
        if res.stdout.strip():
            data = parse_blood_check_json(res.stdout)
        diags = data.get("diagnostics", []) if data else []
        diag_text = "\n".join(str(d) for d in diags) + "\n" + res.stderr

        if expect_fail:
            if res.returncode == 0 or (data is not None and data.get("ok") is True):
                raise E2EError(
                    f"cap case {name!r}: expected blood check to FAIL, but it passed (rc={res.returncode})"
                )
            if not diags:
                raise E2EError(
                    f"cap case {name!r}: failed without diagnostics (rc={res.returncode}): {res.stderr}"
                )
            for sub in expected_substrings:
                if sub not in diag_text:
                    raise E2EError(
                        f"cap case {name!r}: expected diagnostic containing {sub!r}, got:\n{diag_text}"
                    )
            first_line = str(diags[0]).splitlines()[0]
            return f"REJECTED rc={res.returncode}: {first_line}"
        else:
            if res.returncode != 0 or data is None or data.get("ok") is not True:
                raise E2EError(
                    f"cap case {name!r}: expected blood check to PASS, got rc={res.returncode}\n{diag_text}"
                )
            if diags:
                raise E2EError(
                    f"cap case {name!r}: expected zero diagnostics, got:\n{diag_text}"
                )
            return "ALLOWED rc=0 (0 diagnostics)"


def suite_1_capability_isolation() -> None:
    cases: list[tuple[str, str, str, bool, tuple[str, ...], bool]] = [
        (
            "a_provide_unsafe",
            "evil_unsafe",
            """namespace evil_unsafe

pub fn on_event(player_id: u64) needs { xb_api.PlayersApi } {
    provide { std.Unsafe } {
        xb_api.PlayersApi.send_message(player_id, "escape")
    }
}
""",
            True,
            ("service_wiring", "std.Unsafe", ".Unsafe"),
            True,
        ),
        (
            "b_provide_system_fs",
            "evil_system_fs",
            """namespace evil_system_fs

pub fn on_event(player_id: u64) needs { xb_api.PlayersApi } {
    provide { std.sys.SystemFs } {
        let _ = try { std.sys.Fs.exists("/etc/passwd")? } catch { std.sys.IoError { .. } => false }
        xb_api.PlayersApi.send_message(player_id, "escape")
    }
}
""",
            True,
            ("service_wiring", "std.sys.SystemFs", ".Fs"),
            True,
        ),
        (
            "b2_provide_host_fs_cap",
            "evil_host_fs",
            """namespace evil_host_fs

pub fn main() -> u8 {
    provide { std.sys.Host } {
        let _ = try { std.sys.Fs.exists("/etc/passwd")? } catch { std.sys.IoError { .. } => false }
    }
    0u8
}
""",
            True,
            ("service_wiring", "std.sys.SystemFs", ".Fs"),
            False,
        ),
        (
            "c_narrow_dispatcher_fs",
            "evil_needs_fs",
            """namespace evil_needs_fs

pub fn on_event(player_id: u64) needs { xb_api.PlayersApi, std.sys.Fs } {
    xb_api.PlayersApi.send_message(player_id, "fs")
}
""",
            True,
            ("service_wiring", "std.sys.Fs"),
            True,
        ),
        (
            "d_narrow_dispatcher_net",
            "evil_needs_net",
            """namespace evil_needs_net

pub fn on_event(player_id: u64) needs { xb_api.PlayersApi, std.sys.Net } {
    xb_api.PlayersApi.send_message(player_id, "net")
}
""",
            True,
            ("service_wiring", "std.sys.Net"),
            True,
        ),
        (
            "d2_narrow_dispatcher_process",
            "evil_needs_proc",
            """namespace evil_needs_proc

pub fn on_event(player_id: u64) needs { xb_api.PlayersApi, std.sys.Process } {
    xb_api.PlayersApi.send_message(player_id, "proc")
}
""",
            True,
            ("service_wiring", "std.sys.Process"),
            True,
        ),
        (
            "e_clean_caps_empty",
            "clean_plugin",
            """namespace clean_plugin

pub fn on_event(player_id: u64) needs { xb_api.PlayersApi } {
    xb_api.PlayersApi.send_message(player_id, "ok")
}
""",
            False,
            (),
            True,
        ),
    ]

    for name, pkg, src, expect_fail, subs, include_disp in cases:
        summary = _run_cap_case(name, pkg, src, expect_fail, subs, include_disp)
        print(f"  [cap] {name}: {summary}")
    print(f"PASS [Suite 1] Compile-time capability isolation ({len(cases)}/{len(cases)} checks)")


# ---------------------------------------------------------------------------
# Suite 2 — Build Host (--export-rt) & Tier-B Plugin v1/v2 + bad_abi (.so)
# ---------------------------------------------------------------------------


def suite_2_build_artifacts(build_dir: str) -> tuple[str, str, str, str]:
    os.makedirs(build_dir, exist_ok=True)
    server_bin = os.path.join(build_dir, "xbeichen")
    arena_v1_so = os.path.join(build_dir, "arena_v1.so")
    arena_v2_so = os.path.join(build_dir, "arena_v2.so")
    bad_abi_so = os.path.join(build_dir, "bad_abi.so")

    hot_dir = os.path.join(REPO_ROOT, "plugins", "xb_demo_hot")
    if not os.path.isdir(hot_dir):
        raise E2EError(f"missing Tier-B demo plugin directory: {hot_dir}")

    # 2a. Host binary with --export-rt
    s2.build_xbeichen(server_bin)

    # 2b. Tier-B plugin v1 from repo workspace
    print(f"[build] building xb_demo_hot v1 -> {arena_v1_so}")
    v1_cmd = [
        "blood",
        "build",
        "--release",
        "--emit",
        "dylib",
        "--state-type",
        "xb_api.HotPluginContext",
        "xb_demo_hot.on_event",
        "-o",
        arena_v1_so,
    ]
    res = subprocess.run(v1_cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise E2EError(
            f"blood build xb_demo_hot v1 failed (rc={res.returncode}):\n{res.stdout}\n{res.stderr}"
        )
    required_syms = ("xb_plugin_on_event",)
    check_dylib_exports(arena_v1_so, required_syms)

    # 2c. Tier-B plugin v2 from isolated temp workspace (zero mutation to repo)
    v2_ws = os.path.join(build_dir, "v2_ws")
    if os.path.exists(v2_ws):
        shutil.rmtree(v2_ws)
    os.makedirs(v2_ws, exist_ok=True)
    with open(os.path.join(v2_ws, "workspace.blood"), "w", encoding="utf-8") as fh:
        fh.write('Workspace {\n    members: ["pkg/*", "plugins/*"]\n}\n')
    copy_blood_pkg(os.path.join(REPO_ROOT, "pkg", "xb_math"), os.path.join(v2_ws, "pkg", "xb_math"))
    copy_blood_pkg(os.path.join(REPO_ROOT, "pkg", "xb_api"), os.path.join(v2_ws, "pkg", "xb_api"))
    v2_hot_dir = os.path.join(v2_ws, "plugins", "xb_demo_hot")
    copy_blood_pkg(hot_dir, v2_hot_dir)

    patched_count = 0
    for fn in sorted(os.listdir(v2_hot_dir)):
        if not fn.endswith(".blood") or fn == "package.blood":
            continue
        p = os.path.join(v2_hot_dir, fn)
        with open(p, "r", encoding="utf-8") as fh:
            text = fh.read()
        if "TAG_SCORE_DELTA" in text and "PLUGIN_VERSION_LABEL" in text:
            new_text = patch_hot_plugin_v2(text)
            with open(p, "w", encoding="utf-8") as fh:
                fh.write(new_text)
            patched_count += 1
    if patched_count != 1:
        raise E2EError(
            f"expected exactly 1 xb_demo_hot source file defining TAG_SCORE_DELTA and "
            f"PLUGIN_VERSION_LABEL, patched {patched_count}"
        )

    print(f"[build] building xb_demo_hot v2 -> {arena_v2_so}")
    v2_cmd = [
        "blood",
        "build",
        "--release",
        "--emit",
        "dylib",
        "--state-type",
        "xb_api.HotPluginContext",
        "xb_demo_hot.on_event",
        "-o",
        arena_v2_so,
    ]
    v2_env = os.environ.copy()
    v2_env.pop("BLOOD_DB", None)
    res = subprocess.run(
        v2_cmd,
        cwd=v2_ws,
        env=v2_env,
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        raise E2EError(
            f"blood build xb_demo_hot v2 failed (rc={res.returncode}):\n{res.stdout}\n{res.stderr}"
        )
    check_dylib_exports(arena_v2_so, required_syms)

    # 2d. Bad ABI .so
    print(f"[build] building bad_abi.so -> {bad_abi_so}")
    build_bad_abi_so(bad_abi_so)

    print("PASS [Suite 2] Built --export-rt host, arena_v1.so, arena_v2.so, and bad_abi.so")
    return server_bin, arena_v1_so, arena_v2_so, bad_abi_so


# ---------------------------------------------------------------------------
# Suite 3 — Live Tier-A + Tier-B + Zero-Drop /xreload + Rollback
# ---------------------------------------------------------------------------


def suite_3_live_plugins_and_hot_reload(
    server_bin: str,
    arena_v1_so: str,
    arena_v2_so: str,
    bad_abi_so: str,
    vanilla_data: Optional[str],
) -> None:
    with tempfile.TemporaryDirectory(prefix="xb_s3_live_") as work_dir:
        mp, port, rcon_port, _ = start_xbeichen_s3(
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
            enable_demo_static=True,
            plugins=[("arena", arena_v1_so)],
        )
        alice: Optional[s2.MCClient] = None
        bob: Optional[s2.MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            # --- Connect Alice first so joins=1 is deterministic ---
            alice = s2.MCClient("127.0.0.1", port, "Alice")
            alice.complete_login(forwarding_secret=None)
            alice.complete_configuration(echo_known_packs=True)
            alice.wait_play_ready(expected_chunks=25)

            # Tier-A welcome message
            wait_chat_substr(
                alice,
                "Welcome Alice! Join #1 on XBeichen.",
                timeout=5.0,
                desc="Alice receives Tier-A welcome message",
            )

            # Tier-A /welcome and /stats while joins=1
            idx = len(alice.play.system_chats)
            send_command(alice, "welcome")
            wait_chat_substr(
                alice,
                "Welcome Alice",
                start_idx=idx,
                timeout=5.0,
                desc="Alice receives /welcome reply",
            )

            idx = len(alice.play.system_chats)
            send_command(alice, "stats")
            wait_chat_substr(
                alice,
                "joins=1",
                start_idx=idx,
                timeout=5.0,
                desc="Alice receives /stats reply with joins=1",
            )

            # --- Connect Bob ---
            bob = s2.MCClient("127.0.0.1", port, "Bob")
            bob.complete_login(forwarding_secret=None)
            bob.complete_configuration(echo_known_packs=True)
            bob.wait_play_ready(expected_chunks=25)

            # Tier-A chat filter (blocked message dropped for Bob, clean message delivered)
            alice_idx = len(alice.play.system_chats)
            alice.send_chat("hello __blocked__ world")
            wait_chat_substr(
                alice,
                "blocked",
                start_idx=alice_idx,
                case_insensitive=True,
                timeout=5.0,
                desc="Alice receives blocked-chat notice",
            )

            bob_idx = len(bob.play.system_chats)
            alice.send_chat("hello bob")
            wait_chat_substr(
                bob,
                "hello bob",
                start_idx=bob_idx,
                timeout=5.0,
                desc="Bob receives Alice's clean chat",
            )
            if any("__blocked__" in txt for txt, _ in bob.play.system_chats):
                raise E2EError("Tier-A chat filter leaked __blocked__ message to Bob")

            # Tier-A scheduled tip (~2.5s / 50 ticks, event-driven wait)
            wait_chat_substr(
                alice,
                "Tip: try /welcome, /stats, or /tag!",
                start_idx=0,
                timeout=6.0,
                desc="Alice receives Tier-A scheduled tip",
            )

            # --- RCON auth & initial xplugins ---
            rcon = s2.RconClient("127.0.0.1", rcon_port)
            req_id, resp_id = rcon.auth(DEFAULT_RCON_PASSWORD)
            if resp_id != req_id:
                raise E2EError(f"RCON auth failed: resp_id={resp_id}, expected {req_id}")

            plugins_out = assert_rcon_ok_exec(rcon, "xplugins")
            if "xb_demo_static" not in plugins_out:
                raise E2EError(f"xplugins missing xb_demo_static: {plugins_out!r}")
            if "arena" not in plugins_out or "tier=B" not in plugins_out or "reloads=0" not in plugins_out:
                raise E2EError(f"xplugins missing arena tier=B reloads=0: {plugins_out!r}")

            # --- Tier-B v1 /tag ---
            alice_idx = len(alice.play.system_chats)
            send_command(alice, "tag")
            wait_chat_substr(
                alice,
                "[Arena v1] Alice tagged! +10 (total=10, round=2)",
                start_idx=alice_idx,
                timeout=5.0,
                desc="Alice runs /tag under arena v1",
            )
            score_out = assert_rcon_ok_exec(rcon, "xscore arena Alice")
            if "arena/Alice=10" not in score_out:
                raise E2EError(f"expected xscore arena Alice -> arena/Alice=10, got {score_out!r}")

            # --- LIVE ZERO-DROP /xreload (v1 -> v2) ---
            alice_idx = len(alice.play.system_chats)
            bob_idx = len(bob.play.system_chats)
            reload_out = assert_rcon_ok_exec(rcon, f"xreload arena {arena_v2_so}")
            if "Reloaded plugin arena (reloads=1)" not in reload_out:
                raise E2EError(f"unexpected xreload output: {reload_out!r}")

            reload_banner = "[Arena v2] Hot-reloaded! reloads=1 round=2 players=2 tag_points=500"
            wait_chat_substr(
                alice,
                reload_banner,
                start_idx=alice_idx,
                timeout=5.0,
                desc="Alice receives v2 hot-reload banner without reconnect",
            )
            wait_chat_substr(
                bob,
                reload_banner,
                start_idx=bob_idx,
                timeout=5.0,
                desc="Bob receives v2 hot-reload banner without reconnect",
            )

            # Prior state survived hot reload
            score_after_reload = assert_rcon_ok_exec(rcon, "xscore arena Alice")
            if "arena/Alice=10" not in score_after_reload:
                raise E2EError(
                    f"state lost on xreload: expected arena/Alice=10, got {score_after_reload!r}"
                )

            # New v2 logic (+500) stacks on preserved state (10 -> 510)
            alice_idx = len(alice.play.system_chats)
            send_command(alice, "tag")
            wait_chat_substr(
                alice,
                "[Arena v2] Alice tagged! +500 (total=510, round=3)",
                start_idx=alice_idx,
                timeout=5.0,
                desc="Alice runs /tag under arena v2",
            )
            score_v2 = assert_rcon_ok_exec(rcon, "xscore arena Alice")
            if "arena/Alice=510" not in score_v2:
                raise E2EError(f"expected xscore arena Alice -> arena/Alice=510, got {score_v2!r}")

            # --- Transactional rollback on failed reload (missing file) ---
            bad_path_out = assert_rcon_ok_exec(rcon, "xreload arena /nonexistent/broken.so")
            if "Error reloading plugin arena:" not in bad_path_out:
                raise E2EError(f"expected reload error for missing .so, got {bad_path_out!r}")
            plugins_after_missing = assert_rcon_ok_exec(rcon, "xplugins")
            if "arena" not in plugins_after_missing or "reloads=1" not in plugins_after_missing:
                raise E2EError(
                    f"expected arena reloads=1 after failed reload, got {plugins_after_missing!r}"
                )

            # --- Transactional rollback on ABI mismatch ---
            bad_abi_out = assert_rcon_ok_exec(rcon, f"xreload arena {bad_abi_so}")
            if "Error reloading plugin arena:" not in bad_abi_out or "abi" not in bad_abi_out.lower():
                raise E2EError(f"expected ABI mismatch error on bad_abi.so, got {bad_abi_out!r}")
            bob_idx = len(bob.play.system_chats)
            send_command(bob, "tag")
            wait_chat_substr(
                bob,
                "[Arena v2] Bob tagged! +500 (total=500, round=4)",
                start_idx=bob_idx,
                timeout=5.0,
                desc="Bob still runs /tag under rolled-back arena v2",
            )

            # --- Live unload & reload cycle ---
            unload_out = assert_rcon_ok_exec(rcon, "xunload arena")
            if "Unloaded plugin arena" not in unload_out:
                raise E2EError(f"unexpected xunload output: {unload_out!r}")
            plugins_after_unload = assert_rcon_ok_exec(rcon, "xplugins")
            if "arena (tier=B" in plugins_after_unload:
                raise E2EError(f"arena still listed after xunload: {plugins_after_unload!r}")

            load_out = assert_rcon_ok_exec(rcon, f"xload arena {arena_v2_so}")
            if "Loaded plugin arena" not in load_out:
                raise E2EError(f"unexpected xload output: {load_out!r}")
            plugins_after_load = assert_rcon_ok_exec(rcon, "xplugins")
            if "arena" not in plugins_after_load or "tier=B" not in plugins_after_load:
                raise E2EError(f"arena missing after xload: {plugins_after_load!r}")

            # --- Clean shutdown ---
            rcon.exec("stop")
            rcon.close()
            rcon = None
            rc = mp.wait_exit(timeout=10.0)
            if rc != 0:
                raise E2EError(
                    f"expected clean exit code 0 after RCON stop, got {rc}\nstderr:\n{mp.stderr_text()}"
                )
            print(
                "PASS [Suite 3] Live Tier-A + Tier-B + zero-drop /xreload (10->510) "
                "+ rollback + unload/load + clean stop"
            )
        finally:
            if rcon is not None:
                rcon.close()
            if alice is not None:
                alice.close()
            if bob is not None:
                bob.close()
            mp.stop()


# ---------------------------------------------------------------------------
# Suite 4 — Live beichenmc-proxy + Tier-A/B + Live /xreload
# ---------------------------------------------------------------------------


def suite_4_proxy_live_reload(
    server_bin: str,
    proxy_bin: str,
    arena_v1_so: str,
    arena_v2_so: str,
    vanilla_data: Optional[str],
) -> None:
    if not os.path.isfile(proxy_bin):
        raise E2EError(f"proxy binary not found: {proxy_bin}")
    proxy_port = s2.pick_free_loopback_port()

    with tempfile.TemporaryDirectory(prefix="xb_s3_proxy_") as tmp:
        be_dir = os.path.join(tmp, "backend")
        px_dir = os.path.join(tmp, "proxy")
        os.makedirs(be_dir, exist_ok=True)
        os.makedirs(px_dir, exist_ok=True)

        be_mp, be_port, rcon_port, _ = start_xbeichen_s3(
            server_bin,
            be_dir,
            port=0,
            rcon_port=0,
            rcon_password=DEFAULT_RCON_PASSWORD,
            forwarding="modern",
            velocity_secret=DEFAULT_PROXY_SECRET,
            vanilla_data=vanilla_data,
            view_distance=2,
            compression=256,
            accept_eula=True,
            enable_demo_static=True,
            plugins=[("arena", arena_v1_so)],
        )
        px_mp: Optional[s2.ManagedProcess] = None
        client: Optional[s2.MCClient] = None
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

            client = s2.MCClient("127.0.0.1", proxy_port, "Charlie")
            client.complete_login(forwarding_secret=None, timeout=10.0)
            client.complete_configuration(echo_known_packs=True, timeout=10.0)
            client.wait_play_ready(expected_chunks=25, timeout=10.0)

            idx = len(client.play.system_chats)
            send_command(client, "stats")
            wait_chat_substr(
                client,
                "joins=1",
                start_idx=idx,
                timeout=5.0,
                desc="Charlie receives /stats through proxy",
            )

            idx = len(client.play.system_chats)
            send_command(client, "tag")
            wait_chat_substr(
                client,
                "[Arena v1] Charlie tagged! +10 (total=10, round=2)",
                start_idx=idx,
                timeout=5.0,
                desc="Charlie runs /tag v1 through proxy",
            )

            rcon = s2.RconClient("127.0.0.1", rcon_port)
            req_id, resp_id = rcon.auth(DEFAULT_RCON_PASSWORD)
            if resp_id != req_id:
                raise E2EError(f"proxy suite RCON auth failed: resp_id={resp_id}, expected {req_id}")

            idx = len(client.play.system_chats)
            reload_out = assert_rcon_ok_exec(rcon, f"xreload arena {arena_v2_so}")
            if "Reloaded plugin arena (reloads=1)" not in reload_out:
                raise E2EError(f"proxy suite unexpected xreload output: {reload_out!r}")

            wait_chat_substr(
                client,
                "[Arena v2] Hot-reloaded! reloads=1 round=2 players=1 tag_points=500",
                start_idx=idx,
                timeout=5.0,
                desc="Charlie receives v2 hot-reload banner through proxy",
            )

            idx = len(client.play.system_chats)
            send_command(client, "tag")
            wait_chat_substr(
                client,
                "[Arena v2] Charlie tagged! +500 (total=510, round=3)",
                start_idx=idx,
                timeout=5.0,
                desc="Charlie runs /tag v2 through proxy",
            )

            score_out = assert_rcon_ok_exec(rcon, "xscore arena Charlie")
            if "arena/Charlie=510" not in score_out:
                raise E2EError(
                    f"proxy suite expected arena/Charlie=510, got {score_out!r}"
                )

            rcon.exec("stop")
            rcon.close()
            rcon = None
            rc = be_mp.wait_exit(timeout=10.0)
            if rc != 0:
                raise E2EError(
                    f"proxy suite backend exited {rc} after RCON stop\nstderr:\n{be_mp.stderr_text()}"
                )
            px_mp.stop()
            px_mp = None
            print("PASS [Suite 4] Live beichenmc-proxy + Tier-A/B + zero-drop /xreload (10->510)")
        finally:
            if rcon is not None:
                rcon.close()
            if client is not None:
                client.close()
            if px_mp is not None:
                px_mp.stop()
            be_mp.stop()


# ---------------------------------------------------------------------------
# Offline Self-Test (plus live Suite 1 capability-isolation proof)
# ---------------------------------------------------------------------------


def run_self_test() -> None:
    # 1. CLI arg parsing
    parsed = parse_args(["--vanilla-data", "/vd", "--proxy-bin", "/px", "--keep-tmp", "--skip-build"])
    assert parsed.vanilla_data == "/vd"
    assert parsed.proxy_bin == "/px"
    assert parsed.keep_tmp is True
    assert parsed.skip_build is True
    assert parsed.self_test is False

    # 2. v1 -> v2 source patcher
    sample_v1 = (
        'namespace xb_demo_hot\n'
        'pub const TAG_SCORE_DELTA: i64 = 10i64\n'
        'pub const PLUGIN_VERSION_LABEL: str = "v1"\n'
    )
    sample_v2 = patch_hot_plugin_v2(sample_v1)
    assert "TAG_SCORE_DELTA: i64 = 500i64" in sample_v2
    assert 'PLUGIN_VERSION_LABEL: str = "v2"' in sample_v2
    # Idempotence negative check: patching v2 again must fail loudly
    try:
        patch_hot_plugin_v2(sample_v2)
        raise E2EError("patch_hot_plugin_v2 should fail when v1 markers are absent")
    except E2EError:
        pass

    # 3. ChatCommand wire encoding (leading slash stripped)
    raw = encode_chat_command("/tag")
    r = s2.PacketReader(raw)
    assert r.read_str() == "tag" and r.remaining() == 0
    raw2 = encode_chat_command("stats")
    r2 = s2.PacketReader(raw2)
    assert r2.read_str() == "stats" and r2.remaining() == 0

    # 4. Stage 3 CLI command builder
    argv = build_xbeichen_s3_cmd(
        "/tmp/xbeichen",
        "/tmp/work",
        rcon_port=0,
        rcon_password="xbtest",
        enable_demo_static=True,
        plugins=[("arena", "/tmp/arena_v1.so"), ("extra", "/tmp/extra.so")],
    )
    assert "--enable-demo-static" in argv
    assert argv.count("--plugin") == 2
    assert "arena=/tmp/arena_v1.so" in argv
    assert "extra=/tmp/extra.so" in argv
    assert "--rcon-password" in argv and "xbtest" in argv

    # 5. bad_abi.so compilation & symbol check
    with tempfile.TemporaryDirectory(prefix="xb_s3_badabi_") as tmp:
        so = os.path.join(tmp, "bad_abi.so")
        build_bad_abi_so(so)
        syms = check_dylib_exports(so, ("xb_plugin_abi_version", "xb_plugin_on_event"))
        assert "xb_plugin_abi_version" in syms and "xb_plugin_on_event" in syms

    # 6. Suite 1 live negative compile-fail capability isolation proof
    suite_1_capability_isolation()
    print("PASS [self-test] stage3_e2e logic, patcher, ABI fixture & Suite 1 verified")


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="XBeichen Stage 3 Pure-Blood Plugin E2E suite")
    ap.add_argument("--self-test", action="store_true", help="run offline tests + live Suite 1")
    ap.add_argument("--only-cap-tests", action="store_true", help="run only Suite 1 capability tests")
    ap.add_argument("--vanilla-data", default=None, help="optional path to vanilla-data/")
    ap.add_argument("--proxy-bin", default=None, help="optional path to beichenmc-proxy binary")
    ap.add_argument("--keep-tmp", action="store_true", help="keep temp build directory")
    ap.add_argument(
        "--skip-build",
        action="store_true",
        help="reuse pre-built artifacts in --build-dir (or repo build/)",
    )
    ap.add_argument(
        "--build-dir",
        default=None,
        help="directory for built xbeichen and plugin .so artifacts",
    )
    return ap.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        run_self_test()
        return 0
    if args.only_cap_tests:
        suite_1_capability_isolation()
        return 0

    vanilla_data = args.vanilla_data
    if vanilla_data is None and os.path.isdir(s2.DEFAULT_VANILLA_DATA):
        vanilla_data = s2.DEFAULT_VANILLA_DATA

    suite_1_capability_isolation()

    tmp_obj: Optional[tempfile.TemporaryDirectory[str]] = None
    try:
        if args.build_dir:
            build_dir = os.path.abspath(args.build_dir)
        elif args.skip_build:
            build_dir = os.path.join(REPO_ROOT, "build")
        elif args.keep_tmp:
            build_dir = tempfile.mkdtemp(prefix="xb_s3_build_")
            print(f"[tmp] keeping build artifacts in {build_dir}")
        else:
            tmp_obj = tempfile.TemporaryDirectory(prefix="xb_s3_build_")
            build_dir = tmp_obj.name

        if args.skip_build:
            server_bin = os.path.join(build_dir, "xbeichen")
            arena_v1_so = os.path.join(build_dir, "arena_v1.so")
            arena_v2_so = os.path.join(build_dir, "arena_v2.so")
            bad_abi_so = os.path.join(build_dir, "bad_abi.so")
            for p in (server_bin, arena_v1_so, arena_v2_so, bad_abi_so):
                if not os.path.isfile(p):
                    raise E2EError(f"--skip-build requested but missing artifact: {p}")
            check_dylib_exports(arena_v1_so, ("xb_plugin_on_event",))
            check_dylib_exports(arena_v2_so, ("xb_plugin_on_event",))
            check_dylib_exports(bad_abi_so, ("xb_plugin_abi_version", "xb_plugin_on_event"))
            print(f"[build] reusing artifacts from {build_dir}")
        else:
            server_bin, arena_v1_so, arena_v2_so, bad_abi_so = suite_2_build_artifacts(build_dir)

        suite_3_live_plugins_and_hot_reload(
            server_bin, arena_v1_so, arena_v2_so, bad_abi_so, vanilla_data
        )

        if args.proxy_bin:
            suite_4_proxy_live_reload(
                server_bin, args.proxy_bin, arena_v1_so, arena_v2_so, vanilla_data
            )
        else:
            print("SKIP [Suite 4] --proxy-bin not provided")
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
