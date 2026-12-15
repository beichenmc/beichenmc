#!/usr/bin/env python3
"""Beta bug-report sidecar for BeichenMC SMP (Stage 4).

Polls the opt-in engine facility over Source RCON (`/bugreports take`),
attaches the last 200 ticks of server logs to every report, redacts
secrets/IPs, and emits one JSON object per line.

The engine side does no file I/O: players run `/bug <note>` in game
(requires BEICHEN_BUG_REPORTS=1 in the server environment, restart to
apply), the report waits in a bounded in-memory queue, and this sidecar
is the only component that reads the log file or writes report files.

Usage:
  python3 tools/smp/bug_sidecar.py check  --host 127.0.0.1 --port 25575
  python3 tools/smp/bug_sidecar.py collect --log logs/latest.log --out bug-reports.jsonl

The RCON password is read from --password-env (default
BEICHEN_RCON_PASSWORD); --password exists for one-off manual runs only.
Stdlib only. See tools/smp/bug.md for the full contract.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import re
import socket
import struct
import sys
import time
from datetime import datetime, timezone

TYPE_AUTH = 3
TYPE_RESPONSE = 0
TYPE_COMMAND = 2
AUTH_RESPONSE = 2

LOG_TAIL_BYTES = 4 * 1024 * 1024
MAX_LOG_LINES = 500
MAX_LOG_LINE_CHARS = 300

_TS_RE = re.compile(r"^(\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)")
_IP_RE = re.compile(r"\b(?:\d{1,3}\.){3}\d{1,3}(?::\d+)?\b")
_SECRET_RE = re.compile(r"(?i)\b(password|passwd|token|secret|api[-_]?key)\b(\s*[:=]\s*)(\S+)")


class RconError(RuntimeError):
    pass


def _parse_ts_ms(line: str, end_ms: int) -> int | None:
    # Native console timestamps are local [HH:MM:SS]. Anchor them to the
    # report date on the same host, including a window crossing midnight.
    clock = re.match(r"^\[(\d\d):(\d\d):(\d\d)\]", line)
    if clock:
        h, m, s = map(int, clock.groups())
        local = datetime.fromtimestamp(end_ms / 1000)
        candidate = int(local.replace(hour=h, minute=m, second=s, microsecond=0).timestamp()) * 1000
        return candidate - 86_400_000 if candidate > end_ms + 43_200_000 else candidate
    m = _TS_RE.match(line)
    if not m:
        return None
    raw = m.group(1).replace(" ", "T", 1)
    if raw.endswith("Z"):
        raw = raw[:-1] + "+00:00"
    # fromisoformat wants a colon in +/-HH:MM offsets.
    m2 = re.search(r"([+-]\d{2})(\d{2})$", raw)
    if m2 and ":" not in raw[m2.start():]:
        raw = raw[: m2.start()] + m2.group(1) + ":" + m2.group(2)
    try:
        dt = datetime.fromisoformat(raw)
    except ValueError:
        return None
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=timezone.utc)
    return int(dt.timestamp() * 1000)


def _redact(line: str) -> str:
    line = _SECRET_RE.sub(r"\1\2<redacted>", line)
    line = _IP_RE.sub("<ip>", line)
    return line[:MAX_LOG_LINE_CHARS]


def log_window(path: str, start_ms: int, end_ms: int) -> list[str]:
    """Log lines whose timestamp falls in [start_ms, end_ms] (continuation
    lines without a timestamp ride along with the previous line)."""
    try:
        size = os.path.getsize(path)
        with open(path, "rb") as fh:
            if size > LOG_TAIL_BYTES:
                fh.seek(size - LOG_TAIL_BYTES)
                fh.readline()  # drop the partial first line
            text = fh.read().decode("utf-8", errors="replace")
    except OSError as exc:
        raise RconError(f"cannot read log {path}: {exc}") from exc
    out: list[str] = []
    in_window = False
    for line in text.splitlines():
        ts = _parse_ts_ms(line, end_ms)
        if ts is not None:
            # Console output has second precision; include the first partial second.
            in_window = (start_ms // 1000 * 1000 if line.startswith("[") else start_ms) <= ts <= end_ms
        if in_window:
            out.append(_redact(line.rstrip()))
    return out[-MAX_LOG_LINES:]


class Rcon:
    """Minimal Source RCON client with sentinel-framed multi-part replies.

    The server splits long replies into several same-id frames with no
    terminator packet, so every command is followed by a cheap sentinel
    command (`bugreports status`, a single line); the server answers
    strictly in order per connection, so when the sentinel's frame
    arrives the command's reply is complete.
    """

    def __init__(self, host: str, port: int, password: str, timeout: float = 15.0):
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        self.buf = bytearray()
        self.next_id = 1
        self._auth(password)

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass

    def _send(self, req_id: int, req_type: int, payload: str) -> None:
        body = payload.encode("utf-8")
        frame = struct.pack("<iii", len(body) + 10, req_id, req_type) + body + b"\x00\x00"
        self.sock.sendall(frame)

    def _read_frame(self) -> tuple[int, int, str]:
        while True:
            if len(self.buf) >= 4:
                (length,) = struct.unpack_from("<i", self.buf, 0)
                # Server reply parts are <=4096 UTF-16 units, i.e. up to
                # 8192 bytes of payload for non-ASCII text; allow slack.
                if length < 10 or length > 64 * 1024:
                    raise RconError(f"bad RCON frame length {length}")
                if len(self.buf) >= 4 + length:
                    raw = bytes(self.buf[4 : 4 + length])
                    del self.buf[: 4 + length]
                    # `raw` no longer carries the 4-byte length (already
                    # consumed above): Source framing is id + type (8 bytes),
                    # then the NUL-terminated payload.
                    req_id, req_type = struct.unpack_from("<ii", raw, 0)
                    return req_id, req_type, raw[8:-2].decode("utf-8", errors="replace")
            chunk = self.sock.recv(65536)
            if not chunk:
                raise RconError("RCON connection closed by server")
            self.buf.extend(chunk)

    def _new_id(self) -> int:
        req_id = self.next_id
        self.next_id += 1
        if self.next_id > 2**30:
            self.next_id = 1
        return req_id

    def _auth(self, password: str) -> None:
        req_id = self._new_id()
        self._send(req_id, TYPE_AUTH, password)
        while True:
            rid, rtype, _ = self._read_frame()
            if rid == -1:
                raise RconError("RCON auth failed (bad password?)")
            if rid == req_id and rtype == AUTH_RESPONSE:
                return

    def execute(self, command: str) -> tuple[str, str]:
        """Run one command; return (reply, sentinel_status_reply)."""
        cmd_id = self._new_id()
        sentinel_id = self._new_id()
        self._send(cmd_id, TYPE_COMMAND, command)
        self._send(sentinel_id, TYPE_COMMAND, "bugreports status")
        parts: list[str] = []
        sentinel = ""
        while True:
            rid, rtype, payload = self._read_frame()
            if rtype != TYPE_RESPONSE:
                raise RconError(f"bad RCON reply type {rtype} for id {rid}")
            if rid == cmd_id:
                parts.append(payload)
            elif rid == sentinel_id:
                sentinel = payload
                break
            else:
                raise RconError(f"unexpected RCON reply id {rid} (want {cmd_id} or {sentinel_id})")
        if not parts:
            raise RconError(f"missing reply to {command!r}")
        if not sentinel.strip():
            raise RconError(f"missing sentinel reply after {command!r}")
        if not sentinel.startswith("BUGREPORTS") and not is_disabled(sentinel):
            raise RconError(f"unexpected sentinel reply: {sentinel!r}")
        return "".join(parts), sentinel


def is_disabled(reply: str) -> bool:
    low = reply.lower()
    return low.startswith(("unknown command", "unknown or incomplete command", "incorrect argument"))


def parse_reports(reply: str) -> list[dict]:
    if reply.strip() == "BUGREPORTS queued=0":
        return []
    reports = []
    for line in reply.splitlines():
        line = line.strip()
        if not line.startswith("BUGREPORT "):
            raise RconError("unexpected bug report reply")
        try:
            report = json.loads(line[len("BUGREPORT "):])
        except json.JSONDecodeError as exc:
            raise RconError(f"malformed BUGREPORT line: {exc}") from exc
        if not isinstance(report, dict) or not report.get("id") or len(report.get("chunks", ())) != 9:
            raise RconError("incomplete bug report")
        reports.append(report)
    if not reports:
        raise RconError("missing bug report reply")
    return reports


def _dimension_subdir(dimension: str) -> str:
    namespace, _, name = dimension.rpartition(":")
    parts = [namespace or "minecraft", *name.split("/")]
    if any(not re.fullmatch(r"[a-z0-9_.-]+", part) or part in (".", "..") for part in parts):
        raise RconError("invalid dimension in report")
    return os.path.join("dimensions", *parts)


def read_chunk_record(world_dir: str, dimension: str, cx: int, cz: int) -> dict:
    """One raw Anvil chunk record from the flushed region file.

    Returns the record bytes exactly as stored (4-byte length + compression
    byte + payload) base64-encoded, or a status dict when the chunk/record
    is absent. Pure file I/O — runs here in the sidecar, never on the
    server tick thread (the engine only flushes via `save-all flush`).
    """
    entry = {"cx": cx, "cz": cz}
    subdir = _dimension_subdir(dimension)
    region_dir = os.path.join(world_dir, subdir, "region")
    if dimension in ("minecraft:overworld", "overworld") and os.path.isdir(os.path.join(world_dir, "region")):
        region_dir = os.path.join(world_dir, "region")
    region_name = f"r.{cx >> 5}.{cz >> 5}.mca"
    path = os.path.join(region_dir, region_name)
    entry["region"] = region_name
    try:
        with open(path, "rb") as fh:
            index = (cx & 31) + 32 * (cz & 31)
            fh.seek(index * 4)
            header = fh.read(4)
            if len(header) < 4:
                entry["status"] = "error:short region header"
                return entry
            (raw_entry,) = struct.unpack(">I", header)
            # Location entry: 3-byte big-endian sector offset + 1-byte sector count.
            offset = raw_entry >> 8
            if offset == 0:
                entry["status"] = "not-present"
                return entry
            fh.seek(offset * 4096)
            len_raw = fh.read(4)
            if len(len_raw) < 4:
                entry["status"] = "error:short chunk record"
                return entry
            (length,) = struct.unpack(">I", len_raw)
            if length < 1 or length + 4 > (raw_entry & 255) * 4096:
                entry["status"] = f"error:bad chunk record length {length}"
                return entry
            record = len_raw + fh.read(length)
            if len(record) < 4 + length:
                entry["status"] = "error:truncated chunk record"
                return entry
            if record[4] & 0x80:
                with open(os.path.join(region_dir, f"c.{cx}.{cz}.mcc"), "rb") as external:
                    entry["external_b64"] = base64.b64encode(external.read()).decode("ascii")
    except OSError as exc:
        entry["status"] = f"error:{exc.strerror or exc}"
        return entry
    entry["status"] = "ok"
    entry["compression"] = record[4]
    entry["record_bytes"] = len(record)
    entry["payload_b64"] = base64.b64encode(record).decode("ascii")
    return entry


def attach_snapshots(report: dict, world_dir: str) -> dict:
    """Attach the raw Anvil records for the report's 3x3 chunks (loaded
    ones only; unloaded chunks are marked, never fabricated)."""
    if not world_dir:
        report["chunk_snapshots"] = None
        return report
    dimension = str(report.get("dimension", ""))
    snapshots = []
    for chunk in report.get("chunks", []):
        cx, cz = int(chunk.get("cx", 0)), int(chunk.get("cz", 0))
        if not chunk.get("loaded"):
            snapshots.append({"cx": cx, "cz": cz, "status": "not-loaded"})
        else:
            snapshots.append(read_chunk_record(world_dir, dimension, cx, cz))
    report["chunk_snapshots"] = snapshots
    return report


def attach_logs(report: dict, log_path: str | None) -> dict:
    if log_path is None:
        report["logs"] = None
        return report
    window = report.get("tick_window") or {}
    if "from_unix_ms" not in window or "to_unix_ms" not in window:
        raise RconError("missing tick window")
    start_ms = int(window["from_unix_ms"])
    end_ms = int(window["to_unix_ms"])
    lines = log_window(log_path, start_ms, end_ms)
    report["logs"] = {
        "path": log_path,
        "tick_window": window or None,
        "window_start_unix_ms": start_ms,
        "window_end_unix_ms": end_ms,
        "line_count": len(lines),
        "lines": lines,
    }
    return report


def resolve_password(args: argparse.Namespace) -> str:
    if args.password:
        print("bug_sidecar: warning: --password is visible in the process list; prefer --password-env", file=sys.stderr)
        return args.password
    pw = os.environ.get(args.password_env, "")
    if not pw:
        print(f"bug_sidecar: no RCON password: set ${args.password_env} or pass --password", file=sys.stderr)
        raise SystemExit(2)
    return pw


def connect(args: argparse.Namespace) -> Rcon:
    return Rcon(args.host, args.port, resolve_password(args), timeout=args.timeout)


def cmd_check(args: argparse.Namespace) -> int:
    rcon = connect(args)
    try:
        reply, _ = rcon.execute("bugreports status")
    finally:
        rcon.close()
    reply = reply.strip()
    if reply.startswith("BUGREPORTS"):
        print(f"bug_sidecar: bug intake ENABLED on {args.host}:{args.port} -> {reply}")
        return 0
    if is_disabled(reply):
        print(
            "bug_sidecar: bug intake DISABLED (server answered unknown command). "
            "Set BEICHEN_BUG_REPORTS=1 in the server environment and restart it.",
            file=sys.stderr,
        )
        return 2
    print(f"bug_sidecar: unexpected reply: {reply!r}", file=sys.stderr)
    return 2


def cmd_collect(args: argparse.Namespace) -> int:
    out_fh = open(args.out, "a", encoding="utf-8") if args.out else sys.stdout
    disabled_warned = False
    try:
        while True:
            try:
                rcon = connect(args)
            except (OSError, RconError) as exc:
                if args.once:
                    raise
                print(f"bug_sidecar: connect failed: {exc}; retrying in {args.interval}s", file=sys.stderr)
                time.sleep(args.interval)
                continue
            try:
                while True:
                    reply, _ = rcon.execute("bugreports take")
                    if is_disabled(reply):
                        if not disabled_warned:
                            print(
                                "bug_sidecar: bug intake DISABLED on the server "
                                "(set BEICHEN_BUG_REPORTS=1 and restart it). Exiting.",
                                file=sys.stderr,
                            )
                            disabled_warned = True
                        return 2
                    reports = parse_reports(reply)
                    if reports and args.world_dir:
                        # Flush every dimension to disk first so the Anvil
                        # records read below are the reported state. This is
                        # the only engine work snapshots cause (off the tick
                        # thread's report path; reads happen here).
                        save_reply, _ = rcon.execute("save-all flush")
                        if "saved" not in save_reply.lower():
                            raise RconError(f"unexpected save-all reply: {save_reply!r}")
                    for report in reports:
                        report["received_unix_ms"] = int(time.time() * 1000)
                        attach_logs(report, None if args.no_log else args.log)
                        attach_snapshots(report, args.world_dir)
                        out_fh.write(json.dumps(report, ensure_ascii=False) + "\n")
                        out_fh.flush()
                        print(
                            f"bug_sidecar: collected report #{report.get('id')} "
                            f"from {report.get('player', {}).get('name')} "
                            f"({report.get('dimension')})",
                            file=sys.stderr,
                        )
                    if args.once:
                        return 0 if reports and all(
                            chunk["status"] in ("ok", "not-loaded")
                            for report in reports for chunk in report["chunk_snapshots"] or []
                        ) else 1
                    time.sleep(args.interval)
            except (OSError, RconError, socket.timeout) as exc:
                print(f"bug_sidecar: RCON error: {exc}; reconnecting", file=sys.stderr)
                rcon.close()
                time.sleep(args.interval)
                if args.once:
                    raise
    except KeyboardInterrupt:
        return 0
    finally:
        if args.out:
            out_fh.close()


def add_conn_args(p: argparse.ArgumentParser) -> None:
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--port", type=int, default=25575)
    p.add_argument("--password-env", default="BEICHEN_RCON_PASSWORD",
                   help="env var holding the RCON password (default BEICHEN_RCON_PASSWORD)")
    p.add_argument("--password", default="", help="RCON password on the command line (manual runs only)")
    p.add_argument("--timeout", type=float, default=15.0)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="BeichenMC beta bug-report sidecar (RCON collector + log tail)")
    sub = ap.add_subparsers(dest="command", required=True)

    p_check = sub.add_parser("check", help="verify the engine facility is enabled (one RCON round-trip)")
    add_conn_args(p_check)
    p_check.set_defaults(fn=cmd_check)

    p_col = sub.add_parser("collect", help="poll /bugreports take and emit enriched JSONL reports")
    add_conn_args(p_col)
    p_col.add_argument("--log", default="logs/latest.log", help="server log file to tail (default logs/latest.log)")
    p_col.add_argument("--no-log", action="store_true", help="do not attach log lines")
    p_col.add_argument("--world-dir", default="",
                       help="server world dir (e.g. ./world) to read raw Anvil 3x3 chunk records from after a `save-all flush` (default: snapshots disabled)")
    p_col.add_argument("--out", default="", help="append JSONL reports here (default stdout)")
    p_col.add_argument("--interval", type=float, default=2.0, help="poll interval seconds (default 2)")
    p_col.add_argument("--once", action="store_true", help="single poll, then exit")
    p_col.set_defaults(fn=cmd_collect)

    args = ap.parse_args(argv)
    try:
        return args.fn(args)
    except (OSError, RconError) as exc:
        print(f"bug_sidecar: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
