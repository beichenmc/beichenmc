#!/usr/bin/env python3
"""Finite parent-run CLI regression harness for D5-ACCESS-STOP-01.

Exercises:
  1. Packaged 14-plugin extended access workload on local loopback:
     verifies all 14 .so plugins are mapped in process via /proc/<pid>/maps,
     runs repeated RCON op/deop cycles and access probes, issues graceful
     RCON stop, and performs a cold reboot (boot 2) on persistent --work state.
  2. Strict invalid-plugin bind sampler:
     uses the exact same valid server.toml schema with a deliberately invalid
     .so stub, verifies the server fails closed on plugin load (not a config
     parse error) without leaving a lingering game or RCON listener.

Safety boundaries:
  - Requires explicit --eula-accepted (operator prerequisite).
  - Persistent --work path required (refuses /tmp).
  - Loopback 127.0.0.1 only, ports strictly restricted to 24000-24999.
  - online_mode = false, forwarding = "none", no real users or external services.
  - RCON password kept strictly in 0600 server.toml (never argv, env, or receipt).
  - Bounded timeouts and PGID-scoped TERM/KILL cleanup with child reaping.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import secrets
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tarfile
import time
import zipfile
from pathlib import Path
from typing import Any

LOOPBACK = "127.0.0.1"
PORT_MIN = 24000
PORT_MAX = 24999
DEFAULT_PORT = 24200
DEFAULT_CYCLES = 6
DEFAULT_PLUGIN_COUNT = 14
DEFAULT_ACTOR = "ParityActorA"
DEFAULT_THREADS = 2

RCON_AUTH = 3
RCON_AUTH_RESPONSE = 2
RCON_EXEC = 2
RCON_RESPONSE = 0
RCON_MIN_LEN = 10
RCON_MAX_LEN = 4110

READY_RE = re.compile(r"\bREADY\s+port=(\d+)\s+rcon_port=(\d+)")
CONFIG_ERR_RE = re.compile(
    r"(server\.toml|unknown forwarding mode|invalid config|parse error|expected integer|must be a table|must be a string)",
    re.IGNORECASE,
)
PLUGIN_ERR_RE = re.compile(
    r"(plugin|dlopen|invalid elf|failed to load|abi|hot_plugin|bad magic)",
    re.IGNORECASE,
)


class HarnessError(RuntimeError):
    pass


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(65536)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def redact(text: str | None, secret: str, limit: int = 512) -> str | None:
    if text is None:
        return None
    out = text.replace(secret, "<redacted>") if secret else text
    if len(out) > limit:
        out = out[:limit] + "...<truncated>"
    return out


def validate_port(port: int, label: str) -> int:
    if not (PORT_MIN <= port <= PORT_MAX):
        raise HarnessError(f"{label} {port} outside allowed range {PORT_MIN}-{PORT_MAX}")
    return port


def validate_work_dir(raw: str) -> Path:
    work = Path(raw).expanduser().resolve()
    if str(work) == "/tmp" or str(work).startswith("/tmp/"):
        raise HarnessError("--work must be a persistent path outside /tmp")
    return work


def _safe_extract_tar(archive: Path, dest: Path) -> None:
    dest_resolved = dest.resolve()
    with tarfile.open(archive, "r:*") as tf:
        for member in tf.getmembers():
            if member.issym() or member.islnk():
                raise HarnessError(f"archive contains disallowed link: {member.name}")
            target = (dest_resolved / member.name).resolve()
            if target != dest_resolved and dest_resolved not in target.parents:
                raise HarnessError(f"archive path traversal rejected: {member.name}")
        tf.extractall(dest_resolved)


def _safe_extract_zip(archive: Path, dest: Path) -> None:
    dest_resolved = dest.resolve()
    with zipfile.ZipFile(archive, "r") as zf:
        for info in zf.infolist():
            mode = (info.external_attr >> 16) & 0o170000
            if mode == 0o120000:
                raise HarnessError(f"archive contains disallowed symlink: {info.filename}")
            target = (dest_resolved / info.filename).resolve()
            if target != dest_resolved and dest_resolved not in target.parents:
                raise HarnessError(f"archive path traversal rejected: {info.filename}")
        zf.extractall(dest_resolved)


def extract_archive(archive: Path, dest: Path) -> Path:
    if dest.exists():
        shutil.rmtree(dest)
    dest.mkdir(parents=True, mode=0o700)
    name = archive.name.lower()
    if name.endswith((".tar.gz", ".tgz", ".tar.xz", ".tar.bz2", ".tar")):
        _safe_extract_tar(archive, dest)
    elif name.endswith(".zip"):
        _safe_extract_zip(archive, dest)
    else:
        raise HarnessError(f"unsupported archive format: {archive.name}")
    for cand in [dest, *sorted(p for p in dest.iterdir() if p.is_dir())]:
        exe = cand / "xbeichen"
        if exe.is_file() and os.access(exe, os.X_OK):
            return cand
    for exe in dest.rglob("xbeichen"):
        if exe.is_file() and os.access(exe, os.X_OK):
            return exe.parent
    raise HarnessError("executable 'xbeichen' not found in archive")


def port_in_use(port: int) -> bool:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.settimeout(0.25)
    try:
        return sock.connect_ex((LOOPBACK, port)) == 0
    finally:
        sock.close()


def _rcon_pack(req_id: int, kind: int, body: str) -> bytes:
    payload = body.encode("utf-8") + b"\x00\x00"
    length = 4 + 4 + len(payload)
    return struct.pack("<iii", length, req_id, kind) + payload


def _rcon_recv_exact(sock: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("RCON EOF")
        buf.extend(chunk)
    return bytes(buf)


def _rcon_recv_packet(sock: socket.socket) -> tuple[int, int, str]:
    (length,) = struct.unpack("<i", _rcon_recv_exact(sock, 4))
    if not (RCON_MIN_LEN <= length <= RCON_MAX_LEN):
        raise ValueError(f"bad RCON packet length: {length}")
    raw = _rcon_recv_exact(sock, length)
    req_id, kind = struct.unpack("<ii", raw[:8])
    body = raw[8:-2].decode("utf-8", errors="replace")
    return req_id, kind, body


def rcon_command(port: int, password: str, cmd: str, timeout_s: float) -> tuple[bool, str | None, str | None, float]:
    t0 = time.monotonic()
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.settimeout(timeout_s)
    try:
        sock.connect((LOOPBACK, port))
        sock.sendall(_rcon_pack(1, RCON_AUTH, password))
        auth_id, auth_kind, _ = _rcon_recv_packet(sock)
        if auth_kind != RCON_AUTH_RESPONSE or auth_id != 1:
            return False, None, f"auth_rejected(id={auth_id},kind={auth_kind})", round(time.monotonic() - t0, 4)
        sock.sendall(_rcon_pack(2, RCON_EXEC, cmd))
        resp_id, resp_kind, body = _rcon_recv_packet(sock)
        if resp_kind != RCON_RESPONSE or resp_id != 2:
            return False, body, f"unexpected_response(id={resp_id},kind={resp_kind})", round(time.monotonic() - t0, 4)
        return True, body, None, round(time.monotonic() - t0, 4)
    except Exception as exc:
        return False, None, f"{type(exc).__name__}: {exc}", round(time.monotonic() - t0, 4)
    finally:
        sock.close()


def _write_private(path: Path, text: str) -> None:
    path.write_text(text, encoding="utf-8")
    os.chmod(path, 0o600)


def write_server_config(
    server_root: Path,
    game_port: int,
    rcon_port: int,
    rcon_password: str,
) -> dict[str, str]:
    """Writes a schema-valid server.toml matching pkg/xb_config/config.blood."""
    server_root.mkdir(parents=True, exist_ok=True, mode=0o700)
    eula_path = server_root / "eula.txt"
    _write_private(eula_path, "eula=true\n")

    toml_text = (
        f'bind = "{LOOPBACK}"\n'
        f"port = {game_port}\n"
        f"online_mode = false\n"
        f'forwarding = "none"\n'
        f"white_list = false\n"
        f"view_distance = 3\n"
        f"simulation_distance = 3\n"
        f"spawn_protection = 0\n"
        f'world_dir = "world"\n'
        f'level_type = "flat"\n'
        f"level_seed = 42\n"
        f'plugins_dir = "plugins"\n'
        f"\n[rcon]\n"
        f"enabled = true\n"
        f'bind = "{LOOPBACK}"\n'
        f"port = {rcon_port}\n"
        f'password = "{rcon_password}"\n'
        f"\n[native_plugins]\n"
        f"enabled = false\n"
        f"addons = []\n"
    )
    toml_path = server_root / "server.toml"
    _write_private(toml_path, toml_text)

    ops_path = server_root / "ops.json"
    if not ops_path.exists():
        _write_private(ops_path, "[]\n")

    return {
        "server.toml": sha256_file(toml_path),
        "eula.txt": sha256_file(eula_path),
    }


def _scrubbed_env(server_root: Path, secret: str) -> dict[str, str]:
    env = {
        "BEICHEN_DISABLE_UPDATE_CHECK": "1",
        "BLOOD_THREADS": str(DEFAULT_THREADS),
        "HOME": str(server_root),
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "TMPDIR": str(server_root),
    }
    if any(secret in k or secret in v for k, v in env.items()):
        raise HarnessError("RCON secret leaked into env")
    return env


def _pgid_alive_pids(pgid: int) -> list[int]:
    alive: list[int] = []
    proc_root = Path("/proc")
    if not proc_root.is_dir():
        return alive
    for entry in proc_root.iterdir():
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        try:
            stat_text = (entry / "stat").read_text(encoding="utf-8", errors="ignore")
            rparen = stat_text.rfind(")")
            fields = stat_text[rparen + 2 :].split()
            state = fields[0]
            pgrp = int(fields[2])
            if pgrp == pgid and state != "Z":
                alive.append(pid)
        except Exception:
            continue
    return sorted(alive)


def _wait_group_exit(proc: subprocess.Popen[str], pgid: int, timeout_s: float) -> bool:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        proc.poll()
        if proc.returncode is not None and not _pgid_alive_pids(pgid):
            return True
        time.sleep(0.05)
    proc.poll()
    return proc.returncode is not None and not _pgid_alive_pids(pgid)


def verify_loaded_plugins_in_proc(
    pgid: int,
    plugins_dir: Path,
    expected_artifacts: dict[str, dict[str, Any]],
) -> dict[str, Any]:
    """Verifies every expected .so plugin is mapped non-deleted from plugins_dir."""
    pids = _pgid_alive_pids(pgid)
    dir_resolved = plugins_dir.resolve()
    mapped: dict[str, dict[str, Any]] = {}
    deleted_paths: list[str] = []
    inode_mismatches: list[str] = []
    read_errors: list[str] = []

    for pid in pids:
        maps_path = Path(f"/proc/{pid}/maps")
        try:
            lines = maps_path.read_text(encoding="utf-8", errors="replace").splitlines()
        except Exception as exc:
            read_errors.append(f"pid {pid}: {type(exc).__name__}")
            continue
        for line in lines:
            parts = line.split(None, 5)
            if len(parts) < 6:
                continue
            dev_hex = parts[3]
            try:
                inode = int(parts[4])
            except ValueError:
                continue
            raw_path = parts[5].strip()
            deleted = raw_path.endswith(" (deleted)")
            clean_path = raw_path[:-10] if deleted else raw_path
            if not clean_path.endswith(".so"):
                continue
            p = Path(clean_path)
            if p.parent.resolve() != dir_resolved:
                continue
            if deleted:
                deleted_paths.append(p.name)
            entry = mapped.get(p.name)
            if entry is None:
                mapped[p.name] = {
                    "pid": pid,
                    "dev_hex": dev_hex,
                    "inode": inode,
                    "deleted": deleted,
                }
            if p.name in expected_artifacts:
                exp = expected_artifacts[p.name]
                if exp["inode"] != inode or exp["dev_hex"] != dev_hex:
                    if p.name not in inode_mismatches:
                        inode_mismatches.append(p.name)

    expected_names = sorted(expected_artifacts.keys())
    missing = sorted(name for name in expected_names if name not in mapped)
    unexpected = sorted(name for name in mapped if name not in expected_artifacts)
    deleted_unique = sorted(set(deleted_paths))
    plugin_so_ok = (
        bool(pids)
        and not read_errors
        and not missing
        and not unexpected
        and not deleted_unique
        and not inode_mismatches
        and len(mapped) == len(expected_names)
    )
    return {
        "pids_scanned": pids,
        "expected_count": len(expected_names),
        "mapped_count": len(mapped),
        "missing_plugin_sos": missing,
        "unexpected_plugin_sos": unexpected,
        "deleted_so_paths": deleted_unique,
        "inode_mismatches": sorted(inode_mismatches),
        "read_errors": read_errors,
        "plugin_so_ok": plugin_so_ok,
    }


def shutdown_server(
    proc: subprocess.Popen[str],
    pgid: int,
    rcon_port: int,
    secret: str,
    rcon_timeout: float,
    stop_timeout: float,
    term_timeout: float,
    kill_timeout: float,
) -> dict[str, Any]:
    t0 = time.monotonic()
    info: dict[str, Any] = {
        "stop_attempted": False,
        "stop_ok": False,
        "stop_reply": None,
        "stop_error": None,
        "exited_after_stop": False,
        "forced_term": False,
        "forced_kill": False,
        "leader_exit_code": None,
        "surviving_group_pids": [],
    }
    pgid_guard_ok = pgid == proc.pid and pgid != os.getpgrp()
    info["pgid_guard_ok"] = pgid_guard_ok

    if proc.poll() is None:
        info["stop_attempted"] = True
        ok, reply, err, _ = rcon_command(rcon_port, secret, "stop", rcon_timeout)
        info["stop_ok"] = ok
        info["stop_reply"] = redact(reply, secret)
        info["stop_error"] = redact(err, secret)
        info["exited_after_stop"] = _wait_group_exit(proc, pgid, stop_timeout)

    if pgid_guard_ok:
        if proc.poll() is None or _pgid_alive_pids(pgid):
            info["forced_term"] = True
            try:
                os.killpg(pgid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            _wait_group_exit(proc, pgid, term_timeout)
        if proc.poll() is None or _pgid_alive_pids(pgid):
            info["forced_kill"] = True
            try:
                os.killpg(pgid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            _wait_group_exit(proc, pgid, kill_timeout)

    try:
        info["leader_exit_code"] = proc.wait(timeout=1.0)
    except subprocess.TimeoutExpired:
        info["leader_exit_code"] = proc.poll()
    info["surviving_group_pids"] = _pgid_alive_pids(pgid)
    info["shutdown_elapsed_s"] = round(time.monotonic() - t0, 4)
    return info


def stage_plugins(archive_root: Path, dest_plugins: Path, expected_count: int) -> dict[str, Any]:
    src = archive_root / "plugins"
    if dest_plugins.exists():
        shutil.rmtree(dest_plugins)
    dest_plugins.mkdir(parents=True, mode=0o700)
    artifacts: dict[str, dict[str, Any]] = {}
    if src.is_dir():
        for entry in sorted(src.iterdir()):
            if entry.is_file() and entry.suffix == ".so":
                target = dest_plugins / entry.name
                shutil.copy2(entry, target)
                os.chmod(target, 0o700)
                st = os.lstat(target)
                artifacts[entry.name] = {
                    "sha256": sha256_file(target),
                    "size_bytes": int(st.st_size),
                    "dev_hex": f"{os.major(st.st_dev):02x}:{os.minor(st.st_dev):02x}",
                    "inode": int(st.st_ino),
                }
    return {
        "source_dir_present": src.is_dir(),
        "count": len(artifacts),
        "expected_count": expected_count,
        "count_ok": len(artifacts) == expected_count,
        "artifacts": artifacts,
    }


def build_launch_argv(
    exe: Path,
    server_root: Path,
    vanilla_data: Path,
    plugins_dir: Path,
) -> list[str]:
    """Builds argv matching real apps/xbeichen/main.blood flags."""
    return [
        str(exe),
        "--config",
        str(server_root / "server.toml"),
        "--work-dir",
        str(server_root),
        "--vanilla-data",
        str(vanilla_data),
        "--world-dir",
        str(server_root / "world"),
        "--threads",
        str(DEFAULT_THREADS),
        "--generator",
        "flat",
        "--seed",
        "42",
        "--view-distance",
        "3",
        "--simulation-distance",
        "3",
        "--plugin-dir",
        str(plugins_dir),
    ]


def wait_for_ready(
    proc: subprocess.Popen[str],
    log_path: Path,
    timeout_s: float,
    secret: str,
) -> tuple[bool, int | None, int | None, str | None]:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            return False, None, None, f"exited_before_ready(code={proc.returncode})"
        if log_path.is_file():
            text = log_path.read_text(encoding="utf-8", errors="replace")
            m = READY_RE.search(text)
            if m:
                return True, int(m.group(1)), int(m.group(2)), None
        time.sleep(0.1)
    return False, None, None, redact("ready_timeout", secret)


def run_access_boot(
    *,
    boot: int,
    exe: Path,
    server_root: Path,
    vanilla_data: Path,
    plugins_dir: Path,
    expected_artifacts: dict[str, dict[str, Any]],
    game_port: int,
    rcon_port: int,
    secret: str,
    actor: str,
    cycles: int,
    boot_timeout: float,
    rcon_timeout: float,
    stop_timeout: float,
    term_timeout: float,
    kill_timeout: float,
) -> dict[str, Any]:
    if port_in_use(game_port) or port_in_use(rcon_port):
        raise HarnessError(f"port already in use before boot {boot}: {game_port}/{rcon_port}")

    cfg_hashes = write_server_config(server_root, game_port, rcon_port, secret)
    argv = build_launch_argv(exe, server_root, vanilla_data, plugins_dir)
    if any(secret in a for a in argv):
        raise HarnessError("RCON secret leaked into argv")
    env = _scrubbed_env(server_root, secret)
    log_path = server_root / f"boot{boot}.log"

    rec: dict[str, Any] = {
        "boot": boot,
        "config_sha256": cfg_hashes,
        "ports": {"game": game_port, "rcon": rcon_port},
        "password_in_argv": False,
        "password_in_env": False,
        "plugin_maps_at_ready": None,
        "commands": [],
        "ready": False,
        "ready_error": None,
        "shutdown": None,
        "listeners_clean_after": False,
        "status": "pending",
        "ok": False,
    }

    with log_path.open("w", encoding="utf-8") as log_fh:
        proc = subprocess.Popen(
            argv,
            cwd=str(server_root),
            env=env,
            stdout=log_fh,
            stderr=subprocess.STDOUT,
            text=True,
            start_new_session=True,
        )
        pgid = proc.pid
        try:
            ready, actual_game, actual_rcon, ready_err = wait_for_ready(proc, log_path, boot_timeout, secret)
            rec["ready"] = ready
            rec["ready_error"] = ready_err
            if ready and actual_rcon == rcon_port and actual_game == game_port:
                rec["plugin_maps_at_ready"] = verify_loaded_plugins_in_proc(
                    pgid, plugins_dir, expected_artifacts
                )
                probes = ["list", "lp info", f"vanish on {actor}"]
                for i in range(cycles):
                    probes.append(f"op {actor}" if i % 2 == 0 else f"deop {actor}")
                probes.append(f"op {actor}")
                for cmd in probes:
                    ok, reply, err, elapsed = rcon_command(rcon_port, secret, cmd, rcon_timeout)
                    rec["commands"].append(
                        {
                            "command": cmd,
                            "ok": ok,
                            "reply": redact(reply, secret, limit=240),
                            "error": redact(err, secret, limit=240),
                            "elapsed_s": elapsed,
                        }
                    )
        finally:
            rec["shutdown"] = shutdown_server(
                proc, pgid, rcon_port, secret, rcon_timeout, stop_timeout, term_timeout, kill_timeout
            )

    rec["listeners_clean_after"] = (not port_in_use(game_port)) and (not port_in_use(rcon_port))
    sh = rec["shutdown"]
    pm = rec["plugin_maps_at_ready"]
    plugins_ok = pm is not None and bool(pm["plugin_so_ok"])
    cmds_ok = bool(rec["commands"]) and all(c["ok"] for c in rec["commands"])
    clean_stop = (
        sh["stop_ok"]
        and sh["exited_after_stop"]
        and not sh["forced_term"]
        and not sh["forced_kill"]
        and sh["leader_exit_code"] == 0
        and not sh["surviving_group_pids"]
        and rec["listeners_clean_after"]
    )
    if not rec["ready"]:
        rec["status"] = "failed_ready"
    elif not plugins_ok:
        rec["status"] = "failed_plugin_maps"
    elif not cmds_ok:
        rec["status"] = "failed_rcon_commands"
    elif not clean_stop:
        rec["status"] = "failed_graceful_stop"
    else:
        rec["status"] = "ok"
    rec["ok"] = rec["status"] == "ok"
    return rec


def _classify_invalid_plugin_sample(
    *,
    exited_on_own: bool,
    exit_code: int | None,
    log_text: str,
    listeners_clean: bool,
    surviving: list[int],
) -> tuple[str, bool]:
    if not exited_on_own:
        return "timed_out", False
    if READY_RE.search(log_text):
        return "unexpected_ready", False
    if exit_code != 1:
        return "unexpected_exit_code", False
    if CONFIG_ERR_RE.search(log_text):
        return "config_parse_error", False
    if not listeners_clean or surviving:
        return "dirty_teardown", False
    if PLUGIN_ERR_RE.search(log_text) and "invalid_probe" in log_text:
        return "rejected_plugin", True
    return "unexpected_exit", False


def run_invalid_plugin_sampler(
    *,
    exe: Path,
    sample_root: Path,
    vanilla_data: Path,
    game_port: int,
    rcon_port: int,
    secret: str,
    boot_timeout: float,
    term_timeout: float,
    kill_timeout: float,
) -> dict[str, Any]:
    if port_in_use(game_port) or port_in_use(rcon_port):
        raise HarnessError(f"port already in use before invalid-plugin sample: {game_port}/{rcon_port}")
    if sample_root.exists():
        raise HarnessError("invalid-plugin sampler requires a fresh root")
    bad_plugins = sample_root / "plugins"
    bad_plugins.mkdir(parents=True, mode=0o700)
    _write_private(bad_plugins / "invalid_probe.so", "NOT_A_VALID_ELF_PLUGIN\n")

    write_server_config(sample_root, game_port, rcon_port, secret)
    argv = build_launch_argv(exe, sample_root, vanilla_data, bad_plugins)
    if any(secret in a for a in argv):
        raise HarnessError("RCON secret leaked into argv")
    env = _scrubbed_env(sample_root, secret)
    log_path = sample_root / "invalid_plugin.log"

    t0 = time.monotonic()
    # Reserve both ports throughout startup. Even a bind too short to sample
    # would fail before the expected invalid-plugin diagnostic.
    with socket.socket() as game, socket.socket() as rcon, log_path.open("w", encoding="utf-8") as log_fh:
        game.bind((LOOPBACK, game_port))
        rcon.bind((LOOPBACK, rcon_port))
        proc = subprocess.Popen(
            argv,
            cwd=str(sample_root),
            env=env,
            stdout=log_fh,
            stderr=subprocess.STDOUT,
            text=True,
            start_new_session=True,
        )
        pgid = proc.pid
        pgid_guard_ok = pgid == proc.pid and pgid != os.getpgrp()
        exited_on_own = _wait_group_exit(proc, pgid, min(boot_timeout, 10.0))
        forced_term = False
        forced_kill = False
        if not exited_on_own and pgid_guard_ok:
            forced_term = True
            try:
                os.killpg(pgid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            if not _wait_group_exit(proc, pgid, term_timeout):
                forced_kill = True
                try:
                    os.killpg(pgid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                _wait_group_exit(proc, pgid, kill_timeout)
        try:
            exit_code = proc.wait(timeout=1.0)
        except subprocess.TimeoutExpired:
            exit_code = proc.poll()
        surviving = _pgid_alive_pids(pgid)

    listeners_clean = (not port_in_use(game_port)) and (not port_in_use(rcon_port))
    full_log = log_path.read_text(encoding="utf-8", errors="replace") if log_path.is_file() else ""
    status, ok = _classify_invalid_plugin_sample(
        exited_on_own=exited_on_own,
        exit_code=exit_code,
        log_text=full_log,
        listeners_clean=listeners_clean,
        surviving=surviving,
    )
    return {
        "ports": {"game": game_port, "rcon": rcon_port},
        "password_in_argv": False,
        "password_in_env": False,
        "exited_on_own": exited_on_own,
        "exit_code": exit_code,
        "forced_term": forced_term,
        "forced_kill": forced_kill,
        "surviving_group_pids": surviving,
        "listeners_clean_after": listeners_clean,
        "elapsed_s": round(time.monotonic() - t0, 4),
        "log_tail": redact(full_log[-512:], secret) or "",
        "status": status,
        "ok": ok,
    }


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Finite loopback regression harness for D5-ACCESS-STOP-01 (no execution during edit).",
        formatter_class=argparse.ArgumentDefaultsHelpFormatter,
    )
    p.add_argument("--work", required=True, help="Persistent working directory (must be outside /tmp).")
    p.add_argument("--archive", required=True, help="Packaged XBeichen release archive (.tar.gz/.tgz/.zip).")
    p.add_argument("--vanilla-data", required=True, help="Externally extracted Vanilla 26.4 data directory.")
    p.add_argument(
        "--eula-accepted",
        action="store_true",
        help="Explicit operator prerequisite confirming Minecraft EULA acceptance for local testing.",
    )
    p.add_argument("--port", type=int, default=DEFAULT_PORT, help="Loopback game port (24000-24999).")
    p.add_argument("--rcon-port", type=int, default=None, help="Loopback RCON port (24000-24999; default port+1).")
    p.add_argument("--cycles", type=int, default=DEFAULT_CYCLES, help="Repeated op/deop RCON cycles (1-64).")
    p.add_argument("--plugin-count", type=int, default=DEFAULT_PLUGIN_COUNT, help="Exact expected packaged .so count.")
    p.add_argument("--actor", default=DEFAULT_ACTOR, help="Synthetic offline actor name (no real users).")
    p.add_argument("--boot-timeout", type=float, default=25.0, help="Seconds to wait for READY.")
    p.add_argument("--rcon-timeout", type=float, default=5.0, help="Seconds per RCON request.")
    p.add_argument("--stop-timeout", type=float, default=15.0, help="Seconds to wait for clean exit after stop.")
    p.add_argument("--term-timeout", type=float, default=8.0, help="Seconds to wait after SIGTERM.")
    p.add_argument("--kill-timeout", type=float, default=5.0, help="Seconds to wait after SIGKILL.")
    return p.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    if not args.eula_accepted:
        print("error: explicit operator --eula-accepted prerequisite required", file=sys.stderr)
        return 2

    work = validate_work_dir(args.work)
    archive = Path(args.archive).expanduser().resolve()
    vanilla_data = Path(args.vanilla_data).expanduser().resolve()
    if not archive.is_file():
        print(f"error: archive not found: {archive}", file=sys.stderr)
        return 2
    if not vanilla_data.is_dir():
        print(f"error: vanilla-data directory not found: {vanilla_data}", file=sys.stderr)
        return 2
    if not (1 <= args.cycles <= 64):
        print("error: --cycles must be in 1..64", file=sys.stderr)
        return 2

    game_port = validate_port(args.port, "--port")
    rcon_port = validate_port(args.rcon_port if args.rcon_port is not None else game_port + 1, "--rcon-port")
    invalid_game_port = validate_port(game_port + 2 if rcon_port == game_port + 1 else game_port + 1, "invalid_game_port")
    invalid_rcon_port = validate_port(invalid_game_port + 1, "invalid_rcon_port")
    if len({game_port, rcon_port, invalid_game_port, invalid_rcon_port}) != 4:
        raise HarnessError("allocated loopback ports must be distinct")

    work.mkdir(parents=True, exist_ok=False, mode=0o700)
    secret = secrets.token_urlsafe(24)

    extract_dir = work / "pkg"
    exe_root = extract_archive(archive, extract_dir)
    exe = exe_root / "xbeichen"

    server_root = work / "server"
    plugins_dir = server_root / "plugins"
    plugin_info = stage_plugins(exe_root, plugins_dir, args.plugin_count)

    boot1 = run_access_boot(
        boot=1,
        exe=exe,
        server_root=server_root,
        vanilla_data=vanilla_data,
        plugins_dir=plugins_dir,
        expected_artifacts=plugin_info["artifacts"],
        game_port=game_port,
        rcon_port=rcon_port,
        secret=secret,
        actor=args.actor,
        cycles=args.cycles,
        boot_timeout=args.boot_timeout,
        rcon_timeout=args.rcon_timeout,
        stop_timeout=args.stop_timeout,
        term_timeout=args.term_timeout,
        kill_timeout=args.kill_timeout,
    )

    boot2: dict[str, Any] | None = None
    if boot1["ok"]:
        boot2 = run_access_boot(
            boot=2,
            exe=exe,
            server_root=server_root,
            vanilla_data=vanilla_data,
            plugins_dir=plugins_dir,
            expected_artifacts=plugin_info["artifacts"],
            game_port=game_port,
            rcon_port=rcon_port,
            secret=secret,
            actor=args.actor,
            cycles=2,
            boot_timeout=args.boot_timeout,
            rcon_timeout=args.rcon_timeout,
            stop_timeout=args.stop_timeout,
            term_timeout=args.term_timeout,
            kill_timeout=args.kill_timeout,
        )

    invalid_sample = run_invalid_plugin_sampler(
        exe=exe,
        sample_root=work / "invalid-plugin",
        vanilla_data=vanilla_data,
        game_port=invalid_game_port,
        rcon_port=invalid_rcon_port,
        secret=secret,
        boot_timeout=args.boot_timeout,
        term_timeout=args.term_timeout,
        kill_timeout=args.kill_timeout,
    )

    receipt: dict[str, Any] = {
        "incident": "D5-ACCESS-STOP-01",
        "archive_sha256": sha256_file(archive),
        "bind": LOOPBACK,
        "password_in_receipt": False,
        "plugins": plugin_info,
        "boot1": boot1,
        "boot2": boot2,
        "invalid_plugin_sample": invalid_sample,
        "overall_ok": bool(
            plugin_info["count_ok"]
            and boot1["ok"]
            and boot2 is not None
            and boot2["ok"]
            and invalid_sample["ok"]
        ),
    }
    serialized = json.dumps(receipt, indent=2, sort_keys=True) + "\n"
    if secret in serialized:
        raise HarnessError("RCON secret leaked into receipt")
    receipt_path = work / "receipt.json"
    _write_private(receipt_path, serialized)
    print(f"receipt={receipt_path} overall_ok={receipt['overall_ok']}")
    return 0 if receipt["overall_ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
